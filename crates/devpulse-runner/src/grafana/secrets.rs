//! Grafana / Loki 系统凭据库安全存储与脱敏工具。
//!
//! 安全边界：
//! - Grafana 地址与只读令牌统一存于操作系统凭据库（macOS 钥匙串 / Windows 凭据管理器 / Linux 密钥环），
//!   **绝不落 SQLite `devpulse.db` 或任何明文磁盘文件**，不降级明文落盘，不进入同步日志。
//! - 内存中敏感值由 `GrafanaCredentials` / `SecretString` 托管，析构时自动 `zeroize`，
//!   `Debug`/`Display` 恒输出 `[REDACTED]`。
//! - macOS 经 `/usr/bin/security -i` 通过 stdin 写入，Linux 经 `secret-tool` 通过 stdin 写入，
//!   Windows 经 `advapi32.dll` 原生 `CredWriteW`/`CredReadW`/`CredDeleteW` 读写，全程不经命令行参数传密。

use std::fmt;
use std::sync::{LazyLock, Mutex};

use base64::Engine as _;
use regex::Regex;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

pub const KEYRING_SERVICE: &str = "miaomo.grafana";
pub const LEGACY_KEYRING_SERVICE: &str = "devpulse.grafana";
pub const KEYRING_ACCOUNT: &str = "default";
#[cfg(windows)]
const WIN_CRED_TARGET: &str = "miaomo:grafana:default";
#[cfg(windows)]
const LEGACY_WIN_CRED_TARGET: &str = "devpulse:grafana:default";
const MAX_CREDENTIAL_JSON_BYTES: usize = 2048;

/// 存于系统凭据库中的 Grafana 连接凭据（地址 + 只读令牌），析构时自动清零内存。
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GrafanaCredentials {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub token: String,
}

impl GrafanaCredentials {
    pub fn is_empty(&self) -> bool {
        self.url.trim().is_empty() && self.token.trim().is_empty()
    }

    pub fn has_token(&self) -> bool {
        !self.token.trim().is_empty()
    }
}

impl Drop for GrafanaCredentials {
    fn drop(&mut self) {
        self.url.zeroize();
        self.token.zeroize();
    }
}

impl fmt::Debug for GrafanaCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrafanaCredentials")
            .field("url", if self.url.is_empty() { &"" } else { &"[REDACTED]" })
            .field("token", if self.token.is_empty() { &"" } else { &"[REDACTED]" })
            .finish()
    }
}

/// 系统凭据库抽象，便于生产走 OS 原生凭据库、单测注入内存隔离实现。
pub trait CredentialBackend: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn backend_label(&self) -> &'static str;
    fn load(&self) -> Result<Option<GrafanaCredentials>, String>;
    fn save(&self, creds: &GrafanaCredentials) -> Result<(), String>;
    fn delete(&self) -> Result<(), String>;
}

/// 编码为纯 ASCII Base64（无换行、无空格，便于安全通过各平台凭据库存取）。
pub fn encode_credentials(creds: &GrafanaCredentials) -> Result<String, String> {
    let json = zeroize::Zeroizing::new(
        serde_json::to_vec(creds).map_err(|e| format!("编码 Grafana 凭据失败：{e}"))?,
    );
    if json.len() > MAX_CREDENTIAL_JSON_BYTES {
        return Err("Grafana 地址或令牌过长，超出系统凭据库单条安全上限".into());
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(json.as_slice()))
}

pub fn decode_credentials(encoded: &str) -> Result<GrafanaCredentials, String> {
    let trimmed = encoded.trim();
    if trimmed.is_empty() {
        return Ok(GrafanaCredentials::default());
    }
    let raw = zeroize::Zeroizing::new(
        base64::engine::general_purpose::STANDARD
            .decode(trimmed)
            .map_err(|_| "系统凭据库中的 Grafana 凭据格式损坏，请重新保存".to_string())?,
    );
    serde_json::from_slice::<GrafanaCredentials>(raw.as_slice())
        .map_err(|_| "系统凭据库中的 Grafana 凭据解析失败，请重新保存".to_string())
}

/// 生产环境系统凭据库实现：
/// - macOS：系统钥匙串（Keychain）
/// - Windows：Windows 凭据管理器（Credential Manager / DPAPI）
/// - Linux：系统密钥环（Secret Service / `secret-tool`）
pub struct SystemCredentialBackend {
    service: String,
    legacy_service: Option<String>,
    account: String,
}

impl Default for SystemCredentialBackend {
    fn default() -> Self {
        Self {
            service: KEYRING_SERVICE.into(),
            legacy_service: Some(LEGACY_KEYRING_SERVICE.into()),
            account: KEYRING_ACCOUNT.into(),
        }
    }
}

impl SystemCredentialBackend {
    pub fn new(service: impl Into<String>, account: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            legacy_service: None,
            account: account.into(),
        }
    }
}

impl CredentialBackend for SystemCredentialBackend {
    fn backend_name(&self) -> &'static str {
        #[cfg(target_os = "macos")]
        {
            "macos_keychain"
        }
        #[cfg(windows)]
        {
            "windows_credential_manager"
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            "linux_secret_service"
        }
    }

    fn backend_label(&self) -> &'static str {
        #[cfg(target_os = "macos")]
        {
            "macOS 系统钥匙串"
        }
        #[cfg(windows)]
        {
            "Windows 凭据管理器"
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            "Linux 系统密钥环"
        }
    }

    fn load(&self) -> Result<Option<GrafanaCredentials>, String> {
        let encoded = match os_load(&self.service, &self.account)? {
            Some(v) => Some(v),
            None => match self.legacy_service.as_deref() {
                Some(legacy) => os_load(legacy, &self.account)?,
                None => None,
            },
        };
        let Some(encoded) = encoded else {
            return Ok(None);
        };
        let encoded = zeroize::Zeroizing::new(encoded);
        let creds = decode_credentials(&encoded)?;
        if creds.is_empty() {
            return Ok(None);
        }
        Ok(Some(creds))
    }

    fn save(&self, creds: &GrafanaCredentials) -> Result<(), String> {
        if creds.is_empty() {
            return self.delete();
        }
        let encoded = zeroize::Zeroizing::new(encode_credentials(creds)?);
        os_save(&self.service, &self.account, &encoded)
    }

    fn delete(&self) -> Result<(), String> {
        os_delete(&self.service, &self.account)?;
        if let Some(legacy) = self.legacy_service.as_deref() {
            let _ = os_delete(legacy, &self.account);
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn os_save(service: &str, account: &str, encoded_b64: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    // 使用 `security -i` 通过 stdin 传递命令，绝不把凭据暴露在进程命令行参数（ps）中。
    // encoded_b64 为纯 ASCII Base64（[A-Za-z0-9+/=]），不存在转义或注入风险。
    let mut script = zeroize::Zeroizing::new(format!(
        "add-generic-password -U -s {service} -a {account} -l \"Miaomo Grafana\" -w {encoded_b64}\n"
    ));
    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法调用 macOS 钥匙串（/usr/bin/security）：{e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(script.as_bytes())
            .map_err(|e| format!("写入 macOS 钥匙串失败：{e}"))?;
    }
    script.zeroize();
    let out = child
        .wait_with_output()
        .map_err(|e| format!("等待 macOS 钥匙串响应失败：{e}"))?;
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() || !stderr.is_empty() {
        let detail = if stderr.is_empty() {
            format!("退出码 {:?}", out.status.code())
        } else {
            redact_grafana_text(&stderr, None, None)
        };
        return Err(format!("写入 macOS 系统钥匙串失败（不降级明文落盘）：{detail}"));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn os_load(service: &str, account: &str) -> Result<Option<String>, String> {
    use std::process::{Command, Stdio};

    let out = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", service, "-a", account, "-w"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("无法读取 macOS 钥匙串：{e}"))?;
    if out.status.success() {
        let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return Ok((!val.is_empty()).then_some(val));
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    // macOS security 返回 44 表示项不存在
    if out.status.code() == Some(44)
        || stderr.contains("could not be found")
        || stderr.contains("SecKeychainSearchCopyNext")
    {
        return Ok(None);
    }
    Err(format!(
        "读取 macOS 系统钥匙串失败：{}",
        redact_grafana_text(stderr.trim(), None, None)
    ))
}

#[cfg(target_os = "macos")]
fn os_delete(service: &str, account: &str) -> Result<(), String> {
    use std::process::{Command, Stdio};

    let out = Command::new("/usr/bin/security")
        .args(["delete-generic-password", "-s", service, "-a", account])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("无法删除 macOS 钥匙串条目：{e}"))?;
    if out.status.success() || out.status.code() == Some(44) {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("could not be found") {
        return Ok(());
    }
    Err(format!(
        "清除 macOS 系统钥匙串条目失败：{}",
        redact_grafana_text(stderr.trim(), None, None)
    ))
}

#[cfg(windows)]
mod win_cred {
    use std::ffi::c_void;
    use std::ptr;

    const CRED_TYPE_GENERIC: u32 = 1;
    const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;
    const ERROR_NOT_FOUND: u32 = 1168;

    #[repr(C)]
    struct FileTime {
        low_date_time: u32,
        high_date_time: u32,
    }

    #[repr(C)]
    struct CredentialW {
        flags: u32,
        cred_type: u32,
        target_name: *mut u16,
        comment: *mut u16,
        last_written: FileTime,
        credential_blob_size: u32,
        credential_blob: *mut u8,
        persist: u32,
        attribute_count: u32,
        attributes: *mut c_void,
        target_alias: *mut u16,
        user_name: *mut u16,
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn CredWriteW(credential: *const CredentialW, flags: u32) -> i32;
        fn CredReadW(target_name: *const u16, cred_type: u32, flags: u32, credential: *mut *mut CredentialW) -> i32;
        fn CredDeleteW(target_name: *const u16, cred_type: u32, flags: u32) -> i32;
        fn CredFree(buffer: *mut c_void);
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLastError() -> u32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn save(target: &str, account: &str, encoded_b64: &str) -> Result<(), String> {
        let mut target_w = wide(target);
        let mut user_w = wide(account);
        let mut comment_w = wide("Miaomo Grafana Read-Only Credentials");
        let mut blob = zeroize::Zeroizing::new(encoded_b64.as_bytes().to_vec());
        let cred = CredentialW {
            flags: 0,
            cred_type: CRED_TYPE_GENERIC,
            target_name: target_w.as_mut_ptr(),
            comment: comment_w.as_mut_ptr(),
            last_written: FileTime { low_date_time: 0, high_date_time: 0 },
            credential_blob_size: blob.len() as u32,
            credential_blob: blob.as_mut_ptr(),
            persist: CRED_PERSIST_LOCAL_MACHINE,
            attribute_count: 0,
            attributes: ptr::null_mut(),
            target_alias: ptr::null_mut(),
            user_name: user_w.as_mut_ptr(),
        };
        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!("写入 Windows 凭据管理器失败（错误码 {err}，不降级明文落盘）"));
        }
        Ok(())
    }

    pub fn load(target: &str) -> Result<Option<String>, String> {
        let target_w = wide(target);
        let mut ptr_cred: *mut CredentialW = ptr::null_mut();
        let ok = unsafe { CredReadW(target_w.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr_cred) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Ok(None);
            }
            return Err(format!("读取 Windows 凭据管理器失败（错误码 {err}）"));
        }
        if ptr_cred.is_null() {
            return Ok(None);
        }
        let result = unsafe {
            let cred = &*ptr_cred;
            let bytes = if cred.credential_blob.is_null() || cred.credential_blob_size == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(cred.credential_blob, cred.credential_blob_size as usize).to_vec()
            };
            CredFree(ptr_cred.cast::<c_void>());
            bytes
        };
        let bytes = zeroize::Zeroizing::new(result);
        if bytes.is_empty() {
            return Ok(None);
        }
        let s = String::from_utf8(bytes.to_vec())
            .map_err(|_| "Windows 凭据管理器中的 Grafana 凭据编码损坏，请重新保存".to_string())?;
        Ok(Some(s))
    }

    pub fn delete(target: &str) -> Result<(), String> {
        let target_w = wide(target);
        let ok = unsafe { CredDeleteW(target_w.as_ptr(), CRED_TYPE_GENERIC, 0) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_NOT_FOUND {
                return Ok(());
            }
            return Err(format!("清除 Windows 凭据管理器条目失败（错误码 {err}）"));
        }
        Ok(())
    }
}

#[cfg(windows)]
fn win_target(service: &str) -> &'static str {
    if service == LEGACY_KEYRING_SERVICE {
        LEGACY_WIN_CRED_TARGET
    } else {
        WIN_CRED_TARGET
    }
}

#[cfg(windows)]
fn os_save(service: &str, account: &str, encoded_b64: &str) -> Result<(), String> {
    win_cred::save(win_target(service), account, encoded_b64)
}

#[cfg(windows)]
fn os_load(service: &str, _account: &str) -> Result<Option<String>, String> {
    win_cred::load(win_target(service))
}

#[cfg(windows)]
fn os_delete(service: &str, _account: &str) -> Result<(), String> {
    win_cred::delete(win_target(service))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn os_save(service: &str, account: &str, encoded_b64: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new("secret-tool")
        .args([
            "store",
            "--label=Miaomo Grafana",
            "service",
            service,
            "account",
            account,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("未检测到 Linux 系统密钥环工具 secret-tool（不降级明文落盘）：{e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(encoded_b64.as_bytes())
            .map_err(|e| format!("写入 Linux 系统密钥环失败：{e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("等待 Linux 系统密钥环响应失败：{e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "写入 Linux 系统密钥环失败（不降级明文落盘）：{}",
            redact_grafana_text(stderr.trim(), None, None)
        ));
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn os_load(service: &str, account: &str) -> Result<Option<String>, String> {
    use std::process::{Command, Stdio};

    let out = Command::new("secret-tool")
        .args(["lookup", "service", service, "account", account])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("未检测到 Linux 系统密钥环工具 secret-tool：{e}"))?;
    if out.status.success() {
        let val = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return Ok((!val.is_empty()).then_some(val));
    }
    // secret-tool lookup 查不到时返回 1 且 stderr 为空
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if stderr.is_empty() {
        return Ok(None);
    }
    Err(format!(
        "读取 Linux 系统密钥环失败：{}",
        redact_grafana_text(&stderr, None, None)
    ))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn os_delete(service: &str, account: &str) -> Result<(), String> {
    use std::process::{Command, Stdio};

    let out = Command::new("secret-tool")
        .args(["clear", "service", service, "account", account])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("未检测到 Linux 系统密钥环工具 secret-tool：{e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if stderr.is_empty() {
        return Ok(());
    }
    Err(format!(
        "清除 Linux 系统密钥环条目失败：{}",
        redact_grafana_text(&stderr, None, None)
    ))
}

/// 内存隔离凭据库（仅供单元测试使用，绝不落盘、绝不触碰宿主机钥匙串）。
#[derive(Default)]
pub struct InMemoryCredentialBackend {
    slot: Mutex<Option<GrafanaCredentials>>,
}

impl InMemoryCredentialBackend {
    pub fn new() -> Self {
        Self::default()
    }
}

impl CredentialBackend for InMemoryCredentialBackend {
    fn backend_name(&self) -> &'static str {
        "memory_test_keyring"
    }

    fn backend_label(&self) -> &'static str {
        "系统凭据库（内存隔离）"
    }

    fn load(&self) -> Result<Option<GrafanaCredentials>, String> {
        Ok(self.slot.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    fn save(&self, creds: &GrafanaCredentials) -> Result<(), String> {
        let mut g = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if creds.is_empty() {
            *g = None;
        } else {
            *g = Some(creds.clone());
        }
        Ok(())
    }

    fn delete(&self) -> Result<(), String> {
        *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }
}

/// 规范化 Grafana 地址（仅允许 http/https，自动剥离 URL 中的 `user:pass@` 与尾斜杠）。
pub fn sanitize_grafana_url(raw: &str) -> Result<String, String> {
    let mut parsed = url::Url::parse(raw.trim())
        .map_err(|_| "Grafana 地址格式不正确，请输入完整的 http:// 或 https:// URL".to_string())?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return Err("Grafana 地址仅支持 http:// 或 https:// 协议".into()),
    }
    if parsed.host_str().is_none() {
        return Err("Grafana 地址缺少主机名".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
    }
    parsed.set_query(None);
    parsed.set_fragment(None);
    Ok(parsed.to_string().trim_end_matches('/').to_string())
}

static GRAFANA_SECRET_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"(?i)(Bearer\s+)[A-Za-z0-9._\-+/=]{6,}").unwrap(),
        Regex::new(r"(?i)(Authorization\s*[:=]\s*)\S+").unwrap(),
        Regex::new(r"(?i)((?:api[_-]?key|access[_-]?token|token|password|secret)\s*[:=]\s*)\S+").unwrap(),
        Regex::new(r"\bglsa_[A-Za-z0-9_]{10,}\b").unwrap(),
        Regex::new(r"\bglc_[A-Za-z0-9._\-+/=]{10,}\b").unwrap(),
        Regex::new(r"\beyJrIjoi[A-Za-z0-9._\-+/=]{10,}\b").unwrap(),
    ]
});

/// 脱敏任意错误文本或日志片段，确保不泄露 Grafana 只读令牌与常见密钥形态。
pub fn redact_grafana_text(input: &str, token: Option<&str>, _url: Option<&str>) -> String {
    let mut out = input.to_string();
    if let Some(tok) = token
        && tok.len() >= 6
    {
        out = out.replace(tok, "[REDACTED]");
    }
    for (idx, re) in GRAFANA_SECRET_PATTERNS.iter().enumerate() {
        out = if idx < 3 {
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
    fn credentials_encode_decode_debug_redacted_and_url_sanitized() {
        let creds = GrafanaCredentials {
            url: sanitize_grafana_url("https://admin:secret@grafana.internal:3000/sub/?a=1#frag").unwrap(),
            token: "glsa_readonly_token_abc123456789".into(),
        };
        assert_eq!(creds.url, "https://grafana.internal:3000/sub");
        assert!(!format!("{creds:?}").contains("glsa_readonly_token"));
        assert!(!format!("{creds:?}").contains("grafana.internal"));

        let encoded = encode_credentials(&creds).unwrap();
        assert!(!encoded.contains('\n'));
        assert!(!encoded.contains(' '));
        let decoded = decode_credentials(&encoded).unwrap();
        assert_eq!(decoded, creds);

        let dirty = format!("401 Bearer {} token=abc123456 glc_xyz9876543210", creds.token);
        let clean = redact_grafana_text(&dirty, Some(&creds.token), Some(&creds.url));
        assert!(!clean.contains("glsa_readonly_token"));
        assert!(!clean.contains("abc123456"));
        assert!(!clean.contains("glc_xyz9876543210"));
        assert!(clean.contains("[REDACTED]"));
    }

    #[test]
    fn rejects_invalid_grafana_urls() {
        assert!(sanitize_grafana_url("ftp://grafana.internal").is_err());
        assert!(sanitize_grafana_url("not-a-url").is_err());
        assert!(sanitize_grafana_url("https://").is_err());
    }
}
