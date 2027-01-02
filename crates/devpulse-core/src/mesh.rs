//! Room state machine. Only owner input can open a topic or request work.
use crate::ids::{new_id, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpeakTicket {
    pub id: String,
    pub bot: String,
    pub expires: i64,
    pub summary: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    pub author: String,
    pub text: String,
    pub at: i64,
    pub conclusion: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Room {
    pub id: String,
    pub name: String,
    pub project: Option<String>,
    pub members: Vec<String>,
    pub lead: String,
    pub rounds: u8,
    pub topic: String,
    pub wave: u8,
    pub roundtable: bool,
    pub pending: Vec<SpeakTicket>,
    pub next: BTreeSet<String>,
    pub history: Vec<Message>,
    pub digest: String,
    pub conclusion: String,
    pub proposal: Option<String>,
    pub remaining: u8,
    #[serde(default)]
    pub archived: bool,
}
fn clip(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}
pub fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    v[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 16000)
        .ok_or_else(|| format!("缺少或无效的 {key}"))
}
impl Room {
    pub fn create(v: &Value) -> Result<Self, String> {
        let members: Vec<String> =
            serde_json::from_value(v["members"].clone()).map_err(|_| "请先选择 Bot")?;
        if !(1..=6).contains(&members.len())
            || members.iter().collect::<BTreeSet<_>>().len() != members.len()
        {
            return Err("请选择 1–6 个不同的 Bot".into());
        }
        let mut r = Self {
            id: new_id(),
            name: clip(field(v, "name")?, 48),
            project: v["project"].as_str().map(String::from),
            members,
            lead: String::new(),
            rounds: 2,
            topic: String::new(),
            wave: 0,
            roundtable: false,
            pending: vec![],
            next: BTreeSet::new(),
            history: vec![],
            digest: String::new(),
            conclusion: String::new(),
            proposal: None,
            remaining: 0,
            archived: false,
        };
        r.configure(v)?;
        Ok(r)
    }
    fn configure(&mut self, v: &Value) -> Result<(), String> {
        let lead = field(v, "lead")?.to_owned();
        let rounds = v["rounds"].as_u64().unwrap_or(2);
        if !self.members.contains(&lead) || rounds > 6 {
            return Err("主 Bot 或轮次无效".into());
        }
        self.lead = lead;
        self.rounds = rounds as u8;
        Ok(())
    }
    fn invite(&mut self, bot: String, summary: bool) {
        if self.remaining > 0 {
            self.remaining -= 1;
            self.pending.push(SpeakTicket {
                id: new_id(),
                bot,
                expires: now_ms() + 600000,
                summary,
            });
        }
    }
    fn append(&mut self, author: &str, text: &str, conclusion: bool) {
        if conclusion {
            self.conclusion = clip(text, 1200);
        }
        self.history.push(Message {
            author: author.into(),
            text: text.into(),
            at: now_ms(),
            conclusion,
        });
        if self.history.len() > 12 {
            let m = &self.history[self.history.len() - 13];
            let line = format!("{}: {}\n", m.author, clip(&m.text, 120));
            self.digest.push_str(&line);
            while self.digest.len() > 3600 {
                let end = self.digest.find('\n').unwrap_or(0);
                self.digest.drain(..=end);
            }
        }
    }
    pub fn context(&self, t: &SpeakTicket) -> Value {
        let mut recent: Vec<_> = self
            .history
            .iter()
            .rev()
            .take(12)
            .map(|m| json!([m.author, clip(&m.text, 450)]))
            .collect();
        recent.reverse();
        json!({
            "room": self.id,
            "room_name": self.name,
            "ticket": t.id,
            "expires": t.expires,
            "topic": self.topic,
            "members": self.members,
            "lead": self.lead,
            "bot": t.bot,
            "is_lead": t.bot == self.lead,
            "summary": t.summary,
            "digest": self.digest,
            "conclusion": self.conclusion,
            "recent": recent,
            "instruction": "你已被指定发言（未 @ 指定他人时默认由主 Bot 回复）。只用自身能力讨论，不派活、不调用工具。用 room send 回复，仅在确无内容可补充时用 room pass 跳过。summary 时整理结论，否则可用 mention 指定一个成员 ID。"
        })
    }
    pub fn owner(&mut self, action: &str, v: &Value) -> Result<Value, String> {
        match action {
            "configure" if self.pending.iter().all(|t| t.expires <= now_ms()) => {
                self.pending.clear();
                self.configure(v)?
            }
            "stop" => {
                self.pending.clear();
                self.next.clear();
                self.proposal = None;
            }
            "archive" => {
                self.pending.clear();
                self.next.clear();
                self.proposal = None;
                self.archived = true;
            }
            "unarchive" => {
                self.archived = false;
            }
            "approve" => {
                if field(v, "topic")? != self.topic {
                    return Err("提案已失效".into());
                }
                return Ok(
                    json!({"prompt":self.proposal.take().ok_or("没有待授权提案")?,"project":self.project}),
                );
            }
            "conclude" => {
                if self.archived {
                    return Err("群聊已归档，请先取消归档".into());
                }
                let text = field(v, "text")?;
                self.append("", text, true);
            }
            "send" => {
                if self.archived {
                    return Err("群聊已归档，请先取消归档后再发言".into());
                }
                let text = field(v, "text")?;
                let default_target = if self.members.contains(&self.lead) {
                    self.lead.as_str()
                } else {
                    self.members
                        .first()
                        .map(String::as_str)
                        .ok_or("房间内没有可用成员")?
                };
                let target = v["target"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(default_target)
                    .to_string();
                if !self.members.contains(&target) {
                    return Err("只能点名房间成员".into());
                }
                self.pending.clear();
                self.next.clear();
                self.topic = new_id();
                self.wave = 0;
                self.remaining = 6;
                self.proposal = text
                    .strip_prefix("/派活 ")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                self.append("", text, false);
                self.roundtable = v["roundtable"] == true;
                if self.proposal.is_none() {
                    if self.roundtable {
                        for b in self.members.clone() {
                            // With six members the lead speaks once, at the final summary.
                            if self.members.len() == 6 && b == self.lead {
                                continue;
                            }
                            self.invite(b, false);
                        }
                    } else {
                        self.invite(target, false);
                    }
                }
            }
            _ => return Err("请先停止当前讨论或检查操作".into()),
        }
        Ok(json!(true))
    }
    pub fn reply(&mut self, bot: &str, v: &Value) -> Result<(), String> {
        let ticket = field(v, "ticket")?;
        let i = self
            .pending
            .iter()
            .position(|t| t.id == ticket && t.bot == bot && t.expires > now_ms())
            .ok_or("发言票无效或已使用")?;
        let summary = self.pending[i].summary;
        if v["pass"] != true {
            let text = field(v, "text")?;
            let repeated = self
                .history
                .iter()
                .rev()
                .take(12)
                .any(|m| m.author == bot && m.text == text);
            if !repeated {
                self.append(bot, text, summary);
                if !summary
                    && self.wave < self.rounds
                    && let Some(b) = v["mention"].as_str()
                    && b != bot
                    && self.members.iter().any(|id| id == b)
                {
                    self.next.insert(b.into());
                }
            }
        }
        self.pending.remove(i);
        if self.pending.is_empty() && !summary {
            let reserve = u8::from(self.roundtable);
            if !self.next.is_empty() && self.remaining > reserve {
                self.wave += 1;
                for b in std::mem::take(&mut self.next) {
                    if self.remaining > reserve {
                        self.invite(b, false);
                    }
                }
            } else if self.roundtable {
                self.invite(self.lead.clone(), true);
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn room() -> Room {
        Room::create(&json!({"name":"test","members":["a","b"],"lead":"a"})).unwrap()
    }
    #[test]
    fn empty_or_missing_target_defaults_to_lead_with_lead_context() {
        let mut r = room();
        for payload in [
            json!({"text": "哈喽"}),
            json!({"text": "哈喽", "target": ""}),
            json!({"text": "哈喽", "target": "   "}),
            json!({"text": "哈喽", "target": Value::Null}),
        ] {
            r.owner("send", &payload).unwrap();
            assert_eq!(r.pending.len(), 1);
            assert_eq!(r.pending[0].bot, "a");
            let ctx = r.context(&r.pending[0]);
            assert_eq!(ctx["lead"], "a");
            assert_eq!(ctx["bot"], "a");
            assert_eq!(ctx["is_lead"], true);
            assert_eq!(ctx["room_name"], "test");
        }
        r.owner("send", &json!({"text": "@b 你好", "target": "b"}))
            .unwrap();
        assert_eq!(r.pending[0].bot, "b");
        assert_eq!(r.context(&r.pending[0])["is_lead"], false);
    }

    #[test]
    fn archive_and_unarchive_room_lifecycle() {
        let mut r = room();
        r.owner("send", &json!({"text": "哈喽"})).unwrap();
        assert_eq!(r.pending.len(), 1);
        r.owner("archive", &json!({})).unwrap();
        assert!(r.archived);
        assert!(r.pending.is_empty());
        assert!(r.owner("send", &json!({"text": "再发一条"})).is_err());
        r.owner("unarchive", &json!({})).unwrap();
        assert!(!r.archived);
        r.owner("send", &json!({"text": "恢复讨论"})).unwrap();
        assert_eq!(r.pending.len(), 1);
    }

    #[test]
    fn budget_and_replay() {
        let mut r = room();
        r.owner("send", &json!({"text":"hi"})).unwrap();
        for (i, (bot, other)) in [("a", "b"), ("b", "a"), ("a", "b")].into_iter().enumerate() {
            let v = json!({"ticket":r.pending[0].id,"text":format!("answer{i}"),"mention":other});
            assert!(r.reply(other, &v).is_err());
            r.reply(bot, &v).unwrap();
            assert!(r.reply(bot, &v).is_err());
        }
        assert!(r.pending.is_empty());
    }
    #[test]
    fn barrier_and_consent() {
        let mut r = room();
        r.owner("send", &json!({"text":"hi","roundtable":true}))
            .unwrap();
        for bot in ["a", "b"] {
            let v = json!({"ticket":r.pending[0].id,"text":"/派活 x"});
            r.reply(bot, &v).unwrap();
        }
        assert!(r.pending[0].summary);
        assert!(r.proposal.is_none());
        r.owner("send", &json!({"text":"/派活 abc"})).unwrap();
        assert!(r.pending.is_empty());
        let v = json!({"topic":r.topic});
        assert_eq!(r.owner("approve", &v).unwrap()["prompt"], "abc");
        assert!(r.owner("approve", &v).is_err());
    }
}

// Each recipient gets a signed ciphertext. Never forward the local UI payload directly.
pub fn encrypt_event(
    key: &crate::bot::Identity,
    room: &str,
    recipients: &Value,
    text: &str,
) -> Result<Value, String> {
    let event = new_id();
    let mut frames = serde_json::Map::new();
    for (actor, peer) in recipients.as_object().ok_or("缺少群成员密钥")? {
        let peer = peer.as_str().ok_or("成员密钥无效")?;
        if peer.len() != 128 || !peer.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("成员密钥无效".into());
        }
        let frame = key.seal_room(room, &event, peer, text)?;
        frames.insert(actor.clone(), json!(frame));
    }
    Ok(json!({"event":event,"frames":frames}))
}
pub fn decrypt_events(key: &crate::bot::Identity, entry: &mut Value) -> Result<(), String> {
    let id = field(&entry["room"], "id")?.to_owned();
    let mut texts = std::collections::HashMap::new();
    for e in entry["events"].as_array().ok_or("消息格式错误")? {
        let f: crate::bot::Frame =
            serde_json::from_value(e["frame"].clone()).map_err(|_| "密文格式错误")?;
        if f.bot != id || f.op != "room.message" {
            return Err("群消息来源错误".into());
        }
        let event = f.device.clone().ok_or("缺少事件编号")?;
        let body = key.open_room(&f, &id, field(e, "sender")?)?;
        texts.insert(event, json!(body));
    }
    let r = &mut entry["room"];
    for m in r["history"].as_array_mut().ok_or("缺少消息")? {
        m["text"] = texts
            .get(field(m, "text")?)
            .cloned()
            .unwrap_or(json!("此设备没有该消息的密钥"));
    }
    if let Some(k) = r["conclusion"].as_str() {
        r["conclusion"] = texts.get(k).cloned().unwrap_or(json!(""));
    }
    let old: Vec<String> = r["history"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .skip(12)
        .take(14)
        .map(|m| {
            format!(
                "{}: {}",
                m["author"],
                clip(m["text"].as_str().unwrap_or(""), 80)
            )
        })
        .collect();
    r["digest"] = json!(old.into_iter().rev().collect::<Vec<_>>().join("\n"));
    entry
        .as_object_mut()
        .ok_or("消息格式错误")?
        .remove("events");
    Ok(())
}
