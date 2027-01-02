//! 核验交付的本机持久化：不进 `change_log`，不同步到 Hub，随任务删除。
//!
//! 未完成项不单独建表，由未关闭的条目查询得出，避免两份状态不一致。

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::relay::VerifyResult;
use super::{Result, Store, StoreError};
use crate::acceptance::*;
use crate::ids::{new_id, now_ms};
use crate::model::AcceptanceBrief;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS task_acceptance (
  task_id         TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
  state           TEXT NOT NULL CHECK (state IN ('running','verifying','gap','passed','accepted')),
  note            TEXT NOT NULL DEFAULT '',
  resume_state    TEXT,
  drafting        INTEGER NOT NULL DEFAULT 0,
  sources_json    TEXT NOT NULL DEFAULT '[]',
  base_tree       TEXT,
  run_id          TEXT,
  checked_key     TEXT,
  tree            TEXT,
  stale           INTEGER NOT NULL DEFAULT 0,
  scripts_ok      TEXT,
  report_json     TEXT NOT NULL DEFAULT '{}',
  created_at      INTEGER NOT NULL,
  updated_at      INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS acceptance_items (
  id             TEXT PRIMARY KEY,
  task_id        TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  project_id     TEXT,
  ordinal        INTEGER NOT NULL,
  quote          TEXT NOT NULL DEFAULT '',
  text           TEXT NOT NULL,
  kind           TEXT NOT NULL CHECK (kind IN ('feature','ui','platform','git','release')),
  platform       TEXT,
  required       INTEGER NOT NULL DEFAULT 1,
  passed         INTEGER,
  source         TEXT,
  reason         TEXT NOT NULL DEFAULT '',
  evidence_json  TEXT NOT NULL DEFAULT '{}',
  tree           TEXT,
  decision       TEXT CHECK (decision IS NULL OR decision IN ('tested','waived','dropped','deferred')),
  decision_tree  TEXT,
  origin_item_id TEXT,
  closed_by      TEXT CHECK (closed_by IS NULL OR closed_by IN ('evidence','user')),
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_acceptance_items_task ON acceptance_items(task_id, ordinal);
CREATE INDEX IF NOT EXISTS idx_acceptance_items_project ON acceptance_items(project_id);
CREATE INDEX IF NOT EXISTS idx_acceptance_items_origin ON acceptance_items(origin_item_id);

CREATE TABLE IF NOT EXISTS acceptance_events (
  id           INTEGER PRIMARY KEY AUTOINCREMENT,
  task_id      TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  item_id      TEXT,
  run_id       TEXT,
  tree         TEXT,
  kind         TEXT NOT NULL,
  payload_json TEXT NOT NULL DEFAULT '{}',
  at           INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_acceptance_events_task ON acceptance_events(task_id, id);
CREATE TRIGGER IF NOT EXISTS acceptance_events_append_only BEFORE UPDATE ON acceptance_events
BEGIN SELECT RAISE(ABORT, 'acceptance_events 只允许追加'); END;
"#;

/// 0030：扩展 `acceptance_items.kind` 支持范围约束（`scope`），保留全部存量条目。
pub const SCHEMA_V2: &str = r#"
CREATE TABLE acceptance_items_v2 (
  id             TEXT PRIMARY KEY,
  task_id        TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  project_id     TEXT,
  ordinal        INTEGER NOT NULL,
  quote          TEXT NOT NULL DEFAULT '',
  text           TEXT NOT NULL,
  kind           TEXT NOT NULL CHECK (kind IN ('feature','ui','platform','git','release','scope')),
  platform       TEXT,
  required       INTEGER NOT NULL DEFAULT 1,
  passed         INTEGER,
  source         TEXT,
  reason         TEXT NOT NULL DEFAULT '',
  evidence_json  TEXT NOT NULL DEFAULT '{}',
  tree           TEXT,
  decision       TEXT CHECK (decision IS NULL OR decision IN ('tested','waived','dropped','deferred')),
  decision_tree  TEXT,
  origin_item_id TEXT,
  closed_by      TEXT CHECK (closed_by IS NULL OR closed_by IN ('evidence','user')),
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL
);
INSERT INTO acceptance_items_v2 SELECT * FROM acceptance_items;
DROP TABLE acceptance_items;
ALTER TABLE acceptance_items_v2 RENAME TO acceptance_items;
CREATE INDEX IF NOT EXISTS idx_acceptance_items_task ON acceptance_items(task_id, ordinal);
CREATE INDEX IF NOT EXISTS idx_acceptance_items_project ON acceptance_items(project_id);
CREATE INDEX IF NOT EXISTS idx_acceptance_items_origin ON acceptance_items(origin_item_id);
"#;

/// 一次核验怎样收尾。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Verdict {
    /// 核验没能完成
    #[default]
    Gap,
    /// 按条目得出结论
    ByItems,
    /// 内容没变，维持用户之前的收下
    Keep,
}

/// 一次核验留下的整体事实。条目结论在各条目上。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcceptanceReport {
    /// 命令对应的内容；为空表示还没有运行过
    pub tree: String,
    pub commands: Vec<VerifyResult>,
    /// 识别到的用例总数；识别不了为空
    pub cases: Option<u64>,
    /// 命令自身改动的文件
    pub mutated: Vec<String>,
    /// 本次新增的跳过标记，`path: 内容`
    pub skips: Vec<String>,
    /// 为什么没有运行：`commands` 未确认命令 / `scripts` 改过测试脚本 / `approval` 逐次审批 / `disk` 磁盘不足 / `unsupported` 命令不受支持
    pub waiting: Option<String>,
    /// 等用户确认的测试脚本与配置
    pub scripts: Vec<String>,
    /// 超出审查上限、没有看全的文件
    pub truncated: Vec<String>,
    /// `done` / `failed` / `unavailable` / `skipped`
    pub review: Option<String>,
    pub reviewer: Option<String>,
    pub review_note: String,
    /// 有它就不能算通过
    pub blocked: bool,
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Acceptance {
    pub task_id: String,
    pub state: AcceptanceState,
    /// 未通过的整体原因，如「核验中断」
    pub note: String,
    /// 本轮派发前的状态，只读追问结束后恢复
    #[serde(skip)]
    pub resume_state: Option<AcceptanceState>,
    /// 清单还在后台生成
    pub drafting: bool,
    #[serde(skip)]
    pub sources: Vec<String>,
    /// 直接改原目录时，开始那一刻的内容
    #[serde(skip)]
    pub base_tree: Option<String>,
    #[serde(skip)]
    pub run_id: Option<String>,
    /// 上次完整核验的输入指纹：内容、命令与清单都没变就不重跑
    #[serde(skip)]
    pub checked_key: Option<String>,
    /// 最近一次结论对应的内容
    #[serde(skip)]
    pub tree: Option<String>,
    /// 内容在得出结论之后又变过
    pub stale: bool,
    /// 用户确认过可以运行的测试脚本指纹
    #[serde(skip)]
    pub scripts_ok: Option<String>,
    pub report: AcceptanceReport,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewItem {
    #[serde(default)]
    pub quote: String,
    pub text: String,
    #[serde(default)]
    pub kind: ItemKind,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default = "yes")]
    pub required: bool,
    #[serde(default)]
    pub origin_item_id: Option<String>,
}

fn yes() -> bool {
    true
}

/// 项目里仍保留的未完成项，附来源任务。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpenItem {
    #[serde(flatten)]
    pub item: AcceptanceItem,
    pub task_title: String,
}

fn json<T: Serialize>(v: &T) -> Result<String> {
    Ok(serde_json::to_string(v)?)
}

fn parsed<T: DeserializeOwned>(r: &Row<'_>, i: usize) -> rusqlite::Result<T> {
    let raw: String = r.get(i)?;
    serde_json::from_str(&raw).map_err(|e| rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, Box::new(e)))
}

const ITEM_COLS: &str = "i.id,i.task_id,i.project_id,i.ordinal,i.quote,i.text,i.kind,i.platform,i.required,i.passed,i.source,i.reason,i.evidence_json,i.tree,i.decision,i.decision_tree,i.origin_item_id,i.closed_by,i.created_at,i.updated_at";

fn row_item(r: &Row<'_>) -> rusqlite::Result<AcceptanceItem> {
    Ok(AcceptanceItem {
        id: r.get(0)?,
        task_id: r.get(1)?,
        project_id: r.get(2)?,
        ordinal: r.get(3)?,
        quote: r.get(4)?,
        text: r.get(5)?,
        kind: ItemKind::parse(&r.get::<_, String>(6)?).unwrap_or_default(),
        platform: r.get(7)?,
        required: r.get(8)?,
        passed: r.get(9)?,
        source: r.get(10)?,
        reason: r.get(11)?,
        evidence: parsed(r, 12)?,
        tree: r.get(13)?,
        decision: r.get::<_, Option<String>>(14)?.as_deref().and_then(Decision::parse),
        decision_tree: r.get(15)?,
        origin_item_id: r.get(16)?,
        closed_by: r.get(17)?,
        created_at: r.get(18)?,
        updated_at: r.get(19)?,
    })
}

/// 应用重启后核验与执行都不可能还活着：一律按缺口处理，可以重跑。返回受影响的任务。
///
/// 必须先于任务状态收敛执行，否则末回合正常结束的任务会被当成「已完成」。
pub(super) fn converge_running(conn: &Connection) -> Result<Vec<String>> {
    let tasks: Vec<String> = conn
        .prepare("SELECT task_id FROM task_acceptance WHERE state IN ('running','verifying')")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    conn.execute(
        "UPDATE task_acceptance SET note=CASE state WHEN 'verifying' THEN '核验中断' ELSE '执行中断' END,
             state='gap', run_id=NULL, checked_key=NULL, resume_state=NULL, updated_at=?1
         WHERE state IN ('running','verifying')",
        [now_ms()],
    )?;
    conn.execute("UPDATE task_acceptance SET drafting=0 WHERE drafting<>0", [])?;
    Ok(tasks)
}

impl Store {
    pub fn create_acceptance(&mut self, task_id: &str) -> Result<()> {
        let now = now_ms();
        self.conn.execute(
            "INSERT OR IGNORE INTO task_acceptance(task_id,state,created_at,updated_at) VALUES (?1,'running',?2,?2)",
            params![task_id, now],
        )?;
        Ok(())
    }

    pub fn acceptance(&self, task_id: &str) -> Result<Option<Acceptance>> {
        Ok(self
            .conn
            .query_row(
                "SELECT task_id,state,note,resume_state,drafting,sources_json,base_tree,run_id,checked_key,tree,stale,scripts_ok,report_json,created_at,updated_at
                 FROM task_acceptance WHERE task_id=?1",
                [task_id],
                |r| {
                    Ok(Acceptance {
                        task_id: r.get(0)?,
                        // 认不出的状态按缺口处理，绝不当成通过
                        state: AcceptanceState::parse(&r.get::<_, String>(1)?).unwrap_or(AcceptanceState::Gap),
                        note: r.get(2)?,
                        resume_state: r.get::<_, Option<String>>(3)?.as_deref().and_then(AcceptanceState::parse),
                        drafting: r.get(4)?,
                        sources: parsed(r, 5)?,
                        base_tree: r.get(6)?,
                        run_id: r.get(7)?,
                        checked_key: r.get(8)?,
                        tree: r.get(9)?,
                        stale: r.get(10)?,
                        scripts_ok: r.get(11)?,
                        report: parsed(r, 12)?,
                        created_at: r.get(13)?,
                        updated_at: r.get(14)?,
                    })
                },
            )
            .optional()?)
    }

    fn set_acceptance_col(&mut self, task_id: &str, col: &'static str, v: &dyn rusqlite::ToSql) -> Result<()> {
        self.conn.execute(&format!("UPDATE task_acceptance SET {col}=?2,updated_at=?3 WHERE task_id=?1"), params![task_id, v, now_ms()])?;
        Ok(())
    }

    pub fn set_acceptance_drafting(&mut self, task_id: &str, on: bool) -> Result<()> {
        self.set_acceptance_col(task_id, "drafting", &on)
    }

    pub fn set_acceptance_base_tree(&mut self, task_id: &str, tree: &str) -> Result<()> {
        self.set_acceptance_col(task_id, "base_tree", &tree)
    }

    pub fn set_acceptance_scripts_ok(&mut self, task_id: &str, key: &str) -> Result<()> {
        self.set_acceptance_col(task_id, "scripts_ok", &key)
    }

    /// 返回是否真的变了。
    pub fn set_acceptance_stale(&mut self, task_id: &str, stale: bool) -> Result<bool> {
        Ok(self.conn.execute("UPDATE task_acceptance SET stale=?2 WHERE task_id=?1 AND stale<>?2", params![task_id, stale])? > 0)
    }

    pub fn push_acceptance_source(&mut self, task_id: &str, text: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE task_acceptance SET sources_json=json_insert(sources_json,'$[#]',?2) WHERE task_id=?1",
            params![task_id, text],
        )?;
        Ok(())
    }

    /// 换状态并作废进行中的核验：旧运行编号不再匹配，迟到的结果只进历史。
    pub fn move_acceptance(&mut self, task_id: &str, state: AcceptanceState, note: &str, resume: Option<AcceptanceState>, run_id: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE task_acceptance SET state=?2,note=?3,resume_state=?4,run_id=?5,updated_at=?6 WHERE task_id=?1",
            params![task_id, state.as_str(), note, resume.map(AcceptanceState::as_str), run_id, now_ms()],
        )?;
        Ok(())
    }

    /// 一次核验落库。只有运行编号仍是当前这次、且状态还在核验中才写入，返回是否写入。
    #[allow(clippy::too_many_arguments)]
    pub fn finish_acceptance_run(
        &mut self,
        task_id: &str,
        run_id: &str,
        verdict: Verdict,
        note: &str,
        tree: Option<&str>,
        checked_key: Option<&str>,
        report: &AcceptanceReport,
        items: &[AcceptanceItem],
    ) -> Result<Option<AcceptanceState>> {
        let now = now_ms();
        let tx = self.conn.transaction()?;
        let n = tx.execute(
            "UPDATE task_acceptance SET state='gap',note=?3,tree=?4,checked_key=?5,report_json=?6,stale=0,run_id=NULL,resume_state=NULL,updated_at=?7
             WHERE task_id=?1 AND run_id=?2 AND state='verifying'",
            params![task_id, run_id, note, tree, checked_key, json(report)?, now],
        )?;
        if n == 0 {
            return Ok(None);
        }
        for i in items {
            save_verdict(&tx, i, now)?;
        }
        // 用户可能在核验期间改过清单，以落库时的条目为准，不用开始时的那份
        let current = items_of(&tx, task_id)?;
        let state = match verdict {
            Verdict::Gap => AcceptanceState::Gap,
            Verdict::Keep if tally(&current, tree).gaps == 0 => AcceptanceState::Accepted,
            _ => conclude(&current, tree, report.blocked),
        };
        let note = if state.closed() && verdict != Verdict::Keep { "" } else { note };
        tx.execute("UPDATE task_acceptance SET state=?2,note=?3 WHERE task_id=?1", params![task_id, state.as_str(), note])?;
        if state.closed() {
            close_origins(&tx, task_id, now)?;
        }
        tx.commit()?;
        Ok(Some(state))
    }

    /// 用户操作之后重新给出结论。
    pub fn settle_acceptance(&mut self, task_id: &str, state: AcceptanceState, note: &str, tree: Option<&str>) -> Result<()> {
        let now = now_ms();
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE task_acceptance SET state=?2,note=?3,tree=COALESCE(?4,tree),stale=0,updated_at=?5 WHERE task_id=?1",
            params![task_id, state.as_str(), note, tree, now],
        )?;
        if state.closed() {
            close_origins(&tx, task_id, now)?;
        }
        tx.commit()?;
        Ok(())
    }

    // ------------------------------------------------------------ 条目

    pub fn acceptance_items(&self, task_id: &str) -> Result<Vec<AcceptanceItem>> {
        items_of(&self.conn, task_id)
    }

    pub fn acceptance_item(&self, id: &str) -> Result<AcceptanceItem> {
        self.conn
            .query_row(&format!("SELECT {ITEM_COLS} FROM acceptance_items i WHERE i.id=?1"), [id], row_item)
            .optional()?
            .ok_or_else(|| StoreError::Invalid("这条核验条目已不存在".into()))
    }

    pub fn add_acceptance_items(&mut self, task_id: &str, items: &[NewItem]) -> Result<Vec<String>> {
        let project: Option<String> = self.get_task(task_id)?.project_id;
        let now = now_ms();
        let tx = self.conn.transaction()?;
        let mut next: i64 = tx.query_row("SELECT COALESCE(MAX(ordinal),0) FROM acceptance_items WHERE task_id=?1", [task_id], |r| r.get(0))?;
        let mut ids = Vec::new();
        for i in items {
            next += 1;
            let id = new_id();
            tx.execute(
                "INSERT INTO acceptance_items(id,task_id,project_id,ordinal,quote,text,kind,platform,required,origin_item_id,created_at,updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?11)",
                params![id, task_id, project, next, i.quote, i.text, i.kind.as_str(), i.platform, i.required, i.origin_item_id, now],
            )?;
            ids.push(id);
        }
        tx.commit()?;
        Ok(ids)
    }

    /// 用户改了条目内容：原来的结论与实测都不再对应。
    pub fn edit_acceptance_item(&mut self, id: &str, text: &str, kind: ItemKind, platform: Option<&str>, required: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE acceptance_items SET text=?2,kind=?3,platform=?4,required=?5,passed=NULL,source=NULL,reason='',evidence_json='{}',tree=NULL,
                 decision=NULL,decision_tree=NULL,closed_by=NULL,updated_at=?6 WHERE id=?1",
            params![id, text, kind.as_str(), platform, required, now_ms()],
        )?;
        Ok(())
    }

    pub fn decide_acceptance_item(&mut self, id: &str, decision: Option<Decision>, tree: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE acceptance_items SET decision=?2,decision_tree=?3,updated_at=?4 WHERE id=?1",
            params![id, decision.map(Decision::as_str), tree, now_ms()],
        )?;
        Ok(())
    }

    /// 用户明确关闭一条未完成项。
    pub fn close_acceptance_item(&mut self, id: &str) -> Result<()> {
        self.conn.execute("UPDATE acceptance_items SET closed_by='user',updated_at=?2 WHERE id=?1", params![id, now_ms()])?;
        Ok(())
    }

    /// 项目的未完成项：任务收下、停止或归档后仍未完成的条目。已带入其他任务且仍在清单里的不重复列出。
    pub fn open_acceptance_items(&self, project_id: &str) -> Result<Vec<OpenItem>> {
        let mut st = self.conn.prepare(&format!(
            "SELECT {ITEM_COLS},k.title FROM acceptance_items i
             JOIN tasks k ON k.id=i.task_id AND k.deleted_at IS NULL
             JOIN task_acceptance a ON a.task_id=i.task_id
             WHERE i.project_id=?1 AND (a.state='accepted' OR k.status='stopped' OR k.archived_at IS NOT NULL)
               AND NOT EXISTS (SELECT 1 FROM acceptance_items c JOIN tasks ck ON ck.id=c.task_id AND ck.deleted_at IS NULL
                               WHERE c.origin_item_id=i.id AND c.decision IS NOT 'dropped')
             ORDER BY i.updated_at DESC, i.ordinal"
        ))?;
        let rows = st.query_map([project_id], |r| Ok(OpenItem { item: row_item(r)?, task_title: r.get(20)? }))?;
        let mut out = Vec::new();
        for r in rows {
            let r = r?;
            if r.item.outstanding() {
                out.push(r);
            }
        }
        Ok(out)
    }

    // ------------------------------------------------------------ 历史与摘要

    pub fn log_acceptance(&mut self, task_id: &str, item_id: Option<&str>, run_id: Option<&str>, tree: Option<&str>, kind: &str, payload: &Value) -> Result<()> {
        self.conn.execute(
            "INSERT INTO acceptance_events(task_id,item_id,run_id,tree,kind,payload_json,at) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![task_id, item_id, run_id, tree, kind, payload.to_string(), now_ms()],
        )?;
        Ok(())
    }

    pub fn acceptance_event_kinds(&self, task_id: &str) -> Result<Vec<String>> {
        let mut st = self.conn.prepare("SELECT kind FROM acceptance_events WHERE task_id=?1 ORDER BY id")?;
        let v = st.query_map([task_id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    /// 核验没有得出结论之前，任务不能算完成。
    pub(super) fn acceptance_blocks_done(&self, task_id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM task_acceptance WHERE task_id=?1 AND state NOT IN ('passed','accepted'))",
            [task_id],
            |r| r.get(0),
        )?)
    }

    /// 自动归档要避开的任务：还在跑、还在核验或有未通过项。
    pub fn has_open_acceptance(&self, task_id: &str) -> Result<bool> {
        self.acceptance_blocks_done(task_id)
    }

    /// 已得出结论、需要留意内容是否又变了的任务。
    pub fn settled_acceptance_tasks(&self) -> Result<Vec<(String, String)>> {
        let mut st = self.conn.prepare(
            "SELECT a.task_id,a.tree FROM task_acceptance a JOIN tasks k ON k.id=a.task_id
             WHERE a.state='passed' AND a.tree IS NOT NULL AND k.deleted_at IS NULL AND k.archived_at IS NULL",
        )?;
        let v = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    pub(super) fn acceptance_briefs(&self) -> Result<HashMap<String, AcceptanceBrief>> {
        let mut st = self.conn.prepare("SELECT task_id,state,note,tree,stale FROM task_acceptance")?;
        let rows = st.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, bool>(4)?))
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let (id, state, note, tree, stale) = row?;
            let state = AcceptanceState::parse(&state).unwrap_or(AcceptanceState::Gap);
            let t = tally(&self.acceptance_items(&id)?, tree.as_deref());
            let brief = AcceptanceBrief { headline: brief_headline(state, &t, &note, stale), state, stale: stale && state == AcceptanceState::Passed, total: t.total, ok: t.ok, gaps: t.gaps };
            out.insert(id, brief);
        }
        Ok(out)
    }
}

/// 出口统一文案。通过之后内容又变了，就不能再说通过。
pub fn brief_headline(state: AcceptanceState, t: &Tally, note: &str, stale: bool) -> String {
    if stale && state == AcceptanceState::Passed { "需重新核验".into() } else { headline(state, t, note) }
}

fn items_of(conn: &Connection, task_id: &str) -> Result<Vec<AcceptanceItem>> {
    let mut st = conn.prepare(&format!("SELECT {ITEM_COLS} FROM acceptance_items i WHERE i.task_id=?1 ORDER BY i.ordinal"))?;
    let rows = st.query_map([task_id], row_item)?.collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

fn save_verdict(conn: &Connection, i: &AcceptanceItem, now: i64) -> Result<()> {
    // 只写机器结论；用户在核验期间改过的条目（内容、决定）不被覆盖
    conn.execute(
        "UPDATE acceptance_items SET kind=?2,passed=?3,source=?4,reason=?5,evidence_json=?6,tree=?7,updated_at=?8
         WHERE id=?1 AND text=?9",
        params![i.id, i.kind.as_str(), i.passed, i.source, i.reason, json(&i.evidence)?, i.tree, now, i.text],
    )?;
    Ok(())
}

/// 带入的条目有了有效证据，沿来源一路关闭原来的未完成项。
fn close_origins(conn: &Connection, task_id: &str, now: i64) -> Result<()> {
    conn.execute(
        "WITH RECURSIVE src(id) AS (
           SELECT origin_item_id FROM acceptance_items
           WHERE task_id=?1 AND origin_item_id IS NOT NULL
             AND ((passed=1 AND kind IN ('feature','git') AND decision IS NOT 'waived' AND decision IS NOT 'dropped') OR decision='tested')
           UNION SELECT i.origin_item_id FROM acceptance_items i JOIN src ON i.id=src.id WHERE i.origin_item_id IS NOT NULL)
         UPDATE acceptance_items SET closed_by='evidence',updated_at=?2 WHERE id IN (SELECT id FROM src) AND closed_by IS NULL",
        params![task_id, now],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{NewTask, TaskStatus, TurnIntent, TurnStatus};

    fn count(s: &Store, table: &str) -> i64 {
        s.conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }

    fn task(s: &mut Store, project: &str) -> String {
        s.create_task(&NewTask { project_id: Some(project.into()), ..Default::default() }).unwrap().task.id
    }

    fn one(text: &str) -> NewItem {
        NewItem { text: text.into(), required: true, ..Default::default() }
    }

    #[test]
    fn plain_tasks_touch_nothing_and_finish_normally() {
        let mut s = Store::open_in_memory().unwrap();
        let p = s.add_project("demo", "/tmp/acc-plain", None).unwrap().project.id;
        let id = task(&mut s, &p);
        assert_eq!(s.set_task_status(&id, TaskStatus::Done).unwrap().status, TaskStatus::Done);
        assert!(s.task_briefs().unwrap()[0].acceptance.is_none());
        for t in ["task_acceptance", "acceptance_items", "acceptance_events"] {
            assert_eq!(count(&s, t), 0);
        }
    }

    #[test]
    fn done_is_refused_until_concluded_and_late_results_are_dropped() {
        let mut s = Store::open_in_memory().unwrap();
        let p = s.add_project("demo", "/tmp/acc-done", None).unwrap().project.id;
        let id = task(&mut s, &p);
        let before = count(&s, "change_log");
        s.create_acceptance(&id).unwrap();
        let iid = s.add_acceptance_items(&id, &[one("加限流")]).unwrap().remove(0);
        s.log_acceptance(&id, Some(&iid), None, None, "note", &serde_json::json!({})).unwrap();
        assert_eq!(count(&s, "change_log"), before, "核验数据不进同步日志");
        assert!(s.conn.execute("UPDATE acceptance_events SET kind='x'", []).is_err(), "历史只允许追加");
        assert_eq!(s.set_task_status(&id, TaskStatus::Done).unwrap().status, TaskStatus::Attention, "没有结论不能算完成");

        s.move_acceptance(&id, AcceptanceState::Verifying, "", None, Some("r1")).unwrap();
        s.move_acceptance(&id, AcceptanceState::Running, "", None, None).unwrap();
        let mut item = s.acceptance_item(&iid).unwrap();
        (item.passed, item.tree) = (Some(true), Some("t".into()));
        let rep = AcceptanceReport::default();
        let items = [item];
        assert!(s.finish_acceptance_run(&id, "r1", Verdict::ByItems, "", Some("t"), None, &rep, &items).unwrap().is_none(), "迟到结果不生效");
        assert_eq!(s.acceptance_item(&iid).unwrap().passed, None);

        s.move_acceptance(&id, AcceptanceState::Verifying, "", None, Some("r2")).unwrap();
        assert_eq!(s.finish_acceptance_run(&id, "r2", Verdict::ByItems, "", Some("t"), None, &rep, &items).unwrap(), Some(AcceptanceState::Passed));
        assert_eq!(s.set_task_status(&id, TaskStatus::Done).unwrap().status, TaskStatus::Done);
        let b = s.task_briefs().unwrap().remove(0).acceptance.unwrap();
        assert_eq!((b.headline.as_str(), b.stale), ("核验通过 1/1", false));
        s.set_acceptance_stale(&id, true).unwrap();
        assert_eq!(s.task_briefs().unwrap()[0].acceptance.as_ref().unwrap().headline, "需重新核验");

        s.delete_task(&id).unwrap();
        for t in ["task_acceptance", "acceptance_items", "acceptance_events"] {
            assert_eq!(count(&s, t), 0, "随任务删除");
        }
    }

    #[test]
    fn restart_while_verifying_becomes_an_interrupted_gap_not_done() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("a.db");
        let (a, b) = {
            let mut s = Store::open(&path).unwrap();
            let p = s.add_project("demo", "/tmp/acc-restart", None).unwrap().project.id;
            let mut ids = vec![];
            for st in [AcceptanceState::Verifying, AcceptanceState::Running] {
                let id = task(&mut s, &p);
                s.create_acceptance(&id).unwrap();
                let sid = s.current_session(&id).unwrap().id;
                let t = s.start_turn(&sid, TurnIntent::Start, "做").unwrap();
                if st == AcceptanceState::Verifying {
                    s.settle_turn_at(&t.id, TurnStatus::Completed, None, None).unwrap();
                }
                s.move_acceptance(&id, st, "", None, Some("r")).unwrap();
                ids.push(id);
            }
            (ids.remove(0), ids.remove(0))
        };
        let s = Store::open(&path).unwrap();
        for (id, note) in [(a, "核验中断"), (b, "执行中断")] {
            let x = s.acceptance(&id).unwrap().unwrap();
            assert_eq!((x.state, x.note.as_str(), x.run_id), (AcceptanceState::Gap, note, None));
            assert_eq!(s.get_task(&id).unwrap().status, TaskStatus::Attention);
        }
    }

    #[test]
    fn open_items_follow_the_task_and_close_only_with_evidence_or_user() {
        let mut s = Store::open_in_memory().unwrap();
        let p = s.add_project("demo", "/tmp/acc-open", None).unwrap().project.id;
        let old = task(&mut s, &p);
        s.create_acceptance(&old).unwrap();
        let ids = s.add_acceptance_items(&old, &[one("甲"), one("乙"), one("丙")]).unwrap();
        assert!(s.open_acceptance_items(&p).unwrap().is_empty(), "进行中的任务不算未完成保留项");
        s.decide_acceptance_item(&ids[0], Some(Decision::Waived), None).unwrap();
        s.decide_acceptance_item(&ids[1], Some(Decision::Deferred), None).unwrap();
        s.decide_acceptance_item(&ids[2], Some(Decision::Dropped), None).unwrap();
        s.settle_acceptance(&old, AcceptanceState::Accepted, "", None).unwrap();
        let open = |s: &Store| s.open_acceptance_items(&p).unwrap().into_iter().map(|o| o.item.text).collect::<std::collections::BTreeSet<_>>();
        assert_eq!(open(&s), ["甲".to_string(), "乙".into()].into(), "免验默认保留为未完成项，不做了的不保留");

        let new = task(&mut s, &p);
        s.create_acceptance(&new).unwrap();
        let carried = s.add_acceptance_items(&new, &[NewItem { origin_item_id: Some(ids[1].clone()), ..one("乙") }]).unwrap().remove(0);
        assert_eq!(open(&s), ["甲".to_string()].into(), "已带入的不重复列出");
        s.decide_acceptance_item(&carried, Some(Decision::Dropped), None).unwrap();
        assert_eq!(open(&s).len(), 2, "新任务不做了，原条目仍在账上");
        s.decide_acceptance_item(&carried, None, None).unwrap();
        let mut c = s.acceptance_item(&carried).unwrap();
        (c.passed, c.tree) = (Some(true), Some("t".into()));
        s.move_acceptance(&new, AcceptanceState::Verifying, "", None, Some("r")).unwrap();
        s.finish_acceptance_run(&new, "r", Verdict::ByItems, "", Some("t"), None, &AcceptanceReport::default(), &[c]).unwrap();
        assert_eq!(s.acceptance_item(&ids[1]).unwrap().closed_by.as_deref(), Some("evidence"));
        s.delete_task(&new).unwrap();
        assert_eq!(open(&s), ["甲".to_string()].into(), "已凭证据关闭的不会再回来");
        s.set_task_archived(&old, true).unwrap();
        assert_eq!(open(&s).len(), 1, "归档后仍在");
        s.close_acceptance_item(&ids[0]).unwrap();
        assert!(open(&s).is_empty());
    }

    #[test]
    fn scope_kind_round_trips_through_sqlite() {
        let mut s = Store::open_in_memory().unwrap();
        let p = s.add_project("demo", "/tmp/acc-scope", None).unwrap().project.id;
        let id = task(&mut s, &p);
        s.create_acceptance(&id).unwrap();
        let item = NewItem { text: "不要修改其他文件".into(), quote: "不要修改其他文件".into(), kind: ItemKind::Scope, platform: None, required: true, origin_item_id: None };
        s.add_acceptance_items(&id, &[item]).unwrap();
        let got = s.acceptance_items(&id).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].kind, ItemKind::Scope);
    }
}
