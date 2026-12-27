//! 桌面端团队中心地址更换（含 `team_id` 一致性防错连校验）与整站迁移向导命令层。
//!
//! 二进制 `.dpmig` 迁移包由原生 Rust 层直接落盘与流式上传，避免大文件经 WebView IPC 产生 Base64 膨胀。

use std::path::PathBuf;
use std::time::Duration;

use devpulse_core::crypto::b64_encode;
use devpulse_core::ids::now_ms;
use devpulse_core::migration::{MigrationManifest, inspect_migration_bundle};
use devpulse_core::protocol;
use serde::Serialize;
use serde_json::{Value, json};
use tauri::State;
use tauri_plugin_dialog::DialogExt;

use crate::hub::{HubClient, HubProbeResult, HubSpaceState};
use crate::{AppState, CmdResult, store};

#[derive(Serialize, Clone)]
pub struct HubSwitchResult {
    pub space: HubSpaceState,
    pub reauthenticated: bool,
    pub synced_projects: usize,
    pub team_id_verified: bool,
    pub message: String,
}

#[derive(Serialize, Clone)]
pub struct MigrationExportResult {
    pub file_path: String,
    pub file_size: u64,
    pub manifest: MigrationManifest,
}

pub(crate) fn transfer_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|e| format!("初始化传输客户端失败：{e}"))
}

pub(crate) fn normalize_url(url: &str) -> Result<String, String> {
    let clean = url.trim().trim_end_matches('/');
    if !(clean.starts_with("http://") || clean.starts_with("https://")) {
        return Err("团队中心地址需以 http:// 或 https:// 开头".into());
    }
    Ok(clean.to_string())
}

fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建迁移包目录失败：{e}"))?;
    }
    let tmp = path.with_extension(format!("dpmig.tmp.{}", now_ms()));
    let mut opts = std::fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    {
        use std::io::Write as _;
        let mut f = opts.open(&tmp).map_err(|e| format!("创建临时迁移包文件失败：{e}"))?;
        f.write_all(bytes).map_err(|e| format!("写入迁移包失败：{e}"))?;
        f.sync_all().map_err(|e| format!("刷盘迁移包失败：{e}"))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("保存迁移包文件失败：{e}")
    })
}

/// 探测指定 Hub 地址，并可选与预期 `team_id` 做一致性校验。
#[tauri::command]
pub async fn hub_probe(
    st: State<'_, AppState>,
    url: String,
    expected_team_id: Option<String>,
) -> CmdResult<HubProbeResult> {
    st.hub.probe(&url, expected_team_id.as_deref()).await
}

/// 核心地址切换逻辑（便于单元测试直接调用）：
/// 1. 探测新中心并强制校验 `team_id` 与本地空间一致（防连错团队）；
/// 2. 若提供账号密码，先在新中心完成登录再修改本机状态（失败零副作用）；
/// 3. 原地更新 `spaces.hub_url`（保留 `space_id`、本机仓库绑定与历史任务），清理旧游标与旧中心令牌。
pub(crate) async fn switch_hub_url_core(
    hub: &HubClient,
    engine: &devpulse_runner::Engine,
    space_id: &str,
    new_url: &str,
    username: Option<String>,
    password: Option<String>,
) -> Result<(HubSpaceState, bool, bool, Option<(String, String)>), String> {
    let clean_new = normalize_url(new_url)?;
    let (expected_team_id, old_cred, device) = {
        let s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
        let sp = s.get_space(space_id).map_err(|e| e.to_string())?;
        let cred = hub.token_for(&s, space_id)?;
        (sp.team_id, cred, s.device_id().to_string())
    };

    let probe = hub.probe(&clean_new, expected_team_id.as_deref()).await?;
    if !probe.protocol_ok {
        return Err(probe
            .protocol_error
            .unwrap_or_else(|| "目标团队中心协议版本不兼容，请先升级".into()));
    }
    if probe.closed {
        return Err("目标团队中心已关闭，无法切换".into());
    }
    if !probe.initialized {
        return Err("目标团队中心尚未初始化或尚未导入迁移数据，请先完成初始化/迁移导入".into());
    }
    if probe.team_id_status == "mismatch" {
        return Err(format!(
            "目标中心的团队标识（{}）与当前团队（{}）不一致，已拦截切换以防连错团队；如需加入其他团队，请使用「连接其他团队」",
            probe.team_id.as_deref().unwrap_or("未知"),
            expected_team_id.as_deref().unwrap_or("未知")
        ));
    }
    let team_id_verified = probe.team_id_status == "match";

    let creds_supplied = username
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .zip(password.as_deref().filter(|s| !s.is_empty()));

    let auth_res = if let Some((u, p)) = creds_supplied {
        let res = hub
            .auth(
                &clean_new,
                "login",
                json!({ "username": u, "password": p }),
                &device,
            )
            .await?;
        if let (Some(exp), Some(got)) = (expected_team_id.as_deref(), res.team_id.as_deref())
            && !exp.is_empty()
            && !got.is_empty()
            && exp != got
        {
            return Err(format!(
                "登录返回的团队标识（{got}）与当前团队（{exp}）不一致，已中止切换"
            ));
        }
        Some(res)
    } else {
        None
    };

    let (updated_space, reauthenticated) = {
        let mut s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
        let next_tid = auth_res
            .as_ref()
            .and_then(|r| r.team_id.as_deref())
            .or(probe.team_id.as_deref());
        let next_name = auth_res
            .as_ref()
            .and_then(|r| r.team_name.as_deref())
            .or(probe.team_name.as_deref());
        s.update_team_hub_url(space_id, &clean_new, next_tid, next_name)
            .map_err(|e| e.to_string())?;
        let _ = s.hub_cursor_clear(space_id);
        hub.clear_checked(&clean_new);
        if let Some((ref old_u, _)) = old_cred {
            hub.clear_checked(old_u);
        }
        let reauth = if let Some(ref res) = auth_res {
            hub.set_session(&mut s, space_id, Some(&clean_new), Some(&res.token), Some(&res.user))?;
            true
        } else {
            hub.set_session(&mut s, space_id, None, None, None)?;
            false
        };
        let sp = hub
            .list_spaces(&s)
            .into_iter()
            .find(|x| x.space_id == space_id)
            .ok_or_else(|| "更新团队空间地址后未能读取空间状态".to_string())?;
        (sp, reauth)
    };

    Ok((updated_space, reauthenticated, team_id_verified, old_cred))
}

/// 更换已有团队空间的 Hub 地址（连接探测 + `team_id` 一致性校验 + 可选立即重新登录并同步项目与知识库）。
#[tauri::command]
pub async fn hub_change_url(
    st: State<'_, AppState>,
    space_id: String,
    new_url: String,
    username: Option<String>,
    password: Option<String>,
) -> CmdResult<HubSwitchResult> {
    let clean_new = normalize_url(&new_url)?;
    let (space, reauthenticated, team_id_verified, old_cred) =
        switch_hub_url_core(&st.hub, &st.engine, &space_id, &clean_new, username, password).await?;

    // 尽力注销旧中心令牌（旧中心已下线或冻结时静默忽略）
    if let Some((old_url, old_token)) = old_cred
        && !old_url.eq_ignore_ascii_case(&clean_new)
    {
        let _ = st.hub.request(&old_url, &old_token, "POST", "/api/logout", None).await;
    }

    let mut synced_projects = 0usize;
    if reauthenticated {
        if let Ok(list) = st.hub.sync_space_projects(&st.engine, &space_id).await {
            synced_projects = list.len();
        }
        let _ = st.hub.pull_space_kb(&st.engine, &space_id, None, None).await;
    }
    st.hub_streams.reconcile_now();
    if reauthenticated {
        st.hub_sync.trigger(Some(&space_id));
    }

    let message = if reauthenticated {
        format!(
            "已切换至新团队中心并完成重新登录（已同步 {synced_projects} 个项目），本机目录绑定与本地任务均已保留"
        )
    } else {
        "已切换团队中心地址并清除旧登录令牌，请在新地址重新登录以恢复同步".into()
    };

    Ok(HubSwitchResult {
        space,
        reauthenticated,
        synced_projects,
        team_id_verified,
        message,
    })
}

/// 从旧 Hub 冻结并一键导出加密 `.dpmig` 迁移包到本地磁盘，落盘后回读校验完整性哈希。
#[tauri::command]
pub async fn hub_migration_export(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    space_id: String,
    passphrase: String,
    target_hub_url: Option<String>,
    freeze: Option<bool>,
    pick_save_path: Option<bool>,
) -> CmdResult<MigrationExportResult> {
    let pass = passphrase.trim().to_string();
    if pass.chars().count() < devpulse_core::migration::MIN_MIGRATION_PASSPHRASE_CHARS {
        return Err(format!(
            "迁移包加密口令至少需要 {} 个字符",
            devpulse_core::migration::MIN_MIGRATION_PASSPHRASE_CHARS
        ));
    }
    let (old_url, token, team_id) = {
        let s = store(&st);
        let (u, t) = st
            .hub
            .token_for(&s, &space_id)?
            .ok_or_else(|| "当前团队未连接，请先登录旧中心".to_string())?;
        let tid = s
            .get_space(&space_id)
            .ok()
            .and_then(|sp| sp.team_id)
            .unwrap_or_else(|| "team".into());
        (u, t, tid)
    };
    let short_tid = &team_id[..team_id.len().min(8)];
    let default_name = format!("devpulse-migration-{short_tid}-{}.dpmig", now_ms());

    let save_path: PathBuf = if pick_save_path.unwrap_or(true) {
        let app_clone = app.clone();
        let name_clone = default_name.clone();
        tokio::task::spawn_blocking(move || -> Result<PathBuf, String> {
            let p = app_clone
                .dialog()
                .file()
                .add_filter("DevPulse 迁移包", &["dpmig"])
                .set_file_name(&name_clone)
                .blocking_save_file()
                .ok_or_else(|| "已取消保存迁移包".to_string())?
                .into_path()
                .map_err(|_| "请选择本地文件路径".to_string())?;
            Ok(p)
        })
        .await
        .map_err(|_| "文件对话框异常".to_string())??
    } else {
        st.engine.data_dir().join("migrations").join(default_name)
    };

    let client = transfer_client()?;
    let resp = client
        .post(format!("{old_url}/api/migration/export"))
        .header(protocol::HEADER, protocol::CURRENT)
        .bearer_auth(&token)
        .json(&json!({
            "passphrase": pass,
            "target_hub_url": target_hub_url.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            "freeze": freeze.unwrap_or(true),
        }))
        .send()
        .await
        .map_err(|e| format!("连接旧团队中心导出迁移包失败：{e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let err_val: Value = resp.json().await.unwrap_or(Value::Null);
        let msg = err_val["error"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| format!("导出迁移包失败（HTTP {status}）"));
        return Err(msg);
    }

    let expected_header_sha = resp
        .headers()
        .get("x-devpulse-migration-sha256")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("下载迁移包流失败：{e}"))?;
    let file_size = bytes.len() as u64;

    let path_for_write = save_path.clone();
    let manifest = tokio::task::spawn_blocking(move || -> Result<MigrationManifest, String> {
        let manifest = inspect_migration_bundle(&bytes)?;
        if let Some(ref hdr) = expected_header_sha
            && &manifest.hashes.ciphertext_sha256 != hdr
        {
            return Err("下载的迁移包密文哈希与服务端响应头不一致".into());
        }
        write_private_file(&path_for_write, &bytes)?;
        let read_back = std::fs::read(&path_for_write)
            .map_err(|e| format!("落盘回读迁移包失败：{e}"))?;
        let verified = inspect_migration_bundle(&read_back)?;
        if verified.hashes.ciphertext_sha256 != manifest.hashes.ciphertext_sha256 {
            return Err("迁移包落盘回读哈希不一致".into());
        }
        Ok(verified)
    })
    .await
    .map_err(|_| "保存与校验迁移包线程异常".to_string())??;

    Ok(MigrationExportResult {
        file_path: save_path.to_string_lossy().to_string(),
        file_size,
        manifest,
    })
}

/// 选择并免口令检视本地 `.dpmig` 迁移包（校验外层清单与密文哈希），用于续传导入。
#[tauri::command]
pub async fn hub_migration_pick_file(app: tauri::AppHandle) -> CmdResult<MigrationExportResult> {
    tokio::task::spawn_blocking(move || -> Result<MigrationExportResult, String> {
        let path = app
            .dialog()
            .file()
            .add_filter("DevPulse 迁移包", &["dpmig"])
            .blocking_pick_file()
            .ok_or_else(|| "已取消选择迁移包".to_string())?
            .into_path()
            .map_err(|_| "请选择本地 .dpmig 文件".to_string())?;
        let bytes = std::fs::read(&path).map_err(|e| format!("读取迁移包失败：{e}"))?;
        let file_size = bytes.len() as u64;
        let manifest = inspect_migration_bundle(&bytes)?;
        Ok(MigrationExportResult {
            file_path: path.to_string_lossy().to_string(),
            file_size,
            manifest,
        })
    })
    .await
    .map_err(|_| "检视迁移包线程异常".to_string())?
}

/// 将本地 `.dpmig` 迁移包流式上传至空白新 Hub 并执行完整性哈希与条目计数校验导入。
#[tauri::command]
pub async fn hub_migration_import(
    st: State<'_, AppState>,
    new_url: String,
    file_path: String,
    passphrase: String,
    setup_token: Option<String>,
    reconnect_feishu: Option<bool>,
) -> CmdResult<Value> {
    let clean_new = normalize_url(&new_url)?;
    let pass = passphrase.trim().to_string();
    if pass.is_empty() {
        return Err("请输入迁移包加密口令".into());
    }

    let probe = st.hub.probe(&clean_new, None).await?;
    if !probe.protocol_ok {
        return Err(probe
            .protocol_error
            .unwrap_or_else(|| "新团队中心协议版本不兼容".into()));
    }
    if !probe.has_migration_feature {
        return Err("目标新 Hub 镜像不支持整站迁移（缺少 hub_migration 能力），请更新新服务器镜像".into());
    }
    if probe.initialized {
        return Err("目标新 Hub 已初始化并包含团队数据，无法覆盖导入；请使用全新空白实例".into());
    }
    if probe.closed {
        return Err("目标新 Hub 已关闭，无法导入".into());
    }
    if probe.setup_token_required == Some(true)
        && setup_token.as_deref().map(str::trim).is_none_or(str::is_empty)
    {
        return Err("目标新 Hub 已设置初始化口令，请填写初始化口令后再导入".into());
    }

    let path = PathBuf::from(file_path.trim());
    let bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let data = std::fs::read(&path).map_err(|e| format!("读取本地迁移包失败：{e}"))?;
        let _ = inspect_migration_bundle(&data)?;
        Ok(data)
    })
    .await
    .map_err(|_| "读取迁移包线程异常".to_string())??;

    let client = transfer_client()?;
    let mut req = client
        .post(format!("{clean_new}/api/migration/import"))
        .header(protocol::HEADER, protocol::CURRENT)
        .header("content-type", "application/octet-stream")
        .header(
            "x-devpulse-migration-passphrase-b64",
            b64_encode(pass.as_bytes()),
        )
        .header(
            "x-devpulse-reconnect-feishu",
            if reconnect_feishu.unwrap_or(true) { "true" } else { "false" },
        );
    if let Some(tok) = setup_token.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header("x-devpulse-setup-token", tok);
    }

    let resp = req
        .body(bytes)
        .send()
        .await
        .map_err(|e| format!("上传迁移包至新 Hub 失败：{e}"))?;

    let status = resp.status();
    let val: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = val["error"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| format!("新中心导入迁移包失败（HTTP {status}）"));
        return Err(msg);
    }
    st.hub.clear_checked(&clean_new);
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn mock_hub_server(
        team_id: &'static str,
        team_name: &'static str,
        initialized: bool,
        migration_status: &'static str,
    ) -> String {
        mock_hub_server_with_setup_flag(team_id, team_name, initialized, migration_status, None).await
    }

    async fn mock_hub_server_with_setup_flag(
        team_id: &'static str,
        team_name: &'static str,
        initialized: bool,
        migration_status: &'static str,
        setup_token_required: Option<bool>,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let body = if first_line.starts_with("GET /api/health") {
                        let mut v = json!({
                            "ok": true,
                            "service": "devpulse-hub",
                            "protocol_min": protocol::MIN,
                            "protocol_max": protocol::CURRENT,
                            "version": "0.2.0",
                            "schema": 8,
                            "features": ["owner", "replica_backup", "hub_migration"],
                            "initialized": initialized,
                            "closed": false,
                            "team_id": team_id,
                            "team_name": team_name,
                            "migration_status": migration_status,
                            "migrated_to": null
                        });
                        if let Some(req_flag) = setup_token_required {
                            v["setup_token_required"] = json!(req_flag);
                        }
                        v.to_string()
                    } else if first_line.starts_with("POST /api/login") {
                        json!({
                            "token": "dph_new_token_123",
                            "user": {"id": "u1", "username": "alice", "display_name": "爱丽丝", "role": "member"},
                            "team_id": team_id,
                            "team_name": team_name
                        })
                        .to_string()
                    } else {
                        json!({"ok": true}).to_string()
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn probe_and_switch_enforce_team_id_consistency_and_preserve_space() {
        let dir = std::env::temp_dir().join(format!("dp-desk-mig-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let engine = devpulse_runner::Engine::new(
            Arc::new(std::sync::Mutex::new(devpulse_core::Store::open_in_memory().unwrap())),
            dir.clone(),
            Arc::new(|_| {}),
        );
        let vault = Arc::new(devpulse_runner::feishu::secrets::SecretVault::new(dir.clone()));
        let hub = HubClient::new(vault);

        let same_team_new_url = mock_hub_server("team-same-01", "新中心团队", true, "active").await;
        let wrong_team_url = mock_hub_server("team-other-99", "隔壁团队", true, "active").await;
        let blank_hub_url = mock_hub_server("team-blank", "新团队", false, "active").await;

        // 探测未初始化空白新中心：can_import=true, can_switch_to=false
        let p_blank = hub.probe(&blank_hub_url, Some("team-same-01")).await.unwrap();
        assert!(p_blank.can_import);
        assert!(!p_blank.can_switch_to);
        assert_eq!(p_blank.team_id_status, "uninitialized");

        // 探测错误团队中心：team_id_status=mismatch, can_switch_to=false
        let p_wrong = hub.probe(&wrong_team_url, Some("team-same-01")).await.unwrap();
        assert_eq!(p_wrong.team_id_status, "mismatch");
        assert!(!p_wrong.can_switch_to);

        // 准备本地团队空间 + 项目目录绑定
        let (space_id, proj_id) = {
            let mut s = engine.store().lock().unwrap();
            let sp = s
                .upsert_team_space("https://old-hub.local", Some("team-same-01"), "旧中心团队")
                .unwrap();
            hub.set_session(
                &mut s,
                &sp.id,
                Some("https://old-hub.local"),
                Some("dph_old_tok"),
                Some(&json!({"id":"u1","username":"alice","display_name":"爱丽丝","role":"member"})),
            )
            .unwrap();
            let p = s
                .upsert_hub_project(&sp.id, "hp1", "核心仓", Some("https://git.local/a/b.git"), None)
                .unwrap();
            s.bind_project_checkout(&p.project.id, "/tmp/local-repo").unwrap();
            (sp.id, p.project.id)
        };

        // 1. 尝试切换到 team_id 不一致的中心 -> 必须被拦截，且旧地址与凭据完好无损
        let err = switch_hub_url_core(
            &hub,
            &engine,
            &space_id,
            &wrong_team_url,
            Some("alice".into()),
            Some("secret123".into()),
        )
        .await
        .unwrap_err();
        assert!(err.contains("不一致"), "unexpected err: {err}");
        {
            let s = engine.store().lock().unwrap();
            assert_eq!(s.get_space(&space_id).unwrap().hub_url.as_deref(), Some("https://old-hub.local"));
            assert!(hub.token_for(&s, &space_id).unwrap().is_some());
        }

        // 2. 切换到 team_id 一致的新中心并一步重登 -> 保留 space_id、本机目录绑定并更新凭据到新 origin
        let (updated, reauth, verified, _) = switch_hub_url_core(
            &hub,
            &engine,
            &space_id,
            &same_team_new_url,
            Some("alice".into()),
            Some("secret123".into()),
        )
        .await
        .unwrap();
        assert_eq!(updated.space_id, space_id);
        assert_eq!(updated.url, same_team_new_url);
        assert!(reauth);
        assert!(verified);
        assert!(updated.connected);
        {
            let s = engine.store().lock().unwrap();
            let p = s.get_project(&proj_id).unwrap();
            assert_eq!(p.local_path.as_deref(), Some("/tmp/local-repo"));
            let (u, tok) = hub.token_for(&s, &space_id).unwrap().unwrap();
            assert_eq!(u, same_team_new_url);
            assert_eq!(tok, "dph_new_token_123");
        }

        drop(engine);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn probe_distinguishes_setup_token_required_and_legacy_hub() {
        let dir = std::env::temp_dir().join(format!("dp-desk-setup-flag-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let vault = Arc::new(devpulse_runner::feishu::secrets::SecretVault::new(dir.clone()));
        let hub = HubClient::new(vault);

        let url_required = mock_hub_server_with_setup_flag("t1", "新组", false, "active", Some(true)).await;
        let url_not_required = mock_hub_server_with_setup_flag("t2", "新组", false, "active", Some(false)).await;
        let url_legacy = mock_hub_server_with_setup_flag("t3", "旧组", false, "active", None).await;

        assert_eq!(hub.probe(&url_required, None).await.unwrap().setup_token_required, Some(true));
        assert_eq!(hub.probe(&url_not_required, None).await.unwrap().setup_token_required, Some(false));
        assert_eq!(hub.probe(&url_legacy, None).await.unwrap().setup_token_required, None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
