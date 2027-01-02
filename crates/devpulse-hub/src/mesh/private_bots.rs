//! Mailboxes are owner-scoped, including for administrators. No business JSON
//! crosses this boundary. Only canonical, signed wire frames are persisted.
use super::*;
use axum::extract::Path as Route;
use devpulse_core::bot::{Frame, fingerprint, hmac_sha256_hex, normalize_device_slug, sas};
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

pub const SCHEMA_V2: &str = r#"
CREATE TABLE IF NOT EXISTS hub_owner_devices(
 owner_user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
 device_id TEXT NOT NULL,
 device_slug TEXT NOT NULL,
 os TEXT NOT NULL DEFAULT '',
 device_pub_key TEXT NOT NULL,
 last_seen_at INTEGER NOT NULL,
 PRIMARY KEY(owner_user_id, device_id)
);
CREATE TABLE IF NOT EXISTS hub_account_bots(
 id TEXT PRIMARY KEY,
 owner_user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
 creator_device_id TEXT NOT NULL,
 creator_device_pub TEXT NOT NULL,
 bot_pub_key TEXT,
 bot_name TEXT NOT NULL DEFAULT '',
 ticket_hash TEXT UNIQUE,
 last_claimed_ticket_hash TEXT,
 expires INTEGER NOT NULL,
 token_hash TEXT UNIQUE,
 next_hash TEXT,
 confirmed INTEGER NOT NULL DEFAULT 0,
 created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_hub_account_bots_owner ON hub_account_bots(owner_user_id);
CREATE TABLE IF NOT EXISTS hub_bot_device_grants(
 bot_id TEXT NOT NULL REFERENCES hub_account_bots(id) ON DELETE CASCADE,
 device_id TEXT NOT NULL,
 device_pub_key TEXT NOT NULL,
 grant_version INTEGER NOT NULL DEFAULT 1,
 sealed_catalog BLOB NOT NULL CHECK(typeof(sealed_catalog)='blob' AND length(sealed_catalog)>16),
 updated_at INTEGER NOT NULL,
 PRIMARY KEY(bot_id, device_id)
);
CREATE TABLE IF NOT EXISTS hub_bot_mailbox(
 seq INTEGER PRIMARY KEY AUTOINCREMENT,
 bot_id TEXT NOT NULL REFERENCES hub_account_bots(id) ON DELETE CASCADE,
 device_id TEXT NOT NULL,
 direction TEXT NOT NULL CHECK(direction IN ('to_bot','to_device')),
 msg_id TEXT NOT NULL,
 ring TEXT NOT NULL DEFAULT '',
 e2ee_frame BLOB NOT NULL CHECK(typeof(e2ee_frame)='blob' AND length(e2ee_frame)>16),
 state TEXT NOT NULL DEFAULT 'waiting' CHECK(state IN ('waiting','taken','handled','held','refused','expired')),
 taken_until INTEGER,
 delivery_count INTEGER NOT NULL DEFAULT 0,
 ack_note TEXT,
 created_at INTEGER NOT NULL,
 updated_at INTEGER NOT NULL,
 expires_at INTEGER NOT NULL,
 UNIQUE(bot_id, msg_id, direction)
);
CREATE INDEX IF NOT EXISTS idx_hub_bot_mailbox_pull ON hub_bot_mailbox(bot_id, direction, device_id, state, seq);
CREATE INDEX IF NOT EXISTS idx_hub_bot_mailbox_exp ON hub_bot_mailbox(expires_at);
CREATE TABLE IF NOT EXISTS hub_bot_wakes(
 bot_id TEXT NOT NULL REFERENCES hub_account_bots(id) ON DELETE CASCADE,
 as_role TEXT NOT NULL DEFAULT '',
 webhook_url_enc TEXT NOT NULL,
 hmac_secret_enc TEXT NOT NULL,
 auth_header_enc TEXT,
 allow_private INTEGER NOT NULL DEFAULT 0,
 state TEXT NOT NULL DEFAULT 'active',
 last_status INTEGER,
 last_error TEXT,
 last_ring_at INTEGER,
 updated_at INTEGER NOT NULL,
 PRIMARY KEY(bot_id, as_role)
);
CREATE TABLE IF NOT EXISTS hub_bot_wake_history(
 id TEXT PRIMARY KEY,
 bot_id TEXT NOT NULL REFERENCES hub_account_bots(id) ON DELETE CASCADE,
 as_role TEXT NOT NULL DEFAULT '',
 intent TEXT NOT NULL,
 status_code INTEGER,
 latency_ms INTEGER,
 ok INTEGER NOT NULL,
 error TEXT,
 created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_hub_bot_wake_history ON hub_bot_wake_history(bot_id, created_at);
CREATE TABLE IF NOT EXISTS hub_wake_retries(
 ticket TEXT PRIMARY KEY,
 failed INTEGER NOT NULL,
 next_at INTEGER NOT NULL
);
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
    // 同时备份账号级 v2 私人 Bot 及其多设备授权目录卡（零明文 E2EE 帧）
    let mut st2 = db.prepare(
        "SELECT id,owner_user_id,creator_device_id,creator_device_pub,bot_pub_key,bot_name,token_hash,confirmed,created_at
         FROM hub_account_bots WHERE bot_pub_key IS NOT NULL AND token_hash IS NOT NULL ORDER BY id",
    )?;
    for row in st2.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, i64>(7)?,
            r.get::<_, i64>(8)?,
        ))
    })? {
        let (bot, owner, cdev, cpub, bpub, bname, digest, confirmed, created_at) = row?;
        let mut grants = Vec::new();
        let mut gq = db.prepare(
            "SELECT g.device_id,COALESCE(d.device_slug,''),COALESCE(d.os,''),g.device_pub_key,g.grant_version,g.sealed_catalog,g.updated_at
             FROM hub_bot_device_grants g
             LEFT JOIN hub_owner_devices d ON d.owner_user_id=?1 AND d.device_id=g.device_id
             WHERE g.bot_id=?2 ORDER BY g.device_id",
        )?;
        for grow in gq.query_map(params![owner, bot], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, Vec<u8>>(5)?,
                r.get::<_, i64>(6)?,
            ))
        })? {
            let (did, slug, os, dpub, gv, bytes, updated_at) = grow?;
            let catalog = serde_json::from_slice::<Frame>(&bytes).map_err(|_| hidden())?;
            grants.push(json!({
                "device_id": did,
                "device_slug": slug,
                "os": os,
                "device_pub_key": dpub,
                "grant_version": gv,
                "sealed_catalog": catalog,
                "updated_at": updated_at
            }));
        }
        out.push((
            format!("botv2:{bot}"),
            vec![owner.clone()],
            json!({
                "kind": "l2_private_bot_v2",
                "bot": bot,
                "owner": owner,
                "creator_device_id": cdev,
                "creator_device_pub": cpub,
                "bot_pub_key": bpub,
                "bot_name": bname,
                "digest": digest,
                "confirmed": confirmed,
                "created_at": created_at,
                "grants": grants
            }),
        ));
    }
    Ok(out)
}
pub fn restore(db: &Connection, v: &Value) -> Result<(), ApiError> {
    if v["kind"].as_str() == Some("l2_private_bot_v2") {
        let bot = field(v, "bot")?;
        let owner = field(v, "owner")?;
        let cdev = field(v, "creator_device_id")?;
        let cpub = field(v, "creator_device_pub")?;
        let bpub = field(v, "bot_pub_key")?;
        let bname = v["bot_name"].as_str().unwrap_or("");
        let digest = field(v, "digest")?;
        let confirmed = v["confirmed"].as_i64().unwrap_or(1);
        let created_at = v["created_at"].as_i64().unwrap_or_else(now_ms);
        check(
            uuid::Uuid::parse_str(bot).is_ok()
                && valid(cpub, 128)
                && valid(bpub, 128)
                && valid(digest, 64),
        )?;
        db.execute(
            "INSERT OR IGNORE INTO hub_account_bots(id,owner_user_id,creator_device_id,creator_device_pub,bot_pub_key,bot_name,token_hash,expires,confirmed,created_at) VALUES(?,?,?,?,?,?,?,0,?,?)",
            params![bot, owner, cdev, cpub, bpub, bname, digest, confirmed, created_at],
        )?;
        if let Some(grants) = v["grants"].as_array() {
            for g in grants {
                let did = field(g, "device_id")?;
                let slug = g["device_slug"].as_str().unwrap_or("device");
                let os = g["os"].as_str().unwrap_or("");
                let dpub = field(g, "device_pub_key")?;
                let gv = g["grant_version"].as_i64().unwrap_or(1);
                let updated_at = g["updated_at"].as_i64().unwrap_or_else(now_ms);
                let cat: Frame = serde_json::from_value(g["sealed_catalog"].clone()).map_err(|_| hidden())?;
                check(valid(dpub, 128) && cat.bot == bot && cat.recipient == bpub)?;
                cat.verify(dpub, 365 * 86_400_000).map_err(|_| hidden())?;
                db.execute(
                    "INSERT OR IGNORE INTO hub_owner_devices(owner_user_id,device_id,device_slug,os,device_pub_key,last_seen_at) VALUES(?,?,?,?,?,?)",
                    params![owner, did, normalize_device_slug(slug), os, dpub, updated_at],
                )?;
                db.execute(
                    "INSERT OR IGNORE INTO hub_bot_device_grants(bot_id,device_id,device_pub_key,grant_version,sealed_catalog,updated_at) VALUES(?,?,?,?,?,?)",
                    params![bot, did, dpub, gv, serde_json::to_vec(&cat).unwrap(), updated_at],
                )?;
            }
        }
        return Ok(());
    }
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

// ============================ Private Bot Protocol v2 ============================
// 1 Account-level BotIdentity × N DeviceIdentities × True Bidirectional E2EE Mailbox + Hub Wake

const MAILBOX_MAX_BYTES_PER_BOT: i64 = 64 * 1024 * 1024;
const DEFAULT_TO_BOT_TTL_MS: i64 = 7 * 86_400_000;
const DEFAULT_TO_DEVICE_TTL_MS: i64 = 24 * 3_600_000;
const WAKE_TICKET_TTL_MS: i64 = 30 * 60 * 1000;

/// 保存唤醒配置。每个 Bot 只保留一份，同账号所有设备共用；保存后正在退避的唤醒立即用新配置重试。
fn save_wake(
    db: &rusqlite::Connection,
    bot: &str,
    role: &str,
    url_enc: &str,
    secret_enc: &str,
    auth_enc: Option<&str>,
    allow_private: bool,
    now: i64,
) -> rusqlite::Result<()> {
    db.execute("DELETE FROM hub_bot_wakes WHERE bot_id=?1", [bot])?;
    db.execute(
        "INSERT INTO hub_bot_wakes(bot_id,as_role,webhook_url_enc,hmac_secret_enc,auth_header_enc,allow_private,state,last_error,updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,'active',NULL,?7)",
        params![bot, role, url_enc, secret_enc, auth_enc, allow_private, now],
    )?;
    db.execute("DELETE FROM hub_wake_retries WHERE ticket IN (SELECT id FROM wake_tickets WHERE bot=?1)", [bot])?;
    Ok(())
}

/// 记录一次响铃结果，每个 Bot 保留最近 50 条。
fn record_ring(h: &Hub, bot: &str, role: &str, intent: &str, r: &RingResult) {
    let db = h.db();
    let now = now_ms();
    let _ = db.execute(
        "UPDATE hub_bot_wakes SET last_status=?1,last_error=?2,last_ring_at=?3 WHERE bot_id=?4 AND as_role=?5",
        params![r.1, r.3, now, bot, role],
    );
    let _ = db.execute(
        "INSERT INTO hub_bot_wake_history(id,bot_id,as_role,intent,status_code,latency_ms,ok,error,created_at)
         SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9 WHERE EXISTS(SELECT 1 FROM hub_account_bots WHERE id=?2)",
        params![devpulse_core::ids::new_id(), bot, role, intent, r.1, r.2, r.0, r.3, now],
    );
    let _ = db.execute(
        "DELETE FROM hub_bot_wake_history WHERE bot_id=?1 AND id NOT IN (SELECT id FROM hub_bot_wake_history WHERE bot_id=?1 ORDER BY created_at DESC,id DESC LIMIT 50)",
        [bot],
    );
}

/// （是否送达，HTTP 状态码，耗时毫秒，失败原因）
pub(crate) type RingResult = (bool, Option<i64>, Option<i64>, Option<String>);

/// 同一链接最多试响次数，避免被反复用来探测地址。
const WAKE_TICKET_MAX_TRIES: u32 = 10;

/// 内存态 30 分钟一次性唤醒票据（无需改表结构）。
#[derive(Clone, Debug)]
pub struct HubWakeTicket {
    pub bot_id: String,
    pub owner_user_id: String,
    pub bot_name: String,
    pub fingerprint: Option<String>,
    pub expires_at: i64,
    pub tries: u32,
}

fn issue_hub_wake_ticket(
    h: &Hub,
    bot_id: &str,
    owner_user_id: &str,
    bot_name: &str,
    fp: Option<String>,
    now: i64,
) -> Result<(String, i64), ApiError> {
    let raw_bytes = devpulse_core::bot::random::<32>()
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "随机源不可用".into()))?;
    let raw_ticket = hex::encode(raw_bytes);
    let digest = sha(&raw_ticket);
    let expires_at = now + WAKE_TICKET_TTL_MS;
    let mut map = h
        .bot_wake_tickets
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    map.retain(|_, v| v.expires_at > now && v.bot_id != bot_id);
    if map.len() >= 2048 {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "当前待配置唤醒链接过多，请稍后再试".into(),
        ));
    }
    map.insert(
        digest,
        HubWakeTicket {
            bot_id: bot_id.to_owned(),
            owner_user_id: owner_user_id.to_owned(),
            bot_name: if bot_name.trim().is_empty() {
                "Bot".into()
            } else {
                bot_name.trim().chars().take(64).collect()
            },
            fingerprint: fp,
            expires_at,
            tries: 0,
        },
    );
    Ok((raw_ticket, expires_at))
}

fn wake_html_response(status: StatusCode, html: String) -> Response {
    (
        status,
        [
            (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
            (axum::http::header::REFERRER_POLICY, "no-referrer"),
            (axum::http::header::X_FRAME_OPTIONS, "DENY"),
            (
                axum::http::header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; form-action 'self'",
            ),
        ],
        html,
    )
        .into_response()
}

/// `GET /wake/{ticket}`：一次性唤醒配置网页（30 分钟有效、单次消费）。
pub async fn wake_page(State(h): State<Hub>, Route(ticket): Route<String>) -> Response {
    let trimmed = ticket.trim();
    let now = now_ms();
    let found = if trimmed.is_empty() {
        None
    } else {
        let mut map = h
            .bot_wake_tickets
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        map.retain(|_, v| v.expires_at > now);
        map.get(&sha(trimmed)).cloned()
    };
    match found {
        Some(t) => {
            let remain_sec = ((t.expires_at - now).max(0) + 999) / 1000;
            wake_html_response(
                StatusCode::OK,
                devpulse_core::wake_page::render_wake_setup_page(
                    &t.bot_name,
                    t.fingerprint.as_deref(),
                    t.expires_at,
                    remain_sec,
                    "团队 Hub · 跨设备 HTTPS",
                ),
            )
        }
        None => wake_html_response(
            StatusCode::GONE,
            devpulse_core::wake_page::render_wake_invalid_page(
                "该一次性链接已过期（30 分钟有效）、已被使用或已被作废",
            ),
        ),
    }
}

/// `POST /wake/{ticket}`：提交 Webhook 配置并原子作废一次性票据。
pub async fn wake_submit(
    State(h): State<Hub>,
    Route(ticket): Route<String>,
    Json(v): Json<Value>,
) -> Response {
    let trimmed = ticket.trim();
    let now = now_ms();
    if trimmed.is_empty() {
        return (
            StatusCode::GONE,
            Json(json!({"error": "此一次性唤醒链接已过期、无效或已被使用"})),
        )
            .into_response();
    }
    let digest = sha(trimmed);
    let exists = {
        let mut map = h
            .bot_wake_tickets
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        map.retain(|_, item| item.expires_at > now);
        map.contains_key(&digest)
    };
    if !exists {
        return (
            StatusCode::GONE,
            Json(json!({"error": "此一次性唤醒链接已过期、无效或已被使用"})),
        )
            .into_response();
    }

    // 先做表单校验，输入有误时不消费一次性票据
    let pasted = devpulse_core::wake_page::split_webhook(v["url"].as_str().unwrap_or("")).0;
    let Some(url_raw) = Some(pasted.as_str()).filter(|s| !s.is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "请填写唤醒 Webhook 地址"})),
        )
            .into_response();
    };
    let (secret, secret_generated) = match v["secret"].as_str().map(str::trim) {
        Some(s) if !s.is_empty() => (s.to_owned(), false),
        _ => match devpulse_core::bot::random::<24>() {
            Ok(bytes) => (hex::encode(bytes), true),
            Err(_) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": "随机源不可用"})),
                )
                    .into_response();
            }
        },
    };
    if secret.len() < 16 || secret.len() > 256 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "签名密钥长度需在 16 至 256 个字符之间"})),
        )
            .into_response();
    }
    let allow_private = v["allow_private"]
        .as_bool()
        .unwrap_or_else(|| is_likely_private_wake_url(url_raw));
    let Ok(url) = validate_wake_url(url_raw, allow_private) else {
        let msg = if allow_private {
            "唤醒地址格式无效（支持 http/https 与自定义端口）"
        } else {
            "公网唤醒需使用 HTTPS 域名；若目标为本机或局域网/Tailscale，请勾选允许内网唤醒"
        };
        return (StatusCode::BAD_REQUEST, Json(json!({"error": msg}))).into_response();
    };
    let as_role: String = v["as_role"]
        .as_str()
        .unwrap_or("")
        .trim()
        .chars()
        .take(80)
        .collect();
    let auth_header = match devpulse_core::wake_page::auth_from_json(&v) {
        Ok(a) => a,
        Err(msg) => return (StatusCode::BAD_REQUEST, Json(json!({"error": msg}))).into_response(),
    };

    // 先试响：对方确认收到才消费票据并保存，失败时可用原链接修改后重试
    let bot_id = {
        let mut map = h.bot_wake_tickets.lock().unwrap_or_else(|p| p.into_inner());
        match map.get_mut(&digest) {
            Some(t) if t.tries < WAKE_TICKET_MAX_TRIES => {
                t.tries += 1;
                t.bot_id.clone()
            }
            Some(_) => {
                return (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error": "试响次数过多，请重新生成链接"}))).into_response();
            }
            None => {
                return (StatusCode::GONE, Json(json!({"error": "此一次性唤醒链接已被使用或已过期"}))).into_response();
            }
        }
    };
    let tried = ring_once(&url, allow_private, &secret, auth_header.as_deref(), &bot_id, "hub", &as_role, "test", 0).await;
    if !tried.0 {
        let why = tried.3.clone().unwrap_or_else(|| "对方没有响应".into());
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error": format!("试响失败，配置未保存：{why}。修改后可用同一链接重新提交"), "tested": false, "status_code": tried.1})),
        )
            .into_response();
    }

    // 原子消费一次性票据（防并发重放）
    let ticket_info = {
        let mut map = h
            .bot_wake_tickets
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        match map.remove(&digest) {
            Some(t) if t.expires_at > now => t,
            _ => {
                return (
                    StatusCode::GONE,
                    Json(json!({"error": "此一次性唤醒链接已被使用或已过期"})),
                )
                    .into_response();
            }
        }
    };

    let Ok(url_enc) = h.cipher.encrypt("bot_wake_url", url.as_str()) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "加密唤醒地址失败"})),
        )
            .into_response();
    };
    let Ok(sec_enc) = h.cipher.encrypt("bot_wake_secret", &secret) else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "加密签名密钥失败"})),
        )
            .into_response();
    };
    let auth_enc = match auth_header
        .as_deref()
        .map(|s| h.cipher.encrypt("bot_wake_auth", s))
        .transpose()
    {
        Ok(v) => v,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": "加密 Authorization 请求头失败"})),
            )
                .into_response();
        }
    };

    let saved = {
        let db = h.db();
        if ensure_open(&db).is_err() {
            Err((StatusCode::SERVICE_UNAVAILABLE, "服务当前只读".to_string()))
        } else {
            let bot_ok: bool = db
                .prepare("SELECT 1 FROM hub_account_bots WHERE id=?1 AND owner_user_id=?2 AND confirmed=1")
                .and_then(|mut s| s.exists(params![&ticket_info.bot_id, &ticket_info.owner_user_id]))
                .unwrap_or(false);
            if !bot_ok {
                Err((StatusCode::GONE, "关联的 Bot 已不存在或已被吊销".to_string()))
            } else {
                db.unchecked_transaction()
                    .and_then(|tx| {
                        save_wake(&tx, &ticket_info.bot_id, &as_role, &url_enc, &sec_enc, auth_enc.as_deref(), allow_private, now)?;
                        tx.commit()
                    })
                .map(|_| ())
                .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "写入唤醒配置失败".to_string()))
            }
        }
    };
    if let Err((code, msg)) = saved {
        return (code, Json(json!({"error": msg}))).into_response();
    }
    record_ring(&h, &bot_id, &as_role, "test", &tried);
    h.stream.notify_private_bot(ticket_info.owner_user_id, 0);
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "bot_id": ticket_info.bot_id,
            "url": url.as_str(),
            "allow_private": allow_private,
            "as_role": as_role,
            "has_auth_header": auth_enc.is_some(),
            "tested": true,
            "latency_ms": tried.2,
            "secret": secret,
            "secret_generated": secret_generated,
        })),
    )
        .into_response()
}

fn is_likely_private_wake_url(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw.trim()) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let lower = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".local") || lower.ends_with(".localhost") {
        return true;
    }
    lower
        .parse::<std::net::IpAddr>()
        .is_ok_and(is_private_or_tailscale_ip)
}

fn is_private_or_tailscale_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || (v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]))
        }
        std::net::IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

fn is_global_unicast_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            !v4.is_private()
                && !v4.is_loopback()
                && !v4.is_link_local()
                && !v4.is_multicast()
                && !v4.is_unspecified()
                && !v4.is_broadcast()
                && v4.octets()[0] != 0
                && !(v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]))
        }
        std::net::IpAddr::V6(v6) => {
            !v6.is_loopback()
                && !v6.is_unspecified()
                && !v6.is_multicast()
                && (v6.segments()[0] & 0xfe00) != 0xfc00
                && (v6.segments()[0] & 0xffc0) != 0xfe80
        }
    }
}

fn validate_wake_url(raw: &str, allow_private: bool) -> Result<reqwest::Url, ApiError> {
    let url = reqwest::Url::parse(raw.trim()).map_err(|_| hidden())?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(hidden());
    }
    if allow_private {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(hidden());
        }
    } else if url.scheme() != "https" || url.domain().is_none() {
        return Err(hidden());
    }
    Ok(url)
}

pub(crate) async fn send_hub_wake(
    h: Hub,
    bot_id: String,
    device_id: String,
    ring: String,
    intent: String,
    waiting_count: i64,
) -> RingResult {
    let cfg = {
        let db = h.db();
        let row: Option<(String, String, String, Option<String>, bool)> = db
            .query_row(
                "SELECT as_role,webhook_url_enc,hmac_secret_enc,auth_header_enc,allow_private
                 FROM hub_bot_wakes
                 WHERE bot_id=?1 AND state='active' AND (as_role IN (?2, '')
                   OR (SELECT count(*) FROM hub_bot_wakes WHERE bot_id=?1 AND state='active')=1)
                 ORDER BY CASE WHEN as_role=?2 THEN 0 ELSE 1 END LIMIT 1",
                params![bot_id, ring],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .ok()
            .flatten();
        row
    };
    let Some((matched_role, url_enc, sec_enc, auth_enc, allow_private)) = cfg else {
        return (false, None, None, Some("未配置唤醒地址".into()));
    };
    let Ok(url_str) = h.cipher.decrypt("bot_wake_url", &url_enc) else {
        return (false, None, None, Some("唤醒地址解密失败".into()));
    };
    let Ok(secret) = h.cipher.decrypt("bot_wake_secret", &sec_enc) else {
        return (false, None, None, Some("唤醒密钥解密失败".into()));
    };
    // 解密失败必须报错：静默丢弃会发出不带鉴权的请求，只表现为对方 401
    let Ok(auth_header) = auth_enc.as_deref().map(|e| h.cipher.decrypt("bot_wake_auth", e)).transpose() else {
        return (false, None, None, Some("Authorization 解密失败，请重新填写".into()));
    };
    let auth_header = auth_header.filter(|s| !s.trim().is_empty());
    let Ok(url) = validate_wake_url(&url_str, allow_private) else {
        return (false, None, None, Some("唤醒地址不合法".into()));
    };
    let result = ring_once(&url, allow_private, &secret, auth_header.as_deref(), &bot_id, &device_id, &ring, &intent, waiting_count).await;
    record_ring(&h, &bot_id, &matched_role, &intent, &result);
    result
}

/// 发出一次唤醒请求，不读写数据库。
#[allow(clippy::too_many_arguments)]
async fn ring_once(
    url: &reqwest::Url,
    allow_private: bool,
    secret: &str,
    auth: Option<&str>,
    bot_id: &str,
    device_id: &str,
    ring: &str,
    intent: &str,
    waiting_count: i64,
) -> RingResult {
    let Some(host) = url.host_str() else {
        return (false, None, None, Some("缺少主机名".into()));
    };
    let port = url.port_or_known_default().unwrap_or(443);
    let resolved = match tokio::net::lookup_host((host.trim_matches(['[', ']']), port)).await {
        Ok(addrs) => addrs
            .into_iter()
            .find(|a| is_global_unicast_ip(a.ip()) || (allow_private && is_private_or_tailscale_ip(a.ip()))),
        Err(_) => return (false, None, None, Some("无法解析目标域名".into())),
    };
    let Some(addr) = resolved else {
        return (false, None, None, Some("目标地址未通过安全域校验".into()));
    };
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(8));
    if url.domain().is_some() {
        builder = builder.resolve(host, addr);
    }
    let Ok(client) = builder.build() else {
        return (false, None, None, Some("创建 HTTP 客户端失败".into()));
    };
    let ts = now_ms();
    let wake_id = devpulse_core::ids::new_id();
    let payload = devpulse_core::wake_page::wake_payload(bot_id, Some(device_id), ring, intent, waiting_count, &wake_id, ts);
    let bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let sig_hex = hmac_sha256_hex(secret, &bytes);
    let mut req = client
        .post(url.clone())
        .header("content-type", "application/json")
        .header("x-miaomo-signature", &sig_hex)
        .header("x-devpulse-signature", &sig_hex)
        .header("x-miaomo-timestamp", ts.to_string())
        .header("x-miaomo-wake-id", &wake_id);
    if let Some(auth) = auth {
        req = req.header("authorization", auth);
    }
    let start = std::time::Instant::now();
    let (ok, code, error) = match req.body(bytes).send().await {
        Ok(resp) => {
            let code = resp.status().as_u16() as i64;
            let ok = resp.status().is_success();
            (ok, Some(code), (!ok).then(|| devpulse_core::wake_page::http_error(code, auth.is_some())))
        }
        // 错误文本可能带完整地址（含查询参数里的密钥），只保留原因
        Err(e) => (false, None, Some(if e.is_timeout() { "对方响应超时".into() } else { e.without_url().to_string() })),
    };
    (ok, code, Some(start.elapsed().as_millis() as i64), error)
}

pub(crate) fn auth_bot_v2(
    h: &Hub,
    tx: &rusqlite::Transaction<'_>,
    bot: &str,
    token: &str,
) -> Result<(String, String), ApiError> {
    let digest = sha(token);
    let _ = tx.execute(
        "UPDATE hub_account_bots SET token_hash=next_hash,next_hash=NULL WHERE id=?1 AND next_hash=?2",
        params![bot, digest],
    );
    let (uid, bpub, confirmed): (String, Option<String>, i64) = tx
        .query_row(
            "SELECT owner_user_id,bot_pub_key,confirmed FROM hub_account_bots
             WHERE id=?1 AND token_hash=?2
               AND owner_user_id NOT IN (SELECT user_id FROM disabled_users)",
            params![bot, digest],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|_| hidden())?;
    let bpub = bpub.ok_or_else(hidden)?;
    if confirmed == 1 {
        let now = now_ms();
        let mut seen = h.bot_last_seen.lock().unwrap_or_else(|p| p.into_inner());
        let entry = seen.entry(bot.to_string()).or_insert(0);
        if now > *entry {
            *entry = now;
        }
    }
    Ok((uid, bpub))
}

fn pull_mailbox_rows(
    tx: &rusqlite::Transaction<'_>,
    bot: &str,
    direction: &str,
    device_id: Option<&str>,
    as_role: Option<&str>,
    after: i64,
    limit: i64,
    peek: bool,
    take: bool,
    lease_ms: i64,
    now: i64,
) -> Result<Vec<Value>, ApiError> {
    // 清理到期与失效租约
    tx.execute(
        "UPDATE hub_bot_mailbox SET state='expired',taken_until=NULL,updated_at=?1
         WHERE bot_id=?2 AND state IN ('waiting','taken') AND expires_at<=?1",
        params![now, bot],
    )
    .map_err(|_| hidden())?;
    tx.execute(
        "UPDATE hub_bot_mailbox SET state='waiting',taken_until=NULL,updated_at=?1
         WHERE bot_id=?2 AND direction=?3 AND state='taken' AND taken_until IS NOT NULL AND taken_until<=?1",
        params![now, bot, direction],
    )
    .map_err(|_| hidden())?;

    let state_cond = if take && !peek {
        "state='waiting'"
    } else {
        "state IN ('waiting','taken')"
    };
    let cap = limit.clamp(1, 50);
    let sql = format!(
        "SELECT seq,msg_id,device_id,ring,state,delivery_count,created_at,expires_at,e2ee_frame
         FROM hub_bot_mailbox
         WHERE bot_id=?1 AND direction=?2 AND {state_cond} AND seq>?3 AND expires_at>?4
           AND (?5 IS NULL OR device_id=?5)
           AND (?6 IS NULL OR ring=?6 OR ring='')
         ORDER BY seq ASC LIMIT ?7"
    );
    let mut st = tx.prepare(&sql).map_err(|_| hidden())?;
    let mut rows_out = Vec::new();
    let mut taken_seqs = Vec::new();
    for r in st
        .query_map(
            params![bot, direction, after, now, device_id, as_role, cap],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, Vec<u8>>(8)?,
                ))
            },
        )
        .map_err(|_| hidden())?
    {
        let (seq, msg_id, dev_id, ring, mut state, mut delivery_count, created_at, expires_at, bytes) =
            r.map_err(|_| hidden())?;
        let frame: Frame = serde_json::from_slice(&bytes).map_err(|_| hidden())?;
        if take && !peek {
            taken_seqs.push(seq);
            state = "taken".into();
            delivery_count += 1;
        }
        rows_out.push(json!({
            "seq": seq,
            "msg_id": msg_id,
            "device_id": dev_id,
            "ring": ring,
            "state": state,
            "delivery_count": delivery_count,
            "created_at": created_at,
            "expires_at": expires_at,
            "frame": frame,
        }));
    }
    drop(st);
    if !taken_seqs.is_empty() {
        let until = now + lease_ms.clamp(5_000, 600_000);
        for seq in taken_seqs {
            tx.execute(
                "UPDATE hub_bot_mailbox SET state='taken',taken_until=?1,delivery_count=delivery_count+1,updated_at=?2
                 WHERE bot_id=?3 AND seq=?4 AND state='waiting'",
                params![until, now, bot, seq],
            )
            .map_err(|_| hidden())?;
        }
    }
    Ok(rows_out)
}

/// 仅远程 MCP 连接器需要管理员权限，私人 Bot 按账号管理。
pub(crate) fn require_bot_admin(db: &Connection, uid: &str) -> Result<(), ApiError> {
    let role: String = db.query_row("SELECT role FROM users WHERE id=?1", [uid], |r| r.get(0)).map_err(|_| hidden())?;
    if role != "admin" {
        return Err(ApiError(StatusCode::FORBIDDEN, "仅团队管理员可以添加远程 MCP 连接器".into()));
    }
    Ok(())
}

pub async fn route_v2(
    State(h): State<Hub>,
    Route(action): Route<String>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Response, ApiError> {
    let token = bearer(&headers).map_err(|_| hidden())?.to_string();
    let is_bridge = action.starts_with("bridge/");
    let owner_uid = if is_bridge {
        Some(h.auth(&headers).map_err(|_| hidden())?.id)
    } else {
        None
    };

    if let (Some(uid), Some(sub)) = (&owner_uid, action.strip_prefix("bridge/")) {
        if let Some(op) = sub.strip_prefix("mcp/") {
            return Ok(Json(mcp::bridge(&h, uid, op, &v)?).into_response());
        }
        if sub == "device/list" || ["rpc/", "relay/", "phone/"].iter().any(|p| sub.starts_with(p)) {
            return Ok(Json(relay::bridge(&h, uid, sub, &v).await?).into_response());
        }
    }

    // Bot 侧 mail/pull 支持流式长轮询等待（先订阅再查库防竞态，0 SQLite 空忙轮询）
    if !is_bridge && action == "mail/pull" {
        let bot = field(&v, "bot")?.to_string();
        check(uuid::Uuid::parse_str(&bot).is_ok())?;
        let wait_ms = v["wait_ms"].as_i64().unwrap_or(0).clamp(0, 25_000);
        let as_role = v["as_role"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let after = v["after"].as_i64().unwrap_or(0);
        let limit = v["limit"].as_i64().unwrap_or(20);
        let peek = v["peek"].as_bool().unwrap_or(false);
        let take = v["take"].as_bool().unwrap_or(!peek);
        let lease_ms = v["lease_ms"].as_i64().unwrap_or(60_000);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(wait_ms as u64);
        let mut rx = h.stream.subscribe();
        loop {
            let items = {
                let db = h.db();
                ensure_open(&db)?;
                let tx = db.unchecked_transaction().map_err(|_| hidden())?;
                let _ = auth_bot_v2(&h, &tx, &bot, &token)?;
                let list = pull_mailbox_rows(
                    &tx,
                    &bot,
                    "to_bot",
                    None,
                    as_role.as_deref(),
                    after,
                    limit,
                    peek,
                    take,
                    lease_ms,
                    now_ms(),
                )?;
                tx.commit().map_err(|_| hidden())?;
                list
            };
            if !items.is_empty() || wait_ms == 0 || tokio::time::Instant::now() >= deadline {
                return Ok(Json(json!({"items": items})).into_response());
            }
            let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(remain, rx.recv()).await {
                Ok(Ok(stream::BroadcastSignal::PrivateBotMailbox { bot_id })) if bot_id == bot => continue,
                Ok(Ok(_)) => continue,
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                _ => return Ok(Json(json!({"items": []})).into_response()),
            }
        }
    }

    // 单独处理异步网络调用的 bridge/wake/test
    if is_bridge && action == "bridge/wake/test" {
        let uid = owner_uid.unwrap();
        let bot = field(&v, "bot")?.to_string();
        check(uuid::Uuid::parse_str(&bot).is_ok())?;
        {
            let db = h.db();
            ensure_open(&db)?;
            let exists: bool = db
                .prepare("SELECT 1 FROM hub_account_bots WHERE id=?1 AND owner_user_id=?2")
                .map_err(|_| hidden())?
                .exists(params![bot, uid])
                .map_err(|_| hidden())?;
            check(exists)?;
        }
        let ring = v["as_role"].as_str().unwrap_or("").to_string();
        let (ok, status_code, latency_ms, error) =
            send_hub_wake(h.clone(), bot, "hub".into(), ring, "test".into(), 0).await;
        return Ok(Json(json!({
            "ok": ok,
            "status_code": status_code,
            "latency_ms": latency_ms,
            "error": error
        }))
        .into_response());
    }

    let mut notify_owner: Option<(String, i64)> = None;
    let mut notify_bot_mail: Option<String> = None;
    let mut notify_revoked: Option<(String, String)> = None;


    let result = {
        let db = h.db();
        ensure_open(&db)?;
        let tx = db.unchecked_transaction().map_err(|_| hidden())?;
        let now = now_ms();

        let res = if let Some(uid) = owner_uid {
            match action.as_str() {
                "bridge/device/upsert" => {
                    let device_id = field(&v, "device_id")?;
                    let device_pub = field(&v, "device_pub_key")?;
                    let slug = normalize_device_slug(v["device_slug"].as_str().unwrap_or(device_id));
                    let os = v["os"].as_str().unwrap_or("").chars().take(32).collect::<String>();
                    check(!device_id.is_empty() && device_id.len() <= 80 && valid(device_pub, 128))?;
                    tx.execute(
                        "INSERT INTO hub_owner_devices(owner_user_id,device_id,device_slug,os,device_pub_key,last_seen_at)
                         VALUES(?1,?2,?3,?4,?5,?6)
                         ON CONFLICT(owner_user_id,device_id) DO UPDATE SET
                           device_slug=excluded.device_slug,os=excluded.os,device_pub_key=excluded.device_pub_key,last_seen_at=excluded.last_seen_at",
                        params![uid, device_id, slug, os, device_pub, now],
                    )
                    .map_err(|_| hidden())?;
                    json!({"ok": true, "device_slug": slug})
                }
                "bridge/bot/register" => {
                            let bot = field(&v, "bot")?;
                    let device_id = field(&v, "device_id")?;
                    let device_pub = field(&v, "device_pub_key")?;
                    let ticket_hash = field(&v, "ticket_hash")?;
                    let slug = normalize_device_slug(v["device_slug"].as_str().unwrap_or(device_id));
                    let os = v["os"].as_str().unwrap_or("").chars().take(32).collect::<String>();
                    check(
                        uuid::Uuid::parse_str(bot).is_ok()
                            && !device_id.is_empty()
                            && device_id.len() <= 80
                            && valid(device_pub, 128)
                            && valid(ticket_hash, 64),
                    )?;
                    tx.execute(
                        "INSERT INTO hub_owner_devices(owner_user_id,device_id,device_slug,os,device_pub_key,last_seen_at)
                         VALUES(?1,?2,?3,?4,?5,?6)
                         ON CONFLICT(owner_user_id,device_id) DO UPDATE SET
                           device_slug=excluded.device_slug,os=excluded.os,device_pub_key=excluded.device_pub_key,last_seen_at=excluded.last_seen_at",
                        params![uid, device_id, slug, os, device_pub, now],
                    )
                    .map_err(|_| hidden())?;
                    tx.execute(
                        "INSERT INTO hub_account_bots(id,owner_user_id,creator_device_id,creator_device_pub,ticket_hash,expires,created_at)
                         VALUES(?1,?2,?3,?4,?5,?6,?7)",
                        params![bot, uid, device_id, device_pub, ticket_hash, now + 900_000, now],
                    )
                    .map_err(|_| hidden())?;
                    json!({"ok": true})
                }
                "bridge/bot/list" => {
                    let mut st = tx
                        .prepare(
                            "SELECT id,creator_device_id,creator_device_pub,bot_pub_key,bot_name,confirmed,expires,created_at
                             FROM hub_account_bots
                             WHERE owner_user_id=?1 AND (confirmed=1 OR expires>?2)
                             ORDER BY created_at DESC",
                        )
                        .map_err(|_| hidden())?;
                    let bot_rows = st
                        .query_map(params![uid, now], |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, Option<String>>(3)?,
                                r.get::<_, String>(4)?,
                                r.get::<_, i64>(5)?,
                                r.get::<_, i64>(6)?,
                                r.get::<_, i64>(7)?,
                            ))
                        })
                        .map_err(|_| hidden())?
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .map_err(|_| hidden())?;
                    drop(st);
                    let mut bots = Vec::new();
                    for (bid, cdev, cpub, bpub, bname, confirmed, expires, created_at) in bot_rows {
                        let mut gst = tx
                            .prepare(
                                "SELECT g.device_id,COALESCE(d.device_slug,g.device_id),COALESCE(d.os,''),g.device_pub_key,COALESCE(d.last_seen_at,g.updated_at),g.grant_version
                                 FROM hub_bot_device_grants g
                                 LEFT JOIN hub_owner_devices d ON d.owner_user_id=?1 AND d.device_id=g.device_id
                                 WHERE g.bot_id=?2 ORDER BY g.updated_at DESC",
                            )
                            .map_err(|_| hidden())?;
                        let devices: Vec<Value> = gst
                            .query_map(params![uid, bid], |r| {
                                let last_seen: i64 = r.get(4)?;
                                Ok(json!({
                                    "device_id": r.get::<_, String>(0)?,
                                    "device_slug": r.get::<_, String>(1)?,
                                    "os": r.get::<_, String>(2)?,
                                    "device_pub_key": r.get::<_, String>(3)?,
                                    "last_seen_at": last_seen,
                                    "online": now - last_seen <= ONLINE_WINDOW_MS,
                                    "grant_version": r.get::<_, i64>(5)?,
                                }))
                            })
                            .map_err(|_| hidden())?
                            .collect::<rusqlite::Result<Vec<_>>>()
                            .map_err(|_| hidden())?;
                        let fp = bpub.as_deref().map(fingerprint);
                        let sas_code = bpub.as_deref().map(|bp| sas(&cpub, bp));
                        let db_bot_seen: Option<i64> = tx
                            .query_row(
                                "SELECT max(created_at) FROM hub_bot_mailbox WHERE bot_id=?1 AND direction='to_device' AND instr(CAST(e2ee_frame AS TEXT),'\"op\":\"pair/claim\"')=0",
                                [&bid],
                                |r| r.get(0),
                            )
                            .ok()
                            .flatten();
                        let mem_bot_seen = h
                            .bot_last_seen
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .get(&bid)
                            .copied();
                        let bot_last_seen_at = match (db_bot_seen, mem_bot_seen) {
                            (Some(a), Some(b)) => Some(a.max(b)),
                            (a, b) => a.or(b),
                        };
                        bots.push(json!({
                            "id": bid,
                            "creator_device_id": cdev,
                            "creator_device_pub": cpub,
                            "bot_pub_key": bpub,
                            "fingerprint": fp,
                            "sas": sas_code,
                            "bot_name": bname,
                            "confirmed": confirmed == 1,
                            "expires": expires,
                            "created_at": created_at,
                            "bot_last_seen_at": bot_last_seen_at,
                            // 密钥由 Hub 托管的远程连接器：桌面端据此禁止代审批
                            "hosted": tx
                                .query_row("SELECT EXISTS(SELECT 1 FROM hub_mcp_connectors WHERE bot_id=?1)", [&bid], |r| r.get::<_, bool>(0))
                                .unwrap_or(false),
                            "devices": devices,
                        }));
                    }
                    json!({"bots": bots})
                }
                "bridge/bot/confirm" => {
                    let bot = field(&v, "bot")?;
                    let bname = v["bot_name"].as_str().unwrap_or("").trim().chars().take(100).collect::<String>();
                    check(
                        tx.execute(
                            "UPDATE hub_account_bots SET confirmed=1,bot_name=CASE WHEN ?1!='' THEN ?1 ELSE bot_name END
                             WHERE id=?2 AND owner_user_id=?3 AND bot_pub_key IS NOT NULL",
                            params![bname, bot, uid],
                        )
                        .map_err(|_| hidden())?
                            == 1,
                    )?;
                    let _ = tx.execute(
                        "UPDATE hub_bot_mailbox SET state='handled',updated_at=?1
                         WHERE bot_id=?2 AND direction='to_device' AND state IN ('waiting','taken')
                           AND instr(CAST(e2ee_frame AS TEXT),'\"op\":\"pair/claim\"')>0",
                        params![now, bot],
                    );
                    json!({"ok": true})
                }
                // 改名对同账号所有设备与群聊生效
                "bridge/bot/rename" => {
                    let bot = field(&v, "bot")?;
                    let name = v["bot_name"].as_str().unwrap_or("").trim().chars().take(64).collect::<String>();
                    if name.is_empty() {
                        return Err(ApiError(StatusCode::BAD_REQUEST, "请填写 Bot 名称".into()));
                    }
                    check(
                        tx.execute(
                            "UPDATE hub_account_bots SET bot_name=?1 WHERE id=?2 AND owner_user_id=?3 AND confirmed=1",
                            params![name, bot, uid],
                        )
                        .map_err(|_| hidden())?
                            == 1,
                    )?;
                    tx.execute("UPDATE hub_room_actors SET name=?1 WHERE id=?2 AND user_id IS NULL", params![name, bot])
                        .map_err(|_| hidden())?;
                    notify_owner = Some((uid.clone(), 0));
                    json!({"ok": true, "bot_name": name})
                }
                "bridge/bot/grant" => {
                    let bot = field(&v, "bot")?;
                    let device_id = field(&v, "device_id")?;
                    let device_pub = field(&v, "device_pub_key")?;
                    let grant_version = v["grant_version"].as_i64().unwrap_or(1).max(1);
                    let slug = normalize_device_slug(v["device_slug"].as_str().unwrap_or(device_id));
                    let os = v["os"].as_str().unwrap_or("").chars().take(32).collect::<String>();
                    let catalog: Frame =
                        serde_json::from_value(v["sealed_catalog"].clone()).map_err(|_| hidden())?;
                    check(!device_id.is_empty() && device_id.len() <= 80 && valid(device_pub, 128))?;
                    let bpub: Option<String> = tx
                        .query_row(
                            "SELECT bot_pub_key FROM hub_account_bots WHERE id=?1 AND owner_user_id=?2",
                            params![bot, uid],
                            |r| r.get(0),
                        )
                        .map_err(|_| hidden())?;
                    let bpub = bpub.ok_or_else(hidden)?;
                    check(catalog.bot == bot && catalog.recipient == bpub && catalog.op == "catalog")?;
                    catalog.verify(device_pub, 300_000).map_err(|_| hidden())?;
                    tx.execute(
                        "INSERT INTO hub_owner_devices(owner_user_id,device_id,device_slug,os,device_pub_key,last_seen_at)
                         VALUES(?1,?2,?3,?4,?5,?6)
                         ON CONFLICT(owner_user_id,device_id) DO UPDATE SET
                           device_slug=excluded.device_slug,os=excluded.os,device_pub_key=excluded.device_pub_key,last_seen_at=excluded.last_seen_at",
                        params![uid, device_id, slug, os, device_pub, now],
                    )
                    .map_err(|_| hidden())?;
                    tx.execute(
                        "INSERT INTO hub_bot_device_grants(bot_id,device_id,device_pub_key,grant_version,sealed_catalog,updated_at)
                         VALUES(?1,?2,?3,?4,?5,?6)
                         ON CONFLICT(bot_id,device_id) DO UPDATE SET
                           device_pub_key=excluded.device_pub_key,grant_version=excluded.grant_version,sealed_catalog=excluded.sealed_catalog,updated_at=excluded.updated_at",
                        params![bot, device_id, device_pub, grant_version, serde_json::to_vec(&catalog).unwrap(), now],
                    )
                    .map_err(|_| hidden())?;
                    json!({"ok": true, "grant_version": grant_version})
                }
                "bridge/bot/ungrant" => {
                    let bot = field(&v, "bot")?;
                    let device_id = field(&v, "device_id")?;
                    let exists: bool = tx
                        .prepare("SELECT 1 FROM hub_account_bots WHERE id=?1 AND owner_user_id=?2")
                        .map_err(|_| hidden())?
                        .exists(params![bot, uid])
                        .map_err(|_| hidden())?;
                    check(exists)?;
                    tx.execute(
                        "DELETE FROM hub_bot_device_grants WHERE bot_id=?1 AND device_id=?2",
                        params![bot, device_id],
                    )
                    .map_err(|_| hidden())?;
                    tx.execute(
                        "DELETE FROM hub_bot_mailbox WHERE bot_id=?1 AND device_id=?2 AND direction='to_device' AND state IN ('waiting','taken')",
                        params![bot, device_id],
                    )
                    .map_err(|_| hidden())?;
                    json!({"ok": true})
                }
                "bridge/bot/revoke" => {
                    let bot = field(&v, "bot")?;
                    let n = tx
                        .execute(
                            "DELETE FROM hub_account_bots WHERE id=?1 AND owner_user_id=?2",
                            params![bot, uid],
                        )
                        .map_err(|_| hidden())?;
                    check(n == 1)?;
                    notify_revoked = Some((uid.clone(), bot.to_string()));
                    json!({"ok": true})
                }
                "bridge/mail/push" => {
                    let bot = field(&v, "bot")?;
                    let device_id = field(&v, "device_id")?;
                    let ring = v["ring"].as_str().unwrap_or("").chars().take(80).collect::<String>();
                    let ttl = v["ttl_ms"]
                        .as_i64()
                        .unwrap_or(DEFAULT_TO_BOT_TTL_MS)
                        .clamp(60_000, 30 * 86_400_000);
                    let frame: Frame = serde_json::from_value(v["frame"].clone()).map_err(|_| hidden())?;
                    let (cdev, cpub, bpub): (String, String, Option<String>) = tx
                        .query_row(
                            "SELECT creator_device_id,creator_device_pub,bot_pub_key FROM hub_account_bots WHERE id=?1 AND owner_user_id=?2",
                            params![bot, uid],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        )
                        .map_err(|_| hidden())?;
                    let bpub = bpub.ok_or_else(hidden)?;
                    let dpub: String = tx
                        .query_row(
                            "SELECT device_pub_key FROM hub_bot_device_grants WHERE bot_id=?1 AND device_id=?2",
                            params![bot, device_id],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(|_| hidden())?
                        .or_else(|| (device_id == cdev).then_some(cpub))
                        .ok_or_else(hidden)?;
                    check(frame.bot == bot && frame.recipient == bpub)?;
                    frame.verify(&dpub, 300_000).map_err(|_| hidden())?;
                    let size: i64 = tx
                        .query_row(
                            "SELECT coalesce(sum(length(e2ee_frame)),0) FROM hub_bot_mailbox WHERE bot_id=?1 AND expires_at>?2",
                            params![bot, now],
                            |r| r.get(0),
                        )
                        .map_err(|_| hidden())?;
                    check(size < MAILBOX_MAX_BYTES_PER_BOT)?;
                    let bytes = serde_json::to_vec(&frame).unwrap();
                    let inserted = tx
                        .execute(
                            "INSERT OR IGNORE INTO hub_bot_mailbox(bot_id,device_id,direction,msg_id,ring,e2ee_frame,state,created_at,updated_at,expires_at)
                             VALUES(?1,?2,'to_bot',?3,?4,?5,'waiting',?6,?6,?7)",
                            params![bot, device_id, frame.id, ring, bytes, now, now + ttl],
                        )
                        .map_err(|_| hidden())?;
                    let seq: i64 = tx
                        .query_row(
                            "SELECT seq FROM hub_bot_mailbox WHERE bot_id=?1 AND msg_id=?2 AND direction='to_bot'",
                            params![bot, frame.id],
                            |r| r.get(0),
                        )
                        .map_err(|_| hidden())?;
                    let _ = tx.execute(
                        "UPDATE hub_owner_devices SET last_seen_at=?1 WHERE owner_user_id=?2 AND device_id=?3",
                        params![now, uid, device_id],
                    );
                    if inserted == 1 {
                        notify_bot_mail = Some(bot.to_string());
                        let waiting_count: i64 = tx
                            .query_row(
                                "SELECT count(*) FROM hub_bot_mailbox WHERE bot_id=?1 AND direction='to_bot' AND state='waiting' AND expires_at>?2",
                                params![bot, now],
                                |r| r.get(0),
                            )
                            .unwrap_or(1);
                        tx.execute("INSERT OR REPLACE INTO wake_tickets VALUES(?,?,?,?,?,?)",params![bot,device_id,ring,waiting_count,now,devpulse_core::ids::new_id()])?;
                    }
                    json!({"seq": seq, "msg_id": frame.id})
                }
                "bridge/mail/pull" => {
                    let bot = field(&v, "bot")?;
                    let device_id = field(&v, "device_id")?;
                    let limit = v["limit"].as_i64().unwrap_or(20);
                    let lease_ms = v["lease_ms"].as_i64().unwrap_or(60_000);
                    let exists: bool = tx
                        .prepare("SELECT 1 FROM hub_account_bots WHERE id=?1 AND owner_user_id=?2")
                        .map_err(|_| hidden())?
                        .exists(params![bot, uid])
                        .map_err(|_| hidden())?;
                    check(exists)?;
                    let _ = tx.execute(
                        "UPDATE hub_owner_devices SET last_seen_at=?1 WHERE owner_user_id=?2 AND device_id=?3",
                        params![now, uid, device_id],
                    );
                    let items = pull_mailbox_rows(
                        &tx,
                        bot,
                        "to_device",
                        Some(device_id),
                        None,
                        v["after"].as_i64().unwrap_or(0),
                        limit,
                        false,
                        true,
                        lease_ms,
                        now,
                    )?;
                    json!({"items": items})
                }
                "bridge/mail/ack" => {
                    let bot = field(&v, "bot")?;
                    let device_id = field(&v, "device_id")?;
                    let final_state = v["state"].as_str().unwrap_or("handled");
                    check(matches!(final_state, "handled" | "held" | "refused"))?;
                    let note = v["note"].as_str().map(|s| s.chars().take(500).collect::<String>());
                    let exists: bool = tx
                        .prepare("SELECT 1 FROM hub_account_bots WHERE id=?1 AND owner_user_id=?2")
                        .map_err(|_| hidden())?
                        .exists(params![bot, uid])
                        .map_err(|_| hidden())?;
                    check(exists)?;
                    let seqs: Vec<i64> = v["seqs"]
                        .as_array()
                        .ok_or_else(hidden)?
                        .iter()
                        .filter_map(|x| x.as_i64())
                        .collect();
                    check(!seqs.is_empty() && seqs.len() <= 100)?;
                    for seq in &seqs {
                        tx.execute(
                            "UPDATE hub_bot_mailbox SET state=?1,taken_until=NULL,ack_note=?2,updated_at=?3
                             WHERE bot_id=?4 AND device_id=?5 AND direction='to_device' AND seq=?6 AND state IN ('waiting','taken',?1)",
                            params![final_state, note, now, bot, device_id, seq],
                        )
                        .map_err(|_| hidden())?;
                    }
                    json!({"ok": true, "acked": seqs.len()})
                }
                "bridge/wake/set" => {
                    let bot = field(&v, "bot")?;
                    let exists: bool = tx
                        .prepare("SELECT 1 FROM hub_account_bots WHERE id=?1 AND owner_user_id=?2")
                        .map_err(|_| hidden())?
                        .exists(params![bot, uid])
                        .map_err(|_| hidden())?;
                    check(exists)?;
                    let as_role = v["as_role"].as_str().unwrap_or("").trim().chars().take(80).collect::<String>();
                    let allow_private = v["allow_private"].as_bool().unwrap_or(false);
                    let url = validate_wake_url(field(&v, "url")?, allow_private)?;
                    let secret = field(&v, "secret")?;
                    check(secret.len() >= 16 && secret.len() <= 256)?;
                    let url_enc = h.cipher.encrypt("bot_wake_url", url.as_str()).map_err(|_| hidden())?;
                    let sec_enc = h.cipher.encrypt("bot_wake_secret", secret).map_err(|_| hidden())?;
                    let auth_enc = v["auth_header"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|s| h.cipher.encrypt("bot_wake_auth", s))
                        .transpose()
                        .map_err(|_| hidden())?;
                    save_wake(&tx, bot, &as_role, &url_enc, &sec_enc, auth_enc.as_deref(), allow_private, now)
                    .map_err(|_| hidden())?;
                    json!({"ok": true})
                }
                // 修改已有配置：未重新填写的密钥与 Authorization 直接沿用 Hub 上的加密值，不经过桌面端
                "bridge/wake/update" => {
                    let bot = field(&v, "bot")?;
                    let exists: bool = tx
                        .prepare("SELECT 1 FROM hub_account_bots WHERE id=?1 AND owner_user_id=?2")
                        .map_err(|_| hidden())?
                        .exists(params![bot, uid])
                        .map_err(|_| hidden())?;
                    check(exists)?;
                    let bad = |m: &str| ApiError(StatusCode::BAD_REQUEST, m.into());
                    let role = |k: &str| v[k].as_str().unwrap_or("").trim().chars().take(80).collect::<String>();
                    let (as_role, prev_role) = (role("as_role"), role("prev_role"));
                    let (prev_secret, prev_auth): (String, Option<String>) = tx
                        .query_row(
                            "SELECT hmac_secret_enc,auth_header_enc FROM hub_bot_wakes WHERE bot_id=?1 AND as_role=?2",
                            params![bot, prev_role],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .optional()
                        .map_err(|_| hidden())?
                        .ok_or_else(|| bad("原唤醒配置已不存在，请重新填写"))?;
                    let allow_private = v["allow_private"].as_bool().unwrap_or(false);
                    let url = validate_wake_url(field(&v, "url")?, allow_private)?;
                    let url_enc = h.cipher.encrypt("bot_wake_url", url.as_str()).map_err(|_| hidden())?;
                    let text = |k: &str| v[k].as_str().map(str::trim).filter(|s| !s.is_empty());
                    let sec_enc = match text("secret") {
                        Some(x) => {
                            check(x.len() >= 16 && x.len() <= 256)?;
                            h.cipher.encrypt("bot_wake_secret", x).map_err(|_| hidden())?
                        }
                        None => prev_secret,
                    };
                    let auth_enc = match text("auth_header") {
                        Some(x) => Some(h.cipher.encrypt("bot_wake_auth", x).map_err(|_| hidden())?),
                        None if v["keep_auth"] == true => prev_auth,
                        None => None,
                    };
                    let has_auth = auth_enc.is_some();
                    save_wake(&tx, bot, &as_role, &url_enc, &sec_enc, auth_enc.as_deref(), allow_private, now)
                    .map_err(|_| hidden())?;
                    json!({"ok": true, "has_auth_header": has_auth})
                }
                "bridge/wake/list" => {
                    let bot = field(&v, "bot")?;
                    let exists: bool = tx
                        .prepare("SELECT 1 FROM hub_account_bots WHERE id=?1 AND owner_user_id=?2")
                        .map_err(|_| hidden())?
                        .exists(params![bot, uid])
                        .map_err(|_| hidden())?;
                    check(exists)?;
                    let mut st = tx
                        .prepare(
                            "SELECT as_role,webhook_url_enc,allow_private,state,last_status,last_error,last_ring_at,auth_header_enc IS NOT NULL
                             FROM hub_bot_wakes WHERE bot_id=?1 ORDER BY as_role ASC",
                        )
                        .map_err(|_| hidden())?;
                    let wakes: Vec<Value> = st
                        .query_map([bot], |r| {
                            let url_enc: String = r.get(1)?;
                            let url = h.cipher.decrypt("bot_wake_url", &url_enc).unwrap_or_default();
                            Ok(json!({
                                "as_role": r.get::<_, String>(0)?,
                                "url": url,
                                "allow_private": r.get::<_, bool>(2)?,
                                "state": r.get::<_, String>(3)?,
                                "last_status": r.get::<_, Option<i64>>(4)?,
                                "last_error": r.get::<_, Option<String>>(5)?,
                                "last_ring_at": r.get::<_, Option<i64>>(6)?,
                                "has_auth_header": r.get::<_, bool>(7)?,
                            }))
                        })
                        .map_err(|_| hidden())?
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .map_err(|_| hidden())?;
                    let history: Vec<Value> = tx
                        .prepare("SELECT id,as_role,intent,status_code,latency_ms,ok,error,created_at FROM hub_bot_wake_history WHERE bot_id=?1 ORDER BY created_at DESC,id DESC LIMIT 20")
                        .and_then(|mut s| {
                            s.query_map([bot], |r| {
                                Ok(json!({
                                    "id": r.get::<_, String>(0)?, "as_role": r.get::<_, String>(1)?, "intent": r.get::<_, String>(2)?,
                                    "status_code": r.get::<_, Option<i64>>(3)?, "latency_ms": r.get::<_, Option<i64>>(4)?,
                                    "ok": r.get::<_, i64>(5)?, "error": r.get::<_, Option<String>>(6)?, "created_at": r.get::<_, i64>(7)?,
                                }))
                            })?
                            .collect()
                        })
                        .map_err(|_| hidden())?;
                    // shared：每个 Bot 只有一份配置，桌面端据此丢弃本机旧副本
                    json!({"wakes": wakes, "history": history, "shared": true})
                }
                "bridge/wake/ticket" => {
                    let bot = field(&v, "bot")?;
                    let (bname, bpub, confirmed): (String, Option<String>, i64) = tx
                        .query_row(
                            "SELECT bot_name,bot_pub_key,confirmed FROM hub_account_bots WHERE id=?1 AND owner_user_id=?2",
                            params![bot, uid],
                            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                        )
                        .map_err(|_| hidden())?;
                    check(confirmed == 1)?;
                    let display_name = if !bname.trim().is_empty() {
                        bname.as_str()
                    } else {
                        v["bot_name"].as_str().unwrap_or("Bot")
                    };
                    let fp = bpub.as_deref().map(fingerprint);
                    let (raw_ticket, expires_at) =
                        issue_hub_wake_ticket(&h, bot, &uid, display_name, fp, now)?;
                    json!({
                        "ticket": raw_ticket,
                        "path": format!("/wake/{raw_ticket}"),
                        "expires_at": expires_at,
                        "ttl_sec": WAKE_TICKET_TTL_MS / 1000
                    })
                }
                "bridge/wake/ticket/revoke" => {
                    let bot = field(&v, "bot")?;
                    let exists: bool = tx
                        .prepare("SELECT 1 FROM hub_account_bots WHERE id=?1 AND owner_user_id=?2")
                        .map_err(|_| hidden())?
                        .exists(params![bot, uid])
                        .map_err(|_| hidden())?;
                    check(exists)?;
                    let mut map = h
                        .bot_wake_tickets
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    map.retain(|_, item| item.bot_id != bot);
                    json!({"ok": true})
                }
                "bridge/wake/ticket/status" => {
                    let bot = field(&v, "bot")?;
                    let exists: bool = tx
                        .prepare("SELECT 1 FROM hub_account_bots WHERE id=?1 AND owner_user_id=?2")
                        .map_err(|_| hidden())?
                        .exists(params![bot, uid])
                        .map_err(|_| hidden())?;
                    check(exists)?;
                    let mut map = h
                        .bot_wake_tickets
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    map.retain(|_, item| item.expires_at > now);
                    let expires_at = map
                        .values()
                        .find(|item| item.bot_id == bot)
                        .map(|item| item.expires_at);
                    json!({"active": expires_at.is_some(), "expires_at": expires_at})
                }
                "bridge/wake/delete" => {
                    let bot = field(&v, "bot")?;
                    let as_role = v["as_role"].as_str().unwrap_or("");
                    let exists: bool = tx
                        .prepare("SELECT 1 FROM hub_account_bots WHERE id=?1 AND owner_user_id=?2")
                        .map_err(|_| hidden())?
                        .exists(params![bot, uid])
                        .map_err(|_| hidden())?;
                    check(exists)?;
                    if v["all"].as_bool().unwrap_or(false) {
                        tx.execute("DELETE FROM hub_bot_wakes WHERE bot_id=?1", [bot])
                            .map_err(|_| hidden())?;
                    } else {
                        tx.execute(
                            "DELETE FROM hub_bot_wakes WHERE bot_id=?1 AND as_role=?2",
                            params![bot, as_role],
                        )
                        .map_err(|_| hidden())?;
                    }
                    json!({"ok": true})
                }
                _ => return Err(hidden()),
            }
        } else {
            // Bot 认证端点
            let bot = field(&v, "bot")?;
            check(uuid::Uuid::parse_str(bot).is_ok())?;
            match action.as_str() {
                "pair/claim" => {
                    let f: Frame = serde_json::from_value(v.clone()).map_err(|_| hidden())?;
                    check(f.op == "pair/claim" && f.bot == bot)?;
                    f.verify(&f.sender, 300_000).map_err(|_| hidden())?;
                    let (uid, cdev, cpub, bpub, ticket, last_ticket, expires): (
                        String,
                        String,
                        String,
                        Option<String>,
                        Option<String>,
                        Option<String>,
                        i64,
                    ) = tx
                        .query_row(
                            "SELECT owner_user_id,creator_device_id,creator_device_pub,bot_pub_key,ticket_hash,last_claimed_ticket_hash,expires
                             FROM hub_account_bots
                             WHERE id=?1 AND owner_user_id NOT IN (SELECT user_id FROM disabled_users)",
                            [bot],
                            |r| {
                                Ok((
                                    r.get(0)?,
                                    r.get(1)?,
                                    r.get(2)?,
                                    r.get(3)?,
                                    r.get(4)?,
                                    r.get(5)?,
                                    r.get(6)?,
                                ))
                            },
                        )
                        .map_err(|_| hidden())?;
                    check(expires > now && f.recipient == cpub)?;
                    let th = sha(&token);
                    let token_hash = headers
                        .get("x-bot-token-hash")
                        .and_then(|val| val.to_str().ok())
                        .ok_or_else(hidden)?;
                    check(valid(token_hash, 64))?;
                    let is_first = bpub.is_none() && ticket.as_deref() == Some(th.as_str());
                    let is_idempotent = bpub.as_deref() == Some(f.sender.as_str())
                        && last_ticket.as_deref() == Some(th.as_str());
                    check(is_first || is_idempotent)?;
                    if is_first {
                        tx.execute(
                            "UPDATE hub_account_bots SET bot_pub_key=?1,ticket_hash=NULL,last_claimed_ticket_hash=?2,token_hash=?3 WHERE id=?4",
                            params![f.sender, th, token_hash, bot],
                        )
                        .map_err(|_| hidden())?;
                    }
                    // 投递至首台设备信箱以便桌面端读取 profile（如 Bot 名称）并展示六位码确认
                    tx.execute(
                        "INSERT OR IGNORE INTO hub_bot_mailbox(bot_id,device_id,direction,msg_id,ring,e2ee_frame,state,created_at,updated_at,expires_at)
                         VALUES(?1,?2,'to_device',?3,'',?4,'waiting',?5,?5,?6)",
                        params![bot, cdev, f.id, serde_json::to_vec(&f).unwrap(), now, expires],
                    )
                    .map_err(|_| hidden())?;
                    notify_owner = Some((uid, tx.last_insert_rowid()));
                    json!({
                        "bot": bot,
                        "creator_device_id": cdev,
                        "creator_device_pub": cpub,
                        "sas": sas(&cpub, &f.sender),
                        "fingerprint": fingerprint(&f.sender),
                    })
                }
                "catalog" => {
                    let (uid, _) = auth_bot_v2(&h, &tx, bot, &token)?;
                    let confirmed: bool = tx
                        .query_row(
                            "SELECT confirmed=1 FROM hub_account_bots WHERE id=?1",
                            [bot],
                            |r| r.get(0),
                        )
                        .map_err(|_| hidden())?;
                    let mut st = tx
                        .prepare(
                            "SELECT g.device_id,COALESCE(d.device_slug,g.device_id),COALESCE(d.os,''),g.device_pub_key,COALESCE(d.last_seen_at,g.updated_at),g.grant_version,g.sealed_catalog
                             FROM hub_bot_device_grants g
                             LEFT JOIN hub_owner_devices d ON d.owner_user_id=?1 AND d.device_id=g.device_id
                             WHERE g.bot_id=?2 ORDER BY g.updated_at DESC",
                        )
                        .map_err(|_| hidden())?;
                    let mut devices = Vec::new();
                    for r in st
                        .query_map(params![uid, bot], |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, String>(2)?,
                                r.get::<_, String>(3)?,
                                r.get::<_, i64>(4)?,
                                r.get::<_, i64>(5)?,
                                r.get::<_, Vec<u8>>(6)?,
                            ))
                        })
                        .map_err(|_| hidden())?
                    {
                        let (did, slug, os, dpub, last_seen, gv, bytes) = r.map_err(|_| hidden())?;
                        let catalog: Frame = serde_json::from_slice(&bytes).map_err(|_| hidden())?;
                        devices.push(json!({
                            "device_id": did,
                            "device_slug": slug,
                            "os": os,
                            "device_pub_key": dpub,
                            "last_seen_at": last_seen,
                            "online": now - last_seen <= ONLINE_WINDOW_MS,
                            "grant_version": gv,
                            "sealed_catalog": catalog,
                        }));
                    }
                    json!({"bot": bot, "confirmed": confirmed, "devices": devices})
                }
                "mail/send" => {
                    let (uid, bpub) = auth_bot_v2(&h, &tx, bot, &token)?;
                    let device_id = field(&v, "device_id")?;
                    let ring = v["ring"].as_str().unwrap_or("").chars().take(80).collect::<String>();
                    let ttl = v["ttl_ms"]
                        .as_i64()
                        .unwrap_or(DEFAULT_TO_DEVICE_TTL_MS)
                        .clamp(60_000, 7 * 86_400_000);
                    let frame: Frame = serde_json::from_value(v["frame"].clone()).map_err(|_| hidden())?;
                    let (dpub, last_seen): (String, i64) = tx
                        .query_row(
                            "SELECT g.device_pub_key,COALESCE(d.last_seen_at,0)
                             FROM hub_bot_device_grants g
                             LEFT JOIN hub_owner_devices d ON d.owner_user_id=?1 AND d.device_id=g.device_id
                             WHERE g.bot_id=?2 AND g.device_id=?3",
                            params![uid, bot, device_id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .map_err(|_| hidden())?;
                    check(frame.bot == bot && frame.recipient == dpub)?;
                    if frame.is_v2() {
                        check(frame.device.as_deref() == Some(device_id))?;
                    }
                    frame.verify(&bpub, 300_000).map_err(|_| hidden())?;
                    let size: i64 = tx
                        .query_row(
                            "SELECT coalesce(sum(length(e2ee_frame)),0) FROM hub_bot_mailbox WHERE bot_id=?1 AND expires_at>?2",
                            params![bot, now],
                            |r| r.get(0),
                        )
                        .map_err(|_| hidden())?;
                    check(size < MAILBOX_MAX_BYTES_PER_BOT)?;
                    let expires_at = now + ttl;
                    tx.execute(
                        "INSERT OR IGNORE INTO hub_bot_mailbox(bot_id,device_id,direction,msg_id,ring,e2ee_frame,state,created_at,updated_at,expires_at)
                         VALUES(?1,?2,'to_device',?3,?4,?5,'waiting',?6,?6,?7)",
                        params![bot, device_id, frame.id, ring, serde_json::to_vec(&frame).unwrap(), now, expires_at],
                    )
                    .map_err(|_| hidden())?;
                    let (seq, st): (i64, String) = tx
                        .query_row(
                            "SELECT seq,state FROM hub_bot_mailbox WHERE bot_id=?1 AND msg_id=?2 AND direction='to_device'",
                            params![bot, frame.id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .map_err(|_| hidden())?;
                    notify_owner = Some((uid, seq));
                    let online = now - last_seen <= ONLINE_WINDOW_MS;
                    json!({
                        "seq": seq,
                        "msg_id": frame.id,
                        "device_id": device_id,
                        "state": st,
                        "queued_offline": !online,
                        "expires_at": expires_at,
                    })
                }
                "mail/ack" => {
                    let _ = auth_bot_v2(&h, &tx, bot, &token)?;
                    let final_state = v["state"].as_str().unwrap_or("handled");
                    check(matches!(final_state, "handled" | "held" | "refused"))?;
                    let note = v["note"].as_str().map(|s| s.chars().take(500).collect::<String>());
                    let seqs: Vec<i64> = v["seqs"]
                        .as_array()
                        .ok_or_else(hidden)?
                        .iter()
                        .filter_map(|x| x.as_i64())
                        .collect();
                    check(!seqs.is_empty() && seqs.len() <= 100)?;
                    for seq in &seqs {
                        let cur: String = tx
                            .query_row(
                                "SELECT state FROM hub_bot_mailbox WHERE bot_id=?1 AND direction='to_bot' AND seq=?2",
                                params![bot, seq],
                                |r| r.get(0),
                            )
                            .map_err(|_| hidden())?;
                        if cur == final_state {
                            continue;
                        }
                        check(matches!(cur.as_str(), "waiting" | "taken"))?;
                        tx.execute(
                            "UPDATE hub_bot_mailbox SET state=?1,taken_until=NULL,ack_note=?2,updated_at=?3
                             WHERE bot_id=?4 AND direction='to_bot' AND seq=?5",
                            params![final_state, note, now, bot, seq],
                        )
                        .map_err(|_| hidden())?;
                    }
                    json!({"ok": true, "acked": seqs.len(), "state": final_state})
                }
                "mail/nack" => {
                    let _ = auth_bot_v2(&h, &tx, bot, &token)?;
                    let seqs: Vec<i64> = v["seqs"]
                        .as_array()
                        .ok_or_else(hidden)?
                        .iter()
                        .filter_map(|x| x.as_i64())
                        .collect();
                    check(!seqs.is_empty() && seqs.len() <= 100)?;
                    let mut released = 0usize;
                    for seq in &seqs {
                        released += tx
                            .execute(
                                "UPDATE hub_bot_mailbox SET state='waiting',taken_until=NULL,updated_at=?1
                                 WHERE bot_id=?2 AND direction='to_bot' AND seq=?3 AND state='taken'",
                                params![now, bot, seq],
                            )
                            .map_err(|_| hidden())?;
                    }
                    json!({"ok": true, "released": released})
                }
                "mail/status" => {
                    let _ = auth_bot_v2(&h, &tx, bot, &token)?;
                    let ids: Vec<String> = v["msg_ids"]
                        .as_array()
                        .ok_or_else(hidden)?
                        .iter()
                        .filter_map(|x| x.as_str().map(str::to_owned))
                        .collect();
                    check(!ids.is_empty() && ids.len() <= 100)?;
                    let mut items = Vec::new();
                    let mut st = tx
                        .prepare(
                            "SELECT seq,msg_id,device_id,direction,state,delivery_count,ack_note,updated_at,expires_at
                             FROM hub_bot_mailbox WHERE bot_id=?1 AND msg_id=?2",
                        )
                        .map_err(|_| hidden())?;
                    for mid in &ids {
                        for r in st
                            .query_map(params![bot, mid], |r| {
                                Ok(json!({
                                    "seq": r.get::<_, i64>(0)?,
                                    "msg_id": r.get::<_, String>(1)?,
                                    "device_id": r.get::<_, String>(2)?,
                                    "direction": r.get::<_, String>(3)?,
                                    "state": r.get::<_, String>(4)?,
                                    "delivery_count": r.get::<_, i64>(5)?,
                                    "ack_note": r.get::<_, Option<String>>(6)?,
                                    "updated_at": r.get::<_, i64>(7)?,
                                    "expires_at": r.get::<_, i64>(8)?,
                                }))
                            })
                            .map_err(|_| hidden())?
                        {
                            items.push(r.map_err(|_| hidden())?);
                        }
                    }
                    json!({"items": items})
                }
                "outbox/list" => {
                    let _ = auth_bot_v2(&h, &tx, bot, &token)?;
                    tx.execute(
                        "UPDATE hub_bot_mailbox SET state='expired',taken_until=NULL,updated_at=?1
                         WHERE bot_id=?2 AND direction='to_device' AND state='waiting' AND expires_at<=?1",
                        params![now, bot],
                    )
                    .map_err(|_| hidden())?;
                    let mut st = tx
                        .prepare(
                            "SELECT seq,msg_id,device_id,ring,state,created_at,expires_at
                             FROM hub_bot_mailbox
                             WHERE bot_id=?1 AND direction='to_device' AND state='waiting' AND expires_at>?2
                             ORDER BY seq ASC LIMIT 100",
                        )
                        .map_err(|_| hidden())?;
                    let items: Vec<Value> = st
                        .query_map(params![bot, now], |r| {
                            Ok(json!({
                                "seq": r.get::<_, i64>(0)?,
                                "msg_id": r.get::<_, String>(1)?,
                                "device_id": r.get::<_, String>(2)?,
                                "ring": r.get::<_, String>(3)?,
                                "state": r.get::<_, String>(4)?,
                                "created_at": r.get::<_, i64>(5)?,
                                "expires_at": r.get::<_, i64>(6)?,
                            }))
                        })
                        .map_err(|_| hidden())?
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .map_err(|_| hidden())?;
                    json!({"items": items})
                }
                "outbox/cancel" => {
                    let _ = auth_bot_v2(&h, &tx, bot, &token)?;
                    let msg_id = field(&v, "msg_id")?;
                    let n = tx
                        .execute(
                            "UPDATE hub_bot_mailbox SET state='expired',updated_at=?1
                             WHERE bot_id=?2 AND direction='to_device' AND msg_id=?3 AND state='waiting'",
                            params![now, bot, msg_id],
                        )
                        .map_err(|_| hidden())?;
                    check(n == 1)?;
                    json!({"ok": true, "msg_id": msg_id, "state": "expired"})
                }
                "rotate" => {
                    let _ = auth_bot_v2(&h, &tx, bot, &token)?;
                    let next_hash = field(&v, "next_hash")?;
                    check(valid(next_hash, 64))?;
                    tx.execute(
                        "UPDATE hub_account_bots SET next_hash=?1 WHERE id=?2",
                        params![next_hash, bot],
                    )
                    .map_err(|_| hidden())?;
                    json!({"ok": true})
                }
                "wake/ticket" => {
                    // 允许已确认 Bot 申请 30 分钟一次性链接转交主人填写 Webhook，Bot 自身不接触密钥
                    let (uid, bpub) = auth_bot_v2(&h, &tx, bot, &token)?;
                    let (bname, confirmed): (String, i64) = tx
                        .query_row(
                            "SELECT bot_name,confirmed FROM hub_account_bots WHERE id=?1",
                            [bot],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .map_err(|_| hidden())?;
                    check(confirmed == 1)?;
                    let (raw_ticket, expires_at) = issue_hub_wake_ticket(
                        &h,
                        bot,
                        &uid,
                        &bname,
                        Some(fingerprint(&bpub)),
                        now,
                    )?;
                    json!({
                        "ok": true,
                        "ticket": raw_ticket,
                        "path": format!("/wake/{raw_ticket}"),
                        "expires_at": expires_at,
                        "ttl_sec": WAKE_TICKET_TTL_MS / 1000
                    })
                }
                "wake/configure" => {
                    let _ = auth_bot_v2(&h, &tx, bot, &token)?;
                    let as_role = v["as_role"].as_str().unwrap_or("").trim().chars().take(80).collect::<String>();
                    let pasted = devpulse_core::wake_page::split_webhook(field(&v, "url")?).0;
                    let url_raw = pasted.as_str();
                    let allow_private = v["allow_private"]
                        .as_bool()
                        .unwrap_or_else(|| is_likely_private_wake_url(url_raw));
                    let url = validate_wake_url(url_raw, allow_private)?;
                    let (secret, secret_generated) = match v["secret"].as_str().map(str::trim) {
                        Some(s) if !s.is_empty() => (s.to_owned(), false),
                        _ => {
                            let bytes = devpulse_core::bot::random::<24>().map_err(|_| hidden())?;
                            (hex::encode(bytes), true)
                        }
                    };
                    check(secret.len() >= 16 && secret.len() <= 256)?;
                    let url_enc = h.cipher.encrypt("bot_wake_url", url.as_str()).map_err(|_| hidden())?;
                    let sec_enc = h.cipher.encrypt("bot_wake_secret", &secret).map_err(|_| hidden())?;
                    let auth_enc = devpulse_core::wake_page::auth_from_json(&v)
                        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e))?
                        .map(|s| h.cipher.encrypt("bot_wake_auth", &s))
                        .transpose()
                        .map_err(|_| hidden())?;
                    save_wake(&tx, bot, &as_role, &url_enc, &sec_enc, auth_enc.as_deref(), allow_private, now)
                    .map_err(|_| hidden())?;
                    json!({
                        "ok": true,
                        "url": url.as_str(),
                        "allow_private": allow_private,
                        "has_auth_header": auth_enc.is_some(),
                        "secret_generated": secret_generated,
                        "secret": if secret_generated { json!(secret) } else { Value::Null }
                    })
                }
                _ => return Err(hidden()),
            }
        };

        tx.commit().map_err(|_| hidden())?;
        res
    };

    if let Some((uid, seq)) = notify_owner {
        h.stream.notify_private_bot(uid, seq);
    }
    if let Some(bot_id) = notify_bot_mail {
        h.stream.notify_private_bot_mailbox(bot_id);
    }
    if let Some((uid, bot_id)) = notify_revoked {
        h.stream.notify_private_bot_revoked(uid, bot_id);
    }
    Ok(Json(result).into_response())
}

#[tokio::test]
async fn v2_multi_device_one_bot_bidirectional_e2ee_mailbox_and_offline_outbox() {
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
        let mut hm = HeaderMap::new();
        hm.insert("authorization", format!("Bearer {t}").parse().unwrap());
        hm
    };
    let call = |op: &str, t: &str, v: Value| {
        route_v2(State(h.clone()), Route(op.into()), headers(t), Json(v))
    };

    let bot_id = new_id();
    let dev_mac = Identity::generate().unwrap();
    let dev_win = Identity::generate().unwrap();
    let bot_key = Identity::generate().unwrap();

    // 1. 首台设备（Mac mini）注册账号级 Bot
    call(
        "bridge/bot/register",
        &own,
        json!({
            "bot": bot_id,
            "device_id": "dev-mac",
            "device_slug": "timonx-mac-mini",
            "os": "macos",
            "device_pub_key": dev_mac.public(),
            "ticket_hash": sha("tkt-1")
        }),
    )
    .await
    .unwrap();

    // 2. Bot 仅需配对一次（支持同公钥幂等重试）
    let claim_frame = bot_key
        .seal_v2(&bot_id, "dev-mac", &dev_mac.public(), "pair/claim", &json!({"profile":{"name":"Muse"}}))
        .unwrap();
    let mut claim_h = headers("tkt-1");
    claim_h.insert("x-bot-token-hash", sha("bot-tok").parse().unwrap());
    let r1 = route_v2(State(h.clone()), Route("pair/claim".into()), claim_h.clone(), Json(json!(claim_frame)))
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    // 同公钥重复提交幂等成功
    let r2 = route_v2(State(h.clone()), Route("pair/claim".into()), claim_h, Json(json!(claim_frame)))
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);

    // 非本人（含管理员）访问任意 bridge 端点恒返 404
    for tok in [&admin, &other] {
        for op in ["bridge/bot/confirm", "bridge/bot/grant", "bridge/bot/ungrant", "bridge/bot/revoke"] {
            assert_eq!(
                call(op, tok, json!({"bot": bot_id, "device_id": "dev-mac"})).await.unwrap_err().0,
                StatusCode::NOT_FOUND
            );
        }
    }

    // 3. 首台确认并上传加密设备目录卡
    call("bridge/bot/confirm", &own, json!({"bot": bot_id, "bot_name": "Muse"}))
        .await
        .unwrap();
    let cat_mac = dev_mac
        .seal_v2(&bot_id, "dev-mac", &bot_key.public(), "catalog", &json!({"projects":[{"name":"miaomo"}]}))
        .unwrap();
    call(
        "bridge/bot/grant",
        &own,
        json!({
            "bot": bot_id,
            "device_id": "dev-mac",
            "device_slug": "timonx-mac-mini",
            "os": "macos",
            "device_pub_key": dev_mac.public(),
            "grant_version": 1,
            "sealed_catalog": cat_mac
        }),
    )
    .await
    .unwrap();

    // 4. 第 2 台设备（Windows PC）免 CLI 配对，一键授权并上传自己的目录卡
    let cat_win = dev_win
        .seal_v2(&bot_id, "dev-win", &bot_key.public(), "catalog", &json!({"projects":[{"name":"win-app"}]}))
        .unwrap();
    call(
        "bridge/bot/grant",
        &own,
        json!({
            "bot": bot_id,
            "device_id": "dev-win",
            "device_slug": "timonx-pc",
            "os": "windows",
            "device_pub_key": dev_win.public(),
            "grant_version": 1,
            "sealed_catalog": cat_win
        }),
    )
    .await
    .unwrap();

    // 模拟 Windows 离线（将 last_seen_at 置为 10 分钟前）
    h.db()
        .execute(
            "UPDATE hub_owner_devices SET last_seen_at=?1 WHERE device_id='dev-win'",
            [now_ms() - 600_000],
        )
        .unwrap();

    // 5. Bot 1 RTT 拉取全量目录卡，同时解密看到 Mac（在线）和 Windows（离线）项目，且 Hub 记录真实 bot_last_seen_at
    let cat_resp = call("catalog", "bot-tok", json!({"bot": bot_id})).await.unwrap();
    let cat_body: Value = serde_json::from_slice(&axum::body::to_bytes(cat_resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    let devs = cat_body["devices"].as_array().unwrap();
    assert_eq!(devs.len(), 2);
    let list_resp = call("bridge/bot/list", &own, json!({})).await.unwrap();
    let list_body: Value = serde_json::from_slice(&axum::body::to_bytes(list_resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert!(list_body["bots"][0]["bot_last_seen_at"].as_i64().is_some());
    let win_dev = devs.iter().find(|d| d["device_id"] == "dev-win").unwrap();
    assert_eq!(win_dev["online"], false);
    let win_cat_frame: Frame = serde_json::from_value(win_dev["sealed_catalog"].clone()).unwrap();
    assert_eq!(
        bot_key.open_v2(&win_cat_frame, "dev-win", &dev_win.public(), 300_000).unwrap()["projects"][0]["name"],
        "win-app"
    );

    // 6. 双向邮局：Mac 主动推 to_bot 后即使合盖，Bot 立刻取信 + nack + 幂等 ack
    let msg_to_bot = dev_mac
        .seal_v2(&bot_id, "dev-mac", &bot_key.public(), "turn.start", &json!({"text":"build release"}))
        .unwrap();
    call(
        "bridge/mail/push",
        &own,
        json!({"bot": bot_id, "device_id": "dev-mac", "ring": "ops", "frame": msg_to_bot}),
    )
    .await
    .unwrap();
    let pull_resp = call("mail/pull", "bot-tok", json!({"bot": bot_id, "as_role": "ops", "take": true})).await.unwrap();
    let pull_body: Value = serde_json::from_slice(&axum::body::to_bytes(pull_resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    let seq = pull_body["items"][0]["seq"].as_i64().unwrap();
    assert_eq!(pull_body["items"][0]["state"], "taken");
    // nack 退回 waiting 后可重新领取，随后幂等 ack 两次
    call("mail/nack", "bot-tok", json!({"bot": bot_id, "seqs": [seq]})).await.unwrap();
    let repull = call("mail/pull", "bot-tok", json!({"bot": bot_id, "as_role": "ops", "take": true})).await.unwrap();
    let repull_body: Value = serde_json::from_slice(&axum::body::to_bytes(repull.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(repull_body["items"][0]["delivery_count"], 2);
    call("mail/ack", "bot-tok", json!({"bot": bot_id, "seqs": [seq], "state": "handled"})).await.unwrap();
    call("mail/ack", "bot-tok", json!({"bot": bot_id, "seqs": [seq], "state": "handled"})).await.unwrap();

    // 7. 离线投递：Bot 发指令给离线 Windows 立即返回 queued_offline=true，支持 outbox/list、唤醒领取与 mail/status
    let cmd_to_win = bot_key
        .seal_v2(&bot_id, "dev-win", &dev_win.public(), "owner/start", &json!({"text":"test win"}))
        .unwrap();
    let send_resp = call(
        "mail/send",
        "bot-tok",
        json!({"bot": bot_id, "device_id": "dev-win", "frame": cmd_to_win}),
    )
    .await
    .unwrap();
    let send_body: Value = serde_json::from_slice(&axum::body::to_bytes(send_resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(send_body["queued_offline"], true);
    assert_eq!(send_body["state"], "waiting");

    let ob_resp = call("outbox/list", "bot-tok", json!({"bot": bot_id})).await.unwrap();
    let ob_body: Value = serde_json::from_slice(&axum::body::to_bytes(ob_resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(ob_body["items"].as_array().unwrap().len(), 1);

    // Windows 醒来拉取并确认
    let win_pull = call("bridge/mail/pull", &own, json!({"bot": bot_id, "device_id": "dev-win"})).await.unwrap();
    let win_pull_body: Value = serde_json::from_slice(&axum::body::to_bytes(win_pull.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    let win_seq = win_pull_body["items"][0]["seq"].as_i64().unwrap();
    call("bridge/mail/ack", &own, json!({"bot": bot_id, "device_id": "dev-win", "seqs": [win_seq], "state": "handled"}))
        .await
        .unwrap();

    let st_resp = call("mail/status", "bot-tok", json!({"bot": bot_id, "msg_ids": [cmd_to_win.id]})).await.unwrap();
    let st_body: Value = serde_json::from_slice(&axum::body::to_bytes(st_resp.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(st_body["items"][0]["state"], "handled");

    // 8. 备份与恢复保留 v2 账号级 Bot 与多设备授权目录卡
    let snap = snapshots(&h.db()).unwrap();
    assert!(snap.iter().any(|(k, _, _)| k == &format!("botv2:{bot_id}")));
    let recovered = Hub::open(std::path::Path::new(":memory:")).unwrap();
    recovered
        .db()
        .execute("INSERT INTO users VALUES('owner','owner','owner','hash','member',0,NULL)", [])
        .unwrap();
    for (_, _, payload) in &snap {
        restore(&recovered.db(), payload).unwrap();
    }
    let rec_grants: i64 = recovered
        .db()
        .query_row("SELECT count(*) FROM hub_bot_device_grants WHERE bot_id=?1", [&bot_id], |r| r.get(0))
        .unwrap();
    assert_eq!(rec_grants, 2);

    // 9. 单机撤权（仅移除 Windows，不影响 Mac）与全局吊销
    call("bridge/bot/ungrant", &own, json!({"bot": bot_id, "device_id": "dev-win"})).await.unwrap();
    let cat2 = call("catalog", "bot-tok", json!({"bot": bot_id})).await.unwrap();
    let cat2_body: Value = serde_json::from_slice(&axum::body::to_bytes(cat2.into_body(), 1024 * 1024).await.unwrap()).unwrap();
    assert_eq!(cat2_body["devices"].as_array().unwrap().len(), 1);
    assert_eq!(cat2_body["devices"][0]["device_id"], "dev-mac");

    call("bridge/bot/revoke", &own, json!({"bot": bot_id})).await.unwrap();
    assert_eq!(call("catalog", "bot-tok", json!({"bot": bot_id})).await.unwrap_err().0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn v2_one_time_wake_link_owner_and_bot_flow() {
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
    let headers = |t: &str| {
        let mut hd = HeaderMap::new();
        hd.insert("authorization", format!("Bearer {t}").parse().unwrap());
        hd
    };
    let call = |op: &str, t: &str, v: Value| {
        route_v2(State(h.clone()), Route(op.into()), headers(t), Json(v))
    };

    let bot_id = new_id();
    let mac_key = Identity::generate().unwrap();
    let bot_key = Identity::generate().unwrap();
    call(
        "bridge/bot/register",
        &own,
        json!({
            "bot": bot_id,
            "device_id": "dev-mac",
            "device_slug": "timonx-mac-mini",
            "device_pub_key": mac_key.public(),
            "ticket_hash": sha("pair-ticket")
        }),
    )
    .await
    .unwrap();
    let claim = bot_key
        .seal_v2(
            &bot_id,
            "dev-mac",
            &mac_key.public(),
            "pair/claim",
            &json!({"token":"pair-ticket","token_hash":sha("bot-tok"),"profile":{"name":"Muse"}}),
        )
        .unwrap();
    let mut hd = headers("pair-ticket");
    hd.insert("x-bot-token-hash", sha("bot-tok").parse().unwrap());
    hd.insert("x-bot-name", "Muse".parse().unwrap());
    route_v2(State(h.clone()), Route("pair/claim".into()), hd, Json(json!(claim)))
        .await
        .unwrap();
    call("bridge/bot/confirm", &own, json!({"bot": bot_id, "bot_name": "Muse"}))
        .await
        .unwrap();

    // 1. 非本人（含管理员）无法生成一次性唤醒链接
    assert_eq!(
        call("bridge/wake/ticket", &admin, json!({"bot": bot_id}))
            .await
            .unwrap_err()
            .0,
        StatusCode::NOT_FOUND
    );

    // 2. 本人签发 30 分钟一次性链接 -> GET 返回 200 HTML -> 非法 POST 返回 400 不消费 -> 合法 POST 消费并加密落库
    let t_resp = call("bridge/wake/ticket", &own, json!({"bot": bot_id}))
        .await
        .unwrap();
    let t_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(t_resp.into_body(), 1024 * 1024).await.unwrap(),
    )
    .unwrap();
    let raw_ticket = t_body["ticket"].as_str().unwrap().to_string();
    assert_eq!(t_body["path"], format!("/wake/{raw_ticket}"));
    assert_eq!(t_body["ttl_sec"], 1800);

    let page = wake_page(State(h.clone()), Route(raw_ticket.clone())).await;
    assert_eq!(page.status(), StatusCode::OK);
    let html = String::from_utf8(
        axum::body::to_bytes(page.into_body(), 1024 * 1024).await.unwrap().to_vec(),
    )
    .unwrap();
    assert!(html.contains("Muse"));
    assert!(html.contains("id=\"wakeForm\""));

    // 非法输入（密钥不足 16 位）返回 400 且票据仍然有效
    let bad = wake_submit(
        State(h.clone()),
        Route(raw_ticket.clone()),
        Json(json!({"url": "https://example.com/wake", "secret": "too-short"})),
    )
    .await;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    let sink = axum::Router::new().route("/wake", axum::routing::post(|| async { StatusCode::ACCEPTED }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook = format!("http://{}/wake", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, sink).await.unwrap() });

    // 合法提交成功并立即作废票据
    let ok = wake_submit(
        State(h.clone()),
        Route(raw_ticket.clone()),
        Json(json!({
            "url": hook,
            "secret": "0123456789abcdef0123456789abcdef",
            "auth_header": "Bearer hub-secret-token",
            "as_role": "ops"
        })),
    )
    .await;
    assert_eq!(ok.status(), StatusCode::OK);

    // 重放 GET / POST 均返回 410 Gone
    assert_eq!(
        wake_page(State(h.clone()), Route(raw_ticket.clone())).await.status(),
        StatusCode::GONE
    );
    assert_eq!(
        wake_submit(
            State(h.clone()),
            Route(raw_ticket.clone()),
            Json(json!({"url": "https://example.com/wake", "secret": "0123456789abcdef0123456789abcdef"})),
        )
        .await
        .status(),
        StatusCode::GONE
    );

    // bridge/wake/list 返回解密后的 owner URL（不泄露 secret / auth_header）
    let list_resp = call("bridge/wake/list", &own, json!({"bot": bot_id}))
        .await
        .unwrap();
    let list_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(list_resp.into_body(), 1024 * 1024).await.unwrap(),
    )
    .unwrap();
    assert_eq!(list_body["wakes"][0]["url"], hook);
    assert_eq!(list_body["wakes"][0]["has_auth_header"], true);
    assert_eq!(list_body["wakes"][0]["as_role"], "ops");

    // 3. Bot 自身申请一次性链接，Owner 可查状态并一键作废；同时验证仅传 URL（省略密钥与内网开关）自动补齐
    let bot_t_resp = call("wake/ticket", "bot-tok", json!({"bot": bot_id}))
        .await
        .unwrap();
    let bot_t_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(bot_t_resp.into_body(), 1024 * 1024).await.unwrap(),
    )
    .unwrap();
    let bot_ticket = bot_t_body["ticket"].as_str().unwrap().to_string();

    let st_resp = call("bridge/wake/ticket/status", &own, json!({"bot": bot_id}))
        .await
        .unwrap();
    let st_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(st_resp.into_body(), 1024 * 1024).await.unwrap(),
    )
    .unwrap();
    assert_eq!(st_body["active"], true);

    call("bridge/wake/ticket/revoke", &own, json!({"bot": bot_id}))
        .await
        .unwrap();
    assert_eq!(
        wake_page(State(h.clone()), Route(bot_ticket)).await.status(),
        StatusCode::GONE
    );

    // 4. 极简提交：仅填本机地址（省略 secret 与 allow_private），自动生成 48 位密钥并放行本机回环
    let min_t_resp = call("bridge/wake/ticket", &own, json!({"bot": bot_id}))
        .await
        .unwrap();
    let min_t_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(min_t_resp.into_body(), 1024 * 1024).await.unwrap(),
    )
    .unwrap();
    let min_ticket = min_t_body["ticket"].as_str().unwrap().to_string();
    let min_ok = wake_submit(
        State(h.clone()),
        Route(min_ticket),
        Json(json!({"url": hook})),
    )
    .await;
    assert_eq!(min_ok.status(), StatusCode::OK);
    let min_body: Value = serde_json::from_slice(
        &axum::body::to_bytes(min_ok.into_body(), 1024 * 1024).await.unwrap(),
    )
    .unwrap();
    assert_eq!(min_body["allow_private"], true);
    assert_eq!(min_body["secret_generated"], true);
    assert_eq!(min_body["secret"].as_str().unwrap().len(), 48);
}
