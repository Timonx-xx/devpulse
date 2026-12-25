//! 恢复文件和完整快照只经原生层处理，回执不带本地路径。
use super::{AppState, Arc, Engine, State, Value, hub::HubClient, json};
use devpulse_core::{
    crypto::sha256_hex,
    replica::{
        RecoveryRootKeys,
        backup::{check_copy, load_kit, save_kit},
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
        "initialize" | "drill" => {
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
            root = Some(keys);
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
            let b = serde_json::from_value(v["bundle"].take()).map_err(|_| "快照格式无效")?;
            check_copy(&dir, &team, id, at, Some((&b, &pk)), root.as_ref())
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
