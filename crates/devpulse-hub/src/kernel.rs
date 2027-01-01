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
    tx.commit()?;
    for k in keys {
        seen.remove(&k);
    }
    Ok(())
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
            let next = h.db().query_row(
                "SELECT bot,device,ring,waiting,id FROM wake_tickets ORDER BY ts LIMIT 1",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            );
            if let Ok((bot, device, ring, count, id)) = next {
                let intent = if device == "mesh" {
                    "room.speak"
                } else {
                    "mailbox.new"
                };
                private_bots::send_hub_wake(h.clone(), bot, device, ring, intent.into(), count)
                    .await;
                let _ = h.db().execute("DELETE FROM wake_tickets WHERE id=?", [id]);
            } else {
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            }
        }
    });
}
