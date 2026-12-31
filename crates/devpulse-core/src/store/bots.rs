use super::*;
use crate::bot::{hash, sas};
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
/// 权限收紧或吊销后需要引擎即时收敛的对象。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BotStopTargets {
    /// 已被数据库置为 interrupted 的外部 Bot 出站回合 ID（需推送 UI 事件）。
    pub stopped_turns: Vec<String>,
    /// 该 Bot 反向发起、仍在运行或等待审批的本机任务 ID（需调用引擎中断并取消待审批项）。
    pub active_remote_tasks: Vec<String>,
}

fn denied() -> StoreError {
    StoreError::Invalid("私人 Bot 未授权或请求已失效".into())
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
        if projects.is_empty() {
            return Err(denied());
        }
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("INSERT INTO external_bots(id,endpoint,hub_space,owner_key,ticket_hash,expires) VALUES(?,?,?,?,?,?)",params![id,endpoint,space,owner,hash(ticket),now_ms()+900000])?;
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
    pub fn bots(&self) -> Result<Vec<Value>> {
        rows(&mut self.conn.prepare("SELECT json_object('id',id,'endpoint',endpoint,'space',hub_space,'owner',owner_key,'peer',peer,'profile',json(profile),'enabled',enabled,'seen',last_seen,'expires',expires,'projects',json((SELECT json_group_array(json_object('id',project,'remote',remote,'slot',slot)) FROM external_bot_projects WHERE bot=b.id))) FROM external_bots b WHERE enabled OR expires>?")?,[now_ms()])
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
        let owner:String=self.conn.query_row("UPDATE external_bots SET peer=?,profile=?,token_hash=?,ticket_hash=NULL WHERE id=? AND ticket_hash=? AND expires>? AND peer IS NULL RETURNING owner_key",params![peer,profile.to_string(),token_hash,id,hash(ticket),now_ms()],|r|r.get(0)).map_err(|_|denied())?;
        Ok(sas(&owner, peer))
    }
    pub fn bot_confirm(&self, id: &str, code: &str) -> Result<()> {
        let (owner, peer): (String, String) = self.conn.query_row(
            "SELECT owner_key,peer FROM external_bots WHERE id=? AND expires>? AND NOT enabled",
            params![id, now_ms()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if sas(&owner, &peer) != code {
            return Err(denied());
        }
        self.conn
            .execute("UPDATE external_bots SET enabled=1 WHERE id=?", [id])?;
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
                "SELECT peer FROM external_bots WHERE id=? AND enabled AND token_hash=?",
                params![id, hash(token)],
                |r| r.get(0),
            )
            .map_err(|_| denied())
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
    pub fn bot_grant(&self, bot: &str, project: &str, remote: bool) -> Result<String> {
        self.ensure_active_project(project)?;
        self.conn.query_row("SELECT slot FROM external_bot_projects JOIN external_bots ON bot=id WHERE enabled AND bot=? AND project=? AND remote>=?",params![bot,project,remote],|r|r.get(0)).map_err(|_|denied())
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
        if projects.is_empty() {
            return Err(denied());
        }
        for pid in projects {
            self.ensure_active_project(pid)?;
        }
        let tx = self.conn.transaction()?;
        tx.execute("UPDATE bot_receipts SET response=json_object('error','permission changed') WHERE id LIKE ? || ':%'",[id])?;
        let active_remote_tasks = tx
            .prepare("SELECT bt.task, t.project_id FROM bot_tasks bt JOIN tasks t ON t.id=bt.task WHERE bt.bot=? AND bt.remote=1 AND t.deleted_at IS NULL AND t.archived_at IS NULL AND t.status IN ('active','attention')")?
            .query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|(_, pid)| !remote || pid.as_deref().is_none_or(|p| !projects.iter().any(|x| x == p)))
            .map(|(tid, _)| tid)
            .collect();
        let old = tx
            .prepare("SELECT project FROM external_bot_projects WHERE bot=?")?
            .query_map([id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut stopped_turns = Vec::new();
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
        if !remote {
            tx.execute(
                "DELETE FROM bot_inbox WHERE bot=? AND kind LIKE 'owner.%'",
                [id],
            )?;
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
        self.conn.execute(
            "INSERT INTO bot_tasks VALUES(?,?,1,?)",
            params![task, bot, trace],
        )?;
        Ok(())
    }
    pub fn bot_limit(&self, bot: &str) -> Result<()> {
        let (all,own):(i64,i64)=self.conn.query_row("SELECT count(*),count(*) FILTER(WHERE bot=?) FROM bot_tasks JOIN tasks ON task=id WHERE status IN ('active','attention') AND archived_at IS NULL AND deleted_at IS NULL AND (remote OR EXISTS(SELECT 1 FROM bot_turn_state b WHERE b.task=tasks.id AND NOT terminal))",[bot],|r|Ok((r.get(0)?,r.get(1)?)))?;
        if own >= 3 || all >= 12 {
            return Err(denied());
        }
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
        let role = role.or_else(|| roles?.first()?.as_str());
        if let Some(name) = role
            && !roles.is_some_and(|a| a.iter().any(|x| x == name))
        {
            return Err(denied());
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
            let tx = self.conn.transaction()?;
            let kind = if answer { "turn.answer" } else { "turn.steer" };
            tx.execute(
                "INSERT INTO bot_inbox(bot,turn,role,slot,kind,body) VALUES(?,?,?,?,?,?)",
                params![
                    bot,
                    turn,
                    role,
                    slot,
                    kind,
                    json!({"text":text}).to_string()
                ],
            )?;
            if answer {
                state(&tx, &turn, "running", now_ms())?;
            }
            tx.commit()?;
            self.append_item(&turn, ItemKind::UserMessage, None, &json!({"text":text}))?;
            return self.get_turn(&turn);
        }
        self.bot_limit(bot)?;
        if s.engine != engine {
            s = self.add_session_for_agent(task, &engine)?;
        }
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO bot_tasks VALUES(?,?,0,NULL)",
            params![task, bot],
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
        tx.execute("INSERT INTO bot_inbox(bot,turn,role,slot,kind,body) VALUES(?,?,?,?,?,?)",params![bot,turn,role,slot,format!("turn.{intent}"),json!({"text":text,"task_id":task,"read_only":readonly,"remote_url":remote,"origin_trace_id":turn,"dispatch_chain":[bot],"hop_count":1}).to_string()])?;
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
        self.conn.execute(
            "UPDATE external_bots SET last_seen=?1 WHERE id=?2 AND enabled AND coalesce(last_seen,0)<?1-15000",
            params![now_ms(), bot],
        )?;
        rows(&mut self.conn.prepare("SELECT json_object('cmd_seq',seq,'turn_id',turn,'kind',kind,'as_role',role,'route_slot',slot,'body',json(body)) FROM bot_inbox i WHERE bot=?1 AND NOT acked AND seq>?2 AND (?3 IS NULL OR role=?3) AND EXISTS(SELECT 1 FROM external_bot_projects p JOIN external_bots b ON b.id=p.bot WHERE p.bot=i.bot AND p.slot=i.slot AND enabled AND EXISTS(SELECT 1 FROM projects WHERE id=p.project AND deleted_at IS NULL)) ORDER BY kind='turn.stop' DESC, kind='turn.steer' DESC,seq LIMIT 3")?,params![bot,after,role])
    }
    pub fn bot_ack(&mut self, bot: &str, seq: i64) -> Result<String> {
        let tx = self.conn.transaction()?;
        let (turn, kind): (String, String) = tx.query_row(
            "UPDATE bot_inbox SET acked=1 WHERE bot=? AND seq=? AND acked=0 RETURNING turn,kind",
            params![bot, seq],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if matches!(
            kind.as_str(),
            "turn.start" | "turn.follow_up" | "turn.fresh_context"
        ) && tx
            .prepare("SELECT 1 FROM turns WHERE id=? AND status='queued'")?
            .exists([&turn])?
        {
            state(&tx, &turn, "running", now_ms())?;
        }
        tx.commit()?;
        Ok(turn)
    }
    pub fn bot_event(
        &mut self,
        bot: &str,
        turn: &str,
        seq: i64,
        kind: &str,
        payload: &Value,
    ) -> Result<String> {
        let (task,last,frozen,readonly):(String,i64,bool,bool)=self.conn.query_row("SELECT b.task,event_seq,frozen IS NOT NULL,readonly FROM bot_turn_state b JOIN tasks t ON b.task=t.id JOIN external_bot_projects p ON p.project=t.project_id AND p.bot=b.bot WHERE b.bot=? AND turn=? AND NOT terminal AND t.deleted_at IS NULL AND EXISTS(SELECT 1 FROM projects WHERE id=p.project AND deleted_at IS NULL)",params![bot,turn],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).map_err(|_|denied())?;
        if seq <= last {
            return Ok(task);
        }
        if seq != last + 1
            || frozen && kind != "interrupted"
            || self.get_turn(turn)?.status == TurnStatus::Queued
        {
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
        fn scrub(v: &mut Value) {
            match v {
                Value::String(s) => *s = clean(s),
                Value::Object(m) => m.values_mut().for_each(scrub),
                Value::Array(a) => a.iter_mut().for_each(scrub),
                _ => {}
            }
        }
        scrub(&mut value);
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
            self.append_item(turn, k, Some(&format!("bot:{turn}:{seq}")), &value)?;
        }
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE bot_turn_state SET event_seq=?,lease=? WHERE turn=?",
            params![seq, now_ms() + 180000, turn],
        )?;
        tx.execute(
            "UPDATE bot_inbox SET acked=1 WHERE turn=? AND kind='turn.ping' AND NOT acked",
            [turn],
        )?;
        if !status.is_empty() {
            state(&tx, turn, status, now_ms())?;
        }
        if readonly && kind == "completed" {
            tx.execute("UPDATE tasks SET status='attention' WHERE id=?", [&task])?;
        }
        tx.commit()?;
        Ok(task)
    }
    pub fn bot_stop(&mut self, task: &str) -> Result<Option<String>> {
        let tx = self.conn.transaction()?;
        let Some((turn,queued))=tx.query_row("SELECT turn,status='queued' FROM bot_turn_state JOIN turns ON turn=id WHERE task=? AND NOT terminal",[task],|r|Ok((r.get::<_,String>(0)?,r.get::<_,bool>(1)?))).optional()? else{return Ok(None)};
        if queued {
            state(&tx, &turn, "interrupted", now_ms())?;
        } else if tx.execute(
            "UPDATE bot_turn_state SET frozen=? WHERE turn=? AND frozen IS NULL",
            params![now_ms(), turn],
        )? == 1
        {
            tx.execute("UPDATE bot_inbox SET acked=1 WHERE turn=?", [&turn])?;
            tx.execute("INSERT INTO bot_inbox(bot,turn,role,slot,kind,body) SELECT bot,turn,role,slot,'turn.stop','{}' FROM bot_inbox WHERE turn=? LIMIT 1",[&turn])?;
        }
        tx.commit()?;
        Ok(Some(turn))
    }
    pub fn bot_tick(&mut self) -> Result<Vec<String>> {
        let tx = self.conn.transaction()?;
        // At most one probe per expired lease, even across restarts.
        let now = now_ms();
        tx.execute(
            "INSERT INTO bot_inbox(bot,turn,role,slot,kind,body)
            SELECT b.bot,b.turn,b.role,p.slot,'turn.ping','{}'
            FROM bot_turn_state b JOIN tasks t ON b.task=t.id
            JOIN external_bot_projects p ON p.bot=b.bot AND p.project=t.project_id
            WHERE NOT b.terminal AND b.frozen IS NULL AND b.lease<=? AND b.probed IS NOT b.lease",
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
        self.conn.execute("INSERT INTO bot_inbox(bot,turn,role,slot,kind,body) SELECT bot,turn,role,slot,'task.archive',json_object('task_id',?1) FROM bot_inbox WHERE turn IN (SELECT turn FROM bot_turn_state WHERE task=?1 AND terminal) ORDER BY seq DESC LIMIT 1",[task])?;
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
        tx.execute("DELETE FROM external_bots WHERE id=?", [id])?;
        tx.commit()?;
        Ok(BotStopTargets {
            stopped_turns,
            active_remote_tasks,
        })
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
    tx.execute("UPDATE sessions SET status=?,updated_at=? WHERE id=(SELECT session_id FROM turns WHERE id=?)",params![session,now,turn])?;
    tx.execute("UPDATE tasks SET status=?,updated_at=?,last_activity_at=? WHERE id=(SELECT task FROM bot_turn_state WHERE turn=?)",params![task,now,now,turn])?;
    if end {
        tx.execute(
            "UPDATE bot_inbox SET acked=1 WHERE turn=? AND kind!='turn.stop'",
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
        assert!(
            s.bot_claim(
                &bot,
                "ticket",
                "peer",
                &hash("token"),
                &json!({"name":"Muse","sub_roles":["ops"]})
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
}

impl Store {
    pub fn bot_wake_ticket(&self, bot: &str, ticket: &str) -> Result<()> {
        if self.conn.execute(
            "UPDATE external_bots SET wake_ticket=?,wake_expires=? WHERE id=? AND enabled",
            params![hash(ticket), now_ms() + 1800000, bot],
        )? != 1
        {
            return Err(denied());
        }
        Ok(())
    }
    pub fn bot_use_ticket(&self, bot: &str, ticket: &str) -> Result<()> {
        if self.conn.execute("UPDATE external_bots SET wake_ticket=NULL WHERE id=? AND wake_ticket=? AND wake_expires>?",params![bot,hash(ticket),now_ms()])?!=1{return Err(denied())}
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
