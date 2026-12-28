//! 飞书文档绑定服务（个人版直连：安全凭据库 + 本地 OAuth 授权 + 轮询同步 + 一键转任务 + 知识库同步）。

pub mod bot;
pub mod parser;
pub mod secrets;
pub mod single_app;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use devpulse_core::Store;
use devpulse_core::feishu::*;
use devpulse_core::ids::now_ms;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use self::secrets::SecretVault;
use self::single_app::DocCredentials;

const DEFAULT_API_BASE: &str = "https://open.feishu.cn";
const DEFAULT_OAUTH_PORT: u16 = 17879;
const DEFAULT_POLL_INTERVAL_SECS: u64 = 300;
const OAUTH_SCOPES: &str = "docx:document:readonly bitable:app:readonly sheets:spreadsheet:readonly drive:drive:readonly wiki:wiki:readonly contact:user.base:readonly offline_access";

const META_APP_ID: &str = "feishu_app_id";
const META_API_BASE: &str = "feishu_api_base";
const META_OAUTH_PORT: &str = "feishu_oauth_port";
const META_POLL_ENABLED: &str = "feishu_poll_enabled";
const META_POLL_INTERVAL: &str = "feishu_poll_interval_secs";
const META_IDENTITY: &str = "feishu_identity";
const META_USER_NAMES: &str = "feishu_user_names";

/// 保存飞书应用配置入参（`app_secret` 仅在用户主动填写时写入加密保险箱；`clear_secret` 清除）。
#[derive(Debug, Clone, Deserialize)]
pub struct SaveFeishuConfig {
    pub app_id: String,
    #[serde(default)]
    pub app_secret: Option<String>,
    #[serde(default)]
    pub clear_secret: bool,
    #[serde(default)]
    pub api_base: Option<String>,
    #[serde(default)]
    pub oauth_port: Option<u16>,
    #[serde(default)]
    pub poll_enabled: Option<bool>,
    #[serde(default)]
    pub poll_interval_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FeishuTestResult {
    pub ok: bool,
    pub message: String,
    pub tenant_token_ok: bool,
    pub user_bound: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FeishuOAuthStart {
    pub authorize_url: String,
    pub redirect_uri: String,
    pub state: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct FeishuSyncReport {
    pub binding: FeishuBinding,
    pub fetched_items: usize,
    pub new_items: usize,
    pub changed_items: usize,
    /// 已从飞书删除、本次收起的条目数
    pub closed_items: usize,
    pub new_mentions: Vec<FeishuItem>,
    pub kb_synced: bool,
    pub kb_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct FeishuTaskDraft {
    pub item_id: String,
    pub project_id: String,
    pub title: String,
    pub prompt: String,
    pub source_url: String,
    pub binding_title: String,
    pub table_name: Option<String>,
    pub item_type: FeishuItemType,
}

struct TenantTokenCache {
    app_id: String,
    token: String,
    expires_at: i64,
}

struct PendingOAuth {
    state: String,
    redirect_uri: String,
    expires_at: i64,
    cancel: Option<oneshot::Sender<()>>,
}

pub struct FeishuService {
    store: Arc<Mutex<Store>>,
    data_dir: std::sync::RwLock<PathBuf>,
    vault: Arc<SecretVault>,
    refresh_gate: tokio::sync::Mutex<()>,
    http: reqwest::Client,
    tenant_cache: Mutex<Option<TenantTokenCache>>,
    pending_oauth: Mutex<Option<PendingOAuth>>,
}

impl FeishuService {
    pub fn new(store: Arc<Mutex<Store>>, data_dir: impl Into<PathBuf>) -> Self {
        let dir = data_dir.into();
        Self {
            store,
            vault: Arc::new(SecretVault::new(dir.clone())),
            data_dir: std::sync::RwLock::new(dir),
            refresh_gate: Default::default(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .expect("feishu http client"),
            tenant_cache: Mutex::new(None),
            pending_oauth: Mutex::new(None),
        }
    }

    pub fn vault(&self) -> Arc<SecretVault> {
        self.vault.clone()
    }

    pub fn set_data_dir(&self, data_dir: impl Into<PathBuf>) {
        let dir = data_dir.into();
        self.vault.set_data_dir(dir.clone());
        *self.data_dir.write().unwrap_or_else(|e| e.into_inner()) = dir;
    }

    fn current_data_dir(&self) -> PathBuf {
        self.data_dir.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn lock_store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 返回脱敏配置视图（绝不含 App Secret / OAuth Token 明文）。
    pub fn config_view(&self) -> Result<FeishuConfigView, String> {
        let sec = self.vault.load().unwrap_or_default();
        let s = self.lock_store();
        let creds = DocCredentials::resolve(&s, &sec)?;
        let oauth_port = s
            .meta_get(META_OAUTH_PORT)
            .map_err(|e| e.to_string())?
            .and_then(|v| v.parse::<u16>().ok())
            .filter(|p| *p >= 1024)
            .unwrap_or(DEFAULT_OAUTH_PORT);
        let poll_enabled = s
            .meta_get(META_POLL_ENABLED)
            .map_err(|e| e.to_string())?
            .map(|v| v != "0" && v != "false")
            .unwrap_or(true);
        let poll_interval_secs = s
            .meta_get(META_POLL_INTERVAL)
            .map_err(|e| e.to_string())?
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(DEFAULT_POLL_INTERVAL_SECS)
            .clamp(60, 3600);
        let mut identity = s
            .meta_get(META_IDENTITY)
            .map_err(|e| e.to_string())?
            .and_then(|raw| serde_json::from_str::<FeishuIdentity>(&raw).ok());
        drop(s);

        let filled = |t: &Option<String>| t.as_deref().is_some_and(|t| !t.is_empty());
        let user_authorized = identity.is_some() && (filled(&sec.user_access_token) || filled(&sec.user_refresh_token));
        if identity.is_none() {
            identity = creds.owner_identity();
        }
        if let Some(id) = identity.as_mut() {
            id.token_expires_at = sec.token_expires_at;
            id.has_refresh_token = sec.user_refresh_token.as_deref().is_some_and(|t| !t.is_empty());
        }

        Ok(FeishuConfigView {
            app_id: creds.app_id,
            has_app_secret: creds.app_secret.is_some(),
            redirect_uri: format!("http://127.0.0.1:{oauth_port}/feishu/oauth/callback"),
            api_base: creds.api_base,
            oauth_port,
            poll_enabled,
            poll_interval_secs,
            storage_backend: self.vault.backend_name().to_string(),
            identity,
            shared_with_bot: creds.shared,
            user_authorized,
        })
    }

    pub fn save_config(&self, req: SaveFeishuConfig) -> Result<FeishuConfigView, String> {
        let app_id = req.app_id.trim().to_string();
        let api_base = req.api_base.as_deref().map(normalize_api_base).transpose()?;
        if req.oauth_port.is_some_and(|p| p < 1024) {
            return Err("本地 OAuth 回调端口需在 1024–65535 之间".into());
        }
        let secret = req.app_secret.as_deref().map(str::trim).filter(|s| !s.is_empty());

        // 与机器人共用时界面回传的就是机器人的 App ID：没有另填密钥就不必单独占用文档槽位
        let same_as_bot = {
            let mut s = self.lock_store();
            let get = |s: &Store, k: &str| s.meta_get(k).map(|v| v.unwrap_or_default()).map_err(|e| e.to_string());
            let same_as_bot = !app_id.is_empty() && get(&s, bot::META_BOT_APP_ID)? == app_id;
            let keep_shared = same_as_bot && get(&s, META_APP_ID)?.is_empty() && secret.is_none();
            let mut set = |k: &str, v: Option<&str>| s.meta_set(k, v).map_err(|e| e.to_string());
            if req.clear_secret {
                // 移除单独的文档应用；有机器人时随即改为共用
                set(META_APP_ID, None)?;
            } else if !keep_shared {
                set(META_APP_ID, (!app_id.is_empty()).then_some(app_id.as_str()))?;
            }
            // 未提交的项保持原值，避免只改同步频率却把地区和端口重置为默认
            if let Some(base) = &api_base {
                set(META_API_BASE, Some(base))?;
            }
            if let Some(port) = req.oauth_port {
                set(META_OAUTH_PORT, Some(&port.to_string()))?;
            }
            if let Some(en) = req.poll_enabled {
                set(META_POLL_ENABLED, Some(if en { "1" } else { "0" }))?;
            }
            if let Some(secs) = req.poll_interval_secs {
                set(META_POLL_INTERVAL, Some(&secs.clamp(60, 3600).to_string()))?;
            }
            same_as_bot
        };

        if req.clear_secret {
            self.vault.update(|sec| {
                sec.app_secret = None;
            })?;
        } else if let Some(secret) = secret {
            self.vault.update(|sec| {
                sec.app_secret = Some(secret.to_string());
                if same_as_bot {
                    sec.bot_app_secret = Some(secret.to_string());
                }
            })?;
        }
        *self.tenant_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.config_view()
    }

    pub async fn test_connection(&self) -> Result<FeishuTestResult, String> {
        let cfg = self.config_view()?;
        if cfg.app_id.is_empty() || !cfg.has_app_secret {
            return Err("请先填写并保存飞书自建应用的 App ID 和 App Secret".into());
        }
        let _ = self.tenant_access_token(true).await?;
        let user_bound = cfg.identity.is_some();
        Ok(FeishuTestResult {
            ok: true,
            message: if user_bound {
                "密钥有效，已授权你的飞书身份".into()
            } else {
                "密钥有效（建议继续点「打开飞书授权」，以读取你有权限的文档和 @提及）".into()
            },
            tenant_token_ok: true,
            user_bound,
        })
    }

    /// 启动本地回环 OAuth 回调监听并生成飞书授权页 URL。
    /// `on_done` 在回调完成后通知上层（如桌面端发送 Tauri 事件）。
    pub async fn start_oauth(
        self: &Arc<Self>,
        on_done: Option<Arc<dyn Fn(Result<FeishuIdentity, String>) + Send + Sync>>,
    ) -> Result<FeishuOAuthStart, String> {
        let cfg = self.config_view()?;
        if cfg.app_id.is_empty() || !cfg.has_app_secret {
            return Err("请先填写并保存飞书自建应用的 App ID 和 App Secret".into());
        }

        // 停止上一个未完成的监听，释放端口
        if let Some(mut prev) = self.pending_oauth.lock().unwrap_or_else(|e| e.into_inner()).take()
            && let Some(tx) = prev.cancel.take()
        {
            let _ = tx.send(());
        }

        let listener = TcpListener::bind(("127.0.0.1", cfg.oauth_port))
            .await
            .map_err(|e| format!("无法监听本地 OAuth 回调端口 {}：{e}（可在设置更换端口）", cfg.oauth_port))?;
        let actual_port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let redirect_uri = format!("http://127.0.0.1:{actual_port}/feishu/oauth/callback");

        let mut rand_bytes = [0u8; 16];
        getrandom::fill(&mut rand_bytes).map_err(|e| format!("生成 state 失败：{e}"))?;
        let state = hex::encode(rand_bytes);
        let expires_at = now_ms() + 180_000;
        let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();

        *self.pending_oauth.lock().unwrap_or_else(|e| e.into_inner()) = Some(PendingOAuth {
            state: state.clone(),
            redirect_uri: redirect_uri.clone(),
            expires_at,
            cancel: Some(cancel_tx),
        });

        let authorize_url = build_authorize_url(&cfg.api_base, &cfg.app_id, &redirect_uri, &state);
        let svc = Arc::clone(self);
        let expected_state = state.clone();

        tokio::spawn(async move {
            let accept_fut = async {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let mut buf = vec![0u8; 8192];
                    let n = match stream.read(&mut buf).await {
                        Ok(n) if n > 0 => n,
                        _ => continue,
                    };
                    let req_line = String::from_utf8_lossy(&buf[..n])
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    let target = req_line.split_whitespace().nth(1).unwrap_or("/");
                    if !target.starts_with("/feishu/oauth/callback") {
                        let _ = write_http_html(&mut stream, 404, "Not Found", "路径不存在").await;
                        continue;
                    }
                    let parsed = url::Url::parse(&format!("http://127.0.0.1{target}"));
                    let (code, got_state, err_desc) = match parsed {
                        Ok(u) => {
                            let mut code = None;
                            let mut st = None;
                            let mut err = None;
                            for (k, v) in u.query_pairs() {
                                match k.as_ref() {
                                    "code" => code = Some(v.into_owned()),
                                    "state" => st = Some(v.into_owned()),
                                    "error" | "error_description" => err = Some(v.into_owned()),
                                    _ => {}
                                }
                            }
                            (code, st, err)
                        }
                        Err(_) => (None, None, Some("回调参数解析失败".into())),
                    };

                    if let Some(e) = err_desc {
                        let _ = write_http_html(&mut stream, 400, "授权取消", &format!("飞书返回错误：{e}")).await;
                        if let Some(cb) = &on_done {
                            cb(Err(format!("飞书授权未完成：{e}")));
                        }
                        break;
                    }
                    let (Some(code), Some(got_state)) = (code, got_state) else {
                        let _ = write_http_html(&mut stream, 400, "缺少参数", "缺少 code 或 state 参数").await;
                        continue;
                    };
                    if got_state != expected_state {
                        let _ = write_http_html(&mut stream, 400, "校验失败", "OAuth state 不匹配，请回到 DevPulse 重新发起授权").await;
                        if let Some(cb) = &on_done {
                            cb(Err("OAuth state 校验失败".into()));
                        }
                        break;
                    }
                    match svc.complete_oauth_code_inner(&code, Some(&got_state), false).await {
                        Ok(id) => {
                            let _ = write_http_html(
                                &mut stream,
                                200,
                                "授权成功",
                                &format!("已绑定飞书身份：{}，现在可以关闭此页面返回 DevPulse。", html_escape(&id.name)),
                            )
                            .await;
                            if let Some(cb) = &on_done {
                                cb(Ok(id));
                            }
                        }
                        Err(e) => {
                            let safe = svc.vault.redact(&e);
                            let _ = write_http_html(&mut stream, 500, "绑定失败", &html_escape(&safe)).await;
                            if let Some(cb) = &on_done {
                                cb(Err(safe));
                            }
                        }
                    }
                    break;
                }
            };

            tokio::select! {
                _ = accept_fut => {}
                Ok(()) = &mut cancel_rx => {}
                _ = tokio::time::sleep(Duration::from_secs(180)) => {}
            }
            let mut guard = svc.pending_oauth.lock().unwrap_or_else(|e| e.into_inner());
            if guard.as_ref().is_some_and(|p| p.state == expected_state) {
                *guard = None;
            }
        });

        Ok(FeishuOAuthStart {
            authorize_url,
            redirect_uri,
            state,
            expires_at,
        })
    }

    /// 完成 OAuth 授权码换取 Token 与用户信息（支持回调自动触发或手动粘贴完整回调链接/授权码）。
    pub async fn complete_oauth_code(&self, raw_input: &str, expected_state: Option<&str>) -> Result<FeishuIdentity, String> {
        self.complete_oauth_code_inner(raw_input, expected_state, true).await
    }

    async fn complete_oauth_code_inner(
        &self,
        raw_input: &str,
        expected_state: Option<&str>,
        cancel_listener: bool,
    ) -> Result<FeishuIdentity, String> {
        let (code, input_state) = extract_code_and_state(raw_input)?;
        let pending_redirect = {
            let mut g = self.pending_oauth.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(p) = g.as_ref() {
                if now_ms() > p.expires_at {
                    *g = None;
                    return Err("本次授权会话已过期，请重新点击「打开飞书授权」".into());
                }
                if let Some(st) = expected_state.or(input_state.as_deref())
                    && st != p.state
                {
                    return Err("OAuth state 校验不通过，请重新发起授权".into());
                }
                let redir = p.redirect_uri.clone();
                if let Some(mut old) = g.take()
                    && cancel_listener
                    && let Some(tx) = old.cancel.take()
                {
                    let _ = tx.send(());
                }
                Some(redir)
            } else {
                None
            }
        };

        let cfg = self.config_view()?;
        let sec = self.vault.load()?;
        let creds = DocCredentials::resolve(&self.lock_store(), &sec)?;
        let app_secret = creds.app_secret.as_deref().ok_or_else(|| "尚未配置 App Secret".to_string())?;
        let redirect_uri = pending_redirect.unwrap_or(cfg.redirect_uri.clone());

        // 优先使用飞书 OAuth v2 `/open-apis/authen/v2/oauth/token`，不兼容时回退 v1 oidc
        let (access_token, refresh_token, expires_in) = self
            .exchange_oauth_token(&cfg.api_base, &cfg.app_id, app_secret, &code, &redirect_uri)
            .await
            .map_err(|e| self.vault.redact(&e))?;

        let user = self
            .fetch_user_info(&cfg.api_base, &access_token)
            .await
            .map_err(|e| self.vault.redact(&e))?;

        let now = now_ms();
        let expires_at = now + (expires_in.max(60) * 1000);
        self.vault.update(|s| {
            s.user_access_token = Some(access_token);
            s.user_refresh_token = refresh_token.clone();
            s.token_expires_at = Some(expires_at);
        })?;

        let identity = FeishuIdentity {
            open_id: user.open_id,
            union_id: user.union_id,
            tenant_key: user.tenant_key,
            name: user.name,
            avatar_url: user.avatar_url,
            bound_at: now,
            token_expires_at: Some(expires_at),
            has_refresh_token: refresh_token.is_some(),
        };
        let encoded = serde_json::to_string(&identity).map_err(|e| e.to_string())?;
        self.lock_store()
            .meta_set(META_IDENTITY, Some(&encoded))
            .map_err(|e| e.to_string())?;

        Ok(identity)
    }

    pub fn unbind_oauth(&self) -> Result<(), String> {
        self.vault.update(|s| {
            s.user_access_token = None;
            s.user_refresh_token = None;
            s.token_expires_at = None;
        })?;
        self.lock_store()
            .meta_set(META_IDENTITY, None)
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    // ---------------------------------------------------------------- 文档绑定与条目操作

    pub fn list_bindings(&self, project_id: Option<&str>) -> Result<Vec<FeishuBinding>, String> {
        self.lock_store().list_feishu_bindings(project_id).map_err(|e| e.to_string())
    }

    pub fn add_binding(&self, input: NewFeishuBinding) -> Result<FeishuBinding, String> {
        self.lock_store().add_feishu_binding(input).map_err(|e| e.to_string())
    }

    pub fn update_binding(
        &self,
        id: &str,
        title: Option<&str>,
        kind: Option<FeishuDocKind>,
        sync_to_kb: Option<bool>,
        poll_enabled: Option<bool>,
    ) -> Result<FeishuBinding, String> {
        self.lock_store()
            .update_feishu_binding_opts(id, title, kind, sync_to_kb, poll_enabled)
            .map_err(|e| e.to_string())
    }

    pub fn remove_binding(&self, id: &str) -> Result<(), String> {
        self.lock_store().remove_feishu_binding(id).map_err(|e| e.to_string())
    }

    pub fn list_items(&self, project_id: Option<&str>, binding_id: Option<&str>) -> Result<Vec<FeishuItem>, String> {
        self.lock_store()
            .list_feishu_items(project_id, binding_id)
            .map_err(|e| e.to_string())
    }

    pub fn set_item_status(&self, id: &str, status: FeishuItemStatus, linked_task_id: Option<&str>) -> Result<FeishuItem, String> {
        self.lock_store()
            .set_feishu_item_status(id, status, linked_task_id)
            .map_err(|e| e.to_string())
    }

    pub fn mention_sources(&self) -> Result<Vec<FeishuMentionSource>, String> {
        self.lock_store().feishu_mention_sources().map_err(|e| e.to_string())
    }

    pub fn open_mention_count(&self) -> Result<i64, String> {
        self.lock_store().count_open_feishu_mentions().map_err(|e| e.to_string())
    }

    pub fn prepare_task_draft(&self, item_id: &str) -> Result<FeishuTaskDraft, String> {
        let s = self.lock_store();
        let item = s.get_feishu_item(item_id).map_err(|e| e.to_string())?;
        let binding = s.get_feishu_binding(&item.binding_id).map_err(|e| e.to_string())?;
        let project = s.get_project(&item.project_id).map_err(|e| e.to_string())?;
        Ok(FeishuTaskDraft {
            item_id: item.id.clone(),
            project_id: item.project_id.clone(),
            title: build_task_title(&item),
            prompt: build_task_prompt(&project.project.name, &binding, &item),
            source_url: item.source_url,
            binding_title: binding.title,
            table_name: item.table_name,
            item_type: item.item_type,
        })
    }

    // ---------------------------------------------------------------- 轮询与知识库同步

    pub async fn sync_binding(&self, binding_id: &str) -> Result<FeishuSyncReport, String> {
        let (binding, project_root) = {
            let s = self.lock_store();
            let b = s.get_feishu_binding(binding_id).map_err(|e| e.to_string())?;
            let p = s.get_project(&b.project_id).map_err(|e| e.to_string())?;
            (b, p.local_path.map(PathBuf::from))
        };

        let result = self.sync_binding_inner(&binding, project_root.as_deref()).await;
        match result {
            Ok(report) => Ok(report),
            Err(raw_err) => {
                let safe = self.vault.redact(&raw_err);
                let _ = self.lock_store().record_feishu_poll_state(
                    &binding.id,
                    None,
                    None,
                    None,
                    None,
                    None,
                    false,
                    Some(&safe),
                );
                Err(safe)
            }
        }
    }

    pub async fn poll_all_enabled(&self) -> Result<Vec<FeishuSyncReport>, String> {
        let cfg = self.config_view()?;
        if !cfg.poll_enabled || cfg.app_id.is_empty() || !cfg.has_app_secret {
            return Ok(Vec::new());
        }
        let bindings: Vec<FeishuBinding> = self
            .list_bindings(None)?
            .into_iter()
            .filter(|b| b.poll_enabled)
            .collect();
        let mut reports = Vec::new();
        for b in bindings {
            if let Ok(r) = self.sync_binding(&b.id).await {
                reports.push(r);
            }
        }
        Ok(reports)
    }

    async fn sync_binding_inner(
        &self,
        binding: &FeishuBinding,
        project_root: Option<&std::path::Path>,
    ) -> Result<FeishuSyncReport, String> {
        let cfg = self.config_view()?;
        if cfg.app_id.is_empty() || !cfg.has_app_secret {
            return Err("还没设置读取文档用的飞书应用，请先到「设置 → 飞书」扫码创建机器人，或在「读取飞书表格与文档 → 高级设置」里填写".into());
        }
        let token = self.active_bearer_token().await?;
        let my_open_id = cfg.identity.as_ref().map(|i| i.open_id.clone());
        let my_name = cfg.identity.as_ref().map(|i| i.name.clone());
        let mut user_names = self.load_cached_user_names();
        if let (Some(oid), Some(name)) = (my_open_id.as_deref(), my_name.as_deref())
            && !oid.is_empty()
            && !name.is_empty()
        {
            user_names.insert(oid.to_string(), name.to_string());
        }
        let mut unresolved_ids: HashSet<String> = HashSet::new();

        // 1. 若绑定的是知识库节点，先解析出底层文档类型与 token
        let (effective_type, effective_token, mut doc_title) = if binding.doc_type == FeishuDocType::Wiki {
            self.resolve_wiki_node(&cfg.api_base, &token, &binding.doc_token).await?
        } else {
            (binding.doc_type, binding.doc_token.clone(), binding.title.clone())
        };

        // 2. 先拉取文档评论（先收集其中出现的 open_id，待子表收割 + 通讯录批量补全人名后再解析）
        let file_type = match effective_type {
            FeishuDocType::Docx => devpulse_feishu::api::normalize_drive_comment_file_type(
                "docx",
                &effective_token,
                Some(&binding.doc_url),
            )
            .unwrap_or("docx"),
            FeishuDocType::Bitable => "bitable",
            FeishuDocType::Sheet => "sheet",
            FeishuDocType::Wiki => "docx",
        };
        let mut warnings = Vec::new();
        let mut scope = FeishuFetchedScope { comments: true, ..Default::default() };
        let raw_comments = match self.fetch_comments(&cfg.api_base, &token, &effective_token, file_type).await {
            Ok(v) => v,
            Err(e) if effective_type == FeishuDocType::Bitable && e.contains("99992402") => {
                // 仅在飞书服务端实际拒绝 file_type=bitable（返回 99992402）时静默收敛，不误报同步告警
                Vec::new()
            }
            Err(e) if file_type == "docx" && e.contains("99992402") => {
                // 兼容旧版 /docs/ 云文档在 URL 中被归为 docx 时自动用 file_type=doc 重试一次
                self.fetch_comments(&cfg.api_base, &token, &effective_token, "doc")
                    .await
                    .unwrap_or_else(|e2| {
                        scope.comments = false;
                        warnings.push(format!("评论同步不完整：{}", self.vault.redact(&e2)));
                        Vec::new()
                    })
            }
            Err(e) => {
                scope.comments = false;
                warnings.push(format!("评论同步不完整：{}", self.vault.redact(&e)));
                Vec::new()
            }
        };
        parser::collect_comment_open_ids(&raw_comments, &mut unresolved_ids);

        let mut extracted_items: Vec<UpsertFeishuItem> = Vec::new();
        let mut markdown_body = String::new();
        let mut resolved_table_id = binding.table_id.clone();
        let mut sub_tables: Option<Vec<FeishuSubTable>> = None;
        let mut revision: Option<String> = None;

        // 3. 按文档类型拉取全部子表/正文原始数据并收割人名
        match effective_type {
            FeishuDocType::Bitable => {
                let (title_opt, fetched_tables, listed_all) = self
                    .fetch_bitable_all_tables(&cfg.api_base, &token, &effective_token, binding.table_id.as_deref())
                    .await?;
                if let Some(t) = title_opt.filter(|s| !s.is_empty()) {
                    doc_title = t;
                }
                scope.all_tables = listed_all;
                for ft in &fetched_tables {
                    parser::harvest_bitable_users(&ft.records, &mut user_names, &mut unresolved_ids);
                }
                self.resolve_missing_user_names(&cfg.api_base, &token, &mut user_names, &unresolved_ids)
                    .await;

                let mut sub_meta = Vec::new();
                let mut md_sections = Vec::new();
                let mut total_records = 0usize;
                for ft in fetched_tables {
                    let sub_kind = parser::infer_subtable_kind(&ft.name, binding.kind);
                    let (mut bit_items, md) = parser::parse_bitable_records(
                        binding,
                        Some(&ft.table_id),
                        Some(&ft.name),
                        sub_kind,
                        my_open_id.as_deref(),
                        my_name.as_deref(),
                        &user_names,
                        &ft.fields,
                        &ft.records,
                    );
                    total_records += bit_items.len();
                    scope.table_ids.push(ft.table_id.clone());
                    sub_meta.push(FeishuSubTable {
                        table_id: ft.table_id,
                        name: ft.name.clone(),
                        kind: sub_kind,
                        record_count: bit_items.len(),
                    });
                    if !md.trim().is_empty() {
                        md_sections.push(format!("## {}\n\n{md}", ft.name));
                    }
                    extracted_items.append(&mut bit_items);
                }
                if resolved_table_id.is_none() {
                    resolved_table_id = sub_meta.first().map(|t| t.table_id.clone());
                }
                markdown_body = md_sections.join("\n\n");
                revision = Some(format!("tables:{}:records:{total_records}", sub_meta.len()));
                sub_tables = Some(sub_meta);
            }
            FeishuDocType::Docx => {
                let (title_opt, rev_opt, blocks) = self.fetch_docx(&cfg.api_base, &token, &effective_token).await?;
                if let Some(t) = title_opt.filter(|s| !s.is_empty()) {
                    doc_title = t;
                }
                revision = rev_opt;
                parser::collect_docx_open_ids(&blocks, &mut unresolved_ids);
                self.resolve_missing_user_names(&cfg.api_base, &token, &mut user_names, &unresolved_ids)
                    .await;
                let (mut doc_items, md) = parser::parse_docx_blocks(
                    binding,
                    my_open_id.as_deref(),
                    my_name.as_deref(),
                    &user_names,
                    &blocks,
                );
                extracted_items.append(&mut doc_items);
                scope.body = true;
                markdown_body = md;
            }
            FeishuDocType::Sheet => {
                let (title_opt, sheets, listed_all) = self
                    .fetch_all_sheets(&cfg.api_base, &token, &effective_token, resolved_table_id.as_deref())
                    .await?;
                scope.all_tables = listed_all;
                if let Some(t) = title_opt.filter(|s| !s.is_empty()) {
                    doc_title = t;
                }
                self.resolve_missing_user_names(&cfg.api_base, &token, &mut user_names, &unresolved_ids)
                    .await;
                let mut sub_meta = Vec::new();
                let mut md_sections = Vec::new();
                for sh in sheets {
                    let sub_kind = parser::infer_subtable_kind(&sh.title, binding.kind);
                    let (mut sht_items, md) = parser::parse_sheet_values(
                        binding,
                        Some(&sh.sheet_id),
                        Some(&sh.title),
                        my_name.as_deref(),
                        &user_names,
                        &sh.values,
                    );
                    scope.table_ids.push(sh.sheet_id.clone());
                    sub_meta.push(FeishuSubTable {
                        table_id: sh.sheet_id,
                        name: sh.title.clone(),
                        kind: sub_kind,
                        record_count: sht_items.len(),
                    });
                    if !md.trim().is_empty() {
                        md_sections.push(format!("## {}\n\n{md}", sh.title));
                    }
                    extracted_items.append(&mut sht_items);
                }
                if resolved_table_id.is_none() {
                    resolved_table_id = sub_meta.first().map(|t| t.table_id.clone());
                }
                markdown_body = md_sections.join("\n\n");
                sub_tables = Some(sub_meta);
            }
            FeishuDocType::Wiki => {}
        }

        // 解析评论（此时 user_names 已同时包含本人、多维表人员字段与通讯录批量解析结果）
        if !raw_comments.is_empty() {
            let mut comment_items = parser::parse_comments(
                binding,
                my_open_id.as_deref(),
                my_name.as_deref(),
                &user_names,
                &raw_comments,
            );
            extracted_items.append(&mut comment_items);
        }
        self.save_cached_user_names(&user_names);

        // 4. 写入 SQLite 并统计新增 / 变更 / 新 @提及
        let fetched_items = extracted_items.len();
        let mut new_items = 0usize;
        let mut changed_items = 0usize;
        let mut new_mentions = Vec::new();
        let closed_items;
        {
            let mut s = self.lock_store();
            let seen: HashSet<_> = extracted_items.iter().map(|i| (i.source_kind, i.external_id.clone())).collect();
            for item in extracted_items {
                let outcome = s.upsert_feishu_item(item).map_err(|e| e.to_string())?;
                if outcome.is_new {
                    new_items += 1;
                    if outcome.item.mentioned_me && !outcome.item.source_closed {
                        new_mentions.push(outcome.item);
                    }
                } else if outcome.content_changed {
                    changed_items += 1;
                    if outcome.item.mentioned_me && !outcome.item.source_closed {
                        new_mentions.push(outcome.item);
                    }
                }
            }
            closed_items = s.close_missing_feishu_items(&binding.id, &scope, &seen).map_err(|e| e.to_string())?;
        }

        // 5. 按需同步进项目知识库（已绑本地仓写入 `<repo>/docs/feishu/*.md`；免仓库项目写入 `<data_dir>/project-kb/<project_id>/docs/feishu/*.md`）
        let mut kb_path: Option<String> = None;
        let mut kb_synced = false;
        if binding.sync_to_kb {
            let fallback_root = if project_root.is_some_and(std::path::Path::is_dir) {
                None
            } else {
                let dir = crate::knowledge::project_local_kb_dir(&self.current_data_dir(), &binding.project_id);
                std::fs::create_dir_all(&dir).map_err(|e| format!("创建项目飞书镜像目录失败：{e}"))?;
                Some(dir)
            };
            let target_root = project_root
                .filter(|p| p.is_dir())
                .or(fallback_root.as_deref());
            if let Some(root) = target_root {
                let (rel, written) = parser::sync_to_knowledge_base(root, binding, &doc_title, &markdown_body, now_ms())?;
                kb_path = Some(rel);
                kb_synced = written || binding.kb_path.is_none();
            }
        }

        let updated = self
            .lock_store()
            .record_feishu_poll_state(
                &binding.id,
                Some(&doc_title),
                resolved_table_id.as_deref(),
                sub_tables.as_deref(),
                kb_path.as_deref(),
                revision.as_deref(),
                kb_synced,
                (!warnings.is_empty()).then_some(warnings.join("；")).as_deref(),
            )
            .map_err(|e| e.to_string())?;

        Ok(FeishuSyncReport {
            binding: updated,
            fetched_items,
            new_items,
            changed_items,
            closed_items,
            new_mentions,
            kb_synced,
            kb_path,
        })
    }

    // ---------------------------------------------------------------- 需求流程①：飞书文档直读与个人多维表写入/状态回写

    /// 使用本机个人飞书凭证直接读取指定飞书文档链接为纯文本/Markdown（全程在本机执行，不经过 Hub）。
    pub async fn fetch_document_markdown(&self, raw_url: &str) -> Result<crate::requirements::ImportedRequirementDoc, String> {
        let parsed = parse_feishu_url(raw_url)?;
        let cfg = self.config_view()?;
        if cfg.app_id.is_empty() || !cfg.has_app_secret {
            return Err("本机还没设置读取文档用的飞书应用，请先到「设置 → 飞书」扫码创建机器人，或在团队空间用团队机器人读取".into());
        }
        let token = self.active_bearer_token().await?;
        let mut user_names = self.load_cached_user_names();
        let mut unresolved_ids: HashSet<String> = HashSet::new();

        let (effective_type, effective_token, mut doc_title) = if parsed.doc_type == FeishuDocType::Wiki {
            self.resolve_wiki_node(&cfg.api_base, &token, &parsed.doc_token).await?
        } else {
            (
                parsed.doc_type,
                parsed.doc_token.clone(),
                format!("飞书文档 ({})", &parsed.doc_token[..parsed.doc_token.len().min(8)]),
            )
        };

        let syn_binding = FeishuBinding {
            id: "req-import".into(),
            project_id: "req-import".into(),
            doc_url: parsed.normalized_url.clone(),
            doc_type: effective_type,
            doc_token: effective_token.clone(),
            table_id: parsed.table_id.clone(),
            view_id: parsed.view_id.clone(),
            kind: FeishuDocKind::Requirement,
            title: doc_title.clone(),
            tables: Vec::new(),
            sync_to_kb: false,
            kb_path: None,
            poll_enabled: false,
            last_polled_at: None,
            last_synced_at: None,
            last_revision: None,
            last_error: None,
            created_at: now_ms(),
            updated_at: now_ms(),
        };

        let markdown = match effective_type {
            FeishuDocType::Docx => {
                let (title_opt, _rev, blocks) = self.fetch_docx(&cfg.api_base, &token, &effective_token).await?;
                if let Some(t) = title_opt.filter(|s| !s.trim().is_empty()) {
                    doc_title = t;
                }
                parser::collect_docx_open_ids(&blocks, &mut unresolved_ids);
                self.resolve_missing_user_names(&cfg.api_base, &token, &mut user_names, &unresolved_ids)
                    .await;
                let (_items, md) = parser::parse_docx_blocks(&syn_binding, None, None, &user_names, &blocks);
                md
            }
            FeishuDocType::Bitable => {
                let (title_opt, tables, _) = self
                    .fetch_bitable_all_tables(&cfg.api_base, &token, &effective_token, parsed.table_id.as_deref())
                    .await?;
                if let Some(t) = title_opt.filter(|s| !s.trim().is_empty()) {
                    doc_title = t;
                }
                for ft in &tables {
                    parser::harvest_bitable_users(&ft.records, &mut user_names, &mut unresolved_ids);
                }
                self.resolve_missing_user_names(&cfg.api_base, &token, &mut user_names, &unresolved_ids)
                    .await;
                let mut sections = Vec::new();
                for ft in tables {
                    let (_, md) = parser::parse_bitable_records(
                        &syn_binding,
                        Some(&ft.table_id),
                        Some(&ft.name),
                        FeishuDocKind::Requirement,
                        None,
                        None,
                        &user_names,
                        &ft.fields,
                        &ft.records,
                    );
                    if !md.trim().is_empty() {
                        sections.push(format!("## {}\n\n{md}", ft.name));
                    }
                }
                sections.join("\n\n")
            }
            FeishuDocType::Sheet => {
                let (title_opt, sheets, _) = self
                    .fetch_all_sheets(&cfg.api_base, &token, &effective_token, parsed.table_id.as_deref())
                    .await?;
                if let Some(t) = title_opt.filter(|s| !s.trim().is_empty()) {
                    doc_title = t;
                }
                let mut sections = Vec::new();
                for sh in sheets {
                    let (_, md) = parser::parse_sheet_values(
                        &syn_binding,
                        Some(&sh.sheet_id),
                        Some(&sh.title),
                        None,
                        &user_names,
                        &sh.values,
                    );
                    if !md.trim().is_empty() {
                        sections.push(format!("## {}\n\n{md}", sh.title));
                    }
                }
                sections.join("\n\n")
            }
            FeishuDocType::Wiki => String::new(),
        };

        self.save_cached_user_names(&user_names);
        crate::requirements::build_imported_doc(
            devpulse_core::requirements::RequirementSourceKind::FeishuDoc,
            doc_title,
            effective_token,
            Some(parsed.normalized_url),
            &markdown,
            Vec::new(),
        )
    }

    /// 个人模式：将人工确认后的单条需求写入指定的已绑定飞书多维表，返回 `(record_id, record_url)`。
    pub async fn write_requirement_to_bitable(
        &self,
        binding_id: &str,
        intent: (&devpulse_core::store::bitable::Operation, usize),
        item: &devpulse_core::requirements::RequirementDraftItem,
        batch_title: &str,
        source_title: &str,
        source_url: Option<&str>,
    ) -> Result<(String, String), String> {
        let binding = self.lock_store().get_feishu_binding(binding_id).map_err(|e| e.to_string())?;
        let cfg = self.config_view()?;
        if cfg.app_id.is_empty() || !cfg.has_app_secret {
            return Err("未配置个人飞书应用凭证".into());
        }
        let token = self.active_bearer_token().await?;
        let (effective_type, app_token, _) = if binding.doc_type == FeishuDocType::Wiki {
            self.resolve_wiki_node(&cfg.api_base, &token, &binding.doc_token).await?
        } else {
            (binding.doc_type, binding.doc_token.clone(), binding.title.clone())
        };
        if effective_type != FeishuDocType::Bitable {
            return Err("所选绑定文档不是飞书多维表，无法写入记录".into());
        }
        let table_id = if let Some(tid) = binding.table_id.clone().filter(|s| !s.is_empty()) {
            tid
        } else if let Some(first) = binding.tables.first() {
            first.table_id.clone()
        } else {
            let (_, tables, _) = self.fetch_bitable_all_tables(&cfg.api_base, &token, &app_token, None).await?;
            tables
                .first()
                .map(|t| t.table_id.clone())
                .ok_or_else(|| "多维表下没有可写入的子表".to_string())?
        };

        let fields_url = format!(
            "{}/open-apis/bitable/v1/apps/{app_token}/tables/{table_id}/fields?page_size=100",
            cfg.api_base
        );
        let f_resp = self
            .http
            .get(&fields_url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| format!("读取多维表字段失败：{e}"))?;
        let f_json = parse_feishu_json(f_resp).await?;
        let field_defs = f_json
            .pointer("/data/items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let hint = devpulse_feishu::parser::BitableSchemaHint::from_fields(&field_defs);

        let reporter_oid = cfg.identity.as_ref().map(|i| i.open_id.as_str());
        let reporter_name = cfg.identity.as_ref().map(|i| i.name.as_str());
        let mut fields_val = devpulse_feishu::parser::build_requirement_bitable_fields(
            &hint,
            item,
            batch_title,
            source_title,
            source_url,
            "待处理",
            reporter_oid,
            reporter_name,
            item.assignee_open_id.as_deref(),
            item.assignee_name.as_deref(),
        );

        let write = self
            .lock_store()
            .prepare_write(intent.0, intent.1, &[binding_id, &cfg.app_id, &app_token, &table_id])
            .map_err(|e| e.to_string())?;
        let records_url = format!(
            "{}/open-apis/bitable/v1/apps/{app_token}/tables/{table_id}/records",
            cfg.api_base
        );
        let mut existing = write.record.clone();
        if write.retry && existing.is_none() {
            let mut cursor = String::new();
            let mut seen = HashSet::new();
            loop {
                let mut request = self
                    .http
                    .get(&records_url)
                    .bearer_auth(&token)
                    .query(&[("page_size", "500")]);
                if !cursor.is_empty() {
                    request = request.query(&[("page_token", &cursor)]);
                }
                let page = parse_feishu_json(request.send().await.map_err(|e| e.without_url().to_string())?).await?;
                let rows = page
                    .pointer("/data/items")
                    .and_then(Value::as_array)
                    .ok_or("无法核对已有记录")?;
                if let Some(id) = devpulse_feishu::api::find_bitable_record(rows, &write.token)? {
                    if existing.as_ref().is_some_and(|prev| prev != &id) {
                        return Err("重复写入标识，请核对多维表".into());
                    }
                    existing = Some(id);
                }
                if page.pointer("/data/has_more").and_then(Value::as_bool) == Some(false) {
                    break;
                }
                cursor = page
                    .pointer("/data/page_token")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if cursor.is_empty() || !seen.insert(cursor.clone()) || seen.len() >= MAX_BITABLE_RECORD_PAGES {
                    return Err("多维表分页不完整，未重复提交".into());
                }
            }
        }
        let record_id = if let Some(id) = existing {
            id
        } else {
            let column = hint
                .desc_field
                .as_deref()
                .or(hint.title_field.as_deref())
                .unwrap_or("标题");
            devpulse_feishu::api::mark_bitable_fields(&mut fields_val, column, &write.token)?;
            let create_url = format!("{records_url}?user_id_type=open_id&client_token={}", write.token);
            let c_resp = self
                .http
                .post(&create_url)
                .bearer_auth(&token)
                .json(&json!({ "fields": fields_val }))
                .send()
                .await
                .map_err(|e| format!("写入多维表记录失败：{}", e.without_url()))?;
            let c_json = parse_feishu_json(c_resp).await?;
            let record_id = c_json
                .pointer("/data/record/record_id")
                .or_else(|| c_json.pointer("/data/record_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "飞书未返回新建记录 record_id".to_string())?
                .to_string();
            record_id
        };
        self.lock_store()
            .save_write(&write, &record_id)
            .map_err(|e| e.to_string())?;
        let record_url = build_item_source_url(
            &binding.doc_url,
            FeishuDocType::Bitable,
            Some(&table_id),
            FeishuItemSource::Record,
            &format!("{table_id}:{record_id}"),
        );
        Ok((record_id, record_url))
    }

    /// 个人模式：将本地需求条目状态回写到绑定的飞书多维表。
    pub async fn update_bitable_record_status(
        &self,
        binding_id: &str,
        record_id: &str,
        status_text: &str,
        note: Option<&str>,
    ) -> Result<(), String> {
        let binding = self.lock_store().get_feishu_binding(binding_id).map_err(|e| e.to_string())?;
        let cfg = self.config_view()?;
        if cfg.app_id.is_empty() || !cfg.has_app_secret {
            return Err("未配置个人飞书应用凭证".into());
        }
        let token = self.active_bearer_token().await?;
        let (effective_type, app_token, _) = if binding.doc_type == FeishuDocType::Wiki {
            self.resolve_wiki_node(&cfg.api_base, &token, &binding.doc_token).await?
        } else {
            (binding.doc_type, binding.doc_token.clone(), binding.title.clone())
        };
        if effective_type != FeishuDocType::Bitable {
            return Err("目标绑定不是多维表".into());
        }
        let table_id = binding
            .table_id
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| binding.tables.first().map(|t| t.table_id.clone()))
            .ok_or_else(|| "多维表缺少子表 table_id".to_string())?;

        let fields_url = format!(
            "{}/open-apis/bitable/v1/apps/{app_token}/tables/{table_id}/fields?page_size=100",
            cfg.api_base
        );
        let f_resp = self
            .http
            .get(&fields_url)
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|e| format!("读取多维表字段失败：{e}"))?;
        let f_json = parse_feishu_json(f_resp).await?;
        let field_defs = f_json
            .pointer("/data/items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let hint = devpulse_feishu::parser::BitableSchemaHint::from_fields(&field_defs);

        let mut patch = serde_json::Map::new();
        if let Some(col) = hint.status_field {
            patch.insert(col, json!(status_text));
        }
        if let Some(n) = note.map(str::trim).filter(|s| !s.is_empty())
            && let Some(col) = hint.note_field
        {
            patch.insert(col, json!(n));
        }
        if patch.is_empty() {
            return Err("多维表缺少可回写的状态/备注列".into());
        }

        let put_url = format!(
            "{}/open-apis/bitable/v1/apps/{app_token}/tables/{table_id}/records/{record_id}?user_id_type=open_id",
            cfg.api_base
        );
        let resp = self
            .http
            .put(&put_url)
            .bearer_auth(&token)
            .json(&json!({ "fields": Value::Object(patch) }))
            .send()
            .await
            .map_err(|e| format!("回写飞书多维表失败：{e}"))?;
        let _ = parse_feishu_json(resp).await?;
        Ok(())
    }

    // ---------------------------------------------------------------- Feishu HTTP 调用层

    async fn active_bearer_token(&self) -> Result<String, String> {
        let _guard = self.refresh_gate.lock().await;
        let sec = self.vault.load()?;
        if let Some(tok) = sec.user_access_token.as_deref().filter(|s| !s.is_empty()) {
            let needs_refresh = sec.token_expires_at.is_some_and(|exp| exp - now_ms() < 300_000);
            if !needs_refresh {
                return Ok(tok.to_string());
            }
            if let Some(rt) = sec.user_refresh_token.as_deref().filter(|s| !s.is_empty())
                && let Ok(fresh) = self.refresh_user_token(rt).await
            {
                return Ok(fresh);
            }
            if sec.token_expires_at.is_none_or(|exp| exp > now_ms()) {
                return Ok(tok.to_string());
            }
        }
        self.tenant_access_token(false).await
    }

    async fn tenant_access_token(&self, force_refresh: bool) -> Result<String, String> {
        let cfg = self.config_view()?;
        if !force_refresh
            && let Some(c) = self.tenant_cache.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            && c.app_id == cfg.app_id
            && c.expires_at - now_ms() > 120_000
        {
            return Ok(c.token.clone());
        }
        let sec = self.vault.load()?;
        let creds = DocCredentials::resolve(&self.lock_store(), &sec)?;
        let app_secret = creds.app_secret.as_deref().ok_or_else(|| "未配置 App Secret".to_string())?;
        let url = format!("{}/open-apis/auth/v3/tenant_access_token/internal", cfg.api_base);
        let resp = self
            .http
            .post(&url)
            .json(&json!({"app_id": cfg.app_id, "app_secret": app_secret}))
            .send()
            .await
            .map_err(|e| format!("连接飞书接口失败：{e}"))?;
        let v: Value = parse_feishu_json(resp).await?;
        let token = v
            .get("tenant_access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| "飞书未返回 tenant_access_token".to_string())?
            .to_string();
        let expire = v.get("expire").and_then(Value::as_i64).unwrap_or(7200);
        *self.tenant_cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(TenantTokenCache {
            app_id: cfg.app_id,
            token: token.clone(),
            expires_at: now_ms() + expire * 1000,
        });
        Ok(token)
    }

    async fn exchange_oauth_token(
        &self,
        api_base: &str,
        app_id: &str,
        app_secret: &str,
        code: &str,
        redirect_uri: &str,
    ) -> Result<(String, Option<String>, i64), String> {
        let v2_url = format!("{api_base}/open-apis/authen/v2/oauth/token");
        let resp = self
            .http
            .post(&v2_url)
            .json(&json!({
                "grant_type": "authorization_code",
                "client_id": app_id,
                "client_secret": app_secret,
                "code": code,
                "redirect_uri": redirect_uri,
            }))
            .send()
            .await
            .map_err(|e| format!("请求飞书 OAuth Token 失败：{e}"))?;
        if resp.status().is_success() {
            let v: Value = resp.json().await.unwrap_or(Value::Null);
            if v.get("code").and_then(Value::as_i64).unwrap_or(0) == 0
                && let Some(at) = v
                    .get("access_token")
                    .or_else(|| v.pointer("/data/access_token"))
                    .and_then(Value::as_str)
            {
                let rt = v
                    .get("refresh_token")
                    .or_else(|| v.pointer("/data/refresh_token"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let exp = v
                    .get("expires_in")
                    .or_else(|| v.pointer("/data/expires_in"))
                    .and_then(Value::as_i64)
                    .unwrap_or(7200);
                return Ok((at.to_string(), rt, exp));
            }
        }

        // 回退 v1 oidc/access_token
        let app_tok = self.tenant_access_token(false).await?;
        let v1_url = format!("{api_base}/open-apis/authen/v1/oidc/access_token");
        let resp = self
            .http
            .post(&v1_url)
            .bearer_auth(&app_tok)
            .json(&json!({"grant_type": "authorization_code", "code": code}))
            .send()
            .await
            .map_err(|e| format!("请求飞书 OIDC Token 失败：{e}"))?;
        let v = parse_feishu_json(resp).await?;
        let data = v.get("data").unwrap_or(&v);
        let at = data
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| "飞书 OAuth 未返回 access_token".to_string())?
            .to_string();
        let rt = data.get("refresh_token").and_then(Value::as_str).map(str::to_string);
        let exp = data.get("expires_in").and_then(Value::as_i64).unwrap_or(7200);
        Ok((at, rt, exp))
    }

    async fn refresh_user_token(&self, refresh_token: &str) -> Result<String, String> {
        let cfg = self.config_view()?;
        let sec = self.vault.load()?;
        let creds = DocCredentials::resolve(&self.lock_store(), &sec)?;
        let app_secret = creds.app_secret.as_deref().ok_or_else(|| "缺少 App Secret".to_string())?;
        let url = format!("{}/open-apis/authen/v2/oauth/token", cfg.api_base);
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "grant_type": "refresh_token",
                "client_id": cfg.app_id,
                "client_secret": app_secret,
                "refresh_token": refresh_token,
            }))
            .send()
            .await
            .map_err(|e| format!("刷新用户令牌失败：{e}"))?;
        let v = parse_feishu_json(resp).await?;
        let data = v.get("data").unwrap_or(&v);
        let at = data
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| "刷新令牌响应缺少 access_token".to_string())?
            .to_string();
        let next_rt = data
            .get("refresh_token")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| Some(refresh_token.to_string()));
        let exp = data.get("expires_in").and_then(Value::as_i64).unwrap_or(7200);
        let expires_at = now_ms() + exp * 1000;
        let mut applied = false;
        self.vault.update(|s| {
            if s.user_refresh_token.as_deref() != Some(refresh_token) {
                return;
            }
            applied = true;
            s.user_access_token = Some(at.clone());
            s.user_refresh_token = next_rt;
            s.token_expires_at = Some(expires_at);
        })?;
        if !applied {
            return Err("飞书账号已变更".into());
        }
        Ok(at)
    }

    async fn fetch_user_info(&self, api_base: &str, user_access_token: &str) -> Result<RawUserInfo, String> {
        let url = format!("{api_base}/open-apis/authen/v1/user_info");
        let resp = self
            .http
            .get(&url)
            .bearer_auth(user_access_token)
            .send()
            .await
            .map_err(|e| format!("获取飞书用户信息失败：{e}"))?;
        let v = parse_feishu_json(resp).await?;
        let d = v.get("data").unwrap_or(&v);
        let open_id = d
            .get("open_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "飞书用户信息缺少 open_id".to_string())?
            .to_string();
        let name = d
            .get("name")
            .or_else(|| d.get("en_name"))
            .and_then(Value::as_str)
            .unwrap_or("飞书用户")
            .to_string();
        Ok(RawUserInfo {
            open_id,
            union_id: d.get("union_id").and_then(Value::as_str).map(str::to_string),
            tenant_key: d.get("tenant_key").and_then(Value::as_str).map(str::to_string),
            name,
            avatar_url: d
                .get("avatar_thumb")
                .or_else(|| d.get("avatar_url"))
                .and_then(Value::as_str)
                .map(str::to_string),
        })
    }

    async fn resolve_wiki_node(&self, api_base: &str, token: &str, node_token: &str) -> Result<(FeishuDocType, String, String), String> {
        let url = format!("{api_base}/open-apis/wiki/v2/spaces/get_node?token={node_token}");
        let resp = self
            .http
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| format!("解析飞书知识库节点失败：{e}"))?;
        let v = parse_feishu_json(resp).await?;
        let node = v.pointer("/data/node").ok_or_else(|| "知识库节点响应为空".to_string())?;
        let obj_type = match node.get("obj_type").and_then(Value::as_str).unwrap_or("docx") {
            "bitable" => FeishuDocType::Bitable,
            "sheet" => FeishuDocType::Sheet,
            _ => FeishuDocType::Docx,
        };
        let obj_token = node
            .get("obj_token")
            .and_then(Value::as_str)
            .ok_or_else(|| "知识库节点缺少 obj_token".to_string())?
            .to_string();
        let title = node
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("飞书知识库文档")
            .to_string();
        Ok((obj_type, obj_token, title))
    }

    fn load_cached_user_names(&self) -> HashMap<String, String> {
        self.lock_store()
            .meta_get(META_USER_NAMES)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<HashMap<String, String>>(&s).ok())
            .unwrap_or_default()
    }

    fn save_cached_user_names(&self, names: &HashMap<String, String>) {
        if names.is_empty() {
            return;
        }
        // 限制缓存上限，防止无限增长
        let trimmed: HashMap<&String, &String> = names.iter().take(500).collect();
        if let Ok(encoded) = serde_json::to_string(&trimmed) {
            let _ = self.lock_store().meta_set(META_USER_NAMES, Some(&encoded));
        }
    }

    /// 批量解析尚未命中人名缓存的 `open_id`（优先 `/contact/v3/users/batch`，不足时回退单查，失败不阻断同步）。
    async fn resolve_missing_user_names(
        &self,
        api_base: &str,
        token: &str,
        names: &mut HashMap<String, String>,
        candidates: &HashSet<String>,
    ) {
        let missing: Vec<String> = candidates
            .iter()
            .filter(|id| id.starts_with("ou_") && !names.contains_key(*id))
            .take(100)
            .cloned()
            .collect();
        if missing.is_empty() {
            return;
        }

        // 先尝试用 tenant_access_token（通常更有通讯录权限）或当前 token 批量查询
        let lookup_token = self.tenant_access_token(false).await.unwrap_or_else(|_| token.to_string());
        for chunk in missing.chunks(50) {
            let mut url = format!("{api_base}/open-apis/contact/v3/users/batch?user_id_type=open_id");
            for uid in chunk {
                url.push_str(&format!("&user_ids={uid}"));
            }
            if let Ok(resp) = self.http.get(&url).bearer_auth(&lookup_token).send().await
                && let Ok(v) = parse_feishu_json(resp).await
                && let Some(items) = v.pointer("/data/items").and_then(Value::as_array)
            {
                for u in items {
                    if let Some(oid) = u.get("open_id").and_then(Value::as_str)
                        && let Some(name) = u
                            .get("name")
                            .or_else(|| u.get("en_name"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    {
                        names.insert(oid.to_string(), name.to_string());
                    }
                }
            }
        }

        // 对批量接口未返回或无权限的剩余少量 ID，尝试用当前用户 token 单查（最多 12 个）
        let still_missing: Vec<String> = missing
            .into_iter()
            .filter(|id| !names.contains_key(id))
            .take(12)
            .collect();
        for uid in still_missing {
            let url = format!("{api_base}/open-apis/contact/v3/users/{uid}?user_id_type=open_id");
            for tok in [token, &lookup_token] {
                if let Ok(resp) = self.http.get(&url).bearer_auth(tok).send().await
                    && let Ok(v) = parse_feishu_json(resp).await
                    && let Some(name) = v
                        .pointer("/data/user/name")
                        .or_else(|| v.pointer("/data/user/en_name"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    names.insert(uid.clone(), name.to_string());
                    break;
                }
            }
        }
    }

    /// 枚举多维表格 Base 下的全部子表并逐表拉取字段与记录；末项表示子表清单是否完整。
    async fn fetch_bitable_all_tables(
        &self,
        api_base: &str,
        token: &str,
        app_token: &str,
        fallback_table_id: Option<&str>,
    ) -> Result<(Option<String>, Vec<FetchedBitableTable>, bool), String> {
        let mut title = None;
        if let Ok(resp) = self
            .http
            .get(format!("{api_base}/open-apis/bitable/v1/apps/{app_token}"))
            .bearer_auth(token)
            .send()
            .await
            && let Ok(v) = parse_feishu_json(resp).await
        {
            title = v.pointer("/data/app/name").and_then(Value::as_str).map(str::to_string);
        }

        // 完整分页枚举 Base 全部子表（支持任意多张子表，防游标死循环）
        let mut table_metas: Vec<(String, String)> = Vec::new();
        let mut listed_all = false;
        let mut page_token: Option<String> = None;
        let mut seen_table_cursors: HashSet<String> = HashSet::new();
        for page in 0..MAX_BITABLE_TABLE_PAGES {
            let mut url = format!("{api_base}/open-apis/bitable/v1/apps/{app_token}/tables?page_size=100");
            if let Some(pt) = page_token.as_deref() {
                url.push_str(&format!("&page_token={}", url_encode(pt)));
            }
            match self.http.get(&url).bearer_auth(token).send().await {
                Ok(resp) => match parse_feishu_json(resp).await {
                    Ok(v) => {
                        if let Some(items) = v.pointer("/data/items").and_then(Value::as_array) {
                            for t in items {
                                if let Some(tid) = t.get("table_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                                    let tname = t
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .unwrap_or(tid)
                                        .to_string();
                                    if !table_metas.iter().any(|(id, _)| id == tid) {
                                        table_metas.push((tid.to_string(), tname));
                                    }
                                }
                            }
                        }
                        let has_more = v.pointer("/data/has_more").and_then(Value::as_bool).unwrap_or(false);
                        page_token = v.pointer("/data/page_token").and_then(Value::as_str).map(str::to_string);
                        if !next_page_bounded(page, MAX_BITABLE_TABLE_PAGES, has_more, page_token.as_deref(), &mut seen_table_cursors)? {
                            listed_all = !has_more && !table_metas.is_empty();
                            break;
                        }
                    }
                    Err(e) => {
                        if table_metas.is_empty() {
                            if let Some(ftid) = fallback_table_id.filter(|s| !s.is_empty()) {
                                table_metas.push((ftid.to_string(), "默认数据表".into()));
                                break;
                            }
                            return Err(e);
                        }
                        break;
                    }
                },
                Err(e) => {
                    if table_metas.is_empty() {
                        return Err(format!("获取多维表子表列表失败：{e}"));
                    }
                    break;
                }
            }
        }

        if table_metas.is_empty() {
            if let Some(ftid) = fallback_table_id.filter(|s| !s.is_empty()) {
                table_metas.push((ftid.to_string(), "默认数据表".into()));
            } else {
                return Err("多维表中没有可读取的数据表".into());
            }
        }

        let mut out = Vec::new();
        let mut first_err: Option<String> = None;
        // 按子表逐表完整游标分页拉取（page_size=500，支持超大表与多子表，遇限流自动短暂退避重试）
        for (tid, tname) in table_metas {
            let mut fields = Vec::new();
            let mut field_page: Option<String> = None;
            let mut seen_field_cursors: HashSet<String> = HashSet::new();
            for page in 0..MAX_BITABLE_FIELD_PAGES {
                let mut f_url = format!("{api_base}/open-apis/bitable/v1/apps/{app_token}/tables/{tid}/fields?page_size=100");
                if let Some(pt) = field_page.as_deref() {
                    f_url.push_str(&format!("&page_token={}", url_encode(pt)));
                }
                if let Ok(resp) = self.http.get(&f_url).bearer_auth(token).send().await
                    && let Ok(v) = parse_feishu_json(resp).await
                {
                    if let Some(items) = v.pointer("/data/items").and_then(Value::as_array) {
                        for f in items {
                            if let Some(n) = f.get("field_name").and_then(Value::as_str) {
                                fields.push(n.to_string());
                            }
                        }
                    }
                    let has_more = v.pointer("/data/has_more").and_then(Value::as_bool).unwrap_or(false);
                    field_page = v.pointer("/data/page_token").and_then(Value::as_str).map(str::to_string);
                    if !matches!(
                        next_page_bounded(page, MAX_BITABLE_FIELD_PAGES, has_more, field_page.as_deref(), &mut seen_field_cursors),
                        Ok(true)
                    ) {
                        break;
                    }
                } else {
                    break;
                }
            }

            let mut records = Vec::new();
            let mut rec_page: Option<String> = None;
            let mut seen_rec_cursors: HashSet<String> = HashSet::new();
            let mut table_failed = false;
            for page in 0..MAX_BITABLE_RECORD_PAGES {
                let mut url = format!(
                    "{api_base}/open-apis/bitable/v1/apps/{app_token}/tables/{tid}/records?page_size=500&user_id_type=open_id&automatic_fields=true"
                );
                if let Some(pt) = rec_page.as_deref() {
                    url.push_str(&format!("&page_token={}", url_encode(pt)));
                }
                let mut resp_res = self.http.get(&url).bearer_auth(token).send().await;
                if let Ok(ref r) = resp_res
                    && r.status().as_u16() == 429
                {
                    tokio::time::sleep(Duration::from_millis(600)).await;
                    resp_res = self.http.get(&url).bearer_auth(token).send().await;
                }
                let resp = match resp_res {
                    Ok(r) => r,
                    Err(e) => {
                        if first_err.is_none() {
                            first_err = Some(format!("读取子表「{tname}」失败：{e}"));
                        }
                        table_failed = true;
                        break;
                    }
                };
                match parse_feishu_json(resp).await {
                    Ok(v) => {
                        if let Some(items) = v.pointer("/data/items").and_then(Value::as_array) {
                            records.extend(items.iter().cloned());
                        }
                        let has_more = v.pointer("/data/has_more").and_then(Value::as_bool).unwrap_or(false);
                        rec_page = v.pointer("/data/page_token").and_then(Value::as_str).map(str::to_string);
                        if !next_page_bounded(
                            page,
                            MAX_BITABLE_RECORD_PAGES,
                            has_more,
                            rec_page.as_deref(),
                            &mut seen_rec_cursors,
                        )? {
                            break;
                        }
                    }
                    Err(e) => {
                        if first_err.is_none() {
                            first_err = Some(format!("读取子表「{tname}」失败：{e}"));
                        }
                        table_failed = true;
                        break;
                    }
                }
            }
            if !table_failed || !records.is_empty() {
                out.push(FetchedBitableTable {
                    table_id: tid,
                    name: tname,
                    fields,
                    records,
                });
            }
        }

        if let Some(e) = first_err {
            return Err(e);
        }
        Ok((title, out, listed_all))
    }

    async fn fetch_docx(
        &self,
        api_base: &str,
        token: &str,
        document_id: &str,
    ) -> Result<(Option<String>, Option<String>, Vec<Value>), String> {
        let meta_resp = self
            .http
            .get(format!("{api_base}/open-apis/docx/v1/documents/{document_id}"))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| format!("读取云文档元信息失败：{e}"))?;
        let meta = parse_feishu_json(meta_resp).await?;
        let title = meta
            .pointer("/data/document/title")
            .and_then(Value::as_str)
            .map(str::to_string);
        let rev = meta
            .pointer("/data/document/revision_id")
            .and_then(|v| v.as_i64().map(|n| n.to_string()).or_else(|| v.as_str().map(str::to_string)));

        let mut blocks = Vec::new();
        let mut page_token: Option<String> = None;
        let mut seen_cursors: HashSet<String> = HashSet::new();
        for page in 0..MAX_DOCX_BLOCK_PAGES {
            let mut url = format!("{api_base}/open-apis/docx/v1/documents/{document_id}/blocks?page_size=500&user_id_type=open_id");
            if let Some(pt) = page_token.as_deref() {
                url.push_str(&format!("&page_token={}", url_encode(pt)));
            }
            let resp = self
                .http
                .get(&url)
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| format!("读取云文档内容块失败：{e}"))?;
            let v = parse_feishu_json(resp).await?;
            if let Some(items) = v.pointer("/data/items").and_then(Value::as_array) {
                blocks.extend(items.iter().cloned());
            }
            let has_more = v.pointer("/data/has_more").and_then(Value::as_bool).unwrap_or(false);
            page_token = v.pointer("/data/page_token").and_then(Value::as_str).map(str::to_string);
            if !next_page_bounded(page, MAX_DOCX_BLOCK_PAGES, has_more, page_token.as_deref(), &mut seen_cursors)? {
                break;
            }
        }
        Ok((title, rev, blocks))
    }

    async fn fetch_all_sheets(
        &self,
        api_base: &str,
        token: &str,
        sheet_token: &str,
        fallback_sheet_id: Option<&str>,
    ) -> Result<(Option<String>, Vec<FetchedSheet>, bool), String> {
        let mut title = None;
        if let Ok(resp) = self
            .http
            .get(format!("{api_base}/open-apis/sheets/v3/spreadsheets/{sheet_token}"))
            .bearer_auth(token)
            .send()
            .await
            && let Ok(v) = parse_feishu_json(resp).await
        {
            title = v
                .pointer("/data/spreadsheet/title")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        let mut metas: Vec<(String, String)> = Vec::new();
        if let Ok(resp) = self
            .http
            .get(format!("{api_base}/open-apis/sheets/v3/spreadsheets/{sheet_token}/sheets/query"))
            .bearer_auth(token)
            .send()
            .await
            && let Ok(v) = parse_feishu_json(resp).await
            && let Some(arr) = v.pointer("/data/sheets").and_then(Value::as_array)
        {
            for s in arr {
                if let Some(sid) = s.get("sheet_id").and_then(Value::as_str).filter(|x| !x.is_empty()) {
                    let st = s
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|x| !x.is_empty())
                        .unwrap_or(sid)
                        .to_string();
                    metas.push((sid.to_string(), st));
                }
            }
        }
        let listed_all = !metas.is_empty();
        if metas.is_empty() {
            let sid = fallback_sheet_id
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "电子表格中未找到工作表".to_string())?;
            metas.push((sid.to_string(), "工作表".into()));
        }

        let mut out = Vec::new();
        if metas.len() > 12 {
            return Err("飞书工作表超过 12 张同步上限".into());
        }
        for (sid, stitle) in metas {
            if let Ok(resp) = self
                .http
                .get(format!("{api_base}/open-apis/sheets/v2/spreadsheets/{sheet_token}/values/{sid}!A1:AA201"))
                .bearer_auth(token)
                .send()
                .await
                && let Ok(v) = parse_feishu_json(resp).await
            {
                let rows: Vec<Vec<Value>> = v
                    .pointer("/data/valueRange/values")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().map(|r| r.as_array().cloned().unwrap_or_default()).collect())
                    .unwrap_or_default();
                if rows
                    .iter()
                    .enumerate()
                    .any(|(i, row)| row.iter().enumerate().any(|(j, v)| (i >= 200 || j >= 26) && !v.is_null() && v != ""))
                {
                    return Err("飞书工作表超过 200 行或 26 列同步上限".into());
                }
                out.push(FetchedSheet {
                    sheet_id: sid,
                    title: stitle,
                    values: rows,
                });
            } else {
                return Err(format!("读取工作表「{stitle}」失败，请检查权限和网络"));
            }
        }
        Ok((title, out, listed_all))
    }

    async fn fetch_comments(
        &self,
        api_base: &str,
        token: &str,
        file_token: &str,
        file_type: &str,
    ) -> Result<Vec<Value>, String> {
        let mut all = Vec::new();
        let mut page_token: Option<String> = None;
        let mut seen_cursors: HashSet<String> = HashSet::new();
        for page in 0..MAX_COMMENT_PAGES {
            // 不传 `is_whole=false`：同时拉取全文评论与局部划词评论，避免遗漏全文评论中的 `@我` 提及
            let mut url = format!(
                "{api_base}/open-apis/drive/v1/files/{file_token}/comments?file_type={file_type}&user_id_type=open_id&page_size=100"
            );
            if let Some(pt) = page_token.as_deref() {
                url.push_str(&format!("&page_token={}", url_encode(pt)));
            }
            let resp = self
                .http
                .get(&url)
                .bearer_auth(token)
                .send()
                .await
                .map_err(|e| format!("拉取文档评论失败：{e}"))?;
            let v = parse_feishu_json(resp).await?;
            if let Some(items) = v.pointer("/data/items").and_then(Value::as_array) {
                all.extend(items.iter().cloned());
            }
            let has_more = v.pointer("/data/has_more").and_then(Value::as_bool).unwrap_or(false);
            page_token = v.pointer("/data/page_token").and_then(Value::as_str).map(str::to_string);
            if !next_page_bounded(page, MAX_COMMENT_PAGES, has_more, page_token.as_deref(), &mut seen_cursors)? {
                break;
            }
        }
        Ok(all)
    }
}

const MAX_BITABLE_TABLE_PAGES: usize = 30;
const MAX_BITABLE_FIELD_PAGES: usize = 20;
const MAX_BITABLE_RECORD_PAGES: usize = 100;
const MAX_DOCX_BLOCK_PAGES: usize = 60;
const MAX_COMMENT_PAGES: usize = 50;

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn next_page_bounded(
    page: usize,
    max_pages: usize,
    more: bool,
    cursor: Option<&str>,
    seen: &mut HashSet<String>,
) -> Result<bool, String> {
    if !more {
        return Ok(false);
    }
    let Some(tok) = cursor.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err("飞书分页缺少游标".into());
    };
    if !seen.insert(tok.to_string()) {
        // 服务端返回重复游标时优雅结束，防止死循环
        return Ok(false);
    }
    if page + 1 >= max_pages {
        return Err(format!("飞书数据超过安全分页上限（{max_pages} 页）"));
    }
    Ok(true)
}

#[test]
fn pagination_supports_over_5_pages_and_guards_cycles() {
    let mut seen = HashSet::new();
    for p in 0..8 {
        let tok = format!("pt_{p}");
        assert_eq!(next_page_bounded(p, MAX_BITABLE_RECORD_PAGES, true, Some(&tok), &mut seen), Ok(true));
    }
    // 重复游标不死循环、直接收敛结束
    assert_eq!(next_page_bounded(8, MAX_BITABLE_RECORD_PAGES, true, Some("pt_3"), &mut seen), Ok(false));
    // 缺失游标明确报错
    assert!(next_page_bounded(1, MAX_BITABLE_RECORD_PAGES, true, None, &mut seen).is_err());
    // 无更多页直接结束
    assert_eq!(next_page_bounded(99, MAX_BITABLE_RECORD_PAGES, false, None, &mut seen), Ok(false));
}

#[tokio::test]
async fn bitable_sync_handles_9_subtables_and_7_pages_without_5_page_error() {
    use axum::{Router, extract::{Path as AxumPath, Query as AxumQuery}, routing::get};
    #[derive(serde::Deserialize, Default)]
    struct Pq {
        #[serde(default)]
        page_token: Option<String>,
    }
    let app = Router::new()
        .route("/open-apis/bitable/v1/apps/{app}", get(|| async {
            axum::Json(json!({"code": 0, "data": {"app": {"name": "示例项目 Buglist"}}}))
        }))
        .route("/open-apis/bitable/v1/apps/{app}/tables", get(|| async {
            let items: Vec<Value> = (1..=9)
                .map(|i| json!({"table_id": format!("tbl_{i}"), "name": format!("子表{i}")}))
                .collect();
            axum::Json(json!({"code": 0, "data": {"has_more": false, "items": items}}))
        }))
        .route("/open-apis/bitable/v1/apps/{app}/tables/{tid}/fields", get(|| async {
            axum::Json(json!({"code": 0, "data": {"has_more": false, "items": [{"field_name": "标题"}]}}))
        }))
        .route(
            "/open-apis/bitable/v1/apps/{app}/tables/{tid}/records",
            get(|AxumPath((_app, tid)): AxumPath<(String, String)>, AxumQuery(q): AxumQuery<Pq>| async move {
                // 第 1 张子表模拟 7 页（突破旧 5 页上限），其余 8 张子表各 1 页
                if tid == "tbl_1" {
                    let cur: usize = q.page_token.as_deref().and_then(|s| s.strip_prefix("p")).and_then(|s| s.parse().ok()).unwrap_or(0);
                    let has_more = cur < 6;
                    let next = has_more.then(|| format!("p{}", cur + 1));
                    return axum::Json(json!({
                        "code": 0,
                        "data": {
                            "has_more": has_more,
                            "page_token": next,
                            "items": [{"record_id": format!("r_{tid}_{cur}"), "fields": {"标题": format!("缺陷 {cur}")}}]
                        }
                    }));
                }
                axum::Json(json!({
                    "code": 0,
                    "data": {
                        "has_more": false,
                        "items": [{"record_id": format!("r_{tid}_0"), "fields": {"标题": format!("{tid} 问题")}}]
                    }
                }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let svc = FeishuService::new(store, dir.path().to_path_buf());
    let (title, tables, listed_all) = svc
        .fetch_bitable_all_tables(&format!("http://{addr}"), "tok", "AppDemo", None)
        .await
        .unwrap();
    assert_eq!(title.as_deref(), Some("示例项目 Buglist"));
    assert_eq!(tables.len(), 9);
    assert!(listed_all);
    assert_eq!(tables[0].records.len(), 7);
    assert_eq!(tables.iter().map(|t| t.records.len()).sum::<usize>(), 15);
    srv.abort();
}

struct FetchedBitableTable {
    table_id: String,
    name: String,
    fields: Vec<String>,
    records: Vec<Value>,
}

struct FetchedSheet {
    sheet_id: String,
    title: String,
    values: Vec<Vec<Value>>,
}

struct RawUserInfo {
    open_id: String,
    union_id: Option<String>,
    tenant_key: Option<String>,
    name: String,
    avatar_url: Option<String>,
}

fn normalize_api_base(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let u = url::Url::parse(trimmed).map_err(|_| "飞书 API 基址格式非法".to_string())?;
    if !matches!(u.scheme(), "https" | "http") {
        return Err("飞书 API 基址仅支持 http/https".into());
    }
    Ok(trimmed.to_string())
}

fn build_authorize_url(api_base: &str, app_id: &str, redirect_uri: &str, state: &str) -> String {
    let accounts_base = if api_base.eq_ignore_ascii_case("https://open.feishu.cn") {
        "https://accounts.feishu.cn".to_string()
    } else if api_base.eq_ignore_ascii_case("https://open.larksuite.com") {
        "https://accounts.larksuite.com".to_string()
    } else if api_base.eq_ignore_ascii_case("https://open.larkoffice.com") {
        "https://accounts.larkoffice.com".to_string()
    } else {
        api_base.to_string()
    };
    let mut u = url::Url::parse(&format!("{accounts_base}/open-apis/authen/v1/authorize"))
        .expect("valid authorize url");
    u.query_pairs_mut()
        .append_pair("client_id", app_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("state", state)
        .append_pair("scope", OAUTH_SCOPES);
    u.to_string()
}

fn extract_code_and_state(raw: &str) -> Result<(String, Option<String>), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请填写授权码或完整回调链接".into());
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let u = url::Url::parse(trimmed).map_err(|_| "回调链接格式无效".to_string())?;
        let mut code = None;
        let mut state = None;
        for (k, v) in u.query_pairs() {
            match k.as_ref() {
                "code" => code = Some(v.into_owned()),
                "state" => state = Some(v.into_owned()),
                _ => {}
            }
        }
        let c = code.filter(|s| !s.is_empty()).ok_or_else(|| "回调链接中未包含 code 参数".to_string())?;
        return Ok((c, state));
    }
    Ok((trimmed.to_string(), None))
}

async fn parse_feishu_json(resp: reqwest::Response) -> Result<Value, String> {
    let status = resp.status();
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    let code = v.get("code").and_then(Value::as_i64).unwrap_or(0);
    let extra = devpulse_feishu::api::format_feishu_error_detail(&v);
    if !status.is_success() {
        let msg = v.get("msg").and_then(Value::as_str).unwrap_or("请求失败");
        let code_part = if code != 0 { format!(" (code {code})") } else { String::new() };
        let extra_part = if extra.is_empty() { String::new() } else { format!(" [{extra}]") };
        return Err(format!("飞书接口 HTTP {status}{code_part}：{msg}{extra_part}"));
    }
    if code != 0 {
        let msg = v.get("msg").and_then(Value::as_str).unwrap_or("未知错误");
        let extra_part = if extra.is_empty() { String::new() } else { format!(" [{extra}]") };
        return Err(format!("飞书接口错误 ({code})：{msg}{extra_part}"));
    }
    Ok(v)
}

async fn write_http_html(stream: &mut tokio::net::TcpStream, status: u16, title: &str, msg: &str) -> std::io::Result<()> {
    let body = format!(
        "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><title>{title} - DevPulse</title>\
         <style>body{{font-family:-apple-system,BlinkMacSystemFont,'PingFang SC',sans-serif;background:#16171a;color:#eee;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0}}\
         .card{{background:#23252b;border:1px solid rgba(255,255,255,.12);border-radius:12px;padding:28px 32px;max-width:460px;line-height:1.6}}h1{{font-size:18px;margin:0 0 10px}}</style></head>\
         <body><div class=\"card\"><h1>{title}</h1><p>{msg}</p></div></body></html>"
    );
    let resp = format!(
        "HTTP/1.1 {status} OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.shutdown().await
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn spawn_mock_feishu_server() -> (String, tokio::task::JoinHandle<()>, Arc<std::sync::atomic::AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = count.clone();
        let row = Arc::new(Mutex::new(None::<String>));
        let handle = tokio::spawn(async move {
            loop {
                let counter = counter.clone();
                let row = row.clone();
                let Ok((mut s, _)) = listener.accept().await else { break };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16384];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first = req.lines().next().unwrap_or("");
                    let path = first.split_whitespace().nth(1).unwrap_or("/");
                    let body = if path.starts_with("/open-apis/auth/v3/tenant_access_token") {
                        json!({"code": 0, "tenant_access_token": "t-mock-tenant-token", "expire": 7200})
                    } else if path.starts_with("/open-apis/authen/v2/oauth/token") {
                        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        json!({"code": 0, "access_token": "u-mock-user-token", "refresh_token": "ur-mock-refresh", "expires_in": 7200})
                    } else if path.starts_with("/open-apis/authen/v1/user_info") {
                        json!({"code": 0, "data": {"open_id": "ou_test_user", "union_id": "on_test_u", "tenant_key": "tk_1", "name": "测试研发"}})
                    } else if path.starts_with("/open-apis/bitable/v1/apps/AppMock1/tables?") || path == "/open-apis/bitable/v1/apps/AppMock1/tables" {
                        json!({"code": 0, "data": {"has_more": false, "items": [
                            {"table_id": "tblMock1", "name": "buglist 二期"},
                            {"table_id": "tblMock2", "name": "需求list"}
                        ]}})
                    } else if path.starts_with("/open-apis/bitable/v1/apps/AppMock1/tables/tblMock1/fields") {
                        json!({"code": 0, "data": {"items": [{"field_name": "标题"}, {"field_name": "描述"}, {"field_name": "优先级"}, {"field_name": "状态"}, {"field_name": "跟进人"}]}})
                    } else if path.starts_with("/open-apis/bitable/v1/apps/AppMock1/tables/tblMock1/records") {
                        if first.starts_with("POST ") {
                            let marker = path.split_once("client_token=").unwrap().1;
                            assert!(row.lock().unwrap().replace(marker.to_string()).is_none());
                            json!({"code":0,"data":{}})
                        } else if let Some(marker) = row.lock().unwrap().clone() {
                            json!({"code":0,"data":{"has_more":false,"items":[{"record_id":"rec_resume",
                                "fields":{"描述":format!("内容\n[DevPulse:{marker}]")}}]}})
                        } else {
                        json!({"code": 0, "data": {"has_more": false, "items": [{
                            "record_id": "rec_001",
                            "last_modified_time": 1735000000000i64,
                            "fields": {
                                "标题": "支付页偶现重复扣款",
                                "描述": [{"type": "text", "text": "弱网连点提交未做幂等拦截 "}, {"type": "mention", "mentionType": "User", "token": "ou_test_user", "name": "测试研发"}],
                                "优先级": "P0",
                                "状态": "待修复",
                                "跟进人": [{"id": "ou_test_user", "name": "测试研发"}]
                            }
                        }]}})
                        }
                    } else if path.starts_with("/open-apis/bitable/v1/apps/AppMock1/tables/tblMock2/fields") {
                        json!({"code": 0, "data": {"items": [{"field_name": "需求名称"}, {"field_name": "说明"}, {"field_name": "状态"}, {"field_name": "跟进人"}]}})
                    } else if path.starts_with("/open-apis/bitable/v1/apps/AppMock1/tables/tblMock2/records") {
                        json!({"code": 0, "data": {"has_more": false, "items": [{
                            "record_id": "rec_req_1",
                            "last_modified_time": 1735000002000i64,
                            "fields": {
                                "需求名称": "支持导出退款对账单",
                                "说明": "需要按天导出 CSV",
                                "状态": "待开发",
                                "跟进人": [{"id": "ou_other", "name": "王五"}]
                            }
                        }]}})
                    } else if path.starts_with("/open-apis/contact/v3/users/batch") {
                        json!({"code": 0, "data": {"items": [
                            {"open_id": "ou_qa", "name": "质量同学"}
                        ]}})
                    } else if path.starts_with("/open-apis/bitable/v1/apps/AppMock1") {
                        json!({"code": 0, "data": {"app": {"name": "支付中心多维表"}}})
                    } else if path.starts_with("/open-apis/drive/v1/files/AppMock1/comments") {
                        json!({"code": 0, "data": {"has_more": false, "items": [{
                            "comment_id": "cmt_009",
                            "user_id": "ou_qa",
                            "quote": "支付页偶现重复扣款",
                            "update_time": 1735000010,
                            "is_solved": false,
                            "reply_list": {"replies": [{
                                "user_id": "ou_qa",
                                "content": {"elements": [
                                    {"type": "person", "person": {"user_id": "ou_test_user"}},
                                    {"type": "text_run", "text_run": {"text": " 今天发版前必须修完"}}
                                ]}
                            }]}
                        }]}})
                    } else {
                        json!({"code": 404, "msg": format!("unexpected path {path}")})
                    };
                    let bytes = serde_json::to_vec(&body).unwrap();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                    let _ = s.write_all(&bytes).await;
                });
            }
        });
        (format!("http://{addr}"), handle, count)
    }

    #[tokio::test]
    async fn full_personal_flow_oauth_poll_task_draft_and_kb_sync() {
        let (api_base, server, token_calls) = spawn_mock_feishu_server().await;
        let data_dir = std::env::temp_dir().join(format!("dp-feishu-svc-{}", devpulse_core::ids::new_id()));
        let repo_dir = data_dir.join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let project = store
            .lock()
            .unwrap()
            .add_project("pay-web", &repo_dir.to_string_lossy(), None)
            .unwrap();
        let svc = Arc::new(FeishuService::new(store.clone(), &data_dir));

        // 1. 保存 App ID/Secret（安全加密落盘）并校验脱敏视图
        let cfg = svc
            .save_config(SaveFeishuConfig {
                app_id: "cli_mock_123".into(),
                app_secret: Some("sec_mock_secret_xyz".into()),
                clear_secret: false,
                api_base: Some(api_base.clone()),
                oauth_port: Some(0),
                poll_enabled: Some(true),
                poll_interval_secs: Some(120),
            })
            .unwrap_err();
        assert!(cfg.contains("1024"));

        // 选用可用高位端口
        let free_port = TcpListener::bind("127.0.0.1:0").await.unwrap().local_addr().unwrap().port();
        let cfg = svc
            .save_config(SaveFeishuConfig {
                app_id: "cli_mock_123".into(),
                app_secret: Some("sec_mock_secret_xyz".into()),
                clear_secret: false,
                api_base: Some(api_base),
                oauth_port: Some(free_port),
                poll_enabled: Some(true),
                poll_interval_secs: Some(120),
            })
            .unwrap();
        assert!(cfg.has_app_secret);
        assert!(cfg.identity.is_none());

        // 2. 测试应用连接
        let test_res = svc.test_connection().await.unwrap();
        assert!(test_res.ok && test_res.tenant_token_ok);

        // 3. 发起本地 OAuth 并模拟浏览器回调
        let start = svc.start_oauth(None).await.unwrap();
        assert!(start.authorize_url.contains("client_id=cli_mock_123"));
        let cb_url = format!("{}?code=mock_auth_code&state={}", start.redirect_uri, start.state);
        let cb_resp = reqwest::get(&cb_url).await.unwrap();
        assert!(cb_resp.status().is_success());
        let body = cb_resp.text().await.unwrap();
        assert!(body.contains("测试研发"));

        let cfg2 = svc.config_view().unwrap();
        assert_eq!(cfg2.identity.as_ref().unwrap().open_id, "ou_test_user");

        svc.vault.update(|v| v.token_expires_at = Some(0)).unwrap();
        let (first, second) = tokio::join!(svc.active_bearer_token(), svc.active_bearer_token());
        assert_eq!(first.unwrap(), second.unwrap());
        // 一次授权和一次刷新。第二个调用方必须复用新令牌。
        assert_eq!(token_calls.load(std::sync::atomic::Ordering::SeqCst), 2);

        // 4. 项目级绑定 Buglist 多维表并执行轮询同步
        let binding = svc
            .add_binding(NewFeishuBinding {
                project_id: project.project.id.clone(),
                doc_url: "https://acme.feishu.cn/base/AppMock1?table=tblMock1".into(),
                kind: FeishuDocKind::Buglist,
                title: None,
                sync_to_kb: true,
                poll_enabled: true,
            })
            .unwrap();
        let report = svc.sync_binding(&binding.id).await.unwrap();
        assert_eq!(report.binding.title, "支付中心多维表");
        assert_eq!(report.binding.tables.len(), 2);
        assert_eq!(report.binding.tables[0].name, "buglist 二期");
        assert_eq!(report.binding.tables[1].name, "需求list");
        assert_eq!(report.new_items, 3); // 1 条二期 Bug + 1 条需求 + 1 条 @我 评论
        assert_eq!(report.new_mentions.len(), 2); // Bug (@我+跟进人) + 评论 (@我)，需求(王五) 不误命中 @我
        assert!(report.kb_synced);
        let kb_path = report.kb_path.unwrap();
        assert!(repo_dir.join("docs").join(&kb_path).is_file());

        // 5. 知识库可检索同步下来的多个子表内容
        let hits = knowledge::search(&repo_dir, "重复扣款");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, format!("docs/{kb_path}"));
        assert_eq!(knowledge::search(&repo_dir, "退款对账单").len(), 1);

        // 6. 验证评论 @人名解析 & 多子表条目属性与完整上下文转任务
        let items = svc.list_items(Some(&project.project.id), None).unwrap();
        let comment = items.iter().find(|i| i.source_kind == FeishuItemSource::Mention).unwrap();
        assert!(comment.title.contains("@测试研发"));
        assert!(!comment.content.contains("ou_test_user"));
        assert_eq!(comment.author_name.as_deref(), Some("质量同学"));

        let req_item = items.iter().find(|i| i.table_id.as_deref() == Some("tblMock2")).unwrap();
        assert!(!req_item.mentioned_me);
        assert_eq!(req_item.table_name.as_deref(), Some("需求list"));
        assert!(req_item.source_url.contains("table=tblMock2&record=rec_req_1"));

        let bug = items.iter().find(|i| i.table_id.as_deref() == Some("tblMock1")).unwrap();
        assert!(bug.mentioned_me);

        // 飞书里已删除的记录和评论，下次完整同步后不再计入待处理
        assert_eq!(svc.open_mention_count().unwrap(), 2);
        for src in [bug, comment] {
            store.lock().unwrap().upsert_feishu_item(UpsertFeishuItem {
                binding_id: src.binding_id.clone(), project_id: src.project_id.clone(), table_id: src.table_id.clone(),
                table_name: src.table_name.clone(), source_kind: src.source_kind, external_id: format!("{}-gone", src.external_id),
                item_type: src.item_type, title: "已删除".into(), content: String::new(), author_name: None, author_open_id: None,
                mentioned_me: true, source_closed: false, source_url: src.source_url.clone(), revision_hash: "x".into(),
                raw_meta: None, source_updated_at: 1,
            }).unwrap();
        }
        // 整张子表被删除时，表内条目同样收起
        store.lock().unwrap().upsert_feishu_item(UpsertFeishuItem {
            binding_id: bug.binding_id.clone(), project_id: bug.project_id.clone(), table_id: Some("tblGone".into()),
            table_name: Some("已删子表".into()), source_kind: bug.source_kind, external_id: "tblGone:rec_1".into(),
            item_type: bug.item_type, title: "已删子表条目".into(), content: String::new(), author_name: None, author_open_id: None,
            mentioned_me: true, source_closed: false, source_url: bug.source_url.clone(), revision_hash: "x".into(),
            raw_meta: None, source_updated_at: 1,
        }).unwrap();
        assert_eq!(svc.open_mention_count().unwrap(), 5);
        assert_eq!(svc.sync_binding(&binding.id).await.unwrap().closed_items, 3);
        assert_eq!(svc.open_mention_count().unwrap(), 2);
        let draft = svc.prepare_task_draft(&bug.id).unwrap();
        assert_eq!(draft.title, "[Bug] 支付页偶现重复扣款");
        assert!(draft.prompt.contains("所属子表：buglist 二期"));
        assert!(draft.prompt.contains("跟进人/负责人：测试研发"));
        assert!(draft.prompt.contains("table=tblMock1&record=rec_001"));
        assert!(draft.prompt.contains("弱网连点提交未做幂等拦截"));
        assert!(draft.prompt.contains(&kb_path));

        // 个人模式也必须能找回已写入、未收到回执的记录，不重复 POST。
        let item = serde_json::from_value(json!({"code":"R1","title":"个人重试"})).unwrap();
        let (op, _) = svc
            .lock_store()
            .begin_confirmation(&project.project.id, None, &item)
            .unwrap();
        let write = || svc.write_requirement_to_bitable(&binding.id, (&op, 0), &item, "批次", "来源", None);
        assert!(write().await.unwrap_err().contains("record_id"));
        let recovered = write().await.unwrap();
        assert_eq!(recovered.0, "rec_resume");
        assert_eq!(write().await.unwrap(), recovered);

        server.abort();
        let _ = std::fs::remove_dir_all(&data_dir);
    }
}
