use super::*;
pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS wake_tickets(bot TEXT,device TEXT,ring TEXT,waiting INTEGER,ts INTEGER,id TEXT PRIMARY KEY,UNIQUE(bot,device,ring));";
#[derive(Default)]
pub struct LastSeenAggregator(Mutex<std::collections::HashMap<String, i64>>);
impl LastSeenAggregator {
    pub fn record(&self, hash: String) {
        let mut m = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if m.len() < 8192 {
            m.insert(hash, now_ms());
        }
    }
}
fn maintain(h: &Hub) -> rusqlite::Result<()> {
    let mut db = h.db();
    if migration::is_write_frozen(&db) {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute("DELETE FROM hub_room_claims WHERE rowid IN (SELECT rowid FROM hub_room_claims WHERE expires<=? LIMIT 128)",[now_ms()])?;
    let now = now_ms();
    let mut seen = h.seen.0.lock().unwrap_or_else(|e| e.into_inner());
    let keys: Vec<_> = seen.keys().take(128).cloned().collect();
    for k in &keys {
        let ts = seen[k];
        tx.execute(
            "UPDATE tokens SET last_seen=max(last_seen,?1) WHERE token_hash=?2",
            params![ts, k],
        )?;
        tx.execute("UPDATE users SET last_seen=max(coalesce(last_seen,0),?1) WHERE id=(SELECT user_id FROM tokens WHERE token_hash=?2)",params![ts,k])?;
    }
    tx.execute("DELETE FROM hub_account_bots WHERE rowid IN (SELECT rowid FROM hub_account_bots WHERE bot_pub_key IS NULL AND expires<=? LIMIT 128)",[now])?;
    tx.execute("DELETE FROM hub_bot_mailbox WHERE rowid IN (SELECT rowid FROM hub_bot_mailbox WHERE expires_at<=? AND state IN ('handled','held','refused','expired') LIMIT 128)",[now-86400000])?;
    tx.execute("DELETE FROM hub_wake_retries WHERE ticket NOT IN (SELECT id FROM wake_tickets)", [])?;
    tx.commit()?;
    for k in keys {
        seen.remove(&k);
    }
    Ok(())
}
pub(crate) struct DueWake {
    bot: String,
    device: String,
    ring: String,
    id: String,
    failed: usize,
}
/// 失败约半小时后停止重试并提醒主人；之后有新消息时重新开始。
const MAX_RINGS: usize = 10;

pub(crate) fn due_wakes(db: &rusqlite::Connection) -> Vec<DueWake> {
    db.prepare(
        "SELECT t.bot,t.device,t.ring,t.id,coalesce(r.failed,0) FROM wake_tickets t LEFT JOIN hub_wake_retries r ON r.ticket=t.id
         WHERE coalesce(r.next_at,0)<=?1 ORDER BY coalesce(r.next_at,t.ts) LIMIT 8",
    )
    .and_then(|mut s| {
        s.query_map([now_ms()], |r| {
            Ok(DueWake { bot: r.get(0)?, device: r.get(1)?, ring: r.get(2)?, id: r.get(3)?, failed: r.get::<_, i64>(4)? as usize })
        })?
        .collect()
    })
    .unwrap_or_default()
}

pub(crate) async fn deliver(h: Hub, w: DueWake) {
    let mesh = w.device == "mesh";
    let (configured, waiting): (bool, i64) = h
        .db()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM hub_bot_wakes WHERE bot_id=?1 AND state='active'),
                    (SELECT count(*) FROM hub_bot_mailbox WHERE bot_id=?1 AND direction='to_bot' AND state='waiting' AND expires_at>?2)",
            params![w.bot, now_ms()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap_or((false, 0));
    // 没配地址，或重试前 Bot 已自行取走消息，就不必再响
    let needed = configured && (mesh || w.failed == 0 || waiting > 0);
    let error = if needed {
        let intent = if mesh { "room.speak" } else { "mailbox.new" };
        let r = private_bots::send_hub_wake(h.clone(), w.bot.clone(), w.device, w.ring, intent.into(), waiting.max(1)).await;
        (!r.0).then(|| r.3.unwrap_or_else(|| "对方没有响应".into()))
    } else {
        None
    };
    let failed = w.failed + 1;
    let db = h.db();
    match error {
        Some(_) if failed < MAX_RINGS => {
            // 期间若有新消息，票据已换成新的，旧票据不再登记重试
            let _ = db.execute(
                "INSERT OR REPLACE INTO hub_wake_retries(ticket,failed,next_at) SELECT id,?2,?3 FROM wake_tickets WHERE id=?1",
                params![w.id, failed as i64, now_ms() + devpulse_core::wake_page::retry_delay_ms(failed)],
            );
        }
        outcome => {
            let _ = db.execute("DELETE FROM wake_tickets WHERE id=?", [&w.id]);
            let _ = db.execute("DELETE FROM hub_wake_retries WHERE ticket=?", [&w.id]);
            if let Some(why) = outcome {
                let target = db.query_row("SELECT owner_user_id,bot_name FROM hub_account_bots WHERE id=?", [&w.bot], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                });
                if let Ok((owner, name)) = target
                    && let Ok(Some(seq)) = push_event(
                        &db, &owner, "", "bot_wake_failed", &w.bot,
                        &format!("「{}」唤醒失败", if name.is_empty() { "Bot" } else { &name }),
                        &format!("已重试 {MAX_RINGS} 次：{why}。请在「设置 → Bot → 唤醒配置」检查"),
                    )
                {
                    h.stream.notify_user_event(&owner, seq);
                }
            }
        }
    }
}

pub fn start(h: Hub) {
    let gc = h.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            if let Err(e) = maintain(&gc) {
                eprintln!("Hub GC: {e}");
            }
        }
    });
    tokio::spawn(async move {
        loop {
            let suspended = {
                let db = h.db();
                migration::is_write_frozen(&db) || ensure_open(&db).is_err()
            };
            if suspended {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                continue;
            }
            let batch = due_wakes(&h.db());
            if batch.is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                continue;
            }
            // 并发发送，单个无响应的地址不拖住其他 Bot
            let mut running = tokio::task::JoinSet::new();
            for w in batch {
                running.spawn(deliver(h.clone(), w));
            }
            while running.join_next().await.is_some() {}
        }
    });
}
