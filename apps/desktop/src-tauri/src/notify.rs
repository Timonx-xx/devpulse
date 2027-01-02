//! 桌面系统通知统一出口（Windows / macOS / Linux）：
//! - Windows 10/11 启动时自动注册当前用户 AUMID（`HKCU\Software\Classes\AppUserModelId\<identifier>`）
//!   并设置进程 AppUserModelID + 图标，确保 NSIS 安装包、便携版与自动更新后的版本均能可靠弹出系统横幅；
//! - Windows 下显式指定 `"Default"` 通知音效，避免 `notify-rust` 默认写入 `<audio silent="true"/>` 导致静默丢感知；
//! - 人在电脑前且主窗口在前台时静默；离开电脑后把没看到的通知汇总转发到本人的个人飞书机器人；
//! - 注册通知点击回调，点击横幅时（即使已最小化到系统托盘）自动恢复并聚焦主窗口。

use std::path::Path;
use std::sync::Mutex;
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
            .unwrap_or_else(|| "Miaomo".to_string());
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

/// 键鼠多久没动算离开电脑。
const AWAY_MS: i64 = 5 * 60_000;
/// 前台窗口在这段时间内有操作，视为正在看。
const WATCHING_MS: i64 = 60_000;
/// 没等到用户离开的通知最多保留多久。
const PENDING_TTL_MS: i64 = 30 * 60_000;
pub const META_AWAY_FEISHU: &str = "desktop_away_feishu";

static PENDING: Mutex<Vec<(i64, String)>> = Mutex::new(Vec::new());
static LAST_WATCHED: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// 距离上次键鼠操作的毫秒数；系统不提供时返回 None。
fn system_idle_ms() -> Option<i64> {
    #[cfg(target_os = "macos")]
    {
        #[link(name = "ApplicationServices", kind = "framework")]
        unsafe extern "C" {
            fn CGEventSourceSecondsSinceLastEventType(state: i32, event_type: u32) -> f64;
        }
        // 0 = 当前登录会话，u32::MAX = 任意输入事件；只读时长，不需要辅助功能权限
        let secs = unsafe { CGEventSourceSecondsSinceLastEventType(0, u32::MAX) };
        (secs.is_finite() && secs >= 0.0).then_some((secs * 1000.0) as i64)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::GetTickCount;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        let mut info = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
        (unsafe { GetLastInputInfo(&mut info) } != 0).then(|| unsafe { GetTickCount() }.wrapping_sub(info.dwTime) as i64)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        None
    }
}

#[derive(Debug, PartialEq)]
enum Away {
    /// 用户正在看主窗口，待转发的通知作废
    Seen,
    /// 已离开，立即转发
    Forward,
    /// 在电脑前但没看主窗口，继续等
    Wait,
}

fn presence(idle_ms: i64, foreground: bool) -> Away {
    if idle_ms >= AWAY_MS {
        Away::Forward
    } else if foreground && idle_ms < WATCHING_MS {
        Away::Seen
    } else {
        Away::Wait
    }
}

fn current_presence(app: &tauri::AppHandle) -> Away {
    let foreground = is_main_window_foreground(app);
    let now = devpulse_core::ids::now_ms();
    if foreground {
        LAST_WATCHED.store(now, Ordering::SeqCst);
    }
    // 取不到键鼠空闲时长的系统，以离开主窗口的时间代替
    let idle = system_idle_ms().unwrap_or_else(|| now - LAST_WATCHED.load(Ordering::SeqCst));
    presence(idle, foreground)
}

/// 发送系统横幅通知。`away` 为离开电脑时转发到飞书的一行摘要，不得包含正文、命令或本机路径；None 表示不转发。
pub fn send_system_notification(app: &tauri::AppHandle, title: &str, body: &str, away: Option<String>) {
    if !is_enabled() || current_presence(app) == Away::Seen {
        return;
    }
    if let Some(line) = away {
        let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        pending.push((devpulse_core::ids::now_ms(), line));
        let extra = pending.len().saturating_sub(100);
        pending.drain(..extra);
    }
    let _ = show_notification_raw(app, title, body);
}

/// 飞书汇总卡正文：先脱敏再截断，最多列 10 条。
fn digest(lines: &[(i64, String)]) -> String {
    let mut out: Vec<String> = lines
        .iter()
        .rev()
        .take(10)
        .map(|(_, l)| {
            let clean = devpulse_core::sanitize::scan_and_redact_text(l).redacted;
            format!("- {}", clean.replace(['\n', '\r'], " ").chars().take(120).collect::<String>())
        })
        .collect();
    if lines.len() > 10 {
        out.push(format!("- 另有 {} 条", lines.len() - 10));
    }
    out.join("\n")
}

/// 每 15 秒检查一次：用户离开后把没看到的通知合并成一张飞书卡片，发送失败下次再试。
pub fn spawn_away_forwarder(app: tauri::AppHandle, bot: crate::feishu::BotHandle, store: std::sync::Arc<Mutex<devpulse_core::store::Store>>) {
    LAST_WATCHED.store(devpulse_core::ids::now_ms(), Ordering::SeqCst);
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            let state = current_presence(&app);
            let batch = {
                let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
                let oldest = devpulse_core::ids::now_ms() - PENDING_TTL_MS;
                pending.retain(|(at, _)| *at > oldest);
                if state == Away::Seen {
                    pending.clear();
                }
                if state != Away::Forward || pending.is_empty() {
                    continue;
                }
                pending.clone()
            };
            if !is_enabled() || !away_feishu_enabled(&store.lock().unwrap_or_else(|e| e.into_inner())) || !bot.can_notify_owner() {
                continue;
            }
            match bot.send_notice(&format!("你离开时有 {} 条新通知", batch.len()), &digest(&batch)).await {
                Ok(()) => {
                    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
                    pending.retain(|p| !batch.contains(p));
                }
                Err(e) => devpulse_runner::oplog::warn("notify", &format!("离开通知转发飞书失败：{e}")),
            }
        }
    });
}

/// 默认开启；没有绑定个人飞书机器人时不起作用。
pub fn away_feishu_enabled(store: &devpulse_core::store::Store) -> bool {
    store.meta_get(META_AWAY_FEISHU).ok().flatten().as_deref() != Some("0")
}

/// 立即发送一条测试系统通知（不受主窗口前台静默规则限制），用于验证系统通知横幅是否正常。
pub fn send_test_notification(app: &tauri::AppHandle) -> Result<(), String> {
    show_notification_raw(
        app,
        "Miaomo 系统通知测试",
        "系统通知已就绪；任务完成、等待审批或收到协作消息时将及时提醒。",
    )
}

fn show_notification_raw(app: &tauri::AppHandle, title: &str, body: &str) -> Result<(), String> {
    let clean_title = title.trim();
    let title_str = if clean_title.is_empty() { "Miaomo" } else { clean_title };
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
    let icon_path = config_dir.join("miaomo-notify-icon.png");
    let need_write = std::fs::read(&icon_path)
        .map(|existing| existing.as_slice() != APP_ICON_PNG)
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
    fn away_rules() {
        assert_eq!(presence(1_000, true), Away::Seen);
        // 窗口在前台但人已离开，仍要提醒
        assert_eq!(presence(AWAY_MS, true), Away::Forward);
        assert_eq!(presence(AWAY_MS, false), Away::Forward);
        assert_eq!(presence(1_000, false), Away::Wait);
        assert_eq!(presence(WATCHING_MS, true), Away::Wait);
    }

    #[test]
    fn digest_is_bounded_and_single_line() {
        let many: Vec<_> = (0..12).map(|i| (i, format!("第{i}条\n换行"))).collect();
        let text = digest(&many);
        assert_eq!(text.lines().count(), 11);
        assert!(text.starts_with("- 第11条 换行") && text.ends_with("另有 2 条"));
    }

    #[test]
    fn system_idle_is_readable_on_desktop() {
        if cfg!(any(target_os = "macos", windows)) {
            assert!(system_idle_ms().is_some_and(|ms| ms >= 0));
        }
    }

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
