//! 核验交付的桌面命令。免验、实测、收下只在这里开放，Bot 与 Hub 接口没有对应入口。

use devpulse_core::acceptance::Decision;
use devpulse_core::model::Turn;
use devpulse_core::store::acceptance::{NewItem, OpenItem};
use devpulse_runner::acceptance::{AcceptanceCommands, AcceptanceView};
use tauri::State;

use crate::AppState;

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

#[tauri::command]
pub async fn acceptance_view(st: State<'_, AppState>, task_id: String) -> CmdResult<Option<AcceptanceView>> {
    st.engine.acceptance_view(&task_id).await.map_err(err)
}

#[tauri::command]
pub async fn acceptance_add(st: State<'_, AppState>, task_id: String, item: NewItem) -> CmdResult<AcceptanceView> {
    st.engine.acceptance_add(&task_id, item).await.map_err(err)
}

#[tauri::command]
pub async fn acceptance_edit(st: State<'_, AppState>, task_id: String, item_id: String, item: NewItem) -> CmdResult<AcceptanceView> {
    st.engine.acceptance_edit(&task_id, &item_id, item).await.map_err(err)
}

#[tauri::command]
pub async fn acceptance_decide(st: State<'_, AppState>, task_id: String, item_ids: Vec<String>, decision: Option<Decision>) -> CmdResult<AcceptanceView> {
    st.engine.acceptance_decide(&task_id, &item_ids, decision).await.map_err(err)
}

#[tauri::command]
pub async fn acceptance_accept(st: State<'_, AppState>, task_id: String) -> CmdResult<AcceptanceView> {
    st.engine.acceptance_accept(&task_id).await.map_err(err)
}

#[tauri::command]
pub async fn acceptance_return(st: State<'_, AppState>, task_id: String, note: String) -> CmdResult<Turn> {
    st.engine.acceptance_return(&task_id, &note).await.map_err(err)
}

#[tauri::command]
pub async fn acceptance_rerun(st: State<'_, AppState>, task_id: String) -> CmdResult<AcceptanceView> {
    st.engine.acceptance_rerun(&task_id).await.map_err(err)
}

#[tauri::command]
pub fn acceptance_stop(st: State<'_, AppState>, task_id: String) -> bool {
    st.engine.acceptance_stop(&task_id)
}

#[tauri::command]
pub async fn acceptance_commands(st: State<'_, AppState>, task_id: String) -> CmdResult<AcceptanceCommands> {
    st.engine.acceptance_commands(&task_id).await.map_err(err)
}

#[tauri::command]
pub async fn acceptance_set_commands(st: State<'_, AppState>, task_id: String, commands: Vec<String>) -> CmdResult<AcceptanceView> {
    st.engine.acceptance_set_commands(&task_id, &commands).await.map_err(err)
}

#[tauri::command]
pub async fn acceptance_approve(st: State<'_, AppState>, task_id: String) -> CmdResult<AcceptanceView> {
    st.engine.acceptance_approve(&task_id).await.map_err(err)
}

#[tauri::command]
pub fn acceptance_open(st: State<'_, AppState>, project_id: String) -> CmdResult<Vec<OpenItem>> {
    st.engine.acceptance_open(&project_id).map_err(err)
}

#[tauri::command]
pub fn acceptance_close(st: State<'_, AppState>, item_id: String) -> CmdResult<()> {
    st.engine.acceptance_close(&item_id).map_err(err)
}
