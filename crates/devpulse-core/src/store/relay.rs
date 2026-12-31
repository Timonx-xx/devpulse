//! 接力链与各棒状态：仅本机持久化，不进 `change_log`，随任务删除。
//!
//! 交接包、检查结果会带工作区路径与命令输出，因此不复用会同步到 Hub 的胶囊结构。

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::{Result, Store, StoreError};
use crate::ids::{new_id, now_ms};
use crate::model::{RelayBrief, RelayBriefLeg};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS relay_chains (
  id             TEXT PRIMARY KEY,
  task_id        TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  status         TEXT NOT NULL DEFAULT 'running'
                 CHECK (status IN ('running','awaiting','done','ended')),
  current        INTEGER NOT NULL DEFAULT 1,
  auto           INTEGER NOT NULL DEFAULT 1 CHECK (auto IN (0,1)),
  spec_json      TEXT NOT NULL,
  verify_json    TEXT,
  rollbacks_json TEXT NOT NULL DEFAULT '[]',
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_relay_open_task ON relay_chains(task_id) WHERE status IN ('running','awaiting');
CREATE INDEX IF NOT EXISTS idx_relay_task ON relay_chains(task_id, created_at DESC);

CREATE TABLE IF NOT EXISTS relay_legs (
  relay_id   TEXT NOT NULL REFERENCES relay_chains(id) ON DELETE CASCADE,
  ordinal    INTEGER NOT NULL CHECK (ordinal >= 1),
  role       TEXT NOT NULL CHECK (role IN ('plan','execute','review')),
  engine     TEXT NOT NULL,
  model      TEXT,
  effort     TEXT,
  status     TEXT NOT NULL DEFAULT 'pending'
             CHECK (status IN ('pending','running','awaiting','interrupted','confirmed')),
  turn_id    TEXT,
  state_json TEXT NOT NULL DEFAULT '{}',
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (relay_id, ordinal)
);
"#;

pub const MIN_LEGS: usize = 2;
/// 含返工追加的棒，防止无限打回。
pub const MAX_LEGS: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayRole {
    Plan,
    Execute,
    Review,
}

impl RelayRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Execute => "execute",
            Self::Review => "review",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Plan => "规划",
            Self::Execute => "执行",
            Self::Review => "检查",
        }
    }

    /// 规划棒与检查棒不得改动工作区。
    pub fn read_only(self) -> bool {
        self != Self::Execute
    }

    fn parse(s: &str) -> Self {
        match s {
            "plan" => Self::Plan,
            "review" => Self::Review,
            _ => Self::Execute,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Criterion {
    pub id: String,
    pub text: String,
}

/// 整条链不变的输入：全部来自用户，任何一棒的模型都不能改写。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RelaySpec {
    /// 用户原话，逐字保留
    pub goal: String,
    /// 在已有任务上发起时，任务此前的用户原话与最后一次答复
    pub background: Option<String>,
    pub criteria: Vec<Criterion>,
    pub allowed_paths: Vec<String>,
    pub forbidden_paths: Vec<String>,
    /// 由 Runner 直接执行的验证命令
    pub verify_commands: Vec<String>,
}

/// 完整工作区快照：未提交与未跟踪的内容都在树里（被 Git 忽略的文件除外）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TreeSnapshot {
    pub tree: String,
    /// 保存该树的提交；第二父提交记录当时的暂存区
    pub commit: String,
    pub reference: String,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilePointer {
    pub path: String,
    /// `10-80` 或 `42`；留空表示整个文件
    pub lines: Option<String>,
    pub why: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Inference {
    pub claim: String,
    pub path: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuledOut {
    pub what: String,
    pub why: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CriterionReport {
    pub id: String,
    /// `met` / `not_met` / `unknown`
    pub status: String,
    pub evidence: String,
}

/// 前棒按固定格式产出的交接内容；用户可在确认卡上修改。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HandoffPacket {
    pub summary: String,
    pub steps: Vec<String>,
    pub must_read: Vec<FilePointer>,
    pub optional_read: Vec<FilePointer>,
    pub inferences: Vec<Inference>,
    pub ruled_out: Vec<RuledOut>,
    pub risks: Vec<String>,
    pub questions: Vec<String>,
    pub acceptance: Vec<CriterionReport>,
    pub proposed_criteria: Vec<String>,
    pub proposed_verify: Vec<String>,
    /// 检查棒结论：`pass` / `rework`
    pub verdict: Option<String>,
    /// 执行棒发现方案与源码不符而停下时的说明
    pub blocked: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    pub status: String,
    pub additions: i64,
    pub deletions: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Violation {
    pub path: String,
    pub reason: String,
}

/// Runner 对交接包里每个路径的核对结果。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefCheck {
    pub path: String,
    /// `must_read` / `optional_read` / `inference` / `evidence`
    pub source: String,
    pub exists: bool,
    /// `recorded` 有读取记录 / `none` 无记录 / `unknown` 无法判定
    pub read: String,
    /// 是否在接力以来的改动里
    pub changed: bool,
}

/// 棒末由 Runner 采集的确定性事实。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LegChecks {
    pub changed: Vec<ChangedFile>,
    pub violations: Vec<Violation>,
    /// 上一棒结束到本棒开始之间，由用户或其他程序造成的改动
    pub between: Vec<String>,
    pub head_moved: Option<String>,
    pub refs: Vec<RefCheck>,
    /// 没有交账的验收标准编号
    pub missing_criteria: Vec<String>,
    pub snapshot_error: Option<String>,
}

/// 除索引列之外的单棒状态，整体以 JSON 存放。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LegState {
    pub instruction: String,
    pub attempt: i64,
    /// 棒前快照；换 Agent 续做时沿用，越界检查覆盖整棒
    pub before: Option<TreeSnapshot>,
    pub after: Option<TreeSnapshot>,
    /// 送给本棒的上下文全文
    pub context: String,
    /// 本棒最后的答复（已去掉交接块）
    pub output: String,
    pub packet: Option<HandoffPacket>,
    pub packet_error: Option<String>,
    /// 没给交接块时已自动请它补过一次
    pub nudged: bool,
    /// 补交接块之前的答复，补交失败时仍可用
    pub draft: String,
    pub checks: Option<LegChecks>,
    /// 用户确认时附加的说明
    pub note: String,
    /// 用户明确接受了越界改动
    pub accepted_violations: bool,
    /// 全自动放行，用户没有看过
    pub auto_passed: bool,
    /// 全自动在本棒停下的原因
    pub hold: Option<String>,
    /// 本棒此前被回退或中断的尝试
    pub past: Vec<RuledOut>,
    pub failure_kind: Option<String>,
    pub failure: Option<String>,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayLeg {
    pub ordinal: i64,
    pub role: RelayRole,
    pub engine: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// `pending` / `running` / `awaiting` / `interrupted` / `confirmed`
    pub status: String,
    pub turn_id: Option<String>,
    #[serde(flatten)]
    pub state: LegState,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyResult {
    pub command: String,
    /// 进程没有正常退出（超时、被停止、无法启动）时为空
    pub exit_code: Option<i64>,
    pub note: Option<String>,
    pub duration_ms: i64,
    pub output: String,
}

impl VerifyResult {
    pub fn passed(&self) -> bool {
        self.exit_code == Some(0)
    }
}

/// 一次验证的结果，只对 `tree` 这份内容有效。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyRun {
    pub tree: String,
    pub results: Vec<VerifyResult>,
    /// 命令自身改动的文件；非空时结果不对应运行后的内容
    pub mutated: Vec<String>,
    pub at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rollback {
    pub ordinal: i64,
    /// 回退前的完整快照，可用来恢复
    pub saved: TreeSnapshot,
    pub files: Vec<String>,
    pub at: i64,
    pub undone: bool,
    /// 只还原了越界文件，各棒状态不受影响
    #[serde(default)]
    pub partial: bool,
    /// 回退前停在第几棒
    #[serde(default)]
    pub current: i64,
    /// 回退前各棒的状态，撤销回退时放回
    #[serde(default)]
    pub legs: Vec<RelayLeg>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayChain {
    pub id: String,
    pub task_id: String,
    /// `running` / `awaiting` / `done` / `ended`
    pub status: String,
    pub current: i64,
    /// 全自动：棒末没有问题就直接交给下一棒；关闭后每棒都等用户放行
    pub auto: bool,
    pub spec: RelaySpec,
    pub verify: Option<VerifyRun>,
    pub rollbacks: Vec<Rollback>,
    pub created_at: i64,
    pub updated_at: i64,
    pub legs: Vec<RelayLeg>,
}

impl RelayChain {
    pub fn is_open(&self) -> bool {
        matches!(self.status.as_str(), "running" | "awaiting")
    }

    pub fn leg(&self, ordinal: i64) -> Option<&RelayLeg> {
        self.legs.iter().find(|l| l.ordinal == ordinal)
    }

    pub fn current_leg(&self) -> Option<&RelayLeg> {
        self.leg(self.current)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NewRelayLeg {
    pub role: RelayRole,
    pub engine: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub instruction: String,
}

fn json<T: Serialize>(v: &T) -> Result<String> {
    serde_json::to_string(v).map_err(|e| StoreError::Invalid(e.to_string()))
}

/// JSON 列损坏时报错而不是当成空值，避免丢掉快照引用。
fn parsed<T: DeserializeOwned>(r: &Row<'_>, i: usize) -> rusqlite::Result<T> {
    let raw: String = r.get(i)?;
    serde_json::from_str(&raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(i, rusqlite::types::Type::Text, Box::new(e))
    })
}

const CHAIN_SELECT: &str = "SELECT id,task_id,status,current,spec_json,COALESCE(verify_json,'null'),rollbacks_json,created_at,updated_at,auto FROM relay_chains";

fn row_chain(r: &Row<'_>) -> rusqlite::Result<RelayChain> {
    Ok(RelayChain {
        id: r.get(0)?,
        task_id: r.get(1)?,
        status: r.get(2)?,
        current: r.get(3)?,
        spec: parsed(r, 4)?,
        verify: parsed(r, 5)?,
        rollbacks: parsed(r, 6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
        auto: r.get(9)?,
        legs: Vec::new(),
    })
}

/// 应用重启后，上次还在跑的棒不可能还活着；工作区原样保留，等用户决定。
/// 返回受影响的任务。
pub(super) fn converge_running(conn: &Connection) -> Result<Vec<String>> {
    let now = now_ms();
    let tasks = conn
        .prepare("SELECT task_id FROM relay_chains WHERE status='running'")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    conn.execute(
        "UPDATE relay_legs SET status='interrupted', updated_at=?1,
             state_json=json_set(state_json,'$.failure_kind','agent_crashed','$.failure','应用重启，本棒已中断','$.ended_at',?1)
         WHERE status='running'",
        [now],
    )?;
    conn.execute(
        "UPDATE relay_chains SET status='awaiting', updated_at=?1 WHERE status='running'",
        [now],
    )?;
    Ok(tasks)
}

impl Store {
    pub fn create_relay(
        &mut self,
        task_id: &str,
        spec: &RelaySpec,
        legs: &[NewRelayLeg],
        auto: bool,
    ) -> Result<RelayChain> {
        if !(MIN_LEGS..=MAX_LEGS).contains(&legs.len()) {
            return Err(StoreError::Invalid(format!(
                "接力需要 {MIN_LEGS}–{MAX_LEGS} 棒"
            )));
        }
        if self.open_relay(task_id)?.is_some() {
            return Err(StoreError::Invalid(
                "这个任务已有进行中的接力，请先完成或结束它".into(),
            ));
        }
        let (id, now) = (new_id(), now_ms());
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO relay_chains(id,task_id,status,current,spec_json,created_at,updated_at,auto) VALUES (?1,?2,'awaiting',1,?3,?4,?4,?5)",
            params![id, task_id, json(spec)?, now, auto],
        )?;
        for (i, l) in legs.iter().enumerate() {
            insert_leg(&tx, &id, i as i64 + 1, l, now)?;
        }
        tx.commit()?;
        self.get_relay(&id)
    }

    pub fn get_relay(&self, id: &str) -> Result<RelayChain> {
        let mut c = self
            .conn
            .query_row(&format!("{CHAIN_SELECT} WHERE id=?1"), [id], row_chain)
            .optional()?
            .ok_or_else(|| StoreError::Invalid("这条接力已不存在".into()))?;
        let mut st = self.conn.prepare(
            "SELECT ordinal,role,engine,model,effort,status,turn_id,state_json FROM relay_legs WHERE relay_id=?1 ORDER BY ordinal",
        )?;
        c.legs = st
            .query_map([id], |r| {
                Ok(RelayLeg {
                    ordinal: r.get(0)?,
                    role: RelayRole::parse(&r.get::<_, String>(1)?),
                    engine: r.get(2)?,
                    model: r.get(3)?,
                    effort: r.get(4)?,
                    status: r.get(5)?,
                    turn_id: r.get(6)?,
                    state: parsed(r, 7)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(c)
    }

    fn relay_id_where(&self, task_id: &str, cond: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                &format!("SELECT id FROM relay_chains WHERE task_id=?1 {cond} ORDER BY created_at DESC, id DESC LIMIT 1"),
                [task_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// 任务上仍未结束的接力。
    pub fn open_relay(&self, task_id: &str) -> Result<Option<RelayChain>> {
        self.relay_id_where(task_id, "AND status IN ('running','awaiting')")?
            .map(|id| self.get_relay(&id))
            .transpose()
    }

    /// 任务最近一次接力，含已结束的。
    pub fn latest_relay(&self, task_id: &str) -> Result<Option<RelayChain>> {
        self.relay_id_where(task_id, "")?
            .map(|id| self.get_relay(&id))
            .transpose()
    }

    pub fn has_open_relay(&self, task_id: &str) -> Result<bool> {
        Ok(self
            .relay_id_where(task_id, "AND status IN ('running','awaiting')")?
            .is_some())
    }

    /// 各任务要在概览与小组件上画的接力：进行中的，以及跑完后还没有新回合的。
    pub(super) fn relay_briefs(&self) -> Result<HashMap<String, RelayBrief>> {
        let mut st = self.conn.prepare(
            "SELECT c.task_id,c.status,c.current,l.role,l.engine,l.status,
                    l.ordinal=c.current AND json_extract(l.state_json,'$.hold') IS NOT NULL,
                    CASE WHEN l.ordinal=c.current AND l.status='interrupted' THEN json_extract(l.state_json,'$.failure_kind') END
             FROM relay_chains c JOIN relay_legs l ON l.relay_id=c.id
             WHERE c.status IN ('running','awaiting') OR (c.status='done'
               AND c.id=(SELECT id FROM relay_chains n WHERE n.task_id=c.task_id ORDER BY n.created_at DESC, n.id DESC LIMIT 1)
               AND NOT EXISTS (SELECT 1 FROM turns t JOIN sessions s ON s.id=t.session_id
                               WHERE s.task_id=c.task_id AND t.created_at>c.updated_at))
             ORDER BY c.task_id,l.ordinal",
        )?;
        let mut rows = st.query([])?;
        let mut out: HashMap<String, RelayBrief> = HashMap::new();
        while let Some(r) = rows.next()? {
            let (status, current) = (r.get(1)?, r.get(2)?);
            let b = out.entry(r.get(0)?).or_insert_with(|| RelayBrief {
                status,
                current,
                held: false,
                failure: None,
                legs: Vec::new(),
            });
            b.held |= r.get::<_, bool>(6)?;
            b.failure = b.failure.take().or(r.get(7)?);
            b.legs.push(RelayBriefLeg {
                role: r.get(3)?,
                engine: r.get(4)?,
                status: r.get(5)?,
            });
        }
        Ok(out)
    }

    pub fn relay_ids_of_task(&self, task_id: &str) -> Result<Vec<String>> {
        let mut st = self
            .conn
            .prepare("SELECT id FROM relay_chains WHERE task_id=?1")?;
        let ids = st
            .query_map([task_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// 切换全自动 / 半自动。单独成列，运行中切换不会被其他写回覆盖。
    pub fn set_relay_auto(&mut self, id: &str, auto: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE relay_chains SET auto=?2,updated_at=?3 WHERE id=?1",
            params![id, auto, now_ms()],
        )?;
        Ok(())
    }

    /// 写回链本身的状态（不含各棒，也不含全自动开关）。
    pub fn save_relay(&mut self, c: &RelayChain) -> Result<()> {
        let verify = c.verify.as_ref().map(json).transpose()?;
        self.conn.execute(
            "UPDATE relay_chains SET status=?2,current=?3,spec_json=?4,verify_json=?5,rollbacks_json=?6,updated_at=?7 WHERE id=?1",
            params![c.id, c.status, c.current, json(&c.spec)?, verify, json(&c.rollbacks)?, now_ms()],
        )?;
        Ok(())
    }

    pub fn save_relay_leg(&mut self, relay_id: &str, l: &RelayLeg) -> Result<()> {
        self.conn.execute(
            "UPDATE relay_legs SET engine=?3,model=?4,effort=?5,status=?6,turn_id=?7,state_json=?8,updated_at=?9 WHERE relay_id=?1 AND ordinal=?2",
            params![relay_id, l.ordinal, l.engine, l.model, l.effort, l.status, l.turn_id, json(&l.state)?, now_ms()],
        )?;
        Ok(())
    }

    /// 派发返回后补记回合；本棒可能已先一步结算，因此只写这一列。
    pub fn set_relay_leg_turn(
        &mut self,
        relay_id: &str,
        ordinal: i64,
        turn_id: &str,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE relay_legs SET turn_id=?3 WHERE relay_id=?1 AND ordinal=?2",
            params![relay_id, ordinal, turn_id],
        )?;
        Ok(())
    }

    /// 紧跟在 `after` 之后插入若干棒（检查不通过时追加返工）。
    pub fn insert_relay_legs(
        &mut self,
        relay_id: &str,
        after: i64,
        legs: &[NewRelayLeg],
    ) -> Result<()> {
        let total: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM relay_legs WHERE relay_id=?1",
            [relay_id],
            |r| r.get(0),
        )?;
        if total as usize + legs.len() > MAX_LEGS {
            return Err(StoreError::Invalid(format!(
                "一条接力最多 {MAX_LEGS} 棒，请结束后重新发起"
            )));
        }
        let (n, now) = (legs.len() as i64, now_ms());
        let tx = self.conn.transaction()?;
        // 主键不允许中途重复，先挪到远处再归位
        tx.execute(
            "UPDATE relay_legs SET ordinal=ordinal+1000 WHERE relay_id=?1 AND ordinal>?2",
            params![relay_id, after],
        )?;
        tx.execute(
            "UPDATE relay_legs SET ordinal=ordinal-1000+?2 WHERE relay_id=?1 AND ordinal>1000",
            params![relay_id, n],
        )?;
        for (i, l) in legs.iter().enumerate() {
            insert_leg(&tx, relay_id, after + 1 + i as i64, l, now)?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn insert_leg(
    conn: &Connection,
    relay_id: &str,
    ordinal: i64,
    l: &NewRelayLeg,
    now: i64,
) -> Result<()> {
    let state = LegState {
        instruction: l.instruction.trim().to_string(),
        ..Default::default()
    };
    conn.execute(
        "INSERT INTO relay_legs(relay_id,ordinal,role,engine,model,effort,state_json,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![relay_id, ordinal, l.role.as_str(), l.engine, l.model, l.effort, json(&state)?, now],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::NewTask;

    fn leg(role: RelayRole, engine: &str) -> NewRelayLeg {
        NewRelayLeg {
            role,
            engine: engine.into(),
            model: None,
            effort: None,
            instruction: String::new(),
        }
    }

    fn count(s: &Store, table: &str) -> i64 {
        s.conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn chain_lifecycle_insert_converge_and_delete_without_change_log() {
        let mut s = Store::open_in_memory().unwrap();
        let project = s
            .add_project("demo", "/tmp/relay-demo", None)
            .unwrap()
            .project
            .id;
        let tid = s
            .create_task(&NewTask {
                project_id: Some(project),
                ..Default::default()
            })
            .unwrap()
            .task
            .id;
        let before = count(&s, "change_log");
        let spec = RelaySpec {
            goal: "加限流".into(),
            ..Default::default()
        };
        assert!(
            s.create_relay(&tid, &spec, &[leg(RelayRole::Plan, "a")], true)
                .is_err(),
            "单棒不是接力"
        );
        let legs = [
            leg(RelayRole::Plan, "antigravity"),
            leg(RelayRole::Execute, "claude"),
            leg(RelayRole::Review, "grok"),
        ];
        let mut c = s.create_relay(&tid, &spec, &legs, true).unwrap();
        assert!(s.has_open_relay(&tid).unwrap());
        assert!(
            s.create_relay(&tid, &spec, &legs, true).is_err(),
            "同一任务只能有一条进行中的接力"
        );

        c.status = "running".into();
        s.save_relay(&c).unwrap();
        let mut first = c.legs[0].clone();
        first.status = "running".into();
        first.state.before = Some(TreeSnapshot {
            tree: "t1".into(),
            ..Default::default()
        });
        s.save_relay_leg(&c.id, &first).unwrap();
        s.set_relay_auto(&c.id, false).unwrap();
        s.save_relay(&c).unwrap();
        assert_eq!(converge_running(&s.conn).unwrap(), [tid.clone()]);
        let c = s.open_relay(&tid).unwrap().unwrap();
        assert!(!c.auto, "写回旧状态不能覆盖刚切换的模式");
        assert_eq!(c.status, "awaiting");
        let l = c.current_leg().unwrap();
        assert_eq!(l.status, "interrupted");
        assert_eq!(l.state.before.as_ref().unwrap().tree, "t1", "快照不能丢");
        assert!(l.state.failure.as_deref().unwrap().contains("重启"));
        let brief = |s: &Store| {
            let list = s.task_briefs().unwrap();
            list.into_iter().find(|b| b.task_id == tid).unwrap().relay
        };
        let b = brief(&s).unwrap();
        assert_eq!((b.status.as_str(), b.current, b.held), ("awaiting", 1, false));
        assert_eq!(b.failure.as_deref(), Some("agent_crashed"));
        assert_eq!(
            b.legs.iter().map(|l| (l.engine.as_str(), l.status.as_str())).collect::<Vec<_>>(),
            [("antigravity", "interrupted"), ("claude", "pending"), ("grok", "pending")]
        );

        s.insert_relay_legs(
            &c.id,
            1,
            &[leg(RelayRole::Execute, "x"), leg(RelayRole::Review, "y")],
        )
        .unwrap();
        let c = s.get_relay(&c.id).unwrap();
        assert_eq!(
            c.legs
                .iter()
                .map(|l| (l.ordinal, l.engine.as_str()))
                .collect::<Vec<_>>(),
            [
                (1, "antigravity"),
                (2, "x"),
                (3, "y"),
                (4, "claude"),
                (5, "grok")
            ]
        );
        let many = vec![leg(RelayRole::Execute, "x"); MAX_LEGS];
        assert!(s.insert_relay_legs(&c.id, 1, &many).is_err());

        assert_eq!(count(&s, "change_log"), before, "接力不得写同步日志");

        let mut c = s.get_relay(&c.id).unwrap();
        c.status = "done".into();
        s.save_relay(&c).unwrap();
        assert_eq!(brief(&s).unwrap().status, "done");
        s.conn.execute("UPDATE relay_chains SET updated_at=1", []).unwrap();
        let sid = s.task_detail(&tid).unwrap().sessions[0].id.clone();
        s.start_turn(&sid, crate::model::TurnIntent::Start, "继续").unwrap();
        assert!(brief(&s).is_none(), "跑完后又有新回合，不再当作接力");
        s.delete_task(&tid).unwrap();
        assert_eq!(count(&s, "relay_chains"), 0);
        assert_eq!(count(&s, "relay_legs"), 0);
    }
}
