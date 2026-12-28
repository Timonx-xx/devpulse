//! 飞书凭据安全存储（ChaCha20-Poly1305 加密保险箱 + 0600 权限 + 零明文日志脱敏）。
//!
//! 约束：
//! - `app_secret`、`user_access_token`、`user_refresh_token` 绝不写入 SQLite `devpulse.db`，
//!   绝不进入 `change_log` 或 GitHub 同步，绝不通过 Debug/Display/错误文本回显。
//! - 静态落盘采用纯 Rust ChaCha20-Poly1305（兼容读取 v1），兼顾 macOS 与 Windows
//!   交叉编译；密钥文件与密文文件在 Unix 上强制 0600 权限，内存销毁时调用 `zeroize`。

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use base64::Engine as _;
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, aead::Aead};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroize;

const VAULT_FILE: &str = ".feishu-vault.enc";
const KEY_FILE: &str = ".feishu-vault.key";

/// 敏感字符串包装：Debug 与 Display 永远输出 `[REDACTED]`，析构时清零内存。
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

/// 单个团队空间（`space_id`）对应的 Hub 会话凭据。
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct HubSessionSecret {
    pub hub_url: String,
    pub hub_token: String,
}

impl Drop for HubSessionSecret {
    fn drop(&mut self) {
        self.hub_token.zeroize();
    }
}

impl fmt::Debug for HubSessionSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HubSessionSecret")
            .field("hub_url", &self.hub_url)
            .field("hub_token", &"[REDACTED]")
            .finish()
    }
}

/// 存储在加密保险箱内的全部飞书与团队中心敏感凭据。
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct FeishuSecrets {
    /// 旧版单团队兼容字段（启动迁移至 `hub_sessions` 后清空）。
    #[serde(default)]
    pub hub_token: Option<String>,
    #[serde(default)]
    pub hub_url: Option<String>,
    /// 多团队空间会话字典（key = `space_id`）。
    #[serde(default)]
    pub hub_sessions: std::collections::BTreeMap<String, HubSessionSecret>,
    #[serde(default)]
    pub app_secret: Option<String>,
    #[serde(default)]
    pub bot_app_secret: Option<String>,
    #[serde(default)]
    pub user_access_token: Option<String>,
    #[serde(default)]
    pub user_refresh_token: Option<String>,
    #[serde(default)]
    pub token_expires_at: Option<i64>,
    /// 合并为单应用前的文档应用凭据，仅供回退。
    #[serde(default)]
    pub legacy_doc_app_secret: Option<String>,
    #[serde(default)]
    pub legacy_user_access_token: Option<String>,
    #[serde(default)]
    pub legacy_user_refresh_token: Option<String>,
    #[serde(default)]
    pub legacy_token_expires_at: Option<i64>,
}

impl Drop for FeishuSecrets {
    fn drop(&mut self) {
        self.hub_token.zeroize();
        for sess in self.hub_sessions.values_mut() {
            sess.hub_token.zeroize();
        }
        self.hub_sessions.clear();
        for v in [
            &mut self.app_secret,
            &mut self.bot_app_secret,
            &mut self.user_access_token,
            &mut self.user_refresh_token,
            &mut self.legacy_doc_app_secret,
            &mut self.legacy_user_access_token,
            &mut self.legacy_user_refresh_token,
        ] {
            v.zeroize();
        }
    }
}

impl fmt::Debug for FeishuSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FeishuSecrets")
            .field("hub_sessions_count", &self.hub_sessions.len())
            .field("app_secret", &self.app_secret.as_ref().map(|_| "[REDACTED]"))
            .field("bot_app_secret", &self.bot_app_secret.as_ref().map(|_| "[REDACTED]"))
            .field("user_access_token", &self.user_access_token.as_ref().map(|_| "[REDACTED]"))
            .field("user_refresh_token", &self.user_refresh_token.as_ref().map(|_| "[REDACTED]"))
            .field("token_expires_at", &self.token_expires_at)
            .field("legacy_doc_app_secret", &self.legacy_doc_app_secret.as_ref().map(|_| "[REDACTED]"))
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

pub struct SecretVault {
    dir: Mutex<PathBuf>,
    lock: Mutex<()>,
}

impl SecretVault {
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
        #[cfg(unix)]
        {
            "encrypted_vault_0600"
        }
        #[cfg(not(unix))]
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

    pub fn load(&self) -> Result<FeishuSecrets, String> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.load_unlocked()
    }

    pub fn save(&self, secrets: &FeishuSecrets) -> Result<(), String> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.save_unlocked(secrets)
    }

    pub fn update(&self, f: impl FnOnce(&mut FeishuSecrets)) -> Result<FeishuSecrets, String> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut s = self.load_unlocked()?;
        f(&mut s);
        self.save_unlocked(&s)?;
        Ok(s)
    }

    /// 脱敏任意错误文本或日志，确保不会泄露已保存密钥与常见飞书 Token 形态。
    pub fn redact(&self, input: &str) -> String {
        let mut out = input.to_string();
        if let Ok(s) = self.load() {
            for secret in
                [
                    s.hub_token.as_deref(),
                    s.app_secret.as_deref(),
                    s.bot_app_secret.as_deref(),
                    s.user_access_token.as_deref(),
                    s.user_refresh_token.as_deref(),
                    s.legacy_doc_app_secret.as_deref(),
                    s.legacy_user_access_token.as_deref(),
                    s.legacy_user_refresh_token.as_deref(),
                ]
                    .into_iter()
                    .flatten()
                    .chain(s.hub_sessions.values().map(|hs| hs.hub_token.as_str()))
            {
                if secret.len() >= 6 {
                    out = out.replace(secret, "[REDACTED]");
                }
            }
        }
        redact_patterns(&out)
    }

    fn load_unlocked(&self) -> Result<FeishuSecrets, String> {
        let path = self.vault_path();
        if !path.exists() {
            return Ok(FeishuSecrets::default());
        }
        let raw = std::fs::read_to_string(&path).map_err(|e| format!("读取飞书凭据库失败：{e}"))?;
        let env: VaultEnvelope =
            serde_json::from_str(&raw).map_err(|_| "飞书凭据库格式已损坏，请重新保存 App Secret".to_string())?;
        if !matches!(env.v, 1 | 2) {
            return Err("不支持的飞书凭据库版本".into());
        }
        let nonce = base64::engine::general_purpose::STANDARD
            .decode(&env.nonce)
            .map_err(|_| "飞书凭据库 nonce 损坏".to_string())?;
        let ct = base64::engine::general_purpose::STANDARD
            .decode(&env.ciphertext)
            .map_err(|_| "飞书凭据库密文损坏".to_string())?;
        if env.v == 2 {
            if nonce.len() != 12 || !env.mac.is_empty() {
                return Err("保险箱格式异常".into());
            }
            let key = zeroize::Zeroizing::new(self.read_or_create_key(false)?);
            let plain = zeroize::Zeroizing::new(
                ChaCha20Poly1305::new((&*key).into())
                    .decrypt(nonce.as_slice().into(), ct.as_slice())
                    .map_err(|_| "保险箱完整性校验失败")?,
            );
            return serde_json::from_slice(&plain).map_err(|_| "保险箱内容解析失败".into());
        }
        // v1 is read-only. Upgrade atomically only after successful authentication and parsing.
        let mac = base64::engine::general_purpose::STANDARD
            .decode(&env.mac)
            .map_err(|_| "飞书凭据库校验码损坏".to_string())?;
        if nonce.len() != 16 || mac.len() != 32 {
            return Err("飞书凭据库校验字段长度异常".into());
        }

        let mut master = self.read_or_create_key(false)?;
        let (mut enc_key, mut mac_key) = derive_subkeys(&master);
        master.zeroize();

        let expected = compute_mac(&mac_key, env.v, &nonce, &ct);
        let mac_ok = bool::from(expected.ct_eq(mac.as_slice()));
        mac_key.zeroize();
        if !mac_ok {
            enc_key.zeroize();
            return Err("飞书凭据库完整性校验失败，请重新填写 App Secret".into());
        }

        let mut pt = xor_keystream(&enc_key, &nonce, &ct);
        enc_key.zeroize();
        let res = serde_json::from_slice::<FeishuSecrets>(&pt)
            .map_err(|_| "飞书凭据库内容解析失败".to_string());
        pt.zeroize();
        let secrets = res?;
        self.save_unlocked(&secrets)?;
        Ok(secrets)
    }

    fn save_unlocked(&self, secrets: &FeishuSecrets) -> Result<(), String> {
        let dir = self.current_dir();
        std::fs::create_dir_all(&dir).map_err(|e| format!("创建数据目录失败：{e}"))?;
        let pt = zeroize::Zeroizing::new(serde_json::to_vec(secrets).map_err(|_| "序列化凭据失败")?);
        let mut nonce = [0u8; 12];
        getrandom::fill(&mut nonce).map_err(|_| "生成随机数失败")?;
        let key = zeroize::Zeroizing::new(self.read_or_create_key(true)?);
        let ct = ChaCha20Poly1305::new((&*key).into()).encrypt((&nonce).into(), pt.as_slice()).map_err(|_| "保险箱加密失败")?;
        let env = VaultEnvelope {
            v: 2,
            nonce: base64::engine::general_purpose::STANDARD.encode(nonce),
            ciphertext: base64::engine::general_purpose::STANDARD.encode(ct),
            mac: String::new(),
        };
        let body = serde_json::to_vec(&env).map_err(|e| format!("编码凭据库失败：{e}"))?;
        write_private(&self.vault_path(), &body)
    }

    fn read_or_create_key(&self, create: bool) -> Result<[u8; 32], String> {
        let kp = self.key_path();
        if kp.exists() {
            let mut raw = std::fs::read_to_string(&kp).map_err(|e| format!("读取主密钥失败：{e}"))?;
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(raw.trim())
                .map_err(|_| "飞书主密钥损坏".to_string())?;
            raw.zeroize();
            if decoded.len() != 32 {
                return Err("飞书主密钥长度异常".into());
            }
            let mut key = [0u8; 32];
            key.copy_from_slice(&decoded);
            return Ok(key);
        }
        if !create {
            return Err("缺少飞书加密主密钥，请重新保存 App Secret".into());
        }
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).map_err(|e| format!("生成主密钥失败：{e}"))?;
        let mut encoded = base64::engine::general_purpose::STANDARD.encode(key);
        write_private(&kp, encoded.as_bytes())?;
        encoded.zeroize();
        Ok(key)
    }
}

fn derive_subkeys(master: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    let enc = Sha256::new()
        .chain_update(b"devpulse-feishu-vault-enc-v1")
        .chain_update(master)
        .finalize();
    let mac = Sha256::new()
        .chain_update(b"devpulse-feishu-vault-mac-v1")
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

/// 标准 RFC 2104 HMAC-SHA256。
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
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
            .map_err(|e| format!("写入凭据文件失败：{e}"))?;
        f.write_all(bytes).map_err(|e| format!("写入凭据文件失败：{e}"))?;
        f.sync_all().map_err(|e| format!("落盘凭据文件失败：{e}"))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&tmp, bytes).map_err(|e| format!("写入凭据文件失败：{e}"))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("替换凭据文件失败：{e}"))
}

static TOKEN_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        Regex::new(r"(?i)(Bearer\s+)[A-Za-z0-9._\-]{8,}").unwrap(),
        Regex::new(r"(?i)(app_secret\s*[:=]\s*)\S+").unwrap(),
        Regex::new(r"(?i)(access_token\s*[:=]\s*)\S+").unwrap(),
        Regex::new(r"(?i)(refresh_token\s*[:=]\s*)\S+").unwrap(),
        Regex::new(r"\b(?:t|u|ur)-[A-Za-z0-9._\-]{12,}\b").unwrap(),
    ]
});

pub fn redact_patterns(text: &str) -> String {
    let mut out = text.to_string();
    for (i, re) in TOKEN_PATTERNS.iter().enumerate() {
        out = if i < 4 {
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
    fn upgrades_authenticated_v1_and_preserves_fields() {
        let dir = std::env::temp_dir().join(devpulse_core::ids::new_id());
        std::fs::create_dir_all(&dir).unwrap();
        let vault = SecretVault::new(&dir);
        let (enc, mac) = derive_subkeys(&vault.read_or_create_key(true).unwrap());
        let nonce = [42; 16];
        let ct = xor_keystream(&enc, &nonce, br#"{"app_secret":"legacy"}"#);
        let b64 = base64::engine::general_purpose::STANDARD;
        let old = VaultEnvelope {
            v: 1,
            nonce: b64.encode(nonce),
            ciphertext: b64.encode(&ct),
            mac: b64.encode(compute_mac(&mac, 1, &nonce, &ct)),
        };
        write_private(&vault.vault_path(), &serde_json::to_vec(&old).unwrap()).unwrap();
        assert_eq!(vault.load().unwrap().app_secret.as_deref(), Some("legacy"));
        assert_eq!(serde_json::from_slice::<VaultEnvelope>(&std::fs::read(vault.vault_path()).unwrap()).unwrap().v, 2);
        vault.update(|v| v.hub_token = Some("private-value".into())).unwrap();
        assert_eq!(vault.load().unwrap().app_secret.as_deref(), Some("legacy"));
        assert!(!std::fs::read_to_string(vault.vault_path()).unwrap().contains("private-value"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn vault_encrypts_at_rest_detects_tamper_and_redacts_logs() {
        let dir = std::env::temp_dir().join(format!("dp-feishu-vault-{}", devpulse_core::ids::new_id()));
        let vault = SecretVault::new(&dir);
        let secret = "sec_super_sensitive_99887766";
        let tok = "u-token-very-secret-1234567890";

        vault
            .save(&FeishuSecrets {
                legacy_doc_app_secret: None,
                legacy_user_access_token: None,
                legacy_user_refresh_token: None,
                legacy_token_expires_at: None,
                hub_token: None,
                hub_url: None,
                hub_sessions: Default::default(),
                app_secret: Some(secret.into()),
                bot_app_secret: None,
                user_access_token: Some(tok.into()),
                user_refresh_token: Some("ur-refresh-secret-999999".into()),
                token_expires_at: Some(9_999_999),
            })
            .unwrap();

        // 磁盘密文中绝不出现明文
        let disk = std::fs::read_to_string(dir.join(VAULT_FILE)).unwrap();
        assert!(!disk.contains(secret));
        assert!(!disk.contains(tok));

        // Debug / Display 绝不回显明文
        let s = SecretString::new(secret);
        assert_eq!(format!("{s:?}"), "[REDACTED]");
        assert_eq!(format!("{s}"), "[REDACTED]");

        let loaded = vault.load().unwrap();
        assert_eq!(loaded.app_secret.as_deref(), Some(secret));
        assert_eq!(loaded.user_access_token.as_deref(), Some(tok));
        assert!(!format!("{loaded:?}").contains(secret));

        // 错误日志脱敏
        let dirty_log = format!("request failed: Bearer {tok} app_secret={secret}");
        let clean_log = vault.redact(&dirty_log);
        assert!(!clean_log.contains(secret));
        assert!(!clean_log.contains(tok));
        assert!(clean_log.contains("[REDACTED]"));

        // 篡改密文触发 MAC 校验失败
        let mut tampered: serde_json::Value = serde_json::from_str(&disk).unwrap();
        let mut raw_ct = base64::engine::general_purpose::STANDARD
            .decode(tampered["ciphertext"].as_str().unwrap())
            .unwrap();
        raw_ct[0] ^= 0xff;
        tampered["ciphertext"] = serde_json::Value::String(base64::engine::general_purpose::STANDARD.encode(raw_ct));
        std::fs::write(dir.join(VAULT_FILE), serde_json::to_vec(&tampered).unwrap()).unwrap();
        assert!(vault.load().is_err());
        assert!(vault.update(|v| v.hub_token = None).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vault_stores_multiple_team_hub_sessions_and_redacts_all_tokens() {
        let dir = std::env::temp_dir().join(format!("dp-feishu-multi-hub-{}", devpulse_core::ids::new_id()));
        let vault = SecretVault::new(&dir);
        let tok_a = "dph_team_a_super_secret_token_111";
        let tok_b = "dph_team_b_super_secret_token_222";
        vault
            .update(|s| {
                s.hub_sessions.insert(
                    "space-a".into(),
                    HubSessionSecret { hub_url: "https://hub-a.example.com".into(), hub_token: tok_a.into() },
                );
                s.hub_sessions.insert(
                    "space-b".into(),
                    HubSessionSecret { hub_url: "https://hub-b.example.com".into(), hub_token: tok_b.into() },
                );
            })
            .unwrap();
        let loaded = vault.load().unwrap();
        assert_eq!(loaded.hub_sessions.len(), 2);
        assert_eq!(loaded.hub_sessions["space-a"].hub_token, tok_a);
        assert_eq!(loaded.hub_sessions["space-b"].hub_token, tok_b);
        assert!(!format!("{loaded:?}").contains(tok_a));
        assert!(!format!("{loaded:?}").contains(tok_b));
        let clean = vault.redact(&format!("err a={tok_a} b={tok_b}"));
        assert!(!clean.contains(tok_a));
        assert!(!clean.contains(tok_b));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
