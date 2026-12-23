//! 自托管团队中心（devpulse-hub）客户端：鉴权、通用代理请求、任务状态后台同步。
//!
//! 只同步任务元数据（标题 / 状态 / 项目远端 / 最近活跃），不上传代码、会话内容与本机路径
//! （“同步状态、执行驻留、不搬资产”）。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use devpulse_core::Store;
use devpulse_core::model::{ItemKind, NewTask, TurnStatus};
use devpulse_runner::feishu::bot::resolve_project;
use devpulse_runner::{DispatchInput, Engine, EngineEvent, feishu::secrets::SecretVault};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Clone)]
pub struct HubClient {
    http: reqwest::Client,
    vault: Arc<SecretVault>,
}

#[derive(Serialize)]
pub struct HubState {
    pub url: Option<String>,
    pub connected: bool,
    pub share_tasks: bool,
    pub user: Option<Value>,
}

impl HubClient {
    pub fn token(&self, s: &Store) -> Result<Option<String>, String> {
        let url = s.meta_get("hub_url").map_err(|e| e.to_string())?;
        let v = self.vault.load()?;
        Ok(if v.hub_url == url && url.is_some() { v.hub_token.clone() } else { None })
    }

    pub fn set_token(&self, s: &mut Store, url: Option<&str>, token: Option<&str>) -> Result<(), String> {
        self.vault.update(|v| {
            v.hub_token = token.map(str::to_owned);
            v.hub_url = url.map(str::to_owned);
        })?;
        s.meta_set("hub_token", None).map_err(|e| e.to_string())
    }

    pub fn migrate(&self, s: &mut Store) -> Result<(), String> {
        if let Some(token) = s.meta_get("hub_token").map_err(|e| e.to_string())? {
            let url = s.meta_get("hub_url").map_err(|e| e.to_string())?;
            self.set_token(s, url.as_deref(), Some(&token))?;
        }
        Ok(())
    }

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

    pub fn state(&self, s: &Store) -> HubState {
        let url = s.meta_get("hub_url").ok().flatten();
        let token = self.token(s).ok().flatten();
        let user = s.meta_get("hub_user").ok().flatten().and_then(|u| serde_json::from_str(&u).ok());
        HubState { url, connected: token.is_some(), user, share_tasks: sharing(s) }
    }

    /// `kind`：`setup`（首个管理员）/ `login` / `register`（邀请码）。
    pub async fn auth(&self, url: &str, kind: &str, mut body: Value, device: &str) -> Result<(String, Value), String> {
        if !["setup", "login", "register"].contains(&kind) {
            return Err("未知鉴权方式".into());
        }
        let base = normalize(url)?;
        body["device"] = json!(device);
        let resp = self.http.post(format!("{base}/api/{kind}")).json(&body).send().await.map_err(net_err)?;
        let v = parse(resp).await?;
        let token = v.get("token").and_then(Value::as_str).ok_or("团队中心未返回令牌")?.to_string();
        Ok((token, v.get("user").cloned().unwrap_or(Value::Null)))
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

#[test]
fn migrate_legacy_hub_session_and_bind_to_origin() {
    let dir = std::env::temp_dir().join(devpulse_core::ids::new_id());
    let hub = HubClient::new(Arc::new(SecretVault::new(&dir)));
    let mut s = Store::open_in_memory().unwrap();
    s.meta_set("hub_url", Some("https://one")).unwrap();
    s.meta_set("hub_token", Some("legacy")).unwrap();
    hub.migrate(&mut s).unwrap();
    assert_eq!(s.meta_get("hub_token").unwrap(), None);
    assert_eq!(hub.token(&s).unwrap().as_deref(), Some("legacy"));
    assert!(sharing(&s));
    s.meta_set("hub_share_tasks", Some("0")).unwrap();
    assert!(!sharing(&s));
    s.meta_set("hub_url", Some("https://other")).unwrap();
    assert!(hub.token(&s).unwrap().is_none());
    hub.set_token(&mut s, None, None).unwrap();
    assert!(hub.vault.load().unwrap().hub_token.is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

fn sharing(s: &Store) -> bool {
    s.meta_get("hub_share_tasks").is_ok_and(|v| v.is_none_or(|v| v == "1"))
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
        return Err(v.get("error").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| format!("团队中心返回 {status}")));
    }
    Ok(v)
}

const MAX_SYNC_TASKS: usize = 500;

fn build_sync_body(s: &Store) -> Result<Value, String> {
    let projects = s.list_projects().map_err(|e| e.to_string())?;
    let local_tasks = s.list_local_tasks().map_err(|e| e.to_string())?;
    let tasks: Vec<Value> = local_tasks
        .into_iter()
        .filter(|t| !t.scratch && t.archived_at.is_none())
        .take(MAX_SYNC_TASKS)
        .map(|t| {
            let p = t.project_id.as_ref().and_then(|pid| projects.iter().find(|p| &p.project.id == pid));
            json!({
                "id": t.id,
                "title": t.title,
                "status": t.status,
                "archived": false,
                "project_name": p.map(|p| p.project.name.clone()),
                "project_remote": p.and_then(|p| p.project.remote_url.clone()),
                "last_activity_at": t.last_activity_at,
            })
        })
        .collect();
    Ok(json!({"device": s.device_id(), "tasks": tasks}))
}

fn payload_fingerprint(url: &str, body: &Value) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(url.as_bytes());
    h.update(b"\0");
    h.update(serde_json::to_vec(body).unwrap_or_default());
    h.finalize().into()
}

/// 后台每 20 秒把本机非临时、未归档任务的状态摘要推送到团队中心（读库失败跳过不误清空，无变化跳过重推）。
pub fn spawn_sync(engine: Arc<Engine>, hub: HubClient) {
    tauri::async_runtime::spawn(async move {
        let mut last_sent: Option<[u8; 32]> = None;
        loop {
            tokio::time::sleep(Duration::from_secs(20)).await;
            let payload = {
                let s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
                if !sharing(&s) {
                    last_sent = None;
                    continue;
                }
                let (Some(url), Some(token)) = (s.meta_get("hub_url").ok().flatten(), hub.token(&s).ok().flatten()) else {
                    last_sent = None;
                    continue;
                };
                match build_sync_body(&s) {
                    Ok(body) => (url, token, body),
                    Err(e) => {
                        eprintln!("[hub-sync] skip tick due to local store read error: {e}");
                        continue;
                    }
                }
            };
            let (url, token, body) = payload;
            let fp = payload_fingerprint(&url, &body);
            if last_sent == Some(fp) {
                continue;
            }
            if hub.request(&url, &token, "POST", "/api/tasks/sync", Some(body)).await.is_ok() {
                last_sent = Some(fp);
            }
        }
    });
}

struct ActiveHubDispatch {
    dispatch_id: String,
    hub_url: String,
    hub_token: String,
    project_name: Option<String>,
    latest_reply: String,
}

/// 团队版飞书派活本地桥接器：
/// - 轮询 Hub `GET /api/feishu/dispatches/pending` 领取派发给本人的团队飞书任务；
/// - 在本机隔离工作区调用 `Engine` 执行（零代码上传 Hub）；
/// - 监听 `EngineEvent` 把审批请求与执行结果摘要回传给 Hub，由 Hub 更新/回复飞书卡片。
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
                    .remove(&entry.dispatch_id);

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
                self.poll_once().await;
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
    }

    async fn poll_once(&self) {
        let (url, token, device_id) = {
            let s = self.engine.store().lock().unwrap_or_else(|e| e.into_inner());
            let (Some(url), Some(token)) = (s.meta_get("hub_url").ok().flatten(), self.hub.token(&s).ok().flatten()) else {
                return;
            };
            (url, token, s.device_id().to_string())
        };

        let Ok(resp) = self
            .hub
            .request(&url, &token, "GET", "/api/feishu/dispatches/pending", None)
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
                if !self
                    .applied_approvals
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(aid.to_string())
                {
                    continue;
                }
                let _ = self.engine.respond_approval(aid, dec).await;
                let _ = self
                    .hub
                    .request(
                        &url,
                        &token,
                        "DELETE",
                        &format!("/api/feishu/dispatches/{did}/approvals/{aid}"),
                        None,
                    )
                    .await;
            }
        }

        // 2. 领取待执行的团队飞书派活任务
        let Some(dispatches) = resp.get("dispatches").and_then(Value::as_array) else {
            return;
        };
        for item in dispatches {
            let Some(did) = item.get("id").and_then(Value::as_str).map(str::to_string) else {
                continue;
            };
            if !self
                .inflight_dispatches
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(did.clone())
            {
                continue;
            }
            let prompt = item.get("prompt").and_then(Value::as_str).unwrap_or("").to_string();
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

            let (projects, default_pid) = {
                let s = self.engine.store().lock().unwrap_or_else(|e| e.into_inner());
                let ps = s.list_projects().unwrap_or_default();
                let dp = s.meta_get("feishu_bot_default_project_id").ok().flatten();
                (ps, dp)
            };

            let resolved_proj = match resolve_project(&projects, project_hint.as_deref(), default_pid.as_deref()) {
                Ok(p) => p,
                Err(err_msg) => {
                    // 先领取再立即回传项目不匹配错误卡片
                    let _ = self
                        .hub
                        .request(
                            &url,
                            &token,
                            "POST",
                            &format!("/api/feishu/dispatches/{did}/claim"),
                            Some(json!({ "device": device_id, "task_title": title_preview })),
                        )
                        .await;
                    let _ = self
                        .hub
                        .request(
                            &url,
                            &token,
                            "POST",
                            &format!("/api/feishu/dispatches/{did}/result"),
                            Some(json!({ "status": "failed", "task_title": title_preview, "summary": err_msg })),
                        )
                        .await;
                    self.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&did);
                    continue;
                }
            };

            let proj_name = resolved_proj.as_ref().map(|p| p.project.name.clone());
            // 先原子领取，避免多设备双跑
            let claim_res = self
                .hub
                .request(
                    &url,
                    &token,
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
                self.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&did);
                continue;
            }

            // 续接原任务或创建新任务
            let can_reuse = !force_new
                && project_hint.is_none()
                && parent_task_id.as_deref().is_some_and(|tid| {
                    self.engine
                        .store()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_task(tid)
                        .is_ok_and(|t| t.archived_at.is_none())
                });

            if can_reuse && let Some(tid) = parent_task_id {
                self.active.lock().unwrap_or_else(|e| e.into_inner()).insert(
                    tid.clone(),
                    ActiveHubDispatch {
                        dispatch_id: did.clone(),
                        hub_url: url.clone(),
                        hub_token: token.clone(),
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
                    self.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&did);
                    let _ = self
                        .hub
                        .request(
                            &url,
                            &token,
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
                            dispatch_id: did,
                            hub_url: url.clone(),
                            hub_token: token.clone(),
                            project_name: proj_name,
                            latest_reply: String::new(),
                        },
                    );
                }
                Err(e) => {
                    self.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&did);
                    let _ = self
                        .hub
                        .request(
                            &url,
                            &token,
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
fn sync_body_filters_archived_and_scratch_and_fingerprints_changes() {
    use devpulse_core::model::NewTask;
    let mut store = Store::open_in_memory().unwrap();
    let p = store.add_project("demo", "/tmp/demo", Some("https://example.org/demo.git")).unwrap();
    let t_active = store
        .create_task(&NewTask { title: Some("active".into()), project_id: Some(p.project.id.clone()), ..Default::default() })
        .unwrap();
    let t_arch = store
        .create_task(&NewTask { title: Some("archived".into()), project_id: Some(p.project.id.clone()), ..Default::default() })
        .unwrap();
    store.set_task_archived(&t_arch.task.id, true).unwrap();
    let _t_scratch = store.create_task(&NewTask { scratch: true, title: Some("tmp".into()), ..Default::default() }).unwrap();

    let body1 = build_sync_body(&store).unwrap();
    let tasks = body1["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["id"], t_active.task.id);

    let fp1 = payload_fingerprint("https://hub.example", &body1);
    let fp2 = payload_fingerprint("https://hub.example", &build_sync_body(&store).unwrap());
    assert_eq!(fp1, fp2);

    store.set_task_status(&t_active.task.id, devpulse_core::model::TaskStatus::Done).unwrap();
    let fp3 = payload_fingerprint("https://hub.example", &build_sync_body(&store).unwrap());
    assert_ne!(fp1, fp3);
}
