//! 恢复文件和完整快照只经原生层处理，回执不带本地路径。
use super::{AppState, Arc, Engine, State, Value, hub::HubClient, json};
use devpulse_core::{
    crypto::sha256_hex,
    replica::{
        RecoveryRootKeys, TeamEpochCertificate,
        backup::{authority_key, check_copy, load_kit, restore_plan, save_kit},
    },
};
use tauri_plugin_dialog::DialogExt;

struct Session<'a> {
    hub: &'a HubClient,
    url: String,
    token: String,
    team: String,
    installation: String,
}
impl Session<'_> {
    async fn status(&self) -> Result<Value, String> {
        let v = self
            .hub
            .request(&self.url, &self.token, "GET", "/api/replica/status", None)
            .await?;
        if v["team_id"] != self.team {
            return Err("团队标识已变化，请重新连接".into());
        }
        Ok(v)
    }
    async fn post(&self, path: &str, body: Value) -> Result<(), String> {
        self.hub
            .request(&self.url, &self.token, "POST", path, Some(body))
            .await
            .map(|_| ())
    }
}

async fn run(
    engine: &Engine,
    hub: &HubClient,
    sid: &str,
    action: &str,
    dialog: Option<(tauri::AppHandle, String)>,
) -> Result<(), String> {
    let s = {
        let store = engine.store().lock().unwrap_or_else(|e| e.into_inner());
        let (url, token) = hub.token_for(&store, sid)?.ok_or("团队未连接")?;
        let team = store
            .get_space(sid)
            .map_err(|_| "团队不存在")?
            .team_id
            .ok_or("请重新连接团队")?;
        let installation = sha256_hex(format!("backup/{team}/{}", store.device_id()).as_bytes());
        Session {
            hub,
            url,
            token,
            team,
            installation,
        }
    };
    let mut status = s.status().await?;
    let mut root: Option<RecoveryRootKeys> = None;
    if action != "sync" && status["admin"] != true {
        return Err("仅管理员可操作".into());
    }
    match action {
        "initialize" | "drill" | "reseal" => {
            let init = action == "initialize";
            if (init && status["can_initialize"] != true)
                || (!init && (status["current"] != true || status["managed"] != true))
            {
                return Err("当前状态不允许此操作，请刷新".into());
            }
            let (app, password) = dialog.ok_or("需要恢复文件")?;
            let team = s.team.clone();
            let keys = tokio::task::spawn_blocking(move || -> Result<_, String> {
                let file = app
                    .dialog()
                    .file()
                    .add_filter("DevPulse 恢复文件", &["dp-recovery"]);
                let path = if init {
                    file.set_file_name("team.dp-recovery").blocking_save_file()
                } else {
                    file.blocking_pick_file()
                }
                .ok_or("已取消")?
                .into_path()
                .map_err(|_| "请使用本地文件")?;
                if path.extension().and_then(|x| x.to_str()) != Some("dp-recovery") {
                    return Err("请选择 .dp-recovery 文件".into());
                }
                if init {
                    save_kit(&path, &team, &password)
                        .map_err(|_| "无法保存或校验恢复文件，请选择未占用的新文件名".into())
                } else {
                    load_kit(&path, &team, &password)
                        .map_err(|_| "恢复文件、团队或口令不匹配".into())
                }
            })
            .await
            .map_err(|_| "恢复文件处理失败")??;
            if init {
                s.post(
                    "/api/replica/initialize",
                    json!({"team_id":s.team,"wrap":keys.recovery_wrap_pubkey_b64()}),
                )
                .await
                .map_err(|_| "初始化结果未确认，请保留文件，刷新状态并演练核实")?;
                status = s.status().await?;
            }
            if action == "reseal" {
                // 先把最新快照取到本机，再从中取出封存授权
                Box::pin(run(engine, hub, sid, "sync", None)).await?;
                let (dir, team) = (engine.data_dir(), s.team.clone());
                let (key, keys) = tokio::task::spawn_blocking(move || (authority_key(&dir, &team, &keys).map(|k| k.to_string()).map_err(|_| "恢复文件、团队或口令不匹配"), keys))
                    .await
                    .map_err(|_| "恢复文件处理失败")?;
                s.post("/api/replica/reseal", json!({"authority_sk_b64": key?})).await?;
                status = s.status().await?;
                root = Some(keys);
            } else {
                root = Some(keys);
            }
        }
        "refresh" => {
            s.post("/api/replica/refresh", json!({})).await?;
            status = s.status().await?;
        }
        "sync" => {}
        _ => return Err("未知操作".into()),
    }
    if status["current"] != true {
        return Err("暂无可同步的有效快照".into());
    }
    let id = status["snapshot"].as_i64().ok_or("无快照")?;
    let at = status["created_at"].as_i64().ok_or("无快照时间")?;
    let dir = engine.data_dir();
    let team = s.team.clone();
    let (valid, root) = tokio::task::spawn_blocking(move || {
        let valid = check_copy(&dir, &team, id, at, None, root.as_ref()).is_ok();
        (valid, root)
    })
    .await
    .map_err(|_| "本机校验失败")?;
    if !valid {
        let mut v = s
            .hub
            .request(&s.url, &s.token, "GET", "/api/replica/snapshot", None)
            .await
            .map_err(|_| "快照下载失败，请稍后重试")?;
        if v["snapshot"] != id {
            return Err("快照已变化，请重试".into());
        }
        let team = s.team.clone();
        let dir = engine.data_dir();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let pk = v["hub_signing_pubkey_b64"]
                .take()
                .as_str()
                .ok_or("缺少签名信息")?
                .to_owned();
            let cert: Option<TeamEpochCertificate> = serde_json::from_value(v["epoch_cert"].take()).unwrap_or(None);
            let b = serde_json::from_value(v["bundle"].take()).map_err(|_| "快照格式无效")?;
            check_copy(&dir, &team, id, at, Some((&b, &pk, cert.as_ref())), root.as_ref())
                .map_err(|_| "本机落盘或验签失败，请核对磁盘、团队和恢复文件".into())
        })
        .await
        .map_err(|_| "本机校验失败")??;
    }
    if action == "drill" {
        return Ok(());
    }
    s.post(
        "/api/replica/ack",
        json!({"snapshot":id,"installation":s.installation}),
    )
    .await
    .map_err(|_| "副本已校验，回执未确认，请刷新重试".into())
}

#[tauri::command]
pub async fn hub_backup(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    space_id: String,
    action: String,
    password: Option<String>,
) -> Result<(), String> {
    run(
        &st.engine,
        &st.hub,
        &space_id,
        &action,
        password.map(|p| (app, p)),
    )
    .await
}

/// 旧中心丢失后，用本机快照和恢复文件在空白 Hub 上重建团队，并把本机切换过去。
/// 成员原密码不在备份中，返回的新密码只出现这一次。
#[tauri::command]
pub async fn hub_restore(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    space_id: String,
    new_url: String,
    password: String,
    setup_token: Option<String>,
) -> Result<Value, String> {
    let url = crate::migration::normalize_url(&new_url)?;
    let (team, me) = {
        let s = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
        let team = s.get_space(&space_id).map_err(|_| "团队不存在")?.team_id.ok_or("本机没有这个团队的标识，无法恢复")?;
        let me = st.hub.list_spaces(&s).into_iter().find(|x| x.space_id == space_id).and_then(|x| x.user);
        (team, me.and_then(|u| u["username"].as_str().map(str::to_owned)))
    };
    let probe = st.hub.probe(&url, None).await?;
    if !probe.protocol_ok {
        return Err(probe.protocol_error.unwrap_or_else(|| "新团队中心协议版本不兼容".into()));
    }
    if !probe.features.iter().any(|f| f == "backup_restore") {
        return Err("新 Hub 版本不支持从备份重建，请先更新 Hub".into());
    }
    // 上次重建中断时成员可能已写入，此时仍可重来
    let client = crate::migration::transfer_client()?;
    let state: Value = client
        .get(format!("{url}/api/recovery/status"))
        .send()
        .await
        .map_err(|e| format!("无法连接新 Hub：{e}"))?
        .json()
        .await
        .map_err(|_| "新 Hub 返回内容无效")?;
    if state["recovery_open"] != true {
        return Err("这个 Hub 已有团队数据，不能覆盖。请使用全新的空白 Hub".into());
    }

    let dir = st.engine.data_dir();
    let plan = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let path = app
            .dialog()
            .file()
            .add_filter("DevPulse 恢复文件", &["dp-recovery"])
            .blocking_pick_file()
            .ok_or("已取消")?
            .into_path()
            .map_err(|_| "请使用本地文件")?;
        let root = load_kit(&path, &team, &password).map_err(|_| "恢复文件、团队或口令不匹配")?;
        let plan = restore_plan(&dir, &team, &root).map_err(|e| format!("无法读取本机备份：{e}"))?;
        Ok(plan)
    })
    .await
    .map_err(|_| "恢复文件处理失败")??;

    let post = async |path: &str, body: &Value| -> Result<Value, String> {
        let mut req = client.post(format!("{url}/api/recovery/{path}")).json(body);
        req = req.header(devpulse_core::protocol::HEADER, devpulse_core::protocol::CURRENT);
        if let Some(t) = setup_token.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            req = req.header("x-devpulse-setup-token", t);
        }
        let resp = req.send().await.map_err(|e| format!("连接中断：{e}。可以直接重试，会从头重建"))?;
        let status = resp.status();
        let v: Value = resp.json().await.unwrap_or_default();
        if status.is_success() {
            Ok(v)
        } else {
            Err(v["error"].as_str().map(str::to_owned).unwrap_or_else(|| format!("新 Hub 拒绝了请求（HTTP {status}）")))
        }
    };
    post("init", &plan.init).await?;
    for batch in &plan.blobs {
        post("import-blobs", batch).await?;
    }
    post("import-events", &plan.events).await?;
    let done = post(
        "finalize",
        &json!({"issue_passwords": true, "authority_sk_b64": plan.authority_sk_b64.as_str(), "rebind_hub_url": url}),
    )
    .await?;
    st.hub.clear_checked(&url);

    let accounts = done["accounts"].clone();
    let mine = accounts.as_array().and_then(|l| l.iter().find(|a| a["username"].as_str() == me.as_deref())).cloned();
    let switched = match mine {
        Some(a) => crate::migration::switch_hub_url_core(
            &st.hub,
            &st.engine,
            &space_id,
            &url,
            me,
            a["password"].as_str().map(str::to_owned),
        )
        .await
        .is_ok(),
        None => false,
    };
    if switched {
        st.hub_streams.reconcile_now();
        st.hub_sync.trigger(Some(&space_id));
    }
    Ok(json!({"accounts": accounts, "switched": switched, "url": url, "snapshot_at": plan.issued_at}))
}

pub fn spawn(engine: Arc<Engine>, hub: HubClient) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        loop {
            let spaces = hub.list_spaces(&engine.store().lock().unwrap_or_else(|e| e.into_inner()));
            for space in spaces.into_iter().filter(|s| s.connected) {
                let _ = run(&engine, &hub, &space.space_id, "sync", None).await;
            }
            tokio::time::sleep(std::time::Duration::from_secs(900)).await;
        }
    });
}
