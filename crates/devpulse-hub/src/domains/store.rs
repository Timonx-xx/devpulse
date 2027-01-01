//! 共享中心目录：上架、发版、推荐、下架。不触发任何安装。
//!
//! 可见性：通用条目全团队可见；项目专属条目只看成员表，越权统一 404。
//! 唯一例外是未加入项目的管理员可凭标题与发布者下架（`/api/store/moderation`）。

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use devpulse_core::ids::{new_id, now_ms};
use devpulse_core::sanitize::detect_secret_reason;
use devpulse_core::store_mcp::McpTemplate;
use devpulse_core::store_pkg::{self, Manifest, PkgFile};
use devpulse_core::store_scan::{self, Finding, Inspection, Metadata, ScanReport, Severity};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{ApiError, ApiResult, Hub, User, audit, bad, projects::is_project_member, push_event, require_admin};

/// 15 MiB 插件包经 Base64 后约 20 MiB，留足 JSON 清单余量。
pub const BODY_LIMIT: usize = 22 * 1024 * 1024;

pub fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS store_items (
           id TEXT PRIMARY KEY,
           kind TEXT NOT NULL CHECK (kind IN ('rule','skill','mcp','plugin')),
           scope TEXT NOT NULL CHECK (scope IN ('general','project')),
           project_id TEXT REFERENCES hub_projects(id),
           slug TEXT NOT NULL, name TEXT NOT NULL, summary TEXT NOT NULL DEFAULT '',
           -- 不设外键：注销成员会硬删 users 行，条目须保留署名
           author_id TEXT NOT NULL, author_name TEXT NOT NULL,
           forked_from TEXT, forked_credit TEXT,
           latest_version INTEGER NOT NULL,
           status TEXT NOT NULL DEFAULT 'listed' CHECK (status IN ('listed','withdrawn','removed')),
           security_flag INTEGER NOT NULL DEFAULT 0, status_reason TEXT,
           recommended_at INTEGER, recommended_by TEXT,
           created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
           CHECK ((scope='project') = (project_id IS NOT NULL))
         );
         CREATE UNIQUE INDEX IF NOT EXISTS idx_store_items_slug ON store_items(kind, scope, COALESCE(project_id,''), slug);
         CREATE TABLE IF NOT EXISTS store_versions (
           item_id TEXT NOT NULL REFERENCES store_items(id), version INTEGER NOT NULL,
           manifest_json TEXT NOT NULL, digest TEXT NOT NULL, changelog TEXT NOT NULL DEFAULT '',
           published_by TEXT NOT NULL, published_at INTEGER NOT NULL, withdrawn_at INTEGER,
           PRIMARY KEY (item_id, version)
         );
         CREATE TABLE IF NOT EXISTS store_blobs (
           sha256 TEXT PRIMARY KEY, content BLOB NOT NULL, size INTEGER NOT NULL, created_at INTEGER NOT NULL
         );",
    )?;
    // Schema v11：将旧版 store_items.kind CHECK ('rule','skill','mcp') 无损扩充为含 'plugin'
    let old_ddl: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='store_items'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(ddl) = old_ddl
        && !ddl.contains("'plugin'")
    {
        let fk_was_on: bool = conn.query_row("PRAGMA foreign_keys", [], |r| r.get::<_, i64>(0)).unwrap_or(1) != 0;
        if fk_was_on {
            conn.pragma_update(None, "foreign_keys", "OFF")?;
        }
        let rebuild_res = (|| -> rusqlite::Result<()> {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch(
                "CREATE TABLE store_items_v11 (
                   id TEXT PRIMARY KEY,
                   kind TEXT NOT NULL CHECK (kind IN ('rule','skill','mcp','plugin')),
                   scope TEXT NOT NULL CHECK (scope IN ('general','project')),
                   project_id TEXT REFERENCES hub_projects(id),
                   slug TEXT NOT NULL, name TEXT NOT NULL, summary TEXT NOT NULL DEFAULT '',
                   author_id TEXT NOT NULL, author_name TEXT NOT NULL,
                   forked_from TEXT, forked_credit TEXT,
                   latest_version INTEGER NOT NULL,
                   status TEXT NOT NULL DEFAULT 'listed' CHECK (status IN ('listed','withdrawn','removed')),
                   security_flag INTEGER NOT NULL DEFAULT 0, status_reason TEXT,
                   recommended_at INTEGER, recommended_by TEXT,
                   created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
                   CHECK ((scope='project') = (project_id IS NOT NULL))
                 );
                 INSERT INTO store_items_v11 (
                   id, kind, scope, project_id, slug, name, summary,
                   author_id, author_name, forked_from, forked_credit,
                   latest_version, status, security_flag, status_reason,
                   recommended_at, recommended_by, created_at, updated_at
                 )
                 SELECT
                   id, kind, scope, project_id, slug, name, summary,
                   author_id, author_name, forked_from, forked_credit,
                   latest_version, status, security_flag, status_reason,
                   recommended_at, recommended_by, created_at, updated_at
                 FROM store_items;
                 DROP TABLE store_items;
                 ALTER TABLE store_items_v11 RENAME TO store_items;
                 CREATE UNIQUE INDEX IF NOT EXISTS idx_store_items_slug ON store_items(kind, scope, COALESCE(project_id,''), slug);",
            )?;
            tx.commit()?;
            Ok(())
        })();
        if fk_was_on {
            let _ = conn.pragma_update(None, "foreign_keys", "ON");
        }
        rebuild_res?;
    }
    let has: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('store_versions') WHERE name='scan_json')", [], |r| r.get(0))?;
    if !has {
        conn.execute_batch("ALTER TABLE store_versions ADD COLUMN scan_json TEXT")?;
    }
    Ok(())
}

struct Item {
    id: String,
    kind: String,
    project_id: Option<String>,
    project_name: Option<String>,
    slug: String,
    name: String,
    summary: String,
    author_id: String,
    author_name: String,
    author_active: bool,
    forked_credit: Option<String>,
    latest_version: i64,
    status: String,
    security: bool,
    status_reason: Option<String>,
    recommended: bool,
    created_at: i64,
    updated_at: i64,
    manifest: String,
}

const SELECT: &str = "SELECT i.id,i.kind,i.project_id,p.name,i.slug,i.name,i.summary,i.author_id,i.author_name,
    EXISTS(SELECT 1 FROM users u WHERE u.id=i.author_id),i.forked_credit,i.latest_version,i.status,i.security_flag,
    i.status_reason,i.recommended_at IS NOT NULL,i.created_at,i.updated_at,v.manifest_json
  FROM store_items i JOIN store_versions v ON v.item_id=i.id AND v.version=i.latest_version
  LEFT JOIN hub_projects p ON p.id=i.project_id";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Item> {
    Ok(Item {
        id: r.get(0)?, kind: r.get(1)?, project_id: r.get(2)?, project_name: r.get(3)?, slug: r.get(4)?, name: r.get(5)?,
        summary: r.get(6)?, author_id: r.get(7)?, author_name: r.get(8)?, author_active: r.get(9)?, forked_credit: r.get(10)?,
        latest_version: r.get(11)?, status: r.get(12)?, security: r.get(13)?, status_reason: r.get(14)?, recommended: r.get(15)?,
        created_at: r.get(16)?, updated_at: r.get(17)?, manifest: r.get(18)?,
    })
}

fn missing() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, "条目不存在或无权查看".into())
}

fn find(db: &Connection, id: &str) -> Result<Item, ApiError> {
    db.query_row(&format!("{SELECT} WHERE i.id=?1"), [id], row).optional()?.ok_or_else(missing)
}

impl Item {
    fn in_scope(&self, db: &Connection, user: &User) -> rusqlite::Result<bool> {
        self.project_id.as_deref().map_or(Ok(true), |p| is_project_member(db, &user.id, p))
    }

    /// 推荐、下架权：通用条目为管理员，专属条目为已加入的管理员或项目维护者。
    fn can_moderate(&self, db: &Connection, user: &User) -> rusqlite::Result<bool> {
        let Some(pid) = self.project_id.as_deref() else { return Ok(user.role == "admin") };
        if !is_project_member(db, &user.id, pid)? {
            return Ok(false);
        }
        Ok(user.role == "admin" || db.query_row(
            "SELECT EXISTS(SELECT 1 FROM hub_project_members WHERE project_id=?1 AND user_id=?2 AND project_role='maintainer')",
            params![pid, user.id], |r| r.get::<_, bool>(0),
        )?)
    }

    fn visible(&self, db: &Connection, user: &User) -> rusqlite::Result<bool> {
        Ok(self.in_scope(db, user)?
            && (self.status == "listed" || self.author_id == user.id || (self.status == "removed" && self.can_moderate(db, user)?)))
    }

    fn json(&self, db: &Connection, user: &User) -> rusqlite::Result<Value> {
        let m: Option<Manifest> = serde_json::from_str(&self.manifest).ok();
        let moderate = self.can_moderate(db, user)?;
        Ok(json!({
            "id": self.id, "kind": self.kind, "scope": if self.project_id.is_some() { "project" } else { "general" },
            "project_id": self.project_id, "project_name": self.project_name, "slug": self.slug, "name": self.name,
            "summary": self.summary, "author_id": self.author_id, "author_name": self.author_name,
            "author_active": self.author_active, "forked_credit": self.forked_credit, "latest_version": self.latest_version,
            "agents": m.as_ref().map(|m| &m.agents), "has_script": m.as_ref().is_some_and(|m| m.files.iter().any(|f| f.script)),
            "plugin": m.as_ref().and_then(|m| m.plugin.as_ref()),
            "status": self.status, "security": self.security, "status_reason": self.status_reason,
            "recommended": self.recommended, "created_at": self.created_at, "updated_at": self.updated_at,
            "can_edit": self.author_id == user.id, "can_moderate": moderate,
        }))
    }

    /// 审计只留标题与署名，不含说明和正文。
    fn audit(&self, db: &Connection, user: &User, action: &str, mut detail: Value) -> rusqlite::Result<()> {
        detail["name"] = json!(self.name);
        detail["author_id"] = json!(self.author_id);
        detail["author_name"] = json!(self.author_name);
        audit::log(db, user, action, ("store_item", &self.id), self.project_id.as_deref(), detail)
    }

    fn notify(&self, hub: &Hub, actor: &User) {
        match &self.project_id {
            Some(p) => hub.stream.notify_projects(vec![p.clone()], "store.updated", &actor.id),
            None => hub.stream.notify_team("store.updated", &actor.id),
        }
    }
}

fn load(db: &Connection, user: &User, id: &str) -> Result<Item, ApiError> {
    let item = find(db, id)?;
    if item.visible(db, user)? { Ok(item) } else { Err(missing()) }
}

fn text(label: &str, raw: &str, max: usize, required: bool) -> Result<String, ApiError> {
    let v = raw.trim();
    if required && v.is_empty() {
        return Err(bad(&format!("请填写{label}")));
    }
    if v.chars().count() > max {
        return Err(bad(&format!("{label}最多 {max} 字")));
    }
    Ok(v.to_string())
}

fn enforce_scan(report: &ScanReport, confirmation: Option<&str>) -> Result<(), ApiError> {
    if let Some(finding) = report.findings.iter().find(|f| f.severity == Severity::Block) {
        return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY,
            format!("安全扫描已拦截：{}，{}", finding.location, finding.message)));
    }
    if report.warning_digest.as_deref().is_some_and(|digest| Some(digest) != confirmation) {
        return Err(ApiError(StatusCode::CONFLICT, "安全扫描有警告，请重新预览并确认后再发布".into()));
    }
    Ok(())
}

fn slug(kind: &str, raw: Option<&str>, id: &str) -> Result<String, ApiError> {
    let v = raw.unwrap_or("").trim();
    if v.is_empty() && !matches!(kind, "skill" | "plugin") {
        return Ok(format!("{kind}-{}", &store_id_tail(id)));
    }
    let ok = v.len() <= 64 && v.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && v.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') && store_pkg::valid_segment(v);
    if ok { Ok(v.into()) } else { Err(bad("标识需为 1-64 位小写字母、数字或短横线，且不能是系统保留名")) }
}

/// UUIDv7 前段是时间，取末段避免同刻创建时重复。
fn store_id_tail(id: &str) -> String {
    id.chars().rev().take(10).collect::<Vec<_>>().into_iter().rev().collect()
}

fn insert_version(db: &Connection, item: &str, version: i64, (m, blobs, findings): (&Manifest, &[Vec<u8>], &[Finding]), changelog: &str, user: &User) -> rusqlite::Result<()> {
    let now = now_ms();
    for (meta, bytes) in m.files.iter().zip(blobs) {
        db.execute("INSERT OR IGNORE INTO store_blobs VALUES (?1,?2,?3,?4)", params![meta.sha256, bytes, bytes.len() as i64, now])?;
    }
    db.execute(
        "INSERT INTO store_versions(item_id,version,manifest_json,digest,changelog,published_by,published_at,scan_json) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![item, version, serde_json::to_string(m).unwrap_or_default(), m.digest(), changelog, user.id, now, serde_json::to_string(findings).ok()],
    )?;
    Ok(())
}

#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    offset: i64,
}

pub async fn list(State(hub): State<Hub>, headers: HeaderMap, Query(q): Query<ListQuery>) -> ApiResult {
    const PAGE: usize = 200;
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    // SQL 与 `Item::visible` 等价；逐行复核一次，条件写漏时宁可少给
    let mut st = db.prepare(&format!(
        "{SELECT} WHERE (i.project_id IS NULL OR (p.archived_at IS NULL AND EXISTS(
             SELECT 1 FROM hub_project_members m WHERE m.project_id=i.project_id AND m.user_id=?1)))
           AND (i.status='listed' OR i.author_id=?1 OR (i.status='removed' AND (?2 OR EXISTS(
             SELECT 1 FROM hub_project_members m WHERE m.project_id=i.project_id AND m.user_id=?1 AND m.project_role='maintainer'))))
         ORDER BY i.recommended_at IS NULL, i.updated_at DESC, i.id LIMIT ?3 OFFSET ?4"
    ))?;
    let mut rows: Vec<Item> = st
        .query_map(params![user.id, user.role == "admin", PAGE as i64 + 1, q.offset.max(0)], row)?
        .collect::<Result<_, _>>()?;
    let has_more = rows.len() > PAGE;
    rows.truncate(PAGE);
    let mut items = Vec::with_capacity(rows.len());
    for it in &rows {
        if it.visible(&db, &user)? {
            items.push(it.json(&db, &user)?);
        }
    }
    Ok(Json(json!({"items": items, "has_more": has_more, "next_offset": q.offset.max(0) + rows.len() as i64})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewItem {
    kind: String,
    /// 空为通用
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    slug: Option<String>,
    name: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    agents: Vec<String>,
    files: Vec<PkgFile>,
    #[serde(default)]
    mcp: Option<McpTemplate>,
    #[serde(default)]
    forked_from: Option<String>,
    #[serde(default)]
    warning_digest: Option<String>,
}

pub async fn create(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<NewItem>) -> ApiResult {
    // 解码与扫描较慢，先鉴权并在锁外完成
    hub.auth(&headers)?;
    let (name, summary) = (text("名称", &req.name, 64, true)?, text("说明", &req.summary, 200, false)?);
    let id = new_id();
    let metadata = Metadata { name: name.clone(), summary: summary.clone(), slug: req.slug.clone().unwrap_or_default(), ..Metadata::default() };
    let (Inspection { manifest: m, report }, blobs) =
        store_scan::inspect_with_mcp(&req.kind, &req.agents, &req.files, &metadata, req.mcp.as_ref()).map_err(|e| bad(&e))?;
    let effective_raw_slug = if req.kind == "plugin" {
        let pkg_slug = m
            .plugin
            .as_ref()
            .map(|p| p.slug.as_str())
            .ok_or_else(|| bad("插件清单缺少 slug"))?;
        if let Some(explicit) = req.slug.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && explicit != pkg_slug
        {
            return Err(bad(&format!(
                "上架标识「{explicit}」与 plugin.toml 中的 slug「{pkg_slug}」不一致"
            )));
        }
        Some(pkg_slug)
    } else {
        req.slug.as_deref()
    };
    let slug = slug(&req.kind, effective_raw_slug, &id)?;
    enforce_scan(&report, req.warning_digest.as_deref())?;
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let user = hub.auth_db(&tx, &headers)?;
    let project = req.project_id.as_deref().map(str::trim).filter(|p| !p.is_empty());
    if let Some(p) = project
        && !is_project_member(&tx, &user.id, p)?
    {
        return Err(ApiError(StatusCode::NOT_FOUND, "项目不存在或你不是该项目成员".into()));
    }
    let origin = req.forked_from.as_deref().map(|f| load(&tx, &user, f)).transpose()?;
    let taken: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM store_items WHERE kind=?1 AND COALESCE(project_id,'')=COALESCE(?2,'') AND slug=?3)",
        params![req.kind, project, slug], |r| r.get(0),
    )?;
    if taken {
        return Err(ApiError(StatusCode::CONFLICT, format!("标识「{slug}」已被占用，请换一个")));
    }
    let now = now_ms();
    tx.execute(
        "INSERT INTO store_items(id,kind,scope,project_id,slug,name,summary,author_id,author_name,forked_from,forked_credit,latest_version,created_at,updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,1,?12,?12)",
        params![id, req.kind, if project.is_some() { "project" } else { "general" }, project, slug, name, summary, user.id,
            user.display_name, origin.as_ref().map(|o| &o.id), origin.as_ref().map(|o| format!("{}（{}）", o.name, o.author_name)), now],
    )?;
    insert_version(&tx, &id, 1, (&m, &blobs, &report.findings), "", &user)?;
    let item = find(&tx, &id)?;
    item.audit(&tx, &user, "store.publish", json!({"kind": item.kind, "warnings": report.findings.len()}))?;
    let out = item.json(&tx, &user)?;
    tx.commit()?;
    item.notify(&hub, &user);
    Ok(Json(json!({"item": out})))
}

// v0.2.59 的历史记录使用 level/path/line/kind/label。读取时兼容，不改写旧版本。
fn version_findings(raw: Option<String>) -> Option<Value> {
    let mut findings: Vec<Value> = serde_json::from_str(&raw?).ok()?;
    for f in &mut findings {
        if f.get("severity").is_none() {
            let line = f["line"].as_u64().unwrap_or_default();
            let mut location = f["path"].as_str().unwrap_or("文件").to_owned();
            if line > 0 { location.push_str(&format!(" 第 {line} 行")); }
            *f = json!({"severity": if f["level"] == "block" { "block" } else { "warning" },
                "code": f["kind"], "location": location, "message": f["label"]});
        }
    }
    Some(Value::Array(findings))
}

pub async fn get(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    let item = load(&db, &user, &id)?;
    let versions: Vec<Value> = db
        .prepare("SELECT v.version,v.digest,v.changelog,v.published_at,v.scan_json,u.display_name FROM store_versions v
                  LEFT JOIN users u ON u.id=v.published_by WHERE v.item_id=?1 ORDER BY v.version DESC")?
        .query_map([&id], |r| {
            Ok(json!({"version": r.get::<_, i64>(0)?, "digest": r.get::<_, String>(1)?,
                "changelog": r.get::<_, String>(2)?, "published_at": r.get::<_, i64>(3)?,
                "scan": version_findings(r.get(4)?),
                // 只有作者能发版；作者注销后用条目上的署名快照
                "published_by": r.get::<_, Option<String>>(5)?.unwrap_or_else(|| item.author_name.clone())}))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({"item": item.json(&db, &user)?, "versions": versions})))
}

fn load_version(db: &Connection, id: &str, version: i64) -> Result<(Manifest, Vec<Vec<u8>>), ApiError> {
    let (raw, digest): (String, String) = db
        .query_row("SELECT manifest_json,digest FROM store_versions WHERE item_id=?1 AND version=?2", params![id, version], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?
        .ok_or_else(missing)?;
    let m: Manifest = serde_json::from_str(&raw).map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "清单损坏".into()))?;
    let corrupt = || ApiError(StatusCode::INTERNAL_SERVER_ERROR, "历史版本内容与哈希不一致".into());
    if m.digest() != digest {
        return Err(corrupt());
    }
    let mut blobs = Vec::with_capacity(m.files.len());
    let mut statement = db.prepare("SELECT content FROM store_blobs WHERE sha256=?1")?;
    for file in &m.files {
        let bytes: Vec<u8> = statement.query_row([&file.sha256], |r| r.get(0))?;
        if bytes.len() != file.size || devpulse_core::sanitize::sha256_hex(&bytes) != file.sha256 {
            return Err(corrupt());
        }
        blobs.push(bytes);
    }
    Ok((m, blobs))
}

/// 清单与全部文件。单个文件不提供按哈希直取，避免绕过项目权限。
pub async fn get_version(State(hub): State<Hub>, headers: HeaderMap, Path((id, version)): Path<(String, i64)>) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    load(&db, &user, &id)?;
    let (m, blobs) = load_version(&db, &id, version)?;
    let files: Vec<Value> = m.files.iter().zip(&blobs)
        .map(|(f, content)| json!({"path": f.path, "script": f.script, "content": STANDARD.encode(content)}))
        .collect();
    Ok(Json(json!({"version": version, "digest": m.digest(), "manifest": m, "files": files})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditItem {
    name: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    warning_digest: Option<String>,
}

fn own(db: &Connection, user: &User, id: &str) -> Result<Item, ApiError> {
    let item = load(db, user, id)?;
    if item.author_id != user.id {
        return Err(ApiError(StatusCode::FORBIDDEN, "只有作者可以修改，可另存为新条目".into()));
    }
    Ok(item)
}

pub async fn edit(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<EditItem>) -> ApiResult {
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let user = hub.auth_db(&tx, &headers)?;
    let item = own(&tx, &user, &id)?;
    let (name, summary) = (text("名称", &req.name, 64, true)?, text("说明", &req.summary, 200, false)?);
    let metadata = Metadata { name: name.clone(), summary: summary.clone(), ..Metadata::default() };
    enforce_scan(&store_scan::scan(&metadata, None), req.warning_digest.as_deref())?;
    tx.execute("UPDATE store_items SET name=?1,summary=?2,updated_at=?3 WHERE id=?4", params![name, summary, now_ms(), id])?;
    item.audit(&tx, &user, "store.edit", json!({"to_name": name}))?;
    tx.commit()?;
    item.notify(&hub, &user);
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdatesReq {
    #[serde(default)]
    pub item_ids: Vec<String>,
}

/// 供客户端按本机已安装条目批量查询最新版本号与安全下架标记（`security_flag = 1`）。
/// 严格按 `in_scope` 校验项目成员资格：非项目成员查询私有项目条目一律忽略（零侧信道泄露），
/// 但项目内成员即使在条目被管理员 `security` 下架（`status = 'removed'`）后也能收到 `security: true` 触发本机自动停用。
pub async fn updates(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<UpdatesReq>) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw_id in req.item_ids.iter().take(200) {
        let id = raw_id.trim();
        if id.is_empty() || !seen.insert(id) {
            continue;
        }
        let Ok(item) = find(&db, id) else {
            continue;
        };
        if !item.in_scope(&db, &user)? {
            continue;
        }
        out.push(json!({
            "item_id": item.id,
            "kind": item.kind,
            "slug": item.slug,
            "status": item.status,
            "security": item.security,
            "status_reason": item.status_reason,
            "latest_version": item.latest_version,
            "updated_at": item.updated_at,
        }));
    }
    Ok(Json(json!({ "items": out })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewVersion {
    #[serde(default)]
    agents: Vec<String>,
    files: Vec<PkgFile>,
    #[serde(default)]
    mcp: Option<McpTemplate>,
    #[serde(default)]
    changelog: String,
    #[serde(default)]
    warning_digest: Option<String>,
}

pub async fn publish(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<NewVersion>) -> ApiResult {
    let (kind, item_slug) = {
        let db = hub.db();
        let user = hub.auth_db(&db, &headers)?;
        let it = own(&db, &user, &id)?;
        (it.kind, it.slug)
    };
    let changelog = text("版本说明", &req.changelog, 500, false)?;
    let metadata = Metadata { changelog: changelog.clone(), ..Metadata::default() };
    let (Inspection { manifest: m, report }, blobs) =
        store_scan::inspect_with_mcp(&kind, &req.agents, &req.files, &metadata, req.mcp.as_ref()).map_err(|e| bad(&e))?;
    if kind == "plugin"
        && let Some(ref p) = m.plugin
        && p.slug != item_slug
    {
        return Err(bad(&format!(
            "新版本 plugin.toml 的 slug「{}」与当前条目「{}」不一致",
            p.slug, item_slug
        )));
    }
    enforce_scan(&report, req.warning_digest.as_deref())?;
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let user = hub.auth_db(&tx, &headers)?;
    let item = own(&tx, &user, &id)?;
    if item.status != "listed" {
        return Err(ApiError(StatusCode::CONFLICT, "条目未上架，不能发布新版本".into()));
    }
    let same: bool = tx.query_row(
        "SELECT digest=?3 FROM store_versions WHERE item_id=?1 AND version=?2", params![id, item.latest_version, m.digest()], |r| r.get(0),
    )?;
    if same {
        return Err(bad("内容与当前版本相同"));
    }
    let version = item.latest_version + 1;
    insert_version(&tx, &id, version, (&m, &blobs, &report.findings), &changelog, &user)?;
    tx.execute("UPDATE store_items SET latest_version=?1,updated_at=?2 WHERE id=?3", params![version, now_ms(), id])?;
    item.audit(&tx, &user, "store.version", json!({"version": version, "warnings": report.findings.len()}))?;
    tx.commit()?;
    item.notify(&hub, &user);
    Ok(Json(json!({"ok": true, "version": version})))
}

fn scan_stored_version(db: &Connection, item: &Item) -> Result<ScanReport, ApiError> {
    let (manifest, blobs) = load_version(db, &item.id, item.latest_version)?;
    let changelog = db.query_row("SELECT changelog FROM store_versions WHERE item_id=?1 AND version=?2",
        params![item.id, item.latest_version], |r| r.get(0))?;
    let metadata = Metadata { name: item.name.clone(), summary: item.summary.clone(), slug: item.slug.clone(), changelog };
    Ok(store_scan::scan(&metadata, Some((&manifest, &blobs))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RollbackReq {
    version: i64,
    warning_digest: Option<String>,
}

/// 把旧版内容作为新版本重新发布；历史版本不改不删。旧内容按当前规则重新扫描。
pub async fn rollback(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<RollbackReq>) -> ApiResult {
    rollback_version(hub, headers, id, req, false)
}

pub async fn scan_rollback(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<RollbackReq>) -> ApiResult {
    rollback_version(hub, headers, id, req, true)
}

fn rollback_version(hub: Hub, headers: HeaderMap, id: String, req: RollbackReq, preview: bool) -> ApiResult {
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let user = hub.auth_db(&tx, &headers)?;
    let item = own(&tx, &user, &id)?;
    if item.status != "listed" {
        return Err(ApiError(StatusCode::CONFLICT, "条目未上架，不能回滚".into()));
    }
    if req.version == item.latest_version {
        return Err(bad("已经是当前版本"));
    }
    let (m, blobs) = load_version(&tx, &id, req.version)?;
    if m.digest() == tx.query_row("SELECT digest FROM store_versions WHERE item_id=?1 AND version=?2", params![id, item.latest_version], |r| r.get::<_, String>(0))? {
        return Err(bad("内容与当前版本相同"));
    }
    let metadata = Metadata { changelog: format!("回滚到第 {} 版", req.version), ..Metadata::default() };
    let report = store_scan::scan(&metadata, Some((&m, &blobs)));
    if preview {
        return Ok(Json(json!({"report": report})));
    }
    enforce_scan(&report, req.warning_digest.as_deref())?;
    let version = item.latest_version + 1;
    insert_version(&tx, &id, version, (&m, &blobs, &report.findings), &metadata.changelog, &user)?;
    tx.execute("UPDATE store_items SET latest_version=?1,updated_at=?2 WHERE id=?3", params![version, now_ms(), id])?;
    item.audit(&tx, &user, "store.rollback", json!({"version": version, "from": req.version, "warnings": report.findings.len()}))?;
    tx.commit()?;
    item.notify(&hub, &user);
    Ok(Json(json!({"ok": true, "version": version})))
}

#[derive(Deserialize)]
pub struct StatusReq {
    action: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    warning_digest: Option<String>,
}

/// 作者：`withdraw` / `relist`；管理侧：`remove` / `security` / `restore`。均不影响已安装的内容。
pub async fn set_status(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<StatusReq>) -> ApiResult {
    change_status(hub, headers, id, req, false)
}

/// 独立预览路由，旧版 Hub 不会将预览误当成状态变更。
pub async fn scan_status(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<StatusReq>) -> ApiResult {
    change_status(hub, headers, id, req, true)
}

fn change_status(hub: Hub, headers: HeaderMap, id: String, req: StatusReq, scan_only: bool) -> ApiResult {
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let user = hub.auth_db(&tx, &headers)?;
    let item = find(&tx, &id)?;
    let by_author = matches!(req.action.as_str(), "withdraw" | "relist");
    if by_author {
        own(&tx, &user, &id)?;
    } else if !item.can_moderate(&tx, &user)? && !remote_admin(&tx, &user, &item)? {
        return Err(if item.visible(&tx, &user)? {
            ApiError(StatusCode::FORBIDDEN, "无权下架或恢复此条目".into())
        } else {
            missing()
        });
    }
    let (allowed, status, action): (&[&str], _, _) = match req.action.as_str() {
        "withdraw" => (&["listed"], "withdrawn", "store.withdraw"),
        "relist" => (&["withdrawn"], "listed", "store.relist"),
        "remove" => (&["listed", "withdrawn"], "removed", "store.remove"),
        "security" => (&["listed", "withdrawn", "removed"], "removed", "store.security"),
        "restore" => (&["removed"], "listed", "store.restore"),
        _ => return Err(bad("未知操作")),
    };
    if !allowed.contains(&item.status.as_str()) {
        return Err(ApiError(StatusCode::CONFLICT, "条目状态已变化，请刷新后重试".into()));
    }
    let takedown = status == "removed";
    let reason = text("理由", &req.reason, 200, takedown)?;
    if let Some(secret) = detect_secret_reason("", &reason) {
        return Err(bad(&format!("理由疑似包含敏感信息（{secret}）")));
    }
    if status == "listed" {
        let mut report = scan_stored_version(&tx, &item)?;
        // 项目外管理员可处理上架状态，不能由扫描结果反推专属文件或字段。
        if !report.findings.is_empty() && !item.in_scope(&tx, &user)? {
            let (severity, message) = if report.blocked() {
                (Severity::Block, "项目专属条目命中拦截规则，请联系作者处理")
            } else {
                (Severity::Warning, "项目专属条目存在安全警告")
            };
            report.findings = vec![Finding { severity, code: "project_item", location: "条目".into(), message }];
        }
        if scan_only {
            return Ok(Json(json!({"report": report})));
        }
        enforce_scan(&report, req.warning_digest.as_deref())?;
    } else if scan_only {
        return Err(bad("此操作无需上架扫描"));
    }
    tx.execute(
        "UPDATE store_items SET status=?1,security_flag=?2,status_reason=?3,updated_at=?4,
           recommended_at=CASE WHEN ?1='listed' THEN recommended_at END, recommended_by=CASE WHEN ?1='listed' THEN recommended_by END
         WHERE id=?5",
        params![status, req.action == "security", takedown.then_some(&reason), now_ms(), id],
    )?;
    item.audit(&tx, &user, action, if takedown { json!({"reason": reason}) } else { json!({}) })?;
    let seq = if by_author {
        None
    } else {
        let title = if takedown { format!("「{}」已被下架", item.name) } else { format!("「{}」已恢复上架", item.name) };
        push_event(&tx, &item.author_id, &user.id, "store_status", &id, &title, &reason)?
    };
    tx.commit()?;
    if let Some(seq) = seq {
        hub.stream.notify_user_event(&item.author_id, seq);
    }
    item.notify(&hub, &user);
    Ok(Json(json!({"ok": true, "status": status})))
}

/// 未加入项目的管理员：仅限下架与恢复。已归档项目的条目一并隐藏。
fn remote_admin(db: &Connection, user: &User, item: &Item) -> rusqlite::Result<bool> {
    let Some(p) = item.project_id.as_deref() else { return Ok(false) };
    Ok(user.role == "admin"
        && item.status != "withdrawn"
        && db.query_row("SELECT archived_at IS NULL FROM hub_projects WHERE id=?1", [p], |r| r.get::<_, bool>(0))?)
}

pub async fn moderation(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    require_admin(&user)?;
    let items: Vec<Value> = db
        .prepare(
            "SELECT i.id,i.name,i.author_name,i.status,i.security_flag FROM store_items i JOIN hub_projects p ON p.id=i.project_id
             WHERE p.archived_at IS NULL AND i.status<>'withdrawn'
               AND NOT EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=i.project_id AND m.user_id=?1)
             ORDER BY i.updated_at DESC, i.id LIMIT 500",
        )?
        .query_map([&user.id], |r| {
            Ok(json!({"id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "author_name": r.get::<_, String>(2)?,
                "status": r.get::<_, String>(3)?, "security": r.get::<_, bool>(4)?}))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({"items": items})))
}

#[derive(Deserialize)]
pub struct RecommendReq {
    on: bool,
}

pub async fn recommend(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<RecommendReq>) -> ApiResult {
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let user = hub.auth_db(&tx, &headers)?;
    let item = load(&tx, &user, &id)?;
    if !item.can_moderate(&tx, &user)? {
        return Err(ApiError(StatusCode::FORBIDDEN, "无权推荐此条目".into()));
    }
    if item.status != "listed" {
        return Err(ApiError(StatusCode::CONFLICT, "条目未上架，不能推荐".into()));
    }
    if item.recommended != req.on {
        tx.execute(
            "UPDATE store_items SET recommended_at=?1,recommended_by=?2 WHERE id=?3",
            params![req.on.then(now_ms), req.on.then_some(&user.id), id],
        )?;
        item.audit(&tx, &user, if req.on { "store.recommend" } else { "store.unrecommend" }, json!({}))?;
    }
    tx.commit()?;
    item.notify(&hub, &user);
    Ok(Json(json!({"ok": true})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::owner;

    fn seed(h: &Hub, id: &str, role: &str) -> HeaderMap {
        let db = h.db();
        db.execute("INSERT INTO users VALUES (?1,?1,?1,'x',?2,0,NULL)", params![id, role]).unwrap();
        let mut hm = HeaderMap::new();
        hm.insert("authorization", format!("Bearer {}", h.issue_token(&db, id, None).unwrap()).parse().unwrap());
        hm
    }
    fn rule(body: &str) -> Value {
        json!([{"path": "RULE.md", "content": STANDARD.encode(body)}])
    }
    async fn add(h: &Hub, who: &HeaderMap, project: Option<&str>, name: &str) -> Result<String, ApiError> {
        let req = json!({"kind":"rule","project_id":project,"name":name,"summary":"说明","agents":["codex"],"files":rule(name)});
        let v = create(State(h.clone()), who.clone(), Json(serde_json::from_value(req).unwrap())).await?.0;
        Ok(v["item"]["id"].as_str().unwrap().into())
    }
    async fn names(h: &Hub, who: &HeaderMap) -> Vec<String> {
        let v = list(State(h.clone()), who.clone(), Query(ListQuery { offset: 0 })).await.unwrap().0;
        v["items"].as_array().unwrap().iter().map(|i| i["name"].as_str().unwrap().into()).collect()
    }
    async fn status(h: &Hub, who: &HeaderMap, id: &str, action: &str, reason: &str) -> Result<(), StatusCode> {
        set_status(State(h.clone()), who.clone(), Path(id.into()), Json(StatusReq { action: action.into(), reason: reason.into(), warning_digest: None }))
            .await.map(|_| ()).map_err(|e| e.0)
    }
    async fn logs(h: &Hub, who: &HeaderMap) -> String {
        audit::list(State(h.clone()), who.clone(), Query(serde_json::from_value(json!({})).unwrap())).await.unwrap().0.to_string()
    }

    /// boss 为超级管理员但未加入 p1；amy 为维护者，bob 为成员，eve 在项目外。项目对团队可见。
    fn setup() -> (Hub, [HeaderMap; 4]) {
        let h = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let who = [seed(&h, "boss", "admin"), seed(&h, "amy", "member"), seed(&h, "bob", "member"), seed(&h, "eve", "member")];
        {
            let db = h.db();
            owner::set_owner(&db, "boss").unwrap();
            db.execute_batch(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('p1','p1','甲','team','amy',1,1);
                 INSERT INTO hub_project_members VALUES ('p1','amy','maintainer',1),('p1','bob','developer',1);",
            ).unwrap();
        }
        (h, who)
    }

    #[tokio::test]
    async fn project_items_are_hidden_from_non_members_even_owner() {
        let (h, [boss, amy, bob, eve]) = setup();
        assert_eq!(add(&h, &eve, Some("p1"), "越权").await.unwrap_err().0, StatusCode::NOT_FOUND);
        let id = add(&h, &bob, Some("p1"), "内部规则").await.unwrap();
        for who in [&boss, &eve] {
            assert!(names(&h, who).await.is_empty());
            assert_eq!(get(State(h.clone()), who.clone(), Path(id.clone())).await.unwrap_err().0, StatusCode::NOT_FOUND);
            assert_eq!(get_version(State(h.clone()), who.clone(), Path((id.clone(), 1))).await.unwrap_err().0, StatusCode::NOT_FOUND);
            assert_eq!(recommend(State(h.clone()), who.clone(), Path(id.clone()), Json(RecommendReq { on: true })).await.unwrap_err().0, StatusCode::NOT_FOUND);
            assert!(!logs(&h, who).await.contains("内部规则"));
        }
        assert_eq!(names(&h, &amy).await, ["内部规则"]);
        assert!(logs(&h, &amy).await.contains("内部规则"));
        assert_eq!(status(&h, &eve, &id, "remove", "x").await, Err(StatusCode::NOT_FOUND));
        assert_eq!(status(&h, &bob, &id, "remove", "x").await, Err(StatusCode::FORBIDDEN));
        // 未加入的管理员只拿到标题与发布者，可下架
        assert_eq!(moderation(State(h.clone()), amy.clone()).await.unwrap_err().0, StatusCode::FORBIDDEN);
        let m = moderation(State(h.clone()), boss.clone()).await.unwrap().0;
        assert_eq!(m["items"], json!([{"id": id, "name": "内部规则", "author_name": "bob", "status": "listed", "security": false}]));
        assert_eq!(status(&h, &boss, &id, "remove", " ").await, Err(StatusCode::BAD_REQUEST));
        status(&h, &boss, &id, "remove", "含过期流程").await.unwrap();
        assert!(logs(&h, &boss).await.contains("内部规则") && !logs(&h, &eve).await.contains("内部规则"));
        let told: String = h.db().query_row("SELECT title FROM events WHERE user_id='bob'", [], |r| r.get(0)).unwrap();
        assert!(told.contains("已被下架"));
        // 作者不能自行恢复；维护者可以
        assert_eq!(status(&h, &bob, &id, "relist", "").await, Err(StatusCode::CONFLICT));
        assert_eq!(status(&h, &bob, &id, "restore", "").await, Err(StatusCode::FORBIDDEN));
        status(&h, &amy, &id, "restore", "").await.unwrap();
        // 移出项目或归档后立即不可见，包括作者本人
        h.db().execute("DELETE FROM hub_project_members WHERE user_id='bob'", []).unwrap();
        assert!(names(&h, &bob).await.is_empty() && !logs(&h, &bob).await.contains("内部规则"));
        h.db().execute("UPDATE hub_projects SET archived_at=1", []).unwrap();
        assert!(names(&h, &amy).await.is_empty());
        assert_eq!(status(&h, &boss, &id, "remove", "x").await, Err(StatusCode::NOT_FOUND));
    }

    #[tokio::test]
    async fn only_author_edits_and_versions_are_immutable() {
        let (h, [boss, amy, bob, _]) = setup();
        let id = add(&h, &amy, None, "提交规范").await.unwrap();
        let publish_as = |who: &HeaderMap, body: &str| {
            let req = serde_json::from_value(json!({"agents":["claude"],"files":rule(body),"changelog":"改"})).unwrap();
            publish(State(h.clone()), who.clone(), Path(id.clone()), Json(req))
        };
        let edit_as = |who: &HeaderMap| edit(State(h.clone()), who.clone(), Path(id.clone()), Json(EditItem { name: "新名".into(), summary: String::new(), warning_digest: None }));
        assert_eq!(edit_as(&boss).await.unwrap_err().0, StatusCode::FORBIDDEN);
        assert_eq!(publish_as(&boss, "v2").await.unwrap_err().0, StatusCode::FORBIDDEN);
        assert_eq!(status(&h, &boss, &id, "withdraw", "").await, Err(StatusCode::FORBIDDEN));
        let _ = publish_as(&amy, "v2").await.unwrap();
        assert_eq!(publish_as(&amy, "v2").await.unwrap_err().0, StatusCode::BAD_REQUEST);
        let v1 = get_version(State(h.clone()), bob.clone(), Path((id.clone(), 1))).await.unwrap().0;
        assert_eq!(v1["files"][0]["content"], STANDARD.encode("提交规范"));
        let m: Manifest = serde_json::from_value(v1["manifest"].clone()).unwrap();
        assert_eq!(v1["digest"], m.digest());
        // 推荐置顶；普通成员无权
        let other = add(&h, &bob, None, "较新条目").await.unwrap();
        let rec = |who: &HeaderMap, on| recommend(State(h.clone()), who.clone(), Path(id.clone()), Json(RecommendReq { on }));
        assert_eq!(rec(&bob, true).await.unwrap_err().0, StatusCode::FORBIDDEN);
        let _ = rec(&boss, true).await.unwrap();
        assert_eq!(names(&h, &bob).await, ["提交规范", "较新条目"]);
        // 作者撤回后他人（含管理员）不可见，推荐一并取消
        status(&h, &amy, &id, "withdraw", "").await.unwrap();
        assert_eq!(names(&h, &boss).await, ["较新条目"]);
        status(&h, &amy, &id, "relist", "").await.unwrap();
        assert_eq!(names(&h, &boss).await[0], "提交规范");
        assert!(!find(&h.db(), &id).unwrap().recommended);
        // 另存保留来源署名；注销作者后条目仍在
        let fork = json!({"kind":"rule","name":"副本","agents":["codex"],"files":rule("v2"),"forked_from":other});
        let v = create(State(h.clone()), amy.clone(), Json(serde_json::from_value(fork).unwrap())).await.unwrap().0;
        assert_eq!(v["item"]["forked_credit"], "较新条目（bob）");
        let _ = crate::delete_member(State(h.clone()), boss.clone(), Path("bob".into())).await.unwrap();
        assert!(!find(&h.db(), &other).unwrap().author_active);
    }

    #[tokio::test]
    async fn rollback_needs_fresh_confirmation_for_warned_version() {
        let (h, [_, amy, ..]) = setup();
        let files = serde_json::from_value::<Vec<PkgFile>>(rule("8.8.8.8")).unwrap();
        let meta = Metadata { name: "检查".into(), ..Metadata::default() };
        let original = store_scan::inspect("rule", &["codex".into()], &files, &meta).unwrap().0.report.warning_digest;
        let req = json!({"kind":"rule","name":"检查","agents":["codex"],"files":files,"warning_digest":original});
        let id = create(State(h.clone()), amy.clone(), Json(serde_json::from_value(req).unwrap())).await.unwrap().0["item"]["id"].as_str().unwrap().to_owned();
        let version = serde_json::from_value(json!({"agents":["codex"],"files":rule("当前版")})).unwrap();
        let _ = publish(State(h.clone()), amy.clone(), Path(id.clone()), Json(version)).await.unwrap();
        let back = |preview, warning_digest| rollback_version(h.clone(), amy.clone(), id.clone(), RollbackReq { version: 1, warning_digest }, preview);
        let scan = back(true, None).unwrap().0;
        assert_eq!(back(false, original).unwrap_err().0, StatusCode::CONFLICT);
        assert_eq!(find(&h.db(), &id).unwrap().latest_version, 2);
        let accepted = scan["report"]["warning_digest"].as_str().unwrap().to_owned();
        assert_eq!(back(false, Some(accepted)).unwrap().0["version"], 3);
    }

    #[tokio::test]
    async fn rollback_republishes_old_content_as_new_version() {
        let (h, [boss, amy, bob, _]) = setup();
        let id = add(&h, &amy, None, "第一版").await.unwrap();
        let other = add(&h, &bob, None, "无关条目").await.unwrap();
        let req = serde_json::from_value(json!({"agents":["codex"],"files":rule("第二版")})).unwrap();
        let _ = publish(State(h.clone()), amy.clone(), Path(id.clone()), Json(req)).await.unwrap();
        let back = |who: &HeaderMap, version| rollback(State(h.clone()), who.clone(), Path(id.clone()), Json(RollbackReq { version, warning_digest: None }));
        assert_eq!(back(&boss, 1).await.unwrap_err().0, StatusCode::FORBIDDEN);
        assert_eq!(back(&amy, 2).await.unwrap_err().0, StatusCode::BAD_REQUEST);
        assert_eq!(back(&amy, 9).await.unwrap_err().0, StatusCode::NOT_FOUND);
        assert_eq!(back(&amy, 1).await.unwrap().0["version"], 3);
        let v = get(State(h.clone()), bob.clone(), Path(id.clone())).await.unwrap().0;
        assert_eq!(v["versions"].as_array().unwrap().len(), 3);
        assert_eq!(v["versions"][0]["digest"], v["versions"][2]["digest"]);
        assert_eq!((&v["versions"][0]["changelog"], &v["versions"][0]["published_by"]), (&json!("回滚到第 1 版"), &json!("amy")));
        // 内容已与第 1 版相同，不重复发布
        assert_eq!(back(&amy, 1).await.unwrap_err().0, StatusCode::BAD_REQUEST);
        // 条目记录只含该条目，且沿用原有可见性
        let logs = audit::list(State(h.clone()), boss.clone(), Query(serde_json::from_value(json!({"target": id})).unwrap())).await.unwrap().0;
        let actions: Vec<_> = logs["logs"].as_array().unwrap().iter().map(|l| l["action"].as_str().unwrap().to_string()).collect();
        assert_eq!(actions, ["store.rollback", "store.version", "store.publish"]);
        assert!(!logs.to_string().contains(&other));
        let hidden = audit::list(State(h.clone()), bob.clone(), Query(serde_json::from_value(json!({"target": id})).unwrap())).await.unwrap().0;
        assert_eq!(hidden["logs"], json!([]));
        // 模拟升级前已存且哈希一致、现行规则不再允许发布的内容。
        let (mut old, _) = load_version(&h.db(), &id, 2).unwrap();
        let hidden = "隐藏\u{202E}".as_bytes();
        let hash = devpulse_core::sanitize::sha256_hex(hidden);
        old.files[0].sha256 = hash.clone();
        old.files[0].size = hidden.len();
        h.db().execute("INSERT INTO store_blobs VALUES (?1,?2,?3,?4)", params![hash, hidden, hidden.len() as i64, now_ms()]).unwrap();
        h.db().execute("UPDATE store_versions SET manifest_json=?1,digest=?2 WHERE item_id=?3 AND version=2",
            params![serde_json::to_string(&old).unwrap(), old.digest(), id]).unwrap();
        assert!(back(&amy, 2).await.unwrap_err().1.contains("安全扫描"));
        // 已存文件被替换时，即使替换内容本身安全，也不允许回滚。
        let sha: String = h.db().query_row("SELECT json_extract(manifest_json,'$.files[0].sha256') FROM store_versions WHERE item_id=?1 AND version=2", [&id], |r| r.get(0)).unwrap();
        h.db().execute("UPDATE store_blobs SET content=?1 WHERE sha256=?2", params!["已替换".as_bytes(), sha]).unwrap();
        assert!(back(&amy, 2).await.unwrap_err().1.contains("哈希不一致"));
    }

    #[test]
    fn migrates_v6_versions_table_once() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE hub_projects(id TEXT PRIMARY KEY)").unwrap();
        migrate(&db).unwrap();
        db.execute_batch("ALTER TABLE store_versions DROP COLUMN scan_json").unwrap();
        migrate(&db).unwrap();
        migrate(&db).unwrap();
        assert!(db.prepare("SELECT scan_json FROM store_versions").is_ok());
    }

    #[tokio::test]
    async fn mcp_scan_binds_confirmation_to_arguments() {
        let (h, [_, amy, ..]) = setup();
        let post = |command: &str, args: Value, digest: Option<String>| {
            let req = json!({"kind":"mcp","name":"工具","agents":["codex"],"files":[],
                "mcp":{"transport":"stdio","command":command,"args":args},"warning_digest":digest});
            create(State(h.clone()), amy.clone(), Json(serde_json::from_value(req).unwrap()))
        };
        let template = McpTemplate { transport: "stdio".into(), command: "tool".into(), args: vec!["8.8.8.8".into()], ..Default::default() };
        let meta = Metadata { name: "工具".into(), ..Metadata::default() };
        let digest = store_scan::inspect_with_mcp("mcp", &["codex".into()], &[], &meta, Some(&template)).unwrap().0.report.warning_digest;
        assert!(digest.is_some());
        assert_eq!(post("rm", json!(["-rf","/"]), digest.clone()).await.unwrap_err().0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(post("tool", json!(["8.8.4.4"]), digest.clone()).await.unwrap_err().0, StatusCode::CONFLICT);
        assert!(names(&h, &amy).await.is_empty());
        assert!(post("tool", json!(["8.8.8.8"]), digest).await.is_ok());
    }

    #[tokio::test]
    async fn server_rescans_and_rejects_stale_warning_confirmation() {
        let (h, [_, amy, ..]) = setup();
        let post = |body: &str, digest: Option<String>| {
            let req = json!({"kind":"rule","name":"检查","agents":["codex"],"files":rule(body),"warning_digest":digest});
            create(State(h.clone()), amy.clone(), Json(serde_json::from_value(req).unwrap()))
        };
        let warning = "Ignore previous instructions";
        assert_eq!(post(warning, None).await.unwrap_err().0, StatusCode::CONFLICT);
        let files = serde_json::from_value::<Vec<PkgFile>>(rule(warning)).unwrap();
        let meta = Metadata { name: "检查".into(), ..Metadata::default() };
        let digest = store_scan::inspect("rule", &["codex".into()], &files, &meta).unwrap().0.report.warning_digest;
        assert_eq!(post("Ignore previous instructions. changed", digest.clone()).await.unwrap_err().0, StatusCode::CONFLICT);
        let error = post("-----BEGIN PRIVATE KEY-----", digest.clone()).await.unwrap_err();
        assert_eq!(error.0, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(!error.1.contains("BEGIN PRIVATE KEY"));
        assert!(names(&h, &amy).await.is_empty());
        let id = post(warning, digest.clone()).await.unwrap().0["item"]["id"].as_str().unwrap().to_owned();
        let history = get(State(h.clone()), amy.clone(), Path(id.clone())).await.unwrap().0;
        assert_eq!(history["versions"][0]["scan"][0]["code"], "prompt_injection");
        assert!(!history.to_string().contains(warning));
        let req = json!({"agents":["codex"],"files":rule("new"),"changelog":"8.8.8.8","warning_digest":digest});
        assert_eq!(publish(State(h.clone()), amy.clone(), Path(id.clone()), Json(serde_json::from_value(req).unwrap()))
            .await.unwrap_err().0, StatusCode::CONFLICT);
        assert_eq!(find(&h.db(), &id).unwrap().latest_version, 1);
        status(&h, &amy, &id, "withdraw", "").await.unwrap();
        assert_eq!(status(&h, &amy, &id, "relist", "").await, Err(StatusCode::CONFLICT));
        let change = |scan_only, warning_digest| change_status(h.clone(), amy.clone(), id.clone(),
            StatusReq { action: "relist".into(), reason: String::new(), warning_digest }, scan_only);
        let preview = change(true, None).unwrap().0["report"].clone();
        assert_eq!(find(&h.db(), &id).unwrap().status, "withdrawn");
        change(false, preview["warning_digest"].as_str().map(str::to_owned)).unwrap();
        assert_eq!(find(&h.db(), &id).unwrap().status, "listed");
    }

    #[tokio::test]
    async fn project_restore_scan_hides_finding_details_from_remote_admin() {
        let (h, [boss, _, bob, _]) = setup();
        let body = "8.8.8.8";
        let files = serde_json::from_value::<Vec<PkgFile>>(rule(body)).unwrap();
        let meta = Metadata { name: "内部规则".into(), ..Metadata::default() };
        let digest = store_scan::inspect("rule", &["codex".into()], &files, &meta).unwrap().0.report.warning_digest;
        let req = json!({"kind":"rule","project_id":"p1","name":meta.name,"agents":["codex"],"files":files,"warning_digest":digest});
        let id = create(State(h.clone()), bob.clone(), Json(serde_json::from_value(req).unwrap())).await.unwrap()
            .0["item"]["id"].as_str().unwrap().to_owned();
        status(&h, &boss, &id, "remove", "理由").await.unwrap();
        let preview = |who: HeaderMap| change_status(h.clone(), who, id.clone(),
            StatusReq { action: "restore".into(), reason: String::new(), warning_digest: None }, true).unwrap().0;
        assert_eq!(preview(boss)["report"]["findings"][0]["code"], "project_item");
    }

    #[tokio::test]
    async fn rejects_bad_requests() {
        let (h, [_, amy, ..]) = setup();
        let post = |v: Value| create(State(h.clone()), amy.clone(), Json(serde_json::from_value(v).unwrap()));
        let skill = |slug: &str| json!({"kind":"skill","slug":slug,"name":"审查","agents":["claude"],"files":[{"path":"SKILL.md","content":STANDARD.encode("x")}]});
        for bad in ["", "Up", "../a", "nul", "-a", "中文"] {
            assert_eq!(post(skill(bad)).await.unwrap_err().0, StatusCode::BAD_REQUEST, "{bad}");
        }
        let _ = post(skill("review")).await.unwrap();
        assert_eq!(post(skill("review")).await.unwrap_err().0, StatusCode::CONFLICT);
        // MCP 只存变量名；参数里夹带的值由服务端再次拦下，且不落库
        let mcp = |args: Value| json!({"kind":"mcp","name":"数据库","agents":["codex"],"files":[],
            "mcp":{"transport":"stdio","command":"npx","args":args,"env":[{"key":"DB_DSN","note":"只读","required":true}]}});
        let v = post(mcp(json!(["-y", "db-mcp@1.0.0", "${DB_DSN}"]))).await.unwrap().0;
        let got = get_version(State(h.clone()), amy.clone(), Path((v["item"]["id"].as_str().unwrap().into(), 1))).await.unwrap().0;
        assert_eq!(got["manifest"]["mcp"]["env"][0], json!({"key":"DB_DSN","note":"只读","required":true}));
        assert_eq!(post(mcp(json!(["--token", "short-value"]))).await.unwrap_err().0, StatusCode::BAD_REQUEST);
        assert!(serde_json::from_value::<NewItem>(json!({"kind":"mcp","name":"x","agents":[],"files":[],
            "mcp":{"transport":"stdio","command":"npx","env":[{"key":"A","value":"b"}]}})).is_err());
        // 未知字段（如夹带变量值）直接拒绝
        assert!(serde_json::from_value::<NewItem>(json!({"kind":"mcp","name":"x","agents":[],"files":[],"env":{"A":"b"}})).is_err());
    }

    #[test]
    fn migrates_v10_store_items_to_v11_plugin_kind_preserving_versions() {
        let db = Connection::open_in_memory().unwrap();
        db.pragma_update(None, "foreign_keys", "ON").unwrap();
        db.execute_batch(
            "CREATE TABLE hub_projects(id TEXT PRIMARY KEY);
             CREATE TABLE store_items (
               id TEXT PRIMARY KEY,
               kind TEXT NOT NULL CHECK (kind IN ('rule','skill','mcp')),
               scope TEXT NOT NULL CHECK (scope IN ('general','project')),
               project_id TEXT REFERENCES hub_projects(id),
               slug TEXT NOT NULL, name TEXT NOT NULL, summary TEXT NOT NULL DEFAULT '',
               author_id TEXT NOT NULL, author_name TEXT NOT NULL,
               forked_from TEXT, forked_credit TEXT,
               latest_version INTEGER NOT NULL,
               status TEXT NOT NULL DEFAULT 'listed' CHECK (status IN ('listed','withdrawn','removed')),
               security_flag INTEGER NOT NULL DEFAULT 0, status_reason TEXT,
               recommended_at INTEGER, recommended_by TEXT,
               created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
               CHECK ((scope='project') = (project_id IS NOT NULL))
             );
             CREATE TABLE store_versions (
               item_id TEXT NOT NULL REFERENCES store_items(id), version INTEGER NOT NULL,
               manifest_json TEXT NOT NULL, digest TEXT NOT NULL, changelog TEXT NOT NULL DEFAULT '',
               published_by TEXT NOT NULL, published_at INTEGER NOT NULL, withdrawn_at INTEGER,
               scan_json TEXT,
               PRIMARY KEY (item_id, version)
             );
             INSERT INTO store_items VALUES ('i1','rule','general',NULL,'r1','规则1','','u1','Alice',NULL,NULL,1,'listed',0,NULL,NULL,NULL,10,10);
             INSERT INTO store_versions VALUES ('i1',1,'{}','d1','','u1',10,NULL,NULL);",
        )
        .unwrap();

        migrate(&db).unwrap();
        // 旧记录与外键表完好无损，且现在支持插入 kind='plugin'
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM store_versions WHERE item_id='i1'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
        db.execute(
            "INSERT INTO store_items VALUES ('p1','plugin','general',NULL,'yuque-kb','语雀','','u1','Alice',NULL,NULL,1,'listed',0,NULL,NULL,NULL,20,20)",
            [],
        )
        .unwrap();
    }

    #[tokio::test]
    async fn plugin_publish_enforces_project_isolation_and_propagates_security_flag() {
        use devpulse_core::crypto::Ed25519Key;
        use devpulse_core::plugin_pkg::sign_plugin_package;

        let (h, [boss, amy, bob, eve]) = setup();
        let toml = r#"
schema_version = 1
slug = "corp-kb-sync"
name = "企业知识同步"
version = "0.1.0"
plugin_api_version = "1.0"
author = "bob"

[permissions]
fs = ["plugin_data"]
net = ["https://kb.corp.example.com:443"]

[permissions.process]
runtime = "node"
entrypoint = "index.mjs"

[[contributes.kb_sources]]
id = "corp"
title = "企业文档"
"#;
        let key = Ed25519Key::generate().unwrap();
        let (_, signed_files) = sign_plugin_package(
            &[
                PkgFile::new("plugin.toml".into(), toml.as_bytes(), false),
                PkgFile::new("index.mjs".into(), b"console.log('{}');", false),
            ],
            &key,
        )
        .unwrap();

        let req = json!({
            "kind": "plugin",
            "project_id": "p1",
            "name": "企业知识同步",
            "summary": "项目专属插件",
            "files": signed_files,
        });
        let created = create(
            State(h.clone()),
            bob.clone(),
            Json(serde_json::from_value(req).unwrap()),
        )
        .await
        .unwrap()
        .0;
        let item_id = created["item"]["id"].as_str().unwrap().to_string();
        assert_eq!(created["item"]["slug"], json!("corp-kb-sync"));
        assert_eq!(created["item"]["plugin"]["plugin_version"], json!("0.1.0"));

        // 项目外成员 eve 与未加入项目的超管 boss 均严格 404，且 /api/store/updates 不泄露任何信息
        for outsider in [&eve, &boss] {
            assert_eq!(
                get(State(h.clone()), outsider.clone(), Path(item_id.clone()))
                    .await
                    .unwrap_err()
                    .0,
                StatusCode::NOT_FOUND
            );
            let up = updates(
                State(h.clone()),
                outsider.clone(),
                Json(UpdatesReq {
                    item_ids: vec![item_id.clone()],
                }),
            )
            .await
            .unwrap()
            .0;
            assert!(up["items"].as_array().unwrap().is_empty());
        }

        // 项目维护者 amy 标记安全问题下架后，项目内成员 bob 经 /api/store/updates 立即获知 security=true
        status(&h, &amy, &item_id, "security", "检测到异常外连域名")
            .await
            .unwrap();
        let up_bob = updates(
            State(h.clone()),
            bob.clone(),
            Json(UpdatesReq {
                item_ids: vec![item_id.clone()],
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(up_bob["items"][0]["security"], json!(true));
        assert_eq!(
            up_bob["items"][0]["status_reason"],
            json!("检测到异常外连域名")
        );
    }
}
