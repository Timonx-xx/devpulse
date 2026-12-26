//! `codex app-server` JSON-RPC（stdio，换行分隔 JSON）客户端。
//!
//! - 客户端请求：`request()` 按自增 id 关联响应。
//! - 服务端通知与服务端反向请求（审批等）统一投递到 `Inbound` 通道。
//! - 凭据零触碰：子进程继承当前用户环境，由官方 CLI 自管登录态与刷新；对 token 刷新 / attestation
//!   等反向请求一律以 -32601 拒绝。

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::codex::CodexBinary;
use crate::env::{ProcessTreeGuard, apply_agent_proxy_env_tokio, isolate_process_group, kill_process_tree, quiet_tokio, tool_path};

#[derive(Debug, thiserror::Error)]
pub enum RpcError {
    #[error("无法启动 codex app-server：{0}")]
    Spawn(std::io::Error),
    #[error("codex app-server 已退出")]
    Closed,
    #[error("codex app-server 已退出：{0}")]
    ClosedWithStderr(String),
    #[error("等待 {0} 响应超时")]
    Timeout(String),
    #[error("{method} 失败（{code}）：{message}")]
    Remote { method: String, code: i64, message: String },
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// 服务端推送。
#[derive(Debug, Clone)]
pub enum Inbound {
    Notification { method: String, params: Value },
    /// 服务端反向请求（需 `respond`）。
    Request { id: Value, method: String, params: Value },
    /// 进程退出或 stdout 关闭。
    Exited,
}

type Pending = Arc<StdMutex<HashMap<i64, oneshot::Sender<Result<Value, (i64, String)>>>>>;

struct PendingGuard {
    pending: Pending,
    id: i64,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
    }
}

pub struct AppServer {
    stdin: Mutex<ChildStdin>,
    next_id: AtomicI64,
    pending: Pending,
    child: Mutex<Child>,
    process_guard: StdMutex<ProcessTreeGuard>,
    stderr_tail: Arc<StdMutex<VecDeque<String>>>,
}

/// `codex app-server` 启动附加选项（用于注入可选 MCP 插件配置与子进程环境变量）。
#[derive(Default)]
pub struct SpawnOptions {
    /// 附加 CLI 参数（例如 `-c mcp_servers.pds.url=...`，绝不携带令牌明文）。
    pub extra_args: Vec<String>,
    /// 仅传给子进程的环境变量（例如 `DEVPULSE_PDS_MCP_TOKEN`）。
    pub extra_env: Vec<(String, String)>,
}

impl std::fmt::Debug for SpawnOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let keys: Vec<&str> = self.extra_env.iter().map(|(k, _)| k.as_str()).collect();
        f.debug_struct("SpawnOptions")
            .field("extra_args", &self.extra_args)
            .field("extra_env_keys", &keys)
            .finish()
    }
}

const REFUSED_SERVER_METHODS: &[&str] = &["account/chatgptAuthTokens/refresh", "attestation/generate"];

impl AppServer {
    /// 启动并完成 `initialize` 握手，返回客户端与推送通道。
    pub async fn spawn(
        bin: &CodexBinary,
        cwd: Option<&Path>,
    ) -> Result<(Arc<AppServer>, Value, mpsc::UnboundedReceiver<Inbound>), RpcError> {
        Self::spawn_with_options(bin, cwd, SpawnOptions::default()).await
    }

    /// 带可选附加参数与环境变量启动 `codex app-server`。
    pub async fn spawn_with_options(
        bin: &CodexBinary,
        cwd: Option<&Path>,
        opts: SpawnOptions,
    ) -> Result<(Arc<AppServer>, Value, mpsc::UnboundedReceiver<Inbound>), RpcError> {
        let mut cmd = Command::new(&bin.path);
        cmd.arg("app-server")
            .args(&opts.extra_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env("PATH", bin.path_env());
        apply_agent_proxy_env_tokio(&mut cmd);
        for (k, v) in &bin.env {
            cmd.env(k, v);
        }
        for (k, v) in &opts.extra_env {
            cmd.env(k, v);
        }
        if let Some(c) = cwd {
            cmd.current_dir(c);
        }
        quiet_tokio(&mut cmd);
        isolate_process_group(&mut cmd);
        let mut child = cmd.spawn().map_err(RpcError::Spawn)?;
        let child_pid = child.id();
        let stdin = child.stdin.take().ok_or(RpcError::Closed)?;
        let stdout = child.stdout.take().ok_or(RpcError::Closed)?;
        let stderr = child.stderr.take();
        let (tx, rx) = mpsc::unbounded_channel();
        let pending: Pending = Arc::new(StdMutex::new(HashMap::new()));
        let stderr_tail: Arc<StdMutex<VecDeque<String>>> = Arc::new(StdMutex::new(VecDeque::with_capacity(24)));
        if let Some(err_stream) = stderr {
            let tail_ref = stderr_tail.clone();
            tokio::spawn(async move {
                let mut err_lines = BufReader::new(err_stream).lines();
                while let Ok(Some(line)) = err_lines.next_line().await {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let clipped: String = trimmed.chars().take(240).collect();
                    let mut g = tail_ref.lock().unwrap_or_else(|e| e.into_inner());
                    if g.len() >= 20 {
                        g.pop_front();
                    }
                    g.push_back(clipped);
                }
            });
        }
        let server = Arc::new(AppServer {
            stdin: Mutex::new(stdin),
            next_id: AtomicI64::new(1),
            pending: pending.clone(),
            child: Mutex::new(child),
            process_guard: StdMutex::new(ProcessTreeGuard::new(child_pid)),
            stderr_tail,
        });

        let weak = Arc::downgrade(&server);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
                let has_method = msg.get("method").and_then(Value::as_str).map(str::to_string);
                let id = msg.get("id").cloned();
                match (has_method, id) {
                    (Some(method), Some(id)) => {
                        let params = msg.get("params").cloned().unwrap_or(Value::Null);
                        if REFUSED_SERVER_METHODS.contains(&method.as_str()) {
                            if let Some(s) = weak.upgrade() {
                                let _ = s.respond_error(id, -32601, "not supported by DevPulse").await;
                            }
                            continue;
                        }
                        let _ = tx.send(Inbound::Request { id, method, params });
                    }
                    (Some(method), None) => {
                        let params = msg.get("params").cloned().unwrap_or(Value::Null);
                        let _ = tx.send(Inbound::Notification { method, params });
                    }
                    (None, Some(id)) => {
                        let Some(id) = id.as_i64() else { continue };
                        let waiter = pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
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
            pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
            let _ = tx.send(Inbound::Exited);
        });

        let init = server
            .request_timeout(
                "initialize",
                json!({
                    "clientInfo": {"name": "devpulse", "title": "DevPulse", "version": env!("CARGO_PKG_VERSION")},
                    "capabilities": {"experimentalApi": false, "requestAttestation": false}
                }),
                Duration::from_secs(30),
            )
            .await?;
        server.notify("initialized", Value::Null).await?;
        Ok((server, init, rx))
    }

    async fn write(&self, msg: &Value) -> Result<(), RpcError> {
        let mut line = serde_json::to_vec(msg).expect("json");
        line.push(b'\n');
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(&line).await.map_err(|_| RpcError::Closed)?;
        stdin.flush().await.map_err(|_| RpcError::Closed)?;
        Ok(())
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.request_timeout(method, params, Duration::from_secs(120)).await
    }

    pub async fn request_timeout(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, RpcError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        let _guard = PendingGuard { pending: self.pending.clone(), id };
        let mut msg = json!({"jsonrpc": "2.0", "id": id, "method": method});
        if !params.is_null() {
            msg["params"] = params;
        }
        self.write(&msg).await?;
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err((code, message)))) => Err(RpcError::Remote { method: method.into(), code, message }),
            Ok(Err(_)) => {
                let tail = self.recent_stderr_summary();
                if tail.is_empty() {
                    Err(RpcError::Closed)
                } else {
                    Err(RpcError::ClosedWithStderr(tail))
                }
            }
            Err(_) => {
                let tail = self.recent_stderr_summary();
                if tail.is_empty() {
                    Err(RpcError::Timeout(method.into()))
                } else {
                    Err(RpcError::Timeout(format!("{method}（最近 stderr：{tail}）")))
                }
            }
        }
    }

    /// 返回最近几行经过脱敏与长度裁剪的 `codex app-server` stderr 摘要，便于定位启动/线程卡死原因。
    pub fn recent_stderr_summary(&self) -> String {
        let g = self.stderr_tail.lock().unwrap_or_else(|e| e.into_inner());
        let joined: String = g
            .iter()
            .rev()
            .take(4)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | ");
        let clean = devpulse_core::sanitize::scan_and_redact_text(&joined).redacted;
        clean.chars().take(300).collect()
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), RpcError> {
        let mut msg = json!({"jsonrpc": "2.0", "method": method});
        if !params.is_null() {
            msg["params"] = params;
        }
        self.write(&msg).await
    }

    pub async fn respond(&self, id: Value, result: Value) -> Result<(), RpcError> {
        self.write(&json!({"jsonrpc": "2.0", "id": id, "result": result})).await
    }

    pub async fn respond_error(&self, id: Value, code: i64, message: &str) -> Result<(), RpcError> {
        self.write(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})).await
    }

    pub async fn shutdown(&self) {
        let mut child = self.child.lock().await;
        kill_process_tree(&mut child).await;
        self.process_guard.lock().unwrap_or_else(|e| e.into_inner()).disarm();
    }
}

/// 测试辅助：确认 PATH 已合并（避免未使用警告）。
#[allow(dead_code)]
fn _path_used() -> std::ffi::OsString {
    tool_path()
}
