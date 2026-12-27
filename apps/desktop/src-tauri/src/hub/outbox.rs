use super::*;
use devpulse_core::ids::new_id;
use devpulse_core::replica::{ReplicaSyncState, SignedReplicaEvent};

fn signed_outbox_key(sid: &str) -> String {
    format!("replica_signed_outbox:{sid}")
}

fn sync_state_key(sid: &str) -> String {
    format!("replica_sync_state:{sid}")
}

/// 读取客户端针对指定团队空间的三态同步状态（`Online` / `Degraded` / `Rebinding`）。
#[allow(dead_code)]
pub fn get_replica_sync_state(store: &Store, sid: &str) -> ReplicaSyncState {
    store
        .meta_get(&sync_state_key(sid))
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(ReplicaSyncState::Online)
}

/// 切换客户端三态同步状态（Hub 不可达平滑降级为 `Degraded`，重绑期为 `Rebinding`）。
#[allow(dead_code)]
pub fn set_replica_sync_state(
    store: &mut Store,
    sid: &str,
    state: ReplicaSyncState,
) -> Result<(), String> {
    let raw = serde_json::to_string(&state).map_err(|e| e.to_string())?;
    store
        .meta_set(&sync_state_key(sid), Some(&raw))
        .map_err(|e| e.to_string())
}

/// 离线降级期将已签名事件入队 `pending_signed_outbox`（按 `event_hash` 去重，保持因果顺序）。
#[allow(dead_code)]
pub fn enqueue_signed_replica_event(
    store: &mut Store,
    sid: &str,
    event: &SignedReplicaEvent,
) -> Result<(), String> {
    let key = signed_outbox_key(sid);
    let mut rows = list_signed_replica_outbox(store, sid)?;
    if !rows.iter().any(|e| e.event_hash == event.event_hash) {
        rows.push(event.clone());
    }
    let raw = serde_json::to_string(&rows).map_err(|e| e.to_string())?;
    store.meta_set(&key, Some(&raw)).map_err(|e| e.to_string())
}

/// 读取待补推的离线签名事件列表。
#[allow(dead_code)]
pub fn list_signed_replica_outbox(
    store: &Store,
    sid: &str,
) -> Result<Vec<SignedReplicaEvent>, String> {
    let raw = store
        .meta_get(&signed_outbox_key(sid))
        .map_err(|e| e.to_string())?;
    serde_json::from_str(raw.as_deref().unwrap_or("[]")).map_err(|e| e.to_string())
}

/// 补推获 Hub 签发回执后按 `event_hash` 移除已确认条目。
#[allow(dead_code)]
pub fn ack_signed_replica_outbox(
    store: &mut Store,
    sid: &str,
    acked_hashes: &[String],
) -> Result<(), String> {
    let key = signed_outbox_key(sid);
    let mut rows = list_signed_replica_outbox(store, sid)?;
    rows.retain(|e| !acked_hashes.iter().any(|h| h == &e.event_hash));
    let raw = serde_json::to_string(&rows).map_err(|e| e.to_string())?;
    store
        .meta_set(&key, (!rows.is_empty()).then_some(raw.as_str()))
        .map_err(|e| e.to_string())
}

fn scope(store: &Store, sid: &str) -> Result<String, String> {
    let actor: Value = serde_json::from_str(
        &store
            .meta_get(&user_meta_key(sid))
            .map_err(|e| e.to_string())?
            .ok_or("请重新登录团队")?,
    )
    .map_err(|e| e.to_string())?;
    let uid = actor["id"].as_str().ok_or("缺少成员编号")?;
    Ok(format!("capsule_outbox:{sid}:{uid}"))
}

fn read(store: &Store, key: &str) -> Result<Vec<Value>, String> {
    let raw = store.meta_get(key).map_err(|e| e.to_string())?;
    serde_json::from_str(raw.as_deref().unwrap_or("[]")).map_err(|e| e.to_string())
}

fn change(store: &mut Store, key: &str, f: impl FnOnce(&mut Vec<Value>)) -> Result<(), String> {
    let mut rows = read(store, key)?;
    f(&mut rows);
    let raw = serde_json::to_string(&rows).map_err(|e| e.to_string())?;
    store
        .meta_set(key, (!rows.is_empty()).then_some(raw.as_str()))
        .map_err(|e| e.to_string())
}

impl HubClient {
    pub async fn submit(
        &self,
        engine: &Engine,
        sid: &str,
        token: &str,
        mut body: Value,
    ) -> Result<Value, String> {
        if !body.is_object() {
            return Err("无效胶囊".into());
        }
        sanitize_payload(&mut body);
        body["request_id"] = json!(new_id());
        let key = {
            let mut s = engine.store().lock().unwrap();
            if self.token_for(&s, sid)?.is_none_or(|(_, t)| t != token) {
                return Err(EXPIRED.into());
            }
            let key = scope(&s, sid)?;
            change(&mut s, &key, |q| q.push(body.clone()))?;
            key
        };
        self.deliver(engine, sid, &key, &body, true).await
    }

    async fn deliver(
        &self,
        engine: &Engine,
        sid: &str,
        key: &str,
        body: &Value,
        initial: bool,
    ) -> Result<Value, String> {
        let (url, token) = {
            let s = engine.store().lock().unwrap();
            if scope(&s, sid)? != key {
                return Err("团队账号已切换".into());
            }
            self.token_for(&s, sid)?.ok_or(EXPIRED)?
        };
        let pending = json!({"queued":true});
        if let Err(e) = self.handshake(&url).await {
            if e.contains("升级") || e.contains("检查团队中心地址") {
                return Err(format!("{e}，胶囊已排队"));
            }
            return Ok(pending);
        }
        let Ok(resp) = self
            .http
            .post(format!("{url}/api/capsules"))
            .header(protocol::HEADER, protocol::CURRENT)
            .bearer_auth(token)
            .json(body)
            .send()
            .await
        else {
            return Ok(pending);
        };
        let status = resp.status();
        if status.as_u16() == 401 {
            return Err(EXPIRED.into());
        }
        if status.is_server_error() || matches!(status.as_u16(), 408 | 429) {
            return Ok(pending);
        }
        let result = parse(resp).await;
        if status.is_success()
            && !result
                .as_ref()
                .is_ok_and(|v| v["capsule"]["id"].is_string())
        {
            return Ok(pending);
        }
        let mut s = engine.store().lock().unwrap();
        change(&mut s, key, |q| {
            if result.is_err() && !initial {
                if let Some(row) = q.iter_mut().find(|r| r["request_id"] == body["request_id"]) {
                    row["failed_status"] = json!(status.as_u16());
                }
            } else {
                q.retain(|r| r["request_id"] != body["request_id"]);
            }
        })?;
        result
    }

    pub(super) async fn replay(&self, engine: &Engine, sid: &str) -> Result<(), String> {
        let (key, rows) = {
            let s = engine.store().lock().unwrap();
            let key = scope(&s, sid)?;
            let rows = read(&s, &key)?;
            (key, rows)
        };
        for row in rows.iter().filter(|r| r["failed_status"].is_null()) {
            match self.deliver(engine, sid, &key, row, false).await {
                Ok(v) if v["queued"] == true => break,
                Err(e) if e == EXPIRED || e.contains("升级") => break,
                _ => {}
            }
        }
        Ok(())
    }
}

#[tauri::command]
pub fn capsule_queue(
    st: tauri::State<'_, crate::AppState>,
    space_id: String,
    discard: Option<String>,
) -> Result<Vec<Value>, String> {
    let mut s = crate::store(&st);
    let key = scope(&s, &space_id)?;
    if let Some(id) = discard {
        change(&mut s, &key, |q| {
            q.retain(|r| r["request_id"] != id || r["failed_status"].is_null())
        })?;
    }
    Ok(read(&s, &key)?
        .into_iter()
        .map(|r| json!({"id":r["request_id"],"title":r["title"],"status":r["failed_status"]}))
        .collect())
}

#[test]
fn persists_across_restart_and_isolates_members() {
    let path = std::env::temp_dir().join(new_id());
    let mut s = Store::open(&path).unwrap();
    s.meta_set(&user_meta_key("s"), Some(r#"{"id":"one"}"#))
        .unwrap();
    let key = scope(&s, "s").unwrap();
    change(&mut s, &key, |q| q.push(json!({"request_id":"stable"}))).unwrap();
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(read(&s, &key).unwrap()[0]["request_id"], "stable");
    s.meta_set(&user_meta_key("s"), Some(r#"{"id":"two"}"#))
        .unwrap();
    assert!(read(&s, &scope(&s, "s").unwrap()).unwrap().is_empty());
    change(&mut s, &key, Vec::clear).unwrap();
    assert!(s.meta_get(&key).unwrap().is_none());
    drop(s);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn retry_after_unavailable_reuses_key_until_ack() {
    let dir = std::env::temp_dir().join(new_id());
    std::fs::create_dir_all(&dir).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let hub = HubClient::new(Arc::new(SecretVault::new(&dir)));
    let mut store = Store::open_in_memory().unwrap();
    let sid = store.upsert_team_space(&url, Some("t"), "team").unwrap().id;
    hub.set_session(
        &mut store,
        &sid,
        Some(&url),
        Some("tok"),
        Some(&json!({"id":"sender"})),
    )
    .unwrap();
    let key = scope(&store, &sid).unwrap();
    let engine = Engine::new(Arc::new(Mutex::new(store)), dir.clone(), Arc::new(|_| {}));
    let server = async {
        let mut seen = None;
        for (status, body) in [
            ("200 OK", HEALTH),
            ("503 Unavailable", "{}"),
            ("200 OK", r#"{"capsule":{"id":"saved"}}"#),
        ] {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut buf = [0; 2048];
            loop {
                let n = sock.read(&mut buf).await.unwrap();
                assert!(n > 0);
                raw.extend_from_slice(&buf[..n]);
                let req = String::from_utf8_lossy(&raw);
                let Some((head, payload)) = req.split_once("\r\n\r\n") else {
                    continue;
                };
                if head.starts_with("GET /api/health") {
                    assert!(!head.contains("tok"));
                    break;
                }
                let Ok(v) = serde_json::from_str::<Value>(payload) else {
                    continue;
                };
                let id = v["request_id"].as_str().unwrap().to_owned();
                if let Some(first) = seen.replace(id.clone()) {
                    assert_eq!(first, id);
                }
                break;
            }
            sock.write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        }
    };
    let client = async {
        let v = hub
            .submit(&engine, &sid, "tok", json!({"title":"hello"}))
            .await
            .unwrap();
        assert_eq!(v["queued"], true);
        assert_eq!(
            read(&engine.store().lock().unwrap(), &key).unwrap().len(),
            1
        );
        hub.replay(&engine, &sid).await.unwrap();
        assert!(
            read(&engine.store().lock().unwrap(), &key)
                .unwrap()
                .is_empty()
        );
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(client, server)
    })
    .await
    .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}
