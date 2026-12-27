//! 会话文本高亮标记（复刻 Hermesh 选字标记）：仅本机持久化，不进 `change_log`，随任务级联删除。

use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::{Result, Store, StoreError};
use crate::ids::{new_id, now_ms};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS task_highlights (
  id            TEXT PRIMARY KEY,
  task_id       TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  turn_id       TEXT NOT NULL,
  item_id       TEXT NOT NULL,
  turn_ordinal  INTEGER NOT NULL DEFAULT 1,
  source_role   TEXT NOT NULL CHECK (source_role IN ('user', 'agent')),
  agent_id      TEXT,
  quote         TEXT NOT NULL,
  prefix        TEXT NOT NULL DEFAULT '',
  suffix        TEXT NOT NULL DEFAULT '',
  start_offset  INTEGER NOT NULL DEFAULT 0,
  end_offset    INTEGER NOT NULL DEFAULT 0,
  color         TEXT NOT NULL DEFAULT 'amber',
  created_at    INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_task_highlights_task ON task_highlights(task_id, created_at ASC);
"#;

const SELECT: &str = "SELECT id,task_id,turn_id,item_id,turn_ordinal,source_role,agent_id,quote,prefix,suffix,start_offset,end_offset,color,created_at FROM task_highlights";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskHighlight {
    pub id: String,
    pub task_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub turn_ordinal: i64,
    /// `user` 或 `agent`
    pub source_role: String,
    pub agent_id: Option<String>,
    pub quote: String,
    pub prefix: String,
    pub suffix: String,
    pub start_offset: i64,
    pub end_offset: i64,
    pub color: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewTaskHighlight {
    pub task_id: String,
    pub turn_id: String,
    pub item_id: String,
    #[serde(default = "default_turn_ordinal")]
    pub turn_ordinal: i64,
    pub source_role: String,
    #[serde(default)]
    pub agent_id: Option<String>,
    pub quote: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub suffix: String,
    #[serde(default)]
    pub start_offset: i64,
    #[serde(default)]
    pub end_offset: i64,
    #[serde(default = "default_color")]
    pub color: String,
}

fn default_turn_ordinal() -> i64 {
    1
}

fn default_color() -> String {
    "amber".to_string()
}

fn row_highlight(r: &Row<'_>) -> rusqlite::Result<TaskHighlight> {
    Ok(TaskHighlight {
        id: r.get(0)?,
        task_id: r.get(1)?,
        turn_id: r.get(2)?,
        item_id: r.get(3)?,
        turn_ordinal: r.get(4)?,
        source_role: r.get(5)?,
        agent_id: r.get(6)?,
        quote: r.get(7)?,
        prefix: r.get(8)?,
        suffix: r.get(9)?,
        start_offset: r.get(10)?,
        end_offset: r.get(11)?,
        color: r.get(12)?,
        created_at: r.get(13)?,
    })
}

fn trim_context(s: &str, max_chars: usize, from_end: bool) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        return s.to_string();
    }
    if from_end {
        chars[chars.len() - max_chars..].iter().collect()
    } else {
        chars[..max_chars].iter().collect()
    }
}

impl Store {
    /// 列出任务全部持久化高亮标记，按轮次与创建时间升序返回。
    pub fn list_task_highlights(&self, task_id: &str) -> Result<Vec<TaskHighlight>> {
        let mut stmt = self.conn.prepare(&format!(
            "{SELECT} WHERE task_id=?1 ORDER BY turn_ordinal ASC, start_offset ASC, created_at ASC"
        ))?;
        let rows = stmt
            .query_map([task_id], row_highlight)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 新增一条会话高亮标记；若同位置同内容已存在则幂等返回既有记录。
    pub fn add_task_highlight(&mut self, input: NewTaskHighlight) -> Result<TaskHighlight> {
        let quote = input.quote.trim().to_string();
        if quote.is_empty() {
            return Err(StoreError::Invalid("标记内容不能为空".into()));
        }
        let source_role = match input.source_role.as_str() {
            "user" => "user".to_string(),
            "agent" => "agent".to_string(),
            other => return Err(StoreError::Invalid(format!("不支持的来源角色: {other}"))),
        };
        let color = if input.color.trim().is_empty() {
            "amber".to_string()
        } else {
            input.color.trim().to_string()
        };
        let start_offset = input.start_offset.max(0);
        let end_offset = input.end_offset.max(start_offset);
        let turn_ordinal = input.turn_ordinal.max(1);

        if let Some(existing) = self
            .conn
            .query_row(
                &format!(
                    "{SELECT} WHERE task_id=?1 AND turn_id=?2 AND item_id=?3 AND start_offset=?4 AND end_offset=?5 AND quote=?6 LIMIT 1"
                ),
                params![
                    input.task_id,
                    input.turn_id,
                    input.item_id,
                    start_offset,
                    end_offset,
                    quote
                ],
                row_highlight,
            )
            .optional()?
        {
            return Ok(existing);
        }

        let item = TaskHighlight {
            id: new_id(),
            task_id: input.task_id,
            turn_id: input.turn_id,
            item_id: input.item_id,
            turn_ordinal,
            source_role,
            agent_id: input.agent_id.filter(|s| !s.trim().is_empty()),
            quote,
            prefix: trim_context(&input.prefix, 48, true),
            suffix: trim_context(&input.suffix, 48, false),
            start_offset,
            end_offset,
            color,
            created_at: now_ms(),
        };

        self.conn.execute(
            "INSERT INTO task_highlights(id,task_id,turn_id,item_id,turn_ordinal,source_role,agent_id,quote,prefix,suffix,start_offset,end_offset,color,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
            params![
                item.id,
                item.task_id,
                item.turn_id,
                item.item_id,
                item.turn_ordinal,
                item.source_role,
                item.agent_id,
                item.quote,
                item.prefix,
                item.suffix,
                item.start_offset,
                item.end_offset,
                item.color,
                item.created_at,
            ],
        )?;
        Ok(item)
    }

    /// 取消（删除）一条会话高亮标记，返回是否真实删除。
    pub fn remove_task_highlight(&mut self, task_id: &str, highlight_id: &str) -> Result<bool> {
        let affected = self.conn.execute(
            "DELETE FROM task_highlights WHERE task_id=?1 AND id=?2",
            params![task_id, highlight_id],
        )?;
        Ok(affected > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::NewTask;

    fn make_task(store: &mut Store) -> String {
        store
            .create_task(&NewTask {
                title: Some("highlight-test".into()),
                scratch: true,
                ..Default::default()
            })
            .unwrap()
            .task
            .id
    }

    #[test]
    fn add_list_dedup_remove_and_cascade_highlights() {
        let mut s = Store::open_in_memory().unwrap();
        let tid = make_task(&mut s);

        let h1 = s
            .add_task_highlight(NewTaskHighlight {
                task_id: tid.clone(),
                turn_id: "turn-1".into(),
                item_id: "item-1".into(),
                turn_ordinal: 1,
                source_role: "agent".into(),
                agent_id: Some("codex".into()),
                quote: "这里需要补齐重试回退".into(),
                prefix: "结论：".into(),
                suffix: "，并写入单测。".into(),
                start_offset: 3,
                end_offset: 13,
                color: "amber".into(),
            })
            .unwrap();
        assert_eq!(h1.source_role, "agent");
        assert_eq!(h1.agent_id.as_deref(), Some("codex"));

        // 同位置同内容幂等返回同一条
        let h1_dup = s
            .add_task_highlight(NewTaskHighlight {
                task_id: tid.clone(),
                turn_id: "turn-1".into(),
                item_id: "item-1".into(),
                turn_ordinal: 1,
                source_role: "agent".into(),
                agent_id: Some("codex".into()),
                quote: "这里需要补齐重试回退".into(),
                prefix: "结论：".into(),
                suffix: "，并写入单测。".into(),
                start_offset: 3,
                end_offset: 13,
                color: "amber".into(),
            })
            .unwrap();
        assert_eq!(h1.id, h1_dup.id);

        let h2 = s
            .add_task_highlight(NewTaskHighlight {
                task_id: tid.clone(),
                turn_id: "turn-2".into(),
                item_id: "prompt".into(),
                turn_ordinal: 2,
                source_role: "user".into(),
                agent_id: None,
                quote: "顺便检查深色对比度".into(),
                prefix: String::new(),
                suffix: String::new(),
                start_offset: 0,
                end_offset: 9,
                color: "amber".into(),
            })
            .unwrap();

        let list = s.list_task_highlights(&tid).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, h1.id);
        assert_eq!(list[1].id, h2.id);

        assert!(s.remove_task_highlight(&tid, &h1.id).unwrap());
        assert!(!s.remove_task_highlight(&tid, &h1.id).unwrap());
        assert_eq!(s.list_task_highlights(&tid).unwrap().len(), 1);

        // 删除任务后级联清理高亮
        s.delete_task(&tid).unwrap();
        assert!(s.list_task_highlights(&tid).unwrap().is_empty());
    }

    #[test]
    fn rejects_empty_quote_and_invalid_role() {
        let mut s = Store::open_in_memory().unwrap();
        let tid = make_task(&mut s);

        let empty_err = s.add_task_highlight(NewTaskHighlight {
            task_id: tid.clone(),
            turn_id: "turn-1".into(),
            item_id: "item-1".into(),
            turn_ordinal: 1,
            source_role: "agent".into(),
            agent_id: None,
            quote: "   \n ".into(),
            prefix: String::new(),
            suffix: String::new(),
            start_offset: 0,
            end_offset: 0,
            color: "amber".into(),
        });
        assert!(empty_err.is_err());

        let role_err = s.add_task_highlight(NewTaskHighlight {
            task_id: tid,
            turn_id: "turn-1".into(),
            item_id: "item-1".into(),
            turn_ordinal: 1,
            source_role: "system".into(),
            agent_id: None,
            quote: "valid".into(),
            prefix: String::new(),
            suffix: String::new(),
            start_offset: 0,
            end_offset: 5,
            color: "amber".into(),
        });
        assert!(role_err.is_err());
    }
}
