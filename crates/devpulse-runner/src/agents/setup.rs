//! 终端只能运行内置注册表允许的安装或登录命令。调用方不传路径、参数或脚本。
use super::builtin_spec;
use serde::Deserialize;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Install,
    Login,
}

fn allowed(id: &str, action: Action, os: &str) -> Option<&'static str> {
    let spec = builtin_spec(id)?;
    if !matches!(os, "windows" | "macos") {
        return None;
    }
    match action {
        Action::Login => match id {
            "aider" => None,
            "gemini" => Some("gemini"),
            "qwen" => Some("qwen"),
            _ => Some(spec.login_hint),
        },
        Action::Install => match id {
            "codex" | "gemini" | "copilot" | "cline" | "kilo" | "amp" | "qwen" | "kimi"
            | "auggie" | "codebuddy" | "aider" => Some(spec.install_hint),
            "claude" if os == "windows" => Some("npm i -g @anthropic-ai/claude-code"),
            "opencode" if os == "windows" => Some("npm i -g opencode-ai"),
            "grok" if os == "macos" => Some("brew install grok"),
            "claude" | "opencode" | "cursor" | "goose" | "kiro" | "droid" if os == "macos" => {
                Some(spec.install_hint)
            }
            _ => None,
        },
    }
}

pub fn command(id: &str, action: Action) -> Option<&'static str> {
    allowed(id, action, std::env::consts::OS)
}

pub fn run(id: &str, action: Action) -> Result<(), String> {
    let line = command(id, action).ok_or("当前平台没有可执行的内置命令，请按安装说明操作")?;
    terminal(line)
}

#[cfg(target_os = "macos")]
fn terminal(line: &str) -> Result<(), String> {
    // 使用独立窗口，由 Terminal 提供用户的登录环境，不读取终端内容或凭据。
    const SCRIPT: &str = r#"on run argv
        set cmd to item 1 of argv
        tell application "Terminal"
            activate
            set jobTab to do script cmd
            delay 1
            repeat while busy of jobTab
                delay 1
            end repeat
        end tell
    end run"#;
    let status = std::process::Command::new("/usr/bin/osascript")
        .args(["-e", SCRIPT, line])
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("终端已关闭或自动化权限未开启，请检查终端并重新检测".into());
    }
    Ok(())
}

#[cfg(windows)]
fn terminal(line: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let root = std::env::var_os("SystemRoot").ok_or("未找到 Windows 系统目录")?;
    let exe =
        std::path::PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let line = line.replacen("npm i -g ", "npm.cmd i -g ", 1);
    let script = format!(
        r#"$u = [Environment]::GetEnvironmentVariable('Path','User')
$m = [Environment]::GetEnvironmentVariable('Path','Machine')
$npmDir = Join-Path $env:APPDATA 'npm'
$env:Path = (@($u, $m, $npmDir, $env:Path) | Where-Object {{ -not [string]::IsNullOrWhiteSpace($_) }}) -join ';'
{line}
if (-not $? -or ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0)) {{ Read-Host 'Command failed. Press Enter to close'; exit 1 }}"#
    );
    let mut process = std::process::Command::new(exe);
    if let Some(home) = std::env::var_os("USERPROFILE") {
        process.current_dir(home);
    }
    let status = process
        .creation_flags(0x00000010) // CREATE_NEW_CONSOLE
        .args(["-NoProfile", "-Command", &script])
        .status()
        .map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("终端命令未正常完成，请查看 PowerShell 提示".into());
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn terminal(_: &str) -> Result<(), String> {
    Err("当前平台请复制命令到终端执行".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn setup_only_resolves_builtin_actions() {
        for os in ["windows", "macos"] {
            assert_eq!(
                allowed("codebuddy", Action::Install, os),
                Some("npm i -g @tencent-ai/codebuddy-code")
            );
            assert_eq!(
                allowed("codebuddy", Action::Login, os),
                Some("codebuddy login")
            );
            assert_eq!(allowed("gemini", Action::Login, os), Some("gemini"));
            for id in ["custom", "codex; echo x", "codex login", ""] {
                assert!(allowed(id, Action::Login, os).is_none());
            }
            for spec in super::super::BUILTIN_AGENTS {
                for action in [Action::Install, Action::Login] {
                    if let Some(cmd) = allowed(spec.id, action, os) {
                        assert!(cmd.is_ascii() && !cmd.contains(['\n', '\r', ';', '&', '`', '$']));
                        assert!(
                            os != "windows"
                                || (!cmd.starts_with("curl ") && !cmd.starts_with("brew "))
                        );
                    }
                }
            }
        }
        assert_eq!(allowed("claude", Action::Install, "windows"), Some("npm i -g @anthropic-ai/claude-code"));
        assert_eq!(allowed("opencode", Action::Install, "windows"), Some("npm i -g opencode-ai"));
        assert!(allowed("aider", Action::Login, "macos").is_none());
        assert!(allowed("antigravity", Action::Install, "macos").is_none());
        assert!(allowed("codebuddy", Action::Login, "linux").is_none());
        assert!(serde_json::from_str::<Action>(r#""custom""#).is_err());
    }
}
