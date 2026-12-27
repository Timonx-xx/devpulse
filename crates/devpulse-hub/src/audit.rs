//! 审计日志：与业务写入同一事务提交，只追加；不记录正文、密钥、令牌、邀请码与本机路径。

use axum::Json;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use devpulse_core::ids::now_ms;
use rusqlite::{Connection, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ApiResult, Hub, User};

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS audit_logs (
           seq INTEGER PRIMARY KEY AUTOINCREMENT, at INTEGER NOT NULL,
           actor_id TEXT NOT NULL, actor_name TEXT NOT NULL, action TEXT NOT NULL,
           target_kind TEXT NOT NULL, target_id TEXT NOT NULL, project_id TEXT,
           detail_json TEXT NOT NULL DEFAULT '{}'
         );
         CREATE INDEX IF NOT EXISTS idx_audit_project ON audit_logs(project_id, seq);
         CREATE TRIGGER IF NOT EXISTS audit_no_update BEFORE UPDATE ON audit_logs
           BEGIN SELECT RAISE(ABORT,'audit is append-only'); END;
         CREATE TRIGGER IF NOT EXISTS audit_no_delete BEFORE DELETE ON audit_logs
           BEGIN SELECT RAISE(ABORT,'audit is append-only'); END;",
    )
}

/// 无登录用户的操作者（升级、到期、服务器命令行）。
pub fn system() -> User {
    User { id: String::new(), username: String::new(), display_name: "系统".into(), role: String::new() }
}

pub fn log(
    db: &Connection, actor: &User, action: &str, target: (&str, &str), project_id: Option<&str>, detail: Value,
) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO audit_logs(at,actor_id,actor_name,action,target_kind,target_id,project_id,detail_json)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![now_ms(), actor.id, actor.display_name, action, target.0, target.1, project_id, detail.to_string()],
    )?;
    Ok(())
}

/// 对成员账号的操作；`name` 为当时的显示名。
pub fn log_user(db: &Connection, actor: &User, action: &str, user_id: &str, mut detail: Value) -> rusqlite::Result<()> {
    let name: String = db.query_row("SELECT display_name FROM users WHERE id=?1", [user_id], |r| r.get(0))?;
    detail["name"] = json!(name);
    log(db, actor, action, ("user", user_id), None, detail)
}

#[derive(Deserialize)]
pub struct AuditQuery {
    #[serde(default)]
    before: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
    /// 只看某个对象（如共享中心条目）的记录；可见性规则不变
    #[serde(default)]
    target: Option<String>,
    /// 只看某类动作（如 `capsule.cancel_denied`）；可见性规则不变
    #[serde(default)]
    action: Option<String>,
}

/// 可见性：
/// - 项目专属条目：仅当前项目成员；未加入的管理员只见下架类记录（标题、发布者、理由）；
/// - 其余记录：管理员全部可见，成员仅见与自己或所在项目相关的。
pub async fn list(State(hub): State<Hub>, headers: HeaderMap, Query(q): Query<AuditQuery>) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let mut st = db.prepare(
        "WITH v AS (
           SELECT a.*, a.project_id IS NOT NULL AND EXISTS(
             SELECT 1 FROM hub_project_members m WHERE m.project_id=a.project_id AND m.user_id=?1) AS joined
           FROM audit_logs a WHERE a.seq<?3 AND (?5 IS NULL OR a.target_id=?5) AND (?6 IS NULL OR a.action=?6))
         SELECT seq,at,actor_id,actor_name,action,target_kind,target_id,project_id,detail_json FROM v
         WHERE CASE WHEN target_kind='store_item' AND project_id IS NOT NULL
           THEN joined OR (?2 AND action IN ('store.remove','store.restore','store.security'))
           ELSE ?2 OR joined OR actor_id=?1 OR target_id=?1
             OR (target_kind='store_item' AND json_extract(detail_json,'$.author_id')=?1)
           END
         ORDER BY seq DESC LIMIT ?4",
    )?;
    let mut logs: Vec<Value> = st
        .query_map(params![user.id, user.role == "admin", q.before.unwrap_or(i64::MAX), limit + 1, q.target, q.action], |r| {
            let detail: String = r.get(8)?;
            Ok(json!({
                "seq": r.get::<_, i64>(0)?, "at": r.get::<_, i64>(1)?,
                "actor_id": r.get::<_, String>(2)?, "actor_name": r.get::<_, String>(3)?,
                "action": r.get::<_, String>(4)?, "target_kind": r.get::<_, String>(5)?,
                "target_id": r.get::<_, String>(6)?, "project_id": r.get::<_, Option<String>>(7)?,
                "detail": serde_json::from_str::<Value>(&detail).unwrap_or_default(),
            }))
        })?
        .collect::<Result<_, _>>()?;
    let has_more = logs.len() as i64 > limit;
    logs.truncate(limit as usize);
    Ok(Json(json!({"logs": logs, "has_more": has_more})))
}
