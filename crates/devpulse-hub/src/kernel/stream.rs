//! Hub 实时事件流（M2：`GET /api/stream?after=<seq>`）。
//!
//! 设计要点：
//! - 纯 HTTP SSE（`axum::response::sse::Sse`）+ `tokio::sync::broadcast` 内存唤醒，天然穿透 Nginx/Caddy 反代；
//! - 双通道按项目权限过滤投递：
//!   1. 持久化定向事件（`events` 表带单调自增 `seq`）：先订阅再从 SQLite 补发断线期间漏事件，严格按 `seq` 递增且零重复；
//!   2. 瞬态项目动态信号（`tasks.updated` / `projects.updated` / `contacts.updated` / `kb.updated`）：
//!      按 `projects::can_access_project` 过滤，无权项目的信号绝不下发；
//! - 25 秒心跳保活（同时刷新在线态与校验令牌是否已吊销/停用/关闭团队）。

use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use devpulse_core::ids::now_ms;
use futures_core::Stream;
use rusqlite::params;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};

use crate::{ApiError, Hub, bearer, ensure_open, projects, sha};

const HEARTBEAT_SECS: u64 = 25;
const BACKFILL_PAGE: i64 = 100;

#[derive(Clone, Debug)]
pub enum BroadcastSignal {
    PrivateBot { user_id: String, seq: i64 },
    /// 账号级私人 Bot v2 的 `to_bot` 邮局新信件到达，用于秒级唤醒 Bot 长轮询。
    PrivateBotMailbox { bot_id: String },
    /// 账号级私人 Bot 全局吊销广播，通知该账号所有在线设备立即收敛未完回合。
    PrivateBotRevoked { user_id: String, bot_id: String },
    /// 有新的持久化定向事件落库，唤醒目标用户连接增量拉取。
    UserEvent { user_id: String, seq: i64 },
    /// 瞬态项目或团队动态信号；`project_ids` 非空时仅向具备对应项目权限的连接推送。
    ProjectSignal {
        project_ids: Vec<String>,
        topic: &'static str,
        actor_id: String,
        short_code: Option<String>,
        updated_at: Option<i64>,
    },
    /// 吊销令牌 / 停用 / 注销 / 关闭团队时主动踢断对应连接。
    Disconnect { user_id: Option<String> },
    /// 盲化副本增量同步通告（仅含盲化哈希与序号，0 业务字段，供全员后台同步完整加密快照）。
    ReplicaStreamUpdated {
        blind_stream_id: String,
        hub_seq: i64,
        head_hash: String,
    },
}

#[derive(Clone)]
pub struct StreamBus {
    tx: broadcast::Sender<BroadcastSignal>,
}

impl StreamBus {
    pub fn new() -> Self {
        let (tx, _rx) = broadcast::channel(1024);
        Self { tx }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BroadcastSignal> {
        self.tx.subscribe()
    }

    pub fn notify_private_bot(&self, user_id: String, seq: i64) {
        let _ = self.tx.send(BroadcastSignal::PrivateBot { user_id, seq });
    }

    pub fn notify_private_bot_mailbox(&self, bot_id: String) {
        let _ = self.tx.send(BroadcastSignal::PrivateBotMailbox { bot_id });
    }

    pub fn notify_private_bot_revoked(&self, user_id: String, bot_id: String) {
        let _ = self.tx.send(BroadcastSignal::PrivateBotRevoked { user_id, bot_id });
    }

    pub fn notify_user_event(&self, user_id: &str, seq: i64) {
        let _ = self.tx.send(BroadcastSignal::UserEvent {
            user_id: user_id.to_string(),
            seq,
        });
    }

    pub fn notify_projects(&self, project_ids: Vec<String>, topic: &'static str, actor_id: &str) {
        let _ = self.tx.send(BroadcastSignal::ProjectSignal {
            project_ids,
            topic,
            actor_id: actor_id.to_string(),
            short_code: None,
            updated_at: None,
        });
    }

    /// 仅向指定项目当前成员推送胶囊精简信号（严禁携带正文、标题或回复，严禁无项目全员广播）。
    pub fn notify_capsule_project(
        &self,
        project_id: &str,
        short_code: Option<String>,
        updated_at: i64,
        actor_id: &str,
    ) {
        let pid = project_id.trim();
        if pid.is_empty() {
            return;
        }
        let _ = self.tx.send(BroadcastSignal::ProjectSignal {
            project_ids: vec![pid.to_string()],
            topic: "capsules.updated",
            actor_id: actor_id.to_string(),
            short_code,
            updated_at: Some(updated_at),
        });
    }

    pub fn notify_team(&self, topic: &'static str, actor_id: &str) {
        // 防御性红线：胶囊事件严禁全员广播，必须按项目成员过滤。
        if topic == "capsules.updated" {
            return;
        }
        let _ = self.tx.send(BroadcastSignal::ProjectSignal {
            project_ids: Vec::new(),
            topic,
            actor_id: actor_id.to_string(),
            short_code: None,
            updated_at: None,
        });
    }

    pub fn disconnect_user(&self, user_id: &str) {
        let _ = self.tx.send(BroadcastSignal::Disconnect {
            user_id: Some(user_id.to_string()),
        });
    }

    pub fn disconnect_all(&self) {
        let _ = self.tx.send(BroadcastSignal::Disconnect { user_id: None });
    }

    pub fn notify_replica_stream_updated(
        &self,
        blind_stream_id: String,
        hub_seq: i64,
        head_hash: String,
    ) {
        let _ = self.tx.send(BroadcastSignal::ReplicaStreamUpdated {
            blind_stream_id,
            hub_seq,
            head_hash,
        });
    }
}

struct MpscEventStream {
    rx: mpsc::Receiver<Result<Event, Infallible>>,
}

impl Stream for MpscEventStream {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

#[derive(Deserialize, Default)]
pub struct StreamQuery {
    pub after: Option<i64>,
}

fn fetch_events_page(
    db: &rusqlite::Connection,
    user_id: &str,
    after: i64,
) -> rusqlite::Result<Vec<(i64, Option<Value>)>> {
    let mut st = db.prepare(
        "SELECT e.seq, e.kind, e.ref_id, e.title, e.body, e.created_at,
                COALESCE(e.project_id, c.project_id),
                COALESCE(e.short_code, CASE WHEN c.no IS NOT NULL THEN '#H-' || c.no ELSE NULL END),
                COALESCE(e.updated_at, c.updated_at, e.created_at)
         FROM events e
         LEFT JOIN capsules c ON e.kind LIKE 'capsule%' AND c.id = e.ref_id
         WHERE e.user_id=?1 AND e.seq>?2
         ORDER BY e.seq ASC LIMIT ?3",
    )?;
    let rows = st.query_map(params![user_id, after, BACKFILL_PAGE], |r| {
        let seq: i64 = r.get(0)?;
        let kind: String = r.get(1)?;
        let ref_id: Option<String> = r.get(2)?;
        let raw_title: String = r.get(3)?;
        let raw_body: String = r.get(4)?;
        let created_at: i64 = r.get(5)?;
        let project_id: Option<String> = r.get(6)?;
        let short_code: Option<String> = r.get(7)?;
        let updated_at: i64 = r.get(8)?;
        Ok((seq, kind, ref_id, raw_title, raw_body, created_at, project_id, short_code, updated_at))
    })?;
    let mut out = Vec::new();
    for item in rows {
        let (seq, kind, ref_id, raw_title, raw_body, created_at, project_id, short_code, updated_at) = item?;
        if let Some(ref pid) = project_id
            && !pid.is_empty()
            && !projects::can_access_project(db, user_id, pid).unwrap_or(false)
        {
            // 用户已被撤出该项目或无权访问：跳过下发，仅推进游标
            out.push((seq, None));
            continue;
        }
        let is_capsule = kind.starts_with("capsule");
        let (title, body) = if is_capsule {
            // 禁止胶囊正文、标题与回复内容上 SSE 总线；客户端收到短码与更新时间后按权限重查详情
            let sc = short_code.as_deref().unwrap_or("胶囊");
            let safe_title = match kind.as_str() {
                "capsule_comment" => format!("{sc} 有新回复"),
                "capsule_status" => format!("{sc} 状态已更新"),
                _ => format!("{sc} 协作更新"),
            };
            (safe_title, String::new())
        } else {
            (raw_title, raw_body)
        };
        let v = json!({
            "seq": seq,
            "kind": kind,
            "ref_id": ref_id,
            "project_id": project_id,
            "short_code": short_code,
            "updated_at": updated_at,
            "title": title,
            "body": body,
            "created_at": created_at,
        });
        out.push((seq, Some(v)));
    }
    Ok(out)
}

fn token_still_active(db: &rusqlite::Connection, token_hash: &str, user_id: &str) -> bool {
    if ensure_open(db).is_err() {
        return false;
    }
    let cutoff = now_ms() - crate::TOKEN_TTL;
    db.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM tokens t JOIN users u ON u.id=t.user_id
           WHERE t.token_hash=?1 AND u.id=?2 AND t.created_at>?3
             AND u.id NOT IN (SELECT user_id FROM disabled_users)
         )",
        params![token_hash, user_id, cutoff],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

fn filter_authorized_projects(db: &rusqlite::Connection, user_id: &str, topic: &str, project_ids: &[String]) -> Vec<String> {
    // 共享中心的专属条目只对成员可见，不随「团队可见」项目放行
    let allowed = if topic == "store.updated" { projects::is_project_member } else { projects::can_access_project };
    project_ids
        .iter()
        .filter(|pid| allowed(db, user_id, pid).unwrap_or(false))
        .cloned()
        .collect()
}

async fn flush_pending_events(
    hub: &Hub,
    user_id: &str,
    last_seq: &mut i64,
    tx: &mpsc::Sender<Result<Event, Infallible>>,
) -> bool {
    loop {
        let batch = {
            let db = hub.db();
            fetch_events_page(&db, user_id, *last_seq).unwrap_or_default()
        };
        if batch.is_empty() {
            return true;
        }
        let count = batch.len() as i64;
        for (seq, payload) in batch {
            if seq <= *last_seq {
                continue;
            }
            if let Some(payload) = payload {
                let ev = Event::default()
                    .event("event")
                    .id(seq.to_string())
                    .data(payload.to_string());
                if tx.send(Ok(ev)).await.is_err() {
                    return false;
                }
            }
            *last_seq = seq;
        }
        if count < BACKFILL_PAGE {
            return true;
        }
    }
}

/// `GET /api/stream?after=<seq>`：实时 SSE 推送流（支持 `Last-Event-ID` 头与 `?after=` 游标续传）。
pub async fn sse_stream(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Query(q): Query<StreamQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let raw_token = bearer(&headers)?.to_string();
    let token_hash = sha(&raw_token);
    let (user, team_id, max_seq) = {
        let db = hub.db();
        ensure_open(&db)?;
        let u = hub.auth_db(&db, &headers)?;
        let (tid, _) = projects::load_team_meta(&db)?;
        let max_seq: i64 = db.query_row(
            "SELECT COALESCE(MAX(seq),0) FROM events WHERE user_id=?1",
            [&u.id],
            |r| r.get(0),
        )?;
        (u, tid, max_seq)
    };

    let after = q.after.or_else(|| {
        headers
            .get("last-event-id")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<i64>().ok())
    }).unwrap_or(-1);

    // 关键顺序：先订阅内存广播再回填 SQLite，避免回填窗口漏事件。
    let mut bus_rx = hub.stream.subscribe();
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(64);
    let hub_bg = hub.clone();
    let uid = user.id.clone();

    tokio::spawn(async move {
        let (mut last_seq, reset) = if after < 0 || after > max_seq {
            (max_seq, true)
        } else {
            (after, false)
        };

        // 1. 断线续传：先补发 (after, max_seq] 离线期间全部事件
        if !reset && !flush_pending_events(&hub_bg, &uid, &mut last_seq, &tx).await {
            return;
        }

        // 2. 发送 ready 帧确认当前已对齐游标
        let ready = Event::default()
            .event("ready")
            .id(last_seq.to_string())
            .data(json!({ "cursor": last_seq, "team_id": team_id, "reset": reset }).to_string());
        if tx.send(Ok(ready)).await.is_err() {
            return;
        }

        // 通知同团队在线连接刷新在线状态点
        hub_bg.stream.notify_team("contacts.updated", &uid);

        let mut tick = tokio::time::interval(Duration::from_secs(HEARTBEAT_SECS));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await; // 跳过首拍

        loop {
            tokio::select! {
                _ = tx.closed() => break,
                _ = tick.tick() => {
                    let active = {
                        let db = hub_bg.db();
                        if token_still_active(&db, &token_hash, &uid) {
                            let now = now_ms();
                            let _ = db.execute("UPDATE tokens SET last_seen=?1 WHERE token_hash=?2", params![now, token_hash]);
                            let _ = db.execute("UPDATE users SET last_seen=?1 WHERE id=?2", params![now, uid]);
                            true
                        } else {
                            false
                        }
                    };
                    if !active {
                        break;
                    }
                    // 定期检查一次防止极端情况下的漏推
                    if !flush_pending_events(&hub_bg, &uid, &mut last_seq, &tx).await {
                        break;
                    }
                }
                recv = bus_rx.recv() => {
                    match recv {
                        Ok(BroadcastSignal::PrivateBot {user_id,seq}) => {
                            if user_id != uid { continue; }
                            if !token_still_active(&hub_bg.db(), &token_hash, &uid) { break; }
                            let event = Event::default().event("private_bot.pending").data(json!({"seq":seq}).to_string());
                            if tx.send(Ok(event)).await.is_err() { break; }
                        }
                        Ok(BroadcastSignal::PrivateBotMailbox { .. }) => {
                            // 仅用于 Bot 端长轮询唤醒，不发往桌面用户 SSE
                            continue;
                        }
                        Ok(BroadcastSignal::PrivateBotRevoked { user_id, bot_id }) => {
                            if user_id != uid { continue; }
                            if !token_still_active(&hub_bg.db(), &token_hash, &uid) { break; }
                            let event = Event::default()
                                .event("private_bot.revoked")
                                .data(json!({"bot_id": bot_id}).to_string());
                            if tx.send(Ok(event)).await.is_err() { break; }
                        }
                        Ok(BroadcastSignal::UserEvent { user_id, seq }) => {
                            if user_id != uid || seq <= last_seq {
                                continue;
                            }
                            if !flush_pending_events(&hub_bg, &uid, &mut last_seq, &tx).await {
                                break;
                            }
                        }
                        Ok(BroadcastSignal::ProjectSignal { project_ids, topic, actor_id, short_code, updated_at }) => {
                            // 胶囊级信号必须绑定项目并按当前成员权限过滤，绝不允许空项目广播
                            if topic == "capsules.updated" && project_ids.is_empty() {
                                continue;
                            }
                            let (still_ok, allowed_projects) = {
                                let db = hub_bg.db();
                                if !token_still_active(&db, &token_hash, &uid) {
                                    (false, Vec::new())
                                } else if project_ids.is_empty() {
                                    (true, Vec::new())
                                } else {
                                    (true, filter_authorized_projects(&db, &uid, topic, &project_ids))
                                }
                            };
                            if !still_ok {
                                break;
                            }
                            // 项目级信号：若当前用户无权访问任何受影响项目则彻底静默不推送
                            if !project_ids.is_empty() && allowed_projects.is_empty() {
                                continue;
                            }
                            if topic == "contacts.updated" && actor_id == uid {
                                continue;
                            }
                            let mut payload = json!({
                                "topic": topic,
                                "project_ids": allowed_projects,
                                "actor_id": actor_id,
                            });
                            if let Some(sc) = short_code {
                                payload["short_code"] = json!(sc);
                            }
                            if let Some(ts) = updated_at {
                                payload["updated_at"] = json!(ts);
                            }
                            let ev = Event::default()
                                .event("signal")
                                .data(payload.to_string());
                            if tx.send(Ok(ev)).await.is_err() {
                                break;
                            }
                        }
                        Ok(BroadcastSignal::Disconnect { user_id }) => {
                            if user_id.is_none() || user_id.as_deref() == Some(uid.as_str()) {
                                break;
                            }
                        }
                        Ok(BroadcastSignal::ReplicaStreamUpdated { blind_stream_id, hub_seq, head_hash }) => {
                            let still_ok = {
                                let db = hub_bg.db();
                                token_still_active(&db, &token_hash, &uid)
                            };
                            if !still_ok {
                                break;
                            }
                            let ev = Event::default()
                                .event("replica.stream_updated")
                                .data(json!({
                                    "blind_stream_id": blind_stream_id,
                                    "hub_seq": hub_seq,
                                    "head_hash": head_hash,
                                }).to_string());
                            if tx.send(Ok(ev)).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            if !flush_pending_events(&hub_bg, &uid, &mut last_seq, &tx).await {
                                break;
                            }
                            let ev = Event::default()
                                .event("signal")
                                .data(json!({ "topic": "tasks.updated", "project_ids": [], "actor_id": "" }).to_string());
                            if tx.send(Ok(ev)).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    });

    let sse = Sse::new(MpscEventStream { rx }).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(HEARTBEAT_SECS))
            .text("ping"),
    );

    let mut resp = sse.into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-transform"));
    resp.headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[derive(Debug)]
    struct ParsedFrame {
        event: String,
        id: Option<String>,
        data: Value,
    }

    async fn read_sse_frame(resp: &mut reqwest::Response, buf: &mut String) -> Option<ParsedFrame> {
        loop {
            if let Some(pos) = buf.find("\n\n") {
                let raw = buf[..pos].to_string();
                buf.drain(..pos + 2);
                let mut event = String::new();
                let mut id = None;
                let mut data_lines = Vec::new();
                for line in raw.lines() {
                    let line = line.trim_end_matches('\r');
                    if line.is_empty() || line.starts_with(':') {
                        continue;
                    }
                    if let Some(v) = line.strip_prefix("event:") {
                        event = v.trim().to_string();
                    } else if let Some(v) = line.strip_prefix("id:") {
                        id = Some(v.trim().to_string());
                    } else if let Some(v) = line.strip_prefix("data:") {
                        data_lines.push(v.trim());
                    }
                }
                if event.is_empty() && data_lines.is_empty() {
                    continue;
                }
                let joined = data_lines.join("\n");
                let data = serde_json::from_str(&joined).unwrap_or(Value::String(joined));
                return Some(ParsedFrame { event, id, data });
            }
            let chunk = resp.chunk().await.ok()??;
            let text = String::from_utf8_lossy(&chunk).replace("\r\n", "\n");
            buf.push_str(&text);
        }
    }

    async fn start_test_hub() -> (Hub, String, tokio::task::JoinHandle<()>) {
        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let h = hub.clone();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, crate::app(h).into_make_service_with_connect_info::<std::net::SocketAddr>()).await;
        });
        (hub, format!("http://{addr}"), task)
    }

    #[tokio::test]
    async fn sse_pushes_realtime_events_under_1s_and_isolates_project_signals() {
        let (hub, base, server) = start_test_hub().await;
        let (tok_admin, tok_alice, tok_bob, pa_id) = {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('owner','owner','管理员','h','admin',1,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('alice','alice','爱丽丝','h','member',2,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('bob','bob','小博','h','member',3,NULL)", []).unwrap();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('pa','proj-a','项目A','private','owner',1,1)",
                [],
            ).unwrap();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('pb','proj-b','项目B','private','owner',1,1)",
                [],
            ).unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('pa','owner','maintainer',1)", []).unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('pa','alice','developer',1)", []).unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('pb','bob','developer',1)", []).unwrap();
            (
                hub.issue_token(&db, "owner", None).unwrap(),
                hub.issue_token(&db, "alice", None).unwrap(),
                hub.issue_token(&db, "bob", None).unwrap(),
                "pa".to_string(),
            )
        };

        let client = reqwest::Client::new();
        let mut resp_alice = client
            .get(format!("{base}/api/stream?after=-1"))
            .bearer_auth(&tok_alice)
            .send()
            .await
            .unwrap();
        assert_eq!(resp_alice.status(), reqwest::StatusCode::OK);
        assert_eq!(
            resp_alice.headers().get("x-accel-buffering").and_then(|v| v.to_str().ok()),
            Some("no")
        );
        let mut buf_alice = String::new();
        let ready_a = tokio::time::timeout(Duration::from_secs(2), read_sse_frame(&mut resp_alice, &mut buf_alice))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ready_a.event, "ready");
        assert_eq!(ready_a.data["cursor"], 0);

        let mut resp_bob = client
            .get(format!("{base}/api/stream?after=-1"))
            .bearer_auth(&tok_bob)
            .send()
            .await
            .unwrap();
        let mut buf_bob = String::new();
        let ready_b = tokio::time::timeout(Duration::from_secs(2), read_sse_frame(&mut resp_bob, &mut buf_bob))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ready_b.event, "ready");
        // 消费 bob 上线时推送给 Alice 的 contacts.updated（Bob 自己不收自回声）
        let _ = tokio::time::timeout(Duration::from_millis(300), read_sse_frame(&mut resp_alice, &mut buf_alice)).await;

        // 1. owner 在项目 A 同步共享知识库 -> Alice < 1s 收到 kb.updated，Bob 无权项目 A 完全收不到
        let t0 = Instant::now();
        let sync_res = client
            .post(format!("{base}/api/kb/sync"))
            .bearer_auth(&tok_admin)
            .json(&json!({
                "project_id": pa_id,
                "git_commit": "abc123",
                "entries": [{
                    "path": "docs/sse.md",
                    "title": "SSE 实测知识词条",
                    "category": "architecture",
                    "content": "# SSE\n项目级隔离推送实测"
                }]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(sync_res.status(), reqwest::StatusCode::OK);

        let sig_a = tokio::time::timeout(Duration::from_secs(1), read_sse_frame(&mut resp_alice, &mut buf_alice))
            .await
            .expect("Alice 应在 1s 内收到项目知识库信号")
            .unwrap();
        assert!(t0.elapsed() < Duration::from_secs(1));
        assert_eq!(sig_a.event, "signal");
        assert_eq!(sig_a.data["topic"], "kb.updated");
        assert_eq!(sig_a.data["project_ids"], json!(["pa"]));

        // Bob 在 250ms 内绝不应收到项目 A 的任何信号
        assert!(
            tokio::time::timeout(Duration::from_millis(250), read_sse_frame(&mut resp_bob, &mut buf_bob))
                .await
                .is_err()
        );

        // 2. owner 在项目 A 给 Alice 发胶囊 -> Alice < 1s 收到持久化 event（带 seq）
        let t1 = Instant::now();
        let cap_res = client
            .post(format!("{base}/api/capsules"))
            .bearer_auth(&tok_admin)
            .json(&json!({
                "to_user": "alice",
                "project_id": "pa",
                "title": "实时推送胶囊",
                "body": "请查收"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(cap_res.status(), reqwest::StatusCode::OK);

        let ev_a = tokio::time::timeout(Duration::from_secs(1), read_sse_frame(&mut resp_alice, &mut buf_alice))
            .await
            .expect("Alice 应在 1s 内收到胶囊事件")
            .unwrap();
        assert!(t1.elapsed() < Duration::from_secs(1));
        assert_eq!(ev_a.event, "event");
        assert_eq!(ev_a.data["kind"], "capsule");
        assert_eq!(ev_a.id.as_deref(), Some("1"));

        server.abort();
    }

    #[tokio::test]
    async fn sse_reconnect_backfills_offline_events_100pct_zero_dups_and_drops_revoked() {
        let (hub, base, server) = start_test_hub().await;
        let (tok_admin, tok_alice) = {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('owner','owner','管理员','h','admin',1,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('alice','alice','爱丽丝','h','member',2,NULL)", []).unwrap();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('pa','proj-a','项目A','private','owner',1,1)",
                [],
            )
            .unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('pa','owner','maintainer',1)", []).unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('pa','alice','developer',1)", []).unwrap();
            (
                hub.issue_token(&db, "owner", None).unwrap(),
                hub.issue_token(&db, "alice", None).unwrap(),
            )
        };

        let client = reqwest::Client::new();
        // 首次连接建立 cursor = 0，随后模拟断网断开
        {
            let mut resp = client
                .get(format!("{base}/api/stream?after=-1"))
                .bearer_auth(&tok_alice)
                .send()
                .await
                .unwrap();
            let mut buf = String::new();
            let f = tokio::time::timeout(Duration::from_secs(2), read_sse_frame(&mut resp, &mut buf))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(f.event, "ready");
            assert_eq!(f.data["cursor"], 0);
        }

        // 离线期间产生 3 条持久化事件
        for i in 1..=3 {
            let r = client
                .post(format!("{base}/api/capsules"))
                .bearer_auth(&tok_admin)
                .json(&json!({ "to_user": "alice", "project_id": "pa", "title": format!("离线胶囊-{i}"), "body": "" }))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), reqwest::StatusCode::OK);
        }

        // 重连携带 after=0 -> 100% 按序补齐 seq 1, 2, 3 后收到 ready(cursor=3)
        let mut resp = client
            .get(format!("{base}/api/stream?after=0"))
            .bearer_auth(&tok_alice)
            .send()
            .await
            .unwrap();
        let mut buf = String::new();
        let mut seqs = Vec::new();
        for _ in 0..3 {
            let f = tokio::time::timeout(Duration::from_secs(2), read_sse_frame(&mut resp, &mut buf))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(f.event, "event");
            seqs.push(f.data["seq"].as_i64().unwrap());
        }
        assert_eq!(seqs, vec![1, 2, 3]);

        let ready = tokio::time::timeout(Duration::from_secs(2), read_sse_frame(&mut resp, &mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ready.event, "ready");
        assert_eq!(ready.data["cursor"], 3);

        // 重连在线后再发第 4 条，紧接着实时收到 seq=4 且零重复
        let r4 = client
            .post(format!("{base}/api/capsules"))
            .bearer_auth(&tok_admin)
            .json(&json!({ "to_user": "alice", "project_id": "pa", "title": "在线胶囊-4", "body": "" }))
            .send()
            .await
            .unwrap();
        assert_eq!(r4.status(), reqwest::StatusCode::OK);
        loop {
            let f = tokio::time::timeout(Duration::from_secs(1), read_sse_frame(&mut resp, &mut buf))
                .await
                .unwrap()
                .unwrap();
            if f.event == "event" {
                assert_eq!(f.data["seq"], 4);
                break;
            }
        }

        // 管理员强制下线 Alice -> SSE 流应立即优雅断开
        let rev = client
            .post(format!("{base}/api/members/alice"))
            .bearer_auth(&tok_admin)
            .json(&json!({ "revoke": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(rev.status(), reqwest::StatusCode::OK);
        let closed = tokio::time::timeout(Duration::from_secs(2), read_sse_frame(&mut resp, &mut buf))
            .await
            .expect("强制下线后连接应迅速关闭");
        assert!(closed.is_none());

        server.abort();
    }

    #[tokio::test]
    async fn sse_capsule_broadcast_filters_project_members_revokes_immediately_and_hides_body() {
        let (hub, base, server) = start_test_hub().await;
        let (tok_admin, tok_alice, tok_bob) = {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('owner','owner','管理员','h','admin',1,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('alice','alice','爱丽丝','h','member',2,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('bob','bob','小博','h','member',3,NULL)", []).unwrap();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('pa','proj-a','私有项目A','private','owner',1,1)",
                [],
            ).unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('pa','owner','maintainer',1)", []).unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('pa','alice','developer',1)", []).unwrap();
            (
                hub.issue_token(&db, "owner", None).unwrap(),
                hub.issue_token(&db, "alice", None).unwrap(),
                hub.issue_token(&db, "bob", None).unwrap(),
            )
        };

        let client = reqwest::Client::new();
        let mut resp_alice = client
            .get(format!("{base}/api/stream?after=-1"))
            .bearer_auth(&tok_alice)
            .send()
            .await
            .unwrap();
        let mut buf_alice = String::new();
        let _ = tokio::time::timeout(Duration::from_secs(2), read_sse_frame(&mut resp_alice, &mut buf_alice)).await.unwrap().unwrap();

        let mut resp_bob = client
            .get(format!("{base}/api/stream?after=-1"))
            .bearer_auth(&tok_bob)
            .send()
            .await
            .unwrap();
        let mut buf_bob = String::new();
        let _ = tokio::time::timeout(Duration::from_secs(2), read_sse_frame(&mut resp_bob, &mut buf_bob)).await.unwrap().unwrap();
        let _ = tokio::time::timeout(Duration::from_millis(200), read_sse_frame(&mut resp_alice, &mut buf_alice)).await;

        // 1. 发定向胶囊（带敏感标题/正文哨兵）-> Alice 收到事件，但总线上绝不含标题与正文；Bob 收 0 条
        let canary_title = "SECRET_TITLE_CANARY_991";
        let canary_body = "SECRET_BODY_CANARY_992";
        let cap = client
            .post(format!("{base}/api/capsules"))
            .bearer_auth(&tok_admin)
            .json(&json!({
                "to_user": "alice",
                "project_id": "pa",
                "title": canary_title,
                "body": canary_body
            }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let cap_id = cap["capsule"]["id"].as_str().unwrap().to_string();

        let ev_a = tokio::time::timeout(Duration::from_secs(1), read_sse_frame(&mut resp_alice, &mut buf_alice))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ev_a.event, "event");
        assert_eq!(ev_a.data["project_id"], "pa");
        assert_eq!(ev_a.data["short_code"], "#H-1");
        assert_eq!(ev_a.data["body"], "");
        let wire_str = ev_a.data.to_string();
        assert!(!wire_str.contains(canary_title), "SSE 不得泄漏胶囊标题: {wire_str}");
        assert!(!wire_str.contains(canary_body), "SSE 不得泄漏胶囊正文: {wire_str}");

        // 评论同样不上正文
        let canary_reply = "SECRET_REPLY_CANARY_993";
        let _ = client
            .post(format!("{base}/api/capsules/{cap_id}/comments"))
            .bearer_auth(&tok_admin)
            .json(&json!({ "body": canary_reply }))
            .send()
            .await
            .unwrap();
        let ev_c = tokio::time::timeout(Duration::from_secs(1), read_sse_frame(&mut resp_alice, &mut buf_alice))
            .await
            .unwrap()
            .unwrap();
        assert!(!ev_c.data.to_string().contains(canary_reply), "SSE 不得泄漏回复正文");

        // Bob 非项目成员：在 250ms 内收到 0 条胶囊事件
        assert!(
            tokio::time::timeout(Duration::from_millis(250), read_sse_frame(&mut resp_bob, &mut buf_bob))
                .await
                .is_err()
        );

        // 2. 撤除 Alice 的项目 A 权限 -> 立即失效：后续池事件实时收 0 条，重连回填也收 0 条
        let del = client
            .delete(format!("{base}/api/projects/pa/members/alice"))
            .bearer_auth(&tok_admin)
            .send()
            .await
            .unwrap();
        assert_eq!(del.status(), reqwest::StatusCode::OK);
        // 消耗 projects.updated 信号
        let _ = tokio::time::timeout(Duration::from_millis(300), read_sse_frame(&mut resp_alice, &mut buf_alice)).await;

        // 撤权后在项目 A 新建待认领池胶囊 -> Alice 应收到 0 条 capsules.updated
        let _ = client
            .post(format!("{base}/api/capsules"))
            .bearer_auth(&tok_admin)
            .json(&json!({
                "project_id": "pa",
                "title": "撤权后新池任务",
                "body": "不可见"
            }))
            .send()
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(250), read_sse_frame(&mut resp_alice, &mut buf_alice))
                .await
                .is_err(),
            "撤权后成员不应再收到项目 A 的胶囊广播"
        );

        // 重连回填 after=0 -> 已撤权项目 A 的历史胶囊事件也全部被过滤（0 条）
        let mut resp_re = client
            .get(format!("{base}/api/stream?after=0"))
            .bearer_auth(&tok_alice)
            .send()
            .await
            .unwrap();
        let mut buf_re = String::new();
        let first = tokio::time::timeout(Duration::from_secs(2), read_sse_frame(&mut resp_re, &mut buf_re))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.event, "ready", "撤权后重连回填不应下发已无权项目的胶囊事件");

        server.abort();
    }
}

#[cfg(test)]
#[test]
fn store_signals_reach_members_only() {
    let h = Hub::open(std::path::Path::new(":memory:")).unwrap();
    let db = h.db();
    db.execute_batch(
        "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('p','p','甲','team','a',1,1);
         INSERT INTO users VALUES ('a','a','a','x','member',0,NULL);
         INSERT INTO hub_project_members VALUES ('p','a','developer',1);",
    )
    .unwrap();
    let ids = ["p".to_string()];
    assert_eq!(filter_authorized_projects(&db, "b", "kb.updated", &ids).len(), 1);
    assert!(filter_authorized_projects(&db, "b", "store.updated", &ids).is_empty());
    assert_eq!(filter_authorized_projects(&db, "a", "store.updated", &ids).len(), 1);
}
