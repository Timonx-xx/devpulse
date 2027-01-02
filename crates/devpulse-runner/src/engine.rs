//! 派活引擎：把任务 / 会话 / 回合映射到本机 `codex app-server`。
//!
//! - 单个共享 app-server 进程承载所有会话线程，按 `threadId` 路由通知；进程退出后下次派活自动重启并
//!   `thread/resume` 续接。
//! - 派发意图：首轮 `turn/start`；运行中追加输入走 `turn/steer`（纠偏）；空闲时追加走新回合（追问）；
//!   `fresh_context` 保留工作区开新线程。
//! - 步骤流：`item/completed` 落库（只追加），delta / 进行中条目 / 计划 / 聚合 diff 只推实时事件。
//! - 审批：命令执行 / 文件修改审批请求落成 `approval_request` 条目并置任务“待处理”，用户决定后回包。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use devpulse_core::model::*;
use devpulse_core::store::jobs::{JobStatus, NewJob, TaskJob};
use devpulse_core::{Store, StoreError, ids};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::agents::{self, AgentConfig, DriverKind, acp, stream_cli};
use crate::appserver::{AppServer, Inbound, RpcError, SpawnOptions};
use crate::codex::{self, CodexBinary};
use crate::kb_qa::{KbQaEvent, QaEmit, QaUsage};
use crate::usage::Tokens;
use devpulse_core::store::usage::{AuxUsage, UsageEvidence};
use crate::{attach, catalog, coauthor, commit_flow, connectors, git, grafana, guardrail, history, jobs, kb_mcp, knowledge, pds, project, quota};

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Rpc(#[from] RpcError),
    #[error(transparent)]
    Git(#[from] git::GitError),
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, EngineError>;

/// 推给 UI 的实时事件。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineEvent {
    TaskUpdated { task: Task },
    TaskRemoved { task_id: String },
    SessionUpdated { task_id: String, session: Session },
    TurnUpdated { task_id: String, turn: Turn },
    UsageUpdated { task_id: String, usage: TurnUsage },
    /// 赛马进度或结果有变化；详情按需查询。
    RaceUpdated { race_id: String, status: String },
    /// 接力状态有变化；详情按需查询。
    /// `done` 表示整条接力刚刚完成，界面据此回写关联胶囊。
    RelayUpdated { task_id: String, done: bool },
    /// 核验状态或清单有变化；详情按需查询。
    AcceptanceUpdated { task_id: String },
    /// 额度有变化；不带内容，界面需要时再查询。
    QuotaChanged,
    ItemAppended { task_id: String, item: TurnItem },
    /// 作业登记、转入后台或结束；输出按需查询。
    JobUpdated { task_id: String, job: TaskJob },
    /// 任务准备与执行实时分步进度（工作区/启动Agent/上下文/回合启动/流式输出/终止中），并上报实际生效模型与推理强度。
    TaskProgress {
        task_id: String,
        stage: String,
        label: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        started_at: i64,
        /// 进入终止中态时冻结计时的时间戳（毫秒），前端与各状态视图据此同源冻结计时。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frozen_at: Option<i64>,
    },
    /// 进行中条目（如正在执行的命令），完成后由 `ItemAppended` 取代。
    ItemLive { task_id: String, turn_id: String, item: Value },
    Delta { task_id: String, turn_id: String, item_id: String, kind: String, delta: String },
    PlanUpdated { task_id: String, turn_id: String, plan: Value },
    DiffUpdated { task_id: String, turn_id: String },
    Notify {
        task_id: String,
        title: String,
        body: String,
        level: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        engine: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        additions: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deletions: Option<i64>,
    },
    /// 派活/飞书触发但本机暂无已就绪 Agent，通知桌面端弹出绑定入口。
    AgentSetupRequired {
        source: String,
        title: String,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capsule_no: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dispatch_id: Option<String>,
        #[serde(default)]
        installed_unready: Vec<String>,
    },
    EngineStatus { running: bool, message: Option<String> },
}

impl EngineEvent {
    pub fn notify(
        task_id: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
        level: impl Into<String>,
    ) -> Self {
        Self::Notify {
            task_id: task_id.into(),
            title: title.into(),
            body: body.into(),
            level: level.into(),
            engine: None,
            additions: None,
            deletions: None,
        }
    }
}

pub trait EventSink: Send + Sync + 'static {
    fn emit(&self, event: EngineEvent);
}

impl<F: Fn(EngineEvent) + Send + Sync + 'static> EventSink for F {
    fn emit(&self, event: EngineEvent) {
        self(event)
    }
}

/// 权限档位（由窄到宽）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeMode {
    /// 命令与改动都需审批
    Supervised,
    /// 工作区内自动，越界时审批（默认）
    #[default]
    Auto,
    /// 完全放开（不审批、无沙箱）
    FullAccess,
}

impl RuntimeMode {
    fn approval(&self) -> &'static str {
        match self {
            Self::Supervised => "untrusted",
            Self::Auto => "on-request",
            Self::FullAccess => "never",
        }
    }
    fn sandbox(&self) -> &'static str {
        match self {
            Self::FullAccess => "danger-full-access",
            _ => "workspace-write",
        }
    }
    fn sandbox_policy(&self) -> Value {
        match self {
            Self::FullAccess => json!({"type": "dangerFullAccess"}),
            _ => json!({"type": "workspaceWrite"}),
        }
    }
}

fn default_auto_archive_enabled() -> bool {
    true
}

fn default_auto_archive_days() -> u32 {
    crate::auto_archive::DEFAULT_AUTO_ARCHIVE_DAYS
}

fn default_worktree_quota_mb() -> u64 {
    crate::auto_archive::DEFAULT_WORKTREE_QUOTA_MB
}

fn default_worktree_max_count() -> u32 {
    crate::auto_archive::DEFAULT_WORKTREE_MAX_COUNT
}

fn default_worktree_auto_clean_enabled() -> bool {
    true
}

fn default_worktree_auto_clean_limit() -> u32 {
    crate::auto_archive::DEFAULT_WORKTREE_AUTO_CLEAN_LIMIT
}

fn default_kb_l0_max_tokens() -> usize {
    knowledge::DEFAULT_L0_TARGET_TOKENS
}

pub const KB_BUDGET_VERSION: u32 = 3;

fn default_kb_budget_version() -> u32 {
    0
}

fn default_kb_l1_max_tokens() -> usize {
    knowledge::DEFAULT_L1_TARGET_TOKENS
}

fn default_drift_enforcement() -> String {
    devpulse_core::drift::DriftEnforcement::WarnConfirm.as_str().to_string()
}

fn default_stall_detection_enabled() -> bool {
    true
}

fn default_readonly_wrap_up_calls() -> u32 {
    guardrail::DEFAULT_READONLY_WRAP_UP_CALLS
}

fn default_readonly_stop_calls() -> u32 {
    guardrail::DEFAULT_READONLY_STOP_CALLS
}

fn default_tool_timeout_mins() -> u32 {
    guardrail::DEFAULT_TOOL_TIMEOUT_MINS
}

fn default_task_timeout_mins() -> u32 {
    guardrail::DEFAULT_TASK_TIMEOUT_MINS
}

fn default_acp_init_timeout_secs() -> u32 {
    agents::acp::DEFAULT_ACP_INIT_TIMEOUT_SECS
}

fn default_acp_session_new_timeout_secs() -> u32 {
    agents::acp::DEFAULT_ACP_SESSION_NEW_TIMEOUT_SECS
}

fn default_acp_cold_start_relax() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineSettings {
    #[serde(default)]
    pub mode: RuntimeMode,
    /// 默认执行的 Agent ID（如 `codex`、`claude`、`antigravity`、`grok`、`opencode` 等）；为空时取首个已启用 Agent。
    #[serde(default)]
    pub default_agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    /// 推理强度；与 `model` 一起选定，都为空时跟随 Agent 默认。
    #[serde(default)]
    pub effort: Option<String>,
    /// 追加到内置提示词后的个人/团队规范。
    #[serde(default)]
    pub extra_instructions: Option<String>,
    /// 关闭“派活时附带相关知识库条目”（默认开启）。
    #[serde(default)]
    pub knowledge_off: bool,
    /// L0 必读核心规范 Token 预算上限（默认 800，硬顶 1800；老配置若手动改过则保留自定义上限）。
    #[serde(default = "default_kb_l0_max_tokens")]
    pub kb_l0_max_tokens: usize,
    /// L1 索引目录 Token 预算上限（默认 400，硬顶 1000；红黑榜纳入预算上限）。
    #[serde(default = "default_kb_l1_max_tokens")]
    pub kb_l1_max_tokens: usize,
    /// 用户是否显式自定义过知识库 L0/L1 预算（false 时严格按 AgentTier × TaskProfile 分级预算表执行）。
    #[serde(default)]
    pub kb_budget_customized: bool,
    /// 知识库预算配置版本（用于区分旧版 2500/1500 默认与新版 800/400 分级默认）。
    #[serde(default = "default_kb_budget_version")]
    pub kb_budget_version: u32,
    /// 添加新项目或打开缺少 `.ai` / `docs` 目录的项目时，自动创建 `.ai`（规则入口+SOP 模板）与 `docs` 骨架（默认关闭，需用户开启）。
    #[serde(default)]
    pub auto_scaffold_kb: bool,
    /// 是否开启会话自动归档（默认开启）：完成/闲置满设定天数且工作区干净的会话自动归档并释放 worktree。
    #[serde(default = "default_auto_archive_enabled")]
    pub auto_archive_enabled: bool,
    /// 会话自动归档闲置天数（默认 7 天，范围 1..=365）。
    #[serde(default = "default_auto_archive_days")]
    pub auto_archive_days: u32,
    /// 隔离 worktree 总磁盘配额上限（MB，默认 10240 即 10 GB；0 表示不限制）。
    #[serde(default = "default_worktree_quota_mb")]
    pub worktree_quota_mb: u64,
    /// 隔离 worktree 保留数量上限（默认 20 个；0 表示不限制）。
    #[serde(default = "default_worktree_max_count")]
    pub worktree_max_count: u32,
    /// 超出 worktree 磁盘配额或数量上限时自动清理最久未活跃的干净工作区（默认开启，分支保留）。
    #[serde(default = "default_worktree_auto_clean_enabled")]
    pub worktree_auto_clean_enabled: bool,
    /// 单次自动清理 worktree 上限（默认 10 个，范围 1..=100）。
    #[serde(default = "default_worktree_auto_clean_limit")]
    pub worktree_auto_clean_limit: u32,
    /// 本机偏离检测默认策略：`warn_confirm`（默认，提示确认不静默放行也不硬阻断）/ `block`（强制阻断）。
    /// 团队项目若管理员在 Hub 设为 `block`，以管理员强制策略优先。
    #[serde(default = "default_drift_enforcement")]
    pub drift_enforcement: String,
    /// 行为熔断：无进展检测（连续同文件改后报错 / 同报错 / 工具打转）命中时暂停并询问用户（默认开启）。
    #[serde(default = "default_stall_detection_enabled")]
    pub stall_detection_enabled: bool,
    /// 行为熔断：只读分析工具调用软上限（达到后要求收尾；默认 25，0 表示关闭）。
    #[serde(default = "default_readonly_wrap_up_calls")]
    pub readonly_wrap_up_calls: u32,
    /// 行为熔断：只读分析工具调用硬上限（达到后停止并保留已有结论；默认 40，0 表示关闭）。
    #[serde(default = "default_readonly_stop_calls")]
    pub readonly_stop_calls: u32,
    /// 行为熔断：单任务累计运行时长上限（分钟；超时仅提醒不强杀；默认 20，0 表示关闭）。
    #[serde(default = "default_task_timeout_mins")]
    pub task_timeout_mins: u32,
    /// 命令或工具执行中持续无输出的最长等待（分钟；超过后中止；默认 60，0 表示不限）。
    #[serde(default = "default_tool_timeout_mins")]
    pub tool_timeout_mins: u32,
    /// 规则冲突裁决默认档位：`trust_native`（默认信任本机）/ `devpulse_first` / `granular`。
    #[serde(default)]
    pub rule_arbitration_mode: agents::dedup::RuleArbitrationMode,
    /// ACP 握手（`initialize`）超时秒数（遗留兼容字段；运行时已全面改为按历史启动耗时与冷启动自适应）。
    #[serde(default = "default_acp_init_timeout_secs")]
    pub acp_init_timeout_secs: u32,
    /// ACP 会话初始化（`session/new` / `session/load`）超时秒数（遗留兼容字段；运行时已全面改为自适应）。
    #[serde(default = "default_acp_session_new_timeout_secs")]
    pub acp_session_new_timeout_secs: u32,
    /// ACP 冷启动自动放宽（遗留兼容字段；运行时始终自动识别冷启动并放宽）。
    #[serde(default = "default_acp_cold_start_relax")]
    pub acp_cold_start_relax: bool,
    /// 专家模式：默认关闭；开启后在设置页展开 ACP 启动档案、探活日志等专业排查项。
    #[serde(default)]
    pub expert_mode: bool,
}

impl EngineSettings {
    pub fn acp_timeouts(&self) -> agents::acp::AcpTimeoutConfig {
        agents::acp::AcpTimeoutConfig {
            init_timeout_secs: self.acp_init_timeout_secs,
            session_new_timeout_secs: self.acp_session_new_timeout_secs,
            cold_start_relax: self.acp_cold_start_relax,
        }
        .clamped()
    }
}

impl Default for EngineSettings {
    fn default() -> Self {
        Self {
            mode: RuntimeMode::default(),
            default_agent: None,
            model: None,
            effort: None,
            extra_instructions: None,
            knowledge_off: false,
            kb_l0_max_tokens: default_kb_l0_max_tokens(),
            kb_l1_max_tokens: default_kb_l1_max_tokens(),
            kb_budget_customized: false,
            kb_budget_version: KB_BUDGET_VERSION,
            auto_scaffold_kb: false,
            auto_archive_enabled: true,
            auto_archive_days: crate::auto_archive::DEFAULT_AUTO_ARCHIVE_DAYS,
            worktree_quota_mb: crate::auto_archive::DEFAULT_WORKTREE_QUOTA_MB,
            worktree_max_count: crate::auto_archive::DEFAULT_WORKTREE_MAX_COUNT,
            worktree_auto_clean_enabled: true,
            worktree_auto_clean_limit: crate::auto_archive::DEFAULT_WORKTREE_AUTO_CLEAN_LIMIT,
            drift_enforcement: default_drift_enforcement(),
            stall_detection_enabled: true,
            readonly_wrap_up_calls: default_readonly_wrap_up_calls(),
            readonly_stop_calls: default_readonly_stop_calls(),
            task_timeout_mins: default_task_timeout_mins(),
            tool_timeout_mins: default_tool_timeout_mins(),
            rule_arbitration_mode: agents::dedup::RuleArbitrationMode::default(),
            acp_init_timeout_secs: default_acp_init_timeout_secs(),
            acp_session_new_timeout_secs: default_acp_session_new_timeout_secs(),
            acp_cold_start_relax: default_acp_cold_start_relax(),
            expert_mode: false,
        }
    }
}

/// 每任务的手动知识库增删与档位覆盖偏好（持久化于本机 meta）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaskKbPrefs {
    #[serde(default)]
    pub pinned: Vec<String>,
    #[serde(default)]
    pub excluded: Vec<String>,
    #[serde(default)]
    pub task_profile: Option<knowledge::TaskProfile>,
    /// 本任务通过账单「本次改用此项」显式翻转的规则槽位（`slot -> "native" | "devpulse"`）。
    #[serde(default)]
    pub slot_overrides: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DispatchInput {
    pub text: String,
    /// `auto`（默认：运行中纠偏、空闲追问）/ `follow_up` / `steer` / `fresh_context`
    #[serde(default)]
    pub intent: Option<String>,
    /// 附件的本机路径
    #[serde(default)]
    pub attachments: Vec<String>,
    /// 可选：指定本轮派活使用的 Agent ID（若与当前会话不同，将在同一工作区切换至该 Agent 的新会话）。
    #[serde(default)]
    pub agent: Option<String>,
    /// 可选：指定本轮模型（留空时沿用 Agent 默认配置或全局设置）。
    #[serde(default)]
    pub model: Option<String>,
    /// 可选：指定本轮推理强度。
    #[serde(default)]
    pub effort: Option<String>,
    /// 只读分析阶段：禁止改文件，信息不足时追问补充，确认后再执行代码修改。
    #[serde(default)]
    pub read_only: bool,
    /// 本轮手动强制注入（L0）的知识库路径。
    #[serde(default)]
    pub pinned_kb: Option<Vec<String>>,
    /// 本轮手动排除的知识库路径。
    #[serde(default)]
    pub excluded_kb: Option<Vec<String>>,
    /// 可选：用户通过账单栏改档胶囊手动覆盖的任务档位（为空时走零 Token 自动识别）。
    #[serde(default)]
    pub task_profile: Option<knowledge::TaskProfile>,
    /// 可选：用户通过账单栏「本次改用此项」显式翻转的规则槽位覆盖。
    #[serde(default)]
    pub slot_overrides: Option<BTreeMap<String, String>>,
    /// 可选：对话下方显式选择的安全策略（`read_only` / `supervised` / `auto` / `full_access`）。
    #[serde(default)]
    pub security_policy: Option<String>,
    /// 新任务开启核验；只在创建任务时生效。
    #[serde(default)]
    pub acceptance: Option<crate::acceptance::AcceptanceOptions>,
    /// 这条消息不含新要求（退回修改、确认执行），不追加核验条目。
    #[serde(default)]
    pub no_new_items: bool,
}

impl From<String> for DispatchInput {
    fn from(text: String) -> Self {
        Self { text, ..Default::default() }
    }
}

struct TurnUsageTrack {
    base: [i64; 5],
    last_total: [i64; 5],
    calls: i64,
    last_context: i64,
    peak_context: i64,
    context_window: Option<i64>,
}

struct ThreadCtx {
    session_id: String,
    task_id: String,
    /// 已创建、等待引擎 turn id 绑定的本地回合。
    pending_turn: Option<String>,
    /// (引擎 turn id, 本地 turn id)
    active: Option<(String, String)>,
    plan: Option<Value>,
    /// 本线程已附带过的知识库条目，追问时不重复。
    knowledge: HashSet<String>,
    /// 当前生效的模型与推理强度（线程启动返回或随回合指定）。
    model: Option<String>,
    effort: Option<String>,
    /// 曾随回合指定过模型：改回“默认”时需显式还原。
    overridden: bool,
    /// 本地回合 id → 该回合的用量跟踪（累计基线、调用次数、单次上下文与峰值）。
    usage_track: HashMap<String, TurnUsageTrack>,
    /// 本线程当前生效的 PDS MCP 指纹（未启用项目为 `None`）。
    pds_fp: Option<String>,
    /// 本线程当前生效的 Grafana/Loki L2 MCP 指纹（未启用为 `None`）。
    grafana_fp: Option<String>,
    /// 本线程当前生效的自定义连接器组合指纹。
    connectors_fp: Option<String>,
    /// 本线程当前挂载的自定义连接器服务名清单（用于上下文账单）。
    connectors_mounted: Vec<String>,
    /// 本线程当前生效的只读分析沙箱标记（仅控制按回合切换 `sandboxPolicy`，不改动系统提示词）。
    read_only: bool,
    /// 本线程最近一次应用给 Codex 的非只读权限档位（切换对话安全策略时用于按回合下发新 `approvalPolicy`/`sandboxPolicy`）。
    runtime_mode: RuntimeMode,
    /// 本线程是否已挂载 L2 知识库只读 MCP 端点。
    kb_mcp_url: Option<String>,
    /// 本线程的 Agent 环境指纹（涵盖 MCP 别名、停用列表、扩展覆盖等，用于线程复用判定）。
    agent_env_fp: String,
    /// Codex `thread/start` 返回的原生 `instructionSources`（供精确规则去重）。
    instruction_sources: Vec<String>,
}

enum ApprovalBackend {
    Codex,
    Acp(Arc<acp::AcpClient>),
    Claude(stream_cli::ClaudeApprovalResponder),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionAllowScope {
    /// Bot 通过 `acceptForSession` 授予的本会话自动放行（仅放行 `!desktop_only` 的常规操作）
    BotSafe,
    /// 桌面端用户通过「本会话允许」授予的本会话自动放行（放行非危险且未被插件强拦的操作，危险操作仍拦截）
    HumanSafe,
}

impl SessionAllowScope {
    fn as_str(self) -> &'static str {
        match self {
            Self::BotSafe => "bot",
            Self::HumanSafe => "human",
        }
    }

    fn from_str(raw: &str) -> Option<Self> {
        match raw.trim() {
            "bot" => Some(Self::BotSafe),
            "human" => Some(Self::HumanSafe),
            _ => None,
        }
    }
}

struct PendingApproval {
    rpc_id: Value,
    method: String,
    /// 原始请求参数（权限审批需回传所请求的权限档）。
    params: Value,
    task_id: String,
    session_id: String,
    turn_id: String,
    backend: ApprovalBackend,
    /// 是否属于危险操作
    dangerous: bool,
    /// 危险操作或强制桌面确认的可读中文原因
    danger_reason: Option<String>,
    /// 是否仅限桌面端（或手机签批）确认，禁止 Bot 代批准
    desktop_only: bool,
    /// 是否由插件 `on_approval_request` 钩子强制要求人工确认
    force_human_by_plugin: bool,
    /// 是否由私人 Bot 托管该任务
    bot_managed: bool,
}

struct AcpActiveTurn {
    turn_id: String,
    agent_text: String,
    reasoning_text: String,
    agent_delta_id: String,
    think_delta_id: String,
    model: Option<String>,
    /// 服务端确认的思考强度；不支持或未上报时为空，不用界面所选值代替。
    effort: Option<String>,
    tool_titles: HashMap<String, String>,
    /// 已识别为进度清单工具的 ACP `toolCallId -> 规范工具名`（供 `tool_call_update` 省略标题或元数据时延续识别）。
    plan_tool_calls: HashMap<String, &'static str>,
    /// 已应用过的增量型进度工具调用 ID（如 `TaskCreate` / `TaskUpdate`），防止 `tool_call` 与 `tool_call_update` 重复追加。
    applied_plan_calls: HashSet<String>,
    observed_tool_calls: HashSet<String>,
    tool_call_count: u32,
    read_only: bool,
    cancel_requested: bool,
    plan_tracker: StreamPlanTracker,
    plan: Option<Value>,
}

/// 识别各 Agent（ACP / Stream CLI）上报的进度清单类工具名并归一化为规范标识。
///
/// 兼容 ACP 常见展示前缀（如 Antigravity CLI 的 `Run update_steps`）以及命名空间前缀
/// （如 `default_api:update_steps`、`mcp__builtin__update_plan`），同时避免误伤含路径或命令行参数的标题。
pub(crate) fn canonical_plan_tool_name(raw: &str) -> Option<&'static str> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    for prefix in ["run ", "call ", "invoke ", "tool "] {
        if lower.starts_with(prefix) {
            s = s[prefix.len()..].trim();
            break;
        }
    }
    // 仅在无空白时剥离命名空间前缀，避免把命令行参数（如 `Run cat /tmp/update_steps`）尾部误识别为工具名
    if !s.chars().any(char::is_whitespace) {
        if let Some(tail) = s.rsplit("__").next() {
            s = tail;
        }
        if let Some(tail) = s.rsplit([':', '/', '.']).next() {
            s = tail;
        }
    }
    let norm: String = s
        .trim()
        .chars()
        .map(|c| match c {
            '-' | ' ' => '_',
            _ => c.to_ascii_lowercase(),
        })
        .collect();
    match norm.as_str() {
        "update_steps" | "updatesteps" => Some("update_steps"),
        "update_plan" | "updateplan" => Some("update_plan"),
        "todowrite" | "todo_write" => Some("TodoWrite"),
        "taskcreate" | "task_create" => Some("TaskCreate"),
        "taskupdate" | "task_update" => Some("TaskUpdate"),
        _ => None,
    }
}

/// 从 ACP `tool_call` / `tool_call_update` 载荷提取规范进度清单工具名。
fn extract_acp_plan_tool_name(upd: &Value, resolved_title: &str) -> Option<&'static str> {
    let kind_low = upd
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if matches!(
        kind_low.as_str(),
        "execute" | "read" | "edit" | "delete" | "search" | "fetch" | "move" | "write" | "shell" | "command" | "bash"
    ) {
        return None;
    }
    for candidate in [
        upd.get("name").and_then(Value::as_str),
        upd.get("toolName").and_then(Value::as_str),
        upd.pointer("/_meta/toolName").and_then(Value::as_str),
        upd.pointer("/_meta/claudeCode/toolName").and_then(Value::as_str),
        upd.get("title").and_then(Value::as_str),
        Some(resolved_title),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(canonical) = canonical_plan_tool_name(candidate) {
            return Some(canonical);
        }
    }
    None
}

/// 提取 ACP 工具调用入参（支持 `rawInput` / `input` / `arguments` 为 JSON 对象或 JSON 字符串）。
fn extract_acp_tool_input(upd: &Value) -> Option<Value> {
    for raw in [upd.get("rawInput"), upd.get("input"), upd.get("arguments")]
        .into_iter()
        .flatten()
    {
        if raw.is_object() {
            return Some(raw.clone());
        }
        if let Some(s) = raw.as_str() {
            let trimmed = s.trim();
            if trimmed.starts_with('{')
                && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
                && parsed.is_object()
            {
                return Some(parsed);
            }
        }
    }
    None
}

/// 统一规范化各 Agent（Codex / ACP / Claude Code）上报的计划步骤状态。
fn normalize_plan_status(raw: &str) -> &'static str {
    match raw.trim() {
        "in_progress" | "inProgress" | "running" | "active" => "inProgress",
        "completed" | "done" => "completed",
        "skipped" | "cancelled" | "canceled" => "skipped",
        "failed" | "error" => "failed",
        _ => "pending",
    }
}

#[derive(Debug, Clone, Default)]
struct StreamPlanStep {
    id: String,
    step: String,
    active_form: Option<String>,
    status: &'static str,
}

/// 跟踪 Stream CLI（如 Claude Code）与 ACP 会话回合中的 `TodoWrite` / `TaskCreate` / `TaskUpdate` / `update_steps` / `update_plan` 任务清单，
/// 统一产出与 Codex / ACP 对齐的 `PlanUpdated` 与 `planSnapshot` 载荷。
#[derive(Debug, Default)]
struct StreamPlanTracker {
    steps: Vec<StreamPlanStep>,
    explanation: Option<String>,
    next_id: usize,
}

impl StreamPlanTracker {
    fn sync_from_plan(&mut self, payload: &Value) {
        let Some(arr) = payload.get("plan").and_then(Value::as_array) else {
            return;
        };
        let mut next = Vec::with_capacity(arr.len());
        for (idx, item) in arr.iter().enumerate() {
            let text = item
                .get("step")
                .or_else(|| item.get("title"))
                .or_else(|| item.get("content"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if text.is_empty() {
                continue;
            }
            let id = item
                .get("id")
                .and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_i64().map(|n| n.to_string())))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| (idx + 1).to_string());
            let active_form = item
                .get("activeForm")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let status = normalize_plan_status(
                item.get("status").and_then(Value::as_str).unwrap_or("pending"),
            );
            next.push(StreamPlanStep { id, step: text.to_string(), active_form, status });
        }
        self.steps = next;
        self.next_id = self.steps.len();
        self.explanation = payload
            .get("explanation")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }

    fn apply_tool(&mut self, name: &str, input: &Value) -> Option<Value> {
        let canonical = canonical_plan_tool_name(name)?;
        match canonical {
            "TodoWrite" => {
                let arr = input.get("todos").and_then(Value::as_array)?;
                let mut next = Vec::with_capacity(arr.len());
                for (idx, item) in arr.iter().enumerate() {
                    let text = item
                        .get("content")
                        .or_else(|| item.get("step"))
                        .or_else(|| item.get("title"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    if text.is_empty() {
                        continue;
                    }
                    let id = item
                        .get("id")
                        .and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_i64().map(|n| n.to_string())))
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| (idx + 1).to_string());
                    let active_form = item
                        .get("activeForm")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let status = normalize_plan_status(
                        item.get("status").and_then(Value::as_str).unwrap_or("pending"),
                    );
                    next.push(StreamPlanStep { id, step: text.to_string(), active_form, status });
                }
                if next.is_empty() {
                    return None;
                }
                self.steps = next;
                self.next_id = self.steps.len();
                self.explanation = input
                    .get("explanation")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                self.snapshot()
            }
            "update_steps" | "update_plan" => {
                let arr = input
                    .get("steps")
                    .or_else(|| input.get("plan"))
                    .and_then(Value::as_array)?;
                let mut next = Vec::with_capacity(arr.len());
                for (idx, item) in arr.iter().enumerate() {
                    let text = item
                        .get("title")
                        .or_else(|| item.get("step"))
                        .or_else(|| item.get("content"))
                        .or_else(|| item.get("subject"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim();
                    if text.is_empty() {
                        continue;
                    }
                    let id = item
                        .get("id")
                        .and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_i64().map(|n| n.to_string())))
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| (idx + 1).to_string());
                    let active_form = item
                        .get("activeForm")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let status = normalize_plan_status(
                        item.get("status").and_then(Value::as_str).unwrap_or("pending"),
                    );
                    next.push(StreamPlanStep {
                        id,
                        step: text.to_string(),
                        active_form,
                        status,
                    });
                }
                if next.is_empty() {
                    return None;
                }
                self.steps = next;
                self.next_id = self.steps.len();
                self.explanation = input
                    .get("explanation")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                self.snapshot()
            }
            "TaskCreate" => {
                let text = input
                    .get("subject")
                    .or_else(|| input.get("title"))
                    .or_else(|| input.get("description"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if text.is_empty() {
                    return None;
                }
                self.next_id += 1;
                let id = input
                    .get("taskId")
                    .or_else(|| input.get("id"))
                    .and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_i64().map(|n| n.to_string())))
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| self.next_id.to_string());
                let active_form = input
                    .get("activeForm")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let status = normalize_plan_status(
                    input.get("status").and_then(Value::as_str).unwrap_or("pending"),
                );
                self.steps.push(StreamPlanStep { id, step: text.to_string(), active_form, status });
                self.snapshot()
            }
            "TaskUpdate" => {
                let task_id = input
                    .get("taskId")
                    .or_else(|| input.get("id"))
                    .and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_i64().map(|n| n.to_string())))?;
                let pos = self.steps.iter().position(|s| s.id == task_id).or_else(|| {
                    task_id
                        .parse::<usize>()
                        .ok()
                        .and_then(|n| n.checked_sub(1))
                        .filter(|&i| i < self.steps.len())
                })?;
                if input
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.eq_ignore_ascii_case("deleted"))
                {
                    self.steps.remove(pos);
                    return Some(self.to_value());
                }
                let entry = &mut self.steps[pos];
                if let Some(st) = input.get("status").and_then(Value::as_str) {
                    entry.status = normalize_plan_status(st);
                }
                if let Some(subj) = input.get("subject").or_else(|| input.get("title")).and_then(Value::as_str)
                    && !subj.trim().is_empty()
                {
                    entry.step = subj.trim().to_string();
                }
                if let Some(af) = input.get("activeForm").and_then(Value::as_str) {
                    let trimmed = af.trim();
                    entry.active_form = (!trimmed.is_empty()).then(|| trimmed.to_string());
                }
                self.snapshot()
            }
            _ => None,
        }
    }

    fn snapshot(&self) -> Option<Value> {
        (!self.steps.is_empty()).then(|| self.to_value())
    }

    fn to_value(&self) -> Value {
        let plan: Vec<Value> = self
            .steps
            .iter()
            .map(|s| {
                let mut obj = json!({"id": s.id, "step": s.step, "status": s.status});
                if let Some(ref af) = s.active_form {
                    obj["activeForm"] = json!(af);
                }
                obj
            })
            .collect();
        let mut out = json!({"plan": plan});
        if let Some(ref exp) = self.explanation {
            out["explanation"] = json!(exp);
        }
        out
    }
}

struct AcpSessionHandle {
    agent_id: String,
    task_id: String,
    session_id: String,
    acp_session_id: String,
    client: Arc<acp::AcpClient>,
    model_switch: acp::AcpModelSwitchMethod,
    mode_config_id: Option<String>,
    available_modes: Vec<String>,
    current_mode: Mutex<Option<String>>,
    thought: Mutex<AcpThought>,
    instructions_sent: AtomicBool,
    kb_mcp_url: Option<String>,
    grafana_fp: Option<String>,
    connectors_fp: Option<String>,
    agent_env_fp: String,
    connectors_mounted: Vec<String>,
    /// 本机未确认只读的原生 MCP 列表（只读阶段严格拦阻，含 FullAccess 模式）。
    readonly_blocked_mcps: Vec<String>,
    /// 会话显式禁用的原生 MCP 列表（跨阶段硬拒）。
    disabled_native_mcps: Vec<String>,
    model: Mutex<Option<String>>,
    active_turn: Mutex<Option<AcpActiveTurn>>,
}

/// ACP 会话的思考强度配置项。
#[derive(Debug, Clone, Default, PartialEq)]
struct AcpThought {
    config_id: Option<String>,
    available: Vec<String>,
    current: Option<String>,
}

impl AcpThought {
    /// 从 `session/new`、`session/set_config_option` 响应或 `config_option_update` 通知读取；没有配置项列表时返回空。
    fn read(v: &Value) -> Option<Self> {
        v.get("configOptions").filter(|x| x.is_array())?;
        let c = acp::parse_session_capabilities(v, false);
        Some(Self { config_id: c.thought_config_id, available: c.available_thoughts, current: c.current_thought })
    }

    /// 需要下发的 `(配置项, 取值)`；服务端不支持该档位或已经是该档位时为空。
    fn change_to(&self, desired: &str) -> Option<(String, String)> {
        let id = self.config_id.clone()?;
        let value = self.available.iter().find(|x| x.eq_ignore_ascii_case(desired.trim()))?;
        (self.current.as_ref() != Some(value)).then(|| (id, value.clone()))
    }
}

/// 当模型 ID 或名称自带明确推理强度后缀（如 `gemini-4-neon-high`、`Gemini Neon (XHigh)`）且驱动未单独上报强度时，提取规范强度值。
/// 刻意不匹配 `max`/`ultra`/`mini` 等常见模型型号后缀，避免误判（如 `qwen-max`、`o3-mini`）。
pub(crate) fn infer_effort_from_model(model: &str) -> Option<String> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let canonical = |token: &str| -> Option<&'static str> {
        match token.trim() {
            "minimal" => Some("minimal"),
            "low" => Some("low"),
            "medium" => Some("medium"),
            "high" => Some("high"),
            "xhigh" | "x-high" | "extra_high" | "extra-high" => Some("xhigh"),
            _ => None,
        }
    };
    if let Some(open) = lower.rfind('(')
        && lower.ends_with(')')
        && open + 1 < lower.len() - 1
        && let Some(hit) = canonical(&lower[open + 1..lower.len() - 1])
    {
        return Some(hit.to_string());
    }
    if let Some(idx) = lower.rfind(['-', '_', '/', ':', ' '])
        && idx + 1 < lower.len()
        && let Some(hit) = canonical(&lower[idx + 1..])
    {
        return Some(hit.to_string());
    }
    None
}

/// 按 ACP 服务端实际宣称的可用 mode 列表与当前阶段/权限档位挑选最匹配的模式值。
pub(crate) fn pick_acp_mode(available: &[String], read_only: bool, mode: RuntimeMode) -> Option<String> {
    if available.is_empty() {
        return None;
    }
    let find = |candidates: &[&str]| -> Option<String> {
        for want in candidates {
            if let Some(hit) = available.iter().find(|a| a.eq_ignore_ascii_case(want)) {
                return Some(hit.clone());
            }
        }
        None
    };
    if read_only {
        return find(&["plan", "read-only", "readonly", "ask"]);
    }
    match mode {
        RuntimeMode::Supervised => find(&["default", "ask", "build"]),
        RuntimeMode::Auto => find(&["accept-edits", "auto", "build", "default"]),
        RuntimeMode::FullAccess => find(&["auto", "build", "bypassPermissions", "accept-edits", "default"]),
    }
}

struct QaThread {
    qa_id: String,
    engine_turn_id: Option<String>,
    saw_delta: bool,
    sink: QaEmit,
    usage_base: Option<[i64; 5]>,
    last_total: [i64; 5],
    usage: QaUsage,
}

#[derive(Default)]
struct Runtime {
    threads: HashMap<String, ThreadCtx>,
    qa_threads: HashMap<String, QaThread>,
    /// 问答线程启动时确定的 `(模型, 思考强度)`；追问复用线程时不再返回，用量归类需要。
    qa_models: HashMap<String, (Option<String>, Option<String>)>,
    approvals: HashMap<String, PendingApproval>,
    /// 已点击「本会话允许」（`acceptForSession`）的会话粘性放行缓存（session_id → 授权来源）。
    session_allow_sticky: HashMap<String, SessionAllowScope>,
    /// 引擎 turn id → 本地 turn id（历史回合晚到的通知也能落到正确回合）。
    turn_map: HashMap<String, String>,
    /// 正在进入 `dispatch` 的任务占位集合，防止跨 `.await` 连点并发双跑。
    dispatching_tasks: HashSet<String>,
    /// 活跃中的非 Codex 任务集合（ACP / Claude / Grok）。
    active_tasks: HashSet<String>,
    /// Claude / Grok 流式 CLI 取消句柄（按 task_id）。
    stream_cancels: HashMap<String, tokio::sync::oneshot::Sender<()>>,
    /// 准备阶段（工作区/线程启动/ACP建连/turn_start）取消句柄（按 task_id），支持准备中即时终止。
    prep_cancels: HashMap<String, tokio::sync::oneshot::Sender<()>>,
    /// 已请求手动停止的任务集合（防止引擎竞态回报 completed/failed 覆盖用户手动停止语义）。
    interrupt_requested: HashSet<String>,
    /// 处于「终止中」态的任务及其冻结计时时间戳（毫秒），直到子进程回收完成或超时强制结算后移除。
    stopping_since: HashMap<String, i64>,
    /// 准备阶段（工作区/线程启动/上下文装载）无响应看门狗句柄（按 task_id），进入回合或结算后自动取消。
    prep_watchdogs: HashMap<String, tokio::task::JoinHandle<()>>,
    /// 终止超时强制结算看门狗句柄（按 task_id），正常回收结算后自动取消。
    stop_watchdogs: HashMap<String, tokio::task::JoinHandle<()>>,
    /// 当前运行回合为只读分析模式的本地 turn_id 集合（分析完成后置为待确认而非已完成）。
    readonly_turns: HashSet<String>,
    /// 已触发过 75% L3 阈值提醒的会话集合（避免同一会话每条 usage 重复刷屏）。
    threshold_notified_sessions: HashSet<String>,
    /// 每任务通过 L2 MCP 工具按需展开过的文档路径（用于实时上下文账单）。
    l2_expanded: HashMap<String, Vec<String>>,
    /// 流式执行中观测到的实时额度窗口（仅驻留内存，不落库、不同步）。
    observed_limits: HashMap<String, (Vec<quota::AgentQuotaWindow>, i64)>,
    /// 每个活跃回合的行为熔断状态机（无进展检测 + 只读 25/40 次调用限制）。
    turn_guards: HashMap<String, guardrail::TurnGuardState>,
    /// 每个活跃回合的时长上限超时提醒定时器句柄（回合结束自动取消）。
    turn_timeouts: HashMap<String, tokio::task::JoinHandle<()>>,
    /// 每个活跃回合最近一次真实输出/工具/审批活动的时间（供无输出静默看门狗判定）。
    turn_last_activity: HashMap<String, std::time::Instant>,
    /// 各回合正在执行的命令/工具（按 turn_id）；非空时静默看门狗改用工具长时限。
    open_tools: HashMap<String, HashSet<String>>,
    /// 每个活跃回合的无输出静默看门狗句柄（回合结束自动取消）。
    turn_silent_watchdogs: HashMap<String, tokio::task::JoinHandle<()>>,
    /// 行为熔断主动触发暂停的本地回合（turn_id → (failure_kind, detail)），结算时任务置为待处理。
    guardrail_paused_turns: HashMap<String, (String, String)>,
    /// 看门狗判定中止的回合及原因（turn_id → (failure_kind, detail)）：回收进程时驱动会先报断开，结算仍以此原因为准。
    aborted_turns: HashMap<String, (String, String)>,
    /// 非 Codex 会话当前生效的推理强度（session_id → effort），用于同会话追问保持强度不破坏缓存。
    session_efforts: HashMap<String, String>,
    /// 会话内固定的 MCP 服务别名映射（session_id → base_name -> assigned_name），保证 Prompt Cache 稳定。
    session_mcp_aliases: HashMap<String, BTreeMap<String, String>>,
    /// 活跃任务的最新实时进度快照（task_id → TaskLiveProgress），供打开/切换任务页时立即还原实时模型与推理强度。
    live_progress: HashMap<String, TaskLiveProgress>,
    /// 活跃任务的最新实时进度清单快照（task_id → plan JSON），供打开/刷新任务页时立即还原清单。
    live_plan: HashMap<String, Value>,
}

struct DispatchGuard {
    rt: Arc<Mutex<Runtime>>,
    notify: Arc<tokio::sync::Notify>,
    task_id: String,
}

impl Drop for DispatchGuard {
    fn drop(&mut self) {
        lock(&self.rt).dispatching_tasks.remove(&self.task_id);
        self.notify.notify_waiters();
    }
}

struct AgentUpgradeGuard {
    set: Arc<Mutex<HashSet<String>>>,
    agent_id: String,
}

impl Drop for AgentUpgradeGuard {
    fn drop(&mut self) {
        lock(&self.set).remove(&self.agent_id);
    }
}

pub struct Engine {
    pub(crate) workspace_gate: tokio::sync::RwLock<()>,
    store: Arc<Mutex<Store>>,
    data_dir: RwLock<PathBuf>,
    exec_dirs: RwLock<crate::storage::ExecDirs>,
    sink: Arc<dyn EventSink>,
    mcp_gateway: Arc<crate::mcp_loopback::LoopbackMcpGateway>,
    pds: Arc<pds::PdsMcpService>,
    grafana: Arc<grafana::GrafanaService>,
    connectors: Arc<connectors::ConnectorsService>,
    plugins: Arc<crate::plugins::PluginManager>,
    kb_mcp: Arc<kb_mcp::KbMcpService>,
    server: tokio::sync::Mutex<Option<Arc<AppServer>>>,
    server_mcp_fp: Mutex<Option<String>>,
    rt: Arc<Mutex<Runtime>>,
    task_exit_notify: Arc<tokio::sync::Notify>,
    models: Mutex<HashMap<String, Vec<catalog::ModelInfo>>>,
    acp_sessions: tokio::sync::Mutex<HashMap<String, Arc<AcpSessionHandle>>>,
    claude_sessions: Arc<tokio::sync::Mutex<HashMap<String, Arc<stream_cli::PersistentClaudeSession>>>>,
    claude_idle_timers: Arc<Mutex<HashMap<String, tokio::task::JoinHandle<()>>>>,
    upgrading_agents: Arc<Mutex<HashSet<String>>>,
    queued_upgrades: Mutex<HashSet<String>>,
    probe_cache: Mutex<HashMap<String, (agents::AgentProbe, std::time::Instant)>>,
    profile_cache: Arc<agents::discovery_cache::AgentProfileCache>,
    jobs: jobs::JobTracker,
    pub(crate) side_runs: crate::sidechat::SideRuns,
    /// 同一时刻只准备一场赛马，避免多场同时改动同一仓库的工作区登记。
    pub(crate) race_gate: tokio::sync::Mutex<()>,
    pub(crate) relay_runs: crate::relay::RelayRuns,
    pub(crate) acceptance_runs: crate::acceptance::AcceptanceRuns,
}

/// 回合因 ACP 故障结束后，把 Agent 错误输出的最后一段记入本机日志。
async fn log_acp_stderr(client: &acp::AcpClient, task_id: &str, turn_id: &str) {
    client.log_stderr_tail(&format!("task={task_id} turn={turn_id} 异常结束")).await;
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Engine {
    pub fn new(store: Arc<Mutex<Store>>, data_dir: PathBuf, sink: Arc<dyn EventSink>) -> Arc<Self> {
        attach::clear_inbox(&data_dir);
        if let Ok(Some(raw)) = store.lock().unwrap_or_else(|e| e.into_inner()).meta_get(agents::acp::META_ACP_STARTUP_HISTORY)
            && let Ok(hist) = serde_json::from_str::<agents::acp::AcpStartupHistory>(&raw)
        {
            agents::acp::load_startup_history(hist);
        }
        let mcp_gateway = crate::mcp_loopback::LoopbackMcpGateway::new_preferred();
        let pds = Arc::new(pds::PdsMcpService::with_gateway(store.clone(), mcp_gateway.clone()));
        let grafana = Arc::new(grafana::GrafanaService::with_gateway(store.clone(), mcp_gateway.clone()));
        let connectors = Arc::new(connectors::ConnectorsService::with_gateway(
            store.clone(),
            grafana.clone(),
            mcp_gateway.clone(),
        ));
        let plugins = crate::plugins::PluginManager::new(
            store.clone(),
            data_dir.clone(),
            mcp_gateway.clone(),
            Some(sink.clone()),
        );
        let kb_mcp = Arc::new(kb_mcp::KbMcpService::with_gateway(mcp_gateway.clone()));
        let engine = Arc::new(Self {
            jobs: jobs::JobTracker::new(store.clone(), sink.clone()),
            side_runs: Default::default(),
            race_gate: Default::default(),
            relay_runs: Default::default(),
            acceptance_runs: Default::default(),
            workspace_gate: Default::default(),
            store,
            data_dir: RwLock::new(data_dir),
            exec_dirs: Default::default(),
            sink,
            mcp_gateway,
            pds,
            grafana: grafana.clone(),
            connectors,
            plugins,
            kb_mcp: kb_mcp.clone(),
            server: tokio::sync::Mutex::new(None),
            server_mcp_fp: Mutex::new(None),
            rt: Arc::new(Mutex::new(Runtime::default())),
            task_exit_notify: Arc::new(tokio::sync::Notify::new()),
            models: Mutex::new(HashMap::new()),
            acp_sessions: tokio::sync::Mutex::new(HashMap::new()),
            claude_sessions: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            claude_idle_timers: Arc::new(Mutex::new(HashMap::new())),
            upgrading_agents: Arc::new(Mutex::new(HashSet::new())),
            queued_upgrades: Mutex::new(HashSet::new()),
            probe_cache: Mutex::new(HashMap::new()),
            profile_cache: Arc::new(agents::discovery_cache::AgentProfileCache::new()),
        });
        agents::proxy::load(&lock(&engine.store));
        let weak = Arc::downgrade(&engine);
        *lock(&engine.acceptance_runs.engine) = weak.clone();
        kb_mcp.set_expand_callback(Arc::new(move |task_id, path, title, tokens| {
            if let Some(eng) = weak.upgrade() {
                eng.on_kb_l2_expanded(task_id, path, title, tokens);
            }
        }));
        let weak_tc = Arc::downgrade(&engine);
        kb_mcp.set_tool_call_callback(Arc::new(move |task_id, tool, query_or_path, tokens| {
            if let Some(eng) = weak_tc.upgrade() {
                eng.on_kb_tool_call(task_id, tool, query_or_path, tokens);
            }
        }));
        let weak_g = Arc::downgrade(&engine);
        grafana.set_query_callback(Arc::new(move |audit| {
            if let Some(eng) = weak_g.upgrade() {
                eng.on_grafana_l2_queried(audit);
            }
        }));
        engine
    }

    pub fn data_dir(&self) -> PathBuf {
        self.data_dir.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_data_dir(&self, dir: PathBuf) {
        attach::clear_inbox(&dir);
        self.plugins.set_data_dir(dir.clone());
        *self.data_dir.write().unwrap_or_else(|e| e.into_inner()) = dir;
    }

    pub fn plugins(&self) -> &Arc<crate::plugins::PluginManager> {
        &self.plugins
    }

    pub fn set_exec_dirs(&self, dirs: crate::storage::ExecDirs) {
        *self.exec_dirs.write().unwrap_or_else(|e| e.into_inner()) = dirs;
    }

    /// 新任务的执行区目录；未单独指定时为数据目录。
    pub fn exec_dir(&self) -> PathBuf {
        let current = self.exec_dirs.read().unwrap_or_else(|e| e.into_inner()).current.clone();
        current.unwrap_or_else(|| self.data_dir())
    }

    /// 全部执行区位置（当前、数据目录、用过的旧位置），用于定位存量任务。
    pub fn exec_roots(&self) -> Vec<PathBuf> {
        let dirs = self.exec_dirs.read().unwrap_or_else(|e| e.into_inner()).clone();
        let mut roots: Vec<PathBuf> = Vec::new();
        for dir in dirs.current.into_iter().chain([self.data_dir()]).chain(dirs.history) {
            if !roots.contains(&dir) {
                roots.push(dir);
            }
        }
        roots
    }

    /// 可由本库清理遗留工作区的位置：数据目录，以及归属标记为本库的执行区。
    pub(crate) fn owned_worktree_roots(&self) -> Vec<PathBuf> {
        let (data, device) = (self.data_dir(), lock(&self.store).device_id().to_string());
        self.exec_roots()
            .into_iter()
            .filter(|r| *r == data || crate::storage::exec_dir_owned_by(r, &device))
            .map(|r| r.join("worktrees"))
            .collect()
    }

    /// 为新任务取执行区目录；单独指定的磁盘未连接时明确报错，不在别处悄悄新建。
    pub(crate) fn new_exec_dir(&self) -> Result<PathBuf> {
        let dir = self.exec_dir();
        if dir != self.data_dir() && !dir.is_dir() {
            return Err(EngineError::Invalid(format!(
                "执行区目录不可用：{}。请确认磁盘已连接，或在「设置 → 数据目录」更换执行区目录",
                crate::storage::display_path(&dir)
            )));
        }
        Ok(dir)
    }

    fn is_exec_path(&self, cwd: &Path, kind: &str, task_id: &str) -> bool {
        self.exec_roots().iter().any(|r| cwd == r.join(kind).join(task_id))
    }

    pub fn has_active_turns(&self) -> bool {
        let rt = lock(&self.rt);
        rt.threads.values().any(|t| t.active.is_some() || t.pending_turn.is_some())
            || !rt.qa_threads.is_empty()
            || !rt.approvals.is_empty()
            || !rt.active_tasks.is_empty()
            || !rt.dispatching_tasks.is_empty()
            || !self.side_runs.is_empty()
    }

    pub async fn lock_workspace_exclusive(&self) -> tokio::sync::RwLockWriteGuard<'_, ()> {
        self.workspace_gate.write().await
    }

    pub fn store(&self) -> &Arc<Mutex<Store>> {
        &self.store
    }

    pub fn pds(&self) -> &Arc<pds::PdsMcpService> {
        &self.pds
    }

    pub fn grafana(&self) -> &Arc<grafana::GrafanaService> {
        &self.grafana
    }

    pub fn connectors(&self) -> &Arc<connectors::ConnectorsService> {
        &self.connectors
    }

    pub fn settings(&self) -> EngineSettings {
        let raw_opt = lock(&self.store).meta_get("engine_settings").ok().flatten();
        let (mut s, needs_persist) = match raw_opt.as_deref().and_then(|raw| serde_json::from_str::<EngineSettings>(raw).ok()) {
            Some(mut parsed) => {
                let mut migrated = false;
                if parsed.kb_budget_version < KB_BUDGET_VERSION {
                    // 平滑迁移至 v3（Skills 静态标题目录默认：L0 500 / 目录 1200）：
                    // 未手动改过 v1 (2500/1500) 或 v2 (800/400) 默认值的自动升级；曾显式自定义过任一数值的保留用户设定。
                    let is_legacy_v1 = parsed.kb_l0_max_tokens == knowledge::LEGACY_DEFAULT_L0_TARGET_TOKENS
                        && parsed.kb_l1_max_tokens == knowledge::LEGACY_DEFAULT_L1_TARGET_TOKENS;
                    let is_legacy_v2 = parsed.kb_l0_max_tokens == knowledge::LEGACY_V2_DEFAULT_L0_TARGET_TOKENS
                        && parsed.kb_l1_max_tokens == knowledge::LEGACY_V2_DEFAULT_L1_TARGET_TOKENS;
                    if !parsed.kb_budget_customized && (is_legacy_v1 || is_legacy_v2) {
                        parsed.kb_l0_max_tokens = knowledge::DEFAULT_L0_TARGET_TOKENS;
                        parsed.kb_l1_max_tokens = knowledge::DEFAULT_L1_TARGET_TOKENS;
                        parsed.kb_budget_customized = false;
                    } else if parsed.kb_l0_max_tokens != knowledge::DEFAULT_L0_TARGET_TOKENS
                        || parsed.kb_l1_max_tokens != knowledge::DEFAULT_L1_TARGET_TOKENS
                    {
                        parsed.kb_budget_customized = true;
                    }
                    parsed.kb_budget_version = KB_BUDGET_VERSION;
                    migrated = true;
                }
                (parsed, migrated)
            }
            None => (EngineSettings::default(), false),
        };
        s.auto_archive_days = crate::auto_archive::clamp_auto_archive_days(s.auto_archive_days);
        s.worktree_quota_mb = crate::auto_archive::clamp_worktree_quota_mb(s.worktree_quota_mb);
        s.worktree_max_count = crate::auto_archive::clamp_worktree_max_count(s.worktree_max_count);
        s.worktree_auto_clean_limit = crate::auto_archive::clamp_worktree_auto_clean_limit(s.worktree_auto_clean_limit);
        let b = knowledge::KnowledgeBudget::clamped_with_custom(
            s.kb_l0_max_tokens,
            s.kb_l1_max_tokens,
            s.kb_budget_customized,
        );
        s.kb_l0_max_tokens = b.l0_max_tokens;
        s.kb_l1_max_tokens = b.l1_max_tokens;
        let g = guardrail::GuardrailConfig {
            stall_detection_enabled: s.stall_detection_enabled,
            readonly_wrap_up_calls: s.readonly_wrap_up_calls,
            readonly_stop_calls: s.readonly_stop_calls,
            task_timeout_mins: s.task_timeout_mins,
            tool_timeout_mins: s.tool_timeout_mins,
        }
        .clamped();
        s.stall_detection_enabled = g.stall_detection_enabled;
        s.readonly_wrap_up_calls = g.readonly_wrap_up_calls;
        s.readonly_stop_calls = g.readonly_stop_calls;
        s.task_timeout_mins = g.task_timeout_mins;
        s.tool_timeout_mins = g.tool_timeout_mins;
        s.acp_init_timeout_secs = agents::acp::clamp_acp_init_timeout_secs(s.acp_init_timeout_secs);
        s.acp_session_new_timeout_secs =
            agents::acp::clamp_acp_session_new_timeout_secs(s.acp_session_new_timeout_secs);
        if needs_persist
            && let Ok(v) = serde_json::to_string(&s)
        {
            let _ = lock(&self.store).meta_set("engine_settings", Some(&v));
        }
        s
    }

    pub fn guardrail_config(&self) -> guardrail::GuardrailConfig {
        let s = self.settings();
        guardrail::GuardrailConfig {
            stall_detection_enabled: s.stall_detection_enabled,
            readonly_wrap_up_calls: s.readonly_wrap_up_calls,
            readonly_stop_calls: s.readonly_stop_calls,
            task_timeout_mins: s.task_timeout_mins,
            tool_timeout_mins: s.tool_timeout_mins,
        }
        .clamped()
    }

    pub fn knowledge_budget(&self) -> knowledge::KnowledgeBudget {
        let s = self.settings();
        knowledge::KnowledgeBudget::clamped_with_custom(
            s.kb_l0_max_tokens,
            s.kb_l1_max_tokens,
            s.kb_budget_customized,
        )
    }

    pub fn task_kb_prefs_get(&self, task_id: &str) -> TaskKbPrefs {
        let key = format!("task_kb_prefs:{task_id}");
        lock(&self.store)
            .meta_get(&key)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    pub fn task_kb_prefs_set(&self, task_id: &str, prefs: &TaskKbPrefs) -> Result<()> {
        let key = format!("task_kb_prefs:{task_id}");
        let raw = serde_json::to_string(prefs).map_err(StoreError::from)?;
        lock(&self.store).meta_set(&key, Some(&raw))?;
        Ok(())
    }

    fn on_kb_l2_expanded(&self, task_id: &str, path: &str, title: &str, tokens: usize) {
        let current_turn_id = {
            let mut rt = lock(&self.rt);
            let list = rt.l2_expanded.entry(task_id.to_string()).or_default();
            if !list.iter().any(|p| p == path) {
                list.push(path.to_string());
            }
            rt.threads
                .values()
                .find(|t| t.task_id == task_id)
                .and_then(|t| t.active.as_ref().map(|a| a.1.clone()).or_else(|| t.pending_turn.clone()))
        }
        .or_else(|| {
            lock(&self.store)
                .task_detail(task_id)
                .ok()
                .and_then(|d| d.turns.last().map(|t| t.id.clone()))
        });

        if let Some(turn_id) = current_turn_id
            && let Ok(Some(item)) = lock(&self.store).append_item(
                &turn_id,
                ItemKind::Notice,
                None,
                &json!({
                    "type": "knowledge_expanded",
                    "path": path,
                    "title": title,
                    "tokens": tokens,
                }),
            )
        {
            self.emit(EngineEvent::ItemAppended {
                task_id: task_id.to_string(),
                item,
            });
        }
    }

    fn on_kb_tool_call(&self, task_id: &str, tool: &str, query_or_path: &str, tokens: usize) {
        let current_turn_id = {
            let rt = lock(&self.rt);
            rt.threads
                .values()
                .find(|t| t.task_id == task_id)
                .and_then(|t| t.active.as_ref().map(|a| a.1.clone()).or_else(|| t.pending_turn.clone()))
        }
        .or_else(|| {
            lock(&self.store)
                .task_detail(task_id)
                .ok()
                .and_then(|d| d.turns.last().map(|t| t.id.clone()))
        });
        if let Some(turn_id) = current_turn_id
            && let Ok(Some(item)) = lock(&self.store).append_item(
                &turn_id,
                ItemKind::Notice,
                None,
                &json!({
                    "type": "kb_tool_call",
                    "tool": tool,
                    "query_or_path": query_or_path,
                    "tokens": tokens,
                }),
            )
        {
            self.emit(EngineEvent::ItemAppended {
                task_id: task_id.to_string(),
                item,
            });
        }
    }

    fn on_kb_local_read(&self, task_id: &str, turn_id: &str, text: &str) {
        let paths = extract_local_kb_paths(text);
        if paths.is_empty() {
            return;
        }
        for path in paths {
            let is_new = {
                let mut rt = lock(&self.rt);
                let list = rt.l2_expanded.entry(task_id.to_string()).or_default();
                if list.iter().any(|p| p == &path) {
                    false
                } else {
                    list.push(path.clone());
                    true
                }
            };
            if is_new
                && let Ok(Some(item)) = lock(&self.store).append_item(
                    turn_id,
                    ItemKind::Notice,
                    None,
                    &json!({
                        "type": "knowledge_expanded",
                        "path": path,
                        "title": path.rsplit('/').next().unwrap_or(&path),
                        "tokens": 0,
                        "source": "local_read",
                    }),
                )
            {
                self.emit(EngineEvent::ItemAppended {
                    task_id: task_id.to_string(),
                    item,
                });
            }
        }
    }

    fn on_grafana_l2_queried(&self, audit: grafana::GrafanaQueryAudit) {
        let current_turn_id = {
            let rt = lock(&self.rt);
            rt.threads
                .values()
                .find(|t| t.task_id == audit.task_id)
                .and_then(|t| t.active.as_ref().map(|a| a.1.clone()).or_else(|| t.pending_turn.clone()))
        }
        .or_else(|| {
            lock(&self.store)
                .task_detail(&audit.task_id)
                .ok()
                .and_then(|d| d.turns.last().map(|t| t.id.clone()))
        });

        if let Some(turn_id) = current_turn_id
            && let Ok(Some(item)) = lock(&self.store).append_item(
                &turn_id,
                ItemKind::Notice,
                None,
                &json!({
                    "type": "grafana_log_queried",
                    "datasource": audit.datasource_name,
                    "query": audit.query,
                    "window_minutes": audit.window_minutes,
                    "returned_lines": audit.returned_lines,
                    "truncated": audit.truncated,
                    "tokens": audit.estimated_tokens,
                }),
            )
        {
            self.emit(EngineEvent::ItemAppended {
                task_id: audit.task_id,
                item,
            });
        }
    }

    pub fn save_settings(&self, s: &EngineSettings) -> Result<()> {
        if !(crate::auto_archive::MIN_AUTO_ARCHIVE_DAYS..=crate::auto_archive::MAX_AUTO_ARCHIVE_DAYS)
            .contains(&s.auto_archive_days)
        {
            return Err(EngineError::Invalid(format!(
                "自动归档天数需在 {} 到 {} 天之间",
                crate::auto_archive::MIN_AUTO_ARCHIVE_DAYS,
                crate::auto_archive::MAX_AUTO_ARCHIVE_DAYS
            )));
        }
        if s.worktree_quota_mb != 0
            && !(crate::auto_archive::MIN_WORKTREE_QUOTA_MB..=crate::auto_archive::MAX_WORKTREE_QUOTA_MB)
                .contains(&s.worktree_quota_mb)
        {
            return Err(EngineError::Invalid(format!(
                "工作区磁盘配额需为 0（不限）或 {} MB 到 {} MB 之间",
                crate::auto_archive::MIN_WORKTREE_QUOTA_MB,
                crate::auto_archive::MAX_WORKTREE_QUOTA_MB
            )));
        }
        if s.worktree_max_count > crate::auto_archive::MAX_WORKTREE_MAX_COUNT {
            return Err(EngineError::Invalid(format!(
                "工作区数量上限需在 0（不限）到 {} 之间",
                crate::auto_archive::MAX_WORKTREE_MAX_COUNT
            )));
        }
        if !(crate::auto_archive::MIN_WORKTREE_AUTO_CLEAN_LIMIT..=crate::auto_archive::MAX_WORKTREE_AUTO_CLEAN_LIMIT)
            .contains(&s.worktree_auto_clean_limit)
        {
            return Err(EngineError::Invalid(format!(
                "单次自动清理上限需在 {} 到 {} 之间",
                crate::auto_archive::MIN_WORKTREE_AUTO_CLEAN_LIMIT,
                crate::auto_archive::MAX_WORKTREE_AUTO_CLEAN_LIMIT
            )));
        }
        let mut normalized = s.clone();
        normalized.kb_budget_version = KB_BUDGET_VERSION;
        if normalized.kb_l0_max_tokens != knowledge::DEFAULT_L0_TARGET_TOKENS
            || normalized.kb_l1_max_tokens != knowledge::DEFAULT_L1_TARGET_TOKENS
        {
            normalized.kb_budget_customized = true;
        }
        let b = knowledge::KnowledgeBudget::clamped_with_custom(
            normalized.kb_l0_max_tokens,
            normalized.kb_l1_max_tokens,
            normalized.kb_budget_customized,
        );
        normalized.kb_l0_max_tokens = b.l0_max_tokens;
        normalized.kb_l1_max_tokens = b.l1_max_tokens;
        let g = guardrail::GuardrailConfig {
            stall_detection_enabled: normalized.stall_detection_enabled,
            readonly_wrap_up_calls: normalized.readonly_wrap_up_calls,
            readonly_stop_calls: normalized.readonly_stop_calls,
            task_timeout_mins: normalized.task_timeout_mins,
            tool_timeout_mins: normalized.tool_timeout_mins,
        }
        .clamped();
        normalized.stall_detection_enabled = g.stall_detection_enabled;
        normalized.readonly_wrap_up_calls = g.readonly_wrap_up_calls;
        normalized.readonly_stop_calls = g.readonly_stop_calls;
        normalized.task_timeout_mins = g.task_timeout_mins;
        normalized.tool_timeout_mins = g.tool_timeout_mins;
        normalized.acp_init_timeout_secs =
            agents::acp::clamp_acp_init_timeout_secs(normalized.acp_init_timeout_secs);
        normalized.acp_session_new_timeout_secs =
            agents::acp::clamp_acp_session_new_timeout_secs(normalized.acp_session_new_timeout_secs);
        let v = serde_json::to_string(&normalized).map_err(StoreError::from)?;
        lock(&self.store).meta_set("engine_settings", Some(&v))?;
        Ok(())
    }

    fn persist_acp_startup_history(&self) {
        let hist = agents::acp::export_startup_history();
        if let Ok(raw) = serde_json::to_string(&hist) {
            let _ = lock(&self.store).meta_set(agents::acp::META_ACP_STARTUP_HISTORY, Some(&raw));
        }
    }

    /// 返回当前各 ACP Agent 的自适应启动状态快照（供设置页专家模式只读展示）。
    pub fn acp_adaptive_status(&self) -> agents::acp::AcpAdaptiveStatus {
        let ids: Vec<String> = self
            .agents_list()
            .into_iter()
            .filter(|a| a.driver == DriverKind::Acp && a.enabled)
            .map(|a| a.id)
            .collect();
        agents::acp::acp_adaptive_status_snapshot(&ids)
    }

    /// 恢复 ACP 启动默认配置：清空已学习的启动耗时、复位冷启动缓存，并重置遗留设置字段。
    pub fn acp_reset_adaptive_defaults(&self) -> Result<agents::acp::AcpAdaptiveStatus> {
        agents::acp::reset_acp_adaptive_defaults();
        let _ = lock(&self.store).meta_set(agents::acp::META_ACP_STARTUP_HISTORY, None);
        let mut s = self.settings();
        s.acp_init_timeout_secs = default_acp_init_timeout_secs();
        s.acp_session_new_timeout_secs = default_acp_session_new_timeout_secs();
        s.acp_cold_start_relax = true;
        self.save_settings(&s)?;
        Ok(self.acp_adaptive_status())
    }

    fn emit(&self, e: EngineEvent) {
        match &e {
            EngineEvent::Delta { turn_id, .. }
            | EngineEvent::ItemLive { turn_id, .. }
            | EngineEvent::PlanUpdated { turn_id, .. } => {
                self.mark_turn_activity(turn_id);
            }
            EngineEvent::ItemAppended { item, .. } => {
                let is_self_warn = item.kind == ItemKind::Notice
                    && item.payload.get("reason").and_then(Value::as_str) == Some("silent_warn");
                if !is_self_warn {
                    self.mark_turn_activity(&item.turn_id);
                }
            }
            _ => {}
        }
        self.sink.emit(e);
    }

    pub fn emit_public(&self, e: EngineEvent) {
        self.emit(e);
    }

    pub(crate) fn is_task_runtime_busy(&self, task_id: &str) -> bool {
        let rt = lock(&self.rt);
        rt.active_tasks.contains(task_id)
            || rt.stream_cancels.contains_key(task_id)
            || rt.dispatching_tasks.contains(task_id)
            || rt.stopping_since.contains_key(task_id)
            || rt.approvals.values().any(|a| a.task_id == task_id)
            || rt.threads.values().any(|t| t.task_id == task_id && (t.active.is_some() || t.pending_turn.is_some()))
    }

    pub(crate) async fn detach_idle_handles(&self, sessions: &[Session]) {
        for s in sessions {
            if let Some(tid) = &s.engine_thread_id {
                lock(&self.rt).threads.remove(tid);
            }
            if let Some(acp_h) = self.acp_sessions.lock().await.remove(&s.id) {
                acp_h.client.shutdown().await;
            }
            if let Some(timer) = lock(&self.claude_idle_timers).remove(&s.id) {
                timer.abort();
            }
            if let Some(claude_h) = self.claude_sessions.lock().await.remove(&s.id) {
                claude_h.shutdown().await;
                self.jobs.settle_session(&s.id);
            }
        }
    }

    // ------------------------------------------------------------ 作业

    pub fn jobs_list(&self, task_id: &str) -> Result<Vec<TaskJob>> {
        Ok(self.jobs.list(task_id)?)
    }

    pub fn job_output(&self, job_id: &str) -> Result<jobs::JobOutput> {
        Ok(self.jobs.output(job_id)?)
    }

    /// 停止一个作业：引擎支持单独停止的后台任务只停它自己，其余与会话共用停止信号。
    pub async fn stop_job(self: &Arc<Self>, job_id: &str) -> Result<()> {
        let job = self.jobs.get(job_id)?;
        if job.status != JobStatus::Running {
            return Ok(());
        }
        if let Some(engine_job_id) = &job.engine_job_id
            && let Some(sess) = self.claude_sessions.lock().await.get(&job.session_id).cloned()
        {
            return sess.stop_task(engine_job_id).map_err(EngineError::Invalid);
        }
        if self.task_is_running(&job.task_id) {
            return self.interrupt(&job.task_id).await;
        }
        Err(EngineError::Invalid("该命令由 Agent 进程自行管理，当前无法单独停止".into()))
    }

    pub async fn stop_all_jobs(self: &Arc<Self>, task_id: &str) -> Result<()> {
        let mut last_err = None;
        for job in self.jobs.list(task_id)?.into_iter().filter(|j| j.status == JobStatus::Running) {
            if let Err(e) = self.stop_job(&job.id).await {
                last_err = Some(e);
            }
        }
        last_err.map_or(Ok(()), Err)
    }

    // ------------------------------------------------------------ app-server 生命周期

    fn is_idle(&self) -> bool {
        let rt = lock(&self.rt);
        rt.threads.values().all(|t| t.active.is_none() && t.pending_turn.is_none())
            && rt.qa_threads.is_empty()
            && rt.active_tasks.is_empty()
            && rt.dispatching_tasks.is_empty()
    }

    /// 任务当前是否有启动中或执行中的回合。
    pub fn has_live_turn(&self, task_id: &str) -> bool {
        self.task_is_running(task_id)
    }

    /// 正在启动或执行中的任务标题，用于更新前提醒。
    pub fn live_task_titles(&self) -> Vec<String> {
        let ids: std::collections::BTreeSet<String> = {
            let rt = lock(&self.rt);
            (rt.active_tasks.iter().cloned())
                .chain(rt.stream_cancels.keys().cloned())
                .chain(rt.dispatching_tasks.iter().cloned())
                .chain(rt.threads.values().filter(|t| t.active.is_some() || t.pending_turn.is_some()).map(|t| t.task_id.clone()))
                .collect()
        };
        let s = lock(&self.store);
        ids.iter().map(|id| s.get_task(id).map(|t| t.title).unwrap_or_else(|_| "未命名任务".into())).collect()
    }

    /// 停机后应用没有退出时（更新安装失败），把被中断的回合落为终态，否则任务会一直显示运行中。
    pub fn settle_after_shutdown(&self, reason: &str) {
        let turns = lock(&self.store).unfinished_local_turns().unwrap_or_default();
        for (task, session, turn) in turns {
            if let Err(e) = self.finish_turn(&task, &session, &turn, TurnStatus::Failed, Some(("agent_crashed", reason))) {
                crate::oplog::warn("engine", &format!("收尾回合 {turn} 失败：{e}"));
            }
            self.jobs.settle_session(&session);
        }
    }

    fn task_is_running(&self, task_id: &str) -> bool {
        let rt = lock(&self.rt);
        rt.active_tasks.contains(task_id)
            || rt.stream_cancels.contains_key(task_id)
            || rt.dispatching_tasks.contains(task_id)
            || rt.threads.values().any(|t| t.task_id == task_id && (t.active.is_some() || t.pending_turn.is_some()))
    }

    /// 配置变更（如 PDS MCP 开关、地址、令牌或白名单更新）后，若当前无运行中回合则回收空闲 app-server，
    /// 下次派活时自动以最新 MCP 注入参数重启并 `thread/resume` 续接。
    pub async fn recycle_if_idle(&self) {
        if !self.is_idle() {
            return;
        }
        let old = {
            let mut guard = self.server.lock().await;
            if !self.is_idle() {
                return;
            }
            *lock(&self.server_mcp_fp) = None;
            let sessions: Vec<String> = {
                let mut rt = lock(&self.rt);
                rt.turn_map.clear();
                rt.threads.drain().map(|(_, t)| t.session_id).collect()
            };
            sessions.iter().for_each(|sid| self.jobs.settle_session(sid));
            guard.take()
        };
        if let Some(s) = old {
            s.shutdown().await;
        }
    }

    async fn server(self: &Arc<Self>) -> Result<Arc<AppServer>> {
        let mut guard = self.server.lock().await;
        // 环境变量名变更时回收空闲进程，以便清除新指定的变量。令牌不传给共享进程。
        let mut env_names: Vec<String> = self
            .connectors
            .list()
            .into_iter()
            .filter(|c| c.auth_mode == connectors::ConnectorAuthMode::EnvVar && !c.token_env_var.is_empty())
            .map(|c| c.token_env_var)
            .collect();
        env_names.push(self.pds.load_config().normalized_env_var());
        env_names.sort();
        env_names.dedup();
        let desired_fp = Some(env_names.join(","));
        if let Some(s) = guard.as_ref() {
            let current_fp = lock(&self.server_mcp_fp).clone();
            if current_fp == desired_fp || !self.is_idle() {
                return Ok(s.clone());
            }
            // 环境变量已变更且当前无运行中回合：平滑回收旧进程，使新派活读到最新环境变量
            if let Some(old) = guard.take() {
                {
                    let mut rt = lock(&self.rt);
                    rt.threads.clear();
                    rt.turn_map.clear();
                }
                *lock(&self.server_mcp_fp) = None;
                old.shutdown().await;
            }
        }
        let bin: CodexBinary = tokio::task::spawn_blocking(codex::locate).await.ok().flatten().ok_or_else(|| {
            EngineError::Invalid("未找到 codex：请先安装（npm i -g @openai/codex）并在终端执行 codex login".into())
        })?;
        let opts = SpawnOptions { extra_args: Vec::new(), extra_env: Vec::new() };
        let (server, _init, rx) = AppServer::spawn_with_options(&bin, None, opts).await?;
        *lock(&self.server_mcp_fp) = desired_fp;
        *guard = Some(server.clone());
        drop(guard);
        let me = self.clone();
        let watched = server.clone();
        tokio::spawn(async move { me.inbound_loop(watched, rx).await });
        self.emit(EngineEvent::EngineStatus { running: true, message: None });
        Ok(server)
    }

    async fn inbound_loop(self: Arc<Self>, watched: Arc<AppServer>, mut rx: mpsc::UnboundedReceiver<Inbound>) {
        while let Some(msg) = rx.recv().await {
            match msg {
                Inbound::Notification { method, params } => {
                    if let Err(e) = self.on_notification(&method, &params) {
                        crate::oplog::warn("engine", &format!("notification {method} failed: {e}"));
                    }
                }
                Inbound::Request { id, method, params } => self.on_server_request(id, &method, params).await,
                Inbound::Exited => {
                    self.on_exited(&watched).await;
                    break;
                }
            }
        }
    }

    async fn on_exited(&self, exited: &Arc<AppServer>) {
        {
            let mut guard = self.server.lock().await;
            if !guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, exited)) {
                return;
            }
            *guard = None;
            *lock(&self.server_mcp_fp) = None;
        }
        let (threads, qa_threads): (Vec<ThreadCtx>, Vec<QaThread>) = {
            let mut rt = lock(&self.rt);
            // 只清 Codex 自己的审批；其他 Agent 仍在等用户回应
            rt.approvals.retain(|_, a| !matches!(a.backend, ApprovalBackend::Codex));
            rt.turn_map.clear();
            (rt.threads.drain().map(|(_, v)| v).collect(), rt.qa_threads.drain().map(|(_, v)| v).collect())
        };
        self.task_exit_notify.notify_waiters();
        for q in qa_threads {
            (q.sink)(KbQaEvent::Done {
                qa_id: q.qa_id,
                status: "failed".into(),
                error: Some("codex 进程意外退出".into()),
                usage: (q.usage.total > 0 || q.usage.calls > 0).then_some(q.usage),
            });
        }
        for t in threads {
            if let Some((_, turn_id)) = t.active.or(t.pending_turn.map(|p| (String::new(), p))) {
                let _ = self.finish_turn(&t.task_id, &t.session_id, &turn_id, TurnStatus::Failed, Some(("agent_crashed", "codex 进程意外退出")));
            }
            self.jobs.settle_session(&t.session_id);
        }
        self.emit(EngineEvent::EngineStatus { running: false, message: Some("codex app-server 已退出，下次派活将自动重启".into()) });
    }

    pub async fn shutdown(&self) {
        self.stop_all_side_chats().await;
        if let Some(s) = self.server.lock().await.take() {
            s.shutdown().await;
        }
        let acp_list: Vec<Arc<AcpSessionHandle>> = {
            let mut map = self.acp_sessions.lock().await;
            map.drain().map(|(_, v)| v).collect()
        };
        for h in acp_list {
            h.client.shutdown().await;
        }
        {
            let mut timers = lock(&self.claude_idle_timers);
            for (_, t) in timers.drain() {
                t.abort();
            }
        }
        let claude_list: Vec<Arc<stream_cli::PersistentClaudeSession>> = {
            let mut map = self.claude_sessions.lock().await;
            map.drain().map(|(_, v)| v).collect()
        };
        for h in claude_list {
            h.shutdown().await;
        }
        self.kb_mcp.shutdown().await;
        self.grafana.shutdown().await;
        self.pds.shutdown().await;
        self.connectors.shutdown().await;
        self.plugins.shutdown_all().await;
        self.mcp_gateway.shutdown().await;
        let cancels: Vec<tokio::sync::oneshot::Sender<()>> = {
            let mut rt = lock(&self.rt);
            rt.active_tasks.clear();
            rt.turn_map.clear();
            rt.threads.clear();
            rt.approvals.clear();
            rt.interrupt_requested.clear();
            rt.stopping_since.clear();
            rt.readonly_turns.clear();
            rt.turn_guards.clear();
            rt.guardrail_paused_turns.clear();
            rt.session_efforts.clear();
            rt.live_progress.clear();
            rt.live_plan.clear();
            for (_, h) in rt.prep_watchdogs.drain() {
                h.abort();
            }
            for (_, h) in rt.stop_watchdogs.drain() {
                h.abort();
            }
            for (_, h) in rt.turn_timeouts.drain() {
                h.abort();
            }
            for (_, h) in rt.turn_silent_watchdogs.drain() {
                h.abort();
            }
            rt.turn_last_activity.clear();
            rt.open_tools.clear();
            rt.stream_cancels.drain().map(|(_, tx)| tx).collect()
        };
        self.task_exit_notify.notify_waiters();
        for tx in cancels {
            let _ = tx.send(());
        }
    }

    // ------------------------------------------------------------ 多 Agent 发现、配置与探活

    pub fn emit_bot_turn(&self, id: &str) {
        let (turn, session, item) = {
            let db = lock(&self.store);
            let Ok(turn) = db.get_turn(id) else {return};
            let Ok(session) = db.get_session(&turn.session_id) else {return};
            let item = db.task_detail(&session.task_id).ok().and_then(|d| d.items.into_iter().rev().find(|i| i.turn_id == id));
            (turn, session, item)
        };
        let task_id = session.task_id.clone();
        self.emit_task(&task_id);
        self.emit(EngineEvent::SessionUpdated{task_id:task_id.clone(),session});
        self.emit(EngineEvent::TurnUpdated{task_id:task_id.clone(),turn});
        if let Some(item) = item { self.emit(EngineEvent::ItemAppended{task_id,item}); }
    }

    pub fn agents_list(&self) -> Vec<AgentConfig> {
        agents::load_configs(&lock(&self.store))
    }

    pub async fn agents_scan(&self) -> Vec<agents::AgentDiscovery> {
        self.agents_scan_cached(false).await
    }

    pub async fn agents_scan_cached(&self, force_refresh: bool) -> Vec<agents::AgentDiscovery> {
        let configs = self.agents_list();
        let (list, _) = agents::discovery_cache::scan_all_cached(&self.store, configs, force_refresh).await;
        list
    }

    pub fn agent_extension_overrides_get(&self) -> agents::discovery_cache::AgentExtensionOverrides {
        agents::discovery_cache::AgentExtensionOverrides::load(&lock(&self.store))
    }

    pub fn agent_extension_overrides_save(
        &self,
        agent_id: &str,
        project_id: Option<&str>,
        scope: agents::discovery_cache::AgentOverrideScope,
    ) -> Result<agents::discovery_cache::AgentExtensionOverrides> {
        let mut st = lock(&self.store);
        let mut ov = agents::discovery_cache::AgentExtensionOverrides::load(&st);
        ov.set_scope(agent_id, project_id, scope);
        ov.save(&mut st).map_err(EngineError::Invalid)?;
        self.profile_cache.invalidate_all();
        Ok(ov)
    }

    pub fn agent_profile_context(
        &self,
        agent_id: &str,
        project_id: Option<&str>,
        local_root: Option<&Path>,
        force_refresh: bool,
    ) -> agents::discovery_cache::ParsedNativeContext {
        let (driver, overrides) = {
            let st = lock(&self.store);
            let drv = agents::resolve_config(&st, agent_id)
                .map(|c| c.driver)
                .unwrap_or(DriverKind::Acp);
            let ov = agents::discovery_cache::AgentExtensionOverrides::load(&st);
            (drv, ov)
        };
        self.profile_cache
            .get_or_scan(agent_id, driver, project_id, local_root, &overrides, force_refresh)
    }

    fn arbitration_mode_of(
        &self,
        scope: &agents::discovery_cache::AgentOverrideScope,
    ) -> agents::dedup::RuleArbitrationMode {
        scope
            .arbitration_mode
            .as_deref()
            .and_then(agents::dedup::RuleArbitrationMode::parse)
            .unwrap_or_else(|| self.settings().rule_arbitration_mode)
    }

    pub fn agent_profile_inspect(
        &self,
        agent_id: &str,
        project_id: Option<&str>,
        force_refresh: bool,
    ) -> Result<agents::discovery_cache::AgentNativeProfile> {
        let local_root = project_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|pid| lock(&self.store).get_project(pid).ok())
            .and_then(|p| p.local_path)
            .map(PathBuf::from)
            .filter(|p| p.is_dir());
        let project_id = project_id.map(str::trim).filter(|s| !s.is_empty());
        let ctx = self.agent_profile_context(agent_id, project_id, local_root.as_deref(), force_refresh);
        let scope = self.agent_extension_overrides_get().effective_for(agent_id, project_id);
        let mode = self.arbitration_mode_of(&scope);
        let mut names = vec![kb_mcp::KB_MCP_SERVER_NAME.to_string()];
        names.extend(self.connectors.enabled_server_names(project_id));
        let conflicts = agents::conflicts::scan_conflicts_with_ignored(
            &ctx,
            mode,
            &scope.slot_overrides,
            &names,
            &scope.ignored_conflicts,
        );
        let mut profile = ctx.profile;
        profile.conflicts = conflicts;
        Ok(profile)
    }

    pub fn agent_rule_preview(
        &self,
        agent_id: &str,
        raw_path: &str,
        project_id: Option<&str>,
    ) -> Result<String> {
        let local_root = project_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|pid| lock(&self.store).get_project(pid).ok())
            .and_then(|p| p.local_path)
            .map(PathBuf::from)
            .filter(|p| p.is_dir());
        let ctx = self.agent_profile_context(agent_id, project_id, local_root.as_deref(), false);
        agents::discovery_cache::read_sanitized_rule_preview(&ctx, raw_path)
            .map_err(EngineError::Invalid)
    }

    pub fn store_install(&self,req:agents::store_install::Request)->std::result::Result<serde_json::Value,String>{
        let result=agents::store_install::run(&mut lock(&self.store),self.connectors.backend.as_ref(),req)?;
        if result.get("removed").is_some(){self.profile_cache.invalidate_all()}
        Ok(result)
    }

    /// 共享中心可导入的本机规则与技能；`project_id` 为空时只扫描用户目录。
    pub fn store_local_items(&self, project_id: Option<&str>) -> Vec<agents::store_import::LocalItem> {
        let project_id = project_id.map(str::trim).filter(|s| !s.is_empty());
        let root = project_id
            .and_then(|pid| lock(&self.store).get_project(pid).ok())
            .and_then(|p| p.local_path)
            .map(PathBuf::from)
            .filter(|p| p.is_dir());
        let parsed: Vec<_> = devpulse_core::agent_layouts::LAYOUTS
            .iter()
            .map(|l| (l.id.as_str(), self.agent_profile_context(&l.id, project_id, root.as_deref(), false)))
            .collect();
        agents::store_import::list(&parsed, root.as_deref(), agents::mcp_merge::home_dir().as_deref())
    }

    pub fn agents_save(&self, cfg: AgentConfig) -> Result<Vec<AgentConfig>> {
        let id = cfg.id.trim().to_lowercase();
        let list = agents::upsert_config(&mut lock(&self.store), cfg).map_err(EngineError::Invalid)?;
        lock(&self.models).remove(&id);
        lock(&self.probe_cache).remove(&id);
        Ok(list)
    }

    pub fn agents_toggle(&self, id: &str, enabled: bool) -> Result<Vec<AgentConfig>> {
        let key = id.trim().to_lowercase();
        let list = agents::set_enabled(&mut lock(&self.store), id, enabled).map_err(EngineError::Invalid)?;
        lock(&self.probe_cache).remove(&key);
        Ok(list)
    }

    pub fn agents_remove(&self, id: &str) -> Result<Vec<AgentConfig>> {
        let key = id.trim().to_lowercase();
        let list = agents::remove_custom(&mut lock(&self.store), &key).map_err(EngineError::Invalid)?;
        lock(&self.models).remove(&key);
        lock(&self.probe_cache).remove(&key);
        Ok(list)
    }

    /// 扫描本机并一键启用所有已发现安装的 Agent。
    pub async fn agents_enable_detected(&self) -> Result<Vec<agents::AgentDiscovery>> {
        let scanned = self.agents_scan().await;
        {
            let mut st = lock(&self.store);
            for d in &scanned {
                if d.found && !d.enabled {
                    let _ = agents::set_enabled(&mut st, &d.id, true);
                }
            }
        }
        lock(&self.probe_cache).clear();
        Ok(self.agents_scan().await)
    }

    /// 写入单条 Agent 探活缓存（供 codex_probe 等外部入口复用同一套就绪判定缓存）。
    pub fn record_probe_cache(&self, probe: agents::AgentProbe) {
        let key = probe.id.trim().to_lowercase();
        if key.is_empty() {
            return;
        }
        lock(&self.probe_cache).insert(key, (probe, std::time::Instant::now()));
    }

    fn get_cached_probe(&self, id: &str) -> Option<agents::AgentProbe> {
        let key = id.trim().to_lowercase();
        let guard = lock(&self.probe_cache);
        let (probe, at) = guard.get(&key)?;
        let ttl = if probe.ok || probe.state == agents::ProbeState::Ready {
            Duration::from_secs(120)
        } else {
            Duration::from_secs(15)
        };
        if at.elapsed() <= ttl {
            Some(probe.clone())
        } else {
            None
        }
    }

    /// 复用现有发现缓存与登录/连通检测，评估当前选中 Agent 及本机所有已启用 Agent 的就绪状态。
    pub async fn inspect_agent_readiness(
        &self,
        selected: Option<&str>,
        force_refresh: bool,
    ) -> agents::AgentReadinessReport {
        if force_refresh {
            lock(&self.probe_cache).clear();
        }
        let discoveries = self.agents_scan_cached(force_refresh).await;

        let selected_norm = selected
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        let mut probes: HashMap<String, agents::AgentProbe> = HashMap::new();
        let mut to_probe: Vec<String> = Vec::new();
        for d in &discoveries {
            let need = d.found && (d.enabled || selected_norm.as_deref() == Some(d.id.as_str()));
            if !need {
                continue;
            }
            if !force_refresh
                && let Some(cached) = self.get_cached_probe(&d.id)
            {
                probes.insert(d.id.clone(), cached);
            } else {
                to_probe.push(d.id.clone());
            }
        }

        if !to_probe.is_empty() {
            let timeouts = self.settings().acp_timeouts();
            let data_dir = self.data_dir();
            let mut set = tokio::task::JoinSet::new();
            for id in to_probe {
                let cfg = agents::resolve_config(&lock(&self.store), &id);
                let dir = data_dir.clone();
                if let Some(cfg) = cfg {
                    set.spawn(async move {
                        let p = agents::probe_agent_with_options(&cfg, timeouts, false, Some(&dir), |_| {}).await;
                        (id, p)
                    });
                }
            }
            while let Some(res) = set.join_next().await {
                if let Ok((id, probe)) = res {
                    self.record_probe_cache(probe.clone());
                    probes.insert(id, probe);
                }
            }
        }

        agents::build_readiness_report(selected_norm.as_deref(), &discoveries, &probes)
    }

    /// 非阻塞快速判断本机是否已知存在就绪 Agent（用于向 Hub 汇报在线设备就绪状态；未知时返回 `None`）。
    pub fn has_ready_agent_fast(&self) -> Option<bool> {
        let configs = self.agents_list();
        let enabled: Vec<_> = configs.into_iter().filter(|c| c.enabled).collect();
        if enabled.is_empty() {
            return Some(false);
        }
        let cached_disc = agents::discovery_cache::hydrate_discoveries_from_cache(&lock(&self.store), enabled.clone());
        if let Some(ref discs) = cached_disc {
            let any_enabled_found = discs.iter().any(|d| d.enabled && d.found);
            if !any_enabled_found {
                return Some(false);
            }
            let mut all_known = true;
            for d in discs.iter().filter(|d| d.enabled && d.found) {
                match self.get_cached_probe(&d.id) {
                    Some(p) if p.ok || p.state == agents::ProbeState::Ready => return Some(true),
                    Some(_) => {}
                    None => all_known = false,
                }
            }
            return if all_known { Some(false) } else { None };
        }
        None
    }

    pub async fn agent_probe(&self, id: &str) -> Result<agents::AgentProbe> {
        self.agent_probe_with_progress(id, false, |_| {}).await
    }

    pub async fn agent_probe_with_progress<F>(
        &self,
        id: &str,
        force_relax: bool,
        on_stage: F,
    ) -> Result<agents::AgentProbe>
    where
        F: FnMut(agents::acp::ProbeStageProgress) + Send,
    {
        let cfg = agents::resolve_config(&lock(&self.store), id)
            .ok_or_else(|| EngineError::Invalid(format!("未找到 Agent：{id}")))?;
        let timeouts = self.settings().acp_timeouts();
        let data_dir = self.data_dir();
        let probe = agents::probe_agent_with_options(&cfg, timeouts, force_relax, Some(&data_dir), on_stage).await;
        if cfg.driver == DriverKind::Acp {
            self.persist_acp_startup_history();
        }
        self.record_probe_cache(probe.clone());
        Ok(probe)
    }

    /// 检查本机已安装 Agent（或指定单个 Agent）的本机版本、上游最新版本与可升级状态。
    pub async fn agents_check_versions(&self, agent_id: Option<&str>) -> Result<Vec<agents::version::AgentVersionInfo>> {
        if let Some(raw) = agent_id.map(str::trim).filter(|s| !s.is_empty()) {
            let key = raw.to_lowercase();
            let cfg = agents::resolve_config(&lock(&self.store), &key)
                .ok_or_else(|| EngineError::Invalid(format!("未找到 Agent：{raw}")))?;
            return Ok(vec![agents::version::check_one(&cfg).await]);
        }
        let configs = self.agents_list();
        Ok(agents::version::check_all_installed(configs).await)
    }

    async fn has_active_turns_for_agent(&self, agent_id: &str) -> bool {
        if agent_id == DEFAULT_ENGINE {
            let rt = lock(&self.rt);
            if rt.threads.values().any(|t| t.active.is_some() || t.pending_turn.is_some())
                || !rt.qa_threads.is_empty()
                || rt.approvals.values().any(|a| matches!(a.backend, ApprovalBackend::Codex))
            {
                return true;
            }
        }
        let active_task_ids: Vec<String> = {
            let rt = lock(&self.rt);
            rt.active_tasks
                .iter()
                .chain(rt.dispatching_tasks.iter())
                .cloned()
                .collect()
        };
        if !active_task_ids.is_empty() {
            let st = lock(&self.store);
            for tid in active_task_ids {
                if let Ok(detail) = st.task_detail(&tid)
                    && detail.sessions.last().is_some_and(|s| s.engine == agent_id)
                {
                    return true;
                }
            }
        }
        let acp_list: Vec<Arc<AcpSessionHandle>> = {
            let guard = self.acp_sessions.lock().await;
            guard.values().filter(|h| h.agent_id == agent_id).cloned().collect()
        };
        acp_list.iter().any(|h| lock(&h.active_turn).is_some())
    }

    /// 停止该 Agent 的空闲常驻子进程：避免 Windows 占用可执行文件，并让下次派活加载新版本与新代理。
    async fn stop_idle_agent(&self, cfg: &AgentConfig) {
        if cfg.driver == agents::DriverKind::CodexAppServer {
            if let Some(srv) = self.server.lock().await.take() {
                srv.shutdown().await;
            }
            *lock(&self.server_mcp_fp) = None;
            lock(&self.rt).threads.clear();
        } else if cfg.driver == agents::DriverKind::Acp {
            let to_close: Vec<Arc<AcpSessionHandle>> = {
                let mut map = self.acp_sessions.lock().await;
                let keys: Vec<String> = map
                    .iter()
                    .filter(|(_, h)| h.agent_id == cfg.id)
                    .map(|(k, _)| k.clone())
                    .collect();
                keys.into_iter().filter_map(|k| map.remove(&k)).collect()
            };
            for h in to_close {
                h.client.shutdown().await;
            }
        }
    }

    fn lock_agent_setup(&self, key: &str, name: &str) -> Result<AgentUpgradeGuard> {
        if !lock(&self.upgrading_agents).insert(key.to_string()) {
            return Err(EngineError::Invalid(format!("{name} 正在安装或升级，请稍候")));
        }
        Ok(AgentUpgradeGuard { set: self.upgrading_agents.clone(), agent_id: key.to_string() })
    }

    /// 应用内安装内置 Agent，并刷新发现结果。
    pub async fn agent_install(&self, id: &str) -> Result<agents::version::AgentUpgradeResult> {
        let key = id.trim().to_lowercase();
        let spec = agents::builtin_spec(&key).ok_or_else(|| EngineError::Invalid(format!("未找到 Agent：{id}")))?;
        let cfg = agents::resolve_config(&lock(&self.store), &key).unwrap_or_else(|| AgentConfig::from_builtin(spec, false));
        let _guard = self.lock_agent_setup(&key, &cfg.name)?;
        let res = agents::version::install_agent(&cfg).await.map_err(EngineError::Invalid)?;
        lock(&self.models).remove(&key);
        lock(&self.probe_cache).remove(&key);
        self.agents_scan_cached(true).await;
        Ok(res)
    }

    /// 空闲时升级：无运行回合时立即执行，否则等到空闲后自动升级并通知。返回是否进入等待。
    pub async fn agent_upgrade_when_idle(self: &Arc<Self>, id: &str) -> Result<bool> {
        let key = id.trim().to_lowercase();
        let cfg = agents::resolve_config(&lock(&self.store), &key)
            .ok_or_else(|| EngineError::Invalid(format!("未找到 Agent：{id}")))?;
        let waiting = self.has_active_turns_for_agent(&key).await;
        if !lock(&self.queued_upgrades).insert(key.clone()) {
            return Ok(true);
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(eng) = weak.upgrade() else { return };
                if !lock(&eng.queued_upgrades).contains(&key) {
                    return;
                }
                if !eng.has_active_turns_for_agent(&key).await {
                    let result = eng.agent_upgrade(&key).await;
                    lock(&eng.queued_upgrades).remove(&key);
                    let (title, body, level) = match result {
                        Ok(r) if r.ok => (
                            format!("{} 升级完成", cfg.name),
                            r.after_version.map(|v| format!("当前版本 {v}")).unwrap_or_default(),
                            "success",
                        ),
                        Ok(r) => (format!("{} 升级失败", cfg.name), r.error.unwrap_or_default(), "warn"),
                        Err(e) => (format!("{} 升级失败", cfg.name), e.to_string(), "warn"),
                    };
                    eng.emit(EngineEvent::notify("", title, body, level));
                    return;
                }
                drop(eng);
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
        Ok(waiting)
    }

    /// 等待空闲升级的 Agent。
    pub fn queued_agent_upgrades(&self) -> Vec<String> {
        lock(&self.queued_upgrades).iter().cloned().collect()
    }

    pub fn cancel_queued_upgrade(&self, id: &str) -> bool {
        lock(&self.queued_upgrades).remove(&id.trim().to_lowercase())
    }

    /// 保存单 Agent 代理；空闲进程立即重启，运行中的回合结束后生效。
    pub async fn agent_proxy_save(
        &self,
        id: &str,
        proxy: agents::proxy::AgentProxy,
        password: Option<&str>,
    ) -> Result<agents::proxy::AgentProxy> {
        let key = id.trim().to_lowercase();
        let saved = agents::proxy::save(&mut lock(&self.store), &key, proxy, password).map_err(EngineError::Invalid)?;
        lock(&self.models).remove(&key);
        lock(&self.probe_cache).remove(&key);
        let cfg = agents::resolve_config(&lock(&self.store), &key);
        if let Some(cfg) = cfg
            && !self.has_active_turns_for_agent(&key).await
        {
            self.stop_idle_agent(&cfg).await;
        }
        Ok(saved)
    }

    /// 一键升级指定 Agent CLI：校验并发锁与活跃回合，停止该 Agent 空闲常驻进程后执行升级并重读版本。
    pub async fn agent_upgrade(&self, id: &str) -> Result<agents::version::AgentUpgradeResult> {
        let key = id.trim().to_lowercase();
        let cfg = agents::resolve_config(&lock(&self.store), &key)
            .ok_or_else(|| EngineError::Invalid(format!("未找到 Agent：{id}")))?;

        let _guard = self.lock_agent_setup(&key, &cfg.name)?;

        if self.has_active_turns_for_agent(&key).await {
            return Err(EngineError::Invalid(format!(
                "{} 当前有正在运行或等待审批的任务，请等待结束或停止后再升级",
                cfg.name
            )));
        }

        self.stop_idle_agent(&cfg).await;

        let res = agents::version::upgrade_agent(&cfg).await.map_err(EngineError::Invalid)?;
        lock(&self.models).remove(&key);
        lock(&self.probe_cache).remove(&key);
        Ok(res)
    }

    // ------------------------------------------------------------ 任务入口

    /// 新建任务并派发首轮（不再提供默认 codex 回退；调用方必须显式指定已就绪的 Agent）。
    pub async fn create_task(self: &Arc<Self>, input: NewTask, first: impl Into<DispatchInput>) -> Result<TaskDetail> {
        let mut first: DispatchInput = first.into();
        if first.text.trim().is_empty() {
            return Err(EngineError::Invalid("请输入任务内容".into()));
        }
        let mut input = input;
        if input.title.as_deref().is_none_or(|t| t.trim().is_empty()) {
            input.title = None;
        }
        let chosen_agent = input
            .engine
            .as_deref()
            .or(first.agent.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase)
            .ok_or_else(|| {
                EngineError::Invalid("尚未选择执行 Agent，请先在「设置 → Agent」启用并登录至少一个已就绪的 Agent 后再派活".into())
            })?;
        input.engine = Some(chosen_agent.clone());
        let acceptance = first.acceptance.take();
        if acceptance.is_some() {
            self.acceptance_check_new(&input)?;
        }
        if let Some(bot) = chosen_agent.strip_prefix("bot:") {
            if input.scratch || !first.attachments.is_empty() { return Err(EngineError::Invalid("Bot 仅接受项目文本任务".into())); }
            let (id, turn) = {
                let mut db = lock(&self.store);
                let map_bot_err = |err: StoreError| match err {
                    StoreError::Invalid(msg) => EngineError::Invalid(msg),
                    other => other.into(),
                };
                db.bot_grant(bot, input.project_id.as_deref().unwrap_or_default(), false)
                    .map_err(map_bot_err)?;
                input.title.get_or_insert_with(|| auto_title(&first.text));
                let id = db.create_task(&input)?.task.id;
                let turn = match db.bot_dispatch(&id, bot, &first.text, first.model.as_deref(), false, first.read_only) {
                    Ok(turn) => {
                        crate::bot_gateway::notify_inbox();
                        turn
                    }
                    Err(err) => { let _ = db.delete_task(&id); return Err(map_bot_err(err)); }
                };
                (id, turn)
            };
            self.emit_bot_turn(&turn.id);
            return Ok(lock(&self.store).task_detail(&id)?);
        }
        first.agent = Some(chosen_agent);

        let detail = lock(&self.store).create_task(&input)?;
        let task_id = detail.task.id.clone();
        if input.title.is_none() {
            let _ = lock(&self.store).rename_task(&task_id, &auto_title(&first.text), TitleSource::Auto);
        }
        let session = detail.sessions.last().cloned().ok_or_else(|| EngineError::Invalid("会话创建失败".into()))?;
        if let Some(opts) = &acceptance {
            self.acceptance_enable(&task_id, first.text.trim())?;
            self.acceptance_carry(&task_id, &opts.carry)?;
            self.acceptance_draft(&task_id, first.text.trim(), opts.criteria.clone(), false);
        }
        self.emit_task(&task_id);
        self.emit_progress(&task_id, "workspace", "正在准备工作区与分支…", first.model.as_deref(), first.effort.as_deref());
        self.arm_prep_watchdog(&task_id, &session.id);
        let prep_rx = self.arm_prep_cancel(&task_id);
        let engine_prep = self.clone();
        let task_for_prep = detail.task.clone();
        let session_for_prep = session.clone();
        let base_ref_owned = input.base_ref.clone();
        let prep_fut = tokio::task::spawn_blocking(move || {
            engine_prep.prepare_workspace(&task_for_prep, &session_for_prep, base_ref_owned.as_deref())
        });
        let prep_res = tokio::select! {
            r = prep_fut => Some(r.map_err(|e| EngineError::Invalid(format!("准备工作区线程异常：{e}")))?),
            _ = prep_rx => None,
        };
        self.clear_prep_cancel(&task_id);
        if prep_res.is_none() || lock(&self.rt).interrupt_requested.remove(&task_id) {
            self.mark_task_stopped_preserving_workspace(&task_id, &session.id);
            return Ok(lock(&self.store).task_detail(&task_id)?);
        }
        if let Some(Err(e)) = prep_res {
            self.clear_prep_watchdog(&task_id);
            if let Some(base) = input.base_ref.as_deref().filter(|b| !b.trim().is_empty()) {
                let _ = lock(&self.store).meta_set(&prep_base_key(&task_id), Some(base));
            }
            self.record_workspace_failure(&task_id, &session.id, TurnIntent::Start, &first.text, &e);
            return Err(e);
        }
        self.emit_task(&task_id);
        if acceptance.is_some() {
            self.acceptance_mark_base(&task_id).await;
        }
        self.dispatch_first(&task_id, &session.id, first).await?;
        Ok(lock(&self.store).task_detail(&task_id)?)
    }

    /// 派发首轮；启动阶段就失败时落一条失败回合，任务不会停在「准备中」。
    pub(crate) async fn dispatch_first(self: &Arc<Self>, task_id: &str, session_id: &str, first: DispatchInput) -> Result<()> {
        if let Err(e) = self
            .dispatch(task_id, DispatchInput { intent: Some("start".into()), ..first })
            .await
        {
            // 若在启动/建线程阶段失败（尚未创建任何回合），落盘失败回合并将任务收敛为待处理，
            // 彻底避免 0 回合任务永久停留在 active + agent_boot 无限计时。
            let should_settle = lock(&self.store)
                .task_detail(task_id)
                .ok()
                .is_some_and(|d| d.turns.is_empty() && d.task.status == TaskStatus::Active);
            if should_settle {
                let err_text = e.to_string();
                let fail_prompt = {
                    let s = lock(&self.store);
                    let t = text_for_fail_turn(&s, task_id);
                    if t.is_empty() { "启动任务".to_string() } else { t }
                };
                let started = lock(&self.store).start_turn(session_id, TurnIntent::Start, &fail_prompt);
                if let Ok(turn) = started {
                    let _ = self.finish_turn(
                        task_id,
                        session_id,
                        &turn.id,
                        TurnStatus::Failed,
                        Some(("boot_failed", &err_text)),
                    );
                } else {
                    let _ = lock(&self.store).set_task_status(task_id, TaskStatus::Attention);
                    self.emit_task(task_id);
                }
            }
            return Err(e);
        }
        Ok(())
    }

    /// 工作区准备失败时落一条带原因的失败回合：提示消失后仍能看到原因，并可在原任务内重试。
    fn record_workspace_failure(&self, task_id: &str, session_id: &str, intent: TurnIntent, prompt: &str, e: &EngineError) {
        let started = lock(&self.store).start_turn(session_id, intent, prompt);
        let saved = started.map_err(EngineError::from).and_then(|turn| {
            self.finish_turn(task_id, session_id, &turn.id, TurnStatus::Failed, Some(("workspace_failed", &format!("准备工作区失败：{e}"))))
        });
        if saved.is_err() {
            let _ = lock(&self.store).set_task_status(task_id, TaskStatus::Attention);
            self.emit_task(task_id);
        }
    }

    /// 首次准备失败或被中途停止的任务还没有工作目录，再次派活时重新准备。
    async fn prepare_workspace_if_missing(self: &Arc<Self>, task: &Task, session: &Session, prompt: &str) -> Result<()> {
        if session.cwd.as_deref().is_some_and(|c| !c.trim().is_empty()) {
            return Ok(());
        }
        self.emit_progress(&task.id, "workspace", "正在重新准备工作区与分支…", None, None);
        let key = prep_base_key(&task.id);
        let base = lock(&self.store).meta_get(&key).ok().flatten();
        let (me, t, s) = (self.clone(), task.clone(), session.clone());
        let res = tokio::task::spawn_blocking(move || me.prepare_workspace(&t, &s, base.as_deref()))
            .await
            .map_err(|e| EngineError::Invalid(format!("准备工作区线程异常：{e}")))?;
        if let Err(e) = res {
            self.record_workspace_failure(&task.id, &session.id, TurnIntent::FollowUp, prompt, &e);
            return Err(e);
        }
        let _ = lock(&self.store).meta_set(&key, None);
        Ok(())
    }

    fn arm_prep_cancel(&self, task_id: &str) -> tokio::sync::oneshot::Receiver<()> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        lock(&self.rt).prep_cancels.insert(task_id.to_string(), tx);
        rx
    }

    fn clear_prep_cancel(&self, task_id: &str) {
        lock(&self.rt).prep_cancels.remove(task_id);
    }

    pub(crate) fn arm_prep_watchdog(self: &Arc<Self>, task_id: &str, session_id: &str) {
        let secs = std::env::var("DEVPULSE_PREP_TIMEOUT_SECS")
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|s| s.clamp(10, 600))
            .unwrap_or(180);
        self.arm_prep_watchdog_with_timeout(task_id, session_id, Duration::from_secs(secs));
    }

    pub(crate) fn arm_prep_watchdog_with_timeout(
        self: &Arc<Self>,
        task_id: &str,
        session_id: &str,
        timeout: Duration,
    ) {
        let eng = self.clone();
        let tid_task = task_id.to_string();
        let tid_sess = session_id.to_string();
        let handle = tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            let should_abort = {
                let mut rt = lock(&eng.rt);
                if rt.stopping_since.contains_key(&tid_task) {
                    rt.prep_watchdogs.remove(&tid_task);
                    false
                } else {
                    rt.prep_watchdogs.remove(&tid_task).is_some()
                }
            };
            if !should_abort {
                return;
            }
            let prep_tx = lock(&eng.rt).prep_cancels.remove(&tid_task);
            if let Some(tx) = prep_tx {
                let _ = tx.send(());
            }
            let detail_opt = lock(&eng.store).task_detail(&tid_task).ok();
            let Some(detail) = detail_opt else {
                return;
            };
            if detail.task.status != TaskStatus::Active {
                return;
            }
            let secs = timeout.as_secs().max(1);
            let msg = format!(
                "任务在准备/启动阶段连续 {secs} 秒无响应，看门狗已自动中止并结算，请检查工作区、网络或 Agent 状态后重试。"
            );
            if let Some(open_turn) = detail
                .turns
                .iter()
                .rev()
                .find(|t| matches!(t.status, TurnStatus::Queued | TurnStatus::Running | TurnStatus::WaitingInput))
            {
                // 若已进入回合看门狗则交由回合静默看门狗处理
                if lock(&eng.rt).turn_guards.contains_key(&open_turn.id) {
                    return;
                }
                eng.jobs.settle_session(&tid_sess);
                let _ = eng.finish_turn(
                    &tid_task,
                    &tid_sess,
                    &open_turn.id,
                    TurnStatus::Failed,
                    Some(("prep_timeout", &msg)),
                );
            } else if detail.turns.is_empty() {
                let prompt = {
                    let s = lock(&eng.store);
                    let t = text_for_fail_turn(&s, &tid_task);
                    if t.is_empty() { "启动任务".to_string() } else { t }
                };
                let started = lock(&eng.store).start_turn(&tid_sess, TurnIntent::Start, &prompt);
                if let Ok(turn) = started {
                    let _ = eng.finish_turn(
                        &tid_task,
                        &tid_sess,
                        &turn.id,
                        TurnStatus::Failed,
                        Some(("prep_timeout", &msg)),
                    );
                } else {
                    let _ = lock(&eng.store).set_session_status(&tid_sess, SessionStatus::Idle);
                    let _ = lock(&eng.store).set_task_status(&tid_task, TaskStatus::Attention);
                    eng.emit_task(&tid_task);
                }
            }
        });
        let mut rt = lock(&self.rt);
        if let Some(old) = rt.prep_watchdogs.insert(task_id.to_string(), handle) {
            old.abort();
        }
    }

    fn clear_prep_watchdog(&self, task_id: &str) {
        if let Some(h) = lock(&self.rt).prep_watchdogs.remove(task_id) {
            h.abort();
        }
    }

    /// 在尚未进入正式回合（或准备阶段被用户终止）时，将任务原子收敛为 `Stopped`（绝不误标完成），保留工作区与已有日志。
    fn mark_task_stopped_preserving_workspace(&self, task_id: &str, session_id: &str) {
        let frozen_at = {
            let mut rt = lock(&self.rt);
            rt.interrupt_requested.remove(task_id);
            rt.live_progress.remove(task_id);
            rt.live_plan.remove(task_id);
            if let Some(h) = rt.prep_watchdogs.remove(task_id) {
                h.abort();
            }
            if let Some(h) = rt.stop_watchdogs.remove(task_id) {
                h.abort();
            }
            rt.stopping_since.remove(task_id).unwrap_or_else(devpulse_core::ids::now_ms)
        };
        self.jobs.settle_session(session_id);
        let settled = lock(&self.store).converge_task_stopped(
            task_id,
            Some(frozen_at),
            Some(("user_stopped", "用户已在准备阶段停止任务")),
        );
        match settled {
            Ok((task, sessions, turns)) => {
                self.task_exit_notify.notify_waiters();
                for turn in turns {
                    self.emit(EngineEvent::TurnUpdated { task_id: task_id.to_string(), turn });
                }
                for session in sessions {
                    self.emit(EngineEvent::SessionUpdated { task_id: task_id.to_string(), session });
                }
                self.emit(EngineEvent::TaskUpdated { task });
            }
            Err(_) => {
                if let Ok(s) = lock(&self.store).set_session_status(session_id, SessionStatus::Idle) {
                    self.emit(EngineEvent::SessionUpdated { task_id: task_id.to_string(), session: s });
                }
                let _ = lock(&self.store).set_task_status(task_id, TaskStatus::Stopped);
                self.emit_task(task_id);
            }
        }
        self.race_lane_settled(task_id);
        self.relay_turn_settled(task_id, None, TurnStatus::Interrupted, None);
    }

    /// 只读分析完成后是否停下等用户点「开始执行」：仅飞书提单需要，其他只读任务完成即结束。
    fn needs_exec_confirm(&self, task_id: &str) -> bool {
        lock(&self.store).is_feishu_task(task_id)
    }

    fn read_only_notice(&self, task_id: &str) -> Value {
        let text = if self.needs_exec_confirm(task_id) {
            "只读分析阶段（禁止修改文件；确认后点击「开始执行」再改代码）"
        } else {
            "只读模式（禁止修改文件，完成后自动结束）"
        };
        json!({"type": "phase", "phase": "analysis", "read_only": true, "text": text})
    }

    /// 只读阶段说明；接力棒有自己的收尾约定，不提示「开始执行」。
    fn read_only_phase_prompt(&self, task_id: &str) -> String {
        if self.relay_open(task_id) {
            return format!("{}{}\n</devpulse-phase>", guardrail::PHASE_PROMPT_TAG, crate::relay::READ_ONLY_PHASE);
        }
        guardrail::format_read_only_phase_prompt(self.needs_exec_confirm(task_id))
    }

    /// 读取指定活跃任务的实时进度快照（包含最新模型与推理强度）；非活跃任务返回 `None`。
    pub fn live_progress_of(&self, task_id: &str) -> Option<TaskLiveProgress> {
        lock(&self.rt).live_progress.get(task_id).cloned()
    }

    /// 读取指定活跃任务的实时进度清单快照；非活跃任务或尚未上报计划时返回 `None`。
    pub fn live_plan_of(&self, task_id: &str) -> Option<Value> {
        lock(&self.rt).live_plan.get(task_id).cloned()
    }

    fn emit_plan(&self, task_id: &str, turn_id: &str, plan: Value) {
        lock(&self.rt).live_plan.insert(task_id.to_string(), plan.clone());
        self.emit(EngineEvent::PlanUpdated {
            task_id: task_id.to_string(),
            turn_id: turn_id.to_string(),
            plan,
        });
    }

    fn emit_progress(
        &self,
        task_id: &str,
        stage: &str,
        label: impl Into<String>,
        model: Option<&str>,
        effort: Option<&str>,
    ) {
        let label = label.into();
        let now = devpulse_core::ids::now_ms();
        let clean_model = model.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let clean_effort = effort.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let snapshot = {
            let mut rt = lock(&self.rt);
            if stage != "stopping" && rt.stopping_since.contains_key(task_id) {
                return;
            }
            let frozen_at = if stage == "stopping" {
                rt.stopping_since.get(task_id).copied().or(Some(now))
            } else {
                None
            };
            let prev = rt.live_progress.get(task_id);
            let merged_model = clean_model.or_else(|| prev.and_then(|p| p.model.clone()));
            let merged_effort = clean_effort
                .or_else(|| prev.and_then(|p| p.effort.clone()))
                .or_else(|| merged_model.as_deref().and_then(infer_effort_from_model));
            let started_at = prev.map(|p| p.started_at).unwrap_or(now);
            let snap = TaskLiveProgress {
                stage: stage.to_string(),
                label: label.clone(),
                model: merged_model,
                effort: merged_effort,
                started_at,
                last_activity_at: frozen_at.unwrap_or(now),
                frozen_at,
            };
            rt.live_progress.insert(task_id.to_string(), snap.clone());
            snap
        };
        self.emit(EngineEvent::TaskProgress {
            task_id: task_id.to_string(),
            stage: snapshot.stage,
            label: snapshot.label,
            model: snapshot.model,
            effort: snapshot.effort,
            started_at: now,
            frozen_at: snapshot.frozen_at,
        });
    }

    /// 预检指定本地仓库目录在本机当前执行区下是否支持建立隔离工作区（git worktree）。
    pub fn preflight_worktree(&self, repo_root: &Path) -> WorktreePreflight {
        let exec_root = match self.new_exec_dir() {
            Ok(d) => d.join("worktrees"),
            Err(e) => {
                let branch = git::current_branch(repo_root);
                let (protected_branch, branch_protection_notice) =
                    git::format_branch_protection_notice(branch.as_deref());
                let detail = format!("执行区目录不可用：{e}");
                return WorktreePreflight {
                    supported: false,
                    recommended_mode: WorkspaceMode::InPlace,
                    reason: Some(detail.clone()),
                    raw_error: Some(e.to_string()),
                    suggestions: vec![
                        "检查移动盘/磁盘连接，或在「设置 → 存储」更换可用的执行区目录后点击「重新检测」".into(),
                    ],
                    checks: vec![WorktreePreflightCheck {
                        id: "permissions".into(),
                        label: "路径读写权限".into(),
                        ok: false,
                        detail,
                        raw_error: Some(e.to_string()),
                    }],
                    current_branch: branch,
                    protected_branch,
                    branch_protection_notice: Some(branch_protection_notice),
                    checked_at: devpulse_core::ids::now_ms(),
                };
            }
        };
        git::preflight_worktree(repo_root, &exec_root)
    }

    /// 重新检测已绑定本机目录项目的独立工作区可用性，并刷新其默认工作方式与预检报告。
    pub fn recheck_project_worktree(&self, project_id: &str) -> Result<ProjectView> {
        let proj = lock(&self.store).get_project(project_id)?;
        let Some(lp) = proj.local_path.filter(|s| !s.trim().is_empty()) else {
            return Err(EngineError::Invalid("该项目尚未绑定本地代码目录".into()));
        };
        let root = PathBuf::from(&lp);
        let preflight = self.preflight_worktree(&root);
        let updated = lock(&self.store).set_project_worktree_preflight(project_id, &preflight)?;
        Ok(updated)
    }

    fn pending_fallback_notice_key(session_id: &str) -> String {
        format!("pending_workspace_fallback_notice:{session_id}")
    }

    /// 在首轮/新回合启动时把待落盘的工作区自动降级说明写入步骤流（`ItemKind::Notice`），确保用户不遗漏。
    fn emit_pending_workspace_fallback_notice(&self, task_id: &str, session_id: &str, turn_id: &str) {
        let key = Self::pending_fallback_notice_key(session_id);
        let pending = lock(&self.store).meta_get(&key).ok().flatten().is_some();
        if !pending {
            return;
        }
        let _ = lock(&self.store).meta_set(&key, None);
        let Some(fb) = lock(&self.store).get_session_workspace_fallback(session_id).ok().flatten() else {
            return;
        };
        let text = format!(
            "当前任务已自动降级为「直接改原项目目录」模式：{}。{}",
            fb.reason, fb.branch_protection_notice
        );
        if let Ok(Some(it)) = lock(&self.store).append_item(
            turn_id,
            ItemKind::Notice,
            None,
            &json!({
                "type": "workspace_fallback",
                "source": fb.source,
                "reason": fb.reason,
                "raw_error": fb.raw_error,
                "branch": fb.branch,
                "protected_branch": fb.protected_branch,
                "branch_protection_notice": fb.branch_protection_notice,
                "text": text,
            }),
        ) {
            self.emit(EngineEvent::ItemAppended {
                task_id: task_id.to_string(),
                item: it,
            });
        }
    }

    /// 当会话直接在原项目目录运行（含自动降级）时，在动态上下文中补强分支保护红线提醒。
    fn with_workspace_guard_context(
        &self,
        session: &Session,
        include_guard: bool,
        dynamic: Option<String>,
    ) -> Option<String> {
        if !include_guard || session.workspace_mode != WorkspaceMode::InPlace {
            return dynamic;
        }
        let fb = lock(&self.store)
            .get_session_workspace_fallback(&session.id)
            .ok()
            .flatten();
        let (protected, notice) = match fb.as_ref() {
            Some(f) => (f.protected_branch, f.branch_protection_notice.clone()),
            None => git::format_branch_protection_notice(session.branch.as_deref()),
        };
        let branch_label = session
            .branch
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("当前工作目录（无分支）");
        let fallback_line = match fb.as_ref() {
            Some(f) => format!("- 降级原因：{}\n", f.reason),
            None => String::new(),
        };
        let extra = if protected {
            "- 当前为受保护主干/发布分支，修改必须严格聚焦当前任务，严禁顺手格式化无关文件或擅自切分支/提交推送。\n"
        } else {
            ""
        };
        let guard = format!(
            "## 原项目目录修改与分支保护约束（强制）\n\
             - 当前会话直接运行在原项目目录（非隔离 worktree），所在分支：{branch_label}。\n\
             {fallback_line}\
             - {notice}\n\
             {extra}\
             - 严禁执行 `git checkout`/`git switch`/`git merge`/`git reset --hard`/`git clean -fd`/`git push`，不得覆盖或丢弃用户工作区已有未提交改动。"
        );
        match dynamic {
            Some(d) if !d.trim().is_empty() => Some(format!("{guard}\n\n{d}")),
            _ => Some(guard),
        }
    }

    fn summarize_runtime_worktree_error(raw: &str) -> String {
        let low = raw.to_ascii_lowercase();
        if low.contains(".lock") || low.contains("unable to create") && low.contains("file exists") {
            "检测到仓库锁文件冲突".into()
        } else if low.contains("permission denied") || low.contains("access is denied") || low.contains("read-only file system") {
            "目录权限不足或只读".into()
        } else if low.contains("no space left") || low.contains("not enough space") || low.contains("disk full") {
            "磁盘空间不足".into()
        } else if low.contains("dubious ownership") {
            "Git 安全目录策略拦截（dubious ownership）".into()
        } else if low.contains("unborn") || low.contains("invalid reference: head") || low.contains("没有任何提交") {
            "仓库尚无初始提交".into()
        } else if low.contains("already checked out") {
            "目标分支已被其他工作区检出".into()
        } else {
            raw.lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(|l| l.chars().take(120).collect::<String>())
                .unwrap_or_else(|| "git worktree add 执行失败".into())
        }
    }

    pub(crate) fn prepare_workspace(&self, task: &Task, session: &Session, base_ref: Option<&str>) -> Result<()> {
        let short: String = task.id.chars().rev().take(8).collect::<String>().chars().rev().collect();
        let mut fallback_info: Option<WorkspaceFallbackInfo> = None;
        let mut actual_mode = session.workspace_mode;
        let remote = lock(&self.store).bot_remote(&task.id)?.is_some();
        if remote && actual_mode != WorkspaceMode::Worktree { return Err(EngineError::Invalid("远程派活必须使用独立工作区".into())); }
        let mut notify_fallback = false;

        let (cwd, branch, base) = match session.workspace_mode {
            WorkspaceMode::ScratchDir => {
                let dir = self.new_exec_dir()?.join("scratch").join(&task.id);
                std::fs::create_dir_all(devpulse_core::store::prepare_long_fs_path(&dir))
                    .map_err(|e| EngineError::Invalid(format!("创建临时目录失败：{e}")))?;
                // 初始化为 git 仓库，便于 Diff 审阅
                let _ = git::run(&dir, &["init", "-q"]);
                let _ = git::run(&dir, &["-c", "user.name=DevPulse", "-c", "user.email=devpulse@localhost", "commit", "-q", "--allow-empty", "-m", "scratch"]);
                let base = git::head_commit(&dir);
                (dir, None, base)
            }
            WorkspaceMode::EmptyDir => {
                let dir = self.new_exec_dir()?.join("workspaces").join(&task.id);
                std::fs::create_dir_all(devpulse_core::store::prepare_long_fs_path(&dir))
                    .map_err(|e| EngineError::Invalid(format!("创建空工作区失败：{e}")))?;
                (dir, None, None)
            }
            mode => {
                let pid = task.project_id.as_deref().ok_or_else(|| EngineError::Invalid("任务未关联项目".into()))?;
                let proj = lock(&self.store).get_project(pid)?;
                if let Some(lp) = proj.local_path.filter(|s| !s.trim().is_empty()) {
                    let root = PathBuf::from(lp);
                    if !devpulse_core::store::prepare_long_fs_path(&root).is_dir() {
                        return Err(EngineError::Invalid(format!("项目目录不存在：{}", root.display())));
                    }
                    if mode == WorkspaceMode::InPlace {
                        let cur_branch = git::current_branch(&root);
                        let base = git::head_commit(&root);
                        // 若因绑定目录预检已将默认模式降级为直接改原目录，为本会话保留降级说明与分支保护提示
                        if proj.default_workspace_mode == Some(WorkspaceMode::InPlace)
                            && let Some(pf) = proj.worktree_preflight.as_ref().filter(|p| !p.supported)
                        {
                            let (protected_branch, branch_protection_notice) =
                                git::format_branch_protection_notice(cur_branch.as_deref());
                            fallback_info = Some(WorkspaceFallbackInfo {
                                source: "bind_preflight".into(),
                                reason: pf
                                    .reason
                                    .clone()
                                    .unwrap_or_else(|| "绑定目录预检未通过，默认直接修改原项目目录".into()),
                                raw_error: pf.raw_error.clone(),
                                branch: cur_branch.clone(),
                                protected_branch,
                                branch_protection_notice,
                                occurred_at: devpulse_core::ids::now_ms(),
                            });
                        }
                        (root, cur_branch, base)
                    } else {
                        // 建任务兜底复检：先做 4 项预检，不通过则自动降级为直接改原项目目录（绝不静默、不直接失败）
                        let preflight = self.preflight_worktree(&root);
                        if !preflight.supported {
                            if remote { return Err(EngineError::Invalid("远程派活无法创建独立工作区".into())); }
                            let _ = lock(&self.store).set_project_worktree_preflight(pid, &preflight);
                            actual_mode = WorkspaceMode::InPlace;
                            notify_fallback = true;
                            let cur_branch = git::current_branch(&root);
                            let base = git::head_commit(&root);
                            let (protected_branch, branch_protection_notice) =
                                git::format_branch_protection_notice(cur_branch.as_deref());
                            fallback_info = Some(WorkspaceFallbackInfo {
                                source: "task_preflight".into(),
                                reason: preflight
                                    .reason
                                    .clone()
                                    .unwrap_or_else(|| "当前仓库暂不支持建立隔离工作区，已自动改为直接修改原项目目录".into()),
                                raw_error: preflight.raw_error.clone(),
                                branch: cur_branch.clone(),
                                protected_branch,
                                branch_protection_notice,
                                occurred_at: devpulse_core::ids::now_ms(),
                            });
                            (root, cur_branch, base)
                        } else {
                            // 预检通过时，若调用方显式指定了不存在的 base_ref，按原契约阻断报错，避免在错基线上静默修改
                            if let Some(target_ref) = base_ref.map(str::trim).filter(|s| !s.is_empty()) {
                                git::valid_ref_name(target_ref)?;
                                if git::run(&root, &["rev-parse", "--verify", &format!("{target_ref}^{{commit}}")]).is_err() {
                                    return Err(git::GitError::Invalid(format!(
                                        "无法定位基准引用 {target_ref}，请先获取远端或改用当前分支"
                                    ))
                                    .into());
                                }
                            }
                            let slug = slugify(&proj.project.name);
                            let dir = build_worktree_dir(&self.new_exec_dir()?.join("worktrees"), &slug, &short);
                            let wt_branch = format!("devpulse/{short}");
                            match git::add_worktree_from(&root, &dir, &wt_branch, base_ref) {
                                Ok(base) => {
                                    if proj.default_workspace_mode == Some(WorkspaceMode::InPlace) {
                                        let _ = lock(&self.store).set_project_worktree_preflight(pid, &preflight);
                                    }
                                    (dir, Some(wt_branch), Some(base))
                                }
                                Err(git_err) => {
                                    if remote { return Err(git_err.into()); }
                                    // 运行期 worktree 创建失败：清理残留空目录并自动降级为直接改原项目目录
                                    let _ = crate::win_longpath::remove_dir_all_long(&dir);
                                    let _ = git::run(&root, &["worktree", "prune"]);
                                    actual_mode = WorkspaceMode::InPlace;
                                    notify_fallback = true;
                                    let cur_branch = git::current_branch(&root);
                                    let base = git::head_commit(&root);
                                    let raw = git_err.to_string();
                                    let summary = Self::summarize_runtime_worktree_error(&raw);
                                    let reason = format!(
                                        "创建隔离工作区失败（{summary}），已自动降级为直接修改原项目目录"
                                    );
                                    let (protected_branch, branch_protection_notice) =
                                        git::format_branch_protection_notice(cur_branch.as_deref());
                                    let mut updated_pf = preflight;
                                    updated_pf.supported = false;
                                    updated_pf.recommended_mode = WorkspaceMode::InPlace;
                                    updated_pf.reason = Some(reason.clone());
                                    updated_pf.raw_error = Some(raw.clone());
                                    updated_pf.checked_at = devpulse_core::ids::now_ms();
                                    let _ = lock(&self.store).set_project_worktree_preflight(pid, &updated_pf);
                                    fallback_info = Some(WorkspaceFallbackInfo {
                                        source: "runtime_fallback".into(),
                                        reason,
                                        raw_error: Some(raw),
                                        branch: cur_branch.clone(),
                                        protected_branch,
                                        branch_protection_notice,
                                        occurred_at: devpulse_core::ids::now_ms(),
                                    });
                                    (root, cur_branch, base)
                                }
                            }
                        }
                    }
                } else {
                    if remote { return Err(EngineError::Invalid("项目尚未检出".into())); }
                    actual_mode = WorkspaceMode::EmptyDir;
                    let dir = self.new_exec_dir()?.join("workspaces").join(&task.id);
                    std::fs::create_dir_all(devpulse_core::store::prepare_long_fs_path(&dir))
                        .map_err(|e| EngineError::Invalid(format!("创建空工作区失败：{e}")))?;
                    (dir, None, None)
                }
            }
        };
        let s = {
            let mut st = lock(&self.store);
            let updated = if actual_mode != session.workspace_mode {
                st.set_session_workspace_with_mode(
                    &session.id,
                    actual_mode,
                    &cwd.to_string_lossy(),
                    branch.as_deref(),
                    base.as_deref(),
                )?
            } else {
                st.set_session_workspace(&session.id, &cwd.to_string_lossy(), branch.as_deref(), base.as_deref())?
            };
            let _ = st.set_session_workspace_fallback(&session.id, fallback_info.as_ref());
            if notify_fallback && fallback_info.is_some() {
                let _ = st.meta_set(&Self::pending_fallback_notice_key(&session.id), Some("1"));
            }
            updated
        };
        self.emit(EngineEvent::SessionUpdated { task_id: task.id.clone(), session: s });
        if notify_fallback && let Some(ref fb) = fallback_info {
            self.emit(EngineEvent::notify(
                task.id.clone(),
                "已自动降级为直接修改原目录",
                format!("{}。{}", fb.reason, fb.branch_protection_notice),
                "warn",
            ));
        }
        Ok(())
    }

    pub fn instructions_for(&self, project_id: Option<&str>) -> String {
        let s = self.settings();
        let mut out = match s.extra_instructions.filter(|x| !x.trim().is_empty()) {
            Some(extra) => format!("{}\n\n## 个人/团队补充规范\n{}", project::BASE_PROMPT, extra),
            None => project::BASE_PROMPT.to_string(),
        };
        if let Some(pid) = project_id
            && let Ok(proj) = lock(&self.store).get_project(pid)
            && proj.local_path.as_deref().is_none_or(|p| p.trim().is_empty())
        {
            out.push_str(&format!(
                "\n\n## 无本地代码仓库协作模式（重要）\n\
                 - 当前关联的团队项目为「{}」，本机未绑定代码仓库，工作目录是本机空工作区（仅存放本次任务附件与你生成的分析/提单草稿），不含项目源码。\n\
                 - 请勿假装读取了本地源码，也不要编造不存在的文件行号或代码修改；请基于本轮附带的团队共享知识库（`@team` / `@hub`）、飞书文档/条目上下文、Apifox 接口摘要以及空工作区中的附件，完成问题粗定位（模块/页面/接口/责任边界）、需求或缺陷梳理、复现步骤整理、提单描述或排查建议。\n\
                 - 如需研发精确定位并改代码，请输出清晰的模块/接口线索与验收要点，方便用户发协作胶囊或转交研发。",
                proj.project.name
            ));
        }
        if let Some(pds_hint) = self.pds.developer_instructions_for(project_id) {
            out.push_str("\n\n");
            out.push_str(&pds_hint);
        }
        if let Some(grafana_hint) = self.grafana.developer_instructions_for(project_id) {
            out.push_str("\n\n");
            out.push_str(&grafana_hint);
        }
        if let Some(custom_hint) = self.connectors.developer_instructions_for(project_id) {
            out.push_str("\n\n");
            out.push_str(&custom_hint);
        }
        out
    }

    /// 拼装稳定的系统/开发者级派活指令（P1：不掺入随模型/Agent 抖动的 `Co-authored-by` 署名块，
    /// 署名提示改为仅在执行阶段附于用户消息尾部，保住跨模型/跨任务的 `developerInstructions` 前缀缓存）。
    pub fn instructions_for_agent(
        &self,
        project_id: Option<&str>,
        _agent_cfg: Option<&AgentConfig>,
        _model: Option<&str>,
    ) -> String {
        let mut out = self.instructions_for(project_id);
        if let Some(cfg)=_agent_cfg {
            let rules=agents::store_install::session_rules(&lock(&self.store),&cfg.id,project_id);
            if !rules.is_empty(){out.push_str("\n\n共享中心用户规则（服从安全要求与当前任务约束）\n");out.push_str(&rules);}
        }
        out
    }

    /// 生成附带于用户消息尾部的 Agent/模型署名提示（仅非只读执行阶段注入，不进 `developerInstructions`）。
    pub fn coauthor_user_tail_hint(
        &self,
        agent_cfg: Option<&AgentConfig>,
        model: Option<&str>,
        read_only: bool,
    ) -> Option<String> {
        if read_only {
            return None;
        }
        let cfg = agent_cfg?;
        let resolved = coauthor::resolve(&lock(&self.store), &cfg.id, model, Some(&cfg.name));
        Some(coauthor::format_coauthor_user_tail_hint(&resolved))
    }

    async fn ensure_kb_mcp_url(&self, task: &Task, session: &Session, agent_cfg: &AgentConfig) -> Option<String> {
        self.ensure_kb_mcp_scoped(task, session, agent_cfg).await.map(|(url, _)| url)
    }

    async fn ensure_kb_mcp_scoped(&self, task: &Task, session: &Session, agent_cfg: &AgentConfig) -> Option<(String, bool)> {
        if task.scratch || self.settings().knowledge_off {
            return None;
        }
        let local_root = if session.workspace_mode == WorkspaceMode::EmptyDir {
            None
        } else {
            session.cwd.as_deref().map(PathBuf::from).filter(|p| p.is_dir())
        };
        let overlays = if let Some(pid) = task.project_id.as_deref() {
            let st = lock(&self.store);
            knowledge::context_for_project(&self.data_dir(), &st, pid, &[])
                .map(|c| c.overlays)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let has_overlays = knowledge::has_effective_remote_overlays(local_root.as_deref(), &overlays);
        if local_root.is_none() && !has_overlays {
            return None;
        }
        let tier = if local_root.is_none() {
            agents::ExplorerTier::RepoFree
        } else {
            agent_cfg.effective_explorer_tier()
        };
        let is_capsule = is_capsule_relay_task(task) || self.relay_needs_diff(&task.id);
        if !should_mount_kb_mcp(tier, local_root.is_some(), has_overlays, is_capsule) {
            return None;
        }
        // Carbon §3.3：Tier-A 纯本地仓仅因胶囊接力挂载 devpulse_kb 且无远端叠加层时，
        // 仅暴露 read_incremental_diff 单工具（Schema 从 ~750 tok 压至 ~240 tok）。
        let diff_only = tier == agents::ExplorerTier::NativeExplorer && local_root.is_some() && !has_overlays && is_capsule;
        let url = self
            .kb_mcp
            .ensure_endpoint_scoped(&task.id, local_root, overlays, diff_only)
            .await?;
        Some((url, diff_only))
    }

    /// 从任务标题或首轮提示词中解析显式声明的提单/胶囊目标环境（未声明返回 None，绝不默认 prod）。
    fn resolve_task_target_env(&self, task: &Task) -> Option<String> {
        if let Some(env) = crate::env_guard::extract_target_env_from_text(&task.title) {
            return Some(env);
        }
        if let Ok(detail) = lock(&self.store).task_detail(&task.id)
            && let Some(first) = detail.turns.first()
            && let Some(env) = crate::env_guard::extract_target_env_from_text(&first.prompt)
        {
            return Some(env);
        }
        None
    }

    /// 确保会话已绑定到一个已加载的引擎线程，返回 thread id。
    async fn ensure_thread(
        self: &Arc<Self>,
        session: &Session,
        agent_cfg: &AgentConfig,
        model_hint: Option<&str>,
        fresh: bool,
        read_only: bool,
    ) -> Result<String> {
        let task = lock(&self.store).get_task(&session.task_id)?;
        let project_id = if task.scratch { None } else { task.project_id.as_deref() };
        let target_env = self.resolve_task_target_env(&task);
        let is_capsule_task = is_capsule_relay_task(&task);
        // 仅对已启用 PDS 的项目在首次派活前做一次快速只读工具探测；未启用项目零探测、零注入。
        self.pds.discover_best_effort(project_id).await;
        let pds_inj = self.pds.prepare_for_project(project_id);
        let desired_pds_fp = pds_inj
            .as_ref()
            .map(|i| format!("{}|env={}", i.fingerprint, target_env.as_deref().unwrap_or("")));
        // 自定义连接器（仅对开启只读模式且未探测过的条目快速探测；未启用项目零探测、零注入）
        self.connectors.discover_best_effort(project_id).await;
        let desired_connectors_fp = self.connectors.combined_fingerprint(project_id, &agent_cfg.id);
        // Grafana/Loki：L2 按需只读检索，绝不预拉取日志，仅在启用时挂载回环 MCP 端点并绑定目标环境
        let grafana_inj = self.grafana.prepare_for_project(project_id);
        let desired_grafana_fp = grafana_inj
            .as_ref()
            .map(|i| format!("{}|env={}|cap={}", i.fingerprint, target_env.as_deref().unwrap_or(""), is_capsule_task));
        let grafana_url = if grafana_inj.is_some() {
            self.grafana
                .ensure_mcp_url_scoped(&task.id, project_id, target_env.as_deref(), is_capsule_task)
                .await
        } else {
            None
        };
        let kb_scoped = self.ensure_kb_mcp_scoped(&task, session, agent_cfg).await;
        let kb_url = kb_scoped.as_ref().map(|(u, _)| u.clone());
        let kb_diff_only = kb_scoped.as_ref().is_some_and(|(_, d)| *d);
        let cwd = session.cwd.clone().ok_or_else(|| EngineError::Invalid("会话工作目录未就绪".into()))?;
        let cwd_path = PathBuf::from(&cwd);
        let parsed_native = self.agent_profile_context(&agent_cfg.id, project_id, Some(&cwd_path), false);
        let scope_ov = self
            .agent_extension_overrides_get()
            .effective_for(&agent_cfg.id, project_id);
        let native_mcps = parsed_native.native_mcps.clone();
        let disabled_skill_paths: Vec<String> = {
            let mut paths: Vec<String> = parsed_native
                .profile
                .skills
                .iter()
                .filter(|s| s.overridden && !s.effective_enabled && !s.raw_path.is_empty())
                .map(|s| s.raw_path.clone())
                .collect();
            paths.sort();
            paths.dedup();
            paths
        };
        let existing_aliases = if fresh {
            BTreeMap::new()
        } else {
            lock(&self.rt)
                .session_mcp_aliases
                .get(&session.id)
                .cloned()
                .unwrap_or_default()
        };

        let task_headers = BTreeMap::from([(crate::mcp_loopback::HEADER_TASK_ID.to_string(), task.id.clone())]);
        let mut dp_specs: Vec<agents::mcp_merge::DevPulseMcpSpec> = Vec::new();
        if let Some(ref inj) = pds_inj {
            if let Some(cfg_val) = self
                .pds
                .thread_config_for_task(&task.id, project_id.unwrap_or_default(), target_env.as_deref(), inj)
                .await
                && let Some(obj) = cfg_val.get("mcp_servers").and_then(Value::as_object)
            {
                let pds_cfg_url = self.pds.load_config().url;
                let pds_tk = {
                    let tk = agents::mcp_merge::normalize_target_key_http(&pds_cfg_url);
                    (!tk.is_empty()).then_some(tk)
                };
                for (k, v) in obj {
                    if let Some(u) = v.get("url").and_then(Value::as_str) {
                        let tools = v.get("enabled_tools").and_then(Value::as_array).map(|arr| {
                            arr.iter().filter_map(Value::as_str).map(str::to_string).collect()
                        });
                        dp_specs.push(agents::mcp_merge::DevPulseMcpSpec {
                            base_name: k.clone(),
                            url: u.to_string(),
                            target_key: pds_tk.clone(),
                            readonly_enforced: true,
                            enabled_tools: tools,
                            headers: task_headers.clone(),
                            startup_timeout_sec: 15,
                            tool_timeout_sec: 30,
                        });
                    }
                }
            } else {
                return Err(EngineError::Invalid("无法启动 PDS 只读连接".into()));
            }
        }
        if let Some(ref url) = kb_url {
            let kb_tools = if kb_diff_only {
                vec!["read_incremental_diff".into()]
            } else {
                vec![
                    "read_incremental_diff".into(),
                    "read_project_doc".into(),
                    "search_project_docs".into(),
                ]
            };
            dp_specs.push(agents::mcp_merge::DevPulseMcpSpec {
                base_name: kb_mcp::KB_MCP_SERVER_NAME.into(),
                url: url.clone(),
                target_key: None,
                readonly_enforced: true,
                enabled_tools: Some(kb_tools),
                headers: task_headers.clone(),
                startup_timeout_sec: 10,
                tool_timeout_sec: 20,
            });
        }
        if let Some(ref url) = grafana_url {
            dp_specs.push(agents::mcp_merge::DevPulseMcpSpec {
                base_name: grafana::GRAFANA_MCP_SERVER_NAME.into(),
                url: url.clone(),
                target_key: None,
                readonly_enforced: true,
                enabled_tools: None,
                headers: task_headers.clone(),
                startup_timeout_sec: 15,
                tool_timeout_sec: 30,
            });
        }
        let mut custom_mounted = self.connectors.mount_for_agent(&task.id, project_id, &agent_cfg.id).await;
        custom_mounted.extend(
            self.plugins
                .mount_mcps_for_project(project_id, target_env.as_deref())
                .await,
        );
        for mc in &custom_mounted {
            dp_specs.push(agents::mcp_merge::DevPulseMcpSpec {
                base_name: mc.server_name.clone(),
                url: mc.url.clone(),
                target_key: mc.target_key.clone(),
                readonly_enforced: mc.readonly_only,
                enabled_tools: mc.enabled_tools.clone(),
                headers: task_headers.clone(),
                startup_timeout_sec: 15,
                tool_timeout_sec: 30,
            });
        }

        let ro_blocked_mcps = if read_only {
            agents::mcp_merge::collect_readonly_blocked_native_mcps(&native_mcps)
        } else {
            Vec::new()
        };
        let mut merged = agents::mcp_merge::merge_mcp_servers(
            &native_mcps,
            dp_specs.clone(),
            read_only,
            true,
            &existing_aliases,
            0,
        );
        // Opus D4：只读阶段默认禁用无 readOnlyHint=true 标记的用户原生 MCP（若无未知/可写 MCP 则不触发线程重载，保住 Prompt Cache）
        for srv in &ro_blocked_mcps {
            merged.disable_native_servers.insert(srv.clone());
        }
        // ARC-03/05：按全局+项目覆盖停用指定原生 MCP（零改写 ~/.codex/config.toml）
        for srv in &scope_ov.disabled_mcps {
            if parsed_native.profile.mcps.iter().any(|m| m.name == *srv) {
                merged.disable_native_servers.insert(srv.clone());
            }
        }
        let desired_env_fp = format!(
            "{}|ro_block={}|ov_mcp={}|ov_sk={}",
            merged.fingerprint,
            ro_blocked_mcps.join(","),
            scope_ov.disabled_mcps.join(","),
            disabled_skill_paths.join(","),
        );

        let server = self.server().await?;
        // TS-02：只读阶段说明移出 developerInstructions，沙箱策略随 turn/start 按回合切换，
        // 因此 read_only 变化不再重建/重开线程，保留 Prompt Cache 前缀。
        if !fresh
            && let Some(tid) = &session.engine_thread_id
            && lock(&self.rt)
                .threads
                .get(tid)
                .is_some_and(|t| {
                    t.pds_fp == desired_pds_fp
                        && t.grafana_fp == desired_grafana_fp
                        && t.connectors_fp == desired_connectors_fp
                        && t.kb_mcp_url == kb_url
                        && t.agent_env_fp == desired_env_fp
                })
        {
            return Ok(tid.clone());
        }
        let settings = self.settings_for_agent(agent_cfg).await;
        let runtime_mode = self.driver_runtime_mode(&task.id);
        let approval_policy = if read_only { "never" } else { runtime_mode.approval() };
        let sandbox_mode = if read_only { "read-only" } else { runtime_mode.sandbox() };
        let explicit = settings.model.as_deref().is_some_and(|m| !m.is_empty());
        let build_codex_params = |plan: &agents::mcp_merge::MergedMcpPlan| -> Value {
            let mut p = json!({
                "cwd": cwd,
                "approvalPolicy": approval_policy,
                "sandbox": sandbox_mode,
                "developerInstructions": self.instructions_for_agent(project_id, Some(agent_cfg), model_hint),
                "serviceName": "devpulse",
                "ephemeral": task.scratch,
            });
            let mcp_servers = plan.to_codex_mcp_servers();
            let mut cfg_obj = serde_json::Map::new();
            if !mcp_servers.is_empty() {
                cfg_obj.insert("mcp_servers".into(), Value::Object(mcp_servers));
            }
            if !disabled_skill_paths.is_empty() {
                let sk_cfg: Vec<Value> = disabled_skill_paths
                    .iter()
                    .map(|p| json!({ "path": p, "enabled": false }))
                    .collect();
                cfg_obj.insert("skills".into(), json!({ "config": sk_cfg }));
            }
            if !cfg_obj.is_empty() {
                p["config"] = Value::Object(cfg_obj);
            }
            if let Some(ref m) = settings.model
                && !m.is_empty()
            {
                p["model"] = json!(m);
            }
            p
        };

        let params = build_codex_params(&merged);
        // 分叉会话首次派活：由 Codex 原生复制来源线程（截至最后一个已结束回合）；失败则新开线程并改为附带文字历史
        let fork_from = if fresh || task.scratch || session.engine_thread_id.is_some() {
            None
        } else {
            lock(&self.store).task_fork_get(&task.id)?.filter(|f| f.pending && f.source_engine == agent_cfg.id)
        };
        let forked = match fork_from {
            Some(mut f) => match (f.source_thread_id.clone(), f.last_engine_turn_id.clone()) {
                (Some(src), Some(last)) => {
                    let mut p = params.clone();
                    p["threadId"] = json!(src);
                    p["lastTurnId"] = json!(last);
                    p["excludeTurns"] = json!(true);
                    let r = server.request("thread/fork", p).await.ok().filter(|r| r.pointer("/thread/id").is_some());
                    if r.is_some() {
                        f.native = true;
                        lock(&self.store).task_fork_set(&task.id, &f)?;
                    }
                    r
                }
                _ => None,
            },
            None => None,
        };
        let resumed = if forked.is_some() {
            forked
        } else if !task.scratch && !fresh && let Some(tid) = &session.engine_thread_id {
            let mut p = params.clone();
            p["threadId"] = json!(tid);
            p["excludeTurns"] = json!(true);
            server.request("thread/resume", p).await.ok()
        } else {
            None
        };
        let thread_start_timeout = Duration::from_secs(
            std::env::var("DEVPULSE_THREAD_START_TIMEOUT_SECS")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .map(|s| s.clamp(5, 120))
                .unwrap_or(45),
        );
        let resp = match resumed {
            Some(r) => r,
            None => match server.request_timeout("thread/start", params, thread_start_timeout).await {
                Ok(r) => r,
                Err(first_err) if agents::mcp_merge::is_codex_mcp_collision_error(&first_err.to_string()) => {
                    // D1 兜底：若 Codex 首次启动仍报 mcp_servers.<name> 字段合并冲突，递增别名重试一次
                    merged = agents::mcp_merge::merge_mcp_servers(
                        &native_mcps,
                        dp_specs,
                        read_only,
                        true,
                        &existing_aliases,
                        1,
                    );
                    for srv in &ro_blocked_mcps {
                        merged.disable_native_servers.insert(srv.clone());
                    }
                    for srv in &scope_ov.disabled_mcps {
                        if parsed_native.profile.mcps.iter().any(|m| m.name == *srv) {
                            merged.disable_native_servers.insert(srv.clone());
                        }
                    }
                    let retry_params = build_codex_params(&merged);
                    server
                        .request_timeout("thread/start", retry_params, thread_start_timeout)
                        .await
                        .map_err(|retry_err| {
                            EngineError::Invalid(format!(
                                "Codex MCP 服务配置冲突（自动切换别名重试仍失败）：{retry_err}。请检查本机 ~/.codex/config.toml 中的 mcp_servers 配置。"
                            ))
                        })?
                }
                Err(e @ crate::appserver::RpcError::Timeout(_))
                | Err(e @ crate::appserver::RpcError::Closed) => {
                    // 线程启动超时或进程已断开：若共享 app-server 当前无其他活跃任务，立即回收坏进程防止后续派活全部连坐卡死
                    self.recycle_server_if_no_active_turns(&task.id).await;
                    return Err(e.into());
                }
                Err(e) => return Err(e.into()),
            },
        };
        let final_env_fp = format!(
            "{}|ro_block={}|ov_mcp={}|ov_sk={}",
            merged.fingerprint,
            ro_blocked_mcps.join(","),
            scope_ov.disabled_mcps.join(","),
            disabled_skill_paths.join(","),
        );
        let connectors_mounted: Vec<String> = merged
            .mounted_names()
            .into_iter()
            .filter(|n| {
                !n.starts_with(kb_mcp::KB_MCP_SERVER_NAME)
                    && !n.starts_with(grafana::GRAFANA_MCP_SERVER_NAME)
                    && !n.starts_with("pds")
            })
            .collect();
        if !merged.aliases.is_empty() {
            lock(&self.rt)
                .session_mcp_aliases
                .insert(session.id.clone(), merged.aliases.clone());
        }
        let tid = resp
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .ok_or_else(|| EngineError::Invalid("thread/start 未返回线程 ID".into()))?
            .to_string();
        if session.engine_thread_id.as_deref() != Some(&tid) {
            let s = lock(&self.store).set_session_thread(&session.id, &tid)?;
            self.emit(EngineEvent::SessionUpdated { task_id: session.task_id.clone(), session: s });
        }
        let prev_knowledge = if !fresh {
            lock(&self.rt)
                .threads
                .get(&tid)
                .map(|t| t.knowledge.clone())
                .unwrap_or_default()
        } else {
            HashSet::new()
        };
        let instruction_sources: Vec<String> = resp
            .pointer("/instructionSources")
            .or_else(|| resp.pointer("/thread/instructionSources"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| {
                        v.as_str()
                            .or_else(|| v.get("path").and_then(Value::as_str))
                            .map(str::to_string)
                    })
                    .collect()
            })
            .unwrap_or_default();
        lock(&self.rt).threads.insert(
            tid.clone(),
            ThreadCtx {
                session_id: session.id.clone(),
                task_id: session.task_id.clone(),
                pending_turn: None,
                active: None,
                plan: None,
                knowledge: prev_knowledge,
                model: resp
                    .get("model")
                    .or_else(|| resp.pointer("/thread/model"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                effort: resp
                    .get("reasoningEffort")
                    .or_else(|| resp.pointer("/thread/reasoningEffort"))
                    .or_else(|| resp.get("effort"))
                    .or_else(|| resp.pointer("/thread/effort"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
                overridden: explicit,
                usage_track: HashMap::new(),
                pds_fp: desired_pds_fp,
                grafana_fp: desired_grafana_fp,
                connectors_fp: desired_connectors_fp,
                connectors_mounted,
                read_only,
                runtime_mode,
                kb_mcp_url: kb_url,
                agent_env_fp: final_env_fp,
                instruction_sources,
            },
        );
        Ok(tid)
    }

    /// 派发消息：首轮 / 追问 / 纠偏 / 新上下文；支持任意已配置 Agent（Codex / Claude / Grok / ACP）与自由切换。
    pub async fn dispatch(self: &Arc<Self>, task_id: &str, mut input: DispatchInput) -> Result<Turn> {
        let relay = self.relay_admit(task_id, &mut input).await?;
        let relay_active = relay.is_some();
        let acceptance = self.acceptance_admit(task_id, &input)?;
        let res = self.dispatch_turn_inner(task_id, input, relay_active).await;
        match (&acceptance, &res) {
            (Some(a), Ok(_)) => self.acceptance_admitted(task_id, a),
            (Some(a), Err(_)) => self.acceptance_admit_failed(task_id, a),
            _ => {}
        }
        if let (Some(prev), Err(_)) = (&relay, &res) {
            self.relay_admit_failed(prev);
        }
        self.race_lane_dispatched(task_id);
        res
    }

    pub(crate) async fn dispatch_turn(self: &Arc<Self>, task_id: &str, input: DispatchInput) -> Result<Turn> {
        self.dispatch_turn_inner(task_id, input, false).await
    }

    async fn dispatch_turn_inner(self: &Arc<Self>, task_id: &str, mut input: DispatchInput, relay_active: bool) -> Result<Turn> {
        let _guard = self.workspace_gate.read().await;
        let text = input.text.trim().to_string();
        if text.is_empty() {
            return Err(EngineError::Invalid("消息不能为空".into()));
        }
        lock(&self.store).ensure_local_exec(task_id)?;
        let mut session = lock(&self.store).current_session(task_id)?;
        let mut task = lock(&self.store).get_task(task_id)?;

        let target_agent = input
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase)
            .unwrap_or_else(|| session.engine.clone());

        if let Some(bot) = target_agent.strip_prefix("bot:") {
            if !input.attachments.is_empty() { return Err(EngineError::Invalid("Bot 不支持本机附件".into())); }
            let turn = lock(&self.store)
                .bot_dispatch(task_id, bot, &text, input.model.as_deref(), input.intent.as_deref()==Some("fresh_context"), input.read_only)
                .map_err(|err| match err {
                    StoreError::Invalid(msg) => EngineError::Invalid(msg),
                    other => other.into(),
                })?;
            crate::bot_gateway::notify_inbox();
            self.emit_bot_turn(&turn.id);
            return Ok(turn);
        }
        let mut switched_agent = target_agent != session.engine;
        let agent_cfg = agents::resolve_config(&lock(&self.store), &target_agent)
            .ok_or_else(|| EngineError::Invalid(format!("未找到 Agent 配置：{target_agent}")))?;
        let intent = input.intent.as_deref().unwrap_or("auto");

        // 原子查忙并占位，彻底封死跨 .await 连点或切换 Agent 导致的并发双跑。
        let _dispatch_guard = {
            let mut rt = lock(&self.rt);
            if rt.dispatching_tasks.contains(task_id) {
                return Err(EngineError::Invalid("当前任务正在派发中，请稍候".into()));
            }
            if rt.approvals.values().any(|a| a.task_id == task_id) {
                return Err(EngineError::Invalid(
                    "当前任务存在待处理审批，请先完成审批或停止任务后再发送消息".into(),
                ));
            }
            let busy_non_codex = rt.active_tasks.contains(task_id);
            let codex_ctx = session.engine_thread_id.as_deref().and_then(|tid| rt.threads.get(tid));
            let busy_codex_active = codex_ctx.is_some_and(|t| t.active.is_some());
            let busy_codex_pending = codex_ctx.is_some_and(|t| t.pending_turn.is_some());

            if switched_agent {
                if busy_non_codex || busy_codex_active || busy_codex_pending {
                    return Err(EngineError::Invalid("当前回合仍在运行，请先停止后再切换 Agent".into()));
                }
            } else {
                match agent_cfg.driver {
                    DriverKind::ExternalBot => return Err(EngineError::Invalid("无效 Bot".into())),
                    DriverKind::CodexAppServer => {
                        if busy_non_codex || busy_codex_pending {
                            return Err(EngineError::Invalid("当前回合正在启动或运行中，请稍候".into()));
                        }
                        if busy_codex_active && !matches!(intent, "auto" | "steer" | "fresh_context") {
                            return Err(EngineError::Invalid("当前回合仍在运行，请先停止或使用纠偏".into()));
                        }
                    }
                    DriverKind::Acp | DriverKind::ClaudeStream | DriverKind::GrokStream => {
                        if busy_non_codex || busy_codex_active || busy_codex_pending {
                            return Err(EngineError::Invalid(format!("{} 当前回合仍在运行，请先停止后再发送", agent_cfg.name)));
                        }
                    }
                }
            }
            rt.dispatching_tasks.insert(task_id.to_string());
            DispatchGuard {
                rt: self.rt.clone(),
                notify: self.task_exit_notify.clone(),
                task_id: task_id.to_string(),
            }
        };

        if session.workspace_mode == WorkspaceMode::RemoteBot {
            let mut db = lock(&self.store);
            db.ensure_task_idle(task_id)?;
            session = db.add_session_for_agent(task_id, &target_agent)?;
            session.workspace_mode = WorkspaceMode::Worktree;
            switched_agent = false;
        }
        // 若工作区因归档已被释放，先从保留的 Git 分支重建 worktree，再取消归档并派活
        self.restore_worktree_if_missing(&task, &session).await?;
        self.prepare_workspace_if_missing(&task, &session, input.text.trim()).await?;
        if task.archived_at.is_some() {
            let t = lock(&self.store).set_task_archived(task_id, false)?;
            self.emit(EngineEvent::TaskUpdated { task: t.clone() });
            task = t;
        }
        session = lock(&self.store).current_session(task_id)?;

        // 若输入携带手动知识库增删、档位或规则槽位覆盖偏好，同步持久化到任务偏好中
        if input.pinned_kb.is_some()
            || input.excluded_kb.is_some()
            || input.task_profile.is_some()
            || input.slot_overrides.is_some()
        {
            let mut prefs = self.task_kb_prefs_get(task_id);
            if let Some(ref p) = input.pinned_kb {
                prefs.pinned = p.clone();
            }
            if let Some(ref ex) = input.excluded_kb {
                prefs.excluded = ex.clone();
            }
            if let Some(tp) = input.task_profile {
                prefs.task_profile = Some(tp);
            }
            if let Some(ref ov) = input.slot_overrides {
                prefs.slot_overrides = ov.clone();
            }
            let _ = self.task_kb_prefs_set(task_id, &prefs);
        }
        // 对话级安全策略：显式携带时先持久化并校验 Bot 上限；未显式携带且非接力棒时尊重已选 `read_only`
        if let Some(ref p) = input.security_policy
            && !p.trim().is_empty()
        {
            let saved = self.task_security_policy_set(task_id, Some(p))?;
            if saved.as_deref() == Some("read_only") {
                input.read_only = true;
            }
        } else if !relay_active && !input.read_only && self.task_security_policy_get(task_id).as_deref() == Some("read_only") {
            input.read_only = true;
        }
        {
            let mut rt = lock(&self.rt);
            rt.interrupt_requested.remove(task_id);
            rt.stopping_since.remove(task_id);
            rt.live_progress.remove(task_id);
            rt.live_plan.remove(task_id);
            if let Some(h) = rt.stop_watchdogs.remove(task_id) {
                h.abort();
            }
        }

        if switched_agent {
            let new_sess = lock(&self.store).add_session_for_agent(task_id, &target_agent)?;
            self.emit(EngineEvent::SessionUpdated { task_id: task_id.into(), session: new_sess.clone() });
            session = new_sess;
        }

        // 模型必须属于目标 Agent：客户端带来别家模型时改用该 Agent 默认并提示
        let mut input = input;
        if let Some(m) = input.model.clone()
            && self.is_foreign_model(&agent_cfg, m.trim()).await
        {
            input.model = None;
            input.effort = None;
            self.emit(EngineEvent::Notify {
                task_id: task_id.into(),
                title: "已更正模型".into(),
                body: format!("{} 不能使用 {}，已改用默认模型", agent_cfg.name, m.trim()),
                level: "warn".into(),
                engine: Some(target_agent.clone()),
                additions: None,
                deletions: None,
            });
        }

        // 分叉会话首次派活沿用来源会话的模型与强度
        if let Some(f) = lock(&self.store).task_fork_get(task_id)?.filter(|f| f.pending && f.source_engine == target_agent)
            && input.model.as_deref().is_none_or(|m| m.trim().is_empty())
        {
            input.model = f.model;
            input.effort = input.effort.take().or(f.effort);
        }

        match agent_cfg.driver {
            DriverKind::ExternalBot => Err(EngineError::Invalid("无效 Bot".into())),
            DriverKind::CodexAppServer => self.dispatch_codex(&task, &session, &agent_cfg, input, switched_agent).await,
            DriverKind::Acp => self.dispatch_acp(&task, &session, &agent_cfg, input, switched_agent).await,
            DriverKind::ClaudeStream | DriverKind::GrokStream => {
                self.dispatch_stream_cli(&task, &session, &agent_cfg, input, switched_agent).await
            }
        }
    }

    async fn dispatch_codex(
        self: &Arc<Self>,
        task: &Task,
        session: &Session,
        agent_cfg: &AgentConfig,
        input: DispatchInput,
        switched_agent: bool,
    ) -> Result<Turn> {
        let task_id = task.id.as_str();
        let text = input.text.trim().to_string();
        let read_only = input.read_only;
        let intent = input.intent.as_deref().unwrap_or("auto");
        let fresh = intent == "fresh_context";
        let active = session
            .engine_thread_id
            .as_ref()
            .and_then(|tid| lock(&self.rt).threads.get(tid).and_then(|t| t.active.clone().map(|a| (tid.clone(), a))));

        // 运行中：纠偏（steer）
        if let Some((tid, (engine_turn, local_turn))) = active.clone()
            && (intent == "auto" || intent == "steer")
        {
            let files = self.collect_attachments(task_id, input.attachments.clone()).await?;
            let mut inputs = vec![text_input(&text)];
            inputs.extend(attach::inputs(&files));
            let server = self.server().await?;
            server.request("turn/steer", json!({"threadId": tid, "expectedTurnId": engine_turn, "input": inputs})).await?;
            self.record_attachments(task_id, &local_turn, &files);
            return Ok(lock(&self.store).get_turn(&local_turn)?);
        }
        if active.is_some() && !fresh {
            return Err(EngineError::Invalid("当前回合仍在运行，请先停止或使用纠偏".into()));
        }
        if fresh && let Some((tid, (engine_turn, _))) = active {
            let server = self.server().await?;
            let _ = server.request("turn/interrupt", json!({"threadId": tid, "turnId": engine_turn})).await;
        }

        let files = self.collect_attachments(task_id, input.attachments.clone()).await?;
        let is_first_or_fresh = fresh || switched_agent || session.engine_thread_id.is_none();
        let was_prev_read_only = !fresh
            && !switched_agent
            && lock(&self.store)
                .session_last_turn_was_read_only(&session.id)
                .unwrap_or(false);
        let model_hint = input
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| agent_cfg.default_model.clone());
        let model_hint = match model_hint {
            Some(m) => Some(m),
            None => self.settings_for_agent(agent_cfg).await.model,
        };
        self.emit_progress(
            task_id,
            "agent_boot",
            format!("正在启动或连接 {} 线程…", agent_cfg.name),
            model_hint.as_deref(),
            input.effort.as_deref().or(agent_cfg.default_effort.as_deref()),
        );
        let prep_rx = self.arm_prep_cancel(task_id);
        let tid = tokio::select! {
            r = self.ensure_thread(session, agent_cfg, model_hint.as_deref(), fresh, read_only) => {
                self.clear_prep_cancel(task_id);
                r?
            }
            _ = prep_rx => {
                self.clear_prep_cancel(task_id);
                self.mark_task_stopped_preserving_workspace(task_id, &session.id);
                return Err(EngineError::Invalid("任务已手动停止".into()));
            }
        };
        if lock(&self.rt).interrupt_requested.contains(task_id) {
            self.mark_task_stopped_preserving_workspace(task_id, &session.id);
            return Err(EngineError::Invalid("任务已手动停止".into()));
        }
        let (thread_was_read_only, thread_runtime_mode, kb_mcp_mounted, mcp_mounted) = {
            let rt = lock(&self.rt);
            rt.threads
                .get(&tid)
                .map(|t| {
                    let mut list = Vec::new();
                    if t.kb_mcp_url.is_some() {
                        list.push(kb_mcp::KB_MCP_SERVER_NAME.to_string());
                    }
                    if t.pds_fp.is_some() {
                        list.push("pds".to_string());
                    }
                    if t.grafana_fp.is_some() {
                        list.push(grafana::GRAFANA_MCP_SERVER_NAME.to_string());
                    }
                    list.extend(t.connectors_mounted.iter().cloned());
                    (t.read_only, Some(t.runtime_mode), t.kb_mcp_url.is_some(), list)
                })
                .unwrap_or((false, None, false, Vec::new()))
        };
        let (model, effort) = self
            .turn_model_with_override(
                &tid,
                input.model.as_deref(),
                input.effort.as_deref(),
                agent_cfg,
                read_only,
                was_prev_read_only,
                is_first_or_fresh,
            )
            .await;
        let ti = match intent {
            "start" => TurnIntent::Start,
            "fresh_context" => TurnIntent::FreshContext,
            _ => TurnIntent::FollowUp,
        };
        let turn = lock(&self.store).start_turn(&session.id, ti, &text)?;
        self.emit_pending_workspace_fallback_notice(&task.id, &session.id, &turn.id);
        if read_only {
            lock(&self.rt).readonly_turns.insert(turn.id.clone());
            // 先取文案再加锁：生成文案也要读库
            let phase_notice = self.read_only_notice(&task.id);
            if let Ok(Some(it)) = lock(&self.store).append_item(
                &turn.id,
                ItemKind::Notice,
                None,
                &phase_notice,
            ) {
                self.emit(EngineEvent::ItemAppended { task_id: task_id.into(), item: it });
            }
        }
        if switched_agent {
            let _ = lock(&self.store).append_item(
                &turn.id,
                ItemKind::Notice,
                None,
                &json!({"type": "notice", "text": format!("已切换执行 Agent 为 {}（保留当前工作区与改动）", agent_cfg.name)}),
            );
        }
        if fresh {
            let _ = lock(&self.store).append_item(&turn.id, ItemKind::Notice, None, &json!({"type": "notice", "text": "已开启新上下文（保留工作区与改动）"}));
        }
        let project_id = if task.scratch { None } else { task.project_id.as_deref() };
        let phase_prompt_tok = if read_only {
            knowledge::estimate_tokens(&self.read_only_phase_prompt(&task.id))
        } else if was_prev_read_only || thread_was_read_only {
            knowledge::estimate_tokens(&guardrail::format_execution_resume_prompt())
        } else {
            0
        };
        let system_prompt_tokens =
            knowledge::estimate_tokens(&self.instructions_for_agent(
                project_id,
                Some(agent_cfg),
                model.as_deref().or(model_hint.as_deref()),
            )) + phase_prompt_tok;
        let kb_plan = if task.scratch {
            None
        } else {
            self.emit_progress(
                task_id,
                "context",
                "正在装载项目知识库与上下文…",
                model.as_deref().or(model_hint.as_deref()),
                effort.as_deref(),
            );
            let prep_rx = self.arm_prep_cancel(task_id);
            let kb_res = tokio::select! {
                p = self.build_knowledge_plan(
                    task,
                    session,
                    agent_cfg,
                    Some(&tid),
                    &text,
                    fresh,
                    read_only,
                    input.task_profile,
                    kb_mcp_mounted,
                    mcp_mounted,
                    system_prompt_tokens,
                ) => {
                    self.clear_prep_cancel(task_id);
                    Some(p)
                }
                _ = prep_rx => {
                    self.clear_prep_cancel(task_id);
                    None
                }
            };
            if kb_res.is_none() || lock(&self.rt).interrupt_requested.contains(task_id) {
                self.finish_turn(task_id, &session.id, &turn.id, TurnStatus::Interrupted, Some(("user_stopped", "用户已在准备阶段停止任务")))?;
                return Ok(lock(&self.store).get_turn(&turn.id)?);
            }
            kb_res.unwrap()
        };
        let static_kb_prefix = kb_plan
            .as_ref()
            .map(|p| p.static_prefix.as_str())
            .filter(|s| !s.trim().is_empty());
        let dynamic_kb_context = kb_plan
            .as_ref()
            .map(|p| p.dynamic_context.as_str())
            .filter(|s| !s.trim().is_empty());
        let dynamic_kb_context = self.with_fork_context(&task.id, fresh, switched_agent, dynamic_kb_context);
        let dynamic_kb_context = self.with_workspace_guard_context(session, is_first_or_fresh, dynamic_kb_context);
        let dynamic_kb_context = dynamic_kb_context.as_deref();
        let arb_anchor = kb_plan
            .as_ref()
            .and_then(|p| agents::dedup::format_slot_arbitration_anchor(&p.manifest.resolutions));
        // TS-02：阶段说明随每回合用户消息发送，避免污染系统提示词
        let phase_prompt = if read_only {
            Some(self.read_only_phase_prompt(&task.id))
        } else if was_prev_read_only || thread_was_read_only {
            Some(guardrail::format_execution_resume_prompt())
        } else {
            None
        };
        let coauthor_tail = self.coauthor_user_tail_hint(Some(agent_cfg), model.as_deref(), read_only);
        let inputs = assemble_codex_user_inputs(
            static_kb_prefix,
            dynamic_kb_context,
            arb_anchor.as_deref(),
            phase_prompt.as_deref(),
            &files,
            &text,
            coauthor_tail.as_deref(),
        );
        let runtime_mode = self.driver_runtime_mode(task_id);
        {
            let mut rt = lock(&self.rt);
            if let Some(t) = rt.threads.get_mut(&tid) {
                t.pending_turn = Some(turn.id.clone());
                t.plan = None;
                t.read_only = read_only;
                if !read_only {
                    t.runtime_mode = runtime_mode;
                }
            }
        }
        self.begin_turn_guard(task_id, &session.id, &turn.id, read_only);
        let s = lock(&self.store).set_session_status(&session.id, SessionStatus::Running)?;
        self.emit(EngineEvent::SessionUpdated { task_id: task_id.into(), session: s });
        self.emit(EngineEvent::TurnUpdated { task_id: task_id.into(), turn: turn.clone() });
        self.emit_task(task_id);

        self.record_attachments(task_id, &turn.id, &files);
        let mut params = json!({"threadId": tid, "input": inputs, "clientUserMessageId": turn.id});
        if read_only {
            params["approvalPolicy"] = json!("never");
            params["sandboxPolicy"] = json!({"type": "readOnly"});
        } else if was_prev_read_only || thread_was_read_only || thread_runtime_mode != Some(runtime_mode) {
            params["approvalPolicy"] = json!(runtime_mode.approval());
            params["sandboxPolicy"] = runtime_mode.sandbox_policy();
        }
        if let Some(m) = &model {
            params["model"] = json!(m);
        }
        if let Some(e) = &effort {
            params["effort"] = json!(e);
        }
        let server = self.server().await?;
        let (progress_model, progress_effort) = {
            let rt = lock(&self.rt);
            let t = rt.threads.get(&tid);
            (
                model
                    .clone()
                    .or_else(|| t.and_then(|x| x.model.clone()))
                    .or_else(|| model_hint.clone()),
                effort.clone().or_else(|| t.and_then(|x| x.effort.clone())),
            )
        };
        self.emit_progress(
            task_id,
            "turn_start",
            format!("正在等待 {} 开始响应…", agent_cfg.name),
            progress_model.as_deref(),
            progress_effort.as_deref(),
        );
        let prep_rx = self.arm_prep_cancel(task_id);
        let res = tokio::select! {
            r = server.request("turn/start", params) => {
                self.clear_prep_cancel(task_id);
                Some(r)
            }
            _ = prep_rx => {
                self.clear_prep_cancel(task_id);
                None
            }
        };
        match res {
            None => {
                if let Some(t) = lock(&self.rt).threads.get_mut(&tid) {
                    t.pending_turn = None;
                }
                self.finish_turn(task_id, &session.id, &turn.id, TurnStatus::Interrupted, Some(("user_stopped", "用户已在启动阶段停止任务")))?;
                Ok(lock(&self.store).get_turn(&turn.id)?)
            }
            Some(Ok(r)) => {
                if let Some(eid) = r.pointer("/turn/id").and_then(Value::as_str) {
                    self.bind_turn(&tid, eid);
                }
                let turn_reported_model = r
                    .pointer("/turn/model")
                    .or_else(|| r.get("model"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let turn_reported_effort = r
                    .pointer("/turn/effort")
                    .or_else(|| r.pointer("/turn/reasoningEffort"))
                    .or_else(|| r.get("reasoningEffort"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let (stream_model, stream_effort) = {
                    let mut rt = lock(&self.rt);
                    if let Some(t) = rt.threads.get_mut(&tid) {
                        if let Some(m) = turn_reported_model {
                            t.model = Some(m);
                        }
                        if let Some(e) = turn_reported_effort {
                            t.effort = Some(e);
                        }
                        (
                            t.model.clone().or_else(|| progress_model.clone()),
                            t.effort.clone().or_else(|| progress_effort.clone()),
                        )
                    } else {
                        (progress_model.clone(), progress_effort.clone())
                    }
                };
                if let Some(ref plan) = kb_plan {
                    self.record_knowledge_plan(task_id, Some(&tid), &turn.id, plan);
                }
                if lock(&self.rt).interrupt_requested.contains(task_id) {
                    if let Some(eid) = r.pointer("/turn/id").and_then(Value::as_str) {
                        let _ = server.request_timeout("turn/interrupt", json!({"threadId": tid, "turnId": eid}), Duration::from_secs(2)).await;
                    }
                    self.finish_turn(task_id, &session.id, &turn.id, TurnStatus::Interrupted, Some(("user_stopped", "用户已停止当前任务")))?;
                    return Ok(lock(&self.store).get_turn(&turn.id)?);
                }
                self.emit_progress(
                    task_id,
                    "streaming",
                    format!("{} 已接手，等待输出流…", agent_cfg.name),
                    stream_model.as_deref(),
                    stream_effort.as_deref(),
                );
                Ok(lock(&self.store).get_turn(&turn.id)?)
            }
            Some(Err(e)) => {
                lock(&self.rt).threads.get_mut(&tid).map(|t| t.pending_turn = None);
                self.finish_turn(task_id, &session.id, &turn.id, TurnStatus::Failed, Some(("dispatch_failed", &e.to_string())))?;
                Err(e.into())
            }
        }
    }

    async fn dispatch_acp(
        self: &Arc<Self>,
        task: &Task,
        session: &Session,
        agent_cfg: &AgentConfig,
        input: DispatchInput,
        switched_agent: bool,
    ) -> Result<Turn> {
        let task_id = task.id.clone();
        let text = input.text.trim().to_string();
        let read_only = input.read_only;
        let intent = input.intent.as_deref().unwrap_or("auto");
        let fresh = intent == "fresh_context";

        if lock(&self.rt).active_tasks.contains(&task_id) {
            return Err(EngineError::Invalid(format!("{} 当前回合仍在运行，请先停止后再发送", agent_cfg.name)));
        }

        let cwd = session
            .cwd
            .clone()
            .ok_or_else(|| EngineError::Invalid("会话工作目录未就绪".into()))?;
        let cfg_clone = agent_cfg.clone();
        let bin = tokio::task::spawn_blocking(move || agents::locate_binary(&cfg_clone))
            .await
            .ok()
            .flatten()
            .ok_or_else(|| EngineError::Invalid(format!("未找到 {} 可执行文件，请在「设置 → Agent」检查路径或安装该 CLI", agent_cfg.name)))?;

        let files = self.collect_attachments(&task_id, input.attachments.clone()).await?;
        self.emit_progress(
            &task_id,
            "agent_boot",
            format!("正在启动 {} (ACP) 会话…", agent_cfg.name),
            input.model.as_deref().or(agent_cfg.default_model.as_deref()),
            input.effort.as_deref().or(agent_cfg.default_effort.as_deref()),
        );
        let prep_rx = self.arm_prep_cancel(&task_id);
        let handle = tokio::select! {
            r = self.ensure_acp_session(task, session, agent_cfg, &bin, Path::new(&cwd), fresh) => {
                self.clear_prep_cancel(&task_id);
                r?
            }
            _ = prep_rx => {
                self.clear_prep_cancel(&task_id);
                lock(&self.rt).interrupt_requested.remove(&task_id);
                if let Some(old) = self.acp_sessions.lock().await.remove(&session.id) {
                    old.client.shutdown().await;
                }
                self.mark_task_stopped_preserving_workspace(&task_id, &session.id);
                return Err(EngineError::Invalid("任务已手动停止".into()));
            }
        };

        let desired_model = input
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| agent_cfg.default_model.clone());
        if let Some(ref m) = desired_model {
            let current = lock(&handle.model).clone();
            if current.as_deref() != Some(m.as_str()) {
                let primary_is_config = handle.model_switch == acp::AcpModelSwitchMethod::SetConfigOption;
                let primary_res = if primary_is_config {
                    handle
                        .client
                        .request_timeout(
                            "session/set_config_option",
                            json!({"sessionId": handle.acp_session_id, "configId": "model", "value": m}),
                            Duration::from_secs(15),
                        )
                        .await
                } else {
                    handle
                        .client
                        .request_timeout(
                            "session/set_model",
                            json!({"sessionId": handle.acp_session_id, "modelId": m}),
                            Duration::from_secs(15),
                        )
                        .await
                };
                let res = if primary_res.is_ok() {
                    primary_res
                } else if primary_is_config {
                    handle
                        .client
                        .request_timeout(
                            "session/set_model",
                            json!({"sessionId": handle.acp_session_id, "modelId": m}),
                            Duration::from_secs(15),
                        )
                        .await
                } else {
                    handle
                        .client
                        .request_timeout(
                            "session/set_config_option",
                            json!({"sessionId": handle.acp_session_id, "configId": "model", "value": m}),
                            Duration::from_secs(15),
                        )
                        .await
                };
                if let Ok(v) = res {
                    *lock(&handle.model) = Some(m.clone());
                    // 可选档位随模型变化
                    if let Some(t) = AcpThought::read(&v) {
                        *lock(&handle.thought) = t;
                    }
                }
            }
        }

        let desired_effort = input.effort.as_deref().or(agent_cfg.default_effort.as_deref()).unwrap_or("");
        let change = lock(&handle.thought).change_to(desired_effort);
        if let Some((config_id, value)) = change {
            let res = handle
                .client
                .request_timeout(
                    "session/set_config_option",
                    json!({"sessionId": handle.acp_session_id, "configId": config_id, "value": value}),
                    Duration::from_secs(10),
                )
                .await;
            if let Ok(v) = res {
                let mut thought = lock(&handle.thought);
                match AcpThought::read(&v) {
                    Some(t) => *thought = t,
                    None => thought.current = Some(value),
                }
            }
        }

        // 若 ACP 服务端宣称支持 mode 配置（如 OpenCode build/plan、Antigravity default/accept-edits/auto/plan），按当前阶段热切
        if let Some(ref mode_cfg_id) = handle.mode_config_id {
            let runtime_mode = self.driver_runtime_mode(&task_id);
            if let Some(target_mode) = pick_acp_mode(&handle.available_modes, read_only, runtime_mode) {
                let cur_mode = lock(&handle.current_mode).clone();
                if cur_mode.as_deref() != Some(target_mode.as_str()) {
                    let res = handle
                        .client
                        .request_timeout(
                            "session/set_config_option",
                            json!({"sessionId": handle.acp_session_id, "configId": mode_cfg_id, "value": target_mode}),
                            Duration::from_secs(10),
                        )
                        .await;
                    if res.is_ok() {
                        *lock(&handle.current_mode) = Some(target_mode);
                    }
                }
            }
        }

        let was_prev_read_only = !fresh
            && !switched_agent
            && lock(&self.store)
                .session_last_turn_was_read_only(&session.id)
                .unwrap_or(false);
        let ti = match intent {
            "start" => TurnIntent::Start,
            "fresh_context" => TurnIntent::FreshContext,
            _ => TurnIntent::FollowUp,
        };
        let turn = lock(&self.store).start_turn(&session.id, ti, &text)?;
        self.emit_pending_workspace_fallback_notice(&task.id, &session.id, &turn.id);
        if read_only {
            lock(&self.rt).readonly_turns.insert(turn.id.clone());
            // 先取文案再加锁：生成文案也要读库
            let phase_notice = self.read_only_notice(&task.id);
            if let Ok(Some(it)) = lock(&self.store).append_item(
                &turn.id,
                ItemKind::Notice,
                None,
                &phase_notice,
            ) {
                self.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
            }
        }
        if switched_agent {
            if let Ok(Some(it)) = lock(&self.store).append_item(
                &turn.id,
                ItemKind::Notice,
                None,
                &json!({"type": "notice", "text": format!("已切换执行 Agent 为 {}（保留当前工作区与改动）", agent_cfg.name)}),
            ) {
                self.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
            }
        }
        if fresh {
            if let Ok(Some(it)) = lock(&self.store).append_item(
                &turn.id,
                ItemKind::Notice,
                None,
                &json!({"type": "notice", "text": "已开启新上下文（保留工作区与改动）"}),
            ) {
                self.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
            }
        }
        if let Ok(Some(it)) = lock(&self.store).append_item(
            &turn.id,
            ItemKind::UserMessage,
            None,
            &json!({"type": "userMessage", "content": [text_input(&text)]}),
        ) {
            self.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
        }
        self.record_attachments(&task_id, &turn.id, &files);

        let project_id = if task.scratch { None } else { task.project_id.as_deref() };
        let phase_prompt_tok = if read_only {
            knowledge::estimate_tokens(&self.read_only_phase_prompt(&task.id))
        } else if was_prev_read_only {
            knowledge::estimate_tokens(&guardrail::format_execution_resume_prompt())
        } else {
            0
        };
        let effective_model_hint = lock(&handle.model).clone().or_else(|| desired_model.clone());
        let system_prompt_tokens =
            knowledge::estimate_tokens(&self.instructions_for_agent(
                project_id,
                Some(agent_cfg),
                effective_model_hint.as_deref(),
            )) + phase_prompt_tok;
        let kb_mcp_mounted = self.ensure_kb_mcp_url(task, session, agent_cfg).await.is_some();
        let mut mcp_mounted = Vec::new();
        if kb_mcp_mounted {
            mcp_mounted.push(kb_mcp::KB_MCP_SERVER_NAME.to_string());
        }
        if handle.grafana_fp.is_some() {
            mcp_mounted.push(grafana::GRAFANA_MCP_SERVER_NAME.to_string());
        }
        mcp_mounted.extend(handle.connectors_mounted.iter().cloned());
        let kb_plan = if task.scratch {
            None
        } else {
            let ctx_effort = lock(&handle.thought)
                .current
                .clone()
                .or_else(|| input.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
                .or_else(|| agent_cfg.default_effort.clone())
                .or_else(|| effective_model_hint.as_deref().and_then(infer_effort_from_model));
            self.emit_progress(
                &task_id,
                "context",
                "正在装载项目知识库与上下文…",
                effective_model_hint.as_deref(),
                ctx_effort.as_deref(),
            );
            let prep_rx = self.arm_prep_cancel(&task_id);
            let kb_res = tokio::select! {
                p = self.build_knowledge_plan(
                    task,
                    session,
                    agent_cfg,
                    None,
                    &text,
                    fresh,
                    read_only,
                    input.task_profile,
                    kb_mcp_mounted,
                    mcp_mounted,
                    system_prompt_tokens,
                ) => {
                    self.clear_prep_cancel(&task_id);
                    Some(p)
                }
                _ = prep_rx => {
                    self.clear_prep_cancel(&task_id);
                    None
                }
            };
            if kb_res.is_none() || lock(&self.rt).interrupt_requested.contains(&task_id) {
                self.finish_turn(&task_id, &session.id, &turn.id, TurnStatus::Interrupted, Some(("user_stopped", "用户已在准备阶段停止任务")))?;
                return Ok(lock(&self.store).get_turn(&turn.id)?);
            }
            kb_res.unwrap()
        };
        if let Some(ref plan) = kb_plan {
            self.record_knowledge_plan(&task_id, None, &turn.id, plan);
        }

        // P1：静态前缀前置、易变内容后置（首轮稳定系统规范 → 项目静态前缀 → 动态索引 → 阶段锚点 → 附件 + 用户正文 → 署名提示最末）
        let initial_sys_instr = if !handle.instructions_sent.swap(true, Ordering::SeqCst) {
            let project_id = if task.scratch { None } else { task.project_id.as_deref() };
            let instr = self.instructions_for_agent(
                project_id,
                Some(agent_cfg),
                effective_model_hint.as_deref(),
            );
            (!instr.trim().is_empty()).then_some(instr)
        } else {
            None
        };
        let static_kb_prefix = kb_plan
            .as_ref()
            .map(|p| p.static_prefix.as_str())
            .filter(|s| !s.trim().is_empty());
        let dynamic_kb_context = kb_plan
            .as_ref()
            .map(|p| p.dynamic_context.as_str())
            .filter(|s| !s.trim().is_empty());
        let dynamic_kb_context = self.with_fork_context(&task.id, fresh, switched_agent, dynamic_kb_context);
        let dynamic_kb_context = self.with_workspace_guard_context(
            session,
            fresh || switched_agent || initial_sys_instr.is_some(),
            dynamic_kb_context,
        );
        let dynamic_kb_context = dynamic_kb_context.as_deref();
        let arb_anchor = kb_plan
            .as_ref()
            .and_then(|p| agents::dedup::format_slot_arbitration_anchor(&p.manifest.resolutions));
        let phase_prompt = if read_only {
            Some(self.read_only_phase_prompt(&task.id))
        } else if was_prev_read_only {
            Some(guardrail::format_execution_resume_prompt())
        } else {
            None
        };
        let coauthor_tail =
            self.coauthor_user_tail_hint(Some(agent_cfg), effective_model_hint.as_deref(), read_only);
        let full_text = assemble_text_user_prompt(
            initial_sys_instr.as_deref(),
            static_kb_prefix,
            dynamic_kb_context,
            arb_anchor.as_deref(),
            phase_prompt.as_deref(),
            &files,
            &text,
            coauthor_tail.as_deref(),
        );
        let prompt_blocks = vec![json!({"type": "text", "text": full_text})];

        let effective_model = lock(&handle.model).clone().or(desired_model);
        let effective_effort = lock(&handle.thought)
            .current
            .clone()
            .or_else(|| input.effort.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
            .or_else(|| agent_cfg.default_effort.clone())
            .or_else(|| effective_model.as_deref().and_then(infer_effort_from_model));
        {
            let mut active = lock(&handle.active_turn);
            *active = Some(AcpActiveTurn {
                turn_id: turn.id.clone(),
                agent_text: String::new(),
                reasoning_text: String::new(),
                agent_delta_id: format!("acp-msg-{}", turn.id),
                think_delta_id: format!("acp-think-{}", turn.id),
                model: effective_model.clone(),
                effort: effective_effort.clone(),
                tool_titles: HashMap::new(),
                plan_tool_calls: HashMap::new(),
                applied_plan_calls: HashSet::new(),
                observed_tool_calls: HashSet::new(),
                tool_call_count: 0,
                read_only,
                cancel_requested: false,
                plan_tracker: StreamPlanTracker::default(),
                plan: None,
            });
        }
        lock(&self.rt).active_tasks.insert(task_id.clone());
        self.begin_turn_guard(&task_id, &session.id, &turn.id, read_only);
        let s = lock(&self.store).set_session_status(&session.id, SessionStatus::Running)?;
        self.emit(EngineEvent::SessionUpdated { task_id: task_id.clone(), session: s });
        self.emit(EngineEvent::TurnUpdated { task_id: task_id.clone(), turn: turn.clone() });
        self.emit_progress(
            &task_id,
            "streaming",
            format!("{} 已接手，等待输出流…", agent_cfg.name),
            effective_model.as_deref(),
            effective_effort.as_deref(),
        );
        self.emit_task(&task_id);

        let engine = self.clone();
        let sess_id = session.id.clone();
        let turn_id = turn.id.clone();
        let acp_sid = handle.acp_session_id.clone();
        let handle_bg = handle.clone();
        tokio::spawn(async move {
            let res = handle_bg
                .client
                .request_unbounded("session/prompt", json!({"sessionId": acp_sid, "prompt": prompt_blocks}))
                .await;
            if res.is_err() {
                // 异常提前结束回合时，先尝试发送取消通知并终止子进程，避免 Agent 在后台继续修改工作区。
                let _ = handle_bg
                    .client
                    .notify("session/cancel", json!({"sessionId": acp_sid}))
                    .await;
                let removed = {
                    let mut map = engine.acp_sessions.lock().await;
                    if map.get(&sess_id).is_some_and(|cur| Arc::ptr_eq(cur, &handle_bg)) {
                        map.remove(&sess_id)
                    } else {
                        None
                    }
                };
                if removed.is_some() {
                    handle_bg.client.shutdown().await;
                }
            }
            // 通过同一 inbound 队列排空栅栏，确保所有末尾流式 chunk 先落入 active_turn 再结算。
            handle_bg.client.drain_inbound().await;
            let finished_turn = lock(&handle_bg.active_turn).take();
            lock(&engine.rt).active_tasks.remove(&task_id);
            engine.task_exit_notify.notify_waiters();

            let was_cancelled = finished_turn.as_ref().is_some_and(|at| at.cancel_requested)
                || lock(&engine.rt).interrupt_requested.contains(&task_id);
            let settled_here = finished_turn.is_some();
            if let Some(at) = finished_turn {
                if !at.reasoning_text.trim().is_empty()
                    && let Ok(Some(it)) = lock(&engine.store).append_item(
                        &at.turn_id,
                        ItemKind::Reasoning,
                        None,
                        &json!({"type": "reasoning", "summary": [at.reasoning_text]}),
                    )
                {
                    engine.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
                }
                if !at.agent_text.trim().is_empty()
                    && let Ok(Some(it)) = lock(&engine.store).append_item(
                        &at.turn_id,
                        ItemKind::AgentMessage,
                        None,
                        &json!({"type": "agentMessage", "text": at.agent_text}),
                    )
                {
                    engine.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
                }
                if let Some(ref plan) = at.plan {
                    let eid = format!("plan:{}", at.turn_id);
                    if let Ok(Some(it)) = lock(&engine.store).append_item(
                        &at.turn_id,
                        ItemKind::Todo,
                        Some(&eid),
                        &json!({"type": "planSnapshot", "plan": plan.get("plan"), "explanation": plan.get("explanation")}),
                    ) {
                        engine.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
                    }
                }
                let raw_usage = res.as_ref().ok().and_then(|v| v.get("usage")).filter(|x| x.is_object());
                let acp_usage = raw_usage.and_then(Tokens::parse);
                if acp_usage.is_some() || at.model.is_some() || at.effort.is_some() {
                    let t = acp_usage.unwrap_or_default();
                    let field = |keys: &[&str]| {
                        keys.iter().find_map(|k| raw_usage?.get(*k)?.as_i64()).filter(|&n| n > 0)
                    };
                    // ACP 只在回合末报一次汇总：若未发生工具调用（单次请求）或显式带单次上下文才记 last_context，
                    // 避免把多次工具调用后的累计输入误当单次上下文触发 75% 提醒。
                    let single_ctx = field(&["lastInputTokens", "contextTokens", "contextUsed"])
                        .unwrap_or(if at.tool_call_count == 0 { t.input } else { 0 });
                    let calls = if t.total > 0 { (at.tool_call_count as i64).saturating_add(1) } else { 0 };
                    let reported_window = field(&["contextWindow", "context_window", "modelContextWindow"]);
                    let effective_window = knowledge::resolve_context_window(at.model.as_deref(), reported_window);
                    let usage = TurnUsage {
                        turn_id: at.turn_id.clone(),
                        model: at.model.clone(),
                        effort: at.effort.clone(),
                        input: t.input,
                        cached: t.cache_read.unwrap_or(0),
                        output: t.output,
                        reasoning: t.reasoning,
                        total: t.total,
                        calls,
                        last_context: single_ctx,
                        peak_context: single_ctx,
                        context_window: Some(effective_window),
                        cache_write: t.cache_write,
                    };
                    let _ = lock(&engine.store).set_turn_usage(&usage, t.evidence(false, true));
                    engine.check_l3_threshold(&task_id, &sess_id, &at.turn_id, &usage);
                    engine.emit(EngineEvent::UsageUpdated { task_id: task_id.clone(), usage });
                }
            }

            engine.emit(EngineEvent::DiffUpdated { task_id: task_id.clone(), turn_id: turn_id.clone() });
            if !settled_here {
                return;
            }
            if was_cancelled {
                let _ = engine.finish_turn(&task_id, &sess_id, &turn_id, TurnStatus::Interrupted, None);
            } else {
                match res {
                    Ok(v) => {
                        let stop = v.get("stopReason").and_then(Value::as_str).unwrap_or("end_turn");
                        let st = if stop == "cancelled" { TurnStatus::Interrupted } else { TurnStatus::Completed };
                        let _ = engine.finish_turn(&task_id, &sess_id, &turn_id, st, None);
                    }
                    Err(e) => {
                        let _ = engine.finish_turn(&task_id, &sess_id, &turn_id, TurnStatus::Failed, Some(("acp_error", &e.to_string())));
                        log_acp_stderr(&handle_bg.client, &task_id, &turn_id).await;
                    }
                }
            }
        });

        Ok(turn)
    }

    async fn ensure_acp_session(
        self: &Arc<Self>,
        task: &Task,
        session: &Session,
        agent_cfg: &AgentConfig,
        bin: &Path,
        cwd: &Path,
        fresh: bool,
    ) -> Result<Arc<AcpSessionHandle>> {
        let project_id = if task.scratch { None } else { task.project_id.as_deref() };
        let target_env = self.resolve_task_target_env(task);
        let is_capsule_task = is_capsule_relay_task(task);
        self.connectors.discover_best_effort(project_id).await;
        let desired_grafana_fp = self
            .grafana
            .prepare_for_project(project_id)
            .map(|i| format!("{}|env={}|cap={}", i.fingerprint, target_env.as_deref().unwrap_or(""), is_capsule_task));
        let desired_connectors_fp = self.connectors.combined_fingerprint(project_id, &agent_cfg.id);
        let kb_url = self.ensure_kb_mcp_url(task, session, agent_cfg).await;
        let grafana_url = if desired_grafana_fp.is_some() {
            self.grafana
                .ensure_mcp_url_scoped(&task.id, project_id, target_env.as_deref(), is_capsule_task)
                .await
        } else {
            None
        };
        let mut custom_mounted = self.connectors.mount_for_agent(&task.id, project_id, &agent_cfg.id).await;
        custom_mounted.extend(
            self.plugins
                .mount_mcps_for_project(project_id, target_env.as_deref())
                .await,
        );
        let parsed_native = self.agent_profile_context(&agent_cfg.id, project_id, Some(cwd), false);
        let scope_ov = self
            .agent_extension_overrides_get()
            .effective_for(&agent_cfg.id, project_id);
        let native_mcps = parsed_native.native_mcps.clone();
        let active_disabled_skills: Vec<String> = parsed_native
            .profile
            .skills
            .iter()
            .filter(|s| s.shadowed_by.is_none() && s.overridden && !s.effective_enabled)
            .map(|s| s.name.clone())
            .collect();
        let active_disabled_mcps: Vec<String> = parsed_native
            .profile
            .mcps
            .iter()
            .filter(|m| m.overridden && !m.effective_enabled)
            .map(|m| m.name.clone())
            .collect();
        let existing_aliases = if fresh {
            BTreeMap::new()
        } else {
            lock(&self.rt)
                .session_mcp_aliases
                .get(&session.id)
                .cloned()
                .unwrap_or_default()
        };
        let task_headers = BTreeMap::from([(crate::mcp_loopback::HEADER_TASK_ID.to_string(), task.id.clone())]);
        let mut dp_specs: Vec<agents::mcp_merge::DevPulseMcpSpec> = Vec::new();
        if let Some(ref url) = kb_url {
            dp_specs.push(agents::mcp_merge::DevPulseMcpSpec {
                base_name: kb_mcp::KB_MCP_SERVER_NAME.into(),
                url: url.clone(),
                target_key: None,
                readonly_enforced: true,
                enabled_tools: None,
                headers: task_headers.clone(),
                startup_timeout_sec: 10,
                tool_timeout_sec: 20,
            });
        }
        if let Some(ref url) = grafana_url {
            dp_specs.push(agents::mcp_merge::DevPulseMcpSpec {
                base_name: grafana::GRAFANA_MCP_SERVER_NAME.into(),
                url: url.clone(),
                target_key: None,
                readonly_enforced: true,
                enabled_tools: None,
                headers: task_headers.clone(),
                startup_timeout_sec: 15,
                tool_timeout_sec: 30,
            });
        }
        for mc in &custom_mounted {
            dp_specs.push(agents::mcp_merge::DevPulseMcpSpec {
                base_name: mc.server_name.clone(),
                url: mc.url.clone(),
                target_key: mc.target_key.clone(),
                readonly_enforced: mc.readonly_only,
                enabled_tools: mc.enabled_tools.clone(),
                headers: task_headers.clone(),
                startup_timeout_sec: 15,
                tool_timeout_sec: 30,
            });
        }
        let merged = agents::mcp_merge::merge_mcp_servers(
            &native_mcps,
            dp_specs,
            false,
            true,
            &existing_aliases,
            0,
        );
        let readonly_blocked_mcps = agents::mcp_merge::collect_readonly_blocked_native_mcps(&native_mcps);
        let mut disabled_set: std::collections::BTreeSet<String> = merged.disable_native_servers.clone();
        for m in &active_disabled_mcps {
            disabled_set.insert(m.clone());
        }
        let disabled_native_mcps: Vec<String> = disabled_set.into_iter().collect();
        let desired_env_fp = format!(
            "{}|dis={}|sk={}",
            merged.fingerprint,
            disabled_native_mcps.join(","),
            active_disabled_skills.join(","),
        );

        // D5 修复：ACP 会话复用条件同时比较 kb_mcp_url 与 agent_env_fp，防止知识来源变更后持失效地址
        if !fresh
            && let Some(existing) = self.acp_sessions.lock().await.get(&session.id).cloned()
            && existing.agent_id == agent_cfg.id
            && existing.kb_mcp_url == kb_url
            && existing.grafana_fp == desired_grafana_fp
            && existing.connectors_fp == desired_connectors_fp
            && existing.agent_env_fp == desired_env_fp
        {
            return Ok(existing);
        }
        if let Some(old) = self.acp_sessions.lock().await.remove(&session.id) {
            old.client.shutdown().await;
        }

        let args = agent_cfg.effective_args();
        let mut extra_env: Vec<(String, String)> = agents::proxy::env_for(&agent_cfg.id);
        // Carbon ARC-03：OpenCode 通过 OPENCODE_CONFIG_CONTENT 子进程环境变量无损停用指定原生 MCP/Skill
        if agent_cfg.id == "opencode"
            && let Some(oc_json) = agents::mcp_merge::build_opencode_config_content(&disabled_native_mcps, &active_disabled_skills)
        {
            extra_env.push(("OPENCODE_CONFIG_CONTENT".into(), oc_json));
        }
        let _ = scope_ov;
        let resolved_timeouts = self.settings().acp_timeouts().resolve(&agent_cfg.id, false);
        let init_started = std::time::Instant::now();
        let (client, mut rx) = match acp::AcpClient::spawn_with_timeout(
            bin,
            &args,
            Some(cwd),
            &extra_env,
            resolved_timeouts.init,
        )
        .await
        {
            Ok(pair) => pair,
            Err(e) => {
                if matches!(e, acp::AcpError::Timeout(_)) {
                    acp::record_acp_startup_timeout(&agent_cfg.id);
                    self.persist_acp_startup_history();
                }
                return Err(EngineError::Invalid(e.to_string()));
            }
        };
        let init_elapsed_ms = init_started.elapsed().as_millis() as u64;

        let connectors_mounted: Vec<String> = merged
            .mounted_names()
            .into_iter()
            .filter(|n| {
                !n.starts_with(kb_mcp::KB_MCP_SERVER_NAME)
                    && !n.starts_with(grafana::GRAFANA_MCP_SERVER_NAME)
            })
            .collect();
        if !merged.aliases.is_empty() {
            lock(&self.rt)
                .session_mcp_aliases
                .insert(session.id.clone(), merged.aliases.clone());
        }
        let mcp_servers = Value::Array(merged.to_acp_mcp_servers());
        let sess_started = std::time::Instant::now();
        let resumed = if !task.scratch
            && !fresh
            && let Some(ref prev_sid) = session.engine_thread_id
        {
            client
                .request_timeout(
                    "session/load",
                    json!({"sessionId": prev_sid, "cwd": cwd.to_string_lossy(), "mcpServers": mcp_servers.clone()}),
                    resolved_timeouts.session_new,
                )
                .await
                .ok()
                .map(|r| (prev_sid.clone(), r))
        } else {
            None
        };

        let was_resumed = resumed.is_some();
        let (acp_sid, sess_resp) = match resumed {
            Some(pair) => {
                let sess_elapsed_ms = sess_started.elapsed().as_millis() as u64;
                acp::record_acp_startup_success(&agent_cfg.id, Some(init_elapsed_ms), Some(sess_elapsed_ms));
                self.persist_acp_startup_history();
                pair
            }
            None => {
                let sess_new_started = std::time::Instant::now();
                let r = match client
                    .request_timeout(
                        "session/new",
                        json!({"cwd": cwd.to_string_lossy(), "mcpServers": mcp_servers}),
                        resolved_timeouts.session_new,
                    )
                    .await
                {
                    Ok(v) => {
                        let sess_elapsed_ms = sess_new_started.elapsed().as_millis() as u64;
                        acp::record_acp_startup_success(&agent_cfg.id, Some(init_elapsed_ms), Some(sess_elapsed_ms));
                        self.persist_acp_startup_history();
                        v
                    }
                    Err(e) => {
                        if matches!(e, acp::AcpError::Timeout(_)) {
                            acp::record_acp_startup_timeout(&agent_cfg.id);
                            self.persist_acp_startup_history();
                        }
                        let excerpt = client.stderr_excerpt();
                        client.shutdown().await;
                        let relax_tag = if resolved_timeouts.cold_start_relaxed && resolved_timeouts.adaptive_relaxed {
                            " · 冷启动与历史耗时已自动放宽"
                        } else if resolved_timeouts.cold_start_relaxed {
                            " · 冷启动已自动放宽"
                        } else if resolved_timeouts.adaptive_relaxed {
                            " · 已按历史耗时自动放宽"
                        } else {
                            ""
                        };
                        let msg = if excerpt.is_empty() {
                            format!(
                                "{e}（自动等待上限 {}s{relax_tag}）",
                                resolved_timeouts.session_new.as_secs(),
                            )
                        } else {
                            let brief: String = excerpt.lines().take(3).collect::<Vec<_>>().join(" | ");
                            format!(
                                "{e}（自动等待上限 {}s{relax_tag}；stderr：{brief}）",
                                resolved_timeouts.session_new.as_secs(),
                            )
                        };
                        return Err(EngineError::Invalid(msg));
                    }
                };
                let sid = r
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| EngineError::Invalid("ACP session/new 未返回 sessionId".into()))?
                    .to_string();
                (sid, r)
            }
        };

        let supports_images = client
            .init
            .pointer("/agentCapabilities/promptCapabilities/image")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let caps = acp::parse_session_capabilities(&sess_resp, supports_images);
        let initial_model = caps.current_model;

        if session.engine_thread_id.as_deref() != Some(&acp_sid) {
            let s = lock(&self.store).set_session_thread(&session.id, &acp_sid)?;
            self.emit(EngineEvent::SessionUpdated { task_id: session.task_id.clone(), session: s });
        }

        let handle = Arc::new(AcpSessionHandle {
            agent_id: agent_cfg.id.clone(),
            task_id: session.task_id.clone(),
            session_id: session.id.clone(),
            acp_session_id: acp_sid,
            client: client.clone(),
            model_switch: caps.model_switch,
            mode_config_id: caps.mode_config_id,
            available_modes: caps.available_modes,
            current_mode: Mutex::new(caps.current_mode),
            thought: Mutex::new(AcpThought {
                config_id: caps.thought_config_id,
                available: caps.available_thoughts,
                current: caps.current_thought,
            }),
            instructions_sent: AtomicBool::new(was_resumed),
            kb_mcp_url: kb_url,
            grafana_fp: desired_grafana_fp,
            connectors_fp: desired_connectors_fp,
            agent_env_fp: desired_env_fp,
            connectors_mounted,
            readonly_blocked_mcps,
            disabled_native_mcps,
            model: Mutex::new(initial_model),
            active_turn: Mutex::new(None),
        });
        self.acp_sessions.lock().await.insert(session.id.clone(), handle.clone());

        let me = self.clone();
        let h_loop = handle.clone();
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                match msg {
                    acp::AcpInbound::Notification { method, params } => {
                        if method == "session/update" {
                            me.on_acp_update(&h_loop, &params);
                        }
                    }
                    acp::AcpInbound::Request { id, method, params } => {
                        me.on_acp_request(&h_loop, id, &method, params).await;
                    }
                    acp::AcpInbound::Fence(ack) => {
                        let _ = ack.send(());
                    }
                    acp::AcpInbound::Exited => {
                        {
                            let mut map = me.acp_sessions.lock().await;
                            if map.get(&h_loop.session_id).is_some_and(|cur| Arc::ptr_eq(cur, &h_loop)) {
                                map.remove(&h_loop.session_id);
                            }
                        }
                        let interrupted_turn = lock(&h_loop.active_turn).take();
                        if let Some(at) = interrupted_turn {
                            lock(&me.rt).active_tasks.remove(&h_loop.task_id);
                            me.task_exit_notify.notify_waiters();
                            let cancelled = at.cancel_requested
                                || lock(&me.rt).interrupt_requested.contains(&h_loop.task_id);
                            if cancelled {
                                let _ = me.finish_turn(
                                    &h_loop.task_id,
                                    &h_loop.session_id,
                                    &at.turn_id,
                                    TurnStatus::Interrupted,
                                    Some(("cancel_force_killed", "已强制清理未响应取消的 Agent 进程")),
                                );
                            } else {
                                let _ = me.finish_turn(
                                    &h_loop.task_id,
                                    &h_loop.session_id,
                                    &at.turn_id,
                                    TurnStatus::Failed,
                                    Some(("agent_crashed", "ACP Agent 进程意外退出")),
                                );
                                log_acp_stderr(&h_loop.client, &h_loop.task_id, &at.turn_id).await;
                            }
                        }
                        break;
                    }
                }
            }
        });

        Ok(handle)
    }

    fn on_acp_update(self: &Arc<Self>, h: &AcpSessionHandle, params: &Value) {
        let Some(upd) = params.get("update") else { return };
        let kind = upd.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");
        match kind {
            "config_option_update" => {
                let mut changed = false;
                if let Some(t) = AcpThought::read(upd) {
                    let mut guard = lock(&h.thought);
                    if guard.current != t.current {
                        changed = true;
                    }
                    *guard = t;
                }
                if upd.get("configOptions").is_some_and(Value::is_array) {
                    let caps = acp::parse_session_capabilities(upd, false);
                    if let Some(next_model) = caps.current_model {
                        let mut mguard = lock(&h.model);
                        if mguard.as_deref() != Some(next_model.as_str()) {
                            *mguard = Some(next_model);
                            changed = true;
                        }
                    }
                }
                if changed {
                    let cur_model = lock(&h.model).clone();
                    let cur_effort = lock(&h.thought)
                        .current
                        .clone()
                        .or_else(|| cur_model.as_deref().and_then(infer_effort_from_model));
                    let has_active = {
                        let mut ag = lock(&h.active_turn);
                        if let Some(at) = ag.as_mut() {
                            if let Some(ref m) = cur_model {
                                at.model = Some(m.clone());
                            }
                            if let Some(ref e) = cur_effort {
                                at.effort = Some(e.clone());
                            }
                            true
                        } else {
                            false
                        }
                    };
                    if has_active {
                        let (stage, label) = lock(&self.rt)
                            .live_progress
                            .get(&h.task_id)
                            .map(|p| (p.stage.clone(), p.label.clone()))
                            .unwrap_or_else(|| ("streaming".into(), "正在生成输出…".into()));
                        self.emit_progress(
                            &h.task_id,
                            &stage,
                            label,
                            cur_model.as_deref(),
                            cur_effort.as_deref(),
                        );
                    }
                }
            }
            "agent_message_chunk" => {
                let text = upd.pointer("/content/text").and_then(Value::as_str).unwrap_or("");
                if text.is_empty() {
                    return;
                }
                let mut guard = lock(&h.active_turn);
                if let Some(at) = guard.as_mut() {
                    at.agent_text.push_str(text);
                    let turn_id = at.turn_id.clone();
                    let item_id = at.agent_delta_id.clone();
                    drop(guard);
                    self.emit(EngineEvent::Delta {
                        task_id: h.task_id.clone(),
                        turn_id,
                        item_id,
                        kind: "agent".into(),
                        delta: text.to_string(),
                    });
                }
            }
            "agent_thought_chunk" => {
                let text = upd.pointer("/content/text").and_then(Value::as_str).unwrap_or("");
                if text.is_empty() {
                    return;
                }
                let mut guard = lock(&h.active_turn);
                if let Some(at) = guard.as_mut() {
                    at.reasoning_text.push_str(text);
                    let turn_id = at.turn_id.clone();
                    let item_id = at.think_delta_id.clone();
                    drop(guard);
                    self.emit(EngineEvent::Delta {
                        task_id: h.task_id.clone(),
                        turn_id,
                        item_id,
                        kind: "reasoning".into(),
                        delta: text.to_string(),
                    });
                }
            }
            "tool_call" | "tool_call_update" => {
                let call_id = upd.get("toolCallId").and_then(Value::as_str).unwrap_or("").to_string();
                let title = upd.get("title").and_then(Value::as_str).map(str::to_string);
                let status = upd.get("status").and_then(Value::as_str).unwrap_or("in_progress");
                let raw_input = extract_acp_tool_input(upd);
                let mut guard = lock(&h.active_turn);
                let Some(at) = guard.as_mut() else { return };
                let turn_id = at.turn_id.clone();
                if let Some(t) = title.clone() {
                    at.tool_titles.insert(call_id.clone(), t);
                }
                let resolved_title = title.or_else(|| at.tool_titles.get(&call_id).cloned()).unwrap_or_else(|| "tool".into());
                let detected_plan_tool = extract_acp_plan_tool_name(upd, &resolved_title)
                    .or_else(|| (!call_id.is_empty()).then(|| at.plan_tool_calls.get(&call_id).copied()).flatten());
                if let Some(canonical) = detected_plan_tool
                    && !call_id.is_empty()
                {
                    at.plan_tool_calls.insert(call_id.clone(), canonical);
                }
                let updated_plan = if let (Some(canonical), Some(input_val)) = (detected_plan_tool, raw_input.as_ref()) {
                    let is_incremental = matches!(canonical, "TaskCreate" | "TaskUpdate");
                    let should_apply = !is_incremental
                        || call_id.is_empty()
                        || at.applied_plan_calls.insert(call_id.clone());
                    if should_apply {
                        at.plan_tracker.apply_tool(canonical, input_val).and_then(|next_plan| {
                            if at.plan.as_ref() != Some(&next_plan) {
                                at.plan = Some(next_plan.clone());
                                Some(next_plan)
                            } else {
                                None
                            }
                        })
                    } else {
                        None
                    }
                } else {
                    None
                };
                if upd.get("kind").and_then(Value::as_str) == Some("execute") {
                    let command = upd.pointer("/rawInput/command").and_then(Value::as_str).unwrap_or(&resolved_title);
                    self.jobs.start(&NewJob {
                        task_id: &h.task_id,
                        session_id: &h.session_id,
                        turn_id: &turn_id,
                        item_key: &call_id,
                        kind: "command",
                        title: "",
                        command,
                        background: false,
                    });
                }
                let is_terminal = matches!(status, "completed" | "failed");
                let first_terminal = if is_terminal {
                    let dedup_key = if call_id.is_empty() {
                        format!("{}:{}", resolved_title, at.tool_call_count)
                    } else {
                        call_id.clone()
                    };
                    let inserted = at.observed_tool_calls.insert(dedup_key);
                    if inserted {
                        at.tool_call_count = at.tool_call_count.saturating_add(1);
                    }
                    inserted
                } else {
                    false
                };
                drop(guard);
                if let Some(plan_payload) = updated_plan {
                    self.emit_plan(&h.task_id, &turn_id, plan_payload);
                }
                self.track_tool(&turn_id, &call_id, !is_terminal);

                if is_terminal {
                    let (code, output) = jobs::acp_result(upd);
                    let ok = status == "completed" && code.unwrap_or(0) == 0;
                    self.jobs.finish_by_key(
                        &h.session_id,
                        &call_id,
                        if ok { JobStatus::Completed } else { JobStatus::Failed },
                        code,
                        Some(&output),
                        None,
                    );
                    let payload = json!({
                        "id": call_id,
                        "type": resolved_title,
                        "status": status,
                        "kind": upd.get("kind"),
                        "rawInput": upd.get("rawInput"),
                        "rawOutput": upd.get("rawOutput"),
                    });
                    if let Ok(Some(it)) = lock(&self.store).append_item(&turn_id, ItemKind::ToolCall, Some(&call_id), &payload) {
                        self.emit(EngineEvent::ItemAppended { task_id: h.task_id.clone(), item: it });
                    }
                    let tool_kind = upd.get("kind").and_then(Value::as_str).unwrap_or("");
                    if tool_kind == "edit" {
                        self.emit(EngineEvent::DiffUpdated { task_id: h.task_id.clone(), turn_id: turn_id.clone() });
                    }
                    // 追踪 ACP Agent 自主选读本地知识库文件（read_file / view_file / shell cat 等）
                    let low_title = resolved_title.to_lowercase();
                    if matches!(tool_kind, "read" | "execute" | "search")
                        || low_title.contains("read")
                        || low_title.contains("file")
                        || low_title.contains("cat")
                        || low_title.contains("docs/")
                        || low_title.contains(".ai/")
                    {
                        let mut probe = resolved_title.clone();
                        if let Some(raw_in) = upd.get("rawInput") {
                            for key in ["path", "Path", "file_path", "filePath", "command", "CommandLine"] {
                                if let Some(s) = raw_in.get(key).and_then(Value::as_str) {
                                    probe.push(' ');
                                    probe.push_str(s);
                                }
                            }
                            if let Some(s) = raw_in.as_str() {
                                probe.push(' ');
                                probe.push_str(s);
                            }
                        }
                        self.on_kb_local_read(&h.task_id, &turn_id, &probe);
                    }
                    if first_terminal && (detected_plan_tool.is_none() || status == "failed") {
                        let obs = acp_tool_observation(tool_kind, &resolved_title, status, upd.get("rawInput"), upd.get("rawOutput"));
                        self.observe_turn_guard(&h.task_id, &h.session_id, &turn_id, None, obs);
                    }
                } else {
                    self.emit(EngineEvent::ItemLive {
                        task_id: h.task_id.clone(),
                        turn_id,
                        item: json!({"id": call_id, "type": resolved_title}),
                    });
                }
            }
            "plan" => {
                if let Some(entries) = upd.get("entries").and_then(Value::as_array) {
                    let plan: Vec<Value> = entries
                        .iter()
                        .filter_map(|e| {
                            let text = e
                                .get("content")
                                .or_else(|| e.get("step"))
                                .or_else(|| e.get("title"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .trim();
                            if text.is_empty() {
                                return None;
                            }
                            let st = normalize_plan_status(
                                e.get("status").and_then(Value::as_str).unwrap_or("pending"),
                            );
                            let mut obj = json!({"step": text, "status": st});
                            if let Some(af) = e.get("activeForm").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                                obj["activeForm"] = json!(af.trim());
                            }
                            Some(obj)
                        })
                        .collect();
                    let mut payload = json!({"plan": plan});
                    if let Some(exp) = upd.get("explanation").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                        payload["explanation"] = json!(exp.trim());
                    }
                    let turn_id = {
                        let mut guard = lock(&h.active_turn);
                        guard.as_mut().map(|a| {
                            a.plan_tracker.sync_from_plan(&payload);
                            a.plan = Some(payload.clone());
                            a.turn_id.clone()
                        })
                    };
                    if let Some(turn_id) = turn_id {
                        self.emit_plan(&h.task_id, &turn_id, payload);
                    }
                }
            }
            _ => {}
        }
    }

    async fn on_acp_request(&self, h: &AcpSessionHandle, id: Value, method: &str, params: Value) {
        if method != "session/request_permission" {
            let _ = h.client.respond_error(id, -32601, "DevPulse 暂不支持该 ACP 反向请求").await;
            return;
        }
        let active_info = lock(&h.active_turn)
            .as_ref()
            .map(|a| (a.turn_id.clone(), a.read_only));
        let (turn_id, is_read_only) = match active_info {
            Some(info) => info,
            None => {
                let _ = h.client.respond(id, acp::permission_response(&params, "cancel")).await;
                return;
            }
        };
        let title = params
            .pointer("/toolCall/title")
            .and_then(Value::as_str)
            .unwrap_or("受限操作");
        let kind = params.pointer("/toolCall/kind").and_then(Value::as_str).unwrap_or("");
        // Opus D4：只读阶段严格白名单——无只读标记的用户 MCP 工具与未知/写类型一律默认拒绝（即使 FullAccess 也不得放行）
        if is_read_only {
            if !agents::mcp_merge::is_acp_tool_allowed_in_readonly(kind, title, &h.readonly_blocked_mcps) {
                let _ = h.client.respond(id, acp::permission_response(&params, "cancel")).await;
                if let Ok(Some(it)) = lock(&self.store).append_item(
                    &turn_id,
                    ItemKind::Notice,
                    None,
                    &json!({"type": "notice", "text": format!("只读分析阶段已自动拦截写/未确认只读操作：{title}")}),
                ) {
                    self.emit(EngineEvent::ItemAppended { task_id: h.task_id.clone(), item: it });
                }
                return;
            }
        }
        // ARC-03：显式停用的本机原生 MCP 工具通过 ACP 审批硬拒
        if let Some(blocked_srv) = agents::mcp_merge::is_acp_tool_explicitly_disabled(title, &h.disabled_native_mcps) {
            let _ = h.client.respond(id, acp::permission_response(&params, "cancel")).await;
            if let Ok(Some(it)) = lock(&self.store).append_item(
                &turn_id,
                ItemKind::Notice,
                None,
                &json!({"type": "notice", "text": format!("已拦截停用的本机外部工具服务（{blocked_srv}）：{title}")}),
            ) {
                self.emit(EngineEvent::ItemAppended { task_id: h.task_id.clone(), item: it });
            }
            return;
        }
        // 插件钩子 on_approval_request（只能收紧 deny / force_human，严禁自动放行）
        let project_id_for_hook = lock(&self.store)
            .get_task(&h.task_id)
            .ok()
            .and_then(|t| if t.scratch { None } else { t.project_id });
        let (hook_decision, hook_notices) = self
            .plugins
            .run_on_approval_request_hooks(
                project_id_for_hook.as_deref(),
                &h.task_id,
                method,
                &params,
                None,
            )
            .await;
        for note in hook_notices {
            if let Ok(Some(it)) = lock(&self.store).append_item(
                &turn_id,
                ItemKind::Notice,
                None,
                &json!({"type": "notice", "text": note}),
            ) {
                self.emit(EngineEvent::ItemAppended { task_id: h.task_id.clone(), item: it });
            }
        }
        let mut force_human_by_plugin = false;
        let mut force_human_reason: Option<String> = None;
        match hook_decision {
            crate::plugins::protocol::ApprovalTightenDecision::Deny { plugin, reason } => {
                let _ = h.client.respond(id, acp::permission_response(&params, "cancel")).await;
                if let Ok(Some(it)) = lock(&self.store).append_item(
                    &turn_id,
                    ItemKind::Notice,
                    None,
                    &json!({"type": "notice", "text": format!("插件「{plugin}」已拦截操作（{title}）：{reason}")}),
                ) {
                    self.emit(EngineEvent::ItemAppended { task_id: h.task_id.clone(), item: it });
                }
                return;
            }
            crate::plugins::protocol::ApprovalTightenDecision::ForceHuman { reason, .. } => {
                force_human_by_plugin = true;
                force_human_reason = Some(reason);
            }
            crate::plugins::protocol::ApprovalTightenDecision::Pass => {}
        }
        let (bot_id_opt, assessment) = self.assess_task_approval(
            &h.task_id,
            method,
            &params,
            force_human_by_plugin,
            force_human_reason.as_deref(),
        );
        let is_bot_task = bot_id_opt.is_some();
        if let Some(auto_dec) = self.decide_auto_approval(
            &h.task_id,
            &h.session_id,
            is_read_only,
            force_human_by_plugin,
            is_bot_task,
            &assessment,
        ) {
            let _ = h.client.respond(id, acp::permission_response(&params, auto_dec)).await;
            return;
        }
        let can_bot_approve = is_bot_task && assessment.can_bot_approve();
        let approval_id = ids::new_id();
        lock(&self.rt).approvals.insert(
            approval_id.clone(),
            PendingApproval {
                rpc_id: id,
                method: method.to_string(),
                params: params.clone(),
                task_id: h.task_id.clone(),
                session_id: h.session_id.clone(),
                turn_id: turn_id.clone(),
                backend: ApprovalBackend::Acp(h.client.clone()),
                dangerous: assessment.dangerous,
                danger_reason: assessment.danger_reason.clone(),
                desktop_only: assessment.desktop_only,
                force_human_by_plugin,
                bot_managed: is_bot_task,
            },
        );
        let title = params
            .pointer("/toolCall/title")
            .and_then(Value::as_str)
            .unwrap_or("请求执行受限操作");
        let payload = json!({
            "type": "approvalRequest",
            "approvalId": approval_id,
            "method": method,
            "botManaged": is_bot_task,
            "canBotApprove": can_bot_approve,
            "approvalLocation": if can_bot_approve { "desktop_or_bot" } else { "desktop_only" },
            "dangerous": assessment.dangerous,
            "dangerReason": assessment.danger_reason,
            "params": {
                "command": title,
                "reason": params.pointer("/toolCall/kind").and_then(Value::as_str).unwrap_or("ACP 权限审批"),
                "raw": params,
            }
        });
        if let Ok(Some(it)) = lock(&self.store).append_item(&turn_id, ItemKind::ApprovalRequest, None, &payload) {
            self.emit(EngineEvent::ItemAppended { task_id: h.task_id.clone(), item: it });
        }
        self.notify_bot_approval_needed(&h.task_id, &turn_id, &approval_id, title, title, "acp", &assessment);
        if let Ok(s) = lock(&self.store).set_session_status(&h.session_id, SessionStatus::WaitingInput) {
            self.emit(EngineEvent::SessionUpdated { task_id: h.task_id.clone(), session: s });
        }
        if !can_bot_approve {
            let _ = lock(&self.store).set_task_status(&h.task_id, TaskStatus::Attention);
        }
        self.emit_task(&h.task_id);
        if !can_bot_approve {
            let (ntitle, nbody) = if assessment.dangerous {
                let why = assessment.danger_reason.as_deref().unwrap_or("危险操作");
                ("危险操作需桌面确认".into(), format!("{}：{}（{}）", h.agent_id, title, why))
            } else {
                ("等待你的审批".into(), format!("{}：{}", h.agent_id, title))
            };
            self.emit(EngineEvent::Notify {
                task_id: h.task_id.clone(),
                title: ntitle,
                body: nbody,
                level: "warn".into(),
                engine: Some(h.agent_id.clone()),
                additions: None,
                deletions: None,
            });
        }
    }

    async fn dispatch_stream_cli(
        self: &Arc<Self>,
        task: &Task,
        session: &Session,
        agent_cfg: &AgentConfig,
        input: DispatchInput,
        switched_agent: bool,
    ) -> Result<Turn> {
        let task_id = task.id.clone();
        let text = input.text.trim().to_string();
        let read_only = input.read_only;
        let intent = input.intent.as_deref().unwrap_or("auto");
        let fresh = intent == "fresh_context";

        if lock(&self.rt).active_tasks.contains(&task_id) {
            return Err(EngineError::Invalid(format!("{} 当前回合仍在运行，请先停止后再发送", agent_cfg.name)));
        }

        let cwd = session
            .cwd
            .clone()
            .ok_or_else(|| EngineError::Invalid("会话工作目录未就绪".into()))?;
        let cfg_clone = agent_cfg.clone();
        let bin = tokio::task::spawn_blocking(move || agents::locate_binary(&cfg_clone))
            .await
            .ok()
            .flatten()
            .ok_or_else(|| EngineError::Invalid(format!("未找到 {} 可执行文件，请在「设置 → Agent」检查路径或安装该 CLI", agent_cfg.name)))?;

        let is_first_or_fresh = fresh || switched_agent || session.engine_thread_id.is_none();
        let was_prev_read_only = !fresh
            && !switched_agent
            && lock(&self.store)
                .session_last_turn_was_read_only(&session.id)
                .unwrap_or(false);
        let project_id = if task.scratch { None } else { task.project_id.as_deref() };
        let stream_kb_mcp_url = if agent_cfg.driver == DriverKind::ClaudeStream {
            self.ensure_kb_mcp_url(task, session, agent_cfg).await
        } else {
            None
        };
        let target_env = self.resolve_task_target_env(task);
        let is_capsule_task = is_capsule_relay_task(task);
        let stream_grafana_url = if agent_cfg.driver == DriverKind::ClaudeStream {
            self.grafana
                .ensure_mcp_url_scoped(&task.id, project_id, target_env.as_deref(), is_capsule_task)
                .await
        } else {
            None
        };
        let stream_custom_mounted = if agent_cfg.driver == DriverKind::ClaudeStream {
            self.connectors.discover_best_effort(project_id).await;
            let mut m = self.connectors.mount_for_agent(&task.id, project_id, &agent_cfg.id).await;
            m.extend(
                self.plugins
                    .mount_mcps_for_project(project_id, target_env.as_deref())
                    .await,
            );
            m
        } else {
            Vec::new()
        };
        let mut stream_mcp_mounted = Vec::new();
        if stream_kb_mcp_url.is_some() {
            stream_mcp_mounted.push(kb_mcp::KB_MCP_SERVER_NAME.to_string());
        }
        if stream_grafana_url.is_some() {
            stream_mcp_mounted.push(grafana::GRAFANA_MCP_SERVER_NAME.to_string());
        }
        for mc in &stream_custom_mounted {
            stream_mcp_mounted.push(mc.server_name.clone());
        }
        let phase_prompt_tok = if read_only {
            knowledge::estimate_tokens(&self.read_only_phase_prompt(&task.id))
        } else if was_prev_read_only {
            knowledge::estimate_tokens(&guardrail::format_execution_resume_prompt())
        } else {
            0
        };
        let stream_model_hint = input
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| agent_cfg.default_model.clone());
        let system_prompt_tokens =
            knowledge::estimate_tokens(&self.instructions_for_agent(
                project_id,
                Some(agent_cfg),
                stream_model_hint.as_deref(),
            )) + phase_prompt_tok;
        let files = self.collect_attachments(&task_id, input.attachments.clone()).await?;
        let kb_plan = if task.scratch {
            None
        } else {
            self.emit_progress(
                &task_id,
                "context",
                "正在装载项目知识库与上下文…",
                stream_model_hint.as_deref(),
                input.effort.as_deref().or(agent_cfg.default_effort.as_deref()),
            );
            let prep_rx = self.arm_prep_cancel(&task_id);
            let kb_res = tokio::select! {
                p = self.build_knowledge_plan(
                    task,
                    session,
                    agent_cfg,
                    None,
                    &text,
                    fresh,
                    read_only,
                    input.task_profile,
                    stream_kb_mcp_url.is_some(),
                    stream_mcp_mounted,
                    system_prompt_tokens,
                ) => {
                    self.clear_prep_cancel(&task_id);
                    Some(p)
                }
                _ = prep_rx => {
                    self.clear_prep_cancel(&task_id);
                    None
                }
            };
            if kb_res.is_none() || lock(&self.rt).interrupt_requested.contains(&task_id) {
                self.mark_task_stopped_preserving_workspace(&task_id, &session.id);
                return Err(EngineError::Invalid("任务已手动停止".into()));
            }
            kb_res.unwrap()
        };

        let ti = match intent {
            "start" => TurnIntent::Start,
            "fresh_context" => TurnIntent::FreshContext,
            _ => TurnIntent::FollowUp,
        };
        let turn = lock(&self.store).start_turn(&session.id, ti, &text)?;
        self.emit_pending_workspace_fallback_notice(&task.id, &session.id, &turn.id);
        if read_only {
            lock(&self.rt).readonly_turns.insert(turn.id.clone());
            // 先取文案再加锁：生成文案也要读库
            let phase_notice = self.read_only_notice(&task.id);
            if let Ok(Some(it)) = lock(&self.store).append_item(
                &turn.id,
                ItemKind::Notice,
                None,
                &phase_notice,
            ) {
                self.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
            }
        }
        if switched_agent {
            if let Ok(Some(it)) = lock(&self.store).append_item(
                &turn.id,
                ItemKind::Notice,
                None,
                &json!({"type": "notice", "text": format!("已切换执行 Agent 为 {}（保留当前工作区与改动）", agent_cfg.name)}),
            ) {
                self.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
            }
        }
        if fresh {
            if let Ok(Some(it)) = lock(&self.store).append_item(
                &turn.id,
                ItemKind::Notice,
                None,
                &json!({"type": "notice", "text": "已开启新上下文（保留工作区与改动）"}),
            ) {
                self.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
            }
        }
        if let Ok(Some(it)) = lock(&self.store).append_item(
            &turn.id,
            ItemKind::UserMessage,
            None,
            &json!({"type": "userMessage", "content": [text_input(&text)]}),
        ) {
            self.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
        }
        self.record_attachments(&task_id, &turn.id, &files);
        if let Some(ref plan) = kb_plan {
            self.record_knowledge_plan(&task_id, None, &turn.id, plan);
        }

        let model = input
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| agent_cfg.default_model.clone());

        // P1：静态前缀前置、易变内容后置（项目静态前缀 → 动态索引 → 阶段锚点 → 附件 + 用户正文 → 署名提示最末）
        let static_kb_prefix = kb_plan
            .as_ref()
            .map(|p| p.static_prefix.as_str())
            .filter(|s| !s.trim().is_empty());
        let dynamic_kb_context = kb_plan
            .as_ref()
            .map(|p| p.dynamic_context.as_str())
            .filter(|s| !s.trim().is_empty());
        let dynamic_kb_context = self.with_fork_context(&task.id, fresh, switched_agent, dynamic_kb_context);
        let dynamic_kb_context = self.with_workspace_guard_context(session, is_first_or_fresh, dynamic_kb_context);
        let dynamic_kb_context = dynamic_kb_context.as_deref();
        let arb_anchor = kb_plan
            .as_ref()
            .and_then(|p| agents::dedup::format_slot_arbitration_anchor(&p.manifest.resolutions));
        let phase_prompt = if read_only {
            Some(self.read_only_phase_prompt(&task.id))
        } else if was_prev_read_only {
            Some(guardrail::format_execution_resume_prompt())
        } else {
            None
        };
        let coauthor_tail = self.coauthor_user_tail_hint(Some(agent_cfg), model.as_deref(), read_only);
        let prompt_text = assemble_text_user_prompt(
            None,
            static_kb_prefix,
            dynamic_kb_context,
            arb_anchor.as_deref(),
            phase_prompt.as_deref(),
            &files,
            &text,
            coauthor_tail.as_deref(),
        );
        let prev_session_effort = if is_first_or_fresh {
            None
        } else {
            lock(&self.rt)
                .session_efforts
                .get(&session.id)
                .cloned()
                .or_else(|| {
                    lock(&self.store).task_detail(&task.id).ok().and_then(|d| {
                        let sess_turn_ids: HashSet<&str> = d
                            .turns
                            .iter()
                            .filter(|t| t.session_id == session.id)
                            .map(|t| t.id.as_str())
                            .collect();
                        d.usage
                            .iter()
                            .find(|u| sess_turn_ids.contains(u.turn_id.as_str()) && u.effort.is_some())
                            .and_then(|u| u.effort.clone())
                    })
                })
        };
        let supported_efforts = self.cached_supported_efforts(&agent_cfg.id, model.as_deref());
        let effort = guardrail::resolve_turn_effort(
            input.effort.as_deref(),
            agent_cfg.default_effort.as_deref(),
            prev_session_effort.as_deref(),
            read_only,
            was_prev_read_only,
            is_first_or_fresh,
            supported_efforts.as_deref(),
        );
        if let Some(ref e) = effort {
            lock(&self.rt).session_efforts.insert(session.id.clone(), e.clone());
        }
        self.emit_progress(
            &task_id,
            "agent_boot",
            format!("正在启动 {} 进程并等待输出流…", agent_cfg.name),
            model.as_deref(),
            effort.as_deref(),
        );
        let project_id = if task.scratch { None } else { task.project_id.as_deref() };
        // TS-02：仅首轮/新上下文注入稳定系统提示（不含只读禁令），绝不在后续续接时反复变更系统提示
        let system_append = if session.engine_thread_id.is_none() || fresh {
            Some(self.instructions_for_agent(project_id, Some(agent_cfg), model.as_deref()))
        } else {
            None
        };
        let resume_session_id = if fresh { None } else { session.engine_thread_id.clone() };
        let cwd_path = PathBuf::from(&cwd);
        let parsed_native = self.agent_profile_context(&agent_cfg.id, project_id, Some(&cwd_path), false);
        let native_mcps = parsed_native.native_mcps.clone();
        let readonly_blocked_mcps = agents::mcp_merge::collect_readonly_blocked_native_mcps(&native_mcps);
        let mut disabled_mcp_servers: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        // Grok 仍为单轮 CLI，保留只读禁写 MCP 参数；Claude 锁死 --disallowedTools 不随阶段变化，
        // 未确认只读的原生 MCP 改在 can_use_tool 审批回调里按 read_only 硬拦截，保护 Anthropic tools 缓存。
        if read_only && agent_cfg.driver != DriverKind::ClaudeStream {
            for srv in &readonly_blocked_mcps {
                disabled_mcp_servers.insert(srv.clone());
            }
        }
        for m in parsed_native.profile.mcps.iter().filter(|m| m.overridden && !m.effective_enabled) {
            disabled_mcp_servers.insert(m.name.clone());
        }
        let disabled_skills: Vec<String> = {
            let mut list: Vec<String> = parsed_native
                .profile
                .skills
                .iter()
                .filter(|s| s.shadowed_by.is_none() && s.overridden && !s.effective_enabled)
                .map(|s| s.name.clone())
                .collect();
            list.sort();
            list.dedup();
            list
        };
        let mut claude_readonly_allowed_mcps: Vec<String> = Vec::new();
        let mcp_config_json = if agent_cfg.driver == DriverKind::ClaudeStream {
            let existing_aliases = if fresh {
                BTreeMap::new()
            } else {
                lock(&self.rt)
                    .session_mcp_aliases
                    .get(&session.id)
                    .cloned()
                    .unwrap_or_default()
            };
            let task_headers =
                BTreeMap::from([(crate::mcp_loopback::HEADER_TASK_ID.to_string(), task.id.clone())]);
            let mut dp_specs: Vec<agents::mcp_merge::DevPulseMcpSpec> = Vec::new();
            if let Some(url) = stream_kb_mcp_url {
                dp_specs.push(agents::mcp_merge::DevPulseMcpSpec {
                    base_name: kb_mcp::KB_MCP_SERVER_NAME.into(),
                    url,
                    target_key: None,
                    readonly_enforced: true,
                    enabled_tools: None,
                    headers: task_headers.clone(),
                    startup_timeout_sec: 10,
                    tool_timeout_sec: 20,
                });
            }
            if let Some(url) = stream_grafana_url {
                dp_specs.push(agents::mcp_merge::DevPulseMcpSpec {
                    base_name: grafana::GRAFANA_MCP_SERVER_NAME.into(),
                    url,
                    target_key: None,
                    readonly_enforced: true,
                    enabled_tools: None,
                    headers: task_headers.clone(),
                    startup_timeout_sec: 15,
                    tool_timeout_sec: 30,
                });
            }
            for mc in &stream_custom_mounted {
                dp_specs.push(agents::mcp_merge::DevPulseMcpSpec {
                    base_name: mc.server_name.clone(),
                    url: mc.url.clone(),
                    target_key: mc.target_key.clone(),
                    readonly_enforced: mc.readonly_only,
                    enabled_tools: mc.enabled_tools.clone(),
                    headers: task_headers.clone(),
                    startup_timeout_sec: 15,
                    tool_timeout_sec: 30,
                });
            }
            // P0：Claude MCP 合并与 --disallowedTools 跨阶段保持稳定（不因 read_only 切换而改写工具表）；
            // 只读受控服务本身 readonly_enforced=true，普通写工具/未确认只读 MCP 由 can_use_tool 回调硬拦截。
            let merged = agents::mcp_merge::merge_mcp_servers(
                &native_mcps,
                dp_specs,
                false,
                true,
                &existing_aliases,
                0,
            );
            for srv in &merged.disable_native_servers {
                disabled_mcp_servers.insert(srv.clone());
            }
            for (assigned, spec) in &merged.devpulse_servers {
                if spec.readonly_enforced {
                    claude_readonly_allowed_mcps.push(assigned.clone());
                }
            }
            if !merged.aliases.is_empty() {
                lock(&self.rt)
                    .session_mcp_aliases
                    .insert(session.id.clone(), merged.aliases.clone());
            }
            merged.to_claude_mcp_config_json()
        } else {
            None
        };

        let disabled_mcp_servers_vec: Vec<String> = disabled_mcp_servers.into_iter().collect();
        let stable_system_fp_text = self.instructions_for_agent(project_id, Some(agent_cfg), model.as_deref());
        let runtime_mode = self.driver_runtime_mode(&task_id);
        let req = stream_cli::StreamCliRequest {
            driver: agent_cfg.driver,
            binary: bin,
            extra_args: agent_cfg.args.clone(),
            cwd: PathBuf::from(&cwd),
            prompt: prompt_text,
            system_append,
            resume_session_id,
            model: model.clone(),
            effort: effort.clone(),
            mode: runtime_mode,
            read_only,
            mcp_config_json,
            disabled_mcp_servers: disabled_mcp_servers_vec.clone(),
            disabled_skills,
            extra_env: agents::proxy::env_for(&agent_cfg.id),
        };
        let claude_fp = if agent_cfg.driver == DriverKind::ClaudeStream {
            Some(stream_cli::compute_claude_session_fingerprint(&req, Some(&stable_system_fp_text)))
        } else {
            None
        };
        let claude_policy = stream_cli::ClaudeTurnPermissionPolicy {
            read_only,
            mode: runtime_mode,
            readonly_blocked_mcps,
            disabled_native_mcps: disabled_mcp_servers_vec,
            readonly_allowed_mcps: claude_readonly_allowed_mcps,
        };

        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        {
            let mut rt = lock(&self.rt);
            rt.active_tasks.insert(task_id.clone());
            rt.stream_cancels.insert(task_id.clone(), cancel_tx);
        }
        self.begin_turn_guard(&task_id, &session.id, &turn.id, read_only);
        let s = lock(&self.store).set_session_status(&session.id, SessionStatus::Running)?;
        self.emit(EngineEvent::SessionUpdated { task_id: task_id.clone(), session: s });
        self.emit(EngineEvent::TurnUpdated { task_id: task_id.clone(), turn: turn.clone() });
        self.emit_progress(
            &task_id,
            "streaming",
            format!("{} 已接手，等待输出流…", agent_cfg.name),
            model.as_deref(),
            effort.as_deref(),
        );
        self.emit_task(&task_id);

        let engine = self.clone();
        let sess_id = session.id.clone();
        let turn_id = turn.id.clone();
        let stream_agent_id = session.engine.clone();
        tokio::spawn(async move {
            let mut detected_model = model.clone();
            let mut detected_effort = effort.clone().or_else(|| model.as_deref().and_then(infer_effort_from_model));
            let latest_model = Mutex::new(model);
            let latest_effort = Mutex::new(detected_effort.clone());
            let recorded_usage = AtomicBool::new(false);
            let recorded_agent_msg = AtomicBool::new(false);
            let mut pending_tools: HashMap<String, (ItemKind, String, String)> = HashMap::new();
            let plan_tracker = Mutex::new(StreamPlanTracker::default());
            let mut calls: i64 = 0;
            let mut calls_exact = true;
            let mut cum = Tokens::default();
            let mut messages: HashMap<String, Tokens> = HashMap::new();
            let mut last_context: i64 = 0;
            let mut peak_context: i64 = 0;
            let mut context_window: Option<i64> = None;

            let mut handle_event = |ev: stream_cli::StreamCliEvent| match ev {
                stream_cli::StreamCliEvent::SessionId(sid) => {
                    if let Ok(s) = lock(&engine.store).set_session_thread(&sess_id, &sid) {
                        engine.emit(EngineEvent::SessionUpdated { task_id: task_id.clone(), session: s });
                    }
                }
                stream_cli::StreamCliEvent::Model(m) => {
                    detected_model = Some(m.clone());
                    *lock(&latest_model) = Some(m.clone());
                    if detected_effort.is_none()
                        && let Some(inferred) = infer_effort_from_model(&m)
                    {
                        detected_effort = Some(inferred.clone());
                        *lock(&latest_effort) = Some(inferred);
                    }
                    engine.emit_progress(
                        &task_id,
                        "streaming",
                        "正在生成输出…",
                        Some(m.as_str()),
                        detected_effort.as_deref(),
                    );
                }
                stream_cli::StreamCliEvent::Effort(e) => {
                    detected_effort = Some(e.clone());
                    *lock(&latest_effort) = Some(e.clone());
                    engine.emit_progress(
                        &task_id,
                        "streaming",
                        "正在生成输出…",
                        detected_model.as_deref(),
                        Some(e.as_str()),
                    );
                }
                stream_cli::StreamCliEvent::Delta { item_id, kind, text } => {
                    engine.emit(EngineEvent::Delta {
                        task_id: task_id.clone(),
                        turn_id: turn_id.clone(),
                        item_id,
                        kind,
                        delta: text,
                    });
                }
                stream_cli::StreamCliEvent::Reasoning(r) => {
                    if let Ok(Some(it)) = lock(&engine.store).append_item(
                        &turn_id,
                        ItemKind::Reasoning,
                        None,
                        &json!({"type": "reasoning", "summary": [r]}),
                    ) {
                        engine.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
                    }
                }
                stream_cli::StreamCliEvent::AgentText(t) => {
                    recorded_agent_msg.store(true, Ordering::Relaxed);
                    if let Ok(Some(it)) = lock(&engine.store).append_item(
                        &turn_id,
                        ItemKind::AgentMessage,
                        None,
                        &json!({"type": "agentMessage", "text": t}),
                    ) {
                        engine.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
                    }
                }
                stream_cli::StreamCliEvent::ToolUse { id, name, input } => {
                    if let Some(plan_val) = lock(&plan_tracker).apply_tool(&name, &input) {
                        engine.emit_plan(&task_id, &turn_id, plan_val);
                    }
                    let kind = match stream_cli::classify_tool_name(&name) {
                        "command" => ItemKind::Command,
                        "file_change" => ItemKind::FileChange,
                        _ => ItemKind::ToolCall,
                    };
                    let target = if kind == ItemKind::Command {
                        input.get("command").and_then(Value::as_str).unwrap_or(&name).to_string()
                    } else if kind == ItemKind::FileChange {
                        input
                            .get("file_path")
                            .or_else(|| input.get("path"))
                            .and_then(Value::as_str)
                            .unwrap_or("file")
                            .to_string()
                    } else {
                        extract_tool_target(&input)
                    };
                    let is_agent_call = matches!(name.as_str(), "Agent" | "Task");
                    if kind == ItemKind::Command || is_agent_call || name == "Monitor" {
                        let text = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or_default();
                        engine.jobs.start(&NewJob {
                            task_id: &task_id,
                            session_id: &sess_id,
                            turn_id: &turn_id,
                            item_key: &id,
                            kind: if is_agent_call { "subagent" } else { "command" },
                            title: text("description"),
                            command: text(if is_agent_call { "prompt" } else { "command" }),
                            background: input.get("run_in_background").and_then(Value::as_bool).unwrap_or(false),
                        });
                    }
                    let payload = if kind == ItemKind::Command {
                        json!({"id": id, "type": "commandExecution", "command": target, "input": input})
                    } else if kind == ItemKind::FileChange {
                        json!({"id": id, "type": "fileChange", "changes": [{"path": target, "kind": {"type": "edit"}, "diff": ""}]})
                    } else {
                        json!({"id": id, "type": name, "input": input})
                    };
                    let eid = if id.is_empty() { None } else { Some(id.as_str()) };
                    if let Ok(Some(it)) = lock(&engine.store).append_item(&turn_id, kind, eid, &payload) {
                        engine.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
                    }
                    let name_low = name.to_lowercase();
                    if kind == ItemKind::Command
                        || matches!(name_low.as_str(), "read" | "read_file" | "view_file" | "cat" | "grep" | "glob")
                        || name_low.contains("read")
                    {
                        let mut probe = target.clone();
                        for key in ["file_path", "path", "Path", "filePath"] {
                            if let Some(s) = input.get(key).and_then(Value::as_str) {
                                probe.push(' ');
                                probe.push_str(s);
                            }
                        }
                        engine.on_kb_local_read(&task_id, &turn_id, &probe);
                    }
                    engine.track_tool(&turn_id, &id, true);
                    if kind == ItemKind::FileChange {
                        if calls == 0 && (detected_model.is_some() || detected_effort.is_some()) {
                let u = TurnUsage {
                    turn_id: turn_id.clone(),
                    model: detected_model.clone(),
                    effort: detected_effort.clone(),
                    input: cum.input,
                    cached: cum.cache_read.unwrap_or(0),
                    output: cum.output,
                    reasoning: cum.reasoning,
                    total: cum.total,
                    calls,
                    last_context,
                    peak_context,
                    context_window,
                    cache_write: cum.cache_write,
                };
                let _ = lock(&engine.store).set_turn_usage(&u, cum.evidence(false, false));
                engine.emit(EngineEvent::UsageUpdated { task_id: task_id.clone(), usage: u });
            }
            engine.emit(EngineEvent::DiffUpdated { task_id: task_id.clone(), turn_id: turn_id.clone() });
                        engine.observe_turn_guard(
                            &task_id,
                            &sess_id,
                            &turn_id,
                            None,
                            guardrail::ToolObservation::FileChange { paths: vec![target] },
                        );
                    } else if id.is_empty() {
                        let obs = if kind == ItemKind::Command {
                            guardrail::ToolObservation::Command { command: target, exit_code: None, output_excerpt: String::new() }
                        } else {
                            guardrail::ToolObservation::ToolCall { name, target, is_error: false, error_excerpt: String::new() }
                        };
                        engine.observe_turn_guard(&task_id, &sess_id, &turn_id, None, obs);
                    } else {
                        pending_tools.insert(id, (kind, name, target));
                    }
                }
                stream_cli::StreamCliEvent::TaskStarted { tool_use_id, task_id: engine_job, background, output_path } => {
                    if background {
                        engine.jobs.to_background(&sess_id, &tool_use_id, &engine_job, output_path.as_deref());
                    }
                }
                stream_cli::StreamCliEvent::TaskFinished {
                    tool_use_id: _,
                    task_id: engine_job,
                    status,
                    exit_code,
                    output_path: _,
                    duration_ms,
                    summary,
                } => {
                    let status = match status.as_str() {
                        "completed" => JobStatus::Completed,
                        "failed" => JobStatus::Failed,
                        _ => JobStatus::Stopped,
                    };
                    let exit_code = exit_code.or((status == JobStatus::Completed).then_some(0));
                    engine.jobs.finish_background(&sess_id, &engine_job, status, exit_code, &summary, duration_ms);
                }
                stream_cli::StreamCliEvent::ToolResult { tool_use_id, content, is_error } => {
                    let (code, body) = if is_error { jobs::split_exit_code(&content) } else { (Some(0), content.as_str()) };
                    engine.jobs.finish_foreground(
                        &sess_id,
                        &tool_use_id,
                        if is_error { JobStatus::Failed } else { JobStatus::Completed },
                        code,
                        body,
                    );
                    engine.track_tool(&turn_id, &tool_use_id, false);
                    if let Some((kind, name, target)) = pending_tools.remove(&tool_use_id) {
                        let obs = if kind == ItemKind::Command {
                            guardrail::ToolObservation::Command {
                                command: target,
                                exit_code: Some(if is_error { 1 } else { 0 }),
                                output_excerpt: content,
                            }
                        } else {
                            guardrail::ToolObservation::ToolCall {
                                name,
                                target,
                                is_error,
                                error_excerpt: if is_error { content } else { String::new() },
                            }
                        };
                        engine.observe_turn_guard(&task_id, &sess_id, &turn_id, None, obs);
                    }
                }
                stream_cli::StreamCliEvent::Usage { tokens, message_id, is_cumulative, context_window: reported_window } => {
                    if let Some(w) = reported_window {
                        context_window = Some(w);
                    }
                    if is_cumulative {
                        // 回合末 `result.usage` 是累计账单值：更新账单合计，但绝不把累计 input 覆盖到单次上下文占用 last_context
                        if calls == 0 {
                            calls = 1;
                            calls_exact = false;
                            last_context = tokens.input;
                            peak_context = peak_context.max(tokens.input);
                        }
                        cum = tokens;
                    } else {
                        // 逐条 `assistant.message.usage` 是单次模型调用的实时上下文占用；同一消息的后续帧覆盖先前的值
                        let seen = match message_id {
                            Some(id) => messages.insert(id, tokens),
                            None => {
                                calls_exact = false;
                                None
                            }
                        };
                        if seen.is_none() {
                            calls += 1;
                        }
                        last_context = tokens.input;
                        peak_context = peak_context.max(tokens.input);
                        cum.replace(seen, tokens);
                    }
                    let effective_window = knowledge::resolve_context_window(detected_model.as_deref(), context_window);
                    let u = TurnUsage {
                        turn_id: turn_id.clone(),
                        model: detected_model.clone(),
                        effort: detected_effort.clone(),
                        input: cum.input,
                        cached: cum.cache_read.unwrap_or(0),
                        output: cum.output,
                        reasoning: cum.reasoning,
                        total: cum.total,
                        calls,
                        last_context,
                        peak_context,
                        context_window: Some(effective_window),
                        cache_write: cum.cache_write,
                    };
                    let _ = lock(&engine.store).set_turn_usage(&u, cum.evidence(calls_exact, false));
                    recorded_usage.store(true, Ordering::Relaxed);
                    engine.check_l3_threshold(&task_id, &sess_id, &turn_id, &u);
                    engine.emit(EngineEvent::UsageUpdated { task_id: task_id.clone(), usage: u });
                }
                stream_cli::StreamCliEvent::RateLimit(w) => {
                    let used = w.used_percent.clamp(0.0, 100.0);
                    let win = quota::AgentQuotaWindow {
                        group: w.group,
                        minutes: w.minutes,
                        used_percent: used,
                        left_percent: (100.0 - used).round().clamp(0.0, 100.0) as i64,
                        resets_at: w.resets_at,
                    };
                    {
                        let mut rt = lock(&engine.rt);
                        let entry = rt
                            .observed_limits
                            .entry(stream_agent_id.clone())
                            .or_insert_with(|| (Vec::new(), 0));
                        if let Some(slot) = entry.0.iter_mut().find(|x| x.group == win.group && x.minutes == win.minutes) {
                            *slot = win;
                        } else {
                            entry.0.push(win);
                        }
                        entry.1 = devpulse_core::ids::now_ms();
                    }
                    engine.emit(EngineEvent::QuotaChanged);
                }
                stream_cli::StreamCliEvent::PermissionBlocked { tool_name: _, reason } => {
                    if let Ok(Some(it)) = lock(&engine.store).append_item(
                        &turn_id,
                        ItemKind::Notice,
                        None,
                        &json!({"type": "notice", "text": reason}),
                    ) {
                        engine.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
                    }
                }
                stream_cli::StreamCliEvent::ApprovalRequest {
                    request_id,
                    tool_name,
                    input,
                    responder,
                } => {
                    let mut assess_params = input.clone();
                    if let Some(obj) = assess_params.as_object_mut() {
                        obj.insert("_tool_name".into(), json!(tool_name));
                    }
                    let (bot_id_opt, assessment) = engine.assess_task_approval(
                        &task_id,
                        "claude/can_use_tool",
                        &assess_params,
                        false,
                        None,
                    );
                    let is_bot_task = bot_id_opt.is_some();
                    if engine
                        .decide_auto_approval(&task_id, &sess_id, read_only, false, is_bot_task, &assessment)
                        .is_some()
                    {
                        let _ = responder.respond(true, None);
                        return;
                    }
                    let can_bot_approve = is_bot_task && assessment.can_bot_approve();
                    let approval_id = ids::new_id();
                    let title = if tool_name.eq_ignore_ascii_case("bash") {
                        input
                            .get("command")
                            .and_then(Value::as_str)
                            .map(|c| format!("Bash: {c}"))
                            .unwrap_or_else(|| tool_name.clone())
                    } else {
                        let target = extract_tool_target(&input);
                        if target.is_empty() {
                            tool_name.clone()
                        } else {
                            format!("{tool_name}: {target}")
                        }
                    };
                    lock(&engine.rt).approvals.insert(
                        approval_id.clone(),
                        PendingApproval {
                            rpc_id: json!(request_id),
                            method: "claude/can_use_tool".into(),
                            params: input.clone(),
                            task_id: task_id.clone(),
                            session_id: sess_id.clone(),
                            turn_id: turn_id.clone(),
                            backend: ApprovalBackend::Claude(responder),
                            dangerous: assessment.dangerous,
                            danger_reason: assessment.danger_reason.clone(),
                            desktop_only: assessment.desktop_only,
                            force_human_by_plugin: false,
                            bot_managed: is_bot_task,
                        },
                    );
                    let payload = json!({
                        "type": "approvalRequest",
                        "approvalId": approval_id,
                        "method": "claude/can_use_tool",
                        "botManaged": is_bot_task,
                        "canBotApprove": can_bot_approve,
                        "approvalLocation": if can_bot_approve { "desktop_or_bot" } else { "desktop_only" },
                        "dangerous": assessment.dangerous,
                        "dangerReason": assessment.danger_reason,
                        "params": {
                            "command": title,
                            "reason": format!("Claude 工具审批（{tool_name}）"),
                            "raw": input,
                        }
                    });
                    if let Ok(Some(it)) = lock(&engine.store).append_item(&turn_id, ItemKind::ApprovalRequest, None, &payload) {
                        engine.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
                    }
                    let cmd_preview = input.get("command").and_then(Value::as_str).unwrap_or(&title);
                    engine.notify_bot_approval_needed(&task_id, &turn_id, &approval_id, cmd_preview, &title, "claude_tool", &assessment);
                    if let Ok(s) = lock(&engine.store).set_session_status(&sess_id, SessionStatus::WaitingInput) {
                        engine.emit(EngineEvent::SessionUpdated { task_id: task_id.clone(), session: s });
                    }
                    if !can_bot_approve {
                        let _ = lock(&engine.store).set_task_status(&task_id, TaskStatus::Attention);
                    }
                    engine.emit_task(&task_id);
                    if !can_bot_approve {
                        let (ntitle, nbody) = if assessment.dangerous {
                            let why = assessment.danger_reason.as_deref().unwrap_or("危险操作");
                            ("危险操作需桌面确认".into(), format!("{}：{}（{}）", stream_agent_id, title, why))
                        } else {
                            ("等待你的审批".into(), format!("{}：{}", stream_agent_id, title))
                        };
                        engine.emit(EngineEvent::Notify {
                            task_id: task_id.clone(),
                            title: ntitle,
                            body: nbody,
                            level: "warn".into(),
                            engine: Some(stream_agent_id.clone()),
                            additions: None,
                            deletions: None,
                        });
                    }
                }
            };

            // 回合结束后仍有后台任务的长驻会话
            let mut background_sess: Option<Arc<stream_cli::PersistentClaudeSession>> = None;
            let outcome = if let Some(fp) = claude_fp {
                // P0：Claude 双向 stream-json 长驻复用 + 10 分钟空闲保活 + set_permission_mode 热切
                if let Some(old_timer) = lock(&engine.claude_idle_timers).remove(&sess_id) {
                    old_timer.abort();
                }
                let mut cancel_rx = cancel_rx;
                let existing = engine.claude_sessions.lock().await.get(&sess_id).cloned();
                let mut active_sess: Option<Arc<stream_cli::PersistentClaudeSession>> = None;
                let mut turn_res: Option<stream_cli::StreamCliOutcome> = None;

                if !fresh
                    && let Some(ref cur) = existing
                    && cur.is_alive()
                    && !cur.is_expired()
                    && cur.config_fingerprint() == fp
                {
                    match cur
                        .run_turn(&req.prompt, &claude_policy, &mut cancel_rx, &mut handle_event)
                        .await
                    {
                        Ok(out) => {
                            active_sess = Some(cur.clone());
                            turn_res = Some(out);
                        }
                        Err(_) => {
                            let removed = {
                                let mut map = engine.claude_sessions.lock().await;
                                if map.get(&sess_id).is_some_and(|c| Arc::ptr_eq(c, cur)) {
                                    map.remove(&sess_id)
                                } else {
                                    None
                                }
                            };
                            if let Some(old) = removed {
                                old.shutdown().await;
                                engine.jobs.settle_session(&sess_id);
                            }
                        }
                    }
                } else if let Some(old) = existing.as_ref() {
                    engine.claude_sessions.lock().await.remove(&sess_id);
                    old.shutdown().await;
                    engine.jobs.settle_session(&sess_id);
                }

                let out = match turn_res {
                    Some(o) => o,
                    None => {
                        let mut spawn_req = req;
                        if !fresh
                            && spawn_req.resume_session_id.is_none()
                            && let Some(ref prev) = existing
                        {
                            spawn_req.resume_session_id = prev.session_id();
                        }
                        match stream_cli::PersistentClaudeSession::spawn(
                            &spawn_req,
                            fp,
                            stream_cli::CLAUDE_IDLE_TTL,
                        ) {
                            Ok(new_sess) => {
                                engine
                                    .claude_sessions
                                    .lock()
                                    .await
                                    .insert(sess_id.clone(), new_sess.clone());
                                match new_sess
                                    .run_turn(&spawn_req.prompt, &claude_policy, &mut cancel_rx, &mut handle_event)
                                    .await
                                {
                                    Ok(o) => {
                                        active_sess = Some(new_sess);
                                        o
                                    }
                                    Err(e) => {
                                        new_sess.shutdown().await;
                                        let mut map = engine.claude_sessions.lock().await;
                                        if map.get(&sess_id).is_some_and(|c| Arc::ptr_eq(c, &new_sess)) {
                                            map.remove(&sess_id);
                                        }
                                        stream_cli::StreamCliOutcome {
                                            session_id: spawn_req.resume_session_id,
                                            final_text: None,
                                            interrupted: false,
                                            error: Some(e),
                                        }
                                    }
                                }
                            }
                            Err(e) => stream_cli::StreamCliOutcome {
                                session_id: spawn_req.resume_session_id,
                                final_text: None,
                                interrupted: false,
                                error: Some(e),
                            },
                        }
                    }
                };

                if let Some(sess_ref) = active_sess {
                    if sess_ref.is_alive() {
                        if sess_ref.has_background() {
                            background_sess = Some(sess_ref);
                        } else {
                            engine.arm_claude_idle_timer(sess_ref, &sess_id, &task_id);
                        }
                    } else {
                        engine.forget_claude_session(&sess_ref, &sess_id).await;
                    }
                }
                out
            } else {
                stream_cli::run_turn(req, cancel_rx, &mut handle_event).await
            };

            {
                let mut rt = lock(&engine.rt);
                rt.active_tasks.remove(&task_id);
                rt.stream_cancels.remove(&task_id);
            }
            engine.task_exit_notify.notify_waiters();
            if let Some(sid) = outcome.session_id
                && let Ok(s) = lock(&engine.store).set_session_thread(&sess_id, &sid)
            {
                engine.emit(EngineEvent::SessionUpdated { task_id: task_id.clone(), session: s });
            }
            if !recorded_agent_msg.load(Ordering::Relaxed)
                && let Some(ref txt) = outcome.final_text
                && !txt.trim().is_empty()
                && let Ok(Some(it)) = lock(&engine.store).append_item(
                    &turn_id,
                    ItemKind::AgentMessage,
                    None,
                    &json!({"type": "agentMessage", "text": txt}),
                )
            {
                engine.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
            }
            if let Some(plan) = lock(&plan_tracker).snapshot() {
                let eid = format!("plan:{turn_id}");
                if let Ok(Some(it)) = lock(&engine.store).append_item(
                    &turn_id,
                    ItemKind::Todo,
                    Some(&eid),
                    &json!({"type": "planSnapshot", "plan": plan.get("plan"), "explanation": plan.get("explanation")}),
                ) {
                    engine.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
                }
            }
            if !recorded_usage.load(Ordering::Relaxed) {
                let fallback_model = lock(&latest_model).clone();
                let fallback_effort = lock(&latest_effort).clone();
                if fallback_model.is_some() || fallback_effort.is_some() {
                    let u = TurnUsage {
                        turn_id: turn_id.clone(),
                        model: fallback_model,
                        effort: fallback_effort,
                        input: 0,
                        cached: 0,
                        output: 0,
                        reasoning: 0,
                        total: 0,
                        calls: 0,
                        last_context: 0,
                        peak_context: 0,
                        context_window: None,
                        cache_write: None,
                    };
                    let _ = lock(&engine.store).set_turn_usage(&u, Tokens::default().evidence(false, false));
                    engine.emit(EngineEvent::UsageUpdated { task_id: task_id.clone(), usage: u });
                }
            }
            engine.emit(EngineEvent::DiffUpdated { task_id: task_id.clone(), turn_id: turn_id.clone() });
            if background_sess.is_none() {
                engine.jobs.settle_session(&sess_id);
            }

            let forced_stop = lock(&engine.rt).interrupt_requested.contains(&task_id);
            if outcome.interrupted || forced_stop {
                let _ = engine.finish_turn(&task_id, &sess_id, &turn_id, TurnStatus::Interrupted, None);
            } else if let Some(err_msg) = outcome.error {
                let _ = engine.finish_turn(&task_id, &sess_id, &turn_id, TurnStatus::Failed, Some(("cli_error", &err_msg)));
            } else {
                let _ = engine.finish_turn(&task_id, &sess_id, &turn_id, TurnStatus::Completed, None);
            }

            let Some(sess) = background_sess else { return };
            let alive = sess
                .pump_background(&claude_policy, stream_cli::CLAUDE_BACKGROUND_MAX, |ev| {
                    // 续跑的累计账单只含它自己，不能覆盖本回合合计
                    if !matches!(ev, stream_cli::StreamCliEvent::Usage { is_cumulative: true, .. }) {
                        handle_event(ev);
                    }
                })
                .await;
            engine.emit(EngineEvent::DiffUpdated { task_id: task_id.clone(), turn_id: turn_id.clone() });
            if !alive {
                engine.forget_claude_session(&sess, &sess_id).await;
            } else if !engine.is_task_runtime_busy(&task_id) {
                engine.arm_claude_idle_timer(sess, &sess_id, &task_id);
            }
        });

        Ok(turn)
    }

    /// 会话空闲超过保活时长后回收进程。
    fn arm_claude_idle_timer(self: &Arc<Self>, sess: Arc<stream_cli::PersistentClaudeSession>, sess_id: &str, task_id: &str) {
        let eng_weak = Arc::downgrade(self);
        let (sid_key, tid_key) = (sess_id.to_string(), task_id.to_string());
        let timer = tokio::spawn(async move {
            tokio::time::sleep(sess.idle_ttl()).await;
            let Some(eng) = eng_weak.upgrade() else { return };
            if !sess.is_expired() || eng.is_task_runtime_busy(&tid_key) {
                return;
            }
            sess.shutdown().await;
            eng.forget_claude_session(&sess, &sid_key).await;
            lock(&eng.claude_idle_timers).remove(&sid_key);
        });
        if let Some(prev) = lock(&self.claude_idle_timers).insert(sess_id.to_string(), timer) {
            prev.abort();
        }
    }

    /// 进程已退出的会话：移出复用表并结算其作业。已被新进程取代时只当旧会话处理，不动新会话。
    async fn forget_claude_session(&self, sess: &Arc<stream_cli::PersistentClaudeSession>, sess_id: &str) {
        let mut map = self.claude_sessions.lock().await;
        if map.get(sess_id).is_some_and(|c| !Arc::ptr_eq(c, sess)) {
            return;
        }
        map.remove(sess_id);
        drop(map);
        self.jobs.settle_session(sess_id);
    }

    /// 指定 Agent 当前可用的模型；`refresh` 时重新拉取。未选择 Agent 时直接返回空列表。
    pub async fn agent_models(self: &Arc<Self>, agent_id: &str, refresh: bool) -> Result<Vec<catalog::ModelInfo>> {
        let key = agent_id.trim().to_lowercase();
        if key.is_empty() {
            return Ok(Vec::new());
        }
        if !refresh
            && let Some(m) = lock(&self.models).get(&key).cloned()
        {
            return Ok(m);
        }
        let cfg = agents::resolve_config(&lock(&self.store), &key)
            .ok_or_else(|| EngineError::Invalid(format!("未找到 Agent：{key}")))?;
        let list = if cfg.driver == DriverKind::CodexAppServer {
            let server = self.server().await?;
            catalog::list(&server).await?
        } else {
            let res = agents::list_models_for_agent_with_timeouts(&cfg, None, self.settings().acp_timeouts())
                .await
                .map_err(EngineError::Invalid);
            if cfg.driver == DriverKind::Acp {
                self.persist_acp_startup_history();
            }
            res?
        };
        // 仅缓存非空模型列表，避免未登录或冷启动超时导致的空结果被长期死缓存
        if !list.is_empty() {
            lock(&self.models).insert(key, list.clone());
        } else {
            lock(&self.models).remove(&key);
        }
        Ok(list)
    }

    /// 该模型是否属于其他 Agent、而目标 Agent 不可用。两边都不认识的 ID 视为用户手动指定，放行。
    async fn is_foreign_model(self: &Arc<Self>, cfg: &AgentConfig, model: &str) -> bool {
        if model.is_empty() || cfg.default_model.as_deref() == Some(model) || cfg.custom_models.iter().any(|m| m == model) {
            return false;
        }
        let known_elsewhere = {
            let map = lock(&self.models);
            if map.get(&cfg.id).is_some_and(|l| l.iter().any(|m| m.id == model)) {
                return false;
            }
            map.iter().any(|(id, l)| *id != cfg.id && l.iter().any(|m| m.id == model))
        } || agents::BUILTIN_AGENTS
            .iter()
            .any(|a| a.id != cfg.id && a.default_models.iter().any(|m| m.id == model));
        if !known_elsewhere {
            return false;
        }
        // 目标 Agent 的目录读不到或为空时无法判定，放行
        match self.agent_models(&cfg.id, false).await {
            Ok(list) => !list.is_empty() && !list.iter().any(|m| m.id == model),
            Err(_) => false,
        }
    }

    /// 全局设置里的模型与强度只对 Codex 有意义；旧版可能写入了别家模型，读取时剔除。
    async fn settings_for_agent(self: &Arc<Self>, cfg: &AgentConfig) -> EngineSettings {
        let mut s = self.settings();
        if let Some(m) = s.model.clone()
            && self.is_foreign_model(cfg, m.trim()).await
        {
            s.model = None;
            s.effort = None;
        }
        s
    }

    /// codex 当前可用的模型；`refresh` 时重新拉取（向后兼容接口）。
    pub async fn models(self: &Arc<Self>, refresh: bool) -> Result<Vec<catalog::ModelInfo>> {
        self.agent_models(DEFAULT_ENGINE, refresh).await
    }

    /// 额度状态（凭据面边界见 `quota` 模块说明）。
    pub async fn quota(self: &Arc<Self>) -> Result<quota::Quota> {
        let server = self.server().await?;
        Ok(quota::read(&server).await?)
    }

    /// 聚合本机所有已启用且已安装的 Agent 额度卡片（只读，绝不触碰凭据文件）。
    pub async fn agent_quotas(self: &Arc<Self>) -> Vec<quota::AgentQuotaCard> {
        let configs = agents::load_configs(&lock(&self.store));
        let observed_map = lock(&self.rt).observed_limits.clone();

        let mut targets = Vec::new();
        for cfg in configs {
            if !cfg.enabled {
                continue;
            }
            let bin = agents::locate_binary(&cfg);
            let is_codex = cfg.driver == DriverKind::CodexAppServer || cfg.id == DEFAULT_ENGINE;
            if bin.is_none() && !is_codex && !observed_map.contains_key(&cfg.id) {
                continue;
            }
            targets.push((cfg, bin));
        }

        let mut join_set = tokio::task::JoinSet::new();
        for (idx, (cfg, bin)) in targets.into_iter().enumerate() {
            let eng = self.clone();
            let observed = observed_map.get(&cfg.id).cloned();
            join_set.spawn(async move {
                let card = if cfg.driver == DriverKind::CodexAppServer || cfg.id == DEFAULT_ENGINE {
                    let now = devpulse_core::ids::now_ms();
                    match eng.quota().await {
                        Ok(q) => quota::codex_to_card(&q, &cfg.name, now),
                        Err(e) => {
                            if bin.is_some() {
                                quota::error_card(&cfg.id, &cfg.name, e.to_string())
                            } else {
                                quota::static_status_card(&cfg.id, &cfg.name, quota::QuotaStatus::NotYet)
                            }
                        }
                    }
                } else if cfg.id == "antigravity" {
                    match bin {
                        Some(b) => quota::read_agy_quota(&b, &cfg.name).await,
                        None => quota::static_status_card(&cfg.id, &cfg.name, quota::QuotaStatus::NotYet),
                    }
                } else if cfg.id == "claude" {
                    match bin {
                        Some(b) => quota::read_claude_quota(&b, &cfg.name, observed).await,
                        None => quota::static_status_card(&cfg.id, &cfg.name, quota::QuotaStatus::NotYet),
                    }
                } else if cfg.id == "gemini" {
                    quota::static_status_card(&cfg.id, &cfg.name, quota::QuotaStatus::NoCompliantQuery)
                } else {
                    quota::static_status_card(&cfg.id, &cfg.name, quota::QuotaStatus::Unsupported)
                };
                (idx, card)
            });
        }

        let mut indexed = Vec::new();
        while let Some(res) = join_set.join_next().await {
            if let Ok(item) = res {
                indexed.push(item);
            }
        }
        indexed.sort_by_key(|(idx, _)| *idx);
        let mut cards: Vec<quota::AgentQuotaCard> = indexed.into_iter().map(|(_, c)| c).collect();
        quota::sort_cards(&mut cards);
        cards
    }

    fn cached_supported_efforts(&self, agent_id: &str, model_id: Option<&str>) -> Option<Vec<String>> {
        let map = lock(&self.models);
        if let Some(list) = map.get(agent_id) {
            let m = match model_id {
                Some(id) => list.iter().find(|x| x.id == id),
                None => list.iter().find(|x| x.is_default).or_else(|| list.first()),
            };
            if let Some(m) = m {
                return Some(m.efforts.iter().map(|e| e.id.clone()).collect());
            }
        }
        if let Some(spec) = agents::builtin_spec(agent_id)
            && !spec.default_models.is_empty()
        {
            let m = match model_id {
                Some(id) => spec.default_models.iter().find(|x| x.id == id),
                None => spec.default_models.iter().find(|x| x.is_default).or_else(|| spec.default_models.first()),
            };
            if let Some(m) = m {
                return Some(m.efforts.iter().map(|e| (*e).to_string()).collect());
            }
        }
        None
    }

    /// 本回合要显式指定的模型与强度（模型不降级换小模型；未手选强度时按阶段默认降推理强度：只读 `low`、新任务 `medium`、追问沿用保缓存）。
    async fn turn_model_with_override(
        self: &Arc<Self>,
        tid: &str,
        override_model: Option<&str>,
        override_effort: Option<&str>,
        agent_cfg: &AgentConfig,
        read_only: bool,
        was_prev_read_only: bool,
        is_first_or_fresh: bool,
    ) -> (Option<String>, Option<String>) {
        let s = self.settings_for_agent(agent_cfg).await;
        let chosen = override_model
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .or_else(|| agent_cfg.default_model.clone())
            .or_else(|| s.model.filter(|m| !m.is_empty()));
        let configured_effort = agent_cfg
            .default_effort
            .clone()
            .or_else(|| s.effort.filter(|e| !e.is_empty()));
        let (restore, thread_model, thread_effort) = {
            let rt = lock(&self.rt);
            let t = rt.threads.get(tid);
            (
                chosen.is_none() && t.is_some_and(|x| x.overridden),
                t.and_then(|x| x.model.clone()),
                t.and_then(|x| x.effort.clone()),
            )
        };
        let (model, default_effort_from_restore) = if restore {
            match self.models(false).await.ok().and_then(|l| l.into_iter().find(|m| m.is_default)) {
                Some(d) => (Some(d.id), d.default_effort),
                None => (None, None),
            }
        } else {
            (chosen, None)
        };
        let effective_model_id = model.as_deref().or(thread_model.as_deref());
        let supported_efforts = self.cached_supported_efforts(&agent_cfg.id, effective_model_id);
        let fallback_cfg_effort = configured_effort.or(default_effort_from_restore);
        let effort = guardrail::resolve_turn_effort(
            override_effort,
            fallback_cfg_effort.as_deref(),
            thread_effort.as_deref(),
            read_only,
            was_prev_read_only,
            is_first_or_fresh,
            supported_efforts.as_deref(),
        );
        if let Some(t) = lock(&self.rt).threads.get_mut(tid) {
            if let Some(m) = &model {
                t.model = Some(m.clone());
                t.overridden = !restore;
            }
            if let Some(e) = &effort {
                t.effort = Some(e.clone());
            }
        }
        (model, effort)
    }

    async fn collect_attachments(&self, task_id: &str, paths: Vec<String>) -> Result<Vec<attach::Attachment>> {
        let empty_dir_target = lock(&self.store)
            .current_session(task_id)
            .ok()
            .filter(|s| s.workspace_mode == WorkspaceMode::EmptyDir)
            .and_then(|s| s.cwd.map(|c| PathBuf::from(c).join("attachments")));
        let (dir, id) = (self.data_dir(), task_id.to_string());
        tokio::task::spawn_blocking(move || match empty_dir_target {
            Some(target) => attach::collect_into(&target, &paths),
            None => attach::collect(&dir, &id, &paths),
        })
        .await
        .map_err(|e| EngineError::Invalid(e.to_string()))?
        .map_err(EngineError::Invalid)
    }

    fn record_attachments(&self, task_id: &str, turn_id: &str, files: &[attach::Attachment]) {
        if !files.is_empty()
            && let Ok(Some(item)) = lock(&self.store).append_item(turn_id, ItemKind::Notice, None, &json!({"type": "attachments", "files": files}))
        {
            self.emit(EngineEvent::ItemAppended { task_id: task_id.into(), item });
        }
    }

    /// 由线程累计用量与最近一次调用用量推出本回合账单与当前上下文占用（TS-01）。
    /// 累计值可重复、可漏收，结果不受影响；`last` 精确反映当前上下文占用，不与回合累计混淆。
    fn on_usage(&self, task_id: &str, tid: &str, p: &Value) -> Result<()> {
        // 恢复线程时会补发旧回合的用量：只认已绑定的回合，绝不落到等待中的新回合上
        let Some(turn_id) = p.get("turnId").and_then(Value::as_str).and_then(|t| lock(&self.rt).turn_map.get(t).cloned()) else { return Ok(()) };
        let (Some(total), Some(last)) = (p.pointer("/tokenUsage/total").map(breakdown), p.pointer("/tokenUsage/last").map(breakdown)) else { return Ok(()) };
        let reported_window = p
            .pointer("/tokenUsage/modelContextWindow")
            .or_else(|| p.get("modelContextWindow"))
            .and_then(Value::as_i64)
            .filter(|&w| w > 0);
        let (usage, session_id) = {
            let mut rt = lock(&self.rt);
            let Some(t) = rt.threads.get_mut(tid) else { return Ok(()) };
            let first_base = std::array::from_fn(|i| (total[i] - last[i]).max(0));
            let track = t.usage_track.entry(turn_id.clone()).or_insert_with(|| TurnUsageTrack {
                base: first_base,
                last_total: total,
                calls: 1,
                last_context: last[0].max(0),
                peak_context: last[0].max(0),
                context_window: reported_window,
            });
            if total != track.last_total {
                track.calls = track.calls.saturating_add(1);
                track.last_total = total;
                track.last_context = last[0].max(0);
                track.peak_context = track.peak_context.max(track.last_context);
            }
            if let Some(w) = reported_window {
                track.context_window = Some(w);
            }
            let d: [i64; 5] = std::array::from_fn(|i| (total[i] - track.base[i]).max(0));
            let effective_window = knowledge::resolve_context_window(t.model.as_deref(), track.context_window);
            (
                TurnUsage {
                    turn_id: turn_id.clone(),
                    model: t.model.clone(),
                    effort: t.effort.clone(),
                    input: d[0],
                    cached: d[1],
                    output: d[2],
                    reasoning: d[3],
                    total: d[4],
                    calls: track.calls,
                    last_context: track.last_context,
                    peak_context: track.peak_context,
                    context_window: Some(effective_window),
                    cache_write: None,
                },
                t.session_id.clone(),
            )
        };
        let evidence = UsageEvidence {
            cache_read: p.pointer("/tokenUsage/total/cachedInputTokens").is_some(),
            calls_exact: true,
            effort_reported: false,
        };
        lock(&self.store).set_turn_usage(&usage, evidence)?;
        self.check_l3_threshold(task_id, &session_id, &turn_id, &usage);
        self.emit(EngineEvent::UsageUpdated { task_id: task_id.into(), usage });
        Ok(())
    }

    /// L3 75% 阈值检测（TS-01）：严格使用**单次调用当前上下文占用 (`last_context`)** 与**真实上下文窗口 (`context_window`)**
    /// 判断占用比例，绝不使用整回合累计 `input`；仅做压缩提醒，绝不做 Token 闸门拦截。
    fn check_l3_threshold(&self, task_id: &str, session_id: &str, turn_id: &str, usage: &TurnUsage) {
        let current_ctx = usage.last_context;
        if current_ctx <= 0 {
            return;
        }
        let window = knowledge::resolve_context_window(usage.model.as_deref(), usage.context_window);
        if window <= 0 {
            return;
        }
        let pct = ((current_ctx * 100) / window).clamp(0, 100) as u8;
        if pct < knowledge::DEFAULT_L3_COMPACT_THRESHOLD_PCT {
            return;
        }
        {
            let mut rt = lock(&self.rt);
            if !rt.threshold_notified_sessions.insert(session_id.to_string()) {
                return;
            }
        }
        if let Ok(Some(item)) = lock(&self.store).append_item(
            turn_id,
            ItemKind::Notice,
            None,
            &json!({
                "type": "context_threshold",
                "percent": pct,
                "context_tokens": current_ctx,
                "input_tokens": current_ctx,
                "window_tokens": window,
                "cumulative_input": usage.input,
                "calls": usage.calls,
                "text": format!("当前上下文占用已达 {pct}%（{}/{} tokens），建议点击「结构化压缩」开启新上下文并重注 L0/L1 核心规范", current_ctx, window),
            }),
        ) {
            self.emit(EngineEvent::ItemAppended {
                task_id: task_id.to_string(),
                item,
            });
        }
    }

    /// L3 结构化摘要压缩：将历史回合压为五段结构化摘要（≤1500 tokens），并在同一工作区开启新上下文同时重注 L0+L1。
    pub async fn compact_task(self: &Arc<Self>, task_id: &str) -> Result<Turn> {
        if self.relay_open(task_id) {
            return Err(EngineError::Invalid("接力进行中不能压缩上下文，每一棒本来就是全新上下文".into()));
        }
        let detail = lock(&self.store).task_detail(task_id)?;
        let summary = knowledge::build_l3_compaction_summary(&detail.task.title, &detail.turns, &detail.items, 2);
        if let Some(sess) = detail.sessions.last() {
            lock(&self.rt).threshold_notified_sessions.remove(&sess.id);
            if let Some(ref tid) = sess.engine_thread_id
                && let Some(t) = lock(&self.rt).threads.get_mut(tid)
            {
                t.knowledge.clear();
            }
        }
        let prompt = format!(
            "已执行 L3 上下文压缩并重注 L0/L1 核心知识，请在当前工作区基于以下结构化摘要继续推进（无需重复已完成的工作）：\n\n{}",
            summary.summary_markdown
        );
        let turn = self
            .dispatch(
                task_id,
                DispatchInput {
                    text: prompt,
                    intent: Some("fresh_context".into()),
                    ..Default::default()
                },
            )
            .await?;
        if let Ok(Some(it)) = lock(&self.store).append_item(
            &turn.id,
            ItemKind::Notice,
            None,
            &json!({
                "type": "compaction",
                "turns_summarized": summary.turns_summarized,
                "folded_tool_outputs": summary.folded_tool_outputs,
                "summary_tokens": summary.estimated_tokens,
                "text": format!("已执行 L3 结构化压缩（汇总 {} 轮，折叠 {} 处长输出，摘要约 {} tok，已重注 L0/L1）", summary.turns_summarized, summary.folded_tool_outputs, summary.estimated_tokens),
            }),
        ) {
            self.emit(EngineEvent::ItemAppended { task_id: task_id.to_string(), item: it });
        }
        Ok(turn)
    }

    /// 构建 L0–L1 分级预算知识库注入计划（Agent 三级 × 任务五档 + 手动增删与改档偏好）。
    #[allow(clippy::too_many_arguments)]
    async fn build_knowledge_plan(
        &self,
        task: &Task,
        session: &Session,
        agent_cfg: &AgentConfig,
        tid: Option<&str>,
        text: &str,
        fresh: bool,
        read_only: bool,
        profile_override: Option<knowledge::TaskProfile>,
        kb_mcp_mounted: bool,
        mcp_mounted: Vec<String>,
        system_prompt_tokens: usize,
    ) -> Option<knowledge::KnowledgePlan> {
        if self.settings().knowledge_off {
            return None;
        }
        let local_root = if session.workspace_mode == WorkspaceMode::EmptyDir {
            None
        } else {
            session.cwd.as_deref().map(PathBuf::from).filter(|p| p.is_dir())
        };
        let overlays = if let Some(pid) = task.project_id.as_deref() {
            let st = lock(&self.store);
            knowledge::context_for_project(&self.data_dir(), &st, pid, &[])
                .map(|c| c.overlays)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if local_root.is_none() && overlays.is_empty() {
            return None;
        }
        let budget = self.knowledge_budget();
        let prefs = self.task_kb_prefs_get(&task.id);
        let has_requirement_link = lock(&self.store)
            .get_task_requirement(&task.id)
            .ok()
            .flatten()
            .is_some();
        let is_capsule_relay = is_capsule_relay_task(task);
        let effective_profile_override = profile_override.or(prefs.task_profile);
        let effective_tier = if local_root.is_none() {
            agents::ExplorerTier::RepoFree
        } else {
            agent_cfg.effective_explorer_tier()
        };
        // TS-03：按已落库记录对所有 Agent（Codex / Claude / Grok / ACP）去重 L0/L1，跨重启不重发；
        // 换 Agent（新 session）、fresh_context、压缩后或首次尚未建立引擎线程时自动重新注入。
        let already_sent: HashSet<String> = if fresh || (tid.is_none() && session.engine_thread_id.is_none()) {
            HashSet::new()
        } else {
            let mut set = lock(&self.store)
                .session_injected_knowledge(&session.id)
                .unwrap_or_default();
            if let Some(tid) = tid
                && let Some(t) = lock(&self.rt).threads.get(tid)
            {
                set.extend(t.knowledge.iter().cloned());
            }
            set
        };
        let codex_instruction_sources = tid
            .and_then(|t| lock(&self.rt).threads.get(t).map(|c| c.instruction_sources.clone()))
            .unwrap_or_default();
        let project_id = if task.scratch { None } else { task.project_id.as_deref() };
        let parsed_native =
            self.agent_profile_context(&agent_cfg.id, project_id, local_root.as_deref(), false);
        let scope_ov = self
            .agent_extension_overrides_get()
            .effective_for(&agent_cfg.id, project_id);
        let effective_mode = self.arbitration_mode_of(&scope_ov);
        let mut merged_slot_overrides = scope_ov.slot_overrides;
        for (k, v) in &prefs.slot_overrides {
            merged_slot_overrides.insert(k.clone(), v.clone());
        }
        let inj_ctx = knowledge::InjectionContext {
            agent_id: agent_cfg.id.clone(),
            agent_tier: effective_tier,
            read_only,
            profile_override: effective_profile_override,
            has_requirement_link,
            is_capsule_relay,
            kb_mcp_mounted,
            mcp_mounted,
            system_prompt_tokens,
            codex_instruction_sources,
            native_context: Some(parsed_native),
            arbitration_mode: effective_mode,
            slot_overrides: merged_slot_overrides,
            ignored_conflicts: scope_ov.ignored_conflicts,
        };
        let text_for_hook = text.to_string();
        let hook_out = self
            .plugins
            .run_before_turn_start_hooks(
                project_id,
                &task.id,
                &text_for_hook,
                local_root.as_deref(),
            )
            .await;
        let text = text.to_string();
        let mut plan = tokio::task::spawn_blocking(move || {
            knowledge::build_layered_plan_with_context(
                local_root.as_deref(),
                &overlays,
                &text,
                budget,
                &inj_ctx,
                &prefs.pinned,
                &prefs.excluded,
                &already_sent,
            )
        })
        .await
        .ok()?;
        plan.append_plugin_hook_blocks(&hook_out.injected_blocks);
        Some(plan)
    }

    /// 在步骤流里留痕：这一轮附带了哪些条目与完整全口径上下文账单（即便 0 篇平铺但含折叠目录或档位信息也保留账单）。
    fn record_knowledge_plan(&self, task_id: &str, tid: Option<&str>, turn_id: &str, plan: &knowledge::KnowledgePlan) {
        if plan.manifest.items.is_empty()
            && plan.manifest.collapsed_buckets.is_empty()
            && plan.manifest.task_profile.is_empty()
        {
            return;
        }
        if let Some(tid) = tid
            && let Some(t) = lock(&self.rt).threads.get_mut(tid)
        {
            t.knowledge.extend(plan.injected_paths.iter().cloned());
        }
        let entries: Vec<Value> = plan
            .manifest
            .items
            .iter()
            .map(|e| {
                json!({
                    "path": e.path,
                    "title": e.title,
                    "category": e.category,
                    "layer": e.layer,
                    "mode": e.mode,
                    "guardrail": e.guardrail,
                    "manual": e.manual,
                    "stale": e.stale,
                    "estimated_tokens": e.estimated_tokens,
                    "full_tokens": e.full_tokens,
                    "summary": e.summary,
                })
            })
            .collect();
        let payload = json!({
            "type": "knowledge",
            "entries": entries,
            "manifest": plan.manifest,
        });
        let item = lock(&self.store).append_item(turn_id, ItemKind::Notice, None, &payload);
        if let Ok(Some(item)) = item {
            self.emit(EngineEvent::ItemAppended { task_id: task_id.into(), item });
        }
    }

    #[cfg(test)]
    async fn pick_knowledge(&self, task: &Task, session: &Session, tid: Option<&str>, text: &str) -> Vec<knowledge::KnowledgeManifestItem> {
        let cfg = agents::resolve_config(&lock(&self.store), &session.engine)
            .unwrap_or_else(|| AgentConfig::from_builtin(agents::builtin_spec("codex").unwrap(), true));
        self.build_knowledge_plan(task, session, &cfg, tid, text, false, false, Some(knowledge::TaskProfile::StandardEdit), false, Vec::new(), 0)
            .await
            .map(|p| p.manifest.items)
            .unwrap_or_default()
    }

    /// 把引擎 turn id 绑定到等待中的本地回合；返回本地回合 id。
    fn bind_turn(&self, tid: &str, engine_turn: &str) -> Option<String> {
        let mut rt = lock(&self.rt);
        if let Some(local) = rt.turn_map.get(engine_turn).cloned() {
            return Some(local);
        }
        let t = rt.threads.get_mut(tid)?;
        let local = t.pending_turn.take()?;
        t.active = Some((engine_turn.to_string(), local.clone()));
        rt.turn_map.insert(engine_turn.to_string(), local.clone());
        drop(rt);
        let _ = lock(&self.store).set_turn_engine_id(&local, engine_turn);
        Some(local)
    }

    async fn cancel_pending_approvals(&self, task_id: &str) {
        let drained: Vec<(String, PendingApproval)> = {
            let mut rt = lock(&self.rt);
            let keys: Vec<String> = rt
                .approvals
                .iter()
                .filter(|(_, a)| a.task_id == task_id)
                .map(|(k, _)| k.clone())
                .collect();
            keys.into_iter()
                .filter_map(|k| rt.approvals.remove(&k).map(|v| (k, v)))
                .collect()
        };
        if drained.is_empty() {
            return;
        }
        let codex_server = self.server.lock().await.clone();
        for (approval_id, pending) in drained {
            match pending.backend {
                ApprovalBackend::Codex => {
                    if let Some(ref server) = codex_server {
                        let result = if pending.method == "item/permissions/requestApproval" {
                            permissions_response(&pending.params, "cancel")
                        } else {
                            json!({"decision": "cancel"})
                        };
                        let _ = server.respond(pending.rpc_id, result).await;
                    }
                }
                ApprovalBackend::Acp(client) => {
                    let result = acp::permission_response(&pending.params, "cancel");
                    let _ = client.respond(pending.rpc_id, result).await;
                }
                ApprovalBackend::Claude(responder) => {
                    let _ = responder.respond(false, Some("任务已停止，审批已取消"));
                }
            }
            if let Ok(Some(item)) = lock(&self.store).append_item(
                &pending.turn_id,
                ItemKind::Notice,
                None,
                &json!({"type": "approvalResolved", "approvalId": approval_id, "decision": "cancel"}),
            ) {
                self.emit(EngineEvent::ItemAppended { task_id: pending.task_id.clone(), item });
            }
        }
    }

    pub async fn interrupt(self: &Arc<Self>, task_id: &str) -> Result<()> {
        // 执行已经结束、正在核验时，停止的是核验
        if self.acceptance_stop(task_id) {
            return Ok(());
        }
        self.interrupt_with_grace(task_id, Duration::from_secs(2)).await
    }

    pub(crate) async fn interrupt_with_grace(self: &Arc<Self>, task_id: &str, grace: Duration) -> Result<()> {
        let stopped = lock(&self.store).bot_stop(task_id)?;
        if stopped.is_some() {
            crate::bot_gateway::notify_inbox();
        }
        if let Some(turn) = stopped {
            self.emit_bot_turn(&turn);
            return Ok(());
        }
        // 终止状态机入口：指令发出立即冻结计时并进入「终止中」态（同源冻结时间，不允许后续非终态事件覆盖）
        let frozen_at = {
            let mut rt = lock(&self.rt);
            rt.interrupt_requested.insert(task_id.to_string());
            if let Some(h) = rt.prep_watchdogs.remove(task_id) {
                h.abort();
            }
            *rt.stopping_since
                .entry(task_id.to_string())
                .or_insert_with(devpulse_core::ids::now_ms)
        };
        self.emit_progress(task_id, "stopping", "正在终止并回收子进程…", None, None);

        // 0) 若正处于准备阶段（准备工作区/启动线程/ACP建连/上下文装载/turn_start），立即唤醒取消句柄
        let cancelled_prep = lock(&self.rt)
            .prep_cancels
            .remove(task_id)
            .is_some_and(|tx| tx.send(()).is_ok());
        // 先回复并清理该任务挂起的全部审批，避免 ACP / Codex / Claude 进程卡死在等待回包上
        self.cancel_pending_approvals(task_id).await;

        let session = lock(&self.store).current_session(task_id)?;

        // 1) Claude / Grok 流式 CLI：发送取消并挂载终止超时强制结算兜底（杜绝子进程挂死导致永远终止中）
        let stream_tx = lock(&self.rt).stream_cancels.remove(task_id);
        if let Some(tx) = stream_tx {
            let _ = tx.send(());
            self.arm_stop_timeout(task_id, &session.id, grace, frozen_at);
            return Ok(());
        }

        // 2) ACP 会话：先发 session/cancel 优雅取消，超时未退出则强制回收整棵子进程树并结算回合
        let acp_opt = self.acp_sessions.lock().await.get(&session.id).cloned();
        if let Some(acp_h) = acp_opt {
            let active_turn_id = {
                let mut at_slot = lock(&acp_h.active_turn);
                if let Some(at) = at_slot.as_mut() {
                    at.cancel_requested = true;
                    Some(at.turn_id.clone())
                } else {
                    None
                }
            };
            let _ = acp_h
                .client
                .notify("session/cancel", json!({"sessionId": acp_h.acp_session_id}))
                .await;
            if active_turn_id.is_some() {
                self.arm_stop_timeout(task_id, &session.id, grace, frozen_at);
                return Ok(());
            }
            // ACP 会话存在但无活跃回合（如卡在启动或收尾）：仅回收当前会话子进程，不波及其他会话
            let removed = {
                let mut map = self.acp_sessions.lock().await;
                if map.get(&session.id).is_some_and(|cur| Arc::ptr_eq(cur, &acp_h)) {
                    map.remove(&session.id)
                } else {
                    None
                }
            };
            if removed.is_some() {
                acp_h.client.shutdown().await;
            }
            self.force_settle_stopped(task_id, frozen_at, Some(("user_stopped", "用户已手动停止")));
            return Ok(());
        }

        // 3) Codex 原生线程：限超时发送 turn/interrupt；失败或超时后兜底结算，并在无其他活跃线程时回收卡死的 app-server 进程树
        let Some(tid) = session.engine_thread_id.clone() else {
            if cancelled_prep {
                self.arm_stop_timeout(task_id, &session.id, grace, frozen_at);
            } else {
                self.force_settle_stopped(task_id, frozen_at, Some(("user_stopped", "用户已手动停止")));
            }
            return Ok(());
        };
        let (active, pending) = {
            let mut rt = lock(&self.rt);
            match rt.threads.get_mut(&tid) {
                Some(t) => (t.active.clone(), if t.active.is_none() { t.pending_turn.take() } else { None }),
                None => (None, None),
            }
        };
        if let Some((engine_turn, _local_turn_id)) = active {
            let server_res = self.server().await;
            let rpc_res = match &server_res {
                Ok(server) => server
                    .request_timeout(
                        "turn/interrupt",
                        json!({"threadId": tid, "turnId": engine_turn}),
                        Duration::from_secs(5),
                    )
                    .await
                    .map_err(|e| e.to_string()),
                Err(e) => Err(e.to_string()),
            };
            let wait_dur = if rpc_res.is_err() { Duration::from_millis(0) } else { grace };
            self.arm_stop_timeout(task_id, &session.id, wait_dur, frozen_at);
        } else if let Some(local_turn_id) = pending {
            // 回合尚未收到引擎 turnId 就被手动停止，直接结算为已停止
            self.jobs.settle_session(&session.id);
            let _ = self.finish_turn(task_id, &session.id, &local_turn_id, TurnStatus::Interrupted, None);
        } else if cancelled_prep {
            self.arm_stop_timeout(task_id, &session.id, grace, frozen_at);
        } else {
            self.force_settle_stopped(task_id, frozen_at, Some(("user_stopped", "用户已手动停止")));
        }
        Ok(())
    }

    /// 通用终止超时强制结算看门狗：无论驱动类型或阶段，超过宽限期仍未完成回收则强制清理子进程并原子结算为已停止。
    fn arm_stop_timeout(self: &Arc<Self>, task_id: &str, session_id: &str, grace: Duration, frozen_at: i64) {
        let engine = self.clone();
        let task_id_owned = task_id.to_string();
        let sess_id_owned = session_id.to_string();
        let handle = tokio::spawn(async move {
            if !grace.is_zero() {
                tokio::time::sleep(grace).await;
            }
            let still_stopping = {
                let mut rt = lock(&engine.rt);
                if rt.stopping_since.contains_key(&task_id_owned) {
                    rt.stop_watchdogs.remove(&task_id_owned);
                    true
                } else {
                    false
                }
            };
            if !still_stopping {
                return;
            }
            // 1) 强杀并清理 ACP 子进程树
            let acp_removed = {
                let mut map = engine.acp_sessions.lock().await;
                map.remove(&sess_id_owned)
            };
            if let Some(acp_h) = acp_removed {
                let _ = lock(&acp_h.active_turn).take();
                acp_h.client.shutdown().await;
            }
            // 2) 强杀并清理 Claude 长驻会话
            let claude_timer = lock(&engine.claude_idle_timers).remove(&sess_id_owned);
            if let Some(timer) = claude_timer {
                timer.abort();
            }
            let claude_removed = {
                let mut map = engine.claude_sessions.lock().await;
                map.remove(&sess_id_owned)
            };
            if let Some(ch) = claude_removed {
                ch.shutdown().await;
            }
            // 3) 清理 Codex 线程活跃态；只有共享 app-server 上没有其他会话时才回收，加锁复查避免误关刚启动的任务
            let touched_codex = {
                let mut rt = lock(&engine.rt);
                let mut touched = false;
                for t in rt.threads.values_mut() {
                    if t.task_id == task_id_owned {
                        t.active = None;
                        t.pending_turn = None;
                        touched = true;
                    }
                }
                touched
            };
            if touched_codex {
                engine.recycle_server_if_no_active_turns(&task_id_owned).await;
            }
            // 4) 唤醒残留取消句柄并强制原子结算
            let leftover_stream = lock(&engine.rt).stream_cancels.remove(&task_id_owned);
            if let Some(tx) = leftover_stream {
                let _ = tx.send(());
            }
            let leftover_prep = lock(&engine.rt).prep_cancels.remove(&task_id_owned);
            if let Some(tx) = leftover_prep {
                let _ = tx.send(());
            }
            engine.force_settle_stopped(
                &task_id_owned,
                frozen_at,
                Some(("cancel_force_killed", "Agent 未响应取消，已强制清理残留进程")),
            );
        });
        let mut rt = lock(&self.rt);
        if let Some(old) = rt.stop_watchdogs.insert(task_id.to_string(), handle) {
            old.abort();
        }
    }

    /// 原子清理内存态与数据库态，确保任务、会话、回合与作业同源收敛为「已停止」且计时严格冻结于 `frozen_at`。
    fn force_settle_stopped(&self, task_id: &str, frozen_at: i64, failure: Option<(&str, &str)>) {
        let (session_ids, turn_ids): (Vec<String>, Vec<String>) = lock(&self.store)
            .task_detail(task_id)
            .map(|d| {
                (
                    d.sessions.into_iter().map(|s| s.id).collect(),
                    d.turns.into_iter().map(|t| t.id).collect(),
                )
            })
            .unwrap_or_default();
        {
            let mut rt = lock(&self.rt);
            rt.interrupt_requested.remove(task_id);
            rt.stopping_since.remove(task_id);
            rt.active_tasks.remove(task_id);
            rt.stream_cancels.remove(task_id);
            rt.prep_cancels.remove(task_id);
            if let Some(h) = rt.prep_watchdogs.remove(task_id) {
                h.abort();
            }
            if let Some(h) = rt.stop_watchdogs.remove(task_id) {
                h.abort();
            }
            rt.approvals.retain(|_, a| a.task_id != task_id);
            for t in rt.threads.values_mut() {
                if t.task_id == task_id {
                    t.active = None;
                    t.pending_turn = None;
                }
            }
            for tid in &turn_ids {
                rt.readonly_turns.remove(tid);
                rt.turn_guards.remove(tid);
                rt.turn_last_activity.remove(tid);
                rt.open_tools.remove(tid);
                rt.guardrail_paused_turns.remove(tid);
                rt.aborted_turns.remove(tid);
                if let Some(h) = rt.turn_timeouts.remove(tid) {
                    h.abort();
                }
                if let Some(h) = rt.turn_silent_watchdogs.remove(tid) {
                    h.abort();
                }
            }
        }
        for sid in &session_ids {
            self.jobs.settle_session(sid);
        }
        let settled = lock(&self.store).converge_task_stopped(task_id, Some(frozen_at), failure);
        match settled {
            Ok((task, sessions, turns)) => {
                self.fork_context_delivered(task_id);
                self.task_exit_notify.notify_waiters();
                for turn in turns {
                    self.emit(EngineEvent::TurnUpdated { task_id: task_id.to_string(), turn });
                }
                for session in sessions {
                    self.emit(EngineEvent::SessionUpdated { task_id: task_id.to_string(), session });
                }
                let body = match failure {
                    Some((_, m)) => format!("{}：{}", task.title, m),
                    None => task.title.clone(),
                };
                let stopped = task.status == TaskStatus::Stopped;
                let relay = self.relay_turn_settled(task_id, None, TurnStatus::Interrupted, failure);
                self.emit(EngineEvent::TaskUpdated { task });
                if self.race_lane_settled(task_id) || !stopped {
                    return;
                }
                let (title, level) = relay.unwrap_or_else(|| ("任务已停止".into(), "info"));
                self.emit(EngineEvent::notify(task_id.to_string(), title, body, level));
            }
            Err(_) => {
                self.task_exit_notify.notify_waiters();
            }
        }
    }

    /// 该审批是否仍在等待回应。
    pub fn approval_pending(&self, approval_id: &str) -> bool {
        lock(&self.rt).approvals.contains_key(approval_id)
    }

    pub fn has_pending_approval_for_task(&self, task_id: &str) -> bool {
        lock(&self.rt)
            .approvals
            .values()
            .any(|a| a.task_id == task_id)
    }

    /// 该任务是否存在需要桌面人工确认（非 Bot 可免打扰代审）的待审批请求。
    pub fn has_desktop_pending_approval_for_task(&self, task_id: &str) -> bool {
        lock(&self.rt)
            .approvals
            .values()
            .any(|a| a.task_id == task_id && !(a.bot_managed && !a.desktop_only))
    }

    /// 列出指定任务当前所有待审批的结构化快照（按 UUIDv7 时间升序，最后一项为最新待审批），
    /// 供 `TaskDetail.pending_approvals` 回填，防止前端漏接事件或被刷新覆盖导致审批卡不可见。
    pub fn pending_approval_snapshots_for_task(&self, task_id: &str) -> Vec<PendingApprovalSnapshot> {
        let mut items: Vec<(String, PendingApprovalSnapshot)> = lock(&self.rt)
            .approvals
            .iter()
            .filter(|(_, a)| a.task_id == task_id)
            .map(|(aid, a)| {
                let command = a
                    .params
                    .get("command")
                    .and_then(Value::as_str)
                    .or_else(|| a.params.pointer("/toolCall/title").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let reason = a
                    .params
                    .get("reason")
                    .and_then(Value::as_str)
                    .or_else(|| a.params.pointer("/toolCall/kind").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let grant_root = a
                    .params
                    .get("grantRoot")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let can_bot_approve = a.bot_managed && !a.desktop_only;
                (
                    aid.clone(),
                    PendingApprovalSnapshot {
                        approval_id: aid.clone(),
                        turn_id: a.turn_id.clone(),
                        method: a.method.clone(),
                        command,
                        reason,
                        grant_root,
                        dangerous: a.dangerous,
                        danger_reason: a.danger_reason.clone(),
                        bot_managed: a.bot_managed,
                        can_bot_approve,
                        approval_location: Some(
                            if can_bot_approve { "desktop_or_bot" } else { "desktop_only" }.into(),
                        ),
                        params: a.params.clone(),
                    },
                )
            })
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0));
        items.into_iter().map(|(_, v)| v).collect()
    }

    /// 统一评估某任务审批请求的风险级别与是否必须留在桌面确认。
    fn assess_task_approval(
        &self,
        task_id: &str,
        method: &str,
        params: &Value,
        force_human_by_plugin: bool,
        force_human_reason: Option<&str>,
    ) -> (Option<String>, crate::approval_policy::ApprovalAssessment) {
        let (bot_id_opt, workspace_root) = {
            let s = lock(&self.store);
            let bot_id = s.bot_remote(task_id).ok().flatten();
            let ws = s
                .current_session(task_id)
                .ok()
                .and_then(|sess| sess.cwd)
                .or_else(|| {
                    s.get_task(task_id)
                        .ok()
                        .and_then(|t| t.project_id)
                        .and_then(|pid| s.get_project(&pid).ok())
                        .and_then(|p| p.local_path)
                });
            (bot_id, ws)
        };
        let is_hosted = bot_id_opt
            .as_deref()
            .is_some_and(|b| crate::bot_gateway::is_hosted(self, b));
        let assessment = crate::approval_policy::assess_approval(
            method,
            params,
            workspace_root.as_deref(),
            force_human_by_plugin,
            force_human_reason,
            is_hosted,
        );
        (bot_id_opt, assessment)
    }

    /// 列出指定任务当前所有待审批请求（按 UUIDv7 时间升序，最后一项为最新待审批）。
    pub fn pending_approvals_for_task(&self, task_id: &str) -> Vec<Value> {
        let mut items: Vec<(String, Value)> = lock(&self.rt)
            .approvals
            .iter()
            .filter(|(_, a)| a.task_id == task_id)
            .map(|(aid, a)| {
                let command = a
                    .params
                    .get("command")
                    .and_then(Value::as_str)
                    .or_else(|| a.params.pointer("/toolCall/title").and_then(Value::as_str))
                    .unwrap_or("");
                let reason = a
                    .params
                    .get("reason")
                    .and_then(Value::as_str)
                    .or_else(|| a.params.pointer("/toolCall/kind").and_then(Value::as_str))
                    .unwrap_or("");
                (
                    aid.clone(),
                    json!({
                        "approval_id": aid,
                        "turn_id": a.turn_id,
                        "method": a.method,
                        "command": command,
                        "reason": reason,
                        "grant_root": a.params.get("grantRoot").and_then(Value::as_str),
                        "dangerous": a.dangerous,
                        "danger_reason": a.danger_reason,
                        "can_bot_approve": !a.desktop_only,
                        "approval_location": if a.desktop_only { "desktop_only" } else { "desktop_or_bot" },
                    }),
                )
            })
            .collect();
        items.sort_by(|a, b| a.0.cmp(&b.0));
        items.into_iter().map(|(_, v)| v).collect()
    }

    /// 所有任务的待审批请求，附任务编号与标题（手机签批用）。
    pub fn pending_approvals_all(&self) -> Vec<Value> {
        let tasks: std::collections::BTreeSet<String> = lock(&self.rt).approvals.values().map(|a| a.task_id.clone()).collect();
        let mut out = Vec::new();
        for task in tasks {
            let title = lock(&self.store).get_task(&task).map(|t| t.title).unwrap_or_default();
            for mut item in self.pending_approvals_for_task(&task) {
                item["task_id"] = json!(task);
                item["task_title"] = json!(title);
                out.push(item);
            }
        }
        out
    }

    /// 读取单任务安全策略覆盖（`read_only` / `supervised` / `auto` / `full_access`；未设置返回 `None`）。
    pub fn task_security_policy_get(&self, task_id: &str) -> Option<String> {
        lock(&self.store).task_security_policy_get(task_id).ok().flatten()
    }

    /// 校验私人 Bot 远程 RPC 请求的安全策略是否超出该 Bot 的 `max_runtime_mode` 权限上限：
    /// - 远程 Bot 绝不允许自行把任务提权至 `full_access`；
    /// - 若 Bot 被限制为 `supervised`，远程 Bot 亦不可放宽至 `auto`。
    pub(crate) fn validate_bot_requested_security_policy(
        &self,
        task_id: &str,
        bot_max_mode: Option<&str>,
        policy: Option<&str>,
    ) -> Result<()> {
        let normalized = policy.map(str::trim).filter(|s| !s.is_empty());
        let cap = bot_max_mode
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| lock(&self.store).bot_remote_max_mode(task_id).ok().flatten());
        if let Some(cap) = cap {
            if normalized == Some("full_access") {
                return Err(EngineError::Invalid(
                    "Bot 远程调用受权限隔离约束，不可自行切换为「全部允许」；如需放行请在桌面端手动确认".into(),
                ));
            }
            if cap == "supervised" && normalized == Some("auto") {
                return Err(EngineError::Invalid(
                    "该 Bot 已锁定为每步桌面确认，远程调用不可放宽至「工作区自动」；如需放行请在桌面端手动确认".into(),
                ));
            }
        }
        Ok(())
    }

    /// 设置或清除单任务安全策略覆盖（本地桌面端操作可直接授权切换至 `full_access` / `auto`；
    /// 私人 Bot 远程 RPC 请求须先经 `validate_bot_requested_security_policy` 校验上限）。
    pub fn task_security_policy_set(&self, task_id: &str, policy: Option<&str>) -> Result<Option<String>> {
        let normalized = policy.map(str::trim).filter(|s| !s.is_empty());
        let saved = {
            let mut db = lock(&self.store);
            db.task_security_policy_set(task_id, normalized)?
        };
        if matches!(saved.as_deref(), Some("supervised" | "read_only")) {
            self.session_allow_sticky_clear_for_task(task_id);
        }
        Ok(saved)
    }

    fn session_allow_meta_key(session_id: &str) -> String {
        format!("session_allow_sticky:{session_id}")
    }

    fn session_allow_sticky_get(&self, session_id: &str) -> Option<SessionAllowScope> {
        if let Some(scope) = lock(&self.rt).session_allow_sticky.get(session_id).copied() {
            return Some(scope);
        }
        let persisted = lock(&self.store)
            .meta_get(&Self::session_allow_meta_key(session_id))
            .ok()
            .flatten()
            .and_then(|v| SessionAllowScope::from_str(&v));
        if let Some(scope) = persisted {
            lock(&self.rt).session_allow_sticky.insert(session_id.to_string(), scope);
        }
        persisted
    }

    fn session_allow_sticky_set(&self, session_id: &str, scope: SessionAllowScope) {
        if session_id.trim().is_empty() {
            return;
        }
        let next = match self.session_allow_sticky_get(session_id) {
            Some(SessionAllowScope::HumanSafe) => SessionAllowScope::HumanSafe,
            _ => scope,
        };
        lock(&self.rt).session_allow_sticky.insert(session_id.to_string(), next);
        let _ = lock(&self.store).meta_set(&Self::session_allow_meta_key(session_id), Some(next.as_str()));
    }

    fn session_allow_sticky_clear_for_task(&self, task_id: &str) {
        let session_ids: Vec<String> = {
            let s = lock(&self.store);
            s.task_detail(task_id)
                .map(|d| d.sessions.into_iter().map(|sess| sess.id).collect())
                .unwrap_or_default()
        };
        if session_ids.is_empty() {
            return;
        }
        {
            let mut rt = lock(&self.rt);
            for sid in &session_ids {
                rt.session_allow_sticky.remove(sid);
            }
        }
        let mut s = lock(&self.store);
        for sid in &session_ids {
            let _ = s.meta_set(&Self::session_allow_meta_key(sid), None);
        }
    }

    /// 判断任务是否处于「Bot 默认放行、危险才拦」受控模式：
    /// 由非托管私人 Bot 远程发起、Bot 未锁定为 `supervised`，且未在单任务层显式覆盖安全策略。
    pub(crate) fn is_bot_guarded_default(&self, task_id: &str) -> bool {
        let (policy, bot_id, cap) = {
            let s = lock(&self.store);
            (
                s.task_security_policy_get(task_id).ok().flatten(),
                s.bot_remote(task_id).ok().flatten(),
                s.bot_remote_max_mode(task_id).ok().flatten(),
            )
        };
        if policy.is_some() {
            return false;
        }
        let Some(bot_id) = bot_id else {
            return false;
        };
        if cap.as_deref() == Some("supervised") {
            return false;
        }
        !crate::bot_gateway::is_hosted(self, &bot_id)
    }

    /// 解析任务实际生效的运行时权限档位：
    /// 1. 优先采用单任务显式安全策略（`supervised` / `auto` / `full_access`，含桌面端「本会话全部允许」手动授权）；
    /// 2. 私人 Bot 反向派活任务（非托管且未被限制为 `supervised`）默认采用 `FullAccess` 语义
    ///    （常规操作自动放行、危险操作仍由 `assess_approval` 拦截至桌面）；
    ///    若 Bot 配置了 `max_runtime_mode = "supervised"` 则收紧为 `Supervised`；
    ///    托管远程 MCP 连接器不继承 `FullAccess`；
    /// 3. 本机普通任务继承全局默认 `settings.mode`。
    pub(crate) fn effective_runtime_mode(&self, task_id: &str) -> RuntimeMode {
        let (policy, bot_id, cap) = {
            let s = lock(&self.store);
            (
                s.task_security_policy_get(task_id).ok().flatten(),
                s.bot_remote(task_id).ok().flatten(),
                s.bot_remote_max_mode(task_id).ok().flatten(),
            )
        };
        match policy.as_deref() {
            Some("supervised") => return RuntimeMode::Supervised,
            Some("auto") => return RuntimeMode::Auto,
            Some("full_access") => return RuntimeMode::FullAccess,
            _ => {}
        }
        if let Some(bot_id) = bot_id {
            if cap.as_deref() == Some("supervised") {
                return RuntimeMode::Supervised;
            }
            if crate::bot_gateway::is_hosted(self, &bot_id) {
                let m = self.settings().mode;
                return if m == RuntimeMode::FullAccess { RuntimeMode::Auto } else { m };
            }
            return RuntimeMode::FullAccess;
        }
        self.settings().mode
    }

    /// 解析下发给底层 Agent CLI（Codex / Claude / ACP）的运行时权限档位：
    /// Bot 派活处于默认「常规放行、危险拦截」模式（桌面未显式设为 `full_access`）时，
    /// 底层驱动保持 `Auto`（Codex `on-request`、Claude `acceptEdits`、ACP `accept-edits`），
    /// 让受控命令回调经过 `assess_task_approval`：安全命令自动秒放，危险命令精准拦截至桌面。
    pub(crate) fn driver_runtime_mode(&self, task_id: &str) -> RuntimeMode {
        let mode = self.effective_runtime_mode(task_id);
        if mode == RuntimeMode::FullAccess && self.is_bot_guarded_default(task_id) {
            RuntimeMode::Auto
        } else {
            mode
        }
    }

    /// 统一审批自动放行判定（跨 ACP / Claude / Codex）：
    /// - 只读阶段或插件 `force_human` 永不自动放行；
    /// - 显式桌面 `full_access`（或非 Bot 任务继承全局 `FullAccess`）：自动放行（`acceptForSession`）；
    /// - Bot 派活默认模式（非 `supervised`、非托管、非显式收紧）：仅对 `!assessment.desktop_only` 的常规操作自动放行（`accept`），危险操作一律拦截；
    /// - 会话粘性「本会话允许」（`acceptForSession`）：同会话后续非危险操作自动放行（`accept`），危险操作与插件强拦仍拦截。
    pub(crate) fn decide_auto_approval(
        &self,
        task_id: &str,
        session_id: &str,
        is_read_only: bool,
        force_human_by_plugin: bool,
        is_bot_task: bool,
        assessment: &crate::approval_policy::ApprovalAssessment,
    ) -> Option<&'static str> {
        if is_read_only || force_human_by_plugin {
            return None;
        }
        let explicit_policy = self.task_security_policy_get(task_id);
        if explicit_policy.as_deref() == Some("read_only") {
            return None;
        }
        let eff = self.effective_runtime_mode(task_id);
        // 1. 无限制全部允许：普通任务处于 FullAccess，或桌面端显式为任务切换 full_access（「本会话全部允许」）
        if (!is_bot_task && eff == RuntimeMode::FullAccess)
            || (is_bot_task && explicit_policy.as_deref() == Some("full_access"))
        {
            return Some("acceptForSession");
        }
        // 2. Bot 派活默认全部允许、危险才拦：用单次 accept 放行，确保后续命令仍经 assess 拦截危险操作
        if is_bot_task && !assessment.desktop_only && eff == RuntimeMode::FullAccess {
            return Some("accept");
        }
        // 3. 「本会话允许」（acceptForSession）粘住：本会话后续非危险操作自动放行，危险操作仍拦截
        if let Some(scope) = self.session_allow_sticky_get(session_id) {
            let safe_for_scope = match scope {
                SessionAllowScope::BotSafe => !assessment.desktop_only,
                SessionAllowScope::HumanSafe => !assessment.dangerous && !force_human_by_plugin,
            };
            if safe_for_scope {
                return Some("accept");
            }
        }
        None
    }

    async fn send_approval(self: &Arc<Self>, pending: &PendingApproval, decision: &str) -> Result<()> {
        match &pending.backend {
            ApprovalBackend::Codex => {
                let server = self.server().await?;
                let result = if pending.method == "item/permissions/requestApproval" {
                    permissions_response(&pending.params, decision)
                } else {
                    json!({"decision": decision})
                };
                server.respond(pending.rpc_id.clone(), result).await?;
            }
            ApprovalBackend::Acp(client) => {
                let result = acp::permission_response(&pending.params, decision);
                client
                    .respond(pending.rpc_id.clone(), result)
                    .await
                    .map_err(|e| EngineError::Invalid(e.to_string()))?;
            }
            ApprovalBackend::Claude(responder) => {
                let allow = matches!(decision, "accept" | "acceptForSession");
                let reason = (!allow).then_some("用户拒绝执行该工具");
                responder.respond(allow, reason).map_err(EngineError::Invalid)?;
            }
        }
        Ok(())
    }

    /// 回应审批：`accept` / `acceptForSession` / `decline` / `cancel`。
    pub async fn respond_approval(self: &Arc<Self>, approval_id: &str, decision: &str) -> Result<()> {
        self.respond_approval_with_actor(approval_id, decision, None).await
    }

    /// 回应审批并记录审批操作方（如 `Some("bot")`），便于界面与审计回溯。
    pub async fn respond_approval_with_actor(
        self: &Arc<Self>,
        approval_id: &str,
        decision: &str,
        actor: Option<&str>,
    ) -> Result<()> {
        if !["accept", "acceptForSession", "decline", "cancel"].contains(&decision) {
            return Err(EngineError::Invalid("未知审批决定".into()));
        }
        let pending = lock(&self.rt)
            .approvals
            .remove(approval_id)
            .ok_or_else(|| EngineError::Invalid("审批请求已失效（可能引擎已重启）".into()))?;
        if let Err(e) = self.send_approval(&pending, decision).await {
            // 没送达 Agent：放回去供重试；回合若已结束则不再保留
            let ended = lock(&self.store).get_turn(&pending.turn_id).map_or(true, |t| t.ended_at.is_some());
            if !ended {
                lock(&self.rt).approvals.insert(approval_id.to_string(), pending);
            }
            return Err(e);
        }
        let mut resolved_payload = json!({
            "type": "approvalResolved",
            "approvalId": approval_id,
            "decision": decision,
        });
        if let Some(by) = actor.filter(|s| !s.trim().is_empty()) {
            resolved_payload["approvedBy"] = json!(by);
        }
        if let Ok(Some(item)) = lock(&self.store).append_item(
            &pending.turn_id,
            ItemKind::Notice,
            None,
            &resolved_payload,
        ) {
            self.emit(EngineEvent::ItemAppended { task_id: pending.task_id.clone(), item });
        }
        // 「本会话允许」（acceptForSession）粘住：记录当前会话粘性放行，并顺带放行同会话内其余并发非危险待审批
        if decision == "acceptForSession" {
            let scope = if actor == Some("bot") {
                SessionAllowScope::BotSafe
            } else {
                SessionAllowScope::HumanSafe
            };
            self.session_allow_sticky_set(&pending.session_id, scope);
            let siblings: Vec<(String, PendingApproval)> = {
                let mut rt = lock(&self.rt);
                let keys: Vec<String> = rt
                    .approvals
                    .iter()
                    .filter(|(_, a)| {
                        a.session_id == pending.session_id
                            && !a.force_human_by_plugin
                            && match scope {
                                SessionAllowScope::BotSafe => !a.desktop_only,
                                SessionAllowScope::HumanSafe => !a.dangerous,
                            }
                    })
                    .map(|(k, _)| k.clone())
                    .collect();
                keys.into_iter()
                    .filter_map(|k| rt.approvals.remove(&k).map(|v| (k, v)))
                    .collect()
            };
            for (sib_id, sib) in siblings {
                if self.send_approval(&sib, "accept").await.is_ok() {
                    let mut sib_payload = json!({
                        "type": "approvalResolved",
                        "approvalId": sib_id,
                        "decision": "acceptForSession",
                    });
                    if let Some(by) = actor.filter(|s| !s.trim().is_empty()) {
                        sib_payload["approvedBy"] = json!(by);
                    }
                    if let Ok(Some(item)) = lock(&self.store).append_item(
                        &sib.turn_id,
                        ItemKind::Notice,
                        None,
                        &sib_payload,
                    ) {
                        self.emit(EngineEvent::ItemAppended { task_id: sib.task_id.clone(), item });
                    }
                } else {
                    let ended = lock(&self.store).get_turn(&sib.turn_id).map_or(true, |t| t.ended_at.is_some());
                    if !ended {
                        lock(&self.rt).approvals.insert(sib_id, sib);
                    }
                }
            }
        }
        let still_waiting = lock(&self.rt).approvals.values().any(|a| a.task_id == pending.task_id);
        if !still_waiting {
            let session = lock(&self.store).current_session(&pending.task_id)?;
            let s = lock(&self.store).set_session_status(&session.id, SessionStatus::Running)?;
            let _ = lock(&self.store).set_task_status(&pending.task_id, TaskStatus::Active);
            self.emit(EngineEvent::SessionUpdated { task_id: pending.task_id.clone(), session: s });
            self.emit_task(&pending.task_id);
        }
        Ok(())
    }

    /// 与派发和删除互斥，避免继续使用迁移前的 cwd 或临时线程。
    pub async fn promote_scratch(&self, id: &str, project_id: Option<&str>) -> Result<Task> {
        let _guard = self.workspace_gate.write().await;
        let mut store = lock(&self.store);
        let task = store.get_task(id)?;
        let session = store.current_session(id)?;
        // 转正后仍留在原来的执行区，避免跨磁盘移动
        let cwd = session.cwd.as_deref().map(PathBuf::from).unwrap_or_default();
        let root = self
            .exec_roots()
            .into_iter()
            .find(|r| cwd == r.join("scratch").join(&task.id))
            .unwrap_or_else(|| self.data_dir());
        let src = root.join("scratch").join(&task.id);
        let dst = root.join("tasks").join(&task.id);
        if !task.scratch || session.workspace_mode != WorkspaceMode::ScratchDir
            || session.cwd.as_deref().map(Path::new) != Some(src.as_path())
            || !src.is_dir() || src.is_symlink() || dst.symlink_metadata().is_ok() {
            return Err(EngineError::Invalid("临时目录不可用或目标目录已存在".into()));
        }
        store.ensure_task_idle(id)?;
        std::fs::create_dir_all(root.join("tasks"))
            .and_then(|_| std::fs::rename(&src, &dst))
            .map_err(|e| EngineError::Invalid(format!("迁移临时目录失败：{e}")))?;
        let task = match store.promote_scratch(id, project_id, &dst.to_string_lossy()) {
            Ok(task) => task,
            Err(e) => {
                std::fs::rename(&dst, &src).map_err(|rollback| EngineError::Invalid(
                    format!("{e}，回滚失败：{rollback}，文件位于 {}", dst.display())))?;
                return Err(e.into());
            }
        };
        let updated = store.current_session(id)?;
        drop(store);
        if let Some(tid) = session.engine_thread_id {
            lock(&self.rt).threads.remove(&tid);
        }
        self.emit(EngineEvent::SessionUpdated { task_id: id.into(), session: updated });
        self.emit(EngineEvent::TaskUpdated { task: task.clone() });
        Ok(task)
    }

    /// 关闭 / 删除任务：临时会话彻底净场（删目录），普通任务写墓碑；隔离 worktree 无未提交改动时释放。
    pub async fn delete_task(self: &Arc<Self>, task_id: &str) -> Result<Option<String>> {
        self.acceptance_stop(task_id);
        let _guard = self.workspace_gate.write().await;
        lock(&self.store).ensure_local_exec(task_id)?;
        self.stop_side_chats_of_task(task_id).await;
        self.relay_stop_verify(task_id);
        let _ = self.interrupt(task_id).await;
        let (task, sessions) = {
            let st = lock(&self.store);
            (st.get_task(task_id)?, st.sessions_of(task_id)?)
        };
        // 等待该任务活跃子进程响应中断退出；超时后强制终止 ACP 进程树，避免删目录时仍被写入。
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while self.task_is_running(task_id) && tokio::time::Instant::now() < deadline {
            let notified = self.task_exit_notify.notified();
            let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
            let _ = tokio::time::timeout(remain.min(Duration::from_millis(100)), notified).await;
        }
        let mut kept = None;
        for s in &sessions {
            if let Some(tid) = &s.engine_thread_id {
                lock(&self.rt).threads.remove(tid);
            }
            if let Some(acp_h) = self.acp_sessions.lock().await.remove(&s.id) {
                acp_h.client.shutdown().await;
            }
            if let Some(timer) = lock(&self.claude_idle_timers).remove(&s.id) {
                timer.abort();
            }
            if let Some(claude_h) = self.claude_sessions.lock().await.remove(&s.id) {
                claude_h.shutdown().await;
            }
        }
        let hard_deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        while self.task_is_running(task_id) && tokio::time::Instant::now() < hard_deadline {
            let notified = self.task_exit_notify.notified();
            let remain = hard_deadline.saturating_duration_since(tokio::time::Instant::now());
            let _ = tokio::time::timeout(remain.min(Duration::from_millis(100)), notified).await;
        }
        for s in &sessions {
            let Some(cwd) = s.cwd.as_deref().map(PathBuf::from) else { continue };
            match s.workspace_mode {
                WorkspaceMode::ScratchDir => {
                    // 旧版本转正只更新了任务标记，仍可能留下 scratch_dir。
                    if task.scratch && self.is_exec_path(&cwd, "scratch", task_id) {
                        let _ = std::fs::remove_dir_all(&cwd);
                    } else {
                        kept = Some(format!("已保留工作目录：{}", cwd.display()));
                    }
                }
                WorkspaceMode::Worktree => {
                    let root = task.project_id.as_deref().and_then(|p| lock(&self.store).get_project(p).ok()).and_then(|p| p.local_path);
                    let reason = match root {
                        _ if !cwd.is_dir() => None,
                        None => Some("找不到所属项目目录".to_string()),
                        Some(root) => match git::remove_worktree(Path::new(&root), &cwd, false) {
                            Ok(true) => None,
                            Ok(false) => Some("工作区有未提交改动".into()),
                            Err(e) => Some(format!("无法确认工作区状态（{e}）")),
                        },
                    };
                    if let Some(reason) = reason {
                        let canon = std::fs::canonicalize(&cwd).unwrap_or_else(|_| cwd.clone());
                        let note = json!({ "title": task.title, "reason": reason, "at": devpulse_core::ids::now_ms() });
                        let _ = lock(&self.store).meta_set(&crate::auto_archive::kept_workspace_key(&canon), Some(&note.to_string()));
                        kept = Some(format!("{reason}，已保留目录：{}", cwd.display()));
                    }
                }
                WorkspaceMode::EmptyDir => {
                    if self.is_exec_path(&cwd, "workspaces", task_id) {
                        let _ = std::fs::remove_dir_all(&cwd);
                    }
                }
                WorkspaceMode::InPlace | WorkspaceMode::RemoteBot => {}
            }
        }
        let race = lock(&self.store).race_entry_of_task(task_id).ok().flatten();
        let relay = self.relay_task_removing(&task);
        lock(&self.store).delete_task(task_id)?;
        if let Some((repo, ids)) = relay {
            ids.iter().for_each(|id| crate::snapshot::drop_refs(&repo, id));
        }
        if let Some(e) = race {
            self.race_lane_removed(&e.race_id);
        }
        let _ = lock(&self.store).meta_set(&format!("task_kb_prefs:{task_id}"), None);
        self.kb_mcp.remove_task(task_id).await;
        self.pds.remove_task(task_id).await;
        self.grafana.remove_task(task_id).await;
        self.connectors.remove_task(task_id).await;
        lock(&self.rt).l2_expanded.remove(task_id);
        let _ = std::fs::remove_dir_all(attach::task_dir(&self.data_dir(), task_id));
        self.emit(EngineEvent::TaskRemoved { task_id: task_id.into() });
        Ok(kept)
    }

    // ------------------------------------------------------------ Diff 审阅

    fn session_cwd_base(&self, task_id: &str) -> Result<(PathBuf, String)> {
        let s = lock(&self.store).current_session(task_id)?;
        let cwd = s.cwd.ok_or_else(|| EngineError::Invalid("会话工作目录未就绪".into()))?;
        let cwd_path = PathBuf::from(&cwd);
        if !cwd_path.is_dir() && s.workspace_mode == WorkspaceMode::Worktree {
            return Err(EngineError::Invalid(
                "该会话的隔离工作区已释放（分支已保留），取消归档后可自动恢复并查看改动".into(),
            ));
        }
        let base = s.base_commit.ok_or_else(|| EngineError::Invalid("该工作区不是 git 仓库，无法审阅 Diff".into()))?;
        let effective = git::resolve_diff_base(
            &cwd_path,
            &base,
            s.branch.as_deref(),
            s.workspace_mode == WorkspaceMode::InPlace,
        );
        Ok((cwd_path, effective))
    }

    pub fn task_report(&self, task_id: &str) -> Result<git::TaskReport> {
        lock(&self.store).ensure_local_exec(task_id)?;
        let (cwd, base) = self.session_cwd_base(task_id)?;
        Ok(git::task_report(&cwd, &base)?)
    }

    pub fn diff_stat(&self, task_id: &str) -> Result<Vec<git::FileStat>> {
        let (cwd, base) = self.session_cwd_base(task_id)?;
        Ok(git::diff_stat(&cwd, &base)?)
    }

    /// 任务工作区一瞥。会话不在本机执行、没有 git 基线或目录已释放时为空，不算错误。
    pub fn glance(&self, task_id: &str) -> Result<Option<git::Glance>> {
        self.glance_for_target(task_id, None)
    }

    /// 任务工作区一瞥（支持按指定目标分支评估已合并状态与目标分支展示）。
    pub fn glance_for_target(&self, task_id: &str, target_override: Option<&str>) -> Result<Option<git::Glance>> {
        let (s, project_repo, saved_target) = {
            let store = lock(&self.store);
            let s = store.current_session(task_id)?;
            if s.exec_device != store.device_id() {
                return Ok(None);
            }
            let project_repo = store
                .get_task(task_id)
                .ok()
                .and_then(|t| t.project_id)
                .and_then(|pid| store.get_project(&pid).ok())
                .and_then(|p| p.local_path)
                .map(PathBuf::from)
                .filter(|p| p.is_dir());
            let saved_target = store.task_merge_target(task_id).ok().flatten();
            (s, project_repo, saved_target)
        };
        let (Some(cwd), Some(base)) = (s.cwd.map(PathBuf::from), s.base_commit) else { return Ok(None) };
        if !cwd.is_dir() {
            return Ok(None);
        }
        let preferred = target_override
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .or(saved_target.as_deref());
        Ok(Some(git::glance_with_targets(
            &cwd,
            &base,
            s.branch.as_deref(),
            s.workspace_mode == WorkspaceMode::InPlace,
            project_repo.as_deref(),
            preferred,
        )?))
    }

    /// 设置或清除任务的本机合并目标分支偏好。
    pub fn set_task_merge_target(&self, task_id: &str, target_branch: Option<&str>) -> Result<()> {
        let clean = target_branch.map(str::trim).filter(|s| !s.is_empty());
        if let Some(br) = clean {
            git::valid_ref_name(br)?;
        }
        lock(&self.store).set_task_merge_target(task_id, clean)?;
        Ok(())
    }

    /// 批量计算本机任务的侧栏 Git 交付状态（仅本机只读 Git 查询，不上传任何仓库数据）。
    pub fn task_git_marks(&self) -> Result<std::collections::BTreeMap<String, git::TaskGitMark>> {
        self.acceptance_refresh_stale();
        let targets = lock(&self.store).local_task_git_targets()?;
        Ok(git::batch_task_git_marks(&targets))
    }

    /// 批量计算本机任务的代码增删行数（供通知中心补齐历史任务的 `+N -M` 统计并回填本地缓存）。
    pub fn task_diff_totals(
        &self,
        task_ids: &[String],
    ) -> Result<std::collections::BTreeMap<String, devpulse_core::model::DiffLineTotals>> {
        let targets = lock(&self.store).local_task_git_targets()?;
        let filter: Option<std::collections::HashSet<String>> = if task_ids.is_empty() {
            None
        } else {
            Some(task_ids.iter().cloned().collect())
        };
        let totals = git::batch_task_diff_totals(&targets, filter.as_ref());
        if !totals.is_empty() {
            let mut store = lock(&self.store);
            for (tid, val) in &totals {
                let _ = store.save_task_diff_totals(tid, *val);
            }
        }
        Ok(totals)
    }

    pub fn diff_file(&self, task_id: &str, path: &str) -> Result<String> {
        let (cwd, base) = self.session_cwd_base(task_id)?;
        Ok(git::diff_file(&cwd, &base, path)?)
    }

    // ------------------------------------------------------------ 通知处理

    pub(crate) fn emit_task(&self, task_id: &str) {
        if let Ok(task) = lock(&self.store).get_task(task_id) {
            self.emit(EngineEvent::TaskUpdated { task });
        }
    }

    fn ctx_of(&self, tid: &str) -> Option<(String, String)> {
        lock(&self.rt).threads.get(tid).map(|t| (t.task_id.clone(), t.session_id.clone()))
    }

    /// 解析通知所属的本地回合。
    fn local_turn(&self, tid: &str, engine_turn: Option<&str>) -> Option<String> {
        if let Some(et) = engine_turn
            && let Some(l) = self.bind_turn(tid, et)
        {
            return Some(l);
        }
        let rt = lock(&self.rt);
        let t = rt.threads.get(tid)?;
        t.active.as_ref().map(|a| a.1.clone()).or_else(|| t.pending_turn.clone())
    }

    /// 若共享 `codex app-server` 当前没有其他任务在用（含正在启动、尚未建好线程的任务）且无问答线程，
    /// 则回收僵死进程以便下次干净重启。`task_id` 为发起回收的任务自身，不计入占用。
    async fn recycle_server_if_no_active_turns(&self, task_id: &str) {
        let unused = || {
            let rt = lock(&self.rt);
            rt.qa_threads.is_empty()
                && !rt.threads.values().any(|t| t.active.is_some() || t.pending_turn.is_some())
                && rt.dispatching_tasks.iter().all(|t| t == task_id)
        };
        if !unused() {
            return;
        }
        let srv = {
            let mut guard = self.server.lock().await;
            if !unused() {
                return;
            }
            *lock(&self.server_mcp_fp) = None;
            let sessions: Vec<String> = {
                let mut rt = lock(&self.rt);
                rt.turn_map.clear();
                rt.threads.drain().map(|(_, t)| t.session_id).collect()
            };
            sessions.iter().for_each(|sid| self.jobs.settle_session(sid));
            guard.take()
        };
        if let Some(s) = srv {
            s.shutdown().await;
        }
    }

    fn mark_turn_activity(&self, turn_id: &str) {
        lock(&self.rt)
            .turn_last_activity
            .insert(turn_id.to_string(), std::time::Instant::now());
    }

    /// 登记命令/工具开始或结束。回合已结束后迟到的事件忽略。
    fn track_tool(&self, turn_id: &str, tool_id: &str, open: bool) {
        if tool_id.is_empty() {
            return;
        }
        let mut rt = lock(&self.rt);
        if !rt.turn_guards.contains_key(turn_id) {
            return;
        }
        let tools = rt.open_tools.entry(turn_id.to_string()).or_default();
        if open {
            tools.insert(tool_id.to_string());
        } else {
            tools.remove(tool_id);
        }
    }

    /// 为新启动的回合初始化行为熔断状态机、单任务时长上限超时提醒与无输出静默看门狗。
    fn begin_turn_guard(self: &Arc<Self>, task_id: &str, session_id: &str, turn_id: &str, read_only: bool) {
        self.begin_turn_guard_inner(task_id, session_id, turn_id, read_only, None);
    }

    fn begin_turn_guard_inner(
        self: &Arc<Self>,
        task_id: &str,
        session_id: &str,
        turn_id: &str,
        read_only: bool,
        timeout_override_ms: Option<u64>,
    ) {
        self.begin_turn_guard_with_silent(task_id, session_id, turn_id, read_only, timeout_override_ms, None);
    }

    fn begin_turn_guard_with_silent(
        self: &Arc<Self>,
        task_id: &str,
        session_id: &str,
        turn_id: &str,
        read_only: bool,
        timeout_override_ms: Option<u64>,
        // （预警，无活动中止，工具执行中无输出中止），工具时限为 0 表示不限
        silent_override_ms: Option<(u64, u64, u64)>,
    ) {
        let cfg = self.guardrail_config();
        {
            let mut rt = lock(&self.rt);
            if let Some(old_prep) = rt.prep_watchdogs.remove(task_id) {
                old_prep.abort();
            }
            rt.turn_guards
                .insert(turn_id.to_string(), guardrail::TurnGuardState::new(read_only, cfg));
            rt.turn_last_activity
                .insert(turn_id.to_string(), std::time::Instant::now());
            if let Some(old) = rt.turn_timeouts.remove(turn_id) {
                old.abort();
            }
            if let Some(old) = rt.turn_silent_watchdogs.remove(turn_id) {
                old.abort();
            }
        }
        // 启动无输出静默看门狗（默认 90s 预警、180s 自动中止并回收僵死进程，杜绝 483s 静默卡死）
        let (silent_warn_ms, silent_abort_ms, tool_abort_ms) = silent_override_ms.unwrap_or_else(|| {
            let abort_secs = std::env::var("DEVPULSE_SILENT_TIMEOUT_SECS")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .map(|s| s.clamp(15, 600))
                .unwrap_or(180);
            let warn_secs = std::env::var("DEVPULSE_SILENT_WARN_SECS")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .map(|s| s.clamp(5, abort_secs.saturating_sub(5).max(5)))
                .unwrap_or((abort_secs / 2).max(15));
            (warn_secs * 1000, abort_secs * 1000, u64::from(cfg.tool_timeout_mins) * 60_000)
        });
        {
            let eng = self.clone();
            let tid_task = task_id.to_string();
            let tid_sess = session_id.to_string();
            let tid_turn = turn_id.to_string();
            let poll_step = Duration::from_millis((silent_warn_ms / 4).clamp(50, 5_000));
            let handle = tokio::spawn(async move {
                let mut warned = false;
                loop {
                    tokio::time::sleep(poll_step).await;
                    let (still_running, waiting_approval, tool_running, silent_ms) = {
                        let rt = lock(&eng.rt);
                        let running = rt.turn_guards.contains_key(&tid_turn);
                        let has_approval = rt.approvals.values().any(|a| a.task_id == tid_task);
                        let elapsed = rt
                            .turn_last_activity
                            .get(&tid_turn)
                            .map(|t| t.elapsed().as_millis() as u64)
                            .unwrap_or(0);
                        let tool = rt.open_tools.get(&tid_turn).is_some_and(|t| !t.is_empty());
                        (running, has_approval, tool, elapsed)
                    };
                    if !still_running {
                        break;
                    }
                    if waiting_approval {
                        // 等待人工审批期间不计入 Agent 静默卡死
                        eng.mark_turn_activity(&tid_turn);
                        continue;
                    }
                    // 编译、测试等长命令执行中可以长时间没有输出，不算 Agent 卡死
                    if silent_ms < silent_warn_ms {
                        warned = false;
                    }
                    if !tool_running && !warned && silent_ms >= silent_warn_ms {
                        warned = true;
                        let secs = (silent_ms / 1000).max(1);
                        let msg = format!(
                            "Agent 已连续 {secs} 秒无任何输出或工具活动，可能正在等待外部连接或卡住；可随时点击「停止」重试，若仍无响应将自动中止。"
                        );
                        if let Ok(Some(item)) = lock(&eng.store).append_item(
                            &tid_turn,
                            ItemKind::Notice,
                            Some(&format!("silent_warn:{tid_turn}")),
                            &json!({ "type": "guardrail_notice", "reason": "silent_warn", "text": msg }),
                        ) {
                            eng.emit(EngineEvent::ItemAppended {
                                task_id: tid_task.clone(),
                                item,
                            });
                        }
                    }
                    let abort_ms = if tool_running { tool_abort_ms } else { silent_abort_ms };
                    if abort_ms > 0 && silent_ms >= abort_ms {
                        let secs = (silent_ms / 1000).max(1);
                        let detail = if tool_running {
                            format!(
                                "命令或工具已执行 {} 分钟且没有任何输出，已中止并回收进程。确需更久时，可在「设置 → 护栏」调高「命令无输出上限」后重试。",
                                (secs / 60).max(1)
                            )
                        } else { format!(
                            "Agent 启动后连续 {secs} 秒无输出（无文本流、无工具调用、无审批请求），已自动中止并回收进程，请检查网络/模型状态后重试或切换其他 Agent。"
                        ) };
                        let mut codex_turns: Vec<(String, String)> = Vec::new();
                        // 清理本回合活跃状态，先抢占终态结算权再回收可能卡死的进程（若用户已主动终止则交由终止状态机结算）
                        let still_same = {
                            let mut rt = lock(&eng.rt);
                            if !rt.turn_guards.contains_key(&tid_turn) || rt.stopping_since.contains_key(&tid_task) {
                                false
                            } else {
                                for (thread_id, t) in rt.threads.iter_mut() {
                                    if t.task_id == tid_task {
                                        if let Some((engine_turn, _)) = t.active.take() {
                                            codex_turns.push((thread_id.clone(), engine_turn));
                                        }
                                        t.pending_turn = None;
                                    }
                                }
                                rt.active_tasks.remove(&tid_task);
                                if let Some(tx) = rt.stream_cancels.remove(&tid_task) {
                                    let _ = tx.send(());
                                }
                                rt.aborted_turns.insert(tid_turn.clone(), ("silent_timeout".into(), detail.clone()));
                                // 驱动可能抢先结算本回合；先摘下自身句柄，避免回收做到一半被取消
                                rt.turn_silent_watchdogs.remove(&tid_turn);
                                true
                            }
                        };
                        if !still_same {
                            break;
                        }
                        // 共享 app-server 上还有其他会话时不能关进程，因此先让 Codex 停掉这一轮，避免它继续改文件
                        let server = eng.server.lock().await.clone();
                        if let Some(server) = server {
                            for (thread_id, engine_turn) in codex_turns {
                                let _ = server
                                    .request_timeout(
                                        "turn/interrupt",
                                        json!({"threadId": thread_id, "turnId": engine_turn}),
                                        Duration::from_secs(5),
                                    )
                                    .await;
                            }
                        }
                        // 全驱动回收：ACP / Claude 长驻 / Codex app-server
                        let acp_removed = eng.acp_sessions.lock().await.remove(&tid_sess);
                        if let Some(acp_h) = acp_removed {
                            let _ = lock(&acp_h.active_turn).take();
                            log_acp_stderr(&acp_h.client, &tid_task, &tid_turn).await;
                            let _ = acp_h
                                .client
                                .notify("session/cancel", json!({"sessionId": acp_h.acp_session_id}))
                                .await;
                            acp_h.client.shutdown().await;
                        }
                        let idle_timer = lock(&eng.claude_idle_timers).remove(&tid_sess);
                        if let Some(timer) = idle_timer {
                            timer.abort();
                        }
                        let claude_removed = eng.claude_sessions.lock().await.remove(&tid_sess);
                        if let Some(ch) = claude_removed {
                            ch.shutdown().await;
                        }
                        eng.jobs.settle_session(&tid_sess);
                        eng.recycle_server_if_no_active_turns(&tid_task).await;
                        let _ = eng.finish_turn(
                            &tid_task,
                            &tid_sess,
                            &tid_turn,
                            TurnStatus::Failed,
                            Some(("silent_timeout", &detail)),
                        );
                        break;
                    }
                }
            });
            lock(&self.rt)
                .turn_silent_watchdogs
                .insert(turn_id.to_string(), handle);
        }
        if cfg.task_timeout_mins == 0 && timeout_override_ms.is_none() {
            return;
        }
        let prior_ms = lock(&self.store).task_prior_active_ms(task_id).unwrap_or(0);
        let limit_ms = (cfg.task_timeout_mins.max(1) as i64) * 60_000;
        let wait_ms = timeout_override_ms.unwrap_or_else(|| {
            if prior_ms < limit_ms {
                (limit_ms - prior_ms).max(1_000) as u64
            } else {
                // 历史已超限但用户主动续跑：给本轮一个完整的单次上限窗口后再提醒，避免一启动就刷屏
                limit_ms as u64
            }
        });
        let eng = self.clone();
        let tid_task = task_id.to_string();
        let tid_turn = turn_id.to_string();
        let limit_mins = cfg.task_timeout_mins.max(1);
        let handle = tokio::spawn(async move {
            // 等待人工审批的时间不计入运行时长
            let mut left = Duration::from_millis(wait_ms);
            while !left.is_zero() {
                let step = left.min(Duration::from_secs(1));
                tokio::time::sleep(step).await;
                let rt = lock(&eng.rt);
                if !rt.turn_guards.contains_key(&tid_turn) {
                    return;
                }
                if !rt.approvals.values().any(|a| a.task_id == tid_task) {
                    left -= step;
                }
            }
            let elapsed_mins = ((prior_ms + wait_ms as i64) / 60_000).max(limit_mins as i64);
            let msg = format!(
                "任务累计运行时长已达上限（约 {elapsed_mins} 分钟 / 上限 {limit_mins} 分钟），请检查当前进展，按需纠偏或点击「停止」。"
            );
            if let Ok(Some(item)) = lock(&eng.store).append_item(
                &tid_turn,
                ItemKind::Notice,
                None,
                &json!({
                    "type": "guardrail_timeout",
                    "elapsed_mins": elapsed_mins,
                    "limit_mins": limit_mins,
                    "text": msg,
                }),
            ) {
                eng.emit(EngineEvent::ItemAppended {
                    task_id: tid_task.clone(),
                    item,
                });
            }
            eng.emit(EngineEvent::notify(
                tid_task,
                "任务运行超时提醒",
                format!("累计运行已达 {elapsed_mins} 分钟（上限 {limit_mins} 分钟），请检查进展"),
                "warn",
            ));
        });
        lock(&self.rt).turn_timeouts.insert(turn_id.to_string(), handle);
    }

    /// 将工具/命令/文件事件喂入当前回合的行为熔断状态机，按需发出收尾纠偏、自动停止或无进展暂停询问。
    fn observe_turn_guard(
        self: &Arc<Self>,
        task_id: &str,
        _session_id: &str,
        turn_id: &str,
        codex_tid: Option<&str>,
        obs: guardrail::ToolObservation,
    ) {
        let actions = {
            let mut rt = lock(&self.rt);
            let Some(guard) = rt.turn_guards.get_mut(turn_id) else {
                return;
            };
            guard.observe(obs)
        };
        for act in actions {
            match act {
                guardrail::GuardrailAction::ReadOnlyWrapUp { tool_calls, limit } => {
                    let can_steer = codex_tid.is_some();
                    let text = if can_steer {
                        format!(
                            "只读分析已调用 {tool_calls} 次工具（达到 {limit} 次收尾线），已向 Agent 发送纠偏要求尽快收敛并输出定位结论（达到上限将自动停止）。"
                        )
                    } else {
                        format!(
                            "只读分析已调用 {tool_calls} 次工具（达到 {limit} 次收尾线），请留意收敛进度（达到硬上限将自动停止并保留已有分析过程）。"
                        )
                    };
                    if let Ok(Some(item)) = lock(&self.store).append_item(
                        turn_id,
                        ItemKind::Notice,
                        None,
                        &json!({
                            "type": "guardrail_notice",
                            "reason": "readonly_wrap_up",
                            "tool_calls": tool_calls,
                            "limit": limit,
                            "text": text,
                        }),
                    ) {
                        self.emit(EngineEvent::ItemAppended {
                            task_id: task_id.to_string(),
                            item,
                        });
                    }
                    self.emit(EngineEvent::notify(
                        task_id.to_string(),
                        "只读分析提醒收尾",
                        format!("已调用 {tool_calls} 次只读工具，建议尽快收敛输出结论"),
                        "info",
                    ));
                    if let Some(tid) = codex_tid {
                        let active_et = lock(&self.rt)
                            .threads
                            .get(tid)
                            .and_then(|t| t.active.as_ref().map(|a| a.0.clone()));
                        if let Some(engine_turn) = active_et {
                            let eng = self.clone();
                            let tid_owned = tid.to_string();
                            let wrap_up = if self.relay_open(task_id) { crate::relay::WRAP_UP_STEER } else { guardrail::READONLY_WRAP_UP_STEER_TEXT };
                            tokio::spawn(async move {
                                if let Ok(server) = eng.server().await {
                                    let _ = server
                                        .request(
                                            "turn/steer",
                                            json!({
                                                "threadId": tid_owned,
                                                "expectedTurnId": engine_turn,
                                                "input": [text_input(wrap_up)],
                                            }),
                                        )
                                        .await;
                                }
                            });
                        }
                    }
                }
                guardrail::GuardrailAction::ReadOnlyHardStop { tool_calls, limit } => {
                    let detail = format!("只读分析已达到 {limit} 次工具调用上限（已调用 {tool_calls} 次）");
                    let next = if self.needs_exec_confirm(task_id) { "，或直接点击「开始执行」" } else { "再继续" };
                    let text = format!(
                        "{detail}，已自动停止并保留已有分析线索。请查看上方过程后补充范围{next}。"
                    );
                    if let Ok(Some(item)) = lock(&self.store).append_item(
                        turn_id,
                        ItemKind::Notice,
                        None,
                        &json!({
                            "type": "guardrail_paused",
                            "reason": "readonly_call_limit",
                            "tool_calls": tool_calls,
                            "limit": limit,
                            "detail": detail,
                            "text": text,
                        }),
                    ) {
                        self.emit(EngineEvent::ItemAppended {
                            task_id: task_id.to_string(),
                            item,
                        });
                    }
                    lock(&self.rt)
                        .guardrail_paused_turns
                        .insert(turn_id.to_string(), ("guardrail_readonly_limit".into(), detail.clone()));
                    self.emit(EngineEvent::notify(
                        task_id.to_string(),
                        "只读分析达上限 · 已停止",
                        detail,
                        "warn",
                    ));
                    let eng = self.clone();
                    let tid_task = task_id.to_string();
                    tokio::spawn(async move {
                        let _ = eng.interrupt(&tid_task).await;
                    });
                }
                guardrail::GuardrailAction::StallPause { kind, detail } => {
                    let text = format!(
                        "检测到可能陷入无进展循环（{}：{}），已暂停执行并等待你的确认：请补充排查思路后继续，或点击停止结束任务。",
                        kind.label(),
                        detail
                    );
                    if let Ok(Some(item)) = lock(&self.store).append_item(
                        turn_id,
                        ItemKind::Notice,
                        None,
                        &json!({
                            "type": "guardrail_paused",
                            "reason": "stall_detected",
                            "kind": kind.as_str(),
                            "detail": detail,
                            "text": text,
                        }),
                    ) {
                        self.emit(EngineEvent::ItemAppended {
                            task_id: task_id.to_string(),
                            item,
                        });
                    }
                    lock(&self.rt)
                        .guardrail_paused_turns
                        .insert(turn_id.to_string(), ("guardrail_stall".into(), detail.clone()));
                    self.emit(EngineEvent::notify(
                        task_id.to_string(),
                        "检测到无进展 · 已暂停询问",
                        detail,
                        "warn",
                    ));
                    let eng = self.clone();
                    let tid_task = task_id.to_string();
                    tokio::spawn(async move {
                        let _ = eng.interrupt(&tid_task).await;
                    });
                }
            }
        }
    }

    fn on_notification(self: &Arc<Self>, method: &str, p: &Value) -> Result<()> {
        if method == "account/rateLimits/updated" {
            self.emit(EngineEvent::QuotaChanged);
            return Ok(());
        }
        let Some(tid) = p.get("threadId").and_then(Value::as_str) else { return Ok(()) };
        let Some((task_id, session_id)) = self.ctx_of(tid) else {
            self.on_qa_notification(tid, method, p);
            return Ok(());
        };
        let engine_turn = p.get("turnId").and_then(Value::as_str).or_else(|| p.pointer("/turn/id").and_then(Value::as_str));
        match method {
            "turn/started" => {
                self.local_turn(tid, engine_turn);
            }
            "item/started" => {
                if let (Some(turn_id), Some(item)) = (self.local_turn(tid, engine_turn), p.get("item")) {
                    self.mark_turn_activity(&turn_id);
                    let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
                    if ty == "commandExecution" {
                        self.start_codex_job(&task_id, &session_id, &turn_id, item);
                    }
                    if !matches!(ty, "userMessage" | "agentMessage" | "reasoning") {
                        self.track_tool(&turn_id, item.get("id").and_then(Value::as_str).unwrap_or_default(), true);
                        self.emit(EngineEvent::ItemLive { task_id, turn_id, item: item.clone() });
                    }
                }
            }
            "item/agentMessage/delta" | "item/reasoning/summaryTextDelta" | "item/commandExecution/outputDelta" => {
                if method == "item/commandExecution/outputDelta"
                    && let (Some(key), Some(delta)) =
                        (p.get("itemId").and_then(Value::as_str), p.get("delta").and_then(Value::as_str))
                {
                    self.jobs.append_output(&session_id, key, delta);
                }
                if let Some(turn_id) = self.local_turn(tid, engine_turn) {
                    self.mark_turn_activity(&turn_id);
                    let kind = match method {
                        "item/agentMessage/delta" => "agent",
                        "item/reasoning/summaryTextDelta" => "reasoning",
                        _ => "command",
                    };
                    self.emit(EngineEvent::Delta {
                        task_id,
                        turn_id,
                        item_id: p.get("itemId").and_then(Value::as_str).unwrap_or("").into(),
                        kind: kind.into(),
                        delta: p.get("delta").and_then(Value::as_str).unwrap_or("").into(),
                    });
                }
            }
            "item/completed" => {
                let (Some(turn_id), Some(item)) = (self.local_turn(tid, engine_turn), p.get("item")) else { return Ok(()) };
                self.mark_turn_activity(&turn_id);
                self.track_tool(&turn_id, item.get("id").and_then(Value::as_str).unwrap_or_default(), false);
                let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
                let kind = match ty {
                    "userMessage" => ItemKind::UserMessage,
                    "agentMessage" => ItemKind::AgentMessage,
                    "reasoning" => {
                        let empty = item.get("summary").and_then(Value::as_array).is_none_or(|a| a.iter().all(|s| s.as_str().is_none_or(str::is_empty)));
                        if empty {
                            return Ok(());
                        }
                        ItemKind::Reasoning
                    }
                    "commandExecution" => ItemKind::Command,
                    "fileChange" => ItemKind::FileChange,
                    "plan" => ItemKind::Todo,
                    "hookPrompt" | "sleep" => return Ok(()),
                    "contextCompaction" => {
                        // L3: 引擎内部压缩后清空已注入知识记录，确保下一轮自动重注 L0 + L1 核心规范与索引
                        if let Some(t) = lock(&self.rt).threads.get_mut(tid) {
                            t.knowledge.clear();
                        }
                        ItemKind::Notice
                    }
                    "enteredReviewMode" | "exitedReviewMode" => ItemKind::Notice,
                    _ => ItemKind::ToolCall,
                };
                let eid = item.get("id").and_then(Value::as_str);
                if let Some(it) = lock(&self.store).append_item(&turn_id, kind, eid, &compact_item(item))? {
                    self.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
                }
                if kind == ItemKind::Command {
                    self.start_codex_job(&task_id, &session_id, &turn_id, item);
                    let code = item.get("exitCode").and_then(Value::as_i64);
                    let ok = item.get("status").and_then(Value::as_str) == Some("completed") && code.unwrap_or(0) == 0;
                    self.jobs.finish_by_key(
                        &session_id,
                        eid.unwrap_or_default(),
                        if ok { JobStatus::Completed } else { JobStatus::Failed },
                        code,
                        item.get("aggregatedOutput").and_then(Value::as_str),
                        item.get("durationMs").and_then(Value::as_i64),
                    );
                    if let Some(cmd) = item.get("command").and_then(Value::as_str) {
                        self.on_kb_local_read(&task_id, &turn_id, cmd);
                    }
                }
                if kind == ItemKind::FileChange {
                    self.emit(EngineEvent::DiffUpdated { task_id: task_id.clone(), turn_id: turn_id.clone() });
                }
                if let Some(obs) = codex_item_observation(kind, item) {
                    self.observe_turn_guard(&task_id, &session_id, &turn_id, Some(tid), obs);
                }
            }
            "thread/tokenUsage/updated" => self.on_usage(&task_id, tid, p)?,
            "turn/plan/updated" => {
                if let Some(turn_id) = self.local_turn(tid, engine_turn) {
                    if let Some(t) = lock(&self.rt).threads.get_mut(tid) {
                        t.plan = Some(p.clone());
                    }
                    self.emit_plan(&task_id, &turn_id, p.clone());
                }
            }
            "turn/diff/updated" => {
                if let Some(turn_id) = self.local_turn(tid, engine_turn) {
                    self.emit(EngineEvent::DiffUpdated { task_id, turn_id });
                }
            }
            "turn/completed" => {
                let Some(turn_id) = self.local_turn(tid, engine_turn) else { return Ok(()) };
                let turn = p.get("turn").cloned().unwrap_or(Value::Null);
                let status = turn.get("status").and_then(Value::as_str).unwrap_or("completed");
                let err = turn.pointer("/error/message").and_then(Value::as_str).map(str::to_string);
                let plan = {
                    let mut rt = lock(&self.rt);
                    rt.threads.get_mut(tid).and_then(|t| {
                        t.active = None;
                        t.pending_turn = None;
                        t.plan.take()
                    })
                };
                if let Some(plan) = plan {
                    let eid = format!("plan:{turn_id}");
                    if let Ok(Some(it)) = lock(&self.store).append_item(&turn_id, ItemKind::Todo, Some(&eid), &json!({"type": "planSnapshot", "plan": plan.get("plan"), "explanation": plan.get("explanation")})) {
                        self.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
                    }
                }
                let forced_stop = lock(&self.rt).interrupt_requested.contains(&task_id);
                let (ts, failure) = if forced_stop {
                    (TurnStatus::Interrupted, None)
                } else {
                    match status {
                        "failed" => (TurnStatus::Failed, Some(("engine_error", err.as_deref().unwrap_or("回合失败")))),
                        "interrupted" => (TurnStatus::Interrupted, None),
                        _ => (TurnStatus::Completed, None),
                    }
                };
                self.finish_turn(&task_id, &session_id, &turn_id, ts, failure)?;
            }
            "thread/status/changed" => {
                if p.pointer("/status/type").and_then(Value::as_str) == Some("systemError") {
                    self.emit(EngineEvent::Notify {
                        task_id,
                        title: "codex 线程异常".into(),
                        body: "引擎报告系统错误，请查看步骤流".into(),
                        level: "error".into(),
                        engine: Some("codex".into()),
                        additions: None,
                        deletions: None,
                    });
                }
            }
            "error" => {
                if let Some(turn_id) = self.local_turn(tid, engine_turn)
                    && let Ok(Some(it)) = lock(&self.store).append_item(&turn_id, ItemKind::Error, None, p)
                {
                    self.emit(EngineEvent::ItemAppended { task_id, item: it });
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn on_qa_notification(&self, tid: &str, method: &str, p: &Value) {
        let engine_turn = p.get("turnId").and_then(Value::as_str).or_else(|| p.pointer("/turn/id").and_then(Value::as_str));
        match method {
            "turn/started" => {
                if let Some(et) = engine_turn
                    && let Some(q) = lock(&self.rt).qa_threads.get_mut(tid)
                {
                    q.engine_turn_id = Some(et.to_string());
                }
            }
            "item/started" => {
                let Some(item) = p.get("item") else { return };
                let ty = item.get("type").and_then(Value::as_str).unwrap_or("");
                if matches!(ty, "userMessage" | "agentMessage" | "reasoning") {
                    return;
                }
                let text = match ty {
                    "commandExecution" => "正在只读查阅项目文件…".to_string(),
                    "mcpToolCall" => {
                        let tool = item.get("tool").and_then(Value::as_str).unwrap_or("工具");
                        format!("正在调用 {tool}…")
                    }
                    "webSearch" => "正在检索资料…".to_string(),
                    _ => "正在分析项目上下文…".to_string(),
                };
                let ev = lock(&self.rt)
                    .qa_threads
                    .get(tid)
                    .map(|q| (q.sink.clone(), KbQaEvent::Status { qa_id: q.qa_id.clone(), text }));
                if let Some((sink, ev)) = ev {
                    sink(ev);
                }
            }
            "item/agentMessage/delta" | "item/reasoning/summaryTextDelta" => {
                let delta = p.get("delta").and_then(Value::as_str).unwrap_or("");
                if delta.is_empty() {
                    return;
                }
                let kind = if method == "item/agentMessage/delta" { "agent" } else { "reasoning" };
                let ev = {
                    let mut rt = lock(&self.rt);
                    rt.qa_threads.get_mut(tid).map(|q| {
                        if kind == "agent" {
                            q.saw_delta = true;
                        }
                        (q.sink.clone(), KbQaEvent::Delta { qa_id: q.qa_id.clone(), kind: kind.into(), delta: delta.into() })
                    })
                };
                if let Some((sink, ev)) = ev {
                    sink(ev);
                }
            }
            "item/completed" => {
                let Some(item) = p.get("item") else { return };
                if item.get("type").and_then(Value::as_str) != Some("agentMessage") {
                    return;
                }
                let text = item.get("text").and_then(Value::as_str).unwrap_or("");
                if text.is_empty() {
                    return;
                }
                let ev = {
                    let mut rt = lock(&self.rt);
                    rt.qa_threads.get_mut(tid).and_then(|q| {
                        if q.saw_delta {
                            return None;
                        }
                        q.saw_delta = true;
                        Some((q.sink.clone(), KbQaEvent::Delta { qa_id: q.qa_id.clone(), kind: "agent".into(), delta: text.into() }))
                    })
                };
                if let Some((sink, ev)) = ev {
                    sink(ev);
                }
            }
            "thread/tokenUsage/updated" => {
                if let (Some(total), Some(last)) = (
                    p.pointer("/tokenUsage/total").map(breakdown),
                    p.pointer("/tokenUsage/last").map(breakdown),
                ) && let Some(q) = lock(&self.rt).qa_threads.get_mut(tid)
                {
                    let base = *q
                        .usage_base
                        .get_or_insert_with(|| std::array::from_fn(|i| (total[i] - last[i]).max(0)));
                    if q.usage.calls == 0 || total != q.last_total {
                        q.usage.calls = q.usage.calls.saturating_add(1);
                        q.last_total = total;
                    }
                    let d: [i64; 5] = std::array::from_fn(|i| (total[i] - base[i]).max(0));
                    q.usage.evidence.cache_read |= p.pointer("/tokenUsage/total/cachedInputTokens").is_some();
                    q.usage.input = d[0];
                    q.usage.cached = d[1];
                    q.usage.output = d[2];
                    q.usage.reasoning = d[3];
                    q.usage.total = d[4];
                }
            }
            "turn/completed" => {
                let Some(q) = lock(&self.rt).qa_threads.remove(tid) else { return };
                let turn = p.get("turn").cloned().unwrap_or(Value::Null);
                let raw_status = turn.get("status").and_then(Value::as_str).unwrap_or("completed");
                let err = turn.pointer("/error/message").and_then(Value::as_str).map(str::to_string);
                let (status, error) = match raw_status {
                    "failed" => ("failed".into(), Some(err.unwrap_or_else(|| "Codex 回合失败".into()))),
                    "interrupted" => ("interrupted".into(), None),
                    _ => ("completed".into(), None),
                };
                let usage = (q.usage.total > 0 || q.usage.calls > 0).then_some(q.usage);
                (q.sink)(KbQaEvent::Done { qa_id: q.qa_id, status, error, usage });
            }
            _ => {}
        }
    }

    fn suggest_alternative_agents(&self, current_agent_id: &str) -> Vec<quota::SuggestedAgent> {
        let now = ids::now_ms();
        let configs = {
            let s = lock(&self.store);
            agents::load_configs(&s)
        };
        let observed = lock(&self.rt).observed_limits.clone();
        let mut healthy = Vec::new();
        let mut fallback = Vec::new();
        for cfg in configs {
            if !cfg.enabled || cfg.id.eq_ignore_ascii_case(current_agent_id) {
                continue;
            }
            let exhausted = observed.get(&cfg.id).is_some_and(|(wins, _)| {
                !wins.is_empty()
                    && wins
                        .iter()
                        .any(|w| w.used_percent >= 99.5 && w.resets_at.is_none_or(|ts| ts > now))
            });
            let item = quota::SuggestedAgent {
                id: cfg.id,
                name: cfg.name,
            };
            if exhausted {
                fallback.push(item);
            } else {
                healthy.push(item);
            }
        }
        healthy.extend(fallback);
        healthy
    }

    fn start_codex_job(&self, task_id: &str, session_id: &str, turn_id: &str, item: &Value) {
        let text = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or_default();
        self.jobs.start(&NewJob {
            task_id,
            session_id,
            turn_id,
            item_key: text("id"),
            kind: "command",
            title: "",
            command: text("command"),
            background: false,
        });
    }

    fn finish_turn(&self, task_id: &str, session_id: &str, turn_id: &str, status: TurnStatus, failure: Option<(&str, &str)>) -> Result<()> {
        let already_settled = lock(&self.store)
            .get_turn(turn_id)
            .map(|t| t.ended_at.is_some())
            .unwrap_or(false);
        let (was_readonly, forced_stop, frozen_at, guardrail_pause, aborted) = {
            let mut rt = lock(&self.rt);
            let ro = rt.readonly_turns.remove(turn_id);
            // 迟到的旧回合结果不得清掉同一任务新回合的终止状态
            let (stopped, frozen) = if already_settled {
                (false, None)
            } else {
                (rt.interrupt_requested.remove(task_id), rt.stopping_since.remove(task_id))
            };
            rt.turn_guards.remove(turn_id);
            rt.turn_last_activity.remove(turn_id);
            rt.open_tools.remove(turn_id);
            if !already_settled {
                rt.live_progress.remove(task_id);
                rt.live_plan.remove(task_id);
                if let Some(h) = rt.prep_watchdogs.remove(task_id) {
                    h.abort();
                }
                if let Some(h) = rt.stop_watchdogs.remove(task_id) {
                    h.abort();
                }
            }
            if let Some(h) = rt.turn_timeouts.remove(turn_id) {
                h.abort();
            }
            if let Some(h) = rt.turn_silent_watchdogs.remove(turn_id) {
                h.abort();
            }
            let paused = rt.guardrail_paused_turns.remove(turn_id);
            let aborted = rt.aborted_turns.remove(turn_id);
            rt.approvals.retain(|_, a| a.turn_id != turn_id);
            (ro, stopped, frozen, paused, aborted)
        };
        if already_settled {
            self.task_exit_notify.notify_waiters();
            return Ok(());
        }
        let (status, failure) = match (&aborted, forced_stop) {
            (Some((k, m)), false) => (TurnStatus::Failed, Some((k.as_str(), m.as_str()))),
            _ => (status, failure),
        };
        if already_settled {
            self.task_exit_notify.notify_waiters();
            return Ok(());
        }
        let effective_status = if guardrail_pause.is_some() || (forced_stop && status != TurnStatus::Failed) {
            TurnStatus::Interrupted
        } else {
            status
        };
        let raw_failure = match (&guardrail_pause, failure) {
            (Some((fk, fm)), _) => Some((fk.as_str(), fm.as_str())),
            (None, f) => f,
        };

        // 识别 Agent 额度耗尽 / 触及用量上限：归类为 quota_exhausted、生成明确切换建议并写入步骤流提示卡
        let mut quota_notice: Option<(quota::QuotaExhaustedInfo, Vec<quota::SuggestedAgent>, String)> = None;
        if effective_status == TurnStatus::Failed
            && let Some((_, fm)) = raw_failure
        {
            let (agent_id, agent_name) = {
                let s = lock(&self.store);
                let eng = s
                    .sessions_of(task_id)
                    .ok()
                    .and_then(|list| list.into_iter().find(|x| x.id == session_id))
                    .map(|x| x.engine)
                    .unwrap_or_else(|| DEFAULT_ENGINE.to_string());
                let name = agents::resolve_config(&s, &eng)
                    .map(|c| c.name)
                    .unwrap_or_else(|| eng.clone());
                (eng, name)
            };
            if let Some(qinfo) = quota::detect_quota_exhaustion(&agent_id, &agent_name, fm) {
                let suggested = self.suggest_alternative_agents(&agent_id);
                let readable_msg = if suggested.is_empty() {
                    format!(
                        "{}，建议在「设置 → Agent」启用其他 Agent 或更换模型后继续",
                        qinfo.headline
                    )
                } else {
                    let names: Vec<&str> = suggested.iter().take(3).map(|a| a.name.as_str()).collect();
                    format!(
                        "{}，建议切换为 {} 继续（工作区与上下文保持不变）",
                        qinfo.headline,
                        names.join(" / ")
                    )
                };
                quota_notice = Some((qinfo, suggested, readable_msg));
            }
        }

        let effective_failure = match (&quota_notice, raw_failure) {
            (Some((_, _, msg)), _) => Some(("quota_exhausted", msg.as_str())),
            (None, f) => f,
        };

        if let Some((ref qinfo, ref suggested, ref readable_msg)) = quota_notice {
            let payload = json!({
                "type": "quota_exhausted",
                "agent": qinfo.current_agent,
                "agentName": qinfo.current_agent_name,
                "headline": qinfo.headline,
                "detail": qinfo.detail,
                "message": readable_msg,
                "resetHint": qinfo.reset_hint,
                "rawError": qinfo.raw_error,
                "suggestedAgents": suggested,
            });
            if let Ok(Some(item)) = lock(&self.store).append_item(turn_id, ItemKind::Notice, None, &payload) {
                self.emit(EngineEvent::ItemAppended {
                    task_id: task_id.into(),
                    item,
                });
            }
            self.emit(EngineEvent::QuotaChanged);
        }

        // codex 的命令可以比回合活得久，结束通知会晚到；其他引擎的前台命令随回合结束
        let is_codex = lock(&self.rt).threads.values().any(|t| t.session_id == session_id);
        self.jobs.settle_turn(session_id, turn_id, is_codex && effective_status == TurnStatus::Completed);
        let ended_override = (effective_status == TurnStatus::Interrupted).then_some(frozen_at).flatten();
        let settled = lock(&self.store).settle_turn_at(turn_id, effective_status, effective_failure, ended_override)?;
        let Some(turn) = settled else {
            // 其他路径已先结算，状态与事件都以先到者为准
            self.task_exit_notify.notify_waiters();
            return Ok(());
        };
        let session = lock(&self.store).set_session_status(session_id, SessionStatus::Idle)?;
        let awaiting_exec = was_readonly && self.needs_exec_confirm(task_id);
        let task_status = match effective_status {
            TurnStatus::Failed => TaskStatus::Attention,
            TurnStatus::Interrupted if guardrail_pause.is_some() => TaskStatus::Attention,
            TurnStatus::Interrupted => TaskStatus::Stopped,
            TurnStatus::Completed if awaiting_exec || self.relay_open(task_id) => TaskStatus::Attention,
            _ => TaskStatus::Done,
        };
        // 开了核验的任务：执行结束不等于完成，由核验给出结论
        let acceptance = self.acceptance_turn_settled(task_id, effective_status, was_readonly);
        // 普通模式提前收尾 / 未闭环检测：未达清单要求时不报「已完成」，置待处理并提示未闭环
        let normal_unclosed = if effective_status == TurnStatus::Completed
            && !was_readonly
            && acceptance.is_none()
            && !awaiting_exec
            && !self.relay_open(task_id)
        {
            let (turn_items, drift_report) = {
                let s = lock(&self.store);
                let items = s
                    .task_detail(task_id)
                    .ok()
                    .map(|d| d.items.into_iter().filter(|i| i.turn_id == turn_id).collect::<Vec<_>>())
                    .unwrap_or_default();
                let drift = s
                    .get_task_requirement(task_id)
                    .ok()
                    .flatten()
                    .and_then(|_| s.latest_drift_report(task_id).ok().flatten());
                (items, drift)
            };
            let ws_root_and_base = if matches!(session.workspace_mode, WorkspaceMode::Worktree | WorkspaceMode::InPlace)
                && let (Some(cwd), Some(base)) = (session.cwd.as_deref(), session.base_commit.as_deref())
                && Path::new(cwd).is_dir()
            {
                let target = git::default_target_branch(Path::new(cwd));
                Some((PathBuf::from(cwd), base.to_string(), target))
            } else {
                None
            };
            let ws_ref = ws_root_and_base
                .as_ref()
                .map(|(p, b, t)| (p.as_path(), b.as_str(), t.as_deref()));
            let rep = crate::premature_wrapup::inspect_normal_turn(
                &turn_items,
                &turn.prompt,
                ws_ref,
                drift_report.as_ref(),
            );
            rep.reasons
        } else {
            Vec::new()
        };
        if !normal_unclosed.is_empty() {
            let summary = normal_unclosed.join("；");
            let payload = json!({
                "type": "unclosed_checklist",
                "mode": "normal",
                "reasons": normal_unclosed,
                "text": format!("检测到任务未闭环（疑似提前收尾）：{summary}。请继续追问补齐，或开启「核验」模式逐条验收。"),
            });
            if let Ok(Some(item)) = lock(&self.store).append_item(turn_id, ItemKind::Notice, None, &payload) {
                self.emit(EngineEvent::ItemAppended { task_id: task_id.into(), item });
            }
        }
        let task_status = match &acceptance {
            Some(a) if effective_status == TurnStatus::Completed => a.status,
            None if effective_status == TurnStatus::Completed && !normal_unclosed.is_empty() => TaskStatus::Attention,
            _ => task_status,
        };
        let verifying = acceptance.as_ref().is_some_and(|a| a.verifying);
        if matches!(effective_status, TurnStatus::Completed | TurnStatus::Interrupted) {
            self.fork_context_delivered(task_id);
        }
        let task = lock(&self.store).set_task_status(task_id, task_status)?;
        if effective_status == TurnStatus::Completed
            && !was_readonly
            && matches!(session.workspace_mode, WorkspaceMode::Worktree | WorkspaceMode::InPlace)
            && let Some(cwd) = session.cwd.as_deref()
        {
            let custom_ends = task.project_id.as_deref().and_then(|pid| {
                let key = format!("project_history_ends:{pid}");
                let raw = lock(&self.store).meta_get(&key).ok().flatten()?;
                let parsed: Vec<history::HistoryEnd> = serde_json::from_str(&raw).ok()?;
                (!parsed.is_empty()).then_some(parsed)
            });
            if let Ok(advice) = commit_flow::inspect_workspace_split(Path::new(cwd), custom_ends.as_deref())
                && advice.should_split
            {
                let text = advice.reason.clone().unwrap_or_else(|| {
                    format!(
                        "工作区未提交改动涉及 {} 个模块、共 {} 个文件，建议拆分提交（仅提示，不阻断）。",
                        advice.module_count, advice.file_count
                    )
                });
                let payload = json!({
                    "type": "commit_split_hint",
                    "cross_module": advice.cross_module,
                    "over_file_threshold": advice.over_file_threshold,
                    "file_count": advice.file_count,
                    "file_threshold": advice.file_threshold,
                    "module_count": advice.module_count,
                    "modules": advice.modules,
                    "text": text,
                });
                if let Ok(Some(item)) = lock(&self.store).append_item(turn_id, ItemKind::Notice, None, &payload) {
                    self.emit(EngineEvent::ItemAppended { task_id: task_id.into(), item });
                }
            }
        }
        let diff_totals = if matches!(session.workspace_mode, WorkspaceMode::Worktree | WorkspaceMode::InPlace)
            && let (Some(cwd), Some(base)) = (session.cwd.as_deref(), session.base_commit.as_deref())
            && Path::new(cwd).is_dir()
        {
            git::diff_line_totals(
                Path::new(cwd),
                base,
                session.branch.as_deref(),
                session.workspace_mode == WorkspaceMode::InPlace,
            )
            .ok()
        } else {
            None
        };
        if let Some(totals) = diff_totals {
            let _ = lock(&self.store).save_task_diff_totals(task_id, totals);
        }
        let session_engine = session.engine.clone();
        // 反向派活回合结束自动投递富上下文 SessionNews（免轮询，带摘要/分支/Diff/改动文件）
        // 核验中的任务等结论出来再发
        if !verifying {
            self.enqueue_bot_turn_news(
                task_id,
                turn_id,
                &session,
                &task,
                effective_status,
                effective_failure,
                &normal_unclosed,
            );
        }
        // 先拍棒后快照再放行后续操作，快照里不会混进别的改动
        let relay = self.relay_turn_settled(task_id, Some(turn_id), effective_status, effective_failure);
        // 接力会自己往下走：任务仍算进行中，不逐棒打扰
        let moving = self.relay_moving(task_id);
        let task = if moving { lock(&self.store).set_task_status(task_id, TaskStatus::Active)? } else { task };
        self.task_exit_notify.notify_waiters();
        self.emit(EngineEvent::TurnUpdated { task_id: task_id.into(), turn: turn.clone() });
        self.emit(EngineEvent::SessionUpdated { task_id: task_id.into(), session });
        let (title, level) = match effective_status {
            TurnStatus::Completed if awaiting_exec => ("分析完成 · 待确认执行", "info"),
            TurnStatus::Completed if !normal_unclosed.is_empty() => ("未闭环 · 检测到提前收尾", "warn"),
            TurnStatus::Completed => ("已完成", "success"),
            TurnStatus::Failed if quota_notice.is_some() => ("Agent 额度已耗尽 · 建议切换", "warn"),
            TurnStatus::Failed => ("任务失败", "error"),
            TurnStatus::Interrupted if guardrail_pause.is_some() => ("已暂停 · 等待你确认", "warn"),
            _ => ("任务已停止", "info"),
        };
        let body = match effective_failure {
            Some((_, m)) => format!("{}：{}", task.title, m),
            None if !normal_unclosed.is_empty() => format!("{}：{}", task.title, normal_unclosed[0]),
            None => task.title.clone(),
        };
        self.emit(EngineEvent::TaskUpdated { task });
        let (title, level) = match &acceptance {
            Some(a) if effective_status == TurnStatus::Completed => (a.title.clone(), "info"),
            _ => relay.unwrap_or_else(|| (title.into(), level)),
        };
        if verifying {
            if let Err(e) = self.acceptance_begin(task_id, Some(turn_id), false) {
                self.acceptance_stop(task_id);
                eprintln!("核验未能启动：{e}");
            }
            return Ok(());
        }
        if !self.race_lane_settled(task_id) && guardrail_pause.is_none() && !moving {
            self.emit(EngineEvent::Notify {
                task_id: task_id.into(),
                title,
                body,
                level: level.into(),
                engine: Some(session_engine),
                additions: diff_totals.map(|d| d.additions),
                deletions: diff_totals.map(|d| d.deletions),
            });
        }
        Ok(())
    }

    async fn on_server_request(&self, id: Value, method: &str, params: Value) {
        let tid = params.get("threadId").and_then(Value::as_str).unwrap_or("").to_string();
        let ctx = self.ctx_of(&tid);
        let turn_id = self.local_turn(&tid, params.get("turnId").and_then(Value::as_str));
        let supported = matches!(method, "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" | "item/permissions/requestApproval");
        let (Some((task_id, session_id)), Some(turn_id), true) = (ctx, turn_id, supported) else {
            // 不支持的反向请求：拒绝，避免引擎挂起
            if let Some(s) = self.server.lock().await.clone() {
                let _ = s.respond_error(id, -32601, "DevPulse 暂不支持该交互").await;
            }
            return;
        };
        let project_id_for_hook = lock(&self.store)
            .get_task(&task_id)
            .ok()
            .and_then(|t| if t.scratch { None } else { t.project_id });
        let (hook_decision, hook_notices) = self
            .plugins
            .run_on_approval_request_hooks(
                project_id_for_hook.as_deref(),
                &task_id,
                method,
                &params,
                None,
            )
            .await;
        for note in hook_notices {
            if let Ok(Some(it)) = lock(&self.store).append_item(
                &turn_id,
                ItemKind::Notice,
                None,
                &json!({"type": "notice", "text": note}),
            ) {
                self.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
            }
        }
        let mut force_human_by_plugin = false;
        let mut force_human_reason: Option<String> = None;
        match hook_decision {
            crate::plugins::protocol::ApprovalTightenDecision::Deny { plugin, reason } => {
                if let Some(s) = self.server.lock().await.clone() {
                    let decline = if method == "item/permissions/requestApproval" {
                        json!({"permissions": {}})
                    } else {
                        json!({"decision": "decline"})
                    };
                    let _ = s.respond(id, decline).await;
                }
                if let Ok(Some(it)) = lock(&self.store).append_item(
                    &turn_id,
                    ItemKind::Notice,
                    None,
                    &json!({"type": "notice", "text": format!("插件「{plugin}」已拦截审批请求：{reason}")}),
                ) {
                    self.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
                }
                return;
            }
            crate::plugins::protocol::ApprovalTightenDecision::ForceHuman { reason, .. } => {
                force_human_by_plugin = true;
                force_human_reason = Some(reason);
            }
            crate::plugins::protocol::ApprovalTightenDecision::Pass => {}
        }
        let is_read_only = lock(&self.rt).readonly_turns.contains(&turn_id);
        let (bot_id_opt, assessment) = self.assess_task_approval(
            &task_id,
            method,
            &params,
            force_human_by_plugin,
            force_human_reason.as_deref(),
        );
        let is_bot_task = bot_id_opt.is_some();
        if let Some(auto_dec) = self.decide_auto_approval(
            &task_id,
            &session_id,
            is_read_only,
            force_human_by_plugin,
            is_bot_task,
            &assessment,
        ) {
            if let Some(s) = self.server.lock().await.clone() {
                let result = if method == "item/permissions/requestApproval" {
                    permissions_response(&params, auto_dec)
                } else {
                    json!({"decision": auto_dec})
                };
                let _ = s.respond(id, result).await;
            }
            return;
        }
        let can_bot_approve = is_bot_task && assessment.can_bot_approve();
        let approval_id = ids::new_id();
        lock(&self.rt).approvals.insert(
            approval_id.clone(),
            PendingApproval {
                rpc_id: id,
                method: method.into(),
                params: params.clone(),
                task_id: task_id.clone(),
                session_id: session_id.clone(),
                turn_id: turn_id.clone(),
                backend: ApprovalBackend::Codex,
                dangerous: assessment.dangerous,
                danger_reason: assessment.danger_reason.clone(),
                desktop_only: assessment.desktop_only,
                force_human_by_plugin,
                bot_managed: is_bot_task,
            },
        );
        let payload = json!({
            "type": "approvalRequest",
            "approvalId": approval_id,
            "method": method,
            "botManaged": is_bot_task,
            "canBotApprove": can_bot_approve,
            "approvalLocation": if can_bot_approve { "desktop_or_bot" } else { "desktop_only" },
            "dangerous": assessment.dangerous,
            "dangerReason": assessment.danger_reason,
            "params": params,
        });
        if let Ok(Some(it)) = lock(&self.store).append_item(&turn_id, ItemKind::ApprovalRequest, None, &payload) {
            self.emit(EngineEvent::ItemAppended { task_id: task_id.clone(), item: it });
        }
        if let Ok(s) = lock(&self.store).set_session_status(&session_id, SessionStatus::WaitingInput) {
            self.emit(EngineEvent::SessionUpdated { task_id: task_id.clone(), session: s });
        }
        if !can_bot_approve {
            let _ = lock(&self.store).set_task_status(&task_id, TaskStatus::Attention);
        }
        self.emit_task(&task_id);
        let cmd_str = params.get("command").and_then(Value::as_str).unwrap_or("");
        let what = if method.contains("commandExecution") {
            format!("请求执行命令：{cmd_str}")
        } else if method.contains("fileChange") {
            "请求修改文件".to_string()
        } else {
            "请求额外权限".to_string()
        };
        if !can_bot_approve {
            let (ntitle, nbody) = if assessment.dangerous {
                let why = assessment.danger_reason.as_deref().unwrap_or("危险操作");
                ("危险操作需桌面确认".into(), format!("{what}（{why}）"))
            } else {
                ("等待你的审批".into(), what.clone())
            };
            self.emit(EngineEvent::Notify {
                task_id: task_id.clone(),
                title: ntitle,
                body: nbody,
                level: "warn".into(),
                engine: Some("codex".into()),
                additions: None,
                deletions: None,
            });
        }
        self.notify_bot_approval_needed(&task_id, &turn_id, &approval_id, cmd_str, &what, "codex", &assessment);
    }

    /// 反向派活任务触发审批时，即时向关联私人 Bot 投递 `news.approval_needed`（附带 `approval_id`、风险标记与审批归属）。
    #[allow(clippy::too_many_arguments)]
    fn notify_bot_approval_needed(
        &self,
        task_id: &str,
        turn_id: &str,
        approval_id: &str,
        command: &str,
        summary: &str,
        tool_category: &str,
        assessment: &crate::approval_policy::ApprovalAssessment,
    ) {
        let s = lock(&self.store);
        let Ok(Some(bot_id)) = s.bot_remote(task_id) else {
            return;
        };
        let device_id = s.device_id().to_string();
        let device_slug = s.device_slug();
        let body = json!({
            "kind": "approval_needed",
            "task_id": task_id,
            "handle": devpulse_core::bot::format_task_handle(&device_id, task_id),
            "turn_id": turn_id,
            "approval_id": approval_id,
            "device_id": device_id,
            "device_slug": device_slug,
            "tool_category": tool_category,
            "command": command,
            "summary": summary,
            "dangerous": assessment.dangerous,
            "danger_reason": assessment.danger_reason,
            "can_bot_approve": assessment.can_bot_approve(),
            "approval_location": assessment.approval_location(),
        });
        if s.bot_enqueue_news(&bot_id, task_id, turn_id, "news.approval_needed", &body).is_ok() {
            crate::bot_gateway::notify_inbox();
        }
    }

    /// 反向派活回合收敛后自动投递富上下文 `SessionNews`（`news.turn_done` / `news.turn_failed` / `news.turn_interrupted`）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn enqueue_bot_turn_news(
        &self,
        task_id: &str,
        turn_id: &str,
        session: &Session,
        task: &Task,
        status: TurnStatus,
        failure: Option<(&str, &str)>,
        unclosed_reasons: &[String],
    ) {
        let bot_id = {
            let s = lock(&self.store);
            match s.bot_remote(task_id) {
                Ok(Some(b)) => b,
                _ => return,
            }
        };
        let acceptance = self.acceptance_for_bot(task_id);
        let acceptance_unclosed = acceptance
            .as_ref()
            .is_some_and(|a| a["state"].as_str() == Some("gap"));
        let is_unclosed = acceptance_unclosed || !unclosed_reasons.is_empty();
        let stat = self.diff_stat(task_id).unwrap_or_default();
        let additions: i64 = stat.iter().map(|i| i.additions).sum();
        let deletions: i64 = stat.iter().map(|i| i.deletions).sum();
        let changed_files: Vec<String> = stat.iter().take(15).map(|i| i.path.clone()).collect();
        let s = lock(&self.store);
        let device_id = s.device_id().to_string();
        let device_slug = s.device_slug();
        let project_name = task
            .project_id
            .as_deref()
            .and_then(|pid| s.get_project(pid).ok())
            .map(|p| p.project.name)
            .unwrap_or_default();
        let last_text = s
            .task_detail(task_id)
            .ok()
            .and_then(|d| {
                d.items
                    .into_iter()
                    .rev()
                    .find(|it| it.turn_id == turn_id && it.kind == ItemKind::AgentMessage)
                    .and_then(|it| it.payload["text"].as_str().map(str::to_owned))
            })
            .unwrap_or_default();
        // 结论与缺口写在最前面：Agent 自己说的「全部完成」不能当成结果
        let last_text = match &acceptance {
            Some(a) => {
                let gaps: Vec<&str> = a["gaps"].as_array().into_iter().flatten().filter_map(|g| g["text"].as_str()).collect();
                let head = a["headline"].as_str().unwrap_or_default();
                let head = if gaps.is_empty() { head.to_string() } else { format!("{head}：{}", gaps.join("；")) };
                format!("【{head}】\n{last_text}")
            }
            None if !unclosed_reasons.is_empty() => {
                format!("【未闭环 · 疑似提前收尾：{}】\n{last_text}", unclosed_reasons.join("；"))
            }
            None => last_text,
        };
        let truncated = last_text.chars().count() > 2000;
        let excerpt: String = last_text.chars().take(2000).collect();
        let (news_kind, short_kind) = match status {
            TurnStatus::Completed => ("news.turn_done", "turn_done"),
            TurnStatus::Failed => ("news.turn_failed", "turn_failed"),
            _ => ("news.turn_interrupted", "turn_interrupted"),
        };
        let mut body = json!({
            "kind": short_kind,
            "task_id": task_id,
            "handle": devpulse_core::bot::format_task_handle(&device_id, task_id),
            "turn_id": turn_id,
            "device_id": device_id,
            "device_slug": device_slug,
            "project_id": task.project_id,
            "project_name": project_name,
            "agent": session.engine,
            "title": task.title,
            "branch": session.branch,
            "completed": status == TurnStatus::Completed && !is_unclosed,
            "unclosed": is_unclosed,
            "premature_wrap_up": is_unclosed,
            "result_excerpt": excerpt,
            "result_truncated": truncated,
            "diff_stat": {
                "files": stat.len(),
                "additions": additions,
                "deletions": deletions,
            },
            "changed_files": changed_files,
            "failure": failure.map(|(k, m)| json!({"code": k, "message": m})),
        });
        if !unclosed_reasons.is_empty() {
            body["unclosed_reasons"] = json!(unclosed_reasons);
        }
        if let Some(a) = acceptance {
            body["acceptance"] = a;
        }
        if s.bot_enqueue_news(&bot_id, task_id, turn_id, news_kind, &body).is_ok() {
            crate::bot_gateway::notify_inbox();
        }
    }

    /// 辅助调用的用量记入台账；失败只留日志。
    pub fn record_aux_usage(&self, u: &AuxUsage) {
        if let Err(e) = lock(&self.store).record_aux_usage(u) {
            eprintln!("用量台账写入失败：{e}");
        }
    }

    /// 在共享 `codex app-server` 上启动一次只读、临时的知识库问答回合，通过 `emit` 推送流式事件。
    pub async fn start_kb_qa(
        self: &Arc<Self>,
        qa_id: String,
        cwd: &Path,
        system_prompt: &str,
        user_prompt: &str,
        model: Option<String>,
        effort: Option<String>,
        emit: QaEmit,
    ) -> Result<String> {
        self.start_readonly_qa(qa_id, cwd, system_prompt, user_prompt, model, effort, None, emit).await
    }

    /// 在共享 app-server 上开一条临时只读线程。`config` 为该线程的 Codex 配置覆盖（如停用外部 MCP）。
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn start_readonly_qa(
        self: &Arc<Self>,
        qa_id: String,
        cwd: &Path,
        system_prompt: &str,
        user_prompt: &str,
        model: Option<String>,
        effort: Option<String>,
        config: Option<Value>,
        emit: QaEmit,
    ) -> Result<String> {
        let server = self.server().await?;
        let mut start_params = json!({
            "cwd": cwd.to_string_lossy(),
            "approvalPolicy": "never",
            "sandbox": "read-only",
            "developerInstructions": system_prompt,
            "serviceName": "devpulse-kb-qa",
            "ephemeral": true,
        });
        if let Some(ref m) = model {
            start_params["model"] = json!(m);
        }
        if let Some(c) = config {
            start_params["config"] = c;
        }
        let resp = server.request("thread/start", start_params).await?;
        let tid = resp
            .pointer("/thread/id")
            .and_then(Value::as_str)
            .ok_or_else(|| EngineError::Invalid("codex thread/start 未返回线程 ID".into()))?
            .to_string();
        let reported = |key: &str| resp.get(key).and_then(Value::as_str).map(str::to_string);
        let used = (model.clone().or_else(|| reported("model")), effort.clone().or_else(|| reported("reasoningEffort")));
        lock(&self.rt).qa_models.insert(tid.clone(), used.clone());

        lock(&self.rt).qa_threads.insert(
            tid.clone(),
            QaThread {
                qa_id: qa_id.clone(),
                engine_turn_id: None,
                saw_delta: false,
                sink: emit,
                usage_base: None,
                last_total: [0; 5],
                usage: QaUsage {
                    model: used.0,
                    effort: used.1,
                    evidence: UsageEvidence { calls_exact: true, ..Default::default() },
                    ..Default::default()
                },
            },
        );

        let mut turn_params = json!({
            "threadId": tid,
            "input": [text_input(user_prompt)],
        });
        if let Some(m) = model {
            turn_params["model"] = json!(m);
        }
        if let Some(e) = effort {
            turn_params["effort"] = json!(e);
        }
        match server.request("turn/start", turn_params).await {
            Ok(r) => {
                if let Some(eid) = r.pointer("/turn/id").and_then(Value::as_str)
                    && let Some(q) = lock(&self.rt).qa_threads.get_mut(&tid)
                {
                    q.engine_turn_id = Some(eid.to_string());
                }
                Ok(tid)
            }
            Err(e) => {
                lock(&self.rt).qa_threads.remove(&tid);
                Err(e.into())
            }
        }
    }

    /// 在既有只读 Codex 知识库问答线程上发起同话题追问（INJ-04：复用 threadId，免重发附文与历史）。
    pub async fn continue_kb_qa(
        self: &Arc<Self>,
        qa_id: String,
        thread_id: &str,
        followup_prompt: &str,
        model: Option<String>,
        effort: Option<String>,
        emit: QaEmit,
    ) -> Result<String> {
        let server = self.server().await?;
        let tid = thread_id.to_string();
        let known = lock(&self.rt).qa_models.get(&tid).cloned().unwrap_or_default();
        let used = (model.clone().or(known.0), effort.clone().or(known.1));
        lock(&self.rt).qa_threads.insert(
            tid.clone(),
            QaThread {
                qa_id: qa_id.clone(),
                engine_turn_id: None,
                saw_delta: false,
                sink: emit,
                usage_base: None,
                last_total: [0; 5],
                usage: QaUsage {
                    model: used.0,
                    effort: used.1,
                    evidence: UsageEvidence { calls_exact: true, ..Default::default() },
                    ..Default::default()
                },
            },
        );
        let mut turn_params = json!({
            "threadId": tid,
            "input": [text_input(followup_prompt)],
        });
        if let Some(m) = model {
            turn_params["model"] = json!(m);
        }
        if let Some(e) = effort {
            turn_params["effort"] = json!(e);
        }
        match server.request("turn/start", turn_params).await {
            Ok(r) => {
                if let Some(eid) = r.pointer("/turn/id").and_then(Value::as_str)
                    && let Some(q) = lock(&self.rt).qa_threads.get_mut(&tid)
                {
                    q.engine_turn_id = Some(eid.to_string());
                }
                Ok(tid)
            }
            Err(e) => {
                lock(&self.rt).qa_threads.remove(&tid);
                Err(e.into())
            }
        }
    }

    /// 停止运行中的 Codex 知识库问答回合。
    pub async fn stop_kb_qa(self: &Arc<Self>, thread_id: &str) -> Result<()> {
        let removed = lock(&self.rt).qa_threads.remove(thread_id);
        let Some(qa) = removed else { return Ok(()) };
        if let Some(turn_id) = qa.engine_turn_id {
            let server = self.server().await?;
            let _ = server.request("turn/interrupt", json!({"threadId": thread_id, "turnId": turn_id})).await;
        }
        let usage = (qa.usage.total > 0 || qa.usage.calls > 0).then_some(qa.usage);
        (qa.sink)(KbQaEvent::Done { qa_id: qa.qa_id, status: "interrupted".into(), error: None, usage });
        Ok(())
    }

    /// 活跃中的审批 id 集合（前端据此判断审批卡是否仍可操作）。
    pub fn pending_approvals(&self) -> Vec<String> {
        lock(&self.rt).approvals.keys().cloned().collect()
    }
}

/// 按 Agent 分级与本地/叠加层情况决定是否挂载 `devpulse_kb` 回环 MCP（INJ-03）。
/// - Tier-A 本地纯仓（无 `@team/@hub/@feishu/@apifox` 叠加层且非胶囊接力）：默认**不挂载**，直省 ~750 非缓存 tok；
/// - Tier-A 有远端叠加层或胶囊接力（需要 `read_incremental_diff`）：挂载；
/// - Tier-B 弱探索：始终挂载；
/// - Tier-C 免仓库（`has_local_root == false`）：只要有共享叠加层即强制挂载。
pub fn should_mount_kb_mcp(
    tier: agents::ExplorerTier,
    has_local_root: bool,
    has_remote_overlays: bool,
    is_capsule_relay: bool,
) -> bool {
    if !has_local_root {
        return has_remote_overlays;
    }
    match tier {
        agents::ExplorerTier::NativeExplorer => has_remote_overlays || is_capsule_relay,
        agents::ExplorerTier::GuidedExplorer => true,
        agents::ExplorerTier::RepoFree => has_remote_overlays,
    }
}

fn is_capsule_relay_task(task: &Task) -> bool {
    task.title.trim_start().starts_with("#H-")
}

fn prep_base_key(task_id: &str) -> String {
    format!("prep_base_ref:{task_id}")
}

fn text_for_fail_turn(store: &Store, task_id: &str) -> String {
    store
        .get_task(task_id)
        .map(|t| t.title)
        .unwrap_or_default()
}

static LOCAL_KB_PATH_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r#"(?:^|[\s"'`(=])((?:[A-Za-z]:)?(?:[\\/][^"'`\s()]+)*?[\\/]?|(?:[A-Za-z0-9_.-]+/)*)((?:docs|\.ai)/[A-Za-z0-9_./-]+\.md)\b"#).unwrap()
});

/// 从 Shell 命令或 Claude/ACP `read_file` 工具参数中提取直读的知识库相对路径（兼容绝对路径与子项目路径）。
pub fn extract_local_kb_paths(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for cap in LOCAL_KB_PATH_RE.captures_iter(text) {
        let Some(tail) = cap.get(2) else { continue };
        let prefix_raw = cap.get(1).map(|m| m.as_str()).unwrap_or("").replace('\\', "/");
        let tail_str = tail.as_str().replace('\\', "/");
        let candidate = if prefix_raw.is_empty() || prefix_raw == "./" {
            tail_str
        } else if prefix_raw.starts_with('/') || prefix_raw.contains(':') {
            // 绝对路径（如 /Users/.../repo/apps/web/.ai/AGENT_RULES.md 或 /Users/.../repo/docs/a.md）：
            // 若紧邻 .ai/docs 的前两级像子项目目录（apps/xxx、packages/xxx、services/xxx 等）则保留子项目作用域，否则回退为 docs/... 或 .ai/...
            let segs: Vec<&str> = prefix_raw.split('/').filter(|s| !s.is_empty()).collect();
            let subproj = if segs.len() >= 2
                && matches!(
                    segs[segs.len() - 2],
                    "apps" | "packages" | "services" | "crates" | "clients" | "frontend" | "backend" | "code"
                )
            {
                Some(format!("{}/{}/", segs[segs.len() - 2], segs[segs.len() - 1]))
            } else {
                None
            };
            match subproj {
                Some(sp) => format!("{sp}{tail_str}"),
                None => tail_str,
            }
        } else {
            let p = prefix_raw.trim_start_matches("./");
            format!("{p}{tail_str}")
        };
        if !out.iter().any(|p| p == &candidate) {
            out.push(candidate);
        }
    }
    out
}

/// 权限审批回包：允许时授予所请求的权限档（去掉空项），`acceptForSession` 作用域为会话；拒绝/取消不授予任何权限。
fn permissions_response(params: &Value, decision: &str) -> Value {
    let granted = match decision {
        "accept" | "acceptForSession" => {
            let mut g = serde_json::Map::new();
            if let Some(req) = params.get("permissions").and_then(Value::as_object) {
                for (k, v) in req {
                    if !v.is_null() {
                        g.insert(k.clone(), v.clone());
                    }
                }
            }
            Value::Object(g)
        }
        _ => json!({}),
    };
    let scope = if decision == "acceptForSession" { "session" } else { "turn" };
    json!({"permissions": granted, "scope": scope})
}

fn text_input(text: &str) -> Value {
    json!({"type": "text", "text": text, "text_elements": []})
}

/// P1 统一用户消息组装顺序（Codex 多块 `input`）：
/// 项目静态前缀 → 动态索引 → 阶段锚点（规则仲裁 + 阶段说明）→ 附件 → 用户正文 → 提交署名提示（尾部）。
pub fn assemble_codex_user_inputs(
    static_kb_prefix: Option<&str>,
    dynamic_kb_context: Option<&str>,
    arbitration_anchor: Option<&str>,
    phase_prompt: Option<&str>,
    files: &[attach::Attachment],
    user_text: &str,
    coauthor_tail: Option<&str>,
) -> Vec<Value> {
    let mut inputs = Vec::new();
    if let Some(p) = static_kb_prefix.map(str::trim).filter(|s| !s.is_empty()) {
        inputs.push(text_input(p));
    }
    if let Some(d) = dynamic_kb_context.map(str::trim).filter(|s| !s.is_empty()) {
        inputs.push(text_input(d));
    }
    if let Some(a) = arbitration_anchor.map(str::trim).filter(|s| !s.is_empty()) {
        inputs.push(text_input(a));
    }
    if let Some(ph) = phase_prompt.map(str::trim).filter(|s| !s.is_empty()) {
        inputs.push(text_input(ph));
    }
    inputs.extend(attach::inputs(files));
    inputs.push(text_input(user_text));
    if let Some(co) = coauthor_tail.map(str::trim).filter(|s| !s.is_empty()) {
        inputs.push(text_input(co));
    }
    inputs
}

/// P1 统一用户消息组装顺序（ACP / Stream CLI 单文本）：
/// （ACP 首轮稳定系统指令）→ 项目静态前缀 → 动态索引 → 阶段锚点（规则仲裁 + 阶段说明）→ 附件 → 用户正文 → 提交署名提示（尾部）。
#[allow(clippy::too_many_arguments)]
pub fn assemble_text_user_prompt(
    initial_system_instructions: Option<&str>,
    static_kb_prefix: Option<&str>,
    dynamic_kb_context: Option<&str>,
    arbitration_anchor: Option<&str>,
    phase_prompt: Option<&str>,
    files: &[attach::Attachment],
    user_text: &str,
    coauthor_tail: Option<&str>,
) -> String {
    let mut sections: Vec<String> = Vec::new();
    if let Some(p) = static_kb_prefix.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(p.to_string());
    }
    if let Some(d) = dynamic_kb_context.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(d.to_string());
    }
    if let Some(a) = arbitration_anchor.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(a.to_string());
    }
    if let Some(ph) = phase_prompt.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(ph.to_string());
    }
    if !files.is_empty() {
        let file_note = files
            .iter()
            .map(|f| format!("- {} ({})", f.name, f.path))
            .collect::<Vec<_>>()
            .join("\n");
        sections.push(format!("附带文件：\n{file_note}"));
    }
    sections.push(user_text.to_string());
    if let Some(co) = coauthor_tail.map(str::trim).filter(|s| !s.is_empty()) {
        sections.push(co.to_string());
    }
    let body = sections.join("\n\n");
    if let Some(sys) = initial_system_instructions.map(str::trim).filter(|s| !s.is_empty()) {
        format!("{sys}\n\n---\n\n{body}")
    } else {
        body
    }
}

/// [输入, 缓存命中, 输出, 推理, 合计]
fn breakdown(v: &Value) -> [i64; 5] {
    ["inputTokens", "cachedInputTokens", "outputTokens", "reasoningOutputTokens", "totalTokens"].map(|k| v.get(k).and_then(Value::as_i64).unwrap_or(0))
}

/// 去掉体积大且前端用不到的字段（命令输出截断到 64KB；附带的知识库正文与阶段提示另有留痕，不随用户消息落库）。
fn compact_item(item: &Value) -> Value {
    let mut v = item.clone();
    if item.get("type").and_then(Value::as_str) == Some("userMessage")
        && let Some(c) = v.get_mut("content").and_then(Value::as_array_mut)
    {
        c.retain(|x| {
            !x.get("text").and_then(Value::as_str).is_some_and(|t| {
                t.starts_with(knowledge::STATIC_PREFIX_TAG)
                    || t.starts_with(knowledge::STATIC_INDEX_TAG)
                    || t.starts_with(knowledge::INJECT_TAG)
                    || t.starts_with(attach::FILES_TAG)
                    || t.starts_with(agents::dedup::RULE_ARBITRATION_TAG)
                    || t.starts_with(guardrail::PHASE_PROMPT_TAG)
                    || t.starts_with(coauthor::COAUTHOR_PROMPT_TAG)
                    || t.starts_with(crate::fork::FORK_TAG)
                    || t.starts_with(crate::relay::RELAY_TAG)
            })
        });
    }
    if let Some(out) = v.get_mut("aggregatedOutput")
        && let Some(s) = out.as_str()
    {
        let cmd_label = item.get("command").and_then(Value::as_str).unwrap_or("command");
        let (folded, did_fold) = knowledge::fold_tool_output(s, cmd_label, knowledge::DEFAULT_L3_TOOL_FOLD_TOKENS);
        if did_fold {
            *out = json!(folded);
        } else if s.len() > 65536 {
            let cut: String = s.chars().rev().take(32768).collect::<Vec<_>>().into_iter().rev().collect();
            *out = json!(format!("…（已截断，仅保留末尾）\n{cut}"));
        }
    }
    v
}

fn extract_tool_target(input: &Value) -> String {
    for key in ["file_path", "path", "pattern", "query", "command", "url", "glob"] {
        if let Some(s) = input.get(key).and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            return s.trim().chars().take(120).collect();
        }
    }
    if input.is_null() {
        String::new()
    } else {
        input.to_string().chars().take(120).collect()
    }
}

fn codex_item_observation(kind: ItemKind, item: &Value) -> Option<guardrail::ToolObservation> {
    match kind {
        ItemKind::Command => {
            let command = item.get("command").and_then(Value::as_str).unwrap_or("").to_string();
            let exit_code = item.get("exitCode").and_then(Value::as_i64);
            let output_excerpt = item
                .get("aggregatedOutput")
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(2000)
                .collect();
            Some(guardrail::ToolObservation::Command { command, exit_code, output_excerpt })
        }
        ItemKind::FileChange => {
            let paths: Vec<String> = item
                .get("changes")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|c| c.get("path").and_then(Value::as_str).map(str::to_string))
                .collect();
            Some(guardrail::ToolObservation::FileChange { paths })
        }
        ItemKind::ToolCall => {
            let ty = item.get("type").and_then(Value::as_str).unwrap_or("tool");
            let name = if ty == "mcpToolCall" {
                format!(
                    "{}.{}",
                    item.get("server").and_then(Value::as_str).unwrap_or("mcp"),
                    item.get("tool").and_then(Value::as_str).unwrap_or("call")
                )
            } else {
                ty.to_string()
            };
            let target = item
                .get("query")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| item.get("arguments").map(extract_tool_target))
                .unwrap_or_default();
            let is_error = item.get("status").and_then(Value::as_str) == Some("failed")
                || item.get("error").is_some_and(|e| !e.is_null());
            let error_excerpt = item
                .pointer("/error/message")
                .or_else(|| item.get("error"))
                .and_then(|v| v.as_str().map(str::to_string).or_else(|| Some(v.to_string())))
                .unwrap_or_default();
            Some(guardrail::ToolObservation::ToolCall { name, target, is_error, error_excerpt })
        }
        _ => None,
    }
}

fn acp_tool_observation(
    tool_kind: &str,
    title: &str,
    status: &str,
    raw_input: Option<&Value>,
    raw_output: Option<&Value>,
) -> guardrail::ToolObservation {
    let is_error = status == "failed";
    let excerpt = raw_output
        .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))
        .unwrap_or_default()
        .chars()
        .take(2000)
        .collect::<String>();
    if tool_kind == "edit" {
        let mut paths = Vec::new();
        if let Some(p) = raw_input.and_then(|i| i.get("file_path").or_else(|| i.get("path")).and_then(Value::as_str)) {
            paths.push(p.to_string());
        } else if !title.is_empty() {
            paths.push(title.to_string());
        }
        return guardrail::ToolObservation::FileChange { paths };
    }
    if tool_kind == "execute" {
        let cmd = raw_input
            .and_then(|i| i.get("command").and_then(Value::as_str))
            .unwrap_or(title)
            .to_string();
        return guardrail::ToolObservation::Command {
            command: cmd,
            exit_code: Some(if is_error { 1 } else { 0 }),
            output_excerpt: excerpt,
        };
    }
    let target = raw_input.map(extract_tool_target).unwrap_or_else(|| title.to_string());
    guardrail::ToolObservation::ToolCall {
        name: title.to_string(),
        target,
        is_error,
        error_excerpt: if is_error { excerpt } else { String::new() },
    }
}

/// 由首条消息生成任务标题（自动剥离行首模型 / Agent 前缀并做凭据脱敏）。
pub fn auto_title(prompt: &str) -> String {
    let extracted = devpulse_core::title::extract_title_line(prompt);
    let line = crate::project::safe_title(&extracted);
    let t: String = line.chars().take(40).collect();
    if line.chars().count() > 40 { format!("{t}…") } else { t }
}

/// 规范化调用方显式传入的独立任务标题（脱敏 + 单行收敛，不剥离用户显式内容）。
pub fn normalize_explicit_title(raw: &str) -> Option<String> {
    let safe = crate::project::safe_title(raw);
    devpulse_core::title::normalize_explicit_title(&safe, 80)
}

fn slugify(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let s = s.trim_matches('-').chars().take(24).collect::<String>();
    if s.is_empty() { "project".into() } else { s }
}

/// 构造隔离 worktree 根目录路径：常规长度沿用 `<slug>-<short>`，若总长度逼近 Windows 安全阈值（>= 180），
/// 自动收紧为纯 `<short>` 以尽量压低工作区根路径长度（超长根路径仍由 `git` 短路径别名兜底）。
pub(crate) fn build_worktree_dir(worktrees_root: &Path, slug: &str, short: &str) -> PathBuf {
    let normal = worktrees_root.join(format!("{slug}-{short}"));
    if normal.to_string_lossy().len() >= 180 {
        worktrees_root.join(short)
    } else {
        normal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn promotion_moves_files_rolls_back_and_preserves_on_delete() {
        let mut store = Store::open_in_memory().unwrap();
        let sc = store.create_task(&NewTask { scratch: true, ..Default::default() }).unwrap();
        let id = &sc.task.id;
        let root = std::env::temp_dir().join(id);
        let src = root.join("scratch").join(id);
        let dst = root.join("tasks").join(id);
        let engine = Engine::new(Arc::new(Mutex::new(store)), root.clone(), Arc::new(|_| {}));
        engine.prepare_workspace(&sc.task, &sc.sessions[0], None).unwrap();
        lock(engine.store()).set_session_thread(&sc.sessions[0].id, "temporary").unwrap();
        std::fs::write(src.join("note"), "keep").unwrap();
        assert!(engine.promote_scratch(id, Some("missing")).await.is_err());
        assert!(src.join("note").exists() && !dst.exists());
        std::fs::create_dir_all(&dst).unwrap();
        assert!(engine.promote_scratch(id, None).await.is_err());
        std::fs::remove_dir(&dst).unwrap();
        assert!(!engine.promote_scratch(id, None).await.unwrap().scratch);
        let session = lock(engine.store()).current_session(id).unwrap();
        assert_eq!(session.cwd.as_deref().map(Path::new), Some(dst.as_path()));
        assert_eq!(session.workspace_mode, WorkspaceMode::InPlace);
        assert!(session.engine_thread_id.is_none() && !src.exists() && dst.join(".git").is_dir());
        engine.delete_task(id).await.unwrap();
        assert_eq!(std::fs::read_to_string(dst.join("note")).unwrap(), "keep");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn injected_knowledge_is_not_stored_with_user_message() {
        let it = json!({"type": "userMessage", "content": [text_input("修登录"), text_input(&knowledge::render(&[]))]});
        assert_eq!(compact_item(&it)["content"], json!([text_input("修登录")]));
    }

    #[test]
    fn usage_is_per_turn_and_ignores_replays() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let e = Engine::new(store.clone(), std::env::temp_dir().join(format!("dp-usage-{}", ids::new_id())), Arc::new(|_: EngineEvent| {}));
        let (sid, task) = {
            let mut s = lock(&store);
            let d = s.create_task(&NewTask { scratch: true, ..Default::default() }).unwrap();
            (d.sessions[0].id.clone(), d.task.id)
        };
        let begin = |engine_turn: &str| {
            let t = lock(&store).start_turn(&sid, TurnIntent::FollowUp, "x").unwrap();
            lock(&e.rt).turn_map.insert(engine_turn.into(), t.id.clone());
            t.id
        };
        lock(&e.rt).threads.insert("th".into(), ThreadCtx {
            session_id: sid.clone(), task_id: task.clone(), pending_turn: None, active: None, plan: None, knowledge: HashSet::new(),
            model: Some("m".into()), effort: None, overridden: false, usage_track: HashMap::new(), pds_fp: None, grafana_fp: None, connectors_fp: None, connectors_mounted: Vec::new(), read_only: false, runtime_mode: RuntimeMode::Auto, kb_mcp_url: None, agent_env_fp: String::new(), instruction_sources: Vec::new(),
        });
        let send = |turn: &str, total: i64, last: i64| {
            let b = |n: i64| json!({"inputTokens": n - 2, "cachedInputTokens": 1, "outputTokens": 2, "reasoningOutputTokens": 1, "totalTokens": n});
            e.on_notification("thread/tokenUsage/updated", &json!({"threadId": "th", "turnId": turn, "tokenUsage": {"total": b(total), "last": b(last)}})).unwrap();
        };
        let total = |id: &str| lock(&store).task_detail(&task).unwrap().usage.iter().find(|u| u.turn_id == id).map(|u| u.total);
        let a = begin("ea");
        send("ea", 100, 100);
        send("ea", 250, 150);
        send("ea", 250, 150);
        assert_eq!(total(&a), Some(250));
        lock(&store).finish_turn(&a, TurnStatus::Completed, None).unwrap();
        // 新回合等待绑定时补发的旧用量不得计入
        let b = lock(&store).start_turn(&sid, TurnIntent::FollowUp, "y").unwrap().id;
        lock(&e.rt).threads.get_mut("th").unwrap().pending_turn = Some(b.clone());
        send("unknown-old", 250, 150);
        assert_eq!(total(&b), None);
        assert_eq!(lock(&e.rt).threads["th"].pending_turn.as_deref(), Some(b.as_str()));
        e.bind_turn("th", "eb");
        send("eb", 330, 80);
        assert_eq!((total(&a), total(&b)), (Some(250), Some(80)));
    }

    #[test]
    fn titles_and_slugs() {
        assert_eq!(auto_title("\n  修复登录页白屏\n细节……"), "修复登录页白屏");
        assert_eq!(auto_title("[gpt-5.4] 修复登录页白屏\n细节……"), "修复登录页白屏");
        assert_eq!(auto_title("模型：claude-opus-4-6\n补齐单测"), "补齐单测");
        assert_eq!(auto_title("Codex 额度页显示异常"), "Codex 额度页显示异常");
        assert_eq!(
            normalize_explicit_title("  Codex 额度页\n显示异常  ").as_deref(),
            Some("Codex 额度页 显示异常")
        );
        assert_eq!(normalize_explicit_title("   "), None);
        assert!(!auto_title(&format!("修复 https://u:{}@host", "x".repeat(90))).contains("xxx"));
        assert!(auto_title(&"长".repeat(50)).ends_with('…'));
        assert_eq!(slugify("My App!"), "my-app");
        assert_eq!(slugify("研发平台"), "project");
    }

    #[test]
    fn permissions_response_grants_requested_profile_only_on_accept() {
        let params = json!({"permissions": {"network": {"enabled": true}, "fileSystem": null}});
        let a = permissions_response(&params, "accept");
        assert_eq!(a, json!({"permissions": {"network": {"enabled": true}}, "scope": "turn"}));
        let s = permissions_response(&params, "acceptForSession");
        assert_eq!(s["scope"], "session");
        assert_eq!(s["permissions"]["network"]["enabled"], true);
        for d in ["decline", "cancel"] {
            assert_eq!(permissions_response(&params, d), json!({"permissions": {}, "scope": "turn"}));
        }
    }

    #[test]
    fn runtime_modes_map_to_codex_policy() {
        assert_eq!(RuntimeMode::Auto.approval(), "on-request");
        assert_eq!(RuntimeMode::FullAccess.sandbox(), "danger-full-access");
        assert_eq!(RuntimeMode::Supervised.approval(), "untrusted");
    }

    #[test]
    fn pds_mcp_instructions_injected_only_for_enabled_projects() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let dir = std::env::temp_dir().join(format!("dp-eng-pds-{}", ids::new_id()));
        let e = Engine::new(store, dir.clone(), Arc::new(|_: EngineEvent| {}));

        // 默认关闭：所有项目零影响
        assert!(!e.instructions_for(Some("proj-a")).contains("PDS MCP"));
        assert!(e.pds().prepare_for_project(Some("proj-a")).is_none());

        // 开启并仅启用 proj-a
        e.pds()
            .save_config(pds::SavePdsMcpConfig {
                enabled: Some(true),
                url: Some("https://pds.example.internal/mcp".into()),
                token_env_var: Some("DEVPULSE_PDS_MCP_TOKEN".into()),
                enabled_project_ids: Some(vec!["proj-a".into()]),
            })
            .unwrap();
        // 探测成功前不注入工具或指引
        assert!(!e.instructions_for(Some("proj-a")).contains("PDS MCP"));
        assert!(e.pds().prepare_for_project(Some("proj-a")).is_none());

        // 未启用项目与临时会话零注入
        assert!(!e.instructions_for(Some("proj-b")).contains("PDS MCP"));
        assert!(e.pds().prepare_for_project(Some("proj-b")).is_none());
        assert!(!e.instructions_for(None).contains("PDS MCP"));
        assert!(e.pds().prepare_for_project(None).is_none());

        // 关闭开关后立即恢复零影响
        e.pds()
            .save_config(pds::SavePdsMcpConfig {
                enabled: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert!(!e.instructions_for(Some("proj-a")).contains("PDS MCP"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn custom_connectors_instructions_and_project_scope_without_leaking_secrets() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let dir = std::env::temp_dir().join(format!("dp-eng-conn-{}", ids::new_id()));
        let e = Engine::new(store.clone(), dir.clone(), Arc::new(|_: EngineEvent| {}));

        // 首次启动无预设连接器
        assert!(e.connectors().list().is_empty());
        assert!(!e.instructions_for(Some("proj-a")).contains("可选外部连接器"));

        let rt = tokio::runtime::Runtime::new().unwrap();
        let saved = rt
            .block_on(e.connectors().save(connectors::SaveConnectorRequest {
                name: Some("内部工单 MCP".into()),
                enabled: Some(true),
                transport: Some(connectors::ConnectorTransport::McpHttp),
                url: Some("https://ticket.secret.internal/mcp".into()),
                auth_mode: Some(connectors::ConnectorAuthMode::Keyring),
                token: Some("super-secret-ticket-token-123".into()),
                project_scope: Some(connectors::ProjectScope::Selected),
                enabled_project_ids: Some(vec!["proj-a".into()]),
                ..Default::default()
            }))
            .unwrap();

        let instr_a = e.instructions_for(Some("proj-a"));
        assert!(instr_a.contains("内部工单 MCP"));
        assert!(instr_a.contains(&saved.server_name));
        assert!(!instr_a.contains("ticket.secret.internal"));
        assert!(!instr_a.contains("super-secret-ticket-token-123"));

        // 未选中的项目与临时会话不注入
        assert!(!e.instructions_for(Some("proj-b")).contains("内部工单 MCP"));
        assert!(!e.instructions_for(None).contains("内部工单 MCP"));

        // 停用或删除后立即取消注入
        rt.block_on(e.connectors().set_enabled(&saved.id, false)).unwrap();
        assert!(!e.instructions_for(Some("proj-a")).contains("内部工单 MCP"));

        rt.block_on(e.connectors().delete(&saved.id)).unwrap();
        assert!(e.connectors().list().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn grafana_loki_l2_instructions_and_project_scope_without_prestuffing() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let dir = std::env::temp_dir().join(format!("dp-eng-graf-{}", ids::new_id()));
        let e = Engine::new(store.clone(), dir.clone(), Arc::new(|_: EngineEvent| {}));

        // 默认关闭：零注入
        assert!(!e.instructions_for(Some("proj-a")).contains("devpulse_grafana"));
        assert!(e.grafana().prepare_for_project(Some("proj-a")).is_none());

        // 配置凭据与数据源但默认不勾选项目（全部任务生效）
        e.grafana()
            .save_config(grafana::SaveGrafanaConfig {
                enabled: Some(true),
                url: Some("https://grafana.example.internal".into()),
                token: Some("glsa_engine_test_token_123456".into()),
                datasource_uid: Some("loki-prod".into()),
                datasource_name: Some("Loki Prod".into()),
                max_lines: Some(80),
                max_window_minutes: Some(180),
                default_window_minutes: Some(20),
                ..Default::default()
            })
            .unwrap();

        let instr = e.instructions_for(Some("proj-a"));
        assert!(instr.contains("devpulse_grafana"));
        assert!(instr.contains("Loki Prod"));
        assert!(instr.contains("不预塞"));
        assert!(instr.contains("最多 80 条"));
        assert!(instr.contains("最大时间窗 180 分钟"));
        assert!(!instr.contains("glsa_engine_test_token_123456"));
        assert!(!instr.contains("grafana.example.internal"));

        // 限制到仅 proj-a 后，proj-b 与临时会话均零注入
        e.grafana()
            .save_config(grafana::SaveGrafanaConfig {
                enabled_project_ids: Some(vec!["proj-a".into()]),
                ..Default::default()
            })
            .unwrap();
        assert!(e.instructions_for(Some("proj-a")).contains("devpulse_grafana"));
        assert!(!e.instructions_for(Some("proj-b")).contains("devpulse_grafana"));
        assert!(!e.instructions_for(None).contains("devpulse_grafana"));

        // 关闭开关立即生效
        e.grafana()
            .save_config(grafana::SaveGrafanaConfig {
                enabled: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert!(!e.instructions_for(Some("proj-a")).contains("devpulse_grafana"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn qa_notifications_stream_deltas_status_and_completion() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let dir = std::env::temp_dir().join(format!("dp-eng-qa-{}", ids::new_id()));
        let e = Engine::new(store, dir.clone(), Arc::new(|_: EngineEvent| {}));
        let received: Arc<Mutex<Vec<KbQaEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_buf = received.clone();
        lock(&e.rt).qa_threads.insert(
            "qa-th-1".into(),
            QaThread {
                qa_id: "qa-1".into(),
                engine_turn_id: None,
                saw_delta: false,
                sink: Arc::new(move |ev| lock(&sink_buf).push(ev)),
                usage_base: None,
                last_total: [0; 5],
                usage: QaUsage::default(),
            },
        );

        e.on_notification("turn/started", &json!({"threadId": "qa-th-1", "turnId": "et-1"})).unwrap();
        assert_eq!(lock(&e.rt).qa_threads["qa-th-1"].engine_turn_id.as_deref(), Some("et-1"));
        e.on_notification("item/started", &json!({"threadId": "qa-th-1", "item": {"type": "commandExecution"}})).unwrap();
        e.on_notification("item/reasoning/summaryTextDelta", &json!({"threadId": "qa-th-1", "delta": "分析结构"})).unwrap();
        e.on_notification("item/agentMessage/delta", &json!({"threadId": "qa-th-1", "delta": "核心模块包括 "})).unwrap();
        // 已有流式增量时，item/completed 不重复推送全文
        e.on_notification("item/completed", &json!({"threadId": "qa-th-1", "item": {"type": "agentMessage", "text": "核心模块包括 core"}})).unwrap();
        e.on_notification("turn/completed", &json!({"threadId": "qa-th-1", "turn": {"status": "completed"}})).unwrap();

        assert!(!lock(&e.rt).qa_threads.contains_key("qa-th-1"));
        let evs = lock(&received);
        assert_eq!(evs.len(), 4);
        assert!(matches!(&evs[0], KbQaEvent::Status { text, .. } if text.contains("只读查阅")));
        assert!(matches!(&evs[1], KbQaEvent::Delta { kind, delta, .. } if kind == "reasoning" && delta == "分析结构"));
        assert!(matches!(&evs[2], KbQaEvent::Delta { kind, delta, .. } if kind == "agent" && delta == "核心模块包括 "));
        assert!(matches!(&evs[3], KbQaEvent::Done { status, error, .. } if status == "completed" && error.is_none()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn qa_thread_tracks_token_usage_and_emits_in_done_event() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let dir = std::env::temp_dir().join(format!("dp-eng-qa-usage-{}", ids::new_id()));
        let e = Engine::new(store, dir.clone(), Arc::new(|_: EngineEvent| {}));
        let received: Arc<Mutex<Vec<KbQaEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_buf = received.clone();
        lock(&e.rt).qa_threads.insert(
            "qa-th-u".into(),
            QaThread {
                qa_id: "qa-u".into(),
                engine_turn_id: None,
                saw_delta: false,
                sink: Arc::new(move |ev| lock(&sink_buf).push(ev)),
                usage_base: None,
                last_total: [0; 5],
                usage: QaUsage::default(),
            },
        );
        let b = |inp: i64, cached: i64, out: i64| {
            json!({"inputTokens": inp, "cachedInputTokens": cached, "outputTokens": out, "reasoningOutputTokens": 0, "totalTokens": inp + out})
        };
        e.on_notification("thread/tokenUsage/updated", &json!({"threadId": "qa-th-u", "tokenUsage": {"total": b(1200, 200, 100), "last": b(1200, 200, 100)}})).unwrap();
        e.on_notification("thread/tokenUsage/updated", &json!({"threadId": "qa-th-u", "tokenUsage": {"total": b(2600, 1100, 300), "last": b(1400, 900, 200)}})).unwrap();
        e.on_notification("turn/completed", &json!({"threadId": "qa-th-u", "turn": {"status": "completed"}})).unwrap();

        let evs = lock(&received);
        assert_eq!(evs.len(), 1);
        match &evs[0] {
            KbQaEvent::Done { status, usage: Some(u), .. } => {
                assert_eq!(status, "completed");
                assert_eq!(u.calls, 2);
                assert_eq!(u.input, 2600);
                assert_eq!(u.cached, 1100);
                assert_eq!(u.output, 300);
                assert_eq!(u.total, 2900);
            }
            other => panic!("expected Done with usage, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn should_mount_kb_mcp_and_local_read_tracking_work() {
        // Tier-A 本地纯仓：默认不挂 devpulse_kb MCP
        assert!(!should_mount_kb_mcp(agents::ExplorerTier::NativeExplorer, true, false, false));
        // Tier-A 有团队/飞书/Apifox 叠加层：挂载
        assert!(should_mount_kb_mcp(agents::ExplorerTier::NativeExplorer, true, true, false));
        // Tier-A 胶囊接力（需要 read_incremental_diff）：挂载
        assert!(should_mount_kb_mcp(agents::ExplorerTier::NativeExplorer, true, false, true));
        // Tier-B 弱探索：始终挂载
        assert!(should_mount_kb_mcp(agents::ExplorerTier::GuidedExplorer, true, false, false));
        // Tier-C 免仓库：有叠加层才挂
        assert!(should_mount_kb_mcp(agents::ExplorerTier::RepoFree, false, true, false));
        assert!(!should_mount_kb_mcp(agents::ExplorerTier::RepoFree, false, false, false));

        let paths = extract_local_kb_paths("cat docs/pitfalls/pay-callback.md && sed -n '1,40p' apps/web/.ai/AGENT_RULES.md");
        assert_eq!(paths, vec!["docs/pitfalls/pay-callback.md", "apps/web/.ai/AGENT_RULES.md"]);

        // 绝对路径（Claude / ACP read_file 工具参数）同样准确提取相对知识库路径
        let abs_paths = extract_local_kb_paths(
            "read_file /Users/dev/worktrees/demo/docs/overview.md /Users/dev/worktrees/demo/apps/web/.ai/AGENT_RULES.md",
        );
        assert_eq!(abs_paths, vec!["docs/overview.md", "apps/web/.ai/AGENT_RULES.md"]);
    }

    #[tokio::test]
    async fn ensure_kb_mcp_url_ignores_empty_apifox_placeholder_on_pure_local_repo() {
        let dir = std::env::temp_dir().join(format!("dp-pure-mcp-{}", ids::new_id()));
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join("docs")).unwrap();
        std::fs::write(repo.join("docs/overview.md"), "# Demo\nbody\n").unwrap();
        let data_dir = dir.join("data");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let proj = lock(&store).add_project("pure-local", &repo.to_string_lossy(), None).unwrap();
        let engine = Engine::new(store.clone(), data_dir.clone(), Arc::new(|_: EngineEvent| {}));

        let detail = lock(&store)
            .create_task(&NewTask {
                project_id: Some(proj.project.id.clone()),
                in_place: true,
                engine: Some("codex".into()),
                ..Default::default()
            })
            .unwrap();
        let session = lock(&store)
            .set_session_workspace(&detail.sessions[0].id, &repo.to_string_lossy(), None, None)
            .unwrap();
        let codex_cfg = agents::resolve_config(&lock(&store), "codex").unwrap();

        // 即使 context_for_project 附带了 apifox_project 占位项，无真实快照与远端文档时 Tier-A 绝不挂 devpulse_kb MCP
        let url_pure = engine.ensure_kb_mcp_url(&detail.task, &session, &codex_cfg).await;
        assert!(url_pure.is_none(), "Tier-A 纯本地仓不得因 apifox_project 空占位而误挂 devpulse_kb MCP");

        // 一旦存在真实飞书本地镜像文档，立即挂载 devpulse_kb MCP
        let feishu_dir = data_dir.join("project-kb").join(&proj.project.id).join("docs/feishu");
        std::fs::create_dir_all(&feishu_dir).unwrap();
        std::fs::write(feishu_dir.join("prd.md"), "# 飞书 PRD\n内容\n").unwrap();
        let url_feishu = engine.ensure_kb_mcp_url(&detail.task, &session, &codex_cfg).await;
        assert!(url_feishu.is_some(), "存在真实飞书叠加层文档时应自动挂载 devpulse_kb MCP");

        // 移除飞书叠加层后，Tier-B Agent 在纯本地仓仍默认挂载
        std::fs::remove_dir_all(&feishu_dir).unwrap();
        let aider_cfg = agents::resolve_config(&lock(&store), "aider").unwrap();
        let url_tier_b = engine.ensure_kb_mcp_url(&detail.task, &session, &aider_cfg).await;
        assert!(url_tier_b.is_some(), "Tier-B Agent 在纯本地仓仍默认挂载 devpulse_kb MCP");

        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_settings_budget_migrates_old_defaults_and_preserves_custom_values() {
        // 场景 1：老用户未手动改过预算（旧默认 2500 / 1500，无 kb_budget_version）-> 自动切新分级默认 800 / 400
        let store1 = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        lock(&store1)
            .meta_set(
                "engine_settings",
                Some(r#"{"mode":"auto","knowledge_off":false,"kb_l0_max_tokens":2500,"kb_l1_max_tokens":1500}"#),
            )
            .unwrap();
        let e1 = Engine::new(store1, std::env::temp_dir().join(format!("dp-mig1-{}", ids::new_id())), Arc::new(|_: EngineEvent| {}));
        let s1 = e1.settings();
        assert_eq!(s1.kb_l0_max_tokens, knowledge::DEFAULT_L0_TARGET_TOKENS);
        assert_eq!(s1.kb_l1_max_tokens, knowledge::DEFAULT_L1_TARGET_TOKENS);
        assert!(!s1.kb_budget_customized);
        assert_eq!(s1.kb_budget_version, KB_BUDGET_VERSION);

        // 场景 2：老用户曾手动改过预算（如 3000 / 2000）-> 标记 customized 并保留原设定
        let store2 = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        lock(&store2)
            .meta_set(
                "engine_settings",
                Some(r#"{"mode":"auto","knowledge_off":false,"kb_l0_max_tokens":3000,"kb_l1_max_tokens":2000}"#),
            )
            .unwrap();
        let e2 = Engine::new(store2, std::env::temp_dir().join(format!("dp-mig2-{}", ids::new_id())), Arc::new(|_: EngineEvent| {}));
        let s2 = e2.settings();
        assert_eq!(s2.kb_l0_max_tokens, 3000);
        assert_eq!(s2.kb_l1_max_tokens, 2000);
        assert!(s2.kb_budget_customized);
        assert_eq!(s2.kb_budget_version, KB_BUDGET_VERSION);

        // 场景 3：base.md 瘦身验证（≤ 380 tok）
        let base_tok = knowledge::estimate_tokens(project::BASE_PROMPT);
        assert!(base_tok <= 380, "base.md 应瘦身至 ~340 tok，实际 {base_tok}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn multi_agent_acp_and_stream_cli_dispatch_and_switch_work() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("dp-multi-agent-{}", ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();

        // 1) Mock ACP Agent 脚本（支持 initialize / session/new / session/set_model / session/prompt）
        let acp_script = dir.join("mock-acp.py");
        std::fs::write(
            &acp_script,
            r#"#!/usr/bin/env python3
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        resp = {"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentInfo":{"name":"mock-acp","title":"Mock ACP"},"agentCapabilities":{"loadSession":True,"promptCapabilities":{"image":True}}}}
        print(json.dumps(resp), flush=True)
    elif m == "session/new":
        resp = {"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-s-1","models":{"currentModelId":"mock-m1","availableModels":[{"modelId":"mock-m1","name":"Mock M1"},{"modelId":"mock-m2","name":"Mock M2"}]},
            "configOptions":[{"id":"effort","category":"thought_level","currentValue":"low","options":[{"value":"low"},{"value":"high"}]}]}}
        print(json.dumps(resp), flush=True)
    elif m == "session/set_model":
        resp = {"jsonrpc":"2.0","id":mid,"result":{}}
        print(json.dumps(resp), flush=True)
    elif m == "session/set_config_option":
        p = msg["params"]
        ok = p["configId"] == "effort"
        resp = {"jsonrpc":"2.0","id":mid,"result":{"configOptions":[{"id":"effort","category":"thought_level","currentValue":p["value"],"options":[{"value":"low"},{"value":"high"}]}]}} if ok else {"jsonrpc":"2.0","id":mid,"error":{"code":-32602,"message":"unknown option"}}
        print(json.dumps(resp), flush=True)
    elif m == "session/prompt":
        upd = {"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-s-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"ACP reply ok"}}}}
        print(json.dumps(upd), flush=True)
        resp = {"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn","usage":{"inputTokens":100,"cachedReadTokens":40,"cachedWriteTokens":10,"outputTokens":20,"totalTokens":170}}}
        print(json.dumps(resp), flush=True)
"#,
        )
        .unwrap();
        let mut perm = std::fs::metadata(&acp_script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&acp_script, perm).unwrap();

        // 2) Mock Claude 双向 Stream-JSON CLI 脚本（支持 --model / --resume / stream-json）
        let claude_script = dir.join("mock-claude.py");
        std::fs::write(
            &claude_script,
            r#"#!/usr/bin/env python3
import sys, json
args = sys.argv[1:]
model = args[args.index("--model")+1] if "--model" in args else "claude-sonnet-4-6"
print(json.dumps({"type":"system","subtype":"init","session_id":"cl-sess-1","model":model}), flush=True)
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    if msg.get("type") == "control_request":
        rid = msg.get("request_id")
        print(json.dumps({"type":"control_response","response":{"subtype":"success","request_id":rid}}), flush=True)
        continue
    if msg.get("type") == "user":
        print(json.dumps({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Claude ok"}}}), flush=True)
        print(json.dumps({"type":"assistant","message":{"model":model,"content":[{"type":"text","text":f"Claude reply with {model}"}]}}), flush=True)
        print(json.dumps({"type":"result","subtype":"success","is_error":False,"result":f"Claude reply with {model}","session_id":"cl-sess-1","usage":{"input_tokens":42,"cache_read_input_tokens":8,"output_tokens":15}}), flush=True)
"#,
        )
        .unwrap();
        let mut perm2 = std::fs::metadata(&claude_script).unwrap().permissions();
        perm2.set_mode(0o755);
        std::fs::set_permissions(&claude_script, perm2).unwrap();

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));

        // 注册自定义 ACP 与自定义 Claude Stream Agent
        engine
            .agents_save(AgentConfig {
                id: "mock-acp".into(),
                name: "Mock ACP".into(),
                vendor: "Test".into(),
                builtin: false,
                enabled: true,
                driver: DriverKind::Acp,
                explorer_tier: None,
                command: Some(acp_script.to_string_lossy().into_owned()),
                args: vec![],
                default_model: Some("mock-m2".into()),
                default_effort: Some("High".into()),
                custom_models: vec![],
            })
            .unwrap();
        engine
            .agents_save(AgentConfig {
                id: "mock-claude".into(),
                name: "Mock Claude".into(),
                vendor: "Test".into(),
                builtin: false,
                enabled: true,
                driver: DriverKind::ClaudeStream,
                explorer_tier: None,
                command: Some(claude_script.to_string_lossy().into_owned()),
                args: vec![],
                default_model: None,
                default_effort: None,
                custom_models: vec!["claude-opus-4-6".into()],
            })
            .unwrap();

        // ACP 探活与动态模型枚举
        let probe = engine.agent_probe("mock-acp").await.unwrap();
        assert!(probe.ok && probe.found);
        let models = engine.agent_models("mock-acp", true).await.unwrap();
        assert_eq!(models.len(), 2);
        assert!(models.iter().any(|m| m.id == "mock-m2" && m.is_default));

        // 用 mock-acp 创建临时任务并执行首轮
        let created = engine
            .create_task(
                NewTask { scratch: true, engine: Some("mock-acp".into()), ..Default::default() },
                DispatchInput { text: "hello acp".into(), model: Some("mock-m2".into()), ..Default::default() },
            )
            .await
            .unwrap();
        let tid = created.task.id.clone();

        // 等待首轮完成
        for _ in 0..80 {
            if !engine.has_active_turns() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let d1 = lock(&store).task_detail(&tid).unwrap();
        assert_eq!(d1.sessions.len(), 1);
        assert_eq!(d1.sessions[0].engine, "mock-acp");
        assert_eq!(d1.turns[0].status, TurnStatus::Completed);
        assert!(d1.items.iter().any(|i| i.kind == ItemKind::AgentMessage && i.payload["text"] == "ACP reply ok"));
        // 默认强度按服务端给出的档位下发，记录的是服务端确认值；缓存写入单独保存
        let u = &d1.usage[0];
        assert_eq!((u.model.as_deref(), u.effort.as_deref()), (Some("mock-m2"), Some("high")));
        assert_eq!((u.input, u.cached, u.cache_write, u.output, u.total), (150, 40, Some(10), 20, 170));

        // 同一任务自由切换 Agent 为 mock-claude 并指定模型 claude-opus-4-6
        engine
            .dispatch(
                &tid,
                DispatchInput {
                    text: "continue with claude".into(),
                    agent: Some("mock-claude".into()),
                    model: Some("claude-opus-4-6".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        for _ in 0..80 {
            if !engine.has_active_turns() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let d2 = lock(&store).task_detail(&tid).unwrap();
        assert_eq!(d2.sessions.len(), 2);
        assert_eq!(d2.sessions[1].engine, "mock-claude");
        assert_eq!(d2.sessions[1].cwd, d2.sessions[0].cwd);
        assert_eq!(d2.sessions[1].engine_thread_id.as_deref(), Some("cl-sess-1"));
        assert!(d2.items.iter().any(|i| i.kind == ItemKind::AgentMessage && i.payload["text"] == "Claude reply with claude-opus-4-6"));
        assert!(d2.usage.iter().any(|u| u.model.as_deref() == Some("claude-opus-4-6") && u.total == 65));

        // 别家模型不会带进目标 Agent：mock-m2 只属于 mock-acp
        let acp = agents::resolve_config(&lock(&store), "mock-acp").unwrap();
        let claude = agents::resolve_config(&lock(&store), "mock-claude").unwrap();
        assert!(engine.is_foreign_model(&claude, "mock-m2").await);
        assert!(!engine.is_foreign_model(&acp, "mock-m2").await);
        assert!(!engine.is_foreign_model(&claude, "hand-typed-model").await);
        let mut polluted = engine.settings();
        polluted.model = Some("mock-m2".into());
        polluted.effort = Some("high".into());
        engine.save_settings(&polluted).unwrap();
        let clean = engine.settings_for_agent(&claude).await;
        assert_eq!((clean.model, clean.effort), (None, None));
        engine
            .dispatch(&tid, DispatchInput { text: "wrong pair".into(), model: Some("mock-m2".into()), ..Default::default() })
            .await
            .unwrap();
        for _ in 0..80 {
            if !engine.has_active_turns() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let d3 = lock(&store).task_detail(&tid).unwrap();
        assert_eq!(d3.turns.last().unwrap().status, TurnStatus::Completed);
        assert!(!d3.items.iter().any(|i| i.payload["text"] == "Claude reply with mock-m2"));

        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_concurrent_dispatch_guard_instructions_and_interrupt_approval() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("dp-acp-guard-{}", ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let prompt_dump = dir.join("prompt.txt");
        let approval_cancel_dump = dir.join("cancel.txt");

        let acp_script = dir.join("mock-acp-slow.py");
        std::fs::write(
            &acp_script,
            format!(
                r#"#!/usr/bin/env python3
import sys, json, time
prompt_dump = {prompt_dump:?}
cancel_dump = {approval_cancel_dump:?}
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"protocolVersion":1,"agentInfo":{{"name":"mock-slow"}},"agentCapabilities":{{}}}}}}), flush=True)
    elif m == "session/new":
        print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"sessionId":"acp-s-slow"}}}}), flush=True)
    elif m == "session/prompt":
        txt = msg["params"]["prompt"][0]["text"]
        with open(prompt_dump, "w") as f:
            f.write(txt)
        if "WAIT_APPROVAL" in txt:
            # 发起权限审批反向请求，等待宿主回复后再返回 cancelled
            print(json.dumps({{"jsonrpc":"2.0","id":"perm-1","method":"session/request_permission","params":{{"toolCall":{{"title":"rm -rf tmp","kind":"execute"}},"options":[{{"optionId":"allow","kind":"allow_once"}},{{"optionId":"deny","kind":"reject_once"}}]}}}}), flush=True)
            reply = json.loads(sys.stdin.readline())
            with open(cancel_dump, "w") as f:
                f.write(json.dumps(reply))
            print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"cancelled"}}}}), flush=True)
        else:
            time.sleep(0.15)
            # 连续输出末尾 chunk 与 prompt 响应，验证排空栅栏保序不丢字
            print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"acp-s-slow","update":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"tail-chunk-ok"}}}}}}}}), flush=True)
            print(json.dumps({{"jsonrpc":"2.0","id":mid,"result":{{"stopReason":"end_turn"}}}}), flush=True)
"#,
                prompt_dump = prompt_dump.to_string_lossy(),
                approval_cancel_dump = approval_cancel_dump.to_string_lossy(),
            ),
        )
        .unwrap();
        let mut perm = std::fs::metadata(&acp_script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&acp_script, perm).unwrap();

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));
        engine
            .agents_save(AgentConfig {
                id: "mock-slow".into(),
                name: "Mock Slow".into(),
                vendor: "Test".into(),
                builtin: false,
                enabled: true,
                driver: DriverKind::Acp,
                explorer_tier: None,
                command: Some(acp_script.to_string_lossy().into_owned()),
                args: vec![],
                default_model: None,
                default_effort: None,
                custom_models: vec![],
            })
            .unwrap();

        let created = engine
            .create_task(
                NewTask { scratch: true, engine: Some("mock-slow".into()), ..Default::default() },
                DispatchInput { text: "first turn".into(), ..Default::default() },
            )
            .await
            .unwrap();
        let tid = created.task.id.clone();

        // 运行中再次派发必须被原子拦截（H-1）
        let dup = engine.dispatch(&tid, DispatchInput { text: "second dup".into(), ..Default::default() }).await;
        assert!(dup.is_err());

        for _ in 0..80 {
            if !engine.has_active_turns() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let d = lock(&store).task_detail(&tid).unwrap();
        // 验证 M-9：末尾 chunk 完整保留 + 首轮注入了内置规范
        assert!(d.items.iter().any(|i| i.kind == ItemKind::AgentMessage && i.payload["text"] == "tail-chunk-ok"));
        let dumped_prompt = std::fs::read_to_string(&prompt_dump).unwrap();
        assert!(dumped_prompt.contains("first turn") && dumped_prompt.len() > 50, "首轮应前置注入内置提示词");

        // 验证 M-8：挂起审批时调用 interrupt 自动回复 cancelled，不卡死且能正常退出
        engine.dispatch(&tid, DispatchInput { text: "WAIT_APPROVAL".into(), ..Default::default() }).await.unwrap();
        for _ in 0..60 {
            if !engine.pending_approvals().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!engine.pending_approvals().is_empty());
        engine.interrupt(&tid).await.unwrap();
        assert!(engine.pending_approvals().is_empty());
        for _ in 0..60 {
            if !engine.has_active_turns() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let cancel_reply = std::fs::read_to_string(&approval_cancel_dump).unwrap();
        assert!(cancel_reply.contains("cancelled"), "{cancel_reply}");

        // 验证 L-8：shutdown 清空 turn_map
        lock(&engine.rt).turn_map.insert("stale-et".into(), "stale-lt".into());
        engine.shutdown().await;
        assert!(lock(&engine.rt).turn_map.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn codex_pending_turn_blocks_switch_and_duplicate_dispatch() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let dir = std::env::temp_dir().join(format!("dp-pending-{}", ids::new_id()));
        let engine = Engine::new(store.clone(), dir.clone(), Arc::new(|_: EngineEvent| {}));
        let detail = lock(&store).create_task(&NewTask { scratch: true, ..Default::default() }).unwrap();
        let tid = detail.task.id.clone();
        let sid = detail.sessions[0].id.clone();
        lock(&store).set_session_thread(&sid, "codex-th-1").unwrap();
        lock(&engine.rt).threads.insert(
            "codex-th-1".into(),
            ThreadCtx {
                session_id: sid,
                task_id: tid.clone(),
                pending_turn: Some("local-turn-1".into()),
                active: None,
                plan: None,
                knowledge: HashSet::new(),
                model: None,
                effort: None,
                overridden: false,
                usage_track: HashMap::new(),
                pds_fp: None,
                grafana_fp: None,
                connectors_fp: None,
                connectors_mounted: Vec::new(),
                read_only: false,
                runtime_mode: RuntimeMode::Auto,
                kb_mcp_url: None,
                agent_env_fp: String::new(),
                instruction_sources: Vec::new(),
            },
        );
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err1 = rt.block_on(engine.dispatch(&tid, DispatchInput { text: "again".into(), ..Default::default() }));
        assert!(err1.is_err());
        let err2 = rt.block_on(engine.dispatch(
            &tid,
            DispatchInput { text: "switch".into(), agent: Some("claude".into()), ..Default::default() },
        ));
        assert!(err2.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn exec_dir_change_only_affects_new_tasks() {
        let base = std::env::temp_dir().join(format!("dp-exec-eng-{}", ids::new_id()));
        let (data, work) = (base.join("data"), base.join("work"));
        std::fs::create_dir_all(&data).unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), data.clone(), Arc::new(|_: EngineEvent| {}));
        let new_task = || {
            let d = lock(&store).create_task(&NewTask { scratch: true, ..Default::default() }).unwrap();
            (d.task.id.clone(), engine.prepare_workspace(&d.task, &d.sessions[0], None))
        };
        let cwd = |id: &str| PathBuf::from(lock(&store).current_session(id).unwrap().cwd.unwrap());

        let (old, r) = new_task();
        r.unwrap();
        let device = lock(&store).device_id().to_string();
        let dirs = crate::storage::set_exec_dir(&base.join("cfg"), &data, false, &device, Some(&work)).unwrap();
        let work = dirs.current.clone().unwrap();
        engine.set_exec_dirs(dirs);
        let (new, r) = new_task();
        r.unwrap();
        assert_eq!(cwd(&old), data.join("scratch").join(&old), "存量任务不搬动");
        assert_eq!(cwd(&new), work.join("scratch").join(&new));

        // 从旧位置分叉出的新任务也落在当前执行区
        {
            let mut st = lock(&store);
            let sid = st.current_session(&old).unwrap().id;
            let t = st.start_turn(&sid, TurnIntent::Start, "你好").unwrap();
            st.finish_turn(&t.id, TurnStatus::Completed, None).unwrap();
        }
        let fork = engine.fork_task(&old).await.unwrap().task.id;
        assert_eq!(cwd(&fork), work.join("scratch").join(&fork));

        // 转正留在原执行区；删除存量临时会话仍能清掉旧位置的目录
        engine.promote_scratch(&new, None).await.unwrap();
        assert_eq!(cwd(&new), work.join("tasks").join(&new));
        engine.delete_task(&old).await.unwrap();
        assert!(!data.join("scratch").join(&old).exists());

        // 归属别的库的执行区不参与遗留清理
        assert_eq!(engine.owned_worktree_roots().len(), 2);
        std::fs::write(work.join(".devpulse-exec.json"), r#"{"owner":"other"}"#).unwrap();
        assert_eq!(engine.owned_worktree_roots(), vec![data.join("worktrees")]);

        // 磁盘断开时报错，不悄悄换地方
        std::fs::remove_dir_all(&work).unwrap();
        let err = new_task().1.unwrap_err().to_string();
        assert!(err.contains("执行区目录不可用"), "{err}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn unbound_team_project_empty_workspace_attachments_and_shared_kb_context() {
        let dir = std::env::temp_dir().join(format!("dp-norepo-{}", ids::new_id()));
        let data_dir = dir.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let (space_id, proj_id) = {
            let mut st = lock(&store);
            let sp = st.upsert_team_space("https://hub.example.com", Some("t-1"), "测试团队").unwrap();
            let p = st.upsert_hub_project(&sp.id, "hp-pay", "支付中心", None, None).unwrap();
            assert!(p.local_path.is_none());
            (sp.id, p.project.id)
        };

        // 写入团队公共层、项目共享知识库镜像与免仓库飞书镜像
        let team_dir = knowledge::hub_kb_team_dir(&data_dir, &space_id);
        std::fs::create_dir_all(&team_dir).unwrap();
        std::fs::write(
            team_dir.join("AGENT_RULES.md"),
            "---\ncategory: rule\n---\n# 团队协作总规范\n\n统一使用错误码 E1000-E9999。\n",
        )
        .unwrap();
        let hub_proj_dir = knowledge::hub_kb_project_dir(&data_dir, &space_id, "hp-pay");
        std::fs::create_dir_all(&hub_proj_dir).unwrap();
        std::fs::write(
            hub_proj_dir.join("pay-callback.md"),
            "---\ncategory: architecture\ntags: [支付, 回调]\n---\n# 支付回调架构\n\n回调网关由 `services/pay-gateway` 负责幂等验签。\n",
        )
        .unwrap();
        let feishu_mirror = knowledge::project_local_kb_dir(&data_dir, &proj_id).join("docs/feishu");
        std::fs::create_dir_all(&feishu_mirror).unwrap();
        std::fs::write(
            feishu_mirror.join("buglist.md"),
            "---\ncategory: guide\ntags: [飞书, Buglist]\n---\n# 支付缺陷单\n\n优惠券退款回调偶发超时 504。\n",
        )
        .unwrap();

        let engine = Engine::new(store.clone(), data_dir.clone(), Arc::new(|_: EngineEvent| {}));
        let detail = lock(&store)
            .create_task(&NewTask {
                title: Some("排查支付回调超时".into()),
                project_id: Some(proj_id.clone()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(detail.sessions[0].workspace_mode, WorkspaceMode::EmptyDir);

        // 1. prepare_workspace 创建本机空工作区，不要求本地 git 仓库
        engine.prepare_workspace(&detail.task, &detail.sessions[0], None).unwrap();
        let sess = lock(&store).current_session(&detail.task.id).unwrap();
        let cwd = PathBuf::from(sess.cwd.as_deref().unwrap());
        assert_eq!(cwd, data_dir.join("workspaces").join(&detail.task.id));
        assert!(cwd.is_dir());
        assert!(sess.branch.is_none());
        assert!(sess.base_commit.is_none());

        // 2. 附件直接落入本机空工作区的 attachments/
        let src_file = dir.join("screenshot.txt");
        std::fs::write(&src_file, "504 gateway timeout log").unwrap();
        let copied = engine
            .collect_attachments(&detail.task.id, vec![src_file.to_string_lossy().into_owned()])
            .await
            .unwrap();
        assert_eq!(copied.len(), 1);
        assert!(
            Path::new(&copied[0].path).starts_with(cwd.join("attachments")),
            "附件应存放在本机空工作区内：{}",
            copied[0].path
        );

        // 3. instructions_for 注入免仓库协作与粗定位引导
        let instr = engine.instructions_for(Some(&proj_id));
        assert!(instr.contains("无本地代码仓库协作模式"));
        assert!(instr.contains("支付中心"));

        // 4. pick_knowledge 在免仓库模式下仍命中团队共享知识库 + 项目共享知识库 + 飞书镜像
        let picked = engine
            .pick_knowledge(&detail.task, &sess, None, "支付回调偶发超时 504 该找哪个模块")
            .await;
        assert!(picked.iter().any(|e| e.path.contains("AGENT_RULES.md")), "应命中团队公共层规则");
        assert!(picked.iter().any(|e| e.path.contains("pay-callback.md")), "应命中项目共享知识库");
        assert!(picked.iter().any(|e| e.path.contains("buglist.md")), "应命中项目飞书镜像");

        // 5. 删除任务时清理本机空工作区
        engine.delete_task(&detail.task.id).await.unwrap();
        assert!(!cwd.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn manual_stop_sets_task_stopped_and_read_only_sets_attention() {
        let dir = std::env::temp_dir().join(format!("dp-stop-ro-{}", ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.clone(), Arc::new(|_: EngineEvent| {}));

        // 1. 手动停止（TurnStatus::Interrupted）-> 任务状态必须为 TaskStatus::Stopped（而非 Done）
        let d1 = lock(&store)
            .create_task(&NewTask {
                title: Some("手动停止测试".into()),
                scratch: true,
                ..Default::default()
            })
            .unwrap();
        let sid1 = d1.sessions[0].id.clone();
        let t1 = lock(&store).start_turn(&sid1, TurnIntent::FollowUp, "请运行长任务").unwrap();
        lock(&store).set_session_status(&sid1, SessionStatus::Running).unwrap();
        lock(&store).set_task_status(&d1.task.id, TaskStatus::Active).unwrap();
        engine.finish_turn(&d1.task.id, &sid1, &t1.id, TurnStatus::Interrupted, Some(("user", "用户手动停止"))).unwrap();
        assert_eq!(lock(&store).get_task(&d1.task.id).unwrap().status, TaskStatus::Stopped);

        // 2a. 普通只读任务完成即结束，不等「开始执行」
        let run_read_only = |prompt: &str| {
            let t = lock(&store).start_turn(&sid1, TurnIntent::FollowUp, prompt).unwrap();
            lock(&store).set_session_status(&sid1, SessionStatus::Running).unwrap();
            lock(&store).set_task_status(&d1.task.id, TaskStatus::Active).unwrap();
            lock(&engine.rt).readonly_turns.insert(t.id.clone());
            lock(&store).append_item(&t.id, ItemKind::Notice, None, &json!({"type":"phase","read_only":true})).unwrap();
            engine.finish_turn(&d1.task.id, &sid1, &t.id, TurnStatus::Completed, None).unwrap();
        };
        run_read_only("查一下登录流程");
        assert_eq!(lock(&store).get_task(&d1.task.id).unwrap().status, TaskStatus::Done);
        assert!(!lock(&store).task_briefs().unwrap().iter().any(|b| b.awaiting_confirmation));
        assert!(!engine.read_only_phase_prompt(&d1.task.id).contains("开始执行"));

        // 2b. 飞书提单只读分析完成 -> TaskStatus::Attention（等待确认执行，而非 Done）；归档后不再提示
        lock(&store).meta_set(&format!("task_source:{}", d1.task.id), Some(r#"{"kind":"feishu","name":null,"group":null}"#)).unwrap();
        assert!(engine.read_only_phase_prompt(&d1.task.id).contains("开始执行"));
        run_read_only("分析需求");
        assert!(lock(&store).task_briefs().unwrap().iter().any(|b| b.task_id == d1.task.id && b.awaiting_confirmation));
        assert_eq!(lock(&store).get_task(&d1.task.id).unwrap().status, TaskStatus::Attention);

        lock(&store).set_task_archived(&d1.task.id, true).unwrap();
        assert!(!lock(&store).task_briefs().unwrap().iter().any(|b| b.awaiting_confirmation));
        lock(&store).set_task_archived(&d1.task.id, false).unwrap();

        // 3. 正式执行完成 -> TaskStatus::Done
        let t3 = lock(&store).start_turn(&sid1, TurnIntent::FollowUp, "开始执行").unwrap();
        engine.finish_turn(&d1.task.id, &sid1, &t3.id, TurnStatus::Completed, None).unwrap();
        assert_eq!(lock(&store).get_task(&d1.task.id).unwrap().status, TaskStatus::Done);

        // 4. 任务级手动知识库增删偏好持久化
        let prefs = TaskKbPrefs {
            pinned: vec!["docs/a.md".into()],
            excluded: vec!["docs/b.md".into()],
            task_profile: None,
            slot_overrides: BTreeMap::new(),
        };
        engine.task_kb_prefs_set(&d1.task.id, &prefs).unwrap();
        let got = engine.task_kb_prefs_get(&d1.task.id);
        assert_eq!(got.pinned, vec!["docs/a.md"]);
        assert_eq!(got.excluded, vec!["docs/b.md"]);

        // 5. L3 75% 上下文阈值检测（TS-01）：累计 200 万但单次 3.8 万时不提醒；单次达真实窗口 75% 时提醒一次
        let u_low_ctx = devpulse_core::model::TurnUsage {
            cache_write: None,
            turn_id: t3.id.clone(),
            model: Some("claude-sonnet-4".into()),
            effort: None,
            input: 2_000_000,
            cached: 1_900_000,
            output: 12_000,
            reasoning: 0,
            total: 2_012_000,
            calls: 53,
            last_context: 38_000,
            peak_context: 45_000,
            context_window: Some(258_400),
        };
        engine.check_l3_threshold(&d1.task.id, &sid1, &t3.id, &u_low_ctx);
        let detail_mid = lock(&store).task_detail(&d1.task.id).unwrap();
        assert_eq!(
            detail_mid
                .items
                .iter()
                .filter(|i| i.kind == ItemKind::Notice && i.payload.get("type").and_then(Value::as_str) == Some("context_threshold"))
                .count(),
            0,
            "累计 200 万、单次 3.8 万时绝不应误报 75% 阈值"
        );

        let u_high_ctx = devpulse_core::model::TurnUsage {
            cache_write: None,
            turn_id: t3.id.clone(),
            model: Some("claude-sonnet-4".into()),
            effort: None,
            input: 2_200_000,
            cached: 2_000_000,
            output: 15_000,
            reasoning: 0,
            total: 2_215_000,
            calls: 58,
            last_context: 195_000,
            peak_context: 195_000,
            context_window: Some(258_400),
        };
        engine.check_l3_threshold(&d1.task.id, &sid1, &t3.id, &u_high_ctx);
        engine.check_l3_threshold(&d1.task.id, &sid1, &t3.id, &u_high_ctx);
        let detail_after = lock(&store).task_detail(&d1.task.id).unwrap();
        let threshold_notices: Vec<_> = detail_after
            .items
            .iter()
            .filter(|i| i.kind == ItemKind::Notice && i.payload.get("type").and_then(Value::as_str) == Some("context_threshold"))
            .collect();
        assert_eq!(threshold_notices.len(), 1);
        assert_eq!(threshold_notices[0].payload["window_tokens"], json!(258_400));
        assert_eq!(threshold_notices[0].payload["context_tokens"], json!(195_000));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ts01_codex_usage_tracks_calls_peak_and_real_window_without_false_alerts() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let dir = std::env::temp_dir().join(format!("dp-ts01-codex-{}", ids::new_id()));
        let e = Engine::new(store.clone(), dir.clone(), Arc::new(|_: EngineEvent| {}));
        let (sid, task_id) = {
            let mut s = lock(&store);
            let d = s.create_task(&NewTask { scratch: true, ..Default::default() }).unwrap();
            (d.sessions[0].id.clone(), d.task.id)
        };
        let t1 = lock(&store).start_turn(&sid, TurnIntent::Start, "long work").unwrap();
        lock(&e.rt).turn_map.insert("et-1".into(), t1.id.clone());
        lock(&e.rt).threads.insert(
            "th-ts01".into(),
            ThreadCtx {
                session_id: sid.clone(),
                task_id: task_id.clone(),
                pending_turn: None,
                active: Some(("et-1".into(), t1.id.clone())),
                plan: None,
                knowledge: HashSet::new(),
                model: Some("unknown-custom-model".into()),
                effort: Some("medium".into()),
                overridden: false,
                usage_track: HashMap::new(),
                pds_fp: None,
                grafana_fp: None,
                connectors_fp: None,
                connectors_mounted: Vec::new(),
                read_only: false,
                runtime_mode: RuntimeMode::Auto,
                kb_mcp_url: None,
                agent_env_fp: String::new(),
                instruction_sources: Vec::new(),
            },
        );

        let emit = |total_in: i64, last_in: i64| {
            e.on_notification(
                "thread/tokenUsage/updated",
                &json!({
                    "threadId": "th-ts01",
                    "turnId": "et-1",
                    "tokenUsage": {
                        "modelContextWindow": 258_400,
                        "total": {"inputTokens": total_in, "cachedInputTokens": total_in - 1_000, "outputTokens": 2_000, "reasoningOutputTokens": 500, "totalTokens": total_in + 2_000},
                        "last": {"inputTokens": last_in, "cachedInputTokens": last_in - 500, "outputTokens": 200, "reasoningOutputTokens": 50, "totalTokens": last_in + 200}
                    }
                }),
            )
            .unwrap();
        };

        // 累计达 200 万，但单次占用 3.8 万（窗口 25.84 万）-> 不应触发提醒
        emit(38_000, 38_000);
        emit(1_000_000, 38_000);
        emit(2_000_000, 38_000);
        // 重复通知不重复计入 calls
        emit(2_000_000, 38_000);

        let d1 = lock(&store).task_detail(&task_id).unwrap();
        let u1 = d1.usage.iter().find(|u| u.turn_id == t1.id).unwrap();
        assert_eq!(u1.calls, 3);
        assert_eq!(u1.last_context, 38_000);
        assert_eq!(u1.peak_context, 38_000);
        assert_eq!(u1.context_window, Some(258_400));
        assert_eq!(u1.input, 2_000_000);
        assert!(
            !d1.items
                .iter()
                .any(|i| i.kind == ItemKind::Notice && i.payload["type"] == "context_threshold"),
            "累计 200 万单次 3.8 万不应误报"
        );

        // 单次占用升至 195,000（75.4% of 258,400）-> 触发一次提醒，但不中断任务
        emit(2_195_000, 195_000);
        emit(2_400_000, 205_000);
        let d2 = lock(&store).task_detail(&task_id).unwrap();
        let u2 = d2.usage.iter().find(|u| u.turn_id == t1.id).unwrap();
        assert_eq!(u2.calls, 5);
        assert_eq!(u2.last_context, 205_000);
        assert_eq!(u2.peak_context, 205_000);
        let notices: Vec<_> = d2
            .items
            .iter()
            .filter(|i| i.kind == ItemKind::Notice && i.payload["type"] == "context_threshold")
            .collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].payload["window_tokens"], json!(258_400));
        assert!(!lock(&e.rt).interrupt_requested.contains(&task_id), "Token 用量只做账单展示，绝不做闸门拦截");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opus_1m_context_window_avoids_87pct_false_alarm_and_unknown_falls_back() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let dir = std::env::temp_dir().join(format!("dp-opus-1m-{}", ids::new_id()));
        let e = Engine::new(store.clone(), dir.clone(), Arc::new(|_: EngineEvent| {}));
        let (sid, task_id) = {
            let mut s = lock(&store);
            let d = s.create_task(&NewTask { scratch: true, ..Default::default() }).unwrap();
            (d.sessions[0].id.clone(), d.task.id)
        };
        let t1 = lock(&store).start_turn(&sid, TurnIntent::Start, "opus full audit").unwrap();

        // 复现真实误报场景：Opus 单次上下文 175,436 tokens（未报窗口或误报 200,000）
        // 真实窗口应按模型配置为 1,000,000（17.54%，约 17%），绝不应触发 87% 阈值误报
        for reported in [None, Some(200_000), Some(1_000_000)] {
            let u = devpulse_core::model::TurnUsage {
                turn_id: t1.id.clone(),
                model: Some("claude-opus-4-6".into()),
                effort: Some("high".into()),
                input: 175_436,
                cached: 160_000,
                output: 1_200,
                reasoning: 0,
                total: 176_636,
                calls: 6,
                last_context: 175_436,
                peak_context: 175_436,
                context_window: reported,
                cache_write: None,
            };
            e.check_l3_threshold(&task_id, &sid, &t1.id, &u);
        }
        let d_mid = lock(&store).task_detail(&task_id).unwrap();
        assert_eq!(
            d_mid
                .items
                .iter()
                .filter(|i| i.kind == ItemKind::Notice && i.payload["type"] == "context_threshold")
                .count(),
            0,
            "Opus 175,436 / 1,000,000 = 17.54%，不得误报 87% 阈值"
        );

        // 当 Opus 真正达到 760,000 / 1,000,000（76%）时才触发提醒，且分母为 1,000,000
        let u_real_high = devpulse_core::model::TurnUsage {
            turn_id: t1.id.clone(),
            model: Some("claude-opus-4-6".into()),
            effort: Some("high".into()),
            input: 760_000,
            cached: 700_000,
            output: 2_000,
            reasoning: 0,
            total: 762_000,
            calls: 20,
            last_context: 760_000,
            peak_context: 760_000,
            context_window: None,
            cache_write: None,
        };
        e.check_l3_threshold(&task_id, &sid, &t1.id, &u_real_high);
        let d_high = lock(&store).task_detail(&task_id).unwrap();
        let notices: Vec<_> = d_high
            .items
            .iter()
            .filter(|i| i.kind == ItemKind::Notice && i.payload["type"] == "context_threshold")
            .collect();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].payload["percent"], json!(76));
        assert_eq!(notices[0].payload["window_tokens"], json!(1_000_000));

        // 未知模型无上报窗口时走 128,000 兜底
        let (sid2, task_id2) = {
            let mut s = lock(&store);
            let d = s.create_task(&NewTask { scratch: true, ..Default::default() }).unwrap();
            (d.sessions[0].id.clone(), d.task.id)
        };
        let t2 = lock(&store).start_turn(&sid2, TurnIntent::Start, "unknown model").unwrap();
        let u_unknown = devpulse_core::model::TurnUsage {
            turn_id: t2.id.clone(),
            model: Some("my-custom-unknown-llm".into()),
            effort: None,
            input: 100_000,
            cached: 0,
            output: 500,
            reasoning: 0,
            total: 100_500,
            calls: 3,
            last_context: 100_000,
            peak_context: 100_000,
            context_window: None,
            cache_write: None,
        };
        e.check_l3_threshold(&task_id2, &sid2, &t2.id, &u_unknown);
        let d_unk = lock(&store).task_detail(&task_id2).unwrap();
        let unk_notices: Vec<_> = d_unk
            .items
            .iter()
            .filter(|i| i.kind == ItemKind::Notice && i.payload["type"] == "context_threshold")
            .collect();
        assert_eq!(unk_notices.len(), 1);
        assert_eq!(unk_notices[0].payload["window_tokens"], json!(128_000));
        assert_eq!(unk_notices[0].payload["percent"], json!(78));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ts01_ts02_ts03_claude_readonly_exec_dedup_and_effort_work_across_restart() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("dp-ts123-{}", ids::new_id()));
        let repo_dir = dir.join("repo");
        let data_dir = dir.join("data");
        std::fs::create_dir_all(repo_dir.join(".ai")).unwrap();
        std::fs::create_dir_all(repo_dir.join("docs")).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(
            repo_dir.join(".ai/AGENT_RULES.md"),
            "---\ncategory: rule\n---\n# 必读总规范\n\n所有接口返回统一错误码。\n",
        )
        .unwrap();
        std::fs::write(
            repo_dir.join("docs/auth.md"),
            "---\ncategory: architecture\ntags: [登录, 认证]\n---\n# 登录模块架构\n\n登录入口在 src/auth.rs。\n",
        )
        .unwrap();

        let log_file = dir.join("invocations.jsonl");
        let claude_script = dir.join("mock-claude-ts.py");
        std::fs::write(
            &claude_script,
            format!(
                r#"#!/usr/bin/env python3
import os, sys, json
log_file = {log_file:?}
args = sys.argv[1:]
model = args[args.index("--model")+1] if "--model" in args else "claude-sonnet-4-6"
mode = args[args.index("--permission-mode")+1] if "--permission-mode" in args else "default"
pid = os.getpid()
print(json.dumps({{"type":"system","subtype":"init","session_id":"cl-ts-1","model":model}}), flush=True)
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    ty = msg.get("type")
    if ty == "control_request":
        rid = msg.get("request_id")
        req = msg.get("request") or {{}}
        if req.get("subtype") == "set_permission_mode":
            mode = req.get("mode", mode)
        print(json.dumps({{"type":"control_response","response":{{"subtype":"success","request_id":rid}}}}), flush=True)
        continue
    if ty == "user":
        prompt = msg.get("message", {{}}).get("content", "")
        with open(log_file, "a") as f:
            f.write(json.dumps({{"args": args, "prompt": prompt, "mode": mode, "pid": pid}}, ensure_ascii=False) + "\n")
        # 连续 3 次单次调用（每次上下文 <= 40,000），但 result 累计 input 为 180,000（不应触发 75% 阈值）
        for ctx in [20000, 35000, 40000]:
            print(json.dumps({{"type":"assistant","message":{{"model":model,"content":[{{"type":"text","text":"step"}}],"usage":{{"input_tokens":ctx,"cache_read_input_tokens":0,"output_tokens":50}}}}}}), flush=True)
        print(json.dumps({{"type":"result","subtype":"success","is_error":False,"result":"done","session_id":"cl-ts-1","usage":{{"input_tokens":180000,"cache_read_input_tokens":120000,"output_tokens":150}},"modelUsage":{{model:{{"contextWindow":200000}}}}}}), flush=True)
"#,
                log_file = log_file.to_string_lossy()
            ),
        )
        .unwrap();
        let mut perm = std::fs::metadata(&claude_script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&claude_script, perm).unwrap();

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let proj = lock(&store)
            .add_project("demo-ts", &repo_dir.to_string_lossy(), None)
            .unwrap();
        let engine = Engine::new(store.clone(), data_dir.clone(), Arc::new(|_: EngineEvent| {}));
        engine
            .agents_save(AgentConfig {
                id: "claude".into(),
                name: "Claude Code".into(),
                vendor: "Anthropic".into(),
                builtin: true,
                enabled: true,
                driver: DriverKind::ClaudeStream,
                explorer_tier: None,
                command: Some(claude_script.to_string_lossy().into_owned()),
                args: vec![],
                default_model: Some("claude-sonnet-4-6".into()),
                default_effort: None,
                custom_models: vec![],
            })
            .unwrap();

        let wait_idle = |eng: Arc<Engine>| async move {
            for _ in 0..100 {
                if !eng.has_active_turns() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };

        // 第 1 轮：只读分析（飞书提单：确认后再执行）
        let created = engine
            .create_task(
                NewTask {
                    source: Some(devpulse_core::model::TaskSource::feishu(None, None)),
                    project_id: Some(proj.project.id.clone()),
                    in_place: true,
                    engine: Some("claude".into()),
                    ..Default::default()
                },
                DispatchInput {
                    text: "帮我排查登录认证问题".into(),
                    read_only: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let tid = created.task.id.clone();
        wait_idle(engine.clone()).await;

        // 模拟应用重启：用同一个 SQLite Store 重建全新 Engine 实例（内存状态全清）
        engine.shutdown().await;
        let engine2 = Engine::new(store.clone(), data_dir.clone(), Arc::new(|_: EngineEvent| {}));

        // 第 2 轮：点「开始执行」（read_only = false）
        engine2
            .dispatch(
                &tid,
                DispatchInput {
                    text: "确认方案，开始执行修改登录模块".into(),
                    read_only: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        wait_idle(engine2.clone()).await;

        // 第 3 轮：再次切回只读分析（read_only = true）
        engine2
            .dispatch(
                &tid,
                DispatchInput {
                    text: "只读复核刚才改动".into(),
                    read_only: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        wait_idle(engine2.clone()).await;

        // 第 4 轮：fresh_context -> 应重新注入 L0/L1
        engine2
            .dispatch(
                &tid,
                DispatchInput {
                    text: "新上下文排查登录问题".into(),
                    intent: Some("fresh_context".into()),
                    read_only: false,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        wait_idle(engine2.clone()).await;

        let raw_logs = std::fs::read_to_string(&log_file).unwrap();
        let calls: Vec<Value> = raw_logs.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(calls.len(), 4);

        let args_of = |i: usize| -> Vec<String> {
            calls[i]["args"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect()
        };
        let prompt_of = |i: usize| -> String { calls[i]["prompt"].as_str().unwrap().to_string() };

        // 验证 P0 + TS-02 + INJ-01/02：第 1 轮为 Claude(Tier-A) 只读定位（Locate），系统提示不含“严禁修改任何文件”且 L0 = 0；
        // P0 锁死 --disallowedTools 不随只读阶段加入 Edit/Write/NotebookEdit（改由 can_use_tool 硬拦截）。
        let a0 = args_of(0);
        let sys_idx = a0.iter().position(|x| x == "--append-system-prompt").expect("首轮应带系统提示");
        assert!(!a0[sys_idx + 1].contains("严禁修改任何文件"), "只读说明不得写入系统提示词");
        assert!(a0.windows(2).any(|w| w == ["--input-format", "stream-json"]));
        assert!(a0.windows(2).any(|w| w == ["--permission-prompt-tool", "stdio"]));
        assert!(a0.windows(2).any(|w| w == ["--permission-mode", "plan"]));
        assert!(!a0.iter().any(|x| x == "--disallowedTools"), "P0：只读轮不得把 Edit/Write 塞进 --disallowedTools 破坏缓存");
        assert!(a0.windows(2).any(|w| w == ["--effort", "low"]), "只读分析默认降推理强度为 low");
        assert!(a0.windows(2).any(|w| w == ["--model", "claude-sonnet-4-6"]), "不换小模型");
        assert_eq!(calls[0]["mode"].as_str(), Some("plan"));
        assert!(prompt_of(0).contains("只读分析定位"));
        // Skills 范式：首轮注入一次项目静态前缀（未覆盖硬规范 + 静态标题目录）
        assert!(prompt_of(0).contains("必读总规范"), "首轮应注入未被原生文件覆盖的 L0 硬规范");

        // 验证 P0 + TS-02 + TS-03：第 2 轮（重启后开始执行 StandardEdit）走 --resume、不带 --append-system-prompt、
        // --disallowedTools 仍为空（跨阶段一致）、同会话锁首轮 effort=low，且首轮已注入静态前缀不再重发
        let a1 = args_of(1);
        assert!(a1.windows(2).any(|w| w == ["--resume", "cl-ts-1"]));
        assert!(!a1.iter().any(|x| x == "--append-system-prompt"), "续接轮不得改写系统提示词");
        assert!(!a1.iter().any(|x| x == "--disallowedTools"), "跨阶段 --disallowedTools 保持一致");
        assert!(a1.windows(2).any(|w| w == ["--permission-mode", "acceptEdits"]));
        assert!(a1.windows(2).any(|w| w == ["--effort", "low"]), "P0：同会话锁首轮 effort=low 保护缓存");
        assert_eq!(calls[1]["mode"].as_str(), Some("acceptEdits"));
        assert!(prompt_of(1).contains("已解除只读限制"));
        assert!(!prompt_of(1).contains("必读总规范"), "TS-03：重启后追问已注入的 L0 不得重发");

        // 验证 P0 长驻复用 + set_permission_mode 热切：第 3 轮在同 Engine 实例内切回只读，复用同一子进程 PID！
        assert_eq!(calls[2]["pid"], calls[1]["pid"], "P0：第 3 轮必须复用第 2 轮的长驻 Claude 进程，不重新拉起");
        assert_eq!(calls[2]["mode"].as_str(), Some("plan"), "P0：第 3 轮通过 set_permission_mode 热切回 plan");
        assert!(prompt_of(2).contains("只读分析定位"));
        assert!(!prompt_of(2).contains("必读总规范"), "TS-03：已注入的 L0 不得重发");

        // 验证 TS-03 + fresh_context：第 4 轮 fresh_context 新开进程、重算 effort=medium 并重新注入 L0/L1
        let a3 = args_of(3);
        assert_ne!(calls[3]["pid"], calls[2]["pid"], "fresh_context 应新起独立进程");
        assert!(a3.windows(2).any(|w| w == ["--effort", "medium"]), "fresh_context 重算新会话 effort");
        assert!(prompt_of(3).contains("必读总规范"), "fresh_context 应重新注入 L0");

        // 验证 TS-01：第 1 轮 result 累计 input 300k/180k 但单次仅 40k，calls=3、last_context=40000、不误报 75%
        let detail = lock(&store).task_detail(&tid).unwrap();
        let u0 = detail.usage.iter().find(|u| u.turn_id == detail.turns[0].id).unwrap();
        assert_eq!(u0.calls, 3);
        assert_eq!(u0.last_context, 40_000);
        assert_eq!(u0.peak_context, 40_000);
        assert_eq!(u0.context_window, Some(200_000));
        assert!(
            !detail
                .items
                .iter()
                .any(|i| i.kind == ItemKind::Notice && i.payload["type"] == "context_threshold"),
            "TS-01：result 累计值不得触发 75% 误报"
        );

        engine2.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn behavioral_guardrails_pause_on_stall_and_stop_readonly_at_25_and_40() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("dp-guardrail-e2e-{}", ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();

        // Mock Stream CLI（双向 stream-json）：根据 prompt 模拟 (A) 连续同报错打转 或 (B) 只读分析 45 次工具调用
        let script = dir.join("mock-claude-guard.py");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import sys, json, time
print(json.dumps({"type":"system","subtype":"init","session_id":"cl-g-1","model":"claude-sonnet-4-6"}), flush=True)
prompt = ""
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    if msg.get("type") == "user":
        prompt = msg.get("message", {}).get("content", "")
        break
if "MODE_STALL" in prompt:
    for i in range(1, 10):
        tid = f"t-err-{i}"
        print(json.dumps({"type":"assistant","message":{"model":"claude-sonnet-4-6","content":[{"type":"tool_use","id":tid,"name":"Bash","input":{"command":f"cargo test step_{i}"}}]}}), flush=True)
        print(json.dumps({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":tid,"is_error":True,"content":f"error[E0425]: cannot find value x at src/main.rs:{i}:5"}]}}), flush=True)
        time.sleep(0.03)
    time.sleep(2)
elif "MODE_RO_LIMIT" in prompt:
    print(json.dumps({"type":"assistant","message":{"model":"claude-sonnet-4-6","content":[{"type":"text","text":"初步定位：入口在 src/router.rs"}]}}), flush=True)
    for i in range(1, 50):
        tid = f"t-ro-{i}"
        print(json.dumps({"type":"assistant","message":{"model":"claude-sonnet-4-6","content":[{"type":"tool_use","id":tid,"name":"Read","input":{"file_path":f"src/file_{i}.rs"}}]}}), flush=True)
        print(json.dumps({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":tid,"is_error":False,"content":"ok"}]}}), flush=True)
        time.sleep(0.015)
    time.sleep(2)
"#,
        )
        .unwrap();
        let mut perm = std::fs::metadata(&script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&script, perm).unwrap();

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));
        engine
            .agents_save(AgentConfig {
                id: "claude".into(),
                name: "Claude Code".into(),
                vendor: "Anthropic".into(),
                builtin: true,
                enabled: true,
                driver: DriverKind::ClaudeStream,
                explorer_tier: None,
                command: Some(script.to_string_lossy().into_owned()),
                args: vec![],
                default_model: Some("claude-sonnet-4-6".into()),
                default_effort: None,
                custom_models: vec![],
            })
            .unwrap();

        let wait_idle = |eng: Arc<Engine>| async move {
            // 空闲即返回；上限放宽到 30 秒，机器满载时模拟脚本也跑得完
            for _ in 0..1200 {
                if !eng.has_active_turns() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        };

        // 场景 A：无进展检测（连续 3 次同报错）自动暂停并置任务为 Attention 询问用户
        let d_stall = engine
            .create_task(
                NewTask { scratch: true, engine: Some("claude".into()), ..Default::default() },
                DispatchInput { text: "MODE_STALL".into(), ..Default::default() },
            )
            .await
            .unwrap();
        wait_idle(engine.clone()).await;
        let after_stall = lock(&store).task_detail(&d_stall.task.id).unwrap();
        assert_eq!(after_stall.task.status, TaskStatus::Attention, "无进展暂停应置为待处理询问用户");
        assert_eq!(after_stall.turns[0].status, TurnStatus::Interrupted);
        assert_eq!(after_stall.turns[0].failure_kind.as_deref(), Some("guardrail_stall"));
        assert!(
            after_stall
                .items
                .iter()
                .any(|i| i.kind == ItemKind::Notice && i.payload["type"] == "guardrail_paused" && i.payload["reason"] == "stall_detected")
        );

        // 场景 B：只读分析 25 次要求收尾、40 次硬停并保留已有结论
        let d_ro = engine
            .create_task(
                NewTask { scratch: true, engine: Some("claude".into()), ..Default::default() },
                DispatchInput { text: "MODE_RO_LIMIT".into(), read_only: true, ..Default::default() },
            )
            .await
            .unwrap();
        wait_idle(engine.clone()).await;
        let after_ro = lock(&store).task_detail(&d_ro.task.id).unwrap();
        assert_eq!(after_ro.task.status, TaskStatus::Attention, "只读达 40 次停止应置为待处理供用户确认");
        assert_eq!(after_ro.turns[0].status, TurnStatus::Interrupted);
        assert_eq!(after_ro.turns[0].failure_kind.as_deref(), Some("guardrail_readonly_limit"));
        assert!(
            after_ro
                .items
                .iter()
                .any(|i| i.kind == ItemKind::AgentMessage && i.payload["text"].as_str().is_some_and(|t| t.contains("src/router.rs"))),
            "停止时必须保留已有分析结论"
        );
        assert!(
            after_ro
                .items
                .iter()
                .any(|i| i.kind == ItemKind::Notice && i.payload["type"] == "guardrail_notice" && i.payload["reason"] == "readonly_wrap_up" && i.payload["tool_calls"] == 25)
        );
        assert!(
            after_ro
                .items
                .iter()
                .any(|i| i.kind == ItemKind::Notice && i.payload["type"] == "guardrail_paused" && i.payload["reason"] == "readonly_call_limit" && i.payload["tool_calls"] == 40)
        );

        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn task_timeout_guardrail_notifies_without_interrupting_and_cleans_up_on_finish() {
        let dir = std::env::temp_dir().join(format!("dp-timeout-{}", ids::new_id()));
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let events: Arc<Mutex<Vec<EngineEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let ev_buf = events.clone();
        let engine = Engine::new(
            store.clone(),
            dir.clone(),
            Arc::new(move |ev| lock(&ev_buf).push(ev)),
        );

        let d = lock(&store)
            .create_task(&NewTask { scratch: true, ..Default::default() })
            .unwrap();
        let sid = d.sessions[0].id.clone();
        let t1 = lock(&store).start_turn(&sid, TurnIntent::Start, "slow job").unwrap();
        engine.begin_turn_guard_inner(&d.task.id, &sid, &t1.id, false, Some(30));
        tokio::time::sleep(Duration::from_millis(80)).await;

        let detail = lock(&store).task_detail(&d.task.id).unwrap();
        assert!(
            detail
                .items
                .iter()
                .any(|i| i.kind == ItemKind::Notice && i.payload["type"] == "guardrail_timeout"),
            "超时后应追加 guardrail_timeout 提醒"
        );
        assert!(
            !lock(&engine.rt).interrupt_requested.contains(&d.task.id),
            "时长上限只发超时提醒，不强杀任务"
        );
        assert!(
            lock(&events)
                .iter()
                .any(|e| matches!(e, EngineEvent::Notify { title, .. } if title.contains("超时提醒")))
        );

        // 回合结束时自动清理定时器
        engine.finish_turn(&d.task.id, &sid, &t1.id, TurnStatus::Completed, None).unwrap();
        assert!(!lock(&engine.rt).turn_timeouts.contains_key(&t1.id));
        assert!(!lock(&engine.rt).turn_guards.contains_key(&t1.id));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn finish_turn_emits_commit_split_hint_when_cross_module_or_over_threshold() {
        let dir = std::env::temp_dir().join(format!("dp-split-finish-{}", ids::new_id()));
        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join("src/auth")).unwrap();
        std::fs::create_dir_all(repo.join("src/billing")).unwrap();
        git::run(&repo, &["init", "-q", "-b", "main"]).unwrap();
        git::run(&repo, &["config", "user.email", "t@example.com"]).unwrap();
        git::run(&repo, &["config", "user.name", "T"]).unwrap();
        std::fs::write(repo.join("package.json"), "{}").unwrap();
        std::fs::write(repo.join("src/auth/a.ts"), "export const a = 1;\n").unwrap();
        std::fs::write(repo.join("src/billing/b.ts"), "export const b = 1;\n").unwrap();
        git::run(&repo, &["add", "."]).unwrap();
        git::run(&repo, &["commit", "-qm", "feat: init"]).unwrap();

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_| {}));
        let proj = lock(&store).add_project("split-demo", &repo.to_string_lossy(), None).unwrap();
        let d = lock(&store)
            .create_task(&NewTask {
                project_id: Some(proj.project.id.clone()),
                in_place: true,
                title: Some("测试拆分提示".into()),
                ..Default::default()
            })
            .unwrap();
        let sid = d.sessions[0].id.clone();
        lock(&store)
            .set_session_workspace(&sid, &repo.to_string_lossy(), Some("main"), None)
            .unwrap();

        // 1. 单模块少量未提交改动：不发出 commit_split_hint
        std::fs::write(repo.join("src/auth/a.ts"), "export const a = 2;\n").unwrap();
        let t1 = lock(&store).start_turn(&sid, TurnIntent::Start, "small change").unwrap();
        engine.finish_turn(&d.task.id, &sid, &t1.id, TurnStatus::Completed, None).unwrap();
        let det1 = lock(&store).task_detail(&d.task.id).unwrap();
        assert!(
            !det1.items.iter().any(|i| i.kind == ItemKind::Notice && i.payload["type"] == "commit_split_hint"),
            "单模块少量改动不应弹出拆分提交提示"
        );

        // 2. 跨多模块未提交改动：完成时自动追加 commit_split_hint
        std::fs::write(repo.join("src/billing/b.ts"), "export const b = 2;\n").unwrap();
        let t2 = lock(&store).start_turn(&sid, TurnIntent::FollowUp, "cross module").unwrap();
        engine.finish_turn(&d.task.id, &sid, &t2.id, TurnStatus::Completed, None).unwrap();
        let det2 = lock(&store).task_detail(&d.task.id).unwrap();
        let hint = det2
            .items
            .iter()
            .find(|i| i.turn_id == t2.id && i.kind == ItemKind::Notice && i.payload["type"] == "commit_split_hint")
            .expect("跨多模块未提交改动完成时应追加 commit_split_hint");
        assert_eq!(hint.payload["cross_module"], true);
        assert_eq!(hint.payload["module_count"], 2);

        // 3. 单模块超文件阈值（> 8）：完成时同样追加 commit_split_hint
        git::run(&repo, &["checkout", "--", "src/billing/b.ts"]).unwrap();
        for i in 1..=commit_flow::SPLIT_COMMIT_FILE_THRESHOLD {
            std::fs::write(repo.join(format!("src/auth/extra_{i}.ts")), format!("export const x{i} = {i};\n")).unwrap();
        }
        let t3 = lock(&store).start_turn(&sid, TurnIntent::FollowUp, "many files").unwrap();
        engine.finish_turn(&d.task.id, &sid, &t3.id, TurnStatus::Completed, None).unwrap();
        let det3 = lock(&store).task_detail(&d.task.id).unwrap();
        let hint3 = det3
            .items
            .iter()
            .find(|i| i.turn_id == t3.id && i.kind == ItemKind::Notice && i.payload["type"] == "commit_split_hint")
            .expect("超文件阈值完成时应追加 commit_split_hint");
        assert_eq!(hint3.payload["over_file_threshold"], true);
        assert_eq!(hint3.payload["cross_module"], false);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dispatch_instructions_stay_model_invariant_and_coauthor_moves_to_user_tail() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let dir = std::env::temp_dir().join(format!("dp-coauthor-instr-{}", ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let engine = Engine::new(store.clone(), dir.clone(), Arc::new(|_| {}));

        assert!(project::BASE_PROMPT.contains("Co-authored-by:"));
        assert!(project::BASE_PROMPT.contains("@devpulse.local"));

        let codex_cfg = AgentConfig::from_builtin(agents::builtin_spec("codex").unwrap(), true);
        let agy_cfg = AgentConfig::from_builtin(agents::builtin_spec("antigravity").unwrap(), true);
        let codex_instr = engine.instructions_for_agent(None, Some(&codex_cfg), Some("gpt-5.4"));
        let agy_instr = engine.instructions_for_agent(None, Some(&agy_cfg), Some("gemini-4-neon-high"));

        // P1：developerInstructions 跨 Agent / 跨模型完全一致，不含随模型抖动的署名行
        assert_eq!(codex_instr, agy_instr);
        assert!(!codex_instr.contains("Co-authored-by: Codex / gpt-5.4"));
        assert!(!agy_instr.contains("antigravity-neon@devpulse.local"));

        // 只读阶段不注入署名提示；执行阶段放用户消息尾部并解析对应模型署名
        assert!(engine.coauthor_user_tail_hint(Some(&codex_cfg), Some("gpt-5.4"), true).is_none());
        let codex_tail = engine
            .coauthor_user_tail_hint(Some(&codex_cfg), Some("gpt-5.4"), false)
            .unwrap();
        assert!(codex_tail.starts_with(coauthor::COAUTHOR_PROMPT_TAG));
        assert!(codex_tail.contains("Co-authored-by: Codex / gpt-5.4 <noreply@openai.com>"));

        let agy_tail = engine
            .coauthor_user_tail_hint(Some(&agy_cfg), Some("gemini-4-neon-high"), false)
            .unwrap();
        assert!(agy_tail.contains("Co-authored-by: Antigravity / Gemini Neon (High) <antigravity-neon@devpulse.local>"));

        let oc_cfg = AgentConfig::from_builtin(agents::builtin_spec("opencode").unwrap(), true);
        let oc_tail = engine.coauthor_user_tail_hint(Some(&oc_cfg), None, false).unwrap();
        assert!(oc_tail.contains("Co-authored-by: OpenCode <opencode@devpulse.local>"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prompt_order_snapshot_places_static_prefix_first_and_volatile_tail_last() {
        let files = vec![attach::Attachment {
            name: "spec.md".into(),
            path: "/tmp/spec.md".into(),
            kind: "file".into(),
            size: 128,
        }];
        let static_prefix = "<devpulse-kb-project-prefix>\n项目静态 L0 规范\n</devpulse-kb-project-prefix>";
        let dynamic_ctx = "<devpulse-knowledge>\n任务动态 L1 索引\n</devpulse-knowledge>";
        let arb = "<!-- devpulse:rule-arbitration -->\n本回合用户显式裁决";
        let phase = guardrail::format_execution_resume_prompt();
        let coauthor_tail = "<!-- devpulse:coauthor -->\nCo-authored-by: Codex <noreply@openai.com>\n</devpulse-coauthor>";

        // 1. Codex 多块顺序快照：静态前缀 → 动态索引 → 仲裁锚点 → 阶段说明 → 附件 → 用户正文 → 署名提示
        let codex_blocks = assemble_codex_user_inputs(
            Some(static_prefix),
            Some(dynamic_ctx),
            Some(arb),
            Some(&phase),
            &files,
            "请修复登录态刷新问题",
            Some(coauthor_tail),
        );
        let texts: Vec<&str> = codex_blocks
            .iter()
            .map(|v| v["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts.len(), 7);
        assert!(texts[0].starts_with(knowledge::STATIC_PREFIX_TAG));
        assert!(texts[1].starts_with(knowledge::INJECT_TAG));
        assert!(texts[2].starts_with(agents::dedup::RULE_ARBITRATION_TAG));
        assert!(texts[3].starts_with(guardrail::PHASE_PROMPT_TAG));
        assert!(texts[4].starts_with(attach::FILES_TAG));
        assert_eq!(texts[5], "请修复登录态刷新问题");
        assert!(texts[6].starts_with(coauthor::COAUTHOR_PROMPT_TAG));

        // compact_item 滤除所有内部注入块，仅保留用户真实正文
        let compacted = compact_item(&json!({"type": "userMessage", "content": codex_blocks}));
        let kept: Vec<&str> = compacted["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["text"].as_str().unwrap())
            .collect();
        assert_eq!(kept, vec!["请修复登录态刷新问题"]);

        // 2. ACP 首轮顺序快照：稳定系统指令 → 静态前缀 → 动态索引 → 仲裁锚点 → 阶段说明 → 附件 → 用户正文 → 署名提示
        let acp_prompt = assemble_text_user_prompt(
            Some("SYSTEM_BASE_PROMPT"),
            Some(static_prefix),
            Some(dynamic_ctx),
            Some(arb),
            Some(&phase),
            &files,
            "任务 A 正文",
            Some(coauthor_tail),
        );
        let markers = [
            "SYSTEM_BASE_PROMPT",
            knowledge::STATIC_PREFIX_TAG,
            knowledge::INJECT_TAG,
            agents::dedup::RULE_ARBITRATION_TAG,
            guardrail::PHASE_PROMPT_TAG,
            "附带文件：",
            "任务 A 正文",
            coauthor::COAUTHOR_PROMPT_TAG,
        ];
        let positions: Vec<usize> = markers
            .iter()
            .map(|m| acp_prompt.find(m).unwrap_or_else(|| panic!("缺少区块 {m}")))
            .collect();
        for w in positions.windows(2) {
            assert!(w[0] < w[1], "ACP 提示词区块顺序不符合静态前置/易变后置规范: {positions:?}");
        }

        // 3. Stream CLI 顺序快照 + 跨同项目不同任务静态前缀字节级一致
        let cli_a = assemble_text_user_prompt(
            None,
            Some(static_prefix),
            Some("<devpulse-knowledge>\n任务 A 索引\n</devpulse-knowledge>"),
            None,
            Some(&phase),
            &[],
            "任务 A 正文",
            Some(coauthor_tail),
        );
        let cli_b = assemble_text_user_prompt(
            None,
            Some(static_prefix),
            Some("<devpulse-knowledge>\n任务 B 索引\n</devpulse-knowledge>"),
            None,
            Some(&phase),
            &[],
            "任务 B 正文",
            Some(coauthor_tail),
        );
        assert!(cli_a.starts_with(static_prefix));
        assert!(cli_b.starts_with(static_prefix));
        assert!(cli_a.find(knowledge::STATIC_PREFIX_TAG).unwrap() < cli_a.find(knowledge::INJECT_TAG).unwrap());
        assert!(cli_a.find(knowledge::INJECT_TAG).unwrap() < cli_a.find(guardrail::PHASE_PROMPT_TAG).unwrap());
        assert!(cli_a.find(guardrail::PHASE_PROMPT_TAG).unwrap() < cli_a.find("任务 A 正文").unwrap());
        assert!(cli_a.find("任务 A 正文").unwrap() < cli_a.find(coauthor::COAUTHOR_PROMPT_TAG).unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn interrupt_force_kills_unresponsive_acp_process_tree_including_grandchild() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("dp-acp-cancel-{}", ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("grandchild.pid");
        let script = dir.join("stub-hung-acp.py");
        std::fs::write(
            &script,
            format!(
                r#"#!/usr/bin/env python3
import json, subprocess, sys, time
pid_file = {pid_file:?}
for line in sys.stdin:
    msg = json.loads(line)
    m = msg.get("method")
    mid = msg.get("id")
    if m == "initialize":
        print(json.dumps({{"jsonrpc": "2.0", "id": mid, "result": {{"protocolVersion": 1, "agentInfo": {{"name": "hung"}}}}}}), flush=True)
    elif m == "session/new":
        print(json.dumps({{"jsonrpc": "2.0", "id": mid, "result": {{"sessionId": "acp-hung-1"}}}}), flush=True)
    elif m == "session/prompt":
        p = subprocess.Popen(["sleep", "30"])
        with open(pid_file, "w") as f:
            f.write(str(p.pid))
        # 故意忽略 session/cancel 一直挂起
        time.sleep(30)
"#,
                pid_file = pid_file.to_string_lossy()
            ),
        )
        .unwrap();
        let mut perm = std::fs::metadata(&script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&script, perm).unwrap();

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.clone(), Arc::new(|_| {}));
        engine
            .agents_save(AgentConfig {
                id: "hung-acp".into(),
                name: "Hung ACP".into(),
                vendor: "Test".into(),
                builtin: false,
                enabled: true,
                driver: DriverKind::Acp,
                explorer_tier: None,
                command: Some(script.to_string_lossy().into_owned()),
                args: vec![],
                default_model: None,
                default_effort: None,
                custom_models: vec![],
            })
            .unwrap();

        let detail = engine
            .create_task(
                NewTask {
                    scratch: true,
                    engine: Some("hung-acp".into()),
                    ..Default::default()
                },
                DispatchInput::from("挂起测试".to_string()),
            )
            .await
            .unwrap();

        for _ in 0..100 {
            if pid_file.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let gpid = std::fs::read_to_string(&pid_file).unwrap().trim().to_string();
        assert!(!gpid.is_empty(), "mock ACP 应已派生 sleep 孙进程");

        // 触发取消（宽限 120ms），验证即使 Agent 忽略 session/cancel 也会强杀整个进程树并结算回合
        engine
            .interrupt_with_grace(&detail.task.id, Duration::from_millis(120))
            .await
            .unwrap();

        for _ in 0..80 {
            if !engine.has_active_turns() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert!(!engine.has_active_turns(), "强制清理后任务不应再处于活跃状态");

        tokio::time::sleep(Duration::from_millis(100)).await;
        let alive = std::process::Command::new("kill")
            .args(["-0", &gpid])
            .status()
            .is_ok_and(|s| s.success());
        assert!(!alive, "取消任务后残留孙进程 {gpid} 必须被彻底回收");

        let after = lock(&store).task_detail(&detail.task.id).unwrap();
        assert_eq!(after.turns[0].status, TurnStatus::Interrupted);
        assert_eq!(after.task.status, TaskStatus::Stopped);

        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn finish_turn_marks_quota_exhausted_and_suggests_alternative_agents() {
        let dir = std::env::temp_dir().join(format!("dp-quota-hint-{}", ids::new_id()));
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let events: Arc<Mutex<Vec<EngineEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let ev_buf = events.clone();
        let engine = Engine::new(
            store.clone(),
            dir.clone(),
            Arc::new(move |ev| lock(&ev_buf).push(ev)),
        );

        // 启用另一个备选 Agent（claude）
        engine.agents_toggle("claude", true).unwrap();

        let d = lock(&store)
            .create_task(&NewTask {
                scratch: true,
                engine: Some("codex".into()),
                ..Default::default()
            })
            .unwrap();
        let sid = d.sessions[0].id.clone();
        let t1 = lock(&store).start_turn(&sid, TurnIntent::Start, "实现登录").unwrap();

        engine
            .finish_turn(
                &d.task.id,
                &sid,
                &t1.id,
                TurnStatus::Failed,
                Some(("engine_error", "HTTP 429 usage_limit_reached: You have hit your usage limit. Resets at 23:00")),
            )
            .unwrap();

        let after = lock(&store).task_detail(&d.task.id).unwrap();
        assert_eq!(after.turns[0].status, TurnStatus::Failed);
        assert_eq!(after.turns[0].failure_kind.as_deref(), Some("quota_exhausted"));
        let fmsg = after.turns[0].failure_message.as_deref().unwrap_or("");
        assert!(fmsg.contains("额度已耗尽") && fmsg.contains("建议切换"), "fmsg={fmsg}");

        let notice = after
            .items
            .iter()
            .find(|i| i.kind == ItemKind::Notice && i.payload["type"] == "quota_exhausted")
            .expect("应追加 quota_exhausted 提示卡片");
        assert_eq!(notice.payload["agent"], "codex");
        assert!(notice.payload["resetHint"].as_str().unwrap_or("").contains("Resets at"));
        let suggested = notice.payload["suggestedAgents"].as_array().unwrap();
        assert!(
            suggested.iter().any(|a| a["id"] == "claude"),
            "应推荐其他已启用的备选 Agent（claude），实际：{suggested:?}"
        );
        assert!(
            !suggested.iter().any(|a| a["id"] == "codex"),
            "不应推荐已耗尽的当前 Agent"
        );
        assert!(
            lock(&events)
                .iter()
                .any(|e| matches!(e, EngineEvent::Notify { title, .. } if title.contains("额度已耗尽"))),
            "应触发额度耗尽系统通知"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_background_jobs_are_registered_and_finish_after_the_turn() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("dp-jobs-e2e-{}", ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("claude.py");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import sys, json, time, os
def out(o): print(json.dumps(o), flush=True)
def use(i, inp): out({"type":"assistant","message":{"content":[{"type":"tool_use","id":i,"name":"Bash","input":inp}]}})
def res(i, text, err, extra): out({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":i,"content":text,"is_error":err}]},"tool_use_result":extra})
log = os.path.join(os.getcwd(), "bg.log")
for raw in sys.stdin:
    if json.loads(raw).get("type") != "user":
        continue
    out({"type":"system","subtype":"init","session_id":"s"})
    use("fg", {"command":"false","description":"前台检查"})
    res("fg", "Exit code 2\nhi", True, "Error")
    use("bg", {"command":"make","description":"后台构建","run_in_background":True})
    open(log, "w").write("tick\n")
    out({"type":"system","subtype":"task_started","task_id":"b1","tool_use_id":"bg","is_backgrounded":True})
    res("bg", "Command running in background", False, {"backgroundTaskId":"b1","backgroundOutputPath":log})
    out({"type":"result","subtype":"success","result":"ok"})
    time.sleep(0.6)
    out({"type":"system","subtype":"task_notification","task_id":"b1","tool_use_id":"bg","status":"failed","summary":"x failed with exit code 3","duration_ms":600})
    out({"type":"system","subtype":"init","session_id":"s"})
    out({"type":"assistant","message":{"content":[{"type":"text","text":"后台构建失败"}]}})
    out({"type":"result","subtype":"success","result":"后台构建失败","origin":{"kind":"task-notification"}})
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));
        engine
            .agents_save(AgentConfig {
                id: "mock-claude".into(),
                name: "Mock".into(),
                vendor: "Test".into(),
                builtin: false,
                enabled: true,
                driver: DriverKind::ClaudeStream,
                explorer_tier: None,
                command: Some(script.to_string_lossy().into_owned()),
                args: vec![],
                default_model: None,
                default_effort: None,
                custom_models: vec![],
            })
            .unwrap();
        let d = engine
            .create_task(NewTask { scratch: true, engine: Some("mock-claude".into()), ..Default::default() }, "构建".to_string())
            .await
            .unwrap();
        let wait = |want: &'static str| {
            let (engine, id) = (engine.clone(), d.task.id.clone());
            async move {
                for _ in 0..100 {
                    let done = match want {
                        "turn" => lock(engine.store()).task_detail(&id).unwrap().turns[0].status == TurnStatus::Completed,
                        _ => engine.jobs_list(&id).unwrap().iter().all(|j| j.status != JobStatus::Running),
                    };
                    if done {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                panic!("等待 {want} 超时");
            }
        };
        wait("turn").await;
        let jobs = engine.jobs_list(&d.task.id).unwrap();
        assert_eq!(jobs.len(), 2);
        let bg = jobs.iter().find(|j| j.title == "后台构建").unwrap().clone();
        assert_eq!((bg.status, bg.background), (JobStatus::Running, true), "回合结束后后台任务仍在运行");
        assert_eq!(engine.job_output(&bg.id).unwrap().text, "tick\n");
        let fg = jobs.iter().find(|j| j.title == "前台检查").unwrap();
        assert_eq!((fg.status, fg.exit_code), (JobStatus::Failed, Some(2)));
        assert_eq!(engine.job_output(&fg.id).unwrap().text, "hi");

        wait("jobs").await;
        let bg = engine.job_output(&bg.id).unwrap();
        assert_eq!((bg.job.status, bg.job.exit_code, bg.text.as_str()), (JobStatus::Failed, Some(3), "tick\n"));
        tokio::time::sleep(Duration::from_millis(200)).await;
        let detail = lock(&store).task_detail(&d.task.id).unwrap();
        assert!(
            detail.items.iter().any(|i| i.payload["text"] == "后台构建失败"),
            "自动续跑的回复要留在会话里"
        );
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    fn fork_fixture(name: &str, script: &str) -> (PathBuf, PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("dp-{name}-{}", ids::new_id()));
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("a.txt"), "1").unwrap();
        fork_commit(&repo, true);
        let bin = dir.join("agent.py");
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, repo, bin)
    }

    #[cfg(unix)]
    fn fork_commit(at: &Path, init: bool) {
        if init {
            git::run(at, &["init", "-q"]).unwrap();
        }
        git::run(at, &["add", "-A"]).unwrap();
        git::run(at, &["-c", "user.name=T", "-c", "user.email=t@localhost", "commit", "-q", "-m", "c"]).unwrap();
    }

    #[cfg(unix)]
    async fn fork_wait(e: &Arc<Engine>, id: &str, n: usize) {
        for _ in 0..200 {
            let d = lock(e.store()).task_detail(id).unwrap();
            if d.turns.len() >= n && d.turns[n - 1].status == TurnStatus::Completed && d.sessions.iter().all(|s| s.status == SessionStatus::Idle) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("等待回合 {n} 结束超时");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fork_running_task_copies_ended_turns_into_isolated_worktree() {
        let (dir, repo, bin) = fork_fixture(
            "fork-e2e",
            r#"#!/usr/bin/env python3
import sys, json, os, time
a = sys.argv
log = os.path.join(os.path.dirname(os.path.abspath(a[0])), "log.jsonl")
model = a[a.index("--model")+1] if "--model" in a else "m-big"
for raw in sys.stdin:
    m = json.loads(raw)
    if m.get("type") != "user": continue
    c = m["message"]["content"]
    text = c if isinstance(c, str) else "\n".join(x.get("text","") for x in c)
    open(log, "a").write(json.dumps({"cwd":os.getcwd(),"model":model,"text":text})+"\n")
    print(json.dumps({"type":"system","subtype":"init","session_id":"s","model":model}), flush=True)
    if "慢慢来" in text: time.sleep(60)
    print(json.dumps({"type":"assistant","message":{"model":model,"content":[{"type":"text","text":"根因在缓存"}]}}), flush=True)
    print(json.dumps({"type":"result","subtype":"success","result":"ok","usage":{"input_tokens":5,"output_tokens":2}}), flush=True)
"#,
        );
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));
        engine
            .agents_save(AgentConfig {
                id: "mock-claude".into(),
                name: "Mock".into(),
                vendor: "Test".into(),
                builtin: false,
                enabled: true,
                driver: DriverKind::ClaudeStream,
                explorer_tier: None,
                command: Some(bin.to_string_lossy().into_owned()),
                args: vec![],
                default_model: None,
                default_effort: None,
                custom_models: vec![],
            })
            .unwrap();
        let pid = lock(&store).add_project("demo", &repo.to_string_lossy(), None).unwrap().project.id;
        let src = engine
            .create_task(
                NewTask { title: Some("查超时".into()), project_id: Some(pid), engine: Some("mock-claude".into()), ..Default::default() },
                "先定位".to_string(),
            )
            .await
            .unwrap();
        let id = src.task.id.clone();
        fork_wait(&engine, &id, 1).await;
        let src_cwd = PathBuf::from(lock(&store).current_session(&id).unwrap().cwd.unwrap());
        std::fs::write(src_cwd.join("a.txt"), "2").unwrap();
        fork_commit(&src_cwd, false);
        std::fs::write(src_cwd.join("dirty.txt"), "x").unwrap();
        engine.dispatch(&id, DispatchInput { text: "慢慢来".into(), ..Default::default() }).await.unwrap();
        let before = serde_json::to_value(lock(&store).task_detail(&id).unwrap()).unwrap();

        let f = engine.fork_task(&id).await.unwrap();
        let s = f.sessions[0].clone();
        let cwd = PathBuf::from(s.cwd.clone().unwrap());
        assert_eq!((f.task.title.as_str(), f.task.status), ("查超时（分叉）", TaskStatus::Done));
        assert_eq!((s.engine.as_str(), f.task.project_id.as_ref()), ("mock-claude", src.task.project_id.as_ref()));
        assert_eq!(f.turns.iter().map(|t| t.prompt.as_str()).collect::<Vec<_>>(), ["先定位"], "运行中的回合不带入");
        assert!(f.items.iter().any(|i| i.payload["text"].as_str().is_some_and(|t| t.contains("进行中的回合未包含"))));
        assert_ne!(cwd, src_cwd);
        assert_eq!(git::head_commit(&cwd), git::head_commit(&src_cwd), "基于来源当前提交");
        assert_eq!(std::fs::read_to_string(cwd.join("a.txt")).unwrap(), "2");
        assert!(!cwd.join("dirty.txt").exists());
        assert_ne!(s.branch, lock(&store).current_session(&id).unwrap().branch);
        assert_eq!(serde_json::to_value(lock(&store).task_detail(&id).unwrap()).unwrap(), before, "原会话不动且仍在运行");
        assert_eq!(f.fork.as_ref().unwrap().model.as_deref(), Some("m-big"));

        for (n, text) in [(2, "继续修"), (3, "再看看")] {
            engine.dispatch(&f.task.id, DispatchInput { text: text.into(), ..Default::default() }).await.unwrap();
            fork_wait(&engine, &f.task.id, n).await;
        }
        let log: Vec<Value> = std::fs::read_to_string(dir.join("log.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|v| Path::new(v["cwd"].as_str().unwrap()).canonicalize().unwrap() == cwd.canonicalize().unwrap())
            .collect();
        let sent = |i: usize| log[i]["text"].as_str().unwrap();
        assert_eq!(log.len(), 2);
        assert!(sent(0).contains("先定位") && sent(0).contains("根因在缓存") && sent(0).contains("继续修"));
        assert_eq!(log[0]["model"], "m-big", "沿用来源模型");
        assert!(!sent(1).contains(crate::fork::FORK_TAG), "历史只送一次");
        let d = lock(&store).task_detail(&f.task.id).unwrap();
        assert!(!d.items.iter().any(|i| i.payload.to_string().contains("devpulse:fork")), "附带的历史不落库为用户消息");

        let f2 = engine.fork_task(&f.task.id).await.unwrap();
        assert_eq!(f2.task.title, "查超时（分叉 2）");
        assert_eq!(f2.turns.len(), 3);

        let empty = lock(&store).create_task(&NewTask { scratch: true, ..Default::default() }).unwrap();
        let n = lock(&store).list_tasks().unwrap().len();
        assert!(engine.fork_task(&empty.task.id).await.is_err());
        assert_eq!(lock(&store).list_tasks().unwrap().len(), n, "失败不留下空任务");
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fork_codex_uses_native_thread_fork_and_falls_back_to_text() {
        let (dir, repo, bin) = fork_fixture(
            "fork-codex",
            r#"#!/usr/bin/env python3
import sys, json, os
here = os.path.dirname(os.path.abspath(sys.argv[0]))
def out(o): print(json.dumps(o), flush=True)
n = 0
for raw in sys.stdin:
    m = json.loads(raw)
    if "id" not in m or "method" not in m: continue
    k, p = m["method"], m.get("params") or {}
    open(os.path.join(here, "rpc.jsonl"), "a").write(json.dumps({"m":k,"p":p})+"\n")
    if k == "thread/fork" and os.path.exists(os.path.join(here, "nofork")):
        out({"id":m["id"],"error":{"code":-32600,"message":"turn not found"}}); continue
    if k in ("thread/start","thread/fork"):
        n += 1
        out({"id":m["id"],"result":{"thread":{"id":"th-%d"%n},"model":"gpt-x","reasoningEffort":"high"}})
    elif k == "turn/start":
        t = "turn-"+p["threadId"]
        out({"id":m["id"],"result":{"turn":{"id":t}}})
        out({"method":"turn/started","params":{"threadId":p["threadId"],"turn":{"id":t}}})
        out({"method":"item/completed","params":{"threadId":p["threadId"],"turnId":t,"item":{"id":"i"+t,"type":"agentMessage","text":"根因在缓存"}}})
        u = {"inputTokens":5,"cachedInputTokens":0,"outputTokens":1,"reasoningOutputTokens":0,"totalTokens":6}
        out({"method":"thread/tokenUsage/updated","params":{"threadId":p["threadId"],"turnId":t,"tokenUsage":{"total":u,"last":u}}})
        out({"method":"turn/completed","params":{"threadId":p["threadId"],"turn":{"id":t,"status":"completed"}}})
    else:
        out({"id":m["id"],"result":{"data":[]}})
"#,
        );
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));
        let mock = CodexBinary { path: bin, native: true, extra_path: vec![], env: vec![] };
        let (server, _init, rx) = AppServer::spawn_with_options(&mock, None, SpawnOptions::default()).await.unwrap();
        *lock(&engine.server_mcp_fp) = Some(engine.pds.load_config().normalized_env_var());
        *engine.server.lock().await = Some(server.clone());
        let me = engine.clone();
        tokio::spawn(async move { me.inbound_loop(server, rx).await });

        let pid = lock(&store).add_project("demo", &repo.to_string_lossy(), None).unwrap().project.id;
        let src = engine
            .create_task(NewTask { project_id: Some(pid), engine: Some("codex".into()), ..Default::default() }, "先定位".to_string())
            .await
            .unwrap();
        fork_wait(&engine, &src.task.id, 1).await;
        let calls = || -> Vec<Value> {
            std::fs::read_to_string(dir.join("rpc.jsonl")).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
        };
        let input_of = |v: &Value| v["p"]["input"].to_string();

        let a = engine.fork_task(&src.task.id).await.unwrap();
        engine.dispatch(&a.task.id, DispatchInput { text: "继续修".into(), ..Default::default() }).await.unwrap();
        fork_wait(&engine, &a.task.id, 2).await;
        let c = calls();
        let fork = c.iter().find(|v| v["m"] == "thread/fork").expect("走原生分叉");
        assert_eq!((fork["p"]["threadId"].as_str(), fork["p"]["lastTurnId"].as_str()), (Some("th-1"), Some("turn-th-1")));
        assert_eq!(fork["p"]["cwd"].as_str(), a.sessions[0].cwd.as_deref());
        assert_eq!(c.iter().filter(|v| v["m"] == "thread/start").count(), 1, "分叉不再新开线程");
        let turn = c.iter().rfind(|v| v["m"] == "turn/start").unwrap();
        assert_eq!((turn["p"]["threadId"].as_str(), turn["p"]["model"].as_str(), turn["p"]["effort"].as_str()), (Some("th-2"), Some("gpt-x"), Some("medium")));
        assert!(input_of(turn).contains("分叉而来") && !input_of(turn).contains("根因在缓存"), "原生历史不重复附带");
        let d = lock(&store).task_detail(&a.task.id).unwrap();
        assert_eq!(d.sessions[0].engine_thread_id.as_deref(), Some("th-2"));
        assert!(!d.fork.unwrap().pending);

        std::fs::write(dir.join("nofork"), "").unwrap();
        let b = engine.fork_task(&src.task.id).await.unwrap();
        engine.dispatch(&b.task.id, DispatchInput { text: "换个思路".into(), ..Default::default() }).await.unwrap();
        fork_wait(&engine, &b.task.id, 2).await;
        let c = calls();
        let turn = c.iter().rfind(|v| v["m"] == "turn/start").unwrap();
        assert_eq!(turn["p"]["threadId"], "th-3");
        assert!(input_of(turn).contains("根因在缓存") && input_of(turn).contains("换个思路"), "原生分叉失败时附带文字历史");
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn interrupt_during_preparation_marks_stopped_and_preserves_workspace() {
        let dir = std::env::temp_dir().join(format!("dp-prep-stop-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));

        let detail = lock(&store)
            .create_task(&NewTask {
                title: Some("准备中被终止".into()),
                scratch: true,
                engine: Some("codex".into()),
                ..Default::default()
            })
            .unwrap();
        let ws = dir.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("draft.txt"), "keep-me\n").unwrap();
        let sid = detail.sessions[0].id.clone();
        lock(&store)
            .set_session_workspace(&sid, &ws.to_string_lossy(), None, None)
            .unwrap();

        // 模拟准备阶段（无 engine_thread_id、无已建回合）触发终止
        engine.interrupt(&detail.task.id).await.unwrap();
        let after = lock(&store).task_detail(&detail.task.id).unwrap();
        assert_eq!(after.task.status, TaskStatus::Stopped, "终止必须标为已停止，绝不能误标完成");
        assert_eq!(after.sessions[0].status, SessionStatus::Idle);
        assert_eq!(std::fs::read_to_string(ws.join("draft.txt")).unwrap(), "keep-me\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn interrupt_single_codex_session_does_not_affect_other_active_session() {
        let dir = std::env::temp_dir().join(format!("dp-iso-stop-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));

        let ta = lock(&store)
            .create_task(&NewTask { title: Some("会话 A".into()), scratch: true, engine: Some("codex".into()), ..Default::default() })
            .unwrap();
        let tb = lock(&store)
            .create_task(&NewTask { title: Some("会话 B".into()), scratch: true, engine: Some("codex".into()), ..Default::default() })
            .unwrap();
        let sa = ta.sessions[0].id.clone();
        let sb = tb.sessions[0].id.clone();
        lock(&store).set_session_thread(&sa, "th-a").unwrap();
        lock(&store).set_session_thread(&sb, "th-b").unwrap();
        let turn_a = lock(&store).start_turn(&sa, TurnIntent::Start, "A").unwrap();
        let turn_b = lock(&store).start_turn(&sb, TurnIntent::Start, "B").unwrap();
        lock(&store).set_session_status(&sa, SessionStatus::Running).unwrap();
        lock(&store).set_session_status(&sb, SessionStatus::Running).unwrap();

        let make_ctx = |sid: String, tid: String, turn_id: String, eturn: &str| ThreadCtx {
            session_id: sid,
            task_id: tid,
            pending_turn: None,
            active: Some((eturn.into(), turn_id)),
            plan: None,
            knowledge: HashSet::new(),
            model: None,
            effort: None,
            overridden: false,
            usage_track: HashMap::new(),
            pds_fp: None,
            grafana_fp: None,
            connectors_fp: None,
            connectors_mounted: Vec::new(),
            read_only: false,
            runtime_mode: RuntimeMode::Auto,
            kb_mcp_url: None,
            agent_env_fp: String::new(),
            instruction_sources: Vec::new(),
        };
        {
            let mut rt = lock(&engine.rt);
            rt.threads.insert("th-a".into(), make_ctx(sa.clone(), ta.task.id.clone(), turn_a.id.clone(), "et-a"));
            rt.threads.insert("th-b".into(), make_ctx(sb.clone(), tb.task.id.clone(), turn_b.id.clone(), "et-b"));
        }

        // 无运行中的真实 app-server，interrupt 会走快速兜底结算（rpc_res.is_err()），仅终止会话 A
        engine.interrupt_with_grace(&ta.task.id, Duration::from_millis(20)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;

        let da = lock(&store).task_detail(&ta.task.id).unwrap();
        let db = lock(&store).task_detail(&tb.task.id).unwrap();
        assert_eq!(da.task.status, TaskStatus::Stopped);
        assert_eq!(da.turns[0].status, TurnStatus::Interrupted);
        assert_eq!(db.task.status, TaskStatus::Active, "其他会话不应被连带终止");
        assert_eq!(db.turns[0].status, TurnStatus::Running);
        assert!(lock(&engine.rt).threads.get("th-b").and_then(|t| t.active.as_ref()).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn empty_workspace_boot_failure_settles_zero_turn_task_instead_of_hanging() {
        let (dir, _repo, bin) = fork_fixture(
            "empty-ws-boot-fail",
            r#"#!/usr/bin/env python3
import sys, json
def out(o): print(json.dumps(o), flush=True)
for raw in sys.stdin:
    m = json.loads(raw)
    if "id" not in m or "method" not in m: continue
    if m["method"] == "initialize":
        out({"id": m["id"], "result": {"userAgent": "mock-codex"}})
    elif m["method"] == "thread/start":
        sys.stderr.write("mock auth failure\n")
        sys.stderr.flush()
        out({"id": m["id"], "error": {"code": -32000, "message": "authentication required"}})
    else:
        out({"id": m["id"], "result": {"data": []}})
"#,
        );
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let proj_id = {
            let mut st = lock(&store);
            let sp = st.upsert_team_space("https://hub.example.com", Some("t-boot"), "测试团队").unwrap();
            let p = st.upsert_hub_project(&sp.id, "hp-empty", "免仓库项目", None, None).unwrap();
            p.project.id
        };
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));
        let mock = CodexBinary { path: bin, native: true, extra_path: vec![], env: vec![] };
        let (server, _init, rx) = AppServer::spawn_with_options(&mock, None, SpawnOptions::default()).await.unwrap();
        *lock(&engine.server_mcp_fp) = Some(engine.pds.load_config().normalized_env_var());
        *engine.server.lock().await = Some(server.clone());
        let me = engine.clone();
        tokio::spawn(async move { me.inbound_loop(server, rx).await });

        // 免仓库（空工作区）新建任务：thread/start 报错时必须将 0 回合任务落盘为 boot_failed + Attention，绝不能永久卡死在 active
        let err = engine
            .create_task(
                NewTask { title: Some("空工作区启动失败".into()), project_id: Some(proj_id), engine: Some("codex".into()), ..Default::default() },
                "帮我分析原因".to_string(),
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("authentication required"), "unexpected err: {err}");

        let tasks = lock(&store).list_tasks().unwrap();
        assert_eq!(tasks.len(), 1);
        let detail = lock(&store).task_detail(&tasks[0].id).unwrap();
        assert_eq!(detail.task.status, TaskStatus::Attention, "启动失败不得遗留 active 状态");
        assert_eq!(detail.sessions[0].workspace_mode, WorkspaceMode::EmptyDir);
        assert_eq!(detail.turns.len(), 1);
        assert_eq!(detail.turns[0].status, TurnStatus::Failed);
        assert_eq!(detail.turns[0].failure_kind.as_deref(), Some("boot_failed"));
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn silent_output_watchdog_warns_and_auto_aborts_hung_turn() {
        let dir = std::env::temp_dir().join(format!("dp-silent-wd-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));

        let detail = lock(&store)
            .create_task(&NewTask { title: Some("静默卡死看门狗".into()), scratch: true, engine: Some("codex".into()), ..Default::default() })
            .unwrap();
        let sid = detail.sessions[0].id.clone();
        let turn = lock(&store).start_turn(&sid, TurnIntent::Start, "分析问题").unwrap();
        lock(&store).set_session_status(&sid, SessionStatus::Running).unwrap();

        // 100ms 预警、240ms 自动中止，绝不卡死 483 秒
        engine.begin_turn_guard_with_silent(&detail.task.id, &sid, &turn.id, true, None, Some((100, 240, 0)));

        for _ in 0..30 {
            let d = lock(&store).task_detail(&detail.task.id).unwrap();
            if d.turns[0].status == TurnStatus::Failed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        let after = lock(&store).task_detail(&detail.task.id).unwrap();
        assert_eq!(after.task.status, TaskStatus::Attention);
        assert_eq!(after.turns[0].status, TurnStatus::Failed);
        assert_eq!(after.turns[0].failure_kind.as_deref(), Some("silent_timeout"));
        assert!(
            after.items.iter().any(|i| i.kind == ItemKind::Notice && i.payload["reason"] == "silent_warn"),
            "中止前应先写入无输出预警 Notice"
        );
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// B3 回归：长命令执行中没有输出不算卡死；命令结束后恢复短时限；命令本身超过长时限才中止。
    #[tokio::test]
    async fn undelivered_approval_stays_pending_until_turn_ends() {
        let dir = std::env::temp_dir().join(format!("dp-appr-{}", ids::new_id()));
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));
        let d = lock(&store)
            .create_task(&NewTask { title: Some("审批".into()), scratch: true, engine: Some("claude".into()), ..Default::default() })
            .unwrap();
        let turn = lock(&store).start_turn(&d.sessions[0].id, TurnIntent::Start, "x").unwrap();
        lock(&engine.rt).approvals.insert("ap".into(), PendingApproval {
            rpc_id: json!(1),
            method: "claude/can_use_tool".into(),
            params: Value::Null,
            task_id: d.task.id.clone(),
            session_id: d.sessions[0].id.clone(),
            turn_id: turn.id.clone(),
            backend: ApprovalBackend::Claude(stream_cli::ClaudeApprovalResponder::for_test()),
            dangerous: false,
            danger_reason: None,
            desktop_only: false,
            force_human_by_plugin: false,
            bot_managed: false,
        });
        assert!(engine.respond_approval("ap", "accept").await.is_err());
        assert!(engine.approval_pending("ap"), "没送达时保留，可再次批准");
        lock(&store).finish_turn(&turn.id, TurnStatus::Completed, None).unwrap();
        assert!(engine.respond_approval("ap", "accept").await.is_err());
        assert!(!engine.approval_pending("ap"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn dispatch_rejects_while_task_has_pending_approval() {
        let dir = std::env::temp_dir().join(format!("dp-appr-disp-{}", ids::new_id()));
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));
        let d = lock(&store)
            .create_task(&NewTask { title: Some("Codex审批".into()), scratch: true, engine: Some("codex".into()), ..Default::default() })
            .unwrap();
        let turn = lock(&store).start_turn(&d.sessions[0].id, TurnIntent::Start, "run").unwrap();
        lock(&store).set_session_thread(&d.sessions[0].id, "thr-1").unwrap();
        {
            let mut rt = lock(&engine.rt);
            rt.threads.insert("thr-1".into(), ThreadCtx {
                task_id: d.task.id.clone(),
                session_id: d.sessions[0].id.clone(),
                active: Some(("eng-turn-1".into(), turn.id.clone())),
                pending_turn: None,
                model: None,
                effort: None,
                overridden: false,
                knowledge: HashSet::new(),
                usage_track: HashMap::new(),
                plan: None,
                read_only: false,
                runtime_mode: RuntimeMode::Auto,
                kb_mcp_url: None,
                pds_fp: None,
                grafana_fp: None,
                connectors_fp: None,
                connectors_mounted: Vec::new(),
                agent_env_fp: String::new(),
                instruction_sources: Vec::new(),
            });
            rt.approvals.insert("ap-codex".into(), PendingApproval {
                rpc_id: json!(1),
                method: "item/commandExecution/requestApproval".into(),
                params: json!({"command": "cargo test"}),
                task_id: d.task.id.clone(),
                session_id: d.sessions[0].id.clone(),
                turn_id: turn.id.clone(),
                backend: ApprovalBackend::Codex,
                dangerous: false,
                danger_reason: None,
                desktop_only: false,
                force_human_by_plugin: false,
                bot_managed: false,
            });
        }
        for intent in ["auto", "steer"] {
            let err = engine
                .dispatch(
                    &d.task.id,
                    DispatchInput {
                        text: "同意继续".into(),
                        intent: Some(intent.into()),
                        ..Default::default()
                    },
                )
                .await
                .expect_err("pending approval 时不得走 turn/steer 假成功");
            assert!(err.to_string().contains("待处理审批"), "unexpected err: {err}");
        }
        assert!(engine.approval_pending("ap-codex"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_workspace_prep_is_recorded_and_retry_prepares_again() {
        let (dir, repo, bin) = fork_fixture(
            "prep-retry",
            r#"#!/usr/bin/env python3
import sys, json
for raw in sys.stdin:
    m = json.loads(raw)
    if m.get("type") != "user": continue
    print(json.dumps({"type":"result","subtype":"success","result":"ok","session_id":"s"}), flush=True)
"#,
        );
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));
        engine
            .agents_save(AgentConfig {
                id: "mock-claude".into(),
                name: "Mock".into(),
                vendor: "Test".into(),
                builtin: false,
                enabled: true,
                driver: DriverKind::ClaudeStream,
                explorer_tier: None,
                command: Some(bin.to_string_lossy().into_owned()),
                args: vec![],
                default_model: None,
                default_effort: None,
                custom_models: vec![],
            })
            .unwrap();
        let pid = lock(&store).add_project("demo", &repo.to_string_lossy(), None).unwrap().project.id;
        let new = NewTask { project_id: Some(pid), engine: Some("mock-claude".into()), base_ref: Some("release-1".into()), ..Default::default() };
        assert!(engine.create_task(new, "修登录".to_string()).await.is_err());
        let task = lock(&store).list_tasks().unwrap().remove(0);
        let d = lock(&store).task_detail(&task.id).unwrap();
        assert_eq!((d.task.status, d.turns.len()), (TaskStatus::Attention, 1));
        assert_eq!((d.turns[0].prompt.as_str(), d.turns[0].failure_kind.as_deref()), ("修登录", Some("workspace_failed")));
        assert!(d.turns[0].failure_message.as_deref().unwrap().contains("release-1"));

        // 补上缺失的分支后原地重试，仍使用当初选定的基准
        git::run(&repo, &["branch", "release-1"]).unwrap();
        engine.dispatch(&task.id, DispatchInput { text: "修登录".into(), ..Default::default() }).await.unwrap();
        fork_wait(&engine, &task.id, 2).await;
        let d = lock(&store).task_detail(&task.id).unwrap();
        assert!(Path::new(d.sessions[0].cwd.as_deref().unwrap()).join("a.txt").is_file());
        assert_eq!(d.turns[1].status, TurnStatus::Completed);
        assert!(lock(&store).meta_get(&prep_base_key(&task.id)).unwrap().is_none());
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn codex_recycle_keeps_other_agents_approvals_and_booting_tasks() {
        let (dir, _repo, bin) = fork_fixture(
            "codex-recycle",
            r#"#!/usr/bin/env python3
import sys, json
for raw in sys.stdin:
    m = json.loads(raw)
    if "id" in m: print(json.dumps({"id": m["id"], "result": {}}), flush=True)
"#,
        );
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store, dir.join("data"), Arc::new(|_: EngineEvent| {}));
        let bin = CodexBinary { path: bin, ..Default::default() };
        let (server, _, _rx) = AppServer::spawn(&bin, None).await.unwrap();
        *engine.server.lock().await = Some(server.clone());

        // 另一任务正在启动、还没建好线程：不得关掉它马上要用的服务
        lock(&engine.rt).dispatching_tasks.insert("other".into());
        engine.recycle_server_if_no_active_turns("mine").await;
        assert!(engine.server.lock().await.is_some());

        let approval = |backend| PendingApproval {
            rpc_id: json!(1),
            method: "m".into(),
            params: Value::Null,
            task_id: "t".into(),
            session_id: "s".into(),
            turn_id: "u".into(),
            backend,
            dangerous: false,
            danger_reason: None,
            desktop_only: false,
            force_human_by_plugin: false,
            bot_managed: false,
        };
        {
            let mut rt = lock(&engine.rt);
            rt.approvals.insert("codex".into(), approval(ApprovalBackend::Codex));
            rt.approvals.insert("claude".into(), approval(ApprovalBackend::Claude(stream_cli::ClaudeApprovalResponder::for_test())));
        }
        engine.on_exited(&server).await;
        assert_eq!(lock(&engine.rt).approvals.keys().cloned().collect::<Vec<_>>(), ["claude"]);

        *engine.server.lock().await = Some(server);
        lock(&engine.rt).dispatching_tasks.clear();
        engine.recycle_server_if_no_active_turns("mine").await;
        assert!(engine.server.lock().await.is_none(), "确实空闲时照常回收");
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn interrupted_turns_settle_when_app_survives_shutdown() {
        let dir = std::env::temp_dir().join(format!("dp-upd-{}", devpulse_core::ids::new_id()));
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));
        let d = lock(&store)
            .create_task(&NewTask { title: Some("编译".into()), scratch: true, ..Default::default() })
            .unwrap();
        assert!(engine.live_task_titles().is_empty());
        let turn = lock(&store).start_turn(&d.sessions[0].id, TurnIntent::Start, "一").unwrap();
        lock(&engine.rt).active_tasks.insert(d.task.id.clone());
        assert_eq!(engine.live_task_titles(), ["编译"]);

        engine.shutdown().await;
        engine.settle_after_shutdown("更新没有装上");
        let got = lock(&store).get_turn(&turn.id).unwrap();
        assert_eq!((got.status, got.failure_message.as_deref()), (TurnStatus::Failed, Some("更新没有装上")));
        assert_ne!(lock(&store).get_task(&d.task.id).unwrap().status, TaskStatus::Active);
        assert!(engine.live_task_titles().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn late_driver_result_keeps_first_outcome_and_new_turn_state() {
        let dir = std::env::temp_dir().join(format!("dp-late-{}", devpulse_core::ids::new_id()));
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let events: Arc<Mutex<Vec<EngineEvent>>> = Arc::default();
        let sink = events.clone();
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(move |e| sink.lock().unwrap().push(e)));
        let d = lock(&store)
            .create_task(&NewTask { title: Some("迟到".into()), scratch: true, engine: Some("claude".into()), ..Default::default() })
            .unwrap();
        let (tid, sid) = (d.task.id.clone(), d.sessions[0].id.clone());
        let t1 = lock(&store).start_turn(&sid, TurnIntent::Start, "一").unwrap();
        // 看门狗已判定中止，驱动因进程被回收先报「中断、无原因」
        lock(&engine.rt).aborted_turns.insert(t1.id.clone(), ("silent_timeout".into(), "无输出".into()));
        engine.finish_turn(&tid, &sid, &t1.id, TurnStatus::Interrupted, None).unwrap();
        let got = lock(&store).get_turn(&t1.id).unwrap();
        assert_eq!((got.status, got.failure_kind.as_deref()), (TurnStatus::Failed, Some("silent_timeout")));

        // 新回合正在终止时，旧回合的迟到结果既不发事件，也不清掉终止状态
        let _t2 = lock(&store).start_turn(&sid, TurnIntent::FollowUp, "二").unwrap();
        lock(&engine.rt).stopping_since.insert(tid.clone(), 1);
        events.lock().unwrap().clear();
        engine.finish_turn(&tid, &sid, &t1.id, TurnStatus::Completed, None).unwrap();
        assert!(events.lock().unwrap().is_empty());
        assert!(lock(&engine.rt).stopping_since.contains_key(&tid));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn silent_watchdog_spares_running_tool_until_its_own_limit() {
        let dir = std::env::temp_dir().join(format!("dp-tool-wd-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));
        let start = |tool_ms: u64| {
            let d = lock(&store)
                .create_task(&NewTask { title: Some("长编译".into()), scratch: true, engine: Some("claude".into()), ..Default::default() })
                .unwrap();
            let sid = d.sessions[0].id.clone();
            let turn = lock(&store).start_turn(&sid, TurnIntent::Start, "cargo build").unwrap();
            engine.begin_turn_guard_with_silent(&d.task.id, &sid, &turn.id, false, None, Some((100, 200, tool_ms)));
            engine.track_tool(&turn.id, "call-1", true);
            turn.id
        };
        let status = |id: &str| lock(&store).get_turn(id).unwrap().status;
        let (unlimited, limited) = (start(0), start(500));
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(status(&unlimited), TurnStatus::Running, "命令执行中超过静默时限不得中止");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(status(&unlimited), TurnStatus::Running);
        assert_eq!(status(&limited), TurnStatus::Failed, "命令自身超过长时限仍要中止");
        assert!(lock(&store).get_turn(&limited).unwrap().failure_message.unwrap().contains("命令无输出上限"));

        engine.mark_turn_activity(&unlimited);
        engine.track_tool(&unlimited, "call-1", false);
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(status(&unlimited), TurnStatus::Failed, "命令结束后恢复静默时限");
        engine.track_tool(&unlimited, "late", true);
        assert!(lock(&engine.rt).open_tools.is_empty(), "回合结束后不残留登记");
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn interrupt_freezes_timer_ignores_late_progress_and_force_settles_hung_stream_cli() {
        let dir = std::env::temp_dir().join(format!("dp-stream-force-stop-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let events: Arc<Mutex<Vec<EngineEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let ev_sink = events.clone();
        let engine = Engine::new(
            store.clone(),
            dir.join("data"),
            Arc::new(move |e: EngineEvent| {
                ev_sink.lock().unwrap().push(e);
            }),
        );

        let detail = lock(&store)
            .create_task(&NewTask {
                title: Some("流式CLI终止超时强制结算".into()),
                scratch: true,
                engine: Some("claude".into()),
                ..Default::default()
            })
            .unwrap();
        let sid = detail.sessions[0].id.clone();
        let _turn = lock(&store).start_turn(&sid, TurnIntent::Start, "长时间任务").unwrap();
        lock(&store).set_session_status(&sid, SessionStatus::Running).unwrap();

        // 模拟流式 CLI 注册了 cancel_rx 但子进程挂死未响应取消
        let (tx, _rx_kept_alive) = tokio::sync::oneshot::channel::<()>();
        {
            let mut rt = lock(&engine.rt);
            rt.active_tasks.insert(detail.task.id.clone());
            rt.stream_cancels.insert(detail.task.id.clone(), tx);
        }

        engine
            .interrupt_with_grace(&detail.task.id, Duration::from_millis(60))
            .await
            .unwrap();

        // 终止中收到迟到的 streaming 进度，必须被忽略，不得覆盖终止中与冻结时间
        engine.emit_progress(&detail.task.id, "streaming", "迟到的输出", None, None);

        let stopping_ev = events
            .lock()
            .unwrap()
            .iter()
            .find_map(|e| match e {
                EngineEvent::TaskProgress { stage, frozen_at, .. } if stage == "stopping" => *frozen_at,
                _ => None,
            });
        assert!(stopping_ev.is_some(), "发出终止指令必须立刻推送带 frozen_at 的 stopping 进度事件");
        let has_late_streaming = events.lock().unwrap().iter().any(|e| match e {
            EngineEvent::TaskProgress { stage, label, .. } => stage == "streaming" && label == "迟到的输出",
            _ => false,
        });
        assert!(!has_late_streaming, "终止中态下迟到的非终态进度必须被丢弃");

        // 等待终止超时兜底自动强制结算
        for _ in 0..30 {
            let d = lock(&store).task_detail(&detail.task.id).unwrap();
            if d.task.status == TaskStatus::Stopped && d.turns[0].ended_at.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let after = lock(&store).task_detail(&detail.task.id).unwrap();
        assert_eq!(after.task.status, TaskStatus::Stopped);
        assert_eq!(after.sessions[0].status, SessionStatus::Idle);
        assert_eq!(after.turns[0].status, TurnStatus::Interrupted);
        assert_eq!(after.turns[0].failure_kind.as_deref(), Some("cancel_force_killed"));
        assert_eq!(after.turns[0].ended_at, stopping_ev, "强制结算的结束时间应与发出终止时的冻结时间一致");
        assert!(!lock(&engine.rt).stopping_since.contains_key(&detail.task.id));
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn prep_watchdog_auto_settles_hung_zero_turn_task() {
        let dir = std::env::temp_dir().join(format!("dp-prep-wd-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));

        let detail = lock(&store)
            .create_task(&NewTask {
                title: Some("0回合准备卡死任务".into()),
                scratch: true,
                engine: Some("codex".into()),
                ..Default::default()
            })
            .unwrap();
        let sid = detail.sessions[0].id.clone();

        engine.arm_prep_watchdog_with_timeout(&detail.task.id, &sid, Duration::from_millis(60));
        for _ in 0..30 {
            let d = lock(&store).task_detail(&detail.task.id).unwrap();
            if d.task.status != TaskStatus::Active {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let after = lock(&store).task_detail(&detail.task.id).unwrap();
        assert_eq!(after.task.status, TaskStatus::Attention);
        assert_eq!(after.turns.len(), 1);
        assert_eq!(after.turns[0].status, TurnStatus::Failed);
        assert_eq!(after.turns[0].failure_kind.as_deref(), Some("prep_timeout"));
        assert!(after.turns[0].ended_at.is_some());
        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pick_acp_mode_maps_opencode_and_antigravity_modes() {
        let opencode = vec!["build".to_string(), "plan".to_string()];
        assert_eq!(pick_acp_mode(&opencode, true, RuntimeMode::FullAccess).as_deref(), Some("plan"));
        assert_eq!(pick_acp_mode(&opencode, false, RuntimeMode::Auto).as_deref(), Some("build"));

        let agy = vec!["default".to_string(), "accept-edits".to_string(), "auto".to_string(), "plan".to_string()];
        assert_eq!(pick_acp_mode(&agy, true, RuntimeMode::FullAccess).as_deref(), Some("plan"));
        assert_eq!(pick_acp_mode(&agy, false, RuntimeMode::Supervised).as_deref(), Some("default"));
        assert_eq!(pick_acp_mode(&agy, false, RuntimeMode::Auto).as_deref(), Some("accept-edits"));
        assert_eq!(pick_acp_mode(&agy, false, RuntimeMode::FullAccess).as_deref(), Some("auto"));

        assert_eq!(pick_acp_mode(&[], true, RuntimeMode::Auto), None);
    }

    #[test]
    fn engine_persists_expert_mode_and_resets_acp_adaptive_defaults() {
        let dir = std::env::temp_dir().join(format!("dp-acp-adaptive-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Mutex::new(Store::open(&dir.join("devpulse.db")).unwrap()));
        let engine = Engine::new(store.clone(), dir.clone(), Arc::new(|_: EngineEvent| {}));

        // 专家模式默认关闭，开启后可持久化
        assert!(!engine.settings().expert_mode);
        let mut s = engine.settings();
        s.expert_mode = true;
        s.acp_init_timeout_secs = 120;
        s.acp_session_new_timeout_secs = 240;
        s.acp_cold_start_relax = false;
        engine.save_settings(&s).unwrap();
        assert!(engine.settings().expert_mode);

        // 记录历史并持久化
        agents::acp::record_acp_startup_success("antigravity", Some(16_000), Some(36_000));
        engine.persist_acp_startup_history();
        assert!(lock(&store).meta_get(agents::acp::META_ACP_STARTUP_HISTORY).unwrap().is_some());

        // 恢复默认后，历史记录清空且遗留超时字段归位，同时保留专家模式开关状态
        let after = engine.acp_reset_adaptive_defaults().unwrap();
        assert!(lock(&store).meta_get(agents::acp::META_ACP_STARTUP_HISTORY).unwrap().is_none());
        let restored = engine.settings();
        assert_eq!(restored.acp_init_timeout_secs, agents::acp::DEFAULT_ACP_INIT_TIMEOUT_SECS);
        assert_eq!(restored.acp_session_new_timeout_secs, agents::acp::DEFAULT_ACP_SESSION_NEW_TIMEOUT_SECS);
        assert!(restored.acp_cold_start_relax);
        assert!(restored.expert_mode);
        assert!(after.agents.iter().all(|a| a.success_count == 0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_plan_tracker_normalizes_todowrite_task_tools_and_update_steps() {
        let mut tracker = StreamPlanTracker::default();

        // 1. Claude TodoWrite
        let v = tracker
            .apply_tool(
                "TodoWrite",
                &json!({
                    "todos": [
                        {"id": "a", "content": "排查根因", "status": "completed"},
                        {"id": "b", "content": "实现复刻 UI", "activeForm": "正在实现复刻 UI", "status": "in_progress"},
                        {"id": "c", "content": "补充测试", "status": "pending"},
                        {"id": "d", "content": "已取消步骤", "status": "cancelled"}
                    ]
                }),
            )
            .expect("TodoWrite 应产出计划");
        let plan = v["plan"].as_array().unwrap();
        assert_eq!(plan.len(), 4);
        assert_eq!(plan[0]["status"], "completed");
        assert_eq!(plan[1]["status"], "inProgress");
        assert_eq!(plan[1]["activeForm"], "正在实现复刻 UI");
        assert_eq!(plan[2]["status"], "pending");
        assert_eq!(plan[3]["status"], "skipped");

        // 2. Claude TaskCreate + TaskUpdate（含 deleted）
        let mut t2 = StreamPlanTracker::default();
        let c1 = t2
            .apply_tool("TaskCreate", &json!({"subject": "步骤一", "activeForm": "执行步骤一"}))
            .unwrap();
        assert_eq!(c1["plan"].as_array().unwrap().len(), 1);
        let c2 = t2.apply_tool("TaskCreate", &json!({"subject": "步骤二"})).unwrap();
        assert_eq!(c2["plan"].as_array().unwrap().len(), 2);

        let u1 = t2
            .apply_tool("TaskUpdate", &json!({"taskId": "1", "status": "in_progress"}))
            .unwrap();
        assert_eq!(u1["plan"][0]["status"], "inProgress");

        let u2 = t2
            .apply_tool("TaskUpdate", &json!({"taskId": "2", "status": "deleted"}))
            .unwrap();
        assert_eq!(u2["plan"].as_array().unwrap().len(), 1);

        // 3. update_steps
        let u3 = t2
            .apply_tool(
                "update_steps",
                &json!({
                    "steps": [
                        {"title": "读规范", "status": "done"},
                        {"title": "写代码", "status": "in_progress"},
                        {"title": "跳过项", "status": "skipped"},
                        {"title": "失败项", "status": "failed"}
                    ]
                }),
            )
            .unwrap();
        let p3 = u3["plan"].as_array().unwrap();
        assert_eq!(p3[0]["status"], "completed");
        assert_eq!(p3[1]["status"], "inProgress");
        assert_eq!(p3[2]["status"], "skipped");
        assert_eq!(p3[3]["status"], "failed");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn worktree_lock_auto_degrades_to_in_place_with_notice_and_recovers_on_recheck() {
        let (dir, repo, bin) = fork_fixture(
            "wt-auto-fallback",
            r#"#!/usr/bin/env python3
import sys, json
print(json.dumps({"type": "system", "subtype": "init", "session_id": "s-fallback-1"}), flush=True)
print(json.dumps({"type": "assistant", "message": {"content": [{"type": "text", "text": "已在原目录安全完成排查"}]}}), flush=True)
print(json.dumps({"type": "result", "subtype": "success", "is_error": False, "result": "ok"}), flush=True)
"#,
        );
        // 切到 feat 分支复现真实业务仓库分支场景
        git::run(&repo, &["checkout", "-q", "-b", "feat"]).unwrap();
        let lock_file = repo.join(".git").join("index.lock");
        std::fs::write(&lock_file, b"stale-lock").unwrap();

        let events: Arc<Mutex<Vec<EngineEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_sink = events.clone();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(
            store.clone(),
            dir.join("data"),
            Arc::new(move |e: EngineEvent| {
                events_sink.lock().unwrap().push(e);
            }),
        );
        engine
            .agents_save(AgentConfig {
                id: "mock-claude".into(),
                name: "Mock".into(),
                vendor: "Test".into(),
                builtin: false,
                enabled: true,
                driver: DriverKind::ClaudeStream,
                explorer_tier: None,
                command: Some(bin.to_string_lossy().into_owned()),
                args: vec![],
                default_model: None,
                default_effort: None,
                custom_models: vec![],
            })
            .unwrap();
        let pid = lock(&store)
            .add_project("demo-repo", &repo.to_string_lossy(), None)
            .unwrap()
            .project
            .id;

        // 即使调用方仍以默认 in_place=false 发起，建任务兜底复检应自动降级为 in_place 而非直接回合失败
        let created = engine
            .create_task(
                NewTask {
                    project_id: Some(pid.clone()),
                    engine: Some("mock-claude".into()),
                    in_place: false,
                    ..Default::default()
                },
                "排查登录异常".to_string(),
            )
            .await
            .expect("锁文件存在时应自动降级原目录，而非建任务直接失败");

        fork_wait(&engine, &created.task.id, 1).await;
        let detail = lock(&store).task_detail(&created.task.id).unwrap();
        assert_eq!(detail.sessions[0].workspace_mode, WorkspaceMode::InPlace);
        assert_eq!(detail.sessions[0].cwd.as_deref(), Some(repo.to_string_lossy().as_ref()));
        assert_eq!(detail.sessions[0].branch.as_deref(), Some("feat"));
        assert_eq!(detail.turns.len(), 1);
        assert_eq!(detail.turns[0].status, TurnStatus::Completed);

        // 1. 持久化降级说明 + 分支保护提示完整保留
        let fb = detail.workspace_fallback.as_ref().expect("应持久化降级信息");
        assert_eq!(fb.source, "task_preflight");
        assert!(fb.reason.contains("index.lock"), "reason={}", fb.reason);
        assert_eq!(fb.branch.as_deref(), Some("feat"));
        assert!(fb.branch_protection_notice.contains("分支保护提醒") && fb.branch_protection_notice.contains("feat"));

        // 2. 步骤流首轮存在显性 workspace_fallback Notice，绝不静默
        assert!(
            detail
                .items
                .iter()
                .any(|it| it.kind == ItemKind::Notice && it.payload["type"] == "workspace_fallback"),
            "步骤流应写入显性 workspace_fallback Notice"
        );

        // 3. 同步发送了 warn 级 Notify 事件，并刷新项目默认模式为 in_place
        assert!(events.lock().unwrap().iter().any(|ev| matches!(
            ev,
            EngineEvent::Notify { level, title, .. } if level == "warn" && title.contains("降级")
        )));
        let proj_after_fb = lock(&store).get_project(&pid).unwrap();
        assert_eq!(proj_after_fb.default_workspace_mode, Some(WorkspaceMode::InPlace));

        // 4. 分支保护动态上下文注入验证
        let guard_ctx = engine
            .with_workspace_guard_context(&detail.sessions[0], true, None)
            .expect("InPlace 首轮应注入分支保护约束");
        assert!(guard_ctx.contains("feat") && guard_ctx.contains("git push"));

        // 5. 清理锁文件后重新检测，默认模式自动恢复为 worktree，新任务可正常创建独立 worktree
        std::fs::remove_file(&lock_file).unwrap();
        let rechecked = engine.recheck_project_worktree(&pid).unwrap();
        assert_eq!(rechecked.default_workspace_mode, Some(WorkspaceMode::Worktree));
        assert!(rechecked.worktree_preflight.as_ref().is_some_and(|p| p.supported));

        let next = engine
            .create_task(
                NewTask {
                    project_id: Some(pid),
                    engine: Some("mock-claude".into()),
                    in_place: false,
                    ..Default::default()
                },
                "新建隔离任务".to_string(),
            )
            .await
            .unwrap();
        fork_wait(&engine, &next.task.id, 1).await;
        let next_detail = lock(&store).task_detail(&next.task.id).unwrap();
        assert_eq!(next_detail.sessions[0].workspace_mode, WorkspaceMode::Worktree);
        assert!(next_detail.workspace_fallback.is_none());
        assert!(next_detail.sessions[0].branch.as_deref().unwrap_or("").starts_with("devpulse/"));

        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn create_task_rejects_missing_engine_without_defaulting_to_codex() {
        let dir = std::env::temp_dir().join(format!("dp-no-default-agent-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.clone(), Arc::new(|_| {}));

        assert!(engine.agents_list().is_empty(), "全新初始化不应默认启用 codex");
        assert_eq!(engine.has_ready_agent_fast(), Some(false));

        let err = engine
            .create_task(
                NewTask {
                    title: Some("未选 Agent 任务".into()),
                    scratch: true,
                    engine: None,
                    ..Default::default()
                },
                "帮我排查报错".to_string(),
            )
            .await
            .expect_err("未指定 engine 时必须拒绝而非回退 codex");
        let msg = err.to_string();
        assert!(msg.contains("Agent"), "错误应明确引导选择/绑定 Agent，实际：{msg}");
        assert!(lock(&store).list_tasks().unwrap().is_empty(), "未选 Agent 时不应落盘失败任务");

        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn infer_effort_from_model_extracts_standard_suffix_without_false_positives() {
        assert_eq!(infer_effort_from_model("gemini-4-neon-high").as_deref(), Some("high"));
        assert_eq!(infer_effort_from_model("gemini-4-neon-xhigh").as_deref(), Some("xhigh"));
        assert_eq!(infer_effort_from_model("Gemini Neon (High)").as_deref(), Some("high"));
        assert_eq!(infer_effort_from_model("Gemini Carbon (Medium)").as_deref(), Some("medium"));
        assert_eq!(infer_effort_from_model("gemini-helium-low").as_deref(), Some("low"));
        assert_eq!(infer_effort_from_model("model_minimal").as_deref(), Some("minimal"));
        assert_eq!(infer_effort_from_model("gpt-5.4"), None);
        assert_eq!(infer_effort_from_model("claude-sonnet-4-5"), None);
        assert_eq!(infer_effort_from_model("qwen-max"), None);
        assert_eq!(infer_effort_from_model("o3-mini"), None);
        assert_eq!(infer_effort_from_model("gemini-ultra"), None);
    }

    #[test]
    fn emit_progress_caches_and_merges_live_model_and_effort_until_settled() {
        let dir = std::env::temp_dir().join(format!("dp-live-progress-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let events: Arc<Mutex<Vec<EngineEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let engine = Engine::new(store.clone(), dir.clone(), Arc::new(move |ev| sink.lock().unwrap().push(ev)));

        engine.emit_progress("t-live", "agent_boot", "正在启动…", Some("gemini-4-neon-high"), None);
        let snap1 = engine.live_progress_of("t-live").expect("应缓存实时进度");
        assert_eq!(snap1.model.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(snap1.effort.as_deref(), Some("high"));

        // 后续阶段未重复传模型/强度时，自动保留已上报的值
        engine.emit_progress("t-live", "streaming", "正在生成输出…", None, None);
        let snap2 = engine.live_progress_of("t-live").expect("仍应保留实时快照");
        assert_eq!(snap2.stage, "streaming");
        assert_eq!(snap2.model.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(snap2.effort.as_deref(), Some("high"));
        assert_eq!(snap2.started_at, snap1.started_at);

        // 回合中途切换模型与强度时立即更新
        engine.emit_progress("t-live", "streaming", "正在生成输出…", Some("gpt-5.4"), Some("xhigh"));
        let snap3 = engine.live_progress_of("t-live").expect("应更新为新模型与强度");
        assert_eq!(snap3.model.as_deref(), Some("gpt-5.4"));
        assert_eq!(snap3.effort.as_deref(), Some("xhigh"));

        let last_ev = events.lock().unwrap().last().cloned().expect("应发出进度事件");
        match last_ev {
            EngineEvent::TaskProgress { model, effort, .. } => {
                assert_eq!(model.as_deref(), Some("gpt-5.4"));
                assert_eq!(effort.as_deref(), Some("xhigh"));
            }
            other => panic!("期望 TaskProgress，实际 {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn decide_auto_approval_covers_bot_default_danger_hosted_and_sticky_session_allow() {
        use crate::approval_policy::ApprovalAssessment;
        use devpulse_core::bot::{Identity, hash};

        let dir = std::env::temp_dir().join(format!("dp-decide-auto-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.clone(), Arc::new(|_| {}));

        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let pid = lock(&store)
            .add_project("demo", repo.to_str().unwrap(), None)
            .unwrap()
            .project
            .id;

        let safe = ApprovalAssessment {
            dangerous: false,
            danger_reason: None,
            desktop_only: false,
        };
        let danger = ApprovalAssessment {
            dangerous: true,
            danger_reason: Some("危险命令".into()),
            desktop_only: true,
        };
        let hosted_safe = ApprovalAssessment {
            dangerous: false,
            danger_reason: Some("托管连接器".into()),
            desktop_only: true,
        };

        // 1. 普通本机任务（默认 Auto）：常规操作不自动放行；设置粘性「本会话允许」后常规自动放行、危险仍拦截
        let local = lock(&store)
            .create_task(&NewTask { project_id: Some(pid.clone()), engine: Some("codex".into()), ..Default::default() })
            .unwrap();
        let local_tid = local.task.id.clone();
        let local_sid = local.sessions[0].id.clone();
        assert_eq!(engine.decide_auto_approval(&local_tid, &local_sid, false, false, false, &safe), None);
        engine.session_allow_sticky_set(&local_sid, SessionAllowScope::HumanSafe);
        assert_eq!(engine.decide_auto_approval(&local_tid, &local_sid, false, false, false, &safe), Some("accept"));
        assert_eq!(engine.decide_auto_approval(&local_tid, &local_sid, false, false, false, &danger), None);
        assert_eq!(engine.decide_auto_approval(&local_tid, &local_sid, false, true, false, &safe), None);
        assert_eq!(engine.decide_auto_approval(&local_tid, &local_sid, true, false, false, &safe), None);

        // 粘性已落盘 meta：清空内存缓存后仍可恢复
        lock(&engine.rt).session_allow_sticky.clear();
        assert_eq!(engine.decide_auto_approval(&local_tid, &local_sid, false, false, false, &safe), Some("accept"));

        // 切换 supervised 清除粘性
        engine.task_security_policy_set(&local_tid, Some("supervised")).unwrap();
        assert_eq!(engine.decide_auto_approval(&local_tid, &local_sid, false, false, false, &safe), None);

        // 2. 私人 Bot 任务：默认常规自动放行（accept）、危险拦截、插件 force_human 拦截、只读拦截
        let bot_id = ids::new_id();
        let owner = Identity::generate().unwrap();
        let peer = Identity::generate().unwrap();
        {
            let s = lock(&store);
            s.bot_invite(&bot_id, "127.0.0.1", None, &owner.public(), "tk", std::slice::from_ref(&pid), true)
                .unwrap();
            let code = s.bot_claim(&bot_id, "tk", &peer.public(), &hash("t"), &json!({"name": "Muse"})).unwrap();
            s.bot_confirm(&bot_id, &code).unwrap();
        }
        let bot_task = lock(&store)
            .create_task(&NewTask { project_id: Some(pid.clone()), engine: Some("codex".into()), ..Default::default() })
            .unwrap();
        let btid = bot_task.task.id.clone();
        let bsid = bot_task.sessions[0].id.clone();
        lock(&store).bot_mark_remote(&btid, &bot_id, "tr-1").unwrap();

        assert_eq!(engine.effective_runtime_mode(&btid), RuntimeMode::FullAccess);
        assert_eq!(engine.driver_runtime_mode(&btid), RuntimeMode::Auto);
        assert_eq!(engine.decide_auto_approval(&btid, &bsid, false, false, true, &safe), Some("accept"));
        assert_eq!(engine.decide_auto_approval(&btid, &bsid, false, false, true, &danger), None);
        assert_eq!(engine.decide_auto_approval(&btid, &bsid, false, true, true, &safe), None);
        assert_eq!(engine.decide_auto_approval(&btid, &bsid, true, false, true, &safe), None);

        // 托管远程 MCP 连接器：永不走 Bot 默认自动放行
        lock(&store).meta_set(&format!("bot_hosted:{bot_id}"), Some("1")).unwrap();
        assert_eq!(engine.effective_runtime_mode(&btid), RuntimeMode::Auto);
        assert_eq!(engine.decide_auto_approval(&btid, &bsid, false, false, true, &hosted_safe), None);
        lock(&store).meta_set(&format!("bot_hosted:{bot_id}"), None).unwrap();

        // 桌面端显式切换 full_access（「本会话全部允许」）：解除受控模式并全部自动放行
        engine.task_security_policy_set(&btid, Some("full_access")).unwrap();
        assert_eq!(engine.driver_runtime_mode(&btid), RuntimeMode::FullAccess);
        assert_eq!(engine.decide_auto_approval(&btid, &bsid, false, false, true, &danger), Some("acceptForSession"));
        assert_eq!(engine.decide_auto_approval(&btid, &bsid, false, true, true, &danger), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_bot_default_auto_approves_safe_and_blocks_danger_and_sticky_works() {
        use devpulse_core::bot::{Identity, hash};

        let (dir, repo, bin) = fork_fixture(
            "claude-bot-sticky",
            r#"#!/usr/bin/env python3
import sys, json

def send(obj):
    print(json.dumps(obj), flush=True)

def ask_bash(req_id, cmd):
    send({
        "type": "control_request",
        "request_id": req_id,
        "request": {
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "input": {"command": cmd}
        }
    })
    for raw in sys.stdin:
        msg = json.loads(raw)
        if msg.get("type") == "control_response" and msg.get("response", {}).get("request_id") == req_id:
            return msg["response"]["response"]["behavior"]
    return "deny"

for raw in sys.stdin:
    m = json.loads(raw)
    if m.get("type") == "control_request":
        send({"type": "control_response", "response": {"subtype": "success", "request_id": m["request_id"], "response": {}}})
        continue
    if m.get("type") != "user":
        continue
    txt = json.dumps(m)
    if "BOT_RUN" in txt:
        r1 = ask_bash("r-safe", "cargo test --workspace")
        r2 = ask_bash("r-danger", "rm -rf /tmp/danger")
        send({"type": "result", "subtype": "success", "result": f"bot:{r1},{r2}", "session_id": "s-bot"})
    else:
        r1 = ask_bash("l-1", "cargo test --workspace")
        r2 = ask_bash("l-2", "cargo clippy")
        r3 = ask_bash("l-3", "rm -rf /tmp/danger")
        send({"type": "result", "subtype": "success", "result": f"local:{r1},{r2},{r3}", "session_id": "s-local"})
"#,
        );
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));
        engine
            .agents_save(AgentConfig {
                id: "mock-claude-ap".into(),
                name: "Mock Claude".into(),
                vendor: "Test".into(),
                builtin: false,
                enabled: true,
                driver: DriverKind::ClaudeStream,
                explorer_tier: None,
                command: Some(bin.to_string_lossy().into_owned()),
                args: vec![],
                default_model: None,
                default_effort: None,
                custom_models: vec![],
            })
            .unwrap();
        let pid = lock(&store).add_project("demo", &repo.to_string_lossy(), None).unwrap().project.id;

        // A. Bot 派活：safe Bash 自动放行，dangerous Bash 拦截至桌面
        let bot_id = ids::new_id();
        let owner = Identity::generate().unwrap();
        let peer = Identity::generate().unwrap();
        {
            let s = lock(&store);
            s.bot_invite(&bot_id, "127.0.0.1", None, &owner.public(), "tk-c", std::slice::from_ref(&pid), true)
                .unwrap();
            let code = s.bot_claim(&bot_id, "tk-c", &peer.public(), &hash("t"), &json!({"name": "Muse"})).unwrap();
            s.bot_confirm(&bot_id, &code).unwrap();
        }
        let bot_task = lock(&store)
            .create_task(&NewTask { project_id: Some(pid.clone()), engine: Some("mock-claude-ap".into()), ..Default::default() })
            .unwrap()
            .task
            .id;
        lock(&store).bot_mark_remote(&bot_task, &bot_id, "tr-claude").unwrap();
        engine.dispatch(&bot_task, DispatchInput { text: "BOT_RUN".into(), ..Default::default() }).await.unwrap();

        let danger_ap = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let list = engine.pending_approvals_for_task(&bot_task);
                if let Some(x) = list.first() {
                    return x.clone();
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .expect("Claude Bot 任务危险命令必须拦截");
        assert_eq!(danger_ap["dangerous"], json!(true));
        assert_eq!(danger_ap["command"], json!("rm -rf /tmp/danger"));
        engine.respond_approval(danger_ap["approval_id"].as_str().unwrap(), "decline").await.unwrap();
        fork_wait(&engine, &bot_task, 1).await;
        let bd = lock(&store).task_detail(&bot_task).unwrap();
        assert_eq!(
            bd.items.iter().filter(|i| i.kind == ItemKind::ApprovalRequest).count(),
            1,
            "Claude Bot 任务常规 Bash 自动放行，仅危险命令落审批卡"
        );

        // B. 普通本机任务：第 1 条 Bash 点「本会话允许」后粘住第 2 条常规 Bash，第 3 条危险 Bash 仍拦截
        let local_task = lock(&store)
            .create_task(&NewTask { project_id: Some(pid), engine: Some("mock-claude-ap".into()), ..Default::default() })
            .unwrap()
            .task
            .id;
        engine.dispatch(&local_task, DispatchInput { text: "LOCAL_RUN".into(), ..Default::default() }).await.unwrap();

        let first_ap = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let list = engine.pending_approvals_for_task(&local_task);
                if let Some(x) = list.first() {
                    return x.clone();
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .expect("Claude 普通任务第 1 条 Bash 应弹审批");
        assert_eq!(first_ap["command"], json!("cargo test --workspace"));
        engine
            .respond_approval(first_ap["approval_id"].as_str().unwrap(), "acceptForSession")
            .await
            .unwrap();

        let second_ap = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let list = engine.pending_approvals_for_task(&local_task);
                if let Some(x) = list.first() {
                    return x.clone();
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .expect("Claude 普通任务危险命令仍应拦截");
        assert_eq!(second_ap["command"], json!("rm -rf /tmp/danger"), "cargo clippy 应被本会话允许粘住放行");
        assert_eq!(second_ap["dangerous"], json!(true));
        engine
            .respond_approval(second_ap["approval_id"].as_str().unwrap(), "decline")
            .await
            .unwrap();
        fork_wait(&engine, &local_task, 1).await;

        let ld = lock(&store).task_detail(&local_task).unwrap();
        assert_eq!(
            ld.items.iter().filter(|i| i.kind == ItemKind::ApprovalRequest).count(),
            2,
            "仅第 1 条与第 3 条危险命令落审批卡，第 2 条被本会话允许粘住"
        );

        engine.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_approval_snapshots_and_desktop_flag_reflect_runtime_approvals() {
        let dir = std::env::temp_dir().join(format!("dp-appr-snap-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.clone(), Arc::new(|_| {}));

        {
            let mut rt = lock(&engine.rt);
            rt.approvals.insert(
                "01-ap-bot-quiet".into(),
                PendingApproval {
                    rpc_id: json!(1),
                    method: "item/commandExecution/requestApproval".into(),
                    params: json!({"command": "cargo test", "reason": "跑测试"}),
                    task_id: "task-bot".into(),
                    session_id: "sess-1".into(),
                    turn_id: "turn-1".into(),
                    backend: ApprovalBackend::Codex,
                    dangerous: false,
                    danger_reason: None,
                    desktop_only: false,
                    force_human_by_plugin: false,
                    bot_managed: true,
                },
            );
            rt.approvals.insert(
                "02-ap-desktop".into(),
                PendingApproval {
                    rpc_id: json!(2),
                    method: "session/request_permission".into(),
                    params: json!({"toolCall": {"title": "rm -rf /tmp/demo", "kind": "execute"}}),
                    task_id: "task-desktop".into(),
                    session_id: "sess-2".into(),
                    turn_id: "turn-2".into(),
                    backend: ApprovalBackend::Codex,
                    dangerous: true,
                    danger_reason: Some("危险命令：递归删除文件".into()),
                    desktop_only: true,
                    force_human_by_plugin: false,
                    bot_managed: true,
                },
            );
        }

        // Bot 可静默代审任务不算桌面待处理，但打开详情时快照依然可见
        assert!(!engine.has_desktop_pending_approval_for_task("task-bot"));
        let bot_snaps = engine.pending_approval_snapshots_for_task("task-bot");
        assert_eq!(bot_snaps.len(), 1);
        assert!(bot_snaps[0].bot_managed && bot_snaps[0].can_bot_approve);
        assert_eq!(bot_snaps[0].command.as_deref(), Some("cargo test"));

        // 危险操作桌面确认任务必须计入桌面待处理并返回完整快照
        assert!(engine.has_desktop_pending_approval_for_task("task-desktop"));
        let desk_snaps = engine.pending_approval_snapshots_for_task("task-desktop");
        assert_eq!(desk_snaps.len(), 1);
        assert_eq!(desk_snaps[0].approval_id, "02-ap-desktop");
        assert_eq!(desk_snaps[0].command.as_deref(), Some("rm -rf /tmp/demo"));
        assert!(desk_snaps[0].dangerous);
        assert!(!desk_snaps[0].can_bot_approve);
        assert_eq!(desk_snaps[0].approval_location.as_deref(), Some("desktop_only"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn canonical_plan_tool_name_handles_acp_prefixes_and_avoids_false_positives() {
        assert_eq!(canonical_plan_tool_name("update_steps"), Some("update_steps"));
        assert_eq!(canonical_plan_tool_name("Run update_steps"), Some("update_steps"));
        assert_eq!(canonical_plan_tool_name("default_api:update_steps"), Some("update_steps"));
        assert_eq!(canonical_plan_tool_name("Update steps"), Some("update_steps"));
        assert_eq!(canonical_plan_tool_name("mcp__builtin__update_plan"), Some("update_plan"));
        assert_eq!(canonical_plan_tool_name("Run TodoWrite"), Some("TodoWrite"));
        assert_eq!(canonical_plan_tool_name("TaskCreate"), Some("TaskCreate"));
        assert_eq!(canonical_plan_tool_name("TaskUpdate"), Some("TaskUpdate"));

        // 防止普通文件读取或命令标题被误判为进度工具
        assert_eq!(canonical_plan_tool_name("File apps/desktop/src/update_steps.ts"), None);
        assert_eq!(canonical_plan_tool_name("Run cat /tmp/update_steps"), None);
        assert_eq!(canonical_plan_tool_name("rg -n update_steps crates/"), None);
        assert_eq!(canonical_plan_tool_name("update_steps.rs"), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_update_steps_tool_calls_emit_live_plan_and_persist_snapshot() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("dp-acp-update-steps-{}", ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();

        let acp_script = dir.join("mock-acp-steps.py");
        std::fs::write(
            &acp_script,
            r#"#!/usr/bin/env python3
import sys, json, time

def emit(upd):
    print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"acp-steps-1","update":upd}}), flush=True)

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentInfo":{"name":"mock-acp-steps","title":"Mock ACP Steps"}}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"acp-steps-1"}}), flush=True)
    elif m == "session/prompt":
        # 1) 真实 Antigravity ACP 形态：title="Run update_steps", kind="other", in_progress 即带 rawInput
        steps1 = [
            {"title": "排查根因", "status": "done"},
            {"title": "接入进度清单", "status": "in_progress"},
            {"title": "补充单测", "status": "pending"},
        ]
        emit({"sessionUpdate":"tool_call","toolCallId":"call_1","title":"Run update_steps","kind":"other","status":"in_progress","rawInput":{"steps":steps1}})
        # 相同快照的 completed 更新不应触发重复 PlanUpdated
        emit({"sessionUpdate":"tool_call_update","toolCallId":"call_1","status":"completed","rawInput":{"steps":steps1}})
        # 普通命令调用含 update_steps 字样不得误判
        emit({"sessionUpdate":"tool_call","toolCallId":"call_cmd","title":"rg update_steps","kind":"execute","status":"completed","rawInput":{"command":"rg update_steps","steps":[{"title":"误判项","status":"pending"}]}})
        time.sleep(0.15)
        # 2) 先发无 rawInput 的 tool_call，再由 tool_call_update 补齐（且 rawInput 为 JSON 字符串）
        emit({"sessionUpdate":"tool_call","toolCallId":"call_2","title":"Run update_steps","kind":"other","status":"in_progress"})
        steps2 = [
            {"title": "排查根因", "status": "done"},
            {"title": "接入进度清单", "status": "done"},
            {"title": "补充单测", "status": "done"},
        ]
        emit({"sessionUpdate":"tool_call_update","toolCallId":"call_2","status":"completed","rawInput":json.dumps({"steps":steps2})})
        emit({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"已完成全部步骤"}})
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)
"#,
        )
        .unwrap();
        let mut perm = std::fs::metadata(&acp_script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&acp_script, perm).unwrap();

        let events: Arc<Mutex<Vec<EngineEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_sink = events.clone();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(
            store.clone(),
            dir.join("data"),
            Arc::new(move |e: EngineEvent| {
                events_sink.lock().unwrap().push(e);
            }),
        );
        engine
            .agents_save(AgentConfig {
                id: "mock-acp-steps".into(),
                name: "Mock ACP Steps".into(),
                vendor: "Test".into(),
                builtin: false,
                enabled: true,
                driver: DriverKind::Acp,
                explorer_tier: None,
                command: Some(acp_script.to_string_lossy().into_owned()),
                args: vec![],
                default_model: None,
                default_effort: None,
                custom_models: vec![],
            })
            .unwrap();

        let detail = engine
            .create_task(
                NewTask {
                    scratch: true,
                    title: Some("ACP update_steps 验证".into()),
                    engine: Some("mock-acp-steps".into()),
                    ..Default::default()
                },
                DispatchInput { text: "执行步骤并上报进度".into(), ..Default::default() },
            )
            .await
            .unwrap();
        let task_id = detail.task.id.clone();

        // 运行期间应能通过 live_plan_of 读取到实时进度清单快照
        let mut saw_live_plan = false;
        for _ in 0..100 {
            if let Some(lp) = engine.live_plan_of(&task_id)
                && lp["plan"].as_array().is_some_and(|a| a.len() == 3)
            {
                saw_live_plan = true;
            }
            let d = store.lock().unwrap().task_detail(&task_id).unwrap();
            if d.turns.last().is_some_and(|t| t.status == TurnStatus::Completed) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        assert!(saw_live_plan, "ACP 运行期间 live_plan_of 应返回实时进度清单快照");
        assert!(engine.live_plan_of(&task_id).is_none(), "回合结束后应自动清理 live_plan 内存快照");

        let plan_events: Vec<Value> = events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                EngineEvent::PlanUpdated { task_id: tid, plan, .. } if tid == &task_id => Some(plan.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(plan_events.len(), 2, "相同快照不重复推送，两次真实更新应产出 2 条 PlanUpdated");
        assert_eq!(plan_events[0]["plan"][0]["status"], "completed");
        assert_eq!(plan_events[0]["plan"][1]["status"], "inProgress");
        assert_eq!(plan_events[0]["plan"][2]["status"], "pending");
        assert_eq!(plan_events[1]["plan"][0]["status"], "completed");
        assert_eq!(plan_events[1]["plan"][1]["status"], "completed");
        assert_eq!(plan_events[1]["plan"][2]["status"], "completed");

        let final_detail = store.lock().unwrap().task_detail(&task_id).unwrap();
        let snap = final_detail
            .items
            .iter()
            .find(|i| i.kind == ItemKind::Todo && i.payload.get("type").and_then(Value::as_str) == Some("planSnapshot"))
            .expect("ACP 回合结束后应将 update_steps 最新进度落盘为 planSnapshot");
        let persisted_steps = snap.payload["plan"].as_array().unwrap();
        assert_eq!(persisted_steps.len(), 3);
        assert!(persisted_steps.iter().all(|s| s["status"] == "completed"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
