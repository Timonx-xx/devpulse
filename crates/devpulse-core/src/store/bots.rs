use super::*;
use crate::bot::{device_tag, fingerprint, hash, normalize_device_slug, sas};
use serde_json::{Value, json};

pub const SCHEMA: &str = r#"
CREATE TABLE external_bots(
 id TEXT PRIMARY KEY, endpoint TEXT NOT NULL, hub_space TEXT,
 owner_key TEXT NOT NULL, peer TEXT, ticket_hash TEXT UNIQUE, expires INTEGER NOT NULL,
 token_hash TEXT UNIQUE,next_hash TEXT, profile TEXT NOT NULL DEFAULT '{}', enabled INTEGER NOT NULL DEFAULT 0,
 last_seen INTEGER,wake_ticket TEXT,wake_expires INTEGER);
CREATE TABLE external_bot_projects(bot TEXT REFERENCES external_bots(id) ON DELETE CASCADE,
 project TEXT REFERENCES projects(id), remote INTEGER NOT NULL DEFAULT 0, slot TEXT UNIQUE NOT NULL,PRIMARY KEY(bot,project));
CREATE TABLE bot_tasks(task TEXT PRIMARY KEY,bot TEXT NOT NULL,remote INTEGER NOT NULL,trace TEXT UNIQUE);
CREATE TABLE bot_turn_state(turn TEXT PRIMARY KEY,task TEXT NOT NULL,bot TEXT NOT NULL,role TEXT,
 event_seq INTEGER NOT NULL DEFAULT 0,lease INTEGER,probed INTEGER,frozen INTEGER,terminal INTEGER NOT NULL DEFAULT 0,readonly INTEGER NOT NULL);
CREATE TABLE bot_inbox(seq INTEGER PRIMARY KEY AUTOINCREMENT,bot TEXT NOT NULL,turn TEXT NOT NULL,
 role TEXT,slot TEXT NOT NULL,kind TEXT NOT NULL,body TEXT NOT NULL,acked INTEGER DEFAULT 0,woken INTEGER DEFAULT 0);
CREATE TRIGGER bot_owner_status AFTER UPDATE OF status ON turns
WHEN NEW.status!=OLD.status AND NEW.status IN ('waiting_input','completed','failed','interrupted')
BEGIN
 INSERT INTO bot_inbox(bot,turn,slot,kind,body)
 SELECT t.bot,NEW.id,p.slot,'owner.'||NEW.status,json_object('task_id',t.task)
 FROM sessions s JOIN bot_tasks t ON t.task=s.task_id AND t.remote
 JOIN tasks k ON k.id=t.task JOIN external_bot_projects p ON p.bot=t.bot AND p.project=k.project_id AND p.remote
 WHERE s.id=NEW.session_id;
END;
CREATE INDEX bot_pending ON bot_inbox(bot,acked,seq);
CREATE TABLE bot_receipts(id TEXT PRIMARY KEY,expires INTEGER NOT NULL,response TEXT);
"#;

pub const SCHEMA_V2: &str = r#"
ALTER TABLE external_bots ADD COLUMN device_id TEXT;
ALTER TABLE external_bots ADD COLUMN grant_version INTEGER NOT NULL DEFAULT 1;
ALTER TABLE external_bots ADD COLUMN allowed_agents TEXT;
ALTER TABLE external_bots ADD COLUMN max_runtime_mode TEXT NOT NULL DEFAULT 'auto';
ALTER TABLE external_bots ADD COLUMN all_projects INTEGER NOT NULL DEFAULT 0;
ALTER TABLE external_bots ADD COLUMN mode TEXT NOT NULL DEFAULT 'direct';
ALTER TABLE external_bots ADD COLUMN last_claimed_ticket_hash TEXT;
ALTER TABLE external_bots ADD COLUMN remote_default INTEGER NOT NULL DEFAULT 0;

ALTER TABLE bot_inbox ADD COLUMN state TEXT NOT NULL DEFAULT 'waiting';
ALTER TABLE bot_inbox ADD COLUMN taken_until INTEGER;
ALTER TABLE bot_inbox ADD COLUMN delivery_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE bot_inbox ADD COLUMN ack_note TEXT;
ALTER TABLE bot_inbox ADD COLUMN updated_at INTEGER NOT NULL DEFAULT 0;
ALTER TABLE bot_inbox ADD COLUMN hub_pushed INTEGER NOT NULL DEFAULT 0;
UPDATE bot_inbox SET state='handled' WHERE acked=1 AND state='waiting';
CREATE INDEX IF NOT EXISTS bot_inbox_state ON bot_inbox(bot,state,seq);

ALTER TABLE bot_tasks ADD COLUMN created_as TEXT;

CREATE TABLE IF NOT EXISTS bot_wake_history(
 id TEXT PRIMARY KEY,
 bot_id TEXT NOT NULL,
 as_role TEXT,
 intent TEXT NOT NULL,
 status_code INTEGER,
 latency_ms INTEGER,
 ok INTEGER NOT NULL,
 error TEXT,
 created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bot_wake_hist ON bot_wake_history(bot_id, created_at DESC);

CREATE TABLE IF NOT EXISTS bot_event_dedup(
 turn_id TEXT NOT NULL,
 event_id TEXT NOT NULL,
 seq INTEGER NOT NULL,
 PRIMARY KEY(turn_id, event_id)
);
"#;

/// 授权有效期与受信设备（手机签批、跨设备管理），仅本机使用。
pub const SCHEMA_V3: &str = r#"
ALTER TABLE external_bots ADD COLUMN grant_ttl_ms INTEGER;
ALTER TABLE external_bots ADD COLUMN grant_expires INTEGER;
ALTER TABLE external_bots ADD COLUMN expiry_settled INTEGER NOT NULL DEFAULT 0;
CREATE TABLE trusted_peers(
 kind TEXT NOT NULL CHECK(kind IN ('device','phone')),
 space TEXT NOT NULL,
 id TEXT NOT NULL,
 name TEXT NOT NULL,
 sign_key TEXT NOT NULL,
 seal_key TEXT NOT NULL DEFAULT '',
 created_at INTEGER NOT NULL,
 last_seen INTEGER,
 PRIMARY KEY(kind,space,id)
);
"#;
/// 可选授权有效期：7 / 30 / 90 天；其余取值一律视为非法，避免前端误传出永久授权。
pub fn parse_ttl_days(days: Option<i64>) -> Result<Option<i64>> {
    match days {
        None | Some(0) => Ok(None),
        Some(d @ (7 | 30 | 90)) => Ok(Some(d * 86_400_000)),
        _ => Err(StoreError::Invalid("授权有效期仅支持 7 / 30 / 90 天或长期".into())),
    }
}
/// 权限收紧或吊销后需要引擎即时收敛的对象。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BotStopTargets {
    /// 已被数据库置为 interrupted 的外部 Bot 出站回合 ID（需推送 UI 事件）。
    pub stopped_turns: Vec<String>,
    /// 该 Bot 反向发起、仍在运行或等待审批的本机任务 ID（需调用引擎中断并取消待审批项）。
    pub active_remote_tasks: Vec<String>,
}

fn denied() -> StoreError {
    StoreError::Invalid("Bot 未授权或请求已失效".into())
}
fn auth_failed() -> StoreError {
    StoreError::Invalid("Bot 鉴权失效或授权已过期，请在「设置 → Bot」核对授权或重新配对".into())
}
fn rows(st: &mut rusqlite::Statement<'_>, p: impl rusqlite::Params) -> Result<Vec<Value>> {
    st.query_map(p, |r| r.get::<_, String>(0))?
        .map(|r| Ok(serde_json::from_str(&r?)?))
        .collect()
}
pub fn clean(s: &str) -> String {
    static PATH: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re=PATH.get_or_init(||regex::Regex::new(r"(?i)(?:\b[a-z]:[\\/]|/(?:users|home|root|tmp|private|var|opt|etc|volumes)/|dp[bp]_)[^\s]+").unwrap());
    re.replace_all(
        &crate::sanitize::scan_and_redact_text(s).redacted,
        "[已隐藏]",
    )
    .into()
}
impl Store {
    pub fn device_slug(&self) -> String {
        if let Ok(Some(slug)) = self.meta_get("device_slug")
            && !slug.trim().is_empty()
        {
            return normalize_device_slug(&slug);
        }
        let host = std::env::var("HOSTNAME")
            .ok()
            .or_else(|| std::env::var("COMPUTERNAME").ok())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("device-{}", device_tag(&self.device_id)));
        normalize_device_slug(&host)
    }

    pub fn set_device_slug(&mut self, slug: &str) -> Result<String> {
        let norm = normalize_device_slug(slug);
        self.meta_set("device_slug", Some(&norm))?;
        Ok(norm)
    }

    pub fn bot_private(&self, entity: &str, id: &str) -> Result<bool> {
        let sql = match entity {
            "task" => "SELECT 1 FROM bot_tasks WHERE task=?1",
            "session" => {
                "SELECT 1 FROM bot_tasks JOIN sessions ON task=task_id WHERE sessions.id=?1"
            }
            "turn" => {
                "SELECT 1 FROM bot_tasks JOIN sessions ON task=task_id JOIN turns ON session_id=sessions.id WHERE turns.id=?1"
            }
            _ => return Ok(false),
        };
        Ok(self.conn.prepare(sql)?.exists([id])?)
    }
    fn ensure_active_project(&self, id: &str) -> Result<()> {
        if !self
            .conn
            .prepare("SELECT 1 FROM projects WHERE id=? AND deleted_at IS NULL")?
            .exists([id])?
        {
            return Err(denied());
        }
        Ok(())
    }
    pub fn bot_invite(
        &self,
        id: &str,
        endpoint: &str,
        space: Option<&str>,
        owner: &str,
        ticket: &str,
        projects: &[String],
        remote: bool,
    ) -> Result<()> {
        let mode = if space.is_some() { "hub_v1" } else { "direct" };
        self.bot_invite_v2(id, endpoint, space, owner, ticket, projects, remote, false, None, "auto", mode)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn bot_invite_v2(
        &self,
        id: &str,
        endpoint: &str,
        space: Option<&str>,
        owner: &str,
        ticket: &str,
        projects: &[String],
        remote: bool,
        all_projects: bool,
        allowed_agents: Option<&[String]>,
        max_runtime_mode: &str,
        mode: &str,
    ) -> Result<()> {
        if !all_projects && projects.is_empty() {
            return Err(denied());
        }
        let runtime_cap = match max_runtime_mode {
            "supervised" | "auto" => max_runtime_mode,
            _ => "auto",
        };
        let agents_json = allowed_agents.map(|a| json!(a).to_string());
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO external_bots(id,endpoint,hub_space,owner_key,ticket_hash,expires,device_id,grant_version,allowed_agents,max_runtime_mode,all_projects,mode,remote_default) VALUES(?,?,?,?,?,?,?,1,?,?,?,?,?)",
            params![
                id,
                endpoint,
                space,
                owner,
                hash(ticket),
                now_ms() + 900000,
                self.device_id,
                agents_json,
                runtime_cap,
                all_projects,
                mode,
                remote
            ],
        )?;
        for p in projects {
            self.ensure_active_project(p)?;
            tx.execute(
                "INSERT INTO external_bot_projects VALUES(?,?,?,?)",
                params![id, p, remote, new_id()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
    /// 第 2..N 台设备一键授权已存在于同一 Hub 账号下的私人 Bot（0 CLI 配对）。
    #[allow(clippy::too_many_arguments)]
    pub fn bot_authorize_existing(
        &mut self,
        id: &str,
        endpoint: &str,
        space: &str,
        device_owner_pub: &str,
        bot_peer_pub: &str,
        bot_name: &str,
        projects: &[String],
        remote: bool,
        all_projects: bool,
        allowed_agents: Option<&[String]>,
        max_runtime_mode: &str,
    ) -> Result<i64> {
        if (!all_projects && projects.is_empty())
            || bot_peer_pub.len() != 128
            || !bot_peer_pub.bytes().all(|b| b.is_ascii_hexdigit())
            || device_owner_pub.len() != 128
            || !device_owner_pub.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(denied());
        }
        for p in projects {
            self.ensure_active_project(p)?;
        }
        let runtime_cap = match max_runtime_mode {
            "supervised" | "auto" => max_runtime_mode,
            _ => "auto",
        };
        let agents_json = allowed_agents.map(|a| json!(a).to_string());
        let profile = json!({
            "name": if bot_name.trim().is_empty() { "Bot" } else { bot_name.trim() },
            "allow_dynamic_as": true
        })
        .to_string();
        let tx = self.conn.transaction()?;
        let exists: bool = tx
            .prepare("SELECT 1 FROM external_bots WHERE id=?")?
            .exists([id])?;
        if exists {
            tx.execute(
                "UPDATE external_bots SET endpoint=?,hub_space=?,owner_key=?,peer=?,profile=?,enabled=1,device_id=?,grant_version=grant_version+1,allowed_agents=?,max_runtime_mode=?,all_projects=?,mode='hub_v2',remote_default=? WHERE id=?",
                params![
                    endpoint,
                    space,
                    device_owner_pub,
                    bot_peer_pub,
                    profile,
                    self.device_id,
                    agents_json,
                    runtime_cap,
                    all_projects,
                    remote,
                    id
                ],
            )?;
            tx.execute("DELETE FROM external_bot_projects WHERE bot=?", [id])?;
        } else {
            tx.execute(
                "INSERT INTO external_bots(id,endpoint,hub_space,owner_key,peer,ticket_hash,expires,token_hash,profile,enabled,device_id,grant_version,allowed_agents,max_runtime_mode,all_projects,mode,remote_default) VALUES(?,?,?,?,?,NULL,0,NULL,?,1,?,1,?,?,?,'hub_v2',?)",
                params![
                    id,
                    endpoint,
                    space,
                    device_owner_pub,
                    bot_peer_pub,
                    profile,
                    self.device_id,
                    agents_json,
                    runtime_cap,
                    all_projects,
                    remote
                ],
            )?;
        }
        for p in projects {
            tx.execute(
                "INSERT INTO external_bot_projects VALUES(?,?,?,?)",
                params![id, p, remote, new_id()],
            )?;
        }
        let ver: i64 = tx.query_row(
            "SELECT grant_version FROM external_bots WHERE id=?",
            [id],
            |r| r.get(0),
        )?;
        tx.commit()?;
        Ok(ver)
    }
    pub fn bots(&self) -> Result<Vec<Value>> {
        let slug = self.device_slug();
        let dtag = device_tag(&self.device_id);
        let mut list = rows(
            &mut self.conn.prepare(
                "SELECT json_object(
                  'id',id,'endpoint',endpoint,'space',hub_space,'owner',owner_key,'peer',peer,
                  'profile',json(profile),'enabled',enabled,'seen',last_seen,'expires',expires,
                  'mode',mode,'device_id',coalesce(device_id,?2),'grant_version',grant_version,
                  'all_projects',all_projects,'remote_default',remote_default,
                  'grant_ttl_ms',grant_ttl_ms,'grant_expires',grant_expires,'grant_expired',json(CASE WHEN enabled AND grant_expires<=?1 THEN 'true' ELSE 'false' END),
                  'allowed_agents',CASE WHEN allowed_agents IS NOT NULL THEN json(allowed_agents) ELSE NULL END,
                  'max_runtime_mode',max_runtime_mode,
                  'projects',json((SELECT json_group_array(json_object('id',project,'remote',remote,'slot',slot)) FROM external_bot_projects WHERE bot=b.id))
                ) FROM external_bots b WHERE enabled OR expires>?1",
            )?,
            params![now_ms(), self.device_id],
        )?;
        for item in &mut list {
            item["device_slug"] = json!(slug);
            item["device_tag"] = json!(dtag);
            if let Some(peer) = item["peer"].as_str() {
                item["fingerprint"] = json!(fingerprint(peer));
            }
        }
        Ok(list)
    }
    /// 清理已过期且未确认的配对邀请，防止无效僵尸记录长期堆积。
    pub fn bot_prune_expired(&self) -> Result<usize> {
        let n = self.conn.execute(
            "DELETE FROM external_bots WHERE enabled=0 AND expires<=?",
            [now_ms()],
        )?;
        Ok(n)
    }
    /// 取消未完成的配对邀请（仅允许删除 enabled=0 的待配对记录，绝不影响已绑定 Bot）。
    pub fn bot_cancel_invite(&mut self, id: &str) -> Result<bool> {
        let n = self.conn.execute(
            "DELETE FROM external_bots WHERE id=? AND enabled=0",
            [id],
        )?;
        Ok(n > 0)
    }
    /// 修改已绑定 Bot 的显示名称。
    pub fn bot_rename(&self, id: &str, name: &str) -> Result<()> {
        let name: String = name.trim().chars().take(64).collect();
        if name.is_empty()
            || self.conn.execute("UPDATE external_bots SET profile=json_set(profile,'$.name',?1) WHERE id=?2 AND enabled=1", params![name, id])? != 1
        {
            return Err(denied());
        }
        Ok(())
    }
    /// 记录真实认证活跃时间（所有经过密钥签名与令牌校验的 Bot 请求均应刷新）。
    pub fn bot_touch_seen(&self, id: &str, ts: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE external_bots SET last_seen=max(coalesce(last_seen,0), ?1) WHERE id=?2 AND enabled=1",
            params![ts, id],
        )?;
        Ok(())
    }
    pub fn bot_claim(
        &self,
        id: &str,
        ticket: &str,
        peer: &str,
        token_hash: &str,
        profile: &Value,
    ) -> Result<String> {
        if profile["name"]
            .as_str()
            .is_none_or(|n| n.trim().is_empty() || n.len() > 100)
            || profile.to_string().len() > 8192
            || token_hash.len() != 64
            || !token_hash.bytes().all(|c| c.is_ascii_hexdigit())
            || profile.get("sub_roles").is_some_and(|r| {
                r.as_array().is_none_or(|a| {
                    a.len() > 32
                        || a.iter().any(|x| {
                            x.as_str()
                                .is_none_or(|s| s.trim().is_empty() || s.len() > 80)
                        })
                })
            })
        {
            return Err(denied());
        }
        let th = hash(ticket);
        let now = now_ms();
        if let Ok(owner) = self.conn.query_row(
            "UPDATE external_bots SET peer=?,profile=?,token_hash=?,ticket_hash=NULL,last_claimed_ticket_hash=? WHERE id=? AND ticket_hash=? AND expires>? AND peer IS NULL RETURNING owner_key",
            params![peer, profile.to_string(), token_hash, th, id, th, now],
            |r| r.get::<_, String>(0),
        ) {
            return Ok(sas(&owner, peer));
        }
        // 同公钥幂等重试：15 分钟有效期内因网络波动重发 pair/claim 不作废票据
        let owner: String = self
            .conn
            .query_row(
                "SELECT owner_key FROM external_bots WHERE id=? AND peer=? AND last_claimed_ticket_hash=? AND expires>?",
                params![id, peer, th, now],
                |r| r.get(0),
            )
            .map_err(|_| denied())?;
        Ok(sas(&owner, peer))
    }
    /// 仅校验 6 位确认码与待确认状态（不改写 enabled），供 Hub v2 先完成远端确认与授权后再原子提交本地状态。
    pub fn bot_verify_sas(&self, id: &str, code: &str) -> Result<String> {
        let normalized: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
        if normalized.len() != 6 {
            return Err(StoreError::Invalid("请输入 6 位数字确认码".into()));
        }
        let row: Option<(String, Option<String>, i64, i64)> = self
            .conn
            .query_row(
                "SELECT owner_key,peer,expires,enabled FROM external_bots WHERE id=?",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((owner, peer, expires, enabled)) = row else {
            return Err(StoreError::Invalid("配对请求不存在或已被取消".into()));
        };
        if enabled != 0 {
            return Err(StoreError::Invalid("该 Bot 已完成确认".into()));
        }
        if expires <= now_ms() {
            return Err(StoreError::Invalid("配对请求已过期，请重新生成配对命令".into()));
        }
        let Some(peer) = peer else {
            return Err(StoreError::Invalid("尚未收到 Bot 端配对连接，请先在 Bot 端运行配对命令".into()));
        };
        if sas(&owner, &peer) != normalized {
            return Err(StoreError::Invalid("确认码不匹配，请核对 Bot 端显示的 6 位数字".into()));
        }
        Ok(normalized)
    }
    pub fn bot_confirm(&self, id: &str, code: &str) -> Result<()> {
        let _ = self.bot_verify_sas(id, code)?;
        self.conn
            .execute(
                "UPDATE external_bots SET enabled=1,grant_expires=?1+grant_ttl_ms,expiry_settled=0 WHERE id=?2 AND enabled=0",
                params![now_ms(), id],
            )?;
        Ok(())
    }
    pub fn bot_rotate(&self, id: &str, digest: &str) -> Result<()> {
        if digest.len() != 64 || !digest.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(denied());
        }
        self.conn.execute(
            "UPDATE external_bots SET next_hash=? WHERE id=? AND enabled",
            params![digest, id],
        )?;
        Ok(())
    }
    pub fn bot_next(&self, id: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row(
            "SELECT next_hash FROM external_bots WHERE id=?",
            [id],
            |r| r.get(0),
        )?)
    }
    pub fn bot_auth(&self, id: &str, token: &str) -> Result<String> {
        self.conn.execute("UPDATE external_bots SET token_hash=next_hash,next_hash=NULL WHERE id=? AND enabled AND next_hash=?",params![id,hash(token)])?;
        self.conn
            .query_row(
                "SELECT peer FROM external_bots WHERE id=? AND enabled AND token_hash=? AND (grant_expires IS NULL OR grant_expires>?)",
                params![id, hash(token), now_ms()],
                |r| r.get(0),
            )
            .map_err(|_| auth_failed())
    }
    pub fn bot_receipt(&self, id: &str, expiry: i64) -> Result<Option<Value>> {
        self.conn
            .execute("DELETE FROM bot_receipts WHERE expires<?", [now_ms()])?;
        if self.conn.execute(
            "INSERT OR IGNORE INTO bot_receipts VALUES(?,?,NULL)",
            params![id, expiry],
        )? == 1
        {
            return Ok(None);
        }
        let old: Option<String> =
            self.conn
                .query_row("SELECT response FROM bot_receipts WHERE id=?", [id], |r| {
                    r.get(0)
                })?;
        Ok(Some(serde_json::from_str(&old.ok_or_else(denied)?)?))
    }
    pub fn bot_reply(&self, id: &str, v: &Value) -> Result<()> {
        self.conn.execute(
            "UPDATE bot_receipts SET response=? WHERE id=?",
            params![v.to_string(), id],
        )?;
        Ok(())
    }
    /// 授权是否已到期（到期后任何请求都拒绝，续期即恢复，不必重新配对）。
    pub fn bot_grant_expired(&self, bot: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare("SELECT 1 FROM external_bots WHERE id=? AND grant_expires<=?")?
            .exists(params![bot, now_ms()])?)
    }
    /// 设置有效期：确认前只记时长，已绑定的从现在起算（即续期）。
    pub fn bot_set_ttl(&self, bot: &str, ttl_ms: Option<i64>) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE external_bots SET grant_ttl_ms=?1,grant_expires=CASE WHEN enabled THEN ?2+?1 END,expiry_settled=0 WHERE id=?3",
            params![ttl_ms, now_ms(), bot],
        )?;
        if n == 0 { Err(denied()) } else { Ok(()) }
    }
    /// 取出刚到期、尚未收敛的授权：结束出站回合并返回需中断的反向任务，绑定本身保留以便续期。
    pub fn bot_settle_expired(&mut self) -> Result<Vec<(String, String, BotStopTargets)>> {
        let now = now_ms();
        let due = self
            .conn
            .prepare("SELECT id,coalesce(json_extract(profile,'$.name'),'') FROM external_bots WHERE enabled AND grant_expires<=? AND NOT expiry_settled")?
            .query_map([now], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut out = Vec::new();
        for (id, name) in due {
            let tx = self.conn.transaction()?;
            let active_remote_tasks = tx
                .prepare("SELECT bt.task FROM bot_tasks bt JOIN tasks t ON t.id=bt.task WHERE bt.bot=? AND bt.remote=1 AND t.deleted_at IS NULL AND t.archived_at IS NULL AND t.status IN ('active','attention')")?
                .query_map([&id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let stopped_turns = tx
                .prepare("SELECT turn FROM bot_turn_state WHERE bot=? AND NOT terminal")?
                .query_map([&id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for turn in &stopped_turns {
                state(&tx, turn, "interrupted", now)?;
            }
            tx.execute("UPDATE external_bots SET expiry_settled=1 WHERE id=?", [&id])?;
            tx.commit()?;
            out.push((id, name, BotStopTargets { stopped_turns, active_remote_tasks }));
        }
        Ok(out)
    }
    pub fn peer_trust(&self, kind: &str, space: &str, id: &str, name: &str, sign_key: &str, seal_key: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO trusted_peers(kind,space,id,name,sign_key,seal_key,created_at) VALUES(?,?,?,?,?,?,?)
             ON CONFLICT(kind,space,id) DO UPDATE SET name=excluded.name,sign_key=excluded.sign_key,seal_key=excluded.seal_key,created_at=excluded.created_at,last_seen=NULL",
            params![kind, space, id, name, sign_key, seal_key, now_ms()],
        )?;
        Ok(())
    }
    pub fn peer_untrust(&self, kind: &str, space: &str, id: &str) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM trusted_peers WHERE kind=? AND space=? AND id=?", params![kind, space, id])? > 0)
    }
    pub fn peer_seen(&self, kind: &str, space: &str, id: &str) -> Result<()> {
        self.conn.execute("UPDATE trusted_peers SET last_seen=? WHERE kind=? AND space=? AND id=?", params![now_ms(), kind, space, id])?;
        Ok(())
    }
    pub fn trusted_peers(&self, kind: &str) -> Result<Vec<Value>> {
        rows(
            &mut self.conn.prepare(
                "SELECT json_object('space',space,'id',id,'name',name,'sign_key',sign_key,'seal_key',seal_key,'created_at',created_at,'last_seen',last_seen) FROM trusted_peers WHERE kind=? ORDER BY created_at",
            )?,
            [kind],
        )
    }
    pub fn bot_grant(&self, bot: &str, project: &str, remote: bool) -> Result<String> {
        if self.bot_grant_expired(bot)? {
            return Err(StoreError::Invalid("该 Bot 的授权已到期，请在「设置 → Bot」续期".into()));
        }
        self.ensure_active_project(project)?;
        if let Ok(slot) = self.conn.query_row(
            "SELECT slot FROM external_bot_projects JOIN external_bots ON bot=id WHERE enabled AND bot=? AND project=? AND remote>=?",
            params![bot, project, remote],
            |r| r.get::<_, String>(0),
        ) {
            return Ok(slot);
        }
        let (all_proj, remote_def): (bool, bool) = self
            .conn
            .query_row(
                "SELECT all_projects,remote_default FROM external_bots WHERE id=? AND enabled=1",
                [bot],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| denied())?;
        if all_proj && (!remote || remote_def) {
            let slot = new_id();
            self.conn.execute(
                "INSERT OR IGNORE INTO external_bot_projects(bot,project,remote,slot) VALUES(?,?,?,?)",
                params![bot, project, remote_def, slot],
            )?;
            return self
                .conn
                .query_row(
                    "SELECT slot FROM external_bot_projects WHERE bot=? AND project=?",
                    params![bot, project],
                    |r| r.get(0),
                )
                .map_err(|_| denied());
        }
        Err(denied())
    }
    pub fn bot_remote(&self, task: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT bot FROM bot_tasks WHERE task=? AND remote",
                [task],
                |r| r.get(0),
            )
            .optional()?)
    }
    /// 查询远程 Bot 发起任务对应的审批上限策略（`supervised` | `auto`）。
    pub fn bot_remote_max_mode(&self, task: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT coalesce(eb.max_runtime_mode, 'auto')
                 FROM bot_tasks bt
                 LEFT JOIN external_bots eb ON eb.id=bt.bot
                 WHERE bt.task=? AND bt.remote=1",
                [task],
                |r| r.get(0),
            )
            .optional()?)
    }
    pub fn bot_remote_info(&self, task: &str) -> Result<Option<(String, Option<String>)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT bot,created_as FROM bot_tasks WHERE task=? AND remote",
                [task],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }
    pub fn bot_trace(&self, trace: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT task FROM bot_tasks WHERE trace=?", [trace], |r| {
                r.get(0)
            })
            .optional()?)
    }
    pub fn bot_permissions(
        &mut self,
        id: &str,
        projects: &[String],
        remote: bool,
    ) -> Result<BotStopTargets> {
        self.bot_permissions_ex(id, projects, remote, false, None, "auto")
    }
    pub fn bot_permissions_ex(
        &mut self,
        id: &str,
        projects: &[String],
        remote: bool,
        all_projects: bool,
        allowed_agents: Option<&[String]>,
        max_runtime_mode: &str,
    ) -> Result<BotStopTargets> {
        if !all_projects && projects.is_empty() {
            return Err(denied());
        }
        for pid in projects {
            self.ensure_active_project(pid)?;
        }
        let runtime_cap = match max_runtime_mode {
            "supervised" | "auto" => max_runtime_mode,
            _ => "auto",
        };
        let agents_json = allowed_agents.map(|a| json!(a).to_string());
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE external_bots SET grant_version=grant_version+1,all_projects=?,remote_default=?,allowed_agents=?,max_runtime_mode=? WHERE id=?",
            params![all_projects, remote, agents_json, runtime_cap, id],
        )?;
        tx.execute("UPDATE bot_receipts SET response=json_object('error','permission changed') WHERE id LIKE ? || ':%'",[id])?;
        let active_remote_tasks = tx
            .prepare("SELECT bt.task, t.project_id FROM bot_tasks bt JOIN tasks t ON t.id=bt.task WHERE bt.bot=? AND bt.remote=1 AND t.deleted_at IS NULL AND t.archived_at IS NULL AND t.status IN ('active','attention')")?
            .query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|(_, pid)| {
                !remote
                    || (!all_projects
                        && pid
                            .as_deref()
                            .is_none_or(|p| !projects.iter().any(|x| x == p)))
            })
            .map(|(tid, _)| tid)
            .collect();
        let old = tx
            .prepare("SELECT project FROM external_bot_projects WHERE bot=?")?
            .query_map([id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut stopped_turns = Vec::new();
        if !all_projects {
            for project in old {
                if projects.contains(&project) {
                    continue;
                }
                let turns=tx.prepare("SELECT turn FROM bot_turn_state b JOIN tasks t ON t.id=b.task WHERE bot=? AND NOT terminal AND project_id=?")?.query_map(params![id,project],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
                for turn in turns {
                    state(&tx, &turn, "interrupted", now_ms())?;
                    stopped_turns.push(turn);
                }
                tx.execute("DELETE FROM bot_inbox WHERE slot IN (SELECT slot FROM external_bot_projects WHERE bot=? AND project=?)",params![id,project])?;
                tx.execute(
                    "DELETE FROM external_bot_projects WHERE bot=? AND project=?",
                    params![id, project],
                )?;
            }
        }
        if !remote {
            tx.execute(
                "DELETE FROM bot_inbox WHERE bot=? AND (kind LIKE 'owner.%' OR kind LIKE 'news.%')",
                [id],
            )?;
        }
        if all_projects {
            // 已按项目登记过的行也要跟随新的开任务开关，否则关闭后仍会残留旧权限
            tx.execute("UPDATE external_bot_projects SET remote=? WHERE bot=?", params![remote, id])?;
        }
        for project in projects {
            tx.execute("INSERT INTO external_bot_projects VALUES(?,?,?,?) ON CONFLICT(bot,project) DO UPDATE SET remote=excluded.remote",params![id,project,remote,new_id()])?;
        }
        tx.commit()?;
        Ok(BotStopTargets {
            stopped_turns,
            active_remote_tasks,
        })
    }
    pub fn bot_mark_remote(&self, task: &str, bot: &str, trace: &str) -> Result<()> {
        self.bot_mark_remote_with_as(task, bot, trace, None)
    }
    pub fn bot_mark_remote_with_as(
        &self,
        task: &str,
        bot: &str,
        trace: &str,
        created_as: Option<&str>,
    ) -> Result<()> {
        let role = created_as
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 80);
        self.conn.execute(
            "INSERT INTO bot_tasks(task,bot,remote,trace,created_as) VALUES(?,?,1,?,?)",
            params![task, bot, trace, role],
        )?;
        Ok(())
    }
    pub fn bot_dispatch(
        &mut self,
        task: &str,
        bot: &str,
        text: &str,
        role: Option<&str>,
        fresh: bool,
        readonly: bool,
    ) -> Result<Turn> {
        let t = self.get_task(task)?;
        let project = t.project_id.ok_or_else(denied)?;
        let slot = self.bot_grant(bot, &project, false)?;
        if self.bot_remote(task)?.is_some() || t.archived_at.is_some() {
            return Err(denied());
        }
        let config: String =
            self.conn
                .query_row("SELECT profile FROM external_bots WHERE id=?", [bot], |r| {
                    r.get(0)
                })?;
        let config: Value = serde_json::from_str(&config)?;
        let roles = config["sub_roles"].as_array();
        let allow_dynamic = config["allow_dynamic_as"].as_bool().unwrap_or(true);
        let role = role
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| roles?.first()?.as_str());
        if let Some(name) = role {
            if name.len() > 80 {
                return Err(denied());
            }
            if !allow_dynamic && !roles.is_some_and(|a| a.iter().any(|x| x == name)) {
                return Err(denied());
            }
        }
        let remote = self
            .get_project(&project)?
            .project
            .remote_url
            .as_deref()
            .map(crate::remote::sanitize_remote)
            .filter(|s| !s.is_empty());
        let mut s = self.current_session(task)?;
        let engine = format!("bot:{bot}");
        let text = clean(text);
        if text.len() > 128000 {
            return Err(denied());
        }
        if self.is_task_busy(task)? {
            let (turn,role):(String,Option<String>)=self.conn.query_row("SELECT turn,role FROM bot_turn_state WHERE task=? AND bot=? AND NOT terminal AND frozen IS NULL",params![task,bot],|r|Ok((r.get(0)?,r.get(1)?))).map_err(|_|denied())?;
            let status = self.get_turn(&turn)?.status;
            if status == TurnStatus::Queued {
                return Err(StoreError::Invalid("请等待 Bot 认领后再纠偏".into()));
            }
            let answer = status == TurnStatus::WaitingInput;
            let now = now_ms();
            let tx = self.conn.transaction()?;
            let kind = if answer { "turn.answer" } else { "turn.steer" };
            tx.execute(
                "INSERT INTO bot_inbox(bot,turn,role,slot,kind,body,state,updated_at) VALUES(?,?,?,?,?,?,'waiting',?)",
                params![
                    bot,
                    turn,
                    role,
                    slot,
                    kind,
                    json!({"text":text}).to_string(),
                    now
                ],
            )?;
            if answer {
                state(&tx, &turn, "running", now)?;
            }
            tx.commit()?;
            self.append_item(&turn, ItemKind::UserMessage, None, &json!({"text":text}))?;
            return self.get_turn(&turn);
        }
        if s.engine != engine {
            s = self.add_session_for_agent(task, &engine)?;
        }
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO bot_tasks(task,bot,remote,trace,created_as) VALUES(?,?,0,NULL,?)",
            params![task, bot, role],
        )?;
        let now = now_ms();
        let turn = new_id();
        let ordinal: i64 = tx.query_row(
            "SELECT coalesce(max(ordinal),0)+1 FROM turns WHERE session_id=?",
            [&s.id],
            |r| r.get(0),
        )?;
        let intent = if fresh {
            "fresh_context"
        } else if ordinal == 1 {
            "start"
        } else {
            "follow_up"
        };
        tx.execute("UPDATE sessions SET workspace_mode='remote_bot',cwd=NULL,branch=NULL,base_commit=NULL WHERE id=?",[&s.id])?;
        tx.execute("INSERT INTO turns(id,session_id,ordinal,intent,status,prompt,created_at,updated_at,origin_device) VALUES(?,?,?,?,'queued',?,?,?,?)",params![turn,s.id,ordinal,intent,text,now,now,self.device_id])?;
        tx.execute(
            "UPDATE tasks SET status='active',last_activity_at=?,updated_at=? WHERE id=?",
            params![now, now, task],
        )?;
        tx.execute(
            "INSERT INTO bot_turn_state(turn,task,bot,role,readonly) VALUES(?,?,?,?,?)",
            params![turn, task, bot, role, readonly],
        )?;
        tx.execute("INSERT INTO bot_inbox(bot,turn,role,slot,kind,body,state,updated_at) VALUES(?,?,?,?,?,?,'waiting',?)",params![bot,turn,role,slot,format!("turn.{intent}"),json!({"text":text,"task_id":task,"read_only":readonly,"remote_url":remote,"origin_trace_id":turn,"dispatch_chain":[bot],"hop_count":1}).to_string(),now])?;
        tx.commit()?;
        if readonly {
            self.append_item(
                &turn,
                ItemKind::Notice,
                None,
                &json!({"type":"phase","read_only":true}),
            )?;
        }
        self.append_item(&turn, ItemKind::UserMessage, None, &json!({"text":text}))?;
        self.get_turn(&turn)
    }
    pub fn bot_pull(&self, bot: &str, role: Option<&str>, after: i64) -> Result<Vec<Value>> {
        self.bot_pull_ex(bot, role, after, 20, true, false, 60_000)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn bot_pull_ex(
        &self,
        bot: &str,
        role: Option<&str>,
        after: i64,
        limit: i64,
        peek: bool,
        take: bool,
        lease_ms: i64,
    ) -> Result<Vec<Value>> {
        let now = now_ms();
        self.conn.execute(
            "UPDATE external_bots SET last_seen=?1 WHERE id=?2 AND enabled AND coalesce(last_seen,0)<?1-15000",
            params![now, bot],
        )?;
        // 到期未 ACK 的 taken 租约自动释放回 waiting，防止消费者崩溃丢消息
        self.conn.execute(
            "UPDATE bot_inbox SET state='waiting',taken_until=NULL,updated_at=?1 WHERE bot=?2 AND state='taken' AND taken_until IS NOT NULL AND taken_until<=?1",
            params![now, bot],
        )?;
        let cap = limit.clamp(1, 50);
        let state_cond = if take && !peek {
            "i.state='waiting'"
        } else {
            "i.state IN ('waiting','taken') AND NOT i.acked"
        };
        let sql = format!(
            "SELECT json_object('cmd_seq',seq,'turn_id',turn,'kind',kind,'as_role',role,'route_slot',slot,'body',json(body),'state',state,'delivery_count',delivery_count)
             FROM bot_inbox i
             WHERE bot=?1 AND {state_cond} AND seq>?2 AND (?3 IS NULL OR i.kind='room.speak' OR role=?3)
               AND EXISTS(
                 SELECT 1 FROM external_bots b
                 WHERE b.id=i.bot AND b.enabled=1 AND (
                   i.kind='room.speak' OR b.all_projects=1 OR EXISTS(
                     SELECT 1 FROM external_bot_projects p
                     WHERE p.bot=i.bot AND p.slot=i.slot AND EXISTS(SELECT 1 FROM projects WHERE id=p.project AND deleted_at IS NULL)
                   )
                 )
               )
             ORDER BY
               CASE
                 WHEN kind='turn.stop' THEN 0
                 WHEN kind='turn.steer' THEN 1
                 WHEN kind='turn.answer' THEN 2
                 WHEN kind LIKE 'turn.%' THEN 3
                 WHEN kind LIKE 'news.%' THEN 4
                 ELSE 5
               END,
               seq ASC
             LIMIT ?4"
        );
        let mut items = rows(&mut self.conn.prepare(&sql)?, params![bot, after, role, cap])?;
        if take && !peek && !items.is_empty() {
            let until = now + lease_ms.clamp(5_000, 600_000);
            for item in &mut items {
                if let Some(seq) = item["cmd_seq"].as_i64() {
                    self.conn.execute(
                        "UPDATE bot_inbox SET state='taken',taken_until=?1,delivery_count=delivery_count+1,updated_at=?2 WHERE bot=?3 AND seq=?4 AND state='waiting'",
                        params![until, now, bot, seq],
                    )?;
                    item["state"] = json!("taken");
                    item["delivery_count"] = json!(item["delivery_count"].as_i64().unwrap_or(0) + 1);
                }
            }
        }
        Ok(items)
    }
    pub fn bot_ack(&mut self, bot: &str, seq: i64) -> Result<String> {
        let mut turns = self.bot_ack_ex(bot, &[seq], "handled", None)?;
        turns.pop().ok_or_else(denied)
    }
    /// 批量幂等 6 态确认（`handled` | `held` | `refused`）。
    pub fn bot_ack_ex(
        &mut self,
        bot: &str,
        seqs: &[i64],
        final_state: &str,
        note: Option<&str>,
    ) -> Result<Vec<String>> {
        if seqs.is_empty() || !matches!(final_state, "handled" | "held" | "refused") {
            return Err(denied());
        }
        let clean_note = note
            .map(clean)
            .map(|s| s.chars().take(500).collect::<String>())
            .filter(|s| !s.trim().is_empty());
        let now = now_ms();
        let tx = self.conn.transaction()?;
        let mut turns = Vec::with_capacity(seqs.len());
        for &seq in seqs {
            let (turn, kind, cur_state): (String, String, String) = tx
                .query_row(
                    "SELECT turn,kind,state FROM bot_inbox WHERE bot=? AND seq=?",
                    params![bot, seq],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(|_| denied())?;
            if cur_state == final_state {
                // 重复 ACK 同终态幂等放行
                turns.push(turn);
                continue;
            }
            if !matches!(cur_state.as_str(), "waiting" | "taken") {
                return Err(denied());
            }
            tx.execute(
                "UPDATE bot_inbox SET acked=1,state=?1,taken_until=NULL,ack_note=?2,updated_at=?3 WHERE bot=?4 AND seq=?5",
                params![final_state, clean_note, now, bot, seq],
            )?;
            let is_turn_start = matches!(
                kind.as_str(),
                "turn.start" | "turn.follow_up" | "turn.fresh_context"
            );
            if is_turn_start
                && final_state == "handled"
                && tx
                    .prepare("SELECT 1 FROM turns WHERE id=? AND status='queued'")?
                    .exists([&turn])?
            {
                state(&tx, &turn, "running", now)?;
            } else if is_turn_start
                && final_state == "refused"
                && tx
                    .prepare("SELECT 1 FROM bot_turn_state WHERE turn=? AND NOT terminal")?
                    .exists([&turn])?
            {
                state(&tx, &turn, "failed", now)?;
            }
            turns.push(turn);
        }
        tx.commit()?;
        Ok(turns)
    }
    /// 消费失败/临时故障退回 `waiting` 等待重试。
    pub fn bot_nack(&mut self, bot: &str, seqs: &[i64]) -> Result<usize> {
        let now = now_ms();
        let tx = self.conn.transaction()?;
        let mut released = 0usize;
        for &seq in seqs {
            released += tx.execute(
                "UPDATE bot_inbox SET state='waiting',taken_until=NULL,updated_at=?1 WHERE bot=?2 AND seq=?3 AND state='taken'",
                params![now, bot, seq],
            )?;
        }
        tx.commit()?;
        Ok(released)
    }
    pub fn bot_inbox_status(&self, bot: &str, seqs: &[i64]) -> Result<Vec<Value>> {
        let mut out = Vec::with_capacity(seqs.len());
        let mut st = self.conn.prepare(
            "SELECT json_object('cmd_seq',seq,'turn_id',turn,'kind',kind,'state',state,'delivery_count',delivery_count,'ack_note',ack_note,'updated_at',updated_at) FROM bot_inbox WHERE bot=?1 AND seq=?2",
        )?;
        for &seq in seqs {
            if let Some(raw) = st
                .query_row(params![bot, seq], |r| r.get::<_, String>(0))
                .optional()?
            {
                out.push(serde_json::from_str(&raw)?);
            }
        }
        Ok(out)
    }
    /// 写入结构化富上下文 `SessionNews`（`news.turn_done` / `news.question_asked` / `news.approval_needed` / `news.turn_failed` / `news.turn_interrupted`）。
    pub fn bot_enqueue_news(
        &self,
        bot: &str,
        task_id: &str,
        turn_id: &str,
        kind: &str,
        body: &Value,
    ) -> Result<Option<i64>> {
        let t = match self.get_task(task_id) {
            Ok(t) => t,
            Err(_) => return Ok(None),
        };
        let Some(project_id) = t.project_id.as_deref() else {
            return Ok(None);
        };
        let Ok(slot) = self.bot_grant(bot, project_id, true) else {
            return Ok(None);
        };
        let role = self
            .bot_remote_info(task_id)?
            .and_then(|(_, r)| r);
        let mut scrubbed = body.clone();
        scrub_json(&mut scrubbed);
        let now = now_ms();
        self.conn.execute(
            "INSERT INTO bot_inbox(bot,turn,role,slot,kind,body,state,updated_at,hub_pushed) VALUES(?,?,?,?,?,?,'waiting',?,0)",
            params![bot, turn_id, role, slot, kind, scrubbed.to_string(), now],
        )?;
        Ok(Some(self.conn.last_insert_rowid()))
    }
    pub fn bot_inbox_unpushed(&self, bot: &str, limit: i64) -> Result<Vec<Value>> {
        rows(
            &mut self.conn.prepare(
                "SELECT json_object('cmd_seq',seq,'turn_id',turn,'kind',kind,'as_role',role,'route_slot',slot,'body',json(body),'state',state) FROM bot_inbox WHERE bot=?1 AND hub_pushed=0 AND state='waiting' ORDER BY seq ASC LIMIT ?2",
            )?,
            params![bot, limit.clamp(1, 50)],
        )
    }
    pub fn bot_inbox_mark_pushed(&self, seqs: &[i64]) -> Result<()> {
        for &seq in seqs {
            self.conn
                .execute("UPDATE bot_inbox SET hub_pushed=1 WHERE seq=?", [seq])?;
        }
        Ok(())
    }
    pub fn bot_event(
        &mut self,
        bot: &str,
        turn: &str,
        seq: i64,
        kind: &str,
        payload: &Value,
    ) -> Result<String> {
        let (task, _) = self.bot_event_ex(bot, turn, Some(seq), None, kind, payload)?;
        Ok(task)
    }
    /// 支持可选 `seq`（未传则按事务自动递增）与 `event_id` 幂等去重的事件上报。
    pub fn bot_event_ex(
        &mut self,
        bot: &str,
        turn: &str,
        seq: Option<i64>,
        event_id: Option<&str>,
        kind: &str,
        payload: &Value,
    ) -> Result<(String, i64)> {
        let (task,last,frozen,readonly):(String,i64,bool,bool)=self.conn.query_row("SELECT b.task,event_seq,frozen IS NOT NULL,readonly FROM bot_turn_state b JOIN tasks t ON b.task=t.id JOIN external_bots eb ON eb.id=b.bot WHERE b.bot=? AND turn=? AND NOT terminal AND t.deleted_at IS NULL AND (eb.all_projects=1 OR EXISTS(SELECT 1 FROM external_bot_projects p WHERE p.project=t.project_id AND p.bot=b.bot AND EXISTS(SELECT 1 FROM projects WHERE id=p.project AND deleted_at IS NULL)))",params![bot,turn],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).map_err(|_|denied())?;
        if let Some(eid) = event_id.filter(|s| !s.trim().is_empty())
            && let Some(prev_seq) = self
                .conn
                .query_row(
                    "SELECT seq FROM bot_event_dedup WHERE turn_id=? AND event_id=?",
                    params![turn, eid],
                    |r| r.get::<_, i64>(0),
                )
                .optional()?
        {
            return Ok((task, prev_seq));
        }
        let assigned_seq = match seq {
            Some(n) if n > 0 => {
                if n <= last {
                    return Ok((task, n));
                }
                if n != last + 1 {
                    return Err(denied());
                }
                n
            }
            _ => last + 1,
        };
        if frozen && kind != "interrupted" || self.get_turn(turn)?.status == TurnStatus::Queued {
            return Err(denied());
        }
        let status = match kind {
            "question" => "waiting_input",
            "completed" => "completed",
            "failed" => "failed",
            "interrupted" => "interrupted",
            "progress" | "item" | "plan" | "heartbeat" => "",
            _ => return Err(denied()),
        };
        let mut value = payload.clone();
        scrub_json(&mut value);
        if !value.is_object() {
            return Err(denied());
        }
        if let Some(u) = value.get("usage").filter(|_| kind == "completed") {
            let n = |k: &str| u[k].as_i64().unwrap_or_default().clamp(0, 1_000_000_000);
            self.set_turn_usage(
                &TurnUsage {
                    turn_id: turn.into(),
                    model: u["model"].as_str().map(str::to_owned),
                    input: n("input"),
                    output: n("output"),
                    cached: n("cached"),
                    reasoning: n("reasoning"),
                    total: n("total").max(n("input") + n("output")),
                    calls: n("calls"),
                    cache_write: u["cache_write"].as_u64().map(|_| n("cache_write")),
                    effort: u["effort"].as_str().map(str::to_owned),
                    ..Default::default()
                },
                usage::UsageEvidence {
                    cache_read: u["cached"].as_u64().is_some(),
                    calls_exact: u["calls"].as_u64().is_some(),
                    effort_reported: u["effort"].is_string(),
                },
            )?;
        }
        if kind != "heartbeat" {
            let k = match kind {
                "plan" => ItemKind::Todo,
                "failed" => ItemKind::Error,
                "question" => ItemKind::Notice,
                _ => ItemKind::AgentMessage,
            };
            value["type"] = json!(format!("bot_{kind}"));
            self.append_item(turn, k, Some(&format!("bot:{turn}:{assigned_seq}")), &value)?;
        }
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE bot_turn_state SET event_seq=?,lease=? WHERE turn=?",
            params![assigned_seq, now_ms() + 180000, turn],
        )?;
        if let Some(eid) = event_id.filter(|s| !s.trim().is_empty()) {
            tx.execute(
                "INSERT OR IGNORE INTO bot_event_dedup(turn_id,event_id,seq) VALUES(?,?,?)",
                params![turn, eid, assigned_seq],
            )?;
        }
        tx.execute(
            "UPDATE bot_inbox SET acked=1,state='handled' WHERE turn=? AND kind='turn.ping' AND NOT acked",
            [turn],
        )?;
        if !status.is_empty() {
            state(&tx, turn, status, now_ms())?;
        }
        if readonly && kind == "completed" {
            tx.execute("UPDATE tasks SET status='attention' WHERE id=?", [&task])?;
        }
        tx.commit()?;
        Ok((task, assigned_seq))
    }
    pub fn bot_stop(&mut self, task: &str) -> Result<Option<String>> {
        let tx = self.conn.transaction()?;
        let Some((turn,queued))=tx.query_row("SELECT turn,status='queued' FROM bot_turn_state JOIN turns ON turn=id WHERE task=? AND NOT terminal",[task],|r|Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?))).optional()? else{return Ok(None)};
        let now = now_ms();
        if queued {
            state(&tx, &turn, "interrupted", now)?;
        } else if tx.execute(
            "UPDATE bot_turn_state SET frozen=? WHERE turn=? AND frozen IS NULL",
            params![now, turn],
        )? == 1
        {
            tx.execute("UPDATE bot_inbox SET acked=1,state='handled' WHERE turn=?", [&turn])?;
            tx.execute("INSERT INTO bot_inbox(bot,turn,role,slot,kind,body,state,updated_at) SELECT bot,turn,role,slot,'turn.stop','{}','waiting',?2 FROM bot_inbox WHERE turn=?1 LIMIT 1",params![turn,now])?;
        }
        tx.commit()?;
        Ok(Some(turn))
    }
    pub fn bot_tick(&mut self) -> Result<Vec<String>> {
        let tx = self.conn.transaction()?;
        // At most one probe per expired lease, even across restarts.
        let now = now_ms();
        tx.execute(
            "INSERT INTO bot_inbox(bot,turn,role,slot,kind,body,state,updated_at)
            SELECT b.bot,b.turn,b.role,p.slot,'turn.ping','{}','waiting',?1
            FROM bot_turn_state b JOIN tasks t ON b.task=t.id
            JOIN external_bot_projects p ON p.bot=b.bot AND p.project=t.project_id
            WHERE NOT b.terminal AND b.frozen IS NULL AND b.lease<=?1 AND b.probed IS NOT b.lease",
            [now],
        )?;
        tx.execute("UPDATE bot_turn_state SET probed=lease WHERE NOT terminal AND frozen IS NULL AND lease<=? AND probed IS NOT lease",[now])?;
        let ids = tx
            .prepare(
                "SELECT turn FROM bot_turn_state WHERE NOT terminal AND (frozen<=? OR lease<=?)",
            )?
            .query_map(params![now_ms() - 9500, now_ms() - 86400000], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for id in &ids {
            state(&tx, id, "interrupted", now_ms())?;
        }
        tx.commit()?;
        Ok(ids)
    }
    pub fn bot_archive(&self, task: &str) -> Result<()> {
        self.conn.execute("INSERT INTO bot_inbox(bot,turn,role,slot,kind,body,state,updated_at) SELECT bot,turn,role,slot,'task.archive',json_object('task_id',?1),'waiting',?2 FROM bot_inbox WHERE turn IN (SELECT turn FROM bot_turn_state WHERE task=?1 AND terminal) ORDER BY seq DESC LIMIT 1",params![task,now_ms()])?;
        Ok(())
    }
    pub fn bot_revoke(&mut self, id: &str) -> Result<BotStopTargets> {
        let tx = self.conn.transaction()?;
        let active_remote_tasks = tx
            .prepare("SELECT bt.task FROM bot_tasks bt JOIN tasks t ON t.id=bt.task WHERE bt.bot=? AND bt.remote=1 AND t.deleted_at IS NULL AND t.archived_at IS NULL AND t.status IN ('active','attention')")?
            .query_map([id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let stopped_turns = tx
            .prepare("SELECT turn FROM bot_turn_state WHERE bot=? AND NOT terminal")?
            .query_map([id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for turn in &stopped_turns {
            state(&tx, turn, "interrupted", now_ms())?;
        }
        tx.execute("DELETE FROM bot_receipts WHERE id LIKE ? || ':%'", [id])?;
        tx.execute("DELETE FROM bot_inbox WHERE bot=?", [id])?;
        tx.execute("DELETE FROM bot_wake_history WHERE bot_id=?", [id])?;
        tx.execute("DELETE FROM external_bots WHERE id=?", [id])?;
        tx.commit()?;
        Ok(BotStopTargets {
            stopped_turns,
            active_remote_tasks,
        })
    }
    #[allow(clippy::too_many_arguments)]
    pub fn bot_record_wake_ring(
        &self,
        bot_id: &str,
        as_role: Option<&str>,
        intent: &str,
        status_code: Option<i64>,
        latency_ms: Option<i64>,
        ok: bool,
        error: Option<&str>,
    ) -> Result<()> {
        let clean_err = error.map(clean).map(|s| s.chars().take(240).collect::<String>());
        self.conn.execute(
            "INSERT INTO bot_wake_history(id,bot_id,as_role,intent,status_code,latency_ms,ok,error,created_at) VALUES(?,?,?,?,?,?,?,?,?)",
            params![new_id(), bot_id, as_role, intent, status_code, latency_ms, ok, clean_err, now_ms()],
        )?;
        self.conn.execute(
            "DELETE FROM bot_wake_history WHERE bot_id=?1 AND id NOT IN (SELECT id FROM bot_wake_history WHERE bot_id=?1 ORDER BY created_at DESC LIMIT 20)",
            [bot_id],
        )?;
        Ok(())
    }
    pub fn bot_wake_history(&self, bot_id: &str, limit: i64) -> Result<Vec<Value>> {
        rows(
            &mut self.conn.prepare(
                "SELECT json_object('id',id,'as_role',as_role,'intent',intent,'status_code',status_code,'latency_ms',latency_ms,'ok',ok,'error',error,'created_at',created_at) FROM bot_wake_history WHERE bot_id=?1 ORDER BY created_at DESC LIMIT ?2",
            )?,
            params![bot_id, limit.clamp(1, 20)],
        )
    }
}
fn scrub_json(v: &mut Value) {
    match v {
        Value::String(s) => *s = clean(s),
        Value::Object(m) => m.values_mut().for_each(scrub_json),
        Value::Array(a) => a.iter_mut().for_each(scrub_json),
        _ => {}
    }
}
fn state(tx: &Transaction, turn: &str, status: &str, now: i64) -> Result<()> {
    let (task, session) = match status {
        "running" => ("active", "running"),
        "waiting_input" => ("attention", "waiting_input"),
        "completed" => ("done", "idle"),
        "failed" => ("attention", "idle"),
        _ => ("stopped", "idle"),
    };
    let end = session == "idle";
    if tx.execute(
        "UPDATE bot_turn_state SET terminal=?,lease=? WHERE turn=? AND NOT terminal",
        params![end, now + 180000, turn],
    )? != 1
    {
        return Err(denied());
    }
    tx.execute("UPDATE turns SET status=?1,started_at=CASE WHEN ?1='running' THEN coalesce(started_at,?2) ELSE started_at END,ended_at=CASE WHEN ?3 THEN coalesce((SELECT frozen FROM bot_turn_state WHERE turn=?4),?2) END,updated_at=?2 WHERE id=?4",params![status,now,end,turn])?;
    super::usage::settle_runs(tx);
    tx.execute("UPDATE sessions SET status=?,updated_at=? WHERE id=(SELECT session_id FROM turns WHERE id=?)",params![session,now,turn])?;
    tx.execute("UPDATE tasks SET status=?,updated_at=?,last_activity_at=? WHERE id=(SELECT task FROM bot_turn_state WHERE turn=?)",params![task,now,now,turn])?;
    if end {
        tx.execute(
            "UPDATE bot_inbox SET acked=1,state='handled' WHERE turn=? AND kind!='turn.stop' AND state IN ('waiting','taken')",
            [turn],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_lifecycle() {
        let mut s = Store::open_in_memory().unwrap();
        let pid = s.add_project("p", "/tmp/p", None).unwrap().project.id;
        let bot = new_id();
        s.bot_invite(
            &bot,
            "local",
            None,
            "owner",
            "ticket",
            std::slice::from_ref(&pid),
            false,
        )
        .unwrap();
        let code = s
            .bot_claim(
                &bot,
                "ticket",
                "peer",
                &hash("token"),
                &json!({"name":"Muse","sub_roles":["ops"]}),
            )
            .unwrap();
        // 同公钥幂等重试返回相同 SAS；不同公钥抢占必须被拒绝
        assert_eq!(
            s.bot_claim(
                &bot,
                "ticket",
                "peer",
                &hash("token"),
                &json!({"name":"Muse","sub_roles":["ops"]})
            )
            .unwrap(),
            code
        );
        assert!(
            s.bot_claim(
                &bot,
                "ticket",
                "hijack-peer",
                &hash("token"),
                &json!({"name":"Evil"})
            )
            .is_err()
        );
        assert!(s.bot_auth(&bot, "token").is_err());
        s.bot_confirm(&bot, &code).unwrap();
        assert!(s.bot_grant(&bot, &pid, true).is_err());
        let task = s
            .create_task(
                &serde_json::from_value(json!({"project_id":pid,"engine":format!("bot:{bot}")}))
                    .unwrap(),
            )
            .unwrap()
            .task
            .id;
        let t = s
            .bot_dispatch(&task, &bot, "hi /Users/alice/x", Some("ops"), false, false)
            .unwrap();
        assert_eq!(t.started_at, None);
        let wakes = s.bot_wakes().unwrap();
        assert_eq!(wakes.len(), 1);
        assert!(!json!(wakes).to_string().contains(&pid));
        assert!(!json!(wakes).to_string().contains("alice"));
        s.bot_woken(&wakes[0]).unwrap();
        assert!(s.bot_wakes().unwrap().is_empty());
        let inbox = s.bot_pull(&bot, Some("ops"), 0).unwrap();
        assert!(!json!(inbox).to_string().contains("alice"));
        s.bot_ack(&bot, inbox[0]["cmd_seq"].as_i64().unwrap())
            .unwrap();
        assert!(s.get_turn(&t.id).unwrap().started_at.is_some());
        s.conn
            .execute("UPDATE bot_turn_state SET lease=lease-181000", [])
            .unwrap();
        s.bot_tick().unwrap();
        s.bot_tick().unwrap();
        let probes = s.bot_pull(&bot, None, 0).unwrap();
        assert_eq!(probes.len(), 1);
        assert_eq!(probes[0]["kind"], "turn.ping");
        for _ in 0..2 {
            s.bot_event(&bot, &t.id, 1, "question", &json!({"text":"ok?"}))
                .unwrap();
        }
        assert_eq!(s.get_task(&task).unwrap().status, TaskStatus::Attention);
        s.bot_dispatch(&task, &bot, "yes", None, false, false)
            .unwrap();
        assert_eq!(s.bot_pull(&bot, None, 0).unwrap()[0]["kind"], "turn.answer");
        s.bot_stop(&task).unwrap();
        s.conn
            .execute("UPDATE bot_turn_state SET frozen=frozen-10000", [])
            .unwrap();
        s.bot_tick().unwrap();
        assert!(
            s.bot_event(&bot, &t.id, 2, "completed", &json!({}))
                .is_err()
        );
        assert_eq!(s.get_turn(&t.id).unwrap().status, TurnStatus::Interrupted);
        assert!(
            !serde_json::to_string(&s.export_since(0).unwrap())
                .unwrap()
                .contains(&task)
        );
        s.bot_rotate(&bot, &hash("next")).unwrap();
        assert!(s.bot_auth(&bot, "token").is_ok());
        assert!(s.bot_auth(&bot, "next").is_ok());
        assert!(s.bot_auth(&bot, "token").is_err());
        let pending = s
            .bot_dispatch(&task, &bot, "another", None, false, false)
            .unwrap();
        assert!(s.unfinished_local_turns().unwrap().is_empty());
        let other = s.add_project("q", "/tmp/q", None).unwrap().project.id;
        let perm_targets = s.bot_permissions(&bot, &[other.clone()], false).unwrap();
        assert_eq!(perm_targets.stopped_turns, vec![pending.id.clone()]);
        assert!(s.bot_pull(&bot, None, 0).unwrap().is_empty());
        assert_eq!(
            s.get_turn(&pending.id).unwrap().status,
            TurnStatus::Interrupted
        );
        // 反向派活任务在权限收紧和吊销时都会被识别以便立即收敛
        s.bot_permissions(&bot, &[other.clone()], true).unwrap();
        let remote_task = s
            .create_task(&serde_json::from_value(json!({"project_id":other,"engine":"codex"})).unwrap())
            .unwrap()
            .task
            .id;
        s.set_task_status(&remote_task, TaskStatus::Active).unwrap();
        s.bot_mark_remote(&remote_task, &bot, "trace-remote-1").unwrap();
        let off_targets = s.bot_permissions(&bot, &[other.clone()], false).unwrap();
        assert_eq!(off_targets.active_remote_tasks, vec![remote_task.clone()]);
        assert!(s.bot_grant(&bot, &other, true).is_err());

        // 已软删项目不可授权，也不可继续通过白名单校验
        s.conn
            .execute(
                "UPDATE projects SET deleted_at=? WHERE id=?",
                params![now_ms(), other],
            )
            .unwrap();
        assert!(s.bot_grant(&bot, &other, false).is_err());
        assert!(s.bot_permissions(&bot, &[other], false).is_err());

        let revoke_targets = s.bot_revoke(&bot).unwrap();
        assert_eq!(revoke_targets.active_remote_tasks, vec![remote_task]);
        assert!(s.bot_auth(&bot, "token").is_err());
    }

    #[test]
    fn v2_inbox_six_state_lease_auto_seq_and_one_click_auth() {
        let mut s = Store::open_in_memory().unwrap();
        let pid = s.add_project("alpha", "/tmp/alpha", None).unwrap().project.id;
        let bot = new_id();
        let dev_pub = "a".repeat(128);
        let bot_pub = "b".repeat(128);

        // 第 2 台设备一键授权已存在的账号级 Bot（免 CLI 配对）
        let ver = s
            .bot_authorize_existing(
                &bot,
                "https://hub.example.com",
                "sp-team",
                &dev_pub,
                &bot_pub,
                "Muse",
                std::slice::from_ref(&pid),
                true,
                false,
                None,
                "auto",
            )
            .unwrap();
        assert_eq!(ver, 1);
        let list = s.bots().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["mode"], "hub_v2");
        assert_eq!(list[0]["enabled"], 1);
        assert!(list[0]["fingerprint"].as_str().unwrap().contains(' '));

        // 派活后支持 take 租约 -> nack 退回 -> 幂等 handled ACK -> 自动 seq 去重
        let task = s
            .create_task(
                &serde_json::from_value(json!({"project_id":pid,"engine":format!("bot:{bot}")}))
                    .unwrap(),
            )
            .unwrap()
            .task
            .id;
        let turn = s
            .bot_dispatch(&task, &bot, "run check", Some("dyn-role"), false, false)
            .unwrap();

        let taken = s.bot_pull_ex(&bot, Some("dyn-role"), 0, 10, false, true, 60_000).unwrap();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0]["state"], "taken");
        let seq = taken[0]["cmd_seq"].as_i64().unwrap();
        // 已租出，二次 take 不重复交付
        assert!(s.bot_pull_ex(&bot, Some("dyn-role"), 0, 10, false, true, 60_000).unwrap().is_empty());
        // nack 退回 waiting 后可重新领取
        assert_eq!(s.bot_nack(&bot, &[seq]).unwrap(), 1);
        let retaken = s.bot_pull_ex(&bot, Some("dyn-role"), 0, 10, false, true, 60_000).unwrap();
        assert_eq!(retaken.len(), 1);
        assert_eq!(retaken[0]["delivery_count"], 2);

        // 批量幂等 ACK（重复调用同终态恒成功）
        s.bot_ack_ex(&bot, &[seq], "handled", None).unwrap();
        s.bot_ack_ex(&bot, &[seq], "handled", None).unwrap();
        let st = s.bot_inbox_status(&bot, &[seq]).unwrap();
        assert_eq!(st[0]["state"], "handled");

        // 自动事件序号 + event_id 幂等去重
        let (_, s1) = s
            .bot_event_ex(&bot, &turn.id, None, Some("ev-1"), "progress", &json!({"text":"step1"}))
            .unwrap();
        let (_, s1_dup) = s
            .bot_event_ex(&bot, &turn.id, None, Some("ev-1"), "progress", &json!({"text":"step1"}))
            .unwrap();
        assert_eq!(s1, 1);
        assert_eq!(s1_dup, 1);
        let (_, s2) = s
            .bot_event_ex(&bot, &turn.id, None, Some("ev-2"), "completed", &json!({"text":"done"}))
            .unwrap();
        assert_eq!(s2, 2);

        // refused ACK 立即收敛 queued 回合而非干等超时
        let turn2 = s
            .bot_dispatch(&task, &bot, "denied work", Some("dyn-role"), false, false)
            .unwrap();
        let msg2 = s.bot_pull_ex(&bot, None, 0, 10, false, true, 60_000).unwrap();
        let seq2 = msg2[0]["cmd_seq"].as_i64().unwrap();
        s.bot_ack_ex(&bot, &[seq2], "refused", Some("handler rejected")).unwrap();
        assert_eq!(s.get_turn(&turn2.id).unwrap().status, TurnStatus::Failed);
        assert_eq!(s.bot_inbox_status(&bot, &[seq2]).unwrap()[0]["state"], "refused");

        // 富上下文 SessionNews 写入与 Wake 历史留痕
        let rtask = s
            .create_task(&serde_json::from_value(json!({"project_id":pid,"engine":"codex"})).unwrap())
            .unwrap()
            .task
            .id;
        s.bot_mark_remote_with_as(&rtask, &bot, "trace-news-1", Some("ops-sub")).unwrap();
        let news_seq = s
            .bot_enqueue_news(
                &bot,
                &rtask,
                "turn-x",
                "news.approval_needed",
                &json!({"task_id": rtask, "summary": "run cargo test /Users/alice/x"}),
            )
            .unwrap()
            .unwrap();
        let unpushed = s.bot_inbox_unpushed(&bot, 10).unwrap();
        assert!(unpushed.iter().any(|u| u["cmd_seq"] == news_seq && u["as_role"] == "ops-sub"));
        assert!(!json!(unpushed).to_string().contains("alice"));
        s.bot_inbox_mark_pushed(&[news_seq]).unwrap();
        assert!(s.bot_inbox_unpushed(&bot, 10).unwrap().is_empty());

        s.bot_record_wake_ring(&bot, Some("ops-sub"), "news.approval_needed", Some(200), Some(42), true, None)
            .unwrap();
        let hist = s.bot_wake_history(&bot, 10).unwrap();
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0]["status_code"], 200);
    }

    #[test]
    fn sas_verify_cancel_prune_touch_seen_and_max_runtime_mode() {
        let mut s = Store::open_in_memory().unwrap();
        let pid = s.add_project("alpha", "/tmp/alpha", None).unwrap().project.id;

        // 1. 取消未确认邀请与自动清理过期邀请
        let pending_id = new_id();
        s.bot_invite_v2(
            &pending_id,
            "127.0.0.1",
            None,
            "owner-pub",
            "tkt-pending",
            std::slice::from_ref(&pid),
            true,
            false,
            Some(&["codex".into()]),
            "supervised",
            "direct",
        )
        .unwrap();
        // 未 claim 时 verify_sas 明确提示尚未收到 Bot 连接
        assert!(s.bot_verify_sas(&pending_id, "123456").is_err());
        assert!(s.bot_cancel_invite(&pending_id).unwrap());
        assert!(s.bots().unwrap().is_empty());

        // 过期未确认记录可被 bot_prune_expired 清理
        let exp_id = new_id();
        s.bot_invite(&exp_id, "127.0.0.1", None, "owner-pub", "tkt-exp", std::slice::from_ref(&pid), false)
            .unwrap();
        s.conn
            .execute("UPDATE external_bots SET expires=? WHERE id=?", params![now_ms() - 1000, exp_id])
            .unwrap();
        assert_eq!(s.bot_prune_expired().unwrap(), 1);

        // 2. SAS 校验支持空格格式（123 456）、不提前写 enabled=1、支持 touch_seen 与 supervised 上限
        let bot = new_id();
        s.bot_invite_v2(
            &bot,
            "127.0.0.1",
            None,
            "owner-pub-2",
            "tkt-ok",
            std::slice::from_ref(&pid),
            true,
            false,
            Some(&["codex".into()]),
            "supervised",
            "direct",
        )
        .unwrap();
        let code = s
            .bot_claim(&bot, "tkt-ok", "peer-pub-2", &hash("tok-ok"), &json!({"name": "Muse"}))
            .unwrap();
        assert!(s.bot_verify_sas(&bot, "000000").is_err());
        let spaced = format!("{} {}", &code[..3], &code[3..]);
        assert_eq!(s.bot_verify_sas(&bot, &spaced).unwrap(), code);
        // verify_sas 绝不提前把 enabled 改 1
        assert_eq!(s.bots().unwrap()[0]["enabled"], 0);
        s.bot_confirm(&bot, &spaced).unwrap();
        assert_eq!(s.bots().unwrap()[0]["enabled"], 1);
        // 已绑定 Bot 不可被 bot_cancel_invite 误删
        assert!(!s.bot_cancel_invite(&bot).unwrap());

        // touch_seen 更新真实活跃时间
        let ts = now_ms();
        s.bot_touch_seen(&bot, ts).unwrap();
        assert_eq!(s.bots().unwrap()[0]["seen"], ts);

        // remote task 读取 supervised 上限
        let rtask = s
            .create_task(&serde_json::from_value(json!({"project_id": pid, "engine": "codex"})).unwrap())
            .unwrap()
            .task
            .id;
        s.bot_mark_remote(&rtask, &bot, "trace-sup").unwrap();
        assert_eq!(s.bot_remote_max_mode(&rtask).unwrap().as_deref(), Some("supervised"));

        // 30 分钟一次性唤醒票据：查询、单次原子消费、重复消费拒绝与主动清除
        let raw_ticket = "wake-ticket-demo-0123456789abcdef";
        let exp = s.bot_wake_ticket(&bot, raw_ticket).unwrap();
        assert!(exp > now_ms());
        assert_eq!(s.bot_wake_ticket_status(&bot).unwrap(), Some(exp));
        let (found_id, found_name, found_fp, found_exp) =
            s.bot_wake_ticket_lookup(raw_ticket).unwrap().expect("ticket lookup");
        assert_eq!(found_id, bot);
        assert_eq!(found_name, "Muse");
        assert!(found_fp.is_some());
        assert_eq!(found_exp, exp);
        assert_eq!(s.bot_wake_ticket_consume(raw_ticket).unwrap(), bot);
        assert!(s.bot_wake_ticket_lookup(raw_ticket).unwrap().is_none());
        assert!(s.bot_wake_ticket_status(&bot).unwrap().is_none());
        assert!(s.bot_wake_ticket_consume(raw_ticket).is_err());

        // 重新签发后主动清除
        let raw_ticket2 = "wake-ticket-demo-fedcba9876543210";
        s.bot_wake_ticket(&bot, raw_ticket2).unwrap();
        assert!(s.bot_wake_ticket_status(&bot).unwrap().is_some());
        s.bot_wake_ticket_clear(&bot).unwrap();
        assert!(s.bot_wake_ticket_lookup(raw_ticket2).unwrap().is_none());
        assert!(s.bot_wake_ticket_status(&bot).unwrap().is_none());
    }

    #[test]
    fn bot_concurrent_tasks_not_limited_by_own_or_all_caps() {
        let mut s = Store::open_in_memory().unwrap();
        let pid = s.add_project("alpha", "/tmp/alpha", None).unwrap().project.id;

        let mut bots = Vec::new();
        for idx in 0..4 {
            let bot = new_id();
            let ticket = format!("tkt-{idx}");
            let token = format!("tok-{idx}");
            let peer = format!("peer-{idx}");
            s.bot_invite(
                &bot,
                "127.0.0.1",
                None,
                "owner-pub",
                &ticket,
                std::slice::from_ref(&pid),
                true,
            )
            .unwrap();
            let code = s
                .bot_claim(&bot, &ticket, &peer, &hash(&token), &json!({"name": format!("Bot{idx}")}))
                .unwrap();
            s.bot_confirm(&bot, &code).unwrap();
            bots.push(bot);
        }

        // 单 Bot 并发超过 3 个且跨 Bot 总并发超过 12 个（共 16 个活跃任务）均应放行
        for (b_idx, bot) in bots.iter().enumerate() {
            for t_idx in 0..4 {
                let task = s
                    .create_task(
                        &serde_json::from_value(json!({
                            "project_id": pid,
                            "engine": format!("bot:{bot}")
                        }))
                        .unwrap(),
                    )
                    .unwrap()
                    .task
                    .id;
                let turn = s
                    .bot_dispatch(&task, bot, &format!("work-{b_idx}-{t_idx}"), None, false, false)
                    .unwrap();
                assert_eq!(turn.status, TurnStatus::Queued);
            }
        }

        // 再叠加反向派活活跃任务也应正常登记与继续派发
        let rtask = s
            .create_task(&serde_json::from_value(json!({"project_id": pid, "engine": "codex"})).unwrap())
            .unwrap()
            .task
            .id;
        s.set_task_status(&rtask, TaskStatus::Active).unwrap();
        s.bot_mark_remote(&rtask, &bots[0], "trace-unbounded-1").unwrap();

        let extra = s
            .create_task(
                &serde_json::from_value(json!({
                    "project_id": pid,
                    "engine": format!("bot:{}", bots[0])
                }))
                .unwrap(),
            )
            .unwrap()
            .task
            .id;
        s.bot_dispatch(&extra, &bots[0], "work-extra", None, false, false)
            .unwrap();
    }

    #[test]
    fn bot_auth_failure_reports_auth_not_rate_limit() {
        let mut s = Store::open_in_memory().unwrap();
        let pid = s.add_project("alpha", "/tmp/alpha", None).unwrap().project.id;
        let bot = new_id();
        s.bot_invite(&bot, "127.0.0.1", None, "owner-pub", "tkt-auth", std::slice::from_ref(&pid), true)
            .unwrap();
        let code = s
            .bot_claim(&bot, "tkt-auth", "peer-auth", &hash("tok-auth"), &json!({"name": "Muse"}))
            .unwrap();
        s.bot_confirm(&bot, &code).unwrap();

        let auth_err = s.bot_auth(&bot, "wrong-tok").unwrap_err().to_string();
        assert!(auth_err.contains("鉴权失效"), "unexpected auth_err: {auth_err}");
        assert!(!auth_err.contains("并发") && !auth_err.contains("限流"));
    }
}

impl Store {
    /// 为已绑定 Bot 签发 30 分钟一次性唤醒票据（覆盖旧票据），返回过期时间戳（ms）。
    pub fn bot_wake_ticket(&self, bot: &str, ticket: &str) -> Result<i64> {
        let expires = now_ms() + 1_800_000;
        if self.conn.execute(
            "UPDATE external_bots SET wake_ticket=?,wake_expires=? WHERE id=? AND enabled=1",
            params![hash(ticket), expires, bot],
        )? != 1
        {
            return Err(denied());
        }
        Ok(expires)
    }
    /// 按明文一次性票据查询尚未过期的 Bot 信息（bot_id, bot_name, fingerprint, wake_expires）。
    pub fn bot_wake_ticket_lookup(
        &self,
        ticket: &str,
    ) -> Result<Option<(String, String, Option<String>, i64)>> {
        if ticket.trim().is_empty() {
            return Ok(None);
        }
        let row = self
            .conn
            .query_row(
                "SELECT id, profile, peer, wake_expires FROM external_bots
                 WHERE wake_ticket=?1 AND enabled=1 AND wake_expires>?2",
                params![hash(ticket), now_ms()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?;
        Ok(row.map(|(id, profile_raw, peer, expires)| {
            let name = serde_json::from_str::<Value>(&profile_raw)
                .ok()
                .and_then(|v| v["name"].as_str().map(str::to_owned))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "Bot".into());
            let fp = peer.as_deref().map(fingerprint);
            (id, name, fp, expires)
        }))
    }
    /// 原子消费一次性唤醒票据（单次有效）并返回归属 `bot_id`。
    pub fn bot_wake_ticket_consume(&self, ticket: &str) -> Result<String> {
        let digest = hash(ticket);
        let now = now_ms();
        let tx = self.conn.unchecked_transaction()?;
        let bot_id: String = tx
            .query_row(
                "SELECT id FROM external_bots WHERE wake_ticket=?1 AND enabled=1 AND wake_expires>?2",
                params![&digest, now],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(denied)?;
        if tx.execute(
            "UPDATE external_bots SET wake_ticket=NULL,wake_expires=NULL WHERE id=?1 AND wake_ticket=?2 AND wake_expires>?3",
            params![&bot_id, &digest, now],
        )? != 1
        {
            return Err(denied());
        }
        tx.commit()?;
        Ok(bot_id)
    }
    /// 主动清除/作废某 Bot 当前尚未消费的一次性唤醒票据。
    pub fn bot_wake_ticket_clear(&self, bot: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE external_bots SET wake_ticket=NULL,wake_expires=NULL WHERE id=?",
            [bot],
        )?;
        Ok(())
    }
    /// 查询某 Bot 当前是否存在未过期的唤醒票据（返回过期毫秒时间戳）。
    pub fn bot_wake_ticket_status(&self, bot: &str) -> Result<Option<i64>> {
        let exp: Option<i64> = self
            .conn
            .query_row(
                "SELECT wake_expires FROM external_bots WHERE id=?1 AND enabled=1 AND wake_ticket IS NOT NULL AND wake_expires>?2",
                params![bot, now_ms()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(exp)
    }
    pub fn bot_use_ticket(&self, bot: &str, ticket: &str) -> Result<()> {
        if self.conn.execute("UPDATE external_bots SET wake_ticket=NULL,wake_expires=NULL WHERE id=? AND wake_ticket=? AND wake_expires>?",params![bot,hash(ticket),now_ms()])?!=1{return Err(denied())}
        Ok(())
    }
    pub fn bot_wakes(&self) -> Result<Vec<Value>> {
        rows(&mut self.conn.prepare("SELECT json_object('bot_id',bot,'route_slot',slot,'as_role',role,'target_kind',CASE WHEN kind LIKE 'owner.%' THEN 'owner' ELSE 'bot' END,'intent',kind,'latest_seq',max(seq),'pending_count',count(*)) FROM bot_inbox WHERE NOT acked AND NOT woken GROUP BY bot,slot,role,kind")?,[])
    }
    pub fn bot_woken(&self, v: &Value) -> Result<()> {
        self.conn.execute("UPDATE bot_inbox SET woken=1 WHERE bot=? AND slot=? AND role IS ? AND kind=? AND seq<=?",params![v["bot_id"].as_str(),v["route_slot"].as_str(),v["as_role"].as_str(),v["intent"].as_str(),v["latest_seq"].as_i64()])?;
        Ok(())
    }
    pub fn bot_seq(&self, bot: &str, turn: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT event_seq FROM bot_turn_state WHERE bot=? AND turn=?",
            params![bot, turn],
            |r| r.get(0),
        )?)
    }
    pub fn bot_live(&self, bot: &str, turn: &str) -> Result<String> {
        Ok(self.conn.query_row("SELECT b.task FROM bot_turn_state b JOIN turns t ON b.turn=t.id JOIN tasks k ON k.id=b.task JOIN projects p ON p.id=k.project_id WHERE b.bot=? AND b.turn=? AND NOT b.terminal AND b.frozen IS NULL AND t.status='running' AND k.deleted_at IS NULL AND p.deleted_at IS NULL",params![bot,turn],|r|r.get(0))?)
    }
    pub fn bot_times(&self) -> Result<Vec<Value>> {
        rows(&mut self.conn.prepare("SELECT json_object('task',task,'frozen',frozen,'lease',lease) FROM bot_turn_state WHERE NOT terminal")?,[])
    }
}
