//! 匿名基础统计客户端（默认开启，可在「设置 → 关于」随时关闭）：
//! - 严格仅上报 4 个字段：`install_id`（本机随机 UUIDv4，与设备 ID 隔离）、
//!   `device_model`（硬件机型，不含主机名/序列号）、`os_version`（系统版本与架构）、
//!   `app_version`（应用版本号）。
//! - 绝不收集代码、提示词、对话、项目名、本机路径、用户名、Agent/模型或其他信息。
//! - 所有上报在后台静默异步执行，短超时、失败静默忽略，不阻塞启动或主流程。

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use devpulse_core::Store;
use devpulse_runner::Engine;
use serde::{Deserialize, Serialize};
use tauri::State;
use tokio::sync::Notify;
use url::Url;

use crate::{AppState, updater};

pub const DEFAULT_TELEMETRY_ENDPOINT: &str = "https://dev.timonx.com/telemetry/v1/ping";
const META_TELEMETRY_ENABLED: &str = "telemetry_enabled";
const META_TELEMETRY_INSTALL_ID: &str = "telemetry_install_id";
const STARTUP_DELAY: Duration = Duration::from_secs(15);
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15 * 60);
const MAX_FIELD_LEN: usize = 80;
const MAX_VERSION_LEN: usize = 40;

type CmdResult<T> = Result<T, String>;

/// 严格 4 字段上报载荷（与服务端 `#[serde(deny_unknown_fields)]` 一一对应）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryPayload {
    pub install_id: String,
    pub device_model: String,
    pub os_version: String,
    pub app_version: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TelemetryConfigView {
    pub enabled: bool,
    pub env_disabled: bool,
    pub endpoint: String,
    pub preview: TelemetryPayload,
}

#[derive(Clone)]
pub struct TelemetryHandle {
    wake: Arc<Notify>,
}

impl TelemetryHandle {
    pub fn new() -> Self {
        Self {
            wake: Arc::new(Notify::new()),
        }
    }

    pub fn trigger_now(&self) {
        self.wake.notify_one();
    }
}

pub fn env_disabled() -> bool {
    std::env::var("MIAOMO_TELEMETRY_DISABLED")
        .ok()
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

pub fn resolve_endpoint() -> String {
    if let Ok(raw) = std::env::var("MIAOMO_TELEMETRY_ENDPOINT") {
        let trimmed = raw.trim();
        if is_allowed_endpoint(trimmed) {
            return trimmed.to_string();
        }
    }
    DEFAULT_TELEMETRY_ENDPOINT.to_string()
}

fn is_allowed_endpoint(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "::1")),
        _ => false,
    }
}

pub fn read_enabled(store: &Store) -> bool {
    match store.meta_get(META_TELEMETRY_ENABLED).ok().flatten().as_deref() {
        Some("0") | Some("false") => false,
        _ => true,
    }
}

pub fn ensure_install_id(store: &mut Store) -> String {
    if let Ok(Some(existing)) = store.meta_get(META_TELEMETRY_INSTALL_ID) {
        let clean = existing.trim().to_ascii_lowercase();
        if is_uuid_v4(&clean) {
            return clean;
        }
    }
    let fresh = uuid::Uuid::new_v4().to_string();
    let _ = store.meta_set(META_TELEMETRY_INSTALL_ID, Some(&fresh));
    fresh
}

fn is_uuid_v4(s: &str) -> bool {
    uuid::Uuid::parse_str(s)
        .map(|u| u.get_version_num() == 4)
        .unwrap_or(false)
}

pub fn current_app_version() -> String {
    let raw = updater::build_tag()
        .map(|t| t.trim_start_matches(['v', 'V']))
        .filter(|s| !s.is_empty())
        .unwrap_or(env!("DEVPULSE_VERSION"));
    sanitize_field(raw, MAX_VERSION_LEN, "0.0.0")
}

pub fn detect_os_version() -> String {
    static CACHED: OnceLock<String> = OnceLock::new();
    CACHED
        .get_or_init(|| {
            let detected = platform::os_version();
            sanitize_field(
                &detected,
                MAX_FIELD_LEN,
                &format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH),
            )
        })
        .clone()
}

pub fn detect_device_model() -> String {
    static CACHED: OnceLock<String> = OnceLock::new();
    CACHED
        .get_or_init(|| {
            let detected = platform::device_model();
            sanitize_field(
                &detected,
                MAX_FIELD_LEN,
                &format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
            )
        })
        .clone()
}

pub fn build_payload(store: &mut Store) -> TelemetryPayload {
    TelemetryPayload {
        install_id: ensure_install_id(store),
        device_model: detect_device_model(),
        os_version: detect_os_version(),
        app_version: current_app_version(),
    }
}

pub fn get_config_view(store: &mut Store) -> TelemetryConfigView {
    TelemetryConfigView {
        enabled: read_enabled(store),
        env_disabled: env_disabled(),
        endpoint: resolve_endpoint(),
        preview: build_payload(store),
    }
}

#[tauri::command]
pub fn telemetry_get_config(st: State<'_, AppState>) -> CmdResult<TelemetryConfigView> {
    let mut s = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
    Ok(get_config_view(&mut s))
}

#[tauri::command]
pub fn telemetry_set_enabled(
    st: State<'_, AppState>,
    handle: State<'_, TelemetryHandle>,
    enabled: bool,
) -> CmdResult<TelemetryConfigView> {
    let view = {
        let mut s = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
        s.meta_set(META_TELEMETRY_ENABLED, Some(if enabled { "1" } else { "0" }))
            .map_err(|e| e.to_string())?;
        get_config_view(&mut s)
    };
    if enabled && !view.env_disabled {
        handle.trigger_now();
    }
    Ok(view)
}

pub fn spawn(engine: Arc<Engine>, handle: TelemetryHandle) {
    if env_disabled() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        let wake = handle.wake.clone();
        // 启动后短暂延后，绝不拖慢首屏渲染；若用户在设置中立即切换开启则立刻唤醒
        tokio::select! {
            _ = tokio::time::sleep(STARTUP_DELAY) => {}
            _ = wake.notified() => {}
        }

        let http = build_http_client();
        loop {
            send_once_if_enabled(&engine, &http).await;
            tokio::select! {
                _ = tokio::time::sleep(HEARTBEAT_INTERVAL) => {}
                _ = wake.notified() => {}
            }
        }
    });
}

fn build_http_client() -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(8))
        .user_agent("Miaomo-Telemetry/1.0");
    let (overrides, _) = devpulse_runner::env::resolve_proxy_env_overrides();
    for key in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        if let Some((_, raw)) = overrides.iter().find(|(k, _)| k == key) {
            let trimmed = raw.trim();
            if !trimmed.is_empty()
                && let Ok(proxy) = reqwest::Proxy::all(trimmed)
            {
                builder = builder.proxy(proxy);
                break;
            }
        }
    }
    builder.build().unwrap_or_else(|_| reqwest::Client::new())
}

async fn send_once_if_enabled(engine: &Arc<Engine>, http: &reqwest::Client) {
    if env_disabled() {
        return;
    }
    let payload = {
        let mut s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
        if !read_enabled(&s) {
            return;
        }
        build_payload(&mut s)
    };
    let endpoint = resolve_endpoint();
    let _ = send_payload(http, &endpoint, &payload).await;
}

pub async fn send_payload(
    http: &reqwest::Client,
    endpoint: &str,
    payload: &TelemetryPayload,
) -> bool {
    if !is_allowed_endpoint(endpoint) {
        return false;
    }
    matches!(
        http.post(endpoint).json(payload).send().await,
        Ok(resp) if resp.status().is_success()
    )
}

fn sanitize_field(raw: &str, max_chars: usize, fallback: &str) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        if ch.is_control() {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
        if out.chars().count() >= max_chars {
            break;
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.to_string()
    }
}

#[allow(dead_code)]
fn is_generic_oem_placeholder(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    lower.is_empty()
        || lower.contains("to be filled")
        || lower.contains("default string")
        || lower == "system product name"
        || lower == "system manufacturer"
        || lower == "not specified"
        || lower == "none"
        || lower == "unknown"
        || lower == "o.e.m."
        || lower == "oem"
}

#[cfg(target_os = "macos")]
mod platform {
    use std::process::Command;

    pub fn os_version() -> String {
        let arch = std::env::consts::ARCH;
        let ver = Command::new("/usr/bin/sw_vers")
            .arg("-productVersion")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty());
        match ver {
            Some(v) => format!("macOS {v} ({arch})"),
            None => format!("macOS ({arch})"),
        }
    }

    pub fn device_model() -> String {
        let arch = std::env::consts::ARCH;
        Command::new("/usr/sbin/sysctl")
            .args(["-n", "hw.model"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("Mac ({arch})"))
    }
}

#[cfg(windows)]
mod platform {
    use super::is_generic_oem_placeholder;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    fn read_hklm_string(subkey: &str, name: &str) -> Option<String> {
        let subkey_w = to_wide_null(subkey);
        let value_w = to_wide_null(name);
        let mut hkey: HKEY = std::ptr::null_mut();
        let rc = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                subkey_w.as_ptr(),
                0,
                KEY_READ,
                &mut hkey,
            )
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let mut val_type: u32 = 0;
        let mut size: u32 = 0;
        let q1 = unsafe {
            RegQueryValueExW(
                hkey,
                value_w.as_ptr(),
                std::ptr::null(),
                &mut val_type,
                std::ptr::null_mut(),
                &mut size,
            )
        };
        let mut result = None;
        if q1 == ERROR_SUCCESS && size >= 2 {
            let mut buf = vec![0u16; (size as usize).div_ceil(2)];
            let mut size2 = (buf.len() * 2) as u32;
            let q2 = unsafe {
                RegQueryValueExW(
                    hkey,
                    value_w.as_ptr(),
                    std::ptr::null(),
                    &mut val_type,
                    buf.as_mut_ptr() as *mut u8,
                    &mut size2,
                )
            };
            if q2 == ERROR_SUCCESS {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                let text = String::from_utf16_lossy(&buf[..len]).trim().to_string();
                if !text.is_empty() {
                    result = Some(text);
                }
            }
        }
        unsafe {
            RegCloseKey(hkey);
        }
        result
    }

    pub fn os_version() -> String {
        let arch = std::env::consts::ARCH;
        let subkey = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
        let build = read_hklm_string(subkey, "CurrentBuildNumber")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let display = read_hklm_string(subkey, "DisplayVersion")
            .or_else(|| read_hklm_string(subkey, "ReleaseId"));
        let major = if build >= 22000 {
            "Windows 11"
        } else if build > 0 {
            "Windows 10"
        } else {
            "Windows"
        };
        match display {
            Some(d) => format!("{major} {d} ({arch})"),
            None if build > 0 => format!("{major} build {build} ({arch})"),
            None => format!("{major} ({arch})"),
        }
    }

    pub fn device_model() -> String {
        let arch = std::env::consts::ARCH;
        let subkey = "HARDWARE\\DESCRIPTION\\System\\BIOS";
        let mfr = read_hklm_string(subkey, "SystemManufacturer")
            .filter(|s| !is_generic_oem_placeholder(s));
        let prod = read_hklm_string(subkey, "SystemProductName")
            .filter(|s| !is_generic_oem_placeholder(s));
        match (mfr, prod) {
            (Some(m), Some(p)) => {
                if p.to_ascii_lowercase().starts_with(&m.to_ascii_lowercase()) {
                    p
                } else {
                    format!("{m} {p}")
                }
            }
            (None, Some(p)) => p,
            (Some(m), None) => format!("{m} PC ({arch})"),
            (None, None) => format!("Windows PC ({arch})"),
        }
    }
}

#[cfg(all(not(target_os = "macos"), not(windows)))]
mod platform {
    use super::is_generic_oem_placeholder;

    pub fn os_version() -> String {
        let arch = std::env::consts::ARCH;
        if let Ok(raw) = std::fs::read_to_string("/etc/os-release") {
            let mut name = None;
            let mut ver = None;
            let mut pretty = None;
            for line in raw.lines() {
                let line = line.trim();
                if let Some(v) = line.strip_prefix("PRETTY_NAME=") {
                    pretty = Some(v.trim_matches('"').to_string());
                } else if let Some(v) = line.strip_prefix("NAME=") {
                    name = Some(v.trim_matches('"').to_string());
                } else if let Some(v) = line.strip_prefix("VERSION_ID=") {
                    ver = Some(v.trim_matches('"').to_string());
                }
            }
            if let Some(p) = pretty.filter(|s| !s.is_empty()) {
                return format!("{p} ({arch})");
            }
            if let Some(n) = name.filter(|s| !s.is_empty()) {
                return match ver.filter(|s| !s.is_empty()) {
                    Some(v) => format!("{n} {v} ({arch})"),
                    None => format!("{n} ({arch})"),
                };
            }
        }
        format!("Linux ({arch})")
    }

    pub fn device_model() -> String {
        let arch = std::env::consts::ARCH;
        for path in [
            "/sys/devices/virtual/dmi/id/product_name",
            "/proc/device-tree/model",
        ] {
            if let Ok(raw) = std::fs::read_to_string(path) {
                let clean = raw.trim_matches(['\0', '\n', '\r', ' ']);
                if !is_generic_oem_placeholder(clean) {
                    return clean.to_string();
                }
            }
        }
        format!("Linux ({arch})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_enabled_and_can_toggle_off() {
        let mut s = Store::open_in_memory().unwrap();
        assert!(read_enabled(&s));
        s.meta_set(META_TELEMETRY_ENABLED, Some("0")).unwrap();
        assert!(!read_enabled(&s));
        s.meta_set(META_TELEMETRY_ENABLED, Some("1")).unwrap();
        assert!(read_enabled(&s));
    }

    #[test]
    fn install_id_is_uuid_v4_persistent_and_distinct_from_device_id() {
        let mut s = Store::open_in_memory().unwrap();
        let id1 = ensure_install_id(&mut s);
        let id2 = ensure_install_id(&mut s);
        assert_eq!(id1, id2);
        assert!(is_uuid_v4(&id1));
        assert_ne!(id1, s.device_id());
    }

    #[test]
    fn serialized_payload_contains_strictly_four_fields() {
        let mut s = Store::open_in_memory().unwrap();
        let payload = build_payload(&mut s);
        let val = serde_json::to_value(&payload).unwrap();
        let obj = val.as_object().unwrap();
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec!["app_version", "device_model", "install_id", "os_version"]
        );
        assert!(!payload.device_model.is_empty());
        assert!(!payload.os_version.is_empty());
        assert!(!payload.app_version.is_empty());
    }

    #[test]
    fn endpoint_validation_allows_https_and_loopback_only() {
        assert!(is_allowed_endpoint(DEFAULT_TELEMETRY_ENDPOINT));
        assert!(is_allowed_endpoint("http://127.0.0.1:7879/v1/ping"));
        assert!(!is_allowed_endpoint("http://example.com/v1/ping"));
        assert!(!is_allowed_endpoint("file:///etc/passwd"));
    }
}
