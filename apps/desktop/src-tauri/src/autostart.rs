//! 桌面端开机自启管理（Windows / macOS / Linux）：
//! - Windows：读写 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 的 `DevPulse` 项（当前用户，无需管理员权限），
//!   支持附加 `--minimized` 启动参数以开机直接静默驻留托盘；
//! - macOS：管理 `~/Library/LaunchAgents/dev.devpulse.workbench.plist`；
//! - Linux：管理 `~/.config/autostart/dev.devpulse.workbench.desktop`。

use serde::Serialize;

#[allow(dead_code)]
pub const APP_NAME: &str = "DevPulse";
pub const APP_IDENTIFIER: &str = "dev.devpulse.workbench";
pub const MINIMIZED_ARG: &str = "--minimized";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AutostartState {
    pub enabled: bool,
    pub start_minimized: bool,
    pub supported: bool,
    pub mechanism: String,
}

/// 判断启动参数中是否包含静默驻留托盘标记（`--minimized`）。
pub fn has_minimized_arg(args: &[String]) -> bool {
    args.iter().any(|a| a == MINIMIZED_ARG)
}

/// 构造 Windows `HKCU\...\Run` 启动命令（对含空格路径加双引号，可选 `--minimized`）。
#[allow(dead_code)]
pub fn format_windows_run_command(exe_path: &str, start_minimized: bool) -> String {
    let trimmed = devpulse_runner::storage::strip_verbatim_prefix(exe_path).trim().to_string();
    let quoted = format!("\"{}\"", trimmed.trim_matches('"'));
    if start_minimized {
        format!("{quoted} {MINIMIZED_ARG}")
    } else {
        quoted
    }
}

/// 解析 Windows `Run` 注册表值是否配置了 `--minimized`。
#[allow(dead_code)]
pub fn parse_windows_run_minimized(raw: &str) -> bool {
    raw.split_whitespace().any(|tok| tok == MINIMIZED_ARG)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// 生成 macOS LaunchAgent plist 内容。
#[allow(dead_code)]
pub fn build_macos_launch_agent_plist(label: &str, exe_path: &str, start_minimized: bool) -> String {
    let mut args = format!("    <string>{}</string>\n", xml_escape(exe_path));
    if start_minimized {
        args.push_str(&format!("    <string>{MINIMIZED_ARG}</string>\n"));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
{args}  </array>
  <key>RunAtLoad</key>
  <true/>
</dict>
</plist>
"#,
        label = xml_escape(label),
        args = args
    )
}

/// 生成 Linux XDG autostart `.desktop` 文件内容。
#[allow(dead_code)]
pub fn build_linux_desktop_entry(exe_path: &str, start_minimized: bool) -> String {
    let exec = if start_minimized {
        format!("\"{}\" {MINIMIZED_ARG}", exe_path.trim_matches('"'))
    } else {
        format!("\"{}\"", exe_path.trim_matches('"'))
    };
    format!(
        "[Desktop Entry]\nType=Application\nVersion=1.0\nName={APP_NAME}\nComment=DevPulse 研发工作台\nExec={exec}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    )
}

fn current_exe_string() -> Result<String, String> {
    let p = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径：{e}"))?;
    Ok(devpulse_runner::storage::strip_verbatim_prefix(&p.to_string_lossy()))
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RegCloseKey, RegCreateKeyExW,
        RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };

    const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
    }

    pub fn get_state() -> AutostartState {
        let subkey_w = to_wide_null(RUN_SUBKEY);
        let value_w = to_wide_null(APP_NAME);
        let mut hkey: HKEY = std::ptr::null_mut();
        let open_res = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey_w.as_ptr(),
                0,
                KEY_READ,
                &mut hkey,
            )
        };
        if open_res != ERROR_SUCCESS {
            return AutostartState {
                enabled: false,
                start_minimized: true,
                supported: true,
                mechanism: "Windows HKCU Run".into(),
            };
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
        let mut raw_str = None;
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
                raw_str = Some(String::from_utf16_lossy(&buf[..len]));
            }
        }
        unsafe {
            RegCloseKey(hkey);
        }
        let enabled = raw_str.as_deref().is_some_and(|s| !s.trim().is_empty());
        let start_minimized = raw_str
            .as_deref()
            .map(parse_windows_run_minimized)
            .unwrap_or(true);
        AutostartState {
            enabled,
            start_minimized,
            supported: true,
            mechanism: "Windows HKCU Run".into(),
        }
    }

    pub fn set_state(enabled: bool, start_minimized: bool) -> Result<AutostartState, String> {
        let subkey_w = to_wide_null(RUN_SUBKEY);
        let value_w = to_wide_null(APP_NAME);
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
            return Err(format!("无法打开 Windows 启动项注册表（错误码 {status}）"));
        }

        let res = if enabled {
            let exe = current_exe_string()?;
            let cmd = format_windows_run_command(&exe, start_minimized);
            let cmd_w = to_wide_null(&cmd);
            let r = unsafe {
                RegSetValueExW(
                    hkey,
                    value_w.as_ptr(),
                    0,
                    REG_SZ,
                    cmd_w.as_ptr() as *const u8,
                    (cmd_w.len() * std::mem::size_of::<u16>()) as u32,
                )
            };
            if r != ERROR_SUCCESS {
                Err(format!("写入 Windows 开机自启注册表失败（错误码 {r}）"))
            } else {
                Ok(())
            }
        } else {
            let r = unsafe { RegDeleteValueW(hkey, value_w.as_ptr()) };
            if r != ERROR_SUCCESS && r != ERROR_FILE_NOT_FOUND {
                Err(format!("移除 Windows 开机自启注册表失败（错误码 {r}）"))
            } else {
                Ok(())
            }
        };

        unsafe {
            RegCloseKey(hkey);
        }
        res?;
        Ok(AutostartState {
            enabled,
            start_minimized,
            supported: true,
            mechanism: "Windows HKCU Run".into(),
        })
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::path::PathBuf;

    fn plist_path() -> Result<PathBuf, String> {
        let home = devpulse_runner::env::home_dir()
            .ok_or_else(|| "无法定位当前用户主目录".to_string())?;
        Ok(home
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{APP_IDENTIFIER}.plist")))
    }

    pub fn get_state() -> AutostartState {
        let Ok(p) = plist_path() else {
            return AutostartState {
                enabled: false,
                start_minimized: true,
                supported: false,
                mechanism: "macOS LaunchAgent".into(),
            };
        };
        let raw = std::fs::read_to_string(&p).ok();
        let enabled = raw.is_some();
        let start_minimized = raw
            .as_deref()
            .map(|s| s.contains(MINIMIZED_ARG))
            .unwrap_or(true);
        AutostartState {
            enabled,
            start_minimized,
            supported: true,
            mechanism: "macOS LaunchAgent".into(),
        }
    }

    pub fn set_state(enabled: bool, start_minimized: bool) -> Result<AutostartState, String> {
        let p = plist_path()?;
        if enabled {
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("创建 LaunchAgents 目录失败：{e}"))?;
            }
            let exe = current_exe_string()?;
            let content = build_macos_launch_agent_plist(APP_IDENTIFIER, &exe, start_minimized);
            std::fs::write(&p, content).map_err(|e| format!("写入开机自启配置失败：{e}"))?;
        } else if p.exists() {
            std::fs::remove_file(&p).map_err(|e| format!("移除开机自启配置失败：{e}"))?;
        }
        Ok(AutostartState {
            enabled,
            start_minimized,
            supported: true,
            mechanism: "macOS LaunchAgent".into(),
        })
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use super::*;
    use std::path::PathBuf;

    fn desktop_path() -> Result<PathBuf, String> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| devpulse_runner::env::home_dir().map(|h| h.join(".config")))
            .ok_or_else(|| "无法定位用户配置目录".to_string())?;
        Ok(base.join("autostart").join(format!("{APP_IDENTIFIER}.desktop")))
    }

    pub fn get_state() -> AutostartState {
        let Ok(p) = desktop_path() else {
            return AutostartState {
                enabled: false,
                start_minimized: true,
                supported: false,
                mechanism: "XDG Autostart".into(),
            };
        };
        let raw = std::fs::read_to_string(&p).ok();
        let enabled = raw.is_some();
        let start_minimized = raw
            .as_deref()
            .map(|s| s.contains(MINIMIZED_ARG))
            .unwrap_or(true);
        AutostartState {
            enabled,
            start_minimized,
            supported: true,
            mechanism: "XDG Autostart".into(),
        }
    }

    pub fn set_state(enabled: bool, start_minimized: bool) -> Result<AutostartState, String> {
        let p = desktop_path()?;
        if enabled {
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("创建 autostart 目录失败：{e}"))?;
            }
            let exe = current_exe_string()?;
            let content = build_linux_desktop_entry(&exe, start_minimized);
            std::fs::write(&p, content).map_err(|e| format!("写入开机自启配置失败：{e}"))?;
        } else if p.exists() {
            std::fs::remove_file(&p).map_err(|e| format!("移除开机自启配置失败：{e}"))?;
        }
        Ok(AutostartState {
            enabled,
            start_minimized,
            supported: true,
            mechanism: "XDG Autostart".into(),
        })
    }
}

pub fn get_state() -> AutostartState {
    platform::get_state()
}

pub fn set_state(enabled: bool, start_minimized: bool) -> Result<AutostartState, String> {
    platform::set_state(enabled, start_minimized)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_parses_windows_run_command() {
        let cmd_min = format_windows_run_command(
            r"\\?\C:\Users\Alice Smith\AppData\Local\DevPulse\DevPulse.exe",
            true,
        );
        assert_eq!(
            cmd_min,
            r#""C:\Users\Alice Smith\AppData\Local\DevPulse\DevPulse.exe" --minimized"#
        );
        assert!(parse_windows_run_minimized(&cmd_min));

        let cmd_normal = format_windows_run_command(r"D:\Apps\DevPulse.exe", false);
        assert_eq!(cmd_normal, r#""D:\Apps\DevPulse.exe""#);
        assert!(!parse_windows_run_minimized(&cmd_normal));
    }

    #[test]
    fn detects_minimized_cli_arg() {
        assert!(has_minimized_arg(&["DevPulse.exe".into(), "--minimized".into()]));
        assert!(!has_minimized_arg(&["DevPulse.exe".into(), "--git-hook".into()]));
    }

    #[test]
    fn builds_valid_macos_plist_and_linux_desktop_entry() {
        let plist = build_macos_launch_agent_plist(
            APP_IDENTIFIER,
            "/Applications/DevPulse & Tools.app/Contents/MacOS/DevPulse",
            true,
        );
        assert!(plist.contains("<string>dev.devpulse.workbench</string>"));
        assert!(plist.contains("DevPulse &amp; Tools.app"));
        assert!(plist.contains("<string>--minimized</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>"));

        let desktop = build_linux_desktop_entry("/usr/bin/devpulse", true);
        assert!(desktop.contains("Exec=\"/usr/bin/devpulse\" --minimized"));
        assert!(desktop.contains("X-GNOME-Autostart-enabled=true"));
    }
}
