use super::*;
use devpulse_core::{
    bot::{Frame, hash},
    ids::new_id,
    mesh::Room,
};
use std::collections::BTreeMap;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS hub_room_actors(id TEXT PRIMARY KEY,project TEXT NOT NULL,user_id TEXT,name TEXT NOT NULL,pubkey TEXT NOT NULL,credential TEXT UNIQUE,UNIQUE(project,pubkey));
CREATE TABLE IF NOT EXISTS hub_rooms(id TEXT PRIMARY KEY,project TEXT NOT NULL,state TEXT NOT NULL,updated INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS room_project ON hub_rooms(project,updated);
CREATE TABLE IF NOT EXISTS hub_room_members(room TEXT,actor TEXT,PRIMARY KEY(room,actor));
CREATE TABLE IF NOT EXISTS hub_room_envelopes(event TEXT,recipient TEXT,room TEXT,sender TEXT,frame TEXT NOT NULL,PRIMARY KEY(event,recipient));
CREATE INDEX IF NOT EXISTS room_mail ON hub_room_envelopes(room,recipient);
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
fn keys(db: &Connection, id: &str) -> Result<BTreeMap<String, String>, ApiError> {
    let mut s=db.prepare("SELECT a.id,a.pubkey,a.user_id,a.project FROM hub_room_members m JOIN hub_room_actors a ON a.id=m.actor WHERE m.room=? AND NOT EXISTS(SELECT 1 FROM disabled_users WHERE user_id=a.user_id)")?;
    let mut out = BTreeMap::new();
    for row in s.query_map([id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, String>(3)?,
        ))
    })? {
        let (actor, key, user, project) = row?;
        if let Some(uid) = user
            && !projects::can_access_project(db, &uid, &project)?
        {
            continue;
        }
        out.insert(actor, key);
    }
    Ok(out)
}
pub async fn route(State(h): State<Hub>, headers: HeaderMap, Json(v): Json<Value>) -> ApiResult {
    let project = field(&v, "project")?;
    let op = field(&v, "op")?;
    let mut db = h.db();
    let tx = db.transaction()?;
    let key = field(&v, "key")?;
    check(key.len() == 128 && key.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let bot = v["bot"] == true;
    let actor = if bot {
        let token = bearer(&headers)?;
        check(matches!(op, "list" | "reply"))?;
        tx.query_row("SELECT id FROM hub_room_actors WHERE project=? AND pubkey=? AND credential=? AND user_id IS NULL AND EXISTS(SELECT 1 FROM hub_projects WHERE id=? AND archived_at IS NULL)",params![project,key,hash(token),project],|r|r.get::<_,String>(0)).optional()?.ok_or_else(hidden)?
    } else {
        let user = h.auth_db(&tx, &headers)?;
        if op == "bind" || op == "unbind" {
            check(user.role == "admin" && projects::can_manage_project(&tx, &user, project)?)?;
            if op == "bind" {
                let digest = field(&v, "digest")?;
                check(digest.len() == 64 && digest.bytes().all(|c| c.is_ascii_hexdigit()))?;
                check(!tx.query_row("SELECT EXISTS(SELECT 1 FROM hub_account_bots WHERE bot_pub_key=?1 UNION SELECT 1 FROM hub_room_actors WHERE pubkey=?1)",[key],|r|r.get::<_,bool>(0))?)?;
                tx.execute(
                    "INSERT INTO hub_room_actors VALUES(?,?,NULL,?,?,?)",
                    params![
                        new_id(),
                        project,
                        field(&v, "name")?.chars().take(48).collect::<String>(),
                        key,
                        digest
                    ],
                )?;
            } else {
                tx.execute(
                    "DELETE FROM hub_room_actors WHERE project=? AND pubkey=? AND user_id IS NULL",
                    params![project, key],
                )?;
            }
            tx.commit()?;
            return Ok(Json(json!(true)));
        }
        check(projects::can_access_project(&tx, &user.id, project)?)?;
        tx.execute(
            "INSERT OR IGNORE INTO hub_room_actors VALUES(?,?,?,?,?,NULL)",
            params![new_id(), project, user.id, user.display_name, key],
        )?;
        tx.query_row(
            "SELECT id FROM hub_room_actors WHERE project=? AND pubkey=? AND user_id=?",
            params![project, key, user.id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .ok_or_else(hidden)?
    };
    if op == "list" {
        let mut rooms = vec![];
        let mut s=tx.prepare("SELECT r.id,r.state FROM hub_rooms r JOIN hub_room_members m ON m.room=r.id WHERE r.project=? AND m.actor=? ORDER BY updated DESC")?;
        for row in s.query_map(params![project, actor], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (id, state) = row?;
            let room: Value = serde_json::from_str(&state).map_err(|_| hidden())?;
            let mut es=tx.prepare("SELECT frame,sender FROM hub_room_envelopes WHERE room=? AND recipient=? ORDER BY rowid DESC LIMIT 100")?;
            let events=es.query_map(params![id,actor],|r|Ok(json!({"frame":serde_json::from_str::<Value>(&r.get::<_,String>(0)?).unwrap_or_default(),"sender":r.get::<_,String>(1)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
            rooms.push(json!({"room":room,"events":events,"keys":keys(&tx,&id)?}));
        }
        drop(s);
        let mut s = tx.prepare(
            "SELECT id,name,pubkey FROM hub_room_actors WHERE project=? AND user_id IS NULL",
        )?;
        let bots=s.query_map([project],|r|Ok(json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"key":r.get::<_,String>(2)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
        drop(s);
        tx.commit()?;
        return Ok(Json(json!({"actor":actor,"rooms":rooms,"bots":bots})));
    }
    let mut room: Room = if op == "create" {
        let room = Room::create(&v).map_err(|_| hidden())?;
        for b in &room.members {
            check(tx.execute("INSERT INTO hub_room_members SELECT ?,id FROM hub_room_actors WHERE project=? AND id=? AND user_id IS NULL",params![room.id,project,b])?==1)?;
        }
        tx.execute("INSERT INTO hub_room_members SELECT ?,id FROM hub_room_actors WHERE project=? AND user_id IS NOT NULL",params![room.id,project])?;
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
        let recipients = keys(&tx, id)?;
        check(recipients.contains_key(&actor))?;
        let mut room: Room = serde_json::from_str(&state).map_err(|_| hidden())?;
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
                        && f.op == "room.message"
                        && f.is_v2(),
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
            check(matches!(op, "send" | "stop" | "conclude" | "configure"))?;
            room.owner(op, &input).map_err(|_| hidden())?;
        }
        room
    };
    if room.history.len() > 100 {
        room.history.remove(0);
    }
    tx.execute("DELETE FROM hub_room_tickets WHERE room=?", [&room.id])?;
    for t in &room.pending {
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
async fn admin_only_binding_encrypted_team_roundtrip() {
    use devpulse_core::{
        bot::Identity,
        mesh::{decrypt_events, encrypt_event},
    };
    let h = Hub::open(std::path::Path::new(":memory:")).unwrap();
    let auth = |uid: &str, role: &str| {
        let db = h.db();
        db.execute(
            "INSERT INTO users VALUES (?1,?1,?1,'hash',?2,0,NULL)",
            params![uid, role],
        )
        .unwrap();
        h.issue_token(&db, uid, None).unwrap()
    };
    let admin = auth("admin", "admin");
    let member = auth("user", "member");
    h.db().execute("INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES('p','p','p','team','admin',0,0)",[]).unwrap();
    let call = |token: &str, mut v: Value| {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        v["project"] = json!("p");
        route(State(h.clone()), headers, Json(v))
    };
    let human = Identity::generate().unwrap();
    let bot = Identity::generate().unwrap();
    let bind = json!({"op":"bind","key":bot.public(),"digest":hash("bot-token"),"name":"Gemini"});
    assert!(call(&member, bind.clone()).await.is_err());
    assert!(call(&admin, bind).await.is_ok());
    let list = json!({"op":"list","key":human.public()});
    let b = call(&member, list.clone()).await.unwrap().0["bots"][0]["id"].clone();
    let id = call(
        &member,
        json!({"op":"create","key":human.public(),"name":"design","members":[b],"lead":b}),
    )
    .await
    .unwrap()
    .0;
    let entry = call(&member, list).await.unwrap().0["rooms"][0].clone();
    let mut msg =
        encrypt_event(&human, id.as_str().unwrap(), &entry["keys"], "confidential").unwrap();
    msg["op"] = json!("send");
    msg["key"] = json!(human.public());
    msg["id"] = id;
    assert!(call(&member, msg).await.is_ok());
    let bot_list = json!({"op":"list","bot":true,"key":bot.public()});
    assert!(call(&member, bot_list.clone()).await.is_err());
    let mut view = call("bot-token", bot_list).await.unwrap().0["rooms"][0].clone();
    assert!(!view.to_string().contains("confidential"));
    decrypt_events(&bot, &mut view).unwrap();
    assert_eq!(view["room"]["history"][0]["text"], "confidential");
    assert!(
        call(
            "bot-token",
            json!({"op":"send","key":bot.public(),"bot":true})
        )
        .await
        .is_err()
    );
}
