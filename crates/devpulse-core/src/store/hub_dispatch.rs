//! 团队飞书派活的本机关联与结果待发队列（仅本机，不进 `change_log`，不存任何令牌）。
//!
//! 关联表记录「哪条派活由本机哪个任务承接」，断网或重启后仍能对账；
//! 队列里的回报按写入顺序发送，Hub 明确接收后才删除。

use rusqlite::{OptionalExtension, Row, params};
use serde_json::Value;

use super::{Result, Store};
use crate::ids::{new_id, now_ms};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS hub_dispatch_links (
  dispatch_id  TEXT PRIMARY KEY,
  space_id     TEXT NOT NULL,
  task_id      TEXT,
  project_name TEXT,
  phase        TEXT NOT NULL CHECK (phase IN ('claiming','starting','active','paused','awaiting')),
  read_only    INTEGER NOT NULL DEFAULT 1,
  created_at   INTEGER NOT NULL,
  updated_at   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_hub_dispatch_links_task ON hub_dispatch_links(task_id);
CREATE TABLE IF NOT EXISTS hub_dispatch_outbox (
  seq          INTEGER PRIMARY KEY AUTOINCREMENT,
  id           TEXT NOT NULL UNIQUE,
  space_id     TEXT NOT NULL,
  dispatch_id  TEXT NOT NULL,
  op           TEXT NOT NULL CHECK (op IN ('bind-task','result')),
  payload_json TEXT NOT NULL,
  attempts     INTEGER NOT NULL DEFAULT 0,
  last_error   TEXT,
  created_at   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_hub_dispatch_outbox_space ON hub_dispatch_outbox(space_id, seq);
"#;

/// 派活在本机的阶段：领取中 → 建任务中 → 执行中 / 护栏暂停 / 分析待确认。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubDispatchLink {
    pub dispatch_id: String,
    pub space_id: String,
    pub task_id: Option<String>,
    pub project_name: Option<String>,
    pub phase: String,
    pub read_only: bool,
    /// 本阶段工作的起点：分析确认后转执行时重新计时，早于它的回合不算本次结果。
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HubDispatchReport {
    pub id: String,
    pub space_id: String,
    pub dispatch_id: String,
    pub op: String,
    pub payload: Value,
    pub attempts: i64,
    pub created_at: i64,
}

fn link(r: &Row) -> rusqlite::Result<HubDispatchLink> {
    Ok(HubDispatchLink {
        dispatch_id: r.get(0)?,
        space_id: r.get(1)?,
        task_id: r.get(2)?,
        project_name: r.get(3)?,
        phase: r.get(4)?,
        read_only: r.get(5)?,
        created_at: r.get(6)?,
    })
}

impl Store {
    /// 登记或更新派活关联。同一任务续接新派活时，旧派活的关联随之移除。
    pub fn hub_dispatch_link_put(&mut self, l: &HubDispatchLink) -> Result<()> {
        let now = now_ms();
        let tx = self.conn.transaction()?;
        if let Some(tid) = &l.task_id {
            tx.execute("DELETE FROM hub_dispatch_links WHERE task_id=?1 AND dispatch_id<>?2", [tid, &l.dispatch_id])?;
        }
        tx.execute(
            "INSERT INTO hub_dispatch_links(dispatch_id,space_id,task_id,project_name,phase,read_only,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
             ON CONFLICT(dispatch_id) DO UPDATE SET task_id=excluded.task_id, project_name=excluded.project_name,
               phase=excluded.phase, read_only=excluded.read_only, updated_at=excluded.updated_at,
               created_at=CASE WHEN hub_dispatch_links.phase='awaiting' AND excluded.phase='active'
                               THEN excluded.created_at ELSE hub_dispatch_links.created_at END",
            params![l.dispatch_id, l.space_id, l.task_id, l.project_name, l.phase, l.read_only, l.created_at, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn hub_dispatch_links(&self) -> Result<Vec<HubDispatchLink>> {
        let mut st = self.conn.prepare(
            "SELECT dispatch_id,space_id,task_id,project_name,phase,read_only,created_at FROM hub_dispatch_links ORDER BY created_at",
        )?;
        let rows = st.query_map([], link)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn hub_dispatch_link_remove(&mut self, dispatch_id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM hub_dispatch_links WHERE dispatch_id=?1", [dispatch_id])?;
        Ok(())
    }

    /// 本机是否已承接该派活，或仍有它的回报没送达（两种情况都不能再次领取）。
    pub fn hub_dispatch_known(&self, dispatch_id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 WHERE EXISTS(SELECT 1 FROM hub_dispatch_links WHERE dispatch_id=?1)
                    OR EXISTS(SELECT 1 FROM hub_dispatch_outbox WHERE dispatch_id=?1)",
                [dispatch_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// 回报入队；`closes_link` 时在同一事务移除关联，避免崩溃后既无关联又无回报。
    pub fn hub_dispatch_report(&mut self, space_id: &str, dispatch_id: &str, op: &str, payload: &Value, closes_link: bool) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO hub_dispatch_outbox(id,space_id,dispatch_id,op,payload_json,created_at) VALUES (?1,?2,?3,?4,?5,?6)",
            params![new_id(), space_id, dispatch_id, op, payload.to_string(), now_ms()],
        )?;
        if closes_link {
            tx.execute("DELETE FROM hub_dispatch_links WHERE dispatch_id=?1", [dispatch_id])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// 按写入顺序读取待发回报。
    pub fn hub_dispatch_reports(&self) -> Result<Vec<HubDispatchReport>> {
        let mut st = self.conn.prepare(
            "SELECT id,space_id,dispatch_id,op,payload_json,attempts,created_at FROM hub_dispatch_outbox ORDER BY seq",
        )?;
        let rows = st.query_map([], |r| {
            let raw: String = r.get(4)?;
            Ok(HubDispatchReport {
                id: r.get(0)?,
                space_id: r.get(1)?,
                dispatch_id: r.get(2)?,
                op: r.get(3)?,
                payload: serde_json::from_str(&raw).unwrap_or(Value::Null),
                attempts: r.get(5)?,
                created_at: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn hub_dispatch_report_done(&mut self, id: &str) -> Result<()> {
        self.conn.execute("DELETE FROM hub_dispatch_outbox WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn hub_dispatch_report_failed(&mut self, id: &str, error: &str) -> Result<()> {
        self.conn
            .execute("UPDATE hub_dispatch_outbox SET attempts=attempts+1, last_error=?1 WHERE id=?2", [error, id])?;
        Ok(())
    }
}

#[test]
fn links_and_reports_survive_reopen_and_close_atomically() {
    let path = std::env::temp_dir().join(format!("dp-hub-dispatch-{}.db", new_id()));
    let l = |id: &str, task: &str| HubDispatchLink {
        dispatch_id: id.into(),
        space_id: "s".into(),
        task_id: Some(task.into()),
        project_name: None,
        phase: "active".into(),
        read_only: false,
        created_at: 1,
    };
    {
        let mut s = Store::open(&path).unwrap();
        s.hub_dispatch_link_put(&l("d1", "t1")).unwrap();
        s.hub_dispatch_link_put(&l("d2", "t1")).unwrap();
        assert_eq!(s.hub_dispatch_links().unwrap(), vec![l("d2", "t1")], "续接派活替换旧关联");
        s.hub_dispatch_report("s", "d2", "bind-task", &serde_json::json!({"task_id":"t1"}), false).unwrap();
        s.hub_dispatch_report("s", "d2", "result", &serde_json::json!({"status":"completed"}), true).unwrap();
    }
    let mut s = Store::open(&path).unwrap();
    assert!(s.hub_dispatch_links().unwrap().is_empty());
    assert!(s.hub_dispatch_known("d2").unwrap(), "未送达前不能再次领取");
    let rows = s.hub_dispatch_reports().unwrap();
    assert_eq!(rows.iter().map(|r| r.op.as_str()).collect::<Vec<_>>(), ["bind-task", "result"]);
    s.hub_dispatch_report_failed(&rows[0].id, "断网").unwrap();
    assert_eq!(s.hub_dispatch_reports().unwrap()[0].attempts, 1);
    for r in rows {
        s.hub_dispatch_report_done(&r.id).unwrap();
    }
    assert!(!s.hub_dispatch_known("d2").unwrap());
    drop(s);
    let _ = std::fs::remove_file(path);
}
