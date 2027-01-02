//! Miaomo 桌面壳：Tauri 命令层，把 UI 请求转发给 core（本地 SQLite）与 runner（派活引擎 / git）。

mod acceptance;
#[cfg(target_os = "macos")]
mod app_menu;
mod archive;
mod backup;
mod autostart;
mod connectors;
mod drift;
mod diagnostics;
mod export;
mod feishu;
mod hub;
mod hub_credentials;
mod private_bots;
mod remote_access;
mod instance_lock;
mod kb_cache;
mod migration;
mod notify;
mod open_location;
mod plugins;
mod requirements;
mod store_mcp_import;
mod store_pkg;
mod sync;
mod telemetry;
mod updater;
mod usage;
mod widget;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use devpulse_core::Store;
use devpulse_core::capsule::CapsuleContext;
use devpulse_core::model::*;
use devpulse_runner::{DispatchInput, Engine, EngineEvent, EngineSettings, agents, attach, capsule, catalog, coauthor, codex, codex_config, commit_flow, git, history, hooks, kb_health as kb_health_stats, kb_qa, knowledge, project, quota, race, relay, sidechat, storage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, State};

const META_CLOSE_BEHAVIOR: &str = "desktop_close_behavior";
const META_NOTIFICATIONS_ENABLED: &str = "desktop_notifications_enabled";

pub struct AppState {
    pub(crate) engine: Arc<Engine>,
    pub(crate) config_dir: PathBuf,
    pub(crate) default_data_dir: PathBuf,
    pub(crate) from_env: bool,
    hub: hub::HubClient,
    hub_bridge: Arc<hub::HubDispatchBridge>,
    hub_sync: Arc<hub::HubSyncScheduler>,
    pub(crate) hub_streams: Arc<hub::HubStreamManager>,
    diagnostics: Arc<diagnostics::DiagnosticsRecorder>,
    kb_cache: Arc<kb_cache::KbCache>,
    instance_lock: Arc<Mutex<Option<instance_lock::DataDirLock>>>,
    allow_close: Arc<AtomicBool>,
    frontend_ready: Arc<AtomicBool>,
    tray_ready: Arc<AtomicBool>,
    tray_autostart: Mutex<Option<CheckMenuItem<tauri::Wry>>>,
}

pub(crate) fn show_main_window(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// 更新安装前释放允许关闭标记，并优雅停止后台任务与子进程（保留数据目录不动）。
pub(crate) async fn prepare_for_update_install(app: &tauri::AppHandle) {
    if let Some(st) = app.try_state::<AppState>() {
        st.allow_close.store(true, Ordering::SeqCst);
    }
    if let Some(bot) = app.try_state::<feishu::BotHandle>() {
        bot.shutdown();
    }
    if let Some(qa) = app.try_state::<Arc<kb_qa::KbQaService>>() {
        let qa = qa.inner().clone();
        qa.stop_all().await;
    }
    if let Some(st) = app.try_state::<AppState>() {
        let engine = st.engine.clone();
        engine.shutdown().await;
    }
}

/// 安装失败、应用仍在运行时，恢复安装前停掉的服务：关闭拦截、任务状态与个人飞书机器人。
/// 引擎、问答与 MCP 网关在下次使用时自动启动。
pub(crate) fn resume_after_failed_update(app: &tauri::AppHandle) {
    if let Some(st) = app.try_state::<AppState>() {
        st.allow_close.store(false, Ordering::SeqCst);
        st.engine.settle_after_shutdown("安装更新时已中止，但更新没有装上，可以重新发送继续");
    }
    if let Some(bot) = app.try_state::<feishu::BotHandle>() {
        bot.sync_connection();
    }
}

/// 应用内静默更新即将重启前释放单实例锁与数据目录独占锁，避免新旧进程交接期发生误拦截。
pub(crate) fn release_instance_locks_for_restart(app: &tauri::AppHandle) {
    if let Some(st) = app.try_state::<AppState>() {
        st.instance_lock.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
    tauri_plugin_single_instance::destroy(app);
}

fn normalize_close_behavior(raw: Option<&str>) -> &'static str {
    match raw.map(str::trim) {
        Some("minimize") => "minimize",
        Some("quit") => "quit",
        _ => "ask",
    }
}

fn read_close_behavior(st: &AppState) -> &'static str {
    let raw = store(st).meta_get(META_CLOSE_BEHAVIOR).ok().flatten();
    normalize_close_behavior(raw.as_deref())
}

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn store(st: &AppState) -> std::sync::MutexGuard<'_, Store> {
    st.engine.store().lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------- 应用 / 引擎

#[derive(Serialize)]
struct AppInfo {
    version: &'static str,
    build_tag: Option<&'static str>,
    build_commit: Option<&'static str>,
    device_id: String,
    machine_name: Option<String>,
    data_dir: String,
    os: &'static str,
    arch: &'static str,
}

#[derive(Serialize)]
struct PilotEnvCheck {
    app_version: &'static str,
    build_tag: Option<&'static str>,
    build_commit: Option<&'static str>,
    os: &'static str,
    arch: &'static str,
    git: git::GitProbe,
    data_dir_on_c_drive: bool,
    data_dir_source: &'static str,
}

#[tauri::command]
fn app_info(st: State<'_, AppState>) -> AppInfo {
    AppInfo {
        version: env!("DEVPULSE_VERSION"),
        build_tag: updater::build_tag(),
        build_commit: updater::build_commit(),
        device_id: store(&st).device_id().to_string(),
        machine_name: devpulse_runner::sync::local_machine_name(),
        data_dir: storage::strip_verbatim_prefix(&st.engine.data_dir().to_string_lossy()),
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
    }
}

#[tauri::command]
async fn pilot_env_check(st: State<'_, AppState>) -> CmdResult<PilotEnvCheck> {
    let config_dir = st.config_dir.clone();
    let default_dir = st.default_data_dir.clone();
    let active_dir = st.engine.data_dir();
    let from_env = st.from_env;
    tauri::async_runtime::spawn_blocking(move || {
        let git = git::probe();
        let st_info = storage::storage_info(&config_dir, &default_dir, &active_dir, from_env);
        let data_dir_source = if st_info.from_env {
            "env"
        } else if st_info.configured_dir.is_some() {
            "custom"
        } else {
            "default"
        };
        PilotEnvCheck {
            app_version: env!("DEVPULSE_VERSION"),
            build_tag: updater::build_tag(),
            build_commit: updater::build_commit(),
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            git,
            data_dir_on_c_drive: st_info.on_c_drive,
            data_dir_source,
        }
    })
    .await
    .map_err(err)
}

#[tauri::command]
async fn git_enable_longpaths(st: State<'_, AppState>) -> CmdResult<git::GitProbe> {
    let diag = st.diagnostics.clone();
    tauri::async_runtime::spawn_blocking(move || {
        git::enable_global_longpaths()?;
        let probe = git::probe();
        if probe.longpaths_enabled == Some(true) {
            diag.log("info", "git", "用户已开启 Git 全局 core.longpaths=true");
        }
        Ok::<_, git::GitError>(probe)
    })
    .await
    .map_err(err)?
    .map_err(err)
}

#[tauri::command]
async fn storage_info(st: State<'_, AppState>) -> CmdResult<storage::StorageInfo> {
    let config_dir = st.config_dir.clone();
    let default_dir = st.default_data_dir.clone();
    let active_dir = st.engine.data_dir();
    let from_env = st.from_env;
    tauri::async_runtime::spawn_blocking(move || storage::storage_info(&config_dir, &default_dir, &active_dir, from_env))
        .await
        .map_err(err)
}

/// 更换执行区目录：只对新任务生效，存量任务留在原处。
#[tauri::command]
async fn storage_set_exec_dir(st: State<'_, AppState>, dir: Option<String>) -> CmdResult<storage::StorageInfo> {
    let (config_dir, default_dir, from_env) = (st.config_dir.clone(), st.default_data_dir.clone(), st.from_env);
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let active_dir = engine.data_dir();
        let device_id = engine.store().lock().unwrap_or_else(|e| e.into_inner()).device_id().to_string();
        let target = dir.map(|d| PathBuf::from(d.trim())).filter(|d| !d.as_os_str().is_empty());
        let dirs = storage::set_exec_dir(&config_dir, &active_dir, from_env, &device_id, target.as_deref())?;
        engine.set_exec_dirs(dirs);
        Ok(storage::storage_info(&config_dir, &default_dir, &active_dir, from_env))
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn storage_migrate(
    st: State<'_, AppState>,
    sync_svc: State<'_, sync::Handle>,
    feishu_svc: State<'_, feishu::Handle>,
    target_dir: String,
    migrate_existing: bool,
    cleanup_old: bool,
) -> CmdResult<storage::MigrationReport> {
    if st.engine.has_active_turns() {
        return Err("当前有任务正在运行或等待审批，请等待结束或停止后再迁移数据目录".into());
    }
    let _gate = st.engine.lock_workspace_exclusive().await;
    if st.engine.has_active_turns() {
        return Err("当前有任务正在运行或等待审批，请等待结束或停止后再迁移数据目录".into());
    }
    // 停止空闲 codex 进程，避免旧工作区或线程残留
    st.engine.shutdown().await;

    let engine = st.engine.clone();
    let config_dir = st.config_dir.clone();
    let default_dir = st.default_data_dir.clone();
    let old_dir = engine.data_dir();
    let from_env = st.from_env;
    let target = PathBuf::from(target_dir.trim());
    let sync_h = sync_svc.inner().clone();
    let feishu_h = feishu_svc.inner().clone();
    let diag_h = st.diagnostics.clone();
    let instance_lock_slot = st.instance_lock.clone();

    tauri::async_runtime::spawn_blocking(move || {
        // 阶段 1：前置校验（不持 Store 锁），并提前锁住目标数据目录防止与另一实例撞库
        let plan = storage::plan_migration(&config_dir, &default_dir, &old_dir, &target, from_env, migrate_existing)?;
        let new_lock = instance_lock::DataDirLock::try_acquire(&plan.new_canon).map_err(|e| e.user_message())?;
        // 阶段 2：不持锁复制大目录，界面与后台同步照常工作
        let copy = storage::copy_for_migration(&plan)?;
        // 阶段 3：持锁备份数据库、补齐复制期间的改动并立即切换，写入要么进旧库被带走，要么进新库
        let mut store_guard = engine.store().lock().unwrap_or_else(|e| e.into_inner());
        let (new_store, mut report) = storage::finish_migration(&store_guard, &plan, copy)?;
        let new_path = PathBuf::from(&report.new_dir);
        let old_path = PathBuf::from(&report.old_dir);
        // 先释放旧连接句柄，Windows 上才能清理旧文件
        drop(std::mem::replace(&mut *store_guard, new_store));

        // 切换数据目录独占锁并释放旧锁句柄（Windows 清理旧目录前必须释放）
        *instance_lock_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(new_lock);
        let _ = std::fs::remove_file(old_path.join(instance_lock::INSTANCE_LOCK_FILENAME));
        engine.set_data_dir(new_path.clone());
        feishu_h.set_data_dir(&new_path);
        drop(store_guard);
        // 同步过程先占自己的锁再读库，必须在释放数据库锁之后切换，否则会互相等待
        sync_h.set_data_dir(&new_path);
        diag_h.set_data_dir(&new_path);
        diag_h.log("info", "storage", "数据目录迁移完成");

        if cleanup_old && migrate_existing && report.can_cleanup_old {
            let clean_warns = storage::cleanup_old_artifacts(&old_path);
            report.cleaned_old = clean_warns.is_empty();
            report.warnings.extend(clean_warns);
        } else if cleanup_old && migrate_existing && !report.can_cleanup_old {
            report.warnings.push("存在降级迁移的符号链接，已保留旧数据目录未自动清理".into());
        }
        Ok(report)
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn codex_probe(st: State<'_, AppState>) -> CmdResult<codex::CodexProbe> {
    let p = codex::probe().await;
    let ap = agents::AgentProbe {
        id: "codex".into(),
        name: "Codex".into(),
        driver: agents::DriverKind::CodexAppServer,
        found: p.found,
        ok: p.found && p.app_server_ok && p.logged_in,
        state: p.state,
        binary_path: p.binary_path.clone(),
        version: p.version.clone(),
        account_summary: match (p.account_type.as_deref(), p.plan_type.as_deref()) {
            (Some("chatgpt"), Some(plan)) => Some(format!("ChatGPT {plan}")),
            (Some("chatgpt"), None) => Some("ChatGPT".into()),
            (Some(t), _) if t != "none" => Some(t.to_string()),
            _ => None,
        },
        protocol_info: p.app_server_ok.then(|| "codex app-server JSON-RPC".into()),
        error: p.error.clone(),
        elapsed_ms: p.elapsed_ms,
        ..Default::default()
    };
    st.engine.record_probe_cache(ap);
    st.hub_bridge.wake();
    Ok(p)
}

#[tauri::command]
async fn codex_config_diagnose(
    error_hint: Option<String>,
) -> CmdResult<codex_config::CodexConfigDiagnosis> {
    codex_config::diagnose_with_hint(error_hint.as_deref()).await
}

#[tauri::command]
async fn codex_config_repair(
    choices: Option<Vec<codex_config::CodexConfigBoolChoice>>,
) -> CmdResult<codex_config::CodexConfigRepairResult> {
    codex_config::repair_with_choices(choices).await
}

#[tauri::command]
fn agents_list(st: State<'_, AppState>) -> Vec<agents::AgentConfig> {
    let mut agents = st.engine.agents_list();
    agents.extend(private_bots::agents(&st));
    agents
}

#[tauri::command]
fn agent_setup_command(agent_id: String, action: agents::setup::Action) -> Option<&'static str> {
    agents::setup::command(&agent_id, action)
}

#[tauri::command]
async fn agent_setup_run(agent_id: String, action: agents::setup::Action) -> CmdResult<()> {
    tauri::async_runtime::spawn_blocking(move || agents::setup::run(&agent_id, action)).await.map_err(err)?
}

#[tauri::command]
async fn agents_scan(st: State<'_, AppState>, force_refresh: Option<bool>) -> CmdResult<Vec<agents::AgentDiscovery>> {
    Ok(st.engine.agents_scan_cached(force_refresh.unwrap_or(false)).await)
}

#[tauri::command]
async fn agent_profile_inspect(
    st: State<'_, AppState>,
    agent_id: String,
    project_id: Option<String>,
    force_refresh: Option<bool>,
) -> CmdResult<agents::discovery_cache::AgentNativeProfile> {
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || {
        engine
            .agent_profile_inspect(&agent_id, project_id.as_deref(), force_refresh.unwrap_or(false))
            .map_err(err)
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn agent_rule_preview(
    st: State<'_, AppState>,
    agent_id: String,
    raw_path: String,
    project_id: Option<String>,
) -> CmdResult<String> {
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || {
        engine
            .agent_rule_preview(&agent_id, &raw_path, project_id.as_deref())
            .map_err(err)
    })
    .await
    .map_err(err)?
}

#[tauri::command]
fn agent_extension_overrides_get(
    st: State<'_, AppState>,
) -> agents::discovery_cache::AgentExtensionOverrides {
    st.engine.agent_extension_overrides_get()
}

#[tauri::command]
fn agent_extension_overrides_save(
    st: State<'_, AppState>,
    agent_id: String,
    project_id: Option<String>,
    scope: agents::discovery_cache::AgentOverrideScope,
) -> CmdResult<agents::discovery_cache::AgentExtensionOverrides> {
    st.engine
        .agent_extension_overrides_save(&agent_id, project_id.as_deref(), scope)
        .map_err(err)
}

#[tauri::command]
async fn open_rule_in_editor(
    st: State<'_, AppState>,
    agent_id: String,
    raw_path: String,
    project_id: Option<String>,
) -> CmdResult<()> {
    // 严格校验路径属于该 Agent 的只读规则白名单，绝不允许打开任意文件
    let engine = st.engine.clone();
    let validated = tauri::async_runtime::spawn_blocking(move || {
        let profile = engine
            .agent_profile_inspect(&agent_id, project_id.as_deref(), false)
            .map_err(err)?;
        let want = agents::discovery_cache::normalize_path_key(&raw_path);
        profile
            .rules
            .into_iter()
            .find(|r| {
                agents::discovery_cache::normalize_path_key(&r.raw_path) == want
                    || agents::discovery_cache::normalize_path_key(&r.path) == want
            })
            .map(|r| r.raw_path)
            .ok_or_else(|| "该路径不在当前 Agent 的规则白名单中".to_string())
    })
    .await
    .map_err(err)??;

    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&validated)
            .spawn()
            .map_err(err)?;
    }
    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new("cmd");
        cmd.args(["/C", "start", "", &validated]);
        devpulse_runner::env::quiet_std(&mut cmd);
        cmd.spawn().map_err(err)?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&validated)
            .spawn()
            .map_err(err)?;
    }
    Ok(())
}

/// 在系统文件管理器中定位并高亮展示冲突涉及的本机配置文件（最多 2 处，严格校验白名单，绝不打开任意路径）。
#[tauri::command]
async fn reveal_agent_conflict_paths(
    st: State<'_, AppState>,
    agent_id: String,
    paths: Vec<String>,
    project_id: Option<String>,
) -> CmdResult<usize> {
    let engine = st.engine.clone();
    let validated: Vec<String> = tauri::async_runtime::spawn_blocking(move || -> Result<Vec<String>, String> {
        let local_root = project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|pid| engine.store().lock().ok().and_then(|s| s.get_project(pid).ok()))
            .and_then(|p| p.local_path)
            .map(PathBuf::from)
            .filter(|p| p.is_dir());
        let ctx = engine.agent_profile_context(
            &agent_id,
            project_id.as_deref(),
            local_root.as_deref(),
            false,
        );
        let mut whitelist: Vec<(String, String)> = Vec::new();
        for r in &ctx.profile.rules {
            whitelist.push((agents::discovery_cache::normalize_path_key(&r.raw_path), r.raw_path.clone()));
            whitelist.push((agents::discovery_cache::normalize_path_key(&r.path), r.raw_path.clone()));
        }
        for sk in &ctx.profile.skills {
            whitelist.push((agents::discovery_cache::normalize_path_key(&sk.raw_path), sk.raw_path.clone()));
            whitelist.push((agents::discovery_cache::normalize_path_key(&sk.path), sk.raw_path.clone()));
        }
        for m in ctx.profile.mcps.iter().chain(ctx.shadowed_mcps.iter()) {
            let raw = if !m.raw_source_path.is_empty() {
                m.raw_source_path.clone()
            } else {
                m.source_path.clone()
            };
            whitelist.push((agents::discovery_cache::normalize_path_key(&raw), raw.clone()));
            whitelist.push((agents::discovery_cache::normalize_path_key(&m.source_path), raw));
        }

        let mut out: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for req in paths.into_iter().take(4) {
            let want = agents::discovery_cache::normalize_path_key(&req);
            if want.is_empty() {
                continue;
            }
            if let Some((_, real)) = whitelist.iter().find(|(k, _)| k == &want) {
                let real_key = agents::discovery_cache::normalize_path_key(real);
                if seen.insert(real_key) {
                    out.push(real.clone());
                    if out.len() >= 2 {
                        break;
                    }
                }
            }
        }
        if out.is_empty() {
            return Err("所选路径不在当前 Agent 的本机配置白名单中".into());
        }
        Ok(out)
    })
    .await
    .map_err(err)??;

    for target in &validated {
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("open")
                .args(["-R", target])
                .spawn()
                .map_err(err)?;
        }
        #[cfg(target_os = "windows")]
        {
            let p = PathBuf::from(target);
            let mut cmd = std::process::Command::new("explorer");
            cmd.arg(format!("/select,{}", p.display()));
            devpulse_runner::env::quiet_std(&mut cmd);
            cmd.spawn().map_err(err)?;
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let p = PathBuf::from(target);
            let dir = p.parent().unwrap_or(&p);
            std::process::Command::new("xdg-open")
                .arg(dir)
                .spawn()
                .map_err(err)?;
        }
    }
    Ok(validated.len())
}

#[tauri::command]
fn agents_save(st: State<'_, AppState>, config: agents::AgentConfig) -> CmdResult<Vec<agents::AgentConfig>> {
    let res = st.engine.agents_save(config).map_err(err)?;
    st.hub_bridge.wake();
    Ok(res)
}

#[tauri::command]
fn agents_toggle(st: State<'_, AppState>, id: String, enabled: bool) -> CmdResult<Vec<agents::AgentConfig>> {
    let res = st.engine.agents_toggle(&id, enabled).map_err(err)?;
    st.hub_bridge.wake();
    Ok(res)
}

#[tauri::command]
fn agents_remove(st: State<'_, AppState>, id: String) -> CmdResult<Vec<agents::AgentConfig>> {
    let res = st.engine.agents_remove(&id).map_err(err)?;
    st.hub_bridge.wake();
    Ok(res)
}

#[tauri::command]
async fn agents_enable_detected(st: State<'_, AppState>) -> CmdResult<Vec<agents::AgentDiscovery>> {
    let res = st.engine.agents_enable_detected().await.map_err(err)?;
    st.hub_bridge.wake();
    Ok(res)
}

#[tauri::command]
async fn agents_readiness_check(
    st: State<'_, AppState>,
    agent_id: Option<String>,
    refresh: Option<bool>,
) -> CmdResult<agents::AgentReadinessReport> {
    let report = st
        .engine
        .inspect_agent_readiness(agent_id.as_deref(), refresh.unwrap_or(false))
        .await;
    st.hub_bridge.wake();
    Ok(report)
}

#[derive(Clone, Serialize)]
struct AgentProbeStagePayload {
    probe_id: Option<String>,
    agent_id: String,
    current_stage_id: String,
    current_stage_label: String,
    status: String,
    stages: Vec<agents::acp::ProbeStageResult>,
    elapsed_ms: u64,
    cold_start_relaxed: bool,
}

#[derive(Serialize)]
struct AgentProbeLogView {
    log_path: String,
    logs_dir: String,
    content: String,
}

#[tauri::command]
async fn agent_probe(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    agent_id: String,
    probe_id: Option<String>,
    relax_timeout: Option<bool>,
) -> CmdResult<agents::AgentProbe> {
    let pid = probe_id.clone();
    let res = st
        .engine
        .agent_probe_with_progress(&agent_id, relax_timeout.unwrap_or(false), move |ev| {
            let _ = app.emit(
                "dp-agent-probe-stage",
                AgentProbeStagePayload {
                    probe_id: pid.clone(),
                    agent_id: ev.agent_id,
                    current_stage_id: ev.current_stage_id,
                    current_stage_label: ev.current_stage_label,
                    status: ev.status,
                    stages: ev.stages,
                    elapsed_ms: ev.elapsed_ms,
                    cold_start_relaxed: ev.cold_start_relaxed,
                },
            );
        })
        .await
        .map_err(err)?;
    st.hub_bridge.wake();
    Ok(res)
}

#[tauri::command]
fn acp_adaptive_status(st: State<'_, AppState>) -> agents::acp::AcpAdaptiveStatus {
    st.engine.acp_adaptive_status()
}

#[tauri::command]
fn acp_reset_adaptive_defaults(st: State<'_, AppState>) -> CmdResult<agents::acp::AcpAdaptiveStatus> {
    st.engine.acp_reset_adaptive_defaults().map_err(err)
}

#[tauri::command]
async fn open_agent_probe_log_dir(st: State<'_, AppState>) -> CmdResult<String> {
    let dir = agents::probe_logs_dir(&st.engine.data_dir());
    std::fs::create_dir_all(&dir).map_err(err)?;
    let display = devpulse_runner::storage::display_path(&dir);
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&dir)
            .spawn()
            .map_err(err)?;
    }
    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new("explorer");
        cmd.arg(&dir);
        devpulse_runner::env::quiet_std(&mut cmd);
        cmd.spawn().map_err(err)?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&dir)
            .spawn()
            .map_err(err)?;
    }
    Ok(display)
}

#[tauri::command]
async fn read_agent_probe_log(
    st: State<'_, AppState>,
    max_bytes: Option<usize>,
) -> CmdResult<AgentProbeLogView> {
    let data_dir = st.engine.data_dir();
    let logs_dir = devpulse_runner::storage::display_path(&agents::probe_logs_dir(&data_dir));
    let (log_path, content) = tauri::async_runtime::spawn_blocking(move || {
        agents::read_probe_log_tail(&data_dir, max_bytes.unwrap_or(16 * 1024))
    })
    .await
    .map_err(err)??;
    Ok(AgentProbeLogView {
        log_path,
        logs_dir,
        content,
    })
}

#[tauri::command]
async fn agents_check_versions(
    st: State<'_, AppState>,
    agent_id: Option<String>,
) -> CmdResult<Vec<agents::version::AgentVersionInfo>> {
    st.engine.agents_check_versions(agent_id.as_deref()).await.map_err(err)
}

#[tauri::command]
async fn agent_upgrade(st: State<'_, AppState>, agent_id: String) -> CmdResult<agents::version::AgentUpgradeResult> {
    st.engine.agent_upgrade(&agent_id).await.map_err(err)
}

#[tauri::command]
async fn agent_install(st: State<'_, AppState>, agent_id: String) -> CmdResult<agents::version::AgentUpgradeResult> {
    st.engine.agent_install(&agent_id).await.map_err(err)
}

#[tauri::command]
async fn agent_install_command(agent_id: String) -> CmdResult<Option<String>> {
    tauri::async_runtime::spawn_blocking(move || agents::version::install_command(&agent_id)).await.map_err(err)
}

#[tauri::command]
async fn agent_upgrade_when_idle(st: State<'_, AppState>, agent_id: String) -> CmdResult<bool> {
    st.engine.agent_upgrade_when_idle(&agent_id).await.map_err(err)
}

#[tauri::command]
fn agent_upgrade_cancel(st: State<'_, AppState>, agent_id: String) -> bool {
    st.engine.cancel_queued_upgrade(&agent_id)
}

#[tauri::command]
fn agent_upgrades_queued(st: State<'_, AppState>) -> Vec<String> {
    st.engine.queued_agent_upgrades()
}

#[tauri::command]
fn agent_proxy_get(agent_id: String) -> agents::proxy::AgentProxy {
    agents::proxy::get(&agent_id)
}

#[tauri::command]
async fn agent_proxy_save(
    st: State<'_, AppState>,
    agent_id: String,
    proxy: agents::proxy::AgentProxy,
    password: Option<String>,
) -> CmdResult<agents::proxy::AgentProxy> {
    st.engine.agent_proxy_save(&agent_id, proxy, password.as_deref()).await.map_err(err)
}

#[tauri::command]
async fn agent_proxy_test(agent_id: String, proxy: agents::proxy::AgentProxy, password: Option<String>) -> CmdResult<u64> {
    agents::proxy::test(&agent_id, proxy, password.as_deref()).await
}

#[tauri::command]
async fn native_sessions_scan(st: State<'_, AppState>, days: u32) -> CmdResult<Vec<devpulse_runner::history_import::Group>> {
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || devpulse_runner::history_import::scan(&engine, days)).await.map_err(err)?
}

#[tauri::command]
async fn native_sessions_import(
    st: State<'_, AppState>,
    picks: Vec<devpulse_runner::history_import::Pick>,
) -> CmdResult<devpulse_runner::history_import::Outcome> {
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || devpulse_runner::history_import::import(&engine, &picks)).await.map_err(err)?
}

#[tauri::command]
async fn agent_models(st: State<'_, AppState>, agent_id: String, refresh: bool) -> CmdResult<Vec<catalog::ModelInfo>> {
    if agent_id.starts_with("bot:") {
        let cfg = private_bots::agents(&st).into_iter().find(|a|a.id==agent_id).ok_or("Bot 未绑定")?;
        return Ok(cfg.custom_models.into_iter().enumerate().map(|(i,name)| catalog::ModelInfo {
            id:name.clone(), name, description:"子角色".into(), efforts:vec![],default_effort:None, images:false,is_default:i==0
        }).collect());
    }
    st.engine.agent_models(&agent_id, refresh).await.map_err(err)
}

#[tauri::command]
fn get_settings(st: State<'_, AppState>) -> EngineSettings {
    st.engine.settings()
}

#[tauri::command]
fn save_settings(st: State<'_, AppState>, settings: EngineSettings) -> CmdResult<()> {
    st.engine.save_settings(&settings).map_err(err)
}

#[tauri::command]
fn base_prompt() -> &'static str {
    project::BASE_PROMPT
}

#[tauri::command]
fn desktop_frontend_ready(st: State<'_, AppState>) {
    st.frontend_ready.store(true, Ordering::SeqCst);
}

#[tauri::command]
fn get_close_behavior(st: State<'_, AppState>) -> String {
    read_close_behavior(&st).to_string()
}

#[tauri::command]
fn set_close_behavior(st: State<'_, AppState>, behavior: String) -> CmdResult<String> {
    let clean = match behavior.trim() {
        "ask" => "ask",
        "minimize" => "minimize",
        "quit" => "quit",
        _ => return Err("不支持的关闭行为选项".into()),
    };
    store(&st).meta_set(META_CLOSE_BEHAVIOR, Some(clean)).map_err(err)?;
    Ok(clean.to_string())
}

#[derive(Serialize)]
struct DesktopCapabilities {
    os: &'static str,
    tray_ready: bool,
    notifications_enabled: bool,
    aumid_registered: bool,
    autostart: autostart::AutostartState,
    dpi_awareness: &'static str,
    scale_factor: f64,
}

#[tauri::command]
fn desktop_capabilities(app: tauri::AppHandle, st: State<'_, AppState>) -> DesktopCapabilities {
    let scale_factor = app
        .get_webview_window("main")
        .and_then(|w| w.scale_factor().ok())
        .unwrap_or(1.0);
    let dpi_awareness = if cfg!(windows) {
        "PerMonitorV2"
    } else if cfg!(target_os = "macos") {
        "Retina"
    } else {
        "System"
    };
    DesktopCapabilities {
        os: std::env::consts::OS,
        tray_ready: st.tray_ready.load(Ordering::SeqCst),
        notifications_enabled: notify::is_enabled(),
        aumid_registered: notify::is_aumid_registered(),
        autostart: autostart::get_state(),
        dpi_awareness,
        scale_factor,
    }
}

#[tauri::command]
fn get_autostart() -> autostart::AutostartState {
    autostart::get_state()
}

#[tauri::command]
fn set_autostart(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    enabled: bool,
    start_minimized: Option<bool>,
) -> CmdResult<autostart::AutostartState> {
    let state = autostart::set_state(enabled, start_minimized.unwrap_or(true))?;
    if let Some(item) = st.tray_autostart.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = item.set_checked(state.enabled);
    }
    let _ = app.emit("dp-autostart-changed", &state);
    Ok(state)
}

#[tauri::command]
fn onboarding_done(st: State<'_, AppState>) -> CmdResult<bool> {
    store(&st).onboarding_done().map_err(err)
}

#[tauri::command]
fn onboarding_complete(st: State<'_, AppState>) -> CmdResult<()> {
    store(&st).complete_onboarding().map_err(err)
}

#[tauri::command]
fn get_notifications_enabled(st: State<'_, AppState>) -> bool {
    let raw = store(&st).meta_get(META_NOTIFICATIONS_ENABLED).ok().flatten();
    let enabled = raw.as_deref().map(|v| v != "0" && !v.eq_ignore_ascii_case("false")).unwrap_or(true);
    notify::set_enabled(enabled);
    enabled
}

#[tauri::command]
fn set_notifications_enabled(st: State<'_, AppState>, enabled: bool) -> CmdResult<bool> {
    store(&st)
        .meta_set(META_NOTIFICATIONS_ENABLED, Some(if enabled { "1" } else { "0" }))
        .map_err(err)?;
    notify::set_enabled(enabled);
    Ok(enabled)
}

/// `ready`：个人飞书机器人已启用并绑定本人，转发才会真正发出。
#[tauri::command]
fn get_away_feishu(st: State<'_, AppState>, bot: State<'_, feishu::BotHandle>) -> Value {
    let enabled = notify::away_feishu_enabled(&store(&st));
    json!({"enabled": enabled, "ready": bot.can_notify_owner()})
}

#[tauri::command]
fn set_away_feishu(st: State<'_, AppState>, enabled: bool) -> CmdResult<bool> {
    store(&st).meta_set(notify::META_AWAY_FEISHU, Some(if enabled { "1" } else { "0" })).map_err(err)?;
    Ok(enabled)
}

#[tauri::command]
fn notify_test(app: tauri::AppHandle) -> CmdResult<()> {
    notify::send_test_notification(&app)
}

#[tauri::command]
fn confirm_window_close(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    action: String,
    remember: bool,
) -> CmdResult<()> {
    let clean = match action.trim() {
        "minimize" => "minimize",
        "quit" => "quit",
        _ => return Err("未知的关闭动作".into()),
    };
    if remember {
        store(&st).meta_set(META_CLOSE_BEHAVIOR, Some(clean)).map_err(err)?;
    }
    if clean == "minimize" {
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.hide();
        }
    } else {
        st.allow_close.store(true, Ordering::SeqCst);
        app.exit(0);
    }
    Ok(())
}

// ---------------------------------------------------------------- 空间与项目

#[tauri::command]
fn list_spaces(st: State<'_, AppState>) -> CmdResult<Vec<Space>> {
    store(&st).list_spaces().map_err(err)
}

#[tauri::command]
fn list_projects(st: State<'_, AppState>) -> CmdResult<Vec<ProjectView>> {
    store(&st).list_projects().map_err(err)
}

/// 绑定目录或新增项目时立即执行独立工作区预检并写入默认工作区模式。
fn apply_bind_worktree_preflight(
    engine: &Engine,
    project_id: &str,
    root: &std::path::Path,
) -> CmdResult<ProjectView> {
    let preflight = engine.preflight_worktree(root);
    engine
        .store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_project_worktree_preflight(project_id, &preflight)
        .map_err(err)
}

#[tauri::command]
async fn add_project(st: State<'_, AppState>, path: String, space_id: Option<String>) -> CmdResult<ProjectView> {
    let engine = st.engine.clone();
    let auto_scaffold = engine.settings().auto_scaffold_kb;
    tauri::async_runtime::spawn_blocking(move || {
        let p = PathBuf::from(&path);
        if !p.is_dir() {
            return Err(format!("目录不存在：{path}"));
        }
        let root = git::toplevel(&p).unwrap_or(p);
        let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "项目".into());
        let remote = git::remote_url(&root);
        let view = {
            let mut s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
            let target_space = space_id
                .as_deref()
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| s.local_space_id().to_string());
            s.add_project_in_space(&target_space, &name, &root.to_string_lossy(), remote.as_deref())
                .map_err(err)?
        };
        if auto_scaffold {
            let ds = project::docs_state(&root);
            // 项目根或任意子项目已存在 .ai/ 或 docs/ 时不再自动创建骨架
            if !ds.has_kb_dirs {
                let _ = project::scaffold_docs(&root, &name);
            }
        }
        apply_bind_worktree_preflight(&engine, &view.project.id, &root)
    })
    .await
    .map_err(err)?
}

/// 每次扫描取一个新序号；取消或再次扫描都会让旧的那次停下。
static REPO_SCAN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 查找本机 Git 仓库，只在用户点「开始扫描」后调用；结果只返回界面，不落库、不同步。
#[tauri::command]
async fn scan_local_repos(st: State<'_, AppState>, root: Option<String>) -> CmdResult<devpulse_runner::repo_scan::ScanReport> {
    use devpulse_runner::repo_scan;
    use std::sync::atomic::Ordering;
    let run = REPO_SCAN.fetch_add(1, Ordering::SeqCst) + 1;
    let engine = st.engine.clone();
    // 大小写或符号链接写法不同时仍认得是同一目录
    let real = |p: PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    tauri::async_runtime::spawn_blocking(move || {
        let known: std::collections::HashSet<PathBuf> = {
            let s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
            s.list_projects().map_err(err)?.into_iter().filter_map(|p| p.local_path).map(|p| real(PathBuf::from(p))).collect()
        };
        let home = devpulse_runner::env::home_dir();
        let roots = match root {
            Some(r) => vec![PathBuf::from(r)],
            None => {
                let mut roots = home.as_deref().map(repo_scan::default_roots).unwrap_or_default();
                // 已添加项目的同级目录通常还有别的仓库
                roots.extend(known.iter().filter_map(|p| p.parent()).filter(|p| p.parent().is_some() && p.is_dir()).map(PathBuf::from));
                roots
            }
        };
        let mut report = repo_scan::scan(&roots, home.as_deref(), &Default::default(), &|| REPO_SCAN.load(Ordering::SeqCst) != run);
        for r in &mut report.repos {
            r.added = known.contains(&real(PathBuf::from(&r.path)));
        }
        Ok(report)
    })
    .await
    .map_err(err)?
}

#[tauri::command]
fn cancel_repo_scan() {
    REPO_SCAN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

#[tauri::command]
async fn bind_project_path(st: State<'_, AppState>, project_id: String, path: String) -> CmdResult<ProjectView> {
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let p = PathBuf::from(&path);
        if !p.is_dir() {
            return Err(format!("目录不存在：{path}"));
        }
        let root = git::toplevel(&p).unwrap_or(p);
        engine
            .store()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bind_project_checkout(&project_id, &root.to_string_lossy())
            .map_err(err)?;
        apply_bind_worktree_preflight(&engine, &project_id, &root)
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn recheck_project_worktree(st: State<'_, AppState>, project_id: String) -> CmdResult<ProjectView> {
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || engine.recheck_project_worktree(&project_id).map_err(err))
        .await
        .map_err(err)?
}

#[tauri::command]
fn unbind_project_path(st: State<'_, AppState>, project_id: String) -> CmdResult<ProjectView> {
    store(&st).unbind_project_checkout(&project_id).map_err(err)
}

#[tauri::command]
fn remove_project(st: State<'_, AppState>, id: String) -> CmdResult<()> {
    store(&st).remove_project(&id).map_err(err)
}

fn find_project_by_id_or_hub(s: &Store, raw_id: &str) -> Option<ProjectView> {
    let id = raw_id.trim();
    if id.is_empty() {
        return None;
    }
    if let Ok(p) = s.get_project(id) {
        return Some(p);
    }
    let Ok(list) = s.list_projects() else {
        return None;
    };
    let mut matches: Vec<ProjectView> = list
        .into_iter()
        .filter(|p| p.project.hub_project_id.as_deref() == Some(id))
        .collect();
    // 多个空间若映射同一 hub_project_id，优先返回已绑定本机代码目录的那条
    matches.sort_by_key(|p| p.local_path.as_deref().map(str::trim).filter(|x| !x.is_empty()).is_none());
    matches.into_iter().next()
}

fn resolve_project_checkout(s: &Store, id: &str) -> CmdResult<PathBuf> {
    let id = id.trim();
    if id.is_empty() {
        return Err("未指定项目，请先在左上角选择一个已绑定本地代码目录的项目后重试".into());
    }
    let Some(p) = find_project_by_id_or_hub(s, id) else {
        return Err(format!(
            "未找到对应项目（{id}），请刷新项目列表或重新选择已绑定本地代码目录的项目"
        ));
    };
    let Some(raw_path) = p.local_path.as_deref().map(str::trim).filter(|x| !x.is_empty()) else {
        return Err(format!(
            "项目「{}」尚未在本机绑定本地代码目录，请前往「团队管理 → 项目」或「新任务 → 项目」点击「绑定本地目录」后再试",
            p.project.name
        ));
    };
    let path = PathBuf::from(raw_path);
    if !path.is_dir() {
        return Err(format!(
            "项目「{}」绑定的本地代码目录不存在或已被移动（{}），请重新绑定有效的本地代码目录",
            p.project.name, raw_path
        ));
    }
    Ok(path)
}

fn resolve_project_git_repo(s: &Store, id: &str) -> CmdResult<PathBuf> {
    let path = resolve_project_checkout(s, id)?;
    if git::is_repo(&path) {
        return Ok(git::toplevel(&path).unwrap_or(path));
    }
    let name = find_project_by_id_or_hub(s, id)
        .map(|p| p.project.name)
        .unwrap_or_else(|| id.trim().to_string());
    Err(format!(
        "项目「{name}」绑定的本地目录不是有效的 Git 仓库（{}），请检查该目录或重新绑定 Git 仓库目录",
        path.display()
    ))
}

fn project_root(st: &AppState, id: &str) -> CmdResult<PathBuf> {
    resolve_project_checkout(&store(st), id)
}

/// 解析某项目对应的本机路径（可选，免仓库团队项目为 None）与团队共享知识库 / 飞书镜像 / Apifox 叠加层（支持 `env_key` 环境隔离）。
pub(crate) fn kb_context_for_project(
    st: &AppState,
    id: &str,
    extra_project_ids: &[String],
) -> CmdResult<(Option<PathBuf>, Vec<knowledge::KbOverlay>, PathBuf, String)> {
    kb_context_for_project_env(st, id, extra_project_ids, None)
}

pub(crate) fn kb_context_for_project_env(
    st: &AppState,
    id: &str,
    extra_project_ids: &[String],
    env_key: Option<&str>,
) -> CmdResult<(Option<PathBuf>, Vec<knowledge::KbOverlay>, PathBuf, String)> {
    let s = store(st);
    let ctx = knowledge::context_for_project_env(&st.engine.data_dir(), &s, id, extra_project_ids, env_key)?;
    Ok((ctx.local_root, ctx.overlays, ctx.cwd, ctx.project_name))
}

#[tauri::command]
async fn project_docs(
    st: State<'_, AppState>,
    id: String,
    extra_project_ids: Option<Vec<String>>,
    env_key: Option<String>,
) -> CmdResult<project::DocsState> {
    let extras = extra_project_ids.unwrap_or_default();
    let key = kb_cache::normalize_key(&id, &extras, env_key.as_deref());
    if let Some(snap) = st.kb_cache.get_snapshot(&key) {
        return Ok(snap.docs);
    }
    let (local_root, overlays, _, _) = kb_context_for_project_env(&st, &id, &extras, env_key.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || Ok(knowledge::docs_state_with_overlays(local_root.as_deref(), &overlays)))
        .await
        .map_err(err)?
}

#[tauri::command]
async fn read_doc(
    st: State<'_, AppState>,
    id: String,
    path: String,
    extra_project_ids: Option<Vec<String>>,
    env_key: Option<String>,
) -> CmdResult<String> {
    let (local_root, overlays, _, _) =
        kb_context_for_project_env(&st, &id, extra_project_ids.as_deref().unwrap_or(&[]), env_key.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || knowledge::read_doc_with_overlays(local_root.as_deref(), &overlays, &path))
        .await
        .map_err(err)?
}

#[tauri::command]
async fn scaffold_docs(st: State<'_, AppState>, id: String) -> CmdResult<Vec<String>> {
    let name = store(&st).get_project(&id).map_err(err)?.project.name;
    let root = project_root(&st, &id)?;
    let created = tauri::async_runtime::spawn_blocking(move || project::scaffold_docs(&root, &name).map_err(err))
        .await
        .map_err(err)??;
    if !created.is_empty() {
        st.kb_cache.invalidate_project(&id);
    }
    Ok(created)
}

// ---------------------------------------------------------------- 知识库

/// 在阻塞线程里操作项目的 docs/（读文件与调用 git）。
async fn with_docs<T: Send + 'static>(st: &AppState, id: &str, f: impl FnOnce(&std::path::Path) -> CmdResult<T> + Send + 'static) -> CmdResult<T> {
    let root = project_root(st, id)?;
    tauri::async_runtime::spawn_blocking(move || f(&root)).await.map_err(err)?
}

#[tauri::command]
async fn kb_apifox(st: State<'_, AppState>, id: String, project: Option<String>) -> CmdResult<usize> {
    let local_root = store(&st)
        .get_project(&id)
        .map_err(err)?
        .local_path
        .map(PathBuf::from)
        .filter(|p| p.is_dir());
    let count = devpulse_runner::apifox::update_for(local_root.as_deref(), &id, project).await?;
    st.kb_cache.invalidate_project(&id);
    Ok(count)
}

/// 知识库首屏快照：命中内存缓存直接返回；冷启动单次快速扫描后立即返回，
/// 本地关联代码的保鲜度校验与过期重扫按批次在后台异步推进（事件 `dp-kb-progress`）。
#[tauri::command]
async fn kb_snapshot(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    id: String,
    extra_project_ids: Option<Vec<String>>,
    refresh: Option<bool>,
    env_key: Option<String>,
) -> CmdResult<kb_cache::KbSnapshotResponse> {
    let extras = extra_project_ids.unwrap_or_default();
    let key = kb_cache::normalize_key(&id, &extras, env_key.as_deref());
    let force_refresh = refresh.unwrap_or(false);
    let (local_root, overlays, _, _) = kb_context_for_project_env(&st, &id, &key.1, key.2.as_deref())?;

    if let Some(hit) = st.kb_cache.get_snapshot(&key) {
        let expired = devpulse_core::ids::now_ms().saturating_sub(hit.updated_at) > kb_cache::SNAPSHOT_TTL_MS;
        let need_rescan = force_refresh || expired;
        let need_freshness = !hit.freshness_ready;
        let mut refreshing = st.kb_cache.is_refreshing(&key);
        if need_rescan || need_freshness {
            let started = kb_cache::spawn_background_refresh(
                app,
                st.kb_cache.clone(),
                key,
                local_root,
                overlays,
                need_rescan,
                force_refresh,
            );
            refreshing = refreshing || started;
        }
        return Ok(kb_cache::KbSnapshotResponse {
            docs: hit.docs,
            entries: hit.entries,
            cached: true,
            refreshing,
            freshness_ready: hit.freshness_ready,
            processed: hit.processed,
            total: hit.total,
        });
    }

    let root_bg = local_root.clone();
    let overlays_bg = overlays.clone();
    let (docs, entries) = tauri::async_runtime::spawn_blocking(move || {
        knowledge::snapshot_fast_with_overlays(root_bg.as_deref(), &overlays_bg)
    })
    .await
    .map_err(err)?;

    let total = kb_cache::local_freshness_total(local_root.as_ref(), &entries);
    let freshness_ready = total == 0;
    let snap = st.kb_cache.put_snapshot(
        &key,
        docs,
        entries,
        freshness_ready,
        if freshness_ready { total } else { 0 },
        total,
    );
    let refreshing = if !freshness_ready {
        kb_cache::spawn_background_refresh(app, st.kb_cache.clone(), key, local_root, overlays, false, false)
    } else {
        false
    };

    Ok(kb_cache::KbSnapshotResponse {
        docs: snap.docs,
        entries: snap.entries,
        cached: false,
        refreshing,
        freshness_ready: snap.freshness_ready,
        processed: snap.processed,
        total: snap.total,
    })
}

#[tauri::command]
async fn kb_list(
    st: State<'_, AppState>,
    id: String,
    extra_project_ids: Option<Vec<String>>,
    env_key: Option<String>,
) -> CmdResult<Vec<knowledge::Entry>> {
    let extras = extra_project_ids.unwrap_or_default();
    let key = kb_cache::normalize_key(&id, &extras, env_key.as_deref());
    if let Some(snap) = st.kb_cache.get_snapshot(&key)
        && snap.freshness_ready
    {
        return Ok(snap.entries);
    }
    let (local_root, overlays, _, _) = kb_context_for_project_env(&st, &id, &key.1, key.2.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || Ok(knowledge::list_with_overlays(local_root.as_deref(), &overlays)))
        .await
        .map_err(err)?
}

/// 知识库健康度：优先复用内存缓存条目快速统计（避免大项目重复读盘与 git diff），
/// 保鲜度尚未就绪时先返回已有统计并在后台分批推进。
#[tauri::command]
async fn kb_health(app: tauri::AppHandle, st: State<'_, AppState>, id: String, env_key: Option<String>) -> CmdResult<kb_health_stats::KbHealth> {
    let (local_root, overlays, _, _) = kb_context_for_project_env(&st, &id, &[], env_key.as_deref())?;
    let uses = store(&st).kb_doc_uses(&id).map_err(err)?;
    let saved = load_saved_history_ends(&st, &id);
    let limit = st.engine.knowledge_budget().l0_max_tokens;
    let key = kb_cache::normalize_key(&id, &[], env_key.as_deref());

    let snap = match st.kb_cache.get_snapshot(&key) {
        Some(existing) => {
            if let Some(h) = st.kb_cache.get_health(&id, existing.rev) {
                if !existing.freshness_ready {
                    kb_cache::spawn_background_refresh(app, st.kb_cache.clone(), key, local_root, overlays, false, false);
                }
                return Ok(h);
            }
            if !existing.freshness_ready {
                kb_cache::spawn_background_refresh(
                    app.clone(),
                    st.kb_cache.clone(),
                    key.clone(),
                    local_root.clone(),
                    overlays.clone(),
                    false,
                    false,
                );
            }
            existing
        }
        None => {
            let root_bg = local_root.clone();
            let overlays_bg = overlays.clone();
            let (docs, entries) = tauri::async_runtime::spawn_blocking(move || {
                knowledge::snapshot_fast_with_overlays(root_bg.as_deref(), &overlays_bg)
            })
            .await
            .map_err(err)?;
            let total = kb_cache::local_freshness_total(local_root.as_ref(), &entries);
            let freshness_ready = total == 0;
            let s = st.kb_cache.put_snapshot(
                &key,
                docs,
                entries,
                freshness_ready,
                if freshness_ready { total } else { 0 },
                total,
            );
            if !freshness_ready {
                kb_cache::spawn_background_refresh(app, st.kb_cache.clone(), key, local_root.clone(), overlays, false, false);
            }
            s
        }
    };

    let rev = snap.rev;
    let entries = snap.entries;
    let docs_files = snap.docs.files;
    let health = tauri::async_runtime::spawn_blocking(move || {
        let ends = local_root.as_deref().map(|r| saved.unwrap_or_else(|| history::detect_ends(r)));
        Ok::<_, String>(kb_health_stats::compute_from_entries(
            local_root.as_deref(),
            &entries,
            Some(&docs_files),
            ends.as_deref(),
            &uses,
            limit,
        ))
    })
    .await
    .map_err(err)??;

    st.kb_cache.put_health(&id, rev, health.clone());
    Ok(health)
}

#[tauri::command]
async fn kb_search(
    st: State<'_, AppState>,
    id: String,
    query: String,
    extra_project_ids: Option<Vec<String>>,
    env_key: Option<String>,
) -> CmdResult<Vec<knowledge::Hit>> {
    let (local_root, overlays, _, _) =
        kb_context_for_project_env(&st, &id, extra_project_ids.as_deref().unwrap_or(&[]), env_key.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || Ok(knowledge::search_with_overlays(local_root.as_deref(), &overlays, &query)))
        .await
        .map_err(err)?
}

/// 预览 L0–L1 分层预算注入计划与全口径上下文账单（命中 AgentTier × TaskProfile、指令/MCP 估算、原生去重节省、支持手动增删与改档）。
#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn kb_plan(
    st: State<'_, AppState>,
    id: String,
    prompt: String,
    pinned: Option<Vec<String>>,
    excluded: Option<Vec<String>>,
    task_id: Option<String>,
    agent: Option<String>,
    read_only: Option<bool>,
    task_profile: Option<String>,
    has_requirement_link: Option<bool>,
    is_capsule_relay: Option<bool>,
    slot_overrides: Option<std::collections::BTreeMap<String, String>>,
) -> CmdResult<knowledge::KnowledgeManifest> {
    let (local_root, overlays, _, _) = kb_context_for_project(&st, &id, &[])?;
    let budget = st.engine.knowledge_budget();
    let prefs = task_id
        .as_deref()
        .map(|tid| st.engine.task_kb_prefs_get(tid))
        .unwrap_or_default();
    let pinned_list = pinned.unwrap_or(prefs.pinned);
    let excluded_list = excluded.unwrap_or(prefs.excluded);

    let agent_id = agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .or_else(|| {
            st.engine
                .agents_list()
                .into_iter()
                .find(|a| a.enabled)
                .map(|a| a.id)
        })
        .unwrap_or_default();
    let agent_tier = {
        let s = store(&st);
        agents::resolve_config(&s, &agent_id)
            .map(|c| c.effective_explorer_tier())
            .unwrap_or_else(|| agents::default_explorer_tier(&agent_id))
    };
    let effective_tier = if local_root.is_none() {
        agents::ExplorerTier::RepoFree
    } else {
        agent_tier
    };
    let ro = read_only.unwrap_or(false);
    let is_capsule = is_capsule_relay.unwrap_or(false);
    let has_req = has_requirement_link.unwrap_or_else(|| {
        task_id
            .as_deref()
            .and_then(|tid| store(&st).get_task_requirement(tid).ok().flatten())
            .is_some()
    });
    let profile_override = match task_profile.as_deref() {
        Some("auto") | Some("") => None,
        Some(other) => knowledge::TaskProfile::parse(other),
        None => prefs.task_profile,
    };
    let has_overlays = knowledge::has_effective_remote_overlays(local_root.as_deref(), &overlays);
    let kb_mcp_mounted = devpulse_runner::engine::should_mount_kb_mcp(
        effective_tier,
        local_root.is_some(),
        has_overlays,
        is_capsule,
    );
    let mut mcp_mounted = Vec::new();
    if kb_mcp_mounted {
        mcp_mounted.push(devpulse_runner::kb_mcp::KB_MCP_SERVER_NAME.to_string());
    }
    if st.engine.pds().prepare_for_project(Some(&id)).is_some() {
        mcp_mounted.push("pds".to_string());
    }
    if st.engine.grafana().prepare_for_project(Some(&id)).is_some() {
        mcp_mounted.push(devpulse_runner::grafana::GRAFANA_MCP_SERVER_NAME.to_string());
    }
    let phase_tok = if ro {
        knowledge::estimate_tokens(&devpulse_runner::guardrail::format_read_only_phase_prompt(false))
    } else {
        0
    };
    let system_prompt_tokens =
        knowledge::estimate_tokens(&st.engine.instructions_for(Some(&id))) + phase_tok;

    let parsed_native =
        st.engine
            .agent_profile_context(&agent_id, Some(&id), local_root.as_deref(), false);
    let scope_ov = st
        .engine
        .agent_extension_overrides_get()
        .effective_for(&agent_id, Some(&id));
    let effective_mode = scope_ov
        .arbitration_mode
        .as_deref()
        .and_then(agents::dedup::RuleArbitrationMode::parse)
        .unwrap_or_else(|| st.engine.settings().rule_arbitration_mode);
    let mut merged_slots = scope_ov.slot_overrides;
    for (k, v) in prefs.slot_overrides {
        merged_slots.insert(k, v);
    }
    if let Some(extra_slots) = slot_overrides {
        for (k, v) in extra_slots {
            merged_slots.insert(k, v);
        }
    }

    let inj_ctx = knowledge::InjectionContext {
        agent_id,
        agent_tier: effective_tier,
        read_only: ro,
        profile_override,
        has_requirement_link: has_req,
        is_capsule_relay: is_capsule,
        kb_mcp_mounted,
        mcp_mounted,
        system_prompt_tokens,
        native_context: Some(parsed_native),
        arbitration_mode: effective_mode,
        slot_overrides: merged_slots,
        ignored_conflicts: scope_ov.ignored_conflicts,
        ..Default::default()
    };
    tauri::async_runtime::spawn_blocking(move || {
        let plan = knowledge::build_layered_plan_with_context(
            local_root.as_deref(),
            &overlays,
            &prompt,
            budget,
            &inj_ctx,
            &pinned_list,
            &excluded_list,
            &std::collections::HashSet::new(),
        );
        Ok(plan.manifest)
    })
    .await
    .map_err(err)?
}

#[tauri::command]
fn task_kb_prefs_get(st: State<'_, AppState>, task_id: String) -> devpulse_runner::engine::TaskKbPrefs {
    st.engine.task_kb_prefs_get(&task_id)
}

#[tauri::command]
fn task_kb_prefs_set(
    st: State<'_, AppState>,
    task_id: String,
    pinned: Vec<String>,
    excluded: Vec<String>,
    task_profile: Option<String>,
    slot_overrides: Option<std::collections::BTreeMap<String, String>>,
) -> CmdResult<devpulse_runner::engine::TaskKbPrefs> {
    let parsed_profile = task_profile
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "auto")
        .and_then(knowledge::TaskProfile::parse);
    let existing = st.engine.task_kb_prefs_get(&task_id);
    let prefs = devpulse_runner::engine::TaskKbPrefs {
        pinned,
        excluded,
        task_profile: parsed_profile,
        slot_overrides: slot_overrides.unwrap_or(existing.slot_overrides),
    };
    st.engine.task_kb_prefs_set(&task_id, &prefs).map_err(err)?;
    Ok(prefs)
}

#[tauri::command]
async fn kb_create(st: State<'_, AppState>, id: String, category: String, title: String, tags: Vec<String>, covers: Vec<String>, target_root: Option<String>) -> CmdResult<String> {
    let res = with_docs(&st, &id, move |r| knowledge::create_in(r, target_root.as_deref(), &category, &title, &tags, &covers)).await?;
    st.kb_cache.invalidate_project(&id);
    Ok(res)
}

#[tauri::command]
async fn kb_save(st: State<'_, AppState>, id: String, path: String, content: String, expected: String) -> CmdResult<()> {
    with_docs(&st, &id, move |r| knowledge::save(r, &path, &content, &expected)).await?;
    st.kb_cache.invalidate_project(&id);
    Ok(())
}

#[tauri::command]
async fn kb_meta(st: State<'_, AppState>, id: String, path: String, category: String, tags: Vec<String>, covers: Vec<String>) -> CmdResult<()> {
    with_docs(&st, &id, move |r| knowledge::set_meta(r, &path, &category, &tags, &covers)).await?;
    st.kb_cache.invalidate_project(&id);
    Ok(())
}

#[tauri::command]
async fn kb_verify(st: State<'_, AppState>, id: String, path: String) -> CmdResult<()> {
    with_docs(&st, &id, move |r| knowledge::verify(r, &path)).await?;
    st.kb_cache.invalidate_project(&id);
    Ok(())
}

#[derive(Deserialize)]
struct KbQaAskReq {
    project_id: String,
    #[serde(default)]
    extra_project_ids: Vec<String>,
    #[serde(default)]
    env_key: Option<String>,
    agent: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    question: String,
    #[serde(default)]
    focus_path: Option<String>,
    #[serde(default)]
    selected_paths: Option<Vec<String>>,
    #[serde(default)]
    manual_paths: Vec<String>,
    #[serde(default)]
    history: Vec<kb_qa::QaHistoryTurn>,
    #[serde(default)]
    thread_id: Option<String>,
}

#[tauri::command]
async fn kb_qa_agents() -> CmdResult<Vec<kb_qa::QaAgentInfo>> {
    tauri::async_runtime::spawn_blocking(kb_qa::discover_agents).await.map_err(err)
}

#[tauri::command]
async fn kb_qa_preview(
    st: State<'_, AppState>,
    id: String,
    question: String,
    focus_path: Option<String>,
    extra_project_ids: Option<Vec<String>>,
    env_key: Option<String>,
) -> CmdResult<knowledge::QaContext> {
    let (local_root, overlays, _, _) =
        kb_context_for_project_env(&st, &id, extra_project_ids.as_deref().unwrap_or(&[]), env_key.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || {
        Ok(knowledge::retrieve_for_qa_with_overlays(
            local_root.as_deref(),
            &overlays,
            &question,
            focus_path.as_deref(),
            knowledge::QA_AUTO_ATTACH_LIMIT,
        ))
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn kb_qa_ask(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    qa_svc: State<'_, Arc<kb_qa::KbQaService>>,
    req: KbQaAskReq,
) -> CmdResult<kb_qa::KbQaStartResult> {
    let (local_root, overlays, cwd, project_name) =
        kb_context_for_project_env(&st, &req.project_id, &req.extra_project_ids, req.env_key.as_deref())?;
    let emit: kb_qa::QaEmit = Arc::new(move |ev: kb_qa::KbQaEvent| {
        let _ = app.emit("dp-kb-qa", ev);
    });
    qa_svc
        .start(
            kb_qa::KbQaRequest {
                origin: kb_qa::AuxOrigin { purpose: "kb_qa", project_id: Some(req.project_id), task_id: None },
                project_name,
                project_root: cwd,
                local_root,
                overlays,
                agent: req.agent,
                model: req.model,
                effort: req.effort,
                question: req.question,
                focus_path: req.focus_path,
                selected_paths: req.selected_paths,
                manual_paths: req.manual_paths,
                history: req.history,
                thread_id: req.thread_id,
            },
            emit,
        )
        .await
}

#[tauri::command]
async fn kb_qa_stop(qa_svc: State<'_, Arc<kb_qa::KbQaService>>, qa_id: String) -> CmdResult<()> {
    qa_svc.stop(&qa_id).await
}

// ---------------------------------------------------------------- 只读边聊

// ---------------------------------------------------------------- 接力模式

#[tauri::command]
async fn relay_create(st: State<'_, AppState>, input: NewTask, first: DispatchInput, plan: relay::RelayPlan) -> CmdResult<TaskDetail> {
    st.engine.relay_create(input, first, plan).await.map_err(err)
}

#[tauri::command]
async fn relay_start(st: State<'_, AppState>, task_id: String, first: DispatchInput, plan: relay::RelayPlan) -> CmdResult<relay::RelayView> {
    st.engine.relay_start(&task_id, first, plan).await.map_err(err)
}

#[tauri::command]
async fn relay_view(st: State<'_, AppState>, task_id: String) -> CmdResult<Option<relay::RelayView>> {
    st.engine.relay_view(&task_id).await.map_err(err)
}

#[tauri::command]
async fn relay_confirm(st: State<'_, AppState>, task_id: String, decision: relay::RelayDecision) -> CmdResult<relay::RelayView> {
    st.engine.relay_confirm(&task_id, decision).await.map_err(err)
}

#[tauri::command]
async fn relay_run(st: State<'_, AppState>, task_id: String, mode: relay::RelayRunMode, agent: Option<relay::RelayAgent>) -> CmdResult<relay::RelayView> {
    st.engine.relay_run(&task_id, mode, agent).await.map_err(err)
}

#[tauri::command]
async fn relay_set_auto(st: State<'_, AppState>, task_id: String, auto: bool) -> CmdResult<relay::RelayView> {
    st.engine.relay_set_auto(&task_id, auto).await.map_err(err)
}

#[tauri::command]
async fn relay_verify(st: State<'_, AppState>, task_id: String, commands: Option<Vec<String>>) -> CmdResult<relay::RelayView> {
    st.engine.relay_verify(&task_id, commands).await.map_err(err)
}

#[tauri::command]
fn relay_stop_verify(st: State<'_, AppState>, task_id: String) {
    st.engine.relay_stop_verify(&task_id);
}

#[tauri::command]
async fn relay_rollback(st: State<'_, AppState>, task_id: String, ordinal: i64, only_violations: bool) -> CmdResult<relay::RelayView> {
    st.engine.relay_rollback(&task_id, ordinal, only_violations).await.map_err(err)
}

#[tauri::command]
async fn relay_undo_rollback(st: State<'_, AppState>, task_id: String) -> CmdResult<relay::RelayView> {
    st.engine.relay_undo_rollback(&task_id).await.map_err(err)
}

#[tauri::command]
async fn relay_end(st: State<'_, AppState>, task_id: String) -> CmdResult<relay::RelayView> {
    st.engine.relay_end(&task_id).await.map_err(err)
}

#[tauri::command]
fn relay_verify_defaults(st: State<'_, AppState>, project_id: String) -> Vec<String> {
    st.engine.relay_verify_defaults(&project_id)
}

#[tauri::command]
async fn race_create(st: State<'_, AppState>, req: race::CreateRaceRequest) -> CmdResult<race::RaceGroupDetail> {
    st.engine.race_create(req).await.map_err(err)
}

#[tauri::command]
async fn race_detail(st: State<'_, AppState>, race_id: String) -> CmdResult<race::RaceGroupDetail> {
    st.engine.race_detail(&race_id).await.map_err(err)
}

#[tauri::command]
fn race_memberships(st: State<'_, AppState>) -> CmdResult<std::collections::HashMap<String, devpulse_core::store::race::RaceMembership>> {
    st.engine.store().lock().unwrap_or_else(|e| e.into_inner()).race_memberships().map_err(err)
}

#[tauri::command]
async fn race_compare_files(st: State<'_, AppState>, race_id: String) -> CmdResult<Vec<race::RaceFileRow>> {
    let engine = st.engine.clone();
    tokio::task::spawn_blocking(move || engine.race_compare_files(&race_id)).await.map_err(err)?.map_err(err)
}

#[tauri::command]
async fn race_file_diff(st: State<'_, AppState>, race_id: String, task_id: String, path: String) -> CmdResult<String> {
    let engine = st.engine.clone();
    tokio::task::spawn_blocking(move || engine.race_file_diff(&race_id, &task_id, &path)).await.map_err(err)?.map_err(err)
}

#[tauri::command]
async fn race_take_file(st: State<'_, AppState>, race_id: String, from_task: String, to_task: String, path: String) -> CmdResult<()> {
    st.engine.race_take_file(&race_id, &from_task, &to_task, &path).await.map_err(err)
}

#[tauri::command]
async fn race_pick_winner(
    st: State<'_, AppState>,
    race_id: String,
    task_id: String,
    target_branch: Option<String>,
    undo_ref: Option<String>,
) -> CmdResult<race::RaceGroupDetail> {
    st.engine.race_pick_winner(&race_id, &task_id, target_branch, undo_ref).await.map_err(err)
}

#[tauri::command]
async fn race_cleanup_losers(st: State<'_, AppState>, race_id: String) -> CmdResult<race::RaceCleanupReport> {
    st.engine.race_cleanup_losers(&race_id).await.map_err(err)
}

#[tauri::command]
async fn race_undo_merge(st: State<'_, AppState>, race_id: String) -> CmdResult<race::RaceUndoResult> {
    st.engine.race_undo_merge(&race_id).await.map_err(err)
}

#[tauri::command]
fn race_abandon(st: State<'_, AppState>, race_id: String) -> CmdResult<devpulse_core::store::race::RaceGroup> {
    st.engine.race_abandon(&race_id).map_err(err)
}

#[tauri::command]
fn sidechat_list(st: State<'_, AppState>, task_id: String) -> CmdResult<Vec<devpulse_core::store::sidechat::SideChat>> {
    store(&st).list_side_chats(&task_id).map_err(err)
}

#[tauri::command]
fn sidechat_detail(st: State<'_, AppState>, chat_id: String) -> CmdResult<sidechat::SideChatDetail> {
    st.engine.side_chat_detail(&chat_id).map_err(err)
}

#[tauri::command]
async fn sidechat_ask(app: tauri::AppHandle, st: State<'_, AppState>, req: sidechat::SideChatAsk) -> CmdResult<sidechat::SideChatDetail> {
    let emit: sidechat::SideEmit = Arc::new(move |ev| {
        let _ = app.emit("dp-sidechat", ev);
    });
    st.engine.side_chat_ask(req, emit).await.map_err(err)
}

#[tauri::command]
async fn sidechat_stop(st: State<'_, AppState>, chat_id: String) -> CmdResult<()> {
    st.engine.side_chat_stop(&chat_id).await;
    Ok(())
}

#[tauri::command]
async fn sidechat_delete(st: State<'_, AppState>, chat_id: String) -> CmdResult<bool> {
    st.engine.side_chat_delete(&chat_id).await.map_err(err)
}

// ---------------------------------------------------------------- 项目历史（按端时间线与演进总结）

fn history_ends_meta_key(project_id: &str) -> String {
    format!("project_history_ends:{project_id}")
}

pub(crate) fn load_saved_history_ends(st: &AppState, project_id: &str) -> Option<Vec<history::HistoryEnd>> {
    let raw = store(st).meta_get(&history_ends_meta_key(project_id)).ok().flatten()?;
    let parsed: Vec<history::HistoryEnd> = serde_json::from_str(&raw).ok()?;
    (!parsed.is_empty()).then_some(parsed)
}

#[tauri::command]
async fn project_history_ends(st: State<'_, AppState>, id: String) -> CmdResult<history::HistoryEndsConfig> {
    let root = project_root(&st, &id)?;
    let saved = load_saved_history_ends(&st, &id);
    tauri::async_runtime::spawn_blocking(move || {
        let detected = history::detect_ends(&root);
        let dirs = history::list_repo_dirs(&root);
        let (ends, custom) = match saved {
            Some(list) => (list, true),
            None => (detected.clone(), false),
        };
        Ok(history::HistoryEndsConfig {
            ends,
            custom,
            detected,
            dirs,
            milestone_rules: history::milestone_rules(),
        })
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn project_history_save_ends(
    st: State<'_, AppState>,
    id: String,
    ends: Option<Vec<history::HistoryEnd>>,
) -> CmdResult<history::HistoryEndsConfig> {
    let root = project_root(&st, &id)?;
    let key = history_ends_meta_key(&id);
    let saved = match ends {
        Some(raw) => {
            let mut normalized = history::normalize_ends(raw)?;
            for item in &mut normalized {
                item.auto = false;
            }
            let json = serde_json::to_string(&normalized).map_err(err)?;
            store(&st).meta_set(&key, Some(&json)).map_err(err)?;
            Some(normalized)
        }
        None => {
            store(&st).meta_set(&key, None).map_err(err)?;
            None
        }
    };
    tauri::async_runtime::spawn_blocking(move || {
        let detected = history::detect_ends(&root);
        let dirs = history::list_repo_dirs(&root);
        let (ends, custom) = match saved {
            Some(list) => (list, true),
            None => (detected.clone(), false),
        };
        Ok(history::HistoryEndsConfig {
            ends,
            custom,
            detected,
            dirs,
            milestone_rules: history::milestone_rules(),
        })
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn project_history_page(
    st: State<'_, AppState>,
    id: String,
    query: history::HistoryQuery,
) -> CmdResult<history::HistoryPage> {
    let root = project_root(&st, &id)?;
    let saved = load_saved_history_ends(&st, &id);
    tauri::async_runtime::spawn_blocking(move || {
        let ends = saved.unwrap_or_else(|| history::detect_ends(&root));
        history::load_page(&root, &ends, &query)
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn project_history_branches(st: State<'_, AppState>, id: String) -> CmdResult<Vec<git::BranchInfo>> {
    let root = project_root(&st, &id)?;
    tauri::async_runtime::spawn_blocking(move || git::branches(&root).map_err(err))
        .await
        .map_err(err)?
}

#[derive(Deserialize)]
struct HistorySummarizeStartReq {
    project_id: String,
    agent: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    rev: Option<String>,
    #[serde(default)]
    end_id: Option<String>,
    #[serde(default)]
    only_important: bool,
    #[serde(default)]
    max_commits: Option<usize>,
    #[serde(default)]
    title: Option<String>,
}

#[derive(Serialize)]
struct HistorySummarizeStartResult {
    summary_id: String,
    agent: String,
    model: Option<String>,
    commit_count: usize,
    title: String,
}

#[tauri::command]
async fn project_history_summarize_start(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    qa_svc: State<'_, Arc<kb_qa::KbQaService>>,
    req: HistorySummarizeStartReq,
) -> CmdResult<HistorySummarizeStartResult> {
    let project = store(&st).get_project(&req.project_id).map_err(err)?;
    let root = project_root(&st, &req.project_id)?;
    let saved = load_saved_history_ends(&st, &req.project_id);
    let project_name = project.project.name.clone();
    let spec = history::HistorySummarySpec {
        rev: req.rev,
        end_id: req.end_id,
        only_important: req.only_important,
        max_commits: req.max_commits,
        title: req.title,
    };
    let root_for_build = root.clone();
    let (prompt, commit_count, title) = tauri::async_runtime::spawn_blocking(move || {
        let ends = saved.unwrap_or_else(|| history::detect_ends(&root_for_build));
        history::build_summary_prompt(&project_name, &root_for_build, &ends, &spec)
    })
    .await
    .map_err(err)??;

    let emit: kb_qa::QaEmit = Arc::new(move |ev: kb_qa::KbQaEvent| {
        let _ = app.emit("dp-history-summary", ev);
    });
    let agent = req.agent.trim().to_lowercase();
    if agent.is_empty() {
        return Err("请先选择已就绪的 Agent 后再生成演进总结".into());
    }
    let model_out = if agent == "codex" { req.model.clone().filter(|m| !m.trim().is_empty()) } else { None };
    let summary_id = qa_svc
        .start_custom(
            kb_qa::CustomPromptRequest {
                origin: kb_qa::AuxOrigin { purpose: "other", project_id: Some(req.project_id), task_id: None },
                project_root: root,
                agent: agent.clone(),
                model: req.model,
                effort: req.effort,
                system_prompt: history::HISTORY_SUMMARY_SYSTEM_PROMPT.to_string(),
                prompt,
            },
            emit,
        )
        .await?;

    Ok(HistorySummarizeStartResult { summary_id, agent, model: model_out, commit_count, title })
}

#[tauri::command]
async fn project_history_summarize_stop(qa_svc: State<'_, Arc<kb_qa::KbQaService>>, summary_id: String) -> CmdResult<()> {
    qa_svc.stop(&summary_id).await
}

#[derive(Deserialize)]
struct HistoryWriteDocReq {
    project_id: String,
    #[serde(default)]
    target_root: Option<String>,
    #[serde(default)]
    end_id: Option<String>,
    #[serde(default)]
    rev: Option<String>,
    #[serde(default)]
    only_important: bool,
    #[serde(default)]
    max_commits: Option<usize>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    /// 非空时直接写入 Agent/用户生成的 Markdown；为空时免 Agent 确定性生成演进记录并写入。
    #[serde(default)]
    content: Option<String>,
    #[serde(default = "default_true")]
    overwrite: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Serialize)]
struct HistoryWriteDocResult {
    path: String,
    title: String,
    commit_count: Option<usize>,
}

#[tauri::command]
async fn project_history_write_doc(st: State<'_, AppState>, req: HistoryWriteDocReq) -> CmdResult<HistoryWriteDocResult> {
    let project = store(&st).get_project(&req.project_id).map_err(err)?;
    let root = project_root(&st, &req.project_id)?;
    let saved = load_saved_history_ends(&st, &req.project_id);
    let project_name = project.project.name.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        let ends = saved.unwrap_or_else(|| history::detect_ends(&root));
        let (markdown, title, commit_count) = match req.content.filter(|s| !s.trim().is_empty()) {
            Some(body) => {
                let title = req
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{project_name} 项目演进记录"));
                (body, title, None)
            }
            None => {
                let spec = history::HistorySummarySpec {
                    rev: req.rev,
                    end_id: req.end_id.clone(),
                    only_important: req.only_important,
                    max_commits: req.max_commits,
                    title: req.title.clone(),
                };
                let (md, count, t) = history::build_deterministic_evolution_md(&project_name, &root, &ends, &spec)?;
                (md, t, Some(count))
            }
        };

        let mut tags = vec!["项目历史".to_string(), "演进记录".to_string()];
        if let Some(ref eid) = req.end_id
            && let Some(end) = ends.iter().find(|e| e.id == *eid)
            && !tags.contains(&end.name)
        {
            tags.push(end.name.clone());
        }
        for t in req.tags {
            let trimmed = t.trim();
            if !trimmed.is_empty() && !tags.iter().any(|x| x == trimmed) {
                tags.push(trimmed.to_string());
            }
        }

        let slug = req
            .slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| match req.end_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                None | Some(history::FILTER_ALL) => "evolution-all".to_string(),
                Some(history::FILTER_CROSS) => "evolution-cross-end".to_string(),
                Some(history::FILTER_ROOT) => "evolution-root".to_string(),
                Some(eid) => format!("evolution-{eid}"),
            });

        // 严格写入 `guide`（参考文档）分类
        let path = knowledge::write_generated_doc(
            &root,
            req.target_root.as_deref(),
            "guides",
            &slug,
            "guide",
            &title,
            &tags,
            &markdown,
            req.overwrite,
        )?;
        Ok::<_, String>(HistoryWriteDocResult { path, title, commit_count })
    })
    .await
    .map_err(err)??;
    st.kb_cache.invalidate_project(&req.project_id);
    Ok(res)
}

// ---------------------------------------------------------------- 任务 / 派活

/// 全量已启用 Agent 的额度卡片（Codex / Antigravity / Claude Code 等，只读白名单）。
#[tauri::command]
async fn agent_quotas(st: State<'_, AppState>) -> CmdResult<Vec<quota::AgentQuotaCard>> {
    Ok(st.engine.agent_quotas().await)
}

/// 粘贴的图片没有路径，先存进数据目录。
#[tauri::command]
async fn attach_paste(st: State<'_, AppState>, name: String, data: String) -> CmdResult<attach::Attachment> {
    attach::stash(&st.engine.data_dir(), &name, &data)
}

#[tauri::command]
async fn attach_preview(path: String) -> CmdResult<String> {
    tauri::async_runtime::spawn_blocking(move || attach::preview(&path)).await.map_err(err)?
}

#[tauri::command]
fn list_tasks(st: State<'_, AppState>) -> CmdResult<Vec<Task>> {
    store(&st).list_tasks().map_err(err)
}

#[tauri::command]
fn task_briefs(st: State<'_, AppState>) -> CmdResult<Vec<TaskBrief>> {
    let mut briefs = store(&st).task_briefs().map_err(err)?;
    for b in &mut briefs {
        if st.engine.has_desktop_pending_approval_for_task(&b.task_id) {
            b.awaiting_confirmation = true;
        }
    }
    Ok(briefs)
}

#[tauri::command]
fn turn_activity(st: State<'_, AppState>, since: i64) -> CmdResult<Vec<TurnActivity>> {
    store(&st).turn_activity(since).map_err(err)
}

#[derive(Debug, Clone, Serialize)]
struct LocalProjectCommit {
    project_id: String,
    project_name: String,
    hash: String,
    short: String,
    subject: String,
    author: String,
    committed_at: i64,
    is_merge: bool,
    branches: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
struct LocalProjectCommitsMeta {
    project_id: String,
    project_name: String,
    current_branch: Option<String>,
    /// 判定「本人」所用的 Git 身份；仓库可读但为空表示未设置身份。
    identity: Option<String>,
    branches: Vec<String>,
    has_local_repo: bool,
    truncated: bool,
    error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct LocalGitCommitsOverview {
    projects: Vec<LocalProjectCommitsMeta>,
    commits: Vec<LocalProjectCommit>,
    fetched_at: i64,
}

/// 概览「提交」页签：只读扫描当前空间已绑定本机目录的 Git 仓库中本人的提交与分支，绝不入库、不同步、不上传团队。
#[tauri::command]
async fn local_git_commits(
    st: State<'_, AppState>,
    since: i64,
    space_id: Option<String>,
) -> CmdResult<LocalGitCommitsOverview> {
    let projects: Vec<ProjectView> = {
        let s = store(&st);
        let all = s.list_projects().map_err(err)?;
        match space_id.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
            Some(sid) => all.into_iter().filter(|p| p.project.space_id == sid).collect(),
            None => all,
        }
    };

    tauri::async_runtime::spawn_blocking(move || {
        let mut seen_repos = std::collections::HashSet::<PathBuf>::new();
        let mut metas = Vec::with_capacity(projects.len());
        let mut commits = Vec::new();

        for p in projects {
            let pid = p.project.id;
            let pname = p.project.name;
            let Some(raw_path) = p.local_path.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                metas.push(LocalProjectCommitsMeta {
                    project_id: pid,
                    project_name: pname,
                    current_branch: None,
                    identity: None,
                    branches: Vec::new(),
                    has_local_repo: false,
                    truncated: false,
                    error: None,
                });
                continue;
            };

            let dir = PathBuf::from(raw_path);
            if !dir.is_dir() {
                metas.push(LocalProjectCommitsMeta {
                    project_id: pid,
                    project_name: pname,
                    current_branch: None,
                    identity: None,
                    branches: Vec::new(),
                    has_local_repo: false,
                    truncated: false,
                    error: Some("本机目录不存在".into()),
                });
                continue;
            }
            if !git::is_repo(&dir) {
                metas.push(LocalProjectCommitsMeta {
                    project_id: pid,
                    project_name: pname,
                    current_branch: None,
                    identity: None,
                    branches: Vec::new(),
                    has_local_repo: false,
                    truncated: false,
                    error: Some("该目录不是 Git 仓库".into()),
                });
                continue;
            }

            let root = git::toplevel(&dir).unwrap_or(dir);
            let canon = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
            if !seen_repos.insert(canon) {
                continue;
            }

            match git::local_commits_since(&root, since, 1500) {
                Ok(report) => {
                    for c in report.commits {
                        commits.push(LocalProjectCommit {
                            project_id: pid.clone(),
                            project_name: pname.clone(),
                            hash: c.hash,
                            short: c.short,
                            subject: c.subject,
                            author: c.author,
                            committed_at: c.committed_at,
                            is_merge: c.is_merge,
                            branches: c.branches,
                        });
                    }
                    metas.push(LocalProjectCommitsMeta {
                        project_id: pid,
                        project_name: pname,
                        current_branch: report.current_branch,
                        identity: report.identity,
                        branches: report.branches,
                        has_local_repo: true,
                        truncated: report.truncated,
                        error: None,
                    });
                }
                Err(e) => {
                    metas.push(LocalProjectCommitsMeta {
                        project_id: pid,
                        project_name: pname,
                        current_branch: None,
                        identity: None,
                        branches: Vec::new(),
                        has_local_repo: true,
                        truncated: false,
                        error: Some(e.to_string()),
                    });
                }
            }
        }

        commits.sort_by(|a, b| {
            b.committed_at
                .cmp(&a.committed_at)
                .then_with(|| a.project_name.cmp(&b.project_name))
                .then_with(|| a.hash.cmp(&b.hash))
        });

        Ok(LocalGitCommitsOverview {
            projects: metas,
            commits,
            fetched_at: devpulse_core::ids::now_ms(),
        })
    })
    .await
    .map_err(err)?
}

#[tauri::command]
fn task_detail(st: State<'_, AppState>, id: String) -> CmdResult<TaskDetail> {
    let mut detail = store(&st).task_detail(&id).map_err(err)?;
    detail.live_progress = st.engine.live_progress_of(&id);
    detail.live_plan = st.engine.live_plan_of(&id);
    detail.pending_approvals = st.engine.pending_approval_snapshots_for_task(&id);
    Ok(detail)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn create_task(
    st: State<'_, AppState>,
    input: NewTask,
    prompt: String,
    attachments: Option<Vec<String>>,
    model: Option<String>,
    effort: Option<String>,
    read_only: Option<bool>,
    pinned_kb: Option<Vec<String>>,
    excluded_kb: Option<Vec<String>>,
    task_profile: Option<String>,
    slot_overrides: Option<std::collections::BTreeMap<String, String>>,
    security_policy: Option<String>,
    acceptance: Option<devpulse_runner::acceptance::AcceptanceOptions>,
) -> CmdResult<TaskDetail> {
    let agent = input.engine.clone();
    let parsed_profile = task_profile
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "auto")
        .and_then(knowledge::TaskProfile::parse);
    let normalized_policy = security_policy
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let effective_read_only = read_only.unwrap_or(false) || normalized_policy.as_deref() == Some("read_only");
    st.engine
        .create_task(
            input,
            DispatchInput {
                text: prompt,
                attachments: attachments.unwrap_or_default(),
                intent: None,
                agent,
                model,
                effort,
                read_only: effective_read_only,
                pinned_kb,
                excluded_kb,
                task_profile: parsed_profile,
                slot_overrides,
                security_policy: normalized_policy,
                acceptance,
                ..Default::default()
            },
        )
        .await
        .map_err(err)
}

#[tauri::command]
fn task_security_policy_set(
    st: State<'_, AppState>,
    task_id: String,
    policy: Option<String>,
) -> CmdResult<Option<String>> {
    st.engine
        .task_security_policy_set(&task_id, policy.as_deref())
        .map_err(err)
}

#[tauri::command]
async fn dispatch(st: State<'_, AppState>, task_id: String, input: DispatchInput) -> CmdResult<Turn> {
    st.engine.dispatch(&task_id, input).await.map_err(err)
}

/// 桌面端确认只读分析方案，正式进入改代码阶段（同步飞书侧状态）。
#[tauri::command]
async fn task_confirm_execute(
    st: State<'_, AppState>,
    bot: State<'_, feishu::BotHandle>,
    task_id: String,
    prompt: Option<String>,
) -> CmdResult<Turn> {
    bot.mark_task_confirmed_from_desktop(&task_id);
    st.hub_bridge.mark_task_confirmed_from_desktop(&task_id);
    if st.engine.task_security_policy_get(&task_id).as_deref() == Some("read_only") {
        let _ = st.engine.task_security_policy_set(&task_id, None);
    }
    let text = prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("已确认只读分析方案，现在正式进入执行阶段：请按确认方案实施代码修改并完成验证。")
        .to_string();
    st.engine
        .dispatch(
            &task_id,
            DispatchInput {
                text,
                intent: Some("auto".into()),
                read_only: false,
                no_new_items: true,
                ..Default::default()
            },
        )
        .await
        .map_err(err)
}

/// 分叉会话：复制已结束的回合，在基于来源当前提交的新工作区里另起任务。
#[tauri::command]
async fn task_fork(st: State<'_, AppState>, task_id: String) -> CmdResult<TaskDetail> {
    st.engine.fork_task(&task_id).await.map_err(err)
}

#[tauri::command]
fn task_jobs(st: State<'_, AppState>, task_id: String) -> CmdResult<Vec<devpulse_core::store::jobs::TaskJob>> {
    st.engine.jobs_list(&task_id).map_err(err)
}

#[tauri::command]
fn task_highlights_list(
    st: State<'_, AppState>,
    task_id: String,
) -> CmdResult<Vec<devpulse_core::store::highlights::TaskHighlight>> {
    store(&st).list_task_highlights(&task_id).map_err(err)
}

#[tauri::command]
fn task_highlights_add(
    st: State<'_, AppState>,
    input: devpulse_core::store::highlights::NewTaskHighlight,
) -> CmdResult<devpulse_core::store::highlights::TaskHighlight> {
    store(&st).add_task_highlight(input).map_err(err)
}

#[tauri::command]
fn task_highlights_remove(st: State<'_, AppState>, task_id: String, highlight_id: String) -> CmdResult<bool> {
    store(&st).remove_task_highlight(&task_id, &highlight_id).map_err(err)
}

#[tauri::command]
async fn task_job_output(st: State<'_, AppState>, job_id: String) -> CmdResult<devpulse_runner::jobs::JobOutput> {
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || engine.job_output(&job_id).map_err(err)).await.map_err(err)?
}

/// 停止单个作业；不传 `job_id` 时停止该任务的全部运行中作业。
#[tauri::command]
async fn task_job_stop(st: State<'_, AppState>, task_id: String, job_id: Option<String>) -> CmdResult<()> {
    match job_id {
        Some(id) => st.engine.stop_job(&id).await,
        None => st.engine.stop_all_jobs(&task_id).await,
    }
    .map_err(err)
}

/// 触发 L3 结构化摘要压缩：在新上下文中保留五段摘要并重注 L0/L1 核心规范与索引。
#[tauri::command]
async fn compact_task(st: State<'_, AppState>, task_id: String) -> CmdResult<Turn> {
    st.engine.compact_task(&task_id).await.map_err(err)
}

#[tauri::command]
async fn interrupt(
    st: State<'_, AppState>,
    bot: State<'_, feishu::BotHandle>,
    task_id: String,
) -> CmdResult<()> {
    // 由 Engine::interrupt 统一驱动「终止中(冻结计时) -> 子进程回收/超时强制结算 -> 已停止」状态机；
    // 运行中任务由 TaskProgress(stopping) 与终态 TurnUpdated/TaskUpdated 联动 Hub/飞书，
    // 仅当任务已在无在途回合态（如只读待确认）同步结算为 Stopped 时，兜底清理等待确认映射并上报取消。
    let res = st.engine.interrupt(&task_id).await.map_err(err);
    let settled_stopped = store(&st)
        .get_task(&task_id)
        .is_ok_and(|t| t.status == TaskStatus::Stopped);
    if settled_stopped {
        bot.mark_task_stopped_from_desktop(&task_id);
        st.hub_bridge.mark_task_stopped_from_desktop(&task_id);
    }
    res
}

#[tauri::command]
async fn respond_approval(st: State<'_, AppState>, approval_id: String, decision: String) -> CmdResult<()> {
    st.engine.respond_approval(&approval_id, &decision).await.map_err(err)
}

#[tauri::command]
fn pending_approvals(st: State<'_, AppState>) -> Vec<String> {
    st.engine.pending_approvals()
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", tag = "op")]
enum TaskUpdate {
    Rename { title: String },
    Pin { pinned: bool },
    Archive { archived: bool },
    Status { status: TaskStatus },
    Promote { project_id: Option<String> },
}

#[tauri::command]
async fn update_task(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    bot: State<'_, feishu::BotHandle>,
    id: String,
    update: TaskUpdate,
) -> CmdResult<Task> {
    let stopped_now = matches!(update, TaskUpdate::Status { status: TaskStatus::Stopped });
    let t = match update {
        TaskUpdate::Rename { title } => store(&st).rename_task(&id, &title, TitleSource::User),
        TaskUpdate::Pin { pinned } => store(&st).set_task_pinned(&id, pinned),
        TaskUpdate::Archive { archived } => {
            return if archived {
                st.engine.archive_task(&id).await.map(|r| r.task).map_err(err)
            } else {
                st.engine.unarchive_task(&id).await.map(|r| r.task).map_err(err)
            };
        }
        TaskUpdate::Status { status: TaskStatus::Stopped } => {
            // 统一经 Engine::interrupt 驱动终止状态机，避免仅改 tasks.status 造成回合/会话仍 running 的状态分裂
            st.engine.interrupt(&id).await.map_err(err)?;
            let t = store(&st).get_task(&id).map_err(err)?;
            if t.status == TaskStatus::Stopped {
                bot.mark_task_stopped_from_desktop(&id);
                st.hub_bridge.mark_task_stopped_from_desktop(&id);
            }
            return Ok(t);
        }
        TaskUpdate::Status { status } => store(&st).set_task_status(&id, status),
        TaskUpdate::Promote { project_id } => return st.engine.promote_scratch(&id, project_id.as_deref()).await.map_err(err),
    }
    .map_err(err)?;
    if stopped_now {
        bot.mark_task_stopped_from_desktop(&id);
        st.hub_bridge.mark_task_stopped_from_desktop(&id);
    }
    let _ = app.emit("dp-event", EngineEvent::TaskUpdated { task: t.clone() });
    Ok(t)
}

#[tauri::command]
async fn delete_task(
    st: State<'_, AppState>,
    bot: State<'_, feishu::BotHandle>,
    id: String,
) -> CmdResult<Option<String>> {
    bot.mark_task_stopped_from_desktop(&id);
    st.hub_bridge.mark_task_stopped_from_desktop(&id);
    st.engine.delete_task(&id).await.map_err(err)
}

#[tauri::command]
async fn diff_stat(st: State<'_, AppState>, task_id: String) -> CmdResult<Vec<git::FileStat>> {
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || engine.diff_stat(&task_id).map_err(err))
        .await
        .map_err(err)?
}

/// 悬停卡片用：要跑多条 git 命令，放到阻塞线程池，不占主线程。
#[tauri::command]
async fn task_report(st: State<'_, AppState>, id: String) -> CmdResult<git::TaskReport> {
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || engine.task_report(&id).map_err(err)).await.map_err(err)?
}

#[tauri::command]
async fn task_glance(st: State<'_, AppState>, id: String, target_branch: Option<String>) -> CmdResult<Option<git::Glance>> {
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || engine.glance_for_target(&id, target_branch.as_deref()).map_err(err))
        .await
        .map_err(err)?
}

#[tauri::command]
async fn task_set_merge_target(st: State<'_, AppState>, id: String, target_branch: Option<String>) -> CmdResult<()> {
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || engine.set_task_merge_target(&id, target_branch.as_deref()).map_err(err))
        .await
        .map_err(err)?
}

#[tauri::command]
async fn task_git_marks(st: State<'_, AppState>) -> CmdResult<std::collections::BTreeMap<String, git::TaskGitMark>> {
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || engine.task_git_marks().map_err(err)).await.map_err(err)?
}

#[tauri::command]
async fn task_diff_totals(
    st: State<'_, AppState>,
    task_ids: Option<Vec<String>>,
) -> CmdResult<std::collections::BTreeMap<String, devpulse_core::model::DiffLineTotals>> {
    let engine = st.engine.clone();
    let ids = task_ids.unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || engine.task_diff_totals(&ids).map_err(err))
        .await
        .map_err(err)?
}

#[tauri::command]
async fn diff_file(st: State<'_, AppState>, task_id: String, path: String) -> CmdResult<String> {
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || engine.diff_file(&task_id, &path).map_err(err))
        .await
        .map_err(err)?
}

// ---------------------------------------------------------------- Git 面板

/// 解析仓库目标为本机 Git 目录：
/// - `project:<id>` / `hub:<id>` / `hub_project:<id>`：解析本地或团队项目绑定的本地代码目录；
/// - `task:<id>`：解析任务当前工作区目录；
/// - 裸 `<id>`：兼容直接传入项目 ID / 团队 hub_project_id（优先按项目解析，其次按任务解析）。
fn resolve_repo_target(s: &Store, target: &str) -> CmdResult<PathBuf> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("未指定仓库目标，请先选择一个已绑定本地代码目录的项目后重试".into());
    }
    if let Some(id) = trimmed
        .strip_prefix("project:")
        .or_else(|| trimmed.strip_prefix("hub:"))
        .or_else(|| trimmed.strip_prefix("hub_project:"))
    {
        return resolve_project_git_repo(s, id);
    }
    if let Some(id) = trimmed.strip_prefix("task:") {
        let sess = s.current_session(id).map_err(|_| {
            format!("未找到对应任务会话（{id}），请刷新任务列表或切换到项目主仓库查看 Diff")
        })?;
        let Some(cwd) = sess.cwd.as_deref().map(str::trim).filter(|x| !x.is_empty()) else {
            return Err("该任务工作区尚未就绪或已释放，请先恢复工作区或切换到项目主仓库查看 Diff".into());
        };
        let p = PathBuf::from(cwd);
        if !p.is_dir() {
            return Err(format!("任务工作区目录已不存在（{cwd}），请恢复工作区或切换到项目主仓库查看 Diff"));
        }
        return Ok(p);
    }
    // 兼容共享知识库/历史面板等直接传 projectId 或 hub_project_id 的场景
    if find_project_by_id_or_hub(s, trimmed).is_some() {
        return resolve_project_git_repo(s, trimmed);
    }
    if let Ok(sess) = s.current_session(trimmed) {
        if let Some(cwd) = sess.cwd.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
            let p = PathBuf::from(cwd);
            if p.is_dir() {
                return Ok(p);
            }
        }
    }
    Err(format!(
        "无法解析仓库目标（{trimmed}）：未找到对应的本地/团队项目或任务工作区。请确认该项目已在本机「项目 / 团队管理」中绑定本地 Git 代码目录后重试"
    ))
}

/// 目标仓库：`project:<id>`（项目主检出）、`task:<id>`（任务工作区）或兼容直接传入项目 ID。
fn repo_of(st: &AppState, target: &str) -> CmdResult<PathBuf> {
    resolve_repo_target(&store(st), target)
}

#[derive(Serialize)]
struct GitOverview {
    path: String,
    status: git::RepoStatus,
    branches: Vec<git::BranchInfo>,
    commits: Vec<git::CommitInfo>,
}

/// 当前分支名；游离 HEAD 返回短提交号，非 Git 目录返回空。
#[tauri::command]
async fn git_current_branch(st: State<'_, AppState>, target: String) -> CmdResult<Option<String>> {
    let repo = repo_of(&st, &target)?;
    tauri::async_runtime::spawn_blocking(move || {
        git::current_branch(&repo).or_else(|| git::head_commit(&repo).map(|h| h.chars().take(8).collect()))
    })
    .await
    .map_err(err)
}

#[tauri::command]
async fn git_overview(st: State<'_, AppState>, target: String, rev: Option<String>, limit: Option<usize>, sessions: Option<bool>) -> CmdResult<GitOverview> {
    let repo = repo_of(&st, &target)?;
    tauri::async_runtime::spawn_blocking(move || -> CmdResult<GitOverview> {
        if !git::is_repo(&repo) {
            return Err("该目录不是 git 仓库".into());
        }
        Ok(GitOverview {
            path: repo.to_string_lossy().into_owned(),
            status: git::status(&repo).map_err(err)?,
            branches: git::branches(&repo).map_err(err)?,
            commits: git::log(&repo, rev.as_deref(), limit.unwrap_or(300), sessions.unwrap_or(false)).map_err(err)?,
        })
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn git_pre_merge_check(
    st: State<'_, AppState>,
    target: String,
    branch: String,
    target_branch: Option<String>,
) -> CmdResult<Vec<project::HookFinding>> {
    let repo = repo_of(&st, &target)?;
    let settings = st.engine.settings();
    let project_id = target
        .trim()
        .strip_prefix("project:")
        .or_else(|| target.trim().strip_prefix("hub:"))
        .or_else(|| target.trim().strip_prefix("hub_project:"))
        .map(str::to_string);
    let drift_findings = if let Some(pid) = project_id.as_deref() {
        let s = store(&st);
        drift::pre_merge_drift_findings(&s, &settings, pid, &repo, &branch, target_branch.as_deref())
    } else {
        Vec::new()
    };
    let plugin_gate_findings = st
        .engine
        .plugins()
        .run_gate_hooks("before_merge", project_id.as_deref(), &repo, &[], &branch)
        .await;
    tauri::async_runtime::spawn_blocking(move || {
        git::ensure_source_clean(&repo, &branch).map_err(err)?;
        let mut findings = project::pre_merge_check_into(&repo, &branch, target_branch.as_deref());
        findings.extend(drift_findings);
        for pf in plugin_gate_findings {
            findings.push(project::HookFinding {
                level: pf.level,
                rule: format!("plugin:{}", pf.plugin),
                message: pf.message,
            });
        }
        Ok(findings)
    }).await.map_err(err)?
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", tag = "op")]
enum GitOp {
    Fetch,
    Pull,
    Push { branch: Option<String> },
    Checkout { branch: String },
    Merge { branch: String, message: Option<String>, target_branch: Option<String> },
    MergeAbort,
    Undo { undo_ref: String },
    Commit { message: String },
    CreateBranch { name: String, from: Option<String> },
    DeleteBranch { branch: String, #[serde(default)] force: bool },
}

#[tauri::command]
async fn git_op(st: State<'_, AppState>, target: String, op: GitOp) -> CmdResult<git::OpResult> {
    let repo = repo_of(&st, &target)?;
    let settings = st.engine.settings();
    let mut op = op;
    // 管理员开启偏离强制阻断策略时，在执行 commit / merge 前做后端硬门禁兜底
    match &mut op {
        GitOp::Commit { message } => {
            let s = store(&st);
            drift::enforce_mandatory_gate(&s, &settings, &target, &repo, "pre_commit", Some(message), None)?;
            drop(s);
            if let Ok(ctx) = resolve_target_context(&st, &target)
                && let Some(co) = ctx.co_author
            {
                *message = coauthor::append_co_authored_by(message, &co.trailer);
            }
        }
        GitOp::Merge { branch, message, target_branch } => {
            let s = store(&st);
            drift::enforce_mandatory_gate_with_target(
                &s,
                &settings,
                &target,
                &repo,
                "pre_merge",
                message.as_deref(),
                Some(branch),
                target_branch.as_deref(),
            )?;
        }
        _ => {}
    }
    tauri::async_runtime::spawn_blocking(move || {
        match op {
            GitOp::Fetch => git::fetch(&repo),
            GitOp::Pull => git::pull(&repo),
            GitOp::Push { branch } => git::push(&repo, branch.as_deref()),
            GitOp::Checkout { branch } => git::checkout(&repo, &branch),
            GitOp::Merge { branch, message, target_branch } => {
                git::merge_into(&repo, &branch, target_branch.as_deref(), message.as_deref())
            }
            GitOp::MergeAbort => git::merge_abort(&repo),
            GitOp::Undo { undo_ref } => git::undo_to(&repo, &undo_ref),
            GitOp::Commit { message } => git::commit_all(&repo, &message),
            GitOp::CreateBranch { name, from } => git::create_branch(&repo, &name, from.as_deref()),
            GitOp::DeleteBranch { branch, force } => git::delete_branch(&repo, &branch, force),
        }
        .map_err(err)
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn git_commit_diff(st: State<'_, AppState>, target: String, hash: String) -> CmdResult<String> {
    let repo = repo_of(&st, &target)?;
    let hash = hash.trim().to_string();
    if hash.is_empty() || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("提交哈希格式无效（{hash}），请刷新项目历史后重试"));
    }
    tauri::async_runtime::spawn_blocking(move || {
        git::run(&repo, &["show", "--stat", "--patch", "--format=%H%n%an <%ae>%n%ci%n%n%B", &hash]).map_err(|e| {
            let msg = e.to_string();
            if msg.contains("bad object") || msg.contains("unknown revision") {
                format!(
                    "在本地仓库（{}）中未找到提交 {hash}，请先在项目目录执行 git fetch / 拉取最新代码后重试（{msg}）",
                    repo.display()
                )
            } else {
                format!("读取提交 {hash} 的 Diff 失败（目录：{}）：{msg}", repo.display())
            }
        })
    })
    .await
    .map_err(err)?
}

// ---------------------------------------------------------------- 一键提交流程与双轨 Git 钩子

struct TargetContext {
    repo: PathBuf,
    project_id: Option<String>,
    project_name: String,
    task_id: Option<String>,
    task_title: Option<String>,
    co_author: Option<coauthor::ResolvedCoAuthor>,
    enforced_by_team: bool,
    custom_ends: Option<Vec<history::HistoryEnd>>,
}

/// 从任务最新会话与最近回合用量中解析当前执行 Agent 对应的 `Co-authored-by` 署名。
fn resolve_task_coauthor(
    s: &Store,
    settings: &EngineSettings,
    task_id: &str,
) -> Option<coauthor::ResolvedCoAuthor> {
    let detail = s.task_detail(task_id).ok()?;
    let sess = detail.sessions.last()?;
    let agent_id = sess.engine.trim();
    if agent_id.is_empty() {
        return None;
    }
    let usage_by_turn: std::collections::HashMap<&str, Option<&str>> = detail
        .usage
        .iter()
        .map(|u| (u.turn_id.as_str(), u.model.as_deref().map(str::trim).filter(|m| !m.is_empty())))
        .collect();
    let recorded_model = detail
        .turns
        .iter()
        .rev()
        .filter(|t| t.session_id == sess.id)
        .find_map(|t| usage_by_turn.get(t.id.as_str()).copied().flatten())
        .map(str::to_string);
    let agent_cfg = agents::resolve_config(s, agent_id);
    let model = recorded_model
        .or_else(|| agent_cfg.as_ref().and_then(|c| c.default_model.clone()))
        .or_else(|| {
            // 全局模型只属于 Codex
            if agent_id == "codex" {
                settings.model.clone()
            } else {
                None
            }
        });
    let fallback_name = agent_cfg.as_ref().map(|c| c.name.as_str());
    Some(coauthor::resolve(s, agent_id, model.as_deref(), fallback_name))
}

fn resolve_target_context(st: &AppState, target: &str) -> CmdResult<TargetContext> {
    let settings = st.engine.settings();
    let s = store(st);
    let repo = resolve_repo_target(&s, target)?;
    let trimmed = target.trim();
    let mut project_id: Option<String> = None;
    let mut project_name = repo
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "项目".into());
    let mut task_id: Option<String> = None;
    let mut task_title: Option<String> = None;
    let mut space_id: Option<String> = None;
    let mut co_author: Option<coauthor::ResolvedCoAuthor> = None;

    if let Some(tid) = trimmed.strip_prefix("task:") {
        task_id = Some(tid.to_string());
        co_author = resolve_task_coauthor(&s, &settings, tid);
        if let Ok(detail) = s.task_detail(tid) {
            task_title = Some(detail.task.title.clone());
            space_id = Some(detail.task.space_id.clone());
            if let Some(pid) = detail.task.project_id.as_deref()
                && let Some(p) = find_project_by_id_or_hub(&s, pid)
            {
                project_id = Some(p.project.id.clone());
                project_name = p.project.name.clone();
                space_id = Some(p.project.space_id.clone());
            }
        }
    } else {
        let raw_pid = trimmed
            .strip_prefix("project:")
            .or_else(|| trimmed.strip_prefix("hub:"))
            .or_else(|| trimmed.strip_prefix("hub_project:"))
            .unwrap_or(trimmed);
        if let Some(p) = find_project_by_id_or_hub(&s, raw_pid) {
            project_id = Some(p.project.id.clone());
            project_name = p.project.name.clone();
            space_id = Some(p.project.space_id.clone());
            // 从「代码与分支」页在任务分支上一键提交时，同样自动关联对应任务的执行 Agent 署名
            if let Some(branch) = git::current_branch(&repo)
                && let Ok(Some(branch_tid)) = s.find_task_by_project_branch(&p.project.id, &branch)
            {
                co_author = resolve_task_coauthor(&s, &settings, &branch_tid);
            }
        }
    }

    let mut enforced_by_team = space_id
        .as_deref()
        .is_some_and(|sid| st.hub.is_commit_hook_enforced(&s, sid));
    if !enforced_by_team && let Ok(all_projects) = s.list_projects() {
        let target_norm = norm_hook_path(&repo);
        let group_target = project_id
            .as_deref()
            .and_then(|pid| all_projects.iter().find(|p| p.project.id == pid))
            .and_then(|p| p.group_id.clone());
        enforced_by_team = all_projects.iter().any(|p| {
            let same_dir = p
                .local_path
                .as_deref()
                .map(std::path::Path::new)
                .is_some_and(|lp| norm_hook_path(lp) == target_norm);
            let same_group = group_target.as_deref() == Some(p.project.id.as_str())
                || (project_id.is_some() && p.group_id == project_id);
            (same_dir || same_group) && st.hub.is_commit_hook_enforced(&s, &p.project.space_id)
        });
    }
    let custom_ends = project_id
        .as_deref()
        .and_then(|pid| {
            let raw = s.meta_get(&history_ends_meta_key(pid)).ok().flatten()?;
            let parsed: Vec<history::HistoryEnd> = serde_json::from_str(&raw).ok()?;
            (!parsed.is_empty()).then_some(parsed)
        });

    Ok(TargetContext {
        repo,
        project_id,
        project_name,
        task_id,
        task_title,
        co_author,
        enforced_by_team,
        custom_ends,
    })
}

#[derive(Serialize)]
struct CommitPreparePayload {
    #[serde(flatten)]
    preview: commit_flow::CommitPreview,
    project_id: Option<String>,
    co_author: Option<coauthor::ResolvedCoAuthor>,
    enforced_by_team: bool,
    hook_status: hooks::HookStatus,
}

#[tauri::command]
async fn git_commit_prepare(
    st: State<'_, AppState>,
    target: String,
    task_title: Option<String>,
    selected_paths: Option<Vec<String>>,
) -> CmdResult<CommitPreparePayload> {
    let ctx = resolve_target_context(&st, &target)?;
    let title = task_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(ctx.task_title);
    let project_id = ctx.project_id;
    let co_author = ctx.co_author;
    let enforced_by_team = ctx.enforced_by_team;
    tauri::async_runtime::spawn_blocking(move || {
        let preview = commit_flow::prepare_commit(
            &ctx.repo,
            &ctx.project_name,
            title.as_deref(),
            ctx.custom_ends.as_deref(),
            selected_paths.as_deref(),
        )?;
        let hook_status = hooks::inspect_hook(&ctx.repo, enforced_by_team)?;
        Ok(CommitPreparePayload {
            preview,
            project_id,
            co_author,
            enforced_by_team,
            hook_status,
        })
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn git_commit_execute(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    target: String,
    mut req: commit_flow::ExecuteCommitReq,
) -> CmdResult<commit_flow::ExecuteCommitResult> {
    let ctx = resolve_target_context(&st, &target)?;
    // 管理员开启偏离强制阻断策略时，一键提交流程同样受后端硬门禁约束
    {
        let settings = st.engine.settings();
        let s = store(&st);
        drift::enforce_mandatory_gate(
            &s,
            &settings,
            &target,
            &ctx.repo,
            "pre_commit",
            Some(&req.message),
            None,
        )?;
    }
    let gate_findings = st
        .engine
        .plugins()
        .run_gate_hooks(
            "before_commit",
            ctx.project_id.as_deref(),
            &ctx.repo,
            &req.selected_paths,
            &req.message,
        )
        .await;
    if let Some(blocked) = gate_findings.iter().find(|f| f.level == "block") {
        return Err(format!("插件门禁拦截（{}）：{}", blocked.plugin, blocked.message));
    }
    if ctx.enforced_by_team {
        // 团队管理员设强制时，成员通过一键提交也必须生成变更记录
        req.generate_changelog = true;
    }
    if req.task_title.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none() {
        req.task_title = ctx.task_title;
    }
    if req.append_co_author
        && req
            .co_author_trailer
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .is_none()
    {
        req.co_author_trailer = ctx.co_author.as_ref().map(|c| c.trailer.clone());
    }
    let project_id = ctx.project_id.clone();
    let task_id = ctx.task_id.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        commit_flow::execute_commit(
            &ctx.repo,
            &ctx.project_name,
            ctx.custom_ends.as_deref(),
            req,
        )
    })
    .await
    .map_err(err)??;

    if res.kb_refreshed {
        if let Some(ref pid) = project_id {
            st.kb_cache.invalidate_project(pid);
        } else {
            st.kb_cache.invalidate_all();
        }
        let _ = app.emit(
            "dp-kb-updated",
            json!({
                "project_id": project_id,
                "changelog_path": res.changelog_path,
                "scaffolded_files": res.scaffolded_files,
            }),
        );
    }
    if let Some(tid) = task_id {
        let _ = app.emit(
            "dp-event",
            EngineEvent::DiffUpdated {
                task_id: tid,
                turn_id: String::new(),
            },
        );
    }
    Ok(res)
}

#[tauri::command]
async fn git_commit_execute_batch(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    target: String,
    mut req: commit_flow::ExecuteCommitBatchReq,
) -> CmdResult<commit_flow::ExecuteCommitBatchResult> {
    let ctx = resolve_target_context(&st, &target)?;
    if req.batches.is_empty() {
        return Err("请至少勾选一个要提交的模块批次".into());
    }
    {
        let settings = st.engine.settings();
        let s = store(&st);
        let summary = req
            .batches
            .iter()
            .map(|b| b.message.trim())
            .filter(|m| !m.is_empty())
            .collect::<Vec<_>>()
            .join(" / ");
        drift::enforce_mandatory_gate(
            &s,
            &settings,
            &target,
            &ctx.repo,
            "pre_commit",
            (!summary.is_empty()).then_some(summary.as_str()),
            None,
        )?;
    }
    for batch in &mut req.batches {
        if ctx.enforced_by_team {
            batch.generate_changelog = true;
        }
        if batch.task_title.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_none() {
            batch.task_title = ctx.task_title.clone();
        }
        if batch.append_co_author
            && batch
                .co_author_trailer
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_none()
        {
            batch.co_author_trailer = ctx.co_author.as_ref().map(|c| c.trailer.clone());
        }
    }
    let project_id = ctx.project_id.clone();
    let task_id = ctx.task_id.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        commit_flow::execute_commit_batches(
            &ctx.repo,
            &ctx.project_name,
            ctx.custom_ends.as_deref(),
            req,
        )
    })
    .await
    .map_err(err)??;

    if res.kb_refreshed {
        if let Some(ref pid) = project_id {
            st.kb_cache.invalidate_project(pid);
        } else {
            st.kb_cache.invalidate_all();
        }
        let last_cl = res.committed.iter().rev().find_map(|c| c.changelog_path.clone());
        let scaffolded: Vec<String> = res
            .committed
            .iter()
            .flat_map(|c| c.scaffolded_files.iter().cloned())
            .collect();
        let _ = app.emit(
            "dp-kb-updated",
            json!({
                "project_id": project_id,
                "changelog_path": last_cl,
                "scaffolded_files": scaffolded,
            }),
        );
    }
    if let Some(tid) = task_id {
        let _ = app.emit(
            "dp-event",
            EngineEvent::DiffUpdated {
                task_id: tid,
                turn_id: String::new(),
            },
        );
    }
    Ok(res)
}

#[tauri::command]
async fn git_workspace_split_check(
    st: State<'_, AppState>,
    target: String,
) -> CmdResult<commit_flow::CommitSplitAdvice> {
    let ctx = resolve_target_context(&st, &target)?;
    tauri::async_runtime::spawn_blocking(move || {
        commit_flow::inspect_workspace_split(&ctx.repo, ctx.custom_ends.as_deref())
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn git_working_diff_file(st: State<'_, AppState>, target: String, path: String) -> CmdResult<String> {
    let repo = repo_of(&st, &target)?;
    tauri::async_runtime::spawn_blocking(move || git::working_diff_file(&repo, &path).map_err(err))
        .await
        .map_err(err)?
}

#[tauri::command]
async fn git_push_info(
    st: State<'_, AppState>,
    target: String,
    branch: Option<String>,
) -> CmdResult<git::PushTargetInfo> {
    let repo = repo_of(&st, &target)?;
    tauri::async_runtime::spawn_blocking(move || git::push_target_info(&repo, branch.as_deref()).map_err(err))
        .await
        .map_err(err)?
}

#[tauri::command]
async fn git_safe_push(
    st: State<'_, AppState>,
    target: String,
    remote: Option<String>,
    branch: Option<String>,
) -> CmdResult<git::OpResult> {
    let repo = repo_of(&st, &target)?;
    tauri::async_runtime::spawn_blocking(move || {
        git::safe_push(&repo, remote.as_deref(), branch.as_deref()).map_err(err)
    })
    .await
    .map_err(err)?
}

#[derive(Serialize)]
struct ProjectHookStatus {
    project_id: String,
    project_name: String,
    space_id: String,
    space_name: String,
    is_team: bool,
    badges: Vec<String>,
    member_project_ids: Vec<String>,
    local_path: String,
    status: hooks::HookStatus,
}

#[derive(Debug, Clone)]
struct HookCandidate {
    project_id: String,
    project_name: String,
    group_id: Option<String>,
    hub_project_id: Option<String>,
    space_id: String,
    space_name: String,
    is_team: bool,
    local_path: Option<PathBuf>,
    enforced: bool,
}

#[derive(Debug, Clone)]
struct DedupedHookCandidate {
    project_id: String,
    project_name: String,
    space_id: String,
    space_name: String,
    is_team: bool,
    badges: Vec<String>,
    member_project_ids: Vec<String>,
    local_path: PathBuf,
    enforced: bool,
}

fn norm_hook_path(p: &std::path::Path) -> String {
    let raw = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let s = storage::strip_verbatim_prefix(&raw.to_string_lossy());
    let s = s.trim().replace('\\', "/");
    let s = s.trim_end_matches('/');
    if s.as_bytes().get(1) == Some(&b':') {
        s.to_lowercase()
    } else {
        s.to_string()
    }
}

/// 与前端 `groupProjects` / `projectBadges` 保持一致的同项目/同目录去重：
/// 同一本地目录或同一 `group_id` 的个人与团队登记合并为一条，优先使用团队名称与徽标，
/// 且只要任一关联团队空间开启强制策略，合并后的条目即继承强制保护。
fn dedupe_hook_candidates(all: Vec<HookCandidate>) -> Vec<DedupedHookCandidate> {
    let by_id: std::collections::HashMap<String, HookCandidate> =
        all.iter().cloned().map(|c| (c.project_id.clone(), c)).collect();

    let with_dir: Vec<HookCandidate> = all.into_iter().filter(|c| c.local_path.is_some()).collect();
    let mut groups: Vec<Vec<HookCandidate>> = Vec::new();
    let mut path_to_group: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut key_to_group: std::collections::HashMap<String, usize> = std::collections::HashMap::new();

    for c in with_dir {
        let norm = norm_hook_path(c.local_path.as_deref().unwrap());
        let gkey = c
            .group_id
            .as_deref()
            .filter(|gid| by_id.contains_key(*gid))
            .unwrap_or(&c.project_id)
            .to_string();
        let existing = path_to_group.get(&norm).copied().or_else(|| key_to_group.get(&gkey).copied());
        let idx = match existing {
            Some(i) => i,
            None => {
                groups.push(Vec::new());
                groups.len() - 1
            }
        };
        path_to_group.insert(norm, idx);
        key_to_group.insert(gkey, idx);
        key_to_group.insert(c.project_id.clone(), idx);
        groups[idx].push(c);
    }

    groups
        .into_iter()
        .map(|members| {
            // 若个人侧通过 group_id 关联到无本地路径的团队项目，也纳入名称、徽标与强制策略判定
            let linked_team = members
                .iter()
                .find_map(|m| m.group_id.as_deref().and_then(|gid| by_id.get(gid)))
                .filter(|t| !members.iter().any(|m| m.project_id == t.project_id));
            let team_member = members
                .iter()
                .find(|m| m.is_team || m.hub_project_id.is_some());
            // 优先使用有本地目录的团队成员作为操作主项；否则使用首个有目录成员
            let main = team_member.unwrap_or(&members[0]);
            let label_src = team_member.or(linked_team).unwrap_or(main);
            let is_team = team_member.is_some() || linked_team.is_some_and(|t| t.is_team || t.hub_project_id.is_some());
            let enforced = members.iter().any(|m| m.enforced) || linked_team.is_some_and(|t| t.enforced);
            let mut member_project_ids: Vec<String> = members.iter().map(|m| m.project_id.clone()).collect();
            if let Some(t) = linked_team {
                member_project_ids.push(t.project_id.clone());
            }
            let mut badges = vec!["本地".to_string()];
            if is_team {
                badges.push("团队".to_string());
            }
            DedupedHookCandidate {
                project_id: main.project_id.clone(),
                project_name: label_src.project_name.clone(),
                space_id: label_src.space_id.clone(),
                space_name: label_src.space_name.clone(),
                is_team,
                badges,
                member_project_ids,
                local_path: main.local_path.clone().unwrap(),
                enforced,
            }
        })
        .collect()
}

#[tauri::command]
async fn git_hook_set(st: State<'_, AppState>, project_id: String, enabled: bool) -> CmdResult<hooks::HookStatus> {
    let ctx = resolve_target_context(&st, &format!("project:{project_id}"))?;
    let exe = std::env::current_exe().ok();
    tauri::async_runtime::spawn_blocking(move || {
        if enabled {
            hooks::install_pre_commit_hook(&ctx.repo, exe.as_deref(), ctx.enforced_by_team)
        } else {
            hooks::uninstall_pre_commit_hook(&ctx.repo, ctx.enforced_by_team)
        }
    })
    .await
    .map_err(err)?
}

#[tauri::command]
async fn git_hook_list_all(st: State<'_, AppState>) -> CmdResult<Vec<ProjectHookStatus>> {
    let items: Vec<DedupedHookCandidate> = {
        let s = store(&st);
        let spaces = s.list_spaces().unwrap_or_default();
        let projects = s.list_projects().map_err(err)?;
        let candidates: Vec<HookCandidate> = projects
            .into_iter()
            .map(|p| {
                let path = p
                    .local_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .map(PathBuf::from)
                    .filter(|d| d.is_dir());
                let sp = spaces.iter().find(|x| x.id == p.project.space_id);
                let is_team = sp.is_some_and(|x| x.kind == SpaceKind::Team);
                let space_name = sp.map(|x| x.name.clone()).unwrap_or_else(|| "个人空间".into());
                let enforced = st.hub.is_commit_hook_enforced(&s, &p.project.space_id);
                HookCandidate {
                    project_id: p.project.id,
                    project_name: p.project.name,
                    group_id: p.group_id,
                    hub_project_id: p.project.hub_project_id,
                    space_id: p.project.space_id,
                    space_name,
                    is_team,
                    local_path: path,
                    enforced,
                }
            })
            .collect();
        dedupe_hook_candidates(candidates)
    };

    tauri::async_runtime::spawn_blocking(move || {
        let mut out = Vec::new();
        for item in items {
            if !git::is_repo(&item.local_path) {
                continue;
            }
            if let Ok(status) = hooks::inspect_hook(&item.local_path, item.enforced) {
                out.push(ProjectHookStatus {
                    project_id: item.project_id,
                    project_name: item.project_name,
                    space_id: item.space_id,
                    space_name: item.space_name,
                    is_team: item.is_team,
                    badges: item.badges,
                    member_project_ids: item.member_project_ids,
                    local_path: item.local_path.to_string_lossy().into_owned(),
                    status,
                });
            }
        }
        Ok(out)
    })
    .await
    .map_err(err)?
}

// ---------------------------------------------------------------- 团队中心（hub 多中心连接池）

#[tauri::command]
fn hub_spaces(st: State<'_, AppState>) -> Vec<hub::HubSpaceState> {
    st.hub.list_spaces(&store(&st))
}

#[tauri::command]
fn hub_stream_status(st: State<'_, AppState>) -> Vec<hub::HubStreamStatus> {
    st.hub_streams.statuses()
}

#[tauri::command]
async fn hub_kb_pull(
    st: State<'_, AppState>,
    space_id: String,
    hub_project_id: Option<String>,
    env_key: Option<String>,
) -> CmdResult<Value> {
    let res = st
        .hub
        .pull_space_kb(&st.engine, &space_id, hub_project_id.as_deref(), env_key.as_deref())
        .await?;
    if res.get("changed").and_then(Value::as_u64).unwrap_or(0) > 0 {
        st.kb_cache.invalidate_all();
    }
    Ok(res)
}

#[tauri::command]
async fn hub_kb_push(
    st: State<'_, AppState>,
    project_id: String,
    env_key: Option<String>,
    force_reset: Option<bool>,
) -> CmdResult<Value> {
    let res = st
        .hub
        .push_project_kb(&st.engine, &project_id, env_key.as_deref(), force_reset.unwrap_or(false))
        .await?;
    st.kb_cache.invalidate_project(&project_id);
    Ok(res)
}

#[tauri::command]
async fn hub_project_envs_guess(st: State<'_, AppState>, project_id: String) -> CmdResult<Value> {
    st.hub.guess_project_envs(&st.engine, &project_id).await
}

#[tauri::command]
async fn hub_project_local_branches(st: State<'_, AppState>, project_id: String) -> CmdResult<Vec<String>> {
    let root = project_root(&st, &project_id)?;
    tauri::async_runtime::spawn_blocking(move || git::list_remote_branches(&root).map_err(err))
        .await
        .map_err(err)?
}

#[tauri::command]
fn hub_state(st: State<'_, AppState>, space_id: Option<String>) -> hub::HubState {
    st.hub.state_for(&store(&st), space_id.as_deref())
}

#[tauri::command]
async fn hub_auth(st: State<'_, AppState>, url: String, kind: String, body: Value) -> CmdResult<hub::HubSpaceState> {
    let device = store(&st).device_id().to_string();
    let res = st.hub.auth(&url, &kind, body, &device).await?;
    let clean_url = url.trim().trim_end_matches('/').to_string();
    let display_name = res
        .team_name
        .as_deref()
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            clean_url
                .strip_prefix("https://")
                .or_else(|| clean_url.strip_prefix("http://"))
                .unwrap_or(&clean_url)
                .to_string()
        });
    let space = {
        let mut s = store(&st);
        let sp = s
            .upsert_team_space(&clean_url, res.team_id.as_deref(), &display_name)
            .map_err(err)?;
        st.hub
            .set_session(&mut s, &sp.id, Some(&clean_url), Some(&res.token), Some(&res.user))?;
        if let Some(personal) = res.personal {
            st.hub.set_personal(&mut s, &sp.id, personal);
        }
        let _ = s.hub_cursor_clear(&sp.id);
        let _ = s.meta_set("hub_active_space_id", Some(&sp.id));
        sp
    };
    let _ = st.hub.sync_space_projects(&st.engine, &space.id).await;
    st.hub_streams.reconcile_now();
    st.hub_sync.trigger(Some(&space.id));
    let s = store(&st);
    st.hub
        .list_spaces(&s)
        .into_iter()
        .find(|x| x.space_id == space.id)
        .ok_or_else(|| "创建团队空间失败".into())
}

#[tauri::command]
async fn hub_logout(st: State<'_, AppState>, space_id: Option<String>, remove_space: Option<bool>) -> CmdResult<()> {
    let (sid, cred) = {
        let mut s = store(&st);
        let Some(sid) = st.hub.resolve_space_id(&s, space_id.as_deref()) else {
            return Ok(());
        };
        let cred = st.hub.token_for(&s, &sid)?;
        st.hub.set_session(&mut s, &sid, None, None, None)?;
        let _ = s.hub_cursor_clear(&sid);
        if remove_space.unwrap_or(false) {
            let _ = s.remove_team_space(&sid);
        }
        (sid, cred)
    };
    st.hub_streams.reconcile_now();
    if let Some((url, token)) = cred {
        st.hub
            .request(&url, &token, "POST", "/api/logout", None)
            .await
            .map_err(|e| format!("本机已断开团队 {sid}，未确认远端注销：{e}"))?;
    }
    Ok(())
}

#[tauri::command]
async fn hub_sync_projects(st: State<'_, AppState>, space_id: String) -> CmdResult<Vec<ProjectView>> {
    st.hub.sync_space_projects(&st.engine, &space_id).await
}

#[tauri::command]
async fn hub_feishu_oauth_start(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    space_id: Option<String>,
    port: Option<u16>,
) -> CmdResult<hub::HubFeishuOAuthStart> {
    let (sid, url, token) = {
        let s = store(&st);
        let Some(sid) = st.hub.resolve_space_id(&s, space_id.as_deref()) else {
            return Err("尚未连接团队中心".into());
        };
        let Some((url, token)) = st.hub.token_for(&s, &sid)? else {
            return Err("尚未连接该团队中心".into());
        };
        (sid, url, token)
    };
    let handle = app.clone();
    let sid_cb = sid.clone();
    let cb = Arc::new(move |res: Result<Value, String>| match res {
        Ok(binding) => {
            let _ = handle.emit("dp-hub-feishu-oauth", json!({ "space_id": sid_cb, "ok": true, "binding": binding }));
        }
        Err(e) => {
            let _ = handle.emit("dp-hub-feishu-oauth", json!({ "space_id": sid_cb, "ok": false, "error": e }));
        }
    });
    let listen_port = port.filter(|&p| p >= 1024).unwrap_or(hub::DEFAULT_HUB_FEISHU_OAUTH_PORT);
    st.hub.start_feishu_oauth(&sid, &url, &token, listen_port, Some(cb)).await
}

#[tauri::command]
async fn hub_feishu_oauth_complete(
    st: State<'_, AppState>,
    space_id: Option<String>,
    input: String,
    state: Option<String>,
) -> CmdResult<Value> {
    let (sid, url, token) = {
        let s = store(&st);
        let Some(sid) = st.hub.resolve_space_id(&s, space_id.as_deref()) else {
            return Err("尚未连接团队中心".into());
        };
        let Some((url, token)) = st.hub.token_for(&s, &sid)? else {
            return Err("尚未连接该团队中心".into());
        };
        (sid, url, token)
    };
    let binding = st
        .hub
        .complete_feishu_oauth_manual(&sid, &url, &token, &input, state.as_deref())
        .await?;
    Ok(binding)
}

#[tauri::command]
fn hub_feishu_oauth_cancel(st: State<'_, AppState>) -> CmdResult<()> {
    st.hub.cancel_feishu_oauth();
    Ok(())
}

#[tauri::command]
async fn hub_request(
    st: State<'_, AppState>,
    method: String,
    path: String,
    body: Option<Value>,
    space_id: Option<String>,
) -> CmdResult<Value> {
    let (sid, url, token) = {
        let s = store(&st);
        let Some(sid) = st.hub.resolve_space_id(&s, space_id.as_deref()) else {
            return Err("尚未连接团队中心".into());
        };
        let Some((url, token)) = st.hub.token_for(&s, &sid)? else {
            return Err("尚未连接该团队中心".into());
        };
        (sid, url, token)
    };
    let result = if path == "/api/capsules" && method.eq_ignore_ascii_case("POST") {
        st.hub.submit(&st.engine, &sid, &token, body.unwrap_or_default()).await
    } else {
        st.hub.request(&url, &token, &method, &path, body).await
    };
    let is_team_exit = result.is_ok()
        && method.eq_ignore_ascii_case("POST")
        && matches!(path.as_str(), "/api/team/leave" | "/api/team/close");
    if result.as_ref().is_err_and(|e| e == hub::EXPIRED) || is_team_exit {
        let mut s = store(&st);
        if st.hub.token_for(&s, &sid)?.as_ref().map(|(_, t)| t) == Some(&token) {
            st.hub.set_session(&mut s, &sid, None, None, None)?;
            let _ = s.hub_cursor_clear(&sid);
            if is_team_exit {
                let _ = s.remove_team_space(&sid);
            }
        }
        drop(s);
        st.hub_streams.reconcile_now();
    } else if result.is_ok()
        && path == "/api/team"
        && (method.eq_ignore_ascii_case("PUT") || method.eq_ignore_ascii_case("GET"))
    {
        if let Ok(ref v) = result {
            let mut s = store(&st);
            hub::adopt_team_name(&mut s, &sid, v);
            if let Some(req_hook) = v.get("require_commit_hook").and_then(Value::as_bool) {
                st.hub.set_commit_hook_enforced(&mut s, &sid, req_hook);
            }
        }
    }
    result
}

/// 采集指定任务（`task:<id>`）或项目（`project:<id>`）的结构化现场，用于发起协作胶囊时自动附带。
#[tauri::command]
async fn capsule_collect_context(st: State<'_, AppState>, target: String) -> CmdResult<CapsuleContext> {
    if let Some(id) = target.strip_prefix("task:") {
        let seed = capsule::seed_from_task(&store(&st), id)?;
        return tauri::async_runtime::spawn_blocking(move || capsule::collect_task_context(seed)).await.map_err(err);
    }
    if let Some(id) = target.strip_prefix("project:") {
        let seed = capsule::seed_from_project(&store(&st), id)?;
        return tauri::async_runtime::spawn_blocking(move || capsule::collect_project_context(seed)).await.map_err(err);
    }
    Err("未知现场采集目标".into())
}

#[derive(Deserialize)]
struct CapsuleRestoreReq {
    project_id: String,
    capsule_no: i64,
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    from_name: String,
    #[serde(default)]
    context: Option<CapsuleContext>,
    #[serde(default)]
    fetch: bool,
    /// 基准不一致时的用户显式选择：`strict`（默认）| `remote_branch` | `current_head`
    #[serde(default)]
    baseline_choice: Option<String>,
}

#[derive(Serialize)]
struct CapsuleRestorePreview {
    plan: capsule::RestorePlan,
    prompt: String,
}

/// 接收方一键恢复现场预检：已绑仓库时严格核对精确提交/远端/基线（禁止分支漂移与缺提交静默替换、不修改主检出）；免仓库项目在空工作区基于共享知识库/飞书/Apifox 继续。
#[tauri::command]
async fn capsule_prepare_restore(st: State<'_, AppState>, req: CapsuleRestoreReq) -> CmdResult<CapsuleRestorePreview> {
    let local_root = store(&st)
        .get_project(&req.project_id)
        .map_err(err)?
        .local_path
        .map(PathBuf::from)
        .filter(|p| p.is_dir());
    tauri::async_runtime::spawn_blocking(move || {
        let mut plan = if let Some(root) = local_root {
            capsule::prepare_restore_with_context(&root, req.context.as_ref(), req.fetch)
        } else {
            capsule::RestorePlan {
                baseline_status: "no_baseline".into(),
                note: "当前项目为免仓库模式（未绑定本地代码目录），将在本机空工作区结合共享知识库、飞书文档与 Apifox 接口摘要继续分析".into(),
                ..Default::default()
            }
        };
        let choice = capsule::RestoreBaselineChoice::parse(req.baseline_choice.as_deref());
        if choice != capsule::RestoreBaselineChoice::Strict {
            capsule::apply_restore_baseline_choice(&mut plan, choice)?;
        }
        let prompt = capsule::build_restore_prompt(
            req.capsule_no,
            &req.title,
            &req.body,
            if req.from_name.trim().is_empty() { "同事" } else { req.from_name.trim() },
            req.context.as_ref(),
            Some(&plan),
        );
        Ok(CapsuleRestorePreview { plan, prompt })
    })
    .await
    .map_err(err)?
}

/// P3：扫描指定任务或项目仓库的未推送改动（排除已推送提交、敏感/忽略/二进制/生成物，并在选中文件上执行密钥与 64 KiB 门禁）。
#[tauri::command]
async fn capsule_prepare_unpushed_patch(
    st: State<'_, AppState>,
    target: String,
    selected_paths: Option<Vec<String>>,
) -> CmdResult<capsule::UnpushedPatchPreview> {
    let repo_dir = if let Some(id) = target.strip_prefix("task:") {
        capsule::seed_from_task(&store(&st), id)?.cwd
    } else if let Some(id) = target.strip_prefix("project:") {
        capsule::seed_from_project(&store(&st), id)?.root
    } else {
        return Err("未知未推送 Patch 扫描目标".into());
    };
    let Some(dir) = repo_dir.filter(|p| p.is_dir()) else {
        return Err("目标项目未绑定本地 Git 仓库，无未推送 Patch".into());
    };
    tauri::async_runtime::spawn_blocking(move || {
        capsule::prepare_unpushed_patch(&dir, selected_paths.as_deref())
    })
    .await
    .map_err(err)?
}

/// P3：接收端只读校验并预览未推送 Patch 附件（核 SHA-256 与基线，绝不自动应用或送入模型）。
#[tauri::command]
async fn capsule_verify_patch_preview(
    st: State<'_, AppState>,
    project_id: Option<String>,
    patch_ref: devpulse_core::capsule::CapsulePatchRef,
    patch_text: String,
) -> CmdResult<capsule::VerifiedPatchPreview> {
    let local_root = project_id
        .as_deref()
        .and_then(|pid| store(&st).get_project(pid).ok())
        .and_then(|p| p.local_path.map(PathBuf::from))
        .filter(|p| p.is_dir());
    tauri::async_runtime::spawn_blocking(move || {
        capsule::verify_patch_preview(local_root.as_deref(), &patch_ref, &patch_text)
    })
    .await
    .map_err(err)?
}

#[derive(Serialize)]
struct CachedCapsuleAttachment {
    path: String,
    data_b64: String,
}

#[tauri::command]
fn capsule_attachment_cache_write(
    st: State<'_, AppState>,
    sha256: String,
    filename: String,
    data_b64: String,
) -> CmdResult<String> {
    let clean_sha = sha256.trim().to_ascii_lowercase();
    if !devpulse_core::capsule::is_valid_sha256(&clean_sha) {
        return Err("无效的附件内容哈希".into());
    }
    let safe_name = devpulse_core::capsule::sanitize_attachment_filename(&filename)
        .unwrap_or_else(|| "attachment.bin".into());
    let bytes = devpulse_core::crypto::b64_decode(data_b64.trim())
        .map_err(|_| "附件数据 Base64 无效".to_string())?;
    let actual_sha = devpulse_core::crypto::sha256_hex(&bytes);
    if actual_sha != clean_sha {
        return Err("附件本地缓存校验失败：内容哈希不匹配".into());
    }
    let bucket = &clean_sha[..2];
    let dir = st.default_data_dir.join("capsule-cache").join(bucket);
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建本地附件缓存目录失败：{e}"))?;
    let dest = dir.join(format!("{clean_sha}_{safe_name}"));
    let tmp = dir.join(format!(".{clean_sha}.tmp"));
    std::fs::write(&tmp, &bytes).map_err(|e| format!("写入本地附件缓存失败：{e}"))?;
    std::fs::rename(&tmp, &dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("保存本地附件缓存失败：{e}")
    })?;
    Ok(dest.to_string_lossy().into_owned())
}

#[tauri::command]
fn capsule_attachment_cache_read(
    st: State<'_, AppState>,
    sha256: String,
) -> CmdResult<Option<CachedCapsuleAttachment>> {
    let clean_sha = sha256.trim().to_ascii_lowercase();
    if !devpulse_core::capsule::is_valid_sha256(&clean_sha) {
        return Ok(None);
    }
    let dir = st.default_data_dir.join("capsule-cache").join(&clean_sha[..2]);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(None);
    };
    let prefix = format!("{clean_sha}_");
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with(&prefix) {
            continue;
        }
        let path = entry.path();
        if let Ok(bytes) = std::fs::read(&path) {
            let actual_sha = devpulse_core::crypto::sha256_hex(&bytes);
            if actual_sha == clean_sha {
                return Ok(Some(CachedCapsuleAttachment {
                    path: path.to_string_lossy().into_owned(),
                    data_b64: devpulse_core::crypto::b64_encode(&bytes),
                }));
            }
            // 本地缓存损坏时自动清理，触发重新拉取
            let _ = std::fs::remove_file(&path);
        }
    }
    Ok(None)
}

/// P4：任务所有者按需分页读取本机完整任务结果原文（避免回写胶囊复制全文）。
#[tauri::command]
fn task_read_result_page(
    st: State<'_, AppState>,
    task_id: String,
    turn_id: Option<String>,
    start_char: Option<usize>,
    max_chars: Option<usize>,
) -> CmdResult<capsule::TaskResultPage> {
    capsule::read_task_result_page(
        &store(&st),
        &task_id,
        turn_id.as_deref(),
        start_char.unwrap_or(0),
        max_chars.unwrap_or(4_000),
    )
}

// ---------------------------------------------------------------- 启动

/// 离开电脑时转发的一行摘要：只含通知标题与任务名。飞书派来的任务已有结果卡，不重复转发。
fn away_line(app: &tauri::AppHandle, task_id: &str, title: &str) -> Option<String> {
    if task_id.is_empty() {
        return Some(title.to_owned());
    }
    let st = app.try_state::<AppState>()?;
    // 事件可能在持有数据库锁时发出，拿不到锁就只用标题
    let Ok(s) = st.engine.store().try_lock() else {
        return Some(title.to_owned());
    };
    if s.is_feishu_task(task_id) {
        return None;
    }
    Some(s.get_task(task_id).map_or_else(|_| title.to_owned(), |t| format!("{title} · {}", t.title)))
}

fn on_engine_event(app: &tauri::AppHandle, e: EngineEvent) {
    match &e {
        EngineEvent::Notify { task_id, title, body, additions, deletions, .. } => {
            let sys_title = match (additions, deletions) {
                (Some(a), Some(d)) if *a > 0 || *d > 0 => format!("{title} · +{a} -{d}"),
                _ => title.clone(),
            };
            notify::send_system_notification(app, &sys_title, body, away_line(app, task_id, title));
        }
        EngineEvent::AgentSetupRequired { title, reason, .. } => {
            notify::send_system_notification(app, &format!("需先绑定 Agent · {title}"), reason, Some(format!("需先绑定 Agent · {title}")));
        }
        _ => {}
    }
    let _ = app.emit("dp-event", e);
}

fn setup_tray(app: &tauri::App) -> tauri::Result<CheckMenuItem<tauri::Wry>> {
    let show_item = MenuItem::with_id(app, "tray_show", "显示 Miaomo", true, None::<&str>)?;
    let new_task_item = MenuItem::with_id(app, "tray_new_task", "新建任务", true, None::<&str>)?;
    let widget_item = CheckMenuItem::with_id(app, "tray_widget", "显示桌面小组件", true, true, None::<&str>)?;
    if let Some(rt) = app.try_state::<widget::WidgetRuntime>() {
        rt.bind_tray_item(widget_item.clone());
    }
    let sep1 = PredefinedMenuItem::separator(app)?;
    let autostart_state = autostart::get_state();
    let autostart_item = CheckMenuItem::with_id(
        app,
        "tray_autostart",
        "开机自动启动",
        autostart_state.supported,
        autostart_state.enabled,
        None::<&str>,
    )?;
    let shortcuts_item = MenuItem::with_id(app, "tray_shortcuts", "快捷键清单", true, None::<&str>)?;
    let feedback_item = MenuItem::with_id(app, "tray_feedback", "反馈与诊断…", true, None::<&str>)?;
    let update_item = MenuItem::with_id(app, "tray_check_update", "检查更新", true, None::<&str>)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, "tray_quit", "退出 Miaomo", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &show_item,
            &new_task_item,
            &widget_item,
            &sep1,
            &autostart_item,
            &shortcuts_item,
            &feedback_item,
            &update_item,
            &sep2,
            &quit_item,
        ],
    )?;

    let mut builder = TrayIconBuilder::with_id("main-tray")
        .tooltip("Miaomo")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "tray_show" => show_main_window(app),
            "tray_new_task" => {
                show_main_window(app);
                let _ = app.emit("dp-tray-action", "new_task");
            }
            "tray_widget" => widget::toggle_enabled_from_menu(app),
            "tray_autostart" => {
                let cur = autostart::get_state();
                match autostart::set_state(!cur.enabled, cur.start_minimized) {
                    Ok(next) => {
                        if let Some(st) = app.try_state::<AppState>()
                            && let Some(item) = st.tray_autostart.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                        {
                            let _ = item.set_checked(next.enabled);
                        }
                        let _ = app.emit("dp-autostart-changed", &next);
                    }
                    Err(e) => {
                        devpulse_runner::oplog::warn("tray", &format!("切换开机自启失败：{e}"));
                        if let Some(st) = app.try_state::<AppState>()
                            && let Some(item) = st.tray_autostart.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                        {
                            let _ = item.set_checked(cur.enabled);
                        }
                    }
                }
            }
            "tray_shortcuts" => {
                show_main_window(app);
                let _ = app.emit("dp-tray-action", "shortcuts");
            }
            "tray_feedback" => {
                show_main_window(app);
                let _ = app.emit("dp-tray-action", "feedback");
            }
            "tray_check_update" => {
                show_main_window(app);
                let _ = app.emit("dp-tray-action", "check_update");
            }
            "tray_quit" => {
                if let Some(st) = app.try_state::<AppState>() {
                    st.allow_close.store(true, Ordering::SeqCst);
                }
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => show_main_window(tray.app_handle()),
            _ => {}
        });
    // macOS 菜单栏使用单色模板蜷猫图标，随深浅菜单栏自动反色
    #[cfg(target_os = "macos")]
    {
        builder = builder.icon_templated(tauri::include_image!("icons/tray-template.png"));
    }
    // Windows 托盘根据系统任务栏深浅主题选用高对比纯蜷猫剪影
    #[cfg(windows)]
    {
        let tray_img = if widget::windows_taskbar_uses_light_theme() {
            tauri::include_image!("icons/tray-win-light.png")
        } else {
            tauri::include_image!("icons/tray-win-dark.png")
        };
        builder = builder.icon(tray_img);
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        builder = builder.icon(tauri::include_image!("icons/tray-win-dark.png"));
    }
    let _ = builder.build(app)?;
    Ok(autostart_item)
}

/// 每天检查本机 `miaomo-bot` CLI：Windows 缺失时自动安装并加入用户 PATH，其余平台自动升级已安装旧版。
fn spawn_bot_cli_upgrade() {
    let off = std::env::var("MIAOMO_BOT_AUTO_UPDATE").is_ok_and(|v| matches!(v.trim(), "0" | "false" | "no" | "off"));
    if cfg!(debug_assertions) || off {
        return;
    }
    tauri::async_runtime::spawn(async {
        // 避开启动高峰
        tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        loop {
            if cfg!(windows) {
                match miaomo_bot::update::ensure_installed().await {
                    Ok(v) if v["updated"] == true => diagnostics::log_global(
                        "info",
                        "bot",
                        &format!(
                            "本机 miaomo-bot 已安装/升级到 {}",
                            v["version"].as_str().unwrap_or("最新版")
                        ),
                    ),
                    Ok(_) => {}
                    Err(e) => devpulse_runner::oplog::warn("bot", &format!("本机 miaomo-bot 自动安装/升级失败，明天重试：{e}")),
                }
            } else {
                match miaomo_bot::update::upgrade_installed().await {
                    Ok(Some(v)) => diagnostics::log_global("info", "bot", &format!("本机 miaomo-bot 已升级到 {v}")),
                    Ok(None) => {}
                    Err(e) => devpulse_runner::oplog::warn("bot", &format!("本机 miaomo-bot 升级失败，明天重试：{e}")),
                }
            }
            tokio::time::sleep(miaomo_bot::update::CHECK_EVERY).await;
        }
    });
}

/// 启动无法继续时用系统原生对话框说明原因再退出；此时界面还没就绪，Windows 正式版也没有控制台。
fn startup_abort(title: &str, message: &str) -> ! {
    eprintln!("[startup] {title}：{message}");
    rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(title)
        .set_description(message)
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
    std::process::exit(1)
}

pub fn run() {
    let mut builder = tauri::Builder::default();
    let data_dir_env = storage::data_dir_from_env().map(|p| p.to_string_lossy().into_owned());
    if instance_lock::should_enable_process_single_instance(data_dir_env.as_deref()) {
        // 必须作为首个插件注册，确保双开时先唤醒已有主窗口并立即退出，不进入 setup 打开 SQLite
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if instance_lock::should_focus_on_second_instance(&args) {
                show_main_window(app);
            }
        }));
    }
    builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let default_data_dir = app.path().app_data_dir().expect("app data dir");
            let config_dir = app.path().app_config_dir().unwrap_or_else(|_| default_data_dir.clone());
            // 核对上次更新是否生效；只更新记录，不改动程序文件
            if let Some(notice) = updater::startup_verify(&config_dir, env!("DEVPULSE_VERSION"), updater::build_tag()) {
                eprintln!("[updater] {}", notice.reason);
            }
            let resolved = storage::resolve_data_dir(&config_dir, &default_data_dir);
            if let Some(msg) = storage::startup_problem(&config_dir, &resolved) {
                startup_abort("Miaomo 无法启动", &msg);
            }
            let data_dir = resolved.active_dir.clone();
            let fresh_install = storage::is_fresh_install(&config_dir, &data_dir, resolved.from_env);
            // 第二道防线：数据目录级独占锁，在打开 devpulse.db 与 converge_after_restart 前严格拦截并发访问
            let data_dir_lock = match instance_lock::DataDirLock::acquire_with_retry(
                &data_dir,
                instance_lock::STARTUP_LOCK_RETRY_TIMEOUT,
            ) {
                Ok(lock) => lock,
                Err(err) => {
                    // 先释放单实例标记，弹窗期间再次打开才不会被转发给这个即将退出的进程
                    tauri_plugin_single_instance::destroy(app);
                    let title = match &err {
                        instance_lock::InstanceLockError::AlreadyRunning { .. } => "Miaomo 已在运行",
                        instance_lock::InstanceLockError::Io { .. } => "Miaomo 无法启动",
                    };
                    startup_abort(title, &err.user_message())
                }
            };
            let diagnostics = diagnostics::DiagnosticsRecorder::new(&data_dir);
            diagnostics::install_global(diagnostics.clone());
            diagnostics.log(
                "info",
                "startup",
                &format!(
                    "Miaomo {} ({}) on {}/{}",
                    env!("DEVPULSE_VERSION"),
                    updater::build_commit().unwrap_or("dev"),
                    std::env::consts::OS,
                    std::env::consts::ARCH
                ),
            );
            #[cfg(windows)]
            {
                let diag_lp = diagnostics.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    if let Some(res) = git::ensure_windows_git_longpaths() {
                        match res.state {
                            "auto_enabled" => {
                                diag_lp.log("info", "git", "启动时已自动开启 Windows Git 长路径支持（core.longpaths=true）");
                            }
                            "disabled" => {
                                diag_lp.log("warn", "git", "检测到 Windows Git 全局配置显式关闭了 core.longpaths=false，已保留用户设置并在自检中提示");
                            }
                            "unset" => {
                                let msg = format!(
                                    "未能自动开启 Windows Git core.longpaths：{}",
                                    res.error.as_deref().unwrap_or("未知原因")
                                );
                                diag_lp.log("warn", "git", &msg);
                            }
                            _ => {}
                        }
                    }
                });
            }
            notify::init(app.handle(), &config_dir);
            app.manage(widget::WidgetRuntime::new());
            #[cfg(target_os = "macos")]
            if let Err(e) = app_menu::install(app) {
                devpulse_runner::oplog::warn("menu", &format!("初始化菜单栏失败：{e}"));
            }
            #[cfg(not(target_os = "macos"))]
            app.on_menu_event(|app, event| {
                let _ = widget::handle_menu_event(app, event.id().as_ref());
            });
            let (tray_ready, tray_autostart) = match setup_tray(app) {
                Ok(item) => (true, Some(item)),
                Err(e) => {
                    devpulse_runner::oplog::warn("tray", &format!("初始化系统托盘失败：{e}"));
                    (false, None)
                }
            };
            // 开机自启携带 `--minimized` 时，若托盘就绪则默认静默隐藏到托盘
            let launch_args: Vec<String> = std::env::args().collect();
            if tray_ready
                && autostart::has_minimized_arg(&launch_args)
                && let Some(w) = app.get_webview_window("main")
            {
                let _ = w.hide();
            }
            let mut store = Store::open(storage::resolve_db_path(&data_dir)).unwrap_or_else(|e| {
                startup_abort(
                    "Miaomo 无法打开数据库",
                    &format!(
                        "原因：{e}\n\n数据目录：{}\n\n· 如果刚安装过旧版本，请安装最新版 Miaomo\n· 如果磁盘空间不足，请清理后重试\n· 如果提示数据库损坏，请先复制整个数据目录；目录中以 .bak 结尾的文件是升级前的自动备份",
                        storage::display_path(&data_dir)
                    ),
                )
            });
            // 启动时即定下首装标记：老用户在此补记，新用户之后添加项目不会被误判为老用户
            let onboarding_completed = store.onboarding_done().unwrap_or(false);
            if let Ok(Some(raw)) = store.meta_get(META_NOTIFICATIONS_ENABLED) {
                notify::set_enabled(raw != "0" && !raw.eq_ignore_ascii_case("false"));
            }
            let store = Arc::new(Mutex::new(store));
            let handle = app.handle().clone();
            let bot_slot: Arc<OnceLock<feishu::BotHandle>> = Arc::new(OnceLock::new());
            let bridge_slot: Arc<OnceLock<Arc<hub::HubDispatchBridge>>> = Arc::new(OnceLock::new());
            let bot_slot_ev = bot_slot.clone();
            let bridge_slot_ev = bridge_slot.clone();
            let diag_ev = diagnostics.clone();
            let engine = Engine::new(
                store,
                data_dir.clone(),
                Arc::new(move |e: EngineEvent| {
                    diag_ev.record_engine_event(&e);
                    if let Some(bot) = bot_slot_ev.get() {
                        bot.on_engine_event(&e);
                    }
                    if let Some(bridge) = bridge_slot_ev.get() {
                        bridge.on_engine_event(&e);
                    }
                    widget::on_engine_event_fallback(&handle, &e);
                    on_engine_event(&handle, e);
                }),
            );
            // 全新安装默认把执行区放到非系统盘；选不到或不可写时跟随数据目录
            if fresh_install && let Some(dir) = storage::suggested_exec_dir() {
                let device_id = engine.store().lock().unwrap_or_else(|e| e.into_inner()).device_id().to_string();
                if let Err(e) = storage::set_exec_dir(&config_dir, &data_dir, false, &device_id, Some(std::path::Path::new(&dir))) {
                    devpulse_runner::oplog::warn("storage", &format!("未能使用默认执行区 {dir}：{e}"));
                }
            }
            engine.set_exec_dirs(storage::resolve_exec_dirs(&config_dir, resolved.from_env));
            spawn_bot_cli_upgrade();
            let feishu_svc: feishu::Handle =
                Arc::new(devpulse_runner::feishu::FeishuService::new(engine.store().clone(), &data_dir));
            // 存量用户：同一应用补齐两侧配置；不同应用保持原样，由用户决定是否合并
            if let Err(e) = feishu_svc.reconcile_apps() {
                devpulse_runner::oplog::warn("feishu", &format!("飞书配置整理未完成，保留原配置：{e}"));
            }
            let feishu_bot: feishu::BotHandle =
                devpulse_runner::feishu::bot::FeishuBotService::new(engine.clone(), feishu_svc.vault());
            let bot_emit_handle = app.handle().clone();
            let diag_bot = diagnostics.clone();
            feishu_bot.set_status_callback(Arc::new(move |snap| {
                diag_bot.record_feishu_bot("personal", &snap);
                let _ = bot_emit_handle.emit("dp-feishu-bot-status", snap);
            }));
            let verify_emit_handle = app.handle().clone();
            feishu_bot.set_verify_callback(Arc::new(move |view| {
                let _ = verify_emit_handle.emit("dp-feishu-verify-confirmed", view);
            }));
            let _ = bot_slot.set(feishu_bot.clone());
            let bot_boot = feishu_bot.clone();
            tauri::async_runtime::spawn(async move {
                bot_boot.sync_connection();
            });
            notify::spawn_away_forwarder(app.handle().clone(), feishu_bot.clone(), engine.store().clone());
            app.manage(feishu_bot);

            let hub = hub::HubClient::new(feishu_svc.vault());
            if hub.migrate(&mut engine.store().lock().unwrap_or_else(|e| e.into_inner())).is_err() {
                devpulse_runner::oplog::warn("hub", "团队令牌迁移失败，保留原记录，请检查本地凭据库");
                diagnostics.log("error", "hub", "团队令牌迁移失败，保留原记录，请检查本地凭据库");
            }
            {
                // 离线启动时也先收敛历史重复项目
                let mut s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
                for sp in s.list_spaces().unwrap_or_default() {
                    if sp.kind == devpulse_core::model::SpaceKind::Team
                        && let Err(e) = s.merge_duplicate_hub_projects(&sp.id)
                    {
                        devpulse_runner::oplog::warn("hub", &format!("归并重复项目失败：{e}"));
                    }
                }
                devpulse_runner::knowledge::adopt_merged_kb_dirs(&engine.data_dir(), &s.merged_projects().unwrap_or_default());
            }
            let hub_bridge = hub::HubDispatchBridge::new(engine.clone(), hub.clone());
            let _ = bridge_slot.set(hub_bridge.clone());
            hub_bridge.clone().spawn_poll();
            let hub_sync = hub::HubSyncScheduler::new(engine.clone(), hub.clone());
            hub_sync.clone().spawn();
            private_bots::spawn(engine.clone(),hub.clone());
            backup::spawn(engine.clone(),hub.clone());
            let hub_streams = hub::HubStreamManager::new(
                app.handle().clone(),
                engine.clone(),
                hub.clone(),
                hub_bridge.clone(),
                diagnostics.clone(),
            );
            hub_streams.clone().spawn();
            let github: sync::Handle = Arc::new(devpulse_runner::sync::GithubSync::new(engine.store().clone(), &data_dir));
            sync::spawn_loop(app.handle().clone(), github.clone());
            app.manage(github);
            archive::spawn_loop(app.handle().clone(), engine.clone());
            feishu::spawn_poll_loop(app.handle().clone(), feishu_svc.clone());
            app.manage(feishu_svc);
            let qa_svc = Arc::new(kb_qa::KbQaService::new(engine.clone()));
            app.manage(qa_svc);
            app.manage(updater::UpdaterState::new());
            let telemetry_handle = telemetry::TelemetryHandle::new();
            telemetry::spawn(engine.clone(), telemetry_handle.clone());
            app.manage(telemetry_handle);
            let engine_for_widget = engine.clone();
            app.manage(AppState {
                engine,
                config_dir,
                default_data_dir: resolved.default_dir,
                from_env: resolved.from_env,
                hub,
                hub_bridge,
                hub_sync,
                hub_streams,
                diagnostics,
                kb_cache: kb_cache::KbCache::new(),
                instance_lock: Arc::new(Mutex::new(Some(data_dir_lock))),
                allow_close: Arc::new(AtomicBool::new(false)),
                frontend_ready: Arc::new(AtomicBool::new(false)),
                tray_ready: Arc::new(AtomicBool::new(tray_ready)),
                tray_autostart: Mutex::new(tray_autostart),
            });
            remote_access::spawn(app.handle().clone());
            {
                let s = engine_for_widget.store().lock().unwrap_or_else(|e| e.into_inner());
                widget::init_on_startup(app.handle(), &s, onboarding_completed);
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == widget::WIDGET_LABEL {
                match event {
                    tauri::WindowEvent::Moved(pos) => widget::handle_window_moved(window.app_handle(), *pos),
                    tauri::WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        widget::toggle_enabled_from_menu(window.app_handle());
                    }
                    _ => {}
                }
                return;
            }
            if window.label() != "main" {
                return;
            }
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let Some(st) = app.try_state::<AppState>() else {
                    return;
                };
                if st.allow_close.load(Ordering::SeqCst) {
                    return;
                }
                match read_close_behavior(&st) {
                    "minimize" => {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                    "quit" => {
                        api.prevent_close();
                        st.allow_close.store(true, Ordering::SeqCst);
                        app.exit(0);
                    }
                    _ => {
                        // 若前端尚未就绪（例如极端启动异常），不阻断用户直接关闭程序
                        if !st.frontend_ready.load(Ordering::SeqCst) {
                            api.prevent_close();
                            st.allow_close.store(true, Ordering::SeqCst);
                            app.exit(0);
                            return;
                        }
                        api.prevent_close();
                        let _ = window.unminimize();
                        let _ = window.show();
                        let _ = window.set_focus();
                        let _ = window.emit("dp-close-requested", ());
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            app_info,
            diagnostics::collect_diagnostics_snapshot,
            diagnostics::diagnostics_record_client_event,
            diagnostics::copy_to_clipboard,
            diagnostics::export_diagnostics_bundle,
            diagnostics::export_diagnostics,
            diagnostics::env_self_check,
            diagnostics::agent_connectivity_test,
            telemetry::telemetry_get_config,
            telemetry::telemetry_set_enabled,
            pilot_env_check,
            git_enable_longpaths,
            desktop_frontend_ready,
            desktop_capabilities,
            get_autostart,
            set_autostart,
            onboarding_done,
            onboarding_complete,
            get_notifications_enabled,
            set_notifications_enabled,
            get_away_feishu,
            set_away_feishu,
            notify_test,
            get_close_behavior,
            set_close_behavior,
            confirm_window_close,
            storage_info,
            storage_migrate,
            storage_set_exec_dir,
            codex_probe,
            codex_config_diagnose,
            codex_config_repair,
            private_bots::private_bot,
            remote_access::remote_access,
            agent_install,
            agent_install_command,
            agent_upgrade_when_idle,
            agent_upgrade_cancel,
            agent_upgrades_queued,
            agent_proxy_get,
            agent_proxy_save,
            agent_proxy_test,
            native_sessions_scan,
            native_sessions_import,
            agents_list,
            agent_setup_command,
            agent_setup_run,
            agents_scan,
            agent_profile_inspect,
            agent_rule_preview,
            agent_extension_overrides_get,
            agent_extension_overrides_save,
            open_rule_in_editor,
            reveal_agent_conflict_paths,
            agents_save,
            agents_toggle,
            agents_remove,
            agents_enable_detected,
            agents_readiness_check,
            agent_probe,
            acp_adaptive_status,
            acp_reset_adaptive_defaults,
            open_agent_probe_log_dir,
            read_agent_probe_log,
            agents_check_versions,
            agent_upgrade,
            agent_models,
            get_settings,
            save_settings,
            base_prompt,
            list_spaces,
            list_projects,
            add_project,
            scan_local_repos,
            export::export_preview,
            export::export_save,
            cancel_repo_scan,
            bind_project_path,
            recheck_project_worktree,
            unbind_project_path,
            remove_project,
            project_docs,
            read_doc,
            scaffold_docs,
            kb_apifox,
            kb_snapshot,
            kb_list,
            kb_health,
            kb_search,
            kb_plan,
            task_kb_prefs_get,
            task_kb_prefs_set,
            task_security_policy_set,
            kb_create,
            kb_save,
            kb_meta,
            kb_verify,
            kb_qa_agents,
            kb_qa_preview,
            open_location::task_places,
            open_location::task_open_folder,
            open_location::task_open_terminal,
            acceptance::acceptance_view,
            acceptance::acceptance_add,
            acceptance::acceptance_edit,
            acceptance::acceptance_decide,
            acceptance::acceptance_accept,
            acceptance::acceptance_return,
            acceptance::acceptance_rerun,
            acceptance::acceptance_commands,
            acceptance::acceptance_set_commands,
            acceptance::acceptance_approve,
            acceptance::acceptance_open,
            acceptance::acceptance_close,
            acceptance::acceptance_stop,
            relay_create,
            relay_start,
            relay_view,
            relay_confirm,
            relay_run,
            relay_set_auto,
            relay_verify,
            relay_stop_verify,
            relay_rollback,
            relay_undo_rollback,
            relay_end,
            relay_verify_defaults,
            race_create,
            race_detail,
            race_memberships,
            race_compare_files,
            race_file_diff,
            race_take_file,
            race_pick_winner,
            race_cleanup_losers,
            race_undo_merge,
            race_abandon,
            sidechat_list,
            sidechat_detail,
            sidechat_ask,
            sidechat_stop,
            sidechat_delete,
            kb_qa_ask,
            kb_qa_stop,
            project_history_ends,
            project_history_save_ends,
            project_history_page,
            project_history_branches,
            project_history_summarize_start,
            project_history_summarize_stop,
            project_history_write_doc,
            agent_quotas,
            attach_paste,
            attach_preview,
            list_tasks,
            task_briefs,
            task_glance,
            task_set_merge_target,
            task_git_marks,
            task_diff_totals,
            task_report,
            turn_activity,
            usage::usage_stats,
            usage::usage_commit_count,
            usage::save_usage_image,
            usage::copy_usage_image,
            local_git_commits,
            task_detail,
            create_task,
            dispatch,
            task_confirm_execute,
            compact_task,
            task_fork,
            task_jobs,
            task_job_output,
            task_job_stop,
            task_highlights_list,
            task_highlights_add,
            task_highlights_remove,
            interrupt,
            respond_approval,
            pending_approvals,
            update_task,
            delete_task,
            archive::auto_archive_preview,
            archive::auto_archive_run,
            archive::task_archive,
            archive::task_unarchive,
            archive::task_workspace_released,
            archive::worktree_quota_status,
            archive::worktree_quota_clean,
            diff_stat,
            diff_file,
            git_overview,
            git_current_branch,
            git_pre_merge_check,
            git_op,
            git_commit_diff,
            git_commit_prepare,
            git_commit_execute,
            git_commit_execute_batch,
            git_workspace_split_check,
            git_working_diff_file,
            git_push_info,
            git_safe_push,
            git_hook_set,
            git_hook_list_all,
            drift::drift_candidates,
            drift::drift_doc_hash,
            drift::drift_task_spec_get,
            drift::drift_task_spec_save,
            drift::drift_task_spec_delete,
            drift::drift_task_spec_refresh_baseline,
            drift::drift_policy_get,
            drift::drift_find_task_for_branch,
            drift::drift_reports_list,
            drift::drift_run_check,
            drift::drift_check_stop,
            drift::drift_record_decision,
            drift::drift_start_change_flow,
            drift::drift_sync_report_to_kb,
            hub_spaces,
            hub_stream_status,
            hub_kb_pull,
            hub_kb_push,
            hub_project_envs_guess,
            hub_project_local_branches,
            hub_state,
            hub_auth,
            hub_logout,
            hub_sync_projects,
            hub_feishu_oauth_start,
            hub_feishu_oauth_complete,
            hub_feishu_oauth_cancel,
            hub_request,
            migration::hub_probe,
            migration::hub_change_url,
            migration::hub_migration_export,
            migration::hub_migration_pick_file,
            migration::hub_migration_import,
            backup::hub_backup,
            backup::hub_restore,
            store_mcp_import::store_read_mcp,
            store_pkg::store_check,
            store_pkg::store_install,
            store_pkg::store_check_metadata,
            store_pkg::store_read_skill,
            store_pkg::store_local_list,
            store_pkg::store_local_read,
            hub::outbox::capsule_queue,
            capsule_collect_context,
            capsule_prepare_restore,
            capsule_prepare_unpushed_patch,
            capsule_verify_patch_preview,
            capsule_attachment_cache_write,
            capsule_attachment_cache_read,
            task_read_result_page,
            sync::sync_status,
            sync::sync_configure,
            sync::sync_disable,
            sync::sync_now,
            sync::sync_set_share_titles,
            sync::sync_resolve_conflict,
            sync::sync_compact_now,
            feishu::feishu_config,
            feishu::feishu_save_config,
            feishu::feishu_test_connection,
            feishu::feishu_oauth_start,
            feishu::feishu_oauth_complete,
            feishu::feishu_oauth_unbind,
            feishu::feishu_list_bindings,
            feishu::feishu_add_binding,
            feishu::feishu_update_binding,
            feishu::feishu_remove_binding,
            feishu::feishu_list_items,
            feishu::feishu_sync_binding,
            feishu::feishu_prepare_task_draft,
            feishu::feishu_set_item_status,
            feishu::feishu_mention_sources,
            feishu::feishu_bot_config,
            feishu::feishu_bot_save_config,
            feishu::feishu_bot_qr_begin,
            feishu::feishu_bot_qr_poll,
            feishu::feishu_bot_qr_cancel,
            feishu::feishu_bot_pairing_code,
            feishu::feishu_bot_unbind_owner,
            feishu::feishu_bot_reconnect,
            feishu::feishu_bot_diagnostics,
            feishu::feishu_bot_verify_send,
            feishu::feishu_bot_verify_status,
            feishu::feishu_probe_doc_url,
            feishu::feishu_app_link,
            feishu::feishu_dismiss_reuse,
            feishu::feishu_merge_preview,
            feishu::feishu_merge_apply,
            feishu::feishu_merge_rollback,
            requirements::req_import_local_file,
            requirements::req_import_feishu_doc,
            requirements::req_project_ends,
            requirements::req_decompose_start,
            requirements::req_decompose_stop,
            requirements::req_parse_output,
            requirements::req_merge_items,
            requirements::req_confirm_local,
            requirements::req_list_local_batches,
            requirements::req_update_local_item_status,
            connectors::connectors_list,
            connectors::connectors_save,
            connectors::connectors_set_enabled,
            connectors::connectors_delete,
            connectors::connectors_test_connection,
            connectors::connectors_open_env_settings,
            plugins::plugins_list,
            plugins::plugins_set_dev_mode,
            plugins::plugins_preview_mpkg,
            plugins::plugins_read_mpkg_for_store,
            plugins::plugins_preview_files,
            plugins::plugins_install_mpkg,
            plugins::plugins_install_url,
            plugins::plugins_install_from_store,
            plugins::plugins_preview_dev_dir,
            plugins::plugins_link_dev_dir,
            plugins::plugins_reload_dev,
            plugins::plugins_confirm_permissions,
            plugins::plugins_set_enabled,
            plugins::plugins_save_settings,
            plugins::plugins_remove,
            plugins::plugins_sync_kb,
            plugins::plugins_list_commands,
            plugins::plugins_execute_command,
            plugins::plugins_sync_hub_updates,
            updater::update_config,
            updater::update_save_config,
            updater::update_dismiss,
            updater::update_check,
            updater::update_download_install,
            updater::update_running_tasks,
            updater::update_busy_resolve,
            updater::update_rollback_status,
            updater::update_rollback_ack,
            widget::widget_get_state,
            widget::widget_save_config,
            widget::widget_reset_position,
            widget::widget_ready,
            widget::widget_get_snapshot,
            widget::widget_publish_snapshot,
            widget::widget_set_hit_regions,
            widget::widget_open_task,
            widget::widget_onboarding_completed,
            widget::widget_show_context_menu,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Miaomo")
        .run(|app, event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { has_visible_windows: false, .. } = event {
                show_main_window(app);
            }
            if let tauri::RunEvent::Exit = event {
                widget::shutdown_widget(app);
                if let Some(bot) = app.try_state::<feishu::BotHandle>() {
                    bot.shutdown();
                }
                if let Some(qa) = app.try_state::<Arc<kb_qa::KbQaService>>() {
                    let qa = qa.inner().clone();
                    tauri::async_runtime::block_on(async move { qa.stop_all().await });
                }
                if let Some(st) = app.try_state::<AppState>() {
                    let engine = st.engine.clone();
                    tauri::async_runtime::block_on(async move { engine.shutdown().await });
                    st.instance_lock.lock().unwrap_or_else(|e| e.into_inner()).take();
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::{normalize_close_behavior, resolve_repo_target};
    use devpulse_core::store::Store;
    use devpulse_runner::git;
    use std::path::PathBuf;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            let p = std::env::temp_dir().join(format!("{prefix}-{}", devpulse_core::ids::new_id()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p.canonicalize().unwrap())
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn close_behavior_normalization_defaults_to_ask() {
        assert_eq!(normalize_close_behavior(None), "ask");
        assert_eq!(normalize_close_behavior(Some("")), "ask");
        assert_eq!(normalize_close_behavior(Some("unknown")), "ask");
        assert_eq!(normalize_close_behavior(Some("minimize")), "minimize");
        assert_eq!(normalize_close_behavior(Some(" quit ")), "quit");
    }

    #[test]
    fn resolve_repo_target_handles_team_project_and_actionable_errors() {
        let dir = TempDir::new("dp-repo-target");
        let repo_dir = dir.0.join("team-repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        git::run(&repo_dir, &["init", "-q", "-b", "main"]).unwrap();

        let non_git_dir = dir.0.join("plain-folder");
        std::fs::create_dir_all(&non_git_dir).unwrap();

        let mut store = Store::open(dir.0.join("test.db")).unwrap();
        let space = store.upsert_team_space("https://hub.example.com", Some("team-1"), "测试团队").unwrap();

        // 1. 团队项目（已绑定本地 Git 目录）：支持 project:<id>、裸 <id>、hub_project_id
        let team_proj = store
            .upsert_hub_project(&space.id, "hp-100", "共享项目A", Some("https://git.example.com/a.git"), None)
            .unwrap();
        store
            .bind_project_checkout(&team_proj.project.id, &repo_dir.to_string_lossy())
            .unwrap();

        let expected = repo_dir.canonicalize().unwrap();
        assert_eq!(
            resolve_repo_target(&store, &format!("project:{}", team_proj.project.id))
                .unwrap()
                .canonicalize()
                .unwrap(),
            expected
        );
        assert_eq!(
            resolve_repo_target(&store, &team_proj.project.id)
                .unwrap()
                .canonicalize()
                .unwrap(),
            expected
        );
        assert_eq!(
            resolve_repo_target(&store, "project:hp-100").unwrap().canonicalize().unwrap(),
            expected
        );
        assert_eq!(
            resolve_repo_target(&store, "hp-100").unwrap().canonicalize().unwrap(),
            expected
        );

        // 2. 未绑定本地代码目录的团队项目：返回可操作提示
        let unbound = store
            .upsert_hub_project(&space.id, "hp-200", "免仓项目B", None, None)
            .unwrap();
        let err_unbound = resolve_repo_target(&store, &format!("project:{}", unbound.project.id)).unwrap_err();
        assert!(err_unbound.contains("免仓项目B") && err_unbound.contains("绑定本地"), "err={err_unbound}");

        // 3. 绑定了非 Git 目录的项目：返回可操作提示
        let non_git = store
            .upsert_hub_project(&space.id, "hp-300", "普通目录C", None, None)
            .unwrap();
        store
            .bind_project_checkout(&non_git.project.id, &non_git_dir.to_string_lossy())
            .unwrap();
        let err_non_git = resolve_repo_target(&store, &format!("project:{}", non_git.project.id)).unwrap_err();
        assert!(err_non_git.contains("普通目录C") && err_non_git.contains("Git 仓库"), "err={err_non_git}");

        // 4. 未知目标：返回可操作提示，绝不只报「未知仓库目标」
        let err_unknown = resolve_repo_target(&store, "does-not-exist").unwrap_err();
        assert_ne!(err_unknown, "未知仓库目标");
        assert!(err_unknown.contains("绑定本地") && err_unknown.contains("does-not-exist"), "err={err_unknown}");
    }

    #[test]
    fn drift_policy_admin_override_and_mandatory_commit_gate() {
        use devpulse_core::drift::{AcceptanceCriterion, UpsertTaskRequirement};
        use devpulse_core::model::NewTask;
        use devpulse_runner::EngineSettings;

        let dir = TempDir::new("dp-drift-gate");
        let repo_dir = dir.0.join("repo");
        std::fs::create_dir_all(repo_dir.join("src")).unwrap();
        git::run(&repo_dir, &["init", "-q", "-b", "main"]).unwrap();
        std::fs::write(repo_dir.join("src/a.rs"), "fn a() {}\n").unwrap();
        git::run(&repo_dir, &["add", "-A"]).unwrap();
        git::run(
            &repo_dir,
            &["-c", "user.name=t", "-c", "user.email=t@e", "commit", "-q", "-m", "feat: init"],
        )
        .unwrap();
        let base = git::head_commit(&repo_dir).unwrap();

        let mut store = Store::open(dir.0.join("test.db")).unwrap();
        let proj = store
            .add_project("demo", &repo_dir.to_string_lossy(), None)
            .unwrap();
        let detail = store
            .create_task(&NewTask {
                title: Some("需求偏离门禁测试".into()),
                project_id: Some(proj.project.id.clone()),
                ..Default::default()
            })
            .unwrap();
        store
            .set_session_workspace(
                &detail.sessions[0].id,
                &repo_dir.to_string_lossy(),
                Some("main"),
                Some(&base),
            )
            .unwrap();
        store
            .upsert_task_requirement(UpsertTaskRequirement {
                task_id: detail.task.id.clone(),
                source: "manual".into(),
                requirement_id: "REQ-909".into(),
                requirement_title: "只允许改 src/".into(),
                allowed_paths: vec!["src/".into()],
                acceptance_criteria: vec![AcceptanceCriterion {
                    id: "AC-1".into(),
                    text: "仅修改 src 目录".into(),
                    required: true,
                }],
                ..Default::default()
            })
            .unwrap();

        // 修改越界路径 docs/secret.txt
        std::fs::create_dir_all(repo_dir.join("other")).unwrap();
        std::fs::write(repo_dir.join("other/out.txt"), "drift\n").unwrap();

        let settings = EngineSettings::default();
        // 1. 默认 warn_confirm：不硬阻断
        let pol_default = super::drift::resolve_effective_policy(&store, &settings, Some(&proj.project.id));
        assert_eq!(pol_default.mode, "warn_confirm");
        assert!(!pol_default.locked_by_admin);
        assert!(
            super::drift::enforce_mandatory_gate(
                &store,
                &settings,
                &format!("task:{}", detail.task.id),
                &repo_dir,
                "pre_commit",
                Some("feat: 无单号提交"),
                None,
            )
            .is_ok()
        );

        // 2. 团队管理员在 Hub 设为 block：本地即使为 warn_confirm 也强制阻断
        store
            .meta_set(&super::drift::hub_drift_policy_meta_key(&proj.project.id), Some("block"))
            .unwrap();
        let pol_admin = super::drift::resolve_effective_policy(&store, &settings, Some(&proj.project.id));
        assert_eq!(pol_admin.mode, "block");
        assert!(pol_admin.locked_by_admin);
        let blocked = super::drift::enforce_mandatory_gate(
            &store,
            &settings,
            &format!("task:{}", detail.task.id),
            &repo_dir,
            "pre_commit",
            Some("feat: 无单号提交"),
            None,
        )
        .unwrap_err();
        assert!(blocked.contains("强制阻断") && blocked.contains("需求单号"), "blocked={blocked}");
    }

    #[test]
    fn dedupe_hook_candidates_merges_same_dir_and_group_with_team_badges() {
        let same_dir = std::env::temp_dir().join("dp-hook-same-dir");
        let other_dir = std::env::temp_dir().join("dp-hook-other-dir");
        let list = vec![
            super::HookCandidate {
                project_id: "mine".into(),
                project_name: "demo-project".into(),
                group_id: Some("team".into()),
                hub_project_id: None,
                space_id: "sp_local".into(),
                space_name: "个人空间".into(),
                is_team: false,
                local_path: Some(same_dir.clone()),
                enforced: false,
            },
            super::HookCandidate {
                project_id: "team".into(),
                project_name: "示例项目".into(),
                group_id: None,
                hub_project_id: Some("hub_1".into()),
                space_id: "sp_team".into(),
                space_name: "示例团队".into(),
                is_team: true,
                local_path: Some(same_dir.clone()),
                enforced: true,
            },
            super::HookCandidate {
                project_id: "solo".into(),
                project_name: "only-local".into(),
                group_id: None,
                hub_project_id: None,
                space_id: "sp_local".into(),
                space_name: "个人空间".into(),
                is_team: false,
                local_path: Some(other_dir.clone()),
                enforced: false,
            },
        ];
        let out = super::dedupe_hook_candidates(list);
        assert_eq!(out.len(), 2);
        let merged = out.iter().find(|x| x.project_id == "team").unwrap();
        assert_eq!(merged.project_name, "示例项目");
        assert!(merged.is_team);
        assert!(merged.enforced);
        assert_eq!(merged.badges, vec!["本地", "团队"]);
        assert_eq!(merged.member_project_ids, vec!["mine", "team"]);

        let solo = out.iter().find(|x| x.project_id == "solo").unwrap();
        assert_eq!(solo.badges, vec!["本地"]);
        assert!(!solo.is_team);

        // 即使团队项目未绑定本机目录，通过 group_id 关联的个人本地项目也会继承团队名称、徽标与强制策略
        let linked = super::dedupe_hook_candidates(vec![
            super::HookCandidate {
                project_id: "mine2".into(),
                project_name: "demo-project".into(),
                group_id: Some("team2".into()),
                hub_project_id: None,
                space_id: "sp_local".into(),
                space_name: "个人空间".into(),
                is_team: false,
                local_path: Some(same_dir),
                enforced: false,
            },
            super::HookCandidate {
                project_id: "team2".into(),
                project_name: "示例项目".into(),
                group_id: None,
                hub_project_id: Some("hub_2".into()),
                space_id: "sp_team".into(),
                space_name: "示例团队".into(),
                is_team: true,
                local_path: None,
                enforced: true,
            },
        ]);
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].project_id, "mine2");
        assert_eq!(linked[0].project_name, "示例项目");
        assert_eq!(linked[0].badges, vec!["本地", "团队"]);
        assert!(linked[0].enforced);
    }

    #[test]
    fn bind_preflight_sets_default_mode_on_lock_and_restores_on_recheck() {
        use std::sync::{Arc, Mutex};
        use devpulse_core::model::WorkspaceMode;
        use devpulse_runner::Engine;

        let dir = std::env::temp_dir().join(format!("dp-desktop-preflight-{}", devpulse_core::ids::new_id()));
        let repo = dir.join("demo-repo");
        let data = dir.join("data");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        git::run(&repo, &["init", "-b", "feat"]).unwrap();
        git::run(&repo, &["config", "user.name", "Tester"]).unwrap();
        git::run(&repo, &["config", "user.email", "tester@example.com"]).unwrap();
        std::fs::write(repo.join("README.md"), "ok\n").unwrap();
        git::run(&repo, &["add", "."]).unwrap();
        git::run(&repo, &["commit", "-q", "-m", "chore: init"]).unwrap();

        let lock_file = repo.join(".git").join("index.lock");
        std::fs::write(&lock_file, b"lock").unwrap();

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), data, Arc::new(|_| {}));
        let pid = store
            .lock()
            .unwrap()
            .add_project("demo-repo", &repo.to_string_lossy(), None)
            .unwrap()
            .project
            .id;

        let bound = super::apply_bind_worktree_preflight(&engine, &pid, &repo).unwrap();
        assert_eq!(bound.default_workspace_mode, Some(WorkspaceMode::InPlace));
        let pf = bound.worktree_preflight.expect("绑定即产出预检结果");
        assert!(!pf.supported);
        assert!(pf.reason.as_deref().unwrap_or("").contains("index.lock"));
        assert_eq!(pf.current_branch.as_deref(), Some("feat"));
        assert!(pf.branch_protection_notice.as_deref().unwrap_or("").contains("分支保护提醒"));

        // 清理锁文件后重新检测 -> 默认模式恢复为 worktree
        std::fs::remove_file(&lock_file).unwrap();
        let rechecked = engine.recheck_project_worktree(&pid).unwrap();
        assert_eq!(rechecked.default_workspace_mode, Some(WorkspaceMode::Worktree));
        assert!(rechecked.worktree_preflight.as_ref().is_some_and(|p| p.supported));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
