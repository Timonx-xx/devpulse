//! 接力模式：同一任务、同一工作区，由多个 Agent 依次完成规划 → 执行 → 检查。
//!
//! - 默认全自动：棒末核对没有问题就直接交给下一棒，检查不通过自动返工（有轮数上限）；
//!   越界、中断、额度耗尽、方案受阻、没有交接内容、验证不通过时停在确认卡，写明原因；
//! - 半自动：每一棒都停在确认卡，由用户看过交接内容后放行；
//! - 交接内容由前棒按固定格式产出，Runner 只补可核对的事实，不用模型总结模型；
//! - 棒前棒后各拍一次完整树快照，棒末核对越界改动；回退前先保存当前内容，额度耗尽时默认保留现场；
//! - 写入前拦截不可靠（工作区内的写入多数驱动不发审批），因此承诺是「棒末发现、停下、可还原」。

mod packet;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use devpulse_core::ids::now_ms;
use devpulse_core::model::{ItemKind, NewTask, Task, TaskDetail, TaskStatus, TitleSource, TurnItem, TurnStatus, WorkspaceMode};
use devpulse_core::store::Store;
use devpulse_core::store::relay::*;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::agents::{self, DriverKind};
use devpulse_core::capsule::is_sensitive_path;
use crate::drift::path_matches_rule;
use crate::engine::{RuntimeMode, DispatchInput, Engine, EngineError, EngineEvent, Result, auto_title};
use crate::{git, snapshot, verify};

pub use packet::{READ_ONLY_PHASE, RELAY_TAG, WRAP_UP_STEER};

const BACKGROUND_PROMPTS: usize = 6;
const BACKGROUND_PROMPT_CHARS: usize = 2_000;
const BACKGROUND_ANSWER_CHARS: usize = 6_000;

/// 正在处理接力动作的任务（拍快照、跑验证、回退），值为停止验证的开关。
#[derive(Default)]
pub(crate) struct RelayRuns {
    busy: Mutex<HashMap<String, Busy>>,
    /// 回合收尾处只有 `&self`，后台补问需要持有引擎
    engine: Mutex<Weak<Engine>>,
    /// 正等着自动进入下一步（补问、交棒）的任务
    moving: Mutex<HashSet<String>>,
}

struct Busy {
    verifying: bool,
    cancel: watch::Sender<bool>,
}

struct BusyGuard {
    engine: Arc<Engine>,
    task_id: String,
}

struct MoveGuard {
    engine: Arc<Engine>,
    task_id: String,
}

impl Drop for MoveGuard {
    fn drop(&mut self) {
        lock(&self.engine.relay_runs.moving).remove(&self.task_id);
        self.engine.relay_rest(&self.task_id);
        self.engine.emit_relay(&self.task_id);
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        lock(&self.engine.relay_runs.busy).remove(&self.task_id);
        self.engine.relay_rest(&self.task_id);
        self.engine.emit_relay(&self.task_id);
    }
}

/// 自动返工的轮数上限，超过后交给用户判断。
const AUTO_REWORKS: usize = 2;

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct RelayPlan {
    pub legs: Vec<NewRelayLeg>,
    /// 全自动（默认）；`false` 为半自动，每棒等用户放行
    #[serde(default = "yes")]
    pub auto: bool,
    #[serde(default)]
    pub criteria: Vec<String>,
    #[serde(default)]
    pub allowed_paths: Vec<String>,
    #[serde(default)]
    pub forbidden_paths: Vec<String>,
    #[serde(default)]
    pub verify_commands: Vec<String>,
}

/// 确认卡上的决定。除 `accept_violations` 外都可省略，省略即沿用原值。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RelayDecision {
    pub ordinal: i64,
    pub packet: Option<HandoffPacket>,
    pub note: String,
    pub accept_violations: bool,
    pub criteria: Option<Vec<String>>,
    pub allowed_paths: Option<Vec<String>>,
    pub forbidden_paths: Option<Vec<String>>,
    pub verify_commands: Option<Vec<String>>,
    /// 紧跟本棒之后追加的棒（检查不通过时返工）
    pub append: Vec<NewRelayLeg>,
    /// 调整下一棒的 Agent、模型与要求
    pub next: Option<NewRelayLeg>,
    /// 由全自动放行，不是用户点的
    #[serde(skip)]
    pub auto: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayRunMode {
    /// 开始尚未启动的一棒
    Start,
    /// 保留现场接着做（中断、额度耗尽后换 Agent 的默认方式）
    Continue,
    /// 回到棒前重做；当前内容会先保存
    Redo,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct RelayAgent {
    pub engine: String,
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RelayView {
    pub chain: RelayChain,
    /// Runner 正在处理，界面应禁用操作
    pub busy: bool,
    pub verifying: bool,
    /// 验证结果是否仍对应当前内容
    pub verify_fresh: bool,
    /// 棒末快照之后又变过的文件
    pub drifted: Vec<String>,
    /// 直接改原目录：回退会连同用户自己的改动一起还原
    pub in_place: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn invalid(msg: impl Into<String>) -> EngineError {
    EngineError::Invalid(msg.into())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| invalid(format!("后台处理中断：{e}")))?
}

fn clean_list(v: &[String]) -> Vec<String> {
    v.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

fn criteria_of(v: &[String]) -> Vec<Criterion> {
    clean_list(v).into_iter().enumerate().map(|(i, text)| Criterion { id: format!("AC-{}", i + 1), text }).collect()
}

fn clean_leg(l: &NewRelayLeg) -> NewRelayLeg {
    let opt = |v: &Option<String>| v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    NewRelayLeg { role: l.role, engine: l.engine.trim().to_lowercase(), model: opt(&l.model), effort: opt(&l.effort), instruction: l.instruction.trim().to_string() }
}

fn verify_key(project_id: &str) -> String {
    format!("relay_verify:{project_id}")
}

/// 步骤流里显示的本棒消息；完整交接内容另附，不占对话气泡。
fn leg_prompt(leg: &RelayLeg, total: usize) -> String {
    let ask = match (leg.state.instruction.trim(), leg.role) {
        ("", RelayRole::Plan) => "请根据目标给出可直接执行的定稿。",
        ("", RelayRole::Execute) => "请按已确认的定稿实现。",
        ("", RelayRole::Review) => "请检查接力以来的改动是否达到目标。",
        (s, _) => s,
    };
    format!("【接力 {}/{total} · {}】{ask}", leg.ordinal, leg.role.label())
}

/// 本回合最后的答复与其中的交接块所在消息。
fn final_answer(items: &[TurnItem]) -> String {
    let texts: Vec<&str> = items
        .iter()
        .filter(|i| i.kind == ItemKind::AgentMessage)
        .filter_map(|i| i.payload.get("text").and_then(|t| t.as_str()))
        .filter(|t| !t.trim().is_empty())
        .collect();
    let Some(at) = texts.iter().rposition(|t| packet::has_block(t)).or(texts.len().checked_sub(1)) else {
        return String::new();
    };
    // 有的 Agent 把交接块单独发成一条，正文在前一条
    if at > 0 && packet::has_block(texts[at]) && packet::strip_block(texts[at]).chars().count() < 80 {
        return format!("{}\n\n{}", texts[at - 1], texts[at]);
    }
    texts[at].to_string()
}

/// 前棒是否打开过某个文件：只看工具记录，不推断结论对不对。
fn read_record(items: &[TurnItem], driver: DriverKind, rel: &str) -> &'static str {
    let tools: Vec<String> = items
        .iter()
        .filter(|i| matches!(i.kind, ItemKind::Command | ItemKind::ToolCall | ItemKind::FileChange))
        .map(|i| i.payload.to_string().replace("\\\\", "/"))
        .collect();
    if tools.iter().any(|t| t.contains(rel)) {
        return "recorded";
    }
    // 只有 Claude 的读取一定带完整路径；用过 Shell 或其他驱动时，可能经通配符、管道读到
    let shell = items.iter().any(|i| i.kind == ItemKind::Command);
    if driver == DriverKind::ClaudeStream && !shell { "none" } else { "unknown" }
}

fn changed_between(cwd: &Path, a: &str, b: &str) -> Result<Vec<ChangedFile>> {
    if a == b {
        return Ok(vec![]);
    }
    let root = git::toplevel(cwd)?;
    let prefix = snapshot::prefix(cwd)?;
    Ok(git::diff_stat_range(&root, a, b)?
        .into_iter()
        .map(|f| ChangedFile {
            // 项目只是仓库子目录时，目录外的改动用 `../` 标出，必定算越界
            path: f.path.strip_prefix(&prefix).map(str::to_string).unwrap_or_else(|| format!("../{}", f.path)),
            status: f.status,
            additions: f.additions,
            deletions: f.deletions,
        })
        .collect())
}

/// 重命名在统计里只剩新路径；越界核对需要看到被移走的原路径。
fn moved_away(cwd: &Path, a: &str, b: &str) -> Result<Vec<String>> {
    let root = git::toplevel(cwd)?;
    let prefix = snapshot::prefix(cwd)?;
    let raw = git::run_bytes(&root, &["diff", "--no-ext-diff", "--name-only", "--no-renames", "-z", a, b, "--"])?;
    Ok(raw
        .split(|c| *c == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .map(|p| p.strip_prefix(&prefix).map(str::to_string).unwrap_or_else(|| format!("../{p}")))
        .collect())
}

fn violations(role: RelayRole, spec: &RelaySpec, paths: &[String]) -> Vec<Violation> {
    let mut out = Vec::new();
    for p in paths {
        let reason = if role.read_only() {
            format!("{}棒不应改动文件", role.label())
        } else if p.starts_with("../") {
            "在项目目录之外".into()
        } else if let Some(r) = spec.forbidden_paths.iter().find(|r| path_matches_rule(p, r)) {
            format!("命中禁止路径 {r}")
        } else if !spec.allowed_paths.is_empty() && !spec.allowed_paths.iter().any(|r| path_matches_rule(p, r)) {
            "不在允许范围内".into()
        } else {
            continue;
        };
        out.push(Violation { path: p.clone(), reason });
    }
    out
}

fn chain_diff(cwd: &Path, base: &TreeSnapshot, head: &TreeSnapshot) -> Result<Option<packet::ChainDiff>> {
    let files = changed_between(cwd, &base.commit, &head.commit)?;
    if files.is_empty() {
        return Ok(None);
    }
    let (sensitive, open): (Vec<_>, Vec<_>) = files.iter().map(|f| f.path.clone()).partition(|p| is_sensitive_path(p));
    let inside: Vec<&str> = open.iter().filter(|p| !p.starts_with("../")).map(String::as_str).collect();
    let mut patch = String::new();
    // 逐批取，避免文件多时命令行过长
    for part in inside.chunks(200) {
        let mut args = vec!["--literal-pathspecs", "diff", "--no-ext-diff", "--no-color", "--relative", "-M", &base.commit, &head.commit, "--"];
        args.extend(part);
        patch.push_str(&git::run(cwd, &args)?);
        patch.push('\n');
    }
    let total_lines = patch.lines().count();
    Ok(Some(packet::ChainDiff { base: base.commit.clone(), head: head.commit.clone(), files, patch: Some(patch), total_lines, sensitive }))
}

/// 全自动在这一棒之后怎么走。
enum AutoStep {
    Next(Vec<NewRelayLeg>),
    Hold(String),
}

/// 棒末能否不经用户直接往下走。只看 Runner 核对的事实与约定字段，拿不准就停下。
fn auto_step(c: &RelayChain, leg: &RelayLeg) -> AutoStep {
    let hold = |s: &str| AutoStep::Hold(s.into());
    match &leg.state.checks {
        Some(k) if k.snapshot_error.is_some() => return hold("未能核对本棒的改动"),
        Some(k) if !k.violations.is_empty() => return hold("本棒有越界改动"),
        Some(_) => {}
        None => return hold("未能核对本棒的改动"),
    }
    let Some(p) = &leg.state.packet else { return hold("本棒没有给出合格的交接内容") };
    if p.blocked.is_some() {
        return hold("方案与源码不符，需要你决定");
    }
    let next = c.leg(leg.ordinal + 1);
    if leg.role == RelayRole::Review {
        match p.verdict.as_deref() {
            Some("rework") if next.is_some_and(|n| n.role == RelayRole::Execute) => return AutoStep::Next(vec![]),
            Some("rework") => {
                let rounds = c.legs.iter().filter(|l| l.ordinal < leg.ordinal && l.role == RelayRole::Review && l.state.packet.as_ref().is_some_and(|p| p.verdict.as_deref() == Some("rework"))).count();
                if rounds >= AUTO_REWORKS {
                    return AutoStep::Hold(format!("已自动返工 {AUTO_REWORKS} 轮，检查仍未通过"));
                }
                let Some(fix) = c.legs.iter().rev().find(|l| l.ordinal < leg.ordinal && l.role == RelayRole::Execute) else { return hold("检查未通过，前面没有可返工的执行棒") };
                if c.legs.len() + 2 > MAX_LEGS {
                    return hold("检查未通过，棒数已到上限");
                }
                let again = |l: &RelayLeg| NewRelayLeg { role: l.role, engine: l.engine.clone(), model: l.model.clone(), effort: l.effort.clone(), instruction: String::new() };
                return AutoStep::Next(vec![again(fix), again(leg)]);
            }
            Some(_) => {}
            None => return hold("检查棒没有给出通过或返工的结论"),
        }
    }
    // 后面还有人把关时先往下走；要收尾时，每条验收标准都得有「满足」的交代
    let met = |id: &str| p.acceptance.iter().any(|a| a.id.trim().eq_ignore_ascii_case(id) && a.status == "met");
    if next.is_none() && leg.role != RelayRole::Plan && c.spec.criteria.iter().any(|a| !met(&a.id)) {
        return hold("还有验收标准没有确认满足");
    }
    AutoStep::Next(vec![])
}

impl Engine {
    fn relay_db(&self) -> MutexGuard<'_, Store> {
        lock(self.store())
    }

    pub(crate) fn emit_relay(&self, task_id: &str) {
        self.emit_public(EngineEvent::RelayUpdated { task_id: task_id.to_string(), done: false });
    }

    fn relay_hold(self: &Arc<Self>, task_id: &str) -> Result<BusyGuard> {
        *lock(&self.relay_runs.engine) = Arc::downgrade(self);
        let mut busy = lock(&self.relay_runs.busy);
        if busy.contains_key(task_id) {
            return Err(invalid("接力正在处理上一个操作，请稍候"));
        }
        busy.insert(task_id.to_string(), Busy { verifying: false, cancel: watch::channel(false).0 });
        drop(busy);
        self.emit_relay(task_id);
        Ok(BusyGuard { engine: self.clone(), task_id: task_id.to_string() })
    }

    pub(crate) fn relay_busy(&self, task_id: &str) -> bool {
        lock(&self.relay_runs.busy).contains_key(task_id)
    }

    /// 接力正要自己进入下一步（补问或交棒）。
    pub(crate) fn relay_moving(&self, task_id: &str) -> bool {
        lock(&self.relay_runs.moving).contains(task_id)
    }

    /// 后台处理结束却没有接着跑：接力停在卡片上，任务回到待处理。
    fn relay_rest(&self, task_id: &str) {
        if self.relay_moving(task_id) || self.relay_busy(task_id) {
            return;
        }
        let rested = {
            let mut s = self.relay_db();
            let parked = s.open_relay(task_id).ok().flatten().is_some_and(|c| c.status == "awaiting");
            let idle = parked && !s.is_task_busy(task_id).unwrap_or(true) && s.get_task(task_id).is_ok_and(|t| t.status == TaskStatus::Active);
            idle && s.set_task_status(task_id, TaskStatus::Attention).is_ok()
        };
        if rested {
            self.emit_task(task_id);
        }
    }

    /// 切换全自动 / 半自动，运行中也可以；从下一次交棒起生效。
    pub async fn relay_set_auto(self: &Arc<Self>, task_id: &str, auto: bool) -> Result<RelayView> {
        {
            let mut s = self.relay_db();
            s.ensure_local_exec(task_id)?;
            let c = s.open_relay(task_id)?.ok_or_else(|| invalid("这个任务没有进行中的接力"))?;
            s.set_relay_auto(&c.id, auto)?;
        }
        self.emit_relay(task_id);
        self.relay_view_now(task_id).await
    }

    /// 停止正在运行的验证命令。
    pub fn relay_stop_verify(&self, task_id: &str) {
        if let Some(b) = lock(&self.relay_runs.busy).get(task_id) {
            let _ = b.cancel.send(true);
        }
    }

    fn relay_cwd(&self, task_id: &str) -> Result<PathBuf> {
        let s = self.relay_db().current_session(task_id)?;
        s.cwd.map(PathBuf::from).filter(|p| p.is_dir()).ok_or_else(|| invalid("任务的工作区不在本机或已释放，请先恢复工作区"))
    }

    /// 取出可操作的接力：未结束，且当前没有 Agent 在跑。
    fn relay_idle(&self, task_id: &str) -> Result<RelayChain> {
        let s = self.relay_db();
        s.ensure_local_exec(task_id)?;
        let c = s.open_relay(task_id)?.ok_or_else(|| invalid("这个任务没有进行中的接力"))?;
        if c.status == "running" || s.is_task_busy(task_id)? {
            return Err(invalid("本棒还在运行，请先停止或等它结束"));
        }
        Ok(c)
    }

    // -------------------------------------------------------- 发起

    fn check_plan(&self, plan: &RelayPlan) -> Result<(RelaySpec, Vec<NewRelayLeg>)> {
        let legs: Vec<NewRelayLeg> = plan.legs.iter().map(clean_leg).collect();
        if !(MIN_LEGS..=MAX_LEGS).contains(&legs.len()) {
            return Err(invalid(format!("接力需要 {MIN_LEGS}–{MAX_LEGS} 棒")));
        }
        for l in &legs {
            self.check_relay_agent(&l.engine)?;
        }
        let spec = RelaySpec {
            criteria: criteria_of(&plan.criteria),
            allowed_paths: clean_list(&plan.allowed_paths),
            forbidden_paths: clean_list(&plan.forbidden_paths),
            verify_commands: verify::clean_commands(&plan.verify_commands).map_err(invalid)?,
            ..Default::default()
        };
        Ok((spec, legs))
    }

    fn check_relay_agent(&self, engine: &str) -> Result<()> {
        if engine.starts_with("bot:") {
            return Err(invalid("Bot 不在本机工作区里运行，不能参加接力"));
        }
        match agents::resolve_config(&self.relay_db(), engine) {
            Some(_) => Ok(()),
            None => Err(invalid(format!("未找到 Agent 配置：{engine}"))),
        }
    }

    /// 新建任务并开始第 1 棒。工作区先就绪再返回，第 1 棒在后台启动。
    pub async fn relay_create(self: &Arc<Self>, mut input: NewTask, first: DispatchInput, plan: RelayPlan) -> Result<TaskDetail> {
        let goal = first.text.trim().to_string();
        if goal.is_empty() {
            return Err(invalid("请输入任务内容"));
        }
        let (mut spec, legs) = self.check_plan(&plan)?;
        spec.goal = goal.clone();
        if input.scratch || input.project_id.is_none() {
            return Err(invalid("接力要在 Git 项目里进行：没有 Git 就无法拍快照和回退"));
        }
        input.engine = Some(legs[0].engine.clone());
        let named = input.title.as_deref().is_some_and(|t| !t.trim().is_empty());
        if !named {
            input.title = None;
        }
        let d = self.relay_db().create_task(&input)?;
        let id = d.task.id.clone();
        let made = async {
            if !named {
                self.relay_db().rename_task(&id, &auto_title(&goal), TitleSource::Auto)?;
            }
            let session = d.sessions.last().cloned().ok_or_else(|| invalid("会话创建失败"))?;
            let (me, task, base) = (self.clone(), d.task.clone(), input.base_ref.clone());
            blocking(move || me.prepare_workspace(&task, &session, base.as_deref())).await?;
            if !git::is_repo(&self.relay_cwd(&id)?) {
                return Err(invalid("项目目录不是 Git 仓库：没有 Git 就无法拍快照和回退，不能接力"));
            }
            self.relay_db().create_relay(&id, &spec, &legs, plan.auto)?;
            Ok(())
        }
        .await;
        if let Err(e) = made {
            let _ = self.delete_task(&id).await;
            return Err(e);
        }
        self.remember_verify(input.project_id.as_deref(), &spec.verify_commands);
        let hold = self.relay_hold(&id)?;
        self.emit_task(&id);
        let me = self.clone();
        let task_id = id.clone();
        tokio::spawn(async move {
            let _hold = hold;
            let _ = me.relay_launch(&task_id, 1, false, Some(first)).await;
        });
        Ok(self.relay_db().task_detail(&id)?)
    }

    /// 在已有任务上发起接力，此前的用户原话与最后答复一并带给各棒。
    pub async fn relay_start(self: &Arc<Self>, task_id: &str, first: DispatchInput, plan: RelayPlan) -> Result<RelayView> {
        if self.relay_db().acceptance(task_id)?.is_some() {
            return Err(invalid("开了核验的任务暂不支持接力"));
        }
        let goal = first.text.trim().to_string();
        if goal.is_empty() {
            return Err(invalid("请输入这次接力要完成的内容"));
        }
        let (mut spec, legs) = self.check_plan(&plan)?;
        let hold = self.relay_hold(task_id)?;
        let detail = {
            let s = self.relay_db();
            s.ensure_local_exec(task_id)?;
            if s.is_task_busy(task_id)? {
                return Err(invalid("任务还在运行，请先停止或等它结束"));
            }
            if s.is_open_race_task(task_id)? {
                return Err(invalid("任务正在参加赛马，选出胜者后再接力"));
            }
            s.task_detail(task_id)?
        };
        if !git::is_repo(&self.relay_cwd(task_id)?) {
            return Err(invalid("任务目录不是 Git 仓库：没有 Git 就无法拍快照和回退，不能接力"));
        }
        spec.goal = goal;
        spec.background = background(&detail);
        self.relay_db().create_relay(task_id, &spec, &legs, plan.auto)?;
        self.remember_verify(detail.task.project_id.as_deref(), &spec.verify_commands);
        let me = self.clone();
        let id = task_id.to_string();
        tokio::spawn(async move {
            let _hold = hold;
            let _ = me.relay_launch(&id, 1, false, Some(first)).await;
        });
        self.relay_view(task_id).await?.ok_or_else(|| invalid("接力创建失败"))
    }

    fn remember_verify(&self, project_id: Option<&str>, commands: &[String]) {
        if let (Some(p), false) = (project_id, commands.is_empty()) {
            let _ = self.relay_db().meta_set(&verify_key(p), serde_json::to_string(commands).ok().as_deref());
        }
    }

    /// 项目上次使用的验证命令，用来预填。
    pub fn relay_verify_defaults(&self, project_id: &str) -> Vec<String> {
        let raw = self.relay_db().meta_get(&verify_key(project_id)).ok().flatten();
        raw.and_then(|r| serde_json::from_str(&r).ok()).unwrap_or_default()
    }

    // -------------------------------------------------------- 启动一棒

    /// 拍棒前快照、渲染交接内容并派发。`resuming` 时沿用原来的棒前快照，越界检查仍覆盖整棒。
    async fn relay_launch(self: &Arc<Self>, task_id: &str, ordinal: i64, resuming: bool, first: Option<DispatchInput>) -> Result<()> {
        let res = self.relay_launch_inner(task_id, ordinal, resuming, first).await;
        if let Err(e) = &res {
            // 没能跑起来：停在确认卡并写明原因，工作区不动
            let mut s = self.relay_db();
            if let Ok(Some(mut c)) = s.open_relay(task_id) {
                if let Some(mut l) = c.leg(ordinal).cloned().filter(|l| l.status != "awaiting" && l.status != "confirmed") {
                    // 用户在准备阶段点了停止时，中断原因已经记下
                    if l.status != "interrupted" || l.state.failure_kind.as_deref() != Some("user_stopped") {
                        l.state.failure_kind = Some("start_failed".into());
                        l.state.failure = Some(e.to_string());
                        l.state.ended_at = Some(now_ms());
                    }
                    l.status = "interrupted".into();
                    let _ = s.save_relay_leg(&c.id, &l);
                }
                c.status = "awaiting".into();
                c.current = ordinal;
                let _ = s.save_relay(&c);
            }
            let idle = !s.is_task_busy(task_id).unwrap_or(true);
            if idle {
                let _ = s.set_task_status(task_id, TaskStatus::Attention);
            }
            drop(s);
            self.emit_task(task_id);
            self.emit_relay(task_id);
        }
        res
    }

    async fn relay_launch_inner(self: &Arc<Self>, task_id: &str, ordinal: i64, resuming: bool, first: Option<DispatchInput>) -> Result<()> {
        let (chain, session, turns) = {
            let s = self.relay_db();
            let c = s.open_relay(task_id)?.ok_or_else(|| invalid("这个任务没有进行中的接力"))?;
            let turns = s.task_detail(task_id)?.turns.len();
            (c, s.current_session(task_id)?, turns)
        };
        let mut leg = chain.leg(ordinal).cloned().ok_or_else(|| invalid("接力棒次不存在"))?;
        let cwd = self.relay_cwd(task_id)?;
        let cfg = agents::resolve_config(&self.relay_db(), &leg.engine).ok_or_else(|| invalid(format!("未找到 Agent 配置：{}", leg.engine)))?;
        leg.state.attempt += 1;
        (leg.state.nudged, leg.state.draft) = (false, String::new());

        let (c, l) = (chain.clone(), leg.clone());
        let diff_tool = cfg.driver != DriverKind::GrokStream;
        // Grok 在后台不能请求审批，被拒一次就整轮结束
        let shell = cfg.driver != DriverKind::GrokStream || (self.settings().mode == RuntimeMode::FullAccess && !leg.role.read_only());
        let (now, between, context) = blocking(move || {
            let now = snapshot::take(&cwd, &format!("{}/{}-{}-before", c.id, l.ordinal, l.state.attempt))?;
            let prev = if resuming { l.state.after.clone() } else { c.leg(l.ordinal - 1).and_then(|p| p.state.after.clone()) };
            let between = match &prev {
                Some(p) => changed_between(&cwd, &p.tree, &now.tree)?.into_iter().map(|f| f.path).collect(),
                None => vec![],
            };
            let base = c.legs.first().and_then(|f| f.state.before.clone());
            let max = if diff_tool { packet::INLINE_DIFF_LINES } else { packet::INLINE_DIFF_LINES_NO_TOOL };
            let diff = match &base {
                Some(b) => chain_diff(&cwd, b, &now)?.map(|d| d.fit(max)),
                None => None,
            };
            let verify = c.verify.as_ref().map(|v| (v, v.tree == now.tree));
            let context = packet::render(&packet::RenderInput { cwd: &cwd, chain: &c, leg: &l, before: &now, between: &between, diff, verify, resuming, diff_tool, shell });
            Ok((now, between, context))
        })
        .await?;

        let st = &mut leg.state;
        if !resuming || st.before.is_none() {
            st.before = Some(now);
        }
        st.context = context;
        st.checks = Some(LegChecks { between, ..Default::default() });
        self.relay_mark_running(&chain, &mut leg)?;

        let mut input = match first {
            // 附件与知识库选择只随第 1 棒提供
            Some(f) => f,
            None => DispatchInput { attachments: self.relay_attachments(task_id), ..Default::default() },
        };
        input.text = leg_prompt(&leg, chain.legs.len());
        input.agent = Some(leg.engine.clone());
        input.model = leg.model.clone();
        input.effort = leg.effort.clone();
        input.read_only = leg.role.read_only();
        // 换 Agent 会另起会话；同一 Agent 接着跑下一棒时也要全新上下文
        input.intent = Some(match (turns, session.engine == leg.engine) {
            (0, _) => "start".into(),
            (_, true) => "fresh_context".into(),
            _ => "follow_up".into(),
        });
        let turn = self.dispatch_turn(task_id, input).await?;
        self.relay_db().set_relay_leg_turn(&chain.id, ordinal, &turn.id)?;
        Ok(())
    }

    fn relay_mark_running(&self, chain: &RelayChain, leg: &mut RelayLeg) -> Result<()> {
        leg.status = "running".into();
        leg.turn_id = None;
        let st = &mut leg.state;
        (st.after, st.packet, st.packet_error, st.failure, st.failure_kind, st.ended_at) = (None, None, None, None, None, None);
        st.output.clear();
        (st.accepted_violations, st.auto_passed, st.hold) = (false, false, None);
        st.started_at = Some(now_ms());
        let mut c = chain.clone();
        c.status = "running".into();
        c.current = leg.ordinal;
        {
            let mut s = self.relay_db();
            s.save_relay_leg(&c.id, leg)?;
            s.save_relay(&c)?;
        }
        self.emit_relay(&c.task_id);
        Ok(())
    }

    /// 第 1 棒随附的文件（已复制到任务目录），后面各棒沿用。
    fn relay_attachments(&self, task_id: &str) -> Vec<String> {
        let Ok(d) = self.relay_db().task_detail(task_id) else { return vec![] };
        let of_first = self.relay_db().open_relay(task_id).ok().flatten().and_then(|c| c.legs.first().and_then(|l| l.turn_id.clone()));
        d.items
            .iter()
            .filter(|i| i.kind == ItemKind::Notice && Some(&i.turn_id) == of_first.as_ref())
            .filter(|i| i.payload.get("type").and_then(|t| t.as_str()) == Some("attachments"))
            .filter_map(|i| i.payload.get("files")?.as_array())
            .flatten()
            .filter_map(|f| f.get("path")?.as_str())
            .filter(|p| Path::new(p).is_file())
            .map(str::to_string)
            .collect()
    }

    // -------------------------------------------------------- 与派活引擎的衔接

    /// 用户直接在输入框追问：接力停在某一棒时，视为对该棒的补充。没有进行中的接力则原样放行。
    pub(crate) async fn relay_admit(self: &Arc<Self>, task_id: &str, input: &mut DispatchInput) -> Result<Option<(RelayChain, RelayLeg)>> {
        let Some(c) = self.relay_db().open_relay(task_id)? else { return Ok(None) };
        *lock(&self.relay_runs.engine) = Arc::downgrade(self);
        let leg = c.current_leg().cloned().ok_or_else(|| invalid("接力状态异常，请结束接力后继续"))?;
        if leg.status == "running" {
            return Ok(None);
        }
        if self.relay_busy(task_id) {
            return Err(invalid("接力正在处理上一个操作，请稍候"));
        }
        if leg.state.before.is_none() || leg.turn_id.is_none() || !matches!(leg.status.as_str(), "awaiting" | "interrupted") {
            return Err(invalid("这一棒还没有开始，请在接力卡片上操作"));
        }
        let other = input.agent.as_deref().map(str::trim).filter(|a| !a.is_empty()).is_some_and(|a| !a.eq_ignore_ascii_case(&leg.engine));
        if other || self.relay_db().current_session(task_id)?.engine != leg.engine {
            return Err(invalid("接力进行中，请在接力卡片上换 Agent，或先结束接力"));
        }
        if input.intent.as_deref() == Some("fresh_context") {
            return Err(invalid("接力进行中不能清空上下文；可在接力卡片上重做本棒，或先结束接力"));
        }
        input.read_only = leg.role.read_only();
        let mut next = leg.clone();
        next.state.context = packet::follow_up_reminder(leg.role, &c.spec.criteria);
        self.relay_mark_running(&c, &mut next)?;
        Ok(Some((c, leg)))
    }

    /// 追问没能发出去：恢复到追问前的状态，原来的交接包不丢。
    pub(crate) fn relay_admit_failed(&self, (chain, leg): &(RelayChain, RelayLeg)) {
        let mut s = self.relay_db();
        let still = s.get_relay(&chain.id).is_ok_and(|c| c.leg(leg.ordinal).is_some_and(|l| l.status == "running"));
        if still {
            let _ = s.save_relay_leg(&chain.id, leg);
            let _ = s.save_relay(chain);
        }
        drop(s);
        self.emit_relay(&chain.task_id);
    }

    /// 本次派发要附给 Agent 的接力上下文。
    pub(crate) fn relay_context(&self, task_id: &str) -> Option<String> {
        let c = self.relay_db().open_relay(task_id).ok()??;
        let l = c.current_leg().filter(|l| l.status == "running")?;
        (!l.state.context.is_empty()).then(|| l.state.context.clone())
    }

    pub(crate) fn relay_open(&self, task_id: &str) -> bool {
        self.relay_db().has_open_relay(task_id).unwrap_or(false)
    }

    /// 当前棒需要按需查看改动时，给原生探索类 Agent 也挂上增量 Diff 工具。
    pub(crate) fn relay_needs_diff(&self, task_id: &str) -> bool {
        self.relay_db().open_relay(task_id).ok().flatten().is_some_and(|c| c.current > 1)
    }

    /// 回合结束：拍棒后快照、解析交接块、核对越界，然后停在确认卡。返回通知标题与级别。
    pub(crate) fn relay_turn_settled(&self, task_id: &str, turn_id: Option<&str>, status: TurnStatus, failure: Option<(&str, &str)>) -> Option<(String, &'static str)> {
        let (chain, mut leg, items) = {
            let s = self.relay_db();
            let c = s.open_relay(task_id).ok()??;
            let l = c.current_leg().filter(|l| l.status == "running")?.clone();
            let d = s.task_detail(task_id).ok()?;
            let since = l.state.started_at.unwrap_or(0);
            let turn = match turn_id {
                Some(id) => d.turns.iter().find(|t| t.id == id),
                // 准备阶段就被停下时，本棒还没有回合
                None => d.turns.last().filter(|t| t.created_at >= since),
            };
            // 迟到的旧回合与本棒无关
            if turn.is_some_and(|t| t.created_at < since) {
                return None;
            }
            let tid = turn.map(|t| t.id.clone());
            (c, l, d.items.into_iter().filter(|i| Some(&i.turn_id) == tid.as_ref()).collect::<Vec<_>>())
        };
        if let Some(i) = items.first() {
            leg.turn_id = Some(i.turn_id.clone());
        }
        let answer = final_answer(&items);
        leg.state.output = packet::strip_block(&answer);
        // 补交失败时保留原来的答复
        if leg.state.output.is_empty() {
            leg.state.output = std::mem::take(&mut leg.state.draft);
        }
        match packet::parse(&answer) {
            Ok(p) => leg.state.packet = Some(p),
            Err(e) => leg.state.packet_error = Some(e),
        }
        leg.state.ended_at = Some(now_ms());
        self.relay_inspect(&chain, &mut leg, &items);
        let done = status == TurnStatus::Completed;
        leg.status = if done { "awaiting" } else { "interrupted" }.into();
        if !done {
            let (k, m) = failure.unwrap_or(("user_stopped", "本棒已停止"));
            leg.state.failure_kind = Some(k.into());
            leg.state.failure = Some(m.into());
        }
        let clean = leg.state.checks.as_ref().is_some_and(|c| c.violations.is_empty() && c.snapshot_error.is_none());
        let nudge = done && clean && leg.state.packet.is_none() && !leg.state.nudged;
        let pass = !nudge && done && chain.auto && {
            match auto_step(&chain, &leg) {
                AutoStep::Next(_) => true,
                AutoStep::Hold(why) => {
                    leg.state.hold = Some(why);
                    false
                }
            }
        };
        {
            let mut s = self.relay_db();
            let _ = s.save_relay_leg(&chain.id, &leg);
            let _ = s.save_relay(&RelayChain { status: "awaiting".into(), ..chain.clone() });
        }
        if nudge || pass {
            self.relay_follow(task_id, &chain.id, leg.ordinal, nudge);
        }
        self.emit_relay(task_id);
        let at = format!("第 {}/{} 棒 · {}", leg.ordinal, chain.legs.len(), leg.role.label());
        let bad = leg.state.checks.as_ref().is_some_and(|c| !c.violations.is_empty() || c.snapshot_error.is_some());
        Some(match (&leg.state, done) {
            _ if nudge => (format!("{at}正在补交接内容"), "info"),
            _ if pass => (format!("{at}已完成"), "info"),
            (_, true) if bad => (format!("{at}改动越界 · 待你处理"), "warn"),
            (s, true) if s.packet.as_ref().is_some_and(|p| p.blocked.is_some()) => (format!("{at}已停下 · 方案与源码不符"), "warn"),
            (s, true) if s.hold.is_some() => (format!("{at}已停下 · {}", s.hold.as_deref().unwrap_or_default()), "warn"),
            (_, true) => (format!("{at}已完成 · 待你确认"), "success"),
            (s, false) if s.failure_kind.as_deref() == Some("quota_exhausted") => (format!("{at}额度耗尽 · 现场已保留"), "warn"),
            _ => (format!("{at}已中断 · 现场已保留"), "warn"),
        })
    }

    /// 等上一回合收尾后自动进入下一步。
    ///
    /// `nudge`：有的 Agent 遇到被拦截的操作会不留结论就结束，自动请它收尾一次，仍没有才交给用户处理；
    /// 否则为全自动交棒。
    fn relay_follow(&self, task_id: &str, relay_id: &str, ordinal: i64, nudge: bool) {
        let (Some(me), Ok(rt)) = (lock(&self.relay_runs.engine).upgrade(), tokio::runtime::Handle::try_current()) else { return };
        let (task_id, relay_id) = (task_id.to_string(), relay_id.to_string());
        lock(&self.relay_runs.moving).insert(task_id.clone());
        let guard = MoveGuard { engine: me.clone(), task_id: task_id.clone() };
        rt.spawn(async move {
            let _guard = guard;
            // 等上一回合收尾；用户在此期间自己操作了就不再打扰
            for _ in 0..100 {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                let ready = {
                    let mut s = me.relay_db();
                    let Ok(Some(c)) = s.open_relay(&task_id) else { return };
                    let Some(mut l) = c.current_leg().filter(|l| c.id == relay_id && l.ordinal == ordinal && l.status == "awaiting" && !(nudge && l.state.nudged)).cloned() else { return };
                    let idle = !s.is_task_busy(&task_id).unwrap_or(true) && !me.is_task_runtime_busy(&task_id) && !me.relay_busy(&task_id);
                    if idle && nudge {
                        l.state.nudged = true;
                        l.state.draft = l.state.output.clone();
                        let _ = s.save_relay_leg(&c.id, &l);
                    }
                    idle
                };
                if ready && !nudge {
                    if let Err(why) = me.relay_pass(&task_id, ordinal).await {
                        me.relay_hold_at(&task_id, ordinal, &why);
                    }
                    return;
                }
                if ready {
                    let _ = me.dispatch(&task_id, DispatchInput { text: packet::NUDGE.into(), ..Default::default() }).await;
                    return;
                }
            }
        });
    }

    /// 全自动放行一棒。`Err` 是停下的原因。
    async fn relay_pass(self: &Arc<Self>, task_id: &str, ordinal: i64) -> std::result::Result<(), String> {
        let load = || self.relay_db().open_relay(task_id).ok().flatten().and_then(|c| c.current_leg().filter(|l| l.ordinal == ordinal).cloned().map(|l| (c, l)));
        let Some((c, leg)) = load() else { return Ok(()) };
        // 等待期间改成了半自动
        if !c.auto {
            return Ok(());
        }
        let append = match auto_step(&c, &leg) {
            AutoStep::Next(v) => v,
            AutoStep::Hold(why) => return Err(why),
        };
        let last = append.is_empty() && c.leg(ordinal + 1).is_none();
        if last && !c.spec.verify_commands.is_empty() {
            // 收尾前的结果必须对应最终内容；检查棒没改动时沿用已有结果
            let hold = self.relay_hold(task_id).map_err(|e| e.to_string())?;
            let ran = self.relay_run_verify(task_id, false).await;
            drop(hold);
            if !ran.map_err(|e| format!("验证没能运行：{e}"))? {
                return Err("验证已停止".into());
            }
            let Some((c, _)) = load() else { return Ok(()) };
            if !c.auto {
                return Ok(());
            }
            if c.verify.as_ref().is_none_or(|v| v.results.iter().any(|r| !r.passed())) {
                return Err("验证命令没有通过".into());
            }
        }
        let v = self.relay_confirm(task_id, RelayDecision { ordinal, append, auto: true, ..Default::default() }).await.map_err(|e| e.to_string())?;
        if v.chain.status == "done" {
            let title = self.relay_db().get_task(task_id).map(|t| t.title).unwrap_or_default();
            self.emit_public(EngineEvent::notify(task_id, "接力已完成", title, "success"));
        }
        Ok(())
    }

    fn relay_hold_at(&self, task_id: &str, ordinal: i64, why: &str) {
        let mut s = self.relay_db();
        let Ok(Some(c)) = s.open_relay(task_id) else { return };
        let Some(mut l) = c.leg(ordinal).filter(|l| l.status == "awaiting").cloned() else { return };
        l.state.hold = Some(why.to_string());
        let _ = s.save_relay_leg(&c.id, &l);
        let title = s.get_task(task_id).map(|t| t.title).unwrap_or_default();
        drop(s);
        self.emit_public(EngineEvent::notify(task_id, format!("第 {}/{} 棒 · {}已停下 · {why}", ordinal, c.legs.len(), l.role.label()), title, "warn"));
    }

    /// 拍棒后快照并核对改动。快照失败时如实记录，确认时会要求用户明确放行。
    fn relay_inspect(&self, chain: &RelayChain, leg: &mut RelayLeg, items: &[TurnItem]) {
        let mut checks = LegChecks { between: leg.state.checks.take().map(|c| c.between).unwrap_or_default(), ..Default::default() };
        let res = (|| -> Result<()> {
            let cwd = self.relay_cwd(&chain.task_id)?;
            let before = leg.state.before.clone().ok_or_else(|| invalid("缺少棒前快照"))?;
            let after = snapshot::take(&cwd, &format!("{}/{}-{}-after", chain.id, leg.ordinal, leg.state.attempt))?;
            checks.changed = changed_between(&cwd, &before.commit, &after.commit)?;
            checks.violations = violations(leg.role, &chain.spec, &moved_away(&cwd, &before.tree, &after.tree)?);
            if before.branch != after.branch {
                let name = |b: &Option<String>| b.clone().unwrap_or_else(|| "游离 HEAD".into());
                checks.violations.push(Violation { path: String::new(), reason: format!("切换了分支：{} → {}", name(&before.branch), name(&after.branch)) });
            } else if before.head != after.head {
                let to = after.head.as_deref().unwrap_or_default().chars().take(8).collect::<String>();
                if leg.role.read_only() {
                    checks.violations.push(Violation { path: String::new(), reason: format!("移动了 HEAD（现为 {to}）") });
                }
                checks.head_moved = Some(to);
            }
            let start = chain.legs.first().and_then(|l| l.state.before.as_ref()).unwrap_or(&before);
            let touched = moved_away(&cwd, &start.tree, &after.tree)?;
            let driver = agents::resolve_config(&self.relay_db(), &leg.engine).map(|c| c.driver).unwrap_or_default();
            if let Some(p) = &leg.state.packet {
                let mut add = |source: &str, raw: &str| {
                    let (raw, _) = packet::split_line_suffix(raw);
                    // 证据可能是一句话而不是路径
                    let Some(rel) = packet::rel_path(&cwd, &raw).filter(|r| source != "evidence" || (!r.contains(' ') && r.contains(['.', '/']))) else { return };
                    if checks.refs.iter().any(|r| r.path == rel && r.source == source) {
                        return;
                    }
                    let changed = touched.contains(&rel);
                    // 删除掉的文件也可以是证据
                    let exists = packet::resolve_file(&cwd, &rel).is_some() || changed;
                    checks.refs.push(RefCheck { source: source.into(), exists, changed, read: read_record(items, driver, &rel).into(), path: rel });
                };
                p.must_read.iter().for_each(|f| add("must_read", &f.path));
                p.optional_read.iter().for_each(|f| add("optional_read", &f.path));
                p.inferences.iter().filter_map(|i| i.path.as_deref()).for_each(|f| add("inference", f));
                p.acceptance.iter().for_each(|a| add("evidence", &a.evidence));
                if leg.role != RelayRole::Plan {
                    let given = |id: &str| p.acceptance.iter().any(|a| a.id.trim().eq_ignore_ascii_case(id));
                    checks.missing_criteria = chain.spec.criteria.iter().filter(|c| !given(&c.id)).map(|c| c.id.clone()).collect();
                }
            }
            leg.state.after = Some(after);
            Ok(())
        })();
        if let Err(e) = res {
            checks.snapshot_error = Some(e.to_string());
        }
        leg.state.checks = Some(checks);
    }

    // -------------------------------------------------------- 查看

    pub async fn relay_view(self: &Arc<Self>, task_id: &str) -> Result<Option<RelayView>> {
        let (me, id) = (self.clone(), task_id.to_string());
        blocking(move || {
            let Some(mut chain) = me.relay_db().latest_relay(&id)? else { return Ok(None) };
            // 应用重启打断的棒还没有棒后快照，在这里补上
            if chain.is_open()
                && let Some(mut leg) = chain.current_leg().cloned()
                && leg.status == "interrupted"
                && leg.state.before.is_some()
                && leg.state.after.is_none()
                && leg.state.checks.as_ref().is_none_or(|c| c.snapshot_error.is_none())
            {
                let items: Vec<TurnItem> = me.relay_db().task_detail(&id)?.items.into_iter().filter(|i| Some(&i.turn_id) == leg.turn_id.as_ref()).collect();
                me.relay_inspect(&chain, &mut leg, &items);
                me.relay_db().save_relay_leg(&chain.id, &leg)?;
                chain = me.relay_db().get_relay(&chain.id)?;
            }
            let (busy, verifying) = lock(&me.relay_runs.busy).get(&id).map_or((false, false), |b| (true, b.verifying));
            let busy = busy || me.relay_moving(&id);
            let session = me.relay_db().current_session(&id)?;
            let mut view = RelayView { busy, verifying, verify_fresh: false, drifted: vec![], in_place: session.workspace_mode == WorkspaceMode::InPlace, chain };
            if view.chain.status != "running"
                && let Ok(cwd) = me.relay_cwd(&id)
                && let Ok(tree) = snapshot::worktree_tree(&cwd)
            {
                view.verify_fresh = view.chain.verify.as_ref().is_some_and(|v| v.tree == tree);
                if let Some(a) = view.chain.current_leg().and_then(|l| l.state.after.as_ref()).filter(|_| view.chain.is_open()) {
                    view.drifted = changed_between(&cwd, &a.tree, &tree).unwrap_or_default().into_iter().map(|f| f.path).collect();
                }
            }
            Ok(Some(view))
        })
        .await
    }

    async fn relay_view_now(self: &Arc<Self>, task_id: &str) -> Result<RelayView> {
        self.relay_view(task_id).await?.ok_or_else(|| invalid("这个任务没有接力"))
    }

    // -------------------------------------------------------- 确认卡上的操作

    /// 确认当前棒并交给下一棒；没有下一棒时结束接力。下一棒是检查棒时先由 Runner 跑验证命令。
    pub async fn relay_confirm(self: &Arc<Self>, task_id: &str, d: RelayDecision) -> Result<RelayView> {
        let hold = self.relay_hold(task_id)?;
        let mut c = self.relay_idle(task_id)?;
        let mut leg = c.current_leg().cloned().ok_or_else(|| invalid("接力棒次不存在"))?;
        if leg.ordinal != d.ordinal || leg.status != "awaiting" {
            return Err(invalid("接力状态已变化，请以卡片上的最新内容为准"));
        }
        let checks = leg.state.checks.clone().unwrap_or_default();
        if (!checks.violations.is_empty() || checks.snapshot_error.is_some()) && !d.accept_violations {
            return Err(invalid("本棒有越界改动或未能核对，请先还原，或勾选接受后再继续"));
        }
        // 没有任何产出就往下传，等于让下一棒从零猜
        let given = d.packet.as_ref().or(leg.state.packet.as_ref()).is_some_and(|p| !p.summary.trim().is_empty());
        if !given && leg.state.output.trim().is_empty() && d.note.trim().is_empty() {
            return Err(invalid("本棒没有任何产出。请重做、换 Agent，或写明补充说明后再继续"));
        }
        let mut append: Vec<NewRelayLeg> = d.append.iter().map(clean_leg).collect();
        for l in append.iter().chain(&d.next) {
            self.check_relay_agent(l.engine.trim())?;
        }
        if let Some(v) = &d.criteria {
            c.spec.criteria = criteria_of(v);
        }
        if let Some(v) = &d.allowed_paths {
            c.spec.allowed_paths = clean_list(v);
        }
        if let Some(v) = &d.forbidden_paths {
            c.spec.forbidden_paths = clean_list(v);
        }
        if let Some(v) = &d.verify_commands {
            c.spec.verify_commands = verify::clean_commands(v).map_err(invalid)?;
        }
        leg.status = "confirmed".into();
        (leg.state.auto_passed, leg.state.hold) = (d.auto, None);
        leg.state.note = d.note.trim().to_string();
        leg.state.accepted_violations = d.accept_violations && (!checks.violations.is_empty() || checks.snapshot_error.is_some());
        if let Some(p) = d.packet {
            leg.state.packet = Some(p);
        }
        let project = {
            let mut s = self.relay_db();
            if !append.is_empty() {
                s.insert_relay_legs(&c.id, leg.ordinal, &append)?;
                append.clear();
            }
            s.save_relay_leg(&c.id, &leg)?;
            s.get_task(task_id)?.project_id
        };
        self.remember_verify(project.as_deref(), &c.spec.verify_commands);

        let Some(mut next) = self.relay_db().get_relay(&c.id)?.leg(leg.ordinal + 1).cloned() else {
            c.status = "done".into();
            self.relay_db().save_relay(&c)?;
            self.relay_finish_task(task_id);
            self.emit_public(EngineEvent::RelayUpdated { task_id: task_id.to_string(), done: true });
            drop(hold);
            return self.relay_view_now(task_id).await;
        };
        if let Some(n) = d.next.as_ref().map(clean_leg) {
            (next.engine, next.model, next.effort) = (n.engine, n.model, n.effort);
            next.state.instruction = n.instruction;
        }
        c.current = next.ordinal;
        {
            let mut s = self.relay_db();
            s.save_relay_leg(&c.id, &next)?;
            s.save_relay(&c)?;
        }
        self.relay_advance(hold, task_id, next.ordinal, false);
        self.relay_view_now(task_id).await
    }

    fn relay_finish_task(&self, task_id: &str) {
        {
            let mut s = self.relay_db();
            if s.get_task(task_id).is_ok_and(|t| matches!(t.status, TaskStatus::Attention | TaskStatus::Active)) {
                let _ = s.set_task_status(task_id, TaskStatus::Done);
            }
        }
        self.emit_task(task_id);
    }

    /// 后台启动一棒；检查棒先补齐对应当前内容的验证结果。
    fn relay_advance(self: &Arc<Self>, hold: BusyGuard, task_id: &str, ordinal: i64, resuming: bool) {
        let (me, id) = (self.clone(), task_id.to_string());
        {
            // 跑验证、拍快照期间也算进行中
            let mut s = self.relay_db();
            if let Ok(Some(mut c)) = s.open_relay(task_id) {
                c.status = "running".into();
                let _ = s.save_relay(&c);
                let _ = s.set_task_status(task_id, TaskStatus::Active);
            }
        }
        self.emit_task(task_id);
        tokio::spawn(async move {
            let _hold = hold;
            let review = me.relay_db().open_relay(&id).ok().flatten().is_some_and(|c| c.leg(ordinal).is_some_and(|l| l.role == RelayRole::Review));
            if review && !me.relay_run_verify(&id, false).await.unwrap_or(true) {
                // 用户停止了验证：停在卡片上，由用户决定重跑还是直接开始
                let mut s = me.relay_db();
                if let Ok(Some(mut c)) = s.open_relay(&id) {
                    c.status = "awaiting".into();
                    let _ = s.save_relay(&c);
                }
                return;
            }
            let _ = me.relay_launch(&id, ordinal, resuming, None).await;
        });
    }

    /// 运行验证命令并记录结果。结果仍对应当前内容时跳过（除非 `force`）。返回是否可以继续。
    async fn relay_run_verify(self: &Arc<Self>, task_id: &str, force: bool) -> Result<bool> {
        let mut c = self.relay_db().open_relay(task_id)?.ok_or_else(|| invalid("这个任务没有进行中的接力"))?;
        if c.spec.verify_commands.is_empty() {
            return Ok(true);
        }
        let cwd = self.relay_cwd(task_id)?;
        if !force && let Some(v) = &c.verify {
            let (dir, want) = (cwd.clone(), v.tree.clone());
            if blocking(move || Ok(snapshot::worktree_tree(&dir)?)).await? == want {
                return Ok(true);
            }
        }
        let rx = {
            let mut busy = lock(&self.relay_runs.busy);
            let b = busy.get_mut(task_id).ok_or_else(|| invalid("接力操作已结束"))?;
            b.verifying = true;
            b.cancel.subscribe()
        };
        self.emit_relay(task_id);
        let run = {
            // 核验独占时先等它跑完，两边同时压测会互相拖垮
            let _turn = verify::GATE.read().await;
            verify::run(&cwd, &c.spec.verify_commands, rx.clone(), verify::TAIL_BYTES).await.map_err(invalid)
        };
        if let Some(b) = lock(&self.relay_runs.busy).get_mut(task_id) {
            b.verifying = false;
        }
        let run = run?;
        let stopped = *rx.borrow();
        c = self.relay_db().get_relay(&c.id)?;
        c.verify = Some(run);
        self.relay_db().save_relay(&c)?;
        self.emit_relay(task_id);
        Ok(!stopped)
    }

    /// 手动重跑验证；可同时更新命令。
    pub async fn relay_verify(self: &Arc<Self>, task_id: &str, commands: Option<Vec<String>>) -> Result<RelayView> {
        let hold = self.relay_hold(task_id)?;
        let mut c = self.relay_idle(task_id)?;
        if let Some(v) = commands {
            c.spec.verify_commands = verify::clean_commands(&v).map_err(invalid)?;
            self.relay_db().save_relay(&c)?;
            let project = self.relay_db().get_task(task_id)?.project_id;
            self.remember_verify(project.as_deref(), &c.spec.verify_commands);
        }
        if c.spec.verify_commands.is_empty() {
            return Err(invalid("还没有填写验证命令"));
        }
        self.relay_run_verify(task_id, true).await?;
        drop(hold);
        self.relay_view_now(task_id).await
    }

    /// 启动、续做或重做当前棒，可顺便换 Agent。
    pub async fn relay_run(self: &Arc<Self>, task_id: &str, mode: RelayRunMode, agent: Option<RelayAgent>) -> Result<RelayView> {
        let hold = self.relay_hold(task_id)?;
        let c = self.relay_idle(task_id)?;
        let mut leg = c.current_leg().cloned().ok_or_else(|| invalid("接力棒次不存在"))?;
        let fits = match mode {
            RelayRunMode::Start => leg.status == "pending" || leg.state.before.is_none(),
            RelayRunMode::Continue => matches!(leg.status.as_str(), "interrupted" | "awaiting") && leg.state.before.is_some(),
            RelayRunMode::Redo => leg.status != "pending" && leg.state.before.is_some(),
        };
        if !fits {
            return Err(invalid("接力状态已变化，请以卡片上的最新内容为准"));
        }
        let agent = match agent {
            Some(a) => {
                let l = clean_leg(&NewRelayLeg { role: leg.role, engine: a.engine, model: a.model, effort: a.effort, instruction: String::new() });
                self.check_relay_agent(&l.engine)?;
                Some(l)
            }
            None => None,
        };
        if mode == RelayRunMode::Redo {
            self.relay_restore_before(task_id, &c, leg.ordinal, false).await?;
            leg = self.relay_db().get_relay(&c.id)?.leg(leg.ordinal).cloned().ok_or_else(|| invalid("接力棒次不存在"))?;
        }
        if let Some(a) = agent {
            (leg.engine, leg.model, leg.effort) = (a.engine, a.model, a.effort);
            self.relay_db().save_relay_leg(&c.id, &leg)?;
        }
        self.relay_advance(hold, task_id, leg.ordinal, mode == RelayRunMode::Continue);
        self.relay_view_now(task_id).await
    }

    /// 回退到某一棒开始前（`only_violations` 时只还原当前棒越界的文件）。动手前先保存完整快照。
    pub async fn relay_rollback(self: &Arc<Self>, task_id: &str, ordinal: i64, only_violations: bool) -> Result<RelayView> {
        let hold = self.relay_hold(task_id)?;
        let c = self.relay_idle(task_id)?;
        self.relay_restore_before(task_id, &c, ordinal, only_violations).await?;
        drop(hold);
        self.relay_view_now(task_id).await
    }

    async fn relay_restore_before(self: &Arc<Self>, task_id: &str, c: &RelayChain, ordinal: i64, only_violations: bool) -> Result<()> {
        let leg = c.leg(ordinal).filter(|l| l.ordinal <= c.current).cloned().ok_or_else(|| invalid("接力棒次不存在"))?;
        let before = leg.state.before.clone().ok_or_else(|| invalid("这一棒还没有开始，没有可回退的快照"))?;
        let only: Option<Vec<String>> = only_violations.then(|| {
            let v = leg.state.checks.as_ref().map(|c| c.violations.as_slice()).unwrap_or_default();
            v.iter().filter(|v| !v.path.is_empty()).map(|v| v.path.clone()).collect()
        });
        if only.as_ref().is_some_and(|o| o.is_empty() || ordinal != c.current) {
            return Err(invalid("当前棒没有可单独还原的越界文件"));
        }
        let _gate = self.workspace_gate.read().await;
        let cwd = self.relay_cwd(task_id)?;
        let name = format!("{}/saved-{}", c.id, now_ms());
        let (saved, files) = blocking(move || {
            let prefix = snapshot::prefix(&cwd)?;
            // 快照里的路径相对仓库根，卡片上的相对工作目录
            let only: Option<Vec<String>> = only.map(|v| v.iter().map(|p| p.strip_prefix("../").map(str::to_string).unwrap_or_else(|| format!("{prefix}{p}"))).collect());
            let saved = snapshot::take(&cwd, &name)?;
            let files = snapshot::restore(&cwd, &before, only.as_deref())?;
            Ok((saved, files))
        })
        .await?;

        let mut c = c.clone();
        c.rollbacks.push(Rollback { ordinal, saved, files: files.clone(), at: now_ms(), undone: false, partial: only_violations, current: c.current, legs: if only_violations { vec![] } else { c.legs.clone() } });
        if only_violations {
            let mut l = leg;
            let items: Vec<TurnItem> = self.relay_db().task_detail(task_id)?.items.into_iter().filter(|i| Some(&i.turn_id) == l.turn_id.as_ref()).collect();
            let (me, chain) = (self.clone(), c.clone());
            let l = blocking(move || {
                me.relay_inspect(&chain, &mut l, &items);
                Ok(l)
            })
            .await?;
            let mut s = self.relay_db();
            s.save_relay_leg(&c.id, &l)?;
            s.save_relay(&c)?;
            return Ok(());
        }
        let mut s = self.relay_db();
        for l in c.legs.iter().filter(|l| l.ordinal >= ordinal && l.ordinal <= c.current) {
            let mut n = l.clone();
            n.status = "pending".into();
            n.turn_id = None;
            let mut past = l.state.past.clone();
            if l.ordinal == ordinal {
                past.push(attempt_note(l, &files));
            }
            n.state = LegState { instruction: l.state.instruction.clone(), attempt: l.state.attempt, past, ..Default::default() };
            s.save_relay_leg(&c.id, &n)?;
        }
        c.current = ordinal;
        c.status = "awaiting".into();
        s.save_relay(&c)?;
        // 停在卡片上等用户决定，任务不应显示为已完成
        let _ = s.set_task_status(task_id, TaskStatus::Attention);
        drop(s);
        self.emit_task(task_id);
        Ok(())
    }

    /// 撤销最近一次回退。回退后已重新运行过的不再自动恢复，避免覆盖新的改动。
    pub async fn relay_undo_rollback(self: &Arc<Self>, task_id: &str) -> Result<RelayView> {
        let hold = self.relay_hold(task_id)?;
        let mut c = self.relay_idle(task_id)?;
        let Some(at) = c.rollbacks.iter().rposition(|r| !r.undone) else { return Err(invalid("没有可撤销的回退")) };
        let r = c.rollbacks[at].clone();
        let moved_on = if r.partial { c.current != r.ordinal } else { c.current != r.ordinal || c.current_leg().is_some_and(|l| l.status != "pending") };
        if moved_on {
            return Err(invalid(format!("回退之后已继续运行，不再自动恢复；回退前的内容仍保存在 {}", r.saved.reference)));
        }
        let _gate = self.workspace_gate.read().await;
        let cwd = self.relay_cwd(task_id)?;
        let (name, target) = (format!("{}/saved-{}", c.id, now_ms()), r.saved.clone());
        blocking(move || {
            snapshot::take(&cwd, &name)?;
            snapshot::restore(&cwd, &target, None)?;
            Ok(())
        })
        .await?;
        c.rollbacks[at].undone = true;
        {
            let mut s = self.relay_db();
            for l in &r.legs {
                s.save_relay_leg(&c.id, l)?;
            }
            if r.current > 0 {
                c.current = r.current;
            }
            s.save_relay(&c)?;
        }
        if r.partial && let Some(mut l) = c.current_leg().cloned() {
            let items: Vec<TurnItem> = self.relay_db().task_detail(task_id)?.items.into_iter().filter(|i| Some(&i.turn_id) == l.turn_id.as_ref()).collect();
            let (me, chain) = (self.clone(), c.clone());
            let l = blocking(move || {
                me.relay_inspect(&chain, &mut l, &items);
                Ok(l)
            })
            .await?;
            self.relay_db().save_relay_leg(&c.id, &l)?;
        }
        drop(hold);
        self.relay_view_now(task_id).await
    }

    /// 结束接力：任务恢复为普通任务，工作区与快照都不动。
    pub async fn relay_end(self: &Arc<Self>, task_id: &str) -> Result<RelayView> {
        let hold = self.relay_hold(task_id)?;
        let mut c = self.relay_idle(task_id)?;
        c.status = "ended".into();
        self.relay_db().save_relay(&c)?;
        self.relay_finish_task(task_id);
        drop(hold);
        self.relay_view_now(task_id).await
    }

    /// 任务删除前调用：停掉验证，返回需要清理快照引用的仓库与接力。
    pub(crate) fn relay_task_removing(&self, task: &Task) -> Option<(PathBuf, Vec<String>)> {
        self.relay_stop_verify(&task.id);
        let s = self.relay_db();
        let ids = s.relay_ids_of_task(&task.id).ok().filter(|v| !v.is_empty())?;
        let repo = task.project_id.as_deref().and_then(|p| s.get_project(p).ok()?.local_path).map(PathBuf::from)?;
        Some((repo, ids))
    }
}

/// 作废的尝试留给下一次的说明。
fn attempt_note(l: &RelayLeg, files: &[String]) -> RuledOut {
    let mut what = format!("第 {} 次尝试（{}）", l.state.attempt, l.engine);
    if !files.is_empty() {
        let shown = files.iter().take(6).map(String::as_str).collect::<Vec<_>>().join("、");
        what.push_str(&format!("改了 {shown}{}", if files.len() > 6 { format!(" 等 {} 个文件", files.len()) } else { String::new() }));
    }
    let p = l.state.packet.as_ref();
    let why = p
        .and_then(|p| p.blocked.clone())
        .or_else(|| l.state.failure.clone())
        .or_else(|| p.map(|p| format!("用户回退重做；当时的结论：{}", p.summary)))
        .unwrap_or_else(|| "用户回退重做".into());
    RuledOut { what, why }
}

/// 任务此前的用户原话与最后一次答复。
fn background(d: &TaskDetail) -> Option<String> {
    let cut = |s: &str, n: usize| {
        let t: String = s.trim().chars().take(n).collect();
        if s.trim().chars().count() > n { format!("{t}…（已截断）") } else { t }
    };
    if d.turns.is_empty() {
        return None;
    }
    let skip = d.turns.len().saturating_sub(BACKGROUND_PROMPTS);
    let mut out = String::from("用户此前说过：\n");
    for t in d.turns.iter().skip(skip) {
        out.push_str(&format!("- {}\n", cut(&t.prompt, BACKGROUND_PROMPT_CHARS).replace('\n', "\n  ")));
    }
    let last = d.turns.iter().rev().find_map(|t| {
        let items: Vec<TurnItem> = d.items.iter().filter(|i| i.turn_id == t.id).cloned().collect();
        Some(packet::strip_block(&final_answer(&items))).filter(|s| !s.is_empty())
    });
    if let Some(a) = last {
        let a = devpulse_core::sanitize::scan_and_redact_text(&a).redacted;
        out.push_str(&format!("\n最近一次答复（Agent 的说法，未经核实）：\n\n{}\n", cut(&a, BACKGROUND_ANSWER_CHARS)));
    }
    Some(out)
}

#[cfg(test)]
mod tests;
