//! Direct requests and opaque Hub requests share the same local authorization boundary.
mod owner;
pub mod wake;
pub use owner::is_hosted;
use crate::{Engine, EngineEvent};
use axum::response::{IntoResponse, Response, Sse, sse::Event};
use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use devpulse_core::{
    Store,
    bot::{Frame, Identity, device_tag, format_task_handle, normalize_device_slug, parse_task_handle},
    ids::now_ms,
    store::bots::clean,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::sync::Notify;
use zeroize::Zeroizing;
type Error = Box<dyn std::error::Error + Send + Sync>;
type Result<T> = std::result::Result<T, Error>;

pub static INBOX_NOTIFY: Notify = Notify::const_new();
pub fn notify_inbox() {
    INBOX_NOTIFY.notify_waiters();
}
fn db(e: &Engine) -> MutexGuard<'_, Store> {
    e.store().lock().unwrap_or_else(|p| p.into_inner())
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    Ok(v[k].as_str().ok_or("missing field")?)
}
pub const BOT_KEYRING_SERVICE: &str = "dev.miaomo.bot.v1";
pub const LEGACY_BOT_KEYRING_SERVICE: &str = "dev.devpulse.bot.v1";

#[cfg(not(test))]
pub fn entry(id: &str) -> std::result::Result<keyring::Entry, String> {
    keyring::Entry::new(BOT_KEYRING_SERVICE, id).map_err(|_| "系统凭据库不可用".into())
}
#[cfg(not(test))]
pub fn legacy_entry(id: &str) -> std::result::Result<keyring::Entry, String> {
    keyring::Entry::new(LEGACY_BOT_KEYRING_SERVICE, id).map_err(|_| "系统凭据库不可用".into())
}
#[cfg(test)]
fn entry(id: &str) -> std::result::Result<Arc<keyring::Entry>, String> {
    static KEYS: std::sync::LazyLock<Mutex<HashMap<String, Arc<keyring::Entry>>>> =
        std::sync::LazyLock::new(Default::default);
    Ok(KEYS
        .lock()
        .unwrap()
        .entry(id.into())
        .or_insert_with(|| {
            Arc::new(keyring::Entry::new_with_credential(Box::new(
                keyring::mock::MockCredential::default(),
            )))
        })
        .clone())
}
#[cfg(test)]
fn legacy_entry(id: &str) -> std::result::Result<Arc<keyring::Entry>, String> {
    entry(&format!("legacy:{id}"))
}
#[cfg(not(test))]
static SECRETS_DIR: std::sync::LazyLock<Mutex<Option<PathBuf>>> =
    std::sync::LazyLock::new(Default::default);

/// 注册桌面端 Bot 本地 `0600` 凭据目录（默认位于 `<data_dir>/bot-secrets`），对标 Hermesh 避免仅依赖系统钥匙串。
pub fn register_secrets_dir(dir: PathBuf) {
    #[cfg(not(test))]
    {
        *SECRETS_DIR.lock().unwrap_or_else(|p| p.into_inner()) = Some(dir);
    }
    #[cfg(test)]
    let _ = dir;
}

#[cfg(not(test))]
fn secret_file_path(id: &str) -> Option<PathBuf> {
    let safe: String = id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') { c } else { '_' })
        .collect();
    if safe.is_empty() {
        return None;
    }
    let dir = SECRETS_DIR
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .or_else(|| {
            std::env::var("HOME")
                .or_else(|_| std::env::var("USERPROFILE"))
                .ok()
                .map(|h| PathBuf::from(h).join(".miaomo-bot").join("desktop-secrets"))
        })?;
    Some(dir.join(format!("{safe}.key")))
}

fn write_file_0600(path: &std::path::Path, content: &str) -> std::result::Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("创建凭据目录失败：{err}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    devpulse_core::private_file::write(path, content.as_bytes())
        .map_err(|err| format!("写入 0600 凭据文件失败：{err}"))
}

fn read_file_0600(path: &std::path::Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path)
            && (meta.permissions().mode() & 0o077) != 0
        {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
    }
    // 旧版本在 Windows 上写出的文件会继承父目录权限，读取时顺带收紧
    #[cfg(windows)]
    let _ = devpulse_core::private_file::restrict(path);
    std::fs::read_to_string(path).ok()
}

pub(crate) fn save_secret_0600(id: &str, value: &str) -> std::result::Result<(), String> {
    #[cfg(not(test))]
    {
        if let Some(path) = secret_file_path(id) {
            return write_file_0600(&path, value);
        }
    }
    entry(id)?
        .set_password(value)
        .map_err(|_| "无法保存 Bot 凭据".into())
}

pub(crate) fn read_secret_compat(id: &str) -> Result<String> {
    #[cfg(not(test))]
    {
        if let Some(path) = secret_file_path(id)
            && let Some(raw) = read_file_0600(&path)
        {
            return Ok(raw);
        }
    }
    let from_keyring = match entry(id)?.get_password() {
        Ok(v) => v,
        Err(keyring::Error::NoEntry) => legacy_entry(id)?.get_password()?,
        Err(e) => return Err(e.into()),
    };
    // 已有钥匙串凭据自动迁入 0600 文件，避免后续 SSH / 无头 / macOS ad-hoc 更新读不到钥匙串
    #[cfg(not(test))]
    if let Some(path) = secret_file_path(id) {
        let _ = write_file_0600(&path, &from_keyring);
    }
    Ok(from_keyring)
}

pub fn delete_secret_compat(id: &str) {
    #[cfg(not(test))]
    if let Some(path) = secret_file_path(id) {
        let _ = std::fs::remove_file(path);
    }
    if let Ok(e) = entry(id) {
        let _ = e.delete_credential();
    }
    if let Ok(e) = legacy_entry(id) {
        let _ = e.delete_credential();
    }
}

/// 本机私有密钥（0600 文件）。
pub fn read_secret(id: &str) -> std::result::Result<String, String> {
    read_secret_compat(id).map_err(|_| "未找到本机密钥".into())
}
pub fn save_secret(id: &str, value: &str) -> std::result::Result<(), String> {
    save_secret_0600(id, value)
}
pub fn save(id: &str, key: &Identity) -> std::result::Result<(), String> {
    let serialized = Zeroizing::new(serde_json::to_string(key).unwrap());
    save_secret_0600(id, &serialized)
}

fn device_identity_file(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("bot-device-identity.key")
}

/// 读取或生成本机唯一的 `DeviceIdentity`（默认落盘 `0600` 文件对标 Hermesh；若旧凭据存于系统钥匙串则自动迁移到 `0600` 文件）。
pub fn device_identity(e: &Engine) -> std::result::Result<Identity, String> {
    register_secrets_dir(e.data_dir().join("bot-secrets"));
    let path = device_identity_file(&e.data_dir());
    if let Some(raw) = read_file_0600(&path)
        && let Ok(id) = serde_json::from_str::<Identity>(&Zeroizing::new(raw))
    {
        return Ok(id);
    }
    let device_id = db(e).device_id().to_string();
    let slot = format!("device-{device_id}");
    if let Ok(raw) = read_secret_compat(&slot)
        && let Ok(id) = serde_json::from_str::<Identity>(&Zeroizing::new(raw.clone()))
    {
        // 自动将已有钥匙串中的设备身份迁入 0600 文件
        let _ = write_file_0600(&path, &raw);
        return Ok(id);
    }
    let generated = Identity::generate()?;
    let serialized = Zeroizing::new(serde_json::to_string(&generated).map_err(|e| e.to_string())?);
    write_file_0600(&path, &serialized)?;
    Ok(generated)
}
fn load(id: &str) -> Result<Identity> {
    Ok(serde_json::from_str(&Zeroizing::new(read_secret_compat(id)?))?)
}
fn load_for_engine(e: &Engine, bot_id: &str) -> Result<Identity> {
    if let Ok(id) = load(bot_id) {
        return Ok(id);
    }
    device_identity(e).map_err(Into::into)
}
/// 为指定私人 Bot 构造端到端加密的本机设备能力目录卡（`sealed_catalog`），供 Hub 离线展示全网 `<device>/<project>`。
pub fn build_sealed_catalog(e: &Arc<Engine>, bot_id: &str) -> Result<Frame> {
    let binding = db(e)
        .bots()?
        .into_iter()
        .find(|b| b["id"] == bot_id)
        .ok_or("unknown bot")?;
    let peer = field(&binding, "peer")?;
    let device_id = db(e).device_id().to_string();
    let device_slug = db(e).device_slug();
    let all_projects = binding["all_projects"].as_i64().unwrap_or(0) == 1;
    let remote_default = binding["remote_default"].as_i64().unwrap_or(0) == 1;
    let allowed_agents: Option<Vec<String>> = binding["allowed_agents"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect());
    let projects: Vec<Value> = db(e)
        .list_projects()?
        .into_iter()
        .filter_map(|p| {
            let entry = binding["projects"]
                .as_array()
                .and_then(|ps| ps.iter().find(|a| a["id"] == p.project.id));
            if !all_projects && entry.is_none() {
                return None;
            }
            let can_remote = if let Some(ent) = entry {
                ent["remote"] == 1
            } else {
                remote_default
            };
            let proj_slug = normalize_device_slug(&p.project.name);
            Some(json!({
                "id": p.project.id,
                "name": p.project.name,
                "slug": proj_slug,
                "address": format!("{device_slug}/{proj_slug}"),
                "repo_key": p.project.remote_url.as_deref().map(devpulse_core::remote::sanitize_remote).filter(|s| !s.is_empty()),
                "has_local_path": p.local_path.is_some(),
                "remote": can_remote && p.local_path.is_some(),
            }))
        })
        .collect();
    let agents: Vec<String> = e
        .agents_list()
        .into_iter()
        .filter(|a| {
            a.enabled
                && a.builtin
                && allowed_agents
                    .as_ref()
                    .is_none_or(|allow| allow.iter().any(|x| x == &a.id))
        })
        .map(|a| a.id)
        .collect();
    let catalog = json!({
        "device_id": device_id,
        "device_slug": device_slug,
        "device_tag": device_tag(&device_id),
        "os": std::env::consts::OS,
        "grant_version": binding["grant_version"].as_i64().unwrap_or(1),
        "max_runtime_mode": binding["max_runtime_mode"].as_str().unwrap_or("auto"),
        "projects": projects,
        "agents": agents,
    });
    let key = device_identity(e)?;
    Ok(key.seal_v2(bot_id, &device_id, peer, "catalog", &catalog)?)
}
/// 处理来自 Hub v2 `to_device` 邮局的入站 E2EE 帧（使用本机固定 `DeviceIdentity` 解密验签）。
pub async fn process_mailbox_frame(e: &Arc<Engine>, f: &Frame) -> Result<Option<Frame>> {
    let id = &f.bot;
    let device_id = db(e).device_id().to_string();
    let key = device_identity(e)?;
    let pair = f.op == "pair/claim";
    let binding = db(e)
        .bots()?
        .into_iter()
        .find(|b| b["id"] == *id)
        .ok_or("unknown")?;
    let peer = if pair {
        &f.sender
    } else {
        field(&binding, "peer")?
    };
    let req = if f.is_v2() {
        key.open_v2(f, &device_id, peer, 86_400_000)?
    } else {
        key.open(f, peer, 86_400_000)?
    };
    if pair {
        let token = field(&req, "token")?;
        let token_hash = field(&req, "token_hash")?;
        let code = db(e).bot_claim(id, token, peer, token_hash, &req["profile"])?;
        let wake_staged = req
            .get("wake")
            .filter(|w| w.is_object())
            .and_then(|w| wake::stage_pending(id, w).ok().flatten())
            .is_some();
        let reply = key.seal_v2(
            id,
            &device_id,
            peer,
            "reply",
            &json!({"request": f.id, "result": {"sas": code, "wake_staged": wake_staged}}),
        )?;
        return Ok(Some(reply));
    }
    let _ = db(e).bot_touch_seen(id, now_ms());
    let receipt = format!("{id}:{}", f.id);
    let cached = db(e).bot_receipt(&receipt, f.sent + 86_400_000)?;
    let result = if db(e).bot_grant_expired(id)? {
        json!({"error": "该 Bot 在这台设备上的授权已到期，请主人在「设置 → Bot」续期"})
    } else if let Some(prev) = cached {
        prev
    } else {
        let out = match execute(e, &binding, f, &req).await {
            Ok(v) => v,
            Err(err) => json!({"error": clean(&err.to_string())}),
        };
        let _ = db(e).bot_reply(&receipt, &out);
        out
    };
    let reply = key.seal_v2(
        id,
        &device_id,
        peer,
        "reply",
        &json!({"request": f.id, "result": result}),
    )?;
    Ok(Some(reply))
}
#[derive(Clone)]
struct Gateway {
    host: String,
    engine: Arc<Engine>,
    fails: Arc<Mutex<HashMap<IpAddr, (u8, i64)>>>,
}
pub async fn listen(
    e: Arc<Engine>,
    addr: SocketAddr,
) -> std::result::Result<tokio::task::JoinHandle<()>, String> {
    let l = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| e.to_string())?;
    serve(e, l)
}
fn serve(
    e: Arc<Engine>,
    l: tokio::net::TcpListener,
) -> std::result::Result<tokio::task::JoinHandle<()>, String> {
    let addr = l.local_addr().map_err(|e| e.to_string())?;
    let app = Router::new()
        .route("/api/bot/v1/{*op}", post(handle))
        .route("/api/bot/v2/{*op}", post(handle))
        .route(
            "/wake/{ticket}",
            get(wake::page_handler).post(wake::submit_handler),
        )
        .with_state(Gateway {
            host: addr.ip().to_string(),
            engine: e,
            fails: Default::default(),
        });
    Ok(tokio::spawn(async move {
        let _ = axum::serve(l, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    }))
}
fn json_status_error(status: StatusCode, msg: &str) -> Response {
    (status, Json(json!({"error": msg}))).into_response()
}
async fn handle(
    State(g): State<Gateway>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(op): Path<String>,
    h: HeaderMap,
    Json(frame): Json<Frame>,
) -> Response {
    let ip = addr.ip();
    if g.fails
        .lock()
        .unwrap()
        .get(&ip)
        .is_some_and(|(n, until)| *n >= 5 && *until > now_ms())
    {
        return json_status_error(
            StatusCode::TOO_MANY_REQUESTS,
            "鉴权失败次数过多，已触发临时限流，请稍后再试",
        );
    }
    let token = h
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    let proto_ok = devpulse_core::protocol::matches_current_header(
        h.get(devpulse_core::protocol::HEADER_MIAOMO).and_then(|v| v.to_str().ok()),
        h.get(devpulse_core::protocol::HEADER).and_then(|v| v.to_str().ok()),
    );
    if op != frame.op || !proto_ok {
        return json_status_error(StatusCode::BAD_REQUEST, "请求协议版本或操作名无效");
    }
    if !db(&g.engine)
        .bots()
        .unwrap_or_default()
        .iter()
        .any(|b| b["id"] == frame.bot && b["endpoint"] == g.host && b["space"].is_null())
    {
        return json_status_error(
            StatusCode::FORBIDDEN,
            "Bot 鉴权失效或未授权，请核对配对凭据与授权状态",
        );
    }
    let r = process(&g.engine, &frame, Some(token)).await;
    let mut fails = g.fails.lock().unwrap();
    fails.retain(|_, (_, t)| *t > now_ms());
    match r {
        Ok(v) => {
            fails.remove(&ip);
            if matches!(op.as_str(), "commands/stream" | "owner/events/stream") {
                return stream(g.engine.clone(), frame, v).unwrap_or_else(|_| {
                    json_status_error(
                        StatusCode::FORBIDDEN,
                        "Bot 鉴权失效或未授权，请核对配对凭据与授权状态",
                    )
                });
            }
            Json(v).into_response()
        }
        Err(err) if err.to_string().starts_with("LoopDetected") => json_status_error(
            StatusCode::TOO_MANY_REQUESTS,
            "检测到循环派发或重复请求，已触发限流保护",
        ),
        Err(_) => {
            let n = fails.entry(ip).or_insert((0, now_ms() + 60000));
            n.0 = n.0.saturating_add(1);
            json_status_error(
                StatusCode::FORBIDDEN,
                "Bot 鉴权失效或未授权，请核对配对凭据与授权状态",
            )
        }
    }
}
fn stream(e: Arc<Engine>, frame: Frame, first: Frame) -> Result<Response> {
    let key = load_for_engine(&e, &frame.bot)?;
    let req = key.open(&frame, &frame.sender, 300000)?;
    let events = futures_util::stream::unfold(
        (Some(first), e, frame, key, req),
        |(first, e, f, key, mut req)| async move {
            let next = if let Some(first) = first {
                first
            } else {
                if f.sent.abs_diff(now_ms()) > 300000 {
                    return None;
                }
                if f.op == "commands/stream" {
                    let _ = tokio::time::timeout(Duration::from_secs(15), INBOX_NOTIFY.notified()).await;
                } else {
                    tokio::time::sleep(Duration::from_millis(1000)).await;
                }
                let binding = db(&e)
                    .bots()
                    .ok()?
                    .into_iter()
                    .find(|b| b["id"] == f.bot && b["enabled"] == 1 && b["peer"] == f.sender)?;
                if db(&e).bot_auth(&f.bot, req["token"].as_str()?).ok()? != f.sender {
                    return None;
                }
                req["wait"] = json!(15000);
                let result = execute(&e, &binding, &f, &req).await.ok()?;
                key.seal(
                    &f.bot,
                    &f.sender,
                    "reply",
                    &json!({"request":f.id,"result":result}),
                )
                .ok()?
            };
            let event = Event::default().event("sealed").json_data(next).ok()?;
            Some((
                Ok::<_, std::convert::Infallible>(event),
                (None, e, f, key, req),
            ))
        },
    );
    Ok(Sse::new(events)
        .keep_alive(Default::default())
        .into_response())
}
pub async fn process(e: &Arc<Engine>, f: &Frame, bearer: Option<&str>) -> Result<Frame> {
    let id = &f.bot;
    let pair = f.op == "pair/claim";
    let binding = db(e)
        .bots()?
        .into_iter()
        .find(|b| b["id"] == *id && b["space"].is_null() == bearer.is_some())
        .ok_or("unknown")?;
    let peer = if pair {
        &f.sender
    } else {
        field(&binding, "peer")?
    };
    let age = if bearer.is_some() { 300000 } else { 86400000 };
    f.verify(peer, age)?;
    let key = load_for_engine(e, id)?;
    let req = key.open(f, peer, age)?;
    let token = field(&req, "token")?;
    if bearer.is_some_and(|b| b != token) {
        return Err("auth".into());
    }
    let result = if pair {
        if binding["peer"] == *peer && bearer.is_none() {
            let wake_staged = req
                .get("wake")
                .filter(|w| w.is_object())
                .and_then(|w| wake::stage_pending(id, w).ok().flatten())
                .is_some();
            return Ok(key.seal(id,peer,"reply",&json!({"request":f.id,"result":{"sas":devpulse_core::bot::sas(&key.public(),peer),"wake_staged":wake_staged}}))?);
        }
        let code = db(e).bot_claim(id, token, peer, field(&req, "token_hash")?, &req["profile"])?;
        let wake_staged = req
            .get("wake")
            .filter(|w| w.is_object())
            .and_then(|w| wake::stage_pending(id, w).ok().flatten())
            .is_some();
        json!({"sas":code,"wake_staged":wake_staged})
    } else {
        if db(e).bot_auth(id, token)? != peer {
            return Err("auth".into());
        }
        let _ = db(e).bot_touch_seen(id, now_ms());
        let receipt = format!("{id}:{}", f.id);
        // Streaming text is transient. Keep its replay window off disk too.
        let transient = f.op == "events"
            && req["events"]
                .as_array()
                .is_some_and(|xs| !xs.is_empty() && xs.iter().all(|x| x["kind"] == "delta"));
        let cached = if transient {
            static SEEN: std::sync::LazyLock<Mutex<HashMap<String, i64>>> =
                std::sync::LazyLock::new(Default::default);
            let mut seen = SEEN.lock().unwrap();
            if seen.len() >= 8192 {
                seen.retain(|_, until| *until >= now_ms());
            }
            if seen.len() >= 8192 || seen.insert(receipt.clone(), f.sent + age as i64).is_some() {
                return Err("duplicate or too many deltas".into());
            }
            None
        } else {
            db(e).bot_receipt(&receipt, f.sent + age as i64)?
        };
        if let Some(result) = cached {
            result
        } else {
            let result = match execute(e, &binding, f, &req).await {
                Ok(v) => v,
                Err(err) => {
                    let msg = err.to_string();
                    if bearer.is_some() && msg.starts_with("LoopDetected") {
                        return Err(err);
                    }
                    // 认证与验签已通过：业务错误随加密 reply 返回明确原因，不再误报 HTTP 403 或累加爆破失败计数
                    json!({"error": msg})
                }
            };
            if bearer.is_none() {
                db(e).bot_reply(&receipt, &result)?;
            }
            result
        }
    };
    Ok(key.seal(id, peer, "reply", &json!({"request":f.id,"result":result}))?)
}
fn queue_delta(e: &Arc<Engine>, bot: &str, id: &str, text: &str) -> Result<()> {
    let task_id = db(e).bot_live(bot, id)?;
    static BUFFER: std::sync::LazyLock<Mutex<HashMap<String, String>>> =
        std::sync::LazyLock::new(Default::default);
    let mut buffer = BUFFER.lock().unwrap();
    if let Some(value) = buffer.get_mut(id) {
        if value.len() + text.len() > 512_000 {
            return Err("delta too large".into());
        }
        value.push_str(text);
        return Ok(());
    }
    buffer.insert(id.into(), text.into());
    let (e, bot, turn_id) = (e.clone(), bot.to_owned(), id.to_owned());
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        let text = BUFFER.lock().unwrap().remove(&turn_id).unwrap_or_default();
        if db(&e).bot_live(&bot, &turn_id).is_ok() {
            e.emit_public(EngineEvent::Delta {
                task_id,
                turn_id,
                item_id: "bot".into(),
                kind: "agent".into(),
                delta: clean(&text),
            });
        }
    });
    Ok(())
}
async fn execute(e: &Arc<Engine>, binding: &Value, f: &Frame, v: &Value) -> Result<Value> {
    let bot = &f.bot;
    match if f.op == "rpc" {
        field(v, "action")?
    } else {
        f.op.as_str()
    } {
        "room/list" | "room/pull" => Ok(db(e).rooms(Some(bot))?),
        "room/send" | "room/pass" => {
            let result=db(e).change_room(Some(bot),"reply",v)?;
            notify_inbox();
            Ok(result)
        }
        "commands/pull" | "commands/stream" => {
            let until = now_ms() + v["wait"].as_i64().unwrap_or(0).clamp(0, 25000);
            let limit = v["limit"].as_i64().unwrap_or(20);
            let peek = v["peek"].as_bool().unwrap_or(false);
            let take = v["take"].as_bool().unwrap_or(false);
            let lease_ms = v["lease_ms"].as_i64().unwrap_or(60_000);
            loop {
                let notified = INBOX_NOTIFY.notified();
                let list = db(e).bot_pull_ex(
                    bot,
                    v["as"].as_str(),
                    v["after"].as_i64().unwrap_or(0),
                    limit,
                    peek,
                    take,
                    lease_ms,
                )?;
                let remain = until - now_ms();
                if !list.is_empty() || remain <= 0 || !binding["space"].is_null() {
                    return Ok(json!(list));
                }
                let _ = tokio::time::timeout(Duration::from_millis(remain.min(500) as u64), notified).await;
            }
        }
        "commands/ack" | "commands/claim" => {
            let seqs: Vec<i64> = if let Some(arr) = v["seqs"].as_array() {
                arr.iter().filter_map(|x| x.as_i64()).collect()
            } else if let Some(seq) = v["seq"].as_i64() {
                vec![seq]
            } else {
                return Err("seq".into());
            };
            let final_state = v["state"].as_str().unwrap_or("handled");
            let note = v["note"].as_str();
            let turns = db(e).bot_ack_ex(bot, &seqs, final_state, note)?;
            for id in &turns {
                if db(e).bot_seq(bot, id).is_ok() {
                    e.emit_bot_turn(id);
                }
            }
            let first = turns.first().cloned().unwrap_or_default();
            Ok(json!({"turn_id": first, "turns": turns, "acked": seqs.len(), "state": final_state}))
        }
        "commands/nack" => {
            let seqs: Vec<i64> = if let Some(arr) = v["seqs"].as_array() {
                arr.iter().filter_map(|x| x.as_i64()).collect()
            } else if let Some(seq) = v["seq"].as_i64() {
                vec![seq]
            } else {
                return Err("seq".into());
            };
            let released = db(e).bot_nack(bot, &seqs)?;
            notify_inbox();
            Ok(json!({"released": released}))
        }
        "commands/status" => {
            let seqs: Vec<i64> = v["seqs"]
                .as_array()
                .ok_or("seqs")?
                .iter()
                .filter_map(|x| x.as_i64())
                .collect();
            let items = db(e).bot_inbox_status(bot, &seqs)?;
            Ok(json!({"items": items}))
        }
        "events" => {
            let events = v["events"].as_array().ok_or("events")?;
            if events.len() > 100 {
                return Err("batch".into());
            }
            for ev in events {
                let id = field(ev, "turn")?;
                let kind = field(ev, "kind")?;
                if kind == "delta" {
                    queue_delta(e, bot, id, field(&ev["payload"], "text")?)?;
                    continue;
                }
                let req_seq = ev["seq"].as_i64().filter(|&n| n > 0);
                let event_id = ev["event_id"].as_str();
                if let Some(seq) = req_seq
                    && seq <= db(e).bot_seq(bot, id)?
                {
                    continue;
                }
                let (task_id, _assigned) = db(e).bot_event_ex(
                    bot,
                    id,
                    req_seq,
                    event_id,
                    kind,
                    &ev["payload"],
                )?;
                if kind != "heartbeat" {
                    e.emit_bot_turn(id);
                }
                if matches!(kind, "question" | "completed" | "failed") {
                    e.emit_public(EngineEvent::Notify {
                        task_id,
                        title: field(&binding["profile"], "name")?.into(),
                        body: if kind == "question" {
                            "等待回答"
                        } else {
                            "回合已结束"
                        }
                        .into(),
                        level: "info".into(),
                        engine: Some(format!("bot:{bot}")),
                        additions: None,
                        deletions: None,
                    });
                }
            }
            Ok(json!({"acked":events.len()}))
        }
        "rotate" => {
            db(e).bot_rotate(bot, field(v, "next_hash")?)?;
            Ok(json!({"ok":true}))
        }
        "wake/configure" => wake::configure(e, bot, v).await,
        op if op.starts_with("owner/") => owner::execute(e, binding, f, v).await,
        _ => Err("unknown".into()),
    }
}

/// 供其他模块的测试走真实的 Bot 操作入口。
#[cfg(test)]
pub(crate) async fn owner_call(e: &Arc<Engine>, binding: &Value, f: &Frame, v: &Value) -> Result<Value> {
    owner::execute(e, binding, f, v).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_core::{bot::hash, ids::new_id, model::NewTask};
    #[tokio::test]
    async fn signed_gateway_flow() {
        tokio::time::timeout(Duration::from_secs(30), signed_gateway_flow_inner())
            .await
            .expect("signed_gateway_flow timed out");
    }

    async fn signed_gateway_flow_inner() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open_in_memory().unwrap();
        let project = s.add_project("p", "/tmp/p", None).unwrap().project.id;
        let other = s.add_project("q", "/tmp/q", None).unwrap().project.id;
        let id = new_id();
        let owner = Identity::generate().unwrap();
        let peer = Identity::generate().unwrap();
        save(&id, &owner).unwrap();
        s.bot_invite(
            &id,
            "127.0.0.1",
            None,
            &owner.public(),
            "ticket",
            std::slice::from_ref(&project),
            true,
        )
        .unwrap();
        let e = Engine::new(
            Arc::new(Mutex::new(s)),
            dir.path().to_owned(),
            Arc::new(|_| {}),
        );
        let build = |op: &str, v: Value| peer.seal(&id, &owner.public(), op, &v).unwrap();
        let call = async |op: &str, mut v: Value| {
            v["token"] = json!("token");
            let f = build(op, v);
            let reply = process(&e, &f, Some("token")).await?;
            let data = peer.open(&reply, &owner.public(), 300000)?;
            Result::<Value>::Ok(data["result"].clone())
        };
        let pair = build(
            "pair/claim",
            json!({"profile":{"name":"Muse"},"token_hash":hash("token"),"token":"ticket"}),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/bot/v1", listener.local_addr().unwrap());
        let server = serve(e.clone(), listener).unwrap();
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let request = |f: &Frame, token: &str| {
            http.post(format!("{url}/{}", f.op))
                .bearer_auth(token)
                .header(devpulse_core::protocol::HEADER_MIAOMO, "1")
                .header(devpulse_core::protocol::HEADER, "1")
                .json(f)
        };
        // 验证纯新协议头 X-Miaomo-Protocol 与异常协议版本校验
        assert_eq!(
            http.post(format!("{url}/{}", pair.op))
                .bearer_auth("ticket")
                .header(devpulse_core::protocol::HEADER_MIAOMO, "99")
                .json(&pair)
                .send()
                .await
                .unwrap()
                .status(),
            reqwest::StatusCode::BAD_REQUEST
        );
        let reply: Frame = request(&pair, "ticket")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let confirm = peer.open(&reply, &owner.public(), 300000).unwrap();
        assert!(call("owner/devices", json!({})).await.is_err());
        db(&e)
            .bot_confirm(&id, confirm["result"]["sas"].as_str().unwrap())
            .unwrap();
        let devices = call("owner/devices", json!({})).await.unwrap();
        assert_eq!(devices["projects"].as_array().unwrap().len(), 1);
        let new = |pid: &str| {
            serde_json::from_value::<NewTask>(
                json!({"engine":format!("bot:{id}"),"project_id":pid}),
            )
            .unwrap()
        };
        assert!(
            e.create_task(new(&other), "blocked".to_string())
                .await
                .is_err()
        );
        let t = e
            .create_task(new(&project), "help".to_owned())
            .await
            .unwrap();
        assert_eq!(t.turns[0].started_at, None);
        let list = call("commands/pull", json!({})).await.unwrap();
        let turn = &t.turns[0].id;
        assert_eq!(list[0]["turn_id"], *turn);
        let stream = build("commands/stream", json!({"token":"token"}));
        let mut res = request(&stream, "token")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(res.headers()["content-type"], "text/event-stream");
        let mut buf = Vec::new();
        while !buf.ends_with(b"\n\n") {
            buf.extend_from_slice(&res.chunk().await.unwrap().unwrap());
        }
        let line = std::str::from_utf8(&buf)
            .unwrap()
            .lines()
            .find_map(|s| s.strip_prefix("data:"))
            .unwrap();
        let signed: Frame = serde_json::from_str(line).unwrap();
        assert_eq!(
            peer.open(&signed, &owner.public(), 300000).unwrap()["result"],
            list
        );
        drop(res);
        for i in 0..6 {
            let status = request(&stream, "wrong").send().await.unwrap().status();
            assert_eq!(
                status,
                if i < 5 {
                    StatusCode::FORBIDDEN
                } else {
                    StatusCode::TOO_MANY_REQUESTS
                }
            );
        }
        server.abort();
        call("commands/ack", json!({"seq":list[0]["cmd_seq"]}))
            .await
            .unwrap();
        // 幂等 ACK：重复确认同一终态恒返回成功，不报错
        call("commands/ack", json!({"seq":list[0]["cmd_seq"]}))
            .await
            .unwrap();
        let delta = build(
            "events",
            json!({"token":"token","events":[{"turn":turn,"kind":"delta","payload":{"text":"live"}}]}),
        );
        process(&e, &delta, Some("token")).await.unwrap();
        assert!(process(&e, &delta, Some("token")).await.is_err());
        assert!(
            db(&e)
                .task_detail(&t.task.id)
                .unwrap()
                .items
                .iter()
                .all(|x| x.payload["text"] != "live")
        );
        e.dispatch(&t.task.id, "steer".to_string().into())
            .await
            .unwrap();
        assert_eq!(
            call("commands/pull", json!({})).await.unwrap()[0]["kind"],
            "turn.steer"
        );
        let ev = json!({"events":[{"turn":turn,"kind":"completed","seq":1,"payload":{"text":"result","usage":{"input":3,"output":5}}}]});
        for _ in 0..2 {
            call("events", ev.clone()).await.unwrap();
        }
        let d = db(&e).task_detail(&t.task.id).unwrap();
        assert_eq!(d.usage[0].total, 8);
        assert_eq!(
            d.items
                .iter()
                .filter(|i| i.payload["text"] == "result")
                .count(),
            1
        );
        db(&e).set_task_archived(&t.task.id, true).unwrap();
        assert_eq!(
            call("commands/pull", json!({})).await.unwrap()[0]["kind"],
            "task.archive"
        );
    }

    #[test]
    fn device_identity_defaults_to_0600_file_and_migrates_from_keyring() {
        let dir = tempfile::tempdir().unwrap();
        let e = Engine::new(
            Arc::new(Mutex::new(Store::open_in_memory().unwrap())),
            dir.path().to_owned(),
            Arc::new(|_| {}),
        );
        let id1 = device_identity(&e).unwrap();
        let file = device_identity_file(dir.path());
        assert!(file.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let id2 = device_identity(&e).unwrap();
        assert_eq!(id1.public(), id2.public());

        let dir2 = tempfile::tempdir().unwrap();
        let s2 = Store::open_in_memory().unwrap();
        let dev_id = s2.device_id().to_string();
        let legacy_key = Identity::generate().unwrap();
        entry(&format!("device-{dev_id}"))
            .unwrap()
            .set_password(&serde_json::to_string(&legacy_key).unwrap())
            .unwrap();
        let e2 = Engine::new(Arc::new(Mutex::new(s2)), dir2.path().to_owned(), Arc::new(|_| {}));
        let migrated = device_identity(&e2).unwrap();
        assert_eq!(migrated.public(), legacy_key.public());
        let file2 = device_identity_file(dir2.path());
        assert!(file2.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file2).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
