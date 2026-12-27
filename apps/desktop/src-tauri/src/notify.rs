//! 桌面系统通知统一出口（Windows / macOS / Linux）：
//! - Windows 10/11 启动时自动注册当前用户 AUMID（`HKCU\Software\Classes\AppUserModelId\<identifier>`）
//!   并设置进程 AppUserModelID + 图标，确保 NSIS 安装包、便携版与自动更新后的版本均能可靠弹出系统横幅；
//! - Windows 下显式指定 `"Default"` 通知音效，避免 `notify-rust` 默认写入 `<audio silent="true"/>` 导致静默丢感知；
//! - 注册通知点击回调，点击横幅时（即使已最小化到系统托盘）自动恢复并聚焦主窗口。

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use tauri::Manager;
use tauri_plugin_notification::NotificationExt;

static AUMID_REGISTERED: AtomicBool = AtomicBool::new(false);
static NOTIFICATIONS_ENABLED: AtomicBool = AtomicBool::new(true);

#[cfg(windows)]
const APP_ICON_PNG: &[u8] = include_bytes!("../icons/128x128.png");

pub fn set_enabled(enabled: bool) {
    NOTIFICATIONS_ENABLED.store(enabled, Ordering::SeqCst);
}

pub fn is_enabled() -> bool {
    NOTIFICATIONS_ENABLED.load(Ordering::SeqCst)
}

pub fn is_aumid_registered() -> bool {
    AUMID_REGISTERED.load(Ordering::SeqCst)
}

/// 初始化系统通知链路（AUMID 注册与点击唤起主窗口）。
pub fn init(app: &tauri::AppHandle, config_dir: &Path) {
    #[cfg(windows)]
    {
        let identifier = app.config().identifier.clone();
        let display_name = app
            .config()
            .product_name
            .clone()
            .unwrap_or_else(|| "DevPulse".to_string());
        match register_windows_aumid(&identifier, &display_name, config_dir) {
            Ok(()) => AUMID_REGISTERED.store(true, Ordering::SeqCst),
            Err(e) => {
                AUMID_REGISTERED.store(false, Ordering::SeqCst);
                devpulse_runner::oplog::warn("notify", &format!("Windows AUMID 注册失败（将退回系统默认通知行为）：{e}"));
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = config_dir;
        AUMID_REGISTERED.store(true, Ordering::SeqCst);
    }

    let handle = app.clone();
    if let Err(e) = app.notification().on_action(move |_action| {
        crate::show_main_window(&handle);
    }) {
        devpulse_runner::oplog::warn("notify", &format!("注册通知点击回调失败：{e}"));
    }
}

/// 判断主窗口是否正在前台可见且已获焦。
pub fn is_main_window_foreground(app: &tauri::AppHandle) -> bool {
    let Some(w) = app.get_webview_window("main") else {
        return false;
    };
    let visible = w.is_visible().unwrap_or(false);
    let minimized = w.is_minimized().unwrap_or(false);
    let focused = w.is_focused().unwrap_or(false);
    visible && !minimized && focused
}

/// 发送系统横幅通知（主窗口不在前台/已最小化/在系统托盘时触发）。
pub fn send_system_notification(app: &tauri::AppHandle, title: &str, body: &str) {
    if !is_enabled() || is_main_window_foreground(app) {
        return;
    }
    let _ = show_notification_raw(app, title, body);
}

/// 立即发送一条测试系统通知（不受主窗口前台静默规则限制），用于验证系统通知横幅是否正常。
pub fn send_test_notification(app: &tauri::AppHandle) -> Result<(), String> {
    show_notification_raw(
        app,
        "DevPulse 系统通知测试",
        "系统通知已就绪；任务完成、等待审批或收到协作消息时将及时提醒。",
    )
}

fn show_notification_raw(app: &tauri::AppHandle, title: &str, body: &str) -> Result<(), String> {
    let clean_title = title.trim();
    let title_str = if clean_title.is_empty() { "DevPulse" } else { clean_title };
    let clean_body = body.trim();

    let mut builder = app.notification().builder().title(title_str);
    if !clean_body.is_empty() {
        builder = builder.body(clean_body);
    }
    #[cfg(windows)]
    {
        // notify-rust 4.19 在 Windows 上当 sound_name 为 None 时会输出 <audio silent="true"/>；
        // 显式指定 "Default" 以遵循系统默认横幅提示音。
        builder = builder.sound("Default");
    }
    builder.show().map_err(|e| {
        devpulse_runner::oplog::warn("notify", &format!("系统通知发送失败：{e}"));
        format!("系统通知发送失败：{e}")
    })
}

/// 判断 Hub 持久化用户事件是否需要弹出系统横幅（过滤纯内部同步指令）。
pub fn should_notify_hub_event(kind: &str) -> bool {
    !matches!(kind, "feishu_approval_decision")
}

#[cfg(windows)]
fn to_wide_null(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn register_windows_aumid(identifier: &str, display_name: &str, config_dir: &Path) -> Result<(), String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegSetValueExW,
    };
    use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;

    let _ = std::fs::create_dir_all(config_dir);
    let icon_path = config_dir.join("devpulse-notify-icon.png");
    let need_write = std::fs::metadata(&icon_path)
        .map(|m| m.len() != APP_ICON_PNG.len() as u64)
        .unwrap_or(true);
    if need_write {
        let _ = std::fs::write(&icon_path, APP_ICON_PNG);
    }
    let icon_uri = devpulse_runner::storage::strip_verbatim_prefix(&icon_path.to_string_lossy());

    let aumid_w = to_wide_null(identifier);
    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(aumid_w.as_ptr());
    }

    let subkey = format!("Software\\Classes\\AppUserModelId\\{identifier}");
    let subkey_w = to_wide_null(&subkey);
    let mut hkey: HKEY = std::ptr::null_mut();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey_w.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_WRITE,
            std::ptr::null(),
            &mut hkey,
            std::ptr::null_mut(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(format!("RegCreateKeyExW 返回错误码 {status}"));
    }

    let set_sz = |name: &str, value: &str| {
        let name_w = to_wide_null(name);
        let val_w = to_wide_null(value);
        unsafe {
            RegSetValueExW(
                hkey,
                name_w.as_ptr(),
                0,
                REG_SZ,
                val_w.as_ptr() as *const u8,
                (val_w.len() * std::mem::size_of::<u16>()) as u32,
            )
        }
    };

    let r1 = set_sz("DisplayName", display_name);
    let _ = set_sz("IconBackgroundColor", "0");
    if icon_path.is_file() {
        let _ = set_sz("IconUri", &icon_uri);
    }

    unsafe {
        RegCloseKey(hkey);
    }

    if r1 != ERROR_SUCCESS {
        return Err(format!("RegSetValueExW(DisplayName) 返回错误码 {r1}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_event_filter_skips_internal_approval_sync() {
        assert!(should_notify_hub_event("capsule"));
        assert!(should_notify_hub_event("capsule_status"));
        assert!(should_notify_hub_event("capsule_comment"));
        assert!(should_notify_hub_event("feishu_dispatch"));
        assert!(should_notify_hub_event("feishu_doc_event"));
        assert!(!should_notify_hub_event("feishu_approval_decision"));
    }
}
