//! 设备互管与手机签批的内存中转：只转发密文与签名，不落库，重启即清空。
use super::*;
use axum::response::Html;
use devpulse_core::bot::Frame;
use devpulse_core::phone;
use std::collections::{HashMap, VecDeque};

const RPC_TTL: i64 = 10 * 60_000;
const PAIR_TTL: i64 = 10 * 60_000;
const SLOT_TTL: i64 = 5 * 60_000;
const CLOCK_SKEW: u64 = 120_000;
const ONLINE: i64 = 90_000;
const MAX_QUEUE: usize = 100;
const MAX_SLOTS: usize = 2000;

#[derive(Default)]
struct Inner {
    boxes: HashMap<(String, String), VecDeque<(i64, Value)>>,
    pairs: HashMap<String, Pair>,
    phones: HashMap<String, Slot>,
}

struct Pair {
    uid: String,
    device: String,
    expires: i64,
    claimed: bool,
}

struct Slot {
    uid: String,
    device: String,
    sign_key: String,
    sealed: String,
    expires: i64,
}

#[derive(Default)]
pub struct Relay {
    inner: Mutex<Inner>,
    notify: tokio::sync::Notify,
}

impl Relay {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let now = now_ms();
        g.pairs.retain(|_, p| p.expires > now);
        g.phones.retain(|_, s| s.expires > now);
        g.boxes.retain(|_, q| {
            q.retain(|(until, _)| *until > now);
            !q.is_empty()
        });
        g
    }

    fn push(&self, uid: &str, device: &str, item: Value) -> Result<(), ApiError> {
        let mut g = self.lock();
        let q = g.boxes.entry((uid.into(), device.into())).or_default();
        if q.len() >= MAX_QUEUE {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "这台电脑的待处理请求过多，请稍后再试".into()));
        }
        q.push_back((now_ms() + RPC_TTL, item));
        drop(g);
        self.notify.notify_waiters();
        Ok(())
    }

    fn take(&self, uid: &str, device: &str) -> Vec<Value> {
        self.lock().boxes.remove(&(uid.into(), device.into())).map(|q| q.into_iter().map(|(_, v)| v).collect()).unwrap_or_default()
    }
}

fn text<'a>(v: &'a Value, k: &str, max: usize) -> Result<&'a str, ApiError> {
    v[k].as_str().filter(|s| !s.is_empty() && s.len() <= max).ok_or_else(|| bad("参数无效"))
}

fn device_key(h: &Hub, uid: &str, device: &str) -> Result<String, ApiError> {
    h.db()
        .query_row("SELECT device_pub_key FROM hub_owner_devices WHERE owner_user_id=? AND device_id=?", params![uid, device], |r| r.get(0))
        .optional()?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "未找到这台电脑".into()))
}

/// 已登录桌面端调用：`/api/bot/v2/bridge/{device,rpc,phone}/*`。
pub async fn bridge(h: &Hub, uid: &str, action: &str, v: &Value) -> Result<Value, ApiError> {
    ensure_open(&h.db())?;
    let now = now_ms();
    match action {
        "device/list" => {
            let db = h.db();
            let mut st = db.prepare(
                "SELECT device_id,device_slug,os,device_pub_key,last_seen_at FROM hub_owner_devices WHERE owner_user_id=? ORDER BY last_seen_at DESC LIMIT 100",
            )?;
            let list = st
                .query_map([uid], |r| {
                    let seen: i64 = r.get(4)?;
                    Ok(json!({"id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "os": r.get::<_, String>(2)?, "key": r.get::<_, String>(3)?, "last_seen_at": seen, "online": now - seen <= ONLINE}))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(json!({"devices": list}))
        }
        "rpc/send" => {
            let target = text(v, "device_id", 80)?;
            let frame: Frame = serde_json::from_value(v["frame"].clone()).map_err(|_| bad("参数无效"))?;
            if device_key(h, uid, target)? != frame.recipient || frame.device.as_deref() != Some(target) {
                return Err(bad("目标电脑身份已变化，请刷新后重试"));
            }
            let own: bool = h.db().query_row(
                "SELECT EXISTS(SELECT 1 FROM hub_owner_devices WHERE owner_user_id=? AND device_pub_key=?)",
                params![uid, frame.sender],
                |r| r.get(0),
            )?;
            if !own || frame.verify(&frame.sender, 300_000).is_err() {
                return Err(bad("设备签名无效"));
            }
            h.relay.push(uid, target, json!({"kind": "rpc", "frame": frame}))?;
            Ok(json!({"ok": true}))
        }
        "relay/pull" => {
            let device = text(v, "device_id", 80)?;
            device_key(h, uid, device)?;
            let wait = v["wait_ms"].as_u64().unwrap_or(0).min(25_000);
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(wait);
            loop {
                let woken = h.relay.notify.notified();
                tokio::pin!(woken);
                woken.as_mut().enable();
                let items = h.relay.take(uid, device);
                if !items.is_empty() || tokio::time::timeout_at(deadline, woken).await.is_err() {
                    return Ok(json!({"items": items}));
                }
            }
        }
        "phone/offer" => {
            let (pair, device) = (text(v, "pair", 64)?, text(v, "device_id", 80)?);
            device_key(h, uid, device)?;
            if pair.len() != 32 || !pair.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(bad("参数无效"));
            }
            let mut g = h.relay.lock();
            g.pairs.retain(|_, p| p.uid != uid || p.device != device);
            if g.pairs.len() >= MAX_SLOTS {
                return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "配对请求过多，请稍后再试".into()));
            }
            g.pairs.insert(pair.into(), Pair { uid: uid.into(), device: device.into(), expires: now + PAIR_TTL, claimed: false });
            Ok(json!({"expires_at": now + PAIR_TTL}))
        }
        "phone/publish" => {
            let device = text(v, "device_id", 80)?;
            device_key(h, uid, device)?;
            let (sign_key, sealed) = (text(v, "sign_key", 130)?, text(v, "sealed", 400_000)?);
            if !phone::valid_key(sign_key) || !sealed.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(bad("参数无效"));
            }
            let id = phone::phone_id(sign_key);
            let mut g = h.relay.lock();
            if g.phones.get(&id).is_some_and(|s| s.uid != uid || s.device != device) {
                return Err(bad("手机编号已被占用"));
            }
            if g.phones.len() >= MAX_SLOTS && !g.phones.contains_key(&id) {
                return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "在线手机过多，请稍后再试".into()));
            }
            g.phones.insert(id, Slot { uid: uid.into(), device: device.into(), sign_key: sign_key.into(), sealed: sealed.into(), expires: now + SLOT_TTL });
            Ok(json!({"ok": true}))
        }
        "phone/revoke" => {
            let id = text(v, "phone", 64)?;
            h.relay.lock().phones.retain(|k, s| k != id || s.uid != uid);
            Ok(json!({"ok": true}))
        }
        _ => Err(ApiError(StatusCode::NOT_FOUND, "Not Found".into())),
    }
}

/// 手机端接口：无账号登录，凭配对时登记的公钥验签。
pub async fn phone_api(
    State(h): State<Hub>,
    axum::extract::Path(action): axum::extract::Path<String>,
    Json(v): Json<Value>,
) -> ApiResult {
    ensure_open(&h.db())?;
    let gone = || ApiError(StatusCode::NOT_FOUND, "配对已失效，请在电脑上重新显示二维码".into());
    if action == "claim" {
        let (sign_key, seal_key) = (text(&v, "sign_key", 130)?, text(&v, "seal_key", 130)?);
        let (name, mac) = (text(&v, "name", 120)?, text(&v, "mac", 64)?);
        if !phone::valid_key(sign_key) || !phone::valid_key(seal_key) {
            return Err(bad("参数无效"));
        }
        let (uid, device) = {
            let mut g = h.relay.lock();
            let p = g.pairs.get_mut(text(&v, "pair", 64)?).filter(|p| !p.claimed).ok_or_else(gone)?;
            p.claimed = true;
            (p.uid.clone(), p.device.clone())
        };
        h.relay.push(&uid, &device, json!({"kind": "claim", "pair": v["pair"], "sign_key": sign_key, "seal_key": seal_key, "name": name, "mac": mac}))?;
        return Ok(Json(json!({"ok": true})));
    }
    let sent = v["sent"].as_i64().ok_or_else(|| bad("参数无效"))?;
    if sent.abs_diff(now_ms()) > CLOCK_SKEW {
        return Err(bad("手机时间不准，请开启自动设置时间"));
    }
    let id = text(&v, "phone", 64)?;
    let (uid, device, sign_key, sealed) = {
        let g = h.relay.lock();
        let s = g.phones.get(id).ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "电脑当前离线，或已移除这部手机".into()))?;
        (s.uid.clone(), s.device.clone(), s.sign_key.clone(), s.sealed.clone())
    };
    let sig = text(&v, "sig", 128)?;
    let denied = || ApiError(StatusCode::FORBIDDEN, "签名无效".into());
    match action.as_str() {
        "pull" => {
            phone::verify(&sign_key, &phone::pull_message(id, sent), sig).map_err(|_| denied())?;
            Ok(Json(json!({"sealed": sealed})))
        }
        "decide" => {
            let (item, digest, decision) = (text(&v, "item", 100)?, text(&v, "digest", 64)?, text(&v, "decision", 20)?);
            phone::verify(&sign_key, &phone::decision_message(&device, item, digest, decision, sent), sig).map_err(|_| denied())?;
            h.relay.push(&uid, &device, json!({"kind": "decision", "phone": id, "item": item, "digest": digest, "decision": decision, "sent": sent, "sig": sig}))?;
            Ok(Json(json!({"ok": true})))
        }
        _ => Err(ApiError(StatusCode::NOT_FOUND, "Not Found".into())),
    }
}

pub async fn phone_page() -> Response {
    let mut r = Html(include_str!("phone.html")).into_response();
    for (k, v) in [
        ("content-security-policy", "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; manifest-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"),
        ("referrer-policy", "no-referrer"),
        ("x-frame-options", "DENY"),
        ("x-content-type-options", "nosniff"),
    ] {
        r.headers_mut().insert(k, axum::http::HeaderValue::from_static(v));
    }
    r
}
