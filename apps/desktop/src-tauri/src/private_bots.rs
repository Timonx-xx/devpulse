use super::{AppState, err, hub::HubClient, store};
use devpulse_core::{
    bot::{Frame, device_tag, fingerprint, hash, random, sas},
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

async fn bridge_v2(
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
        &format!("/api/bot/v2/bridge/{action}"),
        Some(body),
    )
    .await
}

/// 收到 Hub SSE `private_bot.revoked` 广播后立即收敛本机所有关联回合与反向任务。
pub async fn on_remote_revoked(e: &Arc<Engine>, bot_id: &str) {
    let targets = {
        let mut s = e.store().lock().unwrap();
        s.bot_revoke(bot_id).ok()
    };
    if let Some(targets) = targets {
        for turn in targets.stopped_turns {
            e.emit_bot_turn(&turn);
        }
        for task_id in targets.active_remote_tasks {
            let _ = e.interrupt(&task_id).await;
        }
    }
    for name in [bot_id.to_owned(), format!("wake-{bot_id}")] {
        gw::delete_secret_compat(&name);
    }
    let _ = reconcile(e).await;
}

async fn poll_v1(e: &Arc<Engine>, hub: &HubClient, b: &Value) -> Result<(), String> {
    let Some(space) = b["space"].as_str() else {
        return Ok(());
    };
    let v = bridge(e, hub, space, "pull", json!({"bot": b["id"]})).await?;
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
                json!({"bot": f.bot, "request": f.id, "frame": reply, "next_hash": next}),
            )
            .await?;
        }
    }
    Ok(())
}

/// Hub v2 真双向 E2EE 邮局同步：主动将本机 `bot_inbox`（派活指令与富上下文 SessionNews）推送至 `to_bot`，并拉取处理 `to_device`。
async fn sync_v2(e: &Arc<Engine>, hub: &HubClient, b: &Value) -> Result<(), String> {
    let Some(space) = b["space"].as_str() else {
        return Ok(());
    };
    let Some(bot_id) = b["id"].as_str() else {
        return Ok(());
    };
    let (device_id, unpushed) = {
        let s = e.store().lock().unwrap();
        let did = s.device_id().to_string();
        let items = s.bot_inbox_unpushed(bot_id, 20).unwrap_or_default();
        (did, items)
    };
    // 1. 主动推送本机未同步的出站指令/事件到 Hub to_bot 信箱（合盖休眠后 Bot 仍可随时拉取）
    if b["enabled"] == 1
        && let Some(peer) = b["peer"].as_str()
        && !unpushed.is_empty()
        && let Ok(key) = gw::device_identity(e)
    {
        let mut pushed_seqs = Vec::new();
        for item in unpushed {
            let seq = item["cmd_seq"].as_i64().unwrap_or(0);
            let op = item["kind"].as_str().unwrap_or("mail");
            let ring = item["as_role"].as_str().unwrap_or("");
            if let Ok(frame) = key.seal_v2(bot_id, &device_id, peer, op, &item)
                && bridge_v2(
                    e,
                    hub,
                    space,
                    "mail/push",
                    json!({
                        "bot": bot_id,
                        "device_id": device_id,
                        "ring": ring,
                        "frame": frame
                    }),
                )
                .await
                .is_ok()
            {
                pushed_seqs.push(seq);
            }
        }
        if !pushed_seqs.is_empty() {
            let _ = e.store().lock().unwrap().bot_inbox_mark_pushed(&pushed_seqs);
        }
    }
    // 2. 拉取投递给本设备的 to_device 入站信件
    let pulled = bridge_v2(
        e,
        hub,
        space,
        "mail/pull",
        json!({"bot": bot_id, "device_id": device_id, "limit": 20}),
    )
    .await?;
    let mut acked_seqs = Vec::new();
    for item in pulled["items"].as_array().cloned().unwrap_or_default() {
        let seq = item["seq"].as_i64().unwrap_or(0);
        let Ok(frame) = serde_json::from_value::<Frame>(item["frame"].clone()) else {
            continue;
        };
        if frame.bot != bot_id {
            continue;
        }
        match gw::process_mailbox_frame(e, &frame).await {
            Ok(Some(reply)) => {
                let ring = item["ring"].as_str().unwrap_or("");
                let _ = bridge_v2(
                    e,
                    hub,
                    space,
                    "mail/push",
                    json!({
                        "bot": bot_id,
                        "device_id": device_id,
                        "ring": ring,
                        "frame": reply
                    }),
                )
                .await;
                if seq > 0 {
                    acked_seqs.push(seq);
                }
            }
            Ok(None) => {
                if seq > 0 {
                    acked_seqs.push(seq);
                }
            }
            Err(_) => {}
        }
    }
    if !acked_seqs.is_empty() {
        let _ = bridge_v2(
            e,
            hub,
            space,
            "mail/ack",
            json!({
                "bot": bot_id,
                "device_id": device_id,
                "seqs": acked_seqs,
                "state": "handled"
            }),
        )
        .await;
    }
    Ok(())
}

async fn heartbeat_device_v2(e: &Arc<Engine>, hub: &HubClient) {
    let Ok(key) = gw::device_identity(e) else {
        return;
    };
    let (device_id, device_slug, team_spaces) = {
        let s = e.store().lock().unwrap();
        let did = s.device_id().to_string();
        let slug = s.device_slug();
        let spaces: Vec<String> = s
            .list_spaces()
            .unwrap_or_default()
            .into_iter()
            .filter(|sp| sp.kind == devpulse_core::model::SpaceKind::Team)
            .map(|sp| sp.id)
            .collect();
        (did, slug, spaces)
    };
    let pub_key = key.public();
    for space in team_spaces {
        let _ = bridge_v2(
            e,
            hub,
            &space,
            "device/upsert",
            json!({
                "device_id": device_id,
                "device_slug": device_slug,
                "os": std::env::consts::OS,
                "device_pub_key": pub_key
            }),
        )
        .await;
    }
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
        let mut last_hb = std::time::Instant::now() - Duration::from_secs(60);
        loop {
            let _ = reconcile(&e).await;
            if last_hb.elapsed() >= Duration::from_secs(30) {
                heartbeat_device_v2(&e, &hub).await;
                last_hb = std::time::Instant::now();
            }
            let bots = e.store().lock().unwrap().bots().unwrap_or_default();
            for b in bots {
                if b["mode"] == "hub_v2" {
                    let _ = sync_v2(&e, &hub, &b).await;
                } else {
                    let _ = poll_v1(&e, &hub, &b).await;
                }
            }
            tokio::select! {
                _ = SIGNAL.notified() => {},
                _ = gw::INBOX_NOTIFY.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(4)) => {}
            }
        }
    });
}

pub fn agents(st: &AppState) -> Vec<AgentConfig> {
    store(st)
        .bots()
        .unwrap_or_default()
        .iter()
        .filter(|v| v["enabled"] == 1)
        .filter_map(|b| {
            serde_json::from_value(json!({
                "id": format!("bot:{}", b["id"].as_str()?),
                "name": b["profile"]["name"],
                "vendor": "私人绑定 Bot",
                "driver": "external_bot",
                "custom_models": b["profile"]["sub_roles"].as_array().cloned().unwrap_or_default()
            }))
            .ok()
        })
        .collect()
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
            let s = store(&st);
            let mut bots = s.bots().map_err(err)?;
            for b in &mut bots {
                if let (Some(a), Some(p)) = (b["owner"].as_str(), b["peer"].as_str()) {
                    b["sas"] = json!(sas(a, p));
                }
                if let Some(bid) = b["id"].as_str().map(str::to_owned) {
                    b["wake_configured"] = json!(gw::wake::is_configured(&bid));
                    b["wake_summary"] = gw::wake::summary(&bid).unwrap_or(Value::Null);
                    b["wake_history"] =
                        json!(s.bot_wake_history(&bid, 10).unwrap_or_default());
                }
            }
            Ok(json!(bots))
        }
        "device_info" => {
            let (did, slug) = {
                let s = store(&st);
                (s.device_id().to_string(), s.device_slug())
            };
            let fp = gw::device_identity(&st.engine)
                .ok()
                .map(|k| fingerprint(&k.public()));
            Ok(json!({
                "device_id": did,
                "device_slug": slug,
                "device_tag": device_tag(&did),
                "os": std::env::consts::OS,
                "fingerprint": fp
            }))
        }
        "set_device_slug" => {
            let raw = data["slug"].as_str().ok_or("缺少设备名")?;
            let slug = store(&st).set_device_slug(raw).map_err(err)?;
            SIGNAL.notify_one();
            Ok(json!({"device_slug": slug}))
        }
        "account_bots" => {
            let space = data["space"].as_str().ok_or("缺少团队空间")?;
            let v = bridge_v2(&st.engine, &st.hub, space, "bot/list", json!({})).await?;
            let (did, local_ids): (String, Vec<String>) = {
                let s = store(&st);
                let did = s.device_id().to_string();
                let ids = s
                    .bots()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|b| b["enabled"] == 1)
                    .filter_map(|b| b["id"].as_str().map(str::to_owned))
                    .collect();
                (did, ids)
            };
            let mut bots = v["bots"].as_array().cloned().unwrap_or_default();
            for b in &mut bots {
                let bid = b["id"].as_str().unwrap_or("");
                let local_ok = local_ids.iter().any(|x| x == bid);
                let in_grants = b["devices"]
                    .as_array()
                    .is_some_and(|ds| ds.iter().any(|d| d["device_id"] == did));
                b["authorized_locally"] = json!(local_ok && in_grants);
                b["space"] = json!(space);
            }
            Ok(json!(bots))
        }
        "times" => store(&st).bot_times().map(|v| json!(v)).map_err(err),
        "invite" => {
            let bot = new_id();
            let projects: Vec<String> =
                serde_json::from_value(data["projects"].clone()).map_err(err)?;
            let all_projects = data["all_projects"] == true;
            let remote = data["remote"] == true;
            let ticket = format!("dpp_{}", hash(&format!("{:?}", random::<32>()?)));
            let space = data["space"].as_str();
            let (device_id, device_slug) = {
                let s = store(&st);
                (s.device_id().to_string(), s.device_slug())
            };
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

            if let Some(space) = space {
                // 优先使用固定 DeviceIdentity + Hub v2 账号级单 Bot 协议（支持其余设备一键授权）
                let dev_key = gw::device_identity(&st.engine)?;
                let public = dev_key.public();
                let reg_v2 = bridge_v2(
                    &st.engine,
                    &st.hub,
                    space,
                    "bot/register",
                    json!({
                        "bot": bot,
                        "device_id": device_id,
                        "device_slug": device_slug,
                        "os": std::env::consts::OS,
                        "device_pub_key": public,
                        "ticket_hash": hash(&ticket)
                    }),
                )
                .await;
                if reg_v2.is_ok() {
                    store(&st)
                        .bot_invite_v2(
                            &bot,
                            &endpoint,
                            Some(space),
                            &public,
                            &ticket,
                            &projects,
                            remote,
                            all_projects,
                            None,
                            "auto",
                            "hub_v2",
                        )
                        .map_err(err)?;
                    SIGNAL.notify_one();
                    return Ok(json!(format!(
                        "miaomo-bot pair {endpoint}/api/bot/v2 --bot {bot} --ticket {ticket} --peer-key {public} --relay"
                    )));
                }
                // 向下兼容旧版 Hub（Schema v11/v12）：回退 v1 单机通道
                let key = devpulse_core::bot::Identity::generate()?;
                let v1_pub = key.public();
                gw::save(&bot, &key)?;
                store(&st)
                    .bot_invite(&bot, &endpoint, Some(space), &v1_pub, &ticket, &projects, remote)
                    .map_err(err)?;
                if let Err(reason) = bridge(
                    &st.engine,
                    &st.hub,
                    space,
                    "register",
                    json!({"bot": bot, "owner_key": v1_pub, "ticket_hash": hash(&ticket)}),
                )
                .await
                {
                    let _ = store(&st).bot_revoke(&bot);
                    gw::delete_secret_compat(&bot);
                    return Err(reason);
                }
                return Ok(json!(format!(
                    "miaomo-bot pair {endpoint}/api/bot/v1 --bot {bot} --ticket {ticket} --peer-key {v1_pub} --relay"
                )));
            }

            // 零 Hub 直连 / 局域网 / Tailscale 模式：同样复用本机固定 DeviceIdentity
            let dev_key = gw::device_identity(&st.engine)?;
            let public = dev_key.public();
            store(&st)
                .bot_invite_v2(
                    &bot,
                    &endpoint,
                    None,
                    &public,
                    &ticket,
                    &projects,
                    remote,
                    all_projects,
                    None,
                    "auto",
                    "direct",
                )
                .map_err(err)?;
            if let Err(reason) = reconcile(&st.engine).await {
                let _ = store(&st).bot_revoke(&bot);
                return Err(reason);
            }
            Ok(json!(format!(
                "miaomo-bot pair http://{endpoint}:17880/api/bot/v1 --bot {bot} --ticket {ticket} --peer-key {public}"
            )))
        }
        "authorize_local" => {
            // 第 2..N 台设备一键授权已配对账号级 Bot（0 CLI 操作）
            let space = data["space"].as_str().ok_or("缺少团队空间")?;
            let bot_pub = data["bot_pub_key"].as_str().ok_or("缺少 Bot 公钥")?;
            let bot_name = data["bot_name"].as_str().unwrap_or("私人 Bot");
            let projects: Vec<String> =
                serde_json::from_value(data["projects"].clone()).unwrap_or_default();
            let all_projects = data["all_projects"] == true;
            let remote = data["remote"] == true;
            let (url, _) = st
                .hub
                .token_for(&store(&st), space)?
                .ok_or("请先登录 Hub")?;
            let dev_key = gw::device_identity(&st.engine)?;
            let dev_pub = dev_key.public();
            let (device_id, device_slug, grant_ver) = {
                let mut s = store(&st);
                let ver = s
                    .bot_authorize_existing(
                        id,
                        &url,
                        space,
                        &dev_pub,
                        bot_pub,
                        bot_name,
                        &projects,
                        remote,
                        all_projects,
                        None,
                        "auto",
                    )
                    .map_err(err)?;
                (s.device_id().to_string(), s.device_slug(), ver)
            };
            let catalog = gw::build_sealed_catalog(&st.engine, id).map_err(err)?;
            if let Err(e) = bridge_v2(
                &st.engine,
                &st.hub,
                space,
                "bot/grant",
                json!({
                    "bot": id,
                    "device_id": device_id,
                    "device_slug": device_slug,
                    "os": std::env::consts::OS,
                    "device_pub_key": dev_pub,
                    "grant_version": grant_ver,
                    "sealed_catalog": catalog
                }),
            )
            .await
            {
                let _ = store(&st).bot_revoke(id);
                return Err(e);
            }
            SIGNAL.notify_one();
            Ok(json!(true))
        }
        "permissions" => {
            let projects: Vec<String> =
                serde_json::from_value(data["projects"].clone()).map_err(err)?;
            let all_projects = data["all_projects"] == true;
            let remote = data["remote"] == true;
            let targets = store(&st)
                .bot_permissions_ex(id, &projects, remote, all_projects, None, "auto")
                .map_err(err)?;
            for turn in targets.stopped_turns {
                st.engine.emit_bot_turn(&turn);
            }
            for task_id in targets.active_remote_tasks {
                let _ = st.engine.interrupt(&task_id).await;
            }
            // hub_v2 模式下立即刷新上传加密设备目录卡
            let binding = store(&st)
                .bots()
                .ok()
                .and_then(|bs| bs.into_iter().find(|b| b["id"] == id));
            if let Some(b) = binding
                && b["mode"] == "hub_v2"
                && let Some(space) = b["space"].as_str()
                && let Ok(catalog) = gw::build_sealed_catalog(&st.engine, id)
                && let Ok(dev_key) = gw::device_identity(&st.engine)
            {
                let (did, slug) = {
                    let s = store(&st);
                    (s.device_id().to_string(), s.device_slug())
                };
                let _ = bridge_v2(
                    &st.engine,
                    &st.hub,
                    space,
                    "bot/grant",
                    json!({
                        "bot": id,
                        "device_id": did,
                        "device_slug": slug,
                        "os": std::env::consts::OS,
                        "device_pub_key": dev_key.public(),
                        "grant_version": b["grant_version"].as_i64().unwrap_or(1),
                        "sealed_catalog": catalog
                    }),
                )
                .await;
            }
            Ok(json!(true))
        }
        "confirm" => {
            store(&st)
                .bot_confirm(id, data["sas"].as_str().unwrap_or_default())
                .map_err(err)?;
            let binding = store(&st)
                .bots()
                .ok()
                .and_then(|bs| bs.into_iter().find(|b| b["id"] == id));
            if let Some(b) = binding
                && b["mode"] == "hub_v2"
                && let Some(space) = b["space"].as_str()
            {
                let bot_name = b["profile"]["name"].as_str().unwrap_or("");
                bridge_v2(
                    &st.engine,
                    &st.hub,
                    space,
                    "bot/confirm",
                    json!({"bot": id, "bot_name": bot_name}),
                )
                .await?;
                let catalog = gw::build_sealed_catalog(&st.engine, id).map_err(err)?;
                let dev_key = gw::device_identity(&st.engine)?;
                let (did, slug) = {
                    let s = store(&st);
                    (s.device_id().to_string(), s.device_slug())
                };
                bridge_v2(
                    &st.engine,
                    &st.hub,
                    space,
                    "bot/grant",
                    json!({
                        "bot": id,
                        "device_id": did,
                        "device_slug": slug,
                        "os": std::env::consts::OS,
                        "device_pub_key": dev_key.public(),
                        "grant_version": b["grant_version"].as_i64().unwrap_or(1),
                        "sealed_catalog": catalog
                    }),
                )
                .await?;
                SIGNAL.notify_one();
            }
            Ok(json!(true))
        }
        "ungrant_local" => {
            // 仅停用本机访问，不影响该账号级 Bot 控制其他已授权电脑
            let b = store(&st)
                .bots()
                .map_err(err)?
                .into_iter()
                .find(|b| b["id"] == id)
                .ok_or("绑定不存在")?;
            let did = store(&st).device_id().to_string();
            let targets = store(&st).bot_revoke(id).map_err(err)?;
            for turn in targets.stopped_turns {
                st.engine.emit_bot_turn(&turn);
            }
            for task_id in targets.active_remote_tasks {
                let _ = st.engine.interrupt(&task_id).await;
            }
            gw::delete_secret_compat(&format!("wake-{id}"));
            reconcile(&st.engine).await?;
            if b["mode"] == "hub_v2"
                && let Some(space) = b["space"].as_str()
            {
                let _ = bridge_v2(
                    &st.engine,
                    &st.hub,
                    space,
                    "bot/ungrant",
                    json!({"bot": id, "device_id": did}),
                )
                .await;
            }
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
                if b["mode"] == "hub_v2" {
                    let _ = bridge_v2(&st.engine, &st.hub, space, "bot/revoke", json!({"bot": id})).await;
                } else {
                    bridge(&st.engine, &st.hub, space, "revoke", json!({"bot": id})).await?;
                }
            }
            Ok(json!(true))
        }
        "wake_config" => {
            // Wake 2.0 桌面端图形直配（支持显式允许本机回环/LAN/Tailscale 与可选 Authorization 头）
            let url = data["url"].as_str().ok_or("请填写唤醒 Webhook 地址")?;
            let secret = data["secret"].as_str().ok_or("请填写至少 16 位签名密钥")?;
            let auth_header = data["auth_header"].as_str();
            let allow_private = data["allow_private"] == true;
            let as_role = data["as_role"].as_str();
            gw::wake::configure_direct(id, url, secret, auth_header, allow_private, as_role)?;
            let binding = store(&st)
                .bots()
                .ok()
                .and_then(|bs| bs.into_iter().find(|b| b["id"] == id));
            if let Some(b) = binding
                && b["mode"] == "hub_v2"
                && let Some(space) = b["space"].as_str()
            {
                bridge_v2(
                    &st.engine,
                    &st.hub,
                    space,
                    "wake/set",
                    json!({
                        "bot": id,
                        "as_role": as_role.unwrap_or(""),
                        "url": url,
                        "secret": secret,
                        "auth_header": auth_header,
                        "allow_private": allow_private
                    }),
                )
                .await?;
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
                return Err("尚未配置唤醒 Webhook，请先点击「配置唤醒」并完成配置".into());
            }
            let binding = store(&st)
                .bots()
                .ok()
                .and_then(|bs| bs.into_iter().find(|b| b["id"] == id));
            if let Some(b) = binding
                && b["mode"] == "hub_v2"
                && let Some(space) = b["space"].as_str()
                && let Ok(res) = bridge_v2(
                    &st.engine,
                    &st.hub,
                    space,
                    "wake/test",
                    json!({"bot": id}),
                )
                .await
            {
                if res["ok"] == true {
                    return Ok(res["latency_ms"].clone());
                }
                return Err(res["error"]
                    .as_str()
                    .unwrap_or("Hub 测试唤醒失败，请检查唤醒地址与密钥配置")
                    .into());
            }
            gw::wake::send_with_record(Some(&st.engine), &json!({"bot_id": id, "intent": "test"}))
                .await
                .map(|ms| json!(ms))
                .map_err(|e| format!("测试唤醒失败：{e}"))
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
