//! 桌面端标准插件命令层：转发至 `devpulse_runner::plugins::PluginManager`。
//!
//! 职责：
//! - 设置页「插件」列表、开发者模式开关、`.mpkg` 文件与 HTTPS URL 预览安装、`dev_link` 目录挂载热重载；
//! - 权限升级二次确认、Schema 配置保存与系统凭据库（Keychain / Credential Manager / Secret Service）存取；
//! - 共享中心 `kind = "plugin"` 解包上架、安装以及 `security_flag = 1` 自动强停同步；
//! - 外部知识库源 `@plugin/<slug>/*.md` 手动同步与 `Ctrl+K / ⌘K` 快捷命令执行。

use std::collections::BTreeMap;
use std::path::PathBuf;

use devpulse_core::plugin_pkg::{unpack_mpkg_bytes, verify_plugin_package};
use devpulse_core::store::plugins::PluginInstallOutcome;
use devpulse_core::store_pkg::PkgFile;
use devpulse_runner::plugins::{
    ContributedCommandView, HubPluginStatusEntry, PluginListResponse, PluginPreviewResponse,
    PluginView,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::State;

use crate::AppState;

#[derive(Debug, Serialize)]
pub struct StorePluginPackageRead {
    pub name: String,
    pub summary: String,
    pub slug: String,
    pub version: String,
    pub files: Vec<PkgFile>,
}

#[derive(Debug, Deserialize)]
pub struct InstallStorePluginReq {
    pub space_id: String,
    pub item_id: String,
    pub version: i64,
    pub files: Vec<PkgFile>,
    #[serde(default)]
    pub permissions_confirmed: bool,
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
pub struct SavePluginSettingsReq {
    pub slug: String,
    #[serde(default = "default_all_scope")]
    pub project_scope: String,
    #[serde(default)]
    pub enabled_project_ids: Vec<String>,
    #[serde(default)]
    pub config: Value,
    #[serde(default)]
    pub secrets: BTreeMap<String, String>,
    #[serde(default)]
    pub clear_secrets: Vec<String>,
}

fn default_all_scope() -> String {
    "all".into()
}

#[tauri::command]
pub async fn plugins_list(st: State<'_, AppState>) -> Result<PluginListResponse, String> {
    st.engine.plugins().list_views().await
}

#[tauri::command]
pub fn plugins_set_dev_mode(st: State<'_, AppState>, enabled: bool) -> Result<bool, String> {
    st.engine.plugins().set_developer_mode(enabled)
}

#[tauri::command]
pub async fn plugins_preview_mpkg(
    st: State<'_, AppState>,
    path: String,
) -> Result<PluginPreviewResponse, String> {
    let mgr = st.engine.plugins().clone();
    let p = PathBuf::from(path);
    tauri::async_runtime::spawn_blocking(move || mgr.preview_mpkg_path(&p))
        .await
        .map_err(|e| e.to_string())?
}

/// 供共享中心「上架 → 插件」读取本地已签名 `.mpkg` 包并展开为待扫描文件清单。
#[tauri::command]
pub async fn plugins_read_mpkg_for_store(path: String) -> Result<StorePluginPackageRead, String> {
    let p = PathBuf::from(path);
    tauri::async_runtime::spawn_blocking(move || {
        let raw = std::fs::read(&p).map_err(|e| format!("读取 .mpkg 文件失败：{e}"))?;
        let files = unpack_mpkg_bytes(&raw)?;
        let verified = verify_plugin_package(&files, None, false)?;
        Ok(StorePluginPackageRead {
            name: verified.manifest.name,
            summary: verified.manifest.summary,
            slug: verified.manifest.slug,
            version: verified.manifest.version,
            files,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 供共享中心安装对话框预览远端 `kind = "plugin"` 条目（含 TOFU 公钥校验、权限差分与运行环境自检）。
#[tauri::command]
pub async fn plugins_preview_files(
    st: State<'_, AppState>,
    files: Vec<PkgFile>,
) -> Result<PluginPreviewResponse, String> {
    let mgr = st.engine.plugins().clone();
    tauri::async_runtime::spawn_blocking(move || mgr.preview_files(&files, false))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn plugins_install_mpkg(
    st: State<'_, AppState>,
    path: String,
    permissions_confirmed: bool,
) -> Result<PluginInstallOutcome, String> {
    st.engine
        .plugins()
        .install_mpkg_path(std::path::Path::new(&path), permissions_confirmed)
        .await
}

#[tauri::command]
pub async fn plugins_install_url(
    st: State<'_, AppState>,
    url: String,
    permissions_confirmed: bool,
) -> Result<PluginInstallOutcome, String> {
    st.engine
        .plugins()
        .install_from_url(&url, permissions_confirmed)
        .await
}

#[tauri::command]
pub async fn plugins_install_from_store(
    st: State<'_, AppState>,
    req: InstallStorePluginReq,
) -> Result<PluginInstallOutcome, String> {
    let source_ref = format!("{}:{}:v{}", req.space_id, req.item_id, req.version);
    let outcome = st
        .engine
        .plugins()
        .install_from_files(
            &req.files,
            "hub_store",
            &source_ref,
            Some((req.space_id, req.item_id, req.version)),
            req.permissions_confirmed,
        )
        .await?;
    if !req.secrets.is_empty() {
        let rec = &outcome.record;
        let _ = st
            .engine
            .plugins()
            .save_config_and_secrets(
                &rec.slug,
                &rec.project_scope,
                &rec.enabled_project_ids,
                &rec.config,
                &req.secrets,
                &[],
            )
            .await?;
    }
    Ok(outcome)
}

#[tauri::command]
pub async fn plugins_preview_dev_dir(
    st: State<'_, AppState>,
    dir: String,
) -> Result<PluginPreviewResponse, String> {
    let mgr = st.engine.plugins().clone();
    let p = PathBuf::from(dir);
    tauri::async_runtime::spawn_blocking(move || mgr.preview_dev_dir(&p))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn plugins_link_dev_dir(
    st: State<'_, AppState>,
    dir: String,
    permissions_confirmed: bool,
) -> Result<PluginInstallOutcome, String> {
    st.engine
        .plugins()
        .link_dev_dir(std::path::Path::new(&dir), permissions_confirmed)
        .await
}

#[tauri::command]
pub async fn plugins_reload_dev(
    st: State<'_, AppState>,
    slug: String,
) -> Result<PluginView, String> {
    st.engine.plugins().reload_dev_plugin(&slug).await
}

#[tauri::command]
pub async fn plugins_confirm_permissions(
    st: State<'_, AppState>,
    slug: String,
) -> Result<PluginView, String> {
    st.engine.plugins().confirm_permissions(&slug).await
}

#[tauri::command]
pub async fn plugins_set_enabled(
    st: State<'_, AppState>,
    slug: String,
    enabled: bool,
) -> Result<PluginView, String> {
    let res = st.engine.plugins().set_enabled(&slug, enabled).await?;
    st.kb_cache.invalidate_all();
    Ok(res)
}

#[tauri::command]
pub async fn plugins_save_settings(
    st: State<'_, AppState>,
    req: SavePluginSettingsReq,
) -> Result<PluginView, String> {
    let cfg = if req.config.is_object() {
        req.config
    } else {
        Value::Object(Default::default())
    };
    let res = st
        .engine
        .plugins()
        .save_config_and_secrets(
            &req.slug,
            &req.project_scope,
            &req.enabled_project_ids,
            &cfg,
            &req.secrets,
            &req.clear_secrets,
        )
        .await?;
    st.kb_cache.invalidate_all();
    Ok(res)
}

#[tauri::command]
pub async fn plugins_remove(
    st: State<'_, AppState>,
    slug: String,
    delete_data: Option<bool>,
) -> Result<(), String> {
    st.engine
        .plugins()
        .remove_plugin(&slug, delete_data.unwrap_or(false))
        .await?;
    st.kb_cache.invalidate_all();
    Ok(())
}

#[tauri::command]
pub async fn plugins_sync_kb(
    st: State<'_, AppState>,
    slug: String,
    project_id: Option<String>,
) -> Result<usize, String> {
    let count = st
        .engine
        .plugins()
        .sync_plugin_kb(&slug, project_id.as_deref())
        .await?;
    if let Some(ref pid) = project_id {
        st.kb_cache.invalidate_project(pid);
    } else {
        st.kb_cache.invalidate_all();
    }
    Ok(count)
}

#[tauri::command]
pub fn plugins_list_commands(
    st: State<'_, AppState>,
    project_id: Option<String>,
) -> Vec<ContributedCommandView> {
    st.engine
        .plugins()
        .list_contributed_commands(project_id.as_deref())
}

#[tauri::command]
pub async fn plugins_execute_command(
    st: State<'_, AppState>,
    slug: String,
    command_id: String,
    project_id: Option<String>,
) -> Result<Value, String> {
    let res = st
        .engine
        .plugins()
        .execute_command(&slug, &command_id, project_id.as_deref())
        .await?;
    if res.get("synced_docs").and_then(Value::as_u64).unwrap_or(0) > 0 {
        if let Some(ref pid) = project_id {
            st.kb_cache.invalidate_project(pid);
        } else {
            st.kb_cache.invalidate_all();
        }
    }
    Ok(res)
}

#[tauri::command]
pub async fn plugins_sync_hub_updates(
    st: State<'_, AppState>,
    space_id: String,
    updates: Vec<HubPluginStatusEntry>,
) -> Result<Vec<PluginView>, String> {
    let stopped = st
        .engine
        .plugins()
        .apply_hub_security_updates(&space_id, &updates)
        .await?;
    if !stopped.is_empty() {
        st.kb_cache.invalidate_all();
    }
    Ok(stopped)
}
