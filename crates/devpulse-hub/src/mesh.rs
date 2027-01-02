use super::*;
use devpulse_core::{bot::Frame, ids::new_id, mesh::Room};
use std::collections::BTreeMap;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS hub_room_actors(id TEXT PRIMARY KEY,project TEXT NOT NULL,user_id TEXT,name TEXT NOT NULL,pubkey TEXT NOT NULL,credential TEXT UNIQUE,UNIQUE(project,pubkey));
CREATE TABLE IF NOT EXISTS hub_rooms(id TEXT PRIMARY KEY,project TEXT NOT NULL,state TEXT NOT NULL,updated INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS room_project ON hub_rooms(project,updated);
CREATE TABLE IF NOT EXISTS hub_room_members(room TEXT,actor TEXT,PRIMARY KEY(room,actor));
CREATE TABLE IF NOT EXISTS hub_room_envelopes(event TEXT,recipient TEXT,room TEXT,sender TEXT,frame TEXT NOT NULL,PRIMARY KEY(event,recipient));
CREATE INDEX IF NOT EXISTS room_mail ON hub_room_envelopes(room,recipient);
CREATE TABLE IF NOT EXISTS hub_room_claims(ticket TEXT PRIMARY KEY,expires INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS hub_room_tickets(id TEXT PRIMARY KEY,room TEXT,actor TEXT,expires INTEGER);
CREATE TABLE IF NOT EXISTS hub_room_key_envelopes(room TEXT,actor TEXT,epoch INTEGER,wrapped TEXT,PRIMARY KEY(room,actor,epoch));
"#;
fn hidden() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "房间或成员不可用".into())
}
fn check(ok: bool) -> Result<(), ApiError> {
    ok.then_some(()).ok_or_else(hidden)
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str, ApiError> {
    devpulse_core::mesh::field(v, k).map_err(|_| hidden())
}
fn keys(db: &Connection, id: &str, owner: &str) -> Result<BTreeMap<String, String>, ApiError> {
    let mut s=db.prepare("SELECT a.id,a.pubkey FROM hub_room_members m JOIN hub_room_actors a ON m.actor=a.id JOIN hub_rooms r ON m.room=r.id AND r.project=a.project WHERE m.room=?1 AND r.project='personal/'||?2 AND (a.user_id=?2 OR (a.user_id IS NULL AND EXISTS(SELECT 1 FROM hub_account_bots b WHERE b.id=a.id AND b.owner_user_id=?2 AND b.confirmed=1 AND NOT EXISTS(SELECT 1 FROM hub_mcp_connectors c WHERE c.bot_id=b.id) AND b.bot_pub_key=a.pubkey)))")?;
    Ok(
        s.query_map(params![id, owner], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?,
    )
}
pub async fn route(State(h): State<Hub>, headers: HeaderMap, Json(v): Json<Value>) -> ApiResult {
    // The caller cannot select a project or another account, including as admin.
    check(v["project"] == "personal")?;
    let op = field(&v, "op")?;
    let mut db = h.db();
    let tx = db.transaction()?;
    ensure_open(&tx)?;
    let key = field(&v, "key")?;
    check(key.len() == 128 && key.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let bot = v["bot"] == true;
    // Personal namespaces are derived solely from the authenticated owner.
    let uid = if bot {
        let (uid, public) =
            private_bots::auth_bot_v2(&h, &tx, field(&v, "binding")?, bearer(&headers)?)?;
        check(public == key)?;
        uid
    } else {
        h.auth_db(&tx, &headers)?.id
    };
    let private_id = format!("personal/{uid}");
    tx.execute("DELETE FROM hub_room_actors WHERE project=?1 AND user_id IS NULL AND NOT EXISTS(SELECT 1 FROM hub_account_bots b WHERE b.id=hub_room_actors.id AND b.owner_user_id=?2 AND b.confirmed=1 AND NOT EXISTS(SELECT 1 FROM hub_mcp_connectors c WHERE c.bot_id=b.id) AND b.bot_pub_key=hub_room_actors.pubkey AND EXISTS(SELECT 1 FROM hub_bot_device_grants WHERE bot_id=b.id))",params![private_id,uid])?;
    tx.execute("INSERT OR IGNORE INTO hub_room_actors SELECT id,?1,NULL,coalesce(bot_name,'Bot'),bot_pub_key,NULL FROM hub_account_bots b WHERE owner_user_id=?2 AND confirmed=1 AND NOT EXISTS(SELECT 1 FROM hub_mcp_connectors c WHERE c.bot_id=b.id) AND bot_pub_key IS NOT NULL AND EXISTS(SELECT 1 FROM hub_bot_device_grants WHERE bot_id=b.id)",params![private_id,uid])?;
    let project = private_id.as_str();
    let actor = if bot {
        check(matches!(op, "reply" | "list" | "claim"))?;
        tx.query_row("SELECT id FROM hub_room_actors WHERE project=? AND pubkey=? AND id=? AND user_id IS NULL",params![project,key,field(&v,"binding")?],|r|r.get::<_,String>(0)).optional()?.ok_or_else(hidden)?
    } else {
        check(matches!(
            op,
            "list" | "create" | "send" | "configure" | "stop" | "conclude" | "archive" | "unarchive" | "delete"
        ))?;
        tx.execute(
            "INSERT OR IGNORE INTO hub_room_actors VALUES(?,?,?,?,?,NULL)",
            params![new_id(), project, uid, "", key],
        )?;
        tx.query_row(
            "SELECT id FROM hub_room_actors WHERE project=? AND pubkey=? AND user_id=?",
            params![project, key, uid],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .ok_or_else(hidden)?
    };
    if op == "claim" {
        check(bot)?;
        let count=tx.execute("INSERT OR IGNORE INTO hub_room_claims SELECT id,expires FROM hub_room_tickets WHERE actor=? AND id=? AND expires>?",params![actor,field(&v,"ticket")?,now_ms()])?;
        tx.commit()?;
        return Ok(Json(json!(count == 1)));
    }
    if op == "list" {
        let mut rooms = vec![];
        let mut s=tx.prepare("SELECT r.id,r.state FROM hub_rooms r JOIN hub_room_members m ON m.room=r.id WHERE r.project=? AND m.actor=? ORDER BY updated DESC")?;
        for row in s.query_map(params![project, actor], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (id, state) = row?;
            let room: Value = serde_json::from_str(&state).map_err(|_| hidden())?;
            if bot
                && !room["pending"].as_array().is_some_and(|ts| {
                    ts.iter().any(|t| {
                        t["bot"] == actor && t["expires"].as_i64().unwrap_or_default() > now_ms()
                    })
                })
            {
                continue;
            }
            let mut es=tx.prepare("SELECT frame,sender FROM hub_room_envelopes WHERE room=? AND recipient=? ORDER BY rowid DESC LIMIT 100")?;
            let events=es.query_map(params![id,actor],|r|Ok(json!({"frame":serde_json::from_str::<Value>(&r.get::<_,String>(0)?).unwrap_or_default(),"sender":r.get::<_,String>(1)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let roster = keys(&tx, &id, &uid)?;
            rooms.push(json!({"room":room,"events":events,"keys":roster}));
        }
        drop(s);
        if bot {
            tx.commit()?;
            return Ok(Json(json!({"actor":actor,"rooms":rooms,"bots":[]})));
        }
        let mut s = tx.prepare(
            "SELECT id,name,pubkey FROM hub_room_actors WHERE project=? AND user_id IS NULL",
        )?;
        let bots=s.query_map([project],|r|Ok(json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"key":r.get::<_,String>(2)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        drop(s);
        tx.commit()?;
        return Ok(Json(json!({"actor":actor,"rooms":rooms,"bots":bots})));
    }
    let mut room: Room = if op == "create" {
        let mut room = Room::create(&v).map_err(|_| hidden())?;
        room.project = None;
        for b in &room.members {
            check(tx.execute("INSERT INTO hub_room_members SELECT ?,id FROM hub_room_actors WHERE project=? AND id=? AND user_id IS NULL",params![room.id,project,b])?==1)?;
        }
        tx.execute("INSERT INTO hub_room_members SELECT ?,id FROM hub_room_actors WHERE project=? AND user_id=?",params![room.id,project,uid])?;
        room
    } else {
        let id = field(&v, "id")?;
        let state: String = tx
            .query_row(
                "SELECT state FROM hub_rooms WHERE id=? AND project=?",
                params![id, project],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(hidden)?;
        let recipients = keys(&tx, id, &uid)?;
        check(recipients.contains_key(&actor))?;
        if !bot && op == "delete" {
            tx.execute("DELETE FROM hub_room_tickets WHERE room=?", [id])?;
            tx.execute("DELETE FROM hub_room_envelopes WHERE room=?", [id])?;
            tx.execute("DELETE FROM hub_room_key_envelopes WHERE room=?", [id])?;
            tx.execute("DELETE FROM hub_room_members WHERE room=?", [id])?;
            tx.execute(
                "DELETE FROM hub_rooms WHERE id=? AND project=?",
                params![id, project],
            )?;
            tx.commit()?;
            return Ok(Json(json!(true)));
        }
        let mut room: Room = serde_json::from_str(&state).map_err(|_| hidden())?;
        if !matches!(op, "stop" | "archive" | "unarchive") {
            check(room.members.iter().all(|id| recipients.contains_key(id)))?;
        }
        let mut input = json!({"target":v["target"],"roundtable":v["roundtable"],"mention":v["mention"],"ticket":v["ticket"],"pass":v["pass"],"lead":v["lead"],"rounds":v["rounds"]});
        if matches!(op, "send" | "conclude") || (bot && v["pass"] != true) {
            let event = field(&v, "event")?;
            check(event.len() == 36 && event.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))?;
            for (member, public) in recipients {
                let f: Frame =
                    serde_json::from_value(v["frames"][&member].clone()).map_err(|_| hidden())?;
                check(
                    f.recipient == public
                        && f.bot == id
                        && f.device.as_deref() == Some(event)
                        && (96..=32096).contains(&f.sealed.len())
                        && f.op == "room.message"
                        && f.v == Some(3),
                )?;
                f.verify(key, 300000).map_err(|_| hidden())?;
                tx.execute(
                    "INSERT INTO hub_room_envelopes VALUES(?,?,?,?,?)",
                    params![event, member, id, key, json!(f).to_string()],
                )?;
            }
            input["text"] = json!(event);
        }
        if bot {
            room.reply(&actor, &input).map_err(|_| hidden())?;
        } else {
            check(matches!(
                op,
                "send" | "stop" | "conclude" | "configure" | "archive" | "unarchive"
            ))?;
            room.owner(op, &input).map_err(|_| hidden())?;
            if matches!(op, "send" | "conclude")
                && let Some(last) = room.history.last_mut()
            {
                last.author = actor.clone();
            }
        }
        room
    };
    if room.history.len() > 100 {
        room.history.remove(0);
    }
    let old: Vec<String> = tx
        .prepare("SELECT id FROM hub_room_tickets WHERE room=?")?
        .query_map([&room.id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    tx.execute("DELETE FROM hub_room_tickets WHERE room=?", [&room.id])?;
    for t in &room.pending {
        if !old.contains(&t.id) {
            tx.execute(
                "INSERT OR REPLACE INTO wake_tickets VALUES(?, 'mesh','',1,?,?)",
                params![t.bot, now_ms(), t.id],
            )?;
        }
        tx.execute(
            "INSERT INTO hub_room_tickets VALUES(?,?,?,?)",
            params![t.id, room.id, t.bot, t.expires],
        )?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO hub_rooms VALUES(?,?,?,?)",
        params![room.id, project, json!(room).to_string(), now_ms()],
    )?;
    tx.commit()?;
    Ok(Json(json!(room.id)))
}
#[tokio::test]
async fn personal_mail_is_owner_scoped_and_does_not_need_online_desktop() {
    use devpulse_core::{
        bot::{Identity, hash},
        mesh::{decrypt_events, encrypt_event},
    };
    let h = Hub::open(std::path::Path::new(":memory:")).unwrap();
    let auth = |uid: &str| {
        let db = h.db();
        db.execute(
            "INSERT INTO users VALUES (?1,?1,?1,'hash',CASE WHEN ?1='first' THEN 'member' ELSE 'admin' END,0,NULL)",
            params![uid],
        )
        .unwrap();
        h.issue_token(&db, uid, None).unwrap()
    };
    let user = auth("first");
    let other = auth("second");
    let key = Identity::generate().unwrap();
    let bot = Identity::generate().unwrap();
    h.db().execute("INSERT INTO hub_account_bots(id,owner_user_id,creator_device_id,creator_device_pub,bot_pub_key,token_hash,confirmed,created_at,expires) VALUES('b','first','d',?,?,?,1,0,0)",params![key.public(),bot.public(),hash("bot")]).unwrap();
    h.db()
        .execute(
            "INSERT INTO hub_bot_device_grants VALUES('b','d',?,1,zeroblob(64),0)",
            [key.public()],
        )
        .unwrap();
    let call = |token: &str, mut v: Value| {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        if v["project"].is_null() {
            v["project"] = json!("personal");
        }
        route(State(h.clone()), headers, Json(v))
    };
    let list = json!({"key":key.public(),"op":"list"});
    h.db()
        .execute(
            "INSERT INTO hub_mcp_connectors(bot_id,identity_enc,created_at) VALUES('b','test',0)",
            [],
        )
        .unwrap();
    assert_eq!(
        call(&user, list.clone()).await.unwrap().0["bots"],
        json!([])
    );
    h.db()
        .execute("DELETE FROM hub_mcp_connectors WHERE bot_id='b'", [])
        .unwrap();
    let id = call(
        &user,
        json!({"key":key.public(),"op":"create","members":["b"],"lead":"b","name":"room"}),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(
        call(&other, list.clone()).await.unwrap().0["rooms"],
        json!([])
    );
    for project in ["team-project", "personal/first"] {
        assert!(
            call(
                &other,
                json!({"op":"list","project":project,"key":key.public()})
            )
            .await
            .is_err()
        );
    }
    assert!(
        call(&other, json!({"op":"stop","id":id,"key":key.public()}))
            .await
            .is_err()
    );
    assert!(
        call(
            &other,
            json!({"op":"create","name":"x","members":["b"],"lead":"b","key":key.public()})
        )
        .await
        .is_err()
    );
    assert!(
        call(&other, json!({"op":"bind","key":key.public()}))
            .await
            .is_err()
    );
    let entry = call(&user, list).await.unwrap().0["rooms"][0].clone();
    let mut msg = encrypt_event(&key, id.as_str().unwrap(), &entry["keys"], "hello").unwrap();
    msg["op"] = json!("send");
    msg["key"] = json!(key.public());
    msg["id"] = id.clone();
    assert!(call(&user, msg).await.is_ok());
    let bot_list = json!({"op":"list","bot":true,"binding":"b","key":bot.public()});
    let view = call("bot", bot_list.clone()).await.unwrap().0["rooms"][0].clone();
    let mut decrypted = view.clone();
    decrypt_events(&bot, &mut decrypted).unwrap();
    assert_eq!(decrypted["room"]["history"][0]["text"], "hello");
    let snapshot = snapshots(&h.db()).unwrap().remove(0);
    assert!(snapshot.1.is_empty());
    assert!(!snapshot.2.to_string().contains("hello"));
    let fresh = Hub::open(std::path::Path::new(":memory:")).unwrap();
    restore(&fresh.db(), &snapshot.2).unwrap();
    assert_eq!(snapshots(&fresh.db()).unwrap()[0].2, snapshot.2);
    let ticket = &view["room"]["pending"][0]["id"];
    assert!(ticket.is_string());
    let claim = json!({"op":"claim","key":bot.public(),"bot":true,"binding":"b","ticket":ticket});
    assert_eq!(call("bot", claim.clone()).await.unwrap().0, json!(true));
    assert_eq!(call("bot", claim).await.unwrap().0, json!(false));
    let pass = json!({"op":"reply","key":bot.public(),"bot":true,"binding":"b","ticket":ticket,"id":id,"pass":true});
    assert!(call("bot", pass.clone()).await.is_ok());
    assert!(call("bot", pass).await.is_err());
    // 非本人不可归档或删除；本人可归档、取消归档、删除（即便 Bot 授权已撤销）
    assert!(
        call(&other, json!({"op":"archive","id":id,"key":key.public()}))
            .await
            .is_err()
    );
    assert!(
        call(&other, json!({"op":"delete","id":id,"key":key.public()}))
            .await
            .is_err()
    );
    assert!(
        call(&user, json!({"op":"archive","id":id,"key":key.public()}))
            .await
            .is_ok()
    );
    assert_eq!(
        call(&user, json!({"key":key.public(),"op":"list"}))
            .await
            .unwrap()
            .0["rooms"][0]["room"]["archived"],
        json!(true)
    );
    assert!(
        call(&user, json!({"op":"unarchive","id":id,"key":key.public()}))
            .await
            .is_ok()
    );
    assert_eq!(
        call(&user, json!({"key":key.public(),"op":"list"}))
            .await
            .unwrap()
            .0["rooms"][0]["room"]["archived"],
        json!(false)
    );
    h.db()
        .execute("DELETE FROM hub_bot_device_grants", [])
        .unwrap();
    assert!(call("bot", bot_list).await.is_err());
    assert!(
        call(&user, json!({"op":"delete","id":id,"key":key.public()}))
            .await
            .is_ok()
    );
    assert_eq!(
        call(&user, json!({"key":key.public(),"op":"list"}))
            .await
            .unwrap()
            .0["rooms"],
        json!([])
    );
}

// Restore-only L2 stream. No project participant receives another user's device directory.
// Column names and table names are fixed by the binary, never taken from an imported snapshot.
const TABLES: &[(&str, &str)] = &[
    (
        "hub_room_actors",
        "id,project,user_id,name,pubkey,credential",
    ),
    ("hub_rooms", "id,project,state,updated"),
    ("hub_room_members", "room,actor"),
    ("hub_room_tickets", "id,room,actor,expires"),
    ("hub_room_envelopes", "event,recipient,room,sender,frame"),
    ("hub_room_key_envelopes", "room,actor,epoch,wrapped"),
];
pub fn snapshots(db: &Connection) -> Result<Vec<(String, Vec<String>, Value)>, ApiError> {
    let mut value = json!({"kind":"l2_rooms"});
    for &(table, columns) in TABLES {
        let mut stmt = db.prepare(&format!(
            "SELECT json_array({columns}) FROM {table} ORDER BY rowid"
        ))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !rows.is_empty() {
            value[table] = json!(rows);
        }
    }
    if value["hub_room_actors"].is_null() {
        return Ok(vec![]);
    }
    Ok(vec![("mesh-rooms".into(), vec![], value)])
}
pub fn restore(db: &Connection, v: &Value) -> Result<(), ApiError> {
    for &(table, columns) in TABLES {
        let expr = columns
            .split(',')
            .enumerate()
            .map(|(i, _)| format!("json_extract(?1,'$[{i}]')"))
            .collect::<Vec<_>>()
            .join(",");
        let mut stmt = db.prepare(&format!(
            "INSERT OR IGNORE INTO {table}({columns}) SELECT {expr}"
        ))?;
        for row in v[table].as_array().into_iter().flatten() {
            stmt.execute([row.as_str().ok_or_else(hidden)?])?;
        }
    }
    Ok(())
}
