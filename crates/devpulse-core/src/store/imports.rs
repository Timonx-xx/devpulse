//! 导入本机 Claude Code / Codex 原生会话。历史正文只进本机库，不写 `change_log`；
//! 任务与会话元数据按新建任务的规则登记，续聊产生的新回合在其他设备上才有归属。
use super::*;

pub const SCHEMA: &str = r#"
CREATE TABLE imported_sessions(
 engine TEXT NOT NULL,
 thread_id TEXT NOT NULL,
 task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
 imported_at INTEGER NOT NULL,
 PRIMARY KEY(engine,thread_id)
);
"#;

#[derive(Debug, Clone, Default)]
pub struct ImportedTurn {
    pub prompt: String,
    /// 依次为该轮的 Agent 回复。
    pub replies: Vec<String>,
    pub started_at: i64,
    pub ended_at: i64,
}

pub struct ImportSession<'a> {
    pub engine: &'a str,
    pub thread_id: &'a str,
    pub project_id: &'a str,
    pub cwd: &'a str,
    pub branch: Option<&'a str>,
    pub title: &'a str,
    pub turns: &'a [ImportedTurn],
}

impl Store {
    /// 已有任务占用的原生线程（导入过的，或本来就由本应用发起的）。
    pub fn known_threads(&self, engine: &str) -> Result<std::collections::HashMap<String, String>> {
        let mut st = self.conn.prepare(
            "SELECT s.engine_thread_id,s.task_id FROM sessions s JOIN tasks t ON t.id=s.task_id
             WHERE s.engine=?1 AND s.engine_thread_id IS NOT NULL AND t.deleted_at IS NULL",
        )?;
        let rows = st.query_map([engine], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// 写入一条原生会话；同一线程已存在时返回既有任务，不重复导入。
    pub fn import_session(&mut self, s: &ImportSession) -> Result<(String, bool)> {
        if s.turns.is_empty() {
            return Err(StoreError::Invalid("该会话没有可导入的对话".into()));
        }
        if !valid_engine_id(s.engine) || s.thread_id.is_empty() {
            return Err(StoreError::Invalid("无效的原生会话".into()));
        }
        if let Some(task) = self.known_threads(s.engine)?.remove(s.thread_id) {
            return Ok((task, false));
        }
        let space = self.get_project(s.project_id)?.project.space_id;
        let (first, last) = (s.turns[0].started_at, s.turns[s.turns.len() - 1].ended_at);
        let (task, session) = (new_id(), new_id());
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO tasks(id,space_id,project_id,title,title_source,status,scratch,last_activity_at,created_at,updated_at,origin_device)
             VALUES(?1,?2,?3,?4,'auto','done',0,?5,?6,?5,?7)",
            params![task, space, s.project_id, s.title, last, first, self.device_id],
        )?;
        tx.execute(
            "INSERT INTO sessions(id,task_id,engine,engine_thread_id,exec_device,workspace_mode,cwd,branch,status,created_at,updated_at,origin_device)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,'idle',?9,?10,?5)",
            params![session, task, s.engine, s.thread_id, self.device_id, WorkspaceMode::InPlace.as_str(), s.cwd, s.branch, first, last],
        )?;
        log_change(&tx, "task", &task, "upsert", 1, &self.device_id)?;
        log_change(&tx, "session", &session, "upsert", 1, &self.device_id)?;
        if space == self.local_space_id {
            crate::sync::record_initial_task_base(&tx, &task, Some(s.project_id), s.title, &self.device_id, first)?;
        }
        let mut seq = 0i64;
        for (i, t) in s.turns.iter().enumerate() {
            let turn = new_id();
            tx.execute(
                "INSERT INTO turns(id,session_id,ordinal,intent,status,prompt,started_at,ended_at,created_at,updated_at,origin_device)
                 VALUES(?1,?2,?3,?4,'completed',?5,?6,?7,?6,?7,?8)",
                params![turn, session, i as i64 + 1, if i == 0 { "start" } else { "follow_up" }, t.prompt, t.started_at, t.ended_at.max(t.started_at), self.device_id],
            )?;
            let items = std::iter::once((ItemKind::UserMessage, &t.prompt, t.started_at))
                .chain(t.replies.iter().map(|r| (ItemKind::AgentMessage, r, t.ended_at)));
            for (kind, text, at) in items {
                seq += 1;
                tx.execute(
                    "INSERT INTO turn_items(id,session_id,turn_id,seq,kind,payload,created_at,origin_device) VALUES(?,?,?,?,?,?,?,?)",
                    params![new_id(), session, turn, seq, kind.as_str(), serde_json::json!({"text": text}).to_string(), at, self.device_id],
                )?;
            }
        }
        tx.execute("UPDATE sessions SET item_seq=? WHERE id=?", params![seq, session])?;
        tx.execute("INSERT OR REPLACE INTO imported_sessions VALUES(?,?,?,?)", params![s.engine, s.thread_id, task, now_ms()])?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key,value) VALUES(?,?)",
            params![format!("task_source:{task}"), serde_json::json!({"kind": "native_import", "name": s.engine}).to_string()],
        )?;
        tx.commit()?;
        Ok((task, true))
    }
}
