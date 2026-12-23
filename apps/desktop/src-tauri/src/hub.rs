//! 自托管团队中心（devpulse-hub）多中心连接池（HubPool）：
//! - 一人多团队：每个已连接 Team Space 独立维护 Hub URL、加密令牌（按 `space_id` 索引）、
//!   任务同步开关、后台任务状态上报与飞书派活领取；
//! - 项目资产硬隔离：任务状态同步严格按 `(space_id, hub_project_id)` 过滤，
//!   个人空间私仓任务、未纳入团队项目的本机任务与其他团队项目任务绝不上报串流；
//! - 零配置无损升级：启动时自动将旧单团队 `hub_url / hub_token` 迁移为独立 Team Space。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use devpulse_core::Store;
use devpulse_core::model::{ItemKind, NewTask, ProjectView, SpaceKind, TurnStatus};
use devpulse_runner::feishu::bot::resolve_project;
use devpulse_runner::feishu::secrets::{HubSessionSecret, SecretVault};
use devpulse_runner::{DispatchInput, Engine, EngineEvent};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Clone)]
pub struct HubClient {
    http: reqwest::Client,
    vault: Arc<SecretVault>,
}

#[derive(Serialize, Clone)]
pub struct HubState {
    pub space_id: Option<String>,
    pub team_id: Option<String>,
    pub name: Option<String>,
    pub url: Option<String>,
    pub connected: bool,
    pub share_tasks: bool,
    pub user: Option<Value>,
}

#[derive(Serialize, Clone)]
pub struct HubSpaceState {
    pub space_id: String,
    pub team_id: Option<String>,
    pub name: String,
    pub url: String,
    pub connected: bool,
    pub share_tasks: bool,
    pub user: Option<Value>,
}

pub struct HubAuthResult {
    pub token: String,
    pub user: Value,
    pub team_id: Option<String>,
    pub team_name: Option<String>,
}

fn user_meta_key(space_id: &str) -> String {
    format!("hub_user:{space_id}")
}

fn share_meta_key(space_id: &str) -> String {
    format!("hub_share_tasks:{space_id}")
}

fn sharing_for(s: &Store, space_id: &str) -> bool {
    s.meta_get(&share_meta_key(space_id))
        .ok()
        .flatten()
        .or_else(|| s.meta_get("hub_share_tasks").ok().flatten())
        .is_none_or(|v| v == "1")
}

impl HubClient {
    pub fn new(vault: Arc<SecretVault>) -> Self {
        Self {
            vault,
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(20))
                .build()
                .expect("http client"),
        }
    }

    /// 零配置无损升级：将旧单团队 `meta.hub_token` / `vault.hub_token + hub_url` 迁移至多团队 `Space` 与 `hub_sessions`。
    pub fn migrate(&self, s: &mut Store) -> Result<(), String> {
        let legacy_meta_token = s.meta_get("hub_token").map_err(|e| e.to_string())?;
        let legacy_meta_url = s.meta_get("hub_url").map_err(|e| e.to_string())?;
        if let Some(token) = legacy_meta_token {
            self.vault.update(|v| {
                v.hub_token = Some(token);
                if v.hub_url.is_none() {
                    v.hub_url = legacy_meta_url.clone();
                }
            })?;
            s.meta_set("hub_token", None).map_err(|e| e.to_string())?;
        }

        let v = self.vault.load()?;
        let legacy_url = v
            .hub_url
            .clone()
            .or(legacy_meta_url)
            .map(|u| u.trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty());
        let legacy_token = v.hub_token.clone().filter(|t| !t.is_empty());

        if let Some(url) = legacy_url {
            let team_name = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))
                .unwrap_or(&url)
                .to_string();
            let space = s.upsert_team_space(&url, None, &team_name).map_err(|e| e.to_string())?;
            if let Some(tok) = legacy_token {
                self.vault.update(|sec| {
                    sec.hub_sessions
                        .entry(space.id.clone())
                        .or_insert_with(|| HubSessionSecret {
                            hub_url: url.clone(),
                            hub_token: tok,
                        });
                    sec.hub_token = None;
                    sec.hub_url = None;
                })?;
            } else {
                self.vault.update(|sec| {
                    sec.hub_token = None;
                    sec.hub_url = None;
                })?;
            }
            if let Some(u) = s.meta_get("hub_user").map_err(|e| e.to_string())? {
                if s.meta_get(&user_meta_key(&space.id)).map_err(|e| e.to_string())?.is_none() {
                    s.meta_set(&user_meta_key(&space.id), Some(&u)).map_err(|e| e.to_string())?;
                }
                s.meta_set("hub_user", None).map_err(|e| e.to_string())?;
            }
            if let Some(sh) = s.meta_get("hub_share_tasks").map_err(|e| e.to_string())? {
                if s.meta_get(&share_meta_key(&space.id)).map_err(|e| e.to_string())?.is_none() {
                    s.meta_set(&share_meta_key(&space.id), Some(&sh)).map_err(|e| e.to_string())?;
                }
                s.meta_set("hub_share_tasks", None).map_err(|e| e.to_string())?;
            }
            s.meta_set("hub_url", None).map_err(|e| e.to_string())?;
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
        let v = self.vault.load()?;
        if let Some(sess) = v.hub_sessions.get(space_id)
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
        self.vault.update(|v| match (url, token) {
            (Some(u), Some(t)) if !u.trim().is_empty() && !t.is_empty() => {
                v.hub_sessions.insert(
                    space_id.to_string(),
                    HubSessionSecret {
                        hub_url: u.trim().trim_end_matches('/').to_string(),
                        hub_token: t.to_string(),
                    },
                );
            }
            _ => {
                v.hub_sessions.remove(space_id);
            }
        })?;
        let user_str = user.filter(|u| !u.is_null()).map(Value::to_string);
        s.meta_set(&user_meta_key(space_id), user_str.as_deref())
            .map_err(|e| e.to_string())
    }

    pub fn set_share_tasks(&self, s: &mut Store, space_id: &str, enabled: bool) -> Result<(), String> {
        s.meta_set(&share_meta_key(space_id), Some(if enabled { "1" } else { "0" }))
            .map_err(|e| e.to_string())
    }

    pub fn list_spaces(&self, s: &Store) -> Vec<HubSpaceState> {
        let spaces = s.list_spaces().unwrap_or_default();
        let vault = self.vault.load().ok();
        spaces
            .into_iter()
            .filter(|sp| sp.kind == SpaceKind::Team)
            .filter_map(|sp| {
                let url = sp.hub_url?.trim().trim_end_matches('/').to_string();
                if url.is_empty() {
                    return None;
                }
                let connected = vault
                    .as_ref()
                    .and_then(|v| v.hub_sessions.get(&sp.id))
                    .is_some_and(|sess| {
                        sess.hub_url.trim().trim_end_matches('/').eq_ignore_ascii_case(&url) && !sess.hub_token.is_empty()
                    });
                let user = s
                    .meta_get(&user_meta_key(&sp.id))
                    .ok()
                    .flatten()
                    .and_then(|raw| serde_json::from_str(&raw).ok());
                Some(HubSpaceState {
                    space_id: sp.id.clone(),
                    team_id: sp.team_id,
                    name: sp.name,
                    url,
                    connected,
                    share_tasks: sharing_for(s, &sp.id),
                    user,
                })
            })
            .collect()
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
                share_tasks: true,
                user: None,
            };
        };
        match self.list_spaces(s).into_iter().find(|x| x.space_id == sid) {
            Some(sp) => HubState {
                space_id: Some(sp.space_id),
                team_id: sp.team_id,
                name: Some(sp.name),
                url: Some(sp.url),
                connected: sp.connected,
                share_tasks: sp.share_tasks,
                user: sp.user,
            },
            None => HubState {
                space_id: None,
                team_id: None,
                name: None,
                url: None,
                connected: false,
                share_tasks: true,
                user: None,
            },
        }
    }

    /// `kind`：`setup`（首个管理员）/ `login` / `register`（邀请码）。
    pub async fn auth(&self, url: &str, kind: &str, mut body: Value, device: &str) -> Result<HubAuthResult, String> {
        if !["setup", "login", "register"].contains(&kind) {
            return Err("未知鉴权方式".into());
        }
        let base = normalize(url)?;
        body["device"] = json!(device);
        let resp = self.http.post(format!("{base}/api/{kind}")).json(&body).send().await.map_err(net_err)?;
        let v = parse(resp).await?;
        let token = v.get("token").and_then(Value::as_str).ok_or("团队中心未返回令牌")?.to_string();
        let user = v.get("user").cloned().unwrap_or(Value::Null);
        let team_id = v.get("team_id").and_then(Value::as_str).map(str::to_string);
        let team_name = v.get("team_name").and_then(Value::as_str).map(str::to_string);
        Ok(HubAuthResult { token, user, team_id, team_name })
    }

    pub async fn request(&self, url: &str, token: &str, method: &str, path: &str, body: Option<Value>) -> Result<Value, String> {
        if !path.starts_with("/api/") || path.contains("..") {
            return Err("非法路径".into());
        }
        let base = normalize(url)?;
        let m = reqwest::Method::from_bytes(method.to_uppercase().as_bytes()).map_err(|_| "非法方法")?;
        let mut req = self.http.request(m, format!("{base}{path}")).bearer_auth(token);
        if let Some(mut b) = body {
            sanitize_payload(&mut b);
            req = req.json(&b);
        }
        let response = req.send().await.map_err(net_err)?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(EXPIRED.into());
        }
        parse(response).await
    }

    /// 从指定团队中心拉取当前成员有权限的项目列表，并同步至本地该团队空间（自动匹配本机已有 Git 检出）。
    pub async fn sync_space_projects(&self, engine: &Engine, space_id: &str) -> Result<Vec<ProjectView>, String> {
        let (url, token) = {
            let s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
            self.token_for(&s, space_id)?
                .ok_or_else(|| "该团队空间尚未连接".to_string())?
        };
        let resp = self.request(&url, &token, "GET", "/api/projects", None).await?;
        let list = resp
            .get("projects")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let mut s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
        let mut active_ids = Vec::with_capacity(list.len());
        for item in &list {
            let Some(hp_id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let name = item.get("name").and_then(Value::as_str).unwrap_or("未命名项目");
            let remote = item.get("sanitized_remote").and_then(Value::as_str);
            let rk = item.get("repo_key").and_then(Value::as_str);
            s.upsert_hub_project(space_id, hp_id, name, remote, rk)
                .map_err(|e| e.to_string())?;
            active_ids.push(hp_id.to_string());
        }
        s.detach_stale_hub_projects(space_id, &active_ids)
            .map_err(|e| e.to_string())?;
        s.list_projects_in_space(space_id).map_err(|e| e.to_string())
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

const MAX_SYNC_TASKS: usize = 500;

/// 严格按 `(space_id, hub_project_id)` 构建单个团队空间的任务同步载荷：
/// 仅包含归属该团队空间、且已绑定有效 `hub_project_id` 的本机非临时、未归档任务；
/// 个人空间任务、未纳入团队项目的本机任务与其他团队空间任务一律拦截不上报。
fn build_sync_body_for_space(s: &Store, space_id: &str) -> Result<Value, String> {
    let projects = s.list_projects_in_space(space_id).map_err(|e| e.to_string())?;
    let local_tasks = s.list_local_tasks_in_space(space_id).map_err(|e| e.to_string())?;
    let tasks: Vec<Value> = local_tasks
        .into_iter()
        .filter(|t| !t.scratch && t.archived_at.is_none() && t.space_id == space_id)
        .filter_map(|t| {
            let pid = t.project_id.as_ref()?;
            let p = projects.iter().find(|p| &p.project.id == pid && p.project.space_id == space_id)?;
            let hub_pid = p.project.hub_project_id.as_ref()?;
            Some(json!({
                "id": t.id,
                "title": t.title,
                "status": t.status,
                "archived": false,
                "project_id": hub_pid,
                "project_name": p.project.name,
                "project_remote": p.project.remote_url,
                "last_activity_at": t.last_activity_at,
            }))
        })
        .take(MAX_SYNC_TASKS)
        .collect();
    Ok(json!({"device": s.device_id(), "tasks": tasks}))
}

fn payload_fingerprint(space_id: &str, url: &str, body: &Value) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(space_id.as_bytes());
    h.update(b"\0");
    h.update(url.as_bytes());
    h.update(b"\0");
    h.update(serde_json::to_vec(body).unwrap_or_default());
    h.finalize().into()
}

/// 后台多中心连接池同步循环：
/// 每 20 秒遍历每个已连接的 Team Space，严格按空间与授权 `hub_project_id` 分流上报任务摘要，
/// 并定期刷新项目授权列表（零跨团队/跨项目串流）。
pub fn spawn_sync(engine: Arc<Engine>, hub: HubClient) {
    tauri::async_runtime::spawn(async move {
        let mut last_sent: HashMap<String, [u8; 32]> = HashMap::new();
        let mut tick: u64 = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(20)).await;
            tick = tick.wrapping_add(1);

            let connected_spaces: Vec<(String, String, String, bool)> = {
                let s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
                hub.list_spaces(&s)
                    .into_iter()
                    .filter(|sp| sp.connected)
                    .filter_map(|sp| {
                        let (url, token) = hub.token_for(&s, &sp.space_id).ok().flatten()?;
                        Some((sp.space_id, url, token, sp.share_tasks))
                    })
                    .collect()
            };

            let live_ids: HashSet<String> = connected_spaces.iter().map(|x| x.0.clone()).collect();
            last_sent.retain(|k, _| live_ids.contains(k));

            for (space_id, url, token, share) in connected_spaces {
                // 每 3 个周期（约 60 秒）顺带同步一次最新项目授权清单
                if tick % 3 == 1 {
                    let _ = hub.sync_space_projects(&engine, &space_id).await;
                }
                if !share {
                    last_sent.remove(&space_id);
                    continue;
                }
                let body = {
                    let s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
                    match build_sync_body_for_space(&s, &space_id) {
                        Ok(b) => b,
                        Err(e) => {
                            eprintln!("[hub-sync] skip space {space_id} due to local store read error: {e}");
                            continue;
                        }
                    }
                };
                let fp = payload_fingerprint(&space_id, &url, &body);
                if last_sent.get(&space_id) == Some(&fp) {
                    continue;
                }
                if hub
                    .request(&url, &token, "POST", "/api/tasks/sync", Some(body))
                    .await
                    .is_ok()
                {
                    last_sent.insert(space_id, fp);
                }
            }
        }
    });
}

struct ActiveHubDispatch {
    inflight_key: String,
    dispatch_id: String,
    hub_url: String,
    hub_token: String,
    project_name: Option<String>,
    latest_reply: String,
}

/// 团队版飞书派活本地桥接器（支持多团队同时在线，严格按空间与项目隔离）：
/// - 独立轮询每个已连接 Team Space 的 `GET /api/feishu/dispatches/pending`；
/// - 仅在该团队空间的项目列表内解析目标项目，绝不跨团队路由；
/// - 监听 `EngineEvent` 把审批请求与执行结果摘要回传给对应团队的 Hub。
pub struct HubDispatchBridge {
    engine: Arc<Engine>,
    hub: HubClient,
    active: Mutex<HashMap<String, ActiveHubDispatch>>,
    inflight_dispatches: Mutex<HashSet<String>>,
    applied_approvals: Mutex<HashSet<String>>,
}

impl HubDispatchBridge {
    pub fn new(engine: Arc<Engine>, hub: HubClient) -> Arc<Self> {
        Arc::new(Self {
            engine,
            hub,
            active: Mutex::new(HashMap::new()),
            inflight_dispatches: Mutex::new(HashSet::new()),
            applied_approvals: Mutex::new(HashSet::new()),
        })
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
                            .map(|a| (a.dispatch_id.clone(), a.hub_url.clone(), a.hub_token.clone()))
                    };
                    let Some((dispatch_id, url, token)) = target else {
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
                    return;
                }
                let entry = self
                    .active
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(task_id);
                let Some(entry) = entry else {
                    return;
                };
                self.inflight_dispatches
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&entry.inflight_key);

                let (task_title, branch, agent, fallback_reply) = {
                    let s = self.engine.store().lock().unwrap_or_else(|e| e.into_inner());
                    let detail = s.task_detail(task_id).ok();
                    let title = detail.as_ref().map(|d| d.task.title.clone());
                    let sess = detail.as_ref().and_then(|d| d.sessions.last());
                    let branch = sess.and_then(|x| x.branch.clone());
                    let agent = sess.map(|x| x.engine.clone());
                    let msg = detail
                        .as_ref()
                        .and_then(|d| {
                            d.items
                                .iter()
                                .rev()
                                .find(|i| i.turn_id == turn.id && i.kind == ItemKind::AgentMessage)
                                .and_then(|i| i.payload.get("text").and_then(Value::as_str))
                                .map(str::to_string)
                        })
                        .unwrap_or_default();
                    (title, branch, agent, msg)
                };

                let summary = if !entry.latest_reply.trim().is_empty() {
                    entry.latest_reply
                } else if !fallback_reply.trim().is_empty() {
                    fallback_reply
                } else if let Some(ref fm) = turn.failure_message {
                    format!("错误信息：{fm}")
                } else {
                    String::new()
                };

                let hub = self.hub.clone();
                let tid = task_id.clone();
                let st = turn.status.as_str().to_string();
                tokio::spawn(async move {
                    let _ = hub
                        .request(
                            &entry.hub_url,
                            &entry.hub_token,
                            "POST",
                            &format!("/api/feishu/dispatches/{}/result", entry.dispatch_id),
                            Some(json!({
                                "status": st,
                                "task_id": tid,
                                "task_title": task_title,
                                "project_name": entry.project_name,
                                "branch": branch,
                                "agent": agent,
                                "summary": summary,
                            })),
                        )
                        .await;
                });
            }
            _ => {}
        }
    }

    pub fn spawn_poll(self: Arc<Self>) {
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(6)).await;
            loop {
                self.poll_all_spaces().await;
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
    }

    async fn poll_all_spaces(&self) {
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
        for (space_id, url, token, device_id) in targets {
            self.poll_space(&space_id, &url, &token, &device_id).await;
        }
    }

    async fn poll_space(&self, space_id: &str, url: &str, token: &str, device_id: &str) {
        let Ok(resp) = self
            .hub
            .request(url, token, "GET", "/api/feishu/dispatches/pending", None)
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
                let app_key = format!("{space_id}:{aid}");
                if !self
                    .applied_approvals
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(app_key)
                {
                    continue;
                }
                let _ = self.engine.respond_approval(aid, dec).await;
                let _ = self
                    .hub
                    .request(
                        url,
                        token,
                        "DELETE",
                        &format!("/api/feishu/dispatches/{did}/approvals/{aid}"),
                        None,
                    )
                    .await;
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
            let prompt = item.get("prompt").and_then(Value::as_str).unwrap_or("").to_string();
            let hub_project_id = item.get("project_id").and_then(Value::as_str).map(str::to_string);
            let project_hint = item.get("project_hint").and_then(Value::as_str).map(str::to_string);
            let parent_task_id = item.get("parent_task_id").and_then(Value::as_str).map(str::to_string);
            let force_new = item.get("force_new").and_then(Value::as_bool).unwrap_or(false);
            let sender_name = item.get("sender_name").and_then(Value::as_str).unwrap_or("飞书成员");
            let chat_type = item.get("chat_type").and_then(Value::as_str).unwrap_or("dm");
            let chat_name = item.get("chat_name").and_then(Value::as_str);

            let prefix = if chat_type == "group" {
                format!("[团队飞书群「{}」· 来自 {sender_name}]", chat_name.unwrap_or("飞书群"))
            } else {
                format!("[团队飞书单聊 · 来自 {sender_name}]")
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
                    Some(p) if p.local_path.is_some() => Ok(Some(p)),
                    Some(p) => Err(format!("项目 `{}` 在本机尚未绑定检出目录，请先在团队项目页绑定本机仓库目录", p.project.name)),
                    None => Err("本机尚未同步该项目，请刷新团队项目后重试".into()),
                }
            } else {
                resolve_project(&space_projects, project_hint.as_deref(), default_pid.as_deref())
            };

            let resolved_proj = match resolved_proj {
                Ok(p) => p,
                Err(err_msg) => {
                    let _ = self
                        .hub
                        .request(
                            url,
                            token,
                            "POST",
                            &format!("/api/feishu/dispatches/{did}/claim"),
                            Some(json!({ "device": device_id, "task_title": title_preview })),
                        )
                        .await;
                    let _ = self
                        .hub
                        .request(
                            url,
                            token,
                            "POST",
                            &format!("/api/feishu/dispatches/{did}/result"),
                            Some(json!({ "status": "failed", "task_title": title_preview, "summary": err_msg })),
                        )
                        .await;
                    self.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&inflight_key);
                    continue;
                }
            };

            let proj_name = resolved_proj.as_ref().map(|p| p.project.name.clone());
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
                    })),
                )
                .await;
            if claim_res.is_err() {
                self.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&inflight_key);
                continue;
            }

            let can_reuse = !force_new
                && project_hint.is_none()
                && hub_project_id.is_none()
                && parent_task_id.as_deref().is_some_and(|tid| {
                    self.engine
                        .store()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_task(tid)
                        .is_ok_and(|t| t.archived_at.is_none() && t.space_id == space_id)
                });

            if can_reuse && let Some(tid) = parent_task_id {
                self.active.lock().unwrap_or_else(|e| e.into_inner()).insert(
                    tid.clone(),
                    ActiveHubDispatch {
                        inflight_key: inflight_key.clone(),
                        dispatch_id: did.clone(),
                        hub_url: url.to_string(),
                        hub_token: token.to_string(),
                        project_name: proj_name.clone(),
                        latest_reply: String::new(),
                    },
                );
                if let Err(e) = self
                    .engine
                    .dispatch(
                        &tid,
                        DispatchInput {
                            text: full_prompt,
                            intent: Some("auto".into()),
                            ..Default::default()
                        },
                    )
                    .await
                {
                    self.active.lock().unwrap_or_else(|e| e.into_inner()).remove(&tid);
                    self.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&inflight_key);
                    let _ = self
                        .hub
                        .request(
                            url,
                            token,
                            "POST",
                            &format!("/api/feishu/dispatches/{did}/result"),
                            Some(json!({ "status": "failed", "task_id": tid, "task_title": title_preview, "summary": format!("续接任务失败：{e}") })),
                        )
                        .await;
                }
                continue;
            }

            let new_task = NewTask {
                title: Some(title_preview.clone()),
                project_id: resolved_proj.as_ref().map(|p| p.project.id.clone()),
                space_id: Some(space_id.to_string()),
                scratch: resolved_proj.is_none(),
                in_place: false,
                base_ref: None,
                engine: None,
            };
            match self.engine.create_task(new_task, full_prompt).await {
                Ok(detail) => {
                    self.active.lock().unwrap_or_else(|e| e.into_inner()).insert(
                        detail.task.id,
                        ActiveHubDispatch {
                            inflight_key,
                            dispatch_id: did,
                            hub_url: url.to_string(),
                            hub_token: token.to_string(),
                            project_name: proj_name,
                            latest_reply: String::new(),
                        },
                    );
                }
                Err(e) => {
                    self.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&inflight_key);
                    let _ = self
                        .hub
                        .request(
                            url,
                            token,
                            "POST",
                            &format!("/api/feishu/dispatches/{did}/result"),
                            Some(json!({ "status": "failed", "task_title": title_preview, "summary": format!("创建任务失败：{e}") })),
                        )
                        .await;
                }
            }
        }
    }
}

fn make_hub_task_title(prompt: &str) -> String {
    let clean: String = prompt
        .lines()
        .next()
        .unwrap_or(prompt)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(48)
        .collect();
    if clean.is_empty() {
        "[团队飞书] 派活任务".into()
    } else {
        format!("[团队飞书] {clean}")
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
    // 旧字段均已无损迁移并清空
    assert_eq!(s.meta_get("hub_token").unwrap(), None);
    assert_eq!(s.meta_get("hub_url").unwrap(), None);
    let spaces = hub.list_spaces(&s);
    assert_eq!(spaces.len(), 1);
    assert!(spaces[0].connected);
    assert!(!spaces[0].share_tasks);
    assert_eq!(spaces[0].url, "https://one");
    assert_eq!(spaces[0].user.as_ref().unwrap()["display_name"], "Alice");

    let sid = spaces[0].space_id.clone();
    assert_eq!(hub.token_for(&s, &sid).unwrap(), Some(("https://one".into(), "legacy".into())));

    // 篡改空间 URL 触发 origin 校验拒绝复用旧令牌
    s.upsert_team_space("https://other", None, "other").unwrap();
    let other_id = hub.list_spaces(&s).into_iter().find(|x| x.url == "https://other").unwrap().space_id;
    assert!(hub.token_for(&s, &other_id).unwrap().is_none());

    // 清除单空间令牌
    hub.set_session(&mut s, &sid, None, None, None).unwrap();
    assert!(hub.token_for(&s, &sid).unwrap().is_none());
    std::fs::remove_dir_all(dir).unwrap();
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
fn dual_hub_isolation_never_mixes_tasks_across_spaces() {
    let dir = std::env::temp_dir().join(devpulse_core::ids::new_id());
    let hub = HubClient::new(Arc::new(SecretVault::new(&dir)));
    let mut store = Store::open_in_memory().unwrap();

    // 个人空间私仓任务
    let p_local = store.add_project("private-side", "/tmp/side", Some("https://git.local/side.git")).unwrap();
    let _t_local = store
        .create_task(&NewTask { title: Some("私仓任务".into()), project_id: Some(p_local.project.id.clone()), ..Default::default() })
        .unwrap();

    // 双团队 Hub 同时在线
    let team_a = store.upsert_team_space("https://hub-a.example", Some("tid-a"), "研发一组").unwrap();
    let team_b = store.upsert_team_space("https://hub-b.example", Some("tid-b"), "专项二组").unwrap();
    hub.set_session(&mut store, &team_a.id, Some("https://hub-a.example"), Some("tok-a"), None).unwrap();
    hub.set_session(&mut store, &team_b.id, Some("https://hub-b.example"), Some("tok-b"), None).unwrap();

    let pa = store.upsert_hub_project(&team_a.id, "hp-a1", "项目A", Some("https://git.a/a.git"), None).unwrap();
    let pb = store.upsert_hub_project(&team_b.id, "hp-b1", "项目B", Some("https://git.b/b.git"), None).unwrap();
    // 团队 A 内未绑定 hub_project_id 的本机项目也不应同步
    let pa_unmapped = store.add_project_in_space(&team_a.id, "未纳入项目", "/tmp/unmapped", None).unwrap();

    let t_a = store
        .create_task(&NewTask { title: Some("A组任务".into()), project_id: Some(pa.project.id.clone()), ..Default::default() })
        .unwrap();
    let t_a_arch = store
        .create_task(&NewTask { title: Some("A组已归档".into()), project_id: Some(pa.project.id.clone()), ..Default::default() })
        .unwrap();
    store.set_task_archived(&t_a_arch.task.id, true).unwrap();
    let _t_a_unmapped = store
        .create_task(&NewTask { title: Some("A组未映射".into()), project_id: Some(pa_unmapped.project.id.clone()), ..Default::default() })
        .unwrap();
    let _t_a_scratch = store
        .create_task(&NewTask { title: Some("A组临时".into()), space_id: Some(team_a.id.clone()), scratch: true, ..Default::default() })
        .unwrap();
    let t_b = store
        .create_task(&NewTask { title: Some("B组任务".into()), project_id: Some(pb.project.id.clone()), ..Default::default() })
        .unwrap();

    let body_a = build_sync_body_for_space(&store, &team_a.id).unwrap();
    let tasks_a = body_a["tasks"].as_array().unwrap();
    assert_eq!(tasks_a.len(), 1);
    assert_eq!(tasks_a[0]["id"], t_a.task.id);
    assert_eq!(tasks_a[0]["project_id"], "hp-a1");

    let body_b = build_sync_body_for_space(&store, &team_b.id).unwrap();
    let tasks_b = body_b["tasks"].as_array().unwrap();
    assert_eq!(tasks_b.len(), 1);
    assert_eq!(tasks_b[0]["id"], t_b.task.id);
    assert_eq!(tasks_b[0]["project_id"], "hp-b1");

    // 断开团队 A 不影响团队 B 会话
    hub.set_session(&mut store, &team_a.id, None, None, None).unwrap();
    assert!(hub.token_for(&store, &team_a.id).unwrap().is_none());
    assert_eq!(hub.token_for(&store, &team_b.id).unwrap(), Some(("https://hub-b.example".into(), "tok-b".into())));

    // 变更状态指纹灵敏变化
    let fp1 = payload_fingerprint(&team_b.id, "https://hub-b.example", &body_b);
    store.set_task_status(&t_b.task.id, devpulse_core::model::TaskStatus::Done).unwrap();
    let fp2 = payload_fingerprint(&team_b.id, "https://hub-b.example", &build_sync_body_for_space(&store, &team_b.id).unwrap());
    assert_ne!(fp1, fp2);

    std::fs::remove_dir_all(dir).unwrap();
}
