//! 自定义连接器统一探测与共享单端口确定性回环 MCP 中继/桥接（支持 HTTP 与 Stdio）。
//!
//! 安全与上下文边界：
//! - Agent 仅连接 Runner 托管的共享单端口确定性路径（`http://127.0.0.1:<port>/mcp/conn/<hash>`），
//!   任务标识通过 `X-DevPulse-Task-Id` 请求头传递且绝不透传上游，绝不暴露凭据、环境变量令牌或系统凭据库明文；
//! - 每次请求均实时核对连接器是否仍存在、启用、匹配当前项目范围且指纹未变，禁用或删除后立即 403；
//! - 统一复用 `pds::relay::shape_relay_body` 限制 `tools/call` 成功返回在 ~2,000 tokens 内，错误响应原样透传；
//! - Stdio 连接器按需拉起子进程，通过内存 env 仅向该子进程注入其自有凭据，销毁或关闭时整棵进程树回收。

use std::collections::HashSet;
use std::process::Stdio;
use std::sync::{Arc, Weak};
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};

use super::secrets::redact_connector_text;
use super::{
    ConnectorAuthMode, ConnectorConfig, ConnectorToolInfo, ConnectorTransport, ConnectorsService,
};
use crate::mcp_loopback::{BoxedMcpHandler, LoopbackMcpGateway, deterministic_route_path};
use crate::pds::classify_tool_readonly;
use crate::pds::relay::shape_relay_body;
use crate::pds::secrets::{SecretString, is_valid_env_var_name, lookup_env_var};

const MAX_UPSTREAM_BYTES: usize = 2 * 1024 * 1024;
const STDIO_CALL_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct ProbeOutput {
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub protocol_version: Option<String>,
    pub tools: Vec<ConnectorToolInfo>,
}

pub(super) struct EndpointHandle {
    pub connector_id: String,
    pub path: String,
    pub url: String,
    pub fingerprint: String,
    pub active_tasks: HashSet<String>,
    stdio_holder: Option<Arc<tokio::sync::Mutex<Option<StdioProcess>>>>,
}

impl Drop for EndpointHandle {
    fn drop(&mut self) {
        if let Some(holder) = self.stdio_holder.take()
            && let Ok(mut guard) = holder.try_lock()
            && let Some(mut proc) = guard.take()
        {
            let _ = proc.child.start_kill();
        }
    }
}

struct StdioProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    initialized: bool,
}

impl Drop for StdioProcess {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

#[derive(Clone)]
struct HttpRelayState {
    service: Weak<ConnectorsService>,
    connector_id: String,
    project_id: Option<String>,
    fingerprint: String,
    readonly_only: bool,
    allowed_tools: Vec<String>,
}

#[derive(Clone)]
struct StdioBridgeState {
    service: Weak<ConnectorsService>,
    connector_id: String,
    project_id: Option<String>,
    fingerprint: String,
    readonly_only: bool,
    allowed_tools: Vec<String>,
    process: Arc<tokio::sync::Mutex<Option<StdioProcess>>>,
}

pub(super) fn connector_route_path(connector_id: &str, project_id: Option<&str>) -> String {
    deterministic_route_path("conn", &[connector_id, project_id.unwrap_or("")])
}

pub(super) async fn spawn_http_endpoint(
    gateway: &LoopbackMcpGateway,
    service: &Arc<ConnectorsService>,
    task_id: &str,
    project_id: Option<&str>,
    cfg: &ConnectorConfig,
    fingerprint: String,
    allowed_tools: Vec<String>,
) -> Option<EndpointHandle> {
    let path = connector_route_path(&cfg.id, project_id);
    let state = HttpRelayState {
        service: Arc::downgrade(service),
        connector_id: cfg.id.clone(),
        project_id: project_id.map(str::to_string),
        fingerprint: fingerprint.clone(),
        readonly_only: cfg.readonly_only,
        allowed_tools,
    };
    let handler: BoxedMcpHandler = Arc::new(move |headers, payload| {
        let st = state.clone();
        Box::pin(async move { forward_http(st, headers, payload).await })
    });
    let url = gateway.register_route(&path, handler).await?;
    let mut active_tasks = HashSet::new();
    active_tasks.insert(task_id.to_string());
    Some(EndpointHandle {
        connector_id: cfg.id.clone(),
        path,
        url,
        fingerprint,
        active_tasks,
        stdio_holder: None,
    })
}

pub(super) async fn spawn_stdio_endpoint(
    gateway: &LoopbackMcpGateway,
    service: &Arc<ConnectorsService>,
    task_id: &str,
    project_id: Option<&str>,
    cfg: &ConnectorConfig,
    fingerprint: String,
    allowed_tools: Vec<String>,
) -> Option<EndpointHandle> {
    let path = connector_route_path(&cfg.id, project_id);
    let process = Arc::new(tokio::sync::Mutex::new(None));
    let state = StdioBridgeState {
        service: Arc::downgrade(service),
        connector_id: cfg.id.clone(),
        project_id: project_id.map(str::to_string),
        fingerprint: fingerprint.clone(),
        readonly_only: cfg.readonly_only,
        allowed_tools,
        process: process.clone(),
    };
    let handler: BoxedMcpHandler = Arc::new(move |_headers, payload| {
        let st = state.clone();
        Box::pin(async move { forward_stdio(st, payload).await })
    });
    let url = gateway.register_route(&path, handler).await?;
    let mut active_tasks = HashSet::new();
    active_tasks.insert(task_id.to_string());
    Some(EndpointHandle {
        connector_id: cfg.id.clone(),
        path,
        url,
        fingerprint,
        active_tasks,
        stdio_holder: Some(process),
    })
}

fn allowed_payload(payload: &Value, readonly_only: bool, allowed_tools: &[String]) -> bool {
    let Some(method) = payload.get("method").and_then(Value::as_str) else {
        return false;
    };
    match method {
        "initialize" | "notifications/initialized" | "ping" | "tools/list" => true,
        "tools/call" => {
            if !readonly_only {
                return payload
                    .pointer("/params/name")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty());
            }
            payload
                .pointer("/params/name")
                .and_then(Value::as_str)
                .is_some_and(|name| allowed_tools.iter().any(|t| t == name))
        }
        _ => false,
    }
}

async fn resolve_secret_async(
    service: &Arc<ConnectorsService>,
    cfg: &ConnectorConfig,
) -> Result<Option<SecretString>, String> {
    match cfg.auth_mode {
        ConnectorAuthMode::None => Ok(None),
        ConnectorAuthMode::EnvVar => {
            let var = cfg.token_env_var.trim().to_string();
            if !is_valid_env_var_name(&var) {
                return Ok(None);
            }
            tokio::task::spawn_blocking(move || lookup_env_var(&var))
                .await
                .map_err(|_| "读取系统环境变量失败".to_string())
        }
        ConnectorAuthMode::Keyring => {
            let backend = service.backend.clone();
            let id = cfg.id.clone();
            tokio::task::spawn_blocking(move || backend.load(&id))
                .await
                .map_err(|_| "读取系统凭据库失败".to_string())?
        }
    }
}

async fn forward_http(
    state: HttpRelayState,
    headers: HeaderMap,
    payload: Value,
) -> Result<Response, StatusCode> {
    let service = state.service.upgrade().ok_or(StatusCode::GONE)?;
    let cfg = service
        .runtime_config(&state.connector_id)
        .ok_or(StatusCode::FORBIDDEN)?;
    if cfg.transport != ConnectorTransport::McpHttp
        || !cfg.matches_project(state.project_id.as_deref())
        || service.fingerprint_of(&cfg) != Some(state.fingerprint.clone())
        || !allowed_payload(&payload, state.readonly_only, &state.allowed_tools)
    {
        return Err(StatusCode::FORBIDDEN);
    }

    let secret = resolve_secret_async(&service, &cfg)
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    let bindings=service.bindings(&cfg.id).await?;
    let mut req = service
        .http
        .post(if cfg.id.starts_with("store-"){bindings.expand(&cfg.url)}else{cfg.url.clone()})
        .json(&payload)
        .header("accept", "application/json, text/event-stream");
    if let Some(tok) = secret {
        req = req.bearer_auth(tok.expose());
    }
    for (key,value) in &bindings.headers{req=req.header(key,value);}
    for name in ["mcp-session-id", "mcp-protocol-version"] {
        if let Some(h) = headers.get(name) {
            req = req.header(name, h);
        }
    }
    let mut resp = req.send().await.map_err(|_| StatusCode::BAD_GATEWAY)?;
    let status = resp.status();
    let mut out = HeaderMap::new();
    for name in ["content-type", "mcp-session-id"] {
        if let Some(h) = resp.headers().get(name) {
            out.insert(name, h.clone());
        }
    }
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut buf = Vec::new();
    let mut hard_capped = false;
    while let Some(chunk) = resp.chunk().await.map_err(|_| StatusCode::BAD_GATEWAY)? {
        if buf.len().saturating_add(chunk.len()) > MAX_UPSTREAM_BYTES {
            let room = MAX_UPSTREAM_BYTES.saturating_sub(buf.len());
            buf.extend_from_slice(&chunk[..room]);
            hard_capped = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    let method = payload.get("method").and_then(Value::as_str);
    let body = shape_relay_body(method, status.is_success(), &content_type, &buf, hard_capped);
    Ok((status, out, body).into_response())
}

async fn forward_stdio(
    state: StdioBridgeState,
    payload: Value,
) -> Result<Response, StatusCode> {
    let service = state.service.upgrade().ok_or(StatusCode::GONE)?;
    let cfg = service
        .runtime_config(&state.connector_id)
        .ok_or(StatusCode::FORBIDDEN)?;
    if cfg.transport != ConnectorTransport::McpStdio
        || !cfg.matches_project(state.project_id.as_deref())
        || service.fingerprint_of(&cfg) != Some(state.fingerprint.clone())
        || !allowed_payload(&payload, state.readonly_only, &state.allowed_tools)
    {
        return Err(StatusCode::FORBIDDEN);
    }

    let method = payload.get("method").and_then(Value::as_str).unwrap_or("");
    let id = payload.get("id").cloned();

    let mut guard = state.process.lock().await;
    if let Some(proc) = guard.as_mut()
        && proc.child.try_wait().ok().flatten().is_some()
    {
        *guard = None;
    }

    if method == "notifications/initialized" || (id.is_none() && method.starts_with("notifications/")) {
        if let Some(proc) = guard.as_mut() {
            let _ = write_json_line(&mut proc.stdin, &payload).await;
        }
        return Ok(StatusCode::ACCEPTED.into_response());
    }

    if guard.is_none() {
        let secret = resolve_secret_async(&service, &cfg)
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        let env_pair = build_stdio_env_pair(&cfg, secret.as_ref());
        let bindings=service.bindings(&cfg.id).await?;
        let args=zeroize::Zeroizing::new(if cfg.id.starts_with("store-"){cfg.args.iter().map(|s|bindings.expand(s)).collect()}else{cfg.args.clone()});
        let proc = spawn_stdio_process(
            &cfg.command,
            &args,
            &bindings.env,
            env_pair.as_ref().map(|(k, v)| (k.as_str(), v.as_str())),
        )
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
        *guard = Some(proc);
    }

    let proc = guard.as_mut().ok_or(StatusCode::BAD_GATEWAY)?;
    if method != "initialize" && !proc.initialized {
        let init_id = json!("__dp_auto_init__");
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "devpulse", "version": env!("CARGO_PKG_VERSION") }
            }
        });
        if stdio_roundtrip(proc, &init_req, &init_id, STDIO_CALL_TIMEOUT)
            .await
            .is_err()
        {
            *guard = None;
            return Err(StatusCode::BAD_GATEWAY);
        }
        let _ = write_json_line(
            &mut proc.stdin,
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        )
        .await;
        proc.initialized = true;
    }

    let req_id = id.unwrap_or(Value::Null);
    let mut resp = match stdio_roundtrip(proc, &payload, &req_id, STDIO_CALL_TIMEOUT).await {
        Ok(v) => v,
        Err(_) => {
            *guard = None;
            return Err(StatusCode::BAD_GATEWAY);
        }
    };
    if method == "initialize" && resp.get("result").is_some() {
        proc.initialized = true;
    }
    if method == "tools/list"
        && state.readonly_only
        && let Some(arr) = resp.pointer_mut("/result/tools").and_then(Value::as_array_mut)
    {
        arr.retain(|item| {
            item.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| state.allowed_tools.iter().any(|t| t == n))
        });
    }
    let raw = serde_json::to_vec(&resp).map_err(|_| StatusCode::BAD_GATEWAY)?;
    let shaped = shape_relay_body(Some(method), true, "application/json", &raw, false);
    let mut headers = HeaderMap::new();
    headers.insert("content-type", "application/json".parse().unwrap());
    Ok((StatusCode::OK, headers, shaped).into_response())
}

pub(super) fn build_stdio_env_pair(
    cfg: &ConnectorConfig,
    secret: Option<&SecretString>,
) -> Option<(String, String)> {
    let tok = secret?;
    let var = cfg.token_env_var.trim();
    if !is_valid_env_var_name(var) {
        return None;
    }
    Some((var.to_string(), tok.expose().to_string()))
}

fn resolve_command_path(command: &str) -> std::path::PathBuf {
    let trimmed = command.trim();
    if let Some(found) = crate::env::find_tool_with_extras(&[], &[], Some(trimmed)) {
        return found;
    }
    crate::env::expand_tilde(trimmed)
}

fn spawn_stdio_process(
    command: &str,
    args: &[String],
    extra:&std::collections::BTreeMap<String,String>,
    inject_env: Option<(&str, &str)>,
) -> Result<StdioProcess, String> {
    let bin = resolve_command_path(command);
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args(args)
        .env("PATH", crate::env::tool_path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    crate::env::quiet_tokio(&mut cmd);
    crate::env::isolate_process_group(&mut cmd);
    // 仅在 quiet_tokio 移除全局受保护变量之后，单独向当前连接器子进程注入它自己的凭据变量。
    cmd.envs(extra);
    if let Some((k, v)) = inject_env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("无法启动本地 MCP 命令 `{}`：{e}", command.trim()))?;
    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "无法打开 MCP 子进程标准输入".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "无法打开 MCP 子进程标准输出".to_string())?;
    Ok(StdioProcess {
        child,
        stdin,
        stdout: BufReader::new(stdout),
        initialized: false,
    })
}

async fn write_json_line(stdin: &mut ChildStdin, payload: &Value) -> Result<(), String> {
    let mut line = serde_json::to_string(payload).map_err(|e| format!("编码 MCP 消息失败：{e}"))?;
    line.push('\n');
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|e| format!("写入 MCP 子进程失败：{e}"))?;
    stdin
        .flush()
        .await
        .map_err(|e| format!("刷新 MCP 子进程输入失败：{e}"))?;
    Ok(())
}

async fn stdio_roundtrip(
    proc: &mut StdioProcess,
    payload: &Value,
    expected_id: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    write_json_line(&mut proc.stdin, payload).await?;
    let deadline = tokio::time::Instant::now() + timeout;
    let mut line = String::new();
    loop {
        line.clear();
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("等待本地 MCP 命令响应超时".into());
        }
        let n = tokio::time::timeout(remaining, proc.stdout.read_line(&mut line))
            .await
            .map_err(|_| "等待本地 MCP 命令响应超时".to_string())?
            .map_err(|e| format!("读取本地 MCP 输出失败：{e}"))?;
        if n == 0 {
            return Err("本地 MCP 命令已退出且未返回响应".into());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if val.get("id") == Some(expected_id)
            && (val.get("result").is_some() || val.get("error").is_some())
        {
            return Ok(val);
        }
    }
}

/// 探测 Stdio MCP 命令的 `initialize` 与 `tools/list`。
pub(super) async fn probe_stdio_mcp(
    command: &str,
    args: &[String],
    inject_env: Option<(&str, &str)>,
    timeout: Duration,
) -> Result<ProbeOutput, String> {
    let secret_val = inject_env.map(|(_, v)| v);
    let mut proc = spawn_stdio_process(command, args, &Default::default(), inject_env)
        .map_err(|e| redact_connector_text(&e, secret_val))?;

    let result = async {
        let init_id = json!(1);
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {
                    "name": "devpulse",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        });
        let init_val = stdio_roundtrip(&mut proc, &init_req, &init_id, timeout).await?;
        let init_res = extract_jsonrpc_result(&init_val, "initialize")?;
        let server_name = init_res
            .pointer("/serverInfo/name")
            .and_then(Value::as_str)
            .map(str::to_string);
        let server_version = init_res
            .pointer("/serverInfo/version")
            .and_then(Value::as_str)
            .map(str::to_string);
        let protocol_version = init_res
            .get("protocolVersion")
            .and_then(Value::as_str)
            .map(str::to_string);

        let _ = write_json_line(
            &mut proc.stdin,
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        )
        .await;

        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        let mut req_id = 2i64;
        for _ in 0..5 {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let id_val = json!(req_id);
            req_id += 1;
            let list_req = json!({
                "jsonrpc": "2.0",
                "id": id_val,
                "method": "tools/list",
                "params": params
            });
            let list_val = stdio_roundtrip(&mut proc, &list_req, &id_val, timeout).await?;
            let res = extract_jsonrpc_result(&list_val, "tools/list")?;
            parse_tools_array(res, &mut tools);
            cursor = res
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }
        // P2：按工具名 ASCII 字典序稳定排序
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(ProbeOutput {
            server_name,
            server_version,
            protocol_version,
            tools,
        })
    }
    .await;

    crate::env::kill_process_tree(&mut proc.child).await;
    result.map_err(|e: String| redact_connector_text(&e, secret_val))
}

/// 探测 Streamable HTTP MCP 服务的 `initialize` 与 `tools/list`。
pub(super) async fn probe_http_mcp(
    http: &reqwest::Client,
    url: &str,
    bearer_token: Option<&str>,
    timeout: Duration,
) -> Result<ProbeOutput, String> {
    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {
                "name": "devpulse",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
    });
    let (init_val, session_id) =
        mcp_post(http, url, bearer_token, None, &init_req, timeout).await?;
    let init_result = extract_jsonrpc_result(&init_val, "initialize")?;
    let server_name = init_result
        .pointer("/serverInfo/name")
        .and_then(Value::as_str)
        .map(str::to_string);
    let server_version = init_result
        .pointer("/serverInfo/version")
        .and_then(Value::as_str)
        .map(str::to_string);
    let protocol_version = init_result
        .get("protocolVersion")
        .and_then(Value::as_str)
        .map(str::to_string);

    let notif = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let _ = mcp_post_notification(http, url, bearer_token, session_id.as_deref(), &notif, timeout)
        .await;

    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    let mut req_id = 2i64;
    for _ in 0..5 {
        let params = match &cursor {
            Some(c) => json!({"cursor": c}),
            None => json!({}),
        };
        let list_req = json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "tools/list",
            "params": params
        });
        req_id += 1;
        let (list_val, _) =
            mcp_post(http, url, bearer_token, session_id.as_deref(), &list_req, timeout).await?;
        let res = extract_jsonrpc_result(&list_val, "tools/list")?;
        parse_tools_array(res, &mut tools);
        cursor = res
            .get("nextCursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }

    // P2：按工具名 ASCII 字典序稳定排序
    tools.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(ProbeOutput {
        server_name,
        server_version,
        protocol_version,
        tools,
    })
}

fn parse_tools_array(res: &Value, tools: &mut Vec<ConnectorToolInfo>) {
    if let Some(arr) = res.get("tools").and_then(Value::as_array) {
        for item in arr {
            let Some(name) = item.get("name").and_then(Value::as_str) else {
                continue;
            };
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let annotations = item.get("annotations");
            let (read_only, reason) = classify_tool_readonly(name, &description, annotations);
            tools.push(ConnectorToolInfo {
                name: name.to_string(),
                description,
                read_only,
                reason,
            });
        }
    }
}

async fn mcp_post(
    http: &reqwest::Client,
    url: &str,
    bearer_token: Option<&str>,
    session_id: Option<&str>,
    payload: &Value,
    timeout: Duration,
) -> Result<(Value, Option<String>), String> {
    let mut req = http
        .post(url)
        .timeout(timeout)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(payload);
    if let Some(tok) = bearer_token {
        req = req.bearer_auth(tok);
    }
    if let Some(sid) = session_id {
        req = req.header("Mcp-Session-Id", sid);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("无法连接 MCP 服务：{e}"))?;
    let status = resp.status();
    let sid = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("读取 MCP 响应失败：{e}"))?;
    if !status.is_success() {
        let preview: String = text.trim().chars().take(240).collect();
        return Err(if status.as_u16() == 401 || status.as_u16() == 403 {
            format!("MCP 鉴权失败（HTTP {}）：请检查令牌或环境变量是否正确", status.as_u16())
        } else if preview.is_empty() {
            format!("MCP 返回错误状态 HTTP {}", status.as_u16())
        } else {
            format!("MCP 返回 HTTP {}：{}", status.as_u16(), preview)
        });
    }
    let val = parse_mcp_body(&content_type, &text)?;
    Ok((val, sid))
}

async fn mcp_post_notification(
    http: &reqwest::Client,
    url: &str,
    bearer_token: Option<&str>,
    session_id: Option<&str>,
    payload: &Value,
    timeout: Duration,
) -> Result<(), String> {
    let mut req = http
        .post(url)
        .timeout(timeout)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(payload);
    if let Some(tok) = bearer_token {
        req = req.bearer_auth(tok);
    }
    if let Some(sid) = session_id {
        req = req.header("Mcp-Session-Id", sid);
    }
    let _ = req.send().await;
    Ok(())
}

fn parse_mcp_body(content_type: &str, body: &str) -> Result<Value, String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err("MCP 返回了空响应".into());
    }
    if content_type.contains("text/event-stream")
        || trimmed.starts_with("event:")
        || trimmed.starts_with("data:")
    {
        let mut last_json = None;
        let mut data_buf = Vec::new();
        for line in body.lines() {
            let l = line.trim_end_matches('\r');
            if let Some(rest) = l.strip_prefix("data:") {
                data_buf.push(rest.trim_start());
            } else if l.is_empty() && !data_buf.is_empty() {
                let joined = data_buf.join("\n");
                data_buf.clear();
                if let Ok(v) = serde_json::from_str::<Value>(&joined) {
                    if v.get("result").is_some() || v.get("error").is_some() {
                        return Ok(v);
                    }
                    last_json = Some(v);
                }
            }
        }
        if !data_buf.is_empty() {
            let joined = data_buf.join("\n");
            if let Ok(v) = serde_json::from_str::<Value>(&joined) {
                return Ok(v);
            }
        }
        return last_json.ok_or_else(|| "无法从 MCP SSE 响应中解析 JSON-RPC 消息".into());
    }
    serde_json::from_str::<Value>(trimmed).map_err(|e| format!("MCP 响应不是合法 JSON：{e}"))
}

fn extract_jsonrpc_result<'a>(val: &'a Value, method: &str) -> Result<&'a Value, String> {
    if let Some(err) = val.get("error") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("未知错误");
        return Err(format!("MCP {method} 返回错误（{code}）：{msg}"));
    }
    val.get("result")
        .ok_or_else(|| format!("MCP {method} 响应缺少 result 字段"))
}
