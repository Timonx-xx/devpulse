//! 我的其他电脑、手机签批与远程 MCP 的桌面端。Hub 只中转密文，信任关系全部保存在本机。
use super::{AppState, err, private_bots, store};
use devpulse_core::{
    bot::{Frame, fingerprint, hash, random},
    ids::now_ms,
    phone,
};
use devpulse_runner::{Engine, EngineEvent, bot_gateway as gw, device_rpc};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};
use tauri::{AppHandle, Manager, State};
use tokio::sync::{Notify, oneshot};

static WAKE: Notify = Notify::const_new();
static ACTIVE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
static PENDING: LazyLock<Mutex<HashMap<String, Waiting>>> = LazyLock::new(Default::default);
static PAIR: Mutex<Option<Pairing>> = Mutex::new(None);

const PHONE_SECRET: &str = "phone-seal";
const PAIR_TTL: i64 = 10 * 60_000;
const DECISION_SKEW: u64 = 3 * 60_000;
const DETAIL_LIMIT: usize = 4000;

struct Waiting {
    space: String,
    key: String,
    tx: oneshot::Sender<Result<Value, String>>,
}

struct Pairing {
    id: String,
    secret: String,
    space: String,
    expires: i64,
    result: Option<Result<String, String>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn peers(e: &Engine, kind: &str, space: &str) -> Vec<Value> {
    let s = e.store().lock().unwrap_or_else(|p| p.into_inner());
    s.trusted_peers(kind).unwrap_or_default().into_iter().filter(|p| p["space"] == space).collect()
}

fn device_id(e: &Engine) -> String {
    e.store().lock().unwrap_or_else(|p| p.into_inner()).device_id().to_string()
}

fn phone_secret() -> Result<String, String> {
    if let Ok(raw) = gw::read_secret(PHONE_SECRET)
        && phone::public_of(&raw).is_ok()
    {
        return Ok(raw);
    }
    let fresh = phone::generate_secret()?.to_string();
    gw::save_secret(PHONE_SECRET, &fresh)?;
    Ok(fresh)
}

async fn bridge(app: &AppHandle, space: &str, action: &str, body: Value) -> Result<Value, String> {
    let st = app.state::<AppState>();
    private_bots::bridge_v2(&st.engine, &st.hub, space, action, body).await.map_err(|e| {
        if e.contains("404") || e.contains("Not Found") { "团队 Hub 版本较旧，请先升级 Hub".into() } else { e }
    })
}

// ------------------------------------------------------------ 中转循环

/// 该空间是否需要长连：允许了其他电脑、配对了手机、正在配对，或正等待答复。
fn needed(e: &Engine, space: &str) -> bool {
    !peers(e, "device", space).is_empty()
        || !peers(e, "phone", space).is_empty()
        || lock(&PAIR).as_ref().is_some_and(|p| p.space == space && p.result.is_none() && p.expires > now_ms())
        || lock(&PENDING).values().any(|w| w.space == space)
}

pub fn spawn(app: AppHandle) {
    let watcher = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let (engine, spaces) = {
                let st = watcher.state::<AppState>();
                let spaces: Vec<String> = store(&st)
                    .list_spaces()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|s| s.kind == devpulse_core::model::SpaceKind::Team)
                    .map(|s| s.id)
                    .collect();
                (st.engine.clone(), spaces)
            };
            for space in spaces {
                if needed(&engine, &space) && lock(&ACTIVE).insert(space.clone()) {
                    let app = watcher.clone();
                    tauri::async_runtime::spawn(async move {
                        relay_loop(&app, &space).await;
                        lock(&ACTIVE).remove(&space);
                    });
                }
            }
            tokio::select! {
                _ = WAKE.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
            }
        }
    });
    let catalogs = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut seen: HashMap<String, (String, i64)> = HashMap::new();
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            sync_catalogs(&catalogs, &mut seen).await;
        }
    });
    tauri::async_runtime::spawn(async move {
        let mut sent: HashMap<String, (String, i64)> = HashMap::new();
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            publish(&app, &mut sent).await;
        }
    });
}

/// 授权了「所有项目」的 Bot：本机项目增删改名后刷新它看到的目录；失败一分钟后重试。
async fn sync_catalogs(app: &AppHandle, seen: &mut HashMap<String, (String, i64)>) {
    let st = app.state::<AppState>();
    let (bots, projects) = {
        let s = store(&st);
        let bots: Vec<Value> = s
            .bots()
            .unwrap_or_default()
            .into_iter()
            .filter(|b| b["enabled"] == 1 && b["all_projects"] == 1 && b["mode"] == "hub_v2" && b["grant_expired"] != true)
            .collect();
        if bots.is_empty() {
            return;
        }
        let Ok(list) = s.list_projects() else { return };
        let list: Vec<_> = list.into_iter().map(|p| (p.project.id, p.project.name, p.local_path.is_some())).collect();
        (bots, hash(&json!(list).to_string()))
    };
    for b in bots {
        let id = b["id"].as_str().unwrap_or_default().to_string();
        if seen.get(&id).is_some_and(|(done, retry)| *done == projects || *retry > now_ms()) {
            continue;
        }
        let ok = private_bots::push_catalog(&st.engine, &st.hub, &b).await.is_ok();
        seen.insert(id, if ok { (projects.clone(), 0) } else { (String::new(), now_ms() + 60_000) });
    }
}

async fn relay_loop(app: &AppHandle, space: &str) {
    let engine = app.state::<AppState>().engine.clone();
    let me = device_id(&engine);
    let mut fails = 0u32;
    while needed(&engine, space) {
        match bridge(app, space, "relay/pull", json!({"device_id": me, "wait_ms": 15_000})).await {
            Ok(v) => {
                fails = 0;
                for item in v["items"].as_array().cloned().unwrap_or_default() {
                    let (app, space) = (app.clone(), space.to_string());
                    // 安装可能耗时数分钟，不阻塞后续请求
                    tauri::async_runtime::spawn(async move { handle(&app, &space, &item).await });
                }
            }
            Err(_) => {
                fails = (fails + 1).min(6);
                tokio::time::sleep(Duration::from_secs(5 * u64::from(fails))).await;
            }
        }
    }
}

async fn handle(app: &AppHandle, space: &str, item: &Value) {
    let engine = app.state::<AppState>().engine.clone();
    match item["kind"].as_str() {
        Some("rpc") => {
            let Ok(frame) = serde_json::from_value::<Frame>(item["frame"].clone()) else { return };
            if frame.op == device_rpc::OP_REPLY {
                let key = lock(&PENDING).values().find(|w| w.space == space && w.key == frame.sender).map(|w| w.key.clone());
                if let Some(key) = key
                    && let Ok((request, result)) = device_rpc::open_reply(&engine, &key, &frame)
                    && let Some(w) = lock(&PENDING).remove(&request)
                {
                    let _ = w.tx.send(result);
                }
                return;
            }
            let Ok((from, body)) = device_rpc::accept(&engine, space, &frame) else { return };
            let result = if body["action"] == "bot/grant" {
                grant_from_peer(app, space, &body).await
            } else {
                device_rpc::execute(&engine, &body).await
            };
            if let Ok(reply) = device_rpc::reply(&engine, &frame, &from, result) {
                let _ = bridge(app, space, "rpc/send", json!({"device_id": from, "frame": reply})).await;
            }
        }
        Some("claim") => {
            let outcome = accept_phone(&engine, space, item);
            if let Some(p) = lock(&PAIR).as_mut().filter(|p| p.space == space && item["pair"] == p.id.as_str()) {
                p.result = Some(outcome);
            }
            WAKE.notify_waiters();
        }
        Some("decision") => {
            let (title, body, level) = match decide(&engine, space, item).await {
                Ok(name) => (if item["decision"] == "accept" { "手机已允许" } else { "手机已拒绝" }, name, "success"),
                Err(e) => ("手机签批未生效", e, "warn"),
            };
            engine.emit_public(EngineEvent::notify("", title, body, level));
        }
        _ => {}
    }
}

/// 另一台已互信电脑一次性授权 Bot：范围与有效期由主人在发起端选定，仍走本机同一套授权流程。
async fn grant_from_peer(app: &AppHandle, space: &str, v: &Value) -> Result<Value, String> {
    let data = json!({
        "id": v["bot"], "space": space, "bot_pub_key": v["bot_pub_key"], "bot_name": v["bot_name"],
        "projects": v["projects"], "all_projects": v["all_projects"] == true, "remote": v["remote"] == true,
        "allowed_agents": v["allowed_agents"], "max_runtime_mode": v["max_runtime_mode"],
        "ttl_days": v["ttl_days"], "hosted": v["hosted"] == true,
    });
    private_bots::private_bot(app.state::<AppState>(), "authorize_local".into(), data).await
}

// ------------------------------------------------------------ 手机

fn accept_phone(e: &Engine, space: &str, item: &Value) -> Result<String, String> {
    let secret = lock(&PAIR)
        .as_ref()
        .filter(|p| p.space == space && item["pair"] == p.id.as_str() && p.expires > now_ms() && p.result.is_none())
        .map(|p| p.secret.clone())
        .ok_or("二维码已过期，请重新生成")?;
    let get = |k: &str| item[k].as_str().unwrap_or_default();
    let (sign_key, seal_key, name) = (get("sign_key"), get("seal_key"), get("name"));
    let want = phone::pair_mac(&secret, sign_key, seal_key, name);
    // 比较摘要，避免逐字节比较泄露信息
    if hash(&want) != hash(get("mac")) || !phone::valid_key(sign_key) || !phone::valid_key(seal_key) {
        return Err("手机身份校验失败，请重新扫码".into());
    }
    let name: String = name.chars().filter(|c| !c.is_control()).take(40).collect();
    let s = e.store().lock().unwrap_or_else(|p| p.into_inner());
    s.peer_trust("phone", space, &phone::phone_id(sign_key), &name, sign_key, seal_key).map_err(err)?;
    Ok(name)
}

/// 当前待签批项。
fn approvals(e: &Engine) -> Vec<Value> {
    e.pending_approvals_all().iter().map(approval_item).collect()
}

/// 摘要覆盖手机上显示的全部内容以及原文，显示与批准的必须是同一件事。
fn approval_item(a: &Value) -> Value {
    let full = a["command"].as_str().filter(|s| !s.is_empty()).or_else(|| a["grant_root"].as_str()).unwrap_or_default();
    let detail: String = full.chars().take(DETAIL_LIMIT).collect();
    let mut item = json!({
        "id": a["approval_id"], "title": a["task_title"], "kind": "任务审批", "detail": detail, "reason": a["reason"],
    });
    if full.is_empty() {
        item["reason"] = json!(format!("{}（没有更多说明，拿不准请在电脑上查看）", a["method"].as_str().unwrap_or("请求权限")));
    }
    if full.chars().count() > DETAIL_LIMIT {
        item["deny_only"] = json!(true);
        item["reason"] = json!("内容过长，只能在电脑上批准");
    }
    item["digest"] = json!(hash(&format!("{item}\n{full}")));
    item
}

/// 校验签名、时间、内容摘要与是否仍待处理；全部通过才生效。
fn check_decision(e: &Engine, space: &str, v: &Value) -> Result<(String, String, String), String> {
    let get = |k: &str| v[k].as_str().unwrap_or_default();
    let (id, item, digest, decision) = (get("phone"), get("item"), get("digest"), get("decision"));
    let peer = peers(e, "phone", space).into_iter().find(|p| p["id"] == id).ok_or("这部手机已被移除")?;
    let sent = v["sent"].as_i64().unwrap_or(0);
    if sent.abs_diff(now_ms()) > DECISION_SKEW {
        return Err("签批已过期，请在手机上重新操作".into());
    }
    let msg = phone::decision_message(&device_id(e), item, digest, decision, sent);
    phone::verify(peer["sign_key"].as_str().unwrap_or_default(), &msg, get("sig")).map_err(|_| "手机签名无效")?;
    let current = approvals(e).into_iter().find(|a| a["id"] == item).ok_or("这条请求已经处理过了")?;
    if current["digest"] != digest || (current["deny_only"] == true && decision == "accept") || !matches!(decision, "accept" | "decline") {
        return Err("请求内容已变化，请重新查看".into());
    }
    Ok((id.into(), item.into(), format!("{} · {}", peer["name"].as_str().unwrap_or("手机"), current["title"].as_str().unwrap_or_default())))
}

async fn decide(e: &Arc<Engine>, space: &str, v: &Value) -> Result<String, String> {
    let (id, item, label) = check_decision(e, space, v)?;
    let _ = e.store().lock().unwrap_or_else(|p| p.into_inner()).peer_seen("phone", space, &id);
    e.respond_approval(&item, v["decision"].as_str().unwrap_or("decline")).await.map_err(err)?;
    Ok(label)
}

/// 待签批项变化时立即发布，否则每分钟续期一次；电脑离线 5 分钟后手机端自动失效。
async fn publish(app: &AppHandle, sent: &mut HashMap<String, (String, i64)>) {
    let engine = app.state::<AppState>().engine.clone();
    let phones = engine.store().lock().unwrap_or_else(|p| p.into_inner()).trusted_peers("phone").unwrap_or_default();
    if phones.is_empty() {
        return;
    }
    let Ok(secret) = phone_secret() else { return };
    let (me, body) = (device_id(&engine), json!({"items": approvals(&engine)}).to_string());
    for p in phones {
        let get = |k: &str| p[k].as_str().unwrap_or_default();
        let (space, id) = (get("space"), get("id"));
        let fresh = sent.get(id).is_some_and(|(b, at)| *b == body && now_ms() - at < 60_000);
        if fresh {
            continue;
        }
        let Ok(sealed) = phone::seal(&secret, get("seal_key"), &format!("{me}/{id}"), &body) else { continue };
        let ok = bridge(app, space, "phone/publish", json!({"device_id": me, "sign_key": get("sign_key"), "sealed": sealed})).await.is_ok();
        // 失败时 10 秒后再试
        sent.insert(id.into(), (body.clone(), if ok { now_ms() } else { now_ms() - 50_000 }));
    }
}

// ------------------------------------------------------------ 界面命令

async fn call_device(app: &AppHandle, space: &str, device: &str, body: &Value) -> Result<Value, String> {
    let engine = app.state::<AppState>().engine.clone();
    let list = bridge(app, space, "device/list", json!({})).await?;
    let d = list["devices"].as_array().into_iter().flatten().find(|d| d["id"] == device).cloned().ok_or("未找到这台电脑")?;
    if d["online"] != true {
        return Err("这台电脑当前离线，请先打开喵陌".into());
    }
    let key = d["key"].as_str().unwrap_or_default().to_string();
    // 首次使用时记住对方公钥；之后若变化，说明重装过或被替换，需主人确认
    let pin = format!("device_pin:{space}:{device}");
    {
        let mut s = engine.store().lock().unwrap_or_else(|p| p.into_inner());
        match s.meta_get(&pin).map_err(err)? {
            Some(old) if old != key => return Err("这台电脑的身份已变化。确认是本人重装后，请点「重新信任」".into()),
            Some(_) => {}
            None => s.meta_set(&pin, Some(&key)).map_err(err)?,
        }
    }
    let frame = device_rpc::request(&engine, device, &key, body)?;
    let (tx, rx) = oneshot::channel();
    lock(&PENDING).insert(frame.id.clone(), Waiting { space: space.into(), key, tx });
    WAKE.notify_waiters();
    let id = frame.id.clone();
    let wait = if body["action"] == "agent/install" { 400 } else { 60 };
    let out = match bridge(app, space, "rpc/send", json!({"device_id": device, "frame": frame})).await {
        Ok(_) => match tokio::time::timeout(Duration::from_secs(wait), rx).await {
            Ok(Ok(r)) => r,
            _ => Err("对方没有回应。请在那台电脑的「设置 → Bot → 我的其他电脑」允许本机管理".into()),
        },
        Err(e) => Err(e),
    };
    lock(&PENDING).remove(&id);
    out
}

#[tauri::command]
pub async fn remote_access(app: AppHandle, st: State<'_, AppState>, action: String, data: Value) -> Result<Value, String> {
    let space = data["space"].as_str().unwrap_or_default();
    let id = data["id"].as_str().unwrap_or_default();
    let me = device_id(&st.engine);
    match action.as_str() {
        "devices" => {
            let v = bridge(&app, space, "device/list", json!({})).await?;
            let trusted = peers(&st.engine, "device", space);
            let list: Vec<Value> = v["devices"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|d| {
                    let key = d["key"].as_str().unwrap_or_default();
                    let t = trusted.iter().find(|t| t["id"] == d["id"]);
                    let pinned = store(&st).meta_get(&format!("device_pin:{space}:{}", d["id"].as_str().unwrap_or_default())).ok().flatten();
                    json!({
                        "id": d["id"], "name": d["name"], "os": d["os"], "online": d["online"], "last_seen_at": d["last_seen_at"],
                        "self": d["id"] == me.as_str(), "fingerprint": fingerprint(key),
                        "allowed": t.is_some_and(|t| t["sign_key"] == key), "last_used_at": t.map(|t| t["last_seen"].clone()),
                        "changed": t.is_some_and(|t| t["sign_key"] != key) || pinned.is_some_and(|p| p != key),
                    })
                })
                .collect();
            Ok(json!(list))
        }
        "allow" => {
            if data["on"] != true {
                store(&st).peer_untrust("device", space, id).map_err(err)?;
                return Ok(json!(true));
            }
            let v = bridge(&app, space, "device/list", json!({})).await?;
            let d = v["devices"].as_array().into_iter().flatten().find(|d| d["id"] == id && id != me).ok_or("未找到这台电脑")?;
            let key = d["key"].as_str().unwrap_or_default();
            // 以主人核对过的指纹为准，防止确认期间被替换
            if data["fingerprint"] != fingerprint(key).as_str() {
                return Err("这台电脑的身份已变化，请重新核对指纹".into());
            }
            store(&st).peer_trust("device", space, id, d["name"].as_str().unwrap_or("电脑"), key, "").map_err(err)?;
            WAKE.notify_waiters();
            Ok(json!(true))
        }
        "repin" => {
            store(&st).meta_set(&format!("device_pin:{space}:{id}"), None).map_err(err)?;
            store(&st).peer_untrust("device", space, id).map_err(err)?;
            Ok(json!(true))
        }
        "call" => call_device(&app, space, id, &data["body"]).await,
        "phone_pair" => {
            let (url, _) = st.hub.token_for(&store(&st), space)?.ok_or("请先登录 Hub")?;
            if !url.starts_with("https://") {
                return Err("手机签批需要使用 HTTPS 的团队 Hub".into());
            }
            let key = phone::public_of(&phone_secret()?)?;
            let (pair, secret) = (hex(&random::<16>()?), hex(&random::<24>()?));
            bridge(&app, space, "phone/offer", json!({"pair": pair, "device_id": me})).await?;
            let name = store(&st).device_slug();
            // 密钥放在 # 之后：浏览器不会把它发给服务器
            let link = format!("{}/phone#p={pair}&s={secret}&k={key}&d={me}&n={name}", url.trim_end_matches('/'));
            let expires = now_ms() + PAIR_TTL;
            let qr = devpulse_feishu::register::render_qr_svg(&link)?;
            *lock(&PAIR) = Some(Pairing { id: pair.clone(), secret, space: space.into(), expires, result: None });
            WAKE.notify_waiters();
            Ok(json!({"pair": pair, "qr_svg": qr, "expires_at": expires}))
        }
        "phone_pair_status" => {
            let g = lock(&PAIR);
            let p = g.as_ref().filter(|p| data["pair"] == p.id.as_str()).ok_or("二维码已失效")?;
            Ok(match &p.result {
                Some(Ok(name)) => json!({"state": "done", "name": name}),
                Some(Err(e)) => json!({"state": "failed", "error": e}),
                None if p.expires <= now_ms() => json!({"state": "expired"}),
                None => json!({"state": "waiting"}),
            })
        }
        "phone_pair_cancel" => {
            *lock(&PAIR) = None;
            Ok(json!(true))
        }
        "phones" => Ok(json!(
            peers(&st.engine, "phone", space)
                .into_iter()
                .map(|p| json!({"id": p["id"], "name": p["name"], "created_at": p["created_at"], "last_used_at": p["last_seen"]}))
                .collect::<Vec<_>>()
        )),
        "phone_remove" => {
            store(&st).peer_untrust("phone", space, id).map_err(err)?;
            let _ = bridge(&app, space, "phone/revoke", json!({"phone": id})).await;
            Ok(json!(true))
        }
        "mcp_list" => {
            let mut v = bridge(&app, space, "mcp/list", json!({})).await?;
            let url = st.hub.token_for(&store(&st), space)?.map(|(u, _)| format!("{}/mcp", u.trim_end_matches('/')));
            v["url"] = json!(url);
            Ok(v)
        }
        "mcp_create" => {
            let key = gw::device_identity(&st.engine)?.public();
            bridge(&app, space, "mcp/create", json!({"name": data["name"], "device_id": me, "device_pub_key": key})).await
        }
        "mcp_code" => bridge(&app, space, "mcp/code", json!({"bot": id})).await,
        "mcp_enable" => bridge(&app, space, "mcp/enable", json!({"bot": id, "enabled": data["enabled"] == true})).await,
        _ => Err("未知操作".into()),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// 授权到期：结束进行中的回合与反向任务并提醒；到期前一天提醒一次。
pub async fn settle_grants(e: &Arc<Engine>) {
    static WARNED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
    let (due, bots) = {
        let mut s = e.store().lock().unwrap_or_else(|p| p.into_inner());
        (s.bot_settle_expired().unwrap_or_default(), s.bots().unwrap_or_default())
    };
    for (_, name, targets) in due {
        for turn in targets.stopped_turns {
            e.emit_bot_turn(&turn);
        }
        for task in targets.active_remote_tasks {
            let _ = e.interrupt(&task).await;
        }
        e.emit_public(EngineEvent::notify("", format!("{name} 的授权已到期"), "已停止它的访问。需要继续使用时，请到「设置 → Bot」续期", "warn"));
    }
    let now = now_ms();
    for b in bots.iter().filter(|b| b["enabled"] == 1) {
        let Some(at) = b["grant_expires"].as_i64().filter(|at| *at > now && at - now < 86_400_000) else { continue };
        if lock(&WARNED).insert(format!("{}:{at}", b["id"])) {
            let hours = ((at - now) / 3_600_000).max(1);
            let name = b["profile"]["name"].as_str().unwrap_or("Bot");
            e.emit_public(EngineEvent::notify("", format!("{name} 的授权即将到期"), format!("还剩约 {hours} 小时，可在「设置 → Bot」续期"), "warn"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_core::Store;

    struct NullSink;
    impl devpulse_runner::EventSink for NullSink {
        fn emit(&self, _: EngineEvent) {}
    }

    #[test]
    fn phone_pairs_only_with_qr_secret_and_forged_or_stale_decisions_fail() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let e = Engine::new(store, dir.path().to_path_buf(), Arc::new(NullSink));
        let (sk, xk) = (phone::public_of(&phone::generate_secret().unwrap()).unwrap(), phone::public_of(&phone::generate_secret().unwrap()).unwrap());
        *lock(&PAIR) = Some(Pairing { id: "p1".into(), secret: "qr".into(), space: "s".into(), expires: now_ms() + 1000, result: None });
        let claim = |secret: &str, space: &str| {
            let item = json!({"pair": "p1", "sign_key": sk, "seal_key": xk, "name": "iPhone", "mac": phone::pair_mac(secret, &sk, &xk, "iPhone")});
            accept_phone(&e, space, &item)
        };
        assert!(claim("wrong", "s").is_err() && claim("qr", "other").is_err());
        assert!(peers(&e, "phone", "s").is_empty());
        assert_eq!(claim("qr", "s").unwrap(), "iPhone");
        *lock(&PAIR) = None;
        assert!(claim("qr", "s").is_err());

        let id = phone::phone_id(&sk);
        let v = |phone: &str, sent: i64| json!({"phone": phone, "item": "i", "digest": "d", "decision": "accept", "sent": sent, "sig": "00".repeat(64)});
        assert!(check_decision(&e, "s", &v("unknown", now_ms())).unwrap_err().contains("移除"));
        assert!(check_decision(&e, "s", &v(&id, now_ms() - 600_000)).unwrap_err().contains("过期"));
        assert!(check_decision(&e, "s", &v(&id, now_ms())).unwrap_err().contains("签名"));
    }

    #[test]
    fn approval_digest_binds_full_content_and_long_commands_are_deny_only() {
        let a = |command: &str| approval_item(&json!({"approval_id": "1", "task_title": "t", "command": command, "reason": "", "method": "m"}));
        assert_ne!(a("rm a")["digest"], a("rm b")["digest"]);
        assert_eq!(a("rm a")["digest"], a("rm a")["digest"]);
        let (x, y) = ("x".repeat(DETAIL_LIMIT) + "a", "x".repeat(DETAIL_LIMIT) + "b");
        assert!(a(&x)["deny_only"] == true && a(&x)["detail"] == a(&y)["detail"] && a(&x)["digest"] != a(&y)["digest"]);
        assert!(a("ls")["deny_only"].is_null() && a("")["reason"].as_str().unwrap().contains("电脑上查看"));
    }
}
