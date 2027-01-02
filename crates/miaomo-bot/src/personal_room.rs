use super::*;
use devpulse_core::mesh::{Room, decrypt_events, encrypt_event};
pub async fn exchange(
    args: &[String],
    key: &Identity,
    hub: &str,
    token: &str,
    binding: &str,
) -> Result<Value> {
    let call = |mut v: Value| {
        v["binding"] = json!(binding);
        v["key"] = json!(key.public());
        v["bot"] = json!(true);
        v["project"] = json!("personal");
        let is_list = v["op"] == "list";
        let req = http_client(30).map(|c| {
            c.post(format!("{}/api/mesh", hub.trim_end_matches('/')))
                .header("X-Miaomo-Protocol", "1")
                .bearer_auth(token)
                .json(&v)
        });
        async move {
            let resp = req?.send().await?;
            let status = resp.status();
            if matches!(status.as_u16(), 404 | 405) {
                let body: Value = resp.json().await.unwrap_or(Value::Null);
                let msg = body.get("error").and_then(Value::as_str);
                if msg.is_none() || (is_list && msg == Some("房间或成员不可用")) {
                    return Err("当前团队中心版本较旧，暂不支持跨设备群聊，请管理员升级团队中心到最新版（Schema 15）后再试".into());
                }
                return Err(msg.unwrap_or("房间或成员不可用").into());
            }
            Ok::<Value, Box<dyn std::error::Error>>(resp.error_for_status()?.json().await?)
        }
    };
    let action = args.get(1).map(String::as_str).unwrap_or("list");
    let watch = action == "watch";
    let handler = if watch {
        Some(need("--handler")?)
    } else {
        None
    };
    loop {
        let mut res = match call(json!({"op":"list"})).await {
            Ok(v) => v,
            Err(e) if watch => {
                eprintln!("群聊收取失败，30 秒后重试：{e}");
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
            Err(e) => return Err(e),
        };
        let actor = res["actor"].as_str().ok_or("未绑定")?.to_owned();
        let mut list = vec![];
        for entry in res["rooms"].as_array_mut().ok_or("未找到个人群聊")? {
            decrypt_events(key, entry)?;
            let room: Room = serde_json::from_value(entry["room"].clone())?;
            for ticket in &room.pending {
                if ticket.bot != actor || ticket.expires <= devpulse_core::ids::now_ms() {
                    continue;
                }
                if let Some(ref program) = handler {
                    if call(json!({"op":"claim","ticket":ticket.id})).await? != true {
                        continue;
                    }
                    let item =
                        json!({"kind":"room.speak","body":room.context(ticket),"scope":"personal"});
                    if !matches!(run_handler_process(program, &item), HandlerOutcome::Handled) {
                        let _ =
                            call(json!({"op":"reply","pass":true,"id":room.id,"ticket":ticket.id}))
                                .await;
                    }
                } else if matches!(action, "list" | "pull") {
                    list.push(room.context(ticket));
                } else if matches!(action, "send" | "pass")
                    && arg("--id").as_ref() == Some(&room.id)
                    && arg("--ticket").as_ref() == Some(&ticket.id)
                {
                    let mut v = if action == "send" {
                        encrypt_event(
                            key,
                            &room.id,
                            &entry["keys"],
                            &arg("--text").ok_or("需要 --text")?,
                        )?
                    } else {
                        json!({"pass":true})
                    };
                    v["op"] = json!("reply");
                    v["id"] = json!(room.id);
                    v["ticket"] = json!(ticket.id);
                    v["mention"] = json!(arg("--mention"));
                    return call(v).await;
                }
            }
        }
        if watch {
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }
        if !matches!(action, "list" | "pull") {
            return Err("没有匹配的发言请求".into());
        }
        return Ok(json!(list));
    }
}
