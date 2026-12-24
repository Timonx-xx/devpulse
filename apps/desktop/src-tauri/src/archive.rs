//! 桌面端会话自动归档命令层与低频后台巡检循环。

use std::sync::Arc;
use std::time::Duration;

use devpulse_runner::{Engine, auto_archive};
use tauri::{Emitter, State};

use crate::AppState;

const INITIAL_DELAY: Duration = Duration::from_secs(60);
const SWEEP_INTERVAL: Duration = Duration::from_secs(30 * 60);

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// 启动后延时进入低频定时巡检：开启自动归档时定期清理满期且干净的闲置会话并释放 worktree，
/// 同时按磁盘配额与数量上限自动清理超出上限的最久未活跃干净 worktree。
pub fn spawn_loop(app: tauri::AppHandle, engine: Arc<Engine>) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(INITIAL_DELAY).await;
        loop {
            if let Ok(report) = engine.run_auto_archive(true, None).await
                && report.archived_count > 0
            {
                let _ = app.emit("dp-auto-archive", &report);
            }
            if let Ok(q_report) = engine.run_worktree_quota_clean(true).await
                && q_report.cleaned_count > 0
            {
                let _ = app.emit("dp-worktree-quota-cleaned", &q_report);
            }
            tokio::time::sleep(SWEEP_INTERVAL).await;
        }
    });
}

#[tauri::command]
pub async fn auto_archive_preview(
    st: State<'_, AppState>,
    days: Option<u32>,
) -> CmdResult<auto_archive::AutoArchivePreview> {
    st.engine.auto_archive_preview(days, None).await.map_err(err)
}

#[tauri::command]
pub async fn auto_archive_run(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
) -> CmdResult<auto_archive::AutoArchiveReport> {
    let report = st.engine.run_auto_archive(false, None).await.map_err(err)?;
    if report.archived_count > 0 {
        let _ = app.emit("dp-auto-archive", &report);
    }
    Ok(report)
}

#[tauri::command]
pub async fn task_archive(
    st: State<'_, AppState>,
    id: String,
) -> CmdResult<auto_archive::ArchiveTaskResult> {
    st.engine.archive_task(&id).await.map_err(err)
}

#[tauri::command]
pub async fn task_unarchive(
    st: State<'_, AppState>,
    id: String,
) -> CmdResult<auto_archive::ArchiveTaskResult> {
    st.engine.unarchive_task(&id).await.map_err(err)
}

#[tauri::command]
pub fn task_workspace_released(st: State<'_, AppState>, id: String) -> CmdResult<bool> {
    st.engine.task_workspace_released(&id).map_err(err)
}

#[tauri::command]
pub async fn worktree_quota_status(
    st: State<'_, AppState>,
) -> CmdResult<auto_archive::WorktreeQuotaStatus> {
    st.engine.worktree_quota_status().await.map_err(err)
}

#[tauri::command]
pub async fn worktree_quota_clean(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
) -> CmdResult<auto_archive::WorktreeQuotaCleanReport> {
    let report = st.engine.run_worktree_quota_clean(false).await.map_err(err)?;
    if report.cleaned_count > 0 {
        let _ = app.emit("dp-worktree-quota-cleaned", &report);
    }
    Ok(report)
}
