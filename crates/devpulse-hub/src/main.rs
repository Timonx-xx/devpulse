//! DevPulse Hub：自托管团队中心（单二进制 + SQLite）。
//!
//! 职责：账号（首个管理员初始化 / 邀请码注册 / 登录令牌）、通讯录与在线状态、邀请、
//! `#H-xx` 协作胶囊（接力、状态流转、回复）、成员任务状态摘要同步、事件游标（客户端轮询提醒）。
//! 不存代码、不存会话内容、不代理任何模型订阅。
//!
//! 运行：`devpulse-hub --listen 0.0.0.0:7878 --data ./hub-data`

mod adapters;
mod attachment_store;
#[path = "kernel/audit.rs"]
mod audit;
mod backup;
#[path = "domains/collab.rs"]
mod collab;
#[path = "adapters/feishu.rs"]
mod feishu;
#[path = "adapters/feishu_bot.rs"]
mod feishu_bot;
#[path = "adapters/feishu_sync.rs"]
mod feishu_sync;
#[path = "domains/handover.rs"]
mod handover;
#[path = "domains/kb.rs"]
mod kb;
mod migration;
#[path = "identity/owner.rs"]
mod owner;
#[path = "kernel/upgrade.rs"]
mod upgrade;
mod patch_store;
#[path = "adapters/plugins.rs"]
mod plugins;
#[path = "domains/projects.rs"]
mod projects;
mod recovery;
mod replica;
#[path = "domains/requirements.rs"]
mod requirements;
#[path = "domains/store.rs"]
mod store;
mod mcp;
mod relay;
#[path = "kernel/stream.rs"]
mod stream;
#[path = "mesh/private_bots.rs"]
mod private_bots;
mod kernel;
mod mesh;
#[cfg(test)]
mod remote_tests;
#[cfg(test)]
mod gameday_tests;

/// 单测假飞书的单条记录 GET：把已写入的字段按顺序叠加后返回，供回写后的回读核对使用。
#[cfg(test)]
pub(crate) fn replay_written_record(writes: &std::sync::Mutex<Vec<Value>>, rid: &str) -> Json<Value> {
    let mut fields = serde_json::Map::new();
    for w in writes.lock().unwrap().iter().filter(|w| w["record_id"] == rid) {
        fields.extend(w["body"]["fields"].as_object().cloned().unwrap_or_default());
    }
    Json(json!({"code": 0, "data": {"record": {"record_id": rid, "fields": fields}}}))
}

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};

use password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng};
use argon2::Argon2;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use devpulse_core::capsule_category;
use devpulse_core::ids::{new_id, now_ms};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS capsule_receipts (
  actor TEXT NOT NULL, request_id TEXT NOT NULL, digest TEXT NOT NULL,
  capsule_id TEXT NOT NULL, PRIMARY KEY(actor,request_id)
);
CREATE TABLE IF NOT EXISTS team_closure(id INTEGER PRIMARY KEY CHECK(id=1), closed_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS users (
  id TEXT PRIMARY KEY, username TEXT NOT NULL UNIQUE COLLATE NOCASE, display_name TEXT NOT NULL,
  password_hash TEXT NOT NULL, role TEXT NOT NULL CHECK (role IN ('admin','member')),
  created_at INTEGER NOT NULL, last_seen INTEGER
);
CREATE TABLE IF NOT EXISTS tokens (
  token_hash TEXT PRIMARY KEY, user_id TEXT NOT NULL REFERENCES users(id), device TEXT,
  created_at INTEGER NOT NULL, last_seen INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS invites (
  code TEXT PRIMARY KEY, created_by TEXT NOT NULL, role TEXT NOT NULL, max_uses INTEGER NOT NULL,
  used INTEGER NOT NULL DEFAULT 0, expires_at INTEGER NOT NULL, created_at INTEGER NOT NULL,
  revoked_at INTEGER
);
CREATE TABLE IF NOT EXISTS capsules (
  id TEXT PRIMARY KEY, no INTEGER NOT NULL UNIQUE, from_user TEXT NOT NULL, to_user TEXT,
  title TEXT NOT NULL, body TEXT NOT NULL, project_remote TEXT, task_title TEXT, context_json TEXT,
  status TEXT NOT NULL DEFAULT 'open', source_kind TEXT NOT NULL DEFAULT 'manual',
  source_ref TEXT, source_url TEXT, source_meta_json TEXT, claimed_at INTEGER,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS capsule_events (
  id TEXT PRIMARY KEY, capsule_id TEXT NOT NULL REFERENCES capsules(id), user_id TEXT NOT NULL,
  kind TEXT NOT NULL, body TEXT NOT NULL, created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS team_tasks (
  user_id TEXT NOT NULL, id TEXT NOT NULL, device TEXT, title TEXT NOT NULL, status TEXT NOT NULL,
  archived INTEGER NOT NULL DEFAULT 0, project_name TEXT, project_remote TEXT,
  last_activity_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY (user_id, id)
);
-- 事件日志：seq 为客户端轮询游标；只投递给相关用户
CREATE TABLE IF NOT EXISTS events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT, user_id TEXT NOT NULL, actor_id TEXT NOT NULL,
  kind TEXT NOT NULL, ref_id TEXT, title TEXT NOT NULL, body TEXT NOT NULL, created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_events_user ON events(user_id, seq);
"#;

// 旧库保留原表，令牌按签发时间统一计算绝对有效期。
const ACCESS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS disabled_users(user_id TEXT PRIMARY KEY REFERENCES users(id));
CREATE TABLE IF NOT EXISTS login_failures(
  username TEXT PRIMARY KEY COLLATE NOCASE, attempts INTEGER NOT NULL, until_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_token_created ON tokens(created_at);
CREATE INDEX IF NOT EXISTS idx_login_until ON login_failures(until_ms);
";
const TOKEN_TTL: i64 = 30 * 86_400_000;
const LOGIN_WINDOW: i64 = 60_000;
const ONLINE_WINDOW_MS: i64 = 90_000;

const READ_POOL_SIZE: usize = 4;

#[derive(Clone)]
struct ReadPool {
    path: PathBuf,
    conns: Arc<Vec<Mutex<Connection>>>,
    next: Arc<AtomicUsize>,
}

impl ReadPool {
    fn open_one(path: &std::path::Path) -> Result<Connection, String> {
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = devpulse_core::store::open_sqlite_with_flags(path, flags)
            .map_err(|e| format!("打开只读数据库连接失败：{e}"))?;
        conn.pragma_update(None, "query_only", "ON")
            .map_err(|e| format!("设置只读连接 query_only 失败：{e}"))?;
        conn.pragma_update(None, "busy_timeout", 5000)
            .map_err(|e| format!("设置只读连接 busy_timeout 失败：{e}"))?;
        Ok(conn)
    }

    fn open(path: &std::path::Path) -> Result<Option<Self>, String> {
        let raw = path.to_string_lossy();
        if raw == ":memory:" || raw.is_empty() {
            return Ok(None);
        }
        let mut conns = Vec::with_capacity(READ_POOL_SIZE);
        for _ in 0..READ_POOL_SIZE {
            conns.push(Mutex::new(Self::open_one(path)?));
        }
        Ok(Some(Self {
            path: path.to_path_buf(),
            conns: Arc::new(conns),
            next: Arc::new(AtomicUsize::new(0)),
        }))
    }

    /// 主库整库 restore 后重建只读连接池，避免旧 SQLite 页/Schema 缓存残留。
    fn reopen(&self) -> Result<(), String> {
        for slot in self.conns.iter() {
            let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Self::open_one(&self.path)?;
        }
        Ok(())
    }

    fn acquire(&self) -> std::sync::MutexGuard<'_, Connection> {
        let idx = self.next.fetch_add(1, AtomicOrdering::Relaxed) % self.conns.len();
        self.conns[idx].lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[derive(Clone)]
struct Hub {
    db: Arc<Mutex<Connection>>,
    read_pool: Option<ReadPool>,
    objects_dir: Option<PathBuf>,
    cipher: feishu::HubSecretCipher,
    bot: feishu_bot::HubFeishuBot,
    stream: stream::StreamBus,
    writeback_notify: Arc<tokio::sync::Notify>,
    /// 协作单通知已推送到的事件序号。
    collab_cursor: Arc<AtomicI64>,
    next_prune: Arc<std::sync::atomic::AtomicI64>,
    /// 私人 Bot v2 最近真实认证活跃时间（内存态，零 Schema 变更）。
    seen: Arc<kernel::LastSeenAggregator>,
    bot_last_seen: Arc<Mutex<std::collections::HashMap<String, i64>>>,
    /// 私人 Bot v2 30 分钟一次性唤醒票据（内存态，key 为 ticket SHA-256，零 Schema 变更）。
    bot_wake_tickets: Arc<Mutex<std::collections::HashMap<String, private_bots::HubWakeTicket>>>,
    /// 远程 MCP 的一次性连接码与授权码（内存态）。
    mcp: Arc<Mutex<mcp::State_>>,
    /// 设备互管与手机签批的密文中转（内存态）。
    relay: Arc<relay::Relay>,
}

#[derive(Debug)]
struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error": self.1}))).into_response()
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("数据库错误：{e}"))
    }
}

fn bad(msg: &str) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}

/// 兼容 query string 中的 `1/0/true/false/yes/no/on/off`（`serde_urlencoded` 默认仅接受 `true/false`）。
pub(crate) fn de_opt_bool<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct OptBoolVisitor;

    impl<'de> serde::de::Visitor<'de> for OptBoolVisitor {
        type Value = Option<bool>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a boolean or boolean-like string (true/false/1/0/yes/no/on/off)")
        }

        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D2>(self, d: D2) -> Result<Self::Value, D2::Error>
        where
            D2: serde::Deserializer<'de>,
        {
            d.deserialize_any(self)
        }

        fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
            Ok(Some(v))
        }

        fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
            match v {
                0 => Ok(Some(false)),
                1 => Ok(Some(true)),
                _ => Err(E::custom(format!("invalid boolean integer: {v}"))),
            }
        }

        fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
            match v {
                0 => Ok(Some(false)),
                1 => Ok(Some(true)),
                _ => Err(E::custom(format!("invalid boolean integer: {v}"))),
            }
        }

        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
            match v.trim().to_ascii_lowercase().as_str() {
                "" => Ok(None),
                "1" | "true" | "yes" | "on" => Ok(Some(true)),
                "0" | "false" | "no" | "off" => Ok(Some(false)),
                other => Err(E::custom(format!("invalid boolean value: {other}"))),
            }
        }
    }

    deserializer.deserialize_option(OptBoolVisitor)
}

type ApiResult = Result<Json<Value>, ApiError>;

#[derive(Clone)]
struct User {
    id: String,
    username: String,
    display_name: String,
    role: String,
}

impl User {
    fn json(&self) -> Value {
        json!({"id": self.id, "username": self.username, "display_name": self.display_name, "role": self.role})
    }
}

fn bearer(headers: &HeaderMap) -> Result<&str, ApiError> {
    headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "未登录".into()))
}

fn sha(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn random_token() -> String {
    format!("dph_{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

fn prune_events(db: &Connection, now: i64) -> rusqlite::Result<()> {
    let cutoff = now - 30 * 86_400_000;
    db.execute("DELETE FROM events WHERE created_at < ?1", [cutoff])?;
    db.execute("DELETE FROM feishu_webhook_events WHERE received_at < ?1", [cutoff])?;
    let _ = kb::prune_kb_and_blobs(db, now);
    let _ = patch_store::prune_expired_patches(db, now);
    let _ = attachment_store::prune_expired_and_orphans(db, attachment_store::objects_dir_for_conn(db).as_deref(), now);
    Ok(())
}

pub(crate) fn run_all_migrations(
    conn: &mut Connection,
    path: &std::path::Path,
    cipher: &feishu::HubSecretCipher,
) -> Result<(), String> {
    conn.execute_batch(SCHEMA).map_err(|e| format!("初始化基础表失败：{e}"))?;
    conn.execute_batch(mesh::SCHEMA).map_err(|e|e.to_string())?;
    conn.execute_batch(kernel::SCHEMA).map_err(|e|e.to_string())?;
    conn.execute_batch(private_bots::SCHEMA).map_err(|e| e.to_string())?;
    conn.execute_batch(private_bots::SCHEMA_V2).map_err(|e| e.to_string())?;
    conn.execute_batch(mcp::SCHEMA).map_err(|e| e.to_string())?;
    conn.execute_batch(ACCESS_SCHEMA).map_err(|e| format!("初始化权限表失败：{e}"))?;
    conn.execute_batch(feishu::FEISHU_SCHEMA).map_err(|e| format!("初始化飞书表失败：{e}"))?;
    feishu::ensure_feishu_bot_columns(conn).map_err(|e| format!("升级飞书配置表失败：{e}"))?;
    ensure_capsule_context_column(conn).map_err(|e| format!("升级胶囊表失败：{e}"))?;
    ensure_capsule_expires_column(conn).map_err(|e| format!("升级胶囊有效期列失败：{e}"))?;
    ensure_events_slim_columns(conn).map_err(|e| format!("升级事件表失败：{e}"))?;
    ensure_invite_revoked_column(conn).map_err(|e| format!("升级邀请码表失败：{e}"))?;
    projects::ensure_project_migrations(conn).map_err(|e| format!("升级团队项目表失败：{e}"))?;
    patch_store::ensure_patch_migrations(conn).map_err(|e| format!("升级未推送 Patch 附件表失败：{e}"))?;
    attachment_store::ensure_attachment_migrations(conn).map_err(|e| format!("升级胶囊加密附件与治理策略表失败：{e}"))?;
    feishu_sync::ensure_m3_migrations(conn).map_err(|e| format!("升级飞书源头同步表失败：{e}"))?;
    collab::ensure_migrations(conn).map_err(|e| format!("升级多人协作单字段失败：{e}"))?;
    // 须在 M3 之后：M3 可能重建 capsules 表
    ensure_capsule_category_column(conn).map_err(|e| format!("升级胶囊类别列失败：{e}"))?;
    adapters::upgrade(conn).map_err(|e|e.to_string())?;
    feishu::ensure_feishu_intake_routing_migrations(conn).map_err(|e| format!("升级飞书群聊分流与卡片状态表失败：{e}"))?;
    adapters::init(conn).map_err(|e|e.to_string())?;
    requirements::ensure_requirement_migrations(conn).map_err(|e| format!("升级需求拆解分发表失败：{e}"))?;
    kb::ensure_kb_migrations(conn, path).map_err(|e| format!("升级共享知识库表失败：{e}"))?;
    replica::ensure_replica_migrations(conn, cipher).map_err(|e| format!("升级完整加密副本表失败：{e}"))?;
    audit::migrate(conn).map_err(|e| format!("初始化审计表失败：{e}"))?;
    owner::migrate(conn).map_err(|e| format!("升级超级管理员失败：{e}"))?;
    store::migrate(conn).map_err(|e| format!("初始化共享中心表失败：{e}"))?;
    migration::ensure_migration_tables(conn).map_err(|e| format!("初始化服务器迁移状态表失败：{e}"))?;
    projects::archive_empty_default_project(conn).map_err(|e| format!("清理空默认项目失败：{e}"))?;
    devpulse_core::remote::scrub_stored_remotes(conn, true).map_err(|e| format!("清理远端地址失败：{e}"))?;
    Ok(())
}

impl Hub {
    fn open(path: &std::path::Path) -> Result<Self, String> {
        let cipher = feishu::HubSecretCipher::for_db_path(path)?;
        let mut conn = devpulse_core::store::open_sqlite_connection(path).map_err(|e| format!("打开数据库失败：{e}"))?;
        conn.pragma_update(None, "journal_mode", "WAL").map_err(|e| format!("设置 WAL 失败：{e}"))?;
        conn.pragma_update(None, "foreign_keys", "ON").map_err(|e| format!("启用外键失败：{e}"))?;
        conn.pragma_update(None, "busy_timeout", 5000).map_err(|e| format!("设置 busy_timeout 失败：{e}"))?;
        upgrade::run(&mut conn, path, |conn| run_all_migrations(conn, path, &cipher))?;
        let read_pool = ReadPool::open(path)?;
        let last_seq: i64 = conn.query_row("SELECT COALESCE(MAX(seq),0) FROM events", [], |r| r.get(0)).map_err(|e| e.to_string())?;
        let objects_dir = attachment_store::objects_dir_for_db(path);
        Ok(Self {
            db: Arc::new(Mutex::new(conn)),
            read_pool,
            objects_dir,
            next_prune: Arc::default(),
            cipher,
            bot: feishu_bot::HubFeishuBot::new(),
            stream: stream::StreamBus::new(),
            writeback_notify: Arc::new(tokio::sync::Notify::new()),
            collab_cursor: Arc::new(AtomicI64::new(last_seq)),
            seen: Default::default(),
            bot_last_seen: Arc::new(Mutex::new(std::collections::HashMap::new())),
            bot_wake_tickets: Arc::new(Mutex::new(std::collections::HashMap::new())),
            mcp: Arc::default(),
            relay: Arc::default(),
        })
    }

    pub(crate) fn notify_writeback(&self) {
        self.writeback_notify.notify_one();
    }

    pub(crate) fn sync_feishu_ws(&self) {
        self.bot.sync_connection(self);
    }

    pub(crate) fn feishu_api(&self) -> Option<devpulse_feishu::api::FeishuBotApi> {
        if let Some(api) = self.bot.current_api() {
            return Some(api);
        }
        let db = self.db();
        let stored = feishu::load_stored_config(&db).ok()?;
        if stored.app_id.trim().is_empty() {
            return None;
        }
        let secret = self
            .cipher
            .decrypt(feishu::AAD_APP_SECRET, stored.app_secret_enc.as_deref()?)
            .ok()?;
        if secret.trim().is_empty() {
            return None;
        }
        Some(feishu::build_feishu_bot_api(
            stored.app_id,
            secret,
            devpulse_feishu::Brand::parse(&stored.brand),
        ))
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        use std::sync::atomic::Ordering;
        let db = self.db.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        if self.next_prune.load(Ordering::Relaxed) <= now {
            self.next_prune.store(now + 3_600_000, Ordering::Relaxed);
            if prune_events(&db, now).is_err() {
                eprintln!("清理过期团队事件失败");
            }
        }
        db
    }

    /// 获取只读连接（文件型 DB 走 4 连接只读池，避免大查询阻塞写锁；`:memory:` 回退到主连接）。
    fn read_db(&self) -> std::sync::MutexGuard<'_, Connection> {
        if let Some(ref pool) = self.read_pool {
            pool.acquire()
        } else {
            self.db.lock().unwrap_or_else(|e| e.into_inner())
        }
    }

    fn auth(&self, headers: &HeaderMap) -> Result<User, ApiError> {
        self.auth_db(&self.read_db(), headers)
    }

    /// 仅校验令牌而不写入 `last_seen`，供只读连接池并发查询使用。
    fn auth_readonly(&self, db: &Connection, headers: &HeaderMap) -> Result<User, ApiError> {
        let token = bearer(headers)?;
        let now = now_ms();
        db.query_row(
            "SELECT u.id,u.username,u.display_name,u.role FROM tokens t JOIN users u ON u.id=t.user_id WHERE t.token_hash=?1
             AND t.created_at>?2 AND u.id NOT IN (SELECT user_id FROM disabled_users)",
            params![sha(token), now - TOKEN_TTL],
            |r| Ok(User { id: r.get(0)?, username: r.get(1)?, display_name: r.get(2)?, role: r.get(3)? }),
        )
        .optional()?
        .ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "令牌无效或已失效，请重新登录".into()))
    }

    fn auth_db(&self, db: &Connection, headers: &HeaderMap) -> Result<User, ApiError> {
        let u=self.auth_readonly(db,headers)?;
        self.seen.record(sha(bearer(headers)?));
        Ok(u)
    }

    fn issue_token(&self, db: &Connection, user_id: &str, device: Option<&str>) -> rusqlite::Result<String> {
        let token = random_token();
        let now = now_ms();
        db.execute("DELETE FROM tokens WHERE created_at<=?1", [now-TOKEN_TTL])?;
        db.execute(
            "INSERT INTO tokens(token_hash,user_id,device,created_at,last_seen) VALUES (?1,?2,?3,?4,?4)",
            params![sha(&token), user_id, device, now],
        )?;
        Ok(token)
    }
}

fn hash_password(pw: &str) -> Result<String, ApiError> {
    if pw.chars().count() < 6 {
        return Err(bad("密码至少 6 位"));
    }
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(pw.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "密码处理失败".into()))
}

fn valid_username(u: &str) -> Result<String, ApiError> {
    let u = u.trim();
    if u.len() < 2 || u.len() > 32 || !u.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
        return Err(bad("用户名需 2-32 位字母、数字或 . _ -"));
    }
    Ok(u.to_string())
}

#[derive(Deserialize)]
struct SetupReq {
    username: String,
    password: String,
    #[serde(default)]
    display_name: String,
    device: Option<String>,
    #[serde(default)]
    invite_code: String,
    #[serde(default)]
    setup_token: String,
    #[serde(default)]
    team_name: String,
}

fn create_user(hub: &Hub, req: &SetupReq, setup: bool) -> Result<Json<Value>, ApiError> {
    let username = valid_username(&req.username)?;
    let hash = hash_password(&req.password)?;
    let display = if req.display_name.trim().is_empty() { username.clone() } else { req.display_name.trim().to_string() };
    let mut conn = hub.db();
    let db = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    ensure_open(&db)?;
    let now = now_ms();
    let (role, pre_projects): (String, Vec<String>) = if setup {
        if db.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| r.get::<_,bool>(0))? {
            return Err(ApiError(StatusCode::FORBIDDEN, "团队中心已初始化".into()));
        }
        let team_name = req.team_name.trim();
        if !team_name.is_empty() && team_name.chars().count() <= 64 {
            db.execute("UPDATE team_meta SET name=?1, updated_at=?2 WHERE id=1", params![team_name, now])?;
        }
        ("admin".into(), Vec::new())
    } else {
        let (r, pj): (String, Option<String>) = db.query_row(
            "UPDATE invites SET used=used+1 WHERE code=?1 AND revoked_at IS NULL AND used<max_uses AND expires_at>?2 RETURNING role, project_ids_json",
            params![req.invite_code.trim(), now],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional()?
            .ok_or_else(|| bad("邀请码无效、已作废、已用完或已过期"))?;
        (r, projects::parse_invite_project_ids(pj.as_deref()))
    };
    let id = new_id();
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE username=?1)", [&username], |r| r.get(0))?;
    if exists {
        return Err(ApiError(StatusCode::CONFLICT, "用户名已被占用".into()));
    }
    db.execute(
        "INSERT INTO users(id,username,display_name,password_hash,role,created_at) VALUES (?1,?2,?3,?4,?5,?6)",
        params![id, username, display, hash, role, now],
    )?;
    let user = User { id: id.clone(), username: username.clone(), display_name: display.clone(), role: role.clone() };
    if setup {
        owner::set_owner(&db, &id)?;
        audit::log_user(&db, &user, "owner.assigned", &id, json!({}))?;
    } else {
        audit::log_user(&db, &user, "member.join", &id, json!({"role": role}))?;
        let proj_role = if role == "admin" { "maintainer" } else { "developer" };
        for pid in pre_projects {
            let active: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM hub_projects WHERE id=?1 AND archived_at IS NULL)",
                [&pid],
                |r| r.get(0),
            )?;
            if active {
                db.execute(
                    "INSERT OR IGNORE INTO hub_project_members(project_id,user_id,project_role,added_at) VALUES (?1,?2,?3,?4)",
                    params![pid, id, proj_role, now],
                )?;
                projects::audit_member(&db, &user, "project.member_add", &pid, &id, json!({"to": proj_role}))?;
            }
        }
    }
    let token = hub.issue_token(&db, &id, req.device.as_deref())?;
    let (team_id, team_name) = projects::load_team_meta(&db)?;
    db.commit()?;
    hub.stream.notify_team("contacts.updated", &id);
    Ok(Json(json!({"token": token, "user": user.json(), "team_id": team_id, "team_name": team_name})))
}

/// 本程序具备的可选能力，桌面端据此判断功能是否可用；新增能力时追加。
const FEATURES: &[&str] = &["attachment_binary_v1","mesh_rooms_v1", "private_bots", "private_bots_v2", "bot_wake_link", "owner", "audit", "store", "store_mcp", "store_scan", "store_history", "store_layouts", "store_plugins", "replica_backup", "backup_restore", "hub_migration", "feishu_intake_mapping", "dispatch_hold", "agent_readiness_guard", "capsule_subtasks", "password_reset", "remote_mcp", "device_rpc", "phone_approval"];

/// 双读环境变量：优先新命名 `MIAOMO_*`，兼容回退旧命名 `DEVPULSE_*`。
pub(crate) fn env_dual(miaomo_key: &str, legacy_key: &str) -> Option<String> {
    std::env::var(miaomo_key)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var(legacy_key).ok().filter(|s| !s.trim().is_empty()))
}

/// 正在运行的程序由哪个提交构建；构建时没有传入则为空。它与部署目录里的源码版本可能不同。
fn build_commit() -> Option<&'static str> {
    option_env!("MIAOMO_BUILD_COMMIT")
        .or(option_env!("DEVPULSE_BUILD_COMMIT"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 正在运行的程序版本号：优先取构建期注入的发布标签 SemVer（MIAOMO_HUB_VERSION），回退 Crate 版本。
pub(crate) fn build_version() -> &'static str {
    option_env!("MIAOMO_HUB_VERSION")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(env!("CARGO_PKG_VERSION"))
}

pub(crate) fn configured_setup_token() -> Option<String> {
    env_dual("MIAOMO_HUB_SETUP_TOKEN", "DEVPULSE_HUB_SETUP_TOKEN")
}

fn setup_token_required_from(expected: Option<&str>) -> bool {
    expected.is_some_and(|s| !s.is_empty())
}

fn health_payload(hub: &Hub, configured_token: Option<&str>) -> Result<Value, ApiError> {
    let db = hub.db();
    let users: i64 = db.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
    let closed: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM team_closure)", [], |r| r.get(0))?;
    let (team_id, team_name) = projects::load_team_meta(&db)?;
    let mig = migration::load_state(&db);
    Ok(json!({
        "ok": true,
        // 保持 "devpulse-hub" 兼容存量客户端与更新脚本；新客户端同时识别 product/brand
        "service": "devpulse-hub",
        "product": "miaomo-hub",
        "brand": "Miaomo",
        "protocol_min": devpulse_core::protocol::MIN,
        "protocol_max": devpulse_core::protocol::CURRENT,
        "version": build_version(),
        "schema": upgrade::VERSION,
        "commit": build_commit(),
        "features": FEATURES,
        "initialized": users > 0,
        "closed": closed,
        "team_id": team_id,
        "team_name": team_name,
        "migration_status": mig.status,
        "migrated_to": mig.target_hub_url,
        "setup_token_required": setup_token_required_from(configured_token)
    }))
}

async fn health(State(hub): State<Hub>) -> ApiResult {
    let token = configured_setup_token();
    Ok(Json(health_payload(&hub, token.as_deref())?))
}

fn valid_setup_token(expected: Option<&str>, supplied: &str) -> bool {
    use subtle::ConstantTimeEq;
    expected.filter(|s| !s.is_empty()).is_none_or(|secret| bool::from(secret.as_bytes().ct_eq(supplied.as_bytes())))
}

fn check_setup_token(expected: Option<&str>, supplied: &str) -> Result<(), ApiError> {
    if valid_setup_token(expected, supplied) {
        return Ok(());
    }
    let msg = if supplied.trim().is_empty() {
        "服务器已设置初始化口令，请填写初始化口令后再试"
    } else {
        "初始化口令无效或不正确，请向部署服务器的运维人员确认 MIAOMO_HUB_SETUP_TOKEN / DEVPULSE_HUB_SETUP_TOKEN"
    };
    Err(ApiError(StatusCode::FORBIDDEN, msg.into()))
}

async fn setup(State(hub): State<Hub>, Json(req): Json<SetupReq>) -> ApiResult {
    let users: i64 = hub.db().query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
    if users > 0 {
        return Err(ApiError(StatusCode::FORBIDDEN, "团队中心已初始化，请登录或使用邀请码加入".into()));
    }
    check_setup_token(configured_setup_token().as_deref(), &req.setup_token)?;
    tokio::task::spawn_blocking(move || create_user(&hub, &req, true)).await.map_err(|_| bad("初始化失败"))?
}

async fn register(State(hub): State<Hub>, Json(req): Json<SetupReq>) -> ApiResult {
    let valid: bool = hub.db().query_row(
        "SELECT EXISTS(SELECT 1 FROM invites WHERE code=?1 AND revoked_at IS NULL AND used<max_uses AND expires_at>?2)",
        params![req.invite_code.trim(), now_ms()],
        |r| r.get(0),
    )?;
    if !valid {
        return Err(bad("邀请码无效、已作废、已用完或已过期"));
    }
    tokio::task::spawn_blocking(move || create_user(&hub, &req, false)).await.map_err(|_| bad("注册失败"))?
}

#[derive(Deserialize)]
struct LoginReq {
    username: String,
    password: String,
    device: Option<String>,
}

async fn login(
    State(hub): State<Hub>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    Json(req): Json<LoginReq>,
) -> ApiResult {
    let name = format!("{}:{}", valid_username(&req.username)?, peer.ip());
    let denied = || ApiError(StatusCode::UNAUTHORIZED, "用户名或密码错误".into());
    let (id, hash): (String, String) = {
        let db = hub.db();
        let now = now_ms();
        db.execute("DELETE FROM login_failures WHERE until_ms<=?1", [now])?;
        let attempts: i64 = db.query_row(
            "INSERT INTO login_failures VALUES (?1,1,?2)
            ON CONFLICT(username) DO UPDATE SET attempts=attempts+1 RETURNING attempts",
            params![name, now + LOGIN_WINDOW],
            |r| r.get(0),
        )?;
        if attempts > 5 {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "登录尝试过多，请稍后重试".into()));
        }
        db.query_row(
            "SELECT id,password_hash FROM users WHERE username=?1 AND id NOT IN (SELECT user_id FROM disabled_users)",
            [req.username.trim()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(denied)?
    };
    let checked = tokio::task::spawn_blocking(move || {
        let parsed = PasswordHash::new(&hash).map_err(|_| denied())?;
        Argon2::default().verify_password(req.password.as_bytes(), &parsed).map_err(|_| denied())?;
        Ok::<_, ApiError>(hash)
    })
    .await
    .map_err(|_| denied())??;
    // 校验期间可能发生停用、注销或角色变更。
    let db = hub.db();
    let user = db.query_row("SELECT id,username,display_name,role FROM users WHERE id=?1 AND password_hash=?2 AND id NOT IN (SELECT user_id FROM disabled_users)",
        params![id,checked], |r| Ok(User { id:r.get(0)?,username:r.get(1)?,display_name:r.get(2)?,role:r.get(3)? }))
        .optional()?.ok_or_else(denied)?;
    db.execute("DELETE FROM login_failures WHERE username=?1", [&name])?;
    let token = hub.issue_token(&db, &user.id, req.device.as_deref())?;
    let (team_id, team_name) = projects::load_team_meta(&db)?;
    Ok(Json(json!({"token": token, "user": user.json(), "team_id": team_id, "team_name": team_name})))
}

async fn me(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    let (team_id, team_name) = projects::load_team_meta(&db)?;
    Ok(Json(json!({"user": user.json(), "team_id": team_id, "team_name": team_name})))
}

async fn logout(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    hub.auth_db(&db, &headers)?;
    let token = bearer(&headers)?;
    db.execute("DELETE FROM tokens WHERE token_hash=?1", [sha(token)])?;
    Ok(Json(json!({"ok":true})))
}

/// 生成 16 位易读无歧义随机临时密码（`XXXX-XXXX-XXXX-XXXX`，约 92 bit 熵）。
fn generate_temp_password() -> Result<String, ApiError> {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghjkmnpqrstuvwxyz23456789";
    let limit = (256usize / ALPHABET.len()) * ALPHABET.len();
    let mut chars = Vec::with_capacity(16);
    let mut buf = [0u8; 32];
    while chars.len() < 16 {
        getrandom::fill(&mut buf)
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "生成临时密码失败".into()))?;
        for b in buf {
            if (b as usize) < limit {
                chars.push(ALPHABET[(b as usize) % ALPHABET.len()] as char);
                if chars.len() == 16 {
                    break;
                }
            }
        }
    }
    Ok(format!(
        "{}-{}-{}-{}",
        chars[0..4].iter().collect::<String>(),
        chars[4..8].iter().collect::<String>(),
        chars[8..12].iter().collect::<String>(),
        chars[12..16].iter().collect::<String>(),
    ))
}

#[derive(Deserialize, Default)]
struct ResetPasswordReq {
    #[serde(default)]
    password: Option<String>,
}

/// `POST /api/members/{id}/reset-password`：管理员重置普通成员密码；超级管理员可重置管理员密码；
/// 任何人均不可通过接口重置超级管理员密码。重置后立即吊销目标全部登录令牌并解除登录失败锁定，
/// 仅在本次响应中返回一次新临时密码（绝不写入日志或审计详情）。
async fn admin_reset_member_password(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<ResetPasswordReq>>,
) -> ApiResult {
    let req = body.map(|b| b.0).unwrap_or_default();
    let temp_password = match req.password.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => {
            if custom.chars().count() < 6 {
                return Err(bad("密码至少 6 位"));
            }
            custom.to_string()
        }
        None => generate_temp_password()?,
    };
    // 前置校验权限与目标状态，避免无权请求触发 Argon2 计算
    {
        let db = hub.db();
        let actor = hub.auth_db(&db, &headers)?;
        require_admin(&actor)?;
        if actor.id == id {
            return Err(bad("不能在通讯录中重置自己的密码，请使用「改密码」"));
        }
        let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE id=?1)", [&id], |r| r.get(0))?;
        if !exists {
            return Err(ApiError(StatusCode::NOT_FOUND, "成员不存在".into()));
        }
        owner::guard_target(&db, &actor, &id)?;
        let disabled: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM disabled_users WHERE user_id=?1)", [&id], |r| r.get(0))?;
        if disabled {
            return Err(bad("该成员已停用，请先启用后再重置密码"));
        }
    }
    let pw_for_hash = temp_password.clone();
    let hash = tokio::task::spawn_blocking(move || hash_password(&pw_for_hash))
        .await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "密码处理失败".into()))??;

    let (actor_id, username, display_name) = {
        let mut db = hub.db();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let actor = hub.auth_db(&tx, &headers)?;
        require_admin(&actor)?;
        if actor.id == id {
            return Err(bad("不能在通讯录中重置自己的密码，请使用「改密码」"));
        }
        let target: Option<(String, String)> = tx
            .query_row("SELECT username, display_name FROM users WHERE id=?1", [&id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((username, display_name)) = target else {
            return Err(ApiError(StatusCode::NOT_FOUND, "成员不存在".into()));
        };
        owner::guard_target(&tx, &actor, &id)?;
        let disabled: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM disabled_users WHERE user_id=?1)", [&id], |r| r.get(0))?;
        if disabled {
            return Err(bad("该成员已停用，请先启用后再重置密码"));
        }
        tx.execute("UPDATE users SET password_hash=?1, last_seen=NULL WHERE id=?2", params![hash, id])?;
        tx.execute("DELETE FROM tokens WHERE user_id=?1", [&id])?;
        tx.execute(
            "DELETE FROM login_failures WHERE username=?1 OR substr(username,1,length(?1)+1)=?1||':' COLLATE NOCASE",
            [&username],
        )?;
        audit::log_user(&tx, &actor, "member.reset_password", &id, json!({}))?;
        tx.commit()?;
        (actor.id, username, display_name)
    };
    hub.stream.disconnect_user(&id);
    hub.stream.notify_team("contacts.updated", &actor_id);
    Ok(Json(json!({
        "ok": true,
        "user_id": id,
        "username": username,
        "display_name": display_name,
        "temporary_password": temp_password,
    })))
}

#[derive(Deserialize)]
struct ChangePasswordReq {
    current_password: String,
    new_password: String,
}

/// `POST /api/auth/change-password`：已登录成员修改本人登录密码。
/// 校验当前密码并做失败限流，修改成功后保留当前会话令牌、注销该账号其他设备令牌。
async fn change_own_password(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<ChangePasswordReq>,
) -> ApiResult {
    if req.new_password.chars().count() < 6 {
        return Err(bad("新密码至少 6 位"));
    }
    if req.new_password == req.current_password {
        return Err(bad("新密码不能与当前密码相同"));
    }
    let current_token_hash = sha(bearer(&headers)?);
    let (user_id, username, stored_hash, attempt_key) = {
        let db = hub.db();
        let me = hub.auth_db(&db, &headers)?;
        let key = format!("{}:pwchange", me.username);
        let now = now_ms();
        db.execute("DELETE FROM login_failures WHERE until_ms<=?1", [now])?;
        let attempts: i64 = db.query_row(
            "INSERT INTO login_failures VALUES (?1,1,?2)
             ON CONFLICT(username) DO UPDATE SET attempts=attempts+1 RETURNING attempts",
            params![key, now + LOGIN_WINDOW],
            |r| r.get(0),
        )?;
        if attempts > 5 {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "尝试过多，请稍后重试".into()));
        }
        let hash: String = db.query_row("SELECT password_hash FROM users WHERE id=?1", [&me.id], |r| r.get(0))?;
        (me.id, me.username, hash, key)
    };
    let (cur_pw, new_pw, hash_for_verify) = (req.current_password, req.new_password, stored_hash.clone());
    let new_hash = tokio::task::spawn_blocking(move || {
        let ok = PasswordHash::new(&hash_for_verify)
            .is_ok_and(|h| Argon2::default().verify_password(cur_pw.as_bytes(), &h).is_ok());
        if !ok {
            return Err(ApiError(StatusCode::FORBIDDEN, "当前密码不正确".into()));
        }
        hash_password(&new_pw)
    })
    .await
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "密码处理失败".into()))??;

    let mut db = hub.db();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let me = hub.auth_db(&tx, &headers)?;
    if me.id != user_id {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "登录状态已变化，请重试".into()));
    }
    let still_matches: bool = tx
        .query_row("SELECT password_hash=?1 FROM users WHERE id=?2", params![stored_hash, me.id], |r| r.get(0))
        .optional()?
        .unwrap_or(false);
    if !still_matches {
        return Err(ApiError(StatusCode::CONFLICT, "密码已被其他操作修改，请重新登录".into()));
    }
    tx.execute("UPDATE users SET password_hash=?1 WHERE id=?2", params![new_hash, me.id])?;
    tx.execute("DELETE FROM tokens WHERE user_id=?1 AND token_hash<>?2", params![me.id, current_token_hash])?;
    tx.execute("DELETE FROM login_failures WHERE username=?1", [&attempt_key])?;
    tx.execute(
        "DELETE FROM login_failures WHERE username=?1 OR substr(username,1,length(?1)+1)=?1||':' COLLATE NOCASE",
        [&username],
    )?;
    audit::log_user(&tx, &me, "member.change_password", &me.id, json!({}))?;
    tx.commit()?;
    Ok(Json(json!({"ok": true})))
}

/// `devpulse-hub [--data ./hub-data] password reset <用户名>`：须停服并备份后由服务器维护者执行，
/// 适用于超级管理员或全部管理员忘记密码的应急恢复场景。
fn reset_password_from_cli(hub: &Hub, username: &str) -> Result<(String, String), ApiError> {
    let trimmed = username.trim();
    if trimmed.is_empty() {
        return Err(bad("请提供用户名"));
    }
    let temp_password = generate_temp_password()?;
    let hash = hash_password(&temp_password)?;
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let row: Option<(String, String, String, bool)> = tx
        .query_row(
            "SELECT id, username, display_name, id IN (SELECT user_id FROM disabled_users) FROM users WHERE username=?1",
            [trimmed],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((id, canonical_username, display_name, disabled)) = row else {
        return Err(bad("用户不存在"));
    };
    if disabled {
        return Err(bad("账号已停用，请先启用后再重置密码"));
    }
    tx.execute("UPDATE users SET password_hash=?1, last_seen=NULL WHERE id=?2", params![hash, id])?;
    tx.execute("DELETE FROM tokens WHERE user_id=?1", [&id])?;
    tx.execute(
        "DELETE FROM login_failures WHERE username=?1 OR substr(username,1,length(?1)+1)=?1||':' COLLATE NOCASE",
        [&canonical_username],
    )?;
    let actor = User { display_name: "服务器维护者".into(), ..audit::system() };
    audit::log_user(&tx, &actor, "member.cli_reset_password", &id, json!({}))?;
    tx.commit()?;
    Ok((display_name, temp_password))
}

#[derive(Deserialize)]
struct MemberUpdate {
    role: Option<String>,
    disabled: Option<bool>,
    #[serde(default)]
    revoke: bool,
}

async fn update_member(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<MemberUpdate>) -> ApiResult {
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let actor = hub.auth_db(&tx, &headers)?;
    require_admin(&actor)?;
    if actor.id == id {
        return Err(bad("不能修改自己"));
    }
    let old: String = tx.query_row("SELECT role FROM users WHERE id=?1", [&id], |r| r.get(0))
        .optional()?.ok_or_else(|| bad("成员不存在"))?;
    let role = req.role.as_deref().unwrap_or(&old);
    if !matches!(role, "admin" | "member") { return Err(bad("未知角色")); }
    owner::guard_target(&tx, &actor, &id)?;
    if role != old {
        owner::require_owner(&tx, &actor)?;
    }
    let was_disabled: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM disabled_users WHERE user_id=?1)", [&id], |r| r.get(0))?;
    tx.execute("UPDATE users SET role=?1 WHERE id=?2", params![role,id])?;
    if role != old {
        audit::log_user(&tx, &actor, "member.role", &id, json!({"from": old, "to": role}))?;
    }
    if let Some(disabled) = req.disabled.filter(|d| *d != was_disabled) {
        audit::log_user(&tx, &actor, if disabled { "member.disable" } else { "member.enable" }, &id, json!({}))?;
    }
    if req.revoke {
        audit::log_user(&tx, &actor, "member.sign_out", &id, json!({}))?;
    }
    if req.disabled == Some(true) {
        owner::cancel_for(&tx, &actor, &id)?;
    }
    match req.disabled {
        Some(true) => { tx.execute("INSERT OR IGNORE INTO disabled_users VALUES (?1)", [&id])?; }
        Some(false) => { tx.execute("DELETE FROM disabled_users WHERE user_id=?1", [&id])?; }
        None => {}
    }
    if req.disabled == Some(true) || role != old || req.revoke {
        tx.execute("DELETE FROM tokens WHERE user_id=?1", [&id])?;
        tx.execute("UPDATE users SET last_seen=NULL WHERE id=?1", [&id])?;
    }
    if req.disabled == Some(true) || role == "member" {
        let now = now_ms();
        tx.execute(
            "UPDATE invites SET revoked_at=COALESCE(revoked_at,?1), expires_at=MIN(expires_at,?1) WHERE created_by=?2 AND revoked_at IS NULL AND used<max_uses AND expires_at>?1",
            params![now, id],
        )?;
    }
    let disconnect = req.disabled == Some(true) || role != old || req.revoke;
    let mut after = handover::After::default();
    let released = if req.disabled == Some(true) {
        handover::release_member_work(&tx, &actor, &id, None, now_ms(), &mut after)?
    } else {
        handover::Work::default()
    };
    tx.commit()?;
    after.run(&hub, &actor.id);
    if disconnect {
        hub.stream.disconnect_user(&id);
    }
    hub.stream.notify_team("contacts.updated", &actor.id);
    Ok(Json(json!({"ok":true,"released":released})))
}

/// 旧桌面端的单方面转让：保留路由以给出明确提示。
async fn transfer_admin(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    hub.auth(&headers)?;
    Err(ApiError(StatusCode::GONE, "请升级桌面端后使用移交".into()))
}

async fn delete_member(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let actor = hub.auth_db(&tx, &headers)?;
    require_admin(&actor)?;
    if actor.id == id {
        return Err(bad("不能注销自己"));
    }
    owner::guard_target(&tx, &actor, &id)?;
    if tx.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE id=?1)", [&id], |r| r.get::<_, bool>(0))? {
        owner::cancel_for(&tx, &actor, &id)?;
        audit::log_user(&tx, &actor, "member.delete", &id, json!({}))?;
    }
    let res = remove_account(&hub, tx, &actor, id.clone())?;
    hub.stream.disconnect_user(&id);
    hub.stream.notify_team("contacts.updated", &actor.id);
    Ok(res)
}

fn ensure_open(db: &Connection) -> Result<(), ApiError> {
    if db.query_row("SELECT EXISTS(SELECT 1 FROM team_closure)", [], |r| r.get::<_,bool>(0))? {
        return Err(ApiError(StatusCode::GONE, "团队已关闭".into()));
    }
    Ok(())
}

async fn leave_team(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let actor = hub.auth_db(&tx, &headers)?;
    if owner::is_owner(&tx, &actor.id)? {
        return Err(bad("请先移交超级管理员，或关闭团队"));
    }
    owner::cancel_for(&tx, &actor, &actor.id)?;
    audit::log_user(&tx, &actor, "member.leave", &actor.id, json!({}))?;
    let uid = actor.id.clone();
    let res = remove_account(&hub, tx, &actor, uid.clone())?;
    hub.stream.disconnect_user(&uid);
    hub.stream.notify_team("contacts.updated", &uid);
    Ok(res)
}

async fn close_team(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let actor = hub.auth_db(&tx, &headers)?;
    owner::require_owner(&tx, &actor)?;
    audit::log(&tx, &actor, "team.close", ("team", ""), None, json!({}))?;
    let now = now_ms();
    tx.execute("INSERT INTO team_closure VALUES(1,?1)", [now])?;
    tx.execute("INSERT OR IGNORE INTO disabled_users SELECT id FROM users", [])?;
    tx.execute("DELETE FROM tokens", [])?;
    tx.execute("UPDATE invites SET revoked_at=?1 WHERE revoked_at IS NULL", [now])?;
    tx.execute("DELETE FROM feishu_oauth_states", [])?;
    tx.execute("DELETE FROM feishu_member_bind_codes", [])?;
    tx.commit()?;
    drop(db);
    hub.bot.shutdown();
    hub.stream.disconnect_all();
    Ok(Json(json!({"ok": true})))
}

fn remove_account(hub: &Hub, tx: rusqlite::Transaction<'_>, actor: &User, id: String) -> ApiResult {
    let username: String = tx
        .query_row("SELECT username FROM users WHERE id=?1", [&id], |r| r.get(0))
        .optional()?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "成员不存在".into()))?;
    let now = now_ms();
    let mut after = handover::After::default();
    let released = handover::release_member_work(&tx, actor, &id, None, now, &mut after)?;
    tx.execute("DELETE FROM tokens WHERE user_id=?1", [&id])?;
    tx.execute("DELETE FROM disabled_users WHERE user_id=?1", [&id])?;
    tx.execute("DELETE FROM hub_project_members WHERE user_id=?1", [&id])?;
    tx.execute("DELETE FROM team_tasks WHERE user_id=?1", [&id])?;
    tx.execute("DELETE FROM events WHERE user_id=?1", [&id])?;
    tx.execute("DELETE FROM feishu_member_bindings WHERE user_id=?1", [&id])?;
    tx.execute("DELETE FROM feishu_oauth_states WHERE user_id=?1", [&id])?;
    tx.execute("DELETE FROM feishu_member_bind_codes WHERE user_id=?1", [&id])?;
    tx.execute(
        "DELETE FROM login_failures WHERE username=?1 OR substr(username,1,length(?1)+1)=?1||':' COLLATE NOCASE",
        [&username],
    )?;
    tx.execute(
        "UPDATE invites SET revoked_at=COALESCE(revoked_at,?1), expires_at=MIN(expires_at,?1) WHERE created_by=?2 AND revoked_at IS NULL AND used<max_uses AND expires_at>?1",
        params![now, id],
    )?;
    tx.execute("DELETE FROM users WHERE id=?1", [&id])?;
    tx.commit()?;
    after.run(hub, &actor.id);
    Ok(Json(json!({"ok": true, "deleted_id": id, "released": released})))
}

async fn admin_unbind_member_feishu(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let (actor_id, removed) = {
        let mut db = hub.db();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let actor = hub.auth_db(&tx, &headers)?;
        if actor.id != id {
            require_admin(&actor)?;
            owner::guard_target(&tx, &actor, &id)?;
        }
        let target_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM users WHERE id=?1)",
            [&id],
            |r| r.get(0),
        )?;
        if !target_exists {
            return Err(ApiError(StatusCode::NOT_FOUND, "成员不存在".into()));
        }
        let removed = feishu::unbind_member_in_tx(&tx, &actor, &id)?;
        tx.commit()?;
        (actor.id, removed)
    };
    hub.stream.notify_team("contacts.updated", &actor_id);
    Ok(Json(json!({ "ok": true, "removed": removed })))
}

async fn contacts(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    hub.auth(&headers)?;
    let db = hub.db();
    let now = now_ms();
    let owner = owner::owner_id(&db)?;
    let mut st = db.prepare(
        "SELECT u.id,u.username,u.display_name,u.role,u.last_seen,
                u.id IN (SELECT user_id FROM disabled_users),
                fb.open_id,fb.feishu_name
         FROM users u
         LEFT JOIN feishu_member_bindings fb ON fb.user_id=u.id
         ORDER BY u.display_name COLLATE NOCASE",
    )?;
    let raw_rows: Vec<(String, String, String, String, Option<i64>, bool, Option<String>, Option<String>)> = st
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    drop(st);
    let users: Vec<Value> = raw_rows
        .into_iter()
        .map(|(id, username, display_name, role, last, disabled, open_id_opt, raw_fname_opt)| {
            let (feishu_bound, feishu_name, feishu_open_id_tail, feishu_name_mismatch, feishu_name_collision_with) =
                match open_id_opt {
                    Some(ref oid) if !oid.trim().is_empty() => {
                        let check = feishu::inspect_feishu_identity(
                            &db,
                            &id,
                            &display_name,
                            oid,
                            raw_fname_opt.as_deref().unwrap_or(""),
                        );
                        (
                            true,
                            check.real_feishu_name,
                            check.open_id_tail,
                            check.name_mismatch,
                            check.collision_with,
                        )
                    }
                    _ => (false, None, None, false, None),
                };
            json!({
                "is_owner": owner.as_deref() == Some(id.as_str()),
                "id": id,
                "username": username,
                "display_name": display_name,
                "role": role,
                "disabled": disabled,
                "last_seen": last,
                "online": last.is_some_and(|l| now - l < ONLINE_WINDOW_MS),
                "feishu_bound": feishu_bound,
                "feishu_name": feishu_name,
                "feishu_open_id_tail": feishu_open_id_tail,
                "feishu_name_mismatch": feishu_name_mismatch,
                "feishu_name_collision_with": feishu_name_collision_with,
            })
        })
        .collect();
    Ok(Json(json!({"users": users})))
}

#[derive(Deserialize)]
struct InviteReq {
    #[serde(default = "member")]
    role: String,
    #[serde(default = "five")]
    max_uses: i64,
    #[serde(default = "seventy_two")]
    ttl_hours: i64,
    #[serde(default)]
    project_ids: Vec<String>,
}
fn member() -> String {
    "member".into()
}
fn five() -> i64 {
    5
}
fn seventy_two() -> i64 {
    72
}

fn require_admin(u: &User) -> Result<(), ApiError> {
    if u.role != "admin" {
        return Err(ApiError(StatusCode::FORBIDDEN, "仅管理员可操作".into()));
    }
    Ok(())
}

fn invite_status(used: i64, max_uses: i64, expires_at: i64, revoked_at: Option<i64>, now: i64) -> &'static str {
    if revoked_at.is_some() {
        "revoked"
    } else if used >= max_uses {
        "used_up"
    } else if expires_at <= now {
        "expired"
    } else {
        "active"
    }
}

async fn create_invite(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<InviteReq>) -> ApiResult {
    let db = hub.db();
    let u = hub.auth_db(&db, &headers)?;
    require_admin(&u)?;
    if !["admin", "member"].contains(&req.role.as_str()) {
        return Err(bad("未知角色"));
    }
    if !(1..=100).contains(&req.max_uses) {
        return Err(bad("可用次数需在 1 至 100 之间"));
    }
    if !(1..=24 * 30).contains(&req.ttl_hours) {
        return Err(bad("有效期需在 1 至 720 小时（30 天）之间"));
    }
    if req.role == "admin" {
        owner::require_owner(&db, &u)?;
    }
    let mut project_ids = Vec::new();
    for raw_pid in &req.project_ids {
        let pid = raw_pid.trim();
        if pid.is_empty() || project_ids.iter().any(|x| x == pid) {
            continue;
        }
        let ok: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM hub_projects WHERE id=?1 AND archived_at IS NULL)",
            [pid],
            |r| r.get(0),
        )?;
        if !ok {
            return Err(bad("邀请码关联的项目不存在或已归档"));
        }
        project_ids.push(pid.to_string());
    }
    let project_ids_json = if project_ids.is_empty() {
        None
    } else {
        Some(serde_json::to_string(&project_ids).map_err(|_| bad("项目列表序列化失败"))?)
    };
    let code = uuid::Uuid::new_v4().simple().to_string()[..10].to_uppercase();
    let now = now_ms();
    let expires = now + req.ttl_hours * 3_600_000;
    db.execute(
        "INSERT INTO invites(code,created_by,role,max_uses,expires_at,created_at,revoked_at,project_ids_json) VALUES (?1,?2,?3,?4,?5,?6,NULL,?7)",
        params![code, u.id, req.role, req.max_uses, expires, now, project_ids_json],
    )?;
    Ok(Json(json!({
        "invite": {
            "code": code,
            "role": req.role,
            "max_uses": req.max_uses,
            "used": 0,
            "expires_at": expires,
            "created_at": now,
            "created_by": u.id,
            "created_by_name": u.display_name,
            "revoked_at": Value::Null,
            "project_ids": project_ids,
            "status": "active",
        }
    })))
}

async fn list_invites(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    let u = hub.auth_db(&db, &headers)?;
    require_admin(&u)?;
    let now = now_ms();
    let mut st = db.prepare(
        "SELECT i.code,i.role,i.max_uses,i.used,i.expires_at,i.created_at,i.created_by,COALESCE(u.display_name,'已注销成员'),i.revoked_at,i.project_ids_json
         FROM invites i LEFT JOIN users u ON u.id=i.created_by
         WHERE ?1 OR i.role='member'
         ORDER BY i.created_at DESC LIMIT 100",
    )?;
    let v: Vec<Value> = st
        .query_map([owner::is_owner(&db, &u.id)?], |r| {
            let max_uses: i64 = r.get(2)?;
            let used: i64 = r.get(3)?;
            let expires_at: i64 = r.get(4)?;
            let revoked_at: Option<i64> = r.get(8)?;
            let project_ids_raw: Option<String> = r.get(9)?;
            let status = invite_status(used, max_uses, expires_at, revoked_at, now);
            Ok(json!({
                "code": r.get::<_, String>(0)?,
                "role": r.get::<_, String>(1)?,
                "max_uses": max_uses,
                "used": used,
                "expires_at": expires_at,
                "created_at": r.get::<_, i64>(5)?,
                "created_by": r.get::<_, String>(6)?,
                "created_by_name": r.get::<_, String>(7)?,
                "revoked_at": revoked_at,
                "project_ids": projects::parse_invite_project_ids(project_ids_raw.as_deref()),
                "status": status,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({"invites": v})))
}

async fn revoke_invite(State(hub): State<Hub>, headers: HeaderMap, Path(code): Path<String>) -> ApiResult {
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let u = hub.auth_db(&tx, &headers)?;
    require_admin(&u)?;
    let code = code.trim();
    let admin_code: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM invites WHERE code=?1 AND role='admin')", [code], |r| r.get(0))?;
    if admin_code {
        owner::require_owner(&tx, &u)?;
    }
    let row: Option<(i64, i64, i64, Option<i64>)> = tx
        .query_row(
            "SELECT used,max_uses,expires_at,revoked_at FROM invites WHERE code=?1",
            [code],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((used, max_uses, expires_at, revoked_at)) = row else {
        return Err(ApiError(StatusCode::NOT_FOUND, "邀请码不存在".into()));
    };
    let now = now_ms();
    if revoked_at.is_none() {
        tx.execute(
            "UPDATE invites SET revoked_at=?1, expires_at=MIN(expires_at,?1) WHERE code=?2",
            params![now, code],
        )?;
    }
    tx.commit()?;
    Ok(Json(json!({
        "ok": true,
        "code": code,
        "already_inactive": revoked_at.is_some() || used >= max_uses || expires_at <= now,
    })))
}

const CAPSULE_SELECT: &str = "SELECT c.id,c.no,c.from_user,
  CASE WHEN c.from_user='feishu-sync' THEN COALESCE(
    (SELECT u.display_name FROM feishu_member_bindings fb JOIN users u ON u.id=fb.user_id WHERE fb.open_id=c.reporter_open_id AND c.reporter_open_id IS NOT NULL AND c.reporter_open_id!='' LIMIT 1),
    NULLIF(NULLIF(c.reporter_name,''),'飞书个人用户'),
    '飞书用户（未绑定）'
  ) ELSE COALESCE(fu.display_name,'已注销成员') END,
  c.to_user,
  CASE WHEN c.to_user IS NULL THEN NULL ELSE COALESCE(tu.display_name,'已注销成员') END,
  c.title,c.body,c.project_remote,c.task_title,c.status,c.created_at,c.updated_at,
  (SELECT COUNT(*) FROM capsule_events e WHERE e.capsule_id=c.id AND e.kind='comment'),
  c.context_json,c.project_id,hp.name,
  c.source_kind,c.source_ref,c.source_url,c.source_meta_json,c.claimed_at,c.category,
  (SELECT d.status FROM feishu_dispatches d WHERE d.capsule_id=c.id AND d.status IN ('queued','running','stopping','awaiting_confirm') ORDER BY d.updated_at DESC LIMIT 1),
  NULLIF(NULLIF(tb.feishu_name,''),'飞书个人用户'),
  tb.open_id
  FROM capsules c LEFT JOIN users fu ON fu.id=c.from_user LEFT JOIN users tu ON tu.id=c.to_user LEFT JOIN feishu_member_bindings tb ON tb.user_id=c.to_user LEFT JOIN hub_projects hp ON hp.id=c.project_id";

fn ensure_capsule_context_column(conn: &Connection) -> rusqlite::Result<()> {
    let mut st = conn.prepare("PRAGMA table_info(capsules)")?;
    let has_col = st
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .any(|name| name == "context_json");
    if !has_col {
        conn.execute("ALTER TABLE capsules ADD COLUMN context_json TEXT", [])?;
    }
    Ok(())
}

fn ensure_capsule_expires_column(conn: &Connection) -> rusqlite::Result<()> {
    let mut st = conn.prepare("PRAGMA table_info(capsules)")?;
    let has_col = st
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .any(|name| name == "expires_at");
    if !has_col {
        conn.execute("ALTER TABLE capsules ADD COLUMN expires_at INTEGER", [])?;
    }
    Ok(())
}

/// 新增胶囊类别列，并按存量标题前缀回填（不改标题与更新时间）。加列与回填同一事务，只执行一次。
fn ensure_capsule_category_column(conn: &mut Connection) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let has_col: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('capsules') WHERE name='category')",
        [],
        |r| r.get(0),
    )?;
    if has_col {
        return Ok(());
    }
    tx.execute("ALTER TABLE capsules ADD COLUMN category TEXT", [])?;
    let rows: Vec<(String, String)> = tx
        .prepare("SELECT id, title FROM capsules")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (id, title) in rows {
        if let Some(key) = capsule_category::from_title(&title) {
            tx.execute("UPDATE capsules SET category=?1 WHERE id=?2", params![key, id])?;
        }
    }
    tx.commit()
}

fn ensure_events_slim_columns(conn: &Connection) -> rusqlite::Result<()> {
    let mut st = conn.prepare("PRAGMA table_info(events)")?;
    let cols: std::collections::HashSet<String> = st
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .collect();
    if !cols.contains("project_id") {
        conn.execute("ALTER TABLE events ADD COLUMN project_id TEXT", [])?;
    }
    if !cols.contains("short_code") {
        conn.execute("ALTER TABLE events ADD COLUMN short_code TEXT", [])?;
    }
    if !cols.contains("updated_at") {
        conn.execute("ALTER TABLE events ADD COLUMN updated_at INTEGER", [])?;
    }
    Ok(())
}

fn ensure_invite_revoked_column(conn: &Connection) -> rusqlite::Result<()> {
    let mut st = conn.prepare("PRAGMA table_info(invites)")?;
    let has_col = st
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .any(|name| name == "revoked_at");
    if !has_col {
        conn.execute("ALTER TABLE invites ADD COLUMN revoked_at INTEGER", [])?;
    }
    Ok(())
}

fn parse_capsule_context(raw: Option<String>, lite: bool, include_legacy_extra: bool) -> Value {
    let Some(s) = raw.filter(|s| !s.trim().is_empty()) else {
        return Value::Null;
    };
    let Ok(ctx) = serde_json::from_str::<devpulse_core::capsule::CapsuleContext>(&s) else {
        return Value::Null;
    };
    let out = if lite {
        ctx.for_list()
    } else {
        ctx.project_for_read(include_legacy_extra)
    };
    serde_json::to_value(out).unwrap_or(Value::Null)
}

fn capsule_row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    capsule_row_mode(r, false, false)
}

fn capsule_row_with_legacy(r: &rusqlite::Row, include_legacy: bool) -> rusqlite::Result<Value> {
    capsule_row_mode(r, false, include_legacy)
}

fn capsule_row_lite(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    capsule_row_mode(r, true, false)
}

fn capsule_row_mode(r: &rusqlite::Row, lite: bool, include_legacy: bool) -> rusqlite::Result<Value> {
    let source_meta: Value = r
        .get::<_, Option<String>>(20)?
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or(Value::Null);
    let raw_body: String = r.get(7)?;
    // 列表视图禁止下发整份长正文，仅返回 ≤160 字短预览供卡片展示
    let body = if lite {
        let mut it = raw_body.trim().chars();
        let preview: String = it.by_ref().take(160).collect();
        if it.next().is_some() {
            format!("{preview}…")
        } else {
            preview
        }
    } else {
        raw_body
    };
    let source_meta_out = if lite {
        match source_meta.as_object() {
            Some(obj) => {
                let mut slim = serde_json::Map::new();
                for k in [
                    "priority",
                    "feishu_status",
                    "reporter_name",
                    "reporter_open_id",
                    "reporter_unbound",
                    "sender_name",
                    "chat_name",
                    "assignee_name",
                    "intended_assignee_name",
                    "assignee_unbound",
                    "assignee_mismatch",
                    "feishu_assignee_name",
                    "feishu_assignee_user_id",
                    "assignee_sync_pending",
                    "assignee_skipped",
                    "assignee_field",
                    "feishu_raw_assignee_name",
                    "feishu_account_mismatch",
                    "feishu_account_name",
                    "feishu_account_collision_user",
                    "feishu_name_missing",
                    "req_code",
                ] {
                    if let Some(v) = obj.get(k) {
                        slim.insert(k.to_string(), v.clone());
                    }
                }
                if slim.is_empty() { Value::Null } else { Value::Object(slim) }
            }
            None => Value::Null,
        }
    } else {
        source_meta
    };
    let to_feishu_name = r
        .get::<_, Option<String>>(24)?
        .and_then(|s| feishu::clean_real_feishu_name(&s));
    let to_feishu_open_id_tail = r
        .get::<_, Option<String>>(25)?
        .and_then(|s| feishu::open_id_tail(&s));
    Ok(json!({
        "id": r.get::<_, String>(0)?, "no": r.get::<_, i64>(1)?, "from_user": r.get::<_, String>(2)?, "from_name": r.get::<_, String>(3)?,
        "to_user": r.get::<_, Option<String>>(4)?, "to_name": r.get::<_, Option<String>>(5)?,
        "to_feishu_name": to_feishu_name,
        "to_feishu_open_id_tail": to_feishu_open_id_tail,
        "title": r.get::<_, String>(6)?, "body": body,
        "project_remote": r.get::<_, Option<String>>(8)?.as_deref().map(devpulse_core::remote::sanitize_remote), "task_title": r.get::<_, Option<String>>(9)?, "status": r.get::<_, String>(10)?,
        "created_at": r.get::<_, i64>(11)?, "updated_at": r.get::<_, i64>(12)?, "comments": r.get::<_, i64>(13)?,
        "context": parse_capsule_context(r.get::<_, Option<String>>(14)?, lite, include_legacy),
        "project_id": r.get::<_, Option<String>>(15)?,
        "project_name": r.get::<_, Option<String>>(16)?,
        "source_kind": r.get::<_, String>(17)?,
        "source_ref": r.get::<_, Option<String>>(18)?,
        "source_url": r.get::<_, Option<String>>(19)?,
        "source_meta": source_meta_out,
        "claimed_at": r.get::<_, Option<i64>>(21)?,
        "category": r.get::<_, Option<String>>(22)?,
        "dispatch_status": r.get::<_, Option<String>>(23)?,
    }))
}

#[derive(Deserialize, Default)]
struct BoxQuery {
    #[serde(rename = "box")]
    b: Option<String>,
    #[serde(default)]
    project_id: Option<String>,
    /// 类别键筛选；为空返回全部。
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    offset: Option<i64>,
    /// `tree`：发出的一个需求只占一行（父胶囊），收到的仍是子任务。不带时不返回父胶囊，兼容旧客户端。
    #[serde(default)]
    view: Option<String>,
}

fn parse_category(raw: Option<&str>) -> Result<Option<&'static str>, ApiError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => capsule_category::parse_key(s).map(Some).ok_or_else(|| bad("未知胶囊类别")),
        None => Ok(None),
    }
}

async fn list_capsules(State(hub): State<Hub>, headers: HeaderMap, Query(q): Query<BoxQuery>) -> ApiResult {
    let u = hub.auth(&headers)?;
    let db = hub.db();
    let now = now_ms();
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0).max(0);
    // 类别键来自固定白名单，可直接拼入
    let category_clause = parse_category(q.category.as_deref())?
        .map(|k| format!(" AND c.category='{k}'"))
        .unwrap_or_default();
    let not_expired = format!("(c.expires_at IS NULL OR c.expires_at > ?3){category_clause}");
    let collab_box = q.b.as_deref() == Some("collab");
    let tree = collab_box || q.view.as_deref() == Some("tree");
    let not_expired = match (tree, q.b.as_deref()) {
        (true, Some("collab")) => format!("{not_expired} AND c.is_parent=1"),
        (true, Some("outbox")) => format!("{not_expired} AND c.parent_id IS NULL"),
        (true, Some("all")) => format!("{not_expired} AND (c.parent_id IS NULL OR c.to_user=?1)"),
        _ => format!("{not_expired} AND c.is_parent=0"),
    };
    let access_clause = "(c.project_id IS NULL OR EXISTS(SELECT 1 FROM hub_projects p WHERE p.id=c.project_id AND p.archived_at IS NULL AND (p.visibility='team' OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?1))))";

    let (v, total): (Vec<Value>, i64) = if q.b.as_deref() == Some("pool") {
        if let Some(pid) = q.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !projects::can_access_project(&db, &u.id, pid)? {
                return Err(ApiError(StatusCode::FORBIDDEN, "无权访问该项目待认领池".into()));
            }
            let total: i64 = db.query_row(
                &format!("SELECT COUNT(*) FROM capsules c WHERE c.status='pool' AND c.to_user IS NULL AND c.project_id=?1 AND {not_expired}"),
                params![pid, "", now],
                |r| r.get(0),
            )?;
            let mut st = db.prepare(&format!("{CAPSULE_SELECT} WHERE c.status='pool' AND c.to_user IS NULL AND c.project_id=?1 AND {not_expired} ORDER BY c.updated_at DESC LIMIT ?4 OFFSET ?5"))?;
            let list = st.query_map(params![pid, "", now, limit, offset], capsule_row_lite)?.collect::<Result<_, _>>()?;
            (list, total)
        } else {
            let total: i64 = db.query_row(
                &format!("SELECT COUNT(*) FROM capsules c WHERE c.status='pool' AND c.to_user IS NULL AND {access_clause} AND {not_expired}"),
                params![&u.id, "", now],
                |r| r.get(0),
            )?;
            let mut st = db.prepare(&format!("{CAPSULE_SELECT} WHERE c.status='pool' AND c.to_user IS NULL AND {access_clause} AND {not_expired} ORDER BY c.updated_at DESC LIMIT ?4 OFFSET ?5"))?;
            let list = st.query_map(params![&u.id, "", now, limit, offset], capsule_row_lite)?.collect::<Result<_, _>>()?;
            (list, total)
        }
    } else {
        let filter = match q.b.as_deref() {
            Some("outbox") => "c.from_user=?1",
            Some("all") => "(c.from_user=?1 OR c.to_user=?1)",
            Some("collab") => "?1=?1",
            _ => "c.to_user=?1",
        };
        if let Some(pid) = q.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !projects::can_access_project(&db, &u.id, pid)? {
                return Err(ApiError(StatusCode::FORBIDDEN, "无权访问该项目胶囊".into()));
            }
            let total: i64 = db.query_row(
                &format!("SELECT COUNT(*) FROM capsules c WHERE {filter} AND c.project_id=?2 AND {not_expired}"),
                params![&u.id, pid, now],
                |r| r.get(0),
            )?;
            let mut st = db.prepare(&format!("{CAPSULE_SELECT} WHERE {filter} AND c.project_id=?2 AND {not_expired} ORDER BY c.updated_at DESC LIMIT ?4 OFFSET ?5"))?;
            let list = st.query_map(params![&u.id, pid, now, limit, offset], capsule_row_lite)?.collect::<Result<_, _>>()?;
            (list, total)
        } else {
            let total: i64 = db.query_row(
                &format!("SELECT COUNT(*) FROM capsules c WHERE {filter} AND {access_clause} AND {not_expired}"),
                params![&u.id, "", now],
                |r| r.get(0),
            )?;
            let mut st = db.prepare(&format!("{CAPSULE_SELECT} WHERE {filter} AND {access_clause} AND {not_expired} ORDER BY c.updated_at DESC LIMIT ?4 OFFSET ?5"))?;
            let list = st.query_map(params![&u.id, "", now, limit, offset], capsule_row_lite)?.collect::<Result<_, _>>()?;
            (list, total)
        }
    };
    let mut v = v;
    for item in &mut v {
        attach_capsule_permissions(&db, &u, item);
    }
    let has_more = offset + (v.len() as i64) < total;
    Ok(Json(json!({
        "capsules": v,
        "total": total,
        "limit": limit,
        "offset": offset,
        "has_more": has_more,
    })))
}

#[derive(Deserialize, serde::Serialize)]
struct NewCapsule {
    request_id: Option<String>,
    /// 接收人用户 ID；为空时直接提交到所选团队项目的「待认领池」（非开发提单/免指定研发）。
    #[serde(default)]
    to_user: Option<String>,
    title: String,
    /// 类别键；为空时按标题前缀识别。不序列化空值，保持旧请求摘要不变。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    category: Option<String>,
    #[serde(default)]
    body: String,
    #[serde(default)]
    project_id: Option<String>,
    project_remote: Option<String>,
    task_title: Option<String>,
    #[serde(default)]
    context: Option<devpulse_core::capsule::CapsuleContext>,
}

fn push_event(db: &Connection, user_id: &str, actor: &str, kind: &str, ref_id: &str, title: &str, body: &str) -> rusqlite::Result<Option<i64>> {
    if user_id == actor || user_id.is_empty() {
        return Ok(None);
    }
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE id=?1)", [user_id], |r| r.get(0))?;
    if !exists {
        return Ok(None);
    }
    let now = now_ms();
    let (project_id, short_code, updated_at, safe_title, safe_body) = if kind.starts_with("capsule") {
        let cap_meta: Option<(Option<String>, i64, i64)> = db
            .query_row(
                "SELECT project_id, no, updated_at FROM capsules WHERE id=?1",
                [ref_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (pid, sc, upd) = match cap_meta {
            Some((pid, no, upd)) => (pid, Some(format!("#H-{no}")), upd),
            None => (None, None, now),
        };
        if let Some(ref p) = pid
            && !p.is_empty()
            && !projects::can_access_project(db, user_id, p).unwrap_or(false)
        {
            return Ok(None);
        }
        let sc_label = sc.as_deref().unwrap_or("胶囊");
        let st = match kind {
            "capsule_comment" => format!("{sc_label} 有新回复"),
            "capsule_status" => format!("{sc_label} 状态已更新"),
            _ => format!("{sc_label} 协作更新"),
        };
        (pid, sc, upd, st, String::new())
    } else {
        (
            None,
            None,
            now,
            title.to_string(),
            body.chars().take(200).collect::<String>(),
        )
    };
    db.execute(
        "INSERT INTO events(user_id,actor_id,kind,ref_id,title,body,created_at,project_id,short_code,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![user_id, actor, kind, ref_id, safe_title, safe_body, now, project_id, short_code, updated_at],
    )?;
    Ok(Some(db.last_insert_rowid()))
}

async fn create_capsule(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<NewCapsule>) -> ApiResult {
    let mut conn = hub.db();
    let db = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let u = hub.auth_db(&db, &headers)?;
    let receipt = if let Some(key) = &req.request_id {
        if uuid::Uuid::parse_str(key).is_err() { return Err(bad("无效请求编号")); }
        let digest = sha(&serde_json::to_string(&req).map_err(|_| bad("无法序列化胶囊"))?);
        let previous: Option<(String, String)> = db.query_row(
            "SELECT digest,capsule_id FROM capsule_receipts WHERE actor=?1 AND request_id=?2",
            params![u.id,key], |r| Ok((r.get(0)?,r.get(1)?)),
        ).optional()?;
        if let Some((old, id)) = previous {
            if old != digest { return Err(ApiError(StatusCode::CONFLICT, "请求编号已用于其他内容".into())); }
            return Ok(Json(json!({"capsule": load_capsule(&db, &id, &u)?, "replayed": true})));
        }
        Some((key, digest))
    } else { None };
    let title = req.title.trim();
    let category = parse_category(req.category.as_deref())?.or_else(|| capsule_category::from_title(title));
    let composed = match category {
        Some(key) => capsule_category::compose_title(key, title),
        None => (!title.is_empty()).then(|| title.to_string()),
    };
    let Some(title) = composed.as_deref() else {
        return Err(bad("标题不能为空"));
    };
    let to_user = req
        .to_user
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(ref target) = to_user {
        let to_exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM users WHERE id=?1 AND id NOT IN (SELECT user_id FROM disabled_users))",
            [target],
            |r| r.get(0),
        )?;
        if !to_exists || target == &u.id {
            return Err(bad("请选择其他已启用成员"));
        }
    }
    let mut context = req.context;
    let mut trim_notices: Vec<String> = Vec::new();
    let context_json = match context.as_mut() {
        Some(ctx) => {
            trim_notices = ctx
                .normalize_for_v2_write()
                .map_err(|msg| ApiError(StatusCode::UNPROCESSABLE_ENTITY, msg))?;
            let serialized = serde_json::to_string(ctx).map_err(|_| bad("结构化现场序列化失败"))?;
            Some(serialized)
        }
        None => None,
    };
    let remote = req
        .project_remote
        .as_deref()
        .or_else(|| context.as_ref().and_then(|c| c.project.as_ref()).and_then(|p| p.remote_url.as_deref()))
        .map(devpulse_core::remote::sanitize_remote)
        .filter(|s| !s.is_empty());
    let task_title = req
        .task_title
        .as_deref()
        .or_else(|| context.as_ref().and_then(|c| c.task.as_ref()).map(|t| t.title.as_str()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let resolved_project_id = match req.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(pid) => Some(pid.to_string()),
        None => match remote.as_deref() {
            Some(r) => projects::find_project_by_remote(&db, r)?,
            None => None,
        },
    };
    let resolved_project_id = match resolved_project_id {
        Some(pid) => Some(pid),
        None => projects::find_recent_project_for_user(&db, &u.id, to_user.as_deref())?,
    };
    let Some(resolved_project_id) = resolved_project_id else {
        let has_active_projects: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM hub_projects WHERE archived_at IS NULL AND LOWER(slug) <> ?1)",
            [projects::LEGACY_DEFAULT_PROJECT_SLUG],
            |r| r.get(0),
        )?;
        let msg = if has_active_projects {
            "请先选择所属团队项目"
        } else {
            "当前团队暂无可用项目，请先由管理员创建并选择所属团队项目"
        };
        return Err(bad(msg));
    };
    if !projects::can_access_project(&db, &u.id, &resolved_project_id)? {
        return Err(ApiError(StatusCode::FORBIDDEN, "无权在该项目发起协作胶囊".into()));
    }
    if let Some(ref target) = to_user
        && !projects::can_access_project(&db, target, &resolved_project_id)?
    {
        return Err(ApiError(StatusCode::FORBIDDEN, "接收人没有该项目的访问权限".into()));
    }
    let no: i64 = db.query_row("SELECT COALESCE(MAX(no),0)+1 FROM capsules", [], |r| r.get(0))?;
    let id = new_id();
    let now = now_ms();
    let initial_status = if to_user.is_some() { "open" } else { "pool" };
    // 无关联外部单据默认 7 天 TTL（与方案一致，便于未推送 Patch 寿命上界封顶）
    let expires_at = now + 7 * 86_400_000;
    db.execute(
        "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,project_remote,task_title,context_json,status,expires_at,created_at,updated_at,category) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?13,?14)",
        params![id, no, u.id, to_user, title, req.body, &resolved_project_id, remote, task_title, context_json, initial_status, expires_at, now, category],
    )?;
    if let Some((key, digest)) = receipt {
        db.execute("INSERT INTO capsule_receipts VALUES(?1,?2,?3,?4)", params![u.id,key,digest,id])?;
    }
    let seq = if let Some(ref target) = to_user {
        push_event(&db, target, &u.id, "capsule", &id, &format!("#H-{no} 来自 {} 的接力", u.display_name), title)?
    } else {
        None
    };
    let c = db.query_row(&format!("{CAPSULE_SELECT} WHERE c.id=?1"), [&id], capsule_row)?;
    db.commit()?;
    if let (Some(target), Some(seq)) = (to_user.as_deref(), seq) {
        hub.stream.notify_user_event(target, seq);
    } else {
        hub.stream.notify_capsule_project(&resolved_project_id, Some(format!("#H-{no}")), now, &u.id);
    }
    Ok(Json(json!({
        "capsule": c,
        "short_code": format!("#H-{no}"),
        "trim_notices": trim_notices,
    })))
}

#[derive(Deserialize, Default)]
struct CapsuleDetailQuery {
    #[serde(default, deserialize_with = "de_opt_bool")]
    include_legacy: Option<bool>,
}

fn load_capsule_opts(db: &Connection, id: &str, user: &User, include_legacy: bool) -> Result<Value, ApiError> {
    let c = db
        .query_row(&format!("{CAPSULE_SELECT} WHERE c.id=?1"), [id], |r| capsule_row_with_legacy(r, include_legacy))
        .optional()?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "胶囊不存在".into()))?;
    let has_project = c["project_id"].as_str().is_some_and(|s| !s.is_empty());
    let is_unclaimed_shared = c["to_user"].is_null()
        && (c["status"] == "pool" || (c["status"] == "cancelled" && has_project));
    let is_party = c["from_user"] == user.id.as_str() || c["to_user"] == user.id.as_str();
    let is_bound_feishu_reporter = !is_party
        && c["from_user"] == "feishu-sync"
        && {
            let meta_row: Option<(Option<String>, Option<String>)> = db
                .query_row(
                    "SELECT source_meta_json, reporter_open_id FROM capsules WHERE id=?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .ok()
                .flatten();
            let (sm, rep_oid) = meta_row.unwrap_or((None, None));
            is_capsule_reporter_in_db(db, &user.id, id, "feishu-sync", sm.as_deref(), rep_oid.as_deref())
        };
    if !is_unclaimed_shared && !is_party && !is_bound_feishu_reporter {
        return Err(ApiError(StatusCode::FORBIDDEN, "无权查看".into()));
    }
    if let Some(pid) = c["project_id"].as_str().filter(|s| !s.is_empty())
        && !projects::can_access_project(db, &user.id, pid)?
    {
        return Err(ApiError(StatusCode::FORBIDDEN, "你已不在该项目成员中，无权访问该项目胶囊".into()));
    }
    Ok(c)
}

fn load_capsule(db: &Connection, id: &str, user: &User) -> Result<Value, ApiError> {
    load_capsule_opts(db, id, user, false)
}

/// 协作单的父子胶囊对有项目权限的成员都可见，便于互相了解进度；其余胶囊与 `load_capsule` 相同。
/// 附件与未推送 Patch 不走这里，仍只限收发双方。
fn load_capsule_shared(db: &Connection, id: &str, user: &User, include_legacy: bool) -> Result<Value, ApiError> {
    if collab::is_collab(db, id)? {
        let c = db.query_row(&format!("{CAPSULE_SELECT} WHERE c.id=?1"), [id], |r| capsule_row_with_legacy(r, include_legacy))?;
        if projects::can_access_project(db, &user.id, c["project_id"].as_str().unwrap_or_default())? {
            return Ok(c);
        }
        return Err(ApiError(StatusCode::FORBIDDEN, "你已不在该项目成员中，无权访问该项目胶囊".into()));
    }
    load_capsule_opts(db, id, user, include_legacy)
}

async fn get_capsule(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<CapsuleDetailQuery>,
) -> ApiResult {
    let u = hub.auth(&headers)?;
    let db = hub.db();
    let mut c = load_capsule_shared(&db, &id, &u, q.include_legacy.unwrap_or(false))?;
    attach_capsule_permissions(&db, &u, &mut c);
    let mut st = db.prepare(
        "SELECT e.id,
                COALESCE(NULLIF(e.actor_name, ''), CASE WHEN e.user_id='feishu-sync' THEN '飞书源同步' ELSE COALESCE(u.display_name,'已注销成员') END),
                e.kind,e.body,e.created_at,s.no,s.title
         FROM capsule_events e LEFT JOIN users u ON u.id=e.user_id LEFT JOIN capsules s ON s.id=e.capsule_id AND s.parent_id=?1
         WHERE e.capsule_id=?1 OR e.capsule_id IN (SELECT id FROM capsules WHERE parent_id=?1) ORDER BY e.created_at",
    )?;
    let events: Vec<Value> = st
        .query_map([&id], |r| {
            Ok(json!({"id": r.get::<_, String>(0)?, "user_name": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?, "body": r.get::<_, String>(3)?, "created_at": r.get::<_, i64>(4)?,
                "subtask_no": r.get::<_, Option<i64>>(5)?, "subtask_title": r.get::<_, Option<String>>(6)?}))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({"capsule": c, "events": events})))
}

#[derive(Deserialize)]
struct ClaimBySourceReq {
    project_id: String,
    #[serde(default)]
    source_ref: Option<String>,
    #[serde(default)]
    record_id: Option<String>,
    #[serde(default)]
    comment_id: Option<String>,
    #[serde(default)]
    table_id: Option<String>,
}

/// 桌面端从个人「飞书文档」页转为任务时，自动按飞书源标识联动认领/接手同项目的团队胶囊并触发飞书原表回写（修复 Opus C6 / A3）。
async fn claim_capsule_by_source(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<ClaimBySourceReq>,
) -> ApiResult {
    let pid = req.project_id.trim();
    if pid.is_empty() {
        return Err(bad("缺少项目 ID"));
    }
    let src_ref = req.source_ref.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let rec_id = req.record_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let cmt_id = req.comment_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let tbl_id = req.table_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if src_ref.is_none() && rec_id.is_none() && cmt_id.is_none() {
        return Err(bad("缺少飞书源标识（source_ref / record_id / comment_id）"));
    }

    let matched: Option<(String, String, Option<String>)> = {
        let db = hub.db();
        let u = hub.auth_db(&db, &headers)?;
        if !projects::can_access_project(&db, &u.id, pid)? {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权访问该项目胶囊".into()));
        }
        let mut st = db.prepare(
            "SELECT id, status, to_user, source_ref, source_meta_json
             FROM capsules
             WHERE project_id=?1 AND status IN ('pool','open','accepted','tracking')
             ORDER BY updated_at DESC",
        )?;
        let rows: Vec<(String, String, Option<String>, Option<String>, Option<String>)> = st
            .query_map([pid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .filter_map(Result::ok)
            .collect();
        rows.into_iter()
            .find(|(_, _, _, sref, smeta_raw)| {
                if let (Some(want), Some(have)) = (src_ref, sref.as_deref())
                    && have == want
                {
                    return true;
                }
                let meta = smeta_raw
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok());
                if let Some(want_rec) = rec_id {
                    let meta_rec = meta.as_ref().and_then(|v| v.get("record_id")).and_then(Value::as_str);
                    let meta_tbl = meta.as_ref().and_then(|v| v.get("table_id")).and_then(Value::as_str);
                    let tbl_ok = tbl_id.is_none() || meta_tbl.is_none() || meta_tbl == tbl_id;
                    if tbl_ok && (meta_rec == Some(want_rec) || sref.as_deref().is_some_and(|s| s.ends_with(&format!(":{want_rec}")))) {
                        return true;
                    }
                }
                if let Some(want_cmt) = cmt_id {
                    let meta_cmt = meta.as_ref().and_then(|v| v.get("comment_id")).and_then(Value::as_str);
                    if meta_cmt == Some(want_cmt) || sref.as_deref().is_some_and(|s| s.ends_with(&format!(":comment:{want_cmt}"))) {
                        return true;
                    }
                }
                false
            })
            .map(|(cid, st, to_u, _, _)| (cid, st, to_u))
    };

    let Some((cap_id, cur_status, cur_to)) = matched else {
        return Ok(Json(json!({ "ok": true, "matched": false })));
    };
    let me = hub.auth(&headers)?;
    // 命中协作单时转到本人的子任务；没有本人的子任务则只告知需求单，不代为认领
    let (cap_id, cur_status, cur_to) = if cur_status == "tracking" {
        let db = hub.db();
        let mine: Option<(String, String, Option<String>)> = db
            .query_row(
                "SELECT c.id,c.status,c.to_user FROM capsules c
                 WHERE c.parent_id=?1 AND ((c.to_user=?2 AND c.status IN ('open','accepted'))
                    OR (c.status='pool' AND c.intended_assignee_open_id=(SELECT open_id FROM feishu_member_bindings WHERE user_id=?2)))
                 ORDER BY c.subtask_seq LIMIT 1",
                params![cap_id, me.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        match mine {
            Some(row) => row,
            None => {
                let (no, title): (i64, String) =
                    db.query_row("SELECT no,title FROM capsules WHERE id=?1", [&cap_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
                return Ok(Json(json!({
                    "ok": true, "matched": false,
                    "collab": {"id": cap_id, "no": no, "title": title, "subtasks": collab::subtasks_json(&db, &cap_id)?},
                })));
            }
        }
    } else {
        (cap_id, cur_status, cur_to)
    };
    match cur_status.as_str() {
        "pool" => {
            let Json(mut res) = claim_capsule(State(hub), headers, Path(cap_id)).await?;
            if let Some(obj) = res.as_object_mut() {
                obj.insert("matched".into(), json!(true));
                obj.insert("claimed".into(), json!(true));
            }
            Ok(Json(res))
        }
        "open" if cur_to.as_deref() == Some(me.id.as_str()) => {
            let Json(wb_res) = capsule_status(
                State(hub.clone()),
                headers,
                Path(cap_id.clone()),
                Json(StatusReq { status: "accepted".into(), note: None }),
            )
            .await?;
            let c = {
                let db = hub.db();
                db.query_row(&format!("{CAPSULE_SELECT} WHERE c.id=?1"), [&cap_id], capsule_row)?
            };
            Ok(Json(json!({
                "ok": true,
                "matched": true,
                "claimed": true,
                "capsule": c,
                "writeback": wb_res["writeback"],
            })))
        }
        "accepted" if cur_to.as_deref() == Some(me.id.as_str()) => {
            let c = {
                let db = hub.db();
                db.query_row(&format!("{CAPSULE_SELECT} WHERE c.id=?1"), [&cap_id], capsule_row)?
            };
            Ok(Json(json!({
                "ok": true,
                "matched": true,
                "claimed": false,
                "already_mine": true,
                "capsule": c,
            })))
        }
        _ => Err(ApiError(
            StatusCode::CONFLICT,
            "该飞书事项已由其他成员认领或处理中，请刷新待认领池后再操作".into(),
        )),
    }
}

/// 原子认领项目待认领池事项（SQLite IMMEDIATE 事务防并发双抢，败者严格返回 409 CONFLICT）。
async fn claim_capsule(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let (user, project_id, capsule, source_meta, notify_owner, card_rev_opt) = {
        let mut conn = hub.db();
        let db = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let u = hub.auth_db(&db, &headers)?;
        let meta: Option<(Option<String>, String, Option<String>)> = db
            .query_row(
                "SELECT project_id, status, to_user FROM capsules WHERE id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((project_id, _status, _to_user)) = meta else {
            return Err(ApiError(StatusCode::NOT_FOUND, "胶囊不存在".into()));
        };
        if let Some(ref pid) = project_id
            && !projects::can_access_project(&db, &u.id, pid)?
        {
            let _ = audit::log(
                &db,
                &u,
                "capsule.claim_denied",
                ("capsule", &id),
                Some(pid),
                json!({ "via": "api", "actor_role": u.role, "reason": "不在该项目成员中" }),
            );
            db.commit()?;
            return Err(ApiError(StatusCode::FORBIDDEN, "无权认领该项目待认领池事项".into()));
        }
        if collab::is_parent(&db, &id)? {
            return Err(ApiError(StatusCode::CONFLICT, "需求单由多个子任务组成，请认领其中的子任务".into()));
        }
        if let Some((oid, name)) = collab::reserved_for(&db, &id)? {
            let mine: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM feishu_member_bindings WHERE user_id=?1 AND open_id=?2)",
                params![u.id, oid],
                |r| r.get(0),
            )?;
            if !mine {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    format!("已预留给 {}，请先由提单人或项目维护者退回待认领池", if name.is_empty() { "指定成员" } else { &name }),
                ));
            }
        }
        let now = now_ms();
        let changed = db.execute(
            "UPDATE capsules SET to_user=?1, status='accepted', claimed_at=?2, updated_at=?2
             WHERE id=?3 AND status='pool' AND to_user IS NULL",
            params![u.id, now, id],
        )?;
        if changed == 0 {
            return Err(ApiError(StatusCode::CONFLICT, "该事项已被他人认领或不再处于待认领池".into()));
        }
        db.execute(
            "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,created_at) VALUES (?1,?2,?3,'status','已从待认领池认领',?4,?5)",
            params![new_id(), id, u.id, u.display_name, now],
        )?;
        let claimer_open_id: Option<String> = db
            .query_row(
                "SELECT open_id FROM feishu_member_bindings WHERE user_id=?1",
                [&u.id],
                |r| r.get(0),
            )
            .optional()?;
        let _ = feishu_sync::enqueue_writeback_in_tx_with_lease(
            &db,
            &id,
            "claim",
            json!({
                "assignee_open_id": claimer_open_id.unwrap_or_default(),
                "assignee_name": u.display_name,
            }),
            15_000,
        )?;
        let card_rev_opt = advance_feishu_capsule_card_in_tx(&db, &id, "claimed_idle", now)?;
        let c = db.query_row(&format!("{CAPSULE_SELECT} WHERE c.id=?1"), [&id], capsule_row)?;
        let sm = c["source_meta"].clone();
        let from_user = c["from_user"].as_str().unwrap_or("").to_string();
        let cap_title = c["title"].as_str().unwrap_or("");
        let cap_no = c["no"].as_i64().unwrap_or(0);
        let notify_owner = push_event(
            &db,
            &from_user,
            &u.id,
            "capsule_status",
            &id,
            &format!("#H-{cap_no} 已被认领"),
            &format!("{} 认领了：{}", u.display_name, cap_title),
        )?
        .map(|seq| (from_user, seq));
        db.commit()?;
        (u, project_id, c, sm, notify_owner, card_rev_opt)
    };

    if let Some((owner_id, seq)) = notify_owner {
        hub.stream.notify_user_event(&owner_id, seq);
    }
    if let Some(pid) = project_id {
        hub.stream.notify_projects(vec![pid], "capsules.updated", &user.id);
    }
    if let Some(rev) = card_rev_opt {
        feishu_bot::spawn_sync_capsule_card_update(hub.clone(), id.clone(), rev);
    }
    if capsule["parent_id"].is_string() {
        hub.notify_writeback();
    }
    let writeback = feishu_sync::maybe_writeback_claim(&hub, &id, &source_meta, &user.id, &user.display_name).await;
    if writeback.get("ok").and_then(Value::as_bool) == Some(true) {
        let _ = hub.db().execute(
            "DELETE FROM adapter_outbox WHERE capsule_id=?1 AND stage='claim'",
            [&id],
        );
    } else if writeback.get("attempted").and_then(Value::as_bool) == Some(true) {
        let err_msg = writeback
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("回写多维表认领状态失败");
        if feishu_sync::finalize_sync_writeback_failure(&hub, &id, "claim", err_msg) {
            hub.notify_writeback();
        }
    }
    Ok(Json(json!({"ok": true, "capsule": capsule, "writeback": writeback})))
}

/// 桌面端将已认领/待接收的胶囊释放回项目待认领池，同时中止关联未完分析派活、异步原位刷卡并入队多维表清空负责人回写。
async fn release_capsule(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let (actor_id, capsule, after, enqueued_wb) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let u = hub.auth_db(&tx, &headers)?;
        let row: Option<(i64, String, Option<String>, String, Option<String>, String)> = tx
            .query_row(
                "SELECT no, from_user, to_user, status, project_id, title FROM capsules WHERE id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        let Some((cap_no, _from_user, to_user, status, project_id, _title)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "胶囊不存在".into()));
        };
        let Some(ref pid) = project_id else {
            return Err(bad("该胶囊未关联团队项目，无法释放回待认领池"));
        };
        // 未接手的子任务（含预留给未绑定成员的）也可由提单人或本人退回，改为公开认领
        let mut sub = json!({"id": id});
        collab::decorate_json(&tx, &u, &mut sub)?;
        let sub_release = sub["can_release"] == json!(true);
        if !matches!(status.as_str(), "open" | "accepted") && !sub_release {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "仅待接收或处理中的胶囊可释放回待认领池".into(),
            ));
        }
        let is_holder = to_user.as_deref() == Some(u.id.as_str());
        let can_manage = projects::can_manage_project(&tx, &u, pid)?;
        if !is_holder && !can_manage && !sub_release {
            let _ = audit::log(
                &tx,
                &u,
                "capsule.release_denied",
                ("capsule", &id),
                Some(pid),
                json!({ "no": cap_no, "status": status, "via": "api", "actor_role": u.role }),
            );
            tx.commit()?;
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "仅当前认领/接收人、项目维护者或团队管理员可释放回待认领池".into(),
            ));
        }

        let mut after = handover::After::default();
        handover::return_to_pool(&tx, &u, &id, "已释放回待认领池", now_ms(), &mut after)?;
        let enqueued_wb = after.writeback;
        let _ = audit::log(
            &tx,
            &u,
            "capsule.release",
            ("capsule", &id),
            Some(pid),
            json!({ "no": cap_no, "prev_status": status, "via": "api" }),
        );
        let c = tx.query_row(&format!("{CAPSULE_SELECT} WHERE c.id=?1"), [&id], capsule_row)?;
        tx.commit()?;
        (u.id, c, after, enqueued_wb)
    };
    after.run(&hub, &actor_id);
    Ok(Json(json!({ "ok": true, "capsule": capsule, "writeback_queued": enqueued_wb })))
}

/// 在事务内推进飞书主控卡阶段、递增 `card_revision` 并按目标阶段签发新按钮令牌。
fn advance_feishu_capsule_card_in_tx(
    tx: &rusqlite::Transaction<'_>,
    capsule_id: &str,
    target_stage: &str,
    now: i64,
) -> rusqlite::Result<Option<i64>> {
    let cur_rev: Option<i64> = tx
        .query_row(
            "SELECT card_revision FROM feishu_capsule_cards WHERE capsule_id=?1",
            [capsule_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(rev) = cur_rev else {
        return Ok(None);
    };
    let next_rev = rev + 1;
    tx.execute(
        "UPDATE feishu_capsule_card_tokens
         SET consumed_at=?1
         WHERE capsule_id=?2 AND consumed_at IS NULL",
        params![now, capsule_id],
    )?;
    if target_stage == "pool" {
        tx.execute(
            "UPDATE feishu_capsule_cards
             SET card_stage='pool', card_revision=?1, intended_assignee_open_id=NULL,
                 intended_assignee_name=NULL, active_dispatch_id=NULL, updated_at=?2
             WHERE capsule_id=?3",
            params![next_rev, now, capsule_id],
        )?;
        let _ = feishu_bot::issue_capsule_card_tokens_in_tx(
            tx,
            capsule_id,
            next_rev,
            &["claim_analyze", "claim_only", "cancel_intake"],
        )?;
    } else if target_stage == "claimed_idle" {
        tx.execute(
            "UPDATE feishu_capsule_cards
             SET card_stage='claimed_idle', card_revision=?1, active_dispatch_id=NULL, updated_at=?2
             WHERE capsule_id=?3",
            params![next_rev, now, capsule_id],
        )?;
        let _ = feishu_bot::issue_capsule_card_tokens_in_tx(
            tx,
            capsule_id,
            next_rev,
            &["start_analyze", "return_pool", "cancel_intake"],
        )?;
    } else {
        tx.execute(
            "UPDATE feishu_capsule_cards
             SET card_stage=?1, card_revision=?2, active_dispatch_id=NULL, updated_at=?3
             WHERE capsule_id=?4",
            params![target_stage, next_rev, now, capsule_id],
        )?;
    }
    Ok(Some(next_rev))
}

/// 删除待认领池中未被认领的胶囊任务：仅发起者或团队管理员可删，已认领任务禁止直接删除（需先释放）。
/// 飞书源池项改走软取消（status='cancelled'）+ 回写多维表“已取消”+ 原位灰卡，彻底消灭 2 分钟轮询“僵尸复活”。
async fn delete_capsule(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let (actor_id, project_id, cap_no, soft_cancelled, card_rev_opt, enqueued_wb) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let u = hub.auth_db(&tx, &headers)?;
        #[allow(clippy::type_complexity)]
        let row: Option<(i64, String, Option<String>, String, Option<String>, Option<String>, String, Option<String>)> = tx
            .query_row(
                "SELECT no, from_user, to_user, status, project_id, source_meta_json, source_kind, source_ref
                 FROM capsules WHERE id=?1",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
            )
            .optional()?;
        let Some((no, from_user, to_user, status, project_id, source_meta_json, source_kind, source_ref)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "胶囊不存在".into()));
        };
        if u.role != "admin"
            && let Some(ref pid) = project_id
            && !projects::can_access_project(&tx, &u.id, pid)?
        {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权访问该项目待认领池".into()));
        }
        let is_admin = u.role == "admin";
        let is_initiator = from_user == u.id || {
            source_meta_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .and_then(|v| v.get("reporter_open_id").and_then(Value::as_str).map(str::to_string))
                .is_some_and(|rep_oid| {
                    tx.query_row(
                        "SELECT open_id FROM feishu_member_bindings WHERE user_id=?1",
                        [&u.id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .ok()
                    .flatten()
                    .as_deref()
                        == Some(rep_oid.as_str())
                })
        };
        if !is_admin && !is_initiator {
            let _ = audit::log(
                &tx,
                &u,
                "capsule.delete_denied",
                ("capsule", &id),
                project_id.as_deref(),
                json!({ "no": no, "status": status, "via": "api", "actor_role": u.role }),
            );
            tx.commit()?;
            return Err(ApiError(StatusCode::FORBIDDEN, "仅发起者或团队管理员可删除待认领任务".into()));
        }
        if status != "pool" || to_user.is_some() {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "该任务已被认领或不再处于待认领状态，不可直接删除（如需删除请先释放回待认领池）".into(),
            ));
        }

        let is_feishu_sourced = source_kind == collab::SUBTASK_KIND
            || (source_kind != "manual" && source_ref.as_deref().is_some_and(|s| !s.is_empty()));
        let now = now_ms();
        let (soft, card_rev, enqueued) = if is_feishu_sourced {
            let changed = tx.execute(
                "UPDATE capsules SET status='cancelled', updated_at=?1 WHERE id=?2 AND status='pool' AND to_user IS NULL",
                params![now, id],
            )?;
            if changed == 0 {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    "该任务刚刚已被他人认领或取消，请刷新列表".into(),
                ));
            }
            tx.execute(
                "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,created_at)
                 VALUES (?1,?2,?3,'status','cancelled',?4,?5)",
                params![new_id(), id, u.id, u.display_name, now],
            )?;
            tx.execute(
                "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,created_at)
                 VALUES (?1,?2,?3,'comment','已在桌面端取消该飞书源待认领任务',?4,?5)",
                params![new_id(), id, u.id, u.display_name, now],
            )?;
            let rev = advance_feishu_capsule_card_in_tx(&tx, &id, "cancelled", now)?;
            let _ = tx.execute(
                "UPDATE feishu_capsule_cards SET cancelled_by_name=?1 WHERE capsule_id=?2",
                params![u.display_name, id],
            );
            let _ = tx.execute(
                "UPDATE feishu_dispatches SET status='cancelled', updated_at=?1
                 WHERE capsule_id=?2 AND status IN ('queued','running','awaiting_confirm')",
                params![now, id],
            );
            let wb = feishu_sync::enqueue_writeback_in_tx(
                &tx,
                &id,
                "cancel",
                json!({ "actor_name": u.display_name }),
            )?;
            let _ = attachment_store::cleanup_capsule_attachments(&tx, hub.objects_dir.as_deref(), &id);
            (true, rev, wb)
        } else {
            tx.execute("DELETE FROM capsule_events WHERE capsule_id=?1", [&id])?;
            tx.execute("UPDATE feishu_dispatches SET capsule_id=NULL WHERE capsule_id=?1", [&id])?;
            let _ = attachment_store::cleanup_capsule_attachments(&tx, hub.objects_dir.as_deref(), &id);
            let deleted = tx.execute(
                "DELETE FROM capsules WHERE id=?1 AND status='pool' AND to_user IS NULL",
                [&id],
            )?;
            if deleted == 0 {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    "该任务刚刚已被他人认领或删除，请刷新列表".into(),
                ));
            }
            (false, None, false)
        };
        let _ = audit::log(
            &tx,
            &u,
            "capsule.delete",
            ("capsule", &id),
            project_id.as_deref(),
            json!({ "no": no, "soft_cancelled": soft, "via": "api" }),
        );
        tx.commit()?;
        (u.id, project_id, no, soft, card_rev, enqueued)
    };

    if let Some(pid) = project_id {
        hub.stream.notify_capsule_project(&pid, Some(format!("#H-{cap_no}")), now_ms(), &actor_id);
    }
    if enqueued_wb {
        hub.notify_writeback();
    }
    if let Some(rev) = card_rev_opt {
        feishu_bot::spawn_sync_capsule_card_update(hub.clone(), id.clone(), rev);
    }
    Ok(Json(json!({ "ok": true, "deleted_id": id, "no": cap_no, "soft_cancelled": soft_cancelled })))
}

/// 判断当前用户是否为胶囊提单人（含直接发起 `from_user` 或已绑定飞书 `open_id` 匹配原飞书提单人）。
fn is_capsule_reporter_in_db(
    db: &Connection,
    user_id: &str,
    capsule_id: &str,
    from_user: &str,
    source_meta_json: Option<&str>,
    reporter_open_id: Option<&str>,
) -> bool {
    if from_user == user_id {
        return true;
    }
    let my_open_id: Option<String> = db
        .query_row(
            "SELECT open_id FROM feishu_member_bindings WHERE user_id=?1",
            [user_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    let Some(my_oid) = my_open_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    if reporter_open_id.map(str::trim) == Some(my_oid) {
        return true;
    }
    if source_meta_json
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .is_some_and(|v| {
            v.get("reporter_open_id").and_then(Value::as_str) == Some(my_oid)
                || v.get("sender_open_id").and_then(Value::as_str) == Some(my_oid)
        })
    {
        return true;
    }
    let card_rep: Option<String> = db
        .query_row(
            "SELECT reporter_open_id FROM feishu_capsule_cards WHERE capsule_id=?1",
            [capsule_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    card_rep.as_deref().map(str::trim) == Some(my_oid)
}

/// 严格校验取消/停止胶囊权限：
/// - 已认领/待接收胶囊（`open` / `accepted`）：仅认领人（`to_user`）、提单人或团队管理员（`role == "admin"`）允许；
/// - 待认领池胶囊（`pool`）：仅提单人或团队管理员允许；
/// 普通项目成员与项目维护者（非管理员、非认领人、非提单人）一律拒绝。
fn evaluate_capsule_cancel_permission(
    db: &Connection,
    user: &User,
    capsule_id: &str,
    from_user: &str,
    to_user: Option<&str>,
    status: &str,
    source_meta_json: Option<&str>,
    reporter_open_id: Option<&str>,
) -> (bool, &'static str) {
    let is_claimer = to_user == Some(user.id.as_str());
    let is_reporter = is_capsule_reporter_in_db(db, &user.id, capsule_id, from_user, source_meta_json, reporter_open_id);
    let is_admin = user.role == "admin";
    // 协作单的子任务负责人只能释放，否则会少一份交付而需求照样完成
    let allowed = if status == "pool" || collab::is_collab(db, capsule_id).unwrap_or(true) {
        is_reporter || is_admin
    } else {
        is_claimer || is_reporter || is_admin
    };
    let role_label = if is_claimer {
        "认领人"
    } else if is_reporter {
        "提单人"
    } else if is_admin {
        "管理员"
    } else {
        "无权成员"
    };
    (allowed, role_label)
}

fn attach_capsule_permissions(db: &Connection, user: &User, cap: &mut Value) {
    let Some(obj) = cap.as_object_mut() else {
        return;
    };
    let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
    let from_user = obj.get("from_user").and_then(Value::as_str).unwrap_or("");
    let to_user = obj.get("to_user").and_then(Value::as_str);
    let status = obj.get("status").and_then(Value::as_str).unwrap_or("");
    let active = matches!(status, "pool" | "open" | "accepted" | "tracking");
    let can_cancel = if !active || id.is_empty() {
        false
    } else {
        let meta_row: Option<(Option<String>, Option<String>)> = db
            .query_row(
                "SELECT source_meta_json, reporter_open_id FROM capsules WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
        let (sm, rep_oid) = meta_row.unwrap_or((None, None));
        evaluate_capsule_cancel_permission(
            db,
            user,
            id,
            from_user,
            to_user,
            status,
            sm.as_deref(),
            rep_oid.as_deref(),
        )
        .0
    };
    obj.insert("can_cancel".into(), json!(can_cancel));
    if let Err(e) = collab::decorate_json(db, user, cap) {
        eprintln!("[devpulse-hub] 读取协作单信息失败：{e}");
    }
}

#[derive(Deserialize, Default)]
struct CancelCapsuleReq {
    #[serde(default)]
    reason: Option<String>,
}

/// 取消/停止协作胶囊（含已认领胶囊）：严格仅限认领人、提单人或管理员，越权尝试拒绝（403）并强制写入审计日志。
async fn cancel_capsule(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
    req: Option<Json<CancelCapsuleReq>>,
) -> ApiResult {
    let reason = req
        .and_then(|Json(r)| r.reason)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    cancel_capsule_inner(&hub, &headers, &id, reason, "api").await
}

async fn cancel_capsule_inner(
    hub: &Hub,
    headers: &HeaderMap,
    id: &str,
    reason: Option<String>,
    via: &str,
) -> ApiResult {
    let (actor_id, project_id, cap_no, capsule, user_notes, card_rev_opt, enqueued_wb, after) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let u = hub.auth_db(&tx, headers)?;
        #[allow(clippy::type_complexity)]
        let row: Option<(
            i64,
            String,
            Option<String>,
            String,
            Option<String>,
            String,
            Option<String>,
            Option<String>,
        )> = tx
            .query_row(
                "SELECT no, from_user, to_user, status, project_id, title, source_meta_json, reporter_open_id
                 FROM capsules WHERE id=?1",
                [id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                },
            )
            .optional()?;
        let Some((cap_no, from_user, to_user, status, project_id, cap_title, source_meta_json, reporter_open_id)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "胶囊不存在".into()));
        };

        let (allowed, role_label) = evaluate_capsule_cancel_permission(
            &tx,
            &u,
            id,
            &from_user,
            to_user.as_deref(),
            &status,
            source_meta_json.as_deref(),
            reporter_open_id.as_deref(),
        );
        if !allowed {
            let _ = audit::log(
                &tx,
                &u,
                "capsule.cancel_denied",
                ("capsule", id),
                project_id.as_deref(),
                json!({
                    "no": cap_no,
                    "status": status,
                    "via": via,
                    "actor_role": u.role,
                    "reason": "仅认领人、提单人或管理员可取消/停止",
                }),
            );
            let denied = if collab::is_collab(&tx, id)? {
                "仅提单人或管理员可取消；子任务负责人请使用释放"
            } else {
                "仅认领人、提单人或管理员可取消/停止该胶囊"
            };
            tx.commit()?;
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                denied.into(),
            ));
        }

        if status == "tracking" {
            let notes = collab::cancel_whole(&tx, id, &u.id, &u.display_name, None)?;
            if let Some(r) = reason.as_deref() {
                tx.execute(
                    "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,created_at) VALUES (?1,?2,?3,'comment',?4,?5,?6)",
                    params![new_id(), id, u.id, format!("取消原因：{r}"), u.display_name, now_ms()],
                )?;
            }
            audit::log(&tx, &u, "capsule.collab_cancel", ("capsule", id), project_id.as_deref(), json!({"no": cap_no, "via": via}))?;
            let mut c = tx.query_row(&format!("{CAPSULE_SELECT} WHERE c.id=?1"), [id], capsule_row)?;
            attach_capsule_permissions(&tx, &u, &mut c);
            tx.commit()?;
            drop(conn);
            for (uid, seq) in notes {
                hub.stream.notify_user_event(&uid, seq);
            }
            if let Some(pid) = project_id {
                hub.stream.notify_capsule_project(&pid, Some(format!("#H-{cap_no}")), now_ms(), &u.id);
            }
            hub.notify_writeback();
            return Ok(Json(json!({ "ok": true, "capsule": c, "writeback_queued": true })));
        }
        if !matches!(status.as_str(), "pool" | "open" | "accepted") {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "该胶囊已结束，不可取消或停止".into(),
            ));
        }

        let now = now_ms();
        let changed = tx.execute(
            "UPDATE capsules SET status='cancelled', updated_at=?1 WHERE id=?2 AND status IN ('pool','open','accepted')",
            params![now, id],
        )?;
        if changed == 0 {
            return Err(ApiError(StatusCode::CONFLICT, "胶囊状态已变更，请刷新后重试".into()));
        }
        tx.execute(
            "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,created_at)
             VALUES (?1,?2,?3,'status','cancelled',?4,?5)",
            params![new_id(), id, u.id, u.display_name, now],
        )?;
        let comment_text = match reason.as_deref() {
            Some(r) => format!("已由{role_label}取消/停止：{r}"),
            None => format!("已由{role_label}取消/停止该胶囊"),
        };
        tx.execute(
            "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,created_at)
             VALUES (?1,?2,?3,'comment',?4,?5,?6)",
            params![new_id(), id, u.id, comment_text, u.display_name, now],
        )?;

        // 同步中止关联的未决飞书分析/执行派活，向执行人桌面端下发 cancel 决定
        let mut after = handover::After::default();
        handover::cancel_capsule_dispatches(&tx, &u.id, id, "已取消/停止", now, &mut after)?;
        let mut user_notes: Vec<(String, i64)> = Vec::new();

        // 通知胶囊收发另一方状态变更
        for target in [to_user.as_deref(), Some(from_user.as_str())].into_iter().flatten() {
            if target != u.id
                && let Some(seq) = push_event(
                    &tx,
                    target,
                    &u.id,
                    "capsule_status",
                    id,
                    &format!("#H-{cap_no} 已取消/停止"),
                    &format!("{}：{}", u.display_name, cap_title),
                )?
            {
                user_notes.push((target.to_string(), seq));
            }
        }

        let _ = attachment_store::cleanup_capsule_attachments(&tx, hub.objects_dir.as_deref(), id);
        let card_rev_opt = advance_feishu_capsule_card_in_tx(&tx, id, "cancelled", now)?;
        let _ = tx.execute(
            "UPDATE feishu_capsule_cards SET cancelled_by_name=?1 WHERE capsule_id=?2",
            params![u.display_name, id],
        );
        let enqueued_wb = feishu_sync::enqueue_writeback_in_tx(
            &tx,
            id,
            "cancel",
            json!({ "actor_name": u.display_name }),
        )?;
        let mut audit_detail = json!({
            "no": cap_no,
            "prev_status": status,
            "via": via,
            "role_label": role_label,
        });
        if let Some(ref r) = reason {
            audit_detail["reason"] = json!(r);
        }
        let _ = audit::log(
            &tx,
            &u,
            "capsule.cancel",
            ("capsule", id),
            project_id.as_deref(),
            audit_detail,
        );

        let mut c = tx.query_row(&format!("{CAPSULE_SELECT} WHERE c.id=?1"), [id], capsule_row)?;
        attach_capsule_permissions(&tx, &u, &mut c);
        tx.commit()?;
        (u.id, project_id, cap_no, c, user_notes, card_rev_opt, enqueued_wb, after)
    };
    after.run(hub, &actor_id);

    for (uid, seq) in user_notes {
        hub.stream.notify_user_event(&uid, seq);
    }
    if let Some(pid) = project_id {
        hub.stream
            .notify_capsule_project(&pid, Some(format!("#H-{cap_no}")), now_ms(), &actor_id);
    }
    if enqueued_wb {
        hub.notify_writeback();
    }
    if let Some(rev) = card_rev_opt {
        feishu_bot::spawn_sync_capsule_card_update(hub.clone(), id.to_string(), rev);
    }
    Ok(Json(json!({ "ok": true, "capsule": capsule, "writeback_queued": enqueued_wb })))
}

#[derive(Deserialize)]
struct StatusReq {
    status: String,
    #[serde(default)]
    note: Option<String>,
}

async fn capsule_status(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<StatusReq>) -> ApiResult {
    let note = req.note.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    if req.status == "cancelled" {
        return cancel_capsule_inner(&hub, &headers, &id, note, "status_api").await;
    }
    let (actor_id, actor_name, other, seq, project_id, cap_no, source_meta, card_rev_opt, after) = {
        let mut conn = hub.db();
        let db = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let u = hub.auth_db(&db, &headers)?;
        if !["open", "accepted", "done", "declined"].contains(&req.status.as_str()) {
            return Err(bad("未知状态"));
        }
        let mut c = load_capsule_shared(&db, &id, &u, false)?;
        collab::decorate_json(&db, &u, &mut c)?;
        if c["is_parent"] == json!(true) {
            if req.status != "open" {
                return Err(ApiError(StatusCode::CONFLICT, "需求单在全部子任务完成后自动完成，不能直接修改状态".into()));
            }
            if c["can_reopen"] != json!(true) {
                return Err(ApiError(StatusCode::CONFLICT, "请选择要重新打开的子任务".into()));
            }
            let now = now_ms();
            let mut after = handover::After::default();
            collab::reopen_whole(&db, &u, &id, now, &mut after)?;
            db.commit()?;
            drop(conn);
            if let Some(pid) = c["project_id"].as_str() {
                hub.stream.notify_capsule_project(pid, c["no"].as_i64().map(|n| format!("#H-{n}")), now, &u.id);
            }
            after.run(&hub, &u.id);
            hub.notify_writeback();
            return Ok(Json(json!({"ok": true, "status": "tracking", "writeback": {"attempted": false}})));
        }
        let is_subtask = c["parent_id"].is_string();
        let allowed = match (c["status"].as_str(), req.status.as_str()) {
            (Some("done" | "cancelled"), "open") if is_subtask => c["can_reopen"] == json!(true),
            (Some("open"), "accepted" | "declined") | (Some("accepted"), "done") => c["to_user"] == u.id,
            (Some("done" | "declined" | "cancelled"), "open") => c["from_user"] == u.id,
            _ => false,
        };
        if !allowed {
            return Err(ApiError(StatusCode::FORBIDDEN, "当前状态或收发身份不允许此操作".into()));
        }
        let now = now_ms();
        let mut after = handover::After::default();
        // 退回与重新打开：飞书来源的单退回后进待认领池，私发单退回发起人
        let moved = match req.status.as_str() {
            "open" => Some(handover::reopen(&db, &u, &id, now, &mut after)?),
            "declined" if handover::belongs_to_pool(&db, &id)? => {
                handover::return_to_pool(&db, &u, &id, &note.clone().unwrap_or_else(|| "已退回待认领池".into()), now, &mut after)?;
                Some("pool")
            }
            "declined" => {
                handover::cancel_capsule_dispatches(&db, &u.id, &id, "已退回", now, &mut after)?;
                None
            }
            _ => None,
        };
        if let Some(final_status) = moved {
            let label = if req.status == "open" { "重新打开" } else { "已退回待认领池" };
            let mut notes = Vec::new();
            for target in [c["to_user"].as_str(), c["from_user"].as_str()].into_iter().flatten() {
                let body = format!("{}：{}", u.display_name, c["title"].as_str().unwrap_or(""));
                if let Some(seq) = push_event(&db, target, &u.id, "capsule_status", &id, &format!("#H-{} {label}", c["no"]), &body)? {
                    notes.push((target.to_string(), seq));
                }
            }
            db.commit()?;
            for (uid, seq) in notes {
                hub.stream.notify_user_event(&uid, seq);
            }
            if let Some(pid) = c["project_id"].as_str() {
                hub.stream.notify_capsule_project(pid, c["no"].as_i64().map(|n| format!("#H-{n}")), now, &u.id);
            }
            after.run(&hub, &u.id);
            return Ok(Json(json!({"ok": true, "status": final_status, "writeback": {"attempted": false}})));
        }
        db.execute("UPDATE capsules SET status=?1, updated_at=?2 WHERE id=?3", params![req.status, now, id])?;
        if matches!(req.status.as_str(), "done" | "declined") {
            let _ = attachment_store::cleanup_capsule_attachments(&db, hub.objects_dir.as_deref(), &id);
        }
        db.execute(
            "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,created_at) VALUES (?1,?2,?3,'status',?4,?5,?6)",
            params![new_id(), id, u.id, req.status, u.display_name, now],
        )?;
        if let Some(ref n) = note {
            db.execute(
                "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,created_at) VALUES (?1,?2,?3,'comment',?4,?5,?6)",
                params![new_id(), id, u.id, format!("完成说明：{n}"), u.display_name, now],
            )?;
        }
        let card_rev_opt = match req.status.as_str() {
            "accepted" => {
                let claimer_open_id: Option<String> = db
                    .query_row(
                        "SELECT open_id FROM feishu_member_bindings WHERE user_id=?1",
                        [&u.id],
                        |r| r.get(0),
                    )
                    .optional()?;
                let _ = feishu_sync::enqueue_writeback_in_tx_with_lease(
                    &db,
                    &id,
                    "claim",
                    json!({
                        "assignee_open_id": claimer_open_id.unwrap_or_default(),
                        "assignee_name": u.display_name,
                    }),
                    15_000,
                )?;
                advance_feishu_capsule_card_in_tx(&db, &id, "claimed_idle", now)?
            }
            "done" => {
                let _ = db.execute(
                    "UPDATE feishu_dispatches SET status='completed', updated_at=?1
                     WHERE capsule_id=?2 AND status IN ('queued','running','awaiting_confirm')",
                    params![now, id],
                );
                let _ = db.execute(
                    "DELETE FROM feishu_dispatch_actions WHERE dispatch_id IN (SELECT id FROM feishu_dispatches WHERE capsule_id=?1)",
                    [&id],
                );
                let _ = feishu_sync::enqueue_writeback_in_tx_with_lease(
                    &db,
                    &id,
                    "done",
                    json!({ "note": note.as_deref().unwrap_or("") }),
                    15_000,
                )?;
                advance_feishu_capsule_card_in_tx(&db, &id, "done", now)?
            }
            _ => None,
        };
        let other = if c["to_user"] == u.id.as_str() { c["from_user"].as_str() } else { c["to_user"].as_str() }.unwrap_or("").to_string();
        let label = match req.status.as_str() {
            "accepted" => "已接收",
            "done" => "已完成",
            "declined" => "已退回",
            _ => "重新打开",
        };
        let seq = push_event(&db, &other, &u.id, "capsule_status", &id, &format!("#H-{} {label}", c["no"]), &format!("{}：{}", u.display_name, c["title"].as_str().unwrap_or("")))?;
        let pid = c["project_id"].as_str().map(str::to_string);
        let cap_no = c["no"].as_i64();
        let sm = c["source_meta"].clone();
        db.commit()?;
        after.writeback |= is_subtask;
        (u.id, u.display_name, other, seq, pid, cap_no, sm, card_rev_opt, after)
    };
    after.run(&hub, &actor_id);
    if let Some(seq) = seq {
        hub.stream.notify_user_event(&other, seq);
    }
    if let Some(pid) = project_id {
        hub.stream.notify_capsule_project(&pid, cap_no.map(|n| format!("#H-{n}")), now_ms(), &actor_id);
    }
    if let Some(rev) = card_rev_opt {
        feishu_bot::spawn_sync_capsule_card_update(hub.clone(), id.clone(), rev);
    }
    let writeback = if req.status == "done" {
        let wb = feishu_sync::maybe_writeback_done(&hub, &id, &source_meta, note.as_deref()).await;
        if wb.get("ok").and_then(Value::as_bool) == Some(true) {
            let _ = hub.db().execute(
                "DELETE FROM adapter_outbox WHERE capsule_id=?1 AND stage='done'",
                [&id],
            );
        } else if wb.get("attempted").and_then(Value::as_bool) == Some(true) {
            let err_msg = wb
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("回写飞书完成状态失败");
            if feishu_sync::finalize_sync_writeback_failure(&hub, &id, "done", err_msg) {
                hub.notify_writeback();
            }
        }
        wb
    } else if req.status == "accepted" {
        let wb = feishu_sync::maybe_writeback_claim(&hub, &id, &source_meta, &actor_id, &actor_name).await;
        if wb.get("ok").and_then(Value::as_bool) == Some(true) {
            let _ = hub.db().execute(
                "DELETE FROM adapter_outbox WHERE capsule_id=?1 AND stage='claim'",
                [&id],
            );
        } else if wb.get("attempted").and_then(Value::as_bool) == Some(true) {
            let err_msg = wb
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("回写多维表认领状态失败");
            if feishu_sync::finalize_sync_writeback_failure(&hub, &id, "claim", err_msg) {
                hub.notify_writeback();
            }
        }
        wb
    } else {
        json!({"attempted": false})
    };
    Ok(Json(json!({"ok": true, "status": req.status, "writeback": writeback})))
}

/// 手动重试胶囊的飞书多维表回写；立即排队，由后台发送。
async fn retry_capsule_writeback(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let queued = {
        let db = hub.db();
        let u = hub.auth_db(&db, &headers)?;
        load_capsule_shared(&db, &id, &u, false)?;
        let target = collab::parent_of(&db, &id)?.unwrap_or_else(|| id.clone());
        feishu_sync::requeue_writebacks(&db, &target)?
    };
    if queued == 0 {
        return Err(bad("没有待回写的内容，多维表可能已是最新状态"));
    }
    hub.notify_writeback();
    Ok(Json(json!({"ok": true, "queued": queued})))
}

#[derive(Deserialize)]
struct CommentReq {
    body: String,
}

async fn capsule_comment(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<CommentReq>) -> ApiResult {
    let mut conn = hub.db();
    let db = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let u = hub.auth_db(&db, &headers)?;
    let body = req.body.trim();
    if body.is_empty() {
        return Err(bad("回复不能为空"));
    }
    let c = load_capsule_shared(&db, &id, &u, false)?;
    let now = now_ms();
    db.execute(
        "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,created_at) VALUES (?1,?2,?3,'comment',?4,?5)",
        params![new_id(), id, u.id, body, now],
    )?;
    db.execute("UPDATE capsules SET updated_at=?1 WHERE id=?2", params![now, id])?;
    let enqueued_wb = feishu_sync::enqueue_writeback_in_tx(
        &db,
        &id,
        "supplement",
        json!({ "actor_name": u.display_name, "text": body }),
    )?;
    let mut pushed = Vec::new();
    let holders = collab::open_holders(&db, &id)?;
    for target in [c["to_user"].as_str(), c["from_user"].as_str()].into_iter().flatten().chain(holders.iter().map(String::as_str)) {
        if let Some(seq) = push_event(&db, target, &u.id, "capsule_comment", &id, &format!("#H-{} 新回复", c["no"]), &format!("{}：{body}", u.display_name))? {
            pushed.push((target.to_string(), seq));
        }
    }
    db.commit()?;
    for (target, seq) in pushed {
        hub.stream.notify_user_event(&target, seq);
    }
    if enqueued_wb {
        hub.notify_writeback();
    }
    Ok(Json(json!({"ok": true, "writeback_queued": enqueued_wb})))
}

#[derive(Deserialize, Default)]
struct ActivityQuery {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    /// 范围筛选：`mine`（仅与我相关）| `all`（默认，全部授权范围，兼容旧客户端）。
    #[serde(default)]
    scope: Option<String>,
    /// 类型筛选：`all` 或逗号分隔的 `capsule`/`claim`/`intake`/`pool`/`kb`。
    #[serde(default)]
    kind: Option<String>,
    /// `tree`：同一协作需求折叠为一条；不带时按子任务逐条返回，兼容旧客户端。
    #[serde(default)]
    view: Option<String>,
}

/// 团队协作动态流：只汇总胶囊接力、待认领池认领、飞书提单与共享知识库沉淀等协作事件，
/// 严禁监控或上报任何成员的本机个人任务标题与运行状态。
async fn team_activity(State(hub): State<Hub>, headers: HeaderMap, Query(q): Query<ActivityQuery>) -> ApiResult {
    let u = hub.auth(&headers)?;
    let db = hub.db();
    let limit = q.limit.unwrap_or(60).clamp(1, 200);
    let pid_filter = q.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if let Some(pid) = pid_filter
        && !projects::can_access_project(&db, &u.id, pid)?
    {
        return Err(ApiError(StatusCode::FORBIDDEN, "无权查看该项目协作动态".into()));
    }

    let scope_mine = matches!(q.scope.as_deref().map(str::trim), Some("mine"));
    let kind_filters: Vec<String> = q
        .kind
        .as_deref()
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "all")
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let allow_kind = |k: &str| kind_filters.is_empty() || kind_filters.iter().any(|f| f == k);
    let need_capsules = kind_filters.is_empty()
        || kind_filters.iter().any(|f| matches!(f.as_str(), "capsule" | "claim" | "intake" | "pool"));
    let need_kb = allow_kind("kb");

    let my_open_id: String = db
        .query_row("SELECT open_id FROM feishu_member_bindings WHERE user_id=?1", [&u.id], |r| r.get(0))
        .optional()?
        .unwrap_or_default();

    let mut items: Vec<(i64, Value)> = Vec::new();

    // 1. 协作胶囊 / 待认领池 / 飞书提单动态（按项目权限硬隔离）
    if need_capsules {
        let cap_access = if pid_filter.is_some() {
            "c.project_id=?2"
        } else {
            "(c.project_id IS NULL AND (c.from_user=?1 OR c.to_user=?1)) OR EXISTS(SELECT 1 FROM hub_projects p WHERE p.id=c.project_id AND p.archived_at IS NULL AND (p.visibility='team' OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?1)))"
        };
        let cap_mine_clause = if scope_mine {
            " AND (c.from_user=?1 OR c.to_user=?1 OR EXISTS(SELECT 1 FROM capsules s WHERE s.parent_id=c.id AND s.to_user=?1) OR EXISTS(SELECT 1 FROM capsule_events ce WHERE ce.capsule_id=c.id AND ce.user_id=?1) OR (?4 <> '' AND (COALESCE(c.intended_assignee_open_id,'')=?4 OR COALESCE(json_extract(c.source_meta_json,'$.reporter_open_id'),'')=?4 OR COALESCE(json_extract(c.source_meta_json,'$.sender_open_id'),'')=?4)))"
        } else {
            ""
        };
        let view_clause = if q.view.as_deref() == Some("tree") { "c.parent_id IS NULL" } else { "c.is_parent=0" };
        let cap_sql = format!(
            "SELECT c.id, c.no, c.title, c.status, c.source_kind, c.project_id, hp.name,
                    CASE WHEN c.from_user='feishu-sync' THEN '飞书源同步' ELSE COALESCE(fu.display_name,'已注销成员') END,
                    CASE WHEN c.to_user IS NULL THEN NULL ELSE COALESCE(tu.display_name,'已注销成员') END,
                    c.claimed_at, c.updated_at, c.source_url,
                    c.from_user, c.to_user, c.source_meta_json, c.intended_assignee_open_id,
                    EXISTS(SELECT 1 FROM capsule_events ce WHERE ce.capsule_id=c.id AND ce.user_id=?1)
             FROM capsules c
             LEFT JOIN users fu ON fu.id=c.from_user
             LEFT JOIN users tu ON tu.id=c.to_user
             LEFT JOIN hub_projects hp ON hp.id=c.project_id
             WHERE ({cap_access}){cap_mine_clause} AND {view_clause}
             ORDER BY c.updated_at DESC LIMIT ?3"
        );
        let mut cap_st = db.prepare(&cap_sql)?;
        let cap_fetch_limit = if kind_filters.is_empty() { limit as i64 } else { (limit * 3).min(400) as i64 };
        let map_cap = |r: &rusqlite::Row| -> rusqlite::Result<(i64, Value)> {
            let id: String = r.get(0)?;
            let no: i64 = r.get(1)?;
            let title: String = r.get(2)?;
            let status: String = r.get(3)?;
            let source_kind: String = r.get(4)?;
            let project_id: Option<String> = r.get(5)?;
            let project_name: Option<String> = r.get(6)?;
            let from_name: String = r.get(7)?;
            let to_name: Option<String> = r.get(8)?;
            let claimed_at: Option<i64> = r.get(9)?;
            let updated_at: i64 = r.get(10)?;
            let source_url: Option<String> = r.get(11)?;
            let from_user: String = r.get(12)?;
            let to_user: Option<String> = r.get(13)?;
            let source_meta_json: Option<String> = r.get(14)?;
            let intended_open_id: Option<String> = r.get(15)?;
            let participated: bool = r.get(16)?;
            let kind = if status == "pool" {
                if source_kind != "manual" { "intake" } else { "pool" }
            } else if claimed_at.is_some() && status == "accepted" {
                "claim"
            } else {
                "capsule"
            };
            let (actor_id, actor_name) = match kind {
                "claim" => (
                    to_user.clone().unwrap_or_else(|| from_user.clone()),
                    to_name.clone().unwrap_or_else(|| from_name.clone()),
                ),
                _ => (from_user.clone(), from_name.clone()),
            };
            let meta_open_id_match = !my_open_id.is_empty()
                && (intended_open_id.as_deref() == Some(my_open_id.as_str())
                    || source_meta_json
                        .as_deref()
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                        .is_some_and(|v| {
                            v.get("reporter_open_id").and_then(Value::as_str) == Some(my_open_id.as_str())
                                || v.get("sender_open_id").and_then(Value::as_str) == Some(my_open_id.as_str())
                        }));
            let related_to_me =
                from_user == u.id || to_user.as_deref() == Some(u.id.as_str()) || participated || meta_open_id_match;
            let summary = match status.as_str() {
                "pool" => "进入待认领池".to_string(),
                "open" => format!("指派给 {}", to_name.as_deref().unwrap_or("成员")),
                "accepted" if claimed_at.is_some() => format!("{} 已认领处理", to_name.as_deref().unwrap_or("成员")),
                "accepted" => format!("{} 已接收处理", to_name.as_deref().unwrap_or("成员")),
                "done" => format!("{} 已完成", to_name.as_deref().unwrap_or("成员")),
                "declined" => format!("{} 已退回", to_name.as_deref().unwrap_or("成员")),
                "cancelled" => "已停止 / 取消".to_string(),
                _ => status.clone(),
            };
            Ok((
                updated_at,
                json!({
                    "id": format!("cap:{id}"),
                    "kind": kind,
                    "ref_id": id,
                    "badge": format!("#H-{no}"),
                    "title": title,
                    "summary": summary,
                    "status": status,
                    "source_kind": source_kind,
                    "actor_id": actor_id,
                    "actor_name": actor_name,
                    "from_user": from_user,
                    "to_user": to_user,
                    "related_to_me": related_to_me,
                    "project_id": project_id,
                    "project_name": project_name,
                    "source_url": source_url,
                    "at": updated_at,
                }),
            ))
        };
        let pid_arg = pid_filter.unwrap_or("");
        let rows = if scope_mine {
            cap_st.query_map(params![u.id, pid_arg, cap_fetch_limit, my_open_id], map_cap)?
        } else {
            cap_st.query_map(params![u.id, pid_arg, cap_fetch_limit], map_cap)?
        };
        for (at, mut v) in rows.flatten() {
            if v["status"] == "tracking" || collab::is_parent(&db, v["ref_id"].as_str().unwrap_or_default())? {
                collab::decorate_activity(&db, &u, &mut v)?;
            }
            if v["kind"].as_str().is_some_and(allow_kind) {
                items.push((at, v));
            }
        }
    }

    // 2. 共享知识库沉淀与同步动态（团队公共层 + 授权项目层）
    if need_kb {
        let kb_where = if pid_filter.is_some() {
            "(k.scope='project' AND k.project_id=?2)"
        } else {
            "(k.scope='team' OR (k.scope='project' AND EXISTS(SELECT 1 FROM hub_projects p WHERE p.id=k.project_id AND p.archived_at IS NULL AND (p.visibility='team' OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?1)))))"
        };
        let kb_mine_clause = if scope_mine { " AND k.updated_by=?1" } else { "" };
        let kb_sql = format!(
            "SELECT k.id, k.scope, k.project_id, hp.name, k.path, k.source_kind, k.title, k.version,
                    CASE WHEN k.updated_by='feishu-sync' THEN '飞书源同步' ELSE COALESCE(u.display_name,'已注销成员') END,
                    k.updated_at, k.source_url, k.updated_by
             FROM hub_kb_entries k
             LEFT JOIN hub_projects hp ON hp.id=k.project_id AND k.project_id<>''
             LEFT JOIN users u ON u.id=k.updated_by
             WHERE k.deleted_at IS NULL AND {kb_where}{kb_mine_clause}
             ORDER BY k.updated_at DESC LIMIT ?3"
        );
        let mut kb_st = db.prepare(&kb_sql)?;
        let map_kb = |r: &rusqlite::Row| -> rusqlite::Result<(i64, Value)> {
            let id: String = r.get(0)?;
            let scope: String = r.get(1)?;
            let pid: String = r.get(2)?;
            let pname: Option<String> = r.get(3)?;
            let path: String = r.get(4)?;
            let source_kind: String = r.get(5)?;
            let title: String = r.get(6)?;
            let version: i64 = r.get(7)?;
            let actor: String = r.get(8)?;
            let at: i64 = r.get(9)?;
            let source_url: Option<String> = r.get(10)?;
            let updated_by: String = r.get(11)?;
            let related_to_me = updated_by == u.id;
            let summary = match source_kind.as_str() {
                "feishu" => format!("飞书文档沉淀（v{version}）· {path}"),
                "capsule" => format!("胶囊沉淀词条（v{version}）· {path}"),
                "repo_sync" => format!("仓库知识同步（v{version}）· {path}"),
                _ => format!("{}更新知识词条（v{version}）· {path}", if scope == "team" { "团队公共层" } else { "" }),
            };
            Ok((
                at,
                json!({
                    "id": format!("kb:{id}"),
                    "kind": "kb",
                    "ref_id": id,
                    "badge": if scope == "team" { "团队规范" } else { "知识沉淀" },
                    "title": title,
                    "summary": summary,
                    "status": source_kind,
                    "source_kind": source_kind,
                    "actor_id": updated_by,
                    "actor_name": actor,
                    "related_to_me": related_to_me,
                    "project_id": if pid.is_empty() { Value::Null } else { json!(pid) },
                    "project_name": if scope == "team" { json!("团队公共层") } else { json!(pname) },
                    "source_url": source_url,
                    "at": at,
                }),
            ))
        };
        let pid_arg = pid_filter.unwrap_or("");
        let rows = kb_st.query_map(params![u.id, pid_arg, limit as i64], map_kb)?;
        for r in rows.flatten() {
            items.push(r);
        }
    }

    items.sort_by_key(|a| std::cmp::Reverse(a.0));
    items.truncate(limit);
    let activity: Vec<Value> = items.into_iter().map(|(_, v)| v).collect();
    Ok(Json(json!({ "activity": activity })))
}

#[derive(Deserialize)]
struct AfterQuery {
    after: Option<i64>,
}

async fn events(State(hub): State<Hub>, headers: HeaderMap, Query(q): Query<AfterQuery>) -> ApiResult {
    let u = hub.auth(&headers)?;
    let db = hub.db();
    let last: i64 = db.query_row("SELECT COALESCE(MAX(seq),0) FROM events WHERE user_id=?1", [&u.id], |r| r.get(0))?;
    let after = q.after.unwrap_or(-1);
    // 首次连接（after<0）只返回游标，不补发历史提醒；游标超前（中心重建）时重置
    if after < 0 || after > last {
        return Ok(Json(json!({"events": [], "last": last})));
    }
    let mut st = db.prepare(
        "SELECT e.seq, e.kind, e.ref_id, e.title, e.body, e.created_at,
                COALESCE(e.project_id, c.project_id),
                COALESCE(e.short_code, CASE WHEN c.no IS NOT NULL THEN '#H-' || c.no ELSE NULL END),
                COALESCE(e.updated_at, c.updated_at, e.created_at)
         FROM events e
         LEFT JOIN capsules c ON e.kind LIKE 'capsule%' AND c.id = e.ref_id
         WHERE e.user_id=?1 AND e.seq>?2 ORDER BY e.seq LIMIT 50",
    )?;
    let mut raw_last = after.min(last);
    let mut v: Vec<Value> = Vec::new();
    let rows = st.query_map(params![u.id, after], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Option<String>>(7)?,
            r.get::<_, i64>(8)?,
        ))
    })?;
    for row in rows {
        let (seq, kind, ref_id, raw_title, raw_body, created_at, project_id, short_code, updated_at) = row?;
        raw_last = seq;
        if let Some(ref pid) = project_id
            && !pid.is_empty()
            && !projects::can_access_project(&db, &u.id, pid).unwrap_or(false)
        {
            continue;
        }
        let is_capsule = kind.starts_with("capsule");
        let (title, body) = if is_capsule {
            let sc = short_code.as_deref().unwrap_or("胶囊");
            let st = match kind.as_str() {
                "capsule_comment" => format!("{sc} 有新回复"),
                "capsule_status" => format!("{sc} 状态已更新"),
                _ => format!("{sc} 协作更新"),
            };
            (st, String::new())
        } else {
            (raw_title, raw_body)
        };
        v.push(json!({
            "seq": seq,
            "kind": kind,
            "ref_id": ref_id,
            "project_id": project_id,
            "short_code": short_code,
            "updated_at": updated_at,
            "title": title,
            "body": body,
            "created_at": created_at,
        }));
    }
    let last = raw_last;
    Ok(Json(json!({"events": v, "last": last})))
}

async fn team_guard(State(hub): State<Hub>, req: axum::extract::Request, next: axum::middleware::Next) -> Result<Response, ApiError> {
    use devpulse_core::protocol::{HEADER, HEADER_MIAOMO, MIN, CURRENT, check};
    for header_name in [HEADER_MIAOMO, HEADER] {
        if let Some(raw) = req.headers().get(header_name) {
            let n = raw
                .to_str()
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .ok_or_else(|| bad("桌面协议格式无效"))?;
            check(n, MIN, CURRENT).map_err(|e| ApiError(StatusCode::UPGRADE_REQUIRED, e.into()))?;
        }
    }
    // Authenticated routes already reject revoked tokens with 401, clearing desktop sessions.
    let path = req.uri().path();
    let method = req.method();
    if path.starts_with("/api/feishu/") || matches!(path, "/api/setup" | "/api/register" | "/api/login") {
        ensure_open(&hub.db())?;
    }
    // 迁移只读冻结与封存期：拦截所有业务写入与飞书回调防双写，仅放行读请求与迁移控制面/登出登录
    let is_mutating = !matches!(method.as_str(), "GET" | "HEAD" | "OPTIONS");
    let allowed_while_frozen = path.starts_with("/api/migration/")
        || matches!(
            path,
            "/api/login"
                | "/api/logout"
                | "/api/kb/blobs/batch"
                | "/api/replica/blobs/fetch"
                | "/api/replica/handshake"
                | "/api/replica/fencing-check"
        );
    if is_mutating && !allowed_while_frozen {
        let mig = migration::load_state(&hub.db());
        if mig.status == "frozen" || mig.status == "migrated" {
            let msg = if mig.status == "migrated" {
                match mig.target_hub_url.as_deref() {
                    Some(u) if !u.is_empty() => {
                        format!("团队中心已迁移至新地址（{u}），当前旧中心已只读封存，请切换到新地址后继续协作")
                    }
                    _ => "团队中心已完成迁移并只读封存，请切换到新团队中心地址".into(),
                }
            } else {
                "团队中心正处于迁移只读冻结期，暂不接受写入，请稍候并在迁移完成后切换至新地址".into()
            };
            return Ok((
                StatusCode::LOCKED,
                Json(json!({
                    "error": msg,
                    "code": "HUB_MIGRATION_FROZEN",
                    "migration_status": mig.status,
                    "target_hub_url": mig.target_hub_url,
                })),
            )
                .into_response());
        }
    }
    Ok(next.run(req).await)
}

fn app(hub: Hub) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/setup", post(setup))
        .route("/api/register", post(register))
        .route("/api/login", post(login))
        .route("/api/team", get(projects::get_team_meta).put(projects::update_team_meta))
        .route("/api/team/leave", post(leave_team))
        .route("/api/team/close", post(close_team))
        .route("/api/team/owner/transfer", get(owner::get_transfer).post(owner::post_transfer))
        .route("/api/audit", get(audit::list))
        .route("/api/store/items", get(store::list).post(store::create).layer(DefaultBodyLimit::max(store::BODY_LIMIT)))
        .route("/api/store/items/{id}", get(store::get).put(store::edit))
        .route("/api/store/items/{id}/versions", post(store::publish).layer(DefaultBodyLimit::max(store::BODY_LIMIT)))
        .route("/api/store/items/{id}/versions/{v}", get(store::get_version))
        .route("/api/store/items/{id}/rollback/scan", post(store::scan_rollback))
        .route("/api/store/items/{id}/rollback", post(store::rollback))
        .route("/api/store/items/{id}/status", post(store::set_status))
        .route("/api/store/items/{id}/status/scan", post(store::scan_status))
        .route("/api/store/items/{id}/recommend", post(store::recommend))
        .route("/api/store/moderation", get(store::moderation))
        .route("/api/store/updates", post(store::updates))
        .route("/api/plugins/channels/{slug}/intake", post(plugins::http_channel_intake))
        .route("/api/plugins/channels/{slug}/card-action", post(plugins::http_channel_card_action))
        .route("/api/mesh", post(mesh::route))
        .route("/api/projects", get(projects::list_projects).post(projects::create_project))
        .route("/api/projects/{id}", axum::routing::put(projects::update_project).delete(projects::delete_project))
        .route("/api/projects/{id}/members", get(projects::list_project_members).post(projects::upsert_project_member))
        .route("/api/projects/{id}/members/{user_id}", delete(projects::remove_project_member))
        .route("/api/projects/{id}/envs", get(kb::list_project_envs).put(kb::save_project_envs))
        .route("/api/projects/{id}/envs/guess", post(kb::guess_project_envs))
        .route("/api/projects/{id}/envs/{env_key}", delete(kb::delete_project_env))
        .route("/api/projects/{id}/feishu-bindings", get(feishu_sync::list_bindings).post(feishu_sync::create_binding))
        .route(
            "/api/projects/{id}/feishu-bindings/{bid}",
            axum::routing::put(feishu_sync::update_binding).delete(feishu_sync::delete_binding),
        )
        .route("/api/projects/{id}/feishu-bindings/{bid}/sync", post(feishu_sync::sync_binding_now))
        .route("/api/projects/{id}/feishu-bindings/{bid}/fields", get(feishu_sync::list_binding_fields))
        .route("/api/projects/{id}/feishu-doc-preview", post(requirements::preview_feishu_doc))
        .route("/api/projects/{id}/requirements/dispatch", post(requirements::dispatch_requirements))
        .route("/api/projects/{id}/requirements/batches", get(requirements::list_batches))
        .route(
            "/api/projects/{id}/requirements/items/{item_id}/writeback",
            post(requirements::retry_item_writeback),
        )
        .route("/api/logout", post(logout))
        .route("/api/auth/change-password", post(change_own_password))
        .route("/api/members/{id}/transfer", post(transfer_admin))
        .route("/api/members/{id}/work", get(handover::get_member_work))
        .route("/api/members/{id}/feishu-binding", delete(admin_unbind_member_feishu))
        .route("/api/members/{id}/reset-password", post(admin_reset_member_password))
        .route("/api/members/{id}", post(update_member).delete(delete_member))
        .route("/api/me", get(me))
        .route("/api/contacts", get(contacts))
        .route("/api/invites", get(list_invites).post(create_invite))
        .route("/api/invites/{code}", delete(revoke_invite))
        .route("/api/invites/{code}/revoke", post(revoke_invite))
        .route("/api/capsules", get(list_capsules).post(create_capsule))
        .route("/api/capsules/{id}", get(get_capsule).delete(delete_capsule))
        .route("/api/capsules/{id}/patch", post(patch_store::upload_patch))
        .route(
            "/api/capsules/{id}/patch/{att_id}",
            get(patch_store::download_patch).delete(patch_store::revoke_patch),
        )
        .route(
            "/api/capsules/{id}/attachments",
            post(attachment_store::upload_attachment)
                .layer(DefaultBodyLimit::max(attachment_store::UPLOAD_ROUTE_BODY_LIMIT)),
        )
        .route("/api/capsules/{id}/attachments/binary", post(attachment_store::upload_binary))
        .route(
            "/api/capsules/{id}/attachments/{att_id}",
            get(attachment_store::download_attachment).delete(attachment_store::delete_attachment),
        )
        .route("/api/capsule-storage/policy", get(attachment_store::get_public_policy))
        .route("/api/admin/storage", get(attachment_store::admin_storage_overview))
        .route("/api/admin/storage/policy", put(attachment_store::admin_update_policy))
        .route("/api/admin/storage/gc", post(attachment_store::admin_run_gc))
        .route(
            "/api/replica/attachment-blobs/{sha256}",
            get(attachment_store::download_replica_attachment_blob),
        )
        .route("/api/capsules/{id}/claim", post(claim_capsule))
        .route("/api/capsules/claim-by-source", post(claim_capsule_by_source))
        .route("/api/capsules/{id}/release", post(release_capsule))
        .route("/api/capsules/{id}/cancel", post(cancel_capsule))
        .route("/api/capsules/{id}/distill", post(kb::distill_capsule))
        .route("/api/capsules/{id}/status", post(capsule_status))
        .route("/api/capsules/{id}/comments", post(capsule_comment))
        .route("/api/capsules/{id}/writeback/retry", post(retry_capsule_writeback))
        .route("/api/capsules/{id}/sync-assignee", post(feishu_sync::sync_capsule_assignee))
        .route("/api/kb/entries", get(kb::list_entries).post(kb::upsert_entry))
        .route("/api/kb/entries/{id}", get(kb::get_entry).delete(kb::delete_entry))
        .route("/api/kb/blobs/batch", post(kb::batch_blobs))
        .route("/api/kb/sync", post(kb::sync_project_kb))
        .route("/api/replica/status", get(backup::status))
        .route("/api/replica/initialize", post(backup::initialize))
        .route("/api/replica/refresh", post(backup::refresh))
        .route("/api/replica/reseal", post(backup::reseal))
        .route("/api/replica/ack", post(backup::ack))
        .route("/api/replica/devices/register", post(replica::register_device))
        .route("/api/replica/keys", get(replica::get_keys))
        .route("/api/replica/vault", post(replica::upload_vault))
        .route("/api/replica/snapshot/build", post(replica::build_snapshot))
        .route("/api/replica/snapshot", get(replica::get_snapshot))
        .route("/api/replica/handshake", post(replica::handshake))
        .route("/api/replica/events", get(replica::list_events))
        .route("/api/replica/events/push", post(replica::push_events))
        .route("/api/replica/blobs/fetch", post(replica::fetch_blobs))
        .route("/api/replica/blobs/upload", post(replica::upload_blobs))
        .route("/api/replica/state-manifest", get(replica::state_manifest))
        .route("/api/replica/personal/push", post(replica::personal_relay_push))
        .route("/api/replica/personal/pull", get(replica::personal_relay_pull))
        .route("/api/replica/fencing-check", post(recovery::fencing_check))
        .route("/api/replica/offboard/rotate", post(recovery::offboard_rotate))
        .route("/api/recovery/status", get(recovery::recovery_status))
        .merge(
            Router::new()
                .route("/api/recovery/init", post(recovery::recovery_init))
                .route("/api/recovery/import-blobs", post(recovery::recovery_import_blobs))
                .route("/api/recovery/import-events", post(recovery::recovery_import_events))
                .route("/api/recovery/finalize", post(recovery::recovery_finalize))
                .layer(DefaultBodyLimit::max(migration::IMPORT_BODY_LIMIT))
                .layer(axum::middleware::from_fn_with_state(hub.clone(), recovery::gate)),
        )
        .route("/api/migration/status", get(migration::status))
        .route("/api/migration/freeze", post(migration::freeze))
        .route("/api/migration/unfreeze", post(migration::unfreeze))
        .route("/api/migration/export", post(migration::export_bundle))
        .route(
            "/api/migration/import",
            post(migration::import_bundle).layer(DefaultBodyLimit::max(migration::IMPORT_BODY_LIMIT)),
        )
        .route("/api/migration/complete", post(migration::complete))
        .route("/api/auth/device-challenge", post(recovery::device_challenge))
        .route("/api/auth/device-verify", post(recovery::device_verify))
        .route("/api/activity", get(team_activity))
        .route("/api/events", get(events))
        .route("/api/bot/v1/{*action}", post(private_bots::route))
        .route("/api/bot/v2/{*action}", post(private_bots::route_v2))
        .route(
            "/wake/{ticket}",
            get(private_bots::wake_page).post(private_bots::wake_submit),
        )
        .route("/phone", get(relay::phone_page))
        .route("/api/phone/{action}", post(relay::phone_api))
        .route("/mcp", post(mcp::endpoint).get(mcp::not_allowed).delete(mcp::not_allowed))
        .route("/.well-known/oauth-protected-resource", get(mcp::resource_metadata))
        .route("/.well-known/oauth-protected-resource/mcp", get(mcp::resource_metadata))
        .route("/.well-known/oauth-authorization-server", get(mcp::server_metadata))
        .route("/.well-known/oauth-authorization-server/mcp", get(mcp::server_metadata))
        .route("/oauth/register", post(mcp::register))
        .route("/oauth/authorize", get(mcp::authorize_page).post(mcp::authorize_submit))
        .route("/oauth/token", post(mcp::token))
        .route("/api/stream", get(stream::sse_stream))
        .route("/api/feishu/capabilities", get(feishu::capabilities))
        .route(
            "/api/feishu/config",
            get(feishu::get_config)
                .put(feishu::save_config)
                .post(feishu::save_config)
                .delete(feishu::delete_config),
        )
        .route("/api/feishu/oauth/start", post(feishu::oauth_start))
        .route("/api/feishu/oauth/callback", post(feishu::oauth_callback))
        .route("/api/feishu/oauth/binding", get(feishu::get_binding).delete(feishu::delete_binding))
        .route("/api/feishu/binding/pair/start", post(feishu::pair_start))
        .route("/api/feishu/events/callback", post(feishu::events_callback))
        .route("/api/feishu/bot/status", get(feishu_bot::status))
        .route("/api/feishu/bot/register/begin", post(feishu_bot::qr_register_begin))
        .route("/api/feishu/bot/register/poll", post(feishu_bot::qr_register_poll))
        .route("/api/feishu/bot/register/cancel", post(feishu_bot::qr_register_cancel))
        .route("/api/feishu/bot/reconnect", post(feishu_bot::reconnect))
        .route("/api/feishu/bot/diagnostics", post(feishu_bot::diagnostics))
        .route("/api/capsules/{id}/title", axum::routing::patch(collab::update_title))
        .route("/api/feishu/bot/onboarding", post(feishu_bot::onboarding))
        .route("/api/feishu/probe-doc", post(feishu_bot::probe_doc))
        .route("/api/feishu/bot/verify/send", post(feishu_bot::verify_send))
        .route("/api/feishu/bot/verify/status", get(feishu_bot::verify_status))
        .route("/api/feishu/dispatches/pending", get(feishu_bot::pending_dispatches))
        .route("/api/feishu/dispatches/heartbeat", post(feishu_bot::dispatch_heartbeat))
        .route("/api/feishu/dispatches/{id}/claim", post(feishu_bot::claim_dispatch))
        .route("/api/feishu/dispatches/{id}/bind-task", post(feishu_bot::bind_dispatch_task))
        .route(
            "/api/feishu/dispatches/{id}/result",
            get(feishu_bot::get_dispatch_result).post(feishu_bot::report_result),
        )
        .route("/api/feishu/dispatches/{id}/approval", post(feishu_bot::post_approval))
        .route("/api/feishu/dispatches/{id}/approvals/{approval_id}", delete(feishu_bot::ack_approval))
        .route("/api/feishu/dispatches/{id}/actions/ack", delete(feishu_bot::ack_action))
        .layer(axum::middleware::from_fn_with_state(hub.clone(), team_guard))
        .layer(axum::middleware::map_response(no_store))
        .layer(tower_http::cors::CorsLayer::permissive())
        .with_state(hub)
}

/// 接口应答不得被反向代理或 CDN 缓存，否则升级后客户端仍会读到旧的能力列表。
async fn no_store(mut resp: axum::response::Response) -> axum::response::Response {
    resp.headers_mut()
        .entry(axum::http::header::CACHE_CONTROL)
        .or_insert(axum::http::HeaderValue::from_static("no-store"));
    resp
}

async fn healthcheck(addr: SocketAddr) -> Result<(), String> {
    let target = SocketAddr::from(([127, 0, 0, 1], addr.port()));
    let mut stream = tokio::time::timeout(std::time::Duration::from_secs(3), tokio::net::TcpStream::connect(target))
        .await
        .map_err(|_| format!("连接 {target} 超时"))?
        .map_err(|e| format!("无法连接 {target}：{e}"))?;
    stream
        .write_all(b"GET /api/health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .map_err(|e| format!("发送健康检查请求失败：{e}"))?;
    let mut buf = Vec::new();
    tokio::time::timeout(std::time::Duration::from_secs(3), stream.read_to_end(&mut buf))
        .await
        .map_err(|_| "读取健康检查响应超时".to_string())?
        .map_err(|e| format!("读取健康检查响应失败：{e}"))?;
    let text = String::from_utf8_lossy(&buf);
    if text.starts_with("HTTP/1.1 200") && text.contains("\"ok\":true") {
        Ok(())
    } else {
        Err(format!("健康检查异常：{}", text.lines().next().unwrap_or("空响应")))
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[tokio::main]
async fn main() {
    let mut listen: SocketAddr = env_dual("MIAOMO_HUB_LISTEN", "DEVPULSE_HUB_LISTEN")
        .map(|v| v.parse().expect("MIAOMO_HUB_LISTEN / DEVPULSE_HUB_LISTEN 需要 host:port"))
        .unwrap_or_else(|| "0.0.0.0:7878".parse().unwrap());
    let mut data = env_dual("MIAOMO_HUB_DATA", "DEVPULSE_HUB_DATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("hub-data"));
    let mut run_healthcheck = false;
    let mut new_owner = None;
    let mut reset_pw_user = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--listen" => listen = args.next().and_then(|v| v.parse().ok()).expect("--listen 需要 host:port"),
            "--data" => data = PathBuf::from(args.next().expect("--data 需要目录")),
            "--healthcheck" => run_healthcheck = true,
            "owner" => {
                assert_eq!(args.next().as_deref(), Some("set"), "用法：miaomo-hub [--data 目录] owner set <用户名>");
                new_owner = Some(args.next().expect("owner set 需要用户名"));
            }
            "password" => {
                assert_eq!(args.next().as_deref(), Some("reset"), "用法：miaomo-hub [--data 目录] password reset <用户名>");
                reset_pw_user = Some(args.next().expect("password reset 需要用户名"));
            }
            "-h" | "--help" => {
                println!(
                    "miaomo-hub (兼容别名 devpulse-hub) [--listen 0.0.0.0:7878] [--data ./hub-data] [--healthcheck]\n\
                     miaomo-hub [--data ./hub-data] owner set <用户名>         停服并备份后重设超级管理员\n\
                     miaomo-hub [--data ./hub-data] password reset <用户名>    停服并备份后重置指定账号密码\n\
                     环境变量支持 MIAOMO_HUB_*（优先）与 DEVPULSE_HUB_*（兼容）"
                );
                return;
            }
            other => {
                eprintln!("未知参数：{other}");
                std::process::exit(2);
            }
        }
    }
    if run_healthcheck {
        if let Err(e) = healthcheck(listen).await {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    if let Some(name) = new_owner {
        let path = data.join("hub.db");
        if !path.is_file() {
            eprintln!("未找到数据库 {}，请用 --data 指定目录", path.display());
            std::process::exit(1);
        }
        match Hub::open(&path).and_then(|hub| owner::set_from_cli(&hub, &name).map_err(|e| e.1)) {
            Ok(display) => println!("已将超级管理员设为 {display}，新旧两位需重新登录"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(name) = reset_pw_user {
        let path = data.join("hub.db");
        if !path.is_file() {
            eprintln!("未找到数据库 {}，请用 --data 指定目录", path.display());
            std::process::exit(1);
        }
        match Hub::open(&path).and_then(|hub| reset_password_from_cli(&hub, &name).map_err(|e| e.1)) {
            Ok((display, temp_pw)) => {
                println!("已重置 {display}（@{name}）的密码，旧设备已全部下线。");
                println!("临时密码（仅显示一次，请私发本人并在登录后立即修改）：{temp_pw}");
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    std::fs::create_dir_all(&data).expect("创建数据目录");
    let hub = Hub::open(&data.join("hub.db")).expect("打开数据库");
    kernel::start(hub.clone());
    hub.sync_feishu_ws();
    backup::spawn_auto_snapshot(hub.clone());
    feishu_sync::spawn_poll_loop(hub.clone());
    feishu_sync::spawn_writeback_worker(hub.clone());
    feishu_bot::spawn_dispatch_watch(hub.clone());
    feishu_bot::spawn_stale_dispatch_watchdog(hub.clone());
    let listener = tokio::net::TcpListener::bind(listen).await.expect("监听端口");
    println!("miaomo-hub (devpulse-hub) {}（构建 {}）监听 http://{listen}（数据：{}）", build_version(), build_commit().unwrap_or("未知"), data.display());
    let hub_shutdown = hub.clone();
    axum::serve(listener, app(hub).into_make_service_with_connect_info::<std::net::SocketAddr>())
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("服务异常退出");
    hub_shutdown.bot.shutdown();
}

#[test]
fn cleans_legacy_task_and_capsule_remotes() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    let raw = "https://changeme:changeme@example.org/demo";
    db.execute("INSERT INTO team_tasks(user_id,id,title,status,project_remote,last_activity_at,updated_at) VALUES ('u','t','demo','done',?1,0,0)", [raw]).unwrap();
    db.execute("INSERT INTO capsules(id,no,from_user,to_user,title,body,project_remote,status,created_at,updated_at) VALUES ('c',1,'u','v','demo','',?1,'open',0,0)", [raw]).unwrap();
    devpulse_core::remote::scrub_stored_remotes(&db, true).unwrap();
    for table in ["team_tasks", "capsules"] {
        let value: String = db.query_row(&format!("SELECT project_remote FROM {table}"), [], |r| r.get(0)).unwrap();
        assert_eq!(value, "https://example.org/demo");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub() -> Hub {
        Hub::open(std::path::Path::new(":memory:")).unwrap()
    }

    #[test]
    fn setup_and_event_retention() {
        assert!(valid_setup_token(None, ""));
        assert!(!valid_setup_token(Some("required"), ""));
        assert!(valid_setup_token(Some("required"), "required"));
        assert!(!setup_token_required_from(None));
        assert!(!setup_token_required_from(Some("")));
        assert!(setup_token_required_from(Some("required")));

        assert!(check_setup_token(None, "").is_ok());
        let missing_err = check_setup_token(Some("required"), "   ").unwrap_err();
        assert_eq!(missing_err.0, StatusCode::FORBIDDEN);
        assert!(missing_err.1.contains("请填写初始化口令"));
        let wrong_err = check_setup_token(Some("required"), "wrong").unwrap_err();
        assert_eq!(wrong_err.0, StatusCode::FORBIDDEN);
        assert!(wrong_err.1.contains("初始化口令无效或不正确"));

        let h = hub();
        let health_no_tok = health_payload(&h, None).unwrap();
        assert_eq!(health_no_tok["service"], json!("devpulse-hub"));
        assert_eq!(health_no_tok["product"], json!("miaomo-hub"));
        assert_eq!(health_no_tok["brand"], json!("Miaomo"));
        assert_eq!(health_no_tok["initialized"], json!(false));
        assert_eq!(health_no_tok["setup_token_required"], json!(false));
        let health_empty_tok = health_payload(&h, Some("")).unwrap();
        assert_eq!(health_empty_tok["setup_token_required"], json!(false));
        let health_with_tok = health_payload(&h, Some("secret-24-chars")).unwrap();
        assert_eq!(health_with_tok["setup_token_required"], json!(true));

        let db = h.db();
        for ts in [0, now_ms()] {
            db.execute("INSERT INTO events(user_id,actor_id,kind,title,body,created_at) VALUES('a','b','k','t','b',?1)", [ts])
                .unwrap();
            db.execute("INSERT INTO feishu_webhook_events(event_id,event_type,received_at) VALUES(?1,'t',?1)", [ts]).unwrap();
        }
        prune_events(&db, now_ms()).unwrap();
        for table in ["events", "feishu_webhook_events"] {
            assert_eq!(db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        }
    }

    fn signup(name: &str) -> SetupReq {
        serde_json::from_value(json!({"username":name,"password":"changeme","invite_code":"changeme"})).unwrap()
    }

    fn headers(token: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("authorization", format!("Bearer {token}").parse().unwrap());
        h
    }

    fn seed(h: &Hub, id: &str, role: &str) -> HeaderMap {
        let db = h.db();
        db.execute("INSERT INTO users VALUES (?1,?1,?1,'changeme',?2,0,NULL)", params![id,role]).unwrap();
        if role == "admin" && owner::owner_id(&db).unwrap().is_none() {
            owner::set_owner(&db, id).unwrap();
        }
        headers(&h.issue_token(&db,id,None).unwrap())
    }

    async fn transfer(h: &Hub, who: &HeaderMap, v: Value) -> ApiResult {
        owner::post_transfer(State(h.clone()), who.clone(), Json(serde_json::from_value(v).unwrap())).await
    }

    #[tokio::test]
    async fn owner_transfer_needs_password_and_consent() {
        assert_eq!(invite_status(0, 1, 100, None, 100), "expired");
        assert_eq!(invite_status(0, 1, 100, Some(99), 100), "revoked");
        let h = hub();
        let _ = create_user(&h, &signup("boss"), true).unwrap();
        let boss_id = owner::owner_id(&h.db()).unwrap().unwrap();
        let boss = headers(&h.issue_token(&h.db(), &boss_id, None).unwrap());
        let m = seed(&h, "mmm", "member");
        let x = seed(&h, "xxx", "admin");
        let start = |to: &str, pw: &str| json!({"action":"start","to_user_id":to,"password":pw});
        assert_eq!(transfer_admin(State(h.clone()), boss.clone()).await.unwrap_err().0, StatusCode::GONE);
        assert_eq!(transfer(&h, &x, start("mmm", "changeme")).await.unwrap_err().0, StatusCode::FORBIDDEN);
        assert_eq!(transfer(&h, &boss, start("mmm", "wrong")).await.unwrap_err().0, StatusCode::FORBIDDEN);
        assert!(transfer(&h, &boss, start(&boss_id, "changeme")).await.is_err());
        let id = transfer(&h, &boss, start("mmm", "changeme")).await.unwrap().0["id"].clone();
        assert_eq!(transfer(&h, &boss, start("xxx", "changeme")).await.unwrap_err().0, StatusCode::CONFLICT);
        // 只有对方能接受；无关管理员看不到
        assert!(transfer(&h, &x, json!({"action":"accept","id":id})).await.is_err());
        assert!(transfer(&h, &boss, json!({"action":"accept","id":id})).await.is_err());
        assert!(owner::get_transfer(State(h.clone()), x.clone()).await.unwrap().0["transfer"].is_null());
        assert_eq!(owner::get_transfer(State(h.clone()), m.clone()).await.unwrap().0["transfer"]["id"], id);
        // 过期后不能接受
        h.db().execute("UPDATE owner_transfers SET expires_at=0", []).unwrap();
        assert!(transfer(&h, &m, json!({"action":"accept","id":id})).await.is_err());
        let id = transfer(&h, &boss, start("mmm", "changeme")).await.unwrap().0["id"].clone();
        let _ = transfer(&h, &m, json!({"action":"accept","id":id})).await.unwrap();
        assert!(transfer(&h, &m, json!({"action":"accept","id":id})).await.is_err());
        assert!(h.auth(&boss).is_err() && h.auth(&m).is_err() && h.auth(&x).is_ok());
        let db = h.db();
        assert_eq!(owner::owner_id(&db).unwrap().as_deref(), Some("mmm"));
        let old_role: String = db.query_row("SELECT role FROM users WHERE id=?1", [&boss_id], |r| r.get(0)).unwrap();
        assert_eq!(old_role, "admin");
        assert!(db.execute("DELETE FROM audit_logs", []).is_err());
        assert!(db.execute("UPDATE audit_logs SET action='x'", []).is_err());
    }

    #[tokio::test]
    async fn admins_cannot_touch_owner_or_other_admins() {
        let h = hub();
        let boss = seed(&h, "boss", "admin");
        let a = seed(&h, "aaa", "admin");
        seed(&h, "bbb", "admin");
        let m = seed(&h, "mmm", "member");
        let edit = |actor: &HeaderMap, id: &str, v| {
            update_member(State(h.clone()), actor.clone(), Path(id.to_owned()), Json(serde_json::from_value(v).unwrap()))
        };
        for id in ["boss", "bbb"] {
            for v in [json!({"role":"member"}), json!({"disabled":true}), json!({"revoke":true})] {
                assert_eq!(edit(&a, id, v).await.unwrap_err().0, StatusCode::FORBIDDEN);
            }
            assert_eq!(delete_member(State(h.clone()), a.clone(), Path(id.into())).await.unwrap_err().0, StatusCode::FORBIDDEN);
            let rotate = serde_json::from_value(json!({"target_user_id": id, "was_admin_or_custodian": true})).unwrap();
            let e = recovery::offboard_rotate(State(h.clone()), a.clone(), Json(rotate)).await.unwrap_err();
            assert_eq!(e.0, StatusCode::FORBIDDEN);
        }
        assert_eq!(edit(&a, "mmm", json!({"role":"admin"})).await.unwrap_err().0, StatusCode::FORBIDDEN);
        let invite = |who: &HeaderMap| create_invite(State(h.clone()), who.clone(),
            Json(InviteReq { role: "admin".into(), max_uses: 1, ttl_hours: 1, project_ids: vec![] }));
        assert_eq!(invite(&a).await.unwrap_err().0, StatusCode::FORBIDDEN);
        let _ = invite(&boss).await.unwrap();
        assert_eq!(list_invites(State(h.clone()), a.clone()).await.unwrap().0["invites"], json!([]));
        assert_eq!(close_team(State(h.clone()), a.clone()).await.unwrap_err().0, StatusCode::FORBIDDEN);
        assert!(leave_team(State(h.clone()), boss.clone()).await.is_err());
        let _ = edit(&a, "mmm", json!({"revoke":true})).await.unwrap();
        assert!(h.auth(&m).is_err());
        let _ = edit(&boss, "bbb", json!({"role":"member"})).await.unwrap();
        // 停用、启用只在状态真正变化时留痕
        let _ = edit(&boss, "bbb", json!({"disabled":false})).await.unwrap();
        let logs = audit::list(State(h.clone()), a.clone(), Query(serde_json::from_value(json!({})).unwrap())).await.unwrap().0;
        let actions: Vec<_> = logs["logs"].as_array().unwrap().iter().map(|l| l["action"].as_str().unwrap()).collect();
        assert_eq!(actions, ["member.role", "member.sign_out"]);
        // 普通成员只见与自己相关的记录
        let m = headers(&h.issue_token(&h.db(), "mmm", None).unwrap());
        let logs = audit::list(State(h.clone()), m, Query(serde_json::from_value(json!({})).unwrap())).await.unwrap().0;
        assert_eq!(logs["logs"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn upgrade_backfills_oldest_enabled_admin_and_revokes_admin_invites() {
        let dir = std::env::temp_dir().join(new_id());
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("hub.db");
        {
            let h = Hub::open(&path).unwrap();
            let db = h.db();
            // 还原成 v5 形态
            db.execute_batch(
                "ALTER TABLE team_meta DROP COLUMN owner_user_id; DROP TABLE owner_transfers; DROP TABLE audit_logs;
                 PRAGMA user_version=5;
                 INSERT INTO users VALUES ('off','off','停用','h','admin',1,NULL),('old','old','老','h','admin',2,NULL),('new','new','新','h','admin',3,NULL);
                 INSERT INTO disabled_users VALUES ('off');",
            ).unwrap();
            for role in ["admin", "member"] {
                db.execute("INSERT INTO invites(code,created_by,role,max_uses,expires_at,created_at) VALUES (?1,'old',?1,5,?2,0)", params![role, i64::MAX]).unwrap();
            }
        }
        let h = Hub::open(&path).unwrap();
        let db = h.db();
        assert_eq!(owner::owner_id(&db).unwrap().as_deref(), Some("old"));
        let live: Vec<String> = db.prepare("SELECT role FROM invites WHERE revoked_at IS NULL").unwrap()
            .query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(live, ["member"]);
        let expected_bak = format!("pre-v{}", upgrade::VERSION);
        assert!(std::fs::read_dir(&dir).unwrap().any(|f| f.unwrap().file_name().to_string_lossy().contains(&expected_bak)));
        drop(db);
        // 命令行重设：原超级管理员保留管理员
        assert_eq!(owner::set_from_cli(&h, "new").unwrap(), "新");
        assert!(owner::set_from_cli(&h, "off").is_err());
        assert_eq!(owner::owner_id(&h.db()).unwrap().as_deref(), Some("new"));
        drop(h);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn team_lifecycle() {
        let h = hub();
        let a = seed(&h,"aaa","admin");
        let m = seed(&h,"mmm","member");
        assert!(close_team(State(h.clone()), m.clone()).await.is_err());
        assert!(leave_team(State(h.clone()), a.clone()).await.is_err());
        let _ = leave_team(State(h.clone()), m.clone()).await.unwrap();
        assert!(h.auth(&m).is_err());
        let b = seed(&h,"bbb","admin");
        assert!(leave_team(State(h.clone()), a.clone()).await.is_err());
        owner::set_owner(&h.db(), "bbb").unwrap();
        let _ = leave_team(State(h.clone()), a.clone()).await.unwrap();
        assert!(h.auth(&a).is_err());
        let other = seed(&h, "other", "member");
        let _ = close_team(State(h.clone()), b.clone()).await.unwrap();
        assert!(h.auth(&other).is_err());
        assert_eq!(health(State(h.clone())).await.unwrap().0["closed"], true);
        assert!(h.auth(&b).is_err());
        assert!(ensure_open(&h.db()).is_err());
    }

    #[test]
    fn single_use_invite_rolls_back_and_has_one_winner() {
        let h = hub();
        seed(&h,"owner","admin");
        h.db()
            .execute(
                "INSERT INTO invites(code,created_by,role,max_uses,used,expires_at,created_at) VALUES ('changeme','owner','member',1,0,?1,0)",
                [now_ms() + 60000],
            )
            .unwrap();
        assert_eq!(create_user(&h,&signup("owner"),false).unwrap_err().0,StatusCode::CONFLICT);
        let workers = ["alice","bob"].map(|name| {
            let h = h.clone();
            std::thread::spawn(move || create_user(&h,&signup(name),false).is_ok())
        });
        assert_eq!(workers.into_iter().map(|w| w.join().unwrap() as usize).sum::<usize>(),1);
        assert_eq!(h.db().query_row("SELECT used FROM invites", [], |r| r.get::<_,i64>(0)).unwrap(),1);
    }

    #[tokio::test]
    async fn admin_controls_and_token_lifetime() {
        let h = hub();
        let admin = seed(&h,"owner","admin");
        let member = seed(&h,"alice","member");
        let edit = |actor, id: &str, v| update_member(State(h.clone()),actor,Path(id.to_owned()),Json(serde_json::from_value(v).unwrap()));
        assert_eq!(edit(member.clone(),"owner",json!({"disabled":true})).await.unwrap_err().0,StatusCode::FORBIDDEN);
        assert!(edit(admin.clone(),"owner",json!({"role":"member"})).await.is_err());
        let _ = edit(admin.clone(),"alice",json!({"disabled":true})).await.unwrap();
        let _ = edit(admin.clone(),"alice",json!({"disabled":false})).await.unwrap();
        assert!(h.auth(&member).is_err());
        let issue = || headers(&h.issue_token(&h.db(),"alice",None).unwrap());
        let other = issue();
        let _ = edit(admin.clone(),"alice",json!({"role":"admin"})).await.unwrap();
        assert!(h.auth(&other).is_err());
        let other = issue();
        assert_eq!(h.auth(&other).unwrap().role,"admin");
        let _ = edit(admin.clone(),"alice",json!({"revoke":true})).await.unwrap();
        assert!(h.auth(&other).is_err());
        let _ = logout(State(h.clone()),admin.clone()).await.unwrap();
        assert!(h.auth(&admin).is_err());
        let expired = issue();
        h.db().execute("UPDATE tokens SET created_at=?1",[now_ms()-TOKEN_TTL]).unwrap();
        assert!(h.auth(&expired).is_err());
    }

    #[tokio::test]
    async fn throttle_case_insensitive_and_reset() {
        let h = hub();
        let attempt = |name: &str| {
            login(
                State(h.clone()),
                axum::extract::ConnectInfo("127.0.0.1:1".parse().unwrap()),
                Json(LoginReq { username: name.into(), password: "changeme".into(), device: None }),
            )
        };
        for _ in 0..5 {
            assert_eq!(attempt("Alice").await.unwrap_err().0,StatusCode::UNAUTHORIZED);
        }
        assert_eq!(attempt(" alice ").await.unwrap_err().0, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            login(
                State(h.clone()),
                axum::extract::ConnectInfo("127.0.0.2:1".parse().unwrap()),
                Json(LoginReq { username: "alice".into(), password: "wrong".into(), device: None })
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::UNAUTHORIZED
        );
        h.db().execute("UPDATE login_failures SET until_ms=0", []).unwrap();
        let _ = create_user(&h, &signup("alice"), true).unwrap();
        let _ = attempt("alice").await.unwrap();
        assert_eq!(h.db().query_row("SELECT COUNT(*) FROM login_failures",[],|r|r.get::<_,i64>(0)).unwrap(),0);
    }

    fn seed_project(h: &Hub, id: &str, slug: &str, name: &str, members: &[&str]) {
        let db = h.db();
        let creator = members.first().copied().unwrap_or("owner");
        db.execute(
            "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES (?1,?2,?3,'private',?4,1,1)",
            params![id, slug, name, creator],
        )
        .unwrap();
        for (i, uid) in members.iter().enumerate() {
            let role = if i == 0 { "maintainer" } else { "developer" };
            db.execute(
                "INSERT OR IGNORE INTO hub_project_members(project_id,user_id,project_role,added_at) VALUES (?1,?2,?3,1)",
                params![id, uid, role],
            )
            .unwrap();
        }
    }

    #[tokio::test]
    async fn capsule_participants_and_transitions() {
        let h = hub();
        let outsider = seed(&h,"owner","admin");
        let sender = seed(&h,"alice","member");
        let receiver = seed(&h,"bob","member");
        seed_project(&h, "proj_demo", "demo", "演示项目", &["alice", "bob"]);
        let req = serde_json::from_value(json!({"to_user":"bob","project_id":"proj_demo","title":"demo"})).unwrap();
        let result = create_capsule(State(h.clone()),sender.clone(),Json(req)).await.unwrap();
        let id = result["capsule"]["id"].as_str().unwrap().to_owned();
        let change = |actor, status: &str| capsule_status(State(h.clone()),actor,Path(id.clone()),Json(StatusReq {status:status.into(), note: None}));
        assert!(get_capsule(State(h.clone()),outsider.clone(),Path(id.clone()),Query(CapsuleDetailQuery::default())).await.is_err());
        assert!(capsule_comment(State(h.clone()),outsider,Path(id.clone()),Json(CommentReq{body:"x".into()})).await.is_err());
        assert!(change(sender.clone(),"accepted").await.is_err());
        assert!(change(receiver.clone(),"done").await.is_err());
        assert!(change(receiver.clone(),"declined").await.is_ok());
        assert!(change(receiver.clone(),"open").await.is_err());
        assert!(change(sender.clone(),"open").await.is_ok());
        assert!(change(receiver.clone(),"accepted").await.is_ok());
        assert!(change(sender,"done").await.is_err());
        assert!(change(receiver,"done").await.is_ok());
    }

    #[tokio::test]
    async fn structured_capsule_context_roundtrip_and_legacy_migration() {
        // 1. 验证旧库缺 context_json 列时自动无损升级
        let legacy = Connection::open_in_memory().unwrap();
        legacy
            .execute_batch(
                "CREATE TABLE capsules (
                   id TEXT PRIMARY KEY, no INTEGER NOT NULL UNIQUE, from_user TEXT NOT NULL, to_user TEXT NOT NULL,
                   title TEXT NOT NULL, body TEXT NOT NULL, project_remote TEXT, task_title TEXT,
                   status TEXT NOT NULL DEFAULT 'open', created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
                 );",
            )
            .unwrap();
        ensure_capsule_context_column(&legacy).unwrap();
        ensure_capsule_context_column(&legacy).unwrap(); // 幂等

        // 2. 创建携带结构化现场的胶囊并核对脱敏、列表轻量视图与详情完整视图
        let h = hub();
        let sender = seed(&h, "alice", "member");
        let receiver = seed(&h, "bob", "member");
        seed_project(&h, "proj_dp", "devpulse", "DevPulse", &["alice", "bob"]);
        let req: NewCapsule = serde_json::from_value(json!({
            "to_user": "bob",
            "project_id": "proj_dp",
            "title": "接力结构化现场",
            "body": "请继续补完 UI 卡片",
            "context": {
                "version": 1,
                "project": { "name": "devpulse", "remote_url": "https://changeme:changeme@example.org/org/devpulse.git" },
                "git": {
                    "branch": "v2-rust",
                    "head_commit": "abcdef1234567890",
                    "dirty": true,
                    "staged": 1,
                    "unstaged": 2,
                    "untracked": 0,
                    "recent_commits": [
                        { "hash": "abcdef1234567890", "short": "abcdef12", "author": "Alice", "committed_at": 1000, "subject": "feat: add capsule context" }
                    ]
                },
                "diff": {
                    "total_files": 2,
                    "additions": 42,
                    "deletions": 5,
                    "files": [
                        { "path": "crates/devpulse-hub/src/main.rs", "status": "M", "additions": 40, "deletions": 5, "binary": false },
                        { "path": "crates/devpulse-core/src/capsule.rs", "status": "A", "additions": 2, "deletions": 0, "binary": false }
                    ],
                    "summary": "diff --git a/a.rs b/a.rs\n+hello\n"
                },
                "task": {
                    "title": "升级胶囊结构化现场",
                    "status": "active",
                    "workspace_mode": "worktree",
                    "turns": 3,
                    "goal": "实现胶囊自动打包现场",
                    "last_summary": "后端已完成"
                }
            }
        }))
        .unwrap();

        let created = create_capsule(State(h.clone()), sender.clone(), Json(req)).await.unwrap();
        let cap = &created["capsule"];
        let id = cap["id"].as_str().unwrap().to_string();
        assert_eq!(cap["project_remote"], "https://example.org/org/devpulse.git");
        assert_eq!(cap["task_title"], "升级胶囊结构化现场");
        assert_eq!(cap["context"]["version"], 2);
        assert_eq!(cap["context"]["project"]["remote_url"], "https://example.org/org/devpulse.git");
        // v2 写入端自动剥离默认 diff.summary 与 recent_commits，并返回明确删减提示
        assert!(cap["context"]["diff"].get("summary").is_none());
        assert!(cap["context"]["git"].get("recent_commits").is_none());
        assert!(!created["trim_notices"].as_array().unwrap().is_empty());

        // 列表返回分页与轻量结构（无长 diff.summary，保留计数与指针标识）
        let listed = list_capsules(
            State(h.clone()),
            receiver.clone(),
            Query(BoxQuery { b: Some("inbox".into()), project_id: None, category: None, limit: Some(10), offset: Some(0), view: None }),
        )
        .await
        .unwrap();
        assert_eq!(listed["total"], 1);
        assert_eq!(listed["has_more"], false);
        let row = &listed["capsules"][0];
        assert_eq!(row["context"]["code_pointers"][0]["total_files"], 2);
        assert!(row["context"]["code_pointers"][0].get("files").is_none());
        assert!(row["context"]["diff"].get("summary").is_none());

        // 详情返回精简 v2 指针与免仓运维摘要
        let detail = get_capsule(State(h.clone()), receiver, Path(id), Query(CapsuleDetailQuery::default())).await.unwrap();
        assert_eq!(detail["capsule"]["context"]["code_pointers"][0]["files"].as_array().unwrap().len(), 2);
        assert_eq!(detail["capsule"]["context"]["ops_summary"]["service"], "devpulse");
    }

    fn encrypted(key: &str, body: &[u8]) -> Vec<u8> {
        use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
        use base64::Engine as _;
        let iv = [42u8; 16];
        let mut bytes = iv.to_vec();
        bytes
            .extend(cbc::Encryptor::<aes::Aes256>::new(&Sha256::digest(key), (&iv).into()).encrypt_padded_vec_mut::<Pkcs7>(body));
        serde_json::to_vec(&json!({"encrypt":base64::engine::general_purpose::STANDARD.encode(bytes)})).unwrap()
    }

    #[tokio::test]
    async fn team_feishu_oauth_binding_and_webhook_callback_reserved_flow() {
        let h = hub();
        let admin = seed(&h, "owner", "admin");
        let alice = seed(&h, "alice", "member");
        let bob = seed(&h, "bob", "member");

        assert_eq!(
            feishu::events_callback(State(h.clone()), HeaderMap::new(), axum::body::Bytes::from_static(b"{}"))
                .await
                .unwrap_err()
                .0,
            StatusCode::UNAUTHORIZED
        );
        // 0. 未配置时默认 reserved；仅管理员可读写配置
        let init_caps = feishu::capabilities(State(h.clone()), alice.clone()).await.unwrap();
        assert_eq!(init_caps["feishu"]["mode"], "reserved");
        assert_eq!(feishu::get_config(State(h.clone()), alice.clone()).await.unwrap_err().0, StatusCode::FORBIDDEN);
        assert_eq!(
            feishu::save_config(
                State(h.clone()),
                alice.clone(),
                Json(feishu::SaveHubFeishuConfigReq {
                    app_id: Some("cli_hub_001".into()),
                    app_secret: None,
                    clear_app_secret: false,
                    verification_token: None,
                    clear_verification_token: false,
                    encrypt_key: None,
                    clear_encrypt_key: false,
                    ..Default::default()
                }),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );

        let saved = feishu::save_config(
            State(h.clone()),
            admin.clone(),
            Json(feishu::SaveHubFeishuConfigReq {
                app_id: Some("cli_hub_001".into()),
                app_secret: Some("sec_hub_secret_001".into()),
                clear_app_secret: false,
                verification_token: Some("vt_secret_123".into()),
                clear_verification_token: false,
                encrypt_key: Some("ek_secret_456".into()),
                clear_encrypt_key: false,
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        // 返回体绝不回显明文密钥
        let saved_json = saved.0.to_string();
        assert!(!saved_json.contains("sec_hub_secret_001"));
        assert!(!saved_json.contains("vt_secret_123"));
        assert!(!saved_json.contains("ek_secret_456"));
        assert_eq!(saved["config"]["app_id"], "cli_hub_001");
        assert_eq!(saved["config"]["has_app_secret"], true);
        assert_eq!(saved["config"]["has_verification_token"], true);
        assert_eq!(saved["config"]["has_encrypt_key"], true);
        assert_eq!(saved["config"]["callback_path"], "/api/feishu/events/callback");

        // 1. 能力声明与成员 OAuth state 签发 + 绑定
        let caps = feishu::capabilities(State(h.clone()), alice.clone()).await.unwrap();
        assert_eq!(caps["feishu"]["mode"], "configured");
        let started = feishu::oauth_start(
            State(h.clone()),
            alice.clone(),
            Json(feishu::StartOAuthReq { redirect_uri: "http://127.0.0.1:17879/cb".into() }),
        )
        .await
        .unwrap();
        let st = started["state"].as_str().unwrap().to_string();
        assert!(started["authorize_url"].as_str().unwrap().contains("cli_hub_001"));

        assert!(
            serde_json::from_value::<feishu::CompleteOAuthReq>(json!({
                "state":st, "open_id":"ou_forged", "code":"x"
            }))
            .is_err()
        );
        let finish = |headers, state| {
            feishu::complete(
                h.clone(),
                headers,
                feishu::CompleteOAuthReq { state, code: "test-code".into() },
                |app, _, redirect, code| async move {
                    assert_eq!(app, "cli_hub_001");
                    assert_eq!(redirect, "http://127.0.0.1:17879/cb");
                    assert_eq!(code, "test-code");
                    Ok(serde_json::from_value(json!({"open_id":"ou_alice_99","name":"爱丽丝"})).unwrap())
                },
            )
        };
        assert!(finish(bob.clone(), st.clone()).await.is_err());
        assert_eq!(finish(alice.clone(), st.clone()).await.unwrap()["binding"]["open_id"], "ou_alice_99");
        // 成员通讯录可见绑定状态，解绑后清除
        let list_bound = contacts(State(h.clone()), alice.clone()).await.unwrap();
        let alice_entry = list_bound["users"]
            .as_array()
            .unwrap()
            .iter()
            .find(|u| u["username"] == "alice")
            .unwrap();
        assert_eq!(alice_entry["feishu_bound"], true);
        assert_eq!(alice_entry["feishu_name"], "爱丽丝");
        assert!(finish(alice.clone(), st).await.is_err());
        let other = feishu::oauth_start(
            State(h.clone()),
            bob.clone(),
            Json(feishu::StartOAuthReq { redirect_uri: "http://127.0.0.1:17879/cb".into() }),
        )
        .await
        .unwrap();
        assert_eq!(finish(bob.clone(), other["state"].as_str().unwrap().into()).await.unwrap_err().0, StatusCode::CONFLICT);
        // 切到 Lark 品牌时 OAuth URL 指向 accounts.larksuite.com 且不强加文档 scope
        let _ = feishu::save_config(
            State(h.clone()),
            admin.clone(),
            Json(feishu::SaveHubFeishuConfigReq {
                app_id: None,
                app_secret: None,
                verification_token: None,
                encrypt_key: None,
                clear_app_secret: false,
                clear_verification_token: false,
                clear_encrypt_key: false,
                ws_enabled: None,
                brand: Some("lark".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        let lark_started = feishu::oauth_start(
            State(h.clone()),
            bob,
            Json(feishu::StartOAuthReq { redirect_uri: "http://127.0.0.1:17879/cb".into() }),
        )
        .await
        .unwrap();
        let lark_url = lark_started["authorize_url"].as_str().unwrap();
        assert!(lark_url.starts_with("https://accounts.larksuite.com/open-apis/authen/v1/authorize?"));
        assert!(!lark_url.contains("docx:document:readonly"));

        // 2. Webhook 签名与 URL challenge 验证
        let challenge_body = serde_json::to_vec(&json!({
            "type": "url_verification",
            "token": "vt_secret_123",
            "challenge": "ch_xyz_789"
        }))
        .unwrap();
        // 缺签名被拒
        assert_eq!(
            feishu::events_callback(State(h.clone()), HeaderMap::new(), axum::body::Bytes::from(challenge_body.clone()))
                .await
                .unwrap_err()
                .0,
            StatusCode::UNAUTHORIZED
        );

        let sign_headers = |body: &[u8]| {
            let ts = "1735000000";
            let nonce = "n123";
            let mut hasher = Sha256::new();
            hasher.update(ts.as_bytes());
            hasher.update(nonce.as_bytes());
            hasher.update(b"ek_secret_456");
            hasher.update(body);
            let sig: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
            let mut hm = HeaderMap::new();
            hm.insert("x-lark-request-timestamp", ts.parse().unwrap());
            hm.insert("x-lark-request-nonce", nonce.parse().unwrap());
            hm.insert("x-lark-signature", sig.parse().unwrap());
            hm
        };

        assert!(
            feishu::events_callback(State(h.clone()), sign_headers(&challenge_body), challenge_body.clone().into())
                .await
                .is_err()
        );
        let challenge_body = encrypted("ek_secret_456", &challenge_body);
        let ch_res =
            feishu::events_callback(State(h.clone()), sign_headers(&challenge_body), axum::body::Bytes::from(challenge_body))
                .await
                .unwrap();
        assert_eq!(ch_res["challenge"], "ch_xyz_789");

        // 3. 推送文档 @提及事件：幂等去重 + 精确路由到已绑定成员的 /api/events
        let ev_body = serde_json::to_vec(&json!({
            "schema": "2.0",
            "header": {
                "event_id": "evt_10001",
                "event_type": "drive.file.edit_v1",
                "token": "vt_secret_123"
            },
            "event": {
                "file_token": "DocTok88",
                "title": "登录 Buglist",
                "summary": "QA 在文档中 @ 了你",
                "mentioned_open_ids": ["ou_alice_99"]
            }
        }))
        .unwrap();
        let ev_body = encrypted("ek_secret_456", &ev_body);
        let r1 = feishu::events_callback(State(h.clone()), sign_headers(&ev_body), axum::body::Bytes::from(ev_body.clone()))
            .await
            .unwrap();
        assert_eq!(r1["routed"], 1);
        assert_eq!(r1["duplicate"], false);

        // 重复投递同一 event_id 幂等忽略
        let r2 = feishu::events_callback(State(h.clone()), sign_headers(&ev_body), axum::body::Bytes::from(ev_body))
            .await
            .unwrap();
        assert_eq!(r2["duplicate"], true);
        assert_eq!(r2["routed"], 0);

        // 成员事件流收到该通知
        let evs = events(State(h.clone()), alice, Query(AfterQuery { after: Some(0) })).await.unwrap();
        assert_eq!(evs["events"].as_array().unwrap().len(), 1);
        assert_eq!(evs["events"][0]["kind"], "feishu_doc_event");
    }

    #[tokio::test]
    async fn hub_feishu_config_db_encryption_persistence_tamper_and_clear() {
        let dir = std::env::temp_dir().join(format!("dp-hub-feishu-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("hub.db");

        // 1. 磁盘 Hub 保存 4 项飞书配置
        let h1 = Hub::open(&db_path).unwrap();
        let admin_hdr = seed(&h1, "admin1", "admin");
        let secret_val = "hub_app_secret_super_9988";
        let vt_val = "hub_vt_token_7766";
        let ek_val = "hub_encrypt_key_5544";

        let _ = feishu::save_config(
            State(h1.clone()),
            admin_hdr.clone(),
            Json(feishu::SaveHubFeishuConfigReq {
                app_id: Some("cli_disk_888".into()),
                app_secret: Some(secret_val.into()),
                clear_app_secret: false,
                verification_token: Some(vt_val.into()),
                clear_verification_token: false,
                encrypt_key: Some(ek_val.into()),
                clear_encrypt_key: false,
                ..Default::default()
            }),
        )
        .await
        .unwrap();

        // 数据库原始密文中绝不出现明文
        let (raw_secret, raw_vt, raw_ek): (String, String, String) = h1
            .db()
            .query_row(
                "SELECT app_secret_enc, verification_token_enc, encrypt_key_enc FROM feishu_config WHERE id=1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert!(!raw_secret.contains(secret_val));
        assert!(!raw_vt.contains(vt_val));
        assert!(!raw_ek.contains(ek_val));

        // Unix 上主密钥文件为 0600 权限
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(".hub-secret.key")).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // 2. 重启 Hub（重新从磁盘打开）仍能正确读取配置并验签回调
        drop(h1);
        let h2 = Hub::open(&db_path).unwrap();
        let cfg_view = feishu::get_config(State(h2.clone()), admin_hdr.clone()).await.unwrap();
        assert_eq!(cfg_view["config"]["app_id"], "cli_disk_888");
        assert_eq!(cfg_view["config"]["has_app_secret"], true);
        assert_eq!(cfg_view["config"]["has_verification_token"], true);
        assert_eq!(cfg_view["config"]["has_encrypt_key"], true);
        assert_eq!(cfg_view["config"]["updated_by_name"], "admin1");

        // 局部更新：只改 app_id 且留空密钥时，既有密钥保持不变
        let partial = feishu::save_config(
            State(h2.clone()),
            admin_hdr.clone(),
            Json(feishu::SaveHubFeishuConfigReq {
                app_id: Some("cli_disk_999".into()),
                app_secret: None,
                clear_app_secret: false,
                verification_token: Some("   ".into()),
                clear_verification_token: false,
                encrypt_key: None,
                clear_encrypt_key: false,
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(partial["config"]["app_id"], "cli_disk_999");
        assert_eq!(partial["config"]["has_app_secret"], true);
        assert_eq!(partial["config"]["has_verification_token"], true);
        assert_eq!(partial["config"]["has_encrypt_key"], true);

        // 重启后验签与 token 仍有效
        let body = serde_json::to_vec(&json!({
            "type": "url_verification",
            "token": vt_val,
            "challenge": "ok_after_restart"
        }))
        .unwrap();
        let body = encrypted(ek_val, &body);
        let ts = "1735000100";
        let nonce = "n999";
        let mut hasher = Sha256::new();
        hasher.update(ts.as_bytes());
        hasher.update(nonce.as_bytes());
        hasher.update(ek_val.as_bytes());
        hasher.update(&body);
        let sig: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let mut hm = HeaderMap::new();
        hm.insert("x-lark-request-timestamp", ts.parse().unwrap());
        hm.insert("x-lark-request-nonce", nonce.parse().unwrap());
        hm.insert("x-lark-signature", sig.parse().unwrap());
        let res = feishu::events_callback(State(h2.clone()), hm, axum::body::Bytes::from(body.clone()))
            .await
            .unwrap();
        assert_eq!(res["challenge"], "ok_after_restart");

        // 3. 跨列替换密文触发 MAC 域分离失败（fail-closed 返回 500）
        h2.db()
            .execute("UPDATE feishu_config SET encrypt_key_enc = app_secret_enc WHERE id = 1", [])
            .unwrap();
        assert_eq!(
            feishu::events_callback(State(h2.clone()), HeaderMap::new(), axum::body::Bytes::from(body))
                .await
                .unwrap_err()
                .0,
            StatusCode::INTERNAL_SERVER_ERROR
        );

        // 4. 清除单个字段与清空全部配置
        let cleared_ek = feishu::save_config(
            State(h2.clone()),
            admin_hdr.clone(),
            Json(feishu::SaveHubFeishuConfigReq {
                app_id: None,
                app_secret: None,
                clear_app_secret: false,
                verification_token: None,
                clear_verification_token: false,
                encrypt_key: None,
                clear_encrypt_key: true,
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(cleared_ek["config"]["has_encrypt_key"], false);
        assert_eq!(cleared_ek["capabilities"]["signature_enforced"], false);

        let deleted = feishu::delete_config(State(h2.clone()), admin_hdr).await.unwrap();
        assert_eq!(deleted["config"]["app_id"], "");
        assert_eq!(deleted["config"]["has_app_secret"], false);
        assert_eq!(deleted["capabilities"]["mode"], "reserved");

        drop(h2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn invite_management_validation_list_revoke_and_legacy_migration() {
        // 1. 旧库缺少 revoked_at 列时启动自动无损补列（幂等）
        let legacy = Connection::open_in_memory().unwrap();
        legacy
            .execute_batch(
                "CREATE TABLE invites (
                   code TEXT PRIMARY KEY, created_by TEXT NOT NULL, role TEXT NOT NULL, max_uses INTEGER NOT NULL,
                   used INTEGER NOT NULL DEFAULT 0, expires_at INTEGER NOT NULL, created_at INTEGER NOT NULL
                 );",
            )
            .unwrap();
        ensure_invite_revoked_column(&legacy).unwrap();
        ensure_invite_revoked_column(&legacy).unwrap();

        let h = hub();
        let admin = seed(&h, "owner", "admin");
        let member = seed(&h, "alice", "member");

        // 2. 参数校验与权限校验
        assert_eq!(
            create_invite(State(h.clone()), member.clone(), Json(InviteReq { role: "member".into(), max_uses: 1, ttl_hours: 24, project_ids: vec![] }))
                .await
                .unwrap_err()
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            create_invite(State(h.clone()), admin.clone(), Json(InviteReq { role: "member".into(), max_uses: 0, ttl_hours: 24, project_ids: vec![] }))
                .await
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            create_invite(State(h.clone()), admin.clone(), Json(InviteReq { role: "member".into(), max_uses: 5, ttl_hours: 1000, project_ids: vec![] }))
                .await
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );

        // 3. 创建指定次数与有效期的邀请码，并在列表核对状态
        let created = create_invite(State(h.clone()), admin.clone(), Json(InviteReq { role: "admin".into(), max_uses: 2, ttl_hours: 48, project_ids: vec![] }))
            .await
            .unwrap();
        let code = created["invite"]["code"].as_str().unwrap().to_string();
        assert_eq!(created["invite"]["role"], "admin");
        assert_eq!(created["invite"]["max_uses"], 2);
        assert_eq!(created["invite"]["status"], "active");

        let listed = list_invites(State(h.clone()), admin.clone()).await.unwrap();
        assert_eq!(listed["invites"].as_array().unwrap().len(), 1);
        assert_eq!(listed["invites"][0]["code"], code);
        assert_eq!(listed["invites"][0]["created_by_name"], "owner");
        assert_eq!(listed["invites"][0]["status"], "active");

        // 4. 非管理员不能作废，不存在返回 404
        assert_eq!(revoke_invite(State(h.clone()), member, Path(code.clone())).await.unwrap_err().0, StatusCode::FORBIDDEN);
        assert_eq!(revoke_invite(State(h.clone()), admin.clone(), Path("NO_SUCH".into())).await.unwrap_err().0, StatusCode::NOT_FOUND);

        // 5. 管理员作废邀请码后，状态变为 revoked 且不能再注册
        let revoked = revoke_invite(State(h.clone()), admin.clone(), Path(code.clone())).await.unwrap();
        assert_eq!(revoked["ok"], true);
        assert_eq!(revoked["already_inactive"], false);

        let listed_after = list_invites(State(h.clone()), admin.clone()).await.unwrap();
        assert_eq!(listed_after["invites"][0]["status"], "revoked");
        assert!(listed_after["invites"][0]["revoked_at"].as_i64().is_some());

        let reg_req: SetupReq = serde_json::from_value(json!({
            "username": "charlie",
            "password": "changeme",
            "invite_code": code,
        }))
        .unwrap();
        assert_eq!(register(State(h.clone()), Json(reg_req)).await.unwrap_err().0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn lost_ack_replays_without_duplicate_events() {
        let h = hub();
        let a = seed(&h,"aaa","admin");
        seed(&h,"bbb","member");
        seed_project(&h,"pp","pp","project",&["aaa","bbb"]);
        let key = new_id();
        let send = |title: &str| create_capsule(State(h.clone()), a.clone(), Json(serde_json::from_value(
            json!({"title":title,"request_id":key,"project_id":"pp","to_user":"bbb"})
        ).unwrap()));
        let first = send("hello").await.unwrap();
        let second = send("hello").await.unwrap();
        assert_eq!(first["capsule"]["id"], second["capsule"]["id"]);
        assert_eq!(second["replayed"], true);
        assert_eq!(send("changed").await.unwrap_err().0, StatusCode::CONFLICT);
        assert_eq!(h.db().query_row("SELECT COUNT(*) FROM events", [], |r| r.get::<_,i64>(0)).unwrap(), 1);
    }

    #[tokio::test]
    async fn capsule_category_create_filter_and_compose() {
        let h = hub();
        let a = seed(&h, "alice", "member");
        seed_project(&h, "proj_cat", "cat", "类别项目", &["alice"]);
        let send = |v: Value| create_capsule(State(h.clone()), a.clone(), Json(serde_json::from_value(v).unwrap()));
        let c = send(json!({"project_id": "proj_cat", "category": "bug", "title": "登录白屏"})).await.unwrap();
        assert_eq!((c["capsule"]["title"].as_str(), c["capsule"]["category"].as_str()), (Some("缺陷：登录白屏"), Some("bug")));
        // 旧客户端只带标题前缀也能识别；无前缀保持未分类
        let c = send(json!({"project_id": "proj_cat", "title": "运维: 扩容"})).await.unwrap();
        assert_eq!((c["capsule"]["title"].as_str(), c["capsule"]["category"].as_str()), (Some("运维：扩容"), Some("ops")));
        let c = send(json!({"project_id": "proj_cat", "title": "普通事项"})).await.unwrap();
        assert!(c["capsule"]["category"].is_null());
        assert!(send(json!({"project_id": "proj_cat", "category": "other", "title": "x"})).await.is_err());
        assert!(send(json!({"project_id": "proj_cat", "category": "bug", "title": "缺陷："})).await.is_err());

        for (b, pid) in [("pool", None), ("pool", Some("proj_cat")), ("outbox", None), ("outbox", Some("proj_cat"))] {
            let list = |cat: Option<&str>| list_capsules(State(h.clone()), a.clone(), Query(BoxQuery {
                b: Some(b.into()), project_id: pid.map(str::to_string), category: cat.map(str::to_string), ..Default::default()
            }));
            assert_eq!(list(None).await.unwrap()["total"], 3);
            let bugs = list(Some("bug")).await.unwrap();
            assert_eq!((bugs["total"].as_i64(), bugs["capsules"][0]["title"].as_str()), (Some(1), Some("缺陷：登录白屏")));
            assert!(list(Some("x' OR 1=1")).await.is_err());
        }
    }

    #[test]
    fn capsule_category_backfills_existing_titles_once() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        for (i, t) in ["接力：重构", "【缺陷】白屏", "需求评审纪要"].iter().enumerate() {
            db.execute("INSERT INTO capsules(id,no,from_user,title,body,created_at,updated_at) VALUES (?1,?2,'u',?3,'',7,7)", params![format!("c{i}"), i as i64, t]).unwrap();
        }
        ensure_capsule_category_column(&mut db).unwrap();
        db.execute("UPDATE capsules SET category='ops' WHERE id='c0'", []).unwrap();
        ensure_capsule_category_column(&mut db).unwrap();
        let rows: Vec<(String, Option<String>, i64)> = db.prepare("SELECT title,category,updated_at FROM capsules ORDER BY no").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(rows, vec![
            ("接力：重构".into(), Some("ops".into()), 7),
            ("【缺陷】白屏".into(), Some("bug".into()), 7),
            ("需求评审纪要".into(), None, 7),
        ]);
    }

    #[tokio::test]
    async fn member_deletion_cleans_state_and_preserves_capsules() {
        let h = hub();
        let admin = seed(&h, "owner", "admin");
        let alice = seed(&h, "alice", "member");
        let bob = seed(&h, "bob", "admin");

        // bob 作为管理员发了一个邀请码，且与 alice 互发了胶囊、同步了任务
        let bob_inv = create_invite(State(h.clone()), bob.clone(), Json(InviteReq { role: "member".into(), max_uses: 3, ttl_hours: 24, project_ids: vec![] }))
            .await
            .unwrap();
        let bob_code = bob_inv["invite"]["code"].as_str().unwrap().to_string();

        seed_project(&h, "proj_mem", "member-test", "成员测试项目", &["owner", "alice", "bob"]);
        let cap = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({"to_user": "bob", "project_id": "proj_mem", "title": "历史接力", "body": "内容"})).unwrap()),
        )
        .await
        .unwrap();
        let cap_id = cap["capsule"]["id"].as_str().unwrap().to_string();
        let _ = capsule_comment(State(h.clone()), bob.clone(), Path(cap_id.clone()), Json(CommentReq { body: "收到".into() }))
            .await
            .unwrap();

        // 非管理员与注销自己均被拒绝
        assert_eq!(delete_member(State(h.clone()), alice.clone(), Path("bob".into())).await.unwrap_err().0, StatusCode::FORBIDDEN);
        assert_eq!(delete_member(State(h.clone()), admin.clone(), Path("owner".into())).await.unwrap_err().0, StatusCode::BAD_REQUEST);

        h.db().execute("INSERT INTO capsules(id,no,from_user,to_user,title,body,status,claimed_at,created_at,updated_at,project_id)
            VALUES('claimed',99,'alice','bob','pool','','accepted',1,1,1,'proj_mem')", []).unwrap();
        // 管理员注销 bob
        let res = delete_member(State(h.clone()), admin.clone(), Path("bob".into())).await.unwrap();
        assert_eq!(res["ok"], true);
        assert!(h.auth(&bob).is_err());

        // 通讯录不再包含 bob
        let cts = contacts(State(h.clone()), admin.clone()).await.unwrap();
        assert!(!cts["users"].as_array().unwrap().iter().any(|u| u["id"] == "bob"));

        // bob 发出的邀请码自动作废
        let invs = list_invites(State(h.clone()), admin.clone()).await.unwrap();
        let bob_inv_row = invs["invites"].as_array().unwrap().iter().find(|i| i["code"] == bob_code).unwrap();
        assert_eq!(bob_inv_row["status"], "revoked");
        assert_eq!(bob_inv_row["created_by_name"], "已注销成员");

        // alice 仍能正常查看与 bob 的历史胶囊与评论
        let cap_detail = get_capsule(State(h.clone()), alice.clone(), Path(cap_id.clone()), Query(CapsuleDetailQuery::default())).await.unwrap();
        assert_eq!(cap_detail["capsule"]["status"], "declined");
        assert!(h.db().query_row("SELECT status='pool' AND to_user IS NULL AND claimed_at IS NULL FROM capsules WHERE id='claimed'", [], |r| r.get::<_,bool>(0)).unwrap());
        assert_eq!(cap_detail["capsule"]["to_name"], "已注销成员");
        assert_eq!(cap_detail["events"][0]["user_name"], "已注销成员");

        // 注销后的用户名可被新成员通过新邀请码重新注册
        let new_inv = create_invite(State(h.clone()), admin.clone(), Json(InviteReq { role: "member".into(), max_uses: 1, ttl_hours: 24, project_ids: vec![] }))
            .await
            .unwrap();
        let new_code = new_inv["invite"]["code"].as_str().unwrap().to_string();
        let rejoin: SetupReq = serde_json::from_value(json!({
            "username": "bob",
            "password": "changeme",
            "display_name": "Bob New",
            "invite_code": new_code,
        }))
        .unwrap();
        let rejoined = register(State(h.clone()), Json(rejoin)).await.unwrap();
        assert_eq!(rejoined["user"]["username"], "bob");
    }

    #[tokio::test]
    async fn multi_project_isolation_403_and_invite_preauth() {
        let h = hub();
        let admin = seed(&h, "owner", "admin");

        let pa = projects::create_project(
            State(h.clone()),
            admin.clone(),
            Json(projects::CreateProjectReq {
                name: "核心后端".into(),
                slug: Some("core-api".into()),
                remote_url: Some("https://git.example.com/org/core-api.git".into()),
                visibility: Some("private".into()),
                drift_policy: None,
            }),
        )
        .await
        .unwrap();
        let pa_id = pa["project"]["id"].as_str().unwrap().to_string();

        let pb = projects::create_project(
            State(h.clone()),
            admin.clone(),
            Json(projects::CreateProjectReq {
                name: "财务中台".into(),
                slug: Some("finance".into()),
                remote_url: Some("https://git.example.com/org/finance.git".into()),
                visibility: Some("private".into()),
                drift_policy: None,
            }),
        )
        .await
        .unwrap();
        let pb_id = pb["project"]["id"].as_str().unwrap().to_string();

        let ppub = projects::create_project(
            State(h.clone()),
            admin.clone(),
            Json(projects::CreateProjectReq {
                name: "公共规范".into(),
                slug: Some("shared".into()),
                remote_url: None,
                visibility: Some("team".into()),
                drift_policy: None,
            }),
        )
        .await
        .unwrap();
        let ppub_id = ppub["project"]["id"].as_str().unwrap().to_string();

        // 邀请码预授权进 core-api
        let inv_a = create_invite(
            State(h.clone()),
            admin.clone(),
            Json(InviteReq { role: "member".into(), max_uses: 2, ttl_hours: 24, project_ids: vec![pa_id.clone()] }),
        )
        .await
        .unwrap();
        let code_a = inv_a["invite"]["code"].as_str().unwrap().to_string();
        assert_eq!(inv_a["invite"]["project_ids"], json!([pa_id]));

        let alice_reg = register(
            State(h.clone()),
            Json(serde_json::from_value(json!({"username": "alice", "password": "changeme", "invite_code": code_a})).unwrap()),
        )
        .await
        .unwrap();
        let alice_id = alice_reg["user"]["id"].as_str().unwrap().to_string();
        let alice = headers(alice_reg["token"].as_str().unwrap());

        let bob = seed(&h, "bob", "member");
        let _ = projects::upsert_project_member(
            State(h.clone()),
            admin.clone(),
            Path(pb_id.clone()),
            Json(projects::AddProjectMemberReq { user_id: "bob".into(), project_role: Some("developer".into()) }),
        )
        .await
        .unwrap();

        // 1. Alice 只能看见 core-api 与公共项目，看不见 finance；?all=1 对非管理员无效
        let alice_projs = projects::list_projects(
            State(h.clone()),
            alice.clone(),
            Query(projects::ListProjectsQuery { all: Some(true), include_archived: None }),
        )
        .await
        .unwrap();
        let ids: Vec<&str> = alice_projs["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&pa_id.as_str()));
        assert!(ids.contains(&ppub_id.as_str()));
        assert!(!ids.contains(&pb_id.as_str()));

        // 非项目成员查看私有项目成员列表返回 403
        assert_eq!(
            projects::list_project_members(State(h.clone()), alice.clone(), Path(pb_id.clone()))
                .await
                .unwrap_err()
                .0,
            StatusCode::FORBIDDEN
        );

        // 2. 团队协作动态严格按项目隔离：非成员查询他项目动态返回 403
        assert_eq!(
            team_activity(
                State(h.clone()),
                bob.clone(),
                Query(ActivityQuery { project_id: Some(pa_id.clone()), ..Default::default() }),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );

        // 3. 胶囊严格隔离：接收人不在项目内返 403；移除项目成员后历史项目胶囊即刻不可读
        assert_eq!(
            create_capsule(
                State(h.clone()),
                alice.clone(),
                Json(serde_json::from_value(json!({"to_user": "bob", "title": "跨项目接力", "project_id": pa_id})).unwrap()),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );
        let _ = projects::upsert_project_member(
            State(h.clone()),
            admin.clone(),
            Path(pa_id.clone()),
            Json(projects::AddProjectMemberReq { user_id: "bob".into(), project_role: Some("developer".into()) }),
        )
        .await
        .unwrap();
        let cap = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({"to_user": "bob", "title": "项目内接力", "project_id": pa_id})).unwrap()),
        )
        .await
        .unwrap();
        let cap_id = cap["capsule"]["id"].as_str().unwrap().to_string();
        assert_eq!(cap["capsule"]["project_id"], pa_id);

        // 移除 Bob 后 Bob 既查不到该胶囊详情也看不到列表
        let _ = projects::remove_project_member(State(h.clone()), admin.clone(), Path((pa_id.clone(), "bob".into())))
            .await
            .unwrap();
        assert_eq!(
            get_capsule(State(h.clone()), bob.clone(), Path(cap_id.clone()), Query(CapsuleDetailQuery::default())).await.unwrap_err().0,
            StatusCode::FORBIDDEN
        );
        let bob_inbox = list_capsules(State(h.clone()), bob.clone(), Query(BoxQuery { b: Some("inbox".into()), project_id: None, ..Default::default() }))
            .await
            .unwrap();
        assert!(bob_inbox["capsules"].as_array().unwrap().is_empty());

        // Alice 仍在项目内，仍可查看
        let alice_cap = get_capsule(State(h.clone()), alice.clone(), Path(cap_id), Query(CapsuleDetailQuery::default())).await.unwrap();
        assert_eq!(alice_cap["capsule"]["from_user"], alice_id);
    }

    #[test]
    fn legacy_single_team_db_migrates_to_default_project_losslessly() {
        let dir = std::env::temp_dir().join(format!("dp-hub-legacy-m1-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("hub.db");

        // 构造 M1 之前的旧库结构与数据（无 hub_projects / project_id / project_ids_json / team_meta）
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.execute_batch(ACCESS_SCHEMA).unwrap();
            conn.execute_batch(feishu::FEISHU_SCHEMA).unwrap();
            conn.execute("INSERT INTO users VALUES ('u1','owner','管理员','hash','admin',10,NULL)", []).unwrap();
            conn.execute("INSERT INTO users VALUES ('u2','alice','爱丽丝','hash','member',20,NULL)", []).unwrap();
            conn.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,status,created_at,updated_at) VALUES ('c1',1,'u1','u2','旧胶囊','内容','open',100,100)",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO team_tasks(user_id,id,title,status,archived,last_activity_at,updated_at) VALUES ('u2','t1','旧任务','active',0,200,200)",
                [],
            )
            .unwrap();
        }

        // 启动升级
        let h = Hub::open(&db_path).unwrap();
        let db = h.db();
        let (team_id, team_name) = projects::load_team_meta(&db).unwrap();
        assert!(!team_id.is_empty());
        assert_eq!(team_name, "我的团队");

        let (def_id, def_slug): (String, String) = db
            .query_row("SELECT id, slug FROM hub_projects", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(def_slug, "default");

        let member_count: i64 = db
            .query_row("SELECT COUNT(*) FROM hub_project_members WHERE project_id=?1", [&def_id], |r| r.get(0))
            .unwrap();
        assert_eq!(member_count, 2);

        let cap_pid: String = db.query_row("SELECT project_id FROM capsules WHERE id='c1'", [], |r| r.get(0)).unwrap();
        let task_pid: String = db.query_row("SELECT project_id FROM team_tasks WHERE id='t1'", [], |r| r.get(0)).unwrap();
        assert_eq!(cap_pid, def_id);
        assert_eq!(task_pid, def_id);

        drop(db);
        drop(h);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn non_dev_can_submit_capsule_directly_to_project_pool() {
        let h = hub();
        let admin = seed(&h, "admin", "admin");
        let pm = seed(&h, "pm", "member");
        let dev = seed(&h, "dev", "member");

        let p = projects::create_project(
            State(h.clone()),
            admin.clone(),
            Json(projects::CreateProjectReq {
                name: "商城系统".into(),
                slug: Some("mall".into()),
                remote_url: None,
                visibility: Some("private".into()),
                drift_policy: None,
            }),
        )
        .await
        .unwrap();
        let pid = p["project"]["id"].as_str().unwrap().to_string();
        for uid in ["pm", "dev"] {
            let _ = projects::upsert_project_member(
                State(h.clone()),
                admin.clone(),
                Path(pid.clone()),
                Json(projects::AddProjectMemberReq { user_id: uid.into(), project_role: Some("developer".into()) }),
            )
            .await
            .unwrap();
        }

        // 不指定接收人且未选项目被拒绝
        let err = create_capsule(
            State(h.clone()),
            pm.clone(),
            Json(serde_json::from_value(json!({"title": "无项目提单"})).unwrap()),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::BAD_REQUEST);

        // 选定中心团队项目后，不指定具体接收人即可直投项目待认领池
        let created = create_capsule(
            State(h.clone()),
            pm.clone(),
            Json(serde_json::from_value(json!({
                "to_user": null,
                "project_id": pid,
                "title": "下单页优惠券叠加异常",
                "body": "满减与新人券同时勾选时价格未重算"
            })).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(created["capsule"]["status"], "pool");
        assert!(created["capsule"]["to_user"].is_null());

        // 研发可在项目待认领池看到该提单
        let pool = list_capsules(
            State(h.clone()),
            dev.clone(),
            Query(BoxQuery { b: Some("pool".into()), project_id: Some(pid), ..Default::default() }),
        )
        .await
        .unwrap();
        let items = pool["capsules"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["title"], "下单页优惠券叠加异常");
    }

    #[tokio::test]
    async fn http_project_create_creator_membership_and_bool_query_params() {
        let h = hub();
        let admin_token = {
            let db = h.db();
            db.execute("INSERT INTO users VALUES ('admin1','admin1','管理员','changeme','admin',0,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('mem1','mem1','成员','changeme','member',0,NULL)", []).unwrap();
            h.issue_token(&db, "admin1", None).unwrap()
        };
        let member_token = {
            let db = h.db();
            h.issue_token(&db, "mem1", None).unwrap()
        };

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app(h).into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. 管理员创建私有项目：创建者应自动成为项目维护者成员
        let created_resp = client
            .post(format!("{base}/api/projects"))
            .bearer_auth(&admin_token)
            .json(&json!({
                "name": "订单中心",
                "slug": "order-hub",
                "visibility": "private"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(created_resp.status(), reqwest::StatusCode::OK);
        let created: Value = created_resp.json().await.unwrap();
        let pid = created["project"]["id"].as_str().unwrap().to_string();
        assert_eq!(created["project"]["my_role"], "maintainer");
        assert_eq!(created["project"]["is_member"], true);
        assert_eq!(created["project"]["member_count"], 1);

        // 核对成员接口包含创建者（maintainer）
        let mem_resp = client
            .get(format!("{base}/api/projects/{pid}/members"))
            .bearer_auth(&admin_token)
            .send()
            .await
            .unwrap();
        assert_eq!(mem_resp.status(), reqwest::StatusCode::OK);
        let mem_json: Value = mem_resp.json().await.unwrap();
        let members = mem_json["members"].as_array().unwrap();
        assert_eq!(members.len(), 1);
        assert_eq!(members[0]["user_id"], "admin1");
        assert_eq!(members[0]["project_role"], "maintainer");

        // 2. 经真实 HTTP Query 反序列化校验 ?all=1 / ?all=true / ?all=0 / ?all=false / 无参数
        for path in [
            "/api/projects",
            "/api/projects?all=1",
            "/api/projects?all=true",
            "/api/projects?all=0",
            "/api/projects?all=false",
        ] {
            let r = client
                .get(format!("{base}{path}"))
                .bearer_auth(&admin_token)
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), reqwest::StatusCode::OK, "path={path}");
            let body: Value = r.json().await.unwrap();
            let list = body["projects"].as_array().unwrap();
            assert_eq!(list.len(), 1, "path={path}");
            assert_eq!(list[0]["id"], pid, "path={path}");
            assert_eq!(list[0]["my_role"], "maintainer", "path={path}");
            assert_eq!(list[0]["is_member"], true, "path={path}");
        }

        // 非管理员传 ?all=1 返回 200 但仍严格隔离未授权私有项目
        let mem_list = client
            .get(format!("{base}/api/projects?all=1"))
            .bearer_auth(&member_token)
            .send()
            .await
            .unwrap();
        assert_eq!(mem_list.status(), reqwest::StatusCode::OK);
        let mem_body: Value = mem_list.json().await.unwrap();
        assert!(mem_body["projects"].as_array().unwrap().is_empty());

        // 非法布尔值仍返回 400
        let bad_q = client
            .get(format!("{base}/api/projects?all=invalid"))
            .bearer_auth(&admin_token)
            .send()
            .await
            .unwrap();
        assert_eq!(bad_q.status(), reqwest::StatusCode::BAD_REQUEST);

        // 3. 归档后验证 include_archived=1 / true 均正常生效
        let del = client
            .delete(format!("{base}/api/projects/{pid}"))
            .bearer_auth(&admin_token)
            .send()
            .await
            .unwrap();
        assert_eq!(del.status(), reqwest::StatusCode::OK);

        let active_only: Value = client
            .get(format!("{base}/api/projects?all=1"))
            .bearer_auth(&admin_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(active_only["projects"].as_array().unwrap().is_empty());

        for path in [
            "/api/projects?all=1&include_archived=1",
            "/api/projects?all=true&include_archived=true",
        ] {
            let r = client
                .get(format!("{base}{path}"))
                .bearer_auth(&admin_token)
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), reqwest::StatusCode::OK, "path={path}");
            let body: Value = r.json().await.unwrap();
            assert_eq!(body["projects"].as_array().unwrap().len(), 1, "path={path}");
        }

        // 4. 顺带回归 /api/kb/entries?include_content=1 / true / 0
        let kb_put = client
            .post(format!("{base}/api/kb/entries"))
            .bearer_auth(&admin_token)
            .json(&json!({
                "scope": "team",
                "path": "docs/rules.md",
                "title": "研发规范",
                "content": "# 团队规范正文"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(kb_put.status(), reqwest::StatusCode::OK);

        for path in [
            "/api/kb/entries?include_content=1",
            "/api/kb/entries?include_content=true",
        ] {
            let r = client
                .get(format!("{base}{path}"))
                .bearer_auth(&admin_token)
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), reqwest::StatusCode::OK, "path={path}");
            let body: Value = r.json().await.unwrap();
            let entries = body["entries"].as_array().unwrap();
            assert_eq!(entries.len(), 1, "path={path}");
            assert_eq!(entries[0]["content"], "# 团队规范正文", "path={path}");
        }

        let kb_no_content = client
            .get(format!("{base}/api/kb/entries?include_content=0"))
            .bearer_auth(&admin_token)
            .send()
            .await
            .unwrap();
        assert_eq!(kb_no_content.status(), reqwest::StatusCode::OK);
        let kb_nc_body: Value = kb_no_content.json().await.unwrap();
        assert!(kb_nc_body["entries"][0]["content"].is_null());

        srv.abort();
    }

    #[tokio::test]
    async fn new_hub_setup_does_not_create_default_project_even_after_reopen() {
        let dir = std::env::temp_dir().join(format!("dp-hub-no-default-{}", new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("hub.db");

        let tok = {
            let h = Hub::open(&db_path).unwrap();
            let res = create_user(&h, &signup("owner"), true).unwrap();
            let cnt: i64 = h.db().query_row("SELECT COUNT(*) FROM hub_projects", [], |r| r.get(0)).unwrap();
            assert_eq!(cnt, 0, "新 Hub 初始化不得自动创建默认项目");
            res["token"].as_str().unwrap().to_string()
        };

        // 重启重新打开 DB 后依然不会偷偷生成 #default
        let h2 = Hub::open(&db_path).unwrap();
        let cnt2: i64 = h2.db().query_row("SELECT COUNT(*) FROM hub_projects", [], |r| r.get(0)).unwrap();
        assert_eq!(cnt2, 0, "新 Hub 重启后不得回填创建 #default");
        let list = projects::list_projects(
            State(h2.clone()),
            headers(&tok),
            Query(projects::ListProjectsQuery { all: Some(true), include_archived: Some(true) }),
        )
        .await
        .unwrap();
        assert!(list["projects"].as_array().unwrap().is_empty());

        drop(h2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn upgrade_archives_empty_default_project_and_preserves_non_empty_default() {
        // 辅助：构造升级前的 M1+ 已有 Hub DB（带 #default，尚未运行 archive_empty_default_project_v1）
        let make_existing_hub_db = |tag: &str| -> (std::path::PathBuf, std::path::PathBuf) {
            let dir = std::env::temp_dir().join(format!("dp-hub-upg-{tag}-{}", new_id()));
            std::fs::create_dir_all(&dir).unwrap();
            let db_path = dir.join("hub.db");
            let mut conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.execute_batch(ACCESS_SCHEMA).unwrap();
            conn.execute_batch(feishu::FEISHU_SCHEMA).unwrap();
            feishu::ensure_feishu_bot_columns(&conn).unwrap();
            ensure_capsule_context_column(&conn).unwrap();
            ensure_invite_revoked_column(&conn).unwrap();
            projects::ensure_project_migrations(&conn).unwrap();
            feishu_sync::ensure_m3_migrations(&mut conn).unwrap();
            kb::ensure_kb_migrations(&mut conn, &db_path).unwrap();
            conn.execute("INSERT INTO users VALUES ('u1','owner','管理员','hash','admin',10,NULL)", []).unwrap();
            conn.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,archived_at,created_by,created_at,updated_at)
                 VALUES ('p_def','default','默认项目','private',NULL,'u1',10,10)",
                [],
            )
            .unwrap();
            conn.execute("INSERT INTO hub_project_members VALUES ('p_def','u1','maintainer',10)", []).unwrap();
            (dir, db_path)
        };

        // 场景 A：空 #default 升级时自动归档隐藏；管理员手动恢复后重启不重复归档
        {
            let (dir, db_path) = make_existing_hub_db("empty");
            let h = Hub::open(&db_path).unwrap();
            let admin_tok = {
                let db = h.db();
                let archived_at: Option<i64> = db
                    .query_row("SELECT archived_at FROM hub_projects WHERE id='p_def'", [], |r| r.get(0))
                    .unwrap();
                assert!(archived_at.is_some(), "空默认项目升级后应自动归档");
                h.issue_token(&db, "u1", None).unwrap()
            };
            let admin_h = headers(&admin_tok);
            let active = projects::list_projects(
                State(h.clone()),
                admin_h.clone(),
                Query(projects::ListProjectsQuery { all: Some(true), include_archived: None }),
            )
            .await
            .unwrap();
            assert!(active["projects"].as_array().unwrap().is_empty());

            let with_arch = projects::list_projects(
                State(h.clone()),
                admin_h.clone(),
                Query(projects::ListProjectsQuery { all: Some(true), include_archived: Some(true) }),
            )
            .await
            .unwrap();
            assert_eq!(with_arch["projects"].as_array().unwrap().len(), 1);

            // 管理员手动取消归档后重启，不应被再次归档
            let _ = projects::update_project(
                State(h.clone()),
                admin_h,
                Path("p_def".into()),
                Json(projects::UpdateProjectReq { archived: Some(false), ..Default::default() }),
            )
            .await
            .unwrap();
            drop(h);

            let h2 = Hub::open(&db_path).unwrap();
            let archived_after: Option<i64> = h2
                .db()
                .query_row("SELECT archived_at FROM hub_projects WHERE id='p_def'", [], |r| r.get(0))
                .unwrap();
            assert!(archived_after.is_none(), "管理员手动恢复后重启不应重新归档");
            drop(h2);
            let _ = std::fs::remove_dir_all(&dir);
        }

        // 场景 B：#default 有胶囊数据 -> 保留不归档
        {
            let (dir, db_path) = make_existing_hub_db("capsule");
            {
                let conn = Connection::open(&db_path).unwrap();
                conn.execute(
                    "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,created_at,updated_at)
                     VALUES ('c1',1,'u1',NULL,'历史提单','','p_def','pool',100,100)",
                    [],
                )
                .unwrap();
            }
            let h = Hub::open(&db_path).unwrap();
            let arch: Option<i64> = h
                .db()
                .query_row("SELECT archived_at FROM hub_projects WHERE id='p_def'", [], |r| r.get(0))
                .unwrap();
            assert!(arch.is_none(), "有胶囊/提单数据时应保留 #default");
            drop(h);
            let _ = std::fs::remove_dir_all(&dir);
        }

        // 场景 C：#default 有知识库数据 -> 保留不归档
        {
            let (dir, db_path) = make_existing_hub_db("kb");
            {
                let conn = Connection::open(&db_path).unwrap();
                conn.execute(
                    "INSERT OR IGNORE INTO hub_kb_blobs(content_sha256,content,byte_len,created_at) VALUES ('sha','正文',6,100)",
                    [],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO hub_kb_entries(id,scope,project_id,env_key,path,source_kind,title,content_sha256,updated_by,created_at,updated_at)
                     VALUES ('kb1','project','p_def','','docs/a.md','manual','规范','sha','u1',100,100)",
                    [],
                )
                .unwrap();
            }
            let h = Hub::open(&db_path).unwrap();
            let arch: Option<i64> = h
                .db()
                .query_row("SELECT archived_at FROM hub_projects WHERE id='p_def'", [], |r| r.get(0))
                .unwrap();
            assert!(arch.is_none(), "有知识库数据时应保留 #default");
            drop(h);
            let _ = std::fs::remove_dir_all(&dir);
        }

        // 场景 D：#default 有飞书提单源绑定 -> 保留不归档
        {
            let (dir, db_path) = make_existing_hub_db("feishu");
            {
                let conn = Connection::open(&db_path).unwrap();
                conn.execute(
                    "INSERT INTO hub_feishu_bindings(id,project_id,doc_url,doc_type,doc_token,table_id,kind,title,created_by,created_at,updated_at)
                     VALUES ('b1','p_def','https://acme.feishu.cn/base/App1','bitable','App1','tbl1','buglist','缺陷表','u1',100,100)",
                    [],
                )
                .unwrap();
            }
            let h = Hub::open(&db_path).unwrap();
            let arch: Option<i64> = h
                .db()
                .query_row("SELECT archived_at FROM hub_projects WHERE id='p_def'", [], |r| r.get(0))
                .unwrap();
            assert!(arch.is_none(), "有飞书提单源绑定时应保留 #default");
            drop(h);
            let _ = std::fs::remove_dir_all(&dir);
        }

        // 场景 E：旧单团队库仅有用户、无历史胶囊/任务/派活记录 -> 不自动建 #default
        {
            let dir = std::env::temp_dir().join(format!("dp-hub-legacy-nodata-{}", new_id()));
            std::fs::create_dir_all(&dir).unwrap();
            let db_path = dir.join("hub.db");
            {
                let conn = Connection::open(&db_path).unwrap();
                conn.execute_batch(SCHEMA).unwrap();
                conn.execute_batch(ACCESS_SCHEMA).unwrap();
                conn.execute_batch(feishu::FEISHU_SCHEMA).unwrap();
                conn.execute("INSERT INTO users VALUES ('u1','owner','管理员','hash','admin',10,NULL)", []).unwrap();
            }
            let h = Hub::open(&db_path).unwrap();
            let cnt: i64 = h.db().query_row("SELECT COUNT(*) FROM hub_projects", [], |r| r.get(0)).unwrap();
            assert_eq!(cnt, 0, "无遗留数据的旧库升级不应生成 #default");
            drop(h);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[tokio::test]
    async fn unspecified_project_capsule_and_pool_never_fall_back_to_default_and_use_recent_or_require_selection() {
        let h = hub();
        let _owner = seed(&h, "owner", "admin");
        let alice = seed(&h, "alice", "member");
        let _bob = seed(&h, "bob", "member");
        let pm = seed(&h, "pm", "member");

        // 保留的有数据 #default（创建时间最早），外加两个正常项目 proj_a 与 proj_b
        seed_project(&h, "p_def", "default", "默认项目", &["owner", "alice", "bob", "pm"]);
        seed_project(&h, "proj_a", "alpha", "Alpha 业务", &["owner", "alice", "bob", "pm"]);
        seed_project(&h, "proj_b", "beta", "Beta 业务", &["owner", "alice", "pm"]);
        h.db()
            .execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,created_at,updated_at)
                 VALUES ('c_legacy',1,'alice','bob','历史默认项目胶囊','','p_def','open',100,100)",
                [],
            )
            .unwrap();
        h.db()
            .execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,created_at,updated_at)
                 VALUES ('c_legacy_pm',2,'pm',NULL,'历史默认项目提单','','p_def','pool',101,101)",
                [],
            )
            .unwrap();

        // 列表排序应将正常项目排在历史 #default 之前
        let listed = projects::list_projects(
            State(h.clone()),
            alice.clone(),
            Query(projects::ListProjectsQuery::default()),
        )
        .await
        .unwrap();
        let slugs: Vec<&str> = listed["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["slug"].as_str().unwrap())
            .collect();
        assert_eq!(slugs.last().copied(), Some("default"));

        // 1. 仅在 #default 有历史数据时，未指定项目的定向胶囊与待认领池提单都必须要求选项目（绝不落 #default）
        let err_pool = create_capsule(
            State(h.clone()),
            pm.clone(),
            Json(serde_json::from_value(json!({"title": "未选项目的提单"})).unwrap()),
        )
        .await
        .unwrap_err();
        assert_eq!(err_pool.0, StatusCode::BAD_REQUEST);

        let err_dir = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({"to_user": "bob", "title": "未选项目的胶囊"})).unwrap()),
        )
        .await
        .unwrap_err();
        assert_eq!(err_dir.0, StatusCode::BAD_REQUEST);

        // 2. Alice 显式在 proj_a 发胶囊后，再次未指定项目发胶囊自动落用户最近项目 proj_a
        let c_a = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({"to_user": "bob", "project_id": "proj_a", "title": "明确发给 Alpha"})).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(c_a["capsule"]["project_id"], "proj_a");

        let c_recent_a = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({"to_user": "bob", "title": "未指定项目应落 Alpha"})).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(c_recent_a["capsule"]["project_id"], "proj_a");

        // 3. Alice 在 proj_b（Bob 无权访问）提交待认领池提单后：
        //    - 未指定项目的待认领池提单落最新项目 proj_b；
        //    - 未指定项目且发给 Bob 的定向胶囊应落双方均有权的最近项目 proj_a（而非越权 403 或落 #default）
        let _ = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({"project_id": "proj_b", "title": "明确提单到 Beta"})).unwrap()),
        )
        .await
        .unwrap();

        let pool_recent_b = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({"title": "未指定项目提单应落 Beta"})).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(pool_recent_b["capsule"]["project_id"], "proj_b");
        assert_eq!(pool_recent_b["capsule"]["status"], "pool");

        let dir_to_bob = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({"to_user": "bob", "title": "发给 Bob 应落双方可访问的 Alpha"})).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(dir_to_bob["capsule"]["project_id"], "proj_a");

        // 4. 显式指定保留的 #default 仍允许，但之后未指定项目的新内容仍不以 #default 为默认落点
        let explicit_def = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({"project_id": "p_def", "title": "显式补录历史默认项目"})).unwrap()),
        )
        .await
        .unwrap();
        assert_eq!(explicit_def["capsule"]["project_id"], "p_def");

        let after_def = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({"title": "之后未指定项目仍不落默认项目"})).unwrap()),
        )
        .await
        .unwrap();
        assert_ne!(after_def["capsule"]["project_id"], "p_def");
        // 最近一次非默认项目活动是上一步发给 Bob 落入的 proj_a
        assert_eq!(after_def["capsule"]["project_id"], "proj_a");
    }

    #[tokio::test]
    async fn pool_capsule_deletion_enforces_initiator_or_admin_and_unclaimed_guard() {
        let h = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let auth = |tok: &str| {
            let mut hm = HeaderMap::new();
            hm.insert("authorization", format!("Bearer {tok}").parse().unwrap());
            hm
        };
        let (admin, alice, bob) = {
            let db = h.db();
            db.execute("INSERT INTO users VALUES ('u_admin','admin','管理员','h','admin',0,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('u_alice','alice','爱丽丝','h','member',0,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('u_bob','bob','鲍勃','h','member',0,NULL)", []).unwrap();
            db.execute(
                "INSERT INTO hub_projects(id,name,slug,visibility,created_by,created_at,updated_at)
                 VALUES ('p1','主项目','main-app','team','u_admin',100,100)",
                [],
            )
            .unwrap();
            (
                auth(&h.issue_token(&db, "u_admin", None).unwrap()),
                auth(&h.issue_token(&db, "u_alice", None).unwrap()),
                auth(&h.issue_token(&db, "u_bob", None).unwrap()),
            )
        };

        // 1. Alice 发起一条未认领胶囊池任务 #1
        let c1 = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({"project_id": "p1", "title": "池任务一"})).unwrap()),
        )
        .await
        .unwrap();
        let id1 = c1["capsule"]["id"].as_str().unwrap().to_string();

        // 非发起人且非管理员 Bob 删除 -> 403 FORBIDDEN
        let err_bob = delete_capsule(State(h.clone()), bob.clone(), Path(id1.clone())).await.unwrap_err();
        assert_eq!(err_bob.0, StatusCode::FORBIDDEN);

        // 发起人 Alice 删除自己的未认领任务 -> 200 OK
        let ok_alice = delete_capsule(State(h.clone()), alice.clone(), Path(id1.clone())).await.unwrap();
        assert_eq!(ok_alice["ok"], true);
        assert_eq!(ok_alice["deleted_id"], id1);

        // 2. Alice 发起第二条未认领胶囊池任务 #2 -> 团队管理员可删
        let c2 = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({"project_id": "p1", "title": "池任务二"})).unwrap()),
        )
        .await
        .unwrap();
        let id2 = c2["capsule"]["id"].as_str().unwrap().to_string();
        let ok_admin = delete_capsule(State(h.clone()), admin.clone(), Path(id2.clone())).await.unwrap();
        assert_eq!(ok_admin["ok"], true);

        // 3. Alice 发起第三条未认领任务 #3，Bob 认领后 -> 发起人与管理员均不可删除（409 CONFLICT）
        let c3 = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({"project_id": "p1", "title": "池任务三"})).unwrap()),
        )
        .await
        .unwrap();
        let id3 = c3["capsule"]["id"].as_str().unwrap().to_string();
        let _ = claim_capsule(State(h.clone()), bob.clone(), Path(id3.clone())).await.unwrap();

        let err_claimed_initiator = delete_capsule(State(h.clone()), alice.clone(), Path(id3.clone())).await.unwrap_err();
        assert_eq!(err_claimed_initiator.0, StatusCode::CONFLICT);
        let err_claimed_admin = delete_capsule(State(h.clone()), admin.clone(), Path(id3.clone())).await.unwrap_err();
        assert_eq!(err_claimed_admin.0, StatusCode::CONFLICT);

        // 4. 定向指派任务（非池项）同样不可通过池删除接口删除（409 CONFLICT）
        let c4 = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({"project_id": "p1", "to_user": "u_bob", "title": "定向任务"})).unwrap()),
        )
        .await
        .unwrap();
        let id4 = c4["capsule"]["id"].as_str().unwrap().to_string();
        let err_directed = delete_capsule(State(h.clone()), admin.clone(), Path(id4)).await.unwrap_err();
        assert_eq!(err_directed.0, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn team_commit_hook_policy_is_admin_only_and_persisted() {
        let h = hub();
        let admin = seed(&h, "admin", "admin");
        let member = seed(&h, "alice", "member");

        // 默认不强制
        let meta0 = projects::get_team_meta(State(h.clone()), member.clone()).await.unwrap();
        assert_eq!(meta0["require_commit_hook"], false);

        // 普通成员不可修改团队强制策略（403 FORBIDDEN）
        let err = projects::update_team_meta(
            State(h.clone()),
            member.clone(),
            Json(projects::UpdateTeamReq {
                name: None,
                require_commit_hook: Some(true),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::FORBIDDEN);

        // 普通成员不可改名；管理员改名后成员收到广播并能读到新名称
        let rename = |name: &str| Json(projects::UpdateTeamReq { name: Some(name.into()), require_commit_hook: None });
        let err = projects::update_team_meta(State(h.clone()), member.clone(), rename("越权")).await.unwrap_err();
        assert_eq!(err.0, StatusCode::FORBIDDEN);
        assert!(projects::update_team_meta(State(h.clone()), admin.clone(), rename("  ")).await.is_err());
        let mut signals = h.stream.subscribe();
        projects::update_team_meta(State(h.clone()), admin.clone(), rename(" 平台组 ")).await.unwrap();
        assert!(signals.try_recv().is_ok(), "改名应广播给在线成员");
        assert_eq!(projects::get_team_meta(State(h.clone()), member.clone()).await.unwrap()["name"], "平台组");

        // 管理员开启强制策略（无需重传团队名称）
        let updated = projects::update_team_meta(
            State(h.clone()),
            admin.clone(),
            Json(projects::UpdateTeamReq {
                name: None,
                require_commit_hook: Some(true),
            }),
        )
        .await
        .unwrap();
        assert_eq!(updated["ok"], true);
        assert_eq!(updated["require_commit_hook"], true);

        // 成员可读到最新强制策略
        let meta1 = projects::get_team_meta(State(h.clone()), member.clone()).await.unwrap();
        assert_eq!(meta1["require_commit_hook"], true);

        // 管理员关闭强制策略
        let off = projects::update_team_meta(
            State(h.clone()),
            admin.clone(),
            Json(projects::UpdateTeamReq {
                name: Some("研发团队".into()),
                require_commit_hook: Some(false),
            }),
        )
        .await
        .unwrap();
        assert_eq!(off["name"], "研发团队");
        assert_eq!(off["require_commit_hook"], false);
    }

    #[tokio::test]
    async fn project_drift_policy_defaults_warn_confirm_and_requires_admin_to_enforce() {
        let h = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let auth = |tok: &str| {
            let mut hm = HeaderMap::new();
            hm.insert("authorization", format!("Bearer {tok}").parse().unwrap());
            hm
        };
        let (admin, maintainer, member) = {
            let db = h.db();
            db.execute("INSERT INTO users VALUES ('u_admin','admin','管理员','h','admin',0,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('u_maint','maint','维护者','h','member',0,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('u_mem','mem','成员','h','member',0,NULL)", []).unwrap();
            (
                auth(&h.issue_token(&db, "u_admin", None).unwrap()),
                auth(&h.issue_token(&db, "u_maint", None).unwrap()),
                auth(&h.issue_token(&db, "u_mem", None).unwrap()),
            )
        };

        // 创建项目默认 warn_confirm
        let created = projects::create_project(
            State(h.clone()),
            admin.clone(),
            Json(projects::CreateProjectReq {
                name: "订单中心".into(),
                slug: Some("order".into()),
                remote_url: None,
                visibility: Some("team".into()),
                drift_policy: None,
            }),
        )
        .await
        .unwrap();
        let pid = created["project"]["id"].as_str().unwrap().to_string();
        assert_eq!(created["project"]["drift_policy"], "warn_confirm");

        // 设为项目 maintainer 的普通成员也不能修改 drift_policy -> 403
        {
            let db = h.db();
            db.execute(
                "INSERT INTO hub_project_members VALUES (?1,'u_maint','maintainer',100)",
                [&pid],
            )
            .unwrap();
        }
        let err_maint = projects::update_project(
            State(h.clone()),
            maintainer.clone(),
            Path(pid.clone()),
            Json(projects::UpdateProjectReq {
                drift_policy: Some("block".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err_maint.0, StatusCode::FORBIDDEN);

        let err_mem = projects::update_project(
            State(h.clone()),
            member.clone(),
            Path(pid.clone()),
            Json(projects::UpdateProjectReq {
                drift_policy: Some("block".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err_mem.0, StatusCode::FORBIDDEN);

        // 管理员设为强制阻断 -> 200 且列表下发一致
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = app(h.clone()).into_make_service_with_connect_info::<SocketAddr>();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let response = reqwest::Client::new()
            .put(format!("http://{addr}/api/projects/{pid}"))
            .headers(admin.clone())
            .json(&json!({"drift_policy":"block"}))
            .send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let updated: Value = response.json().await.unwrap();
        server.abort();
        let _ = server.await;
        assert_eq!(updated["project"]["drift_policy"], "block");

        let listed = projects::list_projects(
            State(h.clone()),
            member.clone(),
            Query(projects::ListProjectsQuery::default()),
        )
        .await
        .unwrap();
        assert_eq!(listed["projects"][0]["drift_policy"], "block");
    }

    #[tokio::test]
    async fn unpushed_patch_attachment_lifecycle_and_security_gates() {
        let h = hub();
        let admin = seed(&h, "owner", "admin");
        let alice = seed(&h, "alice", "member");
        let bob = seed(&h, "bob", "member");
        let carol = seed(&h, "carol", "member");
        seed_project(&h, "proj_p3", "p3", "P3项目", &["owner", "alice", "bob"]);

        // 1. 项目开关默认关闭
        let plist = projects::list_projects(State(h.clone()), alice.clone(), Query(projects::ListProjectsQuery::default())).await.unwrap();
        assert_eq!(plist["projects"][0]["allow_unpushed_patch"], false);

        let cap_res = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({
                "to_user": "bob",
                "project_id": "proj_p3",
                "title": "未推送补丁验证",
                "body": "请预览"
            })).unwrap()),
        )
        .await
        .unwrap();
        let cap_id = cap_res["capsule"]["id"].as_str().unwrap().to_string();

        let valid_patch = "diff --git a/src/fix.rs b/src/fix.rs\n--- a/src/fix.rs\n+++ b/src/fix.rs\n@@ -1 +1 @@\n-old\n+new_patch_canary_p3\n";
        let upload = |hdr, cid: &str, confirmed, text: &str, files: Vec<&str>| {
            patch_store::upload_patch(
                State(h.clone()),
                hdr,
                Path(cid.to_string()),
                Json(patch_store::UploadPatchReq {
                    confirmed,
                    base_commit: "abcdef1234567890".into(),
                    files: files.into_iter().map(str::to_string).collect(),
                    patch_text: text.into(),
                    ttl_hours: Some(24),
                }),
            )
        };

        // 开关未开启 -> 403
        assert_eq!(upload(alice.clone(), &cap_id, true, valid_patch, vec!["src/fix.rs"]).await.unwrap_err().0, StatusCode::FORBIDDEN);

        // 管理员开启项目 allow_unpushed_patch 开关
        let _ = projects::update_project(
            State(h.clone()),
            admin.clone(),
            Path("proj_p3".into()),
            Json(projects::UpdateProjectReq { allow_unpushed_patch: Some(true), ..Default::default() }),
        )
        .await
        .unwrap();

        // 未显式确认 -> 400
        assert_eq!(upload(alice.clone(), &cap_id, false, valid_patch, vec!["src/fix.rs"]).await.unwrap_err().0, StatusCode::BAD_REQUEST);
        // 含敏感密钥 -> 422 拒发
        let secret_patch = "diff --git a/src/a.rs b/src/a.rs\n+const KEY: &str = \"ghp_1234567890abcdef1234\";\n";
        assert_eq!(upload(alice.clone(), &cap_id, true, secret_patch, vec!["src/a.rs"]).await.unwrap_err().0, StatusCode::UNPROCESSABLE_ENTITY);
        // 超 64 KiB -> 413 拒发
        let huge_patch = format!("diff --git a/src/big.rs b/src/big.rs\n+{}\n", "x".repeat(70 * 1024));
        assert_eq!(upload(alice.clone(), &cap_id, true, &huge_patch, vec!["src/big.rs"]).await.unwrap_err().0, StatusCode::PAYLOAD_TOO_LARGE);

        // 待认领池胶囊禁止上传 patch -> 403
        let pool_cap = create_capsule(
            State(h.clone()),
            alice.clone(),
            Json(serde_json::from_value(json!({
                "project_id": "proj_p3",
                "title": "池中任务",
                "body": ""
            })).unwrap()),
        )
        .await
        .unwrap();
        let pool_id = pool_cap["capsule"]["id"].as_str().unwrap().to_string();
        assert_eq!(upload(alice.clone(), &pool_id, true, valid_patch, vec!["src/fix.rs"]).await.unwrap_err().0, StatusCode::FORBIDDEN);

        // 合法上传 -> 加密落库，胶囊详情仅含元数据引用不含正文
        let up_res = upload(alice.clone(), &cap_id, true, valid_patch, vec!["src/fix.rs"]).await.unwrap();
        let att_id = up_res["patch"]["attachment_id"].as_str().unwrap().to_string();
        assert!(!up_res.0.to_string().contains("new_patch_canary_p3"));

        // 数据库原始密文不含明文
        let raw_ct: String = h.db().query_row(
            "SELECT ciphertext FROM capsule_patch_attachments WHERE id=?1",
            [&att_id],
            |r| r.get(0),
        ).unwrap();
        assert!(!raw_ct.contains("new_patch_canary_p3"));

        // 详情与列表均不含 patch 正文
        let detail = get_capsule(State(h.clone()), bob.clone(), Path(cap_id.clone()), Query(CapsuleDetailQuery::default())).await.unwrap();
        assert!(!detail.0.to_string().contains("new_patch_canary_p3"));
        assert_eq!(detail["capsule"]["context"]["patch_attachment"]["attachment_id"], att_id);

        // 越权成员（carol 非接收人）下载 -> 403
        assert_eq!(
            patch_store::download_patch(State(h.clone()), carol.clone(), Path((cap_id.clone(), att_id.clone()))).await.unwrap_err().0,
            StatusCode::FORBIDDEN
        );

        // 指定接收人 bob 按需下载 -> 200 且内容与 SHA 完整
        let dl = patch_store::download_patch(State(h.clone()), bob.clone(), Path((cap_id.clone(), att_id.clone()))).await.unwrap();
        assert_eq!(dl["patch_text"], valid_patch);

        // 撤除 bob 项目权限后 -> 立即 403 无法下载
        let _ = projects::remove_project_member(State(h.clone()), admin.clone(), Path(("proj_p3".into(), "bob".into()))).await.unwrap();
        assert_eq!(
            patch_store::download_patch(State(h.clone()), bob.clone(), Path((cap_id.clone(), att_id.clone()))).await.unwrap_err().0,
            StatusCode::FORBIDDEN
        );

        // 发送人撤销 -> 立即清理密文与现场引用，再下载 404
        let _ = patch_store::revoke_patch(State(h.clone()), alice.clone(), Path((cap_id.clone(), att_id.clone()))).await.unwrap();
        assert_eq!(
            patch_store::download_patch(State(h.clone()), alice.clone(), Path((cap_id.clone(), att_id.clone()))).await.unwrap_err().0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn dispatch_result_stores_short_summary_and_owner_only_full_result() {
        let h = hub();
        let alice = seed(&h, "alice", "member");
        let bob = seed(&h, "bob", "member");
        let now = now_ms();
        h.db().execute(
            "INSERT INTO feishu_dispatches
             (id, target_user_id, sender_open_id, chat_id, chat_type, message_id, mode, prompt, status, created_at, updated_at)
             VALUES ('disp-p4','alice','ou_sender','oc_1','group','om_p4','execute','请修复','running',?1,?1)",
            [now],
        ).unwrap();

        let full_text = format!(
            "已修复超时问题并补充单测。\n```diff\n+secret_smuggled_diff_line\n```\n{}",
            "详细日志输出与排查明细。".repeat(60)
        );
        let _ = feishu_bot::report_result(
            State(h.clone()),
            alice.clone(),
            Path("disp-p4".into()),
            Json(feishu_bot::DispatchResultReq {
                status: "completed".into(),
                task_id: Some("task-p4".into()),
                task_title: Some("修复导出超时".into()),
                project_name: Some("orders".into()),
                branch: Some("fix/export".into()),
                agent: Some("codex".into()),
                summary: full_text.clone(),
            }),
        )
        .await
        .unwrap();

        // 数据库 result_summary 仅存短结论且不含偷渡 diff
        let stored_sum: String = h.db().query_row(
            "SELECT result_summary FROM feishu_dispatches WHERE id='disp-p4'",
            [],
            |r| r.get(0),
        ).unwrap();
        assert!(stored_sum.chars().count() <= devpulse_core::capsule::MAX_CONCLUSION_CHARS + 2);
        assert!(!stored_sum.contains("secret_smuggled_diff_line"));

        // 他人（bob）按需拉取完整结果 -> 403
        assert_eq!(
            feishu_bot::get_dispatch_result(
                State(h.clone()),
                bob,
                Path("disp-p4".into()),
                Query(feishu_bot::DispatchResultQuery::default()),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );

        // 任务所有者（alice）按需分页读取完整结果 -> 200
        let page1 = feishu_bot::get_dispatch_result(
            State(h.clone()),
            alice.clone(),
            Path("disp-p4".into()),
            Query(feishu_bot::DispatchResultQuery { start_char: Some(0), max_chars: Some(250) }),
        )
        .await
        .unwrap();
        assert_eq!(page1["has_full_result"], true);
        assert_eq!(page1["has_more"], true);
        assert!(page1["text"].as_str().unwrap().contains("已修复超时问题"));
    }

    #[tokio::test]
    async fn dispatch_result_redacts_secrets_before_storing_full_and_action_summary() {
        let h = hub();
        let alice = seed(&h, "alice", "member");
        let now = now_ms();
        h.db().execute(
            "INSERT INTO feishu_dispatches
             (id, target_user_id, sender_open_id, chat_id, chat_type, message_id, mode, prompt, status, created_at, updated_at)
             VALUES ('disp-redact','alice','ou_sender','oc_1','group','om_red','analysis','排查连接','running',?1,?1)",
            [now],
        ).unwrap();

        let raw_reply = format!(
            "已完成根因分析：\n数据库连接串 postgres://svc:TopSecret99@10.0.0.5:5432/prod 报错。\nAPI Key: sk-proj-999988887777666655554444\n-----BEGIN RSA PRIVATE KEY-----\nABC123SECRETKEYDATA\n-----END RSA PRIVATE KEY-----\n{}",
            "详细排查步骤说明。".repeat(40)
        );
        let _ = feishu_bot::report_result(
            State(h.clone()),
            alice.clone(),
            Path("disp-redact".into()),
            Json(feishu_bot::DispatchResultReq {
                status: "analysis_ready".into(),
                task_id: Some("task-red".into()),
                task_title: Some("排查数据库连接".into()),
                project_name: Some("orders".into()),
                branch: Some("main".into()),
                agent: Some("codex".into()),
                summary: raw_reply,
            }),
        )
        .await
        .unwrap();

        let (stored_summary, stored_full): (String, Option<String>) = h.db().query_row(
            "SELECT result_summary, result_full FROM feishu_dispatches WHERE id='disp-redact'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ).unwrap();
        let full = stored_full.expect("长回复应写入 result_full");
        let action_sum: String = h.db().query_row(
            "SELECT summary FROM feishu_dispatch_actions WHERE dispatch_id='disp-redact'",
            [],
            |r| r.get(0),
        ).unwrap();

        for text in [&stored_summary, &full, &action_sum] {
            assert!(!text.contains("TopSecret99"), "DSN 密码泄露: {text}");
            assert!(!text.contains("sk-proj-999988887777666655554444"), "API Key 泄露: {text}");
            assert!(!text.contains("ABC123SECRETKEYDATA"), "PEM 私钥泄露: {text}");
        }
        assert!(full.contains("[REDACTED]"));
        assert!(full.contains("[REDACTED:PEM_KEY]"));
        assert!(full.contains("已完成根因分析"));
    }

    #[tokio::test]
    async fn v1_legacy_capsule_in_db_projects_read_only_without_mutating_row() {
        let h = hub();
        let _alice = seed(&h, "alice", "member");
        let bob = seed(&h, "bob", "member");
        seed_project(&h, "proj_v1", "v1", "V1项目", &["alice", "bob"]);
        let raw_v1 = json!({
            "project": { "name": "legacy-svc" },
            "git": { "branch": "release/1.0", "head_commit": "1234567890abcdef" },
            "environment": "test",
            "note": "历史老单现场说明",
            "secret_ext": "ghp_1234567890abcdef1234"
        }).to_string();
        h.db().execute(
            "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,context_json,status,created_at,updated_at)
             VALUES ('cap-v1',99,'alice','bob','老单','正文','proj_v1',?1,'open',100,100)",
            [&raw_v1],
        ).unwrap();

        // 默认详情投影为标准结构且剥离未知扩展
        let d1 = get_capsule(State(h.clone()), bob.clone(), Path("cap-v1".into()), Query(CapsuleDetailQuery::default())).await.unwrap();
        assert_eq!(d1["capsule"]["context"]["conclusion"]["summary"], "历史老单现场说明");
        assert_eq!(d1["capsule"]["context"]["environment"], "test");
        assert_eq!(d1["capsule"]["context"]["ops_summary"]["service"], "legacy-svc");
        assert!(d1["capsule"]["context"].get("secret_ext").is_none());

        // include_legacy=true 时对未知扩展脱敏显示
        let d2 = get_capsule(
            State(h.clone()),
            bob,
            Path("cap-v1".into()),
            Query(CapsuleDetailQuery { include_legacy: Some(true) }),
        )
        .await
        .unwrap();
        assert_eq!(d2["capsule"]["context"]["secret_ext"], "[REDACTED]");

        // 数据库原始 JSON 未被批量改写
        let db_raw: String = h.db().query_row("SELECT context_json FROM capsules WHERE id='cap-v1'", [], |r| r.get(0)).unwrap();
        assert_eq!(db_raw, raw_v1);
    }

    #[tokio::test]
    async fn team_activity_supports_scope_mine_kind_filter_and_source_metadata() {
        let h = hub();
        let auth = |tok: &str| {
            let mut hm = HeaderMap::new();
            hm.insert("authorization", format!("Bearer {tok}").parse().unwrap());
            hm
        };
        let (alice, bob) = {
            let db = h.db();
            db.execute("INSERT INTO users VALUES ('u_alice','alice','爱丽丝','h','admin',0,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('u_bob','bob','鲍勃','h','member',0,NULL)", []).unwrap();
            db.execute(
                "INSERT INTO hub_projects(id,name,slug,visibility,created_by,created_at,updated_at)
                 VALUES ('p1','主项目','main-app','team','u_alice',100,100)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
                 VALUES ('u_bob','ou_bob_1','鲍勃飞书',100,100)",
                [],
            )
            .unwrap();
            // 1. 写入 15 条更新的飞书批量同步待认领条目（与 Bob 无关），模拟海量同步噪声
            for i in 0..15 {
                db.execute(
                    "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_url,created_at,updated_at)
                     VALUES (?1,?2,'feishu-sync',NULL,?3,'','p1','pool','feishu_record','https://example.feishu.cn/base/x',?4,?4)",
                    params![format!("c_sync_{i}"), 100 + i, format!("飞书批量条目 {i}"), 5000 + i],
                )
                .unwrap();
            }
            // 2. 写入 1 条较早的、由飞书提单人 open_id 匹配 Bob 的条目
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_meta_json,created_at,updated_at)
                 VALUES ('c_bob_rep',201,'feishu-sync',NULL,'鲍勃飞书提单','','p1','pool','feishu_mention',?1,1000,1000)",
                params![json!({"reporter_open_id": "ou_bob_1"}).to_string()],
            )
            .unwrap();
            // 3. 写入 1 条 Alice 指派给 Bob 的胶囊
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,created_at,updated_at)
                 VALUES ('c_to_bob',202,'u_alice','u_bob','给鲍勃的接力','','p1','open','manual',2000,2000)",
                [],
            )
            .unwrap();
            // 4. 写入 2 条知识库条目（1 条飞书同步，1 条 Bob 本人更新）
            db.execute(
                "INSERT INTO hub_kb_blobs(content_sha256,content,byte_len,created_at) VALUES ('sha_body','body',4,100)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO hub_kb_entries(id,scope,project_id,path,category,title,content_sha256,source_kind,version,updated_by,created_at,updated_at)
                 VALUES ('k_fs','project','p1','docs/a.md','guide','飞书沉淀文档','sha_body','feishu',1,'feishu-sync',6000,6000)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO hub_kb_entries(id,scope,project_id,path,category,title,content_sha256,source_kind,version,updated_by,created_at,updated_at)
                 VALUES ('k_bob','project','p1','docs/b.md','guide','鲍勃规范文档','sha_body','manual',1,'u_bob',1500,1500)",
                [],
            )
            .unwrap();
            (
                auth(&h.issue_token(&db, "u_alice", None).unwrap()),
                auth(&h.issue_token(&db, "u_bob", None).unwrap()),
            )
        };

        // scope=mine + 小 limit=5 时，Bob 相关条目不得被 15 条更新的飞书批量同步挤出
        let bob_mine = team_activity(
            State(h.clone()),
            bob.clone(),
            Query(ActivityQuery {
                view: None,
                project_id: Some("p1".into()),
                limit: Some(5),
                scope: Some("mine".into()),
                kind: None,
            }),
        )
        .await
        .unwrap()
        .0;
        let mine_list = bob_mine["activity"].as_array().unwrap();
        let mine_ids: Vec<&str> = mine_list.iter().map(|x| x["id"].as_str().unwrap()).collect();
        assert_eq!(mine_ids, vec!["cap:c_to_bob", "kb:k_bob", "cap:c_bob_rep"]);
        assert!(mine_list.iter().all(|x| x["related_to_me"] == true));
        assert_eq!(mine_list[2]["source_kind"], "feishu_mention");

        // scope=all 保留所有授权动态并正确标注 related_to_me 与 source_kind
        let bob_all = team_activity(
            State(h.clone()),
            bob.clone(),
            Query(ActivityQuery {
                view: None,
                project_id: Some("p1".into()),
                limit: Some(30),
                scope: Some("all".into()),
                kind: None,
            }),
        )
        .await
        .unwrap()
        .0;
        let all_list = bob_all["activity"].as_array().unwrap();
        assert_eq!(all_list.len(), 19);
        let fs_kb = all_list.iter().find(|x| x["id"] == "kb:k_fs").unwrap();
        assert_eq!(fs_kb["source_kind"], "feishu");
        assert_eq!(fs_kb["related_to_me"], false);

        // kind=kb 仅返回知识库动态
        let kb_only = team_activity(
            State(h.clone()),
            alice,
            Query(ActivityQuery {
                view: None,
                project_id: Some("p1".into()),
                limit: Some(20),
                scope: Some("all".into()),
                kind: Some("kb".into()),
            }),
        )
        .await
        .unwrap()
        .0;
        let kb_list = kb_only["activity"].as_array().unwrap();
        assert_eq!(kb_list.len(), 2);
        assert!(kb_list.iter().all(|x| x["kind"] == "kb"));
    }

    #[tokio::test]
    async fn claimed_capsule_cancel_enforces_claimer_reporter_admin_only_and_audits() {
        let h = hub();
        let auth = |tok: &str| {
            let mut hm = HeaderMap::new();
            hm.insert("authorization", format!("Bearer {tok}").parse().unwrap());
            hm
        };
        let (admin, reporter, claimer, maintainer, outsider) = {
            let db = h.db();
            db.execute("INSERT INTO users VALUES ('u_admin','admin','管理员','h','admin',0,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('u_rep','rep','提单人','h','member',0,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('u_clm','clm','认领人','h','member',0,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('u_mnt','mnt','项目维护者','h','member',0,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('u_out','out','无关成员','h','member',0,NULL)", []).unwrap();
            db.execute(
                "INSERT INTO hub_projects(id,name,slug,visibility,created_by,created_at,updated_at)
                 VALUES ('p1','主项目','main-app','team','u_admin',100,100)",
                [],
            )
            .unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('p1','u_mnt','maintainer',100)", []).unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
                 VALUES ('u_rep','ou_rep_1','提单人飞书',100,100)",
                [],
            )
            .unwrap();
            (
                auth(&h.issue_token(&db, "u_admin", None).unwrap()),
                auth(&h.issue_token(&db, "u_rep", None).unwrap()),
                auth(&h.issue_token(&db, "u_clm", None).unwrap()),
                auth(&h.issue_token(&db, "u_mnt", None).unwrap()),
                auth(&h.issue_token(&db, "u_out", None).unwrap()),
            )
        };

        // 1. 提单人发起池胶囊，认领人认领为 accepted
        let created = create_capsule(
            State(h.clone()),
            reporter.clone(),
            Json(serde_json::from_value(json!({"project_id": "p1", "title": "已认领敏感胶囊 1"})).unwrap()),
        )
        .await
        .unwrap();
        let cap1 = created["capsule"]["id"].as_str().unwrap().to_string();
        let _ = claim_capsule(State(h.clone()), claimer.clone(), Path(cap1.clone())).await.unwrap();

        // get_capsule 返回 can_cancel=true 给认领人与提单人
        let det_clm = get_capsule(State(h.clone()), claimer.clone(), Path(cap1.clone()), Query(CapsuleDetailQuery::default())).await.unwrap();
        assert_eq!(det_clm["capsule"]["can_cancel"], true);
        let det_rep = get_capsule(State(h.clone()), reporter.clone(), Path(cap1.clone()), Query(CapsuleDetailQuery::default())).await.unwrap();
        assert_eq!(det_rep["capsule"]["can_cancel"], true);

        // 无关成员尝试取消 -> 403 且写入 capsule.cancel_denied 审计日志
        let err_out = cancel_capsule(State(h.clone()), outsider.clone(), Path(cap1.clone()), None).await.unwrap_err();
        assert_eq!(err_out.0, StatusCode::FORBIDDEN);

        // 普通项目维护者（非管理员、非认领人、非提单人）尝试取消 -> 403 且写入 capsule.cancel_denied 审计日志
        let err_mnt = cancel_capsule(State(h.clone()), maintainer.clone(), Path(cap1.clone()), None).await.unwrap_err();
        assert_eq!(err_mnt.0, StatusCode::FORBIDDEN);

        // 尝试借道 /status 传 status="cancelled" 绕过 -> 同样 403 且记入审计
        let err_bypass = capsule_status(
            State(h.clone()),
            maintainer.clone(),
            Path(cap1.clone()),
            Json(StatusReq { status: "cancelled".into(), note: None }),
        )
        .await
        .unwrap_err();
        assert_eq!(err_bypass.0, StatusCode::FORBIDDEN);

        let denied_cnt: i64 = h
            .db()
            .query_row(
                "SELECT COUNT(*) FROM audit_logs WHERE action='capsule.cancel_denied' AND target_id=?1",
                [&cap1],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(denied_cnt, 3);

        // 认领人取消 -> 200 OK，状态变 cancelled，审计记录 role_label="认领人"
        let ok_clm = cancel_capsule(
            State(h.clone()),
            claimer.clone(),
            Path(cap1.clone()),
            Some(Json(CancelCapsuleReq { reason: Some("方案变更".into()) })),
        )
        .await
        .unwrap();
        assert_eq!(ok_clm["capsule"]["status"], "cancelled");
        assert_eq!(ok_clm["capsule"]["can_cancel"], false);

        // 2. 飞书源提单（from_user='feishu-sync', reporter_open_id='ou_rep_1'）被认领后，已绑定飞书的原提单人可取消
        let cap2 = new_id();
        {
            let db = h.db();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_meta_json,reporter_open_id,claimed_at,created_at,updated_at)
                 VALUES (?1,902,'feishu-sync','u_clm','飞书提单被认领','','p1','accepted','feishu_record',?2,'ou_rep_1',200,100,200)",
                params![&cap2, json!({"reporter_open_id": "ou_rep_1"}).to_string()],
            )
            .unwrap();
        }
        let ok_rep = cancel_capsule(State(h.clone()), reporter.clone(), Path(cap2.clone()), None).await.unwrap();
        assert_eq!(ok_rep["capsule"]["status"], "cancelled");

        // 3. 团队管理员可取消他人已认领胶囊并写入审计
        let c3 = create_capsule(
            State(h.clone()),
            reporter.clone(),
            Json(serde_json::from_value(json!({"project_id": "p1", "title": "已认领敏感胶囊 3"})).unwrap()),
        )
        .await
        .unwrap();
        let cap3 = c3["capsule"]["id"].as_str().unwrap().to_string();
        let _ = claim_capsule(State(h.clone()), claimer.clone(), Path(cap3.clone())).await.unwrap();
        let ok_adm = cancel_capsule(State(h.clone()), admin.clone(), Path(cap3.clone()), None).await.unwrap();
        assert_eq!(ok_adm["capsule"]["status"], "cancelled");

        let ok_cnt: i64 = h
            .db()
            .query_row("SELECT COUNT(*) FROM audit_logs WHERE action='capsule.cancel'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ok_cnt, 3);
    }

    #[tokio::test]
    async fn admin_reset_member_password_respects_roles_invalidates_tokens_and_clears_lockout() {
        let h = hub();
        let owner_h = seed(&h, "boss", "admin");
        owner::set_owner(&h.db(), "boss").unwrap();
        let admin_h = seed(&h, "amy", "admin");
        let admin2_h = seed(&h, "ben", "admin");
        let member_h = seed(&h, "cat", "member");
        let peer: SocketAddr = "127.0.0.1:45678".parse().unwrap();

        // 给 cat 写入真实旧密码并触发 6 次失败锁定
        let old_hash = hash_password("oldpass123").unwrap();
        h.db().execute("UPDATE users SET password_hash=?1 WHERE id='cat'", [&old_hash]).unwrap();
        for _ in 0..6 {
            let _ = login(
                State(h.clone()),
                axum::extract::ConnectInfo(peer),
                Json(LoginReq { username: "cat".into(), password: "wrong".into(), device: None }),
            )
            .await;
        }
        assert_eq!(
            login(
                State(h.clone()),
                axum::extract::ConnectInfo(peer),
                Json(LoginReq { username: "cat".into(), password: "oldpass123".into(), device: None }),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::TOO_MANY_REQUESTS
        );

        // 权限护栏：普通成员 403；管理员不能重置自己(400)、另一管理员(403)或超管(403)
        assert_eq!(
            admin_reset_member_password(State(h.clone()), member_h.clone(), Path("ben".into()), None).await.unwrap_err().0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            admin_reset_member_password(State(h.clone()), admin_h.clone(), Path("amy".into()), None).await.unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            admin_reset_member_password(State(h.clone()), admin_h.clone(), Path("ben".into()), None).await.unwrap_err().0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            admin_reset_member_password(State(h.clone()), admin_h.clone(), Path("boss".into()), None).await.unwrap_err().0,
            StatusCode::FORBIDDEN
        );

        // 管理员成功重置普通成员密码：返回临时密码、吊销旧令牌、解除登录锁定、写审计且审计不含明文密码
        let res = admin_reset_member_password(State(h.clone()), admin_h.clone(), Path("cat".into()), None)
            .await
            .unwrap()
            .0;
        let temp_pw = res["temporary_password"].as_str().unwrap().to_string();
        assert_eq!(temp_pw.len(), 19);
        assert_eq!(me(State(h.clone()), member_h).await.unwrap_err().0, StatusCode::UNAUTHORIZED);
        let logged_in = login(
            State(h.clone()),
            axum::extract::ConnectInfo(peer),
            Json(LoginReq { username: "cat".into(), password: temp_pw.clone(), device: Some("dev-1".into()) }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(logged_in["user"]["username"], "cat");
        let audit_detail: String = h
            .db()
            .query_row("SELECT detail_json FROM audit_logs WHERE action='member.reset_password' AND target_id='cat'", [], |r| r.get(0))
            .unwrap();
        assert!(!audit_detail.contains(&temp_pw), "审计日志绝不能记录密码明文");

        // 超级管理员可以重置其他管理员密码，但不能重置停用账号
        let res_ben = admin_reset_member_password(State(h.clone()), owner_h.clone(), Path("ben".into()), None)
            .await
            .unwrap()
            .0;
        assert!(res_ben["temporary_password"].as_str().unwrap().len() >= 16);
        assert_eq!(me(State(h.clone()), admin2_h).await.unwrap_err().0, StatusCode::UNAUTHORIZED);

        h.db().execute("INSERT INTO disabled_users VALUES ('cat')", []).unwrap();
        assert_eq!(
            admin_reset_member_password(State(h.clone()), admin_h, Path("cat".into()), None).await.unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn change_own_password_and_cli_reset_work_end_to_end() {
        let h = hub();
        let owner_h = seed(&h, "boss", "admin");
        owner::set_owner(&h.db(), "boss").unwrap();
        let init_hash = hash_password("initialPass1").unwrap();
        h.db().execute("UPDATE users SET password_hash=?1 WHERE id='boss'", [&init_hash]).unwrap();
        let peer: SocketAddr = "127.0.0.1:45679".parse().unwrap();

        // 给 boss 签发第二个设备令牌，验证改密后保留当前令牌、吊销其他设备令牌
        let other_tok = h.issue_token(&h.db(), "boss", Some("other-device")).unwrap();
        let mut other_h = HeaderMap::new();
        other_h.insert(axum::http::header::AUTHORIZATION, format!("Bearer {other_tok}").parse().unwrap());

        // 当前密码错误 -> 403；过短/相同 -> 400
        assert_eq!(
            change_own_password(
                State(h.clone()),
                owner_h.clone(),
                Json(ChangePasswordReq { current_password: "wrong".into(), new_password: "newPass222".into() }),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            change_own_password(
                State(h.clone()),
                owner_h.clone(),
                Json(ChangePasswordReq { current_password: "initialPass1".into(), new_password: "123".into() }),
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::BAD_REQUEST
        );

        // 正确修改密码：保留当前设备会话、吊销其他设备、新密码可登录、记录审计
        let ok = change_own_password(
            State(h.clone()),
            owner_h.clone(),
            Json(ChangePasswordReq { current_password: "initialPass1".into(), new_password: "newPass222".into() }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(ok["ok"], true);
        assert!(me(State(h.clone()), owner_h.clone()).await.is_ok());
        assert_eq!(me(State(h.clone()), other_h).await.unwrap_err().0, StatusCode::UNAUTHORIZED);
        assert!(
            login(
                State(h.clone()),
                axum::extract::ConnectInfo(peer),
                Json(LoginReq { username: "boss".into(), password: "newPass222".into(), device: None }),
            )
            .await
            .is_ok()
        );
        let chg_cnt: i64 = h
            .db()
            .query_row("SELECT COUNT(*) FROM audit_logs WHERE action='member.change_password' AND target_id='boss'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(chg_cnt, 1);

        // 服务器 CLI 应急重置超管密码：吊销全部令牌、返回一次性临时密码、记录审计
        let (display, cli_pw) = reset_password_from_cli(&h, "boss").unwrap();
        assert_eq!(display, "boss");
        assert_eq!(me(State(h.clone()), owner_h).await.unwrap_err().0, StatusCode::UNAUTHORIZED);
        assert!(
            login(
                State(h.clone()),
                axum::extract::ConnectInfo(peer),
                Json(LoginReq { username: "boss".into(), password: cli_pw, device: None }),
            )
            .await
            .is_ok()
        );
        let cli_cnt: i64 = h
            .db()
            .query_row("SELECT COUNT(*) FROM audit_logs WHERE action='member.cli_reset_password' AND target_id='boss'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(cli_cnt, 1);
    }
}

/// 桌面端靠这份应答判断共享中心等能力是否可用：须如实反映正在运行的程序，且不得被中间层缓存。
#[tokio::test]
async fn health_reports_running_program_and_is_never_cached() {
    let dir = std::env::temp_dir().join(format!("dp-hub-health-{}", new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = Hub::open(&dir.join("hub.db")).unwrap();
    let v = health(State(hub.clone())).await.unwrap().0;
    assert_eq!(v["schema"], upgrade::VERSION);
    assert!(v["features"].as_array().unwrap().contains(&json!("store")));
    assert!(v.as_object().unwrap().contains_key("commit"), "升级脚本据此区分新旧程序");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app(hub)).await.unwrap() });
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    s.write_all(b"GET /api/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").await.unwrap();
    let mut text = String::new();
    s.read_to_string(&mut text).await.unwrap();
    assert!(text.to_lowercase().contains("cache-control: no-store"), "{text}");
    server.abort();
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn team_guard_validates_both_miaomo_and_devpulse_protocol_headers() {
    let dir = std::env::temp_dir().join(format!("dp-hub-proto-{}", new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let hub = Hub::open(&dir.join("hub.db")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app(hub)).await.unwrap() });

    async fn send(addr: std::net::SocketAddr, headers: &[(&str, &str)]) -> String {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut req = String::from("GET /api/health HTTP/1.1\r\nHost: x\r\nConnection: close\r\n");
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        s.write_all(req.as_bytes()).await.unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).await.unwrap();
        resp.lines().next().unwrap_or_default().to_string()
    }

    assert!(send(addr, &[("X-Miaomo-Protocol", "1")]).await.contains("200"), "合法 X-Miaomo-Protocol 应放行");
    assert!(send(addr, &[("X-Miaomo-Protocol", "99")]).await.contains("426"), "过高 X-Miaomo-Protocol 应返回 426");
    assert!(send(addr, &[("X-Miaomo-Protocol", "abc")]).await.contains("400"), "非法格式 X-Miaomo-Protocol 应返回 400");
    assert!(send(addr, &[("X-DevPulse-Protocol", "99")]).await.contains("426"), "过高 X-DevPulse-Protocol 应返回 426");
    assert!(
        send(addr, &[("X-Miaomo-Protocol", "1"), ("X-DevPulse-Protocol", "1")]).await.contains("200"),
        "双头均为当前版本应放行"
    );
    assert!(
        send(addr, &[("X-Miaomo-Protocol", "99"), ("X-DevPulse-Protocol", "1")]).await.contains("426"),
        "任一协议头版本不兼容都应返回 426"
    );

    server.abort();
    std::fs::remove_dir_all(&dir).ok();
}
