//! Hub 团队元数据与多项目隔离管理（M1：一团队多项目 + 资产硬隔离）。
//!
//! 职责：
//! - 稳定团队标识 `team_meta(team_id, name)`；
//! - `hub_projects` 与 `hub_project_members(maintainer | developer)`；
//! - 服务端项目访问与管理权限判定（非项目成员对 `private` 项目一律 403）；
//! - 已有 Hub 升级时若历史 `#default` 默认项目为空自动归档隐藏，有数据则保留但不作为新内容默认落点。

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use devpulse_core::ids::{new_id, now_ms};
use devpulse_core::remote::sanitize_remote;
use devpulse_core::sync::repo_key;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ApiError, ApiResult, Hub, User, bad, require_admin};

pub const LEGACY_DEFAULT_PROJECT_SLUG: &str = "default";
const MIGRATION_ARCHIVE_EMPTY_DEFAULT: &str = "archive_empty_default_project_v1";

pub const PROJECTS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS hub_migrations (
  name       TEXT PRIMARY KEY,
  applied_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS team_meta (
  id                  INTEGER PRIMARY KEY CHECK (id = 1),
  team_id             TEXT NOT NULL,
  name                TEXT NOT NULL,
  require_commit_hook INTEGER NOT NULL DEFAULT 0,
  updated_at          INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS hub_projects (
  id                    TEXT PRIMARY KEY,
  slug                  TEXT NOT NULL UNIQUE COLLATE NOCASE,
  name                  TEXT NOT NULL,
  repo_key              TEXT,
  sanitized_remote      TEXT,
  visibility            TEXT NOT NULL DEFAULT 'private' CHECK (visibility IN ('private','team')),
  drift_policy          TEXT NOT NULL DEFAULT 'warn_confirm' CHECK (drift_policy IN ('warn_confirm','block')),
  allow_unpushed_patch  INTEGER NOT NULL DEFAULT 0,
  default_env_key       TEXT NOT NULL DEFAULT '',
  commit_url_template   TEXT,
  allow_http_commit_url INTEGER NOT NULL DEFAULT 0,
  impact_policy         TEXT NOT NULL DEFAULT 'manual' CHECK (impact_policy IN ('manual','rule_only','auto_on_intake')),
  archived_at           INTEGER,
  created_by            TEXT NOT NULL,
  created_at            INTEGER NOT NULL,
  updated_at            INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_hub_projects_repo_key ON hub_projects(repo_key) WHERE repo_key IS NOT NULL;
CREATE TABLE IF NOT EXISTS hub_project_members (
  project_id   TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  project_role TEXT NOT NULL DEFAULT 'developer' CHECK (project_role IN ('maintainer','developer')),
  added_at     INTEGER NOT NULL,
  PRIMARY KEY (project_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_hub_project_members_user ON hub_project_members(user_id);
"#;

fn table_has_column(conn: &Connection, table: &str, col: &str) -> rusqlite::Result<bool> {
    let mut st = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let found = st
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(Result::ok)
        .any(|name| name == col);
    Ok(found)
}

/// 幂等升级项目相关表结构；仅在升级前存在无归属历史记录（胶囊/任务/飞书派活）的旧单团队库时生成历史默认项目承接。
pub fn ensure_project_migrations(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(PROJECTS_SCHEMA)?;

    let now = now_ms();
    if !table_has_column(conn, "team_meta", "require_commit_hook")? {
        conn.execute(
            "ALTER TABLE team_meta ADD COLUMN require_commit_hook INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    let has_meta: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM team_meta WHERE id=1)", [], |r| r.get(0))?;
    if !has_meta {
        conn.execute(
            "INSERT INTO team_meta(id,team_id,name,require_commit_hook,updated_at) VALUES (1,?1,?2,0,?3)",
            params![new_id(), "我的团队", now],
        )?;
    }

    if !table_has_column(conn, "hub_projects", "drift_policy")? {
        conn.execute(
            "ALTER TABLE hub_projects ADD COLUMN drift_policy TEXT NOT NULL DEFAULT 'warn_confirm' CHECK (drift_policy IN ('warn_confirm','block'))",
            [],
        )?;
    }
    if !table_has_column(conn, "hub_projects", "allow_unpushed_patch")? {
        conn.execute(
            "ALTER TABLE hub_projects ADD COLUMN allow_unpushed_patch INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !table_has_column(conn, "hub_projects", "default_env_key")? {
        conn.execute(
            "ALTER TABLE hub_projects ADD COLUMN default_env_key TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    if !table_has_column(conn, "hub_projects", "commit_url_template")? {
        conn.execute(
            "ALTER TABLE hub_projects ADD COLUMN commit_url_template TEXT",
            [],
        )?;
    }
    if !table_has_column(conn, "hub_projects", "allow_http_commit_url")? {
        conn.execute(
            "ALTER TABLE hub_projects ADD COLUMN allow_http_commit_url INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !table_has_column(conn, "hub_projects", "multi_assignee_enabled")? {
        conn.execute("ALTER TABLE hub_projects ADD COLUMN multi_assignee_enabled INTEGER NOT NULL DEFAULT 1", [])?;
    }
    if !table_has_column(conn, "hub_projects", "impact_policy")? {
        conn.execute(
            "ALTER TABLE hub_projects ADD COLUMN impact_policy TEXT NOT NULL DEFAULT 'manual' CHECK (impact_policy IN ('manual','rule_only','auto_on_intake'))",
            [],
        )?;
    }
    if !table_has_column(conn, "invites", "project_ids_json")? {
        conn.execute("ALTER TABLE invites ADD COLUMN project_ids_json TEXT", [])?;
    }
    if !table_has_column(conn, "capsules", "project_id")? {
        conn.execute("ALTER TABLE capsules ADD COLUMN project_id TEXT REFERENCES hub_projects(id)", [])?;
    }
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_capsules_project ON capsules(project_id, updated_at DESC)",
        [],
    )?;
    if !table_has_column(conn, "team_tasks", "project_id")? {
        conn.execute("ALTER TABLE team_tasks ADD COLUMN project_id TEXT REFERENCES hub_projects(id)", [])?;
    }
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_team_tasks_project ON team_tasks(project_id, last_activity_at DESC)",
        [],
    )?;
    if !table_has_column(conn, "feishu_dispatches", "project_id")? {
        conn.execute(
            "ALTER TABLE feishu_dispatches ADD COLUMN project_id TEXT REFERENCES hub_projects(id)",
            [],
        )?;
    }
    conn.execute(
        "CREATE INDEX IF NOT EXISTS idx_feishu_dispatches_project ON feishu_dispatches(project_id, created_at DESC)",
        [],
    )?;

    // 旧单团队库平滑过渡：仅在存在无 project_id 的历史记录时才生成历史默认项目承接，
    // 新 Hub 初始化后（仅有用户、无项目且无遗留记录）重启不再自动创建 #default。
    let has_projects: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM hub_projects)", [], |r| r.get(0))?;
    let has_users: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM users)", [], |r| r.get(0))?;
    if !has_projects && has_users {
        let has_legacy_data: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM capsules WHERE project_id IS NULL)
                 OR EXISTS(SELECT 1 FROM team_tasks WHERE project_id IS NULL)
                 OR EXISTS(SELECT 1 FROM feishu_dispatches WHERE project_id IS NULL)",
            [],
            |r| r.get(0),
        )?;
        if has_legacy_data {
            let creator: String = conn
                .query_row(
                    "SELECT id FROM users ORDER BY (role='admin') DESC, created_at ASC LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .unwrap_or_else(|_| "system".into());
            let pid = new_id();
            conn.execute(
                "INSERT INTO hub_projects(id,slug,name,repo_key,sanitized_remote,visibility,archived_at,created_by,created_at,updated_at)
                 VALUES (?1,?2,'默认项目',NULL,NULL,'private',NULL,?3,?4,?4)",
                params![pid, LEGACY_DEFAULT_PROJECT_SLUG, creator, now],
            )?;
            conn.execute(
                "INSERT OR IGNORE INTO hub_project_members(project_id,user_id,project_role,added_at)
                 SELECT ?1, id, CASE WHEN role='admin' THEN 'maintainer' ELSE 'developer' END, ?2 FROM users",
                params![pid, now],
            )?;
            conn.execute("UPDATE capsules SET project_id=?1 WHERE project_id IS NULL", [&pid])?;
            conn.execute("UPDATE team_tasks SET project_id=?1 WHERE project_id IS NULL", [&pid])?;
            conn.execute("UPDATE feishu_dispatches SET project_id=?1 WHERE project_id IS NULL", [&pid])?;
        }
    }

    Ok(())
}

/// 已有 Hub 升级时处理历史 `#default` 默认项目：
/// - 若默认项目为空（无胶囊/提单、无飞书源绑定、无有效项目知识库数据）则自动归档隐藏；
/// - 若已有数据则保留，但后续不作为新内容的默认落点。
/// 幂等记录迁移标记，避免管理员后续手动取消归档后重启被重新归档。
pub fn archive_empty_default_project(conn: &Connection) -> rusqlite::Result<bool> {
    let applied: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM hub_migrations WHERE name=?1)",
        [MIGRATION_ARCHIVE_EMPTY_DEFAULT],
        |r| r.get(0),
    )?;
    if applied {
        return Ok(false);
    }

    let now = now_ms();
    let mut archived = false;
    if let Some(pid) = conn
        .query_row(
            "SELECT id FROM hub_projects WHERE slug=?1 COLLATE NOCASE AND archived_at IS NULL LIMIT 1",
            [LEGACY_DEFAULT_PROJECT_SLUG],
            |r| r.get::<_, String>(0),
        )
        .optional()?
    {
        let has_data: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM capsules WHERE project_id=?1)
                 OR EXISTS(SELECT 1 FROM hub_feishu_bindings WHERE project_id=?1)
                 OR EXISTS(SELECT 1 FROM hub_kb_entries WHERE scope='project' AND project_id=?1 AND deleted_at IS NULL)",
            [&pid],
            |r| r.get(0),
        )?;
        if !has_data {
            conn.execute(
                "UPDATE hub_projects SET archived_at=?1, updated_at=?1 WHERE id=?2 AND archived_at IS NULL",
                params![now, pid],
            )?;
            archived = true;
        }
    }

    conn.execute(
        "INSERT OR IGNORE INTO hub_migrations(name, applied_at) VALUES (?1, ?2)",
        params![MIGRATION_ARCHIVE_EMPTY_DEFAULT, now],
    )?;
    Ok(archived)
}

pub fn load_team_meta(db: &Connection) -> rusqlite::Result<(String, String)> {
    db.query_row("SELECT team_id, name FROM team_meta WHERE id=1", [], |r| {
        Ok((r.get(0)?, r.get(1)?))
    })
}

pub fn load_team_require_commit_hook(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row("SELECT require_commit_hook FROM team_meta WHERE id=1", [], |r| {
        Ok(r.get::<_, i64>(0)? != 0)
    })
}

/// 资产访问硬边界：项目必须存在且未归档，并且为 `team` 可见或用户在 `hub_project_members` 中。
/// 注意：即使是 Hub 管理员，也不自动获得未加入的 `private` 项目资产读写权。
pub fn can_access_project(db: &Connection, user_id: &str, project_id: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(
           SELECT 1 FROM hub_projects p
           WHERE p.id=?1 AND p.archived_at IS NULL
             AND (p.visibility='team'
                  OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?2))
         )",
        params![project_id, user_id],
        |r| r.get(0),
    )
}

/// 项目是否对全团队可见。
pub fn is_team_visible(db: &Connection, project_id: &str) -> rusqlite::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM hub_projects WHERE id=?1 AND visibility='team')", [project_id], |r| r.get(0))
}

/// 严格成员判定：只看成员表，不因 `team` 可见或管理员身份放行。
pub fn is_project_member(db: &Connection, user_id: &str, project_id: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM hub_project_members m JOIN hub_projects p ON p.id=m.project_id
         WHERE m.project_id=?1 AND m.user_id=?2 AND p.archived_at IS NULL)",
        params![project_id, user_id],
        |r| r.get(0),
    )
}

pub fn audit_member(db: &Connection, actor: &User, action: &str, project_id: &str, user_id: &str, mut detail: Value) -> rusqlite::Result<()> {
    detail["project_name"] = json!(db.query_row("SELECT name FROM hub_projects WHERE id=?1", [project_id], |r| r.get::<_, String>(0))?);
    detail["name"] = json!(db.query_row("SELECT display_name FROM users WHERE id=?1", [user_id], |r| r.get::<_, String>(0)).optional()?);
    crate::audit::log(db, actor, action, ("user", user_id), Some(project_id), detail)
}

pub fn can_manage_project(db: &Connection, user: &User, project_id: &str) -> rusqlite::Result<bool> {
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM hub_projects WHERE id=?1)", [project_id], |r| r.get(0))?;
    if !exists {
        return Ok(false);
    }
    if user.role == "admin" {
        return Ok(true);
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM hub_project_members WHERE project_id=?1 AND user_id=?2 AND project_role='maintainer')",
        params![project_id, user.id],
        |r| r.get(0),
    )
}

/// 项目资产级管理权限（H4 硬边界）：
/// 仅「已加入该项目的团队管理员」或「项目维护者」可管理环境分支映射、强制重置快照、删除项目知识词条等；
/// 未加入 `private` 项目的团队 `admin` 一律返回 `false`（403），杜绝绕过 `can_access_project`。
pub fn can_manage_project_assets(db: &Connection, user: &User, project_id: &str) -> rusqlite::Result<bool> {
    if !can_access_project(db, &user.id, project_id)? {
        return Ok(false);
    }
    if user.role == "admin" {
        return Ok(true);
    }
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM hub_project_members WHERE project_id=?1 AND user_id=?2 AND project_role='maintainer')",
        params![project_id, user.id],
        |r| r.get(0),
    )
}

pub fn find_project_by_remote(db: &Connection, remote: &str) -> rusqlite::Result<Option<String>> {
    let Some(rk) = repo_key(remote) else {
        return Ok(None);
    };
    db.query_row(
        "SELECT id FROM hub_projects
         WHERE repo_key=?1 AND archived_at IS NULL AND LOWER(slug)<>?2
         ORDER BY created_at ASC LIMIT 1",
        params![rk, LEGACY_DEFAULT_PROJECT_SLUG],
        |r| r.get(0),
    )
    .optional()
}

/// 查找用户最近使用过的活跃非默认项目（永不返回 `#default`）。
/// 若指定 `peer_user_id`，要求发送方与接收方均具备该项目访问权限。
pub fn find_recent_project_for_user(
    db: &Connection,
    user_id: &str,
    peer_user_id: Option<&str>,
) -> rusqlite::Result<Option<String>> {
    let mut st = db.prepare(
        "SELECT u.project_id
         FROM (
           SELECT project_id, updated_at AS ts, no AS tie FROM capsules
             WHERE project_id IS NOT NULL AND (from_user=?1 OR to_user=?1)
           UNION ALL
           SELECT project_id, updated_at AS ts, version AS tie FROM hub_kb_entries
             WHERE scope='project' AND project_id<>'' AND updated_by=?1 AND deleted_at IS NULL
           UNION ALL
           SELECT project_id, updated_at AS ts, rowid AS tie FROM feishu_dispatches
             WHERE project_id IS NOT NULL AND target_user_id=?1
         ) u
         JOIN hub_projects p ON p.id = u.project_id
         WHERE p.archived_at IS NULL
           AND LOWER(p.slug) <> ?2
           AND (p.visibility='team'
                OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?1))
           AND (?3 IS NULL
                OR p.visibility='team'
                OR EXISTS(SELECT 1 FROM hub_project_members m2 WHERE m2.project_id=p.id AND m2.user_id=?3))
         GROUP BY u.project_id
         ORDER BY MAX(u.ts) DESC, MAX(u.tie) DESC
         LIMIT 1",
    )?;
    st.query_row(params![user_id, LEGACY_DEFAULT_PROJECT_SLUG, peer_user_id], |r| r.get(0))
        .optional()
}

/// 查找用户最近使用且绑定了飞书多维表/知识库的活跃非默认项目（永不返回 `#default`）。
pub fn find_recent_feishu_intake_project_for_user(
    db: &Connection,
    user_id: &str,
) -> rusqlite::Result<Option<(String, String)>> {
    let mut st = db.prepare(
        "SELECT p.id, p.name
         FROM (
           SELECT project_id, updated_at AS ts, no AS tie FROM capsules
             WHERE project_id IS NOT NULL AND (from_user=?1 OR to_user=?1)
           UNION ALL
           SELECT project_id, updated_at AS ts, version AS tie FROM hub_kb_entries
             WHERE scope='project' AND project_id<>'' AND updated_by=?1 AND deleted_at IS NULL
           UNION ALL
           SELECT project_id, updated_at AS ts, rowid AS tie FROM feishu_dispatches
             WHERE project_id IS NOT NULL AND target_user_id=?1
         ) u
         JOIN hub_projects p ON p.id = u.project_id
         WHERE p.archived_at IS NULL
           AND LOWER(p.slug) <> ?2
           AND (p.visibility='team'
                OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?1))
           AND EXISTS(SELECT 1 FROM hub_feishu_bindings b WHERE b.project_id=p.id AND b.doc_type IN ('bitable','wiki'))
         GROUP BY p.id, p.name
         ORDER BY MAX(u.ts) DESC, MAX(u.tie) DESC
         LIMIT 1",
    )?;
    st.query_row(params![user_id, LEGACY_DEFAULT_PROJECT_SLUG], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
}

/// 按 `#项目名` / slug / name 匹配团队内未归档项目（精确优先，其次唯一前缀/包含）。
pub fn find_project_by_hint(db: &Connection, hint: &str) -> rusqlite::Result<Option<(String, String)>> {
    let q = hint.trim();
    if q.is_empty() {
        return Ok(None);
    }
    if let Some(hit) = db
        .query_row(
            "SELECT id, name FROM hub_projects
             WHERE archived_at IS NULL AND (slug=?1 COLLATE NOCASE OR name=?1 COLLATE NOCASE)
             ORDER BY created_at ASC LIMIT 1",
            [q],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    {
        return Ok(Some(hit));
    }
    let lower = q.to_lowercase();
    let mut st = db.prepare("SELECT id, slug, name FROM hub_projects WHERE archived_at IS NULL")?;
    let matches: Vec<(String, String)> = st
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
        .filter_map(Result::ok)
        .filter(|(_, slug, name)| slug.to_lowercase().contains(&lower) || name.to_lowercase().contains(&lower))
        .map(|(id, _, name)| (id, name))
        .collect();
    if matches.len() == 1 {
        Ok(matches.into_iter().next())
    } else {
        Ok(None)
    }
}

pub fn parse_invite_project_ids(raw: Option<&str>) -> Vec<String> {
    let Some(s) = raw.filter(|x| !x.trim().is_empty()) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(s).unwrap_or_default()
}

fn normalize_slug(raw: Option<&str>, name: &str) -> Result<String, ApiError> {
    if let Some(s) = raw.map(str::trim).filter(|x| !x.is_empty()) {
        let low = s.to_lowercase();
        if low.len() < 2
            || low.len() > 48
            || !low.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
        {
            return Err(bad("项目标识 slug 需为 2-48 位小写字母、数字、- 或 _"));
        }
        return Ok(low);
    }
    let mut slug = String::new();
    let mut prev_dash = false;
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if matches!(c, '-' | '_' | ' ' | '.' | '/') && !slug.is_empty() && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.len() >= 2 {
        Ok(slug.chars().take(40).collect())
    } else {
        let short = &uuid::Uuid::new_v4().simple().to_string()[..8];
        Ok(format!("proj-{short}"))
    }
}

fn clean_remote_and_key(raw: Option<&str>) -> (Option<String>, Option<String>) {
    let sanitized = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(sanitize_remote)
        .filter(|s| !s.is_empty());
    let key = sanitized.as_deref().and_then(repo_key);
    (sanitized, key)
}

fn project_row_json(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let my_role: Option<String> = r.get(12)?;
    Ok(json!({
        "id": r.get::<_, String>(0)?,
        "slug": r.get::<_, String>(1)?,
        "name": r.get::<_, String>(2)?,
        "repo_key": r.get::<_, Option<String>>(3)?,
        "sanitized_remote": r.get::<_, Option<String>>(4)?,
        "visibility": r.get::<_, String>(5)?,
        "drift_policy": r.get::<_, String>(6)?,
        "allow_unpushed_patch": r.get::<_, i64>(7)? != 0,
        "archived_at": r.get::<_, Option<i64>>(8)?,
        "created_by": r.get::<_, String>(9)?,
        "created_at": r.get::<_, i64>(10)?,
        "updated_at": r.get::<_, i64>(11)?,
        "my_role": my_role,
        "is_member": my_role.is_some(),
        "member_count": r.get::<_, i64>(13)?,
        "default_env_key": r.get::<_, String>(14)?,
        "active_env_count": r.get::<_, i64>(15)?,
        "commit_url_template": r.get::<_, Option<String>>(16)?,
        "allow_http_commit_url": r.get::<_, i64>(17)? != 0,
        "impact_policy": r.get::<_, String>(18)?,
        "multi_assignee_enabled": r.get::<_, i64>(19)? != 0,
    }))
}

const PROJECT_SELECT_FOR_USER: &str = "
SELECT p.id, p.slug, p.name, p.repo_key, p.sanitized_remote, p.visibility, p.drift_policy, p.allow_unpushed_patch, p.archived_at,
       p.created_by, p.created_at, p.updated_at,
       (SELECT m.project_role FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?1),
       (SELECT COUNT(*) FROM hub_project_members m JOIN users u ON u.id=m.user_id
        WHERE m.project_id=p.id AND u.id NOT IN (SELECT user_id FROM disabled_users)),
       p.default_env_key,
       (SELECT COUNT(*) FROM hub_project_env_branches e WHERE e.project_id=p.id AND e.state='active'),
       p.commit_url_template,
       p.allow_http_commit_url,
       p.impact_policy,
       p.multi_assignee_enabled
FROM hub_projects p
";

// ---------------------------------------------------------------- REST 接口

pub async fn get_team_meta(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    hub.auth_db(&db, &headers)?;
    let (team_id, name) = load_team_meta(&db)?;
    let require_commit_hook = load_team_require_commit_hook(&db).unwrap_or(false);
    let personal = crate::pairing::personal(&db)?;
    Ok(Json(json!({
        "team_id": team_id,
        "name": name,
        "require_commit_hook": require_commit_hook,
        "personal": personal,
    })))
}

#[derive(Deserialize, Default)]
pub struct UpdateTeamReq {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub require_commit_hook: Option<bool>,
}

pub async fn update_team_meta(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<UpdateTeamReq>) -> ApiResult {
    if req.name.is_none() && req.require_commit_hook.is_none() {
        return Err(bad("请提供要更新的团队名称或策略配置"));
    }
    let next_name = match req.name {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.chars().count() > 64 {
                return Err(bad("团队名称需为 1-64 个字符"));
            }
            Some(trimmed.to_string())
        }
        None => None,
    };
    let db = hub.db();
    let actor = hub.auth_db(&db, &headers)?;
    require_admin(&actor)?;
    let now = now_ms();
    if let Some(ref name) = next_name {
        db.execute("UPDATE team_meta SET name=?1, updated_at=?2 WHERE id=1", params![name, now])?;
    }
    if let Some(require_hook) = req.require_commit_hook {
        let v: i64 = if require_hook { 1 } else { 0 };
        db.execute(
            "UPDATE team_meta SET require_commit_hook=?1, updated_at=?2 WHERE id=1",
            params![v, now],
        )?;
    }
    let (team_id, saved_name) = load_team_meta(&db)?;
    let require_commit_hook = load_team_require_commit_hook(&db).unwrap_or(false);
    drop(db);
    hub.stream.notify_team("projects.updated", &actor.id);
    Ok(Json(json!({
        "ok": true,
        "team_id": team_id,
        "name": saved_name,
        "require_commit_hook": require_commit_hook,
    })))
}

#[derive(Deserialize, Default)]
pub struct ListProjectsQuery {
    #[serde(default, deserialize_with = "crate::de_opt_bool")]
    pub all: Option<bool>,
    #[serde(default, deserialize_with = "crate::de_opt_bool")]
    pub include_archived: Option<bool>,
}

pub async fn list_projects(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Query(q): Query<ListProjectsQuery>,
) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    let admin_all = user.role == "admin" && q.all.unwrap_or(false);
    let include_archived = user.role == "admin" && q.include_archived.unwrap_or(false);

    let mut clauses = Vec::new();
    if !include_archived {
        clauses.push("p.archived_at IS NULL");
    }
    if !admin_all {
        clauses.push("(p.visibility='team' OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?1))");
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "{PROJECT_SELECT_FOR_USER} {where_sql} ORDER BY p.archived_at IS NOT NULL ASC, (LOWER(p.slug) = '{LEGACY_DEFAULT_PROJECT_SLUG}') ASC, p.created_at ASC"
    );
    let mut st = db.prepare(&sql)?;
    let projects: Vec<Value> = st
        .query_map([&user.id], project_row_json)?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({ "projects": projects })))
}

#[derive(Deserialize)]
pub struct CreateProjectReq {
    pub name: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub remote_url: Option<String>,
    #[serde(default)]
    pub visibility: Option<String>,
    #[serde(default)]
    pub drift_policy: Option<String>,
}

pub async fn create_project(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<CreateProjectReq>,
) -> ApiResult {
    let name = req.name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(bad("项目名称需为 1-64 个字符"));
    }
    let visibility = req.visibility.as_deref().unwrap_or("private").trim();
    if !matches!(visibility, "private" | "team") {
        return Err(bad("项目可见性仅支持 private 或 team"));
    }
    let drift_policy = req.drift_policy.as_deref().unwrap_or("warn_confirm").trim();
    if !matches!(drift_policy, "warn_confirm" | "block") {
        return Err(bad("偏离检测策略仅支持 warn_confirm 或 block"));
    }
    let slug = normalize_slug(req.slug.as_deref(), name)?;
    let (sanitized_remote, rk) = clean_remote_and_key(req.remote_url.as_deref());

    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let actor = hub.auth_db(&tx, &headers)?;
    require_admin(&actor)?;

    let dup: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM hub_projects WHERE slug=?1)", [&slug], |r| r.get(0))?;
    if dup {
        return Err(ApiError(StatusCode::CONFLICT, format!("项目标识 `{slug}` 已存在")));
    }

    let id = new_id();
    let now = now_ms();
    tx.execute(
        "INSERT INTO hub_projects(id,slug,name,repo_key,sanitized_remote,visibility,drift_policy,archived_at,created_by,created_at,updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,NULL,?8,?9,?9)",
        params![id, slug, name, rk, sanitized_remote, visibility, drift_policy, actor.id, now],
    )?;
    tx.execute(
        "INSERT INTO hub_project_members(project_id,user_id,project_role,added_at) VALUES (?1,?2,'maintainer',?3)",
        params![id, actor.id, now],
    )?;
    let proj = tx.query_row(
        &format!("{PROJECT_SELECT_FOR_USER} WHERE p.id=?2"),
        params![actor.id, id],
        project_row_json,
    )?;
    tx.commit()?;
    hub.stream.notify_team("projects.updated", &actor.id);
    Ok(Json(json!({ "project": proj })))
}

#[derive(Deserialize, Default)]
pub struct UpdateProjectReq {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub remote_url: Option<String>,
    #[serde(default)]
    pub clear_remote: bool,
    #[serde(default)]
    pub visibility: Option<String>,
    #[serde(default)]
    pub drift_policy: Option<String>,
    #[serde(default)]
    pub allow_unpushed_patch: Option<bool>,
    /// 群里 @多人时是否拆成协作单。
    #[serde(default)]
    pub multi_assignee_enabled: Option<bool>,
    #[serde(default)]
    pub archived: Option<bool>,
}

pub async fn update_project(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<UpdateProjectReq>,
) -> ApiResult {
    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let actor = hub.auth_db(&tx, &headers)?;
    let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM hub_projects WHERE id=?1)", [&id], |r| r.get(0))?;
    if !exists {
        return Err(ApiError(StatusCode::NOT_FOUND, "项目不存在".into()));
    }
    if req.drift_policy.is_some() && actor.role != "admin" {
        return Err(ApiError(StatusCode::FORBIDDEN, "仅团队管理员可修改偏离检测强制策略".into()));
    }
    if !can_manage_project(&tx, &actor, &id)? {
        return Err(ApiError(StatusCode::FORBIDDEN, "仅团队管理员或项目维护者可修改项目".into()));
    }

    let (cur_name, cur_remote, cur_rk, cur_vis, cur_drift, cur_patch, cur_arch): (
        String,
        Option<String>,
        Option<String>,
        String,
        String,
        i64,
        Option<i64>,
    ) = tx.query_row(
        "SELECT name, sanitized_remote, repo_key, visibility, drift_policy, allow_unpushed_patch, archived_at FROM hub_projects WHERE id=?1",
        [&id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
    )?;

    let next_name = match req.name {
        Some(raw) => {
            let t = raw.trim();
            if t.is_empty() || t.chars().count() > 64 {
                return Err(bad("项目名称需为 1-64 个字符"));
            }
            t.to_string()
        }
        None => cur_name,
    };
    let next_vis = match req.visibility {
        Some(v) => {
            let t = v.trim();
            if !matches!(t, "private" | "team") {
                return Err(bad("项目可见性仅支持 private 或 team"));
            }
            t.to_string()
        }
        None => cur_vis,
    };
    let next_drift = match req.drift_policy {
        Some(v) => {
            let t = v.trim();
            if !matches!(t, "warn_confirm" | "block") {
                return Err(bad("偏离检测策略仅支持 warn_confirm 或 block"));
            }
            t.to_string()
        }
        None => cur_drift,
    };
    let (next_remote, next_rk) = if req.clear_remote {
        (None, None)
    } else if let Some(raw) = req.remote_url {
        clean_remote_and_key(Some(&raw))
    } else {
        (cur_remote, cur_rk)
    };
    let now = now_ms();
    let next_arch = match req.archived {
        Some(true) => Some(cur_arch.unwrap_or(now)),
        Some(false) => None,
        None => cur_arch,
    };

    let next_patch: i64 = match req.allow_unpushed_patch {
        Some(true) => 1,
        Some(false) => 0,
        None => cur_patch,
    };
    tx.execute(
        "UPDATE hub_projects SET name=?1, sanitized_remote=?2, repo_key=?3, visibility=?4, drift_policy=?5, allow_unpushed_patch=?6, archived_at=?7, updated_at=?8 WHERE id=?9",
        params![next_name, next_remote, next_rk, next_vis, next_drift, next_patch, next_arch, now, id],
    )?;
    if let Some(on) = req.multi_assignee_enabled {
        tx.execute("UPDATE hub_projects SET multi_assignee_enabled=?1 WHERE id=?2", params![on, id])?;
    }
    let proj = tx.query_row(
        &format!("{PROJECT_SELECT_FOR_USER} WHERE p.id=?2"),
        params![actor.id, id],
        project_row_json,
    )?;
    tx.commit()?;
    hub.stream.notify_team("projects.updated", &actor.id);
    Ok(Json(json!({ "project": proj })))
}

pub async fn delete_project(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let actor = hub.auth_db(&tx, &headers)?;
    require_admin(&actor)?;
    let now = now_ms();
    let n = tx.execute(
        "UPDATE hub_projects SET archived_at=COALESCE(archived_at,?1), updated_at=?1 WHERE id=?2",
        params![now, id],
    )?;
    if n == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND, "项目不存在".into()));
    }
    tx.commit()?;
    hub.stream.notify_team("projects.updated", &actor.id);
    Ok(Json(json!({ "ok": true, "archived_id": id })))
}

pub async fn list_project_members(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM hub_projects WHERE id=?1)", [&id], |r| r.get(0))?;
    if !exists {
        return Err(ApiError(StatusCode::NOT_FOUND, "项目不存在".into()));
    }
    if user.role != "admin" && !can_access_project(&db, &user.id, &id)? {
        return Err(ApiError(StatusCode::FORBIDDEN, "无权查看该项目成员".into()));
    }
    let mut st = db.prepare(
        "SELECT m.user_id, u.username, u.display_name, u.role, m.project_role, m.added_at,
                u.id IN (SELECT user_id FROM disabled_users)
         FROM hub_project_members m
         JOIN users u ON u.id=m.user_id
         WHERE m.project_id=?1
         ORDER BY (m.project_role='maintainer') DESC, u.display_name COLLATE NOCASE",
    )?;
    let members: Vec<Value> = st
        .query_map([&id], |r| {
            Ok(json!({
                "user_id": r.get::<_, String>(0)?,
                "username": r.get::<_, String>(1)?,
                "display_name": r.get::<_, String>(2)?,
                "role": r.get::<_, String>(3)?,
                "project_role": r.get::<_, String>(4)?,
                "added_at": r.get::<_, i64>(5)?,
                "disabled": r.get::<_, bool>(6)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({ "members": members })))
}

#[derive(Deserialize)]
pub struct AddProjectMemberReq {
    pub user_id: String,
    #[serde(default)]
    pub project_role: Option<String>,
}

pub async fn upsert_project_member(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<AddProjectMemberReq>,
) -> ApiResult {
    let role = req.project_role.as_deref().unwrap_or("developer").trim();
    if !matches!(role, "maintainer" | "developer") {
        return Err(bad("项目角色仅支持 maintainer 或 developer"));
    }
    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let actor = hub.auth_db(&tx, &headers)?;
    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM hub_projects WHERE id=?1 AND archived_at IS NULL)",
        [&id],
        |r| r.get(0),
    )?;
    if !exists {
        return Err(ApiError(StatusCode::NOT_FOUND, "项目不存在或已归档".into()));
    }
    if !can_manage_project(&tx, &actor, &id)? {
        return Err(ApiError(StatusCode::FORBIDDEN, "仅团队管理员或项目维护者可管理项目成员".into()));
    }
    let user_ok: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM users WHERE id=?1 AND id NOT IN (SELECT user_id FROM disabled_users))",
        [&req.user_id],
        |r| r.get(0),
    )?;
    if !user_ok {
        return Err(bad("目标成员不存在或已停用"));
    }
    let now = now_ms();
    let old: Option<String> = tx
        .query_row("SELECT project_role FROM hub_project_members WHERE project_id=?1 AND user_id=?2", params![id, req.user_id], |r| r.get(0))
        .optional()?;
    if old.as_deref() != Some(role) {
        let action = if old.is_some() { "project.member_role" } else { "project.member_add" };
        audit_member(&tx, &actor, action, &id, &req.user_id, json!({"from": old, "to": role}))?;
    }
    tx.execute(
        "INSERT INTO hub_project_members(project_id,user_id,project_role,added_at) VALUES (?1,?2,?3,?4)
         ON CONFLICT(project_id,user_id) DO UPDATE SET project_role=excluded.project_role",
        params![id, req.user_id, role, now],
    )?;
    tx.commit()?;
    hub.stream.notify_team("projects.updated", &actor.id);
    Ok(Json(json!({ "ok": true, "project_id": id, "user_id": req.user_id, "project_role": role })))
}

pub async fn remove_project_member(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path((id, user_id)): Path<(String, String)>,
) -> ApiResult {
    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let actor = hub.auth_db(&tx, &headers)?;
    if !can_manage_project(&tx, &actor, &id)? {
        return Err(ApiError(StatusCode::FORBIDDEN, "仅团队管理员或项目维护者可移除项目成员".into()));
    }
    let n = tx.execute(
        "DELETE FROM hub_project_members WHERE project_id=?1 AND user_id=?2",
        params![id, user_id],
    )?;
    if n == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND, "该成员不在此项目中".into()));
    }
    audit_member(&tx, &actor, "project.member_remove", &id, &user_id, json!({}))?;
    // 团队可见项目移出成员名单后仍可访问，工作不受影响
    let mut after = crate::handover::After::default();
    let released = if can_access_project(&tx, &user_id, &id)? {
        crate::handover::Work::default()
    } else {
        crate::handover::release_member_work(&tx, &actor, &user_id, Some(&id), now_ms(), &mut after)?
    };
    tx.commit()?;
    after.run(&hub, &actor.id);
    hub.stream.notify_team("projects.updated", &actor.id);
    Ok(Json(json!({ "ok": true, "released": released })))
}
