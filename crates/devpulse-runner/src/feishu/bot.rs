//! 个人版飞书机器人本地长连接派活服务：
//! - 扫码一步创建自建应用（无需手填凭据与公网回调 URL）+ 手动建应用备用（6 位绑定口令）
//! - 本机直连飞书 WebSocket 长连接收事件与卡片按钮回调
//! - 群聊（@机器人 / 引用回复机器人）与单聊派活到本地 `Engine`，支持 `#项目名`、`/new`、`/stop`、`/projects`、`/tasks`、`/help`
//! - 受理加 `GLANCE`（👀）表情回应，回合完成/失败/审批全走飞书卡片 JSON 2.0（超长围栏安全分片、原位改卡）

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use devpulse_core::Store;
use devpulse_core::ids::now_ms;
use devpulse_core::model::{ItemKind, NewTask, ProjectView, TaskStatus, TurnStatus};
use devpulse_feishu::api::{
    FeishuBotApi, FeishuDiagnosticsReport, FeishuDocTarget, FeishuVerifyPingView,
};
use devpulse_feishu::card::{
    CardOut, CardTemplate, analysis_result_card, approval_card, card_callback_response,
    demo_card, demo_done_card, need_agent_card, task_result_card, verify_confirmed_card, verify_ping_card, welcome_ping_card,
};
use devpulse_feishu::{analysis_needs_more_info, is_confirm_execute_reply, is_direct_execute_prompt, strip_direct_execute_prefix};
use devpulse_feishu::register::{
    ManualSetupGuide, PollOutcome, RegisterConfig, RegistrationSession, RegistrationView,
    AppProfile, begin_registration, manual_setup_guide, poll_registration_once,
};
use devpulse_feishu::ws::{BoxFuture, EventHandler, InboundCardAction, InboundEvent, InboundMessage, run_long_connection};
use devpulse_feishu::{BotStatusSnapshot, Brand, ChatKind, ChatPlace};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

use crate::engine::{DispatchInput, Engine, EngineEvent};
use crate::feishu::secrets::SecretVault;
use crate::feishu::single_app;

const META_BOT_ENABLED: &str = "feishu_bot_enabled";
pub(super) const META_BOT_APP_ID: &str = "feishu_bot_app_id";
pub(super) const META_BOT_BRAND: &str = "feishu_bot_brand";
pub(super) const META_BOT_OWNER_OPEN_ID: &str = "feishu_bot_owner_open_id";
pub(super) const META_BOT_OWNER_NAME: &str = "feishu_bot_owner_name";
const META_BOT_DEFAULT_PROJECT: &str = "feishu_bot_default_project_id";
const META_BOT_ALLOW_OTHERS: &str = "feishu_bot_allow_others";
const META_BOT_VERIFIED_AT: &str = "feishu_bot_verified_at";
const META_DOC_APP_ID: &str = "feishu_app_id";

const MAX_EVENT_AGE_MS: i64 = 24 * 3600 * 1000;
const SEEN_CAP: usize = 2048;
const PAIR_TTL_MS: i64 = 3600 * 1000;
const VERIFY_TTL_MS: i64 = 5 * 60 * 1000;

fn clean_owner_feishu_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("ou_")
        || trimmed.starts_with("飞书用户(ou_")
        || devpulse_feishu::parser::is_placeholder_feishu_name(trimmed)
    {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 面向 UI 的个人版飞书机器人脱敏配置视图。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuBotConfigView {
    pub enabled: bool,
    pub app_id: String,
    pub has_app_secret: bool,
    pub brand: Brand,
    pub owner_open_id: Option<String>,
    pub owner_name: Option<String>,
    pub default_project_id: Option<String>,
    pub allow_others: bool,
    pub storage_backend: String,
    pub status: BotStatusSnapshot,
    pub pairing: Option<PairingCodeView>,
    pub manual_guide: ManualSetupGuide,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveFeishuBotConfig {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub app_secret: Option<String>,
    #[serde(default)]
    pub clear_secret: bool,
    /// 一键复用上方飞书文档绑定的 App ID / App Secret。
    #[serde(default)]
    pub reuse_doc_app: bool,
    #[serde(default)]
    pub brand: Option<Brand>,
    #[serde(default)]
    pub default_project_id: Option<Option<String>>,
    #[serde(default)]
    pub allow_others: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingCodeView {
    pub code: String,
    pub expires_at: i64,
    pub command_hint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QrPollResponse {
    /// `pending` / `completed` / `expired` / `denied` / `error`
    pub status: String,
    pub interval_secs: Option<u64>,
    pub brand: Option<Brand>,
    pub message: Option<String>,
    pub config: Option<FeishuBotConfigView>,
}

struct PairingState {
    code: String,
    expires_at: i64,
    failures: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FeishuTaskPhase {
    Analysis,
    Execution,
}

struct ActiveTaskContext {
    place: ChatPlace,
    anchor_message_id: String,
    progress_card_id: Option<String>,
    latest_reply: String,
    phase: FeishuTaskPhase,
    #[allow(dead_code)]
    sender_open_id: String,
}

struct PendingConfirmButton {
    task_id: String,
    task_title: String,
    project_name: Option<String>,
    branch: Option<String>,
    agent: Option<String>,
    summary: String,
    action: &'static str, // "execute" | "cancel"
    owner_open_id: Option<String>,
    sender_open_id: String,
    place: ChatPlace,
    anchor_message_id: String,
    card_message_id: String,
}

struct PendingApprovalButton {
    approval_id: String,
    task_id: String,
    task_title: String,
    action_desc: String,
    decision: &'static str,
    owner_open_id: Option<String>,
    place: ChatPlace,
    #[allow(dead_code)]
    card_message_id: String,
}

/// 发给本人的确认类卡片；三种都靠点按钮证明收发正常。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PingKind {
    /// 「发测试卡」
    Verify,
    /// 首次接通后的欢迎卡
    Welcome,
    /// 交互示例卡
    Demo,
}

impl PingKind {
    fn card(self, bot_name: &str, token: String) -> CardOut {
        match self {
            Self::Verify => verify_ping_card(bot_name, "个人版", token),
            Self::Welcome => welcome_ping_card(bot_name, token),
            Self::Demo => demo_card(token),
        }
    }

    fn done_card(self, bot_name: &str, operator: Option<&str>) -> CardOut {
        match self {
            Self::Demo => demo_done_card(),
            _ => verify_confirmed_card(bot_name, operator),
        }
    }
}

struct PendingVerifyPing {
    kind: PingKind,
    ping_id: String,
    owner_open_id: String,
    message_id: String,
    bot_name: String,
    sent_at: i64,
    expires_at: i64,
    confirmed_at: Option<i64>,
    confirmed_by: Option<String>,
}

struct BotRuntime {
    shutdown_tx: Option<watch::Sender<bool>>,
    status_rx: watch::Receiver<BotStatusSnapshot>,
    api: Option<FeishuBotApi>,
    qr_session: Option<RegistrationSession>,
    pairing: Option<PairingState>,
    seen_ids: (HashSet<String>, VecDeque<String>),
    /// 聊天场所 ID -> 最近活跃任务 ID
    place_tasks: HashMap<String, String>,
    /// 机器人发出卡片的 message_id -> 任务 ID（引用回复卡片续接同一任务）
    card_tasks: HashMap<String, String>,
    /// 正在由飞书触发执行的任务回传上下文
    active_tasks: HashMap<String, ActiveTaskContext>,
    /// 每个飞书任务当前所处阶段（默认 Analysis，确认后切 Execution）
    task_phases: HashMap<String, FeishuTaskPhase>,
    /// 每个飞书任务的初始发起人 open_id（用于 allow_others 下的引用校验与发起人可停）
    task_senders: HashMap<String, String>,
    /// 审批按钮不透明 token -> 审批上下文
    approval_tokens: HashMap<String, PendingApprovalButton>,
    /// 只读分析确认按钮（开始执行 / 取消）token -> 动作上下文
    confirm_tokens: HashMap<String, PendingConfirmButton>,
    /// 首次扫码建应用连上后发送一次欢迎私信
    pending_welcome_open_id: Option<String>,
    /// 双向验证卡片待回执列表（key = token）
    pending_verifies: HashMap<String, PendingVerifyPing>,
}

impl BotRuntime {
    fn new() -> Self {
        let (_tx, rx) = watch::channel(BotStatusSnapshot::default());
        Self {
            shutdown_tx: None,
            status_rx: rx,
            api: None,
            qr_session: None,
            pairing: None,
            seen_ids: (HashSet::new(), VecDeque::new()),
            place_tasks: HashMap::new(),
            card_tasks: HashMap::new(),
            active_tasks: HashMap::new(),
            task_phases: HashMap::new(),
            task_senders: HashMap::new(),
            approval_tokens: HashMap::new(),
            confirm_tokens: HashMap::new(),
            pending_welcome_open_id: None,
            pending_verifies: HashMap::new(),
        }
    }

    fn mark_seen(&mut self, id: &str) -> bool {
        if id.is_empty() {
            return true;
        }
        if !self.seen_ids.0.insert(id.to_string()) {
            return false;
        }
        self.seen_ids.1.push_back(id.to_string());
        if self.seen_ids.1.len() > SEEN_CAP
            && let Some(old) = self.seen_ids.1.pop_front()
        {
            self.seen_ids.0.remove(&old);
        }
        true
    }
}

pub type StatusCallback = Arc<dyn Fn(BotStatusSnapshot) + Send + Sync>;
pub type VerifyCallback = Arc<dyn Fn(FeishuVerifyPingView) + Send + Sync>;

/// 个人版飞书机器人本地长连接服务。
pub struct FeishuBotService {
    engine: Arc<Engine>,
    vault: Arc<SecretVault>,
    http: reqwest::Client,
    rt: Mutex<BotRuntime>,
    on_status: Mutex<Option<StatusCallback>>,
    on_verify: Mutex<Option<VerifyCallback>>,
}

impl FeishuBotService {
    pub fn new(engine: Arc<Engine>, vault: Arc<SecretVault>) -> Arc<Self> {
        Arc::new(Self {
            engine,
            vault,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .expect("feishu bot register http client"),
            rt: Mutex::new(BotRuntime::new()),
            on_status: Mutex::new(None),
            on_verify: Mutex::new(None),
        })
    }

    pub fn set_status_callback(&self, cb: StatusCallback) {
        *self.on_status.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    pub fn set_verify_callback(&self, cb: VerifyCallback) {
        *self.on_verify.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    fn emit_verify(&self, view: FeishuVerifyPingView) {
        if let Some(cb) = self.on_verify.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            cb(view);
        }
    }

    fn last_verified_at(&self) -> Option<i64> {
        self.lock_store()
            .meta_get(META_BOT_VERIFIED_AT)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok())
    }

    fn build_api_for_check(&self) -> Result<FeishuBotApi, String> {
        if let Some(api) = self.lock_rt().api.clone() {
            return Ok(api);
        }
        let (app_id, brand) = {
            let s = self.lock_store();
            let app_id = s.meta_get(META_BOT_APP_ID).map_err(|e| e.to_string())?.unwrap_or_default();
            let brand = s
                .meta_get(META_BOT_BRAND)
                .map_err(|e| e.to_string())?
                .as_deref()
                .map(Brand::parse)
                .unwrap_or_default();
            (app_id, brand)
        };
        if app_id.trim().is_empty() {
            return Err("尚未配置个人飞书应用 App ID，请先扫码创建并绑定".into());
        }
        let secret = self
            .vault
            .load()?
            .bot_app_secret
            .clone()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "尚未配置个人飞书应用 App Secret".to_string())?;
        Ok(FeishuBotApi::new(app_id, secret, brand))
    }

    /// 自动体检个人版飞书配置（凭据 / 版本发布 / 可用范围与入群 / 已绑定文档与多维表权限 / 双向验证）。
    pub async fn run_diagnostics(&self) -> Result<FeishuDiagnosticsReport, String> {
        let api = self.build_api_for_check()?;
        let status = self.status();
        let verified_at = self.last_verified_at();
        let targets: Vec<FeishuDocTarget> = {
            let s = self.lock_store();
            s.list_feishu_bindings(None)
                .unwrap_or_default()
                .into_iter()
                .map(|b| FeishuDocTarget {
                    title: b.title,
                    url: b.doc_url,
                    doc_type: b.doc_type.as_str().to_string(),
                    doc_token: b.doc_token,
                    table_id: b.table_id,
                })
                .collect()
        };
        let doc_api = single_app::doc_check_api(self.engine.store(), &self.vault).unwrap_or_else(|| api.clone());
        Ok(api.run_diagnostics_with(&status, &targets, verified_at, &doc_api).await)
    }

    /// 发送个人版双向验证测试卡片到已绑定的本人飞书账号。
    pub async fn send_verify_ping(&self, kind: PingKind) -> Result<FeishuVerifyPingView, String> {
        let api = self.build_api_for_check()?;
        let owner_open_id = self
            .lock_store()
            .meta_get(META_BOT_OWNER_OPEN_ID)
            .map_err(|e| e.to_string())?
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "尚未绑定个人飞书账号，请先扫码创建机器人或用 6 位绑定口令完成绑定".to_string())?;
        let bot_name = self
            .status()
            .bot_name
            .unwrap_or_else(|| "DevPulse 个人助手".into());
        let ping_id = devpulse_core::ids::new_id();
        let token = format!("pverify_{}", devpulse_core::ids::new_id());
        let place = ChatPlace {
            kind: ChatKind::Dm,
            id: owner_open_id.clone(),
            name: None,
        };
        let card = kind.card(&bot_name, token.clone());
        let mid = api
            .send_card(&place, None, &card)
            .await
            .map_err(|e| api.format_availability_error(&e.to_string()))?;
        let sent_at = now_ms();
        let expires_at = sent_at + VERIFY_TTL_MS;
        let last_verified_at = self.last_verified_at();
        {
            let mut rt = self.lock_rt();
            rt.pending_verifies.retain(|_, v| v.expires_at > sent_at || v.confirmed_at.is_some());
            rt.pending_verifies.insert(
                token.clone(),
                PendingVerifyPing {
                    kind,
                    ping_id: ping_id.clone(),
                    owner_open_id,
                    message_id: mid.clone(),
                    bot_name,
                    sent_at,
                    expires_at,
                    confirmed_at: None,
                    confirmed_by: None,
                },
            );
        }
        Ok(FeishuVerifyPingView {
            ping_id: Some(ping_id),
            message_id: Some(mid),
            status: "sent".into(),
            sent_at: Some(sent_at),
            expires_at: Some(expires_at),
            confirmed_at: None,
            confirmed_by: None,
            last_verified_at,
        })
    }

    /// 个人机器人是否已启用并绑定本人，可用于转发桌面通知。
    pub fn can_notify_owner(&self) -> bool {
        let s = self.lock_store();
        let get = |k: &str| s.meta_get(k).ok().flatten().unwrap_or_default();
        get(META_BOT_ENABLED) == "1" && !get(META_BOT_OWNER_OPEN_ID).trim().is_empty()
    }

    /// 给绑定的本人私聊发送一张只读通知卡。
    pub async fn send_notice(&self, title: &str, markdown: &str) -> Result<(), String> {
        let api = self.build_api_for_check()?;
        let id = self
            .lock_store()
            .meta_get(META_BOT_OWNER_OPEN_ID)
            .map_err(|e| e.to_string())?
            .filter(|s| !s.trim().is_empty())
            .ok_or("尚未绑定个人飞书账号")?;
        let card = devpulse_feishu::card::CardOut {
            title: Some(title.into()),
            template: devpulse_feishu::card::CardTemplate::Blue,
            markdown: markdown.into(),
            buttons: Vec::new(),
            muted: false,
        };
        api.send_card(&ChatPlace { kind: ChatKind::Dm, id, name: None }, None, &card)
            .await
            .map(|_| ())
            .map_err(|e| api.format_availability_error(&e.to_string()))
    }

    /// 查询个人版双向验证卡片回执状态。
    pub fn verify_ping_status(&self, ping_id: Option<&str>) -> FeishuVerifyPingView {
        let now = now_ms();
        let last_verified_at = self.last_verified_at();
        let rt = self.lock_rt();
        let found = if let Some(pid) = ping_id.filter(|s| !s.trim().is_empty()) {
            rt.pending_verifies.values().find(|v| v.ping_id == pid)
        } else {
            rt.pending_verifies.values().max_by_key(|v| v.sent_at)
        };
        if let Some(p) = found {
            let status = if p.confirmed_at.is_some() {
                "confirmed"
            } else if p.expires_at <= now {
                "expired"
            } else {
                "sent"
            };
            return FeishuVerifyPingView {
                ping_id: Some(p.ping_id.clone()),
                message_id: Some(p.message_id.clone()),
                status: status.into(),
                sent_at: Some(p.sent_at),
                expires_at: Some(p.expires_at),
                confirmed_at: p.confirmed_at,
                confirmed_by: p.confirmed_by.clone(),
                last_verified_at,
            };
        }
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
    }

    fn lock_store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.engine.store().lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_rt(&self) -> std::sync::MutexGuard<'_, BotRuntime> {
        self.rt.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn status(&self) -> BotStatusSnapshot {
        self.lock_rt().status_rx.borrow().clone()
    }

    pub fn config_view(&self) -> Result<FeishuBotConfigView, String> {
        let (enabled, app_id, brand, owner_open_id, owner_name, default_project_id, allow_others) = {
            let s = self.lock_store();
            let enabled = s.meta_get(META_BOT_ENABLED).map_err(|e| e.to_string())?.as_deref() == Some("1");
            let app_id = s.meta_get(META_BOT_APP_ID).map_err(|e| e.to_string())?.unwrap_or_default();
            let brand = s
                .meta_get(META_BOT_BRAND)
                .map_err(|e| e.to_string())?
                .as_deref()
                .map(Brand::parse)
                .unwrap_or_default();
            let owner_open_id = s.meta_get(META_BOT_OWNER_OPEN_ID).map_err(|e| e.to_string())?;
            let owner_name = s.meta_get(META_BOT_OWNER_NAME).map_err(|e| e.to_string())?;
            let default_project_id = s.meta_get(META_BOT_DEFAULT_PROJECT).map_err(|e| e.to_string())?;
            let allow_others = s.meta_get(META_BOT_ALLOW_OTHERS).map_err(|e| e.to_string())?.as_deref() == Some("1");
            (enabled, app_id, brand, owner_open_id, owner_name, default_project_id, allow_others)
        };
        let sec = self.vault.load().unwrap_or_default();
        let has_app_secret = sec.bot_app_secret.as_deref().is_some_and(|v| !v.is_empty());

        let (status, pairing) = {
            let rt = self.lock_rt();
            let p = rt.pairing.as_ref().filter(|p| p.expires_at > now_ms() && p.failures < 5).map(|p| {
                PairingCodeView {
                    code: p.code.clone(),
                    expires_at: p.expires_at,
                    command_hint: format!("pair {}", p.code),
                }
            });
            (rt.status_rx.borrow().clone(), p)
        };

        Ok(FeishuBotConfigView {
            enabled,
            app_id,
            has_app_secret,
            brand,
            owner_open_id,
            owner_name,
            default_project_id,
            allow_others,
            storage_backend: self.vault.backend_name().to_string(),
            status,
            pairing,
            manual_guide: manual_setup_guide(AppProfile::Personal),
        })
    }

    pub fn save_config(self: &Arc<Self>, req: SaveFeishuBotConfig) -> Result<FeishuBotConfigView, String> {
        let mut restart_needed = false;
        if req.clear_secret {
            single_app::before_bot_change(self.engine.store(), &self.vault, None)?;
        } else if let Some(next) = req.app_id.as_deref().filter(|_| !req.reuse_doc_app) {
            single_app::before_bot_change(self.engine.store(), &self.vault, Some(next))?;
        }

        if req.reuse_doc_app {
            let doc_app_id = self
                .lock_store()
                .meta_get(META_DOC_APP_ID)
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            let sec = self.vault.load()?;
            let doc_secret = sec
                .app_secret
                .clone()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "尚未在上方配置飞书文档自建应用的 App Secret".to_string())?;
            if doc_app_id.trim().is_empty() {
                return Err("尚未在上方配置飞书文档自建应用的 App ID".into());
            }
            {
                let mut s = self.lock_store();
                let (brand, identity) = single_app::doc_app_profile(&s)?;
                let mut set = |k: &str, v: Option<&str>| s.meta_set(k, v).map_err(|e| e.to_string());
                set(META_BOT_APP_ID, Some(doc_app_id.trim()))?;
                set(META_BOT_BRAND, Some(brand.as_str()))?;
                set(META_BOT_VERIFIED_AT, None)?;
                // 换了应用，原机器人里的主人标识不再有效；同一应用授权过的身份可以直接沿用
                set(META_BOT_OWNER_OPEN_ID, identity.as_ref().map(|i| i.open_id.as_str()))?;
                set(META_BOT_OWNER_NAME, identity.as_ref().map(|i| i.name.as_str()))?;
            }
            self.vault.update(|s| {
                s.bot_app_secret = Some(doc_secret);
            })?;
            restart_needed = true;
        }

        {
            let mut s = self.lock_store();
            if let Some(en) = req.enabled {
                s.meta_set(META_BOT_ENABLED, Some(if en { "1" } else { "0" }))
                    .map_err(|e| e.to_string())?;
                restart_needed = true;
            }
            if req.clear_secret {
                // 移除机器人：App ID 与只在该应用内有效的主人标识一并清空
                for k in [META_BOT_APP_ID, META_BOT_OWNER_OPEN_ID, META_BOT_OWNER_NAME, META_BOT_VERIFIED_AT] {
                    s.meta_set(k, None).map_err(|e| e.to_string())?;
                }
            } else if let Some(ref aid) = req.app_id {
                let clean = aid.trim();
                if s.meta_get(META_BOT_APP_ID).map_err(|e| e.to_string())?.is_some_and(|old| old != clean) {
                    for k in [META_BOT_OWNER_OPEN_ID, META_BOT_OWNER_NAME, META_BOT_VERIFIED_AT] {
                        s.meta_set(k, None).map_err(|e| e.to_string())?;
                    }
                }
                s.meta_set(META_BOT_APP_ID, (!clean.is_empty()).then_some(clean))
                    .map_err(|e| e.to_string())?;
                restart_needed = true;
            }
            if let Some(brand) = req.brand.filter(|_| !req.reuse_doc_app) {
                s.meta_set(META_BOT_BRAND, Some(brand.as_str()))
                    .map_err(|e| e.to_string())?;
                restart_needed = true;
            }
            if let Some(def_proj) = req.default_project_id {
                let val = def_proj.as_deref().map(str::trim).filter(|v| !v.is_empty());
                s.meta_set(META_BOT_DEFAULT_PROJECT, val)
                    .map_err(|e| e.to_string())?;
            }
            if let Some(allow) = req.allow_others {
                s.meta_set(META_BOT_ALLOW_OTHERS, Some(if allow { "1" } else { "0" }))
                    .map_err(|e| e.to_string())?;
            }
        }

        if req.clear_secret {
            self.vault.update(|s| {
                s.bot_app_secret = None;
            })?;
            restart_needed = true;
        } else if let Some(sec) = req.app_secret.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let same_app = {
                let s = self.lock_store();
                let bot_id = s.meta_get(META_BOT_APP_ID).map_err(|e| e.to_string())?;
                bot_id.is_some() && bot_id == s.meta_get(META_DOC_APP_ID).map_err(|e| e.to_string())?
            };
            self.vault.update(|s| {
                s.bot_app_secret = Some(sec.to_string());
                if same_app {
                    s.app_secret = Some(sec.to_string());
                }
            })?;
            restart_needed = true;
        }
        single_app::reconcile(self.engine.store(), &self.vault)?;

        if restart_needed {
            self.sync_connection();
        }
        self.config_view()
    }

    /// 发起扫码一步创建飞书自建应用（国内飞书默认，国际 Lark 扫码后自动切端）。
    pub async fn begin_qr_register(
        &self,
        brand: Option<Brand>,
        app_name: Option<String>,
        app_desc: Option<String>,
    ) -> Result<RegistrationView, String> {
        let cfg = RegisterConfig {
            profile: AppProfile::Personal,
            brand: brand.unwrap_or(Brand::Feishu),
            accounts_base: None,
            name: app_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("DevPulse 个人派活助手")
                .to_string(),
            desc: app_desc
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("DevPulse 本地飞书长连接派活与卡片回复机器人")
                .to_string(),
        };
        let sess = begin_registration(&self.http, cfg).await?;
        let view = sess.view();
        self.lock_rt().qr_session = Some(sess);
        Ok(view)
    }

    /// 轮询一次扫码创建状态；成功后自动加密保存凭据、绑定扫码人为主人并启动本机长连接。
    pub async fn poll_qr_register(self: &Arc<Self>, session_id: &str) -> Result<QrPollResponse, String> {
        let mut sess = {
            let mut rt = self.lock_rt();
            match rt.qr_session.take() {
                Some(s) if s.session_id == session_id => s,
                Some(other) => {
                    rt.qr_session = Some(other);
                    return Err("扫码会话已更换，请重新获取二维码".into());
                }
                None => return Err("没有进行中的扫码会话".into()),
            }
        };

        match poll_registration_once(&self.http, &mut sess).await {
            PollOutcome::Pending { interval_secs, brand } => {
                self.lock_rt().qr_session = Some(sess);
                Ok(QrPollResponse {
                    status: "pending".into(),
                    interval_secs: Some(interval_secs),
                    brand: Some(brand),
                    message: None,
                    config: None,
                })
            }
            PollOutcome::Completed(creds) => {
                let resolved_owner_name: Option<String> = match (
                    creds.owner_open_id.as_deref(),
                    creds.owner_name.as_deref().and_then(clean_owner_feishu_name),
                ) {
                    (_, Some(n)) => Some(n),
                    (Some(oid), None) => {
                        let tmp_api = FeishuBotApi::new(creds.app_id.clone(), creds.app_secret.clone(), creds.brand);
                        tokio::time::timeout(
                            Duration::from_secs(3),
                            tmp_api.resolve_member_name(None, oid),
                        )
                        .await
                        .ok()
                        .flatten()
                        .and_then(|s| clean_owner_feishu_name(&s))
                    }
                    (None, None) => None,
                };
                // 文档没有单独设置应用时直接共用新机器人；旧机器人仍在读文档时保留它继续读
                single_app::before_bot_change(self.engine.store(), &self.vault, Some(&creds.app_id))?;
                {
                    let mut s = self.lock_store();
                    let prev_owner_oid = s.meta_get(META_BOT_OWNER_OPEN_ID).ok().flatten();
                    let prev_owner_name = s
                        .meta_get(META_BOT_OWNER_NAME)
                        .ok()
                        .flatten()
                        .and_then(|v| clean_owner_feishu_name(&v));
                    let effective_owner_name = resolved_owner_name.or_else(|| {
                        if prev_owner_oid.is_some() && prev_owner_oid == creds.owner_open_id {
                            prev_owner_name
                        } else {
                            None
                        }
                    });
                    s.meta_set(META_BOT_APP_ID, Some(&creds.app_id))
                        .map_err(|e| e.to_string())?;
                    s.meta_set(META_BOT_BRAND, Some(creds.brand.as_str()))
                        .map_err(|e| e.to_string())?;
                    s.meta_set(META_BOT_OWNER_OPEN_ID, creds.owner_open_id.as_deref())
                        .map_err(|e| e.to_string())?;
                    s.meta_set(META_BOT_OWNER_NAME, effective_owner_name.as_deref())
                        .map_err(|e| e.to_string())?;
                    s.meta_set(META_BOT_ENABLED, Some("1"))
                        .map_err(|e| e.to_string())?;
                    s.meta_set(META_BOT_VERIFIED_AT, None).map_err(|e| e.to_string())?;
                }
                self.vault.update(|s| {
                    s.bot_app_secret = Some(creds.app_secret);
                })?;
                if let Some(ref oid) = creds.owner_open_id {
                    self.lock_rt().pending_welcome_open_id = Some(oid.clone());
                }
                self.sync_connection();
                Ok(QrPollResponse {
                    status: "completed".into(),
                    interval_secs: None,
                    brand: Some(creds.brand),
                    message: Some("机器人已创建，正在接通飞书".into()),
                    config: Some(self.config_view()?),
                })
            }
            PollOutcome::Expired => Ok(QrPollResponse {
                status: "expired".into(),
                interval_secs: None,
                brand: None,
                message: Some("二维码已过期，请重新生成".into()),
                config: None,
            }),
            PollOutcome::Denied => Ok(QrPollResponse {
                status: "denied".into(),
                interval_secs: None,
                brand: None,
                message: Some("扫码操作已取消".into()),
                config: None,
            }),
            PollOutcome::Error(msg) => Ok(QrPollResponse {
                status: "error".into(),
                interval_secs: None,
                brand: None,
                message: Some(self.vault.redact(&msg)),
                config: None,
            }),
        }
    }

    pub fn cancel_qr_register(&self) {
        self.lock_rt().qr_session = None;
    }

    /// 手动建应用路径：生成一个 6 位数字绑定口令（仅存内存，1 小时有效，输错 5 次锁定）。
    pub fn generate_pairing_code(&self) -> Result<PairingCodeView, String> {
        let mut bytes = [0u8; 4];
        getrandom::fill(&mut bytes).map_err(|e| format!("生成绑定口令失败：{e}"))?;
        let n = u32::from_le_bytes(bytes) % 1_000_000;
        let code = format!("{n:06}");
        let expires_at = now_ms() + PAIR_TTL_MS;
        self.lock_rt().pairing = Some(PairingState {
            code: code.clone(),
            expires_at,
            failures: 0,
        });
        Ok(PairingCodeView {
            command_hint: format!("pair {code}"),
            code,
            expires_at,
        })
    }

    pub fn unbind_owner(&self) -> Result<FeishuBotConfigView, String> {
        let mut s = self.lock_store();
        s.meta_set(META_BOT_OWNER_OPEN_ID, None).map_err(|e| e.to_string())?;
        s.meta_set(META_BOT_OWNER_NAME, None).map_err(|e| e.to_string())?;
        drop(s);
        self.config_view()
    }

    /// 依据当前配置启动、重启或停止本地 WebSocket 长连接。
    pub fn sync_connection(self: &Arc<Self>) {
        // 先停止旧连接
        {
            let mut rt = self.lock_rt();
            if let Some(tx) = rt.shutdown_tx.take() {
                let _ = tx.send(true);
            }
            rt.api = None;
        }

        let cfg = match self.config_view() {
            Ok(c) => c,
            Err(_) => return,
        };
        if !cfg.enabled || cfg.app_id.trim().is_empty() || !cfg.has_app_secret {
            let (tx, rx) = watch::channel(BotStatusSnapshot {
                brand: cfg.brand,
                ..Default::default()
            });
            drop(tx);
            self.lock_rt().status_rx = rx;
            self.notify_status(BotStatusSnapshot {
                brand: cfg.brand,
                ..Default::default()
            });
            return;
        }
        let Ok(sec) = self.vault.load() else { return };
        let Some(secret) = sec.bot_app_secret.clone().filter(|s| !s.is_empty()) else {
            return;
        };

        let api = FeishuBotApi::new(cfg.app_id.clone(), secret, cfg.brand);
        if let (Some(oid), Some(name)) = (cfg.owner_open_id.as_deref(), cfg.owner_name.as_deref()) {
            api.cache_user_name(oid, name);
        }

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (status_tx, status_rx) = watch::channel(BotStatusSnapshot {
            brand: cfg.brand,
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
            let mut rt = self.lock_rt();
            rt.shutdown_tx = Some(shutdown_tx);
            rt.status_rx = status_rx.clone();
            rt.api = Some(api.clone());
        }

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };

        // 监听状态变更并通知桌面 UI
        let svc_watch = Arc::clone(self);
        let mut watch_rx = status_rx;
        handle.spawn(async move {
            loop {
                let snap = watch_rx.borrow().clone();
                svc_watch.notify_status(snap);
                if watch_rx.changed().await.is_err() {
                    break;
                }
            }
        });

        let handler: Arc<dyn EventHandler> = Arc::new(LocalBotHandler {
            svc: Arc::clone(self),
            api: api.clone(),
        });
        handle.spawn(run_long_connection(api, handler, status_tx, shutdown_rx));
    }

    pub fn shutdown(&self) {
        if let Some(tx) = self.lock_rt().shutdown_tx.take() {
            let _ = tx.send(true);
        }
    }

    fn notify_status(&self, snap: BotStatusSnapshot) {
        if let Some(cb) = self.on_status.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            cb(snap);
        }
    }

    /// 桌面端点击「开始执行」确认只读分析方案时同步切换飞书侧阶段并原位更新关联卡片。
    pub fn mark_task_confirmed_from_desktop(self: &Arc<Self>, task_id: &str) {
        let update_target = {
            let mut rt = self.lock_rt();
            rt.task_phases.insert(task_id.to_string(), FeishuTaskPhase::Execution);
            let mut found: Option<(FeishuBotApi, ChatPlace, String, String, String)> = None;
            let tokens_for_task: Vec<String> = rt
                .confirm_tokens
                .iter()
                .filter(|(_, v)| v.task_id == task_id)
                .map(|(k, _)| k.clone())
                .collect();
            for tok in tokens_for_task {
                if let Some(btn) = rt.confirm_tokens.remove(&tok)
                    && found.is_none()
                    && let Some(api) = rt.api.clone()
                {
                    found = Some((
                        api,
                        btn.place.clone(),
                        btn.card_message_id.clone(),
                        btn.anchor_message_id.clone(),
                        btn.task_title.clone(),
                    ));
                    rt.active_tasks.insert(
                        task_id.to_string(),
                        ActiveTaskContext {
                            place: btn.place,
                            anchor_message_id: btn.anchor_message_id,
                            progress_card_id: Some(btn.card_message_id),
                            latest_reply: String::new(),
                            phase: FeishuTaskPhase::Execution,
                            sender_open_id: btn.owner_open_id.unwrap_or_default(),
                        },
                    );
                }
            }
            found
        };
        if let Some((api, place, card_mid, _anchor, title)) = update_target {
            tokio::spawn(async move {
                let card = CardOut {
                    title: Some(format!("执行中 · {title}")),
                    template: CardTemplate::Blue,
                    markdown: "已在 DevPulse 桌面端确认方案，正在本机隔离工作区执行代码修改与验证…".into(),
                    ..Default::default()
                };
                let _ = api.update_card(&place, &card_mid, &card).await;
            });
        }
    }

    /// 桌面端在只读分析阶段手动停止任务时，同步撤掉飞书分析卡片按钮并更新为已取消。
    pub fn mark_task_stopped_from_desktop(self: &Arc<Self>, task_id: &str) {
        let update_target = {
            let mut rt = self.lock_rt();
            rt.active_tasks.remove(task_id);
            let mut found: Option<(FeishuBotApi, PendingConfirmButton)> = None;
            let tokens_for_task: Vec<String> = rt
                .confirm_tokens
                .iter()
                .filter(|(_, v)| v.task_id == task_id)
                .map(|(k, _)| k.clone())
                .collect();
            for tok in tokens_for_task {
                if let Some(btn) = rt.confirm_tokens.remove(&tok)
                    && found.is_none()
                    && let Some(api) = rt.api.clone()
                {
                    found = Some((api, btn));
                }
            }
            found
        };
        if let Some((api, btn)) = update_target {
            tokio::spawn(async move {
                let stopped = task_result_card(
                    "cancelled",
                    &btn.task_title,
                    btn.project_name.as_deref(),
                    btn.branch.as_deref(),
                    btn.agent.as_deref(),
                    &btn.summary,
                );
                let _ = api.update_card(&btn.place, &btn.card_message_id, &stopped).await;
            });
        }
    }

    /// 挂接 `Engine` 事件流：把飞书派发任务的审批请求、只读分析结果与完成/失败/已停止回复自动以卡片发回飞书。
    pub fn on_engine_event(self: &Arc<Self>, event: &EngineEvent) {
        match event {
            EngineEvent::ItemAppended { task_id, item } => {
                if item.kind == ItemKind::AgentMessage {
                    if let Some(text) = item.payload.get("text").and_then(Value::as_str)
                        && !text.trim().is_empty()
                    {
                        let mut rt = self.lock_rt();
                        if let Some(ctx) = rt.active_tasks.get_mut(task_id) {
                            ctx.latest_reply = text.to_string();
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
                    let (api, place, anchor, owner_open_id) = {
                        let rt = self.lock_rt();
                        let Some(ctx) = rt.active_tasks.get(task_id) else {
                            return;
                        };
                        let Some(api) = rt.api.clone() else {
                            return;
                        };
                        let owner = self
                            .lock_store()
                            .meta_get(META_BOT_OWNER_OPEN_ID)
                            .ok()
                            .flatten();
                        (api, ctx.place.clone(), ctx.anchor_message_id.clone(), owner)
                    };
                    let task_title = self
                        .lock_store()
                        .get_task(task_id)
                        .map(|t| t.title)
                        .unwrap_or_else(|_| "DevPulse 任务".into());
                    let action_desc = describe_approval(&item.payload);
                    let allow_tok = random_token("apv");
                    let deny_tok = random_token("dny");
                    let card = approval_card(&task_title, &action_desc, allow_tok.clone(), deny_tok.clone());
                    let svc = Arc::clone(self);
                    let tid = task_id.clone();
                    tokio::spawn(async move {
                        if let Ok(card_mid) = api.send_card(&place, Some(&anchor), &card).await {
                            let mut rt = svc.lock_rt();
                            rt.card_tasks.insert(card_mid.clone(), tid.clone());
                            rt.approval_tokens.insert(
                                allow_tok,
                                PendingApprovalButton {
                                    approval_id: approval_id.clone(),
                                    task_id: tid.clone(),
                                    task_title: task_title.clone(),
                                    action_desc: action_desc.clone(),
                                    decision: "accept",
                                    owner_open_id: owner_open_id.clone(),
                                    place: place.clone(),
                                    card_message_id: card_mid.clone(),
                                },
                            );
                            rt.approval_tokens.insert(
                                deny_tok,
                                PendingApprovalButton {
                                    approval_id,
                                    task_id: tid,
                                    task_title,
                                    action_desc,
                                    decision: "decline",
                                    owner_open_id,
                                    place,
                                    card_message_id: card_mid,
                                },
                            );
                        }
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
                let (api, ctx, owner_open_id) = {
                    let mut rt = self.lock_rt();
                    let Some(ctx) = rt.active_tasks.remove(task_id) else {
                        return;
                    };
                    let Some(api) = rt.api.clone() else {
                        return;
                    };
                    // 清理该任务残留的审批按钮令牌
                    rt.approval_tokens.retain(|_, v| v.task_id != *task_id);
                    rt.confirm_tokens.retain(|_, v| v.task_id != *task_id);
                    let owner = self
                        .lock_store()
                        .meta_get(META_BOT_OWNER_OPEN_ID)
                        .ok()
                        .flatten();
                    (api, ctx, owner)
                };

                let (task_title, project_name, branch, agent, fallback_reply) = {
                    let s = self.lock_store();
                    let detail = s.task_detail(task_id).ok();
                    let task_title = detail
                        .as_ref()
                        .map(|d| d.task.title.clone())
                        .unwrap_or_else(|| "DevPulse 任务".into());
                    let project_name = detail
                        .as_ref()
                        .and_then(|d| d.task.project_id.as_deref())
                        .and_then(|pid| s.get_project(pid).ok())
                        .map(|p| p.project.name);
                    let sess = detail.as_ref().and_then(|d| d.sessions.last());
                    let branch = sess.and_then(|x| x.branch.clone());
                    let agent = sess.map(|x| x.engine.clone());
                    let last_msg = detail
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
                    (task_title, project_name, branch, agent, last_msg)
                };

                let summary = if !ctx.latest_reply.trim().is_empty() {
                    ctx.latest_reply
                } else if !fallback_reply.trim().is_empty() {
                    fallback_reply
                } else if let Some(ref fm) = turn.failure_message {
                    format!("错误信息：{fm}")
                } else {
                    String::new()
                };

                let svc = Arc::clone(self);
                let tid = task_id.clone();

                // 只读分析完成（或达到 40 次只读工具上限停下）：发出确认卡片并附「开始执行」按钮，保留已有线索
                let is_readonly_limit_pause = turn.status == TurnStatus::Interrupted
                    && turn.failure_kind.as_deref() == Some("guardrail_readonly_limit");
                if (turn.status == TurnStatus::Completed || is_readonly_limit_pause)
                    && ctx.phase == FeishuTaskPhase::Analysis
                {
                    let exec_tok = random_token("exec");
                    let cancel_tok = random_token("can");
                    let summary = if is_readonly_limit_pause {
                        let note = turn
                            .failure_message
                            .as_deref()
                            .unwrap_or("只读分析已达到调用上限，已自动停止并保留已有分析线索");
                        if summary.trim().is_empty() {
                            format!("⚠️ {note}。\n\n请直接回复补充排查范围，或点击下方按钮决定后续操作。")
                        } else {
                            format!("⚠️ {note}。\n\n{summary}")
                        }
                    } else {
                        summary
                    };
                    let needs_info = is_readonly_limit_pause || analysis_needs_more_info(&summary);
                    let card = analysis_result_card(
                        &task_title,
                        project_name.as_deref(),
                        branch.as_deref(),
                        agent.as_deref(),
                        &summary,
                        needs_info,
                        exec_tok.clone(),
                        cancel_tok.clone(),
                    );
                    tokio::spawn(async move {
                        let card_mid = if card.markdown.len() <= devpulse_feishu::card::MAX_CARD_MARKDOWN_BYTES
                            && let Some(ref existing_mid) = ctx.progress_card_id
                            && api.update_card(&ctx.place, existing_mid, &card).await.is_ok()
                        {
                            Some(existing_mid.clone())
                        } else {
                            api.send_card(&ctx.place, Some(&ctx.anchor_message_id), &card).await.ok()
                        };
                        if let Some(mid) = card_mid {
                            let mut rt = svc.lock_rt();
                            let task_sender = rt
                                .task_senders
                                .get(&tid)
                                .cloned()
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| ctx.sender_open_id.clone());
                            rt.card_tasks.insert(mid.clone(), tid.clone());
                            rt.confirm_tokens.insert(
                                exec_tok,
                                PendingConfirmButton {
                                    task_id: tid.clone(),
                                    task_title: task_title.clone(),
                                    project_name: project_name.clone(),
                                    branch: branch.clone(),
                                    agent: agent.clone(),
                                    summary: summary.clone(),
                                    action: "execute",
                                    owner_open_id: owner_open_id.clone(),
                                    sender_open_id: task_sender.clone(),
                                    place: ctx.place.clone(),
                                    anchor_message_id: ctx.anchor_message_id.clone(),
                                    card_message_id: mid.clone(),
                                },
                            );
                            rt.confirm_tokens.insert(
                                cancel_tok,
                                PendingConfirmButton {
                                    task_id: tid,
                                    task_title,
                                    project_name,
                                    branch,
                                    agent,
                                    summary,
                                    action: "cancel",
                                    owner_open_id,
                                    sender_open_id: task_sender,
                                    place: ctx.place,
                                    anchor_message_id: ctx.anchor_message_id,
                                    card_message_id: mid,
                                },
                            );
                        }
                    });
                    return;
                }

                // 无进展熔断暂停：发橙色询问卡片，说明打转原因并等待用户补充思路或停止
                let card = if turn.status == TurnStatus::Interrupted
                    && turn.failure_kind.as_deref() == Some("guardrail_stall")
                {
                    let reason = turn
                        .failure_message
                        .as_deref()
                        .unwrap_or("检测到可能陷入无进展循环");
                    let mut md = format!("⚠️ **{reason}**\n\n已暂停执行并等待你的确认：请直接回复补充思路/指示，或在桌面端停止任务。");
                    if !summary.trim().is_empty() {
                        md.push_str("\n\n**暂停前已有进展：**\n");
                        md.push_str(&summary);
                    }
                    CardOut {
                        title: Some(format!("已暂停 · 等待确认 · {task_title}")),
                        template: CardTemplate::Orange,
                        markdown: md,
                        ..Default::default()
                    }
                } else {
                    task_result_card(
                        turn.status.as_str(),
                        &task_title,
                        project_name.as_deref(),
                        branch.as_deref(),
                        agent.as_deref(),
                        &summary,
                    )
                };
                tokio::spawn(async move {
                    if card.markdown.len() <= devpulse_feishu::card::MAX_CARD_MARKDOWN_BYTES
                        && let Some(ref existing_mid) = ctx.progress_card_id
                        && api.update_card(&ctx.place, existing_mid, &card).await.is_ok()
                    {
                        svc.lock_rt().card_tasks.insert(existing_mid.clone(), tid);
                        return;
                    }
                    if let Ok(mid) = api.send_card(&ctx.place, Some(&ctx.anchor_message_id), &card).await {
                        svc.lock_rt().card_tasks.insert(mid, tid);
                    }
                });
            }
            EngineEvent::TaskUpdated { task } if task.status == TaskStatus::Stopped => {
                // 准备期（尚无回合）即被停止时无 TurnUpdated，兜底同步刷新个人飞书卡片为已停止
                let update_target = {
                    let mut rt = self.lock_rt();
                    let ctx = rt.active_tasks.remove(&task.id);
                    rt.approval_tokens.retain(|_, v| v.task_id != task.id);
                    rt.confirm_tokens.retain(|_, v| v.task_id != task.id);
                    ctx.and_then(|c| rt.api.clone().map(|api| (api, c)))
                };
                if let Some((api, ctx)) = update_target {
                    let title = task.title.clone();
                    let tid = task.id.clone();
                    let svc = Arc::clone(self);
                    let card = task_result_card("cancelled", &title, None, None, None, "任务已停止。");
                    tokio::spawn(async move {
                        if let Some(ref existing_mid) = ctx.progress_card_id
                            && api.update_card(&ctx.place, existing_mid, &card).await.is_ok()
                        {
                            svc.lock_rt().card_tasks.insert(existing_mid.clone(), tid);
                            return;
                        }
                        if let Ok(mid) = api.send_card(&ctx.place, Some(&ctx.anchor_message_id), &card).await {
                            svc.lock_rt().card_tasks.insert(mid, tid);
                        }
                    });
                }
            }
            _ => {}
        }
    }

    async fn handle_message(&self, api: &FeishuBotApi, msg: InboundMessage) {
        if msg.from_self {
            return;
        }
        if now_ms().saturating_sub(msg.create_time_ms) > MAX_EVENT_AGE_MS {
            return;
        }
        {
            let mut rt = self.lock_rt();
            if (!msg.event_id.is_empty() && !rt.mark_seen(&msg.event_id))
                || !rt.mark_seen(&msg.message_id)
            {
                return;
            }
        }

        // 群聊仅在 @机器人 或引用回复机器人卡片时受理
        if msg.place.kind == ChatKind::Group && !msg.mentions_bot && !msg.reply_to_bot {
            return;
        }

        let cmd = parse_bot_command(&msg.text);
        if let BotCommand::Pair(code) = cmd {
            if msg.place.kind != ChatKind::Dm {
                return;
            }
            self.handle_pair(api, &msg, &code).await;
            return;
        }

        let cfg = match self.config_view() {
            Ok(c) => c,
            Err(_) => return,
        };

        // 权限校验：未绑定主人时提示认领；已绑定主人且未放开他人时仅允许主人
        match cfg.owner_open_id.as_deref() {
            None => {
                let card = CardOut {
                    title: Some("尚未绑定应用主人".into()),
                    template: CardTemplate::Orange,
                    markdown: "请先在 DevPulse 桌面端「设置 → 飞书」获取 6 位绑定口令，并在单聊回复 `pair <6位口令>` 完成绑定。".into(),
                    ..Default::default()
                };
                let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
                return;
            }
            Some(owner) if owner != msg.sender_open_id && !cfg.allow_others => {
                let card = CardOut {
                    title: Some("无权派发任务".into()),
                    template: CardTemplate::Grey,
                    markdown: "当前机器人仅允许已绑定的应用主人派活。如需允许群内同事派活，请在 DevPulse「设置 → 飞书」开启「允许其他成员派活」。".into(),
                    muted: true,
                    ..Default::default()
                };
                let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
                return;
            }
            _ => {}
        }

        match cmd {
            BotCommand::Help => {
                let card = CardOut {
                    title: Some("DevPulse 飞书派活指南".into()),
                    template: CardTemplate::Blue,
                    markdown: [
                        "- **直接发消息 / 群里 @机器人**：自动派活到本机 DevPulse，默认先只读分析定位，完成后以确认卡片回复",
                        "- **指定项目**：`#项目名 任务描述` 或 `/project 项目名 任务描述`",
                        "- **开新任务**：`/new 任务描述`（不续接当前聊天的旧任务）",
                        "- **引用回复机器人卡片**：应用主人与原发起同事（需开启「允许其他成员派活」）可追问/补充；非应用主人仅限只读分析，不可通过引用触发代码修改，无关路人引用一律拦截",
                        "- **按钮权限**：`[开始执行]` 仅应用主人可点；`[停止 / 取消]` 允许应用主人与原发起同事点击",
                        "- **查询与控制**：`/projects` 查看本机项目 · `/tasks` 查看最近任务 · `/stop` 停止当前任务",
                    ]
                    .join("\n"),
                    ..Default::default()
                };
                let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
            }
            BotCommand::Projects => {
                let projects = self.lock_store().list_projects().unwrap_or_default();
                let body = if projects.is_empty() {
                    "本机尚未添加项目（发消息将自动以临时会话运行）。".into()
                } else {
                    projects
                        .iter()
                        .map(|p| {
                            let mark = if cfg.default_project_id.as_deref() == Some(p.project.id.as_str()) {
                                "（默认）"
                            } else {
                                ""
                            };
                            format!("- **{}**{mark}", p.project.name)
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                let card = CardOut {
                    title: Some("本机可用项目".into()),
                    template: CardTemplate::Blue,
                    markdown: format!("{body}\n\n<font color='grey'>派活时可用 `#项目名 任务描述` 指定项目。</font>"),
                    ..Default::default()
                };
                let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
            }
            BotCommand::Tasks => {
                let tasks = self.lock_store().list_tasks().unwrap_or_default();
                let body = if tasks.is_empty() {
                    "暂无任务记录。".into()
                } else {
                    tasks
                        .iter()
                        .filter(|t| t.archived_at.is_none())
                        .take(8)
                        .map(|t| {
                            let st = match t.status {
                                TaskStatus::Active => "进行中",
                                TaskStatus::Attention => "待处理",
                                TaskStatus::Stopped => "已停止",
                                TaskStatus::Done => "已完成",
                            };
                            format!("- [{st}] {}", t.title)
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                let card = CardOut {
                    title: Some("最近任务".into()),
                    template: CardTemplate::Blue,
                    markdown: body,
                    ..Default::default()
                };
                let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
            }
            BotCommand::Stop => {
                let task_id = {
                    let rt = self.lock_rt();
                    msg.parent_id
                        .as_deref()
                        .and_then(|pid| rt.card_tasks.get(pid).cloned())
                        .or_else(|| rt.place_tasks.get(&msg.place.id).cloned())
                };
                let card = if let Some(tid) = task_id {
                    match self.engine.interrupt(&tid).await {
                        Ok(()) => CardOut {
                            title: Some("已发送停止信号".into()),
                            template: CardTemplate::Grey,
                            markdown: "正在中止当前任务回合。".into(),
                            muted: true,
                            ..Default::default()
                        },
                        Err(e) => CardOut {
                            title: Some("停止失败".into()),
                            template: CardTemplate::Red,
                            markdown: e.to_string(),
                            ..Default::default()
                        },
                    }
                } else {
                    CardOut {
                        title: Some("没有可停止的任务".into()),
                        template: CardTemplate::Grey,
                        markdown: "当前聊天没有关联中的任务。".into(),
                        muted: true,
                        ..Default::default()
                    }
                };
                let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
            }
            BotCommand::Dispatch { project_hint, force_new, prompt } => {
                if prompt.trim().is_empty() {
                    let card = CardOut {
                        title: Some("请输入任务内容".into()),
                        template: CardTemplate::Grey,
                        markdown: "发送 `/help` 查看飞书派活指令示例。".into(),
                        muted: true,
                        ..Default::default()
                    };
                    let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
                    return;
                }
                // 立即加 GLANCE 👀 表情回应
                let _ = api.add_glance_reaction(&msg.message_id).await;
                self.dispatch_to_engine(api, &msg, &cfg, project_hint.as_deref(), force_new, &prompt)
                    .await;
            }
            BotCommand::Pair(_) => {}
        }
    }

    async fn handle_pair(&self, api: &FeishuBotApi, msg: &InboundMessage, code: &str) {
        let outcome = {
            let mut rt = self.lock_rt();
            match rt.pairing.as_mut() {
                None => Err("当前没有有效的绑定口令，请在 DevPulse「设置 → 飞书」获取绑定口令。".into()),
                Some(p) if now_ms() > p.expires_at => {
                    rt.pairing = None;
                    Err("绑定口令已过期，请在桌面端重新获取。".into())
                }
                Some(p) if p.failures >= 5 => {
                    Err("绑定口令已因多次输入错误被锁定，请在桌面端重新获取。".into())
                }
                Some(p) if p.code == code.trim() => {
                    rt.pairing = None;
                    Ok(())
                }
                Some(p) => {
                    p.failures += 1;
                    Err(format!("绑定口令不正确（剩余 {} 次尝试机会）。", 5u32.saturating_sub(p.failures)))
                }
            }
        };

        match outcome {
            Ok(()) => {
                let group_chat = (msg.place.kind == ChatKind::Group).then_some(msg.place.id.as_str());
                let resolved_name = msg
                    .sender_name
                    .as_deref()
                    .and_then(clean_owner_feishu_name);
                let resolved_name = match resolved_name {
                    Some(n) => Some(n),
                    None => api
                        .resolve_member_name(group_chat, &msg.sender_open_id)
                        .await
                        .and_then(|s| clean_owner_feishu_name(&s)),
                };
                {
                    let mut s = self.lock_store();
                    let prev_oid = s.meta_get(META_BOT_OWNER_OPEN_ID).ok().flatten();
                    let prev_name = s
                        .meta_get(META_BOT_OWNER_NAME)
                        .ok()
                        .flatten()
                        .and_then(|v| clean_owner_feishu_name(&v));
                    let effective_name = resolved_name.or_else(|| {
                        if prev_oid.as_deref() == Some(msg.sender_open_id.as_str()) {
                            prev_name
                        } else {
                            None
                        }
                    });
                    let _ = s.meta_set(META_BOT_OWNER_OPEN_ID, Some(&msg.sender_open_id));
                    let _ = s.meta_set(META_BOT_OWNER_NAME, effective_name.as_deref());
                }
                let card = CardOut {
                    title: Some("认领成功".into()),
                    template: CardTemplate::Green,
                    markdown: "已将你绑定为 DevPulse 飞书派活主人！现在可以直接单聊发消息，或在群里 `@我` 派活。发送 `/help` 查看快捷指令。".into(),
                    ..Default::default()
                };
                let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
            }
            Err(err_msg) => {
                let card = CardOut {
                    title: Some("认领未通过".into()),
                    template: CardTemplate::Orange,
                    markdown: err_msg,
                    ..Default::default()
                };
                let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
            }
        }
    }

    async fn dispatch_to_engine(
        &self,
        api: &FeishuBotApi,
        msg: &InboundMessage,
        cfg: &FeishuBotConfigView,
        project_hint: Option<&str>,
        force_new: bool,
        prompt: &str,
    ) {
        let sender_label = msg
            .sender_name
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("飞书用户");
        let place_prefix = match msg.place.kind {
            ChatKind::Dm => format!("[飞书单聊 · 来自 {sender_label}]"),
            ChatKind::Group => {
                let gname = msg.place.name.as_deref().filter(|s| !s.is_empty()).unwrap_or("飞书群");
                format!("[飞书群「{gname}」· 来自 {sender_label}]")
            }
        };
        let is_owner = cfg.owner_open_id.as_deref() == Some(msg.sender_open_id.as_str());
        let direct_exec = is_owner && is_direct_execute_prompt(prompt);
        let clean_prompt = if is_direct_execute_prompt(prompt) {
            let stripped = strip_direct_execute_prefix(prompt);
            if stripped.is_empty() { prompt.to_string() } else { stripped }
        } else {
            prompt.to_string()
        };
        let enriched_prompt = format!("{place_prefix}\n{clean_prompt}");

        // 1. 判断是否续接既有任务（优先引用回复的卡片任务，其次本聊天的最近未归档任务）
        let quoted_card_task = if !force_new {
            msg.parent_id.as_deref().and_then(|pid| self.lock_rt().card_tasks.get(pid).cloned())
        } else {
            None
        };
        if let Some(ref tid) = quoted_card_task {
            let is_task_sender = self
                .lock_rt()
                .task_senders
                .get(tid)
                .is_some_and(|s| !s.is_empty() && s == &msg.sender_open_id);
            if !is_owner && !is_task_sender {
                let card = CardOut {
                    title: Some("无权引用补充此任务".into()),
                    template: CardTemplate::Grey,
                    markdown: "仅应用主人或该任务原发起人可引用回复此卡片。".into(),
                    muted: true,
                    ..Default::default()
                };
                let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
                return;
            }
        }
        let reuse_task_id = if !force_new && project_hint.is_none() {
            let candidate = quoted_card_task.or_else(|| {
                let rt = self.lock_rt();
                rt.place_tasks.get(&msg.place.id).cloned().filter(|tid| {
                    is_owner
                        || rt
                            .task_senders
                            .get(tid)
                            .is_some_and(|s| !s.is_empty() && s == &msg.sender_open_id)
                })
            });
            candidate.filter(|tid| {
                self.lock_store()
                    .get_task(tid)
                    .is_ok_and(|t| t.archived_at.is_none())
            })
        } else {
            None
        };

        if let Some(tid) = reuse_task_id {
            let prev = self.lock_rt().task_phases.get(&tid).copied().unwrap_or(FeishuTaskPhase::Analysis);
            // 非应用主人绝不可将任务推进到 Execution 写代码阶段，也不得向已处于 Execution 的会话注入
            if !is_owner && prev == FeishuTaskPhase::Execution {
                let card = CardOut {
                    title: Some("执行中仅限应用主人操作".into()),
                    template: CardTemplate::Grey,
                    markdown: "该任务已进入本机改代码阶段，仅应用主人可继续纠偏或确认操作。".into(),
                    muted: true,
                    ..Default::default()
                };
                let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
                return;
            }
            let current_engine = self
                .lock_store()
                .current_session(&tid)
                .ok()
                .map(|s| s.engine);
            let readiness = self
                .engine
                .inspect_agent_readiness(current_engine.as_deref(), false)
                .await;
            let chosen_agent = if readiness.selected_ready {
                readiness.selected_agent.clone()
            } else {
                readiness.recommended_agent.clone()
            };
            let Some(chosen_agent) = chosen_agent else {
                let task_title = self
                    .lock_store()
                    .get_task(&tid)
                    .map(|t| t.title)
                    .unwrap_or_else(|_| make_task_title(&clean_prompt));
                let card = need_agent_card(&task_title, cfg.owner_name.as_deref(), &readiness.summary);
                let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
                self.engine.emit_public(EngineEvent::AgentSetupRequired {
                    source: "feishu_personal".into(),
                    title: task_title,
                    reason: readiness.summary,
                    capsule_no: None,
                    dispatch_id: None,
                    installed_unready: readiness.installed_unready.into_iter().map(|a| a.name).collect(),
                });
                return;
            };
            let phase = if is_owner && (prev == FeishuTaskPhase::Execution || is_confirm_execute_reply(&clean_prompt)) {
                FeishuTaskPhase::Execution
            } else {
                FeishuTaskPhase::Analysis
            };
            let read_only = phase == FeishuTaskPhase::Analysis;
            let progress_card = CardOut {
                title: Some(if read_only { "只读分析中 · 续接任务".into() } else { "执行中 · 续接任务".into() }),
                template: CardTemplate::Blue,
                markdown: if read_only {
                    "已收到补充信息，正在本机只读分析定位（不修改任何文件）…".into()
                } else {
                    "已确认执行，正在本机工作区实施修改与验证…".into()
                },
                ..Default::default()
            };
            let progress_card_id = api.send_card(&msg.place, Some(&msg.message_id), &progress_card).await.ok();
            {
                let mut rt = self.lock_rt();
                rt.place_tasks.insert(msg.place.id.clone(), tid.clone());
                rt.task_phases.insert(tid.clone(), phase);
                if let Some(ref mid) = progress_card_id {
                    rt.card_tasks.insert(mid.clone(), tid.clone());
                }
                rt.active_tasks.insert(
                    tid.clone(),
                    ActiveTaskContext {
                        place: msg.place.clone(),
                        anchor_message_id: msg.message_id.clone(),
                        progress_card_id: progress_card_id.clone(),
                        latest_reply: String::new(),
                        phase,
                        sender_open_id: msg.sender_open_id.clone(),
                    },
                );
            }
            if let Err(e) = self
                .engine
                .dispatch(
                    &tid,
                    DispatchInput {
                        text: enriched_prompt,
                        intent: Some("auto".into()),
                        agent: Some(chosen_agent),
                        read_only,
                        ..Default::default()
                    },
                )
                .await
            {
                self.lock_rt().active_tasks.remove(&tid);
                let card = CardOut {
                    title: Some("派活失败".into()),
                    template: CardTemplate::Red,
                    markdown: format!("续接任务失败：{e}"),
                    ..Default::default()
                };
                if let Some(ref mid) = progress_card_id {
                    let _ = api.update_card(&msg.place, mid, &card).await;
                } else {
                    let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
                }
            }
            return;
        }

        // 2. 解析目标项目（显式 #项目名 > 默认项目 > 本机首个项目 > 临时会话）
        let projects = self.lock_store().list_projects().unwrap_or_default();
        let resolved_project = match resolve_project(&projects, project_hint, cfg.default_project_id.as_deref()) {
            Ok(p) => p,
            Err(err_msg) => {
                let card = CardOut {
                    title: Some("未匹配到项目".into()),
                    template: CardTemplate::Orange,
                    markdown: err_msg,
                    ..Default::default()
                };
                let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
                return;
            }
        };

        // 默认只读分析定位（即使是管理员/主人本人发也一样），仅在显式写明「直接修 / /fix」时直接进入执行阶段
        let phase = if direct_exec {
            FeishuTaskPhase::Execution
        } else {
            FeishuTaskPhase::Analysis
        };
        let read_only = phase == FeishuTaskPhase::Analysis;
        let task_title = make_task_title(&clean_prompt);

        // 先复用发现与登录检测确认本机存在已就绪 Agent，未就绪时不创建失败任务、先发引导卡并唤起桌面端入口
        let readiness = self.engine.inspect_agent_readiness(None, false).await;
        let Some(chosen_agent) = readiness.recommended_agent.clone() else {
            let card = need_agent_card(&task_title, cfg.owner_name.as_deref(), &readiness.summary);
            let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
            self.engine.emit_public(EngineEvent::AgentSetupRequired {
                source: "feishu_personal".into(),
                title: task_title,
                reason: readiness.summary,
                capsule_no: None,
                dispatch_id: None,
                installed_unready: readiness.installed_unready.into_iter().map(|a| a.name).collect(),
            });
            return;
        };

        let progress_card = CardOut {
            title: Some(if read_only {
                format!("只读分析中 · {task_title}")
            } else {
                format!("执行中 · {task_title}")
            }),
            template: CardTemplate::Blue,
            markdown: if read_only {
                "已受理：正在本机只读分析定位（不修改任何文件），完成后将通过卡片回报结果供确认…".into()
            } else {
                "已受理：已显式指定直接修改，正在本机隔离工作区执行中…".into()
            },
            ..Default::default()
        };
        let progress_card_id = api.send_card(&msg.place, Some(&msg.message_id), &progress_card).await.ok();

        let new_task = NewTask {
            title: Some(task_title),
            project_id: resolved_project.as_ref().map(|p| p.project.id.clone()),
            space_id: None,
            scratch: resolved_project.is_none(),
            in_place: false,
            base_ref: None,
            source: Some(devpulse_core::model::TaskSource::feishu(msg.sender_name.as_deref(), msg.place.name.as_deref())),
            engine: Some(chosen_agent.clone()),
        };

        match self
            .engine
            .create_task(
                new_task,
                DispatchInput {
                    text: enriched_prompt,
                    agent: Some(chosen_agent),
                    read_only,
                    ..Default::default()
                },
            )
            .await
        {
            Ok(detail) => {
                let tid = detail.task.id.clone();
                let mut rt = self.lock_rt();
                rt.place_tasks.insert(msg.place.id.clone(), tid.clone());
                rt.task_phases.insert(tid.clone(), phase);
                rt.task_senders.insert(tid.clone(), msg.sender_open_id.clone());
                if let Some(ref mid) = progress_card_id {
                    rt.card_tasks.insert(mid.clone(), tid.clone());
                }
                rt.active_tasks.insert(
                    tid,
                    ActiveTaskContext {
                        place: msg.place.clone(),
                        anchor_message_id: msg.message_id.clone(),
                        progress_card_id,
                        latest_reply: String::new(),
                        phase,
                        sender_open_id: msg.sender_open_id.clone(),
                    },
                );
            }
            Err(e) => {
                let card = CardOut {
                    title: Some("创建派活任务失败".into()),
                    template: CardTemplate::Red,
                    markdown: format!("{e}"),
                    ..Default::default()
                };
                if let Some(ref mid) = progress_card_id {
                    let _ = api.update_card(&msg.place, mid, &card).await;
                } else {
                    let _ = api.send_card(&msg.place, Some(&msg.message_id), &card).await;
                }
            }
        }
    }

    async fn handle_card_action(&self, api: &FeishuBotApi, action: InboundCardAction) -> Option<Value> {
        // 0. 优先检查是否为双向验证测试卡片按钮
        let verify_hit = {
            let now = now_ms();
            let mut rt = self.lock_rt();
            if let Some(item) = rt.pending_verifies.get_mut(&action.token) {
                if item.confirmed_at.is_some() {
                    let done_card = item.kind.done_card(&item.bot_name, item.confirmed_by.as_deref());
                    return Some(card_callback_response(
                        "info",
                        "已经确认过了，不用重复点",
                        Some((&done_card, &action.place)),
                    ));
                }
                if item.expires_at <= now {
                    return Some(card_callback_response("warning", "这张卡片已过期，请在 DevPulse 里重新发一张", None));
                }
                if !item.owner_open_id.is_empty() && item.owner_open_id != action.operator_open_id {
                    return Some(card_callback_response("warning", "只有绑定的本人可以点这个按钮", None));
                }
                item.confirmed_at = Some(now);
                item.confirmed_by = action.operator_name.clone();
                Some((
                    item.kind,
                    item.bot_name.clone(),
                    item.message_id.clone(),
                    item.ping_id.clone(),
                    item.sent_at,
                    item.expires_at,
                    now,
                    action.operator_name.clone(),
                ))
            } else {
                None
            }
        };
        if let Some((kind, bot_name, mid, ping_id, sent_at, expires_at, confirmed_at, confirmed_by)) = verify_hit {
            let _ = self
                .lock_store()
                .meta_set(META_BOT_VERIFIED_AT, Some(&confirmed_at.to_string()));
            // 改卡必须随回调响应返回：响应前调用 PATCH 改卡会被飞书用原卡片还原，按钮看起来没有变化。
            let done_card = kind.done_card(&bot_name, confirmed_by.as_deref());
            self.emit_verify(FeishuVerifyPingView {
                ping_id: Some(ping_id),
                message_id: Some(mid),
                status: "confirmed".into(),
                sent_at: Some(sent_at),
                expires_at: Some(expires_at),
                confirmed_at: Some(confirmed_at),
                confirmed_by,
                last_verified_at: Some(confirmed_at),
            });
            return Some(card_callback_response(
                "success",
                "已收到，DevPulse 那边已经变绿",
                Some((&done_card, &action.place)),
            ));
        }

        // 1. 优先检查是否为只读分析确认卡片的「开始执行 / 取消」按钮
        let allow_others = self
            .lock_store()
            .meta_get(META_BOT_ALLOW_OTHERS)
            .ok()
            .flatten()
            .as_deref()
            == Some("1");
        let confirm_hit = {
            let mut rt = self.lock_rt();
            if let Some(item) = rt.confirm_tokens.get(&action.token) {
                let is_owner = item
                    .owner_open_id
                    .as_deref()
                    .is_none_or(|o| o == action.operator_open_id);
                let is_sender = allow_others
                    && !item.sender_open_id.is_empty()
                    && item.sender_open_id == action.operator_open_id;
                if item.action == "execute" {
                    if !is_owner {
                        return Some(card_callback_response("warning", "仅应用主人本人可确认修改代码", None));
                    }
                } else if !is_owner && !is_sender {
                    return Some(card_callback_response("warning", "仅应用主人或该任务发起人可停止/取消", None));
                }
                let tid = item.task_id.clone();
                let chosen = rt.confirm_tokens.remove(&action.token);
                rt.confirm_tokens.retain(|_, v| v.task_id != tid);
                chosen
            } else {
                None
            }
        };
        if let Some(btn) = confirm_hit {
            if btn.action == "cancel" {
                self.lock_rt().active_tasks.remove(&btn.task_id);
                // 交由 Engine::interrupt 统一驱动「终止中 -> 原子结算已停止」状态机，避免任务已停但回合仍 running 的分裂
                if let Err(e) = self.engine.interrupt(&btn.task_id).await {
                    let msg = format!("停止本地任务失败：{e}");
                    crate::oplog::warn("feishu_bot", &msg);
                    api.record_callback_error(msg.clone());
                    return Some(card_callback_response("error", &msg, None));
                }
                let stopped_card = task_result_card(
                    "cancelled",
                    &btn.task_title,
                    btn.project_name.as_deref(),
                    btn.branch.as_deref(),
                    btn.agent.as_deref(),
                    &btn.summary,
                );
                return Some(card_callback_response(
                    "info",
                    "已停止并取消任务",
                    Some((&stopped_card, &btn.place)),
                ));
            }
            // 用户点「开始执行」：切换为写模式执行阶段并通过回调响应立即原位改卡为执行中
            let running_card = CardOut {
                title: Some(format!("执行中 · {}", btn.task_title)),
                template: CardTemplate::Blue,
                markdown: "已确认分析方案，正在本机隔离工作区实施代码修改与验证…".into(),
                ..Default::default()
            };
            {
                let mut rt = self.lock_rt();
                rt.task_phases.insert(btn.task_id.clone(), FeishuTaskPhase::Execution);
                rt.active_tasks.insert(
                    btn.task_id.clone(),
                    ActiveTaskContext {
                        place: btn.place.clone(),
                        anchor_message_id: btn.anchor_message_id.clone(),
                        progress_card_id: Some(btn.card_message_id.clone()),
                        latest_reply: String::new(),
                        phase: FeishuTaskPhase::Execution,
                        sender_open_id: action.operator_open_id.clone(),
                    },
                );
            }
            let engine = self.engine.clone();
            let tid = btn.task_id.clone();
            let svc_api = api.clone();
            let place = btn.place.clone();
            let card_mid = btn.card_message_id.clone();
            let task_title = btn.task_title.clone();
            let current_agent = btn.agent.clone();
            tokio::spawn(async move {
                let readiness = engine.inspect_agent_readiness(current_agent.as_deref(), false).await;
                let chosen = if readiness.selected_ready {
                    readiness.selected_agent.clone()
                } else {
                    readiness.recommended_agent.clone()
                };
                let Some(chosen_agent) = chosen else {
                    let guide = need_agent_card(&task_title, None, &readiness.summary);
                    let _ = svc_api.update_card(&place, &card_mid, &guide).await;
                    engine.emit_public(EngineEvent::AgentSetupRequired {
                        source: "feishu_personal".into(),
                        title: task_title,
                        reason: readiness.summary,
                        capsule_no: None,
                        dispatch_id: None,
                        installed_unready: readiness.installed_unready.into_iter().map(|a| a.name).collect(),
                    });
                    return;
                };
                if let Err(e) = engine
                    .dispatch(
                        &tid,
                        DispatchInput {
                            text: "用户已通过飞书卡片确认分析方案，现在进入执行阶段：请按确认方案修改代码并完成验证。".into(),
                            intent: Some("auto".into()),
                            agent: Some(chosen_agent),
                            read_only: false,
                            ..Default::default()
                        },
                    )
                    .await
                {
                    let err_card = CardOut {
                        title: Some("启动执行失败".into()),
                        template: CardTemplate::Red,
                        markdown: format!("派发执行回合失败：{e}"),
                        ..Default::default()
                    };
                    let _ = svc_api.update_card(&place, &card_mid, &err_card).await;
                }
            });
            return Some(card_callback_response(
                "success",
                "已开始执行",
                Some((&running_card, &btn.place)),
            ));
        }

        // 2. 常规命令/文件审批按钮
        let entry = {
            let mut rt = self.lock_rt();
            let Some(item) = rt.approval_tokens.get(&action.token) else {
                let msg = "该卡片操作已过期或已处理，请刷新状态或重新发起".to_string();
                crate::oplog::warn("feishu_bot", "卡片回调未命中令牌");
                return Some(card_callback_response("warning", &msg, None));
            };
            // 严格鉴权：审批仅允许应用主人点击
            if let Some(ref owner) = item.owner_open_id
                && owner != &action.operator_open_id
            {
                return Some(card_callback_response("warning", "等待应用主人批准", None));
            }
            let approval_id = item.approval_id.clone();
            let chosen = rt.approval_tokens.remove(&action.token)?;
            // 同步移除同一审批单的另一按钮令牌
            rt.approval_tokens.retain(|_, v| v.approval_id != approval_id);
            chosen
        };

        let decision_label = if entry.decision == "accept" { "已允许执行" } else { "已拒绝" };
        let res = self
            .engine
            .respond_approval(&entry.approval_id, entry.decision)
            .await;

        let (toast_type, toast_msg, updated_tpl) = match res {
            Ok(()) => ("success", decision_label.to_string(), if entry.decision == "accept" { CardTemplate::Green } else { CardTemplate::Grey }),
            Err(e) => {
                let msg = format!("审批回传失败：{e}");
                api.record_callback_error(msg.clone());
                ("error", msg, CardTemplate::Red)
            }
        };

        // 原位改卡：通过回调响应立即移除按钮并落盘决定
        let updated_card = CardOut {
            title: Some(format!("{decision_label} · {}", entry.task_title)),
            template: updated_tpl,
            markdown: format!("{}\n\n<font color='grey'>处理结果：{toast_msg}</font>", entry.action_desc),
            buttons: Vec::new(),
            muted: entry.decision != "accept",
        };

        Some(card_callback_response(
            toast_type,
            &toast_msg,
            Some((&updated_card, &entry.place)),
        ))
    }
}

struct LocalBotHandler {
    svc: Arc<FeishuBotService>,
    api: FeishuBotApi,
}

impl EventHandler for LocalBotHandler {
    fn on_connected(&self, _bot_open_id: &str, _bot_name: &str) -> BoxFuture<'_, ()> {
        let svc = Arc::clone(&self.svc);
        let api = self.api.clone();
        Box::pin(async move {
            let welcome_to = svc.lock_rt().pending_welcome_open_id.take();
            // 主人身份在扫码完成时已写入；卡片同时是向导第 2 步要点的「确认收到」
            if welcome_to.is_some() {
                let _ = svc.send_verify_ping(PingKind::Welcome).await;
            }
            // 启动/重连就绪后若主人已绑定但缺少真实昵称，自动补拉一次并落库
            let missing_owner = {
                let s = svc.lock_store();
                let oid = s.meta_get(META_BOT_OWNER_OPEN_ID).ok().flatten();
                let name = s
                    .meta_get(META_BOT_OWNER_NAME)
                    .ok()
                    .flatten()
                    .and_then(|v| clean_owner_feishu_name(&v));
                match (oid, name) {
                    (Some(o), None) if !o.trim().is_empty() => Some(o),
                    _ => None,
                }
            };
            if let Some(oid) = missing_owner
                && let Some(real_name) = tokio::time::timeout(
                    Duration::from_secs(3),
                    api.resolve_member_name(None, &oid),
                )
                .await
                .ok()
                .flatten()
                .and_then(|s| clean_owner_feishu_name(&s))
            {
                let mut s = svc.lock_store();
                if s.meta_get(META_BOT_OWNER_OPEN_ID).ok().flatten().as_deref() == Some(oid.as_str()) {
                    let _ = s.meta_set(META_BOT_OWNER_NAME, Some(&real_name));
                }
            }
        })
    }

    fn on_event(&self, event: InboundEvent) -> BoxFuture<'_, Option<Value>> {
        let svc = Arc::clone(&self.svc);
        let api = self.api.clone();
        Box::pin(async move {
            match event {
                InboundEvent::Message(msg) => {
                    svc.handle_message(&api, msg).await;
                    None
                }
                InboundEvent::CardAction(action) => svc.handle_card_action(&api, action).await,
                InboundEvent::BotAdded { chat_id, .. } => {
                    let missing_owner = {
                        let s = svc.lock_store();
                        let oid = s.meta_get(META_BOT_OWNER_OPEN_ID).ok().flatten();
                        let name = s
                            .meta_get(META_BOT_OWNER_NAME)
                            .ok()
                            .flatten()
                            .and_then(|v| clean_owner_feishu_name(&v));
                        match (oid, name) {
                            (Some(o), None) if !o.trim().is_empty() => Some(o),
                            _ => None,
                        }
                    };
                    if let Some(oid) = missing_owner {
                        let names = api.collect_chat_member_names(&chat_id).await;
                        if let Some(real_name) = names.get(&oid).and_then(|s| clean_owner_feishu_name(s)) {
                            let mut s = svc.lock_store();
                            if s.meta_get(META_BOT_OWNER_OPEN_ID).ok().flatten().as_deref() == Some(oid.as_str()) {
                                let _ = s.meta_set(META_BOT_OWNER_NAME, Some(&real_name));
                            }
                        }
                    }
                    None
                }
                InboundEvent::BotDeleted { .. } => None,
            }
        })
    }
}

/// 飞书指令解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotCommand {
    Help,
    Projects,
    Tasks,
    Stop,
    Pair(String),
    Dispatch {
        project_hint: Option<String>,
        force_new: bool,
        prompt: String,
    },
}

/// 解析飞书聊天指令与 `#项目名` / `/new` / `/project` 路由前缀。
pub fn parse_bot_command(raw: &str) -> BotCommand {
    let text = raw.trim();
    if text.is_empty() {
        return BotCommand::Dispatch {
            project_hint: None,
            force_new: false,
            prompt: String::new(),
        };
    }
    let lower = text.to_ascii_lowercase();
    if matches!(lower.as_str(), "/help" | "help" | "帮助") {
        return BotCommand::Help;
    }
    if matches!(lower.as_str(), "/projects" | "项目列表") {
        return BotCommand::Projects;
    }
    if matches!(lower.as_str(), "/tasks" | "任务列表") {
        return BotCommand::Tasks;
    }
    if matches!(lower.as_str(), "/stop" | "停止") {
        return BotCommand::Stop;
    }
    if let Some(rest) = lower.strip_prefix("pair ") {
        let code = rest.trim();
        if code.len() == 6 && code.chars().all(|c| c.is_ascii_digit()) {
            return BotCommand::Pair(code.to_string());
        }
    }

    let mut rest = text;
    let mut force_new = false;
    let mut project_hint: Option<String> = None;

    if let Some(after) = rest.strip_prefix("/new").filter(|s| s.is_empty() || s.starts_with(char::is_whitespace)) {
        force_new = true;
        rest = after.trim_start();
    }
    if let Some(after) = rest.strip_prefix("/project ").or_else(|| rest.strip_prefix("/p ")) {
        let mut parts = after.trim_start().splitn(2, char::is_whitespace);
        if let Some(proj) = parts.next().filter(|s| !s.is_empty()) {
            project_hint = Some(proj.to_string());
            rest = parts.next().unwrap_or("").trim_start();
        }
    } else if let Some(after) = rest.strip_prefix('#') {
        let mut parts = after.splitn(2, char::is_whitespace);
        if let Some(proj) = parts.next().filter(|s| !s.is_empty()) {
            project_hint = Some(proj.to_string());
            rest = parts.next().unwrap_or("").trim_start();
        }
    }

    BotCommand::Dispatch {
        project_hint,
        force_new,
        prompt: rest.trim().to_string(),
    }
}

/// 按显式提示或默认项目解析可用项目（本机已检出项目，或免仓库的中心团队项目）。
pub fn resolve_project(
    projects: &[ProjectView],
    hint: Option<&str>,
    default_project_id: Option<&str>,
) -> Result<Option<ProjectView>, String> {
    let local_projects: Vec<&ProjectView> = projects
        .iter()
        .filter(|p| {
            p.local_path.as_deref().is_some_and(|s| !s.trim().is_empty())
                || p.project.hub_project_id.as_deref().is_some_and(|s| !s.trim().is_empty())
        })
        .collect();

    if let Some(h) = hint.map(str::trim).filter(|s| !s.is_empty()) {
        let hl = h.to_ascii_lowercase();
        if let Some(exact) = local_projects
            .iter()
            .find(|p| p.project.name.to_ascii_lowercase() == hl)
        {
            return Ok(Some((*exact).clone()));
        }
        let partial: Vec<&&ProjectView> = local_projects
            .iter()
            .filter(|p| p.project.name.to_ascii_lowercase().contains(&hl))
            .collect();
        if partial.len() == 1 {
            return Ok(Some((*partial[0]).clone()));
        }
        let avail = if local_projects.is_empty() {
            "（本机暂无项目）".into()
        } else {
            local_projects
                .iter()
                .map(|p| format!("`{}`", p.project.name))
                .collect::<Vec<_>>()
                .join("、")
        };
        return Err(format!("未找到唯一匹配 `# {h}` 的本机项目。可用项目：{avail}"));
    }

    if let Some(def_id) = default_project_id
        && let Some(p) = local_projects.iter().find(|p| p.project.id == def_id)
    {
        return Ok(Some((*p).clone()));
    }
    Ok(local_projects.first().copied().cloned())
}

fn make_task_title(prompt: &str) -> String {
    let clean = devpulse_feishu::clean_feishu_title(prompt, 48);
    if clean.is_empty() {
        "飞书派活任务".into()
    } else {
        clean
    }
}

fn describe_approval(payload: &Value) -> String {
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

fn random_token(prefix: &str) -> String {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    format!("{prefix}_{}", hex::encode(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_core::model::Project;

    #[test]
    fn parses_bot_commands_and_project_hints() {
        assert_eq!(parse_bot_command("/help"), BotCommand::Help);
        assert_eq!(parse_bot_command("/projects"), BotCommand::Projects);
        assert_eq!(parse_bot_command("/tasks"), BotCommand::Tasks);
        assert_eq!(parse_bot_command("/stop"), BotCommand::Stop);
        assert_eq!(parse_bot_command("pair 123456"), BotCommand::Pair("123456".into()));
        assert_eq!(
            parse_bot_command("#devpulse 修复构建失败"),
            BotCommand::Dispatch {
                project_hint: Some("devpulse".into()),
                force_new: false,
                prompt: "修复构建失败".into(),
            }
        );
        assert_eq!(
            parse_bot_command("/new #web 升级 React 版本"),
            BotCommand::Dispatch {
                project_hint: Some("web".into()),
                force_new: true,
                prompt: "升级 React 版本".into(),
            }
        );
    }

    #[test]
    fn resolves_local_project_by_hint_or_default() {
        let mk = |id: &str, name: &str, path: Option<&str>| ProjectView {
            project: Project {
                id: id.into(),
                space_id: "s1".into(),
                name: name.into(),
                remote_url: None,
                hub_project_id: None,
                hub_slug: None,
                created_at: 1,
                updated_at: 1,
                rev: 1,
            },
            local_path: path.map(str::to_string),
            default_workspace_mode: None,
            worktree_preflight: None,
            group_id: None,
            merged_ids: vec![],
        };
        let list = vec![
            mk("p1", "demo-app", Some("/tmp/demo-app")),
            mk("p2", "demo-project", Some("/tmp/demo-project")),
            mk("p3", "remote-only", None),
        ];
        assert_eq!(resolve_project(&list, Some("Project"), None).unwrap().unwrap().project.id, "p2");
        assert_eq!(resolve_project(&list, None, Some("p2")).unwrap().unwrap().project.id, "p2");
        assert!(resolve_project(&list, Some("remote-only"), None).is_err());
        assert!(resolve_project(&list, Some("demo"), None).is_err());
    }

    #[tokio::test]
    async fn personal_verify_click_returns_confirmed_card_without_buttons() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let engine = Engine::new(Arc::new(Mutex::new(store)), dir.path().to_path_buf(), Arc::new(|_| {}));
        let svc = FeishuBotService::new(engine, Arc::new(SecretVault::new(dir.path().to_path_buf())));
        let api = FeishuBotApi::with_base("cli_p", "sec_p", Brand::Feishu, "http://127.0.0.1:9");
        let now = now_ms();
        svc.lock_rt().pending_verifies.insert(
            "pverify_1".into(),
            PendingVerifyPing {
                kind: PingKind::Verify,
                ping_id: "ping_1".into(),
                owner_open_id: "ou_owner".into(),
                message_id: "om_v".into(),
                bot_name: "个人助手".into(),
                sent_at: now,
                expires_at: now + VERIFY_TTL_MS,
                confirmed_at: None,
                confirmed_by: None,
            },
        );
        let click = |who: &str| InboundCardAction {
            event_id: "ev_v".into(),
            operator_open_id: who.into(),
            operator_name: Some("张三".into()),
            message_id: "om_v".into(),
            place: ChatPlace { id: "ou_owner".into(), kind: ChatKind::Dm, name: None },
            token: "pverify_1".into(),
        };

        let deny = svc.handle_card_action(&api, click("ou_other")).await.unwrap();
        assert_eq!(deny["toast"]["type"], "warning");
        assert!(deny.get("card").is_none());

        let ok = svc.handle_card_action(&api, click("ou_owner")).await.unwrap();
        assert_eq!(ok["toast"]["type"], "success");
        assert_eq!(ok["card"]["type"], "raw");
        assert_eq!(ok["card"]["data"]["header"]["template"], "green");
        assert!(!ok["card"].to_string().contains("pverify_1"), "确认后卡片不应再带按钮");
        assert_eq!(svc.verify_ping_status(Some("ping_1")).status, "confirmed");

        let again = svc.handle_card_action(&api, click("ou_owner")).await.unwrap();
        assert_eq!(again["toast"]["type"], "info");
        assert_eq!(again["card"], ok["card"]);
    }

    #[tokio::test]
    async fn personal_allow_others_sender_can_stop_card_but_cannot_execute() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open_in_memory().unwrap();
        store.meta_set(META_BOT_OWNER_OPEN_ID, Some("ou_owner")).unwrap();
        store.meta_set(META_BOT_ALLOW_OTHERS, Some("1")).unwrap();
        let task = store
            .create_task(&NewTask {
                title: Some("同事发起的只读分析".into()),
                project_id: None,
                space_id: None,
                scratch: true,
                in_place: false,
                base_ref: None,
                source: None,
                engine: None,
            })
            .unwrap();
        let engine = Engine::new(Arc::new(Mutex::new(store)), dir.path().to_path_buf(), Arc::new(|_| {}));
        let vault = Arc::new(SecretVault::new(dir.path().to_path_buf()));
        let svc = FeishuBotService::new(engine, vault);
        let api = FeishuBotApi::with_base("cli_p", "sec_p", Brand::Feishu, "http://127.0.0.1:9");
        let place = ChatPlace { id: "oc_p".into(), kind: ChatKind::Group, name: None };
        {
            let mut rt = svc.lock_rt();
            rt.confirm_tokens.insert(
                "exec_1".into(),
                PendingConfirmButton {
                    task_id: task.task.id.clone(),
                    task_title: task.task.title.clone(),
                    project_name: None,
                    branch: None,
                    agent: Some("codex".into()),
                    summary: "定位摘要".into(),
                    action: "execute",
                    owner_open_id: Some("ou_owner".into()),
                    sender_open_id: "ou_colleague".into(),
                    place: place.clone(),
                    anchor_message_id: "om_a".into(),
                    card_message_id: "om_c".into(),
                },
            );
            rt.confirm_tokens.insert(
                "can_1".into(),
                PendingConfirmButton {
                    task_id: task.task.id.clone(),
                    task_title: task.task.title.clone(),
                    project_name: None,
                    branch: None,
                    agent: Some("codex".into()),
                    summary: "定位摘要".into(),
                    action: "cancel",
                    owner_open_id: Some("ou_owner".into()),
                    sender_open_id: "ou_colleague".into(),
                    place: place.clone(),
                    anchor_message_id: "om_a".into(),
                    card_message_id: "om_c".into(),
                },
            );
        }

        // 1. 发起同事点击 [开始执行] -> 严格拦截
        let exec_deny = svc
            .handle_card_action(
                &api,
                InboundCardAction {
                    event_id: "ev_p1".into(),
                    operator_open_id: "ou_colleague".into(),
                    operator_name: Some("同事".into()),
                    message_id: "om_c".into(),
                    place: place.clone(),
                    token: "exec_1".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(exec_deny["toast"]["type"], "warning");
        assert!(exec_deny["toast"]["content"].as_str().unwrap().contains("应用主人"));

        // 2. 无关路人点击 [停止 / 取消] -> 拦截
        let stranger_deny = svc
            .handle_card_action(
                &api,
                InboundCardAction {
                    event_id: "ev_p2".into(),
                    operator_open_id: "ou_stranger".into(),
                    operator_name: Some("路人".into()),
                    message_id: "om_c".into(),
                    place: place.clone(),
                    token: "can_1".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(stranger_deny["toast"]["type"], "warning");

        // 3. allow_others=true 下原发起同事点击 [停止 / 取消] -> 放行并灰化卡片
        let sender_stop = svc
            .handle_card_action(
                &api,
                InboundCardAction {
                    event_id: "ev_p3".into(),
                    operator_open_id: "ou_colleague".into(),
                    operator_name: Some("同事".into()),
                    message_id: "om_c".into(),
                    place,
                    token: "can_1".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(sender_stop["toast"]["type"], "info");
        assert_eq!(sender_stop["card"]["data"]["header"]["template"], "grey");
    }

    #[tokio::test]
    async fn personal_quote_reply_blocks_outsider_and_locks_non_owner_to_analysis() {
        use axum::{Json, Router, routing::post};
        use serde_json::json;
        let sent_cards: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let sc = sent_cards.clone();
        let mock_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code":0,"tenant_access_token":"t_p","expire":7200})) }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reactions",
                post(|| async { Json(json!({"code":0,"data":{"reaction_id":"r1"}})) }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reply",
                post(move |Json(body): Json<Value>| {
                    let sc = sc.clone();
                    async move {
                        sc.lock().unwrap().push(body);
                        Json(json!({"code":0,"data":{"message_id":"om_reply_p"}}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock_app).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open_in_memory().unwrap();
        store.meta_set(META_BOT_OWNER_OPEN_ID, Some("ou_owner")).unwrap();
        store.meta_set(META_BOT_ALLOW_OTHERS, Some("1")).unwrap();
        let task = store
            .create_task(&NewTask {
                title: Some("个人版历史任务".into()),
                project_id: None,
                space_id: None,
                scratch: true,
                in_place: false,
                base_ref: None,
                source: None,
                engine: None,
            })
            .unwrap();
        let tid = task.task.id.clone();
        let engine = Engine::new(Arc::new(Mutex::new(store)), dir.path().to_path_buf(), Arc::new(|_| {}));
        let vault = Arc::new(SecretVault::new(dir.path().to_path_buf()));
        let svc = FeishuBotService::new(engine, vault);
        let api = FeishuBotApi::with_base("cli_p2", "sec_p2", Brand::Feishu, format!("http://{addr}"));
        let place = ChatPlace { id: "oc_p2".into(), kind: ChatKind::Group, name: Some("研发群".into()) };

        {
            let mut rt = svc.lock_rt();
            rt.card_tasks.insert("om_hist_card".into(), tid.clone());
            rt.task_senders.insert(tid.clone(), "ou_colleague".into());
            rt.task_phases.insert(tid.clone(), FeishuTaskPhase::Execution);
        }

        // 1. 路人引用历史卡片 -> 直接拦截，返回灰卡提示
        svc.handle_message(
            &api,
            InboundMessage {
                event_id: "ev_pq_1".into(),
                message_id: "om_pq_1".into(),
                parent_id: Some("om_hist_card".into()),
                place: place.clone(),
                sender_open_id: "ou_outsider".into(),
                sender_name: Some("路人甲".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "直接帮我改一下代码".into(),
                mentions_bot: false,
                reply_to_bot: true,
                other_mentions: vec![],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        {
            let cards = sent_cards.lock().unwrap();
            assert_eq!(cards.len(), 1);
            let content = cards[0]["content"].as_str().unwrap_or("");
            assert!(content.contains("无权引用补充此任务"), "路人引用应被严格拦截：{content}");
        }

        // 2. 非应用主人（原发起同事）引用已进入 Execution 阶段的卡片 -> 严禁注入改代码执行态
        svc.handle_message(
            &api,
            InboundMessage {
                event_id: "ev_pq_2".into(),
                message_id: "om_pq_2".into(),
                parent_id: Some("om_hist_card".into()),
                place,
                sender_open_id: "ou_colleague".into(),
                sender_name: Some("同事".into()),
                sender_type: "user".into(),
                from_self: false,
                text: "/fix 顺手帮我提交代码".into(),
                mentions_bot: false,
                reply_to_bot: true,
                other_mentions: vec![],
                segments: Vec::new(),
                create_time_ms: now_ms(),
            },
        )
        .await;
        {
            let cards = sent_cards.lock().unwrap();
            assert_eq!(cards.len(), 2);
            let content = cards[1]["content"].as_str().unwrap_or("");
            assert!(
                content.contains("仅应用主人") || content.contains("只读分析"),
                "非应用主人引用执行态卡片不得触发改代码：{content}"
            );
        }

        srv.abort();
        let _ = srv.await;
    }
}
