//! GitHub 私有仓多设备同步：命令层与后台定时同步。

use std::sync::Arc;
use std::time::Duration;

use devpulse_core::sync::ConflictResolution;
use devpulse_runner::sync::{CompactReport, GithubSync, SyncReport, SyncStatus};
use tauri::{Emitter, State};

const INTERVAL: Duration = Duration::from_secs(120);
const MAX_BACKOFF: u32 = 16;

pub type Handle = Arc<GithubSync>;
type CmdResult<T> = Result<T, String>;

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> CmdResult<T> + Send + 'static) -> CmdResult<T> {
    tauri::async_runtime::spawn_blocking(f).await.map_err(|e| e.to_string())?
}

/// 启动后定时同步；连续失败时指数退避（最长约 32 分钟）。未启用时只是空转检查。
pub fn spawn_loop(app: tauri::AppHandle, sync: Handle) {
    tauri::async_runtime::spawn(async move {
        let mut factor = 1;
        tokio::time::sleep(Duration::from_secs(5)).await;
        loop {
            let s = sync.clone();
            let result = blocking(move || s.sync_now().map_err(|e| e.to_string())).await;
            factor = if result.is_ok() { 1 } else { (factor * 2).min(MAX_BACKOFF) };
            if !matches!(result, Ok(None)) {
                let _ = app.emit("dp-sync", ());
            }
            tokio::time::sleep(INTERVAL * factor).await;
        }
    });
}

#[tauri::command]
pub fn sync_status(sync: State<'_, Handle>) -> CmdResult<SyncStatus> {
    sync.status().map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn sync_configure(sync: State<'_, Handle>, url: String, name: String) -> CmdResult<()> {
    let s = sync.inner().clone();
    blocking(move || s.configure(&url, &name).map_err(|e| e.to_string())).await
}

#[tauri::command]
pub async fn sync_disable(sync: State<'_, Handle>) -> CmdResult<()> {
    let s = sync.inner().clone();
    blocking(move || s.disable().map_err(|e| e.to_string())).await
}

#[tauri::command]
pub async fn sync_now(app: tauri::AppHandle, sync: State<'_, Handle>) -> CmdResult<Option<SyncReport>> {
    let s = sync.inner().clone();
    let r = blocking(move || s.sync_now().map_err(|e| e.to_string())).await;
    let _ = app.emit("dp-sync", ());
    r
}

#[tauri::command]
pub async fn sync_set_share_titles(
    app: tauri::AppHandle,
    sync: State<'_, Handle>,
    enabled: bool,
) -> CmdResult<usize> {
    let s = sync.inner().clone();
    let n = blocking(move || s.set_share_task_titles(enabled).map_err(|e| e.to_string())).await?;
    let _ = app.emit("dp-sync", ());
    Ok(n)
}

#[tauri::command]
pub async fn sync_resolve_conflict(
    app: tauri::AppHandle,
    sync: State<'_, Handle>,
    conflict_id: String,
    resolution: ConflictResolution,
) -> CmdResult<()> {
    let s = sync.inner().clone();
    blocking(move || s.resolve_conflict(&conflict_id, resolution).map_err(|e| e.to_string())).await?;
    let _ = app.emit("dp-sync", ());
    Ok(())
}

#[tauri::command]
pub async fn sync_compact_now(app: tauri::AppHandle, sync: State<'_, Handle>) -> CmdResult<CompactReport> {
    let s = sync.inner().clone();
    let r = blocking(move || s.compact_now().map_err(|e| e.to_string())).await?;
    let _ = app.emit("dp-sync", ());
    Ok(r)
}
