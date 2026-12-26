//! 统一 ACP（Agent Client Protocol）stdio JSON-RPC 2.0 客户端。
//!
//! 兼容所有实现 ACP v1 的 Coding Agent（Antigravity `agy acp`、OpenCode `opencode acp`、
//! Gemini CLI、Cursor Agent、Goose、Kiro、Cline、Kilo、Amp、DeepSeek `dsh acp` 及任意自定义 ACP）。
//!
//! - 握手：`initialize`（`protocolVersion: 1`）
//! - 会话：`session/new` / `session/load` / `session/resume`
//! - 模型切换：优先 `session/set_config_option`（`category: "model"`），兼容 `session/set_model`
//! - 执行与中断：`session/prompt` 与 `session/cancel` 通知
//! - 流式通知：`session/update`（`agent_message_chunk`、`agent_thought_chunk`、`tool_call`、`tool_call_update`、`plan`）
//! - 审批反向请求：`session/request_permission` → 转发给上层审批流
//! - Windows / 跨平台增强：自动继承系统代理与注册表代理环境变量（并保障本地回环 `NO_PROXY`）、
//!   有界捕获 `stderr` 与非 JSON `stdout`、可配置超时与冷启动自动放宽、分阶段探活与可执行诊断。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, LazyLock, Mutex as StdMutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::catalog::{Effort, ModelInfo};
use crate::codex::ProbeState;
use crate::env::{
    ProcessTreeGuard, ProxyEnvInspection, isolate_process_group, kill_process_tree, quiet_tokio,
    resolve_proxy_env_overrides, tool_path,
};

pub const DEFAULT_ACP_INIT_TIMEOUT_SECS: u32 = 30;
pub const MIN_ACP_INIT_TIMEOUT_SECS: u32 = 5;
pub const MAX_ACP_INIT_TIMEOUT_SECS: u32 = 300;

pub const DEFAULT_ACP_SESSION_NEW_TIMEOUT_SECS: u32 = 45;
pub const MIN_ACP_SESSION_NEW_TIMEOUT_SECS: u32 = 10;
pub const MAX_ACP_SESSION_NEW_TIMEOUT_SECS: u32 = 600;

pub const ACP_COLD_START_MULTIPLIER: u32 = 2;
pub const MAX_COLD_START_INIT_SECS: u32 = 180;
pub const MAX_COLD_START_SESSION_NEW_SECS: u32 = 360;

const MAX_DIAG_LINES: usize = 80;
const MAX_DIAG_BYTES: usize = 16 * 1024;

static WARM_ACP_AGENTS: LazyLock<StdMutex<HashSet<String>>> =
    LazyLock::new(|| StdMutex::new(HashSet::new()));

pub fn clamp_acp_init_timeout_secs(secs: u32) -> u32 {
    if secs == 0 {
        DEFAULT_ACP_INIT_TIMEOUT_SECS
    } else {
        secs.clamp(MIN_ACP_INIT_TIMEOUT_SECS, MAX_ACP_INIT_TIMEOUT_SECS)
    }
}

pub fn clamp_acp_session_new_timeout_secs(secs: u32) -> u32 {
    if secs == 0 {
        DEFAULT_ACP_SESSION_NEW_TIMEOUT_SECS
    } else {
        secs.clamp(MIN_ACP_SESSION_NEW_TIMEOUT_SECS, MAX_ACP_SESSION_NEW_TIMEOUT_SECS)
    }
}

pub fn mark_acp_warm(agent_id: &str) {
    let key = agent_id.trim().to_ascii_lowercase();
    if !key.is_empty() {
        WARM_ACP_AGENTS.lock().unwrap_or_else(|e| e.into_inner()).insert(key);
    }
}

pub fn is_acp_cold(agent_id: &str) -> bool {
    let key = agent_id.trim().to_ascii_lowercase();
    if key.is_empty() {
        return true;
    }
    !WARM_ACP_AGENTS.lock().unwrap_or_else(|e| e.into_inner()).contains(&key)
}

#[cfg(test)]
pub fn reset_acp_warm_for_test(agent_id: &str) {
    let key = agent_id.trim().to_ascii_lowercase();
    WARM_ACP_AGENTS.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
}

/// 可配置的 ACP 握手与会话创建超时参数。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct AcpTimeoutConfig {
    pub init_timeout_secs: u32,
    pub session_new_timeout_secs: u32,
    pub cold_start_relax: bool,
}

impl Default for AcpTimeoutConfig {
    fn default() -> Self {
        Self {
            init_timeout_secs: DEFAULT_ACP_INIT_TIMEOUT_SECS,
            session_new_timeout_secs: DEFAULT_ACP_SESSION_NEW_TIMEOUT_SECS,
            cold_start_relax: true,
        }
    }
}

impl AcpTimeoutConfig {
    pub fn clamped(self) -> Self {
        Self {
            init_timeout_secs: clamp_acp_init_timeout_secs(self.init_timeout_secs),
            session_new_timeout_secs: clamp_acp_session_new_timeout_secs(self.session_new_timeout_secs),
            cold_start_relax: self.cold_start_relax,
        }
    }

    /// 计算本次调用的有效超时：当进程内该 Agent 尚未完成过首次冷启动且开启了 `cold_start_relax`（或调用方显式要求放宽）时，自动按 2× 放宽。
    pub fn resolve(self, agent_id: &str, force_relax: bool) -> ResolvedAcpTimeouts {
        let cfg = self.clamped();
        let cold = is_acp_cold(agent_id);
        let relaxed = force_relax || (cfg.cold_start_relax && cold);
        let init_secs = if relaxed {
            cfg.init_timeout_secs
                .saturating_mul(ACP_COLD_START_MULTIPLIER)
                .min(MAX_COLD_START_INIT_SECS.max(cfg.init_timeout_secs))
        } else {
            cfg.init_timeout_secs
        };
        let session_secs = if relaxed {
            cfg.session_new_timeout_secs
                .saturating_mul(ACP_COLD_START_MULTIPLIER)
                .min(MAX_COLD_START_SESSION_NEW_SECS.max(cfg.session_new_timeout_secs))
        } else {
            cfg.session_new_timeout_secs
        };
        ResolvedAcpTimeouts {
            init: Duration::from_secs(u64::from(init_secs)),
            session_new: Duration::from_secs(u64::from(session_secs)),
            cold_start_relaxed: relaxed,
            base_init_secs: cfg.init_timeout_secs,
            base_session_new_secs: cfg.session_new_timeout_secs,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedAcpTimeouts {
    pub init: Duration,
    pub session_new: Duration,
    pub cold_start_relaxed: bool,
    pub base_init_secs: u32,
    pub base_session_new_secs: u32,
}

/// ACP 会话切换模型应优先使用的 RPC 方法（与模型目录来源严格对齐）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpModelSwitchMethod {
    /// 来源于 `models.availableModels`（如 Antigravity），优先 `session/set_model`
    SetModel,
    /// 来源于 `configOptions[category="model"]`（如 OpenCode），优先 `session/set_config_option`
    SetConfigOption,
}

/// 从 ACP `session/new` 响应中提取的完整能力快照（模型、切换方式、可用模式与推理档位）。
#[derive(Debug, Clone)]
pub struct AcpSessionCapabilities {
    pub models: Vec<ModelInfo>,
    pub current_model: Option<String>,
    pub model_switch: AcpModelSwitchMethod,
    pub mode_config_id: Option<String>,
    pub current_mode: Option<String>,
    pub available_modes: Vec<String>,
    pub thought_config_id: Option<String>,
    pub available_thoughts: Vec<String>,
}

/// 当 CLI 因版本差异不识别 `--acp` 或 `--experimental-acp` 时生成双向回退参数（兼容新旧版 Gemini CLI）。
pub(crate) fn fallback_acp_flag_args(args: &[String], diag_excerpt: &str) -> Option<Vec<String>> {
    let low = diag_excerpt.to_ascii_lowercase();
    let unknown_flag = low.contains("unknown option")
        || low.contains("unknown flag")
        || low.contains("unknown argument")
        || low.contains("unrecognized option")
        || low.contains("unexpected argument")
        || low.contains("flag provided but not defined");
    if !unknown_flag {
        return None;
    }
    if args.iter().any(|a| a == "--acp") {
        Some(args.iter().map(|a| if a == "--acp" { "--experimental-acp".into() } else { a.clone() }).collect())
    } else if args.iter().any(|a| a == "--experimental-acp") {
        Some(args.iter().map(|a| if a == "--experimental-acp" { "--acp".into() } else { a.clone() }).collect())
    } else {
        None
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AcpError {
    #[error("无法启动 ACP Agent：{0}")]
    Spawn(std::io::Error),
    #[error("ACP 进程已退出")]
    Closed,
    #[error("等待 ACP {0} 响应超时")]
    Timeout(String),
    #[error("ACP {method} 失败（{code}）：{message}")]
    Remote { method: String, code: i64, message: String },
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug)]
pub enum AcpInbound {
    Notification { method: String, params: Value },
    Request { id: Value, method: String, params: Value },
    /// 排空栅栏：确保此前入队的通知（如末尾 chunk）在响应结算前全部消费完毕。
    Fence(oneshot::Sender<()>),
    Exited,
}

#[derive(Debug, Clone)]
pub struct AcpProbeInfo {
    pub protocol_version: i64,
    pub agent_title: Option<String>,
    pub capabilities: Vec<String>,
}

/// 单个检测阶段的实时状态与耗时。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeStageResult {
    /// 固定阶段 ID：`spawn` | `handshake` | `session_new`（或 `account` / `version` / `auth`）
    pub id: String,
    pub label: String,
    /// `pending` | `running` | `ok` | `failed` | `skipped`
    pub status: String,
    #[serde(default)]
    pub elapsed_ms: Option<u64>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub detail: Option<String>,
}

/// 登录态前置/联查摘要（绝不接触凭据文件、绝不回显明文邮箱或令牌）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LoginCheckStatus {
    /// `logged_in` | `not_logged_in` | `unknown` | `not_applicable`
    pub status: String,
    pub summary: String,
    #[serde(default)]
    pub command: Option<String>,
}

/// 探活失败/成功时的可执行诊断信息（所有字段均已脱敏）。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ProbeDiagnostics {
    /// `auth_required` | `welcome_prompt` | `proxy_or_network` | `cold_start_timeout` | `binary_missing` | `process_crash` | `unknown`
    #[serde(default)]
    pub root_cause_kind: Option<String>,
    #[serde(default)]
    pub root_cause_summary: Option<String>,
    /// 可一键复制到终端直跑复现的命令
    #[serde(default)]
    pub terminal_command: Option<String>,
    #[serde(default)]
    pub login_check: Option<LoginCheckStatus>,
    #[serde(default)]
    pub proxy_check: Option<ProxyEnvInspection>,
    /// 脱敏后的 stderr / 内部日志尾部摘录
    #[serde(default)]
    pub stderr_excerpt: Option<String>,
    /// 持久化诊断日志文件路径（`<data_dir>/logs/agent-probe.log`）
    #[serde(default)]
    pub log_file_path: Option<String>,
    #[serde(default)]
    pub suggestions: Vec<String>,
}

/// 分阶段探活进度回调快照（供 Tauri 事件实时推送到前端）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeStageProgress {
    pub agent_id: String,
    pub current_stage_id: String,
    pub current_stage_label: String,
    pub status: String,
    pub stages: Vec<ProbeStageResult>,
    pub elapsed_ms: u64,
    pub cold_start_relaxed: bool,
}

#[derive(Debug, Clone)]
pub struct AcpStagedProbeOutcome {
    pub ok: bool,
    pub state: ProbeState,
    pub protocol_info: Option<String>,
    pub account_summary: Option<String>,
    pub capabilities: Vec<String>,
    pub error: Option<String>,
    pub failed_stage: Option<String>,
    pub stages: Vec<ProbeStageResult>,
    pub cold_start_relaxed: bool,
    pub init_timeout_ms: u64,
    pub session_new_timeout_ms: u64,
    pub diagnostics: ProbeDiagnostics,
}

type Pending = Arc<StdMutex<HashMap<i64, oneshot::Sender<Result<Value, (i64, String)>>>>>;

#[derive(Default)]
struct DiagRing {
    lines: VecDeque<String>,
    bytes: usize,
}

impl DiagRing {
    fn push(&mut self, line: String) {
        let clean = line.trim_end_matches(['\r', '\n']);
        if clean.is_empty() {
            return;
        }
        let capped: String = if clean.len() > 512 {
            let mut s: String = clean.chars().take(240).collect();
            s.push_str("…");
            s
        } else {
            clean.to_string()
        };
        let len = capped.len() + 1;
        while self.lines.len() >= MAX_DIAG_LINES || self.bytes + len > MAX_DIAG_BYTES {
            if let Some(old) = self.lines.pop_front() {
                self.bytes = self.bytes.saturating_sub(old.len() + 1);
            } else {
                break;
            }
        }
        self.bytes += len;
        self.lines.push_back(capped);
    }

    fn snapshot(&self) -> String {
        self.lines.iter().cloned().collect::<Vec<_>>().join("\n")
    }
}

struct PendingGuard {
    pending: Pending,
    id: i64,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
    }
}

pub struct AcpClient {
    stdin: Mutex<ChildStdin>,
    next_id: AtomicI64,
    pending: Pending,
    inbound_tx: mpsc::UnboundedSender<AcpInbound>,
    child: Mutex<Child>,
    process_guard: StdMutex<ProcessTreeGuard>,
    diag_ring: Arc<StdMutex<DiagRing>>,
    pub init: Value,
}

impl AcpClient {
    /// 启动 ACP 子进程并完成 `initialize` 握手（使用默认 30s 握手超时）。
    pub async fn spawn(
        bin: &Path,
        args: &[String],
        cwd: Option<&Path>,
        extra_env: &[(String, String)],
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<AcpInbound>), AcpError> {
        Self::spawn_with_timeout(
            bin,
            args,
            cwd,
            extra_env,
            Duration::from_secs(u64::from(DEFAULT_ACP_INIT_TIMEOUT_SECS)),
        )
        .await
    }

    /// 启动 ACP 子进程并以指定超时完成 `initialize` 握手（遇 `--acp` / `--experimental-acp` 未知参数自动双向回退）。
    pub async fn spawn_with_timeout(
        bin: &Path,
        args: &[String],
        cwd: Option<&Path>,
        extra_env: &[(String, String)],
        init_timeout: Duration,
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<AcpInbound>), AcpError> {
        let (client, rx, _proxy) = Self::spawn_raw(bin, args, cwd, extra_env).await?;
        let init = match client.initialize_raw(init_timeout).await {
            Ok(v) => v,
            Err(e) => {
                tokio::time::sleep(Duration::from_millis(40)).await;
                let excerpt = client.stderr_excerpt();
                client.shutdown().await;
                if let Some(alt_args) = fallback_acp_flag_args(args, &excerpt) {
                    let (c2, rx2, _) = Self::spawn_raw(bin, &alt_args, cwd, extra_env).await?;
                    match c2.initialize_raw(init_timeout).await {
                        Ok(v2) => return Ok((Self::attach_init(c2, v2), rx2)),
                        Err(e2) => {
                            c2.shutdown().await;
                            return Err(e2);
                        }
                    }
                }
                return Err(e);
            }
        };
        let client = Self::attach_init(client, init);
        Ok((client, rx))
    }

    /// 仅启动子进程与 stdio 读取协程（尚未发送 `initialize`），便于分阶段计时与诊断。
    pub async fn spawn_raw(
        bin: &Path,
        args: &[String],
        cwd: Option<&Path>,
        extra_env: &[(String, String)],
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<AcpInbound>, ProxyEnvInspection), AcpError> {
        let (proxy_overrides, proxy_inspection) = tokio::task::spawn_blocking(resolve_proxy_env_overrides)
            .await
            .unwrap_or_default();

        let mut cmd = Command::new(bin);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env("PATH", tool_path());
        for (k, v) in &proxy_overrides {
            cmd.env(k, v);
        }
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        if let Some(c) = cwd {
            cmd.current_dir(c);
        }
        quiet_tokio(&mut cmd);
        isolate_process_group(&mut cmd);
        let mut child = cmd.spawn().map_err(AcpError::Spawn)?;
        let child_pid = child.id();
        let stdin = child.stdin.take().ok_or(AcpError::Closed)?;
        let stdout = child.stdout.take().ok_or(AcpError::Closed)?;
        let stderr = child.stderr.take();
        let (tx, rx) = mpsc::unbounded_channel();
        let pending: Pending = Arc::new(StdMutex::new(HashMap::new()));
        let diag_ring: Arc<StdMutex<DiagRing>> = Arc::new(StdMutex::new(DiagRing::default()));

        let client = Arc::new(Self {
            stdin: Mutex::new(stdin),
            next_id: AtomicI64::new(1),
            pending: pending.clone(),
            inbound_tx: tx.clone(),
            child: Mutex::new(child),
            process_guard: StdMutex::new(ProcessTreeGuard::new(child_pid)),
            diag_ring: diag_ring.clone(),
            init: Value::Null,
        });

        if let Some(stderr) = stderr {
            let ring = diag_ring.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    ring.lock().unwrap_or_else(|e| e.into_inner()).push(line);
                }
            });
        }

        let pending_reader = pending.clone();
        let stdout_diag = diag_ring.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                    if !line.trim().is_empty() {
                        stdout_diag
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(format!("[stdout] {line}"));
                    }
                    continue;
                };
                let method = msg.get("method").and_then(Value::as_str).map(str::to_string);
                let id = msg.get("id").cloned();
                match (method, id) {
                    (Some(method), Some(id)) => {
                        let params = msg.get("params").cloned().unwrap_or(Value::Null);
                        let _ = tx.send(AcpInbound::Request { id, method, params });
                    }
                    (Some(method), None) => {
                        let params = msg.get("params").cloned().unwrap_or(Value::Null);
                        let _ = tx.send(AcpInbound::Notification { method, params });
                    }
                    (None, Some(id)) => {
                        let Some(id) = id.as_i64() else { continue };
                        let waiter = pending_reader.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                        if let Some(waiter) = waiter {
                            let res = if let Some(err) = msg.get("error") {
                                Err((
                                    err.get("code").and_then(Value::as_i64).unwrap_or(-1),
                                    err.get("message").and_then(Value::as_str).unwrap_or("unknown").to_string(),
                                ))
                            } else {
                                Ok(msg.get("result").cloned().unwrap_or(Value::Null))
                            };
                            let _ = waiter.send(res);
                        }
                    }
                    _ => {}
                }
            }
            pending_reader.lock().unwrap_or_else(|e| e.into_inner()).clear();
            let _ = tx.send(AcpInbound::Exited);
        });

        Ok((client, rx, proxy_inspection))
    }

    pub async fn initialize_raw(&self, timeout: Duration) -> Result<Value, AcpError> {
        self.request_timeout(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientInfo": {"name": "devpulse", "title": "DevPulse", "version": env!("CARGO_PKG_VERSION")},
                "clientCapabilities": {}
            }),
            timeout,
        )
        .await
    }

    fn attach_init(client: Arc<Self>, init: Value) -> Arc<Self> {
        match Arc::try_unwrap(client) {
            Ok(mut c) => {
                c.init = init;
                Arc::new(c)
            }
            Err(c) => c,
        }
    }

    /// 返回脱敏后的 `stderr` 与非 JSON `stdout` 尾部摘要。
    pub fn stderr_excerpt(&self) -> String {
        let raw = self.diag_ring.lock().unwrap_or_else(|e| e.into_inner()).snapshot();
        sanitize_diagnostic_excerpt(&raw)
    }

    async fn write(&self, msg: &Value) -> Result<(), AcpError> {
        let mut line = serde_json::to_vec(msg).expect("json");
        line.push(b'\n');
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(&line).await.map_err(|_| AcpError::Closed)?;
        stdin.flush().await.map_err(|_| AcpError::Closed)?;
        Ok(())
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, AcpError> {
        self.request_timeout(method, params, Duration::from_secs(600)).await
    }

    /// 无固定短超时的 ACP 请求（适用于长时间运行的 `session/prompt`，由进程存活与 `session/cancel` 控制生命周期）。
    pub async fn request_unbounded(&self, method: &str, params: Value) -> Result<Value, AcpError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        let _guard = PendingGuard { pending: self.pending.clone(), id };
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.write(&msg).await?;
        match rx.await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err((code, message))) => Err(AcpError::Remote { method: method.into(), code, message }),
            Err(_) => Err(AcpError::Closed),
        }
    }

    pub async fn request_timeout(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, AcpError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        let _guard = PendingGuard { pending: self.pending.clone(), id };
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        self.write(&msg).await?;
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err((code, message)))) => Err(AcpError::Remote { method: method.into(), code, message }),
            Ok(Err(_)) => Err(AcpError::Closed),
            Err(_) => Err(AcpError::Timeout(method.into())),
        }
    }

    /// 向 `AcpInbound` 队列投递栅栏并等待消费，确保所有先发通知（如末尾流式文本块）已处理完毕。
    pub async fn drain_inbound(&self) {
        let (tx, rx) = oneshot::channel();
        if self.inbound_tx.send(AcpInbound::Fence(tx)).is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(5), rx).await;
        }
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), AcpError> {
        self.write(&json!({"jsonrpc": "2.0", "method": method, "params": params})).await
    }

    pub async fn respond(&self, id: Value, result: Value) -> Result<(), AcpError> {
        self.write(&json!({"jsonrpc": "2.0", "id": id, "result": result})).await
    }

    pub async fn respond_error(&self, id: Value, code: i64, message: &str) -> Result<(), AcpError> {
        self.write(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})).await
    }

    pub fn pid(&self) -> Option<u32> {
        self.process_guard.lock().unwrap_or_else(|e| e.into_inner()).pid()
    }

    pub async fn shutdown(&self) {
        let mut child = self.child.lock().await;
        kill_process_tree(&mut child).await;
        self.process_guard.lock().unwrap_or_else(|e| e.into_inner()).disarm();
    }

    pub fn supports_http_mcp(&self) -> bool {
        self.init
            .pointer("/agentCapabilities/mcpCapabilities/http")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }
}

/// 对 stderr / ACP 内部日志做严格脱敏（密钥、Token、内联凭据、邮箱、用户目录路径）。
pub fn sanitize_diagnostic_excerpt(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut s = devpulse_core::sanitize::scan_and_redact_text(trimmed).redacted;
    // 掩码本机用户目录，避免暴露本机用户名
    if let Some(home) = crate::env::home_dir() {
        let h_str = home.to_string_lossy();
        if h_str.len() > 2 {
            let placeholder = if cfg!(windows) { "%USERPROFILE%" } else { "~" };
            s = s.replace(h_str.as_ref(), placeholder);
            let h_slash = h_str.replace('\\', "/");
            if h_slash != h_str {
                s = s.replace(&h_slash, placeholder);
            }
        }
    }
    // 简单掩码邮箱（如 xx.timonx@gmail.com → x***@gmail.com）
    let mut out = String::with_capacity(s.len());
    for token in s.split_inclusive(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '"' | '\'' | '<' | '>')) {
        let trimmed_tok = token.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '(' | ')' | '"' | '\'' | '<' | '>'));
        let suffix = &token[trimmed_tok.len()..];
        if let Some((local, domain)) = trimmed_tok.split_once('@')
            && !local.is_empty()
            && !local.contains("://")
            && !local.contains('/')
            && domain.contains('.')
            && !domain.contains('/')
        {
            let first = local.chars().next().unwrap_or('*');
            out.push(first);
            out.push_str("***@");
            out.push_str(domain);
            out.push_str(suffix);
        } else {
            out.push_str(token);
        }
    }
    // 截断至最多 4000 字节（保留尾部最新信息）
    if out.len() > 4000 {
        let mut idx = out.len() - 4000;
        while !out.is_char_boundary(idx) {
            idx += 1;
        }
        format!("…\n{}", &out[idx..])
    } else {
        out
    }
}

/// 为指定 ACP Agent 生成可直接复制到系统终端复现/排查的命令。
pub fn build_terminal_repro_command(
    agent_id: &str,
    bin: Option<&Path>,
    args: &[String],
    login_hint: &str,
) -> String {
    let bin_display = bin
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if agent_id == "antigravity" {
                "agy".to_string()
            } else {
                agent_id.to_string()
            }
        });
    let joined_args = if args.is_empty() {
        "acp".to_string()
    } else {
        args.join(" ")
    };

    if agent_id == "antigravity" {
        if cfg!(windows) {
            format!("{bin_display} login --status; {bin_display} {joined_args}")
        } else {
            format!("{bin_display} login --status && {bin_display} {joined_args}")
        }
    } else if !login_hint.trim().is_empty() && !login_hint.contains('（') && !login_hint.contains(' ') {
        format!("{bin_display} {joined_args}")
    } else {
        format!("{bin_display} {joined_args}")
    }
}

fn check_antigravity_login_status(bin: &Path) -> LoginCheckStatus {
    let cmd_str = Some("agy login".to_string());
    match super::run_short_cli(bin, &["login", "--status"], Duration::from_secs(5)) {
        Some((true, text)) => {
            let safe = sanitize_diagnostic_excerpt(&text);
            let first = safe.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("已登录");
            LoginCheckStatus {
                status: "logged_in".into(),
                summary: format!("已登录（{first}）"),
                command: cmd_str,
            }
        }
        Some((false, text)) => {
            let low = text.to_ascii_lowercase();
            if low.contains("not signed in")
                || low.contains("not logged in")
                || low.contains("agy login")
                || low.contains("unauthenticated")
            {
                LoginCheckStatus {
                    status: "not_logged_in".into(),
                    summary: "未登录，请在系统终端运行 agy login 完成 Google 账号登录（无浏览器环境可用 agy login --no-browser）".into(),
                    command: cmd_str,
                }
            } else {
                let safe = sanitize_diagnostic_excerpt(&text);
                let first = safe.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("状态未知");
                LoginCheckStatus {
                    status: "unknown".into(),
                    summary: format!("登录状态查询返回异常：{first}"),
                    command: cmd_str,
                }
            }
        }
        None => LoginCheckStatus {
            status: "unknown".into(),
            summary: "agy login --status 执行超时或无法启动".into(),
            command: cmd_str,
        },
    }
}

fn read_temp_log_tail(path: &Path) -> String {
    let Ok(bytes) = std::fs::read(path) else {
        return String::new();
    };
    let slice = if bytes.len() > 8192 {
        &bytes[bytes.len() - 8192..]
    } else {
        &bytes[..]
    };
    let text = String::from_utf8_lossy(slice);
    // 保留最后 30 行关键信息
    let lines: Vec<&str> = text.lines().collect();
    let tail = if lines.len() > 30 {
        lines[lines.len() - 30..].join("\n")
    } else {
        text.into_owned()
    };
    sanitize_diagnostic_excerpt(&tail)
}

fn combine_excerpts(stderr: &str, temp_log: &str) -> Option<String> {
    let mut parts = Vec::new();
    if !stderr.trim().is_empty() {
        parts.push(stderr.trim().to_string());
    }
    if !temp_log.trim().is_empty() {
        parts.push(format!("[agy acp log]\n{}", temp_log.trim()));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

/// 根据失败阶段、错误详情、捕获日志、登录态与代理状态归类根因并生成可执行排查建议。
pub fn classify_acp_failure(
    agent_id: &str,
    agent_name: &str,
    failed_stage: &str,
    err: &AcpError,
    excerpt: Option<&str>,
    login_check: Option<&LoginCheckStatus>,
    proxy: &ProxyEnvInspection,
    timeouts: &ResolvedAcpTimeouts,
    terminal_command: String,
    login_hint: &str,
) -> (ProbeState, ProbeDiagnostics) {
    let err_text = err.to_string();
    let combined_low = format!(
        "{}\n{}",
        err_text.to_ascii_lowercase(),
        excerpt.unwrap_or("").to_ascii_lowercase()
    );
    let stage_label = match failed_stage {
        "spawn" => "进程启动",
        "handshake" => "ACP 握手（initialize）",
        "session_new" => "会话初始化（session/new）",
        other => other,
    };

    let is_auth_err = matches!(err, AcpError::Remote { code: -32000, .. })
        || login_check.is_some_and(|l| l.status == "not_logged_in")
        || [
            "authentication required",
            "auth_required",
            "not signed in",
            "not logged in",
            "unauthenticated",
            "accounts.google.com",
            "open your browser",
            "opening browser",
            "please login",
            "please log in",
            "run 'agy login'",
            "run `agy login`",
            "token expired",
            "invalid_grant",
        ]
        .iter()
        .any(|k| combined_low.contains(k));

    let is_welcome_err = [
        "welcome to",
        "press enter",
        "terms of service",
        "accept terms",
        "trust this folder",
        "do you trust",
        "consent",
        "[y/n]",
        "(y/n)",
        "select theme",
        "choose auth",
        "first-run",
    ]
    .iter()
    .any(|k| combined_low.contains(k));

    let is_network_err = [
        "dial tcp",
        "i/o timeout",
        "proxyconnect",
        "econnrefused",
        "econnreset",
        "enotfound",
        "tls",
        "certificate",
        "x509",
        "googleapis.com",
        "connection refused",
        "connection reset",
        "network is unreachable",
        "context deadline exceeded",
        "eof",
    ]
    .iter()
    .any(|k| combined_low.contains(k));

    let is_timeout = matches!(err, AcpError::Timeout(_));

    let (state, kind, summary, mut suggestions) = if matches!(err, AcpError::Spawn(_)) {
        (
            ProbeState::Unavailable,
            "process_crash",
            format!("{agent_name} 在「{stage_label}」阶段无法启动进程：{err_text}"),
            vec![
                "检查 CLI 可执行路径是否正确、杀毒软件/系统安全策略是否拦截了可执行文件".into(),
                format!("复制下方终端直跑命令在系统终端执行，确认 {agent_name} 能正常输出"),
            ],
        )
    } else if is_auth_err {
        let mut s = vec![
            format!("在系统终端执行 `{login_hint}` 完成官方账号登录（不要关闭浏览器回调页）"),
            "登录完成后回到 DevPulse 再次点击「重新检测」".into(),
        ];
        if agent_id == "antigravity" {
            s.insert(1, "若 Windows/远程桌面无法自动弹起浏览器，可改跑 `agy login --no-browser` 按提示粘贴授权码".into());
        }
        (
            ProbeState::NotLoggedIn,
            "auth_required",
            format!("{agent_name} 未完成登录或登录态已失效，导致「{stage_label}」被拒绝或阻塞等待浏览器登录。"),
            s,
        )
    } else if is_welcome_err {
        (
            ProbeState::Unavailable,
            "welcome_prompt",
            format!("{agent_name} 在「{stage_label}」阶段停在首次欢迎确认或交互式提示，后台无终端窗口无法自动按键确认。"),
            vec![
                format!("先在系统终端交互运行一次 `{}`，完成首次欢迎确认 / 条款同意", if agent_id == "antigravity" { "agy" } else { agent_id }),
                "确认终端里不再弹出欢迎交互后，回到 DevPulse 点击「重新检测」".into(),
            ],
        )
    } else if is_network_err || (is_timeout && failed_stage == "session_new" && !proxy.inherited_into_child && agent_id == "antigravity") {
        let mut s = Vec::new();
        if !proxy.inherited_into_child {
            s.push("当前未检测到系统代理或 HTTP_PROXY / HTTPS_PROXY：Windows 上 agy 为 Go 程序，需开启系统代理（DevPulse 会自动继承）或在用户环境变量中设置 HTTPS_PROXY（如 http://127.0.0.1:7890）".into());
        } else {
            s.push(format!("已检测到代理（{}），请确认代理节点可正常访问 daily-cloudcode-pa.googleapis.com 且未拦截 TLS 证书", proxy.https_proxy.as_deref().or(proxy.http_proxy.as_deref()).or(proxy.all_proxy.as_deref()).unwrap_or("已配置")));
        }
        s.push("复制下方终端直跑命令测试本地启动与登录态，确认无网络报错或浏览器登录弹窗".into());
        s.push("如冷启动/代理首连偏慢，可在「设置 → Agent」调大 ACP 超时秒数，或直接点击「放宽超时重试」".into());
        (
            ProbeState::Unavailable,
            "proxy_or_network",
            if !proxy.inherited_into_child {
                format!("{agent_name} 在「{stage_label}」阶段响应超时，且未检测到可用代理环境变量（Windows 下 agy 启动后端连接 Google Cloud Code 时会因未继承代理而卡住）。")
            } else {
                format!("{agent_name} 在「{stage_label}」阶段疑似网络/代理建连失败或超时。")
            },
            s,
        )
    } else if is_timeout {
        let budget_secs = if failed_stage == "handshake" {
            timeouts.init.as_secs()
        } else {
            timeouts.session_new.as_secs()
        };
        (
            ProbeState::Unavailable,
            "cold_start_timeout",
            format!(
                "{agent_name} 在「{stage_label}」阶段超过 {budget_secs} 秒未响应{}。",
                if timeouts.cold_start_relaxed { "（已应用冷启动 2× 放宽）" } else { "" }
            ),
            vec![
                "首次启动（尤其 Windows Defender 扫描或初次引导内嵌语言服务）耗时较长，可点击「放宽超时重试」或在「设置 → Agent」增大 ACP 超时".into(),
                format!("在系统终端直接运行 `{}` 检查是否卡在首次欢迎确认或浏览器登录页", if agent_id == "antigravity" { "agy" } else { agent_id }),
                "点击下方「打开日志目录」查看 agent-probe.log 定位具体阻塞点".into(),
            ],
        )
    } else {
        (
            ProbeState::Unavailable,
            "unknown",
            format!("{agent_name} 在「{stage_label}」阶段检测失败：{err_text}"),
            vec![
                "复制下方终端直跑命令复现输出，检查是否有报错信息".into(),
                "点击下方「打开日志目录」查看完整脱敏探活日志".into(),
            ],
        )
    };

    if cfg!(windows) && agent_id == "antigravity" && kind != "auth_required" {
        suggestions.push("Windows 提示：确认未误指向 IDE 垫片脚本，优先使用原生 agy.exe，并在终端先跑通一次 `agy login --status`".into());
    }

    let diag = ProbeDiagnostics {
        root_cause_kind: Some(kind.to_string()),
        root_cause_summary: Some(summary),
        terminal_command: Some(terminal_command),
        login_check: login_check.cloned(),
        proxy_check: Some(proxy.clone()),
        stderr_excerpt: excerpt.map(str::to_string),
        log_file_path: None,
        suggestions,
    };
    (state, diag)
}

/// 完整三阶段 ACP 探活（进程启动 → ACP 握手 `initialize` → `session/new`），实时回调各阶段进度并返回可执行诊断。
#[allow(clippy::too_many_arguments)]
pub async fn probe_acp_staged<F>(
    agent_id: &str,
    agent_name: &str,
    bin: &Path,
    args: &[String],
    cwd: &Path,
    login_hint: &str,
    timeouts: &ResolvedAcpTimeouts,
    mut on_stage: F,
) -> AcpStagedProbeOutcome
where
    F: FnMut(ProbeStageProgress) + Send,
{
    let total_started = Instant::now();
    let init_timeout_ms = timeouts.init.as_millis() as u64;
    let session_timeout_ms = timeouts.session_new.as_millis() as u64;
    let terminal_cmd = build_terminal_repro_command(agent_id, Some(bin), args, login_hint);

    let mut stages = vec![
        ProbeStageResult {
            id: "spawn".into(),
            label: "进程启动".into(),
            status: "running".into(),
            elapsed_ms: None,
            timeout_ms: None,
            detail: Some("正在准备代理环境并启动 ACP 进程…".into()),
        },
        ProbeStageResult {
            id: "handshake".into(),
            label: "ACP 握手".into(),
            status: "pending".into(),
            elapsed_ms: None,
            timeout_ms: Some(init_timeout_ms),
            detail: None,
        },
        ProbeStageResult {
            id: "session_new".into(),
            label: "session/new".into(),
            status: "pending".into(),
            elapsed_ms: None,
            timeout_ms: Some(session_timeout_ms),
            detail: None,
        },
    ];

    let emit = |cb: &mut F, stages: &[ProbeStageResult], cur_id: &str, cur_label: &str, status: &str| {
        cb(ProbeStageProgress {
            agent_id: agent_id.to_string(),
            current_stage_id: cur_id.to_string(),
            current_stage_label: cur_label.to_string(),
            status: status.to_string(),
            stages: stages.to_vec(),
            elapsed_ms: total_started.elapsed().as_millis() as u64,
            cold_start_relaxed: timeouts.cold_start_relaxed,
        });
    };

    emit(&mut on_stage, &stages, "spawn", "进程启动", "running");

    // 针对 Antigravity 前置轻量非交互登录态检查（<5s，不弹窗、不读凭据文件）
    let login_check = if agent_id == "antigravity" {
        let bin_login = bin.to_path_buf();
        tokio::task::spawn_blocking(move || check_antigravity_login_status(&bin_login))
            .await
            .ok()
    } else {
        None
    };

    // 针对 Antigravity 探活附加临时 --log-file 以捕获其内部 boot.go / 鉴权 / 网络日志
    let mut probe_args = args.to_vec();
    let temp_log_path: Option<PathBuf> = if agent_id == "antigravity"
        && !args.iter().any(|a| a == "--log-file" || a == "--cli_log_file")
    {
        let p = std::env::temp_dir().join(format!("dp-agy-probe-{}.log", devpulse_core::ids::new_id()));
        probe_args.push("--log-file".into());
        probe_args.push(p.to_string_lossy().into_owned());
        Some(p)
    } else {
        None
    };

    // 阶段 1：进程启动
    let s1_start = Instant::now();
    let (client, _rx, proxy_inspection) = match AcpClient::spawn_raw(bin, &probe_args, Some(cwd), &[]).await {
        Ok(triple) => triple,
        Err(e) => {
            if let Some(ref p) = temp_log_path {
                let _ = std::fs::remove_file(p);
            }
            let (_, proxy_now) = resolve_proxy_env_overrides();
            stages[0].status = "failed".into();
            stages[0].elapsed_ms = Some(s1_start.elapsed().as_millis() as u64);
            stages[0].detail = Some(e.to_string());
            stages[1].status = "skipped".into();
            stages[2].status = "skipped".into();
            emit(&mut on_stage, &stages, "spawn", "进程启动", "failed");
            let (state, diag) = classify_acp_failure(
                agent_id,
                agent_name,
                "spawn",
                &e,
                None,
                login_check.as_ref(),
                &proxy_now,
                timeouts,
                terminal_cmd,
                login_hint,
            );
            return AcpStagedProbeOutcome {
                ok: false,
                state,
                protocol_info: None,
                account_summary: None,
                capabilities: Vec::new(),
                error: Some(e.to_string()),
                failed_stage: Some("spawn".into()),
                stages,
                cold_start_relaxed: timeouts.cold_start_relaxed,
                init_timeout_ms,
                session_new_timeout_ms: session_timeout_ms,
                diagnostics: diag,
            };
        }
    };

    stages[0].status = "ok".into();
    stages[0].elapsed_ms = Some(s1_start.elapsed().as_millis() as u64);
    stages[0].detail = Some(if proxy_inspection.inherited_into_child {
        "进程已启动（已继承代理环境）".into()
    } else {
        "进程已启动".into()
    });
    stages[1].status = "running".into();
    stages[1].detail = Some(format!(
        "等待 initialize 响应（超时 {}s{}）…",
        timeouts.init.as_secs(),
        if timeouts.cold_start_relaxed { " · 冷启动放宽" } else { "" }
    ));
    emit(&mut on_stage, &stages, "handshake", "ACP 握手", "running");

    // 阶段 2：ACP 握手（initialize）
    let s2_start = Instant::now();
    let init = match client.initialize_raw(timeouts.init).await {
        Ok(v) => v,
        Err(e) => {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let stderr_part = client.stderr_excerpt();
            client.shutdown().await;
            let log_part = temp_log_path.as_deref().map(read_temp_log_tail).unwrap_or_default();
            if let Some(ref p) = temp_log_path {
                let _ = std::fs::remove_file(p);
            }
            let excerpt = combine_excerpts(&stderr_part, &log_part);
            stages[1].status = "failed".into();
            stages[1].elapsed_ms = Some(s2_start.elapsed().as_millis() as u64);
            stages[1].detail = Some(e.to_string());
            stages[2].status = "skipped".into();
            emit(&mut on_stage, &stages, "handshake", "ACP 握手", "failed");
            let (state, diag) = classify_acp_failure(
                agent_id,
                agent_name,
                "handshake",
                &e,
                excerpt.as_deref(),
                login_check.as_ref(),
                &proxy_inspection,
                timeouts,
                terminal_cmd,
                login_hint,
            );
            return AcpStagedProbeOutcome {
                ok: false,
                state,
                protocol_info: None,
                account_summary: None,
                capabilities: Vec::new(),
                error: Some(e.to_string()),
                failed_stage: Some("handshake".into()),
                stages,
                cold_start_relaxed: timeouts.cold_start_relaxed,
                init_timeout_ms,
                session_new_timeout_ms: session_timeout_ms,
                diagnostics: diag,
            };
        }
    };

    let protocol_version = init.get("protocolVersion").and_then(Value::as_i64).unwrap_or(1);
    let agent_title = init
        .pointer("/agentInfo/title")
        .or_else(|| init.pointer("/agentInfo/name"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut capabilities = Vec::new();
    if init.pointer("/agentCapabilities/loadSession").and_then(Value::as_bool) == Some(true) {
        capabilities.push("会话续接".into());
    }
    if init.pointer("/agentCapabilities/promptCapabilities/image").and_then(Value::as_bool) == Some(true) {
        capabilities.push("图片输入".into());
    }
    if init.pointer("/agentCapabilities/mcpCapabilities/http").and_then(Value::as_bool) == Some(true) {
        capabilities.push("HTTP MCP".into());
    }
    let supports_images = init
        .pointer("/agentCapabilities/promptCapabilities/image")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    stages[1].status = "ok".into();
    stages[1].elapsed_ms = Some(s2_start.elapsed().as_millis() as u64);
    stages[1].detail = Some(format!("ACP v{protocol_version}"));
    stages[2].status = "running".into();
    stages[2].detail = Some(format!(
        "等待 session/new 响应（超时 {}s{}）…",
        timeouts.session_new.as_secs(),
        if timeouts.cold_start_relaxed { " · 冷启动放宽" } else { "" }
    ));
    emit(&mut on_stage, &stages, "session_new", "session/new", "running");

    // 阶段 3：session/new（验证后端引导、登录态与模型目录真实可用）
    let s3_start = Instant::now();
    let sess_res = client
        .request_timeout(
            "session/new",
            json!({"cwd": cwd.to_string_lossy(), "mcpServers": []}),
            timeouts.session_new,
        )
        .await;

    let stderr_part = client.stderr_excerpt();
    client.shutdown().await;
    let log_part = temp_log_path.as_deref().map(read_temp_log_tail).unwrap_or_default();
    if let Some(ref p) = temp_log_path {
        let _ = std::fs::remove_file(p);
    }
    let excerpt = combine_excerpts(&stderr_part, &log_part);

    match sess_res {
        Ok(sess) => {
            mark_acp_warm(agent_id);
            let models = parse_session_models(&sess, supports_images);
            let detail = if models.is_empty() {
                "会话建立成功".to_string()
            } else {
                format!("会话建立成功 · 发现 {} 个模型", models.len())
            };
            stages[2].status = "ok".into();
            stages[2].elapsed_ms = Some(s3_start.elapsed().as_millis() as u64);
            stages[2].detail = Some(detail);
            emit(&mut on_stage, &stages, "session_new", "session/new", "ok");

            let account_summary = match (&login_check, &agent_title) {
                (Some(lc), Some(title)) if lc.status == "logged_in" => Some(format!("{title} · 已登录")),
                (Some(lc), None) if lc.status == "logged_in" => Some(lc.summary.clone()),
                (_, title) => title.clone(),
            };
            let diag = ProbeDiagnostics {
                root_cause_kind: None,
                root_cause_summary: None,
                terminal_command: Some(terminal_cmd),
                login_check,
                proxy_check: Some(proxy_inspection),
                stderr_excerpt: excerpt,
                log_file_path: None,
                suggestions: Vec::new(),
            };
            AcpStagedProbeOutcome {
                ok: true,
                state: ProbeState::Ready,
                protocol_info: Some(format!("ACP v{protocol_version}")),
                account_summary,
                capabilities,
                error: None,
                failed_stage: None,
                stages,
                cold_start_relaxed: timeouts.cold_start_relaxed,
                init_timeout_ms,
                session_new_timeout_ms: session_timeout_ms,
                diagnostics: diag,
            }
        }
        Err(e) => {
            stages[2].status = "failed".into();
            stages[2].elapsed_ms = Some(s3_start.elapsed().as_millis() as u64);
            stages[2].detail = Some(e.to_string());
            emit(&mut on_stage, &stages, "session_new", "session/new", "failed");

            let (state, diag) = classify_acp_failure(
                agent_id,
                agent_name,
                "session_new",
                &e,
                excerpt.as_deref(),
                login_check.as_ref(),
                &proxy_inspection,
                timeouts,
                terminal_cmd,
                login_hint,
            );
            AcpStagedProbeOutcome {
                ok: false,
                state,
                protocol_info: Some(format!("ACP v{protocol_version}")),
                account_summary: agent_title,
                capabilities,
                error: Some(e.to_string()),
                failed_stage: Some("session_new".into()),
                stages,
                cold_start_relaxed: timeouts.cold_start_relaxed,
                init_timeout_ms,
                session_new_timeout_ms: session_timeout_ms,
                diagnostics: diag,
            }
        }
    }
}

/// 轻量只读 ACP 握手探活（启动 → initialize → 关闭；保留兼容入口）。
pub async fn probe_acp(bin: &Path, args: &[String], timeout: Duration) -> Result<AcpProbeInfo, String> {
    let fut = async {
        let (client, _rx) = AcpClient::spawn_with_timeout(bin, args, None, &[], timeout)
            .await
            .map_err(|e| e.to_string())?;
        let init = client.init.clone();
        client.shutdown().await;
        let protocol_version = init.get("protocolVersion").and_then(Value::as_i64).unwrap_or(1);
        let agent_title = init
            .pointer("/agentInfo/title")
            .or_else(|| init.pointer("/agentInfo/name"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let mut capabilities = Vec::new();
        if init.pointer("/agentCapabilities/loadSession").and_then(Value::as_bool) == Some(true) {
            capabilities.push("会话续接".into());
        }
        if init.pointer("/agentCapabilities/promptCapabilities/image").and_then(Value::as_bool) == Some(true) {
            capabilities.push("图片输入".into());
        }
        if init.pointer("/agentCapabilities/mcpCapabilities/http").and_then(Value::as_bool) == Some(true) {
            capabilities.push("HTTP MCP".into());
        }
        Ok(AcpProbeInfo { protocol_version, agent_title, capabilities })
    };
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| "ACP 握手探活超时".to_string())?
}

/// 通过 ACP `initialize` + `session/new` 动态枚举模型列表（同时兼容 `models.availableModels` 与 `configOptions`）。
pub async fn list_models(
    bin: &Path,
    args: &[String],
    cwd: &Path,
    timeouts: ResolvedAcpTimeouts,
    agent_id: &str,
) -> Result<Vec<ModelInfo>, String> {
    let total_budget = timeouts.init + timeouts.session_new + Duration::from_secs(5);
    let fut = async {
        let (client, _rx) = AcpClient::spawn_with_timeout(bin, args, Some(cwd), &[], timeouts.init)
            .await
            .map_err(|e| e.to_string())?;
        let sess = client
            .request_timeout(
                "session/new",
                json!({"cwd": cwd.to_string_lossy(), "mcpServers": []}),
                timeouts.session_new,
            )
            .await
            .map_err(|e| e.to_string());
        let supports_images = client
            .init
            .pointer("/agentCapabilities/promptCapabilities/image")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        client.shutdown().await;
        let sess = sess?;
        mark_acp_warm(agent_id);
        Ok(parse_session_models(&sess, supports_images))
    };
    tokio::time::timeout(total_budget, fut)
        .await
        .map_err(|_| "ACP 模型列表获取超时".to_string())?
}

/// 解析 ACP `session/new` 返回的完整会话能力：模型目录、首选切换方式、可用会话模式与推理档位。
pub fn parse_session_capabilities(session_resp: &Value, supports_images: bool) -> AcpSessionCapabilities {
    let mut mode_config_id: Option<String> = None;
    let mut current_mode: Option<String> = None;
    let mut available_modes: Vec<String> = Vec::new();
    let mut thought_config_id: Option<String> = None;
    let mut thought_efforts: Vec<Effort> = Vec::new();
    let mut default_thought: Option<String> = None;

    if let Some(opts) = session_resp.get("configOptions").and_then(Value::as_array) {
        for opt in opts {
            let cat = opt.get("category").and_then(Value::as_str).unwrap_or("");
            let id = opt.get("id").and_then(Value::as_str).unwrap_or("");
            if cat == "mode" || id == "mode" {
                mode_config_id = Some(if id.is_empty() { "mode".into() } else { id.to_string() });
                current_mode = opt.get("currentValue").and_then(Value::as_str).map(str::to_string);
                if let Some(vals) = opt.get("options").and_then(Value::as_array) {
                    for v in vals {
                        if let Some(val) = v.get("value").or_else(|| v.get("id")).and_then(Value::as_str)
                            && !val.is_empty()
                        {
                            available_modes.push(val.to_string());
                        }
                    }
                }
            } else if cat == "thought_level" || id == "thought_level" || cat == "reasoning_effort" {
                thought_config_id = Some(if id.is_empty() { "thought_level".into() } else { id.to_string() });
                default_thought = opt.get("currentValue").and_then(Value::as_str).map(str::to_string);
                if let Some(vals) = opt.get("options").and_then(Value::as_array) {
                    for v in vals {
                        if let Some(val) = v.get("value").or_else(|| v.get("id")).and_then(Value::as_str)
                            && !val.is_empty()
                        {
                            thought_efforts.push(Effort {
                                id: val.to_string(),
                                description: v.get("description").or_else(|| v.get("name")).and_then(Value::as_str).unwrap_or("").to_string(),
                            });
                        }
                    }
                }
            }
        }
    }
    if available_modes.is_empty()
        && let Some(arr) = session_resp.pointer("/modes/availableModes").and_then(Value::as_array)
    {
        current_mode = session_resp.pointer("/modes/currentModeId").and_then(Value::as_str).map(str::to_string);
        for item in arr {
            if let Some(val) = item.get("id").and_then(Value::as_str)
                && !val.is_empty()
            {
                available_modes.push(val.to_string());
            }
        }
    }

    let available_thoughts: Vec<String> = thought_efforts.iter().map(|e| e.id.clone()).collect();
    let mut out = Vec::new();

    if let Some(arr) = session_resp.pointer("/models/availableModels").and_then(Value::as_array)
        && !arr.is_empty()
    {
        let current = session_resp.pointer("/models/currentModelId").and_then(Value::as_str);
        for item in arr {
            let Some(id) = item.get("modelId").or_else(|| item.get("id")).and_then(Value::as_str) else { continue };
            let name = item.get("name").and_then(Value::as_str).unwrap_or(id).to_string();
            let description = item.get("description").and_then(Value::as_str).unwrap_or("").to_string();
            out.push(ModelInfo {
                id: id.to_string(),
                name,
                description,
                efforts: Vec::new(),
                default_effort: None,
                images: supports_images,
                is_default: current == Some(id),
            });
        }
        if !out.is_empty() && !out.iter().any(|m| m.is_default) {
            out[0].is_default = true;
        }
        let current_model = current
            .map(str::to_string)
            .or_else(|| out.iter().find(|m| m.is_default).map(|m| m.id.clone()));
        return AcpSessionCapabilities {
            models: out,
            current_model,
            model_switch: AcpModelSwitchMethod::SetModel,
            mode_config_id,
            current_mode,
            available_modes,
            thought_config_id,
            available_thoughts,
        };
    }

    let mut current_opt: Option<String> = None;
    if let Some(opts) = session_resp.get("configOptions").and_then(Value::as_array) {
        for opt in opts {
            let is_model = opt.get("category").and_then(Value::as_str) == Some("model")
                || opt.get("id").and_then(Value::as_str) == Some("model");
            if !is_model {
                continue;
            }
            let current = opt.get("currentValue").and_then(Value::as_str);
            if current_opt.is_none() {
                current_opt = current.map(str::to_string);
            }
            if let Some(values) = opt.get("options").and_then(Value::as_array) {
                for v in values {
                    let Some(id) = v.get("value").or_else(|| v.get("id")).and_then(Value::as_str) else { continue };
                    let name = v.get("name").and_then(Value::as_str).unwrap_or(id).to_string();
                    let description = v.get("description").and_then(Value::as_str).unwrap_or("").to_string();
                    out.push(ModelInfo {
                        id: id.to_string(),
                        name,
                        description,
                        efforts: thought_efforts.clone(),
                        default_effort: default_thought.clone(),
                        images: supports_images,
                        is_default: current == Some(id),
                    });
                }
            }
        }
    }

    if !out.is_empty() && !out.iter().any(|m| m.is_default) {
        out[0].is_default = true;
    }
    let current_model = current_opt.or_else(|| out.iter().find(|m| m.is_default).map(|m| m.id.clone()));
    AcpSessionCapabilities {
        models: out,
        current_model,
        model_switch: AcpModelSwitchMethod::SetConfigOption,
        mode_config_id,
        current_mode,
        available_modes,
        thought_config_id,
        available_thoughts,
    }
}

/// 解析 ACP `session/new` 返回的模型目录（支持 `models.availableModels` 与 `configOptions[category="model"]` 两种标准格式）。
pub fn parse_session_models(session_resp: &Value, supports_images: bool) -> Vec<ModelInfo> {
    parse_session_capabilities(session_resp, supports_images).models
}

/// 根据用户审批决定构造 ACP `session/request_permission` 回包。
pub fn permission_response(params: &Value, decision: &str) -> Value {
    let options = params.get("options").and_then(Value::as_array);
    let pick = |kinds: &[&str]| -> Option<String> {
        let arr = options?;
        for want in kinds {
            if let Some(id) = arr.iter().find_map(|o| {
                let kind = o.get("kind").and_then(Value::as_str).unwrap_or("");
                if kind == *want {
                    o.get("optionId").and_then(Value::as_str).map(str::to_string)
                } else {
                    None
                }
            }) {
                return Some(id);
            }
        }
        None
    };

    let selected = match decision {
        "acceptForSession" => pick(&["allow_always", "allow_once"]),
        "accept" => pick(&["allow_once", "allow_always"]),
        "decline" => pick(&["reject_once", "reject_always"]),
        _ => None,
    };
    match selected {
        Some(option_id) => json!({"outcome": {"outcome": "selected", "optionId": option_id}}),
        None => json!({"outcome": {"outcome": "cancelled"}}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_available_models_and_config_options() {
        let agy_like = json!({
            "sessionId": "s1",
            "models": {
                "currentModelId": "gemini-4-carbon-high",
                "availableModels": [
                    {"modelId": "gemini-4-neon-high", "name": "Gemini Neon (High)"},
                    {"modelId": "gemini-4-carbon-high", "name": "Gemini Carbon (High)"}
                ]
            }
        });
        let m1 = parse_session_models(&agy_like, true);
        assert_eq!(m1.len(), 2);
        assert!(!m1[0].is_default);
        assert!(m1[1].is_default);

        let opencode_like = json!({
            "sessionId": "s2",
            "configOptions": [{
                "id": "model",
                "category": "model",
                "currentValue": "opencode/big-pickle",
                "options": [
                    {"value": "opencode/big-pickle", "name": "OpenCode / Big Pickle"},
                    {"value": "opencode/deepseek", "name": "OpenCode / DeepSeek"}
                ]
            }]
        });
        let m2 = parse_session_models(&opencode_like, false);
        assert_eq!(m2.len(), 2);
        assert!(m2[0].is_default);
        assert!(!m2[0].images);
    }

    #[test]
    fn maps_permission_decisions_to_acp_outcome() {
        let params = json!({
            "options": [
                {"optionId": "opt-once", "kind": "allow_once"},
                {"optionId": "opt-always", "kind": "allow_always"},
                {"optionId": "opt-deny", "kind": "reject_once"}
            ]
        });
        assert_eq!(
            permission_response(&params, "accept"),
            json!({"outcome": {"outcome": "selected", "optionId": "opt-once"}})
        );
        assert_eq!(
            permission_response(&params, "acceptForSession"),
            json!({"outcome": {"outcome": "selected", "optionId": "opt-always"}})
        );
        assert_eq!(
            permission_response(&params, "decline"),
            json!({"outcome": {"outcome": "selected", "optionId": "opt-deny"}})
        );
        assert_eq!(
            permission_response(&params, "cancel"),
            json!({"outcome": {"outcome": "cancelled"}})
        );
    }

    #[test]
    fn parses_dual_structure_capabilities_and_flag_fallback() {
        let agy_dual = json!({
            "sessionId": "s-agy",
            "models": {
                "currentModelId": "gemini-4-neon-high",
                "availableModels": [
                    {"modelId": "gemini-4-neon-high", "name": "Gemini Neon (High)"},
                    {"modelId": "gemini-4-carbon-high", "name": "Gemini Carbon (High)"}
                ]
            },
            "configOptions": [
                {"id": "model", "category": "model", "currentValue": "gemini-4-neon", "options": [{"value": "gemini-4-neon", "name": "Gemini Neon"}]},
                {"id": "mode", "category": "mode", "currentValue": "default", "options": [{"value": "default"}, {"value": "plan"}]}
            ]
        });
        let caps = parse_session_capabilities(&agy_dual, true);
        assert_eq!(caps.model_switch, AcpModelSwitchMethod::SetModel);
        assert_eq!(caps.current_model.as_deref(), Some("gemini-4-neon-high"));
        assert_eq!(caps.mode_config_id.as_deref(), Some("mode"));
        assert!(caps.available_modes.contains(&"plan".to_string()));

        assert_eq!(
            fallback_acp_flag_args(&["--acp".into()], "error: unknown option '--acp'"),
            Some(vec!["--experimental-acp".into()])
        );
        assert_eq!(
            fallback_acp_flag_args(&["--experimental-acp".into()], "unknown flag: --experimental-acp"),
            Some(vec!["--acp".into()])
        );
        assert_eq!(fallback_acp_flag_args(&["--acp".into()], "Authentication required"), None);
    }

    #[test]
    fn pending_guard_cleans_up_on_drop() {
        let pending: Pending = Arc::new(StdMutex::new(HashMap::new()));
        let (tx, _rx) = oneshot::channel();
        pending.lock().unwrap().insert(42, tx);
        {
            let _g = PendingGuard { pending: pending.clone(), id: 42 };
            assert!(pending.lock().unwrap().contains_key(&42));
        }
        assert!(!pending.lock().unwrap().contains_key(&42));
    }

    #[test]
    fn timeout_config_relaxes_cold_start_and_tightens_after_warm() {
        let agent = "test-cold-agent-1";
        reset_acp_warm_for_test(agent);
        let cfg = AcpTimeoutConfig {
            init_timeout_secs: 25,
            session_new_timeout_secs: 40,
            cold_start_relax: true,
        };
        let cold = cfg.resolve(agent, false);
        assert!(cold.cold_start_relaxed);
        assert_eq!(cold.init, Duration::from_secs(50));
        assert_eq!(cold.session_new, Duration::from_secs(80));

        mark_acp_warm(agent);
        let warm = cfg.resolve(agent, false);
        assert!(!warm.cold_start_relaxed);
        assert_eq!(warm.init, Duration::from_secs(25));
        assert_eq!(warm.session_new, Duration::from_secs(40));

        // 显式要求放宽重试时仍然放宽 2x
        let forced = cfg.resolve(agent, true);
        assert!(forced.cold_start_relaxed);
        assert_eq!(forced.session_new, Duration::from_secs(80));
        reset_acp_warm_for_test(agent);
    }

    #[test]
    fn classifies_auth_welcome_and_proxy_root_causes() {
        let timeouts = ResolvedAcpTimeouts {
            init: Duration::from_secs(30),
            session_new: Duration::from_secs(45),
            cold_start_relaxed: false,
            base_init_secs: 30,
            base_session_new_secs: 45,
        };
        let no_proxy = ProxyEnvInspection {
            source: "none".into(),
            inherited_into_child: false,
            summary: "未检测到代理".into(),
            ..Default::default()
        };

        let (st1, d1) = classify_acp_failure(
            "antigravity",
            "Antigravity",
            "session_new",
            &AcpError::Remote { method: "session/new".into(), code: -32000, message: "Authentication required".into() },
            None,
            None,
            &no_proxy,
            &timeouts,
            "agy login --status && agy acp".into(),
            "agy login",
        );
        assert_eq!(st1, ProbeState::NotLoggedIn);
        assert_eq!(d1.root_cause_kind.as_deref(), Some("auth_required"));

        let (st2, d2) = classify_acp_failure(
            "antigravity",
            "Antigravity",
            "handshake",
            &AcpError::Timeout("initialize".into()),
            Some("[stdout] Welcome to Antigravity! Press Enter to accept Terms of Service"),
            None,
            &no_proxy,
            &timeouts,
            "agy acp".into(),
            "agy login",
        );
        assert_eq!(st2, ProbeState::Unavailable);
        assert_eq!(d2.root_cause_kind.as_deref(), Some("welcome_prompt"));

        let (st3, d3) = classify_acp_failure(
            "antigravity",
            "Antigravity",
            "session_new",
            &AcpError::Timeout("session/new".into()),
            Some("dial tcp 142.250.1.1:443: i/o timeout"),
            None,
            &no_proxy,
            &timeouts,
            "agy login --status && agy acp".into(),
            "agy login",
        );
        assert_eq!(st3, ProbeState::Unavailable);
        assert_eq!(d3.root_cause_kind.as_deref(), Some("proxy_or_network"));
    }

    #[test]
    fn sanitize_redacts_tokens_and_masks_email() {
        let raw = "Signed in as alice.dev@example.com with Bearer secret-token-1234567890";
        let clean = sanitize_diagnostic_excerpt(raw);
        assert!(!clean.contains("alice.dev@example.com"));
        assert!(clean.contains("a***@example.com"));
        assert!(!clean.contains("secret-token-1234567890"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_acp_staged_reports_all_three_stages_and_handles_session_new_timeout() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("dp-acp-stage-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("mock-acp.py");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import json, sys, time
mode = sys.argv[1] if len(sys.argv) > 1 else "ok"
for line in sys.stdin:
    msg = json.loads(line)
    m = msg.get("method")
    i = msg.get("id")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{"protocolVersion":1,"agentInfo":{"name":"Mock ACP"},"agentCapabilities":{"loadSession":True}}}), flush=True)
    elif m == "session/new":
        if mode == "timeout":
            print("dial tcp daily-cloudcode-pa.googleapis.com:443: i/o timeout", file=sys.stderr, flush=True)
            time.sleep(5)
        elif mode == "auth":
            print(json.dumps({"jsonrpc":"2.0","id":i,"error":{"code":-32000,"message":"Authentication required"}}), flush=True)
        else:
            print(json.dumps({"jsonrpc":"2.0","id":i,"result":{"sessionId":"s-1","models":{"currentModelId":"m1","availableModels":[{"modelId":"m1","name":"M1"}]}}}), flush=True)
"#,
        )
        .unwrap();
        let mut perm = std::fs::metadata(&script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&script, perm).unwrap();

        let fast_timeouts = ResolvedAcpTimeouts {
            init: Duration::from_secs(3),
            session_new: Duration::from_millis(600),
            cold_start_relaxed: false,
            base_init_secs: 3,
            base_session_new_secs: 1,
        };

        // 1. 正常三阶段通过
        let mut events_ok = Vec::new();
        let ok_res = probe_acp_staged(
            "mock-acp-ok",
            "Mock ACP",
            &script,
            &["ok".into()],
            &dir,
            "mock login",
            &fast_timeouts,
            |ev| events_ok.push((ev.current_stage_id, ev.status)),
        )
        .await;
        assert!(ok_res.ok, "expected ok, got {:?}", ok_res.error);
        assert_eq!(ok_res.stages.len(), 3);
        assert!(ok_res.stages.iter().all(|s| s.status == "ok"));
        assert!(events_ok.iter().any(|(id, st)| id == "spawn" && st == "running"));
        assert!(events_ok.iter().any(|(id, st)| id == "handshake" && st == "running"));
        assert!(events_ok.iter().any(|(id, st)| id == "session_new" && st == "ok"));

        // 2. session/new 超时 → 精准定位阶段 + 捕获 stderr 诊断
        let to_res = probe_acp_staged(
            "mock-acp-to",
            "Mock ACP",
            &script,
            &["timeout".into()],
            &dir,
            "mock login",
            &fast_timeouts,
            |_| {},
        )
        .await;
        assert!(!to_res.ok);
        assert_eq!(to_res.failed_stage.as_deref(), Some("session_new"));
        assert_eq!(to_res.stages[0].status, "ok");
        assert_eq!(to_res.stages[1].status, "ok");
        assert_eq!(to_res.stages[2].status, "failed");
        assert!(to_res.diagnostics.stderr_excerpt.as_deref().unwrap_or("").contains("i/o timeout"));
        assert_eq!(to_res.diagnostics.root_cause_kind.as_deref(), Some("proxy_or_network"));

        // 3. session/new 返回 -32000 → 识别未登录
        let auth_res = probe_acp_staged(
            "mock-acp-auth",
            "Mock ACP",
            &script,
            &["auth".into()],
            &dir,
            "mock login",
            &fast_timeouts,
            |_| {},
        )
        .await;
        assert!(!auth_res.ok);
        assert_eq!(auth_res.state, ProbeState::NotLoggedIn);
        assert_eq!(auth_res.failed_stage.as_deref(), Some("session_new"));
        assert_eq!(auth_res.diagnostics.root_cause_kind.as_deref(), Some("auth_required"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
