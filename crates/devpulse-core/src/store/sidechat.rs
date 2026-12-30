//! 任务附属的只读边聊：仅本机持久化，不进 `change_log`，随主任务级联删除。

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::{Result, Store, StoreError};
use crate::ids::{new_id, now_ms};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS task_side_chats (
  id                 TEXT PRIMARY KEY,
  task_id            TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  title              TEXT NOT NULL,
  agent              TEXT NOT NULL,
  model              TEXT,
  effort             TEXT,
  context_attachment TEXT,
  created_at         INTEGER NOT NULL,
  updated_at         INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_side_chats_task ON task_side_chats(task_id, updated_at DESC);

CREATE TABLE IF NOT EXISTS task_side_messages (
  id             TEXT PRIMARY KEY,
  chat_id        TEXT NOT NULL REFERENCES task_side_chats(id) ON DELETE CASCADE,
  ordinal        INTEGER NOT NULL,
  role           TEXT NOT NULL CHECK (role IN ('user','assistant')),
  content        TEXT NOT NULL DEFAULT '',
  reasoning      TEXT,
  status         TEXT NOT NULL DEFAULT 'completed'
                 CHECK (status IN ('streaming','completed','interrupted','failed')),
  error          TEXT,
  citations_json TEXT NOT NULL DEFAULT '[]',
  usage_json     TEXT,
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL,
  UNIQUE (chat_id, ordinal)
);
CREATE INDEX IF NOT EXISTS idx_side_msgs_chat ON task_side_messages(chat_id, ordinal ASC);
"#;

const CHAT_SELECT: &str = "SELECT c.id,c.task_id,c.title,c.agent,c.model,c.effort,c.context_attachment,c.created_at,c.updated_at,
  (SELECT COUNT(*) FROM task_side_messages m WHERE m.chat_id=c.id AND m.role='user'),
  EXISTS(SELECT 1 FROM task_side_messages m WHERE m.chat_id=c.id AND m.status='streaming')
  FROM task_side_chats c";
const MSG_SELECT: &str = "SELECT id,chat_id,ordinal,role,content,reasoning,status,error,citations_json,usage_json,created_at,updated_at FROM task_side_messages";

/// 提问时附带的引用（选中的文字或单个文件的改动）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_ordinal: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideChat {
    pub id: String,
    pub task_id: String,
    pub title: String,
    pub agent: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub context: Option<SideContext>,
    pub created_at: i64,
    pub updated_at: i64,
    pub question_count: i64,
    pub streaming: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SideMessage {
    pub id: String,
    pub chat_id: String,
    pub ordinal: i64,
    /// `user` / `assistant`
    pub role: String,
    pub content: String,
    pub reasoning: Option<String>,
    /// `streaming` / `completed` / `interrupted` / `failed`
    pub status: String,
    pub error: Option<String>,
    pub citations: Vec<String>,
    pub usage: Option<serde_json::Value>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone)]
pub struct SideMessageFinish<'a> {
    pub content: &'a str,
    pub reasoning: Option<&'a str>,
    pub status: &'a str,
    pub error: Option<&'a str>,
    pub citations: &'a [String],
    pub usage: Option<&'a serde_json::Value>,
}

fn row_chat(r: &Row<'_>) -> rusqlite::Result<SideChat> {
    let ctx: Option<String> = r.get(6)?;
    Ok(SideChat {
        id: r.get(0)?,
        task_id: r.get(1)?,
        title: r.get(2)?,
        agent: r.get(3)?,
        model: r.get(4)?,
        effort: r.get(5)?,
        context: ctx.and_then(|s| serde_json::from_str(&s).ok()),
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
        question_count: r.get(9)?,
        streaming: r.get(10)?,
    })
}

fn row_msg(r: &Row<'_>) -> rusqlite::Result<SideMessage> {
    let cites: String = r.get(8)?;
    let usage: Option<String> = r.get(9)?;
    Ok(SideMessage {
        id: r.get(0)?,
        chat_id: r.get(1)?,
        ordinal: r.get(2)?,
        role: r.get(3)?,
        content: r.get(4)?,
        reasoning: r.get(5)?,
        status: r.get(6)?,
        error: r.get(7)?,
        citations: serde_json::from_str(&cites).unwrap_or_default(),
        usage: usage.and_then(|s| serde_json::from_str(&s).ok()),
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

/// 应用重启后，上次仍在输出的边聊不可能还活着。
pub(super) fn converge_streaming(conn: &Connection) -> Result<()> {
    conn.execute(
        "UPDATE task_side_messages SET status='interrupted', error=COALESCE(error,'应用重启，只读边聊已中断'), updated_at=?1
         WHERE status='streaming'",
        [now_ms()],
    )?;
    Ok(())
}

impl Store {
    pub fn list_side_chats(&self, task_id: &str) -> Result<Vec<SideChat>> {
        let mut stmt = self.conn.prepare(&format!(
            "{CHAT_SELECT} WHERE c.task_id=?1 ORDER BY c.updated_at DESC, c.id DESC"
        ))?;
        let rows = stmt
            .query_map([task_id], row_chat)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get_side_chat(&self, chat_id: &str) -> Result<SideChat> {
        self.conn
            .query_row(&format!("{CHAT_SELECT} WHERE c.id=?1"), [chat_id], row_chat)
            .optional()?
            .ok_or_else(|| StoreError::Invalid("这条边聊已不存在".into()))
    }

    pub fn side_messages(&self, chat_id: &str) -> Result<Vec<SideMessage>> {
        let mut stmt = self.conn.prepare(&format!(
            "{MSG_SELECT} WHERE chat_id=?1 ORDER BY ordinal ASC"
        ))?;
        let rows = stmt
            .query_map([chat_id], row_msg)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn create_side_chat(
        &mut self,
        task_id: &str,
        title: &str,
        agent: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<SideChat> {
        let id = new_id();
        self.conn.execute(
            "INSERT INTO task_side_chats(id,task_id,title,agent,model,effort,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?7)",
            params![id, task_id, title, agent, model, effort, now_ms()],
        )?;
        self.get_side_chat(&id)
    }

    /// 写入一问一答两条消息（答复先占位为 `streaming`），返回答复消息 ID。同一话题同时只允许一条在输出。
    pub fn begin_side_turn(
        &mut self,
        chat_id: &str,
        question: &str,
        agent: &str,
        model: Option<&str>,
        effort: Option<&str>,
        context: Option<&SideContext>,
    ) -> Result<String> {
        let question = question.trim();
        if question.is_empty() {
            return Err(StoreError::Invalid("请输入要问的内容".into()));
        }
        let ctx = context
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| StoreError::Invalid(e.to_string()))?;
        let now = now_ms();
        let answer_id = new_id();
        let tx = self.conn.transaction()?;
        let busy: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_side_messages WHERE chat_id=?1 AND status='streaming')",
            [chat_id],
            |r| r.get(0),
        )?;
        if busy {
            return Err(StoreError::Invalid(
                "上一条边聊还在回答，请等它结束或先停止".into(),
            ));
        }
        let updated = tx.execute(
            "UPDATE task_side_chats SET agent=?2, model=?3, effort=?4, context_attachment=?5, updated_at=?6 WHERE id=?1",
            params![chat_id, agent, model, effort, ctx, now],
        )?;
        if updated == 0 {
            return Err(StoreError::Invalid("这条边聊已不存在".into()));
        }
        let next: i64 = tx.query_row(
            "SELECT COALESCE(MAX(ordinal),0)+1 FROM task_side_messages WHERE chat_id=?1",
            [chat_id],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO task_side_messages(id,chat_id,ordinal,role,content,status,created_at,updated_at) VALUES (?1,?2,?3,'user',?4,'completed',?5,?5)",
            params![new_id(), chat_id, next, question, now],
        )?;
        tx.execute(
            "INSERT INTO task_side_messages(id,chat_id,ordinal,role,status,created_at,updated_at) VALUES (?1,?2,?3,'assistant','streaming',?4,?4)",
            params![answer_id, chat_id, next + 1, now],
        )?;
        tx.commit()?;
        Ok(answer_id)
    }

    /// 结算答复；仅对仍在输出的消息生效，重复结算或话题已删除时返回 `false`。
    pub fn finish_side_message(
        &mut self,
        message_id: &str,
        fin: SideMessageFinish<'_>,
    ) -> Result<bool> {
        let cites =
            serde_json::to_string(fin.citations).map_err(|e| StoreError::Invalid(e.to_string()))?;
        let usage = fin.usage.map(|u| u.to_string());
        let n = self.conn.execute(
            "UPDATE task_side_messages SET content=?2, reasoning=?3, status=?4, error=?5, citations_json=?6, usage_json=?7, updated_at=?8
             WHERE id=?1 AND status='streaming'",
            params![message_id, fin.content, fin.reasoning, fin.status, fin.error, cites, usage, now_ms()],
        )?;
        Ok(n > 0)
    }

    pub fn delete_side_chat(&mut self, chat_id: &str) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM task_side_chats WHERE id=?1", [chat_id])?
            > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::NewTask;

    fn count(s: &Store, table: &str) -> i64 {
        s.conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn ask_finish_converge_and_cascade_without_change_log() {
        let mut s = Store::open_in_memory().unwrap();
        let project = s
            .add_project("demo", "/tmp/side-demo", None)
            .unwrap()
            .project
            .id;
        let tid = s
            .create_task(&NewTask {
                title: Some("主任务".into()),
                project_id: Some(project),
                ..Default::default()
            })
            .unwrap()
            .task
            .id;
        let before = (
            count(&s, "change_log"),
            count(&s, "turns"),
            count(&s, "turn_items"),
        );

        let chat = s
            .create_side_chat(&tid, "锁顺序", "codex", None, None)
            .unwrap();
        let ctx = SideContext {
            quote: Some("workspace_gate".into()),
            turn_ordinal: Some(2),
            ..Default::default()
        };
        let m1 = s
            .begin_side_turn(
                &chat.id,
                " 会死锁吗？ ",
                "codex",
                Some("mini"),
                None,
                Some(&ctx),
            )
            .unwrap();
        assert!(
            s.begin_side_turn(&chat.id, "再问", "codex", None, None, None)
                .is_err(),
            "输出中不能并发追问"
        );
        assert!(s.get_side_chat(&chat.id).unwrap().streaming);

        let fin = SideMessageFinish {
            content: "不会",
            reasoning: None,
            status: "completed",
            error: None,
            citations: &["src/a.rs".to_string()],
            usage: None,
        };
        assert!(s.finish_side_message(&m1, fin.clone()).unwrap());
        assert!(
            !s.finish_side_message(&m1, fin).unwrap(),
            "重复结算不得覆盖"
        );

        s.begin_side_turn(&chat.id, "那归档呢", "codex", None, None, None)
            .unwrap();
        converge_streaming(&s.conn).unwrap();
        let msgs = s.side_messages(&chat.id).unwrap();
        assert_eq!(
            msgs.iter().map(|m| m.ordinal).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(msgs[0].content, "会死锁吗？");
        assert_eq!(msgs[1].citations, ["src/a.rs"]);
        assert_eq!(msgs[3].status, "interrupted");
        assert!(msgs[3].error.as_deref().unwrap().contains("重启"));
        assert_eq!(s.get_side_chat(&chat.id).unwrap().question_count, 2);

        assert_eq!(
            (
                count(&s, "change_log"),
                count(&s, "turns"),
                count(&s, "turn_items")
            ),
            before,
            "边聊不得写同步日志或主会话"
        );
        s.delete_task(&tid).unwrap();
        assert_eq!(count(&s, "task_side_chats"), 0);
        assert_eq!(count(&s, "task_side_messages"), 0);
    }
}
