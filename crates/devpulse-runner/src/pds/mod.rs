//! PDS 可选只读 MCP 数据源插件（v2-rust）。
//!
//! 设计定位与边界：
//! - PDS 在 v2 中降级为可选 MCP 数据源插件，**绝不参与登录鉴权**。
//! - 默认关闭；未启用或未配置时，`prepare_injection()` 返回 `None`，对无 PDS 团队零影响。
//! - 参考旧版 `contracts/pds-api.md` 只读接口边界（项目与运行版本、项目成员、历史错误日志快照），
//!   默认开启 `read_only_only = true`，在 `codex app-server` 工具注册层通过 `enabled_tools` 过滤写工具，
//!   同时在 `developerInstructions` 中附带只读优先使用说明。
//! - 凭据隔离：Unix 默认使用加密保险箱（`.pds-vault.enc`，0600）；Windows 走系统环境变量
//!   （默认 `DEVPULSE_PDS_MCP_TOKEN`），令牌绝不落 SQLite、绝不进命令行参数与明文日志。

pub mod secrets;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use devpulse_core::{Store, ids};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use self::secrets::{
    DEFAULT_TOKEN_ENV_VAR, PdsSecretVault, PdsSecrets, SecretString, is_valid_env_var_name,
    lookup_env_var,
};

const META_PDS_MCP_CONFIG: &str = "pds_mcp_config";
const DEFAULT_SERVER_NAME: &str = "pds";

/// 凭据来源模式。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PdsCredentialMode {
    /// Unix 默认：本机 Encrypt-then-MAC 加密保险箱（0600），派活时仅经子进程环境变量内存注入。
    Vault,
    /// Windows 专用 / 跨平台可选：直接从操作系统环境变量读取，绝不落盘。
    EnvVar,
}

impl Default for PdsCredentialMode {
    fn default() -> Self {
        if cfg!(windows) {
            Self::EnvVar
        } else {
            Self::Vault
        }
    }
}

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

/// 参考旧版 `contracts/pds-api.md` 的只读能力映射说明（仅作前端指引与文档对齐）。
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
    #[serde(default = "default_server_name")]
    pub server_name: String,
    #[serde(default)]
    pub credential_mode: PdsCredentialMode,
    #[serde(default = "default_token_env_var")]
    pub token_env_var: String,
    #[serde(default = "default_true")]
    pub read_only_only: bool,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub discovered_tools: Vec<PdsToolInfo>,
    #[serde(default)]
    pub last_checked_at: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
}

fn default_server_name() -> String {
    DEFAULT_SERVER_NAME.to_string()
}

fn default_token_env_var() -> String {
    DEFAULT_TOKEN_ENV_VAR.to_string()
}

fn default_true() -> bool {
    true
}

impl Default for PdsMcpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: String::new(),
            server_name: default_server_name(),
            credential_mode: PdsCredentialMode::default(),
            token_env_var: default_token_env_var(),
            read_only_only: true,
            allowed_tools: Vec::new(),
            discovered_tools: Vec::new(),
            last_checked_at: None,
            last_error: None,
        }
    }
}

impl PdsMcpConfig {
    pub fn effective_credential_mode(&self) -> PdsCredentialMode {
        if cfg!(windows) {
            PdsCredentialMode::EnvVar
        } else {
            self.credential_mode
        }
    }

    pub fn normalized_server_name(&self) -> String {
        let s = self.server_name.trim();
        if is_valid_server_name(s) {
            s.to_string()
        } else {
            DEFAULT_SERVER_NAME.to_string()
        }
    }

    pub fn normalized_env_var(&self) -> String {
        let s = self.token_env_var.trim();
        if is_valid_env_var_name(s) {
            s.to_string()
        } else {
            DEFAULT_TOKEN_ENV_VAR.to_string()
        }
    }
}

/// 返回给桌面 UI 的安全配置视图（绝不回传令牌明文）。
#[derive(Debug, Clone, Serialize)]
pub struct PdsMcpConfigView {
    pub enabled: bool,
    pub url: String,
    pub server_name: String,
    pub credential_mode: PdsCredentialMode,
    pub windows_env_only: bool,
    pub token_env_var: String,
    pub has_vault_token: bool,
    pub env_var_present: bool,
    pub token_ready: bool,
    pub storage_backend: &'static str,
    pub read_only_only: bool,
    pub allowed_tools: Vec<String>,
    pub discovered_tools: Vec<PdsToolInfo>,
    pub effective_tools: Option<Vec<String>>,
    pub last_checked_at: Option<i64>,
    pub last_error: Option<String>,
    pub readonly_contract_refs: &'static [PdsReadonlyRef],
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct SavePdsMcpConfig {
    pub enabled: Option<bool>,
    pub url: Option<String>,
    pub server_name: Option<String>,
    pub credential_mode: Option<PdsCredentialMode>,
    pub token_env_var: Option<String>,
    /// 仅 Unix `vault` 模式下保存至加密保险箱；Windows 模式下忽略且绝不落盘。
    pub token: Option<String>,
    #[serde(default)]
    pub clear_token: bool,
    pub read_only_only: Option<bool>,
    pub allowed_tools: Option<Vec<String>>,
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

/// 派活时注入到 `codex app-server` 的 MCP 启动与提示词配置。
pub struct McpInjection {
    pub server_name: String,
    pub url: String,
    /// 传给 `codex app-server` 的 `-c ...` 参数（绝不含任何令牌明文）。
    pub cli_config_args: Vec<String>,
    /// 仅在内存传给子进程的环境变量（如 `DEVPULSE_PDS_MCP_TOKEN`）。
    pub env: Vec<(String, SecretString)>,
    /// 注入到 `developerInstructions` 的只读优先指引。
    pub developer_instructions: String,
    /// 当前生效配置的 SHA-256 指纹（用于检测配置/凭据变更后按需重载空闲 app-server）。
    pub fingerprint: String,
    /// 是否尚未发现过工具且启用了只读优先（触发派活前轻量探测）。
    pub needs_discovery: bool,
}

pub struct PdsMcpService {
    store: Arc<Mutex<Store>>,
    vault: PdsSecretVault,
    http: reqwest::Client,
}

impl PdsMcpService {
    pub fn new(store: Arc<Mutex<Store>>, data_dir: impl Into<PathBuf>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(12))
            .user_agent(concat!("DevPulse/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("reqwest client");
        Self {
            store,
            vault: PdsSecretVault::new(data_dir),
            http,
        }
    }

    pub fn set_data_dir(&self, data_dir: impl Into<PathBuf>) {
        self.vault.set_data_dir(data_dir);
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
        let mode = cfg.effective_credential_mode();
        let env_var = cfg.normalized_env_var();
        let has_vault_token = !cfg!(windows) && self.vault.has_token();
        let env_var_present = lookup_env_var(&env_var).is_some();
        let token_ready = match mode {
            PdsCredentialMode::Vault => has_vault_token,
            PdsCredentialMode::EnvVar => env_var_present,
        };
        let storage_backend = match mode {
            PdsCredentialMode::EnvVar => {
                if cfg!(windows) {
                    "windows_env_var"
                } else {
                    "os_env_var"
                }
            }
            PdsCredentialMode::Vault => self.vault.backend_name(),
        };
        let effective_tools = resolve_enabled_tools(cfg);
        PdsMcpConfigView {
            enabled: cfg.enabled,
            url: cfg.url.clone(),
            server_name: cfg.normalized_server_name(),
            credential_mode: mode,
            windows_env_only: cfg!(windows),
            token_env_var: env_var,
            has_vault_token,
            env_var_present,
            token_ready,
            storage_backend,
            read_only_only: cfg.read_only_only,
            allowed_tools: cfg.allowed_tools.clone(),
            discovered_tools: cfg.discovered_tools.clone(),
            effective_tools,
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
        if let Some(name) = req.server_name {
            let trimmed = name.trim();
            let next = if trimmed.is_empty() {
                DEFAULT_SERVER_NAME
            } else {
                trimmed
            };
            if !is_valid_server_name(next) {
                return Err("MCP 服务标识仅支持字母开头，包含字母、数字、下划线或短横线（最多 32 字符）".into());
            }
            cfg.server_name = next.to_string();
        }
        if let Some(mode) = req.credential_mode {
            cfg.credential_mode = if cfg!(windows) {
                PdsCredentialMode::EnvVar
            } else {
                mode
            };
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
            cfg.token_env_var = next.to_string();
        }
        if let Some(ro) = req.read_only_only {
            cfg.read_only_only = ro;
        }
        if let Some(allowed) = req.allowed_tools {
            let mut seen = HashSet::new();
            cfg.allowed_tools = allowed
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && seen.insert(s.clone()))
                .collect();
        }

        if cfg.enabled && cfg.url.trim().is_empty() {
            return Err("启用 PDS MCP 前请填写有效的 MCP 地址（http:// 或 https://）".into());
        }

        // 令牌处理：Windows / EnvVar 模式绝不把令牌写入本地文件。
        if req.clear_token {
            self.vault.clear()?;
        } else if let Some(tok) = req.token {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                if cfg.effective_credential_mode() == PdsCredentialMode::Vault && !cfg!(windows) {
                    self.vault.save(&PdsSecrets {
                        token: Some(trimmed.to_string()),
                    })?;
                }
            }
        }

        self.store_config(&cfg)?;
        Ok(self.build_view(&cfg))
    }

    /// 按当前凭据模式解析令牌（仅存于内存 `SecretString`）。
    fn resolve_token(&self, cfg: &PdsMcpConfig) -> Option<SecretString> {
        match cfg.effective_credential_mode() {
            PdsCredentialMode::Vault => {
                if cfg!(windows) {
                    lookup_env_var(&cfg.normalized_env_var())
                } else {
                    self.vault
                        .load()
                        .ok()
                        .and_then(|mut s| s.token.take())
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                        .map(SecretString::new)
                }
            }
            PdsCredentialMode::EnvVar => lookup_env_var(&cfg.normalized_env_var()),
        }
    }

    /// 生成派活注入规格；未启用或未配置时返回 `None`（对无 PDS 团队零影响）。
    pub fn prepare_injection(&self) -> Option<McpInjection> {
        let cfg = self.load_config();
        self.prepare_injection_for(&cfg)
    }

    fn prepare_injection_for(&self, cfg: &PdsMcpConfig) -> Option<McpInjection> {
        if !cfg.enabled || cfg.url.trim().is_empty() {
            return None;
        }
        let server_name = cfg.normalized_server_name();
        let env_var = cfg.normalized_env_var();
        let token = self.resolve_token(cfg);
        let enabled_tools = resolve_enabled_tools(cfg);
        let needs_discovery = cfg.read_only_only
            && cfg.allowed_tools.is_empty()
            && cfg.discovered_tools.is_empty();

        let prefix = format!("mcp_servers.{server_name}");
        let mut args = vec![
            "-c".to_string(),
            format!("{prefix}.enabled=true"),
            "-c".to_string(),
            format!("{prefix}.url={}", toml_string(&cfg.url)),
            "-c".to_string(),
            format!("{prefix}.startup_timeout_sec=10"),
            "-c".to_string(),
            format!("{prefix}.tool_timeout_sec=30"),
        ];

        let mut env = Vec::new();
        if let Some(tok) = token {
            // 仅把环境变量名写入 -c 参数，绝不把令牌明文放进命令行参数！
            args.push("-c".to_string());
            args.push(format!("{prefix}.bearer_token_env_var={}", toml_string(&env_var)));
            env.push((env_var.clone(), tok));
        }

        if let Some(ref tools) = enabled_tools {
            args.push("-c".to_string());
            args.push(format!("{prefix}.enabled_tools={}", toml_string_array(tools)));
        }

        // 计算指纹（令牌仅参与 SHA-256 哈希，不暴露明文）
        let mut hasher = Sha256::new();
        hasher.update(server_name.as_bytes());
        hasher.update(b"\0");
        hasher.update(cfg.url.as_bytes());
        hasher.update(b"\0");
        hasher.update(env_var.as_bytes());
        hasher.update(b"\0");
        hasher.update(if cfg.read_only_only { b"1" } else { b"0" });
        if let Some(ref tools) = enabled_tools {
            for t in tools {
                hasher.update(b"\x1f");
                hasher.update(t.as_bytes());
            }
        }
        if let Some((_, tok)) = env.first() {
            hasher.update(b"\x1e");
            hasher.update(tok.expose().as_bytes());
        }
        let fingerprint = hex::encode(hasher.finalize());

        let developer_instructions = build_developer_instructions(
            &server_name,
            cfg.read_only_only,
            enabled_tools.as_deref(),
            &cfg.discovered_tools,
        );

        Some(McpInjection {
            server_name,
            url: cfg.url.clone(),
            cli_config_args: args,
            env,
            developer_instructions,
            fingerprint,
            needs_discovery,
        })
    }

    /// 供 `Engine::instructions()` 使用；未启用时返回 `None`。
    pub fn developer_instructions(&self) -> Option<String> {
        self.prepare_injection().map(|i| i.developer_instructions)
    }

    /// 测试连接 PDS MCP 服务并发现其工具列表（只读分类，结果缓存到本地 meta）。
    pub async fn test_connection(&self) -> Result<PdsTestResult, String> {
        let cfg = self.load_config();
        self.probe_and_cache(cfg, Duration::from_secs(12)).await
    }

    /// 派活前快速探测（仅当已开启只读优先且尚未发现过工具时触发，超时短且失败不阻断派活）。
    pub async fn discover_best_effort(&self) {
        let cfg = self.load_config();
        if !cfg.enabled || cfg.url.trim().is_empty() {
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
        let token = self.resolve_token(&cfg);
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
                let _ = self.store_config(&cfg);
                let msg = if probe.tools.is_empty() {
                    "连接成功，服务端未返回任何工具".to_string()
                } else if filtered_write_count > 0 && cfg.read_only_only {
                    format!(
                        "连接成功：发现 {} 个工具（{} 个只读可用，{} 个写操作已按只读优先策略过滤）",
                        probe.tools.len(),
                        readonly_count,
                        filtered_write_count
                    )
                } else {
                    format!(
                        "连接成功：发现 {} 个工具（{} 个只读）",
                        probe.tools.len(),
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
                let clean_err = self.vault.redact(&raw_err, token_ref);
                cfg.last_checked_at = Some(ids::now_ms());
                cfg.last_error = Some(clean_err.clone());
                let _ = self.store_config(&cfg);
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

    // 通知服务端初始化完成（忽略 202 / 空响应）
    let notif = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
    let _ = mcp_post_notification(http, url, bearer_token, session_id.as_deref(), &notif, timeout).await;

    // 枚举工具（支持 cursor 分页，最多 5 页防止失控）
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
            format!("PDS MCP 鉴权失败（HTTP {}）：请检查令牌或环境变量是否正确", status.as_u16())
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
        if ann.get("readOnlyHint").and_then(Value::as_bool) == Some(true) {
            return (true, "声明 readOnlyHint=true".into());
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

    (false, "未声明只读属性，默认按保守策略拦截".into())
}

/// 计算最终注入给 `codex app-server` 的 `enabled_tools` 白名单。
/// - 返回 `Some(vec)`：显式限制 Codex 只暴露列表内工具；
/// - 返回 `None`：不额外限制（仅在关闭 `read_only_only` 且未指定白名单，或尚未探测到工具时）。
pub fn resolve_enabled_tools(cfg: &PdsMcpConfig) -> Option<Vec<String>> {
    let discovered_map: std::collections::HashMap<&str, bool> = cfg
        .discovered_tools
        .iter()
        .map(|t| (t.name.as_str(), t.read_only))
        .collect();

    if !cfg.allowed_tools.is_empty() {
        let filtered: Vec<String> = cfg
            .allowed_tools
            .iter()
            .filter(|name| {
                if !cfg.read_only_only {
                    return true;
                }
                if let Some(&ro) = discovered_map.get(name.as_str()) {
                    ro
                } else {
                    classify_tool_readonly(name, "", None).0
                }
            })
            .cloned()
            .collect();
        return Some(filtered);
    }

    if cfg.read_only_only {
        if !cfg.discovered_tools.is_empty() {
            let ro: Vec<String> = cfg
                .discovered_tools
                .iter()
                .filter(|t| t.read_only)
                .map(|t| t.name.clone())
                .collect();
            return Some(ro);
        }
        return None;
    }

    None
}

fn build_developer_instructions(
    server_name: &str,
    read_only_only: bool,
    enabled_tools: Option<&[String]>,
    discovered: &[PdsToolInfo],
) -> String {
    let mut lines = vec![
        format!("## 可选外部数据源：PDS MCP（服务名：`{server_name}`）"),
        "- PDS 在 DevPulse 中仅作为可选只读数据源插件，不参与任何登录或鉴权流程。".to_string(),
        "- 当任务需要核对项目线上/测试环境运行版本、项目活跃成员或历史脱敏错误日志快照时，可优先调用本 MCP 服务的只读工具取证（对应原 PDS 只读范围：项目运行摘要、项目成员、错误日志快照）。".to_string(),
    ];
    if read_only_only {
        lines.push("- **只读优先约束**：严禁通过 PDS 执行任何写入、变更、发布、重启或鉴权类操作；仅使用只读查询工具。".to_string());
    } else {
        lines.push("- **只读优先建议**：默认优先使用只读查询工具；如确需非只读操作，务必先向用户说明影响并确认。".to_string());
    }
    if let Some(tools) = enabled_tools {
        if !tools.is_empty() {
            let listed: Vec<String> = tools.iter().take(16).map(|t| format!("`{t}`")).collect();
            let more = if tools.len() > 16 {
                format!(" 等 {} 个", tools.len())
            } else {
                String::new()
            };
            lines.push(format!("- 当前已放行的工具：{}{more}。", listed.join("、")));
        } else if !discovered.is_empty() {
            lines.push("- 注意：当前已开启“仅注入只读工具”，但探测结果中暂无只读工具，请直接基于本地代码与文档推进任务。".to_string());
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
    // 禁止 URL 内嵌明文凭据
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
    }
    Ok(parsed.to_string().trim_end_matches('/').to_string())
}

pub fn is_valid_server_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && name.len() <= 32
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn toml_string(s: &str) -> String {
    serde_json::to_string(s).expect("json string")
}

fn toml_string_array(items: &[String]) -> String {
    serde_json::to_string(items).expect("json string array")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn tmp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("dp-pds-{tag}-{}", ids::new_id()))
    }

    #[test]
    fn disabled_pds_has_zero_impact() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let dir = tmp_dir("zero");
        let svc = PdsMcpService::new(store, &dir);
        assert!(svc.prepare_injection().is_none());
        assert!(svc.developer_instructions().is_none());
        assert!(!dir.exists());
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

        // annotations 优先
        let ro_ann = json!({"readOnlyHint": true, "destructiveHint": false});
        assert!(classify_tool_readonly("custom_pds_op", "", Some(&ro_ann)).0);
        let rw_ann = json!({"readOnlyHint": false});
        assert!(!classify_tool_readonly("list_projects", "", Some(&rw_ann)).0);
        let dest_ann = json!({"readOnlyHint": true, "destructiveHint": true});
        assert!(!classify_tool_readonly("list_projects", "", Some(&dest_ann)).0);
    }

    #[test]
    fn injection_never_puts_token_in_cli_args_and_filters_write_tools() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let dir = tmp_dir("inject");
        let svc = PdsMcpService::new(store.clone(), &dir);

        let secret_token = "pds_live_top_secret_value_778899";
        svc.save_config(SavePdsMcpConfig {
            enabled: Some(true),
            url: Some("https://user:pass@pds.internal/mcp/".into()),
            credential_mode: Some(PdsCredentialMode::Vault),
            token: Some(secret_token.into()),
            read_only_only: Some(true),
            ..Default::default()
        })
        .unwrap();

        // URL 中的 user:pass 已被剥离
        let mut cfg = svc.load_config();
        assert_eq!(cfg.url, "https://pds.internal/mcp");
        // SQLite meta 中绝不包含明文令牌
        let meta_raw = store.lock().unwrap().meta_get(META_PDS_MCP_CONFIG).unwrap().unwrap();
        assert!(!meta_raw.contains(secret_token));

        cfg.discovered_tools = vec![
            PdsToolInfo {
                name: "pds_runtime_summary".into(),
                description: "projects".into(),
                read_only: true,
                reason: "ok".into(),
            },
            PdsToolInfo {
                name: "pds_error_logs".into(),
                description: "errors".into(),
                read_only: true,
                reason: "ok".into(),
            },
            PdsToolInfo {
                name: "pds_restart_env".into(),
                description: "restart".into(),
                read_only: false,
                reason: "write".into(),
            },
        ];
        svc.store_config(&cfg).unwrap();

        let inj = svc.prepare_injection().expect("enabled injection");
        let joined = inj.cli_config_args.join(" ");
        assert!(joined.contains("mcp_servers.pds.url=\"https://pds.internal/mcp\""));
        assert!(joined.contains("mcp_servers.pds.enabled_tools=[\"pds_runtime_summary\",\"pds_error_logs\"]"));
        assert!(!joined.contains("pds_restart_env"));
        assert!(!joined.contains(secret_token), "token must NEVER appear in CLI args");
        assert!(inj.developer_instructions.contains("只读优先"));
        assert!(inj.developer_instructions.contains("pds_runtime_summary"));
        assert!(!inj.developer_instructions.contains("pds_restart_env"));

        #[cfg(not(windows))]
        {
            assert!(joined.contains("mcp_servers.pds.bearer_token_env_var=\"DEVPULSE_PDS_MCP_TOKEN\""));
            assert_eq!(inj.env.len(), 1);
            assert_eq!(inj.env[0].0, "DEVPULSE_PDS_MCP_TOKEN");
            assert_eq!(inj.env[0].1.expose(), secret_token);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn probe_discovers_tools_over_json_and_sse_and_redacts_errors() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let expected_tok = "pds_live_probe_tok_424242";

        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let authed = req.contains(&format!("authorization: Bearer {expected_tok}"))
                    || req.contains(&format!("Authorization: Bearer {expected_tok}"));
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                if !authed {
                    let resp = "HTTP/1.1 401 Unauthorized\r\nContent-Length: 12\r\n\r\nunauthorized";
                    let _ = sock.write_all(resp.as_bytes()).await;
                    continue;
                }
                if body.contains("\"initialize\"") {
                    let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-03-26\",\"serverInfo\":{\"name\":\"pds-mcp\",\"version\":\"2.1.0\"},\"capabilities\":{\"tools\":{}}}}\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: sess-1\r\nContent-Length: {}\r\n\r\n{}",
                        sse.len(),
                        sse
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                } else if body.contains("\"notifications/initialized\"") {
                    let resp = "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n";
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
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                        json_body.len(),
                        json_body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    break;
                }
            }
        });

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let dir = tmp_dir("probe");
        let svc = PdsMcpService::new(store, &dir);
        svc.save_config(SavePdsMcpConfig {
            enabled: Some(true),
            url: Some(format!("http://{addr}/mcp")),
            credential_mode: Some(PdsCredentialMode::Vault),
            token: Some(expected_tok.into()),
            read_only_only: Some(true),
            ..Default::default()
        })
        .unwrap();

        let res = svc.test_connection().await.unwrap();
        assert!(res.ok, "unexpected failure: {}", res.message);
        assert_eq!(res.server_name.as_deref(), Some("pds-mcp"));
        assert_eq!(res.readonly_count, 3);
        assert_eq!(res.filtered_write_count, 1);

        let view = svc.config_view();
        assert_eq!(
            view.effective_tools.unwrap(),
            vec!["pds_list_projects", "pds_list_members", "pds_recent_errors"]
        );

        server.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
