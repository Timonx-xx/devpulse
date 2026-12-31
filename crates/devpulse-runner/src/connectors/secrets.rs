//! 自定义连接器系统凭据库安全存储与脱敏工具。
//!
//! 安全边界：
//! - 令牌统一存于操作系统凭据库（macOS 系统钥匙串 / Windows 凭据管理器 / Linux 系统密钥环），
//!   **绝不落 SQLite `devpulse.db` 或任何明文磁盘文件**，不降级明文落盘，不进入同步日志。
//! - 内存中敏感值由 `SecretString` 托管，析构时自动 `zeroize`，`Debug`/`Display` 恒输出 `[REDACTED]`。
//! - macOS 经 `/usr/bin/security -i` 通过 stdin 写入，Linux 经 `secret-tool` 通过 stdin 写入，
//!   Windows 经 `advapi32.dll` 原生 `CredWriteW`/`CredReadW`/`CredDeleteW` 读写，全程不经命令行参数传密。

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};

use base64::Engine as _;
use regex::Regex;
use zeroize::Zeroize;

use crate::pds::secrets::SecretString;

pub const KEYRING_SERVICE: &str = "miaomo.connector";
pub const LEGACY_KEYRING_SERVICE: &str = "devpulse.connector";
#[cfg(windows)]
const WIN_CRED_PREFIX: &str = "miaomo:connector:";
#[cfg(windows)]
const LEGACY_WIN_CRED_PREFIX: &str = "devpulse:connector:";
const MAX_TOKEN_BYTES: usize = 4096;

/// 系统凭据库抽象（按连接器 ID 隔离存储令牌）。
pub trait ConnectorCredentialBackend: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn backend_label(&self) -> &'static str;
    fn load(&self, connector_id: &str) -> Result<Option<SecretString>, String>;
    fn save(&self, connector_id: &str, token: &str) -> Result<(), String>;
    fn delete(&self, connector_id: &str) -> Result<(), String>;
}

/// 校验凭据库账号标识（仅允许 ASCII 字母、数字、点、下划线、连字符，防命令/参数注入）。
pub fn is_valid_account_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn encode_token(token: &str) -> Result<String, String> {
    if token.len() > MAX_TOKEN_BYTES {
        return Err("连接器令牌过长，超出系统凭据库单条安全上限".into());
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(token.as_bytes()))
}

fn decode_token(encoded: &str) -> Result<SecretString, String> {
    let trimmed = encoded.trim();
    if trimmed.is_empty() {
        return Ok(SecretString::default());
    }
    let raw = zeroize::Zeroizing::new(
        base64::engine::general_purpose::STANDARD
            .decode(trimmed)
            .map_err(|_| "系统凭据库中的连接器令牌格式损坏，请重新保存".to_string())?,
    );
    let s = String::from_utf8(raw.to_vec())
        .map_err(|_| "系统凭据库中的连接器令牌编码损坏，请重新保存".to_string())?;
    Ok(SecretString::new(s))
}

/// 生产环境操作系统原生凭据库实现（优先读 `miaomo.connector`，兼容回退旧 `devpulse.connector`）。
pub struct SystemConnectorKeyring {
    service: String,
    legacy_service: Option<String>,
}

impl Default for SystemConnectorKeyring {
    fn default() -> Self {
        Self {
            service: KEYRING_SERVICE.to_string(),
            legacy_service: Some(LEGACY_KEYRING_SERVICE.to_string()),
        }
    }
}

impl ConnectorCredentialBackend for SystemConnectorKeyring {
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

    fn load(&self, connector_id: &str) -> Result<Option<SecretString>, String> {
        if !is_valid_account_id(connector_id) {
            return Err("连接器 ID 不合法，无法读取系统凭据库".into());
        }
        let encoded = match os_load(&self.service, connector_id)? {
            Some(v) => Some(v),
            None => match self.legacy_service.as_deref() {
                Some(legacy) => os_load(legacy, connector_id)?,
                None => None,
            },
        };
        let Some(encoded) = encoded else {
            return Ok(None);
        };
        let encoded = zeroize::Zeroizing::new(encoded);
        let secret = decode_token(&encoded)?;
        if secret.is_empty() {
            return Ok(None);
        }
        Ok(Some(secret))
    }

    fn save(&self, connector_id: &str, token: &str) -> Result<(), String> {
        if !is_valid_account_id(connector_id) {
            return Err("连接器 ID 不合法，无法写入系统凭据库".into());
        }
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return self.delete(connector_id);
        }
        let encoded = zeroize::Zeroizing::new(encode_token(trimmed)?);
        os_save(&self.service, connector_id, &encoded)
    }

    fn delete(&self, connector_id: &str) -> Result<(), String> {
        if !is_valid_account_id(connector_id) {
            return Ok(());
        }
        os_delete(&self.service, connector_id)?;
        if let Some(legacy) = self.legacy_service.as_deref() {
            let _ = os_delete(legacy, connector_id);
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn os_save(service: &str, account: &str, encoded_b64: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut script = zeroize::Zeroizing::new(format!(
        "add-generic-password -U -s {service} -a {account} -l \"Miaomo Connector\" -w {encoded_b64}\n"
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
            redact_connector_text(&stderr, None)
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
    if out.status.code() == Some(44)
        || stderr.contains("could not be found")
        || stderr.contains("SecKeychainSearchCopyNext")
    {
        return Ok(None);
    }
    Err(format!(
        "读取 macOS 系统钥匙串失败：{}",
        redact_connector_text(stderr.trim(), None)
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
        redact_connector_text(stderr.trim(), None)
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
        fn CredReadW(
            target_name: *const u16,
            cred_type: u32,
            flags: u32,
            credential: *mut *mut CredentialW,
        ) -> i32;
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
        let mut comment_w = wide("Miaomo Custom Connector Token");
        let mut blob = zeroize::Zeroizing::new(encoded_b64.as_bytes().to_vec());
        let cred = CredentialW {
            flags: 0,
            cred_type: CRED_TYPE_GENERIC,
            target_name: target_w.as_mut_ptr(),
            comment: comment_w.as_mut_ptr(),
            last_written: FileTime {
                low_date_time: 0,
                high_date_time: 0,
            },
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
                std::slice::from_raw_parts(cred.credential_blob, cred.credential_blob_size as usize)
                    .to_vec()
            };
            CredFree(ptr_cred.cast::<c_void>());
            bytes
        };
        let bytes = zeroize::Zeroizing::new(result);
        if bytes.is_empty() {
            return Ok(None);
        }
        let s = String::from_utf8(bytes.to_vec())
            .map_err(|_| "Windows 凭据管理器中的连接器凭据编码损坏，请重新保存".to_string())?;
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
fn win_target(service: &str, account: &str) -> String {
    let prefix = if service == LEGACY_KEYRING_SERVICE {
        LEGACY_WIN_CRED_PREFIX
    } else {
        WIN_CRED_PREFIX
    };
    format!("{prefix}{account}")
}

#[cfg(windows)]
fn os_save(service: &str, account: &str, encoded_b64: &str) -> Result<(), String> {
    win_cred::save(&win_target(service, account), account, encoded_b64)
}

#[cfg(windows)]
fn os_load(service: &str, account: &str) -> Result<Option<String>, String> {
    win_cred::load(&win_target(service, account))
}

#[cfg(windows)]
fn os_delete(service: &str, account: &str) -> Result<(), String> {
    win_cred::delete(&win_target(service, account))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn os_save(service: &str, account: &str, encoded_b64: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let mut child = Command::new("secret-tool")
        .args([
            "store",
            "--label=DevPulse Connector",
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
            redact_connector_text(stderr.trim(), None)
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
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if stderr.is_empty() {
        return Ok(None);
    }
    Err(format!(
        "读取 Linux 系统密钥环失败：{}",
        redact_connector_text(&stderr, None)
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
        redact_connector_text(&stderr, None)
    ))
}

/// 内存隔离凭据库（仅供单元测试使用，绝不触碰宿主机钥匙串）。
#[derive(Default)]
pub struct InMemoryConnectorKeyring {
    entries: Mutex<HashMap<String, String>>,
}

impl InMemoryConnectorKeyring {
    pub fn new() -> Self {
        Self::default()
    }
}

impl ConnectorCredentialBackend for InMemoryConnectorKeyring {
    fn backend_name(&self) -> &'static str {
        "memory_test_keyring"
    }

    fn backend_label(&self) -> &'static str {
        "系统凭据库（内存隔离）"
    }

    fn load(&self, connector_id: &str) -> Result<Option<SecretString>, String> {
        let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        Ok(g.get(connector_id).map(|s| SecretString::new(s.clone())))
    }

    fn save(&self, connector_id: &str, token: &str) -> Result<(), String> {
        let mut g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let trimmed = token.trim();
        if trimmed.is_empty() {
            g.remove(connector_id);
        } else {
            g.insert(connector_id.to_string(), trimmed.to_string());
        }
        Ok(())
    }

    fn delete(&self, connector_id: &str) -> Result<(), String> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(connector_id);
        Ok(())
    }
}

static SECRET_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"(?i)(Bearer\s+)[A-Za-z0-9._\-+/=]{6,}").unwrap(),
        Regex::new(r"(?i)(Authorization\s*[:=]\s*)\S+").unwrap(),
        Regex::new(r"(?i)(X-Internal-Secret\s*[:=]\s*)\S+").unwrap(),
        Regex::new(r"(?i)((?:api[_-]?key|access[_-]?token|token|password|secret)\s*[:=]\s*)\S+")
            .unwrap(),
        Regex::new(r"\bpds_(?:live|test|mcp)_[A-Za-z0-9._\-]{6,}\b").unwrap(),
        Regex::new(r"\bglsa_[A-Za-z0-9_]{10,}\b").unwrap(),
    ]
});

/// 脱敏连接器错误消息，确保不泄露令牌明文。
pub fn redact_connector_text(input: &str, secret: Option<&str>) -> String {
    let mut out = input.to_string();
    if let Some(tok) = secret
        && tok.len() >= 6
    {
        out = out.replace(tok, "[REDACTED]");
    }
    for (idx, re) in SECRET_PATTERNS.iter().enumerate() {
        out = if idx < 4 {
            re.replace_all(&out, "$1[REDACTED]").into_owned()
        } else {
            re.replace_all(&out, "[REDACTED]").into_owned()
        };
    }
    out
}
