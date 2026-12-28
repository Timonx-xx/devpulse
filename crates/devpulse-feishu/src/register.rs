//! 飞书扫码一步创建企业自建应用（参考 Hermesh `register.go` 设备流）。
//!
//! 流程：
//! 1. `POST /oauth/v1/app/registration` (`action=init`)
//! 2. `POST /oauth/v1/app/registration` (`action=begin`, `archetype=PersonalAgent`, `auth_method=client_secret`, `request_user_info=open_id`)
//! 3. 将权限/事件/回调经 JSON -> gzip -> base64url(无填充) 打包到 `addons` 参数，生成扫码 URL 与本地 SVG 二维码
//! 4. 轮询 `action=poll` 直至扫码建应用完成，直接获得 `app_id`、`app_secret`、扫码人 `open_id/name` 及租户品牌（支持 feishu ↔ lark 自动跟随）

use std::io::Write;
use std::time::Duration;

use base64::Engine as _;
use flate2::{Compression, write::GzEncoder};
use qrcode::{QrCode, render::svg};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::{Brand, now_ms};

/// 扫码建应用默认申请的最小权限集（遵循 DevPulse 最小权限原则：不申请全量群消息 `im:message.group_msg`）。
pub const BOT_SCOPES: &[&str] = &[
    "im:message:send_as_bot",
    "im:message:update",
    "im:message.p2p_msg:readonly",
    "im:message.group_at_msg:readonly",
    "im:message:readonly",
    "im:message.reactions:write_only",
    "im:chat:read",
    "im:chat.members:read",
    "im:chat.members:bot_access",
];

/// 只读文档权限：个人版扫码时一并申请，机器人被加进表格 / 文档后即可直接读取。
pub const DOC_READ_SCOPES: &[&str] = &[
    "docx:document:readonly",
    "bitable:app:readonly",
    "sheets:spreadsheet:readonly",
    "drive:drive:readonly",
    "wiki:wiki:readonly",
];

/// 团队版额外权限：读取机器人自身的版本信息，用来判断是否已对同事开放。
pub const SELF_INFO_SCOPES: &[&str] = &["application:application:self_manage"];

/// 团队版手动补权清单中的文档权限（需要回写认领人与状态，因此多维表为可编辑）。
pub const TEAM_DOC_SCOPES: &[&str] = &[
    "docx:document:readonly",
    "bitable:app",
    "sheets:spreadsheet:readonly",
    "drive:drive:readonly",
    "wiki:wiki:readonly",
];

/// 扫码建应用的使用场景，决定申请哪些权限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppProfile {
    /// 个人版：聊天 + 只读文档，一个应用全部打通。
    Personal,
    /// 团队版：聊天 + 读取自身发布状态；文档权限由管理员按需补齐。
    Team,
}

impl AppProfile {
    /// 扫码创建时申请的权限。
    pub fn register_scopes(self) -> Vec<&'static str> {
        let extra = match self {
            Self::Personal => DOC_READ_SCOPES,
            Self::Team => SELF_INFO_SCOPES,
        };
        BOT_SCOPES.iter().chain(extra).copied().collect()
    }

    /// 供用户复制到飞书后台批量导入的完整权限清单（含文档）。
    pub fn import_scopes(self) -> Vec<&'static str> {
        let mut out = self.register_scopes();
        if self == Self::Team {
            out.extend(TEAM_DOC_SCOPES);
        }
        out
    }
}

/// 长连接订阅事件清单。
pub const BOT_EVENTS: &[&str] = &[
    "im.message.receive_v1",
    "im.chat.member.bot.added_v1",
    "im.chat.member.bot.deleted_v1",
];

/// 长连接订阅卡片回调清单。
pub const BOT_CALLBACKS: &[&str] = &["card.action.trigger"];

/// 手动建应用（Lark 国际版或受限企业）可直接批量导入的权限与事件清单。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManualSetupGuide {
    pub scopes_import_json: Value,
    pub events: Vec<String>,
    pub callbacks: Vec<String>,
}

pub fn manual_setup_guide(profile: AppProfile) -> ManualSetupGuide {
    ManualSetupGuide {
        scopes_import_json: json!({
            "scopes": {
                "tenant": profile.import_scopes(),
                "user": []
            }
        }),
        events: BOT_EVENTS.iter().map(|s| s.to_string()).collect(),
        callbacks: BOT_CALLBACKS.iter().map(|s| s.to_string()).collect(),
    }
}

/// 打包 `addons`：JSON -> gzip -> base64url（无填充）。
pub fn pack_addons(profile: AppProfile) -> Result<String, String> {
    let payload = json!({
        "preset": false,
        "scopes": {
            "tenant": profile.register_scopes(),
        },
        "events": {
            "items": {
                "tenant": BOT_EVENTS,
            }
        },
        "callbacks": {
            "items": BOT_CALLBACKS,
        }
    });
    let raw = serde_json::to_vec(&payload).map_err(|e| format!("序列化 addons 失败：{e}"))?;
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&raw).map_err(|e| format!("压缩 addons 失败：{e}"))?;
    let gz = enc.finish().map_err(|e| format!("完成压缩 addons 失败：{e}"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(gz))
}

/// 离线生成 SVG 二维码（纯本地计算，绝不外发扫码链接到第三方服务）。
pub fn render_qr_svg(content: &str) -> Result<String, String> {
    let code = QrCode::new(content.as_bytes()).map_err(|e| format!("生成二维码失败：{e}"))?;
    let xml = code
        .render::<svg::Color<'_>>()
        .min_dimensions(220, 220)
        .quiet_zone(true)
        .dark_color(svg::Color("#111827"))
        .light_color(svg::Color("#ffffff"))
        .build();
    Ok(xml)
}

#[derive(Debug, Clone)]
pub struct RegisterConfig {
    pub profile: AppProfile,
    pub brand: Brand,
    pub accounts_base: Option<String>,
    pub name: String,
    pub desc: String,
}

impl Default for RegisterConfig {
    fn default() -> Self {
        Self {
            profile: AppProfile::Personal,
            brand: Brand::Feishu,
            accounts_base: None,
            name: "DevPulse 派活助手".into(),
            desc: "DevPulse 飞书派活与卡片回复机器人".into(),
        }
    }
}

impl RegisterConfig {
    fn accounts_url(&self, brand: Brand) -> String {
        if let Some(ref custom) = self.accounts_base
            && !custom.trim().is_empty()
            && brand == self.brand
        {
            return custom.trim_end_matches('/').to_string();
        }
        brand.bases().1.to_string()
    }
}

/// 正在等待扫码的注册会话（服务端/桌面端保存）。
#[derive(Debug, Clone)]
pub struct RegistrationSession {
    pub session_id: String,
    pub qr_url: String,
    pub qr_svg: String,
    pub expires_at: i64,
    pub interval_secs: u64,
    pub device_code: String,
    pub brand: Brand,
    pub cfg: RegisterConfig,
}

/// 返回给前端展示的脱敏扫码会话视图（不暴露内部 `device_code`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistrationView {
    pub session_id: String,
    pub qr_url: String,
    pub qr_svg: String,
    pub expires_at: i64,
    pub interval_secs: u64,
    pub brand: Brand,
}

impl RegistrationSession {
    pub fn view(&self) -> RegistrationView {
        RegistrationView {
            session_id: self.session_id.clone(),
            qr_url: self.qr_url.clone(),
            qr_svg: self.qr_svg.clone(),
            expires_at: self.expires_at,
            interval_secs: self.interval_secs,
            brand: self.brand,
        }
    }
}

/// 扫码完成后飞书返回的应用凭据与扫码人（主人）身份。
#[derive(Clone)]
pub struct RegisteredCredentials {
    pub app_id: String,
    pub app_secret: String,
    pub owner_open_id: Option<String>,
    pub owner_name: Option<String>,
    pub brand: Brand,
}

impl std::fmt::Debug for RegisteredCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredCredentials")
            .field("app_id", &self.app_id)
            .field("app_secret", &"[REDACTED]")
            .field("owner_open_id", &self.owner_open_id)
            .field("owner_name", &self.owner_name)
            .field("brand", &self.brand)
            .finish()
    }
}

/// 单次轮询结果。
#[derive(Debug)]
pub enum PollOutcome {
    Pending { interval_secs: u64, brand: Brand },
    Completed(RegisteredCredentials),
    Expired,
    Denied,
    Error(String),
}

async fn post_form(
    http: &reqwest::Client,
    accounts_base: &str,
    form: &[(&str, &str)],
) -> Result<(u16, Value), String> {
    let endpoint = format!("{accounts_base}/oauth/v1/app/registration");
    let resp = http
        .post(&endpoint)
        .timeout(Duration::from_secs(20))
        .form(form)
        .send()
        .await
        .map_err(|e| format!("请求飞书扫码注册接口失败：{e}"))?;
    let status = resp.status().as_u16();
    let bytes = resp.bytes().await.map_err(|e| format!("读取飞书响应失败：{e}"))?;
    let val: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    Ok((status, val))
}

fn json_positive_u64(v: Option<&Value>, fallback: u64) -> u64 {
    match v {
        Some(Value::Number(n)) => n.as_u64().filter(|&x| x > 0).unwrap_or(fallback),
        Some(Value::String(s)) => s.parse::<u64>().ok().filter(|&x| x > 0).unwrap_or(fallback),
        _ => fallback,
    }
}

/// 发起扫码创建飞书自建应用流程，返回二维码链接与离线 SVG。
pub async fn begin_registration(
    http: &reqwest::Client,
    cfg: RegisterConfig,
) -> Result<RegistrationSession, String> {
    let base = cfg.accounts_url(cfg.brand);
    let _ = post_form(http, &base, &[("action", "init")]).await?;
    let (status, body) = post_form(
        http,
        &base,
        &[
            ("action", "begin"),
            ("archetype", "PersonalAgent"),
            ("auth_method", "client_secret"),
            ("request_user_info", "open_id"),
        ],
    )
    .await?;

    let device_code = body
        .get("device_code")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let complete_uri = body.get("verification_uri_complete").and_then(Value::as_str);
    let link = complete_uri
        .or_else(|| body.get("verification_uri").and_then(Value::as_str))
        .unwrap_or("");
    if status >= 400 || device_code.is_empty() || link.is_empty() {
        let err_code = body.get("error").and_then(Value::as_str).unwrap_or("");
        let err_desc = body.get("error_description").and_then(Value::as_str).unwrap_or("");
        return Err(format!("飞书未返回扫码注册链接（HTTP {status} {err_code} {err_desc}）"));
    }

    let mut url = Url::parse(link).map_err(|e| format!("解析飞书注册链接失败：{e}"))?;
    let addons = pack_addons(cfg.profile)?;
    {
        let mut q = url.query_pairs_mut();
        if complete_uri.is_none()
            && let Some(uc) = body.get("user_code").and_then(Value::as_str).filter(|s| !s.is_empty())
        {
            q.append_pair("user_code", uc);
        }
        q.append_pair("from", "sdk");
        q.append_pair("source", "node-sdk");
        q.append_pair("tp", "sdk");
        q.append_pair("name", &cfg.name);
        q.append_pair("desc", &cfg.desc);
        q.append_pair("addons", &addons);
        q.append_pair("createOnly", "true");
    }

    let expires_in = json_positive_u64(body.get("expires_in").or_else(|| body.get("expire_in")), 600);
    let interval_secs = json_positive_u64(body.get("interval"), 5).clamp(2, 30);
    let qr_url = url.to_string();
    let qr_svg = render_qr_svg(&qr_url)?;
    let mut sid = [0u8; 12];
    getrandom::fill(&mut sid).map_err(|e| format!("生成会话 ID 失败：{e}"))?;

    Ok(RegistrationSession {
        session_id: hex::encode(sid),
        qr_url,
        qr_svg,
        expires_at: now_ms() + (expires_in as i64) * 1000,
        interval_secs,
        device_code,
        brand: cfg.brand,
        cfg,
    })
}

/// 轮询一次扫码创建状态（若扫码企业属于国际版 Lark / 国内版飞书会自动切换端点续查）。
pub async fn poll_registration_once(
    http: &reqwest::Client,
    session: &mut RegistrationSession,
) -> PollOutcome {
    if now_ms() >= session.expires_at {
        return PollOutcome::Expired;
    }

    for _attempt in 0..2 {
        let base = session.cfg.accounts_url(session.brand);
        let (status, body) = match post_form(
            http,
            &base,
            &[("action", "poll"), ("device_code", session.device_code.as_str())],
        )
        .await
        {
            Ok(v) => v,
            Err(e) => return PollOutcome::Error(e),
        };

        let err = body.get("error").and_then(Value::as_str).unwrap_or("");
        match err {
            "expired_token" => return PollOutcome::Expired,
            "access_denied" => return PollOutcome::Denied,
            _ => {}
        }

        let user_info = body.get("user_info").and_then(Value::as_object);
        let raw_brand = user_info
            .and_then(|u| u.get("tenant_brand"))
            .and_then(Value::as_str)
            .or_else(|| body.get("tenant_brand").and_then(Value::as_str))
            .unwrap_or("")
            .to_ascii_lowercase();

        let client_id = body.get("client_id").and_then(Value::as_str).unwrap_or("");
        let client_secret = body.get("client_secret").and_then(Value::as_str).unwrap_or("");
        if !client_id.is_empty() && !client_secret.is_empty() && status < 400 {
            let final_brand = match raw_brand.as_str() {
                "feishu" => Brand::Feishu,
                "lark" => Brand::Lark,
                _ => session.brand,
            };
            let owner_open_id = user_info
                .and_then(|u| u.get("open_id"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let owner_name = user_info
                .and_then(|u| u.get("name"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            return PollOutcome::Completed(RegisteredCredentials {
                app_id: client_id.to_string(),
                app_secret: client_secret.to_string(),
                owner_open_id,
                owner_name,
                brand: final_brand,
            });
        }

        // 若扫码人所在企业属于另一端（feishu ↔ lark），立即切端重试
        if matches!(raw_brand.as_str(), "feishu" | "lark") {
            let next_brand = Brand::parse(&raw_brand);
            if next_brand != session.brand {
                session.brand = next_brand;
                continue;
            }
        }

        return match err {
            "" | "authorization_pending" => PollOutcome::Pending {
                interval_secs: session.interval_secs,
                brand: session.brand,
            },
            "slow_down" => {
                session.interval_secs = (session.interval_secs + 5).min(30);
                PollOutcome::Pending {
                    interval_secs: session.interval_secs,
                    brand: session.brand,
                }
            }
            other => {
                let desc = body.get("error_description").and_then(Value::as_str).unwrap_or("");
                PollOutcome::Error(format!("飞书扫码注册异常：{other} {desc}").trim().to_string())
            }
        };
    }

    PollOutcome::Pending {
        interval_secs: session.interval_secs,
        brand: session.brand,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Form, Router, routing::post};
    use flate2::read::GzDecoder;
    use std::collections::HashMap;
    use std::io::Read;
    use std::sync::{Arc, Mutex};

    #[test]
    fn packs_addons_as_gzip_base64url_without_group_msg() {
        let packed = pack_addons(AppProfile::Personal).unwrap();
        assert!(!packed.contains('='));
        let gz = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&packed).unwrap();
        let mut dec = GzDecoder::new(gz.as_slice());
        let mut raw = String::new();
        dec.read_to_string(&mut raw).unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["preset"], false);
        let scopes = v["scopes"]["tenant"].as_array().unwrap();
        assert!(scopes.iter().any(|s| s == "im:message:send_as_bot"));
        assert!(scopes.iter().any(|s| s == "im:message.group_at_msg:readonly"));
        assert!(!scopes.iter().any(|s| s == "im:message.group_msg"));
        assert_eq!(v["callbacks"]["items"][0], "card.action.trigger");
        // 个人版一次扫码打通聊天与只读文档，且不申请任何文档写权限
        for need in DOC_READ_SCOPES {
            assert!(scopes.iter().any(|s| s == need), "缺少 {need}");
        }
        assert!(!scopes.iter().any(|s| s == "bitable:app" || s == "drive:drive"));
    }

    #[test]
    fn team_profile_keeps_registration_minimal_but_import_list_covers_docs() {
        let reg = AppProfile::Team.register_scopes();
        assert!(reg.contains(&"application:application:self_manage"));
        assert!(!reg.iter().any(|s| s.starts_with("bitable") || s.starts_with("docx")));
        let guide = manual_setup_guide(AppProfile::Team);
        let import = guide.scopes_import_json["scopes"]["tenant"].as_array().unwrap();
        assert!(import.iter().any(|s| s == "bitable:app"));
        assert!(import.iter().any(|s| s == "im:message:send_as_bot"));
    }

    #[test]
    fn renders_offline_svg_qr() {
        let svg = render_qr_svg("https://accounts.feishu.cn/app/register?code=demo").unwrap();
        assert!(svg.contains("<svg"));
        assert!(svg.contains("</svg>"));
    }

    #[tokio::test]
    async fn full_device_registration_flow_begin_poll_complete() {
        let step = Arc::new(Mutex::new(0usize));
        let st_clone = step.clone();
        let app = Router::new().route(
            "/oauth/v1/app/registration",
            post(move |Form(form): Form<HashMap<String, String>>| {
                let step = st_clone.clone();
                async move {
                    match form.get("action").map(String::as_str) {
                        Some("init") => axum::Json(json!({"ok": true})),
                        Some("begin") => {
                            assert_eq!(form.get("archetype").map(String::as_str), Some("PersonalAgent"));
                            assert_eq!(form.get("auth_method").map(String::as_str), Some("client_secret"));
                            axum::Json(json!({
                                "device_code": "dev_code_123",
                                "verification_uri_complete": "https://accounts.feishu.cn/scan?user_code=ABCD",
                                "expires_in": 300,
                                "interval": 3
                            }))
                        }
                        Some("poll") => {
                            let mut n = step.lock().unwrap();
                            *n += 1;
                            if *n == 1 {
                                axum::Json(json!({"error": "authorization_pending"}))
                            } else {
                                axum::Json(json!({
                                    "client_id": "cli_scanned_app",
                                    "client_secret": "sec_scanned_999",
                                    "user_info": {
                                        "open_id": "ou_owner_001",
                                        "name": "张三",
                                        "tenant_brand": "feishu"
                                    }
                                }))
                            }
                        }
                        _ => axum::Json(json!({"error": "invalid_request"})),
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let http = reqwest::Client::new();
        let mut sess = begin_registration(
            &http,
            RegisterConfig {
                profile: AppProfile::Personal,
                brand: Brand::Feishu,
                accounts_base: Some(format!("http://{addr}")),
                name: "DevPulse".into(),
                desc: "desc".into(),
            },
        )
        .await
        .unwrap();
        assert!(sess.qr_url.contains("addons="));
        assert!(sess.qr_url.contains("createOnly=true"));
        assert!(sess.qr_svg.contains("<svg"));

        assert!(matches!(poll_registration_once(&http, &mut sess).await, PollOutcome::Pending { .. }));
        match poll_registration_once(&http, &mut sess).await {
            PollOutcome::Completed(c) => {
                assert_eq!(c.app_id, "cli_scanned_app");
                assert_eq!(c.app_secret, "sec_scanned_999");
                assert_eq!(c.owner_open_id.as_deref(), Some("ou_owner_001"));
                assert_eq!(c.owner_name.as_deref(), Some("张三"));
                assert_eq!(c.brand, Brand::Feishu);
            }
            other => panic!("unexpected poll outcome: {other:?}"),
        }

        srv.abort();
        let _ = srv.await;
    }
}
