//! 自托管团队中心（devpulse-hub）多中心连接池（HubPool）：
//! - 一人多团队：每个已连接 Team Space 独立维护 Hub URL、加密令牌（按 `space_id` 索引）、
//!   授权项目同步、两级共享知识库本地镜像（`hub-kb/<space_id>/`）与飞书派活领取；
//! - 零任务监控：绝不上报或同步成员本机个人任务标题与状态，团队协同仅围绕胶囊、待认领池、飞书提单与共享知识库；
//! - 零配置无损升级：启动时自动将旧单团队 `hub_url / hub_token` 迁移为独立 Team Space。

mod dispatch_queue;
pub mod outbox;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use devpulse_core::store::hub_dispatch::HubDispatchLink;
use devpulse_core::{Store, protocol};
use devpulse_core::model::{ItemKind, NewTask, ProjectView, SpaceKind, TaskStatus, TurnStatus};
use devpulse_runner::feishu::bot::resolve_project;
use devpulse_runner::feishu::secrets::{HubSessionSecret, SecretVault};
use devpulse_runner::{DispatchInput, Engine, EngineEvent, knowledge};
use serde::Serialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Notify, oneshot, watch};

pub const DEFAULT_HUB_FEISHU_OAUTH_PORT: u16 = 17879;

struct PendingHubOAuth {
    space_id: String,
    state: String,
    expires_at: i64,
    cancel: Option<oneshot::Sender<()>>,
}

#[derive(Serialize, Clone)]
pub struct HubFeishuOAuthStart {
    pub space_id: String,
    pub authorize_url: String,
    pub redirect_uri: String,
    pub state: String,
    pub expires_at: i64,
    pub brand: String,
}

#[derive(Clone)]
pub struct HubClient {
    checked: Arc<Mutex<HashMap<String, Instant>>>,
    binary_uploads: Arc<Mutex<HashMap<String,bool>>>,
    http: reqwest::Client,
    vault: Arc<SecretVault>,
    credentials: Arc<crate::hub_credentials::HubCredentials>,
    migration_pending: Arc<std::sync::atomic::AtomicBool>,
    pending_oauth: Arc<Mutex<Option<PendingHubOAuth>>>,
}

#[derive(Serialize, Clone)]
pub struct HubState {
    pub space_id: Option<String>,
    pub team_id: Option<String>,
    pub name: Option<String>,
    pub url: Option<String>,
    pub connected: bool,
    pub user: Option<Value>,
    pub require_commit_hook: bool,
    pub personal: bool,
}

#[derive(Serialize, Clone, Debug)]
pub struct HubSpaceState {
    pub space_id: String,
    pub team_id: Option<String>,
    pub name: String,
    pub url: String,
    pub connected: bool,
    pub user: Option<Value>,
    pub require_commit_hook: bool,
    pub personal: bool,
}

pub struct HubAuthResult {
    pub token: String,
    pub user: Value,
    pub team_id: Option<String>,
    pub team_name: Option<String>,
    pub personal: Option<bool>,
}

#[derive(Serialize, Clone, Debug)]
pub struct HubProbeResult {
    pub url: String,
    pub latency_ms: u64,
    pub version: String,
    pub schema: i64,
    pub commit: Option<String>,
    pub features: Vec<String>,
    pub has_migration_feature: bool,
    pub protocol_ok: bool,
    pub protocol_error: Option<String>,
    pub initialized: bool,
    pub closed: bool,
    pub personal: Option<bool>,
    pub team_id: Option<String>,
    pub team_name: Option<String>,
    pub migration_status: String,
    pub migrated_to: Option<String>,
    /// `"match" | "mismatch" | "uninitialized" | "unknown" | "unverified"`
    pub team_id_status: String,
    pub can_import: bool,
    pub can_switch_to: bool,
    /// Hub `/api/health` 声明是否设置了初始化口令：`Some(true)` 要求、`Some(false)` 未设置、`None` 旧版 Hub 未提供。
    pub setup_token_required: Option<bool>,
}

fn user_meta_key(space_id: &str) -> String {
    format!("hub_user:{space_id}")
}

fn require_hook_meta_key(space_id: &str) -> String {
    format!("hub_require_commit_hook:{space_id}")
}

fn personal_meta_key(space_id: &str) -> String {
    format!("hub_personal:{space_id}")
}

pub fn kb_team_dir(data_dir: &Path, space_id: &str) -> PathBuf {
    knowledge::hub_kb_team_dir(data_dir, space_id)
}

pub fn kb_project_dir(data_dir: &Path, space_id: &str, hub_project_id: &str) -> PathBuf {
    knowledge::hub_kb_project_dir(data_dir, space_id, hub_project_id)
}

impl HubClient {
    pub fn new(vault: Arc<SecretVault>) -> Self {
        Self {
            vault,
            checked: Default::default(),
            binary_uploads: Default::default(),
            credentials: Default::default(),
            migration_pending: Default::default(),
            pending_oauth: Arc::new(Mutex::new(None)),
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(20))
                .build()
                .expect("http client"),
        }
    }

    /// 先导入多团队凭据，再兼容旧单团队。凭据库不可用时保留旧值，下次启动重试。
    pub fn migrate(&self, s: &mut Store) -> Result<(), String> {
        let result = self.import_sessions(s);
        self.migration_pending.store(result.is_err(), std::sync::atomic::Ordering::Relaxed);
        result
    }

    pub fn is_migration_pending(&self) -> bool {
        self.migration_pending.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn import_sessions(&self, s: &mut Store) -> Result<(), String> {
        let v = self.vault.load()?;
        for (id, session) in &v.hub_sessions {
            self.credentials.import(id, session)?;
        }
        let meta_token = s.meta_get("hub_token").map_err(|e| e.to_string())?;
        let meta_url = s.meta_get("hub_url").map_err(|e| e.to_string())?;
        let legacy_url = if meta_token.is_some() { meta_url } else { v.hub_url.clone().or(meta_url) }
            .map(|u| u.trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty());
        let legacy_token = meta_token.as_ref().or(v.hub_token.as_ref()).filter(|t| !t.is_empty());
        if legacy_token.is_some() && legacy_url.is_none() {
            return Err("旧团队凭据缺少中心地址".into());
        }
        if let Some(url) = legacy_url {
            let team_name = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))
                .unwrap_or(&url)
                .to_string();
            let space = s.upsert_team_space(&url, None, &team_name).map_err(|e| e.to_string())?;
            if let Some(tok) = legacy_token {
                self.credentials.import(&space.id, &HubSessionSecret {
                    hub_url: url.clone(),
                    hub_token: tok.clone(),
                })?;
            }
            if meta_token.is_some() {
                s.meta_set("hub_token", None).map_err(|e| e.to_string())?;
            }
            if let Some(u) = s.meta_get("hub_user").map_err(|e| e.to_string())? {
                if s.meta_get(&user_meta_key(&space.id)).map_err(|e| e.to_string())?.is_none() {
                    s.meta_set(&user_meta_key(&space.id), Some(&u)).map_err(|e| e.to_string())?;
                }
                s.meta_set("hub_user", None).map_err(|e| e.to_string())?;
            }
            if s.meta_get("hub_share_tasks").map_err(|e| e.to_string())?.is_some() {
                s.meta_set("hub_share_tasks", None).map_err(|e| e.to_string())?;
            }
            s.meta_set("hub_url", None).map_err(|e| e.to_string())?;
        }
        if !v.hub_sessions.is_empty() || v.hub_token.is_some() || v.hub_url.is_some() {
            self.vault.update(|sec| {
                sec.hub_sessions.clear();
                sec.hub_token = None;
                sec.hub_url = None;
            })?;
        }
        Ok(())
    }

    /// 读取指定团队空间的 `(hub_url, token)`（强制 origin 绑定，防止跨中心串令牌）。
    pub fn token_for(&self, s: &Store, space_id: &str) -> Result<Option<(String, String)>, String> {
        let Ok(space) = s.get_space(space_id) else {
            return Ok(None);
        };
        if space.kind != SpaceKind::Team {
            return Ok(None);
        }
        let Some(url) = space.hub_url.as_deref().map(|u| u.trim().trim_end_matches('/')).filter(|u| !u.is_empty()) else {
            return Ok(None);
        };
        if let Some(sess) = self.credentials.read(space_id)?
            && sess.hub_url.trim().trim_end_matches('/').eq_ignore_ascii_case(url)
            && !sess.hub_token.is_empty()
        {
            return Ok(Some((url.to_string(), sess.hub_token.clone())));
        }
        Ok(None)
    }

    pub fn set_session(
        &self,
        s: &mut Store,
        space_id: &str,
        url: Option<&str>,
        token: Option<&str>,
        user: Option<&Value>,
    ) -> Result<(), String> {
        // 避免迁移中断后退出登录，残留的旧令牌在下次启动时又被导入。
        if self.migration_pending.load(std::sync::atomic::Ordering::Relaxed) {
            self.migrate(s)?;
        }
        match (url, token) {
            (Some(u), Some(t)) if !u.trim().is_empty() && !t.is_empty() => {
                self.credentials.write(space_id, &HubSessionSecret {
                    hub_url: u.trim().trim_end_matches('/').to_string(),
                    hub_token: t.to_string(),
                })?;
            }
            _ => self.credentials.delete(space_id)?,
        }
        let user_str = user.filter(|u| !u.is_null()).map(Value::to_string);
        s.meta_set(&user_meta_key(space_id), user_str.as_deref())
            .map_err(|e| e.to_string())
    }

    pub fn list_spaces(&self, s: &Store) -> Vec<HubSpaceState> {
        let spaces = s.list_spaces().unwrap_or_default();
        spaces
            .into_iter()
            .filter(|sp| sp.kind == SpaceKind::Team)
            .filter_map(|sp| {
                let url = sp.hub_url?.trim().trim_end_matches('/').to_string();
                if url.is_empty() {
                    return None;
                }
                let connected = self.credentials.read(&sp.id).ok().flatten()
                    .is_some_and(|sess| {
                        sess.hub_url.trim().trim_end_matches('/').eq_ignore_ascii_case(&url) && !sess.hub_token.is_empty()
                    });
                let user = s
                    .meta_get(&user_meta_key(&sp.id))
                    .ok()
                    .flatten()
                    .and_then(|raw| serde_json::from_str(&raw).ok());
                let require_commit_hook = self.is_commit_hook_enforced(s, &sp.id);
                let personal = self.is_personal(s, &sp.id);
                Some(HubSpaceState {
                    space_id: sp.id.clone(),
                    team_id: sp.team_id,
                    name: sp.name,
                    url,
                    connected,
                    user,
                    require_commit_hook,
                    personal,
                })
            })
            .collect()
    }

    pub fn is_commit_hook_enforced(&self, s: &Store, space_id: &str) -> bool {
        let Ok(sp) = s.get_space(space_id) else {
            return false;
        };
        if sp.kind != SpaceKind::Team {
            return false;
        }
        s.meta_get(&require_hook_meta_key(space_id))
            .ok()
            .flatten()
            .is_some_and(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"))
    }

    pub fn set_commit_hook_enforced(&self, s: &mut Store, space_id: &str, enforced: bool) {
        let _ = s.meta_set(&require_hook_meta_key(space_id), Some(if enforced { "1" } else { "0" }));
    }

    pub fn is_personal(&self, s: &Store, space_id: &str) -> bool {
        let Ok(sp) = s.get_space(space_id) else {
            return false;
        };
        if sp.kind != SpaceKind::Team {
            return false;
        }
        s.meta_get(&personal_meta_key(space_id))
            .ok()
            .flatten()
            .is_some_and(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"))
    }

    pub fn set_personal(&self, s: &mut Store, space_id: &str, personal: bool) {
        let _ = s.meta_set(&personal_meta_key(space_id), Some(if personal { "1" } else { "0" }));
    }

    pub fn resolve_space_id(&self, s: &Store, requested: Option<&str>) -> Option<String> {
        if let Some(id) = requested.map(str::trim).filter(|x| !x.is_empty()) {
            return Some(id.to_string());
        }
        let all = self.list_spaces(s);
        if let Some(active) = s.meta_get("hub_active_space_id").ok().flatten()
            && all.iter().any(|x| x.space_id == active)
        {
            return Some(active);
        }
        all.iter()
            .find(|x| x.connected)
            .or_else(|| all.first())
            .map(|x| x.space_id.clone())
    }

    pub fn state_for(&self, s: &Store, space_id: Option<&str>) -> HubState {
        let Some(sid) = self.resolve_space_id(s, space_id) else {
            return HubState {
                space_id: None,
                team_id: None,
                name: None,
                url: None,
                connected: false,
                user: None,
                require_commit_hook: false,
                personal: false,
            };
        };
        match self.list_spaces(s).into_iter().find(|x| x.space_id == sid) {
            Some(sp) => HubState {
                space_id: Some(sp.space_id),
                team_id: sp.team_id,
                name: Some(sp.name),
                url: Some(sp.url),
                connected: sp.connected,
                user: sp.user,
                require_commit_hook: sp.require_commit_hook,
                personal: sp.personal,
            },
            None => HubState {
                space_id: None,
                team_id: None,
                name: None,
                url: None,
                connected: false,
                user: None,
                require_commit_hook: false,
                personal: false,
            },
        }
    }

    pub fn clear_checked(&self, url: &str) {
        let base = url.trim().trim_end_matches('/');
        self.checked.lock().unwrap_or_else(|e| e.into_inner()).remove(base);
    }

fn is_valid_hub_service(service: Option<&str>) -> bool {
    matches!(service, Some("devpulse-hub" | "miaomo-hub"))
}

    async fn handshake(&self, base: &str) -> Result<(), String> {
        if self.checked.lock().unwrap().get(base).is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
            return Ok(());
        }
        let resp = self.http.get(format!("{base}/api/health")).header(reqwest::header::CACHE_CONTROL, "no-cache").send().await.map_err(net_err)?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Err("缺少协议握手，请先升级 Hub".into());
        }
        let v = parse(resp).await?;
        let number = |k: &str| v[k].as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
        protocol::check(protocol::CURRENT, number("protocol_min"), number("protocol_max"))?;
        if !Self::is_valid_hub_service(v["service"].as_str()) { return Err("请检查团队中心地址".into()); }
        let binary=v["features"].as_array().is_some_and(|fs|fs.iter().any(|f|f=="attachment_binary_v1"));
        self.binary_uploads.lock().unwrap().insert(base.into(),binary);
        self.checked.lock().unwrap().insert(base.into(), Instant::now());
        Ok(())
    }

    /// `kind`：`setup`（首个管理员）/ `login` / `register`（邀请码）/ `pair`（设备配对码）。
    pub async fn auth(&self, url: &str, kind: &str, mut body: Value, device: &str) -> Result<HubAuthResult, String> {
        if !["setup", "login", "register", "pair"].contains(&kind) {
            return Err("未知鉴权方式".into());
        }
        let base = normalize(url)?;
        self.handshake(&base).await?;
        let req_personal = if kind == "setup" {
            body.get("personal").and_then(Value::as_bool)
        } else {
            None
        };
        body["device"] = json!(device);
        let resp = self.http.post(format!("{base}/api/{kind}")).header(protocol::HEADER_MIAOMO, protocol::CURRENT).header(protocol::HEADER, protocol::CURRENT).json(&body).send().await.map_err(net_err)?;
        let v = parse(resp).await?;
        let token = v.get("token").and_then(Value::as_str).ok_or("团队中心未返回令牌")?.to_string();
        let user = v.get("user").cloned().unwrap_or(Value::Null);
        let team_id = v.get("team_id").and_then(Value::as_str).map(str::to_string);
        let team_name = v.get("team_name").and_then(Value::as_str).map(str::to_string);
        let personal = v.get("personal").and_then(Value::as_bool).or(req_personal);
        Ok(HubAuthResult { token, user, team_id, team_name, personal })
    }

    /// 探测任意 Hub 地址的健康状态、能力列表、迁移状态与 `team_id` 一致性（绕过 60 秒握手缓存）。
    pub async fn probe(&self, url: &str, expected_team_id: Option<&str>) -> Result<HubProbeResult, String> {
        let base = normalize(url)?;
        let started = Instant::now();
        let resp = self
            .http
            .get(format!("{base}/api/health"))
            .header(reqwest::header::CACHE_CONTROL, "no-cache")
            .send()
            .await
            .map_err(net_err)?;
        let latency_ms = started.elapsed().as_millis() as u64;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Err("目标地址缺少 /api/health 接口，请检查地址或先升级 Hub".into());
        }
        let v = parse(resp).await?;
        if !Self::is_valid_hub_service(v["service"].as_str()) {
            return Err("目标地址不是有效的 Miaomo 团队中心（service 不匹配）".into());
        }
        let number = |k: &str| v[k].as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
        let pmin = number("protocol_min");
        let pmax = number("protocol_max");
        let (protocol_ok, protocol_error) = match protocol::check(protocol::CURRENT, pmin, pmax) {
            Ok(()) => (true, None),
            Err(e) => (false, Some(e.to_string())),
        };
        let features: Vec<String> = v["features"]
            .as_array()
            .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let has_migration_feature = features.iter().any(|f| f == "hub_migration");
        let initialized = v["initialized"].as_bool().unwrap_or(false);
        let closed = v["closed"].as_bool().unwrap_or(false);
        let personal = v.get("personal").and_then(Value::as_bool);
        let team_id = v["team_id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let team_name = v["team_name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let migration_status = v["migration_status"]
            .as_str()
            .unwrap_or("active")
            .to_string();
        let migrated_to = v["migrated_to"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let clean_expected = expected_team_id.map(str::trim).filter(|s| !s.is_empty());
        let team_id_status = match clean_expected {
            Some(exp) => {
                if !initialized {
                    "uninitialized"
                } else if let Some(ref got) = team_id {
                    if got == exp { "match" } else { "mismatch" }
                } else {
                    "unknown"
                }
            }
            None => "unverified",
        }
        .to_string();

        let can_import = !initialized && !closed && protocol_ok && has_migration_feature;
        let can_switch_to = initialized
            && !closed
            && protocol_ok
            && matches!(team_id_status.as_str(), "match" | "unverified");
        let setup_token_required = v.get("setup_token_required").and_then(Value::as_bool);

        Ok(HubProbeResult {
            url: base,
            latency_ms,
            version: v["version"].as_str().unwrap_or("").to_string(),
            schema: v["schema"].as_i64().unwrap_or(0),
            commit: v["commit"].as_str().map(str::to_string),
            features,
            has_migration_feature,
            protocol_ok,
            protocol_error,
            initialized,
            closed,
            personal,
            team_id,
            team_name,
            migration_status,
            migrated_to,
            team_id_status,
            can_import,
            can_switch_to,
            setup_token_required,
        })
    }

    pub async fn request(&self, url: &str, token: &str, method: &str, path: &str, body: Option<Value>) -> Result<Value, String> {
        if !path.starts_with("/api/") || path.contains("..") {
            return Err("非法路径".into());
        }
        let base = normalize(url)?;
        self.handshake(&base).await?;
        let m = reqwest::Method::from_bytes(method.to_uppercase().as_bytes()).map_err(|_| "非法方法")?;
        let mut req = self.http.request(m, format!("{base}{path}")).header(protocol::HEADER, protocol::CURRENT).bearer_auth(token);
        if path == "/api/health" {
            req = req.header(reqwest::header::CACHE_CONTROL, "no-cache");
        }
        let hook_update = body.as_ref().and_then(|v| v["require_commit_hook"].as_bool())
            .filter(|_| path == "/api/team" && method.eq_ignore_ascii_case("PUT"));
        let mesh_list_op = path == "/api/mesh"
            && method.eq_ignore_ascii_case("POST")
            && body.as_ref().and_then(|v| v["op"].as_str()) == Some("list");
        let drift_update = body.as_ref().and_then(|v| v["drift_policy"].as_str())
            .filter(|_| path.starts_with("/api/projects/") && method.eq_ignore_ascii_case("PUT"))
            .map(str::to_owned);
        if let Some(mut b) = body {
            sanitize_payload(&mut b);
            if method=="POST" && path.starts_with("/api/capsules/") && path.ends_with("/attachments")
                && self.binary_uploads.lock().unwrap().get(&base)==Some(&true) {
                use base64::{Engine as _,engine::general_purpose::STANDARD};
                let raw=STANDARD.decode(b["data_b64"].as_str().ok_or("缺少附件数据")?).map_err(|_|"附件编码无效")?;
                b["data_b64"]=json!("");
                req=self.http.post(format!("{base}{path}/binary"))
                    .header(protocol::HEADER,protocol::CURRENT).bearer_auth(token)
                    .header("x-miaomo-attachment",STANDARD.encode(b.to_string()))
                    .header("content-type","application/octet-stream").body(raw);
            }else{req = req.json(&b);}
        }
        let response = req.send().await.map_err(net_err)?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(EXPIRED.into());
        }
        let status = response.status();
        if path == "/api/mesh" && matches!(status.as_u16(), 404 | 405) {
            let v: Value = response.json().await.unwrap_or(Value::Null);
            let server_err = v.get("error").and_then(Value::as_str);
            return Err(mesh_error_for_status(status, server_err, mesh_list_op));
        }
        if hook_update.is_some() && matches!(status.as_u16(), 404 | 405 | 422) {
            return Err(format!("团队中心不支持提交钩子策略，请管理员升级 Hub 后重试（HTTP {status}）"));
        }
        if (path.contains("/requirements/") || path.ends_with("/feishu-doc-preview"))
            && matches!(status.as_u16(), 404 | 405)
        {
            let detail = parse(response).await.unwrap_err();
            return Err(format!("{detail}。请确认项目和需求仍存在，旧版 Hub 请先升级以支持需求拆解"));
        }
        let value = parse(response).await?;
        if drift_update.is_some_and(|policy| value["project"]["drift_policy"] != policy) {
            return Err("团队中心未确认偏离策略，请管理员升级 Hub 后重试".into());
        }
        if hook_update.is_some_and(|enabled| value["require_commit_hook"] != enabled) {
            return Err("团队中心未确认钩子策略，请管理员升级 Hub 后重试".into());
        }
        Ok(value)
    }

    /// 从指定团队中心拉取当前成员有权限的项目列表，并同步至本地该团队空间（自动匹配本机已有 Git 检出）。
    pub async fn sync_space_projects(&self, engine: &Engine, space_id: &str) -> Result<Vec<ProjectView>, String> {
        let (url, token) = {
            let s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
            self.token_for(&s, space_id)?
                .ok_or_else(|| "该团队空间尚未连接".to_string())?
        };
        let resp = self.request(&url, &token, "GET", "/api/projects", None).await?;
        let team_meta = self.request(&url, &token, "GET", "/api/team", None).await.ok();
        let list = resp
            .get("projects")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let mut s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(meta) = team_meta {
            if let Some(req_hook) = meta.get("require_commit_hook").and_then(Value::as_bool) {
                self.set_commit_hook_enforced(&mut s, space_id, req_hook);
            }
            if let Some(personal) = meta.get("personal").and_then(Value::as_bool) {
                self.set_personal(&mut s, space_id, personal);
            }
            adopt_team_name(&mut s, space_id, &meta);
        }
        let mut active_ids = Vec::with_capacity(list.len());
        for item in &list {
            let Some(hp_id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let name = item.get("name").and_then(Value::as_str).unwrap_or("未命名项目");
            let remote = item.get("sanitized_remote").and_then(Value::as_str);
            let rk = item.get("repo_key").and_then(Value::as_str);
            let pv = s
                .upsert_hub_project(space_id, hp_id, name, remote, rk)
                .map_err(|e| e.to_string())?;
            s.set_project_hub_slug(&pv.project.id, item.get("slug").and_then(Value::as_str))
                .map_err(|e| e.to_string())?;
            if let Some(dp) = item.get("drift_policy").and_then(Value::as_str) {
                let _ = s.meta_set(
                    &crate::drift::hub_drift_policy_meta_key(&pv.project.id),
                    Some(dp),
                );
            }
            if let Some(def_env) = item.get("default_env_key").and_then(Value::as_str) {
                let val = if def_env.trim().is_empty() { None } else { Some(def_env.trim()) };
                let _ = s.meta_set(&knowledge::project_default_env_meta_key(hp_id), val);
            }
            active_ids.push(hp_id.to_string());
        }
        s.detach_stale_hub_projects(space_id, &active_ids)
            .map_err(|e| e.to_string())?;
        s.merge_duplicate_hub_projects(space_id).map_err(|e| e.to_string())?;
        knowledge::adopt_merged_kb_dirs(&engine.data_dir(), &s.merged_projects().map_err(|e| e.to_string())?);
        s.list_projects_in_space(space_id).map_err(|e| e.to_string())
    }
}

/// 以团队中心的名称为准更新本地空间名（管理员改名后，成员收到广播或重连时生效）。
pub fn adopt_team_name(s: &mut Store, space_id: &str, meta: &Value) {
    let Some(name) = meta.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()) else {
        return;
    };
    if s.get_space(space_id).is_ok_and(|sp| sp.name != name) {
        let _ = s.rename_space(space_id, name);
    }
}

pub const EXPIRED: &str = "团队登录已失效，请重新登录";

fn sanitize_payload(body: &mut Value) {
    fn clean(item: &mut Value) {
        if let Some(Value::String(title)) = item.get_mut("title") {
            *title = devpulse_runner::project::safe_title(title);
        }
        if let Some(Value::String(title)) = item.pointer_mut("/context/task/title") {
            *title = devpulse_runner::project::safe_title(title);
        }
        if let Some(Value::String(remote)) = item.get_mut("project_remote") {
            *remote = devpulse_core::remote::sanitize_remote(remote);
        }
        if let Some(Value::String(remote)) = item.pointer_mut("/context/project/remote_url") {
            *remote = devpulse_core::remote::sanitize_remote(remote);
        }
        if let Some(Value::String(summary)) = item.get_mut("summary") {
            *summary = devpulse_core::sanitize::scan_and_redact_text(summary).redacted;
        }
        if let Some(Value::String(action_desc)) = item.get_mut("action_desc") {
            *action_desc = devpulse_core::sanitize::scan_and_redact_text(action_desc).redacted;
        }
    }
    clean(body);
    if let Some(tasks) = body.get_mut("tasks").and_then(Value::as_array_mut) {
        tasks.iter_mut().for_each(clean);
    }
}

fn normalize(url: &str) -> Result<String, String> {
    let u = url.trim().trim_end_matches('/');
    if !(u.starts_with("http://") || u.starts_with("https://")) {
        return Err("团队中心地址需以 http:// 或 https:// 开头".into());
    }
    Ok(u.to_string())
}

fn net_err(e: reqwest::Error) -> String {
    format!("无法连接团队中心：{e}")
}

const HUB_MESH_UPGRADE_MSG: &str =
    "当前团队中心版本较旧，暂不支持跨设备群聊。请管理员升级团队中心到最新版（Schema 15）后再试；本机群聊不受影响。";

fn mesh_error_for_status(status: reqwest::StatusCode, server_err: Option<&str>, is_list: bool) -> String {
    if matches!(status.as_u16(), 404 | 405)
        && (server_err.is_none() || (is_list && server_err == Some("房间或成员不可用")))
    {
        return HUB_MESH_UPGRADE_MSG.into();
    }
    server_err
        .map(str::to_string)
        .unwrap_or_else(|| format!("团队中心返回 {status}"))
}

async fn parse(resp: reqwest::Response) -> Result<Value, String> {
    let status = resp.status();
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(v
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("团队中心返回 {status}")));
    }
    Ok(v)
}

impl HubClient {
    /// 从 Hub 游标分页拉取授权的共享知识库条目（默认不含正文 + 按本地 SHA-256 差量批量拉取 Blob），
    /// 仅在 `has_more == false` 且全部缺失 Blob 落盘后才按目录清理旧文件；任一页断网绝不误删本地既有镜像。
    pub async fn pull_space_kb(
        &self,
        engine: &Engine,
        space_id: &str,
        hub_project_id: Option<&str>,
        env_key: Option<&str>,
    ) -> Result<Value, String> {
        let Some((url, token)) = ({
            let s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
            self.token_for(&s, space_id)?
        }) else {
            return Ok(json!({ "pulled": 0 }));
        };

        let pid_opt = hub_project_id.map(str::trim).filter(|s| !s.is_empty());
        let env_opt = env_key.map(str::trim).filter(|s| !s.is_empty());

        // 1. 游标翻页拉取全部元数据，任一页出错直接返回 Err，不动本地镜像
        let mut all_entries: Vec<Value> = Vec::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0usize;
        loop {
            pages += 1;
            if pages > 200 {
                return Err("知识库分页拉取页数超限，已中止以保护本地镜像".into());
            }
            let mut path = String::from("/api/kb/entries?include_content=false&limit=200");
            if let Some(pid) = pid_opt {
                path.push_str("&project_id=");
                path.push_str(&url_encode_q(pid));
            }
            if let Some(ek) = env_opt {
                path.push_str("&env_key=");
                path.push_str(&url_encode_q(ek));
            }
            if let Some(ref cur) = cursor {
                path.push_str("&cursor=");
                path.push_str(&url_encode_q(cur));
            }
            let resp = self.request(&url, &token, "GET", &path, None).await?;
            let batch = resp
                .get("entries")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            all_entries.extend(batch);
            let has_more = resp.get("has_more").and_then(Value::as_bool).unwrap_or(false);
            if !has_more {
                break;
            }
            let next_cur = resp
                .get("next_cursor")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if next_cur.is_none() || next_cur == cursor {
                break;
            }
            cursor = next_cur;
        }

        // 2. 比对本地镜像 SHA-256，收集缺失或变更的 content_sha256
        let data_dir = engine.data_dir().to_path_buf();
        let sid = space_id.to_string();
        let entries_for_scan = all_entries.clone();
        let missing_hashes: Vec<String> = tokio::task::spawn_blocking(move || {
            collect_missing_blob_hashes(&data_dir, &sid, &entries_for_scan)
        })
        .await
        .map_err(|e| e.to_string())?;

        // 3. 分批（<= 50）请求 POST /api/kb/blobs/batch 拉取缺失正文；任一批失败直接返回 Err，不动本地镜像
        let mut blobs: HashMap<String, String> = HashMap::new();
        let mut queue: Vec<String> = missing_hashes;
        let mut rounds = 0usize;
        while !queue.is_empty() {
            rounds += 1;
            if rounds > 500 {
                return Err("批量拉取知识库正文轮次超限".into());
            }
            let take = queue.len().min(50);
            let chunk: Vec<String> = queue.drain(..take).collect();
            let resp = self
                .request(&url, &token, "POST", "/api/kb/blobs/batch", Some(json!({ "hashes": chunk })))
                .await?;
            if let Some(map) = resp.get("blobs").and_then(Value::as_object) {
                for (k, v) in map {
                    if let Some(text) = v.as_str() {
                        blobs.insert(k.clone(), text.to_string());
                    }
                }
            }
            if resp.get("truncated").and_then(Value::as_bool).unwrap_or(false)
                && let Some(rem) = resp.get("remaining_hashes").and_then(Value::as_array)
            {
                let mut re_queued = Vec::new();
                for r in rem {
                    if let Some(h) = r.as_str()
                        && !blobs.contains_key(h)
                    {
                        re_queued.push(h.to_string());
                    }
                }
                if !re_queued.is_empty() {
                    re_queued.extend(queue);
                    queue = re_queued;
                }
            }
        }

        // 4. 全部页与缺失正文齐全后，原子落盘并仅清理本次完整覆盖的目录
        let data_dir2 = engine.data_dir().to_path_buf();
        let sid2 = space_id.to_string();
        let target_pid = pid_opt.map(str::to_string);
        let target_env = env_opt.map(str::to_string);
        let (written, changed) = tokio::task::spawn_blocking(move || {
            write_kb_mirror_with_blobs(
                &data_dir2,
                &sid2,
                target_pid.as_deref(),
                target_env.as_deref(),
                &all_entries,
                &blobs,
            )
        })
        .await
        .map_err(|e| e.to_string())??;
        Ok(json!({ "ok": true, "pulled": written, "changed": changed }))
    }

    /// 扫描本机仓库远端分支名列表并提交至 Hub 自动生成待确认环境候选（不自动激活）。
    pub async fn guess_project_envs(&self, engine: &Engine, local_project_id: &str) -> Result<Value, String> {
        let (hub_project_id, local_path, url, token) = {
            let s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
            let proj = s.get_project(local_project_id).map_err(|e| e.to_string())?;
            let hpid = proj
                .project
                .hub_project_id
                .clone()
                .ok_or_else(|| "该项目未绑定团队项目".to_string())?;
            let lp = proj
                .local_path
                .map(PathBuf::from)
                .ok_or_else(|| "该项目尚未绑定本地代码目录，无法扫描分支".to_string())?;
            let (url, token) = self
                .token_for(&s, &proj.project.space_id)?
                .ok_or_else(|| "当前团队未连接或令牌已失效".to_string())?;
            (hpid, lp, url, token)
        };
        let branches = tokio::task::spawn_blocking(move || devpulse_runner::git::list_remote_branches(&local_path))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        self.request(
            &url,
            &token,
            "POST",
            &format!("/api/projects/{hub_project_id}/envs/guess"),
            Some(json!({ "branches": branches })),
        )
        .await
    }

    /// 将本机项目已提交的 `docs/` 与 `.ai/` 经脱敏扫描后按环境映射（CAS 快进）或单快照模式同步到团队中心，随后刷新本地共享镜像。
    pub async fn push_project_kb(
        &self,
        engine: &Engine,
        local_project_id: &str,
        target_env_key: Option<&str>,
        force_reset: bool,
    ) -> Result<Value, String> {
        let (space_id, hub_project_id, local_path, url, token) = {
            let s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
            let proj = s.get_project(local_project_id).map_err(|e| e.to_string())?;
            let hpid = proj
                .project
                .hub_project_id
                .clone()
                .ok_or_else(|| "该项目未绑定团队项目，无法同步到团队共享知识库".to_string())?;
            let lp = proj
                .local_path
                .map(PathBuf::from)
                .ok_or_else(|| "该项目在本机尚未绑定检出目录".to_string())?;
            let (url, token) = self
                .token_for(&s, &proj.project.space_id)?
                .ok_or_else(|| "当前团队未连接或令牌已失效".to_string())?;
            (proj.project.space_id, hpid, lp, url, token)
        };

        // 先查询该项目已激活的环境分支映射
        let envs_resp = self
            .request(&url, &token, "GET", &format!("/api/projects/{hub_project_id}/envs"), None)
            .await
            .unwrap_or_else(|_| json!({ "active_envs": [] }));
        let active_envs = envs_resp
            .get("active_envs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        if let Some(def_env) = envs_resp.get("default_env_key").and_then(Value::as_str) {
            let mut s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
            let val = if def_env.trim().is_empty() { None } else { Some(def_env.trim()) };
            let _ = s.meta_set(&knowledge::project_default_env_meta_key(&hub_project_id), val);
        }

        let mut total_created = 0usize;
        let mut total_updated = 0usize;
        let mut total_unchanged = 0usize;
        let mut total_pruned = 0usize;
        let mut prune_skipped = 0usize;
        let mut all_blocked: Vec<String> = Vec::new();
        let mut env_results: Vec<Value> = Vec::new();
        let mut skipped_non_ff: Vec<Value> = Vec::new();

        if active_envs.is_empty() {
            // 单快照兼容模式（0 个已激活环境）
            let lp = local_path.clone();
            let (git_commit, docs, client_blocked) =
                tokio::task::spawn_blocking(move || knowledge::collect_committed_repo_kb(&lp))
                    .await
                    .map_err(|e| e.to_string())??;
            all_blocked.extend(client_blocked);
            let all_paths: Vec<String> = docs.iter().map(|d| d.path.clone()).collect();
            let chunks: Vec<&[knowledge::SyncableKbDoc]> = if docs.is_empty() {
                vec![&[][..]]
            } else {
                docs.chunks(200).collect()
            };
            let total_chunks = chunks.len();
            for (idx, chunk) in chunks.into_iter().enumerate() {
                let is_final = idx + 1 == total_chunks;
                let resp = self
                    .request(
                        &url,
                        &token,
                        "POST",
                        "/api/kb/sync",
                        Some(json!({
                            "project_id": hub_project_id,
                            "git_commit": git_commit,
                            "prune_repo_paths": true,
                            "is_final_batch": is_final,
                            "all_repo_paths": if is_final { Some(&all_paths) } else { None },
                            "entries": chunk,
                        })),
                    )
                    .await?;
                if let Some(rep) = resp.get("report") {
                    total_created += rep["created"].as_u64().unwrap_or(0) as usize;
                    total_updated += rep["updated"].as_u64().unwrap_or(0) as usize;
                    total_unchanged += rep["unchanged"].as_u64().unwrap_or(0) as usize;
                    total_pruned += rep["pruned"].as_u64().unwrap_or(0) as usize;
                    prune_skipped += rep["prune_skipped"].as_u64().unwrap_or(0) as usize;
                    if let Some(arr) = rep.get("blocked_sensitive").and_then(Value::as_array) {
                        for v in arr {
                            if let Some(s) = v.as_str() {
                                all_blocked.push(s.to_string());
                            }
                        }
                    }
                }
            }
        } else {
            // 多环境分支快照 CAS 快进模式
            let filter_ek = target_env_key.map(str::trim).filter(|s| !s.is_empty());
            for env_item in active_envs {
                let Some(ek) = env_item.get("env_key").and_then(Value::as_str) else {
                    continue;
                };
                if let Some(want) = filter_ek
                    && !ek.eq_ignore_ascii_case(want)
                {
                    continue;
                }
                let Some(branch_name) = env_item.get("branch_name").and_then(Value::as_str) else {
                    continue;
                };
                let mv = env_item.get("mapping_version").and_then(Value::as_i64).unwrap_or(1);
                let expected_head = env_item
                    .get("head_commit")
                    .and_then(Value::as_str)
                    .map(str::to_string);

                let lp = local_path.clone();
                let br_owned = branch_name.to_string();
                let exp_clone = expected_head.clone();
                let fetch_and_collect = tokio::task::spawn_blocking(move || -> Result<Option<(String, i64, Vec<knowledge::SyncableKbDoc>, Vec<String>, bool)>, String> {
                    let (new_head, commit_at) = devpulse_runner::git::fetch_branch_head(&lp, &br_owned)
                        .map_err(|e| format!("拉取分支 `{br_owned}` 失败：{e}"))?;
                    if !force_reset && exp_clone.as_deref() == Some(new_head.as_str()) {
                        return Ok(Some((new_head, commit_at, Vec::new(), Vec::new(), true)));
                    }
                    if !force_reset
                        && let Some(ref old_head) = exp_clone
                    {
                        let is_ff = devpulse_runner::git::check_is_ancestor(&lp, old_head, &new_head).unwrap_or(false);
                        if !is_ff {
                            return Ok(None);
                        }
                    }
                    let (sha, ts, docs, blocked) = knowledge::collect_committed_repo_kb_at_ref(&lp, &new_head)?;
                    Ok(Some((sha, ts, docs, blocked, false)))
                })
                .await
                .map_err(|e| e.to_string())??;

                let Some((new_head, commit_at, docs, client_blocked, up_to_date)) = fetch_and_collect else {
                    skipped_non_ff.push(json!({
                        "env_key": ek,
                        "branch_name": branch_name,
                        "expected_head": expected_head,
                        "reason": "远端分支发生非快进改写（可能强推），已跳过同步，请管理员核查后执行强制重置",
                    }));
                    continue;
                };
                if up_to_date {
                    env_results.push(json!({
                        "env_key": ek,
                        "branch_name": branch_name,
                        "head_commit": new_head,
                        "status": "up_to_date",
                    }));
                    continue;
                }

                all_blocked.extend(client_blocked);
                let all_paths: Vec<String> = docs.iter().map(|d| d.path.clone()).collect();
                let chunks: Vec<&[knowledge::SyncableKbDoc]> = if docs.is_empty() {
                    vec![&[][..]]
                } else {
                    docs.chunks(200).collect()
                };
                let total_chunks = chunks.len();
                for (idx, chunk) in chunks.into_iter().enumerate() {
                    let is_final = idx + 1 == total_chunks;
                    let resp = self
                        .request(
                            &url,
                            &token,
                            "POST",
                            "/api/kb/sync",
                            Some(json!({
                                "project_id": hub_project_id,
                                "env_key": ek,
                                "source_branch": branch_name,
                                "mapping_version": mv,
                                "expected_head": expected_head,
                                "new_head": new_head,
                                "commit_at": commit_at,
                                "force_reset": force_reset,
                                "prune_repo_paths": true,
                                "is_final_batch": is_final,
                                "all_repo_paths": if is_final { Some(&all_paths) } else { None },
                                "entries": chunk,
                            })),
                        )
                        .await?;
                    if let Some(rep) = resp.get("report") {
                        total_created += rep["created"].as_u64().unwrap_or(0) as usize;
                        total_updated += rep["updated"].as_u64().unwrap_or(0) as usize;
                        total_unchanged += rep["unchanged"].as_u64().unwrap_or(0) as usize;
                        total_pruned += rep["pruned"].as_u64().unwrap_or(0) as usize;
                        prune_skipped += rep["prune_skipped"].as_u64().unwrap_or(0) as usize;
                        if let Some(arr) = rep.get("blocked_sensitive").and_then(Value::as_array) {
                            for v in arr {
                                if let Some(s) = v.as_str() {
                                    all_blocked.push(s.to_string());
                                }
                            }
                        }
                    }
                }
                env_results.push(json!({
                    "env_key": ek,
                    "branch_name": branch_name,
                    "head_commit": new_head,
                    "status": "synced",
                }));
            }
        }

        let _ = self
            .pull_space_kb(engine, &space_id, Some(&hub_project_id), target_env_key)
            .await;

        Ok(json!({
            "ok": true,
            "report": {
                "created": total_created,
                "updated": total_updated,
                "unchanged": total_unchanged,
                "pruned": total_pruned,
                "prune_skipped": prune_skipped,
                "blocked_sensitive": all_blocked,
                "envs": env_results,
                "skipped_non_ff": skipped_non_ff,
            }
        }))
    }

    pub fn cancel_feishu_oauth(&self) {
        if let Some(mut prev) = self.pending_oauth.lock().unwrap_or_else(|e| e.into_inner()).take()
            && let Some(tx) = prev.cancel.take()
        {
            let _ = tx.send(());
        }
    }

    /// 为指定团队空间启动本地回环 OAuth 回调监听，并向 Hub 申请一次性 state 与飞书授权 URL。
    pub async fn start_feishu_oauth(
        &self,
        space_id: &str,
        url: &str,
        token: &str,
        port: u16,
        on_done: Option<Arc<dyn Fn(Result<Value, String>) + Send + Sync>>,
    ) -> Result<HubFeishuOAuthStart, String> {
        self.cancel_feishu_oauth();
        let listener = TcpListener::bind(("127.0.0.1", port)).await.map_err(|e| {
            format!("无法监听本地 OAuth 回调端口 {port}：{e}（请关闭占用该端口的程序或稍后重试）")
        })?;
        let actual_port = listener.local_addr().map_err(|e| e.to_string())?.port();
        let redirect_uri = format!("http://127.0.0.1:{actual_port}/feishu/oauth/callback");

        let resp = self
            .request(url, token, "POST", "/api/feishu/oauth/start", Some(json!({ "redirect_uri": redirect_uri })))
            .await?;
        let authorize_url = resp
            .get("authorize_url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "管理员尚未在团队中心配置飞书应用（App ID / App Secret）".to_string())?
            .to_string();
        let state = resp
            .get("state")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "团队中心未返回 OAuth state".to_string())?
            .to_string();
        let expires_at = resp
            .get("expires_at")
            .and_then(Value::as_i64)
            .unwrap_or_else(|| devpulse_core::ids::now_ms() + 180_000);
        let brand = resp
            .get("brand")
            .and_then(Value::as_str)
            .unwrap_or("feishu")
            .to_string();

        let (cancel_tx, mut cancel_rx) = oneshot::channel::<()>();
        *self.pending_oauth.lock().unwrap_or_else(|e| e.into_inner()) = Some(PendingHubOAuth {
            space_id: space_id.to_string(),
            state: state.clone(),
            expires_at,
            cancel: Some(cancel_tx),
        });

        let hub_client = self.clone();
        let expected_state = state.clone();
        let url_owned = url.to_string();
        let token_owned = token.to_string();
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
                        let _ = write_oauth_http_html(&mut stream, 404, "Not Found", "路径不存在").await;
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
                        let friendly = humanize_feishu_oauth_error(&e);
                        let _ = write_oauth_http_html(&mut stream, 400, "飞书授权未完成", &oauth_html_escape(&friendly)).await;
                        if let Some(cb) = &on_done {
                            cb(Err(friendly));
                        }
                        break;
                    }
                    let (Some(code), Some(got_state)) = (code, got_state) else {
                        let _ = write_oauth_http_html(&mut stream, 400, "缺少参数", "缺少 code 或 state 参数").await;
                        continue;
                    };
                    if got_state != expected_state {
                        let _ = write_oauth_http_html(
                            &mut stream,
                            400,
                            "校验失败",
                            "OAuth state 不匹配，请回到 Miaomo 重新发起授权",
                        )
                        .await;
                        if let Some(cb) = &on_done {
                            cb(Err("OAuth state 校验失败".into()));
                        }
                        break;
                    }
                    match hub_client
                        .request(
                            &url_owned,
                            &token_owned,
                            "POST",
                            "/api/feishu/oauth/callback",
                            Some(json!({ "state": got_state, "code": code })),
                        )
                        .await
                    {
                        Ok(res) => {
                            let binding = res.get("binding").cloned().unwrap_or(Value::Null);
                            let name = binding
                                .get("feishu_name")
                                .and_then(Value::as_str)
                                .unwrap_or("成员");
                            let _ = write_oauth_http_html(
                                &mut stream,
                                200,
                                "绑定成功",
                                &format!("已绑定团队飞书身份：{}，现在可以关闭此页面返回 Miaomo。", oauth_html_escape(name)),
                            )
                            .await;
                            if let Some(cb) = &on_done {
                                cb(Ok(binding));
                            }
                        }
                        Err(e) => {
                            let friendly = humanize_feishu_oauth_error(&e);
                            let _ = write_oauth_http_html(&mut stream, 500, "绑定失败", &oauth_html_escape(&friendly)).await;
                            if let Some(cb) = &on_done {
                                cb(Err(friendly));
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
            let mut g = hub_client.pending_oauth.lock().unwrap_or_else(|e| e.into_inner());
            if g.as_ref().is_some_and(|p| p.state == expected_state) {
                *g = None;
            }
        });

        Ok(HubFeishuOAuthStart {
            space_id: space_id.to_string(),
            authorize_url,
            redirect_uri,
            state,
            expires_at,
            brand,
        })
    }

    /// 手动提交完整回调 URL 或授权码完成团队飞书身份绑定（回环回调被拦截时的兜底）。
    pub async fn complete_feishu_oauth_manual(
        &self,
        space_id: &str,
        url: &str,
        token: &str,
        raw_input: &str,
        expected_state: Option<&str>,
    ) -> Result<Value, String> {
        let (code, parsed_state) = extract_oauth_code_and_state(raw_input)?;
        let state = {
            let mut g = self.pending_oauth.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(p) = g.as_ref() {
                if devpulse_core::ids::now_ms() > p.expires_at {
                    if let Some(mut old) = g.take()
                        && let Some(tx) = old.cancel.take()
                    {
                        let _ = tx.send(());
                    }
                    return Err("本次授权会话已过期，请重新点击「飞书扫码 / OAuth 绑定」".into());
                }
                if p.space_id == space_id {
                    let chosen = parsed_state
                        .as_deref()
                        .or(expected_state)
                        .unwrap_or(&p.state);
                    if chosen != p.state {
                        return Err("OAuth state 不匹配，请粘贴本次授权的回调链接".into());
                    }
                    let st = p.state.clone();
                    if let Some(mut old) = g.take()
                        && let Some(tx) = old.cancel.take()
                    {
                        let _ = tx.send(());
                    }
                    Some(st)
                } else {
                    parsed_state.or_else(|| expected_state.map(str::to_string))
                }
            } else {
                parsed_state.or_else(|| expected_state.map(str::to_string))
            }
        }
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "缺少 OAuth state，请先点击「飞书扫码 / OAuth 绑定」发起授权".to_string())?;

        let resp = self
            .request(
                url,
                token,
                "POST",
                "/api/feishu/oauth/callback",
                Some(json!({ "state": state, "code": code })),
            )
            .await?;
        Ok(resp.get("binding").cloned().unwrap_or(Value::Null))
    }
}

pub(crate) fn extract_oauth_code_and_state(raw: &str) -> Result<(String, Option<String>), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请粘贴飞书回调链接或授权码".into());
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
        let code = code.filter(|s| !s.trim().is_empty()).ok_or_else(|| "回调链接中未包含 code 参数".to_string())?;
        return Ok((code, state));
    }
    Ok((trimmed.to_string(), None))
}

/// 将飞书 OAuth 授权失败原因映射为可读中文（明确区分 20029 重定向未配置、应用可用范围仅创建者与网络异常）。
pub fn humanize_feishu_oauth_error(raw: &str) -> String {
    let trimmed = raw.trim();
    let low = trimmed.to_ascii_lowercase();
    if low.contains("20029")
        || low.contains("redirect_uri")
        || low.contains("redirect url")
        || trimmed.contains("重定向")
    {
        return "飞书返回错误 20029（重定向 URL 未配置）：请管理员前往飞书开放平台「安全设置 → 重定向 URL」添加 http://127.0.0.1:17879/feishu/oauth/callback 并保存后重试，或直接使用「绑定口令」免配置完成绑定。".into();
    }
    if low.contains("20003")
        || low.contains("20006")
        || low.contains("20010")
        || low.contains("20013")
        || low.contains("20014")
        || low.contains("20027")
        || low.contains("20028")
        || low.contains("20063")
        || low.contains("99991672")
        || low.contains("99991679")
        || low.contains("access_denied")
        || low.contains("no permission")
        || low.contains("availability")
        || low.contains("visible")
        || trimmed.contains("可用范围")
        || trimmed.contains("仅创建者")
        || trimmed.contains("无权限")
    {
        return "飞书授权被拒（常见原因：应用可用范围仅创建者本人或未发布新版本）：请联系管理员前往飞书开放平台「版本管理与发布」将可用范围扩大到全部成员或指定部门并发布版本后再试。".into();
    }
    if low.contains("timeout")
        || low.contains("timed out")
        || low.contains("dns")
        || low.contains("connect")
        || low.contains("network")
        || low.contains("tls")
        || low.contains("reset")
        || low.contains("502")
        || low.contains("503")
        || low.contains("504")
        || trimmed.contains("网络")
        || trimmed.contains("超时")
    {
        return format!("网络异常导致飞书授权失败（{trimmed}）：请检查本机与飞书或团队中心的网络连接及代理设置后重试。");
    }
    if trimmed.is_empty() {
        "飞书授权未完成，请重试或改用绑定口令。".into()
    } else {
        format!("飞书授权未完成：{trimmed}")
    }
}

fn oauth_html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

async fn write_oauth_http_html(
    stream: &mut tokio::net::TcpStream,
    status: u16,
    title: &str,
    message: &str,
) -> std::io::Result<()> {
    let status_text = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Internal Server Error",
    };
    let body = format!(
        "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><title>{title} - Miaomo</title>\
<style>body{{font-family:-apple-system,BlinkMacSystemFont,sans-serif;background:#f8fafc;color:#0f172a;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0}}main{{background:#fff;border:1px solid #e2e8f0;border-radius:12px;padding:28px 32px;max-width:460px;box-shadow:0 6px 24px rgba(15,23,42,.08)}}h1{{margin:0 0 10px;font-size:18px}}p{{margin:0;color:#475569;line-height:1.6}}</style></head>\
<body><main><h1>{title}</h1><p>{message}</p></main></body></html>"
    );
    let resp = format!(
        "HTTP/1.1 {status} {status_text}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.shutdown().await
}

fn url_encode_q(s: &str) -> String {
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

fn sanitize_mirror_rel(raw: &str) -> Option<PathBuf> {
    let clean = raw.trim().replace('\\', "/").trim_start_matches('/').to_string();
    if clean.is_empty() {
        return None;
    }
    let mut pb = PathBuf::new();
    for seg in clean.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains('\0') {
            return None;
        }
        pb.push(seg);
    }
    Some(pb)
}

fn mirror_base_dir_for_entry(
    data_dir: &Path,
    space_id: &str,
    scope: &str,
    project_id: Option<&str>,
    env_key: &str,
) -> Option<PathBuf> {
    if scope == "team" {
        return Some(kb_team_dir(data_dir, space_id));
    }
    let pid = project_id.map(str::trim).filter(|s| !s.is_empty())?;
    let ek = env_key.trim();
    if ek.is_empty() {
        Some(knowledge::hub_kb_project_shared_dir(data_dir, space_id, pid))
    } else if !ek.contains('/') && !ek.contains('\\') && ek != "." && ek != ".." {
        Some(knowledge::hub_kb_project_env_dir(data_dir, space_id, pid, ek))
    } else {
        None
    }
}

fn collect_missing_blob_hashes(data_dir: &Path, space_id: &str, entries: &[Value]) -> Vec<String> {
    let mut missing = Vec::new();
    let mut seen = HashSet::new();
    for e in entries {
        if !e["deleted_at"].is_null() {
            continue;
        }
        // 已内联正文（兼容旧测试或直接携带 content 的响应）无需再拉 Blob
        if e.get("content").and_then(Value::as_str).is_some() {
            continue;
        }
        let Some(sha) = e.get("content_sha256").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let scope = e["scope"].as_str().unwrap_or("");
        let pid = e["project_id"].as_str();
        let ek = e["env_key"].as_str().unwrap_or("");
        let path_str = e["path"].as_str().unwrap_or("");
        let (Some(base_dir), Some(rel)) = (
            mirror_base_dir_for_entry(data_dir, space_id, scope, pid, ek),
            sanitize_mirror_rel(path_str),
        ) else {
            continue;
        };
        let full = base_dir.join(&rel);
        let local_matches = std::fs::read(&full)
            .ok()
            .is_some_and(|bytes| devpulse_core::sanitize::sha256_hex(&bytes) == sha);
        if !local_matches && seen.insert(sha.to_string()) {
            missing.push(sha.to_string());
        }
    }
    missing
}

#[cfg(test)]
fn write_kb_mirror(
    data_dir: &Path,
    space_id: &str,
    only_project_id: Option<&str>,
    entries: &[Value],
) -> Result<(usize, usize), String> {
    write_kb_mirror_with_blobs(data_dir, space_id, only_project_id, None, entries, &HashMap::new())
}

fn write_kb_mirror_with_blobs(
    data_dir: &Path,
    space_id: &str,
    only_project_id: Option<&str>,
    only_env_key: Option<&str>,
    entries: &[Value],
    blobs: &HashMap<String, String>,
) -> Result<(usize, usize), String> {
    let team_root = kb_team_dir(data_dir, space_id);
    let mut expected_by_dir: HashMap<PathBuf, HashSet<PathBuf>> = HashMap::new();
    expected_by_dir.insert(team_root.clone(), HashSet::new());
    let mut touched_projects: HashSet<String> = HashSet::new();

    if let Some(pid) = only_project_id {
        touched_projects.insert(pid.to_string());
        expected_by_dir.insert(knowledge::hub_kb_project_shared_dir(data_dir, space_id, pid), HashSet::new());
        if let Some(ek) = only_env_key.map(str::trim).filter(|s| !s.is_empty() && *s != "_shared") {
            expected_by_dir.insert(knowledge::hub_kb_project_env_dir(data_dir, space_id, pid, ek), HashSet::new());
        } else if only_env_key.is_none() {
            // 全量拉取该项目时，纳入本地已有的所有 env 目录以便清理已移除的环境快照
            for existing_env in knowledge::list_local_mirror_envs(data_dir, space_id, pid) {
                expected_by_dir.insert(
                    knowledge::hub_kb_project_env_dir(data_dir, space_id, pid, &existing_env),
                    HashSet::new(),
                );
            }
        }
    }

    let mut written = 0usize;
    let mut changed = 0usize;
    for e in entries {
        if !e["deleted_at"].is_null() {
            continue;
        }
        let scope = e["scope"].as_str().unwrap_or("");
        let pid = e["project_id"].as_str();
        let ek = e["env_key"].as_str().unwrap_or("");
        let path_str = e["path"].as_str().unwrap_or("");
        let Some(rel) = sanitize_mirror_rel(path_str) else {
            continue;
        };
        let Some(base_dir) = mirror_base_dir_for_entry(data_dir, space_id, scope, pid, ek) else {
            continue;
        };
        if let Some(p) = pid.filter(|s| !s.is_empty()) {
            touched_projects.insert(p.to_string());
        }
        let full = base_dir.join(&rel);

        let content_opt: Option<&str> = e.get("content").and_then(Value::as_str).or_else(|| {
            e.get("content_sha256")
                .and_then(Value::as_str)
                .and_then(|h| blobs.get(h).map(String::as_str))
        });

        if let Some(content) = content_opt {
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).map_err(|err| format!("创建共享知识库镜像目录失败：{err}"))?;
            }
            let unchanged = std::fs::read_to_string(&full).ok().as_deref() == Some(content);
            if !unchanged {
                std::fs::write(&full, content).map_err(|err| format!("写入共享知识库镜像失败：{err}"))?;
                changed += 1;
            }
            expected_by_dir.entry(base_dir).or_default().insert(full);
            written += 1;
        } else if let Some(sha) = e.get("content_sha256").and_then(Value::as_str)
            && std::fs::read(&full)
                .ok()
                .is_some_and(|bytes| devpulse_core::sanitize::sha256_hex(&bytes) == sha)
        {
            // 本地已有同 SHA 文件，保留并计入白名单避免被清理
            expected_by_dir.entry(base_dir).or_default().insert(full);
            written += 1;
        }
    }

    // 清理本次完整覆盖的目录中的陈旧文件（绝不触碰未请求的其他 env 目录）
    for (dir, keep) in expected_by_dir {
        if dir.is_dir() {
            changed += prune_stale_mirror_files(&dir, &keep);
        }
    }

    // 清理旧版平铺结构遗留在 <proj>/ 根目录下的旧文件（仅保留 `_shared/` 与 `envs/`）
    for pid in touched_projects {
        let pdir = kb_project_dir(data_dir, space_id, &pid);
        if let Ok(rd) = std::fs::read_dir(&pdir) {
            for ent in rd.flatten() {
                let name = ent.file_name();
                let name_str = name.to_string_lossy();
                if name_str == "_shared" || name_str == "envs" {
                    continue;
                }
                let p = ent.path();
                if p.is_dir() {
                    let _ = std::fs::remove_dir_all(&p);
                } else if p.is_file() {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
    }

    Ok((written, changed))
}

fn prune_stale_mirror_files(dir: &Path, keep: &HashSet<PathBuf>) -> usize {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0usize;
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            removed += prune_stale_mirror_files(&p, keep);
            let _ = std::fs::remove_dir(&p);
        } else if p.is_file() && !keep.contains(&p) && std::fs::remove_file(&p).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// 团队项目与共享知识库镜像同步调度器（不上传任何本机个人任务标题或运行状态）。
pub struct HubSyncScheduler {
    engine: Arc<Engine>,
    hub: HubClient,
    dirty: Mutex<HashSet<String>>,
    notify: Notify,
}

const SYNC_DEBOUNCE_MS: u64 = 300;
const SYNC_SAFETY_SECS: u64 = 120;

impl HubSyncScheduler {
    pub fn new(engine: Arc<Engine>, hub: HubClient) -> Arc<Self> {
        Arc::new(Self {
            engine,
            hub,
            dirty: Mutex::new(HashSet::new()),
            notify: Notify::new(),
        })
    }

    /// 触发指定团队空间（或全部空间）刷新项目授权与共享知识库本地镜像。
    pub fn trigger(&self, space_id: Option<&str>) {
        let mut g = self.dirty.lock().unwrap_or_else(|e| e.into_inner());
        match space_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(sid) => {
                g.insert(sid.to_string());
            }
            None => {
                g.insert("*".to_string());
            }
        }
        drop(g);
        self.notify.notify_one();
    }

    pub fn spawn(self: Arc<Self>) {
        tauri::async_runtime::spawn(async move {
            self.run_loop(Duration::from_millis(SYNC_DEBOUNCE_MS), Duration::from_secs(SYNC_SAFETY_SECS))
                .await;
        });
    }

    async fn run_loop(&self, debounce: Duration, safety: Duration) {
        let mut last_sync: HashMap<String, Instant> = HashMap::new();
        self.trigger(None);

        loop {
            let triggered = tokio::select! {
                _ = self.notify.notified() => {
                    tokio::time::sleep(debounce).await;
                    true
                }
                _ = tokio::time::sleep(safety) => false,
            };

            let requested: HashSet<String> = {
                let mut g = self.dirty.lock().unwrap_or_else(|e| e.into_inner());
                std::mem::take(&mut *g)
            };
            let sync_all = !triggered || requested.contains("*") || requested.is_empty();

            let connected_spaces: Vec<String> = {
                let s = self.engine.store().lock().unwrap_or_else(|e| e.into_inner());
                self.hub
                    .list_spaces(&s)
                    .into_iter()
                    .filter(|sp| sp.connected)
                    .map(|sp| sp.space_id)
                    .collect()
            };

            let live_ids: HashSet<String> = connected_spaces.iter().cloned().collect();
            last_sync.retain(|k, _| live_ids.contains(k));

            for space_id in connected_spaces {
                if !sync_all && !requested.contains(&space_id) {
                    continue;
                }
                let _ = self.hub.replay(&self.engine, &space_id).await;
                let _ = self.hub.sync_space_projects(&self.engine, &space_id).await;
                let _ = self.hub.pull_space_kb(&self.engine, &space_id, None, None).await;
                last_sync.insert(space_id, Instant::now());
            }
        }
    }
}

/// 每个团队空间的 SSE 实时流连接状态。
#[derive(Serialize, Clone, Debug)]
pub struct HubStreamStatus {
    pub space_id: String,
    /// `sse` | `polling` | `reconnecting` | `disconnected` | `expired`
    pub mode: String,
    pub connected: bool,
    pub last_seq: i64,
    pub error: Option<String>,
}

/// 增量 SSE 帧解析器（兼容 `\r\n` / `\n`、多行 `data:`、`:` 心跳注释与跨 chunk UTF-8 分片）。
#[derive(Default)]
struct SseFrameParser {
    buf: String,
    event: String,
    id: Option<String>,
    data_lines: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct SseFrame {
    event: String,
    id: Option<String>,
    data: String,
}

impl SseFrameParser {
    fn push_bytes(&mut self, bytes: &[u8]) -> Vec<SseFrame> {
        self.buf.push_str(&String::from_utf8_lossy(bytes));
        let mut out = Vec::new();
        while let Some(pos) = self.buf.find('\n') {
            let line = self.buf[..pos].trim_end_matches('\r').to_string();
            self.buf.drain(..pos + 1);
            if line.is_empty() {
                if !self.event.is_empty() || !self.data_lines.is_empty() {
                    let event = if self.event.is_empty() {
                        "message".to_string()
                    } else {
                        std::mem::take(&mut self.event)
                    };
                    let id = self.id.take();
                    let data = std::mem::take(&mut self.data_lines).join("\n");
                    out.push(SseFrame { event, id, data });
                } else {
                    self.id = None;
                }
                continue;
            }
            if line.starts_with(':') {
                // 心跳注释帧（如 `:ping`）
                continue;
            }
            if let Some(rest) = line.strip_prefix("event:") {
                self.event = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("id:") {
                self.id = Some(rest.trim().to_string());
            } else if let Some(rest) = line.strip_prefix("data:") {
                let d = rest.strip_prefix(' ').unwrap_or(rest);
                self.data_lines.push(d.to_string());
            }
        }
        out
    }
}

/// 多中心 SSE 实时订阅管理器（`HubPool` 实时通道）：
/// - 为每个已连接 Team Space 维护独立 SSE 长连接（`GET /api/stream?after=<seq>`）；
/// - 按 `sync_peers` 持久化游标续传，断网指数退避重连，100% 补漏且零重复；
/// - 极端反代缓冲或旧版 Hub（404）时自动降级 `/api/events` 轮询并定期探测恢复 SSE；
/// - 收到 `feishu_dispatch` / `feishu_approval_decision` 毫秒级唤醒 `HubDispatchBridge`；
/// - 统一转发 `dp-hub-event` 给前端以实时刷新团队任务、胶囊与通讯录。
pub struct HubStreamManager {
    app: AppHandle,
    engine: Arc<Engine>,
    hub: HubClient,
    stream_http: reqwest::Client,
    dispatch_bridge: Arc<HubDispatchBridge>,
    diagnostics: Arc<crate::diagnostics::DiagnosticsRecorder>,
    reconcile: Notify,
    statuses: Mutex<HashMap<String, HubStreamStatus>>,
}

impl HubStreamManager {
    pub fn new(
        app: AppHandle,
        engine: Arc<Engine>,
        hub: HubClient,
        dispatch_bridge: Arc<HubDispatchBridge>,
        diagnostics: Arc<crate::diagnostics::DiagnosticsRecorder>,
    ) -> Arc<Self> {
        let stream_http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(65))
            .build()
            .expect("sse http client");
        Arc::new(Self {
            app,
            engine,
            hub,
            stream_http,
            dispatch_bridge,
            diagnostics,
            reconcile: Notify::new(),
            statuses: Mutex::new(HashMap::new()),
        })
    }

    pub fn reconcile_now(&self) {
        self.reconcile.notify_one();
    }

    pub fn statuses(&self) -> Vec<HubStreamStatus> {
        let g = self.statuses.lock().unwrap_or_else(|e| e.into_inner());
        g.values().cloned().collect()
    }

    fn set_status(&self, status: HubStreamStatus) {
        self.diagnostics.record_hub_stream(&status);
        let payload = json!({
            "kind": "stream_status",
            "space_id": status.space_id,
            "mode": status.mode,
            "connected": status.connected,
            "last_seq": status.last_seq,
            "error": status.error,
        });
        self.statuses
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(status.space_id.clone(), status);
        let _ = self.app.emit("dp-hub-event", payload);
    }

    pub fn spawn(self: Arc<Self>) {
        tauri::async_runtime::spawn(async move {
            let mut workers: HashMap<String, (String, String, watch::Sender<bool>)> = HashMap::new();
            loop {
                let desired: HashMap<String, (String, String, String)> = {
                    let s = self.engine.store().lock().unwrap_or_else(|e| e.into_inner());
                    self.hub
                        .list_spaces(&s)
                        .into_iter()
                        .filter(|sp| sp.connected)
                        .filter_map(|sp| {
                            let (url, token) = self.hub.token_for(&s, &sp.space_id).ok().flatten()?;
                            Some((sp.space_id, (sp.name, url, token)))
                        })
                        .collect()
                };

                // 停止已断开或凭据变更的旧 worker
                let to_stop: Vec<String> = workers
                    .iter()
                    .filter(|(sid, (url, tok, _))| {
                        desired
                            .get(*sid)
                            .is_none_or(|(_, d_url, d_tok)| d_url != url || d_tok != tok)
                    })
                    .map(|(sid, _)| sid.clone())
                    .collect();
                for sid in to_stop {
                    if let Some((_, _, stop_tx)) = workers.remove(&sid) {
                        let _ = stop_tx.send(true);
                    }
                    self.statuses.lock().unwrap_or_else(|e| e.into_inner()).remove(&sid);
                }

                // 启动新上线团队空间的独立 SSE worker
                for (sid, (name, url, token)) in desired {
                    if workers.contains_key(&sid) {
                        continue;
                    }
                    let (stop_tx, stop_rx) = watch::channel(false);
                    workers.insert(sid.clone(), (url.clone(), token.clone(), stop_tx));
                    let mgr = self.clone();
                    tauri::async_runtime::spawn(async move {
                        mgr.run_space_worker(sid, name, url, token, stop_rx).await;
                    });
                }

                tokio::select! {
                    _ = self.reconcile.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(15)) => {}
                }
            }
        });
    }

    async fn run_space_worker(
        self: Arc<Self>,
        space_id: String,
        space_name: String,
        url: String,
        token: String,
        mut stop_rx: watch::Receiver<bool>,
    ) {
        let mut last_seq: i64 = {
            let s = self.engine.store().lock().unwrap_or_else(|e| e.into_inner());
            s.hub_cursor_get(&space_id).ok().flatten().unwrap_or(-1)
        };
        let mut backoff_secs: u64 = 1;
        let mut consecutive_sse_failures: u32 = 0;

        loop {
            if *stop_rx.borrow() {
                break;
            }
            if consecutive_sse_failures >= 3 {
                // 轮询降级模式：极端反代缓冲或旧版 Hub 时每 10 秒拉取 `/api/events`，60 秒后自动重新探测 SSE
                self.set_status(HubStreamStatus {
                    space_id: space_id.clone(),
                    mode: "polling".into(),
                    connected: true,
                    last_seq: last_seq.max(0),
                    error: Some("实时流暂不可用，已自动降级为轮询同步".into()),
                });
                let probe_deadline = Instant::now() + Duration::from_secs(60);
                while Instant::now() < probe_deadline && !*stop_rx.borrow() {
                    match self
                        .hub
                        .request(&url, &token, "GET", &format!("/api/events?after={last_seq}"), None)
                        .await
                    {
                        Ok(r) => {
                            let prev_cursor = last_seq;
                            if let Some(arr) = r.get("events").and_then(Value::as_array) {
                                for ev in arr {
                                    self.handle_persistent_event(&space_id, &space_name, &url, &mut last_seq, ev, prev_cursor >= 0);
                                }
                            }
                            if let Some(next_last) = r.get("last").and_then(Value::as_i64)
                                && next_last > last_seq
                            {
                                last_seq = next_last;
                                self.persist_cursor(&space_id, &url, last_seq);
                            }
                            // 轮询降级模式下无瞬态 SSE 信号（如 capsules.updated），每次成功轮询补发刷新信号确保池与胶囊详情同步收敛
                            let _ = self.app.emit(
                                "dp-hub-event",
                                json!({
                                    "kind": "signal",
                                    "space_id": space_id,
                                    "topic": "capsules.updated",
                                    "project_ids": [],
                                    "actor_id": "",
                                }),
                            );
                            self.dispatch_bridge.wake();
                        }
                        Err(e) if e == EXPIRED => {
                            self.handle_expired(&space_id, &token);
                            return;
                        }
                        Err(_) => {}
                    }
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        _ = tokio::time::sleep(Duration::from_secs(10)) => {}
                    }
                }
                consecutive_sse_failures = 0;
                continue;
            }

            self.set_status(HubStreamStatus {
                space_id: space_id.clone(),
                mode: "reconnecting".into(),
                connected: false,
                last_seq: last_seq.max(0),
                error: None,
            });

            if let Err(error) = self.hub.handshake(&url).await {
                self.set_status(HubStreamStatus {
                    space_id: space_id.clone(), mode: "reconnecting".into(), connected: false,
                    last_seq: last_seq.max(0), error: Some(error),
                });
                tokio::select! {
                    _ = stop_rx.changed() => break,
                    _ = tokio::time::sleep(Duration::from_secs(10)) => continue,
                }
            }
            let stream_url = format!("{url}/api/stream?after={last_seq}");
            let req_fut = self
                .stream_http
                .get(&stream_url)
                .header(protocol::HEADER, protocol::CURRENT)
                .bearer_auth(&token)
                .header("accept", "text/event-stream")
                .send();

            let resp = tokio::select! {
                _ = stop_rx.changed() => break,
                r = req_fut => r,
            };

            let mut resp = match resp {
                Ok(r) if r.status() == reqwest::StatusCode::UNAUTHORIZED => {
                    self.handle_expired(&space_id, &token);
                    return;
                }
                Ok(r) if r.status() == reqwest::StatusCode::NOT_FOUND => {
                    // 旧版 Hub 不支持 /api/stream，直接进入轮询降级
                    consecutive_sse_failures = 3;
                    continue;
                }
                Ok(r) if r.status().is_success() => r,
                Ok(r) => {
                    consecutive_sse_failures += 1;
                    self.set_status(HubStreamStatus {
                        space_id: space_id.clone(),
                        mode: "reconnecting".into(),
                        connected: false,
                        last_seq: last_seq.max(0),
                        error: Some(format!("团队流返回 {}", r.status())),
                    });
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    }
                    backoff_secs = (backoff_secs * 2).min(30);
                    continue;
                }
                Err(e) => {
                    consecutive_sse_failures += 1;
                    self.set_status(HubStreamStatus {
                        space_id: space_id.clone(),
                        mode: "reconnecting".into(),
                        connected: false,
                        last_seq: last_seq.max(0),
                        error: Some(format!("连接中断：{e}")),
                    });
                    tokio::select! {
                        _ = stop_rx.changed() => break,
                        _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
                    }
                    backoff_secs = (backoff_secs * 2).min(30);
                    continue;
                }
            };

            let mut parser = SseFrameParser::default();
            let mut got_ready = false;
            loop {
                let chunk = tokio::select! {
                    _ = stop_rx.changed() => break,
                    c = resp.chunk() => c,
                };
                match chunk {
                    Ok(Some(bytes)) => {
                        for frame in parser.push_bytes(&bytes) {
                            match frame.event.as_str() {
                                "private_bot.pending" => crate::private_bots::SIGNAL.notify_one(),
                                "private_bot.revoked" => {
                                    if let Ok(v) = serde_json::from_str::<Value>(&frame.data)
                                        && let Some(bot_id) = v["bot_id"].as_str().map(str::to_owned)
                                    {
                                        let eng = self.engine.clone();
                                        tauri::async_runtime::spawn(async move {
                                            crate::private_bots::on_remote_revoked(&eng, &bot_id).await;
                                        });
                                    }
                                }
                                "ready" => {
                                    got_ready = true;
                                    backoff_secs = 1;
                                    consecutive_sse_failures = 0;
                                    if let Ok(v) = serde_json::from_str::<Value>(&frame.data)
                                        && let Some(c) = v.get("cursor").and_then(Value::as_i64)
                                    {
                                        last_seq = c;
                                        self.persist_cursor(&space_id, &url, last_seq);
                                    }
                                    self.set_status(HubStreamStatus {
                                        space_id: space_id.clone(),
                                        mode: "sse".into(),
                                        connected: true,
                                        last_seq: last_seq.max(0),
                                        error: None,
                                    });
                                    // 上线/重连后立刻唤醒一次派活桥接器，清理离线积压的飞书派活
                                    self.dispatch_bridge.wake();
                                }
                                "event" => {
                                    if let Ok(v) = serde_json::from_str::<Value>(&frame.data) {
                                        self.handle_persistent_event(&space_id, &space_name, &url, &mut last_seq, &v, true);
                                    }
                                }
                                "signal" => {
                                    if let Ok(v) = serde_json::from_str::<Value>(&frame.data) {
                                        let topic = v.get("topic").and_then(Value::as_str).unwrap_or("").to_string();
                                        let project_ids = v.get("project_ids").cloned().unwrap_or_else(|| json!([]));
                                        let actor_id = v.get("actor_id").and_then(Value::as_str).unwrap_or("").to_string();
                                        if topic == "projects.updated" || topic == "kb.updated" {
                                            let hub = self.hub.clone();
                                            let engine = self.engine.clone();
                                            let app = self.app.clone();
                                            let sid = space_id.clone();
                                            let topic_c = topic.clone();
                                            tauri::async_runtime::spawn(async move {
                                                if topic_c == "projects.updated" {
                                                    let _ = hub.sync_space_projects(&engine, &sid).await;
                                                }
                                                let _ = hub.pull_space_kb(&engine, &sid, None, None).await;
                                                let _ = app.emit(
                                                    "dp-hub-event",
                                                    json!({
                                                        "kind": "signal",
                                                        "space_id": sid,
                                                        "topic": topic_c,
                                                        "project_ids": project_ids,
                                                        "actor_id": actor_id,
                                                    }),
                                                );
                                            });
                                        } else {
                                            let _ = self.app.emit(
                                                "dp-hub-event",
                                                json!({
                                                    "kind": "signal",
                                                    "space_id": space_id,
                                                    "topic": topic,
                                                    "project_ids": project_ids,
                                                    "actor_id": actor_id,
                                                }),
                                            );
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Ok(None) | Err(_) => {
                        if !got_ready {
                            consecutive_sse_failures += 1;
                        }
                        break;
                    }
                }
            }

            if *stop_rx.borrow() {
                break;
            }
            tokio::select! {
                _ = stop_rx.changed() => break,
                _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
            }
            backoff_secs = (backoff_secs * 2).min(30);
        }
    }

    fn persist_cursor(&self, space_id: &str, url: &str, seq: i64) {
        if seq < 0 {
            return;
        }
        let mut s = self.engine.store().lock().unwrap_or_else(|e| e.into_inner());
        let _ = s.hub_cursor_set(space_id, url, seq);
    }

    fn handle_persistent_event(
        &self,
        space_id: &str,
        space_name: &str,
        url: &str,
        last_seq: &mut i64,
        ev: &Value,
        emit_toast: bool,
    ) {
        let Some(seq) = ev.get("seq").and_then(Value::as_i64) else {
            return;
        };
        if seq <= *last_seq {
            return;
        }
        *last_seq = seq;
        self.persist_cursor(space_id, url, seq);

        let kind = ev.get("kind").and_then(Value::as_str).unwrap_or("");
        if matches!(kind, "feishu_dispatch" | "feishu_approval_decision") {
            self.dispatch_bridge.wake();
        }
        if kind == "feishu_need_agent" {
            let ev_title = ev
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("飞书任务需先绑定 Agent")
                .to_string();
            let ev_body = ev
                .get("body")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("本机暂无已就绪的 Agent，请前往「设置 → Agent」启用并登录任意 CLI。")
                .to_string();
            self.engine.emit_public(EngineEvent::AgentSetupRequired {
                source: "feishu_team".into(),
                title: ev_title,
                reason: ev_body,
                capsule_no: None,
                dispatch_id: ev.get("ref_id").and_then(Value::as_str).map(str::to_string),
                installed_unready: Vec::new(),
            });
        }
        if emit_toast {
            let _ = self.app.emit(
                "dp-hub-event",
                json!({
                    "kind": "event",
                    "space_id": space_id,
                    "space_name": space_name,
                    "event": ev,
                }),
            );
            if crate::notify::should_notify_hub_event(kind)
                && let Some(ev_title) = ev.get("title").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
            {
                let ev_body = ev.get("body").and_then(Value::as_str).unwrap_or("");
                let notif_title = if space_name.trim().is_empty() {
                    ev_title.to_string()
                } else {
                    format!("[{space_name}] {ev_title}")
                };
                crate::notify::send_system_notification(&self.app, &notif_title, ev_body, Some(notif_title.clone()));
            }
        }
    }

    fn handle_expired(&self, space_id: &str, expected_token: &str) {
        {
            let mut s = self.engine.store().lock().unwrap_or_else(|e| e.into_inner());
            if self.hub.token_for(&s, space_id).ok().flatten().as_ref().map(|(_, t)| t.as_str()) == Some(expected_token) {
                let _ = self.hub.set_session(&mut s, space_id, None, None, None);
            }
        }
        self.set_status(HubStreamStatus {
            space_id: space_id.to_string(),
            mode: "expired".into(),
            connected: false,
            last_seq: 0,
            error: Some(EXPIRED.into()),
        });
    }
}

#[derive(Clone)]
struct ActiveHubDispatch {
    inflight_key: String,
    dispatch_id: String,
    space_id: String,
    project_name: Option<String>,
    latest_reply: String,
    read_only: bool,
    /// 已向 Hub 报告挂起（护栏暂停）；用户继续后需要报告恢复执行。
    on_hold: bool,
}

/// 把本机回合终态换算为 Hub 回报状态。护栏暂停与异常中断都不是取消，单据必须保留。
fn hub_result_status(turn: &devpulse_core::model::Turn, read_only: bool, summary: &str) -> &'static str {
    match turn.status {
        TurnStatus::Completed if read_only && devpulse_feishu::analysis_needs_more_info(summary) => "needs_info",
        TurnStatus::Completed if read_only => "analysis_ready",
        TurnStatus::Completed => "completed",
        TurnStatus::Interrupted => match turn.failure_kind.as_deref() {
            Some(k) if k.starts_with("guardrail_") => "paused",
            Some("agent_crashed") => "suspended",
            _ => "cancelled",
        },
        _ => "failed",
    }
}

#[derive(Clone)]
struct AwaitingHubConfirm {
    inflight_key: String,
    dispatch_id: String,
    space_id: String,
    project_name: Option<String>,
}

impl From<ActiveHubDispatch> for AwaitingHubConfirm {
    fn from(a: ActiveHubDispatch) -> Self {
        Self { inflight_key: a.inflight_key, dispatch_id: a.dispatch_id, space_id: a.space_id, project_name: a.project_name }
    }
}

/// 团队版飞书派活本地桥接器（支持多团队同时在线，严格按空间与项目隔离）：
/// - 独立轮询每个已连接 Team Space 的 `GET /api/feishu/dispatches/pending`；
/// - 仅在该团队空间的项目列表内解析目标项目，绝不跨团队路由；
/// - 监听 `EngineEvent` 把审批请求与执行结果摘要回传给对应团队的 Hub。
pub struct HubDispatchBridge {
    engine: Arc<Engine>,
    hub: HubClient,
    wake: Notify,
    active: Mutex<HashMap<String, ActiveHubDispatch>>,
    awaiting_confirm: Mutex<HashMap<String, AwaitingHubConfirm>>,
    inflight_dispatches: Mutex<HashSet<String>>,
    applied_approvals: Mutex<HashSet<String>>,
    /// 记录尚在 `create_task` 启动期就被飞书取消的派活 ID，任务建好后立即中止并收尾。
    pending_cancels: Mutex<HashSet<String>>,
    /// 同一时刻只有一个补发流程，保证回报按写入顺序送达。
    flushing: tokio::sync::Mutex<()>,
}

impl HubDispatchBridge {
    pub fn new(engine: Arc<Engine>, hub: HubClient) -> Arc<Self> {
        let bridge = Arc::new(Self {
            engine,
            hub,
            wake: Notify::new(),
            active: Mutex::new(HashMap::new()),
            awaiting_confirm: Mutex::new(HashMap::new()),
            inflight_dispatches: Mutex::new(HashSet::new()),
            applied_approvals: Mutex::new(HashSet::new()),
            pending_cancels: Mutex::new(HashSet::new()),
            flushing: tokio::sync::Mutex::new(()),
        });
        bridge.restore();
        bridge
    }

    /// 桌面端点击「开始执行」确认只读分析方案时，重新挂载飞书回写上下文以便执行完成/停止后同步卡片。
    pub fn mark_task_confirmed_from_desktop(&self, task_id: &str) {
        let awaiting = self
            .awaiting_confirm
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(task_id);
        if let Some(a) = awaiting {
            let entry = ActiveHubDispatch {
                inflight_key: a.inflight_key,
                dispatch_id: a.dispatch_id,
                space_id: a.space_id,
                project_name: a.project_name,
                latest_reply: String::new(),
                read_only: false,
                on_hold: false,
            };
            self.save_link(&Self::link_of(task_id, &entry, "active"));
            self.active.lock().unwrap_or_else(|e| e.into_inner()).insert(task_id.to_string(), entry);
        } else if let Some(a) = self.active.lock().unwrap_or_else(|e| e.into_inner()).get_mut(task_id) {
            // 只读分析被护栏暂停后直接确认执行：沿用原派活，完成时按执行结果回报
            a.read_only = false;
        }
    }

    /// 桌面端在运行中、准备期或只读分析待确认阶段手动停止/删除任务时，同步上报 Hub 更新飞书卡片、胶囊与多维表状态。
    pub fn mark_task_stopped_from_desktop(self: &Arc<Self>, task_id: &str) {
        let from_awaiting = self
            .awaiting_confirm
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(task_id);
        let from_active = self
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(task_id);
        let target = if let Some(a) = from_active {
            self.inflight_dispatches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&a.inflight_key);
            Some((a.dispatch_id, a.space_id, a.project_name))
        } else {
            from_awaiting.map(|a| {
                self.inflight_dispatches
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&a.inflight_key);
                (a.dispatch_id, a.space_id, a.project_name)
            })
        };
        let Some((dispatch_id, space_id, project_name)) = target else {
            return;
        };
        let task_title = self
            .engine
            .store()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_task(task_id)
            .map(|t| t.title)
            .ok();
        let body = json!({
            "status": "cancelled",
            "task_id": task_id,
            "task_title": task_title,
            "project_name": project_name,
            "summary": "已在 Miaomo 桌面端手动停止该任务。",
        });
        self.report(&space_id, &dispatch_id, "result", body, true);
    }

    /// 挂起的派活重新开始执行时告知 Hub，让飞书卡片从「已暂停」恢复。
    fn report_resumed(self: &Arc<Self>, task_id: &str) {
        let target = {
            let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
            let Some(a) = active.get_mut(task_id).filter(|a| a.on_hold) else { return };
            a.on_hold = false;
            a.clone()
        };
        self.save_link(&Self::link_of(task_id, &target, "active"));
        self.report(&target.space_id, &target.dispatch_id, "result", json!({"status":"running","task_id":task_id}), false);
    }

    /// 由 SSE 流收到 `feishu_dispatch` / `feishu_approval_decision` 时毫秒级唤醒领取。
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    pub fn on_engine_event(self: &Arc<Self>, event: &EngineEvent) {
        match event {
            EngineEvent::ItemAppended { task_id, item } => {
                if item.kind == ItemKind::AgentMessage {
                    if let Some(text) = item.payload.get("text").and_then(Value::as_str)
                        && !text.trim().is_empty()
                    {
                        let mut g = self.active.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(a) = g.get_mut(task_id) {
                            a.latest_reply = text.to_string();
                        }
                    }
                } else if item.kind == ItemKind::ApprovalRequest {
                    let approval_id = item
                        .payload
                        .get("approvalId")
                        .or_else(|| item.payload.get("approval_id"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if approval_id.is_empty() {
                        return;
                    }
                    let target = {
                        let g = self.active.lock().unwrap_or_else(|e| e.into_inner());
                        g.get(task_id)
                            .map(|a| (a.dispatch_id.clone(), a.space_id.clone()))
                    };
                    let Some((dispatch_id, space_id)) = target else {
                        return;
                    };
                    let auth = {
                        let s = self.engine.store().lock().unwrap_or_else(|e| e.into_inner());
                        self.hub.token_for(&s, &space_id).ok().flatten()
                    };
                    let Some((url, token)) = auth else {
                        return;
                    };
                    let task_title = self
                        .engine
                        .store()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_task(task_id)
                        .map(|t| t.title)
                        .ok();
                    let action_desc = describe_hub_approval(&item.payload);
                    let hub = self.hub.clone();
                    tokio::spawn(async move {
                        let _ = hub
                            .request(
                                &url,
                                &token,
                                "POST",
                                &format!("/api/feishu/dispatches/{dispatch_id}/approval"),
                                Some(json!({
                                    "approval_id": approval_id,
                                    "task_title": task_title,
                                    "action_desc": action_desc,
                                })),
                            )
                            .await;
                    });
                }
            }
            EngineEvent::TurnUpdated { task_id, turn } => {
                if !matches!(
                    turn.status,
                    TurnStatus::Completed | TurnStatus::Failed | TurnStatus::Interrupted
                ) {
                    self.report_resumed(task_id);
                    return;
                }
                let paused = hub_result_status(turn, false, "") == "paused";
                let entry = {
                    let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
                    match active.get_mut(task_id) {
                        // 护栏暂停：保留派活关联，用户继续后的结果仍要回写
                        Some(a) if paused => {
                            a.on_hold = true;
                            Some(ActiveHubDispatch { latest_reply: std::mem::take(&mut a.latest_reply), ..a.clone() })
                        }
                        _ => active.remove(task_id),
                    }
                };
                let Some(entry) = entry else {
                    return;
                };
                if !paused {
                    self.inflight_dispatches
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&entry.inflight_key);
                }

                let detail = self.engine.store().lock().unwrap_or_else(|e| e.into_inner()).task_detail(task_id).ok();
                let summary = dispatch_queue::turn_summary(detail.as_ref(), turn, &entry.latest_reply);
                let st = hub_result_status(turn, entry.read_only, &summary);
                let body = dispatch_queue::result_body(st, task_id, detail.as_ref(), entry.project_name.as_deref(), &summary);
                let awaiting = turn.status == TurnStatus::Completed && entry.read_only;
                if awaiting {
                    self.save_link(&Self::link_of(task_id, &entry, "awaiting"));
                    self.awaiting_confirm
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(task_id.clone(), entry.clone().into());
                } else {
                    self.awaiting_confirm.lock().unwrap_or_else(|e| e.into_inner()).remove(task_id);
                    if paused {
                        self.save_link(&Self::link_of(task_id, &entry, "paused"));
                    }
                }
                self.report(&entry.space_id, &entry.dispatch_id, "result", body, !paused && !awaiting);
            }
            EngineEvent::TaskProgress { task_id, stage, .. } if stage == "stopping" => {
                // 终止指令发出后先同步「终止中」；保持跟踪，直到子进程回收或超时结算后再报终态
                let target = {
                    let g = self.active.lock().unwrap_or_else(|e| e.into_inner());
                    g.get(task_id).map(|a| (a.space_id.clone(), a.dispatch_id.clone(), a.project_name.clone()))
                };
                if let Some((space_id, dispatch_id, project)) = target {
                    let detail = self.db().task_detail(task_id).ok();
                    let body = dispatch_queue::result_body(
                        "stopping",
                        task_id,
                        detail.as_ref(),
                        project.as_deref(),
                        "正在终止并回收子进程…",
                    );
                    self.report(&space_id, &dispatch_id, "result", body, false);
                }
            }
            EngineEvent::TaskUpdated { task } if task.status == TaskStatus::Stopped => {
                // 准备期（尚无 Turn）就被停止时无 TurnUpdated，兜底同步取消状态回 Hub
                let entry = self
                    .active
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&task.id);
                if let Some(entry) = entry {
                    self.inflight_dispatches
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&entry.inflight_key);
                    self.awaiting_confirm
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&task.id);
                    let body = json!({
                        "status": "cancelled",
                        "task_id": task.id,
                        "task_title": task.title,
                        "project_name": entry.project_name,
                        "summary": "任务已停止。",
                    });
                    self.report(&entry.space_id, &entry.dispatch_id, "result", body, true);
                }
            }
            _ => {}
        }
    }

    pub fn spawn_poll(self: Arc<Self>) {
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            loop {
                self.poll_all_spaces().await;
                // 由 SSE 实时唤醒，60 秒仅作极低频安全兜底（干掉原 5 秒高频空转轮询）
                tokio::select! {
                    _ = self.wake.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {}
                }
            }
        });
    }

    async fn poll_all_spaces(self: &Arc<Self>) {
        let targets: Vec<(String, String, String, String)> = {
            let s = self.engine.store().lock().unwrap_or_else(|e| e.into_inner());
            let device_id = s.device_id().to_string();
            self.hub
                .list_spaces(&s)
                .into_iter()
                .filter(|sp| sp.connected)
                .filter_map(|sp| {
                    let (url, token) = self.hub.token_for(&s, &sp.space_id).ok().flatten()?;
                    Some((sp.space_id, url, token, device_id.clone()))
                })
                .collect()
        };
        // 先补发积压回报，再领取新派活，避免 Hub 用旧状态判断
        self.flush_reports().await;
        for (space_id, url, token, device_id) in targets {
            self.poll_space(&space_id, &url, &token, &device_id).await;
            self.heartbeat(&space_id, &url, &token, &device_id).await;
        }
    }

    async fn poll_space(self: &Arc<Self>, space_id: &str, url: &str, token: &str, device_id: &str) {
        let ready_opt = match self.engine.has_ready_agent_fast() {
            Some(v) => Some(v),
            None => Some(!self.engine.inspect_agent_readiness(None, false).await.ready_agents.is_empty()),
        };
        let ready_q = match ready_opt {
            Some(true) => "&agent_ready=1",
            Some(false) => "&agent_ready=0",
            None => "",
        };
        let Ok(resp) = self
            .hub
            .request(url, token, "GET", &format!("/api/feishu/dispatches/pending?device={device_id}{ready_q}"), None)
            .await
        else {
            return;
        };

        // 1. 先消费飞书卡片上已决定的审批按钮
        if let Some(arr) = resp.get("decided_approvals").and_then(Value::as_array) {
            for item in arr {
                let (Some(did), Some(aid), Some(dec)) = (
                    item.get("dispatch_id").and_then(Value::as_str),
                    item.get("approval_id").and_then(Value::as_str),
                    item.get("decision").and_then(Value::as_str),
                ) else {
                    continue;
                };
                // 成员的另一台电脑也会收到（旧版 Hub 不区分设备），只处理本机领取的派活
                if !self.db().hub_dispatch_known(did).unwrap_or(false) {
                    continue;
                }
                let app_key = format!("{space_id}:{aid}");
                let applied = self.applied_approvals.lock().unwrap_or_else(|e| e.into_inner()).contains(&app_key);
                let outcome = if applied {
                    "applied" // 上次已生效，只是确认没送达
                } else {
                    match self.engine.respond_approval(aid, dec).await {
                        Ok(()) => {
                            self.applied_approvals.lock().unwrap_or_else(|e| e.into_inner()).insert(app_key.clone());
                            "applied"
                        }
                        Err(e) if self.engine.approval_pending(aid) => {
                            devpulse_runner::oplog::warn("dispatch", &format!("飞书审批暂未送达 Agent，稍后重试 approval={aid}: {e}"));
                            continue;
                        }
                        Err(_) => "expired",
                    }
                };
                let acked = self
                    .hub
                    .request(
                        url,
                        token,
                        "DELETE",
                        &format!("/api/feishu/dispatches/{did}/approvals/{aid}?outcome={outcome}"),
                        None,
                    )
                    .await;
                if acked.is_ok() {
                    self.applied_approvals.lock().unwrap_or_else(|e| e.into_inner()).remove(&app_key);
                }
            }
        }

        // 1.5 消费飞书分析卡片上的取消动作，将本机任务状态同步为「已停止」
        if let Some(arr) = resp.get("decided_actions").and_then(Value::as_array) {
            for item in arr {
                let Some(did) = item.get("dispatch_id").and_then(Value::as_str) else {
                    continue;
                };
                let resolved_tid = item
                    .get("task_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        let g = self.awaiting_confirm.lock().unwrap_or_else(|e| e.into_inner());
                        g.iter()
                            .find(|(_, v)| v.dispatch_id == did)
                            .map(|(tid, _)| tid.clone())
                    })
                    .or_else(|| {
                        let g = self.active.lock().unwrap_or_else(|e| e.into_inner());
                        g.iter()
                            .find(|(_, v)| v.dispatch_id == did)
                            .map(|(tid, _)| tid.clone())
                    });

                let mut ack_ready = true;
                if let Some(tid) = resolved_tid {
                    if let Some(active_entry) = self.active.lock().unwrap_or_else(|e| e.into_inner()).remove(&tid) {
                        self.inflight_dispatches
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&active_entry.inflight_key);
                    }
                    self.awaiting_confirm.lock().unwrap_or_else(|e| e.into_inner()).remove(&tid);
                    self.drop_link(did);
                    let finished = !self.engine.has_live_turn(&tid)
                        && self.db().get_task(&tid).is_ok_and(|t| t.status == TaskStatus::Done);
                    if finished {
                        // 取消晚于完成到达：任务已有结果，保持「已完成」，只确认收到
                    } else if let Err(e) = self.engine.interrupt(&tid).await {
                        devpulse_runner::oplog::warn("dispatch", &format!("飞书取消动作 interrupt 失败 task={tid}: {e}"));
                        ack_ready = false;
                    } else {
                        // 交由 Engine::interrupt 驱动「终止中 -> 原子结算已停止」，不再直接覆写 tasks.status 引发状态分裂
                        let (task_title, notice_item) = {
                            let mut s = self.engine.store().lock().unwrap_or_else(|e| e.into_inner());
                            let detail = s.task_detail(&tid).ok();
                            let title = detail.as_ref().map(|d| d.task.title.clone());
                            let item = detail.and_then(|d| {
                                let turn = d.turns.last()?;
                                s.append_item(
                                    &turn.id,
                                    ItemKind::Notice,
                                    Some(&format!("feishu_cancel:{did}")),
                                    &json!({
                                        "type": "feishu_cancelled",
                                        "text": "已在飞书卡片点击「停止 / 取消」，任务已同步停止。",
                                    }),
                                )
                                .ok()
                                .flatten()
                            });
                            (title, item)
                        };
                        if let Some(item) = notice_item {
                            self.engine.emit_public(EngineEvent::ItemAppended {
                                task_id: tid.clone(),
                                item,
                            });
                        }
                        if let Some(title) = task_title {
                            self.engine.emit_public(EngineEvent::notify(
                                tid,
                                "飞书卡片已停止任务",
                                title,
                                "info",
                            ));
                        }
                    }
                } else {
                    // 若该派活正在后台异步 create_task 启动中，登记待取消标记以便建好任务后立刻中止
                    let inflight_key = format!("{space_id}:{did}");
                    if self
                        .inflight_dispatches
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .contains(&inflight_key)
                    {
                        self.pending_cancels
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(did.to_string());
                    }
                }
                if ack_ready {
                    let _ = self
                        .hub
                        .request(url, token, "DELETE", &format!("/api/feishu/dispatches/{did}/actions/ack"), None)
                        .await;
                }
            }
        }

        // 2. 领取待执行的团队飞书派活任务（严格限定在当前 space_id 项目内解析）
        let Some(dispatches) = resp.get("dispatches").and_then(Value::as_array) else {
            return;
        };
        for item in dispatches {
            let Some(did) = item.get("id").and_then(Value::as_str).map(str::to_string) else {
                continue;
            };
            let inflight_key = format!("{space_id}:{did}");
            if !self
                .inflight_dispatches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(inflight_key.clone())
            {
                continue;
            }
            // 本机已承接、或结果还没送达的派活不能再领一次
            let known = self
                .engine
                .store()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .hub_dispatch_known(&did)
                .unwrap_or(true);
            if known {
                self.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&inflight_key);
                continue;
            }
            let mut link = HubDispatchLink {
                dispatch_id: did.clone(),
                space_id: space_id.to_string(),
                task_id: None,
                project_name: None,
                phase: "claiming".into(),
                read_only: true,
                created_at: devpulse_core::ids::now_ms(),
            };
            let prompt = item.get("prompt").and_then(Value::as_str).unwrap_or("").to_string();
            let mode = item.get("mode").and_then(Value::as_str).unwrap_or("analysis");
            let read_only = mode != "execute";
            let hub_project_id = item.get("project_id").and_then(Value::as_str).map(str::to_string);
            let project_hint = item.get("project_hint").and_then(Value::as_str).map(str::to_string);
            let parent_task_id = item.get("parent_task_id").and_then(Value::as_str).map(str::to_string);
            let force_new = item.get("force_new").and_then(Value::as_bool).unwrap_or(false);
            let sender_name = item
                .get("reporter_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| item.get("sender_name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
                .unwrap_or("飞书成员")
                .to_string();
            let reporter_bound = item.get("reporter_bound").and_then(Value::as_bool).unwrap_or(true);
            let source_sender = if !reporter_bound && !sender_name.contains("未绑定") && !matches!(sender_name.as_str(), "飞书成员" | "飞书提单人") {
                format!("{sender_name}（飞书未绑定）")
            } else {
                sender_name.clone()
            };
            let chat_type = item.get("chat_type").and_then(Value::as_str).unwrap_or("dm").to_string();
            let chat_name = item
                .get("chat_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let prefix = if chat_type == "group" {
                format!("[团队飞书群「{}」· 来自 {source_sender}]", chat_name.as_deref().unwrap_or("飞书群"))
            } else {
                format!("[团队飞书单聊 · 来自 {source_sender}]")
            };
            let full_prompt = format!("{prefix}\n{prompt}");
            let title_preview = make_hub_task_title(&prompt);

            let (space_projects, default_pid) = {
                let s = self.engine.store().lock().unwrap_or_else(|e| e.into_inner());
                let ps = s.list_projects_in_space(space_id).unwrap_or_default();
                let dp = s.meta_get("feishu_bot_default_project_id").ok().flatten();
                (ps, dp)
            };

            let resolved_proj = if let Some(ref hpid) = hub_project_id {
                match space_projects
                    .iter()
                    .find(|p| p.project.hub_project_id.as_deref() == Some(hpid.as_str()))
                    .cloned()
                {
                    Some(p) => Ok(Some(p)),
                    None => Err("本机尚未同步该项目，请刷新团队项目后重试".into()),
                }
            } else {
                resolve_project(&space_projects, project_hint.as_deref(), default_pid.as_deref())
            };

            let resolved_proj = match resolved_proj {
                Ok(p) => p,
                Err(err_msg) => {
                    let err_msg: String = err_msg;
                    self.save_link(&link);
                    let claim = self
                        .hub
                        .request(
                            url,
                            token,
                            "POST",
                            &format!("/api/feishu/dispatches/{did}/claim"),
                            Some(json!({ "device": device_id, "task_title": title_preview, "heartbeat": true })),
                        )
                        .await;
                    if let Err(e) = claim {
                        dispatch_queue::trace(&did, None, "claim_failed", Some(&e.to_string()));
                        self.drop_link(&did);
                        self.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&inflight_key);
                        continue;
                    }
                    let body = json!({ "status": "failed", "task_title": title_preview, "summary": err_msg });
                    self.report(space_id, &did, "result", body, true);
                    self.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&inflight_key);
                    continue;
                }
            };

            let proj_name = resolved_proj.as_ref().map(|p| p.project.name.clone());
            link.project_name = proj_name.clone();
            link.read_only = read_only;
            self.save_link(&link);
            let claim_res = self
                .hub
                .request(
                    url,
                    token,
                    "POST",
                    &format!("/api/feishu/dispatches/{did}/claim"),
                    Some(json!({
                        "device": device_id,
                        "task_title": title_preview,
                        "project_name": proj_name,
                        "heartbeat": true,
                    })),
                )
                .await;
            if let Err(e) = claim_res {
                dispatch_queue::trace(&did, None, "claim_failed", Some(&e.to_string()));
                // 领取可能已生效而响应丢失：移除占位，下次轮询由 Hub 重新给出同一派活
                self.drop_link(&did);
                self.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&inflight_key);
                continue;
            }

            dispatch_queue::trace(&did, None, "claimed", None);
            link.phase = "starting".into();
            self.save_link(&link);

            let can_reuse = !force_new
                && parent_task_id.as_deref().is_some_and(|tid| {
                    self.engine
                        .store()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_task(tid)
                        .is_ok_and(|t| t.archived_at.is_none() && t.space_id == space_id)
                });

            // 异步执行派活与建任务，绝不阻塞 HubDispatchBridge 轮询主循环消费取消/审批指令
            let bridge = self.clone();
            let space_owned = space_id.to_string();
            tokio::spawn(async move {
                let preferred_agent = if can_reuse {
                    parent_task_id.as_deref().and_then(|tid| {
                        bridge
                            .engine
                            .store()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .current_session(tid)
                            .ok()
                            .map(|s| s.engine)
                    })
                } else {
                    None
                };
                let readiness = bridge
                    .engine
                    .inspect_agent_readiness(preferred_agent.as_deref(), false)
                    .await;
                let chosen_agent = if readiness.selected_ready {
                    readiness.selected_agent.clone()
                } else {
                    readiness.recommended_agent.clone()
                };
                let Some(chosen_agent) = chosen_agent else {
                    bridge.pending_cancels.lock().unwrap_or_else(|e| e.into_inner()).remove(&did);
                    bridge.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&inflight_key);
                    let body = json!({
                        "status": "need_agent",
                        "task_title": title_preview,
                        "project_name": proj_name,
                        "summary": readiness.summary,
                    });
                    bridge.report(&space_owned, &did, "result", body, true);
                    bridge.engine.emit_public(EngineEvent::AgentSetupRequired {
                        source: "feishu_team".into(),
                        title: title_preview,
                        reason: readiness.summary,
                        capsule_no: None,
                        dispatch_id: Some(did),
                        installed_unready: readiness.installed_unready.into_iter().map(|a| a.name).collect(),
                    });
                    return;
                };

                if can_reuse && let Some(tid) = parent_task_id {
                    bridge.awaiting_confirm.lock().unwrap_or_else(|e| e.into_inner()).remove(&tid);
                    bridge.active.lock().unwrap_or_else(|e| e.into_inner()).insert(
                        tid.clone(),
                        ActiveHubDispatch {
                            inflight_key: inflight_key.clone(),
                            dispatch_id: did.clone(),
                            space_id: space_owned.clone(),
                            project_name: proj_name.clone(),
                            latest_reply: String::new(),
                            read_only,
                            on_hold: false,
                        },
                    );
                    bridge.save_link(&HubDispatchLink { task_id: Some(tid.clone()), phase: "active".into(), ..link });
                    bridge.report(&space_owned, &did, "bind-task", json!({ "task_id": tid, "task_title": title_preview }), false);
                    if bridge.pending_cancels.lock().unwrap_or_else(|e| e.into_inner()).remove(&did) {
                        bridge.active.lock().unwrap_or_else(|e| e.into_inner()).remove(&tid);
                        bridge.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&inflight_key);
                        bridge.drop_link(&did);
                        let _ = bridge.engine.interrupt(&tid).await;
                        return;
                    }
                    if let Err(e) = bridge
                        .engine
                        .dispatch(
                            &tid,
                            DispatchInput {
                                text: full_prompt,
                                intent: Some("auto".into()),
                                agent: Some(chosen_agent),
                                read_only,
                                ..Default::default()
                            },
                        )
                        .await
                    {
                        bridge.active.lock().unwrap_or_else(|e| e.into_inner()).remove(&tid);
                        bridge.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&inflight_key);
                        let body = json!({ "status": "failed", "task_id": tid, "task_title": title_preview, "summary": format!("续接任务失败：{e}") });
                        bridge.report(&space_owned, &did, "result", body, true);
                    }
                    return;
                }

                let new_task = NewTask {
                    title: Some(title_preview.clone()),
                    project_id: resolved_proj.as_ref().map(|p| p.project.id.clone()),
                    space_id: Some(space_owned.clone()),
                    scratch: resolved_proj.is_none(),
                    in_place: resolved_proj
                        .as_ref()
                        .and_then(|p| p.default_workspace_mode)
                        == Some(devpulse_core::model::WorkspaceMode::InPlace),
                    base_ref: None,
                    source: Some(devpulse_core::model::TaskSource::feishu(
                        Some(source_sender.as_str()),
                        chat_name.as_deref(),
                    )),
                    engine: Some(chosen_agent.clone()),
                };
                match bridge
                    .engine
                    .create_task(
                        new_task,
                        DispatchInput {
                            text: full_prompt,
                            agent: Some(chosen_agent),
                            read_only,
                            ..Default::default()
                        },
                    )
                    .await
                {
                    Ok(detail) => {
                        let tid = detail.task.id.clone();
                        if bridge.pending_cancels.lock().unwrap_or_else(|e| e.into_inner()).remove(&did) {
                            bridge.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&inflight_key);
                            let _ = bridge.engine.interrupt(&tid).await;
                            let body = json!({ "task_id": tid, "task_title": detail.task.title });
                            bridge.report(&space_owned, &did, "bind-task", body, true);
                            return;
                        }
                        bridge.save_link(&HubDispatchLink { task_id: Some(tid.clone()), phase: "active".into(), ..link });
                        // 先同步登记 active，避免快速完成或并发取消错过跟踪，再异步回绑 task_id 到 Hub
                        bridge.active.lock().unwrap_or_else(|e| e.into_inner()).insert(
                            tid.clone(),
                            ActiveHubDispatch {
                                inflight_key,
                                dispatch_id: did.clone(),
                                space_id: space_owned.clone(),
                                project_name: proj_name,
                                latest_reply: String::new(),
                                read_only,
                                on_hold: false,
                            },
                        );
                        let body = json!({ "task_id": tid, "task_title": detail.task.title });
                        bridge.report(&space_owned, &did, "bind-task", body, false);
                    }
                    Err(e) => {
                        bridge.pending_cancels.lock().unwrap_or_else(|e| e.into_inner()).remove(&did);
                        bridge.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&inflight_key);
                        let body = json!({ "status": "failed", "task_title": title_preview, "summary": format!("创建任务失败：{e}") });
                        bridge.report(&space_owned, &did, "result", body, true);
                    }
                }
            });
        }
    }
}

fn make_hub_task_title(prompt: &str) -> String {
    let clean = devpulse_feishu::clean_feishu_title(prompt, 48);
    if clean.is_empty() {
        "飞书派活任务".into()
    } else {
        clean
    }
}

fn describe_hub_approval(payload: &Value) -> String {
    let method = payload.get("method").and_then(Value::as_str).unwrap_or("");
    let params = payload.get("params").unwrap_or(payload);
    if method.contains("commandExecution") {
        let cmd = params.get("command").and_then(Value::as_str).unwrap_or("执行命令");
        format!("请求执行命令：\n```sh\n{cmd}\n```")
    } else if method.contains("fileChange") {
        let reason = params.get("reason").and_then(Value::as_str).unwrap_or("修改工作区文件");
        format!("请求修改文件：{reason}")
    } else {
        let summary = params
            .get("title")
            .or_else(|| params.get("reason"))
            .and_then(Value::as_str)
            .unwrap_or("请求执行敏感操作");
        format!("请求额外权限：{summary}")
    }
}

#[cfg(test)]
const HEALTH: &str = r#"{"service":"devpulse-hub","protocol_min":1,"protocol_max":1}"#;

#[tokio::test]
async fn old_hub_never_confirms_unsupported_policy_or_dispatch() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let hub = HubClient::new(Arc::new(SecretVault::new(&std::env::temp_dir())));
    for (path, body, response) in [
        ("/api/team", json!({"require_commit_hook":true}), "422 Unprocessable Entity"),
        ("/api/projects/p", json!({"drift_policy":"block"}), "200 OK"),
        ("/api/projects/p/requirements/dispatch", json!({}), "404 Not Found"),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        hub.checked.lock().unwrap().insert(url.clone(), Instant::now());
        let server = async {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0; 4096];
            sock.read(&mut buf).await.unwrap();
            let reply = format!("HTTP/1.1 {response}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
            sock.write_all(reply.as_bytes()).await.unwrap();
        };
        let method = if path.ends_with("dispatch") { "POST" } else { "PUT" };
        let (result, _) = tokio::join!(hub.request(&url, "test", method, path, Some(body)), server);
        assert!(result.unwrap_err().contains("升级"));
    }
}

#[test]
fn failed_import_keeps_plaintext_for_retry_and_never_falls_back_on_login() {
    let dir = std::env::temp_dir().join(devpulse_core::ids::new_id());
    let hub = HubClient::new(Arc::new(SecretVault::new(&dir)));
    let mut s = Store::open_in_memory().unwrap();
    let id = s.upsert_team_space("https://one", None, "one").unwrap().id;
    s.meta_set("hub_url", Some("https://one")).unwrap();
    s.meta_set("hub_token", Some("legacy")).unwrap();
    hub.credentials.fail_next(&id);
    assert!(!hub.migrate(&mut s).unwrap_err().contains("private"));
    assert_eq!(s.meta_get("hub_token").unwrap().as_deref(), Some("legacy"));
    assert!(hub.token_for(&s, &id).unwrap().is_none());
    hub.migrate(&mut s).unwrap();
    assert!(s.meta_get("hub_token").unwrap().is_none());
    hub.credentials.fail_next(&id);
    assert!(hub.set_session(&mut s, &id, Some("https://one"), Some("new"), None).is_err());
    assert_eq!(hub.token_for(&s, &id).unwrap().unwrap().1, "legacy");
    // Interrupted cleanup must not resurrect a logged-out session.
    s.meta_set("hub_url", Some("https://one")).unwrap();
    s.meta_set("hub_token", Some("legacy")).unwrap();
    hub.credentials.fail_next(&id);
    assert!(hub.migrate(&mut s).is_err());
    hub.set_session(&mut s, &id, None, None, None).unwrap();
    hub.migrate(&mut s).unwrap();
    assert!(hub.token_for(&s, &id).unwrap().is_none());
    assert!(!dir.exists());
}

#[test]
fn encrypted_sessions_migrate_once_without_touching_feishu_or_new_logins() {
    let dir = std::env::temp_dir().join(devpulse_core::ids::new_id());
    let hub = HubClient::new(Arc::new(SecretVault::new(&dir)));
    let mut s = Store::open_in_memory().unwrap();
    let id = s.upsert_team_space("https://one", None, "one").unwrap().id;
    let seed = || hub.vault.update(|v| {
        v.app_secret = Some("keep".into());
        v.hub_sessions.insert(id.clone(), HubSessionSecret {
            hub_url: "https://one".into(), hub_token: "old".into(),
        });
    }).unwrap();
    seed();
    hub.migrate(&mut s).unwrap();
    assert_eq!(hub.token_for(&s, &id).unwrap().unwrap().1, "old");
    hub.set_session(&mut s, &id, Some("https://one"), Some("new"), None).unwrap();
    seed();
    hub.migrate(&mut s).unwrap();
    let v = hub.vault.load().unwrap();
    assert!(v.hub_sessions.is_empty());
    assert_eq!(v.app_secret.as_deref(), Some("keep"));
    assert_eq!(hub.token_for(&s, &id).unwrap().unwrap().1, "new");
    hub.set_session(&mut s, &id, None, None, None).unwrap();
    hub.migrate(&mut s).unwrap();
    assert!(hub.token_for(&s, &id).unwrap().is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn migrate_legacy_hub_session_and_bind_to_origin() {
    let dir = std::env::temp_dir().join(devpulse_core::ids::new_id());
    let hub = HubClient::new(Arc::new(SecretVault::new(&dir)));
    let mut s = Store::open_in_memory().unwrap();
    s.meta_set("hub_url", Some("https://one")).unwrap();
    s.meta_set("hub_token", Some("legacy")).unwrap();
    s.meta_set("hub_share_tasks", Some("0")).unwrap();
    s.meta_set("hub_user", Some(r#"{"id":"u1","display_name":"Alice"}"#)).unwrap();

    hub.migrate(&mut s).unwrap();
    assert_eq!(s.meta_get("hub_token").unwrap(), None);
    assert_eq!(s.meta_get("hub_url").unwrap(), None);
    assert_eq!(s.meta_get("hub_share_tasks").unwrap(), None);
    let spaces = hub.list_spaces(&s);
    assert_eq!(spaces.len(), 1);
    assert!(spaces[0].connected);
    assert_eq!(spaces[0].url, "https://one");
    assert_eq!(spaces[0].user.as_ref().unwrap()["display_name"], "Alice");

    let sid = spaces[0].space_id.clone();
    assert_eq!(hub.token_for(&s, &sid).unwrap(), Some(("https://one".into(), "legacy".into())));

    s.upsert_team_space("https://other", None, "other").unwrap();
    let other_id = hub.list_spaces(&s).into_iter().find(|x| x.url == "https://other").unwrap().space_id;
    assert!(hub.token_for(&s, &other_id).unwrap().is_none());

    hub.set_session(&mut s, &sid, None, None, None).unwrap();
    assert!(hub.token_for(&s, &sid).unwrap().is_none());
    assert!(!dir.exists());
}

#[test]
fn strips_remote_credentials_from_capsule_and_sync() {
    let raw = "https://changeme:changeme@example.org/project";
    let mut capsule = json!({"project_remote":raw, "context":{"project":{"name":"demo","remote_url":raw}}});
    let mut sync = json!({"tasks":[{"title":"Bearer private-example","project_remote":raw}, {"project_remote":null}]});
    sanitize_payload(&mut capsule);
    sanitize_payload(&mut sync);
    assert_eq!(capsule["project_remote"], "https://example.org/project");
    assert_eq!(capsule["context"]["project"]["remote_url"], "https://example.org/project");
    assert_eq!(sync["tasks"][0]["title"], "[REDACTED]");
    assert_eq!(sync["tasks"][0]["project_remote"], "https://example.org/project");
    assert!(sync["tasks"][1]["project_remote"].is_null());
}

#[test]
fn dual_hub_isolation_keeps_sessions_and_kb_mirrors_separated() {
    let dir = std::env::temp_dir().join(devpulse_core::ids::new_id());
    let hub = HubClient::new(Arc::new(SecretVault::new(&dir)));
    let mut store = Store::open_in_memory().unwrap();

    let team_a = store.upsert_team_space("https://hub-a.example", Some("tid-a"), "研发一组").unwrap();
    let team_b = store.upsert_team_space("https://hub-b.example", Some("tid-b"), "专项二组").unwrap();
    hub.set_session(&mut store, &team_a.id, Some("https://hub-a.example"), Some("tok-a"), None).unwrap();
    hub.set_session(&mut store, &team_b.id, Some("https://hub-b.example"), Some("tok-b"), None).unwrap();

    let (n_a, changed_a) = write_kb_mirror(
        &dir,
        &team_a.id,
        None,
        &[
            json!({"scope":"team","path":"@team/rules.md","content":"# A组规范","deleted_at":null}),
            json!({"scope":"project","project_id":"hp-a1","path":"@feishu/spec.md","content":"# A组飞书","deleted_at":null}),
        ],
    )
    .unwrap();
    assert_eq!((n_a, changed_a), (2, 2));
    assert!(kb_team_dir(&dir, &team_a.id).join("@team/rules.md").is_file());
    assert!(knowledge::hub_kb_project_shared_dir(&dir, &team_a.id, "hp-a1").join("@feishu/spec.md").is_file());
    assert!(!kb_team_dir(&dir, &team_b.id).exists());

    // P1: 分环境目录隔离：清理 test 环境不得误删 prod 或 _shared 文件
    let (n_env, _) = write_kb_mirror_with_blobs(
        &dir,
        &team_a.id,
        Some("hp-a1"),
        None,
        &[
            json!({"scope":"project","project_id":"hp-a1","env_key":"prod","path":"docs/a.md","content":"# PROD","deleted_at":null}),
            json!({"scope":"project","project_id":"hp-a1","env_key":"test","path":"docs/a.md","content":"# TEST","deleted_at":null}),
            json!({"scope":"project","project_id":"hp-a1","env_key":"","path":"@feishu/spec.md","content":"# A组飞书","deleted_at":null}),
        ],
        &HashMap::new(),
    )
    .unwrap();
    assert_eq!(n_env, 3);
    assert!(knowledge::hub_kb_project_env_dir(&dir, &team_a.id, "hp-a1", "prod").join("docs/a.md").is_file());
    assert!(knowledge::hub_kb_project_env_dir(&dir, &team_a.id, "hp-a1", "test").join("docs/a.md").is_file());

    // 仅拉取并清理 test 环境（移除 docs/a.md），prod/docs/a.md 与 _shared/@feishu/spec.md 必须完好
    let _ = write_kb_mirror_with_blobs(
        &dir,
        &team_a.id,
        Some("hp-a1"),
        Some("test"),
        &[
            json!({"scope":"project","project_id":"hp-a1","env_key":"","path":"@feishu/spec.md","content":"# A组飞书","deleted_at":null}),
        ],
        &HashMap::new(),
    )
    .unwrap();
    assert!(!knowledge::hub_kb_project_env_dir(&dir, &team_a.id, "hp-a1", "test").join("docs/a.md").exists());
    assert!(knowledge::hub_kb_project_env_dir(&dir, &team_a.id, "hp-a1", "prod").join("docs/a.md").is_file());
    assert!(knowledge::hub_kb_project_shared_dir(&dir, &team_a.id, "hp-a1").join("@feishu/spec.md").is_file());

    hub.set_session(&mut store, &team_a.id, None, None, None).unwrap();
    assert!(hub.token_for(&store, &team_a.id).unwrap().is_none());
    assert_eq!(hub.token_for(&store, &team_b.id).unwrap(), Some(("https://hub-b.example".into(), "tok-b".into())));

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn sse_frame_parser_handles_chunked_frames_crlf_comments_and_multiline_data() {
    let mut p = SseFrameParser::default();
    assert!(p.push_bytes(b":ping\r\n\r\nevent: ready\r\nid: 5\r\ndata: {\"cursor\":").is_empty());
    let f1 = p.push_bytes(b"5}\r\n\r\nevent: signal\ndata: line1\ndata: line2\n\n");
    assert_eq!(f1.len(), 2);
    assert_eq!(f1[0], SseFrame { event: "ready".into(), id: Some("5".into()), data: r#"{"cursor":5}"#.into() });
    assert_eq!(f1[1], SseFrame { event: "signal".into(), id: None, data: "line1\nline2".into() });
}

/// 一人多团队：依次加入两个中心后互不覆盖；其中一个改名，成员同步后只更新该团队。
#[tokio::test]
async fn joins_two_teams_and_adopts_remote_rename() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn serve(team: &'static str, name: Arc<Mutex<String>>) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let current = name.lock().unwrap().clone();
                let body = if req.starts_with("GET /api/health") {
                    HEALTH.to_string()
                } else if req.starts_with("POST /api/register") {
                    json!({"token": format!("tok-{team}"), "user": {"id": "u1", "role": "member"}, "team_id": team, "team_name": current}).to_string()
                } else if req.starts_with("GET /api/team") {
                    json!({"team_id": team, "name": current, "require_commit_hook": false}).to_string()
                } else {
                    json!({"projects": []}).to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        url
    }

    let dir = std::env::temp_dir().join(devpulse_core::ids::new_id());
    std::fs::create_dir_all(&dir).unwrap();
    let name_a = Arc::new(Mutex::new("研发一组".to_string()));
    let url_a = serve("team-a", name_a.clone()).await;
    let url_b = serve("team-b", Arc::new(Mutex::new("专项二组".to_string()))).await;

    let hub = HubClient::new(Arc::new(SecretVault::new(&dir)));
    let engine = Engine::new(Arc::new(Mutex::new(Store::open_in_memory().unwrap())), dir.clone(), Arc::new(|_| {}));
    let mut ids = Vec::new();
    for url in [&url_a, &url_b] {
        let res = hub.auth(url, "register", json!({"username": "me", "invite_code": "x"}), "dev").await.unwrap();
        let mut s = engine.store().lock().unwrap();
        let sp = s.upsert_team_space(url, res.team_id.as_deref(), res.team_name.as_deref().unwrap()).unwrap();
        hub.set_session(&mut s, &sp.id, Some(url), Some(&res.token), Some(&res.user)).unwrap();
        ids.push(sp.id);
    }
    let names = |hub: &HubClient| {
        let s = engine.store().lock().unwrap();
        ids.iter()
            .map(|id| hub.list_spaces(&s).into_iter().find(|x| &x.space_id == id && x.connected).unwrap().name)
            .collect::<Vec<_>>()
    };
    assert_ne!(ids[0], ids[1]);
    assert_eq!(names(&hub), ["研发一组", "专项二组"]);

    *name_a.lock().unwrap() = "平台组".into();
    for id in &ids {
        hub.sync_space_projects(&engine, id).await.unwrap();
    }
    assert_eq!(names(&hub), ["平台组", "专项二组"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sync_scheduler_pulls_projects_and_kb_without_pushing_local_tasks() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = std::env::temp_dir().join(devpulse_core::ids::new_id());
    std::fs::create_dir_all(&dir).unwrap();

    let kb_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let task_push_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let kb_srv = kb_hits.clone();
    let task_srv = task_push_hits.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let kb_c = kb_srv.clone();
            let task_c = task_srv.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.starts_with("GET /api/health") { HEALTH } else if req.starts_with("POST /api/tasks/sync") {
                    task_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    r#"{"error":"removed"}"#
                } else if req.starts_with("GET /api/kb/entries") {
                    kb_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    r##"{"entries":[{"scope":"team","path":"@team/rules.md","content":"# 团队规范","deleted_at":null}]}"##
                } else {
                    r#"{"projects":[{"id":"hp-1","name":"核心仓"}]}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let mut store = Store::open_in_memory().unwrap();
    let url = format!("http://{addr}");
    let team = store.upsert_team_space(&url, Some("tid-1"), "测试团队").unwrap();
    let pa = store.upsert_hub_project(&team.id, "hp-1", "核心仓", None, None).unwrap();
    let _t1 = store
        .create_task(&NewTask { title: Some("私密本机任务".into()), project_id: Some(pa.project.id.clone()), ..Default::default() })
        .unwrap();

    let hub = HubClient::new(Arc::new(SecretVault::new(&dir)));
    hub.set_session(&mut store, &team.id, Some(&url), Some("tok-1"), None).unwrap();

    let engine = Engine::new(Arc::new(Mutex::new(store)), dir.clone(), Arc::new(|_| {}));
    let sched = HubSyncScheduler::new(engine.clone(), hub);
    let sched_bg = sched.clone();
    let runner = tokio::spawn(async move {
        sched_bg.run_loop(Duration::from_millis(80), Duration::from_secs(60)).await;
    });

    tokio::time::sleep(Duration::from_millis(240)).await;
    assert_eq!(task_push_hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(kb_hits.load(std::sync::atomic::Ordering::SeqCst) >= 1);
    assert!(kb_team_dir(&dir, &team.id).join("@team/rules.md").is_file());

    runner.abort();
    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn dispatch_bridge_applies_feishu_cancel_action_and_stops_local_task() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = std::env::temp_dir().join(devpulse_core::ids::new_id());
    std::fs::create_dir_all(&dir).unwrap();

    let ack_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let ack_srv = ack_hits.clone();
    let approval_acks: Arc<Mutex<Vec<String>>> = Arc::default();
    let approval_srv = approval_acks.clone();
    let mut store = Store::open_in_memory().unwrap();
    let team = store.upsert_team_space("http://127.0.0.1:0", Some("tid-c"), "测试团队").unwrap();
    store
        .hub_dispatch_link_put(&devpulse_core::store::hub_dispatch::HubDispatchLink {
            dispatch_id: "disp_mine".into(),
            space_id: team.id.clone(),
            task_id: None,
            project_name: None,
            phase: "active".into(),
            read_only: false,
            created_at: 1,
        })
        .unwrap();
    let task = store
        .create_task(&NewTask {
            title: Some("飞书待确认任务".into()),
            space_id: Some(team.id.clone()),
            scratch: true,
            ..Default::default()
        })
        .unwrap();
    let task_id = task.task.id.clone();
    let tid_srv = task_id.clone();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let ack_c = ack_srv.clone();
            let tid_c = tid_srv.clone();
            let approval_c = approval_srv.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("DELETE") && req.contains("/approvals/") {
                    approval_c.lock().unwrap().push(req.split(' ').nth(1).unwrap_or_default().to_string());
                }
                let body = if req.starts_with("GET /api/health") { HEALTH.to_owned() } else if req.starts_with("DELETE /api/feishu/dispatches/disp_1/actions/ack") {
                    ack_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    r#"{"ok":true}"#.to_string()
                } else {
                    json!({
                        "dispatches": [],
                        "decided_approvals": [
                            {"dispatch_id": "disp_other_device", "approval_id": "a1", "decision": "accept"},
                            {"dispatch_id": "disp_mine", "approval_id": "a2", "decision": "accept"}
                        ],
                        "decided_actions": [{
                            "dispatch_id": "disp_1",
                            "task_id": tid_c,
                            "decision": "cancel",
                            "decided_at": 123456
                        }]
                    })
                    .to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let url = format!("http://{addr}");
    let hub = HubClient::new(Arc::new(SecretVault::new(&dir)));
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let ev_sink = events.clone();
    let engine = Engine::new(
        Arc::new(Mutex::new(store)),
        dir.clone(),
        Arc::new(move |e| match e {
            EngineEvent::TaskUpdated { task } => ev_sink.lock().unwrap().push(format!("task:{}", task.status.as_str())),
            EngineEvent::Notify { title, .. } => ev_sink.lock().unwrap().push(format!("notify:{title}")),
            _ => {}
        }),
    );
    let bridge = HubDispatchBridge::new(engine.clone(), hub);
    bridge.poll_space(&team.id, &url, "tok-1", "dev-1").await;

    let final_task = engine.store().lock().unwrap().get_task(&task_id).unwrap();
    assert_eq!(final_task.status, TaskStatus::Stopped);
    assert_eq!(
        *approval_acks.lock().unwrap(),
        ["/api/feishu/dispatches/disp_mine/approvals/a2?outcome=expired"],
        "只确认本机派活，且如实上报审批没有生效"
    );
    assert_eq!(ack_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    let emitted = events.lock().unwrap().clone();
    assert!(emitted.iter().any(|e| e == "task:stopped"), "events={emitted:?}");
    assert!(emitted.iter().any(|e| e.starts_with("notify:")), "events={emitted:?}");

    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}


/// B1 回归：护栏暂停上报 paused 并保留派活关联；用户继续后上报 running，完成后仍能回写结果。
#[tokio::test]
async fn guardrail_pause_reports_paused_and_keeps_dispatch_until_real_result() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = std::env::temp_dir().join(devpulse_core::ids::new_id());
    std::fs::create_dir_all(&dir).unwrap();
    let mut store = Store::open_in_memory().unwrap();
    let detail = store.create_task(&NewTask { title: Some("飞书任务".into()), scratch: true, ..Default::default() }).unwrap();
    let tid = detail.task.id.clone();
    let mut turn = store.start_turn(&detail.sessions[0].id, devpulse_core::model::TurnIntent::Start, "修").unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let srv = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw).to_string();
                let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                if !head.starts_with("GET") {
                    let Ok(v) = serde_json::from_str::<Value>(body) else { continue };
                    tx.send(v["status"].as_str().unwrap().to_string()).unwrap();
                }
                break;
            }
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{HEALTH}", HEALTH.len());
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let hub = HubClient::new(Arc::new(SecretVault::new(&dir)));
    let sid = store.upsert_team_space(&url, Some("t"), "team").unwrap().id;
    hub.set_session(&mut store, &sid, Some(&url), Some("tok"), None).unwrap();
    let engine = Engine::new(Arc::new(Mutex::new(store)), dir.clone(), Arc::new(|_| {}));
    let bridge = HubDispatchBridge::new(engine, hub);
    bridge.active.lock().unwrap().insert(
        tid.clone(),
        ActiveHubDispatch {
            inflight_key: "s:d1".into(),
            dispatch_id: "d1".into(),
            space_id: sid,
            project_name: None,
            latest_reply: String::new(),
            read_only: false,
            on_hold: false,
        },
    );
    let wait = Duration::from_secs(5);
    for kind in ["guardrail_readonly_limit", "guardrail_stall"] {
        turn.status = TurnStatus::Interrupted;
        turn.failure_kind = Some(kind.into());
        bridge.on_engine_event(&EngineEvent::TurnUpdated { task_id: tid.clone(), turn: turn.clone() });
        assert_eq!(tokio::time::timeout(wait, rx.recv()).await.unwrap().unwrap(), "paused");
        assert!(bridge.active.lock().unwrap().contains_key(&tid), "暂停后必须保留派活关联");
        turn.status = TurnStatus::Running;
        turn.failure_kind = None;
        bridge.on_engine_event(&EngineEvent::TurnUpdated { task_id: tid.clone(), turn: turn.clone() });
        assert_eq!(tokio::time::timeout(wait, rx.recv()).await.unwrap().unwrap(), "running");
    }
    turn.status = TurnStatus::Completed;
    bridge.on_engine_event(&EngineEvent::TurnUpdated { task_id: tid.clone(), turn: turn.clone() });
    assert_eq!(tokio::time::timeout(wait, rx.recv()).await.unwrap().unwrap(), "completed");
    assert!(bridge.active.lock().unwrap().is_empty());

    turn.status = TurnStatus::Interrupted;
    assert_eq!(hub_result_status(&turn, false, ""), "cancelled", "用户主动停止仍按取消上报");
    turn.failure_kind = Some("agent_crashed".into());
    assert_eq!(hub_result_status(&turn, false, ""), "suspended");
    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}


#[test]
fn extract_oauth_code_and_state_parses_url_and_raw_code() {
    let (c1, s1) = extract_oauth_code_and_state("http://127.0.0.1:17879/feishu/oauth/callback?code=abc123&state=st_99").unwrap();
    assert_eq!(c1, "abc123");
    assert_eq!(s1.as_deref(), Some("st_99"));

    let (c2, s2) = extract_oauth_code_and_state("  raw_code_only  ").unwrap();
    assert_eq!(c2, "raw_code_only");
    assert_eq!(s2, None);

    assert!(extract_oauth_code_and_state("   ").is_err());
    assert!(extract_oauth_code_and_state("http://127.0.0.1:17879/feishu/oauth/callback?state=no_code").is_err());
}

#[test]
fn humanizes_feishu_oauth_20029_scope_and_network_errors() {
    let e20029 = humanize_feishu_oauth_error("error=20029 redirect_uri invalid");
    assert!(e20029.contains("20029"));
    assert!(e20029.contains("http://127.0.0.1:17879/feishu/oauth/callback"));
    assert!(e20029.contains("绑定口令"));

    let scope = humanize_feishu_oauth_error("access_denied: user not in app availability scope");
    assert!(scope.contains("可用范围"));
    assert!(scope.contains("发布版本"));

    let net = humanize_feishu_oauth_error("error sending request: connection timed out");
    assert!(net.contains("网络异常"));
}

#[tokio::test]
async fn hub_feishu_oauth_loopback_and_manual_complete_flow() {
    let dir = std::env::temp_dir().join(format!("dp-hub-oauth-test-{}", devpulse_core::ids::new_id()));
    std::fs::create_dir_all(&dir).unwrap();

    // 模拟团队 Hub 的 /api/feishu/oauth/start 与 /api/feishu/oauth/callback
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.starts_with("GET /api/health") { HEALTH.to_owned() } else if req.starts_with("POST /api/feishu/oauth/start") {
                    json!({
                        "state": "st_hub_001",
                        "expires_at": devpulse_core::ids::now_ms() + 60_000,
                        "brand": "feishu",
                        "authorize_url": "https://accounts.feishu.cn/open-apis/authen/v1/authorize?client_id=cli_1&state=st_hub_001",
                    })
                    .to_string()
                } else {
                    json!({
                        "ok": true,
                        "binding": {
                            "user_id": "u_mem",
                            "open_id": "ou_mem_123",
                            "feishu_name": "测试成员",
                            "bound_at": 1000,
                            "updated_at": 1000
                        }
                    })
                    .to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let hub_url = format!("http://{addr}");
    let client = HubClient::new(Arc::new(SecretVault::new(&dir)));
    let (tx, rx) = tokio::sync::oneshot::channel();
    let tx = Arc::new(Mutex::new(Some(tx)));
    let start = client
        .start_feishu_oauth(
            "sp_1",
            &hub_url,
            "tok_1",
            0,
            Some(Arc::new(move |res| {
                if let Some(ch) = tx.lock().unwrap().take() {
                    let _ = ch.send(res);
                }
            })),
        )
        .await
        .unwrap();
    assert_eq!(start.state, "st_hub_001");
    assert!(start.redirect_uri.ends_with("/feishu/oauth/callback"));

    // 1. 模拟浏览器回跳本地回环地址
    let cb_url = format!("{}?code=code_loopback&state={}", start.redirect_uri, start.state);
    let resp = reqwest::get(&cb_url).await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let html = resp.text().await.unwrap();
    assert!(html.contains("测试成员"));
    let bound = rx.await.unwrap().unwrap();
    assert_eq!(bound["open_id"], "ou_mem_123");

    // 2. 手动粘贴回调 URL 兜底路径
    let start2 = client
        .start_feishu_oauth("sp_1", &hub_url, "tok_1", 0, None)
        .await
        .unwrap();
    let manual = client
        .complete_feishu_oauth_manual(
            "sp_1",
            &hub_url,
            "tok_1",
            &format!("{}?code=code_manual&state={}", start2.redirect_uri, start2.state),
            None,
        )
        .await
        .unwrap();
    assert_eq!(manual["open_id"], "ou_mem_123");

    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn p0_paginated_kb_pull_650_docs_and_zero_prune_on_page2_failure() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = std::env::temp_dir().join(format!("dp-pull-page-{}", devpulse_core::ids::new_id()));
    std::fs::create_dir_all(&dir).unwrap();

    // 构造 650 篇元数据与正文哈希映射
    let mut meta_items: Vec<Value> = Vec::with_capacity(650);
    let mut blob_map: HashMap<String, String> = HashMap::new();
    for i in 0..650 {
        let body = format!("# 文档 {i}\n分页镜像正文 {i}");
        let sha = devpulse_core::sanitize::sha256_hex(body.as_bytes());
        blob_map.insert(sha.clone(), body);
        meta_items.push(json!({
            "id": format!("e{i:04}"),
            "scope": "project",
            "project_id": "hp-big",
            "env_key": "prod",
            "path": format!("docs/d-{i:04}.md"),
            "content_sha256": sha,
            "updated_at": 10000 - i as i64,
            "deleted_at": null,
        }));
    }

    let fail_page2 = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let fail_srv = fail_page2.clone();
    let meta_srv = Arc::new(meta_items);
    let blobs_srv = Arc::new(blob_map);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let fail_flag = fail_srv.clone();
            let meta = meta_srv.clone();
            let blobs = blobs_srv.clone();
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&raw[..pos]);
                        let cl = headers
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length").then(|| v.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        if raw.len() >= pos + 4 + cl {
                            break;
                        }
                    }
                }
                let req = String::from_utf8_lossy(&raw);
                let first = req.lines().next().unwrap_or("");
                let target = first.split_whitespace().nth(1).unwrap_or("/");
                let (status, body) = if target == "/api/health" { ("200 OK", HEALTH.to_owned()) } else if first.starts_with("GET /api/kb/entries") {
                    let offset: usize = target
                        .split("cursor=p")
                        .nth(1)
                        .and_then(|s| s.split('&').next())
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    if offset >= 200 && fail_flag.load(std::sync::atomic::Ordering::SeqCst) {
                        ("500 Internal Server Error", r#"{"error":"simulated network drop"}"#.to_string())
                    } else {
                        let end = (offset + 200).min(meta.len());
                        let has_more = end < meta.len();
                        let next_cursor = if has_more { Some(format!("p{end}")) } else { None };
                        (
                            "200 OK",
                            json!({
                                "entries": &meta[offset..end],
                                "has_more": has_more,
                                "next_cursor": next_cursor,
                            })
                            .to_string(),
                        )
                    }
                } else if first.starts_with("POST /api/kb/blobs/batch") {
                    let body_str = req.split("\r\n\r\n").nth(1).unwrap_or("{}");
                    let v: Value = serde_json::from_str(body_str).unwrap_or_default();
                    let mut out = serde_json::Map::new();
                    if let Some(arr) = v["hashes"].as_array() {
                        assert!(arr.len() <= 50, "每批哈希不得超过 50");
                        for h in arr {
                            if let Some(s) = h.as_str()
                                && let Some(c) = blobs.get(s)
                            {
                                out.insert(s.to_string(), json!(c));
                            }
                        }
                    }
                    ("200 OK", json!({ "blobs": out, "truncated": false, "remaining_hashes": [] }).to_string())
                } else {
                    ("404 Not Found", r#"{"error":"not found"}"#.to_string())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let mut store = Store::open_in_memory().unwrap();
    let url = format!("http://{addr}");
    let team = store.upsert_team_space(&url, Some("tid-big"), "大项目团队").unwrap();
    let hub = HubClient::new(Arc::new(SecretVault::new(&dir)));
    hub.set_session(&mut store, &team.id, Some(&url), Some("tok-big"), None).unwrap();
    let engine = Engine::new(Arc::new(Mutex::new(store)), dir.clone(), Arc::new(|_| {}));

    // 1. 正常游标分页拉取全部 650 篇，无截断
    let ok_res = hub.pull_space_kb(&engine, &team.id, Some("hp-big"), Some("prod")).await.unwrap();
    assert_eq!(ok_res["pulled"], 650);
    let prod_dir = knowledge::hub_kb_project_env_dir(&dir, &team.id, "hp-big", "prod");
    assert!(prod_dir.join("docs/d-0000.md").is_file());
    assert!(prod_dir.join("docs/d-0649.md").is_file());

    // 2. 模拟第 2 页断网报错 -> 本地 650 篇镜像 0 误删
    fail_page2.store(true, std::sync::atomic::Ordering::SeqCst);
    let err = hub.pull_space_kb(&engine, &team.id, Some("hp-big"), Some("prod")).await.unwrap_err();
    assert!(err.contains("simulated network drop") || err.contains("500"), "{err}");
    let mut existing_count = 0usize;
    for ent in std::fs::read_dir(prod_dir.join("docs")).unwrap().flatten() {
        if ent.path().is_file() {
            existing_count += 1;
        }
    }
    assert_eq!(existing_count, 650, "分页中途断网报错时，本地既有镜像必须 0 误删");

    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mesh_old_hub_404_returns_human_upgrade_hint() {
    let old_404 = mesh_error_for_status(reqwest::StatusCode::NOT_FOUND, None, true);
    assert!(old_404.contains("暂不支持跨设备群聊"));
    assert!(old_404.contains("Schema 15"));

    let old_405 = mesh_error_for_status(reqwest::StatusCode::METHOD_NOT_ALLOWED, None, false);
    assert!(old_405.contains("暂不支持跨设备群聊"));

    let pre_personal_list =
        mesh_error_for_status(reqwest::StatusCode::NOT_FOUND, Some("房间或成员不可用"), true);
    assert!(pre_personal_list.contains("暂不支持跨设备群聊"));

    let send_missing =
        mesh_error_for_status(reqwest::StatusCode::NOT_FOUND, Some("房间或成员不可用"), false);
    assert_eq!(send_missing, "房间或成员不可用");
}
