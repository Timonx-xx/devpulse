//! 会话分叉：把来源任务已结束的回合复制到新任务，来源不做任何改动。

use rusqlite::params;
use serde::{Deserialize, Serialize};

use super::{Result, Store, StoreError, log_change};
use crate::ids::new_id;

/// 分叉来源与待续接的上下文。只存本机 `meta`，不同步。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskFork {
    pub source_task_id: String,
    pub source_title: String,
    pub source_engine: String,
    pub source_cwd: Option<String>,
    /// 来源会话的引擎线程；仅 Codex 用于原生分叉。
    pub source_thread_id: Option<String>,
    /// 原生分叉的截止回合（含），取来源会话最后一个已结束的回合。
    pub last_engine_turn_id: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// 历史上下文尚未送达 Agent。
    pub pending: bool,
    /// 引擎线程已由 Codex 原生分叉，自带完整历史。
    pub native: bool,
}

/// 描述来源回合自身派活过程的提示，对新会话不成立（知识库会重新注入）。
const SKIP_NOTICES: &str = "'knowledge','knowledge_expanded','kb_tool_call','commit_split_hint','context_threshold','quota_exhausted','drift_report'";

fn key(task_id: &str) -> String {
    format!("task_fork:{task_id}")
}

impl Store {
    pub fn task_fork_get(&self, task_id: &str) -> Result<Option<TaskFork>> {
        Ok(self.meta_get(&key(task_id))?.and_then(|v| serde_json::from_str(&v).ok()))
    }

    pub fn task_fork_set(&mut self, task_id: &str, fork: &TaskFork) -> Result<()> {
        let raw = serde_json::to_string(fork)?;
        self.meta_set(&key(task_id), Some(&raw))
    }

    /// 把来源任务已结束的回合及其条目复制到刚建好的 `target` 任务，并登记分叉来源、知识库偏好与需求关联。
    /// 返回复制的回合数；排队或运行中的回合不复制。
    pub fn copy_ended_turns(&mut self, target: &str, fork: &TaskFork) -> Result<usize> {
        let source = fork.source_task_id.as_str();
        let scratch = self.get_task(target)?.scratch;
        let session = self.current_session(target)?.id;
        let raw = serde_json::to_string(fork)?;
        let tx = self.conn.transaction()?;
        if tx.query_row("SELECT EXISTS(SELECT 1 FROM turns WHERE session_id=?1)", [&session], |r| r.get::<_, bool>(0))? {
            return Err(StoreError::Invalid("目标会话已有回合".into()));
        }
        let turns: Vec<String> = {
            let mut st = tx.prepare(
                "SELECT t.id FROM turns t JOIN sessions s ON s.id=t.session_id
                 WHERE s.task_id=?1 AND s.deleted_at IS NULL AND t.status IN ('completed','failed','interrupted')
                 ORDER BY s.created_at, s.id, t.ordinal",
            )?;
            st.query_map([source], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?
        };
        let mut seq = 0i64;
        for (i, old) in turns.iter().enumerate() {
            let id = new_id();
            tx.execute(
                "INSERT INTO turns(id,session_id,ordinal,intent,status,prompt,failure_kind,failure_message,started_at,ended_at,created_at,updated_at,origin_device)
                 SELECT ?1,?2,?3,intent,status,prompt,failure_kind,failure_message,started_at,ended_at,created_at,updated_at,?4 FROM turns WHERE id=?5",
                params![id, session, i as i64 + 1, self.device_id, old],
            )?;
            if !scratch {
                log_change(&tx, "turn", &id, "upsert", 1, &self.device_id)?;
            }
            let items: Vec<String> = {
                let mut st = tx.prepare(&format!(
                    "SELECT id FROM turn_items WHERE turn_id=?1
                       AND NOT (kind='notice' AND COALESCE(json_extract(payload,'$.type'),'') IN ({SKIP_NOTICES})) ORDER BY seq"
                ))?;
                st.query_map([old], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?
            };
            for item in items {
                seq += 1;
                let iid = new_id();
                tx.execute(
                    "INSERT INTO turn_items(id,session_id,turn_id,seq,kind,payload,created_at,origin_device)
                     SELECT ?1,?2,?3,?4,kind,payload,created_at,?5 FROM turn_items WHERE id=?6",
                    params![iid, session, id, seq, self.device_id, item],
                )?;
                if !scratch {
                    log_change(&tx, "turn_item", &iid, "insert", 1, &self.device_id)?;
                }
            }
        }
        tx.execute("UPDATE sessions SET item_seq=?1 WHERE id=?2", params![seq, session])?;
        tx.execute("INSERT OR REPLACE INTO meta(key,value) VALUES (?1,?2)", params![key(target), raw])?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key,value) SELECT 'task_kb_prefs:' || ?1, value FROM meta WHERE key='task_kb_prefs:' || ?2",
            params![target, source],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key,value) SELECT 'task_policy:' || ?1, value FROM meta WHERE key='task_policy:' || ?2",
            params![target, source],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO task_requirement_links(task_id,source,requirement_id,requirement_title,requirement_summary,baseline_doc_path,
               baseline_hash,baseline_snapshot,feishu_item_id,acceptance_criteria_json,allowed_paths_json,forbidden_paths_json,created_at,updated_at)
             SELECT ?1,source,requirement_id,requirement_title,requirement_summary,baseline_doc_path,
               baseline_hash,baseline_snapshot,feishu_item_id,acceptance_criteria_json,allowed_paths_json,forbidden_paths_json,created_at,updated_at
             FROM task_requirement_links WHERE task_id=?2",
            params![target, source],
        )?;
        tx.commit()?;
        Ok(turns.len())
    }
}
