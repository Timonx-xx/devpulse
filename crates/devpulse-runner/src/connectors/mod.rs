//! 自定义外部连接器管理（v2-rust）。
//!
//! 设计定位与安全边界：
//! - 设置页不再预先摆放 PDS / Grafana / Apifox 等预设卡片，默认为空列表，由用户按需自定义添加；
//! - 支持 Streamable HTTP MCP 服务地址与本地 Stdio MCP 命令，认证支持无鉴权、操作系统环境变量或系统凭据库令牌；
//! - 已有已配置的旧版 PDS / Grafana 连接器在首次加载时自动幂等迁移为自定义条目并保持原有可用性；未配置的旧预设不再出现；
//! - 派活时按项目范围按需挂载本机回环 MCP 端点，不预塞上下文，不向 Agent 子进程暴露凭据明文。

mod bridge;
mod installed;
pub mod secrets;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use devpulse_core::{Store, ids};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[cfg(test)]
use self::secrets::InMemoryConnectorKeyring;
#[cfg(not(test))]
use self::secrets::SystemConnectorKeyring;
use self::secrets::{ConnectorCredentialBackend, redact_connector_text};
use crate::grafana::{GrafanaConfigView, GrafanaService, SaveGrafanaConfig};
use crate::pds::secrets::{is_valid_env_var_name, lookup_env_var, open_system_env_settings};
use crate::pds::{META_PDS_MCP_CONFIG, PdsMcpConfig, sanitize_mcp_url};

pub const META_CUSTOM_CONNECTORS: &str = "custom_connectors_v1";
const META_MIGRATED_FLAG: &str = "custom_connectors_migrated_v1";
const LEGACY_PDS_ID: &str = "legacy-pds";
const LEGACY_GRAFANA_ID: &str = "legacy-grafana";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorTransport {
    McpHttp,
    McpStdio,
    /// 仅用于从旧版已配置 Grafana/Loki 迁移而来的自定义条目。
    LegacyGrafana,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorAuthMode {
    None,
    EnvVar,
    Keyring,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProjectScope {
    All,
    Selected,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConnectorToolInfo {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub read_only: bool,
    #[serde(default)]
    pub reason: String,
}

/// 存于本地 SQLite `meta["custom_connectors_v1"]` 的非敏感配置（绝不包含任何令牌明文，也不含 Grafana 地址）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectorConfig {
    pub id: String,
    pub name: String,
    pub server_name: String,
    #[serde(default)]
    pub enabled: bool,
    pub transport: ConnectorTransport,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub auth_mode: ConnectorAuthMode,
    #[serde(default)]
    pub token_env_var: String,
    #[serde(default)]
    pub readonly_only: bool,
    pub project_scope: ProjectScope,
    #[serde(default)]
    pub enabled_project_ids: Vec<String>,
    #[serde(default)]
    pub discovered_tools: Vec<ConnectorToolInfo>,
    #[serde(default)]
    pub last_checked_at: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub legacy_source: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl ConnectorConfig {
    pub fn matches_project(&self, project_id: Option<&str>) -> bool {
        if !self.enabled {
            return false;
        }
        match self.project_scope {
            ProjectScope::All => true,
            ProjectScope::Selected => {
                let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) else {
                    return false;
                };
                self.enabled_project_ids.iter().any(|id| id == pid)
            }
        }
    }

    pub fn is_configured_basics(&self) -> bool {
        match self.transport {
            ConnectorTransport::McpHttp => !self.url.trim().is_empty(),
            ConnectorTransport::McpStdio => !self.command.trim().is_empty(),
            ConnectorTransport::LegacyGrafana => true,
        }
    }

    pub fn resolved_readonly_tools(&self) -> Vec<String> {
        let mut tools: Vec<String> = self
            .discovered_tools
            .iter()
            .filter(|t| t.read_only)
            .map(|t| t.name.clone())
            .collect();
        // P2：严格按工具名 ASCII 字典序排序去重
        tools.sort();
        tools.dedup();
        tools
    }
}

/// 返回给桌面 UI 的安全连接器视图（绝不回传令牌明文）。
#[derive(Debug, Clone, Serialize)]
pub struct ConnectorView {
    pub id: String,
    pub name: String,
    pub server_name: String,
    pub enabled: bool,
    pub transport: ConnectorTransport,
    pub url: String,
    pub command: String,
    pub args: Vec<String>,
    pub auth_mode: ConnectorAuthMode,
    pub token_env_var: String,
    pub env_var_present: bool,
    pub token_configured: bool,
    pub credential_error: Option<String>,
    pub readonly_only: bool,
    pub project_scope: ProjectScope,
    pub enabled_project_ids: Vec<String>,
    pub discovered_tools: Vec<ConnectorToolInfo>,
    pub last_checked_at: Option<i64>,
    pub last_error: Option<String>,
    pub legacy_source: Option<String>,
    /// 仅 `transport == LegacyGrafana` 时附带，用于编辑已迁移的 Grafana/Loki 数据源与限额。
    pub grafana: Option<GrafanaConfigView>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConnectorListResponse {
    pub connectors: Vec<ConnectorView>,
    pub credential_backend: &'static str,
    pub credential_backend_label: &'static str,
    pub windows_env_settings_supported: bool,
}

#[derive(Clone, Deserialize, Default)]
pub struct SaveConnectorRequest {
    pub id: Option<String>,
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub transport: Option<ConnectorTransport>,
    pub url: Option<String>,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub auth_mode: Option<ConnectorAuthMode>,
    pub token_env_var: Option<String>,
    /// `Keyring` / `LegacyGrafana` 写入系统凭据库的令牌明文；留空保持已有令牌。
    pub token: Option<String>,
    #[serde(default)]
    pub clear_token: bool,
    pub readonly_only: Option<bool>,
    pub project_scope: Option<ProjectScope>,
    pub enabled_project_ids: Option<Vec<String>>,
    // 仅编辑已迁移的 LegacyGrafana 条目时生效：
    pub datasource_uid: Option<String>,
    pub datasource_name: Option<String>,
    pub default_window_minutes: Option<u64>,
    pub max_window_minutes: Option<u64>,
    pub max_lines: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConnectorTestResult {
    pub ok: bool,
    pub message: String,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
    pub protocol_version: Option<String>,
    pub latency_ms: u64,
    pub tools: Vec<ConnectorToolInfo>,
    pub readonly_count: usize,
    pub filtered_write_count: usize,
    /// 仅测试已迁移 Grafana 条目时返回可用标签示例与数据源信息。
    pub sample_labels: Vec<String>,
}

/// 单个自定义连接器的线程/任务准备信息。
#[derive(Debug, Clone)]
pub struct PreparedConnector {
    pub id: String,
    pub name: String,
    pub server_name: String,
    pub transport: ConnectorTransport,
    pub readonly_only: bool,
    pub allowed_tools: Vec<String>,
    pub fingerprint: String,
}

/// 已挂载到本机回环的自定义连接器 MCP 端点。
#[derive(Debug, Clone)]
pub struct MountedConnector {
    pub id: String,
    pub server_name: String,
    pub url: String,
    pub enabled_tools: Option<Vec<String>>,
    /// 底层上游目标归一化键（供统一 MCP 合并识别同目标重复）。
    pub target_key: Option<String>,
    /// 该连接器是否强制只读过滤。
    pub readonly_only: bool,
}

impl MountedConnector {
    pub fn codex_server_entry(&self) -> Value {
        let mut obj = json!({
            "enabled": true,
            "startup_timeout_sec": 15,
            "tool_timeout_sec": 30,
            "url": self.url,
        });
        if let Some(ref tools) = self.enabled_tools {
            obj["enabled_tools"] = json!(tools);
        }
        obj
    }

    pub fn acp_server_entry(&self) -> Value {
        json!({
            "name": self.server_name,
            "type": "http",
            "url": self.url,
            "headers": [],
        })
    }

    pub fn claude_server_entry(&self) -> Value {
        json!({
            "type": "http",
            "url": self.url,
        })
    }
}

pub struct ConnectorsService {
    store: Arc<Mutex<Store>>,
    grafana: Arc<GrafanaService>,
    pub(super) backend: Arc<dyn ConnectorCredentialBackend>,
    pub(super) http: reqwest::Client,
    gateway: Arc<crate::mcp_loopback::LoopbackMcpGateway>,
    owns_gateway: bool,
    endpoints: tokio::sync::Mutex<HashMap<String, bridge::EndpointHandle>>,
}

impl ConnectorsService {
    pub fn new(store: Arc<Mutex<Store>>, grafana: Arc<GrafanaService>) -> Self {
        #[cfg(test)]
        let backend: Arc<dyn ConnectorCredentialBackend> = Arc::new(InMemoryConnectorKeyring::new());
        #[cfg(not(test))]
        let backend: Arc<dyn ConnectorCredentialBackend> =
            Arc::new(SystemConnectorKeyring::default());
        Self::with_backend(store, grafana, backend)
    }

    pub fn with_gateway(
        store: Arc<Mutex<Store>>,
        grafana: Arc<GrafanaService>,
        gateway: Arc<crate::mcp_loopback::LoopbackMcpGateway>,
    ) -> Self {
        #[cfg(test)]
        let backend: Arc<dyn ConnectorCredentialBackend> = Arc::new(InMemoryConnectorKeyring::new());
        #[cfg(not(test))]
        let backend: Arc<dyn ConnectorCredentialBackend> =
            Arc::new(SystemConnectorKeyring::default());
        Self::with_backend_and_gateway(store, grafana, backend, gateway, false)
    }

    pub fn with_backend(
        store: Arc<Mutex<Store>>,
        grafana: Arc<GrafanaService>,
        backend: Arc<dyn ConnectorCredentialBackend>,
    ) -> Self {
        Self::with_backend_and_gateway(
            store,
            grafana,
            backend,
            crate::mcp_loopback::LoopbackMcpGateway::new_ephemeral(),
            true,
        )
    }

    pub fn with_backend_and_gateway(
        store: Arc<Mutex<Store>>,
        grafana: Arc<GrafanaService>,
        backend: Arc<dyn ConnectorCredentialBackend>,
        gateway: Arc<crate::mcp_loopback::LoopbackMcpGateway>,
        owns_gateway: bool,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("DevPulse/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("reqwest client");
        let svc = Self {
            store,
            grafana,
            backend,
            http,
            gateway,
            owns_gateway,
            endpoints: tokio::sync::Mutex::new(HashMap::new()),
        };
        svc.migrate_legacy_if_needed();
        svc.protect_configured_env_vars();
        svc
    }

    fn lock_store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn load_configs(&self) -> Vec<ConnectorConfig> {
        self.lock_store()
            .meta_get(META_CUSTOM_CONNECTORS)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<Vec<ConnectorConfig>>(&raw).ok())
            .unwrap_or_default()
    }

    fn store_configs(&self, list: &[ConnectorConfig]) -> Result<(), String> {
        let raw =
            serde_json::to_string(list).map_err(|e| format!("编码自定义连接器配置失败：{e}"))?;
        self.lock_store()
            .meta_set(META_CUSTOM_CONNECTORS, Some(&raw))
            .map_err(|e| format!("保存自定义连接器配置失败：{e}"))
    }

    pub(super) fn find_config(&self, id: &str) -> Option<ConnectorConfig> {
        self.load_configs().into_iter().find(|c| c.id == id)
    }

    fn protect_configured_env_vars(&self) {
        for c in self.load_configs() {
            if c.auth_mode == ConnectorAuthMode::EnvVar
                && is_valid_env_var_name(c.token_env_var.trim())
            {
                crate::env::protect_token(c.token_env_var.trim().to_string());
            }
        }
    }

    /// 首次启动时将旧版已配置的 PDS / Grafana 迁移为自定义条目；未配置的旧预设一律忽略。
    fn migrate_legacy_if_needed(&self) {
        let already = self
            .lock_store()
            .meta_get(META_MIGRATED_FLAG)
            .ok()
            .flatten()
            .as_deref()
            == Some("1");
        if already {
            return;
        }

        let mut list = self.load_configs();
        let now = ids::now_ms();
        let mut changed = false;

        // 1. 旧版 PDS：仅在已填地址时迁移，并清除旧 meta 避免重复注入
        let legacy_pds = self
            .lock_store()
            .meta_get(META_PDS_MCP_CONFIG)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<PdsMcpConfig>(&raw).ok());
        if let Some(pds) = legacy_pds {
            if !pds.url.trim().is_empty() && !list.iter().any(|c| c.id == LEGACY_PDS_ID) {
                let env_var = pds.normalized_env_var();
                let tools = pds
                    .discovered_tools
                    .into_iter()
                    .map(|t| ConnectorToolInfo {
                        name: t.name,
                        description: t.description,
                        read_only: t.read_only,
                        reason: t.reason,
                    })
                    .collect();
                list.push(ConnectorConfig {
                    id: LEGACY_PDS_ID.to_string(),
                    name: "PDS".to_string(),
                    server_name: "pds".to_string(),
                    enabled: pds.enabled,
                    transport: ConnectorTransport::McpHttp,
                    url: pds.url.trim().to_string(),
                    command: String::new(),
                    args: Vec::new(),
                    auth_mode: ConnectorAuthMode::EnvVar,
                    token_env_var: env_var,
                    readonly_only: true,
                    project_scope: ProjectScope::Selected,
                    enabled_project_ids: pds.enabled_project_ids,
                    discovered_tools: tools,
                    last_checked_at: pds.last_checked_at,
                    last_error: pds.last_error,
                    legacy_source: Some("legacy_pds".to_string()),
                    created_at: now,
                    updated_at: now,
                });
                changed = true;
            }
            let _ = self.lock_store().meta_set(META_PDS_MCP_CONFIG, None);
        }

        // 2. 旧版 Grafana / Loki：仅在已有凭据或数据源配置时迁移，URL 与令牌继续留存在系统凭据库
        if self.grafana.has_configured_legacy()
            && !list.iter().any(|c| c.id == LEGACY_GRAFANA_ID)
        {
            let gcfg = self.grafana.load_config();
            let scope = if gcfg.enabled_project_ids.is_empty() {
                ProjectScope::All
            } else {
                ProjectScope::Selected
            };
            list.push(ConnectorConfig {
                id: LEGACY_GRAFANA_ID.to_string(),
                name: "Grafana / Loki".to_string(),
                server_name: crate::grafana::GRAFANA_MCP_SERVER_NAME.to_string(),
                enabled: gcfg.enabled,
                transport: ConnectorTransport::LegacyGrafana,
                url: String::new(), // Grafana 地址仅存于系统凭据库，绝不落 SQLite
                command: String::new(),
                args: Vec::new(),
                auth_mode: ConnectorAuthMode::Keyring,
                token_env_var: String::new(),
                readonly_only: true,
                project_scope: scope,
                enabled_project_ids: gcfg.enabled_project_ids,
                discovered_tools: Vec::new(),
                last_checked_at: gcfg.last_checked_at,
                last_error: gcfg.last_error,
                legacy_source: Some("legacy_grafana".to_string()),
                created_at: now,
                updated_at: now,
            });
            changed = true;
        }

        if changed {
            let _ = self.store_configs(&list);
        }
        let _ = self.lock_store().meta_set(META_MIGRATED_FLAG, Some("1"));
    }

    fn build_view(&self, c: &ConnectorConfig) -> ConnectorView {
        if c.transport == ConnectorTransport::LegacyGrafana {
            let gv = self.grafana.config_view();
            let scope = if gv.enabled_project_ids.is_empty() {
                ProjectScope::All
            } else {
                ProjectScope::Selected
            };
            return ConnectorView {
                id: c.id.clone(),
                name: c.name.clone(),
                server_name: c.server_name.clone(),
                enabled: gv.enabled,
                transport: ConnectorTransport::LegacyGrafana,
                url: gv.url.clone(),
                command: String::new(),
                args: Vec::new(),
                auth_mode: ConnectorAuthMode::Keyring,
                token_env_var: String::new(),
                env_var_present: false,
                token_configured: gv.token_configured,
                credential_error: gv.credential_error.clone(),
                readonly_only: true,
                project_scope: scope,
                enabled_project_ids: gv.enabled_project_ids.clone(),
                discovered_tools: Vec::new(),
                last_checked_at: gv.last_checked_at,
                last_error: gv.last_error.clone(),
                legacy_source: c.legacy_source.clone(),
                grafana: Some(gv),
                created_at: c.created_at,
                updated_at: c.updated_at,
            };
        }

        let env_var = c.token_env_var.trim().to_string();
        let env_var_present = if c.auth_mode == ConnectorAuthMode::EnvVar
            && is_valid_env_var_name(&env_var)
        {
            lookup_env_var(&env_var).is_some()
        } else {
            false
        };
        let (token_configured, credential_error) = if c.auth_mode == ConnectorAuthMode::Keyring {
            match self.backend.load(&c.id) {
                Ok(Some(s)) => (!s.is_empty(), None),
                Ok(None) => (false, None),
                Err(e) => (false, Some(e)),
            }
        } else {
            (false, None)
        };

        ConnectorView {
            id: c.id.clone(),
            name: c.name.clone(),
            server_name: c.server_name.clone(),
            enabled: c.enabled,
            transport: c.transport,
            url: c.url.clone(),
            command: c.command.clone(),
            args: c.args.clone(),
            auth_mode: c.auth_mode,
            token_env_var: env_var,
            env_var_present,
            token_configured,
            credential_error,
            readonly_only: c.readonly_only,
            project_scope: c.project_scope,
            enabled_project_ids: c.enabled_project_ids.clone(),
            discovered_tools: c.discovered_tools.clone(),
            last_checked_at: c.last_checked_at,
            last_error: c.last_error.clone(),
            legacy_source: c.legacy_source.clone(),
            grafana: None,
            created_at: c.created_at,
            updated_at: c.updated_at,
        }
    }

    pub fn list(&self) -> Vec<ConnectorView> {
        self.load_configs().iter().map(|c| self.build_view(c)).collect()
    }

    pub fn list_response(&self) -> ConnectorListResponse {
        ConnectorListResponse {
            connectors: self.list(),
            credential_backend: self.backend.backend_name(),
            credential_backend_label: self.backend.backend_label(),
            windows_env_settings_supported: cfg!(windows),
        }
    }

    pub fn get(&self, id: &str) -> Result<ConnectorView, String> {
        let cfg = self
            .find_config(id)
            .ok_or_else(|| "连接器不存在或已被删除".to_string())?;
        Ok(self.build_view(&cfg))
    }

    pub async fn save(&self, req: SaveConnectorRequest) -> Result<ConnectorView, String> {
        let mut list = self.load_configs();
        let now = ids::now_ms();
        let existing_idx = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|id| list.iter().position(|c| c.id == id));

        // 1. 已迁移的 LegacyGrafana 编辑
        if let Some(idx) = existing_idx
            && list[idx].transport == ConnectorTransport::LegacyGrafana
        {
            let mut item = list[idx].clone();
            if let Some(name) = req.name {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    return Err("请填写连接器名称".into());
                }
                item.name = trimmed.to_string();
            }
            let effective_ids = match req.project_scope {
                Some(ProjectScope::All) => Some(Vec::new()),
                Some(ProjectScope::Selected) => Some(dedup_ids(
                    req.enabled_project_ids
                        .unwrap_or_else(|| item.enabled_project_ids.clone()),
                )),
                None => req.enabled_project_ids.map(dedup_ids),
            };
            let gv = self.grafana.save_config(SaveGrafanaConfig {
                enabled: req.enabled,
                url: req.url,
                token: req.token,
                clear_token: req.clear_token,
                datasource_uid: req.datasource_uid,
                datasource_name: req.datasource_name,
                enabled_project_ids: effective_ids,
                default_window_minutes: req.default_window_minutes,
                max_window_minutes: req.max_window_minutes,
                max_lines: req.max_lines,
            })?;
            item.enabled = gv.enabled;
            item.project_scope = if gv.enabled_project_ids.is_empty() {
                ProjectScope::All
            } else {
                ProjectScope::Selected
            };
            item.enabled_project_ids = gv.enabled_project_ids;
            item.last_checked_at = gv.last_checked_at;
            item.last_error = gv.last_error;
            item.updated_at = now;
            list[idx] = item.clone();
            self.store_configs(&list)?;
            return Ok(self.build_view(&item));
        }

        // 2. 新建或更新常规自定义连接器（McpHttp / McpStdio）
        let mut item = if let Some(idx) = existing_idx {
            list[idx].clone()
        } else {
            let transport = req.transport.unwrap_or(ConnectorTransport::McpHttp);
            if transport == ConnectorTransport::LegacyGrafana {
                return Err("不支持手动新建旧版 Grafana 类型，请使用 MCP 服务地址或本地命令".into());
            }
            let name = req
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "请填写连接器名称".to_string())?
                .to_string();
            let id = ids::new_id();
            let server_name = allocate_server_name(&name, &id, &list);
            ConnectorConfig {
                id,
                name,
                server_name,
                enabled: req.enabled.unwrap_or(true),
                transport,
                url: String::new(),
                command: String::new(),
                args: Vec::new(),
                auth_mode: req.auth_mode.unwrap_or(ConnectorAuthMode::None),
                token_env_var: String::new(),
                readonly_only: req.readonly_only.unwrap_or(false),
                project_scope: req.project_scope.unwrap_or(ProjectScope::All),
                enabled_project_ids: Vec::new(),
                discovered_tools: Vec::new(),
                last_checked_at: None,
                last_error: None,
                legacy_source: None,
                created_at: now,
                updated_at: now,
            }
        };

        let mut endpoint_changed = false;

        if let Some(name) = req.name {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                return Err("请填写连接器名称".into());
            }
            item.name = trimmed.to_string();
        }
        if let Some(enabled) = req.enabled {
            item.enabled = enabled;
        }
        if let Some(transport) = req.transport {
            if transport == ConnectorTransport::LegacyGrafana {
                return Err("不支持将连接器切换为旧版 Grafana 类型".into());
            }
            if transport != item.transport {
                item.transport = transport;
                endpoint_changed = true;
            }
        }
        if let Some(url) = req.url {
            let trimmed = url.trim();
            if trimmed.is_empty() {
                if !item.url.is_empty() {
                    item.url.clear();
                    endpoint_changed = true;
                }
            } else {
                let clean = sanitize_mcp_url(trimmed)?;
                if clean != item.url {
                    item.url = clean;
                    endpoint_changed = true;
                }
            }
        }
        if let Some(command) = req.command {
            let trimmed = command.trim().to_string();
            if trimmed != item.command {
                item.command = trimmed;
                endpoint_changed = true;
            }
        }
        if let Some(args) = req.args {
            let clean_args: Vec<String> = args
                .into_iter()
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty())
                .collect();
            if clean_args != item.args {
                item.args = clean_args;
                endpoint_changed = true;
            }
        }
        let prev_auth_mode = item.auth_mode;
        if let Some(auth_mode) = req.auth_mode
            && auth_mode != item.auth_mode
        {
            item.auth_mode = auth_mode;
            endpoint_changed = true;
        }
        if let Some(var) = req.token_env_var {
            let trimmed = var.trim().to_string();
            if trimmed != item.token_env_var {
                item.token_env_var = trimmed;
                endpoint_changed = true;
            }
        }
        if let Some(ro) = req.readonly_only {
            item.readonly_only = ro;
        }
        if let Some(scope) = req.project_scope {
            item.project_scope = scope;
        }
        if let Some(ids_in) = req.enabled_project_ids {
            item.enabled_project_ids = dedup_ids(ids_in);
        }

        // 校验必填项
        match item.transport {
            ConnectorTransport::McpHttp => {
                if item.url.trim().is_empty() {
                    return Err("请填写有效的 MCP 服务地址（http:// 或 https://）".into());
                }
                item.command.clear();
                item.args.clear();
            }
            ConnectorTransport::McpStdio => {
                if item.command.trim().is_empty() {
                    return Err("请填写本地 MCP 启动命令（如 npx、uvx 或可执行文件路径）".into());
                }
                item.url.clear();
            }
            ConnectorTransport::LegacyGrafana => unreachable!(),
        }

        match item.auth_mode {
            ConnectorAuthMode::None => {
                item.token_env_var.clear();
            }
            ConnectorAuthMode::EnvVar => {
                if !is_valid_env_var_name(item.token_env_var.trim()) {
                    return Err(
                        "环境变量名不合法：需以字母或下划线开头，仅含字母、数字与下划线（如 MY_MCP_TOKEN）"
                            .into(),
                    );
                }
            }
            ConnectorAuthMode::Keyring => {
                if item.transport == ConnectorTransport::McpStdio {
                    if !is_valid_env_var_name(item.token_env_var.trim()) {
                        return Err(
                            "本地命令连接器使用系统凭据库令牌时，请填写注入给子进程的环境变量名（如 MCP_TOKEN）"
                                .into(),
                        );
                    }
                } else {
                    item.token_env_var.clear();
                }
            }
        }

        // 安全检查：当 HTTP 地址变更且已有系统凭据库令牌时，防止旧令牌被误发往新地址
        let has_existing_keyring_token = existing_idx.is_some()
            && prev_auth_mode == ConnectorAuthMode::Keyring
            && matches!(self.backend.load(&item.id), Ok(Some(s)) if !s.is_empty());
        let new_token = req
            .token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if item.auth_mode == ConnectorAuthMode::Keyring
            && item.transport == ConnectorTransport::McpHttp
            && existing_idx.is_some()
            && endpoint_changed
            && has_existing_keyring_token
            && !req.clear_token
            && new_token.is_none()
        {
            return Err("MCP 服务地址已更改，请重新输入新地址的令牌，或先清除旧令牌".into());
        }

        // 写入/清除系统凭据库（绝不落 SQLite）
        if item.auth_mode != ConnectorAuthMode::Keyring {
            if prev_auth_mode == ConnectorAuthMode::Keyring && existing_idx.is_some() {
                let _ = self.backend.delete(&item.id);
            }
        } else if req.clear_token {
            self.backend.delete(&item.id)?;
            item.last_checked_at = None;
            item.last_error = None;
            if req.enabled.is_none() {
                item.enabled = false;
            }
        } else if let Some(tok) = new_token {
            self.backend.save(&item.id, tok)?;
            item.last_error = None;
            endpoint_changed = true;
        }

        if endpoint_changed {
            item.discovered_tools.clear();
            item.last_checked_at = None;
            item.last_error = None;
        }
        item.updated_at = now;

        if item.auth_mode == ConnectorAuthMode::EnvVar
            && is_valid_env_var_name(item.token_env_var.trim())
        {
            crate::env::protect_token(item.token_env_var.trim().to_string());
        }

        if let Some(idx) = existing_idx {
            list[idx] = item.clone();
        } else {
            list.push(item.clone());
        }
        self.store_configs(&list)?;
        self.invalidate_connector(&item.id).await;
        Ok(self.build_view(&item))
    }

    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<ConnectorView, String> {
        self.save(SaveConnectorRequest {
            id: Some(id.to_string()),
            enabled: Some(enabled),
            ..Default::default()
        })
        .await
    }

    pub async fn delete(&self, id: &str) -> Result<(), String> {
        let mut list = self.load_configs();
        let Some(pos) = list.iter().position(|c| c.id == id) else {
            return Err("连接器不存在或已被删除".into());
        };
        let removed = list.remove(pos);
        if removed.transport == ConnectorTransport::LegacyGrafana {
            self.grafana.clear_all().await?;
        } else if removed.auth_mode == ConnectorAuthMode::Keyring {
            let _ = self.backend.delete(&removed.id);
        }
        self.store_configs(&list)?;
        self.invalidate_connector(&removed.id).await;
        Ok(())
    }

    pub async fn test_connection(&self, id: &str) -> Result<ConnectorTestResult, String> {
        let cfg = self
            .find_config(id)
            .ok_or_else(|| "连接器不存在或已被删除".to_string())?;
        if cfg.transport == ConnectorTransport::LegacyGrafana {
            let r = self.grafana.test_connection().await?;
            let _ = self.sync_legacy_grafana_meta();
            return Ok(ConnectorTestResult {
                ok: r.ok,
                message: r.message,
                server_name: r.selected_name,
                server_version: None,
                protocol_version: None,
                latency_ms: r.latency_ms,
                tools: Vec::new(),
                readonly_count: 0,
                filtered_write_count: 0,
                sample_labels: r.sample_labels,
            });
        }
        self.probe_and_cache(cfg, Duration::from_secs(12)).await
    }

    fn sync_legacy_grafana_meta(&self) -> Result<(), String> {
        let mut list = self.load_configs();
        if let Some(item) = list
            .iter_mut()
            .find(|c| c.transport == ConnectorTransport::LegacyGrafana)
        {
            let gcfg = self.grafana.load_config();
            item.enabled = gcfg.enabled;
            item.last_checked_at = gcfg.last_checked_at;
            item.last_error = gcfg.last_error;
            self.store_configs(&list)?;
        }
        Ok(())
    }

    async fn probe_and_cache(
        &self,
        mut cfg: ConnectorConfig,
        timeout: Duration,
    ) -> Result<ConnectorTestResult, String> {
        let started = Instant::now();
        let secret = match cfg.auth_mode {
            ConnectorAuthMode::None => None,
            ConnectorAuthMode::EnvVar => {
                let var = cfg.token_env_var.trim().to_string();
                if is_valid_env_var_name(&var) {
                    tokio::task::spawn_blocking(move || lookup_env_var(&var))
                        .await
                        .ok()
                        .flatten()
                } else {
                    None
                }
            }
            ConnectorAuthMode::Keyring => self.backend.load(&cfg.id)?,
        };
        let secret_ref = secret.as_ref().map(|s| s.expose());

        let probe_res = match cfg.transport {
            ConnectorTransport::McpHttp => {
                if cfg.url.trim().is_empty() {
                    return Err("请先填写 MCP 服务地址".into());
                }
                bridge::probe_http_mcp(&self.http, &cfg.url, secret_ref, timeout).await
            }
            ConnectorTransport::McpStdio => {
                if cfg.command.trim().is_empty() {
                    return Err("请先填写本地 MCP 命令".into());
                }
                let env_pair = bridge::build_stdio_env_pair(&cfg, secret.as_ref());
                bridge::probe_stdio_mcp(
                    &cfg.command,
                    &cfg.args,
                    env_pair.as_ref().map(|(k, v)| (k.as_str(), v.as_str())),
                    timeout,
                )
                .await
            }
            ConnectorTransport::LegacyGrafana => unreachable!(),
        };

        match probe_res {
            Ok(probe) => {
                let latency_ms = started.elapsed().as_millis() as u64;
                let readonly_count = probe.tools.iter().filter(|t| t.read_only).count();
                let filtered_write_count = probe.tools.len().saturating_sub(readonly_count);
                cfg.discovered_tools = probe.tools.clone();
                cfg.last_checked_at = Some(ids::now_ms());
                cfg.last_error = None;
                self.merge_probe(&cfg)?;
                let message = if probe.tools.is_empty() {
                    "连接成功，服务端未返回任何工具".to_string()
                } else if cfg.readonly_only && filtered_write_count > 0 {
                    format!(
                        "连接成功：发现 {} 个工具（{} 个只读可用，{} 个非只读已过滤）",
                        probe.tools.len(),
                        readonly_count,
                        filtered_write_count
                    )
                } else {
                    format!("连接成功：发现 {} 个可用工具", probe.tools.len())
                };
                Ok(ConnectorTestResult {
                    ok: true,
                    message,
                    server_name: probe.server_name,
                    server_version: probe.server_version,
                    protocol_version: probe.protocol_version,
                    latency_ms,
                    tools: probe.tools,
                    readonly_count,
                    filtered_write_count,
                    sample_labels: Vec::new(),
                })
            }
            Err(raw_err) => {
                let clean = redact_connector_text(&raw_err, secret_ref);
                cfg.last_checked_at = Some(ids::now_ms());
                cfg.discovered_tools.clear();
                cfg.last_error = Some(clean.clone());
                let _ = self.merge_probe(&cfg);
                Ok(ConnectorTestResult {
                    ok: false,
                    message: clean,
                    server_name: None,
                    server_version: None,
                    protocol_version: None,
                    latency_ms: started.elapsed().as_millis() as u64,
                    tools: Vec::new(),
                    readonly_count: 0,
                    filtered_write_count: 0,
                    sample_labels: Vec::new(),
                })
            }
        }
    }

    fn merge_probe(&self, probe: &ConnectorConfig) -> Result<(), String> {
        let mut list = self.load_configs();
        let Some(cur) = list.iter_mut().find(|c| c.id == probe.id) else {
            return Ok(());
        };
        if cur.transport != probe.transport
            || cur.url != probe.url
            || cur.command != probe.command
            || cur.args != probe.args
            || cur.auth_mode != probe.auth_mode
            || cur.token_env_var != probe.token_env_var
        {
            return Ok(());
        }
        cur.discovered_tools.clone_from(&probe.discovered_tools);
        cur.last_checked_at = probe.last_checked_at;
        cur.last_error.clone_from(&probe.last_error);
        self.store_configs(&list)
    }

    pub(super) fn fingerprint_of(&self, cfg: &ConnectorConfig) -> Option<String> {
        if !cfg.enabled || !cfg.is_configured_basics() {
            return None;
        }
        let mut h = Sha256::new();
        h.update(cfg.id.as_bytes());
        h.update(b"\0");
        h.update(cfg.server_name.as_bytes());
        h.update(b"\0");
        h.update(format!("{:?}", cfg.transport).as_bytes());
        h.update(b"\0");
        h.update(cfg.url.as_bytes());
        h.update(b"\0");
        h.update(cfg.command.as_bytes());
        for a in &cfg.args {
            h.update(b"\x1f");
            h.update(a.as_bytes());
        }
        h.update(b"\0");
        h.update(format!("{:?}", cfg.auth_mode).as_bytes());
        h.update(b"\0");
        h.update(cfg.token_env_var.as_bytes());
        h.update(b"\0");
        h.update([u8::from(cfg.readonly_only)]);
        if cfg.readonly_only {
            for t in cfg.resolved_readonly_tools() {
                h.update(b"\x1e");
                h.update(t.as_bytes());
            }
        }
        Some(hex::encode(h.finalize()))
    }

    /// 首次派活前对开启了 `readonly_only` 且尚未探测工具的连接器做一次快速探测（失败不阻断派活）。
    pub async fn discover_best_effort(&self, project_id: Option<&str>) {
        let targets: Vec<ConnectorConfig> = self
            .load_configs()
            .into_iter()
            .filter(|c| {
                c.transport != ConnectorTransport::LegacyGrafana
                    && c.matches_project(project_id)
                    && c.readonly_only
                    && c.discovered_tools.is_empty()
                    && c.is_configured_basics()
            })
            .collect();
        for cfg in targets {
            let _ = self.probe_and_cache(cfg, Duration::from_secs(4)).await;
        }
    }

    /// 计算给定项目下生效的所有自定义连接器（不含由 `GrafanaService` 独立托管的 `LegacyGrafana`）。
    /// 该项目会挂载的连接器服务名，只读配置，不访问凭据库。
    pub fn enabled_server_names(&self, project_id: Option<&str>) -> Vec<String> {
        self.load_configs()
            .into_iter()
            .filter(|c| c.matches_project(project_id) && c.is_configured_basics())
            .map(|c| c.server_name)
            .collect()
    }

    pub fn prepare_for_project(&self, project_id: Option<&str>) -> Vec<PreparedConnector> {
        self.prepare_for_agent(project_id,"")
    }
    fn prepare_for_agent(&self,project_id:Option<&str>,agent:&str)->Vec<PreparedConnector>{
        let mut out = Vec::new();
        for cfg in self.configs_for(agent) {
            if cfg.transport == ConnectorTransport::LegacyGrafana
                || !cfg.matches_project(project_id)
                || !cfg.is_configured_basics()
            {
                continue;
            }
            if cfg.readonly_only {
                let ro = cfg.resolved_readonly_tools();
                if cfg.last_error.is_some() || ro.is_empty() {
                    continue;
                }
                let Some(fp) = self.fingerprint_of(&cfg) else {
                    continue;
                };
                out.push(PreparedConnector {
                    id: cfg.id,
                    name: cfg.name,
                    server_name: cfg.server_name,
                    transport: cfg.transport,
                    readonly_only: true,
                    allowed_tools: ro,
                    fingerprint: fp,
                });
            } else {
                let Some(fp) = self.fingerprint_of(&cfg) else {
                    continue;
                };
                out.push(PreparedConnector {
                    id: cfg.id,
                    name: cfg.name,
                    server_name: cfg.server_name,
                    transport: cfg.transport,
                    readonly_only: false,
                    allowed_tools: Vec::new(),
                    fingerprint: fp,
                });
            }
        }
        // P2：按 (server_name, id) 确定性排序，稳定 developer_instructions 与 MCP 挂载顺序
        out.sort_by(|a, b| a.server_name.cmp(&b.server_name).then_with(|| a.id.cmp(&b.id)));
        out
    }

    pub fn combined_fingerprint(&self, project_id: Option<&str>, agent:&str) -> Option<String> {
        let items = self.prepare_for_agent(project_id,agent);
        if items.is_empty() {
            return None;
        }
        let mut h = Sha256::new();
        for item in &items {
            h.update(item.id.as_bytes());
            h.update(b":");
            h.update(item.fingerprint.as_bytes());
            h.update(b"\n");
        }
        Some(hex::encode(h.finalize()))
    }

    /// 供 `Engine::instructions_for()` 使用的按需调用简短指引（绝不含连接地址或令牌）。
    pub fn developer_instructions_for(&self, project_id: Option<&str>) -> Option<String> {
        let items = self.prepare_for_project(project_id);
        if items.is_empty() {
            return None;
        }
        let mut lines = vec![
            "## 可选外部连接器（按需调用，不预塞上下文）".to_string(),
            "- 以下外部 MCP 连接器已按当前项目范围按需挂载，仅在任务确实需要外部数据时再调用，不要提前拉取无关数据。".to_string(),
        ];
        for item in &items {
            let ro_note = if item.readonly_only {
                let listed: Vec<String> = item
                    .allowed_tools
                    .iter()
                    .take(12)
                    .map(|t| format!("`{t}`"))
                    .collect();
                let more = if item.allowed_tools.len() > 12 {
                    format!(" 等 {} 个", item.allowed_tools.len())
                } else {
                    String::new()
                };
                format!("（只读模式，已放行：{}{}）", listed.join("、"), more)
            } else {
                String::new()
            };
            lines.push(format!(
                "- **{}**（MCP 服务名：`{}`）{ro_note}",
                item.name, item.server_name
            ));
        }
        lines.push(
            "- 若外部连接器不可达、鉴权失败或无相关数据，请直接基于本地仓库代码与知识库继续完成任务，不要因此阻塞。"
                .to_string(),
        );
        Some(lines.join("\n"))
    }

    /// 为指定任务挂载（或复用）所有生效自定义连接器的本机回环 MCP 端点。
    pub async fn ensure_mcp_endpoints(
        self: &Arc<Self>,
        task_id: &str,
        project_id: Option<&str>,
    ) -> Vec<MountedConnector> {
        self.mount_for_agent(task_id,project_id,"").await
    }
    pub async fn mount_for_agent(self:&Arc<Self>,task_id:&str,project_id:Option<&str>,agent:&str)->Vec<MountedConnector>{
        let prepared = self.prepare_for_agent(project_id,agent);
        if prepared.is_empty() {
            return Vec::new();
        }
        let configs = self.configs_for(agent);
        let mut mounted = Vec::new();
        let mut map = self.endpoints.lock().await;

        for item in prepared {
            let Some(cfg) = configs.iter().find(|c| c.id == item.id) else {
                continue;
            };
            let key = bridge::connector_route_path(&item.id, project_id);
            let url = if let Some(existing) = map.get_mut(&key)
                && existing.fingerprint == item.fingerprint
            {
                existing.active_tasks.insert(task_id.to_string());
                existing.url.clone()
            } else {
                let handle = match cfg.transport {
                    ConnectorTransport::McpHttp => {
                        bridge::spawn_http_endpoint(
                            &self.gateway,
                            self,
                            task_id,
                            project_id,
                            cfg,
                            item.fingerprint.clone(),
                            item.allowed_tools.clone(),
                        )
                        .await
                    }
                    ConnectorTransport::McpStdio => {
                        bridge::spawn_stdio_endpoint(
                            &self.gateway,
                            self,
                            task_id,
                            project_id,
                            cfg,
                            item.fingerprint.clone(),
                            item.allowed_tools.clone(),
                        )
                        .await
                    }
                    ConnectorTransport::LegacyGrafana => None,
                };
                let Some(h) = handle else { continue };
                let u = h.url.clone();
                map.insert(key, h);
                u
            };
            let target_key = match cfg.transport {
                ConnectorTransport::McpHttp => {
                    let tk = crate::agents::mcp_merge::normalize_target_key_http(&cfg.url);
                    (!tk.is_empty()).then_some(tk)
                }
                ConnectorTransport::McpStdio => {
                    let (_, tk) = crate::agents::mcp_merge::normalize_stdio_target_key(&cfg.command, &cfg.args);
                    (!tk.is_empty()).then_some(tk)
                }
                ConnectorTransport::LegacyGrafana => None,
            };
            mounted.push(MountedConnector {
                id: item.id,
                server_name: item.server_name,
                url,
                enabled_tools: item.readonly_only.then_some(item.allowed_tools),
                target_key,
                readonly_only: item.readonly_only,
            });
        }
        mounted
    }

    pub async fn invalidate_connector(&self, connector_id: &str) {
        let mut map = self.endpoints.lock().await;
        let keys: Vec<String> = map
            .iter()
            .filter(|(_, h)| h.connector_id == connector_id)
            .map(|(k, _)| k.clone())
            .collect();
        for k in keys {
            if let Some(h) = map.remove(&k) {
                self.gateway.unregister_route(&h.path);
            }
        }
    }

    pub async fn remove_task(&self, task_id: &str) {
        let mut map = self.endpoints.lock().await;
        let mut to_remove = Vec::new();
        for (k, h) in map.iter_mut() {
            h.active_tasks.remove(task_id);
            if h.active_tasks.is_empty() {
                to_remove.push(k.clone());
            }
        }
        for k in to_remove {
            if let Some(h) = map.remove(&k) {
                self.gateway.unregister_route(&h.path);
            }
        }
    }

    pub async fn shutdown(&self) {
        let entries: Vec<bridge::EndpointHandle> =
            self.endpoints.lock().await.drain().map(|(_, v)| v).collect();
        for h in entries {
            self.gateway.unregister_route(&h.path);
        }
        if self.owns_gateway {
            self.gateway.shutdown().await;
        }
    }

    pub fn open_env_settings() -> Result<String, String> {
        open_system_env_settings()
    }
}

fn dedup_ids(ids_in: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    ids_in
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && seen.insert(s.clone()))
        .collect()
}

fn allocate_server_name(name: &str, id: &str, existing: &[ConnectorConfig]) -> String {
    let mut slug = String::new();
    let mut last_sep = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_sep = false;
        } else if !last_sep && !slug.is_empty() {
            slug.push('_');
            last_sep = true;
        }
    }
    let slug = slug.trim_matches('_').to_string();
    let base = if slug.is_empty()
        || !slug.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        || matches!(
            slug.as_str(),
            "devpulse_kb" | "devpulse_grafana" | "pds"
        ) {
        let short_id: String = id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if slug.is_empty() {
            format!("mcp_{short_id}")
        } else {
            format!("mcp_{slug}")
        }
    } else {
        slug
    };
    let mut candidate = base.clone();
    let mut n = 2usize;
    while existing.iter().any(|c| c.server_name == candidate) {
        candidate = format!("{base}_{n}");
        n += 1;
    }
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grafana::secrets::InMemoryCredentialBackend;
    use axum::http::HeaderMap;
    use axum::routing::post;
    use axum::{Json, Router};

    fn make_service() -> (Arc<Mutex<Store>>, Arc<GrafanaService>, Arc<ConnectorsService>) {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let grafana = Arc::new(GrafanaService::with_backend(
            store.clone(),
            Arc::new(InMemoryCredentialBackend::new()),
        ));
        let svc = Arc::new(ConnectorsService::with_backend(
            store.clone(),
            grafana.clone(),
            Arc::new(InMemoryConnectorKeyring::new()),
        ));
        (store, grafana, svc)
    }

    #[tokio::test]
    async fn installed_mcp_is_agent_scoped_and_only_keyring_keeps_values() {
        use crate::agents::store_install::run;
        let (store,_,svc)=make_service();
        crate::agents::set_enabled(&mut store.lock().unwrap(),"codex",true).unwrap();
        let template=serde_json::from_value(json!({"transport":"stdio","command":"not-executed","args":["${DEMO}"],"env":[{"key":"DEMO","required":true}]})).unwrap();
        let m=devpulse_core::store_pkg::build("mcp",&["codex".into()],&[],Some(&template)).unwrap().0;
        let pkg=json!({"space":"s","agent":"codex","item":"test","version":1,"latest":2,"digest":m.digest(),"manifest":m,"files":[],"metadata":{"slug":"test","name":"test"}});
        let send=|req|run(&mut store.lock().unwrap(),svc.backend.as_ref(),serde_json::from_value(req).unwrap());
        let preview=send(json!({"action":"preview","package":pkg})).unwrap();
        let mut apply=json!({"action":"apply","package":pkg,"token":"old","values":{"DEMO":"local-only-example"},"pinned":false});
        assert!(send(apply.clone()).is_err());
        apply["token"]=preview["token"].clone();
        send(apply.clone()).unwrap();
        assert!(send(apply).is_err());
        let list=send(json!({"action":"list","space":"s"})).unwrap();
        assert!(!list.to_string().contains("local-only-example"));
        assert_eq!(list["active"][0]["pinned"],true);
        let id=list["active"][0]["id"].as_str().unwrap();
        assert!(svc.prepare_for_agent(None,"claude").is_empty());
        assert_eq!(svc.prepare_for_agent(None,"codex").len(),1);
        assert_eq!(svc.bindings(id).await.unwrap().expand("${DEMO}"),"local-only-example");
        send(json!({"action":"pin","space":"s","id":id,"pinned":false})).unwrap();
        send(json!({"action":"remove","space":"s","id":id})).unwrap();
        assert!(svc.backend.load(id).unwrap().is_none());
        assert!(svc.prepare_for_agent(None,"codex").is_empty());
        assert_eq!(send(json!({"action":"list","space":"s"})).unwrap()["history"].as_array().unwrap().len(),3);
    }

    async fn spawn_mock_http_mcp(expected_token: Option<&'static str>) -> (String, tokio::task::JoinHandle<()>) {
        let app = Router::new().route(
            "/mcp",
            post(move |headers: HeaderMap, Json(payload): Json<Value>| async move {
                if let Some(tok) = expected_token
                    && headers.get("authorization").and_then(|v| v.to_str().ok())
                        != Some(&format!("Bearer {tok}"))
                {
                    return (
                        axum::http::StatusCode::UNAUTHORIZED,
                        Json(json!({"error": "unauthorized"})),
                    );
                }
                let id = payload.get("id").cloned().unwrap_or(json!(1));
                let method = payload.get("method").and_then(Value::as_str).unwrap_or("");
                let resp = match method {
                    "initialize" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": "2025-03-26",
                            "serverInfo": { "name": "mock-custom-mcp", "version": "1.2.3" },
                            "capabilities": { "tools": {} }
                        }
                    }),
                    "notifications/initialized" => json!({}),
                    "tools/list" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [
                                {
                                    "name": "list_issues",
                                    "description": "List issues read-only",
                                    "annotations": { "readOnlyHint": true }
                                },
                                {
                                    "name": "delete_issue",
                                    "description": "Delete an issue",
                                    "annotations": { "destructiveHint": true }
                                }
                            ]
                        }
                    }),
                    "tools/call" => {
                        let name = payload.pointer("/params/name").and_then(Value::as_str).unwrap_or("");
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{ "type": "text", "text": format!("called:{name}") }],
                                "isError": false
                            }
                        })
                    }
                    _ => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "not found" } }),
                };
                (axum::http::StatusCode::OK, Json(resp))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}/mcp"), handle)
    }

    #[test]
    fn fresh_install_has_empty_connectors_no_presets() {
        let (_store, _grafana, svc) = make_service();
        assert!(svc.list().is_empty());
        assert!(svc.prepare_for_project(Some("proj-1")).is_empty());
        assert!(svc.developer_instructions_for(Some("proj-1")).is_none());
    }

    #[tokio::test]
    async fn migrates_only_configured_legacy_pds_and_grafana_and_respects_deletion() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        // 写入已配置的旧 PDS
        store
            .lock()
            .unwrap()
            .meta_set(
                META_PDS_MCP_CONFIG,
                Some(
                    &json!({
                        "enabled": true,
                        "url": "https://pds.example.internal/mcp",
                        "token_env_var": "DEVPULSE_PDS_MCP_TOKEN",
                        "enabled_project_ids": ["proj-a"],
                        "discovered_tools": [{"name":"list_projects","description":"","read_only":true,"reason":"ok"}]
                    })
                    .to_string(),
                ),
            )
            .unwrap();
        // 写入已配置的旧 Grafana
        let g_backend = Arc::new(InMemoryCredentialBackend::new());
        let grafana = Arc::new(GrafanaService::with_backend(store.clone(), g_backend.clone()));
        grafana
            .save_config(crate::grafana::SaveGrafanaConfig {
                enabled: Some(true),
                url: Some("https://grafana.example.internal".into()),
                token: Some("glsa_test_token_123456".into()),
                datasource_uid: Some("loki-prod".into()),
                datasource_name: Some("Loki Prod".into()),
                enabled_project_ids: Some(vec!["proj-a".into()]),
                ..Default::default()
            })
            .unwrap();

        let svc = Arc::new(ConnectorsService::with_backend(
            store.clone(),
            grafana.clone(),
            Arc::new(InMemoryConnectorKeyring::new()),
        ));

        let list = svc.list();
        assert_eq!(list.len(), 2);
        let pds_item = list.iter().find(|c| c.id == LEGACY_PDS_ID).expect("migrated pds");
        assert_eq!(pds_item.name, "PDS");
        assert_eq!(pds_item.server_name, "pds");
        assert_eq!(pds_item.transport, ConnectorTransport::McpHttp);
        assert_eq!(pds_item.project_scope, ProjectScope::Selected);
        assert_eq!(pds_item.enabled_project_ids, vec!["proj-a"]);
        assert!(pds_item.readonly_only);

        let graf_item = list
            .iter()
            .find(|c| c.id == LEGACY_GRAFANA_ID)
            .expect("migrated grafana");
        assert_eq!(graf_item.name, "Grafana / Loki");
        assert_eq!(graf_item.transport, ConnectorTransport::LegacyGrafana);
        assert!(graf_item.token_configured);
        assert_eq!(graf_item.url, "https://grafana.example.internal");

        // SQLite 中绝不残留 Grafana 地址或令牌，且旧 pds_mcp_config 已清理避免双注入
        let raw_custom = store
            .lock()
            .unwrap()
            .meta_get(META_CUSTOM_CONNECTORS)
            .unwrap()
            .unwrap();
        assert!(!raw_custom.contains("grafana.example.internal"));
        assert!(!raw_custom.contains("glsa_test_token"));
        assert!(store.lock().unwrap().meta_get(META_PDS_MCP_CONFIG).unwrap().is_none());

        // 派活准备：proj-a 拿到已迁移 PDS，proj-b 拿不到
        assert_eq!(svc.prepare_for_project(Some("proj-a")).len(), 1);
        assert!(svc.prepare_for_project(Some("proj-b")).is_empty());

        // 删除两条迁移记录后，重启服务不会再次迁回
        svc.delete(LEGACY_PDS_ID).await.unwrap();
        svc.delete(LEGACY_GRAFANA_ID).await.unwrap();
        assert!(svc.list().is_empty());
        assert!(!grafana.has_configured_legacy());

        let svc2 = ConnectorsService::with_backend(
            store.clone(),
            grafana.clone(),
            Arc::new(InMemoryConnectorKeyring::new()),
        );
        assert!(svc2.list().is_empty());
    }

    #[test]
    fn unconfigured_legacy_defaults_are_not_migrated() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        store
            .lock()
            .unwrap()
            .meta_set(
                META_PDS_MCP_CONFIG,
                Some(&json!({"enabled": false, "url": ""}).to_string()),
            )
            .unwrap();
        let grafana = Arc::new(GrafanaService::with_backend(
            store.clone(),
            Arc::new(InMemoryCredentialBackend::new()),
        ));
        let svc = ConnectorsService::with_backend(
            store,
            grafana,
            Arc::new(InMemoryConnectorKeyring::new()),
        );
        assert!(svc.list().is_empty());
    }

    #[tokio::test]
    async fn custom_http_connector_keyring_crud_test_and_relay() {
        let (store, _grafana, svc) = make_service();
        let (mock_url, srv) = spawn_mock_http_mcp(Some("secret-token-xyz-999")).await;

        let created = svc
            .save(SaveConnectorRequest {
                name: Some("内部工单 MCP".into()),
                enabled: Some(true),
                transport: Some(ConnectorTransport::McpHttp),
                url: Some(mock_url.clone()),
                auth_mode: Some(ConnectorAuthMode::Keyring),
                token: Some("secret-token-xyz-999".into()),
                readonly_only: Some(false),
                project_scope: Some(ProjectScope::Selected),
                enabled_project_ids: Some(vec!["proj-1".into()]),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(created.token_configured);
        assert!(created.enabled);

        // 令牌绝不落入 SQLite
        let raw = store
            .lock()
            .unwrap()
            .meta_get(META_CUSTOM_CONNECTORS)
            .unwrap()
            .unwrap();
        assert!(!raw.contains("secret-token-xyz-999"));

        // 测试连接成功并发现 2 个工具
        let test = svc.test_connection(&created.id).await.unwrap();
        assert!(test.ok, "msg={}", test.message);
        assert_eq!(test.server_name.as_deref(), Some("mock-custom-mcp"));
        assert_eq!(test.tools.len(), 2);

        // 仅对 proj-1 挂载，不对 proj-2 挂载
        assert!(svc.prepare_for_project(Some("proj-2")).is_empty());
        let mounted = svc.ensure_mcp_endpoints("task-1", Some("proj-1")).await;
        assert_eq!(mounted.len(), 1);
        let relay_url = mounted[0].url.clone();

        // 通过本机回环调用 tools/call（由 Runner 注入系统凭据库中的 Bearer 令牌）
        let resp: Value = reqwest::Client::new()
            .post(&relay_url)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": { "name": "list_issues", "arguments": {} }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            resp.pointer("/result/content/0/text").and_then(Value::as_str),
            Some("called:list_issues")
        );

        // 停用后立即不再为项目准备，且回环端点失效
        svc.set_enabled(&created.id, false).await.unwrap();
        assert!(svc.prepare_for_project(Some("proj-1")).is_empty());

        // 编辑改名并重新启用
        let edited = svc
            .save(SaveConnectorRequest {
                id: Some(created.id.clone()),
                name: Some("工单中心".into()),
                enabled: Some(true),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(edited.name, "工单中心");
        assert!(edited.token_configured);

        // 删除后列表为空且凭据清除
        svc.delete(&created.id).await.unwrap();
        assert!(svc.list().is_empty());
        assert!(svc.backend.load(&created.id).unwrap().is_none());

        srv.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn custom_stdio_connector_test_and_bridge_with_keyring_env() {
        let (store, _grafana, svc) = make_service();
        let dir = std::env::temp_dir().join(format!("dp-stdio-mcp-{}", ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("mock_mcp.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","serverInfo":{"name":"stdio-mock","version":"0.1"},"capabilities":{"tools":{}}}}\n'
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo_env","description":"read-only echo","annotations":{"readOnlyHint":true}}]}}\n'
      ;;
    *'"method":"tools/call"'*)
      if [ "$MY_STDIO_SECRET" = "top-secret-42" ]; then
        printf '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"env_ok"}],"isError":false}}\n'
      else
        printf '{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"env_missing"}],"isError":true}}\n'
      fi
      ;;
  esac
done
"#,
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let created = svc
            .save(SaveConnectorRequest {
                name: Some("本地 Stdio 工具".into()),
                enabled: Some(true),
                transport: Some(ConnectorTransport::McpStdio),
                command: Some(script.to_string_lossy().to_string()),
                auth_mode: Some(ConnectorAuthMode::Keyring),
                token_env_var: Some("MY_STDIO_SECRET".into()),
                token: Some("top-secret-42".into()),
                project_scope: Some(ProjectScope::All),
                ..Default::default()
            })
            .await
            .unwrap();

        let raw = store
            .lock()
            .unwrap()
            .meta_get(META_CUSTOM_CONNECTORS)
            .unwrap()
            .unwrap();
        assert!(!raw.contains("top-secret-42"));

        let test = svc.test_connection(&created.id).await.unwrap();
        assert!(test.ok, "msg={}", test.message);
        assert_eq!(test.server_name.as_deref(), Some("stdio-mock"));
        assert_eq!(test.tools.len(), 1);

        let mounted = svc.ensure_mcp_endpoints("task-stdio", None).await;
        assert_eq!(mounted.len(), 1);
        let bridge_url = mounted[0].url.clone();

        let client = reqwest::Client::new();
        let init: Value = client
            .post(&bridge_url)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(init.pointer("/result/serverInfo/name").and_then(Value::as_str), Some("stdio-mock"));

        let call: Value = client
            .post(&bridge_url)
            .json(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"echo_env","arguments":{}}}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(call.pointer("/result/content/0/text").and_then(Value::as_str), Some("env_ok"));

        svc.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn connectors_prepare_and_tools_are_sorted_and_share_deterministic_url() {
        let (_store, _grafana, svc) = make_service();
        let now = ids::now_ms();
        let list = vec![
            ConnectorConfig {
                id: "conn-z".into(),
                name: "Zeta 平台".into(),
                server_name: "zeta_api".into(),
                enabled: true,
                transport: ConnectorTransport::McpHttp,
                url: "https://zeta.example.com/mcp".into(),
                command: String::new(),
                args: vec![],
                auth_mode: ConnectorAuthMode::None,
                token_env_var: String::new(),
                readonly_only: true,
                project_scope: ProjectScope::All,
                enabled_project_ids: vec![],
                discovered_tools: vec![
                    ConnectorToolInfo { name: "z_read".into(), description: String::new(), read_only: true, reason: String::new() },
                    ConnectorToolInfo { name: "a_read".into(), description: String::new(), read_only: true, reason: String::new() },
                    ConnectorToolInfo { name: "m_write".into(), description: String::new(), read_only: false, reason: String::new() },
                ],
                last_checked_at: Some(now),
                last_error: None,
                legacy_source: None,
                created_at: now,
                updated_at: now,
            },
            ConnectorConfig {
                id: "conn-a".into(),
                name: "Alpha 平台".into(),
                server_name: "alpha_api".into(),
                enabled: true,
                transport: ConnectorTransport::McpHttp,
                url: "https://alpha.example.com/mcp".into(),
                command: String::new(),
                args: vec![],
                auth_mode: ConnectorAuthMode::None,
                token_env_var: String::new(),
                readonly_only: true,
                project_scope: ProjectScope::All,
                enabled_project_ids: vec![],
                discovered_tools: vec![
                    ConnectorToolInfo { name: "get_info".into(), description: String::new(), read_only: true, reason: String::new() },
                ],
                last_checked_at: Some(now),
                last_error: None,
                legacy_source: None,
                created_at: now,
                updated_at: now,
            },
        ];
        svc.store_configs(&list).unwrap();

        // 1. prepare_for_project 按 (server_name, id) 排序，只读工具列表按 ASCII 字典序排序
        let prepared = svc.prepare_for_project(Some("proj-1"));
        let names: Vec<&str> = prepared.iter().map(|c| c.server_name.as_str()).collect();
        assert_eq!(names, vec!["alpha_api", "zeta_api"]);
        assert_eq!(prepared[1].allowed_tools, vec!["a_read", "z_read"]);

        // 2. developer_instructions_for 同样按排序输出
        let instr = svc.developer_instructions_for(Some("proj-1")).unwrap();
        assert!(instr.find("alpha_api").unwrap() < instr.find("zeta_api").unwrap());
        assert!(instr.find("`a_read`").unwrap() < instr.find("`z_read`").unwrap());

        // 3. 跨不同任务复用完全相同的单端口与确定性 URL（不含 task_id）
        let m1 = svc.ensure_mcp_endpoints("task-1", Some("proj-1")).await;
        let m2 = svc.ensure_mcp_endpoints("task-2", Some("proj-1")).await;
        assert_eq!(m1.len(), 2);
        assert_eq!(m1[0].url, m2[0].url);
        assert_eq!(m1[1].url, m2[1].url);
        assert!(m1[0].url.contains("/mcp/conn/"));
        assert!(!m1[0].url.contains("task-1"));
        // 两个连接器共用同一回环端口
        let port0 = url::Url::parse(&m1[0].url).unwrap().port();
        let port1 = url::Url::parse(&m1[1].url).unwrap().port();
        assert_eq!(port0, port1);

        svc.shutdown().await;
    }
}
