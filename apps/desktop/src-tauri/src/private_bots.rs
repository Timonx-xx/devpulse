use super::{AppState, err, hub::HubClient, store};
use devpulse_core::{
    bot::{Frame, device_tag, fingerprint, hash, random},
    ids::{new_id, now_ms},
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
#[derive(Clone, Debug)]
struct HubBotHealth {
    ok: bool,
    reason: Option<String>,
    checked_at: i64,
}
static HUB_HEALTH: std::sync::LazyLock<std::sync::Mutex<HashMap<String, HubBotHealth>>> =
    std::sync::LazyLock::new(Default::default);
static HUB_WAKE_CACHE: std::sync::LazyLock<std::sync::Mutex<HashMap<String, Option<Value>>>> =
    std::sync::LazyLock::new(Default::default);

fn set_hub_wake_cache(bot_id: &str, summary: Option<Value>) {
    HUB_WAKE_CACHE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(bot_id.to_owned(), summary);
}

fn get_hub_wake_cache(bot_id: &str) -> Option<Option<Value>> {
    HUB_WAKE_CACHE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(bot_id)
        .cloned()
}

fn clear_hub_wake_cache(bot_id: &str) {
    HUB_WAKE_CACHE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(bot_id);
}

async fn ensure_local_wake_listener(e: &Arc<Engine>, host: &str) -> Result<SocketAddr, String> {
    let addr = address(host)?;
    let mut servers = SERVERS.lock().await;
    let servers = servers.get_or_insert_with(HashMap::new);
    let alive = servers.get(&addr).is_some_and(|h| !h.is_finished());
    if !alive {
        servers.insert(addr, gw::listen(e.clone(), addr).await?);
    }
    Ok(addr)
}

async fn sync_pending_local_wake_to_hub(st: &AppState, bot_id: &str, space: &str) {
    if !gw::wake::take_pending_hub_sync(bot_id) {
        return;
    }
    let Some(cfg) = gw::wake::read_raw_config(bot_id) else {
        return;
    };
    let Some(url) = cfg["url"].as_str() else {
        return;
    };
    let Some(secret) = cfg["secret"].as_str() else {
        return;
    };
    let res = bridge_v2(
        &st.engine,
        &st.hub,
        space,
        "wake/set",
        json!({
            "bot": bot_id,
            "as_role": cfg["as_role"].as_str().unwrap_or(""),
            "url": url,
            "secret": secret,
            "auth_header": cfg["auth_header"].as_str(),
            "allow_private": cfg["allow_private"].as_bool().unwrap_or(false),
        }),
    )
    .await;
    if res.is_err() {
        gw::wake::mark_pending_hub_sync(bot_id);
    } else {
        set_hub_wake_cache(
            bot_id,
            Some(json!({
                "url": url,
                "allow_private": cfg["allow_private"].as_bool().unwrap_or(false),
                "has_auth_header": cfg["auth_header"].as_str().is_some_and(|s| !s.trim().is_empty()),
                "as_role": cfg["as_role"].as_str().unwrap_or(""),
                "source": "hub",
            })),
        );
    }
}

async fn fetch_hub_wake_summary(st: &AppState, bot_id: &str, space: &str) -> Option<Option<Value>> {
    let res = bridge_v2(&st.engine, &st.hub, space, "wake/list", json!({"bot": bot_id}))
        .await
        .ok()?;
    // 每个 Bot 在 Hub 上只有一份配置：丢弃本机旧副本，其他设备的修改与清除在这里同样生效
    if res["shared"] == true {
        gw::wake::forget_local(bot_id);
    }
    let history = res["history"].clone();
    let first = res["wakes"]
        .as_array()
        .and_then(|arr| arr.iter().find(|w| w["state"].as_str().unwrap_or("active") == "active").or_else(|| arr.first()))
        .cloned()
        .map(|w| {
            json!({
                "url": w["url"].as_str().unwrap_or(""),
                "allow_private": w["allow_private"].as_bool().unwrap_or(false),
                "has_auth_header": w["has_auth_header"].as_bool().unwrap_or(false),
                "as_role": w["as_role"].as_str().unwrap_or(""),
                "last_status": w["last_status"],
                "last_error": w["last_error"],
                "last_ring_at": w["last_ring_at"],
                "history": history,
                "source": "hub",
            })
        });
    set_hub_wake_cache(bot_id, first.clone());
    Some(first)
}

/// 取出 Hub 随配置返回的响铃历史；旧版 Hub 没有时返回 None，由调用方改用本机记录。
fn take_history(summary: &mut Option<Value>) -> Option<Value> {
    summary.as_mut()?.as_object_mut()?.remove("history").filter(Value::is_array)
}

fn set_hub_health(bot_id: &str, ok: bool, reason: Option<String>) {
    let mut map = HUB_HEALTH.lock().unwrap_or_else(|p| p.into_inner());
    map.insert(
        bot_id.to_owned(),
        HubBotHealth {
            ok,
            reason,
            checked_at: now_ms(),
        },
    );
}

fn get_hub_health(bot_id: &str) -> Option<HubBotHealth> {
    HUB_HEALTH
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(bot_id)
        .cloned()
}

fn clear_hub_health(bot_id: &str) {
    HUB_HEALTH
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(bot_id);
}

async fn is_gateway_listening(endpoint: &str) -> bool {
    let Ok(addr) = address(endpoint) else {
        return false;
    };
    let servers = SERVERS.lock().await;
    servers
        .as_ref()
        .and_then(|m| m.get(&addr))
        .is_some_and(|h| !h.is_finished())
}

fn parse_allowed_agents(data: &Value) -> Option<Vec<String>> {
    let arr = data.get("allowed_agents")?.as_array()?;
    let list: Vec<String> = arr
        .iter()
        .filter_map(|v| v.as_str().map(str::trim))
        .filter(|s| !s.is_empty() && !s.starts_with("bot:"))
        .map(str::to_owned)
        .collect();
    if list.is_empty() { None } else { Some(list) }
}

fn parse_ttl(data: &Value) -> Result<Option<i64>, String> {
    devpulse_core::store::bots::parse_ttl_days(data["ttl_days"].as_i64()).map_err(err)
}

fn parse_max_runtime_mode(data: &Value) -> String {
    match data["max_runtime_mode"].as_str() {
        Some("supervised") => "supervised".into(),
        _ => "auto".into(),
    }
}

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

/// 把本机对某个 Bot 开放的项目目录卡加密上传到 Hub；非 Hub v2 绑定无需上传。
pub(crate) async fn push_catalog(e: &std::sync::Arc<Engine>, hub: &HubClient, b: &Value) -> Result<(), String> {
    let (Some(id), Some(space)) = (b["id"].as_str(), b["space"].as_str()) else { return Ok(()) };
    if b["mode"] != "hub_v2" {
        return Ok(());
    }
    let catalog = gw::build_sealed_catalog(e, id).map_err(err)?;
    let dev_key = gw::device_identity(e)?;
    let (did, slug) = {
        let s = e.store().lock().unwrap_or_else(|p| p.into_inner());
        (s.device_id().to_string(), s.device_slug())
    };
    bridge_v2(
        e,
        hub,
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
    .await
    .map(|_| ())
}

pub(crate) async fn bridge_v2(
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
    gw::wake::clear_pending(bot_id);
    clear_hub_health(bot_id);
    let _ = reconcile(e).await;
}

async fn poll_v1(e: &Arc<Engine>, hub: &HubClient, b: &Value) -> Result<(), String> {
    let Some(space) = b["space"].as_str() else {
        return Ok(());
    };
    let bot_id = b["id"].as_str().unwrap_or_default();
    let v = match bridge(e, hub, space, "pull", json!({"bot": b["id"]})).await {
        Ok(v) => {
            set_hub_health(bot_id, true, None);
            v
        }
        Err(reason) => {
            if reason.contains("404") || reason.contains("Not Found") {
                set_hub_health(
                    bot_id,
                    false,
                    Some("Hub 中已不存在该 Bot 记录（可能已被吊销或重置），请清理后重新绑定".into()),
                );
            } else if reason.contains("请先登录 Hub") {
                set_hub_health(bot_id, false, Some("尚未登录团队空间，无法连接中继".into()));
            }
            return Err(reason);
        }
    };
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
    let pulled = match bridge_v2(
        e,
        hub,
        space,
        "mail/pull",
        json!({"bot": bot_id, "device_id": device_id, "limit": 20}),
    )
    .await
    {
        Ok(v) => {
            set_hub_health(bot_id, true, None);
            v
        }
        Err(reason) => {
            if reason.contains("404") || reason.contains("Not Found") {
                set_hub_health(
                    bot_id,
                    false,
                    Some("Hub 上该 Bot 已被吊销或尚未升级至 Schema v13，请校验或清理重绑".into()),
                );
            } else if reason.contains("请先登录 Hub") {
                set_hub_health(bot_id, false, Some("尚未登录团队空间，无法连接双向加密邮局".into()));
            }
            return Err(reason);
        }
    };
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
    gw::register_secrets_dir(e.data_dir().join("bot-secrets"));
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
            super::remote_access::settle_grants(&e).await;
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
                "vendor": "绑定 Bot",
                "driver": "external_bot",
                "custom_models": b["profile"]["sub_roles"].as_array().cloned().unwrap_or_default()
            }))
            .ok()
        })
        .collect()
}

fn evaluate_binding_status(
    b: &Value,
    active_project_ids: &std::collections::HashSet<String>,
    gateway_listening: bool,
    hub_logged_in: bool,
    hub_health: Option<&HubBotHealth>,
    now: i64,
) -> (&'static str, Option<String>, usize) {
    let enabled = b["enabled"].as_i64().unwrap_or(0) == 1;
    let peer_ok = b["peer"].as_str().is_some_and(|s| !s.is_empty());
    let all_projects = b["all_projects"].as_i64().unwrap_or(0) == 1;
    let active_projects = b["projects"]
        .as_array()
        .map(|ps| {
            ps.iter()
                .filter(|p| {
                    p["id"]
                        .as_str()
                        .is_some_and(|id| active_project_ids.contains(id))
                })
                .count()
        })
        .unwrap_or(0);

    if !enabled {
        let expires = b["expires"].as_i64().unwrap_or(0);
        if expires <= now {
            return ("expired", Some("配对邀请已过期，请重新发起连接".into()), active_projects);
        }
        if peer_ok {
            return (
                "pending_confirm",
                Some("Bot 已发起连接，请输入 Bot 端显示的 6 位确认码".into()),
                active_projects,
            );
        }
        return (
            "pending_claim",
            Some("等待 Bot 运行配对命令".into()),
            active_projects,
        );
    }

    if !peer_ok {
        return (
            "broken",
            Some("缺少 Bot 公钥（无效绑定记录），请清理后重新绑定".into()),
            active_projects,
        );
    }
    if !all_projects && active_projects == 0 {
        return (
            "broken",
            Some("白名单内的项目已全部移除，请重新勾选项目或清理绑定".into()),
            active_projects,
        );
    }
    if b["grant_expired"] == true {
        return ("grant_expired", Some("授权已到期，Bot 已无法访问这台电脑。续期后立即恢复".into()), active_projects);
    }
    let is_hub = b["space"].as_str().is_some();
    if is_hub {
        if !hub_logged_in {
            return (
                "broken",
                Some("未登录对应团队 Hub，无法与 Bot 通信".into()),
                active_projects,
            );
        }
        if let Some(h) = hub_health
            && !h.ok
        {
            return (
                "broken",
                h.reason
                    .clone()
                    .or_else(|| Some("Hub 侧该 Bot 状态异常，请点击「验证连接」排查".into())),
                active_projects,
            );
        }
    } else if !gateway_listening {
        let ep = b["endpoint"].as_str().unwrap_or("127.0.0.1");
        return (
            "broken",
            Some(format!("本机网关未在 {ep}:17880 监听，请点击「验证连接」重启或检查端口占用")),
            active_projects,
        );
    }

    if b["seen"].as_i64().is_some_and(|t| t > 0) {
        ("connected", None, active_projects)
    } else {
        (
            "awaiting_handshake",
            Some("已确认授权，但尚未收到 Bot 真实认证请求；请在 Bot 端运行 miaomo-bot auth status 完成首次连通".into()),
            active_projects,
        )
    }
}

#[tauri::command]
pub async fn private_bot(
    st: State<'_, AppState>,
    action: String,
    data: Value,
) -> Result<Value, String> {
    let id = data["id"].as_str().unwrap_or_default();
    match action.as_str() {
        "cli-status" => tokio::task::spawn_blocking(miaomo_bot::update::inspect_installed)
            .await
            .map_err(err),
        "cli-install" => miaomo_bot::update::ensure_installed().await,
        "personal-room" => {
            use devpulse_core::mesh::{field,encrypt_event,decrypt_events};
            let space=field(&data,"space")?;
            let project="personal";
            let op=field(&data,"op")?;
            let (url,token)=st.hub.token_for(&store(&st),space)?.ok_or("请登录团队")?;
            let identity=gw::device_identity(&st.engine)?;
            let mut body=json!({"key":identity.public(),"project":project,"op":op});
            for k in ["name","members","lead","rounds","id","target","roundtable"] {
                if let Some(val)=data.get(k){body[k]=val.clone();}
            }
            if matches!(op,"send"|"conclude"){
                let sealed=encrypt_event(&identity,field(&data,"id")?,&data["keys"],field(&data,"text")?)?;
                body["event"]=sealed["event"].clone();
                body["frames"]=sealed["frames"].clone();
            }
            let mut out=st.hub.request(&url,&token,"POST","/api/mesh",Some(body)).await?;
            if op=="list" {
                for entry in out["rooms"].as_array_mut().ok_or("请升级团队中心")?{
                    decrypt_events(&identity,entry)?;
                }
            }
            Ok(out)
        }
        "rooms" => store(&st).rooms(None).map_err(err),
        op if op.starts_with("room/") => {
            let value=store(&st).change_room(None,&op[5..],&data).map_err(err)?;
            gw::notify_inbox();
            Ok(value)
        }
        "list" => {
            let now = now_ms();
            let (mut bots, active_project_ids, hub_spaces_logged_in) = {
                let s = store(&st);
                let _ = s.bot_prune_expired();
                let bots = s.bots().map_err(err)?;
                let proj_ids: std::collections::HashSet<String> = s
                    .list_projects()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|p| p.project.id)
                    .collect();
                let mut logged_in = std::collections::HashSet::new();
                for b in &bots {
                    if let Some(sp) = b["space"].as_str()
                        && st.hub.token_for(&s, sp).ok().flatten().is_some()
                    {
                        logged_in.insert(sp.to_owned());
                    }
                }
                (bots, proj_ids, logged_in)
            };
            for b in &mut bots {
                let bid = b["id"].as_str().unwrap_or_default().to_owned();
                let is_hub = b["space"].as_str().is_some();
                let gateway_ok = if is_hub {
                    true
                } else {
                    is_gateway_listening(b["endpoint"].as_str().unwrap_or("127.0.0.1")).await
                };
                let hub_logged_in = b["space"]
                    .as_str()
                    .is_some_and(|sp| hub_spaces_logged_in.contains(sp));
                let health = get_hub_health(&bid);
                let (state_label, reason, active_proj_count) = evaluate_binding_status(
                    b,
                    &active_project_ids,
                    gateway_ok,
                    hub_logged_in,
                    health.as_ref(),
                    now,
                );
                b["hosted"] = json!(gw::is_hosted(&st.engine, &bid));
                b["binding_state"] = json!(state_label);
                b["binding_reason"] = json!(reason);
                b["gateway_listening"] = json!(gateway_ok);
                b["hub_verified"] = json!(health.as_ref().map(|h| h.ok));
                b["hub_checked_at"] = json!(health.as_ref().map(|h| h.checked_at));
                b["peer_claimed"] = json!(b["peer"].as_str().is_some_and(|s| !s.is_empty()));
                b["active_project_count"] = json!(active_proj_count);
                let expires = b["expires"].as_i64().unwrap_or(0);
                b["expires_in_ms"] = json!((expires - now).max(0));
                // 安全约束：不再把 6 位确认码直接下发给前端列表，防止盲点确认；确认码必须由 Bot 端提供、用户在桌面输入核验
                if !bid.is_empty() {
                    let is_hub_v2 = b["mode"] == "hub_v2";
                    let sp_owned = b["space"].as_str().map(str::to_owned);
                    if is_hub_v2
                        && hub_logged_in
                        && let Some(ref sp) = sp_owned
                    {
                        sync_pending_local_wake_to_hub(&st, &bid, sp).await;
                    }
                    let local_configured = gw::wake::is_configured(&bid);
                    let local_summary = gw::wake::summary(&bid);
                    let hub_summary = if is_hub_v2 && hub_logged_in {
                        if let Some(ref sp) = sp_owned {
                            match fetch_hub_wake_summary(&st, &bid, sp).await {
                                Some(v) => v,
                                None => get_hub_wake_cache(&bid).flatten(),
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    let mut effective_summary = hub_summary.or(local_summary);
                    let effective_configured = effective_summary.is_some() || local_configured;
                    let hub_history = take_history(&mut effective_summary);
                    let s = store(&st);
                    b["wake_configured"] = json!(effective_configured);
                    b["wake_summary"] = effective_summary.unwrap_or(Value::Null);
                    b["pending_wake_summary"] = gw::wake::pending_summary(&bid).unwrap_or(Value::Null);
                    b["wake_history"] = hub_history.unwrap_or_else(|| json!(s.bot_wake_history(&bid, 10).unwrap_or_default()));
                    b["wake_ticket_expires_at"] = json!(s.bot_wake_ticket_status(&bid).ok().flatten());
                }
            }
            Ok(json!(bots))
        }
        "verify" => {
            // 对指定 Bot 执行端到端真实绑定与连通校验（拒绝假绑定）
            let b = store(&st)
                .bots()
                .map_err(err)?
                .into_iter()
                .find(|x| x["id"] == id)
                .ok_or("未找到该 Bot 绑定记录")?;
            let enabled = b["enabled"].as_i64().unwrap_or(0) == 1;
            if !enabled {
                return Ok(json!({
                    "ok": false,
                    "binding_state": if b["peer"].is_string() { "pending_confirm" } else { "pending_claim" },
                    "binding_reason": "该 Bot 尚未完成确认码验证",
                    "gateway_listening": false,
                    "hub_verified": false,
                    "seen": Value::Null,
                }));
            }
            let space = b["space"].as_str().map(str::to_owned);
            let mode = b["mode"].as_str().unwrap_or("direct").to_owned();
            let local_peer = b["peer"].as_str().unwrap_or_default().to_owned();
            let endpoint = b["endpoint"].as_str().unwrap_or("127.0.0.1").to_owned();
            let did = store(&st).device_id().to_string();

            let mut gateway_listening = true;
            let mut hub_verified: Option<bool> = None;

            if let Some(sp) = space.as_deref() {
                if mode == "hub_v2" {
                    match bridge_v2(&st.engine, &st.hub, sp, "bot/list", json!({})).await {
                        Ok(v) => {
                            let found = v["bots"]
                                .as_array()
                                .and_then(|arr| arr.iter().find(|item| item["id"] == id));
                            match found {
                                None => {
                                    let msg = "Hub 中已不存在该 Bot（可能已被其他设备吊销或 Hub 已重置），请清理后重新绑定".to_string();
                                    set_hub_health(id, false, Some(msg));
                                    hub_verified = Some(false);
                                }
                                Some(remote_bot) => {
                                    let confirmed = remote_bot["confirmed"].as_bool().unwrap_or(false);
                                    let remote_pub = remote_bot["bot_pub_key"].as_str().unwrap_or_default();
                                    let granted_here = remote_bot["devices"]
                                        .as_array()
                                        .is_some_and(|ds| ds.iter().any(|d| d["device_id"] == did));
                                    if !confirmed {
                                        set_hub_health(id, false, Some("Hub 上该 Bot 尚未完成确认（半完成假绑定），请重新确认或清理重绑".into()));
                                        hub_verified = Some(false);
                                    } else if !remote_pub.is_empty() && !local_peer.is_empty() && remote_pub != local_peer {
                                        set_hub_health(id, false, Some("本机与 Hub 的 Bot 公钥不一致，请清理后重新绑定".into()));
                                        hub_verified = Some(false);
                                    } else if !granted_here {
                                        set_hub_health(id, false, Some("当前设备不在 Hub 授权列表中，请重新授权控制本机".into()));
                                        hub_verified = Some(false);
                                    } else {
                                        if let Some(ts) = remote_bot["bot_last_seen_at"].as_i64()
                                            && ts > 0
                                        {
                                            let _ = store(&st).bot_touch_seen(id, ts);
                                        }
                                        set_hub_health(id, true, None);
                                        hub_verified = Some(true);
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            set_hub_health(id, false, Some(format!("无法校验 Hub 状态：{e}")));
                            hub_verified = Some(false);
                        }
                    }
                } else {
                    match bridge(&st.engine, &st.hub, sp, "pull", json!({"bot": id})).await {
                        Ok(_) => {
                            set_hub_health(id, true, None);
                            hub_verified = Some(true);
                        }
                        Err(e) => {
                            let msg = if e.contains("404") || e.contains("Not Found") {
                                "Hub 中已不存在该 Bot 记录，请清理后重新绑定".to_string()
                            } else {
                                format!("Hub 校验失败：{e}")
                            };
                            set_hub_health(id, false, Some(msg));
                            hub_verified = Some(false);
                        }
                    }
                }
            } else {
                let _ = reconcile(&st.engine).await;
                gateway_listening = is_gateway_listening(&endpoint).await;
            }

            let now = now_ms();
            let (fresh_b, active_project_ids, hub_logged_in) = {
                let s = store(&st);
                let fresh = s
                    .bots()
                    .map_err(err)?
                    .into_iter()
                    .find(|x| x["id"] == id)
                    .ok_or("未找到该 Bot 绑定记录")?;
                let proj_ids: std::collections::HashSet<String> = s
                    .list_projects()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|p| p.project.id)
                    .collect();
                let logged_in = space
                    .as_deref()
                    .is_some_and(|sp| st.hub.token_for(&s, sp).ok().flatten().is_some());
                (fresh, proj_ids, logged_in)
            };
            let health = get_hub_health(id);
            let (state_label, reason, _) = evaluate_binding_status(
                &fresh_b,
                &active_project_ids,
                gateway_listening,
                hub_logged_in,
                health.as_ref(),
                now,
            );
            Ok(json!({
                "ok": state_label == "connected",
                "binding_state": state_label,
                "binding_reason": reason,
                "gateway_listening": gateway_listening,
                "hub_verified": hub_verified,
                "seen": fresh_b["seen"],
            }))
        }
        "cancel_invite" => {
            let pending = store(&st)
                .bots()
                .ok()
                .and_then(|bs| bs.into_iter().find(|b| b["id"] == id && b["enabled"] == 0));
            let removed = store(&st).bot_cancel_invite(id).map_err(err)?;
            gw::wake::clear_pending(id);
            clear_hub_health(id);
            if let Some(b) = pending {
                gw::delete_secret_compat(id);
                if let Some(space) = b["space"].as_str() {
                    if b["mode"] == "hub_v2" {
                        let _ = bridge_v2(&st.engine, &st.hub, space, "bot/revoke", json!({"bot": id})).await;
                    } else {
                        let _ = bridge(&st.engine, &st.hub, space, "revoke", json!({"bot": id})).await;
                    }
                }
            }
            let _ = reconcile(&st.engine).await;
            Ok(json!(removed))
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
                // 其他设备改过的名称同步到本机
                if local_ok && let Some(name) = b["bot_name"].as_str().filter(|n| !n.is_empty()) {
                    let _ = store(&st).bot_rename(bid, name);
                }
                if local_ok && in_grants {
                    if let Some(ts) = b["bot_last_seen_at"].as_i64()
                        && ts > 0
                    {
                        let _ = store(&st).bot_touch_seen(bid, ts);
                    }
                    set_hub_health(bid, true, None);
                } else if local_ok && !in_grants {
                    set_hub_health(bid, false, Some("当前设备未在 Hub 授权列表中，请重新授权或清理无效记录".into()));
                }
                b["authorized_locally"] = json!(local_ok && in_grants);
                b["space"] = json!(space);
            }
            Ok(json!(bots))
        }
        "times" => store(&st).bot_times().map(|v| json!(v)).map_err(err),
        "invite" => {
            let _ = store(&st).bot_prune_expired();
            let bot = new_id();
            let projects: Vec<String> =
                serde_json::from_value(data["projects"].clone()).map_err(err)?;
            let all_projects = data["all_projects"] == true;
            let remote = data["remote"] == true;
            let allowed_agents = parse_allowed_agents(&data);
            let max_runtime_mode = parse_max_runtime_mode(&data);
            let ttl = parse_ttl(&data)?;
            let ticket = format!("dpp_{}", hash(&format!("{:?}", random::<32>()?)));
            let space = data["space"].as_str();
            let (device_id, device_slug) = {
                let s = store(&st);
                (s.device_id().to_string(), s.device_slug())
            };
            let expires_at = now_ms() + 900_000;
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
                            allowed_agents.as_deref(),
                            &max_runtime_mode,
                            "hub_v2",
                        )
                        .map_err(err)?;
            store(&st).bot_set_ttl(&bot, ttl).map_err(err)?;
                    SIGNAL.notify_one();
                    let command = format!(
                        "miaomo-bot pair {endpoint}/api/bot/v2 --bot {bot} --ticket {ticket} --peer-key {public} --relay"
                    );
                    return Ok(json!({
                        "id": bot,
                        "command": command,
                        "mode": "hub_v2",
                        "endpoint": endpoint,
                        "device_slug": device_slug,
                        "expires_at": expires_at,
                    }));
                }
                // 向下兼容旧版 Hub（Schema v11/v12）：回退 v1 单机通道
                let key = devpulse_core::bot::Identity::generate()?;
                let v1_pub = key.public();
                gw::save(&bot, &key)?;
                store(&st)
                    .bot_invite_v2(
                        &bot,
                        &endpoint,
                        Some(space),
                        &v1_pub,
                        &ticket,
                        &projects,
                        remote,
                        all_projects,
                        allowed_agents.as_deref(),
                        &max_runtime_mode,
                        "hub_v1",
                    )
                    .map_err(err)?;
            store(&st).bot_set_ttl(&bot, ttl).map_err(err)?;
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
                let command = format!(
                    "miaomo-bot pair {endpoint}/api/bot/v1 --bot {bot} --ticket {ticket} --peer-key {v1_pub} --relay"
                );
                return Ok(json!({
                    "id": bot,
                    "command": command,
                    "mode": "hub_v1",
                    "endpoint": endpoint,
                    "device_slug": device_slug,
                    "expires_at": expires_at,
                }));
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
                    allowed_agents.as_deref(),
                    &max_runtime_mode,
                    "direct",
                )
                .map_err(err)?;
            store(&st).bot_set_ttl(&bot, ttl).map_err(err)?;
            if let Err(reason) = reconcile(&st.engine).await {
                let _ = store(&st).bot_revoke(&bot);
                return Err(reason);
            }
            let command = format!(
                "miaomo-bot pair http://{endpoint}:17880/api/bot/v1 --bot {bot} --ticket {ticket} --peer-key {public}"
            );
            Ok(json!({
                "id": bot,
                "command": command,
                "mode": "direct",
                "endpoint": endpoint,
                "device_slug": device_slug,
                "expires_at": expires_at,
            }))
        }
        "set_ttl" => {
            // 修改有效期或续期：从现在起重新计时
            store(&st).bot_set_ttl(id, parse_ttl(&data)?).map_err(err)?;
            SIGNAL.notify_one();
            Ok(json!(true))
        }
        "authorize_local" => {
            // 第 2..N 台设备一键授权已配对账号级 Bot（0 CLI 操作）
            let space = data["space"].as_str().ok_or("缺少团队空间")?;
            let bot_pub = data["bot_pub_key"].as_str().ok_or("缺少 Bot 公钥")?;
            let bot_name = data["bot_name"].as_str().unwrap_or("Bot");
            let projects: Vec<String> =
                serde_json::from_value(data["projects"].clone()).unwrap_or_default();
            let all_projects = data["all_projects"] == true;
            let remote = data["remote"] == true;
            let allowed_agents = parse_allowed_agents(&data);
            let max_runtime_mode = parse_max_runtime_mode(&data);
            let ttl = parse_ttl(&data)?;
            let hosted = data["hosted"] == true;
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
                        allowed_agents.as_deref(),
                        &max_runtime_mode,
                    )
                    .map_err(err)?;
                s.bot_set_ttl(id, ttl).map_err(err)?;
                s.meta_set(&format!("bot_hosted:{id}"), hosted.then_some("1")).map_err(err)?;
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
            if let Some(ts) = data["bot_last_seen_at"].as_i64()
                && ts > 0
            {
                let _ = store(&st).bot_touch_seen(id, ts);
            }
            set_hub_health(id, true, None);
            SIGNAL.notify_one();
            Ok(json!(true))
        }
        "permissions" => {
            let projects: Vec<String> =
                serde_json::from_value(data["projects"].clone()).map_err(err)?;
            let all_projects = data["all_projects"] == true;
            let remote = data["remote"] == true;
            let allowed_agents = parse_allowed_agents(&data);
            let max_runtime_mode = parse_max_runtime_mode(&data);
            let targets = store(&st)
                .bot_permissions_ex(
                    id,
                    &projects,
                    remote,
                    all_projects,
                    allowed_agents.as_deref(),
                    &max_runtime_mode,
                )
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
            if let Some(b) = binding {
                let _ = push_catalog(&st.engine, &st.hub, &b).await;
            }
            Ok(json!(true))
        }
        "confirm" => {
            // 原子确认：先校验 6 位确认码（不改写 enabled），Hub v2 先远端确认与上传目录卡成功后再提交本地 enabled=1，根治半完成假绑定
            let raw_code = data["code"]
                .as_str()
                .or_else(|| data["sas"].as_str())
                .unwrap_or_default();
            let normalized = store(&st).bot_verify_sas(id, raw_code).map_err(err)?;
            let binding = store(&st)
                .bots()
                .ok()
                .and_then(|bs| bs.into_iter().find(|b| b["id"] == id));
            let is_hub_v2 = binding.as_ref().is_some_and(|b| b["mode"] == "hub_v2");
            let space_owned = binding
                .as_ref()
                .and_then(|b| b["space"].as_str())
                .map(str::to_owned);
            if let Some(ref b) = binding
                && b["mode"] == "hub_v2"
                && let Some(ref space) = space_owned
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
                set_hub_health(id, true, None);
            }
            store(&st).bot_confirm(id, &normalized).map_err(err)?;
            // 配对时若 Bot 自动携带了通知配置，且用户未取消勾选，则随确认一并激活并同步至 Hub
            let apply_pending_wake = data["apply_pending_wake"].as_bool().unwrap_or(true);
            let mut wake_auto_configured = false;
            let mut wake_summary = Value::Null;
            if let Some(pending) = gw::wake::take_pending(id)
                && apply_pending_wake
                && let Some(url) = pending["url"].as_str()
                && let Some(secret) = pending["secret"].as_str()
                && let Ok(auth) = devpulse_core::wake_page::normalize_auth(pending["auth_header"].as_str().unwrap_or(""))
            {
                let auth_header = auth.as_deref();
                let allow_private = pending["allow_private"].as_bool().unwrap_or(false);
                let as_role = pending["as_role"].as_str().unwrap_or("");
                if gw::wake::configure_direct(
                    id,
                    url,
                    secret,
                    auth_header,
                    allow_private,
                    Some(as_role),
                )
                .is_ok()
                {
                    wake_auto_configured = true;
                    wake_summary = gw::wake::summary(id).unwrap_or(Value::Null);
                    if is_hub_v2 && let Some(ref space) = space_owned {
                        let synced = bridge_v2(
                            &st.engine,
                            &st.hub,
                            space,
                            "wake/set",
                            json!({
                                "bot": id,
                                "as_role": as_role,
                                "url": url,
                                "secret": secret,
                                "auth_header": auth_header,
                                "allow_private": allow_private,
                            }),
                        )
                        .await;
                        if synced.is_ok() {
                            set_hub_wake_cache(
                                id,
                                Some(json!({
                                    "url": url,
                                    "allow_private": allow_private,
                                    "has_auth_header": auth_header.is_some_and(|s| !s.trim().is_empty()),
                                    "as_role": as_role,
                                    "source": "hub",
                                })),
                            );
                        } else {
                            gw::wake::mark_pending_hub_sync(id);
                        }
                    }
                }
            }
            let _ = reconcile(&st.engine).await;
            SIGNAL.notify_one();
            Ok(json!({
                "ok": true,
                "id": id,
                "binding_state": "awaiting_handshake",
                "wake_auto_configured": wake_auto_configured,
                "wake_summary": wake_summary,
            }))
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
            gw::wake::clear_pending(id);
            clear_hub_health(id);
            clear_hub_wake_cache(id);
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
            gw::wake::clear_pending(id);
            clear_hub_health(id);
            clear_hub_wake_cache(id);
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
        "rename" => {
            let name: String = data["name"].as_str().unwrap_or("").trim().chars().take(64).collect();
            if name.is_empty() {
                return Err("请填写 Bot 名称".into());
            }
            let b = store(&st).bots().map_err(err)?.into_iter().find(|b| b["id"] == id).ok_or("未找到该 Bot 绑定记录")?;
            // 先改 Hub，避免本机改了而其他设备没改
            if b["mode"] == "hub_v2"
                && let Some(space) = b["space"].as_str()
            {
                bridge_v2(&st.engine, &st.hub, space, "bot/rename", json!({"bot": id, "bot_name": name}))
                    .await
                    .map_err(|e| {
                        if e.contains("404") || e.contains("Not Found") { "未改名：请先升级团队 Hub 到 v0.2.180 或更高版本".to_owned() } else { format!("未改名：{e}") }
                    })?;
            }
            store(&st).bot_rename(id, &name).map_err(err)?;
            Ok(json!({"ok": true, "name": name}))
        }
        "wake_config" => {
            // Wake 2.0 桌面端图形直配：签名密钥可选（未填时自动沿用旧密钥或自动生成），私网地址自动识别
            let pasted = devpulse_core::wake_page::split_webhook(data["url"].as_str().unwrap_or("")).0;
            let url = Some(pasted.as_str()).filter(|s| !s.is_empty()).ok_or("请填写唤醒 Webhook 地址")?;
            let secret_opt = data["secret"].as_str();
            let auth_input = devpulse_core::wake_page::auth_from_json(&data)?;
            let auth_header = auth_input.as_deref();
            let keep_existing_auth = data["keep_existing_auth"] == true;
            let allow_private = data["allow_private"]
                .as_bool()
                .unwrap_or_else(|| gw::wake::is_likely_private_url(url));
            let as_role = data["as_role"].as_str();
            let hub_space = store(&st)
                .bots()
                .map_err(err)?
                .into_iter()
                .find(|b| b["id"] == id && b["mode"] == "hub_v2")
                .and_then(|b| b["space"].as_str().map(str::to_owned));
            // Hub v2 以 Hub 上的配置为准：本机副本可能没有（网页或命令行填写）或已过期，不能拿来覆盖
            let mut stale_role = None;
            if let Some(space) = hub_space.as_deref() {
                sync_pending_local_wake_to_hub(&st, id, space).await;
                let current = fetch_hub_wake_summary(&st, id, space)
                    .await
                    .ok_or("暂时无法读取团队 Hub 上的唤醒配置，请稍后再试")?;
                if let Some(cur) = current {
                    let prev_role = cur["as_role"].as_str().unwrap_or("").to_owned();
                    let keep_auth = keep_existing_auth && auth_header.is_none() && cur["has_auth_header"] == true;
                    let role = as_role.unwrap_or("").trim();
                    match bridge_v2(
                        &st.engine,
                        &st.hub,
                        space,
                        "wake/update",
                        json!({
                            "bot": id, "prev_role": prev_role, "as_role": role, "url": url, "secret": secret_opt,
                            "auth_header": auth_header, "keep_auth": keep_auth, "allow_private": allow_private,
                        }),
                    )
                    .await
                    {
                        Ok(res) => {
                            gw::wake::forget_local(id);
                            set_hub_wake_cache(
                                id,
                                Some(json!({
                                    "url": url.trim(), "allow_private": allow_private, "as_role": role,
                                    "has_auth_header": res["has_auth_header"] == true, "source": "hub",
                                })),
                            );
                            return Ok(json!({"ok": true, "url": url.trim(), "allow_private": allow_private, "secret_generated": false}));
                        }
                        // 旧版 Hub 不支持沿用：宁可让用户重填，也不能清空或换成旧 token
                        Err(e) if keep_auth => {
                            return Err(format!("未保存：无法沿用 Hub 上的 Authorization（{e}）。请重新填写 Authorization 后保存，或先升级团队 Hub"));
                        }
                        Err(_) => stale_role = (prev_role != role).then_some(prev_role),
                    }
                }
            }
            let (effective_secret, effective_auth, secret_generated) = gw::wake::configure_direct_ex(
                id,
                url,
                secret_opt,
                auth_header,
                keep_existing_auth,
                allow_private,
                as_role,
            )?;
            if let Some(space) = hub_space.as_deref() {
                bridge_v2(
                    &st.engine,
                    &st.hub,
                    space,
                    "wake/set",
                    json!({
                        "bot": id,
                        "as_role": as_role.unwrap_or(""),
                        "url": url,
                        "secret": effective_secret,
                        "auth_header": effective_auth.as_deref(),
                        "allow_private": allow_private
                    }),
                )
                .await?;
                if let Some(old) = stale_role {
                    let _ = bridge_v2(&st.engine, &st.hub, space, "wake/delete", json!({"bot": id, "as_role": old})).await;
                }
                set_hub_wake_cache(
                    id,
                    Some(json!({
                        "url": url,
                        "allow_private": allow_private,
                        "has_auth_header": effective_auth.as_deref().is_some_and(|s| !s.trim().is_empty()),
                        "as_role": as_role.unwrap_or(""),
                        "source": "hub",
                    })),
                );
            }
            Ok(json!({
                "ok": true,
                "url": url.trim(),
                "allow_private": allow_private,
                "secret_generated": secret_generated,
            }))
        }
        "wake_ticket" => {
            // 生成 30 分钟一次性唤醒配置链接（供浏览器填写 Webhook，提交即作废）
            let b = store(&st)
                .bots()
                .map_err(err)?
                .into_iter()
                .find(|x| x["id"] == id)
                .ok_or("未找到该 Bot 绑定记录")?;
            if b["enabled"].as_i64().unwrap_or(0) != 1 {
                return Err("请先完成该 Bot 的 6 位确认码绑定，再配置唤醒".into());
            }
            let bot_name = b["profile"]["name"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("Bot")
                .to_owned();
            let is_hub_v2 = b["mode"] == "hub_v2";
            let space = b["space"].as_str().map(str::to_owned);
            let endpoint = b["endpoint"].as_str().unwrap_or("127.0.0.1").to_owned();

            if is_hub_v2 && let Some(sp) = space.as_deref() {
                let hub_url = st
                    .hub
                    .token_for(&store(&st), sp)?
                    .map(|(u, _)| u)
                    .ok_or("请先登录团队 Hub")?;
                match bridge_v2(
                    &st.engine,
                    &st.hub,
                    sp,
                    "wake/ticket",
                    json!({"bot": id, "bot_name": bot_name}),
                )
                .await
                {
                    Ok(res) if res["ticket"].as_str().is_some() => {
                        let ticket = res["ticket"].as_str().unwrap().to_owned();
                        let path = res["path"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("/wake/{ticket}"));
                        let expires_at = res["expires_at"]
                            .as_i64()
                            .unwrap_or_else(|| now_ms() + 1_800_000);
                        let _ = store(&st).bot_wake_ticket(id, &ticket);
                        let url = format!("{}{}", hub_url.trim_end_matches('/'), path);
                        let cli_command = format!(
                            "miaomo-bot wake --url https://example.com/wake --secret <32字节密钥>"
                        );
                        return Ok(json!({
                            "bot_id": id,
                            "ticket": ticket,
                            "url": url,
                            "cli_command": cli_command,
                            "expires_at": expires_at,
                            "ttl_sec": 1800,
                            "channel": "hub",
                            "note": "30 分钟内有效，可在本机或手机/其他设备浏览器打开填写 Webhook，提交后立即失效。"
                        }));
                    }
                    _ => {
                        // Hub 尚未升级至支持 /wake/{ticket} 时，自动降级为本机回环一次性链接，提交后自动同步至 Hub
                        let addr = ensure_local_wake_listener(&st.engine, "127.0.0.1").await?;
                        let ticket = hash(&format!("{:?}", random::<32>()?));
                        let expires_at = store(&st).bot_wake_ticket(id, &ticket).map_err(err)?;
                        let url = format!("http://{addr}/wake/{ticket}");
                        let cli_command = format!(
                            "miaomo-bot wake --url https://example.com/wake --secret <32字节密钥>"
                        );
                        return Ok(json!({
                            "bot_id": id,
                            "ticket": ticket,
                            "url": url,
                            "cli_command": cli_command,
                            "expires_at": expires_at,
                            "ttl_sec": 1800,
                            "channel": "local_fallback",
                            "note": "当前团队 Hub 尚未升级一次性网页链接，已降级为本机一次性链接（仅本机浏览器打开，保存后自动同步至 Hub）。"
                        }));
                    }
                }
            }

            let addr = ensure_local_wake_listener(&st.engine, &endpoint).await?;
            let ticket = hash(&format!("{:?}", random::<32>()?));
            let expires_at = store(&st).bot_wake_ticket(id, &ticket).map_err(err)?;
            let url = format!("http://{addr}/wake/{ticket}");
            let cli_command = format!(
                "miaomo-bot wake --ticket {ticket} --url https://example.com/wake --secret <32字节密钥>"
            );
            let channel = if endpoint == "127.0.0.1" { "local" } else { "lan" };
            Ok(json!({
                "bot_id": id,
                "ticket": ticket,
                "url": url,
                "cli_command": cli_command,
                "expires_at": expires_at,
                "ttl_sec": 1800,
                "channel": channel,
                "note": if channel == "local" {
                    "30 分钟内有效，在本机浏览器打开填写 Webhook 地址与密钥，提交后立即失效。"
                } else {
                    "30 分钟内有效，可在局域网 / Tailscale 浏览器打开填写 Webhook 地址与密钥，提交后立即失效。"
                }
            }))
        }
        "wake_ticket_revoke" => {
            store(&st).bot_wake_ticket_clear(id).map_err(err)?;
            let binding = store(&st)
                .bots()
                .ok()
                .and_then(|bs| bs.into_iter().find(|b| b["id"] == id));
            if let Some(b) = binding
                && b["mode"] == "hub_v2"
                && let Some(space) = b["space"].as_str()
            {
                let _ = bridge_v2(
                    &st.engine,
                    &st.hub,
                    space,
                    "wake/ticket/revoke",
                    json!({"bot": id}),
                )
                .await;
            }
            Ok(json!(true))
        }
        "wake_status" => {
            let b = store(&st)
                .bots()
                .map_err(err)?
                .into_iter()
                .find(|x| x["id"] == id)
                .ok_or("未找到该 Bot 绑定记录")?;
            let is_hub_v2 = b["mode"] == "hub_v2";
            let space = b["space"].as_str().map(str::to_owned);
            let mut hub_summary: Option<Value> = None;
            let mut hub_ticket_exp: Option<i64> = None;
            if is_hub_v2 && let Some(ref sp) = space {
                sync_pending_local_wake_to_hub(&st, id, sp).await;
                if let Some(s) = fetch_hub_wake_summary(&st, id, sp).await {
                    hub_summary = s;
                } else {
                    hub_summary = get_hub_wake_cache(id).flatten();
                }
                if let Ok(ts) = bridge_v2(
                    &st.engine,
                    &st.hub,
                    sp,
                    "wake/ticket/status",
                    json!({"bot": id}),
                )
                .await
                {
                    if ts["active"] == true {
                        hub_ticket_exp = ts["expires_at"].as_i64();
                    } else {
                        // Hub 票据已消费或过期，同步清本地镜像票据避免 UI 残留倒计时
                        let _ = store(&st).bot_wake_ticket_clear(id);
                    }
                }
            }
            let local_configured = gw::wake::is_configured(id);
            let local_summary = gw::wake::summary(id);
            let mut effective_summary = hub_summary.or(local_summary);
            let effective_configured = effective_summary.is_some() || local_configured;
            let hub_history = take_history(&mut effective_summary);
            let (local_ticket_exp, wake_history) = {
                let s = store(&st);
                (
                    s.bot_wake_ticket_status(id).ok().flatten(),
                    s.bot_wake_history(id, 10).unwrap_or_default(),
                )
            };
            let ticket_expires_at = hub_ticket_exp.or(local_ticket_exp);
            Ok(json!({
                "wake_configured": effective_configured,
                "wake_summary": effective_summary.unwrap_or(Value::Null),
                "wake_history": hub_history.unwrap_or_else(|| json!(wake_history)),
                "ticket_active": ticket_expires_at.is_some(),
                "ticket_expires_at": ticket_expires_at,
            }))
        }
        "wake_delete" => {
            gw::delete_secret_compat(&format!("wake-{id}"));
            clear_hub_wake_cache(id);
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
                    "wake/delete",
                    json!({"bot": id, "all": true}),
                )
                .await?;
            }
            Ok(json!(true))
        }
        "wake" => {
            let ticket = hash(&format!("{:?}", random::<32>()?));
            let _ = store(&st).bot_wake_ticket(id, &ticket).map_err(err)?;
            Ok(json!(format!(
                "miaomo-bot wake --ticket {ticket} --url https://example.com/wake --secret <32字节密钥>"
            )))
        }
        "test" => {
            let binding = store(&st)
                .bots()
                .ok()
                .and_then(|bs| bs.into_iter().find(|b| b["id"] == id));
            if let Some(b) = binding
                && b["mode"] == "hub_v2"
                && let Some(space) = b["space"].as_str()
            {
                sync_pending_local_wake_to_hub(&st, id, space).await;
                // 测试当前显示的那条配置；Hub 不可达时直接报错，不用本机旧副本代发
                let role = get_hub_wake_cache(id).flatten().and_then(|c| c["as_role"].as_str().map(str::to_owned)).unwrap_or_default();
                let res = bridge_v2(
                    &st.engine,
                    &st.hub,
                    space,
                    "wake/test",
                    json!({"bot": id, "as_role": role}),
                )
                .await?;
                if res["ok"] == true {
                    return Ok(res["latency_ms"].clone());
                }
                return Err(res["error"]
                    .as_str()
                    .unwrap_or("Hub 测试唤醒失败，请检查唤醒地址与密钥配置")
                    .into());
            }
            if !gw::wake::is_configured(id) {
                return Err("尚未配置唤醒 Webhook，请先点击「唤醒配置」并完成配置".into());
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn binding_status_distinguishes_pending_awaiting_connected_and_broken() {
        let active: HashSet<String> = ["p1".to_string()].into_iter().collect();
        let now = 1_000_000;

        // 1. 刚生成邀请但 Bot 未运行 pair → pending_claim（绝不是已连接）
        let pending_claim = json!({
            "id": "b1", "enabled": 0, "peer": null, "expires": now + 60_000,
            "endpoint": "127.0.0.1", "space": null, "projects": [{"id": "p1", "remote": 0}]
        });
        assert_eq!(evaluate_binding_status(&pending_claim, &active, true, false, None, now).0, "pending_claim");

        // 2. Bot 已运行 pair 等待用户输入 6 位确认码 → pending_confirm
        let pending_confirm = json!({
            "id": "b1", "enabled": 0, "peer": "abc", "expires": now + 60_000,
            "endpoint": "127.0.0.1", "space": null, "projects": [{"id": "p1", "remote": 0}]
        });
        assert_eq!(evaluate_binding_status(&pending_confirm, &active, true, false, None, now).0, "pending_confirm");

        // 3. 已确认但尚未收到 Bot 真实认证请求（seen=null）→ awaiting_handshake（绝不假绿）
        let awaiting = json!({
            "id": "b1", "enabled": 1, "peer": "abc", "seen": null,
            "endpoint": "127.0.0.1", "space": null, "projects": [{"id": "p1", "remote": 0}]
        });
        assert_eq!(evaluate_binding_status(&awaiting, &active, true, false, None, now).0, "awaiting_handshake");

        // 4. 直连本地网关未监听 → broken
        let gw_down = json!({
            "id": "b1", "enabled": 1, "peer": "abc", "seen": now - 1000,
            "endpoint": "127.0.0.1", "space": null, "projects": [{"id": "p1", "remote": 0}]
        });
        assert_eq!(evaluate_binding_status(&gw_down, &active, false, false, None, now).0, "broken");

        // 5. 收到真实认证请求且网关正常 → connected
        assert_eq!(evaluate_binding_status(&gw_down, &active, true, false, None, now).0, "connected");

        // 6. Hub v2 侧健康异常（如 Hub 返回 404 吊销）→ broken
        let hub_bot = json!({
            "id": "b2", "enabled": 1, "peer": "abc", "seen": now - 1000,
            "endpoint": "https://hub.example.com", "space": "sp-1", "mode": "hub_v2",
            "projects": [{"id": "p1", "remote": 1}]
        });
        let bad = HubBotHealth { ok: false, reason: Some("404".into()), checked_at: now };
        assert_eq!(evaluate_binding_status(&hub_bot, &active, true, true, Some(&bad), now).0, "broken");

        // 7. 白名单项目全部删除 → broken
        let empty_proj: HashSet<String> = HashSet::new();
        assert_eq!(evaluate_binding_status(&gw_down, &empty_proj, true, false, None, now).0, "broken");
    }
}
