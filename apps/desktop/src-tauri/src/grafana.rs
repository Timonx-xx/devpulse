//! 桌面端 Grafana / Loki 只读日志连接器命令层。
//!
//! 地址与只读令牌统一走系统凭据库，绝不落明文；默认关闭，派活按 L2 按需检索且不预塞上下文。

use devpulse_runner::grafana::{GrafanaConfigView, GrafanaTestResult, SaveGrafanaConfig};
use tauri::State;

use crate::AppState;

type CmdResult<T> = Result<T, String>;

#[tauri::command]
pub fn grafana_config(st: State<'_, AppState>) -> GrafanaConfigView {
    st.engine.grafana().config_view()
}

#[tauri::command]
pub async fn grafana_save_config(
    st: State<'_, AppState>,
    req: SaveGrafanaConfig,
) -> CmdResult<GrafanaConfigView> {
    let view = st.engine.grafana().save_config(req)?;
    st.engine.recycle_if_idle().await;
    Ok(view)
}

#[tauri::command]
pub async fn grafana_test_connection(st: State<'_, AppState>) -> CmdResult<GrafanaTestResult> {
    let res = st.engine.grafana().test_connection().await?;
    st.engine.recycle_if_idle().await;
    Ok(res)
}
