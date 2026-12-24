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

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::catalog::ModelInfo;
use crate::env::{ProcessTreeGuard, isolate_process_group, kill_process_tree, quiet_tokio, tool_path};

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

pub struct AcpClient {
    stdin: Mutex<ChildStdin>,
    next_id: AtomicI64,
    pending: Pending,
    inbound_tx: mpsc::UnboundedSender<AcpInbound>,
    child: Mutex<Child>,
    process_guard: StdMutex<ProcessTreeGuard>,
    pub init: Value,
}

impl AcpClient {
    pub async fn spawn(
        bin: &Path,
        args: &[String],
        cwd: Option<&Path>,
        extra_env: &[(String, String)],
    ) -> Result<(Arc<Self>, mpsc::UnboundedReceiver<AcpInbound>), AcpError> {
        let mut cmd = Command::new(bin);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .env("PATH", tool_path());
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
        let (tx, rx) = mpsc::unbounded_channel();
        let pending: Pending = Arc::new(StdMutex::new(HashMap::new()));

        let client = Arc::new(Self {
            stdin: Mutex::new(stdin),
            next_id: AtomicI64::new(1),
            pending: pending.clone(),
            inbound_tx: tx.clone(),
            child: Mutex::new(child),
            process_guard: StdMutex::new(ProcessTreeGuard::new(child_pid)),
            init: Value::Null,
        });

        let pending_reader = pending.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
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

        let init = client
            .request_timeout(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientInfo": {"name": "devpulse", "title": "DevPulse", "version": env!("CARGO_PKG_VERSION")},
                    "clientCapabilities": {}
                }),
                Duration::from_secs(20),
            )
            .await?;

        // 构造携带 init 的不可变包装（把子句柄与通道原样保留）
        let with_init = Arc::try_unwrap(client).map(|mut c| {
            c.init = init;
            Arc::new(c)
        });
        let client = match with_init {
            Ok(c) => c,
            Err(c) => c,
        };
        Ok((client, rx))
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

/// 轻量只读 ACP 握手探活（启动 → initialize → 关闭）。
pub async fn probe_acp(bin: &Path, args: &[String], timeout: Duration) -> Result<AcpProbeInfo, String> {
    let fut = async {
        let (client, _rx) = AcpClient::spawn(bin, args, None, &[]).await.map_err(|e| e.to_string())?;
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
pub async fn list_models(bin: &Path, args: &[String], cwd: &Path, timeout: Duration) -> Result<Vec<ModelInfo>, String> {
    let fut = async {
        let (client, _rx) = AcpClient::spawn(bin, args, Some(cwd), &[]).await.map_err(|e| e.to_string())?;
        let sess = client
            .request_timeout(
                "session/new",
                json!({"cwd": cwd.to_string_lossy(), "mcpServers": []}),
                Duration::from_secs(10),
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
        Ok(parse_session_models(&sess, supports_images))
    };
    tokio::time::timeout(timeout, fut)
        .await
        .map_err(|_| "ACP 模型列表获取超时".to_string())?
}

/// 解析 ACP `session/new` 返回的模型目录（支持 `models.availableModels` 与 `configOptions[category="model"]` 两种标准格式）。
pub fn parse_session_models(session_resp: &Value, supports_images: bool) -> Vec<ModelInfo> {
    let mut out = Vec::new();

    // 格式 1：models.availableModels（如 Antigravity / 早期 ACP 规范）
    if let Some(arr) = session_resp.pointer("/models/availableModels").and_then(Value::as_array) {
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
        return out;
    }

    // 格式 2：configOptions 中 category == "model" 或 id == "model"（如 OpenCode / 新版 ACP 规范）
    if let Some(opts) = session_resp.get("configOptions").and_then(Value::as_array) {
        for opt in opts {
            let is_model = opt.get("category").and_then(Value::as_str) == Some("model")
                || opt.get("id").and_then(Value::as_str) == Some("model");
            if !is_model {
                continue;
            }
            let current = opt.get("currentValue").and_then(Value::as_str);
            if let Some(values) = opt.get("options").and_then(Value::as_array) {
                for v in values {
                    let Some(id) = v.get("value").or_else(|| v.get("id")).and_then(Value::as_str) else { continue };
                    let name = v.get("name").and_then(Value::as_str).unwrap_or(id).to_string();
                    let description = v.get("description").and_then(Value::as_str).unwrap_or("").to_string();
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
            }
        }
    }

    if !out.is_empty() && !out.iter().any(|m| m.is_default) {
        out[0].is_default = true;
    }
    out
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
}
