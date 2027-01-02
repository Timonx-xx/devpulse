use super::*;
use crate::mesh::{Room, field};
use serde_json::{Value, json};
pub const SCHEMA: &str =
    "CREATE TABLE local_rooms(id TEXT PRIMARY KEY,state TEXT NOT NULL,updated INTEGER NOT NULL);";
impl Store {
    pub fn rooms(&self, bot: Option<&str>) -> Result<Value> {
        let mut stmt = self
            .conn
            .prepare("SELECT state FROM local_rooms ORDER BY updated DESC")?;
        let mut list = vec![];
        for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
            let r: Room = serde_json::from_str(&row?)?;
            if let Some(b) = bot {
                for t in &r.pending {
                    if t.bot == b && t.expires > now_ms() {
                        list.push(r.context(t));
                    }
                }
            } else {
                list.push(json!(r));
            }
        }
        Ok(json!(list))
    }
    pub fn change_room(&mut self, bot: Option<&str>, action: &str, v: &Value) -> Result<Value> {
        let tx = self.conn.transaction()?;
        let invalid = StoreError::Invalid;
        let mut r: Room = if bot.is_none() && action == "create" {
            Room::create(v).map_err(invalid)?
        } else {
            let id = field(v, "id").map_err(invalid)?;
            serde_json::from_str(&tx.query_row(
                "SELECT state FROM local_rooms WHERE id=?",
                [id],
                |row| row.get::<_, String>(0),
            )?)?
        };
        if bot.is_none() && action == "delete" {
            for t in &r.pending {
                tx.execute(
                    "DELETE FROM bot_inbox WHERE kind='room.speak' AND turn=?",
                    [&t.id],
                )?;
            }
            tx.execute("DELETE FROM local_rooms WHERE id=?", [&r.id])?;
            tx.commit()?;
            return Ok(json!(true));
        }
        let before = r.pending.clone();
        let result = if let Some(b) = bot {
            r.reply(b, v).map_err(invalid)?;
            json!(true)
        } else if action == "create" {
            json!(r.id)
        } else {
            r.owner(action, v).map_err(invalid)?
        };
        for t in &before {
            if !r.pending.iter().any(|p| p.id == t.id) {
                tx.execute(
                    "DELETE FROM bot_inbox WHERE kind='room.speak' AND turn=?",
                    [&t.id],
                )?;
            }
        }
        if !matches!(action, "stop" | "archive" | "unarchive") {
            for b in &r.members {
                if !tx.query_row("SELECT EXISTS(SELECT 1 FROM external_bots WHERE id=? AND NOT EXISTS(SELECT 1 FROM meta WHERE key='bot_hosted:'||external_bots.id AND value='1') AND enabled=1 AND peer IS NOT NULL AND (grant_expires IS NULL OR grant_expires>?))",params![b,now_ms()],|row|row.get::<_,bool>(0))?{return Err(invalid("Bot 未绑定或授权已过期".into()))}
            }
        }
        for t in &r.pending {
            if !before.iter().any(|p| p.id == t.id) {
                tx.execute("INSERT INTO bot_inbox(bot,turn,slot,kind,body,state,updated_at) VALUES(?,?,'','room.speak',?,'waiting',?)",params![t.bot,t.id,r.context(t).to_string(),now_ms()])?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO local_rooms VALUES(?,?,?)",
            params![r.id, serde_json::to_string(&r)?, now_ms()],
        )?;
        tx.commit()?;
        Ok(result)
    }
}

#[test]
fn only_bound_bot_can_spend_ticket_and_stop_clears_inbox() {
    let mut s = Store::open_in_memory().unwrap();
    let p = s.add_project("p", "/tmp/example", None).unwrap().project.id;
    let bot = new_id();
    let spec = json!({"name":"demo","members":[bot],"lead":bot});
    assert!(s.change_room(None, "create", &spec).is_err());
    s.bot_invite(&bot, "local", None, "owner", "ticket", &[p], false)
        .unwrap();
    let code = s
        .bot_claim(
            &bot,
            "ticket",
            "peer",
            &crate::bot::hash("token"),
            &json!({"name":"Claude"}),
        )
        .unwrap();
    s.bot_confirm(&bot, &code).unwrap();
    let room = s.change_room(None, "create", &spec).unwrap();
    let msg = json!({"id":room,"text":"hello","target":""});
    s.change_room(None, "send", &msg).unwrap();
    let item = s.bot_pull(&bot, Some("muse"), 0).unwrap().remove(0);
    assert_eq!(item["kind"], "room.speak");
    assert_eq!(item["body"]["is_lead"], true);
    assert_eq!(item["body"]["bot"], bot);
    let reply = json!({"id":room,"ticket":item["body"]["ticket"],"text":"world"});
    assert!(s.change_room(Some("other"), "reply", &reply).is_err());
    s.change_room(Some(&bot), "reply", &reply).unwrap();
    assert!(s.change_room(Some(&bot), "reply", &reply).is_err());
    s.change_room(None, "send", &msg).unwrap();
    s.change_room(None, "stop", &msg).unwrap();
    assert!(s.bot_pull(&bot, None, 0).unwrap().is_empty());
    // 归档清票 + 取消归档 + 删除（即便 Bot 已停用仍允许删除）
    s.change_room(None, "send", &msg).unwrap();
    assert_eq!(s.bot_pull(&bot, None, 0).unwrap().len(), 1);
    s.change_room(None, "archive", &json!({"id": room}))
        .unwrap();
    assert!(s.bot_pull(&bot, None, 0).unwrap().is_empty());
    assert_eq!(s.rooms(None).unwrap()[0]["archived"], true);
    s.change_room(None, "unarchive", &json!({"id": room}))
        .unwrap();
    assert_eq!(s.rooms(None).unwrap()[0]["archived"], false);
    s.change_room(None, "send", &msg).unwrap();
    s.conn
        .execute("UPDATE external_bots SET enabled=0 WHERE id=?", [&bot])
        .unwrap();
    s.change_room(None, "delete", &json!({"id": room}))
        .unwrap();
    assert!(s.rooms(None).unwrap().as_array().unwrap().is_empty());
    assert!(s.bot_pull(&bot, None, 0).unwrap().is_empty());
}
