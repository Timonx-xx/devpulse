//! 桌面端自定义连接器命令层。
//!
//! 设置页不再摆放预设卡片，用户按需自定义添加 MCP 服务地址或本地命令连接器；
//! 令牌走系统凭据库或系统环境变量，绝不落明文。

use devpulse_runner::connectors::{
    ConnectorListResponse, ConnectorTestResult, ConnectorView, ConnectorsService,
    SaveConnectorRequest,
};
use tauri::State;

use crate::AppState;

type CmdResult<T> = Result<T, String>;

#[tauri::command]
pub fn connectors_list(st: State<'_, AppState>) -> ConnectorListResponse {
    st.engine.connectors().list_response()
}

#[tauri::command]
pub async fn connectors_save(
    st: State<'_, AppState>,
    req: SaveConnectorRequest,
) -> CmdResult<ConnectorView> {
    let view = st.engine.connectors().save(req).await?;
    st.engine.recycle_if_idle().await;
    Ok(view)
}

#[tauri::command]
pub async fn connectors_set_enabled(
    st: State<'_, AppState>,
    id: String,
    enabled: bool,
) -> CmdResult<ConnectorView> {
    let view = st.engine.connectors().set_enabled(&id, enabled).await?;
    st.engine.recycle_if_idle().await;
    Ok(view)
}

#[tauri::command]
pub async fn connectors_delete(st: State<'_, AppState>, id: String) -> CmdResult<()> {
    st.engine.connectors().delete(&id).await?;
    st.engine.recycle_if_idle().await;
    Ok(())
}

#[tauri::command]
pub async fn connectors_test_connection(
    st: State<'_, AppState>,
    id: String,
) -> CmdResult<ConnectorTestResult> {
    let res = st.engine.connectors().test_connection(&id).await?;
    st.engine.recycle_if_idle().await;
    Ok(res)
}

#[tauri::command]
pub fn connectors_open_env_settings() -> CmdResult<String> {
    ConnectorsService::open_env_settings()
}
