mod personal_room;
mod help;
mod hook;
pub mod update;

use devpulse_core::bot::{
    Frame, Identity, device_tag, fingerprint, hash, normalize_device_slug, open_bytes_with_key,
    parse_task_handle, random, seal_bytes_with_key,
};
use devpulse_core::ids::new_id;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use zeroize::{Zeroize, Zeroizing};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const KEYRING_SERVICE: &str = "dev.miaomo.bot.client";
const LEGACY_KEYRING_SERVICE: &str = "dev.devpulse.bot.client";
const FILE_SEAL_AAD: &[u8] = b"miaomo-bot-credentials-v2";

fn default_proto() -> u8 {
    1
}

#[derive(Serialize, Deserialize, Clone)]
pub struct DirectPeer {
    pub endpoint: String,
    pub bot: String,
    pub peer: String,
    pub token: String,
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub device_slug: String,
}

impl Drop for DirectPeer {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}

#[derive(Serialize, Deserialize, Clone)]
pub struct CachedDevice {
    pub device_id: String,
    pub device_slug: String,
    pub device_tag: String,
    #[serde(default)]
    pub os: String,
    pub device_pub_key: String,
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub last_seen_at: i64,
    #[serde(default)]
    pub projects: Vec<Value>,
    #[serde(default)]
    pub agents: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Profile {
    pub endpoint: String,
    pub bot: String,
    pub peer: String,
    pub token: String,
    pub key: Identity,
    pub relay: bool,
    #[serde(default = "default_proto")]
    pub protocol: u8,
    #[serde(default)]
    pub peers: Vec<DirectPeer>,
    #[serde(default)]
    pub devices: Vec<CachedDevice>,
}

impl Drop for Profile {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreKind {
    Auto,
    File,
    Keyring,
}

#[derive(Debug, Clone)]
pub struct CredentialStore {
    pub kind: StoreKind,
    pub profile: String,
    pub config_dir: PathBuf,
    pub master_key: Option<String>,
}

impl CredentialStore {
    pub fn from_env_and_args(profile: String, store_arg: Option<String>) -> Self {
        let mode_raw = store_arg
            .or_else(|| env::var("MIAOMO_BOT_STORE").ok())
            .unwrap_or_else(|| "file".into())
            .to_ascii_lowercase();
        let kind = match mode_raw.as_str() {
            "keyring" => StoreKind::Keyring,
            "auto" => StoreKind::Auto,
            _ => StoreKind::File,
        };
        let config_dir = env::var("MIAOMO_BOT_CONFIG_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(default_config_dir);
        let master_key = env::var("MIAOMO_BOT_MASTER_KEY")
            .ok()
            .filter(|s| !s.is_empty());
        Self {
            kind,
            profile,
            config_dir,
            master_key,
        }
    }

    fn profile_file(&self) -> PathBuf {
        let safe = normalize_device_slug(&self.profile);
        let ext = if self.master_key.is_some() { "enc" } else { "json" };
        self.config_dir.join("profiles").join(format!("{safe}.{ext}"))
    }

    fn alt_profile_file(&self) -> PathBuf {
        let safe = normalize_device_slug(&self.profile);
        let ext = if self.master_key.is_some() { "json" } else { "enc" };
        self.config_dir.join("profiles").join(format!("{safe}.{ext}"))
    }

    fn keyring_entry(&self) -> Result<keyring::Entry> {
        Ok(keyring::Entry::new(KEYRING_SERVICE, &self.profile)?)
    }

    fn legacy_keyring_entry(&self) -> Result<keyring::Entry> {
        Ok(keyring::Entry::new(LEGACY_KEYRING_SERVICE, &self.profile)?)
    }

    fn probe_keyring(&self) -> std::result::Result<(), String> {
        let probe_name = format!("__probe_{}", self.profile);
        let ent = keyring::Entry::new(KEYRING_SERVICE, &probe_name)
            .map_err(|e| format!("无法初始化系统凭据库：{e}"))?;
        let sentinel = format!("probe-{}", new_id());
        ent.set_password(&sentinel)
            .map_err(|e| format!("系统凭据库不可写：{e}"))?;
        let got = ent
            .get_password()
            .map_err(|e| format!("系统凭据库回读失败：{e}"))?;
        let _ = ent.delete_credential();
        if got != sentinel {
            return Err("系统凭据库回读内容不一致".into());
        }
        Ok(())
    }

    fn probe_file(&self) -> std::result::Result<(), String> {
        let dir = self.config_dir.join("profiles");
        ensure_private_dir(&dir)?;
        let probe = dir.join(format!(".probe-{}", new_id()));
        write_private_file(&probe, b"ok")?;
        let got = std::fs::read(&probe).map_err(|e| format!("回读凭据目录失败：{e}"))?;
        let _ = std::fs::remove_file(&probe);
        if got != b"ok" {
            return Err("凭据目录回读内容不一致".into());
        }
        Ok(())
    }

    /// 配对前可写预检：默认对标 Hermesh 使用 `0600` 文件存储（SSH / 无头 / 后台常驻稳定可读），
    /// 仅当显式指定 `--store keyring` 时才使用系统钥匙串。
    pub fn preflight(&self) -> std::result::Result<StoreKind, String> {
        match self.kind {
            StoreKind::Keyring => {
                self.probe_keyring()?;
                Ok(StoreKind::Keyring)
            }
            StoreKind::File | StoreKind::Auto => {
                self.probe_file()?;
                Ok(StoreKind::File)
            }
        }
    }

    pub fn save_raw(&self, raw: &str) -> std::result::Result<StoreKind, String> {
        match self.kind {
            StoreKind::Keyring => {
                let ent = self
                    .keyring_entry()
                    .map_err(|e| format!("系统凭据库不可用：{e}"))?;
                ent.set_password(raw)
                    .map_err(|e| format!("写入系统凭据库失败：{e}"))?;
                Ok(StoreKind::Keyring)
            }
            StoreKind::File | StoreKind::Auto => {
                self.write_file_profile(raw)?;
                Ok(StoreKind::File)
            }
        }
    }

    /// 读取系统钥匙串中已有的旧凭据（支持 `dev.miaomo.bot.client` 与旧 `dev.devpulse.bot.client`）。
    fn read_keyring_compat(&self) -> std::result::Result<(String, &'static str), String> {
        match self.keyring_entry().and_then(|e| Ok(e.get_password()?)) {
            Ok(raw) => Ok((raw, KEYRING_SERVICE)),
            Err(_) => match self
                .legacy_keyring_entry()
                .and_then(|e| Ok(e.get_password()?))
            {
                Ok(raw) => Ok((raw, LEGACY_KEYRING_SERVICE)),
                Err(err) => Err(format!("系统钥匙串中未找到凭据：{err}")),
            },
        }
    }

    fn delete_keyring_compat(&self) -> bool {
        let mut removed = false;
        if let Ok(e) = self.keyring_entry()
            && e.delete_credential().is_ok()
        {
            removed = true;
        }
        if let Ok(e) = self.legacy_keyring_entry()
            && e.delete_credential().is_ok()
        {
            removed = true;
        }
        removed
    }

    /// 将指定来源的凭据原子迁入 `0600` 文件并回读校验（幂等：若目标 `0600` 文件已存在则跳过覆盖）。
    pub fn migrate_payload_to_file(
        &self,
        raw: &str,
        source: &str,
    ) -> std::result::Result<Value, String> {
        let target = self.profile_file();
        if target.is_file() || self.alt_profile_file().is_file() {
            let existing = if target.is_file() {
                target
            } else {
                self.alt_profile_file()
            };
            check_private_file_mode(&existing)?;
            return Ok(json!({
                "migrated": false,
                "already_file": true,
                "path": existing.display().to_string(),
                "mode": "0600",
                "encrypted": self.master_key.is_some(),
                "source": "file"
            }));
        }
        self.write_file_profile(raw)?;
        // 回读校验，确保 0600 权限且内容完整一致
        let verified = self
            .read_file_profile()?
            .ok_or_else(|| "迁移后回读 0600 凭据文件失败".to_string())?;
        if verified != raw {
            return Err("迁移后 0600 凭据文件回读内容不一致".into());
        }
        Ok(json!({
            "migrated": true,
            "already_file": false,
            "path": target.display().to_string(),
            "mode": "0600",
            "encrypted": self.master_key.is_some(),
            "source": source
        }))
    }

    /// 显式将已有钥匙串凭据迁移到默认 `0600` 文件存储；可选清理旧钥匙串条目。
    pub fn migrate_from_keyring(&self, remove_keyring: bool) -> std::result::Result<Value, String> {
        if let Some(_existing) = self.read_file_profile()? {
            let path = if self.profile_file().is_file() {
                self.profile_file()
            } else {
                self.alt_profile_file()
            };
            let removed = if remove_keyring {
                self.delete_keyring_compat()
            } else {
                false
            };
            return Ok(json!({
                "migrated": false,
                "already_file": true,
                "path": path.display().to_string(),
                "mode": "0600",
                "encrypted": self.master_key.is_some(),
                "keyring_removed": removed
            }));
        }
        let (raw, source) = self.read_keyring_compat().map_err(|_| {
            format!(
                "未在系统钥匙串中找到 profile「{}」的旧凭据，且 0600 文件（{}）尚不存在；请先执行 miaomo-bot pair",
                self.profile,
                self.profile_file().display()
            )
        })?;
        let mut out = self.migrate_payload_to_file(&raw, source)?;
        let removed = if remove_keyring {
            self.delete_keyring_compat()
        } else {
            false
        };
        if let Some(obj) = out.as_object_mut() {
            obj.insert("keyring_removed".into(), json!(removed));
        }
        Ok(out)
    }

    /// 读取凭据（默认优先 `0600` 文件；若旧凭据仅存于系统钥匙串，则自动回退读取并透明迁入 `0600` 文件）。
    pub fn load_raw_with_meta(&self) -> std::result::Result<(String, StoreKind, bool), String> {
        if self.kind != StoreKind::Keyring {
            if let Some(raw) = self.read_file_profile()? {
                return Ok((raw, StoreKind::File, false));
            }
        }
        match self.read_keyring_compat() {
            Ok((raw, source)) => {
                if self.kind != StoreKind::Keyring {
                    if self.migrate_payload_to_file(&raw, source).is_ok() {
                        eprintln!(
                            "已将系统钥匙串中的旧凭据自动迁移至 0600 文件：{}",
                            self.profile_file().display()
                        );
                        return Ok((raw, StoreKind::File, true));
                    }
                }
                Ok((raw, StoreKind::Keyring, false))
            }
            Err(err) => Err(format!(
                "未找到凭据（已检查 0600 文件 {} 与系统钥匙串）：{err}",
                self.profile_file().display()
            )),
        }
    }

    pub fn load_raw(&self) -> std::result::Result<(String, StoreKind), String> {
        let (raw, kind, _) = self.load_raw_with_meta()?;
        Ok((raw, kind))
    }

    fn write_file_profile(&self, raw: &str) -> std::result::Result<(), String> {
        let path = self.profile_file();
        if let Some(parent) = path.parent() {
            ensure_private_dir(parent)?;
        }
        let bytes = if let Some(ref mk) = self.master_key {
            seal_bytes_with_key(mk.as_bytes(), FILE_SEAL_AAD, raw.as_bytes())?
        } else {
            raw.as_bytes().to_vec()
        };
        write_private_file(&path, &bytes)
    }

    fn read_file_profile(&self) -> std::result::Result<Option<String>, String> {
        let primary = self.profile_file();
        let alt = self.alt_profile_file();
        let (path, encrypted) = if primary.is_file() {
            (primary, self.master_key.is_some())
        } else if alt.is_file() {
            (alt, self.master_key.is_none())
        } else {
            return Ok(None);
        };
        check_private_file_mode(&path)?;
        let data = std::fs::read(&path).map_err(|e| format!("读取凭据文件失败：{e}"))?;
        if encrypted {
            let mk = self
                .master_key
                .as_deref()
                .ok_or("该凭据文件已密封加密，请设置环境变量 MIAOMO_BOT_MASTER_KEY")?;
            let plain = open_bytes_with_key(mk.as_bytes(), FILE_SEAL_AAD, &data)
                .map_err(|_| "凭据文件解密失败，请核对 MIAOMO_BOT_MASTER_KEY")?;
            let s = String::from_utf8(plain).map_err(|_| "凭据文件编码损坏")?;
            Ok(Some(s))
        } else {
            let s = String::from_utf8(data).map_err(|_| "凭据文件编码损坏")?;
            Ok(Some(s))
        }
    }
}

fn default_config_dir() -> PathBuf {
    let home = env::var("HOME")
        .or_else(|_| env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".into());
    PathBuf::from(home).join(".miaomo-bot")
}

fn ensure_private_dir(dir: &Path) -> std::result::Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("创建凭据目录失败：{e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::result::Result<(), String> {
    devpulse_core::private_file::write(path, bytes).map_err(|e| format!("写入凭据文件失败：{e}"))
}

fn check_private_file_mode(path: &Path) -> std::result::Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(path).map_err(|e| format!("读取凭据文件权限失败：{e}"))?;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "凭据文件权限过宽（当前 {:04o}，要求 0600），请执行 chmod 600 {}",
                mode,
                path.display()
            ));
        }
    }
    // 旧版本在 Windows 上写出的文件会继承父目录权限，读取时顺带收紧
    #[cfg(windows)]
    let _ = devpulse_core::private_file::restrict(path);
    Ok(())
}

fn arg(name: &str) -> Option<String> {
    let args: Vec<_> = env::args().collect();
    args.windows(2)
        .find(|a| a[0] == name)
        .map(|a| a[1].clone())
        .or_else(|| {
            args.iter()
                .find_map(|s| s.strip_prefix(&format!("{name}=")).map(String::from))
        })
}

/// 等回执的上限；对方在线时通常几秒内返回。
const VERIFY_REPLY_WAIT: Duration = Duration::from_secs(90);

/// 旧版电脑会忽略不认识的参数，任务照跑但不核验；没有明确回显就报错。
fn check_verify_reply(v: &Value) -> Result<()> {
    if let Some(e) = v["error"].as_str() {
        return Err(e.to_owned().into());
    }
    if v["verify_enabled"] == true {
        return Ok(());
    }
    let task = v["handle"].as_str().or_else(|| v["task_id"].as_str()).unwrap_or("未知");
    Err(format!("核验没有开启：对方电脑的 Miaomo 版本较旧，任务 {task} 正按普通方式执行。请升级后重新派活，或先停止它").into())
}

fn has_flag(name: &str) -> bool {
    env::args().any(|a| a == name)
}

fn need(name: &str) -> Result<String> {
    arg(name).ok_or_else(|| format!("缺少 {name}").into())
}

/// 后面跟一个值的选项。
const VALUE_FLAGS: &[&str] = &[
    "--profile",
    "--store",
    "--as",
    "--after",
    "--limit",
    "--wait",
    "--seq",
    "--reason",
    "--note",
    "--turn",
    "--kind",
    "--event-id",
    "--device",
    "--project",
    "--agent",
    "--task",
    "--title",
    "--text",
    "--approval-id",
    "--decision",
    "--policy",
    "--ttl",
    "--idempotency-key",
    "--json",
    "--handler",
    "--url",
    "--secret",
    "--auth",
    "--wake-url",
    "--wake-secret",
    "--wake-auth",
    "--wake-as",
    "--ticket",
    "--bot",
    "--peer-key",
    "--name",
    "--roles",
    "--dir",
];

/// 是否在请求帮助；作为其他选项的值出现时不算（如 `--text -h`）。
fn wants_help(args: &[String]) -> bool {
    args.iter().enumerate().any(|(i, a)| {
        matches!(a.as_str(), "-h" | "--help") && (i == 0 || !VALUE_FLAGS.contains(&args[i - 1].as_str()))
    })
}

fn positional_after(index: usize) -> Vec<String> {
    let args: Vec<_> = env::args().collect();
    let mut out = Vec::new();
    let mut skip = false;
    for a in args.iter().skip(index) {
        if skip {
            skip = false;
            continue;
        }
        if a.starts_with("--") {
            if !a.contains('=')
                && VALUE_FLAGS.contains(&a.as_str())
            {
                skip = true;
            }
            continue;
        }
        out.push(a.clone());
    }
    out
}

fn profile_name() -> String {
    arg("--profile").unwrap_or_else(|| "default".into())
}

fn apply_remote_title(payload: &mut Value, title: Option<String>) {
    if let Some(t) = title.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        payload["title"] = json!(t);
    }
}

fn env_non_empty(keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Ok(v) = env::var(k) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn is_likely_private_url(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw.trim()) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let lower = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".local") || lower.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = lower.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || (v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]))
            }
            std::net::IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
        };
    }
    false
}

#[derive(Debug, Clone)]
struct PairWakeBundle {
    url: String,
    secret: String,
    secret_generated: bool,
    auth_header: Option<String>,
    as_role: String,
    allow_private: bool,
}

impl PairWakeBundle {
    fn build(
        url_opt: Option<String>,
        secret_opt: Option<String>,
        auth_opt: Option<String>,
        role_opt: Option<String>,
        allow_private_flag: Option<bool>,
    ) -> Result<Option<Self>> {
        let Some(url_raw) = url_opt.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) else {
            return Ok(None);
        };
        let parsed = reqwest::Url::parse(&url_raw).map_err(|_| "无效的唤醒地址 --wake-url")?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err("唤醒地址不允许内嵌账号或密码".into());
        }
        let inferred_private = is_likely_private_url(&url_raw);
        let allow_private = allow_private_flag.unwrap_or(inferred_private);
        if allow_private {
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err("唤醒地址仅支持 http 或 https".into());
            }
        } else if parsed.scheme() != "https" || parsed.domain().is_none() {
            return Err("公网唤醒地址需使用 HTTPS 域名（内网/本机请传 --wake-allow-private）".into());
        }
        let (secret, secret_generated) = match secret_opt
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        {
            Some(s) => {
                if s.len() < 16 || s.len() > 256 {
                    return Err("唤醒签名密钥长度需在 16 至 256 个字符之间".into());
                }
                (s, false)
            }
            None => (hex::encode(random::<24>()?), true),
        };
        let auth_header = auth_opt
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let as_role: String = role_opt
            .unwrap_or_default()
            .trim()
            .chars()
            .take(80)
            .collect();
        Ok(Some(Self {
            url: parsed.to_string(),
            secret,
            secret_generated,
            auth_header,
            as_role,
            allow_private,
        }))
    }

    fn from_cli_and_env() -> Result<Option<Self>> {
        if has_flag("--no-wake") {
            return Ok(None);
        }
        let url = arg("--wake-url").or_else(|| env_non_empty(&["MIAOMO_WAKE_URL", "DEVPULSE_WAKE_URL"]));
        let secret = arg("--wake-secret")
            .or_else(|| env_non_empty(&["MIAOMO_WAKE_SECRET", "DEVPULSE_WAKE_SECRET"]));
        let auth =
            arg("--wake-auth").or_else(|| env_non_empty(&["MIAOMO_WAKE_AUTH", "DEVPULSE_WAKE_AUTH"]));
        let role =
            arg("--wake-as").or_else(|| env_non_empty(&["MIAOMO_WAKE_AS", "DEVPULSE_WAKE_AS"]));
        let allow_private = if has_flag("--wake-allow-private") {
            Some(true)
        } else {
            env_non_empty(&["MIAOMO_WAKE_ALLOW_PRIVATE", "DEVPULSE_WAKE_ALLOW_PRIVATE"]).map(|v| {
                matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
            })
        };
        Self::build(url, secret, auth, role, allow_private)
    }

    fn to_claim_json(&self) -> Value {
        json!({
            "url": self.url,
            "secret": self.secret,
            "auth_header": self.auth_header,
            "as_role": self.as_role,
            "allow_private": self.allow_private,
        })
    }
}

fn current_as_role() -> Option<String> {
    arg("--as")
        .or_else(|| env::var("MIAOMO_AS").ok().filter(|v| !v.is_empty()))
        .or_else(|| env::var("DEVPULSE_AS").ok().filter(|v| !v.is_empty()))
}

fn parse_duration_ms(raw: &str, max_ms: i64) -> Result<i64> {
    let s = raw.trim();
    let ms = if let Some(h) = s.strip_suffix('h') {
        h.parse::<i64>()?.saturating_mul(3_600_000)
    } else if let Some(m) = s.strip_suffix('m') {
        m.parse::<i64>()?.saturating_mul(60_000)
    } else if let Some(sec) = s.strip_suffix('s') {
        sec.parse::<i64>()?.saturating_mul(1000)
    } else {
        s.parse::<i64>()?
    };
    Ok(ms.clamp(0, max_ms))
}

fn wait_ms() -> Result<i64> {
    let s = arg("--wait").unwrap_or_else(|| "0".into());
    parse_duration_ms(&s, 25_000)
}

fn http_client(timeout_secs: u64) -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(timeout_secs))
        .build()?)
}

impl Profile {
    fn is_hub_v2(&self) -> bool {
        self.relay && self.protocol >= 2
    }

    async fn call_v1_peer(
        key: &Identity,
        endpoint: &str,
        bot: &str,
        peer: &str,
        token: &str,
        relay: bool,
        op: &str,
        mut v: Value,
    ) -> Result<Value> {
        if !v.is_object() {
            return Err("需要 JSON 对象".into());
        }
        let auth_token = if op == "pair/claim" {
            need("--ticket")?
        } else {
            token.to_string()
        };
        v["token"] = json!(auth_token);
        let wire_op = if relay && op != "pair/claim" {
            v["action"] = json!(op);
            "rpc"
        } else {
            op
        };
        let f = key.seal(bot, peer, wire_op, &v)?;
        let http = http_client(35)?;
        let mut response = ensure_http_ok(
            http.post(format!("{endpoint}/{wire_op}"))
                .header("X-Miaomo-Protocol", "1")
                .header("X-DevPulse-Protocol", "1")
                .header("X-Bot-Token-Hash", hash(token))
                .bearer_auth(&auth_token)
                .json(&f)
                .send()
                .await?,
        )
        .await?;
        while response.status().as_u16() == 202 {
            tokio::time::sleep(Duration::from_millis(800)).await;
            response = ensure_http_ok(
                http.post(format!("{endpoint}/result"))
                    .header("X-Miaomo-Protocol", "1")
                    .header("X-DevPulse-Protocol", "1")
                    .bearer_auth(token)
                    .json(&json!({"bot": bot, "request": f.id}))
                    .send()
                    .await?,
            )
            .await?;
        }
        let reply: Frame = response.json().await?;
        if reply.bot != bot || reply.op != "reply" {
            return Err("unexpected response".into());
        }
        let mut data = key.open(&reply, peer, 86_400_000)?;
        if let Some(err) = data["result"]["error"].as_str() {
            return Err(err.into());
        }
        if data["request"] != f.id {
            return Err("响应请求号不匹配，请重试".into());
        }
        if relay {
            let _ = http
                .post(format!("{endpoint}/received"))
                .header("X-Miaomo-Protocol", "1")
                .header("X-DevPulse-Protocol", "1")
                .bearer_auth(token)
                .json(&json!({"bot": bot, "request": f.id}))
                .timeout(Duration::from_secs(3))
                .send()
                .await;
        }
        Ok(data["result"].take())
    }

    async fn call(&self, op: &str, v: Value) -> Result<Value> {
        Self::call_v1_peer(
            &self.key,
            &self.endpoint,
            &self.bot,
            &self.peer,
            &self.token,
            self.relay,
            op,
            v,
        )
        .await
    }

    async fn hub_v2_post(&self, action: &str, body: Value) -> Result<Value> {
        let http = http_client(35)?;
        let resp = ensure_http_ok(
            http.post(format!("{}/{action}", self.endpoint))
                .header("X-Miaomo-Protocol", "1")
                .header("X-DevPulse-Protocol", "1")
                .bearer_auth(&self.token)
                .json(&body)
                .send()
                .await?,
        )
        .await?;
        Ok(resp.json().await?)
    }

    /// Hub v2 1 RTT 拉取并解密全部授权设备目录卡（支持离线设备项目展示），同时返回 Hub 确认态。
    async fn refresh_hub_catalog_status(&mut self) -> Result<(bool, Vec<CachedDevice>)> {
        let v = self
            .hub_v2_post("catalog", json!({"bot": self.bot}))
            .await?;
        let confirmed = v["confirmed"].as_bool().unwrap_or(false);
        let mut out = Vec::new();
        for item in v["devices"].as_array().cloned().unwrap_or_default() {
            let did = item["device_id"].as_str().unwrap_or_default().to_string();
            let dpub = item["device_pub_key"].as_str().unwrap_or_default().to_string();
            let slug = item["device_slug"].as_str().unwrap_or(&did).to_string();
            let os = item["os"].as_str().unwrap_or("").to_string();
            let online = item["online"].as_bool().unwrap_or(false);
            let last_seen = item["last_seen_at"].as_i64().unwrap_or(0);
            if let Ok(frame) = serde_json::from_value::<Frame>(item["sealed_catalog"].clone())
                && let Ok(plain) = self.key.open_v2(&frame, &did, &dpub, 365 * 86_400_000)
            {
                out.push(CachedDevice {
                    device_tag: plain["device_tag"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| device_tag(&did)),
                    device_id: did,
                    device_slug: plain["device_slug"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or(slug),
                    os: plain["os"].as_str().map(str::to_owned).unwrap_or(os),
                    device_pub_key: dpub,
                    online,
                    last_seen_at: last_seen,
                    projects: plain["projects"].as_array().cloned().unwrap_or_default(),
                    agents: plain["agents"]
                        .as_array()
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
                        .unwrap_or_default(),
                });
            }
        }
        self.devices = out.clone();
        Ok((confirmed, out))
    }

    async fn refresh_hub_catalog(&mut self) -> Result<Vec<CachedDevice>> {
        let (_, out) = self.refresh_hub_catalog_status().await?;
        Ok(out)
    }

    fn all_direct_peers(&self) -> Vec<DirectPeer> {
        let mut list = vec![DirectPeer {
            endpoint: self.endpoint.clone(),
            bot: self.bot.clone(),
            peer: self.peer.clone(),
            token: self.token.clone(),
            device_id: String::new(),
            device_slug: "primary".into(),
        }];
        list.extend(self.peers.clone());
        list
    }

    fn resolve_target_device<'a>(
        &'a self,
        device_hint: Option<&str>,
        project_ref: Option<&str>,
        task_ref: Option<&str>,
    ) -> std::result::Result<&'a CachedDevice, String> {
        if let Some(hint) = device_hint.filter(|s| !s.trim().is_empty()) {
            let norm = normalize_device_slug(hint);
            return self
                .devices
                .iter()
                .find(|d| d.device_id == hint || d.device_slug == norm || d.device_tag == hint)
                .ok_or_else(|| format!("未找到目标设备：{hint}"));
        }
        if let Some(tref) = task_ref {
            let (tag, _) = parse_task_handle(tref);
            if let Some(t) = tag {
                if let Some(d) = self.devices.iter().find(|d| d.device_tag == t) {
                    return Ok(d);
                }
            }
        }
        if let Some(pref) = project_ref {
            if let Some((dev_part, _)) = pref.split_once('/') {
                let norm = normalize_device_slug(dev_part);
                return self
                    .devices
                    .iter()
                    .find(|d| d.device_slug == norm || d.device_id == dev_part || d.device_tag == dev_part)
                    .ok_or_else(|| format!("未找到目标设备：{dev_part}"));
            }
            let want = normalize_device_slug(pref);
            let matches: Vec<&CachedDevice> = self
                .devices
                .iter()
                .filter(|d| {
                    d.projects.iter().any(|p| {
                        p["id"].as_str() == Some(pref)
                            || p["slug"].as_str() == Some(want.as_str())
                            || p["name"].as_str().map(normalize_device_slug).as_deref()
                                == Some(want.as_str())
                    })
                })
                .collect();
            if matches.len() == 1 {
                return Ok(matches[0]);
            }
            if matches.len() > 1 {
                let names: Vec<_> = matches.iter().map(|d| d.device_slug.as_str()).collect();
                return Err(format!(
                    "项目 {pref} 存在于多台设备（{}），请用 <设备名>/{pref} 显式指定",
                    names.join("、")
                ));
            }
        }
        if self.devices.len() == 1 {
            return Ok(&self.devices[0]);
        }
        Err("存在多台授权设备，请通过 --device 或 --project <device>/<project> 指定目标设备".into())
    }

    /// 等对方对某条请求的回执。只查看不取走，之后仍可正常收取。
    async fn await_reply(&mut self, request: &str, wait: Duration) -> Result<Value> {
        let (deadline, mut after) = (tokio::time::Instant::now() + wait, 0);
        while tokio::time::Instant::now() < deadline {
            let got = self.pull_hub_v2_from(after, 5_000, true, false).await?;
            let items = got.as_array().cloned().unwrap_or_default();
            if let Some(r) = items.iter().find(|i| i["request"] == request) {
                return Ok(r["result"].clone());
            }
            let last = items.iter().filter_map(|i| i["mail_seq"].as_i64()).max().unwrap_or(after);
            if last <= after {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            after = after.max(last);
        }
        Err("没有收到「核验已开启」的回执：对方电脑可能离线或版本较旧。任务已发出，请先用 remote status 查看，不要当成已核验".into())
    }

    async fn pull_hub_v2(&mut self, wait: i64, peek: bool, take: bool) -> Result<Value> {
        let after = arg("--after")
            .map(|s| s.parse::<i64>())
            .transpose()?
            .unwrap_or(0);
        self.pull_hub_v2_from(after, wait, peek, take).await
    }

    async fn pull_hub_v2_from(&mut self, after: i64, wait: i64, peek: bool, take: bool) -> Result<Value> {
        let role = current_as_role();
        let limit = arg("--limit")
            .map(|s| s.parse::<i64>())
            .transpose()?
            .unwrap_or(20);
        let resp = self
            .hub_v2_post(
                "mail/pull",
                json!({
                    "bot": self.bot,
                    "as_role": role,
                    "after": after,
                    "limit": limit,
                    "peek": peek,
                    "take": take,
                    "lease_ms": 60_000,
                    "wait_ms": wait
                }),
            )
            .await?;
        let raw_items = resp["items"].as_array().cloned().unwrap_or_default();
        if raw_items.iter().any(|it| {
            let did = it["device_id"].as_str().unwrap_or("");
            !self.devices.iter().any(|d| d.device_id == did)
        }) {
            let _ = self.refresh_hub_catalog().await;
        }
        let mut out = Vec::new();
        for it in raw_items {
            let seq = it["seq"].as_i64().unwrap_or(0);
            let did = it["device_id"].as_str().unwrap_or_default().to_string();
            let dev_pub = self
                .devices
                .iter()
                .find(|d| d.device_id == did)
                .map(|d| d.device_pub_key.clone())
                .unwrap_or_else(|| self.peer.clone());
            let dev_slug = self
                .devices
                .iter()
                .find(|d| d.device_id == did)
                .map(|d| d.device_slug.clone())
                .unwrap_or_else(|| did.clone());
            let frame: Frame = match serde_json::from_value(it["frame"].clone()) {
                Ok(f) => f,
                Err(_) => continue,
            };
            let plain = if frame.is_v2() {
                self.key.open_v2(&frame, &did, &dev_pub, 30 * 86_400_000)
            } else {
                self.key.open(&frame, &dev_pub, 30 * 86_400_000)
            };
            if let Ok(mut payload) = plain {
                if payload.is_object() {
                    payload["mail_seq"] = json!(seq);
                    payload["msg_id"] = it["msg_id"].clone();
                    payload["device_id"] = json!(did);
                    payload["device_slug"] = json!(dev_slug);
                    payload["mailbox_state"] = it["state"].clone();
                    payload["delivery_count"] = it["delivery_count"].clone();
                    if payload.get("cmd_seq").is_none() {
                        payload["cmd_seq"] = json!(seq);
                    }
                    if payload.get("kind").is_none() {
                        payload["kind"] = json!(frame.op);
                    }
                }
                out.push(payload);
            }
        }
        Ok(json!(out))
    }

    async fn pull(&mut self, ms: i64, peek: bool, take: bool) -> Result<Value> {
        if self.is_hub_v2() {
            return self.pull_hub_v2(ms, peek, take).await;
        }
        let role = current_as_role();
        let after = arg("--after")
            .map(|s| s.parse::<i64>())
            .transpose()?
            .unwrap_or(0);
        let limit = arg("--limit")
            .map(|s| s.parse::<i64>())
            .transpose()?
            .unwrap_or(20);
        if self.peers.is_empty() {
            return self
                .call(
                    "commands/pull",
                    json!({
                        "wait": ms,
                        "as": role,
                        "after": after,
                        "limit": limit,
                        "peek": peek,
                        "take": take,
                        "lease_ms": 60_000
                    }),
                )
                .await;
        }
        // 多直连设备聚合拉取（--join 模式）
        let mut combined = Vec::new();
        for peer in self.all_direct_peers() {
            if let Ok(Value::Array(items)) = Self::call_v1_peer(
                &self.key,
                &peer.endpoint,
                &peer.bot,
                &peer.peer,
                &peer.token,
                false,
                "commands/pull",
                json!({
                    "wait": 0,
                    "as": role,
                    "after": after,
                    "limit": limit,
                    "peek": peek,
                    "take": take,
                    "lease_ms": 60_000
                }),
            )
            .await
            {
                for mut it in items {
                    if it.is_object() {
                        it["peer_endpoint"] = json!(peer.endpoint);
                        it["device_slug"] = json!(peer.device_slug);
                    }
                    combined.push(it);
                }
            }
        }
        Ok(json!(combined))
    }

    async fn ack_seqs(&self, seqs: &[i64], state: &str, note: Option<&str>) -> Result<Value> {
        if self.is_hub_v2() {
            return self
                .hub_v2_post(
                    "mail/ack",
                    json!({"bot": self.bot, "seqs": seqs, "state": state, "note": note}),
                )
                .await;
        }
        self.call(
            "commands/ack",
            json!({"seqs": seqs, "seq": seqs[0], "state": state, "note": note}),
        )
        .await
    }

    async fn nack_seqs(&self, seqs: &[i64]) -> Result<Value> {
        if self.is_hub_v2() {
            return self
                .hub_v2_post("mail/nack", json!({"bot": self.bot, "seqs": seqs}))
                .await;
        }
        self.call("commands/nack", json!({"seqs": seqs})).await
    }

    /// 崩溃安全常驻守护：先 take 租约 -> 执行 handler 并等待退出码 -> 成功才 ack，拒单 ack --refused，失败则 nack 重投。
    async fn daemon(&mut self) -> Result<Value> {
        let handler = need("--handler")?;
        let mut log = QuietLog::default();
        let (mut net_fails, mut handler_fails) = (0u32, 0u32);
        let mut next_update = std::time::Instant::now();
        loop {
            if update::auto_enabled() && std::time::Instant::now() >= next_update {
                next_update += update::CHECK_EVERY;
                // 检查失败不影响收信，明天再试
                if let Ok(Some(path)) = update::for_daemon().await {
                    restart(&path);
                }
            }
            let list = match self.pull(25_000, false, true).await {
                Ok(l) => l,
                Err(err) => {
                    log.warn(&format!("收取消息失败，将自动重试：{err}"));
                    tokio::time::sleep(backoff(net_fails)).await;
                    net_fails += 1;
                    continue;
                }
            };
            if net_fails > 0 {
                net_fails = 0;
                log.recovered("连接已恢复");
            }
            let mut failed = false;
            let items = list.as_array().cloned().unwrap_or_default();
            for item in items {
                let seq = item["mail_seq"]
                    .as_i64()
                    .or_else(|| item["cmd_seq"].as_i64())
                    .unwrap_or(0);
                if seq <= 0 {
                    continue;
                }
                match run_handler_process(&handler, &item) {
                    HandlerOutcome::Handled => {
                        let _ = self.ack_seqs(&[seq], "handled", None).await;
                    }
                    HandlerOutcome::Refused(reason) => {
                        let _ = self.ack_seqs(&[seq], "refused", Some(&reason)).await;
                    }
                    HandlerOutcome::Retryable(err) => {
                        failed = true;
                        log.warn(&format!("处理程序执行失败，消息 {seq} 已放回队列：{err}"));
                        let _ = self.nack_seqs(&[seq]).await;
                    }
                }
            }
            // 放回的消息会立刻重新投递，逐步拉长间隔，避免空转刷屏
            if failed {
                tokio::time::sleep(backoff(handler_fails)).await;
                handler_fails += 1;
            } else {
                handler_fails = 0;
            }
            if !self.is_hub_v2() && self.relay {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }
}

/// 5、10、20、40 秒，之后每分钟一次。
fn backoff(fails: u32) -> Duration {
    Duration::from_secs((5u64 << fails.min(4)).min(60))
}

/// 守护进程日志：相同错误 10 分钟内只输出一次，再次输出时附上省略次数。
#[derive(Default)]
struct QuietLog {
    last: Option<(String, std::time::Instant, u32)>,
}

impl QuietLog {
    fn line(&mut self, msg: &str) -> Option<String> {
        let mut note = String::new();
        if let Some((last, at, skipped)) = &mut self.last
            && last == msg
        {
            if at.elapsed() < Duration::from_secs(600) {
                *skipped += 1;
                return None;
            }
            note = format!("（此前重复 {skipped} 次已省略）");
        }
        self.last = Some((msg.to_owned(), std::time::Instant::now(), 0));
        Some(format!("{msg}{note}"))
    }
    fn warn(&mut self, msg: &str) {
        if let Some(l) = self.line(msg) {
            eprintln!("{l}");
        }
    }
    fn recovered(&mut self, msg: &str) {
        self.last = None;
        eprintln!("{msg}");
    }
}

/// 用升级后的程序原地替换当前进程，进程号不变，不影响 systemd / launchd 托管。
fn restart(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        eprintln!("miaomo-bot 已升级，正在重启");
        let err = Command::new(path).args(env::args_os().skip(1)).exec();
        eprintln!("重启失败，继续使用当前版本：{err}");
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        eprintln!("miaomo-bot 已升级，下次启动时生效");
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum HandlerOutcome {
    Handled,
    Refused(String),
    Retryable(String),
}

pub fn run_handler_process(handler: &str, item: &Value) -> HandlerOutcome {
    let mut command = Command::new(handler);
    if item["kind"]=="room.speak" {command.env("MIAOMO_CONTEXT","room");}
    let mut child = match command
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return HandlerOutcome::Retryable(e.to_string()),
    };
    // A handler can explicitly refuse before reading stdin. Reap it and preserve
    // exit 77 even if the parent races its close and gets EPIPE.
    let write_error = child.stdin.take().and_then(|mut stdin| {
        stdin.write_all(item.to_string().as_bytes()).err()
    });
    if write_error.as_ref().is_some_and(|e| e.kind() != std::io::ErrorKind::BrokenPipe) {
        let _ = child.kill();
    }
    match child.wait_with_output() {
        Ok(out) => match out.status.code() {
            Some(0) if write_error.is_none() => HandlerOutcome::Handled,
            Some(77) => {
                let msg = String::from_utf8_lossy(&out.stderr)
                    .lines()
                    .next()
                    .unwrap_or("handler refused")
                    .trim()
                    .to_string();
                HandlerOutcome::Refused(if msg.is_empty() {
                    "handler refused".into()
                } else {
                    msg
                })
            }
            _ if write_error.is_some() => HandlerOutcome::Retryable(write_error.unwrap().to_string()),
            code => HandlerOutcome::Retryable(format!("exit code {:?}", code)),
        },
        Err(e) => HandlerOutcome::Retryable(e.to_string()),
    }
}

fn collect_seqs() -> Result<Vec<i64>> {
    let mut seqs = Vec::new();
    if let Some(s) = arg("--seq") {
        for part in s.split(',') {
            if !part.trim().is_empty() {
                seqs.push(part.trim().parse::<i64>()?);
            }
        }
    }
    for pos in positional_after(2) {
        if let Ok(n) = pos.parse::<i64>() {
            seqs.push(n);
        }
    }
    if seqs.is_empty() {
        return Err("缺少消息序号（--seq N 或位置参数）".into());
    }
    Ok(seqs)
}

pub async fn run() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = args.first().cloned().unwrap_or_default();
    if env::var("MIAOMO_CONTEXT").as_deref()==Ok("room") && !matches!(cmd.as_str(),"room"|"help"|"version"){
        return Err("群聊处理器只能使用 room 命令".into());
    }
    if matches!(cmd.as_str(), "--version" | "-V" | "version") {
        println!("miaomo-bot {}", update::VERSION);
        return Ok(());
    }
    if cmd.is_empty() || cmd == "help" || wants_help(&args) {
        let topic = if cmd == "help" { args.get(1) } else { Some(&cmd) };
        println!("{}", help::text(topic.map(String::as_str)));
        return Ok(());
    }
    if arg("--scope").is_some(){return Err("Bot 只支持绑定本人账号".into());}
    if !help::known(&cmd) {
        eprintln!("未知命令：{cmd}。运行 miaomo-bot --help 查看全部命令");
        std::process::exit(2);
    }
    if cmd == "update" {
        println!("{}", update::command(has_flag("--check")).await?);
        return Ok(());
    }

    let hook_event = if cmd == "hook" {
        if hook::manage(&env::args().nth(2).unwrap_or_default())? {
            return Ok(());
        }
        let Some(event) = hook::trigger() else { return Ok(()) };
        Some(event)
    } else {
        None
    };

    let store = CredentialStore::from_env_and_args(profile_name(), arg("--store"));
    // 守护进程自行检查更新并重启
    if cmd != "daemon" {
        update::spawn_daily(&store.config_dir);
    }
    if let Some(event) = hook_event {
        if let Ok((raw, _)) = store.load_raw()
            && let Ok(mut p) = serde_json::from_str::<Profile>(&Zeroizing::new(raw))
        {
            hook::deliver(&mut p, event).await;
        }
        return Ok(());
    }

    if (cmd == "auth" && env::args().nth(2).as_deref() == Some("migrate")) || cmd == "migrate" {
        let out = store.migrate_from_keyring(has_flag("--remove-keyring"))?;
        println!("{out}");
        return Ok(());
    }

    if cmd == "auth" && env::args().nth(2).as_deref() == Some("status") {
        let loaded = store.load_raw_with_meta();
        match loaded {
            Err(reason) => {
                println!(
                    "{}",
                    json!({"ready": false, "code": 3, "error": reason})
                );
                std::process::exit(3);
            }
            Ok((raw, backend, migrated_from_keyring)) => {
                let mut p: Profile = serde_json::from_str(&Zeroizing::new(raw))?;
                let fp = fingerprint(&p.key.public());
                let cred_path = (backend == StoreKind::File)
                    .then(|| store.profile_file().display().to_string());
                let check: std::result::Result<(bool, usize), String> = if p.is_hub_v2() {
                    match p.refresh_hub_catalog_status().await {
                        Ok((confirmed, devs)) => Ok((confirmed, devs.len())),
                        Err(e) => Err(e.to_string()),
                    }
                } else {
                    match p.pull(0, true, false).await {
                        Ok(_) => Ok((true, 1 + p.peers.len())),
                        Err(e) => Err(e.to_string()),
                    }
                };
                match check {
                    Ok((false, dev_count)) => {
                        println!(
                            "{}",
                            json!({
                                "ready": false,
                                "code": 3,
                                "confirmed": false,
                                "bot": p.bot,
                                "protocol": p.protocol,
                                "relay": p.relay,
                                "store": format!("{backend:?}").to_lowercase(),
                                "credential_path": cred_path,
                                "migrated_from_keyring": migrated_from_keyring,
                                "fingerprint": fp,
                                "devices": dev_count,
                                "endpoint": p.endpoint,
                                "error": "尚未在 Miaomo 桌面端输入 6 位确认码完成确认"
                            })
                        );
                        std::process::exit(3);
                    }
                    Ok((true, 0)) if p.is_hub_v2() => {
                        println!(
                            "{}",
                            json!({
                                "ready": false,
                                "code": 3,
                                "confirmed": true,
                                "bot": p.bot,
                                "protocol": p.protocol,
                                "relay": p.relay,
                                "store": format!("{backend:?}").to_lowercase(),
                                "credential_path": cred_path,
                                "migrated_from_keyring": migrated_from_keyring,
                                "fingerprint": fp,
                                "devices": 0,
                                "endpoint": p.endpoint,
                                "error": "当前没有任何已授权本机访问的设备，请在桌面端「设置 → Bot」点「配置权限并接入本机」"
                            })
                        );
                        std::process::exit(3);
                    }
                    Ok((true, dev_count)) => {
                        println!(
                            "{}",
                            json!({
                                "ready": true,
                                "code": 0,
                                "confirmed": true,
                                "bot": p.bot,
                                "protocol": p.protocol,
                                "relay": p.relay,
                                "store": format!("{backend:?}").to_lowercase(),
                                "credential_path": cred_path,
                                "migrated_from_keyring": migrated_from_keyring,
                                "fingerprint": fp,
                                "devices": dev_count,
                                "endpoint": p.endpoint
                            })
                        );
                        return Ok(());
                    }
                    Err(err) => {
                        println!(
                            "{}",
                            json!({
                                "ready": false,
                                "code": 4,
                                "bot": p.bot,
                                "store": format!("{backend:?}").to_lowercase(),
                                "credential_path": cred_path,
                                "migrated_from_keyring": migrated_from_keyring,
                                "fingerprint": fp,
                                "error": err
                            })
                        );
                        std::process::exit(4);
                    }
                }
            }
        }
    }

    if cmd == "pair" {
        // 先做本地存储写读删探针，不可写直接报错退出，绝不白白消费 15 分钟一次性票据！
        let backend = store.preflight().map_err(|e| {
            format!("凭据存储预检失败（未消费配对票据）：{e}。可加 --store file 或设置 MIAOMO_BOT_STORE=file")
        })?;
        let endpoint = env::args()
            .nth(2)
            .ok_or("缺少 endpoint")?
            .trim_end_matches('/')
            .to_owned();
        let join = has_flag("--join");
        let is_v2 = has_flag("--v2") || endpoint.ends_with("/api/bot/v2");
        // v2 只有团队 Hub 提供，漏写 --relay 时也按 Hub 连接
        let relay = has_flag("--relay") || is_v2;
        let url = reqwest::Url::parse(&endpoint)?;
        if !matches!(url.scheme(), "http" | "https")
            || (relay && url.scheme() != "https")
            || url.password().is_some()
        {
            return Err("invalid endpoint".into());
        }
        let roles: Vec<_> = arg("--roles")
            .unwrap_or_default()
            .split(',')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let profile_meta = json!({
            "name": arg("--name").unwrap_or_else(|| "Muse".into()),
            "sub_roles": roles,
            "allow_dynamic_as": true,
            "capabilities": {
                "steer": true,
                "questions": true,
                "todo_plan": true,
                "git_pointers": true,
                "session_news_v2": true,
                "inbox_6state": true
            }
        });

        // 配对时自动携带通知配置（支持 --wake-url 或 MIAOMO_WAKE_URL，前置校验避免浪费 15 分钟票据）
        let pair_wake = PairWakeBundle::from_cli_and_env()?;

        // 零 Hub 多机直连聚合（--join）：复用已有 bot_key，追加一台直连设备进 peers[]
        if join && !relay {
            let (raw, _) = store.load_raw()?;
            let mut existing: Profile = serde_json::from_str(&Zeroizing::new(raw))?;
            let bot = need("--bot")?;
            let peer_pub = need("--peer-key")?;
            let tok = format!("dpb_{}", hex::encode(random::<32>()?));
            let mut claim_payload = json!({"token_hash": hash(&tok), "profile": profile_meta});
            if let Some(ref w) = pair_wake {
                claim_payload["wake"] = w.to_claim_json();
            }
            let v = Profile::call_v1_peer(
                &existing.key,
                &endpoint,
                &bot,
                &peer_pub,
                &tok,
                false,
                "pair/claim",
                claim_payload,
            )
            .await?;
            existing.peers.retain(|x| x.endpoint != endpoint || x.bot != bot);
            existing.peers.push(DirectPeer {
                endpoint,
                bot,
                peer: peer_pub,
                token: tok,
                device_id: String::new(),
                device_slug: arg("--device").unwrap_or_else(|| format!("peer-{}", existing.peers.len() + 1)),
            });
            store.save_raw(&Zeroizing::new(serde_json::to_string(&existing)?))?;
            println!("{v}");
            return Ok(());
        }

        let profile = Profile {
            endpoint: endpoint.clone(),
            bot: need("--bot")?,
            peer: need("--peer-key")?,
            token: format!("dpb_{}", hex::encode(random::<32>()?)),
            key: Identity::generate()?,
            relay,
            protocol: if is_v2 { 2 } else { 1 },
            peers: Vec::new(),
            devices: Vec::new(),
        };

        let result = if profile.is_hub_v2() {
            let ticket = need("--ticket")?;
            let mut claim_body = json!({
                "token": ticket,
                "token_hash": hash(&profile.token),
                "profile": profile_meta
            });
            if let Some(ref w) = pair_wake {
                claim_body["wake"] = w.to_claim_json();
            }
            let frame = profile.key.seal(
                &profile.bot,
                &profile.peer,
                "pair/claim",
                &claim_body,
            )?;
            let http = http_client(35)?;
            let resp = ensure_http_ok(
                http.post(format!("{}/pair/claim", profile.endpoint))
                    .header("X-Miaomo-Protocol", "1")
                    .header("X-DevPulse-Protocol", "1")
                    .header("X-Bot-Token-Hash", hash(&profile.token))
                    .bearer_auth(&ticket)
                    .json(&frame)
                    .send()
                    .await?,
            )
            .await?;
            resp.json::<Value>().await?
        } else {
            let mut claim_body = json!({"token_hash": hash(&profile.token), "profile": profile_meta});
            if let Some(ref w) = pair_wake {
                claim_body["wake"] = w.to_claim_json();
            }
            profile.call("pair/claim", claim_body).await?
        };

        let saved_backend = store.save_raw(&Zeroizing::new(serde_json::to_string(&profile)?))?;
        let fp = fingerprint(&profile.key.public());
        let cred_path = (saved_backend == StoreKind::File)
            .then(|| store.profile_file().display().to_string());
        let mut out = result;
        if out.is_object() {
            out["store"] = json!(format!("{saved_backend:?}").to_lowercase());
            out["preflight"] = json!(format!("{backend:?}").to_lowercase());
            out["credential_path"] = json!(cred_path);
            out["fingerprint"] = json!(fp);
            out["verify_command"] = json!("miaomo-bot auth status");
            if let Some(ref w) = pair_wake {
                out["wake_attached"] = json!(true);
                out["wake_url"] = json!(w.url);
                out["wake_allow_private"] = json!(w.allow_private);
                out["wake_secret_generated"] = json!(w.secret_generated);
                if w.secret_generated {
                    out["wake_secret"] = json!(w.secret);
                }
            }
            out["hint"] = json!(if pair_wake.is_some() {
                "请将 6 位确认码 (sas) 发给用户在 Miaomo 桌面端输入确认（已随配对附带通知配置，确认后自动生效），随后运行 miaomo-bot auth status 完成连通校验"
            } else {
                "请将 6 位确认码 (sas) 发给用户在 Miaomo 桌面端输入确认，确认后运行 miaomo-bot auth status 完成真实连通校验"
            });
        }
        if let Some(sas_code) = out["sas"].as_str() {
            let pretty = if sas_code.len() == 6 {
                format!("{} {}", &sas_code[..3], &sas_code[3..])
            } else {
                sas_code.to_string()
            };
            eprintln!("┌──────────────────────────────────────────────┐");
            eprintln!("│  Miaomo Bot 配对确认码：{pretty:<20} │");
            eprintln!("│  Bot 指纹：{fp:<33} │");
            eprintln!("└──────────────────────────────────────────────┘");
            if let Some(ref p) = cred_path {
                eprintln!("凭据已默认落盘为 0600 文件：{p}");
            }
            if let Some(ref w) = pair_wake {
                eprintln!(
                    "已随配对自动携带通知配置：{}（桌面端确认 6 位码后即刻生效）",
                    w.url
                );
            }
            eprintln!("请在 Miaomo 桌面端输入以上 6 位确认码完成绑定，然后运行 `miaomo-bot auth status` 验证连通。");
        }
        println!("{out}");
        return Ok(());
    }

    let (raw, _) = store.load_raw()?;
    let mut p: Profile = serde_json::from_str(&Zeroizing::new(raw))?;

    if cmd == "rotate" {
        let token = format!("dpb_{}", hex::encode(random::<32>()?));
        if p.is_hub_v2() {
            p.hub_v2_post("rotate", json!({"bot": p.bot, "next_hash": hash(&token)}))
                .await?;
        } else {
            p.call("rotate", json!({"next_hash": hash(&token)})).await?;
        }
        p.token.zeroize();
        p.token = token;
        store.save_raw(&Zeroizing::new(serde_json::to_string(&p)?))?;
        let _ = p.pull(0, true, false).await?;
        println!("令牌已轮换");
        return Ok(());
    }

    if cmd == "endpoint" && p.relay {
        let url = reqwest::Url::parse(&env::args().nth(2).ok_or("缺少 endpoint")?)?;
        if url.scheme() != "https" || url.password().is_some() {
            return Err("HTTPS required".into());
        }
        p.endpoint = url.to_string().trim_end_matches('/').into();
        let _ = p.pull(0, true, false).await?;
        store.save_raw(&Zeroizing::new(serde_json::to_string(&p)?))?;
        println!("中继地址已更新");
        return Ok(());
    }

    if cmd == "outbox" {
        if !p.is_hub_v2() {
            return Err("outbox 命令仅在 Hub v2 双向邮局模式下可用".into());
        }
        let sub = env::args().nth(2).unwrap_or_else(|| "list".into());
        let v = match sub.as_str() {
            "list" => p.hub_v2_post("outbox/list", json!({"bot": p.bot})).await?,
            "cancel" => {
                let mid = env::args().nth(3).ok_or("缺少 msg_id")?;
                p.hub_v2_post("outbox/cancel", json!({"bot": p.bot, "msg_id": mid}))
                    .await?
            }
            _ => return Err("用法：miaomo-bot outbox list | cancel <msg_id>".into()),
        };
        println!("{v}");
        return Ok(());
    }

    let mut payload: Value = serde_json::from_str(&arg("--json").unwrap_or_else(|| "{}".into()))?;
    if !payload.is_object() {
        return Err("需要 JSON 对象".into());
    }
    if let Some(text) = arg("--text") {
        payload["text"] = json!(text);
    }

    let v = match cmd.as_str() {
        "room"=>{
            if has_flag("--hub-room"){
                let hub=p.endpoint.trim_end_matches('/').strip_suffix("/api/bot/v2").ok_or("需要 Hub v2 绑定")?;
                let result=personal_room::exchange(&args,&p.key,hub,&p.token,&p.bot).await?;
                println!("{result}");
                return Ok(());
            }
            let sub=args.get(1).map(String::as_str).unwrap_or("list");
            if !matches!(sub,"list"|"pull"|"send"|"pass"){return Err("room list|pull|send|pass".into())}
            let op=format!("room/{sub}");
            if matches!(sub,"list"|"pull"){
                if p.is_hub_v2(){
                    let inbox=p.pull(0,true,false).await?;
                    json!(inbox.as_array().into_iter().flatten().filter(|i|i["kind"]=="room.speak").collect::<Vec<_>>())
                }else{p.call(&op,payload).await?}
            }else{
                for k in ["id","ticket","mention"]{if let Some(s)=arg(&format!("--{k}")){payload[k]=json!(s);}}
                payload["pass"]=json!(sub=="pass");
                if p.is_hub_v2(){
                    if p.devices.is_empty(){p.refresh_hub_catalog().await?;}
                    let dev=p.resolve_target_device(arg("--device").as_deref(),None,None)?.clone();
                    let frame=p.key.seal_v2(&p.bot,&dev.device_id,&dev.device_pub_key,&op,&payload)?;
                    p.hub_v2_post("mail/send",json!({"bot":p.bot,"device_id":dev.device_id,"frame":frame})).await?
                }else{p.call(&op,payload).await?}
            }
        }
        "pull" => p.pull(wait_ms()?, has_flag("--peek"), !has_flag("--peek")).await?,
        "ack" | "claim" => {
            let seqs = collect_seqs()?;
            let final_state = if has_flag("--held") {
                "held"
            } else if has_flag("--refused") {
                "refused"
            } else {
                "handled"
            };
            let note = arg("--reason").or_else(|| arg("--note"));
            p.ack_seqs(&seqs, final_state, note.as_deref()).await?
        }
        "nack" => {
            let seqs = collect_seqs()?;
            p.nack_seqs(&seqs).await?
        }
        "status" => {
            if p.is_hub_v2() {
                let ids = positional_after(2);
                if ids.is_empty() {
                    return Err("缺少 msg_id".into());
                }
                p.hub_v2_post("mail/status", json!({"bot": p.bot, "msg_ids": ids}))
                    .await?
            } else {
                let seqs = collect_seqs()?;
                p.call("commands/status", json!({"seqs": seqs})).await?
            }
        }
        "emit" => {
            let seq_opt = arg("--seq").map(|s| s.parse::<i64>()).transpose()?;
            let event_id = arg("--event-id").unwrap_or_else(new_id);
            let ev_body = json!({
                "events": [{
                    "turn": need("--turn")?,
                    "kind": need("--kind")?,
                    "seq": seq_opt,
                    "event_id": event_id,
                    "payload": payload
                }]
            });
            if p.is_hub_v2() {
                if p.devices.is_empty() {
                    let _ = p.refresh_hub_catalog().await;
                }
                let dev = p
                    .resolve_target_device(arg("--device").as_deref(), None, None)
                    .map_err(|e| format!("无法确定目标设备：{e}"))?
                    .clone();
                let frame = p
                    .key
                    .seal_v2(&p.bot, &dev.device_id, &dev.device_pub_key, "events", &ev_body)?;
                p.hub_v2_post(
                    "mail/send",
                    json!({"bot": p.bot, "device_id": dev.device_id, "frame": frame}),
                )
                .await?
            } else {
                p.call("events", ev_body).await?
            }
        }
        "remote" | "project" => {
            let action = if cmd == "project" {
                "devices".to_string()
            } else {
                env::args().nth(2).ok_or("缺少 remote 子命令")?
            };
            if action == "devices" || action == "list" {
                if p.is_hub_v2() {
                    let devs = p.refresh_hub_catalog().await?;
                    let _ = store.save_raw(&Zeroizing::new(serde_json::to_string(&p)?));
                    json!({"bot": p.bot, "devices": devs})
                } else if !p.peers.is_empty() {
                    let mut devs = Vec::new();
                    for peer in p.all_direct_peers() {
                        match Profile::call_v1_peer(
                            &p.key,
                            &peer.endpoint,
                            &peer.bot,
                            &peer.peer,
                            &peer.token,
                            false,
                            "owner/devices",
                            json!({}),
                        )
                        .await
                        {
                            Ok(mut info) => {
                                info["online"] = json!(true);
                                info["endpoint"] = json!(peer.endpoint);
                                devs.push(info);
                            }
                            Err(_) => {
                                devs.push(json!({
                                    "device_slug": peer.device_slug,
                                    "endpoint": peer.endpoint,
                                    "online": false,
                                    "projects": []
                                }));
                            }
                        }
                    }
                    json!({"devices": devs})
                } else {
                    p.call("owner/devices", payload).await?
                }
            } else {
                if let Some(proj) = arg("--project") {
                    payload["project"] = json!(proj);
                }
                if let Some(agent) = arg("--agent") {
                    payload["local_agent"] = json!(agent);
                }
                if let Some(task) = arg("--task") {
                    payload["task_id"] = json!(task);
                }
                apply_remote_title(&mut payload, arg("--title"));
                if let Some(aid) = arg("--approval-id") {
                    payload["approval_id"] = json!(aid);
                }
                if let Some(dec) = arg("--decision") {
                    payload["decision"] = json!(dec);
                } else if has_flag("--allow-session") {
                    payload["decision"] = json!("acceptForSession");
                } else if has_flag("--decline") || has_flag("--deny") {
                    payload["decision"] = json!("decline");
                } else if has_flag("--cancel") {
                    payload["decision"] = json!("cancel");
                } else if has_flag("--allow") {
                    payload["decision"] = json!("accept");
                }
                if let Some(policy) = arg("--policy") {
                    payload["security_policy"] = json!(policy);
                }
                if has_flag("--read-only") {
                    payload["read_only"] = json!(true);
                }
                let verify = action == "start" && has_flag("--verify");
                if verify {
                    payload["verify"] = json!(true);
                }
                if let Some(idem) = arg("--idempotency-key") {
                    payload["idempotency_key"] = json!(idem);
                }
                if let Some(role) = current_as_role() {
                    payload["as"] = json!(role);
                }
                if let Some(ttl_s) = arg("--ttl") {
                    payload["expire_if_unclaimed_ms"] =
                        json!(parse_duration_ms(&ttl_s, 86_400_000)?);
                }
                if p.is_hub_v2() {
                    if p.devices.is_empty() {
                        let _ = p.refresh_hub_catalog().await;
                        let _ = store.save_raw(&Zeroizing::new(serde_json::to_string(&p)?));
                    }
                    let proj_hint = payload["project"]
                        .as_str()
                        .or_else(|| payload["project_id"].as_str());
                    let task_hint = payload["task_id"].as_str();
                    let dev = p
                        .resolve_target_device(arg("--device").as_deref(), proj_hint, task_hint)?
                        .clone();
                    let op = format!("owner/{action}");
                    let frame = p.key.seal_v2(
                        &p.bot,
                        &dev.device_id,
                        &dev.device_pub_key,
                        &op,
                        &payload,
                    )?;
                    let ttl_ms = payload["expire_if_unclaimed_ms"]
                        .as_i64()
                        .unwrap_or(24 * 3_600_000);
                    let sent = p.hub_v2_post(
                        "mail/send",
                        json!({
                            "bot": p.bot,
                            "device_id": dev.device_id,
                            "ring": current_as_role().unwrap_or_default(),
                            "ttl_ms": ttl_ms,
                            "frame": frame
                        }),
                    )
                    .await?;
                    if verify {
                        let reply = p.await_reply(&frame.id, VERIFY_REPLY_WAIT).await?;
                        check_verify_reply(&reply)?;
                        reply
                    } else {
                        sent
                    }
                } else {
                    let reply = p.call(&format!("owner/{action}"), payload).await?;
                    if verify {
                        check_verify_reply(&reply)?;
                    }
                    reply
                }
            }
        }
        "daemon" => p.daemon().await?,
        "wake" => {
            if has_flag("--link") || arg("--url").is_none() {
                if p.is_hub_v2() {
                    let res = p
                        .hub_v2_post("wake/ticket", json!({ "bot": p.bot }))
                        .await?;
                    let path = res["path"].as_str().unwrap_or("");
                    let origin = p
                        .endpoint
                        .trim_end_matches('/')
                        .trim_end_matches("/api/bot/v2");
                    let full_url = if path.starts_with('/') {
                        format!("{origin}{path}")
                    } else {
                        format!("{origin}/{path}")
                    };
                    json!({
                        "ok": true,
                        "url": full_url,
                        "ticket": res["ticket"],
                        "expires_at": res["expires_at"],
                        "ttl_sec": res["ttl_sec"],
                        "note": "请把此一次性链接发给主人，30 分钟内打开即可填写 Webhook 地址与签名密钥（提交后立即失效）"
                    })
                } else {
                    return Err("本机直连模式下请打开 Miaomo 桌面端「设置 → Bot → 唤醒配置」生成 30 分钟一次性链接或票据命令（如需直接配置请传入 --ticket --url --secret）".into());
                }
            } else if p.is_hub_v2() {
                let url_val = need("--url")?;
                let (secret, secret_generated) = match arg("--secret")
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                {
                    Some(s) => (s, false),
                    None => (hex::encode(random::<24>()?), true),
                };
                let allow_private = has_flag("--allow-private") || is_likely_private_url(&url_val);
                let mut res = p
                    .hub_v2_post(
                        "wake/configure",
                        json!({
                            "bot": p.bot,
                            "as_role": current_as_role().unwrap_or_default(),
                            "url": url_val,
                            "secret": secret,
                            "auth_header": arg("--auth"),
                            "allow_private": allow_private
                        }),
                    )
                    .await?;
                if secret_generated && res.is_object() {
                    res["secret"] = json!(secret);
                    res["secret_generated"] = json!(true);
                }
                res
            } else {
                let url_val = need("--url")?;
                let (secret, secret_generated) = match arg("--secret")
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                {
                    Some(s) => (s, false),
                    None => (hex::encode(random::<24>()?), true),
                };
                let mut res = p
                    .call(
                        "wake/configure",
                        json!({
                            "ticket": need("--ticket")?,
                            "url": url_val,
                            "secret": secret,
                            "auth_header": arg("--auth"),
                            "as_role": current_as_role().unwrap_or_default()
                        }),
                    )
                    .await?;
                if secret_generated && res.is_object() {
                    res["secret"] = json!(secret);
                    res["secret_generated"] = json!(true);
                }
                res
            }
        }
        _ => return Err(format!("未知命令：{cmd}").into()),
    };
    println!("{v}");
    Ok(())
}

fn format_http_error(status: reqwest::StatusCode, body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body)
        && let Some(msg) = v["error"].as_str().map(str::trim).filter(|s| !s.is_empty())
    {
        return msg.to_owned();
    }
    match status.as_u16() {
        429 => "请求过于频繁，已触发限流（HTTP 429），请稍后再试".into(),
        code @ (401 | 403) => {
            format!("Bot 鉴权失效或未获授权（HTTP {code}），请核对授权状态或重新配对")
        }
        code => format!("请求失败（HTTP {code}）"),
    }
}

async fn ensure_http_ok(resp: reqwest::Response) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().await.unwrap_or_default();
    Err(format_http_error(status, &body).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_file_store_preflight_seal_and_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore {
            kind: StoreKind::File,
            profile: "muse-headless".into(),
            config_dir: dir.path().to_path_buf(),
            master_key: Some("test-master-key-32bytes-minimum!".into()),
        };
        assert_eq!(store.preflight().unwrap(), StoreKind::File);
        let secret_payload = r#"{"bot":"b1","token":"secret-token-xyz"}"#;
        assert_eq!(store.save_raw(secret_payload).unwrap(), StoreKind::File);

        // 磁盘文件必须为加密密文，不含明文 token
        let disk = std::fs::read(store.profile_file()).unwrap();
        assert!(!String::from_utf8_lossy(&disk).contains("secret-token-xyz"));

        let (loaded, kind) = store.load_raw().unwrap();
        assert_eq!(kind, StoreKind::File);
        assert_eq!(loaded, secret_payload);

        // 错误主密钥必须解密失败
        let bad_store = CredentialStore {
            master_key: Some("wrong-key".into()),
            ..store.clone()
        };
        assert!(bad_store.load_raw().is_err());

        // Unix 权限过宽（0644）必须被拒绝
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(store.profile_file(), std::fs::Permissions::from_mode(0o644))
                .unwrap();
            assert!(store.load_raw().is_err());
        }
    }

    #[test]
    fn default_store_is_0600_file_and_supports_idempotent_keyring_migration() {
        let dir = tempfile::tempdir().unwrap();
        let store = CredentialStore {
            kind: StoreKind::Auto,
            profile: "default-hermesh".into(),
            config_dir: dir.path().to_path_buf(),
            master_key: None,
        };
        // 对标 Hermesh：Auto 与默认配置均优先 0600 文件，不依赖系统钥匙串
        assert_eq!(store.preflight().unwrap(), StoreKind::File);

        // 模拟已有钥匙串旧凭据迁入 0600 文件
        let legacy_json = r#"{"bot":"bot-legacy","token":"dpb_legacy_tok"}"#;
        let first = store
            .migrate_payload_to_file(legacy_json, LEGACY_KEYRING_SERVICE)
            .unwrap();
        assert_eq!(first["migrated"], true);
        assert_eq!(first["mode"], "0600");
        assert!(store.profile_file().is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(store.profile_file()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // 再次迁移幂等，不覆盖已有 0600 文件
        let second = store
            .migrate_payload_to_file(r#"{"bot":"other"}"#, KEYRING_SERVICE)
            .unwrap();
        assert_eq!(second["migrated"], false);
        assert_eq!(second["already_file"], true);
        let (loaded, kind) = store.load_raw().unwrap();
        assert_eq!(kind, StoreKind::File);
        assert_eq!(loaded, legacy_json);
    }

    #[test]
    fn multi_device_resolution_supports_device_slash_project_unique_project_and_dtag_handle() {
        let key = Identity::generate().unwrap();
        let p = Profile {
            endpoint: "https://hub.example.com/api/bot/v2".into(),
            bot: "b1".into(),
            peer: key.public(),
            token: "tok".into(),
            key,
            relay: true,
            protocol: 2,
            peers: vec![],
            devices: vec![
                CachedDevice {
                    device_id: "dev-mac".into(),
                    device_slug: "timonx-mac-mini".into(),
                    device_tag: device_tag("dev-mac"),
                    os: "macos".into(),
                    device_pub_key: "a".repeat(128),
                    online: true,
                    last_seen_at: 100,
                    projects: vec![
                        json!({"id":"p1","name":"miaomo","slug":"miaomo"}),
                        json!({"id":"p2","name":"ios-app","slug":"ios-app"}),
                    ],
                    agents: vec!["codex".into()],
                },
                CachedDevice {
                    device_id: "dev-win".into(),
                    device_slug: "timonx-pc".into(),
                    device_tag: device_tag("dev-win"),
                    os: "windows".into(),
                    device_pub_key: "b".repeat(128),
                    online: false,
                    last_seen_at: 50,
                    projects: vec![json!({"id":"p3","name":"miaomo","slug":"miaomo"})],
                    agents: vec!["codex".into()],
                },
            ],
        };
        // <device>/<project> 精确命中离线 Windows 设备
        assert_eq!(
            p.resolve_target_device(None, Some("timonx-pc/miaomo"), None)
                .unwrap()
                .device_id,
            "dev-win"
        );
        // 唯一项目可省设备前缀
        assert_eq!(
            p.resolve_target_device(None, Some("ios-app"), None)
                .unwrap()
                .device_id,
            "dev-mac"
        );
        // 跨机重名项目必须报错提示显式加前缀
        assert!(p.resolve_target_device(None, Some("miaomo"), None).is_err());
        // <dtag>:<task_id> 自路由精确命中目标设备
        let handle = format!("{}:task-99", device_tag("dev-win"));
        assert_eq!(
            p.resolve_target_device(None, None, Some(&handle))
                .unwrap()
                .device_id,
            "dev-win"
        );
    }

    #[cfg(unix)]
    #[test]
    fn daemon_handler_executes_before_ack_and_maps_exit_codes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let make_script = |name: &str, body: &str| {
            let p = dir.path().join(name);
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p.to_string_lossy().to_string()
        };
        let ok_sh = make_script("ok.sh", "#!/bin/sh\ncat >/dev/null\nexit 0\n");
        let deny_sh = make_script("deny.sh", "#!/bin/sh\necho 'quota exceeded' >&2\nexit 77\n");
        let room_sh = make_script("room.sh", "#!/bin/sh\ncat >/dev/null\ntest \"$MIAOMO_CONTEXT\" = room\n");
        assert_eq!(run_handler_process(&room_sh,&json!({"kind":"room.speak"})),HandlerOutcome::Handled);
        assert_eq!(run_handler_process(&deny_sh,&json!({"text":"x".repeat(2_000_000)})),HandlerOutcome::Refused("quota exceeded".into()));
        let fail_sh = make_script("fail.sh", "#!/bin/sh\nexit 75\n");

        assert_eq!(run_handler_process(&ok_sh, &json!({"seq": 1})), HandlerOutcome::Handled);
        assert_eq!(
            run_handler_process(&deny_sh, &json!({"seq": 2})),
            HandlerOutcome::Refused("quota exceeded".into())
        );
        assert!(matches!(
            run_handler_process(&fail_sh, &json!({"seq": 3})),
            HandlerOutcome::Retryable(_)
        ));
    }

    #[test]
    fn pair_wake_bundle_infers_private_and_auto_generates_secret() {
        // 1. 仅传本机地址：自动生成 48 位密钥 + 自动识别为内网地址
        let local = PairWakeBundle::build(
            Some("http://127.0.0.1:8787/wake".into()),
            None,
            Some("Bearer tok".into()),
            Some("ops".into()),
            None,
        )
        .unwrap()
        .expect("local bundle");
        assert!(local.allow_private);
        assert!(local.secret_generated);
        assert_eq!(local.secret.len(), 48);
        assert_eq!(local.auth_header.as_deref(), Some("Bearer tok"));
        assert_eq!(local.as_role, "ops");

        // 2. 公网 HTTPS + 显式密钥
        let pub_b = PairWakeBundle::build(
            Some("https://bot.example.com/wake".into()),
            Some("0123456789abcdef0123456789abcdef".into()),
            None,
            None,
            None,
        )
        .unwrap()
        .expect("public bundle");
        assert!(!pub_b.allow_private);
        assert!(!pub_b.secret_generated);

        // 3. 公网明文 HTTP 且未允许内网 -> 拒绝
        assert!(
            PairWakeBundle::build(Some("http://bot.example.com/wake".into()), None, None, None, None)
                .is_err()
        );
        // 4. 密钥过短 -> 拒绝
        assert!(
            PairWakeBundle::build(
                Some("https://bot.example.com/wake".into()),
                Some("short".into()),
                None,
                None,
                None,
            )
            .is_err()
        );
    }

    #[test]
    fn verify_needs_an_explicit_echo() {
        assert!(check_verify_reply(&json!({"task_id": "t", "verify_enabled": true})).is_ok());
        let old = check_verify_reply(&json!({"task_id": "t-1"})).unwrap_err().to_string();
        assert!(old.contains("核验没有开启") && old.contains("t-1"));
        assert!(check_verify_reply(&json!({"task_id": "t", "verify_enabled": false})).is_err());
        assert!(check_verify_reply(&json!({"error": "核验需要项目绑定本机 Git 仓库"})).unwrap_err().to_string().contains("Git"));
    }

    #[test]
    fn help_flag_is_not_confused_with_option_values() {
        let v = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
        assert!(wants_help(&v("rotate --help")));
        assert!(wants_help(&v("auth status -h")));
        assert!(!wants_help(&v("emit --text -h")));
        assert!(!wants_help(&v("remote start --title -h --text ok")));
    }

    #[test]
    fn remote_title_option_sets_separate_payload_field_when_non_empty() {
        let mut p = json!({"text": "[gpt-5.4] 详细说明"});
        apply_remote_title(&mut p, Some("  补齐标题字段  ".into()));
        assert_eq!(p["title"], json!("补齐标题字段"));
        assert_eq!(p["text"], json!("[gpt-5.4] 详细说明"));

        let mut p2 = json!({"title": "来自json", "text": "内容"});
        apply_remote_title(&mut p2, Some("   ".into()));
        assert_eq!(p2["title"], json!("来自json"));
    }

    #[test]
    fn daemon_log_collapses_repeats_and_backs_off() {
        let mut log = QuietLog::default();
        assert!(log.line("a").is_some());
        assert!(log.line("a").is_none());
        assert!(log.line("b").is_some());
        assert_eq!(backoff(0).as_secs(), 5);
        assert_eq!(backoff(99).as_secs(), 60);
    }

    #[test]
    fn http_error_distinguishes_rate_limit_from_auth_failure() {
        let limit_empty = format_http_error(reqwest::StatusCode::TOO_MANY_REQUESTS, "");
        assert!(limit_empty.contains("限流") && limit_empty.contains("429"));
        assert!(!limit_empty.contains("未授权") && !limit_empty.contains("鉴权失效"));

        let auth_403 = format_http_error(reqwest::StatusCode::FORBIDDEN, "");
        assert!(auth_403.contains("鉴权失效") && auth_403.contains("403"));
        assert!(!auth_403.contains("限流"));

        let auth_401 = format_http_error(reqwest::StatusCode::UNAUTHORIZED, "");
        assert!(auth_401.contains("鉴权失效") && auth_401.contains("401"));

        let server_msg = format_http_error(
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":"该 Bot 并发任务已达上限（当前 3/3），已触发限流"}"#,
        );
        assert_eq!(server_msg, "该 Bot 并发任务已达上限（当前 3/3），已触发限流");
    }
}
