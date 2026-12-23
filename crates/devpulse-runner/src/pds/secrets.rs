//! PDS MCP 环境变量凭据读取与脱敏工具。
//!
//! 安全边界：
//! - PDS 仅作为可选只读 MCP 数据源插件，不参与登录鉴权。
//! - 令牌统一通过操作系统环境变量提供（默认 `DEVPULSE_PDS_MCP_TOKEN`），绝不落 SQLite，
//!   也不写入磁盘文件；内存中由 `SecretString` 托管并在析构时 `zeroize`。
//! - Windows 支持实时读取用户/系统注册表环境变量并提供一键打开系统环境变量窗口。

use std::fmt;
use std::sync::LazyLock;

use regex::Regex;
use zeroize::Zeroize;

/// 默认 PDS MCP 令牌环境变量名（对应 codex `bearer_token_env_var`）。
pub const DEFAULT_TOKEN_ENV_VAR: &str = "DEVPULSE_PDS_MCP_TOKEN";

/// 敏感字符串包装：Debug/Display 恒输出 `[REDACTED]`，析构时清零内存。
#[derive(Clone, Default)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// 校验环境变量名（字母或下划线开头，仅含字母、数字与下划线，最长 64 字符）。
pub fn is_valid_env_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    name.len() <= 64 && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 读取操作系统环境变量值（仅留在内存 `SecretString`）。
///
/// - Windows：优先实时读取 User/Machine 注册表环境变量，新建或修改后无需重启 DevPulse 即可生效，
///   未命中时回退当前进程环境。
/// - Unix：先读当前进程环境；GUI 启动未继承登录 Shell 环境时回退读取登录 Shell 的 `printenv`。
pub fn lookup_env_var(name: &str) -> Option<SecretString> {
    if !is_valid_env_var_name(name) {
        return None;
    }
    #[cfg(windows)]
    {
        if let Some(v) = lookup_windows_registry_env(name) {
            return Some(v);
        }
    }
    if let Ok(v) = std::env::var(name) {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return Some(SecretString::new(trimmed.to_string()));
        }
    }
    #[cfg(all(unix, not(test)))]
    {
        if let Some(v) = lookup_unix_login_shell_env(name) {
            return Some(v);
        }
    }
    None
}

#[cfg(windows)]
fn lookup_windows_registry_env(name: &str) -> Option<SecretString> {
    use std::process::Stdio;
    let script = format!(
        "$v=[Environment]::GetEnvironmentVariable('{name}','User'); if([string]::IsNullOrWhiteSpace($v)){{$v=[Environment]::GetEnvironmentVariable('{name}','Machine')}}; if(-not [string]::IsNullOrWhiteSpace($v)){{[Console]::Out.Write($v)}}"
    );
    let mut cmd = std::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let out = crate::env::quiet_std(&mut cmd).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!val.is_empty()).then(|| SecretString::new(val))
}

#[cfg(all(unix, not(test)))]
fn lookup_unix_login_shell_env(name: &str) -> Option<SecretString> {
    use std::process::Stdio;
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    // `name` 已由 `is_valid_env_var_name` 严格校验为 `[A-Za-z_][A-Za-z0-9_]*`
    let script = format!("printf '__DP_EV__%s__DP_END__' \"$(printenv {name} 2>/dev/null)\"");
    let mut child = std::process::Command::new(&shell)
        .args(["-ilc", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let start = s.find("__DP_EV__")? + "__DP_EV__".len();
    let end = s[start..].find("__DP_END__")? + start;
    let val = s[start..end].trim();
    (!val.is_empty()).then(|| SecretString::new(val.to_string()))
}

/// 一键打开系统环境变量设置（Windows 专用；非 Windows 返回指引提示）。
pub fn open_system_env_settings() -> Result<String, String> {
    #[cfg(windows)]
    {
        let primary = std::process::Command::new("rundll32.exe")
            .arg("sysdm.cpl,EditEnvironmentVariables")
            .spawn();
        if primary.is_ok() {
            return Ok("已打开 Windows 系统环境变量设置窗口".into());
        }
        std::process::Command::new("SystemPropertiesAdvanced.exe")
            .spawn()
            .map_err(|e| format!("无法打开系统环境变量设置：{e}"))?;
        Ok("已打开 Windows 系统属性（请点击“环境变量”）".into())
    }
    #[cfg(not(windows))]
    {
        Err("当前系统非 Windows：可复制下方 export 命令写入 ~/.zshrc 或 ~/.bashrc 后点“重新检测”".into())
    }
}

static TOKEN_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"(?i)(Bearer\s+)[A-Za-z0-9._\-]{6,}").unwrap(),
        Regex::new(r"(?i)(X-Internal-Secret\s*[:=]\s*)\S+").unwrap(),
        Regex::new(r"(?i)(token\s*[:=]\s*)\S+").unwrap(),
        Regex::new(r"\bpds_(?:live|test|mcp)_[A-Za-z0-9._\-]{6,}\b").unwrap(),
    ]
});

/// 脱敏任意错误文本，确保不会泄露当前环境变量令牌或常见凭据格式。
pub fn redact_text(input: &str, extra_secret: Option<&str>) -> String {
    let mut out = input.to_string();
    if let Some(sec) = extra_secret
        && sec.len() >= 6
    {
        out = out.replace(sec, "[REDACTED]");
    }
    for (i, re) in TOKEN_PATTERNS.iter().enumerate() {
        out = if i < 3 {
            re.replace_all(&out, "$1[REDACTED]").into_owned()
        } else {
            re.replace_all(&out, "[REDACTED]").into_owned()
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_string_and_redaction() {
        let tok = "pds_live_super_secret_token_987654";
        let s = SecretString::new(tok);
        assert_eq!(format!("{s:?}"), "[REDACTED]");
        assert_eq!(format!("{s}"), "[REDACTED]");

        let dirty = format!("401 Unauthorized: Bearer {tok} X-Internal-Secret: topsecret");
        let clean = redact_text(&dirty, Some(tok));
        assert!(!clean.contains(tok));
        assert!(!clean.contains("topsecret"));
        assert!(clean.contains("[REDACTED]"));
    }

    #[test]
    fn env_var_name_validation() {
        assert!(is_valid_env_var_name("DEVPULSE_PDS_MCP_TOKEN"));
        assert!(is_valid_env_var_name("_PDS_TOKEN_2"));
        assert!(!is_valid_env_var_name(""));
        assert!(!is_valid_env_var_name("123_BAD"));
        assert!(!is_valid_env_var_name("BAD-NAME"));
        assert!(!is_valid_env_var_name("BAD;rm -rf /"));
    }
}
