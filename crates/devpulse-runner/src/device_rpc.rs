//! 我的其他电脑：在已互信的设备上远程查看、安装、升级、启停 Agent。
//! Hub 只转发密文；每台设备默认不接受远程管理，须在本机核对指纹后逐台开启。
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use devpulse_core::bot::Frame;
use devpulse_core::ids::now_ms;
use serde_json::{Value, json};

use crate::bot_gateway::device_identity;
use crate::engine::Engine;

pub const CHANNEL: &str = "device";
pub const OP_REQUEST: &str = "device/rpc";
pub const OP_REPLY: &str = "device/reply";
/// 请求只在短时间内有效；离线设备上线后不会补做旧操作。
pub const MAX_AGE: u64 = 5 * 60_000;
/// 安装与升级耗时较长，答复允许更久。
pub const REPLY_AGE: u64 = 15 * 60_000;

fn local(e: &Engine) -> (String, String) {
    let s = e.store().lock().unwrap_or_else(|p| p.into_inner());
    (s.device_id().to_string(), s.device_slug())
}

/// 给目标设备封装一条请求。
pub fn request(e: &Engine, device: &str, key: &str, body: &Value) -> Result<Frame, String> {
    device_identity(e)?.seal_v2(CHANNEL, device, key, OP_REQUEST, body)
}

/// 解开目标设备的答复，返回 `(请求编号, 结果)`。
pub fn open_reply(e: &Engine, key: &str, f: &Frame) -> Result<(String, Result<Value, String>), String> {
    if f.op != OP_REPLY || f.bot != CHANNEL {
        return Err("无效的设备答复".into());
    }
    let v = device_identity(e)?.open_v2(f, &local(e).0, key, REPLY_AGE)?;
    let request = v["request"].as_str().ok_or("无效的设备答复")?.to_string();
    let result = match v["error"].as_str() {
        Some(err) => Err(err.to_string()),
        None => Ok(v["result"].clone()),
    };
    Ok((request, result))
}

/// 验签、核对信任并去重。返回发起设备编号与请求内容；未被信任的设备一律拒绝。
pub fn accept(e: &Engine, space: &str, f: &Frame) -> Result<(String, Value), String> {
    if f.op != OP_REQUEST || f.bot != CHANNEL {
        return Err("无效的设备请求".into());
    }
    let (me, _) = local(e);
    let peer = {
        let s = e.store().lock().unwrap_or_else(|p| p.into_inner());
        s.trusted_peers("device").map_err(|e| e.to_string())?
    }
    .into_iter()
    .find(|p| p["space"] == space && p["sign_key"] == f.sender.as_str())
    .and_then(|p| p["id"].as_str().map(str::to_owned))
    .ok_or("这台设备未允许对方远程管理")?;
    let body = device_identity(e)?.open_v2(f, &me, &f.sender, MAX_AGE)?;
    static SEEN: LazyLock<Mutex<HashMap<String, i64>>> = LazyLock::new(Default::default);
    let mut seen = SEEN.lock().unwrap_or_else(|p| p.into_inner());
    seen.retain(|_, until| *until > now_ms());
    if seen.len() >= 4096 || seen.insert(format!("{}:{}", f.sender, f.id), now_ms() + 2 * MAX_AGE as i64).is_some() {
        return Err("重复的设备请求".into());
    }
    drop(seen);
    let _ = e.store().lock().unwrap_or_else(|p| p.into_inner()).peer_seen("device", space, &peer);
    Ok((peer, body))
}

pub fn reply(e: &Engine, f: &Frame, controller: &str, result: Result<Value, String>) -> Result<Frame, String> {
    let body = match result {
        Ok(v) => json!({"request": f.id, "result": v}),
        Err(m) => json!({"request": f.id, "error": m}),
    };
    device_identity(e)?.seal_v2(CHANNEL, controller, &f.sender, OP_REPLY, &body)
}

/// 执行 Agent 管理操作。只有内置 Agent 可安装；不接受命令、路径、参数或代理设置，也不能派活。
pub async fn execute(e: &Arc<Engine>, v: &Value) -> Result<Value, String> {
    let agent = || v["agent"].as_str().filter(|s| !s.is_empty() && s.len() <= 100).ok_or_else(|| "缺少 Agent".to_string());
    match v["action"].as_str().unwrap_or_default() {
        "status" => {
            let queued = e.queued_agent_upgrades();
            let agents: Vec<Value> = e
                .agents_scan_cached(v["refresh"] == true)
                .await
                .into_iter()
                .filter(|a| a.found || a.enabled || a.builtin)
                .map(|a| {
                    json!({
                        "id": a.id, "name": a.name, "found": a.found, "enabled": a.enabled, "version": a.version, "builtin": a.builtin,
                        "installable": !a.found && crate::agents::version::install_command(&a.id).is_some(),
                        "queued": queued.contains(&a.id),
                    })
                })
                .collect();
            let projects: Vec<Value> = {
                let s = e.store().lock().unwrap_or_else(|p| p.into_inner());
                s.list_projects().map_err(|e| e.to_string())?
            }
            .into_iter()
            .filter(|p| p.local_path.is_some())
            .map(|p| json!({"id": p.project.id, "name": p.project.name}))
            .collect();
            let (id, name) = local(e);
            Ok(json!({"device": id, "name": name, "os": std::env::consts::OS, "app": env!("CARGO_PKG_VERSION"), "agents": agents, "projects": projects}))
        }
        "agent/probe" => {
            let p = e.agent_probe(agent()?).await.map_err(|e| e.to_string())?;
            Ok(json!({"ok": p.ok, "state": p.state, "version": p.version, "error": p.error}))
        }
        "agent/versions" => {
            let list = e.agents_check_versions(None).await.map_err(|e| e.to_string())?;
            Ok(json!(list
                .into_iter()
                .filter(|a| a.found)
                .map(|a| json!({"id": a.id, "current": a.current_version, "latest": a.latest_version, "has_update": a.has_update, "can_upgrade": a.can_upgrade}))
                .collect::<Vec<_>>()))
        }
        "agent/install" => {
            let r = e.agent_install(agent()?).await.map_err(|e| e.to_string())?;
            Ok(json!({"ok": r.ok, "version": r.after_version, "error": r.error}))
        }
        "agent/upgrade" => Ok(json!({"queued": e.agent_upgrade_when_idle(agent()?).await.map_err(|e| e.to_string())?})),
        "agent/toggle" => {
            let on = v["enabled"].as_bool().ok_or("缺少开关状态")?;
            e.agents_toggle(agent()?, on).map_err(|e| e.to_string())?;
            Ok(json!({"enabled": on}))
        }
        _ => Err("不支持的远程操作".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_core::Store;

    struct NullSink;
    impl crate::engine::EventSink for NullSink {
        fn emit(&self, _: crate::engine::EngineEvent) {}
    }

    fn machine(dir: &std::path::Path) -> Arc<Engine> {
        Engine::new(Arc::new(Mutex::new(Store::open_in_memory().unwrap())), dir.to_path_buf(), Arc::new(NullSink))
    }

    #[tokio::test]
    async fn only_trusted_devices_can_manage_and_requests_never_replay() {
        let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (a, b) = (machine(da.path()), machine(db.path()));
        let (aid, bid) = (local(&a).0, local(&b).0);
        let (ak, bk) = (device_identity(&a).unwrap().public(), device_identity(&b).unwrap().public());
        let ask = |v: Value| request(&a, &bid, &bk, &v).unwrap();

        let f = ask(json!({"action": "status"}));
        assert!(accept(&b, "s", &f).unwrap_err().contains("未允许"));
        b.store().lock().unwrap().peer_trust("device", "s", &aid, "A", &ak, "").unwrap();
        assert!(accept(&b, "other-hub", &f).is_err());
        let (from, body) = accept(&b, "s", &f).unwrap();
        assert_eq!(from, aid);
        assert!(accept(&b, "s", &f).unwrap_err().contains("重复"));
        // 反向不会因此获得权限，第三方也不能冒用
        assert!(accept(&a, "s", &request(&b, &aid, &ak, &json!({})).unwrap()).is_err());

        let out = execute(&b, &body).await;
        assert!(out.as_ref().unwrap()["agents"].is_array());
        let r = reply(&b, &f, &from, out).unwrap();
        let (id, v) = open_reply(&a, &bk, &r).unwrap();
        let v = v.unwrap();
        assert!(id == f.id && v["device"] == bid.as_str() && v.to_string().find("/Users/").is_none());
        assert!(open_reply(&a, &ak, &r).is_err());

        for bad in [json!({"action": "shell", "command": "id"}), json!({"action": "agent/install", "agent": "custom; id"}), json!({"action": "agent/toggle", "agent": "codex"})] {
            assert!(execute(&b, &bad).await.is_err());
        }
        b.store().lock().unwrap().peer_untrust("device", "s", &aid).unwrap();
        assert!(accept(&b, "s", &ask(json!({"action": "status"}))).is_err());
    }
}
