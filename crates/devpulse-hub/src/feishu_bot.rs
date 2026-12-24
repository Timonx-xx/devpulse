//! 团队版 DevPulse Hub 飞书中心长连接与派活引擎：
//! - 管理员扫码一步创建团队自建应用（无需配置公网回调 URL / AES 密钥）或复用已有应用开启中心长连接
//! - Hub 维护唯一中心 WebSocket 长连接，接收群聊 `@机器人` / 单聊消息与卡片审批回调
//! - 按 `feishu_member_bindings` 路由到对应团队成员的在线桌面端本地执行（零代码上传 Hub）
//! - 受理加 `GLANCE`（👀）并回发蓝色进展卡，桌面端回传结果后自动原位改卡 / 围栏分片发卡片，并支持卡片按钮审批

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use devpulse_core::ids::{new_id, now_ms};
use devpulse_feishu::api::FeishuBotApi;
use devpulse_feishu::card::{CardOut, CardTemplate, analysis_result_card, approval_card, task_result_card};
use devpulse_feishu::{analysis_needs_more_info, is_confirm_execute_reply, is_direct_execute_prompt, strip_direct_execute_prefix};
use devpulse_feishu::register::{
    PollOutcome, RegisterConfig, RegistrationSession, begin_registration, manual_setup_guide,
    poll_registration_once,
};
use devpulse_feishu::ws::{BoxFuture, EventHandler, InboundCardAction, InboundEvent, InboundMessage, run_long_connection};
use devpulse_feishu::{BotStatusSnapshot, Brand, ChatKind, ChatPlace};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::feishu::{AAD_APP_SECRET, load_stored_config};
use crate::{ApiError, ApiResult, Hub, bad, push_event, require_admin};

const MAX_EVENT_AGE_MS: i64 = 24 * 3600 * 1000;

struct HubBotInner {
    shutdown_tx: Option<watch::Sender<bool>>,
    status_rx: watch::Receiver<BotStatusSnapshot>,
    api: Option<FeishuBotApi>,
    qr_session: Option<(String, RegistrationSession)>,
    pending_welcome_open_id: Option<String>,
}

/// 挂载在 `Hub` 上的中心长连接状态机。
#[derive(Clone)]
pub struct HubFeishuBot {
    http: reqwest::Client,
    inner: Arc<Mutex<HubBotInner>>,
}

impl HubFeishuBot {
    pub fn new() -> Self {
        let (_tx, rx) = watch::channel(BotStatusSnapshot::default());
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .expect("hub feishu bot http client"),
            inner: Arc::new(Mutex::new(HubBotInner {
                shutdown_tx: None,
                status_rx: rx,
                api: None,
                qr_session: None,
                pending_welcome_open_id: None,
            })),
        }
    }

    pub fn status(&self) -> BotStatusSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .status_rx
            .borrow()
            .clone()
    }

    pub fn current_api(&self) -> Option<FeishuBotApi> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .api
            .clone()
    }

    #[cfg(test)]
    pub fn set_api_for_test(&self, api: FeishuBotApi) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .api = Some(api);
    }

    pub fn shutdown(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = g.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        g.api = None;
    }

    /// 按数据库当前配置热启停中心 WebSocket 长连接（非 tokio 运行时上下文调用安全跳过）。
    pub fn sync_connection(&self, hub: &Hub) {
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(tx) = g.shutdown_tx.take() {
                let _ = tx.send(true);
            }
            g.api = None;
        }

        let (ws_enabled, app_id, app_secret, brand) = {
            let db = hub.db();
            let closed: bool = db
                .query_row("SELECT EXISTS(SELECT 1 FROM team_closure)", [], |r| r.get(0))
                .unwrap_or(false);
            if closed {
                return;
            }
            let Ok(stored) = load_stored_config(&db) else {
                return;
            };
            let secret = stored
                .app_secret_enc
                .as_deref()
                .and_then(|enc| hub.cipher.decrypt(AAD_APP_SECRET, enc).ok());
            (stored.ws_enabled, stored.app_id, secret, Brand::parse(&stored.brand))
        };

        if !ws_enabled || app_id.trim().is_empty() || app_secret.as_deref().is_none_or(str::is_empty) {
            let (_tx, rx) = watch::channel(BotStatusSnapshot {
                brand,
                ..Default::default()
            });
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).status_rx = rx;
            return;
        }

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };

        let api = FeishuBotApi::new(app_id, app_secret.unwrap_or_default(), brand);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (status_tx, status_rx) = watch::channel(BotStatusSnapshot {
            brand,
            ..Default::default()
        });
        {
            let stx = status_tx.clone();
            api.set_send_error_callback(move |err| {
                stx.send_modify(|s| match err {
                    Some((msg, at)) => {
                        s.last_send_error = Some(msg);
                        s.last_send_error_at = Some(at);
                    }
                    None => {
                        s.last_send_error = None;
                        s.last_send_error_at = None;
                    }
                });
            });
        }
        {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            g.shutdown_tx = Some(shutdown_tx);
            g.status_rx = status_rx;
            g.api = Some(api.clone());
        }

        let handler: Arc<dyn EventHandler> = Arc::new(HubBotHandler {
            hub: hub.clone(),
            api: api.clone(),
        });
        handle.spawn(run_long_connection(api, handler, status_tx, shutdown_rx));
    }
}

struct HubBotHandler {
    hub: Hub,
    api: FeishuBotApi,
}

impl EventHandler for HubBotHandler {
    fn on_connected(&self, _bot_open_id: &str, _bot_name: &str) -> BoxFuture<'_, ()> {
        let hub = self.hub.clone();
        let api = self.api.clone();
        Box::pin(async move {
            let welcome = hub
                .bot
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pending_welcome_open_id
                .take();
            if let Some(oid) = welcome {
                let place = ChatPlace { id: oid, kind: ChatKind::Dm, name: None };
                let console_url = api.app_console_url();
                let card = CardOut {
                    title: Some("DevPulse 团队中心长连接已就绪".into()),
                    template: CardTemplate::Green,
                    markdown: format!(
                        "团队飞书自建应用已通过扫码创建并建立中心长连接！扫码创建的自建应用默认**可用范围仅创建者**，未开放前无法拉入团队群。\n\n**下一步清单（完成即可拉群使用）：**\n1. 前往开放平台将「可用范围」改为**全部成员**或**指定部门**并**发布版本**：[打开版本管理与发布]({console_url})\n2. 把机器人拉入目标团队飞书群\n3. 在群里 `@机器人 /help`（或 `@机器人 #项目名 提单 …`）测试"
                    ),
                    ..Default::default()
                };
                let _ = api.send_card(&place, None, &card).await;
            }
        })
    }

    fn on_event(&self, event: InboundEvent) -> BoxFuture<'_, Option<Value>> {
        let hub = self.hub.clone();
        let api = self.api.clone();
        Box::pin(async move {
            match event {
                InboundEvent::Message(msg) => {
                    handle_hub_message(&hub, &api, msg).await;
                    None
                }
                InboundEvent::CardAction(action) => handle_hub_card_action(&hub, &api, action).await,
                InboundEvent::BotAdded { .. } | InboundEvent::BotDeleted { .. } => None,
            }
        })
    }
}

// ---------------------------------------------------------------- REST 接口

pub async fn status(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    let stored = load_stored_config(&db)?;
    let mut st = db.prepare(
        "SELECT d.id, d.target_user_id, COALESCE(u.display_name, '已注销成员'), d.sender_name,
                d.chat_type, d.chat_name, d.project_hint, d.prompt, d.status, d.task_title,
                d.branch, d.created_at, d.updated_at, d.project_id, hp.name
         FROM feishu_dispatches d
         LEFT JOIN users u ON u.id = d.target_user_id
         LEFT JOIN hub_projects hp ON hp.id = d.project_id
         WHERE (?1 = 'admin' OR (d.target_user_id = ?2
                AND (d.project_id IS NULL OR EXISTS(SELECT 1 FROM hub_projects p WHERE p.id=d.project_id AND p.archived_at IS NULL AND (p.visibility='team' OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?2))))))
         ORDER BY d.created_at DESC
         LIMIT 20",
    )?;
    let dispatches: Vec<Value> = st
        .query_map(params![user.role, user.id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "target_user_id": r.get::<_, String>(1)?,
                "target_user_name": r.get::<_, String>(2)?,
                "sender_name": r.get::<_, Option<String>>(3)?,
                "chat_type": r.get::<_, String>(4)?,
                "chat_name": r.get::<_, Option<String>>(5)?,
                "project_hint": r.get::<_, Option<String>>(6)?,
                "prompt": r.get::<_, String>(7)?,
                "status": r.get::<_, String>(8)?,
                "task_title": r.get::<_, Option<String>>(9)?,
                "branch": r.get::<_, Option<String>>(10)?,
                "created_at": r.get::<_, i64>(11)?,
                "updated_at": r.get::<_, i64>(12)?,
                "project_id": r.get::<_, Option<String>>(13)?,
                "project_name": r.get::<_, Option<String>>(14)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({
        "status": hub.bot.status(),
        "ws_enabled": stored.ws_enabled,
        "brand": stored.brand,
        "capabilities": stored.capabilities(),
        "manual_guide": manual_setup_guide(),
        "dispatches": dispatches,
    })))
}

#[derive(Deserialize, Default)]
pub struct BeginQrReq {
    #[serde(default)]
    pub brand: Option<Brand>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub desc: Option<String>,
}

pub async fn qr_register_begin(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<BeginQrReq>,
) -> ApiResult {
    let actor = {
        let db = hub.db();
        let u = hub.auth_db(&db, &headers)?;
        require_admin(&u)?;
        u
    };
    let cfg = RegisterConfig {
        brand: req.brand.unwrap_or(Brand::Feishu),
        accounts_base: None,
        name: req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("DevPulse 团队派活助手")
            .to_string(),
        desc: req
            .desc
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("DevPulse 团队中心飞书长连接派活与卡片回复机器人")
            .to_string(),
    };
    let sess = begin_registration(&hub.bot.http, cfg)
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, e))?;
    let view = sess.view();
    hub.bot
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .qr_session = Some((actor.id, sess));
    Ok(Json(json!({ "registration": view })))
}

#[derive(Deserialize)]
pub struct PollQrReq {
    pub session_id: String,
}

pub async fn qr_register_poll(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<PollQrReq>,
) -> ApiResult {
    let actor = {
        let db = hub.db();
        let u = hub.auth_db(&db, &headers)?;
        require_admin(&u)?;
        u
    };

    let mut sess = {
        let mut g = hub.bot.inner.lock().unwrap_or_else(|e| e.into_inner());
        match g.qr_session.take() {
            Some((uid, s)) if uid == actor.id && s.session_id == req.session_id => s,
            Some(other) => {
                g.qr_session = Some(other);
                return Err(bad("扫码会话无效或已更换，请重新生成二维码"));
            }
            None => return Err(bad("没有进行中的扫码会话")),
        }
    };

    match poll_registration_once(&hub.bot.http, &mut sess).await {
        PollOutcome::Pending { interval_secs, brand } => {
            hub.bot
                .inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .qr_session = Some((actor.id, sess));
            Ok(Json(json!({
                "status": "pending",
                "interval_secs": interval_secs,
                "brand": brand,
            })))
        }
        PollOutcome::Completed(creds) => {
            let app_secret_enc = hub
                .cipher
                .encrypt(AAD_APP_SECRET, &creds.app_secret)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let now = now_ms();
            let (view, caps) = {
                let mut conn = hub.db();
                let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let existing = load_stored_config(&tx)?;
                tx.execute(
                    "INSERT INTO feishu_config(id, app_id, app_secret_enc, verification_token_enc, encrypt_key_enc, ws_enabled, brand, updated_by, updated_at)
                     VALUES (1, ?1, ?2, ?3, ?4, 1, ?5, ?6, ?7)
                     ON CONFLICT(id) DO UPDATE SET
                       app_id = excluded.app_id,
                       app_secret_enc = excluded.app_secret_enc,
                       ws_enabled = 1,
                       brand = excluded.brand,
                       updated_by = excluded.updated_by,
                       updated_at = excluded.updated_at",
                    params![
                        creds.app_id,
                        app_secret_enc,
                        existing.verification_token_enc,
                        existing.encrypt_key_enc,
                        creds.brand.as_str(),
                        actor.id,
                        now
                    ],
                )?;

                // 若扫码人返回了 open_id 且尚未被其他成员占用，顺带绑定到扫码管理员账号
                if let Some(ref oid) = creds.owner_open_id {
                    let taken: Option<String> = tx
                        .query_row("SELECT user_id FROM feishu_member_bindings WHERE open_id=?1", [oid], |r| r.get(0))
                        .optional()?;
                    if taken.is_none() || taken.as_deref() == Some(actor.id.as_str()) {
                        let fname = creds.owner_name.as_deref().unwrap_or(&actor.display_name);
                        tx.execute(
                            "INSERT INTO feishu_member_bindings(user_id,open_id,union_id,tenant_key,feishu_name,avatar_url,bound_at,updated_at)
                             VALUES (?1,?2,NULL,NULL,?3,NULL,?4,?4)
                             ON CONFLICT(user_id) DO UPDATE SET open_id=excluded.open_id, feishu_name=excluded.feishu_name, updated_at=excluded.updated_at",
                            params![actor.id, oid, fname, now],
                        )?;
                    }
                }
                let stored = load_stored_config(&tx)?;
                let v = stored.view(hub.cipher.backend_name());
                let c = stored.capabilities();
                tx.commit()?;
                (v, c)
            };

            if let Some(oid) = creds.owner_open_id {
                hub.bot
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pending_welcome_open_id = Some(oid);
            }
            hub.sync_feishu_ws();
            Ok(Json(json!({
                "status": "completed",
                "brand": creds.brand,
                "message": "团队飞书自建应用已创建并启动中心长连接；扫码应用默认可用范围仅创建者，请按页面下一步清单在开放平台修改可用范围并发布版本后再拉群使用",
                "config": view,
                "capabilities": caps,
            })))
        }
        PollOutcome::Expired => Ok(Json(json!({
            "status": "expired",
            "message": "二维码已过期，请重新生成",
        }))),
        PollOutcome::Denied => Ok(Json(json!({
            "status": "denied",
            "message": "扫码操作已取消",
        }))),
        PollOutcome::Error(msg) => Ok(Json(json!({
            "status": "error",
            "message": msg,
        }))),
    }
}

pub async fn qr_register_cancel(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    let actor = hub.auth_db(&db, &headers)?;
    require_admin(&actor)?;
    hub.bot
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .qr_session = None;
    Ok(Json(json!({ "ok": true })))
}

pub async fn reconnect(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    {
        let db = hub.db();
        let actor = hub.auth_db(&db, &headers)?;
        require_admin(&actor)?;
    }
    hub.sync_feishu_ws();
    Ok(Json(json!({ "ok": true, "status": hub.bot.status() })))
}

/// 桌面端拉取派发给当前登录成员的待领取飞书任务及已决审批。
pub async fn pending_dispatches(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    let mut st = db.prepare(
        "SELECT id, sender_open_id, sender_name, chat_id, chat_type, chat_name,
                message_id, parent_id, parent_task_id, project_hint, force_new, prompt, created_at, project_id, mode
         FROM feishu_dispatches
         WHERE target_user_id = ?1 AND status = 'queued'
           AND (project_id IS NULL OR EXISTS(SELECT 1 FROM hub_projects p WHERE p.id=project_id AND p.archived_at IS NULL AND (p.visibility='team' OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?1))))
         ORDER BY created_at ASC
         LIMIT 20",
    )?;
    let dispatches: Vec<Value> = st
        .query_map([&user.id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "sender_open_id": r.get::<_, String>(1)?,
                "sender_name": r.get::<_, Option<String>>(2)?,
                "chat_id": r.get::<_, String>(3)?,
                "chat_type": r.get::<_, String>(4)?,
                "chat_name": r.get::<_, Option<String>>(5)?,
                "message_id": r.get::<_, String>(6)?,
                "parent_id": r.get::<_, Option<String>>(7)?,
                "parent_task_id": r.get::<_, Option<String>>(8)?,
                "project_hint": r.get::<_, Option<String>>(9)?,
                "force_new": r.get::<_, i64>(10)? != 0,
                "prompt": r.get::<_, String>(11)?,
                "created_at": r.get::<_, i64>(12)?,
                "project_id": r.get::<_, Option<String>>(13)?,
                "mode": r.get::<_, String>(14)?,
            }))
        })?
        .collect::<Result<_, _>>()?;

    let mut ast = db.prepare(
        "SELECT dispatch_id, approval_id, decision, decided_at
         FROM feishu_dispatch_approvals
         WHERE target_user_id = ?1 AND decision IS NOT NULL
         ORDER BY decided_at ASC
         LIMIT 50",
    )?;
    let decided_approvals: Vec<Value> = ast
        .query_map([&user.id], |r| {
            Ok(json!({
                "dispatch_id": r.get::<_, String>(0)?,
                "approval_id": r.get::<_, String>(1)?,
                "decision": r.get::<_, String>(2)?,
                "decided_at": r.get::<_, i64>(3)?,
            }))
        })?
        .collect::<Result<_, _>>()?;

    let mut act_st = db.prepare(
        "SELECT dispatch_id, task_id, decision, decided_at
         FROM feishu_dispatch_actions
         WHERE target_user_id = ?1 AND decision = 'cancel'
         ORDER BY decided_at ASC
         LIMIT 50",
    )?;
    let decided_actions: Vec<Value> = act_st
        .query_map([&user.id], |r| {
            Ok(json!({
                "dispatch_id": r.get::<_, String>(0)?,
                "task_id": r.get::<_, Option<String>>(1)?,
                "decision": r.get::<_, String>(2)?,
                "decided_at": r.get::<_, i64>(3)?,
            }))
        })?
        .collect::<Result<_, _>>()?;

    Ok(Json(json!({
        "dispatches": dispatches,
        "decided_approvals": decided_approvals,
        "decided_actions": decided_actions,
    })))
}

#[derive(Deserialize, Default)]
pub struct ClaimDispatchReq {
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub task_title: Option<String>,
    #[serde(default)]
    pub project_name: Option<String>,
}

/// 成员设备原子领取飞书派活任务（防止多设备重复执行）。
pub async fn claim_dispatch(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<ClaimDispatchReq>,
) -> ApiResult {
    let (user_name, chat_id, chat_type, reply_card_id, prompt, mode) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let user = hub.auth_db(&tx, &headers)?;
        let row: Option<(String, String, String, Option<String>, String, String, String)> = tx
            .query_row(
                "SELECT target_user_id, chat_id, chat_type, reply_card_id, prompt, status, mode
                 FROM feishu_dispatches WHERE id = ?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .optional()?;
        let Some((target_uid, chat_id, chat_type, reply_card_id, prompt, status, mode)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "派活任务不存在".into()));
        };
        if target_uid != user.id {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权领取他人派活任务".into()));
        }
        if status != "queued" {
            return Err(ApiError(StatusCode::CONFLICT, "该派活任务已被其他设备领取".into()));
        }
        let now = now_ms();
        tx.execute(
            "UPDATE feishu_dispatches
             SET status='running', claimed_device=?1, task_id=?2, task_title=?3, updated_at=?4
             WHERE id=?5 AND status='queued'",
            params![req.device, req.task_id, req.task_title, now, id],
        )?;
        tx.commit()?;
        (user.display_name, chat_id, chat_type, reply_card_id, prompt, mode)
    };

    if let (Some(api), Some(card_mid)) = (hub.bot.current_api(), reply_card_id.filter(|s| !s.is_empty())) {
        let place = ChatPlace {
            id: chat_id,
            kind: ChatKind::parse(&chat_type),
            name: None,
        };
        let proj = req
            .project_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|p| format!(" · 项目 `{p}`"))
            .unwrap_or_default();
        let is_analysis = mode != "execute";
        let card = CardOut {
            title: Some(if is_analysis {
                format!("只读分析中 · {user_name}{proj}")
            } else {
                format!("执行中 · {user_name}{proj}")
            }),
            template: CardTemplate::Blue,
            markdown: if is_analysis {
                format!(
                    "{}\n\n<font color='grey'>{} 的桌面端已领取，正在本机只读分析定位（不修改任何文件）…</font>",
                    truncate_preview(&prompt, 160),
                    user_name
                )
            } else {
                format!(
                    "{}\n\n<font color='grey'>{} 的桌面端已领取并在本机隔离工作区执行中…</font>",
                    truncate_preview(&prompt, 160),
                    user_name
                )
            },
            ..Default::default()
        };
        let _ = api.update_card(&place, &card_mid, &card).await;
    }

    Ok(Json(json!({ "ok": true, "id": id })))
}

#[derive(Deserialize)]
pub struct DispatchResultReq {
    pub status: String,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub task_title: Option<String>,
    #[serde(default)]
    pub project_name: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub summary: String,
}

/// 成员设备回传本地执行摘要 -> Hub 通过飞书卡片 JSON 2.0 通知原群/单聊。
pub async fn report_result(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<DispatchResultReq>,
) -> ApiResult {
    let norm_status = match req.status.as_str() {
        "completed" => "completed",
        "failed" => "failed",
        "interrupted" | "stopped" => "interrupted",
        "analysis_ready" => "analysis_ready",
        "needs_info" => "needs_info",
        _ => return Err(bad("未知结束状态")),
    };
    let is_analysis_done = matches!(norm_status, "analysis_ready" | "needs_info");
    let db_status = if is_analysis_done { "awaiting_confirm" } else { norm_status };

    let (user_id, authorized_open_id, chat_id, chat_type, message_id, reply_card_id, fallback_title) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let user = hub.auth_db(&tx, &headers)?;
        let row: Option<(String, String, String, String, Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT target_user_id, chat_id, chat_type, message_id, reply_card_id, task_title
                 FROM feishu_dispatches WHERE id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        let Some((target_uid, chat_id, chat_type, message_id, reply_card_id, existing_title)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "派活任务不存在".into()));
        };
        if target_uid != user.id {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权更新他人派活任务".into()));
        }
        let open_id: String = tx
            .query_row("SELECT open_id FROM feishu_member_bindings WHERE user_id=?1", [&user.id], |r| r.get(0))
            .optional()?
            .unwrap_or_default();
        let now = now_ms();
        let title = req
            .task_title
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(existing_title.as_deref())
            .unwrap_or("DevPulse 任务")
            .to_string();
        tx.execute(
            "UPDATE feishu_dispatches
             SET status=?1, task_id=COALESCE(?2, task_id), task_title=?3, branch=?4, agent=?5,
                 result_summary=?6, updated_at=?7
             WHERE id=?8",
            params![
                db_status,
                req.task_id,
                title,
                req.branch,
                req.agent,
                req.summary,
                now,
                id
            ],
        )?;
        // 任务结束或新一轮分析完成时清理旧审批与旧确认按钮
        tx.execute("DELETE FROM feishu_dispatch_approvals WHERE dispatch_id=?1", [&id])?;
        tx.execute("DELETE FROM feishu_dispatch_actions WHERE dispatch_id=?1", [&id])?;
        tx.commit()?;
        (user.id, open_id, chat_id, chat_type, message_id, reply_card_id, title)
    };

    let mut card_replied = false;
    if is_analysis_done {
        let exec_tok = random_token("hexec");
        let cancel_tok = random_token("hcan");
        let needs_info = norm_status == "needs_info" || analysis_needs_more_info(&req.summary);
        let card = analysis_result_card(
            &fallback_title,
            req.project_name.as_deref(),
            req.branch.as_deref(),
            req.agent.as_deref(),
            &req.summary,
            needs_info,
            exec_tok.clone(),
            cancel_tok.clone(),
        );
        let mut final_card_mid = reply_card_id.clone().unwrap_or_default();
        if let Some(api) = hub.bot.current_api() {
            let place = ChatPlace {
                id: chat_id,
                kind: ChatKind::parse(&chat_type),
                name: None,
            };
            if card.markdown.len() <= devpulse_feishu::card::MAX_CARD_MARKDOWN_BYTES
                && let Some(card_mid) = reply_card_id.as_deref().filter(|s| !s.is_empty())
                && api.update_card(&place, card_mid, &card).await.is_ok()
            {
                final_card_mid = card_mid.to_string();
                card_replied = true;
            }
            if !card_replied
                && let Ok(new_mid) = api.send_card(&place, Some(&message_id), &card).await
            {
                final_card_mid = new_mid.clone();
                let _ = hub.db().execute(
                    "UPDATE feishu_dispatches SET reply_card_id=?1 WHERE id=?2",
                    params![new_mid, id],
                );
                card_replied = true;
            }
        }
        let _ = hub.db().execute(
            "INSERT INTO feishu_dispatch_actions
             (token_execute, token_cancel, dispatch_id, task_id, target_user_id, authorized_open_id,
              task_title, project_name, branch, agent, summary, card_message_id, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![
                exec_tok,
                cancel_tok,
                id,
                req.task_id,
                user_id,
                authorized_open_id,
                fallback_title,
                req.project_name,
                req.branch,
                req.agent,
                req.summary,
                final_card_mid,
                now_ms()
            ],
        );
        return Ok(Json(json!({ "ok": true, "card_replied": card_replied, "status": db_status })));
    }

    if let Some(api) = hub.bot.current_api() {
        let place = ChatPlace {
            id: chat_id,
            kind: ChatKind::parse(&chat_type),
            name: None,
        };
        let card = task_result_card(
            norm_status,
            &fallback_title,
            req.project_name.as_deref(),
            req.branch.as_deref(),
            req.agent.as_deref(),
            &req.summary,
        );
        // 短结果优先原位更新进展卡；超长结果分片引用回复原消息
        if card.markdown.len() <= devpulse_feishu::card::MAX_CARD_MARKDOWN_BYTES
            && let Some(card_mid) = reply_card_id.as_deref().filter(|s| !s.is_empty())
            && api.update_card(&place, card_mid, &card).await.is_ok()
        {
            card_replied = true;
        }
        if !card_replied
            && let Ok(new_mid) = api.send_card(&place, Some(&message_id), &card).await
        {
            let _ = hub.db().execute(
                "UPDATE feishu_dispatches SET reply_card_id=?1 WHERE id=?2",
                params![new_mid, id],
            );
            card_replied = true;
        }
    }

    Ok(Json(json!({ "ok": true, "card_replied": card_replied })))
}

#[derive(Deserialize)]
pub struct DispatchApprovalReq {
    pub approval_id: String,
    #[serde(default)]
    pub task_title: Option<String>,
    pub action_desc: String,
}

/// 成员设备上报审批请求 -> Hub 向原飞书会话发出橙色审批卡片（仅执行成员本人可点）。
pub async fn post_approval(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<DispatchApprovalReq>,
) -> ApiResult {
    let (user_id, authorized_open_id, chat_id, chat_type, message_id, task_title) = {
        let db = hub.db();
        let user = hub.auth_db(&db, &headers)?;
        let row: Option<(String, String, String, String, Option<String>)> = db
            .query_row(
                "SELECT target_user_id, chat_id, chat_type, message_id, task_title
                 FROM feishu_dispatches WHERE id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((target_uid, chat_id, chat_type, message_id, existing_title)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "派活任务不存在".into()));
        };
        if target_uid != user.id {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权操作他人派活任务".into()));
        }
        let open_id: String = db
            .query_row(
                "SELECT open_id FROM feishu_member_bindings WHERE user_id=?1",
                [&user.id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or_default();
        let title = req
            .task_title
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(existing_title.as_deref())
            .unwrap_or("DevPulse 任务")
            .to_string();
        (user.id, open_id, chat_id, chat_type, message_id, title)
    };

    let Some(api) = hub.bot.current_api() else {
        return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE, "中心飞书长连接未启动".into()));
    };
    let allow_tok = random_token("hapv");
    let deny_tok = random_token("hdny");
    let place = ChatPlace {
        id: chat_id,
        kind: ChatKind::parse(&chat_type),
        name: None,
    };
    let card = approval_card(&task_title, &req.action_desc, allow_tok.clone(), deny_tok.clone());
    let card_mid = api
        .send_card(&place, Some(&message_id), &card)
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("发送飞书审批卡片失败：{e}")))?;

    hub.db().execute(
        "INSERT INTO feishu_dispatch_approvals
         (token_allow, token_deny, dispatch_id, approval_id, target_user_id, authorized_open_id, task_title, action_desc, card_message_id, created_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![
            allow_tok,
            deny_tok,
            id,
            req.approval_id,
            user_id,
            authorized_open_id,
            task_title,
            req.action_desc,
            card_mid,
            now_ms()
        ],
    )?;

    Ok(Json(json!({ "ok": true, "card_message_id": card_mid })))
}

/// 确认桌面端已消费审批决定（删除已处理审批行）。
pub async fn ack_approval(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path((id, approval_id)): Path<(String, String)>,
) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    db.execute(
        "DELETE FROM feishu_dispatch_approvals WHERE dispatch_id=?1 AND approval_id=?2 AND target_user_id=?3",
        params![id, approval_id, user.id],
    )?;
    Ok(Json(json!({ "ok": true })))
}

/// 确认桌面端已消费分析卡片取消动作。
pub async fn ack_action(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    db.execute(
        "DELETE FROM feishu_dispatch_actions WHERE dispatch_id=?1 AND target_user_id=?2",
        params![id, user.id],
    )?;
    Ok(Json(json!({ "ok": true })))
}

// ---------------------------------------------------------------- 长连接消息与卡片回调处理

#[cfg(test)]
pub(crate) async fn handle_hub_message_for_test(hub: &Hub, api: &FeishuBotApi, msg: InboundMessage) {
    handle_hub_message(hub, api, msg).await;
}

async fn handle_hub_message(hub: &Hub, api: &FeishuBotApi, msg: InboundMessage) {
    if msg.from_self || now_ms().saturating_sub(msg.create_time_ms) > MAX_EVENT_AGE_MS {
        return;
    }
    if msg.place.kind == ChatKind::Group && !msg.mentions_bot && !msg.reply_to_bot {
        return;
    }

    // 幂等去重
    {
        let db = hub.db();
        let dedup_id = if !msg.event_id.is_empty() {
            msg.event_id.as_str()
        } else {
            msg.message_id.as_str()
        };
        let inserted = db
            .execute(
                "INSERT OR IGNORE INTO feishu_webhook_events(event_id,event_type,doc_token,received_at) VALUES (?1,'im.message.receive_v1',?2,?3)",
                params![dedup_id, msg.message_id, now_ms()],
            )
            .unwrap_or(0);
        if inserted == 0 {
            return;
        }
    }

    let trimmed = msg.text.trim();
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "/help" | "help" | "帮助") {
        let card = CardOut {
            title: Some("DevPulse 团队飞书派活与提单指南".into()),
            template: CardTemplate::Blue,
            markdown: [
                "- **非开发提单（无需 DevPulse 账号）**：`@机器人 #项目名 提单 <问题描述>`（也支持 `报bug` / `需求` / `/intake`；同时 `@某成员` 可直接指派，未 `@` 则进入项目待认领池）",
                "- **单聊直接发消息**：派活给你自己已绑定飞书的 DevPulse 桌面端",
                "- **群聊 `@机器人 任务描述`**：派活给发消息本人，或 `@机器人 @某成员 任务描述` 派活给指定已绑定成员",
                "- **指定项目**：`#项目名 任务描述` 或 `/new #项目名 任务描述`",
                "- **引用回复机器人卡片**：自动续接同一任务线程",
                "- **查询待办胶囊**：`/pool` 或 `/tasks` 查看你的待处理协作胶囊与待认领池事项",
            ]
            .join("\n"),
            ..Default::default()
        };
        let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        return;
    }

    // M3 非开发提单流：优先于成员身份校验，产品/测试/运营无需 DevPulse 账号即可提单入飞书多维表与待认领池
    if let Some(intake) = crate::feishu_sync::parse_intake_command(trimmed) {
        handle_intake_message(hub, api, &msg, &intake).await;
        return;
    }

    // 解析目标成员与续接任务上下文
    let resolved = resolve_team_target(hub, &msg);
    let Some((target_uid, target_name, parent_task_id)) = resolved else {
        let card = CardOut {
            title: Some("尚未绑定团队飞书账号".into()),
            template: CardTemplate::Orange,
            markdown: "未找到已绑定该飞书账号的 DevPulse 团队成员。请先在 DevPulse 桌面端连接团队中心并完成飞书身份绑定（或在群内同时 `@已绑定成员`）。".into(),
            ..Default::default()
        };
        let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        return;
    };

    if matches!(lower.as_str(), "/tasks" | "/pool" | "/capsules" | "任务列表" | "待认领") {
        let body = {
            let db = hub.db();
            let st = db.prepare(
                "SELECT c.no, c.title, c.status, hp.name
                 FROM capsules c
                 LEFT JOIN hub_projects hp ON hp.id = c.project_id
                 WHERE (c.to_user=?1 AND c.status IN ('open','accepted'))
                    OR (c.status='pool' AND c.to_user IS NULL
                        AND EXISTS(SELECT 1 FROM hub_projects p WHERE p.id=c.project_id AND p.archived_at IS NULL
                                   AND (p.visibility='team' OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?1))))
                 ORDER BY (c.to_user=?1) DESC, c.updated_at DESC LIMIT 8",
            );
            match st {
                Ok(mut stmt) => {
                    let rows: Vec<String> = stmt
                        .query_map([&target_uid], |r| {
                            let no: i64 = r.get(0)?;
                            let title: String = r.get(1)?;
                            let status: String = r.get(2)?;
                            let proj: Option<String> = r.get(3)?;
                            let p = proj.map(|s| format!("（{s}）")).unwrap_or_default();
                            let st_lbl = match status.as_str() {
                                "pool" => "待认领",
                                "open" => "待接收",
                                "accepted" => "处理中",
                                _ => status.as_str(),
                            };
                            Ok(format!("- `#H-{no}` [{st_lbl}] {title}{p}"))
                        })
                        .ok()
                        .map(|it| it.filter_map(Result::ok).collect())
                        .unwrap_or_default();
                    if rows.is_empty() {
                        format!("{target_name} 当前暂无待处理的协作胶囊或待认领事项。")
                    } else {
                        rows.join("\n")
                    }
                }
                Err(_) => "读取协作事项失败".into(),
            }
        };
        let card = CardOut {
            title: Some(format!("{target_name} 的协作胶囊与待认领池")),
            template: CardTemplate::Blue,
            markdown: body,
            ..Default::default()
        };
        let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        return;
    }

    let (project_hint, force_new, raw_prompt) = parse_team_prompt(trimmed);
    if raw_prompt.is_empty() {
        let card = CardOut {
            title: Some("请输入任务描述".into()),
            template: CardTemplate::Grey,
            markdown: "发送 `/help` 查看团队飞书派活指令。".into(),
            muted: true,
            ..Default::default()
        };
        let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        return;
    }

    // 默认一律先只读分析定位（管理员本人发也一样）；仅在提单明确写「直接修 / /fix」或引用分析卡回复「开始执行」时直接进写代码阶段
    let direct_exec = is_direct_execute_prompt(&raw_prompt)
        || (parent_task_id.is_some() && !force_new && is_confirm_execute_reply(&raw_prompt));
    let prompt = if is_direct_execute_prompt(&raw_prompt) {
        let stripped = strip_direct_execute_prefix(&raw_prompt);
        if stripped.is_empty() { raw_prompt } else { stripped }
    } else {
        raw_prompt
    };
    let dispatch_mode = if direct_exec { "execute" } else { "analysis" };

    // 若携带 #项目名 且匹配到团队中心项目，强制校验目标成员具备该项目权限
    let mut resolved_project_id: Option<String> = None;
    if let Some(ref hint) = project_hint {
        let matched = {
            let db = hub.db();
            crate::projects::find_project_by_hint(&db, hint).ok().flatten()
        };
        if let Some((hp_id, hp_name)) = matched {
            let allowed = {
                let db = hub.db();
                crate::projects::can_access_project(&db, &target_uid, &hp_id).unwrap_or(false)
            };
            if !allowed {
                let card = CardOut {
                    title: Some(format!("无权派活至项目 `{hp_name}`")),
                    template: CardTemplate::Orange,
                    markdown: format!("成员 **{target_name}** 不在项目 `{hp_name}` 成员列表中，已按项目资产隔离策略拦截本次派活。"),
                    ..Default::default()
                };
                let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
                return;
            }
            resolved_project_id = Some(hp_id);
        }
    }

    let _ = api.add_glance_reaction(&msg.message_id).await;

    let dispatch_id = new_id();
    let sender_display = msg
        .sender_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("飞书成员");
    let proj_label = project_hint
        .as_deref()
        .map(|p| format!(" · 项目 `{p}`"))
        .unwrap_or_default();
    let initial_card = CardOut {
        title: Some(if dispatch_mode == "analysis" {
            format!("已受理（只读分析）· 派给 {target_name}{proj_label}")
        } else {
            format!("已受理 · 派给 {target_name}{proj_label}")
        }),
        template: CardTemplate::Blue,
        markdown: if dispatch_mode == "analysis" {
            format!(
                "{}\n\n<font color='grey'>发起人：{sender_display} · 等待 {target_name} 的 DevPulse 桌面端先只读分析定位（不修改文件）…</font>",
                truncate_preview(&prompt, 180)
            )
        } else {
            format!(
                "{}\n\n<font color='grey'>发起人：{sender_display} · 等待 {target_name} 的 DevPulse 桌面端领取执行…</font>",
                truncate_preview(&prompt, 180)
            )
        },
        ..Default::default()
    };
    let reply_card_id = api
        .send_card(&msg.place, Some(&msg.message_id), &initial_card)
        .await
        .ok();

    let now = now_ms();
    let db = hub.db();
    let inserted = db
        .execute(
            "INSERT OR IGNORE INTO feishu_dispatches
             (id, target_user_id, sender_open_id, sender_name, chat_id, chat_type, chat_name,
              message_id, parent_id, parent_task_id, reply_card_id, project_id, project_hint, force_new, mode, prompt,
              status, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,'queued',?17,?17)",
            params![
                dispatch_id,
                target_uid,
                msg.sender_open_id,
                msg.sender_name,
                msg.place.id,
                msg.place.kind.as_str(),
                msg.place.name,
                msg.message_id,
                msg.parent_id,
                if force_new { None } else { parent_task_id },
                reply_card_id,
                resolved_project_id,
                project_hint,
                if force_new { 1 } else { 0 },
                dispatch_mode,
                prompt,
                now
            ],
        )
        .unwrap_or(0);
    let seq = if inserted > 0 {
        push_event(
            &db,
            &target_uid,
            "feishu-bot",
            "feishu_dispatch",
            &dispatch_id,
            &format!("飞书新派活（来自 {sender_display}）"),
            &truncate_preview(&prompt, 120),
        )
        .ok()
        .flatten()
    } else {
        None
    };
    drop(db);
    if let Some(seq) = seq {
        hub.stream.notify_user_event(&target_uid, seq);
    }
}

async fn handle_intake_message(
    hub: &Hub,
    api: &FeishuBotApi,
    msg: &InboundMessage,
    intake: &crate::feishu_sync::ParsedIntake,
) {
    let reporter_name = msg
        .sender_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| None);
    let reporter_name = match reporter_name {
        Some(n) => n,
        None => api
            .resolve_member_name(Some(&msg.place.id), &msg.sender_open_id)
            .await
            .unwrap_or_else(|| "飞书提单人".into()),
    };
    let assignee = msg.other_mentions.first();
    let assignee_oid = assignee.map(|m| m.open_id.as_str());
    let assignee_name = assignee.map(|m| m.name.as_str());

    match crate::feishu_sync::create_intake_from_feishu(
        hub,
        api,
        intake,
        &msg.sender_open_id,
        &reporter_name,
        assignee_oid,
        assignee_name,
    )
    .await
    {
        Ok(outcome) => {
            let _ = api.add_glance_reaction(&msg.message_id).await;
            let route_line = match outcome.assigned_to_name {
                Some(ref name) => format!("已定向指派给 **{name}**（`#H-{}`）", outcome.capsule_no),
                None => format!("已进入项目 **{}** 待认领池（`#H-{}`）", outcome.project_name, outcome.capsule_no),
            };
            let card = CardOut {
                title: Some(format!("提单已入库 · #H-{} · {}", outcome.capsule_no, outcome.project_name)),
                template: CardTemplate::Green,
                markdown: format!(
                    "**{}**\n\n- 流转状态：{route_line}\n- 提单人：{reporter_name}\n- 飞书源记录：[点击查看原多维表记录]({})",
                    outcome.title, outcome.source_url
                ),
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        }
        Err(crate::feishu_sync::IntakeError::MissingDescription) => {
            let card = CardOut {
                title: Some("请补充提单描述".into()),
                template: CardTemplate::Orange,
                markdown: "格式示例：`@机器人 #项目名 提单 支付回调偶发超时，需要加幂等重试`".into(),
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        }
        Err(crate::feishu_sync::IntakeError::ProjectNotFound { hint, available }) => {
            let hint_msg = match hint {
                Some(h) => format!("未找到项目 `#{h}`。"),
                None if available.is_empty() => "当前团队尚未配置可用于提单的项目，请先由管理员创建项目并绑定飞书多维表。".into(),
                None => "未能自动确定目标项目，请使用 `#项目标识` 指定要提单的项目。".into(),
            };
            let list = if available.is_empty() {
                "当前团队暂无活跃项目。".into()
            } else {
                format!("可用项目：{}", available.join("、"))
            };
            let card = CardOut {
                title: Some("请指定有效项目".into()),
                template: CardTemplate::Orange,
                markdown: format!("{hint_msg}\n\n{list}\n\n示例：`@机器人 #项目标识 提单 问题描述`"),
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        }
        Err(crate::feishu_sync::IntakeError::NoBitableBinding { project_name }) => {
            let card = CardOut {
                title: Some(format!("项目 `{project_name}` 尚未绑定飞书多维表")),
                template: CardTemplate::Orange,
                markdown: format!(
                    "请项目管理员先在 DevPulse「团队 → 项目 → 飞书源」为 **{project_name}** 绑定一个飞书多维表，之后群内提单将自动写入该多维表并进入研发待认领池。"
                ),
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        }
        Err(crate::feishu_sync::IntakeError::ReadOnlyFallback { project_name, form_url }) => {
            let card = CardOut {
                title: Some(format!("请通过飞书收集表向 `{project_name}` 提单")),
                template: CardTemplate::Orange,
                markdown: format!(
                    "当前团队飞书应用尚未开通多维表写入权限（只读模式），请直接点击下方入口填写，提交后 DevPulse 将自动同步至研发待认领池：\n\n[打开 {project_name} 飞书收集表 / 多维表]({form_url})"
                ),
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        }
        Err(crate::feishu_sync::IntakeError::Failed(reason)) => {
            let card = CardOut {
                title: Some("提单写入飞书失败".into()),
                template: CardTemplate::Red,
                markdown: format!("写入飞书源记录失败：{reason}"),
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        }
    }
}

async fn handle_hub_card_action(hub: &Hub, api: &FeishuBotApi, action: InboundCardAction) -> Option<Value> {
    let row: Option<(String, String, String, String, String, String, String, Option<String>, bool)> = {
        let db = hub.db();
        db.query_row(
            "SELECT token_allow, dispatch_id, approval_id, target_user_id, authorized_open_id,
                    task_title, action_desc, decision, (token_allow = ?1)
             FROM feishu_dispatch_approvals
             WHERE token_allow = ?1 OR token_deny = ?1",
            [&action.token],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get::<_, i64>(8)? != 0,
                ))
            },
        )
        .optional()
        .ok()
        .flatten()
    };

    let Some((token_allow, dispatch_id, approval_id, target_uid, authorized_open_id, task_title, action_desc, existing_decision, is_allow)) = row else {
        return handle_hub_confirm_action(hub, api, action).await;
    };

    if existing_decision.is_some() {
        return Some(json!({"toast": {"type": "info", "content": "该审批已完成，无需重复点击"}}));
    }
    if !authorized_open_id.is_empty() && authorized_open_id != action.operator_open_id {
        return Some(json!({"toast": {"type": "warning", "content": "仅任务执行成员本人可审批"}}));
    }

    let decision = if is_allow { "accept" } else { "decline" };
    let label = if is_allow { "已允许执行" } else { "已拒绝" };
    let now = now_ms();
    let seq = {
        let db = hub.db();
        let _ = db.execute(
            "UPDATE feishu_dispatch_approvals SET decision=?1, decided_at=?2 WHERE token_allow=?3 AND decision IS NULL",
            params![decision, now, token_allow],
        );
        push_event(
            &db,
            &target_uid,
            "feishu-bot",
            "feishu_approval_decision",
            &dispatch_id,
            &format!("飞书审批{label}"),
            &approval_id,
        )
        .ok()
        .flatten()
    };
    if let Some(seq) = seq {
        hub.stream.notify_user_event(&target_uid, seq);
    }

    let updated = CardOut {
        title: Some(format!("{label} · {task_title}")),
        template: if is_allow { CardTemplate::Green } else { CardTemplate::Grey },
        markdown: format!("{action_desc}\n\n<font color='grey'>处理结果：{label}（已通知桌面端继续执行）</font>"),
        buttons: Vec::new(),
        muted: !is_allow,
    };
    let _ = api.update_card(&action.place, &action.message_id, &updated).await;

    Some(json!({"toast": {"type": "success", "content": label}}))
}

async fn handle_hub_confirm_action(hub: &Hub, api: &FeishuBotApi, action: InboundCardAction) -> Option<Value> {
    #[allow(clippy::type_complexity)]
    let row: Option<(
        String,
        String,
        Option<String>,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        String,
        Option<String>,
        bool,
    )> = {
        let db = hub.db();
        db.query_row(
            "SELECT token_execute, dispatch_id, task_id, target_user_id, authorized_open_id,
                    task_title, project_name, branch, agent, summary, card_message_id, decision,
                    (token_execute = ?1)
             FROM feishu_dispatch_actions
             WHERE token_execute = ?1 OR token_cancel = ?1",
            [&action.token],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get::<_, i64>(12)? != 0,
                ))
            },
        )
        .optional()
        .ok()
        .flatten()
    };

    let Some((
        token_execute,
        dispatch_id,
        task_id,
        target_uid,
        authorized_open_id,
        task_title,
        project_name,
        branch,
        agent,
        summary,
        card_message_id,
        existing_decision,
        is_execute,
    )) = row
    else {
        return Some(json!({"toast": {"type": "info", "content": "该操作已过期或已处理"}}));
    };

    if existing_decision.is_some() {
        return Some(json!({"toast": {"type": "info", "content": "该确认已完成，无需重复点击"}}));
    }
    if !authorized_open_id.is_empty() && authorized_open_id != action.operator_open_id {
        return Some(json!({"toast": {"type": "warning", "content": "仅任务执行成员本人可确认执行"}}));
    }

    let now = now_ms();
    let card_mid = if card_message_id.is_empty() {
        action.message_id.clone()
    } else {
        card_message_id
    };

    if !is_execute {
        let seq = {
            let db = hub.db();
            let _ = db.execute(
                "UPDATE feishu_dispatch_actions SET decision='cancel', decided_at=?1 WHERE token_execute=?2 AND decision IS NULL",
                params![now, token_execute],
            );
            let _ = db.execute(
                "UPDATE feishu_dispatches SET status='interrupted', updated_at=?1 WHERE id=?2",
                params![now, dispatch_id],
            );
            push_event(
                &db,
                &target_uid,
                "feishu-bot",
                "feishu_approval_decision",
                &dispatch_id,
                "飞书卡片已停止任务",
                &task_title,
            )
            .ok()
            .flatten()
        };
        if let Some(seq) = seq {
            hub.stream.notify_user_event(&target_uid, seq);
        }
        let stopped_card = task_result_card(
            "interrupted",
            &task_title,
            project_name.as_deref(),
            branch.as_deref(),
            agent.as_deref(),
            &summary,
        );
        let _ = api.update_card(&action.place, &card_mid, &stopped_card).await;
        return Some(json!({"toast": {"type": "info", "content": "已停止任务"}}));
    }

    // 确认开始执行：写入一条 mode='execute' 的续接派活，复用同一 task_id 与同一张飞书卡片
    let exec_dispatch_id = new_id();
    let seq = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).ok();
        if let Some(tx) = tx {
            let _ = tx.execute(
                "UPDATE feishu_dispatch_actions SET decision='execute', decided_at=?1 WHERE token_execute=?2 AND decision IS NULL",
                params![now, token_execute],
            );
            let orig: Option<(String, String, Option<String>, Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT chat_id, chat_type, chat_name, project_id, project_hint FROM feishu_dispatches WHERE id=?1",
                    [&dispatch_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()
                .ok()
                .flatten();
            let (chat_id, chat_type, chat_name, project_id, project_hint) = orig.unwrap_or_else(|| {
                (action.place.id.clone(), action.place.kind.as_str().into(), action.place.name.clone(), None, None)
            });
            let synth_msg_id = format!("confirm_{exec_dispatch_id}");
            let _ = tx.execute(
                "INSERT INTO feishu_dispatches
                 (id, target_user_id, sender_open_id, sender_name, chat_id, chat_type, chat_name,
                  message_id, parent_id, parent_task_id, reply_card_id, project_id, project_hint, force_new, mode, prompt,
                  status, task_title, created_at, updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,0,'execute',?14,'queued',?15,?16,?16)",
                params![
                    exec_dispatch_id,
                    target_uid,
                    action.operator_open_id,
                    action.operator_name,
                    chat_id,
                    chat_type,
                    chat_name,
                    synth_msg_id,
                    card_mid,
                    task_id,
                    card_mid,
                    project_id,
                    project_hint,
                    "用户已在飞书卡片点击「开始执行」确认分析方案，现在进入改代码阶段：请按确认方案实施修改并验证。",
                    task_title,
                    now
                ],
            );
            let s = push_event(
                &tx,
                &target_uid,
                "feishu-bot",
                "feishu_dispatch",
                &exec_dispatch_id,
                "飞书卡片已确认开始执行",
                &task_title,
            )
            .ok()
            .flatten();
            let _ = tx.commit();
            s
        } else {
            None
        }
    };
    if let Some(seq) = seq {
        hub.stream.notify_user_event(&target_uid, seq);
    }

    let running_card = CardOut {
        title: Some(format!("执行中 · {task_title}")),
        template: CardTemplate::Blue,
        markdown: "已确认分析方案，正在唤醒桌面端实施代码修改与验证…".into(),
        ..Default::default()
    };
    let _ = api.update_card(&action.place, &card_mid, &running_card).await;
    Some(json!({"toast": {"type": "success", "content": "已开始执行"}}))
}

fn resolve_team_target(hub: &Hub, msg: &InboundMessage) -> Option<(String, String, Option<String>)> {
    let db = hub.db();

    // 1. 引用回复机器人历史卡片 -> 优先回到同一执行成员与原任务
    if let Some(ref pid) = msg.parent_id
        && let Ok(Some((uid, name, task_id))) = db
            .query_row(
                "SELECT d.target_user_id, u.display_name, d.task_id
                 FROM feishu_dispatches d
                 JOIN users u ON u.id = d.target_user_id
                 WHERE d.reply_card_id = ?1 AND u.id NOT IN (SELECT user_id FROM disabled_users)",
                [pid],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)),
            )
            .optional()
    {
        return Some((uid, name, task_id));
    }

    // 2. 群聊中除机器人外还 @ 了某位已绑定成员 -> 派活给该成员
    if msg.place.kind == ChatKind::Group {
        for m in &msg.other_mentions {
            if let Ok(Some((uid, name))) = lookup_bound_member(&db, &m.open_id) {
                return Some((uid, name, None));
            }
        }
    }

    // 3. 回落到发消息本人（单聊或群聊只 @ 机器人）
    lookup_bound_member(&db, &msg.sender_open_id)
        .ok()
        .flatten()
        .map(|(uid, name)| (uid, name, None))
}

fn lookup_bound_member(db: &rusqlite::Connection, open_id: &str) -> rusqlite::Result<Option<(String, String)>> {
    if open_id.is_empty() {
        return Ok(None);
    }
    db.query_row(
        "SELECT b.user_id, u.display_name
         FROM feishu_member_bindings b
         JOIN users u ON u.id = b.user_id
         WHERE b.open_id = ?1 AND u.id NOT IN (SELECT user_id FROM disabled_users)",
        [open_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
}

fn parse_team_prompt(raw: &str) -> (Option<String>, bool, String) {
    let mut rest = raw.trim();
    let mut force_new = false;
    let mut project_hint = None;
    if let Some(after) = rest.strip_prefix("/new").filter(|s| s.is_empty() || s.starts_with(char::is_whitespace)) {
        force_new = true;
        rest = after.trim_start();
    }
    if let Some(after) = rest.strip_prefix("/project ").or_else(|| rest.strip_prefix("/p ")) {
        let mut parts = after.trim_start().splitn(2, char::is_whitespace);
        if let Some(p) = parts.next().filter(|s| !s.is_empty()) {
            project_hint = Some(p.to_string());
            rest = parts.next().unwrap_or("").trim_start();
        }
    } else if let Some(after) = rest.strip_prefix('#') {
        let mut parts = after.splitn(2, char::is_whitespace);
        if let Some(p) = parts.next().filter(|s| !s.is_empty()) {
            project_hint = Some(p.to_string());
            rest = parts.next().unwrap_or("").trim_start();
        }
    }
    (project_hint, force_new, rest.trim().to_string())
}

fn truncate_preview(s: &str, max_chars: usize) -> String {
    let mut chars = s.trim().chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn random_token(prefix: &str) -> String {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    format!("{prefix}_{}", hex::encode(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_feishu::ws::MentionInfo;

    fn make_hub_with_members() -> (Hub, HeaderMap, HeaderMap) {
        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let db = hub.db();
        db.execute("INSERT INTO users VALUES ('u_admin','admin','管理员','hash','admin',0,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('u_bob','bob','小博','hash','member',0,NULL)", []).unwrap();
        db.execute(
            "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at) VALUES ('u_admin','ou_admin','管理员',1,1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at) VALUES ('u_bob','ou_bob','小博',1,1)",
            [],
        )
        .unwrap();
        let t_admin = hub.issue_token(&db, "u_admin", None).unwrap();
        let t_bob = hub.issue_token(&db, "u_bob", None).unwrap();
        drop(db);
        let mk = |tok: String| {
            let mut h = HeaderMap::new();
            h.insert("authorization", format!("Bearer {tok}").parse().unwrap());
            h
        };
        (hub, mk(t_admin), mk(t_bob))
    }

    #[tokio::test]
    async fn team_group_mention_routes_to_bound_member_claims_once_and_enforces_approval_owner() {
        let (hub, _admin_h, bob_h) = make_hub_with_members();
        let api = FeishuBotApi::with_base("cli_team", "sec_team", Brand::Feishu, "http://127.0.0.1:9");

        // 群里管理员 @机器人 @小博 派活
        let msg = InboundMessage {
            event_id: "ev_team_1".into(),
            message_id: "om_team_1".into(),
            parent_id: None,
            place: ChatPlace { id: "oc_team_grp".into(), kind: ChatKind::Group, name: Some("研发群".into()) },
            sender_open_id: "ou_admin".into(),
            sender_name: Some("管理员".into()),
            sender_type: "user".into(),
            from_self: false,
            text: "#devpulse 修复飞书派活单测".into(),
            mentions_bot: true,
            reply_to_bot: false,
            other_mentions: vec![MentionInfo {
                key: "@_user_2".into(),
                open_id: "ou_bob".into(),
                name: "小博".into(),
            }],
            create_time_ms: now_ms(),
        };
        handle_hub_message(&hub, &api, msg).await;

        // 小博桌面端拉取待执行任务
        let pend = pending_dispatches(State(hub.clone()), bob_h.clone()).await.unwrap();
        let list = pend["dispatches"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let did = list[0]["id"].as_str().unwrap().to_string();
        assert_eq!(list[0]["project_hint"], "devpulse");
        assert_eq!(list[0]["prompt"], "修复飞书派活单测");

        // 小博设备 1 领取成功，设备 2 重复领取返回 409 CONFLICT
        let claim_req = ClaimDispatchReq {
            device: Some("mac-1".into()),
            task_id: Some("task_local_1".into()),
            task_title: Some("修复飞书派活单测".into()),
            project_name: Some("devpulse".into()),
        };
        let _ = claim_dispatch(State(hub.clone()), bob_h.clone(), Path(did.clone()), Json(claim_req))
            .await
            .unwrap();
        let dup = claim_dispatch(
            State(hub.clone()),
            bob_h.clone(),
            Path(did.clone()),
            Json(ClaimDispatchReq::default()),
        )
        .await
        .unwrap_err();
        assert_eq!(dup.0, StatusCode::CONFLICT);

        // 插入一条审批记录：非本人点击被拒绝，本人点击通过并落盘
        hub.db()
            .execute(
                "INSERT INTO feishu_dispatch_approvals
                 (token_allow, token_deny, dispatch_id, approval_id, target_user_id, authorized_open_id, task_title, action_desc, card_message_id, created_at)
                 VALUES ('tok_ok','tok_no',?1,'ap_1','u_bob','ou_bob','修复','执行 cargo test','om_c1',1)",
                [&did],
            )
            .unwrap();

        let outsider_click = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_c1".into(),
                operator_open_id: "ou_admin".into(),
                operator_name: Some("管理员".into()),
                message_id: "om_c1".into(),
                place: ChatPlace { id: "oc_team_grp".into(), kind: ChatKind::Group, name: None },
                token: "tok_ok".into(),
            },
        )
        .await
        .unwrap();
        assert!(outsider_click["toast"]["content"].as_str().unwrap().contains("仅任务执行成员本人"));

        let bob_click = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_c2".into(),
                operator_open_id: "ou_bob".into(),
                operator_name: Some("小博".into()),
                message_id: "om_c1".into(),
                place: ChatPlace { id: "oc_team_grp".into(), kind: ChatKind::Group, name: None },
                token: "tok_ok".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(bob_click["toast"]["content"], "已允许执行");

        let pend2 = pending_dispatches(State(hub.clone()), bob_h.clone()).await.unwrap();
        assert_eq!(pend2["decided_approvals"][0]["decision"], "accept");

        // 回传执行结果并清理审批
        let _ = report_result(
            State(hub.clone()),
            bob_h.clone(),
            Path(did.clone()),
            Json(DispatchResultReq {
                status: "completed".into(),
                task_id: Some("task_local_1".into()),
                task_title: Some("修复飞书派活单测".into()),
                project_name: Some("devpulse".into()),
                branch: Some("devpulse/abc".into()),
                agent: Some("codex".into()),
                summary: "全部测试已通过".into(),
            }),
        )
        .await
        .unwrap();
        let st: String = hub
            .db()
            .query_row("SELECT status FROM feishu_dispatches WHERE id=?1", [&did], |r| r.get(0))
            .unwrap();
        assert_eq!(st, "completed");
    }

    #[tokio::test]
    async fn feishu_dispatch_blocks_unauthorized_project_and_allows_authorized() {
        let (hub, admin_h, bob_h) = make_hub_with_members();
        let api = FeishuBotApi::with_base("cli_team", "sec_team", Brand::Feishu, "http://127.0.0.1:9");
        let created = crate::projects::create_project(
            State(hub.clone()),
            admin_h.clone(),
            Json(crate::projects::CreateProjectReq {
                name: "机密项目".into(),
                slug: Some("secret-app".into()),
                remote_url: None,
                visibility: Some("private".into()),
            }),
        )
        .await
        .unwrap();
        let pid = created["project"]["id"].as_str().unwrap().to_string();

        // Bob 不在 secret-app 中 -> 被拦截，不生成派活
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_sec_1".into(),
                message_id: "om_sec_1".into(),
                parent_id: None,
                place: ChatPlace { id: "oc_g".into(), kind: ChatKind::Group, name: Some("群".into()) },
                sender_open_id: "ou_admin".into(),
                sender_name: Some("管理员".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "#secret-app 修复权限".into(),
                mentions_bot: true,
                reply_to_bot: false,
                other_mentions: vec![MentionInfo { key: "@_u".into(), open_id: "ou_bob".into(), name: "小博".into() }],
                create_time_ms: now_ms(),
            },
        )
        .await;
        let pend0 = pending_dispatches(State(hub.clone()), bob_h.clone()).await.unwrap();
        assert!(pend0["dispatches"].as_array().unwrap().is_empty());

        // 把 Bob 加入 secret-app 后再次派活成功并携带 project_id
        let _ = crate::projects::upsert_project_member(
            State(hub.clone()),
            admin_h,
            Path(pid.clone()),
            Json(crate::projects::AddProjectMemberReq { user_id: "u_bob".into(), project_role: Some("developer".into()) }),
        )
        .await
        .unwrap();
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_sec_2".into(),
                message_id: "om_sec_2".into(),
                parent_id: None,
                place: ChatPlace { id: "oc_g".into(), kind: ChatKind::Group, name: Some("群".into()) },
                sender_open_id: "ou_admin".into(),
                sender_name: Some("管理员".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "#secret-app 修复权限".into(),
                mentions_bot: true,
                reply_to_bot: false,
                other_mentions: vec![MentionInfo { key: "@_u".into(), open_id: "ou_bob".into(), name: "小博".into() }],
                create_time_ms: now_ms(),
            },
        )
        .await;
        let pend1 = pending_dispatches(State(hub.clone()), bob_h).await.unwrap();
        assert_eq!(pend1["dispatches"].as_array().unwrap().len(), 1);
        assert_eq!(pend1["dispatches"][0]["project_id"], pid);
    }

    #[tokio::test]
    async fn admin_and_member_dispatches_default_to_analysis_and_support_confirm_or_stop() {
        let (hub, admin_h, _bob_h) = make_hub_with_members();
        let api = FeishuBotApi::with_base("cli_team", "sec_team", Brand::Feishu, "http://127.0.0.1:9");

        // 1. 管理员本人单聊提单 -> 也必须默认进入 analysis 只读分析，不直接开修
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_adm_1".into(),
                message_id: "om_adm_1".into(),
                parent_id: None,
                place: ChatPlace { id: "oc_p2p_admin".into(), kind: ChatKind::parse("p2p"), name: None },
                sender_open_id: "ou_admin".into(),
                sender_name: Some("管理员".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "帮我修一下登录页按钮错位".into(),
                mentions_bot: false,
                reply_to_bot: false,
                other_mentions: vec![],
                create_time_ms: now_ms(),
            },
        )
        .await;

        let pend = pending_dispatches(State(hub.clone()), admin_h.clone()).await.unwrap();
        let list = pend["dispatches"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["mode"], "analysis", "管理员本人提单也必须默认先只读分析");
        let did = list[0]["id"].as_str().unwrap().to_string();

        // 2. 明确写「直接修」则直接进入 execute 模式
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_adm_direct".into(),
                message_id: "om_adm_direct".into(),
                parent_id: None,
                place: ChatPlace { id: "oc_p2p_admin".into(), kind: ChatKind::parse("p2p"), name: None },
                sender_open_id: "ou_admin".into(),
                sender_name: Some("管理员".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "直接修 登录页按钮 padding 改成 12px".into(),
                mentions_bot: false,
                reply_to_bot: false,
                other_mentions: vec![],
                create_time_ms: now_ms(),
            },
        )
        .await;
        let pend_all = pending_dispatches(State(hub.clone()), admin_h.clone()).await.unwrap();
        let direct_item = pend_all["dispatches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["mode"] == "execute")
            .expect("明确写直接修应为 execute 模式");
        assert_eq!(direct_item["prompt"], "直接修 登录页按钮 padding 改成 12px");

        // 3. 桌面端上报 analysis_ready -> 状态置为 awaiting_confirm 并写入确认动作表
        let _ = claim_dispatch(
            State(hub.clone()),
            admin_h.clone(),
            Path(did.clone()),
            Json(ClaimDispatchReq {
                device: Some("mac-admin".into()),
                task_id: Some("task_adm_1".into()),
                task_title: Some("登录页按钮错位".into()),
                project_name: Some("devpulse".into()),
            }),
        )
        .await
        .unwrap();
        let _ = report_result(
            State(hub.clone()),
            admin_h.clone(),
            Path(did.clone()),
            Json(DispatchResultReq {
                status: "needs_info".into(),
                task_id: Some("task_adm_1".into()),
                task_title: Some("登录页按钮错位".into()),
                project_name: Some("devpulse".into()),
                branch: Some("devpulse/a1".into()),
                agent: Some("codex".into()),
                summary: "项目里存在两个登录页，请确认是 PC 登录页还是 H5 登录页？".into(),
            }),
        )
        .await
        .unwrap();

        let (st, tok_exec, tok_cancel): (String, String, String) = {
            let db = hub.db();
            let st: String = db
                .query_row("SELECT status FROM feishu_dispatches WHERE id=?1", [&did], |r| r.get(0))
                .unwrap();
            let (te, tc): (String, String) = db
                .query_row(
                    "SELECT token_execute, token_cancel FROM feishu_dispatch_actions WHERE dispatch_id=?1",
                    [&did],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            (st, te, tc)
        };
        assert_eq!(st, "awaiting_confirm");
        assert!(tok_exec.starts_with("hexec_"));
        assert!(tok_cancel.starts_with("hcan_"));

        // 4. 点击卡片「开始执行」-> 写入 mode='execute' 的续接派活，复用同一 task_id
        let click = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_click_exec".into(),
                operator_open_id: "ou_admin".into(),
                operator_name: Some("管理员".into()),
                message_id: "om_card_1".into(),
                place: ChatPlace { id: "oc_p2p_admin".into(), kind: ChatKind::parse("p2p"), name: None },
                token: tok_exec,
            },
        )
        .await
        .unwrap();
        assert_eq!(click["toast"]["content"], "已开始执行");

        let pend_exec = pending_dispatches(State(hub.clone()), admin_h.clone()).await.unwrap();
        let exec_d = pend_exec["dispatches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["parent_task_id"] == "task_adm_1")
            .expect("点击开始执行应生成续接 execute 派活");
        assert_eq!(exec_d["mode"], "execute");
        let exec_did = exec_d["id"].as_str().unwrap().to_string();

        // 5. 手动停止回传 status="interrupted" -> Hub 状态为 interrupted（非 completed）
        let _ = report_result(
            State(hub.clone()),
            admin_h,
            Path(exec_did.clone()),
            Json(DispatchResultReq {
                status: "interrupted".into(),
                task_id: Some("task_adm_1".into()),
                task_title: Some("登录页按钮错位".into()),
                project_name: Some("devpulse".into()),
                branch: Some("devpulse/a1".into()),
                agent: Some("codex".into()),
                summary: "用户已在 DevPulse 中手动停止该任务。".into(),
            }),
        )
        .await
        .unwrap();
        let final_st: String = hub
            .db()
            .query_row("SELECT status FROM feishu_dispatches WHERE id=?1", [&exec_did], |r| r.get(0))
            .unwrap();
        assert_eq!(final_st, "interrupted");
    }
}
