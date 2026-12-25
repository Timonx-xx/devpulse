//! 共享中心上架：在本机读取技能目录并先行校验，未通过的内容不会离开本机。

use std::path::Path;

use devpulse_core::store_mcp::McpTemplate;
use devpulse_core::store_pkg::{self, Manifest, PkgFile};
use devpulse_runner::agents::store_import::{self, LocalItem, SkillDir};
use tauri::State;

use crate::AppState;

/// 上架前的本机校验，返回将发布的清单。
#[tauri::command]
pub async fn store_check(kind: String, agents: Vec<String>, files: Vec<PkgFile>, mcp: Option<McpTemplate>) -> Result<Manifest, String> {
    tauri::async_runtime::spawn_blocking(move || store_pkg::build(&kind, &agents, &files, mcp.as_ref()).map(|x| x.0))
        .await
        .map_err(|e| e.to_string())?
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
