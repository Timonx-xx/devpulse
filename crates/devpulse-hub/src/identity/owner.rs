//! 超级管理员：`team_meta.owner_user_id` 单字段保证唯一；其 `users.role` 仍为 `admin`，兼容旧桌面端。

use argon2::Argon2;
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use devpulse_core::ids::{new_id, now_ms};
use password_hash::{PasswordHash, PasswordVerifier};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ApiError, ApiResult, Hub, User, audit, bad, push_event};

const TRANSFER_TTL: i64 = 72 * 3_600_000;

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS owner_transfers (
           id TEXT PRIMARY KEY, from_user TEXT NOT NULL, to_user TEXT NOT NULL,
           status TEXT NOT NULL CHECK (status IN ('pending','accepted','declined','cancelled','expired')),
           expires_at INTEGER NOT NULL, created_at INTEGER NOT NULL, resolved_at INTEGER
         );
         CREATE UNIQUE INDEX IF NOT EXISTS idx_owner_transfer_pending ON owner_transfers(status) WHERE status='pending';",
    )?;
    let has: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('team_meta') WHERE name='owner_user_id')", [], |r| r.get(0),
    )?;
    if !has {
        conn.execute("ALTER TABLE team_meta ADD COLUMN owner_user_id TEXT", [])?;
        let now = now_ms();
        conn.execute(
            "UPDATE invites SET revoked_at=?1, expires_at=MIN(expires_at,?1) WHERE role='admin' AND revoked_at IS NULL AND used<max_uses",
            [now],
        )?;
        backfill(conn)?;
    }
    Ok(())
}

/// 无超级管理员时，取最早创建的已启用管理员并告知全部管理员。
pub fn backfill(conn: &Connection) -> rusqlite::Result<()> {
    if owner_id(conn)?.is_some() {
        return Ok(());
    }
    let first: Option<(String, String)> = conn
        .query_row(
            "SELECT id,display_name FROM users WHERE role='admin' AND id NOT IN (SELECT user_id FROM disabled_users)
             ORDER BY created_at, id LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((id, name)) = first else { return Ok(()) };
    set_owner(conn, &id)?;
    audit::log_user(conn, &audit::system(), "owner.assigned", &id, json!({}))?;
    let admins: Vec<String> = conn
        .prepare("SELECT id FROM users WHERE role='admin'")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for uid in admins {
        push_event(conn, &uid, "", "owner_assigned", &id, &format!("{name} 已成为超级管理员"), "任免管理员和关闭团队现在仅限超级管理员")?;
    }
    Ok(())
}

pub fn set_owner(db: &Connection, id: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE team_meta SET owner_user_id=?1, updated_at=?2 WHERE id=1", params![id, now_ms()])?;
    Ok(())
}

pub fn owner_id(db: &Connection) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT u.id FROM team_meta t JOIN users u ON u.id=t.owner_user_id WHERE t.id=1", [], |r| r.get(0),
    )
    .optional()
}

pub fn is_owner(db: &Connection, user_id: &str) -> rusqlite::Result<bool> {
    Ok(owner_id(db)?.as_deref() == Some(user_id))
}

pub fn require_owner(db: &Connection, user: &User) -> Result<(), ApiError> {
    if is_owner(db, &user.id)? {
        return Ok(());
    }
    Err(ApiError(StatusCode::FORBIDDEN, "仅超级管理员可操作".into()))
}

/// 管理类操作的目标校验：任何人都不能动超级管理员，动管理员须为超级管理员。
pub fn guard_target(db: &Connection, actor: &User, target_id: &str) -> Result<(), ApiError> {
    if is_owner(db, target_id)? {
        return Err(ApiError(StatusCode::FORBIDDEN, "不能对超级管理员执行此操作，请先移交".into()));
    }
    let admin: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM users WHERE id=?1 AND role='admin')", [target_id], |r| r.get(0))?;
    if admin { require_owner(db, actor) } else { Ok(()) }
}

/// 目标被停用或注销时，作废其待接受的移交。
pub fn cancel_for(db: &Connection, actor: &User, user_id: &str) -> rusqlite::Result<()> {
    let n = db.execute(
        "UPDATE owner_transfers SET status='cancelled',resolved_at=?1 WHERE status='pending' AND ?2 IN (from_user,to_user)",
        params![now_ms(), user_id],
    )?;
    if n > 0 {
        audit::log_user(db, actor, "owner.transfer_cancel", user_id, json!({}))?;
    }
    Ok(())
}

fn expire(db: &Connection) -> rusqlite::Result<()> {
    let to: Option<String> = db
        .query_row(
            "UPDATE owner_transfers SET status='expired',resolved_at=?1 WHERE status='pending' AND expires_at<=?1 RETURNING to_user",
            [now_ms()],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = to {
        audit::log(db, &audit::system(), "owner.transfer_expire", ("user", &id), None, json!({}))?;
    }
    Ok(())
}

struct Pending { id: String, from: String, to: String, expires_at: i64 }

fn pending(db: &Connection) -> rusqlite::Result<Option<Pending>> {
    db.query_row("SELECT id,from_user,to_user,expires_at FROM owner_transfers WHERE status='pending'", [], |r| {
        Ok(Pending { id: r.get(0)?, from: r.get(1)?, to: r.get(2)?, expires_at: r.get(3)? })
    })
    .optional()
}

fn user_enabled(db: &Connection, id: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM users WHERE id=?1 AND id NOT IN (SELECT user_id FROM disabled_users))", [id], |r| r.get(0),
    )
}

/// 任命新的超级管理员；原超级管理员保留为管理员，双方需重新登录。
fn switch(db: &Connection, to: &str) -> rusqlite::Result<Option<String>> {
    let old = owner_id(db)?;
    set_owner(db, to)?;
    db.execute("UPDATE users SET role='admin' WHERE id=?1", [to])?;
    db.execute("DELETE FROM pairing_codes WHERE user_id IN (?1,?2)", params![to, old])?;
    db.execute("DELETE FROM tokens WHERE user_id IN (?1,?2)", params![to, old])?;
    db.execute(
        "UPDATE invites SET revoked_at=?1, expires_at=MIN(expires_at,?1) WHERE role='admin' AND revoked_at IS NULL AND used<max_uses",
        [now_ms()],
    )?;
    Ok(old)
}

/// `devpulse-hub owner set <用户名>`：须停服后由服务器维护者执行。
pub fn set_from_cli(hub: &Hub, username: &str) -> Result<String, ApiError> {
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (id, name): (String, String) = tx
        .query_row(
            "SELECT id,display_name FROM users WHERE username=?1 AND id NOT IN (SELECT user_id FROM disabled_users)",
            [username.trim()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| bad("用户不存在或已停用"))?;
    let actor = User { display_name: "服务器维护者".into(), ..audit::system() };
    tx.execute("UPDATE owner_transfers SET status='cancelled',resolved_at=?1 WHERE status='pending'", [now_ms()])?;
    let old = switch(&tx, &id)?;
    audit::log_user(&tx, &actor, "owner.cli_set", &id, json!({"from": old}))?;
    tx.commit()?;
    Ok(name)
}

pub async fn get_transfer(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let me = hub.auth_db(&tx, &headers)?;
    expire(&tx)?;
    let name = |id: &str| tx.query_row("SELECT display_name FROM users WHERE id=?1", [id], |r| r.get::<_, String>(0)).optional();
    let transfer = match pending(&tx)?.filter(|p| p.from == me.id || p.to == me.id) {
        Some(p) => json!({
            "id": p.id, "from_user": p.from, "from_name": name(&p.from)?, "to_user": p.to, "to_name": name(&p.to)?,
            "expires_at": p.expires_at,
        }),
        None => Value::Null,
    };
    let owner = owner_id(&tx)?;
    tx.commit()?;
    Ok(Json(json!({"owner_user_id": owner, "transfer": transfer})))
}

#[derive(Deserialize)]
pub struct TransferReq {
    action: String,
    #[serde(default)]
    id: String,
    #[serde(default)]
    to_user_id: String,
    #[serde(default)]
    password: String,
}

pub async fn post_transfer(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<TransferReq>) -> ApiResult {
    match req.action.as_str() {
        "start" => start(hub, headers, req).await,
        "accept" | "decline" | "cancel" => resolve(&hub, &headers, &req),
        _ => Err(bad("未知操作")),
    }
}

async fn start(hub: Hub, headers: HeaderMap, req: TransferReq) -> ApiResult {
    let (hash, attempt_key) = {
        let db = hub.db();
        let me = hub.auth_db(&db, &headers)?;
        require_owner(&db, &me)?;
        // 与登录共用失败计数表，防止拿到令牌的人在此试密码
        let key = format!("{}:transfer", me.username);
        let now = now_ms();
        db.execute("DELETE FROM login_failures WHERE until_ms<=?1", [now])?;
        let attempts: i64 = db.query_row(
            "INSERT INTO login_failures VALUES (?1,1,?2)
             ON CONFLICT(username) DO UPDATE SET attempts=attempts+1 RETURNING attempts",
            params![key, now + crate::LOGIN_WINDOW],
            |r| r.get(0),
        )?;
        if attempts > 5 {
            return Err(ApiError(StatusCode::TOO_MANY_REQUESTS, "尝试过多，请稍后重试".into()));
        }
        (db.query_row("SELECT password_hash FROM users WHERE id=?1", [&me.id], |r| r.get::<_, String>(0))?, key)
    };
    let (password, stored) = (req.password, hash.clone());
    let ok = tokio::task::spawn_blocking(move || {
        PasswordHash::new(&stored).is_ok_and(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
    })
    .await
    .unwrap_or(false);
    if !ok {
        return Err(ApiError(StatusCode::FORBIDDEN, "密码错误".into()));
    }
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let me = hub.auth_db(&tx, &headers)?;
    require_owner(&tx, &me)?;
    tx.execute("DELETE FROM login_failures WHERE username=?1", [&attempt_key])?;
    expire(&tx)?;
    if req.to_user_id == me.id || !user_enabled(&tx, &req.to_user_id)? {
        return Err(bad("请选择另一位已启用的成员"));
    }
    if pending(&tx)?.is_some() {
        return Err(ApiError(StatusCode::CONFLICT, "已有待接受的移交，请先取消".into()));
    }
    let (id, now) = (new_id(), now_ms());
    tx.execute(
        "INSERT INTO owner_transfers VALUES (?1,?2,?3,'pending',?4,?5,NULL)",
        params![id, me.id, req.to_user_id, now + TRANSFER_TTL, now],
    )?;
    audit::log_user(&tx, &me, "owner.transfer_start", &req.to_user_id, json!({}))?;
    let seq = push_event(&tx, &req.to_user_id, &me.id, "owner_transfer", &id,
        &format!("{} 请你接任超级管理员", me.display_name), "请在 72 小时内到「团队 · 通讯录」接受或拒绝")?;
    tx.commit()?;
    if let Some(seq) = seq {
        hub.stream.notify_user_event(&req.to_user_id, seq);
    }
    Ok(Json(json!({"ok": true, "id": id})))
}

fn resolve(hub: &Hub, headers: &HeaderMap, req: &TransferReq) -> ApiResult {
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let me = hub.auth_db(&tx, headers)?;
    expire(&tx)?;
    let mine = |p: &Pending| p.id == req.id && me.id == if req.action == "cancel" { &p.from } else { &p.to }.as_str();
    let Some(p) = pending(&tx)?.filter(mine) else {
        // 保留本次到期处理
        tx.commit()?;
        return Err(ApiError(StatusCode::NOT_FOUND, "移交不存在或已失效".into()));
    };
    let accept = req.action == "accept";
    if accept && (!is_owner(&tx, &p.from)? || !user_enabled(&tx, &p.from)?) {
        return Err(ApiError(StatusCode::CONFLICT, "发起人已不是超级管理员".into()));
    }
    let (status, action) = match req.action.as_str() {
        "accept" => ("accepted", "owner.transfer_accept"),
        "decline" => ("declined", "owner.transfer_decline"),
        _ => ("cancelled", "owner.transfer_cancel"),
    };
    tx.execute("UPDATE owner_transfers SET status=?1,resolved_at=?2 WHERE id=?3", params![status, now_ms(), p.id])?;
    if accept {
        switch(&tx, &p.to)?;
    }
    audit::log_user(&tx, &me, action, &p.to, json!({"from": p.from}))?;
    let other = if req.action == "cancel" { &p.to } else { &p.from };
    let title = match status {
        "accepted" => format!("{} 已接任超级管理员", me.display_name),
        "declined" => format!("{} 拒绝接任超级管理员", me.display_name),
        _ => format!("{} 取消了超级管理员移交", me.display_name),
    };
    let seq = push_event(&tx, other, &me.id, "owner_transfer", &p.id, &title, "")?;
    tx.commit()?;
    if accept {
        hub.stream.disconnect_user(&p.from);
        hub.stream.disconnect_user(&p.to);
    } else if let Some(seq) = seq {
        hub.stream.notify_user_event(other, seq);
    }
    hub.stream.notify_team("contacts.updated", &me.id);
    Ok(Json(json!({"ok": true, "relogin": accept})))
}
