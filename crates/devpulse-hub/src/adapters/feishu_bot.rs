//! 团队版 DevPulse Hub 飞书中心长连接与派活引擎：
//! - 管理员扫码一步创建团队自建应用（无需配置公网回调 URL / AES 密钥）或复用已有应用开启中心长连接
//! - Hub 维护唯一中心 WebSocket 长连接，接收群聊 `@机器人` / 单聊消息与卡片审批回调
//! - 按 `feishu_member_bindings` 路由到对应团队成员的在线桌面端本地执行（零代码上传 Hub）
//! - 受理加 `GLANCE`（👀）并回发蓝色进展卡，桌面端回传结果后自动原位改卡 / 围栏分片发卡片，并支持卡片按钮审批

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use devpulse_core::ids::{new_id, now_ms};
use devpulse_feishu::api::{
    FeishuApiError, FeishuBotApi, FeishuDiagnosticsReport, FeishuDocTarget, FeishuVerifyPingView,
};
use devpulse_feishu::card::{
    CardOut, CardTemplate, analysis_result_card_with_release, analyzing_card, approval_card,
    cancelled_capsule_card, capsule_need_agent_card, card_callback_response, claimed_idle_card,
    directed_intake_card_with_group, done_capsule_card, executing_capsule_card, failed_capsule_card,
    hold_card, need_agent_card, pool_intake_card_with_group, demo_card, demo_done_card,
    task_result_card, verify_confirmed_card, verify_ping_card,
};
use devpulse_feishu::{analysis_needs_more_info, is_confirm_execute_reply, is_direct_execute_prompt, strip_direct_execute_prefix};
use devpulse_feishu::register::{
    AppProfile, PollOutcome, RegisterConfig, RegistrationSession, begin_registration, manual_setup_guide,
    poll_registration_once,
};
use devpulse_feishu::ws::{BoxFuture, EventHandler, InboundCardAction, InboundEvent, InboundMessage, run_long_connection};
use devpulse_feishu::{BotConnectionStage, BotConnectionState, BotStatusSnapshot, Brand, ChatKind, ChatPlace};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::feishu::{AAD_APP_SECRET, load_stored_config, upsert_member_binding_in_tx};
use crate::{ApiError, ApiResult, Hub, User, bad, push_event, require_admin};

const MAX_EVENT_AGE_MS: i64 = 24 * 3600 * 1000;
const PAIR_FAIL_WINDOW_MS: i64 = 10 * 60_000;
const PAIR_FAIL_LIMIT: u32 = 5;
const VERIFY_TTL_MS: i64 = 5 * 60 * 1000;
const NAME_BACKFILL_COOLDOWN: Duration = Duration::from_secs(60);
const AGENT_READINESS_TTL: Duration = Duration::from_secs(180);

struct PendingHubVerifyPing {
    ping_id: String,
    user_id: String,
    open_id: String,
    message_id: String,
    bot_name: String,
    /// 交互示例卡（而非测试卡）。
    demo: bool,
    sent_at: i64,
    expires_at: i64,
    confirmed_at: Option<i64>,
    confirmed_by: Option<String>,
}

struct HubBotInner {
    shutdown_tx: Option<watch::Sender<bool>>,
    status_rx: watch::Receiver<BotStatusSnapshot>,
    api: Option<FeishuBotApi>,
    qr_session: Option<(String, RegistrationSession)>,
    pending_welcome_open_id: Option<String>,
    pair_failures: HashMap<String, (u32, i64)>,
    pending_verifies: HashMap<String, PendingHubVerifyPing>,
    last_verified_at: Option<i64>,
    name_backfill_cooldown: HashMap<String, Instant>,
    /// 各成员在线设备最近回报的本机 Agent 就绪态：`user_id -> (device_id -> (ready, updated_at))`。
    device_agent_readiness: HashMap<String, HashMap<String, (bool, Instant)>>,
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
                pair_failures: HashMap::new(),
                pending_verifies: HashMap::new(),
                last_verified_at: None,
                name_backfill_cooldown: HashMap::new(),
                device_agent_readiness: HashMap::new(),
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

    /// 针对单个 `open_id` 的按需昵称补拉冷却（60s 内不重复打飞书接口）。
    pub(crate) fn should_try_name_backfill(&self, open_id: &str) -> bool {
        let oid = open_id.trim();
        if oid.is_empty() {
            return false;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let due = g
            .name_backfill_cooldown
            .get(oid)
            .is_none_or(|t| t.elapsed() >= NAME_BACKFILL_COOLDOWN);
        if due {
            g.name_backfill_cooldown.insert(oid.to_string(), Instant::now());
        }
        due
    }

    /// 记录成员某台在线桌面端回报的本机 Agent 就绪态（仅驻留内存，不改库表结构）。
    pub fn record_device_agent_readiness(&self, user_id: &str, device_id: &str, ready: bool) {
        let uid = user_id.trim();
        let dev = device_id.trim();
        if uid.is_empty() || dev.is_empty() {
            return;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.device_agent_readiness
            .entry(uid.to_string())
            .or_default()
            .insert(dev.to_string(), (ready, Instant::now()));
    }

    /// 判定目标成员已知的活跃在线设备是否均无已就绪 Agent（无活跃记录时返回 `false`，交由桌面端上线自检）。
    pub fn user_known_no_ready_agent(&self, user_id: &str) -> bool {
        let uid = user_id.trim();
        if uid.is_empty() {
            return false;
        }
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(devs) = g.device_agent_readiness.get_mut(uid) else {
            return false;
        };
        devs.retain(|_, (_, at)| at.elapsed() <= AGENT_READINESS_TTL);
        !devs.is_empty() && devs.values().all(|(ready, _)| !*ready)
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
        let brand = g.status_rx.borrow().brand;
        let (_tx, rx) = watch::channel(BotStatusSnapshot {
            brand,
            ..Default::default()
        });
        g.status_rx = rx;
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

        let (ws_enabled, app_id, secret_state, brand) = {
            let db = hub.db();
            let closed: bool = db
                .query_row("SELECT EXISTS(SELECT 1 FROM team_closure)", [], |r| r.get(0))
                .unwrap_or(false);
            let frozen = crate::migration::is_write_frozen(&db);
            if closed || frozen {
                let reason = if closed {
                    "团队中心已关闭，飞书长连接已停止"
                } else {
                    "团队中心已只读冻结迁移，飞书长连接已停止"
                };
                let (_tx, rx) = watch::channel(BotStatusSnapshot {
                    state: BotConnectionState::Disconnected,
                    reason: Some(reason.into()),
                    ..Default::default()
                });
                self.inner.lock().unwrap_or_else(|e| e.into_inner()).status_rx = rx;
                return;
            }
            let Ok(stored) = load_stored_config(&db) else {
                return;
            };
            let secret_state = match stored.app_secret_enc.as_deref() {
                None => Err(("SECRET_MISSING", "尚未配置飞书 App Secret，请在高级设置中填写 App Secret 并保存")),
                Some(enc) => match hub.cipher.decrypt(AAD_APP_SECRET, enc) {
                    Ok(s) if !s.trim().is_empty() => Ok(s),
                    Ok(_) => Err(("SECRET_MISSING", "飞书 App Secret 为空，请在高级设置中重新填写并保存")),
                    Err(_) => Err((
                        "SECRET_DECRYPT_FAILED",
                        "无法解密已保存的飞书 App Secret（可能更换了服务器密钥），请在高级设置中重新填写 App Secret 并保存",
                    )),
                },
            };
            (stored.ws_enabled, stored.app_id, secret_state, Brand::parse(&stored.brand))
        };

        // 明确区分「未启动」（未开启开关或未绑定 App ID）与「连接失败」（已开启但凭据缺失/解密失败）
        if !ws_enabled || app_id.trim().is_empty() {
            let (_tx, rx) = watch::channel(BotStatusSnapshot {
                state: BotConnectionState::Disconnected,
                brand,
                ..Default::default()
            });
            self.inner.lock().unwrap_or_else(|e| e.into_inner()).status_rx = rx;
            // 即使未开启长连接（HTTP 回调模式），启动/配置保存时若已有完整应用凭据且存在缺昵称绑定，后台补拉一次
            if !app_id.trim().is_empty()
                && let Ok(app_secret) = secret_state
                && let Ok(handle) = tokio::runtime::Handle::try_current()
            {
                let has_missing: bool = {
                    let db = hub.db();
                    has_missing_bound_feishu_names(&db)
                };
                if has_missing {
                    let hub_c = hub.clone();
                    let api = crate::feishu::build_feishu_bot_api(app_id, app_secret, brand);
                    handle.spawn(async move {
                        let _ = backfill_missing_member_names(&hub_c, &api, None, None).await;
                    });
                }
            }
            return;
        }

        let app_secret = match secret_state {
            Ok(s) => s,
            Err((code, msg)) => {
                let at = now_ms();
                eprintln!("[feishu-ws] 启动中心长连接失败（brand={}, code={code}, reason={msg}）", brand.as_str());
                let (_tx, rx) = watch::channel(BotStatusSnapshot {
                    state: BotConnectionState::Failed,
                    stage: None,
                    reason: Some(msg.into()),
                    last_attempt_at: Some(at),
                    last_error: Some(msg.into()),
                    last_error_code: Some(code.into()),
                    next_retry_at: None,
                    brand,
                    ..Default::default()
                });
                self.inner.lock().unwrap_or_else(|e| e.into_inner()).status_rx = rx;
                return;
            }
        };

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };

        let api = crate::feishu::build_feishu_bot_api(app_id, app_secret, brand);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let initial_snap = BotStatusSnapshot {
            state: BotConnectionState::Connecting,
            stage: Some(BotConnectionStage::FetchToken),
            brand,
            last_attempt_at: Some(now_ms()),
            ..Default::default()
        };
        let (status_tx, status_rx) = watch::channel(initial_snap);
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
    fn on_connected(&self, bot_open_id: &str, bot_name: &str) -> BoxFuture<'_, ()> {
        let hub = self.hub.clone();
        let api = self.api.clone();
        let bot_oid = (!bot_open_id.trim().is_empty()).then(|| bot_open_id.to_string());
        let bot_nm = (!bot_name.trim().is_empty()).then(|| bot_name.to_string());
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
                    title: Some("飞书机器人已接通".into()),
                    template: CardTemplate::Green,
                    markdown: format!(
                        "现在只有你能看见它，再做两件事同事就能用了：\n\n1. [打开可见范围设置]({console_url})，选「全部成员」并发布\n2. 把机器人拉进团队群\n\n做完后 DevPulse 会自动变绿，不用回来点确认。"
                    ),
                    ..Default::default()
                };
                let _ = api.send_card(&place, None, &card).await;
            }
            // 启动/重连就绪后为缺失或占位昵称的已绑定成员自动补拉真实飞书昵称
            let _ = backfill_missing_member_names(&hub, &api, bot_oid.as_deref(), bot_nm.as_deref()).await;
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
                InboundEvent::BotAdded { chat_id, .. } => {
                    // 让打开着设置页的管理员马上看到「已进群」变化
                    hub.stream.notify_team("contacts.updated", "");
                    let observed = api.collect_chat_member_names(&chat_id).await;
                    if !observed.is_empty() {
                        let snap = hub.bot.status();
                        let ignore_bot = snap.bot_name.as_deref().unwrap_or("");
                        let updated = {
                            let db = hub.db();
                            crate::feishu::refresh_bound_feishu_names(
                                &db,
                                &observed,
                                snap.bot_open_id.as_deref(),
                                &[ignore_bot],
                            )
                        };
                        if updated > 0 {
                            hub.stream.notify_team("contacts.updated", "system");
                        }
                    }
                    None
                }
                InboundEvent::BotDeleted { .. } => {
                    hub.stream.notify_team("contacts.updated", "");
                    None
                }
            }
        })
    }
}

fn missing_bound_feishu_open_ids(db: &rusqlite::Connection) -> Vec<String> {
    let Ok(mut st) = db.prepare("SELECT open_id, feishu_name FROM feishu_member_bindings") else {
        return Vec::new();
    };
    let rows = match st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    rows.flatten()
        .filter(|(oid, fname)| {
            !oid.trim().is_empty() && crate::feishu::clean_real_feishu_name(fname).is_none()
        })
        .map(|(oid, _)| oid)
        .collect()
}

fn has_missing_bound_feishu_names(db: &rusqlite::Connection) -> bool {
    !missing_bound_feishu_open_ids(db).is_empty()
}

/// 启动 / 飞书就绪时为尚未拿到真实飞书昵称（或仍为占位名）的已绑定成员批量补拉并回填昵称：
/// 1) 优先扫描机器人已入群成员（无需通讯录权限）；
/// 2) 仍缺失的按 `resolve_member_name` 尝试通讯录单查；
/// 3) 仅写回清洗后的真实飞书昵称，绝不用 Hub `display_name` 冒充。
pub(crate) async fn backfill_missing_member_names(
    hub: &Hub,
    api: &FeishuBotApi,
    bot_open_id: Option<&str>,
    bot_name: Option<&str>,
) -> usize {
    let missing = {
        let db = hub.db();
        missing_bound_feishu_open_ids(&db)
    };
    if missing.is_empty() {
        return 0;
    }
    let mut observed = api.collect_bot_chat_member_names(50).await;
    for oid in missing.iter().take(20) {
        if observed.contains_key(oid) {
            continue;
        }
        if let Some(name) = tokio::time::timeout(
            Duration::from_secs(2),
            api.resolve_member_name(None, oid),
        )
        .await
        .ok()
        .flatten()
        .and_then(|s| crate::feishu::clean_real_feishu_name(&s))
        {
            observed.insert(oid.clone(), name);
        }
    }
    if observed.is_empty() {
        return 0;
    }
    let ignore_bot = bot_name.unwrap_or("");
    let updated = {
        let db = hub.db();
        crate::feishu::refresh_bound_feishu_names(&db, &observed, bot_open_id, &[ignore_bot])
    };
    if updated > 0 {
        hub.stream.notify_team("contacts.updated", "system");
    }
    updated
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
    let bot_status = hub.bot.status();
    Ok(Json(json!({
        "status": bot_status,
        "last_attempt_at": bot_status.last_attempt_at,
        "last_error": bot_status.last_error,
        "last_error_code": bot_status.last_error_code,
        "next_retry_at": bot_status.next_retry_at,
        "ws_enabled": stored.ws_enabled,
        "brand": stored.brand,
        "capabilities": stored.capabilities(),
        "manual_guide": manual_setup_guide(AppProfile::Team),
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
        profile: AppProfile::Team,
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
            let resolved_owner_name: Option<String> = if let Some(ref oid) = creds.owner_open_id {
                if let Some(n) = creds
                    .owner_name
                    .as_deref()
                    .and_then(crate::feishu::clean_real_feishu_name)
                {
                    Some(n)
                } else {
                    let tmp_api = crate::feishu::build_feishu_bot_api(
                        creds.app_id.clone(),
                        creds.app_secret.clone(),
                        creds.brand,
                    );
                    tokio::time::timeout(
                        Duration::from_secs(3),
                        tmp_api.resolve_member_name(None, oid),
                    )
                    .await
                    .ok()
                    .flatten()
                    .and_then(|s| crate::feishu::clean_real_feishu_name(&s))
                }
            } else {
                None
            };
            let now = now_ms();
            let (view, caps, requeued, auto_bound, auto_bind_skipped_reason) = {
                let mut conn = hub.db();
                let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let existing = load_stored_config(&tx)?;
                tx.execute(
                    "INSERT INTO feishu_config(
                       id, app_id, app_secret_enc, verification_token_enc, encrypt_key_enc,
                       ws_enabled, brand, app_display_name, oauth_redirect_confirmed, scope_confirmed, updated_by, updated_at
                     )
                     VALUES (1, ?1, ?2, ?3, ?4, 1, ?5, ?6, 0, 0, ?7, ?8)
                     ON CONFLICT(id) DO UPDATE SET
                       app_id = excluded.app_id,
                       app_secret_enc = excluded.app_secret_enc,
                       ws_enabled = 1,
                       brand = excluded.brand,
                       app_display_name = excluded.app_display_name,
                       oauth_redirect_confirmed = 0,
                       scope_confirmed = 0,
                       updated_by = excluded.updated_by,
                       updated_at = excluded.updated_at",
                    params![
                        creds.app_id,
                        app_secret_enc,
                        existing.verification_token_enc,
                        existing.encrypt_key_enc,
                        creds.brand.as_str(),
                        existing.app_display_name,
                        actor.id,
                        now
                    ],
                )?;

                // 若扫码人返回了 open_id 且尚未被其他成员占用，先校验实名是否与同团队另一成员撞名（防他人代扫导致串绑），
                // 且绝不用 actor.display_name 伪造 feishu_name。
                let mut requeued = 0usize;
                let mut auto_bound = false;
                let mut auto_bind_skipped_reason: Option<String> = None;
                if let Some(ref oid) = creds.owner_open_id {
                    let taken: Option<String> = tx
                        .query_row("SELECT user_id FROM feishu_member_bindings WHERE open_id=?1", [oid], |r| r.get(0))
                        .optional()?;
                    if taken.is_none() || taken.as_deref() == Some(actor.id.as_str()) {
                        let collision = resolved_owner_name.as_deref().and_then(|rn| {
                            if rn.eq_ignore_ascii_case(actor.display_name.trim()) {
                                None
                            } else {
                                crate::feishu::find_feishu_name_collision(&tx, &actor.id, rn)
                            }
                        });
                        if let Some(coll_name) = collision {
                            let rn = resolved_owner_name.as_deref().unwrap_or(&coll_name);
                            auto_bind_skipped_reason = Some(format!(
                                "扫码创建应用的飞书账号实名为「{rn}」，与当前登录成员「{}」不一致且与团队成员「{coll_name}」同名，已跳过自动绑定个人身份；请各自在「我的飞书账号」用本人飞书完成绑定",
                                actor.display_name
                            ));
                        } else {
                            let fname = resolved_owner_name.as_deref().unwrap_or("");
                            let _ = upsert_member_binding_in_tx(&tx, &actor.id, oid, None, None, fname, None)?;
                            auto_bound = true;
                            requeued = crate::feishu_sync::requeue_unbound_assignee_claims_in_tx(
                                &tx,
                                &actor.id,
                                oid,
                                &actor.display_name,
                            )
                            .unwrap_or(0);
                        }
                    }
                }
                let stored = load_stored_config(&tx)?;
                let v = stored.view(hub.cipher.backend_name());
                let c = stored.capabilities();
                tx.commit()?;
                (v, c, requeued, auto_bound, auto_bind_skipped_reason)
            };

            if requeued > 0 {
                hub.notify_writeback();
            }

            if let Some(oid) = creds.owner_open_id {
                hub.bot
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pending_welcome_open_id = Some(oid);
                if auto_bound {
                    hub.stream.notify_team("contacts.updated", &actor.id);
                }
            }
            hub.sync_feishu_ws();
            Ok(Json(json!({
                "status": "completed",
                "brand": creds.brand,
                "message": "机器人已创建，下一步让同事能看到它",
                "auto_bound": auto_bound,
                "auto_bind_skipped_reason": auto_bind_skipped_reason,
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
    let (actor_name, ws_enabled, has_app_id) = {
        let db = hub.db();
        let actor = hub.auth_db(&db, &headers)?;
        require_admin(&actor)?;
        let stored = load_stored_config(&db)?;
        (actor.username, stored.ws_enabled, !stored.app_id.trim().is_empty())
    };
    if !has_app_id {
        return Err(bad("尚未配置团队飞书应用，请先扫码创建或填写 App ID 后再重连"));
    }
    if !ws_enabled {
        return Err(bad("尚未启用团队飞书长连接，请先打开「启用团队飞书连接」开关后再重连"));
    }
    eprintln!("[feishu-ws] 管理员 {actor_name} 手动触发团队飞书长连接重连");
    hub.sync_feishu_ws();
    let st = hub.bot.status();
    Ok(Json(json!({
        "ok": true,
        "status": st,
        "last_attempt_at": st.last_attempt_at,
        "last_error": st.last_error,
        "last_error_code": st.last_error_code,
        "next_retry_at": st.next_retry_at,
    })))
}

#[derive(Deserialize, Default)]
pub struct PendingQuery {
    #[serde(default)]
    pub device: Option<String>,
    /// 桌面端随轮询附带的本机 Agent 就绪标记（`1`/`true` 或 `0`/`false`），供 Hub 在飞书卡片侧前置提示。
    #[serde(default)]
    pub agent_ready: Option<String>,
}

/// 执行设备超过该时长没有报到，就把派活标记为「设备失联」。
const DEVICE_LOST_MS: i64 = 15 * 60_000;

#[derive(Deserialize)]
pub struct HeartbeatReq {
    pub device: String,
    #[serde(default)]
    pub dispatch_ids: Vec<String>,
}

/// 执行设备报到：刷新本机持有派活的在线时间，解除「设备失联」，并告知哪些派活在中心已经结束。
pub async fn dispatch_heartbeat(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<HeartbeatReq>) -> ApiResult {
    let (closed, updates) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let user = hub.auth_db(&tx, &headers)?;
        let now = now_ms();
        let mut closed = Vec::new();
        let mut updates = Vec::new();
        for id in req.dispatch_ids.iter().take(200) {
            let row: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT status, hold_reason FROM feishu_dispatches
                     WHERE id=?1 AND target_user_id=?2 AND claimed_device=?3",
                    params![id, user.id, req.device],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            match row {
                Some((st, hold)) if matches!(st.as_str(), "running" | "stopping" | "awaiting_confirm") => {
                    let was_lost = hold.as_deref() == Some("lost");
                    tx.execute(
                        "UPDATE feishu_dispatches SET last_seen_at=?1,
                           hold_note=CASE WHEN hold_reason='lost' THEN NULL ELSE hold_note END,
                           hold_reason=NULLIF(hold_reason,'lost')
                         WHERE id=?2",
                        params![now, id],
                    )?;
                    if was_lost {
                        updates.push(render_dispatch_progress(&tx, id)?);
                    }
                }
                Some((st, _)) if st != "queued" => closed.push(json!({"id":id,"status":st})),
                _ => {}
            }
        }
        tx.commit()?;
        (closed, updates)
    };
    for u in updates {
        apply_progress_card(&hub, u).await;
    }
    Ok(Json(json!({ "ok": true, "closed": closed })))
}

/// 把长时间没有报到的执行中派活标记为「设备失联」并更新卡片。只提示，不自动重派，避免同一份代码被改两遍。
pub(crate) async fn mark_lost_dispatches(hub: &Hub, now: i64) -> usize {
    let marked = (|| -> rusqlite::Result<Vec<_>> {
        let mut conn = hub.db();
        let tx = conn.transaction()?;
        let ids: Vec<String> = tx
            .prepare(
                "UPDATE feishu_dispatches SET hold_reason='lost', hold_note=NULL
                 WHERE status='running' AND hold_reason IS NULL AND last_seen_at IS NOT NULL AND last_seen_at < ?1
                 RETURNING id",
            )?
            .query_map([now - DEVICE_LOST_MS], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let cards = ids.iter().map(|id| render_dispatch_progress(&tx, id)).collect::<Result<Vec<_>, _>>()?;
        tx.commit()?;
        Ok(cards)
    })();
    match marked {
        Ok(cards) => {
            let n = cards.len();
            for c in cards {
                apply_progress_card(hub, c).await;
            }
            n
        }
        Err(e) => {
            eprintln!("[devpulse-hub] 标记失联派活失败：{e}");
            0
        }
    }
}

pub fn spawn_dispatch_watch(hub: Hub) {
    tokio::spawn(async move {
        // Hub 停机期间设备无法报到，启动后先留出一个完整周期再判断
        tokio::time::sleep(std::time::Duration::from_millis(DEVICE_LOST_MS as u64)).await;
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let frozen = crate::migration::is_write_frozen(&hub.db());
            if !frozen {
                mark_lost_dispatches(&hub, now_ms()).await;
            }
        }
    });
}

fn build_hub_feishu_api(hub: &Hub) -> Result<FeishuBotApi, ApiError> {
    if let Some(api) = hub.bot.current_api() {
        return Ok(api);
    }
    let db = hub.db();
    let stored = load_stored_config(&db)?;
    let app_id = stored.app_id.trim().to_string();
    if app_id.is_empty() {
        return Err(bad("团队尚未配置飞书应用 App ID，请先由管理员扫码创建并绑定"));
    }
    let enc = stored
        .app_secret_enc
        .as_deref()
        .ok_or_else(|| bad("团队尚未配置飞书应用 App Secret"))?;
    let secret = hub
        .cipher
        .decrypt(AAD_APP_SECRET, enc)
        .map_err(|_| bad("无法解密已保存的飞书 App Secret，请重新保存凭据"))?;
    if secret.trim().is_empty() {
        return Err(bad("团队飞书 App Secret 为空，请重新保存凭据"));
    }
    Ok(crate::feishu::build_feishu_bot_api(app_id, secret, Brand::parse(&stored.brand)))
}

/// 团队版飞书自动体检接口：自动探测凭据、机器人发版、可用范围与已入群、及已绑定项目表格/文档协作者权限。
pub async fn diagnostics(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let targets: Vec<FeishuDocTarget> = {
        let db = hub.db();
        let _user = hub.auth_db(&db, &headers)?;
        let mut st = db.prepare(
            "SELECT title, doc_url, doc_type, doc_token, table_id
             FROM hub_feishu_bindings
             ORDER BY updated_at DESC
             LIMIT 10",
        )?;
        let rows = st.query_map([], |r| {
            Ok(FeishuDocTarget {
                title: r.get(0)?,
                url: r.get(1)?,
                doc_type: r.get(2)?,
                doc_token: r.get(3)?,
                table_id: r.get(4)?,
            })
        })?;
        rows.filter_map(Result::ok).collect()
    };

    let api = build_hub_feishu_api(&hub)?;
    let ws_status = hub.bot.status();
    let last_verified_at = hub
        .bot
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .last_verified_at;
    let report: FeishuDiagnosticsReport = api
        .run_diagnostics(&ws_status, &targets, last_verified_at)
        .await;
    Ok(Json(json!(report)))
}

/// 管理员向导的实时进度：同事能否看见机器人、机器人进了哪些群。
///
/// 只有拿到证据才返回 `open`：线上版本的可见名单里有创建者以外的人，或已有其他成员绑定成功。
pub async fn onboarding(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    {
        let db = hub.db();
        let user = hub.auth_db(&db, &headers)?;
        require_admin(&user)?;
    }
    let api = build_hub_feishu_api(&hub)?;
    let (mut visibility, chats) = tokio::join!(api.app_visibility(), api.list_bot_chats(20));
    let app_id = api.app_id().to_string();
    let confirmed = {
        let db = hub.db();
        // 换过应用后，旧绑定不能证明同事看得见新机器人
        let other_bound: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM feishu_member_bindings b JOIN feishu_config c ON c.id = 1
              WHERE b.user_id <> COALESCE(c.updated_by, '') AND b.updated_at > c.updated_at)",
            [],
            |r| r.get(0),
        )?;
        if other_bound {
            visibility.state = "open".into();
        }
        if visibility.state == "open" {
            db.execute("UPDATE feishu_config SET scope_confirmed = 1 WHERE id = 1 AND app_id = ?1", [&app_id])?;
        }
        load_stored_config(&db)?.scope_confirmed
    };
    Ok(Json(json!({
        "visibility": visibility.state,
        "pending_review": visibility.pending_review,
        "scope_confirmed": confirmed,
        "chats": chats.as_ref().ok(),
        "chats_ok": chats.is_ok(),
        "bot_name": hub.bot.status().bot_name,
        "console_url": api.app_console_url(),
    })))
}

#[derive(Debug, Deserialize)]
pub struct ProbeDocReq {
    pub url: String,
    pub project_id: String,
}

/// 关联文档前核验链接：团队管理员或该项目维护者可用，不保存任何内容。
pub async fn probe_doc(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<ProbeDocReq>) -> ApiResult {
    let parsed = devpulse_core::feishu::parse_feishu_url(&req.url).map_err(|e| bad(&e))?;
    let is_admin = {
        let db = hub.db();
        let user = hub.auth_db(&db, &headers)?;
        if !crate::projects::can_manage_project(&db, &user, &req.project_id)? {
            return Err(ApiError(StatusCode::FORBIDDEN, "仅团队管理员或项目维护者可关联飞书文档".into()));
        }
        user.role == "admin"
    };
    let api = build_hub_feishu_api(&hub)?;
    let target = FeishuDocTarget {
        title: String::new(),
        url: req.url.trim().to_string(),
        doc_type: parsed.doc_type.as_str().to_string(),
        doc_token: parsed.doc_token,
        table_id: parsed.table_id,
    };
    let bot_name = hub.bot.status().bot_name.unwrap_or_default();
    let mut probe = api.probe_doc(&target, &bot_name).await;
    if !is_admin {
        // 应用后台只有管理员进得去
        probe.fix_url = None;
        probe.detail = None;
    }
    Ok(Json(json!({ "probe": probe, "bot_name": bot_name })))
}

#[derive(Debug, Default, Deserialize)]
pub struct VerifySendReq {
    #[serde(default)]
    pub demo: bool,
}

/// 团队版双向验证测试：向当前登录成员已绑定的飞书账号私聊发送带「确认收到」按钮的验证卡片。
///
/// `demo` 为真时改发交互示例卡；旧客户端发送空对象，行为不变。
pub async fn verify_send(State(hub): State<Hub>, headers: HeaderMap, req: Option<Json<VerifySendReq>>) -> ApiResult {
    let demo = req.is_some_and(|Json(r)| r.demo);
    let (user_id, open_id) = {
        let db = hub.db();
        let user = hub.auth_db(&db, &headers)?;
        let oid: Option<String> = db
            .query_row(
                "SELECT open_id FROM feishu_member_bindings WHERE user_id = ?1",
                [&user.id],
                |r| r.get(0),
            )
            .optional()?;
        let oid = oid
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| bad("你还没有绑定飞书，请先把绑定口令发给机器人"))?;
        (user.id, oid)
    };

    let api = build_hub_feishu_api(&hub)?;
    let bot_name = hub
        .bot
        .status()
        .bot_name
        .unwrap_or_else(|| "团队派活助手".into());
    let ping_id = new_id();
    let token = format!("hverify_{}", new_id());
    let place = ChatPlace {
        kind: ChatKind::Dm,
        id: open_id.clone(),
        name: None,
    };
    let card = if demo {
        demo_card(token.clone())
    } else {
        verify_ping_card(&bot_name, "团队版", token.clone())
    };
    let mid = api
        .send_card(&place, None, &card)
        .await
        .map_err(|e| bad(&api.format_availability_error(&e.to_string())))?;
    let sent_at = now_ms();
    let expires_at = sent_at + VERIFY_TTL_MS;
    let last_verified_at = {
        let mut g = hub.bot.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.pending_verifies
            .retain(|_, v| v.expires_at > sent_at || v.confirmed_at.is_some());
        g.pending_verifies.insert(
            token,
            PendingHubVerifyPing {
                ping_id: ping_id.clone(),
                user_id,
                open_id,
                message_id: mid.clone(),
                bot_name,
                demo,
                sent_at,
                expires_at,
                confirmed_at: None,
                confirmed_by: None,
            },
        );
        g.last_verified_at
    };
    Ok(Json(json!(FeishuVerifyPingView {
        ping_id: Some(ping_id),
        message_id: Some(mid),
        status: "sent".into(),
        sent_at: Some(sent_at),
        expires_at: Some(expires_at),
        confirmed_at: None,
        confirmed_by: None,
        last_verified_at,
    })))
}

#[derive(Debug, Deserialize)]
pub struct VerifyStatusQuery {
    pub ping_id: Option<String>,
}

/// 查询团队版双向验证回执状态。
pub async fn verify_status(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Query(q): Query<VerifyStatusQuery>,
) -> ApiResult {
    let user_id = {
        let db = hub.db();
        hub.auth_db(&db, &headers)?.id
    };
    let now = now_ms();
    let g = hub.bot.inner.lock().unwrap_or_else(|e| e.into_inner());
    let last_verified_at = g.last_verified_at;
    let found = if let Some(pid) = q.ping_id.as_deref().filter(|s| !s.trim().is_empty()) {
        g.pending_verifies
            .values()
            .find(|v| v.ping_id == pid && v.user_id == user_id)
    } else {
        g.pending_verifies
            .values()
            .filter(|v| v.user_id == user_id)
            .max_by_key(|v| v.sent_at)
    };
    let view = if let Some(p) = found {
        let status = if p.confirmed_at.is_some() {
            "confirmed"
        } else if p.expires_at <= now {
            "expired"
        } else {
            "sent"
        };
        FeishuVerifyPingView {
            ping_id: Some(p.ping_id.clone()),
            message_id: Some(p.message_id.clone()),
            status: status.into(),
            sent_at: Some(p.sent_at),
            expires_at: Some(p.expires_at),
            confirmed_at: p.confirmed_at,
            confirmed_by: p.confirmed_by.clone(),
            last_verified_at,
        }
    } else {
        FeishuVerifyPingView {
            ping_id: None,
            message_id: None,
            status: if last_verified_at.is_some() { "confirmed" } else { "idle" }.into(),
            sent_at: None,
            expires_at: None,
            confirmed_at: last_verified_at,
            confirmed_by: None,
            last_verified_at,
        }
    };
    Ok(Json(json!(view)))
}

/// 桌面端拉取派发给当前登录成员的待领取飞书任务及已决审批。
///
/// 桌面端带上 `device` 时，还会返回「已由该设备领取、但从未绑定本机任务」的派活：
/// 这类派活是领取成功而响应丢失留下的，同一设备可以安全地重新领取。
pub async fn pending_dispatches(
    State(hub): State<Hub>,
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<PendingQuery>,
) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    if let (Some(dev), Some(raw_ready)) = (q.device.as_deref(), q.agent_ready.as_deref()) {
        let norm = raw_ready.trim().to_ascii_lowercase();
        if matches!(norm.as_str(), "1" | "true" | "yes") {
            hub.bot.record_device_agent_readiness(&user.id, dev, true);
        } else if matches!(norm.as_str(), "0" | "false" | "no") {
            hub.bot.record_device_agent_readiness(&user.id, dev, false);
        }
    }
    let mut st = db.prepare(
        "SELECT d.id, d.sender_open_id, d.sender_name, d.chat_id, d.chat_type,
                COALESCE(NULLIF(d.chat_name, ''), NULLIF(fc.chat_name, '')),
                d.message_id, d.parent_id, d.parent_task_id, d.project_hint, d.force_new, d.prompt,
                d.created_at, d.project_id, d.mode, d.reporter_open_id, d.capsule_id,
                COALESCE(NULLIF(fc.reporter_name, ''), NULLIF(c.reporter_name, ''), d.sender_name),
                EXISTS(SELECT 1 FROM feishu_member_bindings b WHERE b.open_id = COALESCE(NULLIF(d.reporter_open_id,''), d.sender_open_id))
         FROM feishu_dispatches d
         LEFT JOIN feishu_capsule_cards fc ON fc.capsule_id = d.capsule_id
         LEFT JOIN capsules c ON c.id = d.capsule_id
         WHERE d.target_user_id = ?1
           AND (d.status = 'queued' OR (d.status = 'running' AND d.claimed_device = ?2 AND d.task_id IS NULL))
           AND (d.project_id IS NULL OR EXISTS(SELECT 1 FROM hub_projects p WHERE p.id=d.project_id AND p.archived_at IS NULL AND (p.visibility='team' OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?1))))
         ORDER BY d.created_at ASC
         LIMIT 20",
    )?;
    let dispatches: Vec<Value> = st
        .query_map(params![user.id, q.device], |r| {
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
                "reporter_open_id": r.get::<_, Option<String>>(15)?,
                "capsule_id": r.get::<_, Option<String>>(16)?,
                "reporter_name": r.get::<_, Option<String>>(17)?,
                "reporter_bound": r.get::<_, bool>(18)?,
            }))
        })?
        .collect::<Result<_, _>>()?;

    let mut ast = db.prepare(
        // 只交给正在执行该派活的设备，避免成员的另一台电脑抢先确认
        "SELECT a.dispatch_id, a.approval_id, a.decision, a.decided_at
         FROM feishu_dispatch_approvals a
         JOIN feishu_dispatches d ON d.id = a.dispatch_id
         WHERE a.target_user_id = ?1 AND a.decision IS NOT NULL
           AND (?2 IS NULL OR d.claimed_device IS NULL OR d.claimed_device = ?2)
         ORDER BY a.decided_at ASC
         LIMIT 50",
    )?;
    let decided_approvals: Vec<Value> = ast
        .query_map(params![user.id, q.device], |r| {
            Ok(json!({
                "dispatch_id": r.get::<_, String>(0)?,
                "approval_id": r.get::<_, String>(1)?,
                "decision": r.get::<_, String>(2)?,
                "decided_at": r.get::<_, i64>(3)?,
            }))
        })?
        .collect::<Result<_, _>>()?;

    let mut act_st = db.prepare(
        "SELECT a.dispatch_id, COALESCE(a.task_id, d.task_id), a.decision, a.decided_at
         FROM feishu_dispatch_actions a
         LEFT JOIN feishu_dispatches d ON d.id = a.dispatch_id
         WHERE a.target_user_id = ?1 AND a.decision = 'cancel'
           AND (?2 IS NULL OR d.claimed_device IS NULL OR d.claimed_device = ?2)
         ORDER BY a.decided_at ASC
         LIMIT 50",
    )?;
    let decided_actions: Vec<Value> = act_st
        .query_map(params![user.id, q.device], |r| {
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
    #[serde(default)]
    pub capsule_id: Option<String>,
    /// 该桌面端会定期报到；为真时 Hub 才对它做失联判断。
    #[serde(default)]
    pub heartbeat: bool,
}

/// 成员设备原子领取飞书派活任务（防止多设备重复执行）。同一设备重复领取返回原结果。
pub async fn claim_dispatch(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<ClaimDispatchReq>,
) -> ApiResult {
    let (user_name, chat_id, chat_type, reply_card_id, prompt, mode, capsule_card_update) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let user = hub.auth_db(&tx, &headers)?;
        #[allow(clippy::type_complexity)]
        let row: Option<(String, String, String, Option<String>, String, String, String, Option<String>, Option<String>, bool)> = tx
            .query_row(
                "SELECT target_user_id, chat_id, chat_type, reply_card_id, prompt, status, mode, project_id, capsule_id,
                        status='running' AND claimed_device IS NOT NULL AND claimed_device=?2 AND task_id IS NULL
                 FROM feishu_dispatches WHERE id = ?1",
                params![id, req.device],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
            )
            .optional()?;
        let Some((target_uid, chat_id, chat_type, reply_card_id, prompt, status, mode, project_id, existing_capsule_id, same_device)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "派活任务不存在".into()));
        };
        if target_uid != user.id {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权领取他人派活任务".into()));
        }
        if same_device {
            return Ok(Json(json!({ "ok": true, "id": id, "reclaimed": true })));
        }
        if status != "queued" {
            return Err(ApiError(StatusCode::CONFLICT, "该派活任务已被其他设备领取".into()));
        }
        let resolved_capsule = existing_capsule_id
            .or_else(|| req.capsule_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string))
            .or_else(|| resolve_linked_capsule_id(&tx, project_id.as_deref(), &[req.task_title.as_deref().unwrap_or(""), &prompt]));
        let now = now_ms();
        tx.execute(
            "UPDATE feishu_dispatches
             SET status='running', claimed_device=?1, task_id=?2, task_title=?3, capsule_id=COALESCE(capsule_id, ?4), updated_at=?5,
                 last_seen_at=?7
             WHERE id=?6 AND status='queued'",
            params![req.device, req.task_id, req.task_title, resolved_capsule, now, id, req.heartbeat.then_some(now)],
        )?;
        let cap_card_upd = if let Some(ref cid) = resolved_capsule {
            let substate = if mode != "execute" {
                format!("{} 的桌面端已领取，正在本机只读分析定位（不修改任何文件）…", user.display_name)
            } else {
                format!("{} 的桌面端已领取，正在本机隔离工作区修改代码并验证…", user.display_name)
            };
            render_capsule_card_for_active_dispatch(&tx, cid, &user.display_name, mode != "execute", &substate)?
        } else {
            None
        };
        tx.commit()?;
        (user.display_name, chat_id, chat_type, reply_card_id, prompt, mode, cap_card_upd)
    };

    if let Some((api, place, card_mid, card)) = hub.bot.current_api().and_then(|api| {
        capsule_card_update.map(|(card, place, mid)| (api, place, mid, card))
    }) {
        let _ = api.update_card(&place, &card_mid, &card).await;
    } else if let (Some(api), Some(card_mid)) = (hub.bot.current_api(), reply_card_id.filter(|s| !s.is_empty())) {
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

#[derive(Deserialize, Default)]
pub struct BindDispatchTaskReq {
    pub task_id: String,
    #[serde(default)]
    pub task_title: Option<String>,
}

/// 桌面端在 `create_task` 完成后立即回绑本机 `task_id`（幂等），确保运行期或跨重启时飞书取消能精准命中本机任务。
pub async fn bind_dispatch_task(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<BindDispatchTaskReq>,
) -> ApiResult {
    let task_id = req.task_id.trim();
    if task_id.is_empty() {
        return Err(bad("task_id 不能为空"));
    }
    let clean_title = req
        .task_title
        .as_deref()
        .map(|t| devpulse_feishu::clean_feishu_title(t, 72))
        .filter(|s| !s.is_empty());
    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let user = hub.auth_db(&tx, &headers)?;
    let owner: Option<String> = tx
        .query_row("SELECT target_user_id FROM feishu_dispatches WHERE id=?1", [&id], |r| r.get(0))
        .optional()?;
    let Some(target_uid) = owner else {
        return Err(ApiError(StatusCode::NOT_FOUND, "派活任务不存在".into()));
    };
    if target_uid != user.id {
        return Err(ApiError(StatusCode::FORBIDDEN, "无权更新他人派活任务".into()));
    }
    let now = now_ms();
    tx.execute(
        "UPDATE feishu_dispatches
         SET task_id=?1, task_title=COALESCE(?2, task_title), updated_at=?3
         WHERE id=?4",
        params![task_id, clean_title, now, id],
    )?;
    tx.execute(
        "UPDATE feishu_dispatch_actions
         SET task_id=COALESCE(NULLIF(task_id,''), ?1)
         WHERE dispatch_id=?2",
        params![task_id, id],
    )?;
    tx.commit()?;
    Ok(Json(json!({ "ok": true, "id": id, "task_id": task_id })))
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
    Json(mut req): Json<DispatchResultReq>,
) -> ApiResult {
    // 服务端入库与发卡前二次脱敏敏感凭据（与桌面端出站脱敏构成双重纵深防御）。
    req.summary = devpulse_core::sanitize::scan_and_redact_text(&req.summary).redacted;
    // 护栏暂停、异常中断与恢复执行都不是终态：保留派活与胶囊关联，只有明确的取消才取消单据。
    // 旧桌面端对护栏暂停也只会发 `interrupted`，因此它同样按中断挂起处理。
    match req.status.as_str() {
        "paused" => return report_hold(&hub, &headers, &id, Some("paused"), &req).await,
        "suspended" => return report_hold(&hub, &headers, &id, Some("interrupted"), &req).await,
        // 已进入「终止中」的派活收到 interrupted 表示停止完成，继续走终态结算
        "interrupted" => {
            let stopping = hub
                .db()
                .query_row("SELECT status='stopping' FROM feishu_dispatches WHERE id=?1", [&id], |r| r.get(0))
                .optional()?
                .unwrap_or(false);
            if !stopping {
                return report_hold(&hub, &headers, &id, Some("interrupted"), &req).await;
            }
        }
        "running" => return report_hold(&hub, &headers, &id, None, &req).await,
        _ => {}
    }
    let norm_status = match req.status.as_str() {
        "completed" => "completed",
        "failed" => "failed",
        "need_agent" => "need_agent",
        "stopping" => "stopping",
        "interrupted" => "interrupted",
        "cancelled" | "stopped" => "cancelled",
        "analysis_ready" => "analysis_ready",
        "needs_info" => "needs_info",
        _ => return Err(bad("未知结束状态")),
    };
    let is_stopping = norm_status == "stopping";
    let is_analysis_done = matches!(norm_status, "analysis_ready" | "needs_info");
    let is_stopped_or_cancelled = matches!(norm_status, "interrupted" | "cancelled");
    let db_status = if is_analysis_done { "awaiting_confirm" } else { norm_status };
    let exec_tok = is_analysis_done.then(|| random_token("hexec"));
    let cancel_tok = is_analysis_done.then(|| random_token("hcan"));

    let (
        user_id,
        user_display_name,
        chat_id,
        chat_type,
        message_id,
        reply_card_id,
        fallback_title,
        linked_capsule_id,
        linked_capsule_meta,
        release_tok_for_s5,
        failed_tokens,
        need_agent_tokens,
        capsule_sync_notify,
    ) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let user = hub.auth_db(&tx, &headers)?;
        #[allow(clippy::type_complexity)]
        let row: Option<(
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            Option<String>,
        )> = tx
            .query_row(
                "SELECT target_user_id, chat_id, chat_type, message_id, reply_card_id, task_title, project_id, capsule_id, prompt, reporter_open_id
                 FROM feishu_dispatches WHERE id=?1",
                [&id],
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
                    ))
                },
            )
            .optional()?;
        let Some((
            target_uid,
            chat_id,
            chat_type,
            message_id,
            reply_card_id,
            existing_title,
            project_id,
            existing_capsule_id,
            prompt,
            disp_reporter_oid,
        )) = row
        else {
            return Err(ApiError(StatusCode::NOT_FOUND, "派活任务不存在".into()));
        };
        if target_uid != user.id {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权更新他人派活任务".into()));
        }
        // 迟到或重试的回报不能改写终态、清掉停止动作或重新生成确认按钮。
        let current: String = tx.query_row("SELECT status FROM feishu_dispatches WHERE id=?1", [&id], |r| r.get(0))?;
        if current == "queued" && !is_stopping && !is_stopped_or_cancelled {
            return Err(ApiError(StatusCode::CONFLICT, "请先领取派活任务再回报结果".into()));
        }
        if matches!(current.as_str(), "cancelled" | "completed" | "failed" | "need_agent" | "interrupted")
            || (current == "awaiting_confirm" && is_analysis_done)
            || (current == "stopping" && (is_stopping || is_analysis_done))
        {
            return Ok(Json(json!({"ok":true, "ignored":current})));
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
        let linked_capsule_id = existing_capsule_id
            .or_else(|| resolve_linked_capsule_id(&tx, project_id.as_deref(), &[&title, &prompt]));
        let effective_reporter_oid = disp_reporter_oid.or_else(|| {
            linked_capsule_id
                .as_deref()
                .and_then(|cid| lookup_capsule_reporter_open_id(&tx, cid))
        });
        let short_summary = devpulse_core::capsule::build_short_result_summary(
            &req.summary,
            devpulse_core::capsule::MAX_CONCLUSION_CHARS,
        );
        let full_result = if req.summary.trim().len() > short_summary.len() {
            Some(req.summary.trim().to_string())
        } else {
            None
        };
        tx.execute(
            "UPDATE feishu_dispatches
             SET status=?1, task_id=COALESCE(?2, task_id), task_title=?3, branch=?4, agent=?5,
                 result_summary=?6, result_full=?7, capsule_id=COALESCE(capsule_id, ?8),
                 hold_reason=NULL, hold_note=NULL,
                 reporter_open_id=COALESCE(reporter_open_id, ?9), updated_at=?10
             WHERE id=?11",
            params![
                db_status,
                req.task_id,
                title,
                req.branch,
                req.agent,
                short_summary,
                full_result,
                linked_capsule_id,
                effective_reporter_oid,
                now,
                id
            ],
        )?;
        // 任务结束或新一轮分析完成时清理旧审批与旧确认按钮
        tx.execute("DELETE FROM feishu_dispatch_approvals WHERE dispatch_id=?1", [&id])?;
        tx.execute("DELETE FROM feishu_dispatch_actions WHERE dispatch_id=?1", [&id])?;

        // 分析完成：在同一事务中落盘确认动作令牌，避免发卡与落盘竞态或静默丢令牌
        if let (Some(et), Some(ct)) = (exec_tok.as_deref(), cancel_tok.as_deref()) {
            tx.execute(
                "INSERT INTO feishu_dispatch_actions
                 (token_execute, token_cancel, dispatch_id, task_id, target_user_id, authorized_open_id,
                  reporter_open_id, task_title, project_name, branch, agent, summary, card_message_id, created_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
                params![
                    et,
                    ct,
                    id,
                    req.task_id,
                    user.id,
                    open_id,
                    effective_reporter_oid,
                    title,
                    req.project_name,
                    req.branch,
                    req.agent,
                    req.summary,
                    reply_card_id.as_deref().unwrap_or(""),
                    now
                ],
            )?;
        }

        // 同步更新 feishu_capsule_cards 阶段、版本号、胶囊终态与胶囊按钮令牌
        let mut release_tok_s5: Option<String> = None;
        let mut failed_toks: Option<(String, String)> = None;
        let mut need_agent_toks: Option<(String, String, String)> = None;
        let mut linked_cap_meta: Option<(i64, String, Option<String>)> = None;
        let mut done_cap_notify: Option<(Option<String>, Vec<(String, i64)>)> = None;
        if let Some(ref cid) = linked_capsule_id {
            let has_card: Option<(i64, i64, String, Option<String>)> = tx
                .query_row(
                    "SELECT fc.card_revision, c.no, COALESCE(hp.name, ''), c.source_url
                     FROM feishu_capsule_cards fc
                     JOIN capsules c ON c.id = fc.capsule_id
                     LEFT JOIN hub_projects hp ON hp.id = c.project_id
                     WHERE fc.capsule_id = ?1",
                    [cid],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?;
            let may_complete = norm_status != "completed" || crate::collab::may_complete(&tx, cid, &user.id)?;
            if let Some((cur_rev, cap_no, proj_name, source_url)) = has_card.filter(|_| may_complete) {
                let next_rev = cur_rev + 1;
                linked_cap_meta = Some((cap_no, proj_name, source_url));
                tx.execute(
                    "UPDATE feishu_capsule_card_tokens
                     SET consumed_at=?1
                     WHERE capsule_id=?2 AND consumed_at IS NULL",
                    params![now, cid],
                )?;
                if is_analysis_done {
                    tx.execute(
                        "UPDATE feishu_capsule_cards
                         SET card_stage='awaiting_confirm', card_revision=?1, active_dispatch_id=?2, updated_at=?3
                         WHERE capsule_id=?4",
                        params![next_rev, id, now, cid],
                    )?;
                    let toks = issue_capsule_card_tokens_in_tx(&tx, cid, next_rev, &["return_pool"])?;
                    release_tok_s5 = toks.get("return_pool").cloned();
                } else if is_stopping {
                    tx.execute(
                        "UPDATE feishu_capsule_cards
                         SET card_stage='stopping', card_revision=?1, active_dispatch_id=?2, updated_at=?3
                         WHERE capsule_id=?4",
                        params![next_rev, id, now, cid],
                    )?;
                } else if norm_status == "completed" {
                    tx.execute(
                        "UPDATE feishu_capsule_cards
                         SET card_stage='done', card_revision=?1, active_dispatch_id=NULL, updated_at=?2
                         WHERE capsule_id=?3",
                        params![next_rev, now, cid],
                    )?;
                } else if norm_status == "need_agent" {
                    tx.execute(
                        "UPDATE feishu_capsule_cards
                         SET card_stage='need_agent', card_revision=?1, active_dispatch_id=NULL, updated_at=?2
                         WHERE capsule_id=?3",
                        params![next_rev, now, cid],
                    )?;
                    let toks = issue_capsule_card_tokens_in_tx(
                        &tx,
                        cid,
                        next_rev,
                        &["start_analyze", "return_pool", "cancel_intake"],
                    )?;
                    if let (Some(st), Some(pt), Some(ct)) = (
                        toks.get("start_analyze").cloned(),
                        toks.get("return_pool").cloned(),
                        toks.get("cancel_intake").cloned(),
                    ) {
                        need_agent_toks = Some((st, pt, ct));
                    }
                } else if norm_status == "failed" {
                    tx.execute(
                        "UPDATE feishu_capsule_cards
                         SET card_stage='failed', card_revision=?1, active_dispatch_id=NULL, updated_at=?2
                         WHERE capsule_id=?3",
                        params![next_rev, now, cid],
                    )?;
                    let toks = issue_capsule_card_tokens_in_tx(&tx, cid, next_rev, &["retry_analyze", "return_pool"])?;
                    if let (Some(rt), Some(pt)) = (toks.get("retry_analyze").cloned(), toks.get("return_pool").cloned()) {
                        failed_toks = Some((rt, pt));
                    }
                }
            }
            // 执行完成：无论是否有卡片行，都必须同步把关联胶囊状态收敛为 done 并入队多维表完成回写，杜绝三端状态分裂
            if norm_status == "completed" && may_complete {
                let cap_row: Option<(i64, String, String, String, Option<String>)> = tx
                    .query_row(
                        "SELECT no, from_user, title, status, project_id FROM capsules WHERE id=?1",
                        [cid],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                    .optional()?;
                if let Some((cap_no, from_user, cap_title, cur_cap_status, cap_pid)) = cap_row
                    && !matches!(cur_cap_status.as_str(), "done" | "cancelled")
                {
                    tx.execute(
                        "UPDATE capsules SET status='done', updated_at=?1 WHERE id=?2",
                        params![now, cid],
                    )?;
                    tx.execute(
                        "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,actor_open_id,created_at)
                         VALUES (?1,?2,?3,'status','done',?4,?5,?6)",
                        params![
                            new_id(),
                            cid,
                            user.id,
                            user.display_name,
                            (!open_id.is_empty()).then_some(open_id.as_str()),
                            now
                        ],
                    )?;
                    if !short_summary.trim().is_empty() {
                        tx.execute(
                            "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,actor_open_id,created_at)
                             VALUES (?1,?2,?3,'comment',?4,?5,?6,?7)",
                            params![
                                new_id(),
                                cid,
                                user.id,
                                format!("完成说明：{short_summary}"),
                                user.display_name,
                                (!open_id.is_empty()).then_some(open_id.as_str()),
                                now
                            ],
                        )?;
                    }
                    let mut notes = Vec::new();
                    if let Some(seq) = push_event(
                        &tx,
                        &from_user,
                        &user.id,
                        "capsule_status",
                        cid,
                        &format!("#H-{cap_no} 已完成"),
                        &format!("{}：{cap_title}", user.display_name),
                    )? {
                        notes.push((from_user, seq));
                    }
                    done_cap_notify = Some((cap_pid, notes));
                }
                let _ = crate::feishu_sync::enqueue_writeback_in_tx(
                    &tx,
                    cid,
                    "done",
                    json!({ "note": short_summary }),
                );
            }
        }

        let cap_notify = if is_stopped_or_cancelled
            && let Some(ref cid) = linked_capsule_id
            && crate::collab::parent_of(&tx, cid)?.is_some()
        {
            // 停止只影响本机任务，子任务仍归负责人
            Some((crate::collab::keep_after_stop(&tx, cid)?, Vec::new()))
        } else if is_stopped_or_cancelled
            && let Some(ref cid) = linked_capsule_id
        {
            sync_capsule_cancelled_in_tx(
                &tx,
                cid,
                &user.id,
                &user.display_name,
                (!open_id.is_empty()).then_some(open_id.as_str()),
                "任务已手动停止，胶囊状态同步更新",
                &user.id,
            )?
            .map(|(pid, _no, notes)| (pid, notes))
        } else if is_stopping
            && let Some(ref cid) = linked_capsule_id
        {
            let cap_pid: Option<String> = tx
                .query_row("SELECT project_id FROM capsules WHERE id=?1", [cid], |r| r.get(0))
                .optional()?
                .flatten();
            Some((cap_pid, Vec::new()))
        } else {
            done_cap_notify
        };

        tx.commit()?;
        (
            user.id,
            user.display_name,
            chat_id,
            chat_type,
            message_id,
            reply_card_id,
            title,
            linked_capsule_id,
            linked_cap_meta,
            release_tok_s5,
            failed_toks,
            need_agent_toks,
            cap_notify,
        )
    };

    if let Some((cap_pid, user_notes)) = capsule_sync_notify {
        for (uid, seq) in user_notes {
            hub.stream.notify_user_event(&uid, seq);
        }
        if let Some(pid) = cap_pid {
            hub.stream.notify_capsule_project(&pid, None, now_ms(), &user_id);
        }
    }
    if norm_status == "completed" || is_stopped_or_cancelled {
        hub.notify_writeback();
    }

    let mut card_replied = false;
    let mut card_error: Option<String> = None;
    if is_analysis_done {
        let exec_tok = exec_tok.unwrap_or_default();
        let cancel_tok = cancel_tok.unwrap_or_default();
        let needs_info = norm_status == "needs_info" || analysis_needs_more_info(&req.summary);
        let title_with_no = match linked_capsule_meta.as_ref() {
            Some((no, _, _)) if !fallback_title.contains(&format!("#H-{no}")) => {
                format!("#H-{no} {fallback_title}")
            }
            _ => fallback_title.clone(),
        };
        let mut card = analysis_result_card_with_release(
            &title_with_no,
            req.project_name.as_deref(),
            req.branch.as_deref(),
            req.agent.as_deref(),
            &req.summary,
            needs_info,
            exec_tok.clone(),
            release_tok_for_s5,
            cancel_tok.clone(),
        );
        if let Some(ref cid) = linked_capsule_id {
            crate::collab::decorate_card(&hub.db(), cid, &mut card);
        }
        let mut final_card_mid = reply_card_id.clone().unwrap_or_default();
        if let Some(api) = hub.bot.current_api() {
            let place = ChatPlace {
                id: chat_id,
                kind: ChatKind::parse(&chat_type),
                name: None,
            };
            let exceeds_single_card = card.markdown.len() > devpulse_feishu::card::MAX_CARD_MARKDOWN_BYTES;
            if !exceeds_single_card
                && let Some(card_mid) = reply_card_id.as_deref().filter(|s| !s.is_empty())
            {
                match api.update_card(&place, card_mid, &card).await {
                    Ok(()) => {
                        final_card_mid = card_mid.to_string();
                        card_replied = true;
                    }
                    Err(e) => {
                        card_error = Some(e.to_string());
                    }
                }
            }
            if !card_replied {
                // 超 20KB 长报告锚点迁移：先把旧主控卡改写为精简导航头（清按钮），再分片回复并把按钮锚点迁移至最后一片
                if exceeds_single_card
                    && let Some(old_mid) = reply_card_id.as_deref().filter(|s| !s.is_empty())
                {
                    let nav_card = CardOut {
                        title: Some(format!("分析报告已分片发送 · {}", truncate_preview(&title_with_no, 36))),
                        template: CardTemplate::Blue,
                        markdown: "分析报告较长，已按代码块安全分片回复在下方，请在**最新分片卡底部**点击操作按钮或引用回复。".into(),
                        buttons: Vec::new(),
                        muted: false,
                    };
                    let _ = api.update_card(&place, old_mid, &nav_card).await;
                }
                match api.send_card(&place, Some(&message_id), &card).await {
                    Ok(new_mid) => {
                        final_card_mid = new_mid.clone();
                        let db = hub.db();
                        let _ = db.execute(
                            "UPDATE feishu_dispatches SET reply_card_id=?1 WHERE id=?2",
                            params![new_mid, id],
                        );
                        if let Some(ref cid) = linked_capsule_id {
                            let _ = db.execute(
                                "UPDATE feishu_capsule_cards SET card_message_id=?1 WHERE capsule_id=?2",
                                params![new_mid, cid],
                            );
                        }
                        card_replied = true;
                        card_error = None;
                    }
                    Err(e) => {
                        card_error = Some(e.to_string());
                    }
                }
            }
        }
        if !final_card_mid.is_empty() {
            let _ = hub.db().execute(
                "UPDATE feishu_dispatch_actions SET card_message_id=?1 WHERE token_execute=?2",
                params![final_card_mid, exec_tok],
            );
        }
        return Ok(Json(json!({ "ok": true, "card_replied": card_replied, "card_error": card_error, "status": db_status })));
    }

    if let Some(api) = hub.bot.current_api() {
        let place = ChatPlace {
            id: chat_id,
            kind: ChatKind::parse(&chat_type),
            name: None,
        };
        // 子任务停止后仍归负责人，卡片回到「已认领待启动」
        let kept = match linked_capsule_id.as_deref() {
            Some(cid) if is_stopped_or_cancelled => {
                let db = hub.db();
                match crate::collab::parent_of(&db, cid) {
                    Ok(Some(_)) => render_single_capsule_card(&db, cid).ok().flatten().map(|s| s.0),
                    _ => None,
                }
            }
            _ => None,
        };
        let mut card = match (norm_status, linked_capsule_meta.as_ref(), failed_tokens, need_agent_tokens) {
            _ if kept.is_some() => kept.unwrap_or_default(),
            ("completed", Some((cap_no, proj_name, source_url)), _, _) => done_capsule_card(
                *cap_no,
                &user_display_name,
                req.project_name.as_deref().or((!proj_name.is_empty()).then_some(proj_name.as_str())),
                req.branch.as_deref(),
                req.agent.as_deref(),
                &req.summary,
                source_url.as_deref(),
            ),
            ("need_agent", Some((cap_no, _, _)), _, Some((start_tok, pool_tok, cancel_tok))) => capsule_need_agent_card(
                *cap_no,
                &user_display_name,
                &fallback_title,
                &req.summary,
                start_tok,
                pool_tok,
                cancel_tok,
            ),
            ("need_agent", _, _, _) => need_agent_card(
                &fallback_title,
                Some(&user_display_name),
                &req.summary,
            ),
            ("failed", Some((cap_no, _, _)), Some((retry_tok, pool_tok)), _) => failed_capsule_card(
                *cap_no,
                &user_display_name,
                &fallback_title,
                &req.summary,
                retry_tok,
                pool_tok,
            ),
            ("stopping", Some((cap_no, _, _)), _, _) => stopping_capsule_card(
                *cap_no,
                &user_display_name,
                &fallback_title,
            ),
            ("stopping", None, _, _) => CardOut {
                title: Some(format!("终止中 · {}", truncate_preview(&fallback_title, 44))),
                template: CardTemplate::Grey,
                markdown: format!(
                    "已收到 **{user_display_name}** 的终止指令，计时已冻结，正在回收子进程并结算状态…"
                ),
                buttons: Vec::new(),
                muted: true,
            },
            ("interrupted" | "cancelled", Some((cap_no, proj_name, _)), _, _) => cancelled_capsule_card(
                *cap_no,
                req.project_name.as_deref().unwrap_or(proj_name.as_str()),
                &fallback_title,
                &req.summary,
                &user_display_name,
            ),
            _ => task_result_card(
                norm_status,
                &fallback_title,
                req.project_name.as_deref(),
                req.branch.as_deref(),
                req.agent.as_deref(),
                &req.summary,
            ),
        };
        if let Some(ref cid) = linked_capsule_id {
            crate::collab::decorate_card(&hub.db(), cid, &mut card);
        }
        let exceeds_single_card = card.markdown.len() > devpulse_feishu::card::MAX_CARD_MARKDOWN_BYTES;
        if !exceeds_single_card
            && let Some(card_mid) = reply_card_id.as_deref().filter(|s| !s.is_empty())
        {
            match api.update_card(&place, card_mid, &card).await {
                Ok(()) => card_replied = true,
                Err(e) => card_error = Some(e.to_string()),
            }
        }
        if !card_replied {
            if exceeds_single_card
                && let Some(old_mid) = reply_card_id.as_deref().filter(|s| !s.is_empty())
            {
                let nav_card = CardOut {
                    title: Some(format!("结果报告已分片发送 · {}", truncate_preview(&fallback_title, 36))),
                    template: card.template,
                    markdown: "执行结果较长，已分片回复在下方，请在最新分片卡查看完整内容。".into(),
                    buttons: Vec::new(),
                    muted: false,
                };
                let _ = api.update_card(&place, old_mid, &nav_card).await;
            }
            match api.send_card(&place, Some(&message_id), &card).await {
                Ok(new_mid) => {
                    let db = hub.db();
                    let _ = db.execute(
                        "UPDATE feishu_dispatches SET reply_card_id=?1 WHERE id=?2",
                        params![new_mid, id],
                    );
                    if let Some(ref cid) = linked_capsule_id {
                        let _ = db.execute(
                            "UPDATE feishu_capsule_cards SET card_message_id=?1 WHERE capsule_id=?2",
                            params![new_mid, cid],
                        );
                    }
                    card_replied = true;
                    card_error = None;
                }
                Err(e) => card_error = Some(e.to_string()),
            }
        }
    }

    Ok(Json(json!({ "ok": true, "card_replied": card_replied, "card_error": card_error, "status": db_status })))
}

/// 登记或解除派活挂起（`hold=None` 表示恢复执行）。派活保持 `running`，因此飞书取消、释放与后续结果回报照常生效。
async fn report_hold(
    hub: &Hub,
    headers: &HeaderMap,
    id: &str,
    hold: Option<&str>,
    req: &DispatchResultReq,
) -> ApiResult {
    let update = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let user = hub.auth_db(&tx, headers)?;
        let row: Option<(String, String)> = tx
            .query_row("SELECT target_user_id, status FROM feishu_dispatches WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((target_uid, status)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "派活任务不存在".into()));
        };
        if target_uid != user.id {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权更新他人派活任务".into()));
        }
        if status == "queued" {
            return Err(ApiError(StatusCode::CONFLICT, "请先领取派活任务再回报结果".into()));
        }
        if status != "running" {
            return Ok(Json(json!({"ok":true, "ignored":status})));
        }
        let sanitized_summary = devpulse_core::sanitize::scan_and_redact_text(&req.summary).redacted;
        let note = devpulse_core::capsule::build_short_result_summary(&sanitized_summary, devpulse_core::capsule::MAX_CONCLUSION_CHARS);
        tx.execute(
            "UPDATE feishu_dispatches
             SET hold_reason=?1, hold_note=?2, task_id=COALESCE(?3, task_id), task_title=COALESCE(?4, task_title), updated_at=?5
             WHERE id=?6",
            params![hold, hold.map(|_| note.as_str()), req.task_id, req.task_title, now_ms(), id],
        )?;
        let update = render_dispatch_progress(&tx, id)?;
        tx.commit()?;
        update
    };
    let card_replied = apply_progress_card(hub, update).await;
    Ok(Json(json!({ "ok": true, "hold": hold, "card_replied": card_replied })))
}

/// 按派活当前状态渲染进度卡：有主控卡时走胶囊快照，否则更新派活自己的回复卡。
pub(crate) fn render_dispatch_progress(
    db: &rusqlite::Connection,
    id: &str,
) -> rusqlite::Result<Option<(CardOut, ChatPlace, String)>> {
    #[allow(clippy::type_complexity)]
    let row: Option<(Option<String>, Option<String>, Option<String>, Option<String>, String, String, Option<String>, String, String, String)> = db
        .query_row(
            "SELECT d.capsule_id, d.hold_reason, d.hold_note, d.task_title, d.chat_id, d.chat_type, d.reply_card_id, d.mode, d.prompt, u.display_name
             FROM feishu_dispatches d JOIN users u ON u.id=d.target_user_id WHERE d.id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?)),
        )
        .optional()?;
    let Some((capsule_id, hold, note, title, chat_id, chat_type, card_mid, mode, prompt, executor)) = row else {
        return Ok(None);
    };
    if let Some(cid) = capsule_id.as_deref()
        && let Some((card, place, mid, _, _)) = render_capsule_card_snapshot(db, cid)?
    {
        return Ok((!mid.is_empty()).then_some((card, place, mid)));
    }
    let Some(mid) = card_mid.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let title = title.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| truncate_preview(&prompt, 64));
    let card = match hold.as_deref() {
        Some(reason) => hold_card(None, &executor, &title, reason, note.as_deref().unwrap_or(""), None, None),
        None => CardOut {
            title: Some(format!("{} · {executor}", if mode == "execute" { "执行中" } else { "只读分析中" })),
            template: CardTemplate::Blue,
            markdown: format!("**{title}**\n\n<font color='grey'>{executor} 的桌面端已继续执行…</font>"),
            ..Default::default()
        },
    };
    Ok(Some((card, ChatPlace { id: chat_id, kind: ChatKind::parse(&chat_type), name: None }, mid)))
}

pub(crate) async fn apply_progress_card(hub: &Hub, update: Option<(CardOut, ChatPlace, String)>) -> bool {
    match (hub.bot.current_api(), update) {
        (Some(api), Some((card, place, mid))) => api.update_card(&place, &mid, &card).await.is_ok(),
        _ => false,
    }
}

#[derive(Deserialize, Default)]
pub struct DispatchResultQuery {
    #[serde(default)]
    pub start_char: Option<usize>,
    #[serde(default)]
    pub max_chars: Option<usize>,
}

/// `GET /api/feishu/dispatches/{id}/result`：仅任务所有者按需分页读取完整结果原文（跨人严格 403）。
pub async fn get_dispatch_result(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
    axum::extract::Query(q): axum::extract::Query<DispatchResultQuery>,
) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    let row: Option<(String, Option<String>, String, Option<String>, Option<String>, i64)> = db
        .query_row(
            "SELECT target_user_id, task_id, status, result_summary, result_full, updated_at
             FROM feishu_dispatches WHERE id=?1",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let Some((target_uid, task_id, status, summary, full, updated_at)) = row else {
        return Err(ApiError(StatusCode::NOT_FOUND, "派活任务不存在".into()));
    };
    if target_uid != user.id {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "完整结果原文仅任务所有者可按需读取；跨人共享请使用确认后的短结论".into(),
        ));
    }
    let text_src = full.as_deref().or(summary.as_deref()).unwrap_or("");
    let chars: Vec<char> = text_src.chars().collect();
    let total_chars = chars.len();
    let limit = q.max_chars.unwrap_or(4_000).clamp(200, 16_000);
    let start = q.start_char.unwrap_or(0).min(total_chars);
    let end = (start + limit).min(total_chars);
    let slice: String = chars[start..end].iter().collect();
    let has_more = end < total_chars;
    Ok(Json(json!({
        "id": id,
        "task_id": task_id,
        "status": status,
        "summary": summary.unwrap_or_default(),
        "has_full_result": full.is_some(),
        "start_char": start,
        "end_char": end,
        "total_chars": total_chars,
        "has_more": has_more,
        "next_start_char": has_more.then_some(end),
        "text": slice,
        "updated_at": updated_at,
    })))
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
    Json(mut req): Json<DispatchApprovalReq>,
) -> ApiResult {
    req.action_desc = devpulse_core::sanitize::scan_and_redact_text(&req.action_desc).redacted;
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

#[derive(Deserialize, Default)]
pub struct AckApprovalQuery {
    /// `applied` 已在本机生效；`expired` 审批在本机已失效、没有执行。旧桌面端不带该参数。
    #[serde(default)]
    pub outcome: Option<String>,
}

/// 桌面端处理完审批决定后确认：删除审批记录，并把卡片改成实际结果。
pub async fn ack_approval(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path((id, approval_id)): Path<(String, String)>,
    axum::extract::Query(q): axum::extract::Query<AckApprovalQuery>,
) -> ApiResult {
    let update = {
        let mut conn = hub.db();
        let db = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let user = hub.auth_db(&db, &headers)?;
        #[allow(clippy::type_complexity)]
        let row: Option<(String, String, Option<String>, String, String, String)> = db
            .query_row(
                "SELECT a.task_title, a.action_desc, a.decision, a.card_message_id, d.chat_id, d.chat_type
                 FROM feishu_dispatch_approvals a JOIN feishu_dispatches d ON d.id=a.dispatch_id
                 WHERE a.dispatch_id=?1 AND a.approval_id=?2 AND a.target_user_id=?3",
                params![id, approval_id, user.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        db.execute(
            "DELETE FROM feishu_dispatch_approvals WHERE dispatch_id=?1 AND approval_id=?2 AND target_user_id=?3",
            params![id, approval_id, user.id],
        )?;
        db.commit()?;
        row.and_then(|(title, desc, decision, mid, chat_id, chat_type)| {
            let card = approval_outcome_card(&title, &desc, decision.as_deref()?, q.outcome.as_deref()?)?;
            let place = ChatPlace { id: chat_id, kind: ChatKind::parse(&chat_type), name: None };
            (!mid.is_empty()).then_some((card, place, mid))
        })
    };
    let card_updated = apply_progress_card(&hub, update).await;
    Ok(Json(json!({ "ok": true, "card_updated": card_updated })))
}

fn approval_outcome_card(task_title: &str, action_desc: &str, decision: &str, outcome: &str) -> Option<CardOut> {
    let (label, note, template) = match (outcome, decision) {
        ("applied", "accept") => ("已允许执行", "桌面端已继续执行", CardTemplate::Green),
        ("applied", _) => ("已拒绝", "桌面端已拒绝该操作", CardTemplate::Grey),
        ("expired", _) => ("审批已失效", "任务已结束或已在桌面端处理，本次点击没有生效", CardTemplate::Orange),
        _ => return None,
    };
    Some(CardOut {
        title: Some(format!("{label} · {task_title}")),
        template,
        markdown: format!("{action_desc}\n\n<font color='grey'>处理结果：{note}</font>"),
        buttons: Vec::new(),
        muted: outcome != "applied" || decision != "accept",
    })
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

async fn handle_hub_message(hub: &Hub, api: &FeishuBotApi, mut msg: InboundMessage) {
    if msg.from_self || now_ms().saturating_sub(msg.create_time_ms) > MAX_EVENT_AGE_MS {
        return;
    }
    // 若飞书事件已顺带解析出真实发信人昵称，顺手自愈已绑定成员的 feishu_name（不覆盖未变化记录）
    if !msg.sender_open_id.is_empty()
        && let Some(real_sender) = msg
            .sender_name
            .as_deref()
            .and_then(crate::feishu::clean_real_feishu_name)
    {
        let snap = hub.bot.status();
        let ignore_bot = snap.bot_name.as_deref().unwrap_or("");
        let mut observed = HashMap::new();
        observed.insert(msg.sender_open_id.clone(), real_sender);
        let updated = {
            let db = hub.db();
            crate::feishu::refresh_bound_feishu_names(
                &db,
                &observed,
                snap.bot_open_id.as_deref(),
                &[ignore_bot],
            )
        };
        if updated > 0 {
            hub.stream.notify_team("contacts.updated", "system");
        }
    }
    if msg.place.kind == ChatKind::Group && !msg.mentions_bot && !msg.reply_to_bot {
        return;
    }

    let trimmed = msg.text.trim();
    let dedup_id = if !msg.event_id.is_empty() {
        &msg.event_id
    } else {
        &msg.message_id
    };
    let msg_dedup_key = (!msg.message_id.is_empty()).then(|| format!("msg:{}", msg.message_id));
    let already_seen = || {
        let db = hub.db();
        let seen_ev = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM feishu_webhook_events WHERE event_id=?1)",
                [dedup_id],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(true);
        if seen_ev {
            return true;
        }
        if let Some(ref mkey) = msg_dedup_key {
            return db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM feishu_webhook_events WHERE event_id=?1)",
                    [mkey],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap_or(false);
        }
        false
    };
    let mark_received = || {
        let db = hub.db();
        let now = now_ms();
        let n1 = db
            .execute(
                "INSERT OR IGNORE INTO feishu_webhook_events(event_id,event_type,doc_token,received_at) VALUES (?1,'im.message.receive_v1',?2,?3)",
                params![dedup_id, msg.message_id, now],
            )
            .unwrap_or(0);
        if let Some(ref mkey) = msg_dedup_key {
            let n2 = db
                .execute(
                    "INSERT OR IGNORE INTO feishu_webhook_events(event_id,event_type,doc_token,received_at) VALUES (?1,'im.message.receive_v1',?2,?3)",
                    params![mkey, msg.message_id, now],
                )
                .unwrap_or(0);
            if n2 == 0 {
                return 0;
            }
        }
        n1
    };

    let lower = trimmed.to_ascii_lowercase();

    // 1. 一级系统指令优先（/help · 绑定口令 · /pool · /tasks）
    if matches!(lower.as_str(), "/help" | "help" | "帮助") {
        if mark_received() == 0 {
            return;
        }
        let card = CardOut {
            title: Some("DevPulse 团队飞书提单与派活指南".into()),
            template: CardTemplate::Blue,
            markdown: [
                "- **群聊只 `@机器人`（默认无主入池，不启动任何本机 Agent）**：`@机器人 #项目名 问题描述`（免背诵关键词，也兼容 `提单` / `报bug` / `需求` / `/intake`；自动写飞书多维表并生成带按钮的待认领卡）",
                "- **群聊引用消息再 `@机器人` 提单**：自动按 `parent_id` 拉取被引用消息原文（文本/图片说明/发送人）以引用块拼进胶囊正文；提单正文较短或为空时自动取引用内容作标题；拉取失败不阻塞提单并在卡片注明",
                "- **群聊 `@机器人 @某成员`（定向指派，绝不回落自己）**：写入飞书多维表并生成待该成员点按钮接手的卡片",
                "- **群聊 `@机器人` 加多位成员（多人协作单，2-8 人）**：如 `@机器人 #项目名 支付重试 @成员甲 前端 @成员乙 后端`，自动拆成每人一个子任务，全部完成后需求才完成；写 `抄送 @某成员` 不会分到子任务",
                "- **引用回复卡片**：原提单人（免绑定账号）/ 处理人 / 项目成员可引用提单卡补充说明；分析卡仅执行人本人可确认改代码，路人引用一律拦截",
                "- **单聊直接发消息**：派活给你自己已绑定飞书的 DevPulse 桌面端（默认先只读分析定位）",
                "- **绑定本人团队身份**：在 DevPulse 桌面端进入「团队 → 飞书」或「设置 → 飞书」，获取 6 位绑定口令后单聊发送 `绑定 <6位口令>`（也可在高级设置中使用浏览器授权）",
                "- **查询待办与池项**：`/pool` 或 `/tasks`（支持未绑定提单人查询本人所提单据）",
            ]
            .join("\n"),
            ..Default::default()
        };
        let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        return;
    }

    if let Some(code) = parse_member_bind_command(trimmed) {
        if mark_received() == 0 {
            return;
        }
        handle_member_bind_code(hub, api, &msg, &code).await;
        return;
    }

    if matches!(lower.as_str(), "/tasks" | "/pool" | "/capsules" | "任务列表" | "待认领") {
        if mark_received() == 0 {
            return;
        }
        handle_pool_query_command(hub, api, &msg).await;
        return;
    }

    let (project_hint, force_new, raw_prompt) = parse_team_prompt(trimmed);

    // 2. 引用回复机器人历史卡片（非 /new）：先按卡片类型严格鉴权，再决定补充上下文或续接分析/执行
    if !force_new && msg.parent_id.as_deref().is_some_and(|s| !s.is_empty()) {
        if let Some(handled) = handle_quoted_card_reply(hub, api, &msg, &raw_prompt, dedup_id).await {
            if handled {
                return;
            }
        }
    }

    // 2b. 群聊 @多人：拆成一个需求 + 每人一个子任务
    let mut collab_notice: Option<String> = None;
    let mut mentioned: Vec<&str> = msg.other_mentions.iter().map(|m| m.open_id.as_str()).filter(|s| !s.is_empty()).collect();
    mentioned.sort_unstable();
    mentioned.dedup();
    if msg.place.kind == ChatKind::Group && mentioned.len() > 1 {
        let text = strip_dispatch_prefix(&msg.text);
        let mut intake = crate::feishu_sync::parse_default_group_intake(&text);
        intake.text = strip_dispatch_prefix(&intake.text);
        intake.project_hint = intake.project_hint.or_else(|| project_hint.clone());
        let split = devpulse_feishu::collab::split_collab(&msg.segments, |s| {
            let text = crate::feishu_sync::parse_default_group_intake(&strip_dispatch_prefix(s)).text;
            strip_dispatch_prefix(&text)
        });
        let enabled = {
            let db = hub.db();
            match crate::feishu_sync::resolve_intake_project(
                &db,
                intake.project_hint.as_deref(),
                Some(&msg.place.id),
                &msg.sender_open_id,
            ) {
                Ok((pid, _)) => crate::collab::project_enabled(&db, &pid),
                Err(_) => true,
            }
        };
        let people = split.parts.len();
        if people > 1 && !enabled {
            collab_notice = Some(format!("该项目未开启多人协作单，其余 {} 人未生成子任务", people - 1));
        } else if people > devpulse_feishu::collab::MAX_COLLAB_MEMBERS {
            if already_seen() || mark_received() == 0 {
                return;
            }
            let max = devpulse_feishu::collab::MAX_COLLAB_MEMBERS;
            let card = CardOut {
                title: Some(format!("一次最多拆给 {max} 人")),
                template: CardTemplate::Orange,
                markdown: format!(
                    "本次 @ 了 {people} 位成员，没有写入多维表，也没有生成任何子任务。\n\n请拆成多条需求分别发送；只需知会的成员可写成 `抄送 @成员`。"
                ),
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
            return;
        } else if people > 1 {
            // 以 @ 开头时解析会去掉人名，正文保留完整原文以免看不出谁负责什么
            if text.trim_start().starts_with('@') {
                intake.text = text.trim().to_string();
            }
            let notice = has_explicit_dispatch_prefix(&raw_prompt)
                .then_some("多人协作单不会直接启动本机任务，请各成员接手后自行开始");
            if !already_seen() && handle_intake_message(hub, api, &msg, &intake, Some(&split), notice).await {
                mark_received();
            }
            return;
        } else if let Some(only) = split.parts.first() {
            // 去掉抄送后只剩一位负责人：按单人提单处理
            let oid = only.open_id.clone();
            let at = msg.other_mentions.iter().position(|m| m.open_id == oid);
            if let Some(at) = at.filter(|i| *i > 0) {
                msg.other_mentions[..=at].rotate_right(1);
            }
        }
    }

    // 3. 显式提单指令（单聊或群聊）：走持久化提单流，成功后再确认去重事件，允许中断后重投
    if let Some(intake) = crate::feishu_sync::parse_intake_command(trimmed) {
        if !already_seen() && handle_intake_message(hub, api, &msg, &intake, None, collab_notice.as_deref()).await {
            mark_received();
        }
        return;
    }

    // 4. 团队群聊新消息确定性分流
    if msg.place.kind == ChatKind::Group {
        // 4a. 群聊只 @机器人 不 @人 -> 一律默认入待认领池 + 写多维表 + 绝不启动任何本机 Agent
        if msg.other_mentions.is_empty() {
            let intake = crate::feishu_sync::parse_default_group_intake(trimmed);
            if !already_seen() && handle_intake_message(hub, api, &msg, &intake, None, collab_notice.as_deref()).await {
                mark_received();
            }
            return;
        }

        // 4b. 群聊 @机器人 + @指定人 -> 目标严格为首位非机器人 @人（绝不回落发送人本人！）
        let primary_mention = &msg.other_mentions[0];
        let is_self_mention = !msg.sender_open_id.is_empty() && primary_mention.open_id == msg.sender_open_id;
        let is_explicit_fast = has_explicit_dispatch_prefix(&raw_prompt);
        let intake_candidate = crate::feishu_sync::parse_default_group_intake(trimmed);
        let has_bitable = {
            let db = hub.db();
            crate::feishu_sync::target_project_has_bitable_binding(
                &db,
                intake_candidate.project_hint.as_deref(),
                Some(&msg.place.id),
                &msg.sender_open_id,
            )
        };

        // 常规群内 @机器人 @某人（且目标项目已绑定飞书多维表，且非本人快捷自派或显式 /analyze·/fix）
        // -> 走有主定向指派（写多维表 + 建胶囊 + S2 定向待接手卡，不静默启动他人桌面端）
        if has_bitable && !is_self_mention && !is_explicit_fast {
            if !already_seen() && handle_intake_message(hub, api, &msg, &intake_candidate, None, collab_notice.as_deref()).await {
                mark_received();
            }
            return;
        }

        // 其余情形（目标项目未绑多维表，或本人自派 / 显式 /analyze·/fix）-> 直派该被 @ 人（严禁未绑定回落发送人本人！）
        if mark_received() == 0 {
            return;
        }
        let target_bound = {
            let db = hub.db();
            lookup_bound_member(&db, &primary_mention.open_id).ok().flatten()
        };
        let Some((target_uid, target_name)) = target_bound else {
            let mname = if primary_mention.name.trim().is_empty() {
                "该成员"
            } else {
                primary_mention.name.trim()
            };
            let card = CardOut {
                title: Some(format!("被指派人 @{mname} 尚未绑定团队飞书账号")),
                template: CardTemplate::Orange,
                markdown: format!(
                    "成员 **@{mname}** 尚未在 DevPulse 绑定团队飞书身份，无法直接派活到其本机（已拦截，**绝不会回落派给发消息人本人**）。\n\n请先让 **@{mname}** 在桌面端「团队 → 飞书」完成绑定，或先为目标项目绑定飞书多维表后改走群内定向提单入池。"
                ),
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
            return;
        };

        let clean_raw = strip_analyze_prefix(&raw_prompt);
        // 他人发起绝不允许直接进入 execute 改代码（仅被指派执行人本人发 /fix 等才允许）
        let allow_direct_exec = is_self_mention;
        dispatch_to_team_member(
            hub,
            api,
            &msg,
            &target_uid,
            &target_name,
            None,
            project_hint,
            force_new,
            clean_raw,
            allow_direct_exec,
            None,
            Some(msg.sender_open_id.clone()),
        )
        .await;
        return;
    }

    // 5. 单聊直接发消息 -> 派活给发消息人本人桌面端
    if mark_received() == 0 {
        return;
    }
    let resolved = {
        let db = hub.db();
        lookup_bound_member(&db, &msg.sender_open_id).ok().flatten()
    };
    let Some((target_uid, target_name)) = resolved else {
        let card = CardOut {
            title: Some("尚未绑定团队飞书账号".into()),
            template: CardTemplate::Orange,
            markdown: "未找到已绑定该飞书账号的 DevPulse 团队成员。请在 DevPulse 桌面端进入「**团队 → 飞书**」或「**设置 → 飞书**」完成本人飞书身份绑定（获取 6 位绑定口令后单聊发送 `绑定 <6位口令>`，也可在高级设置中使用浏览器授权；未绑定也可使用 `#项目名 提单 问题描述` 免账号提单）。".into(),
            ..Default::default()
        };
        let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        return;
    };

    let clean_raw = strip_analyze_prefix(&raw_prompt);
    dispatch_to_team_member(
        hub,
        api,
        &msg,
        &target_uid,
        &target_name,
        None,
        project_hint,
        force_new,
        clean_raw,
        true,
        None,
        Some(msg.sender_open_id.clone()),
    )
    .await;
}

async fn handle_pool_query_command(hub: &Hub, api: &FeishuBotApi, msg: &InboundMessage) {
    let bound = {
        let db = hub.db();
        lookup_bound_member(&db, &msg.sender_open_id).ok().flatten()
    };
    let (title, body) = match bound {
        Some((target_uid, target_name)) => {
            let db = hub.db();
            let st = db.prepare(
                "SELECT c.no, c.title, c.status, hp.name, p0.no
                 FROM capsules c
                 LEFT JOIN hub_projects hp ON hp.id = c.project_id
                 LEFT JOIN capsules p0 ON p0.id = c.parent_id
                 WHERE (c.to_user=?1 AND c.status IN ('open','accepted'))
                    OR (c.status='pool' AND c.to_user IS NULL AND (c.parent_id IS NULL OR COALESCE(c.intended_assignee_open_id,'')='')
                        AND EXISTS(SELECT 1 FROM hub_projects p WHERE p.id=c.project_id AND p.archived_at IS NULL
                                   AND (p.visibility='team' OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?1))))
                 ORDER BY (c.to_user=?1) DESC, c.updated_at DESC LIMIT 8",
            );
            let body = match st {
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
                                "open" => "待接手",
                                "accepted" => "处理中",
                                _ => status.as_str(),
                            };
                            let of = r.get::<_, Option<i64>>(4)?.map(|n| format!(" · 属于需求 H-{n}")).unwrap_or_default();
                            Ok(format!("- `#H-{no}` [{st_lbl}] {title}{p}{of}"))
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
            };
            (format!("{target_name} 的协作胶囊与待认领池"), body)
        }
        None => {
            // 免绑定提单人也可查本群或本人提交的单据进展
            let db = hub.db();
            let st = db.prepare(
                "SELECT c.no, c.title, c.status, hp.name, p0.no
                 FROM capsules c
                 LEFT JOIN hub_projects hp ON hp.id = c.project_id
                 LEFT JOIN capsules p0 ON p0.id = c.parent_id
                 LEFT JOIN feishu_capsule_cards fc ON fc.capsule_id = c.id
                 WHERE (c.reporter_open_id = ?1 OR (?2 != '' AND fc.chat_id = ?2))
                   AND c.status IN ('pool','open','accepted')
                 ORDER BY c.updated_at DESC LIMIT 8",
            );
            let chat_filter = if msg.place.kind == ChatKind::Group {
                msg.place.id.as_str()
            } else {
                ""
            };
            let body = match st {
                Ok(mut stmt) => {
                    let rows: Vec<String> = stmt
                        .query_map(params![msg.sender_open_id, chat_filter], |r| {
                            let no: i64 = r.get(0)?;
                            let title: String = r.get(1)?;
                            let status: String = r.get(2)?;
                            let proj: Option<String> = r.get(3)?;
                            let p = proj.map(|s| format!("（{s}）")).unwrap_or_default();
                            let st_lbl = match status.as_str() {
                                "pool" => "待认领",
                                "open" => "待接手",
                                "accepted" => "处理中",
                                _ => status.as_str(),
                            };
                            let of = r.get::<_, Option<i64>>(4)?.map(|n| format!(" · 属于需求 H-{n}")).unwrap_or_default();
                            Ok(format!("- `#H-{no}` [{st_lbl}] {title}{p}{of}"))
                        })
                        .ok()
                        .map(|it| it.filter_map(Result::ok).collect())
                        .unwrap_or_default();
                    if rows.is_empty() {
                        "当前暂无你提交或本群进行中的提单。直接在群里 `@机器人 #项目名 问题描述` 即可免账号提单入池。".into()
                    } else {
                        rows.join("\n")
                    }
                }
                Err(_) => "读取提单进展失败".into(),
            };
            ("当前提单进展".into(), body)
        }
    };
    let card = CardOut {
        title: Some(title),
        template: CardTemplate::Blue,
        markdown: body,
        ..Default::default()
    };
    let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
}

/// 处理引用回复机器人卡片：返回 `Some(true)` 表示已处理（含拦截），`None` 表示未命中已知卡片。
async fn handle_quoted_card_reply(
    hub: &Hub,
    api: &FeishuBotApi,
    msg: &InboundMessage,
    raw_prompt: &str,
    dedup_id: &str,
) -> Option<bool> {
    let parent_id = msg.parent_id.as_deref()?.trim();
    if parent_id.is_empty() {
        return None;
    }

    // 1. 先检查是否命中活跃派活/分析卡片（feishu_dispatches）
    #[allow(clippy::type_complexity)]
    let dispatch_hit: Option<(
        String,
        String,
        String,
        Option<String>,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        String,
    )> = {
        let db = hub.db();
        db.query_row(
            "SELECT d.id, d.target_user_id, u.display_name, d.task_id, d.sender_open_id,
                    d.reporter_open_id, d.capsule_id, d.project_id, d.project_hint, d.status, d.mode
             FROM feishu_dispatches d
             JOIN users u ON u.id = d.target_user_id
             WHERE d.reply_card_id = ?1
               AND u.id NOT IN (SELECT user_id FROM disabled_users)
             ORDER BY d.created_at DESC
             LIMIT 1",
            [parent_id],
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
                ))
            },
        )
        .optional()
        .ok()
        .flatten()
    };

    if let Some((
        _disp_id,
        target_uid,
        target_name,
        parent_task_id,
        disp_sender_oid,
        disp_reporter_oid,
        capsule_id,
        disp_project_id,
        disp_project_hint,
        disp_status,
        disp_mode,
    )) = dispatch_hit
    {
        let inserted = hub
            .db()
            .execute(
                "INSERT OR IGNORE INTO feishu_webhook_events(event_id,event_type,doc_token,received_at) VALUES (?1,'im.message.receive_v1',?2,?3)",
                params![dedup_id, msg.message_id, now_ms()],
            )
            .unwrap_or(0);
        if inserted == 0 {
            return Some(true);
        }

        let (target_bound_oid, cap_reporter_oid) = {
            let db = hub.db();
            let t_oid: Option<String> = db
                .query_row(
                    "SELECT open_id FROM feishu_member_bindings WHERE user_id=?1",
                    [&target_uid],
                    |r| r.get(0),
                )
                .optional()
                .ok()
                .flatten();
            let c_rep = capsule_id
                .as_deref()
                .and_then(|cid| lookup_capsule_reporter_open_id(&db, cid));
            (t_oid, c_rep)
        };

        let caller_oid = msg.sender_open_id.trim();
        let is_executor = !caller_oid.is_empty() && target_bound_oid.as_deref() == Some(caller_oid);
        let is_reporter_or_sender = !caller_oid.is_empty()
            && (disp_sender_oid == caller_oid
                || disp_reporter_oid.as_deref() == Some(caller_oid)
                || cap_reporter_oid.as_deref() == Some(caller_oid));

        if !is_executor && !is_reporter_or_sender {
            let card = CardOut {
                title: Some("无权引用补充此任务".into()),
                template: CardTemplate::Grey,
                markdown: format!(
                    "该任务由 **{target_name}** 处理中，仅原提单人或执行人本人可引用此卡片补充信息。"
                ),
                muted: true,
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
            return Some(true);
        }

        let clean_text = raw_prompt.trim();
        if clean_text.is_empty() {
            let card = CardOut {
                title: Some("请输入补充内容".into()),
                template: CardTemplate::Grey,
                markdown: "引用卡片时请附带具体补充说明或确认意见。".into(),
                muted: true,
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
            return Some(true);
        }

        // 执行中（S6a）非执行人回复：仅记入胶囊评论提醒执行人，严禁向写代码 Agent 会话注入指令
        if !is_executor && disp_mode == "execute" && disp_status == "running" {
            let actor_name = resolve_feishu_actor_name(hub, api, &msg.place.id, caller_oid, msg.sender_name.as_deref()).await;
            let (bound_uid, note_seq) = {
                let mut conn = hub.db();
                let res: rusqlite::Result<(Option<String>, Option<i64>)> = (|| {
                    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    let buid = lookup_bound_member(&tx, caller_oid)?.map(|(u, _)| u);
                    let actor_uid = buid.as_deref().unwrap_or("feishu-reporter");
                    let now = now_ms();
                    if let Some(ref cid) = capsule_id {
                        tx.execute(
                            "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,actor_open_id,created_at)
                             VALUES (?1,?2,?3,'comment',?4,?5,?6,?7)",
                            params![new_id(), cid, actor_uid, clean_text, actor_name, caller_oid, now],
                        )?;
                        tx.execute("UPDATE capsules SET updated_at=?1 WHERE id=?2", params![now, cid])?;
                    }
                    let seq = push_event(
                        &tx,
                        &target_uid,
                        actor_uid,
                        "capsule_comment",
                        capsule_id.as_deref().unwrap_or(parent_id),
                        &format!("{actor_name} 在飞书补充了说明"),
                        &truncate_preview(clean_text, 160),
                    )?;
                    tx.commit()?;
                    Ok((buid, seq))
                })();
                res.unwrap_or((None, None))
            };
            if let Some(seq) = note_seq {
                hub.stream.notify_user_event(&target_uid, seq);
            }
            if let Some(ref pid) = disp_project_id {
                hub.stream
                    .notify_capsule_project(pid, None, now_ms(), bound_uid.as_deref().unwrap_or("feishu-reporter"));
            }
            let card = CardOut {
                title: Some("已记录补充说明".into()),
                template: CardTemplate::Blue,
                markdown: format!(
                    "已记录你的补充说明并提醒执行人 **{target_name}**（当前处于写代码执行阶段，为保障工作区安全不直接打断执行会话）。"
                ),
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
            return Some(true);
        }

        // 分析/待确认阶段：
        // - 仅执行人本人允许触发 execute（确认执行 / /fix）；
        // - 原提单人（含免绑定 PM/QA）即使发“开始执行 / /fix”也强制锁定 mode='analysis' 只读复核！
        let effective_reporter = disp_reporter_oid
            .or(cap_reporter_oid)
            .or_else(|| (!disp_sender_oid.is_empty()).then_some(disp_sender_oid));
        let allow_exec = is_executor;
        dispatch_to_team_member(
            hub,
            api,
            &msg,
            &target_uid,
            &target_name,
            parent_task_id,
            disp_project_hint,
            false,
            clean_text.to_string(),
            allow_exec,
            capsule_id,
            effective_reporter,
        )
        .await;
        return Some(true);
    }

    // 2. 再检查是否命中提单卡 / 定向卡 / 已认领待启动卡（feishu_capsule_cards 或旧版 source_meta_json.intake_card_message_id）
    #[allow(clippy::type_complexity)]
    let card_hit: Option<(String, i64, String, String, String, Option<String>, Option<String>, String)> = {
        let db = hub.db();
        let exact = db
            .query_row(
                "SELECT fc.capsule_id, c.no, fc.project_id, fc.reporter_open_id, c.status,
                        fc.intended_assignee_open_id, c.to_user, c.title
                 FROM feishu_capsule_cards fc
                 JOIN capsules c ON c.id = fc.capsule_id
                 WHERE fc.card_message_id = ?1",
                [parent_id],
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
                    ))
                },
            )
            .optional()
            .ok()
            .flatten();
        if exact.is_some() {
            exact
        } else {
            let needle = format!("\"intake_card_message_id\":\"{parent_id}\"");
            db.query_row(
                "SELECT c.id, c.no, COALESCE(c.project_id,''), COALESCE(c.reporter_open_id,''),
                        c.status, c.intended_assignee_open_id, c.to_user, c.title
                 FROM capsules c
                 WHERE c.source_meta_json LIKE ?1
                 ORDER BY c.updated_at DESC LIMIT 1",
                [format!("%{needle}%")],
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
                    ))
                },
            )
            .optional()
            .ok()
            .flatten()
        }
    };

    let (cap_id, cap_no, project_id, card_reporter_oid, cap_status, intended_oid, to_user, cap_title) = card_hit?;
    let inserted = hub
        .db()
        .execute(
            "INSERT OR IGNORE INTO feishu_webhook_events(event_id,event_type,doc_token,received_at) VALUES (?1,'im.message.receive_v1',?2,?3)",
            params![dedup_id, msg.message_id, now_ms()],
        )
        .unwrap_or(0);
    if inserted == 0 {
        return Some(true);
    }

    let caller_oid = msg.sender_open_id.trim();
    let (is_allowed, bound_uid, bound_name) = {
        let db = hub.db();
        let effective_rep_oid = if !card_reporter_oid.is_empty() {
            Some(card_reporter_oid.clone())
        } else {
            lookup_capsule_reporter_open_id(&db, &cap_id)
        };
        let is_reporter = !caller_oid.is_empty() && effective_rep_oid.as_deref() == Some(caller_oid);
        let is_intended = !caller_oid.is_empty() && intended_oid.as_deref() == Some(caller_oid);
        let bound = lookup_bound_member(&db, caller_oid).ok().flatten();
        let is_claimer_or_proj_member = match bound.as_ref() {
            Some((uid, _)) => {
                to_user.as_deref() == Some(uid.as_str())
                    || (!project_id.is_empty()
                        && crate::projects::can_access_project(&db, uid, &project_id).unwrap_or(false))
            }
            None => false,
        };
        (
            is_reporter || is_intended || is_claimer_or_proj_member,
            bound.as_ref().map(|(u, _)| u.clone()),
            bound.map(|(_, n)| n),
        )
    };

    if !is_allowed {
        let card = CardOut {
            title: Some("无权在此提单补充信息".into()),
            template: CardTemplate::Grey,
            markdown: format!(
                "仅原提单人或该项目成员可引用 `#H-{cap_no}` 提单卡补充信息（已拦截，未写入单据）。"
            ),
            muted: true,
            ..Default::default()
        };
        let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        return Some(true);
    }

    if matches!(cap_status.as_str(), "cancelled" | "done") {
        let state_lbl = if cap_status == "done" { "已完成" } else { "已取消" };
        let card = CardOut {
            title: Some(format!("#H-{cap_no} {state_lbl}")),
            template: CardTemplate::Grey,
            markdown: format!("单据 `#H-{cap_no}` 当前已{state_lbl}，如需新问题请直接 `@机器人 #项目名 问题描述` 新建提单。"),
            muted: true,
            ..Default::default()
        };
        let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        return Some(true);
    }

    let supplement = raw_prompt.trim();
    if supplement.is_empty() {
        let card = CardOut {
            title: Some("请填写补充说明内容".into()),
            template: CardTemplate::Grey,
            markdown: "引用提单卡时请直接输入要补充的复现步骤、日志或背景说明。".into(),
            muted: true,
            ..Default::default()
        };
        let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        return Some(true);
    }

    let actor_name = match bound_name {
        Some(n) => n,
        None => resolve_feishu_actor_name(hub, api, &msg.place.id, caller_oid, msg.sender_name.as_deref()).await,
    };
    let actor_uid = bound_uid.as_deref().unwrap_or("feishu-reporter");
    let now = now_ms();
    let mut holder_seqs: Vec<(String, i64)> = Vec::new();
    let notify_seq = {
        let mut conn = hub.db();
        let res: rusqlite::Result<Option<i64>> = (|| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let cur_body: String = tx
                .query_row("SELECT body FROM capsules WHERE id=?1", [&cap_id], |r| r.get(0))
                .unwrap_or_default();
            let appended_line = format!("[补充 · {actor_name}] {supplement}");
            let new_body = if cur_body.trim().is_empty() {
                appended_line.clone()
            } else {
                let mut combined = format!("{}\n\n{appended_line}", cur_body.trim_end());
                if combined.len() > 8000 {
                    combined = truncate_preview(&combined, 4000);
                }
                combined
            };
            tx.execute(
                "UPDATE capsules SET body=?1, updated_at=?2 WHERE id=?3",
                params![new_body, now, cap_id],
            )?;
            tx.execute(
                "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,actor_open_id,created_at)
                 VALUES (?1,?2,?3,'comment',?4,?5,?6,?7)",
                params![new_id(), cap_id, actor_uid, supplement, actor_name, caller_oid, now],
            )?;
            // 补充在需求卡上：告知所有还没完成的子任务负责人
            for holder in crate::collab::open_holders(&tx, &cap_id)? {
                if let Some(s) = push_event(
                    &tx,
                    &holder,
                    actor_uid,
                    "capsule_comment",
                    &cap_id,
                    &format!("#H-{cap_no} 新补充说明"),
                    &format!("{actor_name}：{cap_title}"),
                )? {
                    holder_seqs.push((holder, s));
                }
            }
            let seq = if let Some(ref target_u) = to_user {
                push_event(
                    &tx,
                    target_u,
                    actor_uid,
                    "capsule_comment",
                    &cap_id,
                    &format!("#H-{cap_no} 新补充说明"),
                    &format!("{actor_name}：{cap_title}"),
                )?
            } else {
                None
            };
            let _ = crate::feishu_sync::enqueue_writeback_in_tx(
                &tx,
                &cap_id,
                "supplement",
                json!({ "actor_name": actor_name, "text": supplement }),
            );
            tx.commit()?;
            Ok(seq)
        })();
        res.ok().flatten()
    };

    hub.notify_writeback();

    for (uid, seq) in holder_seqs {
        hub.stream.notify_user_event(&uid, seq);
    }
    if let (Some(target_u), Some(seq)) = (to_user.as_deref(), notify_seq) {
        hub.stream.notify_user_event(target_u, seq);
    }
    if !project_id.is_empty() {
        hub.stream
            .notify_capsule_project(&project_id, Some(format!("#H-{cap_no}")), now, actor_uid);
    }
    let _ = api.add_glance_reaction(&msg.message_id).await;
    let card = CardOut {
        title: Some(format!("已补充至 #H-{cap_no}")),
        template: CardTemplate::Blue,
        markdown: format!(
            "**{actor_name}** 补充：{}\n\n<font color='grey'>已记录到协作胶囊（当前不会自动启动任何本机 Agent）。</font>",
            truncate_preview(supplement, 200)
        ),
        ..Default::default()
    };
    let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
    Some(true)
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_to_team_member(
    hub: &Hub,
    api: &FeishuBotApi,
    msg: &InboundMessage,
    target_uid: &str,
    target_name: &str,
    parent_task_id: Option<String>,
    project_hint: Option<String>,
    force_new: bool,
    raw_prompt: String,
    allow_direct_exec: bool,
    explicit_capsule_id: Option<String>,
    reporter_open_id: Option<String>,
) {
    if raw_prompt.trim().is_empty() {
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

    // 默认一律先只读分析定位；仅在执行人本人显式写「直接修 / /fix」或引用分析卡回复「开始执行」时直接进写代码阶段
    let wants_direct_exec = is_direct_execute_prompt(&raw_prompt)
        || (parent_task_id.is_some() && !force_new && is_confirm_execute_reply(&raw_prompt));
    let direct_exec = allow_direct_exec && wants_direct_exec;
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
                crate::projects::can_access_project(&db, target_uid, &hp_id).unwrap_or(false)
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

    // 目标成员在线桌面端均回报本机无已就绪 Agent：先发引导卡并唤醒其桌面端绑定入口，不入队失败派活
    if hub.bot.user_known_no_ready_agent(target_uid) {
        let title_preview = truncate_preview(&prompt, 48);
        let card = need_agent_card(
            &title_preview,
            Some(target_name),
            &format!("{target_name} 的在线 DevPulse 桌面端暂未检测到已启用并登录的 Agent。"),
        );
        let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        let seq = {
            let db = hub.db();
            push_event(
                &db,
                target_uid,
                "feishu-bot",
                "feishu_need_agent",
                &msg.message_id,
                &format!("飞书任务需先绑定 Agent：{title_preview}"),
                "本机暂无已就绪 Agent，请前往「设置 → Agent」启用并登录任意 CLI 后重试。",
            )
            .ok()
            .flatten()
        };
        if let Some(s) = seq {
            hub.stream.notify_user_event(target_uid, s);
        }
        return;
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
    let readonly_note = if wants_direct_exec && !allow_direct_exec {
        "（非执行人回复已按安全规则锁定为只读分析，不修改任何文件）"
    } else {
        "（不修改文件）"
    };
    let initial_card = CardOut {
        title: Some(if dispatch_mode == "analysis" {
            format!("已受理（只读分析）· 派给 {target_name}{proj_label}")
        } else {
            format!("已受理 · 派给 {target_name}{proj_label}")
        }),
        template: CardTemplate::Blue,
        markdown: if dispatch_mode == "analysis" {
            format!(
                "{}\n\n<font color='grey'>发起人：{sender_display} · 等待 {target_name} 的 DevPulse 桌面端先只读分析定位{readonly_note}…</font>",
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
    // 先入库再回「已受理」，避免卡片说已受理而派活并没有保存
    let now = now_ms();
    let saved: rusqlite::Result<usize> = (|| {
    let db = hub.db();
    let linked_capsule_id = explicit_capsule_id
        .or_else(|| resolve_dispatch_capsule_id(&db, resolved_project_id.as_deref(), msg.parent_id.as_deref(), &prompt));
    let effective_reporter = reporter_open_id.or_else(|| {
        linked_capsule_id
            .as_deref()
            .and_then(|cid| lookup_capsule_reporter_open_id(&db, cid))
    });
    db.execute(
            "INSERT OR IGNORE INTO feishu_dispatches
             (id, target_user_id, sender_open_id, sender_name, reporter_open_id, chat_id, chat_type, chat_name,
              message_id, parent_id, parent_task_id, project_id, project_hint, force_new, mode, prompt,
              capsule_id, status, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,'queued',?18,?18)",
            params![
                dispatch_id,
                target_uid,
                msg.sender_open_id,
                msg.sender_name,
                effective_reporter,
                msg.place.id,
                msg.place.kind.as_str(),
                msg.place.name,
                msg.message_id,
                msg.parent_id,
                if force_new { None } else { parent_task_id },
                resolved_project_id,
                project_hint,
                if force_new { 1 } else { 0 },
                dispatch_mode,
                prompt,
                linked_capsule_id,
                now
            ],
        )
    })();
    match saved {
        Ok(0) => return, // 同一条消息已经派过
        Ok(_) => {}
        Err(e) => {
            eprintln!("[devpulse-hub] 保存飞书派活失败：{e}");
            let card = CardOut {
                title: Some("派活没有保存，请重新发送".into()),
                template: CardTemplate::Orange,
                markdown: format!("团队中心写入失败，本次派活不会执行。\n\n<font color='grey'>原因：{e}</font>"),
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
            return;
        }
    }

    let reply_card_id = api.send_card(&msg.place, Some(&msg.message_id), &initial_card).await.ok();
    let (seq, moved_on) = {
        let db = hub.db();
        if let Some(ref mid) = reply_card_id {
            let _ = db.execute("UPDATE feishu_dispatches SET reply_card_id=?1 WHERE id=?2", params![mid, dispatch_id]);
        }
        // 发卡期间桌面端可能已经领取，此时把卡片刷新到最新进度
        let status: String = db
            .query_row("SELECT status FROM feishu_dispatches WHERE id=?1", [&dispatch_id], |r| r.get(0))
            .unwrap_or_default();
        let moved_on = if status == "running" { render_dispatch_progress(&db, &dispatch_id).ok().flatten() } else { None };
        let seq = push_event(
            &db,
            target_uid,
            "feishu-bot",
            "feishu_dispatch",
            &dispatch_id,
            &format!("飞书新派活（来自 {sender_display}）"),
            &truncate_preview(&prompt, 120),
        )
        .ok()
        .flatten();
        (seq, moved_on)
    };
    if let Some((card, place, mid)) = moved_on {
        let _ = api.update_card(&place, &mid, &card).await;
    }
    if let Some(seq) = seq {
        hub.stream.notify_user_event(target_uid, seq);
    }
}

fn has_explicit_dispatch_prefix(raw: &str) -> bool {
    let low = raw.trim().to_ascii_lowercase();
    for p in ["/analyze", "/fix", "/exec", "/execute", "/do", "/run"] {
        if low == p || low.starts_with(&format!("{p} ")) || low.starts_with(&format!("{p}\n")) {
            return true;
        }
    }
    false
}

/// 去掉 `/new` 与 `/analyze`、`/fix` 等派活前缀，保留 `#项目` 与正文。
fn strip_dispatch_prefix(raw: &str) -> String {
    let mut rest = raw.trim();
    loop {
        let word = rest.split_whitespace().next().unwrap_or("");
        if word.eq_ignore_ascii_case("/new") || (word.starts_with('/') && has_explicit_dispatch_prefix(word)) {
            rest = rest[word.len()..].trim_start();
        } else {
            return rest.to_string();
        }
    }
}

fn strip_analyze_prefix(raw: &str) -> String {
    let trimmed = raw.trim();
    let low = trimmed.to_ascii_lowercase();
    if low == "/analyze" {
        return String::new();
    }
    if low.starts_with("/analyze ") || low.starts_with("/analyze\n") {
        return trimmed["/analyze".len()..].trim().to_string();
    }
    trimmed.to_string()
}

fn lookup_capsule_reporter_open_id(db: &rusqlite::Connection, capsule_id: &str) -> Option<String> {
    let row: Option<(Option<String>, Option<String>)> = db
        .query_row(
            "SELECT reporter_open_id, source_meta_json FROM capsules WHERE id=?1",
            [capsule_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .ok()
        .flatten();
    let (direct, meta_raw) = row?;
    if let Some(oid) = direct.filter(|s| !s.trim().is_empty()) {
        return Some(oid);
    }
    meta_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.get("reporter_open_id").and_then(Value::as_str).map(str::to_string))
        .filter(|s| !s.trim().is_empty())
}

async fn resolve_feishu_actor_name(
    hub: &Hub,
    api: &FeishuBotApi,
    chat_id: &str,
    open_id: &str,
    msg_name: Option<&str>,
) -> String {
    if let Some(n) = msg_name.map(str::trim).filter(|s| !s.is_empty()) {
        return format!("{n}（飞书）");
    }
    if !open_id.is_empty() {
        let db_name: Option<String> = hub
            .db()
            .query_row(
                "SELECT reporter_name FROM capsules WHERE reporter_open_id=?1 AND reporter_name IS NOT NULL AND reporter_name != '' ORDER BY updated_at DESC LIMIT 1",
                [open_id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        if let Some(n) = db_name {
            return format!("{n}（飞书）");
        }
        if let Some(n) = api.resolve_member_name(Some(chat_id), open_id).await
            && !n.trim().is_empty()
        {
            return format!("{}（飞书）", n.trim());
        }
    }
    "飞书提单人".into()
}

const QUOTED_FETCH_TIMEOUT: Duration = Duration::from_secs(5);

fn merge_card_notices(a: Option<&str>, b: Option<&str>) -> Option<String> {
    let parts: Vec<&str> = [a, b]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("；"))
    }
}

async fn fetch_quoted_intake_context(
    hub: &Hub,
    api: &FeishuBotApi,
    msg: &InboundMessage,
    chat_id: Option<&str>,
) -> Option<crate::feishu_sync::QuotedIntakeContext> {
    let parent_id = msg
        .parent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let fetched = match tokio::time::timeout(QUOTED_FETCH_TIMEOUT, api.get_message(parent_id, chat_id)).await {
        Ok(Ok(m)) => m,
        Ok(Err(FeishuApiError::NotAllowed(_))) => {
            return Some(crate::feishu_sync::QuotedIntakeContext::Failed {
                parent_id: parent_id.to_string(),
                notice: "未拉到被引用消息原文（应用缺少读取消息权限 im:message:readonly 或消息不可见），当前仅保留本次提单正文。".into(),
            });
        }
        Ok(Err(_)) => {
            return Some(crate::feishu_sync::QuotedIntakeContext::Failed {
                parent_id: parent_id.to_string(),
                notice: "未拉到被引用消息原文（飞书接口读取失败），当前仅保留本次提单正文。".into(),
            });
        }
        Err(_) => {
            return Some(crate::feishu_sync::QuotedIntakeContext::Failed {
                parent_id: parent_id.to_string(),
                notice: "未拉到被引用消息原文（读取超时），当前仅保留本次提单正文。".into(),
            });
        }
    };

    if fetched.deleted {
        return Some(crate::feishu_sync::QuotedIntakeContext::Failed {
            parent_id: parent_id.to_string(),
            notice: "未拉到被引用消息原文（原消息已撤回），当前仅保留本次提单正文。".into(),
        });
    }

    let text = fetched.text.trim().to_string();
    if text.is_empty() {
        return Some(crate::feishu_sync::QuotedIntakeContext::Failed {
            parent_id: parent_id.to_string(),
            notice: "未拉到被引用消息原文（原消息无可读文本内容），当前仅保留本次提单正文。".into(),
        });
    }

    let sender_name = if fetched.sender_type == "user" {
        let from_hub = fetched.sender_open_id.as_deref().and_then(|oid| {
            let db = hub.db();
            lookup_bound_member(&db, oid)
                .ok()
                .flatten()
                .map(|(_, name)| name)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    db.query_row(
                        "SELECT feishu_name FROM feishu_member_bindings WHERE open_id=?1",
                        [oid],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .ok()
                    .flatten()
                    .and_then(|s| crate::feishu::clean_real_feishu_name(&s))
                })
        });
        from_hub.or_else(|| {
            fetched
                .sender_name
                .as_deref()
                .and_then(crate::feishu::clean_real_feishu_name)
        })
    } else {
        fetched
            .sender_name
            .as_deref()
            .and_then(crate::feishu::clean_real_feishu_name)
    };

    Some(crate::feishu_sync::QuotedIntakeContext::Fetched {
        parent_id: parent_id.to_string(),
        sender_name,
        text,
    })
}

async fn handle_intake_message(
    hub: &Hub,
    api: &FeishuBotApi,
    msg: &InboundMessage,
    intake: &crate::feishu_sync::ParsedIntake,
    collab: Option<&devpulse_feishu::collab::CollabSplit>,
    extra_notice: Option<&str>,
) -> bool {
    let bound_name: Option<String> = {
        let db = hub.db();
        lookup_bound_member(&db, &msg.sender_open_id)
            .ok()
            .flatten()
            .map(|(_, name)| name)
            .filter(|s| !s.trim().is_empty())
    };
    let reporter_name = bound_name
        .or_else(|| {
            msg.sender_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !devpulse_feishu::parser::is_placeholder_feishu_name(s))
                .map(str::to_string)
        });
    let reporter_name = match reporter_name {
        Some(n) => n,
        None => api
            .resolve_member_name(Some(&msg.place.id), &msg.sender_open_id)
            .await
            .filter(|s| !devpulse_feishu::parser::is_placeholder_feishu_name(s))
            .unwrap_or_else(|| {
                if !msg.sender_open_id.is_empty() {
                    devpulse_feishu::parser::display_person_name(&msg.sender_open_id, &HashMap::new())
                } else {
                    "飞书提单人".into()
                }
            }),
    };
    let resolved_chat_name = match msg.place.kind {
        ChatKind::Group => match msg.place.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(n) => Some(n.to_string()),
            None => api.resolve_chat_name(&msg.place.id).await,
        },
        ChatKind::Dm => None,
    };
    let assignee = msg.other_mentions.first().filter(|_| collab.is_none());
    let assignee_oid = assignee.map(|m| m.open_id.as_str());
    let assignee_name = assignee.map(|m| m.name.as_str());
    let chat_id_opt = (msg.place.kind == ChatKind::Group).then_some(msg.place.id.as_str());
    let quoted_ctx = fetch_quoted_intake_context(hub, api, msg, chat_id_opt).await;

    match crate::feishu_sync::create_intake_from_feishu_in_chat_with_quote(
        hub,
        api,
        intake,
        chat_id_opt,
        if msg.message_id.is_empty() {
            &msg.event_id
        } else {
            &msg.message_id
        },
        &msg.sender_open_id,
        &reporter_name,
        assignee_oid,
        assignee_name,
        quoted_ctx.as_ref(),
        collab,
    )
    .await
    {
        Ok(outcome) => {
            if outcome.replayed {
                if outcome.replayed_from_window {
                    let _ = api.add_glance_reaction(&msg.message_id).await;
                    let dup_card = CardOut {
                        title: Some(format!("已自动去重 · #H-{}", outcome.capsule_no)),
                        template: CardTemplate::Grey,
                        markdown: format!(
                            "**{}**\n\n<font color='grey'>1 分钟内已存在相同提单 `#H-{}`，已自动关联原单据，未重复写入多维表与待认领池。</font>",
                            outcome.title, outcome.capsule_no
                        ),
                        buttons: Vec::new(),
                        muted: true,
                    };
                    let _ = api.send_card(&msg.place, Some(&msg.message_id), &dup_card).await;
                }
                return true;
            }
            let _ = api.add_glance_reaction(&msg.message_id).await;
            if outcome.collab {
                {
                    let db = hub.db();
                    if let Some(ref cname) = resolved_chat_name {
                        let _ = db.execute(
                            "UPDATE feishu_capsule_cards SET chat_name=?1
                             WHERE capsule_id IN (SELECT id FROM capsules WHERE id=?2 OR parent_id=?2)",
                            params![cname, outcome.capsule_id],
                        );
                    }
                    if let Some(n) = extra_notice {
                        let _ = crate::collab::set_meta(&db, &outcome.capsule_id, "intake_notice", Some(json!(n)));
                    }
                }
                crate::collab::send_pending_cards(hub, api, &outcome.capsule_id).await;
                return true;
            }
            let is_directed = outcome.intended_assignee_open_id.is_some();
            let assignee_display = outcome
                .assigned_to_name
                .as_deref()
                .or(outcome.intended_assignee_name.as_deref())
                .unwrap_or("指定成员");
            let card_stage = if is_directed { "directed_open" } else { "pool" };
            let now = now_ms();
            let card_reporter_label = if outcome.reporter_unbound && !reporter_name.contains("未绑定") {
                format!("{reporter_name}（飞书未绑定）")
            } else {
                reporter_name.clone()
            };

            // 在发卡前先在本地事务落盘卡片状态与不透明按钮令牌，避免发卡与回调竞态
            let tokens: HashMap<&'static str, String> = if !outcome.capsule_id.is_empty() {
                let mut conn = hub.db();
                let res: rusqlite::Result<HashMap<&'static str, String>> = (|| {
                    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                    tx.execute(
                        "INSERT INTO feishu_capsule_cards
                         (capsule_id, project_id, chat_id, chat_type, chat_name, source_message_id, card_message_id,
                          reporter_open_id, reporter_name, intended_assignee_open_id, intended_assignee_name,
                          card_stage, card_revision, active_dispatch_id, updated_at)
                         VALUES (?1,?2,?3,?4,?5,?6,'',?7,?8,?9,?10,?11,1,NULL,?12)
                         ON CONFLICT(capsule_id) DO UPDATE SET
                           chat_name=COALESCE(excluded.chat_name, feishu_capsule_cards.chat_name),
                           card_stage=excluded.card_stage,
                           intended_assignee_open_id=excluded.intended_assignee_open_id,
                           intended_assignee_name=excluded.intended_assignee_name,
                           updated_at=excluded.updated_at",
                        params![
                            outcome.capsule_id,
                            outcome.project_id,
                            msg.place.id,
                            msg.place.kind.as_str(),
                            resolved_chat_name,
                            msg.message_id,
                            msg.sender_open_id,
                            reporter_name,
                            outcome.intended_assignee_open_id,
                            outcome.intended_assignee_name.as_deref().or(outcome.assigned_to_name.as_deref()),
                            card_stage,
                            now
                        ],
                    )?;
                    let actions: &[&'static str] = if is_directed {
                        &["accept_analyze", "accept_only", "return_pool", "cancel_intake"]
                    } else {
                        &["claim_analyze", "claim_only", "cancel_intake"]
                    };
                    let map = issue_capsule_card_tokens_in_tx(&tx, &outcome.capsule_id, 1, actions)?;
                    tx.commit()?;
                    Ok(map)
                })();
                res.unwrap_or_default()
            } else {
                HashMap::new()
            };

            let card_notice = merge_card_notices(
                outcome.group_notice.as_deref(),
                outcome.quote_notice.as_deref(),
            );
            let card_notice = merge_card_notices(card_notice.as_deref(), extra_notice);
            let card = if is_directed {
                directed_intake_card_with_group(
                    outcome.capsule_no,
                    &outcome.project_name,
                    assignee_display,
                    outcome.assignee_unbound,
                    &outcome.title,
                    &outcome.description,
                    &card_reporter_label,
                    (!outcome.source_url.is_empty()).then_some(outcome.source_url.as_str()),
                    outcome.group_label.as_deref(),
                    card_notice.as_deref(),
                    tokens.get("accept_analyze").cloned().unwrap_or_else(|| random_token("hca")),
                    tokens.get("accept_only").cloned().unwrap_or_else(|| random_token("hca")),
                    tokens.get("return_pool").cloned().unwrap_or_else(|| random_token("hca")),
                    tokens.get("cancel_intake").cloned().unwrap_or_else(|| random_token("hca")),
                )
            } else {
                pool_intake_card_with_group(
                    outcome.capsule_no,
                    &outcome.project_name,
                    &outcome.title,
                    &outcome.description,
                    &card_reporter_label,
                    (!outcome.source_url.is_empty()).then_some(outcome.source_url.as_str()),
                    outcome.group_label.as_deref(),
                    card_notice.as_deref(),
                    tokens.get("claim_analyze").cloned().unwrap_or_else(|| random_token("hca")),
                    tokens.get("claim_only").cloned().unwrap_or_else(|| random_token("hca")),
                    tokens.get("cancel_intake").cloned().unwrap_or_else(|| random_token("hca")),
                )
            };
            let card_mid = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
            if !outcome.capsule_id.is_empty() {
                let db = hub.db();
                if let Ok(ref mid) = card_mid && !mid.is_empty() {
                    let _ = db.execute(
                        "UPDATE feishu_capsule_cards SET card_message_id=?1, updated_at=?2 WHERE capsule_id=?3",
                        params![mid, now_ms(), outcome.capsule_id],
                    );
                }
                let existing: Option<String> = db
                    .query_row("SELECT source_meta_json FROM capsules WHERE id=?1", [&outcome.capsule_id], |r| r.get(0))
                    .optional()
                    .ok()
                    .flatten();
                let mut obj = existing
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                if let Ok(mid) = card_mid && !mid.is_empty() {
                    obj.insert("intake_card_message_id".into(), json!(mid));
                }
                if let Some(ref cname) = resolved_chat_name {
                    obj.insert("chat_name".into(), json!(cname));
                }
                obj.insert("sender_name".into(), json!(reporter_name));
                obj.insert("reporter_unbound".into(), json!(outcome.reporter_unbound));
                if let Ok(encoded) = serde_json::to_string(&Value::Object(obj)) {
                    let _ = db.execute(
                        "UPDATE capsules SET source_meta_json=?1 WHERE id=?2",
                        params![encoded, outcome.capsule_id],
                    );
                }
            }
        }
        Err(crate::feishu_sync::IntakeError::MissingDescription) => {
            let extra = match quoted_ctx {
                Some(crate::feishu_sync::QuotedIntakeContext::Failed { notice, .. }) => {
                    format!("{notice}\n\n")
                }
                _ => String::new(),
            };
            let card = CardOut {
                title: Some("请补充提单描述".into()),
                template: CardTemplate::Orange,
                markdown: format!("{extra}格式示例：`@机器人 #项目名 支付回调偶发超时，需要加幂等重试`"),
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
                markdown: format!("{hint_msg}\n\n{list}\n\n示例：`@机器人 #项目标识 问题描述`"),
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        }
        Err(crate::feishu_sync::IntakeError::AssigneeUnauthorized { project_name, assignee_name }) => {
            let card = CardOut {
                title: Some(format!("无权指派至项目 `{project_name}`")),
                template: CardTemplate::Orange,
                markdown: format!(
                    "成员 **{assignee_name}** 不在私有项目 `{project_name}` 成员列表中，已按项目资产隔离策略拦截本次定向指派。"
                ),
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        }
        Err(crate::feishu_sync::IntakeError::CollabRejected { project_name, reasons }) => {
            let card = CardOut {
                title: Some("未生成协作单".into()),
                template: CardTemplate::Orange,
                markdown: format!(
                    "项目 `{project_name}` 的协作单包含无法参与的成员，本次没有写入多维表，也没有生成任何子任务：\n\n{}\n\n请先由项目维护者添加成员，或去掉这些成员后重发。",
                    reasons.iter().map(|r| format!("- {r}")).collect::<Vec<_>>().join("\n")
                ),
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
            return false;
        }
    }
    true
}

fn verify_done_card(demo: bool, bot_name: &str, operator: Option<&str>) -> CardOut {
    if demo { demo_done_card() } else { verify_confirmed_card(bot_name, operator) }
}

pub(crate) async fn handle_hub_card_action(hub: &Hub, api: &FeishuBotApi, action: InboundCardAction) -> Option<Value> {
    // 0. 优先处理「双向验证测试卡片」按钮回执
    let verify_hit = {
        let now = now_ms();
        let mut g = hub.bot.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(item) = g.pending_verifies.get_mut(&action.token) {
            if item.confirmed_at.is_some() {
                let done_card = verify_done_card(item.demo, &item.bot_name, item.confirmed_by.as_deref());
                return Some(card_callback_response(
                    "info",
                    "已经确认过了，不用重复点",
                    Some((&done_card, &action.place)),
                ));
            }
            if item.expires_at <= now {
                return Some(card_callback_response("warning", "这张卡片已过期，请在 DevPulse 里重新发一张", None));
            }
            if !item.open_id.is_empty() && item.open_id != action.operator_open_id {
                return Some(card_callback_response("warning", "只有收到卡片的本人可以点这个按钮", None));
            }
            item.confirmed_at = Some(now);
            item.confirmed_by = action.operator_name.clone();
            let hit = (
                item.demo,
                item.user_id.clone(),
                item.bot_name.clone(),
                item.ping_id.clone(),
                action.operator_name.clone(),
            );
            g.last_verified_at = Some(now);
            Some(hit)
        } else {
            None
        }
    };
    if let Some((demo, user_id, bot_name, ping_id, confirmed_by)) = verify_hit {
        // 改卡必须随回调响应返回：响应前调用 PATCH 改卡会被飞书用原卡片还原，按钮看起来没有变化。
        let done_card = verify_done_card(demo, &bot_name, confirmed_by.as_deref());
        let seq = {
            let db = hub.db();
            push_event(
                &db,
                &user_id,
                &user_id,
                "feishu_verify_confirmed",
                &ping_id,
                "飞书双向验证已通过",
                &format!("已收到飞书验证卡片回执（{ping_id}）"),
            )
            .ok()
        };
        if let Some(Some(seq)) = seq {
            hub.stream.notify_user_event(&user_id, seq);
        }
        return Some(card_callback_response(
            "success",
            "已收到，DevPulse 那边已经变绿",
            Some((&done_card, &action.place)),
        ));
    }

    let row: Option<(String, String, String, String, String, String, String, Option<String>, bool)> = {
        let db = hub.db();
        match db
            .query_row(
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
        {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("查询飞书审批记录失败：{e}");
                eprintln!("[devpulse-hub] {msg}");
                api.record_callback_error(msg.clone());
                return Some(card_callback_response("error", &msg, None));
            }
        }
    };

    let Some((token_allow, dispatch_id, approval_id, target_uid, authorized_open_id, task_title, action_desc, existing_decision, is_allow)) = row else {
        if let Some(cap_resp) = handle_capsule_card_action(hub, api, &action).await {
            return Some(cap_resp);
        }
        return handle_hub_confirm_action(hub, api, action).await;
    };

    if existing_decision.is_some() {
        return Some(card_callback_response("info", "该审批已完成，无需重复点击", None));
    }
    if authorized_open_id.is_empty() || authorized_open_id != action.operator_open_id
        || !lookup_bound_member_with_role(&hub.db(), &action.operator_open_id)
            .ok().flatten().is_some_and(|(uid, _, _)| uid == target_uid)
    {
        return Some(card_callback_response("warning", "仅任务执行成员本人可审批", None));
    }

    let decision = if is_allow { "accept" } else { "decline" };
    let label = if is_allow { "已允许执行" } else { "已拒绝" };
    let now = now_ms();
    let (changed, seq) = {
        let mut conn = hub.db();
        let res: rusqlite::Result<(usize, Option<i64>)> = (|| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let n = tx.execute(
                "UPDATE feishu_dispatch_approvals SET decision=?1, decided_at=?2 WHERE token_allow=?3 AND decision IS NULL",
                params![decision, now, token_allow],
            )?;
            let seq = if n > 0 {
                push_event(
                    &tx,
                    &target_uid,
                    "feishu-bot",
                    "feishu_approval_decision",
                    &dispatch_id,
                    &format!("飞书审批{label}"),
                    &approval_id,
                )?
            } else {
                None
            };
            tx.commit()?;
            Ok((n, seq))
        })();
        match res {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("保存审批决定失败：{e}");
                eprintln!("[devpulse-hub] {msg}");
                api.record_callback_error(msg.clone());
                return Some(card_callback_response("error", &msg, None));
            }
        }
    };
    if changed == 0 {
        return Some(card_callback_response("info", "该审批已完成，无需重复点击", None));
    }
    if let Some(seq) = seq {
        hub.stream.notify_user_event(&target_uid, seq);
    }

    let updated = CardOut {
        title: Some(format!("{label} · {task_title}")),
        template: if is_allow { CardTemplate::Green } else { CardTemplate::Grey },
        markdown: format!("{action_desc}\n\n<font color='grey'>处理结果：{label}，正在等待桌面端处理…</font>"),
        buttons: Vec::new(),
        muted: !is_allow,
    };

    Some(card_callback_response("success", label, Some((&updated, &action.place))))
}

#[derive(Debug, Clone)]
enum CardOperator {
    Bound {
        user_id: String,
        display_name: String,
        role: String,
    },
    Unbound {
        display_name: String,
    },
}

impl CardOperator {
    fn actor_uid(&self) -> &str {
        match self {
            Self::Bound { user_id, .. } => user_id,
            Self::Unbound { .. } => "feishu-reporter",
        }
    }

    fn display_name(&self) -> &str {
        match self {
            Self::Bound { display_name, .. } | Self::Unbound { display_name } => display_name,
        }
    }

    fn is_team_admin(&self) -> bool {
        matches!(self, Self::Bound { role, .. } if role == "admin")
    }

    fn bound_user(&self) -> Option<crate::User> {
        match self {
            Self::Bound { user_id, display_name, role } => Some(crate::User {
                id: user_id.clone(),
                username: String::new(),
                display_name: display_name.clone(),
                role: role.clone(),
            }),
            Self::Unbound { .. } => None,
        }
    }
}

/// 纯本地 SQLite 解析卡片点击者身份（禁止任何阻塞外部 HTTP 请求，严守 3 秒回包预算）。
fn resolve_card_operator_local(
    db: &rusqlite::Connection,
    open_id: &str,
    cached_name: Option<&str>,
    fallback_reporter_name: Option<&str>,
    fallback_intended_name: Option<&str>,
) -> CardOperator {
    if let Ok(Some((uid, display_name, role))) = lookup_bound_member_with_role(db, open_id) {
        return CardOperator::Bound {
            user_id: uid,
            display_name,
            role,
        };
    }
    let raw_name = cached_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_reporter_name.map(str::trim).filter(|s| !s.is_empty()))
        .or_else(|| fallback_intended_name.map(str::trim).filter(|s| !s.is_empty()))
        .map(str::to_string)
        .or_else(|| {
            if open_id.is_empty() {
                None
            } else {
                db.query_row(
                    "SELECT reporter_name FROM capsules WHERE reporter_open_id=?1 AND reporter_name IS NOT NULL AND reporter_name != '' ORDER BY updated_at DESC LIMIT 1",
                    [open_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .ok()
                .flatten()
            }
        });
    let display_name = match raw_name {
        Some(n) if n.ends_with("（飞书）") => n,
        Some(n) => format!("{n}（飞书）"),
        None => "飞书提单人".into(),
    };
    CardOperator::Unbound { display_name }
}

pub(crate) fn issue_capsule_card_tokens_in_tx(
    tx: &rusqlite::Transaction<'_>,
    capsule_id: &str,
    card_revision: i64,
    actions: &[&'static str],
) -> rusqlite::Result<HashMap<&'static str, String>> {
    let now = now_ms();
    let mut map = HashMap::new();
    for &act in actions {
        let tok = random_token("hca");
        tx.execute(
            "INSERT INTO feishu_capsule_card_tokens(token, capsule_id, card_revision, action_kind, created_at)
             VALUES (?1,?2,?3,?4,?5)",
            params![tok, capsule_id, card_revision, act, now],
        )?;
        map.insert(act, tok);
    }
    Ok(map)
}

fn load_active_tokens_for_revision(
    db: &rusqlite::Connection,
    capsule_id: &str,
    card_revision: i64,
) -> rusqlite::Result<HashMap<String, String>> {
    let mut st = db.prepare(
        "SELECT action_kind, token
         FROM feishu_capsule_card_tokens
         WHERE capsule_id=?1 AND card_revision=?2 AND consumed_at IS NULL",
    )?;
    let mut map = HashMap::new();
    for row in st
        .query_map(params![capsule_id, card_revision], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .flatten()
    {
        map.insert(row.0, row.1);
    }
    Ok(map)
}

fn render_capsule_card_for_active_dispatch(
    db: &rusqlite::Connection,
    capsule_id: &str,
    executor_name: &str,
    is_analysis: bool,
    substate: &str,
) -> rusqlite::Result<Option<(CardOut, ChatPlace, String)>> {
    let row: Option<(String, String, String, i64, i64, String)> = db
        .query_row(
            "SELECT fc.chat_id, fc.chat_type, fc.card_message_id, fc.card_revision, c.no, c.title
             FROM feishu_capsule_cards fc
             JOIN capsules c ON c.id = fc.capsule_id
             WHERE fc.capsule_id = ?1",
            [capsule_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let Some((chat_id, chat_type, card_mid, rev, cap_no, title)) = row else {
        return Ok(None);
    };
    if card_mid.is_empty() {
        return Ok(None);
    }
    let toks = load_active_tokens_for_revision(db, capsule_id, rev)?;
    let place = ChatPlace {
        id: chat_id,
        kind: ChatKind::parse(&chat_type),
        name: None,
    };
    let card = if is_analysis {
        analyzing_card(
            cap_no,
            executor_name,
            &title,
            substate,
            toks.get("cancel_intake").cloned().unwrap_or_else(|| random_token("hca")),
            toks.get("return_pool").cloned().unwrap_or_else(|| random_token("hca")),
        )
    } else {
        executing_capsule_card(
            cap_no,
            executor_name,
            &title,
            toks.get("cancel_intake").cloned().unwrap_or_else(|| random_token("hca")),
        )
    };
    let mut card = card;
    crate::collab::decorate_card(db, capsule_id, &mut card);
    Ok(Some((card, place, card_mid)))
}

fn load_capsule_group_hints(
    db: &rusqlite::Connection,
    capsule_id: &str,
) -> (Option<String>, Option<String>) {
    let raw: Option<String> = db
        .query_row(
            "SELECT source_meta_json FROM capsules WHERE id=?1",
            [capsule_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    let Some(v) = raw.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()) else {
        return (None, None);
    };
    let label = v
        .get("group_label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let group_notice = v
        .get("group_notice")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let quote_notice = v
        .get("quote_notice")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let notice = merge_card_notices(group_notice, quote_notice);
    (label, notice)
}

/// 根据数据库当前状态构造胶囊主控卡片快照（用于并发抢单 CAS 刷新与桌面端反向同步改卡）。
pub(crate) fn render_capsule_card_snapshot(
    db: &rusqlite::Connection,
    capsule_id: &str,
) -> rusqlite::Result<Option<crate::collab::CardSnapshot>> {
    if crate::collab::is_parent(db, capsule_id)? {
        return crate::collab::render_parent_card(db, capsule_id);
    }
    let mut snap = render_single_capsule_card(db, capsule_id)?;
    if let Some((card, ..)) = snap.as_mut() {
        crate::collab::decorate_card(db, capsule_id, card);
    }
    Ok(snap)
}

fn render_single_capsule_card(
    db: &rusqlite::Connection,
    capsule_id: &str,
) -> rusqlite::Result<Option<crate::collab::CardSnapshot>> {
    #[allow(clippy::type_complexity)]
    let row: Option<(
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        i64,
        i64,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        Option<String>,
    )> = db
        .query_row(
            "SELECT fc.chat_id, fc.chat_type, fc.card_message_id, fc.reporter_name, fc.card_stage,
                    fc.intended_assignee_open_id, fc.intended_assignee_name,
                    COALESCE(hp.name, ''), fc.card_revision, c.no, c.title, c.body, c.source_url,
                    c.to_user, u.display_name, c.status, fc.cancelled_by_name
             FROM feishu_capsule_cards fc
             JOIN capsules c ON c.id = fc.capsule_id
             LEFT JOIN hub_projects hp ON hp.id = c.project_id
             LEFT JOIN users u ON u.id = c.to_user
             WHERE fc.capsule_id = ?1",
            [capsule_id],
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
                    r.get(12)?,
                    r.get(13)?,
                    r.get(14)?,
                    r.get(15)?,
                    r.get(16)?,
                ))
            },
        )
        .optional()?;
    let Some((
        chat_id,
        chat_type,
        card_mid,
        reporter_name,
        stage,
        intended_oid,
        intended_name,
        project_name,
        rev,
        cap_no,
        title,
        body,
        source_url,
        to_user,
        to_name,
        _cap_status,
        cancelled_by_name,
    )) = row
    else {
        return Ok(None);
    };
    let toks = load_active_tokens_for_revision(db, capsule_id, rev)?;
    let place = ChatPlace {
        id: chat_id,
        kind: ChatKind::parse(&chat_type),
        name: None,
    };
    let claimer = to_name.clone().unwrap_or_else(|| "成员".into());
    let (group_label, group_notice) = load_capsule_group_hints(db, capsule_id);
    let hold: Option<(String, Option<String>)> = if matches!(stage.as_str(), "analyzing" | "executing") {
        db.query_row(
            "SELECT hold_reason, hold_note FROM feishu_dispatches
             WHERE capsule_id=?1 AND status='running' AND hold_reason IS NOT NULL
             ORDER BY updated_at DESC LIMIT 1",
            [capsule_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    } else {
        None
    };
    if let Some((reason, note)) = hold {
        let card = hold_card(
            Some(cap_no),
            &claimer,
            &title,
            &reason,
            note.as_deref().unwrap_or(""),
            toks.get("cancel_intake").cloned(),
            (reason == "lost").then(|| toks.get("return_pool").cloned()).flatten(),
        );
        return Ok(Some((card, place, card_mid, rev, claimer)));
    }
    let card = match stage.as_str() {
        "pool" => pool_intake_card_with_group(
            cap_no,
            &project_name,
            &title,
            &body,
            &reporter_name,
            source_url.as_deref(),
            group_label.as_deref(),
            group_notice.as_deref(),
            toks.get("claim_analyze").cloned().unwrap_or_else(|| random_token("hca")),
            toks.get("claim_only").cloned().unwrap_or_else(|| random_token("hca")),
            toks.get("cancel_intake").cloned().unwrap_or_else(|| random_token("hca")),
        ),
        "directed_open" => {
            let assignee = to_name
                .as_deref()
                .or(intended_name.as_deref())
                .unwrap_or("指定成员");
            let unbound = intended_oid.is_some() && to_user.is_none();
            directed_intake_card_with_group(
                cap_no,
                &project_name,
                assignee,
                unbound,
                &title,
                &body,
                &reporter_name,
                source_url.as_deref(),
                group_label.as_deref(),
                group_notice.as_deref(),
                toks.get("accept_analyze").cloned().unwrap_or_else(|| random_token("hca")),
                toks.get("accept_only").cloned().unwrap_or_else(|| random_token("hca")),
                toks.get("return_pool").cloned().unwrap_or_else(|| random_token("hca")),
                toks.get("cancel_intake").cloned().unwrap_or_else(|| random_token("hca")),
            )
        }
        "claimed_idle" => claimed_idle_card(
            cap_no,
            &claimer,
            &title,
            &body,
            source_url.as_deref(),
            toks.get("start_analyze").cloned().unwrap_or_else(|| random_token("hca")),
            toks.get("return_pool").cloned().unwrap_or_else(|| random_token("hca")),
            toks.get("cancel_intake").cloned().unwrap_or_else(|| random_token("hca")),
        ),
        "need_agent" => capsule_need_agent_card(
            cap_no,
            &claimer,
            &title,
            "",
            toks.get("start_analyze").cloned().unwrap_or_else(|| random_token("hca")),
            toks.get("return_pool").cloned().unwrap_or_else(|| random_token("hca")),
            toks.get("cancel_intake").cloned().unwrap_or_else(|| random_token("hca")),
        ),
        "analyzing" => analyzing_card(
            cap_no,
            &claimer,
            &title,
            &format!("已由 {claimer} 认领，等待桌面端只读分析定位（不修改任何文件）…"),
            toks.get("cancel_intake").cloned().unwrap_or_else(|| random_token("hca")),
            toks.get("return_pool").cloned().unwrap_or_else(|| random_token("hca")),
        ),
        "executing" => executing_capsule_card(
            cap_no,
            &claimer,
            &title,
            toks.get("cancel_intake").cloned().unwrap_or_else(|| random_token("hca")),
        ),
        "stopping" => stopping_capsule_card(cap_no, &claimer, &title),
        "done" => done_capsule_card(
            cap_no,
            &claimer,
            (!project_name.is_empty()).then_some(project_name.as_str()),
            None,
            None,
            "任务已完成，等待验收。",
            source_url.as_deref(),
        ),
        "failed" => failed_capsule_card(
            cap_no,
            &claimer,
            &title,
            "执行失败，请在 DevPulse 桌面端查看详细日志。",
            toks.get("retry_analyze").cloned().unwrap_or_else(|| random_token("hca")),
            toks.get("return_pool").cloned().unwrap_or_else(|| random_token("hca")),
        ),
        "cancelled" => cancelled_capsule_card(
            cap_no,
            &project_name,
            &title,
            &body,
            cancelled_by_name.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("操作人"),
        ),
        _ => claimed_idle_card(
            cap_no,
            &claimer,
            &title,
            &body,
            source_url.as_deref(),
            toks.get("start_analyze").cloned().unwrap_or_else(|| random_token("hca")),
            toks.get("return_pool").cloned().unwrap_or_else(|| random_token("hca")),
            toks.get("cancel_intake").cloned().unwrap_or_else(|| random_token("hca")),
        ),
    };
    Ok(Some((card, place, card_mid, rev, claimer)))
}

/// 飞书主控卡「终止中」态：冻结操作按钮，明确告知已发出终止指令正在回收子进程。
fn stopping_capsule_card(cap_no: i64, claimer: &str, title: &str) -> CardOut {
    CardOut {
        title: Some(format!("终止中 · #H-{cap_no} {}", truncate_preview(title, 36))),
        template: CardTemplate::Grey,
        markdown: format!(
            "**执行人**：{claimer}\n\n已收到终止指令，计时已冻结，正在回收本机子进程；完成后将自动更新为「已停止 / 取消」。"
        ),
        buttons: Vec::new(),
        muted: true,
    }
}

/// 僵尸派活看门狗默认超时：
/// - `stopping` 超过 2 分钟未收到桌面端回收回报 -> 自动强制结算为 `interrupted` + 取消胶囊并刷卡；
/// - `running` 超过 6 小时无任何状态更新 -> 自动超时结算为 `failed` 并刷新可重试/回池卡片。
const STALE_STOPPING_TTL_MS: i64 = 2 * 60 * 1000;
const STALE_RUNNING_TTL_MS: i64 = 6 * 60 * 60 * 1000;

/// 启动 Hub 时立即扫描一次僵尸派活，并每 60 秒后台巡检自动结算长时间卡死的派活。
pub(crate) fn spawn_stale_dispatch_watchdog(hub: Hub) {
    tokio::spawn(async move {
        let _ = converge_stale_dispatches(&hub, STALE_STOPPING_TTL_MS, STALE_RUNNING_TTL_MS).await;
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            interval.tick().await;
            let _ = converge_stale_dispatches(&hub, STALE_STOPPING_TTL_MS, STALE_RUNNING_TTL_MS).await;
        }
    });
}

/// 扫描并自动结算僵尸 `stopping` / 长时间无响应 `running` 派活，保证胶囊、派活与飞书卡片三端同源收敛。
pub(crate) async fn converge_stale_dispatches(hub: &Hub, stopping_ttl_ms: i64, running_ttl_ms: i64) -> usize {
    let now = now_ms();
    let stopping_cutoff = now.saturating_sub(stopping_ttl_ms.max(0));
    let running_cutoff = now.saturating_sub(running_ttl_ms.max(0));

    let mut settled_count = 0usize;
    let mut notify_projects: Vec<String> = Vec::new();
    let mut notify_users: Vec<(String, i64)> = Vec::new();
    let mut card_refresh_caps: Vec<(String, i64)> = Vec::new();
    let mut need_writeback = false;

    {
        let mut conn = hub.db();
        let Ok(tx) = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) else {
            return 0;
        };

        // 1) 超时仍停留在 stopping 的派活 -> 强制结算为 interrupted 并收敛关联胶囊与主控卡
        let stale_stopping: Vec<(String, String, Option<String>)> = {
            let mut st = match tx.prepare(
                "SELECT id, target_user_id, capsule_id FROM feishu_dispatches
                 WHERE status='stopping' AND updated_at <= ?1",
            ) {
                Ok(s) => s,
                Err(_) => return 0,
            };
            st.query_map([stopping_cutoff], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .ok()
                .map(|rows| rows.filter_map(Result::ok).collect())
                .unwrap_or_default()
        };
        for (did, tuid, cap_id) in stale_stopping {
            let _ = tx.execute(
                "UPDATE feishu_dispatches SET status='interrupted', result_summary='终止回收超时，Hub 看门狗已强制结算为已停止', updated_at=?1 WHERE id=?2",
                params![now, did],
            );
            let _ = tx.execute("DELETE FROM feishu_dispatch_approvals WHERE dispatch_id=?1", [&did]);
            let _ = tx.execute("DELETE FROM feishu_dispatch_actions WHERE dispatch_id=?1", [&did]);
            if let Some(ref cid) = cap_id {
                if matches!(crate::collab::parent_of(&tx, cid), Ok(Some(_))) {
                    if let Ok(Some(p)) = crate::collab::keep_after_stop(&tx, cid) {
                        notify_projects.push(p);
                    }
                } else if let Ok(Some((pid, _no, notes))) = sync_capsule_cancelled_in_tx(
                    &tx,
                    cid,
                    &tuid,
                    "系统看门狗",
                    None,
                    "终止超时，Hub 看门狗已强制结算为已停止",
                    "system",
                ) {
                    if let Some(p) = pid {
                        notify_projects.push(p);
                    }
                    notify_users.extend(notes);
                    need_writeback = true;
                }
                if let Ok(Some(rev)) = tx
                    .query_row("SELECT card_revision FROM feishu_capsule_cards WHERE capsule_id=?1", [cid], |r| r.get::<_, i64>(0))
                    .optional()
                {
                    card_refresh_caps.push((cid.clone(), rev));
                }
            }
            settled_count += 1;
        }

        // 2) 长时间无响应卡死在 running 的派活 -> 自动超时结算为 failed 并下发可重试/回池主控卡。
        //    会报到的桌面端不在此列：在线就说明任务仍在跑，失联只做标记，避免丢弃它稍后补发的结果。
        let stale_running: Vec<(String, Option<String>)> = {
            let mut st = match tx.prepare(
                "SELECT id, capsule_id FROM feishu_dispatches
                 WHERE status='running' AND last_seen_at IS NULL AND updated_at <= ?1",
            ) {
                Ok(s) => s,
                Err(_) => return settled_count,
            };
            st.query_map([running_cutoff], |r| Ok((r.get(0)?, r.get(1)?)))
                .ok()
                .map(|rows| rows.filter_map(Result::ok).collect())
                .unwrap_or_default()
        };
        for (did, cap_id) in stale_running {
            let _ = tx.execute(
                "UPDATE feishu_dispatches SET status='failed', result_summary='长时间无响应，Hub 看门狗已自动超时结算', updated_at=?1 WHERE id=?2",
                params![now, did],
            );
            let _ = tx.execute("DELETE FROM feishu_dispatch_approvals WHERE dispatch_id=?1", [&did]);
            let _ = tx.execute("DELETE FROM feishu_dispatch_actions WHERE dispatch_id=?1", [&did]);
            if let Some(ref cid) = cap_id {
                if let Ok(Some(cur_rev)) = tx
                    .query_row("SELECT card_revision FROM feishu_capsule_cards WHERE capsule_id=?1", [cid], |r| r.get::<_, i64>(0))
                    .optional()
                {
                    let next_rev = cur_rev + 1;
                    let _ = tx.execute(
                        "UPDATE feishu_capsule_card_tokens SET consumed_at=?1 WHERE capsule_id=?2 AND consumed_at IS NULL",
                        params![now, cid],
                    );
                    let _ = tx.execute(
                        "UPDATE feishu_capsule_cards SET card_stage='failed', card_revision=?1, active_dispatch_id=NULL, updated_at=?2 WHERE capsule_id=?3",
                        params![next_rev, now, cid],
                    );
                    let _ = issue_capsule_card_tokens_in_tx(&tx, cid, next_rev, &["retry_analyze", "return_pool"]);
                    card_refresh_caps.push((cid.clone(), next_rev));
                }
                if let Ok(Some(Some(pid))) = tx
                    .query_row("SELECT project_id FROM capsules WHERE id=?1", [cid], |r| r.get::<_, Option<String>>(0))
                    .optional()
                {
                    notify_projects.push(pid);
                }
            }
            settled_count += 1;
        }

        if tx.commit().is_err() {
            return 0;
        }
    }

    for (uid, seq) in notify_users {
        hub.stream.notify_user_event(&uid, seq);
    }
    notify_projects.sort();
    notify_projects.dedup();
    for pid in notify_projects {
        hub.stream.notify_capsule_project(&pid, None, now_ms(), "system");
    }
    if need_writeback {
        hub.notify_writeback();
    }
    for (cid, rev) in card_refresh_caps {
        spawn_sync_capsule_card_update(hub.clone(), cid, rev);
    }
    settled_count
}

fn record_last_card_sync_in_db(db: &rusqlite::Connection, capsule_id: &str, report: &Value) {
    let existing: Option<String> = db
        .query_row("SELECT source_meta_json FROM capsules WHERE id=?1", [capsule_id], |r| r.get(0))
        .optional()
        .ok()
        .flatten();
    let mut obj = existing
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    obj.insert("last_card_sync".into(), report.clone());
    if let Ok(encoded) = serde_json::to_string(&Value::Object(obj)) {
        let _ = db.execute(
            "UPDATE capsules SET source_meta_json=?1 WHERE id=?2",
            params![encoded, capsule_id],
        );
    }
}

/// 桌面端操作后同步原位更新飞书群卡片（受 `card_revision == expected_revision` CAS 保护，防止乱序回写覆盖新态）。
pub(crate) async fn sync_capsule_card_now(hub: &Hub, capsule_id: &str, expected_revision: i64) -> bool {
    let Some(api) = hub.feishu_api() else {
        return false;
    };
    let snap = {
        let db = hub.db();
        render_capsule_card_snapshot(&db, capsule_id).ok().flatten()
    };
    let Some((card, place, card_mid, cur_rev, stage)) = snap else {
        return false;
    };
    if card_mid.is_empty() || cur_rev != expected_revision {
        return false;
    }
    match api.update_card(&place, &card_mid, &card).await {
        Ok(()) => {
            let db = hub.db();
            record_last_card_sync_in_db(
                &db,
                capsule_id,
                &json!({
                    "ok": true,
                    "stage": stage,
                    "revision": cur_rev,
                    "card_message_id": card_mid,
                    "via": "card_patch",
                    "at": now_ms(),
                }),
            );
            true
        }
        Err(e) => {
            let db = hub.db();
            record_last_card_sync_in_db(
                &db,
                capsule_id,
                &json!({
                    "ok": false,
                    "stage": stage,
                    "revision": cur_rev,
                    "card_message_id": card_mid,
                    "via": "card_patch",
                    "error": e.to_string(),
                    "at": now_ms(),
                }),
            );
            false
        }
    }
}

pub(crate) fn spawn_sync_capsule_card_update(hub: Hub, capsule_id: String, expected_revision: i64) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(async move {
        let _ = sync_capsule_card_now(&hub, &capsule_id, expected_revision).await;
    });
}

/// 处理提单卡 / 定向卡 / 已认领卡 / 分析中卡 / 执行中卡 / 失败卡按钮回调（全本地事务 < 5ms，严守 3s 回包预算）。
async fn handle_capsule_card_action(
    hub: &Hub,
    api: &FeishuBotApi,
    action: &InboundCardAction,
) -> Option<Value> {
    let tok_row: Option<(String, i64, String, Option<i64>)> = {
        let db = hub.db();
        match db
            .query_row(
                "SELECT capsule_id, card_revision, action_kind, consumed_at
                 FROM feishu_capsule_card_tokens
                 WHERE token = ?1",
                [&action.token],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
        {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("查询提单卡片按钮令牌失败：{e}");
                eprintln!("[devpulse-hub] {msg}");
                api.record_callback_error(msg.clone());
                return Some(card_callback_response("error", &msg, None));
            }
        }
    };
    let (capsule_id, token_rev, action_kind, consumed_at) = tok_row?;
    let parent_snap = {
        let db = hub.db();
        if crate::collab::is_parent(&db, &capsule_id).unwrap_or(false) {
            Some(crate::collab::render_parent_card(&db, &capsule_id).ok().flatten())
        } else {
            None
        }
    };
    if let Some(snap) = parent_snap {
        if consumed_at.is_none() && snap.as_ref().is_some_and(|s| s.3 == token_rev) {
            let op_oid = action.operator_open_id.trim();
            let name = action.operator_name.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("飞书成员");
            return Some(crate::collab::handle_parent_card_action(hub, &capsule_id, &action_kind, op_oid, name));
        }
        return Some(card_callback_response(
            "info",
            "卡片状态已更新，已为你同步最新状态",
            snap.as_ref().map(|(c, p, ..)| (c, p)),
        ));
    }

    enum ActionOutcome {
        Reject(&'static str, String),
        StaleRefresh(String, Option<(CardOut, ChatPlace)>),
        Applied {
            toast_type: &'static str,
            toast_msg: String,
            card: CardOut,
            place: ChatPlace,
            project_id: String,
            cap_no: i64,
            actor_uid: String,
            user_events: Vec<(String, i64)>,
        },
    }

    let result: Result<ActionOutcome, String> = (|| {
        let mut conn = hub.db();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;

        #[allow(clippy::type_complexity)]
        let card_row: Option<(
            String,
            String,
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            String,
            i64,
            Option<String>,
            i64,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
        )> = tx
            .query_row(
                "SELECT fc.project_id, fc.chat_id, fc.chat_type, fc.source_message_id, fc.card_message_id,
                        fc.reporter_open_id, fc.reporter_name, fc.intended_assignee_open_id, fc.intended_assignee_name,
                        fc.card_stage, fc.card_revision, fc.active_dispatch_id,
                        c.no, c.title, c.body, c.source_url, c.to_user, u.display_name, COALESCE(hp.name, '')
                 FROM feishu_capsule_cards fc
                 JOIN capsules c ON c.id = fc.capsule_id
                 LEFT JOIN users u ON u.id = c.to_user
                 LEFT JOIN hub_projects hp ON hp.id = c.project_id
                 WHERE fc.capsule_id = ?1",
                [&capsule_id],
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
                        r.get(12)?,
                        r.get(13)?,
                        r.get(14)?,
                        r.get(15)?,
                        r.get(16)?,
                        r.get(17)?,
                        r.get(18)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;

        let Some((
            project_id,
            chat_id,
            chat_type,
            source_msg_id,
            card_mid,
            reporter_oid,
            reporter_name,
            intended_oid,
            intended_name,
            card_stage,
            cur_rev,
            active_dispatch_id,
            cap_no,
            cap_title,
            cap_body,
            source_url,
            to_user,
            to_user_name,
            project_name,
        )) = card_row
        else {
            return Ok(ActionOutcome::Reject("warning", "该提单卡片不存在或已清理".into()));
        };

        let token_consumed: Option<i64> = tx
            .query_row(
                "SELECT consumed_at FROM feishu_capsule_card_tokens WHERE token=?1",
                [&action.token],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .flatten();

        // 并发抢单 / 过时版本 CAS：直接返回最新卡面与友好提示
        if token_rev != cur_rev || token_consumed.is_some() {
            let snap = render_capsule_card_snapshot(&tx, &capsule_id).map_err(|e| e.to_string())?;
            let hint = match card_stage.as_str() {
                "claimed_idle" | "analyzing" | "awaiting_confirm" | "executing" => {
                    let who = to_user_name.as_deref().unwrap_or("其他成员");
                    format!("慢了一步，已由 {who} 认领/接手")
                }
                "cancelled" => "该提单已取消".into(),
                "done" => "该提单已完成".into(),
                _ => "卡片状态已更新，已为你同步最新状态".into(),
            };
            return Ok(ActionOutcome::StaleRefresh(
                hint,
                snap.map(|(c, p, _, _, _)| (c, p)),
            ));
        }

        let op_oid = action.operator_open_id.trim();
        let cap_from_user: String = tx
            .query_row("SELECT from_user FROM capsules WHERE id=?1", [&capsule_id], |r| r.get(0))
            .optional()
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        let is_reporter_oid = !op_oid.is_empty() && reporter_oid == op_oid;
        let is_intended = !op_oid.is_empty() && intended_oid.as_deref() == Some(op_oid);
        let fallback_rep = is_reporter_oid.then_some(reporter_name.as_str());
        let fallback_int = is_intended.then(|| intended_name.as_deref()).flatten();
        let operator = resolve_card_operator_local(
            &tx,
            op_oid,
            action.operator_name.as_deref(),
            fallback_rep,
            fallback_int,
        );
        let bound_user = operator.bound_user();
        let is_reporter = is_reporter_oid
            || bound_user
                .as_ref()
                .is_some_and(|u| !cap_from_user.is_empty() && u.id == cap_from_user);
        let can_access_proj = bound_user
            .as_ref()
            .is_some_and(|u| crate::projects::can_access_project(&tx, &u.id, &project_id).unwrap_or(false));
        let is_proj_maintainer = bound_user
            .as_ref()
            .is_some_and(|u| crate::projects::can_manage_project(&tx, u, &project_id).unwrap_or(false));
        let is_admin_or_maintainer = operator.is_team_admin() || is_proj_maintainer;
        let is_current_claimer = bound_user
            .as_ref()
            .is_some_and(|u| to_user.as_deref() == Some(u.id.as_str()));
        let audit_actor = bound_user.clone().unwrap_or_else(|| User {
            id: if op_oid.is_empty() {
                "feishu:unknown".into()
            } else {
                format!("feishu:{op_oid}")
            },
            username: String::new(),
            display_name: operator.display_name().to_string(),
            role: "member".into(),
        });

        let now = now_ms();
        let place = ChatPlace {
            id: chat_id.clone(),
            kind: ChatKind::parse(&chat_type),
            name: None,
        };
        let next_rev = cur_rev + 1;
        let is_subtask = crate::collab::parent_of(&tx, &capsule_id).map_err(|e| e.to_string())?.is_some();
        let mut user_events: Vec<(String, i64)> = Vec::new();

        let audit_card = |tx: &rusqlite::Transaction<'_>, act: &str, extra: (&str, &str)| {
            let mut detail = json!({
                "no": cap_no,
                "stage": card_stage,
                "via": "feishu_card",
                "operator_open_id": op_oid,
            });
            detail[extra.0] = json!(extra.1);
            let _ = crate::audit::log(
                tx,
                &audit_actor,
                act,
                ("capsule", &capsule_id),
                (!project_id.is_empty()).then_some(project_id.as_str()),
                detail,
            );
        };

        let consume_current_rev = |tx: &rusqlite::Transaction<'_>| -> Result<(), String> {
            tx.execute(
                "UPDATE feishu_capsule_card_tokens
                 SET consumed_at=?1, consumed_by_open_id=?2
                 WHERE capsule_id=?3 AND card_revision=?4 AND consumed_at IS NULL",
                params![now, op_oid, capsule_id, cur_rev],
            )
            .map_err(|e| e.to_string())?;
            Ok(())
        };

        let create_analysis_dispatch = |tx: &rusqlite::Transaction<'_>,
                                        target_uid: &str,
                                        user_events: &mut Vec<(String, i64)>|
         -> Result<String, String> {
            let did = new_id();
            let synth_mid = format!("cap_{did}");
            let prompt_text = if cap_body.trim().is_empty() {
                format!("#H-{cap_no} {cap_title}")
            } else {
                format!("#H-{cap_no} {cap_title}\n\n{}", truncate_preview(&cap_body, 1500))
            };
            let proj_slug: Option<String> = tx
                .query_row("SELECT slug FROM hub_projects WHERE id=?1", [&project_id], |r| r.get(0))
                .optional()
                .map_err(|e| e.to_string())?;
            let resolved_chat_name: Option<String> = tx
                .query_row(
                    "SELECT COALESCE(NULLIF(fc.chat_name,''), json_extract(c.source_meta_json, '$.chat_name'))
                     FROM feishu_capsule_cards fc
                     JOIN capsules c ON c.id = fc.capsule_id
                     WHERE fc.capsule_id=?1",
                    [&capsule_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()
                .map_err(|e| e.to_string())?
                .flatten()
                .filter(|s| !s.trim().is_empty());
            let dispatch_sender_name = if !reporter_name.trim().is_empty() {
                reporter_name.clone()
            } else {
                operator.display_name().to_string()
            };
            let clean_cap_title = devpulse_feishu::clean_feishu_title(&cap_title, 72);
            tx.execute(
                "INSERT INTO feishu_dispatches
                 (id, target_user_id, sender_open_id, sender_name, reporter_open_id, chat_id, chat_type, chat_name,
                  message_id, parent_id, reply_card_id, project_id, project_hint, force_new, mode, prompt,
                  capsule_id, status, task_title, created_at, updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,0,'analysis',?14,?15,'queued',?16,?17,?17)",
                params![
                    did,
                    target_uid,
                    if !reporter_oid.is_empty() { reporter_oid.as_str() } else { op_oid },
                    dispatch_sender_name,
                    reporter_oid,
                    chat_id,
                    chat_type,
                    resolved_chat_name,
                    synth_mid,
                    source_msg_id,
                    card_mid,
                    project_id,
                    proj_slug,
                    prompt_text,
                    capsule_id,
                    format!("#H-{cap_no} {clean_cap_title}"),
                    now
                ],
            )
            .map_err(|e| e.to_string())?;
            if let Some(seq) = push_event(
                tx,
                target_uid,
                "feishu-bot",
                "feishu_dispatch",
                &did,
                &format!("开始只读分析 #H-{cap_no}"),
                &truncate_preview(&cap_title, 120),
            )
            .map_err(|e| e.to_string())?
            {
                user_events.push((target_uid.to_string(), seq));
            }
            Ok(did)
        };

        let cancel_active_dispatch_in_tx = |tx: &rusqlite::Transaction<'_>,
                                            user_events: &mut Vec<(String, i64)>|
         -> Result<(), String> {
            let mut disp_ids: Vec<(String, String, Option<String>, String)> = Vec::new();
            let mut st = tx
                .prepare(
                    "SELECT id, target_user_id, task_id, status
                     FROM feishu_dispatches
                     WHERE capsule_id=?1 AND status IN ('queued','running','stopping','awaiting_confirm')",
                )
                .map_err(|e| e.to_string())?;
            for row in st
                .query_map([&capsule_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .map_err(|e| e.to_string())?
                .flatten()
            {
                disp_ids.push(row);
            }
            drop(st);
            if let Some(ref adid) = active_dispatch_id
                && !disp_ids.iter().any(|(id, _, _, _)| id == adid)
                && let Ok(Some(row)) = tx
                    .query_row(
                        "SELECT id, target_user_id, task_id, status FROM feishu_dispatches WHERE id=?1 AND status IN ('queued','running','stopping','awaiting_confirm')",
                        [adid],
                        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?)),
                    )
                    .optional()
            {
                disp_ids.push(row);
            }
            for (did, tuid, tid, st_name) in disp_ids {
                tx.execute(
                    "UPDATE feishu_dispatches SET status='cancelled', updated_at=?1 WHERE id=?2",
                    params![now, did],
                )
                .map_err(|e| e.to_string())?;
                tx.execute("DELETE FROM feishu_dispatch_approvals WHERE dispatch_id=?1", [&did])
                    .map_err(|e| e.to_string())?;
                let updated_acts = tx
                    .execute(
                        "UPDATE feishu_dispatch_actions SET decision='cancel', decided_at=?1 WHERE dispatch_id=?2 AND decision IS NULL",
                        params![now, did],
                    )
                    .map_err(|e| e.to_string())?;
                if updated_acts == 0 && matches!(st_name.as_str(), "running" | "stopping") {
                    let et = random_token("hexec");
                    let ct = random_token("hcan");
                    tx.execute(
                        "INSERT INTO feishu_dispatch_actions
                         (token_execute, token_cancel, dispatch_id, task_id, target_user_id, authorized_open_id,
                          reporter_open_id, task_title, summary, card_message_id, decision, decided_at, created_at)
                         VALUES (?1,?2,?3,?4,?5,'',?6,?7,'',?8,'cancel',?9,?9)",
                        params![et, ct, did, tid, tuid, reporter_oid, cap_title, card_mid, now],
                    )
                    .map_err(|e| e.to_string())?;
                }
                if let Some(seq) = push_event(
                    tx,
                    &tuid,
                    "feishu-bot",
                    "feishu_approval_decision",
                    &did,
                    &format!("#H-{cap_no} 已停止/取消"),
                    &cap_title,
                )
                .map_err(|e| e.to_string())?
                {
                    user_events.push((tuid, seq));
                }
            }
            Ok(())
        };

        let (toast_type, toast_msg, new_card) = match action_kind.as_str() {
            "claim_analyze" | "claim_only" => {
                let Some(ref u) = bound_user else {
                    audit_card(&tx, "capsule.claim_denied", ("reason", "未绑定团队飞书账号"));
                    tx.commit().map_err(|e| e.to_string())?;
                    return Ok(ActionOutcome::Reject(
                        "warning",
                        "请先在 DevPulse 绑定团队飞书账号后再认领".into(),
                    ));
                };
                if !can_access_proj {
                    audit_card(&tx, "capsule.claim_denied", ("reason", "不在该项目成员中"));
                    tx.commit().map_err(|e| e.to_string())?;
                    return Ok(ActionOutcome::Reject(
                        "warning",
                        "你不在该项目成员中，无权认领".into(),
                    ));
                }
                let changed = tx
                    .execute(
                        "UPDATE capsules SET to_user=?1, status='accepted', claimed_at=?2, updated_at=?2
                         WHERE id=?3 AND status='pool' AND to_user IS NULL",
                        params![u.id, now, capsule_id],
                    )
                    .map_err(|e| e.to_string())?;
                if changed == 0 {
                    let snap = render_capsule_card_snapshot(&tx, &capsule_id).map_err(|e| e.to_string())?;
                    return Ok(ActionOutcome::StaleRefresh(
                        "慢了一步，该提单已被他人认领".into(),
                        snap.map(|(c, p, _, _, _)| (c, p)),
                    ));
                }
                consume_current_rev(&tx)?;
                tx.execute(
                    "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,actor_open_id,created_at)
                     VALUES (?1,?2,?3,'status','已从飞书卡片认领',?4,?5,?6)",
                    params![new_id(), capsule_id, u.id, u.display_name, op_oid, now],
                )
                .map_err(|e| e.to_string())?;
                let _ = crate::feishu_sync::enqueue_writeback_in_tx(
                    &tx,
                    &capsule_id,
                    "claim",
                    json!({ "assignee_open_id": op_oid, "assignee_name": u.display_name }),
                );

                if action_kind == "claim_analyze" {
                    if hub.bot.user_known_no_ready_agent(&u.id) {
                        tx.execute(
                            "UPDATE feishu_capsule_cards
                             SET card_stage='need_agent', card_revision=?1, active_dispatch_id=NULL, updated_at=?2
                             WHERE capsule_id=?3",
                            params![next_rev, now, capsule_id],
                        )
                        .map_err(|e| e.to_string())?;
                        let toks = issue_capsule_card_tokens_in_tx(
                            &tx,
                            &capsule_id,
                            next_rev,
                            &["start_analyze", "return_pool", "cancel_intake"],
                        )
                        .map_err(|e| e.to_string())?;
                        if let Some(seq) = push_event(
                            &tx,
                            &u.id,
                            "feishu-bot",
                            "feishu_need_agent",
                            &capsule_id,
                            &format!("认领 #H-{cap_no} 需先绑定 Agent"),
                            &truncate_preview(&cap_title, 120),
                        )
                        .map_err(|e| e.to_string())?
                        {
                            user_events.push((u.id.clone(), seq));
                        }
                        let card = capsule_need_agent_card(
                            cap_no,
                            &u.display_name,
                            &cap_title,
                            "",
                            toks["start_analyze"].clone(),
                            toks["return_pool"].clone(),
                            toks["cancel_intake"].clone(),
                        );
                        ("warning", "已认领，请先在桌面端绑定并登录 Agent".into(), card)
                    } else {
                        let did = create_analysis_dispatch(&tx, &u.id, &mut user_events)?;
                        tx.execute(
                            "UPDATE feishu_capsule_cards
                             SET card_stage='analyzing', card_revision=?1, active_dispatch_id=?2, updated_at=?3
                             WHERE capsule_id=?4",
                            params![next_rev, did, now, capsule_id],
                        )
                        .map_err(|e| e.to_string())?;
                        let toks = issue_capsule_card_tokens_in_tx(&tx, &capsule_id, next_rev, &["cancel_intake", "return_pool"])
                            .map_err(|e| e.to_string())?;
                        let card = analyzing_card(
                            cap_no,
                            &u.display_name,
                            &cap_title,
                            &format!("等待 {} 的桌面端上线领取并执行只读分析（不修改任何文件）…", u.display_name),
                            toks["cancel_intake"].clone(),
                            toks["return_pool"].clone(),
                        );
                        ("success", "已认领并启动只读分析".into(), card)
                    }
                } else {
                    tx.execute(
                        "UPDATE feishu_capsule_cards
                         SET card_stage='claimed_idle', card_revision=?1, active_dispatch_id=NULL, updated_at=?2
                         WHERE capsule_id=?3",
                        params![next_rev, now, capsule_id],
                    )
                    .map_err(|e| e.to_string())?;
                    let toks = issue_capsule_card_tokens_in_tx(
                        &tx,
                        &capsule_id,
                        next_rev,
                        &["start_analyze", "return_pool", "cancel_intake"],
                    )
                    .map_err(|e| e.to_string())?;
                    let card = claimed_idle_card(
                        cap_no,
                        &u.display_name,
                        &cap_title,
                        &cap_body,
                        source_url.as_deref(),
                        toks["start_analyze"].clone(),
                        toks["return_pool"].clone(),
                        toks["cancel_intake"].clone(),
                    );
                    ("success", "已认领此提单".into(), card)
                }
            }
            "accept_analyze" | "accept_only" => {
                let target_name_hint = to_user_name
                    .as_deref()
                    .or(intended_name.as_deref())
                    .unwrap_or("指定成员");
                if !is_intended {
                    audit_card(&tx, "capsule.accept_denied", ("reason", "仅被指派人本人可接手"));
                    tx.commit().map_err(|e| e.to_string())?;
                    return Ok(ActionOutcome::Reject(
                        "warning",
                        format!("此单已指定给 @{target_name_hint}，仅本人可接手"),
                    ));
                }
                let Some(ref u) = bound_user else {
                    audit_card(&tx, "capsule.accept_denied", ("reason", "未绑定团队飞书账号"));
                    tx.commit().map_err(|e| e.to_string())?;
                    return Ok(ActionOutcome::Reject(
                        "warning",
                        "此单指派给你，请先在桌面端绑定飞书后再点击接手".into(),
                    ));
                };
                if !can_access_proj {
                    audit_card(&tx, "capsule.accept_denied", ("reason", "不在该项目成员中"));
                    tx.commit().map_err(|e| e.to_string())?;
                    return Ok(ActionOutcome::Reject(
                        "warning",
                        "你不在该项目成员中，无权接手".into(),
                    ));
                }
                tx.execute(
                    "UPDATE capsules SET to_user=?1, status='accepted', claimed_at=?2, updated_at=?2
                     WHERE id=?3 AND status IN ('open','pool')",
                    params![u.id, now, capsule_id],
                )
                .map_err(|e| e.to_string())?;
                consume_current_rev(&tx)?;
                tx.execute(
                    "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,actor_open_id,created_at)
                     VALUES (?1,?2,?3,'status','已在飞书卡片接手',?4,?5,?6)",
                    params![new_id(), capsule_id, u.id, u.display_name, op_oid, now],
                )
                .map_err(|e| e.to_string())?;
                let _ = crate::feishu_sync::enqueue_writeback_in_tx(
                    &tx,
                    &capsule_id,
                    "claim",
                    json!({ "assignee_open_id": op_oid, "assignee_name": u.display_name }),
                );

                if action_kind == "accept_analyze" {
                    if hub.bot.user_known_no_ready_agent(&u.id) {
                        tx.execute(
                            "UPDATE feishu_capsule_cards
                             SET card_stage='need_agent', card_revision=?1, active_dispatch_id=NULL, updated_at=?2
                             WHERE capsule_id=?3",
                            params![next_rev, now, capsule_id],
                        )
                        .map_err(|e| e.to_string())?;
                        let toks = issue_capsule_card_tokens_in_tx(
                            &tx,
                            &capsule_id,
                            next_rev,
                            &["start_analyze", "return_pool", "cancel_intake"],
                        )
                        .map_err(|e| e.to_string())?;
                        if let Some(seq) = push_event(
                            &tx,
                            &u.id,
                            "feishu-bot",
                            "feishu_need_agent",
                            &capsule_id,
                            &format!("接手 #H-{cap_no} 需先绑定 Agent"),
                            &truncate_preview(&cap_title, 120),
                        )
                        .map_err(|e| e.to_string())?
                        {
                            user_events.push((u.id.clone(), seq));
                        }
                        let card = capsule_need_agent_card(
                            cap_no,
                            &u.display_name,
                            &cap_title,
                            "",
                            toks["start_analyze"].clone(),
                            toks["return_pool"].clone(),
                            toks["cancel_intake"].clone(),
                        );
                        ("warning", "已接手，请先在桌面端绑定并登录 Agent".into(), card)
                    } else {
                        let did = create_analysis_dispatch(&tx, &u.id, &mut user_events)?;
                        tx.execute(
                            "UPDATE feishu_capsule_cards
                             SET card_stage='analyzing', card_revision=?1, active_dispatch_id=?2, updated_at=?3
                             WHERE capsule_id=?4",
                            params![next_rev, did, now, capsule_id],
                        )
                        .map_err(|e| e.to_string())?;
                        let toks = issue_capsule_card_tokens_in_tx(&tx, &capsule_id, next_rev, &["cancel_intake", "return_pool"])
                            .map_err(|e| e.to_string())?;
                        let card = analyzing_card(
                            cap_no,
                            &u.display_name,
                            &cap_title,
                            &format!("等待 {} 的桌面端上线领取并执行只读分析（不修改任何文件）…", u.display_name),
                            toks["cancel_intake"].clone(),
                            toks["return_pool"].clone(),
                        );
                        ("success", "已接手并启动只读分析".into(), card)
                    }
                } else {
                    tx.execute(
                        "UPDATE feishu_capsule_cards
                         SET card_stage='claimed_idle', card_revision=?1, active_dispatch_id=NULL, updated_at=?2
                         WHERE capsule_id=?3",
                        params![next_rev, now, capsule_id],
                    )
                    .map_err(|e| e.to_string())?;
                    let toks = issue_capsule_card_tokens_in_tx(
                        &tx,
                        &capsule_id,
                        next_rev,
                        &["start_analyze", "return_pool", "cancel_intake"],
                    )
                    .map_err(|e| e.to_string())?;
                    let card = claimed_idle_card(
                        cap_no,
                        &u.display_name,
                        &cap_title,
                        &cap_body,
                        source_url.as_deref(),
                        toks["start_analyze"].clone(),
                        toks["return_pool"].clone(),
                        toks["cancel_intake"].clone(),
                    );
                    ("success", "已接手此提单".into(), card)
                }
            }
            "start_analyze" | "retry_analyze" => {
                let claimer_lbl = to_user_name.as_deref().unwrap_or("当前认领人");
                if !is_current_claimer {
                    audit_card(&tx, "capsule.analyze_denied", ("reason", "仅当前认领人可启动只读分析"));
                    tx.commit().map_err(|e| e.to_string())?;
                    return Ok(ActionOutcome::Reject(
                        "warning",
                        format!("仅当前认领人（{claimer_lbl}）可启动本机只读分析"),
                    ));
                }
                let u = bound_user.as_ref().unwrap();
                consume_current_rev(&tx)?;
                if hub.bot.user_known_no_ready_agent(&u.id) {
                    tx.execute(
                        "UPDATE feishu_capsule_cards
                         SET card_stage='need_agent', card_revision=?1, active_dispatch_id=NULL, updated_at=?2
                         WHERE capsule_id=?3",
                        params![next_rev, now, capsule_id],
                    )
                    .map_err(|e| e.to_string())?;
                    let toks = issue_capsule_card_tokens_in_tx(
                        &tx,
                        &capsule_id,
                        next_rev,
                        &["start_analyze", "return_pool", "cancel_intake"],
                    )
                    .map_err(|e| e.to_string())?;
                    if let Some(seq) = push_event(
                        &tx,
                        &u.id,
                        "feishu-bot",
                        "feishu_need_agent",
                        &capsule_id,
                        &format!("启动 #H-{cap_no} 分析需先绑定 Agent"),
                        &truncate_preview(&cap_title, 120),
                    )
                    .map_err(|e| e.to_string())?
                    {
                        user_events.push((u.id.clone(), seq));
                    }
                    let card = capsule_need_agent_card(
                        cap_no,
                        &u.display_name,
                        &cap_title,
                        "",
                        toks["start_analyze"].clone(),
                        toks["return_pool"].clone(),
                        toks["cancel_intake"].clone(),
                    );
                    ("warning", "请先在桌面端绑定并登录至少一个 Agent".into(), card)
                } else {
                    let did = create_analysis_dispatch(&tx, &u.id, &mut user_events)?;
                    tx.execute(
                        "UPDATE feishu_capsule_cards
                         SET card_stage='analyzing', card_revision=?1, active_dispatch_id=?2, updated_at=?3
                         WHERE capsule_id=?4",
                        params![next_rev, did, now, capsule_id],
                    )
                    .map_err(|e| e.to_string())?;
                    let toks = issue_capsule_card_tokens_in_tx(&tx, &capsule_id, next_rev, &["cancel_intake", "return_pool"])
                        .map_err(|e| e.to_string())?;
                    let card = analyzing_card(
                        cap_no,
                        &u.display_name,
                        &cap_title,
                        &format!("等待 {} 的桌面端上线领取并执行只读分析（不修改任何文件）…", u.display_name),
                        toks["cancel_intake"].clone(),
                        toks["return_pool"].clone(),
                    );
                    ("success", "已启动只读分析".into(), card)
                }
            }
            "return_pool" => {
                let allowed = if card_stage == "directed_open" {
                    // S2 定向待接手：允许提单人(免绑)、被@人本人(含未绑定婉拒退池!)、管理员/项目维护者
                    is_reporter || is_intended || is_admin_or_maintainer
                } else {
                    // S3/S4/S5/S7b：允许当前认领/执行人或管理员/项目维护者
                    is_current_claimer || is_admin_or_maintainer
                };
                if !allowed {
                    let msg = if card_stage == "directed_open" {
                        "仅被指派人、提单发起人或管理员可退回待认领池"
                    } else {
                        "仅当前处理人或项目管理员可释放回待认领池"
                    };
                    audit_card(&tx, "capsule.release_denied", ("reason", msg));
                    tx.commit().map_err(|e| e.to_string())?;
                    return Ok(ActionOutcome::Reject("warning", msg.into()));
                }
                consume_current_rev(&tx)?;
                cancel_active_dispatch_in_tx(&tx, &mut user_events)?;
                tx.execute(
                    "UPDATE capsules
                     SET status='pool', to_user=NULL, claimed_at=NULL, intended_assignee_open_id=NULL, updated_at=?1
                     WHERE id=?2",
                    params![now, capsule_id],
                )
                .map_err(|e| e.to_string())?;
                tx.execute(
                    "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,actor_open_id,created_at)
                     VALUES (?1,?2,?3,'status','已退回待认领池',?4,?5,?6)",
                    params![new_id(), capsule_id, operator.actor_uid(), operator.display_name(), op_oid, now],
                )
                .map_err(|e| e.to_string())?;
                tx.execute(
                    "UPDATE feishu_capsule_cards
                     SET card_stage='pool', card_revision=?1, intended_assignee_open_id=NULL,
                         intended_assignee_name=NULL, active_dispatch_id=NULL, updated_at=?2
                     WHERE capsule_id=?3",
                    params![next_rev, now, capsule_id],
                )
                .map_err(|e| e.to_string())?;
                let toks = issue_capsule_card_tokens_in_tx(
                    &tx,
                    &capsule_id,
                    next_rev,
                    &["claim_analyze", "claim_only", "cancel_intake"],
                )
                .map_err(|e| e.to_string())?;
                let _ = crate::feishu_sync::enqueue_writeback_in_tx(&tx, &capsule_id, "release", json!({}));
                let role_label = if is_current_claimer {
                    "认领人"
                } else if operator.is_team_admin() {
                    "管理员"
                } else if is_proj_maintainer {
                    "项目维护者"
                } else if is_intended {
                    "被指派人"
                } else {
                    "提单人"
                };
                audit_card(&tx, "capsule.release", ("role_label", role_label));
                // 释放会清掉正文里前认领人的负责人与状态，卡片必须用刷新后的正文
                let cap_body: String = tx
                    .query_row("SELECT body FROM capsules WHERE id=?1", [&capsule_id], |r| r.get(0))
                    .map_err(|e| e.to_string())?;
                let (group_label, group_notice) = load_capsule_group_hints(&tx, &capsule_id);
                let card = pool_intake_card_with_group(
                    cap_no,
                    &project_name,
                    &cap_title,
                    &cap_body,
                    &reporter_name,
                    source_url.as_deref(),
                    group_label.as_deref(),
                    group_notice.as_deref(),
                    toks["claim_analyze"].clone(),
                    toks["claim_only"].clone(),
                    toks["cancel_intake"].clone(),
                );
                ("info", "已退回待认领池".into(), card)
            }
            // 子任务负责人点停止：只停本机任务，子任务仍归本人
            "cancel_intake"
                if is_subtask
                    && is_current_claimer
                    && !is_reporter
                    && !operator.is_team_admin()
                    && matches!(card_stage.as_str(), "analyzing" | "executing") =>
            {
                consume_current_rev(&tx)?;
                cancel_active_dispatch_in_tx(&tx, &mut user_events)?;
                crate::collab::keep_after_stop(&tx, &capsule_id).map_err(|e| e.to_string())?;
                audit_card(&tx, "capsule.agent_stop", ("role_label", "负责人"));
                let snap = render_single_capsule_card(&tx, &capsule_id).map_err(|e| e.to_string())?;
                let Some((card, ..)) = snap else {
                    return Ok(ActionOutcome::Reject("warning", "该提单卡片不存在或已清理".into()));
                };
                ("info", "已停止本机任务，子任务仍由你处理".into(), card)
            }
            "cancel_intake" => {
                let is_admin = operator.is_team_admin();
                let allowed = match card_stage.as_str() {
                    _ if is_subtask => is_reporter || is_admin,
                    "pool" => is_reporter || is_admin,
                    "directed_open" => is_reporter || is_intended || is_admin,
                    // 已认领阶段严格仅限认领人、提单人或管理员，禁止普通项目维护者或无关成员越权取消/停止
                    _ => is_reporter || is_current_claimer || is_admin,
                };
                if !allowed {
                    let _ = crate::audit::log(
                        &tx,
                        &audit_actor,
                        "capsule.cancel_denied",
                        ("capsule", &capsule_id),
                        (!project_id.is_empty()).then_some(project_id.as_str()),
                        json!({
                            "no": cap_no,
                            "stage": card_stage,
                            "via": "feishu_card",
                            "operator_open_id": op_oid,
                            "reason": "仅认领人、提单人或管理员可取消/停止",
                        }),
                    );
                    tx.commit().map_err(|e| e.to_string())?;
                    let msg = if is_subtask {
                        "仅提单人或管理员可取消子任务；不处理时请退回待认领池"
                    } else if card_stage == "pool" {
                        "仅提单人或管理员可取消此提单"
                    } else {
                        "仅认领人、提单人或管理员可取消/停止该胶囊"
                    };
                    return Ok(ActionOutcome::Reject("warning", msg.into()));
                }
                let role_label = if is_current_claimer {
                    "认领人"
                } else if is_reporter {
                    "提单人"
                } else if is_admin {
                    "管理员"
                } else {
                    "被指派人"
                };
                consume_current_rev(&tx)?;
                cancel_active_dispatch_in_tx(&tx, &mut user_events)?;
                if let Some((_, _, notes)) = sync_capsule_cancelled_in_tx(
                    &tx,
                    &capsule_id,
                    operator.actor_uid(),
                    operator.display_name(),
                    Some(op_oid),
                    "已在飞书卡片取消提单",
                    "feishu-bot",
                )
                .map_err(|e| e.to_string())?
                {
                    user_events.extend(notes);
                }
                let _ = crate::audit::log(
                    &tx,
                    &audit_actor,
                    "capsule.cancel",
                    ("capsule", &capsule_id),
                    (!project_id.is_empty()).then_some(project_id.as_str()),
                    json!({
                        "no": cap_no,
                        "stage": card_stage,
                        "via": "feishu_card",
                        "role_label": role_label,
                    }),
                );
                let card = cancelled_capsule_card(
                    cap_no,
                    &project_name,
                    &cap_title,
                    &cap_body,
                    operator.display_name(),
                );
                record_last_card_sync_in_db(
                    &tx,
                    &capsule_id,
                    &json!({
                        "ok": true,
                        "stage": "cancelled",
                        "revision": next_rev,
                        "card_message_id": card_mid,
                        "via": "card_callback",
                        "actor_name": operator.display_name(),
                        "at": now,
                    }),
                );
                ("info", "已取消此提单".into(), card)
            }
            _ => {
                return Ok(ActionOutcome::Reject("warning", "不支持的卡片按钮操作".into()));
            }
        };

        let mut new_card = new_card;
        crate::collab::decorate_card(&tx, &capsule_id, &mut new_card);
        tx.commit().map_err(|e| e.to_string())?;
        Ok(ActionOutcome::Applied {
            toast_type,
            toast_msg,
            card: new_card,
            place,
            project_id,
            cap_no,
            actor_uid: operator.actor_uid().to_string(),
            user_events,
        })
    })();

    match result {
        Ok(ActionOutcome::Reject(t, msg)) => Some(card_callback_response(t, &msg, None)),
        Ok(ActionOutcome::StaleRefresh(msg, card_opt)) => {
            let pair = card_opt.as_ref().map(|(c, p)| (c, p));
            Some(card_callback_response("info", &msg, pair))
        }
        Ok(ActionOutcome::Applied {
            toast_type,
            toast_msg,
            card,
            place,
            project_id,
            cap_no,
            actor_uid,
            user_events,
        }) => {
            for (uid, seq) in user_events {
                hub.stream.notify_user_event(&uid, seq);
            }
            if !project_id.is_empty() {
                hub.stream
                    .notify_capsule_project(&project_id, Some(format!("#H-{cap_no}")), now_ms(), &actor_uid);
            }
            hub.notify_writeback();
            Some(card_callback_response(toast_type, &toast_msg, Some((&card, &place))))
        }
        Err(e) => {
            let msg = format!("处理提单卡片操作失败：{e}");
            eprintln!("[devpulse-hub] {msg}");
            api.record_callback_error(msg.clone());
            Some(card_callback_response("error", &msg, None))
        }
    }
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
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
    )> = {
        let db = hub.db();
        match db
            .query_row(
                "SELECT a.token_execute, a.dispatch_id, COALESCE(a.task_id, d.task_id), a.target_user_id, a.authorized_open_id,
                        a.task_title, a.project_name, a.branch, a.agent, a.summary, a.card_message_id, a.decision,
                        (a.token_execute = ?1), d.sender_open_id, d.reporter_open_id, a.reporter_open_id,
                        d.project_id, d.capsule_id, COALESCE(d.prompt, '')
                 FROM feishu_dispatch_actions a
                 LEFT JOIN feishu_dispatches d ON d.id = a.dispatch_id
                 WHERE a.token_execute = ?1 OR a.token_cancel = ?1",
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
                        r.get(13)?,
                        r.get(14)?,
                        r.get(15)?,
                        r.get(16)?,
                        r.get(17)?,
                        r.get(18)?,
                    ))
                },
            )
            .optional()
        {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("查询分析卡片操作失败：{e}");
                eprintln!("[devpulse-hub] {msg}");
                api.record_callback_error(msg.clone());
                return Some(card_callback_response("error", &msg, None));
            }
        }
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
        sender_open_id,
        dispatch_reporter_open_id,
        action_reporter_open_id,
        dispatch_project_id,
        dispatch_capsule_id,
        dispatch_prompt,
    )) = row
    else {
        let msg = "该卡片操作已过期或已处理，请刷新状态或重新发起".to_string();
        eprintln!("[devpulse-hub] 卡片回调未命中令牌");
        return Some(card_callback_response("warning", &msg, None));
    };

    if existing_decision.is_some() {
        return Some(card_callback_response("info", "该操作已完成，无需重复点击", None));
    }

    // 双轨身份解析：先解 CardOperator（已绑成员 vs 未绑飞书提单人），再按动作验权，绝不前置一刀切误拦未绑定提单人！
    let op_oid = action.operator_open_id.trim();
    let (operator, linked_cap_id, cap_reporter_oid, cap_meta, target_display_name) = {
        let db = hub.db();
        let linked_cid = dispatch_capsule_id.clone().or_else(|| {
            resolve_linked_capsule_id(&db, dispatch_project_id.as_deref(), &[&task_title, &dispatch_prompt])
        });
        let cap_rep_oid = linked_cid
            .as_deref()
            .and_then(|cid| lookup_capsule_reporter_open_id(&db, cid));
        let cap_meta: Option<(i64, String, Option<String>)> = linked_cid.as_deref().and_then(|cid| {
            db.query_row(
                "SELECT no, from_user, to_user FROM capsules WHERE id=?1",
                [cid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .ok()
            .flatten()
        });
        let cap_rep_name: Option<String> = linked_cid.as_deref().and_then(|cid| {
            db.query_row(
                "SELECT COALESCE(NULLIF(fc.reporter_name,''), c.reporter_name)
                 FROM capsules c LEFT JOIN feishu_capsule_cards fc ON fc.capsule_id = c.id
                 WHERE c.id = ?1",
                [cid],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .ok()
            .flatten()
            .flatten()
        });
        let target_name: String = db
            .query_row("SELECT display_name FROM users WHERE id=?1", [&target_uid], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
            .unwrap_or_else(|| "执行成员".into());
        let is_rep_match = !op_oid.is_empty() && cap_rep_oid.as_deref() == Some(op_oid);
        let op = resolve_card_operator_local(
            &db,
            op_oid,
            action.operator_name.as_deref(),
            is_rep_match.then(|| cap_rep_name.as_deref()).flatten(),
            None,
        );
        (op, linked_cid, cap_rep_oid, cap_meta, target_name)
    };

    let bound_user = operator.bound_user();
    let is_target = bound_user
        .as_ref()
        .is_some_and(|u| u.id == target_uid && !authorized_open_id.is_empty() && authorized_open_id == op_oid);
    let audit_actor = bound_user.clone().unwrap_or_else(|| User {
        id: if op_oid.is_empty() {
            "feishu:unknown".into()
        } else {
            format!("feishu:{op_oid}")
        },
        username: String::new(),
        display_name: operator.display_name().to_string(),
        role: "member".into(),
    });
    let mut cancel_role_label = "认领人";
    let mut cancel_by_owner_side = false;

    if is_execute {
        if !is_target {
            let target = match linked_cap_id.as_deref() {
                Some(cid) => ("capsule", cid),
                None => ("feishu_dispatch", dispatch_id.as_str()),
            };
            let _ = crate::audit::log(
                &hub.db(),
                &audit_actor,
                "capsule.execute_denied",
                target,
                dispatch_project_id.as_deref().filter(|s| !s.is_empty()),
                json!({
                    "no": cap_meta.as_ref().map(|m| m.0),
                    "via": "feishu_confirm_card",
                    "dispatch_id": dispatch_id,
                    "operator_open_id": op_oid,
                    "reason": "仅任务执行成员本人可确认修改代码",
                }),
            );
            return Some(card_callback_response(
                "warning",
                &format!("仅任务执行成员本人（{target_display_name}）可确认修改代码"),
                None,
            ));
        }
    } else {
        let is_team_admin = operator.is_team_admin();
        let is_claimer = is_target
            || bound_user.as_ref().is_some_and(|u| {
                u.id == target_uid || cap_meta.as_ref().and_then(|m| m.2.as_deref()) == Some(u.id.as_str())
            });
        let is_reporter_or_sender = (!op_oid.is_empty()
            && (sender_open_id.as_deref() == Some(op_oid)
                || dispatch_reporter_open_id.as_deref() == Some(op_oid)
                || action_reporter_open_id.as_deref() == Some(op_oid)
                || cap_reporter_oid.as_deref() == Some(op_oid)))
            || bound_user
                .as_ref()
                .is_some_and(|u| cap_meta.as_ref().map(|m| m.1.as_str()) == Some(u.id.as_str()));
        if !is_claimer && !is_reporter_or_sender && !is_team_admin {
            let db = hub.db();
            let target = match linked_cap_id.as_deref() {
                Some(cid) => ("capsule", cid),
                None => ("feishu_dispatch", dispatch_id.as_str()),
            };
            let _ = crate::audit::log(
                &db,
                &audit_actor,
                "capsule.cancel_denied",
                target,
                dispatch_project_id.as_deref().filter(|s| !s.is_empty()),
                json!({
                    "no": cap_meta.as_ref().map(|m| m.0),
                    "via": "feishu_confirm_card",
                    "dispatch_id": dispatch_id,
                    "operator_open_id": op_oid,
                    "reason": "仅认领人、提单人或管理员可取消/停止",
                }),
            );
            return Some(card_callback_response(
                "warning",
                "仅认领人、提单人或管理员可取消/停止该胶囊",
                None,
            ));
        }
        cancel_by_owner_side = is_reporter_or_sender || is_team_admin;
        cancel_role_label = if is_claimer {
            "认领人"
        } else if is_reporter_or_sender {
            "提单人"
        } else {
            "管理员"
        };
    }

    let now = now_ms();
    let card_mid = if card_message_id.is_empty() {
        action.message_id.clone()
    } else {
        card_message_id
    };

    if !is_execute {
        let actor_uid = operator.actor_uid().to_string();
        let actor_name = operator.display_name().to_string();
        // 协作单子任务的负责人停止任务时，子任务仍归本人；提单人和管理员停止即取消子任务
        let keep = cancel_role_label == "认领人"
            && !cancel_by_owner_side
            && linked_cap_id
                .as_deref()
                .is_some_and(|cid| matches!(crate::collab::parent_of(&hub.db(), cid), Ok(Some(_))));
        let outcome = {
            let mut conn = hub.db();
            let res: rusqlite::Result<(usize, Option<i64>, Option<(Option<String>, i64, Vec<(String, i64)>)>)> = (|| {
                let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let changed = tx.execute(
                    "UPDATE feishu_dispatch_actions SET decision='cancel', decided_at=?1 WHERE token_execute=?2 AND decision IS NULL",
                    params![now, token_execute],
                )?;
                if changed == 0 {
                    tx.commit()?;
                    return Ok((0, None, None));
                }
                tx.execute(
                    "UPDATE feishu_dispatches SET status='cancelled', updated_at=?1 WHERE id=?2",
                    params![now, dispatch_id],
                )?;
                let seq = push_event(
                    &tx,
                    &target_uid,
                    "feishu-bot",
                    "feishu_approval_decision",
                    &dispatch_id,
                    "飞书卡片已停止/取消任务",
                    &task_title,
                )?;
                let cap_sync = if keep && let Some(ref cid) = linked_cap_id {
                    crate::collab::keep_after_stop(&tx, cid)?;
                    None
                } else if let Some(ref cid) = linked_cap_id {
                    sync_capsule_cancelled_in_tx(
                        &tx,
                        cid,
                        &actor_uid,
                        &actor_name,
                        (!op_oid.is_empty()).then_some(op_oid),
                        "已在飞书分析卡片点击停止/取消",
                        "feishu-bot",
                    )?
                } else {
                    None
                };
                let audit_target = match linked_cap_id.as_deref() {
                    Some(cid) => ("capsule", cid),
                    None => ("feishu_dispatch", dispatch_id.as_str()),
                };
                let _ = crate::audit::log(
                    &tx,
                    &audit_actor,
                    if keep { "capsule.agent_stop" } else { "capsule.cancel" },
                    audit_target,
                    dispatch_project_id.as_deref().filter(|s| !s.is_empty()),
                    json!({
                        "no": cap_meta.as_ref().map(|m| m.0),
                        "via": "feishu_confirm_card",
                        "dispatch_id": dispatch_id,
                        "role_label": cancel_role_label,
                    }),
                );
                tx.commit()?;
                Ok((changed, seq, cap_sync))
            })();
            res
        };

        let (changed, seq, cap_sync) = match outcome {
            Ok(v) => v,
            Err(e) => {
                let msg = format!("停止/取消任务落盘失败：{e}");
                eprintln!("[devpulse-hub] {msg}");
                api.record_callback_error(msg.clone());
                return Some(card_callback_response("error", &msg, None));
            }
        };
        if changed == 0 {
            return Some(card_callback_response("info", "该操作已完成，无需重复点击", None));
        }
        if let Some(seq) = seq {
            hub.stream.notify_user_event(&target_uid, seq);
        }
        if let Some((cap_pid, cap_no, user_notes)) = cap_sync {
            for (uid, s) in user_notes {
                hub.stream.notify_user_event(&uid, s);
            }
            if let Some(pid) = cap_pid
                .filter(|s| !s.is_empty())
                .or_else(|| dispatch_project_id.clone().filter(|s| !s.is_empty()))
            {
                hub.stream
                    .notify_capsule_project(&pid, Some(format!("#H-{cap_no}")), now_ms(), &actor_uid);
            }
        } else if let Some(pid) = dispatch_project_id.as_deref().filter(|s| !s.is_empty()) {
            hub.stream.notify_capsule_project(
                pid,
                cap_meta.as_ref().map(|m| format!("#H-{}", m.0)),
                now_ms(),
                &actor_uid,
            );
        }
        hub.notify_writeback();

        let kept_card = match linked_cap_id.as_deref() {
            Some(cid) if keep => render_capsule_card_snapshot(&hub.db(), cid).ok().flatten().map(|s| s.0),
            _ => None,
        };
        let stopped_card = if let Some(card) = kept_card {
            card
        } else if let Some(ref cid) = linked_cap_id
            && let Ok(Some((cap_no, proj_name, cap_title))) = hub.db().query_row(
                "SELECT c.no, COALESCE(hp.name, ''), c.title
                 FROM feishu_capsule_cards fc
                 JOIN capsules c ON c.id = fc.capsule_id
                 LEFT JOIN hub_projects hp ON hp.id = c.project_id
                 WHERE fc.capsule_id=?1",
                [cid],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            ).optional()
        {
            cancelled_capsule_card(
                cap_no,
                project_name.as_deref().unwrap_or(proj_name.as_str()),
                &cap_title,
                &summary,
                &actor_name,
            )
        } else {
            task_result_card(
                "cancelled",
                &task_title,
                project_name.as_deref(),
                branch.as_deref(),
                agent.as_deref(),
                &summary,
            )
        };
        return Some(card_callback_response(
            "info",
            if keep { "已停止本机任务，子任务仍由你处理" } else { "已停止并取消任务" },
            Some((&stopped_card, &action.place)),
        ));
    }

    // 确认开始执行：写入一条 mode='execute' 的续接派活，复用同一 task_id、capsule_id 与同一张飞书卡片
    let exec_dispatch_id = new_id();
    let effective_reporter = action_reporter_open_id
        .or(dispatch_reporter_open_id)
        .or(cap_reporter_oid)
        .or(sender_open_id);
    let outcome = {
        let mut conn = hub.db();
        let res: rusqlite::Result<(usize, Option<i64>, Option<(i64, String)>)> = (|| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let changed = tx.execute(
                "UPDATE feishu_dispatch_actions SET decision='execute', decided_at=?1 WHERE token_execute=?2 AND decision IS NULL",
                params![now, token_execute],
            )?;
            if changed == 0 {
                tx.commit()?;
                return Ok((0, None, None));
            }
            let orig: Option<(String, String, Option<String>, Option<String>, Option<String>, Option<String>)> = tx
                .query_row(
                    "SELECT chat_id, chat_type, chat_name, project_id, project_hint, capsule_id FROM feishu_dispatches WHERE id=?1",
                    [&dispatch_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
                )
                .optional()?;
            let (chat_id, chat_type, chat_name, project_id, project_hint, capsule_id) = orig.unwrap_or_else(|| {
                (
                    action.place.id.clone(),
                    action.place.kind.as_str().into(),
                    action.place.name.clone(),
                    dispatch_project_id.clone(),
                    None,
                    linked_cap_id.clone(),
                )
            });
            let synth_msg_id = format!("confirm_{exec_dispatch_id}");
            tx.execute(
                "INSERT INTO feishu_dispatches
                 (id, target_user_id, sender_open_id, sender_name, reporter_open_id, chat_id, chat_type, chat_name,
                  message_id, parent_id, parent_task_id, reply_card_id, project_id, project_hint, force_new, mode, prompt,
                  capsule_id, status, task_title, created_at, updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,0,'execute',?15,?16,'queued',?17,?18,?18)",
                params![
                    exec_dispatch_id,
                    target_uid,
                    action.operator_open_id,
                    action.operator_name,
                    effective_reporter,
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
                    capsule_id,
                    task_title,
                    now
                ],
            )?;
            let mut s6a_info: Option<(i64, String)> = None;
            if let Some(ref cid) = capsule_id
                && let Ok(Some((cur_rev, cap_no))) = tx
                    .query_row(
                        "SELECT fc.card_revision, c.no FROM feishu_capsule_cards fc JOIN capsules c ON c.id=fc.capsule_id WHERE fc.capsule_id=?1",
                        [cid],
                        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
                    )
                    .optional()
            {
                let next_rev = cur_rev + 1;
                tx.execute(
                    "UPDATE feishu_capsule_card_tokens
                     SET consumed_at=?1
                     WHERE capsule_id=?2 AND consumed_at IS NULL",
                    params![now, cid],
                )?;
                tx.execute(
                    "UPDATE feishu_capsule_cards SET card_stage='executing', card_revision=?1, active_dispatch_id=?2, updated_at=?3 WHERE capsule_id=?4",
                    params![next_rev, exec_dispatch_id, now, cid],
                )?;
                let toks = issue_capsule_card_tokens_in_tx(&tx, cid, next_rev, &["cancel_intake"])?;
                if let Some(ctok) = toks.get("cancel_intake").cloned() {
                    s6a_info = Some((cap_no, ctok));
                }
            }
            let s = push_event(
                &tx,
                &target_uid,
                "feishu-bot",
                "feishu_dispatch",
                &exec_dispatch_id,
                "飞书卡片已确认开始执行",
                &task_title,
            )?;
            tx.commit()?;
            Ok((changed, s, s6a_info))
        })();
        res
    };
    let (changed, seq, s6a_info) = match outcome {
        Ok(v) => v,
        Err(e) => {
            let msg = format!("启动执行派活失败：{e}");
            eprintln!("[devpulse-hub] {msg}");
            api.record_callback_error(msg.clone());
            return Some(card_callback_response("error", &msg, None));
        }
    };
    if changed == 0 {
        return Some(card_callback_response("info", "该操作已完成，无需重复点击", None));
    }
    if let Some(seq) = seq {
        hub.stream.notify_user_event(&target_uid, seq);
    }

    let running_card = match s6a_info {
        Some((cap_no, cancel_tok)) => {
            executing_capsule_card(cap_no, &target_display_name, &task_title, cancel_tok)
        }
        None => CardOut {
            title: Some(format!("执行中 · {task_title}")),
            template: CardTemplate::Blue,
            markdown: "已确认分析方案，正在唤醒桌面端实施代码修改与验证…".into(),
            ..Default::default()
        },
    };
    Some(card_callback_response(
        "success",
        "已开始执行",
        Some((&running_card, &action.place)),
    ))
}

fn lookup_bound_member_with_role(
    db: &rusqlite::Connection,
    open_id: &str,
) -> rusqlite::Result<Option<(String, String, String)>> {
    if open_id.is_empty() {
        return Ok(None);
    }
    db.query_row(
        "SELECT b.user_id, u.display_name, u.role
         FROM feishu_member_bindings b
         JOIN users u ON u.id = b.user_id
         WHERE b.open_id = ?1 AND u.id NOT IN (SELECT user_id FROM disabled_users)",
        [open_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
}

/// 从文本中提取首个 `#H-<数字>` 或 `H-<数字>` 胶囊编号。
fn extract_capsule_no(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let is_hash_h = i + 3 <= bytes.len()
            && bytes[i] == b'#'
            && matches!(bytes[i + 1], b'H' | b'h')
            && bytes[i + 2] == b'-';
        let is_plain_h = !is_hash_h
            && i + 2 <= bytes.len()
            && matches!(bytes[i], b'H' | b'h')
            && bytes[i + 1] == b'-'
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric());
        if is_hash_h || is_plain_h {
            let start = if is_hash_h { i + 3 } else { i + 2 };
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end > start
                && let Ok(n) = text[start..end].parse::<i64>()
                && n > 0
            {
                return Some(n);
            }
        }
        i += 1;
    }
    None
}

fn resolve_linked_capsule_id(
    db: &rusqlite::Connection,
    project_id: Option<&str>,
    texts: &[&str],
) -> Option<String> {
    for text in texts {
        if let Some(no) = extract_capsule_no(text) {
            let found: Option<(String, Option<String>)> = db
                .query_row("SELECT id, project_id FROM capsules WHERE no=?1 AND is_parent=0", [no], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()
                .ok()
                .flatten();
            if let Some((cid, cap_pid)) = found {
                if project_id.is_none() || cap_pid.is_none() || cap_pid.as_deref() == project_id {
                    return Some(cid);
                }
            }
        }
    }
    None
}

fn resolve_dispatch_capsule_id(
    db: &rusqlite::Connection,
    project_id: Option<&str>,
    parent_id: Option<&str>,
    prompt: &str,
) -> Option<String> {
    if let Some(pid) = parent_id.filter(|s| !s.is_empty()) {
        if let Ok(Some(cid)) = db
            .query_row(
                "SELECT fc.capsule_id FROM feishu_capsule_cards fc JOIN capsules c ON c.id=fc.capsule_id
                 WHERE fc.card_message_id=?1 AND c.is_parent=0",
                [pid],
                |r| r.get::<_, String>(0),
            )
            .optional()
        {
            return Some(cid);
        }
        if let Ok(Some(cid)) = db
            .query_row(
                "SELECT capsule_id FROM feishu_dispatches WHERE reply_card_id=?1 AND capsule_id IS NOT NULL ORDER BY created_at DESC LIMIT 1",
                [pid],
                |r| r.get::<_, String>(0),
            )
            .optional()
        {
            return Some(cid);
        }
        let needle = format!("\"intake_card_message_id\":\"{pid}\"");
        if let Ok(Some(cid)) = db
            .query_row(
                "SELECT id FROM capsules WHERE source_meta_json LIKE ?1 AND is_parent=0 ORDER BY updated_at DESC LIMIT 1",
                [format!("%{needle}%")],
                |r| r.get::<_, String>(0),
            )
            .optional()
        {
            return Some(cid);
        }
    }
    resolve_linked_capsule_id(db, project_id, &[prompt])
}

/// 在事务内同步将关联胶囊置为 `cancelled`，写入状态事件（含真实署名）并同步更新飞书主控卡阶段。
/// `event_actor` 为写入 `events` 表时的触发方标识（飞书卡片操作传 `"feishu-bot"`，避免本人从飞书取消时被 `push_event` 去重吞掉导致桌面端重连/轮询收不到状态事件）。
pub(crate) fn sync_capsule_cancelled_in_tx(
    tx: &rusqlite::Transaction<'_>,
    capsule_id: &str,
    actor_uid: &str,
    actor_name: &str,
    actor_open_id: Option<&str>,
    reason: &str,
    event_actor: &str,
) -> rusqlite::Result<Option<(Option<String>, i64, Vec<(String, i64)>)>> {
    let row: Option<(i64, String, Option<String>, String, String, Option<String>)> = tx
        .query_row(
            "SELECT no, from_user, to_user, title, status, project_id FROM capsules WHERE id=?1",
            [capsule_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    let Some((cap_no, from_user, to_user, cap_title, cur_status, project_id)) = row else {
        return Ok(None);
    };
    if matches!(cur_status.as_str(), "done" | "cancelled") {
        return Ok(None);
    }
    let now = now_ms();
    tx.execute(
        "UPDATE capsules SET status='cancelled', updated_at=?1 WHERE id=?2",
        params![now, capsule_id],
    )?;
    tx.execute(
        "UPDATE feishu_capsule_card_tokens
         SET consumed_at=?1, consumed_by_open_id=COALESCE(?2, consumed_by_open_id)
         WHERE capsule_id=?3 AND consumed_at IS NULL",
        params![now, actor_open_id, capsule_id],
    )?;
    tx.execute(
        "UPDATE feishu_capsule_cards
         SET card_stage='cancelled', card_revision=card_revision+1, active_dispatch_id=NULL,
             cancelled_by_name=?1, updated_at=?2
         WHERE capsule_id=?3",
        params![actor_name, now, capsule_id],
    )?;
    // 兜底取消任何仍处于在途状态的关联派活，确保四端状态完全收敛
    let mut active_disps: Vec<(String, String, Option<String>, String, Option<String>)> = Vec::new();
    {
        let mut st = tx.prepare(
            "SELECT id, target_user_id, task_id, status, reply_card_id
             FROM feishu_dispatches
             WHERE capsule_id=?1 AND status IN ('queued','running','stopping','awaiting_confirm')",
        )?;
        for row in st
            .query_map([capsule_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .flatten()
        {
            active_disps.push(row);
        }
    }
    let mut notes = Vec::new();
    for (did, tuid, tid, st_name, card_mid) in active_disps {
        tx.execute(
            "UPDATE feishu_dispatches SET status='cancelled', updated_at=?1 WHERE id=?2",
            params![now, did],
        )?;
        tx.execute("DELETE FROM feishu_dispatch_approvals WHERE dispatch_id=?1", [&did])?;
        let updated_acts = tx.execute(
            "UPDATE feishu_dispatch_actions SET decision='cancel', decided_at=?1 WHERE dispatch_id=?2 AND decision IS NULL",
            params![now, did],
        )?;
        if updated_acts == 0 && matches!(st_name.as_str(), "running" | "stopping") {
            let et = random_token("hexec");
            let ct = random_token("hcan");
            tx.execute(
                "INSERT INTO feishu_dispatch_actions
                 (token_execute, token_cancel, dispatch_id, task_id, target_user_id, authorized_open_id,
                  task_title, summary, card_message_id, decision, decided_at, created_at)
                 VALUES (?1,?2,?3,?4,?5,'',?6,'',?7,'cancel',?8,?8)",
                params![et, ct, did, tid, tuid, cap_title, card_mid.unwrap_or_default(), now],
            )?;
        }
        if let Some(seq) = push_event(
            tx,
            &tuid,
            event_actor,
            "feishu_approval_decision",
            &did,
            &format!("#H-{cap_no} 已取消"),
            &cap_title,
        )? {
            notes.push((tuid, seq));
        }
    }
    tx.execute(
        "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,actor_open_id,created_at)
         VALUES (?1,?2,?3,'status','cancelled',?4,?5,?6)",
        params![new_id(), capsule_id, actor_uid, actor_name, actor_open_id, now],
    )?;
    let _ = crate::feishu_sync::enqueue_writeback_in_tx(
        tx,
        capsule_id,
        "cancel",
        json!({ "actor_name": actor_name }),
    );
    if !reason.trim().is_empty() {
        tx.execute(
            "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,actor_open_id,created_at)
             VALUES (?1,?2,?3,'comment',?4,?5,?6,?7)",
            params![new_id(), capsule_id, actor_uid, reason, actor_name, actor_open_id, now],
        )?;
    }
    let bound_reporter_uid: Option<String> = lookup_capsule_reporter_open_id(tx, capsule_id)
        .and_then(|oid| lookup_bound_member(tx, &oid).ok().flatten())
        .map(|(uid, _)| uid);
    let mut targets: Vec<String> = Vec::new();
    for t in [
        Some(from_user.as_str()),
        to_user.as_deref(),
        bound_reporter_uid.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if !t.is_empty() && t != "feishu-sync" && !targets.iter().any(|x| x == t) {
            targets.push(t.to_string());
        }
    }
    for target in targets {
        if let Some(seq) = push_event(
            tx,
            &target,
            event_actor,
            "capsule_status",
            capsule_id,
            &format!("#H-{cap_no} 已取消"),
            &format!("{actor_name}：{cap_title}"),
        )? {
            notes.push((target, seq));
        }
    }
    Ok(Some((project_id, cap_no, notes)))
}

fn parse_member_bind_command(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rest = trimmed
        .strip_prefix("绑定")
        .or_else(|| lower.strip_prefix("/bind").and_then(|s| (s.is_empty() || s.starts_with(char::is_whitespace)).then_some(s)))
        .or_else(|| lower.strip_prefix("bind").and_then(|s| (s.is_empty() || s.starts_with(char::is_whitespace)).then_some(s)))
        .or_else(|| lower.strip_prefix("/pair").and_then(|s| (s.is_empty() || s.starts_with(char::is_whitespace)).then_some(s)))
        .or_else(|| lower.strip_prefix("pair").and_then(|s| (s.is_empty() || s.starts_with(char::is_whitespace)).then_some(s)))?;
    let code = rest.trim().trim_start_matches([':', '：']).trim();
    if code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()) {
        Some(code.to_string())
    } else {
        None
    }
}

async fn handle_member_bind_code(hub: &Hub, api: &FeishuBotApi, msg: &InboundMessage, code: &str) {
    if msg.place.kind != ChatKind::Dm {
        let card = CardOut {
            title: Some("请改用单聊发送绑定口令".into()),
            template: CardTemplate::Orange,
            markdown: "为避免泄露绑定口令，请点击机器人头像发起**单聊**，发送 `绑定 <6位口令>` 完成本人飞书身份绑定。".into(),
            ..Default::default()
        };
        let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        return;
    }
    let sender_oid = msg.sender_open_id.trim();
    if sender_oid.is_empty() {
        let card = CardOut {
            title: Some("无法识别发送者身份".into()),
            template: CardTemplate::Orange,
            markdown: "未获取到你的飞书 open_id，请稍后重试或改用 OAuth 授权绑定。".into(),
            ..Default::default()
        };
        let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        return;
    }

    let now = now_ms();
    let throttled = {
        let mut g = hub.bot.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.pair_failures.retain(|_, (_, until)| *until > now);
        g.pair_failures.get(sender_oid).is_some_and(|(count, _)| *count >= PAIR_FAIL_LIMIT)
    };
    if throttled {
        let card = CardOut {
            title: Some("绑定口令尝试次数过多".into()),
            template: CardTemplate::Orange,
            markdown: "10 分钟内失败次数已达上限，请稍后再试或在 DevPulse 桌面端改用浏览器授权绑定。".into(),
            ..Default::default()
        };
        let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        return;
    }

    let candidate: Option<(String, String)> = {
        let db = hub.db();
        db.query_row(
            "SELECT c.user_id, u.display_name
             FROM feishu_member_bind_codes c
             JOIN users u ON u.id = c.user_id
             WHERE c.code=?1 AND c.expires_at>?2 AND u.id NOT IN (SELECT user_id FROM disabled_users)",
            params![code, now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .ok()
        .flatten()
    };

    let Some((target_uid, target_display_name)) = candidate else {
        {
            let mut g = hub.bot.inner.lock().unwrap_or_else(|e| e.into_inner());
            let entry = g.pair_failures.entry(sender_oid.to_string()).or_insert((0, now + PAIR_FAIL_WINDOW_MS));
            if entry.1 <= now {
                *entry = (1, now + PAIR_FAIL_WINDOW_MS);
            } else {
                entry.0 = entry.0.saturating_add(1);
            }
        }
        let card = CardOut {
            title: Some("绑定口令无效或已过期".into()),
            template: CardTemplate::Orange,
            markdown: "请回到 DevPulse 桌面端「**团队 → 飞书**」或「**设置 → 飞书**」重新获取 6 位绑定口令后再发给我。".into(),
            ..Default::default()
        };
        let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        return;
    };

    let resolved_name = msg
        .sender_name
        .as_deref()
        .and_then(crate::feishu::clean_real_feishu_name);
    let group_chat = (msg.place.kind == ChatKind::Group).then_some(msg.place.id.as_str());
    let feishu_name = match resolved_name {
        Some(n) => n,
        None => api
            .resolve_member_name(group_chat, sender_oid)
            .await
            .and_then(|s| crate::feishu::clean_real_feishu_name(&s))
            .unwrap_or_default(),
    };

    let bind_res: Result<(crate::feishu::FeishuIdentityCheck, Option<i64>, usize), String> = (|| {
        let mut conn = hub.db();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        let still_valid: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM feishu_member_bind_codes WHERE user_id=?1 AND code=?2 AND expires_at>?3)",
                params![&target_uid, code, now_ms()],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if !still_valid {
            return Err("绑定口令已失效或已被使用，请重新获取".into());
        }
        let binding = upsert_member_binding_in_tx(&tx, &target_uid, sender_oid, None, None, &feishu_name, None)
            .map_err(|e| e.1)?;
        let identity = crate::feishu::inspect_feishu_identity(
            &tx,
            &target_uid,
            &target_display_name,
            &binding.open_id,
            &binding.feishu_name,
        );
        tx.execute("DELETE FROM feishu_member_bind_codes WHERE user_id=?1", [&target_uid])
            .map_err(|e| e.to_string())?;
        let requeued = crate::feishu_sync::requeue_unbound_assignee_claims_in_tx(
            &tx,
            &target_uid,
            &binding.open_id,
            &target_display_name,
        )
        .unwrap_or(0);
        let bound_label = identity
            .real_feishu_name
            .clone()
            .unwrap_or_else(|| {
                identity
                    .open_id_tail
                    .as_deref()
                    .map(|t| format!("尾号 …{t}"))
                    .unwrap_or_else(|| "飞书账号".into())
            });
        let seq = push_event(
            &tx,
            &target_uid,
            "feishu-bot",
            "feishu_binding_updated",
            &binding.open_id,
            "团队飞书身份已绑定",
            &format!("已绑定飞书账号：{bound_label}"),
        )
        .ok()
        .flatten();
        tx.commit().map_err(|e| e.to_string())?;
        Ok((identity, seq, requeued))
    })();

    match bind_res {
        Ok((identity, seq, requeued)) => {
            if requeued > 0 {
                hub.notify_writeback();
            }
            {
                let mut g = hub.bot.inner.lock().unwrap_or_else(|e| e.into_inner());
                g.pair_failures.remove(sender_oid);
            }
            if let Some(seq) = seq {
                hub.stream.notify_user_event(&target_uid, seq);
            }
            hub.stream.notify_team("contacts.updated", &target_uid);
            let _ = api.add_glance_reaction(&msg.message_id).await;
            let bound_display = match (&identity.real_feishu_name, &identity.open_id_tail) {
                (Some(n), Some(t)) => format!("**{n}**（尾号 `…{t}`）"),
                (Some(n), None) => format!("**{n}**"),
                (None, Some(t)) => format!("尾号 `…{t}`"),
                (None, None) => "当前飞书账号".into(),
            };
            let warn_block = if let Some(ref coll) = identity.collision_with {
                let rn = identity.real_feishu_name.as_deref().unwrap_or(coll);
                format!(
                    "\n\n> ⚠️ **疑似绑错账号**：当前飞书账号实名为「**{rn}**」，与目标 DevPulse 成员「**{target_display_name}**」不同且与团队成员「**{coll}**」同名！在 DevPulse 认领任务后，飞书多维表人员列会显示为「**{rn}**」。如绑错请立即前往 DevPulse「**团队 → 飞书**」点击「**解绑**」并用本人飞书重新绑定。"
                )
            } else if identity.name_mismatch {
                let rn = identity.real_feishu_name.as_deref().unwrap_or("");
                format!(
                    "\n\n> 提示：当前飞书账号实名为「**{rn}**」（与 DevPulse 显示名「**{target_display_name}**」不同），飞书多维表人员列将显示为「**{rn}**」；如绑错账号请前往「**团队 → 飞书**」解绑重绑。"
                )
            } else {
                String::new()
            };
            let card = CardOut {
                title: Some("团队飞书身份绑定成功".into()),
                template: if identity.collision_with.is_some() {
                    CardTemplate::Orange
                } else {
                    CardTemplate::Green
                },
                markdown: format!(
                    "已将你的飞书身份（{bound_display}）与 DevPulse 成员 **{target_display_name}** 绑定。{warn_block}\n\n现在你可以：\n- 在单聊或群里 `@机器人` 派活到本机工作区\n- 在 DevPulse 认领飞书待认领池任务时，自动回写你为飞书多维表负责人"
                ),
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        }
        Err(reason) => {
            let card = CardOut {
                title: Some("团队飞书身份绑定失败".into()),
                template: CardTemplate::Orange,
                markdown: reason,
                ..Default::default()
            };
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
        }
    }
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
    async fn dispatch_is_saved_before_accepted_card_and_failure_is_reported() {
        let cards: Arc<Mutex<Vec<String>>> = Arc::default();
        let (hub, _admin_h, _bob_h) = make_hub_with_members();
        let (seen, h2) = (cards.clone(), hub.clone());
        let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
            let (seen, h2) = (seen.clone(), h2.clone());
            async move {
                let path = req.uri().path().to_string();
                if path.contains("tenant_access_token") {
                    return Json(json!({"code": 0, "tenant_access_token": "t", "expire": 7200}));
                }
                if path.ends_with("/reply") {
                    let body = axum::body::to_bytes(req.into_body(), 1 << 20).await.unwrap();
                    let n: i64 = h2.db().query_row("SELECT COUNT(*) FROM feishu_dispatches", [], |r| r.get(0)).unwrap_or(-1);
                    seen.lock().unwrap().push(format!("{n}|{}", String::from_utf8_lossy(&body)));
                }
                Json(json!({"code": 0, "data": {"message_id": "om_card"}}))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = FeishuBotApi::with_base("cli_sv", "sec_sv", Brand::Feishu, base);
        let msg = |n: u32| InboundMessage {
            event_id: format!("ev_sv_{n}"),
            message_id: format!("om_sv_{n}"),
            parent_id: None,
            place: ChatPlace { id: "oc_p2p".into(), kind: ChatKind::Dm, name: None },
            sender_open_id: "ou_bob".into(),
            sender_name: Some("小博".into()),
            sender_type: "user".into(),
            from_self: false,
            text: "修复登录".into(),
            mentions_bot: false,
            reply_to_bot: false,
            other_mentions: vec![],
            segments: Vec::new(),
            create_time_ms: now_ms(),
        };
        handle_hub_message(&hub, &api, msg(1)).await;
        let card: Option<String> = hub.db().query_row("SELECT reply_card_id FROM feishu_dispatches", [], |r| r.get(0)).unwrap();
        assert_eq!(card.as_deref(), Some("om_card"));
        {
            let c = cards.lock().unwrap();
            assert!(c[0].starts_with("1|") && c[0].contains("已受理"), "发卡时派活已入库：{}", c[0]);
        }
        hub.db()
            .execute_batch("CREATE TRIGGER no_disp BEFORE INSERT ON feishu_dispatches BEGIN SELECT RAISE(FAIL,'disk full'); END;")
            .unwrap();
        handle_hub_message(&hub, &api, msg(2)).await;
        {
            let c = cards.lock().unwrap();
            assert!(c[1].contains("派活没有保存") && !c[1].contains("已受理"), "{}", c[1]);
        }
        srv.abort();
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
            segments: Vec::new(),
            create_time_ms: now_ms(),
        };
        handle_hub_message(&hub, &api, msg).await;

        // 小博桌面端拉取待执行任务
        let pend = pending_dispatches(State(hub.clone()), bob_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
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
            ..Default::default()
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

        hub.db().execute("UPDATE feishu_dispatch_approvals SET authorized_open_id='' WHERE approval_id='ap_1'", []).unwrap();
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

        hub.db().execute("UPDATE feishu_dispatch_approvals SET authorized_open_id='ou_bob' WHERE approval_id='ap_1'", []).unwrap();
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

        let pend2 = pending_dispatches(State(hub.clone()), bob_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
        assert_eq!(pend2["decided_approvals"][0]["decision"], "accept");
        let pend_as = |dev: &str| pending_dispatches(State(hub.clone()), bob_h.clone(), axum::extract::Query(PendingQuery { device: Some(dev.into()), ..Default::default() }));
        assert_eq!(pend_as("mac-2").await.unwrap()["decided_approvals"].as_array().unwrap().len(), 0, "不交给没在执行的设备");
        assert_eq!(pend_as("mac-1").await.unwrap()["decided_approvals"].as_array().unwrap().len(), 1);
        let ack = || ack_approval(
            State(hub.clone()),
            bob_h.clone(),
            Path((did.clone(), "ap_1".into())),
            axum::extract::Query(AckApprovalQuery { outcome: Some("applied".into()) }),
        );
        ack().await.unwrap();
        ack().await.unwrap();
        assert_eq!(pend_as("mac-1").await.unwrap()["decided_approvals"].as_array().unwrap().len(), 0);
        assert!(approval_outcome_card("修复", "cmd", "accept", "expired").unwrap().title.unwrap().contains("已失效"));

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
                drift_policy: None,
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
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        let pend0 = pending_dispatches(State(hub.clone()), bob_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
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
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        let pend1 = pending_dispatches(State(hub.clone()), bob_h, axum::extract::Query(Default::default())).await.unwrap();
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
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;

        let pend = pending_dispatches(State(hub.clone()), admin_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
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
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        let pend_all = pending_dispatches(State(hub.clone()), admin_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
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
                ..Default::default()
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

        let pend_exec = pending_dispatches(State(hub.clone()), admin_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
        let exec_d = pend_exec["dispatches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["parent_task_id"] == "task_adm_1")
            .expect("点击开始执行应生成续接 execute 派活");
        assert_eq!(exec_d["mode"], "execute");
        let exec_did = exec_d["id"].as_str().unwrap().to_string();

        let premature = report_result(
            State(hub.clone()), admin_h.clone(), Path(exec_did.clone()),
            Json(DispatchResultReq {
                status: "completed".into(), task_id: None, task_title: None,
                project_name: None, branch: None, agent: None, summary: String::new(),
            }),
        ).await.unwrap_err();
        assert_eq!(premature.0, StatusCode::CONFLICT);
        let _ = claim_dispatch(
            State(hub.clone()), admin_h.clone(), Path(exec_did.clone()),
            Json(ClaimDispatchReq { device: Some("mac-admin".into()), ..Default::default() }),
        ).await.unwrap();

        // 5. 手动停止回传 status="cancelled" -> Hub 状态为 cancelled（非 completed）
        let _ = report_result(
            State(hub.clone()),
            admin_h,
            Path(exec_did.clone()),
            Json(DispatchResultReq {
                status: "cancelled".into(),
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
        assert_eq!(final_st, "cancelled");
    }

    /// B2 回归：领取响应丢失后同设备可重新领取；失联只标记不重派；报到或回报后恢复。
    #[tokio::test]
    async fn claim_is_idempotent_per_device_and_silent_device_is_marked_lost_until_heartbeat() {
        let (hub, _admin_h, bob_h) = make_hub_with_members();
        let now = now_ms();
        hub.db()
            .execute(
                "INSERT INTO feishu_dispatches(id,target_user_id,sender_open_id,chat_id,chat_type,message_id,reply_card_id,mode,prompt,status,created_at,updated_at)
                 VALUES ('d1','u_bob','ou_pm','oc','group','om1','om_card','execute','修','queued',?1,?1)",
                [now],
            )
            .unwrap();
        let claim = |dev: &str| {
            let (hub, h, dev) = (hub.clone(), bob_h.clone(), dev.to_string());
            async move {
                claim_dispatch(State(hub), h, Path("d1".into()), Json(ClaimDispatchReq { device: Some(dev), heartbeat: true, ..Default::default() })).await
            }
        };
        let pending = |dev: &str| {
            let (hub, h, q) = (hub.clone(), bob_h.clone(), PendingQuery { device: Some(dev.into()), ..Default::default() });
            async move { pending_dispatches(State(hub), h, axum::extract::Query(q)).await.unwrap()["dispatches"].as_array().unwrap().len() }
        };
        let _ = claim("mac").await.unwrap();
        assert_eq!((pending("mac").await, pending("win").await), (1, 0));
        assert_eq!(claim("mac").await.unwrap()["reclaimed"], true);
        assert_eq!(claim("win").await.unwrap_err().0, StatusCode::CONFLICT);

        let bind: BindDispatchTaskReq = serde_json::from_value(json!({"task_id":"t1"})).unwrap();
        let _ = bind_dispatch_task(State(hub.clone()), bob_h.clone(), Path("d1".into()), Json(bind)).await.unwrap();
        assert_eq!(pending("mac").await, 0, "绑定任务后不再重发");
        assert_eq!(claim("mac").await.unwrap_err().0, StatusCode::CONFLICT);

        let state = || {
            hub.db()
                .query_row("SELECT status, hold_reason FROM feishu_dispatches WHERE id='d1'", [], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })
                .unwrap()
        };
        assert_eq!(mark_lost_dispatches(&hub, now + 60_000).await, 0);
        assert_eq!(mark_lost_dispatches(&hub, now_ms() + DEVICE_LOST_MS + 1).await, 1);
        assert_eq!(state(), ("running".into(), Some("lost".into())), "失联不改派活归属，也不自动重派");
        let beat = |dev: &str| {
            let (hub, h) = (hub.clone(), bob_h.clone());
            let req = HeartbeatReq { device: dev.into(), dispatch_ids: vec!["d1".into()] };
            async move { dispatch_heartbeat(State(hub), h, Json(req)).await.unwrap() }
        };
        assert_eq!(converge_stale_dispatches(&hub, 0, -1).await, 0, "会报到的设备即使超时也不自动判失败");
        let _ = beat("win").await;
        assert_eq!(state().1.as_deref(), Some("lost"), "其他设备不能代为报到");
        let _ = beat("mac").await;
        assert_eq!(state(), ("running".into(), None));

        let done: DispatchResultReq = serde_json::from_value(json!({"status":"completed","summary":"好了"})).unwrap();
        let _ = report_result(State(hub.clone()), bob_h.clone(), Path("d1".into()), Json(done)).await.unwrap();
        assert_eq!(beat("mac").await["closed"][0]["status"], "completed");
    }

    /// B1 回归：护栏暂停 / 旧桌面端的 interrupted 不得取消胶囊；恢复执行后结果仍能回写。
    #[tokio::test]
    async fn guardrail_pause_keeps_capsule_open_and_later_result_still_lands() {
        let (hub, _admin_h, bob_h) = make_hub_with_members();
        let now = now_ms();
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('p1','p1','支付','team','u_admin',1,1)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,created_at,updated_at)
                 VALUES ('cap1',7,'feishu-sync','u_bob','支付超时','', 'p1','accepted',?1,?1)",
                [now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_capsule_cards
                 (capsule_id,project_id,chat_id,chat_type,source_message_id,card_message_id,reporter_open_id,reporter_name,card_stage,card_revision,active_dispatch_id,updated_at)
                 VALUES ('cap1','p1','oc','group','om_src','om_card','ou_pm','产品','executing',2,'d1',?1)",
                [now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_capsule_card_tokens(token,capsule_id,card_revision,action_kind,created_at) VALUES ('hca_stop','cap1',2,'cancel_intake',1)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_dispatches(id,target_user_id,sender_open_id,chat_id,chat_type,message_id,mode,prompt,status,capsule_id,created_at,updated_at)
                 VALUES ('d1','u_bob','ou_pm','oc','group','om_src','execute','修','running','cap1',?1,?1)",
                [now],
            )
            .unwrap();
        }
        let report = |status: &str, summary: &str| {
            let (hub, h) = (hub.clone(), bob_h.clone());
            let body: DispatchResultReq = serde_json::from_value(json!({"status":status,"task_id":"t1","summary":summary})).unwrap();
            async move { report_result(State(hub), h, Path("d1".into()), Json(body)).await.unwrap() }
        };
        let state = || {
            hub.db()
                .query_row(
                    "SELECT d.status, d.hold_reason, c.status FROM feishu_dispatches d JOIN capsules c ON c.id=d.capsule_id WHERE d.id='d1'",
                    [],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?)),
                )
                .unwrap()
        };
        for (status, hold) in [("paused", "paused"), ("interrupted", "interrupted"), ("suspended", "interrupted")] {
            assert_eq!(report(status, "只读调用已达上限").await["hold"], hold);
            assert_eq!(state(), ("running".into(), Some(hold.into()), "accepted".into()));
            let (card, _, _) = render_dispatch_progress(&hub.db(), "d1").unwrap().unwrap();
            assert!(!card.title.unwrap().contains("取消"));
            assert!(card.markdown.contains("单据未取消"));
            assert_eq!(card.buttons[0].token, "hca_stop", "挂起卡必须保留取消入口");
        }
        let cancelled: i64 = hub.db().query_row("SELECT COUNT(*) FROM capsule_events WHERE body='cancelled'", [], |r| r.get(0)).unwrap();
        assert_eq!(cancelled, 0);

        let _ = report("running", "").await;
        assert_eq!(state(), ("running".into(), None, "accepted".into()));
        let _ = report("completed", "已修复").await;
        assert_eq!(state(), ("completed".into(), None, "done".into()));
        assert_eq!(report("paused", "迟到").await["ignored"], "completed");
    }

    #[tokio::test]
    async fn analysis_card_stop_updates_card_queues_desktop_cancel_and_syncs_capsule_pool() {
        let (hub, admin_h, bob_h) = make_hub_with_members();
        let api = FeishuBotApi::with_base("cli_team", "sec_team", Brand::Feishu, "http://127.0.0.1:9");

        // 添加第三方无权限成员 Carol
        {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('u_carol','carol','小卡','hash','member',0,NULL)", []).unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at) VALUES ('u_carol','ou_carol','小卡',1,1)",
                [],
            )
            .unwrap();
        }

        // 创建项目和一条待认领池胶囊 #H-1
        let created_proj = crate::projects::create_project(
            State(hub.clone()),
            admin_h.clone(),
            Json(crate::projects::CreateProjectReq {
                name: "DevPulse".into(),
                slug: Some("devpulse".into()),
                remote_url: None,
                visibility: Some("team".into()),
                drift_policy: None,
            }),
        )
        .await
        .unwrap();
        let pid = created_proj["project"]["id"].as_str().unwrap().to_string();

        let cap = crate::create_capsule(
            State(hub.clone()),
            admin_h.clone(),
            Json(serde_json::from_value(json!({
                "project_id": pid,
                "title": "登录页提交按钮无响应",
                "body": "点击提交没有发请求"
            })).unwrap()),
        )
        .await
        .unwrap();
        let cap_id = cap["capsule"]["id"].as_str().unwrap().to_string();
        let cap_no = cap["capsule"]["no"].as_i64().unwrap();
        assert_eq!(cap["capsule"]["status"], "pool");

        // 群里管理员 @机器人 @小博 派活并引用 #H-1
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_stop_chain_1".into(),
                message_id: "om_stop_chain_1".into(),
                parent_id: None,
                place: ChatPlace { id: "oc_team_grp".into(), kind: ChatKind::Group, name: Some("研发群".into()) },
                sender_open_id: "ou_admin".into(),
                sender_name: Some("管理员".into()),
                sender_type: "user".into(),
                from_self: false,
                text: format!("#devpulse 先帮我分析 #H-{cap_no} 登录页按钮问题"),
                mentions_bot: true,
                reply_to_bot: false,
                other_mentions: vec![MentionInfo {
                    key: "@_user_2".into(),
                    open_id: "ou_bob".into(),
                    name: "小博".into(),
                }],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;

        let pend = pending_dispatches(State(hub.clone()), bob_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
        let did = pend["dispatches"][0]["id"].as_str().unwrap().to_string();

        // 小博桌面端领取并上报分析完成 -> 生成 token_cancel
        let _ = claim_dispatch(
            State(hub.clone()),
            bob_h.clone(),
            Path(did.clone()),
            Json(ClaimDispatchReq {
                device: Some("mac-bob".into()),
                task_id: Some("task_bob_stop_1".into()),
                task_title: Some(format!("#H-{cap_no} 登录页提交按钮无响应")),
                project_name: Some("DevPulse".into()),
                capsule_id: None,
                heartbeat: false,
            }),
        )
        .await
        .unwrap();
        let _ = report_result(
            State(hub.clone()),
            bob_h.clone(),
            Path(did.clone()),
            Json(DispatchResultReq {
                status: "analysis_ready".into(),
                task_id: Some("task_bob_stop_1".into()),
                task_title: Some(format!("#H-{cap_no} 登录页提交按钮无响应")),
                project_name: Some("DevPulse".into()),
                branch: Some("devpulse/stop1".into()),
                agent: Some("codex".into()),
                summary: "已定位 LoginForm.tsx 缺少 onClick 绑定。".into(),
            }),
        )
        .await
        .unwrap();

        let tok_cancel: String = hub
            .db()
            .query_row("SELECT token_cancel FROM feishu_dispatch_actions WHERE dispatch_id=?1", [&did], |r| r.get(0))
            .unwrap();

        // 1. 无关成员 Carol 点击停止 -> 被拦截并给出可见 warning toast，任务与胶囊均不受影响
        let deny = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_stop_deny".into(),
                operator_open_id: "ou_carol".into(),
                operator_name: Some("小卡".into()),
                message_id: "om_card_stop".into(),
                place: ChatPlace { id: "oc_team_grp".into(), kind: ChatKind::Group, name: None },
                token: tok_cancel.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(deny["toast"]["type"], "warning");
        assert!(deny["toast"]["content"].as_str().unwrap().contains("仅认领人、提单人或管理员"));
        let carol_denied: i64 = hub
            .db()
            .query_row(
                "SELECT COUNT(*) FROM audit_logs WHERE action='capsule.cancel_denied'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(carol_denied, 1);

        // 2. 订阅 SSE 流确认胶囊状态同步广播
        let mut sse_rx = hub.stream.subscribe();

        // 3. 执行成员小博点击「停止 / 取消」-> 立即返回更新后的 Card 2.0 卡片与 toast，派活置 cancelled，胶囊同步置 cancelled，桌面待拉取队列含 cancel 动作
        let resp = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_stop_ok".into(),
                operator_open_id: "ou_bob".into(),
                operator_name: Some("小博".into()),
                message_id: "om_card_stop".into(),
                place: ChatPlace { id: "oc_team_grp".into(), kind: ChatKind::Group, name: None },
                token: tok_cancel.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(resp["toast"]["type"], "info");
        assert!(resp["toast"]["content"].as_str().unwrap().contains("已停止"));
        assert_eq!(resp["card"]["type"], "raw");
        assert_eq!(resp["card"]["data"]["schema"], "2.0");
        assert_eq!(resp["card"]["data"]["header"]["template"], "grey");
        assert!(resp["card"]["data"]["header"]["title"]["content"].as_str().unwrap().starts_with("任务已取消"));
        assert_eq!(resp["card"]["data"]["body"]["elements"].as_array().unwrap().len(), 1, "停止后按钮应全部移除");

        let late = report_result(
            State(hub.clone()), bob_h.clone(), Path(did.clone()),
            Json(DispatchResultReq {
                status: "analysis_ready".into(), task_id: Some("task_bob_stop_1".into()),
                task_title: None, project_name: None, branch: None, agent: None,
                summary: "迟到分析".into(),
            }),
        ).await.unwrap();
        assert_eq!(late["ignored"], "cancelled");

        let disp_status: String = hub
            .db()
            .query_row("SELECT status FROM feishu_dispatches WHERE id=?1", [&did], |r| r.get(0))
            .unwrap();
        assert_eq!(disp_status, "cancelled");

        // 桌面端 pending_dispatches 收到 cancel 动作且携带 task_id
        let pend_after = pending_dispatches(State(hub.clone()), bob_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
        let acts = pend_after["decided_actions"].as_array().unwrap();
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0]["dispatch_id"], did);
        assert_eq!(acts[0]["task_id"], "task_bob_stop_1");
        assert_eq!(acts[0]["decision"], "cancel");

        // 胶囊池状态同步变为 cancelled，待认领池不再展示该条目
        let cap_status: String = hub
            .db()
            .query_row("SELECT status FROM capsules WHERE id=?1", [&cap_id], |r| r.get(0))
            .unwrap();
        assert_eq!(cap_status, "cancelled");

        let pool_after = crate::list_capsules(
            State(hub.clone()),
            admin_h.clone(),
            axum::extract::Query(crate::BoxQuery { b: Some("pool".into()), project_id: Some(pid.clone()), ..Default::default() }),
        )
        .await
        .unwrap();
        assert!(pool_after["capsules"].as_array().unwrap().is_empty());

        // 验证 SSE 收到了 capsules.updated 信号
        let mut saw_capsule_signal = false;
        while let Ok(sig) = sse_rx.try_recv() {
            if let crate::stream::BroadcastSignal::ProjectSignal { topic, .. } = sig
                && topic == "capsules.updated"
            {
                saw_capsule_signal = true;
            }
        }
        assert!(saw_capsule_signal, "停止卡片后应广播 capsules.updated 信号");

        // 4. 重复点击与失效令牌均返回可见提示（禁止静默）
        let dup = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_stop_dup".into(),
                operator_open_id: "ou_bob".into(),
                operator_name: Some("小博".into()),
                message_id: "om_card_stop".into(),
                place: ChatPlace { id: "oc_team_grp".into(), kind: ChatKind::Group, name: None },
                token: tok_cancel,
            },
        )
        .await
        .unwrap();
        assert_eq!(dup["toast"]["type"], "info");

        let missing = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_missing".into(),
                operator_open_id: "ou_bob".into(),
                operator_name: Some("小博".into()),
                message_id: "om_card_stop".into(),
                place: ChatPlace { id: "oc_team_grp".into(), kind: ChatKind::Group, name: None },
                token: "hcan_nonexistent".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(missing["toast"]["type"], "warning");
        assert!(missing["toast"]["content"].as_str().unwrap().contains("过期"));
    }

    #[test]
    fn parses_member_bind_commands() {
        assert_eq!(parse_member_bind_command("绑定 123456"), Some("123456".into()));
        assert_eq!(parse_member_bind_command("绑定123456"), Some("123456".into()));
        assert_eq!(parse_member_bind_command("绑定：009876"), Some("009876".into()));
        assert_eq!(parse_member_bind_command("PAIR 654321"), Some("654321".into()));
        assert_eq!(parse_member_bind_command("/bind 112233"), Some("112233".into()));
        assert_eq!(parse_member_bind_command("绑定 12345"), None);
        assert_eq!(parse_member_bind_command("绑定 abcdef"), None);
        assert_eq!(parse_member_bind_command("帮我看看登录报错"), None);
    }

    #[tokio::test]
    async fn member_self_bind_via_bot_pair_code_enables_dispatch_and_unbind_revokes() {
        use axum::{Router, routing::post};
        let cards = Arc::new(Mutex::new(Vec::<String>::new()));
        let cards_c = cards.clone();
        let mock_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code":0,"tenant_access_token":"t_tok","expire":7200})) }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reactions",
                post(|| async { Json(json!({"code":0,"data":{"reaction_id":"rx_1"}})) }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reply",
                post(move |Json(body): Json<Value>| {
                    let c = cards_c.clone();
                    async move {
                        c.lock().unwrap().push(body["content"].as_str().unwrap_or("").to_string());
                        Json(json!({"code":0,"data":{"message_id":"om_card"}}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock_app).await.unwrap() });

        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let (admin_h, member_h, other_h) = {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('u_admin','admin','管理员','hash','admin',0,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('u_member','li','小李','hash','member',0,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('u_other','wang','小王','hash','member',0,NULL)", []).unwrap();
            let mk = |tok: String| {
                let mut h = HeaderMap::new();
                h.insert("authorization", format!("Bearer {tok}").parse().unwrap());
                h
            };
            (
                mk(hub.issue_token(&db, "u_admin", None).unwrap()),
                mk(hub.issue_token(&db, "u_member", None).unwrap()),
                mk(hub.issue_token(&db, "u_other", None).unwrap()),
            )
        };

        // 管理员先配置团队飞书应用（不自动绑定普通成员）
        let _ = crate::feishu::save_config(
            State(hub.clone()),
            admin_h,
            Json(crate::feishu::SaveHubFeishuConfigReq {
                app_id: Some("cli_team_pair".into()),
                app_secret: Some("sec_team_pair".into()),
                verification_token: None,
                encrypt_key: None,
                clear_app_secret: false,
                clear_verification_token: false,
                clear_encrypt_key: false,
                ws_enabled: Some(true),
                brand: Some("feishu".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();

        let api = FeishuBotApi::with_base("cli_team_pair", "sec_team_pair", Brand::Feishu, format!("http://{addr}"));
        let mut sse_rx = hub.stream.subscribe();

        // 1. 普通成员未绑定时 @团队机器人 派活 -> 提示未绑定，不创建派活
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_unbound_1".into(),
                message_id: "om_unbound_1".into(),
                parent_id: None,
                place: ChatPlace { id: "oc_dm_li".into(), kind: ChatKind::Dm, name: None },
                sender_open_id: "ou_li_001".into(),
                sender_name: Some("李飞书".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "排查登录超时".into(),
                mentions_bot: true,
                reply_to_bot: false,
                other_mentions: vec![],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        assert!(cards.lock().unwrap().last().unwrap().contains("尚未绑定团队飞书账号"));
        let pending_before = pending_dispatches(State(hub.clone()), member_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
        assert!(pending_before["dispatches"].as_array().unwrap().is_empty());

        // 2. 普通成员在界面获取 6 位绑定口令，GET /api/feishu/oauth/binding 可见 pending_pair
        let started = crate::feishu::pair_start(State(hub.clone()), member_h.clone()).await.unwrap();
        let code = started["code"].as_str().unwrap().to_string();
        assert_eq!(code.len(), 6);
        let st_before = crate::feishu::get_binding(State(hub.clone()), member_h.clone()).await.unwrap();
        assert!(st_before["binding"].is_null());
        assert_eq!(st_before["pending_pair"]["code"], code);

        // 3. 在群里发绑定口令被拒绝，要求单聊（文案统一使用「绑定口令」）
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_pair_grp".into(),
                message_id: "om_pair_grp".into(),
                parent_id: None,
                place: ChatPlace { id: "oc_grp".into(), kind: ChatKind::Group, name: None },
                sender_open_id: "ou_li_001".into(),
                sender_name: Some("李飞书".into()),
                sender_type: "user".into(),
                from_self: false,
                text: format!("绑定 {code}"),
                mentions_bot: true,
                reply_to_bot: false,
                other_mentions: vec![],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        {
            let last = cards.lock().unwrap().last().unwrap().clone();
            assert!(last.contains("单聊"));
            assert!(last.contains("绑定口令"));
            assert!(!last.contains("绑定码"));
        }

        // 3b. 单聊发送无效口令，回复卡片统一使用「绑定口令」且不残留旧词
        let invalid_code = if code == "000000" { "999999" } else { "000000" };
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_pair_bad".into(),
                message_id: "om_pair_bad".into(),
                parent_id: None,
                place: ChatPlace { id: "oc_dm_li".into(), kind: ChatKind::Dm, name: None },
                sender_open_id: "ou_li_001".into(),
                sender_name: Some("李飞书".into()),
                sender_type: "user".into(),
                from_self: false,
                text: format!("绑定 {invalid_code}"),
                mentions_bot: false,
                reply_to_bot: false,
                other_mentions: vec![],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        {
            let last = cards.lock().unwrap().last().unwrap().clone();
            assert!(last.contains("绑定口令无效或已过期"));
            assert!(!last.contains("绑定码"));
            assert!(!last.contains("飞书绑定"));
        }

        // 4. 在单聊发送「绑定 <code>」完成绑定
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_pair_dm".into(),
                message_id: "om_pair_dm".into(),
                parent_id: None,
                place: ChatPlace { id: "oc_dm_li".into(), kind: ChatKind::Dm, name: None },
                sender_open_id: "ou_li_001".into(),
                sender_name: Some("李飞书".into()),
                sender_type: "user".into(),
                from_self: false,
                text: format!("绑定 {code}"),
                mentions_bot: false,
                reply_to_bot: false,
                other_mentions: vec![],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        assert!(cards.lock().unwrap().last().unwrap().contains("团队飞书身份绑定成功"));

        let st_bound = crate::feishu::get_binding(State(hub.clone()), member_h.clone()).await.unwrap();
        assert_eq!(st_bound["binding"]["open_id"], "ou_li_001");
        assert_eq!(st_bound["binding"]["feishu_name"], "李飞书");
        assert!(st_bound["pending_pair"].is_null());

        // 验证广播了 contacts.updated
        let mut saw_contacts_sig = false;
        while let Ok(sig) = sse_rx.try_recv() {
            if let crate::stream::BroadcastSignal::ProjectSignal { topic, .. } = sig
                && topic == "contacts.updated"
            {
                saw_contacts_sig = true;
            }
        }
        assert!(saw_contacts_sig);

        // 5. 另一成员获取绑定口令，但同一飞书账号重复绑定被拒绝
        let other_code = crate::feishu::pair_start(State(hub.clone()), other_h.clone()).await.unwrap()["code"]
            .as_str()
            .unwrap()
            .to_string();
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_pair_dup".into(),
                message_id: "om_pair_dup".into(),
                parent_id: None,
                place: ChatPlace { id: "oc_dm_li".into(), kind: ChatKind::Dm, name: None },
                sender_open_id: "ou_li_001".into(),
                sender_name: Some("李飞书".into()),
                sender_type: "user".into(),
                from_self: false,
                text: format!("绑定 {other_code}"),
                mentions_bot: false,
                reply_to_bot: false,
                other_mentions: vec![],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        assert!(cards.lock().unwrap().last().unwrap().contains("已绑定其他团队成员"));

        // 6. 绑定后普通成员单聊派活成功入队到本人桌面端
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_disp_ok".into(),
                message_id: "om_disp_ok".into(),
                parent_id: None,
                place: ChatPlace { id: "oc_dm_li".into(), kind: ChatKind::Dm, name: None },
                sender_open_id: "ou_li_001".into(),
                sender_name: Some("李飞书".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "排查登录超时".into(),
                mentions_bot: false,
                reply_to_bot: false,
                other_mentions: vec![],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        let pending_after = pending_dispatches(State(hub.clone()), member_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
        let ds = pending_after["dispatches"].as_array().unwrap();
        assert_eq!(ds.len(), 1);
        assert_eq!(ds[0]["prompt"], "排查登录超时");

        // 7. 成员自助解绑后，再次派活恢复提示未绑定
        let _ = crate::feishu::delete_binding(State(hub.clone()), member_h.clone()).await.unwrap();
        let st_after = crate::feishu::get_binding(State(hub.clone()), member_h).await.unwrap();
        assert!(st_after["binding"].is_null());

        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_after_unbind".into(),
                message_id: "om_after_unbind".into(),
                parent_id: None,
                place: ChatPlace { id: "oc_dm_li".into(), kind: ChatKind::Dm, name: None },
                sender_open_id: "ou_li_001".into(),
                sender_name: Some("李飞书".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "再来一单".into(),
                mentions_bot: false,
                reply_to_bot: false,
                other_mentions: vec![],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        assert!(cards.lock().unwrap().last().unwrap().contains("尚未绑定团队飞书账号"));

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn f1_group_at_bot_only_defaults_to_pool_and_bitable_without_dispatch_and_enforces_quote_auth() {
        use axum::{Router, routing::{get, post}};

        let created_records = Arc::new(Mutex::new(Vec::<Value>::new()));
        let sent_cards = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let seq_counter = Arc::new(std::sync::atomic::AtomicUsize::new(1));

        let cr = created_records.clone();
        let sc = sent_cards.clone();
        let seq_c = seq_counter.clone();
        let mock_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code":0,"tenant_access_token":"tok_f1","expire":7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"field_name": "标题", "type": 1},
                                {"field_name": "描述", "type": 1},
                                {"field_name": "状态", "type": 3},
                                {"field_name": "负责人", "type": 11},
                                {"field_name": "提出人", "type": 11}
                            ]
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
                post(move |Json(body): Json<Value>| {
                    let cr = cr.clone();
                    let seq_c = seq_c.clone();
                    async move {
                        let n = seq_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        cr.lock().unwrap().push(body);
                        Json(json!({"code": 0, "data": {"record": {"record_id": format!("rec_f1_{n}")}}}))
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reactions",
                post(|| async { Json(json!({"code":0,"data":{"reaction_id":"rx_f1"}})) }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reply",
                post(move |Json(body): Json<Value>| {
                    let sc = sc.clone();
                    async move {
                        let mut guard = sc.lock().unwrap();
                        let mid = format!("om_f1_card_{}", guard.len() + 1);
                        guard.push((mid.clone(), body));
                        Json(json!({"code":0,"data":{"message_id": mid}}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock_app).await.unwrap() });

        let (hub, admin_h, bob_h) = make_hub_with_members();
        let api = FeishuBotApi::with_base("cli_f1", "sec_f1", Brand::Feishu, format!("http://{addr}"));
        let now = now_ms();
        {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('u_outsider','out','局外人','h','member',0,NULL)", []).unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at) VALUES ('u_outsider','ou_outsider','局外人',1,1)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('p_pay','pay','支付网关','private','u_admin',1,1)",
                [],
            )
            .unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('p_pay','u_admin','maintainer',1)", []).unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('p_pay','u_bob','developer',1)", []).unwrap();
            db.execute(
                "INSERT INTO hub_feishu_bindings
                 (id, project_id, doc_url, doc_type, doc_token, table_id, kind, title, writeback_enabled, poll_enabled, created_by, created_at, updated_at)
                 VALUES ('b_pay','p_pay','https://acme.feishu.cn/base/AppPay?table=tblPay','bitable','AppPay','tblPay','buglist','支付缺陷表',1,1,'u_admin',?1,?1)",
                [now],
            )
            .unwrap();
        }

        // AC-1: 群聊只 @机器人（不写“提单”字样），已绑定研发(admin)与未绑定产品(pm)均入池写多维表且不启动任何本机 Agent
        for (ev, mid, oid, name, text) in [
            ("ev_ac1_dev", "om_ac1_dev", "ou_admin", "管理员", "#pay 结算页白屏"),
            ("ev_ac1_pm", "om_ac1_pm", "ou_pm_unbound", "产品小美", "#pay 优惠券金额未扣减"),
        ] {
            handle_hub_message(
                &hub,
                &api,
                InboundMessage {
                    event_id: ev.into(),
                    message_id: mid.into(),
                    parent_id: None,
                    place: ChatPlace { id: "oc_pay_grp".into(), kind: ChatKind::Group, name: Some("支付群".into()) },
                    sender_open_id: oid.into(),
                    sender_name: Some(name.into()),
                    sender_type: "user".into(),
                    from_self: false,
                    text: text.into(),
                    mentions_bot: true,
                    reply_to_bot: false,
                    other_mentions: vec![],
                    segments: Vec::new(),
                    create_time_ms: now_ms(),
                },
            )
            .await;
        }

        assert_eq!(created_records.lock().unwrap().len(), 2);
        {
            let recs = created_records.lock().unwrap();
            assert_eq!(recs[0]["fields"]["标题"], "结算页白屏");
            assert_eq!(recs[0]["fields"]["提出人"][0]["id"], "ou_admin");
            assert!(recs[0]["fields"].get("负责人").is_none());
            assert_eq!(recs[1]["fields"]["标题"], "优惠券金额未扣减");
            assert_eq!(recs[1]["fields"]["提出人"][0]["id"], "ou_pm_unbound");
            assert!(recs[1]["fields"].get("负责人").is_none());
        }
        let disp_count: i64 = hub
            .db()
            .query_row("SELECT COUNT(*) FROM feishu_dispatches", [], |r| r.get(0))
            .unwrap();
        assert_eq!(disp_count, 0, "群只 @机器人 绝不得自动创建 feishu_dispatches");

        let pool_list = crate::list_capsules(
            State(hub.clone()),
            admin_h.clone(),
            axum::extract::Query(crate::BoxQuery { b: Some("pool".into()), project_id: Some("p_pay".into()), ..Default::default() }),
        )
        .await
        .unwrap();
        assert_eq!(pool_list["capsules"].as_array().unwrap().len(), 2);

        // AC-2 (F1): 群聊 @机器人 @未绑定同事 -> 写入多维表（负责人=未绑定同事）并生成定向卡，绝不回落发消息人自己！
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_ac2_unbound".into(),
                message_id: "om_ac2_unbound".into(),
                parent_id: None,
                place: ChatPlace { id: "oc_pay_grp".into(), kind: ChatKind::Group, name: Some("支付群".into()) },
                sender_open_id: "ou_admin".into(),
                sender_name: Some("管理员".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "#pay 导出订单报 502".into(),
                mentions_bot: true,
                reply_to_bot: false,
                other_mentions: vec![MentionInfo {
                    key: "@_u2".into(),
                    open_id: "ou_newbie".into(),
                    name: "新同事".into(),
                }],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        let disp_count_after_directed: i64 = hub
            .db()
            .query_row("SELECT COUNT(*) FROM feishu_dispatches", [], |r| r.get(0))
            .unwrap();
        assert_eq!(disp_count_after_directed, 0, "@未绑定同事 绝不可回落发给发送人自己");

        // 群聊 @机器人 @无私有项目权限成员 -> 拦截，不写多维表不派活
        let before_recs = created_records.lock().unwrap().len();
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_ac2_unauth".into(),
                message_id: "om_ac2_unauth".into(),
                parent_id: None,
                place: ChatPlace { id: "oc_pay_grp".into(), kind: ChatKind::Group, name: Some("支付群".into()) },
                sender_open_id: "ou_admin".into(),
                sender_name: Some("管理员".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "#pay 查下对账".into(),
                mentions_bot: true,
                reply_to_bot: false,
                other_mentions: vec![MentionInfo {
                    key: "@_u3".into(),
                    open_id: "ou_outsider".into(),
                    name: "局外人".into(),
                }],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        assert_eq!(created_records.lock().unwrap().len(), before_recs);

        // AC-4: 引用回复提单卡身份白名单校验
        let pm_card_mid: String = hub
            .db()
            .query_row(
                "SELECT card_message_id FROM feishu_capsule_cards WHERE reporter_open_id='ou_pm_unbound' LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();

        // 路人引用提单卡 -> 拦截，不写补充、不派活
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_q_stranger".into(),
                message_id: "om_q_stranger".into(),
                parent_id: Some(pm_card_mid.clone()),
                place: ChatPlace { id: "oc_pay_grp".into(), kind: ChatKind::Group, name: Some("支付群".into()) },
                sender_open_id: "ou_random_stranger".into(),
                sender_name: Some("无关路人".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "我随便插一句".into(),
                mentions_bot: false,
                reply_to_bot: true,
                other_mentions: vec![],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        let pm_cap_id: String = hub
            .db()
            .query_row(
                "SELECT capsule_id FROM feishu_capsule_cards WHERE card_message_id=?1",
                [&pm_card_mid],
                |r| r.get(0),
            )
            .unwrap();
        let body_before: String = hub
            .db()
            .query_row("SELECT body FROM capsules WHERE id=?1", [&pm_cap_id], |r| r.get(0))
            .unwrap();
        assert!(!body_before.contains("我随便插一句"));

        // 未绑定原提单人引用提单卡 -> 放行并记录补充说明与真实署名，不启动 Agent
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_q_pm".into(),
                message_id: "om_q_pm".into(),
                parent_id: Some(pm_card_mid.clone()),
                place: ChatPlace { id: "oc_pay_grp".into(), kind: ChatKind::Group, name: Some("支付群".into()) },
                sender_open_id: "ou_pm_unbound".into(),
                sender_name: Some("产品小美".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "补充复现路径：满100减20券勾选后刷新消失".into(),
                mentions_bot: false,
                reply_to_bot: true,
                other_mentions: vec![],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        let body_after: String = hub
            .db()
            .query_row("SELECT body FROM capsules WHERE id=?1", [&pm_cap_id], |r| r.get(0))
            .unwrap();
        assert!(body_after.contains("满100减20券勾选后刷新消失"));
        let actor_name_saved: String = hub
            .db()
            .query_row(
                "SELECT actor_name FROM capsule_events WHERE capsule_id=?1 AND kind='comment' ORDER BY created_at DESC LIMIT 1",
                [&pm_cap_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(actor_name_saved, "产品小美（飞书）");

        // AC-4: 分析卡引用回复防越权升级 execute
        hub.db()
            .execute(
                "INSERT INTO feishu_dispatches
                 (id, target_user_id, sender_open_id, sender_name, reporter_open_id, chat_id, chat_type,
                  message_id, reply_card_id, project_id, mode, prompt, capsule_id, status, task_id, created_at, updated_at)
                 VALUES ('disp_s5','u_bob','ou_bob','小博','ou_pm_unbound','oc_pay_grp','group',
                         'om_src_s5','om_card_s5','p_pay','analysis','排查优惠券',?1,'awaiting_confirm','task_s5',?2,?2)",
                params![pm_cap_id, now],
            )
            .unwrap();

        // 无关群友引用分析卡喊“开始执行 / /fix” -> 彻底拦截
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_s5_stranger".into(),
                message_id: "om_s5_stranger".into(),
                parent_id: Some("om_card_s5".into()),
                place: ChatPlace { id: "oc_pay_grp".into(), kind: ChatKind::Group, name: Some("支付群".into()) },
                sender_open_id: "ou_random_stranger".into(),
                sender_name: Some("路人甲".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "/fix 动手吧".into(),
                mentions_bot: false,
                reply_to_bot: true,
                other_mentions: vec![],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        let pend0 = pending_dispatches(State(hub.clone()), bob_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
        assert!(pend0["dispatches"].as_array().unwrap().is_empty());

        // 未绑定原提单人引用分析卡喊“开始执行 / /fix” -> 允许补充复核，但强制锁定 mode='analysis' 绝不升 execute！
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_s5_pm".into(),
                message_id: "om_s5_pm".into(),
                parent_id: Some("om_card_s5".into()),
                place: ChatPlace { id: "oc_pay_grp".into(), kind: ChatKind::Group, name: Some("支付群".into()) },
                sender_open_id: "ou_pm_unbound".into(),
                sender_name: Some("产品小美".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "/fix 开始执行，帮我改了".into(),
                mentions_bot: false,
                reply_to_bot: true,
                other_mentions: vec![],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        let pend1 = pending_dispatches(State(hub.clone()), bob_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
        let ds1 = pend1["dispatches"].as_array().unwrap();
        assert_eq!(ds1.len(), 1);
        assert_eq!(ds1[0]["mode"], "analysis", "非执行人引用分析卡严禁升级 execute");

        // 执行人本人小博引用分析卡回复“开始执行” -> 允许升级 mode='execute'
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_s5_bob".into(),
                message_id: "om_s5_bob".into(),
                parent_id: Some("om_card_s5".into()),
                place: ChatPlace { id: "oc_pay_grp".into(), kind: ChatKind::Group, name: Some("支付群".into()) },
                sender_open_id: "ou_bob".into(),
                sender_name: Some("小博".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "开始执行".into(),
                mentions_bot: false,
                reply_to_bot: true,
                other_mentions: vec![],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        let pend2 = pending_dispatches(State(hub.clone()), bob_h, axum::extract::Query(Default::default())).await.unwrap();
        let ds2 = pend2["dispatches"].as_array().unwrap();
        assert!(ds2.iter().any(|d| d["mode"] == "execute"));

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn f2_card_button_loop_lock_cas_race_and_unbound_reporter_stop_cancel() {
        use axum::{Router, routing::{get, post}};

        let seq_counter = Arc::new(std::sync::atomic::AtomicUsize::new(1));
        let seq_c = seq_counter.clone();
        let mock_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code":0,"tenant_access_token":"tok_f2","expire":7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"field_name": "标题", "type": 1},
                                {"field_name": "描述", "type": 1},
                                {"field_name": "状态", "type": 3},
                                {"field_name": "负责人", "type": 11},
                                {"field_name": "提出人", "type": 11}
                            ]
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
                post(move || {
                    let seq_c = seq_c.clone();
                    async move {
                        let n = seq_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        Json(json!({"code": 0, "data": {"record": {"record_id": format!("rec_f2_{n}")}}}))
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reactions",
                post(|| async { Json(json!({"code":0,"data":{"reaction_id":"rx_f2"}})) }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reply",
                post(|| async { Json(json!({"code":0,"data":{"message_id":"om_f2_card"}})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock_app).await.unwrap() });

        let (hub, admin_h, bob_h) = make_hub_with_members();
        let api = FeishuBotApi::with_base("cli_f2", "sec_f2", Brand::Feishu, format!("http://{addr}"));
        let now = now_ms();
        {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('u_alice','alice','爱丽丝','h','member',0,NULL)", []).unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at) VALUES ('u_alice','ou_alice','爱丽丝',1,1)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('p_pay','pay','支付网关','team','u_admin',1,1)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO hub_feishu_bindings
                 (id, project_id, doc_url, doc_type, doc_token, table_id, kind, title, writeback_enabled, poll_enabled, created_by, created_at, updated_at)
                 VALUES ('b_pay','p_pay','https://acme.feishu.cn/base/AppPay?table=tblPay','bitable','AppPay','tblPay','buglist','支付缺陷表',1,1,'u_admin',?1,?1)",
                [now],
            )
            .unwrap();
        }
        let place = ChatPlace { id: "oc_f2_grp".into(), kind: ChatKind::Group, name: Some("支付群".into()) };

        // 1. AC-2: PM(未绑定) 发 `@机器人 @小博 #pay 导出报错` -> S2 定向待接手卡
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_f2_dir".into(),
                message_id: "om_f2_dir".into(),
                parent_id: None,
                place: place.clone(),
                sender_open_id: "ou_pm".into(),
                sender_name: Some("产品小美".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "#pay 导出报错".into(),
                mentions_bot: true,
                reply_to_bot: false,
                other_mentions: vec![MentionInfo { key: "@_u2".into(), open_id: "ou_bob".into(), name: "小博".into() }],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;

        let (cap_id, tok_accept_analyze): (String, String) = hub
            .db()
            .query_row(
                "SELECT capsule_id, token FROM feishu_capsule_card_tokens WHERE action_kind='accept_analyze' LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();

        // 同群其他已绑研发(爱丽丝)误点 [接手并分析] -> warning Toast 且原卡不变
        let wrong_accept = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_wrong_accept".into(),
                operator_open_id: "ou_alice".into(),
                operator_name: Some("爱丽丝".into()),
                message_id: "om_f2_card".into(),
                place: place.clone(),
                token: tok_accept_analyze.clone(),
            },
        )
        .await
        .unwrap();
        assert_eq!(wrong_accept["toast"]["type"], "warning");
        assert!(wrong_accept.get("card").is_none());

        // 仅小博本人点击 [接手并分析] -> 成功转为 accepted + 创建分析 dispatch(继承 reporter_open_id=ou_pm) + 原位刷 S4 卡
        let bob_accept = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_bob_accept".into(),
                operator_open_id: "ou_bob".into(),
                operator_name: Some("小博".into()),
                message_id: "om_f2_card".into(),
                place: place.clone(),
                token: tok_accept_analyze,
            },
        )
        .await
        .unwrap();
        assert_eq!(bob_accept["toast"]["type"], "success");
        assert_eq!(bob_accept["card"]["data"]["header"]["template"], "blue");

        let pend = pending_dispatches(State(hub.clone()), bob_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
        let did = pend["dispatches"][0]["id"].as_str().unwrap().to_string();
        let _ = claim_dispatch(
            State(hub.clone()),
            bob_h.clone(),
            Path(did.clone()),
            Json(ClaimDispatchReq {
                device: Some("mac-bob".into()),
                task_id: Some("task_f2_1".into()),
                task_title: Some("导出报错".into()),
                project_name: Some("支付网关".into()),
                capsule_id: Some(cap_id.clone()),
                heartbeat: false,
            }),
        )
        .await
        .unwrap();
        let _ = report_result(
            State(hub.clone()),
            bob_h.clone(),
            Path(did.clone()),
            Json(DispatchResultReq {
                status: "analysis_ready".into(),
                task_id: Some("task_f2_1".into()),
                task_title: Some("导出报错".into()),
                project_name: Some("支付网关".into()),
                branch: Some("main".into()),
                agent: Some("codex".into()),
                summary: "已定位导出超时根因".into(),
            }),
        )
        .await
        .unwrap();

        let (tok_exec, tok_cancel): (String, String) = hub
            .db()
            .query_row(
                "SELECT token_execute, token_cancel FROM feishu_dispatch_actions WHERE dispatch_id=?1",
                [&did],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();

        // AC-3: 未绑定原提单人 ou_pm 点击 [开始执行] -> 严格拦截！
        let pm_exec_deny = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_pm_exec".into(),
                operator_open_id: "ou_pm".into(),
                operator_name: Some("产品小美".into()),
                message_id: "om_f2_card".into(),
                place: place.clone(),
                token: tok_exec,
            },
        )
        .await
        .unwrap();
        assert_eq!(pm_exec_deny["toast"]["type"], "warning");
        assert!(pm_exec_deny["toast"]["content"].as_str().unwrap().contains("执行成员本人"));

        // AC-3: 未绑定原提单人 ou_pm 点击 S5 [停止 / 取消] -> 免绑成功停止、灰化卡片、事件历史显示「产品小美（飞书）」而非“已注销成员”！
        let pm_stop = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_pm_stop".into(),
                operator_open_id: "ou_pm".into(),
                operator_name: None,
                message_id: "om_f2_card".into(),
                place: place.clone(),
                token: tok_cancel,
            },
        )
        .await
        .unwrap();
        assert_eq!(pm_stop["toast"]["type"], "info");
        assert_eq!(pm_stop["card"]["data"]["header"]["template"], "grey");

        let detail = crate::get_capsule(
            State(hub.clone()),
            bob_h.clone(),
            Path(cap_id.clone()),
            axum::extract::Query(crate::CapsuleDetailQuery::default()),
        )
        .await
        .unwrap();
        let events = detail["events"].as_array().unwrap();
        assert!(
            events.iter().any(|e| e["user_name"] == "产品小美（飞书）"),
            "未绑定提单人取消留痕必须显示真实姓名而非已注销成员: {events:?}"
        );
        assert!(
            events.iter().all(|e| e["user_name"] != "已注销成员"),
            "不得渲染为已注销成员: {events:?}"
        );

        // 2. AC-2: @未绑定同事 定向卡 -> 该未绑定同事本人可免绑点 [退回待认领池]，随后两人并发抢单严格 1 胜 + 另 1 获刷新卡面
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_f2_unb".into(),
                message_id: "om_f2_unb".into(),
                parent_id: None,
                place: place.clone(),
                sender_open_id: "ou_pm".into(),
                sender_name: Some("产品小美".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "#pay 退款异常".into(),
                mentions_bot: true,
                reply_to_bot: false,
                other_mentions: vec![MentionInfo { key: "@_u2".into(), open_id: "ou_unbound_colleague".into(), name: "外包老王".into() }],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        let (cap2_id, tok_ret_pool): (String, String) = hub
            .db()
            .query_row(
                "SELECT fc.capsule_id, t.token
                 FROM feishu_capsule_cards fc
                 JOIN feishu_capsule_card_tokens t ON t.capsule_id=fc.capsule_id AND t.card_revision=fc.card_revision
                 WHERE fc.intended_assignee_open_id='ou_unbound_colleague' AND t.action_kind='return_pool' LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let ret_resp = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_unb_ret".into(),
                operator_open_id: "ou_unbound_colleague".into(),
                operator_name: None,
                message_id: "om_f2_card".into(),
                place: place.clone(),
                token: tok_ret_pool,
            },
        )
        .await
        .unwrap();
        assert_eq!(ret_resp["toast"]["content"], "已退回待认领池");

        // 退回池后签发了新 revision 的 claim_only 令牌：Bob 与 Alice 并发点击，1 人成功，另 1 人获 CAS 刷新提示与最新卡面
        let tok_claim: String = hub
            .db()
            .query_row(
                "SELECT t.token FROM feishu_capsule_cards fc
                 JOIN feishu_capsule_card_tokens t ON t.capsule_id=fc.capsule_id AND t.card_revision=fc.card_revision
                 WHERE fc.capsule_id=?1 AND t.action_kind='claim_only' AND t.consumed_at IS NULL",
                [&cap2_id],
                |r| r.get(0),
            )
            .unwrap();
        let (r1, r2) = tokio::join!(
            handle_hub_card_action(
                &hub,
                &api,
                InboundCardAction {
                    event_id: "ev_race_1".into(),
                    operator_open_id: "ou_bob".into(),
                    operator_name: Some("小博".into()),
                    message_id: "om_f2_card".into(),
                    place: place.clone(),
                    token: tok_claim.clone(),
                },
            ),
            handle_hub_card_action(
                &hub,
                &api,
                InboundCardAction {
                    event_id: "ev_race_2".into(),
                    operator_open_id: "ou_alice".into(),
                    operator_name: Some("爱丽丝".into()),
                    message_id: "om_f2_card".into(),
                    place: place.clone(),
                    token: tok_claim,
                },
            )
        );
        let r1 = r1.unwrap();
        let r2 = r2.unwrap();
        let wins = [&r1, &r2].iter().filter(|r| r["toast"]["type"] == "success").count();
        let stale = [&r1, &r2].iter().filter(|r| r["toast"]["type"] == "info" && r["card"]["type"] == "raw").count();
        assert_eq!(wins, 1, "并发抢单必须严格 1 人成功");
        assert_eq!(stale, 1, "败者必须获得友好 info 提示与最新刷新卡面");

        let _ = admin_h;
        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn f4_long_report_over_20kb_migrates_card_anchor_and_preserves_button_callback() {
        use axum::{Router, extract::Path as AxumPath, routing::{patch, post}};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let patched_cards: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let sent_cards: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let seq = Arc::new(AtomicUsize::new(0));

        let pc = patched_cards.clone();
        let sc = sent_cards.clone();
        let sq = seq.clone();
        let mock_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code":0,"tenant_access_token":"t_f4","expire":7200})) }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}",
                patch(move |AxumPath(mid): AxumPath<String>, Json(body): Json<Value>| {
                    let pc = pc.clone();
                    async move {
                        let content = body["content"].as_str().unwrap_or("").to_string();
                        pc.lock().unwrap().push((mid, content));
                        Json(json!({"code": 0, "data": {}}))
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reply",
                post({
                    let sc = sc.clone();
                    let sq = sq.clone();
                    move |Json(body): Json<Value>| {
                        let sc = sc.clone();
                        let sq = sq.clone();
                        async move {
                            let idx = sq.fetch_add(1, Ordering::SeqCst) + 1;
                            let new_mid = format!("om_chunk_{idx}");
                            let content = body["content"].as_str().unwrap_or("").to_string();
                            sc.lock().unwrap().push((new_mid.clone(), content));
                            Json(json!({"code": 0, "data": {"message_id": new_mid}}))
                        }
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages",
                post(move |Json(body): Json<Value>| {
                    let sc = sc.clone();
                    let sq = sq.clone();
                    async move {
                        let idx = sq.fetch_add(1, Ordering::SeqCst) + 1;
                        let new_mid = format!("om_chunk_{idx}");
                        let content = body["content"].as_str().unwrap_or("").to_string();
                        sc.lock().unwrap().push((new_mid.clone(), content));
                        Json(json!({"code": 0, "data": {"message_id": new_mid}}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock_app).await.unwrap() });

        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let now = now_ms();
        let alice_h = {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('owner','owner','管理员','h','admin',1,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('alice','alice','爱丽丝','h','member',2,NULL)", []).unwrap();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at)
                 VALUES ('p_long','pay','支付网关','team','owner',1,1)",
                [],
            )
            .unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('p_long','alice','developer',1)", []).unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
                 VALUES ('alice','ou_alice','爱丽丝',?1,?1)",
                [now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,reporter_open_id,reporter_name,created_at,updated_at)
                 VALUES ('cap_long',88,'feishu-sync','alice','超长报告锚点迁移','', 'p_long','accepted','ou_pm_long','产品小美',?1,?1)",
                [now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_capsule_cards
                 (capsule_id,project_id,chat_id,chat_type,source_message_id,card_message_id,reporter_open_id,reporter_name,card_stage,card_revision,active_dispatch_id,updated_at)
                 VALUES ('cap_long','p_long','oc_long','group','om_src_long','om_old_card','ou_pm_long','产品小美','analyzing',2,'fd_long',?1)",
                [now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_dispatches
                 (id,target_user_id,sender_open_id,sender_name,reporter_open_id,chat_id,chat_type,message_id,reply_card_id,mode,prompt,status,capsule_id,created_at,updated_at)
                 VALUES ('fd_long','alice','ou_pm_long','产品小美','ou_pm_long','oc_long','group','om_src_long','om_old_card','analysis','排查超长日志','running','cap_long',?1,?1)",
                [now],
            )
            .unwrap();
            let tok = hub.issue_token(&db, "alice", None).unwrap();
            let mut h = HeaderMap::new();
            h.insert("authorization", format!("Bearer {tok}").parse().unwrap());
            h
        };

        let api = FeishuBotApi::with_base("cli_f4", "sec_f4", Brand::Feishu, format!("http://{addr}"));
        hub.bot.set_api_for_test(api.clone());

        // 生成 >24KB 的分析报告，触发 >20KB 分片与主控卡片锚点迁移
        let long_summary = (0..320)
            .map(|i| format!("### 排查段落 #{i}\n- 文件 `crates/pay/src/handler_{i}.rs` 存在并发重试导致连接池耗尽风险。\n"))
            .collect::<String>();
        assert!(long_summary.len() > 24_000);

        let _ = report_result(
            State(hub.clone()),
            alice_h,
            AxumPath("fd_long".into()),
            Json(DispatchResultReq {
                status: "analysis_ready".into(),
                task_id: Some("task_long_1".into()),
                task_title: Some("超长报告锚点迁移".into()),
                project_name: Some("支付网关".into()),
                branch: Some("feat/long".into()),
                agent: Some("codex".into()),
                summary: long_summary,
            }),
        )
        .await
        .unwrap();

        // 1. 旧卡 om_old_card 被原位更新为无按钮导航头
        {
            let patches = patched_cards.lock().unwrap();
            assert_eq!(patches.len(), 1);
            assert_eq!(patches[0].0, "om_old_card");
            assert!(patches[0].1.contains("分片回复在下方"), "旧卡应更新为分片导航头");
            assert!(!patches[0].1.contains("\"tag\":\"button\""), "旧卡不得残留交互按钮");
        }

        // 2. 分片已发送，且 feishu_capsule_cards / feishu_dispatches / feishu_dispatch_actions 均已迁移到新末片卡 ID
        let last_chunk_mid = {
            let sent = sent_cards.lock().unwrap();
            assert!(sent.len() >= 2, "超 20KB 报告应拆分为多张分片卡片，实际={}", sent.len());
            sent.last().unwrap().0.clone()
        };
        let (card_mid_in_db, disp_card_mid, act_card_mid, tok_cancel): (String, String, String, String) = {
            let db = hub.db();
            let cm: String = db
                .query_row("SELECT card_message_id FROM feishu_capsule_cards WHERE capsule_id='cap_long'", [], |r| r.get(0))
                .unwrap();
            let dm: String = db
                .query_row("SELECT reply_card_id FROM feishu_dispatches WHERE id='fd_long'", [], |r| r.get(0))
                .unwrap();
            let (am, tc): (String, String) = db
                .query_row("SELECT card_message_id, token_cancel FROM feishu_dispatch_actions WHERE dispatch_id='fd_long'", [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            (cm, dm, am, tc)
        };
        assert_eq!(card_mid_in_db, last_chunk_mid);
        assert_eq!(disp_card_mid, last_chunk_mid);
        assert_eq!(act_card_mid, last_chunk_mid);

        // 3. 未绑定原提单人点击新末片卡上的 [停止 / 取消] 按钮依然生效并灰化终态卡片
        let stop_resp = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_long_stop".into(),
                operator_open_id: "ou_pm_long".into(),
                operator_name: Some("产品小美".into()),
                message_id: last_chunk_mid,
                place: ChatPlace { id: "oc_long".into(), kind: ChatKind::Group, name: None },
                token: tok_cancel,
            },
        )
        .await
        .unwrap();
        assert_eq!(stop_resp["toast"]["type"], "info");
        assert_eq!(stop_resp["card"]["data"]["header"]["template"], "grey");

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn hub_feishu_reconnect_separates_stopped_failed_and_connecting_stages() {
        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let admin_hdr = {
            let db = hub.db();
            db.execute(
                "INSERT INTO users(id,username,display_name,password_hash,role,created_at) VALUES ('u_adm','admin','管理员','h','admin',1)",
                [],
            )
            .unwrap();
            let tok = hub.issue_token(&db, "u_adm", None).unwrap();
            let mut h = HeaderMap::new();
            h.insert("authorization", format!("Bearer {tok}").parse().unwrap());
            h
        };

        // 1. 未开启长连接 -> 状态为 disconnected（未启动），无 last_error，手动重连给出明确提示
        {
            let db = hub.db();
            db.execute(
                "INSERT OR REPLACE INTO feishu_config(id, app_id, ws_enabled, brand, updated_at) VALUES (1, 'cli_demo', 0, 'feishu', 1)",
                [],
            )
            .unwrap();
        }
        hub.sync_feishu_ws();
        let st_off = hub.bot.status();
        assert_eq!(st_off.state, BotConnectionState::Disconnected);
        assert!(st_off.last_error.is_none());
        let err_off = reconnect(State(hub.clone()), admin_hdr.clone()).await.unwrap_err();
        assert_eq!(err_off.0, StatusCode::BAD_REQUEST);
        assert!(err_off.1.contains("尚未启用"));

        // 2. 开启长连接但缺少 App Secret -> 状态为 failed（不是未启动！），带错误码与最近尝试时间
        {
            let db = hub.db();
            db.execute("UPDATE feishu_config SET ws_enabled = 1 WHERE id = 1", []).unwrap();
        }
        let Json(rec_missing) = reconnect(State(hub.clone()), admin_hdr.clone()).await.unwrap();
        assert_eq!(rec_missing["status"]["state"], json!("failed"));
        assert_eq!(rec_missing["status"]["last_error_code"], json!("SECRET_MISSING"));
        assert!(rec_missing["last_attempt_at"].as_i64().is_some());
        assert!(rec_missing["last_error"].as_str().unwrap().contains("App Secret"));

        // 3. 写入合法密文 App Secret 后点重连 -> 立即返回 connecting + stage=fetch_token + last_attempt_at（绝不返回未启动）
        {
            let enc = hub.cipher.encrypt(AAD_APP_SECRET, "sec_demo_value").unwrap();
            let db = hub.db();
            db.execute("UPDATE feishu_config SET app_secret_enc = ?1 WHERE id = 1", [&enc]).unwrap();
        }
        let Json(rec_ok) = reconnect(State(hub.clone()), admin_hdr.clone()).await.unwrap();
        assert_eq!(rec_ok["status"]["state"], json!("connecting"));
        assert_eq!(rec_ok["status"]["stage"], json!("fetch_token"));
        assert!(rec_ok["last_attempt_at"].as_i64().is_some());

        // 4. GET /api/feishu/bot/status 返回带 last_attempt_at 的状态快照
        let Json(st_resp) = status(State(hub.clone()), admin_hdr).await.unwrap();
        assert!(st_resp["last_attempt_at"].as_i64().is_some());
        assert_ne!(st_resp["status"]["state"], json!("disconnected"));

        hub.bot.shutdown();
    }

    #[tokio::test]
    async fn feishu_card_claimed_cancel_blocks_non_admin_maintainer_and_audits() {
        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let now = now_ms();
        {
            let db = hub.db();
            db.execute("INSERT INTO users(id,username,display_name,password_hash,role,created_at) VALUES ('u_adm','adm','管理员','h','admin',1)", []).unwrap();
            db.execute("INSERT INTO users(id,username,display_name,password_hash,role,created_at) VALUES ('u_clm','clm','认领人','h','member',1)", []).unwrap();
            db.execute("INSERT INTO users(id,username,display_name,password_hash,role,created_at) VALUES ('u_mnt','mnt','项目维护者','h','member',1)", []).unwrap();
            db.execute("INSERT INTO hub_projects(id,name,slug,visibility,created_by,created_at,updated_at) VALUES ('p_sec','安全项目','sec','team','u_adm',1,1)", []).unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('p_sec','u_mnt','maintainer',1)", []).unwrap();
            db.execute("INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at) VALUES ('u_adm','ou_adm','管理员',1,1)", []).unwrap();
            db.execute("INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at) VALUES ('u_clm','ou_clm','认领人',1,1)", []).unwrap();
            db.execute("INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at) VALUES ('u_mnt','ou_mnt','项目维护者',1,1)", []).unwrap();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,reporter_open_id,claimed_at,created_at,updated_at)
                 VALUES ('cap_sec','701','feishu-sync','u_clm','已认领卡片安全测试','','p_sec','accepted','feishu_bot','ou_rep',?1,?1,?1)",
                [now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_capsule_cards
                 (capsule_id,project_id,chat_id,chat_type,source_message_id,card_message_id,reporter_open_id,reporter_name,card_stage,card_revision,updated_at)
                 VALUES ('cap_sec','p_sec','oc_sec','group','om_src','om_card','ou_rep','提单人','claimed_idle',2,?1)",
                [now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_capsule_card_tokens(token,capsule_id,action_kind,card_revision,created_at)
                 VALUES ('hca_cancel_sec','cap_sec','cancel_intake',2,?1)",
                [now],
            )
            .unwrap();
        }

        let api = FeishuBotApi::with_base("cli_sec", "sec_sec", Brand::Feishu, "http://127.0.0.1:9");
        let place = ChatPlace { id: "oc_sec".into(), kind: ChatKind::Group, name: None };

        // 1. 普通项目维护者（非管理员/认领人/提单人）点击已认领卡片 [取消] -> 拒绝并写审计日志
        let deny = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_sec_deny".into(),
                operator_open_id: "ou_mnt".into(),
                operator_name: Some("项目维护者".into()),
                message_id: "om_card".into(),
                place: place.clone(),
                token: "hca_cancel_sec".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(deny["toast"]["type"], "warning");
        assert!(deny["toast"]["content"].as_str().unwrap().contains("仅认领人、提单人或管理员"));
        let denied_count: i64 = hub
            .db()
            .query_row(
                "SELECT COUNT(*) FROM audit_logs WHERE action='capsule.cancel_denied' AND target_id='cap_sec'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(denied_count, 1);

        // 2. 团队管理员点击 -> 成功取消并写 capsule.cancel 审计日志
        let ok = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_sec_ok".into(),
                operator_open_id: "ou_adm".into(),
                operator_name: Some("管理员".into()),
                message_id: "om_card".into(),
                place,
                token: "hca_cancel_sec".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(ok["toast"]["type"], "info");
        let ok_count: i64 = hub
            .db()
            .query_row(
                "SELECT COUNT(*) FROM audit_logs WHERE action='capsule.cancel' AND target_id='cap_sec'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ok_count, 1);
    }

    #[tokio::test]
    async fn e2e_feishu_capsule_pipeline_covers_html_dedup_attribution_analysis_done_and_cancel_consistency() {
        use axum::{Router, extract::Path as AxumPath, routing::{get, patch, post, put}};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let created_records = Arc::new(Mutex::new(Vec::<Value>::new()));
        let updated_records = Arc::new(Mutex::new(Vec::<Value>::new()));
        let sent_replies = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let patched_cards = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let rec_seq = Arc::new(AtomicUsize::new(0));
        let card_seq = Arc::new(AtomicUsize::new(0));
        let rejected_once = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let cr = created_records.clone();
        let ur = updated_records.clone();
        let sr = sent_replies.clone();
        let pc = patched_cards.clone();
        let rseq = rec_seq.clone();
        let cseq = card_seq.clone();
        let rej = rejected_once.clone();

        let mock_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "tok_e2e", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"field_name": "标题", "type": 1},
                                {"field_name": "描述", "type": 1},
                                {"field_name": "状态", "type": 3},
                                {"field_name": "负责人", "type": 11},
                                {"field_name": "提出人", "type": 1},
                                {"field_name": "处理说明", "type": 1}
                            ]
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
                post(move |Json(body): Json<Value>| {
                    let cr = cr.clone();
                    let rseq = rseq.clone();
                    let rej = rej.clone();
                    async move {
                        // 首次带「状态」单选字段时模拟受限单选 1254064 拒绝，验证自动去状态字段降级重试
                        if body["fields"].get("状态").is_some() && !rej.swap(true, Ordering::SeqCst) {
                            return Json(json!({"code": 1254064, "msg": "invalid single select option"}));
                        }
                        let idx = rseq.fetch_add(1, Ordering::SeqCst) + 1;
                        cr.lock().unwrap().push(body);
                        Json(json!({"code": 0, "data": {"record": {"record_id": format!("rec_e2e_{idx}")}}}))
                    }
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records/{rid}",
                put(move |AxumPath((_app, _tbl, rid)): AxumPath<(String, String, String)>, Json(body): Json<Value>| {
                    let ur = ur.clone();
                    async move {
                        ur.lock().unwrap().push(json!({"record_id": rid, "body": body}));
                        Json(json!({"code": 0, "data": {"record": {"record_id": rid}}}))
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reactions",
                post(|| async { Json(json!({"code": 0, "data": {"reaction_id": "rx_e2e"}})) }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reply",
                post(move |Json(body): Json<Value>| {
                    let sr = sr.clone();
                    let cseq = cseq.clone();
                    async move {
                        let idx = cseq.fetch_add(1, Ordering::SeqCst) + 1;
                        let mid = format!("om_e2e_card_{idx}");
                        let content = body["content"].as_str().unwrap_or("").to_string();
                        sr.lock().unwrap().push((mid.clone(), content));
                        Json(json!({"code": 0, "data": {"message_id": mid}}))
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}",
                patch(move |AxumPath(mid): AxumPath<String>, Json(body): Json<Value>| {
                    let pc = pc.clone();
                    async move {
                        let content = body["content"].as_str().unwrap_or("").to_string();
                        pc.lock().unwrap().push((mid, content));
                        Json(json!({"code": 0, "data": {}}))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock_app).await.unwrap() });

        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let now = now_ms();
        let (alice_h, _bob_h) = {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('owner','owner','管理员','h','admin',1,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('u_alice','alice','爱丽丝','h','member',2,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('u_bob','bob','小博','h','member',3,NULL)", []).unwrap();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at)
                 VALUES ('p_pay','pay','支付网关','team','owner',1,1)",
                [],
            )
            .unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('p_pay','u_alice','developer',1)", []).unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('p_pay','u_bob','developer',1)", []).unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
                 VALUES ('u_alice','ou_alice','爱丽丝',?1,?1),('u_bob','ou_bob','小博',?1,?1)",
                [now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO hub_feishu_bindings
                 (id,project_id,doc_url,doc_type,doc_token,table_id,kind,title,writeback_enabled,poll_enabled,created_by,created_at,updated_at)
                 VALUES ('b_pay','p_pay','https://acme.feishu.cn/base/AppPay?table=tblPay','bitable','AppPay','tblPay','buglist','支付缺陷表',1,1,'owner',?1,?1)",
                [now],
            )
            .unwrap();
            let ta = hub.issue_token(&db, "u_alice", None).unwrap();
            let tb = hub.issue_token(&db, "u_bob", None).unwrap();
            let mk = |tok: String| {
                let mut h = HeaderMap::new();
                h.insert("authorization", format!("Bearer {tok}").parse().unwrap());
                h
            };
            (mk(ta), mk(tb))
        };
        let api = FeishuBotApi::with_base("cli_e2e", "sec_e2e", Brand::Feishu, format!("http://{addr}"));
        hub.bot.set_api_for_test(api.clone());

        // ===== 第 1 段：未绑定飞书用户在群内 @机器人 提单（含原始 HTML + 裸 URL）+ 多维表受限单选降级重试 =====
        let dirty_msg = InboundMessage {
            event_id: "ev_e2e_1".into(),
            message_id: "om_e2e_1".into(),
            parent_id: None,
            place: ChatPlace { id: "oc_e2e".into(), kind: ChatKind::Group, name: Some("产品研发群".into()) },
            sender_open_id: "ou_pm_e2e".into(),
            sender_name: Some("产品小美".into()),
            sender_type: "user".into(),
            from_self: false,
            text: "#pay <p>https://acme.feishu.cn/docx/xyz123</p>\n登录按钮点击无响应".into(),
            mentions_bot: true,
            reply_to_bot: false,
            other_mentions: vec![],
            segments: Vec::new(),
            create_time_ms: now_ms(),
        };
        handle_hub_message(&hub, &api, dirty_msg.clone()).await;

        assert!(rejected_once.load(Ordering::SeqCst), "应触发过一次受限单选降级重试");
        {
            let recs = created_records.lock().unwrap();
            assert_eq!(recs.len(), 1);
            assert_eq!(recs[0]["fields"]["标题"], "登录按钮点击无响应", "写表标题必须剔除 HTML 与裸 URL");
            assert_eq!(recs[0]["fields"]["提出人"], "产品小美");
        }
        let replies_after_first = sent_replies.lock().unwrap().len();
        assert_eq!(replies_after_first, 1);

        // ===== 第 2 段：重复提单幂等（2a: 同 message_id 新 event_id 静默跳过；2b: 60s 内同内容新 message_id 轻提示不重复建单） =====
        let mut redeliver = dirty_msg.clone();
        redeliver.event_id = "ev_e2e_1_redeliver".into();
        handle_hub_message(&hub, &api, redeliver).await;
        assert_eq!(created_records.lock().unwrap().len(), 1, "同 message_id 重投不得重复建表");
        assert_eq!(sent_replies.lock().unwrap().len(), 1, "同 message_id 重投不得重发卡片");

        let mut quick_dup = dirty_msg.clone();
        quick_dup.event_id = "ev_e2e_dup_win".into();
        quick_dup.message_id = "om_e2e_dup_win".into();
        handle_hub_message(&hub, &api, quick_dup).await;
        assert_eq!(created_records.lock().unwrap().len(), 1, "60s 窗口内同内容重发不得重复建表");
        assert_eq!(sent_replies.lock().unwrap().len(), 2, "窗口去重应回复一条轻量去重提示");

        // 检查胶囊池归属与元数据
        let pool = crate::list_capsules(
            State(hub.clone()),
            alice_h.clone(),
            axum::extract::Query(crate::BoxQuery { b: Some("pool".into()), project_id: Some("p_pay".into()), ..Default::default() }),
        )
        .await
        .unwrap();
        let caps = pool["capsules"].as_array().unwrap();
        assert_eq!(caps.len(), 1);
        let cap1_id = caps[0]["id"].as_str().unwrap().to_string();
        assert_eq!(caps[0]["title"], "登录按钮点击无响应");
        assert_eq!(caps[0]["from_user"], "feishu-sync");
        assert_eq!(caps[0]["from_name"], "产品小美");
        assert_eq!(caps[0]["source_meta"]["reporter_unbound"], true);
        assert_eq!(caps[0]["source_meta"]["chat_name"], "产品研发群");

        // ===== 第 3 段：已绑定飞书成员提单应直接归属其 Hub 用户 ID =====
        let bound_msg = InboundMessage {
            event_id: "ev_e2e_bound".into(),
            message_id: "om_e2e_bound".into(),
            parent_id: None,
            place: ChatPlace { id: "oc_e2e".into(), kind: ChatKind::Group, name: Some("产品研发群".into()) },
            sender_open_id: "ou_bob".into(),
            sender_name: Some("小博".into()),
            sender_type: "user".into(),
            from_self: false,
            text: "#pay 支付重试队列偶发积压".into(),
            mentions_bot: true,
            reply_to_bot: false,
            other_mentions: vec![],
            segments: Vec::new(),
            create_time_ms: now_ms(),
        };
        handle_hub_message(&hub, &api, bound_msg).await;
        let (cap2_id, cap2_from): (String, String) = hub
            .db()
            .query_row("SELECT id, from_user FROM capsules WHERE title='支付重试队列偶发积压'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(cap2_from, "u_bob", "已绑定飞书提单人必须归属真实 Hub 用户");

        // ===== 第 4-7 段：卡片 [认领并分析] → 桌面拉单透传群名与原提单人 → bind-task → 分析回写 → [开始执行] → 完成回写四端一致 =====
        let (tok_claim1, card1_mid): (String, String) = hub
            .db()
            .query_row(
                "SELECT t.token, c.card_message_id FROM feishu_capsule_card_tokens t
                 JOIN feishu_capsule_cards c ON c.capsule_id = t.capsule_id
                 WHERE t.capsule_id=?1 AND t.action_kind='claim_analyze' AND t.consumed_at IS NULL LIMIT 1",
                [&cap1_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();

        let claim1_resp = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_e2e_claim1".into(),
                operator_open_id: "ou_alice".into(),
                operator_name: Some("爱丽丝".into()),
                message_id: card1_mid.clone(),
                place: ChatPlace { id: "oc_e2e".into(), kind: ChatKind::Group, name: Some("产品研发群".into()) },
                token: tok_claim1,
            },
        )
        .await
        .unwrap();
        assert_eq!(claim1_resp["toast"]["type"], "success");

        // 桌面端拉取待执行任务：必须携带原提单人「产品小美」（绝非认领人「爱丽丝」）与群聊名称「产品研发群」
        let pend1 = pending_dispatches(State(hub.clone()), alice_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
        let dlist1 = pend1["dispatches"].as_array().unwrap();
        assert_eq!(dlist1.len(), 1);
        let disp1_id = dlist1[0]["id"].as_str().unwrap().to_string();
        assert_eq!(dlist1[0]["chat_name"], "产品研发群");
        assert_eq!(dlist1[0]["reporter_name"], "产品小美");
        assert_eq!(dlist1[0]["reporter_bound"], false);
        assert_eq!(dlist1[0]["capsule_id"], cap1_id);

        // 桌面端认领并立刻绑定本地 task_id
        let _ = claim_dispatch(
            State(hub.clone()),
            alice_h.clone(),
            Path(disp1_id.clone()),
            Json(ClaimDispatchReq { device: Some("mac-e2e".into()), ..Default::default() }),
        )
        .await
        .unwrap();
        let _ = bind_dispatch_task(
            State(hub.clone()),
            alice_h.clone(),
            Path(disp1_id.clone()),
            Json(BindDispatchTaskReq { task_id: "local_task_e2e_1".into(), task_title: Some("登录按钮点击无响应".into()) }),
        )
        .await
        .unwrap();

        // 上报分析结果 -> 进入 S5 awaiting_confirm，旧版池/分析按钮令牌消费
        let _ = report_result(
            State(hub.clone()),
            alice_h.clone(),
            Path(disp1_id.clone()),
            Json(DispatchResultReq {
                status: "analysis_ready".into(),
                task_id: Some("local_task_e2e_1".into()),
                task_title: Some("登录按钮点击无响应".into()),
                project_name: Some("支付网关".into()),
                branch: Some("fix/login-btn".into()),
                agent: Some("codex".into()),
                summary: "根因：点击回调未解除 loading 锁。方案：在 finally 中复位。".into(),
            }),
        )
        .await
        .unwrap();

        let tok_confirm1: String = hub
            .db()
            .query_row("SELECT token_execute FROM feishu_dispatch_actions WHERE dispatch_id=?1", [&disp1_id], |r| r.get(0))
            .unwrap();
        let confirm1_resp = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_e2e_confirm1".into(),
                operator_open_id: "ou_alice".into(),
                operator_name: Some("爱丽丝".into()),
                message_id: card1_mid.clone(),
                place: ChatPlace { id: "oc_e2e".into(), kind: ChatKind::Group, name: Some("产品研发群".into()) },
                token: tok_confirm1,
            },
        )
        .await
        .unwrap();
        assert_eq!(confirm1_resp["toast"]["type"], "success");

        // 桌面端拉取 [开始执行] 产生的 execute 派活并领取执行，完成后上报 completed -> 三端一致为 done / 待验收
        let pend_exec = pending_dispatches(State(hub.clone()), alice_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
        let exec_did = pend_exec["dispatches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["mode"] == "execute" && d["parent_task_id"] == "local_task_e2e_1")
            .expect("点击开始执行后桌面端应收到 execute 派活")["id"]
            .as_str()
            .unwrap()
            .to_string();
        let _ = claim_dispatch(
            State(hub.clone()),
            alice_h.clone(),
            Path(exec_did.clone()),
            Json(ClaimDispatchReq { device: Some("mac-e2e".into()), task_id: Some("local_task_e2e_1".into()), ..Default::default() }),
        )
        .await
        .unwrap();
        let _ = report_result(
            State(hub.clone()),
            alice_h.clone(),
            Path(exec_did),
            Json(DispatchResultReq {
                status: "completed".into(),
                task_id: Some("local_task_e2e_1".into()),
                task_title: Some("登录按钮点击无响应".into()),
                project_name: Some("支付网关".into()),
                branch: Some("fix/login-btn".into()),
                agent: Some("codex".into()),
                summary: "已修复登录按钮 loading 状态未释放问题并补测通过。".into(),
            }),
        )
        .await
        .unwrap();

        let (cap1_status, card1_stage): (String, String) = hub
            .db()
            .query_row(
                "SELECT c.status, fc.card_stage FROM capsules c
                 JOIN feishu_capsule_cards fc ON fc.capsule_id = c.id
                 WHERE c.id=?1",
                [&cap1_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(cap1_status, "done", "执行完成后胶囊必须同步变为 done");
        assert_eq!(card1_stage, "done", "执行完成后卡片阶段必须同步变为 done");
        let drained_done = crate::feishu_sync::drain_writeback_outbox_once(&hub, &api).await;
        assert!(drained_done >= 1, "执行完成后 Outbox 应有一条回写任务");
        assert!(
            updated_records.lock().unwrap().iter().any(|u| u["record_id"] == "rec_e2e_1" && u["body"]["fields"]["状态"] == "待验收"),
            "执行完成后应将多维表状态回写为待验收"
        );

        // ===== 第 8-9 段：第二条任务分析中取消 -> 卡片灰化+消费全部旧令牌+胶囊取消+桌面下发 cancel+多维表回写已取消 =====
        let (tok_claim2, card2_mid): (String, String) = hub
            .db()
            .query_row(
                "SELECT t.token, c.card_message_id FROM feishu_capsule_card_tokens t
                 JOIN feishu_capsule_cards c ON c.capsule_id = t.capsule_id
                 WHERE t.capsule_id=?1 AND t.action_kind='claim_analyze' AND t.consumed_at IS NULL LIMIT 1",
                [&cap2_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let _ = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_e2e_claim2".into(),
                operator_open_id: "ou_alice".into(),
                operator_name: Some("爱丽丝".into()),
                message_id: card2_mid.clone(),
                place: ChatPlace { id: "oc_e2e".into(), kind: ChatKind::Group, name: Some("产品研发群".into()) },
                token: tok_claim2,
            },
        )
        .await
        .unwrap();

        let pend2 = pending_dispatches(State(hub.clone()), alice_h.clone(), axum::extract::Query(Default::default())).await.unwrap();
        let disp2_id = pend2["dispatches"].as_array().unwrap()[0]["id"].as_str().unwrap().to_string();
        let _ = claim_dispatch(
            State(hub.clone()),
            alice_h.clone(),
            Path(disp2_id.clone()),
            Json(ClaimDispatchReq { device: Some("mac-e2e".into()), ..Default::default() }),
        )
        .await
        .unwrap();
        let _ = bind_dispatch_task(
            State(hub.clone()),
            alice_h.clone(),
            Path(disp2_id.clone()),
            Json(BindDispatchTaskReq { task_id: "local_task_e2e_2".into(), task_title: Some("支付重试队列偶发积压".into()) }),
        )
        .await
        .unwrap();

        let tok_cancel2: String = hub
            .db()
            .query_row(
                "SELECT token FROM feishu_capsule_card_tokens
                 WHERE capsule_id=?1 AND action_kind='cancel_intake' AND consumed_at IS NULL ORDER BY card_revision DESC LIMIT 1",
                [&cap2_id],
                |r| r.get(0),
            )
            .unwrap();
        // 原提单人小博在 S4 阶段点击取消
        let cancel2_resp = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_e2e_cancel2".into(),
                operator_open_id: "ou_bob".into(),
                operator_name: Some("小博".into()),
                message_id: card2_mid,
                place: ChatPlace { id: "oc_e2e".into(), kind: ChatKind::Group, name: Some("产品研发群".into()) },
                token: tok_cancel2,
            },
        )
        .await
        .unwrap();
        assert_eq!(cancel2_resp["toast"]["type"], "info");
        assert_eq!(cancel2_resp["card"]["data"]["header"]["template"], "grey");

        let (cap2_status, card2_stage, cancelled_by, live_tokens, disp2_status): (String, String, Option<String>, i64, String) = {
            let db = hub.db();
            let (cs, stage, cby): (String, String, Option<String>) = db
                .query_row(
                    "SELECT c.status, fc.card_stage, fc.cancelled_by_name FROM capsules c
                     JOIN feishu_capsule_cards fc ON fc.capsule_id = c.id WHERE c.id=?1",
                    [&cap2_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            let lt: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM feishu_capsule_card_tokens WHERE capsule_id=?1 AND consumed_at IS NULL",
                    [&cap2_id],
                    |r| r.get(0),
                )
                .unwrap();
            let ds: String = db
                .query_row("SELECT status FROM feishu_dispatches WHERE id=?1", [&disp2_id], |r| r.get(0))
                .unwrap();
            (cs, stage, cby, lt, ds)
        };
        assert_eq!(cap2_status, "cancelled");
        assert_eq!(card2_stage, "cancelled");
        assert_eq!(cancelled_by.as_deref(), Some("小博"));
        assert_eq!(live_tokens, 0, "取消后所有旧版卡片令牌必须全部消费");
        assert_eq!(disp2_status, "cancelled");

        // 桌面端收到带 task_id 的 cancel 同步指令
        let pend_cancel = pending_dispatches(State(hub.clone()), alice_h, axum::extract::Query(Default::default())).await.unwrap();
        let acts = pend_cancel["decided_actions"].as_array().unwrap();
        assert!(
            acts.iter().any(|a| a["dispatch_id"] == disp2_id && a["task_id"] == "local_task_e2e_2" && a["decision"] == "cancel"),
            "取消后桌面端必须收到绑定 task_id 的 cancel 指令: {acts:?}"
        );

        // 多维表状态回写为已取消（经 Outbox 确定性投递）
        let drained_cancel = crate::feishu_sync::drain_writeback_outbox_once(&hub, &api).await;
        assert!(drained_cancel >= 1, "取消后 Outbox 应有一条回写任务");
        assert!(
            updated_records.lock().unwrap().iter().any(|u| u["record_id"] == "rec_e2e_2" && u["body"]["fields"]["状态"] == "已取消"),
            "取消后应将多维表状态回写为已取消"
        );

        srv.abort();
        let _ = srv.await;
    }

    #[test]
    fn schema_v9_existing_db_still_backfills_chat_name_and_cancelled_by_name_idempotently() {
        let dir = std::env::temp_dir().join(format!("dp-hub-v9-backfill-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("hub.db");
        {
            // 模拟已升级到 v0.2.73/74 的数据库：PRAGMA user_version 已为 9，但 feishu_capsule_cards 尚无 chat_name/cancelled_by_name 两列
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE feishu_capsule_cards (
                    capsule_id TEXT PRIMARY KEY,
                    chat_id TEXT NOT NULL,
                    chat_type TEXT NOT NULL DEFAULT 'group',
                    card_message_id TEXT NOT NULL,
                    source_message_id TEXT NOT NULL DEFAULT '',
                    card_stage TEXT NOT NULL DEFAULT 'pool',
                    card_revision INTEGER NOT NULL DEFAULT 1,
                    reporter_open_id TEXT NOT NULL DEFAULT '',
                    reporter_name TEXT NOT NULL DEFAULT '',
                    intended_assignee_open_id TEXT,
                    intended_assignee_name TEXT,
                    active_dispatch_id TEXT,
                    updated_at INTEGER NOT NULL DEFAULT 0
                );
                PRAGMA user_version = 9;",
            )
            .unwrap();
        }
        // 首次以新版 Hub::open 打开已 v9 库：绝不因 user_version == 9 而跳过幂等补列
        let hub = Hub::open(&db_path).unwrap();
        {
            let db = hub.db();
            let mut st = db.prepare("PRAGMA table_info(feishu_capsule_cards)").unwrap();
            let cols: Vec<String> = st
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .filter_map(Result::ok)
                .collect();
            assert!(cols.iter().any(|c| c == "chat_name"), "Schema 已 v9 时必须补齐 chat_name 列: {cols:?}");
            assert!(cols.iter().any(|c| c == "cancelled_by_name"), "Schema 已 v9 时必须补齐 cancelled_by_name 列: {cols:?}");
            // 写入一条历史脏标题以验证重启清洗幂等
            db.execute("INSERT INTO users(id,username,display_name,password_hash,role,created_at) VALUES ('u_v9','v9','测试员','h','admin',1)", []).unwrap();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,title,body,status,created_at,updated_at)
                 VALUES ('cap_dirty_v9',1,'u_v9','[团队飞书] <p>https://acme.feishu.cn/docx/xyz</p>\n结账失败','','pool',1,1)",
                [],
            )
            .unwrap();
        }
        drop(hub);

        // 二次打开仍为 v9：幂等补列不报错，且历史脏标题被自动清洗
        let hub2 = Hub::open(&db_path).unwrap();
        {
            let db = hub2.db();
            let title: String = db
                .query_row("SELECT title FROM capsules WHERE id='cap_dirty_v9'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(title, "结账失败");
        }
        drop(hub2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stopping_to_cancelled_state_machine_syncs_dispatch_capsule_and_card_stage() {
        let (h, admin_h, _bob_h) = make_hub_with_members();
        let pid = "proj_stop";
        let now = now_ms();
        {
            let db = h.db();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at)
                 VALUES (?1,'stop','停止测试项目','team','u_admin',?2,?2)",
                params![pid, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,created_at,updated_at)
                 VALUES ('cap_stop_1',901,'u_admin','u_admin','终止状态机验证','正文',?1,'accepted',?2,?2)",
                params![pid, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_capsule_cards
                 (capsule_id,project_id,chat_id,chat_type,source_message_id,card_message_id,reporter_open_id,reporter_name,card_stage,card_revision,active_dispatch_id,updated_at)
                 VALUES ('cap_stop_1',?1,'oc_stop','group','om_src','om_card','ou_admin','管理员','analyzing',1,'disp_stop_1',?2)",
                params![pid, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_dispatches
                 (id,target_user_id,sender_open_id,chat_id,chat_type,message_id,prompt,mode,status,capsule_id,created_at,updated_at)
                 VALUES ('disp_stop_1','u_admin','ou_admin','oc_stop','group','om_disp_1','修复问题','analysis','running','cap_stop_1',?1,?1)",
                params![now],
            )
            .unwrap();
        }

        // 1) 上报 stopping：派活与主控卡立即进入 stopping，胶囊仍保持 accepted 且通过 dispatch_status='stopping' 同源透出
        let resp_stopping = report_result(
            State(h.clone()),
            admin_h.clone(),
            Path("disp_stop_1".into()),
            Json(DispatchResultReq {
                status: "stopping".into(),
                task_id: Some("t_local_1".into()),
                task_title: Some("终止状态机验证".into()),
                project_name: Some("停止测试项目".into()),
                branch: None,
                agent: Some("codex".into()),
                summary: "正在终止并回收子进程…".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(resp_stopping["status"], "stopping");
        {
            let db = h.db();
            let (ds, cs, stage): (String, String, String) = db
                .query_row(
                    "SELECT d.status, c.status, fc.card_stage
                     FROM feishu_dispatches d
                     JOIN capsules c ON c.id=d.capsule_id
                     JOIN feishu_capsule_cards fc ON fc.capsule_id=c.id
                     WHERE d.id='disp_stop_1'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(ds, "stopping");
            assert_eq!(cs, "accepted");
            assert_eq!(stage, "stopping");
        }
        // 列表接口应返回 dispatch_status = "stopping"
        let list_res = crate::list_capsules(
            State(h.clone()),
            admin_h.clone(),
            axum::extract::Query(crate::BoxQuery::default()),
        )
        .await
        .unwrap();
        let cap_item = list_res["capsules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == "cap_stop_1")
            .unwrap();
        assert_eq!(cap_item["dispatch_status"], "stopping");

        // 2) 子进程回收完成上报 interrupted -> 派活、胶囊与主控卡全部同源收敛为终态
        let resp_final = report_result(
            State(h.clone()),
            admin_h,
            Path("disp_stop_1".into()),
            Json(DispatchResultReq {
                status: "interrupted".into(),
                task_id: Some("t_local_1".into()),
                task_title: Some("终止状态机验证".into()),
                project_name: Some("停止测试项目".into()),
                branch: None,
                agent: Some("codex".into()),
                summary: "子进程已回收，任务已停止".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(resp_final["status"], "interrupted");
        {
            let db = h.db();
            let (ds, cs, stage): (String, String, String) = db
                .query_row(
                    "SELECT d.status, c.status, fc.card_stage
                     FROM feishu_dispatches d
                     JOIN capsules c ON c.id=d.capsule_id
                     JOIN feishu_capsule_cards fc ON fc.capsule_id=c.id
                     WHERE d.id='disp_stop_1'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(ds, "interrupted");
            assert_eq!(cs, "cancelled");
            assert_eq!(stage, "cancelled");
        }
    }

    #[tokio::test]
    async fn stale_stopping_and_running_dispatches_are_auto_settled_by_watchdog() {
        let (h, _admin_h, _bob_h) = make_hub_with_members();
        let pid = "proj_wd";
        let old_ts = now_ms() - 10_000;
        {
            let db = h.db();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at)
                 VALUES (?1,'wd','看门狗项目','team','u_admin',?2,?2)",
                params![pid, old_ts],
            )
            .unwrap();
            for (cid, no, did, dst, stage) in [
                ("cap_wd_stop", 911, "disp_wd_stop", "stopping", "stopping"),
                ("cap_wd_run", 912, "disp_wd_run", "running", "analyzing"),
            ] {
                db.execute(
                    "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,created_at,updated_at)
                     VALUES (?1,?2,'u_admin','u_admin','僵尸任务','正文',?3,'accepted',?4,?4)",
                    params![cid, no, pid, old_ts],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO feishu_capsule_cards
                     (capsule_id,project_id,chat_id,chat_type,source_message_id,card_message_id,reporter_open_id,reporter_name,card_stage,card_revision,active_dispatch_id,updated_at)
                     VALUES (?1,?2,'oc_wd','group','om_src','om_card','ou_admin','管理员',?3,1,?4,?5)",
                    params![cid, pid, stage, did, old_ts],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO feishu_dispatches
                     (id,target_user_id,sender_open_id,chat_id,chat_type,message_id,prompt,mode,status,capsule_id,created_at,updated_at)
                     VALUES (?1,'u_admin','ou_admin','oc_wd','group',?2,'卡死任务','analysis',?3,?4,?5,?5)",
                    params![did, format!("om_{did}"), dst, cid, old_ts],
                )
                .unwrap();
            }
        }

        let settled = converge_stale_dispatches(&h, 1_000, 1_000).await;
        assert_eq!(settled, 2, "卡死的 stopping 与长时间无响应的 running 派活都必须自动结算");

        let db = h.db();
        let (d1, c1, s1): (String, String, String) = db
            .query_row(
                "SELECT d.status, c.status, fc.card_stage
                 FROM feishu_dispatches d
                 JOIN capsules c ON c.id=d.capsule_id
                 JOIN feishu_capsule_cards fc ON fc.capsule_id=c.id
                 WHERE d.id='disp_wd_stop'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((d1.as_str(), c1.as_str(), s1.as_str()), ("interrupted", "cancelled", "cancelled"));

        let (d2, s2): (String, String) = db
            .query_row(
                "SELECT d.status, fc.card_stage
                 FROM feishu_dispatches d
                 JOIN feishu_capsule_cards fc ON fc.capsule_id=d.capsule_id
                 WHERE d.id='disp_wd_run'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((d2.as_str(), s2.as_str()), ("failed", "failed"));
    }

    #[tokio::test]
    async fn hub_verify_card_roundtrip_updates_card_and_records_receipt() {
        use axum::routing::{patch, post};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let patched = Arc::new(AtomicUsize::new(0));
        let patched_c = patched.clone();
        let app = axum::Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async {
                    Json(json!({"code": 0, "tenant_access_token": "tok_v", "expire": 7200}))
                }),
            )
            .route(
                "/open-apis/im/v1/messages",
                post(|| async { Json(json!({"code": 0, "data": {"message_id": "om_verify_1"}})) }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}",
                patch(move || {
                    let p = patched_c.clone();
                    async move {
                        p.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"code": 0, "data": {}}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let dir = std::env::temp_dir().join(format!("dp-hub-verify-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let hub = Hub::open(&dir.join("hub.db")).unwrap();
        let api = FeishuBotApi::with_base("cli_v", "sec_v", Brand::Feishu, format!("http://{addr}"));
        hub.bot.set_api_for_test(api.clone());

        let token = "hverify_test_tok".to_string();
        let now = now_ms();
        {
            let mut g = hub.bot.inner.lock().unwrap();
            g.pending_verifies.insert(
                token.clone(),
                PendingHubVerifyPing {
                    ping_id: "ping_1".into(),
                    user_id: "u_1".into(),
                    open_id: "ou_u1".into(),
                    message_id: "om_verify_1".into(),
                    bot_name: "团队助手".into(),
                    demo: false,
                    sent_at: now,
                    expires_at: now + VERIFY_TTL_MS,
                    confirmed_at: None,
                    confirmed_by: None,
                },
            );
        }

        // 他人点击被拒绝
        let deny = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_1".into(),
                operator_open_id: "ou_other".into(),
                operator_name: Some("路人".into()),
                message_id: "om_verify_1".into(),
                place: ChatPlace { kind: ChatKind::Dm, id: "ou_u1".into(), name: None },
                token: token.clone(),
            },
        )
        .await
        .expect("toast");
        assert!(deny.to_string().contains("本人"));

        // 本人点击通过，新卡片随回调响应返回且不再带按钮
        let ok = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_2".into(),
                operator_open_id: "ou_u1".into(),
                operator_name: Some("张三".into()),
                message_id: "om_verify_1".into(),
                place: ChatPlace { kind: ChatKind::Dm, id: "ou_u1".into(), name: None },
                token: token.clone(),
            },
        )
        .await
        .expect("toast");
        assert!(ok.to_string().contains("DevPulse 飞书双向验证已通过"));
        assert!(deny.get("card").is_none(), "他人点击不得改卡");
        assert_eq!(ok["card"]["type"], "raw");
        assert_eq!(ok["card"]["data"]["header"]["template"], "green");
        assert!(!ok["card"].to_string().contains(&token), "确认后卡片不应再带按钮");
        assert_eq!(patched.load(Ordering::SeqCst), 0, "响应前 PATCH 会被飞书还原，不应调用");
        assert!(hub.bot.inner.lock().unwrap().last_verified_at.is_some());

        // 重复点击（如另一台设备仍显示旧卡片）同样返回已确认卡片
        let again = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_3".into(),
                operator_open_id: "ou_u1".into(),
                operator_name: Some("张三".into()),
                message_id: "om_verify_1".into(),
                place: ChatPlace { kind: ChatKind::Dm, id: "ou_u1".into(), name: None },
                token: token.clone(),
            },
        )
        .await
        .expect("toast");
        assert_eq!(again["toast"]["type"], "info");
        assert_eq!(again["card"], ok["card"]);

        srv.abort();
        let _ = srv.await;
        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn group_card_cancel_refreshes_pool_and_claimed_capsule_detail_events_and_permissions() {
        let dir = std::env::temp_dir().join(format!("dp-hub-card-cancel-detail-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let hub = Hub::open(&dir.join("hub.db")).unwrap();
        let api = FeishuBotApi::with_base("cli_t", "sec_t", Brand::Feishu, "http://127.0.0.1:9");

        let (rep_h, clm_h, peer_h, outsider_h) = {
            let db = hub.db();
            let now = now_ms();
            db.execute("INSERT INTO users VALUES ('u_rep','rep','提单人小美','h','member',?1,NULL)", [now]).unwrap();
            db.execute("INSERT INTO users VALUES ('u_clm','clm','认领人小博','h','member',?1,NULL)", [now]).unwrap();
            db.execute("INSERT INTO users VALUES ('u_peer','peer','项目同事','h','member',?1,NULL)", [now]).unwrap();
            db.execute("INSERT INTO users VALUES ('u_out','out','非项目外人','h','member',?1,NULL)", [now]).unwrap();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at)
                 VALUES ('p_priv','priv','隐私项目','private','u_rep',?1,?1)",
                [now],
            )
            .unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('p_priv','u_rep','developer',?1)", [now]).unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('p_priv','u_clm','developer',?1)", [now]).unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('p_priv','u_peer','developer',?1)", [now]).unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
                 VALUES ('u_rep','ou_rep','提单人小美',?1,?1)",
                [now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
                 VALUES ('u_clm','ou_clm','认领人小博',?1,?1)",
                [now],
            )
            .unwrap();
            let mk_auth = |uid: &str| {
                let tok = hub.issue_token(&db, uid, None).unwrap();
                let mut h = HeaderMap::new();
                h.insert(axum::http::header::AUTHORIZATION, format!("Bearer {tok}").parse().unwrap());
                h
            };
            (mk_auth("u_rep"), mk_auth("u_clm"), mk_auth("u_peer"), mk_auth("u_out"))
        };

        // 场景 1：待认领池飞书提单（from_user='feishu-sync', to_user=NULL）被原提单人本人在飞书群卡取消
        let cap_pool = "cap_pool_cancel_1".to_string();
        {
            let db = hub.db();
            let now = now_ms();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,reporter_open_id,reporter_name,created_at,updated_at)
                 VALUES (?1,701,'feishu-sync',NULL,'池内群卡提单','详情内容','p_priv','pool','feishu_chat','ou_rep','提单人小美',?2,?2)",
                params![&cap_pool, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_capsule_cards(capsule_id,project_id,chat_id,chat_type,source_message_id,card_message_id,reporter_open_id,reporter_name,card_stage,card_revision,updated_at)
                 VALUES (?1,'p_priv','oc_g1','group','om_src_1','om_card_1','ou_rep','提单人小美','pool',1,?2)",
                params![&cap_pool, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_capsule_card_tokens(token,capsule_id,action_kind,card_revision,created_at)
                 VALUES ('tok_cancel_pool',?1,'cancel_intake',1,?2)",
                params![&cap_pool, now],
            )
            .unwrap();
        }

        // 取消前项目成员可查看详情
        let before = crate::get_capsule(
            State(hub.clone()),
            peer_h.clone(),
            axum::extract::Path(cap_pool.clone()),
            axum::extract::Query(crate::CapsuleDetailQuery::default()),
        )
        .await
        .unwrap();
        assert_eq!(before["capsule"]["status"], "pool");

        let mut rx = hub.stream.subscribe();
        let resp = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_pool_cancel".into(),
                operator_open_id: "ou_rep".into(),
                operator_name: Some("提单人小美".into()),
                message_id: "om_card_1".into(),
                place: ChatPlace { kind: ChatKind::Group, id: "oc_g1".into(), name: None },
                token: "tok_cancel_pool".into(),
            },
        )
        .await
        .expect("card callback response");
        assert_eq!(resp["toast"]["type"], "info");

        // 1a. SSE 广播带 short_code 的 capsules.updated，且绑定原提单人本人也收到持久化 capsule_status 事件（即使本人点取消）
        let mut saw_project_sig = false;
        let mut saw_rep_user_ev = false;
        while let Ok(sig) = rx.try_recv() {
            match sig {
                crate::stream::BroadcastSignal::ProjectSignal { topic, short_code, project_ids, .. }
                    if topic == "capsules.updated"
                        && project_ids == vec!["p_priv".to_string()]
                        && short_code.as_deref() == Some("#H-701") =>
                {
                    saw_project_sig = true;
                }
                crate::stream::BroadcastSignal::UserEvent { user_id, .. } if user_id == "u_rep" => {
                    saw_rep_user_ev = true;
                }
                _ => {}
            }
        }
        assert!(saw_project_sig, "群卡取消池胶囊后应广播带短码的 capsules.updated 信号");
        assert!(saw_rep_user_ev, "提单人本人在飞书群卡取消后仍应收到持久化 UserEvent 供重连/轮询刷新");

        // 1b. 项目成员刷新详情不再 403，直接拿到 status='cancelled'；非项目外人仍严格 403
        let after_peer = crate::get_capsule(
            State(hub.clone()),
            peer_h.clone(),
            axum::extract::Path(cap_pool.clone()),
            axum::extract::Query(crate::CapsuleDetailQuery::default()),
        )
        .await
        .expect("项目成员刷新已取消池胶囊详情不得 403");
        assert_eq!(after_peer["capsule"]["status"], "cancelled");
        assert_eq!(after_peer["capsule"]["can_cancel"], false);

        let err_out = crate::get_capsule(
            State(hub.clone()),
            outsider_h.clone(),
            axum::extract::Path(cap_pool.clone()),
            axum::extract::Query(crate::CapsuleDetailQuery::default()),
        )
        .await
        .unwrap_err();
        assert_eq!(err_out.0, StatusCode::FORBIDDEN);

        // 场景 2：已认领飞书胶囊（from_user='feishu-sync', to_user='u_clm'）被认领人本人在群卡取消
        let cap_claimed = "cap_claimed_cancel_2".to_string();
        {
            let db = hub.db();
            let now = now_ms();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,reporter_open_id,reporter_name,claimed_at,created_at,updated_at)
                 VALUES (?1,702,'feishu-sync','u_clm','已认领群卡提单','详情内容','p_priv','accepted','feishu_chat','ou_rep','提单人小美',?2,?2,?2)",
                params![&cap_claimed, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_capsule_cards(capsule_id,project_id,chat_id,chat_type,source_message_id,card_message_id,reporter_open_id,reporter_name,card_stage,card_revision,updated_at)
                 VALUES (?1,'p_priv','oc_g1','group','om_src_2','om_card_2','ou_rep','提单人小美','claimed_idle',2,?2)",
                params![&cap_claimed, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_capsule_card_tokens(token,capsule_id,action_kind,card_revision,created_at)
                 VALUES ('tok_cancel_claimed',?1,'cancel_intake',2,?2)",
                params![&cap_claimed, now],
            )
            .unwrap();
        }

        let resp2 = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_claimed_cancel".into(),
                operator_open_id: "ou_clm".into(),
                operator_name: Some("认领人小博".into()),
                message_id: "om_card_2".into(),
                place: ChatPlace { kind: ChatKind::Group, id: "oc_g1".into(), name: None },
                token: "tok_cancel_claimed".into(),
            },
        )
        .await
        .expect("claimed cancel resp");
        assert_eq!(resp2["toast"]["type"], "info");

        // 认领人本人与绑定原提单人都在 events 表获得持久化 capsule_status 记录
        let (clm_ev_cnt, rep_ev_cnt): (i64, i64) = {
            let db = hub.db();
            let c1: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM events WHERE user_id='u_clm' AND kind='capsule_status' AND ref_id=?1",
                    [&cap_claimed],
                    |r| r.get(0),
                )
                .unwrap();
            let c2: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM events WHERE user_id='u_rep' AND kind='capsule_status' AND ref_id=?1",
                    [&cap_claimed],
                    |r| r.get(0),
                )
                .unwrap();
            (c1, c2)
        };
        assert_eq!(clm_ev_cnt, 1, "认领人本人在飞书群卡取消后应写入持久化 capsule_status 事件");
        assert_eq!(rep_ev_cnt, 1, "绑定飞书原提单人应收到持久化 capsule_status 事件");

        // 认领人与绑定原提单人均可读取已取消详情，但无关项目同事仍严守私有隔离 403
        let clm_det = crate::get_capsule(
            State(hub.clone()),
            clm_h,
            axum::extract::Path(cap_claimed.clone()),
            axum::extract::Query(crate::CapsuleDetailQuery::default()),
        )
        .await
        .unwrap();
        assert_eq!(clm_det["capsule"]["status"], "cancelled");

        let rep_det = crate::get_capsule(
            State(hub.clone()),
            rep_h,
            axum::extract::Path(cap_claimed.clone()),
            axum::extract::Query(crate::CapsuleDetailQuery::default()),
        )
        .await
        .expect("绑定飞书原提单人应可查看其飞书源已取消胶囊详情");
        assert_eq!(rep_det["capsule"]["status"], "cancelled");

        let peer_err = crate::get_capsule(
            State(hub.clone()),
            peer_h,
            axum::extract::Path(cap_claimed.clone()),
            axum::extract::Query(crate::CapsuleDetailQuery::default()),
        )
        .await
        .unwrap_err();
        assert_eq!(peer_err.0, StatusCode::FORBIDDEN, "已认领胶囊取消后仍须对非收发第三方保密");

        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn nickname_backfill_on_startup_bind_and_get_binding_and_preserve_on_rebind() {
        use axum::routing::{get, post};

        let sent_cards = Arc::new(Mutex::new(Vec::<String>::new()));
        let sc_msg = sent_cards.clone();
        let sc_reply = sent_cards.clone();
        let app = axum::Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async {
                    Json(json!({"code": 0, "tenant_access_token": "tok_nick", "expire": 7200}))
                }),
            )
            .route(
                "/open-apis/contact/v3/users/{uid}",
                get(|axum::extract::Path(_uid): axum::extract::Path<String>| async {
                    Json(json!({"code": 99991672, "msg": "no contact permission"}))
                }),
            )
            .route(
                "/open-apis/im/v1/chats",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [{"chat_id": "oc_team_nick", "name": "核心群"}]
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/im/v1/chats/{cid}/members",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"member_id": "ou_alice_99", "name": "飞书爱丽丝"},
                                {"member_id": "ou_bob_88", "name": "飞书小博"}
                            ],
                            "has_more": false
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/im/v1/messages",
                post(move |Json(body): Json<Value>| {
                    let sc = sc_msg.clone();
                    async move {
                        sc.lock().unwrap().push(body.to_string());
                        Json(json!({"code": 0, "data": {"message_id": "om_nick_card"}}))
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reply",
                post(move |Json(body): Json<Value>| {
                    let sc = sc_reply.clone();
                    async move {
                        sc.lock().unwrap().push(body.to_string());
                        Json(json!({"code": 0, "data": {"message_id": "om_nick_reply"}}))
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reactions",
                post(|| async { Json(json!({"code": 0, "data": {}})) }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = std::env::temp_dir().join(format!("dp-nick-backfill-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let hub = Hub::open(&dir.join("hub.db")).unwrap();
        let api = FeishuBotApi::with_base("cli_nick", "sec_nick", Brand::Feishu, format!("http://{addr}"));
        hub.bot.set_api_for_test(api.clone());

        let (alice_h, carol_h) = {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('u_alice','alice','爱丽丝','h','member',1,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('u_bob','bob','小博','h','member',2,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('u_carol','carol','小卡','h','member',3,NULL)", []).unwrap();
            let ta = hub.issue_token(&db, "u_alice", None).unwrap();
            let tc = hub.issue_token(&db, "u_carol", None).unwrap();
            // 1. 历史存量绑定：u_bob 昵称为空，u_alice 为占位名
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
                 VALUES ('u_bob','ou_bob_88','',1,1)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
                 VALUES ('u_alice','ou_alice_99','飞书个人用户',1,1)",
                [],
            )
            .unwrap();
            // 配置应用信息以允许 pair_start
            let enc = hub.cipher.encrypt(AAD_APP_SECRET, "sec_nick").unwrap();
            db.execute(
                "INSERT OR REPLACE INTO feishu_config(id,app_id,app_secret_enc,ws_enabled,brand,updated_at)
                 VALUES (1,'cli_nick',?1,1,'feishu',1)",
                [enc],
            )
            .unwrap();
            let mut alice_h = HeaderMap::new();
            alice_h.insert("authorization", format!("Bearer {ta}").parse().unwrap());
            let mut carol_h = HeaderMap::new();
            carol_h.insert("authorization", format!("Bearer {tc}").parse().unwrap());
            (alice_h, carol_h)
        };

        // 2. 启动补拉：一次批量修复 u_bob 与 u_alice 的缺失/占位昵称
        let healed = backfill_missing_member_names(&hub, &api, Some("ou_bot"), Some("团队助手")).await;
        assert_eq!(healed, 2, "启动补拉应自动补全缺昵称与占位名成员");

        // 3. 重绑同一 open_id 时若本次未拿到昵称，绝不能把已有真实昵称清空；换绑新 open_id 则不沿用旧昵称
        {
            let mut conn = hub.db();
            let tx = conn.transaction().unwrap();
            let kept = upsert_member_binding_in_tx(&tx, "u_bob", "ou_bob_88", None, None, "", None).unwrap();
            assert_eq!(kept.feishu_name, "飞书小博", "重绑同一 open_id 必须保留已有真实昵称");
            let switched = upsert_member_binding_in_tx(&tx, "u_bob", "ou_bob_new", None, None, "", None).unwrap();
            assert_eq!(switched.feishu_name, "", "换绑不同 open_id 不得沿用旧账号昵称");
            tx.commit().unwrap();
        }

        // 4. get_binding 按需补拉：把 u_alice 清空后请求 get_binding，立即自愈返回真实昵称
        {
            let db = hub.db();
            db.execute("UPDATE feishu_member_bindings SET feishu_name='' WHERE user_id='u_alice'", []).unwrap();
        }
        let Json(alice_bind) = crate::feishu::get_binding(State(hub.clone()), alice_h).await.unwrap();
        assert_eq!(alice_bind["binding"]["feishu_name"], "飞书爱丽丝");
        assert_eq!(alice_bind["identity"]["real_feishu_name"], "飞书爱丽丝");

        // 5. 私聊口令绑定：完全查不到昵称的用户（ou_carol_hidden），回复卡片不得出现「未返回昵称」吓人文案
        let Json(pair_res) = crate::feishu::pair_start(State(hub.clone()), carol_h).await.unwrap();
        let code = pair_res["code"].as_str().unwrap().to_string();
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_bind_carol".into(),
                message_id: "om_bind_carol".into(),
                parent_id: None,
                place: ChatPlace { kind: ChatKind::Dm, id: "oc_dm_carol".into(), name: None },
                sender_open_id: "ou_carol_hidden".into(),
                sender_name: None,
                sender_type: "user".into(),
                text: format!("绑定 {code}"),
                mentions_bot: false,
                other_mentions: vec![],
                reply_to_bot: false,
                from_self: false,
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;

        let cards_dump = {
            hub.db()
                .query_row("SELECT open_id, feishu_name FROM feishu_member_bindings WHERE user_id='u_carol'", [], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })
                .unwrap()
        };
        assert_eq!(cards_dump.0, "ou_carol_hidden");
        assert_eq!(cards_dump.1, "");
        let cards_text = sent_cards.lock().unwrap().join("\n");
        assert!(cards_text.contains("团队飞书身份绑定成功"), "应发出绑定成功卡片：{cards_text}");
        assert!(cards_text.contains("dden"), "卡片应包含 open_id 尾号：{cards_text}");
        assert!(
            !cards_text.contains("未返回昵称"),
            "绑定成功卡片不得出现「未返回昵称」吓人文案：{cards_text}"
        );

        srv.abort();
        let _ = srv.await;
        drop(hub);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn onboarding_needs_real_evidence_and_probe_respects_roles() {
        use axum::routing::{get, post};
        let vis = Arc::new(std::sync::Mutex::new(json!({"is_all": false, "visible_list": {"open_ids": ["ou_admin"]}})));
        let vis_c = vis.clone();
        let app = axum::Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "tk", "expire": 7200})) }),
            )
            .route(
                "/open-apis/application/v6/applications/me",
                get(|| async {
                    Json(json!({"code": 0, "data": {"app": {"creator_id": "ou_admin", "online_version_id": "oav_1", "owner": {"owner_id": "ou_admin"}}}}))
                }),
            )
            .route(
                "/open-apis/application/v6/applications/me/app_versions/{v}",
                get(move || {
                    let v = vis_c.lock().unwrap().clone();
                    async move { Json(json!({"code": 0, "data": {"app_version": {"status": 1, "remark": {"visibility": v}}}})) }
                }),
            )
            .route(
                "/open-apis/im/v1/chats",
                get(|| async { Json(json!({"code": 0, "data": {"items": [{"chat_id": "oc_1", "name": "研发群"}], "has_more": false}})) }),
            )
            .fallback(|| async { Json(json!({"code": 91403, "msg": "Forbidden"})) });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let (hub, admin, bob) = make_hub_with_members();
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO feishu_config(id, app_id, ws_enabled, brand, updated_by, updated_at) VALUES (1, 'cli_t', 0, 'feishu', 'u_admin', 100)",
                [],
            )
            .unwrap();
            db.execute("INSERT INTO hub_projects(id, name, slug, created_by, created_at, updated_at) VALUES ('p1','demo','demo','u_admin',1,1)", [])
                .unwrap();
        }
        hub.bot.set_api_for_test(FeishuBotApi::with_base("cli_t", "s", Brand::Feishu, format!("http://{addr}")));

        assert!(onboarding(State(hub.clone()), bob.clone()).await.is_err(), "成员不可见管理员进度");
        let v = onboarding(State(hub.clone()), admin.clone()).await.unwrap().0;
        assert_eq!(v["visibility"], "creator_only", "旧绑定不能当作新机器人已开放的证据");
        assert_eq!(v["scope_confirmed"], false);
        assert_eq!(v["chats"][0]["name"], "研发群");

        *vis.lock().unwrap() = json!({"is_all": true});
        let v = onboarding(State(hub.clone()), admin.clone()).await.unwrap().0;
        assert_eq!(v["visibility"], "open");
        assert_eq!(v["scope_confirmed"], true);

        let req = || Json(ProbeDocReq { url: "https://demo.feishu.cn/base/AppX?table=tbl1".into(), project_id: "p1".into() });
        assert!(probe_doc(State(hub.clone()), bob.clone(), req()).await.is_err());
        let denied = probe_doc(State(hub.clone()), admin, req()).await.unwrap().0;
        assert_eq!(denied["probe"]["ok"], false);
        hub.db()
            .execute("INSERT INTO hub_project_members(project_id, user_id, project_role, added_at) VALUES ('p1','u_bob','maintainer',1)", [])
            .unwrap();
        let v = probe_doc(State(hub.clone()), bob, req()).await.unwrap().0;
        assert_eq!(v["probe"]["ok"], false);
        assert!(v["probe"]["fix_url"].is_null(), "非管理员不应看到应用后台入口");
        srv.abort();
    }

    #[tokio::test]
    async fn claim_analyze_and_report_need_agent_prompt_bind_instead_of_failing() {
        let (hub, _admin_h, bob_h) = make_hub_with_members();
        let now = now_ms();
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO hub_projects(id, name, slug, visibility, created_by, created_at, updated_at)
                 VALUES ('p_na', '演示项目', 'demo-na', 'team', 'u_admin', ?1, ?1)",
                [now],
            )
            .unwrap();
            db.execute(
                "INSERT OR REPLACE INTO feishu_member_bindings(user_id, open_id, feishu_name, bound_at, updated_at)
                 VALUES ('u_bob', 'ou_bob', '小博', ?1, ?1)",
                [now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO capsules(id, no, project_id, from_user, title, body, status, created_at, updated_at)
                 VALUES ('cap_na1', 42, 'p_na', 'u_admin', '登录按钮无响应', '点击无反应', 'pool', ?1, ?1)",
                [now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_capsule_cards
                 (capsule_id, project_id, chat_id, chat_type, source_message_id, card_message_id,
                  reporter_open_id, reporter_name, card_stage, card_revision, updated_at)
                 VALUES ('cap_na1', 'p_na', 'oc_g1', 'group', 'om_src', 'om_card', 'ou_admin', '管理员', 'pool', 1, ?1)",
                [now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_capsule_card_tokens(token, capsule_id, card_revision, action_kind, created_at)
                 VALUES ('tok_claim_na', 'cap_na1', 1, 'claim_analyze', ?1)",
                [now],
            )
            .unwrap();
        }

        // 1) Bob 的在线桌面端通过 pending_dispatches 上报 agent_ready=0
        let _ = pending_dispatches(
            State(hub.clone()),
            bob_h.clone(),
            axum::extract::Query(PendingQuery {
                device: Some("dev-bob-1".into()),
                agent_ready: Some("0".into()),
            }),
        )
        .await
        .unwrap();
        assert!(hub.bot.user_known_no_ready_agent("u_bob"));

        // 2) Bob 在飞书卡片点击「认领并分析」：应成功认领并直接返回 orange 需绑定 Agent 卡，不创建失败派活
        let api = FeishuBotApi::with_base("cli_t", "s", Brand::Feishu, "http://127.0.0.1:1");
        let resp = handle_hub_card_action(
            &hub,
            &api,
            InboundCardAction {
                event_id: "ev_na_1".into(),
                operator_open_id: "ou_bob".into(),
                operator_name: Some("小博".into()),
                token: "tok_claim_na".into(),
                place: ChatPlace { id: "oc_g1".into(), kind: ChatKind::Group, name: None },
                message_id: "om_card".into(),
            },
        )
        .await
        .expect("card callback response");
        assert_eq!(resp["toast"]["type"], "warning");
        assert!(resp["toast"]["content"].as_str().unwrap().contains("Agent"));
        assert_eq!(resp["card"]["data"]["header"]["template"], "orange");
        {
            let db = hub.db();
            let stage: String = db
                .query_row("SELECT card_stage FROM feishu_capsule_cards WHERE capsule_id='cap_na1'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(stage, "need_agent");
            let disp_cnt: i64 = db
                .query_row("SELECT COUNT(*) FROM feishu_dispatches WHERE capsule_id='cap_na1'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(disp_cnt, 0, "本机无已就绪 Agent 时不应创建失败派活");
            let ev_cnt: i64 = db
                .query_row("SELECT COUNT(*) FROM events WHERE user_id='u_bob' AND kind='feishu_need_agent'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(ev_cnt, 1, "应向认领人桌面端推送绑定 Agent 提醒事件");
        }

        // 3) 离线入队的派活在桌面端上线领取后回报 status=need_agent，同样收敛为 need_agent 卡而非 failed
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO feishu_dispatches
                 (id, target_user_id, sender_open_id, chat_id, chat_type, message_id, mode, prompt, capsule_id, status, created_at, updated_at)
                 VALUES ('d_na2', 'u_bob', 'ou_admin', 'oc_g1', 'group', 'om_src', 'analysis', '分析一下', 'cap_na1', 'running', ?1, ?1)",
                [now],
            )
            .unwrap();
        }
        let res = report_result(
            State(hub.clone()),
            bob_h.clone(),
            Path("d_na2".into()),
            Json(DispatchResultReq {
                status: "need_agent".into(),
                task_id: None,
                task_title: Some("登录按钮无响应".into()),
                project_name: Some("演示项目".into()),
                branch: None,
                agent: None,
                summary: "本机暂无已启用并登录的 Agent".into(),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(res["status"], "need_agent");
    }

    #[tokio::test]
    async fn group_quoted_intake_fetches_parent_text_image_sender_title_fallback_and_failure_non_blocking() {
        use axum::{Router, extract::Path as AxumPath, routing::{get, post}};

        let created_records = Arc::new(Mutex::new(Vec::<Value>::new()));
        let sent_cards = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let seq_counter = Arc::new(std::sync::atomic::AtomicUsize::new(1));

        let cr = created_records.clone();
        let sc = sent_cards.clone();
        let seq_c = seq_counter.clone();
        let mock_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code":0,"tenant_access_token":"tok_quote","expire":7200})) }),
            )
            .route(
                "/open-apis/im/v1/chats/{cid}/members",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "has_more": false,
                            "items": [
                                {"member_id": "ou_qa", "name": "测试小陈"},
                                {"member_id": "ou_pm", "name": "产品小美"}
                            ]
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}",
                get(|AxumPath(mid): AxumPath<String>| async move {
                    match mid.as_str() {
                        "om_parent_text" => Json(json!({
                            "code": 0,
                            "data": {
                                "items": [{
                                    "message_id": "om_parent_text",
                                    "chat_id": "oc_q_grp",
                                    "msg_type": "text",
                                    "deleted": false,
                                    "sender": {"id": "ou_qa", "id_type": "open_id", "sender_type": "user"},
                                    "body": {"content": "{\"text\":\"结算页点击确认支付一直转圈，控制台报 502\"}"}
                                }]
                            }
                        })),
                        "om_parent_text_2" => Json(json!({
                            "code": 0,
                            "data": {
                                "items": [{
                                    "message_id": "om_parent_text_2",
                                    "chat_id": "oc_q_grp",
                                    "msg_type": "text",
                                    "deleted": false,
                                    "sender": {"id": "ou_qa", "id_type": "open_id", "sender_type": "user"},
                                    "body": {"content": "{\"text\":\"对账单 CSV 导出金额列偶发为空\"}"}
                                }]
                            }
                        })),
                        "om_parent_img" => Json(json!({
                            "code": 0,
                            "data": {
                                "items": [{
                                    "message_id": "om_parent_img",
                                    "chat_id": "oc_q_grp",
                                    "msg_type": "image",
                                    "deleted": false,
                                    "sender": {"id": "ou_qa", "id_type": "open_id", "sender_type": "user"},
                                    "body": {"content": "{\"image_key\":\"img_v3_err\"}"}
                                }]
                            }
                        })),
                        "om_parent_post" => Json(json!({
                            "code": 0,
                            "data": {
                                "items": [{
                                    "message_id": "om_parent_post",
                                    "chat_id": "oc_q_grp",
                                    "msg_type": "post",
                                    "deleted": false,
                                    "sender": {"id": "ou_bob", "id_type": "open_id", "sender_type": "user"},
                                    "body": {"content": "{\"title\":\"优惠券满减失效\",\"content\":[[{\"tag\":\"text\",\"text\":\"满100减20勾选后未生效\"},{\"tag\":\"img\",\"image_key\":\"img_1\"}]]}"}
                                }]
                            }
                        })),
                        "om_parent_denied" => Json(json!({
                            "code": 99991672,
                            "msg": "Access denied: im:message:readonly"
                        })),
                        "om_parent_deleted" => Json(json!({
                            "code": 0,
                            "data": {
                                "items": [{
                                    "message_id": "om_parent_deleted",
                                    "msg_type": "text",
                                    "deleted": true,
                                    "sender": {"id": "ou_qa", "id_type": "open_id", "sender_type": "user"},
                                    "body": {"content": "{\"text\":\"\"}"}
                                }]
                            }
                        })),
                        _ => Json(json!({"code": 0, "data": {"items": []}})),
                    }
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"field_name": "标题", "type": 1},
                                {"field_name": "描述", "type": 1},
                                {"field_name": "状态", "type": 3},
                                {"field_name": "负责人", "type": 11},
                                {"field_name": "提出人", "type": 11}
                            ]
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
                post(move |Json(body): Json<Value>| {
                    let cr = cr.clone();
                    let seq_c = seq_c.clone();
                    async move {
                        let n = seq_c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        cr.lock().unwrap().push(body);
                        Json(json!({"code": 0, "data": {"record": {"record_id": format!("rec_q_{n}")}}}))
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reactions",
                post(|| async { Json(json!({"code":0,"data":{"reaction_id":"rx_q"}})) }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reply",
                post(move |Json(body): Json<Value>| {
                    let sc = sc.clone();
                    async move {
                        let mut guard = sc.lock().unwrap();
                        let mid = format!("om_q_card_{}", guard.len() + 1);
                        let content = body["content"].as_str().unwrap_or("").to_string();
                        guard.push((mid.clone(), content));
                        Json(json!({"code":0,"data":{"message_id": mid}}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock_app).await.unwrap() });

        let (hub, _admin_h, _bob_h) = make_hub_with_members();
        let api = FeishuBotApi::with_base("cli_q", "sec_q", Brand::Feishu, format!("http://{addr}"));
        let now = now_ms();
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('p_pay','pay','支付网关','team','u_admin',1,1)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO hub_feishu_bindings
                 (id, project_id, doc_url, doc_type, doc_token, table_id, kind, title, writeback_enabled, poll_enabled, created_by, created_at, updated_at)
                 VALUES ('b_pay','p_pay','https://acme.feishu.cn/base/AppQ?table=tblQ','bitable','AppQ','tblQ','buglist','支付缺陷表',1,1,'u_admin',?1,?1)",
                [now],
            )
            .unwrap();
        }

        let mk_group_msg = |ev: &str, mid: &str, pid: Option<&str>, text: &str, other_mentions: Vec<MentionInfo>| InboundMessage {
            event_id: ev.into(),
            message_id: mid.into(),
            parent_id: pid.map(str::to_string),
            place: ChatPlace { id: "oc_q_grp".into(), kind: ChatKind::Group, name: Some("支付群".into()) },
            sender_open_id: "ou_pm".into(),
            sender_name: Some("产品小美".into()),
            sender_type: "user".into(),
            from_self: false,
            text: text.into(),
            mentions_bot: true,
            reply_to_bot: false,
            other_mentions,
            segments: Vec::new(),
            create_time_ms: now_ms(),
        };

        // 1) 引用文本消息 + 正文太短（"看下"）-> 标题取引用，正文含引用块 + 提单正文
        handle_hub_message(&hub, &api, mk_group_msg("ev_q1", "om_q1", Some("om_parent_text"), "#pay 看下", vec![])).await;
        {
            let db = hub.db();
            let (title, body, meta): (String, String, String) = db
                .query_row("SELECT title, body, source_meta_json FROM capsules ORDER BY created_at DESC, rowid DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap();
            assert_eq!(title, "结算页点击确认支付一直转圈，控制台报 502");
            assert!(body.starts_with("> 测试小陈：结算页点击确认支付一直转圈，控制台报 502\n\n看下"), "body={body}");
            let meta_v: Value = serde_json::from_str(&meta).unwrap();
            assert_eq!(meta_v["quoted_message_id"], "om_parent_text");
            assert_eq!(meta_v["quoted_sender"], "测试小陈");
            assert_eq!(meta_v["quote"], "结算页点击确认支付一直转圈，控制台报 502");
        }
        assert!(sent_cards.lock().unwrap().last().unwrap().1.contains("测试小陈：结算页点击确认支付一直转圈"));

        // 2) 引用另一条不同消息发相同的 "#pay 看下" -> 60 秒去重不误合并，各自建单
        handle_hub_message(&hub, &api, mk_group_msg("ev_q1b", "om_q1b", Some("om_parent_text_2"), "#pay 看下", vec![])).await;
        {
            let db = hub.db();
            let (title, body): (String, String) = db
                .query_row("SELECT title, body FROM capsules ORDER BY rowid DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            assert_eq!(title, "对账单 CSV 导出金额列偶发为空");
            assert!(body.starts_with("> 测试小陈：对账单 CSV 导出金额列偶发为空\n\n看下"));
        }

        // 3) 引用文本消息 + 正文足够长 -> 标题优先取提单正文，正文仍带引用块
        handle_hub_message(&hub, &api, mk_group_msg("ev_q2", "om_q2", Some("om_parent_text"), "#pay 支付确认接口502超时问题排查", vec![])).await;
        {
            let db = hub.db();
            let (title, body): (String, String) = db
                .query_row("SELECT title, body FROM capsules ORDER BY rowid DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            assert_eq!(title, "支付确认接口502超时问题排查");
            assert!(body.starts_with("> 测试小陈：结算页点击确认支付一直转圈，控制台报 502\n\n支付确认接口502超时问题排查"));
        }

        // 4) 引用纯图片消息 + 空正文（只发 "#pay"）-> 不报 MissingDescription，成功建单并带图片说明与发送人
        handle_hub_message(&hub, &api, mk_group_msg("ev_q3", "om_q3", Some("om_parent_img"), "#pay", vec![])).await;
        {
            let db = hub.db();
            let (title, body): (String, String) = db
                .query_row("SELECT title, body FROM capsules ORDER BY rowid DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            assert_eq!(title, "[图片（原图见飞书群消息）]");
            assert!(body.starts_with("> 测试小陈：[图片（原图见飞书群消息）]"), "body={body}");
        }

        // 5) 引用富文本图文消息 + 定向 @研发 -> 优先采用 Hub 成员名（小博），保留图文与 [图片] 标记
        handle_hub_message(
            &hub,
            &api,
            mk_group_msg(
                "ev_q4",
                "om_q4",
                Some("om_parent_post"),
                "#pay 查一下",
                vec![MentionInfo { key: "@_u2".into(), open_id: "ou_bob".into(), name: "小博".into() }],
            ),
        )
        .await;
        {
            let db = hub.db();
            let (title, body): (String, String) = db
                .query_row("SELECT title, body FROM capsules ORDER BY rowid DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            assert_eq!(title, "优惠券满减失效");
            assert!(body.contains("> 小博：优惠券满减失效"), "body={body}");
            assert!(body.contains("> 满100减20勾选后未生效 [图片]"), "body={body}");
            assert!(body.contains("\n\n查一下"), "body={body}");
        }

        // 6) 拉取失败（权限不足 99991672）+ 有提单正文 -> 不阻塞提单，卡片注明未拉到，刷卡后提示仍保留
        handle_hub_message(&hub, &api, mk_group_msg("ev_q5", "om_q5", Some("om_parent_denied"), "#pay 优惠券结算报错需要排查", vec![])).await;
        let denied_cap_id: String = {
            let db = hub.db();
            let (id, title, body): (String, String, String) = db
                .query_row("SELECT id, title, body FROM capsules ORDER BY rowid DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .unwrap();
            assert_eq!(title, "优惠券结算报错需要排查");
            assert!(body.starts_with("优惠券结算报错需要排查"));
            id
        };
        {
            let card_json = sent_cards.lock().unwrap().last().unwrap().1.clone();
            assert!(card_json.contains("未拉到被引用消息原文"), "card={card_json}");
            assert!(card_json.contains("im:message:readonly"), "card={card_json}");
        }
        {
            let db = hub.db();
            let (refreshed_card, _, _, _, _) = render_capsule_card_snapshot(&db, &denied_cap_id).unwrap().unwrap();
            assert!(refreshed_card.markdown.contains("未拉到被引用消息原文"));
        }

        // 7) 被引用消息已撤回 + 有提单正文 -> 不阻塞提单，卡片注明原消息已撤回
        handle_hub_message(&hub, &api, mk_group_msg("ev_q6", "om_q6", Some("om_parent_deleted"), "#pay 首页轮播图加载失败", vec![])).await;
        assert!(sent_cards.lock().unwrap().last().unwrap().1.contains("原消息已撤回"));

        // 8) 拉取失败 + 空提单正文 -> 返回请补充描述提示卡并注明未拉到，不创建空胶囊
        let cap_count_before: i64 = hub.db().query_row("SELECT COUNT(*) FROM capsules", [], |r| r.get(0)).unwrap();
        handle_hub_message(&hub, &api, mk_group_msg("ev_q7", "om_q7", Some("om_parent_denied"), "#pay", vec![])).await;
        let cap_count_after: i64 = hub.db().query_row("SELECT COUNT(*) FROM capsules", [], |r| r.get(0)).unwrap();
        assert_eq!(cap_count_before, cap_count_after);
        {
            let last_card = sent_cards.lock().unwrap().last().unwrap().1.clone();
            assert!(last_card.contains("请补充提单描述"));
            assert!(last_card.contains("未拉到被引用消息原文"));
        }

        // 9) 引用机器人已有提单卡仍走补充流程，不误创建新胶囊
        let first_card_mid: String = hub
            .db()
            .query_row("SELECT card_message_id FROM feishu_capsule_cards WHERE capsule_id=?1", [&denied_cap_id], |r| r.get(0))
            .unwrap();
        let cap_count_before_supp: i64 = hub.db().query_row("SELECT COUNT(*) FROM capsules", [], |r| r.get(0)).unwrap();
        handle_hub_message(
            &hub,
            &api,
            InboundMessage {
                event_id: "ev_q_supp".into(),
                message_id: "om_q_supp".into(),
                parent_id: Some(first_card_mid),
                place: ChatPlace { id: "oc_q_grp".into(), kind: ChatKind::Group, name: Some("支付群".into()) },
                sender_open_id: "ou_pm".into(),
                sender_name: Some("产品小美".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "再补一条复现步骤：切回桌面再点支付".into(),
                mentions_bot: true,
                reply_to_bot: true,
                other_mentions: vec![],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        let cap_count_after_supp: i64 = hub.db().query_row("SELECT COUNT(*) FROM capsules", [], |r| r.get(0)).unwrap();
        assert_eq!(cap_count_before_supp, cap_count_after_supp);
        let supp_body: String = hub
            .db()
            .query_row("SELECT body FROM capsules WHERE id=?1", [&denied_cap_id], |r| r.get(0))
            .unwrap();
        assert!(supp_body.contains("再补一条复现步骤：切回桌面再点支付"));

        assert_eq!(created_records.lock().unwrap().len(), 7);
        srv.abort();
        let _ = srv.await;
    }
}
