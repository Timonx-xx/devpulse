use crate::{AppState, hub::HubStreamStatus};
use serde_json::{Value, json};
use tauri::{Manager, State};

// Only allow fixed build metadata and aggregate counters across the export boundary.
fn report(streams: &[HubStreamStatus]) -> Value {
    json!({
        "format": 1,
        "created_ms": devpulse_core::ids::now_ms(),
        "version": env!("DEVPULSE_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "schema": devpulse_core::SCHEMA_VERSION,
        "protocol": devpulse_core::protocol::CURRENT,
        "streams": {
            "total": streams.len(),
            "connected": streams.iter().filter(|s| s.connected).count(),
            "polling": streams.iter().filter(|s| s.mode == "polling").count(),
            "errors": streams.iter().filter(|s| s.error.is_some()).count()
        }
    })
}

#[tauri::command]
pub fn export_diagnostics(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
) -> Result<String, String> {
    use std::io::Write;
    let dir = app.path().download_dir().map_err(|e| e.to_string())?;
    let file = dir.join(format!(
        "devpulse-diagnostics-{}.json",
        devpulse_core::ids::now_ms()
    ));
    let bytes = serde_json::to_vec_pretty(&report(&st.hub_streams.statuses()))
        .map_err(|e| e.to_string())?;
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&file)
        .and_then(|mut f| f.write_all(&bytes))
        .map_err(|e| e.to_string())?;
    Ok(file.display().to_string())
}

#[test]
fn excludes_identifiers_modes_and_raw_errors() {
    let data = report(&[HubStreamStatus {
        space_id: "private-id".into(),
        connected: false,
        mode: "private-mode".into(),
        last_seq: 1,
        error: Some("Bearer private-token https://private.server /Users/private".into()),
    }]);
    assert_eq!(data["streams"]["errors"], 1);
    assert!(!data.to_string().contains("private"));
}
