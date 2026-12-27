//! Grafana / Loki 只读日志连接器（v2-rust）。
//!
//! 设计定位与安全边界：
//! - 默认关闭；在「设置 → 连接器 → Grafana」配置地址、只读令牌与 Loki 数据源后开启。
//! - **地址 + 只读令牌统一存于系统凭据库（macOS 钥匙串 / Windows 凭据管理器 / Linux 密钥环）**，
//!   绝不写入 SQLite `devpulse.db` 或任何明文文件，不降级明文落盘，不进入同步日志。
//! - **L2 按需检索口径，绝不预塞上下文**：派活时不预先拉取或拼接日志，仅挂载本机回环只读 MCP
//!   （`devpulse_grafana`）并附简短按需使用指引；Agent 仅在排查故障或验证运行态时按需调用
//!   `loki_list_labels` / `loki_label_values` / `loki_query_logs`，受条数、时间窗与 Token 预算硬限。

pub mod loki;
pub mod mcp;
pub mod secrets;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use devpulse_core::{Store, ids};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use self::loki::{
    DEFAULT_MAX_LINES, DEFAULT_MAX_WINDOW_MINUTES, DEFAULT_WINDOW_MINUTES, GrafanaDatasource,
    LokiQueryLimits, is_valid_datasource_uid,
};
#[cfg(test)]
use self::secrets::InMemoryCredentialBackend;
#[cfg(not(test))]
use self::secrets::SystemCredentialBackend;
use self::secrets::{
    CredentialBackend, GrafanaCredentials, redact_grafana_text, sanitize_grafana_url,
};

pub(crate) const META_GRAFANA_CONFIG: &str = "grafana_loki_config";
pub const GRAFANA_MCP_SERVER_NAME: &str = "devpulse_grafana";

/// 单次 L2 日志检索回调数据（仅元数据，不含原始日志正文）。
#[derive(Debug, Clone)]
pub struct GrafanaQueryAudit {
    pub task_id: String,
    pub datasource_name: String,
    pub query: String,
    pub window_minutes: u64,
    pub returned_lines: usize,
    pub truncated: bool,
    pub estimated_tokens: usize,
}

pub type QueryCallback = Arc<dyn Fn(GrafanaQueryAudit) + Send + Sync>;

/// 存于本地 SQLite `meta` 表的非敏感配置（绝不包含 Grafana 地址或只读令牌，不进同步日志）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrafanaConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub datasource_uid: String,
    #[serde(default)]
    pub datasource_name: String,
    #[serde(default)]
    pub discovered_datasources: Vec<GrafanaDatasource>,
    /// 可选项目范围：为空表示对全部任务生效；非空时仅对勾选项目生效。
    #[serde(default)]
    pub enabled_project_ids: Vec<String>,
    #[serde(default = "default_window_minutes")]
    pub default_window_minutes: u64,
    #[serde(default = "default_max_window_minutes")]
    pub max_window_minutes: u64,
    #[serde(default = "default_max_lines")]
    pub max_lines: usize,
    #[serde(default)]
    pub last_checked_at: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
}

fn default_window_minutes() -> u64 {
    DEFAULT_WINDOW_MINUTES
}

fn default_max_window_minutes() -> u64 {
    DEFAULT_MAX_WINDOW_MINUTES
}

fn default_max_lines() -> usize {
    DEFAULT_MAX_LINES
}

impl Default for GrafanaConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            datasource_uid: String::new(),
            datasource_name: String::new(),
            discovered_datasources: Vec::new(),
            enabled_project_ids: Vec::new(),
            default_window_minutes: DEFAULT_WINDOW_MINUTES,
            max_window_minutes: DEFAULT_MAX_WINDOW_MINUTES,
            max_lines: DEFAULT_MAX_LINES,
            last_checked_at: None,
            last_error: None,
        }
    }
}

impl GrafanaConfig {
    pub fn limits(&self) -> LokiQueryLimits {
        LokiQueryLimits::clamped(
            self.default_window_minutes,
            self.max_window_minutes,
            self.max_lines,
        )
    }

    pub fn matches_project(&self, project_id: Option<&str>) -> bool {
        if self.enabled_project_ids.is_empty() {
            return true;
        }
        let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        self.enabled_project_ids.iter().any(|id| id == pid)
    }
}

/// 返回给桌面 UI 的安全配置视图（绝不回传只读令牌明文）。
#[derive(Debug, Clone, Serialize)]
pub struct GrafanaConfigView {
    pub enabled: bool,
    pub url: String,
    pub token_configured: bool,
    pub credential_backend: &'static str,
    pub credential_backend_label: &'static str,
    pub credential_error: Option<String>,
    pub datasource_uid: String,
    pub datasource_name: String,
    pub discovered_datasources: Vec<GrafanaDatasource>,
    pub enabled_project_ids: Vec<String>,
    pub default_window_minutes: u64,
    pub max_window_minutes: u64,
    pub max_lines: usize,
    pub last_checked_at: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Clone, Deserialize, Default)]
pub struct SaveGrafanaConfig {
    pub enabled: Option<bool>,
    pub url: Option<String>,
    /// 传入非空字符串时写入系统凭据库；地址不变且传 None 或空串时保留已有令牌（除非 `clear_token: true`）。
    pub token: Option<String>,
    #[serde(default)]
    pub clear_token: bool,
    pub datasource_uid: Option<String>,
    pub datasource_name: Option<String>,
    pub enabled_project_ids: Option<Vec<String>>,
    pub default_window_minutes: Option<u64>,
    pub max_window_minutes: Option<u64>,
    pub max_lines: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GrafanaTestResult {
    pub ok: bool,
    pub message: String,
    pub latency_ms: u64,
    pub datasources: Vec<GrafanaDatasource>,
    pub selected_uid: Option<String>,
    pub selected_name: Option<String>,
    pub sample_labels: Vec<String>,
}

/// 单个任务/线程的 Grafana L2 注入规格（绝不含凭据明文）。
pub struct GrafanaThreadInjection {
    pub developer_instructions: String,
    pub fingerprint: String,
}

pub(super) struct ActiveTarget {
    pub creds: GrafanaCredentials,
    pub datasource_uid: String,
    pub datasource_name: String,
    pub limits: LokiQueryLimits,
}

pub struct GrafanaService {
    store: Arc<Mutex<Store>>,
    backend: Arc<dyn CredentialBackend>,
    creds_cache: Mutex<Option<Option<GrafanaCredentials>>>,
    http: reqwest::Client,
    gateway: Arc<crate::mcp_loopback::LoopbackMcpGateway>,
    owns_gateway: bool,
    endpoints: tokio::sync::Mutex<HashMap<String, mcp::EndpointHandle>>,
    on_query: Mutex<Option<QueryCallback>>,
}

impl GrafanaService {
    pub fn new(store: Arc<Mutex<Store>>) -> Self {
        #[cfg(test)]
        let backend: Arc<dyn CredentialBackend> = Arc::new(InMemoryCredentialBackend::new());
        #[cfg(not(test))]
        let backend: Arc<dyn CredentialBackend> = Arc::new(SystemCredentialBackend::default());
        Self::with_backend(store, backend)
    }

    pub fn with_gateway(
        store: Arc<Mutex<Store>>,
        gateway: Arc<crate::mcp_loopback::LoopbackMcpGateway>,
    ) -> Self {
        #[cfg(test)]
        let backend: Arc<dyn CredentialBackend> = Arc::new(InMemoryCredentialBackend::new());
        #[cfg(not(test))]
        let backend: Arc<dyn CredentialBackend> = Arc::new(SystemCredentialBackend::default());
        Self::with_backend_and_gateway(store, backend, gateway, false)
    }

    pub fn with_backend(store: Arc<Mutex<Store>>, backend: Arc<dyn CredentialBackend>) -> Self {
        Self::with_backend_and_gateway(
            store,
            backend,
            crate::mcp_loopback::LoopbackMcpGateway::new_ephemeral(),
            true,
        )
    }

    pub fn with_backend_and_gateway(
        store: Arc<Mutex<Store>>,
        backend: Arc<dyn CredentialBackend>,
        gateway: Arc<crate::mcp_loopback::LoopbackMcpGateway>,
        owns_gateway: bool,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(18))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("DevPulse/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("reqwest client");
        Self {
            store,
            backend,
            creds_cache: Mutex::new(None),
            http,
            gateway,
            owns_gateway,
            endpoints: tokio::sync::Mutex::new(HashMap::new()),
            on_query: Mutex::new(None),
        }
    }

    pub fn set_query_callback(&self, cb: QueryCallback) {
        *self.on_query.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    pub(super) fn notify_query(&self, audit: GrafanaQueryAudit) {
        let cb = self.on_query.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(f) = cb {
            f(audit);
        }
    }

    fn lock_store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn load_config(&self) -> GrafanaConfig {
        self.lock_store()
            .meta_get(META_GRAFANA_CONFIG)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<GrafanaConfig>(&raw).ok())
            .unwrap_or_default()
    }

    fn store_config(&self, cfg: &GrafanaConfig) -> Result<(), String> {
        let raw = serde_json::to_string(cfg).map_err(|e| format!("编码 Grafana 配置失败：{e}"))?;
        self.lock_store()
            .meta_set(META_GRAFANA_CONFIG, Some(&raw))
            .map_err(|e| format!("保存 Grafana 配置失败：{e}"))
    }

    fn load_credentials(&self) -> Result<Option<GrafanaCredentials>, String> {
        if let Some(cached) = self.creds_cache.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            return Ok(cached);
        }
        let loaded = self.backend.load()?;
        *self.creds_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(loaded.clone());
        Ok(loaded)
    }

    fn save_credentials(&self, creds: &GrafanaCredentials) -> Result<(), String> {
        if creds.is_empty() {
            self.backend.delete()?;
            *self.creds_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(None);
        } else {
            self.backend.save(creds)?;
            *self.creds_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(Some(creds.clone()));
        }
        Ok(())
    }

    pub fn config_view(&self) -> GrafanaConfigView {
        let cfg = self.load_config();
        let (creds, cred_err) = match self.load_credentials() {
            Ok(c) => (c.unwrap_or_default(), None),
            Err(e) => (GrafanaCredentials::default(), Some(e)),
        };
        self.build_view(&cfg, &creds, cred_err)
    }

    /// 检查本机是否已有旧版 Grafana/Loki 配置或凭据（用于迁移判定，未配置时返回 false）。
    pub fn has_configured_legacy(&self) -> bool {
        let cfg = self.load_config();
        if cfg.enabled || !cfg.datasource_uid.trim().is_empty() || !cfg.discovered_datasources.is_empty() {
            return true;
        }
        matches!(self.load_credentials(), Ok(Some(c)) if !c.is_empty())
    }

    /// 彻底清除 Grafana/Loki 配置、系统凭据库凭据与活跃回环端点（删除已迁移条目时调用）。
    pub async fn clear_all(&self) -> Result<(), String> {
        self.save_credentials(&GrafanaCredentials::default())?;
        self.lock_store()
            .meta_set(META_GRAFANA_CONFIG, None)
            .map_err(|e| format!("清除 Grafana 配置失败：{e}"))?;
        self.shutdown().await;
        Ok(())
    }

    fn build_view(
        &self,
        cfg: &GrafanaConfig,
        creds: &GrafanaCredentials,
        credential_error: Option<String>,
    ) -> GrafanaConfigView {
        let limits = cfg.limits();
        GrafanaConfigView {
            enabled: cfg.enabled,
            url: creds.url.clone(),
            token_configured: creds.has_token(),
            credential_backend: self.backend.backend_name(),
            credential_backend_label: self.backend.backend_label(),
            credential_error,
            datasource_uid: cfg.datasource_uid.clone(),
            datasource_name: cfg.datasource_name.clone(),
            discovered_datasources: cfg.discovered_datasources.clone(),
            enabled_project_ids: cfg.enabled_project_ids.clone(),
            default_window_minutes: limits.default_window_minutes,
            max_window_minutes: limits.max_window_minutes,
            max_lines: limits.max_lines,
            last_checked_at: cfg.last_checked_at,
            last_error: cfg.last_error.clone(),
        }
    }

    pub fn save_config(&self, req: SaveGrafanaConfig) -> Result<GrafanaConfigView, String> {
        let mut cfg = self.load_config();
        let mut creds = self.load_credentials()?.unwrap_or_default();
        let mut creds_dirty = false;

        if let Some(url_raw) = req.url {
            let trimmed = url_raw.trim();
            if trimmed.is_empty() {
                if !creds.url.is_empty() {
                    creds.url.clear();
                    creds_dirty = true;
                }
                cfg.discovered_datasources.clear();
                cfg.datasource_uid.clear();
                cfg.datasource_name.clear();
                cfg.last_checked_at = None;
                cfg.last_error = None;
            } else {
                let clean = sanitize_grafana_url(trimmed)?;
                if clean != creds.url {
                    creds.url = clean;
                    creds_dirty = true;
                    cfg.discovered_datasources.clear();
                    cfg.last_checked_at = None;
                    cfg.last_error = None;
                }
            }
        }

        if creds_dirty && creds.has_token() && !req.clear_token
            && req.token.as_deref().is_none_or(|t| t.trim().is_empty())
        {
            return Err("Grafana 地址已更改，请重新输入新地址的只读令牌，或先清除旧令牌".into());
        }
        if req.clear_token {
            if !creds.token.is_empty() {
                creds.token.clear();
                creds_dirty = true;
            }
            cfg.last_checked_at = None;
            cfg.last_error = None;
            if req.enabled.is_none() {
                cfg.enabled = false;
            }
        } else if let Some(tok) = req.token {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                creds.token = trimmed.to_string();
                creds_dirty = true;
                cfg.last_error = None;
            }
        }

        if let Some(uid_raw) = req.datasource_uid {
            let uid = uid_raw.trim();
            if uid.is_empty() {
                cfg.datasource_uid.clear();
                cfg.datasource_name.clear();
            } else {
                if !is_valid_datasource_uid(uid) {
                    return Err("Loki 数据源 UID 仅允许字母、数字、连字符、下划线与点".into());
                }
                cfg.datasource_uid = uid.to_string();
                if let Some(found) = cfg.discovered_datasources.iter().find(|d| d.uid == uid) {
                    cfg.datasource_name = found.name.clone();
                } else if let Some(ref name) = req.datasource_name
                    && !name.trim().is_empty()
                {
                    cfg.datasource_name = name.trim().to_string();
                } else {
                    cfg.datasource_name = uid.to_string();
                }
            }
        } else if let Some(name) = req.datasource_name {
            cfg.datasource_name = name.trim().to_string();
        }

        if let Some(ids) = req.enabled_project_ids {
            let mut seen = HashSet::new();
            cfg.enabled_project_ids = ids
                .into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty() && seen.insert(s.clone()))
                .collect();
        }

        if let Some(max_w) = req.max_window_minutes {
            cfg.max_window_minutes = max_w;
        }
        if let Some(def_w) = req.default_window_minutes {
            cfg.default_window_minutes = def_w;
        }
        if let Some(max_l) = req.max_lines {
            cfg.max_lines = max_l;
        }
        let limits = cfg.limits();
        cfg.default_window_minutes = limits.default_window_minutes;
        cfg.max_window_minutes = limits.max_window_minutes;
        cfg.max_lines = limits.max_lines;

        if let Some(enabled) = req.enabled {
            cfg.enabled = enabled;
        }

        if cfg.enabled {
            if creds.url.trim().is_empty() {
                return Err("开启 Grafana 前请填写有效的 Grafana 地址（http:// 或 https://）".into());
            }
            if !creds.has_token() {
                return Err("开启 Grafana 前请填写只读令牌（将安全存入系统凭据库）".into());
            }
            if cfg.datasource_uid.trim().is_empty() {
                return Err("开启 Grafana 前请先测试连接并选择 Loki 数据源".into());
            }
        }

        if creds_dirty {
            self.save_credentials(&creds)?;
        }
        self.store_config(&cfg)?;
        Ok(self.build_view(&cfg, &creds, None))
    }

    /// 测试 Grafana 连通性、枚举所有 Loki 数据源并在选定数据源上验证只读标签查询。
    pub async fn test_connection(&self) -> Result<GrafanaTestResult, String> {
        let mut cfg = self.load_config();
        let creds = self.load_credentials()?.unwrap_or_default();
        if creds.url.trim().is_empty() {
            return Err("请先填写 Grafana 地址".into());
        }
        if !creds.has_token() {
            return Err("请先填写 Grafana 只读令牌".into());
        }
        let started = Instant::now();
        let timeout = Duration::from_secs(12);

        match loki::discover_loki_datasources(&self.http, &creds.url, &creds.token, timeout).await {
            Ok(datasources) => {
                let latency_ms = started.elapsed().as_millis() as u64;
                cfg.discovered_datasources = datasources.clone();

                // 若当前尚未选择数据源，或已选数据源不在新列表但列表非空且非手动覆盖，自动选默认/首个 Loki 数据源
                if cfg.datasource_uid.trim().is_empty()
                    && let Some(first) = datasources.first()
                {
                    cfg.datasource_uid = first.uid.clone();
                    cfg.datasource_name = first.name.clone();
                } else if let Some(matched) = datasources.iter().find(|d| d.uid == cfg.datasource_uid) {
                    cfg.datasource_name = matched.name.clone();
                }

                let mut sample_labels = Vec::new();
                let mut probe_err: Option<String> = None;
                if !cfg.datasource_uid.trim().is_empty() {
                    match loki::probe_loki_datasource(
                        &self.http,
                        &creds.url,
                        &creds.token,
                        &cfg.datasource_uid,
                        ids::now_ms(),
                        timeout,
                    )
                    .await
                    {
                        Ok(labels) => sample_labels = labels,
                        Err(e) => probe_err = Some(e),
                    }
                }

                cfg.last_checked_at = Some(ids::now_ms());
                cfg.last_error = probe_err.clone();
                self.merge_probe(&cfg)?;

                let selected_uid = (!cfg.datasource_uid.is_empty()).then(|| cfg.datasource_uid.clone());
                let selected_name = (!cfg.datasource_name.is_empty()).then(|| cfg.datasource_name.clone());

                if let Some(err) = probe_err {
                    return Ok(GrafanaTestResult {
                        ok: false,
                        message: format!(
                            "已发现 {} 个 Loki 数据源，但探测 `{}` 失败：{err}",
                            datasources.len(),
                            cfg.datasource_name
                        ),
                        latency_ms,
                        datasources,
                        selected_uid,
                        selected_name,
                        sample_labels: Vec::new(),
                    });
                }

                let message = if datasources.is_empty() {
                    if cfg.datasource_uid.is_empty() {
                        "连接成功，但未在 Grafana 中发现 type=loki 的数据源（也可手动填写数据源 UID）".into()
                    } else {
                        format!(
                            "连接成功，Loki 数据源 `{}` 可用（发现 {} 个标签）",
                            cfg.datasource_name,
                            sample_labels.len()
                        )
                    }
                } else {
                    format!(
                        "连接成功：发现 {} 个 Loki 数据源，当前 `{}` 可用（近 15 分钟 {} 个标签）",
                        datasources.len(),
                        cfg.datasource_name,
                        sample_labels.len()
                    )
                };

                Ok(GrafanaTestResult {
                    ok: true,
                    message,
                    latency_ms,
                    datasources,
                    selected_uid,
                    selected_name,
                    sample_labels,
                })
            }
            Err(raw_err) => {
                let clean = redact_grafana_text(&raw_err, Some(&creds.token), Some(&creds.url));
                cfg.last_checked_at = Some(ids::now_ms());
                cfg.last_error = Some(clean.clone());
                let _ = self.merge_probe(&cfg);
                Ok(GrafanaTestResult {
                    ok: false,
                    message: clean,
                    latency_ms: started.elapsed().as_millis() as u64,
                    datasources: Vec::new(),
                    selected_uid: None,
                    selected_name: None,
                    sample_labels: Vec::new(),
                })
            }
        }
    }

    fn merge_probe(&self, probe: &GrafanaConfig) -> Result<(), String> {
        let mut db = self.lock_store();
        let mut current: GrafanaConfig = db
            .meta_get(META_GRAFANA_CONFIG)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        current.discovered_datasources.clone_from(&probe.discovered_datasources);
        if current.datasource_uid.trim().is_empty() && !probe.datasource_uid.trim().is_empty() {
            current.datasource_uid.clone_from(&probe.datasource_uid);
            current.datasource_name.clone_from(&probe.datasource_name);
        } else if let Some(m) = current
            .discovered_datasources
            .iter()
            .find(|d| d.uid == current.datasource_uid)
        {
            current.datasource_name = m.name.clone();
        }
        current.last_checked_at = probe.last_checked_at;
        current.last_error.clone_from(&probe.last_error);
        let raw = serde_json::to_string(&current).map_err(|e| e.to_string())?;
        db.meta_set(META_GRAFANA_CONFIG, Some(&raw))
            .map_err(|e| e.to_string())
    }

    pub(super) fn resolve_active_target(&self, project_id: Option<&str>) -> Option<ActiveTarget> {
        let cfg = self.load_config();
        if !cfg.enabled || !cfg.matches_project(project_id) || !is_valid_datasource_uid(&cfg.datasource_uid) {
            return None;
        }
        let creds = self.load_credentials().ok().flatten()?;
        if creds.url.trim().is_empty() || !creds.has_token() {
            return None;
        }
        let ds_name = if cfg.datasource_name.trim().is_empty() {
            cfg.datasource_uid.clone()
        } else {
            cfg.datasource_name.clone()
        };
        Some(ActiveTarget {
            creds,
            datasource_uid: cfg.datasource_uid.clone(),
            datasource_name: ds_name,
            limits: cfg.limits(),
        })
    }

    /// 按任务/项目生成 Grafana/Loki L2 注入规格；开关关闭、凭据不全或不在项目范围内时返回 `None`（零注入）。
    pub fn prepare_for_project(&self, project_id: Option<&str>) -> Option<GrafanaThreadInjection> {
        let target = self.resolve_active_target(project_id)?;
        let mut h = Sha256::new();
        h.update(target.creds.url.as_bytes());
        h.update(b"\0");
        h.update(target.datasource_uid.as_bytes());
        h.update(b"\0");
        h.update(target.limits.default_window_minutes.to_le_bytes());
        h.update(target.limits.max_window_minutes.to_le_bytes());
        h.update((target.limits.max_lines as u64).to_le_bytes());
        let fingerprint = hex::encode(h.finalize());
        let developer_instructions =
            build_developer_instructions(&target.datasource_name, &target.datasource_uid, target.limits);
        Some(GrafanaThreadInjection {
            developer_instructions,
            fingerprint,
        })
    }

    /// 供 `Engine::instructions_for()` 使用；未启用或配置不全时返回 `None`（绝不预塞日志正文）。
    pub fn developer_instructions_for(&self, project_id: Option<&str>) -> Option<String> {
        self.prepare_for_project(project_id)
            .map(|i| i.developer_instructions)
    }
}

fn build_developer_instructions(
    datasource_name: &str,
    datasource_uid: &str,
    limits: LokiQueryLimits,
) -> String {
    format!(
        "## 可选外部数据源：Grafana / Loki 日志（L2 按需只读检索，服务名：`{GRAFANA_MCP_SERVER_NAME}`）\n\
         - 当前数据源：`{datasource_name}`（UID：`{datasource_uid}`）。工作台**不预塞**任何日志到上下文，仅在你排查报错、定位线上/测试异常或验证运行态行为确实需要日志时按需调用只读工具。\n\
         - 可用只读工具：`loki_list_labels`（先看可用标签）、`loki_label_values`（查服务/环境取值）、`loki_query_logs`（按 LogQL 查日志）。\n\
         - **环境对齐与禁默认生产**：查询日志必须与提单/胶囊指定的目标环境一致（如 `test` 单据只查 `env=\"test\"`，严禁默认查询生产环境 `prod`）；未指明环境时先向提单人确认。\n\
         - **L2 检索约束**：默认回看 {} 分钟，单次硬限最多 {} 条、最大时间窗 {} 分钟且受 Token 预算截断；请先用标签选择器与关键词过滤缩小范围（如 `{{service=\"...\", env=\"test\"}} |= \"error\"`），勿拉取全量无关日志。\n\
         - 若 Grafana/Loki 不可达、鉴权失败或无相关日志，请直接基于本地代码与知识库继续完成任务，不要阻塞。",
        limits.default_window_minutes, limits.max_lines, limits.max_window_minutes
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{Path as AxumPath, Query};
    use axum::http::HeaderMap;
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn spawn_mock_grafana(
        expected_token: &'static str,
        forbid_datasources_api: bool,
        log_count: usize,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();

        let app = Router::new()
            .route(
                "/api/datasources",
                get(move |headers: HeaderMap| async move {
                    if headers.get("authorization").and_then(|v| v.to_str().ok())
                        != Some(&format!("Bearer {expected_token}"))
                    {
                        return (axum::http::StatusCode::UNAUTHORIZED, Json(json!({"message":"unauthorized"})));
                    }
                    if forbid_datasources_api {
                        return (axum::http::StatusCode::FORBIDDEN, Json(json!({"message":"forbidden"})));
                    }
                    (
                        axum::http::StatusCode::OK,
                        Json(json!([
                            {"id": 1, "uid": "prom-1", "name": "Prometheus", "type": "prometheus", "isDefault": true},
                            {"id": 2, "uid": "loki-prod", "name": "Loki Prod", "type": "loki", "isDefault": true},
                            {"id": 3, "uid": "loki-test", "name": "Loki Test", "type": "loki", "isDefault": false}
                        ])),
                    )
                }),
            )
            .route(
                "/api/frontend/settings",
                get(move |headers: HeaderMap| async move {
                    if headers.get("authorization").and_then(|v| v.to_str().ok())
                        != Some(&format!("Bearer {expected_token}"))
                    {
                        return (axum::http::StatusCode::UNAUTHORIZED, Json(json!({"message":"unauthorized"})));
                    }
                    (
                        axum::http::StatusCode::OK,
                        Json(json!({
                            "datasources": {
                                "Loki Viewer": {"id": 9, "uid": "loki-viewer", "name": "Loki Viewer", "type": "loki", "isDefault": true}
                            }
                        })),
                    )
                }),
            )
            .route(
                "/api/datasources/proxy/uid/{uid}/loki/api/v1/labels",
                get(move |headers: HeaderMap, AxumPath(_uid): AxumPath<String>| async move {
                    if headers.get("authorization").and_then(|v| v.to_str().ok())
                        != Some(&format!("Bearer {expected_token}"))
                    {
                        return (axum::http::StatusCode::UNAUTHORIZED, Json(json!({"status":"error"})));
                    }
                    (
                        axum::http::StatusCode::OK,
                        Json(json!({"status":"success","data":["app","env","level","service"]})),
                    )
                }),
            )
            .route(
                "/api/datasources/proxy/uid/{uid}/loki/api/v1/label/{name}/values",
                get(move |headers: HeaderMap, AxumPath((_uid, name)): AxumPath<(String, String)>| async move {
                    if headers.get("authorization").and_then(|v| v.to_str().ok())
                        != Some(&format!("Bearer {expected_token}"))
                    {
                        return (axum::http::StatusCode::UNAUTHORIZED, Json(json!({"status":"error"})));
                    }
                    let vals = if name == "service" {
                        vec!["order-api", "pay-worker"]
                    } else {
                        vec!["prod", "test"]
                    };
                    (
                        axum::http::StatusCode::OK,
                        Json(json!({"status":"success","data": vals})),
                    )
                }),
            )
            .route(
                "/api/datasources/proxy/uid/{uid}/loki/api/v1/query_range",
                get(
                    move |headers: HeaderMap,
                          AxumPath(_uid): AxumPath<String>,
                          Query(q): Query<HashMap<String, String>>| {
                        let hits_inner = hits_clone.clone();
                        async move {
                            hits_inner.fetch_add(1, Ordering::SeqCst);
                            if headers.get("authorization").and_then(|v| v.to_str().ok())
                                != Some(&format!("Bearer {expected_token}"))
                            {
                                return (axum::http::StatusCode::UNAUTHORIZED, Json(json!({"status":"error"})));
                            }
                            let lim = q
                                .get("limit")
                                .and_then(|s| s.parse::<usize>().ok())
                                .unwrap_or(50)
                                .min(log_count);
                            let base_ns: i128 = 1_798_000_000_000_000_000;
                            let values: Vec<Value> = (0..lim)
                                .map(|i| {
                                    let ts = (base_ns - (i as i128) * 1_000_000_000).to_string();
                                    let line = format!(
                                        "ERROR #{i} order timeout while calling payment gateway Bearer {expected_token} detail={}",
                                        "x".repeat(160)
                                    );
                                    json!([ts, line])
                                })
                                .collect();
                            (
                                axum::http::StatusCode::OK,
                                Json(json!({
                                    "status": "success",
                                    "data": {
                                        "resultType": "streams",
                                        "result": [{
                                            "stream": {"service": "order-api", "env": "prod", "level": "error"},
                                            "values": values
                                        }]
                                    }
                                })),
                            )
                        }
                    },
                ),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}"), hits, handle)
    }

    #[test]
    fn default_off_and_credentials_never_persisted_in_sqlite() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let svc = GrafanaService::with_backend(store.clone(), Arc::new(InMemoryCredentialBackend::new()));

        let view = svc.config_view();
        assert!(!view.enabled);
        assert!(view.url.is_empty());
        assert!(!view.token_configured);
        assert!(svc.prepare_for_project(Some("proj-a")).is_none());
        assert!(svc.developer_instructions_for(Some("proj-a")).is_none());

        // 开启时缺少地址/令牌/数据源应报错
        assert!(svc.save_config(SaveGrafanaConfig { enabled: Some(true), ..Default::default() }).is_err());

        // 保存地址+令牌+数据源并启用
        let saved = svc
            .save_config(SaveGrafanaConfig {
                enabled: Some(true),
                url: Some("https://user:pass@grafana.internal/".into()),
                token: Some("glsa_super_secret_readonly_token".into()),
                datasource_uid: Some("loki-prod".into()),
                datasource_name: Some("Loki Prod".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(saved.enabled);
        assert_eq!(saved.url, "https://grafana.internal");
        assert!(saved.token_configured);

        for url in ["https://other.internal", "", "http://grafana.internal"] {
            assert!(svc.save_config(SaveGrafanaConfig {
                url: Some(url.into()), ..Default::default()
            }).is_err());
            assert_eq!(svc.config_view().url, saved.url);
        }

        // SQLite meta 中绝不能出现地址或只读令牌明文
        let raw_meta = store.lock().unwrap().meta_get(META_GRAFANA_CONFIG).unwrap().unwrap();
        assert!(!raw_meta.contains("glsa_super_secret_readonly_token"));
        assert!(!raw_meta.contains("grafana.internal"));

        // 指引仅含 L2 按需工具说明，不含令牌与预塞日志
        let instr = svc.developer_instructions_for(Some("proj-a")).unwrap();
        assert!(instr.contains("devpulse_grafana"));
        assert!(instr.contains("不预塞"));
        assert!(!instr.contains("glsa_super_secret_readonly_token"));

        // 清除令牌后自动关闭且停止注入
        let cleared = svc
            .save_config(SaveGrafanaConfig {
                clear_token: true,
                ..Default::default()
            })
            .unwrap();
        assert!(!cleared.enabled);
        assert!(!cleared.token_configured);
        assert!(svc.prepare_for_project(Some("proj-a")).is_none());
    }

    #[tokio::test]
    async fn discovers_datasources_and_serves_readonly_l2_mcp_with_caps_and_redaction() {
        let token = "glsa_mock_readonly_token_987654";
        let (base_url, hits, server) = spawn_mock_grafana(token, false, 180).await;

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let svc = Arc::new(GrafanaService::with_backend(
            store,
            Arc::new(InMemoryCredentialBackend::new()),
        ));

        let audits: Arc<Mutex<Vec<GrafanaQueryAudit>>> = Arc::new(Mutex::new(Vec::new()));
        let audits_cb = audits.clone();
        svc.set_query_callback(Arc::new(move |a| {
            audits_cb.lock().unwrap().push(a);
        }));

        // 先保存凭据（默认关闭），测试连接并自动拉取 Loki 数据源
        svc.save_config(SaveGrafanaConfig {
            url: Some(base_url),
            token: Some(token.into()),
            max_lines: Some(40),
            max_window_minutes: Some(60),
            default_window_minutes: Some(15),
            ..Default::default()
        })
        .unwrap();

        let test_res = svc.test_connection().await.unwrap();
        assert!(test_res.ok, "{}", test_res.message);
        assert_eq!(test_res.datasources.len(), 2); // 过滤掉了 prometheus
        assert_eq!(test_res.selected_uid.as_deref(), Some("loki-prod"));
        assert!(test_res.sample_labels.contains(&"service".to_string()));

        // 未开启开关时：零注入、零查询
        assert!(svc.ensure_mcp_url("task-1", Some("proj-a")).await.is_none());
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        // 开启开关并挂载回环 L2 MCP：仍不预查日志（hits == 0）
        svc.save_config(SaveGrafanaConfig {
            enabled: Some(true),
            ..Default::default()
        })
        .unwrap();
        let mcp_url = svc.ensure_mcp_url("task-1", Some("proj-a")).await.unwrap();
        assert_eq!(hits.load(Ordering::SeqCst), 0, "挂载 MCP 不应预拉取日志");

        let http = reqwest::Client::new();
        // tools/list 仅含 3 个只读工具
        let list_resp: Value = http
            .post(&mcp_url)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 3);
        for t in tools {
            assert_eq!(t["annotations"]["readOnlyHint"], true);
            assert_eq!(t["annotations"]["destructiveHint"], false);
        }

        // loki_list_labels
        let labels_resp: Value = http
            .post(&mcp_url)
            .json(&json!({
                "jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":"loki_list_labels","arguments":{"since_minutes":999}}
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let labels_txt = labels_resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(labels_txt.contains("`service`"));
        assert!(labels_txt.contains("已按上限 60 分钟截断"));

        // loki_label_values
        let vals_resp: Value = http
            .post(&mcp_url)
            .json(&json!({
                "jsonrpc":"2.0","id":3,"method":"tools/call",
                "params":{"name":"loki_label_values","arguments":{"label":"service"}}
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let vals_txt = vals_resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(vals_txt.contains("order-api"));

        // loki_query_logs：超限条数与时间窗自动截断，令牌自动脱敏，总 Token 受 L2 预算控制
        let query_resp: Value = http
            .post(&mcp_url)
            .json(&json!({
                "jsonrpc":"2.0","id":4,"method":"tools/call",
                "params":{
                    "name":"loki_query_logs",
                    "arguments":{
                        "query":"{service=\"order-api\"} |= \"ERROR\"",
                        "since_minutes":500,
                        "limit":500
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(query_resp["result"]["isError"], false);
        let q_txt = query_resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(q_txt.contains("时间窗已按上限 60 分钟截断"), "{q_txt}");
        assert!(q_txt.contains("条数已按上限 40 条截断"), "{q_txt}");
        assert!(!q_txt.contains(token), "日志输出绝不能泄露只读令牌");
        assert!(q_txt.contains("[REDACTED]"));
        assert!(crate::knowledge::estimate_tokens(q_txt) <= loki::DEFAULT_L2_LOG_MAX_TOKENS + 220);

        // 审计回调记录了本次按需查询元数据
        assert_eq!(audits.lock().unwrap().len(), 1);
        assert_eq!(audits.lock().unwrap()[0].task_id, "task-1");

        // 关闭连接器开关后，旧 MCP 端点后续调用立即被拒绝
        svc.save_config(SaveGrafanaConfig {
            enabled: Some(false),
            ..Default::default()
        })
        .unwrap();
        let denied: Value = http
            .post(&mcp_url)
            .json(&json!({
                "jsonrpc":"2.0","id":5,"method":"tools/call",
                "params":{"name":"loki_list_labels","arguments":{}}
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(denied["result"]["isError"], true);

        svc.shutdown().await;
        server.abort();
    }

    #[tokio::test]
    async fn viewer_token_falls_back_to_frontend_settings_when_datasources_403() {
        let token = "glsa_viewer_only_token_112233";
        let (base_url, _hits, server) = spawn_mock_grafana(token, true, 5).await;

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let svc = GrafanaService::with_backend(store, Arc::new(InMemoryCredentialBackend::new()));
        svc.save_config(SaveGrafanaConfig {
            url: Some(base_url),
            token: Some(token.into()),
            ..Default::default()
        })
        .unwrap();
        let res = svc.test_connection().await.unwrap();
        assert!(res.ok, "{}", res.message);
        assert_eq!(res.datasources.len(), 1);
        assert_eq!(res.datasources[0].uid, "loki-viewer");
        server.abort();
    }

    struct FailingCredentialBackend;
    impl CredentialBackend for FailingCredentialBackend {
        fn backend_name(&self) -> &'static str { "failing_keyring" }
        fn backend_label(&self) -> &'static str { "不可用凭据库" }
        fn load(&self) -> Result<Option<GrafanaCredentials>, String> {
            Err("系统密钥环已锁定".into())
        }
        fn save(&self, _creds: &GrafanaCredentials) -> Result<(), String> {
            Err("写入系统密钥环失败（不降级明文落盘）".into())
        }
        fn delete(&self) -> Result<(), String> {
            Err("删除失败".into())
        }
    }

    #[test]
    fn failing_keyring_never_falls_back_to_plaintext() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let svc = GrafanaService::with_backend(store.clone(), Arc::new(FailingCredentialBackend));
        let view = svc.config_view();
        assert!(!view.enabled);
        assert!(view.credential_error.as_deref().is_some_and(|e| e.contains("锁定")));

        let err = svc
            .save_config(SaveGrafanaConfig {
                url: Some("https://grafana.internal".into()),
                token: Some("glsa_never_plaintext_123456".into()),
                ..Default::default()
            })
            .unwrap_err();
        assert!(err.contains("锁定") || err.contains("不降级明文"));
        // 数据库中绝对没有落任何明文
        assert!(store.lock().unwrap().meta_get(META_GRAFANA_CONFIG).unwrap().is_none());
    }

    #[tokio::test]
    async fn grafana_mcp_reuses_deterministic_url_and_sorts_tools_lexicographically() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let svc = Arc::new(GrafanaService::with_backend(
            store,
            Arc::new(InMemoryCredentialBackend::new()),
        ));
        svc.save_config(SaveGrafanaConfig {
            enabled: Some(true),
            url: Some("https://grafana.internal".into()),
            token: Some("glsa_test_token".into()),
            datasource_uid: Some("loki-main".into()),
            datasource_name: Some("Loki Main".into()),
            enabled_project_ids: Some(vec!["proj-1".into()]),
            ..Default::default()
        })
        .unwrap();

        let u1 = svc.ensure_mcp_url_scoped("task-1", Some("proj-1"), Some("test"), false).await.unwrap();
        let u2 = svc.ensure_mcp_url_scoped("task-2", Some("proj-1"), Some("test"), false).await.unwrap();
        assert_eq!(u1, u2);
        assert!(u1.contains("/mcp/grafana/"));
        assert!(!u1.contains("task-1") && !u1.contains("task-2"));

        let list: serde_json::Value = reqwest::Client::new()
            .post(&u1)
            .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["loki_label_values", "loki_list_labels", "loki_query_logs"]);
        assert_eq!(mcp::READONLY_TOOL_NAMES, &["loki_label_values", "loki_list_labels", "loki_query_logs"]);

        svc.shutdown().await;
    }
}
