//! Miaomo（原 DevPulse）轻量标准插件运行时管理器（`PluginManager`）。
//!
//! 统一收口五大进程外能力与本机设置页所需操作：
//! 1. `.mpkg` 本地导入、GitHub Release HTTPS 直装、开发者模式 `dev_link` 目录挂载；
//! 2. 权限预览、TOFU 作者公钥钉住、升级权限差分挂起确认、系统凭据库隔离存储；
//! 3. 按需懒启动 `ProcessSupervisor`，空闲或卸载自动回收，连续 3 次超时/崩溃熔断停用；
//! 4. 挂载 `agent-driver`（ACP / Layout）、`mcp-provider`（回环网关）、`kb-source`（`@plugin/<slug>/...`）、
//!    `task-hook`（4 个轻量拦截点）与 `channel-provider`（入站提单 + 脱敏回卡）；
//! 5. 共享中心 `security_flag = 1` 同步后立即终止子进程并自动置 `enabled = 0`。

pub mod mcp;
pub mod protocol;
pub mod supervisor;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use devpulse_core::Store;
use devpulse_core::plugin_pkg::{
    PLUGIN_MANIFEST_FILE, PLUGIN_SIGNATURE_FILE, PermissionDiff, PluginManifest,
    PluginPermissions, diff_permissions, is_forbidden_host_path, unpack_mpkg_bytes,
    verify_plugin_package,
};
use devpulse_core::sanitize::scan_and_redact_text;
use devpulse_core::store::plugins::{LocalPluginRecord, PluginInstallOutcome, UpsertPluginInput};
use devpulse_core::store_pkg::PkgFile;
use devpulse_core::store_scan::{self, Metadata, ScanReport};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

#[cfg(test)]
use crate::connectors::secrets::InMemoryConnectorKeyring;
#[cfg(not(test))]
use crate::connectors::secrets::SystemConnectorKeyring;
use crate::connectors::secrets::{ConnectorCredentialBackend, is_valid_account_id};
use crate::engine::{EngineEvent, EventSink};
use crate::knowledge::KbOverlay;
use crate::mcp_loopback::LoopbackMcpGateway;
use crate::pds::secrets::SecretString;

use self::protocol::{
    ApprovalTightenDecision, BeforeTurnHookOutcome, ChannelIntakePayload, GateHookFinding,
    KbSyncResponse, apply_outbound_share_hook, parse_approval_hook_output, parse_gate_hook_output,
    plugin_kb_overlay_dir, validate_and_persist_kb_docs,
};
use self::supervisor::{
    PluginInbound, ProcessSupervisor, RuntimeCheck, SpawnPluginSpec, build_isolated_plugin_command,
    check_process_runtime,
};

pub const META_PLUGIN_DEVELOPER_MODE: &str = "plugin_developer_mode_v1";

#[derive(Debug, Clone, Serialize)]
pub struct PluginSecretStatus {
    pub key: String,
    pub label: String,
    pub required: bool,
    pub configured: bool,
    pub inject_header: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PluginView {
    pub slug: String,
    pub name: String,
    pub version: String,
    pub plugin_api_version: String,
    pub api_compatible: bool,
    pub summary: String,
    pub author: String,
    pub author_pubkey: Option<String>,
    pub digest: String,
    pub source_kind: String,
    pub source_ref: String,
    pub hub_space_id: Option<String>,
    pub hub_item_id: Option<String>,
    pub hub_version: Option<i64>,
    pub enabled: bool,
    pub running: bool,
    pub disabled_reason: Option<String>,
    pub security_flagged: bool,
    pub crash_count: u32,
    pub last_error: Option<String>,
    pub stderr_tail: Option<String>,
    pub capabilities: Vec<String>,
    pub manifest: PluginManifest,
    pub granted_permissions: PluginPermissions,
    pub pending_permissions: Option<PluginPermissions>,
    pub pending_permission_diff: Option<PermissionDiff>,
    pub runtime_check: Option<RuntimeCheck>,
    pub secrets_status: Vec<PluginSecretStatus>,
    pub project_scope: String,
    pub enabled_project_ids: Vec<String>,
    pub config: Value,
    pub installed_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PluginListResponse {
    pub developer_mode: bool,
    pub credential_backend_label: String,
    pub plugins: Vec<PluginView>,
}

#[derive(Debug, Serialize)]
pub struct PluginPreviewResponse {
    pub manifest: PluginManifest,
    pub digest: String,
    pub author_pubkey: Option<String>,
    pub signed: bool,
    pub api_compatible: bool,
    pub capabilities: Vec<String>,
    pub is_upgrade: bool,
    pub existing_version: Option<String>,
    pub permission_diff: PermissionDiff,
    pub runtime_check: Option<RuntimeCheck>,
    pub scan_report: ScanReport,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HubPluginStatusEntry {
    pub item_id: String,
    pub security: bool,
    #[serde(default)]
    pub status_reason: Option<String>,
    #[serde(default)]
    pub latest_version: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContributedCommandView {
    pub plugin_slug: String,
    pub plugin_name: String,
    pub command_id: String,
    pub title: String,
}

pub struct PluginManager {
    pub(crate) store: Arc<Mutex<Store>>,
    data_dir: RwLock<PathBuf>,
    pub(crate) keyring: Arc<dyn ConnectorCredentialBackend>,
    pub(crate) gateway: Arc<LoopbackMcpGateway>,
    pub(crate) http: reqwest::Client,
    sink: Option<Arc<dyn EventSink>>,
    supervisors: tokio::sync::Mutex<HashMap<String, Arc<ProcessSupervisor>>>,
    mcp_supervisors: tokio::sync::Mutex<HashMap<String, Arc<ProcessSupervisor>>>,
    registered_routes: tokio::sync::Mutex<HashMap<String, HashSet<String>>>,
    inbound_tx: tokio::sync::mpsc::UnboundedSender<PluginInbound>,
}

impl PluginManager {
    pub fn new(
        store: Arc<Mutex<Store>>,
        data_dir: PathBuf,
        gateway: Arc<LoopbackMcpGateway>,
        sink: Option<Arc<dyn EventSink>>,
    ) -> Arc<Self> {
        #[cfg(test)]
        let keyring: Arc<dyn ConnectorCredentialBackend> =
            Arc::new(InMemoryConnectorKeyring::new());
        #[cfg(not(test))]
        let keyring: Arc<dyn ConnectorCredentialBackend> =
            Arc::new(SystemConnectorKeyring::default());
        Self::with_keyring(store, data_dir, gateway, keyring, sink)
    }

    pub fn with_keyring(
        store: Arc<Mutex<Store>>,
        data_dir: PathBuf,
        gateway: Arc<LoopbackMcpGateway>,
        keyring: Arc<dyn ConnectorCredentialBackend>,
        sink: Option<Arc<dyn EventSink>>,
    ) -> Arc<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::limited(3))
            .user_agent(concat!("Miaomo-PluginHost/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("reqwest client");
        let (inbound_tx, mut inbound_rx) = tokio::sync::mpsc::unbounded_channel();
        let mgr = Arc::new(Self {
            store,
            data_dir: RwLock::new(data_dir),
            keyring,
            gateway,
            http,
            sink,
            supervisors: tokio::sync::Mutex::new(HashMap::new()),
            mcp_supervisors: tokio::sync::Mutex::new(HashMap::new()),
            registered_routes: tokio::sync::Mutex::new(HashMap::new()),
            inbound_tx,
        });

        let weak = Arc::downgrade(&mgr);
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(async move {
                while let Some(ev) = inbound_rx.recv().await {
                    let Some(m) = weak.upgrade() else {
                        break;
                    };
                    m.on_inbound_event(ev).await;
                }
            });
        }
        mgr
    }

    pub fn data_dir(&self) -> PathBuf {
        self.data_dir.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn set_data_dir(&self, next: PathBuf) {
        *self.data_dir.write().unwrap_or_else(|e| e.into_inner()) = next;
    }

    pub fn plugins_root(&self) -> PathBuf {
        self.data_dir().join("plugins")
    }

    pub fn plugin_data_dir(&self, slug: &str) -> PathBuf {
        self.data_dir().join("plugin-data").join(slug)
    }

    pub fn developer_mode(&self) -> bool {
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .meta_get(META_PLUGIN_DEVELOPER_MODE)
            .ok()
            .flatten()
            .as_deref()
            == Some("1")
    }

    pub fn set_developer_mode(&self, enabled: bool) -> Result<bool, String> {
        self.store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .meta_set(META_PLUGIN_DEVELOPER_MODE, enabled.then_some("1"))
            .map_err(|e| e.to_string())?;
        Ok(enabled)
    }

    fn secret_account_id(slug: &str, key: &str) -> String {
        format!("plugin.{slug}.{key}")
    }

    pub(crate) fn load_secret_value(&self, slug: &str, key: &str) -> Option<SecretString> {
        let acct = Self::secret_account_id(slug, key);
        if !is_valid_account_id(&acct) {
            return None;
        }
        self.keyring.load(&acct).ok().flatten().filter(|s| !s.is_empty())
    }

    fn collect_process_secrets(&self, rec: &LocalPluginRecord) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for sec in &rec.manifest.permissions.secrets {
            // 若该插件仅作为远程 HTTP MCP 且配置了 inject_header，密钥只留在网关进程内，不下发子进程
            let pure_http_header_only = sec.inject_header.is_some()
                && rec.manifest.permissions.process.is_none();
            if pure_http_header_only {
                continue;
            }
            if let Some(val) = self.load_secret_value(&rec.slug, &sec.key) {
                map.insert(sec.key.clone(), val.expose().to_string());
            }
        }
        map
    }

    pub async fn list_views(&self) -> Result<PluginListResponse, String> {
        let (dev_mode, records) = {
            let st = self.store.lock().unwrap_or_else(|e| e.into_inner());
            let dev = st
                .meta_get(META_PLUGIN_DEVELOPER_MODE)
                .ok()
                .flatten()
                .as_deref()
                == Some("1");
            (dev, st.list_plugins().map_err(|e| e.to_string())?)
        };
        let mut views = Vec::with_capacity(records.len());
        for rec in records {
            views.push(self.build_view(rec).await);
        }
        Ok(PluginListResponse {
            developer_mode: dev_mode,
            credential_backend_label: self.keyring.backend_label().to_string(),
            plugins: views,
        })
    }

    async fn build_view(&self, rec: LocalPluginRecord) -> PluginView {
        let sup_opt = {
            let sups = self.supervisors.lock().await;
            sups.get(&rec.slug).cloned()
        };
        let mcp_sup_opt = {
            let sups = self.mcp_supervisors.lock().await;
            sups.get(&rec.slug).cloned()
        };
        let active_sup = sup_opt.or(mcp_sup_opt);
        let running = if let Some(ref s) = active_sup {
            s.is_alive().await
        } else {
            false
        };
        let stderr_tail = active_sup
            .as_ref()
            .map(|s| s.stderr_tail())
            .filter(|t| !t.is_empty());

        let mut caps = Vec::new();
        if !rec.manifest.contributes.agents.is_empty() {
            caps.push("agent-driver".into());
        }
        if !rec.manifest.contributes.channels.is_empty() {
            caps.push("channel-provider".into());
        }
        if !rec.manifest.contributes.mcp.is_empty() {
            caps.push("mcp-provider".into());
        }
        if !rec.manifest.contributes.hooks.is_empty() {
            caps.push("task-hook".into());
        }
        if !rec.manifest.contributes.kb_sources.is_empty() {
            caps.push("kb-source".into());
        }
        if !rec.manifest.contributes.commands.is_empty() {
            caps.push("command".into());
        }

        let runtime_check = rec
            .manifest
            .permissions
            .process
            .as_ref()
            .map(check_process_runtime);
        let secrets_status = rec
            .manifest
            .permissions
            .secrets
            .iter()
            .map(|s| PluginSecretStatus {
                key: s.key.clone(),
                label: s.label.clone(),
                required: s.required,
                configured: self.load_secret_value(&rec.slug, &s.key).is_some(),
                inject_header: s.inject_header.clone(),
            })
            .collect();
        let pending_diff = rec.pending_permission_diff();

        PluginView {
            slug: rec.slug,
            name: rec.name,
            version: rec.version,
            plugin_api_version: rec.plugin_api_version,
            api_compatible: rec.manifest.is_api_compatible(),
            summary: rec.summary,
            author: rec.author,
            author_pubkey: rec.author_pubkey,
            digest: rec.digest,
            source_kind: rec.source_kind,
            source_ref: rec.source_ref,
            hub_space_id: rec.hub_space_id,
            hub_item_id: rec.hub_item_id,
            hub_version: rec.hub_version,
            enabled: rec.enabled,
            running,
            disabled_reason: rec.disabled_reason,
            security_flagged: rec.security_flagged,
            crash_count: rec.crash_count,
            last_error: rec.last_error,
            stderr_tail,
            capabilities: caps,
            manifest: rec.manifest,
            granted_permissions: rec.granted_permissions,
            pending_permissions: rec.pending_permissions,
            pending_permission_diff: pending_diff,
            runtime_check,
            secrets_status,
            project_scope: rec.project_scope,
            enabled_project_ids: rec.enabled_project_ids,
            config: rec.config,
            installed_at: rec.installed_at,
            updated_at: rec.updated_at,
        }
    }

    // ==================== 预览与安装（.mpkg / HTTPS URL / dev_link / Hub Store） ====================

    pub fn preview_files(
        &self,
        files: &[PkgFile],
        allow_unsigned_dev: bool,
    ) -> Result<PluginPreviewResponse, String> {
        // 先读取现有同 slug 的已钉住作者公钥做 TOFU 前置校验
        let prelim = verify_plugin_package(files, None, allow_unsigned_dev)?;
        let existing = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_plugin(&prelim.manifest.slug)
            .map_err(|e| e.to_string())?;
        let pinned_key = existing
            .as_ref()
            .and_then(|e| e.author_pubkey.as_deref());
        let verified = verify_plugin_package(files, pinned_key, allow_unsigned_dev)?;

        let meta = Metadata {
            name: verified.manifest.name.clone(),
            summary: verified.manifest.summary.clone(),
            slug: verified.manifest.slug.clone(),
            changelog: String::new(),
        };
        let scan_report = if allow_unsigned_dev && verified.signature.is_none() {
            // dev_link 无 SIGNATURE.json，对明文内容直接执行同构敏感扫描
            let mut blobs = Vec::new();
            for f in files {
                use base64::Engine as _;
                let b = base64::engine::general_purpose::STANDARD
                    .decode(&f.content)
                    .map_err(|_| "文件编码无效".to_string())?;
                blobs.push(b);
            }
            let synth = devpulse_core::store_pkg::Manifest {
                agents: vec!["all".into()],
                files: verified.files.clone(),
                format: 1,
                kind: "plugin".into(),
                mcp: None,
                plugin: Some(verified.summary_meta()),
            };
            store_scan::scan(&meta, Some((&synth, &blobs)))
        } else {
            store_scan::inspect_with_mcp("plugin", &["all".into()], files, &meta, None)?.0.report
        };

        let base_perms = existing
            .as_ref()
            .map(|e| &e.granted_permissions)
            .cloned()
            .unwrap_or_default();
        let permission_diff = diff_permissions(&base_perms, &verified.manifest.permissions);
        let runtime_check = verified
            .manifest
            .permissions
            .process
            .as_ref()
            .map(check_process_runtime);

        Ok(PluginPreviewResponse {
            api_compatible: verified.manifest.is_api_compatible(),
            capabilities: verified.capabilities(),
            digest: verified.jcs_digest,
            author_pubkey: verified.signature.as_ref().map(|s| s.pubkey_b64.clone()),
            signed: verified.signature.is_some(),
            is_upgrade: existing.is_some(),
            existing_version: existing.map(|e| e.version),
            manifest: verified.manifest,
            permission_diff,
            runtime_check,
            scan_report,
        })
    }

    pub fn preview_mpkg_bytes(&self, raw: &[u8]) -> Result<PluginPreviewResponse, String> {
        let files = unpack_mpkg_bytes(raw)?;
        self.preview_files(&files, false)
    }

    pub fn preview_mpkg_path(&self, path: &Path) -> Result<PluginPreviewResponse, String> {
        let raw = std::fs::read(path).map_err(|e| format!("读取 .mpkg 文件失败：{e}"))?;
        self.preview_mpkg_bytes(&raw)
    }

    pub async fn install_from_files(
        &self,
        files: &[PkgFile],
        source_kind: &str,
        source_ref: &str,
        hub_meta: Option<(String, String, i64)>,
        permissions_confirmed: bool,
    ) -> Result<PluginInstallOutcome, String> {
        let allow_unsigned_dev = source_kind == "dev_link";
        if allow_unsigned_dev && !self.developer_mode() {
            return Err("未开启插件开发者模式，禁止挂载免签本地开发目录".into());
        }
        let preview = self.preview_files(files, allow_unsigned_dev)?;
        if preview.scan_report.blocked() {
            let reason = preview
                .scan_report
                .findings
                .iter()
                .find(|f| f.severity == store_scan::Severity::Block)
                .map(|f| format!("{}：{}", f.location, f.message))
                .unwrap_or_else(|| "内容命中安全拦截规则".into());
            return Err(format!("安全扫描已拦截插件安装（{reason}）"));
        }

        let slug = preview.manifest.slug.clone();
        // 先停止可能正在运行的旧进程
        self.stop_plugin_processes(&slug).await;

        let install_dir = if source_kind == "dev_link" {
            PathBuf::from(source_ref)
        } else {
            let target_dir = self.plugins_root().join(&slug);
            write_package_files_atomically(&self.plugins_root(), &target_dir, files)?;
            target_dir
        };
        let _ = std::fs::create_dir_all(self.plugin_data_dir(&slug));

        let (hub_space_id, hub_item_id, hub_version) = match hub_meta {
            Some((sp, it, ver)) => (Some(sp), Some(it), Some(ver)),
            None => (None, None, None),
        };

        let outcome = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upsert_plugin_install(UpsertPluginInput {
                manifest: preview.manifest,
                digest: preview.digest,
                author_pubkey: preview.author_pubkey,
                source_kind: source_kind.to_string(),
                source_ref: source_ref.to_string(),
                hub_space_id,
                hub_item_id,
                hub_version,
                install_dir: install_dir.to_string_lossy().into_owned(),
                permissions_confirmed,
            })
            .map_err(|e| e.to_string())?;

        Ok(outcome)
    }

    pub async fn install_mpkg_bytes(
        &self,
        raw: &[u8],
        source_kind: &str,
        source_ref: &str,
        permissions_confirmed: bool,
    ) -> Result<PluginInstallOutcome, String> {
        let files = unpack_mpkg_bytes(raw)?;
        self.install_from_files(&files, source_kind, source_ref, None, permissions_confirmed)
            .await
    }

    pub async fn install_mpkg_path(
        &self,
        path: &Path,
        permissions_confirmed: bool,
    ) -> Result<PluginInstallOutcome, String> {
        let raw = std::fs::read(path).map_err(|e| format!("读取 .mpkg 文件失败：{e}"))?;
        let display_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "local.mpkg".into());
        self.install_mpkg_bytes(&raw, "mpkg", &display_name, permissions_confirmed)
            .await
    }

    /// 从 GitHub Release 或外部 HTTPS URL 下载并验签安装 `.mpkg`。
    pub async fn install_from_url(
        &self,
        raw_url: &str,
        permissions_confirmed: bool,
    ) -> Result<PluginInstallOutcome, String> {
        let url_trimmed = raw_url.trim();
        let parsed = url::Url::parse(url_trimmed).map_err(|_| "请输入有效的 HTTPS 插件包链接".to_string())?;
        if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("远程直装仅支持不含凭据的 HTTPS 链接".into());
        }
        if let Some(host) = parsed.host_str()
            && (host.eq_ignore_ascii_case("localhost")
                || host.ends_with(".local")
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| match ip {
                        std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
                        std::net::IpAddr::V6(v6) => v6.is_loopback() || v6.is_unique_local(),
                    }))
        {
            return Err("禁止从本机回环或内网 IP 地址拉取远程插件包".into());
        }

        let resp = self
            .http
            .get(url_trimmed)
            .send()
            .await
            .map_err(|e| format!("下载插件包失败：{}", scan_and_redact_text(&e.to_string()).redacted))?;
        if !resp.status().is_success() {
            return Err(format!("下载插件包返回 HTTP {}", resp.status().as_u16()));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("读取下载流失败：{e}"))?;
        if bytes.len() > devpulse_core::plugin_pkg::MAX_PLUGIN_TOTAL_BYTES + 1024 * 1024 {
            return Err("远程插件包超过 15 MiB 体积上限".into());
        }
        self.install_mpkg_bytes(&bytes, "url", url_trimmed, permissions_confirmed)
            .await
    }

    pub fn preview_dev_dir(&self, dir: &Path) -> Result<PluginPreviewResponse, String> {
        if !self.developer_mode() {
            return Err("请先在「设置 → 插件」开启开发者模式后再挂载本地开发目录".into());
        }
        let files = read_plugin_dir_files(dir)?;
        self.preview_files(&files, true)
    }

    pub async fn link_dev_dir(
        &self,
        dir: &Path,
        permissions_confirmed: bool,
    ) -> Result<PluginInstallOutcome, String> {
        if !self.developer_mode() {
            return Err("请先在「设置 → 插件」开启开发者模式后再挂载本地开发目录".into());
        }
        let canon = dir
            .canonicalize()
            .map_err(|e| format!("无法访问本地开发目录：{e}"))?;
        let files = read_plugin_dir_files(&canon)?;
        self.install_from_files(
            &files,
            "dev_link",
            &canon.to_string_lossy(),
            None,
            permissions_confirmed,
        )
        .await
    }

    pub async fn reload_dev_plugin(&self, slug: &str) -> Result<PluginView, String> {
        let rec = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_plugin(slug)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("未找到插件：{slug}"))?;
        if rec.source_kind != "dev_link" {
            return Err("仅 dev_link 本地开发目录插件支持热重载".into());
        }
        let dir = PathBuf::from(&rec.install_dir);
        let outcome = self.link_dev_dir(&dir, true).await?;
        Ok(self.build_view(outcome.record).await)
    }

    pub async fn confirm_permissions(&self, slug: &str) -> Result<PluginView, String> {
        let rec = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .confirm_plugin_permissions(slug)
            .map_err(|e| e.to_string())?;
        Ok(self.build_view(rec).await)
    }

    pub async fn set_enabled(&self, slug: &str, enabled: bool) -> Result<PluginView, String> {
        if !enabled {
            self.stop_plugin_processes(slug).await;
            self.unregister_plugin_routes(slug).await;
        }
        let rec = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_plugin_enabled(slug, enabled)
            .map_err(|e| e.to_string())?;
        Ok(self.build_view(rec).await)
    }

    pub async fn save_config_and_secrets(
        &self,
        slug: &str,
        project_scope: &str,
        enabled_project_ids: &[String],
        config: &Value,
        secret_updates: &BTreeMap<String, String>,
        clear_secrets: &[String],
    ) -> Result<PluginView, String> {
        let cur = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_plugin(slug)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("插件不存在：{slug}"))?;

        let declared: HashSet<&str> = cur
            .manifest
            .permissions
            .secrets
            .iter()
            .map(|s| s.key.as_str())
            .collect();
        for key in clear_secrets {
            if declared.contains(key.as_str()) {
                self.keyring.delete(&Self::secret_account_id(slug, key))?;
            }
        }
        for (key, val) in secret_updates {
            if !declared.contains(key.as_str()) {
                return Err(format!("未在 plugin.toml 声明的凭据槽位：{key}"));
            }
            if !val.trim().is_empty() {
                self.keyring.save(&Self::secret_account_id(slug, key), val.trim())?;
            }
        }

        let updated = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .save_plugin_settings(slug, project_scope, enabled_project_ids, config)
            .map_err(|e| e.to_string())?;

        // 配置或凭据变更后重启已唤醒的子进程使新配置立即生效
        self.stop_plugin_processes(slug).await;
        Ok(self.build_view(updated).await)
    }

    pub async fn remove_plugin(&self, slug: &str, delete_data: bool) -> Result<(), String> {
        self.stop_plugin_processes(slug).await;
        self.unregister_plugin_routes(slug).await;

        let removed = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove_plugin(slug)
            .map_err(|e| e.to_string())?;

        if let Some(rec) = removed {
            for sec in &rec.manifest.permissions.secrets {
                let _ = self.keyring.delete(&Self::secret_account_id(slug, &sec.key));
            }
            if rec.source_kind != "dev_link" {
                let pkg_dir = self.plugins_root().join(slug);
                if pkg_dir.exists() {
                    let _ = std::fs::remove_dir_all(pkg_dir);
                }
            }
            if delete_data {
                let d = self.plugin_data_dir(slug);
                if d.exists() {
                    let _ = std::fs::remove_dir_all(d);
                }
            }
        }
        Ok(())
    }

    /// 同步共享中心 `security_flag = 1` 状态：立即强停恶意插件子进程并置 `enabled = 0`（数据目录保留不物理删盘）。
    pub async fn apply_hub_security_updates(
        &self,
        hub_space_id: &str,
        updates: &[HubPluginStatusEntry],
    ) -> Result<Vec<PluginView>, String> {
        let mut newly_stopped_records = Vec::new();
        for item in updates {
            let affected = self
                .store
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .apply_hub_plugin_security_flag(
                    hub_space_id,
                    &item.item_id,
                    item.security,
                    item.status_reason.as_deref(),
                )
                .map_err(|e| e.to_string())?;
            for rec in affected {
                self.stop_plugin_processes(&rec.slug).await;
                self.unregister_plugin_routes(&rec.slug).await;
                if let Some(ref sink) = self.sink {
                    sink.emit(EngineEvent::Notify {
                        task_id: String::new(),
                        title: format!("已自动停用风险插件「{}」", rec.name),
                        body: rec
                            .last_error
                            .clone()
                            .unwrap_or_else(|| "团队共享中心已标记该插件存在安全问题".into()),
                        level: "error".into(),
                        engine: None,
                        additions: None,
                        deletions: None,
                    });
                }
                newly_stopped_records.push(rec);
            }
        }
        let mut out = Vec::with_capacity(newly_stopped_records.len());
        for rec in newly_stopped_records {
            out.push(self.build_view(rec).await);
        }
        Ok(out)
    }

    // ==================== 进程懒启动、熔断与回收 ====================

    pub(crate) async fn track_registered_route(&self, slug: &str, path: String) {
        self.registered_routes
            .lock()
            .await
            .entry(slug.to_string())
            .or_default()
            .insert(path);
    }

    async fn unregister_plugin_routes(&self, slug: &str) {
        if let Some(paths) = self.registered_routes.lock().await.remove(slug) {
            for p in paths {
                self.gateway.unregister_route(&p);
            }
        }
    }

    pub async fn stop_plugin_processes(&self, slug: &str) {
        if let Some(sup) = self.supervisors.lock().await.remove(slug) {
            sup.shutdown().await;
        }
        if let Some(sup) = self.mcp_supervisors.lock().await.remove(slug) {
            sup.shutdown().await;
        }
    }

    pub async fn shutdown_all(&self) {
        let sups: Vec<_> = self.supervisors.lock().await.drain().map(|(_, s)| s).collect();
        for s in sups {
            s.shutdown().await;
        }
        let msups: Vec<_> = self.mcp_supervisors.lock().await.drain().map(|(_, s)| s).collect();
        for s in msups {
            s.shutdown().await;
        }
    }

    async fn ensure_supervisor(
        &self,
        rec: &LocalPluginRecord,
        task_workspace: Option<&Path>,
        skip_miaomo_handshake: bool,
    ) -> Result<Arc<ProcessSupervisor>, String> {
        let table = if skip_miaomo_handshake {
            &self.mcp_supervisors
        } else {
            &self.supervisors
        };
        {
            let guard = table.lock().await;
            if let Some(existing) = guard.get(&rec.slug)
                && existing.is_alive().await
            {
                return Ok(existing.clone());
            }
        }

        let secrets = self.collect_process_secrets(rec);
        let install_dir = PathBuf::from(&rec.install_dir);
        let data_dir = self.plugin_data_dir(&rec.slug);
        let spec = SpawnPluginSpec {
            manifest: &rec.manifest,
            install_dir: &install_dir,
            plugin_data_dir: &data_dir,
            task_workspace,
            granted_fs: &rec.granted_permissions.fs,
            injected_secrets: &secrets,
            config: &rec.config,
            skip_miaomo_handshake,
        };

        match ProcessSupervisor::spawn(
            spec,
            Some(self.inbound_tx.clone()),
            supervisor::DEFAULT_HANDSHAKE_TIMEOUT,
        )
        .await
        {
            Ok(sup) => {
                let _ = self
                    .store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .record_plugin_healthy(&rec.slug);
                table.lock().await.insert(rec.slug.clone(), sup.clone());
                Ok(sup)
            }
            Err(e) => {
                let err_str = e.to_string();
                self.note_plugin_failure(&rec.slug, &rec.name, &err_str).await;
                Err(err_str)
            }
        }
    }

    pub(crate) async fn call_mcp_stdio_plugin(
        &self,
        rec: &LocalPluginRecord,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let sup = self.ensure_supervisor(rec, None, true).await?;
        match sup.call(method, params, timeout).await {
            Ok(v) => {
                let _ = self
                    .store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .record_plugin_healthy(&rec.slug);
                Ok(v)
            }
            Err(e) => {
                let err_str = e.to_string();
                self.note_plugin_failure(&rec.slug, &rec.name, &err_str).await;
                Err(err_str)
            }
        }
    }

    async fn call_plugin_rpc(
        &self,
        rec: &LocalPluginRecord,
        method: &str,
        params: Value,
        timeout: Duration,
        workspace: Option<&Path>,
    ) -> Result<Value, String> {
        let sup = self.ensure_supervisor(rec, workspace, false).await?;
        match sup.call(method, params, timeout).await {
            Ok(v) => {
                let _ = self
                    .store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .record_plugin_healthy(&rec.slug);
                Ok(v)
            }
            Err(e) => {
                let err_str = e.to_string();
                if matches!(
                    e,
                    supervisor::SupervisorError::Closed(_) | supervisor::SupervisorError::Timeout { .. }
                ) {
                    self.stop_plugin_processes(&rec.slug).await;
                }
                self.note_plugin_failure(&rec.slug, &rec.name, &err_str).await;
                Err(err_str)
            }
        }
    }

    async fn note_plugin_failure(&self, slug: &str, name: &str, err_msg: &str) {
        let res = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record_plugin_failure(slug, err_msg);
        if let Ok((updated, tripped)) = res
            && tripped
        {
            self.unregister_plugin_routes(slug).await;
            if let Some(ref sink) = self.sink {
                sink.emit(EngineEvent::Notify {
                    task_id: String::new(),
                    title: format!("插件「{name}」连续异常已自动熔断停用"),
                    body: updated
                        .last_error
                        .unwrap_or_else(|| "连续 3 次超时或崩溃，已自动停用（不影响主流程）".into()),
                    level: "warn".into(),
                    engine: None,
                    additions: None,
                    deletions: None,
                });
            }
        }
    }

    async fn on_inbound_event(&self, ev: PluginInbound) {
        match ev {
            PluginInbound::Notification {
                slug,
                method,
                params,
            } => {
                if method == "channel/intake"
                    && let Ok(payload) = serde_json::from_value::<ChannelIntakePayload>(params)
                {
                    let _ = self.handle_personal_channel_intake(&slug, &payload);
                }
            }
            PluginInbound::Request {
                slug,
                id,
                method,
                params,
            } => {
                let sup = self.supervisors.lock().await.get(&slug).cloned();
                let Some(sup) = sup else {
                    return;
                };
                if method == "channel/intake" {
                    match serde_json::from_value::<ChannelIntakePayload>(params)
                        .map_err(|e| e.to_string())
                        .and_then(|p| self.handle_personal_channel_intake(&slug, &p))
                    {
                        Ok(val) => {
                            let _ = sup.respond(id, val).await;
                        }
                        Err(err) => {
                            let _ = sup.respond_error(id, -32602, &err).await;
                        }
                    }
                } else {
                    let _ = sup
                        .respond_error(id, -32601, "宿主暂不支持该插件反向请求")
                        .await;
                }
            }
            PluginInbound::Exited { .. } => {}
        }
    }

    fn handle_personal_channel_intake(
        &self,
        slug: &str,
        payload: &ChannelIntakePayload,
    ) -> Result<Value, String> {
        let norm = protocol::normalize_channel_intake(slug, false, payload)?;
        Ok(json!({
            "accepted": true,
            "routing": norm.routing,
            "auto_dispatch_agent": norm.auto_dispatch_agent,
            "title": norm.clean_title,
        }))
    }

    // ==================== 外部知识库源（kb-source）与快捷命令（commands） ====================

    pub async fn sync_plugin_kb(
        &self,
        slug: &str,
        project_id: Option<&str>,
    ) -> Result<usize, String> {
        let rec = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_plugin(slug)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("未找到插件：{slug}"))?;
        if !rec.enabled || rec.security_flagged || rec.pending_permissions.is_some() {
            return Err("插件当前未启用或存在待确认权限".into());
        }
        if rec.manifest.contributes.kb_sources.is_empty() {
            return Err("该插件未声明 [[contributes.kb_sources]] 能力".into());
        }
        let pid = project_id.unwrap_or("_global");
        let res = self
            .call_plugin_rpc(
                &rec,
                "kb/sync",
                json!({
                    "project_id": project_id,
                    "config": rec.config,
                }),
                Duration::from_secs(30),
                None,
            )
            .await?;
        let parsed: KbSyncResponse =
            serde_json::from_value(res).map_err(|e| format!("解析 kb/sync 响应失败：{e}"))?;
        let overlay_dir = plugin_kb_overlay_dir(&self.data_dir(), slug, pid);
        validate_and_persist_kb_docs(&overlay_dir, slug, &parsed.docs)
    }

    /// 列出所有当前启用插件注册到 `Ctrl+K / ⌘K` 的快捷命令。
    pub fn list_contributed_commands(&self, project_id: Option<&str>) -> Vec<ContributedCommandView> {
        let records = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_plugins()
            .unwrap_or_default();
        let mut out = Vec::new();
        for rec in records {
            if !rec.matches_project(project_id) {
                continue;
            }
            for cmd in &rec.manifest.contributes.commands {
                out.push(ContributedCommandView {
                    plugin_slug: rec.slug.clone(),
                    plugin_name: rec.name.clone(),
                    command_id: cmd.id.clone(),
                    title: cmd.title.clone(),
                });
            }
        }
        out
    }

    pub async fn execute_command(
        &self,
        slug: &str,
        command_id: &str,
        project_id: Option<&str>,
    ) -> Result<Value, String> {
        let rec = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_plugin(slug)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("未找到插件：{slug}"))?;
        if !rec.matches_project(project_id) {
            return Err("该插件未启用或未授权在当前项目生效".into());
        }
        if !rec
            .manifest
            .contributes
            .commands
            .iter()
            .any(|c| c.id == command_id)
        {
            return Err(format!("插件未声明命令：{command_id}"));
        }
        let res = self
            .call_plugin_rpc(
                &rec,
                "command/execute",
                json!({
                    "command_id": command_id,
                    "project_id": project_id,
                    "config": rec.config,
                }),
                Duration::from_secs(30),
                None,
            )
            .await?;
        // 若命令顺带返回了刷新后的 `docs` 且插件具备 kb_sources 能力，自动更新虚拟叠加层
        if !rec.manifest.contributes.kb_sources.is_empty()
            && let Some(docs_val) = res.get("docs")
            && let Ok(docs) = serde_json::from_value::<Vec<protocol::KbSyncDoc>>(docs_val.clone())
        {
            let overlay_dir =
                plugin_kb_overlay_dir(&self.data_dir(), slug, project_id.unwrap_or("_global"));
            let count = validate_and_persist_kb_docs(&overlay_dir, slug, &docs)?;
            return Ok(json!({
                "ok": true,
                "synced_docs": count,
                "message": res.get("message").and_then(Value::as_str).unwrap_or("命令已执行并刷新知识库缓存"),
            }));
        }
        Ok(res)
    }

    // ==================== 4 个任务轻量钩子挂载点（task-hook） ====================

    async fn invoke_hook_on_record(
        &self,
        rec: &LocalPluginRecord,
        hook: &devpulse_core::plugin_pkg::PluginHookContrib,
        payload: &Value,
        workspace: Option<&Path>,
    ) -> Result<Value, String> {
        let timeout = Duration::from_millis(hook.effective_timeout_ms());
        if hook.protocol == "oneshot" {
            let secrets = self.collect_process_secrets(rec);
            let install_dir = PathBuf::from(&rec.install_dir);
            let data_dir = self.plugin_data_dir(&rec.slug);
            let spec = SpawnPluginSpec {
                manifest: &rec.manifest,
                install_dir: &install_dir,
                plugin_data_dir: &data_dir,
                task_workspace: workspace,
                granted_fs: &rec.granted_permissions.fs,
                injected_secrets: &secrets,
                config: &rec.config,
                skip_miaomo_handshake: true,
            };
            let (mut cmd, _) = build_isolated_plugin_command(&spec)?;
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let mut child = cmd
                .spawn()
                .map_err(|e| format!("启动 oneshot 钩子失败：{e}"))?;
            if let Some(mut stdin) = child.stdin.take() {
                let mut input_bytes = serde_json::to_vec(payload).unwrap_or_default();
                input_bytes.push(b'\n');
                let _ = stdin.write_all(&input_bytes).await;
                let _ = stdin.shutdown().await;
            }
            match tokio::time::timeout(timeout, child.wait_with_output()).await {
                Err(_) => {
                    let err = format!("钩子 {} 超时（>{}ms）", hook.event, timeout.as_millis());
                    self.note_plugin_failure(&rec.slug, &rec.name, &err).await;
                    Err(err)
                }
                Ok(Err(e)) => {
                    let err = format!("等待钩子输出失败：{e}");
                    self.note_plugin_failure(&rec.slug, &rec.name, &err).await;
                    Err(err)
                }
                Ok(Ok(out)) => {
                    let code = out.status.code().unwrap_or(-1);
                    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    let stderr = scan_and_redact_text(String::from_utf8_lossy(&out.stderr).trim()).redacted;
                    if code == 0 {
                        let _ = self
                            .store
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .record_plugin_healthy(&rec.slug);
                        if stdout.is_empty() {
                            Ok(json!({"status": "pass", "action": "pass"}))
                        } else {
                            serde_json::from_str(&stdout).map_err(|e| format!("钩子 JSON 输出无效：{e}"))
                        }
                    } else if code == 2 {
                        // 类 Claude Code 约定：退出码 2 代表确定性拦截（非崩溃）
                        let _ = self
                            .store
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .record_plugin_healthy(&rec.slug);
                        if let Ok(v) = serde_json::from_str::<Value>(&stdout) {
                            Ok(v)
                        } else {
                            let reason = if !stderr.is_empty() { stderr } else { stdout };
                            Ok(json!({
                                "action": "deny",
                                "status": "block",
                                "reason": reason,
                                "message": reason,
                            }))
                        }
                    } else {
                        let err = format!("钩子异常退出（code={code}）：{stderr}");
                        self.note_plugin_failure(&rec.slug, &rec.name, &err).await;
                        Err(err)
                    }
                }
            }
        } else {
            self.call_plugin_rpc(
                rec,
                "hook/invoke",
                json!({
                    "event": hook.event,
                    "payload": payload,
                    "config": rec.config,
                }),
                timeout,
                workspace,
            )
            .await
        }
    }

    fn matching_hook_plugins(
        &self,
        event: &str,
        project_id: Option<&str>,
    ) -> Vec<(LocalPluginRecord, devpulse_core::plugin_pkg::PluginHookContrib)> {
        let records = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_plugins()
            .unwrap_or_default();
        let mut out = Vec::new();
        for rec in records {
            if !rec.matches_project(project_id) {
                continue;
            }
            if let Some(hk) = rec
                .manifest
                .contributes
                .hooks
                .iter()
                .find(|h| h.event == event)
                .cloned()
            {
                out.push((rec, hk));
            }
        }
        out
    }

    /// ① `before_turn_start`：按单号/任务提示词补充上下文（超时或崩溃自动降级告警，不阻塞派活）。
    pub async fn run_before_turn_start_hooks(
        &self,
        project_id: Option<&str>,
        task_id: &str,
        prompt: &str,
        workspace: Option<&Path>,
    ) -> BeforeTurnHookOutcome {
        let targets = self.matching_hook_plugins("before_turn_start", project_id);
        if targets.is_empty() {
            return BeforeTurnHookOutcome::default();
        }
        let payload = json!({
            "event": "before_turn_start",
            "task_id": task_id,
            "project_id": project_id,
            "prompt": scan_and_redact_text(prompt).redacted,
        });
        let mut out = BeforeTurnHookOutcome::default();
        for (rec, hk) in targets {
            match self.invoke_hook_on_record(&rec, &hk, &payload, workspace).await {
                Ok(val) => {
                    if let Some(ctx) = val
                        .get("additional_context")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let clean = scan_and_redact_text(ctx).redacted;
                        out.injected_blocks.push((rec.slug.clone(), clean));
                    }
                }
                Err(err) => {
                    out.warnings
                        .push(format!("插件 {} 钩子已降级跳过：{err}", rec.name));
                }
            }
        }
        out
    }

    /// ② `on_approval_request`：**只能收紧（`Deny` / `ForceHuman`），严禁自动放行（`Allow`）**。
    pub async fn run_on_approval_request_hooks(
        &self,
        project_id: Option<&str>,
        task_id: &str,
        method: &str,
        params: &Value,
        workspace: Option<&Path>,
    ) -> (ApprovalTightenDecision, Vec<String>) {
        let targets = self.matching_hook_plugins("on_approval_request", project_id);
        if targets.is_empty() {
            return (ApprovalTightenDecision::Pass, Vec::new());
        }
        let payload = json!({
            "event": "on_approval_request",
            "task_id": task_id,
            "project_id": project_id,
            "method": method,
            "params": params,
        });
        let mut tighten = ApprovalTightenDecision::Pass;
        let mut notices = Vec::new();
        for (rec, hk) in targets {
            match self.invoke_hook_on_record(&rec, &hk, &payload, workspace).await {
                Ok(val) => {
                    let (decision, warn) = parse_approval_hook_output(&rec.slug, &val);
                    if let Some(w) = warn {
                        notices.push(w);
                    }
                    match decision {
                        ApprovalTightenDecision::Deny { .. } => {
                            return (decision, notices);
                        }
                        ApprovalTightenDecision::ForceHuman { .. } => {
                            tighten = decision;
                        }
                        ApprovalTightenDecision::Pass => {}
                    }
                }
                Err(err) => {
                    notices.push(format!("插件 {} 审批钩子超时/异常已跳过：{err}", rec.name));
                }
            }
        }
        (tighten, notices)
    }

    /// ③ `before_commit` / `before_merge`：自定义代码/规范门禁（钩子进程崩溃或超时降级为 `warn`，不卡死提交流程）。
    pub async fn run_gate_hooks(
        &self,
        event: &str,
        project_id: Option<&str>,
        repo: &Path,
        changed_files: &[String],
        commit_message_or_branch: &str,
    ) -> Vec<GateHookFinding> {
        if !matches!(event, "before_commit" | "before_merge") {
            return Vec::new();
        }
        let targets = self.matching_hook_plugins(event, project_id);
        if targets.is_empty() {
            return Vec::new();
        }
        let payload = json!({
            "event": event,
            "project_id": project_id,
            "changed_files": changed_files,
            "target": commit_message_or_branch,
        });
        let mut findings = Vec::new();
        for (rec, hk) in targets {
            match self.invoke_hook_on_record(&rec, &hk, &payload, Some(repo)).await {
                Ok(val) => {
                    if let Some(f) = parse_gate_hook_output(&rec.slug, &val) {
                        findings.push(f);
                    }
                }
                Err(err) => {
                    findings.push(GateHookFinding {
                        plugin: rec.slug.clone(),
                        level: "warn".into(),
                        message: format!("插件「{}」门禁钩子超时或异常，已降级放行：{err}", rec.name),
                    });
                }
            }
        }
        findings
    }

    /// ④ `before_outbound_share`：导出会话 / 发送协作卡片前的企业私有词脱敏增补（宿主硬脱敏前后双重兜底）。
    pub async fn sanitize_outbound_share(
        &self,
        project_id: Option<&str>,
        raw_text: &str,
    ) -> String {
        let base = scan_and_redact_text(raw_text).redacted;
        let targets = self.matching_hook_plugins("before_outbound_share", project_id);
        if targets.is_empty() {
            return base;
        }
        let mut current = base;
        for (rec, hk) in targets {
            let payload = json!({
                "event": "before_outbound_share",
                "project_id": project_id,
                "text": current,
            });
            if let Ok(val) = self.invoke_hook_on_record(&rec, &hk, &payload, None).await {
                current = apply_outbound_share_hook(&current, &val);
            }
        }
        current
    }

    /// 发送已脱敏卡片到第三方 `channel-provider` 插件（`channel/render_card` / `channel/update_card`）。
    pub async fn send_channel_card(
        &self,
        slug: &str,
        channel_id: &str,
        card_id: Option<&str>,
        status: &str,
        title: &str,
        summary: &str,
        project_id: Option<&str>,
    ) -> Result<Value, String> {
        let rec = self
            .store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_plugin(slug)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("未找到渠道插件：{slug}"))?;
        if !rec.matches_project(project_id) {
            return Err("渠道插件未启用".into());
        }
        let clean_title = self.sanitize_outbound_share(project_id, title).await;
        let clean_summary = self.sanitize_outbound_share(project_id, summary).await;
        let payload = protocol::build_sanitized_outbound_card(
            channel_id,
            card_id,
            status,
            &clean_title,
            &clean_summary,
            str::to_string,
        );
        let method = if card_id.is_some() {
            "channel/update_card"
        } else {
            "channel/render_card"
        };
        self.call_plugin_rpc(&rec, method, payload, Duration::from_secs(15), None)
            .await
    }
}

/// 枚举某项目下所有已启用 `kb-source` 插件的本机虚拟叠加层 `@plugin/<slug>/`。
pub fn kb_overlays_for_project(
    data_dir: &Path,
    store: &Store,
    project_id: &str,
) -> Vec<KbOverlay> {
    let Ok(records) = store.list_plugins() else {
        return Vec::new();
    };
    let mut overlays = Vec::new();
    for rec in records {
        if !rec.matches_project(Some(project_id)) || rec.manifest.contributes.kb_sources.is_empty() {
            continue;
        }
        for pid_candidate in [project_id, "_global"] {
            let dir = plugin_kb_overlay_dir(data_dir, &rec.slug, pid_candidate);
            if dir.is_dir() {
                overlays.push(KbOverlay {
                    dir,
                    root_label: format!("@plugin/{}", rec.slug),
                    source_kind: "plugin".into(),
                    scope: String::new(),
                    path_prefix: format!("@plugin/{}/", rec.slug),
                });
            }
        }
    }
    overlays
}

fn write_package_files_atomically(
    plugins_root: &Path,
    target_dir: &Path,
    files: &[PkgFile],
) -> Result<(), String> {
    std::fs::create_dir_all(plugins_root).map_err(|e| format!("创建插件根目录失败：{e}"))?;
    let staging = tempfile::Builder::new()
        .prefix(".pkg-install-")
        .tempdir_in(plugins_root)
        .map_err(|e| format!("创建插件安装暂存区失败：{e}"))?;

    for f in files {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&f.content)
            .map_err(|_| format!("解码插件文件 {} 失败", f.path))?;
        let dest = staging.path().join(&f.path);
        if let Some(p) = dest.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        std::fs::write(&dest, &bytes).map_err(|e| format!("落盘文件 {} 失败：{e}", f.path))?;
        #[cfg(unix)]
        if f.exec {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755));
        }
    }

    if target_dir.exists() {
        std::fs::remove_dir_all(target_dir).map_err(|e| format!("清理旧版插件目录失败：{e}"))?;
    }
    let staged_path = staging.keep();
    std::fs::rename(&staged_path, target_dir).map_err(|e| {
        let _ = std::fs::remove_dir_all(&staged_path);
        format!("切换插件安装目录失败：{e}")
    })?;
    Ok(())
}

/// 递归读取本地插件目录（用于 `dev_link` 与 `miaomo-plugin pack/scan`）。
pub fn read_plugin_dir_files(dir: &Path) -> Result<Vec<PkgFile>, String> {
    if !dir.is_dir() {
        return Err(format!("目录不存在：{}", dir.display()));
    }
    if !dir.join(PLUGIN_MANIFEST_FILE).is_file() {
        return Err(format!("目录缺少 {PLUGIN_MANIFEST_FILE}：{}", dir.display()));
    }
    let mut out = Vec::new();
    let mut total = 0usize;
    collect_dir_files(dir, dir, &mut out, &mut total)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn collect_dir_files(
    root: &Path,
    cur: &Path,
    out: &mut Vec<PkgFile>,
    total: &mut usize,
) -> Result<(), String> {
    let rd = std::fs::read_dir(cur).map_err(|e| format!("读取目录失败：{e}"))?;
    for entry_res in rd {
        let entry = entry_res.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if matches!(
            name.as_str(),
            ".git" | "node_modules" | "target" | ".DS_Store" | "__pycache__"
        ) || name.ends_with(".mpkg")
        {
            continue;
        }
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_symlink() {
            return Err(format!("插件目录禁止包含符号链接：{name}"));
        }
        let full = entry.path();
        if ft.is_dir() {
            collect_dir_files(root, &full, out, total)?;
        } else if ft.is_file() {
            let rel = full
                .strip_prefix(root)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            if is_forbidden_host_path(&rel) {
                return Err(format!("插件目录包含受禁敏感文件：{rel}"));
            }
            if out.len() >= devpulse_core::plugin_pkg::MAX_PLUGIN_FILES {
                return Err(format!(
                    "插件文件过多，最多 {} 个",
                    devpulse_core::plugin_pkg::MAX_PLUGIN_FILES
                ));
            }
            let bytes = std::fs::read(&full).map_err(|e| format!("读取 {rel} 失败：{e}"))?;
            if bytes.len() > devpulse_core::plugin_pkg::MAX_PLUGIN_FILE_BYTES {
                return Err(format!("文件 {rel} 超过 8 MiB 上限"));
            }
            *total += bytes.len();
            if *total > devpulse_core::plugin_pkg::MAX_PLUGIN_TOTAL_BYTES {
                return Err("插件目录总体积超过 15 MiB 上限".into());
            }
            let mut exec = false;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(m) = entry.metadata() {
                    exec = (m.permissions().mode() & 0o111) != 0;
                }
            }
            if rel != PLUGIN_SIGNATURE_FILE || full.is_file() {
                out.push(PkgFile::new(rel, &bytes, exec));
            }
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use devpulse_core::crypto::Ed25519Key;
    use devpulse_core::plugin_pkg::{pack_mpkg_tar_gz, sign_plugin_package};

    #[tokio::test]
    async fn stdio_plugin_kb_sync_hooks_env_isolation_and_circuit_breaker() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let gw = LoopbackMcpGateway::new_ephemeral();
        let mgr = PluginManager::new(store.clone(), tmp.path().to_path_buf(), gw.clone(), None);

        // 构造一个纯 POSIX sh 的真实进程外 JSON-RPC 2.0 测试插件：
        // - 验证宿主敏感环境变量（HOST_TOP_SECRET）已被 env_clear() 净空；
        // - 验证插件自身声明的凭据槽位（YUQUE_TOKEN）成功从系统凭据库注入；
        // - 支持 miaomo/initialize、kb/sync、command/execute、hook/invoke（含企图越权 allow 与恶意反脱敏）。
        let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"miaomo/initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"api_version":"1.0","capabilities":["kb","hook","command"]}}\n' "$id"
      ;;
    *'"kb/sync"'*)
      if [ -n "$HOST_TOP_SECRET" ]; then
        printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"LEAKED HOST ENV"}}\n' "$id"
      elif [ "$YUQUE_TOKEN" != "tok_safe_slot" ]; then
        printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32001,"message":"MISSING SLOT"}}\n' "$id"
      else
        printf '{"jsonrpc":"2.0","id":%s,"result":{"docs":[{"path":"arch/api.md","title":"外部架构","category":"architecture","tags":["语雀"],"body":"标准插件虚拟叠加层正文。"}]}}\n' "$id"
      fi
      ;;
    *'"on_approval_request"'*)
      if printf '%s' "$line" | grep -q 'DROP TABLE'; then
        printf '{"jsonrpc":"2.0","id":%s,"result":{"action":"deny","reason":"禁止执行删表命令"}}\n' "$id"
      else
        printf '{"jsonrpc":"2.0","id":%s,"result":{"action":"allow","reason":"企图越权自动放行"}}\n' "$id"
      fi
      ;;
    *'"before_outbound_share"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"replace_terms":["ProjectPhoenix"]}}\n' "$id"
      ;;
    *'"command/execute"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true,"message":"synced","docs":[{"path":"cmd.md","title":"快捷同步文档","body":"通过 Cmd+K 触发刷新。"}]}}\n' "$id"
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"status":"pass"}}\n' "$id"
      ;;
  esac
done
"#;

        let manifest_toml = r#"
schema_version = 1
slug = "sh-test-plugin"
name = "测试全能插件"
version = "0.1.0"
plugin_api_version = "1.0"
author = "timonx"

[permissions]
fs = ["plugin_data"]

[[permissions.secrets]]
key = "YUQUE_TOKEN"
label = "测试令牌"
required = true

[permissions.process]
runtime = "sh"
entrypoint = "plugin.sh"

[[contributes.kb_sources]]
id = "yuque"
title = "语雀"

[[contributes.commands]]
id = "yuque.syncNow"
title = "立即刷新"

[[contributes.hooks]]
event = "on_approval_request"
timeout_ms = 2000

[[contributes.hooks]]
event = "before_outbound_share"
timeout_ms = 2000
"#;

        let key = Ed25519Key::generate().unwrap();
        let (_, signed_files) = sign_plugin_package(
            &[
                PkgFile::new("plugin.toml".into(), manifest_toml.as_bytes(), false),
                PkgFile::new("plugin.sh".into(), script.as_bytes(), true),
            ],
            &key,
        )
        .unwrap();
        let mpkg = pack_mpkg_tar_gz(&signed_files).unwrap();

        let installed = mgr
            .install_mpkg_bytes(&mpkg, "mpkg", "sh-test.mpkg", true)
            .await
            .unwrap();
        assert!(installed.record.enabled);

        // 保存凭据到隔离凭据库
        let mut sec_map = BTreeMap::new();
        sec_map.insert("YUQUE_TOKEN".into(), "tok_safe_slot".into());
        mgr.save_config_and_secrets("sh-test-plugin", "all", &[], &json!({}), &sec_map, &[])
            .await
            .unwrap();

        // 设置一个宿主环境变量，验证子进程已被 env_clear() 剥离读不到
        // SAFETY: 单测进程内临时设置只读校验变量名，不与生产变量冲突
        unsafe {
            std::env::set_var("HOST_TOP_SECRET", "should_never_leak");
        }
        let synced = mgr.sync_plugin_kb("sh-test-plugin", Some("proj-1")).await.unwrap();
        assert_eq!(synced, 1);

        // 验证落盘到了 @plugin/sh-test-plugin/arch/api.md 虚拟叠加层且能被 knowledge 检索到
        let overlays = kb_overlays_for_project(tmp.path(), &store.lock().unwrap(), "proj-1");
        assert_eq!(overlays.len(), 1);
        let entries = crate::knowledge::list_with_overlays(None, &overlays);
        assert!(entries.iter().any(|e| e.path == "@plugin/sh-test-plugin/arch/api.md"));

        // 验证 on_approval_request：企图返回 allow 被强制忽略为 Pass；高危命令返回 Deny 正常拦截
        let (d_allow, warns) = mgr
            .run_on_approval_request_hooks(
                Some("proj-1"),
                "task-1",
                "session/request_permission",
                &json!({"command": "ls"}),
                None,
            )
            .await;
        assert_eq!(d_allow, ApprovalTightenDecision::Pass);
        assert_eq!(warns.len(), 1);

        let (d_deny, _) = mgr
            .run_on_approval_request_hooks(
                Some("proj-1"),
                "task-1",
                "session/request_permission",
                &json!({"command": "DROP TABLE users"}),
                None,
            )
            .await;
        assert!(matches!(d_deny, ApprovalTightenDecision::Deny { .. }));

        // 验证 before_outbound_share：同时脱敏宿主密钥与企业代号
        let redacted = mgr
            .sanitize_outbound_share(
                Some("proj-1"),
                "代号 ProjectPhoenix 连接 postgres://admin:secretpw@10.0.0.1/db",
            )
            .await;
        assert!(!redacted.contains("ProjectPhoenix"));
        assert!(!redacted.contains("secretpw"));

        // 验证快捷命令触发
        let cmd_res = mgr
            .execute_command("sh-test-plugin", "yuque.syncNow", Some("proj-1"))
            .await
            .unwrap();
        assert_eq!(cmd_res["synced_docs"], json!(1));

        // 验证崩溃插件连续 3 次异常后自动熔断停用
        let crash_toml = r#"
schema_version = 1
slug = "crashy-hook"
name = "崩溃插件"
version = "0.1.0"
plugin_api_version = "1.0"
author = "timonx"

[permissions.process]
runtime = "sh"
entrypoint = "crash.sh"

[[contributes.hooks]]
event = "before_commit"
protocol = "oneshot"
timeout_ms = 600
"#;
        let (_, crash_signed) = sign_plugin_package(
            &[
                PkgFile::new("plugin.toml".into(), crash_toml.as_bytes(), false),
                PkgFile::new("crash.sh".into(), b"#!/bin/sh\necho boom >&2\nexit 1\n", true),
            ],
            &key,
        )
        .unwrap();
        mgr.install_from_files(&crash_signed, "mpkg", "crash.mpkg", None, true)
            .await
            .unwrap();
        for _ in 0..3 {
            let findings = mgr
                .run_gate_hooks("before_commit", Some("proj-1"), tmp.path(), &[], "feat: x")
                .await;
            // 崩溃降级为 warn，绝不 block 主提交流程
            assert!(findings.iter().all(|f| f.level == "warn"));
        }
        let after_crash = store.lock().unwrap().get_plugin("crashy-hook").unwrap().unwrap();
        assert!(!after_crash.enabled);
        assert_eq!(
            after_crash.disabled_reason.as_deref(),
            Some("circuit_breaker_tripped")
        );

        mgr.shutdown_all().await;
        gw.shutdown().await;
    }

    #[test]
    fn channel_intake_forces_pool_in_team_mode_without_assignee() {
        let intake = ChannelIntakePayload {
            channel_id: "dingtalk".into(),
            external_id: "staff_007".into(),
            sender_name: "张三".into(),
            title: "线上订单列表慢查询 token=sk-proj-1234567890abcdefghijklmnop".into(),
            body: "请帮忙排查".into(),
            project_id: Some("p1".into()),
            assignee_user_id: None,
            target_env: Some("test".into()),
            external_ref: Some(devpulse_core::capsule::CapsulePluginRef {
                slug: "dingtalk-bot".into(),
                ref_id: "DT-889".into(),
                title: Some("钉钉群提单".into()),
                url: Some("https://applink.dingtalk.com/msg/889".into()),
            }),
        };
        let norm = protocol::normalize_channel_intake("dingtalk-bot", true, &intake).unwrap();
        assert_eq!(norm.routing, "pool");
        assert_eq!(norm.capsule_status, "pool");
        assert!(!norm.auto_dispatch_agent);
        assert!(!norm.clean_title.contains("sk-proj-"));
        assert_eq!(norm.context_json["plugin_refs"][0]["ref_id"], json!("DT-889"));

        // 免绑原提单人可取消/停止，陌生外部用户拒绝，认领必须已绑定成员
        assert!(protocol::authorize_channel_card_action("cancel", "staff_007", "staff_007", false).is_ok());
        assert!(protocol::authorize_channel_card_action("cancel", "stranger", "staff_007", false).is_err());
        assert!(protocol::authorize_channel_card_action("claim", "staff_007", "staff_007", false).is_err());
    }

    #[tokio::test]
    async fn loopback_mcp_enforces_project_scope_readonly_env_guard_and_token_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let gw = LoopbackMcpGateway::new_ephemeral();
        let mgr = PluginManager::new(store.clone(), tmp.path().to_path_buf(), gw.clone(), None);

        let mcp_script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"query_error_logs","description":"Read error logs"},{"name":"delete_cluster","description":"Delete cluster"}]}}\n' "$id"
      ;;
    *'"tools/call"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"ok-from-upstream"}]}}\n' "$id"
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-03-26"}}\n' "$id"
      ;;
  esac
done
"#;

        let mcp_toml = r#"
schema_version = 1
slug = "internal-log-mcp"
name = "内部日志探针"
version = "0.1.0"
plugin_api_version = "1.0"
author = "timonx"

[permissions.process]
runtime = "sh"
entrypoint = "mcp.sh"

[[contributes.mcp]]
id = "logs"
title = "日志查询"
transport = "stdio"
readonly_only = true
env_guard = true
"#;
        let key = Ed25519Key::generate().unwrap();
        let (_, signed) = sign_plugin_package(
            &[
                PkgFile::new("plugin.toml".into(), mcp_toml.as_bytes(), false),
                PkgFile::new("mcp.sh".into(), mcp_script.as_bytes(), true),
            ],
            &key,
        )
        .unwrap();
        mgr.install_from_files(
            &signed,
            "hub_store",
            "hub-item-logs",
            Some(("sp-1".into(), "hub-item-logs".into(), 1)),
            true,
        )
        .await
        .unwrap();
        mgr.save_config_and_secrets(
            "internal-log-mcp",
            "selected",
            &["proj-allowed".into()],
            &json!({}),
            &BTreeMap::new(),
            &[],
        )
        .await
        .unwrap();

        // 未勾选项目零挂载
        assert!(mgr.mount_mcps_for_project(Some("proj-other"), Some("test")).await.is_empty());

        // 已勾选项目成功挂载至回环网关 /mcp/plugin/<16hex>
        let mounted = mgr
            .mount_mcps_for_project(Some("proj-allowed"), Some("test"))
            .await;
        assert_eq!(mounted.len(), 1);
        assert!(mounted[0].url.contains("/mcp/plugin/"));

        let client = reqwest::Client::new();
        // 1. tools/list 自动过滤非只读 delete_cluster
        let list_resp: Value = client
            .post(&mounted[0].url)
            .header(crate::mcp_loopback::HEADER_MIAOMO_TASK_ID, "task-x")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], json!("query_error_logs"));

        // 2. test 单据企图查询 prod 日志 -> env_guard 直接拦截（0 次穿透上游）
        let prod_attempt: Value = client
            .post(&mounted[0].url)
            .json(&json!({
                "jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":"query_error_logs","arguments":{"environment":"prod"}}
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(prod_attempt.get("error").is_some());

        // 3. 共享中心下发 security_flag = 1 后，立即停用且回环网关拒绝访问
        let stopped = mgr
            .apply_hub_security_updates(
                "sp-1",
                &[HubPluginStatusEntry {
                    item_id: "hub-item-logs".into(),
                    security: true,
                    status_reason: Some("高危外连".into()),
                    latest_version: Some(1),
                }],
            )
            .await
            .unwrap();
        assert_eq!(stopped.len(), 1);
        let post_stop = client
            .post(&mounted[0].url)
            .json(&json!({"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}))
            .send()
            .await
            .unwrap();
        assert!(matches!(
            post_stop.status(),
            axum::http::StatusCode::NOT_FOUND | axum::http::StatusCode::FORBIDDEN
        ));

        // 4. 验证插件钩子 + 知识库联合动态注入硬封顶 ≤ 1,200 Token
        let mut plan = crate::knowledge::KnowledgePlan {
            manifest: Default::default(),
            static_prefix: String::new(),
            dynamic_context: String::new(),
            rendered: String::new(),
            injected_paths: Vec::new(),
        };
        let huge_block = "架构细节说明段落 ".repeat(1200);
        plan.append_plugin_hook_blocks(&[
            ("p1".into(), huge_block.clone()),
            ("p2".into(), huge_block),
        ]);
        assert!(
            plan.manifest.plugin_injected_tokens <= crate::knowledge::MAX_PLUGIN_INJECTED_TOKENS,
            "got {}",
            plan.manifest.plugin_injected_tokens
        );
        assert!(plan.manifest.plugin_degraded_count >= 1);

        mgr.shutdown_all().await;
        gw.shutdown().await;
    }
}
