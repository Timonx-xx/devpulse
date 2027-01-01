//! 用量台账：任务回合与辅助调用各记一行，Token 按「模型 × 思考强度」记明细。
//!
//! 只留本机，不进 `change_log`。只存数字与归属 ID，不存标题、提示词和路径；
//! 删除任务时去掉任务与回合标识，数字保留（临时会话关闭即净场，一并删除）。

use std::collections::{BTreeMap, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{Result, Store};
use crate::ids::new_id;
use crate::model::TurnUsage;
use crate::usage_model::identify;

/// 回填沿用旧统计口径：只取本机执行、未删除、非分叉复制的回合。
/// 旧数据的缓存写入已并进输入，一律记为未上报；`cached=0` 仅对确定会上报的引擎视为真实的零。
pub const SCHEMA: &str = r#"
ALTER TABLE turn_usage ADD COLUMN cache_write INTEGER;

CREATE TABLE usage_runs (
  id         INTEGER PRIMARY KEY,
  turn_id    TEXT,
  task_id    TEXT,
  task_key   TEXT,
  purpose    TEXT NOT NULL,
  space_id   TEXT,
  project_id TEXT,
  engine     TEXT NOT NULL,
  status     TEXT NOT NULL,
  started_at INTEGER NOT NULL,
  ended_at   INTEGER,
  origin     TEXT NOT NULL DEFAULT 'live'
);
CREATE UNIQUE INDEX idx_usage_runs_turn ON usage_runs(turn_id) WHERE turn_id IS NOT NULL;
CREATE INDEX idx_usage_runs_task ON usage_runs(task_id) WHERE task_id IS NOT NULL;

CREATE TABLE usage_tokens (
  run_id         INTEGER NOT NULL REFERENCES usage_runs(id) ON DELETE CASCADE,
  model          TEXT NOT NULL DEFAULT '',
  effort         TEXT NOT NULL DEFAULT '',
  effort_source  TEXT NOT NULL DEFAULT 'none',
  input_fresh    INTEGER NOT NULL,
  cache_read     INTEGER,
  cache_write    INTEGER,
  output         INTEGER NOT NULL,
  reasoning      INTEGER NOT NULL DEFAULT 0,
  requests       INTEGER,
  requests_exact INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (run_id, model, effort)
) WITHOUT ROWID;

INSERT INTO usage_runs(turn_id,task_id,task_key,purpose,space_id,project_id,engine,status,started_at,ended_at,origin)
SELECT t.id,k.id,k.id,'turn',k.space_id,k.project_id,s.engine,t.status,COALESCE(t.started_at,t.created_at),t.ended_at,'backfill'
FROM turns t JOIN sessions s ON s.id=t.session_id JOIN tasks k ON k.id=s.task_id
WHERE k.deleted_at IS NULL AND s.exec_device=(SELECT value FROM meta WHERE key='device_id')
  AND NOT (t.created_at<k.created_at AND EXISTS(SELECT 1 FROM meta WHERE key='task_fork:' || k.id))
ORDER BY t.created_at;

INSERT INTO usage_tokens(run_id,model,effort,effort_source,input_fresh,cache_read,output,reasoning,requests,requests_exact)
SELECT r.id,COALESCE(u.model,''),COALESCE(u.effort,''),CASE WHEN COALESCE(u.effort,'')='' THEN 'none' ELSE 'requested' END,
  MAX(u.input-u.cached,0),CASE WHEN u.cached>0 OR r.engine IN ('codex','claude','grok') THEN u.cached END,
  u.output,u.reasoning,NULLIF(u.calls,0),r.engine='codex' AND u.calls>0
FROM usage_runs r JOIN turn_usage u ON u.turn_id=r.turn_id
WHERE u.input>0 OR u.output>0;
"#;

/// 采集时才知道、无法从数字反推的事实：缺失与零必须能区分。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageEvidence {
    /// 上游报告了缓存读取（含报告为 0）；没报告的记录不进命中率分母。
    pub cache_read: bool,
    /// 请求数来自逐次计数；否则为估算值。
    pub calls_exact: bool,
    /// 思考强度由上游确认；否则为请求值。
    pub effort_reported: bool,
}

/// 一次不属于任务回合的模型调用。
#[derive(Debug, Clone, Default)]
pub struct AuxUsage {
    /// `kb_qa` / `side_chat` / `drift_audit` / `other`
    pub purpose: String,
    pub project_id: Option<String>,
    pub task_id: Option<String>,
    pub engine: String,
    pub status: String,
    pub started_at: i64,
    pub ended_at: i64,
    /// `turn_id` 不使用。
    pub usage: TurnUsage,
    pub evidence: UsageEvidence,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UsageFilter {
    #[serde(default)]
    pub engine: Option<String>,
    /// 项目分组键，见 [`ProjectUsage::key`]；空串为无项目。
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub space: Option<String>,
    #[serde(default)]
    pub purpose: Option<String>,
}

impl UsageFilter {
    fn is_empty(&self) -> bool {
        self.engine.is_none() && self.project.is_none() && self.space.is_none() && self.purpose.is_none()
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UsageQuery {
    /// 各桶的毫秒边界，升序；`n` 个桶有 `n+1` 个边界，首尾即统计范围 `[首, 尾)`。
    pub edges: Vec<i64>,
    /// 对比周期 `[起, 止)`。
    #[serde(default)]
    pub previous: Option<(i64, i64)>,
    #[serde(default)]
    pub filter: UsageFilter,
}

/// `input = fresh + cache_read + cache_write`，`total = input + output`，推理含在输出内。
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct UsageSum {
    pub total: i64,
    pub input: i64,
    pub fresh: i64,
    /// 没有任何记录上报时为空，不等于 0。
    pub cache_read: Option<i64>,
    pub cache_write: Option<i64>,
    /// 命中率分母：上报了缓存读取的输入合计。
    pub cache_base: i64,
    pub output: i64,
    pub reasoning: i64,
    pub requests: i64,
    pub requests_estimated: bool,
    pub tasks: i64,
    pub turns: i64,
    pub turns_ended: i64,
    /// 已结束且有 Token 记录的回合。
    pub turns_recorded: i64,
    pub completed: i64,
    pub failed: i64,
    pub interrupted: i64,
    pub busy_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelUsage {
    pub vendor: String,
    pub model: String,
    pub name: String,
    /// 归入本行的上游原始 ID。
    pub raw_ids: Vec<String>,
    /// 空串为未上报。
    pub effort: String,
    /// 含有未经上游确认的请求值。
    pub effort_requested: bool,
    pub sum: UsageSum,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectUsage {
    /// 同一仓库的个人与团队登记共用一个键；空串为无项目。
    pub key: String,
    pub name: String,
    pub sum: UsageSum,
}

#[derive(Debug, Clone, Serialize)]
pub struct GroupUsage {
    pub key: String,
    pub sum: UsageSum,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskUsage {
    /// 已删除的任务合并为一行，此处为空。
    pub task_id: Option<String>,
    pub title: String,
    pub sum: UsageSum,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectRef {
    pub key: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageStats {
    pub sum: UsageSum,
    pub previous: Option<UsageSum>,
    pub buckets: Vec<i64>,
    pub models: Vec<ModelUsage>,
    pub projects: Vec<ProjectUsage>,
    pub engines: Vec<GroupUsage>,
    pub purposes: Vec<GroupUsage>,
    pub tasks: Vec<TaskUsage>,
    /// 全部历史的每日 Token（本地日期升序），供连续天数与全年热力图使用。
    pub days: Vec<(String, i64)>,
    /// 台账中出现过的全部项目，按首次出现排序，供脱敏编号保持稳定。
    pub directory: Vec<ProjectRef>,
    /// 台账中出现过的空间，供筛选。
    pub spaces: Vec<String>,
    pub first_at: Option<i64>,
    /// 范围内由其他设备执行的回合；带筛选时为 0。
    pub foreign_turns: i64,
}

const TASK_ROWS: usize = 10;

#[derive(Default)]
struct Acc {
    sum: UsageSum,
    tasks: HashSet<String>,
}

struct Tokens {
    model: String,
    effort: String,
    effort_source: String,
    fresh: i64,
    read: Option<i64>,
    write: Option<i64>,
    output: i64,
    reasoning: i64,
    requests: Option<i64>,
    exact: bool,
}

/// 模型显示名、上报过的原始名、思考强度是否只有请求值。
type ModelInfo = (String, HashSet<String>, bool);

struct Run {
    id: i64,
    started_at: i64,
    day: String,
    purpose: String,
    task_id: Option<String>,
    task_key: Option<String>,
    engine: String,
    space_id: Option<String>,
    project_id: Option<String>,
    status: String,
    ended_at: Option<i64>,
    tokens: Option<Tokens>,
}

fn plus(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (None, None) => None,
        _ => Some(a.unwrap_or(0) + b.unwrap_or(0)),
    }
}

impl Tokens {
    fn total(&self) -> i64 {
        self.fresh + self.read.unwrap_or(0) + self.write.unwrap_or(0) + self.output
    }
}

impl Acc {
    /// 一次运行可能有多行 Token；`first` 只在该运行第一次落入本组时为真，回合类指标据此不重复计。
    fn add(&mut self, run: &Run, first: bool) {
        let s = &mut self.sum;
        if let Some(t) = &run.tokens {
            let input = t.total() - t.output;
            s.total += t.total();
            s.input += input;
            s.fresh += t.fresh;
            s.cache_read = plus(s.cache_read, t.read);
            s.cache_write = plus(s.cache_write, t.write);
            if t.read.is_some() {
                s.cache_base += input;
            }
            s.output += t.output;
            s.reasoning += t.reasoning;
            s.requests += t.requests.unwrap_or(0);
            s.requests_estimated |= !t.exact;
        }
        if !first || run.purpose != "turn" {
            return;
        }
        s.turns += 1;
        match run.status.as_str() {
            "completed" => s.completed += 1,
            "failed" => s.failed += 1,
            "interrupted" => s.interrupted += 1,
            _ => {}
        }
        if let Some(end) = run.ended_at {
            s.turns_ended += 1;
            s.turns_recorded += i64::from(run.tokens.is_some());
            s.busy_ms += (end - run.started_at).max(0);
        }
        if let Some(key) = &run.task_key
            && !self.tasks.contains(key)
        {
            self.tasks.insert(key.clone());
            s.tasks += 1;
        }
    }
}

/// 按键分组；记住每组最近一次运行，识别同一运行的多行明细。
struct Groups<K>(HashMap<K, (Acc, i64)>);

impl<K: std::hash::Hash + Eq> Groups<K> {
    fn new() -> Self {
        Self(HashMap::new())
    }

    fn add(&mut self, key: K, run: &Run) {
        let (acc, last) = self.0.entry(key).or_insert_with(|| (Acc::default(), -1));
        let first = *last != run.id;
        *last = run.id;
        acc.add(run, first);
    }

    fn rows<T>(self, make: impl Fn(K, UsageSum) -> T, order: impl Fn(&T) -> (i64, String)) -> Vec<T> {
        let mut rows: Vec<T> = self.0.into_iter().map(|(k, (a, _))| make(k, a.sum)).collect();
        rows.sort_by_cached_key(|r| {
            let (total, name) = order(r);
            (std::cmp::Reverse(total), name)
        });
        rows
    }
}

/// 建立回合对应的运行记录；已存在时不变。任务已删除时不建，避免迟到的用量把标识写回台账。
pub(super) fn ensure_turn_run(conn: &Connection, turn_id: &str) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO usage_runs(turn_id,task_id,task_key,purpose,space_id,project_id,engine,status,started_at,ended_at)
         SELECT t.id,k.id,k.id,'turn',k.space_id,k.project_id,s.engine,t.status,COALESCE(t.started_at,t.created_at),t.ended_at
         FROM turns t JOIN sessions s ON s.id=t.session_id JOIN tasks k ON k.id=s.task_id
         WHERE t.id=?1 AND k.deleted_at IS NULL
         ON CONFLICT DO NOTHING",
        [turn_id],
    )?;
    Ok(())
}

/// 把已结束回合的结果写回台账。幂等；所有结束回合的入口与启动时都调用，避免运行记录停在 `running`。
pub(super) fn settle_runs(conn: &Connection) {
    if let Err(e) = conn.execute(
        "UPDATE usage_runs SET status=t.status, ended_at=t.ended_at
         FROM turns t WHERE t.id=usage_runs.turn_id AND usage_runs.ended_at IS NULL AND t.ended_at IS NOT NULL",
        [],
    ) {
        eprintln!("用量台账收口失败：{e}");
    }
}

pub(super) fn record_turn_tokens(conn: &Connection, u: &TurnUsage, ev: UsageEvidence) -> rusqlite::Result<()> {
    ensure_turn_run(conn, &u.turn_id)?;
    let run: Option<i64> =
        conn.query_row("SELECT id FROM usage_runs WHERE turn_id=?1", [&u.turn_id], |r| r.get(0)).optional()?;
    match run {
        Some(id) => write_tokens(conn, id, u, ev),
        None => Ok(()),
    }
}

/// 覆盖写：同一运行重复上报累计值不会重复计数。
fn write_tokens(conn: &Connection, run_id: i64, u: &TurnUsage, ev: UsageEvidence) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM usage_tokens WHERE run_id=?1", [run_id])?;
    if u.input <= 0 && u.output <= 0 {
        return Ok(());
    }
    let effort = u.effort.as_deref().unwrap_or("").trim().to_lowercase();
    let source = match (effort.is_empty(), ev.effort_reported) {
        (true, _) => "none",
        (false, true) => "reported",
        (false, false) => "requested",
    };
    let read = (ev.cache_read || u.cached > 0).then_some(u.cached.max(0));
    let write = u.cache_write.map(|n| n.max(0));
    let fresh = (u.input - read.unwrap_or(0) - write.unwrap_or(0)).max(0);
    conn.execute(
        "INSERT INTO usage_tokens(run_id,model,effort,effort_source,input_fresh,cache_read,cache_write,output,reasoning,requests,requests_exact)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![
            run_id,
            u.model.as_deref().unwrap_or("").trim(),
            effort,
            source,
            fresh,
            read,
            write,
            u.output.max(0),
            u.reasoning.max(0),
            (u.calls > 0).then_some(u.calls),
            ev.calls_exact && u.calls > 0
        ],
    )?;
    Ok(())
}

/// 删除任务：冻结回合结果与归属后去掉任务与回合标识；同一任务换成同一个随机键，去重计数不变。
pub(super) fn forget_task(conn: &Connection, task_id: &str) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE usage_runs SET
           ended_at=COALESCE((SELECT ended_at FROM turns WHERE id=turn_id),ended_at),
           status=CASE WHEN COALESCE((SELECT status FROM turns WHERE id=turn_id),status) IN ('completed','failed')
             THEN COALESCE((SELECT status FROM turns WHERE id=turn_id),status) ELSE 'interrupted' END,
           space_id=COALESCE((SELECT space_id FROM tasks WHERE id=?1),space_id),
           project_id=COALESCE((SELECT project_id FROM tasks WHERE id=?1),project_id),
           task_key=CASE WHEN purpose='turn' THEN ?2 END,
           turn_id=NULL, task_id=NULL
         WHERE task_id=?1",
        [task_id, &new_id()],
    )?;
    Ok(())
}

impl Store {
    /// 记录一次辅助调用（知识库问答、边聊、偏离审计等）。
    pub fn record_aux_usage(&mut self, a: &AuxUsage) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO usage_runs(task_id,purpose,space_id,project_id,engine,status,started_at,ended_at)
             VALUES((SELECT id FROM tasks WHERE id=?1 AND deleted_at IS NULL),?2,
                    (SELECT space_id FROM projects WHERE id=?3),?3,?4,?5,?6,?7)",
            params![a.task_id, a.purpose, a.project_id, a.engine, a.status, a.started_at, a.ended_at],
        )?;
        let id = tx.last_insert_rowid();
        write_tokens(&tx, id, &a.usage, a.evidence)?;
        tx.commit()?;
        Ok(())
    }

    /// 单次扫描台账得到全部维度。厂家与模型在此归类，映射表更新后历史自动生效。
    pub fn usage_stats(&self, q: &UsageQuery) -> Result<UsageStats> {
        let (Some(&from), Some(&to)) = (q.edges.first(), q.edges.last()) else {
            return Err(super::StoreError::Invalid("缺少统计范围".into()));
        };
        if q.edges.len() < 2 || q.edges.windows(2).any(|w| w[0] >= w[1]) {
            return Err(super::StoreError::Invalid("统计范围无效".into()));
        }
        let projects = self.usage_projects()?;
        let project_of = |id: Option<&str>| match id {
            None => ProjectRef { key: String::new(), name: "独立 / 临时任务".into() },
            Some(id) => projects
                .get(id)
                .cloned()
                .unwrap_or_else(|| ProjectRef { key: id.to_string(), name: "已移除的项目".into() }),
        };

        let mut total = Groups::new();
        let mut previous = Groups::new();
        let mut buckets = vec![0i64; q.edges.len() - 1];
        let mut models = Groups::new();
        let mut model_info: HashMap<(String, String, String), ModelInfo> = HashMap::new();
        let mut by_project = Groups::new();
        let mut engines = Groups::new();
        let mut purposes = Groups::new();
        let mut by_task: Groups<Option<String>> = Groups::new();
        let mut days: BTreeMap<String, i64> = BTreeMap::new();
        let mut seen_projects: HashMap<String, (i64, String)> = HashMap::new();
        let mut spaces: HashSet<String> = HashSet::new();
        let mut first_at: Option<i64> = None;

        let mut st = self.conn.prepare(
            "SELECT r.id,r.started_at,date(r.started_at/1000,'unixepoch','localtime'),r.purpose,r.task_id,r.task_key,r.engine,
                    COALESCE(k.space_id,r.space_id),COALESCE(k.project_id,r.project_id),
                    COALESCE(t.status,r.status),COALESCE(t.ended_at,r.ended_at),
                    u.model,u.effort,u.effort_source,u.input_fresh,u.cache_read,u.cache_write,u.output,u.reasoning,u.requests,u.requests_exact
             FROM usage_runs r LEFT JOIN turns t ON t.id=r.turn_id LEFT JOIN tasks k ON k.id=r.task_id
             LEFT JOIN usage_tokens u ON u.run_id=r.id
             ORDER BY r.id",
        )?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let model: Option<String> = r.get(11)?;
            let run = Run {
                id: r.get(0)?,
                started_at: r.get(1)?,
                day: r.get(2)?,
                purpose: r.get(3)?,
                task_id: r.get(4)?,
                task_key: r.get(5)?,
                engine: r.get(6)?,
                space_id: r.get(7)?,
                project_id: r.get(8)?,
                status: r.get(9)?,
                ended_at: r.get(10)?,
                tokens: match model {
                    None => None,
                    Some(model) => Some(Tokens {
                        model,
                        effort: r.get(12)?,
                        effort_source: r.get(13)?,
                        fresh: r.get(14)?,
                        read: r.get(15)?,
                        write: r.get(16)?,
                        output: r.get(17)?,
                        reasoning: r.get(18)?,
                        requests: r.get(19)?,
                        exact: r.get(20)?,
                    }),
                },
            };
            let project = project_of(run.project_id.as_deref());
            first_at = Some(first_at.map_or(run.started_at, |x| x.min(run.started_at)));
            if !project.key.is_empty() {
                let e = seen_projects.entry(project.key.clone()).or_insert_with(|| (run.started_at, project.name.clone()));
                e.0 = e.0.min(run.started_at);
            }
            if let Some(s) = &run.space_id
                && !spaces.contains(s)
            {
                spaces.insert(s.clone());
            }

            let f = &q.filter;
            let differs = |want: &Option<String>, have: &str| want.as_deref().is_some_and(|w| w != have);
            if differs(&f.engine, &run.engine)
                || differs(&f.project, &project.key)
                || differs(&f.space, run.space_id.as_deref().unwrap_or(""))
                || differs(&f.purpose, &run.purpose)
            {
                continue;
            }
            if let Some(t) = &run.tokens {
                *days.entry(run.day.clone()).or_default() += t.total();
            }
            if q.previous.is_some_and(|(a, b)| (a..b).contains(&run.started_at)) {
                previous.add((), &run);
            }
            if !(from..to).contains(&run.started_at) {
                continue;
            }
            total.add((), &run);
            engines.add(run.engine.clone(), &run);
            purposes.add(run.purpose.clone(), &run);
            by_project.add((project.key, project.name), &run);
            if run.purpose == "turn" {
                by_task.add(run.task_id.clone(), &run);
            }
            if let Some(t) = &run.tokens {
                buckets[q.edges.partition_point(|&e| e <= run.started_at) - 1] += t.total();
                let m = identify(&t.model, &run.engine);
                let key = (m.vendor.to_string(), m.key, t.effort.clone());
                let info = model_info.entry(key.clone()).or_insert_with(|| (m.name, HashSet::new(), false));
                if !info.1.contains(&t.model) {
                    info.1.insert(t.model.clone());
                }
                info.2 |= t.effort_source == "requested";
                models.add(key, &run);
            }
        }

        let sum = |mut g: Groups<()>| g.0.remove(&()).map(|(a, _)| a.sum).unwrap_or_default();
        let models = models.rows(
            |key, sum| {
                let (name, raw, effort_requested) = model_info.get(&key).cloned().unwrap_or_default();
                let mut raw_ids: Vec<String> = raw.into_iter().filter(|s| !s.is_empty()).collect();
                raw_ids.sort();
                let (vendor, model, effort) = key;
                ModelUsage { vendor, model, name, raw_ids, effort, effort_requested, sum }
            },
            |m| (m.sum.total, format!("{} {} {}", m.vendor, m.name, m.effort)),
        );
        let group = |g: Groups<String>| g.rows(|key, sum| GroupUsage { key, sum }, |g| (g.sum.total, g.key.clone()));
        let mut tasks = by_task.rows(
            |task_id, sum| TaskUsage { task_id, title: String::new(), sum },
            |t| (t.sum.total, t.task_id.clone().unwrap_or_default()),
        );
        tasks.retain(|t| t.sum.total > 0);
        tasks.truncate(TASK_ROWS);
        for t in &mut tasks {
            t.title = match &t.task_id {
                Some(id) => self
                    .conn
                    .query_row("SELECT title FROM tasks WHERE id=?1", [id], |r| r.get(0))
                    .optional()?
                    .unwrap_or_default(),
                None => "已删除的任务".into(),
            };
        }
        let mut directory: Vec<(i64, ProjectRef)> =
            seen_projects.into_iter().map(|(key, (at, name))| (at, ProjectRef { key, name })).collect();
        directory.sort_by(|a, b| (a.0, &a.1.key).cmp(&(b.0, &b.1.key)));
        let mut spaces: Vec<String> = spaces.into_iter().collect();
        spaces.sort();
        let foreign_turns = if q.filter.is_empty() {
            self.conn.query_row(
                "SELECT COUNT(*) FROM turns t JOIN sessions s ON s.id=t.session_id JOIN tasks k ON k.id=s.task_id
                 WHERE s.exec_device<>?1 AND k.deleted_at IS NULL AND COALESCE(t.started_at,t.created_at)>=?2
                   AND COALESCE(t.started_at,t.created_at)<?3",
                params![self.device_id, from, to],
                |r| r.get(0),
            )?
        } else {
            0
        };
        Ok(UsageStats {
            sum: sum(total),
            previous: q.previous.map(|_| sum(previous)),
            buckets,
            models,
            projects: by_project.rows(
                |(key, name), sum| ProjectUsage { key, name, sum },
                |p| (p.sum.total, format!("{} {}", p.name, p.key)),
            ),
            engines: group(engines),
            purposes: group(purposes),
            tasks,
            days: days.into_iter().collect(),
            directory: directory.into_iter().map(|(_, p)| p).collect(),
            spaces,
            first_at,
            foreign_turns,
        })
    }

    /// 项目 ID → 分组键与名称。同仓的多条登记共用仓库标识，名称取未移除且最早的一条。
    pub fn usage_projects(&self) -> Result<HashMap<String, ProjectRef>> {
        let mut st = self.conn.prepare(
            "SELECT id,name,COALESCE(NULLIF(repo_key,''),id) FROM projects ORDER BY deleted_at IS NOT NULL, created_at, id",
        )?;
        let rows: Vec<(String, String, String)> =
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<std::result::Result<_, _>>()?;
        let mut names: HashMap<String, String> = HashMap::new();
        for (_, name, key) in &rows {
            names.entry(key.clone()).or_insert_with(|| name.clone());
        }
        Ok(rows
            .into_iter()
            .map(|(id, _, key)| {
                let name = names[&key].clone();
                (id, ProjectRef { key, name })
            })
            .collect())
    }
}

#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
