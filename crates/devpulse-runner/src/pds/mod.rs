//! PDS 可选只读 MCP 数据源插件（v2-rust）。
//!
//! 设计定位与边界：
//! - PDS 在 v2 中降级为可选 MCP 数据源插件，**绝不参与登录鉴权**。
//! - 默认关闭（并非所有人和项目都有 PDS）；开启后仅需配置：PDS 地址、环境变量名、启用项目列表。
//! - **按项目隔离注入**：仅对已勾选项目在 `thread/start` / `thread/resume` 时通过 `config.mcp_servers.pds`
//!   与 `developerInstructions` 注入；未启用项目与临时会话完全不注入 MCP，对无 PDS 团队/项目零影响。
//! - **只读优先**：参考旧版 `contracts/pds-api.md` 只读接口边界（项目运行版本、项目成员、错误日志快照），
//!   自动按 MCP `annotations` 与工具命名过滤写/发布/鉴权工具，仅将只读工具放行到 `enabled_tools`。
//! - **环境变量凭据**：统一通过操作系统环境变量提供令牌（默认 `DEVPULSE_PDS_MCP_TOKEN`），绝不落 SQLite，
//!   不写入磁盘文件，不出现在命令行参数或 JSON-RPC 报文明文中。

pub(crate) mod relay;
pub mod secrets;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use devpulse_core::{Store, ids};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use self::secrets::{
    DEFAULT_TOKEN_ENV_VAR, SecretString, is_valid_env_var_name, lookup_env_var, redact_text,
};

pub(crate) const META_PDS_MCP_CONFIG: &str = "pds_mcp_config";
const PDS_SERVER_NAME: &str = "pds";

/// 从 PDS MCP 服务端发现的工具条目。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PdsToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub read_only: bool,
    #[serde(default)]
    pub reason: String,
}

/// 参考旧版 `contracts/pds-api.md` 的只读能力映射说明。
#[derive(Debug, Clone, Serialize)]
pub struct PdsReadonlyRef {
    pub scope: &'static str,
    pub legacy_endpoint: &'static str,
    pub summary: &'static str,
}

pub const READONLY_CONTRACT_REFS: &[PdsReadonlyRef] = &[
    PdsReadonlyRef {
        scope: "项目与运行版本",
        legacy_endpoint: "GET /api/v1/internal/projects/runtime-summary",
        summary: "只读查询项目列表及 test / gray / prod 部署版本、提交与健康状态",
    },
    PdsReadonlyRef {
        scope: "项目活跃成员",
        legacy_endpoint: "GET /api/v1/internal/projects/{id}/members",
        summary: "只读查询项目活跃个人成员（仅基础标识，不含密码哈希或 Token）",
    },
    PdsReadonlyRef {
        scope: "错误日志快照",
        legacy_endpoint: "POST /api/v1/internal/projects/{project_id}/recent-errors",
        summary: "只读查询脱敏历史错误日志快照（不触发诊断链、不写入审计记录）",
    },
];

/// 存于本地 SQLite `meta` 表的非敏感配置（绝不包含令牌，不进入同步日志）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdsMcpConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub url: String,
    #[serde(default = "default_token_env_var")]
    pub token_env_var: String,
    /// 允许注入 PDS MCP 的本机项目 ID 列表；未在列表中的项目与临时会话一律不注入。
    #[serde(default)]
    pub enabled_project_ids: Vec<String>,
    #[serde(default)]
    pub discovered_tools: Vec<PdsToolInfo>,
    #[serde(default)]
    pub last_checked_at: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
}

fn default_token_env_var() -> String {
    DEFAULT_TOKEN_ENV_VAR.to_string()
}

impl Default for PdsMcpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: String::new(),
            token_env_var: default_token_env_var(),
            enabled_project_ids: Vec::new(),
            discovered_tools: Vec::new(),
            last_checked_at: None,
            last_error: None,
        }
    }
}

impl PdsMcpConfig {
    pub fn normalized_env_var(&self) -> String {
        let s = self.token_env_var.trim();
        if is_valid_env_var_name(s) {
            s.to_string()
        } else {
            DEFAULT_TOKEN_ENV_VAR.to_string()
        }
    }

    pub fn is_project_enabled(&self, project_id: Option<&str>) -> bool {
        if !self.enabled || self.url.trim().is_empty() {
            return false;
        }
        let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        self.enabled_project_ids.iter().any(|id| id == pid)
    }
}

/// 返回给桌面 UI 的安全配置视图（绝不回传令牌明文）。
#[derive(Debug, Clone, Serialize)]
pub struct PdsMcpConfigView {
    pub enabled: bool,
    pub url: String,
    pub token_env_var: String,
    pub env_var_present: bool,
    pub windows_env_settings_supported: bool,
    pub enabled_project_ids: Vec<String>,
    pub discovered_tools: Vec<PdsToolInfo>,
    pub last_checked_at: Option<i64>,
    pub last_error: Option<String>,
    pub readonly_contract_refs: &'static [PdsReadonlyRef],
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct SavePdsMcpConfig {
    pub enabled: Option<bool>,
    pub url: Option<String>,
    pub token_env_var: Option<String>,
    pub enabled_project_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PdsTestResult {
    pub ok: bool,
    pub message: String,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub protocol_version: Option<String>,
    pub latency_ms: u64,
    pub tools: Vec<PdsToolInfo>,
    pub readonly_count: usize,
    pub filtered_write_count: usize,
}

/// 单个项目线程的 PDS MCP 注入规格（传给 `thread/start` / `thread/resume` 的 `config` 与 `developerInstructions`）。
pub struct PdsThreadInjection {
    upstream: String,
    tools: Vec<String>,
    /// 附加到 `developerInstructions` 的只读优先指引。
    pub developer_instructions: String,
    /// 当前项目生效的 MCP 配置指纹，用于识别变更后重新 `thread/resume`。
    pub fingerprint: String,
    /// 仅由 Runner 读取，不传给子进程。
    env: String,
}

pub struct PdsMcpService {
    store: Arc<Mutex<Store>>,
    http: reqwest::Client,
    gateway: Arc<crate::mcp_loopback::LoopbackMcpGateway>,
    owns_gateway: bool,
    relays: tokio::sync::Mutex<std::collections::HashMap<String, relay::Relay>>,
}

impl PdsMcpService {
    pub fn new(store: Arc<Mutex<Store>>) -> Self {
        Self::with_gateway_inner(
            store,
            crate::mcp_loopback::LoopbackMcpGateway::new_ephemeral(),
            true,
        )
    }

    pub fn with_gateway(
        store: Arc<Mutex<Store>>,
        gateway: Arc<crate::mcp_loopback::LoopbackMcpGateway>,
    ) -> Self {
        Self::with_gateway_inner(store, gateway, false)
    }

    fn with_gateway_inner(
        store: Arc<Mutex<Store>>,
        gateway: Arc<crate::mcp_loopback::LoopbackMcpGateway>,
        owns_gateway: bool,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("DevPulse/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("reqwest client");
        let service = Self {
            store,
            http,
            gateway,
            owns_gateway,
            relays: Default::default(),
        };
        crate::env::protect_token(service.load_config().normalized_env_var());
        service
    }

    fn lock_store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn load_config(&self) -> PdsMcpConfig {
        self.lock_store()
            .meta_get(META_PDS_MCP_CONFIG)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<PdsMcpConfig>(&raw).ok())
            .unwrap_or_default()
    }

    fn store_config(&self, cfg: &PdsMcpConfig) -> Result<(), String> {
        let raw = serde_json::to_string(cfg).map_err(|e| format!("编码 PDS MCP 配置失败：{e}"))?;
        self.lock_store()
            .meta_set(META_PDS_MCP_CONFIG, Some(&raw))
            .map_err(|e| format!("保存 PDS MCP 配置失败：{e}"))
    }

    pub fn config_view(&self) -> PdsMcpConfigView {
        let cfg = self.load_config();
        self.build_view(&cfg)
    }

    fn build_view(&self, cfg: &PdsMcpConfig) -> PdsMcpConfigView {
        let env_var = cfg.normalized_env_var();
        let env_var_present = lookup_env_var(&env_var).is_some();
        PdsMcpConfigView {
            enabled: cfg.enabled,
            url: cfg.url.clone(),
            token_env_var: env_var,
            env_var_present,
            windows_env_settings_supported: cfg!(windows),
            enabled_project_ids: cfg.enabled_project_ids.clone(),
            discovered_tools: cfg.discovered_tools.clone(),
            last_checked_at: cfg.last_checked_at,
            last_error: cfg.last_error.clone(),
            readonly_contract_refs: READONLY_CONTRACT_REFS,
        }
    }

    pub fn save_config(&self, req: SavePdsMcpConfig) -> Result<PdsMcpConfigView, String> {
        let mut cfg = self.load_config();

        if let Some(enabled) = req.enabled {
            cfg.enabled = enabled;
        }
        if let Some(url) = req.url {
            let trimmed = url.trim();
            if trimmed.is_empty() {
                cfg.url.clear();
                cfg.discovered_tools.clear();
                cfg.last_checked_at = None;
                cfg.last_error = None;
            } else {
                let clean = sanitize_mcp_url(trimmed)?;
                if clean != cfg.url {
                    cfg.discovered_tools.clear();
                    cfg.last_checked_at = None;
                    cfg.last_error = None;
                }
                cfg.url = clean;
            }
        }
        if let Some(var) = req.token_env_var {
            let trimmed = var.trim();
            let next = if trimmed.is_empty() {
                DEFAULT_TOKEN_ENV_VAR
            } else {
                trimmed
            };
            if !is_valid_env_var_name(next) {
                return Err("环境变量名不合法：需以字母或下划线开头，仅含字母、数字与下划线（如 DEVPULSE_PDS_MCP_TOKEN）".into());
            }
            if next != cfg.normalized_env_var() {
                cfg.discovered_tools.clear();
                cfg.last_checked_at = None;
                cfg.last_error = None;
            }
            cfg.token_env_var = next.to_string();
        }
        if let Some(ids) = req.enabled_project_ids {
            let mut seen = HashSet::new();
            cfg.enabled_project_ids = ids
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && seen.insert(s.clone()))
                .collect();
        }

        if cfg.enabled && cfg.url.trim().is_empty() {
            return Err("开启 PDS 前请填写有效的 PDS MCP 地址（http:// 或 https://）".into());
        }

        crate::env::protect_token(cfg.normalized_env_var());
        self.store_config(&cfg)?;
        Ok(self.build_view(&cfg))
    }

    fn merge_probe(&self, probe: &PdsMcpConfig) -> Result<(), String> {
        let mut db = self.lock_store();
        let Some(raw) = db.meta_get(META_PDS_MCP_CONFIG).map_err(|e| e.to_string())? else { return Ok(()) };
        let mut current: PdsMcpConfig = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        if current.url != probe.url || current.normalized_env_var() != probe.normalized_env_var() {
            return Ok(());
        }
        current.discovered_tools.clone_from(&probe.discovered_tools);
        current.last_checked_at = probe.last_checked_at;
        current.last_error.clone_from(&probe.last_error);
        db.meta_set(META_PDS_MCP_CONFIG, Some(&serde_json::to_string(&current).map_err(|e| e.to_string())?))
            .map_err(|e| e.to_string())
    }

    /// 按项目生成线程级 MCP 注入规格；总开关关闭、地址为空、临时会话或项目未启用时返回 `None`（零注入）。
    pub fn prepare_for_project(&self, project_id: Option<&str>) -> Option<PdsThreadInjection> {
        let cfg = self.load_config();
        if !cfg.is_project_enabled(project_id) {
            return None;
        }
        let env_var = cfg.normalized_env_var();
        let tools = resolve_readonly_tools(&cfg)?;
        if cfg.last_error.is_some() || tools.is_empty() {
            return None;
        }
        let mut h = Sha256::new();
        h.update(cfg.url.as_bytes());
        h.update(b"\0");
        h.update(env_var.as_bytes());
        for tool in &tools {
            h.update(b"\x1f");
            h.update(tool.as_bytes());
        }
        let fingerprint = hex::encode(h.finalize());
        let developer_instructions = build_developer_instructions(Some(&tools), &cfg.discovered_tools);
        Some(PdsThreadInjection { upstream: cfg.url, tools, developer_instructions, fingerprint, env: env_var })
    }

    /// 供 `Engine::instructions_for()` 使用；未启用项目返回 `None`。
    pub fn developer_instructions_for(&self, project_id: Option<&str>) -> Option<String> {
        self.prepare_for_project(project_id)
            .map(|i| i.developer_instructions)
    }

    /// 测试连接 PDS MCP 服务并发现其工具列表（只读分类并缓存到本地 meta）。
    pub async fn test_connection(&self) -> Result<PdsTestResult, String> {
        let cfg = self.load_config();
        self.probe_and_cache(cfg, Duration::from_secs(12)).await
    }

    /// 首次向已启用项目派活前快速探测一次工具列表，以便精确过滤写工具（失败不阻断派活）。
    pub async fn discover_best_effort(&self, project_id: Option<&str>) {
        let cfg = self.load_config();
        if !cfg.is_project_enabled(project_id) || !cfg.discovered_tools.is_empty() {
            return;
        }
        let _ = self.probe_and_cache(cfg, Duration::from_secs(4)).await;
    }

    async fn probe_and_cache(
        &self,
        mut cfg: PdsMcpConfig,
        timeout: Duration,
    ) -> Result<PdsTestResult, String> {
        if cfg.url.trim().is_empty() {
            return Err("请先填写 PDS MCP 地址".into());
        }
        let env_var = cfg.normalized_env_var();
        let token = lookup_env_var(&env_var);
        let token_ref = token.as_ref().map(SecretString::expose);
        let started = Instant::now();

        match probe_mcp_endpoint(&self.http, &cfg.url, token_ref, timeout).await {
            Ok(probe) => {
                let latency_ms = started.elapsed().as_millis() as u64;
                let readonly_count = probe.tools.iter().filter(|t| t.read_only).count();
                let filtered_write_count = probe.tools.len().saturating_sub(readonly_count);
                cfg.discovered_tools = probe.tools.clone();
                cfg.last_checked_at = Some(ids::now_ms());
                cfg.last_error = None;
                self.merge_probe(&cfg)?;
                let msg = if probe.tools.is_empty() {
                    "连接成功，服务端未返回任何工具".to_string()
                } else if filtered_write_count > 0 {
                    format!(
                        "连接成功：发现 {} 个工具（{} 个只读可用，{} 个非只读已自动过滤）",
                        probe.tools.len(),
                        readonly_count,
                        filtered_write_count
                    )
                } else {
                    format!(
                        "连接成功：发现 {} 个只读工具",
                        readonly_count
                    )
                };
                Ok(PdsTestResult {
                    ok: true,
                    message: msg,
                    server_name: probe.server_name,
                    server_version: probe.server_version,
                    protocol_version: probe.protocol_version,
                    latency_ms,
                    tools: probe.tools,
                    readonly_count,
                    filtered_write_count,
                })
            }
            Err(raw_err) => {
                let clean_err = redact_text(&raw_err, token_ref);
                cfg.last_checked_at = Some(ids::now_ms());
                cfg.discovered_tools.clear();
                cfg.last_error = Some(clean_err.clone());
                self.merge_probe(&cfg)?;
                Ok(PdsTestResult {
                    ok: false,
                    message: clean_err,
                    server_name: None,
                    server_version: None,
                    protocol_version: None,
                    latency_ms: started.elapsed().as_millis() as u64,
                    tools: Vec::new(),
                    readonly_count: 0,
                    filtered_write_count: 0,
                })
            }
        }
    }

    pub fn open_env_settings() -> Result<String, String> {
        secrets::open_system_env_settings()
    }
}

struct ProbeOutput {
    server_name: Option<String>,
    server_version: Option<String>,
    protocol_version: Option<String>,
    tools: Vec<PdsToolInfo>,
}

async fn probe_mcp_endpoint(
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
    let _ = mcp_post_notification(http, url, bearer_token, session_id.as_deref(), &notif, timeout).await;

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
                tools.push(PdsToolInfo {
                    name: name.to_string(),
                    description,
                    read_only,
                    reason,
                });
            }
        }
        cursor = res
            .get("nextCursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }

    // P2：按工具名 ASCII 字典序稳定排序，保护下游工具表与提示词前缀缓存
    tools.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(ProbeOutput {
        server_name,
        server_version,
        protocol_version,
        tools,
    })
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
        .map_err(|e| format!("无法连接 PDS MCP 服务：{e}"))?;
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
        .map_err(|e| format!("读取 PDS MCP 响应失败：{e}"))?;
    if !status.is_success() {
        let preview: String = text.trim().chars().take(240).collect();
        return Err(if status.as_u16() == 401 || status.as_u16() == 403 {
            format!("PDS MCP 鉴权失败（HTTP {}）：请检查环境变量令牌是否正确", status.as_u16())
        } else if preview.is_empty() {
            format!("PDS MCP 返回错误状态 HTTP {}", status.as_u16())
        } else {
            format!("PDS MCP 返回 HTTP {}：{}", status.as_u16(), preview)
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

/// 同时兼容标准 JSON 响应与 Streamable HTTP SSE（`text/event-stream`）响应。
fn parse_mcp_body(content_type: &str, body: &str) -> Result<Value, String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err("PDS MCP 返回了空响应".into());
    }
    if content_type.contains("text/event-stream") || trimmed.starts_with("event:") || trimmed.starts_with("data:") {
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
        return last_json.ok_or_else(|| "无法从 PDS MCP SSE 响应中解析 JSON-RPC 消息".into());
    }
    serde_json::from_str::<Value>(trimmed).map_err(|e| format!("PDS MCP 响应不是合法 JSON：{e}"))
}

fn extract_jsonrpc_result<'a>(val: &'a Value, method: &str) -> Result<&'a Value, String> {
    if let Some(err) = val.get("error") {
        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let msg = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("未知错误");
        return Err(format!("PDS MCP {method} 返回错误（{code}）：{msg}"));
    }
    val.get("result")
        .ok_or_else(|| format!("PDS MCP {method} 响应缺少 result 字段"))
}

/// 根据 MCP annotations 与工具命名判断是否为只读工具。
pub fn classify_tool_readonly(
    name: &str,
    description: &str,
    annotations: Option<&Value>,
) -> (bool, String) {
    if let Some(ann) = annotations {
        if ann.get("destructiveHint").and_then(Value::as_bool) == Some(true) {
            return (false, "声明 destructiveHint=true".into());
        }
        if ann.get("readOnlyHint").and_then(Value::as_bool) == Some(false) {
            return (false, "声明 readOnlyHint=false".into());
        }
    }

    let lower = name.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();

    const WRITE_WORDS: &[&str] = &[
        "create", "add", "new", "insert", "update", "edit", "modify", "mutate", "patch", "put",
        "set", "write", "save", "delete", "del", "remove", "rm", "drop", "truncate", "purge",
        "clear", "reset", "revoke", "disable", "enable", "grant", "approve", "reject", "deploy",
        "release", "rollback", "restart", "stop", "start", "kill", "exec", "execute", "run",
        "trigger", "invoke", "apply", "publish", "sync", "migrate", "login", "auth", "verify",
    ];
    for w in WRITE_WORDS {
        if tokens.contains(w) {
            return (false, format!("工具名含写/敏感动词 `{w}`"));
        }
    }

    if annotations.and_then(|ann| ann.get("readOnlyHint")).and_then(Value::as_bool) == Some(true) {
        return (true, "声明 readOnlyHint=true".into());
    }
    const READ_WORDS: &[&str] = &[
        "get", "list", "read", "query", "search", "find", "fetch", "lookup", "describe", "inspect",
        "check", "view", "show", "count", "stats", "summary", "status", "health", "log", "logs",
        "error", "errors", "member", "members", "project", "projects", "runtime", "env",
        "environments", "version", "versions", "history", "snapshot", "snapshots", "readonly",
    ];
    if tokens.iter().any(|t| READ_WORDS.contains(t)) {
        return (true, "只读查询工具".into());
    }

    let desc_lower = description.to_ascii_lowercase();
    if desc_lower.contains("read-only") || desc_lower.contains("readonly") || description.contains("只读") {
        return (true, "描述标明只读".into());
    }

    (false, "未声明只读属性，默认按只读优先策略过滤".into())
}

fn resolve_readonly_tools(cfg: &PdsMcpConfig) -> Option<Vec<String>> {
    if cfg.discovered_tools.is_empty() {
        return None;
    }
    let mut ro: Vec<String> = cfg
        .discovered_tools
        .iter()
        .filter(|t| t.read_only)
        .map(|t| t.name.clone())
        .collect();
    // P2：严格按工具名 ASCII 字典序排序去重，确保指纹、developer_instructions 与 enabled_tools 跨任务确定性一致
    ro.sort();
    ro.dedup();
    Some(ro)
}

fn build_developer_instructions(
    enabled_tools: Option<&[String]>,
    discovered: &[PdsToolInfo],
) -> String {
    let mut lines = vec![
        format!("## 可选外部数据源：PDS MCP（服务名：`{PDS_SERVER_NAME}`）"),
        "- PDS 仅作为本项目的可选只读数据源插件，不参与任何登录或鉴权流程。".to_string(),
        "- 需要核对项目各环境运行版本、项目活跃成员或脱敏历史错误日志快照时，仅在任务确实需要时按需调用只读工具取证（禁止无条件预取日志）。".to_string(),
        "- **环境对齐与禁默认生产**：查询错误日志必须显式指定目标环境并严格与提单/胶囊环境对齐（如 `test` 单据只查 `test`，严禁默认查 `prod` 生产环境）；未指明环境时先向提单人澄清，不可借生产日志补位。".to_string(),
        "- **只读优先约束**：严禁通过 PDS 执行任何写入、变更、发布、重启或鉴权类操作；仅使用只读查询工具。".to_string(),
    ];
    if let Some(tools) = enabled_tools {
        if !tools.is_empty() {
            let listed: Vec<String> = tools.iter().take(16).map(|t| format!("`{t}`")).collect();
            let more = if tools.len() > 16 {
                format!(" 等 {} 个", tools.len())
            } else {
                String::new()
            };
            lines.push(format!("- 当前已放行的只读工具：{}{more}。", listed.join("、")));
        } else if !discovered.is_empty() {
            lines.push("- 注意：探测结果中暂无只读工具，请直接基于本地代码与文档推进任务。".to_string());
        }
    }
    lines.push("- 若 PDS MCP 不可达、鉴权失败或无相关数据，请直接基于本地仓库代码与 `docs/` 继续完成任务，不要因此阻塞。".to_string());
    lines.join("\n")
}

pub fn sanitize_mcp_url(raw: &str) -> Result<String, String> {
    let mut parsed = url::Url::parse(raw.trim())
        .map_err(|_| "PDS MCP 地址格式不正确，请输入完整的 http:// 或 https:// URL".to_string())?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return Err("PDS MCP 地址仅支持 http:// 或 https:// 协议".into()),
    }
    if parsed.host_str().is_none() {
        return Err("PDS MCP 地址缺少主机名".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
    }
    Ok(parsed.to_string().trim_end_matches('/').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn default_off_and_unselected_projects_get_zero_injection() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let svc = PdsMcpService::new(store);

        // 默认关闭
        assert!(svc.prepare_for_project(Some("proj-a")).is_none());
        assert!(svc.prepare_for_project(None).is_none());


        // 开启并仅选择 proj-a
        svc.save_config(SavePdsMcpConfig {
            enabled: Some(true),
            url: Some("https://user:pass@pds.internal/mcp/".into()),
            token_env_var: Some("DEVPULSE_PDS_MCP_TOKEN".into()),
            enabled_project_ids: Some(vec!["proj-a".into()]),
        })
        .unwrap();

        assert_eq!(svc.load_config().url, "https://pds.internal/mcp");
        // 未启用项目与临时会话一律不注入
        assert!(svc.prepare_for_project(Some("proj-b")).is_none());
        assert!(svc.prepare_for_project(None).is_none());
        assert!(svc.developer_instructions_for(Some("proj-b")).is_none());

        assert!(svc.prepare_for_project(Some("proj-a")).is_none());
        let mut stale = svc.load_config();
        stale.last_checked_at = Some(123);
        svc.save_config(SavePdsMcpConfig { enabled_project_ids: Some(vec!["proj-c".into()]), ..Default::default() }).unwrap();
        svc.merge_probe(&stale).unwrap();
        assert_eq!(svc.load_config().enabled_project_ids, vec!["proj-c"]);
        svc.save_config(SavePdsMcpConfig { url: Some("https://other/mcp".into()), ..Default::default() }).unwrap();
        svc.merge_probe(&stale).unwrap();
        assert_eq!(svc.load_config().last_checked_at, None);

        // 关回总开关后全部不注入
        svc.save_config(SavePdsMcpConfig {
            enabled: Some(false),
            ..Default::default()
        })
        .unwrap();
        assert!(svc.prepare_for_project(Some("proj-a")).is_none());
    }

    #[test]
    fn readonly_classification_filters_writes_and_auth() {
        assert!(classify_tool_readonly("pds_list_projects", "", None).0);
        assert!(classify_tool_readonly("pds_project_members", "", None).0);
        assert!(classify_tool_readonly("pds_error_logs", "", None).0);
        assert!(classify_tool_readonly("query_recent_errors", "", None).0);
        assert!(classify_tool_readonly("get_runtime_summary", "", None).0);

        assert!(!classify_tool_readonly("pds_deploy_service", "", None).0);
        assert!(!classify_tool_readonly("delete_project", "", None).0);
        assert!(!classify_tool_readonly("verify_token", "", None).0);
        assert!(!classify_tool_readonly("pds_custom_action", "", None).0);

        let ro_ann = json!({"readOnlyHint": true, "destructiveHint": false});
        assert!(classify_tool_readonly("custom_pds_op", "", Some(&ro_ann)).0);
        assert!(!classify_tool_readonly("pds_delete_project", "", Some(&ro_ann)).0);
        let rw_ann = json!({"readOnlyHint": false});
        assert!(!classify_tool_readonly("list_projects", "", Some(&rw_ann)).0);
        let dest_ann = json!({"readOnlyHint": true, "destructiveHint": true});
        assert!(!classify_tool_readonly("list_projects", "", Some(&dest_ann)).0);
    }

    // HTTP/1.1 可能分包。完整读完请求，并明确告诉客户端每条连接只处理一次请求。
    async fn read_test_request(sock: &mut tokio::net::TcpStream) -> String {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = sock.read(&mut chunk).await.unwrap();
            if n == 0 { return String::new(); }
            buf.extend_from_slice(&chunk[..n]);
            assert!(buf.len() < 1024 * 1024);
            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&buf[..end]);
                let len = headers.lines().filter_map(|s| s.split_once(':'))
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                    .map(|(_, v)| v.trim().parse::<usize>().unwrap()).unwrap_or(0);
                if buf.len() >= end + 4 + len { return String::from_utf8(buf).unwrap(); }
            }
        }
    }

    #[tokio::test]
    async fn probe_and_relay_keep_token_in_runner_and_recheck_permissions() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let env_name = "DEVPULSE_PDS_TEST_TOKEN_UNIQUE";
        let expected_tok = "pds_live_probe_tok_556677";
        // SAFETY: 测试独占唯一环境变量名
        unsafe { std::env::set_var(env_name, expected_tok) };

        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let req = read_test_request(&mut sock).await;
                if req.is_empty() { continue; }
                let authed = req.contains(&format!("authorization: Bearer {expected_tok}"))
                    || req.contains(&format!("Authorization: Bearer {expected_tok}"));
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                if !authed {
                    let resp = "HTTP/1.1 401 Unauthorized\r\nConnection: close\r\nContent-Length: 12\r\n\r\nunauthorized";
                    let _ = sock.write_all(resp.as_bytes()).await;
                    continue;
                }
                if body.contains("\"initialize\"") {
                    let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-03-26\",\"serverInfo\":{\"name\":\"pds-mcp\",\"version\":\"2.1.0\"},\"capabilities\":{\"tools\":{}}}}\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: sess-1\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                        sse.len(),
                        sse
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if body.contains("\"notifications/initialized\"") {
                    let resp = "HTTP/1.1 202 Accepted\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if body.contains("\"tools/list\"") {
                    let json_body = json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "result": {
                            "tools": [
                                {"name": "pds_list_projects", "description": "Read projects & env versions", "annotations": {"readOnlyHint": true}},
                                {"name": "pds_list_members", "description": "Read active project members"},
                                {"name": "pds_recent_errors", "description": "Read sanitized error logs"},
                                {"name": "pds_trigger_deploy", "description": "Trigger deployment", "annotations": {"destructiveHint": true}}
                            ]
                        }
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
                        json_body.len(),
                        json_body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                }
            }
        });

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let svc = Arc::new(PdsMcpService::new(store.clone()));
        svc.save_config(SavePdsMcpConfig {
            enabled: Some(true),
            url: Some(format!("http://{addr}/mcp")),
            token_env_var: Some(env_name.into()),
            enabled_project_ids: Some(vec!["proj-1".into()]),
        })
        .unwrap();

        let res = svc.test_connection().await.unwrap();
        assert!(res.ok, "unexpected failure: {}", res.message);
        assert_eq!(res.readonly_count, 3);
        assert_eq!(res.filtered_write_count, 1);

        let inj = svc.prepare_for_project(Some("proj-1")).expect("proj-1 injection");
        let config = svc.thread_config("proj-1", &inj).await.unwrap();
        assert!(!config.to_string().contains(expected_tok));
        assert!(!config.to_string().contains(env_name));
        let entry = &config["mcp_servers"]["pds"];
        assert_eq!(entry["enabled_tools"], json!(["pds_list_members", "pds_list_projects", "pds_recent_errors"]));
        let endpoint = entry["url"].as_str().unwrap();
        let list = || svc.http.post(endpoint).json(&json!({"method":"tools/list"})).send();
        let denied = svc
            .http
            .post(endpoint)
            .json(&json!({"method":"tools/call","params":{"name":"pds_trigger_deploy"}}))
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), 403);
        assert_eq!(list().await.unwrap().status(), 200);
        svc.save_config(SavePdsMcpConfig { enabled: Some(false), ..Default::default() }).unwrap();
        assert_eq!(list().await.unwrap().status(), 403);

        // SQLite meta 不含令牌明文
        let meta_raw = store.lock().unwrap().meta_get(META_PDS_MCP_CONFIG).unwrap().unwrap();
        assert!(!meta_raw.contains(expected_tok));

        // 未启用项目仍不注入
        assert!(svc.prepare_for_project(Some("proj-2")).is_none());

        server.abort();
        unsafe { std::env::remove_var(env_name) };
    }

    #[tokio::test]
    async fn relay_limits_tool_results_and_keeps_errors() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let env_name = "DEVPULSE_PDS_LIMIT_TOKEN_UNIQUE";
        let expected_tok = "pds_live_limit_tok_889900";
        unsafe { std::env::set_var(env_name, expected_tok) };

        let server = tokio::spawn(async move {
            for _ in 0..6 {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let req = read_test_request(&mut sock).await;
                if req.is_empty() { continue; }
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                let authed = req.contains(&format!("authorization: Bearer {expected_tok}"))
                    || req.contains(&format!("Authorization: Bearer {expected_tok}"));
                if !authed {
                    let resp = "HTTP/1.1 401 Unauthorized\r\nConnection: close\r\nContent-Length: 12\r\n\r\nunauthorized";
                    let _ = sock.write_all(resp.as_bytes()).await;
                    continue;
                }
                let (ctype, payload) = if body.contains("\"initialize\"") {
                    (
                        "text/event-stream",
                        "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-03-26\",\"serverInfo\":{\"name\":\"pds-mcp\",\"version\":\"2.1.0\"},\"capabilities\":{\"tools\":{}}}}\n\n".into(),
                    )
                } else if body.contains("\"notifications/initialized\"") {
                    let resp = "HTTP/1.1 202 Accepted\r\nConnection: close\r\nContent-Length: 0\r\n\r\n";
                    let _ = sock.write_all(resp.as_bytes()).await;
                    continue;
                } else if body.contains("\"tools/list\"") {
                    (
                        "application/json",
                        json!({
                            "jsonrpc": "2.0",
                            "id": 2,
                            "result": { "tools": [
                                {"name": "pds_list_projects", "description": "Read projects", "annotations": {"readOnlyHint": true}}
                            ]}
                        })
                        .to_string(),
                    )
                } else if body.contains("\"mode\":\"error\"") {
                    (
                        "application/json",
                        json!({
                            "jsonrpc": "2.0",
                            "id": 3,
                            "error": { "code": -32000, "message": "E".repeat(12_000) }
                        })
                        .to_string(),
                    )
                } else {
                    let rows: Vec<_> = (0..400).map(|i| json!({"i": i, "log": "z".repeat(80)})).collect();
                    (
                        "application/json",
                        json!({
                            "jsonrpc": "2.0",
                            "id": 4,
                            "result": {
                                "content": [{ "type": "text", "text": serde_json::to_string(&rows).unwrap() }],
                                "isError": false
                            }
                        })
                        .to_string(),
                    )
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let svc = Arc::new(PdsMcpService::new(store));
        svc.save_config(SavePdsMcpConfig {
            enabled: Some(true),
            url: Some(format!("http://{addr}/mcp")),
            token_env_var: Some(env_name.into()),
            enabled_project_ids: Some(vec!["proj-1".into()]),
        })
        .unwrap();
        assert!(svc.test_connection().await.unwrap().ok);
        let inj = svc.prepare_for_project(Some("proj-1")).unwrap();
        let endpoint = svc.thread_config("proj-1", &inj).await.unwrap()["mcp_servers"]["pds"]["url"]
            .as_str()
            .unwrap()
            .to_string();

        let big = svc
            .http
            .post(&endpoint)
            .json(&json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"pds_list_projects","arguments":{}}}))
            .send()
            .await
            .unwrap();
        assert!(big.status().is_success());
        let v: Value = big.json().await.unwrap();
        let inner: Value = serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(inner["total"], 400);
        assert!(inner["returned"].as_u64().unwrap() < 400);
        assert!(inner["hint"].as_str().unwrap().contains("缩小查询范围"));
        assert!(
            crate::knowledge::estimate_tokens(v["result"]["content"][0]["text"].as_str().unwrap())
                <= relay::CONNECTOR_RESULT_MAX_TOKENS
        );

        let err = svc
            .http
            .post(&endpoint)
            .json(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"pds_list_projects","arguments":{"mode":"error"}}}))
            .send()
            .await
            .unwrap();
        let ev: Value = err.json().await.unwrap();
        assert_eq!(ev["error"]["message"].as_str().unwrap().len(), 12_000);

        server.abort();
        unsafe { std::env::remove_var(env_name) };
    }

    #[tokio::test]
    async fn pds_tools_are_sorted_and_relay_uses_deterministic_url_with_task_header() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let svc = Arc::new(PdsMcpService::new(store));
        let cfg = PdsMcpConfig {
            enabled: true,
            url: "https://pds.internal/mcp".into(),
            token_env_var: "DEVPULSE_PDS_MCP_TOKEN".into(),
            enabled_project_ids: vec!["proj-1".into()],
            discovered_tools: vec![
                PdsToolInfo { name: "pds_runtime_summary".into(), description: String::new(), read_only: true, reason: String::new() },
                PdsToolInfo { name: "pds_error_logs".into(), description: String::new(), read_only: true, reason: String::new() },
                PdsToolInfo { name: "pds_list_projects".into(), description: String::new(), read_only: true, reason: String::new() },
                PdsToolInfo { name: "pds_deploy".into(), description: String::new(), read_only: false, reason: String::new() },
            ],
            last_checked_at: Some(123),
            last_error: None,
        };
        svc.store_config(&cfg).unwrap();

        let inj = svc.prepare_for_project(Some("proj-1")).unwrap();
        assert_eq!(inj.tools, vec!["pds_error_logs", "pds_list_projects", "pds_runtime_summary"]);
        assert!(
            inj.developer_instructions.find("`pds_error_logs`").unwrap()
                < inj.developer_instructions.find("`pds_list_projects`").unwrap()
        );
        assert!(
            inj.developer_instructions.find("`pds_list_projects`").unwrap()
                < inj.developer_instructions.find("`pds_runtime_summary`").unwrap()
        );

        let c1 = svc.thread_config_for_task("task-1", "proj-1", Some("test"), &inj).await.unwrap();
        let c2 = svc.thread_config_for_task("task-2", "proj-1", Some("test"), &inj).await.unwrap();
        let u1 = c1["mcp_servers"]["pds"]["url"].as_str().unwrap();
        let u2 = c2["mcp_servers"]["pds"]["url"].as_str().unwrap();
        assert_eq!(u1, u2, "同项目同环境的跨任务 PDS 回环 URL 必须完全一致");
        assert!(u1.contains("/mcp/pds/"));
        assert!(!u1.contains("task-1") && !u1.contains("task-2"));
        assert_eq!(c1["mcp_servers"]["pds"]["http_headers"]["x-devpulse-task-id"], json!("task-1"));
        assert_eq!(c2["mcp_servers"]["pds"]["http_headers"]["x-devpulse-task-id"], json!("task-2"));
        svc.shutdown().await;
    }
}
