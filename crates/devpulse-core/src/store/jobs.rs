//! 作业登记：Agent 在本机启动的命令与子智能体。仅本机表，不进 `change_log`，永不同步。

use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::{Result, Store, StoreError};
use crate::ids::{new_id, now_ms};

pub const SCHEMA: &str = r#"
CREATE TABLE task_jobs (
  id            TEXT PRIMARY KEY,
  task_id       TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  session_id    TEXT NOT NULL,
  turn_id       TEXT NOT NULL,
  item_key      TEXT NOT NULL,
  engine_job_id TEXT,
  kind          TEXT NOT NULL,
  title         TEXT NOT NULL,
  command       TEXT NOT NULL,
  background    INTEGER NOT NULL DEFAULT 0,
  status        TEXT NOT NULL CHECK (status IN ('running','completed','failed','stopped')),
  exit_code     INTEGER,
  output        TEXT NOT NULL DEFAULT '',
  output_path   TEXT,
  started_at    INTEGER NOT NULL,
  ended_at      INTEGER,
  UNIQUE (session_id, item_key)
);
CREATE INDEX idx_task_jobs_task ON task_jobs(task_id, started_at DESC);
CREATE INDEX idx_task_jobs_running ON task_jobs(session_id) WHERE status='running';
"#;

/// 单个任务最多返回的作业条数（运行中的始终优先）。
pub const LIST_LIMIT: i64 = 500;

const SELECT: &str = "SELECT id,task_id,session_id,turn_id,item_key,engine_job_id,kind,title,command,background,status,exit_code,output_path,started_at,ended_at FROM task_jobs";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Running,
    Completed,
    Failed,
    Stopped,
}

impl JobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "running" => Self::Running,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            _ => Self::Stopped,
        }
    }
}

/// 一条作业记录。输出单独按需读取，不随列表返回。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskJob {
    pub id: String,
    pub task_id: String,
    pub session_id: String,
    pub turn_id: String,
    /// 引擎侧条目 ID（codex item id / Claude tool_use id / ACP toolCallId），会话内唯一。
    #[serde(skip)]
    pub item_key: String,
    /// 引擎侧后台任务 ID，用于接收完成通知与单独停止。
    #[serde(skip)]
    pub engine_job_id: Option<String>,
    /// `command` / `subagent`
    pub kind: String,
    pub title: String,
    pub command: String,
    /// 已脱离当前回合在后台运行。
    pub background: bool,
    pub status: JobStatus,
    pub exit_code: Option<i64>,
    #[serde(skip)]
    pub output_path: Option<String>,
    pub started_at: i64,
    pub ended_at: Option<i64>,
}

pub struct NewJob<'a> {
    pub task_id: &'a str,
    pub session_id: &'a str,
    pub turn_id: &'a str,
    pub item_key: &'a str,
    pub kind: &'a str,
    pub title: &'a str,
    pub command: &'a str,
    pub background: bool,
}

fn from_row(r: &Row) -> rusqlite::Result<TaskJob> {
    Ok(TaskJob {
        id: r.get(0)?,
        task_id: r.get(1)?,
        session_id: r.get(2)?,
        turn_id: r.get(3)?,
        item_key: r.get(4)?,
        engine_job_id: r.get(5)?,
        kind: r.get(6)?,
        title: r.get(7)?,
        command: r.get(8)?,
        background: r.get(9)?,
        status: JobStatus::parse(&r.get::<_, String>(10)?),
        exit_code: r.get(11)?,
        output_path: r.get(12)?,
        started_at: r.get(13)?,
        ended_at: r.get(14)?,
    })
}

impl Store {
    /// 登记一条运行中的作业；同一引擎条目重复上报时返回 `None`。
    pub fn job_start(&mut self, j: &NewJob) -> Result<Option<TaskJob>> {
        let id = new_id();
        let n = self.conn.execute(
            "INSERT INTO task_jobs(id,task_id,session_id,turn_id,item_key,kind,title,command,background,status,started_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'running',?10) ON CONFLICT(session_id,item_key) DO NOTHING",
            params![id, j.task_id, j.session_id, j.turn_id, j.item_key, j.kind, j.title, j.command, j.background, now_ms()],
        )?;
        if n == 0 { Ok(None) } else { self.job_get(&id).map(Some) }
    }

    pub fn job_get(&self, id: &str) -> Result<TaskJob> {
        self.conn
            .query_row(&format!("{SELECT} WHERE id=?1"), [id], from_row)
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("job {id}")))
    }

    /// 按会话内的引擎条目 ID 或后台任务 ID 查找。
    pub fn job_find(&self, session_id: &str, key: &str) -> Result<Option<TaskJob>> {
        Ok(self
            .conn
            .query_row(
                &format!("{SELECT} WHERE session_id=?1 AND (item_key=?2 OR engine_job_id=?2) LIMIT 1"),
                params![session_id, key],
                from_row,
            )
            .optional()?)
    }

    pub fn jobs_of_task(&self, task_id: &str) -> Result<Vec<TaskJob>> {
        let mut st = self
            .conn
            .prepare(&format!("{SELECT} WHERE task_id=?1 ORDER BY (status='running') DESC, started_at DESC, id DESC LIMIT ?2"))?;
        let rows = st.query_map(params![task_id, LIST_LIMIT], from_row)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    pub fn jobs_running_in_session(&self, session_id: &str) -> Result<Vec<TaskJob>> {
        let mut st = self.conn.prepare(&format!("{SELECT} WHERE session_id=?1 AND status='running' ORDER BY id"))?;
        let rows = st.query_map([session_id], from_row)?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// 标记为后台运行，并补记引擎侧任务 ID 与输出文件。
    pub fn job_set_background(&mut self, id: &str, engine_job_id: Option<&str>, output_path: Option<&str>) -> Result<TaskJob> {
        self.conn.execute(
            "UPDATE task_jobs SET background=1, engine_job_id=COALESCE(?2,engine_job_id), output_path=COALESCE(?3,output_path) WHERE id=?1",
            params![id, engine_job_id, output_path],
        )?;
        self.job_get(id)
    }

    /// 结束作业。已有明确结果（完成 / 失败）的不再改写，被兜底标为停止的允许由迟到的真实结果纠正。
    pub fn job_finish(
        &mut self,
        id: &str,
        status: JobStatus,
        exit_code: Option<i64>,
        output: &str,
        duration_ms: Option<i64>,
    ) -> Result<Option<TaskJob>> {
        let n = self.conn.execute(
            "UPDATE task_jobs SET status=?2, exit_code=?3, output=?4,
               ended_at=CASE WHEN ?5 IS NULL THEN ?6 ELSE MIN(started_at+?5,?6) END
             WHERE id=?1 AND status IN ('running','stopped')",
            params![id, status.as_str(), exit_code, output, duration_ms.map(|d| d.max(0)), now_ms()],
        )?;
        if n == 0 { Ok(None) } else { self.job_get(id).map(Some) }
    }

    pub fn job_output(&self, id: &str) -> Result<String> {
        self.conn
            .query_row("SELECT output FROM task_jobs WHERE id=?1", [id], |r| r.get(0))
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("job {id}")))
    }
}
