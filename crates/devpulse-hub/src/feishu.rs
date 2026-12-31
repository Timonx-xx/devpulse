//! 团队版 DevPulse Hub 飞书配置安全存储、事件回调与成员 OAuth 身份绑定接口。
//!
//! 凭据存储设计（不再依赖环境变量）：
//! - 管理员通过 `GET/PUT/DELETE /api/feishu/config` 在 DevPulse 内在线配置
//!   App ID / App Secret / Verification Token / Encrypt Key，保存后立即生效，无需重启 Hub；
//! - `app_secret`、`verification_token`、`encrypt_key` 经纯 Rust Encrypt-then-MAC
//!   （SHA-256 CTR + RFC 2104 HMAC-SHA256，字段级域分离密钥 + 随机 16 字节 nonce）加密后存入
//!   `hub.db` 的 `feishu_config` 表；
//! - 32 字节主密钥存于 Hub 数据目录 `.hub-secret.key`（Unix 强制 `0600` 权限，内存销毁 `zeroize`）；
//! - 对外任何接口、Debug 输出与错误文案均绝不回显明文密钥。

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::Json;
use base64::Engine as _;
use devpulse_core::feishu::{HubFeishuCapabilities, HubFeishuConfigView, HubFeishuMemberBinding};
use devpulse_core::ids::now_ms;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroize;

use crate::{ApiError, ApiResult, Hub, bad, push_event, require_admin};

pub const FEISHU_CALLBACK_PATH: &str = "/api/feishu/events/callback";
const KEY_FILE: &str = ".hub-secret.key";
const OAUTH_STATE_TTL_MS: i64 = 10 * 60_000;
const BIND_CODE_TTL_MS: i64 = 10 * 60_000;

pub(crate) const AAD_APP_SECRET: &str = "app_secret";
const AAD_VERIFICATION_TOKEN: &str = "verification_token";
const AAD_ENCRYPT_KEY: &str = "encrypt_key";

/// 可选的飞书 Open API 基址覆写（仅用于沙箱/CI 模拟测试连接本地假飞书服务器；未设置时严格沿用官方域名）。
pub(crate) fn feishu_open_base_override() -> Option<String> {
    parse_feishu_open_base(
        crate::env_dual("MIAOMO_FEISHU_OPEN_BASE", "DEVPULSE_FEISHU_OPEN_BASE").as_deref(),
    )
}

pub(crate) fn parse_feishu_open_base(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim().trim_end_matches('/');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Some(trimmed.to_string())
    } else {
        None
    }
}

pub(crate) fn build_feishu_bot_api(
    app_id: String,
    app_secret: String,
    brand: devpulse_feishu::Brand,
) -> devpulse_feishu::api::FeishuBotApi {
    match feishu_open_base_override() {
        Some(base) => devpulse_feishu::api::FeishuBotApi::with_base(app_id, app_secret, brand, base),
        None => devpulse_feishu::api::FeishuBotApi::new(app_id, app_secret, brand),
    }
}

pub const FEISHU_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS feishu_config (
  id                       INTEGER PRIMARY KEY CHECK (id = 1),
  app_id                   TEXT NOT NULL DEFAULT '',
  app_secret_enc           TEXT,
  verification_token_enc   TEXT,
  encrypt_key_enc          TEXT,
  ws_enabled               INTEGER NOT NULL DEFAULT 0,
  brand                    TEXT NOT NULL DEFAULT 'feishu',
  app_display_name         TEXT NOT NULL DEFAULT '',
  oauth_redirect_confirmed INTEGER NOT NULL DEFAULT 0,
  scope_confirmed          INTEGER NOT NULL DEFAULT 0,
  updated_by               TEXT,
  updated_at               INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS feishu_member_bindings (
  user_id     TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  open_id     TEXT NOT NULL UNIQUE,
  union_id    TEXT,
  tenant_key  TEXT,
  feishu_name TEXT NOT NULL,
  avatar_url  TEXT,
  bound_at    INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS feishu_oauth_states (
  state        TEXT PRIMARY KEY,
  user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  redirect_uri TEXT NOT NULL,
  expires_at   INTEGER NOT NULL,
  created_at   INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS feishu_member_bind_codes (
  user_id    TEXT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
  code       TEXT NOT NULL UNIQUE,
  expires_at INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS feishu_webhook_events (
  event_id    TEXT PRIMARY KEY,
  event_type  TEXT NOT NULL,
  doc_token   TEXT,
  received_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS feishu_dispatches (
  id              TEXT PRIMARY KEY,
  target_user_id  TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  claimed_device  TEXT,
  sender_open_id  TEXT NOT NULL,
  sender_name     TEXT,
  chat_id         TEXT NOT NULL,
  chat_type       TEXT NOT NULL,
  chat_name       TEXT,
  message_id      TEXT NOT NULL UNIQUE,
  parent_id       TEXT,
  parent_task_id  TEXT,
  reply_card_id   TEXT,
  project_hint    TEXT,
  force_new       INTEGER NOT NULL DEFAULT 0,
  mode            TEXT NOT NULL DEFAULT 'analysis',
  prompt          TEXT NOT NULL,
  status          TEXT NOT NULL DEFAULT 'queued',
  task_id         TEXT,
  task_title      TEXT,
  branch          TEXT,
  agent           TEXT,
  result_summary  TEXT,
  capsule_id      TEXT,
  created_at      INTEGER NOT NULL,
  updated_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_feishu_dispatches_target ON feishu_dispatches(target_user_id, status, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_feishu_dispatches_card ON feishu_dispatches(reply_card_id);
CREATE TABLE IF NOT EXISTS feishu_dispatch_approvals (
  token_allow        TEXT PRIMARY KEY,
  token_deny         TEXT NOT NULL UNIQUE,
  dispatch_id        TEXT NOT NULL REFERENCES feishu_dispatches(id) ON DELETE CASCADE,
  approval_id        TEXT NOT NULL,
  target_user_id     TEXT NOT NULL,
  authorized_open_id TEXT NOT NULL,
  task_title         TEXT NOT NULL,
  action_desc        TEXT NOT NULL,
  card_message_id    TEXT NOT NULL,
  decision           TEXT,
  decided_at         INTEGER,
  created_at         INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_feishu_approvals_dispatch ON feishu_dispatch_approvals(dispatch_id);
CREATE TABLE IF NOT EXISTS feishu_dispatch_actions (
  token_execute      TEXT PRIMARY KEY,
  token_cancel       TEXT NOT NULL UNIQUE,
  dispatch_id        TEXT NOT NULL REFERENCES feishu_dispatches(id) ON DELETE CASCADE,
  task_id            TEXT,
  target_user_id     TEXT NOT NULL,
  authorized_open_id TEXT NOT NULL,
  task_title         TEXT NOT NULL,
  project_name       TEXT,
  branch             TEXT,
  agent              TEXT,
  summary            TEXT NOT NULL,
  card_message_id    TEXT NOT NULL,
  decision           TEXT,
  decided_at         INTEGER,
  created_at         INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_feishu_actions_dispatch ON feishu_dispatch_actions(dispatch_id);
"#;

/// 旧库无损补列：为既有 `feishu_config` 补充 `ws_enabled` / `brand`，为 `feishu_dispatches` 补充 `mode`。
pub fn ensure_feishu_bot_columns(conn: &Connection) -> rusqlite::Result<()> {
    let mut st = conn.prepare("PRAGMA table_info(feishu_config)")?;
    let cols: Vec<String> = st
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .collect();
    if !cols.iter().any(|c| c == "ws_enabled") {
        conn.execute("ALTER TABLE feishu_config ADD COLUMN ws_enabled INTEGER NOT NULL DEFAULT 0", [])?;
    }
    if !cols.iter().any(|c| c == "brand") {
        conn.execute("ALTER TABLE feishu_config ADD COLUMN brand TEXT NOT NULL DEFAULT 'feishu'", [])?;
    }
    if !cols.iter().any(|c| c == "app_display_name") {
        conn.execute("ALTER TABLE feishu_config ADD COLUMN app_display_name TEXT NOT NULL DEFAULT ''", [])?;
    }
    if !cols.iter().any(|c| c == "oauth_redirect_confirmed") {
        conn.execute("ALTER TABLE feishu_config ADD COLUMN oauth_redirect_confirmed INTEGER NOT NULL DEFAULT 0", [])?;
    }
    if !cols.iter().any(|c| c == "scope_confirmed") {
        conn.execute("ALTER TABLE feishu_config ADD COLUMN scope_confirmed INTEGER NOT NULL DEFAULT 0", [])?;
    }
    let mut dst = conn.prepare("PRAGMA table_info(feishu_dispatches)")?;
    let dcols: Vec<String> = dst
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .collect();
    if !dcols.iter().any(|c| c == "mode") {
        conn.execute("ALTER TABLE feishu_dispatches ADD COLUMN mode TEXT NOT NULL DEFAULT 'analysis'", [])?;
    }
    if !dcols.iter().any(|c| c == "capsule_id") {
        conn.execute("ALTER TABLE feishu_dispatches ADD COLUMN capsule_id TEXT", [])?;
    }
    // 胶囊列表每行都按 capsule_id 查派活，不可退回全表扫描
    conn.execute("CREATE INDEX IF NOT EXISTS idx_feishu_dispatches_capsule ON feishu_dispatches(capsule_id, updated_at DESC)", [])?;
    if !dcols.iter().any(|c| c == "result_full") {
        conn.execute("ALTER TABLE feishu_dispatches ADD COLUMN result_full TEXT", [])?;
    }
    if !dcols.iter().any(|c| c == "reporter_open_id") {
        conn.execute("ALTER TABLE feishu_dispatches ADD COLUMN reporter_open_id TEXT", [])?;
    }
    // 挂起原因（paused / interrupted / lost）：派活仍是 running，只表示暂时没有进展
    if !dcols.iter().any(|c| c == "hold_reason") {
        conn.execute("ALTER TABLE feishu_dispatches ADD COLUMN hold_reason TEXT", [])?;
    }
    if !dcols.iter().any(|c| c == "hold_note") {
        conn.execute("ALTER TABLE feishu_dispatches ADD COLUMN hold_note TEXT", [])?;
    }
    // 执行设备最近一次报到时间；旧桌面端不报到，保持为空
    if !dcols.iter().any(|c| c == "last_seen_at") {
        conn.execute("ALTER TABLE feishu_dispatches ADD COLUMN last_seen_at INTEGER", [])?;
    }
    let mut ast = conn.prepare("PRAGMA table_info(feishu_dispatch_actions)")?;
    let acols: Vec<String> = ast
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .collect();
    if !acols.iter().any(|c| c == "reporter_open_id") {
        conn.execute("ALTER TABLE feishu_dispatch_actions ADD COLUMN reporter_open_id TEXT", [])?;
    }
    Ok(())
}

/// F1-F3 飞书群聊提单分流、卡片按钮闭环与免绑定权限增量迁移（只追加、幂等执行）。
pub fn ensure_feishu_intake_routing_migrations(conn: &Connection) -> rusqlite::Result<()> {
    let mut cst = conn.prepare("PRAGMA table_info(capsules)")?;
    let ccols: Vec<String> = cst
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .collect();
    if !ccols.iter().any(|c| c == "reporter_open_id") {
        conn.execute("ALTER TABLE capsules ADD COLUMN reporter_open_id TEXT", [])?;
    }
    if !ccols.iter().any(|c| c == "reporter_name") {
        conn.execute("ALTER TABLE capsules ADD COLUMN reporter_name TEXT", [])?;
    }
    if !ccols.iter().any(|c| c == "intended_assignee_open_id") {
        conn.execute("ALTER TABLE capsules ADD COLUMN intended_assignee_open_id TEXT", [])?;
    }

    let mut est = conn.prepare("PRAGMA table_info(capsule_events)")?;
    let ecols: Vec<String> = est
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .collect();
    if !ecols.iter().any(|c| c == "actor_name") {
        conn.execute("ALTER TABLE capsule_events ADD COLUMN actor_name TEXT", [])?;
    }
    if !ecols.iter().any(|c| c == "actor_open_id") {
        conn.execute("ALTER TABLE capsule_events ADD COLUMN actor_open_id TEXT", [])?;
    }

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS feishu_capsule_cards (
           capsule_id                TEXT PRIMARY KEY REFERENCES capsules(id) ON DELETE CASCADE,
           project_id                TEXT NOT NULL,
           chat_id                   TEXT NOT NULL,
           chat_type                 TEXT NOT NULL,
           source_message_id         TEXT NOT NULL,
           card_message_id           TEXT NOT NULL,
           reporter_open_id          TEXT NOT NULL,
           reporter_name             TEXT NOT NULL,
           intended_assignee_open_id TEXT,
           intended_assignee_name    TEXT,
           card_stage                TEXT NOT NULL,
           card_revision             INTEGER NOT NULL DEFAULT 1,
           active_dispatch_id        TEXT,
           updated_at                INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_feishu_capsule_cards_mid ON feishu_capsule_cards(card_message_id);
         CREATE INDEX IF NOT EXISTS idx_feishu_capsule_cards_src ON feishu_capsule_cards(source_message_id);
         CREATE TABLE IF NOT EXISTS feishu_capsule_card_tokens (
           token               TEXT PRIMARY KEY,
           capsule_id          TEXT NOT NULL REFERENCES capsules(id) ON DELETE CASCADE,
           card_revision       INTEGER NOT NULL,
           action_kind         TEXT NOT NULL,
           consumed_at         INTEGER,
           consumed_by_open_id TEXT,
           created_at          INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_feishu_capsule_tokens_cap ON feishu_capsule_card_tokens(capsule_id, card_revision);
         CREATE TABLE IF NOT EXISTS hub_feishu_chat_projects (
           chat_id    TEXT PRIMARY KEY,
           project_id TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
           bound_by   TEXT NOT NULL,
           updated_at INTEGER NOT NULL
         );
         CREATE TABLE IF NOT EXISTS bitable_writeback_outbox (
           id            TEXT PRIMARY KEY,
           capsule_id    TEXT NOT NULL,
           source_ref    TEXT NOT NULL,
           app_token     TEXT NOT NULL,
           table_id      TEXT NOT NULL,
           record_id     TEXT NOT NULL,
           stage         TEXT NOT NULL,
           payload_json  TEXT NOT NULL,
           attempts      INTEGER NOT NULL DEFAULT 0,
           next_retry_at INTEGER NOT NULL,
           lease_until   INTEGER NOT NULL DEFAULT 0,
           last_error    TEXT,
           created_at    INTEGER NOT NULL,
           updated_at    INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_writeback_outbox_due ON bitable_writeback_outbox(next_retry_at);
         CREATE INDEX IF NOT EXISTS idx_writeback_outbox_ref ON bitable_writeback_outbox(source_ref);",
    )?;

    // 转为「待处理」的时间；为空表示仍会自动重试
    let has_blocked: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('bitable_writeback_outbox') WHERE name='blocked_at')",
        [],
        |r| r.get(0),
    )?;
    if !has_blocked {
        conn.execute("ALTER TABLE bitable_writeback_outbox ADD COLUMN blocked_at INTEGER", [])?;
    }

    let mut fcc_st = conn.prepare("PRAGMA table_info(feishu_capsule_cards)")?;
    let fcc_cols: Vec<String> = fcc_st
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .collect();
    drop(fcc_st);
    if !fcc_cols.iter().any(|c| c == "chat_name") {
        conn.execute("ALTER TABLE feishu_capsule_cards ADD COLUMN chat_name TEXT", [])?;
    }
    if !fcc_cols.iter().any(|c| c == "cancelled_by_name") {
        conn.execute("ALTER TABLE feishu_capsule_cards ADD COLUMN cancelled_by_name TEXT", [])?;
    }

    // 回填清洗历史飞书脏标题（去除原始 HTML 标签、<p>https://... 与旧 [团队飞书]/[飞书] 前缀），幂等且仅改脏行
    let dirty_caps: Vec<(String, String)> = {
        let mut st = conn.prepare(
            "SELECT id, title FROM capsules
             WHERE title LIKE '%<%' OR title LIKE '[团队飞书]%' OR title LIKE '[飞书]%' OR title LIKE '【飞书提单】%'",
        )?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .filter_map(Result::ok)
            .collect()
    };
    for (id, raw_title) in dirty_caps {
        let cleaned = devpulse_feishu::clean_feishu_title(&raw_title, 72);
        if !cleaned.is_empty() && cleaned != raw_title {
            let _ = conn.execute("UPDATE capsules SET title=?1 WHERE id=?2", params![cleaned, id]);
        }
    }
    let dirty_disps: Vec<(String, String)> = {
        let mut st = conn.prepare(
            "SELECT id, task_title FROM feishu_dispatches
             WHERE task_title IS NOT NULL
               AND (task_title LIKE '%<%' OR task_title LIKE '[团队飞书]%' OR task_title LIKE '[飞书]%' OR task_title LIKE '【飞书提单】%')",
        )?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .filter_map(Result::ok)
            .collect()
    };
    for (id, raw_title) in dirty_disps {
        let cleaned = devpulse_feishu::clean_feishu_title(&raw_title, 72);
        if !cleaned.is_empty() && cleaned != raw_title {
            let _ = conn.execute("UPDATE feishu_dispatches SET task_title=?1 WHERE id=?2", params![cleaned, id]);
        }
    }
    Ok(())
}

struct MasterKey([u8; 32]);

impl Drop for MasterKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Hub 数据库敏感字段加密器（Encrypt-then-MAC：SHA-256 CTR + HMAC-SHA256）。
#[derive(Clone)]
pub struct HubSecretCipher {
    master: Arc<std::sync::RwLock<MasterKey>>,
    key_path: Option<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct CipherEnvelope {
    v: u8,
    nonce: String,
    ciphertext: String,
    mac: String,
}

impl HubSecretCipher {
    /// 根据 SQLite 数据库路径初始化加密器：
    /// - 磁盘数据库：读取或原子生成同目录 `.hub-secret.key`（Unix 0600）；
    /// - `:memory:` 测试数据库：生成进程内临时随机主密钥。
    pub fn for_db_path(db_path: &Path) -> Result<Self, String> {
        let raw_str = db_path.to_string_lossy();
        if raw_str.is_empty() || raw_str == ":memory:" {
            let mut key = [0u8; 32];
            getrandom::fill(&mut key).map_err(|e| format!("生成 Hub 主密钥失败：{e}"))?;
            return Ok(Self {
                master: Arc::new(std::sync::RwLock::new(MasterKey(key))),
                key_path: None,
            });
        }
        let dir = db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let key_path = dir.join(KEY_FILE);
        let key = if key_path.exists() {
            let mut text = std::fs::read_to_string(&key_path).map_err(|e| format!("读取 Hub 密钥文件失败：{e}"))?;
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(text.trim())
                .map_err(|_| "Hub 密钥文件格式已损坏".to_string())?;
            text.zeroize();
            if decoded.len() != 32 {
                return Err("Hub 密钥文件长度异常".into());
            }
            let mut buf = [0u8; 32];
            buf.copy_from_slice(&decoded);
            buf
        } else {
            std::fs::create_dir_all(&dir).map_err(|e| format!("创建 Hub 数据目录失败：{e}"))?;
            let mut buf = [0u8; 32];
            getrandom::fill(&mut buf).map_err(|e| format!("生成 Hub 主密钥失败：{e}"))?;
            let mut encoded = base64::engine::general_purpose::STANDARD.encode(buf);
            write_private(&key_path, encoded.as_bytes())?;
            encoded.zeroize();
            buf
        };
        Ok(Self {
            master: Arc::new(std::sync::RwLock::new(MasterKey(key))),
            key_path: Some(key_path),
        })
    }

    #[allow(dead_code)]
    pub(crate) fn export_master_key(&self) -> [u8; 32] {
        self.master.read().unwrap_or_else(|e| e.into_inner()).0
    }

    /// 构造仅内存主密钥加密器（用于导入暂存库密文验真，不触碰磁盘密钥文件）。
    pub(crate) fn from_memory_key(key: [u8; 32]) -> Self {
        Self {
            master: Arc::new(std::sync::RwLock::new(MasterKey(key))),
            key_path: None,
        }
    }

    /// 灾备重建时原子替换 `.hub-secret.key` 与内存主密钥（零重启即可无缝恢复既有飞书密文）。
    pub(crate) fn replace_master_key(&self, new_key: [u8; 32]) -> Result<(), String> {
        if let Some(ref key_path) = self.key_path {
            if let Some(parent) = key_path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("创建密钥目录失败：{e}"))?;
            }
            let mut encoded = base64::engine::general_purpose::STANDARD.encode(new_key);
            write_private(key_path, encoded.as_bytes())?;
            encoded.zeroize();
        }
        let mut guard = self.master.write().unwrap_or_else(|e| e.into_inner());
        guard.0.zeroize();
        guard.0.copy_from_slice(&new_key);
        Ok(())
    }

    pub fn backend_name(&self) -> &'static str {
        #[cfg(unix)]
        {
            "sqlite_encrypted_0600"
        }
        #[cfg(not(unix))]
        {
            "sqlite_encrypted"
        }
    }

    pub fn encrypt(&self, field: &str, plaintext: &str) -> Result<String, String> {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|e| format!("生成随机数失败：{e}"))?;
        let (mut enc_key, mut mac_key) = {
            let m = self.master.read().unwrap_or_else(|e| e.into_inner());
            derive_subkeys(&m.0, field)
        };
        let ct = xor_keystream(&enc_key, &nonce, plaintext.as_bytes());
        enc_key.zeroize();
        let mac = compute_mac(&mac_key, 1, field, &nonce, &ct);
        mac_key.zeroize();
        let env = CipherEnvelope {
            v: 1,
            nonce: base64::engine::general_purpose::STANDARD.encode(nonce),
            ciphertext: base64::engine::general_purpose::STANDARD.encode(&ct),
            mac: base64::engine::general_purpose::STANDARD.encode(mac),
        };
        serde_json::to_string(&env).map_err(|e| format!("编码密文信封失败：{e}"))
    }

    pub fn decrypt(&self, field: &str, encoded: &str) -> Result<String, String> {
        let env: CipherEnvelope =
            serde_json::from_str(encoded).map_err(|_| "Hub 飞书密文格式已损坏，请管理员重新保存配置".to_string())?;
        if env.v != 1 {
            return Err("不支持的 Hub 飞书密文版本".into());
        }
        let nonce = base64::engine::general_purpose::STANDARD
            .decode(&env.nonce)
            .map_err(|_| "Hub 飞书密文 nonce 已损坏".to_string())?;
        let ct = base64::engine::general_purpose::STANDARD
            .decode(&env.ciphertext)
            .map_err(|_| "Hub 飞书密文内容已损坏".to_string())?;
        let mac = base64::engine::general_purpose::STANDARD
            .decode(&env.mac)
            .map_err(|_| "Hub 飞书密文校验码已损坏".to_string())?;
        if nonce.len() != 16 || mac.len() != 32 {
            return Err("Hub 飞书密文校验字段长度异常".into());
        }
        let (mut enc_key, mut mac_key) = {
            let m = self.master.read().unwrap_or_else(|e| e.into_inner());
            derive_subkeys(&m.0, field)
        };
        let expected = compute_mac(&mac_key, env.v, field, &nonce, &ct);
        let mac_ok = bool::from(expected.ct_eq(mac.as_slice()));
        mac_key.zeroize();
        if !mac_ok {
            enc_key.zeroize();
            return Err("Hub 飞书密钥完整性校验失败，请管理员重新保存配置".into());
        }
        let pt = xor_keystream(&enc_key, &nonce, &ct);
        enc_key.zeroize();
        match String::from_utf8(pt) {
            Ok(s) => Ok(s),
            Err(e) => {
                let mut bytes = e.into_bytes();
                bytes.zeroize();
                Err("Hub 飞书密钥解码失败，请管理员重新保存配置".into())
            }
        }
    }

    /// 二进制对象加密（Encrypt-then-MAC）：`b"DPENC1"`(6B) + nonce(16B) + mac(32B) + ciphertext。
    pub fn encrypt_bytes(&self, field: &str, plaintext: &[u8]) -> Result<Vec<u8>, String> {
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce).map_err(|e| format!("生成随机数失败：{e}"))?;
        let (mut enc_key, mut mac_key) = {
            let m = self.master.read().unwrap_or_else(|e| e.into_inner());
            derive_subkeys(&m.0, field)
        };
        let ct = xor_keystream(&enc_key, &nonce, plaintext);
        enc_key.zeroize();
        let mac = compute_mac(&mac_key, 1, field, &nonce, &ct);
        mac_key.zeroize();
        let mut out = Vec::with_capacity(6 + 16 + 32 + ct.len());
        out.extend_from_slice(b"DPENC1");
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&mac);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    /// 二进制对象解密并常量时间验证 MAC。
    pub fn decrypt_bytes(&self, field: &str, encoded: &[u8]) -> Result<Vec<u8>, String> {
        if encoded.len() < 6 + 16 + 32 || &encoded[0..6] != b"DPENC1" {
            return Err("密文对象头格式无效或已损坏".into());
        }
        let nonce = &encoded[6..22];
        let mac = &encoded[22..54];
        let ct = &encoded[54..];
        let (mut enc_key, mut mac_key) = {
            let m = self.master.read().unwrap_or_else(|e| e.into_inner());
            derive_subkeys(&m.0, field)
        };
        let expected = compute_mac(&mac_key, 1, field, nonce, ct);
        let mac_ok = bool::from(expected.ct_eq(mac));
        mac_key.zeroize();
        if !mac_ok {
            enc_key.zeroize();
            return Err("密文对象完整性校验失败".into());
        }
        let pt = xor_keystream(&enc_key, nonce, ct);
        enc_key.zeroize();
        Ok(pt)
    }
}

#[derive(Default)]
pub(crate) struct StoredFeishuConfig {
    pub app_id: String,
    pub app_secret_enc: Option<String>,
    pub verification_token_enc: Option<String>,
    pub encrypt_key_enc: Option<String>,
    pub ws_enabled: bool,
    pub brand: String,
    pub app_display_name: String,
    pub oauth_redirect_confirmed: bool,
    pub scope_confirmed: bool,
    pub updated_by: Option<String>,
    pub updated_by_name: Option<String>,
    pub updated_at: Option<i64>,
}

fn app_id_tail_of(app_id: &str) -> Option<String> {
    let trimmed = app_id.trim();
    if trimmed.is_empty() {
        return None;
    }
    let chars: Vec<char> = trimmed.chars().collect();
    let tail_len = chars.len().min(6);
    Some(chars[chars.len() - tail_len..].iter().collect())
}

impl StoredFeishuConfig {
    pub(crate) fn capabilities(&self) -> HubFeishuCapabilities {
        let app_id_configured = !self.app_id.is_empty();
        let oauth_configured = app_id_configured && self.app_secret_enc.is_some();
        let callback_configured = self.verification_token_enc.is_some() || self.encrypt_key_enc.is_some();
        let mode = if oauth_configured || callback_configured {
            "configured"
        } else {
            "reserved"
        };
        let display_name = (!self.app_display_name.trim().is_empty()).then(|| self.app_display_name.trim().to_string());
        HubFeishuCapabilities {
            mode: mode.into(),
            app_id_configured,
            oauth_configured,
            callback_configured,
            signature_enforced: self.encrypt_key_enc.is_some(),
            callback_path: FEISHU_CALLBACK_PATH.into(),
            ws_enabled: self.ws_enabled && oauth_configured,
            brand: if self.brand.is_empty() { "feishu".into() } else { self.brand.clone() },
            app_id_tail: app_id_tail_of(&self.app_id),
            app_display_name: display_name,
            oauth_redirect_confirmed: oauth_configured && self.oauth_redirect_confirmed,
            scope_confirmed: oauth_configured && self.scope_confirmed,
        }
    }

    pub(crate) fn view(&self, backend: &str) -> HubFeishuConfigView {
        let display_name = (!self.app_display_name.trim().is_empty()).then(|| self.app_display_name.trim().to_string());
        HubFeishuConfigView {
            app_id: self.app_id.clone(),
            has_app_secret: self.app_secret_enc.is_some(),
            has_verification_token: self.verification_token_enc.is_some(),
            has_encrypt_key: self.encrypt_key_enc.is_some(),
            storage_backend: backend.into(),
            callback_path: FEISHU_CALLBACK_PATH.into(),
            updated_at: self.updated_at,
            updated_by: self.updated_by.clone(),
            updated_by_name: self.updated_by_name.clone(),
            ws_enabled: self.ws_enabled,
            brand: if self.brand.is_empty() { "feishu".into() } else { self.brand.clone() },
            app_display_name: display_name,
            oauth_redirect_confirmed: self.oauth_redirect_confirmed,
            scope_confirmed: self.scope_confirmed,
        }
    }
}

struct RuntimeCallbackSecrets {
    verification_token: Option<String>,
    encrypt_key: Option<String>,
}

impl Drop for RuntimeCallbackSecrets {
    fn drop(&mut self) {
        if let Some(s) = self.verification_token.as_mut() {
            s.zeroize();
        }
        if let Some(s) = self.encrypt_key.as_mut() {
            s.zeroize();
        }
    }
}

impl fmt::Debug for RuntimeCallbackSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeCallbackSecrets")
            .field("verification_token", &self.verification_token.as_ref().map(|_| "[REDACTED]"))
            .field("encrypt_key", &self.encrypt_key.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

pub(crate) fn load_stored_config(db: &Connection) -> rusqlite::Result<StoredFeishuConfig> {
    let row = db
        .query_row(
            "SELECT c.app_id, c.app_secret_enc, c.verification_token_enc, c.encrypt_key_enc,
                    c.updated_by,
                    CASE WHEN c.updated_by IS NULL THEN NULL ELSE COALESCE(u.display_name, '已注销成员') END,
                    c.updated_at,
                    c.ws_enabled,
                    c.brand,
                    c.app_display_name,
                    c.oauth_redirect_confirmed,
                    c.scope_confirmed
             FROM feishu_config c
             LEFT JOIN users u ON u.id = c.updated_by
             WHERE c.id = 1",
            [],
            |r| {
                Ok(StoredFeishuConfig {
                    app_id: r.get(0)?,
                    app_secret_enc: r.get(1)?,
                    verification_token_enc: r.get(2)?,
                    encrypt_key_enc: r.get(3)?,
                    updated_by: r.get(4)?,
                    updated_by_name: r.get(5)?,
                    updated_at: Some(r.get(6)?),
                    ws_enabled: r.get::<_, i64>(7)? != 0,
                    brand: r.get::<_, String>(8)?,
                    app_display_name: r.get::<_, String>(9).unwrap_or_default(),
                    oauth_redirect_confirmed: r.get::<_, i64>(10).unwrap_or(0) != 0,
                    scope_confirmed: r.get::<_, i64>(11).unwrap_or(0) != 0,
                })
            },
        )
        .optional()?;
    Ok(row.unwrap_or_else(|| StoredFeishuConfig {
        brand: "feishu".into(),
        ..Default::default()
    }))
}

fn load_callback_secrets(db: &Connection, cipher: &HubSecretCipher) -> Result<RuntimeCallbackSecrets, ApiError> {
    let stored = load_stored_config(db)?;
    let verification_token = match stored.verification_token_enc.as_deref() {
        Some(enc) => Some(
            cipher
                .decrypt(AAD_VERIFICATION_TOKEN, enc)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?,
        ),
        None => None,
    };
    let encrypt_key = match stored.encrypt_key_enc.as_deref() {
        Some(enc) => Some(
            cipher
                .decrypt(AAD_ENCRYPT_KEY, enc)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?,
        ),
        None => None,
    };
    Ok(RuntimeCallbackSecrets {
        verification_token,
        encrypt_key,
    })
}

pub async fn capabilities(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    hub.auth_db(&db, &headers)?;
    let stored = load_stored_config(&db)?;
    Ok(Json(json!({ "feishu": stored.capabilities() })))
}

/// 管理员查看当前团队版飞书配置（脱敏视图，绝不返回明文密钥）。
pub async fn get_config(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    let actor = hub.auth_db(&db, &headers)?;
    require_admin(&actor)?;
    let stored = load_stored_config(&db)?;
    Ok(Json(json!({
        "config": stored.view(hub.cipher.backend_name()),
        "capabilities": stored.capabilities(),
    })))
}

#[derive(Deserialize, Default)]
pub struct SaveHubFeishuConfigReq {
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub app_secret: Option<String>,
    #[serde(default)]
    pub clear_app_secret: bool,
    #[serde(default)]
    pub verification_token: Option<String>,
    #[serde(default)]
    pub clear_verification_token: bool,
    #[serde(default)]
    pub encrypt_key: Option<String>,
    #[serde(default)]
    pub clear_encrypt_key: bool,
    #[serde(default)]
    pub ws_enabled: Option<bool>,
    #[serde(default)]
    pub brand: Option<String>,
    #[serde(default)]
    pub app_display_name: Option<String>,
    #[serde(default)]
    pub oauth_redirect_confirmed: Option<bool>,
    #[serde(default)]
    pub scope_confirmed: Option<bool>,
}

fn validate_secret_input(label: &str, raw: &str) -> Result<String, ApiError> {
    let v = raw.trim();
    if v.len() > 512 {
        return Err(bad(&format!("{label} 长度超出限制（最多 512 字符）")));
    }
    if v.chars().any(|c| c.is_control()) {
        return Err(bad(&format!("{label} 不能包含换行或控制字符")));
    }
    Ok(v.to_string())
}

fn resolve_secret_column(
    cipher: &HubSecretCipher,
    field_aad: &str,
    label: &str,
    existing: Option<String>,
    incoming: Option<&str>,
    clear: bool,
) -> Result<Option<String>, ApiError> {
    if clear {
        return Ok(None);
    }
    if let Some(raw) = incoming {
        let mut clean = validate_secret_input(label, raw)?;
        if !clean.is_empty() {
            let enc = cipher
                .encrypt(field_aad, &clean)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            clean.zeroize();
            return Ok(Some(enc));
        }
    }
    Ok(existing)
}

/// 管理员保存团队版飞书配置（敏感字段加密落盘至 Hub SQLite，立即生效）。
pub async fn save_config(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<SaveHubFeishuConfigReq>) -> ApiResult {
    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let actor = hub.auth_db(&tx, &headers)?;
    require_admin(&actor)?;

    let existing = load_stored_config(&tx)?;
    let app_id = match req.app_id {
        Some(raw) => {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                if trimmed.len() < 4 || trimmed.len() > 128 || !trimmed.chars().all(|c| c.is_ascii_graphic()) {
                    return Err(bad("App ID 格式非法（需 4-128 位可见 ASCII 字符，如 cli_xxxxxxxx）"));
                }
            }
            trimmed.to_string()
        }
        None => existing.app_id.clone(),
    };

    let app_secret_enc = resolve_secret_column(
        &hub.cipher,
        AAD_APP_SECRET,
        "App Secret",
        existing.app_secret_enc,
        req.app_secret.as_deref(),
        req.clear_app_secret,
    )?;
    let verification_token_enc = resolve_secret_column(
        &hub.cipher,
        AAD_VERIFICATION_TOKEN,
        "Verification Token",
        existing.verification_token_enc,
        req.verification_token.as_deref(),
        req.clear_verification_token,
    )?;
    let encrypt_key_enc = resolve_secret_column(
        &hub.cipher,
        AAD_ENCRYPT_KEY,
        "Encrypt Key",
        existing.encrypt_key_enc,
        req.encrypt_key.as_deref(),
        req.clear_encrypt_key,
    )?;

    let ws_enabled = req.ws_enabled.unwrap_or(existing.ws_enabled);
    let brand = req
        .brand
        .as_deref()
        .map(|b| if b.trim().eq_ignore_ascii_case("lark") { "lark".to_string() } else { "feishu".to_string() })
        .unwrap_or_else(|| if existing.brand.is_empty() { "feishu".into() } else { existing.brand.clone() });
    let app_display_name = match req.app_display_name {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.chars().count() > 64 {
                return Err(bad("应用显示名称最多 64 个字符"));
            }
            if trimmed.chars().any(|c| c.is_control()) {
                return Err(bad("应用显示名称不能包含控制字符"));
            }
            trimmed.to_string()
        }
        None => existing.app_display_name.clone(),
    };
    let app_changed = app_id != existing.app_id;
    let oauth_redirect_confirmed = req
        .oauth_redirect_confirmed
        .unwrap_or(if app_changed { false } else { existing.oauth_redirect_confirmed });
    let scope_confirmed = req
        .scope_confirmed
        .unwrap_or(if app_changed { false } else { existing.scope_confirmed });

    let now = now_ms();
    tx.execute(
        "INSERT INTO feishu_config(
           id, app_id, app_secret_enc, verification_token_enc, encrypt_key_enc,
           ws_enabled, brand, app_display_name, oauth_redirect_confirmed, scope_confirmed, updated_by, updated_at
         )
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(id) DO UPDATE SET
           app_id = excluded.app_id,
           app_secret_enc = excluded.app_secret_enc,
           verification_token_enc = excluded.verification_token_enc,
           encrypt_key_enc = excluded.encrypt_key_enc,
           ws_enabled = excluded.ws_enabled,
           brand = excluded.brand,
           app_display_name = excluded.app_display_name,
           oauth_redirect_confirmed = excluded.oauth_redirect_confirmed,
           scope_confirmed = excluded.scope_confirmed,
           updated_by = excluded.updated_by,
           updated_at = excluded.updated_at",
        params![
            app_id,
            app_secret_enc,
            verification_token_enc,
            encrypt_key_enc,
            if ws_enabled { 1 } else { 0 },
            brand,
            app_display_name,
            if oauth_redirect_confirmed { 1 } else { 0 },
            if scope_confirmed { 1 } else { 0 },
            actor.id,
            now
        ],
    )?;

    let stored = load_stored_config(&tx)?;
    let view = stored.view(hub.cipher.backend_name());
    let caps = stored.capabilities();
    tx.commit()?;
    drop(conn);
    hub.sync_feishu_ws();
    hub.stream.notify_team("contacts.updated", &actor.id);
    Ok(Json(json!({
        "ok": true,
        "config": view,
        "capabilities": caps,
    })))
}

/// 管理员清空团队版飞书配置。
pub async fn delete_config(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let actor = hub.auth_db(&tx, &headers)?;
    require_admin(&actor)?;
    tx.execute("DELETE FROM feishu_config WHERE id = 1", [])?;
    let empty = StoredFeishuConfig { brand: "feishu".into(), ..Default::default() };
    let view = empty.view(hub.cipher.backend_name());
    let caps = empty.capabilities();
    tx.commit()?;
    drop(conn);
    hub.sync_feishu_ws();
    Ok(Json(json!({
        "ok": true,
        "config": view,
        "capabilities": caps,
    })))
}

/// 从飞书侧返回的人名中清洗出真实可信昵称（拒绝空串、占位名「飞书个人用户」、原始 `ou_` ID，
/// 以及 `display_person_name` 在昵称缺失时自拼的「飞书用户(ou_…)」）；
/// 绝不用 Hub 成员 `display_name` 冒充飞书账号实名。
pub(crate) fn clean_real_feishu_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("ou_")
        || trimmed.starts_with("飞书用户(ou_")
        || devpulse_feishu::parser::is_placeholder_feishu_name(trimmed)
    {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 取飞书 `open_id` 末尾 4 位脱敏标识（供排查串绑核对，不暴露完整 ID）。
pub(crate) fn open_id_tail(open_id: &str) -> Option<String> {
    let trimmed = open_id.trim();
    let count = trimmed.chars().count();
    if count >= 4 {
        Some(trimmed.chars().skip(count - 4).collect())
    } else {
        None
    }
}

/// 检查给定飞书实名是否与同团队内**另一位**活跃 Hub 成员的 `display_name` 同名（典型串绑/错绑告警信号）。
pub(crate) fn find_feishu_name_collision(db: &Connection, exclude_user_id: &str, feishu_name: &str) -> Option<String> {
    let target = clean_real_feishu_name(feishu_name)?;
    db.query_row(
        "SELECT display_name FROM users
         WHERE id != ?1
           AND id NOT IN (SELECT user_id FROM disabled_users)
           AND LOWER(TRIM(display_name)) = LOWER(?2)
         LIMIT 1",
        params![exclude_user_id, target],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty())
}

#[derive(Debug, Clone)]
pub(crate) struct FeishuIdentityCheck {
    pub real_feishu_name: Option<String>,
    pub open_id_tail: Option<String>,
    pub name_mismatch: bool,
    pub collision_with: Option<String>,
}

/// 核对成员当前绑定的飞书账号实名与 Hub 成员显示名是否一致，以及是否与其他成员撞名（疑似串绑）。
pub(crate) fn inspect_feishu_identity(
    db: &Connection,
    user_id: &str,
    display_name: &str,
    open_id: &str,
    raw_feishu_name: &str,
) -> FeishuIdentityCheck {
    let real_feishu_name = clean_real_feishu_name(raw_feishu_name);
    let tail = open_id_tail(open_id);
    let hub_name = display_name.trim();
    let name_mismatch = real_feishu_name
        .as_deref()
        .is_some_and(|fnm| !hub_name.is_empty() && !fnm.eq_ignore_ascii_case(hub_name));
    let collision_with = if name_mismatch {
        real_feishu_name
            .as_deref()
            .and_then(|fnm| find_feishu_name_collision(db, user_id, fnm))
    } else {
        None
    };
    FeishuIdentityCheck {
        real_feishu_name,
        open_id_tail: tail,
        name_mismatch,
        collision_with,
    }
}

/// 用飞书 API/多维表真实观测到的 `(open_id -> 飞书实名)` 反向自愈 `feishu_member_bindings.feishu_name`，
/// 纠正历史占位名（`飞书个人用户`）或曾被 `users.display_name` 伪造覆盖的绑定实名。
pub(crate) fn refresh_bound_feishu_names(
    db: &Connection,
    observed: &HashMap<String, String>,
    ignore_open_id: Option<&str>,
    ignore_bot_names: &[&str],
) -> usize {
    if observed.is_empty() {
        return 0;
    }
    let now = now_ms();
    let mut updated = 0usize;
    for (oid, raw_name) in observed {
        let oid = oid.trim();
        if !oid.starts_with("ou_") || ignore_open_id == Some(oid) {
            continue;
        }
        let Some(real_name) = clean_real_feishu_name(raw_name) else {
            continue;
        };
        if ignore_bot_names
            .iter()
            .any(|bn| !bn.trim().is_empty() && bn.trim().eq_ignore_ascii_case(&real_name))
        {
            continue;
        }
        if let Ok(changed) = db.execute(
            "UPDATE feishu_member_bindings
             SET feishu_name=?1, updated_at=?2
             WHERE open_id=?3 AND COALESCE(feishu_name,'') != ?1",
            params![real_name, now, oid],
        ) {
            updated += changed;
        }
    }
    updated
}

pub async fn get_binding(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let (u, mut binding_raw, pending_pair, caps) = {
        let db = hub.db();
        let u = hub.auth_db(&db, &headers)?;
        let now = now_ms();
        let binding_raw: Option<(HubFeishuMemberBinding, String)> = db
            .query_row(
                "SELECT b.user_id,b.open_id,b.union_id,b.tenant_key,b.feishu_name,b.avatar_url,b.bound_at,b.updated_at,u.display_name
                 FROM feishu_member_bindings b
                 LEFT JOIN users u ON u.id = b.user_id
                 WHERE b.user_id=?1",
                [&u.id],
                |r| {
                    let raw_fname: String = r.get(4)?;
                    let dname: String = r.get::<_, Option<String>>(8)?.unwrap_or_else(|| u.display_name.clone());
                    let feishu_name = clean_real_feishu_name(&raw_fname).unwrap_or_default();
                    Ok((
                        HubFeishuMemberBinding {
                            user_id: r.get(0)?,
                            open_id: r.get(1)?,
                            union_id: r.get(2)?,
                            tenant_key: r.get(3)?,
                            feishu_name,
                            avatar_url: r.get(5)?,
                            bound_at: r.get(6)?,
                            updated_at: r.get(7)?,
                        },
                        dname,
                    ))
                },
            )
            .optional()?;
        let pending_pair: Option<Value> = db
            .query_row(
                "SELECT code, expires_at FROM feishu_member_bind_codes WHERE user_id=?1 AND expires_at>?2",
                params![&u.id, now],
                |r| {
                    let code: String = r.get(0)?;
                    let expires_at: i64 = r.get(1)?;
                    Ok(json!({
                        "code": code,
                        "expires_at": expires_at,
                        "command_hint": format!("绑定 {code}"),
                    }))
                },
            )
            .optional()?;
        let caps = load_stored_config(&db)?.capabilities();
        (u, binding_raw, pending_pair, caps)
    };

    // 已绑定但尚未缓存到真实飞书昵称时，借用已运行的机器人 API 尝试按需补拉一次（带冷却与 2s 超时）
    if let Some((ref mut b, _)) = binding_raw
        && b.feishu_name.is_empty()
        && let Some(api) = hub.bot.current_api()
        && hub.bot.should_try_name_backfill(&b.open_id)
        && let Some(real_name) = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            api.resolve_member_name(None, &b.open_id),
        )
        .await
        .ok()
        .flatten()
        .and_then(|s| clean_real_feishu_name(&s))
    {
        let bot_snap = hub.bot.status();
        let ignore_bot = bot_snap.bot_name.as_deref().unwrap_or("");
        let mut observed = HashMap::new();
        observed.insert(b.open_id.clone(), real_name.clone());
        let updated = {
            let db = hub.db();
            refresh_bound_feishu_names(&db, &observed, bot_snap.bot_open_id.as_deref(), &[ignore_bot])
        };
        if updated > 0 {
            b.feishu_name = real_name;
            b.updated_at = now_ms();
            hub.stream.notify_team("contacts.updated", &u.id);
        }
    }

    let (binding, identity) = match binding_raw {
        Some((b, dname)) => {
            let db = hub.db();
            let check = inspect_feishu_identity(&db, &b.user_id, &dname, &b.open_id, &b.feishu_name);
            let ident = json!({
                "real_feishu_name": check.real_feishu_name,
                "open_id_tail": check.open_id_tail,
                "name_mismatch": check.name_mismatch,
                "collision_with": check.collision_with,
            });
            (Some(b), Some(ident))
        }
        None => (None, None),
    };
    Ok(Json(json!({
        "binding": binding,
        "identity": identity,
        "pending_pair": pending_pair,
        "capabilities": caps,
    })))
}

/// 解绑成员飞书账号并写审计，本人自助解绑与管理员代解绑共用。返回是否确有绑定被删除。
pub(crate) fn unbind_member_in_tx(tx: &Connection, actor: &crate::User, user_id: &str) -> rusqlite::Result<bool> {
    let prev: Option<(String, String)> = tx
        .query_row(
            "SELECT open_id, feishu_name FROM feishu_member_bindings WHERE user_id=?1",
            [user_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    tx.execute("DELETE FROM feishu_member_bindings WHERE user_id=?1", [user_id])?;
    tx.execute("DELETE FROM feishu_member_bind_codes WHERE user_id=?1", [user_id])?;
    let Some((oid, fname)) = prev else {
        return Ok(false);
    };
    crate::audit::log_user(
        tx,
        actor,
        "member.feishu_unbind",
        user_id,
        json!({ "open_id_tail": open_id_tail(&oid), "feishu_name": clean_real_feishu_name(&fname) }),
    )?;
    Ok(true)
}

pub async fn delete_binding(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let uid = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let u = hub.auth_db(&tx, &headers)?;
        unbind_member_in_tx(&tx, &u, &u.id)?;
        tx.commit()?;
        u.id
    };
    hub.stream.notify_team("contacts.updated", &uid);
    Ok(Json(json!({ "ok": true })))
}

fn generate_six_digit_code() -> Result<String, ApiError> {
    let mut raw = [0u8; 4];
    getrandom::fill(&mut raw).map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "生成绑定口令失败".into()))?;
    let n = u32::from_be_bytes(raw) % 1_000_000;
    Ok(format!("{n:06}"))
}

/// 成员自助生成 6 位团队机器人绑定口令（在飞书单聊发送「绑定 <6位口令>」即可零配置绑定本人 open_id）。
pub async fn pair_start(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let now = now_ms();
    let expires_at = now + BIND_CODE_TTL_MS;
    let (code, stored) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let u = hub.auth_db(&tx, &headers)?;
        let stored = load_stored_config(&tx)?;
        if !stored.capabilities().oauth_configured {
            return Err(bad("管理员尚未配置团队飞书应用，暂无法绑定身份"));
        }
        tx.execute("DELETE FROM feishu_member_bind_codes WHERE expires_at<=?1", [now])?;
        let mut chosen = None;
        for _ in 0..16 {
            let candidate = generate_six_digit_code()?;
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM feishu_member_bind_codes WHERE code=?1 AND user_id!=?2)",
                params![&candidate, &u.id],
                |r| r.get(0),
            )?;
            if !exists {
                chosen = Some(candidate);
                break;
            }
        }
        let code = chosen.ok_or_else(|| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "生成唯一绑定口令失败，请重试".into()))?;
        tx.execute(
            "INSERT INTO feishu_member_bind_codes(user_id,code,expires_at,created_at) VALUES (?1,?2,?3,?4)
             ON CONFLICT(user_id) DO UPDATE SET code=excluded.code, expires_at=excluded.expires_at, created_at=excluded.created_at",
            params![u.id, code, expires_at, now],
        )?;
        tx.commit()?;
        (code, stored)
    };
    let st = hub.bot.status();
    Ok(Json(json!({
        "code": code,
        "expires_at": expires_at,
        "command_hint": format!("绑定 {code}"),
        "bot_name": st.bot_name,
        "bot_connected": st.state == devpulse_feishu::BotConnectionState::Connected,
        "ws_enabled": stored.ws_enabled,
        "brand": stored.brand,
    })))
}

#[derive(Deserialize)]
pub struct StartOAuthReq {
    pub redirect_uri: String,
}

pub async fn oauth_start(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<StartOAuthReq>) -> ApiResult {
    let redir = req.redirect_uri.trim();
    if !(redir.starts_with("http://") || redir.starts_with("https://")) {
        return Err(bad("redirect_uri 需以 http:// 或 https:// 开头"));
    }
    let state = format!("{}{}", uuid::Uuid::new_v4().simple(), &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let now = now_ms();
    let expires_at = now + OAUTH_STATE_TTL_MS;
    let stored = {
        let db = hub.db();
        let u = hub.auth_db(&db, &headers)?;
        db.execute("DELETE FROM feishu_oauth_states WHERE expires_at<=?1", [now])?;
        db.execute(
            "INSERT INTO feishu_oauth_states(state,user_id,redirect_uri,expires_at,created_at) VALUES (?1,?2,?3,?4,?5)",
            params![state, u.id, redir, expires_at, now],
        )?;
        load_stored_config(&db)?
    };
    let brand = devpulse_feishu::Brand::parse(&stored.brand);
    let accounts_base = brand.bases().1;
    let authorize_url = (!stored.app_id.is_empty()).then(|| {
        format!(
            "{accounts_base}/open-apis/authen/v1/authorize?client_id={}&redirect_uri={}&response_type=code&state={}",
            url_encode(&stored.app_id),
            url_encode(redir),
            url_encode(&state),
        )
    });
    Ok(Json(json!({
        "state": state,
        "expires_at": expires_at,
        "redirect_uri": redir,
        "brand": brand.as_str(),
        "authorize_url": authorize_url,
        "reserved": authorize_url.is_none(),
        "capabilities": stored.capabilities(),
    })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompleteOAuthReq {
    pub state: String,
    pub code: String,
}

#[derive(Deserialize)]
pub(super) struct Identity {
    #[serde(default)]
    pub open_id: String,
    #[serde(default)]
    pub union_id: Option<String>,
    #[serde(default)]
    pub tenant_key: Option<String>,
    #[serde(default, rename = "name")]
    pub feishu_name: String,
    #[serde(default)]
    pub en_name: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
}

/// 团队成员 OAuth 身份绑定提交（校验单次 state 并建立 user_id <-> open_id 唯一映射）。
pub async fn oauth_callback(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<CompleteOAuthReq>) -> ApiResult {
    complete_with_brand(hub, headers, req, exchange_for_brand).await
}

async fn exchange_for_brand(
    brand: devpulse_feishu::Brand,
    app: String,
    secret: String,
    redirect: String,
    code: String,
) -> Result<Identity, ApiError> {
    let api_base = feishu_open_base_override().unwrap_or_else(|| brand.bases().0.to_string());
    exchange_at(&format!("{api_base}/open-apis/authen"), app, secret, redirect, code).await
}

async fn exchange_at(base: &str, app: String, secret: String, redirect: String, code: String) -> Result<Identity, ApiError> {
    let failed = || ApiError(StatusCode::BAD_GATEWAY, "飞书授权失败，请重新授权".into());
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| failed())?;
    let token: Value = client
        .post(format!("{base}/v2/oauth/token"))
        .json(&json!({"client_id":app,"client_secret":secret,"redirect_uri":redirect,
                      "grant_type":"authorization_code","code":code}))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| failed())?
        .json()
        .await
        .map_err(|_| failed())?;
    if token.get("code").is_some_and(|v| v != 0) {
        return Err(failed());
    }
    let bearer = token
        .get("access_token")
        .or_else(|| token.pointer("/data/access_token"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(failed)?;
    let mut info: Value = client
        .get(format!("{base}/v1/user_info"))
        .bearer_auth(bearer)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| failed())?
        .json()
        .await
        .map_err(|_| failed())?;
    if info["code"] != 0 {
        return Err(failed());
    }
    serde_json::from_value(info["data"].take()).map_err(|_| failed())
}

pub(crate) fn upsert_member_binding_in_tx(
    tx: &rusqlite::Transaction<'_>,
    user_id: &str,
    open_id: &str,
    union_id: Option<&str>,
    tenant_key: Option<&str>,
    feishu_name: &str,
    avatar_url: Option<&str>,
) -> Result<HubFeishuMemberBinding, ApiError> {
    let open_id = open_id.trim();
    if open_id.len() < 4 || !open_id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) {
        return Err(bad("非法的飞书 open_id"));
    }
    // 仅存储飞书侧真实返回的昵称；未获取到实名或为占位名时，若重绑的是同一个 open_id 则保留已有真实昵称，
    // 绝不将已有实名覆写为空，也绝不用 Hub display_name 伪造覆盖。
    let existing_same: Option<(Option<String>, Option<String>, String, Option<String>)> = tx
        .query_row(
            "SELECT union_id, tenant_key, feishu_name, avatar_url
             FROM feishu_member_bindings
             WHERE user_id=?1 AND open_id=?2",
            params![user_id, open_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let effective_name = clean_real_feishu_name(feishu_name)
        .or_else(|| {
            existing_same
                .as_ref()
                .and_then(|(_, _, prev_name, _)| clean_real_feishu_name(prev_name))
        })
        .unwrap_or_default();
    let effective_union_id = union_id
        .map(str::to_string)
        .or_else(|| existing_same.as_ref().and_then(|(u, _, _, _)| u.clone()));
    let effective_tenant_key = tenant_key
        .map(str::to_string)
        .or_else(|| existing_same.as_ref().and_then(|(_, t, _, _)| t.clone()));
    let effective_avatar_url = avatar_url
        .map(str::to_string)
        .or_else(|| existing_same.as_ref().and_then(|(_, _, _, a)| a.clone()));
    let name = effective_name.as_str();
    let taken_by: Option<String> = tx
        .query_row("SELECT user_id FROM feishu_member_bindings WHERE open_id=?1", [open_id], |r| r.get(0))
        .optional()?;
    if let Some(other) = taken_by
        && other != user_id
    {
        return Err(ApiError(StatusCode::CONFLICT, "该飞书身份已绑定其他团队成员".into()));
    }
    let now = now_ms();
    tx.execute(
        "INSERT INTO feishu_member_bindings(user_id,open_id,union_id,tenant_key,feishu_name,avatar_url,bound_at,updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?7)
         ON CONFLICT(user_id) DO UPDATE SET open_id=excluded.open_id,union_id=excluded.union_id,
           tenant_key=excluded.tenant_key,feishu_name=excluded.feishu_name,avatar_url=excluded.avatar_url,updated_at=excluded.updated_at",
        params![
            user_id,
            open_id,
            effective_union_id.as_deref(),
            effective_tenant_key.as_deref(),
            name,
            effective_avatar_url.as_deref(),
            now
        ],
    )?;
    Ok(HubFeishuMemberBinding {
        user_id: user_id.to_string(),
        open_id: open_id.to_string(),
        union_id: effective_union_id,
        tenant_key: effective_tenant_key,
        feishu_name: name.to_string(),
        avatar_url: effective_avatar_url,
        bound_at: now,
        updated_at: now,
    })
}

#[cfg(test)]
pub(super) async fn complete<F: std::future::Future<Output = Result<Identity, ApiError>>>(
    hub: Hub,
    headers: HeaderMap,
    input: CompleteOAuthReq,
    fetch: impl FnOnce(String, String, String, String) -> F,
) -> ApiResult {
    complete_with_brand(hub, headers, input, move |_brand, app, secret, redirect, code| {
        fetch(app, secret, redirect, code)
    })
    .await
}

async fn complete_with_brand<F: std::future::Future<Output = Result<Identity, ApiError>>>(
    hub: Hub,
    headers: HeaderMap,
    input: CompleteOAuthReq,
    fetch: impl FnOnce(devpulse_feishu::Brand, String, String, String, String) -> F,
) -> ApiResult {
    if input.code.trim().is_empty() {
        return Err(bad("缺少飞书授权码"));
    }
    let (cfg, secret, redirect, owner) = {
        let db = hub.db();
        let user = hub.auth_db(&db, &headers)?;
        let cfg = load_stored_config(&db)?;
        let secret = hub
            .cipher
            .decrypt(AAD_APP_SECRET, cfg.app_secret_enc.as_deref().ok_or_else(|| bad("未配置飞书应用"))?)
            .map_err(|_| bad("飞书应用配置不可用"))?;
        let redirect: String = db
            .query_row(
                "DELETE FROM feishu_oauth_states WHERE state=?1 AND user_id=?2 AND expires_at>?3 RETURNING redirect_uri",
                params![input.state.trim(), user.id, now_ms()],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| bad("OAuth state 无效或已过期"))?;
        (cfg, secret, redirect, user.id)
    };
    let brand = devpulse_feishu::Brand::parse(&cfg.brand);
    let req = fetch(brand, cfg.app_id.clone(), secret, redirect, input.code).await?;
    let mut resolved_oauth_name = clean_real_feishu_name(&req.feishu_name)
        .or_else(|| req.en_name.as_deref().and_then(clean_real_feishu_name));
    if resolved_oauth_name.is_none()
        && !req.open_id.trim().is_empty()
        && let Some(api) = hub.bot.current_api()
    {
        resolved_oauth_name = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            api.resolve_member_name(None, req.open_id.trim()),
        )
        .await
        .ok()
        .flatten()
        .and_then(|s| clean_real_feishu_name(&s));
    }
    let (binding, identity, requeued) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let u = hub.auth_db(&tx, &headers)?;
        let current = load_stored_config(&tx)?;
        if u.id != owner || cfg.app_id != current.app_id || cfg.app_secret_enc != current.app_secret_enc {
            return Err(bad("授权期间配置已改变，请重试"));
        }
        let real_name = resolved_oauth_name.unwrap_or_default();
        let binding = upsert_member_binding_in_tx(
            &tx,
            &u.id,
            &req.open_id,
            req.union_id.as_deref(),
            req.tenant_key.as_deref(),
            &real_name,
            req.avatar_url.as_deref(),
        )?;
        let check = inspect_feishu_identity(&tx, &u.id, &u.display_name, &binding.open_id, &binding.feishu_name);
        let identity = json!({
            "real_feishu_name": check.real_feishu_name,
            "open_id_tail": check.open_id_tail,
            "name_mismatch": check.name_mismatch,
            "collision_with": check.collision_with,
        });
        tx.execute("DELETE FROM feishu_member_bind_codes WHERE user_id=?1", [&u.id])?;
        let requeued = crate::feishu_sync::requeue_unbound_assignee_claims_in_tx(
            &tx,
            &u.id,
            &binding.open_id,
            &u.display_name,
        )
        .unwrap_or(0);
        tx.commit()?;
        (binding, identity, requeued)
    };
    if requeued > 0 {
        hub.notify_writeback();
    }
    hub.stream.notify_team("contacts.updated", &binding.user_id);
    Ok(Json(json!({ "ok": true, "binding": binding, "identity": identity })))
}

/// 飞书开放平台事件订阅 2.0 中心回调接口。
///
/// - 实时读取 Hub 数据库中管理员配置的 Verification Token 与 Encrypt Key（解密失败时 fail-closed）；
/// - 支持 `url_verification` 挑战应答；
/// - 若配置了 Encrypt Key，强制校验 `X-Lark-Signature`；
/// - 按 `header.event_id` 幂等去重；
/// - 将事件中提及/涉及的 `open_id` 路由给已绑定的 Hub 成员事件流 (`/api/events`)。
pub async fn events_callback(State(hub): State<Hub>, headers: HeaderMap, body: Bytes) -> ApiResult {
    let secrets = {
        let db = hub.db();
        load_callback_secrets(&db, &hub.cipher)?
    };

    if secrets.encrypt_key.is_none() && secrets.verification_token.is_none() {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "未配置飞书回调凭据".into()));
    }
    // 1. 签名校验（配置了 encrypt_key 时强制开启）
    if let Some(ref key) = secrets.encrypt_key {
        let ts = headers
            .get("x-lark-request-timestamp")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let nonce = headers
            .get("x-lark-request-nonce")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let sig = headers
            .get("x-lark-signature")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if ts.is_empty() || nonce.is_empty() || sig.is_empty() || !verify_lark_signature(ts, nonce, key, &body, sig) {
            return Err(ApiError(StatusCode::UNAUTHORIZED, "飞书回调签名校验失败".into()));
        }
    }

    let payload: Value = serde_json::from_slice(&body).map_err(|_| bad("回调 JSON 解析失败"))?;

    let payload = if let Some(key) = &secrets.encrypt_key {
        use aes::cipher::{BlockDecryptMut, KeyIvInit, block_padding::Pkcs7};
        let invalid = || bad("飞书回调密文无效");
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(payload["encrypt"].as_str().ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
        let (iv, ciphertext) = bytes.split_at_checked(16).ok_or_else(invalid)?;
        let plain = cbc::Decryptor::<aes::Aes256>::new(&Sha256::digest(key), iv.into())
            .decrypt_padded_vec_mut::<Pkcs7>(ciphertext)
            .map_err(|_| invalid())?;
        serde_json::from_slice(&plain).map_err(|_| invalid())?
    } else {
        payload
    };

    // 2. URL 校验挑战
    if payload.get("type").and_then(Value::as_str) == Some("url_verification") {
        if let Some(ref expected) = secrets.verification_token {
            let got = payload.get("token").and_then(Value::as_str).unwrap_or("");
            if !ct_eq(got.as_bytes(), expected.as_bytes()) {
                return Err(ApiError(StatusCode::UNAUTHORIZED, "verification token 不匹配".into()));
            }
        }
        let challenge = payload
            .get("challenge")
            .and_then(Value::as_str)
            .ok_or_else(|| bad("缺少 challenge 字段"))?;
        return Ok(Json(json!({ "challenge": challenge })));
    }

    // 3. v2 事件信封校验与幂等处理
    let header = payload.get("header").ok_or_else(|| bad("缺少飞书事件 header"))?;
    if let Some(ref expected) = secrets.verification_token {
        let got = header.get("token").and_then(Value::as_str).unwrap_or("");
        if !ct_eq(got.as_bytes(), expected.as_bytes()) {
            return Err(ApiError(StatusCode::UNAUTHORIZED, "事件 verification token 不匹配".into()));
        }
    }
    let event_id = header
        .get("event_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad("缺少 event_id"))?;
    let event_type = header
        .get("event_type")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    if event_type == "card.action.trigger" {
        let Some(api) = hub.feishu_api() else {
            let msg = "团队中心尚未配置飞书应用，无法处理卡片回调".to_string();
            eprintln!("[devpulse-hub] {msg}");
            return Ok(Json(devpulse_feishu::card::card_callback_response("error", &msg, None)));
        };
        let raw_bytes = serde_json::to_vec(&payload).unwrap_or_default();
        return match devpulse_feishu::ws::parse_ws_payload_checked(&api, &raw_bytes).await {
            Ok(Some(devpulse_feishu::ws::InboundEvent::CardAction(action))) => {
                let ans = crate::feishu_bot::handle_hub_card_action(&hub, &api, action)
                    .await
                    .unwrap_or_else(|| {
                        let msg = "卡片回调未返回处理结果，请刷新状态后重试".to_string();
                        eprintln!("[devpulse-hub] {msg}");
                        api.record_callback_error(msg.clone());
                        devpulse_feishu::card::card_callback_response("error", &msg, None)
                    });
                Ok(Json(ans))
            }
            Ok(_) => {
                let msg = "未识别的飞书卡片回调内容".to_string();
                eprintln!("[devpulse-hub] {msg}");
                api.record_callback_error(msg.clone());
                Ok(Json(devpulse_feishu::card::card_callback_response("error", &msg, None)))
            }
            Err(err) => {
                let msg = format!("卡片回调解析失败：{err}");
                eprintln!("[devpulse-hub] {msg}");
                api.record_callback_error(msg.clone());
                Ok(Json(devpulse_feishu::card::card_callback_response("error", &msg, None)))
            }
        };
    }
    let event = payload.get("event").unwrap_or(&Value::Null);
    let doc_token = event
        .get("file_token")
        .or_else(|| event.get("document_id"))
        .or_else(|| event.get("app_token"))
        .and_then(Value::as_str);

    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO feishu_webhook_events(event_id,event_type,doc_token,received_at) VALUES (?1,?2,?3,?4)",
        params![event_id, event_type, doc_token, now_ms()],
    )?;
    if inserted == 0 {
        tx.commit()?;
        return Ok(Json(json!({ "ok": true, "duplicate": true, "routed": 0 })));
    }

    // 收集事件中目标成员 open_id（兼容 mentioned_open_ids、operator_id.open_id、user_id_list）
    let mut target_open_ids: Vec<String> = Vec::new();
    for key in ["mentioned_open_ids", "target_open_ids"] {
        if let Some(arr) = event.get(key).and_then(Value::as_array) {
            for v in arr {
                if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                    target_open_ids.push(s.to_string());
                }
            }
        }
    }
    if let Some(arr) = event.get("user_id_list").and_then(Value::as_array) {
        for v in arr {
            if let Some(s) = v.get("open_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                target_open_ids.push(s.to_string());
            }
        }
    }
    if target_open_ids.is_empty()
        && let Some(oid) = event.pointer("/operator_id/open_id").and_then(Value::as_str)
    {
        target_open_ids.push(oid.to_string());
    }
    target_open_ids.sort();
    target_open_ids.dedup();

    let title = event
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|t| format!("飞书文档动态：{t}"))
        .unwrap_or_else(|| format!("飞书文档事件：{event_type}"));
    let summary = event
        .get("summary")
        .or_else(|| event.get("content"))
        .and_then(Value::as_str)
        .unwrap_or(doc_token.unwrap_or("文档有新变更，请在 DevPulse 同步查看"));

    let mut routed = 0usize;
    let mut pushed = Vec::new();
    for oid in &target_open_ids {
        let user_id: Option<String> = tx
            .query_row(
                "SELECT b.user_id FROM feishu_member_bindings b
                 WHERE b.open_id=?1 AND b.user_id NOT IN (SELECT user_id FROM disabled_users)",
                [oid],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(uid) = user_id {
            if let Some(seq) = push_event(&tx, &uid, "feishu-webhook", "feishu_doc_event", doc_token.unwrap_or(event_id), &title, summary)? {
                pushed.push((uid, seq));
            }
            routed += 1;
        }
    }
    tx.commit()?;
    for (uid, seq) in pushed {
        hub.stream.notify_user_event(&uid, seq);
    }
    if let Some(tok) = doc_token.filter(|s| !s.is_empty()) {
        crate::feishu_sync::trigger_sync_for_doc_token(hub.clone(), tok.to_string());
    }
    Ok(Json(json!({ "ok": true, "duplicate": false, "routed": routed })))
}

pub fn verify_lark_signature(timestamp: &str, nonce: &str, encrypt_key: &str, body: &[u8], signature: &str) -> bool {
    let mut h = Sha256::new();
    h.update(timestamp.as_bytes());
    h.update(nonce.as_bytes());
    h.update(encrypt_key.as_bytes());
    h.update(body);
    let expected: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    ct_eq(expected.as_bytes(), signature.trim().to_ascii_lowercase().as_bytes())
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    bool::from(a.ct_eq(b))
}

fn derive_subkeys(master: &[u8; 32], field: &str) -> ([u8; 32], [u8; 32]) {
    let enc = Sha256::new()
        .chain_update(b"devpulse-hub-secret-enc-v1:")
        .chain_update(field.as_bytes())
        .chain_update(b":")
        .chain_update(master)
        .finalize();
    let mac = Sha256::new()
        .chain_update(b"devpulse-hub-secret-mac-v1:")
        .chain_update(field.as_bytes())
        .chain_update(b":")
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

fn compute_mac(mac_key: &[u8; 32], version: u8, field: &str, nonce: &[u8], ct: &[u8]) -> [u8; 32] {
    let fb = field.as_bytes();
    let mut msg = Vec::with_capacity(1 + 4 + fb.len() + nonce.len() + ct.len());
    msg.push(version);
    msg.extend_from_slice(&(fb.len() as u32).to_be_bytes());
    msg.extend_from_slice(fb);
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
            .map_err(|e| format!("写入 Hub 密钥文件失败：{e}"))?;
        f.write_all(bytes).map_err(|e| format!("写入 Hub 密钥文件失败：{e}"))?;
        f.sync_all().map_err(|e| format!("落盘 Hub 密钥文件失败：{e}"))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&tmp, bytes).map_err(|e| format!("写入 Hub 密钥文件失败：{e}"))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("替换 Hub 密钥文件失败：{e}"))
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[tokio::test]
async fn oauth_exchanges_code_before_reading_identity() {
    use axum::{
        Router,
        routing::{get, post},
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route(
            "/v2/oauth/token",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(
                    body,
                    json!({"client_id":"app","client_secret":"secret","redirect_uri":"https://example.org/cb",
                "grant_type":"authorization_code","code":"once"})
                );
                Json(json!({"code":0,"access_token":"issued"}))
            }),
        )
        .route(
            "/v1/user_info",
            get(|headers: HeaderMap| async move {
                assert_eq!(headers["authorization"], "Bearer issued");
                Json(json!({"code":0,"data":{"open_id":"ou_verified","name":"成员"}}))
            }),
        );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let identity =
        exchange_at(&format!("http://{addr}"), "app".into(), "secret".into(), "https://example.org/cb".into(), "once".into())
            .await
            .unwrap();
    assert_eq!(identity.open_id, "ou_verified");
    server.abort();
    let _ = server.await;
}

#[test]
fn parses_feishu_open_base_override_safely() {
    assert_eq!(parse_feishu_open_base(None), None);
    assert_eq!(parse_feishu_open_base(Some("")), None);
    assert_eq!(parse_feishu_open_base(Some("ftp://invalid")), None);
    assert_eq!(
        parse_feishu_open_base(Some(" http://127.0.0.1:18080/ ")),
        Some("http://127.0.0.1:18080".into())
    );
    assert_eq!(
        parse_feishu_open_base(Some("https://mock.local/base/")),
        Some("https://mock.local/base".into())
    );
}
