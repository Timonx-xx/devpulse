//! Direct requests and opaque Hub requests share the same local authorization boundary.
mod owner;
pub mod wake;
use crate::{Engine, EngineEvent};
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
pub fn entry(id: &str) -> std::result::Result<keyring::Entry, String> {
    keyring::Entry::new("dev.devpulse.bot.v1", id).map_err(|_| "系统凭据库不可用".into())
}
pub fn save(id: &str, key: &Identity) -> std::result::Result<(), String> {
    entry(id)?
        .set_password(&Zeroizing::new(serde_json::to_string(key).unwrap()))
        .map_err(|_| "无法保存 Bot 身份".into())
}
fn load(id: &str) -> Result<Identity> {
    Ok(serde_json::from_str(&Zeroizing::new(
        entry(id)?.get_password()?,
    ))?)
}
#[derive(Clone)]
struct Gateway {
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
    let app = Router::new()
        .route("/api/bot/v1/{*op}", post(handle))
        .with_state(Gateway {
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
) -> std::result::Result<Json<Frame>, StatusCode> {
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
    if op != frame.op || h.get("x-devpulse-protocol").is_none_or(|v| v != "1") {
        return Err(StatusCode::BAD_REQUEST);
    }
    let r = process(&g.engine, &frame, Some(token)).await;
    let mut fails = g.fails.lock().unwrap();
    fails.retain(|_, (_, t)| *t > now_ms());
    match r {
        Ok(v) => {
            fails.remove(&ip);
            Ok(Json(v))
        }
        Err(_) => {
            let n = fails.entry(ip).or_insert((0, now_ms() + 60000));
            n.0 = n.0.saturating_add(1);
            Err(StatusCode::FORBIDDEN)
        }
    }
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
        let code = db(e).bot_claim(id, token, peer, field(&req, "token_hash")?, &req["profile"])?;
        json!({"sas":code})
    } else {
        if db(e).bot_auth(id, token)? != peer {
            return Err("auth".into());
        }
        let cached = db(e).bot_receipt(&f.id, f.sent + age as i64)?;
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
                db(e).bot_reply(&f.id, &result)?;
            }
            result
        }
    };
    Ok(key.seal(id, peer, "reply", &json!({"request":f.id,"result":result}))?)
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
            e.emit_bot_turn(&id);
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
                    let task_id = db(e).bot_live(bot, id)?;
                    e.emit_public(EngineEvent::Delta {
                        task_id,
                        turn_id: id.into(),
                        item_id: "bot".into(),
                        kind: "agent_message".into(),
                        delta: clean(field(&ev["payload"], "text")?),
                    });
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
        "wake/configure" => wake::configure(e, bot, v),
        op if op.starts_with("owner/") => owner::execute(e, binding, f, v).await,
        _ => Err("unknown".into()),
    }
}
