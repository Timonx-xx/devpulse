//! 团队版预留：DevPulse Hub 飞书事件回调与成员 OAuth 身份绑定接口。
//!
//! 环境变量（均可选，未配置时接口处于 `reserved` 预留态，绝不回显任何密钥）：
//! - `DEVPULSE_HUB_FEISHU_APP_ID`
//! - `DEVPULSE_HUB_FEISHU_APP_SECRET`
//! - `DEVPULSE_HUB_FEISHU_VERIFICATION_TOKEN`
//! - `DEVPULSE_HUB_FEISHU_ENCRYPT_KEY`

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use devpulse_core::feishu::{HubFeishuCapabilities, HubFeishuMemberBinding};
use devpulse_core::ids::now_ms;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{ApiError, ApiResult, Hub, bad, push_event};

pub const FEISHU_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS feishu_member_bindings (
  user_id     TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  open_id     TEXT NOT NULL UNIQUE,
  union_id    TEXT,
  tenant_key  TEXT,
  feishu_name TEXT NOT NULL,
  avatar_url  TEXT,
  bound_at    INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS feishu_oauth_states (
  state        TEXT PRIMARY KEY,
  user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  redirect_uri TEXT NOT NULL,
  expires_at   INTEGER NOT NULL,
  created_at   INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS feishu_webhook_events (
  event_id    TEXT PRIMARY KEY,
  event_type  TEXT NOT NULL,
  doc_token   TEXT,
  received_at INTEGER NOT NULL
);
"#;

const OAUTH_STATE_TTL_MS: i64 = 10 * 60_000;
const HUB_OAUTH_SCOPES: &str = "docx:document:readonly bitable:app:readonly sheets:spreadsheet:readonly drive:drive:readonly wiki:wiki:readonly contact:user.base:readonly";

#[derive(Clone, Default)]
pub struct HubFeishuEnv {
    pub app_id: Option<String>,
    pub app_secret_set: bool,
    pub verification_token: Option<String>,
    pub encrypt_key: Option<String>,
}

impl HubFeishuEnv {
    pub fn from_env() -> Self {
        let non_empty = |k: &str| std::env::var(k).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        Self {
            app_id: non_empty("DEVPULSE_HUB_FEISHU_APP_ID"),
            app_secret_set: non_empty("DEVPULSE_HUB_FEISHU_APP_SECRET").is_some(),
            verification_token: non_empty("DEVPULSE_HUB_FEISHU_VERIFICATION_TOKEN"),
            encrypt_key: non_empty("DEVPULSE_HUB_FEISHU_ENCRYPT_KEY"),
        }
    }

    pub fn capabilities(&self) -> HubFeishuCapabilities {
        let app_id_configured = self.app_id.is_some();
        let oauth_configured = app_id_configured && self.app_secret_set;
        let callback_configured = self.verification_token.is_some() || self.encrypt_key.is_some();
        let mode = if oauth_configured || callback_configured {
            "configured"
        } else {
            "reserved"
        };
        HubFeishuCapabilities {
            mode: mode.into(),
            app_id_configured,
            oauth_configured,
            callback_configured,
            signature_enforced: self.encrypt_key.is_some(),
            callback_path: "/api/feishu/events/callback".into(),
        }
    }
}

pub async fn capabilities(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    hub.auth(&headers)?;
    Ok(Json(json!({ "feishu": hub.feishu_env.capabilities() })))
}

pub async fn get_binding(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let u = hub.auth(&headers)?;
    let db = hub.db();
    let binding: Option<HubFeishuMemberBinding> = db
        .query_row(
            "SELECT user_id,open_id,union_id,tenant_key,feishu_name,avatar_url,bound_at,updated_at
             FROM feishu_member_bindings WHERE user_id=?1",
            [&u.id],
            |r| {
                Ok(HubFeishuMemberBinding {
                    user_id: r.get(0)?,
                    open_id: r.get(1)?,
                    union_id: r.get(2)?,
                    tenant_key: r.get(3)?,
                    feishu_name: r.get(4)?,
                    avatar_url: r.get(5)?,
                    bound_at: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            },
        )
        .optional()?;
    Ok(Json(json!({
        "binding": binding,
        "capabilities": hub.feishu_env.capabilities(),
    })))
}

pub async fn delete_binding(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let u = hub.auth(&headers)?;
    let db = hub.db();
    db.execute("DELETE FROM feishu_member_bindings WHERE user_id=?1", [&u.id])?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct StartOAuthReq {
    pub redirect_uri: String,
}

pub async fn oauth_start(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<StartOAuthReq>) -> ApiResult {
    let u = hub.auth(&headers)?;
    let redir = req.redirect_uri.trim();
    if !(redir.starts_with("http://") || redir.starts_with("https://")) {
        return Err(bad("redirect_uri 需以 http:// 或 https:// 开头"));
    }
    let state = format!("{}{}", uuid::Uuid::new_v4().simple(), &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let now = now_ms();
    let expires_at = now + OAUTH_STATE_TTL_MS;
    {
        let db = hub.db();
        db.execute("DELETE FROM feishu_oauth_states WHERE expires_at<=?1", [now])?;
        db.execute(
            "INSERT INTO feishu_oauth_states(state,user_id,redirect_uri,expires_at,created_at) VALUES (?1,?2,?3,?4,?5)",
            params![state, u.id, redir, expires_at, now],
        )?;
    }
    let authorize_url = hub.feishu_env.app_id.as_deref().map(|app_id| {
        format!(
            "https://accounts.feishu.cn/open-apis/authen/v1/authorize?client_id={}&redirect_uri={}&response_type=code&state={}&scope={}",
            url_encode(app_id),
            url_encode(redir),
            url_encode(&state),
            url_encode(HUB_OAUTH_SCOPES),
        )
    });
    Ok(Json(json!({
        "state": state,
        "expires_at": expires_at,
        "authorize_url": authorize_url,
        "reserved": authorize_url.is_none(),
        "capabilities": hub.feishu_env.capabilities(),
    })))
}

#[derive(Deserialize)]
pub struct CompleteOAuthReq {
    pub state: String,
    pub open_id: String,
    #[serde(default)]
    pub union_id: Option<String>,
    #[serde(default)]
    pub tenant_key: Option<String>,
    pub feishu_name: String,
    #[serde(default)]
    pub avatar_url: Option<String>,
}

/// 团队成员 OAuth 身份绑定提交（校验单次 state 并建立 user_id <-> open_id 唯一映射）。
pub async fn oauth_callback(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<CompleteOAuthReq>) -> ApiResult {
    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let u = hub.auth_db(&tx, &headers)?;
    let open_id = req.open_id.trim();
    if open_id.len() < 4 || !open_id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) {
        return Err(bad("非法的飞书 open_id"));
    }
    let name = req.feishu_name.trim();
    if name.is_empty() {
        return Err(bad("飞书昵称不能为空"));
    }
    let now = now_ms();
    let owner: Option<String> = tx
        .query_row(
            "DELETE FROM feishu_oauth_states WHERE state=?1 AND expires_at>?2 RETURNING user_id",
            params![req.state.trim(), now],
            |r| r.get(0),
        )
        .optional()?;
    if owner.as_deref() != Some(u.id.as_str()) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "OAuth state 无效或已过期".into()));
    }
    let taken_by: Option<String> = tx
        .query_row("SELECT user_id FROM feishu_member_bindings WHERE open_id=?1", [open_id], |r| r.get(0))
        .optional()?;
    if let Some(other) = taken_by
        && other != u.id
    {
        return Err(ApiError(StatusCode::CONFLICT, "该飞书身份已绑定其他团队成员".into()));
    }
    tx.execute(
        "INSERT INTO feishu_member_bindings(user_id,open_id,union_id,tenant_key,feishu_name,avatar_url,bound_at,updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?7)
         ON CONFLICT(user_id) DO UPDATE SET open_id=excluded.open_id,union_id=excluded.union_id,
           tenant_key=excluded.tenant_key,feishu_name=excluded.feishu_name,avatar_url=excluded.avatar_url,updated_at=excluded.updated_at",
        params![u.id, open_id, req.union_id, req.tenant_key, name, req.avatar_url, now],
    )?;
    let binding = HubFeishuMemberBinding {
        user_id: u.id,
        open_id: open_id.to_string(),
        union_id: req.union_id,
        tenant_key: req.tenant_key,
        feishu_name: name.to_string(),
        avatar_url: req.avatar_url,
        bound_at: now,
        updated_at: now,
    };
    tx.commit()?;
    Ok(Json(json!({ "ok": true, "binding": binding })))
}

/// 团队版预留：飞书开放平台事件订阅 2.0 中心回调接口。
///
/// - 支持 `url_verification` 挑战应答；
/// - 若配置了 `DEVPULSE_HUB_FEISHU_ENCRYPT_KEY`，强制校验 `X-Lark-Signature`；
/// - 按 `header.event_id` 幂等去重；
/// - 将事件中提及/涉及的 `open_id` 路由给已绑定的 Hub 成员事件流 (`/api/events`)。
pub async fn events_callback(State(hub): State<Hub>, headers: HeaderMap, body: Bytes) -> ApiResult {
    // 1. 签名校验（配置了 encrypt_key 时强制开启）
    if let Some(ref key) = hub.feishu_env.encrypt_key {
        let ts = headers
            .get("x-lark-request-timestamp")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let nonce = headers
            .get("x-lark-request-nonce")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let sig = headers
            .get("x-lark-signature")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if ts.is_empty() || nonce.is_empty() || sig.is_empty() || !verify_lark_signature(ts, nonce, key, &body, sig) {
            return Err(ApiError(StatusCode::UNAUTHORIZED, "飞书回调签名校验失败".into()));
        }
    }

    let payload: Value = serde_json::from_slice(&body).map_err(|_| bad("回调 JSON 解析失败"))?;

    // 2. URL 校验挑战
    if payload.get("type").and_then(Value::as_str) == Some("url_verification") {
        if let Some(ref expected) = hub.feishu_env.verification_token {
            let got = payload.get("token").and_then(Value::as_str).unwrap_or("");
            if !ct_eq(got.as_bytes(), expected.as_bytes()) {
                return Err(ApiError(StatusCode::UNAUTHORIZED, "verification token 不匹配".into()));
            }
        }
        let challenge = payload
            .get("challenge")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("缺少 challenge 字段"))?;
        return Ok(Json(json!({ "challenge": challenge })));
    }

    // 3. v2 事件信封校验与幂等处理
    let header = payload.get("header").ok_or_else(|| bad("缺少飞书事件 header"))?;
    if let Some(ref expected) = hub.feishu_env.verification_token {
        let got = header.get("token").and_then(Value::as_str).unwrap_or("");
        if !ct_eq(got.as_bytes(), expected.as_bytes()) {
            return Err(ApiError(StatusCode::UNAUTHORIZED, "事件 verification token 不匹配".into()));
        }
    }
    let event_id = header
        .get("event_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("缺少 event_id"))?;
    let event_type = header
        .get("event_type")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let event = payload.get("event").unwrap_or(&Value::Null);
    let doc_token = event
        .get("file_token")
        .or_else(|| event.get("document_id"))
        .or_else(|| event.get("app_token"))
        .and_then(Value::as_str);

    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO feishu_webhook_events(event_id,event_type,doc_token,received_at) VALUES (?1,?2,?3,?4)",
        params![event_id, event_type, doc_token, now_ms()],
    )?;
    if inserted == 0 {
        tx.commit()?;
        return Ok(Json(json!({ "ok": true, "duplicate": true, "routed": 0 })));
    }

    // 收集事件中目标成员 open_id（兼容 mentioned_open_ids、operator_id.open_id、user_id_list）
    let mut target_open_ids: Vec<String> = Vec::new();
    for key in ["mentioned_open_ids", "target_open_ids"] {
        if let Some(arr) = event.get(key).and_then(Value::as_array) {
            for v in arr {
                if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                    target_open_ids.push(s.to_string());
                }
            }
        }
    }
    if let Some(arr) = event.get("user_id_list").and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.get("open_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                target_open_ids.push(s.to_string());
            }
        }
    }
    if target_open_ids.is_empty()
        && let Some(oid) = event.pointer("/operator_id/open_id").and_then(Value::as_str)
    {
        target_open_ids.push(oid.to_string());
    }
    target_open_ids.sort();
    target_open_ids.dedup();

    let title = event
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|t| format!("飞书文档动态：{t}"))
        .unwrap_or_else(|| format!("飞书文档事件：{event_type}"));
    let summary = event
        .get("summary")
        .or_else(|| event.get("content"))
        .and_then(Value::as_str)
        .unwrap_or(doc_token.unwrap_or("文档有新变更，请在 DevPulse 同步查看"));

    let mut routed = 0usize;
    for oid in &target_open_ids {
        let user_id: Option<String> = tx
            .query_row(
                "SELECT b.user_id FROM feishu_member_bindings b
                 WHERE b.open_id=?1 AND b.user_id NOT IN (SELECT user_id FROM disabled_users)",
                [oid],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(uid) = user_id {
            push_event(&tx, &uid, "feishu-webhook", "feishu_doc_event", doc_token.unwrap_or(event_id), &title, summary)?;
            routed += 1;
        }
    }
    tx.commit()?;
    Ok(Json(json!({ "ok": true, "duplicate": false, "routed": routed })))
}

pub fn verify_lark_signature(timestamp: &str, nonce: &str, encrypt_key: &str, body: &[u8], signature: &str) -> bool {
    let mut h = Sha256::new();
    h.update(timestamp.as_bytes());
    h.update(nonce.as_bytes());
    h.update(encrypt_key.as_bytes());
    h.update(body);
    let expected: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    ct_eq(expected.as_bytes(), signature.trim().to_ascii_lowercase().as_bytes())
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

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
