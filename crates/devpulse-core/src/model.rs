//! 领域模型。
//!
//! 层次：`Space`（个人/团队空间）→ `Project`（逻辑项目，不含本机路径）→ `Task`（任务栏条目）
//! → `Session`（一条引擎会话线程，驻留在某台执行设备上）→ `Turn`（一轮派活/追问/纠偏）
//! → `TurnItem`（步骤流条目：用户消息、回复、工具调用、Diff、审批请求……）。
//!
//! 同步约定（详见 `.agents/notes/implemented/architecture/2026-12-23-v2-rust-architecture.md`）：
//! - 可变元数据行（space/project/task/session/turn）带 `rev`（每次修改 +1）与 `origin_device`（最后写入设备），
//!   合并时按 `(是否删除, rev, origin_device)` 做行级 LWW，见 [`crate::sync`]。
//! - `TurnItem` 只追加不修改，按 `(session_id, seq)` 唯一；流式 delta 不落库。
//! - 每次写入在同一事务内追加本地 `change_log`，其自增 `seq` 即增量推送游标。
//! - 临时会话（`scratch = true`）的一切写入不进入 `change_log`，永不离开本机。

use serde::{Deserialize, Serialize};

macro_rules! str_enum {
    ($(#[$m:meta])* $name:ident { $($variant:ident => $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($variant),+ }

        impl $name {
            pub fn as_str(&self) -> &'static str {
                match self { $(Self::$variant => $s),+ }
            }
            pub fn parse(s: &str) -> Option<Self> {
                match s { $($s => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

str_enum!(
    /// 空间类型：个人空间只读写本机库；团队空间挂载自托管 hub。
    SpaceKind { Local => "local", Team => "team" }
);

str_enum!(
    /// 任务在任务栏中的状态桶（归档独立用 `archived_at` 表达）。
    TaskStatus { Active => "active", Attention => "attention", Stopped => "stopped", Done => "done" }
);

str_enum!(
    /// 标题来源：自动生成可被覆盖；用户手改后不再自动覆盖。
    TitleSource { Auto => "auto", User => "user" }
);

/// 默认执行引擎（向后兼容）。
pub const DEFAULT_ENGINE: &str = "codex";

/// 校验执行引擎 / Agent ID 合法性（小写字母或数字开头，允许 `-`、`_`、`:`，最长 64 字符）。
pub fn valid_engine_id(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=64).contains(&b.len())
        && b[0].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_' | b':'))
}

str_enum!(
    /// 工作区模式：隔离 worktree / 直接改项目目录 / 临时隔离目录（临时会话）/ 本机空工作区（免仓库团队项目）。
    WorkspaceMode { RemoteBot => "remote_bot", Worktree => "worktree", InPlace => "in_place", ScratchDir => "scratch_dir", EmptyDir => "empty_dir" }
);

str_enum!(
    SessionStatus {
        Idle => "idle",
        Running => "running",
        WaitingInput => "waiting_input",
        Crashed => "crashed",
        Closed => "closed",
    }
);

str_enum!(
    /// 回合派发意图（复刻 Hermesh：开始 / 追问 / 运行中纠偏 / 保留 worktree 新上下文）。
    TurnIntent {
        Start => "start",
        FollowUp => "follow_up",
        Steer => "steer",
        FreshContext => "fresh_context",
    }
);

str_enum!(
    TurnStatus {
        Queued => "queued",
        Running => "running",
        WaitingInput => "waiting_input",
        Completed => "completed",
        Failed => "failed",
        Interrupted => "interrupted",
    }
);

str_enum!(
    /// 步骤流条目类型。
    ItemKind {
        UserMessage => "user_message",
        AgentMessage => "agent_message",
        Reasoning => "reasoning",
        Command => "command",
        ToolCall => "tool_call",
        FileChange => "file_change",
        Todo => "todo",
        ApprovalRequest => "approval_request",
        Error => "error",
        Notice => "notice",
    }
);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Space {
    pub id: String,
    pub kind: SpaceKind,
    pub name: String,
    pub hub_url: Option<String>,
    #[serde(default)]
    pub team_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub rev: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Project {
    pub id: String,
    pub space_id: String,
    pub name: String,
    /// 仓库远端地址（跨设备识别同一项目）；本机检出路径存于本地表 `project_checkouts`。
    pub remote_url: Option<String>,
    /// 归属团队中心（devpulse-hub）时的远端项目 ID；个人空间项目恒为 `None`。
    #[serde(default)]
    pub hub_project_id: Option<String>,
    /// 团队中心登记的项目标识（slug），仅用于识别本地与团队两侧的同一项目。
    #[serde(default)]
    pub hub_slug: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub rev: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Task {
    pub id: String,
    pub space_id: String,
    pub project_id: Option<String>,
    pub title: String,
    pub title_source: TitleSource,
    pub status: TaskStatus,
    pub scratch: bool,
    pub pinned: bool,
    pub archived_at: Option<i64>,
    pub last_activity_at: i64,
    pub created_at: i64,
    pub updated_at: i64,
    pub rev: i64,
    pub origin_device: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Session {
    pub id: String,
    pub task_id: String,
    pub engine: String,
    /// 引擎侧线程/会话 ID（codex `thread/start` / claude `session_id` / ACP `sessionId`），用于断线续接。
    pub engine_thread_id: Option<String>,
    /// 执行驻留设备：会话只在这台设备上执行，其他设备只同步状态。
    pub exec_device: String,
    pub workspace_mode: WorkspaceMode,
    /// 会话工作目录（worktree / 项目目录 / 临时目录），仅在执行设备上有意义。
    pub cwd: Option<String>,
    pub branch: Option<String>,
    /// 会话创建时的基线提交，用于 Diff 审阅。
    pub base_commit: Option<String>,
    pub status: SessionStatus,
    pub created_at: i64,
    pub updated_at: i64,
    pub rev: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Turn {
    pub id: String,
    pub session_id: String,
    /// 会话内单调递增序号（从 1 开始）。
    pub ordinal: i64,
    pub intent: TurnIntent,
    pub status: TurnStatus,
    pub prompt: String,
    pub engine_turn_id: Option<String>,
    pub failure_kind: Option<String>,
    pub failure_message: Option<String>,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    pub rev: i64,
}

/// 任务代码改动行数汇总（相对基线，含未提交与未跟踪文件；用于通知列表与摘要展示）。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiffLineTotals {
    pub additions: i64,
    pub deletions: i64,
}

/// 任务一行摘要：最新会话与最新回合（任务栏、概览用，不含任何会话内容）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TaskBrief {
    #[serde(default)]
    pub awaiting_confirmation: bool,
    #[serde(default)]
    pub source: Option<TaskSource>,
    pub task_id: String,
    pub engine: String,
    /// 最新会话里最近一次记录到的实际模型；未采集到（旧回合、其他设备同步来的任务）时为空。
    pub model: Option<String>,
    pub exec_device: String,
    pub branch: Option<String>,
    pub turns: i64,
    pub turn_status: Option<String>,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub failure_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additions: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<i64>,
    /// 进行中或刚跑完的接力，只供本机界面画进度；接力数据不同步，其他设备上的任务始终为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<RelayBrief>,
    /// 核验状态，只供本机界面统一文案；普通任务与其他设备上的任务始终为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<AcceptanceBrief>,
}

/// 核验摘要：不含条目内容。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceBrief {
    pub state: crate::acceptance::AcceptanceState,
    /// 通过之后内容又变过
    pub stale: bool,
    pub headline: String,
    pub total: i64,
    pub ok: i64,
    pub gaps: i64,
}

/// 接力进度摘要：不含交接内容、路径与命令输出。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayBrief {
    /// `running` / `awaiting` / `done`
    pub status: String,
    pub current: i64,
    /// 全自动在当前棒停下，需要处理；半自动的正常等待为 false
    #[serde(default)]
    pub held: bool,
    /// 当前棒中断的原因，如 `quota_exhausted`
    #[serde(default)]
    pub failure: Option<String>,
    pub legs: Vec<RelayBriefLeg>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayBriefLeg {
    pub role: String,
    pub engine: String,
    /// `pending` / `running` / `awaiting` / `interrupted` / `confirmed`
    pub status: String,
}

/// 本机任务最新会话的 Git 定位信息（供 runner 批量计算任务栏 Git 交付状态，不跨设备上传）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTaskGitTarget {
    pub task_id: String,
    pub project_path: Option<String>,
    pub workspace_mode: WorkspaceMode,
    pub cwd: Option<String>,
    pub branch: Option<String>,
    pub base_commit: Option<String>,
    /// 用户为该任务手动指定的合并目标分支（仅本机元信息，不同步）。
    pub target_branch: Option<String>,
}

/// 一个回合消耗的 Token。`cached` 含在 `input` 内，`reasoning` 含在 `output` 内。
/// `input`/`output`/`total` 为回合累计账单值；`last_context`/`peak_context` 为单次模型调用的上下文占用，
/// `calls` 为本回合模型调用次数，`context_window` 为引擎上报的真实上下文窗口（未知时为空）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TurnUsage {
    pub turn_id: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub input: i64,
    pub cached: i64,
    pub output: i64,
    pub reasoning: i64,
    pub total: i64,
    #[serde(default)]
    pub calls: i64,
    #[serde(default)]
    pub last_context: i64,
    #[serde(default)]
    pub peak_context: i64,
    #[serde(default)]
    pub context_window: Option<i64>,
    /// 写入缓存的输入，含在 `input` 内；上游未上报时为空，不等于 0。
    #[serde(default)]
    pub cache_write: Option<i64>,
}

/// 单次运行的时间与结果，供活动统计按本地日期归集。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TurnActivity {
    /// `turn` 为任务回合；其余为辅助调用，只计 Token，不计任务与回合。
    pub purpose: String,
    /// 任务已删除时为去标识的随机键；辅助调用为空串。
    pub task_id: String,
    pub project_id: Option<String>,
    /// 同仓项目共用的分组键，与 `UsageFilter::project` 一致。
    pub project_key: Option<String>,
    pub engine: String,
    pub exec_device: String,
    pub task_status: String,
    pub status: String,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    /// 没有采集到（旧回合、其他设备同步来的回合）时为空，不等于 0。
    pub usage: Option<TurnUsage>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TurnItem {
    pub id: String,
    pub session_id: String,
    pub turn_id: String,
    /// 会话内单调递增序号（从 1 开始），也是客户端订阅续传的 `after_seq` 游标。
    pub seq: i64,
    pub kind: ItemKind,
    pub payload: serde_json::Value,
    pub created_at: i64,
}

/// 本地增量变更日志条目；`seq` 即推送游标。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Change {
    pub seq: i64,
    pub entity: String,
    pub entity_id: String,
    pub op: String,
    pub rev: i64,
    pub device_id: String,
    pub changed_at: i64,
}

/// 独立工作区（git worktree）单维度预检明细（仅本机使用，不跨设备同步）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreePreflightCheck {
    /// 检查项标识：`worktree_support` / `lock_files` / `permissions` / `disk_space`
    pub id: String,
    pub label: String,
    pub ok: bool,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_error: Option<String>,
}

/// 绑定目录与建任务时的独立工作区可用性预检结果（仅本机存储，不进入同步日志）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreePreflight {
    pub supported: bool,
    /// 预检决定的默认工作区模式：`Worktree` 或 `InPlace`。
    pub recommended_mode: WorkspaceMode,
    /// 不可用时给用户看的一句话中文原因摘要。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 不可用时的原始报错或诊断明细。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_error: Option<String>,
    /// 面向用户的可执行修复建议。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<String>,
    /// 四项预检明细（worktree 支持 / 锁文件 / 路径权限 / 磁盘余量）。
    #[serde(default)]
    pub checks: Vec<WorktreePreflightCheck>,
    /// 检测时的当前分支名（用于分支保护提示）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_branch: Option<String>,
    /// 是否为受保护分支（如 main / master / release/* 等）。
    #[serde(default)]
    pub protected_branch: bool,
    /// 降级为直接改原目录时的分支保护提示文案。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_protection_notice: Option<String>,
    /// 预检时间戳（毫秒 Unix 时间戳）。
    pub checked_at: i64,
}

/// 会话由隔离工作区自动降级为直接改原目录时的显性说明（仅本机存储，刷新/重启可持久化展示）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceFallbackInfo {
    /// 触发来源：`bind_preflight` / `task_preflight` / `runtime_fallback`
    pub source: String,
    /// 中文降级原因摘要。
    pub reason: String,
    /// 原始报错或诊断细节（供展开排查）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_error: Option<String>,
    /// 实际工作的原项目目录分支名（如 `feat`、`main`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// 当前分支是否为常见受保护分支。
    #[serde(default)]
    pub protected_branch: bool,
    /// 分支保护提示文案（降级后始终保留展示）。
    pub branch_protection_notice: String,
    /// 降级发生时间（毫秒 Unix 时间戳）。
    pub occurred_at: i64,
}

/// 项目 + 本机检出路径。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectView {
    #[serde(flatten)]
    pub project: Project,
    pub local_path: Option<String>,
    /// 绑定目录预检决定的本机默认工作区模式（仅本机 `project_checkouts`，不同步）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_workspace_mode: Option<WorkspaceMode>,
    /// 最近一次独立工作区预检结果（仅本机 `project_checkouts`，不同步）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_preflight: Option<WorktreePreflight>,
    /// 与其同属一个项目的团队项目 ID（跨空间展示合并用），仅 [`crate::Store::list_projects`] 填充。
    #[serde(default)]
    pub group_id: Option<String>,
    /// 已并入本项目的旧项目 ID，仅 [`crate::Store::list_projects`] 填充。
    #[serde(default)]
    pub merged_ids: Vec<String>,
}

/// 创建时的展示信息，仅保存在本机，不进入 Task 同步快照。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TaskSource {
    pub kind: String,
    pub name: Option<String>,
    pub group: Option<String>,
    /// 可选：关联的团队中心胶囊 ID（仅本机记录，用于回合完成后自动摘要回写与推进完成）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capsule_id: Option<String>,
    /// 可选：关联的团队中心胶囊编号（`#H-xx`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capsule_no: Option<i64>,
    /// 可选：关联胶囊所属的本地团队空间 ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
}

impl TaskSource {
    pub fn feishu(name: Option<&str>, group: Option<&str>) -> Self {
        Self {
            kind: "feishu".into(),
            name: name.map(str::to_owned),
            group: group.map(str::to_owned),
            capsule_id: None,
            capsule_no: None,
            space_id: None,
        }
    }
}

/// 新建任务入参。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewTask {
    #[serde(default)]
    pub source: Option<TaskSource>,
    pub title: Option<String>,
    pub project_id: Option<String>,
    /// 可选：临时会话归属空间（非临时任务自动继承所选项目的 `space_id`）。
    #[serde(default)]
    pub space_id: Option<String>,
    #[serde(default)]
    pub scratch: bool,
    /// 隔离 worktree（默认）或直接改项目目录；临时会话强制 `ScratchDir`。
    #[serde(default)]
    pub in_place: bool,
    /// 可选：隔离 worktree 的基准引用（分支名 / `origin/<branch>` / commit SHA）；为空时用当前 HEAD。
    #[serde(default)]
    pub base_ref: Option<String>,
    /// 可选：指定执行 Agent ID（如 `codex` / `claude` / `antigravity` / `opencode` / `grok` 等）；为空时使用默认 Agent。
    #[serde(default)]
    pub engine: Option<String>,
}

/// 任务执行中的实时进度快照（仅驻留本机内存，用于打开/切换或刷新任务页时立即还原实时模型与推理强度）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskLiveProgress {
    pub stage: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub started_at: i64,
    pub last_activity_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frozen_at: Option<i64>,
}

/// 单任务实时待审批快照（仅驻留本机内存，不落盘、不同步，供打开/刷新待处理任务时立即还原审批卡）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PendingApprovalSnapshot {
    pub approval_id: String,
    pub turn_id: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_root: Option<String>,
    #[serde(default)]
    pub dangerous: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub danger_reason: Option<String>,
    #[serde(default)]
    pub bot_managed: bool,
    #[serde(default)]
    pub can_bot_approve: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_location: Option<String>,
    #[serde(default)]
    pub params: serde_json::Value,
}

/// 任务详情视图（任务 + 当前会话 + 回合 + 条目）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskDetail {
    #[serde(default)]
    pub source: Option<TaskSource>,
    /// 由其他会话分叉而来时的来源信息（仅本机）。
    #[serde(default)]
    pub fork: Option<crate::store::fork::TaskFork>,
    /// 当前会话由隔离工作区自动降级为直接改原目录时的说明与分支保护提示（仅本机）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_fallback: Option<WorkspaceFallbackInfo>,
    /// 本任务单独指定的安全策略（`read_only` / `supervised` / `auto` / `full_access`；为空时跟随全局设置）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_policy: Option<String>,
    /// 当前活跃回合的实时进度与模型/推理强度快照（仅本机内存态，回合结束后为空）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_progress: Option<TaskLiveProgress>,
    /// 当前活跃回合的实时进度清单快照（仅本机内存态，回合结束后由 `planSnapshot` 承接）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_plan: Option<serde_json::Value>,
    /// 本机运行中的待审批快照（纯本机内存态，不落盘、不同步，避免前端漏接事件或被刷新覆盖导致审批卡不可见）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_approvals: Vec<PendingApprovalSnapshot>,
    pub task: Task,
    pub sessions: Vec<Session>,
    pub turns: Vec<Turn>,
    pub items: Vec<TurnItem>,
    #[serde(default)]
    pub usage: Vec<TurnUsage>,
}
