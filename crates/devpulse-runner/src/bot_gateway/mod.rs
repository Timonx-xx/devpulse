//! Direct requests and opaque Hub requests share the same local authorization boundary.
mod owner;
pub mod wake;
use crate::{Engine, EngineEvent};
use axum::response::{IntoResponse, Response, Sse, sse::Event};
use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use devpulse_core::{
    Store,
    bot::{Frame, Identity},
    ids::now_ms,
    store::bots::clean,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use zeroize::Zeroizing;
type Error = Box<dyn std::error::Error + Send + Sync>;
type Result<T> = std::result::Result<T, Error>;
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
pub(crate) fn read_secret_compat(id: &str) -> Result<String> {
    match entry(id)?.get_password() {
        Ok(v) => Ok(v),
        Err(keyring::Error::NoEntry) => Ok(legacy_entry(id)?.get_password()?),
        Err(e) => Err(e.into()),
    }
}
pub fn delete_secret_compat(id: &str) {
    if let Ok(e) = entry(id) {
        let _ = e.delete_credential();
    }
    if let Ok(e) = legacy_entry(id) {
        let _ = e.delete_credential();
    }
}
pub fn save(id: &str, key: &Identity) -> std::result::Result<(), String> {
    entry(id)?
        .set_password(&Zeroizing::new(serde_json::to_string(key).unwrap()))
        .map_err(|_| "无法保存 Bot 身份".into())
}
fn load(id: &str) -> Result<Identity> {
    Ok(serde_json::from_str(&Zeroizing::new(read_secret_compat(id)?))?)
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
        .with_state(Gateway {
            host: addr.ip().to_string(),
            engine: e,
            fails: Default::default(),
        });
    Ok(tokio::spawn(async move {
        let _ = axum::serve(l, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    }))
}
async fn handle(
    State(g): State<Gateway>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(op): Path<String>,
    h: HeaderMap,
    Json(frame): Json<Frame>,
) -> std::result::Result<Response, StatusCode> {
    let ip = addr.ip();
    if g.fails
        .lock()
        .unwrap()
        .get(&ip)
        .is_some_and(|(n, until)| *n >= 5 && *until > now_ms())
    {
        return Err(StatusCode::TOO_MANY_REQUESTS);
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
        return Err(StatusCode::BAD_REQUEST);
    }
    if !db(&g.engine)
        .bots()
        .unwrap_or_default()
        .iter()
        .any(|b| b["id"] == frame.bot && b["endpoint"] == g.host && b["space"].is_null())
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let r = process(&g.engine, &frame, Some(token)).await;
    let mut fails = g.fails.lock().unwrap();
    fails.retain(|_, (_, t)| *t > now_ms());
    match r {
        Ok(v) => {
            fails.remove(&ip);
            if matches!(op.as_str(), "commands/stream" | "owner/events/stream") {
                return stream(g.engine.clone(), frame, v).map_err(|_| StatusCode::FORBIDDEN);
            }
            Ok(Json(v).into_response())
        }
        Err(err) if err.to_string().starts_with("LoopDetected") => {
            Err(StatusCode::TOO_MANY_REQUESTS)
        }
        Err(_) => {
            let n = fails.entry(ip).or_insert((0, now_ms() + 60000));
            n.0 = n.0.saturating_add(1);
            Err(StatusCode::FORBIDDEN)
        }
    }
}
fn stream(e: Arc<Engine>, frame: Frame, first: Frame) -> Result<Response> {
    let key = load(&frame.bot)?;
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
                tokio::time::sleep(Duration::from_millis(if f.op == "commands/stream" {
                    45
                } else {
                    1000
                }))
                .await;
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
    let key = load(id)?;
    let req = key.open(f, peer, age)?;
    let token = field(&req, "token")?;
    if bearer.is_some_and(|b| b != token) {
        return Err("auth".into());
    }
    let result = if pair {
        if binding["peer"] == *peer && bearer.is_none() {
            return Ok(key.seal(id,peer,"reply",&json!({"request":f.id,"result":{"sas":devpulse_core::bot::sas(&key.public(),peer)}}))?);
        }
        let code = db(e).bot_claim(id, token, peer, field(&req, "token_hash")?, &req["profile"])?;
        json!({"sas":code})
    } else {
        if db(e).bot_auth(id, token)? != peer {
            return Err("auth".into());
        }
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
                    if bearer.is_some() {
                        return Err(err);
                    }
                    json!({"error":"请求被拒绝或已过期"})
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
        "commands/pull" | "commands/stream" => {
            let until = now_ms() + v["wait"].as_i64().unwrap_or(0).clamp(0, 25000);
            loop {
                let list =
                    db(e).bot_pull(bot, v["as"].as_str(), v["after"].as_i64().unwrap_or(0))?;
                if !list.is_empty() || now_ms() >= until || !binding["space"].is_null() {
                    return Ok(json!(list));
                }
                tokio::time::sleep(Duration::from_millis(45)).await;
            }
        }
        "commands/ack" | "commands/claim" => {
            let id = db(e).bot_ack(bot, v["seq"].as_i64().ok_or("seq")?)?;
            if db(e).bot_seq(bot, &id).is_ok() {
                e.emit_bot_turn(&id);
            }
            Ok(json!({"turn_id":id}))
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
                let seq = ev["seq"].as_i64().ok_or("seq")?;
                if seq <= 0 {
                    return Err("seq".into());
                }
                if seq <= db(e).bot_seq(bot, id)? {
                    continue;
                }
                let task_id = db(e).bot_event(
                    bot,
                    id,
                    ev["seq"].as_i64().ok_or("seq")?,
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
        "wake/configure" => wake::configure(e, bot, v),
        op if op.starts_with("owner/") => owner::execute(e, binding, f, v).await,
        _ => Err("unknown".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_core::{bot::hash, ids::new_id, model::NewTask};
    #[tokio::test]
    async fn signed_gateway_flow() {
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
        assert!(
            call("commands/ack", json!({"seq":list[0]["cmd_seq"]}))
                .await
                .is_err()
        );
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
}
