//! 原生流式 CLI 驱动：支持 Claude Code（双向 `stream-json` 长驻保活 + `set_permission_mode` 热切）
//! 与 Grok (`grok -p --output-format stream-json`)。
//!
//! 特点：
//! - 复用本机官方 CLI 登录态，绝不触碰凭据文件；
//! - Claude Code 采用 `-p --input-format stream-json --output-format stream-json --permission-prompt-tool stdio`
//!   长驻保活（默认空闲 TTL 10 分钟），同会话切换只读/执行通过 `control_request(set_permission_mode)` 热切，
//!   `--disallowedTools` 锁死不随阶段变化，保护 Anthropic `tools`（Token 0）前缀缓存；
//! - 只读阶段的写/执行工具与未确认只读 MCP 在 `can_use_tool` 审批回调中硬拦截（即使 `FullAccess` 亦绝不放行）；
//! - 实时解析 NDJSON 流式文本、思考过程、工具调用与 Token 用量，并支持随时中断。

use std::collections::HashSet;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot};

use crate::agents::DriverKind;
use crate::usage::Tokens;
use crate::engine::RuntimeMode;
use crate::env::{ProcessTreeGuard, apply_agent_proxy_env_tokio, isolate_process_group, kill_process_tree, quiet_tokio, tool_path};

/// Claude 双向 `stream-json` 长驻子进程默认空闲保活时长（10 分钟）。
pub const CLAUDE_IDLE_TTL: Duration = Duration::from_secs(600);
/// 回合结束后为等待后台任务而保持会话的最长时间，超过后按空闲会话回收。
pub const CLAUDE_BACKGROUND_MAX: Duration = Duration::from_secs(2 * 3600);
/// 新消息到来时，留给后台任务触发的自动续跑收尾的时间。
const AUTO_TURN_GRACE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct StreamCliRequest {
    pub driver: DriverKind,
    pub binary: std::path::PathBuf,
    pub extra_args: Vec<String>,
    pub cwd: std::path::PathBuf,
    pub prompt: String,
    pub system_append: Option<String>,
    pub resume_session_id: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: RuntimeMode,
    /// 只读分析阶段：禁止编辑/写入任何文件。
    pub read_only: bool,
    /// 可选 MCP 配置 JSON（供 Claude Code `--mcp-config` 按需挂接只读 L2 工具）。
    pub mcp_config_json: Option<String>,
    /// 本会话需要禁用的原生 MCP 服务名列表（锁死不随只读阶段变化：Claude 生成 `mcp__<srv>__*`，Grok 追加 `--disallowed-tools`）。
    pub disabled_mcp_servers: Vec<String>,
    /// 本会话需要停用的原生 Skill 名称列表（Claude 同时写 `Skill(<name>)` 与 `--settings skillOverrides`）。
    pub disabled_skills: Vec<String>,
    pub extra_env: Vec<(String, String)>,
}

/// Claude `can_use_tool` 审批回调的判定结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudePermissionDecision {
    Allow,
    Deny(String),
    AskUser,
}

/// 单回合 Claude 工具权限策略（每次回合可热更新，无需重启 CLI 或变更 `--disallowedTools`）。
#[derive(Debug, Clone)]
pub struct ClaudeTurnPermissionPolicy {
    pub read_only: bool,
    pub mode: RuntimeMode,
    /// 本机未确认只读的原生 MCP 服务名（只读阶段硬拦截，即使 FullAccess 亦绝不放行）。
    pub readonly_blocked_mcps: Vec<String>,
    /// 会话显式禁用的原生 MCP 服务名（全阶段硬拦截）。
    pub disabled_native_mcps: Vec<String>,
    /// 本会话由 DevPulse 挂载的只读受控 MCP 服务名（含别名，只读阶段允许）。
    pub readonly_allowed_mcps: Vec<String>,
}

/// 向长驻 Claude CLI stdin 回写 `control_response`（用于交互式工具审批）。
#[derive(Debug, Clone)]
pub struct ClaudeApprovalResponder {
    stdin_tx: mpsc::UnboundedSender<Value>,
    request_id: String,
    tool_input: Value,
}

impl ClaudeApprovalResponder {
    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self { stdin_tx: mpsc::unbounded_channel().0, request_id: "r".into(), tool_input: Value::Null }
    }

    pub fn respond(&self, allow: bool, deny_message: Option<&str>) -> Result<(), String> {
        let resp = build_control_permission_response(&self.request_id, allow, &self.tool_input, deny_message);
        self.stdin_tx
            .send(resp)
            .map_err(|_| "Claude 会话已关闭，无法回传审批结果".to_string())
    }
}

fn build_control_permission_response(
    request_id: &str,
    allow: bool,
    tool_input: &Value,
    deny_message: Option<&str>,
) -> Value {
    let body = if allow {
        json!({
            "behavior": "allow",
            "updatedInput": tool_input,
        })
    } else {
        json!({
            "behavior": "deny",
            "message": deny_message.unwrap_or("用户或只读策略拒绝执行该工具"),
            "interrupt": false,
        })
    };
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": body,
        }
    })
}

fn is_devpulse_readonly_mcp_server(srv_low: &str) -> bool {
    srv_low == "devpulse_kb"
        || srv_low.starts_with("devpulse_kb_")
        || srv_low == "devpulse_grafana"
        || srv_low.starts_with("devpulse_grafana_")
        || srv_low == "pds"
        || srv_low.starts_with("pds_")
}

/// 纯函数：在 Claude `can_use_tool` 审批回调中判定是否放行工具。
///
/// 安全红线（P0）：
/// - 任何被会话显式禁用的原生 MCP 工具在所有阶段一律硬拒；
/// - `read_only == true` 时（即使 `RuntimeMode::FullAccess`！）硬拦截一切写/编辑/命令执行工具
///   （`Edit`/`Write`/`MultiEdit`/`NotebookEdit`/`Bash`/`Shell`/`ExitPlanMode`/`Agent` 等）以及未确认只读的外部 MCP，
///   仅放行已知纯只读内置工具与 DevPulse 受控只读 MCP，确保只读阶段绝不能写。
pub fn evaluate_claude_tool_permission(
    tool_name: &str,
    _input: &Value,
    policy: &ClaudeTurnPermissionPolicy,
) -> ClaudePermissionDecision {
    let name = tool_name.trim();
    let lower = name.to_ascii_lowercase();
    let mcp_server = lower
        .strip_prefix("mcp__")
        .and_then(|rest| rest.split("__").next())
        .filter(|s| !s.is_empty());

    // 1. 会话显式停用的原生 MCP：全阶段硬拒
    if let Some(srv) = mcp_server
        && let Some(matched) = policy
            .disabled_native_mcps
            .iter()
            .find(|s| s.trim().eq_ignore_ascii_case(srv))
    {
        return ClaudePermissionDecision::Deny(format!(
            "已拦截会话停用的外部工具服务（{}）：{name}",
            matched.trim()
        ));
    }

    // 2. 只读阶段严格白名单 + 写工具硬拦截（即使 FullAccess 也绝不放行）
    if policy.read_only {
        if let Some(srv) = mcp_server {
            if policy
                .readonly_blocked_mcps
                .iter()
                .any(|s| s.trim().eq_ignore_ascii_case(srv))
            {
                return ClaudePermissionDecision::Deny(format!(
                    "只读分析阶段已硬拦截未确认只读的外部 MCP 工具：{name}"
                ));
            }
            if is_devpulse_readonly_mcp_server(srv)
                || policy
                    .readonly_allowed_mcps
                    .iter()
                    .any(|s| s.trim().eq_ignore_ascii_case(srv))
            {
                return ClaudePermissionDecision::Allow;
            }
            return ClaudePermissionDecision::Deny(format!(
                "只读分析阶段已硬拦截未确认只读的外部 MCP 工具：{name}"
            ));
        }

        if lower == "exitplanmode" {
            return ClaudePermissionDecision::Deny(
                "当前为只读模式，不能开始修改。请直接输出结论或拟改动方案，并结束本轮。".into(),
            );
        }

        if matches!(
            lower.as_str(),
            "edit"
                | "write"
                | "multiedit"
                | "notebookedit"
                | "write_file"
                | "edit_file"
                | "file_edit"
                | "file_write"
                | "apply_patch"
                | "delete_file"
                | "remove_file"
                | "create_file"
                | "patch"
                | "todowrite"
                | "bash"
                | "shell"
                | "run_command"
                | "execute"
                | "terminal"
                | "powershell"
                | "cmd"
                | "killshell"
                | "enterworktree"
                | "agent"
                | "task"
        ) {
            return ClaudePermissionDecision::Deny(format!(
                "只读分析阶段硬拦截写/执行工具 `{name}`：严禁修改文件或执行副作用命令，请仅使用只读工具完成分析定位。"
            ));
        }

        if matches!(
            lower.as_str(),
            "read"
                | "glob"
                | "grep"
                | "ls"
                | "listdir"
                | "list_dir"
                | "view"
                | "webfetch"
                | "websearch"
                | "todoread"
                | "notebookread"
                | "read_file"
                | "search"
                | "find"
                | "think"
                | "askuserquestion"
        ) {
            return ClaudePermissionDecision::Allow;
        }

        return ClaudePermissionDecision::Deny(format!(
            "只读分析阶段默认硬拦截未知工具 `{name}`，严禁产生写入或副作用。"
        ));
    }

    // 3. 正式执行阶段（read_only == false）
    if policy.mode == RuntimeMode::FullAccess {
        return ClaudePermissionDecision::Allow;
    }

    if let Some(srv) = mcp_server
        && (is_devpulse_readonly_mcp_server(srv)
            || policy
                .readonly_allowed_mcps
                .iter()
                .any(|s| s.trim().eq_ignore_ascii_case(srv)))
    {
        return ClaudePermissionDecision::Allow;
    }

    if matches!(
        lower.as_str(),
        "read" | "glob" | "grep" | "ls" | "listdir" | "list_dir" | "view" | "todoread" | "notebookread"
    ) {
        return ClaudePermissionDecision::Allow;
    }

    if policy.mode == RuntimeMode::Auto
        && matches!(
            lower.as_str(),
            "edit" | "write" | "multiedit" | "notebookedit" | "todowrite" | "exitplanmode"
        )
    {
        return ClaudePermissionDecision::Allow;
    }

    ClaudePermissionDecision::AskUser
}

#[derive(Debug, Clone, PartialEq)]
pub struct ObservedRateWindow {
    pub minutes: i64,
    pub used_percent: f64,
    pub resets_at: Option<i64>,
    pub group: Option<String>,
}

#[derive(Debug, Clone)]
pub enum StreamCliEvent {
    SessionId(String),
    Model(String),
    Effort(String),
    Delta { item_id: String, kind: String, text: String },
    Reasoning(String),
    AgentText(String),
    ToolUse { id: String, name: String, input: Value },
    ToolResult { tool_use_id: String, content: String, is_error: bool },
    /// 工具调用已登记为引擎侧任务（后台命令、子智能体）。
    TaskStarted { tool_use_id: String, task_id: String, background: bool, output_path: Option<String> },
    /// 引擎侧任务结束。`status` 为 `completed` / `failed` / `stopped`。
    TaskFinished {
        tool_use_id: String,
        task_id: String,
        status: String,
        exit_code: Option<i64>,
        output_path: Option<String>,
        duration_ms: Option<i64>,
        summary: String,
    },
    Usage {
        tokens: Tokens,
        /// 所属消息；同一消息会分多帧重复上报，据此去重。
        message_id: Option<String>,
        /// `true` 表示回合末汇总累计值（如 `result.usage`）；`false` 表示单次模型调用的实时上下文占用（如 `assistant.message.usage`）。
        is_cumulative: bool,
        /// 引擎上报的真实上下文窗口（如 Claude `result.modelUsage.<model>.contextWindow`）。
        context_window: Option<i64>,
    },
    RateLimit(ObservedRateWindow),
    /// Claude 权限回调硬拦截工具（如只读阶段尝试写文件或调用停用 MCP）。
    PermissionBlocked { tool_name: String, reason: String },
    /// Claude 请求人工审批工具（Supervised / Auto 下受控执行）。
    ApprovalRequest {
        request_id: String,
        tool_name: String,
        input: Value,
        responder: ClaudeApprovalResponder,
    },
}

#[derive(Debug, Clone)]
pub struct StreamCliOutcome {
    pub session_id: Option<String>,
    pub final_text: Option<String>,
    pub interrupted: bool,
    pub error: Option<String>,
}

fn permission_mode_arg(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::Supervised => "default",
        RuntimeMode::Auto => "acceptEdits",
        RuntimeMode::FullAccess => "bypassPermissions",
    }
}

pub fn permission_mode_for_turn(read_only: bool, mode: RuntimeMode) -> &'static str {
    if read_only { "plan" } else { permission_mode_arg(mode) }
}

/// Grok CLI 传参阈值：短于此字节数直接走 `-p <PROMPT>`（同时兼容 1.0.41 强制要求 `--single <PROMPT>` 与 1.0.106/2.x），
/// 超过阈值回退 stdin 规避 Windows CreateProcess 命令行长度上限。
const GROK_INLINE_PROMPT_MAX_BYTES: usize = 12_000;

fn grok_uses_inline_prompt(req: &StreamCliRequest) -> bool {
    req.driver == DriverKind::GrokStream
        && !req.prompt.is_empty()
        && req.prompt.len() <= GROK_INLINE_PROMPT_MAX_BYTES
}

/// 为 Claude / Grok 构建确定性命令行参数列表（纯函数，便于单测验证只读禁写与前缀稳定性）。
///
/// P0 缓存保护（Claude）：
/// - 启用双向 `--input-format stream-json --output-format stream-json --permission-prompt-tool stdio`；
/// - 锁死 `--disallowedTools` 不随 `read_only` 增删（避免从 Token 0 打碎 Anthropic `tools` 缓存）；
/// - 只读/执行切换由运行期 `control_request(set_permission_mode)` + `can_use_tool` 审批回调硬拦截保障。
pub fn build_cli_args(req: &StreamCliRequest) -> Result<Vec<String>, String> {
    let mut args: Vec<String> = Vec::new();
    match req.driver {
        DriverKind::ClaudeStream => {
            let perm = permission_mode_for_turn(req.read_only, req.mode);
            args.extend(
                [
                    "-p",
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--include-partial-messages",
                    "--permission-prompt-tool",
                    "stdio",
                    "--permission-mode",
                    perm,
                ]
                .into_iter()
                .map(str::to_string),
            );
            // P0：锁死 --disallowedTools 不随 read_only 变化，只读禁写改为 can_use_tool 回调硬拦截
            let (disallowed, extra_after_dis) = crate::agents::mcp_merge::merge_claude_disallowed_tools(
                false,
                &req.disabled_mcp_servers,
                &req.disabled_skills,
                &req.extra_args,
            );
            if !disallowed.is_empty() {
                args.push("--disallowedTools".into());
                args.push(disallowed.join(","));
            }
            let (settings_json, remaining_extra) =
                crate::agents::mcp_merge::merge_claude_settings_arg(&req.disabled_skills, &extra_after_dis);
            if let Some(sj) = settings_json {
                args.push("--settings".into());
                args.push(sj);
            }
            if let Some(ref m) = req.model {
                args.push("--model".into());
                args.push(m.clone());
            }
            if let Some(ref e) = req.effort {
                args.push("--effort".into());
                args.push(e.clone());
            }
            if let Some(ref sid) = req.resume_session_id {
                args.push("--resume".into());
                args.push(sid.clone());
            }
            if let Some(ref sys) = req.system_append
                && !sys.trim().is_empty()
            {
                args.push("--append-system-prompt".into());
                args.push(sys.clone());
            }
            if let Some(ref mcp_json) = req.mcp_config_json
                && !mcp_json.trim().is_empty()
            {
                args.push("--mcp-config".into());
                args.push(mcp_json.clone());
            }
            args.extend(remaining_extra);
            Ok(args)
        }
        DriverKind::GrokStream => {
            // ARC-03：Grok 只读阶段升级为 `--permission-mode plan` + `--disallowed-tools Edit,Write`，
            // 系统指令升级为原生 `--rules <RULES>`（不再降格拼入 stdin 用户文本）；
            // 兼容旧版 Grok 1.0.41 强制要求 `--single <PROMPT>` 与新版 1.0.106/2.x：常规长度直接传 `-p <PROMPT>`。
            let perm = if req.read_only { "plan" } else { permission_mode_arg(req.mode) };
            args.push("-p".into());
            if grok_uses_inline_prompt(req) {
                args.push(req.prompt.clone());
            }
            args.extend(
                [
                    "--output-format",
                    "stream-json",
                    "--include-partial-messages",
                    "--permission-mode",
                    perm,
                ]
                .into_iter()
                .map(str::to_string),
            );
            if req.read_only {
                let mut dis: Vec<String> = vec!["Edit".into(), "Write".into()];
                for srv in &req.disabled_mcp_servers {
                    let s = srv.trim();
                    if !s.is_empty() {
                        dis.push(format!("mcp__{s}__*"));
                    }
                }
                dis.sort();
                dis.dedup();
                args.push("--disallowed-tools".into());
                args.push(dis.join(","));
            } else if req.mode == RuntimeMode::FullAccess {
                args.push("--always-approve".into());
            } else if req.mode == RuntimeMode::Auto {
                // Grok 2.x 无人值守时 `acceptEdits` 仍会拒绝自己的编辑，须显式放行改文件；其余操作照旧不放行
                for tool in ["Edit", "Write"] {
                    args.push("--allow".into());
                    args.push(tool.into());
                }
            }
            if let Some(ref sys) = req.system_append
                && !sys.trim().is_empty()
            {
                args.push("--rules".into());
                args.push(sys.clone());
            }
            if let Some(ref m) = req.model {
                args.push("--model".into());
                args.push(m.clone());
            }
            if let Some(ref e) = req.effort {
                args.push("--reasoning-effort".into());
                args.push(e.clone());
            }
            if let Some(ref sid) = req.resume_session_id {
                args.push("--resume".into());
                args.push(sid.clone());
            }
            args.extend(req.extra_args.iter().cloned());
            Ok(args)
        }
        _ => Err("不支持的流式 CLI 驱动类型".into()),
    }
}

/// 计算 Claude 长驻会话的配置指纹（排除 `read_only`、`mode` 与 `resume_session_id`，确保切阶段热切权限而不重启进程）。
pub fn compute_claude_session_fingerprint(
    req: &StreamCliRequest,
    stable_system_prompt: Option<&str>,
) -> String {
    let mut h = Sha256::new();
    h.update(req.binary.to_string_lossy().as_bytes());
    h.update(b"\0");
    h.update(req.cwd.to_string_lossy().as_bytes());
    h.update(b"\0");
    if let Some(ref m) = req.model {
        h.update(b"M:");
        h.update(m.as_bytes());
    }
    h.update(b"\0");
    if let Some(ref e) = req.effort {
        h.update(b"E:");
        h.update(e.as_bytes());
    }
    h.update(b"\0");
    if let Some(sys) = stable_system_prompt {
        h.update(b"S:");
        h.update(sys.as_bytes());
    }
    h.update(b"\0");
    if let Some(ref mcp) = req.mcp_config_json {
        h.update(b"MCP:");
        h.update(mcp.as_bytes());
    }
    h.update(b"\0");
    let (disallowed, extra_after_dis) = crate::agents::mcp_merge::merge_claude_disallowed_tools(
        false,
        &req.disabled_mcp_servers,
        &req.disabled_skills,
        &req.extra_args,
    );
    h.update(b"DIS:");
    h.update(disallowed.join(",").as_bytes());
    h.update(b"\0");
    let (settings_json, remaining_extra) =
        crate::agents::mcp_merge::merge_claude_settings_arg(&req.disabled_skills, &extra_after_dis);
    if let Some(ref sj) = settings_json {
        h.update(b"SET:");
        h.update(sj.as_bytes());
    }
    h.update(b"\0");
    for a in &remaining_extra {
        h.update(a.as_bytes());
        h.update(b"\x1f");
    }
    h.update(b"\0");
    let mut env_sorted = req.extra_env.clone();
    env_sorted.sort();
    for (k, v) in &env_sorted {
        h.update(k.as_bytes());
        h.update(b"=");
        h.update(v.as_bytes());
        h.update(b"\x1f");
    }
    hex::encode(h.finalize())[..24].to_string()
}

struct ClaudeConn {
    child: Child,
    lines: tokio::io::Lines<BufReader<ChildStdout>>,
    current_permission_mode: String,
    stderr_handle: Option<tokio::task::JoinHandle<String>>,
    writer_handle: tokio::task::JoinHandle<()>,
}

/// 双向 `stream-json` 长驻 Claude Code 会话：
/// - 跨多轮复用同一子进程，默认空闲保活 10 分钟（`CLAUDE_IDLE_TTL`）；
/// - 通过 `control_request(set_permission_mode)` 热切只读 (`plan`) / 执行 (`default`/`acceptEdits`/`bypassPermissions`)；
/// - 通过 `control_request(can_use_tool)` 在审批回调层硬拦截只读阶段的写/执行工具与未确认只读 MCP。
pub struct PersistentClaudeSession {
    config_fingerprint: String,
    idle_ttl: Duration,
    pid: Option<u32>,
    alive: AtomicBool,
    session_id: Mutex<Option<String>>,
    last_active_at: Mutex<Instant>,
    stdin_tx: Mutex<Option<mpsc::UnboundedSender<Value>>>,
    pg_guard: Mutex<Option<ProcessTreeGuard>>,
    conn: tokio::sync::Mutex<Option<ClaudeConn>>,
    /// 仍在后台运行的引擎侧任务 ID。
    background: Mutex<HashSet<String>>,
    /// 等待连接的新回合数；大于 0 时后台读取应尽快让出。
    waiting_turns: AtomicUsize,
    turn_waiting: tokio::sync::Notify,
}

struct TurnWaiter<'a>(&'a AtomicUsize);
impl Drop for TurnWaiter<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl PersistentClaudeSession {
    pub fn spawn(
        req: &StreamCliRequest,
        config_fingerprint: String,
        idle_ttl: Duration,
    ) -> Result<Arc<Self>, String> {
        if req.driver != DriverKind::ClaudeStream {
            return Err("PersistentClaudeSession 仅支持 ClaudeStream 驱动".into());
        }
        let args = build_cli_args(req)?;
        let initial_perm = permission_mode_for_turn(req.read_only, req.mode).to_string();

        let mut cmd = Command::new(&req.binary);
        cmd.current_dir(crate::win_longpath::short_path_for_process_cwd(&req.cwd))
            .env("PATH", tool_path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        apply_agent_proxy_env_tokio(&mut cmd);
        for (k, v) in &req.extra_env {
            cmd.env(k, v);
        }
        cmd.args(&args);
        quiet_tokio(&mut cmd);
        isolate_process_group(&mut cmd);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("无法启动 {}：{e}", req.binary.display()))?;
        let pid = child.id();
        let pg_guard = ProcessTreeGuard::new(pid);

        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| "无法打开 Claude 子进程标准输入".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "无法打开 Claude 子进程标准输出".to_string())?;
        let stderr_handle = child.stderr.take().map(|err| {
            tokio::spawn(async move {
                let mut buf = String::new();
                let mut r = BufReader::new(err);
                let mut line = String::new();
                while r.read_line(&mut line).await.unwrap_or(0) > 0 {
                    if buf.len() < 4096 {
                        buf.push_str(&line);
                    }
                    line.clear();
                }
                buf
            })
        });

        let (tx, mut rx) = mpsc::unbounded_channel::<Value>();
        let writer_handle = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if let Ok(mut line) = serde_json::to_string(&msg) {
                    line.push('\n');
                    if stdin.write_all(line.as_bytes()).await.is_err() {
                        break;
                    }
                    if stdin.flush().await.is_err() {
                        break;
                    }
                }
            }
            let _ = stdin.shutdown().await;
        });

        Ok(Arc::new(Self {
            config_fingerprint,
            idle_ttl,
            pid,
            alive: AtomicBool::new(true),
            session_id: Mutex::new(req.resume_session_id.clone()),
            last_active_at: Mutex::new(Instant::now()),
            stdin_tx: Mutex::new(Some(tx)),
            pg_guard: Mutex::new(Some(pg_guard)),
            conn: tokio::sync::Mutex::new(Some(ClaudeConn {
                child,
                lines: BufReader::new(stdout).lines(),
                current_permission_mode: initial_perm,
                stderr_handle,
                writer_handle,
            })),
            background: Mutex::new(HashSet::new()),
            waiting_turns: AtomicUsize::new(0),
            turn_waiting: tokio::sync::Notify::new(),
        }))
    }

    pub fn config_fingerprint(&self) -> &str {
        &self.config_fingerprint
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub fn session_id(&self) -> Option<String> {
        self.session_id.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub fn is_expired(&self) -> bool {
        if self.has_background() && self.conn.try_lock().is_err() {
            return false;
        }
        self.last_active_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed()
            >= self.idle_ttl
    }

    pub fn idle_ttl(&self) -> Duration {
        self.idle_ttl
    }

    pub fn has_background(&self) -> bool {
        !self.background.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// 单独停止一个后台任务；结果由随后的任务结束通知给出。
    pub fn stop_task(&self, task_id: &str) -> Result<(), String> {
        self.send_stdin(json!({
            "type": "control_request",
            "request_id": format!("dp-stop-{}", devpulse_core::ids::new_id()),
            "request": { "subtype": "stop_task", "task_id": task_id }
        }))
    }

    fn track_background(&self, v: &Value) {
        if v.get("type").and_then(Value::as_str) != Some("system") {
            return;
        }
        let id = v.get("task_id").and_then(Value::as_str);
        let mut set = self.background.lock().unwrap_or_else(|e| e.into_inner());
        match (v.get("subtype").and_then(Value::as_str), id) {
            (Some("task_started"), Some(id)) if v.get("is_backgrounded").and_then(Value::as_bool) == Some(true) => {
                set.insert(id.to_string());
            }
            (Some("task_notification"), Some(id)) => {
                set.remove(id);
            }
            (Some("background_tasks_changed"), _) => {
                if let Some(tasks) = v.get("tasks").and_then(Value::as_array) {
                    *set = tasks.iter().filter_map(|t| t.get("task_id")?.as_str().map(str::to_string)).collect();
                }
            }
            _ => {}
        }
    }

    /// 回合之间继续读取输出，直到后台任务全部结束、有新回合等待或超过 `max`。
    ///
    /// 后台任务结束后 Claude 会自动续跑一轮并多发一个 `result`；不在这里读掉，下一回合会把它当成自己的结果。
    /// 续跑期间没有人可以审批，需要审批的工具一律拒绝。会话进程退出时返回 `false`。
    pub async fn pump_background(
        &self,
        policy: &ClaudeTurnPermissionPolicy,
        max: Duration,
        mut on_event: impl FnMut(StreamCliEvent),
    ) -> bool {
        // 已有新回合拿到连接时由它接着读
        let Ok(mut guard) = self.conn.try_lock() else { return self.is_alive() };
        let Some(conn) = guard.as_mut() else { return false };
        let delta_item_id = format!("stream-{}", devpulse_core::ids::new_id());
        let mut session_id = self.session_id();
        let (mut final_text, mut stream_err) = (None, None);
        let deadline = Instant::now() + max;
        let mut auto_turn = false;
        let mut linger: Option<Instant> = None;
        let mut yield_by: Option<Instant> = None;
        let mut interrupted = false;
        let alive = loop {
            let waiting = self.waiting_turns.load(Ordering::SeqCst) > 0;
            if !auto_turn && (waiting || Instant::now() >= deadline) {
                break true;
            }
            if auto_turn && waiting && yield_by.is_none() {
                yield_by = Some(Instant::now() + AUTO_TURN_GRACE);
            }
            if !auto_turn && !self.has_background() {
                // 最后一个任务结束后，稍等自动续跑开始
                let until = *linger.get_or_insert_with(|| Instant::now() + Duration::from_secs(3));
                if Instant::now() >= until {
                    break true;
                }
            } else {
                linger = None;
            }
            if yield_by.is_some_and(|t| Instant::now() >= t) {
                if interrupted {
                    break false;
                }
                interrupted = true;
                yield_by = Some(Instant::now() + Duration::from_secs(2));
                let _ = self.send_stdin(json!({
                    "type": "control_request",
                    "request_id": format!("dp-int-{}", devpulse_core::ids::new_id()),
                    "request": { "subtype": "interrupt" }
                }));
            }
            let wake = [linger, yield_by].into_iter().flatten().min().unwrap_or(deadline.max(Instant::now() + Duration::from_secs(1)));
            tokio::select! {
                line = conn.lines.next_line() => {
                    let Ok(Some(line)) = line else { break false };
                    let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
                    self.track_background(&v);
                    match v.get("type").and_then(Value::as_str).unwrap_or("") {
                        "control_request" => self.handle_control_request(&v, policy, false, &mut on_event),
                        "control_response" => {}
                        ty => {
                            if ty == "assistant" || (ty == "system" && v.get("subtype").and_then(Value::as_str) == Some("init")) {
                                auto_turn = true;
                            }
                            process_json_event(&v, &delta_item_id, &mut session_id, &mut final_text, &mut stream_err, &mut on_event);
                            if ty == "result" {
                                auto_turn = false;
                                yield_by = None;
                            }
                        }
                    }
                }
                _ = self.turn_waiting.notified() => {}
                _ = tokio::time::sleep_until(wake.into()) => {}
            }
        };
        self.touch();
        if !alive {
            self.alive.store(false, Ordering::SeqCst);
            let _ = self.stdin_tx.lock().unwrap_or_else(|e| e.into_inner()).take();
            conn.writer_handle.abort();
            kill_process_tree(&mut conn.child).await;
            if let Some(mut g) = self.pg_guard.lock().unwrap_or_else(|e| e.into_inner()).take() {
                g.disarm();
            }
            *guard = None;
        }
        alive
    }

    fn touch(&self) {
        *self.last_active_at.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    fn send_stdin(&self, msg: Value) -> Result<(), String> {
        let tx = self
            .stdin_tx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| "Claude 标准输入通道已关闭".to_string())?;
        tx.send(msg)
            .map_err(|_| "Claude 标准输入写入失败（子进程已退出）".to_string())
    }

    fn current_stdin_tx(&self) -> Option<mpsc::UnboundedSender<Value>> {
        self.stdin_tx.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 在长驻 Claude 进程上执行一轮对话：
    /// - 如需切换只读/执行权限档位，先发送 `control_request(set_permission_mode)` 热切并等待确认；
    /// - 仅在发送用户消息前检测到进程失效或热切失败时返回 `Err`，供调用方透明以 `--resume` 重建；
    /// - 收到本轮 `result` 后立刻返回，保持进程存活等待后续复用。
    pub async fn run_turn(
        &self,
        prompt: &str,
        policy: &ClaudeTurnPermissionPolicy,
        cancel_rx: &mut oneshot::Receiver<()>,
        mut on_event: impl FnMut(StreamCliEvent),
    ) -> Result<StreamCliOutcome, String> {
        if !self.is_alive() {
            return Err("Claude 长驻进程已结束".into());
        }
        let mut conn_guard = {
            self.waiting_turns.fetch_add(1, Ordering::SeqCst);
            let _waiter = TurnWaiter(&self.waiting_turns);
            self.turn_waiting.notify_one();
            self.conn.lock().await
        };
        let conn = match conn_guard.as_mut() {
            Some(c) => c,
            None => {
                self.alive.store(false, Ordering::SeqCst);
                return Err("Claude 长驻连接已关闭".into());
            }
        };

        // 检查子进程在空闲期间是否已退出
        if let Ok(Some(_)) = conn.child.try_wait() {
            self.alive.store(false, Ordering::SeqCst);
            return Err("Claude 长驻进程在空闲期间已退出".into());
        }

        let mut session_id = self.session_id();
        let desired_perm = permission_mode_for_turn(policy.read_only, policy.mode);

        // 1. 若只读/执行权限档位变更，热切 permission_mode（不重启进程、不改 --disallowedTools）
        if conn.current_permission_mode != desired_perm {
            let req_id = format!("dp-perm-{}", devpulse_core::ids::new_id());
            let ctrl = json!({
                "type": "control_request",
                "request_id": req_id,
                "request": {
                    "subtype": "set_permission_mode",
                    "mode": desired_perm,
                }
            });
            if let Err(e) = self.send_stdin(ctrl) {
                self.alive.store(false, Ordering::SeqCst);
                return Err(e);
            }
            let switch_ok = tokio::time::timeout(Duration::from_secs(10), async {
                while let Ok(Some(line)) = conn.lines.next_line().await {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                        continue;
                    };
                    if let Some(sid) = v
                        .get("session_id")
                        .or_else(|| v.get("sessionId"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        && session_id.as_deref() != Some(sid)
                    {
                        session_id = Some(sid.to_string());
                        *self.session_id.lock().unwrap_or_else(|e| e.into_inner()) = session_id.clone();
                        on_event(StreamCliEvent::SessionId(sid.to_string()));
                    }
                    self.track_background(&v);
                    emit_task_event(&v, &mut on_event);
                    if v.get("type").and_then(Value::as_str) == Some("control_response") {
                        let resp_obj = v.get("response").unwrap_or(&Value::Null);
                        let resp_id = resp_obj
                            .get("request_id")
                            .or_else(|| v.get("request_id"))
                            .and_then(Value::as_str);
                        if resp_id == Some(req_id.as_str()) {
                            let ok = resp_obj.get("subtype").and_then(Value::as_str) != Some("error");
                            return Ok(ok);
                        }
                    }
                }
                Err("Claude 在热切权限期间提前退出".to_string())
            })
            .await;

            match switch_ok {
                Ok(Ok(true)) => {
                    conn.current_permission_mode = desired_perm.to_string();
                }
                Ok(Ok(false)) => {
                    self.alive.store(false, Ordering::SeqCst);
                    return Err("Claude 拒绝 set_permission_mode 热切".into());
                }
                Ok(Err(e)) => {
                    self.alive.store(false, Ordering::SeqCst);
                    return Err(e);
                }
                Err(_) => {
                    self.alive.store(false, Ordering::SeqCst);
                    return Err("Claude set_permission_mode 热切超时".into());
                }
            }
        }

        // 2. 发送本轮用户消息（stream-json NDJSON）
        let user_msg = json!({
            "type": "user",
            "message": {
                "role": "user",
                "content": prompt,
            }
        });
        if let Err(e) = self.send_stdin(user_msg) {
            self.alive.store(false, Ordering::SeqCst);
            return Err(e);
        }

        // 3. 流式读取本轮输出直到 `result`（或被取消 / 子进程异常退出）
        let mut final_text: Option<String> = None;
        let mut plain_buf = String::new();
        let mut stream_err: Option<String> = None;
        let mut interrupted = false;
        let mut process_died = false;
        let delta_item_id = format!("stream-{}", devpulse_core::ids::new_id());

        loop {
            tokio::select! {
                _ = &mut *cancel_rx => {
                    interrupted = true;
                    let int_id = format!("dp-int-{}", devpulse_core::ids::new_id());
                    let _ = self.send_stdin(json!({
                        "type": "control_request",
                        "request_id": int_id,
                        "request": { "subtype": "interrupt" }
                    }));
                    // 给长驻进程最多 1.5s 优雅收尾当前回合；若未按期结束则强杀进程树防残留写盘
                    let graceful = tokio::time::timeout(Duration::from_millis(1500), async {
                        while let Ok(Some(line)) = conn.lines.next_line().await {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                                self.track_background(&v);
                                emit_task_event(&v, &mut on_event);
                                if v.get("type").and_then(Value::as_str) == Some("result") {
                                    return true;
                                }
                            }
                        }
                        false
                    })
                    .await
                    .unwrap_or(false);
                    if !graceful {
                        process_died = true;
                    }
                    break;
                }
                line_res = conn.lines.next_line() => {
                    match line_res {
                        Ok(Some(line)) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                                let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
                                self.track_background(&v);
                                if ty == "control_request" {
                                    self.handle_control_request(&v, policy, true, &mut on_event);
                                    continue;
                                }
                                if ty == "control_response" || is_foreign_auto_result(&v) {
                                    continue;
                                }
                                process_json_event(
                                    &v,
                                    &delta_item_id,
                                    &mut session_id,
                                    &mut final_text,
                                    &mut stream_err,
                                    &mut on_event,
                                );
                                if session_id.is_some() {
                                    *self.session_id.lock().unwrap_or_else(|e| e.into_inner()) = session_id.clone();
                                }
                                if ty == "result" {
                                    break;
                                }
                            } else {
                                if !plain_buf.is_empty() {
                                    plain_buf.push('\n');
                                }
                                plain_buf.push_str(trimmed);
                                on_event(StreamCliEvent::Delta {
                                    item_id: delta_item_id.clone(),
                                    kind: "agent".into(),
                                    text: format!("{trimmed}\n"),
                                });
                            }
                        }
                        Ok(None) => {
                            process_died = true;
                            break;
                        }
                        Err(e) => {
                            stream_err = Some(format!("读取 Claude 输出失败：{e}"));
                            process_died = true;
                            break;
                        }
                    }
                }
            }
        }

        self.touch();

        if process_died {
            self.alive.store(false, Ordering::SeqCst);
            let _ = self.stdin_tx.lock().unwrap_or_else(|e| e.into_inner()).take();
            conn.writer_handle.abort();
            let status = if interrupted {
                kill_process_tree(&mut conn.child).await;
                None
            } else {
                let st = tokio::time::timeout(Duration::from_secs(2), conn.child.wait())
                    .await
                    .ok()
                    .and_then(|r| r.ok());
                if st.is_none() {
                    kill_process_tree(&mut conn.child).await;
                }
                st
            };
            if let Some(mut g) = self.pg_guard.lock().unwrap_or_else(|e| e.into_inner()).take() {
                g.disarm();
            }
            let stderr_text = if interrupted {
                String::new()
            } else {
                match conn.stderr_handle.take() {
                    Some(h) => tokio::time::timeout(Duration::from_secs(1), h)
                        .await
                        .ok()
                        .and_then(|r| r.ok())
                        .unwrap_or_default()
                        .trim()
                        .to_string(),
                    None => String::new(),
                }
            };
            *conn_guard = None;
            if final_text.is_none() && !plain_buf.trim().is_empty() {
                final_text = Some(plain_buf);
            }
            let error = if interrupted {
                None
            } else if stream_err.is_some() {
                stream_err
            } else if !status.is_some_and(|s| s.success()) {
                let msg = if !stderr_text.is_empty() {
                    stderr_text
                } else if let Some(ref t) = final_text {
                    t.chars().take(400).collect()
                } else {
                    format!("Claude 长驻进程意外退出（{:?}）", status.and_then(|s| s.code()))
                };
                Some(msg)
            } else {
                None
            };
            return Ok(StreamCliOutcome {
                session_id,
                final_text,
                interrupted,
                error,
            });
        }

        if final_text.is_none() && !plain_buf.trim().is_empty() {
            final_text = Some(plain_buf);
        }
        Ok(StreamCliOutcome {
            session_id,
            final_text,
            interrupted,
            error: if interrupted { None } else { stream_err },
        })
    }

    fn handle_control_request(
        &self,
        v: &Value,
        policy: &ClaudeTurnPermissionPolicy,
        can_ask: bool,
        on_event: &mut impl FnMut(StreamCliEvent),
    ) {
        let request_id = v
            .get("request_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let req = v.get("request").unwrap_or(&Value::Null);
        let subtype = req.get("subtype").and_then(Value::as_str).unwrap_or("");
        if subtype == "can_use_tool" {
            let tool_name = req
                .get("tool_name")
                .or_else(|| req.get("toolName"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let input = req.get("input").cloned().unwrap_or_else(|| json!({}));
            let decision = match evaluate_claude_tool_permission(&tool_name, &input, policy) {
                ClaudePermissionDecision::AskUser if !can_ask => ClaudePermissionDecision::Deny(format!(
                    "后台任务结束后的自动续跑不能审批工具（{tool_name}），请在下一条消息中继续"
                )),
                d => d,
            };
            match decision {
                ClaudePermissionDecision::Allow => {
                    let _ = self.send_stdin(build_control_permission_response(
                        &request_id,
                        true,
                        &input,
                        None,
                    ));
                }
                ClaudePermissionDecision::Deny(reason) => {
                    let _ = self.send_stdin(build_control_permission_response(
                        &request_id,
                        false,
                        &input,
                        Some(&reason),
                    ));
                    on_event(StreamCliEvent::PermissionBlocked { tool_name, reason });
                }
                ClaudePermissionDecision::AskUser => {
                    if let Some(stdin_tx) = self.current_stdin_tx() {
                        on_event(StreamCliEvent::ApprovalRequest {
                            request_id: request_id.clone(),
                            tool_name,
                            input: input.clone(),
                            responder: ClaudeApprovalResponder {
                                stdin_tx,
                                request_id,
                                tool_input: input,
                            },
                        });
                    } else {
                        let _ = self.send_stdin(build_control_permission_response(
                            &request_id,
                            false,
                            &input,
                            Some("会话输入通道已关闭"),
                        ));
                    }
                }
            }
        } else {
            let _ = self.send_stdin(json!({
                "type": "control_response",
                "response": {
                    "subtype": "error",
                    "request_id": request_id,
                    "error": format!("不支持的 control_request subtype: {subtype}"),
                }
            }));
        }
    }

    pub async fn shutdown(&self) {
        self.alive.store(false, Ordering::SeqCst);
        let _ = self.stdin_tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Ok(mut guard) = self.conn.try_lock()
            && let Some(mut c) = guard.take()
        {
            c.writer_handle.abort();
            if let Some(h) = c.stderr_handle.take() {
                h.abort();
            }
            kill_process_tree(&mut c.child).await;
            if let Some(mut g) = self.pg_guard.lock().unwrap_or_else(|e| e.into_inner()).take() {
                g.disarm();
            }
            return;
        }
        // 若回合正在执行中未能立即拿到 conn 锁，直接 drop ProcessTreeGuard 强杀整个进程组
        let _ = self.pg_guard.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
}

/// 启动并执行单轮 Claude / Grok CLI 流式任务，直到结束或收到 `cancel_rx` 中断信号。
pub async fn run_turn(
    req: StreamCliRequest,
    mut cancel_rx: oneshot::Receiver<()>,
    mut on_event: impl FnMut(StreamCliEvent),
) -> StreamCliOutcome {
    let args = match build_cli_args(&req) {
        Ok(a) => a,
        Err(e) => {
            return StreamCliOutcome {
                session_id: None,
                final_text: None,
                interrupted: false,
                error: Some(e),
            };
        }
    };
    let mut cmd = Command::new(&req.binary);
    cmd.current_dir(crate::win_longpath::short_path_for_process_cwd(&req.cwd))
        .env("PATH", tool_path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    apply_agent_proxy_env_tokio(&mut cmd);
    for (k, v) in &req.extra_env {
        cmd.env(k, v);
    }
    cmd.args(&args);

    quiet_tokio(&mut cmd);
    isolate_process_group(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return StreamCliOutcome {
                session_id: None,
                final_text: None,
                interrupted: false,
                error: Some(format!("无法启动 {}：{e}", req.binary.display())),
            };
        }
    };
    let mut pg_guard = ProcessTreeGuard::new(child.id());

    // 将 prompt 通过 stdin 写入（Grok 短提示已通过 `-p <PROMPT>` 传递时直接关闭 stdin，避免重复喂入并兼容 1.0.41）
    if let Some(mut stdin) = child.stdin.take() {
        if !grok_uses_inline_prompt(&req) {
            let _ = stdin.write_all(req.prompt.as_bytes()).await;
        }
        let _ = stdin.shutdown().await;
    }

    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            kill_process_tree(&mut child).await;
            pg_guard.disarm();
            return StreamCliOutcome {
                session_id: None,
                final_text: None,
                interrupted: false,
                error: Some("无法读取子进程标准输出".into()),
            };
        }
    };
    let stderr_handle = child.stderr.take().map(|err| {
        tokio::spawn(async move {
            let mut buf = String::new();
            let mut r = BufReader::new(err);
            let mut line = String::new();
            while r.read_line(&mut line).await.unwrap_or(0) > 0 {
                if buf.len() < 4096 {
                    buf.push_str(&line);
                }
                line.clear();
            }
            buf
        })
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut session_id: Option<String> = None;
    let mut final_text: Option<String> = None;
    let mut plain_buf = String::new();
    let mut stream_err: Option<String> = None;
    let mut interrupted = false;
    let delta_item_id = format!("stream-{}", devpulse_core::ids::new_id());

    loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                interrupted = true;
                if let Some(ref h) = stderr_handle {
                    h.abort();
                }
                kill_process_tree(&mut child).await;
                pg_guard.disarm();
                break;
            }
            line_res = lines.next_line() => {
                match line_res {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                            process_json_event(&v, &delta_item_id, &mut session_id, &mut final_text, &mut stream_err, &mut on_event);
                        } else {
                            // 兼容某些 CLI 输出非 JSON 纯文本行
                            if !plain_buf.is_empty() {
                                plain_buf.push('\n');
                            }
                            plain_buf.push_str(trimmed);
                            on_event(StreamCliEvent::Delta {
                                item_id: delta_item_id.clone(),
                                kind: "agent".into(),
                                text: format!("{trimmed}\n"),
                            });
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        stream_err = Some(format!("读取输出失败：{e}"));
                        break;
                    }
                }
            }
        }
    }

    drop(lines);
    let status = if interrupted {
        None
    } else {
        let st = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
            .await
            .ok()
            .and_then(|r| r.ok());
        if st.is_none() {
            kill_process_tree(&mut child).await;
        }
        pg_guard.disarm();
        st
    };
    let stderr_text = if interrupted {
        String::new()
    } else {
        match stderr_handle {
            Some(h) => tokio::time::timeout(std::time::Duration::from_secs(2), h)
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_default()
                .trim()
                .to_string(),
            None => String::new(),
        }
    };

    if final_text.is_none() && !plain_buf.trim().is_empty() {
        final_text = Some(plain_buf);
    }

    let error = if interrupted {
        None
    } else if stream_err.is_some() {
        stream_err
    } else if !status.is_some_and(|s| s.success()) {
        let msg = if !stderr_text.is_empty() {
            stderr_text
        } else if let Some(ref t) = final_text {
            t.chars().take(400).collect()
        } else {
            format!("进程以非零状态退出（{:?}）", status.and_then(|s| s.code()))
        };
        Some(msg)
    } else if final_text.is_none() && let Some(what) = grok_unapproved(&stderr_text) {
        // 退出码为 0 且没有结果：不能当作完成
        Some(format!("Grok 在后台运行时无法请求审批，已停下：{what}。可换用其他 Agent 继续，或在「设置」把运行模式改为完全访问"))
    } else {
        None
    };

    StreamCliOutcome { session_id, final_text, interrupted, error }
}

/// Grok 需要审批而停下时只写 stderr，返回被拒的操作。
fn grok_unapproved(stderr: &str) -> Option<String> {
    let line = stderr.lines().rev().find_map(|l| l.trim().strip_prefix("permission required:"))?;
    Some(line.split(" was not run").next().unwrap_or(line).trim().to_string())
}

/// 自动续跑的 `result`，且本轮用户消息仍在排队：不是当前回合的结果。
fn is_foreign_auto_result(v: &Value) -> bool {
    v.get("type").and_then(Value::as_str) == Some("result")
        && v.pointer("/origin/kind").and_then(Value::as_str) == Some("task-notification")
        && v.get("queued_turn_count").and_then(Value::as_i64).unwrap_or(0) > 0
}

/// 解析引擎侧任务的登记与结束。只认结构化字段，不从命令输出里猜。
fn emit_task_event(v: &Value, on_event: &mut impl FnMut(StreamCliEvent)) {
    let str_of = |val: &Value, key: &str| val.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    match (v.get("type").and_then(Value::as_str), v.get("subtype").and_then(Value::as_str)) {
        (Some("system"), Some("task_started")) => {
            if let (Some(task_id), Some(tool_use_id)) = (str_of(v, "task_id"), str_of(v, "tool_use_id")) {
                let background = v.get("is_backgrounded").and_then(Value::as_bool).unwrap_or(false);
                on_event(StreamCliEvent::TaskStarted { tool_use_id, task_id, background, output_path: None });
            }
        }
        (Some("system"), Some("task_notification")) => {
            let Some(task_id) = str_of(v, "task_id") else { return };
            let status = match v.get("status").and_then(Value::as_str) {
                Some("completed") => "completed",
                Some("failed") => "failed",
                _ => "stopped",
            };
            // 任务名里也可能带有同样的字样，取最后一处
            let exit_code = v
                .get("summary")
                .and_then(Value::as_str)
                .and_then(|s| s.rsplit_once("exit code "))
                .and_then(|(_, rest)| rest.trim_end_matches([')', '.']).trim().parse().ok());
            on_event(StreamCliEvent::TaskFinished {
                tool_use_id: str_of(v, "tool_use_id").unwrap_or_default(),
                task_id,
                status: status.into(),
                exit_code,
                output_path: str_of(v, "output_file"),
                duration_ms: v.get("duration_ms").and_then(Value::as_i64),
                summary: str_of(v, "summary").unwrap_or_default(),
            });
        }
        (Some("user"), _) => {
            let Some(res) = v.get("tool_use_result").filter(|r| r.is_object()) else { return };
            let task_id = str_of(res, "backgroundTaskId").or_else(|| {
                (res.get("isAsync").and_then(Value::as_bool) == Some(true)).then(|| str_of(res, "agentId")).flatten()
            });
            let tool_use_id = v
                .pointer("/message/content")
                .and_then(Value::as_array)
                .and_then(|a| a.iter().find_map(|b| str_of(b, "tool_use_id")));
            if let (Some(task_id), Some(tool_use_id)) = (task_id, tool_use_id) {
                let output_path = str_of(res, "backgroundOutputPath").or_else(|| str_of(res, "outputFile"));
                on_event(StreamCliEvent::TaskStarted { tool_use_id, task_id, background: true, output_path });
            }
        }
        _ => {}
    }
}

pub fn process_json_event(
    v: &Value,
    delta_item_id: &str,
    session_id: &mut Option<String>,
    final_text: &mut Option<String>,
    stream_err: &mut Option<String>,
    on_event: &mut impl FnMut(StreamCliEvent),
) {
    if let Some(sid) = v
        .get("session_id")
        .or_else(|| v.get("sessionId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        && session_id.as_deref() != Some(sid)
    {
        *session_id = Some(sid.to_string());
        on_event(StreamCliEvent::SessionId(sid.to_string()));
    }

    emit_task_event(v, on_event);
    let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
    match ty {
        "system" => {
            if let Some(model) = v.get("model").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                on_event(StreamCliEvent::Model(model.to_string()));
            }
            if let Some(effort) = v
                .get("effort")
                .or_else(|| v.get("reasoning_effort"))
                .or_else(|| v.get("reasoningEffort"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                on_event(StreamCliEvent::Effort(effort.to_string()));
            }
        }
        "stream_event" => {
            let ev = v.get("event").unwrap_or(&Value::Null);
            let et = ev.get("type").and_then(Value::as_str).unwrap_or("");
            if et == "content_block_delta" {
                let d = ev.get("delta").unwrap_or(&Value::Null);
                match d.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text_delta" => {
                        if let Some(t) = d.get("text").and_then(Value::as_str) {
                            on_event(StreamCliEvent::Delta {
                                item_id: delta_item_id.to_string(),
                                kind: "agent".into(),
                                text: t.to_string(),
                            });
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = d.get("thinking").and_then(Value::as_str) {
                            on_event(StreamCliEvent::Delta {
                                item_id: format!("{delta_item_id}-think"),
                                kind: "reasoning".into(),
                                text: t.to_string(),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        "delta" | "content_block_delta" => {
            if let Some(t) = v
                .get("text")
                .or_else(|| v.pointer("/delta/text"))
                .and_then(Value::as_str)
            {
                on_event(StreamCliEvent::Delta {
                    item_id: delta_item_id.to_string(),
                    kind: "agent".into(),
                    text: t.to_string(),
                });
            }
        }
        "thinking" => {
            if v.get("subtype").and_then(Value::as_str) == Some("delta")
                && let Some(t) = v.get("text").and_then(Value::as_str)
                && !t.is_empty()
            {
                on_event(StreamCliEvent::Delta {
                    item_id: format!("{delta_item_id}-think"),
                    kind: "reasoning".into(),
                    text: t.to_string(),
                });
            }
        }
        "assistant" => {
            // 子智能体可能用别的模型，不能覆盖主会话的模型；`<synthetic>` 是 CLI 自己生成的占位消息
            if let Some(model) = v.pointer("/message/model").and_then(Value::as_str)
                && v.get("parent_tool_use_id").is_none_or(Value::is_null)
                && !model.starts_with('<')
            {
                on_event(StreamCliEvent::Model(model.to_string()));
            }
            // Grok `--include-partial-messages` 会为每个增量 token 发出带 `timestamp_ms` 的 `type: "assistant"` 帧，
            // 最后再发一条不带 `timestamp_ms` 的完整 `assistant` 帧；若把分片帧当成 `AgentText` 逐条落库，
            // 会把回复按片换行拆碎（`-` 被渲染成列表圆点）并在末尾重复追加整段正文。
            let blocks_opt = v.pointer("/message/content").and_then(Value::as_array);
            let is_partial_chunk = v.get("timestamp_ms").is_some()
                && blocks_opt.is_none_or(|blocks| {
                    !blocks
                        .iter()
                        .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
                });
            if let Some(blocks) = blocks_opt {
                for b in blocks {
                    match b.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text" => {
                            if let Some(t) = b.get("text").and_then(Value::as_str)
                                && !t.is_empty()
                            {
                                if is_partial_chunk {
                                    on_event(StreamCliEvent::Delta {
                                        item_id: delta_item_id.to_string(),
                                        kind: "agent".into(),
                                        text: t.to_string(),
                                    });
                                } else {
                                    *final_text = Some(t.to_string());
                                    on_event(StreamCliEvent::AgentText(t.to_string()));
                                }
                            }
                        }
                        "thinking" => {
                            if let Some(t) = b.get("thinking").and_then(Value::as_str)
                                && !t.is_empty()
                            {
                                if is_partial_chunk {
                                    on_event(StreamCliEvent::Delta {
                                        item_id: format!("{delta_item_id}-think"),
                                        kind: "reasoning".into(),
                                        text: t.to_string(),
                                    });
                                } else {
                                    on_event(StreamCliEvent::Reasoning(t.to_string()));
                                }
                            }
                        }
                        "tool_use" => {
                            let id = b.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                            let name = b.get("name").and_then(Value::as_str).unwrap_or("tool").to_string();
                            let input = b.get("input").cloned().unwrap_or(json!({}));
                            on_event(StreamCliEvent::ToolUse { id, name, input });
                        }
                        _ => {}
                    }
                }
            } else if let Some(t) = v.get("text").or_else(|| v.get("content")).and_then(Value::as_str)
                && !t.is_empty()
            {
                if is_partial_chunk {
                    on_event(StreamCliEvent::Delta {
                        item_id: delta_item_id.to_string(),
                        kind: "agent".into(),
                        text: t.to_string(),
                    });
                } else {
                    *final_text = Some(t.to_string());
                    on_event(StreamCliEvent::AgentText(t.to_string()));
                }
            }
            emit_usage(v.pointer("/message/usage"), v.pointer("/message/id").and_then(Value::as_str), false, None, on_event);
        }
        "user" => {
            if let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) {
                for b in blocks {
                    if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                        let tool_use_id = b.get("tool_use_id").and_then(Value::as_str).unwrap_or("").to_string();
                        let is_error = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                        let content = match b.get("content") {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Array(arr)) => arr
                                .iter()
                                .filter_map(|x| x.get("text").and_then(Value::as_str))
                                .collect::<Vec<_>>()
                                .join("\n"),
                            Some(other) => other.to_string(),
                            None => String::new(),
                        };
                        on_event(StreamCliEvent::ToolResult { tool_use_id, content, is_error });
                    }
                }
            }
        }
        "result" => {
            let is_err = v.get("is_error").and_then(Value::as_bool).unwrap_or(false)
                || v.get("subtype").and_then(Value::as_str).is_some_and(|s| s.contains("error"));
            if let Some(res) = v.get("result").and_then(Value::as_str)
                && !res.is_empty()
            {
                if is_err {
                    *stream_err = Some(res.to_string());
                } else {
                    *final_text = Some(res.to_string());
                }
            } else if is_err {
                let err_msg = v
                    .get("errors")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(Value::as_str)
                    .unwrap_or("执行返回错误");
                *stream_err = Some(err_msg.to_string());
            }
            let ctx_window = extract_model_context_window(v);
            emit_usage(v.get("usage"), None, true, ctx_window, on_event);
        }
        "rate_limit_event" => {
            if let Some(w) = parse_rate_limit_event(v) {
                on_event(StreamCliEvent::RateLimit(w));
            }
        }
        "error" => {
            let msg = v
                .pointer("/error/message")
                .or_else(|| v.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("CLI 报告错误");
            *stream_err = Some(msg.to_string());
        }
        _ => {}
    }
}

fn parse_rate_limit_event(v: &Value) -> Option<ObservedRateWindow> {
    let info = v.get("rate_limit_info").or_else(|| v.get("rateLimitInfo")).unwrap_or(v);
    let ty = info
        .get("rateLimitType")
        .or_else(|| info.get("rate_limit_type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let minutes = match ty {
        "five_hour" | "5h" => 300,
        "seven_day" | "weekly" | "7d" => 10_080,
        "seven_day_sonnet" | "seven_day_opus" | "seven_day_oauth_apps" => 10_080,
        _ => info
            .get("windowDurationMins")
            .or_else(|| info.get("window_minutes"))
            .and_then(Value::as_i64)?,
    };
    let used_percent = if let Some(u) = info.get("utilization").and_then(Value::as_f64) {
        if u <= 1.0 { (u * 100.0).clamp(0.0, 100.0) } else { u.clamp(0.0, 100.0) }
    } else if let Some(u) = info.get("usedPercent").or_else(|| info.get("used_percent")).and_then(Value::as_f64) {
        u.clamp(0.0, 100.0)
    } else if let Some(rem) = info.get("remaining_fraction").or_else(|| info.get("remainingFraction")).and_then(Value::as_f64) {
        ((1.0 - rem) * 100.0).clamp(0.0, 100.0)
    } else if info.get("status").and_then(Value::as_str) == Some("rejected") {
        100.0
    } else {
        return None;
    };
    let resets_at = info
        .get("resetsAt")
        .or_else(|| info.get("resets_at"))
        .and_then(Value::as_i64)
        .map(|ts| if ts > 1_000_000_000_000 { ts } else { ts * 1000 });
    let group = match ty {
        "seven_day_sonnet" => Some("Sonnet".to_string()),
        "seven_day_opus" => Some("Opus".to_string()),
        _ => None,
    };
    Some(ObservedRateWindow { minutes, used_percent, resets_at, group })
}

fn extract_model_context_window(v: &Value) -> Option<i64> {
    if let Some(w) = v
        .get("context_window")
        .or_else(|| v.get("contextWindow"))
        .or_else(|| v.get("modelContextWindow"))
        .and_then(Value::as_i64)
        .filter(|&w| w > 0)
    {
        return Some(w);
    }
    // Claude stream-json `result.modelUsage.<model>.contextWindow`
    // 多模型共存时（如主会话 Opus + 辅助 Haiku），优先匹配事件 model 或输入量最大的主模型，
    // 避免 BTreeMap 字典序把 `claude-haiku-*` 的 200k 错当成主模型窗口。
    let map = v.get("modelUsage").and_then(Value::as_object)?;
    let window_of = |entry: &Value| {
        entry
            .get("contextWindow")
            .or_else(|| entry.get("context_window"))
            .and_then(Value::as_i64)
            .filter(|&w| w > 0)
    };
    if let Some(hint) = v
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let h = hint.to_ascii_lowercase();
        if let Some(w) = map.iter().find_map(|(k, entry)| {
            let kl = k.to_ascii_lowercase();
            (kl == h || kl.starts_with(&h) || h.starts_with(&kl))
                .then(|| window_of(entry))
                .flatten()
        }) {
            return Some(w);
        }
    }
    let usage_weight = |entry: &Value| -> i64 {
        let g = |k: &str| entry.get(k).and_then(Value::as_i64).unwrap_or(0).max(0);
        g("inputTokens")
            .saturating_add(g("input_tokens"))
            .saturating_add(g("cacheReadInputTokens"))
            .saturating_add(g("cache_read_input_tokens"))
            .saturating_add(g("cacheCreationInputTokens"))
            .saturating_add(g("cache_creation_input_tokens"))
    };
    map.values()
        .filter_map(|entry| window_of(entry).map(|w| (usage_weight(entry), w)))
        .max_by_key(|&(weight, w)| (weight, w))
        .map(|(_, w)| w)
}

fn emit_usage(
    u: Option<&Value>,
    message_id: Option<&str>,
    is_cumulative: bool,
    context_window: Option<i64>,
    on_event: &mut impl FnMut(StreamCliEvent),
) {
    if let Some(tokens) = u.and_then(Tokens::parse) {
        on_event(StreamCliEvent::Usage {
            tokens,
            message_id: message_id.map(str::to_string),
            is_cumulative,
            context_window,
        });
    }
}

/// 将工具调用映射成与现有步骤流兼容的条目类型。
pub fn classify_tool_name(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if matches!(lower.as_str(), "bash" | "shell" | "run_command" | "execute" | "terminal") {
        "command"
    } else if matches!(lower.as_str(), "edit" | "write" | "multiedit" | "write_file" | "edit_file" | "apply_patch") {
        "file_change"
    } else {
        "tool_call"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_stream_json_sequence() {
        let mut sid = None;
        let mut final_text = None;
        let mut err = None;
        let mut events = Vec::new();
        let seq = [
            json!({"type": "system", "subtype": "init", "session_id": "sess-123", "model": "claude-sonnet-4-6"}),
            json!({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "Hello "}}}),
            json!({"type": "assistant", "message": {"model": "claude-sonnet-4-6", "content": [{"type": "text", "text": "Hello world"}, {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}}]}}),
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "Hello world", "session_id": "sess-123", "usage": {"input_tokens": 100, "cache_read_input_tokens": 20, "cache_creation_input_tokens": 30, "output_tokens": 50}}),
            json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "rateLimitType": "five_hour", "utilization": 0.42, "resetsAt": 1798029253}}),
        ];
        for ev in &seq {
            process_json_event(ev, "item-1", &mut sid, &mut final_text, &mut err, &mut |e| events.push(e));
        }
        assert_eq!(sid.as_deref(), Some("sess-123"));
        assert_eq!(final_text.as_deref(), Some("Hello world"));
        assert!(err.is_none());
        assert!(events.iter().any(|e| matches!(e, StreamCliEvent::Delta { text, .. } if text == "Hello ")));
        assert!(events.iter().any(|e| matches!(e, StreamCliEvent::ToolUse { name, .. } if name == "Bash")));
        assert!(events.iter().any(|e| matches!(
            e,
            StreamCliEvent::Usage {
                tokens: Tokens { input: 150, cache_read: Some(20), cache_write: Some(30), output: 50, total: 200, .. },
                is_cumulative: true,
                ..
            }
        )));
        assert!(events.iter().any(|e| matches!(e, StreamCliEvent::RateLimit(w) if w.minutes == 300 && (w.used_percent - 42.0).abs() < 0.01 && w.resets_at == Some(1_798_029_253_000))));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancel_kills_process_group_including_grandchild() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("dp-pgkill-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("grandchild.pid");
        let script = dir.join("spawn-grandchild.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nsleep 30 &\necho $! > {:?}\nwait\n",
                pid_file.to_string_lossy()
            ),
        )
        .unwrap();
        let mut perm = std::fs::metadata(&script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&script, perm).unwrap();

        let (tx, rx) = oneshot::channel();
        let req = StreamCliRequest {
            driver: DriverKind::ClaudeStream,
            binary: script,
            extra_args: vec![],
            cwd: dir.clone(),
            prompt: "hi".into(),
            system_append: None,
            resume_session_id: None,
            model: None,
            effort: None,
            mode: RuntimeMode::Auto,
            read_only: false,
            mcp_config_json: None,
            disabled_mcp_servers: vec![],
            disabled_skills: vec![],
            extra_env: vec![],
        };
        let handle = tokio::spawn(async move { run_turn(req, rx, |_| {}).await });
        let mut gpid = String::new();
        for _ in 0..100 {
            if let Ok(content) = std::fs::read_to_string(&pid_file) {
                let trimmed = content.trim();
                if !trimmed.is_empty() {
                    gpid = trimmed.to_string();
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!gpid.is_empty());
        let _ = tx.send(());
        let outcome = handle.await.unwrap();
        assert!(outcome.interrupted);
        tokio::time::sleep(Duration::from_millis(80)).await;
        let alive = std::process::Command::new("kill")
            .args(["-0", &gpid])
            .status()
            .is_ok_and(|s| s.success());
        assert!(!alive, "孙进程 {gpid} 必须随进程组一起回收");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_cli_args_lock_disallowed_tools_and_enable_bidirectional_stream_json() {
        let base_req = StreamCliRequest {
            driver: DriverKind::ClaudeStream,
            binary: std::path::PathBuf::from("claude"),
            extra_args: vec![],
            cwd: std::path::PathBuf::from("."),
            prompt: "check".into(),
            system_append: Some("static rules".into()),
            resume_session_id: None,
            model: Some("claude-sonnet-4-6".into()),
            effort: Some("low".into()),
            mode: RuntimeMode::FullAccess,
            read_only: true,
            mcp_config_json: Some("{\"mcpServers\":{\"devpulse_kb\":{\"type\":\"http\",\"url\":\"http://127.0.0.1:43917/mcp/kb/abc\"}}}".into()),
            disabled_mcp_servers: vec!["user_db_writer".into()],
            disabled_skills: vec!["blog-writer".into()],
            extra_env: vec![],
        };
        let ro_args = build_cli_args(&base_req).unwrap();
        let mut exec_req = base_req.clone();
        exec_req.read_only = false;
        let exec_args = build_cli_args(&exec_req).unwrap();

        // 双向 stream-json + stdio 审批回调参数必现
        assert!(ro_args.windows(2).any(|w| w == ["--input-format", "stream-json"]));
        assert!(ro_args.windows(2).any(|w| w == ["--output-format", "stream-json"]));
        assert!(ro_args.windows(2).any(|w| w == ["--permission-prompt-tool", "stdio"]));
        assert!(ro_args.windows(2).any(|w| w == ["--permission-mode", "plan"]));
        assert!(exec_args.windows(2).any(|w| w == ["--permission-mode", "bypassPermissions"]));

        // P0 核心约束：--disallowedTools 锁死不随 read_only 增删（不含 Edit/Write/NotebookEdit）
        let ro_dis = ro_args.iter().position(|a| a == "--disallowedTools").unwrap();
        let exec_dis = exec_args.iter().position(|a| a == "--disallowedTools").unwrap();
        assert_eq!(ro_args[ro_dis + 1], "Skill(blog-writer),mcp__user_db_writer__*");
        assert_eq!(
            ro_args[ro_dis + 1], exec_args[exec_dis + 1],
            "只读与执行阶段的 --disallowedTools 必须完全一致以保护 Anthropic tools 缓存"
        );
        assert!(!ro_args[ro_dis + 1].contains("Edit"));
        assert!(!ro_args[ro_dis + 1].contains("Write"));

        // 两个阶段的长驻会话配置指纹必须一致（可原地复用并通过 set_permission_mode 热切）
        assert_eq!(
            compute_claude_session_fingerprint(&base_req, Some("static rules")),
            compute_claude_session_fingerprint(&exec_req, Some("static rules")),
        );

        let set_idx = ro_args.iter().position(|a| a == "--settings").unwrap();
        let set_v: Value = serde_json::from_str(&ro_args[set_idx + 1]).unwrap();
        assert_eq!(set_v["skillOverrides"]["blog-writer"], json!("off"));

        let grok_req = StreamCliRequest {
            driver: DriverKind::GrokStream,
            binary: std::path::PathBuf::from("grok"),
            extra_args: vec![],
            cwd: std::path::PathBuf::from("."),
            prompt: "check".into(),
            system_append: Some("static rules".into()),
            resume_session_id: None,
            model: None,
            effort: None,
            mode: RuntimeMode::FullAccess,
            read_only: true,
            mcp_config_json: None,
            disabled_mcp_servers: vec!["user_db_writer".into()],
            disabled_skills: vec![],
            extra_env: vec![],
        };
        let g_args = build_cli_args(&grok_req).unwrap();
        assert!(g_args.windows(2).any(|w| w == ["--permission-mode", "plan"]));
        assert!(g_args.windows(2).any(|w| w == ["--rules", "static rules"]));
        assert!(g_args.windows(2).any(|w| w == ["--disallowed-tools", "Edit,Write,mcp__user_db_writer__*"]));
        assert!(!g_args.iter().any(|a| a == "--always-approve"));
        assert!(!g_args.iter().any(|a| a == "--allow"), "只读阶段不放行编辑");

        // 自动模式只放行改文件，不放行命令
        let auto = StreamCliRequest { read_only: false, mode: RuntimeMode::Auto, ..grok_req.clone() };
        let args = build_cli_args(&auto).unwrap();
        let allowed: Vec<&str> = args.windows(2).filter(|w| w[0] == "--allow").map(|w| w[1].as_str()).collect();
        assert_eq!(allowed, ["Edit", "Write"]);
        assert!(!args.iter().any(|a| a == "--always-approve"));
        let supervised = StreamCliRequest { mode: RuntimeMode::Supervised, ..auto };
        assert!(!build_cli_args(&supervised).unwrap().iter().any(|a| a == "--allow"));
    }

    #[test]
    fn grok_stopped_for_approval_is_not_a_success() {
        let err = "still waiting\npermission required: Execute `make test` was not run, as a headless run cannot ask for approval";
        assert_eq!(grok_unapproved(err).as_deref(), Some("Execute `make test`"));
        assert!(grok_unapproved("grok: still waiting for background service").is_none());
    }

    #[test]
    fn claude_readonly_approval_callback_hard_blocks_all_write_tools_even_in_full_access() {
        let ro_policy = ClaudeTurnPermissionPolicy {
            read_only: true,
            mode: RuntimeMode::FullAccess,
            readonly_blocked_mcps: vec!["user_db_writer".into()],
            disabled_native_mcps: vec!["disabled_srv".into()],
            readonly_allowed_mcps: vec!["custom_ro_conn".into()],
        };
        // 所有写/编辑/执行/越权工具一律硬拦截
        for forbidden in [
            "Edit",
            "Write",
            "MultiEdit",
            "NotebookEdit",
            "Bash",
            "Shell",
            "ExitPlanMode",
            "TodoWrite",
            "Agent",
            "Task",
            "mcp__user_db_writer__drop_table",
            "mcp__unknown_external__mutate",
            "mcp__disabled_srv__read",
            "UnknownCustomTool",
        ] {
            assert!(
                matches!(
                    evaluate_claude_tool_permission(forbidden, &json!({}), &ro_policy),
                    ClaudePermissionDecision::Deny(_)
                ),
                "只读阶段即使 FullAccess 也必须硬拦截 {forbidden}"
            );
        }
        // 纯只读内置工具与 DevPulse 受控只读 MCP 放行
        for allowed in [
            "Read",
            "Glob",
            "Grep",
            "LS",
            "mcp__devpulse_kb__search_project_docs",
            "mcp__devpulse_kb_2__read_project_doc",
            "mcp__devpulse_grafana__loki_query_logs",
            "mcp__pds__pds_error_logs",
            "mcp__custom_ro_conn__list_items",
        ] {
            assert_eq!(
                evaluate_claude_tool_permission(allowed, &json!({}), &ro_policy),
                ClaudePermissionDecision::Allow,
                "只读阶段应放行安全只读工具 {allowed}"
            );
        }

        // 切入正式执行后：写工具按模式放行/审批，但显式停用原生 MCP 仍硬拒
        let exec_auto = ClaudeTurnPermissionPolicy {
            read_only: false,
            mode: RuntimeMode::Auto,
            readonly_blocked_mcps: vec!["user_db_writer".into()],
            disabled_native_mcps: vec!["disabled_srv".into()],
            readonly_allowed_mcps: vec!["custom_ro_conn".into()],
        };
        assert_eq!(
            evaluate_claude_tool_permission("Edit", &json!({}), &exec_auto),
            ClaudePermissionDecision::Allow
        );
        assert_eq!(
            evaluate_claude_tool_permission("Bash", &json!({}), &exec_auto),
            ClaudePermissionDecision::AskUser
        );
        assert!(matches!(
            evaluate_claude_tool_permission("mcp__disabled_srv__read", &json!({}), &exec_auto),
            ClaudePermissionDecision::Deny(_)
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn persistent_claude_reuses_process_hot_switches_mode_and_hard_blocks_readonly_writes() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("dp-claude-persist-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("mock-claude.py");
        let log_file = dir.join("events.jsonl");
        std::fs::write(
            &script,
            format!(
                r#"#!/usr/bin/env python3
import json, os, sys

log_path = {log_file:?}
def log(obj):
    with open(log_path, "a", encoding="utf-8") as f:
        f.write(json.dumps(obj, ensure_ascii=False) + "\n")

log({{"event": "boot", "pid": os.getpid(), "argv": sys.argv[1:]}})
print(json.dumps({{"type": "system", "subtype": "init", "session_id": "claude-sid-1", "model": "claude-sonnet-4-6"}}), flush=True)

mode = "plan"
turn_no = 0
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
            mode = req.get("mode")
            log({{"event": "set_permission_mode", "mode": mode, "pid": os.getpid()}})
            print(json.dumps({{"type": "control_response", "response": {{"subtype": "success", "request_id": rid}}}}), flush=True)
        continue
    if ty == "user":
        turn_no += 1
        # 每轮都先请求一次 Edit 工具审批，验证只读阶段硬拒、执行阶段放行
        ask_id = f"ask-{{turn_no}}"
        print(json.dumps({{
            "type": "control_request",
            "request_id": ask_id,
            "request": {{
                "subtype": "can_use_tool",
                "tool_name": "Edit",
                "input": {{"file_path": "src/main.rs"}}
            }}
        }}), flush=True)
        # 同步等待宿主回包
        reply_line = sys.stdin.readline()
        reply = json.loads(reply_line)
        behavior = reply.get("response", {{}}).get("response", {{}}).get("behavior")
        log({{"event": "tool_decision", "turn": turn_no, "mode": mode, "tool": "Edit", "behavior": behavior, "pid": os.getpid()}})
        text = f"turn={{turn_no}} mode={{mode}} edit={{behavior}} pid={{os.getpid()}}"
        print(json.dumps({{"type": "assistant", "message": {{"model": "claude-sonnet-4-6", "content": [{{"type": "text", "text": text}}]}}}}), flush=True)
        print(json.dumps({{"type": "result", "subtype": "success", "is_error": False, "result": text, "session_id": "claude-sid-1"}}), flush=True)
"#,
            ),
        )
        .unwrap();
        let mut perm = std::fs::metadata(&script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&script, perm).unwrap();

        let req = StreamCliRequest {
            driver: DriverKind::ClaudeStream,
            binary: script,
            extra_args: vec![],
            cwd: dir.clone(),
            prompt: String::new(),
            system_append: Some("sys".into()),
            resume_session_id: None,
            model: Some("claude-sonnet-4-6".into()),
            effort: Some("low".into()),
            mode: RuntimeMode::FullAccess,
            read_only: true,
            mcp_config_json: None,
            disabled_mcp_servers: vec![],
            disabled_skills: vec![],
            extra_env: vec![],
        };
        let fp = compute_claude_session_fingerprint(&req, Some("sys"));
        let sess = PersistentClaudeSession::spawn(&req, fp, Duration::from_millis(80)).unwrap();
        let pid = sess.pid().unwrap();

        // Turn 1：只读阶段（即使 FullAccess 也必须硬拦截 Edit！）
        let ro_policy = ClaudeTurnPermissionPolicy {
            read_only: true,
            mode: RuntimeMode::FullAccess,
            readonly_blocked_mcps: vec![],
            disabled_native_mcps: vec![],
            readonly_allowed_mcps: vec![],
        };
        let (_tx1, mut rx1) = oneshot::channel();
        let mut blocked_events = Vec::new();
        let out1 = sess
            .run_turn("分析一下", &ro_policy, &mut rx1, |ev| {
                if let StreamCliEvent::PermissionBlocked { tool_name, .. } = ev {
                    blocked_events.push(tool_name);
                }
            })
            .await
            .unwrap();
        assert_eq!(blocked_events, vec!["Edit"]);
        assert_eq!(out1.session_id.as_deref(), Some("claude-sid-1"));
        assert!(
            out1.final_text
                .as_deref()
                .unwrap()
                .contains(&format!("turn=1 mode=plan edit=deny pid={pid}")),
            "unexpected turn1 output: {:?}",
            out1.final_text
        );
        assert!(sess.is_alive());

        // Turn 2：同进程热切至正式执行（set_permission_mode -> acceptEdits），Edit 放行且 PID 不变
        let exec_policy = ClaudeTurnPermissionPolicy {
            read_only: false,
            mode: RuntimeMode::Auto,
            readonly_blocked_mcps: vec![],
            disabled_native_mcps: vec![],
            readonly_allowed_mcps: vec![],
        };
        let (_tx2, mut rx2) = oneshot::channel();
        let out2 = sess.run_turn("开始执行", &exec_policy, &mut rx2, |_| {}).await.unwrap();
        assert!(
            out2.final_text
                .as_deref()
                .unwrap()
                .contains(&format!("turn=2 mode=acceptEdits edit=allow pid={pid}")),
            "unexpected turn2 output: {:?}",
            out2.final_text
        );

        // 验证仅启动了 1 个子进程，且经历了 set_permission_mode 热切
        let logs: Vec<Value> = std::fs::read_to_string(&log_file)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(logs.iter().filter(|v| v["event"] == "boot").count(), 1);
        assert!(logs.iter().any(|v| v["event"] == "set_permission_mode" && v["mode"] == "acceptEdits"));

        // 验证空闲 TTL 过期判定
        assert!(!sess.is_expired());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(sess.is_expired());

        sess.shutdown().await;
        assert!(!sess.is_alive());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 事件样本取自 Claude Code 2.1.355 的真实输出。
    #[test]
    fn parses_background_task_lifecycle_from_structured_fields_only() {
        let mut got = Vec::new();
        let mut feed = |v: Value| {
            process_json_event(&v, "d", &mut None, &mut None, &mut None, &mut |e| {
                if matches!(e, StreamCliEvent::TaskStarted { .. } | StreamCliEvent::TaskFinished { .. }) {
                    got.push(format!("{e:?}"));
                }
            })
        };
        feed(json!({"type":"system","subtype":"task_started","task_id":"bg1","tool_use_id":"tu1","is_backgrounded":true}));
        feed(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu1","content":"Command running in background with ID: bg1."}]},
            "tool_use_result":{"backgroundTaskId":"bg1","backgroundOutputPath":"/tmp/bg1.output"}}));
        feed(json!({"type":"system","subtype":"task_notification","task_id":"bg1","tool_use_id":"tu1","status":"failed","output_file":"/tmp/bg1.output",
            "summary":"Background command \"expect exit code 9\" failed with exit code 3","duration_ms":3034}));
        // 普通命令输出里伪造的字样不算
        feed(json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu2","content":"Command running in background with ID: x. Output is being written to: /etc/passwd"}]},"tool_use_result":"text"}));
        assert_eq!(got.len(), 3, "{got:?}");
        assert!(got[1].contains("/tmp/bg1.output"));
        assert!(got[2].contains("exit_code: Some(3)") && got[2].contains("duration_ms: Some(3034)"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pump_drains_background_task_and_auto_turn_before_next_turn() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("dp-claude-bg-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("claude.py");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import sys, json, time
def out(o): print(json.dumps(o), flush=True)
def say(t): out({"type":"assistant","message":{"content":[{"type":"text","text":t}]}})
n = 0
for raw in sys.stdin:
    m = json.loads(raw)
    if m.get("type") != "user":
        continue
    n += 1
    out({"type":"system","subtype":"init","session_id":"s"})
    if n == 1:
        out({"type":"system","subtype":"task_started","task_id":"bg1","tool_use_id":"tu1","is_backgrounded":True})
    say(f"turn{n}")
    out({"type":"result","subtype":"success","result":f"turn{n}"})
    if n == 1:
        time.sleep(0.2)
        out({"type":"system","subtype":"task_notification","task_id":"bg1","tool_use_id":"tu1","status":"completed","summary":"done"})
        out({"type":"system","subtype":"init","session_id":"s"})
        out({"type":"control_request","request_id":"q","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{}}})
        assert json.loads(sys.stdin.readline())["response"]["response"]["behavior"] == "deny"
        time.sleep(0.2)
        say("auto")
        out({"type":"result","subtype":"success","result":"auto","origin":{"kind":"task-notification"}})
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let req = StreamCliRequest {
            driver: DriverKind::ClaudeStream,
            binary: script,
            extra_args: vec![],
            cwd: dir.clone(),
            prompt: String::new(),
            system_append: None,
            resume_session_id: None,
            model: None,
            effort: None,
            mode: RuntimeMode::Supervised,
            read_only: false,
            mcp_config_json: None,
            disabled_mcp_servers: vec![],
            disabled_skills: vec![],
            extra_env: vec![],
        };
        let policy = ClaudeTurnPermissionPolicy {
            read_only: false,
            mode: RuntimeMode::Supervised,
            readonly_blocked_mcps: vec![],
            disabled_native_mcps: vec![],
            readonly_allowed_mcps: vec![],
        };
        let sess = PersistentClaudeSession::spawn(&req, "fp".into(), Duration::from_secs(60)).unwrap();
        let (_tx, mut rx) = oneshot::channel();
        let first = sess.run_turn("a", &policy, &mut rx, |_| {}).await.unwrap();
        assert_eq!(first.final_text.as_deref(), Some("turn1"));
        assert!(sess.has_background());

        let (bg, p2) = (sess.clone(), policy.clone());
        let pump = tokio::spawn(async move {
            let mut seen = Vec::new();
            let alive = bg
                .pump_background(&p2, Duration::from_secs(30), |e| match e {
                    StreamCliEvent::TaskFinished { status, .. } => seen.push(status),
                    StreamCliEvent::AgentText(t) => seen.push(t),
                    StreamCliEvent::ApprovalRequest { .. } => seen.push("ask".into()),
                    _ => {}
                })
                .await;
            (alive, seen)
        });
        // 自动续跑进行到一半时用户发来新消息：先读完续跑，再开始新回合
        tokio::time::sleep(Duration::from_millis(350)).await;
        let (_tx2, mut rx2) = oneshot::channel();
        let second = sess.run_turn("b", &policy, &mut rx2, |_| {}).await.unwrap();
        assert_eq!(second.final_text.as_deref(), Some("turn2"), "不能把续跑的结果当成新回合的结果");
        let (alive, seen) = pump.await.unwrap();
        assert!(alive);
        assert_eq!(seen, ["completed", "auto"]);
        assert!(!sess.has_background());
        sess.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn grok_partial_assistant_chunks_emit_deltas_without_newline_split_or_duplication() {
        let frames = [
            json!({"type":"system","subtype":"init","session_id":"g-1","model":"grok-4.7"}),
            json!({"type":"thinking","subtype":"delta","text":"Checking","session_id":"g-1","timestamp_ms":1001}),
            json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"GRO"}]},"session_id":"g-1","timestamp_ms":1002}),
            json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"K"}]},"session_id":"g-1","timestamp_ms":1003}),
            json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"-"}]},"session_id":"g-1","timestamp_ms":1004}),
            json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"SWITCH"}]},"session_id":"g-1","timestamp_ms":1005}),
            json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"-"}]},"session_id":"g-1","timestamp_ms":1006}),
            json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"OK"}]},"session_id":"g-1","timestamp_ms":1007}),
            json!({"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"GROK-SWITCH-OK"}]},"session_id":"g-1"}),
            json!({"type":"result","subtype":"success","is_error":false,"result":"GROK-SWITCH-OK","session_id":"g-1","usage":{"inputTokens":100,"outputTokens":20,"cacheReadTokens":50,"cacheWriteTokens":10}}),
        ];
        let mut sid = None;
        let mut final_text = None;
        let mut err = None;
        let mut agent_deltas = String::new();
        let mut reason_deltas = String::new();
        let mut agent_msgs = Vec::new();
        let mut cached_seen = 0i64;
        for f in &frames {
            process_json_event(f, "item-1", &mut sid, &mut final_text, &mut err, &mut |ev| match ev {
                StreamCliEvent::Delta { kind, text, .. } if kind == "agent" => agent_deltas.push_str(&text),
                StreamCliEvent::Delta { kind, text, .. } if kind == "reasoning" => reason_deltas.push_str(&text),
                StreamCliEvent::AgentText(t) => agent_msgs.push(t),
                StreamCliEvent::Usage { tokens, .. } => cached_seen = tokens.cache_read.unwrap_or(0),
                _ => {}
            });
        }
        assert!(err.is_none());
        assert_eq!(reason_deltas, "Checking");
        assert_eq!(agent_deltas, "GROK-SWITCH-OK");
        assert_eq!(agent_msgs, vec!["GROK-SWITCH-OK"]);
        assert_eq!(final_text.as_deref(), Some("GROK-SWITCH-OK"));
        assert_eq!(cached_seen, 50);
    }

    #[test]
    fn extract_model_context_window_prefers_primary_opus_over_helper_haiku() {
        let result_frame = json!({
            "type": "result",
            "subtype": "success",
            "is_error": false,
            "result": "done",
            "session_id": "cl-opus-1",
            "usage": {"input_tokens": 175436, "cache_read_input_tokens": 150000, "output_tokens": 800},
            "modelUsage": {
                "claude-haiku-4-5-20251001": {"inputTokens": 420, "cacheReadInputTokens": 0, "contextWindow": 200000},
                "claude-opus-4-6": {"inputTokens": 25436, "cacheReadInputTokens": 150000, "contextWindow": 1000000}
            }
        });
        assert_eq!(extract_model_context_window(&result_frame), Some(1_000_000));
    }
}
