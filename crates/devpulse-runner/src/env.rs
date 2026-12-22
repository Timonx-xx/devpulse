//! 本机工具环境探测（移植自 v1 `agent/doctor.go` 思路）。
//!
//! GUI 启动（Finder / 开始菜单）时进程拿不到用户登录 Shell 的 PATH（nvm、Homebrew、npm 全局目录），
//! 因此首次使用时合并：当前 PATH + 登录 Shell PATH（Unix）/ 注册表 User+Machine PATH（Windows）+ 常见目录。

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

static TOOL_PATH: OnceLock<OsString> = OnceLock::new();

/// Windows 下禁止子进程弹出控制台窗口。
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 为 std 子进程统一设置“不弹窗”。
pub fn quiet_std(cmd: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// 为 tokio 子进程统一设置“不弹窗”。
pub fn quiet_tokio(cmd: &mut tokio::process::Command) -> &mut tokio::process::Command {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// 合并后的工具 PATH（进程内缓存）。
pub fn tool_path() -> &'static OsString {
    TOOL_PATH.get_or_init(compute_tool_path)
}

fn compute_tool_path() -> OsString {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push_all = |s: &OsString, dirs: &mut Vec<PathBuf>| {
        for d in std::env::split_paths(s) {
            if !d.as_os_str().is_empty() && !dirs.contains(&d) {
                dirs.push(d);
            }
        }
    };
    if let Some(p) = std::env::var_os("PATH") {
        push_all(&p, &mut dirs);
    }
    if let Some(p) = login_shell_path() {
        push_all(&p, &mut dirs);
    }
    for d in extra_dirs() {
        if d.is_dir() && !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    std::env::join_paths(dirs).unwrap_or_default()
}

fn extra_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    let home = home_dir();
    if cfg!(windows) {
        if let Some(a) = std::env::var_os("APPDATA") {
            v.push(PathBuf::from(a).join("npm"));
        }
        if let Some(l) = std::env::var_os("LOCALAPPDATA") {
            let l = PathBuf::from(l);
            v.push(l.join("Programs").join("Git").join("cmd"));
            v.push(l.join("pnpm"));
        }
        v.push(PathBuf::from(r"C:\Program Files\Git\cmd"));
        v.push(PathBuf::from(r"C:\Program Files\nodejs"));
    } else {
        v.push(PathBuf::from("/opt/homebrew/bin"));
        v.push(PathBuf::from("/usr/local/bin"));
        if let Some(h) = &home {
            v.push(h.join(".local/bin"));
            v.push(h.join(".cargo/bin"));
            v.push(h.join(".npm-global/bin"));
            v.push(h.join("Library/pnpm"));
        }
    }
    v
}

#[cfg(unix)]
fn login_shell_path() -> Option<OsString> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    // -i 才会加载 .zshrc（nvm 通常在这里）；用标记包裹避免 rc 中的输出污染。
    let mut child = std::process::Command::new(&shell)
        .args(["-ilc", "printf '__DP_PATH__%s__DP_END__' \"$PATH\""])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(30)),
            _ => {
                let _ = child.kill();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let start = s.find("__DP_PATH__")? + "__DP_PATH__".len();
    let end = s[start..].find("__DP_END__")? + start;
    Some(OsString::from(&s[start..end]))
}

#[cfg(windows)]
fn login_shell_path() -> Option<OsString> {
    let mut cmd = std::process::Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "[Environment]::GetEnvironmentVariable('Path','User') + ';' + [Environment]::GetEnvironmentVariable('Path','Machine')",
    ])
    .stdin(Stdio::null())
    .stderr(Stdio::null());
    let out = quiet_std(&mut cmd).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(OsString::from(String::from_utf8_lossy(&out.stdout).trim().to_string()))
}

/// 在合并 PATH 中查找可执行文件。
pub fn find_tool(name: &str) -> Option<PathBuf> {
    which::which_in(name, Some(tool_path()), std::env::current_dir().unwrap_or_default()).ok()
}
