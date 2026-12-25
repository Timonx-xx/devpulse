//! 共享中心上架：在本机读取技能目录并先行校验，未通过的内容不会离开本机。

use std::path::Path;

use devpulse_core::store_pkg::PkgFile;
use devpulse_core::store_scan::{self, Inspection, Metadata, ScanReport};
use devpulse_core::store_mcp::McpTemplate;
use devpulse_runner::agents::store_import::{self, LocalItem, SkillDir};
use tauri::State;

use crate::AppState;

/// 本机校验与扫描，返回发布预览。命中的原文不会进入报告。
#[tauri::command]
pub async fn store_check(kind: String, agents: Vec<String>, files: Vec<PkgFile>, metadata: Metadata, mcp: Option<McpTemplate>) -> Result<Inspection, String> {
    tauri::async_runtime::spawn_blocking(move || store_scan::inspect_with_mcp(&kind, &agents, &files, &metadata, mcp.as_ref()).map(|x| x.0))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn store_check_metadata(metadata: Metadata) -> ScanReport {
    store_scan::scan(&metadata, None)
}

#[tauri::command]
pub async fn store_read_skill(dir: String) -> Result<SkillDir, String> {
    tauri::async_runtime::spawn_blocking(move || store_import::read_skill(Path::new(&dir))).await.map_err(|e| e.to_string())?
}

/// 扫描本机 Claude、Codex、Gemini 目录及所选项目，列出可导入的规则与技能。
#[tauri::command]
pub async fn store_local_list(st: State<'_, AppState>, project_id: Option<String>) -> Result<Vec<LocalItem>, String> {
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || engine.store_local_items(project_id.as_deref())).await.map_err(|e| e.to_string())
}

/// 读取扫描结果中的一项；路径不在清单内时拒绝。
#[tauri::command]
pub async fn store_local_read(st: State<'_, AppState>, project_id: Option<String>, raw_path: String) -> Result<SkillDir, String> {
    let engine = st.engine.clone();
    tauri::async_runtime::spawn_blocking(move || store_import::read(&engine.store_local_items(project_id.as_deref()), &raw_path))
        .await
        .map_err(|e| e.to_string())?
}

/// 本地安装请求不经过 Hub 客户端，也不记录请求参数。
#[tauri::command]
pub async fn store_install(st: State<'_, AppState>, request: devpulse_runner::agents::store_install::Request) -> Result<serde_json::Value,String>{
    let engine = st.engine.clone();
    let worker = engine.clone();
    let result = tauri::async_runtime::spawn_blocking(move || worker.store_install(request)).await.map_err(|_|"本地安装操作失败")??;
    if let Some(id) = result["removed"].as_str() {
        engine.connectors().invalidate_connector(id).await;
    }
    Ok(result)
}
