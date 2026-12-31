use super::{AppState, err, hub::HubClient, store};
use devpulse_core::{
    bot::{Frame, Identity, hash, random, sas},
    ids::new_id,
};
use devpulse_runner::{Engine, agents::AgentConfig, bot_gateway as gw, git};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tauri::State;
use tokio::sync::{Mutex, Notify};

pub static SIGNAL: Notify = Notify::const_new();
static SERVERS: Mutex<Option<HashMap<SocketAddr, tokio::task::JoinHandle<()>>>> =
    Mutex::const_new(None);
fn address(host: &str) -> Result<SocketAddr, String> {
    let ip = host.parse::<Ipv4Addr>().map_err(err)?;
    if !(ip.is_loopback()
        || ip.is_private()
        || ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]))
    {
        return Err("仅支持回环、局域网或 Tailscale IPv4".into());
    }
    Ok(SocketAddr::new(ip.into(), 17880))
}
async fn reconcile(e: &Arc<Engine>) -> Result<(), String> {
    let mut servers = SERVERS.lock().await;
    let servers = servers.get_or_insert_with(HashMap::new);
    let bots = e.store().lock().unwrap().bots().map_err(err)?;
    let desired: Vec<_> = bots
        .iter()
        .filter(|b| b["space"].is_null())
        .filter_map(|b| address(b["endpoint"].as_str()?).ok())
        .collect();
    servers.retain(|addr, handle| {
        if !desired.contains(addr) {
            handle.abort();
            return false;
        }
        !handle.is_finished()
    });
    for addr in desired {
        if let std::collections::hash_map::Entry::Vacant(slot) = servers.entry(addr) {
            slot.insert(gw::listen(e.clone(), addr).await?);
        }
    }
    Ok(())
}
async fn bridge(
    e: &Engine,
    hub: &HubClient,
    space: &str,
    action: &str,
    body: Value,
) -> Result<Value, String> {
    let (url, token) = hub
        .token_for(&e.store().lock().unwrap(), space)?
        .ok_or("请先登录 Hub")?;
    if !url.starts_with("https://") {
        return Err("中继要求 HTTPS".into());
    }
    hub.request(
        &url,
        &token,
        "POST",
        &format!("/api/bot/v1/bridge/{action}"),
        Some(body),
    )
    .await
}
async fn poll(e: &Arc<Engine>, hub: &HubClient, b: &Value) -> Result<(), String> {
    let Some(space) = b["space"].as_str() else {
        return Ok(());
    };
    let v = bridge(e, hub, space, "pull", json!({"bot":b["id"]})).await?;
    let frames: Vec<Frame> = serde_json::from_value(v["frames"].clone()).map_err(err)?;
    for f in frames {
        if f.bot != b["id"] {
            continue;
        }
        if let Ok(reply) = gw::process(e, &f, None).await {
            let next = e.store().lock().unwrap().bot_next(&f.bot).map_err(err)?;
            bridge(
                e,
                hub,
                space,
                "reply",
                json!({"bot":f.bot,"request":f.id,"frame":reply,"next_hash":next}),
            )
            .await?;
        }
    }
    Ok(())
}
pub fn spawn(e: Arc<Engine>, hub: HubClient) {
    tauri::async_runtime::spawn(gw::wake::run(e.clone()));
    let clock = e.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(400)).await;
            let turns = clock.store().lock().unwrap().bot_tick().unwrap_or_default();
            for t in turns {
                clock.emit_bot_turn(&t);
            }
        }
    });
    tauri::async_runtime::spawn(async move {
        loop {
            let _ = reconcile(&e).await;
            let bots = e.store().lock().unwrap().bots().unwrap_or_default();
            for b in bots {
                let _ = poll(&e, &hub, &b).await;
            }
            tokio::select! {_=SIGNAL.notified()=>{},_=tokio::time::sleep(Duration::from_secs(4))=>{}}
        }
    });
}
pub fn agents(st: &AppState) -> Vec<AgentConfig> {
    store(st).bots().unwrap_or_default().iter().filter(|v|v["enabled"]==1).filter_map(|b|{
 serde_json::from_value(json!({"id":format!("bot:{}",b["id"].as_str()?),"name":b["profile"]["name"],"vendor":"私人绑定 Bot","driver":"external_bot","custom_models":b["profile"]["sub_roles"].as_array().cloned().unwrap_or_default()})).ok()
 }).collect()
}
#[tauri::command]
pub async fn private_bot(
    st: State<'_, AppState>,
    action: String,
    data: Value,
) -> Result<Value, String> {
    let id = data["id"].as_str().unwrap_or_default();
    match action.as_str() {
        "list" => {
            let mut bots = store(&st).bots().map_err(err)?;
            for b in &mut bots {
                if let (Some(a), Some(p)) = (b["owner"].as_str(), b["peer"].as_str()) {
                    b["sas"] = json!(sas(a, p));
                }
                if let Some(bid) = b["id"].as_str() {
                    b["wake_configured"] = json!(gw::wake::is_configured(bid));
                }
            }
            Ok(json!(bots))
        }
        "times" => store(&st).bot_times().map(|v| json!(v)).map_err(err),
        "invite" => {
            let bot = new_id();
            let projects: Vec<String> =
                serde_json::from_value(data["projects"].clone()).map_err(err)?;
            let key = Identity::generate()?;
            let ticket = format!("dpp_{}", hash(&format!("{:?}", random::<32>()?)));
            let space = data["space"].as_str();
            let endpoint = if let Some(space) = space {
                let (url, _) = st
                    .hub
                    .token_for(&store(&st), space)?
                    .ok_or("请先登录 Hub")?;
                if !url.starts_with("https://")
                    || !url
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || ":/.-_".contains(c))
                {
                    return Err("中继要求 HTTPS 地址".into());
                }
                url
            } else {
                address(data["host"].as_str().unwrap_or("127.0.0.1"))?
                    .ip()
                    .to_string()
            };
            gw::save(&bot, &key)?;
            let public = key.public();
            store(&st)
                .bot_invite(
                    &bot,
                    &endpoint,
                    space,
                    &public,
                    &ticket,
                    &projects,
                    data["remote"] == true,
                )
                .map_err(err)?;
            let setup = if let Some(space) = space {
                bridge(
                    &st.engine,
                    &st.hub,
                    space,
                    "register",
                    json!({"bot":bot,"owner_key":public,"ticket_hash":hash(&ticket)}),
                )
                .await
                .map(|_| ())
            } else {
                reconcile(&st.engine).await
            };
            if let Err(reason) = setup {
                let _ = store(&st).bot_revoke(&bot);
                let _ = gw::entry(&bot)?.delete_credential();
                return Err(reason);
            }
            let (url, flags) = if space.is_some() {
                (endpoint, " --relay")
            } else {
                (format!("http://{endpoint}:17880"), "")
            };
            Ok(json!(format!(
                "miaomo-bot pair {url}/api/bot/v1 --bot {bot} --ticket {ticket} --peer-key {public}{flags}"
            )))
        }
        "permissions" => {
            let projects: Vec<String> =
                serde_json::from_value(data["projects"].clone()).map_err(err)?;
            let targets = store(&st)
                .bot_permissions(id, &projects, data["remote"] == true)
                .map_err(err)?;
            for turn in targets.stopped_turns {
                st.engine.emit_bot_turn(&turn);
            }
            for task_id in targets.active_remote_tasks {
                let _ = st.engine.interrupt(&task_id).await;
            }
            Ok(json!(true))
        }
        "confirm" => {
            store(&st)
                .bot_confirm(id, data["sas"].as_str().unwrap_or_default())
                .map_err(err)?;
            Ok(json!(true))
        }
        "revoke" => {
            let b = store(&st)
                .bots()
                .map_err(err)?
                .into_iter()
                .find(|b| b["id"] == id)
                .ok_or("绑定不存在")?;
            let targets = store(&st).bot_revoke(id).map_err(err)?;
            for turn in targets.stopped_turns {
                st.engine.emit_bot_turn(&turn);
            }
            for task_id in targets.active_remote_tasks {
                let _ = st.engine.interrupt(&task_id).await;
            }
            for name in [id.to_owned(), format!("wake-{id}")] {
                gw::delete_secret_compat(&name);
            }
            reconcile(&st.engine).await?;
            if let Some(space) = b["space"].as_str() {
                bridge(&st.engine, &st.hub, space, "revoke", json!({"bot":id})).await?;
            }
            Ok(json!(true))
        }
        "wake" => {
            let ticket = hash(&format!("{:?}", random::<32>()?));
            store(&st).bot_wake_ticket(id, &ticket).map_err(err)?;
            Ok(json!(format!(
                "miaomo-bot wake --ticket {ticket} --url https://example.com/wake --secret <32字节密钥>"
            )))
        }
        "test" => {
            if !gw::wake::is_configured(id) {
                return Err("尚未配置唤醒 Webhook，请先点击「配置唤醒」并按命令完成配置".into());
            }
            gw::wake::send(&json!({"bot_id":id,"intent":"test"}))
                .await
                .map(|ms| json!(ms))
                .map_err(|_| "测试唤醒失败，请检查唤醒地址与密钥配置".into())
        }
        "diff" => {
            let path = {
                let s = store(&st);
                let task = s.get_task(id).map_err(err)?;
                s.get_project(task.project_id.as_deref().ok_or("无项目")?)
                    .map_err(err)?
                    .local_path
                    .ok_or("项目未检出")?
            };
            tauri::async_runtime::spawn_blocking(move || review(&path, &data))
                .await
                .map_err(err)?
        }
        _ => Err("未知操作".into()),
    }
}
fn review(path: &str, v: &Value) -> Result<Value, String> {
    let cwd = std::path::Path::new(path);
    let branch = v["branch"].as_str().ok_or("缺少分支")?;
    let sha = v["commit_sha"].as_str().ok_or("缺少提交")?;
    let base = v["base_commit"].as_str().ok_or("缺少基线")?;
    for id in [sha, base] {
        if id.len() != 40 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("需要完整提交 SHA".into());
        }
    }
    let reference = format!("refs/heads/{branch}");
    git::run(cwd, &["check-ref-format", &reference]).map_err(err)?;
    git::run(
        cwd,
        &[
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "origin",
            &reference,
        ],
    )
    .map_err(err)?;
    if git::run(cwd, &["rev-parse", "FETCH_HEAD"])
        .map_err(err)?
        .trim()
        != sha
    {
        return Err("远端分支已漂移".into());
    }
    git::run(cwd, &["merge-base", "--is-ancestor", base, sha]).map_err(err)?;
    git::run(
        cwd,
        &["diff", "--no-ext-diff", "--no-textconv", base, sha, "--"],
    )
    .map(|s| json!(s))
    .map_err(err)
}
