//! Mailboxes are owner-scoped, including for administrators. No business JSON
//! crosses this boundary. Only canonical, signed wire frames are persisted.
use super::*;
use axum::extract::Path as Route;
use devpulse_core::bot::Frame;
pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS hub_private_bots(
 id TEXT PRIMARY KEY,owner_user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
 owner_key TEXT NOT NULL,peer TEXT,ticket_hash TEXT UNIQUE,expires INTEGER NOT NULL,token_hash TEXT UNIQUE,next_hash TEXT);
CREATE INDEX IF NOT EXISTS private_owner ON hub_private_bots(owner_user_id);
CREATE TABLE IF NOT EXISTS hub_bot_envelopes(
 seq INTEGER PRIMARY KEY AUTOINCREMENT,bot_id TEXT NOT NULL REFERENCES hub_private_bots(id) ON DELETE CASCADE,
 request TEXT NOT NULL,direction TEXT NOT NULL CHECK(direction IN ('from_bot','to_bot')),
 e2ee_sealed BLOB NOT NULL CHECK(typeof(e2ee_sealed)='blob' AND length(e2ee_sealed)>16),
 expires INTEGER NOT NULL, UNIQUE(bot_id,request,direction));
CREATE INDEX IF NOT EXISTS bot_expiry ON hub_bot_envelopes(expires);
"#;
fn hidden() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "Not Found".into())
}
fn check(ok: bool) -> Result<(), ApiError> {
    if ok { Ok(()) } else { Err(hidden()) }
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str, ApiError> {
    v[k].as_str().ok_or_else(hidden)
}
fn valid(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit())
}
pub async fn route(
    State(h): State<Hub>,
    Route(action): Route<String>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Response, ApiError> {
    let token = bearer(&headers).map_err(|_| hidden())?;
    let owner = if action.starts_with("bridge/") {
        Some(h.auth(&headers).map_err(|_| hidden())?.id)
    } else {
        None
    };
    let db = h.db();
    ensure_open(&db)?;
    let tx = db.unchecked_transaction().map_err(|_| hidden())?;
    let now = devpulse_core::ids::now_ms();
    let bot = field(&v, "bot")?;
    check(uuid::Uuid::parse_str(bot).is_ok())?;
    let mut notify = None;
    let result = if let Some(uid) = owner {
        if action == "bridge/register" {
            let key = field(&v, "owner_key")?;
            let ticket = field(&v, "ticket_hash")?;
            check(valid(key, 128) && valid(ticket, 64))?;
            tx.execute("INSERT INTO hub_private_bots(id,owner_user_id,owner_key,ticket_hash,expires) VALUES(?,?,?,?,?)",params![bot,uid,key,ticket,now+900000]).map_err(|_|hidden())?;
            json!({})
        } else {
            let (key, peer): (String, Option<String>) = tx
                .query_row(
                    "SELECT owner_key,peer FROM hub_private_bots WHERE id=? AND owner_user_id=?",
                    params![bot, uid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map_err(|_| hidden())?;
            match action.as_str() {
                "bridge/revoke" => {
                    tx.execute(
                        "DELETE FROM hub_private_bots WHERE id=? AND owner_user_id=?",
                        params![bot, uid],
                    )
                    .map_err(|_| hidden())?;
                    json!({})
                }
                "bridge/pull" => {
                    let mut st=tx.prepare("SELECT e2ee_sealed FROM hub_bot_envelopes e WHERE bot_id=? AND direction='from_bot' AND expires>? AND NOT EXISTS(SELECT 1 FROM hub_bot_envelopes a WHERE a.bot_id=e.bot_id AND a.request=e.request AND a.direction='to_bot') ORDER BY seq LIMIT 8").map_err(|_|hidden())?;
                    let mut list = Vec::new();
                    for r in st
                        .query_map(params![bot, now], |r| r.get::<_, Vec<u8>>(0))
                        .map_err(|_| hidden())?
                    {
                        list.push(
                            serde_json::from_slice::<Frame>(&r.map_err(|_| hidden())?)
                                .map_err(|_| hidden())?,
                        );
                    }
                    json!({"frames":list})
                }
                "bridge/reply" => {
                    let f: Frame =
                        serde_json::from_value(v["frame"].clone()).map_err(|_| hidden())?;
                    f.verify(&key, 300000).map_err(|_| hidden())?;
                    check(f.bot == bot && f.op == "reply" && Some(&f.recipient) == peer.as_ref())?;
                    if let Some(d) = v["next_hash"].as_str() {
                        check(valid(d, 64))?;
                        tx.execute(
                            "UPDATE hub_private_bots SET next_hash=? WHERE id=?",
                            params![d, bot],
                        )?;
                    }
                    let request = field(&v, "request")?;
                    check(tx.execute("INSERT OR IGNORE INTO hub_bot_envelopes(bot_id,request,direction,e2ee_sealed,expires) SELECT bot_id,request,'to_bot',?,expires FROM hub_bot_envelopes WHERE bot_id=? AND request=? AND direction='from_bot' AND expires>?",params![serde_json::to_vec(&f).unwrap(),bot,request,now]).map_err(|_|hidden())?==1)?;
                    json!({})
                }
                _ => return Err(hidden()),
            }
        }
    } else {
        let (uid,key,peer,ticket,expires,digest):(String,String,Option<String>,Option<String>,i64,Option<String>)=tx.query_row("SELECT owner_user_id,owner_key,peer,ticket_hash,expires,token_hash FROM hub_private_bots WHERE id=? AND owner_user_id NOT IN (SELECT user_id FROM disabled_users)",[bot],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).map_err(|_|hidden())?;
        if action == "received" {
            check(digest == Some(sha(token)))?;
            let request = field(&v, "request")?;
            check(tx.execute("DELETE FROM hub_bot_envelopes WHERE bot_id=? AND request=? AND direction='to_bot'",params![bot, request])? == 1)?;
            tx.execute(
                "DELETE FROM hub_bot_envelopes WHERE bot_id=? AND request=?",
                params![bot, request],
            )?;
            json!({})
        } else if action == "result" {
            check(digest == Some(sha(token)))?;
            let request = field(&v, "request")?;
            let raw:Option<Vec<u8>>=tx.query_row("SELECT e2ee_sealed FROM hub_bot_envelopes WHERE bot_id=? AND request=? AND direction='to_bot' AND expires>?",params![bot,request,now],|r|r.get(0)).optional().map_err(|_|hidden())?;
            if let Some(bytes) = raw {
                serde_json::from_slice::<Value>(&bytes).map_err(|_| hidden())?
            } else {
                check(tx.prepare("SELECT 1 FROM hub_bot_envelopes WHERE bot_id=? AND request=? AND expires>?").map_err(|_|hidden())?.exists(params![bot,request,now]).map_err(|_|hidden())?)?;
                return Ok(StatusCode::ACCEPTED.into_response());
            }
        } else {
            let f: Frame = serde_json::from_value(v.clone()).map_err(|_| hidden())?;
            check(f.op == action && f.recipient == key)?;
            if action == "pair/claim" {
                check(expires > now && ticket == Some(sha(token)) && peer.is_none())?;
                f.verify(&f.sender, 300000).map_err(|_| hidden())?;
                let token_hash = headers
                    .get("x-bot-token-hash")
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(hidden)?;
                check(valid(token_hash, 64))?;
                tx.execute(
                    "UPDATE hub_private_bots SET peer=?,ticket_hash=NULL,token_hash=? WHERE id=?",
                    params![f.sender, token_hash, bot],
                )
                .map_err(|_| hidden())?;
            } else {
                check(action == "rpc")?;
                if digest != Some(sha(token)) {
                    check(tx.execute("UPDATE hub_private_bots SET token_hash=next_hash,next_hash=NULL WHERE id=? AND next_hash=?",params![bot,sha(token)])?==1)?;
                }
                f.verify(&peer.ok_or_else(hidden)?, 300000)
                    .map_err(|_| hidden())?;
            }
            let size:i64=tx.query_row("SELECT coalesce(sum(length(e2ee_sealed)),0) FROM hub_bot_envelopes WHERE bot_id=? AND expires>?",params![bot,now],|r|r.get(0)).map_err(|_|hidden())?;
            check(size < 64 * 1024 * 1024)?;
            tx.execute("INSERT INTO hub_bot_envelopes(bot_id,request,direction,e2ee_sealed,expires) VALUES(?,?,'from_bot',?,?)",params![bot,f.id,serde_json::to_vec(&f).unwrap(),now+86400000]).map_err(|_|hidden())?;
            notify = Some((uid, tx.last_insert_rowid()));
            json!({})
        }
    };
    tx.execute("DELETE FROM hub_bot_envelopes WHERE expires<=?", [now])
        .map_err(|_| hidden())?;
    tx.execute(
        "DELETE FROM hub_private_bots WHERE peer IS NULL AND expires<=?",
        [now],
    )
    .map_err(|_| hidden())?;
    tx.commit().map_err(|_| hidden())?;
    if let Some((uid, seq)) = notify {
        h.stream.notify_private_bot(uid, seq);
        Ok(StatusCode::ACCEPTED.into_response())
    } else {
        Ok(Json(result).into_response())
    }
}
#[tokio::test]
async fn private_mailbox() {
    use devpulse_core::{bot::Identity, ids::new_id};
    let h = Hub::open(std::path::Path::new(":memory:")).unwrap();
    let auth = |id: &str, role: &str| {
        let db = h.db();
        db.execute(
            "INSERT INTO users VALUES (?1,?1,?1,'hash',?2,0,NULL)",
            params![id, role],
        )
        .unwrap();
        h.issue_token(&db, id, None).unwrap()
    };
    let own = auth("owner", "member");
    let admin = auth("admin", "admin");
    let other = auth("other", "member");
    let headers = |t: &str| {
        let mut h = HeaderMap::new();
        h.insert("authorization", format!("Bearer {t}").parse().unwrap());
        h
    };
    let id = new_id();
    let key = Identity::generate().unwrap();
    let peer = Identity::generate().unwrap();
    let call = |op: &str, t: &str, v: Value| {
        route(State(h.clone()), Route(op.into()), headers(t), Json(v))
    };
    call(
        "bridge/register",
        &own,
        json!({"bot":id,"owner_key":key.public(),"ticket_hash":sha("ticket")}),
    )
    .await
    .unwrap();
    let f = peer
        .seal(
            &id,
            &key.public(),
            "pair/claim",
            &json!({"profile":"private-name"}),
        )
        .unwrap();
    let mut hd = headers("ticket");
    hd.insert("x-bot-token-hash", sha("bot").parse().unwrap());
    assert_eq!(
        route(
            State(h.clone()),
            Route("pair/claim".into()),
            hd,
            Json(json!(f))
        )
        .await
        .unwrap()
        .status(),
        StatusCode::ACCEPTED
    );
    for tok in [&admin, &other] {
        for op in ["bridge/pull", "bridge/revoke", "bridge/reply"] {
            assert_eq!(
                call(op, tok, json!({"bot":id})).await.unwrap_err().0,
                StatusCode::NOT_FOUND
            );
        }
    }
    let backup = snapshots(&h.db()).unwrap();
    assert_eq!(backup[0].1, vec!["owner"]);
    let recovered = Hub::open(std::path::Path::new(":memory:")).unwrap();
    recovered
        .db()
        .execute(
            "INSERT INTO users VALUES('owner','owner','owner','hash','member',0,NULL)",
            [],
        )
        .unwrap();
    restore(&recovered.db(), &backup[0].2).unwrap();
    let bytes: Vec<u8> = recovered
        .db()
        .query_row("SELECT e2ee_sealed FROM hub_bot_envelopes", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("private-name"));
    let got: Frame = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        key.open(&got, &peer.public(), 300000).unwrap()["profile"],
        "private-name"
    );
    let reply = key
        .seal(&id, &peer.public(), "reply", &json!({"request":f.id}))
        .unwrap();
    call(
        "bridge/reply",
        &own,
        json!({"bot":id,"request":f.id,"frame":reply,"next_hash":sha("rotated")}),
    )
    .await
    .unwrap();
    assert_eq!(
        call("result", "bot", json!({"bot":id,"request":f.id}))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let rpc = peer
        .seal(&id, &key.public(), "rpc", &json!({"text":"secret phrase"}))
        .unwrap();
    assert_eq!(
        call("rpc", "rotated", json!(rpc)).await.unwrap().status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        call("rpc", "rotated", json!(rpc)).await.unwrap_err().0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call("result", "bot", json!({"bot":id,"request":f.id}))
            .await
            .unwrap_err()
            .0,
        StatusCode::NOT_FOUND
    );
    call("received", "rotated", json!({"bot":id,"request":f.id}))
        .await
        .unwrap();
    assert_eq!(
        call("result", "rotated", json!({"bot":id,"request":f.id}))
            .await
            .unwrap_err()
            .0,
        StatusCode::NOT_FOUND
    );
    call("bridge/revoke", &own, json!({"bot":id}))
        .await
        .unwrap();
    assert_eq!(
        call("result", "bot", json!({"bot":id,"request":f.id}))
            .await
            .unwrap_err()
            .0,
        StatusCode::NOT_FOUND
    );
}

// Reuse per-device CEK wrapping for the owner's devices. Even after disaster
// recovery the inner frames still need the original endpoint keychain.
pub fn snapshots(db: &Connection) -> Result<Vec<(String, Vec<String>, Value)>, ApiError> {
    let mut out = Vec::new();
    let mut st=db.prepare("SELECT id,owner_user_id,owner_key,peer,token_hash FROM hub_private_bots WHERE peer IS NOT NULL ORDER BY id")?;
    for row in st.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    })? {
        let (bot, owner, key, peer, digest) = row?;
        let mut pending = Vec::new();
        let mut q=db.prepare("SELECT request,direction,e2ee_sealed,expires FROM hub_bot_envelopes WHERE bot_id=? AND expires>? ORDER BY seq")?;
        for record in q.query_map(params![bot, now_ms()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Vec<u8>>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })? {
            let (request, direction, bytes, expires) = record?;
            let frame = serde_json::from_slice::<Frame>(&bytes).map_err(|_| hidden())?;
            pending.push(
                json!({"request":request,"direction":direction,"frame":frame,"expires":expires}),
            );
        }
        out.push((format!("bot:{bot}"),vec![owner.clone()],json!({"kind":"l2_private_bot","bot":bot,"owner":owner,"key":key,"peer":peer,"digest":digest,"pending":pending})));
    }
    Ok(out)
}
pub fn restore(db: &Connection, v: &Value) -> Result<(), ApiError> {
    let bot = field(v, "bot")?;
    let owner = field(v, "owner")?;
    let key = field(v, "key")?;
    let peer = field(v, "peer")?;
    let digest = field(v, "digest")?;
    check(
        uuid::Uuid::parse_str(bot).is_ok()
            && valid(key, 128)
            && valid(peer, 128)
            && valid(digest, 64),
    )?;
    db.execute("INSERT INTO hub_private_bots(id,owner_user_id,owner_key,peer,token_hash,expires) VALUES(?,?,?,?,?,0)",params![bot,owner,key,peer,digest])?;
    for item in v["pending"].as_array().ok_or_else(hidden)? {
        let expires = item["expires"].as_i64().ok_or_else(hidden)?;
        if expires <= now_ms() {
            continue;
        }
        let f: Frame = serde_json::from_value(item["frame"].clone()).map_err(|_| hidden())?;
        let direction = field(item, "direction")?;
        let req = field(item, "request")?;
        let (from, to) = if direction == "from_bot" {
            check(f.id == req && matches!(f.op.as_str(), "pair/claim" | "rpc"))?;
            (peer, key)
        } else {
            check(direction == "to_bot" && f.op == "reply")?;
            (key, peer)
        };
        check(f.bot == bot && f.recipient == to)?;
        f.verify(from, 86_700_000).map_err(|_| hidden())?;
        db.execute("INSERT INTO hub_bot_envelopes(bot_id,request,direction,e2ee_sealed,expires) VALUES(?,?,?,?,?)",params![bot,req,direction,serde_json::to_vec(&f).unwrap(),expires])?;
    }
    Ok(())
}
