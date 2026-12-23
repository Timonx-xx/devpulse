//! 桌面端 PDS MCP 可选数据源插件命令层。
//!
//! PDS 仅作为可选只读 MCP 数据源插件，不参与登录鉴权；未启用时零影响。

use devpulse_runner::pds::{PdsMcpConfigView, PdsMcpService, PdsTestResult, SavePdsMcpConfig};
use tauri::State;

use crate::AppState;

type CmdResult<T> = Result<T, String>;

#[tauri::command]
pub fn pds_mcp_config(st: State<'_, AppState>) -> PdsMcpConfigView {
    st.engine.pds().config_view()
}

#[tauri::command]
pub async fn pds_mcp_save_config(st: State<'_, AppState>, req: SavePdsMcpConfig) -> CmdResult<PdsMcpConfigView> {
    let view = st.engine.pds().save_config(req)?;
    // 若当前无运行中任务，立即回收空闲 app-server，使下次派活生效最新 MCP 配置
    st.engine.recycle_if_idle().await;
    Ok(view)
}

#[tauri::command]
pub async fn pds_mcp_test_connection(st: State<'_, AppState>) -> CmdResult<PdsTestResult> {
    let res = st.engine.pds().test_connection().await?;
    st.engine.recycle_if_idle().await;
    Ok(res)
}

#[tauri::command]
pub fn pds_mcp_open_env_settings() -> CmdResult<String> {
    PdsMcpService::open_env_settings()
}
