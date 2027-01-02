//! 远程 MCP：让 claude.ai 等只支持远程连接器的客户端通过本 Hub 派活。
//! 连接器是一把由 Hub 托管密钥的 Bot，只能做主人在各电脑上授权过的事，且不能代为审批。
use super::*;
use axum::Form;
use axum::http::HeaderValue;
use base64::Engine as _;
use devpulse_core::bot::{Frame, Identity, device_tag, parse_task_handle};
use std::collections::HashMap;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS hub_mcp_connectors(
 bot_id TEXT PRIMARY KEY REFERENCES hub_account_bots(id) ON DELETE CASCADE,
 identity_enc TEXT NOT NULL,
 enabled INTEGER NOT NULL DEFAULT 1,
 created_at INTEGER NOT NULL,
 last_used_at INTEGER
);
CREATE TABLE IF NOT EXISTS hub_mcp_clients(
 client_id TEXT PRIMARY KEY,
 name TEXT NOT NULL,
 redirect_uris TEXT NOT NULL,
 created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS hub_mcp_tokens(
 id TEXT PRIMARY KEY,
 bot_id TEXT NOT NULL REFERENCES hub_mcp_connectors(bot_id) ON DELETE CASCADE,
 client_id TEXT NOT NULL REFERENCES hub_mcp_clients(client_id) ON DELETE CASCADE,
 access_hash TEXT NOT NULL UNIQUE,
 refresh_hash TEXT NOT NULL UNIQUE,
 access_expires INTEGER NOT NULL,
 refresh_expires INTEGER NOT NULL,
 created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_hub_mcp_tokens_bot ON hub_mcp_tokens(bot_id);
"#;

const CONNECT_TTL: i64 = 10 * 60_000;
const CODE_TTL: i64 = 60_000;
const ACCESS_TTL: i64 = 3_600_000;
const REFRESH_TTL: i64 = 30 * 86_400_000;
const MAX_CONNECTORS: i64 = 10;
const MAX_CLIENTS: i64 = 1000;
const ONLINE: i64 = 90_000;
const REPLY_WAIT: std::time::Duration = std::time::Duration::from_secs(25);
const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];

#[derive(Default)]
pub struct State_ {
    connect: HashMap<String, (String, i64)>,
    codes: HashMap<String, AuthCode>,
    fails: (i64, u32),
}

struct AuthCode {
    bot: String,
    client: String,
    redirect: String,
    challenge: String,
    expires: i64,
}

fn lock(h: &Hub) -> std::sync::MutexGuard<'_, State_> {
    let mut g = h.mcp.lock().unwrap_or_else(|p| p.into_inner());
    let now = now_ms();
    g.connect.retain(|_, c| c.1 > now);
    g.codes.retain(|_, c| c.expires > now);
    g
}

fn secret(prefix: &str) -> Result<String, ApiError> {
    let b = devpulse_core::bot::random::<32>().map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(format!("{prefix}{}", hex::encode(b)))
}

/// 对外地址：优先 `MIAOMO_PUBLIC_URL`，否则取请求主机名（反向代理须转发 Host 与 X-Forwarded-Proto）。
fn base(headers: &HeaderMap) -> String {
    if let Some(u) = env_dual("MIAOMO_PUBLIC_URL", "DEVPULSE_PUBLIC_URL") {
        return u.trim().trim_end_matches('/').to_string();
    }
    let get = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).unwrap_or_default();
    let host: String = get("host").chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']')).collect();
    let local = ["localhost", "127.0.0.1", "[::1]"].iter().any(|l| host == *l || host.starts_with(&format!("{l}:")));
    let scheme = match get("x-forwarded-proto") {
        "http" => "http",
        "https" => "https",
        _ if local => "http",
        _ => "https",
    };
    format!("{scheme}://{host}")
}

// ------------------------------------------------------------ 桌面端管理

pub fn bridge(h: &Hub, uid: &str, action: &str, v: &Value) -> Result<Value, ApiError> {
    let now = now_ms();
    let owned = |bot: &str| -> Result<(), ApiError> {
        h.db()
            .query_row(
                "SELECT 1 FROM hub_mcp_connectors c JOIN hub_account_bots b ON b.id=c.bot_id WHERE c.bot_id=? AND b.owner_user_id=?",
                params![bot, uid],
                |_| Ok(()),
            )
            .optional()?
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "连接器不存在".into()))
    };
    let bot = v["bot"].as_str().unwrap_or_default();
    ensure_open(&h.db())?;
    match action {
        "create" => {
            crate::private_bots::require_bot_admin(&h.db(), uid)?;
            let name: String = v["name"].as_str().unwrap_or_default().trim().chars().take(60).collect();
            let name = if name.is_empty() { "远程连接器".to_string() } else { name };
            let (device, key) = (v["device_id"].as_str().unwrap_or_default(), v["device_pub_key"].as_str().unwrap_or_default());
            if device.is_empty() || device.len() > 80 || key.len() != 128 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(bad("设备信息无效"));
            }
            let id = uuid::Uuid::parse_str(&new_id()).map_err(|_| bad("编号无效"))?.to_string();
            let identity = Identity::generate().map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let raw = zeroize::Zeroizing::new(serde_json::to_string(&identity).map_err(|e| bad(&e.to_string()))?);
            let enc = h.cipher.encrypt("mcp_identity", &raw).map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let db = h.db();
            let tx = db.unchecked_transaction()?;
            let n: i64 = tx.query_row(
                "SELECT count(*) FROM hub_mcp_connectors c JOIN hub_account_bots b ON b.id=c.bot_id WHERE b.owner_user_id=?",
                [uid],
                |r| r.get(0),
            )?;
            if n >= MAX_CONNECTORS {
                return Err(bad("最多创建 10 个远程连接器，请先删除不用的"));
            }
            tx.execute(
                "INSERT INTO hub_account_bots(id,owner_user_id,creator_device_id,creator_device_pub,bot_pub_key,bot_name,expires,confirmed,created_at) VALUES(?,?,?,?,?,?,0,1,?)",
                params![id, uid, device, key, identity.public(), name, now],
            )?;
            tx.execute("INSERT INTO hub_mcp_connectors(bot_id,identity_enc,created_at) VALUES(?,?,?)", params![id, enc, now])?;
            tx.commit()?;
            Ok(json!({"bot": id, "bot_pub_key": identity.public(), "name": name}))
        }
        "code" => {
            owned(bot)?;
            let raw = devpulse_core::bot::random::<12>().map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let code = hex::encode(raw);
            let mut g = lock(h);
            g.connect.retain(|_, c| c.0 != bot);
            g.connect.insert(sha(&code), (bot.to_string(), now + CONNECT_TTL));
            Ok(json!({"code": code, "expires_at": now + CONNECT_TTL}))
        }
        "enable" => {
            owned(bot)?;
            let on = v["enabled"] == true;
            let db = h.db();
            db.execute("UPDATE hub_mcp_connectors SET enabled=? WHERE bot_id=?", params![on, bot])?;
            if !on {
                db.execute("DELETE FROM hub_mcp_tokens WHERE bot_id=?", [bot])?;
            }
            Ok(json!({"enabled": on}))
        }
        "list" => {
            let db = h.db();
            let mut st = db.prepare(
                "SELECT c.bot_id,b.bot_name,b.bot_pub_key,c.enabled,c.created_at,c.last_used_at,
                   (SELECT group_concat(DISTINCT k.name) FROM hub_mcp_tokens t JOIN hub_mcp_clients k ON k.client_id=t.client_id WHERE t.bot_id=c.bot_id AND t.refresh_expires>?1)
                 FROM hub_mcp_connectors c JOIN hub_account_bots b ON b.id=c.bot_id WHERE b.owner_user_id=?2 ORDER BY c.created_at",
            )?;
            let list = st
                .query_map(params![now, uid], |r| {
                    Ok(json!({"bot": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "bot_pub_key": r.get::<_, String>(2)?, "enabled": r.get::<_, bool>(3)?,
                        "created_at": r.get::<_, i64>(4)?, "last_used_at": r.get::<_, Option<i64>>(5)?, "clients": r.get::<_, Option<String>>(6)?}))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!({"connectors": list}))
        }
        _ => Err(ApiError(StatusCode::NOT_FOUND, "Not Found".into())),
    }
}

// ------------------------------------------------------------ OAuth 2.1

pub async fn resource_metadata(headers: HeaderMap) -> Json<Value> {
    let b = base(&headers);
    Json(json!({"resource": format!("{b}/mcp"), "authorization_servers": [b], "bearer_methods_supported": ["header"], "resource_name": "喵陌"}))
}

pub async fn server_metadata(headers: HeaderMap) -> Json<Value> {
    let b = base(&headers);
    Json(json!({
        "issuer": b,
        "authorization_endpoint": format!("{b}/oauth/authorize"),
        "token_endpoint": format!("{b}/oauth/token"),
        "registration_endpoint": format!("{b}/oauth/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "authorization_response_iss_parameter_supported": true,
    }))
}

fn oauth_error(code: &str, msg: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({"error": code, "error_description": msg}))).into_response()
}

fn redirect_ok(raw: &str) -> bool {
    raw.len() <= 500
        && reqwest::Url::parse(raw).is_ok_and(|u| {
            u.fragment().is_none()
                && u.username().is_empty()
                && u.password().is_none()
                && match u.scheme() {
                    "https" => u.host_str().is_some(),
                    "http" => matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
                    _ => false,
                }
        })
}

pub async fn register(State(h): State<Hub>, Json(v): Json<Value>) -> Result<Response, ApiError> {
    let uris: Vec<String> = serde_json::from_value(v["redirect_uris"].clone()).unwrap_or_default();
    if uris.is_empty() || uris.len() > 5 || !uris.iter().all(|u| redirect_ok(u)) {
        return Ok(oauth_error("invalid_redirect_uri", "回调地址须为 HTTPS 或本机回环地址"));
    }
    let name: String = v["client_name"].as_str().unwrap_or("MCP 客户端").chars().filter(|c| !c.is_control()).take(60).collect();
    let now = now_ms();
    let id = secret("mcp_")?;
    let db = h.db();
    ensure_open(&db)?;
    db.execute("DELETE FROM hub_mcp_clients WHERE created_at<? AND client_id NOT IN (SELECT client_id FROM hub_mcp_tokens)", [now - 86_400_000])?;
    let n: i64 = db.query_row("SELECT count(*) FROM hub_mcp_clients", [], |r| r.get(0))?;
    if n >= MAX_CLIENTS {
        return Ok((StatusCode::TOO_MANY_REQUESTS, Json(json!({"error": "temporarily_unavailable"}))).into_response());
    }
    db.execute("INSERT INTO hub_mcp_clients VALUES(?,?,?,?)", params![id, name, json!(uris).to_string(), now])?;
    Ok((
        StatusCode::CREATED,
        Json(json!({"client_id": id, "client_name": name, "redirect_uris": uris, "token_endpoint_auth_method": "none", "grant_types": ["authorization_code", "refresh_token"], "response_types": ["code"]})),
    )
        .into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Authorize {
    response_type: String,
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    code_challenge_method: String,
    state: String,
    connect_code: String,
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

fn page(status: StatusCode, body: &str, redirect: Option<&str>) -> Response {
    let html = format!(
        r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="color-scheme" content="light dark"><title>连接喵陌</title><style>
body{{font:16px/1.6 system-ui,-apple-system,"PingFang SC",sans-serif;max-width:460px;margin:8vh auto;padding:0 20px}}h1{{font-size:20px}}label{{display:block;font-weight:600;margin:18px 0 6px}}
input[name=connect_code]{{width:100%;box-sizing:border-box;font:16px ui-monospace,Menlo,monospace;padding:12px;border:1px solid #8886;border-radius:10px}}button{{width:100%;min-height:46px;margin-top:14px;border:0;border-radius:10px;background:#1f6f4a;color:#fff;font:inherit;font-weight:600}}
li{{margin:4px 0}}.e{{color:#a5352a}}code{{overflow-wrap:anywhere}}:focus-visible{{outline:3px solid #4fae80;outline-offset:2px}}</style></head><body>{body}</body></html>"#
    );
    let origin = redirect.and_then(|r| reqwest::Url::parse(r).ok()).map(|u| u.origin().ascii_serialization()).unwrap_or_default();
    let csp = format!("default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'; form-action 'self' {origin}");
    let mut r = (status, axum::response::Html(html)).into_response();
    let hs = r.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&csp) {
        hs.insert("content-security-policy", v);
    }
    hs.insert("x-frame-options", HeaderValue::from_static("DENY"));
    hs.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    r
}

/// 校验客户端与回调；不合法时绝不跳转。
fn client(h: &Hub, q: &Authorize) -> Result<String, &'static str> {
    let row: Option<(String, String)> = h
        .db()
        .query_row("SELECT name,redirect_uris FROM hub_mcp_clients WHERE client_id=?", [&q.client_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
        .ok()
        .flatten();
    let (name, uris) = row.ok_or("客户端未注册，请在客户端里重新添加连接器")?;
    let uris: Vec<String> = serde_json::from_str(&uris).unwrap_or_default();
    if !uris.contains(&q.redirect_uri) {
        return Err("回调地址与注册时不一致");
    }
    let challenge = q.code_challenge.len() == 43 && q.code_challenge.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if q.response_type != "code" || q.code_challenge_method != "S256" || !challenge {
        return Err("客户端没有使用 PKCE S256，无法连接");
    }
    Ok(name)
}

fn consent(name: &str, q: &Authorize, error: Option<&str>) -> Response {
    let hidden: String = [
        ("response_type", &q.response_type),
        ("client_id", &q.client_id),
        ("redirect_uri", &q.redirect_uri),
        ("code_challenge", &q.code_challenge),
        ("code_challenge_method", &q.code_challenge_method),
        ("state", &q.state),
    ]
    .iter()
    .map(|(k, v)| format!(r#"<input type="hidden" name="{k}" value="{}">"#, esc(v)))
    .collect();
    let host = reqwest::Url::parse(&q.redirect_uri).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
    let err = error.map(|e| format!(r#"<p class="e" role="alert">{}</p>"#, esc(e))).unwrap_or_default();
    page(
        if error.is_some() { StatusCode::FORBIDDEN } else { StatusCode::OK },
        &format!(
            r#"<h1>允许「{}」连接喵陌？</h1><p>完成后将返回 <code>{}</code>。</p><ul><li>只能在你授权过的电脑和项目里派活、查看进度、补充说明和停止任务。</li><li>不能代你批准操作，也不能直接读取文件。</li><li>此连接的密钥由团队 Hub 托管，对话内容会经过 Hub 与该客户端。</li></ul>{err}
<form method="post" action="/oauth/authorize">{hidden}<label for="c">连接码</label><input id="c" name="connect_code" autocomplete="off" autocapitalize="off" spellcheck="false" required autofocus><p>在电脑端「设置 → Bot → 远程 MCP」生成，10 分钟内有效。</p><button>允许连接</button></form>"#,
            esc(name),
            esc(&host)
        ),
        Some(&q.redirect_uri),
    )
}

pub async fn authorize_page(State(h): State<Hub>, axum::extract::Query(q): axum::extract::Query<Authorize>) -> Response {
    match client(&h, &q) {
        Ok(name) => consent(&name, &q, None),
        Err(e) => page(StatusCode::BAD_REQUEST, &format!(r#"<h1>无法连接</h1><p class="e">{e}</p>"#), None),
    }
}

pub async fn authorize_submit(State(h): State<Hub>, headers: HeaderMap, Form(q): Form<Authorize>) -> Result<Response, ApiError> {
    let name = match client(&h, &q) {
        Ok(n) => n,
        Err(e) => return Ok(page(StatusCode::BAD_REQUEST, &format!(r#"<h1>无法连接</h1><p class="e">{e}</p>"#), None)),
    };
    let now = now_ms();
    let code = secret("mcc_")?;
    {
        let mut g = lock(&h);
        if now - g.fails.0 > 60_000 {
            g.fails = (now, 0);
        }
        if g.fails.1 >= 30 {
            return Ok(consent(&name, &q, Some("尝试次数过多，请一分钟后再试")));
        }
        let Some((bot, _)) = g.connect.remove(&sha(q.connect_code.trim())) else {
            g.fails.1 += 1;
            drop(g);
            return Ok(consent(&name, &q, Some("连接码无效或已过期，请在电脑端重新生成")));
        };
        g.codes.insert(
            sha(&code),
            AuthCode { bot, client: q.client_id.clone(), redirect: q.redirect_uri.clone(), challenge: q.code_challenge.clone(), expires: now + CODE_TTL },
        );
    }
    let mut url = reqwest::Url::parse(&q.redirect_uri).map_err(|_| bad("回调地址无效"))?;
    {
        let mut p = url.query_pairs_mut();
        p.append_pair("code", &code);
        if !q.state.is_empty() {
            p.append_pair("state", &q.state);
        }
        p.append_pair("iss", &base(&headers));
    }
    Ok((StatusCode::SEE_OTHER, [("location", url.to_string()), ("referrer-policy", "no-referrer".into())]).into_response())
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct TokenReq {
    grant_type: String,
    code: String,
    redirect_uri: String,
    client_id: String,
    code_verifier: String,
    refresh_token: String,
}

pub async fn token(State(h): State<Hub>, Form(q): Form<TokenReq>) -> Result<Response, ApiError> {
    let now = now_ms();
    let invalid = || Ok(oauth_error("invalid_grant", "授权已失效，请重新连接"));
    let bot = match q.grant_type.as_str() {
        "authorization_code" => {
            let Some(c) = lock(&h).codes.remove(&sha(&q.code)) else { return invalid() };
            let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(q.code_verifier.as_bytes()));
            if c.client != q.client_id || c.redirect != q.redirect_uri || c.challenge != challenge || q.code_verifier.len() < 43 {
                return invalid();
            }
            c.bot
        }
        "refresh_token" => {
            let row: Option<String> = h
                .db()
                .query_row(
                    "DELETE FROM hub_mcp_tokens WHERE refresh_hash=? AND client_id=? AND refresh_expires>? RETURNING bot_id",
                    params![sha(&q.refresh_token), q.client_id, now],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(bot) = row else { return invalid() };
            bot
        }
        _ => return Ok(oauth_error("unsupported_grant_type", "不支持的授权类型")),
    };
    let (access, refresh) = (secret("mca_")?, secret("mcr_")?);
    let db = h.db();
    db.execute("DELETE FROM hub_mcp_tokens WHERE refresh_expires<=?", [now])?;
    let n = db.execute(
        "INSERT INTO hub_mcp_tokens SELECT ?1,bot_id,?2,?3,?4,?5,?6,?7 FROM hub_mcp_connectors WHERE bot_id=?8 AND enabled=1",
        params![new_id(), q.client_id, sha(&access), sha(&refresh), now + ACCESS_TTL, now + REFRESH_TTL, now, bot],
    )?;
    if n == 0 {
        return invalid();
    }
    Ok(Json(json!({"access_token": access, "token_type": "Bearer", "expires_in": ACCESS_TTL / 1000, "refresh_token": refresh})).into_response())
}

// ------------------------------------------------------------ MCP

struct Connector {
    bot: String,
    uid: String,
    identity: Identity,
}

fn connector(h: &Hub, headers: &HeaderMap) -> Option<Connector> {
    let token = bearer(headers).ok()?;
    let now = now_ms();
    let db = h.db();
    ensure_open(&db).ok()?;
    let (bot, uid, enc): (String, String, String) = db
        .query_row(
            "SELECT c.bot_id,b.owner_user_id,c.identity_enc FROM hub_mcp_tokens t JOIN hub_mcp_connectors c ON c.bot_id=t.bot_id JOIN hub_account_bots b ON b.id=c.bot_id
             WHERE t.access_hash=? AND t.access_expires>? AND c.enabled=1 AND b.owner_user_id NOT IN (SELECT user_id FROM disabled_users)",
            params![sha(token), now],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .ok()??;
    let _ = db.execute("UPDATE hub_mcp_connectors SET last_used_at=? WHERE bot_id=?", params![now, bot]);
    let raw = zeroize::Zeroizing::new(h.cipher.decrypt("mcp_identity", &enc).ok()?);
    Some(Connector { bot, uid, identity: serde_json::from_str(&raw).ok()? })
}

fn tools() -> Value {
    let s = |d: &str| json!({"type": "string", "description": d});
    let tool = |name: &str, desc: &str, props: Value, req: &[&str], read: bool| {
        json!({"name": name, "description": desc, "inputSchema": {"type": "object", "properties": props, "required": req, "additionalProperties": false}, "annotations": {"readOnlyHint": read, "destructiveHint": false, "openWorldHint": !read}})
    };
    let (device, task) = (s("电脑名称或编号；只有一台时可省略"), s("任务编号，由 start_task 或 list_tasks 返回"));
    json!([
        tool("list_devices", "列出可用的电脑，以及每台电脑上可派活的项目和 Agent", json!({}), &[], true),
        tool("start_task", "在指定电脑的项目里新建任务并交给 Agent 执行，返回任务编号。执行需要时间，请随后用 watch_task 查看", json!({"text": s("任务说明"), "title": s("任务标题；可选，留空时自动从任务说明提取并去除模型前缀"), "project": s("项目名称或编号"), "agent": s("Agent 编号，如 codex、claude；可省略"), "device": device, "read_only": {"type": "boolean", "description": "只读模式，不改代码"}, "verify": {"type": "boolean", "description": "核验：逐条核对需求，没有证据不算完成。免验与实测确认只能由主人在电脑上操作"}}), &["text", "project"], false),
        tool("list_tasks", "列出由此连接器创建的任务", json!({"device": device}), &[], true),
        tool("watch_task", "查看任务状态与新消息；待审批的操作须由主人在电脑或手机上处理", json!({"task_id": task, "after": {"type": "integer", "description": "只返回此序号之后的消息"}, "device": device}), &["task_id"], true),
        tool("reply_task", "给任务补充说明；运行中为纠偏，已结束则继续下一轮", json!({"task_id": task, "text": s("补充内容"), "device": device}), &["task_id", "text"], false),
        tool("task_diff", "查看任务改动的文件清单和行数，不含代码内容", json!({"task_id": task, "device": device}), &["task_id"], true),
        tool("stop_task", "停止正在运行的任务", json!({"task_id": task, "device": device}), &["task_id"], false),
    ])
}

struct Target {
    id: String,
    name: String,
    key: String,
    online: bool,
    catalog: Value,
}

fn targets(h: &Hub, c: &Connector) -> Result<Vec<Target>, String> {
    let now = now_ms();
    let db = h.db();
    let mut st = db
        .prepare(
            "SELECT g.device_id,COALESCE(d.device_slug,g.device_id),g.device_pub_key,COALESCE(d.last_seen_at,0),g.sealed_catalog FROM hub_bot_device_grants g
             LEFT JOIN hub_owner_devices d ON d.owner_user_id=?1 AND d.device_id=g.device_id WHERE g.bot_id=?2 ORDER BY d.last_seen_at DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows = st
        .query_map(params![c.uid, c.bot], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, Vec<u8>>(4)?)))
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|(id, name, key, seen, raw)| {
            let catalog = serde_json::from_slice::<Frame>(&raw)
                .ok()
                .and_then(|f| c.identity.open_v2(&f, &id, &key, 400 * 86_400_000).ok())
                .unwrap_or(Value::Null);
            Target { online: now - seen <= ONLINE, id, name, key, catalog }
        })
        .collect())
}

fn pick(list: Vec<Target>, wanted: Option<&str>, task: Option<&str>) -> Result<Target, String> {
    if list.is_empty() {
        return Err("还没有电脑授权给此连接器，请主人在电脑端「设置 → Bot → 远程 MCP」授权".into());
    }
    let tag = task.and_then(|t| parse_task_handle(t).0);
    let names = list.iter().map(|t| t.name.clone()).collect::<Vec<_>>().join("、");
    let single = list.len() == 1;
    let t = list
        .into_iter()
        .find(|t| match (wanted.filter(|w| !w.is_empty()), tag) {
            (Some(w), _) => t.id == w || t.name.eq_ignore_ascii_case(w),
            (None, Some(tag)) => device_tag(&t.id) == tag,
            (None, None) => single,
        })
        .ok_or_else(|| format!("请用 device 指定电脑：{names}"))?;
    if t.online { Ok(t) } else { Err(format!("电脑「{}」当前离线，请先打开喵陌桌面端", t.name)) }
}

/// 旧版电脑会忽略核验参数；没有明确回显就报错，不让调用方误以为已开启。
fn verify_echo(asked: bool, reply: Value) -> Result<Value, String> {
    if !asked || reply["verify_enabled"] == true {
        return Ok(reply);
    }
    let task = reply["task_id"].as_str().unwrap_or("未知");
    Err(format!("核验没有开启：这台电脑的 Miaomo 版本较旧，任务 {task} 正按普通方式执行。请升级后重新派活，或先停止它"))
}

async fn ask(h: &Hub, c: &Connector, t: &Target, body: Value) -> Result<Value, String> {
    let frame = c.identity.seal_v2(&c.bot, &t.id, &t.key, "rpc", &body)?;
    let mut rx = h.stream.subscribe();
    let now = now_ms();
    let seq = {
        let db = h.db();
        // 连接器不消费推送消息，过时的直接标记已处理
        db.execute(
            "UPDATE hub_bot_mailbox SET state='handled',updated_at=?1 WHERE bot_id=?2 AND direction='to_bot' AND state IN ('waiting','taken') AND created_at<?3",
            params![now, c.bot, now - 300_000],
        )
        .map_err(|e| e.to_string())?;
        let waiting: i64 = db
            .query_row("SELECT count(*) FROM hub_bot_mailbox WHERE bot_id=? AND direction='to_device' AND state='waiting' AND expires_at>?", params![c.bot, now], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if waiting >= 20 {
            return Err("请求过多，请稍后再试".into());
        }
        db.execute(
            "INSERT INTO hub_bot_mailbox(bot_id,device_id,direction,msg_id,ring,e2ee_frame,state,created_at,updated_at,expires_at) VALUES(?1,?2,'to_device',?3,'',?4,'waiting',?5,?5,?6)",
            params![c.bot, t.id, frame.id, serde_json::to_vec(&frame).map_err(|e| e.to_string())?, now, now + 60_000],
        )
        .map_err(|e| e.to_string())?;
        db.last_insert_rowid()
    };
    h.stream.notify_private_bot(c.uid.clone(), seq);
    let deadline = tokio::time::Instant::now() + REPLY_WAIT;
    loop {
        let rows: Vec<(i64, Vec<u8>)> = {
            let db = h.db();
            let mut st = db
                .prepare("SELECT seq,e2ee_frame FROM hub_bot_mailbox WHERE bot_id=? AND direction='to_bot' AND device_id=? AND state='waiting' AND created_at>=? ORDER BY seq")
                .map_err(|e| e.to_string())?;
            st.query_map(params![c.bot, t.id, now], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(|e| e.to_string())?
                .filter_map(Result::ok)
                .collect()
        };
        for (seq, raw) in rows {
            let Some(v) = serde_json::from_slice::<Frame>(&raw).ok().and_then(|f| c.identity.open_v2(&f, &t.id, &t.key, 300_000).ok()) else { continue };
            if v["request"] == frame.id.as_str() {
                let _ = h.db().execute("UPDATE hub_bot_mailbox SET state='handled',updated_at=? WHERE bot_id=? AND seq=?", params![now_ms(), c.bot, seq]);
                return match v["result"]["error"].as_str() {
                    Some(e) => Err(e.to_string()),
                    None => Ok(v["result"].clone()),
                };
            }
        }
        // 广播仅用于提速；至多每秒复查一次，防止漏掉信号
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return Err("电脑没有及时回应。任务可能已创建，请先用 list_tasks 确认再重试".into());
        }
        let _ = tokio::time::timeout(left.min(std::time::Duration::from_secs(1)), rx.recv()).await;
    }
}

async fn call(h: &Hub, c: &Connector, name: &str, a: &Value) -> Result<Value, String> {
    let list = targets(h, c)?;
    if name == "list_devices" {
        return Ok(json!(list
            .iter()
            .map(|t| {
                let projects: Vec<Value> = t.catalog["projects"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| p["remote"] == true)
                    .map(|p| json!({"id": p["id"], "name": p["name"]}))
                    .collect();
                json!({"id": t.id, "name": t.name, "online": t.online, "projects": projects, "agents": t.catalog["agents"]})
            })
            .collect::<Vec<_>>()));
    }
    let task = a["task_id"].as_str();
    let text = a["text"].as_str().map(str::trim).unwrap_or_default();
    if text.chars().count() > 50_000 {
        return Err("内容过长，请控制在 5 万字以内".into());
    }
    let need = || task.filter(|t| !t.is_empty()).ok_or_else(|| "缺少 task_id".to_string());
    let body = match name {
        "start_task" => {
            let project = a["project"].as_str().filter(|p| !p.is_empty()).ok_or("缺少 project")?;
            if text.is_empty() {
                return Err("缺少 text".into());
            }
            let mut b = json!({"action": "owner/start", "project": project, "text": text, "read_only": a["read_only"] == true, "idempotency_key": new_id()});
            if let Some(title) = a["title"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                b["title"] = json!(title);
            }
            if let Some(agent) = a["agent"].as_str().filter(|s| !s.is_empty()) {
                b["agent"] = json!(agent);
            }
            if a["verify"] == true {
                b["verify"] = json!(true);
            }
            b
        }
        "list_tasks" => json!({"action": "owner/tasks"}),
        "watch_task" => json!({"action": "owner/watch", "task_id": need()?, "after": a["after"].as_i64().unwrap_or(0)}),
        "task_diff" => json!({"action": "owner/diff", "task_id": need()?}),
        "stop_task" => json!({"action": "owner/stop", "task_id": need()?}),
        "reply_task" if !text.is_empty() => json!({"action": "owner/answer", "task_id": need()?, "text": text}),
        "reply_task" => return Err("缺少 text".into()),
        _ => return Err("未知工具".into()),
    };
    let target = pick(list, a["device"].as_str(), task)?;
    let verify = body["verify"] == true;
    let reply = ask(h, c, &target, body).await?;
    verify_echo(verify, reply)
}

pub async fn not_allowed() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

pub async fn endpoint(State(h): State<Hub>, headers: HeaderMap, Json(v): Json<Value>) -> Response {
    let Some(c) = connector(&h, &headers) else {
        let value = format!("Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource\"", base(&headers));
        return (StatusCode::UNAUTHORIZED, [("www-authenticate", value)], Json(json!({"error": "invalid_token"}))).into_response();
    };
    let id = v["id"].clone();
    let fail = |code: i64, msg: &str| Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})).into_response();
    let Some(method) = v["method"].as_str().filter(|_| v["jsonrpc"] == "2.0") else {
        return fail(-32600, "Invalid Request");
    };
    if id.is_null() {
        return StatusCode::ACCEPTED.into_response();
    }
    let result = match method {
        "initialize" => {
            let asked = v["params"]["protocolVersion"].as_str().unwrap_or_default();
            json!({
                "protocolVersion": if VERSIONS.contains(&asked) { asked } else { VERSIONS[0] },
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "miaomo", "title": "喵陌", "version": build_version()},
                "instructions": "先用 list_devices 查看电脑、项目和 Agent，再用 start_task 派活并用 watch_task 跟进。出现待审批时，请提醒主人在电脑或手机上处理。",
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            let name = v["params"]["name"].as_str().unwrap_or_default();
            match call(&h, &c, name, &v["params"]["arguments"]).await {
                Ok(out) => json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(&out).unwrap_or_default()}], "isError": false}),
                Err(e) => json!({"content": [{"type": "text", "text": e}], "isError": true}),
            }
        }
        _ => return fail(-32601, "Method not found"),
    };
    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

#[test]
fn verify_must_be_echoed_by_the_computer() {
    assert!(verify_echo(false, json!({"task_id": "t"})).is_ok());
    assert!(verify_echo(true, json!({"task_id": "t", "verify_enabled": true})).is_ok());
    assert!(verify_echo(true, json!({"task_id": "t"})).unwrap_err().contains("核验没有开启"));
}
