//! PDS MCP 令牌安全存储与跨平台环境变量读取。
//!
//! 安全边界：
//! - PDS 仅作为可选只读 MCP 数据源插件，不参与任何登录鉴权。
//! - Unix（macOS / Linux）默认使用纯 Rust SHA-256 CTR + HMAC-SHA256 加密保险箱
//!   （`.pds-vault.enc` / `.pds-vault.key`，Unix 强制 0600 权限，析构 `zeroize`）。
//! - Windows 凭据走系统环境变量（默认 `DEVPULSE_PDS_MCP_TOKEN`），绝不落 SQLite，
//!   也不写入磁盘凭据文件；支持即时读取用户/系统注册表环境变量，改完无需重启应用。
//! - `SecretString` 的 Debug/Display 恒输出 `[REDACTED]`，日志与报错统一脱敏。

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use base64::Engine as _;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroize;

const VAULT_FILE: &str = ".pds-vault.enc";
const KEY_FILE: &str = ".pds-vault.key";

/// 默认的 PDS MCP 令牌环境变量名（与 `codex` 的 `bearer_token_env_var` 对齐）。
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

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct PdsSecrets {
    #[serde(default)]
    pub token: Option<String>,
}

impl Drop for PdsSecrets {
    fn drop(&mut self) {
        if let Some(s) = self.token.as_mut() {
            s.zeroize();
        }
    }
}

impl fmt::Debug for PdsSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PdsSecrets")
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

#[derive(Serialize, Deserialize)]
struct VaultEnvelope {
    v: u8,
    nonce: String,
    ciphertext: String,
    mac: String,
}

pub struct PdsSecretVault {
    dir: Mutex<PathBuf>,
    lock: Mutex<()>,
}

impl PdsSecretVault {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: Mutex::new(data_dir.into()),
            lock: Mutex::new(()),
        }
    }

    pub fn set_data_dir(&self, data_dir: impl Into<PathBuf>) {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        *self.dir.lock().unwrap_or_else(|e| e.into_inner()) = data_dir.into();
    }

    fn current_dir(&self) -> PathBuf {
        self.dir.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn backend_name(&self) -> &'static str {
        #[cfg(windows)]
        {
            "windows_env_var"
        }
        #[cfg(all(unix, not(windows)))]
        {
            "encrypted_vault_0600"
        }
        #[cfg(not(any(unix, windows)))]
        {
            "encrypted_vault"
        }
    }

    fn vault_path(&self) -> PathBuf {
        self.current_dir().join(VAULT_FILE)
    }

    fn key_path(&self) -> PathBuf {
        self.current_dir().join(KEY_FILE)
    }

    pub fn load(&self) -> Result<PdsSecrets, String> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.load_unlocked()
    }

    pub fn save(&self, secrets: &PdsSecrets) -> Result<(), String> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.save_unlocked(secrets)
    }

    pub fn clear(&self) -> Result<(), String> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let vp = self.vault_path();
        if vp.exists() {
            std::fs::remove_file(&vp).map_err(|e| format!("清除 PDS 凭据文件失败：{e}"))?;
        }
        Ok(())
    }

    pub fn has_token(&self) -> bool {
        self.load()
            .ok()
            .is_some_and(|s| s.token.as_deref().is_some_and(|t| !t.trim().is_empty()))
    }

    /// 对错误与日志文本脱敏，绝不回显已保存的令牌或常见凭据格式。
    pub fn redact(&self, input: &str, extra_secret: Option<&str>) -> String {
        let mut out = input.to_string();
        if let Some(sec) = extra_secret
            && sec.len() >= 6
        {
            out = out.replace(sec, "[REDACTED]");
        }
        if let Ok(s) = self.load()
            && let Some(tok) = s.token.as_deref()
            && tok.len() >= 6
        {
            out = out.replace(tok, "[REDACTED]");
        }
        redact_patterns(&out)
    }

    fn load_unlocked(&self) -> Result<PdsSecrets, String> {
        let path = self.vault_path();
        if !path.exists() {
            return Ok(PdsSecrets::default());
        }
        let raw = std::fs::read_to_string(&path).map_err(|e| format!("读取 PDS 凭据库失败：{e}"))?;
        let env: VaultEnvelope = serde_json::from_str(&raw)
            .map_err(|_| "PDS 凭据库格式已损坏，请重新保存令牌".to_string())?;
        if env.v != 1 {
            return Err("不支持的 PDS 凭据库版本".into());
        }
        let nonce = base64::engine::general_purpose::STANDARD
            .decode(&env.nonce)
            .map_err(|_| "PDS 凭据库 nonce 损坏".to_string())?;
        let ct = base64::engine::general_purpose::STANDARD
            .decode(&env.ciphertext)
            .map_err(|_| "PDS 凭据库密文损坏".to_string())?;
        let mac = base64::engine::general_purpose::STANDARD
            .decode(&env.mac)
            .map_err(|_| "PDS 凭据库校验码损坏".to_string())?;
        if nonce.len() != 16 || mac.len() != 32 {
            return Err("PDS 凭据库校验字段长度异常".into());
        }

        let mut master = self.read_or_create_key(false)?;
        let (mut enc_key, mut mac_key) = derive_subkeys(&master);
        master.zeroize();

        let expected = compute_mac(&mac_key, env.v, &nonce, &ct);
        let mac_ok = bool::from(expected.ct_eq(mac.as_slice()));
        mac_key.zeroize();
        if !mac_ok {
            enc_key.zeroize();
            return Err("PDS 凭据库完整性校验失败，请重新保存令牌".into());
        }

        let mut pt = xor_keystream(&enc_key, &nonce, &ct);
        enc_key.zeroize();
        let res = serde_json::from_slice::<PdsSecrets>(&pt)
            .map_err(|_| "PDS 凭据库内容解析失败".to_string());
        pt.zeroize();
        res
    }

    fn save_unlocked(&self, secrets: &PdsSecrets) -> Result<(), String> {
        std::fs::create_dir_all(self.current_dir()).map_err(|e| format!("创建数据目录失败：{e}"))?;
        let mut pt = serde_json::to_vec(secrets).map_err(|e| format!("序列化 PDS 凭据失败：{e}"))?;
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|e| format!("生成随机数失败：{e}"))?;

        let mut master = self.read_or_create_key(true)?;
        let (mut enc_key, mut mac_key) = derive_subkeys(&master);
        master.zeroize();

        let ct = xor_keystream(&enc_key, &nonce, &pt);
        pt.zeroize();
        enc_key.zeroize();

        let mac = compute_mac(&mac_key, 1, &nonce, &ct);
        mac_key.zeroize();

        let env = VaultEnvelope {
            v: 1,
            nonce: base64::engine::general_purpose::STANDARD.encode(nonce),
            ciphertext: base64::engine::general_purpose::STANDARD.encode(&ct),
            mac: base64::engine::general_purpose::STANDARD.encode(mac),
        };
        let body = serde_json::to_vec(&env).map_err(|e| format!("编码 PDS 凭据库失败：{e}"))?;
        write_private(&self.vault_path(), &body)
    }

    fn read_or_create_key(&self, create: bool) -> Result<[u8; 32], String> {
        let kp = self.key_path();
        if kp.exists() {
            let mut raw = std::fs::read_to_string(&kp).map_err(|e| format!("读取 PDS 主密钥失败：{e}"))?;
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(raw.trim())
                .map_err(|_| "PDS 主密钥损坏".to_string())?;
            raw.zeroize();
            if decoded.len() != 32 {
                return Err("PDS 主密钥长度异常".into());
            }
            let mut key = [0u8; 32];
            key.copy_from_slice(&decoded);
            return Ok(key);
        }
        if !create {
            return Err("缺少 PDS 加密主密钥，请重新保存令牌".into());
        }
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|e| format!("生成 PDS 主密钥失败：{e}"))?;
        let mut encoded = base64::engine::general_purpose::STANDARD.encode(key);
        write_private(&kp, encoded.as_bytes())?;
        encoded.zeroize();
        Ok(key)
    }
}

/// 校验环境变量名（仅允许字母/下划线开头，后接字母/数字/下划线）。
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

/// 读取操作系统环境变量值。
///
/// Windows 上除当前进程环境外，还会实时读取用户/系统注册表环境变量，
/// 这样用户在系统环境变量弹窗新建/修改变量后，无需重启 DevPulse 即可检测与生效。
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
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(SecretString::new)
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

/// 一键打开系统环境变量设置（Windows 专用；非 Windows 返回提示）。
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
        Err("当前系统非 Windows：macOS/Linux 默认使用本机 0600 加密保险箱保存令牌；如需走环境变量，请复制命令添加到 ~/.zshrc 或 ~/.bashrc".into())
    }
}

fn derive_subkeys(master: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    let enc = Sha256::new()
        .chain_update(b"devpulse-pds-vault-enc-v1")
        .chain_update(master)
        .finalize();
    let mac = Sha256::new()
        .chain_update(b"devpulse-pds-vault-mac-v1")
        .chain_update(master)
        .finalize();
    let mut e = [0u8; 32];
    let mut m = [0u8; 32];
    e.copy_from_slice(&enc);
    m.copy_from_slice(&mac);
    (e, m)
}

fn xor_keystream(enc_key: &[u8; 32], nonce: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for (idx, chunk) in data.chunks(32).enumerate() {
        let block = Sha256::new()
            .chain_update(enc_key)
            .chain_update(nonce)
            .chain_update((idx as u64).to_be_bytes())
            .finalize();
        for (b, k) in chunk.iter().zip(block.iter()) {
            out.push(b ^ k);
        }
    }
    out
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = Sha256::digest(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    k_block.zeroize();
    let inner = Sha256::new().chain_update(ipad).chain_update(msg).finalize();
    let outer = Sha256::new().chain_update(opad).chain_update(inner).finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&outer);
    out
}

fn compute_mac(mac_key: &[u8; 32], version: u8, nonce: &[u8], ct: &[u8]) -> [u8; 32] {
    let mut msg = Vec::with_capacity(1 + nonce.len() + ct.len());
    msg.push(version);
    msg.extend_from_slice(nonce);
    msg.extend_from_slice(ct);
    hmac_sha256(mac_key, &msg)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("写入 PDS 凭据文件失败：{e}"))?;
        f.write_all(bytes).map_err(|e| format!("写入 PDS 凭据文件失败：{e}"))?;
        f.sync_all().map_err(|e| format!("落盘 PDS 凭据文件失败：{e}"))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&tmp, bytes).map_err(|e| format!("写入 PDS 凭据文件失败：{e}"))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("替换 PDS 凭据文件失败：{e}"))
}

static TOKEN_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"(?i)(Bearer\s+)[A-Za-z0-9._\-]{6,}").unwrap(),
        Regex::new(r"(?i)(X-Internal-Secret\s*[:=]\s*)\S+").unwrap(),
        Regex::new(r"(?i)(token\s*[:=]\s*)\S+").unwrap(),
        Regex::new(r"\bpds_(?:live|test|mcp)_[A-Za-z0-9._\-]{6,}\b").unwrap(),
    ]
});

pub fn redact_patterns(text: &str) -> String {
    let mut out = text.to_string();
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
    fn pds_vault_encrypts_detects_tamper_and_redacts() {
        let dir = std::env::temp_dir().join(format!("dp-pds-vault-{}", devpulse_core::ids::new_id()));
        let vault = PdsSecretVault::new(&dir);
        let tok = "pds_live_super_secret_token_987654";

        vault.save(&PdsSecrets { token: Some(tok.into()) }).unwrap();
        let disk = std::fs::read_to_string(dir.join(VAULT_FILE)).unwrap();
        assert!(!disk.contains(tok));

        let s = SecretString::new(tok);
        assert_eq!(format!("{s:?}"), "[REDACTED]");
        assert_eq!(format!("{s}"), "[REDACTED]");

        let loaded = vault.load().unwrap();
        assert_eq!(loaded.token.as_deref(), Some(tok));
        assert!(!format!("{loaded:?}").contains(tok));

        let dirty = format!("401 Unauthorized: Bearer {tok} X-Internal-Secret: topsecret");
        let clean = vault.redact(&dirty, None);
        assert!(!clean.contains(tok));
        assert!(!clean.contains("topsecret"));
        assert!(clean.contains("[REDACTED]"));

        // 篡改密文应拒绝解密
        let mut tampered: serde_json::Value = serde_json::from_str(&disk).unwrap();
        let mut raw_ct = base64::engine::general_purpose::STANDARD
            .decode(tampered["ciphertext"].as_str().unwrap())
            .unwrap();
        raw_ct[0] ^= 0xff;
        tampered["ciphertext"] = serde_json::Value::String(base64::engine::general_purpose::STANDARD.encode(raw_ct));
        std::fs::write(dir.join(VAULT_FILE), serde_json::to_vec(&tampered).unwrap()).unwrap();
        assert!(vault.load().is_err());

        vault.clear().unwrap();
        assert!(!vault.has_token());
        let _ = std::fs::remove_dir_all(&dir);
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
