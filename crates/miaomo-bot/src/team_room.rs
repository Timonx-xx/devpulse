use super::*;
use devpulse_core::mesh::{Room, decrypt_events, encrypt_event};
#[derive(Serialize, Deserialize)]
struct TeamProfile {
    key: Identity,
    token: String,
    project: String,
    hub: String,
}
pub async fn run(args: &[String], project: &str) -> Result<Value> {
    let name = profile_name();
    let slot = format!("team-{}", hash(&format!("{project}:{name}")));
    let store = CredentialStore::from_env_and_args(slot, arg("--store"));
    let pair = args[0] == "pair";
    let profile: TeamProfile = if let Ok((s, _)) = store.load_raw() {
        serde_json::from_str(&s)?
    } else if pair {
        let hub = arg("--hub").ok_or("需要 --hub https://...")?;
        if !hub.starts_with("https://") {
            return Err("团队群要求 HTTPS".into());
        }
        let p = TeamProfile {
            key: Identity::generate()?,
            token: hex::encode(random::<32>()?),
            project: project.into(),
            hub,
        };
        store.save_raw(&serde_json::to_string(&p)?)?;
        p
    } else {
        return Err("请先绑定项目 Bot".into());
    };
    let key = &profile.key;
    if pair {
        return Ok(
            json!({"key":key.public(),"digest":hash(&profile.token),"name":arg("--name").ok_or("需要 --name")?,"project":project,"hub":profile.hub}),
        );
    }
    exchange(args, project, key, &profile.hub, &profile.token, None).await
}
pub async fn exchange(
    args: &[String],
    project: &str,
    key: &Identity,
    hub: &str,
    token: &str,
    binding: Option<&str>,
) -> Result<Value> {
    let call = |mut v: Value| {
        v["binding"] = json!(binding);
        v["key"] = json!(key.public());
        v["bot"] = json!(true);
        v["project"] = json!(project);
        let req = http_client(30).map(|c| {
            c.post(format!("{}/api/mesh", hub.trim_end_matches('/')))
                .header("X-Miaomo-Protocol", "1")
                .bearer_auth(token)
                .json(&v)
        });
        async move {
            Ok::<Value, Box<dyn std::error::Error>>(
                req?.send().await?.error_for_status()?.json().await?,
            )
        }
    };
    let mut res = call(json!({"op":"list"})).await?;
    let actor = res["actor"].as_str().ok_or("未绑定")?.to_owned();
    let mut list = vec![];
    let action = args.get(1).map(String::as_str).unwrap_or("list");
    for entry in res["rooms"].as_array_mut().ok_or("未找到项目群聊")? {
        decrypt_events(key, entry)?;
        let room: Room = serde_json::from_value(entry["room"].clone())?;
        for ticket in &room.pending {
            if ticket.bot != actor || ticket.expires <= devpulse_core::ids::now_ms() {
                continue;
            }
            if matches!(action, "list" | "pull") {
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
    if !matches!(action, "list" | "pull") {
        return Err("没有匹配的发言请求".into());
    }
    Ok(json!(list))
}
