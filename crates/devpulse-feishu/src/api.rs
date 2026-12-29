//! 飞书开放平台 Bot Open API 客户端：
//! - `tenant_access_token` 提前 300s 刷新 + 令牌过期码（99991661/63/64）自动刷一次重试
//! - 错误码精准分类（Unauthorized / RateLimited / NotAllowed / NotReady / Transient）
//! - 机器人信息探测（`/bot/v3/info`）、长连接端点（`/callback/ws/endpoint`）
//! - 卡片发送/引用回复/原位改卡（自动围栏分片）、GLANCE（👀）表情回应、群名与消息发送者查询

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zeroize::Zeroize;

use crate::card::{CardOut, MAX_CARD_MARKDOWN_BYTES, build_card_json, split_markdown};
use crate::{Brand, ChatKind, ChatPlace, now_ms};

const TOKEN_EXPIRED_CODES: &[i64] = &[99991661, 99991663, 99991664];
const AUTH_FAILED_CODES: &[i64] = &[10003, 10014, 20001, 99991660, 99991665];
/// 飞书应用权限不足、机器人不在群内、或目标用户/群超出应用「可用范围」的常见错误码：
/// - 230002: 机器人不在群中（无法拉群或未入群）
/// - 230006: 机器人能力未开启或版本未发布
/// - 230013: 机器人对用户/群无可见性（典型「可用范围」仅创建者导致）
/// - 230027 / 230028 / 232025: 权限不足、用户或群不在应用可用范围内
/// - 99991672 / 99991679 / 99991668 / 10012: 应用权限或可用范围受限/未发版生效
const NOT_ALLOWED_CODES: &[i64] = &[
    99991672, 99991679, 99991668, 10012,
    230002, 230006, 230013, 230027, 230028, 232025,
];
const AVAILABILITY_IM_CODES: &[i64] = &[230002, 230006, 230013, 230027, 230028, 232025, 10012];
const RATE_LIMITED_CODE: i64 = 99991400;
const SENT_KEPT: usize = 4096;
const CHAT_MEMBER_SCAN_COOLDOWN: Duration = Duration::from_secs(60);

/// 从飞书返回的昵称中清洗出真实可信姓名（拒绝空串、原始 `ou_`、兜底拼装名及占位名「飞书个人用户」）。
pub(crate) fn clean_feishu_user_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("ou_")
        || trimmed.starts_with("飞书用户(ou_")
        || crate::parser::is_placeholder_feishu_name(trimmed)
    {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub type SendErrorCallback = Arc<dyn Fn(Option<(String, i64)>) + Send + Sync>;

/// 记录定位符不含用户输入或凭据。没有描述列时使用标题列。
pub fn mark_bitable_fields(fields: &mut Value, column: &str, token: &str) -> Result<(), String> {
    let text = fields
        .get_mut(column)
        .and_then(|v| match v {
            Value::String(text) => Some(text),
            _ => None,
        })
        .ok_or("缺少可写的多维表文本列")?;
    text.push_str(&format!("\n[DevPulse:{token}]"));
    Ok(())
}

/// 飞书文本可能以字符串或富文本片段返回。只匹配完整标识，不按标题猜测。
pub fn record_has_marker(record: &Value, matches: impl Fn(&str) -> bool) -> bool {
    record["fields"].as_object().is_some_and(|fields| {
        fields.values().any(|value| {
            let joined;
            let text = match value {
                Value::String(t) => t.as_str(),
                Value::Array(parts) => {
                    joined = parts.iter().filter_map(|p| p["text"].as_str()).collect::<String>();
                    &joined
                }
                _ => return false,
            };
            text.lines().any(|line| {
                line.trim()
                    .strip_prefix("[DevPulse:")
                    .and_then(|id| id.strip_suffix(']'))
                    .is_some_and(&matches)
            })
        })
    })
}

pub fn find_bitable_record(records: &[Value], token: &str) -> Result<Option<String>, String> {
    let mut found = None;
    for record in records {
        if !record["fields"].is_object() {
            return Err("多维表记录缺少字段，无法核对".into());
        }
        if record_has_marker(record, |id| id == token) {
            let id = record["record_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or("匹配记录缺少 record_id")?;
            if found.as_deref().is_some_and(|prev| prev != id) {
                return Err("多条记录含相同写入标识，请人工核对".into());
            }
            found = Some(id.to_owned());
        }
    }
    Ok(found)
}

#[derive(Debug, thiserror::Error)]
pub enum FeishuApiError {
    #[error("飞书应用凭据无效或已失效：{0}")]
    Unauthorized(String),
    #[error("飞书接口限流，需等待 {0:?} 后重试")]
    RateLimited(Duration),
    #[error("飞书应用权限不足或可用范围受限：{0}")]
    NotAllowed(String),
    #[error("飞书尚未开启长连接或应用未发布：{0}")]
    NotReady(String),
    #[error("飞书接口调用失败：{0}")]
    Other(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotIdentity {
    pub open_id: String,
    pub app_name: String,
}

/// 通过 `GET /open-apis/im/v1/messages/{message_id}` 拉取到的单条消息摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchedMessage {
    pub message_id: String,
    pub msg_type: String,
    pub sender_open_id: Option<String>,
    pub sender_type: String,
    pub sender_name: Option<String>,
    pub text: String,
    pub image_count: usize,
    pub deleted: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct WsClientConfig {
    #[serde(rename = "PingInterval", default)]
    pub ping_interval: Option<f64>,
    #[serde(rename = "ReconnectInterval", default)]
    pub reconnect_interval: Option<f64>,
    #[serde(rename = "ReconnectNonce", default)]
    pub reconnect_nonce: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct WsEndpoint {
    pub url: String,
    pub service_id: i32,
    pub client_config: WsClientConfig,
}

struct TokenCache {
    token: String,
    expires_at: Instant,
}

struct CredentialsInner {
    app_id: String,
    app_secret: String,
}

impl Drop for CredentialsInner {
    fn drop(&mut self) {
        self.app_secret.zeroize();
    }
}

#[derive(Clone)]
pub struct FeishuBotApi {
    open_base: String,
    brand: Brand,
    creds: Arc<CredentialsInner>,
    http: reqwest::Client,
    token: Arc<tokio::sync::Mutex<Option<TokenCache>>>,
    /// 以用户身份访问时的固定令牌；仅用于读取用户本人有权限的文档。
    user_token: Option<Arc<zeroize::Zeroizing<String>>>,
    self_bot: Arc<Mutex<Option<BotIdentity>>>,
    sent_ids: Arc<Mutex<(HashSet<String>, VecDeque<String>)>>,
    chat_names: Arc<Mutex<HashMap<String, String>>>,
    user_names: Arc<Mutex<HashMap<String, String>>>,
    last_chat_member_scan: Arc<Mutex<Option<Instant>>>,
    last_send_error: Arc<Mutex<Option<(String, i64)>>>,
    on_send_error: Arc<Mutex<Option<SendErrorCallback>>>,
}

impl FeishuBotApi {
    pub fn new(app_id: impl Into<String>, app_secret: impl Into<String>, brand: Brand) -> Self {
        Self::with_base(app_id, app_secret, brand, brand.bases().0)
    }

    pub fn with_base(
        app_id: impl Into<String>,
        app_secret: impl Into<String>,
        brand: Brand,
        open_base: impl Into<String>,
    ) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .expect("feishu bot http client");
        Self {
            open_base: open_base.into().trim_end_matches('/').to_string(),
            brand,
            creds: Arc::new(CredentialsInner {
                app_id: app_id.into(),
                app_secret: app_secret.into(),
            }),
            http,
            token: Arc::new(tokio::sync::Mutex::new(None)),
            user_token: None,
            self_bot: Arc::new(Mutex::new(None)),
            sent_ids: Arc::new(Mutex::new((HashSet::new(), VecDeque::new()))),
            chat_names: Arc::new(Mutex::new(HashMap::new())),
            user_names: Arc::new(Mutex::new(HashMap::new())),
            last_chat_member_scan: Arc::new(Mutex::new(None)),
            last_send_error: Arc::new(Mutex::new(None)),
            on_send_error: Arc::new(Mutex::new(None)),
        }
    }

    /// 改用用户身份访问接口（不影响原实例）。
    pub fn with_user_token(mut self, token: impl Into<String>) -> Self {
        self.user_token = Some(Arc::new(zeroize::Zeroizing::new(token.into())));
        self
    }

    pub fn app_id(&self) -> &str {
        &self.creds.app_id
    }

    pub fn brand(&self) -> Brand {
        self.brand
    }

    /// 返回当前应用在开放平台的「版本管理与发布（可用范围）」直达链接。
    pub fn app_console_url(&self) -> String {
        self.brand.app_console_url(Some(&self.creds.app_id))
    }

    /// 返回当前应用在开放平台的「权限管理」直达链接。
    pub fn app_auth_url(&self) -> String {
        let base = self.brand.bases().0;
        let id = self.creds.app_id.trim();
        if id.is_empty() {
            format!("{base}/app")
        } else {
            format!("{base}/app/{}/auth", url_encode_seg(id))
        }
    }

    /// 返回当前应用在开放平台的「安全设置（重定向 URL）」直达链接。
    pub fn app_security_url(&self) -> String {
        let base = self.brand.bases().0;
        let id = self.creds.app_id.trim();
        if id.is_empty() {
            format!("{base}/app")
        } else {
            format!("{base}/app/{}/safe", url_encode_seg(id))
        }
    }

    /// 构造拉群/发消息失败时的可用范围排查提示（附开放平台直达链接）。
    pub fn format_availability_error(&self, detail: &str) -> String {
        let url = self.app_console_url();
        if detail.contains("可用范围") && detail.contains(&url) {
            return detail.to_string();
        }
        format!(
            "拉群或发消息失败，疑似应用「可用范围」未开放（扫码创建默认仅创建者可用）或新版本未发布生效，请前往开放平台将可用范围改为全部成员/指定部门并发布版本：{url}（{detail}）"
        )
    }

    pub fn set_send_error_callback<F>(&self, cb: F)
    where
        F: Fn(Option<(String, i64)>) + Send + Sync + 'static,
    {
        *self.on_send_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(cb));
    }

    pub fn last_send_error(&self) -> Option<(String, i64)> {
        self.last_send_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn record_callback_error(&self, msg: String) {
        self.record_send_error(msg);
    }

    fn record_send_error(&self, msg: String) {
        let entry = (msg, now_ms());
        *self.last_send_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(entry.clone());
        if let Some(cb) = self.on_send_error.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            cb(Some(entry));
        }
    }

    fn clear_send_error(&self) {
        let had = self
            .last_send_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .is_some();
        if had
            && let Some(cb) = self.on_send_error.lock().unwrap_or_else(|e| e.into_inner()).clone()
        {
            cb(None);
        }
    }

    pub fn cached_bot(&self) -> Option<BotIdentity> {
        self.self_bot.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn cache_user_name(&self, open_id: &str, name: &str) {
        if !open_id.is_empty()
            && let Some(clean) = clean_feishu_user_name(name)
        {
            self.user_names
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(open_id.to_string(), clean);
        }
    }

    pub fn cached_user_name(&self, open_id: &str) -> Option<String> {
        self.user_names
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(open_id)
            .and_then(|s| clean_feishu_user_name(s))
    }

    pub fn cache_chat_name(&self, chat_id: &str, name: &str) {
        if !chat_id.is_empty() && !name.is_empty() {
            self.chat_names
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(chat_id.to_string(), name.to_string());
        }
    }

    pub fn remember_sent(&self, message_id: &str) {
        if message_id.is_empty() {
            return;
        }
        let mut g = self.sent_ids.lock().unwrap_or_else(|e| e.into_inner());
        if g.0.insert(message_id.to_string()) {
            g.1.push_back(message_id.to_string());
            if g.1.len() > SENT_KEPT
                && let Some(old) = g.1.pop_front()
            {
                g.0.remove(&old);
            }
        }
    }

    pub async fn is_our_message(&self, message_id: &str) -> bool {
        if message_id.is_empty() {
            return false;
        }
        if self
            .sent_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .contains(message_id)
        {
            return true;
        }
        let path = format!("/open-apis/im/v1/messages/{}", url_encode_seg(message_id));
        let Ok(v) = self.call_json(reqwest::Method::GET, &path, None).await else {
            return false;
        };
        let sender = v.pointer("/items/0/sender");
        let sender_type = sender.and_then(|s| s.get("sender_type")).and_then(Value::as_str);
        let sender_id = sender.and_then(|s| s.get("id")).and_then(Value::as_str);
        sender_type == Some("app") && sender_id == Some(self.creds.app_id.as_str())
    }

    /// 按 `message_id` 拉取单条飞书消息原文（文本/图文/图片说明/发送人），用于群引用提单补全上下文。
    pub async fn get_message(
        &self,
        message_id: &str,
        chat_id: Option<&str>,
    ) -> Result<FetchedMessage, FeishuApiError> {
        let mid = message_id.trim();
        if mid.is_empty() {
            return Err(FeishuApiError::Other("缺少被引用消息 ID".into()));
        }
        let path = format!(
            "/open-apis/im/v1/messages/{}?user_id_type=open_id",
            url_encode_seg(mid)
        );
        let v = self.call_json(reqwest::Method::GET, &path, None).await?;
        let Some(item) = v.pointer("/items/0") else {
            return Err(FeishuApiError::Other("未找到被引用消息".into()));
        };
        let deleted = item.get("deleted").and_then(Value::as_bool).unwrap_or(false);
        let msg_type = item
            .get("msg_type")
            .or_else(|| item.get("message_type"))
            .and_then(Value::as_str)
            .unwrap_or("text")
            .to_string();
        let sender = item.get("sender");
        let sender_type = sender
            .and_then(|s| s.get("sender_type"))
            .and_then(Value::as_str)
            .unwrap_or("user")
            .to_string();
        let sender_id = sender
            .and_then(|s| s.get("id"))
            .or_else(|| sender.and_then(|s| s.pointer("/sender_id/open_id")))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let sender_open_id = if sender_type == "user" {
            sender_id.clone()
        } else {
            None
        };

        let mut mentions = Vec::new();
        if let Some(arr) = item.get("mentions").and_then(Value::as_array) {
            for m in arr {
                let key = m.get("key").and_then(Value::as_str).unwrap_or("").to_string();
                let oid = m
                    .get("id")
                    .and_then(Value::as_str)
                    .or_else(|| m.pointer("/id/open_id").and_then(Value::as_str))
                    .unwrap_or("")
                    .to_string();
                let name = m.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                if !oid.is_empty() && !name.is_empty() {
                    self.cache_user_name(&oid, &name);
                }
                mentions.push(crate::ws::MentionInfo { key, open_id: oid, name });
            }
        }

        let effective_chat_id = chat_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| item.get("chat_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()));

        let sender_name = if sender_type == "user" {
            match sender_open_id.as_deref() {
                Some(oid) => self.resolve_member_name(effective_chat_id, oid).await,
                None => None,
            }
        } else if sender_type == "app" {
            if sender_id.as_deref() == Some(self.creds.app_id.as_str()) {
                self.cached_bot()
                    .map(|b| b.app_name)
                    .filter(|s| !s.trim().is_empty())
            } else {
                None
            }
        } else {
            None
        };

        let raw_content = item
            .pointer("/body/content")
            .or_else(|| item.get("content"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let (text, image_count) = if deleted {
            (String::new(), 0)
        } else {
            crate::ws::extract_quoted_message_text(&msg_type, raw_content, &mentions)
        };

        Ok(FetchedMessage {
            message_id: item
                .get("message_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or(mid)
                .to_string(),
            msg_type,
            sender_open_id,
            sender_type,
            sender_name,
            text,
            image_count,
            deleted,
        })
    }

    pub async fn tenant_token(&self, force_refresh: bool) -> Result<String, FeishuApiError> {
        if let Some(t) = &self.user_token {
            return Ok(t.as_str().to_string());
        }
        let mut guard = self.token.lock().await;
        if !force_refresh
            && let Some(ref c) = *guard
            && Instant::now() < c.expires_at
        {
            return Ok(c.token.clone());
        }
        let url = format!("{}/open-apis/auth/v3/tenant_access_token/internal", self.open_base);
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "app_id": self.creds.app_id,
                "app_secret": self.creds.app_secret,
            }))
            .send()
            .await
            .map_err(|e| FeishuApiError::Other(format!("获取 tenant_access_token 失败：{e}")))?;
        let status = resp.status().as_u16();
        let v: Value = resp
            .json()
            .await
            .map_err(|e| FeishuApiError::Other(format!("解析 tenant_access_token 响应失败：{e}")))?;
        let code = v.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let msg = v.get("msg").and_then(Value::as_str).unwrap_or("");
        let token = v.get("tenant_access_token").and_then(Value::as_str).unwrap_or("");
        if code == 0 && !token.is_empty() {
            let expire = v.get("expire").and_then(Value::as_u64).unwrap_or(7200).max(600);
            let ttl = Duration::from_secs(expire.saturating_sub(300));
            *guard = Some(TokenCache {
                token: token.to_string(),
                expires_at: Instant::now() + ttl,
            });
            return Ok(token.to_string());
        }
        if AUTH_FAILED_CODES.contains(&code) || status == 401 {
            return Err(FeishuApiError::Unauthorized(format!("code {code}: {msg}")));
        }
        Err(FeishuApiError::Other(format!("HTTP {status}, code {code}: {msg}")))
    }

    /// 获取机器人身份（同时验证应用凭据与机器人能力是否已开启）。
    pub async fn bot_info(&self) -> Result<BotIdentity, FeishuApiError> {
        let v = self
            .call_json(reqwest::Method::GET, "/open-apis/bot/v3/info", None)
            .await
            .map_err(|e| match e {
                FeishuApiError::NotAllowed(m) => {
                    FeishuApiError::NotReady(self.format_availability_error(&m))
                }
                other => other,
            })?;
        let bot = v.get("bot").unwrap_or(&v);
        let open_id = bot
            .get("open_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let app_name = bot
            .get("app_name")
            .and_then(Value::as_str)
            .unwrap_or("DevPulse")
            .to_string();
        let info = BotIdentity { open_id, app_name };
        *self.self_bot.lock().unwrap_or_else(|e| e.into_inner()) = Some(info.clone());
        Ok(info)
    }

    /// 申请飞书 WebSocket 长连接 WSS 地址与心跳配置。
    pub async fn ws_endpoint(&self) -> Result<WsEndpoint, FeishuApiError> {
        let url = format!("{}/callback/ws/endpoint", self.open_base);
        let resp = self
            .http
            .post(&url)
            .json(&json!({
                "AppID": self.creds.app_id,
                "AppSecret": self.creds.app_secret,
            }))
            .send()
            .await
            .map_err(|e| FeishuApiError::Other(format!("请求长连接端点失败：{e}")))?;
        let status = resp.status().as_u16();
        let v: Value = resp
            .json()
            .await
            .map_err(|e| FeishuApiError::Other(format!("解析长连接端点响应失败：{e}")))?;
        let code = v.get("code").and_then(Value::as_i64).unwrap_or(-1);
        let msg = v.get("msg").and_then(Value::as_str).unwrap_or("");
        let ws_url = v.pointer("/data/URL").and_then(Value::as_str).unwrap_or("");
        if code == 0 && !ws_url.is_empty() {
            let parsed = url::Url::parse(ws_url)
                .map_err(|e| FeishuApiError::Other(format!("长连接 URL 非法：{e}")))?;
            let service_id = parsed
                .query_pairs()
                .find(|(k, _)| k == "service_id")
                .and_then(|(_, v)| v.parse::<i32>().ok())
                .unwrap_or(0);
            let client_config = v
                .pointer("/data/ClientConfig")
                .and_then(|c| serde_json::from_value::<WsClientConfig>(c.clone()).ok())
                .unwrap_or_default();
            return Ok(WsEndpoint {
                url: ws_url.to_string(),
                service_id,
                client_config,
            });
        }
        if AUTH_FAILED_CODES.contains(&code) || status == 401 {
            return Err(FeishuApiError::Unauthorized(format!("code {code}: {msg}")));
        }
        if code == 0 || code == 1 || code == 1000040343 || status >= 500 {
            return Err(FeishuApiError::Other(format!("长连接暂不可用（HTTP {status}, code {code}）")));
        }
        Err(FeishuApiError::NotReady(format!(
            "飞书尚未为该应用开启长连接或版本未发布（code {code} {msg}），疑似可用范围未开放或未发布版本，请前往开放平台检查可用范围、开启长连接并发布版本：{}",
            self.app_console_url()
        )))
    }

    /// 发送卡片消息（超长自动按 20KB 围栏安全分段；首段优先引用回复 `reply_to`，若原消息已撤回自动降级直发）。
    /// 返回含按钮的卡片 message_id，否则返回最后一张卡片的 message_id。
    pub async fn send_card(
        &self,
        place: &ChatPlace,
        reply_to: Option<&str>,
        card: &CardOut,
    ) -> Result<String, FeishuApiError> {
        let parts = split_markdown(&card.markdown, MAX_CARD_MARKDOWN_BYTES);
        let mut current_reply = reply_to.filter(|s| !s.is_empty()).map(str::to_string);
        let mut last_id = String::new();
        let mut button_id = String::new();

        for (i, chunk) in parts.iter().enumerate() {
            let mut part = card.clone();
            part.markdown = chunk.clone();
            if i > 0 {
                part.title = None;
            }
            if i + 1 < parts.len() {
                part.buttons.clear();
            }
            let content = build_card_json(&part, place);
            let msg_id = match self
                .post_message(place, current_reply.as_deref(), "interactive", &content)
                .await
            {
                Ok(id) => {
                    self.clear_send_error();
                    id
                }
                Err(e) => {
                    let enriched = self.enrich_send_error(e);
                    self.record_send_error(enriched.to_string());
                    return Err(enriched);
                }
            };
            current_reply = None;
            last_id = msg_id.clone();
            if !part.buttons.is_empty() {
                button_id = msg_id;
            }
        }
        Ok(if !button_id.is_empty() { button_id } else { last_id })
    }

    /// 原位更新已发送的卡片消息（`PATCH /open-apis/im/v1/messages/{message_id}`）。
    pub async fn update_card(
        &self,
        place: &ChatPlace,
        message_id: &str,
        card: &CardOut,
    ) -> Result<(), FeishuApiError> {
        let mut single = card.clone();
        let parts = split_markdown(&card.markdown, MAX_CARD_MARKDOWN_BYTES);
        single.markdown = parts.into_iter().next().unwrap_or_default();
        let content = build_card_json(&single, place);
        let path = format!("/open-apis/im/v1/messages/{}", url_encode_seg(message_id));
        match self
            .call_json(reqwest::Method::PATCH, &path, Some(json!({ "content": content })))
            .await
        {
            Ok(_) => {
                self.clear_send_error();
                Ok(())
            }
            Err(e) => {
                let enriched = self.enrich_send_error(e);
                self.record_send_error(enriched.to_string());
                Err(enriched)
            }
        }
    }

    fn enrich_send_error(&self, err: FeishuApiError) -> FeishuApiError {
        match err {
            FeishuApiError::Unauthorized(_) | FeishuApiError::RateLimited(_) => err,
            FeishuApiError::NotAllowed(m) => {
                FeishuApiError::NotAllowed(self.format_availability_error(&m))
            }
            FeishuApiError::NotReady(m) => {
                FeishuApiError::NotReady(self.format_availability_error(&m))
            }
            FeishuApiError::Other(m) if m.contains("code ") || m.contains("HTTP ") => {
                FeishuApiError::Other(self.format_availability_error(&m))
            }
            other => other,
        }
    }

    /// 给用户消息加上 `GLANCE`（👀）表情回应，表示已受理。
    pub async fn add_glance_reaction(&self, message_id: &str) -> Result<(), FeishuApiError> {
        let path = format!("/open-apis/im/v1/messages/{}/reactions", url_encode_seg(message_id));
        let _ = self
            .call_json(
                reqwest::Method::POST,
                &path,
                Some(json!({ "reaction_type": { "emoji_type": "GLANCE" } })),
            )
            .await?;
        Ok(())
    }

    /// 查询群名称（带内存缓存）。
    pub async fn resolve_chat_name(&self, chat_id: &str) -> Option<String> {
        if chat_id.is_empty() {
            return None;
        }
        if let Some(name) = self
            .chat_names
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(chat_id)
            .cloned()
        {
            return Some(name);
        }
        let path = format!("/open-apis/im/v1/chats/{}", url_encode_seg(chat_id));
        let v = self.call_json(reqwest::Method::GET, &path, None).await.ok()?;
        let name = v.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())?.to_string();
        self.cache_chat_name(chat_id, &name);
        Some(name)
    }

    /// 收集指定群聊内所有成员的 `(open_id -> 飞书昵称)` 并写入内存缓存。
    pub async fn collect_chat_member_names(&self, chat_id: &str) -> HashMap<String, String> {
        let mut collected = HashMap::new();
        let cid = chat_id.trim();
        if cid.is_empty() {
            return collected;
        }
        let path = format!(
            "/open-apis/im/v1/chats/{}/members?member_id_type=open_id&page_size=100",
            url_encode_seg(cid)
        );
        if let Ok(items) = self.paginate_items(&path, 10).await {
            for item in items {
                if let (Some(mid), Some(raw_name)) = (
                    item.get("member_id").and_then(Value::as_str),
                    item.get("name").and_then(Value::as_str),
                ) && let Some(name) = clean_feishu_user_name(raw_name)
                {
                    self.cache_user_name(mid, &name);
                    collected.insert(mid.to_string(), name);
                }
            }
        }
        collected
    }

    /// 扫描机器人已加入的群聊成员，批量收获 `(open_id -> 飞书昵称)` 并预热内存缓存。
    /// 复用扫码应用默认即拥有的 `im:chat:read` + `im:chat.members:read`，不依赖通讯录权限。
    pub async fn collect_bot_chat_member_names(&self, max_chats: u32) -> HashMap<String, String> {
        *self.last_chat_member_scan.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        let mut collected = HashMap::new();
        let Ok(chats) = self.list_bot_chats(max_chats).await else {
            return collected;
        };
        for chat in chats {
            let names = self.collect_chat_member_names(&chat.chat_id).await;
            collected.extend(names);
        }
        collected
    }

    /// 尝试从群成员列表（完整分页，覆盖 >100 人大群）、通讯录单查或机器人已入群成员扫描解析用户真实显示名。
    pub async fn resolve_member_name(&self, chat_id: Option<&str>, open_id: &str) -> Option<String> {
        if open_id.is_empty() {
            return None;
        }
        if let Some(n) = self.cached_user_name(open_id) {
            return Some(n);
        }
        if let Some(cid) = chat_id.filter(|s| !s.is_empty()) {
            let _ = self.collect_chat_member_names(cid).await;
            if let Some(n) = self.cached_user_name(open_id) {
                return Some(n);
            }
        }
        // 兜底 1：若群成员列表权限缺失或为单聊场景，尝试通讯录单查（仅真实昵称时缓存）
        let user_path = format!(
            "/open-apis/contact/v3/users/{}?user_id_type=open_id",
            url_encode_seg(open_id)
        );
        if let Ok(v) = self.call_json(reqwest::Method::GET, &user_path, None).await {
            let name = v
                .pointer("/user/name")
                .or_else(|| v.pointer("/user/en_name"))
                .or_else(|| v.get("name"))
                .and_then(Value::as_str)
                .and_then(clean_feishu_user_name);
            if let Some(n) = name {
                self.cache_user_name(open_id, &n);
                return Some(n);
            }
        }
        // 兜底 2：单聊绑定或缺少 contact:user.base:readonly 权限时，扫描机器人已入群成员（带冷却防刷接口）
        let should_scan = {
            let mut g = self.last_chat_member_scan.lock().unwrap_or_else(|e| e.into_inner());
            let due = g.is_none_or(|t| t.elapsed() >= CHAT_MEMBER_SCAN_COOLDOWN);
            if due {
                *g = Some(Instant::now());
            }
            due
        };
        if should_scan && let Ok(chats) = self.list_bot_chats(50).await {
            for chat in chats {
                if chat_id.is_some_and(|cid| cid == chat.chat_id) {
                    continue;
                }
                let _ = self.collect_chat_member_names(&chat.chat_id).await;
                if let Some(n) = self.cached_user_name(open_id) {
                    return Some(n);
                }
            }
        }
        None
    }

    // ---------------------------------------------------------------- 多维表与云文档读写（M3 源头同步与提单回写）

    /// 解析 Wiki 节点为底层 `(obj_type, obj_token)`（如 `bitable` / `docx`）。
    pub async fn resolve_wiki_node(&self, node_token: &str) -> Result<(String, String), FeishuApiError> {
        let path = format!("/open-apis/wiki/v2/spaces/get_node?token={}", url_encode_seg(node_token));
        let v = self.call_json(reqwest::Method::GET, &path, None).await?;
        let node = v.get("node").unwrap_or(&v);
        let obj_type = node.get("obj_type").and_then(Value::as_str).unwrap_or("").to_string();
        let obj_token = node.get("obj_token").and_then(Value::as_str).unwrap_or("").to_string();
        if obj_token.is_empty() {
            return Err(FeishuApiError::Other("Wiki 节点缺少 obj_token".into()));
        }
        Ok((obj_type, obj_token))
    }

    /// 通用游标分页拉取器：自动沿 `has_more` + `page_token` 拉全页，带重复游标防死循环与 429 退避重试。
    async fn paginate_items(&self, base_path: &str, max_pages: usize) -> Result<Vec<Value>, FeishuApiError> {
        self.read_pages(base_path, max_pages, false).await
    }

    async fn read_pages(&self, base_path: &str, max_pages: usize, strict: bool) -> Result<Vec<Value>, FeishuApiError> {
        let mut all = Vec::new();
        let mut page_token: Option<String> = None;
        let mut seen_tokens = std::collections::HashSet::<String>::new();
        for page in 0..max_pages {
            let path = match page_token.as_deref() {
                Some(pt) => {
                    let sep = if base_path.contains('?') { '&' } else { '?' };
                    format!("{base_path}{sep}page_token={}", url_encode_seg(pt))
                }
                None => base_path.to_string(),
            };
            let v = match self.call_json(reqwest::Method::GET, &path, None).await {
                Ok(v) => v,
                Err(FeishuApiError::RateLimited(wait)) => {
                    tokio::time::sleep(wait.min(Duration::from_secs(5))).await;
                    self.call_json(reqwest::Method::GET, &path, None).await?
                }
                Err(e) => return Err(e),
            };
            if strict && (!v["items"].is_array() || !v["has_more"].is_boolean()) {
                return Err(FeishuApiError::Other("核对记录时分页响应不完整".into()));
            }
            if let Some(items) = v.get("items").and_then(Value::as_array) {
                all.extend(items.iter().cloned());
            }
            let has_more = v.get("has_more").and_then(Value::as_bool).unwrap_or(false);
            if !has_more {
                break;
            }
            let Some(next_tok) = v
                .get("page_token")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
            else {
                if strict {
                    return Err(FeishuApiError::Other("核对记录时缺少分页游标".into()));
                }
                break;
            };
            if !seen_tokens.insert(next_tok.clone()) || page + 1 >= max_pages {
                if strict {
                    return Err(FeishuApiError::Other("核对记录时分页未完成".into()));
                }
                break;
            }
            page_token = Some(next_tok);
        }
        Ok(all)
    }

    /// 枚举多维表格下的全部子表 `(table_id, name)`（完整游标分页）。
    pub async fn list_bitable_tables(&self, app_token: &str) -> Result<Vec<(String, String)>, FeishuApiError> {
        let path = format!(
            "/open-apis/bitable/v1/apps/{}/tables?page_size=100",
            url_encode_seg(app_token)
        );
        let items = self.paginate_items(&path, 30).await?;
        let mut out = Vec::new();
        for t in items {
            if let Some(tid) = t.get("table_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                let name = t.get("name").and_then(Value::as_str).unwrap_or(tid).to_string();
                if !out.iter().any(|(id, _)| id == tid) {
                    out.push((tid.to_string(), name));
                }
            }
        }
        Ok(out)
    }

    /// 获取多维表子表的全部字段定义列表（完整游标分页）。
    pub async fn list_bitable_fields(&self, app_token: &str, table_id: &str) -> Result<Vec<Value>, FeishuApiError> {
        let path = format!(
            "/open-apis/bitable/v1/apps/{}/tables/{}/fields?page_size=100",
            url_encode_seg(app_token),
            url_encode_seg(table_id)
        );
        self.paginate_items(&path, 20).await
    }

    /// 为多维表单选（type=3）/ 多选（type=4）字段追加一个新选项，完整保留原有选项及其 id/color。
    pub async fn add_bitable_field_option(
        &self,
        app_token: &str,
        table_id: &str,
        field: &crate::parser::BitableFieldMeta,
        option_name: &str,
    ) -> Result<(), FeishuApiError> {
        let opt = option_name.trim();
        if opt.is_empty() {
            return Err(FeishuApiError::Other("选项名不能为空".into()));
        }
        if field.field_id.trim().is_empty() {
            return Err(FeishuApiError::Other("字段缺少 field_id，无法新建选项".into()));
        }
        if field.field_type != 3 && field.field_type != 4 {
            return Err(FeishuApiError::Other(format!(
                "字段类型 type={} 不支持新增单选/多选选项",
                field.field_type
            )));
        }
        let mut prop = field
            .raw_property
            .as_ref()
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut options = prop
            .get("options")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| {
                field
                    .options
                    .iter()
                    .map(|o| {
                        let mut m = serde_json::Map::new();
                        if let Some(ref id) = o.id {
                            m.insert("id".into(), json!(id));
                        }
                        m.insert("name".into(), json!(o.name));
                        if let Some(color) = o.color {
                            m.insert("color".into(), json!(color));
                        }
                        Value::Object(m)
                    })
                    .collect()
            });
        let already_exists = options
            .iter()
            .any(|o| o.get("name").and_then(Value::as_str).map(str::trim) == Some(opt));
        if already_exists {
            return Ok(());
        }
        options.push(json!({ "name": opt }));
        prop.insert("options".into(), Value::Array(options));

        let path = format!(
            "/open-apis/bitable/v1/apps/{}/tables/{}/fields/{}",
            url_encode_seg(app_token),
            url_encode_seg(table_id),
            url_encode_seg(&field.field_id)
        );
        let _ = self
            .call_json(
                reqwest::Method::PUT,
                &path,
                Some(json!({
                    "field_name": field.field_name,
                    "type": field.field_type,
                    "property": Value::Object(prop),
                })),
            )
            .await?;
        Ok(())
    }

    /// 拉取多维表子表全部记录（`page_size=500` 完整游标分页，突破单页/5页限制）。
    pub async fn list_bitable_records(&self, app_token: &str, table_id: &str) -> Result<Vec<Value>, FeishuApiError> {
        let path = format!(
            "/open-apis/bitable/v1/apps/{}/tables/{}/records?page_size=500&user_id_type=open_id&automatic_fields=true",
            url_encode_seg(app_token),
            url_encode_seg(table_id)
        );
        self.paginate_items(&path, 100).await
    }

    /// 向多维表子表新增一条源记录（非开发群 `@机器人 #项目 提单` 写飞书源头），返回新建的 `record_id`。
    pub async fn create_bitable_record(
        &self,
        app_token: &str,
        table_id: &str,
        mut fields: Value,
        column: &str,
        write: &devpulse_core::store::bitable::Write,
    ) -> Result<String, FeishuApiError> {
        if let Some(id) = &write.record {
            return Ok(id.clone());
        }
        if write.retry {
            let path = format!(
                "/open-apis/bitable/v1/apps/{}/tables/{}/records?page_size=500",
                url_encode_seg(app_token),
                url_encode_seg(table_id)
            );
            let records = self
                .read_pages(&path, 100, true)
                .await
                .map_err(|e| FeishuApiError::Other(format!("无法核对已写记录：{e}")))?;
            if let Some(id) = find_bitable_record(&records, &write.token).map_err(FeishuApiError::Other)? {
                return Ok(id);
            }
        }
        mark_bitable_fields(&mut fields, column, &write.token).map_err(FeishuApiError::Other)?;
        let path = format!(
            "/open-apis/bitable/v1/apps/{}/tables/{}/records?user_id_type=open_id&client_token={}",
            url_encode_seg(app_token),
            url_encode_seg(table_id),
            write.token
        );
        let v = self
            .call_json(reqwest::Method::POST, &path, Some(json!({ "fields": fields })))
            .await?;
        let rid = v
            .pointer("/record/record_id")
            .or_else(|| v.get("record_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if rid.is_empty() {
            return Err(FeishuApiError::Other("飞书未返回新建记录 record_id".into()));
        }
        Ok(rid)
    }

    /// 读取单条多维表记录（用于引用补充回写时保留原描述与 `[DevPulse:...]` 幂等标记）。
    pub async fn get_bitable_record(
        &self,
        app_token: &str,
        table_id: &str,
        record_id: &str,
    ) -> Result<Value, FeishuApiError> {
        let path = format!(
            "/open-apis/bitable/v1/apps/{}/tables/{}/records/{}?user_id_type=open_id",
            url_encode_seg(app_token),
            url_encode_seg(table_id),
            url_encode_seg(record_id)
        );
        let v = self.call_json(reqwest::Method::GET, &path, None).await?;
        Ok(v.get("record").cloned().unwrap_or(v))
    }

    /// 回写多维表记录字段（认领时回写负责人/处理中、完成时回写待验收与处理摘要）。
    pub async fn update_bitable_record(
        &self,
        app_token: &str,
        table_id: &str,
        record_id: &str,
        fields: Value,
    ) -> Result<(), FeishuApiError> {
        self.update_bitable_record_with_response(app_token, table_id, record_id, fields)
            .await
            .map(|_| ())
    }

    /// 同 `update_bitable_record`，但返回飞书响应中回显的 `record`（含人员列实显 `name`），
    /// 供 Hub 立即核对飞书真实展示身份并自愈成员飞书实名。
    pub async fn update_bitable_record_with_response(
        &self,
        app_token: &str,
        table_id: &str,
        record_id: &str,
        fields: Value,
    ) -> Result<Option<Value>, FeishuApiError> {
        let path = format!(
            "/open-apis/bitable/v1/apps/{}/tables/{}/records/{}?user_id_type=open_id",
            url_encode_seg(app_token),
            url_encode_seg(table_id),
            url_encode_seg(record_id)
        );
        let v = self
            .call_json(reqwest::Method::PUT, &path, Some(json!({ "fields": fields })))
            .await?;
        let record = v
            .get("record")
            .filter(|r| r.is_object())
            .cloned()
            .or_else(|| v.get("fields").is_some().then_some(v));
        Ok(record)
    }

    /// 拉取云文档/多维表全部评论列表（完整游标分页）。
    ///
    /// 对 `bitable` 真实发起 `file_type=bitable` 查询以支持多维表 `@` 评论同步（如 `#H-21` 链路）；
    /// 仅当飞书服务端实际返回 `99992402` 时降级为空列表，绝不前置跳过查询。
    /// 未解析的 `wiki` 节点需先通过 `resolve_wiki_node` 解出底层类型后再调用。
    pub async fn list_drive_comments(&self, file_token: &str, file_type: &str) -> Result<Vec<Value>, FeishuApiError> {
        let Some(ft) = normalize_drive_comment_file_type(file_type, file_token, None) else {
            return Ok(Vec::new());
        };
        let path = format!(
            "/open-apis/drive/v1/files/{}/comments?file_type={}&page_size=100&user_id_type=open_id",
            url_encode_seg(file_token),
            url_encode_seg(ft)
        );
        match self.paginate_items(&path, 50).await {
            Ok(items) => Ok(items),
            Err(e) if ft == "docx" && e.to_string().contains("99992402") => {
                // 兼容旧版云文档（doc）被 URL 归为 docx 时自动用 file_type=doc 重试一次
                let fallback = format!(
                    "/open-apis/drive/v1/files/{}/comments?file_type=doc&page_size=100&user_id_type=open_id",
                    url_encode_seg(file_token),
                );
                self.paginate_items(&fallback, 50).await
            }
            Err(e) if ft == "bitable" && e.to_string().contains("99992402") => {
                // 仅在飞书服务端实际拒绝 bitable 评论（99992402）时优雅降级为空列表，不阻断同步
                Ok(Vec::new())
            }
            Err(e) => Err(e),
        }
    }

    /// 在飞书云文档/多维表添加一条全局/全文评论（飞书官方 `POST /open-apis/drive/v1/files/{token}/comments`，`reply_list` 结构）。
    pub async fn create_drive_global_comment(
        &self,
        file_token: &str,
        file_type: &str,
        text: &str,
    ) -> Result<(), FeishuApiError> {
        let Some(ft) = normalize_drive_comment_file_type(file_type, file_token, None) else {
            return Err(FeishuApiError::Other(format!(
                "飞书原生评论接口不支持 file_type={file_type}（支持 doc/docx/sheet/bitable/file/slides，wiki 节点须先解析为底层文档类型）"
            )));
        };
        let path = format!(
            "/open-apis/drive/v1/files/{}/comments?file_type={}&user_id_type=open_id",
            url_encode_seg(file_token),
            url_encode_seg(ft)
        );
        let body = json!({
            "reply_list": {
                "replies": [
                    {
                        "content": {
                            "elements": [
                                {
                                    "type": "text_run",
                                    "text_run": { "text": text }
                                }
                            ]
                        }
                    }
                ]
            }
        });
        match self.call_json(reqwest::Method::POST, &path, Some(body.clone())).await {
            Ok(_) => Ok(()),
            Err(e) if ft == "docx" && e.to_string().contains("99992402") => {
                let fallback_path = format!(
                    "/open-apis/drive/v1/files/{}/comments?file_type=doc&user_id_type=open_id",
                    url_encode_seg(file_token),
                );
                let _ = self.call_json(reqwest::Method::POST, &fallback_path, Some(body)).await?;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// 标记飞书云文档指定评论为已解决/未解决（飞书官方 `PATCH /open-apis/drive/v1/files/{token}/comments/{comment_id}`）。
    pub async fn patch_drive_comment_solved(
        &self,
        file_token: &str,
        file_type: &str,
        comment_id: &str,
        is_solved: bool,
    ) -> Result<(), FeishuApiError> {
        let Some(ft) = normalize_drive_comment_file_type(file_type, file_token, None) else {
            return Ok(());
        };
        let path = format!(
            "/open-apis/drive/v1/files/{}/comments/{}?file_type={}",
            url_encode_seg(file_token),
            url_encode_seg(comment_id),
            url_encode_seg(ft)
        );
        let _ = self
            .call_json(reqwest::Method::PATCH, &path, Some(json!({ "is_solved": is_solved })))
            .await?;
        Ok(())
    }

    /// 分页拉取飞书云文档/多维表指定评论下的全部回复（飞书官方 `GET /open-apis/drive/v1/files/{token}/comments/{comment_id}/replies`）。
    pub async fn list_drive_comment_replies(
        &self,
        file_token: &str,
        file_type: &str,
        comment_id: &str,
    ) -> Result<Vec<Value>, FeishuApiError> {
        let cid = comment_id.trim();
        if cid.is_empty() {
            return Ok(Vec::new());
        }
        let Some(ft) = normalize_drive_comment_file_type(file_type, file_token, None) else {
            return Ok(Vec::new());
        };
        let path = format!(
            "/open-apis/drive/v1/files/{}/comments/{}/replies?file_type={}&page_size=100&user_id_type=open_id",
            url_encode_seg(file_token),
            url_encode_seg(cid),
            url_encode_seg(ft)
        );
        match self.paginate_items(&path, 50).await {
            Ok(items) => Ok(items),
            Err(e) if ft == "docx" && e.to_string().contains("99992402") => {
                let fallback = format!(
                    "/open-apis/drive/v1/files/{}/comments/{}/replies?file_type=doc&page_size=100&user_id_type=open_id",
                    url_encode_seg(file_token),
                    url_encode_seg(cid),
                );
                self.paginate_items(&fallback, 50).await
            }
            Err(e) => Err(e),
        }
    }

    /// 删除飞书云文档/多维表指定评论下的一条回复（飞书官方 `DELETE /open-apis/drive/v1/files/{token}/comments/{comment_id}/replies/{reply_id}`）。
    pub async fn delete_drive_comment_reply(
        &self,
        file_token: &str,
        file_type: &str,
        comment_id: &str,
        reply_id: &str,
    ) -> Result<(), FeishuApiError> {
        let cid = comment_id.trim();
        let rid = reply_id.trim();
        if cid.is_empty() || rid.is_empty() {
            return Ok(());
        }
        let Some(ft) = normalize_drive_comment_file_type(file_type, file_token, None) else {
            return Ok(());
        };
        let path = format!(
            "/open-apis/drive/v1/files/{}/comments/{}/replies/{}?file_type={}",
            url_encode_seg(file_token),
            url_encode_seg(cid),
            url_encode_seg(rid),
            url_encode_seg(ft)
        );
        match self.call_json(reqwest::Method::DELETE, &path, None).await {
            Ok(_) => Ok(()),
            Err(e) if ft == "docx" && e.to_string().contains("99992402") => {
                let fallback = format!(
                    "/open-apis/drive/v1/files/{}/comments/{}/replies/{}?file_type=doc",
                    url_encode_seg(file_token),
                    url_encode_seg(cid),
                    url_encode_seg(rid),
                );
                let _ = self.call_json(reqwest::Method::DELETE, &fallback, None).await?;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// 在飞书云文档指定评论下回复一条文本（用于评论来源胶囊认领/回复/完成/取消回写）。
    ///
    /// 飞书开放平台 Drive v1 的 `/comments/{comment_id}/replies` 在标准文档中仅开放 `GET/PUT/DELETE`，
    /// 若 `POST .../replies` 返回 `99992402` / `404` / `405`，自动降级调用官方「添加全文评论」接口
    /// （`POST /open-apis/drive/v1/files/{token}/comments`，`reply_list` 请求体），确保回写不因接口限制失败。
    pub async fn reply_drive_comment(
        &self,
        file_token: &str,
        file_type: &str,
        comment_id: &str,
        text: &str,
    ) -> Result<CommentWritebackMode, FeishuApiError> {
        let Some(ft) = normalize_drive_comment_file_type(file_type, file_token, None) else {
            return Err(FeishuApiError::Other(format!(
                "飞书原生评论接口不支持 file_type={file_type}（支持 doc/docx/sheet/bitable/file/slides，wiki 节点须先解析为底层文档类型）"
            )));
        };
        let path = format!(
            "/open-apis/drive/v1/files/{}/comments/{}/replies?file_type={}&user_id_type=open_id",
            url_encode_seg(file_token),
            url_encode_seg(comment_id),
            url_encode_seg(ft)
        );
        let body = json!({
            "content": {
                "elements": [
                    {
                        "type": "text_run",
                        "text_run": { "text": text }
                    }
                ]
            }
        });
        match self.call_json(reqwest::Method::POST, &path, Some(body)).await {
            Ok(_) => Ok(CommentWritebackMode::ThreadReply),
            Err(first_err) if is_comment_endpoint_or_param_mismatch(&first_err) => {
                self.create_drive_global_comment(file_token, ft, text)
                    .await
                    .map(|()| CommentWritebackMode::GlobalCommentFallback)
                    .map_err(|fallback_err| {
                        FeishuApiError::Other(format!(
                            "原生楼中回复失败（{first_err}），降级全文评论亦失败（{fallback_err}）"
                        ))
                    })
            }
            Err(e) => Err(e),
        }
    }

    /// 拉取飞书新版云文档（docx）全部内容块（`page_size=500` 完整游标分页），用于自动转 Markdown 沉淀至项目共享知识库。
    pub async fn list_docx_blocks(&self, document_id: &str) -> Result<Vec<Value>, FeishuApiError> {
        let path = format!(
            "/open-apis/docx/v1/documents/{}/blocks?page_size=500&document_revision_id=-1&user_id_type=open_id",
            url_encode_seg(document_id)
        );
        self.paginate_items(&path, 60).await
    }

    /// 查询机器人当前已加入的群聊列表（使用已有 `im:chat:read` 权限，仅取前 `page_size` 条）。
    pub async fn list_bot_chats(&self, page_size: u32) -> Result<Vec<BotChatSummary>, FeishuApiError> {
        let sz = page_size.clamp(1, 50);
        let path = format!("/open-apis/im/v1/chats?page_size={sz}");
        let data = self.call_json(reqwest::Method::GET, &path, None).await?;
        let items = data
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(items
            .into_iter()
            .filter_map(|it| {
                let chat_id = it.get("chat_id").and_then(Value::as_str)?.trim().to_string();
                if chat_id.is_empty() {
                    return None;
                }
                let name = it
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("未命名群聊")
                    .to_string();
                Some(BotChatSummary { chat_id, name })
            })
            .collect())
    }

    /// 执行飞书 5 步流水线自动体检：
    /// 1) 应用凭据有效（tenant_access_token）
    /// 2) 机器人能力与版本发布（bot/v3/info + 长连接状态）
    /// 3) 可用范围与机器人入群状态（im/v1/chats + 最近发送错误）
    /// 4) 已绑定多维表格/云文档的应用权限与文档协作者权限探针
    /// 5) 双向消息验证回执状态
    pub async fn run_diagnostics(
        &self,
        ws_status: &crate::BotStatusSnapshot,
        targets: &[FeishuDocTarget],
        verified_at: Option<i64>,
    ) -> FeishuDiagnosticsReport {
        self.run_diagnostics_with(ws_status, targets, verified_at, self).await
    }

    /// 同 [`Self::run_diagnostics`]，但用 `doc_api` 检查文档：聊天与文档分属两个应用时，
    /// 不能拿聊天机器人的权限去判断文档是否可读。
    pub async fn run_diagnostics_with(
        &self,
        ws_status: &crate::BotStatusSnapshot,
        targets: &[FeishuDocTarget],
        verified_at: Option<i64>,
        doc_api: &FeishuBotApi,
    ) -> FeishuDiagnosticsReport {
        let console_version_url = self.app_console_url();
        let console_auth_url = self.app_auth_url();
        let console_security_url = self.app_security_url();
        let mut checks: Vec<FeishuDiagCheck> = Vec::new();
        let mut bot_name: Option<String> = ws_status.bot_name.clone();
        let mut bot_open_id: Option<String> = ws_status.bot_open_id.clone();
        let mut chats: Vec<BotChatSummary> = Vec::new();
        let mut docs: Vec<FeishuDocDiagItem> = Vec::new();

        // 1. 应用凭证
        let cred_ok = match self.tenant_token(true).await {
            Ok(_) => {
                checks.push(FeishuDiagCheck {
                    id: "credentials".into(),
                    title: "应用凭证有效".into(),
                    status: "ok".into(),
                    summary: "已成功换取飞书 tenant_access_token".into(),
                    detail: None,
                    error_code: None,
                    fix_label: None,
                    fix_url: None,
                    fix_steps: Vec::new(),
                });
                true
            }
            Err(e) => {
                let raw = e.to_string();
                checks.push(FeishuDiagCheck {
                    id: "credentials".into(),
                    title: "应用凭证有效".into(),
                    status: "error".into(),
                    summary: "应用 App ID 或 App Secret 无效，无法换取令牌".into(),
                    detail: Some(raw.clone()),
                    error_code: extract_feishu_code(&raw),
                    fix_label: Some("打开飞书开放平台核对凭据".into()),
                    fix_url: Some(console_version_url.clone()),
                    fix_steps: vec![
                        "核对 App ID 与 App Secret 是否来自同一个自建应用".into(),
                        "或在 DevPulse 中重新扫码创建并覆盖应用凭据".into(),
                    ],
                });
                false
            }
        };

        // 2. 机器人启用与版本发布
        let mut bot_ok = false;
        if cred_ok {
            match self.bot_info().await {
                Ok(info) => {
                    bot_name = Some(info.app_name.clone());
                    bot_open_id = Some(info.open_id.clone());
                    if ws_status.state == crate::BotConnectionState::Connected {
                        bot_ok = true;
                        checks.push(FeishuDiagCheck {
                            id: "bot_release".into(),
                            title: "机器人启用与版本发布".into(),
                            status: "ok".into(),
                            summary: format!("机器人「{}」已启用且实时通道已连通", info.app_name),
                            detail: None,
                            error_code: None,
                            fix_label: None,
                            fix_url: None,
                            fix_steps: Vec::new(),
                        });
                    } else if ws_status.state == crate::BotConnectionState::NotReady {
                        checks.push(FeishuDiagCheck {
                            id: "bot_release".into(),
                            title: "机器人启用与版本发布".into(),
                            status: "error".into(),
                            summary: "应用尚未发布版本或未在事件/回调配置中开启长连接".into(),
                            detail: ws_status.reason.clone(),
                            error_code: ws_status.last_error_code.clone(),
                            fix_label: Some("直达开放平台「版本管理与发布」".into()),
                            fix_url: Some(console_version_url.clone()),
                            fix_steps: vec![
                                "前往开放平台「事件与回调」，确认订阅方式已选「使用长连接接收事件」".into(),
                                "前往「版本管理与发布」创建新版本，将可用范围改为全部成员或指定部门并点击发布".into(),
                                "发布生效后返回 DevPulse 点「重连」与「重新体检」".into(),
                            ],
                        });
                    } else {
                        checks.push(FeishuDiagCheck {
                            id: "bot_release".into(),
                            title: "机器人启用与版本发布".into(),
                            status: "warn".into(),
                            summary: format!("机器人「{}」接口可用，但实时通道当前未连接", info.app_name),
                            detail: ws_status.reason.clone(),
                            error_code: ws_status.last_error_code.clone(),
                            fix_label: Some("检查版本发布与连接状态".into()),
                            fix_url: Some(console_version_url.clone()),
                            fix_steps: vec![
                                "确认已开启机器人连接开关并点击「重连」".into(),
                                "若持续失败，请检查服务器/本机网络及开放平台是否已发布版本".into(),
                            ],
                        });
                    }
                }
                Err(e) => {
                    let raw = e.to_string();
                    checks.push(FeishuDiagCheck {
                        id: "bot_release".into(),
                        title: "机器人启用与版本发布".into(),
                        status: "error".into(),
                        summary: "无法获取机器人信息：应用可能未启用机器人能力或未发布版本".into(),
                        detail: Some(raw.clone()),
                        error_code: extract_feishu_code(&raw),
                        fix_label: Some("前往开放平台发布版本".into()),
                        fix_url: Some(console_version_url.clone()),
                        fix_steps: vec![
                            "在开放平台「添加应用能力」确认已开启「机器人」".into(),
                            "在「版本管理与发布」创建并发布版本后重新体检".into(),
                        ],
                    });
                }
            }
        } else {
            checks.push(FeishuDiagCheck {
                id: "bot_release".into(),
                title: "机器人启用与版本发布".into(),
                status: "skipped".into(),
                summary: "需先修复应用凭证后再检测".into(),
                detail: None,
                error_code: None,
                fix_label: None,
                fix_url: None,
                fix_steps: Vec::new(),
            });
        }

        // 3. 可用范围与机器人入群状态
        if cred_ok {
            let last_send_err = ws_status.last_send_error.clone().filter(|s| !s.trim().is_empty());
            match self.list_bot_chats(20).await {
                Ok(list) => {
                    chats = list;
                    if let Some(ref send_err) = last_send_err {
                        checks.push(FeishuDiagCheck {
                            id: "scope_chats".into(),
                            title: "可用范围与群聊可达性".into(),
                            status: "error".into(),
                            summary: "近期发消息/拉群曾被飞书拒绝，疑似应用「可用范围」未覆盖全部目标成员".into(),
                            detail: Some(send_err.clone()),
                            error_code: extract_feishu_code(send_err),
                            fix_label: Some("直达「版本管理与发布」扩大可用范围".into()),
                            fix_url: Some(console_version_url.clone()),
                            fix_steps: vec![
                                "前往开放平台「版本管理与发布」创建新版本".into(),
                                "将「可用范围」改为全部成员或包含项目同事的部门并点击发布".into(),
                                "发布生效后在下方第 5 步发送验证消息复测".into(),
                            ],
                        });
                    } else if chats.is_empty() {
                        let bname = bot_name.as_deref().unwrap_or("机器人");
                        checks.push(FeishuDiagCheck {
                            id: "scope_chats".into(),
                            title: "可用范围与群聊可达性".into(),
                            status: "warn".into(),
                            summary: "机器人已就绪，但当前尚未被拉进任何飞书群".into(),
                            detail: Some("如需群聊 @机器人 提单/派活，请先将机器人添加到目标群；若仅单聊使用可忽略。".into()),
                            error_code: None,
                            fix_label: Some("检查可用范围设置".into()),
                            fix_url: Some(console_version_url.clone()),
                            fix_steps: vec![
                                format!("打开目标飞书群 → 右上角群设置 → 群机器人 → 添加机器人 → 搜索「{bname}」"),
                                "若搜索不到或提示不在可用范围内，请先点击上方按钮扩大应用可用范围并发布版本".into(),
                                "加群完成后点击「重新体检」即可看到已入群列表".into(),
                            ],
                        });
                    } else {
                        let preview = chats
                            .iter()
                            .take(3)
                            .map(|c| c.name.as_str())
                            .collect::<Vec<_>>()
                            .join("、");
                        let more = if chats.len() > 3 {
                            format!(" 等 {} 个群", chats.len())
                        } else {
                            format!("（共 {} 个群）", chats.len())
                        };
                        checks.push(FeishuDiagCheck {
                            id: "scope_chats".into(),
                            title: "可用范围与群聊可达性".into(),
                            status: "ok".into(),
                            summary: format!("机器人已加入：{preview}{more}"),
                            detail: None,
                            error_code: None,
                            fix_label: None,
                            fix_url: None,
                            fix_steps: Vec::new(),
                        });
                    }
                }
                Err(e) => {
                    let raw = e.to_string();
                    let code = extract_feishu_code(&raw);
                    let is_scope = raw.contains("99991672") || raw.contains("99991679");
                    checks.push(FeishuDiagCheck {
                        id: "scope_chats".into(),
                        title: "可用范围与群聊可达性".into(),
                        status: "error".into(),
                        summary: if is_scope {
                            "应用缺少群聊读取权限（im:chat:read）或版本未发布生效".into()
                        } else {
                            "查询机器人群列表失败，疑似应用可用范围未开放或未发布".into()
                        },
                        detail: Some(raw),
                        error_code: code,
                        fix_label: Some(if is_scope {
                            "直达「权限管理」补齐权限".into()
                        } else {
                            "直达「版本管理与发布」修改可用范围".into()
                        }),
                        fix_url: Some(if is_scope {
                            console_auth_url.clone()
                        } else {
                            console_version_url.clone()
                        }),
                        fix_steps: vec![
                            "在开放平台确认已开通 im:chat:read 与 im:message 权限".into(),
                            "在「版本管理与发布」将可用范围设为全部成员或指定部门并发布版本".into(),
                        ],
                    });
                }
            }
        } else {
            checks.push(FeishuDiagCheck {
                id: "scope_chats".into(),
                title: "可用范围与群聊可达性".into(),
                status: "skipped".into(),
                summary: "需先修复应用凭证后再检测".into(),
                detail: None,
                error_code: None,
                fix_label: None,
                fix_url: None,
                fix_steps: Vec::new(),
            });
        }

        // 4. 文档 / 多维表格协作者与 API 权限自动探针
        if !cred_ok {
            checks.push(FeishuDiagCheck {
                id: "doc_permissions".into(),
                title: "表格 / 文档协作者权限".into(),
                status: "skipped".into(),
                summary: "需先修复应用凭证后再检测".into(),
                detail: None,
                error_code: None,
                fix_label: None,
                fix_url: None,
                fix_steps: Vec::new(),
            });
        } else if targets.is_empty() {
            checks.push(FeishuDiagCheck {
                id: "doc_permissions".into(),
                title: "表格 / 文档协作者权限".into(),
                status: "skipped".into(),
                summary: "当前尚未绑定多维表格或云文档（绑定后将自动体检权限）".into(),
                detail: None,
                error_code: None,
                fix_label: None,
                fix_url: None,
                fix_steps: Vec::new(),
            });
        } else {
            let bname = bot_name.as_deref().unwrap_or("机器人");
            for t in targets.iter().take(6) {
                let probe_res = doc_api.probe_doc_target(t).await;
                match probe_res {
                    Ok(msg) => docs.push(FeishuDocDiagItem {
                        title: t.title.clone(),
                        url: t.url.clone(),
                        status: "ok".into(),
                        summary: msg,
                        error_code: None,
                        fix_steps: Vec::new(),
                        fix_url: None,
                    }),
                    Err(e) => {
                        let raw = e.to_string();
                        docs.push(classify_feishu_doc_error(
                            t,
                            &raw,
                            bname,
                            &doc_api.app_auth_url(),
                        ));
                    }
                }
            }
            let failed_docs: Vec<&FeishuDocDiagItem> = docs.iter().filter(|d| d.status != "ok").collect();
            if failed_docs.is_empty() {
                checks.push(FeishuDiagCheck {
                    id: "doc_permissions".into(),
                    title: "表格 / 文档协作者权限".into(),
                    status: "ok".into(),
                    summary: format!("已验证 {} 篇绑定表格/文档的读取权限均正常", docs.len()),
                    detail: None,
                    error_code: None,
                    fix_label: None,
                    fix_url: None,
                    fix_steps: Vec::new(),
                });
            } else {
                let first = failed_docs[0];
                let has_collab = failed_docs.iter().any(|d| d.status == "missing_collaborator");
                let has_scope = failed_docs.iter().any(|d| d.status == "missing_app_scope");
                checks.push(FeishuDiagCheck {
                    id: "doc_permissions".into(),
                    title: "表格 / 文档协作者权限".into(),
                    status: "error".into(),
                    summary: if has_collab && !has_scope {
                        format!("{} 篇表格/文档尚未将「{bname}」添加为文档应用/协作者", failed_docs.len())
                    } else if has_scope && !has_collab {
                        format!("应用缺少多维表格/文档 API 权限，影响 {} 篇绑定文档", failed_docs.len())
                    } else {
                        format!("{} / {} 篇绑定表格/文档存在权限异常", failed_docs.len(), docs.len())
                    },
                    detail: Some(format!("{}：{}", first.title, first.summary)),
                    error_code: first.error_code.clone(),
                    fix_label: Some(if first.status == "missing_app_scope" {
                        "直达开放平台「权限管理」".into()
                    } else {
                        "打开该飞书文档添加协作者".into()
                    }),
                    fix_url: first.fix_url.clone().or_else(|| Some(console_auth_url.clone())),
                    fix_steps: first.fix_steps.clone(),
                });
            }
        }

        // 5. 双向验证回执状态
        if let Some(ts) = verified_at {
            checks.push(FeishuDiagCheck {
                id: "verify_roundtrip".into(),
                title: "验证消息双向回执".into(),
                status: "ok".into(),
                summary: "已完成飞书验证卡片发送与按钮回传确认".into(),
                detail: Some(format!("验证时间戳：{ts}")),
                error_code: None,
                fix_label: None,
                fix_url: None,
                fix_steps: Vec::new(),
            });
        } else {
            checks.push(FeishuDiagCheck {
                id: "verify_roundtrip".into(),
                title: "验证消息双向回执".into(),
                status: "warn".into(),
                summary: "尚未完成端到端双向验证，建议在步骤 5 发送测试卡片确认".into(),
                detail: None,
                error_code: None,
                fix_label: None,
                fix_url: None,
                fix_steps: vec![
                    "点击下方「发送验证消息测试」".into(),
                    "在飞书私聊中点卡片上的「确认收到（完成验证）」按钮，桌面端即刻亮绿".into(),
                ],
            });
        }

        let overall_ok = cred_ok
            && bot_ok
            && !checks.iter().any(|c| c.status == "error");

        FeishuDiagnosticsReport {
            checked_at: crate::now_ms(),
            brand: self.brand,
            app_id: self.creds.app_id.clone(),
            bot_name,
            bot_open_id,
            overall_ok,
            checks,
            chats,
            docs,
            console_version_url,
            console_auth_url,
            console_security_url,
        }
    }

    async fn probe_doc_target(&self, target: &FeishuDocTarget) -> Result<String, FeishuApiError> {
        let token = target.doc_token.trim();
        if token.is_empty() {
            return Err(FeishuApiError::Other("缺少文档 token".into()));
        }
        match target.doc_type.as_str() {
            "wiki" => {
                let (obj_type, obj_token) = self.resolve_wiki_node(token).await?;
                if obj_type == "bitable" {
                    let tables = self.list_bitable_tables(&obj_token).await?;
                    let tid = target
                        .table_id
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| tables.first().map(|(id, _)| id.as_str()));
                    if let Some(tid) = tid {
                        let fields = self.list_bitable_fields(&obj_token, tid).await?;
                        return Ok(format!("知识库多维表可读（{} 张子表，{} 列字段）", tables.len(), fields.len()));
                    }
                    Ok(format!("知识库多维表可读（{} 张子表）", tables.len()))
                } else {
                    self.doc_title_and_tables(&obj_type, &obj_token).await?;
                    Ok("知识库文档可读".into())
                }
            }
            "bitable" => {
                let tables = self.list_bitable_tables(token).await?;
                let tid = target
                    .table_id
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| tables.first().map(|(id, _)| id.as_str()));
                if let Some(tid) = tid {
                    let fields = self.list_bitable_fields(token, tid).await?;
                    return Ok(format!("多维表可读（{} 张子表，{} 列字段）", tables.len(), fields.len()));
                }
                Ok(format!("多维表可读（{} 张子表）", tables.len()))
            }
            other => {
                self.doc_title_and_tables(other, token).await?;
                Ok(if other == "sheet" { "表格可读" } else { "云文档可读" }.into())
            }
        }
    }

    /// 读取文档标题与子表数量，同时验证读取权限（`wiki` 需先解析为底层类型）。
    async fn doc_title_and_tables(&self, doc_type: &str, token: &str) -> Result<(Option<String>, Option<usize>), FeishuApiError> {
        let seg = url_encode_seg(token);
        let title_at = |v: &Value, ptr: &str| {
            v.pointer(ptr).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
        };
        match doc_type {
            "bitable" => {
                let app = self.call_json(reqwest::Method::GET, &format!("/open-apis/bitable/v1/apps/{seg}"), None).await?;
                let tables = self.list_bitable_tables(token).await?;
                Ok((title_at(&app, "/app/name"), Some(tables.len())))
            }
            "sheet" => {
                let meta = self.call_json(reqwest::Method::GET, &format!("/open-apis/sheets/v3/spreadsheets/{seg}"), None).await?;
                let sheets = self
                    .call_json(reqwest::Method::GET, &format!("/open-apis/sheets/v3/spreadsheets/{seg}/sheets/query"), None)
                    .await?;
                let n = sheets.get("sheets").and_then(Value::as_array).map(Vec::len);
                Ok((title_at(&meta, "/spreadsheet/title"), n))
            }
            _ => {
                let doc = self.call_json(reqwest::Method::GET, &format!("/open-apis/docx/v1/documents/{seg}"), None).await?;
                Ok((title_at(&doc, "/document/title"), None))
            }
        }
    }

    /// 是否有这篇文档的编辑权限；没有查询权限或接口异常时返回 `None`（不确定），不猜测。
    async fn can_edit_doc(&self, doc_type: &str, token: &str) -> Option<bool> {
        let path = format!(
            "/open-apis/drive/v1/permissions/{}/members/auth?type={doc_type}&action=edit",
            url_encode_seg(token)
        );
        self.call_json(reqwest::Method::GET, &path, None)
            .await
            .ok()?
            .get("auth_result")
            .and_then(Value::as_bool)
    }

    /// 关联前核验一篇文档：能否读取、标题、子表数量与是否可编辑。权限问题以 `status` 返回而非报错。
    pub async fn probe_doc(&self, target: &FeishuDocTarget, bot_name: &str) -> FeishuDocProbe {
        let res = async {
            let token = target.doc_token.trim();
            let (kind, token) = if target.doc_type == "wiki" {
                self.resolve_wiki_node(token).await?
            } else {
                (target.doc_type.clone(), token.to_string())
            };
            let (title, tables) = self.doc_title_and_tables(&kind, &token).await?;
            let can_write = self.can_edit_doc(&kind, &token).await;
            Ok::<_, FeishuApiError>((kind, title, tables, can_write))
        }
        .await;
        match res {
            Ok((doc_type, title, subtable_count, can_write)) => FeishuDocProbe {
                ok: true,
                status: "ok".into(),
                doc_type,
                title,
                subtable_count,
                can_write,
                error_code: None,
                detail: None,
                fix_url: None,
            },
            Err(e) => {
                let item = classify_feishu_doc_error(target, &e.to_string(), bot_name, &self.app_auth_url());
                FeishuDocProbe {
                    ok: false,
                    status: item.status,
                    doc_type: target.doc_type.clone(),
                    title: None,
                    subtable_count: None,
                    can_write: None,
                    error_code: item.error_code,
                    detail: Some(e.to_string()),
                    fix_url: item.fix_url,
                }
            }
        }
    }

    /// 读取机器人线上版本的可见范围，判断是否已对创建者以外的人开放。
    ///
    /// 扫码创建的机器人一开始就是已发布状态，但只有创建者能看见，所以「能连上」不代表同事能用；
    /// 这里只认线上版本里真实的可见名单，读不到（多为旧机器人缺少权限）时返回 `unknown`。
    pub async fn app_visibility(&self) -> AppVisibility {
        let unknown = AppVisibility { state: "unknown".into(), pending_review: false };
        let Ok(info) = self
            .call_json(reqwest::Method::GET, "/open-apis/application/v6/applications/me?lang=zh_cn", None)
            .await
        else {
            return unknown;
        };
        let app = info.get("app").unwrap_or(&info);
        let text = |k: &str| app.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        let pending_review = text("unaudit_version_id").is_some();
        let Some(version) = text("online_version_id") else {
            return AppVisibility { pending_review, ..unknown };
        };
        let path = format!(
            "/open-apis/application/v6/applications/me/app_versions/{}?lang=zh_cn",
            url_encode_seg(version)
        );
        let Ok(ver) = self.call_json(reqwest::Method::GET, &path, None).await else {
            return AppVisibility { pending_review, ..unknown };
        };
        let Some(vis) = ver.pointer("/app_version/remark/visibility").filter(|v| v.is_object()) else {
            return AppVisibility { pending_review, ..unknown };
        };
        let ids = |k: &str| {
            vis.pointer(&format!("/visible_list/{k}"))
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        let owners = [text("creator_id"), app.pointer("/owner/owner_id").and_then(Value::as_str)];
        let open = vis.get("is_all").and_then(Value::as_bool) == Some(true)
            || !ids("department_ids").is_empty()
            || !ids("group_ids").is_empty()
            || ids("open_ids").iter().any(|id| !owners.contains(&Some(id)));
        AppVisibility {
            state: if open { "open" } else { "creator_only" }.into(),
            pending_review,
        }
    }

    async fn post_message(
        &self,
        place: &ChatPlace,
        reply_to: Option<&str>,
        msg_type: &str,
        content: &str,
    ) -> Result<String, FeishuApiError> {
        let mut uuid_bytes = [0u8; 16];
        let _ = getrandom::fill(&mut uuid_bytes);
        let uuid = hex::encode(uuid_bytes);

        if let Some(parent_id) = reply_to.filter(|s| !s.is_empty()) {
            let path = format!("/open-apis/im/v1/messages/{}/reply", url_encode_seg(parent_id));
            match self
                .call_json(
                    reqwest::Method::POST,
                    &path,
                    Some(json!({
                        "msg_type": msg_type,
                        "content": content,
                        "uuid": uuid,
                    })),
                )
                .await
            {
                Ok(v) => {
                    let mid = v
                        .get("message_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    self.remember_sent(&mid);
                    return Ok(mid);
                }
                Err(FeishuApiError::Other(ref m))
                | Err(FeishuApiError::NotAllowed(ref m))
                    if m.contains("230011") || m.contains("231003") =>
                {
                    // 原消息已撤回或不存在：降级直发到原会话
                }
                Err(e) => return Err(e),
            }
        }

        let id_type = match place.kind {
            ChatKind::Dm if place.id.starts_with("oc_") => "chat_id",
            ChatKind::Dm => "open_id",
            ChatKind::Group => "chat_id",
        };
        let path = format!("/open-apis/im/v1/messages?receive_id_type={id_type}");
        let v = self
            .call_json(
                reqwest::Method::POST,
                &path,
                Some(json!({
                    "receive_id": place.id,
                    "msg_type": msg_type,
                    "content": content,
                    "uuid": uuid,
                })),
            )
            .await?;
        let mid = v
            .get("message_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        self.remember_sent(&mid);
        Ok(mid)
    }

    pub async fn call_json(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, FeishuApiError> {
        for attempt in 0..2 {
            let token = self.tenant_token(attempt > 0).await?;
            let url = format!("{}{path}", self.open_base);
            let mut req = self.http.request(method.clone(), &url).bearer_auth(&token);
            if let Some(ref b) = body {
                req = req.json(b);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| FeishuApiError::Other(format!("{path} 请求失败：{e}")))?;
            let status = resp.status().as_u16();
            if status == 429 {
                let secs = resp
                    .headers()
                    .get("x-ogw-ratelimit-reset")
                    .or_else(|| resp.headers().get("retry-after"))
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(1)
                    .clamp(1, 60);
                return Err(FeishuApiError::RateLimited(Duration::from_secs(secs)));
            }
            let whole: Value = resp
                .json()
                .await
                .map_err(|e| FeishuApiError::Other(format!("{path} 响应解析失败：{e}")))?;
            let code = whole.get("code").and_then(Value::as_i64).unwrap_or(-1);
            let msg = whole.get("msg").and_then(Value::as_str).unwrap_or("");
            if status < 300 && code == 0 {
                if let Some(data) = whole.get("data")
                    && !data.is_null()
                {
                    return Ok(data.clone());
                }
                return Ok(whole);
            }
            if TOKEN_EXPIRED_CODES.contains(&code) && attempt == 0 {
                continue;
            }
            if code == RATE_LIMITED_CODE {
                return Err(FeishuApiError::RateLimited(Duration::from_secs(1)));
            }
            let extra = format_feishu_error_detail(&whole);
            let with_extra = |base: String| {
                if extra.is_empty() {
                    base
                } else {
                    format!("{base} ({extra})")
                }
            };
            if status == 401 || AUTH_FAILED_CODES.contains(&code) {
                return Err(FeishuApiError::Unauthorized(with_extra(format!("{path}: code {code}: {msg}"))));
            }
            if NOT_ALLOWED_CODES.contains(&code)
                || status == 403
                || ((path.starts_with("/open-apis/im/") || path.starts_with("/open-apis/bot/"))
                    && is_availability_msg(msg))
            {
                let detail = with_extra(format!("{path}: code {code}: {msg}"));
                if path.starts_with("/open-apis/im/")
                    || path.starts_with("/open-apis/bot/")
                    || AVAILABILITY_IM_CODES.contains(&code)
                {
                    return Err(FeishuApiError::NotAllowed(
                        self.format_availability_error(&detail),
                    ));
                }
                return Err(FeishuApiError::NotAllowed(detail));
            }
            return Err(FeishuApiError::Other(with_extra(format!("{path}: HTTP {status}, code {code}: {msg}"))));
        }
        Err(FeishuApiError::Other(format!("{path}: token 重试失败")))
    }
}

/// 飞书 Drive 云文档评论回写实际命中的接口模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentWritebackMode {
    /// 命中原生评论楼中回复端点（`POST .../comments/{id}/replies`）
    ThreadReply,
    /// 官方 Drive v1 仅开放全文评论写入时，降级调用 `POST .../comments`（`reply_list` 结构）
    GlobalCommentFallback,
}

impl CommentWritebackMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ThreadReply => "thread_reply",
            Self::GlobalCommentFallback => "global_comment_fallback",
        }
    }
}

/// 规范化飞书云文档/多维表评论接口（`drive/v1/files/{token}/comments`）的 `file_type` 查询参数。
///
/// 支持 `doc` / `docx` / `sheet` / `bitable` / `file` / `slides`；
/// 仅拦截未解析的知识库节点（`wiki`）与空值/未知类型（须先通过 `resolve_wiki_node` 解出底层 `obj_type` 与 `obj_token`）。
pub fn normalize_drive_comment_file_type(
    raw: &str,
    file_token: &str,
    doc_url: Option<&str>,
) -> Option<&'static str> {
    let low = raw.trim().to_ascii_lowercase();
    match low.as_str() {
        "doc" => Some("doc"),
        "sheet" | "sheets" => Some("sheet"),
        "bitable" | "base" => Some("bitable"),
        "file" => Some("file"),
        "slides" | "slide" => Some("slides"),
        "docx" => {
            let is_legacy_doc = file_token.starts_with("doccn")
                || doc_url.is_some_and(|u| u.to_ascii_lowercase().contains("/docs/"));
            if is_legacy_doc {
                Some("doc")
            } else {
                Some("docx")
            }
        }
        // 未解析的知识库节点（wiki）不能直接传给 Drive 评论接口
        "wiki" | "" => None,
        _ => None,
    }
}

/// 从飞书 Open API 错误响应中提取 `error.field_violations`、`error.permission_violations`、`error.message` 与 `log_id`，
/// 避免 `99992402` 或权限错误仅显示空泛的 `field validation failed`。
pub fn format_feishu_error_detail(whole: &Value) -> String {
    let Some(err) = whole.get("error").and_then(Value::as_object) else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(fvs) = err.get("field_violations").and_then(Value::as_array) {
        let items: Vec<String> = fvs
            .iter()
            .filter_map(|fv| {
                let field = fv.get("field").and_then(Value::as_str).unwrap_or("").trim();
                let desc = fv
                    .get("description")
                    .or_else(|| fv.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if field.is_empty() && desc.is_empty() {
                    None
                } else if field.is_empty() {
                    Some(desc.to_string())
                } else if desc.is_empty() {
                    Some(field.to_string())
                } else {
                    Some(format!("{field}: {desc}"))
                }
            })
            .take(5)
            .collect();
        if !items.is_empty() {
            parts.push(format!("field_violations=[{}]", items.join("; ")));
        }
    }
    if let Some(pvs) = err.get("permission_violations").and_then(Value::as_array) {
        let items: Vec<String> = pvs
            .iter()
            .filter_map(|pv| {
                pv.get("subject")
                    .or_else(|| pv.get("type"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .take(6)
            .collect();
        if !items.is_empty() {
            parts.push(format!("missing_scopes=[{}]", items.join(", ")));
        }
    }
    if let Some(m) = err.get("message").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("detail={m}"));
    }
    if let Some(lid) = err.get("log_id").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("log_id={lid}"));
    }
    parts.join(" | ")
}

fn is_comment_endpoint_or_param_mismatch(err: &FeishuApiError) -> bool {
    let raw = err.to_string();
    raw.contains("99992402")
        || raw.contains("HTTP 404")
        || raw.contains("HTTP 405")
        || raw.contains("field validation failed")
}

fn is_availability_msg(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("availability")
        || lower.contains("visible")
        || lower.contains("not in chat")
        || lower.contains("not in the group")
        || lower.contains("permission")
        || lower.contains("no access")
        || msg.contains("可用范围")
        || msg.contains("不在群")
        || msg.contains("无权限")
}

fn url_encode_seg(s: &str) -> String {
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

/// 机器人已入群摘要。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BotChatSummary {
    pub chat_id: String,
    pub name: String,
}

/// 待自动体检权限的飞书表格/文档目标。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuDocTarget {
    pub title: String,
    pub url: String,
    /// `bitable` | `wiki` | `docx` | `sheet`
    pub doc_type: String,
    pub doc_token: String,
    pub table_id: Option<String>,
}

/// 机器人对同事的可见情况。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppVisibility {
    /// `open` | `creator_only` | `unknown`
    pub state: String,
    /// 有新版本正在等企业管理员审核。
    pub pending_review: bool,
}

/// 关联前对单篇文档的核验结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeishuDocProbe {
    pub ok: bool,
    /// `ok` | `missing_app_scope` | `missing_collaborator` | `error`
    pub status: String,
    pub doc_type: String,
    pub title: Option<String>,
    pub subtable_count: Option<usize>,
    /// `None` 表示暂时无法确认。
    pub can_write: Option<bool>,
    pub error_code: Option<String>,
    pub detail: Option<String>,
    pub fix_url: Option<String>,
}

/// 单篇飞书文档/表格的权限体检结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuDocDiagItem {
    pub title: String,
    pub url: String,
    /// `ok` | `missing_app_scope` | `missing_collaborator` | `error`
    pub status: String,
    pub summary: String,
    pub error_code: Option<String>,
    pub fix_steps: Vec<String>,
    pub fix_url: Option<String>,
}

/// 飞书自动体检单项结论。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuDiagCheck {
    pub id: String,
    pub title: String,
    /// `ok` | `warn` | `error` | `skipped`
    pub status: String,
    pub summary: String,
    pub detail: Option<String>,
    pub error_code: Option<String>,
    pub fix_label: Option<String>,
    pub fix_url: Option<String>,
    pub fix_steps: Vec<String>,
}

/// 飞书 5 步流水线自动体检报告。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuDiagnosticsReport {
    pub checked_at: i64,
    pub brand: Brand,
    pub app_id: String,
    pub bot_name: Option<String>,
    pub bot_open_id: Option<String>,
    pub overall_ok: bool,
    pub checks: Vec<FeishuDiagCheck>,
    pub chats: Vec<BotChatSummary>,
    pub docs: Vec<FeishuDocDiagItem>,
    pub console_version_url: String,
    pub console_auth_url: String,
    pub console_security_url: String,
}

/// 飞书验证消息双向回执状态视图。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuVerifyPingView {
    pub ping_id: Option<String>,
    pub message_id: Option<String>,
    /// `idle` | `sent` | `confirmed` | `expired`
    pub status: String,
    pub sent_at: Option<i64>,
    pub expires_at: Option<i64>,
    pub confirmed_at: Option<i64>,
    pub confirmed_by: Option<String>,
    pub last_verified_at: Option<i64>,
}

/// 从飞书错误消息中提取数字错误码（如 `99991672`、`91403`、`1254302`、`230013`）。
pub fn extract_feishu_code(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    for pat in ["code=", "code ", "code:", "err="] {
        if let Some(pos) = lower.find(pat) {
            let digits: String = raw[pos + pat.len()..]
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if digits.len() >= 4 {
                return Some(digits);
            }
        }
    }
    for token in raw.split(|c: char| !c.is_ascii_digit()) {
        if (5..=8).contains(&token.len()) {
            return Some(token.to_string());
        }
    }
    None
}

/// 将文档/多维表探测错误精准区分为「缺应用 API 权限」与「未把机器人加为文档协作者/文档应用」。
pub fn classify_feishu_doc_error(
    target: &FeishuDocTarget,
    raw: &str,
    bot_name: &str,
    console_auth_url: &str,
) -> FeishuDocDiagItem {
    let low = raw.to_ascii_lowercase();
    let code = extract_feishu_code(raw);
    let is_app_scope = raw.contains("99991672")
        || raw.contains("99991679")
        || raw.contains("99991668")
        || low.contains("no permission to call")
        || low.contains("scope");
    if is_app_scope {
        return FeishuDocDiagItem {
            title: target.title.clone(),
            url: target.url.clone(),
            status: "missing_app_scope".into(),
            summary: "飞书应用缺少多维表格/云文档/评论 API 权限（如 bitable:app / docx:document:readonly / wiki:wiki:readonly / drive:drive）".into(),
            error_code: code,
            fix_steps: vec![
                "前往飞书开放平台「权限管理」，开通 bitable:app、docx:document:readonly、wiki:wiki:readonly、drive:drive:readonly（如需评论回写另开通 drive:drive 或 docs:document.comment:create / docs:document.comment:write_only）".into(),
                "前往「版本管理与发布」创建新版本并完成发布审核（新增权限仅发版后生效），然后回到这里点「重新体检」".into(),
            ],
            fix_url: Some(console_auth_url.to_string()),
        };
    }

    if raw.contains("99992402") || low.contains("field validation failed") {
        return FeishuDocDiagItem {
            title: target.title.clone(),
            url: target.url.clone(),
            status: "error".into(),
            summary: format!("飞书接口参数校验未通过（99992402）：{raw}"),
            error_code: code.or_else(|| Some("99992402".into())),
            fix_steps: vec![
                "核对绑定链接类型与真实云文档类型一致（知识库 /wiki/ 须先解析底层 obj_token 与文档类型；多维表评论查询在服务端返回 99992402 时会自动降级但不阻断同步）".into(),
                "若为云文档或多维表评论回写，请在开放平台确认已开通 drive:drive 或 docs:document.comment:create 权限并已发布新应用版本".into(),
                format!("在目标文档右上角「… → 添加文档应用」确认已授予「{bot_name}」可编辑/可评论权限"),
            ],
            fix_url: Some(console_auth_url.to_string()),
        };
    }

    let is_collab = raw.contains("91403")
        || raw.contains("1254302")
        || raw.contains("1254043")
        || raw.contains("1770032")
        || raw.contains("1069305")
        || low.contains("forbidden")
        || low.contains("not allowed")
        || low.contains("no permission")
        || low.contains("access denied")
        || raw.contains("无权限");
    if is_collab {
        return FeishuDocDiagItem {
            title: target.title.clone(),
            url: target.url.clone(),
            status: "missing_collaborator".into(),
            summary: format!("机器人「{bot_name}」尚未被添加为这篇表格/文档的协作者（文档应用）"),
            error_code: code,
            fix_steps: vec![
                "点击下方按钮打开这篇飞书表格/文档".into(),
                format!("点击文档右上角「…」→「更多」→「添加文档应用」→ 搜索并添加「{bot_name}」（如需回写状态请授「可编辑」权限）"),
                "保存后回到 DevPulse 点击「重新体检」验证通过".into(),
            ],
            fix_url: Some(target.url.clone()),
        };
    }

    FeishuDocDiagItem {
        title: target.title.clone(),
        url: target.url.clone(),
        status: "error".into(),
        summary: format!("读取失败：{raw}"),
        error_code: code,
        fix_steps: vec![
            "确认文档链接有效且未被删除或移至无权限知识库".into(),
            format!("在文档右上角「… → 添加文档应用」确认已添加「{bot_name}」"),
        ],
        fix_url: Some(target.url.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::Path,
        http::HeaderMap,
        routing::{get, patch, post},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn marker_recovery_rejects_duplicates_and_ignores_similar_titles() {
        let rows = json!([
            {"record_id":"other","fields":{"标题":"同名 [DevPulse:t2]"}},
            {"record_id":"found","fields":{"描述":[{"text":"同名\n[DevPulse:"},{"text":"t]"}]}},
            {"record_id":"duplicate","fields":{"描述":"[DevPulse:t]"}}
        ]);
        let rows = rows.as_array().unwrap();
        assert!(find_bitable_record(&rows[..1], "t").unwrap().is_none());
        assert_eq!(find_bitable_record(&rows[..2], "t").unwrap().as_deref(), Some("found"));
        assert!(find_bitable_record(rows, "t").is_err());
    }

    #[tokio::test]
    async fn refreshes_expired_token_once_and_sends_and_updates_card() {
        let token_calls = Arc::new(AtomicUsize::new(0));
        let sent_cards = Arc::new(Mutex::new(Vec::<Value>::new()));
        let tc = token_calls.clone();
        let sc = sent_cards.clone();

        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(move || {
                    let tc = tc.clone();
                    async move {
                        let n = tc.fetch_add(1, Ordering::SeqCst) + 1;
                        Json(json!({"code": 0, "tenant_access_token": format!("tok_{n}"), "expire": 7200}))
                    }
                }),
            )
            .route(
                "/open-apis/bot/v3/info",
                get(|headers: HeaderMap| async move {
                    if headers.get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer tok_1") {
                        return Json(json!({"code": 99991663, "msg": "token expired"}));
                    }
                    Json(json!({"code": 0, "bot": {"open_id": "ou_bot_1", "app_name": "DevPulse Bot"}}))
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reply",
                post(move |Path(_mid): Path<String>, Json(body): Json<Value>| {
                    let sc = sc.clone();
                    async move {
                        sc.lock().unwrap().push(body);
                        Json(json!({"code": 0, "data": {"message_id": "om_reply_1"}}))
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}",
                patch(|Path(_mid): Path<String>, Json(_body): Json<Value>| async move {
                    Json(json!({"code": 0, "data": {}}))
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let api = FeishuBotApi::with_base("cli_test", "sec_test", Brand::Feishu, format!("http://{addr}"));
        let bot = api.bot_info().await.unwrap();
        assert_eq!(bot.open_id, "ou_bot_1");
        assert_eq!(token_calls.load(Ordering::SeqCst), 2);

        let place = ChatPlace { id: "oc_chat1".into(), kind: ChatKind::Group, name: Some("研发群".into()) };
        let card = crate::card::task_result_card("completed", "修复构建", Some("devpulse"), Some("devpulse/1234"), Some("codex"), "已完成");
        let mid = api.send_card(&place, Some("om_user_1"), &card).await.unwrap();
        assert_eq!(mid, "om_reply_1");
        assert!(api.is_our_message("om_reply_1").await);
        api.update_card(&place, &mid, &card).await.unwrap();
        assert_eq!(sent_cards.lock().unwrap().len(), 1);

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn send_card_failure_reports_availability_hint_and_console_url_then_clears_on_success() {
        let attempt = Arc::new(AtomicUsize::new(0));
        let at_srv = attempt.clone();
        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async {
                    Json(json!({"code": 0, "tenant_access_token": "tok_ok", "expire": 7200}))
                }),
            )
            .route(
                "/open-apis/im/v1/messages",
                post(move || {
                    let at_srv = at_srv.clone();
                    async move {
                        let n = at_srv.fetch_add(1, Ordering::SeqCst) + 1;
                        if n == 1 {
                            Json(json!({"code": 230013, "msg": "Bot has NO availability to this user"}))
                        } else {
                            Json(json!({"code": 0, "data": {"message_id": "om_ok_2"}}))
                        }
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let api = FeishuBotApi::with_base("cli_scope_test", "sec_test", Brand::Feishu, format!("http://{addr}"));
        let observed = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let obs_cb = observed.clone();
        api.set_send_error_callback(move |err| {
            obs_cb.lock().unwrap().push(err.map(|(m, _)| m));
        });

        let place = ChatPlace { id: "oc_chat_scope".into(), kind: ChatKind::Group, name: Some("研发群".into()) };
        let card = CardOut { title: Some("测试".into()), markdown: "hello".into(), ..Default::default() };

        let err = api.send_card(&place, None, &card).await.unwrap_err();
        let err_str = err.to_string();
        assert!(err_str.contains("疑似应用「可用范围」未开放"), "err={err_str}");
        assert!(
            err_str.contains("https://open.feishu.cn/app/cli_scope_test/version"),
            "err={err_str}"
        );
        assert!(api.last_send_error().is_some());

        let mid = api.send_card(&place, None, &card).await.unwrap();
        assert_eq!(mid, "om_ok_2");
        assert!(api.last_send_error().is_none());
        let events = observed.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert!(events[0].as_deref().unwrap().contains("可用范围"));
        assert!(events[1].is_none());

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn add_bitable_field_option_preserves_existing_options_and_appends_new_one() {
        use axum::routing::put;

        let put_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
        let pb = put_bodies.clone();
        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async {
                    Json(json!({"code": 0, "tenant_access_token": "tok_opt", "expire": 7200}))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields/{fid}",
                put(move |Path((_a, _t, _f)): Path<(String, String, String)>, Json(body): Json<Value>| {
                    let pb = pb.clone();
                    async move {
                        pb.lock().unwrap().push(body);
                        Json(json!({"code": 0, "data": {}}))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let api = FeishuBotApi::with_base("cli_opt", "sec_opt", Brand::Feishu, format!("http://{addr}"));
        let hint = crate::parser::BitableSchemaHint::from_fields(&[json!({
            "field_id": "fld_ver",
            "field_name": "所属版本",
            "type": 3,
            "property": {
                "options": [
                    {"id": "opt_1", "name": "v1.0", "color": 1}
                ]
            }
        })]);
        let field = hint.find_field("所属版本").unwrap();

        // 已存在选项不发起网络写请求
        api.add_bitable_field_option("app1", "tbl1", field, "v1.0").await.unwrap();
        assert!(put_bodies.lock().unwrap().is_empty());

        // 不存在选项调用 PUT 并完整保留旧选项属性
        api.add_bitable_field_option("app1", "tbl1", field, "v1.1").await.unwrap();
        let bodies = put_bodies.lock().unwrap();
        assert_eq!(bodies.len(), 1);
        assert_eq!(bodies[0]["field_name"], "所属版本");
        assert_eq!(bodies[0]["type"], 3);
        let opts = bodies[0]["property"]["options"].as_array().unwrap();
        assert_eq!(opts.len(), 2);
        assert_eq!(opts[0]["id"], "opt_1");
        assert_eq!(opts[0]["color"], 1);
        assert_eq!(opts[1]["name"], "v1.1");

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn resolve_member_name_paginates_large_groups_and_falls_back_to_contact() {
        use axum::extract::Query;
        use std::collections::HashMap;
        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async {
                    Json(json!({"code": 0, "tenant_access_token": "tok_ok", "expire": 7200}))
                }),
            )
            .route(
                "/open-apis/im/v1/chats/{cid}/members",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    if q.get("page_token").map(String::as_str) == Some("p2") {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "items": [{"member_id": "ou_page2", "name": "二页小美"}],
                                "has_more": false
                            }
                        }))
                    } else {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "items": [{"member_id": "ou_page1", "name": "一页小王"}],
                                "has_more": true,
                                "page_token": "p2"
                            }
                        }))
                    }
                }),
            )
            .route(
                "/open-apis/contact/v3/users/{uid}",
                get(|Path(uid): Path<String>| async move {
                    if uid == "ou_contact_only" {
                        Json(json!({"code": 0, "data": {"user": {"name": "通讯录阿强"}}}))
                    } else {
                        Json(json!({"code": 99991672, "msg": "no permission"}))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let api = FeishuBotApi::with_base("cli_mem", "sec_mem", Brand::Feishu, format!("http://{addr}"));
        assert_eq!(
            api.resolve_member_name(Some("oc_big"), "ou_page2").await.as_deref(),
            Some("二页小美")
        );
        assert_eq!(
            api.resolve_member_name(Some("oc_big"), "ou_contact_only").await.as_deref(),
            Some("通讯录阿强")
        );
        assert_eq!(
            api.resolve_member_name(None, "ou_unknown").await,
            None
        );

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn resolve_member_name_scans_bot_chats_when_contact_lacks_scope_and_ignores_placeholders() {
        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async {
                    Json(json!({"code": 0, "tenant_access_token": "tok_scan", "expire": 7200}))
                }),
            )
            .route(
                "/open-apis/contact/v3/users/{uid}",
                get(|Path(_uid): Path<String>| async move {
                    Json(json!({"code": 99991672, "msg": "no contact permission"}))
                }),
            )
            .route(
                "/open-apis/im/v1/chats",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"chat_id": "oc_team_1", "name": "研发大群"},
                                {"chat_id": "oc_team_2", "name": "产品群"}
                            ]
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/im/v1/chats/{cid}/members",
                get(|Path(cid): Path<String>| async move {
                    if cid == "oc_team_1" {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "items": [
                                    {"member_id": "ou_placeholder", "name": "飞书个人用户"},
                                    {"member_id": "ou_dm_alice", "name": "爱丽丝"}
                                ],
                                "has_more": false
                            }
                        }))
                    } else {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "items": [
                                    {"member_id": "ou_dm_bob", "name": "小博"}
                                ],
                                "has_more": false
                            }
                        }))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let api = FeishuBotApi::with_base("cli_scan", "sec_scan", Brand::Feishu, format!("http://{addr}"));
        // 占位名绝不污染缓存
        api.cache_user_name("ou_dm_alice", "飞书个人用户");
        assert_eq!(api.cached_user_name("ou_dm_alice"), None);

        // 单聊（chat_id=None）且通讯录无权限时，扫描已入群成员自动拿到真实昵称
        assert_eq!(
            api.resolve_member_name(None, "ou_dm_alice").await.as_deref(),
            Some("爱丽丝")
        );
        // 批量收集所有群成员并预热缓存，占位名被过滤
        let all = api.collect_bot_chat_member_names(20).await;
        assert_eq!(all.get("ou_dm_alice").map(String::as_str), Some("爱丽丝"));
        assert_eq!(all.get("ou_dm_bob").map(String::as_str), Some("小博"));
        assert!(!all.contains_key("ou_placeholder"));
        assert_eq!(api.cached_user_name("ou_dm_bob").as_deref(), Some("小博"));

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn run_diagnostics_detects_chats_collaborator_and_app_scope_errors() {
        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async {
                    Json(json!({"code": 0, "tenant_access_token": "tok_diag", "expire": 7200}))
                }),
            )
            .route(
                "/open-apis/bot/v3/info",
                get(|| async {
                    Json(json!({"code": 0, "bot": {"open_id": "ou_bot_diag", "app_name": "测试助手"}}))
                }),
            )
            .route(
                "/open-apis/im/v1/chats",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": { "items": [{"chat_id": "oc_1", "name": "研发反馈群"}] }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/app_no_collab/tables",
                get(|| async {
                    Json(json!({"code": 91403, "msg": "Forbidden: bot is not a collaborator"}))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/app_no_scope/tables",
                get(|| async {
                    Json(json!({"code": 99991672, "msg": "no permission to call bitable API"}))
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let api = FeishuBotApi::with_base("cli_diag", "sec_diag", Brand::Feishu, format!("http://{addr}"));
        let ws = crate::BotStatusSnapshot {
            state: crate::BotConnectionState::Connected,
            bot_name: Some("测试助手".into()),
            bot_open_id: Some("ou_bot_diag".into()),
            ..Default::default()
        };
        let targets = vec![
            FeishuDocTarget {
                title: "缺陷跟踪表".into(),
                url: "https://acme.feishu.cn/base/app_no_collab".into(),
                doc_type: "bitable".into(),
                doc_token: "app_no_collab".into(),
                table_id: None,
            },
            FeishuDocTarget {
                title: "需求池".into(),
                url: "https://acme.feishu.cn/base/app_no_scope".into(),
                doc_type: "bitable".into(),
                doc_token: "app_no_scope".into(),
                table_id: None,
            },
        ];

        let rep = api.run_diagnostics(&ws, &targets, None).await;
        assert!(!rep.overall_ok);
        assert_eq!(rep.chats.len(), 1);
        assert_eq!(rep.chats[0].name, "研发反馈群");
        assert_eq!(rep.docs.len(), 2);
        assert_eq!(rep.docs[0].status, "missing_collaborator");
        assert_eq!(rep.docs[1].status, "missing_app_scope");
        assert!(rep.console_version_url.contains("/app/cli_diag/version"));
        assert!(rep.console_auth_url.contains("/app/cli_diag/auth"));

        srv.abort();
        let _ = srv.await;
    }

    async fn serve(app: Router) -> (FeishuBotApi, tokio::task::JoinHandle<()>) {
        let app = app.route(
            "/open-apis/auth/v3/tenant_access_token/internal",
            post(|| async { Json(json!({"code": 0, "tenant_access_token": "t", "expire": 7200})) }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (FeishuBotApi::with_base("cli_v", "sec_v", Brand::Feishu, format!("http://{addr}")), srv)
    }

    fn visibility_app(visibility: Value) -> Router {
        Router::new()
            .route(
                "/open-apis/application/v6/applications/me",
                get(|| async {
                    Json(json!({"code": 0, "data": {"app": {
                        "creator_id": "ou_me", "online_version_id": "oav_1", "unaudit_version_id": ""
                    }}}))
                }),
            )
            .route(
                "/open-apis/application/v6/applications/me/app_versions/oav_1",
                get(move || async move {
                    Json(json!({"code": 0, "data": {"app_version": {"remark": {"visibility": visibility}}}}))
                }),
            )
    }

    #[tokio::test]
    async fn visibility_only_opens_when_someone_else_can_see_the_bot() {
        for (vis, want) in [
            (json!({"is_all": false, "visible_list": {"open_ids": ["ou_me"]}}), "creator_only"),
            (json!({"is_all": false, "visible_list": {"open_ids": ["ou_me", "ou_li"]}}), "open"),
            (json!({"is_all": false, "visible_list": {"department_ids": ["od_1"]}}), "open"),
            (json!({"is_all": true}), "open"),
            (Value::Null, "unknown"),
        ] {
            let (api, srv) = serve(visibility_app(vis.clone())).await;
            assert_eq!(api.app_visibility().await.state, want, "{vis}");
            srv.abort();
        }
        // 旧机器人没有读取权限时不能当作已开放
        let (api, srv) = serve(Router::new().route(
            "/open-apis/application/v6/applications/me",
            get(|| async { Json(json!({"code": 99991672, "msg": "no permission"})) }),
        ))
        .await;
        assert_eq!(api.app_visibility().await.state, "unknown");
        srv.abort();
    }

    #[tokio::test]
    async fn probe_doc_reports_title_tables_write_access_and_missing_member() {
        let app = Router::new()
            .route("/open-apis/bitable/v1/apps/ok", get(|| async { Json(json!({"code": 0, "data": {"app": {"name": "支付中心缺陷表"}}})) }))
            .route(
                "/open-apis/bitable/v1/apps/ok/tables",
                get(|| async { Json(json!({"code": 0, "data": {"items": [{"table_id": "a"}, {"table_id": "b"}, {"table_id": "c"}]}})) }),
            )
            .route("/open-apis/drive/v1/permissions/ok/members/auth", get(|| async { Json(json!({"code": 0, "data": {"auth_result": true}})) }))
            .route("/open-apis/bitable/v1/apps/no", get(|| async { Json(json!({"code": 91403, "msg": "Forbidden"})) }))
            .route("/open-apis/docx/v1/documents/ro", get(|| async { Json(json!({"code": 0, "data": {"document": {"title": "需求"}}})) }))
            .route("/open-apis/drive/v1/permissions/ro/members/auth", get(|| async { Json(json!({"code": 99991672, "msg": "no scope"})) }));
        let (api, srv) = serve(app).await;
        let target = |ty: &str, tok: &str| FeishuDocTarget {
            title: String::new(),
            url: format!("https://acme.feishu.cn/base/{tok}"),
            doc_type: ty.into(),
            doc_token: tok.into(),
            table_id: None,
        };
        let ok = api.probe_doc(&target("bitable", "ok"), "助手").await;
        assert!(ok.ok);
        assert_eq!((ok.title.as_deref(), ok.subtable_count, ok.can_write), (Some("支付中心缺陷表"), Some(3), Some(true)));

        let no = api.probe_doc(&target("bitable", "no"), "助手").await;
        assert_eq!((no.ok, no.status.as_str()), (false, "missing_collaborator"));
        assert_eq!(no.fix_url.as_deref(), Some("https://acme.feishu.cn/base/no"));

        // 查不到编辑权限时是「不确定」，不是「不可写」
        let ro = api.probe_doc(&target("docx", "ro"), "助手").await;
        assert_eq!((ro.ok, ro.can_write), (true, None));
        srv.abort();
    }

    #[tokio::test]
    async fn drive_comment_api_queries_bitable_degrades_on_99992402_and_falls_back_on_reply() {
        assert_eq!(normalize_drive_comment_file_type("bitable", "App1", None), Some("bitable"));
        assert_eq!(normalize_drive_comment_file_type("base", "App1", None), Some("bitable"));
        assert_eq!(normalize_drive_comment_file_type("wiki", "Wk1", None), None);
        assert_eq!(normalize_drive_comment_file_type("docx", "doccnLegacy1", None), Some("doc"));
        assert_eq!(
            normalize_drive_comment_file_type("docx", "Abc123", Some("https://acme.feishu.cn/docs/Abc123")),
            Some("doc")
        );
        assert_eq!(normalize_drive_comment_file_type("docx", "doxcnNew1", None), Some("docx"));
        assert_eq!(normalize_drive_comment_file_type("sheet", "shtcn1", None), Some("sheet"));

        let created_comments = Arc::new(Mutex::new(Vec::<(String, String, Value)>::new()));
        let cc = created_comments.clone();
        let bitable_ok_hits = Arc::new(AtomicUsize::new(0));
        let boh = bitable_ok_hits.clone();
        let bitable_99992402_hits = Arc::new(AtomicUsize::new(0));
        let bfh = bitable_99992402_hits.clone();

        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "tok_cmt", "expire": 7200})) }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments",
                get(move |Path(token): Path<String>, axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>| {
                    let boh = boh.clone();
                    let bfh = bfh.clone();
                    async move {
                        let ft = q.get("file_type").cloned().unwrap_or_default();
                        if token == "AppBitableOk" {
                            boh.fetch_add(1, Ordering::SeqCst);
                            assert_eq!(ft, "bitable");
                            return (
                                axum::http::StatusCode::OK,
                                Json(json!({
                                    "code": 0,
                                    "data": {
                                        "items": [{
                                            "comment_id": "cmt_h21",
                                            "user_id": "ou_pm",
                                            "is_solved": false,
                                            "reply_list": {
                                                "replies": [{
                                                    "content": {
                                                        "elements": [
                                                            {"type": "person", "person": {"user_id": "ou_dev"}},
                                                            {"type": "text_run", "text_run": {"text": " 请跟进这条多维表评论"}}
                                                        ]
                                                    }
                                                }]
                                            }
                                        }],
                                        "has_more": false
                                    }
                                })),
                            );
                        }
                        if token == "AppBitable99992402" {
                            bfh.fetch_add(1, Ordering::SeqCst);
                            return (
                                axum::http::StatusCode::BAD_REQUEST,
                                Json(json!({
                                    "code": 99992402,
                                    "msg": "field validation failed",
                                    "error": {
                                        "field_violations": [{"field": "file_type", "description": "bitable unsupported"}],
                                        "log_id": "log_bt_1"
                                    }
                                })),
                            );
                        }
                        (axum::http::StatusCode::OK, Json(json!({"code": 0, "data": {"items": [], "has_more": false}})))
                    }
                })
                .post(move |Path(token): Path<String>, axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>, Json(body): Json<Value>| {
                    let cc = cc.clone();
                    async move {
                        if token == "DoxFail" {
                            return (
                                axum::http::StatusCode::BAD_REQUEST,
                                Json(json!({
                                    "code": 99992402,
                                    "msg": "field validation failed",
                                    "error": {
                                        "field_violations": [{"field": "file_type", "description": "invalid file_type"}],
                                        "log_id": "log_fail_999"
                                    }
                                })),
                            );
                        }
                        let ft = q.get("file_type").cloned().unwrap_or_default();
                        cc.lock().unwrap().push((token, ft, body));
                        (axum::http::StatusCode::OK, Json(json!({"code": 0, "data": {"comment_id": "cmt_new_1"}})))
                    }
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments/{cid}/replies",
                post(|| async {
                    (
                        axum::http::StatusCode::BAD_REQUEST,
                        Json(json!({
                            "code": 99992402,
                            "msg": "field validation failed",
                            "error": {
                                "field_violations": [{"field": "method", "description": "POST replies unsupported"}],
                                "log_id": "log_rep_999"
                            }
                        })),
                    )
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let api = FeishuBotApi::with_base("cli_cmt", "sec_cmt", Brand::Feishu, format!("http://{addr}"));

        // 1. 多维表必须真实发起 file_type=bitable 评论查询并正常返回评论（还原 #H-21 链路）
        let bt_ok = api.list_drive_comments("AppBitableOk", "bitable").await.unwrap();
        assert_eq!(bitable_ok_hits.load(Ordering::SeqCst), 1);
        assert_eq!(bt_ok.len(), 1);
        assert_eq!(bt_ok[0]["comment_id"], "cmt_h21");

        // 2. 仅当飞书服务端实际对 bitable 返回 99992402 时，优雅降级为空列表（绝不前置跳过）
        let bt_degraded = api.list_drive_comments("AppBitable99992402", "bitable").await.unwrap();
        assert_eq!(bitable_99992402_hits.load(Ordering::SeqCst), 1);
        assert!(bt_degraded.is_empty());

        // 3. 多维表与云文档在 POST .../replies 报 99992402 时，自动降级调用官方 POST .../comments（reply_list 结构）成功
        let bt_mode = api
            .reply_drive_comment("AppBitableOk", "bitable", "cmt_h21", "[DevPulse] 已认领")
            .await
            .unwrap();
        assert_eq!(bt_mode, CommentWritebackMode::GlobalCommentFallback);
        let mode = api
            .reply_drive_comment("doxcnDoc1", "docx", "cmt_42", "[DevPulse] 已认领")
            .await
            .unwrap();
        assert_eq!(mode, CommentWritebackMode::GlobalCommentFallback);
        let calls = created_comments.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "AppBitableOk");
        assert_eq!(calls[0].1, "bitable");
        assert_eq!(calls[1].0, "doxcnDoc1");
        assert_eq!(calls[1].1, "docx");
        assert_eq!(
            calls[1].2.pointer("/reply_list/replies/0/content/elements/0/text_run/text").and_then(Value::as_str),
            Some("[DevPulse] 已认领")
        );

        // 4. 若降级亦报 99992402，错误文本保留 field_violations 与 log_id 便于排查
        let err = api
            .reply_drive_comment("DoxFail", "docx", "cmt_42", "hi")
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("99992402"), "{err}");
        assert!(err.contains("field_violations=[file_type: invalid file_type]"), "{err}");
        assert!(err.contains("log_id=log_fail_999"), "{err}");

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn drive_comment_replies_list_and_delete_support_bitable_and_docx_fallback() {
        use axum::{
            Json, Router,
            extract::{Path as AxumPath, Query},
            routing::{delete, get, post},
        };
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        let deleted: Arc<Mutex<Vec<(String, String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let deleted_c = deleted.clone();

        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async {
                    Json(json!({"code": 0, "tenant_access_token": "tok_reply", "expire": 7200}))
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments/{cid}/replies",
                get(|AxumPath((token, cid)): AxumPath<(String, String)>, Query(q): Query<HashMap<String, String>>| async move {
                    let ft = q.get("file_type").cloned().unwrap_or_default();
                    if token == "LegacyDoc" && ft == "docx" {
                        return Json(json!({"code": 99992402, "msg": "field validation failed"}));
                    }
                    let pt = q.get("page_token").cloned().unwrap_or_default();
                    if pt.is_empty() {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "has_more": true,
                                "page_token": "p2",
                                "items": [{
                                    "reply_id": format!("{cid}_r1"),
                                    "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 成员乙 已认领处理"}}]}
                                }]
                            }
                        }))
                    } else {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "has_more": false,
                                "items": [{
                                    "reply_id": format!("{cid}_r2"),
                                    "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 成员乙 已认领处理"}}]}
                                }]
                            }
                        }))
                    }
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments/{cid}/replies/{rid}",
                delete(move |AxumPath((token, cid, rid)): AxumPath<(String, String, String)>, Query(q): Query<HashMap<String, String>>| {
                    let deleted_c = deleted_c.clone();
                    async move {
                        let ft = q.get("file_type").cloned().unwrap_or_default();
                        if token == "LegacyDoc" && ft == "docx" {
                            return Json(json!({"code": 99992402, "msg": "field validation failed"}));
                        }
                        deleted_c.lock().unwrap().push((token, ft, cid, rid));
                        Json(json!({"code": 0, "msg": "success", "data": {}}))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let api = FeishuBotApi::with_base("cli_r", "sec_r", Brand::Feishu, format!("http://{addr}"));

        // 1. 分页查询多维表评论回复 + 删除重复回复
        let replies = api.list_drive_comment_replies("AppBitable", "bitable", "cmt_94").await.unwrap();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0]["reply_id"], "cmt_94_r1");
        assert_eq!(replies[1]["reply_id"], "cmt_94_r2");
        api.delete_drive_comment_reply("AppBitable", "bitable", "cmt_94", "cmt_94_r2")
            .await
            .unwrap();

        // 2. 旧版 doc 经 docx 触发 99992402 时自动回退 file_type=doc 查询与删除
        let legacy_replies = api.list_drive_comment_replies("LegacyDoc", "docx", "cmt_93").await.unwrap();
        assert_eq!(legacy_replies.len(), 2);
        api.delete_drive_comment_reply("LegacyDoc", "docx", "cmt_93", "cmt_93_r2")
            .await
            .unwrap();

        let del = deleted.lock().unwrap();
        assert_eq!(del.len(), 2);
        assert_eq!(del[0], ("AppBitable".into(), "bitable".into(), "cmt_94".into(), "cmt_94_r2".into()));
        assert_eq!(del[1], ("LegacyDoc".into(), "doc".into(), "cmt_93".into(), "cmt_93_r2".into()));

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn get_message_fetches_text_image_post_sender_deleted_and_permission_error() {
        use axum::{
            Json, Router,
            extract::Path as AxumPath,
            routing::{get, post},
        };

        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async {
                    Json(json!({"code": 0, "tenant_access_token": "tok_gm", "expire": 7200}))
                }),
            )
            .route(
                "/open-apis/im/v1/chats/{cid}/members",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "has_more": false,
                            "items": [
                                {"member_id": "ou_zhang", "name": "张三"},
                                {"member_id": "ou_li", "name": "李四"}
                            ]
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}",
                get(|AxumPath(mid): AxumPath<String>| async move {
                    match mid.as_str() {
                        "om_text" => Json(json!({
                            "code": 0,
                            "data": {
                                "items": [{
                                    "message_id": "om_text",
                                    "chat_id": "oc_grp1",
                                    "msg_type": "text",
                                    "deleted": false,
                                    "sender": {"id": "ou_zhang", "id_type": "open_id", "sender_type": "user"},
                                    "body": {"content": "{\"text\":\"@_user_1 导出 CSV 金额列为空\"}"},
                                    "mentions": [{"key": "@_user_1", "id": "ou_li", "id_type": "open_id", "name": "李四"}]
                                }]
                            }
                        })),
                        "om_img" => Json(json!({
                            "code": 0,
                            "data": {
                                "items": [{
                                    "message_id": "om_img",
                                    "chat_id": "oc_grp1",
                                    "msg_type": "image",
                                    "deleted": false,
                                    "sender": {"id": "ou_li", "id_type": "open_id", "sender_type": "user"},
                                    "body": {"content": "{\"image_key\":\"img_v3_abc\"}"}
                                }]
                            }
                        })),
                        "om_deleted" => Json(json!({
                            "code": 0,
                            "data": {
                                "items": [{
                                    "message_id": "om_deleted",
                                    "msg_type": "text",
                                    "deleted": true,
                                    "sender": {"id": "ou_zhang", "id_type": "open_id", "sender_type": "user"},
                                    "body": {"content": "{\"text\":\"\"}"}
                                }]
                            }
                        })),
                        "om_denied" => Json(json!({
                            "code": 99991672,
                            "msg": "Access denied: im:message:readonly"
                        })),
                        _ => Json(json!({"code": 0, "data": {"items": []}})),
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let api = FeishuBotApi::with_base("cli_gm", "sec_gm", Brand::Feishu, format!("http://{addr}"));

        let m_text = api.get_message("om_text", Some("oc_grp1")).await.unwrap();
        assert_eq!(m_text.sender_name.as_deref(), Some("张三"));
        assert_eq!(m_text.text, "@李四 导出 CSV 金额列为空");
        assert!(!m_text.deleted);
        assert_eq!(m_text.image_count, 0);

        let m_img = api.get_message("om_img", Some("oc_grp1")).await.unwrap();
        assert_eq!(m_img.sender_name.as_deref(), Some("李四"));
        assert_eq!(m_img.text, "[图片（原图见飞书群消息）]");
        assert_eq!(m_img.image_count, 1);

        let m_del = api.get_message("om_deleted", Some("oc_grp1")).await.unwrap();
        assert!(m_del.deleted);
        assert!(m_del.text.is_empty());

        let err_denied = api.get_message("om_denied", Some("oc_grp1")).await.unwrap_err();
        assert!(matches!(err_denied, FeishuApiError::NotAllowed(_)));

        let err_missing = api.get_message("om_missing", Some("oc_grp1")).await.unwrap_err();
        assert!(matches!(err_missing, FeishuApiError::Other(_)));

        srv.abort();
        let _ = srv.await;
    }
}
