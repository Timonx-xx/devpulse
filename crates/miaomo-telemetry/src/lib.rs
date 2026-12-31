pub mod github;
pub mod model;
pub mod ratelimit;
pub mod store;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::github::{GithubDownloadsCache, now_ms};
use crate::model::{BreakdownScope, PingPayload};
use crate::ratelimit::RateLimiter;
use crate::store::TelemetryStore;

const ADMIN_COOKIE_NAME: &str = "miaomo_telemetry_session";
const MAX_PING_BODY_BYTES: usize = 2048;
const ADMIN_HTML: &str = include_str!("admin_ui.html");

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<TelemetryStore>,
    pub admin_token_hash: [u8; 32],
    pub session_cookie_value: String,
    pub ping_ip_limiter: Arc<RateLimiter>,
    pub ping_install_limiter: Arc<RateLimiter>,
    pub auth_ip_limiter: Arc<RateLimiter>,
    pub github: Option<Arc<GithubDownloadsCache>>,
}

pub struct ServerConfig {
    pub store: Arc<TelemetryStore>,
    pub admin_token: String,
    pub github_repo: Option<String>,
    pub github_token: Option<String>,
    pub ping_ip_limit_per_10m: usize,
    pub ping_install_limit_per_hour: usize,
}

impl ServerConfig {
    pub fn new(store: Arc<TelemetryStore>, admin_token: String) -> Self {
        Self {
            store,
            admin_token,
            github_repo: Some("Timonx-xx/miaomo".to_string()),
            github_token: None,
            ping_ip_limit_per_10m: 30,
            ping_install_limit_per_hour: 12,
        }
    }
}

pub fn build_router(cfg: ServerConfig) -> Router {
    let admin_token_hash = sha256_bytes(cfg.admin_token.as_bytes());
    let mut cookie_salt = [0u8; 16];
    let _ = getrandom::fill(&mut cookie_salt);
    let mut session_hasher = Sha256::new();
    session_hasher.update(admin_token_hash);
    session_hasher.update(cookie_salt);
    let session_cookie_value = hex::encode(session_hasher.finalize());

    let github = cfg
        .github_repo
        .filter(|r| !r.trim().is_empty())
        .map(|repo| Arc::new(GithubDownloadsCache::new(repo, cfg.github_token)));

    let state = AppState {
        store: cfg.store,
        admin_token_hash,
        session_cookie_value,
        ping_ip_limiter: Arc::new(RateLimiter::new(
            Duration::from_secs(600),
            cfg.ping_ip_limit_per_10m,
        )),
        ping_install_limiter: Arc::new(RateLimiter::new(
            Duration::from_secs(3600),
            cfg.ping_install_limit_per_hour,
        )),
        auth_ip_limiter: Arc::new(RateLimiter::new(Duration::from_secs(600), 20)),
        github,
    };

    let ping_route = Router::new()
        .route("/v1/ping", post(handle_ping))
        .layer(DefaultBodyLimit::max(MAX_PING_BODY_BYTES));

    Router::new()
        .merge(ping_route)
        .route("/health", get(handle_health))
        .route("/admin", get(handle_admin_ui))
        .route("/admin/", get(handle_admin_ui))
        .route("/admin/login", post(handle_admin_login))
        .route("/admin/logout", post(handle_admin_logout))
        .route("/admin/api/summary", get(handle_admin_summary))
        .layer(DefaultBodyLimit::max(8192))
        .with_state(state)
}

async fn handle_health() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "service": "miaomo-telemetry",
            "version": env!("CARGO_PKG_VERSION"),
        })),
    )
}

/// 最小上报接口：只接受严格 4 字段 JSON，内存哈希限流，不保存也不打印客户端 IP。
async fn handle_ping(
    State(st): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(payload): Json<PingPayload>,
) -> Response {
    let client_key = ephemeral_client_key(&headers, Some(peer));
    if !st.ping_ip_limiter.check(&client_key) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "rate_limited" })),
        )
            .into_response();
    }

    let validated = match payload.validate() {
        Ok(v) => v,
        Err(msg) => {
            return (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response();
        }
    };

    if !st.ping_install_limiter.check(&validated.install_id) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "install_rate_limited" })),
        )
            .into_response();
    }

    match st.store.record_ping(&validated, now_ms()) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "storage_error" })),
        )
            .into_response(),
    }
}

async fn handle_admin_ui() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::HeaderName::from_static("x-content-type-options"),
                "nosniff",
            ),
            (header::HeaderName::from_static("x-frame-options"), "DENY"),
        ],
        Html(ADMIN_HTML),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginReq {
    token: String,
}

async fn handle_admin_login(
    State(st): State<AppState>,
    headers: HeaderMap,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(req): Json<LoginReq>,
) -> Response {
    let client_key = ephemeral_client_key(&headers, Some(peer));
    if !st.auth_ip_limiter.check(&client_key) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "too_many_attempts" })),
        )
            .into_response();
    }

    if !verify_admin_token(&st, req.token.trim()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        )
            .into_response();
    }

    let secure = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.eq_ignore_ascii_case("https"))
        .unwrap_or(false);
    let cookie = if secure {
        format!(
            "{ADMIN_COOKIE_NAME}={}; HttpOnly; SameSite=Strict; Secure; Path=/; Max-Age=86400",
            st.session_cookie_value
        )
    } else {
        format!(
            "{ADMIN_COOKIE_NAME}={}; HttpOnly; SameSite=Strict; Path=/; Max-Age=86400",
            st.session_cookie_value
        )
    };

    let mut resp = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}

async fn handle_admin_logout() -> Response {
    let mut resp = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    if let Ok(val) = HeaderValue::from_str(&format!(
        "{ADMIN_COOKIE_NAME}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0"
    )) {
        resp.headers_mut().insert(header::SET_COOKIE, val);
    }
    resp
}

#[derive(Deserialize)]
struct SummaryQuery {
    scope: Option<String>,
}

async fn handle_admin_summary(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<SummaryQuery>,
) -> Response {
    if !is_admin_authorized(&st, &headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized" })),
        )
            .into_response();
    }

    let scope = BreakdownScope::parse(query.scope.as_deref());
    let mut summary = match st.store.summary(now_ms(), scope) {
        Ok(s) => s,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "storage_error" })),
            )
                .into_response();
        }
    };

    if let Some(gh) = &st.github {
        summary.github_downloads = Some(gh.get().await);
    }

    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(summary),
    )
        .into_response()
}

/// 仅用于内存单向哈希限流，不落盘、不输出日志。
fn ephemeral_client_key(headers: &HeaderMap, peer: Option<SocketAddr>) -> String {
    if let Some(real_ip) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()) {
        let trimmed = real_ip.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok())
        && let Some(first) = xff.split(',').next().map(str::trim)
        && !first.is_empty()
    {
        return first.to_string();
    }
    peer.map(|a| a.ip().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(input);
    h.finalize().into()
}

fn verify_admin_token(st: &AppState, candidate: &str) -> bool {
    if candidate.is_empty() {
        return false;
    }
    let digest = sha256_bytes(candidate.as_bytes());
    bool::from(digest.ct_eq(&st.admin_token_hash))
}

fn is_admin_authorized(st: &AppState, headers: &HeaderMap) -> bool {
    if let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok())
        && let Some(token) = auth.strip_prefix("Bearer ").map(str::trim)
        && verify_admin_token(st, token)
    {
        return true;
    }
    if let Some(cookies) = headers.get(header::COOKIE).and_then(|v| v.to_str().ok()) {
        for part in cookies.split(';') {
            let trimmed = part.trim();
            if let Some(val) = trimmed.strip_prefix(&format!("{ADMIN_COOKIE_NAME}="))
                && bool::from(val.as_bytes().ct_eq(st.session_cookie_value.as_bytes()))
            {
                return true;
            }
        }
    }
    false
}
