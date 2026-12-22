//! DevPulse Hub：自托管团队中心（单二进制 + SQLite）。
//!
//! 职责：账号（首个管理员初始化 / 邀请码注册 / 登录令牌）、通讯录与在线状态、邀请、
//! `#H-xx` 协作胶囊（接力、状态流转、回复）、成员任务状态摘要同步、事件游标（客户端轮询提醒）。
//! 不存代码、不存会话内容、不代理任何模型订阅。
//!
//! 运行：`devpulse-hub --listen 0.0.0.0:7878 --data ./hub-data`

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString, rand_core::OsRng};
use argon2::Argon2;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use devpulse_core::ids::{new_id, now_ms};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const SCHEMA: &str = r#"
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
  used INTEGER NOT NULL DEFAULT 0, expires_at INTEGER NOT NULL, created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS capsules (
  id TEXT PRIMARY KEY, no INTEGER NOT NULL UNIQUE, from_user TEXT NOT NULL, to_user TEXT NOT NULL,
  title TEXT NOT NULL, body TEXT NOT NULL, project_remote TEXT, task_title TEXT,
  status TEXT NOT NULL DEFAULT 'open', created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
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

const ONLINE_WINDOW_MS: i64 = 90_000;

#[derive(Clone)]
struct Hub {
    db: Arc<Mutex<Connection>>,
}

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

fn sha(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn random_token() -> String {
    format!("dph_{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

impl Hub {
    fn open(path: &std::path::Path) -> rusqlite::Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(SCHEMA)?;
        devpulse_core::remote::scrub_stored_remotes(&conn, true)?;
        Ok(Self { db: Arc::new(Mutex::new(conn)) })
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn auth(&self, headers: &HeaderMap) -> Result<User, ApiError> {
        let token = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "未登录".into()))?;
        let db = self.db();
        let now = now_ms();
        let u = db
            .query_row(
                "SELECT u.id,u.username,u.display_name,u.role FROM tokens t JOIN users u ON u.id=t.user_id WHERE t.token_hash=?1",
                [sha(token)],
                |r| Ok(User { id: r.get(0)?, username: r.get(1)?, display_name: r.get(2)?, role: r.get(3)? }),
            )
            .optional()?
            .ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "令牌无效或已失效，请重新登录".into()))?;
        db.execute("UPDATE tokens SET last_seen=?1 WHERE token_hash=?2", params![now, sha(token)])?;
        db.execute("UPDATE users SET last_seen=?1 WHERE id=?2", params![now, u.id])?;
        Ok(u)
    }

    fn issue_token(&self, db: &Connection, user_id: &str, device: Option<&str>) -> rusqlite::Result<String> {
        let token = random_token();
        let now = now_ms();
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
}

fn create_user(hub: &Hub, req: &SetupReq, role: &str) -> Result<Json<Value>, ApiError> {
    let username = valid_username(&req.username)?;
    let hash = hash_password(&req.password)?;
    let display = if req.display_name.trim().is_empty() { username.clone() } else { req.display_name.trim().to_string() };
    let db = hub.db();
    let id = new_id();
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE username=?1)", [&username], |r| r.get(0))?;
    if exists {
        return Err(ApiError(StatusCode::CONFLICT, "用户名已被占用".into()));
    }
    db.execute(
        "INSERT INTO users(id,username,display_name,password_hash,role,created_at) VALUES (?1,?2,?3,?4,?5,?6)",
        params![id, username, display, hash, role, now_ms()],
    )?;
    let token = hub.issue_token(&db, &id, req.device.as_deref())?;
    let user = User { id, username, display_name: display, role: role.into() };
    Ok(Json(json!({"token": token, "user": user.json()})))
}

async fn health(State(hub): State<Hub>) -> ApiResult {
    let users: i64 = hub.db().query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
    Ok(Json(json!({"ok": true, "service": "devpulse-hub", "version": env!("CARGO_PKG_VERSION"), "initialized": users > 0})))
}

async fn setup(State(hub): State<Hub>, Json(req): Json<SetupReq>) -> ApiResult {
    let users: i64 = hub.db().query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
    if users > 0 {
        return Err(ApiError(StatusCode::FORBIDDEN, "团队中心已初始化，请登录或使用邀请码加入".into()));
    }
    create_user(&hub, &req, "admin")
}

async fn register(State(hub): State<Hub>, Json(req): Json<SetupReq>) -> ApiResult {
    let code = req.invite_code.trim().to_string();
    let role: String = {
        let db = hub.db();
        let inv = db
            .query_row("SELECT role,max_uses,used,expires_at FROM invites WHERE code=?1", [&code], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))
            })
            .optional()?
            .ok_or_else(|| bad("邀请码无效"))?;
        if inv.2 >= inv.1 || inv.3 < now_ms() {
            return Err(bad("邀请码已用完或已过期"));
        }
        inv.0
    };
    let res = create_user(&hub, &req, &role)?;
    hub.db().execute("UPDATE invites SET used=used+1 WHERE code=?1", [&code])?;
    Ok(res)
}

#[derive(Deserialize)]
struct LoginReq {
    username: String,
    password: String,
    device: Option<String>,
}

async fn login(State(hub): State<Hub>, Json(req): Json<LoginReq>) -> ApiResult {
    let db = hub.db();
    let row = db
        .query_row(
            "SELECT id,username,display_name,role,password_hash FROM users WHERE username=?1",
            [req.username.trim()],
            |r| Ok((User { id: r.get(0)?, username: r.get(1)?, display_name: r.get(2)?, role: r.get(3)? }, r.get::<_, String>(4)?)),
        )
        .optional()?;
    let denied = || ApiError(StatusCode::UNAUTHORIZED, "用户名或密码错误".into());
    let (user, hash) = row.ok_or_else(denied)?;
    let parsed = PasswordHash::new(&hash).map_err(|_| denied())?;
    Argon2::default().verify_password(req.password.as_bytes(), &parsed).map_err(|_| denied())?;
    let token = hub.issue_token(&db, &user.id, req.device.as_deref())?;
    Ok(Json(json!({"token": token, "user": user.json()})))
}

async fn me(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    Ok(Json(json!({"user": hub.auth(&headers)?.json()})))
}

async fn contacts(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    hub.auth(&headers)?;
    let db = hub.db();
    let now = now_ms();
    let mut st = db.prepare("SELECT id,username,display_name,role,last_seen FROM users ORDER BY display_name COLLATE NOCASE")?;
    let users: Vec<Value> = st
        .query_map([], |r| {
            let last: Option<i64> = r.get(4)?;
            Ok(json!({
                "id": r.get::<_, String>(0)?, "username": r.get::<_, String>(1)?, "display_name": r.get::<_, String>(2)?,
                "role": r.get::<_, String>(3)?, "last_seen": last, "online": last.is_some_and(|l| now - l < ONLINE_WINDOW_MS),
            }))
        })?
        .collect::<Result<_, _>>()?;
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

async fn create_invite(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<InviteReq>) -> ApiResult {
    let u = hub.auth(&headers)?;
    require_admin(&u)?;
    if !["admin", "member"].contains(&req.role.as_str()) {
        return Err(bad("未知角色"));
    }
    let code = uuid::Uuid::new_v4().simple().to_string()[..10].to_uppercase();
    let now = now_ms();
    let expires = now + req.ttl_hours.clamp(1, 24 * 30) * 3_600_000;
    hub.db().execute(
        "INSERT INTO invites(code,created_by,role,max_uses,expires_at,created_at) VALUES (?1,?2,?3,?4,?5,?6)",
        params![code, u.id, req.role, req.max_uses.clamp(1, 100), expires, now],
    )?;
    Ok(Json(json!({"invite": {"code": code, "role": req.role, "max_uses": req.max_uses, "used": 0, "expires_at": expires}})))
}

async fn list_invites(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let u = hub.auth(&headers)?;
    require_admin(&u)?;
    let db = hub.db();
    let mut st = db.prepare("SELECT code,role,max_uses,used,expires_at FROM invites ORDER BY created_at DESC LIMIT 50")?;
    let v: Vec<Value> = st
        .query_map([], |r| {
            Ok(json!({"code": r.get::<_, String>(0)?, "role": r.get::<_, String>(1)?, "max_uses": r.get::<_, i64>(2)?, "used": r.get::<_, i64>(3)?, "expires_at": r.get::<_, i64>(4)?}))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({"invites": v})))
}

const CAPSULE_SELECT: &str = "SELECT c.id,c.no,c.from_user,fu.display_name,c.to_user,tu.display_name,c.title,c.body,c.project_remote,c.task_title,c.status,c.created_at,c.updated_at,
  (SELECT COUNT(*) FROM capsule_events e WHERE e.capsule_id=c.id AND e.kind='comment')
  FROM capsules c JOIN users fu ON fu.id=c.from_user JOIN users tu ON tu.id=c.to_user";

fn capsule_row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": r.get::<_, String>(0)?, "no": r.get::<_, i64>(1)?, "from_user": r.get::<_, String>(2)?, "from_name": r.get::<_, String>(3)?,
        "to_user": r.get::<_, String>(4)?, "to_name": r.get::<_, String>(5)?, "title": r.get::<_, String>(6)?, "body": r.get::<_, String>(7)?,
        "project_remote": r.get::<_, Option<String>>(8)?.as_deref().map(devpulse_core::remote::sanitize_remote), "task_title": r.get::<_, Option<String>>(9)?, "status": r.get::<_, String>(10)?,
        "created_at": r.get::<_, i64>(11)?, "updated_at": r.get::<_, i64>(12)?, "comments": r.get::<_, i64>(13)?,
    }))
}

#[derive(Deserialize)]
struct BoxQuery {
    #[serde(rename = "box")]
    b: Option<String>,
}

async fn list_capsules(State(hub): State<Hub>, headers: HeaderMap, Query(q): Query<BoxQuery>) -> ApiResult {
    let u = hub.auth(&headers)?;
    let filter = match q.b.as_deref() {
        Some("outbox") => "c.from_user=?1",
        Some("all") => "(c.from_user=?1 OR c.to_user=?1)",
        _ => "c.to_user=?1",
    };
    let db = hub.db();
    let mut st = db.prepare(&format!("{CAPSULE_SELECT} WHERE {filter} ORDER BY c.updated_at DESC LIMIT 200"))?;
    let v: Vec<Value> = st.query_map([&u.id], capsule_row)?.collect::<Result<_, _>>()?;
    Ok(Json(json!({"capsules": v})))
}

#[derive(Deserialize)]
struct NewCapsule {
    to_user: String,
    title: String,
    #[serde(default)]
    body: String,
    project_remote: Option<String>,
    task_title: Option<String>,
}

fn push_event(db: &Connection, user_id: &str, actor: &str, kind: &str, ref_id: &str, title: &str, body: &str) -> rusqlite::Result<()> {
    if user_id == actor {
        return Ok(());
    }
    db.execute(
        "INSERT INTO events(user_id,actor_id,kind,ref_id,title,body,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![user_id, actor, kind, ref_id, title, body.chars().take(200).collect::<String>(), now_ms()],
    )?;
    Ok(())
}

async fn create_capsule(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<NewCapsule>) -> ApiResult {
    let u = hub.auth(&headers)?;
    let title = req.title.trim();
    if title.is_empty() {
        return Err(bad("标题不能为空"));
    }
    let db = hub.db();
    let to_exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE id=?1)", [&req.to_user], |r| r.get(0))?;
    if !to_exists {
        return Err(bad("接收人不存在"));
    }
    let no: i64 = db.query_row("SELECT COALESCE(MAX(no),0)+1 FROM capsules", [], |r| r.get(0))?;
    let id = new_id();
    let now = now_ms();
    db.execute(
        "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_remote,task_title,status,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'open',?9,?9)",
        params![id, no, u.id, req.to_user, title, req.body, req.project_remote.as_deref().map(devpulse_core::remote::sanitize_remote), req.task_title, now],
    )?;
    push_event(&db, &req.to_user, &u.id, "capsule", &id, &format!("#H-{no} 来自 {} 的接力", u.display_name), title)?;
    let c = db.query_row(&format!("{CAPSULE_SELECT} WHERE c.id=?1"), [&id], capsule_row)?;
    Ok(Json(json!({"capsule": c})))
}

fn load_capsule(db: &Connection, id: &str, user: &User) -> Result<Value, ApiError> {
    let c = db
        .query_row(&format!("{CAPSULE_SELECT} WHERE c.id=?1"), [id], capsule_row)
        .optional()?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "胶囊不存在".into()))?;
    if c["from_user"] != user.id.as_str() && c["to_user"] != user.id.as_str() && user.role != "admin" {
        return Err(ApiError(StatusCode::FORBIDDEN, "无权查看".into()));
    }
    Ok(c)
}

async fn get_capsule(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let u = hub.auth(&headers)?;
    let db = hub.db();
    let c = load_capsule(&db, &id, &u)?;
    let mut st = db.prepare(
        "SELECT e.id,u.display_name,e.kind,e.body,e.created_at FROM capsule_events e JOIN users u ON u.id=e.user_id WHERE e.capsule_id=?1 ORDER BY e.created_at",
    )?;
    let events: Vec<Value> = st
        .query_map([&id], |r| {
            Ok(json!({"id": r.get::<_, String>(0)?, "user_name": r.get::<_, String>(1)?, "kind": r.get::<_, String>(2)?, "body": r.get::<_, String>(3)?, "created_at": r.get::<_, i64>(4)?}))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({"capsule": c, "events": events})))
}

#[derive(Deserialize)]
struct StatusReq {
    status: String,
}

async fn capsule_status(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<StatusReq>) -> ApiResult {
    let u = hub.auth(&headers)?;
    if !["open", "accepted", "done", "declined"].contains(&req.status.as_str()) {
        return Err(bad("未知状态"));
    }
    let db = hub.db();
    let c = load_capsule(&db, &id, &u)?;
    if c["to_user"] != u.id.as_str() && c["from_user"] != u.id.as_str() {
        return Err(ApiError(StatusCode::FORBIDDEN, "只有收发双方可以变更状态".into()));
    }
    let now = now_ms();
    db.execute("UPDATE capsules SET status=?1, updated_at=?2 WHERE id=?3", params![req.status, now, id])?;
    db.execute(
        "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,created_at) VALUES (?1,?2,?3,'status',?4,?5)",
        params![new_id(), id, u.id, req.status, now],
    )?;
    let other = if c["to_user"] == u.id.as_str() { c["from_user"].as_str() } else { c["to_user"].as_str() }.unwrap_or("").to_string();
    let label = match req.status.as_str() {
        "accepted" => "已接收",
        "done" => "已完成",
        "declined" => "已退回",
        _ => "重新打开",
    };
    push_event(&db, &other, &u.id, "capsule_status", &id, &format!("#H-{} {label}", c["no"]), &format!("{}：{}", u.display_name, c["title"].as_str().unwrap_or("")))?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct CommentReq {
    body: String,
}

async fn capsule_comment(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<CommentReq>) -> ApiResult {
    let u = hub.auth(&headers)?;
    let body = req.body.trim();
    if body.is_empty() {
        return Err(bad("回复不能为空"));
    }
    let db = hub.db();
    let c = load_capsule(&db, &id, &u)?;
    let now = now_ms();
    db.execute(
        "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,created_at) VALUES (?1,?2,?3,'comment',?4,?5)",
        params![new_id(), id, u.id, body, now],
    )?;
    db.execute("UPDATE capsules SET updated_at=?1 WHERE id=?2", params![now, id])?;
    for target in [c["to_user"].as_str(), c["from_user"].as_str()].into_iter().flatten() {
        push_event(&db, target, &u.id, "capsule_comment", &id, &format!("#H-{} 新回复", c["no"]), &format!("{}：{body}", u.display_name))?;
    }
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct SyncReq {
    device: Option<String>,
    tasks: Vec<SyncTask>,
}

#[derive(Deserialize)]
struct SyncTask {
    id: String,
    title: String,
    status: String,
    #[serde(default)]
    archived: bool,
    project_name: Option<String>,
    project_remote: Option<String>,
    last_activity_at: i64,
}

async fn sync_tasks(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<SyncReq>) -> ApiResult {
    let u = hub.auth(&headers)?;
    if req.tasks.len() > 500 {
        return Err(bad("单次最多同步 500 条"));
    }
    let mut db = hub.db();
    let tx = db.transaction()?;
    let now = now_ms();
    // 本设备的快照为全量：先删本设备旧行再写入（已删除任务随之消失）
    tx.execute("DELETE FROM team_tasks WHERE user_id=?1 AND device IS ?2", params![u.id, req.device])?;
    for t in &req.tasks {
        tx.execute(
            "INSERT INTO team_tasks(user_id,id,device,title,status,archived,project_name,project_remote,last_activity_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(user_id,id) DO UPDATE SET device=excluded.device,title=excluded.title,status=excluded.status,archived=excluded.archived,
               project_name=excluded.project_name,project_remote=excluded.project_remote,last_activity_at=excluded.last_activity_at,updated_at=excluded.updated_at",
            params![u.id, t.id, req.device, t.title, t.status, t.archived, t.project_name, t.project_remote.as_deref().map(devpulse_core::remote::sanitize_remote), t.last_activity_at, now],
        )?;
    }
    tx.commit()?;
    Ok(Json(json!({"ok": true, "count": req.tasks.len()})))
}

async fn team_tasks(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    hub.auth(&headers)?;
    let db = hub.db();
    let mut st = db.prepare(
        "SELECT t.user_id,u.display_name,t.id,t.title,t.status,t.project_name,t.project_remote,t.last_activity_at,t.device
         FROM team_tasks t JOIN users u ON u.id=t.user_id WHERE t.archived=0 ORDER BY t.last_activity_at DESC LIMIT 300",
    )?;
    let v: Vec<Value> = st
        .query_map([], |r| {
            Ok(json!({
                "user_id": r.get::<_, String>(0)?, "display_name": r.get::<_, String>(1)?, "id": r.get::<_, String>(2)?,
                "title": r.get::<_, String>(3)?, "status": r.get::<_, String>(4)?, "project_name": r.get::<_, Option<String>>(5)?,
                "project_remote": r.get::<_, Option<String>>(6)?.as_deref().map(devpulse_core::remote::sanitize_remote), "last_activity_at": r.get::<_, i64>(7)?, "device": r.get::<_, Option<String>>(8)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({"tasks": v})))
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
    let mut st = db.prepare("SELECT seq,kind,ref_id,title,body,created_at FROM events WHERE user_id=?1 AND seq>?2 ORDER BY seq LIMIT 50")?;
    let v: Vec<Value> = st
        .query_map(params![u.id, after], |r| {
            Ok(json!({"seq": r.get::<_, i64>(0)?, "kind": r.get::<_, String>(1)?, "ref_id": r.get::<_, Option<String>>(2)?, "title": r.get::<_, String>(3)?, "body": r.get::<_, String>(4)?, "created_at": r.get::<_, i64>(5)?}))
        })?
        .collect::<Result<_, _>>()?;
    let last = v.last().and_then(|e| e["seq"].as_i64()).unwrap_or(after.min(last));
    Ok(Json(json!({"events": v, "last": last})))
}

fn app(hub: Hub) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/setup", post(setup))
        .route("/api/register", post(register))
        .route("/api/login", post(login))
        .route("/api/me", get(me))
        .route("/api/contacts", get(contacts))
        .route("/api/invites", get(list_invites).post(create_invite))
        .route("/api/capsules", get(list_capsules).post(create_capsule))
        .route("/api/capsules/{id}", get(get_capsule))
        .route("/api/capsules/{id}/status", post(capsule_status))
        .route("/api/capsules/{id}/comments", post(capsule_comment))
        .route("/api/tasks/sync", post(sync_tasks))
        .route("/api/tasks", get(team_tasks))
        .route("/api/events", get(events))
        .layer(tower_http::cors::CorsLayer::permissive())
        .with_state(hub)
}

#[tokio::main]
async fn main() {
    let mut listen: SocketAddr = "0.0.0.0:7878".parse().unwrap();
    let mut data = PathBuf::from("hub-data");
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--listen" => listen = args.next().and_then(|v| v.parse().ok()).expect("--listen 需要 host:port"),
            "--data" => data = PathBuf::from(args.next().expect("--data 需要目录")),
            "-h" | "--help" => {
                println!("devpulse-hub [--listen 0.0.0.0:7878] [--data ./hub-data]");
                return;
            }
            other => {
                eprintln!("未知参数：{other}");
                std::process::exit(2);
            }
        }
    }
    std::fs::create_dir_all(&data).expect("创建数据目录");
    let hub = Hub::open(&data.join("hub.db")).expect("打开数据库");
    let listener = tokio::net::TcpListener::bind(listen).await.expect("监听端口");
    println!("devpulse-hub {} 监听 http://{listen}（数据：{}）", env!("CARGO_PKG_VERSION"), data.display());
    axum::serve(listener, app(hub))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .expect("服务异常退出");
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
