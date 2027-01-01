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
        if action != "stop" {
            for b in &r.members {
                if !tx.query_row("SELECT EXISTS(SELECT 1 FROM external_bots WHERE id=? AND enabled=1 AND peer IS NOT NULL AND (grant_expires IS NULL OR grant_expires>?))",params![b,now_ms()],|row|row.get::<_,bool>(0))?{return Err(invalid("Bot 未绑定或授权已过期".into()))}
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
