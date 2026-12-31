//! Hub 项目级飞书源头绑定、幂等同步（定向胶囊 / 待认领池）、非开发提单写回与双向状态回写（M3）。
//!
//! 铁律：飞书文档（多维表负责人字段、文档评论 `@`）是业务指派与认领的唯一真相源；
//! Hub 仅把飞书源头事项幂等同步为 `#H-xx` 定向胶囊（`status='open'`）或项目待认领池（`status='pool', to_user IS NULL`），
//! 并支持非开发成员在飞书群 `@机器人 #项目 提单` 先写飞书多维表源记录再生成胶囊/池项，以及可选的认领/完成回写飞书。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use devpulse_core::capsule_category;
use devpulse_core::feishu::{FeishuBinding, FeishuDocKind, FeishuDocType, FeishuItemSource, build_item_source_url, parse_feishu_url};
use devpulse_core::ids::{new_id, now_ms};
use devpulse_feishu::api::{
    CommentWritebackMode, FeishuApiError, FeishuBotApi, normalize_drive_comment_file_type,
};
use devpulse_feishu::intake_fields::{
    GroupFieldDetection, IntakeFieldConfig, VersionFieldPlan, build_bitable_field_value,
    detect_group_field_and_semantic, plan_version_field_write, resolve_status_group_transition,
};
use devpulse_feishu::parser::{
    BitableSchemaHint, HubFeishuSourceItem, collect_comment_open_ids, collect_docx_open_ids,
    extract_comment_reply_text, find_duplicate_devpulse_reply_indices, harvest_bitable_users,
    infer_subtable_kind, inspect_comment_writeback_idempotency, is_devpulse_comment_reply,
    order_comment_reply_indices, parse_docx_blocks, parse_hub_bitable_records_with_assignee_col,
    parse_hub_comments,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{ApiError, ApiResult, Hub, bad, projects, push_event};

pub const HUB_FEISHU_SYNC_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS hub_feishu_bindings (
  id                TEXT PRIMARY KEY,
  project_id        TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  doc_url           TEXT NOT NULL,
  doc_type          TEXT NOT NULL CHECK (doc_type IN ('bitable','docx','sheet','wiki')),
  doc_token         TEXT NOT NULL,
  table_id          TEXT NOT NULL DEFAULT '',
  view_id           TEXT,
  kind              TEXT NOT NULL DEFAULT 'buglist' CHECK (kind IN ('buglist','requirement','doc')),
  title             TEXT NOT NULL,
  intake_form_url    TEXT,
  writeback_enabled  INTEGER NOT NULL DEFAULT 1,
  poll_enabled       INTEGER NOT NULL DEFAULT 1,
  last_synced_at     INTEGER,
  last_error         TEXT,
  created_by         TEXT NOT NULL,
  created_at         INTEGER NOT NULL,
  updated_at         INTEGER NOT NULL,
  intake_config_json TEXT,
  UNIQUE(project_id, doc_token, table_id)
);
CREATE INDEX IF NOT EXISTS idx_hub_feishu_bindings_project ON hub_feishu_bindings(project_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_hub_feishu_bindings_token ON hub_feishu_bindings(doc_token);
"#;

const POLL_INTERVAL_SECS: u64 = 120;

/// M3 数据库迁移：
/// 1. 创建项目级 `hub_feishu_bindings`；
/// 2. 无损将旧版 `capsules.to_user TEXT NOT NULL` 重建为可空，并补齐 `source_kind / source_ref / source_url / source_meta_json / claimed_at`。
pub fn ensure_m3_migrations(conn: &mut Connection) -> rusqlite::Result<()> {
    conn.execute_batch(HUB_FEISHU_SYNC_SCHEMA)?;

    let has_intake_config: bool = {
        let mut st = conn.prepare("PRAGMA table_info(hub_feishu_bindings)")?;
        let cols: Vec<String> = st.query_map([], |r| r.get(1))?.filter_map(Result::ok).collect();
        cols.iter().any(|c| c == "intake_config_json")
    };
    if !has_intake_config {
        conn.execute("ALTER TABLE hub_feishu_bindings ADD COLUMN intake_config_json TEXT", [])?;
    }

    let (to_user_not_null, existing_cols) = {
        let mut st = conn.prepare("PRAGMA table_info(capsules)")?;
        let mut not_null = false;
        let mut cols = HashSet::new();
        let rows = st.query_map([], |r| {
            Ok((r.get::<_, String>(1)?, r.get::<_, i64>(3)?))
        })?;
        for row in rows.flatten() {
            if row.0 == "to_user" && row.1 != 0 {
                not_null = true;
            }
            cols.insert(row.0);
        }
        (not_null, cols)
    };

    if to_user_not_null {
        conn.pragma_update(None, "foreign_keys", "OFF")?;
        let rebuild = (|| -> rusqlite::Result<()> {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            tx.execute_batch(
                "CREATE TABLE capsules_m3_new (
                   id               TEXT PRIMARY KEY,
                   no               INTEGER NOT NULL UNIQUE,
                   from_user        TEXT NOT NULL,
                   to_user          TEXT,
                   title            TEXT NOT NULL,
                   body             TEXT NOT NULL,
                   project_id       TEXT REFERENCES hub_projects(id),
                   project_remote   TEXT,
                   task_title       TEXT,
                   context_json     TEXT,
                   status           TEXT NOT NULL DEFAULT 'open',
                   source_kind      TEXT NOT NULL DEFAULT 'manual',
                   source_ref       TEXT,
                   source_url       TEXT,
                   source_meta_json TEXT,
                   claimed_at       INTEGER,
                   created_at       INTEGER NOT NULL,
                   updated_at       INTEGER NOT NULL
                 );",
            )?;
            let col_or_null = |name: &str, default_expr: &str| -> String {
                if existing_cols.contains(name) {
                    name.to_string()
                } else {
                    default_expr.to_string()
                }
            };
            let copy_sql = format!(
                "INSERT INTO capsules_m3_new (
                   id, no, from_user, to_user, title, body, project_id, project_remote, task_title,
                   context_json, status, source_kind, source_ref, source_url, source_meta_json,
                   claimed_at, created_at, updated_at
                 )
                 SELECT
                   id, no, from_user, to_user, title, body, {}, {}, {},
                   {}, status, {}, {}, {}, {},
                   {}, created_at, updated_at
                 FROM capsules",
                col_or_null("project_id", "NULL"),
                col_or_null("project_remote", "NULL"),
                col_or_null("task_title", "NULL"),
                col_or_null("context_json", "NULL"),
                col_or_null("source_kind", "'manual'"),
                col_or_null("source_ref", "NULL"),
                col_or_null("source_url", "NULL"),
                col_or_null("source_meta_json", "NULL"),
                col_or_null("claimed_at", "NULL"),
            );
            tx.execute(&copy_sql, [])?;
            tx.execute_batch(
                "DROP TABLE capsules;
                 ALTER TABLE capsules_m3_new RENAME TO capsules;",
            )?;
            tx.commit()?;
            Ok(())
        })();
        let _ = conn.pragma_update(None, "foreign_keys", "ON");
        rebuild?;
    } else {
        for (col, ddl) in [
            ("source_kind", "ALTER TABLE capsules ADD COLUMN source_kind TEXT NOT NULL DEFAULT 'manual'"),
            ("source_ref", "ALTER TABLE capsules ADD COLUMN source_ref TEXT"),
            ("source_url", "ALTER TABLE capsules ADD COLUMN source_url TEXT"),
            ("source_meta_json", "ALTER TABLE capsules ADD COLUMN source_meta_json TEXT"),
            ("claimed_at", "ALTER TABLE capsules ADD COLUMN claimed_at INTEGER"),
        ] {
            if !existing_cols.contains(col) {
                conn.execute(ddl, [])?;
            }
        }
    }

    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_capsules_project ON capsules(project_id, updated_at DESC);
         CREATE UNIQUE INDEX IF NOT EXISTS idx_capsules_source_ref ON capsules(project_id, source_ref) WHERE source_ref IS NOT NULL;
         CREATE INDEX IF NOT EXISTS idx_capsules_pool ON capsules(project_id, status, updated_at DESC);
         -- 以下索引服务于列表页：缺少时每行都要全表扫描评论与派活，数据量放大 10 倍耗时放大数十倍
         CREATE INDEX IF NOT EXISTS idx_capsules_status ON capsules(status, updated_at DESC);
         CREATE INDEX IF NOT EXISTS idx_capsules_updated ON capsules(updated_at DESC);
         CREATE INDEX IF NOT EXISTS idx_capsules_to ON capsules(to_user, updated_at DESC);
         CREATE INDEX IF NOT EXISTS idx_capsules_from ON capsules(from_user, updated_at DESC);
         CREATE INDEX IF NOT EXISTS idx_capsule_events_capsule ON capsule_events(capsule_id, kind, user_id);",
    )?;
    Ok(())
}

#[derive(Clone, Debug)]
pub struct BindingRecord {
    pub id: String,
    pub project_id: String,
    pub doc_url: String,
    pub doc_type: String,
    pub doc_token: String,
    pub table_id: String,
    pub view_id: Option<String>,
    pub kind: String,
    pub title: String,
    pub intake_form_url: Option<String>,
    pub writeback_enabled: bool,
    pub poll_enabled: bool,
    pub last_synced_at: Option<i64>,
    pub last_error: Option<String>,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub intake_config: IntakeFieldConfig,
}

fn parse_intake_config_json(raw: Option<&str>) -> IntakeFieldConfig {
    raw.and_then(|s| serde_json::from_str::<IntakeFieldConfig>(s).ok())
        .unwrap_or_default()
}

fn encode_intake_config(cfg: &IntakeFieldConfig) -> Option<String> {
    if cfg.is_default() {
        None
    } else {
        serde_json::to_string(cfg).ok()
    }
}

impl BindingRecord {
    fn from_row(r: &rusqlite::Row) -> rusqlite::Result<Self> {
        let intake_config_raw: Option<String> = r.get(17)?;
        Ok(Self {
            id: r.get(0)?,
            project_id: r.get(1)?,
            doc_url: r.get(2)?,
            doc_type: r.get(3)?,
            doc_token: r.get(4)?,
            table_id: r.get(5)?,
            view_id: r.get(6)?,
            kind: r.get(7)?,
            title: r.get(8)?,
            intake_form_url: r.get(9)?,
            writeback_enabled: r.get::<_, i64>(10)? != 0,
            poll_enabled: r.get::<_, i64>(11)? != 0,
            last_synced_at: r.get(12)?,
            last_error: r.get(13)?,
            created_by: r.get(14)?,
            created_at: r.get(15)?,
            updated_at: r.get(16)?,
            intake_config: parse_intake_config_json(intake_config_raw.as_deref()),
        })
    }

    fn json(&self) -> Value {
        json!({
            "id": self.id,
            "project_id": self.project_id,
            "doc_url": self.doc_url,
            "doc_type": self.doc_type,
            "doc_token": self.doc_token,
            "table_id": if self.table_id.is_empty() { Value::Null } else { json!(self.table_id) },
            "view_id": self.view_id,
            "kind": self.kind,
            "title": self.title,
            "intake_form_url": self.intake_form_url,
            "writeback_enabled": self.writeback_enabled,
            "poll_enabled": self.poll_enabled,
            "last_synced_at": self.last_synced_at,
            "last_error": self.last_error,
            "created_by": self.created_by,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
            "intake_config": self.intake_config,
        })
    }
}

const BINDING_SELECT: &str = "
SELECT id, project_id, doc_url, doc_type, doc_token, table_id, view_id, kind, title,
       intake_form_url, writeback_enabled, poll_enabled, last_synced_at, last_error,
       created_by, created_at, updated_at, intake_config_json
FROM hub_feishu_bindings
";

pub(crate) fn load_binding(db: &Connection, id: &str) -> rusqlite::Result<Option<BindingRecord>> {
    db.query_row(
        &format!("{BINDING_SELECT} WHERE id=?1"),
        [id],
        BindingRecord::from_row,
    )
    .optional()
}

/// 解析项目目标飞书多维表绑定（优先显式 `binding_id`，否则优先 `kind='requirement'` 的多维表/知识库）。
pub(crate) fn resolve_bitable_binding_for_project(
    db: &Connection,
    project_id: &str,
    binding_id: Option<&str>,
) -> rusqlite::Result<Option<BindingRecord>> {
    if let Some(bid) = binding_id.map(str::trim).filter(|s| !s.is_empty()) {
        return db
            .query_row(
                &format!("{BINDING_SELECT} WHERE id=?1 AND project_id=?2 AND doc_type IN ('bitable','wiki')"),
                params![bid, project_id],
                BindingRecord::from_row,
            )
            .optional();
    }
    db.query_row(
        &format!(
            "{BINDING_SELECT} WHERE project_id=?1 AND doc_type IN ('bitable','wiki')
             ORDER BY (kind='requirement') DESC, created_at ASC LIMIT 1"
        ),
        [project_id],
        BindingRecord::from_row,
    )
    .optional()
}

// ---------------------------------------------------------------- REST 接口

pub async fn list_bindings(State(hub): State<Hub>, headers: HeaderMap, Path(project_id): Path<String>) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    if user.role != "admin" && !projects::can_access_project(&db, &user.id, &project_id)? {
        return Err(ApiError(StatusCode::FORBIDDEN, "无权查看该项目飞书源配置".into()));
    }
    let mut st = db.prepare(&format!("{BINDING_SELECT} WHERE project_id=?1 ORDER BY created_at DESC"))?;
    let bindings: Vec<Value> = st
        .query_map([&project_id], |r| BindingRecord::from_row(r).map(|b| b.json()))?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({ "bindings": bindings })))
}

#[derive(Deserialize)]
pub struct CreateBindingReq {
    pub doc_url: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub intake_form_url: Option<String>,
    #[serde(default = "default_true")]
    pub writeback_enabled: bool,
    #[serde(default = "default_true")]
    pub poll_enabled: bool,
    #[serde(default)]
    pub intake_config: Option<IntakeFieldConfig>,
}

fn default_true() -> bool {
    true
}

fn validate_optional_url(raw: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if !(s.starts_with("https://") || s.starts_with("http://")) || s.len() > 1024 {
        return Err(bad("收集表链接需为合法的 http/https 地址"));
    }
    Ok(Some(s.to_string()))
}

pub async fn create_binding(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(req): Json<CreateBindingReq>,
) -> ApiResult {
    let api = hub.feishu_api();
    create_binding_with_api(&hub, api.as_ref(), &headers, &project_id, req).await
}

pub(crate) async fn create_binding_with_api(
    hub: &Hub,
    api: Option<&FeishuBotApi>,
    headers: &HeaderMap,
    project_id: &str,
    req: CreateBindingReq,
) -> ApiResult {
    let parsed = parse_feishu_url(&req.doc_url).map_err(|e| bad(&e))?;
    let kind = req
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(FeishuDocKind::parse)
        .unwrap_or_else(|| match parsed.doc_type {
            FeishuDocType::Bitable | FeishuDocType::Sheet => FeishuDocKind::Buglist,
            FeishuDocType::Docx | FeishuDocType::Wiki => FeishuDocKind::Doc,
        });
    let intake_form_url = validate_optional_url(req.intake_form_url.as_deref())?;
    let mut intake_config = req.intake_config.unwrap_or_default();
    intake_config.normalize_and_validate().map_err(|e| bad(&e))?;
    let default_title = match parsed.doc_type {
        FeishuDocType::Bitable => format!("飞书多维表 {}", &parsed.doc_token[..parsed.doc_token.len().min(8)]),
        FeishuDocType::Docx => format!("飞书云文档 {}", &parsed.doc_token[..parsed.doc_token.len().min(8)]),
        FeishuDocType::Sheet => format!("飞书表格 {}", &parsed.doc_token[..parsed.doc_token.len().min(8)]),
        FeishuDocType::Wiki => format!("飞书知识库 {}", &parsed.doc_token[..parsed.doc_token.len().min(8)]),
    };
    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&default_title)
        .to_string();
    let table_id = parsed.table_id.unwrap_or_default();

    // 先校验权限与查重，避免未授权请求触发外部飞书探测
    {
        let db = hub.db();
        let actor = hub.auth_db(&db, headers)?;
        if !projects::can_manage_project(&db, &actor, project_id)? {
            return Err(ApiError(StatusCode::FORBIDDEN, "仅团队管理员或项目维护者可绑定项目飞书源".into()));
        }
        let dup: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM hub_feishu_bindings WHERE project_id=?1 AND doc_token=?2 AND table_id=?3)",
            params![project_id, parsed.doc_token, table_id],
            |r| r.get(0),
        )?;
        if dup {
            return Err(ApiError(StatusCode::CONFLICT, "该项目已绑定相同的飞书文档/子表".into()));
        }
    }

    // 绑定多维表/知识库时自动探测分组字段及选项语义（版本类/状态类/不确定）；探测失败不阻断绑定
    if matches!(parsed.doc_type, FeishuDocType::Bitable | FeishuDocType::Wiki)
        && let Some(api) = api
        && let Ok((_, _, _, detection)) = inspect_doc_fields_and_detection(
            api,
            parsed.doc_type.as_str(),
            &parsed.doc_token,
            &table_id,
            &title,
            intake_config.field_mapping.version.as_deref(),
        )
        .await
    {
        intake_config.apply_detection(detection);
    }
    let intake_config_json = encode_intake_config(&intake_config);

    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let actor = hub.auth_db(&tx, headers)?;
    if !projects::can_manage_project(&tx, &actor, project_id)? {
        return Err(ApiError(StatusCode::FORBIDDEN, "仅团队管理员或项目维护者可绑定项目飞书源".into()));
    }
    let dup: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM hub_feishu_bindings WHERE project_id=?1 AND doc_token=?2 AND table_id=?3)",
        params![project_id, parsed.doc_token, table_id],
        |r| r.get(0),
    )?;
    if dup {
        return Err(ApiError(StatusCode::CONFLICT, "该项目已绑定相同的飞书文档/子表".into()));
    }
    let id = new_id();
    let now = now_ms();
    tx.execute(
        "INSERT INTO hub_feishu_bindings
         (id, project_id, doc_url, doc_type, doc_token, table_id, view_id, kind, title,
          intake_form_url, writeback_enabled, poll_enabled, created_by, created_at, updated_at, intake_config_json)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?14,?15)",
        params![
            id,
            project_id,
            parsed.normalized_url,
            parsed.doc_type.as_str(),
            parsed.doc_token,
            table_id,
            parsed.view_id,
            kind.as_str(),
            title,
            intake_form_url,
            if req.writeback_enabled { 1 } else { 0 },
            if req.poll_enabled { 1 } else { 0 },
            actor.id,
            now,
            intake_config_json
        ],
    )?;
    let saved = load_binding(&tx, &id)?.ok_or_else(|| bad("读取新建绑定失败"))?;
    tx.commit()?;
    hub.stream.notify_projects(vec![project_id.to_string()], "projects.updated", &actor.id);
    Ok(Json(json!({ "binding": saved.json() })))
}

#[derive(Deserialize, Default)]
pub struct UpdateBindingReq {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub intake_form_url: Option<String>,
    #[serde(default)]
    pub clear_intake_form_url: bool,
    #[serde(default)]
    pub writeback_enabled: Option<bool>,
    #[serde(default)]
    pub poll_enabled: Option<bool>,
    #[serde(default)]
    pub intake_config: Option<IntakeFieldConfig>,
}

pub async fn update_binding(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path((project_id, bid)): Path<(String, String)>,
    Json(req): Json<UpdateBindingReq>,
) -> ApiResult {
    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let actor = hub.auth_db(&tx, &headers)?;
    if !projects::can_manage_project(&tx, &actor, &project_id)? {
        return Err(ApiError(StatusCode::FORBIDDEN, "仅团队管理员或项目维护者可修改飞书源配置".into()));
    }
    let Some(cur) = load_binding(&tx, &bid)? else {
        return Err(ApiError(StatusCode::NOT_FOUND, "飞书源绑定不存在".into()));
    };
    if cur.project_id != project_id {
        return Err(ApiError(StatusCode::NOT_FOUND, "飞书源绑定不属于该项目".into()));
    }
    let title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(cur.title);
    let kind = req
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(FeishuDocKind::parse)
        .map(|k| k.as_str().to_string())
        .unwrap_or(cur.kind);
    let intake_form_url = if req.clear_intake_form_url {
        None
    } else if req.intake_form_url.is_some() {
        validate_optional_url(req.intake_form_url.as_deref())?
    } else {
        cur.intake_form_url
    };
    let writeback = req.writeback_enabled.unwrap_or(cur.writeback_enabled);
    let poll = req.poll_enabled.unwrap_or(cur.poll_enabled);
    let intake_config = match req.intake_config {
        Some(mut cfg) => {
            cfg.normalize_and_validate().map_err(|e| bad(&e))?;
            if cfg.detected_group.is_none() {
                cfg.detected_group = cur.intake_config.detected_group;
            }
            cfg
        }
        None => cur.intake_config,
    };
    let intake_config_json = encode_intake_config(&intake_config);
    let now = now_ms();
    tx.execute(
        "UPDATE hub_feishu_bindings
         SET title=?1, kind=?2, intake_form_url=?3, writeback_enabled=?4, poll_enabled=?5, intake_config_json=?6, updated_at=?7
         WHERE id=?8",
        params![
            title,
            kind,
            intake_form_url,
            if writeback { 1 } else { 0 },
            if poll { 1 } else { 0 },
            intake_config_json,
            now,
            bid
        ],
    )?;
    let saved = load_binding(&tx, &bid)?.ok_or_else(|| bad("读取绑定失败"))?;
    tx.commit()?;
    hub.stream.notify_projects(vec![project_id], "projects.updated", &actor.id);
    Ok(Json(json!({ "binding": saved.json() })))
}

pub async fn delete_binding(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path((project_id, bid)): Path<(String, String)>,
) -> ApiResult {
    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let actor = hub.auth_db(&tx, &headers)?;
    if !projects::can_manage_project(&tx, &actor, &project_id)? {
        return Err(ApiError(StatusCode::FORBIDDEN, "仅团队管理员或项目维护者可解绑飞书源".into()));
    }
    let n = tx.execute(
        "DELETE FROM hub_feishu_bindings WHERE id=?1 AND project_id=?2",
        params![bid, project_id],
    )?;
    if n == 0 {
        return Err(ApiError(StatusCode::NOT_FOUND, "飞书源绑定不存在".into()));
    }
    tx.commit()?;
    hub.stream.notify_projects(vec![project_id], "projects.updated", &actor.id);
    Ok(Json(json!({ "ok": true, "deleted_id": bid })))
}

pub async fn sync_binding_now(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path((project_id, bid)): Path<(String, String)>,
) -> ApiResult {
    let binding = {
        let db = hub.db();
        let user = hub.auth_db(&db, &headers)?;
        if user.role != "admin" && !projects::can_access_project(&db, &user.id, &project_id)? {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权同步该项目飞书源".into()));
        }
        let b = load_binding(&db, &bid)?
            .filter(|b| b.project_id == project_id)
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "飞书源绑定不存在".into()))?;
        b
    };
    let api = hub
        .feishu_api()
        .ok_or_else(|| ApiError(StatusCode::SERVICE_UNAVAILABLE, "团队中心尚未配置飞书应用凭据".into()))?;
    let summary = sync_binding_with_api(&hub, &binding, &api).await?;
    Ok(Json(json!({ "ok": true, "summary": summary })))
}

#[derive(Deserialize, Default)]
pub struct ListBindingFieldsQuery {
    #[serde(default)]
    pub field: Option<String>,
}

/// 读取已绑定飞书多维表的列结构、单选/多选选项与自动识别的分组语义，便于管理员在桌面端明示查看与修改。
pub async fn list_binding_fields(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path((project_id, bid)): Path<(String, String)>,
    Query(query): Query<ListBindingFieldsQuery>,
) -> ApiResult {
    let binding = {
        let db = hub.db();
        let user = hub.auth_db(&db, &headers)?;
        if user.role != "admin" && !projects::can_access_project(&db, &user.id, &project_id)? {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权查看该项目飞书源字段".into()));
        }
        load_binding(&db, &bid)?
            .filter(|b| b.project_id == project_id)
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "飞书源绑定不存在".into()))?
    };
    if !matches!(binding.doc_type.as_str(), "bitable" | "wiki") {
        return Err(bad("仅多维表（或指向多维表的知识库节点）支持读取字段定义"));
    }
    let api = hub
        .feishu_api()
        .ok_or_else(|| ApiError(StatusCode::SERVICE_UNAVAILABLE, "团队中心尚未配置飞书应用凭据".into()))?;
    let target_col = query
        .field
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(binding.intake_config.field_mapping.version.as_deref());
    let payload = inspect_binding_fields_with_api_for_col(&binding, &api, target_col).await?;
    Ok(Json(payload))
}

async fn inspect_doc_fields_and_detection(
    api: &FeishuBotApi,
    doc_type: &str,
    doc_token: &str,
    table_id_hint: &str,
    title_hint: &str,
    configured_group_col: Option<&str>,
) -> Result<(String, String, BitableSchemaHint, GroupFieldDetection), ApiError> {
    let app_token = if doc_type == "wiki" {
        let (obj_type, obj_token) = api
            .resolve_wiki_node(doc_token)
            .await
            .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("解析飞书 Wiki 节点失败：{e}")))?;
        if obj_type != "bitable" {
            return Err(bad("该知识库节点不是多维表格，无法读取字段"));
        }
        obj_token
    } else {
        doc_token.to_string()
    };
    let (table_id, table_name) = if !table_id_hint.is_empty() {
        (table_id_hint.to_string(), title_hint.to_string())
    } else {
        let tables = api
            .list_bitable_tables(&app_token)
            .await
            .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("读取多维表子表失败：{e}")))?;
        tables
            .into_iter()
            .next()
            .ok_or_else(|| ApiError(StatusCode::BAD_GATEWAY, "该飞书多维表下没有子表".into()))?
    };
    let fields_def = api
        .list_bitable_fields(&app_token, &table_id)
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("读取多维表字段失败：{e}")))?;
    let hint = BitableSchemaHint::from_fields(&fields_def);
    let detection = detect_group_field_and_semantic(&hint, configured_group_col);
    Ok((table_id, table_name, hint, detection))
}

#[cfg(test)]
pub(crate) async fn inspect_binding_fields_with_api(
    binding: &BindingRecord,
    api: &FeishuBotApi,
) -> Result<Value, ApiError> {
    inspect_binding_fields_with_api_for_col(
        binding,
        api,
        binding.intake_config.field_mapping.version.as_deref(),
    )
    .await
}

pub(crate) async fn inspect_binding_fields_with_api_for_col(
    binding: &BindingRecord,
    api: &FeishuBotApi,
    target_col: Option<&str>,
) -> Result<Value, ApiError> {
    let (table_id, table_name, hint, detection) = inspect_doc_fields_and_detection(
        api,
        &binding.doc_type,
        &binding.doc_token,
        &binding.table_id,
        &binding.title,
        target_col,
    )
    .await?;
    Ok(json!({
        "table_id": table_id,
        "table_name": table_name,
        "fields": hint.fields,
        "detected": {
            "version": detection.field_name.clone().or(hint.version_field.clone()),
            "priority": hint.priority_field,
            "assignee": hint.assignee_field.as_ref().map(|(c, _)| c),
        },
        "detection": detection,
    }))
}

// ---------------------------------------------------------------- 核心幂等同步状态机

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncSummary {
    pub fetched_items: usize,
    pub created_directed: usize,
    pub created_pool: usize,
    pub reassigned: usize,
    pub returned_to_pool: usize,
    pub handover_notified: usize,
    pub closed: usize,
    pub updated: usize,
    pub skipped_closed: usize,
    #[serde(default)]
    pub cleaned_duplicate_replies: usize,
    pub last_capsule_id: Option<String>,
    pub last_capsule_no: Option<i64>,
}

/// 从飞书 Open API 拉取指定绑定源并幂等写入项目胶囊 / 待认领池，同时沉淀 `@feishu/*.md` 至项目共享知识库。
pub async fn sync_binding_with_api(
    hub: &Hub,
    binding: &BindingRecord,
    api: &FeishuBotApi,
) -> Result<SyncSummary, ApiError> {
    let res = fetch_binding_source_items(hub, binding, api).await;
    match res {
        Ok((resolved_app_token, items, kb_markdown, cleaned_duplicate_replies)) => {
            let mut summary = apply_source_items(
                hub,
                &binding.project_id,
                &binding.id,
                &binding.title,
                &resolved_app_token,
                &items,
            )?;
            summary.cleaned_duplicate_replies = cleaned_duplicate_replies;
            if !kb_markdown.trim().is_empty() {
                let _ = crate::kb::upsert_feishu_kb_digest(
                    hub,
                    &binding.project_id,
                    &resolved_app_token,
                    &binding.title,
                    &binding.doc_url,
                    &binding.kind,
                    &kb_markdown,
                );
            }
            let now = now_ms();
            let _ = hub.db().execute(
                "UPDATE hub_feishu_bindings SET last_synced_at=?1, last_error=NULL, updated_at=?1 WHERE id=?2",
                params![now, binding.id],
            );
            Ok(summary)
        }
        Err(err) => {
            let now = now_ms();
            let _ = hub.db().execute(
                "UPDATE hub_feishu_bindings SET last_error=?1, updated_at=?2 WHERE id=?3",
                params![err.1, now, binding.id],
            );
            Err(err)
        }
    }
}

/// 加载团队已绑定飞书成员的权威名字映射（`open_id -> display_name` 优先，其次非占位 `feishu_name`），
/// 保证认领人、负责人、提报人与知识库摘要全链路同源，不被飞书昵称或「飞书个人用户」占位名反写漂移。
pub(crate) fn load_bound_member_display_names(db: &Connection) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Ok(mut st) = db.prepare(
        "SELECT b.open_id, u.display_name, b.feishu_name
         FROM feishu_member_bindings b
         LEFT JOIN users u ON u.id = b.user_id",
    ) && let Ok(rows) = st.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, String>(2)?,
        ))
    }) {
        for (oid, dname, fname) in rows.flatten() {
            let best = [dname.as_deref(), Some(fname.as_str())]
                .into_iter()
                .flatten()
                .map(str::trim)
                .find(|s| !devpulse_feishu::parser::is_placeholder_feishu_name(s));
            if let Some(name) = best {
                out.insert(oid, name.to_string());
            }
        }
    }
    out
}

async fn cleanup_duplicate_drive_comment_replies(
    api: &FeishuBotApi,
    file_token: &str,
    file_type: &str,
    comments: &mut [Value],
    user_names: &HashMap<String, String>,
) -> usize {
    let mut cleaned = 0usize;
    for comment in comments.iter_mut() {
        let comment_id = comment
            .get("comment_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if comment_id.is_empty() {
            continue;
        }
        let has_more = comment
            .pointer("/reply_list/has_more")
            .and_then(Value::as_bool)
            .or_else(|| comment.get("has_more").and_then(Value::as_bool))
            .unwrap_or(false);
        let (devpulse_count, missing_reply_id) = comment
            .pointer("/reply_list/replies")
            .and_then(Value::as_array)
            .map(|arr| {
                let mut dp_cnt = 0usize;
                let mut missing_id = false;
                for r in arr {
                    let txt = extract_comment_reply_text(r, user_names);
                    if is_devpulse_comment_reply(&txt) {
                        dp_cnt += 1;
                        if r.get("reply_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .is_none()
                        {
                            missing_id = true;
                        }
                    }
                }
                (dp_cnt, missing_id)
            })
            .unwrap_or((0, false));
        if !has_more && devpulse_count < 2 {
            continue;
        }
        if (has_more || missing_reply_id)
            && let Ok(full_replies) = api
                .list_drive_comment_replies(file_token, file_type, &comment_id)
                .await
            && !full_replies.is_empty()
        {
            comment["reply_list"] = json!({
                "replies": full_replies,
                "has_more": false,
            });
        }

        let Some(replies) = comment
            .pointer_mut("/reply_list/replies")
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        let order = order_comment_reply_indices(replies);
        let ordered_texts: Vec<String> = order
            .iter()
            .map(|&i| extract_comment_reply_text(&replies[i], user_names))
            .collect();
        let dup_positions = find_duplicate_devpulse_reply_indices(&ordered_texts);
        if dup_positions.is_empty() {
            continue;
        }

        let mut deleted_orig_indices: HashSet<usize> = HashSet::new();
        for pos in dup_positions {
            let orig_idx = order[pos];
            let Some(reply_id) = replies[orig_idx]
                .get("reply_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
            else {
                continue;
            };
            match api
                .delete_drive_comment_reply(file_token, file_type, &comment_id, &reply_id)
                .await
            {
                Ok(()) => {
                    cleaned += 1;
                    deleted_orig_indices.insert(orig_idx);
                }
                Err(e) => {
                    let msg = e.to_string();
                    if msg.contains("404") || msg.contains("not found") || msg.contains("not exist") {
                        deleted_orig_indices.insert(orig_idx);
                    } else {
                        eprintln!(
                            "[devpulse-hub] 清理飞书历史重复评论回复失败，保留同步主流程 (token={}, comment={}, reply={}): {}",
                            file_token, comment_id, reply_id, msg
                        );
                    }
                }
            }
        }
        if !deleted_orig_indices.is_empty() {
            let mut idx = 0usize;
            replies.retain(|_| {
                let keep = !deleted_orig_indices.contains(&idx);
                idx += 1;
                keep
            });
        }
    }
    cleaned
}

async fn fetch_binding_source_items(
    hub: &Hub,
    binding: &BindingRecord,
    api: &FeishuBotApi,
) -> Result<(String, Vec<HubFeishuSourceItem>, String, usize), ApiError> {
    let mut doc_type = FeishuDocType::parse(&binding.doc_type).unwrap_or(FeishuDocType::Docx);
    let mut token = binding.doc_token.clone();
    let mut resolved_drive_file_type: Option<String> = None;
    let mut cleaned_duplicate_replies = 0usize;

    if doc_type == FeishuDocType::Wiki {
        let (obj_type, obj_token) = api
            .resolve_wiki_node(&token)
            .await
            .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("解析飞书 Wiki 节点失败：{e}")))?;
        token = obj_token;
        resolved_drive_file_type =
            normalize_drive_comment_file_type(&obj_type, &token, Some(&binding.doc_url)).map(str::to_string);
        doc_type = match obj_type.as_str() {
            "bitable" => FeishuDocType::Bitable,
            "sheet" => FeishuDocType::Sheet,
            _ => FeishuDocType::Docx,
        };
    }

    // 预加载 Hub 成员权威名字映射（优先成员真实 display_name，其次非占位 feishu_name）
    let mut user_names: HashMap<String, String> = {
        let db = hub.db();
        load_bound_member_display_names(&db)
    };
    let bot_status_snap = hub.bot.status();
    let bot_open_id = bot_status_snap
        .bot_open_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let bot_name = bot_status_snap
        .bot_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let config_app_name: Option<String> = {
        let db = hub.db();
        db.query_row("SELECT app_display_name FROM feishu_config WHERE id=1", [], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    };
    let mut bot_ignore_names: Vec<&str> = vec!["DevPulse助手", "DevPulse 团队派活助手", "团队派活助手"];
    if let Some(ref bn) = bot_name {
        bot_ignore_names.push(bn.as_str());
    }
    if let Some(ref an) = config_app_name {
        bot_ignore_names.push(an.as_str());
    }
    let mut healed_binding_names = 0usize;

    let mut items = Vec::new();
    let mut kb_sections: Vec<String> = Vec::new();
    match doc_type {
        FeishuDocType::Bitable => {
            // 同项目内若对同一多维表分别绑定了其他子表，避免重复抢占其子表；
            // 仅有一条带 ?table= 的常见多维表链接绑定时，自动枚举并同步该多维表下全部子表（含 Bug 子表等），
            // 与个人版行为对齐；列举子表失败时优雅回退到当前 binding.table_id。
            let (explicit_other_tables, has_whole_base_sibling): (HashSet<String>, bool) = {
                let db = hub.db();
                let mut others = HashSet::new();
                let mut whole_sibling = false;
                if let Ok(mut st) = db.prepare(
                    "SELECT id, table_id FROM hub_feishu_bindings
                     WHERE project_id=?1 AND id<>?2 AND (doc_token=?3 OR doc_token=?4)",
                ) && let Ok(rows) = st.query_map(
                    params![&binding.project_id, &binding.id, &binding.doc_token, &token],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                ) {
                    for (_, tid) in rows.flatten() {
                        if tid.is_empty() {
                            whole_sibling = true;
                        } else {
                            others.insert(tid);
                        }
                    }
                }
                (others, whole_sibling)
            };

            let tables: Vec<(String, String)> = if !binding.table_id.is_empty() && has_whole_base_sibling {
                // 同项目已存在不带 table_id 的整表绑定：本条子表绑定仅同步自身指定子表
                let resolved_name = api
                    .list_bitable_tables(&token)
                    .await
                    .ok()
                    .and_then(|list| list.into_iter().find(|(id, _)| id == &binding.table_id).map(|(_, n)| n))
                    .unwrap_or_else(|| binding.title.clone());
                vec![(binding.table_id.clone(), resolved_name)]
            } else {
                match api.list_bitable_tables(&token).await {
                    Ok(all_tables) if !all_tables.is_empty() => {
                        let mut selected: Vec<(String, String)> = all_tables
                            .into_iter()
                            .filter(|(tid, _)| !explicit_other_tables.contains(tid))
                            .collect();
                        if !binding.table_id.is_empty()
                            && !selected.iter().any(|(tid, _)| tid == &binding.table_id)
                        {
                            selected.insert(0, (binding.table_id.clone(), binding.title.clone()));
                        }
                        selected
                    }
                    Ok(_) => {
                        if !binding.table_id.is_empty() {
                            vec![(binding.table_id.clone(), binding.title.clone())]
                        } else {
                            Vec::new()
                        }
                    }
                    Err(e) => {
                        if !binding.table_id.is_empty() {
                            vec![(binding.table_id.clone(), binding.title.clone())]
                        } else {
                            return Err(ApiError(
                                StatusCode::BAD_GATEWAY,
                                format!("读取多维表子表列表失败：{e}"),
                            ));
                        }
                    }
                }
            };
            for (tid, tname) in tables {
                let fields = api.list_bitable_fields(&token, &tid).await.unwrap_or_default();
                let field_names: Vec<String> = fields
                    .iter()
                    .filter_map(|f| f.get("field_name").and_then(Value::as_str).map(str::to_string))
                    .collect();
                let mut records = api
                    .list_bitable_records(&token, &tid)
                    .await
                    .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("读取多维表记录失败：{e}")))?;
                // 分发事务提交之前，由发起方负责创建胶囊，轮询不得抢占 source_ref。
                let pending = {
                    let db = hub.db();
                    let mut stmt = db.prepare(
                        "SELECT client_token FROM bitable_writes JOIN bitable_operations USING(operation)
                        WHERE response IS NULL",
                    )?;
                    stmt.query_map([], |r| r.get::<_, String>(0))?
                        .collect::<Result<HashSet<_>, _>>()?
                };
                if !pending.is_empty() {
                    records
                        .retain(|record| !devpulse_feishu::api::record_has_marker(record, |id| pending.contains(id)));
                }
                // 先从原始多维表记录收割飞书真实姓名并自愈 feishu_member_bindings.feishu_name（纠正历史占位名或伪造 display_name）
                let raw_feishu_names = devpulse_feishu::parser::harvest_bitable_raw_feishu_names(&records);
                if !raw_feishu_names.is_empty() {
                    let db = hub.db();
                    healed_binding_names += crate::feishu::refresh_bound_feishu_names(
                        &db,
                        &raw_feishu_names,
                        bot_open_id.as_deref(),
                        &bot_ignore_names,
                    );
                }
                let mut unresolved = HashSet::new();
                harvest_bitable_users(&records, &mut user_names, &mut unresolved);
                for oid in unresolved.into_iter().take(30) {
                    if !user_names.contains_key(&oid)
                        && let Some(n) = api.resolve_member_name(None, &oid).await
                        && !devpulse_feishu::parser::is_placeholder_feishu_name(&n)
                    {
                        let mut one = HashMap::new();
                        one.insert(oid.clone(), n.clone());
                        {
                            let db = hub.db();
                            healed_binding_names += crate::feishu::refresh_bound_feishu_names(
                                &db,
                                &one,
                                bot_open_id.as_deref(),
                                &bot_ignore_names,
                            );
                        }
                        user_names.insert(oid, n);
                    }
                }
                let configured_assignee_col = if binding.table_id.is_empty() || tid == binding.table_id {
                    binding.intake_config.field_mapping.assignee.as_deref()
                } else {
                    None
                };
                // 使用与写回完全同源的 BitableSchemaHint（含列类型 type=11 优先）锁定负责人列，杜绝写回与回读错列。
                let resolved_assignee_col = BitableSchemaHint::from_fields(&fields)
                    .resolve_assignee_field(configured_assignee_col)
                    .map(|(c, _)| c);
                let mut parsed_items = parse_hub_bitable_records_with_assignee_col(
                    &binding.doc_url,
                    &token,
                    &tid,
                    Some(&tname),
                    &field_names,
                    &records,
                    &user_names,
                    resolved_assignee_col.as_deref().or(configured_assignee_col),
                );
                // 群提单由机器人建表时 Feishu `created_by` 为机器人自身（如 DevPulse助手 / 团队派活助手），
                // 轮询同步绝不能把机器人身份误当作人类提报人覆盖胶囊发送方。
                for it in &mut parsed_items {
                    let is_bot_oid = it
                        .reporter_open_id
                        .as_deref()
                        .is_some_and(|oid| bot_open_id.as_deref() == Some(oid));
                    let is_bot_name = it.reporter_name.as_deref().is_some_and(|rn| {
                        is_bot_display_name(rn, bot_name.as_deref(), config_app_name.as_deref())
                    });
                    if is_bot_oid || is_bot_name {
                        it.reporter_open_id = None;
                        it.reporter_name = None;
                    } else if it
                        .reporter_name
                        .as_deref()
                        .is_some_and(devpulse_feishu::parser::is_placeholder_feishu_name)
                    {
                        it.reporter_name = None;
                    }
                }
                if !parsed_items.is_empty() {
                    let mut md = format!("## 子表：{tname}\n\n| 标题 | 状态 | 负责人 | 优先级 |\n| --- | --- | --- | --- |\n");
                    for it in parsed_items.iter().take(200) {
                        let esc = |s: &str| s.replace('|', "\\|").replace('\n', " ");
                        md.push_str(&format!(
                            "| {} | {} | {} | {} |\n",
                            esc(&it.title),
                            esc(it.feishu_status.as_deref().unwrap_or("-")),
                            esc(it.assignee_name.as_deref().unwrap_or("待认领")),
                            esc(it.priority.as_deref().unwrap_or("-")),
                        ));
                    }
                    kb_sections.push(md);
                }
                items.extend(parsed_items);
            }
            // 同步多维表 Drive 评论（支持多维表 `@` 评论生成胶囊，如 `#H-21` 链路）；
            // 仅当服务端实际返回 99992402 时由 `list_drive_comments` 优雅降级为空列表，
            // 其他评论权限/网络异常记录日志但不阻断已拉取的子表记录同步。
            let comment_file_type = resolved_drive_file_type.as_deref().unwrap_or("bitable");
            match api.list_drive_comments(&token, comment_file_type).await {
                Ok(mut comments) if !comments.is_empty() => {
                    let mut oids = HashSet::new();
                    collect_comment_open_ids(&comments, &mut oids);
                    for oid in oids {
                        if !user_names.contains_key(&oid)
                            && let Some(n) = api.resolve_member_name(None, &oid).await
                            && !devpulse_feishu::parser::is_placeholder_feishu_name(&n)
                        {
                            user_names.insert(oid, n);
                        }
                    }
                    cleaned_duplicate_replies += cleanup_duplicate_drive_comment_replies(
                        api,
                        &token,
                        comment_file_type,
                        &mut comments,
                        &user_names,
                    )
                    .await;
                    let mut parsed_comments = parse_hub_comments(
                        &binding.doc_url,
                        FeishuDocType::Bitable,
                        &token,
                        &comments,
                        &user_names,
                    );
                    for it in &mut parsed_comments {
                        it.file_type = Some(comment_file_type.to_string());
                    }
                    items.extend(parsed_comments);
                }
                Ok(_) => {}
                Err(e) => {
                    eprintln!(
                        "[devpulse-hub] 拉取多维表 Drive 评论失败，保留已同步子表记录 (binding={}, token={}): {e}",
                        binding.id, token
                    );
                }
            }
        }
        FeishuDocType::Docx | FeishuDocType::Sheet | FeishuDocType::Wiki => {
            if doc_type == FeishuDocType::Docx
                && let Ok(blocks) = api.list_docx_blocks(&token).await
                && !blocks.is_empty()
            {
                let mut oids = HashSet::new();
                collect_docx_open_ids(&blocks, &mut oids);
                for oid in oids {
                    if !user_names.contains_key(&oid)
                        && let Some(n) = api.resolve_member_name(None, &oid).await
                        && !devpulse_feishu::parser::is_placeholder_feishu_name(&n)
                    {
                        user_names.insert(oid, n);
                    }
                }
                let syn_binding = FeishuBinding {
                    id: binding.id.clone(),
                    project_id: binding.project_id.clone(),
                    doc_url: binding.doc_url.clone(),
                    doc_type: FeishuDocType::Docx,
                    doc_token: token.clone(),
                    table_id: None,
                    view_id: None,
                    kind: FeishuDocKind::parse(&binding.kind).unwrap_or(FeishuDocKind::Doc),
                    title: binding.title.clone(),
                    tables: Vec::new(),
                    sync_to_kb: true,
                    kb_path: None,
                    poll_enabled: true,
                    last_polled_at: None,
                    last_synced_at: None,
                    last_revision: None,
                    last_error: None,
                    created_at: binding.created_at,
                    updated_at: binding.updated_at,
                };
                let (_doc_items, md) = parse_docx_blocks(&syn_binding, None, None, &user_names, &blocks);
                if !md.trim().is_empty() {
                    kb_sections.push(md);
                }
            }
            let file_type = resolved_drive_file_type
                .as_deref()
                .or_else(|| {
                    let raw = match doc_type {
                        FeishuDocType::Sheet => "sheet",
                        _ => "docx",
                    };
                    normalize_drive_comment_file_type(raw, &token, Some(&binding.doc_url))
                })
                .unwrap_or("docx");
            let mut comments = api
                .list_drive_comments(&token, file_type)
                .await
                .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("读取飞书文档评论失败：{e}")))?;
            let mut oids = HashSet::new();
            collect_comment_open_ids(&comments, &mut oids);
            for oid in oids {
                if !user_names.contains_key(&oid)
                    && let Some(n) = api.resolve_member_name(None, &oid).await
                    && !devpulse_feishu::parser::is_placeholder_feishu_name(&n)
                {
                    user_names.insert(oid, n);
                }
            }
            cleaned_duplicate_replies += cleanup_duplicate_drive_comment_replies(
                api,
                &token,
                file_type,
                &mut comments,
                &user_names,
            )
            .await;
            let mut parsed_comments = parse_hub_comments(
                &binding.doc_url,
                doc_type,
                &token,
                &comments,
                &user_names,
            );
            for it in &mut parsed_comments {
                it.file_type = Some(file_type.to_string());
            }
            items.extend(parsed_comments);
        }
    }

    if healed_binding_names > 0 {
        hub.stream.notify_team("contacts.updated", "feishu-sync");
    }

    Ok((token, items, kb_sections.join("\n\n"), cleaned_duplicate_replies))
}

/// 识别飞书侧机器人自身显示名（按当前 Hub 运行态 bot_name 与配置 app_display_name 动态判定，
/// 并兼容「DevPulse助手」「团队派活助手」「DevPulse 团队派活助手」默认名，避免不同 Hub 串名误伤）。
pub(crate) fn is_bot_display_name(
    raw: &str,
    runtime_bot_name: Option<&str>,
    config_app_name: Option<&str>,
) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if runtime_bot_name
        .map(str::trim)
        .is_some_and(|bn| !bn.is_empty() && trimmed.eq_ignore_ascii_case(bn))
    {
        return true;
    }
    if config_app_name
        .map(str::trim)
        .is_some_and(|an| !an.is_empty() && trimmed.eq_ignore_ascii_case(an))
    {
        return true;
    }
    ["DevPulse助手", "DevPulse 团队派活助手", "团队派活助手"]
        .iter()
        .any(|d| trimmed.eq_ignore_ascii_case(d))
}

/// 核对已绑定负责人（`assignee_uid`/`hub_display_name`）在飞书原表实际渲染的人名是否与 Hub 显示名不一致（含与同团队另一成员撞名）。
fn annotate_feishu_account_identity(
    db: &Connection,
    meta_obj: &mut Map<String, Value>,
    assignee_uid: &str,
    hub_display_name: &str,
    raw_feishu_name: Option<&str>,
    allow_binding_fallback: bool,
) {
    let mut observed = raw_feishu_name.and_then(crate::feishu::clean_real_feishu_name);
    if observed.is_none() && allow_binding_fallback {
        observed = db
            .query_row(
                "SELECT feishu_name FROM feishu_member_bindings WHERE user_id=?1",
                [assignee_uid],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .and_then(|s| crate::feishu::clean_real_feishu_name(&s));
    }
    if let Some(ref raw) = observed {
        meta_obj.insert("feishu_raw_assignee_name".into(), json!(raw));
    } else if allow_binding_fallback {
        meta_obj.remove("feishu_raw_assignee_name");
    }
    // 飞书没返回昵称不等于绑错：单独标记，由界面说明，不参与「实名不一致」告警
    if observed.is_none() && allow_binding_fallback {
        meta_obj.insert("feishu_name_missing".into(), json!(true));
    } else {
        meta_obj.remove("feishu_name_missing");
    }
    let hub_name = hub_display_name.trim();
    if let Some(ref real_fn) = observed
        && !hub_name.is_empty()
        && !real_fn.eq_ignore_ascii_case(hub_name)
    {
        meta_obj.insert("feishu_account_mismatch".into(), json!(true));
        meta_obj.insert("feishu_account_name".into(), json!(real_fn));
        if let Some(coll) = crate::feishu::find_feishu_name_collision(db, assignee_uid, real_fn) {
            meta_obj.insert("feishu_account_collision_user".into(), json!(coll));
        } else {
            meta_obj.remove("feishu_account_collision_user");
        }
    } else {
        for k in [
            "feishu_account_mismatch",
            "feishu_account_name",
            "feishu_account_collision_user",
        ] {
            meta_obj.remove(k);
        }
    }
}

fn resolve_authorized_assignee(
    db: &Connection,
    project_id: &str,
    open_ids: &[String],
    assignee_name: Option<&str>,
) -> rusqlite::Result<Option<(String, String, String)>> {
    for oid in open_ids {
        let hit: Option<(String, String)> = db
            .query_row(
                "SELECT b.user_id, u.display_name
                 FROM feishu_member_bindings b
                 JOIN users u ON u.id = b.user_id
                 WHERE b.open_id = ?1 AND u.id NOT IN (SELECT user_id FROM disabled_users)",
                [oid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((uid, name)) = hit
            && projects::can_access_project(db, &uid, project_id)?
        {
            return Ok(Some((uid, name, oid.clone())));
        }
    }
    // 仅当多维表负责人列为非人员列（无 open_id，如文本/单选列写回「成员乙」）时，
    // 按当前项目活跃授权成员的唯一精确姓名回退匹配（重名或未授权绝不误配）。
    if open_ids.is_empty()
        && let Some(raw_name) = assignee_name
            .map(str::trim)
            .filter(|s| !devpulse_feishu::parser::is_placeholder_feishu_name(s))
    {
        let mut by_display: Vec<(String, String, String)> = Vec::new();
        let mut st = db.prepare(
            "SELECT u.id, u.display_name, COALESCE(b.open_id, '')
             FROM users u
             LEFT JOIN feishu_member_bindings b ON b.user_id = u.id
             WHERE TRIM(u.display_name) = ?1
               AND u.id NOT IN (SELECT user_id FROM disabled_users)",
        )?;
        for row in st
            .query_map([raw_name], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
            .flatten()
        {
            if projects::can_access_project(db, &row.0, project_id)? {
                by_display.push(row);
            }
        }
        if by_display.len() == 1 {
            return Ok(by_display.into_iter().next());
        }
        if by_display.is_empty() {
            let mut by_feishu: Vec<(String, String, String)> = Vec::new();
            let mut st2 = db.prepare(
                "SELECT u.id, u.display_name, b.open_id
                 FROM feishu_member_bindings b
                 JOIN users u ON u.id = b.user_id
                 WHERE TRIM(b.feishu_name) = ?1
                   AND u.id NOT IN (SELECT user_id FROM disabled_users)",
            )?;
            for row in st2
                .query_map([raw_name], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
                .flatten()
            {
                if projects::can_access_project(db, &row.0, project_id)? {
                    by_feishu.push(row);
                }
            }
            if by_feishu.len() == 1 {
                return Ok(by_feishu.into_iter().next());
            }
        }
    }
    Ok(None)
}

fn resolve_reporter_identity(
    db: &Connection,
    item: &HubFeishuSourceItem,
) -> rusqlite::Result<(Option<String>, Option<String>, Option<String>, bool)> {
    let raw_oid = item
        .reporter_open_id
        .as_deref()
        .map(str::trim)
        .filter(|s| s.starts_with("ou_"))
        .map(str::to_string);
    if let Some(ref oid) = raw_oid {
        let bound: Option<(String, String, String)> = db
            .query_row(
                "SELECT b.user_id, u.display_name, b.feishu_name
                 FROM feishu_member_bindings b
                 JOIN users u ON u.id = b.user_id
                 WHERE b.open_id = ?1 AND u.id NOT IN (SELECT user_id FROM disabled_users)",
                [oid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((uid, display_name, feishu_name)) = bound {
            let best_name = [display_name.as_str(), feishu_name.as_str()]
                .into_iter()
                .map(str::trim)
                .find(|s| !devpulse_feishu::parser::is_placeholder_feishu_name(s))
                .map(str::to_string);
            return Ok((Some(uid), best_name, Some(oid.clone()), false));
        }
    }
    let clean_name = item
        .reporter_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !devpulse_feishu::parser::is_placeholder_feishu_name(s))
        .map(str::to_string);
    Ok((None, clean_name, raw_oid, true))
}

fn build_source_meta(
    binding_id: &str,
    binding_title: &str,
    app_token: &str,
    item: &HubFeishuSourceItem,
    assignee_unbound: bool,
    existing_meta_raw: Option<&str>,
) -> Value {
    let mut obj = Map::new();
    // 保留已有扩展字段（例如完结备注、已通知的交接人、最近一次回写状态、卡片关联、回写开关、认领前原表快照与提单人信息）
    if let Some(raw) = existing_meta_raw
        && let Ok(Value::Object(prev)) = serde_json::from_str::<Value>(raw)
    {
        for keep in [
            "resolution_note",
            "handover_notified_to",
            "last_writeback",
            "last_card_sync",
            "chat_name",
            "sender_name",
            "writeback_enabled",
            "intake_card_message_id",
            "reporter_name",
            "reporter_user_id",
            "reporter_open_id",
            "reporter_unbound",
            "intended_assignee_open_id",
            "intended_assignee_name",
            "group_field",
            "group_value",
            "group_label",
            "group_notice",
            "quoted_message_id",
            "quote",
            "quoted_sender",
            "quote_notice",
            "comment_id",
            "file_type",
            "pre_claim_snapshot",
            "assignee_sync_pending",
            "assignee_skipped",
            "assignee_field",
            "assignee_field_type",
            "feishu_raw_assignee_name",
            "feishu_account_mismatch",
            "feishu_account_name",
            "feishu_account_collision_user",
            "feishu_name_missing",
        ] {
            if let Some(v) = prev.get(keep) {
                obj.insert(keep.to_string(), v.clone());
            }
        }
    }
    obj.insert("binding_id".into(), json!(binding_id));
    obj.insert("binding_title".into(), json!(binding_title));
    obj.insert("app_token".into(), json!(app_token));
    if let Some((_, cid)) = item.source_ref.split_once(":comment:")
        && !cid.is_empty()
    {
        obj.insert("comment_id".into(), json!(cid));
    }
    if let Some(ref tid) = item.table_id {
        obj.insert("table_id".into(), json!(tid));
    }
    if let Some(ref tn) = item.table_name {
        obj.insert("table_name".into(), json!(tn));
    }
    if let Some(ref rid) = item.record_id {
        obj.insert("record_id".into(), json!(rid));
    }
    if let Some(ref an) = item.assignee_name
        && !devpulse_feishu::parser::is_placeholder_feishu_name(an)
    {
        obj.insert("assignee_name".into(), json!(an.trim()));
    }
    if let Some(ref raw_an) = item.raw_assignee_name
        && let Some(clean_raw) = crate::feishu::clean_real_feishu_name(raw_an)
    {
        obj.insert("feishu_raw_assignee_name".into(), json!(clean_raw));
    }
    if !item.assignee_open_ids.is_empty() {
        obj.insert("assignee_open_ids".into(), json!(item.assignee_open_ids));
    }
    obj.insert("assignee_unbound".into(), json!(assignee_unbound));
    let has_valid_existing_reporter = obj
        .get("reporter_name")
        .and_then(Value::as_str)
        .is_some_and(|s| {
            !devpulse_feishu::parser::is_placeholder_feishu_name(s)
                && !is_bot_display_name(s, None, None)
        });
    if let Some(ref rn) = item.reporter_name
        && !devpulse_feishu::parser::is_placeholder_feishu_name(rn)
        && !is_bot_display_name(rn, None, None)
        && !has_valid_existing_reporter
    {
        obj.insert("reporter_name".into(), json!(rn.trim()));
    }
    let has_valid_existing_roid = obj
        .get("reporter_open_id")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().starts_with("ou_"));
    if let Some(ref roid) = item.reporter_open_id
        && !roid.trim().is_empty()
        && !has_valid_existing_roid
    {
        obj.insert("reporter_open_id".into(), json!(roid.trim()));
    }
    if let Some(ref prio) = item.priority {
        obj.insert("priority".into(), json!(prio));
    }
    if let Some(ref st) = item.feishu_status {
        obj.insert("feishu_status".into(), json!(st));
    }
    if let Some(ref ft) = item.file_type {
        obj.insert("file_type".into(), json!(ft));
    }
    Value::Object(obj)
}

/// 绑定表用途 / 提单意图对应的胶囊类别；普通文档无法判断，留空。
fn category_of_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "buglist" => Some("bug"),
        "requirement" => Some("requirement"),
        _ => None,
    }
}

/// 将解析出的飞书源头事项幂等同步到 `capsules`（定向胶囊 / 待认领池 / 改派 / 退池 / 关闭收敛）。
pub fn apply_source_items(
    hub: &Hub,
    project_id: &str,
    binding_id: &str,
    binding_title: &str,
    app_token: &str,
    items: &[HubFeishuSourceItem],
) -> Result<SyncSummary, ApiError> {
    apply_source_items_with_options(hub, project_id, binding_id, binding_title, app_token, items, false)
}

pub(crate) fn apply_source_items_with_options(
    hub: &Hub,
    project_id: &str,
    binding_id: &str,
    binding_title: &str,
    app_token: &str,
    items: &[HubFeishuSourceItem],
    allow_unbound_assignee_pool: bool,
) -> Result<SyncSummary, ApiError> {
    let mut summary = SyncSummary {
        fetched_items: items.len(),
        ..Default::default()
    };
    let mut user_notifications: Vec<(String, i64)> = Vec::new();
    let mut project_dirty = false;

    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let now = now_ms();
    let binding_category = tx
        .query_row("SELECT kind FROM hub_feishu_bindings WHERE id=?1", [binding_id], |r| r.get::<_, String>(0))
        .optional()?
        .and_then(|kind| category_of_kind(&kind));

    for item in items {
        // 防乒乓保护窗口：若该 source_ref 尚有待投递的 Outbox 回写任务，跳过本轮轮询覆盖，防止旧飞书快照覆盖本地新态
        let has_pending_outbox: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM bitable_writeback_outbox WHERE source_ref=?1 AND blocked_at IS NULL)",
                [&item.source_ref],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if has_pending_outbox {
            continue;
        }

        let resolved_assignee =
            resolve_authorized_assignee(&tx, project_id, &item.assignee_open_ids, item.assignee_name.as_deref())?;
        let (reporter_uid, reporter_name_resolved, reporter_oid_resolved, reporter_unbound) =
            resolve_reporter_identity(&tx, item)?;
        let has_feishu_assignee = !item.assignee_open_ids.is_empty()
            || item
                .assignee_name
                .as_deref()
                .is_some_and(|s| !devpulse_feishu::parser::is_placeholder_feishu_name(s));
        let assignee_unbound = has_feishu_assignee && resolved_assignee.is_none();
        let non_pool_active = item
            .feishu_status
            .as_deref()
            .is_some_and(devpulse_feishu::parser::is_non_pool_active_feishu_status);
        // Opus C7：凡未命中本项目已绑定研发，且处于「修复中/开发中/进行中/待验收/测试中」等非待开始态，
        // 或飞书多维表记录（feishu_record）已明确指派未绑定/外部成员（非群聊定向提单、非 @评论提及），均不得入待认领池。
        let exclude_from_pool = resolved_assignee.is_none()
            && (non_pool_active
                || (!allow_unbound_assignee_pool
                    && assignee_unbound
                    && item.source_kind != "feishu_mention"));

        #[allow(clippy::type_complexity)]
        let existing: Option<(
            String,
            i64,
            String,
            Option<String>,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        )> = tx
            .query_row(
                "SELECT id, no, from_user, to_user, status, title, body, source_url, source_meta_json,
                        reporter_open_id, reporter_name
                 FROM capsules
                 WHERE project_id=?1 AND source_ref=?2",
                params![project_id, item.source_ref],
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
                        r.get(8)?,
                        r.get(9)?,
                        r.get(10)?,
                    ))
                },
            )
            .optional()?;

        if let Some((cap_id, cap_no, ..)) = &existing
            && crate::collab::is_parent(&tx, cap_id)?
        {
            if crate::collab::apply_source(&tx, cap_id, item)? {
                project_dirty = true;
                summary.updated += 1;
            }
            summary.last_capsule_id = Some(cap_id.clone());
            summary.last_capsule_no = Some(*cap_no);
            continue;
        }

        match existing {
            None => {
                if item.is_closed || exclude_from_pool {
                    summary.skipped_closed += 1;
                    continue;
                }
                let mut meta_val = build_source_meta(binding_id, binding_title, app_token, item, assignee_unbound, None);
                if let Some(obj) = meta_val.as_object_mut() {
                    if let Some((ref uid, ref uname, _)) = resolved_assignee {
                        if !devpulse_feishu::parser::is_placeholder_feishu_name(uname) {
                            obj.insert("assignee_name".into(), json!(uname.trim()));
                        }
                        annotate_feishu_account_identity(
                            &tx,
                            obj,
                            uid,
                            uname,
                            item.raw_assignee_name.as_deref(),
                            !item.assignee_open_ids.is_empty(),
                        );
                    }
                    if let Some(ref rn) = reporter_name_resolved {
                        obj.insert("reporter_name".into(), json!(rn));
                    }
                    if let Some(ref roid) = reporter_oid_resolved {
                        obj.insert("reporter_open_id".into(), json!(roid));
                    }
                    if let Some(ref ruid) = reporter_uid {
                        obj.insert("reporter_user_id".into(), json!(ruid));
                    }
                    obj.insert("reporter_unbound".into(), json!(reporter_unbound));
                }
                let meta_json = serde_json::to_string(&meta_val).unwrap_or_default();
                let no: i64 = tx.query_row("SELECT COALESCE(MAX(no),0)+1 FROM capsules", [], |r| r.get(0))?;
                let id = new_id();
                let from_user_val = reporter_uid.as_deref().unwrap_or("feishu-sync");

                if let Some((uid, _uname, _oid)) = resolved_assignee {
                    tx.execute(
                        "INSERT INTO capsules
                         (id, no, from_user, to_user, title, body, project_id, status,
                          source_kind, source_ref, source_url, source_meta_json,
                          reporter_open_id, reporter_name, created_at, updated_at)
                         VALUES (?1,?2,?3,?4,?5,?6,?7,'open',?8,?9,?10,?11,?12,?13,?14,?14)",
                        params![
                            id,
                            no,
                            from_user_val,
                            uid,
                            item.title,
                            item.body,
                            project_id,
                            item.source_kind,
                            item.source_ref,
                            item.source_url,
                            meta_json,
                            reporter_oid_resolved,
                            reporter_name_resolved,
                            now
                        ],
                    )?;
                    if let Some(seq) = push_event(
                        &tx,
                        &uid,
                        "feishu-sync",
                        "capsule",
                        &id,
                        &format!("#H-{no} 飞书指派给你"),
                        &item.title,
                    )? {
                        user_notifications.push((uid, seq));
                    }
                    summary.created_directed += 1;
                } else {
                    tx.execute(
                        "INSERT INTO capsules
                         (id, no, from_user, to_user, title, body, project_id, status,
                          source_kind, source_ref, source_url, source_meta_json,
                          reporter_open_id, reporter_name, created_at, updated_at)
                         VALUES (?1,?2,?3,NULL,?4,?5,?6,'pool',?7,?8,?9,?10,?11,?12,?13,?13)",
                        params![
                            id,
                            no,
                            from_user_val,
                            item.title,
                            item.body,
                            project_id,
                            item.source_kind,
                            item.source_ref,
                            item.source_url,
                            meta_json,
                            reporter_oid_resolved,
                            reporter_name_resolved,
                            now
                        ],
                    )?;
                    summary.created_pool += 1;
                }
                project_dirty = true;
                summary.last_capsule_id = Some(id);
                summary.last_capsule_no = Some(no);
            }
            Some((
                cap_id,
                cap_no,
                cur_from_user,
                cur_to,
                cur_status,
                cur_title,
                cur_body,
                cur_url,
                cur_meta_raw,
                cur_rep_oid,
                cur_rep_name,
            )) => {
                // Opus C8 自愈：若历史胶囊仍为 `from_user='feishu-sync'` 或缺失/占位 `reporter_name`，
                // 结合当前同步解析出的提报人或历史 `reporter_open_id` 查表补齐真实成员 ID 与姓名，
                // 并保证 `from_user` 与 `source_meta.reporter_unbound` 严格一致。
                let effective_rep_oid = cur_rep_oid
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| s.starts_with("ou_"))
                    .map(str::to_string)
                    .or_else(|| reporter_oid_resolved.clone());
                let fallback_bound: Option<(String, String)> = if reporter_uid.is_none() && cur_from_user == "feishu-sync" {
                    effective_rep_oid.as_deref().and_then(|oid| {
                        tx.query_row(
                            "SELECT b.user_id, u.display_name
                             FROM feishu_member_bindings b
                             JOIN users u ON u.id = b.user_id
                             WHERE b.open_id = ?1 AND u.id NOT IN (SELECT user_id FROM disabled_users)",
                            [oid],
                            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                        )
                        .optional()
                        .ok()
                        .flatten()
                    })
                } else {
                    None
                };
                let next_from_user = if cur_from_user == "feishu-sync" {
                    reporter_uid
                        .clone()
                        .or_else(|| fallback_bound.as_ref().map(|(uid, _)| uid.clone()))
                        .unwrap_or_else(|| cur_from_user.clone())
                } else {
                    cur_from_user.clone()
                };
                let bound_from_display: Option<String> = if next_from_user != "feishu-sync" {
                    fallback_bound
                        .as_ref()
                        .map(|(_, dn)| dn.clone())
                        .or_else(|| {
                            tx.query_row("SELECT display_name FROM users WHERE id=?1", [&next_from_user], |r| {
                                r.get::<_, String>(0)
                            })
                            .optional()
                            .ok()
                            .flatten()
                        })
                        .map(|s| s.trim().to_string())
                        .filter(|s| !devpulse_feishu::parser::is_placeholder_feishu_name(s))
                } else {
                    None
                };
                let cur_rep_name_valid = cur_rep_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| {
                        !devpulse_feishu::parser::is_placeholder_feishu_name(s)
                            && !is_bot_display_name(s, None, None)
                    })
                    .map(str::to_string);
                let next_rep_name = bound_from_display
                    .or(cur_rep_name_valid)
                    .or_else(|| reporter_name_resolved.clone());
                let next_reporter_unbound = next_from_user == "feishu-sync";

                let mut meta_val = build_source_meta(
                    binding_id,
                    binding_title,
                    app_token,
                    item,
                    assignee_unbound,
                    cur_meta_raw.as_deref(),
                );
                if let Some(obj) = meta_val.as_object_mut() {
                    if let Some((ref uid, ref uname, _)) = resolved_assignee {
                        if !devpulse_feishu::parser::is_placeholder_feishu_name(uname) {
                            obj.insert("assignee_name".into(), json!(uname.trim()));
                        }
                        if cur_status != "accepted" || cur_to.as_deref() == Some(uid.as_str()) {
                            annotate_feishu_account_identity(
                                &tx,
                                obj,
                                uid,
                                uname,
                                item.raw_assignee_name.as_deref(),
                                !item.assignee_open_ids.is_empty(),
                            );
                        }
                    }
                    if let Some(ref rn) = next_rep_name {
                        obj.insert("reporter_name".into(), json!(rn));
                    }
                    if let Some(ref roid) = effective_rep_oid {
                        obj.insert("reporter_open_id".into(), json!(roid));
                    }
                    if next_from_user != "feishu-sync" {
                        obj.insert("reporter_user_id".into(), json!(next_from_user));
                    }
                    obj.insert("reporter_unbound".into(), json!(next_reporter_unbound));
                }
                let mut meta_json = serde_json::to_string(&meta_val).unwrap_or_default();
                let identity_changed = cur_from_user != next_from_user
                    || cur_rep_oid != effective_rep_oid
                    || cur_rep_name != next_rep_name;
                let content_changed = cur_title != item.title
                    || cur_body != item.body
                    || cur_url.as_deref() != Some(item.source_url.as_str())
                    || cur_meta_raw.as_deref() != Some(meta_json.as_str())
                    || identity_changed;
                let is_group_intake_card = meta_val.get("intake_card_message_id").is_some()
                    || meta_val.get("intended_assignee_open_id").is_some();

                if cur_status == "cancelled" {
                    // 消灭僵尸单：本地已软取消的记录绝不复活、不改状态、不重入池，
                    // 但仍同步刷新飞书源详情快照与提报人身份（#H-17/#H-19/#H-23/C8），避免同屏状态/身份分裂。
                    if content_changed {
                        tx.execute(
                            "UPDATE capsules
                             SET from_user=?1, reporter_open_id=?2, reporter_name=?3,
                                 title=?4, body=?5, source_url=?6, source_meta_json=?7
                             WHERE id=?8",
                            params![
                                next_from_user,
                                effective_rep_oid,
                                next_rep_name,
                                item.title,
                                item.body,
                                item.source_url,
                                meta_json,
                                cap_id
                            ],
                        )?;
                        project_dirty = true;
                        summary.updated += 1;
                    } else {
                        summary.skipped_closed += 1;
                    }
                } else if item.is_closed {
                    if cur_status != "done" {
                        tx.execute(
                            "UPDATE capsules
                             SET status='done', from_user=?1, reporter_open_id=?2, reporter_name=?3,
                                 title=?4, body=?5, source_url=?6, source_meta_json=?7, updated_at=?8
                             WHERE id=?9",
                            params![
                                next_from_user,
                                effective_rep_oid,
                                next_rep_name,
                                item.title,
                                item.body,
                                item.source_url,
                                meta_json,
                                now,
                                cap_id
                            ],
                        )?;
                        tx.execute(
                            "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,created_at) VALUES (?1,?2,'feishu-sync','status','飞书源头已关闭，自动收敛完成',?3)",
                            params![new_id(), cap_id, now],
                        )?;
                        if let Some(ref uid) = cur_to
                            && let Some(seq) = push_event(
                                &tx,
                                uid,
                                "feishu-sync",
                                "capsule_status",
                                &cap_id,
                                &format!("#H-{cap_no} 飞书源头已关闭"),
                                &item.title,
                            )?
                        {
                            user_notifications.push((uid.clone(), seq));
                        }
                        project_dirty = true;
                        summary.closed += 1;
                    } else if content_changed {
                        tx.execute(
                            "UPDATE capsules
                             SET from_user=?1, reporter_open_id=?2, reporter_name=?3,
                                 title=?4, body=?5, source_url=?6, source_meta_json=?7
                             WHERE id=?8",
                            params![
                                next_from_user,
                                effective_rep_oid,
                                next_rep_name,
                                item.title,
                                item.body,
                                item.source_url,
                                meta_json,
                                cap_id
                            ],
                        )?;
                        project_dirty = true;
                        summary.updated += 1;
                    }
                } else {
                    match cur_status.as_str() {
                        "pool" => {
                            if let Some((new_uid, new_name, _)) = resolved_assignee {
                                tx.execute(
                                    "UPDATE capsules
                                     SET to_user=?1, status='open', from_user=?2, reporter_open_id=?3, reporter_name=?4,
                                         title=?5, body=?6, source_url=?7, source_meta_json=?8, updated_at=?9
                                     WHERE id=?10",
                                    params![
                                        new_uid,
                                        next_from_user,
                                        effective_rep_oid,
                                        next_rep_name,
                                        item.title,
                                        item.body,
                                        item.source_url,
                                        meta_json,
                                        now,
                                        cap_id
                                    ],
                                )?;
                                tx.execute(
                                    "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,created_at) VALUES (?1,?2,'feishu-sync','status',?3,?4)",
                                    params![new_id(), cap_id, format!("飞书源头已指派给 {new_name}"), now],
                                )?;
                                if let Some(seq) = push_event(
                                    &tx,
                                    &new_uid,
                                    "feishu-sync",
                                    "capsule",
                                    &cap_id,
                                    &format!("#H-{cap_no} 飞书指派给你"),
                                    &item.title,
                                )? {
                                    user_notifications.push((new_uid, seq));
                                }
                                project_dirty = true;
                                summary.reassigned += 1;
                            } else if exclude_from_pool && !is_group_intake_card {
                                // Opus C7 存量收敛：历史误入待认领池的「修复中/待验收」或「已指派外部未绑定成员」单据（#H-39/#H-40/#H-28~#H-34）
                                // 在同步时自动移出待认领池，避免继续污染待认领池或误认领覆盖他人记录。
                                let reason = if non_pool_active {
                                    "飞书源头处于进行中/待验收状态，已自动移出待认领池"
                                } else {
                                    "飞书源头已指派未绑定成员，已自动移出待认领池"
                                };
                                tx.execute(
                                    "UPDATE capsules
                                     SET status='cancelled', from_user=?1, reporter_open_id=?2, reporter_name=?3,
                                         title=?4, body=?5, source_url=?6, source_meta_json=?7, updated_at=?8
                                     WHERE id=?9",
                                    params![
                                        next_from_user,
                                        effective_rep_oid,
                                        next_rep_name,
                                        item.title,
                                        item.body,
                                        item.source_url,
                                        meta_json,
                                        now,
                                        cap_id
                                    ],
                                )?;
                                tx.execute(
                                    "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,created_at) VALUES (?1,?2,'feishu-sync','status',?3,?4)",
                                    params![new_id(), cap_id, reason, now],
                                )?;
                                project_dirty = true;
                                summary.closed += 1;
                            } else if content_changed {
                                tx.execute(
                                    "UPDATE capsules
                                     SET from_user=?1, reporter_open_id=?2, reporter_name=?3,
                                         title=?4, body=?5, source_url=?6, source_meta_json=?7, updated_at=?8
                                     WHERE id=?9",
                                    params![
                                        next_from_user,
                                        effective_rep_oid,
                                        next_rep_name,
                                        item.title,
                                        item.body,
                                        item.source_url,
                                        meta_json,
                                        now,
                                        cap_id
                                    ],
                                )?;
                                project_dirty = true;
                                summary.updated += 1;
                            }
                        }
                        "open" => {
                            if let Some((new_uid, new_name, _)) = resolved_assignee {
                                if cur_to.as_deref() != Some(new_uid.as_str()) {
                                    tx.execute(
                                        "UPDATE capsules
                                         SET to_user=?1, from_user=?2, reporter_open_id=?3, reporter_name=?4,
                                             title=?5, body=?6, source_url=?7, source_meta_json=?8, updated_at=?9
                                         WHERE id=?10",
                                        params![
                                            new_uid,
                                            next_from_user,
                                            effective_rep_oid,
                                            next_rep_name,
                                            item.title,
                                            item.body,
                                            item.source_url,
                                            meta_json,
                                            now,
                                            cap_id
                                        ],
                                    )?;
                                    tx.execute(
                                        "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,created_at) VALUES (?1,?2,'feishu-sync','status',?3,?4)",
                                        params![new_id(), cap_id, format!("飞书改派给 {new_name}"), now],
                                    )?;
                                    if let Some(seq) = push_event(
                                        &tx,
                                        &new_uid,
                                        "feishu-sync",
                                        "capsule",
                                        &cap_id,
                                        &format!("#H-{cap_no} 飞书改派给你"),
                                        &item.title,
                                    )? {
                                        user_notifications.push((new_uid, seq));
                                    }
                                    if let Some(ref old_uid) = cur_to
                                        && let Some(seq) = push_event(
                                            &tx,
                                            old_uid,
                                            "feishu-sync",
                                            "capsule_status",
                                            &cap_id,
                                            &format!("#H-{cap_no} 已改派给 {new_name}"),
                                            &item.title,
                                        )?
                                    {
                                        user_notifications.push((old_uid.clone(), seq));
                                    }
                                    project_dirty = true;
                                    summary.reassigned += 1;
                                } else if content_changed {
                                    tx.execute(
                                        "UPDATE capsules
                                         SET from_user=?1, reporter_open_id=?2, reporter_name=?3,
                                             title=?4, body=?5, source_url=?6, source_meta_json=?7, updated_at=?8
                                         WHERE id=?9",
                                        params![
                                            next_from_user,
                                            effective_rep_oid,
                                            next_rep_name,
                                            item.title,
                                            item.body,
                                            item.source_url,
                                            meta_json,
                                            now,
                                            cap_id
                                        ],
                                    )?;
                                    summary.updated += 1;
                                }
                            } else if exclude_from_pool && !is_group_intake_card {
                                // 飞书已改为外部未绑定负责人或进行中/待验收态：不退回待认领池，直接收敛移出
                                tx.execute(
                                    "UPDATE capsules
                                     SET to_user=NULL, status='cancelled', from_user=?1, reporter_open_id=?2, reporter_name=?3,
                                         title=?4, body=?5, source_url=?6, source_meta_json=?7, updated_at=?8
                                     WHERE id=?9",
                                    params![
                                        next_from_user,
                                        effective_rep_oid,
                                        next_rep_name,
                                        item.title,
                                        item.body,
                                        item.source_url,
                                        meta_json,
                                        now,
                                        cap_id
                                    ],
                                )?;
                                tx.execute(
                                    "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,created_at) VALUES (?1,?2,'feishu-sync','status','飞书源头已改派外部未绑定成员或进入进行中/待验收，自动移出待认领池',?3)",
                                    params![new_id(), cap_id, now],
                                )?;
                                project_dirty = true;
                                summary.closed += 1;
                            } else {
                                // 飞书清空负责人且尚未认领 -> 退回待认领池
                                tx.execute(
                                    "UPDATE capsules
                                     SET to_user=NULL, status='pool', from_user=?1, reporter_open_id=?2, reporter_name=?3,
                                         title=?4, body=?5, source_url=?6, source_meta_json=?7, updated_at=?8
                                     WHERE id=?9",
                                    params![
                                        next_from_user,
                                        effective_rep_oid,
                                        next_rep_name,
                                        item.title,
                                        item.body,
                                        item.source_url,
                                        meta_json,
                                        now,
                                        cap_id
                                    ],
                                )?;
                                tx.execute(
                                    "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,created_at) VALUES (?1,?2,'feishu-sync','status','飞书源头负责人已清空，退回待认领池',?3)",
                                    params![new_id(), cap_id, now],
                                )?;
                                if let Some(ref old_uid) = cur_to
                                    && let Some(seq) = push_event(
                                        &tx,
                                        old_uid,
                                        "feishu-sync",
                                        "capsule_status",
                                        &cap_id,
                                        &format!("#H-{cap_no} 已退回待认领池"),
                                        &item.title,
                                    )?
                                {
                                    user_notifications.push((old_uid.clone(), seq));
                                }
                                project_dirty = true;
                                summary.returned_to_pool += 1;
                            }
                        }
                        "accepted" => {
                            // 已接手进行中的任务绝不强行抢夺；若飞书原表负责人与桌面当前认领人不一致（含改派他人、未绑定外部负责人或飞书为空），
                            // 显式落盘 `assignee_mismatch` / `feishu_assignee_*` 供桌面端提示并一键对齐；同人一致时自动清除残留失配标记。
                            if let Some((ref new_uid, ref new_name, ref new_oid)) = resolved_assignee
                                && cur_to.as_deref() != Some(new_uid.as_str())
                            {
                                if let Some(obj) = meta_val.as_object_mut() {
                                    obj.insert("assignee_mismatch".into(), json!(true));
                                    obj.insert("feishu_assignee_name".into(), json!(new_name.trim()));
                                    obj.insert("feishu_assignee_user_id".into(), json!(new_uid));
                                    if !new_oid.trim().is_empty() {
                                        obj.insert("feishu_assignee_open_id".into(), json!(new_oid.trim()));
                                    }
                                }
                                let prev_notified = meta_val
                                    .get("handover_notified_to")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                if prev_notified != new_uid.as_str() {
                                    if let Some(obj) = meta_val.as_object_mut() {
                                        obj.insert("handover_notified_to".into(), json!(new_uid));
                                    }
                                    meta_json = serde_json::to_string(&meta_val).unwrap_or_default();
                                    let note = format!("飞书源头负责人已变更为 {new_name}（当前由原认领人处理中，请确认交接）");
                                    tx.execute(
                                        "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,created_at) VALUES (?1,?2,'feishu-sync','comment',?3,?4)",
                                        params![new_id(), cap_id, note, now],
                                    )?;
                                    tx.execute(
                                        "UPDATE capsules
                                         SET from_user=?1, reporter_open_id=?2, reporter_name=?3,
                                             title=?4, body=?5, source_url=?6, source_meta_json=?7, updated_at=?8
                                         WHERE id=?9",
                                        params![
                                            next_from_user,
                                            effective_rep_oid,
                                            next_rep_name,
                                            item.title,
                                            item.body,
                                            item.source_url,
                                            meta_json,
                                            now,
                                            cap_id
                                        ],
                                    )?;
                                    if let Some(ref old_uid) = cur_to
                                        && let Some(seq) = push_event(
                                            &tx,
                                            old_uid,
                                            "feishu-sync",
                                            "capsule_comment",
                                            &cap_id,
                                            &format!("#H-{cap_no} 飞书改派交接提醒"),
                                            &note,
                                        )?
                                    {
                                        user_notifications.push((old_uid.clone(), seq));
                                    }
                                    if let Some(seq) = push_event(
                                        &tx,
                                        new_uid,
                                        "feishu-sync",
                                        "capsule_comment",
                                        &cap_id,
                                        &format!("#H-{cap_no} 飞书指派交接提醒"),
                                        &note,
                                    )? {
                                        user_notifications.push((new_uid.clone(), seq));
                                    }
                                    project_dirty = true;
                                    summary.handover_notified += 1;
                                } else {
                                    meta_json = serde_json::to_string(&meta_val).unwrap_or_default();
                                    let updated_content_changed = cur_title != item.title
                                        || cur_body != item.body
                                        || cur_url.as_deref() != Some(item.source_url.as_str())
                                        || cur_meta_raw.as_deref() != Some(meta_json.as_str())
                                        || identity_changed;
                                    if updated_content_changed {
                                        tx.execute(
                                            "UPDATE capsules
                                             SET from_user=?1, reporter_open_id=?2, reporter_name=?3,
                                                 title=?4, body=?5, source_url=?6, source_meta_json=?7, updated_at=?8
                                             WHERE id=?9",
                                            params![
                                                next_from_user,
                                                effective_rep_oid,
                                                next_rep_name,
                                                item.title,
                                                item.body,
                                                item.source_url,
                                                meta_json,
                                                now,
                                                cap_id
                                            ],
                                        )?;
                                        project_dirty = true;
                                        summary.updated += 1;
                                    }
                                }
                            } else {
                                if let Some(obj) = meta_val.as_object_mut() {
                                    if let Some((ref uid, ref uname, _)) = resolved_assignee
                                        && cur_to.as_deref() == Some(uid.as_str())
                                    {
                                        // 飞书原表负责人 open_id 与桌面当前认领人一致：清除历史人选失配/未回写/交接残留标记，
                                        // 同时校验飞书原表实显姓名与 Hub 显示名是否一致（显性暴露绑错/串绑账号导致的表内显示名差异）。
                                        for k in [
                                            "assignee_mismatch",
                                            "feishu_assignee_name",
                                            "feishu_assignee_user_id",
                                            "feishu_assignee_open_id",
                                            "handover_notified_to",
                                            "assignee_sync_pending",
                                            "assignee_skipped",
                                        ] {
                                            obj.remove(k);
                                        }
                                        annotate_feishu_account_identity(
                                            &tx,
                                            obj,
                                            uid,
                                            uname,
                                            item.raw_assignee_name.as_deref(),
                                            !item.assignee_open_ids.is_empty(),
                                        );
                                    } else if cur_to.is_some() && item.source_kind == "feishu_record" {
                                        // 飞书原表为未绑定外部负责人或负责人为空，与桌面当前认领人不一致
                                        obj.insert("assignee_mismatch".into(), json!(true));
                                        obj.remove("feishu_assignee_user_id");
                                        if let Some(ref an) = item.assignee_name
                                            && !devpulse_feishu::parser::is_placeholder_feishu_name(an)
                                        {
                                            obj.insert("feishu_assignee_name".into(), json!(an.trim()));
                                        } else {
                                            obj.remove("feishu_assignee_name");
                                        }
                                        if let Some(oid) = item.assignee_open_ids.first().filter(|s| !s.trim().is_empty()) {
                                            obj.insert("feishu_assignee_open_id".into(), json!(oid.trim()));
                                        } else {
                                            obj.remove("feishu_assignee_open_id");
                                        }
                                    }
                                }
                                meta_json = serde_json::to_string(&meta_val).unwrap_or_default();
                                let updated_content_changed = cur_title != item.title
                                    || cur_body != item.body
                                    || cur_url.as_deref() != Some(item.source_url.as_str())
                                    || cur_meta_raw.as_deref() != Some(meta_json.as_str())
                                    || identity_changed;
                                if updated_content_changed {
                                    tx.execute(
                                        "UPDATE capsules
                                         SET from_user=?1, reporter_open_id=?2, reporter_name=?3,
                                             title=?4, body=?5, source_url=?6, source_meta_json=?7, updated_at=?8
                                         WHERE id=?9",
                                        params![
                                            next_from_user,
                                            effective_rep_oid,
                                            next_rep_name,
                                            item.title,
                                            item.body,
                                            item.source_url,
                                            meta_json,
                                            now,
                                            cap_id
                                        ],
                                    )?;
                                    project_dirty = true;
                                    summary.updated += 1;
                                }
                            }
                        }
                        _ => {
                            if content_changed {
                                tx.execute(
                                    "UPDATE capsules
                                     SET from_user=?1, reporter_open_id=?2, reporter_name=?3,
                                         title=?4, body=?5, source_url=?6, source_meta_json=?7
                                     WHERE id=?8",
                                    params![
                                        next_from_user,
                                        effective_rep_oid,
                                        next_rep_name,
                                        item.title,
                                        item.body,
                                        item.source_url,
                                        meta_json,
                                        cap_id
                                    ],
                                )?;
                                summary.updated += 1;
                            }
                        }
                    }
                }
                summary.last_capsule_id = Some(cap_id);
                summary.last_capsule_no = Some(cap_no);
            }
        }
        // 自动类别：标题前缀优先，其次按子表名识别（如 Bug 子表 -> bug、需求子表 -> requirement），最后回退绑定表用途；已有类别不覆盖
        let subtable_category = item
            .table_name
            .as_deref()
            .and_then(|tname| match infer_subtable_kind(tname, FeishuDocKind::Doc) {
                FeishuDocKind::Buglist => Some("bug"),
                FeishuDocKind::Requirement => Some("requirement"),
                FeishuDocKind::Doc => None,
            });
        if let Some(category) = capsule_category::from_title(&item.title)
            .or(subtable_category)
            .or(binding_category)
        {
            tx.execute(
                "UPDATE capsules SET category=?1 WHERE project_id=?2 AND source_ref=?3 AND category IS NULL",
                params![category, project_id, item.source_ref],
            )?;
        }
    }

    tx.commit()?;
    drop(conn);

    for (uid, seq) in user_notifications {
        hub.stream.notify_user_event(&uid, seq);
    }
    if project_dirty {
        hub.stream
            .notify_projects(vec![project_id.to_string()], "capsules.updated", "feishu-sync");
    }

    Ok(summary)
}

// ---------------------------------------------------------------- 可选回写飞书多维表

const COMMENT_OUTBOX_TABLE_PREFIX: &str = "__comment__:";

enum WritebackTarget {
    BitableRecord {
        app_token: String,
        table_id: String,
        record_id: String,
        intake_config: IntakeFieldConfig,
    },
    DriveComment {
        file_token: String,
        file_type: String,
        comment_id: String,
    },
}

fn binding_comment_file_type(binding: &BindingRecord, file_token: &str) -> Option<&'static str> {
    let raw = match binding.doc_type.as_str() {
        "bitable" => "bitable",
        "sheet" => "sheet",
        "docx" => "docx",
        "wiki" => "docx",
        other => other,
    };
    normalize_drive_comment_file_type(raw, file_token, Some(&binding.doc_url))
}

fn resolve_writeback_target(
    db: &Connection,
    source_meta: &Value,
    source_ref: Option<&str>,
) -> rusqlite::Result<Option<WritebackTarget>> {
    let binding_id = source_meta.get("binding_id").and_then(Value::as_str).unwrap_or("");
    if binding_id.is_empty() {
        return Ok(None);
    }
    let Some(binding) = load_binding(db, binding_id)? else {
        return Ok(None);
    };
    let meta_writeback = source_meta
        .get("writeback_enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !binding.writeback_enabled && !meta_writeback {
        return Ok(None);
    }
    let app_token = source_meta
        .get("app_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(&binding.doc_token)
        .to_string();
    let table_id = source_meta.get("table_id").and_then(Value::as_str).unwrap_or("");
    let record_id = source_meta.get("record_id").and_then(Value::as_str).unwrap_or("");
    if !table_id.is_empty() && !record_id.is_empty() {
        let intake_config = if !binding.table_id.is_empty() && table_id != binding.table_id {
            IntakeFieldConfig::default()
        } else {
            binding.intake_config
        };
        return Ok(Some(WritebackTarget::BitableRecord {
            app_token,
            table_id: table_id.to_string(),
            record_id: record_id.to_string(),
            intake_config,
        }));
    }
    let comment_id = source_meta
        .get("comment_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            source_ref
                .and_then(|r| r.split_once(":comment:"))
                .map(|(_, cid)| cid)
                .filter(|s| !s.is_empty())
        });
    if let Some(cid) = comment_id {
        let resolved_token = source_meta
            .get("app_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        // Wiki 绑定若未记录解析后的底层 obj_token，绝不将 wiki node_token 直接传给评论接口（会报 99992402）
        if binding.doc_type == "wiki" && resolved_token.is_none() {
            return Ok(None);
        }
        let ft = source_meta
            .get("file_type")
            .and_then(Value::as_str)
            .and_then(|raw| normalize_drive_comment_file_type(raw, &app_token, Some(&binding.doc_url)))
            .or_else(|| binding_comment_file_type(&binding, &app_token));
        let Some(file_type) = ft else {
            return Ok(None);
        };
        return Ok(Some(WritebackTarget::DriveComment {
            file_token: app_token,
            file_type: file_type.to_string(),
            comment_id: cid.to_string(),
        }));
    }
    Ok(None)
}

/// 认领池项或接手定向胶囊后按开关回写飞书多维表（负责人 + 状态「处理中」），绝不阻塞或回滚本地操作。
pub async fn maybe_writeback_claim(
    hub: &Hub,
    capsule_id: &str,
    source_meta: &Value,
    claimer_uid: &str,
    claimer_name: &str,
) -> Value {
    let api = hub.feishu_api();
    maybe_writeback_claim_with_api(hub, api.as_ref(), capsule_id, source_meta, claimer_uid, claimer_name).await
}

pub(crate) async fn maybe_writeback_claim_with_api(
    hub: &Hub,
    api: Option<&FeishuBotApi>,
    capsule_id: &str,
    source_meta: &Value,
    claimer_uid: &str,
    claimer_name: &str,
) -> Value {
    let (target, claimer_open_id, effective_claimer_name) = {
        let db = hub.db();
        let source_ref: Option<String> = db
            .query_row("SELECT source_ref FROM capsules WHERE id=?1", [capsule_id], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
            .flatten();
        let target = resolve_writeback_target(&db, source_meta, source_ref.as_deref()).ok().flatten();
        let bound: Option<(String, String)> = db
            .query_row(
                "SELECT open_id, feishu_name FROM feishu_member_bindings WHERE user_id=?1",
                [claimer_uid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
        let (oid, fname) = match bound {
            Some((o, f)) => (Some(o), Some(f)),
            None => (None, None),
        };
        let best_name = [Some(claimer_name), fname.as_deref()]
            .into_iter()
            .flatten()
            .map(str::trim)
            .find(|s| !devpulse_feishu::parser::is_placeholder_feishu_name(s))
            .unwrap_or("")
            .to_string();
        (target, oid, best_name)
    };
    let Some(target) = target else {
        return json!({ "attempted": false });
    };
    let Some(api) = api else {
        return json!({ "attempted": false, "reason": "未配置飞书应用" });
    };

    let report = match target {
        WritebackTarget::BitableRecord {
            app_token,
            table_id,
            record_id,
            intake_config,
        } => {
            let res = perform_claim_writeback(
                api,
                &app_token,
                &table_id,
                &record_id,
                claimer_open_id.as_deref(),
                &effective_claimer_name,
                &intake_config,
            )
            .await;
            match res {
                Ok(outcome) => {
                    if let Some(ref updated_rec) = outcome.updated_record {
                        let observed = devpulse_feishu::parser::harvest_bitable_raw_feishu_names(std::slice::from_ref(
                            updated_rec,
                        ));
                        if !observed.is_empty() {
                            let healed = {
                                let db = hub.db();
                                crate::feishu::refresh_bound_feishu_names(&db, &observed, None, &[])
                            };
                            if healed > 0 {
                                hub.stream.notify_team("contacts.updated", "feishu-sync");
                            }
                        }
                    }
                    let mut obj = json!({
                        "attempted": true,
                        "ok": true,
                        "stage": "claim",
                        "assignee_written": outcome.assignee_written,
                        "at": now_ms(),
                    });
                    if let Some(ref field) = outcome.assignee_field {
                        obj["assignee_field"] = json!(field);
                    }
                    if let Some(ftype) = outcome.assignee_field_type {
                        obj["assignee_field_type"] = json!(ftype);
                    }
                    if let Some(ref raw_name) = outcome.feishu_raw_assignee_name {
                        obj["feishu_raw_assignee_name"] = json!(raw_name);
                    }
                    if let Some(ref rb) = outcome.readback_open_id {
                        obj["assignee_readback_open_id"] = json!(rb);
                    }
                    if outcome.assignee_written {
                        if !effective_claimer_name.is_empty() {
                            obj["assignee_name"] = json!(effective_claimer_name);
                        }
                        if let Some(ref oid) = claimer_open_id
                            && !oid.trim().is_empty()
                        {
                            obj["assignee_open_id"] = json!(oid.trim());
                        }
                    }
                    if outcome.assignee_skipped_unbound {
                        obj["assignee_skipped"] = json!("unbound");
                    }
                    obj
                }
                Err(msg) => json!({ "attempted": true, "ok": false, "stage": "claim", "error": msg, "at": now_ms() }),
            }
        }
        WritebackTarget::DriveComment {
            file_token,
            file_type,
            comment_id,
        } => {
            let payload = json!({ "assignee_name": claimer_name });
            match perform_comment_writeback(api, &file_token, &file_type, &comment_id, "claim", &payload).await {
                Ok(mode) => json!({
                    "attempted": true,
                    "ok": true,
                    "stage": "claim",
                    "target": "drive_comment",
                    "mode": mode.as_str(),
                    "at": now_ms(),
                }),
                Err(msg) => json!({ "attempted": true, "ok": false, "stage": "claim", "target": "drive_comment", "error": msg, "at": now_ms() }),
            }
        }
    };
    record_last_writeback(hub, capsule_id, &report);
    report
}

struct ClaimWritebackOutcome {
    assignee_written: bool,
    assignee_skipped_unbound: bool,
    assignee_field: Option<String>,
    assignee_field_type: Option<i64>,
    feishu_raw_assignee_name: Option<String>,
    /// 写入后从飞书表回读到的负责人 open_id（仅人员列）；与写入值一致才会有值
    readback_open_id: Option<String>,
    updated_record: Option<Value>,
}

fn extract_raw_assignee_from_record(rec: Option<&Value>, col: Option<&str>) -> Option<String> {
    let rec = rec?;
    let col = col?;
    let val = rec.get("fields")?.get(col)?;
    let text = devpulse_feishu::parser::extract_bitable_cell(val, &HashMap::new()).text;
    crate::feishu::clean_real_feishu_name(&text)
}

/// 回读核对不一致的错误前缀：不自动重试，避免反复覆盖他人刚改的负责人。
const READBACK_MISMATCH: &str = "回读核对不一致";

/// 写入人员列后回读原记录，确认单元格里的 open_id 与写入的完全一致，返回回读到的记录。
/// 必须用写入时的同一飞书应用回读：open_id 按应用隔离，其他应用（如 lark-cli）读到的值本来就不同。
pub(crate) async fn verify_person_readback(
    api: &FeishuBotApi,
    app_token: &str,
    table_id: &str,
    record_id: &str,
    col: &str,
    expected: &[String],
) -> Result<Value, String> {
    let want: BTreeSet<&str> = expected.iter().map(String::as_str).collect();
    let mut actual: Vec<String> = Vec::new();
    // 飞书写后读偶有延迟，短暂重读后仍不一致才判定失败
    for delay_ms in [0u64, 300, 900] {
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        let rec = api
            .get_bitable_record(app_token, table_id, record_id)
            .await
            .map_err(|e| format!("飞书已接受写入，但回读「{col}」失败，无法确认结果：{e}"))?;
        actual = rec
            .get("fields")
            .and_then(|f| f.get(col))
            .map(|v| devpulse_feishu::parser::extract_bitable_cell(v, &HashMap::new()).person_open_ids)
            .unwrap_or_default();
        if actual.iter().map(String::as_str).collect::<BTreeSet<_>>() == want {
            return Ok(rec);
        }
    }
    let show = |ids: &[String]| {
        if ids.is_empty() {
            "空".to_string()
        } else {
            ids.iter().map(|i| format!("…{}", crate::feishu::open_id_tail(i).unwrap_or_else(|| i.clone()))).collect::<Vec<_>>().join("、")
        }
    };
    Err(format!(
        "{READBACK_MISMATCH}：「{col}」写入的账号为 {}，飞书表实际为 {}",
        show(expected),
        show(&actual)
    ))
}

async fn perform_claim_writeback(
    api: &FeishuBotApi,
    app_token: &str,
    table_id: &str,
    record_id: &str,
    claimer_open_id: Option<&str>,
    claimer_name: &str,
    intake_config: &IntakeFieldConfig,
) -> Result<ClaimWritebackOutcome, String> {
    let fields_def = api
        .list_bitable_fields(app_token, table_id)
        .await
        .map_err(|e| format!("读取多维表字段失败：{e}"))?;
    let hint = BitableSchemaHint::from_fields(&fields_def);
    let mut patch = Map::new();
    let mut assignee_written = false;
    let mut assignee_skipped_unbound = false;
    let mut assignee_field: Option<String> = None;
    let mut assignee_field_type: Option<i64> = None;
    let claimer_open_id = claimer_open_id.map(str::trim).filter(|s| !s.is_empty());
    if let Some((ref col, ftype)) = hint.resolve_assignee_field(intake_config.field_mapping.assignee.as_deref()) {
        assignee_field = Some(col.clone());
        assignee_field_type = Some(ftype);
        if ftype == 11 {
            if let Some(oid) = claimer_open_id {
                patch.insert(col.clone(), json!([{ "id": oid }]));
                assignee_written = true;
            } else {
                assignee_skipped_unbound = true;
            }
        } else if !devpulse_feishu::parser::is_placeholder_feishu_name(claimer_name) {
            let trimmed_name = claimer_name.trim();
            if ftype == 3 || ftype == 4 {
                let target_opt = hint
                    .find_field(col)
                    .and_then(|f| {
                        f.options
                            .iter()
                            .find(|o| o.name.trim().eq_ignore_ascii_case(trimmed_name))
                            .map(|o| o.name.clone())
                    })
                    .unwrap_or_else(|| trimmed_name.to_string());
                if let Some(field_meta) = hint.find_field(col)
                    && !field_meta.options.iter().any(|o| o.name.trim().eq_ignore_ascii_case(&target_opt))
                {
                    let _ = api.add_bitable_field_option(app_token, table_id, field_meta, &target_opt).await;
                }
                if let Some(val) = build_bitable_field_value(ftype, &target_opt) {
                    patch.insert(col.clone(), val);
                    assignee_written = true;
                }
            } else {
                patch.insert(col.clone(), json!(trimmed_name));
                assignee_written = true;
            }
        } else {
            assignee_skipped_unbound = true;
        }
    }
    let mut select_cols: Vec<String> = Vec::new();
    if let Some(ref col) = hint.status_field {
        let status_val = hint.resolve_status_value("claim");
        patch.insert(col.clone(), json!(status_val));
        select_cols.push(col.clone());
    }
    if let Some((gcol, gval)) = resolve_status_group_transition(&hint, intake_config, "claim") {
        patch.insert(gcol.clone(), gval);
        if !select_cols.contains(&gcol) {
            select_cols.push(gcol);
        }
    }
    if patch.is_empty() {
        if assignee_skipped_unbound {
            return Err("未绑定团队飞书身份，无法回写多维表负责人（请先在设置或团队页绑定本人飞书）".into());
        }
        return Err("多维表缺少可回写的负责人/状态列".into());
    }
    let mut updated_record = match api
        .update_bitable_record_with_response(app_token, table_id, record_id, Value::Object(patch.clone()))
        .await
    {
        Ok(rec) => rec,
        Err(e) if !select_cols.is_empty() && patch.len() > select_cols.len() => {
            // 单选列被受限表拒收时剥离状态/分组单选列仅回写负责人
            for col in &select_cols {
                patch.remove(col.as_str());
            }
            api.update_bitable_record_with_response(app_token, table_id, record_id, Value::Object(patch))
                .await
                .map_err(|e2| format!("回写多维表失败：{e}（降级重试亦失败：{e2}）"))?
        }
        Err(e) => return Err(format!("回写多维表失败：{e}")),
    };
    // 飞书返回成功不等于负责人写对：人员列必须回读到同一 open_id 才算成功
    let mut readback_open_id = None;
    if assignee_written
        && assignee_field_type == Some(11)
        && let (Some(col), Some(oid)) = (assignee_field.as_deref(), claimer_open_id)
    {
        let rec = verify_person_readback(api, app_token, table_id, record_id, col, &[oid.to_string()]).await?;
        updated_record = Some(rec);
        readback_open_id = Some(oid.to_string());
    }
    let feishu_raw_assignee_name =
        extract_raw_assignee_from_record(updated_record.as_ref(), assignee_field.as_deref());
    Ok(ClaimWritebackOutcome {
        assignee_written,
        assignee_skipped_unbound,
        assignee_field,
        assignee_field_type,
        feishu_raw_assignee_name,
        readback_open_id,
        updated_record,
    })
}

/// 胶囊标记 `done` 后按开关回写飞书多维表（状态「待验收」+ 可选解决说明）。
pub async fn maybe_writeback_done(
    hub: &Hub,
    capsule_id: &str,
    source_meta: &Value,
    note: Option<&str>,
) -> Value {
    let api = hub.feishu_api();
    maybe_writeback_done_with_api(hub, api.as_ref(), capsule_id, source_meta, note).await
}

pub(crate) async fn maybe_writeback_done_with_api(
    hub: &Hub,
    api: Option<&FeishuBotApi>,
    capsule_id: &str,
    source_meta: &Value,
    note: Option<&str>,
) -> Value {
    let target = {
        let db = hub.db();
        let source_ref: Option<String> = db
            .query_row("SELECT source_ref FROM capsules WHERE id=?1", [capsule_id], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
            .flatten();
        resolve_writeback_target(&db, source_meta, source_ref.as_deref()).ok().flatten()
    };
    let Some(target) = target else {
        return json!({ "attempted": false });
    };
    let Some(api) = api else {
        return json!({ "attempted": false, "reason": "未配置飞书应用" });
    };

    let report = match target {
        WritebackTarget::BitableRecord {
            app_token,
            table_id,
            record_id,
            intake_config,
        } => {
            let res = perform_done_writeback(api, &app_token, &table_id, &record_id, note, &intake_config).await;
            match res {
                Ok(()) => json!({ "attempted": true, "ok": true, "stage": "done", "at": now_ms() }),
                Err(msg) => json!({ "attempted": true, "ok": false, "stage": "done", "error": msg, "at": now_ms() }),
            }
        }
        WritebackTarget::DriveComment {
            file_token,
            file_type,
            comment_id,
        } => {
            let payload = json!({ "note": note });
            match perform_comment_writeback(api, &file_token, &file_type, &comment_id, "done", &payload).await {
                Ok(mode) => json!({ "attempted": true, "ok": true, "stage": "done", "target": "drive_comment", "mode": mode.as_str(), "at": now_ms() }),
                Err(msg) => json!({ "attempted": true, "ok": false, "stage": "done", "target": "drive_comment", "error": msg, "at": now_ms() }),
            }
        }
    };
    record_last_writeback(hub, capsule_id, &report);
    report
}

async fn perform_done_writeback(
    api: &FeishuBotApi,
    app_token: &str,
    table_id: &str,
    record_id: &str,
    note: Option<&str>,
    intake_config: &IntakeFieldConfig,
) -> Result<(), String> {
    let fields_def = api
        .list_bitable_fields(app_token, table_id)
        .await
        .map_err(|e| format!("读取多维表字段失败：{e}"))?;
    let hint = BitableSchemaHint::from_fields(&fields_def);
    let mut patch = Map::new();
    let mut select_cols: Vec<String> = Vec::new();
    if let Some(ref col) = hint.status_field {
        patch.insert(col.clone(), json!(hint.resolve_status_value("done")));
        select_cols.push(col.clone());
    }
    if let Some((gcol, gval)) = resolve_status_group_transition(&hint, intake_config, "done") {
        patch.insert(gcol.clone(), gval);
        if !select_cols.contains(&gcol) {
            select_cols.push(gcol);
        }
    }
    if let Some(n) = note.map(str::trim).filter(|s| !s.is_empty())
        && let Some(col) = hint.note_field
    {
        patch.insert(col, json!(n));
    }
    if patch.is_empty() {
        return Err("多维表缺少可回写的状态/备注列".into());
    }
    match api
        .update_bitable_record(app_token, table_id, record_id, Value::Object(patch.clone()))
        .await
    {
        Ok(()) => Ok(()),
        Err(e) if !select_cols.is_empty() && patch.len() > select_cols.len() => {
            for col in &select_cols {
                patch.remove(col.as_str());
            }
            api.update_bitable_record(app_token, table_id, record_id, Value::Object(patch))
                .await
                .map_err(|e2| format!("回写多维表完成状态失败：{e}（降级重试亦失败：{e2}）"))
        }
        Err(e) => Err(format!("回写多维表完成状态失败：{e}")),
    }
}

// ---------------------------------------------------------------- F3: 多维表全周期异步回写 Outbox

/// 临时失败的重试间隔；用完后按最后一档（每小时）继续。
const OUTBOX_BACKOFF_MS: [i64; 6] = [5_000, 20_000, 60_000, 5 * 60_000, 15 * 60_000, 3_600_000];
/// 持续失败超过该时长后转为「待处理」，不再自动重试。
const OUTBOX_GIVE_UP_MS: i64 = 72 * 3_600_000;
const OUTBOX_LEASE_MS: i64 = 30_000;
const SUPPLEMENT_MAX_BYTES: usize = 8 * 1024;

/// 是否为重试也不会成功的错误：缺权限、表/记录/字段不存在、字段类型或选项不符等。
/// 降级重试也失败时以最后一次的原因为准。网络、限流、服务端错误、凭据失效（修好凭据即可恢复）都算临时错误。
fn is_permanent_writeback_error(msg: &str) -> bool {
    let last = msg.rsplit("降级重试亦失败：").next().unwrap_or(msg);
    if last.contains("限流") {
        return false;
    }
    if ["权限不足", "缺少可回写的", "未知回写阶段", READBACK_MISMATCH].iter().any(|k| last.contains(k)) {
        return true;
    }
    last.split("code ").skip(1).any(|s| {
        let digits: String = s.chars().take_while(char::is_ascii_digit).collect();
        matches!(digits.parse::<i64>(), Ok(1_254_000..=1_254_289 | 1_254_301..=1_254_306 | 91_402))
    })
}

/// 手动重试某胶囊的全部未完成回写，返回重新排队的条数。
pub(crate) fn requeue_writebacks(db: &Connection, capsule_id: &str) -> rusqlite::Result<usize> {
    let now = now_ms();
    db.execute(
        "UPDATE bitable_writeback_outbox
         SET blocked_at=NULL, attempts=0, next_retry_at=?1, lease_until=0, created_at=MAX(created_at, ?1), updated_at=?1
         WHERE capsule_id=?2",
        params![now, capsule_id],
    )
}

pub(crate) fn parse_outbox_backoff_ms(raw: Option<&str>) -> Vec<i64> {
    if let Some(s) = raw {
        let parsed: Vec<i64> = s
            .split(',')
            .filter_map(|part| part.trim().parse::<i64>().ok())
            .filter(|&v| v >= 20)
            .take(8)
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    OUTBOX_BACKOFF_MS.to_vec()
}

fn outbox_backoff_ms() -> Vec<i64> {
    parse_outbox_backoff_ms(
        crate::env_dual("MIAOMO_FEISHU_OUTBOX_BACKOFF_MS", "DEVPULSE_FEISHU_OUTBOX_BACKOFF_MS")
            .as_deref(),
    )
}

fn outbox_lease_ms() -> i64 {
    crate::env_dual("MIAOMO_FEISHU_OUTBOX_LEASE_MS", "DEVPULSE_FEISHU_OUTBOX_LEASE_MS")
        .and_then(|s| s.trim().parse::<i64>().ok())
        .map(|v| v.clamp(200, 300_000))
        .unwrap_or(OUTBOX_LEASE_MS)
}

fn outbox_tick_duration() -> Duration {
    let ms = crate::env_dual("MIAOMO_FEISHU_OUTBOX_TICK_MS", "DEVPULSE_FEISHU_OUTBOX_TICK_MS")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|v| v.clamp(50, 60_000))
        .unwrap_or(5_000);
    Duration::from_millis(ms)
}

/// 在事务内把多维表状态回写意图入队 `bitable_writeback_outbox`（状态跃迁类自动覆盖旧未发项，supplement 追加保留）。
pub(crate) fn enqueue_writeback_in_tx(
    tx: &rusqlite::Transaction<'_>,
    capsule_id: &str,
    stage: &str,
    payload: Value,
) -> rusqlite::Result<bool> {
    enqueue_writeback_in_tx_with_lease(tx, capsule_id, stage, payload, 0)
}

/// 同 `enqueue_writeback_in_tx`，允许调用方在同步先行回写期间持有一段租约，避免后台 worker 并发双发。
pub(crate) fn enqueue_writeback_in_tx_with_lease(
    tx: &rusqlite::Transaction<'_>,
    capsule_id: &str,
    stage: &str,
    payload: Value,
    initial_lease_ms: i64,
) -> rusqlite::Result<bool> {
    // 子任务没有自己的飞书记录：统一转为父胶囊汇总，由后台整体回写
    if let Some(parent) = crate::collab::parent_of(tx, capsule_id)? {
        if stage == "supplement" {
            let role: String = tx.query_row("SELECT COALESCE(role_label,title) FROM capsules WHERE id=?1", [capsule_id], |r| r.get(0))?;
            let mut payload = payload;
            payload["text"] = json!(format!("{role}：{}", payload["text"].as_str().unwrap_or_default()));
            return enqueue_writeback_in_tx(tx, &parent, stage, payload);
        }
        crate::collab::after_subtask_change(tx, &parent)?;
        return Ok(true);
    }
    let row: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT source_ref, source_meta_json FROM capsules WHERE id=?1",
            [capsule_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((source_ref_opt, meta_raw)) = row else {
        return Ok(false);
    };
    let mut source_meta: Value = meta_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or(Value::Null);
    let Some(target) = resolve_writeback_target(tx, &source_meta, source_ref_opt.as_deref())? else {
        return Ok(false);
    };
    let mut payload = payload;
    // #H-10 保护：认领前若飞书原表已有外部存量负责人/状态，记录 pre_claim_snapshot；
    // 释放回池时自动恢复认领前的原负责人与原状态，绝不误抹业务原表数据。
    if matches!(target, WritebackTarget::BitableRecord { .. })
        && let Some(meta_obj) = source_meta.as_object_mut()
    {
        if stage == "claim" && !meta_obj.contains_key("pre_claim_snapshot") {
            let prev_oids: Vec<String> = meta_obj
                .get("assignee_open_ids")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            let prev_name = meta_obj
                .get("assignee_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !devpulse_feishu::parser::is_placeholder_feishu_name(s))
                .map(str::to_string);
            let prev_status = meta_obj
                .get("feishu_status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let claimer_oid = payload
                .get("assignee_open_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let claimer_name = payload
                .get("assignee_name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let prev_unbound = meta_obj
                .get("assignee_unbound")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let has_external_prev = prev_unbound
                || (!prev_oids.is_empty() && !prev_oids.iter().any(|o| o == claimer_oid))
                || (prev_oids.is_empty()
                    && prev_name.as_deref().is_some_and(|n| n != claimer_name));
            if has_external_prev {
                meta_obj.insert(
                    "pre_claim_snapshot".into(),
                    json!({
                        "assignee_open_ids": prev_oids,
                        "assignee_name": prev_name,
                        "feishu_status": prev_status,
                    }),
                );
                if let Ok(encoded) = serde_json::to_string(&Value::Object(meta_obj.clone())) {
                    let _ = tx.execute(
                        "UPDATE capsules SET source_meta_json=?1 WHERE id=?2",
                        params![encoded, capsule_id],
                    );
                }
            }
        } else if stage == "release" {
            let snap = meta_obj.remove("pre_claim_snapshot").unwrap_or(Value::Null);
            reset_released_snapshot_in_tx(tx, capsule_id, meta_obj, &snap)?;
            if let Some(pobj) = payload.as_object_mut() {
                if let Some(oids) = snap.get("assignee_open_ids").and_then(Value::as_array)
                    && !oids.is_empty()
                {
                    pobj.insert("restore_assignee_open_ids".into(), Value::Array(oids.clone()));
                }
                if let Some(name) = snap.get("assignee_name").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    pobj.insert("restore_assignee_name".into(), json!(name));
                }
                if let Some(st) = snap.get("feishu_status").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    pobj.insert("restore_status".into(), json!(st));
                }
            }
            if let Ok(encoded) = serde_json::to_string(&Value::Object(meta_obj.clone())) {
                let _ = tx.execute(
                    "UPDATE capsules SET source_meta_json=?1 WHERE id=?2",
                    params![encoded, capsule_id],
                );
            }
        }
    }
    let (outbox_app_token, outbox_table_id, outbox_record_id, default_source_ref, intake_cfg_opt) = match target {
        WritebackTarget::BitableRecord {
            app_token,
            table_id,
            record_id,
            intake_config,
        } => {
            let def_ref = format!("{app_token}:{table_id}:{record_id}");
            let cfg_opt = (!intake_config.is_default()).then_some(intake_config);
            (app_token, table_id, record_id, def_ref, cfg_opt)
        }
        WritebackTarget::DriveComment {
            file_token,
            file_type,
            comment_id,
        } => {
            let def_ref = format!("{file_token}:comment:{comment_id}");
            (
                file_token,
                format!("{COMMENT_OUTBOX_TABLE_PREFIX}{file_type}"),
                comment_id,
                def_ref,
                None,
            )
        }
    };
    let source_ref = source_ref_opt
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_source_ref);
    let now = now_ms();

    // 同一胶囊的未发送状态跃迁（claim / release / done / cancel）以最新意图覆盖旧未发项，防止连续操作抖动
    if matches!(stage, "claim" | "release" | "done" | "cancel") {
        tx.execute(
            "DELETE FROM bitable_writeback_outbox
             WHERE capsule_id=?1 AND stage IN ('claim','release','done','cancel')",
            [capsule_id],
        )?;
    }

    if stage == crate::collab::SYNC_STAGE {
        tx.execute("DELETE FROM bitable_writeback_outbox WHERE capsule_id=?1 AND stage=?2", params![capsule_id, stage])?;
    }

    let id = new_id();
    if let Some(intake_config) = intake_cfg_opt
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("intake_config".into(), json!(intake_config));
    }
    let payload_str = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
    let lease_until = if initial_lease_ms > 0 {
        now + initial_lease_ms
    } else {
        0
    };
    tx.execute(
        "INSERT INTO bitable_writeback_outbox
         (id, capsule_id, source_ref, app_token, table_id, record_id, stage, payload_json,
          attempts, next_retry_at, lease_until, created_at, updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,0,?9,?10,?9,?9)",
        params![
            id,
            capsule_id,
            source_ref,
            outbox_app_token,
            outbox_table_id,
            outbox_record_id,
            stage,
            payload_str,
            now,
            lease_until
        ],
    )?;
    Ok(true)
}

/// 释放回池时清掉胶囊里属于前认领人的负责人与状态快照（有认领前快照则恢复为原值）。
/// 不清理的话，待认领卡正文会继续显示前认领人；下一位成员在同步前认领再释放时，
/// 前认领人还会被误当成「认领前的外部负责人」写回飞书原表。
fn reset_released_snapshot_in_tx(
    tx: &Connection,
    capsule_id: &str,
    meta: &mut Map<String, Value>,
    snap: &Value,
) -> rusqlite::Result<()> {
    let text = |k: &str| snap.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let (name, status) = (text("assignee_name"), text("feishu_status"));
    for k in [
        "assignee_name",
        "assignee_open_ids",
        "assignee_unbound",
        "assignee_mismatch",
        "assignee_sync_pending",
        "assignee_skipped",
        "feishu_assignee_name",
        "feishu_assignee_user_id",
        "feishu_assignee_open_id",
        "feishu_raw_assignee_name",
        "feishu_account_mismatch",
        "feishu_account_name",
        "feishu_account_collision_user",
        "feishu_name_missing",
        "feishu_status",
    ] {
        meta.remove(k);
    }
    // 群提单指定的处理人随释放作废；保留空键，同步仍靠它识别这是群提单胶囊
    for k in ["intended_assignee_open_id", "intended_assignee_name"] {
        if let Some(v) = meta.get_mut(k) {
            *v = Value::Null;
        }
    }
    let oids = snap.get("assignee_open_ids").and_then(Value::as_array).filter(|a| !a.is_empty());
    if let Some(oids) = oids {
        meta.insert("assignee_open_ids".into(), json!(oids));
    }
    if let Some(n) = name {
        meta.insert("assignee_name".into(), json!(n));
    }
    if oids.is_some() || name.is_some() {
        meta.insert("assignee_unbound".into(), json!(true));
    }
    if let Some(s) = status {
        meta.insert("feishu_status".into(), json!(s));
    }
    let body: String = tx.query_row("SELECT body FROM capsules WHERE id=?1", [capsule_id], |r| r.get(0))?;
    let assignee_field = meta.get("assignee_field").and_then(Value::as_str);
    let refreshed = released_body(&body, assignee_field, name, status);
    if refreshed != body {
        tx.execute("UPDATE capsules SET body=?1 WHERE id=?2", params![refreshed, capsule_id])?;
    }
    Ok(())
}

/// 只处理正文末尾由同步生成的「- 列名：值」段落，不改动用户写的描述。
fn released_body(body: &str, assignee_field: Option<&str>, name: Option<&str>, status: Option<&str>) -> String {
    let lines: Vec<&str> = body.lines().collect();
    let column = |l: &str| l.strip_prefix("- ").and_then(|r| r.split_once('：')).map(|(k, _)| k.trim().to_string());
    let start = lines.iter().rposition(|l| column(l).is_none()).map_or(0, |i| i + 1);
    let mut out: Vec<String> = lines[..start].iter().map(|l| l.to_string()).collect();
    for l in &lines[start..] {
        let col = column(l).unwrap_or_default();
        let is_assignee = match assignee_field {
            Some(f) => f == col,
            None => devpulse_feishu::parser::is_assignee_col_name(&col),
        };
        let is_status = ["状态", "进度", "status"].iter().any(|k| col.to_lowercase().contains(k));
        match (is_assignee, is_status) {
            (true, _) => out.extend(name.map(|n| format!("- {col}：{n}"))),
            (_, true) => out.extend(status.map(|s| format!("- {col}：{s}"))),
            _ => out.push(l.to_string()),
        }
    }
    out.join("\n").trim_end().to_string()
}

/// 同步先行回写失败后收敛对应的 Outbox 租约行：临时错误按首档退避等待自动重试，永久错误（如权限不足/记录不存在）转待处理（blocked）。
/// 返回 `true` 表示已进入退避自动重试队列，`false` 表示已转待处理（需人工修复后重试）。
pub(crate) fn finalize_sync_writeback_failure(
    hub: &Hub,
    capsule_id: &str,
    stage: &str,
    err_msg: &str,
) -> bool {
    let now = now_ms();
    let blocked = is_permanent_writeback_error(err_msg);
    let backoffs = outbox_backoff_ms();
    let next_retry_at = now + backoffs[0];
    let updated = hub
        .db()
        .execute(
            "UPDATE bitable_writeback_outbox
             SET attempts = MAX(attempts, 1),
                 next_retry_at = ?1,
                 lease_until = 0,
                 last_error = ?2,
                 updated_at = ?3,
                 blocked_at = ?4
             WHERE capsule_id = ?5 AND stage = ?6",
            params![
                next_retry_at,
                err_msg,
                now,
                blocked.then_some(now),
                capsule_id,
                stage
            ],
        )
        .unwrap_or(0);
    if updated > 0 {
        let report = json!({
            "state": if blocked { "blocked" } else { "retrying" },
            "next_retry_at": (!blocked).then_some(next_retry_at),
            "attempted": true,
            "ok": false,
            "stage": stage,
            "attempts": 1,
            "error": err_msg,
            "at": now,
        });
        record_last_writeback(hub, capsule_id, &report);
    }
    !blocked
}

async fn perform_release_writeback(
    api: &FeishuBotApi,
    app_token: &str,
    table_id: &str,
    record_id: &str,
    payload: &Value,
    intake_config: &IntakeFieldConfig,
) -> Result<Option<String>, String> {
    let fields_def = api
        .list_bitable_fields(app_token, table_id)
        .await
        .map_err(|e| format!("读取多维表字段失败：{e}"))?;
    let hint = BitableSchemaHint::from_fields(&fields_def);
    let restore_oids: Vec<String> = payload
        .get("restore_assignee_open_ids")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let restore_name = payload
        .get("restore_assignee_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !devpulse_feishu::parser::is_placeholder_feishu_name(s))
        .map(str::to_string);
    let restore_status = payload
        .get("restore_status")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let restoring_external = !restore_oids.is_empty() || restore_name.is_some();

    let mut patch = Map::new();
    let mut person_col: Option<String> = None;
    if let Some((ref col, ftype)) = hint.resolve_assignee_field(intake_config.field_mapping.assignee.as_deref()) {
        if ftype == 11 {
            if !restore_oids.is_empty() || !restoring_external {
                person_col = Some(col.clone());
            }
            if !restore_oids.is_empty() {
                let people: Vec<Value> = restore_oids.iter().map(|id| json!({ "id": id })).collect();
                patch.insert(col.clone(), Value::Array(people));
            } else if !restoring_external {
                patch.insert(col.clone(), json!([]));
            }
        } else if let Some(ref name) = restore_name {
            patch.insert(col.clone(), json!(name));
        } else if !restoring_external {
            patch.insert(col.clone(), json!(""));
        }
    }
    let mut select_cols: Vec<String> = Vec::new();
    let mut status_written: Option<String> = None;
    if let Some(ref col) = hint.status_field {
        let st_val = if restoring_external {
            restore_status.clone().unwrap_or_else(|| hint.resolve_status_value("release"))
        } else {
            hint.resolve_status_value("release")
        };
        status_written = Some(st_val.clone());
        patch.insert(col.clone(), json!(st_val));
        select_cols.push(col.clone());
    }
    if !restoring_external
        && let Some((gcol, gval)) = resolve_status_group_transition(&hint, intake_config, "release")
    {
        patch.insert(gcol.clone(), gval);
        if !select_cols.contains(&gcol) {
            select_cols.push(gcol);
        }
    }
    if patch.is_empty() {
        return Ok(status_written);
    }
    let status_written = match api
        .update_bitable_record(app_token, table_id, record_id, Value::Object(patch.clone()))
        .await
    {
        Ok(()) => status_written,
        Err(e) if !select_cols.is_empty() && patch.len() > select_cols.len() => {
            for col in &select_cols {
                patch.remove(col.as_str());
            }
            api.update_bitable_record(app_token, table_id, record_id, Value::Object(patch))
                .await
                .map_err(|e2| format!("回写释放退池失败：{e}（降级重试亦失败：{e2}）"))?;
            None
        }
        Err(e) => return Err(format!("回写释放退池失败：{e}")),
    };
    // 清空或恢复负责人同样以回读为准
    if let Some(col) = person_col {
        verify_person_readback(api, app_token, table_id, record_id, &col, &restore_oids).await?;
    }
    Ok(status_written)
}

struct CancelWritebackOutcome {
    status_written: Option<String>,
    group_written: Option<String>,
    note_written: bool,
    desc_marked: bool,
    degraded: bool,
}

async fn append_desc_marker_for_cancel(
    api: &FeishuBotApi,
    app_token: &str,
    table_id: &str,
    record_id: &str,
    desc_col: &str,
    who: &str,
) -> Result<String, String> {
    let rec = api
        .get_bitable_record(app_token, table_id, record_id)
        .await
        .map_err(|e| format!("读取多维表原记录失败：{e}"))?;
    let existing_desc = rec
        .pointer(&format!("/fields/{desc_col}"))
        .map(|v| devpulse_feishu::parser::extract_bitable_cell(v, &HashMap::new()).text)
        .unwrap_or_default();
    let line = format!("[已取消 · {who}] 该提单已在 DevPulse 取消");
    Ok(devpulse_feishu::parser::insert_supplement_preserving_marker(
        &existing_desc,
        &line,
        SUPPLEMENT_MAX_BYTES,
    ))
}

async fn perform_cancel_writeback(
    api: &FeishuBotApi,
    app_token: &str,
    table_id: &str,
    record_id: &str,
    actor_name: &str,
    intake_config: &IntakeFieldConfig,
) -> Result<CancelWritebackOutcome, String> {
    let fields_def = api
        .list_bitable_fields(app_token, table_id)
        .await
        .map_err(|e| format!("读取多维表字段失败：{e}"))?;
    let hint = BitableSchemaHint::from_fields(&fields_def);
    let who = if actor_name.trim().is_empty() { "操作人" } else { actor_name.trim() };
    let mut patch = Map::new();
    let mut select_cols: Vec<String> = Vec::new();
    let mut status_val_planned: Option<String> = None;
    let mut group_val_planned: Option<String> = None;
    let mut note_written = false;
    let mut desc_marked = false;

    if let Some(ref col) = hint.status_field {
        let st_val = hint.resolve_status_value("cancel");
        patch.insert(col.clone(), json!(st_val));
        status_val_planned = Some(st_val);
        select_cols.push(col.clone());
    }
    if let Some((gcol, gval)) = resolve_status_group_transition(&hint, intake_config, "cancel") {
        group_val_planned = gval.as_str().map(str::to_string).or_else(|| {
            gval.as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        patch.insert(gcol.clone(), gval);
        if !select_cols.contains(&gcol) {
            select_cols.push(gcol);
        }
    }
    if let Some(ref col) = hint.note_field {
        patch.insert(col.clone(), json!(format!("已取消（操作人：{who}）")));
        note_written = true;
    } else if (!hint.has_matching_status_option("cancel") || hint.status_field.is_none())
        && let Some(ref desc_col) = hint.desc_field
        && let Ok(updated_desc) =
            append_desc_marker_for_cancel(api, app_token, table_id, record_id, desc_col, who).await
    {
        patch.insert(desc_col.clone(), json!(updated_desc));
        desc_marked = true;
    }
    if patch.is_empty() {
        return Ok(CancelWritebackOutcome {
            status_written: None,
            group_written: None,
            note_written: false,
            desc_marked: false,
            degraded: false,
        });
    }
    match api
        .update_bitable_record(app_token, table_id, record_id, Value::Object(patch.clone()))
        .await
    {
        Ok(()) => Ok(CancelWritebackOutcome {
            status_written: status_val_planned,
            group_written: group_val_planned,
            note_written,
            desc_marked,
            degraded: false,
        }),
        Err(e) if !select_cols.is_empty() => {
            // 受限单选状态列不含「已取消」选项时，剥离被拒单选列并确保在备注列或描述列落盘终态取消留痕，绝不静默残留「开发中」
            for col in &select_cols {
                patch.remove(col.as_str());
            }
            if patch.is_empty()
                && let Some(ref desc_col) = hint.desc_field
                && let Ok(updated_desc) =
                    append_desc_marker_for_cancel(api, app_token, table_id, record_id, desc_col, who).await
            {
                patch.insert(desc_col.clone(), json!(updated_desc));
                desc_marked = true;
            }
            if patch.is_empty() {
                return Err(format!("回写取消状态失败：{e}"));
            }
            api.update_bitable_record(app_token, table_id, record_id, Value::Object(patch))
                .await
                .map_err(|e2| format!("回写取消状态失败：{e}（降级重试亦失败：{e2}）"))?;
            Ok(CancelWritebackOutcome {
                status_written: None,
                group_written: None,
                note_written,
                desc_marked,
                degraded: true,
            })
        }
        Err(e) => Err(format!("回写取消状态失败：{e}")),
    }
}

async fn perform_supplement_writeback(
    api: &FeishuBotApi,
    app_token: &str,
    table_id: &str,
    record_id: &str,
    actor_name: &str,
    text: &str,
) -> Result<(), String> {
    let fields_def = api
        .list_bitable_fields(app_token, table_id)
        .await
        .map_err(|e| format!("读取多维表字段失败：{e}"))?;
    let hint = BitableSchemaHint::from_fields(&fields_def);
    let Some(target_col) = hint.desc_field.or(hint.note_field) else {
        return Ok(());
    };
    let rec = api
        .get_bitable_record(app_token, table_id, record_id)
        .await
        .map_err(|e| format!("读取多维表原记录失败：{e}"))?;
    let existing_desc = rec
        .pointer(&format!("/fields/{target_col}"))
        .map(|v| devpulse_feishu::parser::extract_bitable_cell(v, &HashMap::new()).text)
        .unwrap_or_default();
    let who = if actor_name.trim().is_empty() { "成员" } else { actor_name.trim() };
    let line = format!("[补充 · {who}] {}", text.trim());
    let updated_desc = devpulse_feishu::parser::insert_supplement_preserving_marker(
        &existing_desc,
        &line,
        SUPPLEMENT_MAX_BYTES,
    );
    let mut patch = Map::new();
    patch.insert(target_col, json!(updated_desc));
    api.update_bitable_record(app_token, table_id, record_id, Value::Object(patch))
        .await
        .map_err(|e| format!("回写补充说明失败：{e}"))
}

async fn perform_comment_writeback(
    api: &FeishuBotApi,
    file_token: &str,
    file_type: &str,
    comment_id: &str,
    stage: &str,
    payload: &Value,
) -> Result<CommentWritebackMode, String> {
    let text = match stage {
        "claim" => {
            let who = payload.get("assignee_name").and_then(Value::as_str).unwrap_or("成员");
            format!("[DevPulse] {who} 已认领处理")
        }
        "release" => "[DevPulse] 已释放回待认领池".to_string(),
        "supplement" => {
            let who = payload.get("actor_name").and_then(Value::as_str).unwrap_or("成员");
            let body = payload.get("text").and_then(Value::as_str).unwrap_or("").trim();
            if body.is_empty() {
                return Ok(CommentWritebackMode::ThreadReply);
            }
            format!("[DevPulse · {who}] {body}")
        }
        "done" => {
            let note = payload
                .get("note")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match note {
                Some(n) => format!("[DevPulse] 已完成（待验收）：{n}"),
                None => "[DevPulse] 已完成（待验收）".to_string(),
            }
        }
        "cancel" => {
            let who = payload.get("actor_name").and_then(Value::as_str).unwrap_or("操作人");
            format!("[DevPulse] 已取消（操作人：{who}）")
        }
        other => return Err(format!("未知评论回写阶段：{other}")),
    };
    let mut superseded_bare_done_reply_id: Option<String> = None;
    if let Ok(existing_replies) = api
        .list_drive_comment_replies(file_token, file_type, comment_id)
        .await
        && !existing_replies.is_empty()
    {
        let empty_names = HashMap::new();
        let order = order_comment_reply_indices(&existing_replies);
        let ordered_texts: Vec<String> = order
            .iter()
            .map(|&i| extract_comment_reply_text(&existing_replies[i], &empty_names))
            .collect();
        let dup_positions = find_duplicate_devpulse_reply_indices(&ordered_texts);
        let dup_set: HashSet<usize> = dup_positions.iter().copied().collect();
        for pos in &dup_positions {
            let orig_idx = order[*pos];
            if let Some(rid) = existing_replies[orig_idx]
                .get("reply_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let _ = api
                    .delete_drive_comment_reply(file_token, file_type, comment_id, rid)
                    .await;
            }
        }
        let kept_pairs: Vec<(usize, String)> = ordered_texts
            .into_iter()
            .enumerate()
            .filter(|(pos, _)| !dup_set.contains(pos))
            .map(|(pos, t)| (order[pos], t))
            .collect();
        let kept_texts: Vec<String> = kept_pairs.iter().map(|(_, t)| t.clone()).collect();
        let (already_present, bare_done_pos) =
            inspect_comment_writeback_idempotency(&kept_texts, stage, &text);
        if already_present {
            if stage == "done" {
                let _ = api
                    .patch_drive_comment_solved(file_token, file_type, comment_id, true)
                    .await;
            }
            return Ok(CommentWritebackMode::ThreadReply);
        }
        if let Some(pos) = bare_done_pos {
            let orig_idx = kept_pairs[pos].0;
            superseded_bare_done_reply_id = existing_replies[orig_idx]
                .get("reply_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
    }

    let mode = api
        .reply_drive_comment(file_token, file_type, comment_id, &text)
        .await
        .map_err(|e| format!("回写飞书文档评论失败：{e}"))?;
    if mode == CommentWritebackMode::ThreadReply
        && let Some(old_bare_rid) = superseded_bare_done_reply_id
    {
        let _ = api
            .delete_drive_comment_reply(file_token, file_type, comment_id, &old_bare_rid)
            .await;
    }
    if stage == "done" {
        // 尽力把飞书原评论同步标记为已解决（官方 PATCH 接口，不因权限或状态阻断主回写）
        let _ = api
            .patch_drive_comment_solved(file_token, file_type, comment_id, true)
            .await;
    }
    Ok(mode)
}

/// 立即拉取并投递当前到期的 Outbox 回写任务（单次批处理，返回已处理条数；支持测试直接驱动）。
pub(crate) async fn drain_writeback_outbox_once(hub: &Hub, api: &FeishuBotApi) -> usize {
    #[allow(clippy::type_complexity)]
    let batch: Vec<(String, String, String, String, String, String, String, i64, i64)> = {
        let now = now_ms();
        let lease_until = now + outbox_lease_ms();
        let mut conn = hub.db();
        let res: rusqlite::Result<Vec<_>> = (|| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mut st = tx.prepare(
                "SELECT id, capsule_id, app_token, table_id, record_id, stage, payload_json, attempts, created_at
                 FROM bitable_writeback_outbox
                 WHERE blocked_at IS NULL AND next_retry_at <= ?1 AND lease_until <= ?1
                 ORDER BY created_at ASC
                 LIMIT 20",
            )?;
            let rows: Vec<_> = st
                .query_map([now], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, i64>(7)?,
                        r.get::<_, i64>(8)?,
                    ))
                })?
                .filter_map(Result::ok)
                .collect();
            drop(st);
            for (oid, ..) in &rows {
                tx.execute(
                    "UPDATE bitable_writeback_outbox SET lease_until=?1, updated_at=?2 WHERE id=?3",
                    params![lease_until, now, oid],
                )?;
            }
            tx.commit()?;
            Ok(rows)
        })();
        res.unwrap_or_default()
    };

    let processed = batch.len();
    for (oid, capsule_id, app_token, table_id, record_id, stage, payload_raw, attempts, created_at) in batch {
        let payload: Value = serde_json::from_str(&payload_raw).unwrap_or(Value::Null);
        let intake_config: IntakeFieldConfig = payload
            .get("intake_config")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let exec_res: Result<Value, String> = if let Some(file_type) = table_id.strip_prefix(COMMENT_OUTBOX_TABLE_PREFIX) {
            perform_comment_writeback(api, &app_token, file_type, &record_id, &stage, &payload)
                .await
                .map(|mode| {
                    json!({
                        "attempted": true,
                        "ok": true,
                        "stage": stage,
                        "target": "drive_comment",
                        "mode": mode.as_str(),
                        "comment_id": record_id,
                        "at": now_ms(),
                    })
                })
        } else {
            match stage.as_str() {
                "claim" => {
                    // 优先读取胶囊当前认领人的实时飞书绑定与显示名，确保成员补绑飞书后自动带上最新 open_id
                    let (live_oid, live_name): (Option<String>, Option<String>) = {
                        let db = hub.db();
                        db.query_row(
                            "SELECT b.open_id, u.display_name
                             FROM capsules c
                             JOIN users u ON u.id = c.to_user
                             LEFT JOIN feishu_member_bindings b ON b.user_id = u.id
                             WHERE c.id = ?1",
                            [&capsule_id],
                            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
                        )
                        .optional()
                        .ok()
                        .flatten()
                        .unwrap_or((None, None))
                    };
                    let payload_oid = payload
                        .get("assignee_open_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let claimer_oid_owned = live_oid
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or(payload_oid)
                        .map(str::to_string);
                    let claimer_name_owned = live_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !devpulse_feishu::parser::is_placeholder_feishu_name(s))
                        .or_else(|| {
                            payload
                                .get("assignee_name")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        })
                        .unwrap_or("成员")
                        .to_string();
                    let claimer_oid = claimer_oid_owned.as_deref();
                    let claimer_name = claimer_name_owned.as_str();
                    perform_claim_writeback(
                        api,
                        &app_token,
                        &table_id,
                        &record_id,
                        claimer_oid,
                        claimer_name,
                        &intake_config,
                    )
                        .await
                        .map(|o| {
                            if let Some(ref updated_rec) = o.updated_record {
                                let observed = devpulse_feishu::parser::harvest_bitable_raw_feishu_names(
                                    std::slice::from_ref(updated_rec),
                                );
                                if !observed.is_empty() {
                                    let healed = {
                                        let db = hub.db();
                                        crate::feishu::refresh_bound_feishu_names(&db, &observed, None, &[])
                                    };
                                    if healed > 0 {
                                        hub.stream.notify_team("contacts.updated", "feishu-sync");
                                    }
                                }
                            }
                            let mut rep = json!({
                                "attempted": true,
                                "ok": true,
                                "stage": "claim",
                                "assignee_written": o.assignee_written,
                                "at": now_ms(),
                            });
                            if let Some(ref field) = o.assignee_field {
                                rep["assignee_field"] = json!(field);
                            }
                            if let Some(ftype) = o.assignee_field_type {
                                rep["assignee_field_type"] = json!(ftype);
                            }
                            if let Some(ref raw_name) = o.feishu_raw_assignee_name {
                                rep["feishu_raw_assignee_name"] = json!(raw_name);
                            }
                            if let Some(ref rb) = o.readback_open_id {
                                rep["assignee_readback_open_id"] = json!(rb);
                            }
                            if o.assignee_written {
                                if !devpulse_feishu::parser::is_placeholder_feishu_name(claimer_name) {
                                    rep["assignee_name"] = json!(claimer_name.trim());
                                }
                                if let Some(oid) = claimer_oid {
                                    rep["assignee_open_id"] = json!(oid);
                                }
                            }
                            if o.assignee_skipped_unbound {
                                rep["assignee_skipped"] = json!("unbound");
                            }
                            rep
                        })
                }
                "release" => perform_release_writeback(api, &app_token, &table_id, &record_id, &payload, &intake_config)
                    .await
                    .map(|status_written| {
                        let mut rep = json!({"attempted": true, "ok": true, "stage": "release", "at": now_ms()});
                        if let Some(st) = status_written {
                            rep["status_written"] = json!(st);
                        }
                        if payload.get("restore_assignee_open_ids").is_some()
                            || payload.get("restore_assignee_name").is_some()
                        {
                            rep["restored_previous_assignee"] = json!(true);
                        }
                        rep
                    }),
                "supplement" => {
                    let actor_name = payload.get("actor_name").and_then(Value::as_str).unwrap_or("成员");
                    let text = payload.get("text").and_then(Value::as_str).unwrap_or("");
                    perform_supplement_writeback(api, &app_token, &table_id, &record_id, actor_name, text)
                        .await
                        .map(|()| json!({"attempted": true, "ok": true, "stage": "supplement", "at": now_ms()}))
                }
                "done" => {
                    let note = payload.get("note").and_then(Value::as_str);
                    perform_done_writeback(api, &app_token, &table_id, &record_id, note, &intake_config)
                        .await
                        .map(|()| json!({"attempted": true, "ok": true, "stage": "done", "at": now_ms()}))
                }
                "cancel" => {
                    let actor_name = payload.get("actor_name").and_then(Value::as_str).unwrap_or("操作人");
                    perform_cancel_writeback(api, &app_token, &table_id, &record_id, actor_name, &intake_config)
                        .await
                        .map(|o| {
                            json!({
                                "attempted": true,
                                "ok": true,
                                "stage": "cancel",
                                "actor_name": actor_name,
                                "status_written": o.status_written,
                                "group_written": o.group_written,
                                "note_written": o.note_written,
                                "desc_marked": o.desc_marked,
                                "degraded": o.degraded,
                                "at": now_ms(),
                            })
                        })
                }
                crate::collab::SYNC_STAGE => {
                    crate::collab::perform_sync(hub, api, (&app_token, &table_id, &record_id), &capsule_id, &intake_config).await
                }
                other => Err(format!("未知回写阶段：{other}")),
            }
        };

        match exec_res {
            Ok(report) => {
                let _ = hub.db().execute("DELETE FROM bitable_writeback_outbox WHERE id=?1", [&oid]);
                record_last_writeback(hub, &capsule_id, &report);
                // 断网恢复或 Hub 重启后经 Outbox 补写成功时，同步自愈原位飞书群卡片，防止多维表已推进但卡片停留在旧态
                if matches!(stage.as_str(), "claim" | "release" | "done" | "cancel") {
                    let cur_rev: Option<i64> = hub
                        .db()
                        .query_row(
                            "SELECT card_revision FROM feishu_capsule_cards WHERE capsule_id=?1",
                            [&capsule_id],
                            |r| r.get(0),
                        )
                        .optional()
                        .ok()
                        .flatten();
                    if let Some(rev) = cur_rev {
                        let _ = crate::feishu_bot::sync_capsule_card_now(hub, &capsule_id, rev).await;
                    }
                }
            }
            Err(err_msg) => {
                let next_attempts = attempts + 1;
                let now = now_ms();
                let blocked = is_permanent_writeback_error(&err_msg) || now - created_at >= OUTBOX_GIVE_UP_MS;
                let backoffs = outbox_backoff_ms();
                let step = (attempts.max(0) as usize).min(backoffs.len() - 1);
                let next_retry_at = now + backoffs[step];
                let kept = hub
                    .db()
                    .execute(
                        "UPDATE bitable_writeback_outbox
                         SET attempts=?1, next_retry_at=?2, lease_until=0, last_error=?3, updated_at=?4, blocked_at=?5
                         WHERE id=?6",
                        params![next_attempts, next_retry_at, err_msg, now, blocked.then_some(now), oid],
                    )
                    .unwrap_or(0);
                if kept == 0 {
                    // 发送期间已被更新的状态取代，不再把旧失败写回胶囊
                    continue;
                }
                let report = json!({
                    "state": if blocked { "blocked" } else { "retrying" },
                    "next_retry_at": (!blocked).then_some(next_retry_at),
                    "attempted": true,
                    "ok": false,
                    "stage": stage,
                    "attempts": next_attempts,
                    "error": err_msg,
                    "at": now,
                });
                record_last_writeback(hub, &capsule_id, &report);
            }
        }
    }
    processed
}

/// 启动后台 Outbox 异步回写协程（收到 notify 立即投递，并每 5 秒检查退避重试）。
pub fn spawn_writeback_worker(hub: Hub) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(outbox_tick_duration());
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = hub.writeback_notify.notified() => {},
                _ = tick.tick() => {},
            }
            let (closed, frozen) = {
                let db = hub.db();
                let closed: bool = db
                    .query_row("SELECT EXISTS(SELECT 1 FROM team_closure)", [], |r| r.get(0))
                    .unwrap_or(false);
                (closed, crate::migration::is_write_frozen(&db))
            };
            if closed {
                break;
            }
            if frozen {
                continue;
            }
            crate::collab::settle(&hub).await;
            let Some(api) = hub.feishu_api() else {
                continue;
            };
            while drain_writeback_outbox_once(&hub, &api).await > 0 {}
        }
    });
}

fn record_last_writeback(hub: &Hub, capsule_id: &str, report: &Value) {
    let notify_meta: Option<(String, i64)> = {
        let db = hub.db();
        let row: Option<(Option<String>, Option<String>, i64, Option<String>, Option<String>)> = db
            .query_row(
                "SELECT c.source_meta_json, c.project_id, c.no, c.to_user, u.display_name
                 FROM capsules c
                 LEFT JOIN users u ON u.id = c.to_user
                 WHERE c.id=?1",
                [capsule_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()
            .ok()
            .flatten();
        let Some((existing, project_id, cap_no, to_user_opt, to_display_opt)) = row else {
            return;
        };
        let mut obj = existing
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        obj.insert("last_writeback".into(), report.clone());
        if report.get("ok").and_then(Value::as_bool) == Some(true)
            && let Some(stage) = report.get("stage").and_then(Value::as_str)
        {
            let synced_status = match stage {
                "claim" => Some("进行中".to_string()),
                "release" => Some(
                    report
                        .get("status_written")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("待认领")
                        .to_string(),
                ),
                "done" => Some("待验收".to_string()),
                "cancel" => Some(
                    report
                        .get("status_written")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("已取消")
                        .to_string(),
                ),
                _ => None,
            };
            if let Some(st_label) = synced_status {
                obj.insert("feishu_status".into(), json!(st_label));
            }
            if stage == "claim" {
                if report.get("assignee_written").and_then(Value::as_bool) == Some(true) {
                    if let Some(an) = report
                        .get("assignee_name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !devpulse_feishu::parser::is_placeholder_feishu_name(s))
                    {
                        obj.insert("assignee_name".into(), json!(an));
                        obj.insert("assignee_unbound".into(), json!(false));
                    }
                    if let Some(field) = report.get("assignee_field").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        obj.insert("assignee_field".into(), json!(field));
                    }
                    if let Some(ftype) = report.get("assignee_field_type").and_then(Value::as_i64) {
                        obj.insert("assignee_field_type".into(), json!(ftype));
                    }
                    if let Some(aoid) = report
                        .get("assignee_open_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| s.starts_with("ou_"))
                    {
                        obj.insert("assignee_open_ids".into(), json!([aoid]));
                    }
                    for k in [
                        "assignee_mismatch",
                        "feishu_assignee_name",
                        "feishu_assignee_user_id",
                        "feishu_assignee_open_id",
                        "handover_notified_to",
                        "assignee_sync_pending",
                        "assignee_skipped",
                    ] {
                        obj.remove(k);
                    }
                    if let (Some(uid), Some(hub_name)) = (to_user_opt.as_deref(), to_display_opt.as_deref()) {
                        let is_person_col = report.get("assignee_field_type").and_then(Value::as_i64) == Some(11);
                        let raw_fn = report.get("feishu_raw_assignee_name").and_then(Value::as_str);
                        annotate_feishu_account_identity(&db, &mut obj, uid, hub_name, raw_fn, is_person_col);
                    }
                } else if report.get("assignee_skipped").and_then(Value::as_str) == Some("unbound") {
                    obj.insert("assignee_sync_pending".into(), json!(true));
                    obj.insert("assignee_skipped".into(), json!("unbound"));
                    obj.insert("assignee_mismatch".into(), json!(true));
                }
            }
        }
        let updated = serde_json::to_string(&Value::Object(obj))
            .ok()
            .and_then(|encoded| {
                db.execute(
                    "UPDATE capsules SET source_meta_json=?1 WHERE id=?2",
                    params![encoded, capsule_id],
                )
                .ok()
            })
            .is_some();
        if updated {
            project_id
                .filter(|s| !s.trim().is_empty())
                .map(|pid| (pid, cap_no))
        } else {
            None
        }
    };
    if let Some((pid, cap_no)) = notify_meta {
        hub.stream
            .notify_capsule_project(&pid, Some(format!("#H-{cap_no}")), now_ms(), "feishu-sync");
    }
}

/// 成员完成团队飞书账号绑定后，自动补发其名下历史因未绑定而跳过回写负责人的活跃飞书胶囊（防 #H-57 桌面与原表长期失配）。
pub(crate) fn requeue_unbound_assignee_claims_in_tx(
    tx: &rusqlite::Transaction<'_>,
    user_id: &str,
    open_id: &str,
    display_name: &str,
) -> rusqlite::Result<usize> {
    let oid = open_id.trim();
    if oid.is_empty() {
        return Ok(0);
    }
    let rows: Vec<(String, Option<String>)> = {
        let mut st = tx.prepare(
            "SELECT id, source_meta_json FROM capsules
             WHERE to_user=?1 AND status IN ('open','accepted') AND source_kind='feishu_record'",
        )?;
        st.query_map([user_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .filter_map(Result::ok)
            .collect()
    };
    let mut queued = 0usize;
    for (cap_id, meta_raw) in rows {
        let meta: Value = meta_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or(Value::Null);
        let pending = meta.get("assignee_sync_pending").and_then(Value::as_bool) == Some(true)
            || meta.get("assignee_skipped").and_then(Value::as_str) == Some("unbound")
            || meta.pointer("/last_writeback/assignee_skipped").and_then(Value::as_str) == Some("unbound");
        if !pending {
            continue;
        }
        if enqueue_writeback_in_tx(
            tx,
            &cap_id,
            "claim",
            json!({
                "assignee_open_id": oid,
                "assignee_name": display_name,
            }),
        )? {
            queued += 1;
        }
    }
    queued += crate::collab::on_member_bound(tx, user_id, oid, display_name)?;
    Ok(queued)
}

#[derive(Deserialize)]
pub struct SyncAssigneeReq {
    /// `adopt_feishu`：按飞书原表负责人同步/交接桌面负责人；`push_hub`：将桌面当前负责人回写到飞书原表。
    pub direction: String,
}

/// 一键对齐桌面负责人与飞书原表负责人（支持「按飞书原表同步」与「回写桌面负责人到飞书」双方向）。
pub async fn sync_capsule_assignee(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<SyncAssigneeReq>,
) -> ApiResult {
    let api = hub.feishu_api();
    sync_capsule_assignee_with_api(&hub, api.as_ref(), &headers, &id, req).await
}

pub(crate) async fn sync_capsule_assignee_with_api(
    hub: &Hub,
    api: Option<&FeishuBotApi>,
    headers: &HeaderMap,
    id: &str,
    req: SyncAssigneeReq,
) -> ApiResult {
    let direction = req.direction.trim();
    if !matches!(direction, "adopt_feishu" | "push_hub") {
        return Err(bad("direction 仅支持 adopt_feishu 或 push_hub"));
    }
    {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if crate::collab::parent_of(&tx, id)?.is_some() {
            return Err(bad("子任务的负责人由需求单统一同步，请到需求单操作"));
        }
        if crate::collab::is_parent(&tx, id)? {
            let u = hub.auth_db(&tx, headers)?;
            crate::load_capsule_shared(&tx, id, &u, false)?;
            if direction != "push_hub" {
                return Err(bad("需求单包含多位负责人，仅支持把当前负责人回写到飞书"));
            }
            if !enqueue_writeback_in_tx(&tx, id, crate::collab::SYNC_STAGE, json!({}))? {
                return Err(bad("该需求单未开启飞书多维表回写"));
            }
            tx.commit()?;
            drop(conn);
            hub.notify_writeback();
            return Ok(Json(json!({"ok": true, "queued": true})));
        }
    }

    let (actor, project_id, cap_no, cap_title, cur_to, cur_status, source_meta) = {
        let db = hub.db();
        let u = hub.auth_db(&db, headers)?;
        let row: Option<(Option<String>, i64, String, String, Option<String>, String, Option<String>)> = db
            .query_row(
                "SELECT project_id, no, title, from_user, to_user, status, source_meta_json FROM capsules WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .optional()?;
        let Some((pid, no, title, from_user, to_user, status, meta_raw)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "胶囊不存在".into()));
        };
        if let Some(ref p) = pid
            && !projects::can_access_project(&db, &u.id, p)?
        {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权操作该项目胶囊".into()));
        }
        let meta: Value = meta_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or(Value::Null);
        let feishu_uid = meta.get("feishu_assignee_user_id").and_then(Value::as_str);
        let can_manage = pid
            .as_deref()
            .is_some_and(|p| projects::can_manage_project(&db, &u, p).unwrap_or(false));
        let allowed = u.role == "admin"
            || can_manage
            || to_user.as_deref() == Some(u.id.as_str())
            || from_user == u.id
            || feishu_uid == Some(u.id.as_str());
        if !allowed {
            return Err(ApiError(StatusCode::FORBIDDEN, "仅当前负责人、飞书原表负责人、提单人或项目管理员可同步负责人".into()));
        }
        if matches!(status.as_str(), "done" | "cancelled") {
            return Err(bad("已完结或已取消的胶囊无需同步负责人"));
        }
        (u, pid, no, title, to_user, status, meta)
    };

    if direction == "push_hub" {
        let Some(holder_uid) = cur_to else {
            return Err(bad("当前胶囊尚未指派桌面负责人，无法回写到飞书"));
        };
        let (holder_name, holder_open_id): (String, Option<String>) = {
            let db = hub.db();
            db.query_row(
                "SELECT u.display_name, b.open_id
                 FROM users u
                 LEFT JOIN feishu_member_bindings b ON b.user_id = u.id
                 WHERE u.id = ?1",
                [&holder_uid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
        };
        let wb = maybe_writeback_claim_with_api(hub, api, id, &source_meta, &holder_uid, &holder_name).await;
        if wb.get("attempted").and_then(Value::as_bool) != Some(true) {
            return Err(bad(
                wb.get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("当前胶囊未开启飞书多维表回写或缺少源表记录信息"),
            ));
        }
        if wb.get("assignee_skipped").and_then(Value::as_str) == Some("unbound") {
            return Err(bad("当前桌面负责人尚未绑定团队飞书账号，无法写入飞书多维表人员列；请先在「团队 → 飞书」完成绑定后再同步"));
        }
        if wb.get("ok").and_then(Value::as_bool) != Some(true) {
            let err = wb.get("error").and_then(Value::as_str).unwrap_or("回写飞书负责人失败");
            return Err(ApiError(StatusCode::BAD_GATEWAY, err.to_string()));
        }
        let now = now_ms();
        let cap = {
            let db = hub.db();
            let _ = db.execute("DELETE FROM bitable_writeback_outbox WHERE capsule_id=?1 AND stage='claim'", [id]);
            let _ = db.execute(
                "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,created_at)
                 VALUES (?1,?2,?3,'status',?4,?5,?6)",
                params![
                    new_id(),
                    id,
                    actor.id,
                    format!("已将桌面负责人「{holder_name}」同步回写到飞书原表"),
                    actor.display_name,
                    now
                ],
            );
            db.query_row(&format!("{} WHERE c.id=?1", crate::CAPSULE_SELECT), [id], crate::capsule_row)?
        };
        if let Some(pid) = project_id {
            hub.stream.notify_projects(vec![pid], "capsules.updated", &actor.id);
        }
        return Ok(Json(json!({
            "ok": true,
            "direction": "push_hub",
            "assignee_name": holder_name,
            "assignee_open_id": holder_open_id,
            "writeback": wb,
            "capsule": cap,
        })));
    }

    // direction == "adopt_feishu"：优先实时读取飞书原表最新记录，缺失 API 时回退最近一次同步落盘的 feishu_assignee_*
    let pid = project_id.ok_or_else(|| bad("该胶囊未关联团队项目"))?;
    let mut live_open_ids: Vec<String> = Vec::new();
    let mut live_assignee_name: Option<String> = None;
    let mut read_live = false;
    let target_opt = {
        let db = hub.db();
        let source_ref: Option<String> = db
            .query_row("SELECT source_ref FROM capsules WHERE id=?1", [id], |r| {
                r.get::<_, Option<String>>(0)
            })
            .optional()?
            .flatten();
        resolve_writeback_target(&db, &source_meta, source_ref.as_deref())?
    };
    if let (Some(api), Some(WritebackTarget::BitableRecord { app_token, table_id, record_id, intake_config })) = (api, target_opt)
        && let Ok(fields_def) = api.list_bitable_fields(&app_token, &table_id).await
        && let Ok(rec) = api.get_bitable_record(&app_token, &table_id, &record_id).await
    {
        let user_names = {
            let db = hub.db();
            load_bound_member_display_names(&db)
        };
        let hint = BitableSchemaHint::from_fields(&fields_def);
        let field_names: Vec<String> = fields_def
            .iter()
            .filter_map(|f| f.get("field_name").and_then(Value::as_str).map(str::to_string))
            .collect();
        let resolved_col = hint
            .resolve_assignee_field(intake_config.field_mapping.assignee.as_deref())
            .map(|(c, _)| c);
        let parsed = parse_hub_bitable_records_with_assignee_col(
            "",
            &app_token,
            &table_id,
            None,
            &field_names,
            &[rec],
            &user_names,
            resolved_col.as_deref(),
        );
        if let Some(first) = parsed.into_iter().next() {
            live_open_ids = first.assignee_open_ids;
            live_assignee_name = first.assignee_name;
            read_live = true;
        }
    }
    if !read_live {
        if let Some(oid) = source_meta
            .get("feishu_assignee_open_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            live_open_ids.push(oid.to_string());
        } else if let Some(arr) = source_meta.get("assignee_open_ids").and_then(Value::as_array) {
            for v in arr {
                if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    live_open_ids.push(s.to_string());
                }
            }
        }
        live_assignee_name = source_meta
            .get("feishu_assignee_name")
            .or_else(|| source_meta.get("assignee_name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !devpulse_feishu::parser::is_placeholder_feishu_name(s))
            .map(str::to_string);
    }

    let (resolved_target, cap, notifications, after) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let resolved = resolve_authorized_assignee(&tx, &pid, &live_open_ids, live_assignee_name.as_deref())?
            .or_else(|| {
                if read_live {
                    return None;
                }
                let uid = source_meta.get("feishu_assignee_user_id").and_then(Value::as_str)?;
                if !projects::can_access_project(&tx, uid, &pid).ok()? {
                    return None;
                }
                let dname: String = tx
                    .query_row(
                        "SELECT display_name FROM users WHERE id=?1 AND id NOT IN (SELECT user_id FROM disabled_users)",
                        [uid],
                        |r| r.get(0),
                    )
                    .optional()
                    .ok()??;
                Some((uid.to_string(), dname, String::new()))
            });
        let now = now_ms();
        let mut after = crate::handover::After::default();
        let mut notifications: Vec<(String, i64)> = Vec::new();
        let has_feishu_person = !live_open_ids.is_empty() || live_assignee_name.is_some();

        let target_summary = if let Some((new_uid, new_name, new_oid)) = resolved {
            if cur_to.as_deref() != Some(new_uid.as_str()) {
                crate::handover::cancel_capsule_dispatches(
                    &tx,
                    &actor.id,
                    id,
                    &format!("已按飞书原表交接给 {new_name}"),
                    now,
                    &mut after,
                )?;
            }
            let next_status = if cur_to.as_deref() == Some(new_uid.as_str()) {
                cur_status.as_str()
            } else {
                "open"
            };
            let existing_raw: Option<String> = tx
                .query_row("SELECT source_meta_json FROM capsules WHERE id=?1", [id], |r| {
                    r.get::<_, Option<String>>(0)
                })
                .optional()?
                .flatten();
            let mut meta_obj = existing_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            meta_obj.insert("assignee_name".into(), json!(new_name.trim()));
            meta_obj.insert("assignee_unbound".into(), json!(false));
            if !new_oid.trim().is_empty() {
                meta_obj.insert("assignee_open_ids".into(), json!([new_oid.trim()]));
            }
            for k in [
                "assignee_mismatch",
                "feishu_assignee_name",
                "feishu_assignee_user_id",
                "feishu_assignee_open_id",
                "handover_notified_to",
                "assignee_sync_pending",
                "assignee_skipped",
            ] {
                meta_obj.remove(k);
            }
            let encoded = serde_json::to_string(&Value::Object(meta_obj)).unwrap_or_default();
            tx.execute(
                "UPDATE capsules SET to_user=?1, status=?2, source_meta_json=?3, updated_at=?4 WHERE id=?5",
                params![new_uid, next_status, encoded, now, id],
            )?;
            tx.execute(
                "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,created_at)
                 VALUES (?1,?2,?3,'status',?4,?5,?6)",
                params![
                    new_id(),
                    id,
                    actor.id,
                    format!("已按飞书原表同步负责人为 {new_name}"),
                    actor.display_name,
                    now
                ],
            )?;
            if cur_to.as_deref() != Some(new_uid.as_str()) {
                if let Some(seq) = push_event(
                    &tx,
                    &new_uid,
                    &actor.id,
                    "capsule",
                    id,
                    &format!("#H-{cap_no} 已按飞书原表交接给你"),
                    &cap_title,
                )? {
                    notifications.push((new_uid.clone(), seq));
                }
                if let Some(ref old_uid) = cur_to
                    && let Some(seq) = push_event(
                        &tx,
                        old_uid,
                        &actor.id,
                        "capsule_status",
                        id,
                        &format!("#H-{cap_no} 已按飞书原表交接给 {new_name}"),
                        &cap_title,
                    )?
                {
                    notifications.push((old_uid.clone(), seq));
                }
            }
            Some((new_uid, new_name))
        } else if !has_feishu_person {
            // 飞书原表负责人为空：释放回待认领池（不改写飞书负责人）
            tx.execute(
                "UPDATE capsules SET status='pool', to_user=NULL, claimed_at=NULL, intended_assignee_open_id=NULL, updated_at=?1 WHERE id=?2",
                params![now, id],
            )?;
            crate::handover::cancel_capsule_dispatches(&tx, &actor.id, id, "飞书原表负责人已清空，已退回待认领池", now, &mut after)?;
            tx.execute(
                "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,actor_name,created_at)
                 VALUES (?1,?2,?3,'status','飞书原表负责人为空，已按原表退回待认领池',?4,?5)",
                params![new_id(), id, actor.id, actor.display_name, now],
            )?;
            None
        } else {
            let who = live_assignee_name.as_deref().unwrap_or("飞书原表负责人");
            return Err(bad(&format!(
                "飞书原表负责人「{who}」尚未绑定团队飞书账号或不在此项目中，无法交接；请先让对方绑定飞书，或释放回待认领池"
            )));
        };

        let c = tx.query_row(&format!("{} WHERE c.id=?1", crate::CAPSULE_SELECT), [id], crate::capsule_row)?;
        tx.commit()?;
        (target_summary, c, notifications, after)
    };

    after.run(hub, &actor.id);
    for (uid, seq) in notifications {
        hub.stream.notify_user_event(&uid, seq);
    }
    hub.stream.notify_projects(vec![pid], "capsules.updated", &actor.id);
    Ok(Json(json!({
        "ok": true,
        "direction": "adopt_feishu",
        "assignee_user_id": resolved_target.as_ref().map(|(u, _)| u),
        "assignee_name": resolved_target.as_ref().map(|(_, n)| n),
        "capsule": cap,
    })))
}

// ---------------------------------------------------------------- 非开发提单流（写飞书源头 -> 同步入池/定向）

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedIntake {
    pub project_hint: Option<String>,
    pub kind_hint: &'static str,
    pub text: String,
}

/// 群引用提单正文少于该有效字符数时视为「太短」，标题自动回退取被引用消息原文。
pub const MIN_INTAKE_TITLE_CHARS: usize = 6;
/// 拼入胶囊正文与多维表的被引用原文最大字符数。
pub const MAX_QUOTED_TEXT_CHARS: usize = 1500;

/// 群聊引用回复提单时，按 `parent_id` 拉取到的被引用消息上下文。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuotedIntakeContext {
    Fetched {
        parent_id: String,
        sender_name: Option<String>,
        text: String,
    },
    Failed {
        parent_id: String,
        notice: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ComposedQuotedIntake {
    pub title: String,
    pub description: String,
    pub quote_plain: Option<String>,
    pub quoted_sender: Option<String>,
    pub quoted_message_id: Option<String>,
    pub quote_notice: Option<String>,
}

fn is_title_punctuation(c: char) -> bool {
    c.is_whitespace()
        || c.is_ascii_punctuation()
        || matches!(
            c,
            '，' | '。' | '！' | '？' | '、' | '：' | '；' | '“' | '”' | '‘' | '’'
                | '（' | '）' | '【' | '】' | '《' | '》' | '·' | '…' | '—' | '～'
        )
}

fn count_meaningful_title_chars(raw: &str) -> usize {
    let cleaned = devpulse_feishu::sanitize_feishu_text(raw);
    let mut count = 0usize;
    for token in cleaned.split_whitespace() {
        if token.starts_with("http://") || token.starts_with("https://") {
            continue;
        }
        count += token.chars().filter(|c| !is_title_punctuation(*c)).count();
    }
    count
}

fn is_pure_media_placeholder(text: &str) -> bool {
    let t = text.trim();
    t.starts_with('[') && t.ends_with(']') && !t.contains('\n') && t.matches('[').count() == 1
}

/// 将被引用消息格式化为与云文档评论 `quote` 一致的 Markdown 引用块（逐行加 `> `）。
pub fn format_quoted_message_block(sender_name: Option<&str>, quote_text: &str) -> String {
    let clean = devpulse_feishu::sanitize_feishu_text(quote_text);
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(MAX_QUOTED_TEXT_CHARS).collect();
    let bounded = if chars.next().is_some() {
        format!("{}…", head.trim_end())
    } else {
        head
    };
    let sender = sender_name
        .map(str::trim)
        .filter(|s| !s.is_empty() && !devpulse_feishu::parser::is_placeholder_feishu_name(s));

    let mut out = Vec::new();
    for (idx, line) in bounded.lines().enumerate() {
        let l = line.trim_end();
        if idx == 0 {
            if let Some(s) = sender {
                out.push(format!("> {s}：{l}"));
            } else {
                out.push(format!("> {l}"));
            }
        } else if l.is_empty() {
            out.push(">".to_string());
        } else {
            out.push(format!("> {l}"));
        }
    }
    out.join("\n")
}

/// 选择提单标题来源：优先取提单正文；正文为空或太短（有效字符 < `MIN_INTAKE_TITLE_CHARS`）时回退取引用原文。
pub fn select_intake_title_source<'a>(user_text: &'a str, quote_text: Option<&'a str>) -> &'a str {
    let user_trim = user_text.trim();
    let user_chars = count_meaningful_title_chars(user_trim);
    if user_chars >= MIN_INTAKE_TITLE_CHARS {
        return user_trim;
    }
    if let Some(q) = quote_text.map(str::trim).filter(|s| !s.is_empty()) {
        if is_pure_media_placeholder(q) && !user_trim.is_empty() {
            return user_trim;
        }
        return q;
    }
    user_trim
}

pub(crate) fn compose_quoted_intake(
    clean_user_text: &str,
    quoted: Option<&QuotedIntakeContext>,
) -> ComposedQuotedIntake {
    let user_trim = clean_user_text.trim();
    match quoted {
        Some(QuotedIntakeContext::Fetched {
            parent_id,
            sender_name,
            text,
        }) => {
            let quote_clean = devpulse_feishu::sanitize_feishu_text(text);
            let quote_trim = quote_clean.trim();
            let sender_clean = sender_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !devpulse_feishu::parser::is_placeholder_feishu_name(s))
                .map(str::to_string);
            let quote_block = format_quoted_message_block(sender_clean.as_deref(), quote_trim);
            let description = if quote_block.is_empty() {
                user_trim.to_string()
            } else if user_trim.is_empty() {
                quote_block
            } else {
                format!("{quote_block}\n\n{user_trim}")
            };
            let title_src =
                select_intake_title_source(user_trim, (!quote_trim.is_empty()).then_some(quote_trim));
            let title = if title_src.is_empty() {
                String::new()
            } else {
                devpulse_feishu::clean_feishu_title(title_src, 72)
            };
            ComposedQuotedIntake {
                title,
                description,
                quote_plain: (!quote_trim.is_empty()).then(|| quote_trim.to_string()),
                quoted_sender: sender_clean,
                quoted_message_id: (!parent_id.trim().is_empty()).then(|| parent_id.trim().to_string()),
                quote_notice: None,
            }
        }
        Some(QuotedIntakeContext::Failed { parent_id, notice }) => {
            let title = if user_trim.is_empty() {
                String::new()
            } else {
                devpulse_feishu::clean_feishu_title(user_trim, 72)
            };
            ComposedQuotedIntake {
                title,
                description: user_trim.to_string(),
                quote_plain: None,
                quoted_sender: None,
                quoted_message_id: (!parent_id.trim().is_empty()).then(|| parent_id.trim().to_string()),
                quote_notice: (!notice.trim().is_empty()).then(|| notice.trim().to_string()),
            }
        }
        None => {
            let title = if user_trim.is_empty() {
                String::new()
            } else {
                devpulse_feishu::clean_feishu_title(user_trim, 72)
            };
            ComposedQuotedIntake {
                title,
                description: user_trim.to_string(),
                quote_plain: None,
                quoted_sender: None,
                quoted_message_id: None,
                quote_notice: None,
            }
        }
    }
}

/// 解析非开发飞书群提单指令：
/// - `#项目 提单 <描述>` / `#项目 报bug <描述>` / `#项目 需求 <描述>` / `#项目 /intake <描述>`
/// - `提单 #项目 <描述>` / `/intake #项目 <描述>` / `报bug #项目 <描述>` / `需求 #项目 <描述>`
/// - `提单 <描述>` / `/intake <描述>`
fn strip_intake_kw(s: &str) -> Option<(&'static str, &str)> {
    let low = s.to_lowercase();
    for (prefix, kind) in [
        ("/intake", "buglist"),
        ("提单", "buglist"),
        ("报bug", "buglist"),
        ("提bug", "buglist"),
        ("缺陷", "buglist"),
        ("报缺陷", "buglist"),
        ("提需求", "requirement"),
        ("需求", "requirement"),
    ] {
        if low.starts_with(prefix) {
            let rest = &s[prefix.len()..];
            if rest.is_empty()
                || rest.starts_with(char::is_whitespace)
                || rest.starts_with('：')
                || rest.starts_with(':')
            {
                return Some((
                    kind,
                    rest.trim_start_matches(|c: char| c.is_whitespace() || c == ':' || c == '：'),
                ));
            }
        }
    }
    None
}

pub fn parse_intake_command(raw: &str) -> Option<ParsedIntake> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 形式 1：`#项目 提单 <描述>`
    if let Some(after_hash) = trimmed.strip_prefix('#') {
        let mut parts = after_hash.splitn(2, char::is_whitespace);
        let proj = parts.next().map(str::trim).filter(|s| !s.is_empty())?;
        let rest = parts.next().unwrap_or("").trim();
        if let Some((kind, desc)) = strip_intake_kw(rest) {
            return Some(ParsedIntake {
                project_hint: Some(proj.to_string()),
                kind_hint: kind,
                text: desc.trim().to_string(),
            });
        }
        return None;
    }

    // 形式 2：`提单 [#项目] <描述>`
    let (kind, after_kw) = strip_intake_kw(trimmed)?;
    if let Some(after_hash) = after_kw.strip_prefix('#') {
        let mut parts = after_hash.splitn(2, char::is_whitespace);
        let proj = parts.next().map(str::trim).filter(|s| !s.is_empty());
        let desc = parts.next().unwrap_or("").trim();
        return Some(ParsedIntake {
            project_hint: proj.map(str::to_string),
            kind_hint: kind,
            text: desc.to_string(),
        });
    }
    Some(ParsedIntake {
        project_hint: None,
        kind_hint: kind,
        text: after_kw.trim().to_string(),
    })
}

/// 推断无前缀提单文本的子表类型倾向（零 Token）。
fn infer_intake_kind_from_text(text: &str) -> &'static str {
    let low = text.to_ascii_lowercase();
    if ["新增支持", "需求", "优化建议", "prd"]
        .iter()
        .any(|kw| low.contains(kw))
    {
        "requirement"
    } else {
        "buglist"
    }
}

/// 群聊默认提单解析器：兼容旧前缀（`提单`/`报bug`/`需求`/`/intake`）并自动剥离，
/// 也支持自然表达 `@机器人 #pay 结算页白屏` 或 `@机器人 /project pay 结算页白屏`。
fn strip_leading_at_mentions(raw: &str) -> &str {
    let mut rest = raw.trim_start();
    while rest.starts_with('@') {
        let mut parts = rest.splitn(2, char::is_whitespace);
        let tok = parts.next().unwrap_or("");
        let tail = parts.next().map(str::trim_start).unwrap_or("");
        // 仅剥离前导 `@人名`（不含邮箱等含 `.` 的词且后接正文），避免误吞整句
        if tok.len() <= 1 || tok.contains('.') || tail.is_empty() {
            break;
        }
        rest = tail;
    }
    rest
}

pub fn parse_default_group_intake(raw: &str) -> ParsedIntake {
    let raw_no_mentions = strip_leading_at_mentions(raw.trim());
    if let Some(explicit) = parse_intake_command(raw_no_mentions) {
        return explicit;
    }
    let mut rest = raw_no_mentions;
    let mut project_hint = None;

    if let Some(after) = rest
        .strip_prefix("/project ")
        .or_else(|| rest.strip_prefix("/p "))
    {
        let mut parts = after.trim_start().splitn(2, char::is_whitespace);
        if let Some(p) = parts.next().map(str::trim).filter(|s| !s.is_empty()) {
            project_hint = Some(p.to_string());
            rest = parts.next().unwrap_or("").trim_start();
        }
    } else if let Some(after) = rest.strip_prefix('#') {
        let mut parts = after.splitn(2, char::is_whitespace);
        if let Some(p) = parts.next().map(str::trim).filter(|s| !s.is_empty()) {
            project_hint = Some(p.to_string());
            rest = parts.next().unwrap_or("").trim_start();
        }
    }

    if let Some((kind, desc)) = strip_intake_kw(rest) {
        let desc_trim = desc.trim();
        if project_hint.is_none()
            && let Some(after_hash) = desc_trim.strip_prefix('#')
        {
            let mut parts = after_hash.splitn(2, char::is_whitespace);
            let proj = parts.next().map(str::trim).filter(|s| !s.is_empty());
            let body = parts.next().unwrap_or("").trim();
            return ParsedIntake {
                project_hint: proj.map(str::to_string),
                kind_hint: kind,
                text: body.to_string(),
            };
        }
        return ParsedIntake {
            project_hint,
            kind_hint: kind,
            text: desc_trim.to_string(),
        };
    }

    let clean = rest.trim().to_string();
    let kind_hint = infer_intake_kind_from_text(&clean);
    ParsedIntake {
        project_hint,
        kind_hint,
        text: clean,
    }
}

/// 解析本次提单/定向指派的目标项目（严格遵守：显式 `#项目` > 群级绑定 > 提单人最近项目 > 唯一活跃绑表非默认项目，永不落 `#default`）。
pub(crate) fn resolve_intake_project(
    db: &Connection,
    project_hint: Option<&str>,
    chat_id: Option<&str>,
    reporter_open_id: &str,
) -> Result<(String, String), IntakeError> {
    if let Some(hint) = project_hint.map(str::trim).filter(|s| !s.is_empty()) {
        return match projects::find_project_by_hint(db, hint).ok().flatten() {
            Some(hit) => Ok(hit),
            None => Err(IntakeError::ProjectNotFound {
                hint: Some(hint.to_string()),
                available: list_active_project_slugs(db),
            }),
        };
    }

    // 2. 群级默认项目映射（可选配置 hub_feishu_chat_projects）
    if let Some(cid) = chat_id.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(Some(hit)) = db
            .query_row(
                "SELECT p.id, p.name
                 FROM hub_feishu_chat_projects m
                 JOIN hub_projects p ON p.id = m.project_id
                 WHERE m.chat_id = ?1
                   AND p.archived_at IS NULL
                   AND LOWER(p.slug) <> ?2",
                params![cid, projects::LEGACY_DEFAULT_PROJECT_SLUG],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
    {
        return Ok(hit);
    }

    // 3. 提单人最近成功提单或活动的活跃绑表非默认项目（支持未绑定 DevPulse 的飞书用户按 reporter_open_id 记忆）
    if !reporter_open_id.is_empty() {
        let by_reporter: Option<(String, String)> = db
            .query_row(
                "SELECT p.id, p.name
                 FROM capsules c
                 JOIN hub_projects p ON p.id = c.project_id
                 WHERE c.reporter_open_id = ?1
                   AND p.archived_at IS NULL
                   AND LOWER(p.slug) <> ?2
                   AND EXISTS(SELECT 1 FROM hub_feishu_bindings b WHERE b.project_id = p.id AND b.doc_type IN ('bitable','wiki'))
                 ORDER BY c.updated_at DESC, c.no DESC
                 LIMIT 1",
                params![reporter_open_id, projects::LEGACY_DEFAULT_PROJECT_SLUG],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
        if let Some(hit) = by_reporter {
            return Ok(hit);
        }

        let by_bound_user = db
            .query_row(
                "SELECT user_id FROM feishu_member_bindings WHERE open_id=?1",
                [reporter_open_id],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .and_then(|uid| projects::find_recent_feishu_intake_project_for_user(db, &uid).ok().flatten());
        if let Some(hit) = by_bound_user {
            return Ok(hit);
        }
    }

    // 4. 团队内恰有 1 个已绑定飞书多维表/知识库的活跃非默认项目时自动选用
    let mut st = db
        .prepare(
            "SELECT DISTINCT p.id, p.name
             FROM hub_projects p
             JOIN hub_feishu_bindings b ON b.project_id = p.id
             WHERE p.archived_at IS NULL
               AND LOWER(p.slug) <> ?1
               AND b.doc_type IN ('bitable','wiki')
             ORDER BY p.created_at ASC",
        )
        .map_err(|e| IntakeError::Failed(e.to_string()))?;
    let hits: Vec<(String, String)> = st
        .query_map([projects::LEGACY_DEFAULT_PROJECT_SLUG], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|e| IntakeError::Failed(e.to_string()))?
        .filter_map(Result::ok)
        .collect();
    if hits.len() == 1 {
        Ok(hits.into_iter().next().unwrap())
    } else {
        Err(IntakeError::ProjectNotFound {
            hint: None,
            available: list_active_project_slugs(db),
        })
    }
}

/// 判断指定提示/群聊/提单人对应的目标项目是否已绑定飞书多维表或知识库。
pub(crate) fn target_project_has_bitable_binding(
    db: &Connection,
    project_hint: Option<&str>,
    chat_id: Option<&str>,
    reporter_open_id: &str,
) -> bool {
    let Ok((pid, _)) = resolve_intake_project(db, project_hint, chat_id, reporter_open_id) else {
        return false;
    };
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM hub_feishu_bindings WHERE project_id=?1 AND doc_type IN ('bitable','wiki'))",
        [pid],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct IntakeOutcome {
    pub capsule_id: String,
    pub capsule_no: i64,
    #[serde(default)]
    pub project_id: String,
    pub project_name: String,
    pub assigned_to_name: Option<String>,
    #[serde(default)]
    pub capsule_status: String,
    #[serde(default)]
    pub assignee_unbound: bool,
    #[serde(default)]
    pub intended_assignee_open_id: Option<String>,
    #[serde(default)]
    pub intended_assignee_name: Option<String>,
    pub source_url: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub group_field: Option<String>,
    #[serde(default)]
    pub group_value: Option<String>,
    #[serde(default)]
    pub group_label: Option<String>,
    #[serde(default)]
    pub group_notice: Option<String>,
    #[serde(default)]
    pub quote_notice: Option<String>,
    #[serde(default)]
    pub replayed: bool,
    #[serde(default)]
    pub replayed_from_window: bool,
    #[serde(default)]
    pub reporter_unbound: bool,
    /// 拆成多人协作单时，`capsule_id` 指向父胶囊。
    #[serde(default)]
    pub collab: bool,
}

#[derive(Debug)]
pub enum IntakeError {
    MissingDescription,
    ProjectNotFound { hint: Option<String>, available: Vec<String> },
    NoBitableBinding { project_name: String },
    ReadOnlyFallback { project_name: String, form_url: String },
    AssigneeUnauthorized { project_name: String, assignee_name: String },
    CollabRejected { project_name: String, reasons: Vec<String> },
    Failed(String),
}

/// 非开发群提单：先向项目绑定的飞书多维表写入正式源记录，再走同一条同步管线生成 `#H-xx` 胶囊或待认领池项。
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub async fn create_intake_from_feishu(
    hub: &Hub,
    api: &FeishuBotApi,
    parsed: &ParsedIntake,
    message_id: &str,
    reporter_open_id: &str,
    reporter_name: &str,
    assignee_open_id: Option<&str>,
    assignee_name: Option<&str>,
) -> Result<IntakeOutcome, IntakeError> {
    create_intake_from_feishu_in_chat(
        hub,
        api,
        parsed,
        None,
        message_id,
        reporter_open_id,
        reporter_name,
        assignee_open_id,
        assignee_name,
    )
    .await
}

/// 带群聊上下文（支持群级默认项目绑定 `hub_feishu_chat_projects`）的群提单入口。
#[allow(clippy::too_many_arguments)]
pub async fn create_intake_from_feishu_in_chat(
    hub: &Hub,
    api: &FeishuBotApi,
    parsed: &ParsedIntake,
    chat_id: Option<&str>,
    message_id: &str,
    reporter_open_id: &str,
    reporter_name: &str,
    assignee_open_id: Option<&str>,
    assignee_name: Option<&str>,
) -> Result<IntakeOutcome, IntakeError> {
    create_intake_from_feishu_in_chat_with_quote(
        hub,
        api,
        parsed,
        chat_id,
        message_id,
        reporter_open_id,
        reporter_name,
        assignee_open_id,
        assignee_name,
        None,
        None,
    )
    .await
}

/// 带群聊上下文与可选被引用消息原文的群提单入口。
#[allow(clippy::too_many_arguments)]
pub async fn create_intake_from_feishu_in_chat_with_quote(
    hub: &Hub,
    api: &FeishuBotApi,
    parsed: &ParsedIntake,
    chat_id: Option<&str>,
    message_id: &str,
    reporter_open_id: &str,
    reporter_name: &str,
    assignee_open_id: Option<&str>,
    assignee_name: Option<&str>,
    quoted: Option<&QuotedIntakeContext>,
    collab: Option<&devpulse_feishu::collab::CollabSplit>,
) -> Result<IntakeOutcome, IntakeError> {
    let clean_user_text = devpulse_feishu::sanitize_feishu_text(&parsed.text);
    let mut composed = compose_quoted_intake(&clean_user_text, quoted);
    if let Some(split) = collab {
        composed.title =
            devpulse_feishu::clean_feishu_title(select_intake_title_source(&split.goal, composed.quote_plain.as_deref()), 72);
    }
    if composed.description.trim().is_empty() || (collab.is_some() && composed.title.trim().is_empty()) {
        return Err(IntakeError::MissingDescription);
    }
    let collab_key = collab.map(devpulse_feishu::collab::CollabSplit::members_key);

    let fail = |e: devpulse_core::StoreError| IntakeError::Failed(e.to_string());
    // 单人提单的指纹保持原样，升级前后重投同一条消息仍能命中
    let (operation, previous) = devpulse_core::store::bitable::Operation::begin(
        &hub.db(),
        &["intake", reporter_open_id],
        Some(message_id),
        &(&parsed.project_hint, parsed.kind_hint, &composed.description, collab_key.as_deref().or(assignee_open_id)),
    )
    .map_err(fail)?;
    if let Some(raw) = previous {
        let mut prev: IntakeOutcome =
            serde_json::from_str(&raw).map_err(|e| IntakeError::Failed(e.to_string()))?;
        prev.replayed = true;
        return Ok(prev);
    }
    let (project_id, project_name, binding, bound_reporter) = {
        let db = hub.db();
        let (pid, pname) = resolve_intake_project(&db, parsed.project_hint.as_deref(), chat_id, reporter_open_id)?;

        // 解析提单人是否已绑定团队中心成员身份（已绑定则直接归属至该成员账号，未绑定则保留飞书未绑归属标记）
        let bound_rep: Option<(String, String)> = if !reporter_open_id.is_empty() {
            db.query_row(
                "SELECT b.user_id, u.display_name
                 FROM feishu_member_bindings b
                 JOIN users u ON u.id = b.user_id
                 WHERE b.open_id = ?1 AND u.id NOT IN (SELECT user_id FROM disabled_users)",
                [reporter_open_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()
            .ok()
            .flatten()
        } else {
            None
        };

        // 定向指派时：若被 @ 成员已绑定 DevPulse 账号但不具备该私有项目访问权限，直接拦截，不写越权单据
        if let Some(aoid) = assignee_open_id.filter(|s| !s.is_empty())
            && let Ok(Some((uid, uname))) = db
                .query_row(
                    "SELECT b.user_id, u.display_name
                     FROM feishu_member_bindings b
                     JOIN users u ON u.id = b.user_id
                     WHERE b.open_id = ?1 AND u.id NOT IN (SELECT user_id FROM disabled_users)",
                    [aoid],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()
            && !projects::can_access_project(&db, &uid, &pid).unwrap_or(false)
        {
            return Err(IntakeError::AssigneeUnauthorized {
                project_name: pname,
                assignee_name: uname,
            });
        }

        // 多人协作单：任何一人无权访问就整单拒绝，不写表也不建一半
        let mut reasons = Vec::new();
        for part in collab.map(|c| c.parts.as_slice()).unwrap_or_default() {
            let member: Option<(String, String, bool)> = db
                .query_row(
                    "SELECT u.id, u.display_name, EXISTS(SELECT 1 FROM disabled_users d WHERE d.user_id=u.id)
                     FROM feishu_member_bindings b JOIN users u ON u.id=b.user_id WHERE b.open_id=?1",
                    [&part.open_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(|e| IntakeError::Failed(e.to_string()))?;
            match member {
                Some((_, name, true)) => reasons.push(format!("**{name}** 的团队账号已停用")),
                Some((uid, name, _)) if !projects::can_access_project(&db, &uid, &pid).unwrap_or(false) => {
                    reasons.push(format!("**{name}** 不在该项目成员中"));
                }
                _ => {}
            }
        }
        if !reasons.is_empty() {
            return Err(IntakeError::CollabRejected { project_name: pname, reasons });
        }

        let mut st = db
            .prepare(&format!(
                "{BINDING_SELECT} WHERE project_id=?1 AND doc_type IN ('bitable','wiki')
                 ORDER BY (kind=?2) DESC, created_at ASC LIMIT 1"
            ))
            .map_err(|e| IntakeError::Failed(e.to_string()))?;
        let binding = st
            .query_row(params![pid, parsed.kind_hint], BindingRecord::from_row)
            .optional()
            .map_err(|e| IntakeError::Failed(e.to_string()))?;
        let Some(binding) = binding else {
            return Err(IntakeError::NoBitableBinding { project_name: pname });
        };
        (pid, pname, binding, bound_rep)
    };

    let effective_reporter_name = match bound_reporter.as_ref() {
        Some((_, display_name)) if !display_name.trim().is_empty() => display_name.clone(),
        _ => {
            let trimmed = reporter_name.trim();
            if !trimmed.is_empty() && !matches!(trimmed, "飞书提单人" | "飞书用户" | "飞书成员") {
                trimmed.to_string()
            } else if !reporter_open_id.is_empty() {
                devpulse_feishu::parser::display_person_name(reporter_open_id, &HashMap::new())
            } else {
                "飞书提单人".into()
            }
        }
    };
    let reporter_unbound = bound_reporter.is_none();
    let title = composed.title;
    let description = composed.description;
    let quote_plain = composed.quote_plain;
    let quoted_sender = composed.quoted_sender;
    let quoted_message_id = composed.quoted_message_id;
    let quote_notice = composed.quote_notice;

    // 短窗口重复提单幂等（60 秒内同项目 + 同提单人 + 同内容 + 同指派人的活跃非终态单据直接复用，防止手抖连发写双表建双卡）。
    // 标题只取前 72 字，长描述必须再比对全文，否则开头相同的两条需求会被误并、丢掉后一条
    if !reporter_open_id.is_empty() {
        let cutoff = now_ms().saturating_sub(60_000);
        #[allow(clippy::type_complexity)]
        let dup_hit: Option<(String, i64, String, Option<String>, Option<String>, Option<String>, Option<String>)> = {
            let db = hub.db();
            db.query_row(
                "SELECT c.id, c.no, c.status, c.source_url, u.display_name, c.intended_assignee_open_id, c.source_meta_json
                 FROM capsules c
                 LEFT JOIN users u ON u.id = c.to_user
                 WHERE c.project_id=?1
                   AND c.reporter_open_id=?2
                   AND c.title=?3
                   AND ((?7 IS NULL AND c.is_parent=0 AND c.parent_id IS NULL AND c.status IN ('pool','open','accepted'))
                        OR (c.status='tracking' AND json_extract(c.source_meta_json,'$.collab_key')=?7))
                   AND c.created_at >= ?4
                   AND COALESCE(c.intended_assignee_open_id, '') = COALESCE(?5, '')
                   AND substr(c.body, 1, length(?6)) = ?6
                   AND (length(c.body) = length(?6)
                        OR substr(c.body, length(?6) + 1) LIKE char(10) || char(10) || '- 提出人：%'
                        OR substr(c.body, length(?6) + 1) LIKE char(10) || '[DevPulse:%')
                 ORDER BY c.created_at DESC
                 LIMIT 1",
                params![project_id, reporter_open_id, title, cutoff, assignee_open_id, description, collab_key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .optional()
            .ok()
            .flatten()
        };
        if let Some((cap_id, cap_no, cap_status, src_url, to_name, int_oid, src_meta_raw)) = dup_hit {
            let meta_val = src_meta_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok());
            let meta_str = |k: &str| {
                meta_val
                    .as_ref()
                    .and_then(|v| v.get(k))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            let intended_oid = int_oid.or_else(|| assignee_open_id.map(str::to_string));
            let intended_name = assignee_name.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            let assignee_unbound = intended_oid.is_some() && to_name.is_none();
            let outcome = IntakeOutcome {
                capsule_id: cap_id,
                capsule_no: cap_no,
                project_id,
                project_name,
                assigned_to_name: to_name,
                capsule_status: cap_status,
                assignee_unbound,
                intended_assignee_open_id: intended_oid,
                intended_assignee_name: intended_name,
                source_url: src_url.unwrap_or_default(),
                title,
                description,
                group_field: meta_str("group_field"),
                group_value: meta_str("group_value"),
                group_label: meta_str("group_label"),
                group_notice: meta_str("group_notice"),
                quote_notice: meta_str("quote_notice").or(quote_notice),
                replayed: true,
                replayed_from_window: true,
                reporter_unbound,
                collab: collab.is_some(),
            };
            operation.finish(&hub.db(), &outcome).map_err(fail)?;
            return Ok(outcome);
        }
    }

    let app_token = if binding.doc_type == "wiki" {
        match api.resolve_wiki_node(&binding.doc_token).await {
            Ok((obj_type, obj_token)) if obj_type == "bitable" => obj_token,
            Ok(_) => {
                return Err(IntakeError::NoBitableBinding { project_name });
            }
            Err(FeishuApiError::NotAllowed(_)) => {
                return Err(IntakeError::ReadOnlyFallback {
                    project_name,
                    form_url: binding.intake_form_url.clone().unwrap_or_else(|| binding.doc_url.clone()),
                });
            }
            Err(e) => return Err(IntakeError::Failed(format!("解析项目飞书知识库节点失败：{e}"))),
        }
    } else {
        binding.doc_token.clone()
    };

    let (table_id, table_name) = if !binding.table_id.is_empty() {
        (binding.table_id.clone(), binding.title.clone())
    } else {
        match api.list_bitable_tables(&app_token).await {
            Ok(tables) => match tables.into_iter().next() {
                Some(first) => first,
                None => return Err(IntakeError::Failed("项目飞书多维表下没有子表".into())),
            },
            Err(FeishuApiError::NotAllowed(_)) => {
                return Err(IntakeError::ReadOnlyFallback {
                    project_name,
                    form_url: binding.intake_form_url.clone().unwrap_or_else(|| binding.doc_url.clone()),
                });
            }
            Err(e) => return Err(IntakeError::Failed(format!("读取多维表子表失败：{e}"))),
        }
    };

    let fields_def = match api.list_bitable_fields(&app_token, &table_id).await {
        Ok(f) => f,
        Err(FeishuApiError::NotAllowed(_)) => {
            return Err(IntakeError::ReadOnlyFallback {
                project_name,
                form_url: binding.intake_form_url.clone().unwrap_or_else(|| binding.doc_url.clone()),
            });
        }
        Err(e) => return Err(IntakeError::Failed(format!("读取多维表字段失败：{e}"))),
    };
    let hint = BitableSchemaHint::from_fields(&fields_def);

    let mut fields = Map::new();
    let create_status_val = hint.resolve_status_value("create");
    let title_col = hint.title_field.clone().unwrap_or_else(|| "标题".into());
    let marker_column = hint.desc_field.clone().unwrap_or_else(|| title_col.clone());
    let status_col_opt = hint.status_field.clone();
    fields.insert(title_col, json!(title));
    if let Some(ref desc_col) = hint.desc_field {
        fields.insert(desc_col.clone(), json!(description));
    }
    if let Some(ref status_col) = status_col_opt {
        fields.insert(status_col.clone(), json!(create_status_val));
    }
    if let Some((ref rep_col, ftype)) = hint.reporter_field {
        if ftype == 11 && !reporter_open_id.is_empty() {
            fields.insert(rep_col.clone(), json!([{ "id": reporter_open_id }]));
        } else if !effective_reporter_name.is_empty() {
            fields.insert(rep_col.clone(), json!(effective_reporter_name));
        }
    }
    if let Some((ass_col, ftype)) =
        hint.resolve_assignee_field(binding.intake_config.field_mapping.assignee.as_deref())
        && let Some(aoid) = assignee_open_id.filter(|s| !s.is_empty())
    {
        if ftype == 11 {
            fields.insert(ass_col, json!([{ "id": aoid }]));
        } else if let Some(aname) = assignee_name.filter(|s| !s.is_empty()) {
            fields.insert(ass_col, json!(aname));
        }
    }
    // 协作单：人员列随建单直接写入全部成员；其他列型与只允许一人的列由建单后的整体回写处理
    let mut collab_written: Vec<String> = Vec::new();
    if let Some(split) = collab
        && let Some((col, 11)) = hint.resolve_assignee_field(binding.intake_config.field_mapping.assignee.as_deref())
    {
        let single = hint.find_field(&col).and_then(|f| f.raw_property.as_ref()).and_then(|p| p.get("multiple")).and_then(Value::as_bool)
            == Some(false);
        collab_written = split.parts.iter().take(if single { 1 } else { usize::MAX }).map(|p| p.open_id.clone()).collect();
        fields.insert(col, json!(collab_written.iter().map(|id| json!({"id": id})).collect::<Vec<_>>()));
    }

    // 解析版本/分组字段并按配置匹配既有选项、创建新选项或安全回退留空（不确定绝不乱填）
    let mut group_field: Option<String> = None;
    let mut group_value: Option<String> = None;
    let mut group_label: Option<String> = None;
    let mut group_notice: Option<String> = None;
    match plan_version_field_write(&hint, &binding.intake_config, &description) {
        VersionFieldPlan::WriteExisting {
            field_name,
            field_value,
            display_value,
            source_tag,
        } => {
            fields.insert(field_name.clone(), field_value);
            group_label = Some(match source_tag {
                Some(tag) => format!("{field_name}：{display_value}（{tag}）"),
                None => format!("{field_name}：{display_value}"),
            });
            group_field = Some(field_name);
            group_value = Some(display_value);
        }
        VersionFieldPlan::CreateAndWrite {
            field,
            option_name,
            source_tag,
        } => match api
            .add_bitable_field_option(&app_token, &table_id, &field, &option_name)
            .await
        {
            Ok(()) => {
                if let Some(val) = build_bitable_field_value(field.field_type, &option_name) {
                    fields.insert(field.field_name.clone(), val);
                    group_label = Some(match source_tag {
                        Some(tag) => format!("{}：{option_name}（{tag}·已新建选项）", field.field_name),
                        None => format!("{}：{option_name}（已新建选项）", field.field_name),
                    });
                    group_field = Some(field.field_name);
                    group_value = Some(option_name);
                }
            }
            Err(err) => {
                let src = source_tag.as_deref().unwrap_or("版本");
                let reason = match err {
                    FeishuApiError::NotAllowed(_) => "飞书应用缺少编辑表格字段权限".to_string(),
                    other => other.to_string().chars().take(80).collect(),
                };
                group_notice = Some(format!(
                    "{src}「{option_name}」在「{}」列自动创建选项失败（{reason}），已留空",
                    field.field_name
                ));
            }
        },
        VersionFieldPlan::FallbackEmpty { notice } => {
            group_notice = Some(notice);
        }
        VersionFieldPlan::Skip => {}
    }

    let write = operation
        .prepare(
            &hub.db(),
            0,
            &[&project_id, api.app_id(), &binding.id, &app_token, &table_id],
        )
        .map_err(fail)?;
    let record_id = match api
        .create_bitable_record(&app_token, &table_id, Value::Object(fields.clone()), &marker_column, &write)
        .await
    {
        Ok(rid) => rid,
        Err(FeishuApiError::Other(ref e)) if group_field.is_some() => {
            // 兜底：若因多维表受限单选列拒收分组值导致新建失败，剥离该分组列重试；若仍因受限状态列拒收，继续剥离状态列重试
            let gf = group_field.take().unwrap();
            let gv = group_value.take().unwrap_or_default();
            group_label = None;
            fields.remove(&gf);
            match api
                .create_bitable_record(&app_token, &table_id, Value::Object(fields.clone()), &marker_column, &write)
                .await
            {
                Ok(rid) => {
                    group_notice = Some(format!("写入「{gf}」选项「{gv}」被多维表拒绝，已回退留空"));
                    rid
                }
                Err(FeishuApiError::NotAllowed(_)) => {
                    return Err(IntakeError::ReadOnlyFallback {
                        project_name,
                        form_url: binding.intake_form_url.clone().unwrap_or_else(|| binding.doc_url.clone()),
                    });
                }
                Err(e2) if status_col_opt.is_some() => {
                    let mut fallback_fields = fields;
                    if let Some(ref sc) = status_col_opt {
                        fallback_fields.remove(sc.as_str());
                    }
                    match api
                        .create_bitable_record(&app_token, &table_id, Value::Object(fallback_fields), &marker_column, &write)
                        .await
                    {
                        Ok(rid) => {
                            group_notice = Some(format!("写入「{gf}」选项「{gv}」被多维表拒绝，已回退留空"));
                            rid
                        }
                        Err(FeishuApiError::NotAllowed(_)) => {
                            return Err(IntakeError::ReadOnlyFallback {
                                project_name,
                                form_url: binding.intake_form_url.clone().unwrap_or_else(|| binding.doc_url.clone()),
                            });
                        }
                        Err(e3) => {
                            return Err(IntakeError::Failed(format!(
                                "写入飞书多维表失败：{e}（剥离分组列与状态列重试亦失败：{e2} / {e3}）"
                            )));
                        }
                    }
                }
                Err(e2) => {
                    return Err(IntakeError::Failed(format!(
                        "写入飞书多维表失败：{e}（剥离分组列重试亦失败：{e2}）"
                    )));
                }
            }
        }
        Err(FeishuApiError::NotAllowed(_)) => {
            return Err(IntakeError::ReadOnlyFallback {
                project_name,
                form_url: binding.intake_form_url.clone().unwrap_or_else(|| binding.doc_url.clone()),
            });
        }
        Err(first_err) if status_col_opt.is_some() => {
            // 受限单选状态列拒绝未定义选项时剥离状态列降级重试一次，避免整条提单失败
            let mut fallback_fields = fields;
            if let Some(ref sc) = status_col_opt {
                fallback_fields.remove(sc.as_str());
            }
            match api
                .create_bitable_record(&app_token, &table_id, Value::Object(fallback_fields), &marker_column, &write)
                .await
            {
                Ok(rid) => rid,
                Err(FeishuApiError::NotAllowed(_)) => {
                    return Err(IntakeError::ReadOnlyFallback {
                        project_name,
                        form_url: binding.intake_form_url.clone().unwrap_or_else(|| binding.doc_url.clone()),
                    });
                }
                Err(e2) => return Err(IntakeError::Failed(format!("写入飞书多维表失败：{first_err}（降级重试亦失败：{e2}）"))),
            }
        }
        Err(e) => return Err(IntakeError::Failed(format!("写入飞书多维表失败：{e}"))),
    };

    write.save(&hub.db(), &record_id).map_err(fail)?;
    let ext_id = format!("{table_id}:{record_id}");
    let source_url = build_item_source_url(
        &binding.doc_url,
        FeishuDocType::Bitable,
        Some(&table_id),
        FeishuItemSource::Record,
        &ext_id,
    );
    let mut item_body = format!("{description}\n\n- 提出人：{effective_reporter_name}\n- 状态：待处理");
    if let (Some(gf), Some(gv)) = (group_field.as_deref(), group_value.as_deref()) {
        item_body.push_str(&format!("\n- {gf}：{gv}"));
    }
    let source_item = HubFeishuSourceItem {
        source_kind: "feishu_record".into(),
        source_ref: format!("{app_token}:{table_id}:{record_id}"),
        source_url: source_url.clone(),
        title: title.clone(),
        body: item_body,
        table_id: Some(table_id),
        table_name: Some(table_name),
        record_id: Some(record_id.clone()),
        assignee_open_ids: assignee_open_id
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.to_string()])
            .unwrap_or_default(),
        assignee_name: assignee_name.map(str::to_string),
        raw_assignee_name: assignee_name.map(str::to_string),
        reporter_name: (!effective_reporter_name.is_empty()).then(|| effective_reporter_name.clone()),
        reporter_open_id: (!reporter_open_id.is_empty()).then(|| reporter_open_id.to_string()),
        priority: None,
        feishu_status: Some("待处理".into()),
        is_closed: false,
        file_type: None,
    };

    // 协作单在写表后可能已被轮询抢先建单，此时直接沿用，避免按空负责人再同步一次
    let polled: Option<(String, i64)> = if collab.is_some() {
        hub.db()
            .query_row(
                "SELECT id, no FROM capsules WHERE project_id=?1 AND source_ref=?2",
                params![project_id, source_item.source_ref],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| IntakeError::Failed(e.to_string()))?
    } else {
        None
    };
    let (capsule_id, capsule_no) = match polled {
        Some(hit) => hit,
        None => {
            let summary = apply_source_items_with_options(
                hub,
                &project_id,
                &binding.id,
                &binding.title,
                &app_token,
                &[source_item],
                true,
            )
            .map_err(|e| IntakeError::Failed(e.1))?;
            (summary.last_capsule_id.unwrap_or_default(), summary.last_capsule_no.unwrap_or(0))
        }
    };
    let intended_oid = assignee_open_id.map(str::trim).filter(|s| !s.is_empty());
    let intended_name = assignee_name.map(str::trim).filter(|s| !s.is_empty());
    // 提单意图比绑定表用途更准：需求可能因缺少需求表而写进缺陷表
    let category = capsule_category::from_title(&title).or_else(|| category_of_kind(parsed.kind_hint));
    if !capsule_id.is_empty() {
        let db = hub.db();
        let existing: Option<String> = db
            .query_row("SELECT source_meta_json FROM capsules WHERE id=?1", [&capsule_id], |r| r.get(0))
            .optional()
            .ok()
            .flatten();
        let mut obj = existing
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        if !reporter_open_id.is_empty() {
            obj.insert("reporter_open_id".into(), json!(reporter_open_id));
        }
        if !effective_reporter_name.is_empty() {
            obj.insert("reporter_name".into(), json!(effective_reporter_name));
        }
        obj.insert("reporter_unbound".into(), json!(reporter_unbound));
        if let Some((ref rep_uid, _)) = bound_reporter {
            obj.insert("reporter_user_id".into(), json!(rep_uid));
        }
        if let Some(aoid) = intended_oid {
            obj.insert("intended_assignee_open_id".into(), json!(aoid));
        }
        if let Some(aname) = intended_name {
            obj.insert("intended_assignee_name".into(), json!(aname));
        }
        if let Some(ref gf) = group_field {
            obj.insert("group_field".into(), json!(gf));
        }
        if let Some(ref gv) = group_value {
            obj.insert("group_value".into(), json!(gv));
        }
        if let Some(ref gl) = group_label {
            obj.insert("group_label".into(), json!(gl));
        }
        if let Some(ref gn) = group_notice {
            obj.insert("group_notice".into(), json!(gn));
        }
        if let Some(ref qid) = quoted_message_id {
            obj.insert("quoted_message_id".into(), json!(qid));
        }
        if let Some(ref qp) = quote_plain {
            obj.insert("quote".into(), json!(qp));
        }
        if let Some(ref qs) = quoted_sender {
            obj.insert("quoted_sender".into(), json!(qs));
        }
        if let Some(ref qn) = quote_notice {
            obj.insert("quote_notice".into(), json!(qn));
        }
        obj.insert("writeback_enabled".into(), json!(binding.writeback_enabled));
        let bound_from_user = bound_reporter.as_ref().map(|(uid, _)| uid.as_str());
        if let Ok(encoded) = serde_json::to_string(&Value::Object(obj)) {
            let _ = db.execute(
                "UPDATE capsules
                 SET from_user=COALESCE(?7, from_user),
                     source_meta_json=?1,
                     reporter_open_id=COALESCE(NULLIF(?2,''), reporter_open_id),
                     reporter_name=COALESCE(NULLIF(?3,''), reporter_name),
                     intended_assignee_open_id=COALESCE(?4, intended_assignee_open_id),
                     category=COALESCE(?6, category)
                 WHERE id=?5",
                params![
                    encoded,
                    reporter_open_id,
                    effective_reporter_name,
                    intended_oid,
                    capsule_id,
                    category,
                    bound_from_user
                ],
            );
        }
    }
    if let Some(split) = collab {
        if capsule_id.is_empty() {
            return Err(IntakeError::Failed("需求已写入多维表，但未能生成协作单，请重发一次".into()));
        }
        {
            let mut conn = hub.db();
            let mut run = || -> rusqlite::Result<()> {
                let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                crate::collab::split_in_tx(
                    &tx,
                    &capsule_id,
                    &crate::collab::Intake {
                        split,
                        chat_id,
                        message_id,
                        reporter_open_id,
                        reporter_name: &effective_reporter_name,
                        written: collab_written.clone(),
                    },
                )?;
                if collab_written.len() < split.parts.len() {
                    enqueue_writeback_in_tx(&tx, &capsule_id, crate::collab::SYNC_STAGE, json!({}))?;
                }
                tx.commit()
            };
            run().map_err(|e| IntakeError::Failed(format!("生成子任务失败：{e}")))?;
        }
        hub.stream.notify_capsule_project(&project_id, Some(format!("#H-{capsule_no}")), now_ms(), "feishu-sync");
        hub.notify_writeback();
    }
    let (assigned_to_name, capsule_status, assignee_unbound) = {
        let db = hub.db();
        let row: Option<(Option<String>, String)> = db
            .query_row(
                "SELECT u.display_name, c.status FROM capsules c LEFT JOIN users u ON u.id = c.to_user WHERE c.id=?1",
                [&capsule_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
        match row {
            Some((to_name, st)) => {
                let unbound = intended_oid.is_some() && to_name.is_none();
                (to_name, st, unbound)
            }
            None => (None, "pool".into(), false),
        }
    };

    let outcome = IntakeOutcome {
        capsule_id,
        capsule_no,
        project_id,
        project_name,
        assigned_to_name,
        capsule_status,
        assignee_unbound,
        intended_assignee_open_id: intended_oid.map(str::to_string),
        intended_assignee_name: intended_name.map(str::to_string),
        source_url,
        title,
        description,
        group_field,
        group_value,
        group_label,
        group_notice,
        quote_notice,
        replayed: false,
        replayed_from_window: false,
        reporter_unbound,
        collab: collab.is_some(),
    };
    operation.finish(&hub.db(), &outcome).map_err(fail)?;
    Ok(outcome)
}

fn list_active_project_slugs(db: &Connection) -> Vec<String> {
    let Ok(mut st) = db.prepare(
        "SELECT slug, name FROM hub_projects
         WHERE archived_at IS NULL AND LOWER(slug) <> ?1
         ORDER BY created_at ASC LIMIT 10",
    ) else {
        return Vec::new();
    };
    st.query_map([projects::LEGACY_DEFAULT_PROJECT_SLUG], |r| {
        Ok(format!("`#{}`（{}）", r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })
    .ok()
    .map(|it| it.filter_map(Result::ok).collect())
    .unwrap_or_default()
}

// ---------------------------------------------------------------- Webhook 触发与 2 分钟兜底轮询

/// 收到飞书文档/多维表事件回调时，异步触发对应 `doc_token` 的项目源同步。
pub fn trigger_sync_for_doc_token(hub: Hub, doc_token: String) {
    if doc_token.is_empty() {
        return;
    }
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(async move {
        let Some(api) = hub.feishu_api() else {
            return;
        };
        let bindings: Vec<BindingRecord> = {
            let db = hub.db();
            let Ok(mut st) = db.prepare(&format!("{BINDING_SELECT} WHERE doc_token=?1")) else {
                return;
            };
            st.query_map([&doc_token], BindingRecord::from_row)
                .ok()
                .map(|it| it.filter_map(Result::ok).collect())
                .unwrap_or_default()
        };
        for b in bindings {
            let _ = sync_binding_with_api(&hub, &b, &api).await;
        }
    });
}

/// 启动 2 分钟定时兜底轮询任务，同步所有 `poll_enabled=1` 的活跃项目飞书源。
pub fn spawn_poll_loop(hub: Hub) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(POLL_INTERVAL_SECS));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await; // 跳过启动即刻触发
        loop {
            tick.tick().await;
            let Some(api) = hub.feishu_api() else {
                continue;
            };
            let bindings: Vec<BindingRecord> = {
                let db = hub.db();
                let closed: bool = db
                    .query_row("SELECT EXISTS(SELECT 1 FROM team_closure)", [], |r| r.get(0))
                    .unwrap_or(false);
                if closed {
                    break;
                }
                if crate::migration::is_write_frozen(&db) {
                    continue;
                }
                let Ok(mut st) = db.prepare(&format!(
                    "{BINDING_SELECT} WHERE poll_enabled=1 AND project_id IN (SELECT id FROM hub_projects WHERE archived_at IS NULL)"
                )) else {
                    continue;
                };
                st.query_map([], BindingRecord::from_row)
                    .ok()
                    .map(|it| it.filter_map(Result::ok).collect())
                    .unwrap_or_default()
            };
            for b in bindings {
                let _ = sync_binding_with_api(&hub, &b, &api).await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        extract::Path as AxumPath,
        http::HeaderMap,
        routing::{get, post, put},
    };
    use devpulse_feishu::ws::InboundMessage;
    use devpulse_feishu::{Brand, ChatKind, ChatPlace};
    use std::sync::{Arc, Mutex};

    fn auth_header(tok: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("authorization", format!("Bearer {tok}").parse().unwrap());
        h
    }

    #[test]
    fn release_voids_intended_assignee_but_keeps_group_intake_marker() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE capsules(id TEXT, body TEXT); INSERT INTO capsules VALUES('c','描述');").unwrap();
        let mut meta = json!({"intended_assignee_open_id": "ou_a", "intended_assignee_name": "甲"}).as_object().unwrap().clone();
        reset_released_snapshot_in_tx(&db, "c", &mut meta, &Value::Null).unwrap();
        assert_eq!(meta.get("intended_assignee_open_id"), Some(&Value::Null));
        assert_eq!(meta.get("intended_assignee_name"), Some(&Value::Null));

        let mut plain = Map::new();
        reset_released_snapshot_in_tx(&db, "c", &mut plain, &Value::Null).unwrap();
        assert!(plain.is_empty(), "非群提单不应凭空多出标记");
    }

    /// 列表页每行都会查评论与派活；一旦退回全表扫描，数据量放大 10 倍时单请求会到秒级。
    #[test]
    fn capsule_lists_never_scan_events_or_dispatches() {
        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let db = hub.db();
        let plan = |tail: &str| -> String {
            let mut st = db.prepare(&format!("EXPLAIN QUERY PLAN {} {tail}", crate::CAPSULE_SELECT)).unwrap();
            let rows = st.query_map([], |r| r.get::<_, String>(3)).unwrap();
            rows.collect::<Result<Vec<_>, _>>().unwrap().join("\n")
        };
        for (tail, index) in [
            ("WHERE c.to_user='u' ORDER BY c.updated_at DESC", "idx_capsules_to"),
            ("WHERE c.from_user='u' ORDER BY c.updated_at DESC", "idx_capsules_from"),
            ("WHERE c.status='pool' ORDER BY c.updated_at DESC", "idx_capsules_status"),
            ("ORDER BY c.updated_at DESC", "idx_capsules_updated"),
        ] {
            let p = plan(tail);
            assert!(p.contains(index), "{tail}\n{p}");
            assert!(p.contains("idx_capsule_events_capsule"), "{p}");
            assert!(!p.contains("SCAN capsule_events") && !p.contains("SCAN feishu_dispatches"), "{p}");
            assert!(!p.contains("USE TEMP B-TREE FOR ORDER BY"), "{tail}\n{p}");
        }
    }

    fn setup_team_with_project() -> (Hub, String, HeaderMap, HeaderMap, HeaderMap) {
        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let db = hub.db();
        db.execute("INSERT INTO users VALUES ('owner','owner','管理员','h','admin',1,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('alice','alice','爱丽丝','h','member',2,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('bob','bob','小博','h','member',3,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('charlie','charlie','局外人','h','member',4,NULL)", []).unwrap();
        db.execute(
            "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at) VALUES ('alice','ou_alice','爱丽丝',1,1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at) VALUES ('bob','ou_bob','小博',1,1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at) VALUES ('charlie','ou_charlie','局外人',1,1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('proj_pay','pay','支付网关','private','owner',1,1)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO hub_project_members VALUES ('proj_pay','owner','maintainer',1)", []).unwrap();
        db.execute("INSERT INTO hub_project_members VALUES ('proj_pay','alice','developer',1)", []).unwrap();
        db.execute("INSERT INTO hub_project_members VALUES ('proj_pay','bob','developer',1)", []).unwrap();
        let t_alice = hub.issue_token(&db, "alice", None).unwrap();
        let t_bob = hub.issue_token(&db, "bob", None).unwrap();
        let t_charlie = hub.issue_token(&db, "charlie", None).unwrap();
        drop(db);
        (hub, "proj_pay".into(), auth_header(&t_alice), auth_header(&t_bob), auth_header(&t_charlie))
    }

    #[test]
    fn legacy_capsules_not_null_to_user_migrates_losslessly_for_pool() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(
            "CREATE TABLE users (id TEXT PRIMARY KEY, username TEXT NOT NULL, display_name TEXT NOT NULL, password_hash TEXT NOT NULL, role TEXT NOT NULL, created_at INTEGER NOT NULL, last_seen INTEGER);
             CREATE TABLE invites (code TEXT PRIMARY KEY, created_by TEXT NOT NULL, role TEXT NOT NULL, max_uses INTEGER NOT NULL, used INTEGER NOT NULL DEFAULT 0, expires_at INTEGER NOT NULL, created_at INTEGER NOT NULL, revoked_at INTEGER);
             CREATE TABLE team_tasks (user_id TEXT NOT NULL, id TEXT NOT NULL, device TEXT, title TEXT NOT NULL, status TEXT NOT NULL, archived INTEGER NOT NULL DEFAULT 0, project_name TEXT, project_remote TEXT, last_activity_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, PRIMARY KEY (user_id, id));
             CREATE TABLE feishu_dispatches (id TEXT PRIMARY KEY, target_user_id TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
             CREATE TABLE capsules (
               id TEXT PRIMARY KEY, no INTEGER NOT NULL UNIQUE, from_user TEXT NOT NULL, to_user TEXT NOT NULL,
               title TEXT NOT NULL, body TEXT NOT NULL, project_remote TEXT, task_title TEXT, context_json TEXT,
               status TEXT NOT NULL DEFAULT 'open', created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL
             );
             CREATE TABLE capsule_events (
               id TEXT PRIMARY KEY, capsule_id TEXT NOT NULL REFERENCES capsules(id), user_id TEXT NOT NULL,
               kind TEXT NOT NULL, body TEXT NOT NULL, created_at INTEGER NOT NULL
             );
             INSERT INTO users VALUES ('u1','alice','Alice','h','admin',1,NULL);
             INSERT INTO users VALUES ('u2','bob','Bob','h','member',1,NULL);
             INSERT INTO capsules VALUES ('cap_old',1,'u1','u2','历史胶囊','正文',NULL,NULL,NULL,'open',100,100);
             INSERT INTO capsule_events VALUES ('ev_old','cap_old','u1','comment','老评论',101);",
        )
        .unwrap();

        projects::ensure_project_migrations(&conn).unwrap();
        ensure_m3_migrations(&mut conn).unwrap();
        ensure_m3_migrations(&mut conn).unwrap(); // 幂等

        // 历史胶囊与评论完整保留
        let old_title: String = conn.query_row("SELECT title FROM capsules WHERE id='cap_old'", [], |r| r.get(0)).unwrap();
        assert_eq!(old_title, "历史胶囊");
        let old_ev: String = conn.query_row("SELECT body FROM capsule_events WHERE id='ev_old'", [], |r| r.get(0)).unwrap();
        assert_eq!(old_ev, "老评论");

        // 新插入 to_user=NULL, status='pool' 必须成功
        conn.execute(
            "INSERT INTO capsules(id,no,from_user,to_user,title,body,status,source_kind,source_ref,created_at,updated_at)
             VALUES ('cap_pool',2,'feishu-sync',NULL,'待认领缺陷','','pool','feishu_record','app:tbl:rec1',200,200)",
            [],
        )
        .unwrap();

        let fk_violations: i64 = conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r.get(0)).unwrap();
        assert_eq!(fk_violations, 0);
    }

    #[test]
    fn feishu_source_sync_idempotent_assign_reassign_clear_and_close() {
        let (hub, pid, _alice_h, _bob_h, _charlie_h) = setup_team_with_project();

        let mk_item = |rec: &str, title: &str, open_ids: Vec<&str>, assignee_name: Option<&str>, closed: bool| HubFeishuSourceItem {
            source_kind: "feishu_record".into(),
            source_ref: format!("App1:tbl1:{rec}"),
            source_url: format!("https://acme.feishu.cn/base/App1?table=tbl1&record={rec}"),
            title: title.into(),
            body: "详情".into(),
            table_id: Some("tbl1".into()),
            table_name: Some("缺陷单".into()),
            record_id: Some(rec.into()),
            assignee_open_ids: open_ids.into_iter().map(str::to_string).collect(),
            assignee_name: assignee_name.map(str::to_string),
            raw_assignee_name: None,
            reporter_name: Some("产品小美".into()),
            reporter_open_id: None,
            priority: Some("P1".into()),
            feishu_status: Some(if closed { "已解决" } else { "待修复" }.into()),
            is_closed: closed,
            file_type: None,
        };

        // 1. 首次同步：无负责人入池；未绑定/非项目成员负责人（Opus C7）跳过不入池；已绑定项目成员直发定向胶囊；已关闭历史跳过
        let batch1 = vec![
            mk_item("r_pool", "无负责人 Bug", vec![], None, false),
            mk_item("r_unbound", "未绑定研发 Bug", vec!["ou_stranger"], Some("外包张三"), false),
            mk_item("r_unauth", "非项目成员 Bug", vec!["ou_charlie"], Some("局外人"), false),
            mk_item("r_alice", "指派给爱丽丝", vec!["ou_alice"], Some("爱丽丝"), false),
            mk_item("r_hist_closed", "历史已关闭", vec![], None, true),
        ];
        let s1 = apply_source_items(&hub, &pid, "bind_1", "支付缺陷表", "App1", &batch1).unwrap();
        assert_eq!(s1.created_pool, 1);
        assert_eq!(s1.created_directed, 1);
        assert_eq!(s1.skipped_closed, 3);

        // 校验未绑定与无权成员不会误入待认领池（C7）
        {
            let db = hub.db();
            let unbound_cnt: i64 = db
                .query_row(
                    "SELECT COUNT(*) FROM capsules WHERE source_ref IN ('App1:tbl1:r_unbound','App1:tbl1:r_unauth')",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(unbound_cnt, 0, "已有未绑定/非项目负责人的 Bug 不得误入待认领池");
        }

        // 2. 相同数据二次同步：严格幂等，零重复写
        let s2 = apply_source_items(&hub, &pid, "bind_1", "支付缺陷表", "App1", &batch1).unwrap();
        assert_eq!(s2.created_pool, 0);
        assert_eq!(s2.created_directed, 0);
        assert_eq!(s2.updated, 0);
        assert_eq!(s2.reassigned, 0);

        // 3. 飞书源头更新：
        // - r_pool 补填负责人 Bob -> pool 升级为 open
        // - r_alice 未接手状态下改派给 Bob -> 直接改派
        let batch3 = vec![
            mk_item("r_pool", "无负责人 Bug", vec!["ou_bob"], Some("小博"), false),
            mk_item("r_alice", "指派给爱丽丝", vec!["ou_bob"], Some("小博"), false),
        ];
        let s3 = apply_source_items(&hub, &pid, "bind_1", "支付缺陷表", "App1", &batch3).unwrap();
        assert_eq!(s3.reassigned, 2);
        {
            let db = hub.db();
            let (to_u, st): (Option<String>, String) = db
                .query_row("SELECT to_user, status FROM capsules WHERE source_ref='App1:tbl1:r_pool'", [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            assert_eq!(to_u.as_deref(), Some("bob"));
            assert_eq!(st, "open");
        }

        // 4. 飞书清空 r_pool（仍 open）负责人 -> 退回 pool；
        //    先将 r_alice 置为 accepted（Bob 处理中），飞书改派给 Alice -> 不抢夺、保留 accepted、追加一条交接评论
        hub.db()
            .execute("UPDATE capsules SET status='accepted' WHERE source_ref='App1:tbl1:r_alice'", [])
            .unwrap();
        let batch4 = vec![
            mk_item("r_pool", "无负责人 Bug", vec![], None, false),
            mk_item("r_alice", "指派给爱丽丝", vec!["ou_alice"], Some("爱丽丝"), false),
        ];
        let s4 = apply_source_items(&hub, &pid, "bind_1", "支付缺陷表", "App1", &batch4).unwrap();
        assert_eq!(s4.returned_to_pool, 1);
        assert_eq!(s4.handover_notified, 1);
        // 再次同步同一改派不重复刷交接评论
        let s4_dup = apply_source_items(&hub, &pid, "bind_1", "支付缺陷表", "App1", &batch4).unwrap();
        assert_eq!(s4_dup.handover_notified, 0);
        {
            let db = hub.db();
            let (to_pool, st_pool): (Option<String>, String) = db
                .query_row("SELECT to_user, status FROM capsules WHERE source_ref='App1:tbl1:r_pool'", [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            assert!(to_pool.is_none());
            assert_eq!(st_pool, "pool");
            let (to_acc, st_acc): (Option<String>, String) = db
                .query_row("SELECT to_user, status FROM capsules WHERE source_ref='App1:tbl1:r_alice'", [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            assert_eq!(to_acc.as_deref(), Some("bob"));
            assert_eq!(st_acc, "accepted");
        }

        // 5. 飞书状态变为已解决 -> 自动收敛为 done
        let batch5 = vec![mk_item("r_alice", "指派给爱丽丝", vec!["ou_alice"], Some("爱丽丝"), true)];
        let s5 = apply_source_items(&hub, &pid, "bind_1", "支付缺陷表", "App1", &batch5).unwrap();
        assert_eq!(s5.closed, 1);
        let st_done: String = hub
            .db()
            .query_row("SELECT status FROM capsules WHERE source_ref='App1:tbl1:r_alice'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(st_done, "done");
    }

    #[tokio::test]
    async fn concurrent_pool_claim_strictly_one_winner_and_one_409_conflict() {
        let (hub, pid, alice_h, bob_h, charlie_h) = setup_team_with_project();
        let item = HubFeishuSourceItem {
            source_kind: "feishu_record".into(),
            source_ref: "App1:tbl1:r_race".into(),
            source_url: "https://acme.feishu.cn/base/App1?table=tbl1&record=r_race".into(),
            title: "高并发抢单测试".into(),
            body: "只允许一人认领成功".into(),
            table_id: Some("tbl1".into()),
            table_name: Some("缺陷单".into()),
            record_id: Some("r_race".into()),
            assignee_open_ids: vec![],
            assignee_name: None,
            raw_assignee_name: None,
            reporter_name: Some("测试".into()),
            reporter_open_id: None,
            priority: Some("P0".into()),
            feishu_status: Some("待处理".into()),
            is_closed: false,
            file_type: None,
        };
        let summary = apply_source_items(&hub, &pid, "bind_1", "缺陷单", "App1", &[item]).unwrap();
        let cap_id = summary.last_capsule_id.unwrap();

        // 非项目成员 Charlie 访问待认领池与认领均被 403 拦截
        let list_forbid = crate::list_capsules(
            State(hub.clone()),
            charlie_h.clone(),
            axum::extract::Query(crate::BoxQuery { b: Some("pool".into()), project_id: Some(pid.clone()), ..Default::default() }),
        )
        .await
        .unwrap_err();
        assert_eq!(list_forbid.0, StatusCode::FORBIDDEN);
        let claim_forbid = crate::claim_capsule(State(hub.clone()), charlie_h, Path(cap_id.clone()))
            .await
            .unwrap_err();
        assert_eq!(claim_forbid.0, StatusCode::FORBIDDEN);

        // Alice 与 Bob 并发双抢同一池项 -> 严格 1 胜 1 个 409 CONFLICT
        let h1 = hub.clone();
        let h2 = hub.clone();
        let id1 = cap_id.clone();
        let id2 = cap_id.clone();
        let t1 = tokio::spawn(async move { crate::claim_capsule(State(h1), alice_h, Path(id1)).await });
        let t2 = tokio::spawn(async move { crate::claim_capsule(State(h2), bob_h, Path(id2)).await });
        let (r1, r2) = tokio::join!(t1, t2);
        let r1 = r1.unwrap();
        let r2 = r2.unwrap();
        match (r1, r2) {
            (Ok(win), Err(lose)) | (Err(lose), Ok(win)) => {
                assert_eq!(win["capsule"]["status"], "accepted");
                assert!(win["capsule"]["claimed_at"].as_i64().is_some());
                assert_eq!(lose.0, StatusCode::CONFLICT);
            }
            other => panic!("期望严格 1 胜 1 败(409)，实际：{other:?}"),
        }
    }

    #[tokio::test]
    async fn non_dev_intake_writes_feishu_bitable_and_claim_done_writeback_roundtrip() {
        assert_eq!(
            parse_intake_command("#pay 提单 支付宝回调超时"),
            Some(ParsedIntake { project_hint: Some("pay".into()), kind_hint: "buglist", text: "支付宝回调超时".into() })
        );
        assert_eq!(
            parse_intake_command("报bug #pay 订单号重复"),
            Some(ParsedIntake { project_hint: Some("pay".into()), kind_hint: "buglist", text: "订单号重复".into() })
        );

        let created_records = Arc::new(Mutex::new(Vec::<Value>::new()));
        let updated_records = Arc::new(Mutex::new(Vec::<Value>::new()));
        let sent_cards = Arc::new(Mutex::new(Vec::<Value>::new()));
        let readonly_mode = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let cr = created_records.clone();
        let ur = updated_records.clone();
        let sc = sent_cards.clone();
        let ro = readonly_mode.clone();

        let mock_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "tok_mock", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"field_name": "标题", "type": 1},
                                {"field_name": "描述", "type": 1},
                                {"field_name": "状态", "type": 3},
                                {"field_name": "负责人", "type": 11},
                                {"field_name": "提出人", "type": 1},
                                {"field_name": "处理说明", "type": 1}
                            ]
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
                post(move |Json(body): Json<Value>| {
                    let cr = cr.clone();
                    let ro = ro.clone();
                    async move {
                        if ro.load(std::sync::atomic::Ordering::SeqCst) {
                            return Json(json!({"code": 99991672, "msg": "no write permission"}));
                        }
                        cr.lock().unwrap().push(body);
                        Json(json!({"code": 0, "data": {"record": {"record_id": "rec_intake_1"}}}))
                    }
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records/{rid}",
                get({
                    let w = ur.clone();
                    move |AxumPath((_a, _t, rid)): AxumPath<(String, String, String)>| async move { crate::replay_written_record(&w, &rid) }
                })
                .put(move |AxumPath((_app, _tbl, rid)): AxumPath<(String, String, String)>, Json(body): Json<Value>| {
                    let ur = ur.clone();
                    async move {
                        ur.lock().unwrap().push(json!({"record_id": rid, "body": body}));
                        Json(json!({"code": 0, "data": {"record": {"record_id": rid}}}))
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reactions",
                post(|| async { Json(json!({"code": 0, "data": {"reaction_id": "rx_1"}})) }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}/reply",
                post(move |Json(body): Json<Value>| {
                    let sc = sc.clone();
                    async move {
                        sc.lock().unwrap().push(body);
                        Json(json!({"code": 0, "data": {"message_id": "om_receipt_1"}}))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock_app).await.unwrap() });

        let (hub, pid, alice_h, _bob_h, _charlie_h) = setup_team_with_project();
        let api = FeishuBotApi::with_base("cli_mock", "sec_mock", Brand::Feishu, format!("http://{addr}"));
        hub.bot.set_api_for_test(api.clone());

        // 为支付网关项目绑定飞书多维表并开启回写 + 配置只读降级收集表链接
        let now = now_ms();
        hub.db()
            .execute(
                "INSERT INTO hub_feishu_bindings
                 (id, project_id, doc_url, doc_type, doc_token, table_id, kind, title, intake_form_url, writeback_enabled, poll_enabled, created_by, created_at, updated_at)
                 VALUES ('bind_pay',?1,'https://acme.feishu.cn/base/AppPay?table=tblPay','bitable','AppPay','tblPay','buglist','支付缺陷表','https://acme.feishu.cn/share/base/form/shrcnPay',1,1,'owner',?2,?2)",
                params![pid, now],
            )
            .unwrap();

        // 1. 非开发（无 DevPulse 账号！）在飞书群 @机器人 #pay 提单
        let non_dev_msg = InboundMessage {
            event_id: "ev_pm_1".into(),
            message_id: "om_pm_1".into(),
            parent_id: None,
            place: ChatPlace { id: "oc_biz".into(), kind: ChatKind::Group, name: Some("产品反馈群".into()) },
            sender_open_id: "ou_pm_no_account".into(),
            sender_name: Some("产品小美".into()),
            sender_type: "user".into(),
            from_self: false,
            text: "#pay 提单 支付宝回调偶发 500 导致重复扣款".into(),
            mentions_bot: true,
            reply_to_bot: false,
            other_mentions: vec![],
            create_time_ms: now_ms(),
            segments: Vec::new(),
        };
        crate::feishu_bot::handle_hub_message_for_test(&hub, &api, non_dev_msg.clone()).await;
        crate::feishu_bot::handle_hub_message_for_test(&hub, &api, non_dev_msg).await;

        // 验证先写入飞书多维表
        {
            let recs = created_records.lock().unwrap();
            assert_eq!(recs.len(), 1);
            assert_eq!(recs[0]["fields"]["标题"], "支付宝回调偶发 500 导致重复扣款");
            assert_eq!(recs[0]["fields"]["状态"], "待处理");
            assert_eq!(recs[0]["fields"]["提出人"], "产品小美");
        }
        // 验证群里收到绿色回执卡片
        assert_eq!(sent_cards.lock().unwrap().len(), 1);

        // 2. 研发 Alice 查看项目待认领池 -> 看到刚入库的 #H-1
        let pool = crate::list_capsules(
            State(hub.clone()),
            alice_h.clone(),
            axum::extract::Query(crate::BoxQuery { b: Some("pool".into()), project_id: Some(pid.clone()), ..Default::default() }),
        )
        .await
        .unwrap();
        let list = pool["capsules"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        let cap_id = list[0]["id"].as_str().unwrap().to_string();
        assert_eq!(list[0]["status"], "pool");
        assert!(list[0]["to_user"].is_null());

        // 3. Alice 原子认领 -> 触发回写飞书（负责人=[ou_alice] + 状态=处理中）
        let claimed = crate::claim_capsule(State(hub.clone()), alice_h.clone(), Path(cap_id.clone()))
            .await
            .unwrap();
        assert_eq!(claimed["writeback"]["ok"], true);
        {
            let ups = updated_records.lock().unwrap();
            assert_eq!(ups.len(), 1);
            assert_eq!(ups[0]["record_id"], "rec_intake_1");
            assert_eq!(ups[0]["body"]["fields"]["负责人"][0]["id"], "ou_alice");
            assert_eq!(ups[0]["body"]["fields"]["状态"], "处理中");
        }

        // 4. Alice 标记完成并填写解决说明 -> 触发回写飞书（状态=待验收 + 处理说明）
        let done_res = crate::capsule_status(
            State(hub.clone()),
            alice_h,
            Path(cap_id),
            Json(crate::StatusReq {
                status: "done".into(),
                note: Some("已加分布式幂等锁并回归通过".into()),
            }),
        )
        .await
        .unwrap();
        assert_eq!(done_res["writeback"]["ok"], true);
        {
            let ups = updated_records.lock().unwrap();
            assert_eq!(ups.len(), 2);
            assert_eq!(ups[1]["body"]["fields"]["状态"], "待验收");
            assert_eq!(ups[1]["body"]["fields"]["处理说明"], "已加分布式幂等锁并回归通过");
        }

        // 5. 只读应用权限降级：返回收集表链接（ReadOnlyFallback）
        readonly_mode.store(true, std::sync::atomic::Ordering::SeqCst);
        let ro_intake = parse_intake_command("#pay 提单 测试只读降级").unwrap();
        let err = create_intake_from_feishu(&hub, &api, &ro_intake, "msg-ro_intake", "ou_pm_2", "测试同学", None, None)
            .await
            .unwrap_err();
        match err {
            IntakeError::ReadOnlyFallback { form_url, .. } => {
                assert_eq!(form_url, "https://acme.feishu.cn/share/base/form/shrcnPay");
            }
            other => panic!("期望 ReadOnlyFallback，实际：{other:?}"),
        }

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn unhinted_intake_never_lands_in_default_and_prefers_recent_user_project() {
        let mock_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "tok_mock", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": { "items": [{"field_name": "标题", "type": 1}, {"field_name": "描述", "type": 1}] }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
                post(|| async { Json(json!({"code": 0, "data": {"record": {"record_id": "rec_recent_1"}}})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock_app).await.unwrap() });

        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let api = FeishuBotApi::with_base("cli_mock", "sec_mock", Brand::Feishu, format!("http://{addr}"));
        let now = now_ms();
        {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('owner','owner','管理员','h','admin',1,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('alice','alice','爱丽丝','h','member',2,NULL)", []).unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at) VALUES ('alice','ou_alice','爱丽丝',1,1)",
                [],
            )
            .unwrap();
            // 仅保留的有数据 #default 且绑了飞书多维表
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('p_def','default','默认项目','private','owner',1,1)",
                [],
            )
            .unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('p_def','alice','developer',1)", []).unwrap();
            db.execute(
                "INSERT INTO hub_feishu_bindings(id,project_id,doc_url,doc_type,doc_token,table_id,kind,title,created_by,created_at,updated_at)
                 VALUES ('b_def','p_def','https://acme.feishu.cn/base/AppDef','bitable','AppDef','tblDef','buglist','默认缺陷表','owner',?1,?1)",
                [now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,created_at,updated_at)
                 VALUES ('c_def',1,'alice',NULL,'历史默认项','','p_def','pool',?1,?1)",
                [now],
            )
            .unwrap();
        }

        let unhinted = parse_intake_command("提单 支付按钮点击无响应").unwrap();
        assert!(unhinted.project_hint.is_none());

        // 1. 即使 #default 是唯一绑定飞书表的活跃项目且用户有其历史，未指定项目也绝不落入 #default
        let err1 = create_intake_from_feishu(&hub, &api, &unhinted, "msg-unhinted", "ou_alice", "爱丽丝", None, None)
            .await
            .unwrap_err();
        match err1 {
            IntakeError::ProjectNotFound { hint, available } => {
                assert!(hint.is_none());
                assert!(available.is_empty());
            }
            other => panic!("期望 ProjectNotFound（绝不落 #default），实际：{other:?}"),
        }

        // 2. 新增两个正常项目 #pay 与 #mall（均绑定飞书表）：
        //    - 无最近正常项目的用户未指定 #项目 -> 要求指定项目（候选不含 #default）
        {
            let db = hub.db();
            for (id, slug, name, app_tok) in [("p_pay", "pay", "支付网关", "AppPay"), ("p_mall", "mall", "商城系统", "AppMall")] {
                db.execute(
                    "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES (?1,?2,?3,'private','owner',10,10)",
                    params![id, slug, name],
                )
                .unwrap();
                db.execute("INSERT INTO hub_project_members VALUES (?1,'alice','developer',10)", [id]).unwrap();
                db.execute(
                    "INSERT INTO hub_feishu_bindings(id,project_id,doc_url,doc_type,doc_token,table_id,kind,title,created_by,created_at,updated_at)
                     VALUES (?1,?2,?3,'bitable',?4,'tbl1','buglist',?5,'owner',?6,?6)",
                    params![format!("b_{slug}"), id, format!("https://acme.feishu.cn/base/{app_tok}"), app_tok, name, now],
                )
                .unwrap();
            }
        }
        let err2 = create_intake_from_feishu(&hub, &api, &unhinted, "msg-unhinted", "ou_alice", "爱丽丝", None, None)
            .await
            .unwrap_err();
        match err2 {
            IntakeError::ProjectNotFound { hint, available } => {
                assert!(hint.is_none());
                assert_eq!(available.len(), 2);
                assert!(available.iter().all(|s| !s.contains("#default")));
            }
            other => panic!("期望多项目未指定时要求选项目，实际：{other:?}"),
        }

        // 3. Alice 最近在 #mall 活动过 -> 未指定 #项目 提单自动落最近项目 #mall
        hub.db()
            .execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,created_at,updated_at)
                 VALUES ('c_mall',2,'alice',NULL,'商城历史提单','','p_mall','pool',?1,?1)",
                [now + 10],
            )
            .unwrap();
        let outcome = create_intake_from_feishu(&hub, &api, &unhinted, "msg-unhinted", "ou_alice", "爱丽丝", None, None)
            .await
            .unwrap();
        assert_eq!(outcome.project_name, "商城系统");

        // 4. 自动类别：提单按意图；同步按标题前缀，其次绑定表用途；已有类别不覆盖
        let category = |source_ref: &str| -> Option<String> {
            hub.db().query_row("SELECT category FROM capsules WHERE source_ref=?1", [source_ref], |r| r.get(0)).unwrap()
        };
        assert_eq!(category("AppMall:tbl1:rec_recent_1").as_deref(), Some("bug"));
        let want = parse_intake_command("需求 #mall 支持批量导出").unwrap();
        create_intake_from_feishu(&hub, &api, &want, "msg-want", "ou_alice", "爱丽丝", None, None).await.unwrap();
        assert_eq!(category("AppMall:tbl1:rec_recent_1").as_deref(), Some("requirement"));
        let item = |rec: &str, title: &str| HubFeishuSourceItem {
            source_kind: "feishu_record".into(),
            source_ref: format!("AppMall:tbl1:{rec}"),
            source_url: String::new(),
            title: title.into(),
            body: String::new(),
            table_id: Some("tbl1".into()),
            table_name: None,
            record_id: Some(rec.into()),
            assignee_open_ids: vec![],
            assignee_name: None,
            raw_assignee_name: None,
            reporter_name: None,
            reporter_open_id: None,
            priority: None,
            feishu_status: None,
            is_closed: false,
            file_type: None,
        };
        let items = [item("r1", "白屏"), item("r2", "运维：扩容"), item("rec_recent_1", "支持批量导出")];
        apply_source_items(&hub, "p_mall", "b_mall", "商城系统", "AppMall", &items).unwrap();
        assert_eq!(category("AppMall:tbl1:r1").as_deref(), Some("bug"));
        assert_eq!(category("AppMall:tbl1:r2").as_deref(), Some("ops"));
        assert_eq!(category("AppMall:tbl1:rec_recent_1").as_deref(), Some("requirement"));

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn member_unbound_vs_self_bound_claim_writeback_populates_assignee() {
        use axum::{
            Router,
            extract::Path as AxumPath,
            routing::{get, post},
        };
        let updates = Arc::new(Mutex::new(Vec::<Value>::new()));
        let ur = updates.clone();
        let mock_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code":0,"tenant_access_token":"t_tok","expire":7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"field_name": "标题", "type": 1},
                                {"field_name": "状态", "type": 3},
                                {"field_name": "负责人", "type": 11}
                            ]
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records/{rid}",
                get({
                    let w = ur.clone();
                    move |AxumPath((_a, _t, rid)): AxumPath<(String, String, String)>| async move { crate::replay_written_record(&w, &rid) }
                })
                .put(move |AxumPath((_a, _t, rid)): AxumPath<(String, String, String)>, Json(body): Json<Value>| {
                    let ur = ur.clone();
                    async move {
                        ur.lock().unwrap().push(json!({"record_id": rid, "body": body}));
                        Json(json!({"code":0,"data":{"record":{"record_id": rid}}}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock_app).await.unwrap() });

        let (hub, pid, _alice_h, _bob_h, _charlie_h) = setup_team_with_project();
        let now = now_ms();
        let dave_h = {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('dave','dave','大卫','h','member',0,NULL)", []).unwrap();
            db.execute("INSERT INTO hub_project_members VALUES (?1,'dave','developer',1)", [&pid]).unwrap();
            db.execute(
                "INSERT INTO hub_feishu_bindings
                 (id, project_id, doc_url, doc_type, doc_token, table_id, kind, title, writeback_enabled, poll_enabled, created_by, created_at, updated_at)
                 VALUES ('bind_wb',?1,'https://acme.feishu.cn/base/AppWb?table=tblWb','bitable','AppWb','tblWb','buglist','缺陷表',1,1,'owner',?2,?2)",
                params![&pid, now],
            )
            .unwrap();
            for (cid, no, rid) in [("cap_unbound", 10, "rec_10"), ("cap_bound", 11, "rec_11")] {
                let meta = json!({
                    "binding_id": "bind_wb",
                    "app_token": "AppWb",
                    "table_id": "tblWb",
                    "record_id": rid,
                })
                .to_string();
                db.execute(
                    "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_ref,source_meta_json,created_at,updated_at)
                     VALUES (?1,?2,'owner',NULL,'缺陷项','',?3,'pool','feishu_bitable',?4,?5,?6,?6)",
                    params![cid, no, &pid, rid, meta, now],
                )
                .unwrap();
            }
            let tok = hub.issue_token(&db, "dave", None).unwrap();
            let mut h = HeaderMap::new();
            h.insert("authorization", format!("Bearer {tok}").parse().unwrap());
            h
        };
        let api = FeishuBotApi::with_base("cli_wb", "sec_wb", Brand::Feishu, format!("http://{addr}"));
        let admin_h = {
            let db = hub.db();
            let tok = hub.issue_token(&db, "owner", None).unwrap();
            let mut h = HeaderMap::new();
            h.insert("authorization", format!("Bearer {tok}").parse().unwrap());
            h
        };
        let _ = crate::feishu::save_config(
            State(hub.clone()),
            admin_h,
            Json(crate::feishu::SaveHubFeishuConfigReq {
                app_id: Some("cli_wb".into()),
                app_secret: Some("sec_wb".into()),
                verification_token: None,
                encrypt_key: None,
                clear_app_secret: false,
                clear_verification_token: false,
                clear_encrypt_key: false,
                ws_enabled: Some(false),
                brand: Some("feishu".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();

        // 1. Dave 尚未绑定飞书身份 -> 认领回写只写状态、标记 assignee_skipped=unbound
        let meta1 = json!({"binding_id":"bind_wb","app_token":"AppWb","table_id":"tblWb","record_id":"rec_10"});
        let wb1 = maybe_writeback_claim_with_api(&hub, Some(&api), "cap_unbound", &meta1, "dave", "大卫").await;
        assert_eq!(wb1["ok"], true);
        assert_eq!(wb1["assignee_written"], false);
        assert_eq!(wb1["assignee_skipped"], "unbound");
        {
            let ups = updates.lock().unwrap();
            assert_eq!(ups.len(), 1);
            assert!(ups[0]["body"]["fields"].get("负责人").is_none());
            assert_eq!(ups[0]["body"]["fields"]["状态"], "处理中");
        }

        // 2. Dave 通过 OAuth 自助绑定本人飞书身份（open_id = ou_dave_777）
        let started = crate::feishu::oauth_start(
            State(hub.clone()),
            dave_h.clone(),
            Json(crate::feishu::StartOAuthReq { redirect_uri: "http://127.0.0.1:17879/feishu/oauth/callback".into() }),
        )
        .await
        .unwrap();
        let state = started["state"].as_str().unwrap().to_string();
        let _ = crate::feishu::complete(
            hub.clone(),
            dave_h,
            crate::feishu::CompleteOAuthReq { state, code: "dave_code".into() },
            |_app, _sec, _redir, _code| async move {
                Ok(serde_json::from_value(json!({"open_id":"ou_dave_777","name":"大卫飞书"})).unwrap())
            },
        )
        .await
        .unwrap();

        // 3. 绑定后再次认领 -> 飞书多维表同时回写 负责人=[{id: ou_dave_777}] 与 状态=处理中
        let meta2 = json!({"binding_id":"bind_wb","app_token":"AppWb","table_id":"tblWb","record_id":"rec_11"});
        let wb2 = maybe_writeback_claim_with_api(&hub, Some(&api), "cap_bound", &meta2, "dave", "大卫").await;
        assert_eq!(wb2["ok"], true);
        assert_eq!(wb2["assignee_written"], true);
        assert!(wb2.get("assignee_skipped").is_none());
        {
            let ups = updates.lock().unwrap();
            assert_eq!(ups.len(), 2);
            assert_eq!(ups[1]["body"]["fields"]["负责人"][0]["id"], "ou_dave_777");
            assert_eq!(ups[1]["body"]["fields"]["状态"], "处理中");
        }

        srv.abort();
        let _ = srv.await;
    }

    #[test]
    fn f1_default_group_intake_parser_and_unbound_project_resolution() {
        assert_eq!(
            parse_default_group_intake("#pay 结算页白屏"),
            ParsedIntake { project_hint: Some("pay".into()), kind_hint: "buglist", text: "结算页白屏".into() }
        );
        assert_eq!(
            parse_default_group_intake("#pay 提单 结算页白屏"),
            ParsedIntake { project_hint: Some("pay".into()), kind_hint: "buglist", text: "结算页白屏".into() }
        );
        assert_eq!(
            parse_default_group_intake("/project pay 新增支持优惠券叠加"),
            ParsedIntake { project_hint: Some("pay".into()), kind_hint: "requirement", text: "新增支持优惠券叠加".into() }
        );
        assert_eq!(
            parse_default_group_intake("需求 #pay 支持批量导出"),
            ParsedIntake { project_hint: Some("pay".into()), kind_hint: "requirement", text: "支持批量导出".into() }
        );

        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let now = now_ms();
        {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('owner','owner','管理员','h','admin',1,NULL)", []).unwrap();
            for (id, slug, name, tok) in [("p_pay", "pay", "支付网关", "AppPay"), ("p_mall", "mall", "商城", "AppMall")] {
                db.execute(
                    "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES (?1,?2,?3,'team','owner',1,1)",
                    params![id, slug, name],
                )
                .unwrap();
                db.execute(
                    "INSERT INTO hub_feishu_bindings(id,project_id,doc_url,doc_type,doc_token,table_id,kind,title,created_by,created_at,updated_at)
                     VALUES (?1,?2,?3,'bitable',?4,'tbl1','buglist',?5,'owner',?6,?6)",
                    params![format!("b_{slug}"), id, format!("https://acme.feishu.cn/base/{tok}"), tok, name, now],
                )
                .unwrap();
            }
            // 未绑定提单人最近在 #mall 提过单 -> 未写 #项目 时自动命中 #mall
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,reporter_open_id,reporter_name,created_at,updated_at)
                 VALUES ('c_pm_1',1,'feishu-sync',NULL,'旧单','','p_mall','pool','ou_pm_99','产品小美',?1,?1)",
                [now],
            )
            .unwrap();
            let hit = resolve_intake_project(&db, None, None, "ou_pm_99").unwrap();
            assert_eq!(hit.0, "p_mall");

            // 群级默认项目绑定优先级高于最近提单记录
            db.execute(
                "INSERT INTO hub_feishu_chat_projects(chat_id,project_id,bound_by,updated_at) VALUES ('oc_pay_only','p_pay','owner',?1)",
                [now],
            )
            .unwrap();
            let hit_chat = resolve_intake_project(&db, None, Some("oc_pay_only"), "ou_pm_99").unwrap();
            assert_eq!(hit_chat.0, "p_pay");
        }
    }

    #[tokio::test]
    async fn f3_outbox_five_stage_writeback_anti_pingpong_release_reverse_card_and_soft_cancel_anti_zombie() {
        use axum::routing::patch;
        let put_calls: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let card_patches: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let force_400_on_status = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let pc = put_calls.clone();
        let cp = card_patches.clone();
        let f400 = force_400_on_status.clone();
        let mock_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code":0,"tenant_access_token":"t_f3","expire":7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"field_name": "标题", "type": 1},
                                {"field_name": "描述", "type": 1},
                                {
                                    "field_name": "状态",
                                    "type": 3,
                                    "property": {
                                        "options": [
                                            {"name": "待认领"},
                                            {"name": "进行中"},
                                            {"name": "已修复"},
                                            {"name": "作废"}
                                        ]
                                    }
                                },
                                {"field_name": "负责人", "type": 11},
                                {"field_name": "处理说明", "type": 1}
                            ]
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records/{rid}",
                get(|AxumPath((_a, _t, rid)): AxumPath<(String, String, String)>| async move {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "record": {
                                "record_id": rid,
                                "fields": {
                                    "标题": "支付页白屏",
                                    "描述": "初始描述\n\n[DevPulse:op_marker_xyz]"
                                }
                            }
                        }
                    }))
                })
                .put(move |AxumPath((_a, _t, rid)): AxumPath<(String, String, String)>, Json(body): Json<Value>| {
                    let pc = pc.clone();
                    let f400 = f400.clone();
                    async move {
                        let reject = f400.load(std::sync::atomic::Ordering::SeqCst)
                            && body.pointer("/fields/状态").is_some();
                        pc.lock().unwrap().push(json!({"record_id": rid, "body": body, "rejected": reject}));
                        if reject {
                            (
                                axum::http::StatusCode::BAD_REQUEST,
                                Json(json!({"code": 1254060, "msg": "InvalidParam: single select option rejected"})),
                            )
                        } else {
                            (
                                axum::http::StatusCode::OK,
                                Json(json!({"code": 0, "data": {"record": {"record_id": rid}}})),
                            )
                        }
                    }
                }),
            )
            .route(
                "/open-apis/im/v1/messages/{mid}",
                patch(move |AxumPath(mid): AxumPath<String>, Json(body): Json<Value>| {
                    let cp = cp.clone();
                    async move {
                        cp.lock().unwrap().push((mid, body));
                        Json(json!({"code": 0, "data": {}}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock_app).await.unwrap() });

        let (hub, pid, alice_h, _bob_h, _charlie_h) = setup_team_with_project();
        let owner_h = {
            let db = hub.db();
            let tok = hub.issue_token(&db, "owner", None).unwrap();
            auth_header(&tok)
        };
        let now = now_ms();
        // setup_team_with_project 已为 alice 绑定 ou_alice；让 Hub 内部反向改卡与 Outbox 指向本地 mock Feishu 服务
        let api = FeishuBotApi::with_base("cli_f3", "sec_f3", Brand::Feishu, format!("http://{addr}"));
        hub.bot.set_api_for_test(api.clone());

        // 1. 新建绑定默认 writeback_enabled = true（反序列化省略字段时默认为 true）
        let req_default: CreateBindingReq = serde_json::from_value(json!({
            "doc_url": "https://acme.feishu.cn/base/AppF3?table=tblF3",
            "kind": "buglist",
            "title": "缺陷表"
        }))
        .unwrap();
        assert!(req_default.writeback_enabled, "新建飞书源绑定默认应开启回写");
        let created_bind = create_binding(
            State(hub.clone()),
            owner_h.clone(),
            AxumPath(pid.clone()),
            Json(req_default),
        )
        .await
        .unwrap();
        let bind_id = created_bind["binding"]["id"].as_str().unwrap().to_string();
        assert_eq!(created_bind["binding"]["writeback_enabled"], true);

        // 2. 写入一条来自飞书的待认领项 + 绑定群卡片 feishu_capsule_cards
        let source_ref = "AppF3:tblF3:rec_f3_1";
        let meta = json!({
            "binding_id": bind_id,
            "app_token": "AppF3",
            "table_id": "tblF3",
            "record_id": "rec_f3_1",
            "writeback_enabled": true,
            "reporter_open_id": "ou_pm_1",
            "reporter_name": "产品小美"
        })
        .to_string();
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_ref,source_url,source_meta_json,reporter_open_id,reporter_name,created_at,updated_at)
                 VALUES ('cap_f3',30,'owner',NULL,'支付页白屏','初始描述',?1,'pool','feishu_record',?2,'https://acme.feishu.cn/base/AppF3?table=tblF3&record=rec_f3_1',?3,'ou_pm_1','产品小美',?4,?4)",
                params![&pid, source_ref, meta, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_capsule_cards
                 (capsule_id,project_id,chat_id,chat_type,source_message_id,card_message_id,reporter_open_id,reporter_name,card_stage,card_revision,updated_at)
                 VALUES ('cap_f3',?1,'oc_grp','group','om_src_f3','om_card_f3','ou_pm_1','产品小美','pool',1,?2)",
                params![&pid, now],
            )
            .unwrap();
        }

        // 3. 桌面端认领 -> 立即回写同义词「进行中」+ 负责人 ou_alice，并异步反向 PATCH 群卡片（S3）
        let claimed = crate::claim_capsule(
            State(hub.clone()),
            alice_h.clone(),
            AxumPath("cap_f3".into()),
        )
        .await
        .unwrap();
        assert_eq!(claimed["capsule"]["status"], "accepted");
        {
            let calls = put_calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0]["body"]["fields"]["状态"], "进行中");
            assert_eq!(calls[0]["body"]["fields"]["负责人"][0]["id"], "ou_alice");
        }

        // 3.1 Outbox 认领入队 + 防乒乓保护窗口：Outbox 尚未投递前，飞书 2 分钟轮询拉到旧的「待认领」记录，绝不能覆盖本地刚认领状态
        {
            let db = hub.db();
            let tx = db.unchecked_transaction().unwrap();
            enqueue_writeback_in_tx(
                &tx,
                "cap_f3",
                "claim",
                json!({"assignee_open_id": "ou_alice", "assignee_name": "爱丽丝"}),
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let stale_poll = HubFeishuSourceItem {
            source_kind: "feishu_record".into(),
            source_ref: source_ref.into(),
            source_url: "https://acme.feishu.cn/base/AppF3?table=tblF3&record=rec_f3_1".into(),
            title: "支付页白屏".into(),
            body: "初始描述".into(),
            table_id: Some("tblF3".into()),
            table_name: Some("缺陷表".into()),
            record_id: Some("rec_f3_1".into()),
            assignee_open_ids: vec![],
            assignee_name: None,
            raw_assignee_name: None,
            reporter_name: Some("产品小美".into()),
            reporter_open_id: None,
            priority: None,
            feishu_status: Some("待认领".into()),
            is_closed: false,
            file_type: None,
        };
        let _ = apply_source_items(&hub, &pid, &bind_id, "缺陷表", "AppF3", &[stale_poll.clone()]).unwrap();
        {
            let db = hub.db();
            let (st, to_u): (String, Option<String>) = db
                .query_row("SELECT status, to_user FROM capsules WHERE id='cap_f3'", [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            assert_eq!(st, "accepted", "防乒乓保护窗口内轮询不得回退已认领状态");
            assert_eq!(to_u.as_deref(), Some("alice"));
        }
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 1);
        {
            let calls = put_calls.lock().unwrap();
            assert_eq!(calls.last().unwrap()["body"]["fields"]["状态"], "进行中");
            assert_eq!(calls.last().unwrap()["body"]["fields"]["负责人"][0]["id"], "ou_alice");
        }

        // 4. 补充说明 Outbox -> 必须插在 [DevPulse:op_marker_xyz] 之前，严守不破坏幂等标记
        {
            let db = hub.db();
            let tx = db.unchecked_transaction().unwrap();
            enqueue_writeback_in_tx(
                &tx,
                "cap_f3",
                "supplement",
                json!({"actor_name": "产品小美", "text": "iOS 17.4 稳定复现"}),
            )
            .unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 1);
        {
            let calls = put_calls.lock().unwrap();
            let desc = calls.last().unwrap()["body"]["fields"]["描述"].as_str().unwrap();
            assert!(desc.contains("iOS 17.4 稳定复现"));
            assert!(desc.ends_with("[DevPulse:op_marker_xyz]"));
        }

        // 5. 桌面端点击「释放回待认领池」POST /api/capsules/{id}/release（含在途分析 dispatch 取消）
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO feishu_dispatches(id,target_user_id,sender_open_id,chat_id,chat_type,message_id,prompt,mode,capsule_id,status,created_at,updated_at)
                 VALUES ('fd_f3_run','alice','ou_pm_1','oc_grp','group','om_in_f3','分析','analysis','cap_f3','running',?1,?1)",
                [now],
            )
            .unwrap();
        }
        let released = crate::release_capsule(
            State(hub.clone()),
            alice_h.clone(),
            AxumPath("cap_f3".into()),
        )
        .await
        .unwrap();
        assert_eq!(released["capsule"]["status"], "pool");
        assert_eq!(released["writeback_queued"], true);
        {
            let db = hub.db();
            let (st, to_u): (String, Option<String>) = db
                .query_row("SELECT status, to_user FROM capsules WHERE id='cap_f3'", [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            assert_eq!(st, "pool");
            assert!(to_u.is_none());
            let action_cnt: i64 = db
                .query_row("SELECT COUNT(*) FROM feishu_dispatch_actions WHERE dispatch_id='fd_f3_run' AND decision='cancel'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(action_cnt, 1, "释放时应向桌面端排队 cancel 动作");
        }
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 1);
        {
            let calls = put_calls.lock().unwrap();
            let last = calls.last().unwrap();
            assert_eq!(last["body"]["fields"]["状态"], "待认领");
            assert_eq!(last["body"]["fields"]["负责人"], json!([]));
        }

        // 6. 再次认领 + 桌面端标记 done（模拟受限单选表 400 自动剥离状态列重试成功）
        let _ = crate::claim_capsule(State(hub.clone()), alice_h.clone(), AxumPath("cap_f3".into()))
            .await
            .unwrap();
        force_400_on_status.store(true, std::sync::atomic::Ordering::SeqCst);
        let done_res = crate::capsule_status(
            State(hub.clone()),
            alice_h.clone(),
            AxumPath("cap_f3".into()),
            Json(crate::StatusReq { status: "done".into(), note: Some("已修复空指针".into()) }),
        )
        .await
        .unwrap();
        assert_eq!(done_res["writeback"]["ok"], true);
        force_400_on_status.store(false, std::sync::atomic::Ordering::SeqCst);
        {
            let calls = put_calls.lock().unwrap();
            let last = calls.last().unwrap();
            assert_eq!(last["rejected"], false, "400 后应自动剥离状态列重试并成功写入处理说明");
            assert!(last["body"]["fields"].get("状态").is_none());
            assert!(last["body"]["fields"]["处理说明"].as_str().unwrap().contains("已修复空指针"));
        }

        // 7. 飞书源池项软取消防复活：重新入池 -> 管理员 DELETE -> status='cancelled' + cancel 回写；
        //    之后 2 分钟轮询再次同步该记录，严禁复活！
        {
            let db = hub.db();
            db.execute("UPDATE capsules SET status='pool', to_user=NULL WHERE id='cap_f3'", []).unwrap();
        }
        let del_res = crate::delete_capsule(
            State(hub.clone()),
            owner_h.clone(),
            AxumPath("cap_f3".into()),
        )
        .await
        .unwrap();
        assert_eq!(del_res["soft_cancelled"], true);
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 1);
        {
            let calls = put_calls.lock().unwrap();
            assert_eq!(calls.last().unwrap()["body"]["fields"]["状态"], "作废");
        }
        // 模拟 2 分钟轮询再次扫到同一条未关闭多维表记录 -> 绝不复活
        let _ = apply_source_items(&hub, &pid, &bind_id, "缺陷表", "AppF3", &[stale_poll]).unwrap();
        {
            let db = hub.db();
            let st: String = db
                .query_row("SELECT status FROM capsules WHERE id='cap_f3'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(st, "cancelled", "飞书源软取消后 2 分钟轮询绝不允许僵尸复活");
        }

        // 8. 手工池项 DELETE 仍物理删除
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,created_at,updated_at)
                 VALUES ('cap_manual_del',31,'owner',NULL,'手工池项','',?1,'pool','manual',?2,?2)",
                params![&pid, now],
            )
            .unwrap();
        }
        let del_manual = crate::delete_capsule(
            State(hub.clone()),
            owner_h,
            AxumPath("cap_manual_del".into()),
        )
        .await
        .unwrap();
        assert_eq!(del_manual["soft_cancelled"], false);
        {
            let db = hub.db();
            let exists: bool = db
                .query_row("SELECT EXISTS(SELECT 1 FROM capsules WHERE id='cap_manual_del')", [], |r| r.get(0))
                .unwrap();
            assert!(!exists);
        }

        // 9. 等待异步反向改卡任务完成，确认飞书群卡片确实收到 PATCH 更新（认领/释放/完成/软取消）
        tokio::time::sleep(Duration::from_millis(80)).await;
        {
            let patches = card_patches.lock().unwrap();
            assert!(patches.len() >= 4, "桌面端认领/释放/完成/软取消应触发反向 PATCH 改卡，实际={}", patches.len());
            assert!(patches.iter().all(|(mid, _)| mid == "om_card_f3"));
        }

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn intake_version_group_matching_creation_default_and_uncertainty_guard() {
        use devpulse_feishu::intake_fields::{IntakeFieldConfig, IntakeFieldMapping, MissingOptionPolicy};

        let (hub, pid, _alice_h, _bob_h, _charlie_h) = setup_team_with_project();
        let owner_tok = hub.issue_token(&hub.db(), "owner", None).unwrap();
        let owner_h = auth_header(&owner_tok);

        let created_records = Arc::new(Mutex::new(Vec::<Value>::new()));
        let field_updates = Arc::new(Mutex::new(Vec::<Value>::new()));
        let deny_field_update = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let rec_seq = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        let cr = created_records.clone();
        let fu = field_updates.clone();
        let dfu = deny_field_update.clone();
        let rseq = rec_seq.clone();

        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async {
                    Json(json!({"code": 0, "tenant_access_token": "tok_ver", "expire": 7200}))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "has_more": false,
                            "items": [
                                {"field_id": "fld_title", "field_name": "标题", "type": 1},
                                {"field_id": "fld_desc", "field_name": "描述", "type": 1},
                                {"field_id": "fld_status", "field_name": "状态", "type": 3, "property": {"options": [{"id": "s1", "name": "待处理"}]}},
                                {"field_id": "fld_group", "field_name": "归属迭代", "type": 3, "property": {"options": [
                                    {"id": "opt_10", "name": "v1.0", "color": 1},
                                    {"id": "opt_11", "name": "1.1", "color": 2}
                                ]}},
                                {"field_id": "fld_rep", "field_name": "提出人", "type": 1}
                            ]
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields/{fid}",
                put(move |Json(body): Json<Value>| {
                    let fu = fu.clone();
                    let dfu = dfu.clone();
                    async move {
                        if dfu.load(std::sync::atomic::Ordering::SeqCst) {
                            return Json(json!({"code": 99991672, "msg": "permission denied"}));
                        }
                        fu.lock().unwrap().push(body);
                        Json(json!({"code": 0, "data": {}}))
                    }
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
                post(move |Json(body): Json<Value>| {
                    let cr = cr.clone();
                    let rseq = rseq.clone();
                    async move {
                        let n = rseq.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                        cr.lock().unwrap().push(body);
                        Json(json!({"code": 0, "data": {"record": {"record_id": format!("rec_v_{n}")}}}))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = FeishuBotApi::with_base("cli_ver", "sec_ver", Brand::Feishu, format!("http://{addr}"));

        // 1. 通过接口创建带字段映射与默认分组的项目飞书源绑定
        let created = create_binding(
            State(hub.clone()),
            owner_h.clone(),
            AxumPath(pid.clone()),
            Json(CreateBindingReq {
                doc_url: "https://acme.feishu.cn/base/AppVer?table=tbl_ver".into(),
                kind: Some("buglist".into()),
                title: Some("版本缺陷表".into()),
                intake_form_url: None,
                writeback_enabled: true,
                poll_enabled: true,
                intake_config: Some(IntakeFieldConfig {
                    default_group: Some("v1.0".into()),
                    on_missing_option: MissingOptionPolicy::FallbackEmpty,
                    field_mapping: IntakeFieldMapping {
                        version: Some("归属迭代".into()),
                        priority: None,
                        assignee: None,
                    },
                    ..Default::default()
                }),
            }),
        )
        .await
        .unwrap();
        let bind_id = created["binding"]["id"].as_str().unwrap().to_string();
        assert_eq!(created["binding"]["intake_config"]["default_group"], "v1.0");
        assert_eq!(created["binding"]["intake_config"]["field_mapping"]["version"], "归属迭代");
        assert_eq!(created["binding"]["intake_config"]["on_missing_option"], "fallback_empty");

        // 1b. 验证字段读取辅助接口
        let binding = load_binding(&hub.db(), &bind_id).unwrap().unwrap();
        let inspected = inspect_binding_fields_with_api(&binding, &api).await.unwrap();
        assert_eq!(inspected["detected"]["version"], "归属迭代");
        assert_eq!(inspected["fields"].as_array().unwrap().len(), 5);

        // 2. 文本含 v1.1 -> 规范化命中已有选项 "1.1"
        let p1 = parse_default_group_intake("#pay v1.1 结算页按钮错位");
        let o1 = create_intake_from_feishu(&hub, &api, &p1, "msg_v1", "ou_pm", "产品小美", None, None)
            .await
            .unwrap();
        assert_eq!(o1.group_field.as_deref(), Some("归属迭代"));
        assert_eq!(o1.group_value.as_deref(), Some("1.1"));
        assert_eq!(o1.group_label.as_deref(), Some("归属迭代：1.1"));
        assert!(o1.group_notice.is_none());
        assert_eq!(created_records.lock().unwrap().last().unwrap()["fields"]["归属迭代"], "1.1");

        // 3. 文本含 v1.9（选项不存在 + fallback_empty）-> 分组留空 + 卡片注明原因
        let p2 = parse_default_group_intake("#pay v1.9 退款回调超时");
        let o2 = create_intake_from_feishu(&hub, &api, &p2, "msg_v2", "ou_pm", "产品小美", None, None)
            .await
            .unwrap();
        assert!(o2.group_value.is_none());
        assert!(o2.group_notice.as_deref().unwrap().contains("v1.9"));
        assert!(o2.group_notice.as_deref().unwrap().contains("留空"));
        assert!(created_records.lock().unwrap().last().unwrap()["fields"].get("归属迭代").is_none());

        // 4. 文本不含版本标记 -> 使用项目默认分组 v1.0
        let p3 = parse_default_group_intake("#pay 登录页样式错乱");
        let o3 = create_intake_from_feishu(&hub, &api, &p3, "msg_v3", "ou_pm", "产品小美", None, None)
            .await
            .unwrap();
        assert_eq!(o3.group_value.as_deref(), Some("v1.0"));
        assert!(o3.group_label.as_deref().unwrap().contains("默认"));
        assert_eq!(created_records.lock().unwrap().last().unwrap()["fields"]["归属迭代"], "v1.0");

        // 5. 文本出现多版本冲突 -> 不乱填（也不强套默认分组）并在卡片注明
        let p4 = parse_default_group_intake("#pay v1.0 升级到 v1.1 报错");
        let o4 = create_intake_from_feishu(&hub, &api, &p4, "msg_v4", "ou_pm", "产品小美", None, None)
            .await
            .unwrap();
        assert!(o4.group_value.is_none());
        assert!(o4.group_notice.as_deref().unwrap().contains("多个不同版本标记"));
        assert!(created_records.lock().unwrap().last().unwrap()["fields"].get("归属迭代").is_none());

        // 6. 切换策略为 create -> 选项不存在时自动创建并写入
        let _ = update_binding(
            State(hub.clone()),
            owner_h.clone(),
            AxumPath((pid.clone(), bind_id.clone())),
            Json(UpdateBindingReq {
                intake_config: Some(IntakeFieldConfig {
                    default_group: Some("v1.0".into()),
                    on_missing_option: MissingOptionPolicy::Create,
                    field_mapping: IntakeFieldMapping {
                        version: Some("归属迭代".into()),
                        priority: None,
                        assignee: None,
                    },
                    ..Default::default()
                }),
                ..Default::default()
            }),
        )
        .await
        .unwrap();

        let p5 = parse_default_group_intake("#pay v1.9 新功能导出异常");
        let o5 = create_intake_from_feishu(&hub, &api, &p5, "msg_v5", "ou_pm", "产品小美", None, None)
            .await
            .unwrap();
        assert_eq!(o5.group_value.as_deref(), Some("v1.9"));
        assert!(o5.group_label.as_deref().unwrap().contains("已新建选项"));
        assert_eq!(field_updates.lock().unwrap().len(), 1);
        assert_eq!(created_records.lock().unwrap().last().unwrap()["fields"]["归属迭代"], "v1.9");

        // 7. create 模式下若飞书拒绝改表结构 -> 优雅降级留空且不阻断提单，并在卡片注明
        deny_field_update.store(true, std::sync::atomic::Ordering::SeqCst);
        let p6 = parse_default_group_intake("#pay v2.0 导出超时");
        let o6 = create_intake_from_feishu(&hub, &api, &p6, "msg_v6", "ou_pm", "产品小美", None, None)
            .await
            .unwrap();
        assert!(o6.group_value.is_none());
        assert!(o6.group_notice.as_deref().unwrap().contains("自动创建选项失败"));
        assert!(created_records.lock().unwrap().last().unwrap()["fields"].get("归属迭代").is_none());

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn status_semantic_group_auto_detect_on_bind_and_lifecycle_sync() {
        let (hub, pid, _alice_h, _bob_h, _charlie_h) = setup_team_with_project();
        let owner_tok = hub.issue_token(&hub.db(), "owner", None).unwrap();
        let owner_h = auth_header(&owner_tok);

        let created_records = Arc::new(Mutex::new(Vec::<Value>::new()));
        let updated_records = Arc::new(Mutex::new(Vec::<Value>::new()));
        let rec_seq = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let cr = created_records.clone();
        let ur = updated_records.clone();
        let rseq = rec_seq.clone();

        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async {
                    Json(json!({"code": 0, "tenant_access_token": "tok_stgrp", "expire": 7200}))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|AxumPath((_app, tbl)): AxumPath<(String, String)>| async move {
                    if tbl == "tbl_uncertain" {
                        return Json(json!({
                            "code": 0,
                            "data": {
                                "has_more": false,
                                "items": [
                                    {"field_id": "f1", "field_name": "标题", "type": 1},
                                    {"field_id": "f2", "field_name": "描述", "type": 1},
                                    {"field_id": "f3", "field_name": "分组", "type": 3, "property": {"options": [
                                        {"id": "c1", "name": "前端"},
                                        {"id": "c2", "name": "后端"}
                                    ]}}
                                ]
                            }
                        }));
                    }
                    Json(json!({
                        "code": 0,
                        "data": {
                            "has_more": false,
                            "items": [
                                {"field_id": "f1", "field_name": "标题", "type": 1},
                                {"field_id": "f2", "field_name": "描述", "type": 1},
                                {"field_id": "f3", "field_name": "负责人", "type": 11},
                                {"field_id": "f4", "field_name": "分组", "type": 3, "property": {"options": [
                                    {"id": "s1", "name": "待实现"},
                                    {"id": "s2", "name": "进行中"},
                                    {"id": "s3", "name": "已实现"},
                                    {"id": "s4", "name": "已通过"},
                                    {"id": "s5", "name": "已取消"}
                                ]}},
                                {"field_id": "f5", "field_name": "处理说明", "type": 1}
                            ]
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
                post(move |Json(body): Json<Value>| {
                    let cr = cr.clone();
                    let rseq = rseq.clone();
                    async move {
                        let n = rseq.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                        cr.lock().unwrap().push(body);
                        Json(json!({"code": 0, "data": {"record": {"record_id": format!("rec_st_{n}")}}}))
                    }
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records/{rid}",
                put(move |Json(body): Json<Value>| {
                    let ur = ur.clone();
                    async move {
                        ur.lock().unwrap().push(body);
                        Json(json!({"code": 0, "data": {}}))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = FeishuBotApi::with_base("cli_st", "sec_st", Brand::Feishu, format!("http://{addr}"));

        // 1. 绑定状态类多维表时自动识别出分组字段与状态语义及阶段映射
        let created = create_binding_with_api(
            &hub,
            Some(&api),
            &owner_h,
            &pid,
            CreateBindingReq {
                doc_url: "https://acme.feishu.cn/base/AppSt?table=tbl_status".into(),
                kind: Some("buglist".into()),
                title: Some("状态分组缺陷表".into()),
                intake_form_url: None,
                writeback_enabled: true,
                poll_enabled: true,
                intake_config: None,
            },
        )
        .await
        .unwrap();
        let ic = &created["binding"]["intake_config"];
        assert_eq!(ic["group_semantic"], "status");
        assert_eq!(ic["field_mapping"]["version"], "分组");
        assert_eq!(ic["status_mapping"]["initial"], "待实现");
        assert_eq!(ic["status_mapping"]["in_progress"], "进行中");
        assert_eq!(ic["status_mapping"]["done"], "已实现");
        assert_eq!(ic["status_mapping"]["cancelled"], "已取消");
        assert_eq!(ic["detected_group"]["semantic"], "status");

        // 2. 群提单（即使文本带 v1.1）也按状态类初始状态写入「待实现」
        let parsed = parse_default_group_intake("#pay v1.1 结算按钮无响应");
        let outcome = create_intake_from_feishu(&hub, &api, &parsed, "msg_st_1", "ou_pm", "产品小美", None, None)
            .await
            .unwrap();
        assert_eq!(outcome.group_field.as_deref(), Some("分组"));
        assert_eq!(outcome.group_value.as_deref(), Some("待实现"));
        assert!(outcome.group_label.as_deref().unwrap().contains("初始状态"));
        assert_eq!(created_records.lock().unwrap().last().unwrap()["fields"]["分组"], "待实现");

        // 3. 生命周期流转同步更新分组值：claim -> 进行中、release -> 待实现、done -> 已实现、cancel -> 已取消
        {
            let mut conn = hub.db();
            let tx = conn.transaction().unwrap();
            enqueue_writeback_in_tx(&tx, &outcome.capsule_id, "claim", json!({
                "assignee_open_id": "ou_alice",
                "assignee_name": "爱丽丝"
            })).unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 1);
        assert_eq!(updated_records.lock().unwrap().last().unwrap()["fields"]["分组"], "进行中");

        {
            let mut conn = hub.db();
            let tx = conn.transaction().unwrap();
            enqueue_writeback_in_tx(&tx, &outcome.capsule_id, "release", json!({})).unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 1);
        assert_eq!(updated_records.lock().unwrap().last().unwrap()["fields"]["分组"], "待实现");

        {
            let mut conn = hub.db();
            let tx = conn.transaction().unwrap();
            enqueue_writeback_in_tx(&tx, &outcome.capsule_id, "done", json!({"note": "已修复"})).unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 1);
        assert_eq!(updated_records.lock().unwrap().last().unwrap()["fields"]["分组"], "已实现");

        {
            let mut conn = hub.db();
            let tx = conn.transaction().unwrap();
            enqueue_writeback_in_tx(&tx, &outcome.capsule_id, "cancel", json!({"actor_name": "产品小美"})).unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 1);
        assert_eq!(updated_records.lock().unwrap().last().unwrap()["fields"]["分组"], "已取消");

        // 4. 语义不确定表（分组=前端/后端）：绑定时不猜语义（保持 auto + detected_group.semantic=uncertain）；
        //    用户不选时提单以空分组兜底、不阻塞提单，并在卡片注明
        let pid2 = "proj_unc".to_string();
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES (?1,'unc','未定语义项目','private','owner',2,2)",
                [&pid2],
            ).unwrap();
            db.execute("INSERT INTO hub_project_members VALUES (?1,'owner','maintainer',2)", [&pid2]).unwrap();
        }
        let created_unc = create_binding_with_api(
            &hub,
            Some(&api),
            &owner_h,
            &pid2,
            CreateBindingReq {
                doc_url: "https://acme.feishu.cn/base/AppUnc?table=tbl_uncertain".into(),
                kind: Some("buglist".into()),
                title: Some("分类缺陷表".into()),
                intake_form_url: None,
                writeback_enabled: true,
                poll_enabled: true,
                intake_config: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(created_unc["binding"]["intake_config"]["group_semantic"], "auto");
        assert_eq!(created_unc["binding"]["intake_config"]["detected_group"]["semantic"], "uncertain");

        let parsed_unc = parse_default_group_intake("#unc v1.1 页面样式异常");
        let outcome_unc = create_intake_from_feishu(&hub, &api, &parsed_unc, "msg_unc_1", "ou_pm", "产品小美", None, None)
            .await
            .unwrap();
        assert!(outcome_unc.group_value.is_none(), "语义不确定时应以空分组兜底，不乱填也不阻塞提单");
        assert!(outcome_unc.group_notice.as_deref().unwrap().contains("语义不明确"));
        assert!(created_records.lock().unwrap().last().unwrap()["fields"].get("分组").is_none());

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn writeback_keeps_retrying_transient_and_parks_permanent_failures() {
        assert!(is_permanent_writeback_error("回写失败：飞书接口调用失败：/x: HTTP 400, code 1254043: RecordIdNotFound"));
        assert!(is_permanent_writeback_error("飞书应用权限不足或可用范围受限：/x: code 91403: Forbidden"));
        assert!(!is_permanent_writeback_error("code 1254060: 选项不符（降级重试亦失败：/x 请求失败：timeout）"));
        assert!(!is_permanent_writeback_error("飞书接口调用失败：/x: HTTP 400, code 1254291: Write conflict"));

        // mode: 0=服务端错误 1=记录不存在 2=成功
        let mode = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let m = mode.clone();
        let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
            let m = m.clone();
            async move {
                if req.uri().path().contains("tenant_access_token") {
                    return Json(json!({"code": 0, "tenant_access_token": "t", "expire": 7200}));
                }
                if req.method() == axum::http::Method::GET {
                    return Json(json!({"code": 0, "data": {"items": [{"field_name": "状态", "type": 1}]}}));
                }
                Json(match m.load(std::sync::atomic::Ordering::SeqCst) {
                    0 => json!({"code": 1255001, "msg": "InternalError"}),
                    1 => json!({"code": 1254043, "msg": "RecordIdNotFound"}),
                    _ => json!({"code": 0, "data": {}}),
                })
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = FeishuBotApi::with_base("cli_rt", "sec_rt", Brand::Feishu, base);
        let (hub, pid, alice_h, _, _) = setup_team_with_project();
        let now = now_ms();
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,created_at,updated_at)
                 VALUES ('cap_rt',991,'alice','alice','t','b',?1,'done',?2,?2)",
                params![pid, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO bitable_writeback_outbox(id,capsule_id,source_ref,app_token,table_id,record_id,stage,payload_json,next_retry_at,created_at,updated_at)
                 VALUES ('ob','cap_rt','ref','app','tbl','rec','done','{}',0,?1,?1)",
                [now],
            )
            .unwrap();
        }
        let row = || -> Option<(i64, i64, Option<i64>)> {
            hub.db()
                .query_row("SELECT attempts,next_retry_at,blocked_at FROM bitable_writeback_outbox WHERE id='ob'", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .optional()
                .unwrap()
        };
        let last = || -> Value {
            let raw: String = hub.db().query_row("SELECT source_meta_json FROM capsules WHERE id='cap_rt'", [], |r| r.get(0)).unwrap();
            serde_json::from_str::<Value>(&raw).unwrap()["last_writeback"].clone()
        };
        for n in 1..=8 {
            hub.db().execute("UPDATE bitable_writeback_outbox SET next_retry_at=0", []).unwrap();
            assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 1);
            assert_eq!(row().unwrap().0, n, "飞书短时故障不得丢弃回写");
        }
        assert!(row().unwrap().1 - now_ms() > 3_000_000, "退避延长到小时级");
        assert_eq!(last()["state"], "retrying");

        mode.store(1, std::sync::atomic::Ordering::SeqCst);
        hub.db().execute("UPDATE bitable_writeback_outbox SET next_retry_at=0", []).unwrap();
        drain_writeback_outbox_once(&hub, &api).await;
        assert!(row().unwrap().2.is_some());
        assert_eq!(last()["state"], "blocked");
        hub.db().execute("UPDATE bitable_writeback_outbox SET next_retry_at=0", []).unwrap();
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 0, "待处理项不自动重试");

        mode.store(2, std::sync::atomic::Ordering::SeqCst);
        let r = crate::retry_capsule_writeback(State(hub.clone()), alice_h.clone(), AxumPath("cap_rt".into())).await.unwrap();
        assert_eq!(r["queued"], 1);
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 1);
        assert!(row().is_none());
        assert_eq!(last()["ok"], true);
        assert!(crate::retry_capsule_writeback(State(hub.clone()), alice_h, AxumPath("cap_rt".into())).await.is_err());
        srv.abort();
    }

    #[tokio::test]
    async fn win_repro_iteration_group_backlog_cancel_degrade_and_comment_writeback() {
        use axum::routing::{get, post};
        use devpulse_feishu::Brand;
        use std::sync::{Arc, Mutex as StdMutex};

        let (hub, pid, _alice_h, _bob_h, _charlie_h) = setup_team_with_project();
        let owner_tok = hub.issue_token(&hub.db(), "owner", None).unwrap();
        let owner_h = auth_header(&owner_tok);
        {
            let db = hub.db();
            db.execute(
                "INSERT OR REPLACE INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
                 VALUES ('owner','ou_owner','成员甲',1,1)",
                [],
            )
            .unwrap();
        }

        let created_records: Arc<StdMutex<Vec<Value>>> = Arc::new(StdMutex::new(Vec::new()));
        let updated_records: Arc<StdMutex<Vec<Value>>> = Arc::new(StdMutex::new(Vec::new()));
        let comment_replies: Arc<StdMutex<Vec<(String, String, Value)>>> = Arc::new(StdMutex::new(Vec::new()));
        let stored_desc: Arc<StdMutex<String>> = Arc::new(StdMutex::new("初始描述\n\n[DevPulse:op_keep_win]".into()));

        let cr = created_records.clone();
        let ur = updated_records.clone();
        let rp = comment_replies.clone();
        let sd_get = stored_desc.clone();
        let sd_put = stored_desc.clone();

        let app = axum::Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "t-win", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables",
                get(|| async {
                    Json(json!({"code": 0, "data": {"items": [{"table_id": "tbl_req", "name": "需求管理"}], "has_more": false}}))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"field_id": "f1", "field_name": "需求名称", "type": 1},
                                {"field_id": "f2", "field_name": "需求描述", "type": 1},
                                {"field_id": "f3", "field_name": "负责人", "type": 11},
                                {"field_id": "f4", "field_name": "状态", "type": 3, "property": {"options": [
                                    {"id": "s1", "name": "待讨论"},
                                    {"id": "s2", "name": "待处理"},
                                    {"id": "s3", "name": "开发中"},
                                    {"id": "s4", "name": "已完成"}
                                ]}},
                                {"field_id": "f5", "field_name": "迭代版本", "type": 3, "property": {"options": [
                                    {"id": "v1", "name": "v1.0"},
                                    {"id": "v2", "name": "v1.1"},
                                    {"id": "v3", "name": "待排期"}
                                ]}}
                            ],
                            "has_more": false
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
                post(move |Json(body): Json<Value>| {
                    let cr = cr.clone();
                    async move {
                        let idx = {
                            let mut g = cr.lock().unwrap();
                            g.push(body);
                            g.len()
                        };
                        Json(json!({"code": 0, "data": {"record": {"record_id": format!("rec_win_{idx}")}}}))
                    }
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records/{rid}",
                get(move || {
                    let sd_get = sd_get.clone();
                    async move {
                        let d = sd_get.lock().unwrap().clone();
                        Json(json!({"code": 0, "data": {"record": {"record_id": "rec_win_1", "fields": {"需求描述": d}}}}))
                    }
                })
                .put(move |Json(body): Json<Value>| {
                    let ur = ur.clone();
                    let sd_put = sd_put.clone();
                    async move {
                        // 模拟真实飞书受限单选表：状态列无「已取消」选项时拒收
                        if body.pointer("/fields/状态").and_then(Value::as_str) == Some("已取消") {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(json!({"code": 1254060, "msg": "SingleSelect option not found: 已取消"})),
                            );
                        }
                        if let Some(d) = body.pointer("/fields/需求描述").and_then(Value::as_str) {
                            *sd_put.lock().unwrap() = d.to_string();
                        }
                        ur.lock().unwrap().push(body);
                        (StatusCode::OK, Json(json!({"code": 0, "data": {}})))
                    }
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments/{cid}/replies",
                post(move |Path((token, cid)): Path<(String, String)>, Json(body): Json<Value>| {
                    let rp = rp.clone();
                    async move {
                        rp.lock().unwrap().push((token, cid, body));
                        Json(json!({"code": 0, "data": {"reply_id": "rep_1"}}))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = FeishuBotApi::with_base("cli_win", "sec_win", Brand::Feishu, format!("http://{addr}"));

        // 1. 迭代版本含 v1.0 / v1.1 / 待排期 -> 自动识别为版本类且默认填「待排期」，不再空分组
        let created = create_binding_with_api(
            &hub,
            Some(&api),
            &owner_h,
            &pid,
            CreateBindingReq {
                doc_url: "https://acme.feishu.cn/base/AppWin?table=tbl_req".into(),
                kind: Some("requirement".into()),
                title: Some("需求管理".into()),
                intake_form_url: None,
                writeback_enabled: true,
                poll_enabled: true,
                intake_config: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(created["binding"]["intake_config"]["group_semantic"], "version");
        assert_eq!(created["binding"]["intake_config"]["default_group"], "待排期");

        let parsed_no_ver = parse_default_group_intake("#pay 提单 WIN-FS27 飞书回写验收");
        let out1 = create_intake_from_feishu(&hub, &api, &parsed_no_ver, "msg_win_1", "ou_owner", "成员甲", None, None)
            .await
            .unwrap();
        assert_eq!(out1.group_field.as_deref(), Some("迭代版本"));
        assert_eq!(out1.group_value.as_deref(), Some("待排期"));
        assert!(out1.group_notice.is_none());
        assert_eq!(created_records.lock().unwrap()[0]["fields"]["迭代版本"], "待排期");

        let parsed_v11 = parse_default_group_intake("#pay v1.1 结算按钮错位");
        let out2 = create_intake_from_feishu(&hub, &api, &parsed_v11, "msg_win_2", "ou_owner", "成员甲", None, None)
            .await
            .unwrap();
        assert_eq!(out2.group_value.as_deref(), Some("v1.1"));
        assert_eq!(created_records.lock().unwrap()[1]["fields"]["迭代版本"], "v1.1");

        // 2. 胶囊评论回写（桌面端回复自动入队 supplement 回写多维表描述列且保留 [DevPulse:...]）
        {
            let mut conn = hub.db();
            let tx = conn.transaction().unwrap();
            assert!(enqueue_writeback_in_tx(
                &tx,
                &out1.capsule_id,
                "supplement",
                json!({"actor_name": "成员甲", "text": "已补充复现步骤"}),
            )
            .unwrap());
            tx.commit().unwrap();
        }
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 1);
        let desc_after_comment = stored_desc.lock().unwrap().clone();
        assert!(desc_after_comment.contains("[补充 · 成员甲] 已补充复现步骤"), "{desc_after_comment}");
        assert!(desc_after_comment.ends_with("[DevPulse:op_keep_win]"), "{desc_after_comment}");

        // 3. 取消回写：即使多维表状态列无「已取消」选项且无备注列，仍降级把终态取消留痕写入描述列并记录 last_writeback
        {
            let mut conn = hub.db();
            let tx = conn.transaction().unwrap();
            assert!(enqueue_writeback_in_tx(
                &tx,
                &out1.capsule_id,
                "cancel",
                json!({"actor_name": "成员甲"}),
            )
            .unwrap());
            tx.commit().unwrap();
        }
        let mut wb_rx = hub.stream.subscribe();
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 1);
        let mut saw_wb_signal = false;
        while let Ok(sig) = wb_rx.try_recv() {
            if let crate::stream::BroadcastSignal::ProjectSignal { topic, .. } = sig
                && topic == "capsules.updated"
            {
                saw_wb_signal = true;
            }
        }
        assert!(saw_wb_signal, "取消回写完成后应广播 capsules.updated 刷新详情元信息");
        let desc_after_cancel = stored_desc.lock().unwrap().clone();
        assert!(desc_after_cancel.contains("[已取消 · 成员甲]"), "{desc_after_cancel}");
        assert!(desc_after_cancel.ends_with("[DevPulse:op_keep_win]"), "{desc_after_cancel}");
        let meta_after_cancel: Value = {
            let db = hub.db();
            let raw: String = db
                .query_row("SELECT source_meta_json FROM capsules WHERE id=?1", [&out1.capsule_id], |r| r.get(0))
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        assert_eq!(meta_after_cancel["last_writeback"]["ok"], true);
        assert_eq!(meta_after_cancel["last_writeback"]["stage"], "cancel");
        assert_eq!(meta_after_cancel["last_writeback"]["desc_marked"], true);
        assert_eq!(meta_after_cancel["last_writeback"]["degraded"], true);

        // 4. 飞书文档评论来源胶囊（source_ref = "DocWin:comment:cmt_42"）支持全生命周期评论回写
        let comment_binding_id = created["binding"]["id"].as_str().unwrap().to_string();
        let comment_cap_id = "cap_cmt_42".to_string();
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_ref,source_meta_json,created_at,updated_at)
                 VALUES (?1,99,'owner','owner','文档评论@我','请修复登录',?3,'accepted','feishu_mention','DocWin:comment:cmt_42',?2,1,1)",
                params![
                    comment_cap_id,
                    json!({
                        "binding_id": comment_binding_id,
                        "app_token": "DocWin",
                        "comment_id": "cmt_42",
                        "file_type": "docx",
                        "writeback_enabled": true,
                    })
                    .to_string(),
                    pid,
                ],
            )
            .unwrap();
        }
        {
            let mut conn = hub.db();
            let tx = conn.transaction().unwrap();
            assert!(enqueue_writeback_in_tx(
                &tx,
                &comment_cap_id,
                "supplement",
                json!({"actor_name": "成员甲", "text": "已在桌面端修复并提交"}),
            )
            .unwrap());
            assert!(enqueue_writeback_in_tx(
                &tx,
                &comment_cap_id,
                "done",
                json!({"note": "请验收"}),
            )
            .unwrap());
            tx.commit().unwrap();
        }
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 2);
        let replies = comment_replies.lock().unwrap();
        assert_eq!(replies.len(), 2);
        assert_eq!(replies[0].0, "DocWin");
        assert_eq!(replies[0].1, "cmt_42");
        assert!(replies[0].2["content"]["elements"][0]["text_run"]["text"]
            .as_str()
            .unwrap()
            .contains("[DevPulse · 成员甲] 已在桌面端修复并提交"));
        assert!(replies[1].2["content"]["elements"][0]["text_run"]["text"]
            .as_str()
            .unwrap()
            .contains("[DevPulse] 已完成（待验收）：请验收"));

        srv.abort();
        let _ = srv.await;
    }

    #[test]
    fn parses_outbox_backoff_override_with_safe_fallback() {
        assert_eq!(parse_outbox_backoff_ms(None), OUTBOX_BACKOFF_MS.to_vec());
        assert_eq!(parse_outbox_backoff_ms(Some("")), OUTBOX_BACKOFF_MS.to_vec());
        assert_eq!(parse_outbox_backoff_ms(Some("5,abc")), OUTBOX_BACKOFF_MS.to_vec());
        assert_eq!(parse_outbox_backoff_ms(Some("100, 250, 500")), vec![100, 250, 500]);
    }

    #[tokio::test]
    async fn multi_subtable_bitable_binding_syncs_bug_subtable_and_degrades_bitable_comment_99992402() {
        use axum::routing::patch;
        let (hub, pid, _alice_h, bob_h, _charlie_h) = setup_team_with_project();
        let owner_tok = hub.issue_token(&hub.db(), "owner", None).unwrap();
        let owner_h = auth_header(&owner_tok);

        let bitable_comment_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let bcc = bitable_comment_calls.clone();
        let global_comments = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let gc = global_comments.clone();
        let solved_patches = Arc::new(Mutex::new(Vec::<(String, String, Value)>::new()));
        let sp = solved_patches.clone();

        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "tok_multi", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/AppMulti/tables",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"table_id": "tbl_req", "name": "需求管理"},
                                {"table_id": "tbl_bug", "name": "Bug列表"}
                            ],
                            "has_more": false
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/AppMulti/tables/{tbl}/fields",
                get(|AxumPath(tbl): AxumPath<String>| async move {
                    if tbl == "tbl_bug" {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "items": [
                                    {"field_id": "f1", "field_name": "标题", "type": 1},
                                    {"field_id": "f2", "field_name": "描述", "type": 1},
                                    {"field_id": "f3", "field_name": "状态", "type": 3},
                                    {"field_id": "f4", "field_name": "测试人", "type": 11},
                                    {"field_id": "f5", "field_name": "负责人", "type": 11}
                                ],
                                "has_more": false
                            }
                        }))
                    } else {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "items": [
                                    {"field_id": "f1", "field_name": "标题", "type": 1},
                                    {"field_id": "f2", "field_name": "状态", "type": 3},
                                    {"field_id": "f3", "field_name": "负责人", "type": 11}
                                ],
                                "has_more": false
                            }
                        }))
                    }
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/AppMulti/tables/{tbl}/records",
                get(|AxumPath(tbl): AxumPath<String>| async move {
                    if tbl == "tbl_bug" {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "items": [{
                                    "record_id": "rec_bug_1",
                                    "fields": {
                                        "标题": "支付页刷新白屏",
                                        "描述": "测试已复现，等待研发认领",
                                        "状态": "待修复",
                                        "测试人": [{"id": "ou_alice", "name": "爱丽丝"}]
                                    }
                                }],
                                "has_more": false
                            }
                        }))
                    } else {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "items": [{
                                    "record_id": "rec_req_1",
                                    "fields": {
                                        "标题": "支持导出对账单",
                                        "状态": "待排期"
                                    }
                                }],
                                "has_more": false
                            }
                        }))
                    }
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments",
                get(move |AxumPath(token): AxumPath<String>| {
                    let bcc = bcc.clone();
                    async move {
                        if token == "AppMulti" {
                            bcc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(json!({"code": 99992402, "msg": "field validation failed"})),
                            );
                        }
                        (StatusCode::OK, Json(json!({"code": 0, "data": {"items": [], "has_more": false}})))
                    }
                })
                .post(move |AxumPath(token): AxumPath<String>, Json(body): Json<Value>| {
                    let gc = gc.clone();
                    async move {
                        gc.lock().unwrap().push((token, body));
                        (StatusCode::OK, Json(json!({"code": 0, "data": {"comment_id": "cmt_fb_1"}})))
                    }
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments/{cid}/replies",
                post(|| async {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({
                            "code": 99992402,
                            "msg": "field validation failed",
                            "error": {"field_violations": [{"field": "path", "description": "POST replies not supported"}]}
                        })),
                    )
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments/{cid}",
                patch(move |AxumPath((token, cid)): AxumPath<(String, String)>, Json(body): Json<Value>| {
                    let sp = sp.clone();
                    async move {
                        sp.lock().unwrap().push((token, cid, body));
                        Json(json!({"code": 0, "data": {}}))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = FeishuBotApi::with_base("cli_multi", "sec_multi", Brand::Feishu, format!("http://{addr}"));

        // 1. 绑定带 ?table=tbl_req 的常见飞书多维表链接（默认复制链接均带首个子表 table= 参数）
        let created = create_binding_with_api(
            &hub,
            Some(&api),
            &owner_h,
            &pid,
            CreateBindingReq {
                doc_url: "https://acme.feishu.cn/base/AppMulti?table=tbl_req&view=vew1".into(),
                kind: Some("requirement".into()),
                title: Some("项目管理多维表".into()),
                intake_form_url: None,
                writeback_enabled: true,
                poll_enabled: true,
                intake_config: None,
            },
        )
        .await
        .unwrap();
        let bid = created["binding"]["id"].as_str().unwrap().to_string();
        let binding = load_binding(&hub.db(), &bid).unwrap().unwrap();

        // 2. 执行同步：同时拉取「需求管理」与「Bug列表」两个子表；真实尝试查询多维表 Drive 评论并在服务端返回 99992402 时优雅降级不报错
        let summary = sync_binding_with_api(&hub, &binding, &api).await.unwrap();
        assert_eq!(summary.fetched_items, 2);
        assert_eq!(summary.created_pool, 2);
        assert_eq!(summary.created_directed, 0);
        assert_eq!(bitable_comment_calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // 3. 验证 Bug 子表记录已进待认领池，且未因「测试人=爱丽丝」被误指派，类别自动标为 bug
        let pool = crate::list_capsules(
            State(hub.clone()),
            bob_h.clone(),
            Query(crate::BoxQuery { b: Some("pool".into()), project_id: Some(pid.clone()), ..Default::default() }),
        )
        .await
        .unwrap();
        let caps = pool["capsules"].as_array().unwrap();
        assert_eq!(caps.len(), 2);
        let bug_cap = caps.iter().find(|c| c["title"] == "支付页刷新白屏").expect("Bug 子表记录必须进入待认领池");
        assert_eq!(bug_cap["status"], "pool");
        assert!(bug_cap["to_user"].is_null());
        assert_eq!(bug_cap["category"], "bug");
        let req_cap = caps.iter().find(|c| c["title"] == "支持导出对账单").expect("需求子表记录进入待认领池");
        assert_eq!(req_cap["category"], "requirement");

        // 4. 飞书文档评论回写遇到 POST .../replies 99992402 时，自动降级调用官方 POST .../comments（添加全文评论）并在 done 时 PATCH 标记已解决
        let cmt_bind_id = "bind_docx_99992402".to_string();
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO hub_feishu_bindings
                 (id, project_id, doc_url, doc_type, doc_token, table_id, kind, title, writeback_enabled, poll_enabled, created_by, created_at, updated_at)
                 VALUES (?1,?2,'https://acme.feishu.cn/docx/doxcnDoc99','docx','doxcnDoc99','','doc','需求评审文档',1,1,'owner',1,1)",
                params![cmt_bind_id, pid],
            )
            .unwrap();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_ref,source_meta_json,created_at,updated_at)
                 VALUES ('cap_cmt_fb',188,'owner','owner','文档评论@我','请处理',?1,'accepted','feishu_mention','doxcnDoc99:comment:cmt_99',?2,1,1)",
                params![
                    pid,
                    json!({
                        "binding_id": cmt_bind_id,
                        "app_token": "doxcnDoc99",
                        "comment_id": "cmt_99",
                        "file_type": "docx",
                        "writeback_enabled": true,
                    })
                    .to_string(),
                ],
            )
            .unwrap();
        }
        {
            let mut conn = hub.db();
            let tx = conn.transaction().unwrap();
            assert!(enqueue_writeback_in_tx(
                &tx,
                "cap_cmt_fb",
                "supplement",
                json!({"actor_name": "爱丽丝", "text": "已定位原因"}),
            )
            .unwrap());
            assert!(enqueue_writeback_in_tx(
                &tx,
                "cap_cmt_fb",
                "done",
                json!({"note": "已修复待验收"}),
            )
            .unwrap());
            tx.commit().unwrap();
        }
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 2);
        {
            let gc_guard = global_comments.lock().unwrap();
            assert_eq!(gc_guard.len(), 2);
            assert_eq!(gc_guard[0].0, "doxcnDoc99");
            assert!(gc_guard[0]
                .1
                .pointer("/reply_list/replies/0/content/elements/0/text_run/text")
                .and_then(Value::as_str)
                .unwrap()
                .contains("[DevPulse · 爱丽丝] 已定位原因"));
            assert!(gc_guard[1]
                .1
                .pointer("/reply_list/replies/0/content/elements/0/text_run/text")
                .and_then(Value::as_str)
                .unwrap()
                .contains("[DevPulse] 已完成（待验收）：已修复待验收"));
        }
        {
            let sp_guard = solved_patches.lock().unwrap();
            assert_eq!(sp_guard.len(), 1);
            assert_eq!(sp_guard[0].0, "doxcnDoc99");
            assert_eq!(sp_guard[0].1, "cmt_99");
            assert_eq!(sp_guard[0].2["is_solved"], true);
        }
        let meta_fb: Value = {
            let db = hub.db();
            let raw: String = db
                .query_row("SELECT source_meta_json FROM capsules WHERE id='cap_cmt_fb'", [], |r| r.get(0))
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        assert_eq!(meta_fb["last_writeback"]["ok"], true);
        assert_eq!(meta_fb["last_writeback"]["mode"], "global_comment_fallback");

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn bitable_drive_at_comment_generates_capsule_and_supports_writeback_h21_chain() {
        use axum::routing::patch;
        let (hub, pid, alice_h, bob_h, _charlie_h) = setup_team_with_project();
        let owner_tok = hub.issue_token(&hub.db(), "owner", None).unwrap();
        let owner_h = auth_header(&owner_tok);

        let comment_queries = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let cq = comment_queries.clone();
        let comment_solved_state = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let css = comment_solved_state.clone();
        let global_comments = Arc::new(Mutex::new(Vec::<(String, String, Value)>::new()));
        let gc = global_comments.clone();
        let solved_patches = Arc::new(Mutex::new(Vec::<(String, String, String, Value)>::new()));
        let sp = solved_patches.clone();

        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "tok_h21", "expire": 7200})) }),
            )
            .route(
                "/open-apis/wiki/v2/spaces/get_node",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "node": {
                                "obj_type": "bitable",
                                "obj_token": "AppWikiH21",
                                "title": "知识库内嵌多维表"
                            }
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables",
                get(|AxumPath(app_tok): AxumPath<String>| async move {
                    if app_tok == "AppH21" {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "items": [{"table_id": "tbl_bug", "name": "Bug列表"}],
                                "has_more": false
                            }
                        }))
                    } else {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "items": [{"table_id": "tbl_wiki", "name": "需求表"}],
                                "has_more": false
                            }
                        }))
                    }
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"field_id": "f1", "field_name": "标题", "type": 1},
                                {"field_id": "f2", "field_name": "状态", "type": 3},
                                {"field_id": "f3", "field_name": "负责人", "type": 11}
                            ],
                            "has_more": false
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
                get(|AxumPath((app_tok, _tbl)): AxumPath<(String, String)>| async move {
                    if app_tok == "AppH21" {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "items": [{
                                    "record_id": "rec_bug_h21",
                                    "fields": {"标题": "导入列表偶发卡顿", "状态": "待修复"}
                                }],
                                "has_more": false
                            }
                        }))
                    } else {
                        Json(json!({"code": 0, "data": {"items": [], "has_more": false}}))
                    }
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments",
                get(move |AxumPath(token): AxumPath<String>, Query(q): Query<HashMap<String, String>>| {
                    let cq = cq.clone();
                    let css = css.clone();
                    async move {
                        let ft = q.get("file_type").cloned().unwrap_or_default();
                        cq.lock().unwrap().push((token.clone(), ft));
                        let solved = css.load(std::sync::atomic::Ordering::SeqCst);
                        if token == "AppH21" {
                            Json(json!({
                                "code": 0,
                                "data": {
                                    "items": [
                                        {
                                            "comment_id": "cmt_h21_directed",
                                            "user_id": "ou_bob",
                                            "is_solved": solved,
                                            "quote": "结算页优惠券未刷新",
                                            "reply_list": {
                                                "replies": [{
                                                    "user_id": "ou_bob",
                                                    "content": {
                                                        "elements": [
                                                            {"type": "person", "person": {"user_id": "ou_alice"}},
                                                            {"type": "text_run", "text_run": {"text": " 帮忙复现一下这个多维表评论问题"}}
                                                        ]
                                                    }
                                                }]
                                            }
                                        },
                                        {
                                            "comment_id": "cmt_h21_pool",
                                            "user_id": "ou_bob",
                                            "is_solved": false,
                                            "reply_list": {
                                                "replies": [{
                                                    "user_id": "ou_bob",
                                                    "content": {
                                                        "elements": [
                                                            {"type": "person", "person": {"open_id": "ou_unbound_user"}},
                                                            {"type": "text_run", "text_run": {"text": " 未绑定成员@提及应进待认领池"}}
                                                        ]
                                                    }
                                                }]
                                            }
                                        }
                                    ],
                                    "has_more": false
                                }
                            }))
                        } else if token == "AppWikiH21" {
                            Json(json!({
                                "code": 0,
                                "data": {
                                    "items": [{
                                        "comment_id": "cmt_wiki_bt_1",
                                        "user_id": "ou_bob",
                                        "is_solved": false,
                                        "reply_list": {
                                            "replies": [{
                                                "user_id": "ou_bob",
                                                "content": {
                                                    "elements": [
                                                        {"type": "person", "person": {"user_id": "ou_alice"}},
                                                        {"type": "text_run", "text_run": {"text": " Wiki内嵌多维表评论也要生成胶囊"}}
                                                    ]
                                                }
                                            }]
                                        }
                                    }],
                                    "has_more": false
                                }
                            }))
                        } else {
                            Json(json!({"code": 0, "data": {"items": [], "has_more": false}}))
                        }
                    }
                })
                .post(move |AxumPath(token): AxumPath<String>, Query(q): Query<HashMap<String, String>>, Json(body): Json<Value>| {
                    let gc = gc.clone();
                    async move {
                        let ft = q.get("file_type").cloned().unwrap_or_default();
                        gc.lock().unwrap().push((token, ft, body));
                        Json(json!({"code": 0, "data": {"comment_id": "cmt_wb_new"}}))
                    }
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments/{cid}/replies",
                post(|| async {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"code": 99992402, "msg": "field validation failed"})),
                    )
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments/{cid}",
                patch(move |AxumPath((token, cid)): AxumPath<(String, String)>, Query(q): Query<HashMap<String, String>>, Json(body): Json<Value>| {
                    let sp = sp.clone();
                    async move {
                        let ft = q.get("file_type").cloned().unwrap_or_default();
                        sp.lock().unwrap().push((token, cid, ft, body));
                        Json(json!({"code": 0, "data": {}}))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = FeishuBotApi::with_base("cli_h21", "sec_h21", Brand::Feishu, format!("http://{addr}"));

        // 1. 直接绑定多维表（带 ?table=）并同步：应同时产出 1 条 Bug 子表池项 + 1 条定向 @评论胶囊 + 1 条未绑定 @评论池项
        let created_bt = create_binding_with_api(
            &hub,
            Some(&api),
            &owner_h,
            &pid,
            CreateBindingReq {
                doc_url: "https://acme.feishu.cn/base/AppH21?table=tbl_bug".into(),
                kind: Some("buglist".into()),
                title: Some("线上问题多维表".into()),
                intake_form_url: None,
                writeback_enabled: true,
                poll_enabled: true,
                intake_config: None,
            },
        )
        .await
        .unwrap();
        let bid = created_bt["binding"]["id"].as_str().unwrap().to_string();
        let binding = load_binding(&hub.db(), &bid).unwrap().unwrap();
        let summary = sync_binding_with_api(&hub, &binding, &api).await.unwrap();
        assert_eq!(summary.fetched_items, 3);
        assert_eq!(summary.created_directed, 1);
        assert_eq!(summary.created_pool, 2);

        // 校验真实发起了 file_type=bitable 的 Drive 评论查询
        {
            let qs = comment_queries.lock().unwrap();
            assert!(qs.iter().any(|(tok, ft)| tok == "AppH21" && ft == "bitable"), "{qs:?}");
        }

        // 校验爱丽丝收件箱中生成了多维表 @评论定向胶囊（复现 #H-21 链路），且落盘 file_type=bitable
        let inbox = crate::list_capsules(
            State(hub.clone()),
            alice_h.clone(),
            Query(crate::BoxQuery { b: Some("inbox".into()), project_id: Some(pid.clone()), ..Default::default() }),
        )
        .await
        .unwrap();
        let inbox_caps = inbox["capsules"].as_array().unwrap();
        let h21_cap = inbox_caps
            .iter()
            .find(|c| c["source_ref"] == "AppH21:comment:cmt_h21_directed")
            .expect("多维表 @评论必须生成定向胶囊");
        assert_eq!(h21_cap["source_kind"], "feishu_mention");
        assert_eq!(h21_cap["status"], "open");
        assert_eq!(h21_cap["to_user"], "alice");
        let h21_id = h21_cap["id"].as_str().unwrap().to_string();
        let h21_meta: Value = {
            let db = hub.db();
            let raw: String = db
                .query_row("SELECT source_meta_json FROM capsules WHERE id=?1", [&h21_id], |r| r.get(0))
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        assert_eq!(h21_meta["file_type"], "bitable");
        assert_eq!(h21_meta["comment_id"], "cmt_h21_directed");

        // 校验待认领池中同时包含 Bug 子表记录与未绑定成员的 @评论
        let pool = crate::list_capsules(
            State(hub.clone()),
            bob_h.clone(),
            Query(crate::BoxQuery { b: Some("pool".into()), project_id: Some(pid.clone()), ..Default::default() }),
        )
        .await
        .unwrap();
        let pool_caps = pool["capsules"].as_array().unwrap();
        assert!(pool_caps.iter().any(|c| c["source_ref"] == "AppH21:tbl_bug:rec_bug_h21"));
        assert!(pool_caps.iter().any(|c| c["source_ref"] == "AppH21:comment:cmt_h21_pool"));

        // 2. 验证多维表 @评论胶囊的回复与完成回写同样带 file_type=bitable 走降级全文评论 + PATCH 已解决
        {
            let mut conn = hub.db();
            let tx = conn.transaction().unwrap();
            assert!(enqueue_writeback_in_tx(
                &tx,
                &h21_id,
                "supplement",
                json!({"actor_name": "爱丽丝", "text": "已复现并定位到多维表评论问题"}),
            )
            .unwrap());
            assert!(enqueue_writeback_in_tx(
                &tx,
                &h21_id,
                "done",
                json!({"note": "已修复上线"}),
            )
            .unwrap());
            tx.commit().unwrap();
        }
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 2);
        {
            let gcs = global_comments.lock().unwrap();
            assert_eq!(gcs.len(), 2);
            assert_eq!(gcs[0].0, "AppH21");
            assert_eq!(gcs[0].1, "bitable");
            assert_eq!(gcs[1].0, "AppH21");
            assert_eq!(gcs[1].1, "bitable");
        }
        {
            let sps = solved_patches.lock().unwrap();
            assert_eq!(sps.len(), 1);
            assert_eq!(sps[0].0, "AppH21");
            assert_eq!(sps[0].1, "cmt_h21_directed");
            assert_eq!(sps[0].2, "bitable");
            assert_eq!(sps[0].3["is_solved"], true);
        }

        // 3. 验证飞书源评论标为已解决后，再次同步自动收敛胶囊为 done
        comment_solved_state.store(true, std::sync::atomic::Ordering::SeqCst);
        let summary2 = sync_binding_with_api(&hub, &binding, &api).await.unwrap();
        assert_eq!(summary2.closed, 1);
        let status_after: String = hub
            .db()
            .query_row("SELECT status FROM capsules WHERE id=?1", [&h21_id], |r| r.get(0))
            .unwrap();
        assert_eq!(status_after, "done");

        // 4. 验证 Wiki 节点指向多维表（obj_type=bitable）时也能正确查询 file_type=bitable 评论并生成胶囊
        let created_wiki = create_binding_with_api(
            &hub,
            Some(&api),
            &owner_h,
            &pid,
            CreateBindingReq {
                doc_url: "https://acme.feishu.cn/wiki/WikH21".into(),
                kind: Some("requirement".into()),
                title: Some("Wiki多维表".into()),
                intake_form_url: None,
                writeback_enabled: true,
                poll_enabled: true,
                intake_config: None,
            },
        )
        .await
        .unwrap();
        let wbid = created_wiki["binding"]["id"].as_str().unwrap().to_string();
        let wbinding = load_binding(&hub.db(), &wbid).unwrap().unwrap();
        let wsummary = sync_binding_with_api(&hub, &wbinding, &api).await.unwrap();
        assert_eq!(wsummary.created_directed, 1);
        let wiki_meta: Value = {
            let db = hub.db();
            let raw: String = db
                .query_row(
                    "SELECT source_meta_json FROM capsules WHERE project_id=?1 AND source_ref='AppWikiH21:comment:cmt_wiki_bt_1'",
                    [&pid],
                    |r| r.get(0),
                )
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        assert_eq!(wiki_meta["app_token"], "AppWikiH21");
        assert_eq!(wiki_meta["file_type"], "bitable");

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn audit_fixes_cancelled_snapshot_refresh_non_pool_skip_reporter_binding_and_release_restore() {
        let updates: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let ur = updates.clone();
        let mock_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code":0,"tenant_access_token":"t_aud","expire":7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"field_name": "标题", "type": 1},
                                {"field_name": "状态", "type": 3, "property": {"options": [{"name": "待处理"}, {"name": "开发中"}, {"name": "已取消"}]}},
                                {"field_name": "负责人", "type": 11}
                            ]
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records/{rid}",
                get({
                    let w = ur.clone();
                    move |AxumPath((_a, _t, rid)): AxumPath<(String, String, String)>| async move { crate::replay_written_record(&w, &rid) }
                })
                .put(move |AxumPath((_a, _t, rid)): AxumPath<(String, String, String)>, Json(body): Json<Value>| {
                    let ur = ur.clone();
                    async move {
                        ur.lock().unwrap().push(json!({"record_id": rid, "body": body}));
                        Json(json!({"code":0,"data":{"record":{"record_id": rid}}}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock_app).await.unwrap() });

        let (hub, pid, alice_h, bob_h, _charlie_h) = setup_team_with_project();
        let api = FeishuBotApi::with_base("cli_aud", "sec_aud", Brand::Feishu, format!("http://{addr}"));
        hub.bot.set_api_for_test(api.clone());
        let now = now_ms();
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO hub_feishu_bindings
                 (id, project_id, doc_url, doc_type, doc_token, table_id, kind, title, writeback_enabled, poll_enabled, created_by, created_at, updated_at)
                 VALUES ('bind_aud',?1,'https://acme.feishu.cn/base/AppAud?table=tblAud','bitable','AppAud','tblAud','buglist','缺陷表',1,1,'owner',?2,?2)",
                params![&pid, now],
            )
            .unwrap();
        }

        // 1. Opus C7：无负责人的「修复中」「待验收」以及已指派外部未绑定负责人的记录（#H-10）均不得自动新入待认领池；
        //    新增一条无负责人「待处理」+ 提报人已绑定(ou_alice) 的记录正常入池且正确展示「爱丽丝」(非未绑定)。
        let items = vec![
            HubFeishuSourceItem {
                source_kind: "feishu_record".into(),
                source_ref: "AppAud:tblAud:rec_fixing".into(),
                source_url: "https://acme.feishu.cn/base/AppAud?table=tblAud&record=rec_fixing".into(),
                title: "历史无负责人修复中 Bug".into(),
                body: "- 状态：修复中".into(),
                table_id: Some("tblAud".into()),
                table_name: Some("Bug列表".into()),
                record_id: Some("rec_fixing".into()),
                assignee_open_ids: vec![],
                assignee_name: None,
                raw_assignee_name: None,
                reporter_name: None,
                reporter_open_id: None,
                priority: None,
                feishu_status: Some("修复中".into()),
                is_closed: false,
                file_type: None,
            },
            HubFeishuSourceItem {
                source_kind: "feishu_record".into(),
                source_ref: "AppAud:tblAud:rec_qa".into(),
                source_url: "https://acme.feishu.cn/base/AppAud?table=tblAud&record=rec_qa".into(),
                title: "历史无负责人待验收 Bug".into(),
                body: "- 状态：待验收".into(),
                table_id: Some("tblAud".into()),
                table_name: Some("Bug列表".into()),
                record_id: Some("rec_qa".into()),
                assignee_open_ids: vec![],
                assignee_name: None,
                raw_assignee_name: None,
                reporter_name: None,
                reporter_open_id: None,
                priority: None,
                feishu_status: Some("待验收".into()),
                is_closed: false,
                file_type: None,
            },
            HubFeishuSourceItem {
                source_kind: "feishu_record".into(),
                source_ref: "AppAud:tblAud:rec_h10_unbound".into(),
                source_url: "https://acme.feishu.cn/base/AppAud?table=tblAud&record=rec_h10_unbound".into(),
                title: "外部未绑负责人 Bug".into(),
                body: "- 状态：待修复\n- 负责人：黄泡泡".into(),
                table_id: Some("tblAud".into()),
                table_name: Some("Bug列表".into()),
                record_id: Some("rec_h10_unbound".into()),
                assignee_open_ids: vec!["ou_huangpp".into()],
                assignee_name: Some("黄泡泡".into()),
                raw_assignee_name: None,
                reporter_name: Some("爱丽丝".into()),
                reporter_open_id: Some("ou_alice".into()),
                priority: Some("P1".into()),
                feishu_status: Some("待修复".into()),
                is_closed: false,
                file_type: None,
            },
            HubFeishuSourceItem {
                source_kind: "feishu_record".into(),
                source_ref: "AppAud:tblAud:rec_open_pool".into(),
                source_url: "https://acme.feishu.cn/base/AppAud?table=tblAud&record=rec_open_pool".into(),
                title: "无负责人待处理 Bug".into(),
                body: "- 状态：待处理".into(),
                table_id: Some("tblAud".into()),
                table_name: Some("Bug列表".into()),
                record_id: Some("rec_open_pool".into()),
                assignee_open_ids: vec![],
                assignee_name: None,
                raw_assignee_name: None,
                reporter_name: Some("爱丽丝".into()),
                reporter_open_id: Some("ou_alice".into()),
                priority: Some("P1".into()),
                feishu_status: Some("待处理".into()),
                is_closed: false,
                file_type: None,
            },
        ];
        let s1 = apply_source_items(&hub, &pid, "bind_aud", "缺陷表", "AppAud", &items).unwrap();
        assert_eq!(s1.skipped_closed, 3, "修复中/待验收/未绑外部负责人单不得入池");
        assert_eq!(s1.created_pool, 1);
        let pool_id = s1.last_capsule_id.clone().unwrap();

        // 验证提报人映射（Opus C8）：ou_alice 已绑定团队成员，from_user=alice 且 reporter_unbound=false
        {
            let db = hub.db();
            let (from_u, rep_name, meta_raw): (String, Option<String>, String) = db
                .query_row(
                    "SELECT from_user, reporter_name, source_meta_json FROM capsules WHERE id=?1",
                    [&pool_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!(from_u, "alice");
            assert_eq!(rep_name.as_deref(), Some("爱丽丝"));
            let meta: Value = serde_json::from_str(&meta_raw).unwrap();
            assert_eq!(meta["reporter_unbound"], false);
        }

        // 2. Opus C6 / Carbon #3：对已有存量胶囊 #H-10（含外部负责人「黄泡泡 / 开发中」）通过 claim-by-source 认领（自动保存 pre_claim_snapshot），
        //    再释放回池恢复原表「黄泡泡 / 开发中」
        let h10_id = "cap_h10_legacy".to_string();
        {
            let db = hub.db();
            let meta_h10 = json!({
                "binding_id": "bind_aud",
                "binding_title": "缺陷表",
                "app_token": "AppAud",
                "table_id": "tblAud",
                "record_id": "rec_h10",
                "assignee_open_ids": ["ou_huangpp"],
                "assignee_name": "黄泡泡",
                "assignee_unbound": true,
                "feishu_status": "开发中",
                "reporter_name": "爱丽丝",
                "reporter_open_id": "ou_alice",
                "reporter_unbound": false
            })
            .to_string();
            db.execute(
                "INSERT INTO capsules
                 (id, no, from_user, to_user, title, body, project_id, status,
                  source_kind, source_ref, source_url, source_meta_json, reporter_open_id, reporter_name, created_at, updated_at)
                 VALUES (?1, 10, 'alice', NULL, '#H-10 外部负责人存量单', '- 状态：开发中\n- 负责人：黄泡泡', ?2, 'pool',
                         'feishu_record', 'AppAud:tblAud:rec_h10', 'https://acme.feishu.cn/base/AppAud?table=tblAud&record=rec_h10', ?3, 'ou_alice', '爱丽丝', ?4, ?4)",
                params![&h10_id, &pid, meta_h10, now],
            )
            .unwrap();
        }
        let cbs = crate::claim_capsule_by_source(
            State(hub.clone()),
            bob_h.clone(),
            Json(crate::ClaimBySourceReq {
                project_id: pid.clone(),
                source_ref: None,
                record_id: Some("rec_h10".into()),
                comment_id: None,
                table_id: Some("tblAud".into()),
            }),
        )
        .await
        .unwrap();
        assert_eq!(cbs["matched"], true);
        assert_eq!(cbs["claimed"], true);
        assert_eq!(cbs["capsule"]["id"], h10_id);

        // 他人再调 claim-by-source 被 409 拦截防止重复认领
        let dup_err = crate::claim_capsule_by_source(
            State(hub.clone()),
            alice_h.clone(),
            Json(crate::ClaimBySourceReq {
                project_id: pid.clone(),
                source_ref: None,
                record_id: Some("rec_h10".into()),
                comment_id: None,
                table_id: Some("tblAud".into()),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(dup_err.0, StatusCode::CONFLICT);

        // Bob 释放回池 -> Outbox 回写恢复原表负责人「ou_huangpp」与状态「开发中」
        let _ = crate::release_capsule(State(hub.clone()), bob_h.clone(), AxumPath(h10_id.clone()))
            .await
            .unwrap();
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 1);
        {
            let ups = updates.lock().unwrap();
            let last = ups.last().unwrap();
            assert_eq!(last["record_id"], "rec_h10");
            assert_eq!(last["body"]["fields"]["负责人"][0]["id"], "ou_huangpp");
            assert_eq!(last["body"]["fields"]["状态"], "开发中");
        }

        // 3. Carbon #4 / Opus C1：#H-23 本地取消后，飞书源变为「已取消」再次同步 -> 刷新源详情且永不复活，二次同步幂等
        {
            hub.db()
                .execute("UPDATE capsules SET status='cancelled' WHERE id=?1", [&h10_id])
                .unwrap();
        }
        let cancelled_poll = HubFeishuSourceItem {
            source_kind: "feishu_record".into(),
            source_ref: "AppAud:tblAud:rec_h10".into(),
            source_url: "https://acme.feishu.cn/base/AppAud?table=tblAud&record=rec_h10".into(),
            title: "#H-10 外部负责人存量单".into(),
            body: "- 状态：已取消\n- 负责人：黄泡泡".into(),
            table_id: Some("tblAud".into()),
            table_name: Some("需求表".into()),
            record_id: Some("rec_h10".into()),
            assignee_open_ids: vec!["ou_huangpp".into()],
            assignee_name: Some("黄泡泡".into()),
            raw_assignee_name: None,
            reporter_name: Some("爱丽丝".into()),
            reporter_open_id: Some("ou_alice".into()),
            priority: Some("P1".into()),
            feishu_status: Some("已取消".into()),
            is_closed: true,
            file_type: None,
        };
        let s_cancel1 = apply_source_items(&hub, &pid, "bind_aud", "缺陷表", "AppAud", &[cancelled_poll.clone()]).unwrap();
        assert_eq!(s_cancel1.updated, 1);
        {
            let db = hub.db();
            let (st, body, meta_raw): (String, String, String) = db
                .query_row("SELECT status, body, source_meta_json FROM capsules WHERE id=?1", [&h10_id], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .unwrap();
            assert_eq!(st, "cancelled", "取消状态绝不被覆盖");
            assert!(body.contains("已取消"), "源详情正文应刷新为已取消");
            let meta: Value = serde_json::from_str(&meta_raw).unwrap();
            assert_eq!(meta["feishu_status"], "已取消");
        }
        let s_cancel2 = apply_source_items(&hub, &pid, "bind_aud", "缺陷表", "AppAud", &[cancelled_poll]).unwrap();
        assert_eq!(s_cancel2.updated, 0, "二次同步已取消记录应幂等");
        assert_eq!(s_cancel2.skipped_closed, 1);

        srv.abort();
        let _ = srv.await;
    }

    #[test]
    fn build_source_meta_preserves_group_reporter_against_bot_created_by_and_placeholder() {
        let existing = json!({
            "reporter_name": "成员乙",
            "reporter_open_id": "ou_member_b",
            "reporter_user_id": "u_xigua",
            "sender_name": "成员乙",
            "chat_name": "研发群"
        })
        .to_string();
        let polled_item = HubFeishuSourceItem {
            source_kind: "feishu_record".into(),
            source_ref: "App1:tbl1:rec1".into(),
            source_url: "https://acme.feishu.cn/base/App1?table=tbl1&record=rec1".into(),
            title: "群提单".into(),
            body: "正文".into(),
            table_id: Some("tbl1".into()),
            table_name: Some("需求表".into()),
            record_id: Some("rec1".into()),
            assignee_open_ids: vec!["ou_pengpeng".into()],
            assignee_name: Some("飞书个人用户".into()),
            raw_assignee_name: None,
            reporter_name: Some("DevPulse助手".into()),
            reporter_open_id: Some("ou_bot".into()),
            priority: None,
            feishu_status: Some("进行中".into()),
            is_closed: false,
            file_type: None,
        };
        let meta = build_source_meta("b1", "需求表", "App1", &polled_item, false, Some(&existing));
        assert_eq!(meta["reporter_name"], "成员乙", "绝不能被机器人 DevPulse助手覆盖原提单人");
        assert_eq!(meta["reporter_open_id"], "ou_member_b", "绝不能被机器人 open_id 覆盖原提单人");
        assert_eq!(meta["reporter_user_id"], "u_xigua");
        assert!(meta.get("assignee_name").is_none(), "占位名飞书个人用户不得写入 assignee_name");
    }

    #[test]
    fn c7_and_c8_evict_stale_pool_fixing_qa_unbound_and_self_heal_legacy_reporter_identity() {
        let (hub, pid, _alice_h, _bob_h, _charlie_h) = setup_team_with_project();
        let now = now_ms();
        {
            let db = hub.db();
            // 模拟升级前残留的历史池单：#H-39 修复中、#H-40 待验收、#H-28 未绑负责人、#H-25 历史未映射提报人
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_ref,source_meta_json,created_at,updated_at)
                 VALUES ('cap_h39',39,'feishu-sync',NULL,'旧池修复中','b',?1,'pool','feishu_record','AppC7:tbl:r39','{\"feishu_status\":\"修复中\"}',?2,?2)",
                params![&pid, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_ref,source_meta_json,created_at,updated_at)
                 VALUES ('cap_h40',40,'feishu-sync',NULL,'旧池待验收','b',?1,'pool','feishu_record','AppC7:tbl:r40','{\"feishu_status\":\"待验收\"}',?2,?2)",
                params![&pid, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_ref,source_meta_json,created_at,updated_at)
                 VALUES ('cap_h28',28,'feishu-sync',NULL,'旧池未绑负责人','b',?1,'pool','feishu_record','AppC7:tbl:r28','{\"assignee_unbound\":true}',?2,?2)",
                params![&pid, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_ref,source_meta_json,reporter_open_id,reporter_name,created_at,updated_at)
                 VALUES ('cap_h25',25,'feishu-sync',NULL,'旧池历史提报人','b',?1,'pool','feishu_record','AppC7:tbl:r25','{\"reporter_unbound\":false}','ou_alice',NULL,?2,?2)",
                params![&pid, now],
            )
            .unwrap();
            // 同步前立即验证 CAPSULE_SELECT 不会把 #H-25 显示成「飞书用户（未绑定）」
            let from_name_before: String = db
                .query_row(
                    &format!("{} WHERE c.id='cap_h25'", crate::CAPSULE_SELECT),
                    [],
                    |r| r.get(3),
                )
                .unwrap();
            assert_eq!(from_name_before, "爱丽丝", "C8：升级后未同步前也应即时映射为真实成员名");
        }

        let mk = |rec: &str, title: &str, status: &str, ass_oid: Option<&str>, ass_name: Option<&str>, rep_oid: Option<&str>| HubFeishuSourceItem {
            source_kind: "feishu_record".into(),
            source_ref: format!("AppC7:tbl:{rec}"),
            source_url: format!("https://acme.feishu.cn/base/AppC7?table=tbl&record={rec}"),
            title: title.into(),
            body: format!("- 状态：{status}"),
            table_id: Some("tbl".into()),
            table_name: Some("Bug列表".into()),
            record_id: Some(rec.into()),
            assignee_open_ids: ass_oid.map(|s| vec![s.into()]).unwrap_or_default(),
            assignee_name: ass_name.map(str::to_string),
            raw_assignee_name: None,
            reporter_name: None,
            reporter_open_id: rep_oid.map(str::to_string),
            priority: None,
            feishu_status: Some(status.into()),
            is_closed: false,
            file_type: None,
        };

        let items = vec![
            mk("r39", "旧池修复中", "修复中", None, None, None),
            mk("r40", "旧池待验收", "待验收", None, None, None),
            mk("r28", "旧池未绑负责人", "待修复", Some("ou_ext"), Some("外部开发"), None),
            mk("r25", "旧池历史提报人", "待修复", None, None, Some("ou_alice")),
            mk("r_new_unbound", "新未绑Bug", "待修复", Some("ou_ext2"), Some("未绑同事"), None),
        ];
        let s = apply_source_items(&hub, &pid, "bind_c7", "Bug列表", "AppC7", &items).unwrap();
        assert_eq!(s.closed, 3, "旧池 #H-39/#H-40/#H-28 应全部移出待认领池");
        assert_eq!(s.created_pool, 0, "新未绑 Bug 不得入池");
        assert_eq!(s.updated, 1, "#H-25 应自愈身份");

        let db = hub.db();
        for cid in ["cap_h39", "cap_h40", "cap_h28"] {
            let st: String = db.query_row("SELECT status FROM capsules WHERE id=?1", [cid], |r| r.get(0)).unwrap();
            assert_eq!(st, "cancelled", "{cid} 应移出待认领池");
        }
        let (h25_from, h25_rname, h25_meta_raw, h25_st): (String, Option<String>, String, String) = db
            .query_row(
                "SELECT from_user, reporter_name, source_meta_json, status FROM capsules WHERE id='cap_h25'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(h25_st, "pool");
        assert_eq!(h25_from, "alice", "C8：历史 #H-25 from_user 应自愈升级为已绑定成员 ID");
        assert_eq!(h25_rname.as_deref(), Some("爱丽丝"));
        let h25_meta: Value = serde_json::from_str(&h25_meta_raw).unwrap();
        assert_eq!(h25_meta["reporter_unbound"], false);
        assert_eq!(h25_meta["reporter_user_id"], "alice");
    }

    #[tokio::test]
    async fn c8_claimer_xigua_stays_xigua_after_sync_even_when_feishu_nickname_is_pengpeng() {
        let (hub, pid, _alice_h, _bob_h, _charlie_h) = setup_team_with_project();
        let xigua_h = {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('member_b','member_b','成员乙','h','member',5,NULL)", [])
                .unwrap();
            db.execute("INSERT INTO hub_project_members VALUES (?1,'member_b','developer',1)", [&pid])
                .unwrap();
            // 复现真实场景：Hub 成员 display_name 为「成员乙」，但其飞书绑定昵称与飞书多维表返回名均为「成员甲」
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
                 VALUES ('member_b','ou_member_b','成员甲',1,1)",
                [],
            )
            .unwrap();
            let tok = hub.issue_token(&db, "member_b", None).unwrap();
            auth_header(&tok)
        };

        let record_state: Arc<Mutex<Value>> = Arc::new(Mutex::new(json!({
            "record_id": "rec_c8_1",
            "fields": {
                "标题": "首页白屏排查",
                "状态": "待处理",
                "负责人": []
            }
        })));
        let st_get = record_state.clone();
        let st_put = record_state.clone();
        let mock = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "t_c8", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables",
                get(|| async {
                    Json(json!({"code": 0, "data": {"items": [{"table_id": "tbl_c8", "name": "Bug列表"}], "has_more": false}}))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"field_name": "标题", "type": 1},
                                {"field_name": "状态", "type": 3, "property": {"options": [{"name": "待处理"}, {"name": "进行中"}]}},
                                {"field_name": "负责人", "type": 11}
                            ],
                            "has_more": false
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
                get(move || {
                    let st = st_get.clone();
                    async move {
                        let rec = st.lock().unwrap().clone();
                        Json(json!({"code": 0, "data": {"items": [rec], "has_more": false}}))
                    }
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records/{rid}",
                get({
                    let st = st_put.clone();
                    move || async move { Json(json!({"code": 0, "data": {"record": st.lock().unwrap().clone()}})) }
                })
                .put(move |Json(body): Json<Value>| {
                    let st = st_put.clone();
                    async move {
                        let mut rec = st.lock().unwrap();
                        if let Some(fields) = body.get("fields").and_then(Value::as_object) {
                            let target = rec["fields"].as_object_mut().unwrap();
                            for (k, v) in fields {
                                if k == "负责人" {
                                    // 模拟飞书多维表回读时返回该 open_id 在飞书侧的昵称「成员甲」
                                    let enriched: Vec<Value> = v
                                        .as_array()
                                        .cloned()
                                        .unwrap_or_default()
                                        .into_iter()
                                        .map(|u| {
                                            let oid = u["id"].as_str().unwrap_or("").to_string();
                                            json!({"id": oid, "name": "成员甲"})
                                        })
                                        .collect();
                                    target.insert(k.clone(), Value::Array(enriched));
                                } else {
                                    target.insert(k.clone(), v.clone());
                                }
                            }
                        }
                        Json(json!({"code": 0, "data": {"record": rec.clone()}}))
                    }
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments",
                get(|| async { Json(json!({"code": 0, "data": {"items": [], "has_more": false}})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let base = format!("http://{addr}");
        let api = FeishuBotApi::with_base("cli_c8", "sec_c8", Brand::Feishu, &base);
        let binding = BindingRecord {
            id: "bind_c8".into(),
            project_id: pid.clone(),
            doc_url: "https://acme.feishu.cn/base/AppC8?table=tbl_c8".into(),
            doc_type: "bitable".into(),
            doc_token: "AppC8".into(),
            table_id: "tbl_c8".into(),
            view_id: None,
            kind: "buglist".into(),
            title: "Bug列表".into(),
            intake_form_url: None,
            writeback_enabled: true,
            poll_enabled: true,
            last_synced_at: None,
            last_error: None,
            created_by: "owner".into(),
            created_at: 1,
            updated_at: 1,
            intake_config: IntakeFieldConfig::default(),
        };
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO hub_feishu_bindings
                 (id,project_id,doc_url,doc_type,doc_token,table_id,kind,title,writeback_enabled,poll_enabled,created_by,created_at,updated_at)
                 VALUES (?1,?2,?3,'bitable','AppC8','tbl_c8','buglist','Bug列表',1,1,'owner',1,1)",
                params![binding.id, pid, binding.doc_url],
            )
            .unwrap();
        }

        // 1. 首次同步入待认领池
        let s1 = sync_binding_with_api(&hub, &binding, &api).await.unwrap();
        assert_eq!(s1.created_pool, 1);
        let cap_id = s1.last_capsule_id.unwrap();

        // 2. 成员乙认领并回写飞书（飞书表写回 ou_member_b，但飞书侧读取回显名字为「成员甲」）
        let _ = crate::claim_capsule(State(hub.clone()), xigua_h.clone(), Path(cap_id.clone()))
            .await
            .unwrap();
        let sm: Value = {
            let db = hub.db();
            let raw: String = db
                .query_row("SELECT source_meta_json FROM capsules WHERE id=?1", [&cap_id], |r| r.get(0))
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        let wb = maybe_writeback_claim_with_api(&hub, Some(&api), &cap_id, &sm, "member_b", "成员乙").await;
        assert_eq!(wb["ok"], true);
        let _ = hub
            .db()
            .execute("DELETE FROM bitable_writeback_outbox WHERE capsule_id=?1", [&cap_id]);

        // 3. 再次同步：认领人与负责人必须保持「成员乙」，绝不能漂移成「成员甲」
        let _s2 = sync_binding_with_api(&hub, &binding, &api).await.unwrap();
        let db = hub.db();
        let (to_user, to_name, status, body, meta_raw): (Option<String>, Option<String>, String, String, String) = db
            .query_row(
                &format!(
                    "SELECT to_user, CASE WHEN to_user IS NULL THEN NULL ELSE (SELECT display_name FROM users WHERE id=to_user) END, status, body, source_meta_json
                     FROM capsules WHERE id=?1"
                ),
                [&cap_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(to_user.as_deref(), Some("member_b"));
        assert_eq!(to_name.as_deref(), Some("成员乙"));
        assert_eq!(status, "accepted");
        assert!(body.contains("- 负责人：成员乙"), "同步后正文负责人应为成员乙: {body}");
        assert!(!body.contains("成员甲"), "同步后正文绝不能把负责人回写成成员甲: {body}");
        let meta: Value = serde_json::from_str(&meta_raw).unwrap();
        assert_eq!(meta["assignee_name"], "成员乙", "source_meta.assignee_name 必须保持成员乙");
        assert_eq!(meta["assignee_unbound"], false);

        let handover_cnt: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM capsule_events WHERE capsule_id=?1 AND body LIKE '%负责人已变更%'",
                [&cap_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(handover_cnt, 0, "同人映射绝不能误触发改派交接提醒");

        let kb_body: String = db
            .query_row(
                "SELECT b.content
                 FROM hub_kb_entries e
                 JOIN hub_kb_blobs b ON b.content_sha256 = e.content_sha256
                 WHERE e.project_id=?1
                 ORDER BY e.updated_at DESC
                 LIMIT 1",
                [&pid],
                |r| r.get(0),
            )
            .unwrap();
        assert!(kb_body.contains("| 成员乙 |"), "知识库摘要表负责人应为成员乙: {kb_body}");
        assert!(!kb_body.contains("成员甲"), "知识库摘要表绝不能出现成员甲: {kb_body}");

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn c8_text_assignee_xigua_with_body_mention_pengpeng_not_overwritten_on_sync() {
        let (hub, pid, _alice_h, _bob_h, _charlie_h) = setup_team_with_project();
        let xigua_h = {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('member_b','member_b','成员乙','h','member',5,NULL)", [])
                .unwrap();
            db.execute("INSERT INTO users VALUES ('pengpeng','pengpeng','成员甲','h','member',6,NULL)", [])
                .unwrap();
            db.execute("INSERT INTO hub_project_members VALUES (?1,'member_b','developer',1)", [&pid])
                .unwrap();
            db.execute("INSERT INTO hub_project_members VALUES (?1,'pengpeng','developer',1)", [&pid])
                .unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
                 VALUES ('pengpeng','ou_pengpeng','成员甲',1,1)",
                [],
            )
            .unwrap();
            let tok = hub.issue_token(&db, "member_b", None).unwrap();
            auth_header(&tok)
        };

        let record_state: Arc<Mutex<Value>> = Arc::new(Mutex::new(json!({
            "record_id": "rec_txt_1",
            "fields": {
                "标题": "文本列认领回归",
                "描述": [
                    {"type": "mention", "mentionType": "user", "token": "ou_pengpeng", "name": "成员甲"},
                    {"type": "text", "text": " 提的反馈"}
                ],
                "状态": "待处理",
                "负责人": ""
            }
        })));
        let st_get = record_state.clone();
        let st_put = record_state.clone();
        let mock = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "t_txt", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables",
                get(|| async {
                    Json(json!({"code": 0, "data": {"items": [{"table_id": "tbl_txt", "name": "Bug列表"}], "has_more": false}}))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"field_name": "标题", "type": 1},
                                {"field_name": "描述", "type": 1},
                                {"field_name": "状态", "type": 1},
                                {"field_name": "负责人", "type": 1}
                            ],
                            "has_more": false
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
                get(move || {
                    let st = st_get.clone();
                    async move {
                        let rec = st.lock().unwrap().clone();
                        Json(json!({"code": 0, "data": {"items": [rec], "has_more": false}}))
                    }
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records/{rid}",
                put(move |Json(body): Json<Value>| {
                    let st = st_put.clone();
                    async move {
                        let mut rec = st.lock().unwrap();
                        if let Some(fields) = body.get("fields").and_then(Value::as_object) {
                            let target = rec["fields"].as_object_mut().unwrap();
                            for (k, v) in fields {
                                target.insert(k.clone(), v.clone());
                            }
                        }
                        Json(json!({"code": 0, "data": {"record": rec.clone()}}))
                    }
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments",
                get(|| async { Json(json!({"code": 0, "data": {"items": [], "has_more": false}})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let base = format!("http://{addr}");
        let api = FeishuBotApi::with_base("cli_txt", "sec_txt", Brand::Feishu, &base);
        let binding = BindingRecord {
            id: "bind_txt".into(),
            project_id: pid.clone(),
            doc_url: "https://acme.feishu.cn/base/AppTxt?table=tbl_txt".into(),
            doc_type: "bitable".into(),
            doc_token: "AppTxt".into(),
            table_id: "tbl_txt".into(),
            view_id: None,
            kind: "buglist".into(),
            title: "Bug列表".into(),
            intake_form_url: None,
            writeback_enabled: true,
            poll_enabled: true,
            last_synced_at: None,
            last_error: None,
            created_by: "owner".into(),
            created_at: 1,
            updated_at: 1,
            intake_config: IntakeFieldConfig::default(),
        };
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO hub_feishu_bindings
                 (id,project_id,doc_url,doc_type,doc_token,table_id,kind,title,writeback_enabled,poll_enabled,created_by,created_at,updated_at)
                 VALUES (?1,?2,?3,'bitable','AppTxt','tbl_txt','buglist','Bug列表',1,1,'owner',1,1)",
                params![binding.id, pid, binding.doc_url],
            )
            .unwrap();
            // 预设待认领池胶囊（未指派），成员乙认领后回写文本「负责人」=「成员乙」
            let now = now_ms();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_ref,source_meta_json,created_at,updated_at)
                 VALUES ('cap_txt_1',91,'feishu-sync',NULL,'文本列认领回归','b',?1,'pool','feishu_record','AppTxt:tbl_txt:rec_txt_1',
                         '{\"binding_id\":\"bind_txt\",\"app_token\":\"AppTxt\",\"table_id\":\"tbl_txt\",\"record_id\":\"rec_txt_1\"}',?2,?2)",
                params![&pid, now],
            )
            .unwrap();
        }

        let _ = crate::claim_capsule(State(hub.clone()), xigua_h.clone(), Path("cap_txt_1".into()))
            .await
            .unwrap();
        let sm: Value = {
            let db = hub.db();
            let raw: String = db
                .query_row("SELECT source_meta_json FROM capsules WHERE id='cap_txt_1'", [], |r| r.get(0))
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        let wb = maybe_writeback_claim_with_api(&hub, Some(&api), "cap_txt_1", &sm, "member_b", "成员乙").await;
        assert_eq!(wb["ok"], true);
        let _ = hub
            .db()
            .execute("DELETE FROM bitable_writeback_outbox WHERE capsule_id='cap_txt_1'", []);

        // 同步回读：文本「负责人」=「成员乙」，即使描述里 @成员甲 也绝不能把负责人识别成成员甲
        let _ = sync_binding_with_api(&hub, &binding, &api).await.unwrap();
        let db = hub.db();
        let (to_user, body, meta_raw): (Option<String>, String, String) = db
            .query_row(
                "SELECT to_user, body, source_meta_json FROM capsules WHERE id='cap_txt_1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(to_user.as_deref(), Some("member_b"));
        assert!(body.contains("- 负责人：成员乙"), "{body}");
        let meta: Value = serde_json::from_str(&meta_raw).unwrap();
        assert_eq!(meta["assignee_name"], "成员乙");
        assert_eq!(meta["assignee_unbound"], false);
        let handover_cnt: i64 = db
            .query_row(
                "SELECT COUNT(*) FROM capsule_events WHERE capsule_id='cap_txt_1' AND body LIKE '%负责人已变更%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(handover_cnt, 0, "文本负责人为成员乙时绝不能被正文 @成员甲 触发改派交接");

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn h57_accepted_assignee_mismatch_surfaces_drift_and_supports_bidirectional_sync() {
        let (hub, pid, _alice_h, _bob_h, _charlie_h) = setup_team_with_project();
        let (xigua_h, _peng_h) = {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('member_b','member_b','成员乙','h','member',5,NULL)", [])
                .unwrap();
            db.execute("INSERT INTO users VALUES ('pengpeng','pengpeng','成员甲','h','member',6,NULL)", [])
                .unwrap();
            db.execute("INSERT INTO hub_project_members VALUES (?1,'member_b','developer',1)", [&pid])
                .unwrap();
            db.execute("INSERT INTO hub_project_members VALUES (?1,'pengpeng','developer',1)", [&pid])
                .unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
                 VALUES ('member_b','ou_member_b','成员乙',1,1)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
                 VALUES ('pengpeng','ou_pengpeng','成员甲',1,1)",
                [],
            )
            .unwrap();
            let xt = hub.issue_token(&db, "member_b", None).unwrap();
            let pt = hub.issue_token(&db, "pengpeng", None).unwrap();
            (auth_header(&xt), auth_header(&pt))
        };

        let record_state: Arc<Mutex<Value>> = Arc::new(Mutex::new(json!({
            "record_id": "rec_h57",
            "fields": {
                "标题": "#H-57 负责人不一致回归",
                "状态": "进行中",
                "负责人": [{"id": "ou_pengpeng", "name": "成员甲"}]
            }
        })));
        let st_list = record_state.clone();
        let st_get = record_state.clone();
        let st_put = record_state.clone();
        let mock = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "t_h57", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables",
                get(|| async {
                    Json(json!({"code": 0, "data": {"items": [{"table_id": "tbl_h57", "name": "Bug列表"}], "has_more": false}}))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"field_name": "标题", "type": 1},
                                {"field_name": "状态", "type": 3, "property": {"options": [{"name": "待处理"}, {"name": "进行中"}]}},
                                {"field_name": "负责人", "type": 11}
                            ],
                            "has_more": false
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
                get(move || {
                    let st = st_list.clone();
                    async move {
                        let rec = st.lock().unwrap().clone();
                        Json(json!({"code": 0, "data": {"items": [rec], "has_more": false}}))
                    }
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records/{rid}",
                get(move || {
                    let st = st_get.clone();
                    async move {
                        let rec = st.lock().unwrap().clone();
                        Json(json!({"code": 0, "data": {"record": rec}}))
                    }
                })
                .put(move |Json(body): Json<Value>| {
                    let st = st_put.clone();
                    async move {
                        let mut rec = st.lock().unwrap();
                        if let Some(fields) = body.get("fields").and_then(Value::as_object) {
                            let target = rec["fields"].as_object_mut().unwrap();
                            for (k, v) in fields {
                                if k == "负责人" {
                                    let enriched: Vec<Value> = v
                                        .as_array()
                                        .cloned()
                                        .unwrap_or_default()
                                        .into_iter()
                                        .map(|u| {
                                            let oid = u["id"].as_str().unwrap_or("").to_string();
                                            let nm = if oid == "ou_member_b" { "成员乙" } else { "成员甲" };
                                            json!({"id": oid, "name": nm})
                                        })
                                        .collect();
                                    target.insert(k.clone(), Value::Array(enriched));
                                } else {
                                    target.insert(k.clone(), v.clone());
                                }
                            }
                        }
                        Json(json!({"code": 0, "data": {"record": rec.clone()}}))
                    }
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments",
                get(|| async { Json(json!({"code": 0, "data": {"items": [], "has_more": false}})) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let base = format!("http://{addr}");
        let api = FeishuBotApi::with_base("cli_h57", "sec_h57", Brand::Feishu, &base);
        let binding = BindingRecord {
            id: "bind_h57".into(),
            project_id: pid.clone(),
            doc_url: "https://acme.feishu.cn/base/AppH57?table=tbl_h57".into(),
            doc_type: "bitable".into(),
            doc_token: "AppH57".into(),
            table_id: "tbl_h57".into(),
            view_id: None,
            kind: "buglist".into(),
            title: "Bug列表".into(),
            intake_form_url: None,
            writeback_enabled: true,
            poll_enabled: true,
            last_synced_at: None,
            last_error: None,
            created_by: "owner".into(),
            created_at: 1,
            updated_at: 1,
            intake_config: IntakeFieldConfig::default(),
        };
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO hub_feishu_bindings
                 (id,project_id,doc_url,doc_type,doc_token,table_id,kind,title,writeback_enabled,poll_enabled,created_by,created_at,updated_at)
                 VALUES (?1,?2,?3,'bitable','AppH57','tbl_h57','buglist','Bug列表',1,1,'owner',1,1)",
                params![binding.id, pid, binding.doc_url],
            )
            .unwrap();
            let now = now_ms();
            // 模拟 #H-57：桌面为成员乙（accepted），而飞书原表为成员甲
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_ref,source_meta_json,created_at,updated_at)
                 VALUES ('cap_h57',57,'feishu-sync','member_b','#H-57 负责人不一致回归','旧正文',?1,'accepted','feishu_record','AppH57:tbl_h57:rec_h57',
                         '{\"binding_id\":\"bind_h57\",\"app_token\":\"AppH57\",\"table_id\":\"tbl_h57\",\"record_id\":\"rec_h57\"}',?2,?2)",
                params![&pid, now],
            )
            .unwrap();
        }

        // 1. 首次同步：保留 accepted 不强抢，但显式记录 assignee_mismatch=true & feishu_assignee_name=成员甲
        let s1 = sync_binding_with_api(&hub, &binding, &api).await.unwrap();
        assert_eq!(s1.handover_notified, 1);
        let meta1: Value = {
            let db = hub.db();
            let raw: String = db
                .query_row("SELECT source_meta_json FROM capsules WHERE id='cap_h57'", [], |r| r.get(0))
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        assert_eq!(meta1["assignee_mismatch"], true);
        assert_eq!(meta1["feishu_assignee_name"], "成员甲");
        assert_eq!(meta1["feishu_assignee_user_id"], "pengpeng");

        // 2. 飞书原表修改标题后二次同步：不重复刷交接提醒，但正文/标题必须继续同步更新（不再卡死丢更新）
        record_state.lock().unwrap()["fields"]["标题"] = json!("#H-57 负责人不一致回归（已改标题）");
        let s2 = sync_binding_with_api(&hub, &binding, &api).await.unwrap();
        assert_eq!(s2.handover_notified, 0);
        assert_eq!(s2.updated, 1);
        let title_after: String = hub
            .db()
            .query_row("SELECT title FROM capsules WHERE id='cap_h57'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(title_after, "#H-57 负责人不一致回归（已改标题）");

        // 3. 方向 A：回写桌面负责人「成员乙」到飞书原表 -> 飞书原表更新为 ou_member_b，失配标记清除
        let Json(push_res) = sync_capsule_assignee_with_api(
            &hub,
            Some(&api),
            &xigua_h,
            "cap_h57",
            SyncAssigneeReq { direction: "push_hub".into() },
        )
        .await
        .unwrap();
        assert_eq!(push_res["ok"], true);
        assert_eq!(record_state.lock().unwrap()["fields"]["负责人"][0]["id"], "ou_member_b");
        let meta_after_push: Value = {
            let db = hub.db();
            let raw: String = db
                .query_row("SELECT source_meta_json FROM capsules WHERE id='cap_h57'", [], |r| r.get(0))
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        assert!(meta_after_push.get("assignee_mismatch").is_none());

        // 4. 方向 B：飞书原表再次改为成员甲，点击「按飞书原表同步」-> 桌面交接为成员甲，失配标记清除
        record_state.lock().unwrap()["fields"]["负责人"] = json!([{"id": "ou_pengpeng", "name": "成员甲"}]);
        let _ = sync_binding_with_api(&hub, &binding, &api).await.unwrap();
        let Json(adopt_res) = sync_capsule_assignee_with_api(
            &hub,
            Some(&api),
            &xigua_h,
            "cap_h57",
            SyncAssigneeReq { direction: "adopt_feishu".into() },
        )
        .await
        .unwrap();
        assert_eq!(adopt_res["ok"], true);
        assert_eq!(adopt_res["assignee_name"], "成员甲");
        assert_eq!(adopt_res["capsule"]["to_user"], "pengpeng");
        assert_eq!(adopt_res["capsule"]["to_name"], "成员甲");
        assert!(adopt_res["capsule"]["source_meta"].get("assignee_mismatch").is_none());

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn h57_unbound_claimer_marks_pending_and_auto_heals_after_feishu_bind() {
        let (hub, pid, _alice_h, _bob_h, _charlie_h) = setup_team_with_project();
        let xigua_h = {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('member_b','member_b','成员乙','h','member',5,NULL)", [])
                .unwrap();
            db.execute("INSERT INTO hub_project_members VALUES (?1,'member_b','developer',1)", [&pid])
                .unwrap();
            let tok = hub.issue_token(&db, "member_b", None).unwrap();
            auth_header(&tok)
        };

        let record_state: Arc<Mutex<Value>> = Arc::new(Mutex::new(json!({
            "record_id": "rec_unbound_heal",
            "fields": {
                "标题": "未绑飞书认领后补绑自愈",
                "状态": "待处理",
                "负责人": [{"id": "ou_pengpeng", "name": "成员甲"}]
            }
        })));
        let st_put = record_state.clone();
        let mock = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "t_heal", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"field_name": "标题", "type": 1},
                                {"field_name": "状态", "type": 3, "property": {"options": [{"name": "待处理"}, {"name": "进行中"}]}},
                                {"field_name": "负责人", "type": 11}
                            ],
                            "has_more": false
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records/{rid}",
                get({
                    let st = st_put.clone();
                    move || async move { Json(json!({"code": 0, "data": {"record": st.lock().unwrap().clone()}})) }
                })
                .put(move |Json(body): Json<Value>| {
                    let st = st_put.clone();
                    async move {
                        let mut rec = st.lock().unwrap();
                        if let Some(fields) = body.get("fields").and_then(Value::as_object) {
                            let target = rec["fields"].as_object_mut().unwrap();
                            for (k, v) in fields {
                                target.insert(k.clone(), v.clone());
                            }
                        }
                        Json(json!({"code": 0, "data": {"record": rec.clone()}}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let base = format!("http://{addr}");
        let api = FeishuBotApi::with_base("cli_heal", "sec_heal", Brand::Feishu, &base);
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO hub_feishu_bindings
                 (id,project_id,doc_url,doc_type,doc_token,table_id,kind,title,writeback_enabled,poll_enabled,created_by,created_at,updated_at)
                 VALUES ('bind_heal',?1,'https://acme.feishu.cn/base/AppHeal?table=tbl_heal','bitable','AppHeal','tbl_heal','buglist','Bug列表',1,1,'owner',1,1)",
                [&pid],
            )
            .unwrap();
            let now = now_ms();
            db.execute(
                "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,source_kind,source_ref,source_meta_json,created_at,updated_at)
                 VALUES ('cap_heal',58,'feishu-sync',NULL,'未绑飞书认领后补绑自愈','b',?1,'pool','feishu_record','AppHeal:tbl_heal:rec_unbound_heal',
                         '{\"binding_id\":\"bind_heal\",\"app_token\":\"AppHeal\",\"table_id\":\"tbl_heal\",\"record_id\":\"rec_unbound_heal\"}',?2,?2)",
                params![&pid, now],
            )
            .unwrap();
        }

        // 1. 成员乙未绑飞书时认领 -> 状态更新为进行中，但负责人跳过写入并持久化 assignee_sync_pending=true
        let _ = crate::claim_capsule(State(hub.clone()), xigua_h.clone(), Path("cap_heal".into()))
            .await
            .unwrap();
        let sm: Value = {
            let db = hub.db();
            let raw: String = db
                .query_row("SELECT source_meta_json FROM capsules WHERE id='cap_heal'", [], |r| r.get(0))
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        let wb = maybe_writeback_claim_with_api(&hub, Some(&api), "cap_heal", &sm, "member_b", "成员乙").await;
        assert_eq!(wb["ok"], true);
        assert_eq!(wb["assignee_skipped"], "unbound");
        assert_eq!(record_state.lock().unwrap()["fields"]["负责人"][0]["id"], "ou_pengpeng");
        let _ = hub.db().execute("DELETE FROM bitable_writeback_outbox WHERE capsule_id='cap_heal'", []);

        let meta_pending: Value = {
            let db = hub.db();
            let raw: String = db
                .query_row("SELECT source_meta_json FROM capsules WHERE id='cap_heal'", [], |r| r.get(0))
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        assert_eq!(meta_pending["assignee_sync_pending"], true);
        assert_eq!(meta_pending["assignee_mismatch"], true);

        // 2. 成员乙补绑飞书账号 -> 自动重排 Outbox 并立即补写负责人 ou_member_b 到飞书原表
        let requeued = {
            let mut conn = hub.db();
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
            let _ = crate::feishu::upsert_member_binding_in_tx(&tx, "member_b", "ou_member_b", None, None, "成员甲", None).unwrap();
            let n = requeue_unbound_assignee_claims_in_tx(&tx, "member_b", "ou_member_b", "成员乙").unwrap();
            tx.commit().unwrap();
            n
        };
        assert_eq!(requeued, 1);
        let processed = drain_writeback_outbox_once(&hub, &api).await;
        assert_eq!(processed, 1);
        assert_eq!(record_state.lock().unwrap()["fields"]["负责人"], json!([{"id": "ou_member_b"}]));

        // 3. 验证 CAPSULE_SELECT 暴露 to_feishu_name（飞书账号昵称与 display_name 不同时前端可提示）
        let cap_row: Value = {
            let db = hub.db();
            db.query_row(
                &format!("{} WHERE c.id='cap_heal'", crate::CAPSULE_SELECT),
                [],
                crate::capsule_row,
            )
            .unwrap()
        };
        assert_eq!(cap_row["to_name"], "成员乙");
        assert_eq!(cap_row["to_feishu_name"], "成员甲");
        assert!(cap_row["source_meta"].get("assignee_sync_pending").is_none());
        assert!(cap_row["source_meta"].get("assignee_mismatch").is_none());

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn h57_multiselect_assignee_column_writes_array_value() {
        let written: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let w_put = written.clone();
        let mock = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "t_ms", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                {"field_id": "fld_t", "field_name": "标题", "type": 1},
                                {"field_id": "fld_a", "field_name": "负责人", "type": 4, "property": {"options": [{"id": "opt1", "name": "成员乙"}]}},
                                {"field_id": "fld_s", "field_name": "状态", "type": 3, "property": {"options": [{"name": "进行中"}]}}
                            ],
                            "has_more": false
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records/{rid}",
                put(move |Json(body): Json<Value>| {
                    let w = w_put.clone();
                    async move {
                        w.lock().unwrap().push(body);
                        Json(json!({"code": 0, "data": {"record": {"record_id": "rec_ms"}}}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let api = FeishuBotApi::with_base("cli_ms", "sec_ms", Brand::Feishu, &format!("http://{addr}"));

        let res = perform_claim_writeback(
            &api,
            "AppMs",
            "tbl_ms",
            "rec_ms",
            Some("ou_member_b"),
            "成员乙",
            &IntakeFieldConfig::default(),
        )
        .await
        .unwrap();
        assert!(res.assignee_written);
        let calls = written.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["fields"]["负责人"], json!(["成员乙"]));

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn historical_duplicate_comment_replies_94_and_93_cleaned_on_sync_and_preserves_valid_reclaim() {
        use axum::routing::delete;
        let (hub, pid, _alice_h, _bob_h, _charlie_h) = setup_team_with_project();
        let owner_tok = hub.issue_token(&hub.db(), "owner", None).unwrap();
        let owner_h = auth_header(&owner_tok);
        {
            let db = hub.db();
            db.execute("UPDATE users SET display_name='成员甲' WHERE id='owner'", [])
                .unwrap();
            db.execute(
                "INSERT INTO users VALUES ('member_b','member_b','成员乙','h','member',5,NULL)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO hub_project_members VALUES (?1,'member_b','developer',1)",
                [&pid],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id, open_id, feishu_name, bound_at, updated_at)
                 VALUES ('owner','ou_pengpeng','成员甲',1,1),('member_b','ou_member_b','成员乙',1,1)",
                [],
            )
            .unwrap();
        }

        let store_comments: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(vec![
            // 1. 94-CMT：历史已解决评论，存在两条相同认领回复 + 一条完成回复
            json!({
                "comment_id": "cmt_94",
                "user_id": "ou_pengpeng",
                "is_solved": true,
                "reply_list": {
                    "replies": [
                        {
                            "reply_id": "r94_human",
                            "create_time": 1700000100,
                            "content": {"elements": [
                                {"type": "person", "person": {"user_id": "ou_pengpeng"}},
                                {"type": "text_run", "text_run": {"text": " WIN-AB27-94-CMT 历史双认领复测"}}
                            ]}
                        },
                        {
                            "reply_id": "r94_claim_1",
                            "create_time": 1700000110,
                            "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 成员乙 已认领处理"}}]}
                        },
                        {
                            "reply_id": "r94_claim_2",
                            "create_time": 1700000111,
                            "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 成员乙 已认领处理"}}]}
                        },
                        {
                            "reply_id": "r94_done",
                            "create_time": 1700000120,
                            "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 已完成（待验收）：WIN-AB27-94-OK"}}]}
                        }
                    ]
                }
            }),
            // 2. 93-CMT：历史已解决评论，乱序返回且存在两条相同完成说明
            json!({
                "comment_id": "cmt_93",
                "user_id": "ou_pengpeng",
                "is_solved": true,
                "reply_list": {
                    "replies": [
                        {
                            "reply_id": "r93_claim",
                            "create_time": 1700000210,
                            "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 成员乙 已认领处理"}}]}
                        },
                        {
                            "reply_id": "r93_done_1",
                            "create_time": 1700000220,
                            "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 已完成（待验收）：WIN-AB27-97-OK"}}]}
                        },
                        {
                            "reply_id": "r93_done_2",
                            "create_time": 1700000221,
                            "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 已完成（待验收）：WIN-AB27-97-OK"}}]}
                        },
                        {
                            "reply_id": "r93_human",
                            "create_time": 1700000200,
                            "content": {"elements": [
                                {"type": "person", "person": {"user_id": "ou_member_b"}},
                                {"type": "text_run", "text_run": {"text": " WIN-AB27-93-CMT 原生评论转任务复测"}}
                            ]}
                        }
                    ]
                }
            }),
            // 3. 合法认领 -> 释放 -> 再次认领：绝不能误删第二次认领
            json!({
                "comment_id": "cmt_reclaim",
                "user_id": "ou_pengpeng",
                "is_solved": false,
                "reply_list": {
                    "replies": [
                        {
                            "reply_id": "rr_human",
                            "create_time": 1700000300,
                            "content": {"elements": [
                                {"type": "person", "person": {"user_id": "ou_member_b"}},
                                {"type": "text_run", "text_run": {"text": " 释放后再认领测试"}}
                            ]}
                        },
                        {
                            "reply_id": "rr_claim_1",
                            "create_time": 1700000310,
                            "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 成员乙 已认领处理"}}]}
                        },
                        {
                            "reply_id": "rr_release",
                            "create_time": 1700000320,
                            "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 已释放回待认领池"}}]}
                        },
                        {
                            "reply_id": "rr_claim_2",
                            "create_time": 1700000330,
                            "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 成员乙 已认领处理"}}]}
                        }
                    ]
                }
            }),
            // 4. 飞书侧无权删除旧回复（返回 1069303）：不得阻断同步，且 Hub 胶囊正文仍自动去重
            json!({
                "comment_id": "cmt_perm_denied",
                "user_id": "ou_pengpeng",
                "is_solved": true,
                "reply_list": {
                    "replies": [
                        {
                            "reply_id": "rp_human",
                            "create_time": 1700000400,
                            "content": {"elements": [
                                {"type": "person", "person": {"user_id": "ou_member_b"}},
                                {"type": "text_run", "text_run": {"text": " 权限受限降级去重测试"}}
                            ]}
                        },
                        {
                            "reply_id": "rp_done_1",
                            "create_time": 1700000410,
                            "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 已完成（待验收）：OK"}}]}
                        },
                        {
                            "reply_id": "rp_done_2",
                            "create_time": 1700000411,
                            "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 已完成（待验收）：OK"}}]}
                        }
                    ]
                }
            }),
        ]));

        let deleted_calls: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let sc_get = store_comments.clone();
        let sc_del = store_comments.clone();
        let dc = deleted_calls.clone();

        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "tok_clean", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables",
                get(|| async { Json(json!({"code": 0, "data": {"items": [], "has_more": false}})) }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments",
                get(move || {
                    let sc = sc_get.clone();
                    async move {
                        let items = sc.lock().unwrap().clone();
                        Json(json!({"code": 0, "data": {"items": items, "has_more": false}}))
                    }
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments/{cid}/replies/{rid}",
                delete(move |AxumPath((_token, cid, rid)): AxumPath<(String, String, String)>, Query(q): Query<HashMap<String, String>>| {
                    let sc = sc_del.clone();
                    let dc = dc.clone();
                    async move {
                        let ft = q.get("file_type").cloned().unwrap_or_default();
                        if cid == "cmt_perm_denied" {
                            return Json(json!({"code": 1069303, "msg": "permission denied"}));
                        }
                        dc.lock().unwrap().push((ft, cid.clone(), rid.clone()));
                        let mut guard = sc.lock().unwrap();
                        for c in guard.iter_mut() {
                            if c.get("comment_id").and_then(Value::as_str) == Some(cid.as_str())
                                && let Some(arr) = c.pointer_mut("/reply_list/replies").and_then(Value::as_array_mut)
                            {
                                arr.retain(|r| r.get("reply_id").and_then(Value::as_str) != Some(rid.as_str()));
                            }
                        }
                        Json(json!({"code": 0, "msg": "success", "data": {}}))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = FeishuBotApi::with_base("cli_clean", "sec_clean", Brand::Feishu, format!("http://{addr}"));

        let Json(created) = create_binding_with_api(
            &hub,
            Some(&api),
            &owner_h,
            &pid,
            CreateBindingReq {
                doc_url: "https://acme.feishu.cn/base/AppClean9493".into(),
                kind: Some("buglist".into()),
                title: Some("94/93 历史评论清理回归表".into()),
                writeback_enabled: true,
                poll_enabled: true,
                intake_form_url: None,
                intake_config: None,
            },
        )
        .await
        .unwrap();
        let bid = created["binding"]["id"].as_str().unwrap().to_string();
        let binding = load_binding(&hub.db(), &bid).unwrap().unwrap();

        // 预置历史已被污染的 94-CMT、93-CMT 与权限受限已完结胶囊
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO capsules
                 (id, no, from_user, to_user, title, body, project_id, status, source_kind, source_ref, source_url, source_meta_json, created_at, updated_at)
                 VALUES
                 ('cap_94', 44, 'owner', 'member_b', '@成员甲 WIN-AB27-94-CMT 历史双认领复测',
                  '@成员甲 WIN-AB27-94-CMT 历史双认领复测\n[DevPulse] 成员乙 已认领处理\n[DevPulse] 成员乙 已认领处理\n[DevPulse] 已完成（待验收）：WIN-AB27-94-OK',
                  ?1, 'done', 'feishu_mention', 'AppClean9493:comment:cmt_94', 'https://acme.feishu.cn/base/AppClean9493', '{}', 1, 1),
                 ('cap_93', 42, 'owner', 'member_b', '[DevPulse] 成员乙 已认领处理',
                  '@成员乙 WIN-AB27-93-CMT 原生评论转任务复测\n[DevPulse] 成员乙 已认领处理\n[DevPulse] 已完成（待验收）：WIN-AB27-97-OK\n[DevPulse] 已完成（待验收）：WIN-AB27-97-OK',
                  ?1, 'done', 'feishu_mention', 'AppClean9493:comment:cmt_93', 'https://acme.feishu.cn/base/AppClean9493', '{}', 1, 1),
                 ('cap_perm', 45, 'owner', 'member_b', '@成员乙 权限受限降级去重测试',
                  '@成员乙 权限受限降级去重测试\n[DevPulse] 已完成（待验收）：OK\n[DevPulse] 已完成（待验收）：OK',
                  ?1, 'done', 'feishu_mention', 'AppClean9493:comment:cmt_perm_denied', 'https://acme.feishu.cn/base/AppClean9493', '{}', 1, 1)",
                [&pid],
            )
            .unwrap();
        }

        // 1. 首次同步：自动清理飞书侧 94-CMT 重复认领与 93-CMT 重复完成说明，同时收敛 Hub 胶囊正文与被污染标题
        let s1 = sync_binding_with_api(&hub, &binding, &api).await.unwrap();
        assert_eq!(s1.cleaned_duplicate_replies, 2, "应清理 94-CMT 重复认领与 93-CMT 重复完成共 2 条");
        assert_eq!(s1.updated, 3, "三条历史已完结胶囊应全部刷新为去重干净正文/标题");
        assert_eq!(s1.created_directed, 1, "cmt_reclaim 新建定向胶囊");

        {
            let dels = deleted_calls.lock().unwrap();
            assert_eq!(dels.len(), 2);
            assert!(dels.contains(&("bitable".into(), "cmt_94".into(), "r94_claim_2".into())));
            assert!(dels.contains(&("bitable".into(), "cmt_93".into(), "r93_done_2".into())));
        }
        {
            let cs = store_comments.lock().unwrap();
            assert_eq!(cs[0].pointer("/reply_list/replies").unwrap().as_array().unwrap().len(), 3);
            assert_eq!(cs[1].pointer("/reply_list/replies").unwrap().as_array().unwrap().len(), 3);
            assert_eq!(
                cs[2].pointer("/reply_list/replies").unwrap().as_array().unwrap().len(),
                4,
                "合法 认领->释放->再认领 必须保留全部 4 条回复"
            );
        }
        {
            let db = hub.db();
            let (t94, b94): (String, String) = db
                .query_row("SELECT title, body FROM capsules WHERE id='cap_94'", [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            assert_eq!(t94, "@成员甲 WIN-AB27-94-CMT 历史双认领复测");
            assert_eq!(b94.matches("[DevPulse] 成员乙 已认领处理").count(), 1);
            assert_eq!(b94.matches("[DevPulse] 已完成（待验收）：WIN-AB27-94-OK").count(), 1);

            let (t93, b93): (String, String) = db
                .query_row("SELECT title, body FROM capsules WHERE id='cap_93'", [], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap();
            assert_eq!(t93, "@成员乙 WIN-AB27-93-CMT 原生评论转任务复测", "被系统回复污染的标题必须自愈恢复");
            assert_eq!(b93.matches("[DevPulse] 成员乙 已认领处理").count(), 1);
            assert_eq!(b93.matches("[DevPulse] 已完成（待验收）：WIN-AB27-97-OK").count(), 1);

            let bperm: String = db
                .query_row("SELECT body FROM capsules WHERE id='cap_perm'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(bperm.matches("[DevPulse] 已完成（待验收）：OK").count(), 1);
        }

        // 2. 二次同步：严格幂等，不再删除任何回复也不再产生更新
        let s2 = sync_binding_with_api(&hub, &binding, &api).await.unwrap();
        assert_eq!(s2.cleaned_duplicate_replies, 0);
        assert_eq!(s2.updated, 0);
        assert_eq!(deleted_calls.lock().unwrap().len(), 2);

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn comment_writeback_is_idempotent_against_retries_and_done_outbox_holds_lease() {
        use axum::routing::{delete, patch};
        let (hub, pid, alice_h, _bob_h, _charlie_h) = setup_team_with_project();
        let replies_state: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(vec![json!({
            "reply_id": "r_human",
            "create_time": 1700001000,
            "content": {"elements": [{"type": "text_run", "text_run": {"text": "@爱丽丝 原生评论回写防重测试"}}]}
        })]));
        let post_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let delete_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let solved_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let next_seq = Arc::new(std::sync::atomic::AtomicUsize::new(1));

        let rs_get = replies_state.clone();
        let rs_post = replies_state.clone();
        let rs_del = replies_state.clone();
        let pc = post_count.clone();
        let dc = delete_count.clone();
        let sc = solved_count.clone();
        let ns = next_seq.clone();

        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "tok_wb", "expire": 7200})) }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments/{cid}/replies",
                get(move || {
                    let rs = rs_get.clone();
                    async move {
                        let items = rs.lock().unwrap().clone();
                        Json(json!({"code": 0, "data": {"items": items, "has_more": false}}))
                    }
                })
                .post(move |Json(body): Json<Value>| {
                    let rs = rs_post.clone();
                    let pc = pc.clone();
                    let ns = ns.clone();
                    async move {
                        pc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let seq = ns.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let rid = format!("r_bot_{seq}");
                        rs.lock().unwrap().push(json!({
                            "reply_id": rid,
                            "create_time": 1700001000 + seq as i64,
                            "content": body["content"].clone()
                        }));
                        Json(json!({"code": 0, "data": {"reply_id": rid}}))
                    }
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments/{cid}/replies/{rid}",
                delete(move |AxumPath((_t, _c, rid)): AxumPath<(String, String, String)>| {
                    let rs = rs_del.clone();
                    let dc = dc.clone();
                    async move {
                        dc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        rs.lock()
                            .unwrap()
                            .retain(|r| r.get("reply_id").and_then(Value::as_str) != Some(rid.as_str()));
                        Json(json!({"code": 0, "msg": "success", "data": {}}))
                    }
                }),
            )
            .route(
                "/open-apis/drive/v1/files/{token}/comments/{cid}",
                patch(move || {
                    let sc = sc.clone();
                    async move {
                        sc.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        Json(json!({"code": 0, "data": {}}))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = FeishuBotApi::with_base("cli_wb", "sec_wb", Brand::Feishu, format!("http://{addr}"));

        // 1. 重复执行 claim 回写两次 -> 仅发出 1 次 POST，绝不产生双认领回复
        perform_comment_writeback(&api, "AppWb", "bitable", "cmt_wb", "claim", &json!({"assignee_name": "成员乙"}))
            .await
            .unwrap();
        perform_comment_writeback(&api, "AppWb", "bitable", "cmt_wb", "claim", &json!({"assignee_name": "成员乙"}))
            .await
            .unwrap();
        assert_eq!(post_count.load(std::sync::atomic::Ordering::SeqCst), 1);

        // 2. 先写无说明 done，再升级为带说明 done -> 写入带说明版本并自动清理旧的无说明版本
        perform_comment_writeback(&api, "AppWb", "bitable", "cmt_wb", "done", &json!({"note": ""}))
            .await
            .unwrap();
        assert_eq!(post_count.load(std::sync::atomic::Ordering::SeqCst), 2);
        perform_comment_writeback(&api, "AppWb", "bitable", "cmt_wb", "done", &json!({"note": "WIN-AB27-97-OK"}))
            .await
            .unwrap();
        assert_eq!(post_count.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert_eq!(delete_count.load(std::sync::atomic::Ordering::SeqCst), 1);

        // 3. 再次重复写入同说明 done 或无说明 done -> 0 次新 POST，但仍确保 is_solved=true
        let solved_before = solved_count.load(std::sync::atomic::Ordering::SeqCst);
        perform_comment_writeback(&api, "AppWb", "bitable", "cmt_wb", "done", &json!({"note": "WIN-AB27-97-OK"}))
            .await
            .unwrap();
        perform_comment_writeback(&api, "AppWb", "bitable", "cmt_wb", "done", &json!({"note": ""}))
            .await
            .unwrap();
        assert_eq!(post_count.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert_eq!(solved_count.load(std::sync::atomic::Ordering::SeqCst), solved_before + 2);
        assert_eq!(replies_state.lock().unwrap().len(), 3, "仅保留：原评论 + 1条认领 + 1条带说明完成");

        // 4. 验证 capsule_status("done") 写入 Outbox 时带有 15s 租约，避免后台 drain 并发双发
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO hub_feishu_bindings
                 (id, project_id, doc_url, doc_type, doc_token, table_id, kind, title, writeback_enabled, poll_enabled, created_by, created_at, updated_at)
                 VALUES ('b_lease', ?1, 'https://acme.feishu.cn/base/AppWb', 'bitable', 'AppWb', '', 'buglist', 'Lease', 1, 1, 'owner', 1, 1)",
                [&pid],
            )
            .unwrap();
            db.execute(
                "INSERT INTO capsules
                 (id, no, from_user, to_user, title, body, project_id, status, source_kind, source_ref, source_url, source_meta_json, created_at, updated_at)
                 VALUES ('cap_done_lease', 99, 'owner', 'alice', 'Done lease test', 'body', ?1, 'accepted', 'feishu_mention',
                         'AppWb:comment:cmt_wb', 'https://acme.feishu.cn/base/AppWb',
                         '{\"binding_id\":\"b_lease\",\"file_type\":\"bitable\",\"comment_id\":\"cmt_wb\"}', 1, 1)",
                [&pid],
            )
            .unwrap();
        }
        // 未配置 Hub 全局 feishu_api 时，maybe_writeback_done 返回 attempted=false，Outbox 行保留以便核验 lease_until
        let _ = crate::capsule_status(
            State(hub.clone()),
            alice_h,
            Path("cap_done_lease".into()),
            Json(crate::StatusReq {
                status: "done".into(),
                note: Some("并发防重".into()),
            }),
        )
        .await
        .unwrap();
        let lease_until: i64 = hub
            .db()
            .query_row(
                "SELECT lease_until FROM bitable_writeback_outbox WHERE capsule_id='cap_done_lease' AND stage='done'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            lease_until > now_ms(),
            "done 阶段入队 Outbox 必须持有租约防止后台 worker 与同步先行回写并发双发，实际 lease_until={lease_until}"
        );
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 0, "租约期内后台 drain 绝不可抢跑");

        srv.abort();
        let _ = srv.await;
    }

    /// 回归测试（v0.2.101 实测复现）：
    /// Hub 成员「成员乙」误绑到飞书实名为「成员甲」的 open_id（且历史 feishu_name 被伪造写成了「成员乙」），
    /// 认领回写后飞书多维表「负责人」人员列实际渲染为「成员甲」。
    /// 必须做到：
    /// 1) 认领回写 PUT 响应与同步拉取均自动收割飞书真实姓名，将 feishu_member_bindings.feishu_name 从「成员乙」自愈为「成员甲」；
    /// 2) 胶囊 source_meta 立即记录 assignee_field/assignee_field_type/feishu_raw_assignee_name，并标注 feishu_account_mismatch + feishu_account_collision_user="成员甲"；
    /// 3) /api/capsules、/api/contacts、/api/feishu/oauth/binding 如实暴露实名与撞名告警（占位名「飞书个人用户」绝不伪造为 Hub display_name）；
    /// 4) 管理员可通过 DELETE /api/members/{id}/feishu-binding 解绑错绑账号并写审计日志，普通成员调用被 403 拒绝；
    /// 5) 机器人名称过滤动态兼容「DevPulse助手」（示例团队）与「团队派活助手」（另一团队 Hub），互不混淆。
    #[tokio::test]
    async fn cross_bound_feishu_account_self_heals_real_name_and_exposes_collision_mismatch() {
        use axum::{Router, routing::{get, post}};

        let app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({ "code": 0, "tenant_access_token": "tok_cb", "expire": 7200 })) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/AppCB/tables",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": { "items": [{ "table_id": "tblReq", "name": "需求管理" }], "has_more": false }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/AppCB/tables/tblReq/fields",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [
                                { "field_id": "f1", "field_name": "标题", "type": 1 },
                                { "field_id": "f2", "field_name": "负责人", "type": 11 },
                                { "field_id": "f3", "field_name": "状态", "type": 3, "property": { "options": [{"name": "待处理"}, {"name": "开发中"}] } }
                            ],
                            "has_more": false
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/AppCB/tables/tblReq/records",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "items": [{
                                "record_id": "rec_cb_1",
                                "created_by": { "id": "ou_bot_team", "name": "团队派活助手" },
                                "fields": {
                                    "标题": "devpulse：DP101-C8-MAP 负责人映射实测",
                                    "负责人": [{ "id": "ou_demo_0097", "name": "成员甲" }],
                                    "状态": "开发中"
                                }
                            }],
                            "has_more": false
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/AppCB/tables/tblReq/records/rec_cb_1",
                get(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "record": {
                                "record_id": "rec_cb_1",
                                "fields": {
                                    "标题": "devpulse：DP101-C8-MAP 负责人映射实测",
                                    "负责人": [{ "id": "ou_demo_0097", "name": "成员甲" }],
                                    "状态": "开发中"
                                }
                            }
                        }
                    }))
                })
                .put(|| async {
                    Json(json!({
                        "code": 0,
                        "data": {
                            "record": {
                                "record_id": "rec_cb_1",
                                "fields": {
                                    "标题": "devpulse：DP101-C8-MAP 负责人映射实测",
                                    "负责人": [{ "id": "ou_demo_0097", "name": "成员甲" }],
                                    "状态": "开发中"
                                }
                            }
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/drive/v1/files/AppCB/comments",
                get(|| async { Json(json!({ "code": 0, "data": { "items": [], "has_more": false } })) }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let hub = Hub::open(&dir.path().join("hub.db")).unwrap();
        let (peng_h, xigua_h, pid) = {
            let db = hub.db();
            db.execute("INSERT INTO users VALUES ('member_a','member_a','成员甲','h','admin',1,NULL)", []).unwrap();
            db.execute("INSERT INTO users VALUES ('member_b','xx','成员乙','h','member',2,NULL)", []).unwrap();
            let t_peng = hub.issue_token(&db, "member_a", None).unwrap();
            let t_xigua = hub.issue_token(&db, "member_b", None).unwrap();
            // 复现 v0.2.101 实况：成员乙被绑到飞书实名为「成员甲」的 ou_demo_0097 且 feishu_name 被历史伪造成「成员乙」；
            // 成员甲绑到占位名「飞书个人用户」的另一个账号 ou_a86b_576f
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
                 VALUES ('member_b','ou_demo_0097','成员乙',1,1)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at)
                 VALUES ('member_a','ou_a86b_576f','飞书个人用户',1,1)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at)
                 VALUES ('p_cb','cb','测试飞书联动','private','member_a',1,1)",
                [],
            )
            .unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('p_cb','member_a','maintainer',1)", []).unwrap();
            db.execute("INSERT INTO hub_project_members VALUES ('p_cb','member_b','developer',1)", []).unwrap();
            db.execute(
                "INSERT INTO hub_feishu_bindings
                 (id, project_id, doc_url, doc_type, doc_token, table_id, kind, title, writeback_enabled, poll_enabled, created_by, created_at, updated_at)
                 VALUES ('b_cb','p_cb','https://my.feishu.cn/base/AppCB?table=tblReq','bitable','AppCB','tblReq','buglist','需求表',1,1,'member_a',1,1)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO capsules
                 (id, no, from_user, to_user, title, body, project_id, status, source_kind, source_ref, source_url, source_meta_json, reporter_open_id, reporter_name, created_at, updated_at)
                 VALUES ('cap_cb_66', 66, 'member_a', NULL, 'devpulse：DP101-C8-MAP 负责人映射实测', 'body', 'p_cb', 'pool', 'feishu_record',
                         'AppCB:tblReq:rec_cb_1', 'https://my.feishu.cn/base/AppCB?table=tblReq&record=rec_cb_1',
                         '{\"binding_id\":\"b_cb\",\"app_token\":\"AppCB\",\"table_id\":\"tblReq\",\"record_id\":\"rec_cb_1\",\"writeback_enabled\":true}',
                         'ou_a86b_576f', '成员甲', 1, 1)",
                [],
            )
            .unwrap();
            (auth_header(&t_peng), auth_header(&t_xigua), "p_cb".to_string())
        };

        // 1. 成员乙认领并触发多维表回写
        let _ = crate::claim_capsule(State(hub.clone()), xigua_h.clone(), Path("cap_cb_66".into()))
            .await
            .unwrap();
        let api = FeishuBotApi::with_base("app_cb", "sec_cb", Brand::Feishu, format!("http://{addr}"));
        let sm: Value = {
            let raw: String = hub
                .db()
                .query_row("SELECT source_meta_json FROM capsules WHERE id='cap_cb_66'", [], |r| r.get(0))
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        let wb = maybe_writeback_claim_with_api(&hub, Some(&api), "cap_cb_66", &sm, "member_b", "成员乙").await;
        assert_eq!(wb["ok"], true);
        assert_eq!(wb["assignee_field"], "负责人");
        assert_eq!(wb["assignee_field_type"], 11);
        assert_eq!(wb["feishu_raw_assignee_name"], "成员甲");

        // 2. 验证 feishu_member_bindings.feishu_name 已立即从伪造的「成员乙」自愈为真实「成员甲」
        let healed_fname: String = hub
            .db()
            .query_row(
                "SELECT feishu_name FROM feishu_member_bindings WHERE user_id='member_b'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(healed_fname, "成员甲", "必须从飞书回显中自愈出真实飞书账号名「成员甲」");

        // 模拟生产 claim_capsule 同步回写成功后清理对应 outbox 行，让随后的 sync_binding_with_api 真实走完 apply_source_items
        let _ = hub
            .db()
            .execute("DELETE FROM bitable_writeback_outbox WHERE capsule_id='cap_cb_66' AND stage='claim'", []);

        // 3. 验证同步后胶囊元数据持续显性暴露 feishu_account_mismatch + 撞名成员「成员甲」，且不把「团队派活助手」误作提单人
        let binding = {
            let db = hub.db();
            load_binding(&db, "b_cb").unwrap().unwrap()
        };
        let _ = sync_binding_with_api(&hub, &binding, &api).await.unwrap();
        let Json(detail) = crate::get_capsule(
            State(hub.clone()),
            xigua_h.clone(),
            Path("cap_cb_66".into()),
            axum::extract::Query(crate::CapsuleDetailQuery::default()),
        )
        .await
        .unwrap();
        let cap = &detail["capsule"];
        assert_eq!(cap["to_name"], "成员乙");
        assert_eq!(cap["to_feishu_name"], "成员甲");
        assert_eq!(cap["to_feishu_open_id_tail"], "0097");
        assert_eq!(cap["source_meta"]["assignee_field"], "负责人");
        assert_eq!(cap["source_meta"]["feishu_raw_assignee_name"], "成员甲");
        assert_eq!(cap["source_meta"]["feishu_account_mismatch"], true);
        assert_eq!(cap["source_meta"]["feishu_account_name"], "成员甲");
        assert_eq!(cap["source_meta"]["feishu_account_collision_user"], "成员甲");
        assert_eq!(
            cap["source_meta"]["reporter_name"], "成员甲",
            "另一团队 Hub 机器人「团队派活助手」的 created_by 绝不能覆盖原提单人"
        );
        assert!(is_bot_display_name("DevPulse助手", None, None));
        assert!(is_bot_display_name("团队派活助手", None, None));
        assert!(is_bot_display_name("自定义机器人", Some("自定义机器人"), None));

        // 4. 验证 /api/feishu/oauth/binding 与 /api/contacts 准确返回实名/尾号/撞名告警，且不伪造占位名
        let Json(xigua_bind) = crate::feishu::get_binding(State(hub.clone()), xigua_h.clone())
            .await
            .unwrap();
        assert_eq!(xigua_bind["binding"]["feishu_name"], "成员甲");
        assert_eq!(xigua_bind["identity"]["real_feishu_name"], "成员甲");
        assert_eq!(xigua_bind["identity"]["open_id_tail"], "0097");
        assert_eq!(xigua_bind["identity"]["name_mismatch"], true);
        assert_eq!(xigua_bind["identity"]["collision_with"], "成员甲");

        let Json(peng_bind) = crate::feishu::get_binding(State(hub.clone()), peng_h.clone())
            .await
            .unwrap();
        assert_eq!(peng_bind["binding"]["feishu_name"], "", "占位名「飞书个人用户」绝不可伪造为 Hub display_name");
        assert!(peng_bind["identity"]["real_feishu_name"].is_null());
        assert_eq!(peng_bind["identity"]["open_id_tail"], "576f");

        let Json(contacts_res) = crate::contacts(State(hub.clone()), peng_h.clone()).await.unwrap();
        let users = contacts_res["users"].as_array().unwrap();
        let xigua_row = users.iter().find(|u| u["id"] == "member_b").unwrap();
        assert_eq!(xigua_row["feishu_bound"], true);
        assert_eq!(xigua_row["feishu_name"], "成员甲");
        assert_eq!(xigua_row["feishu_open_id_tail"], "0097");
        assert_eq!(xigua_row["feishu_name_mismatch"], true);
        assert_eq!(xigua_row["feishu_name_collision_with"], "成员甲");
        let peng_row = users.iter().find(|u| u["id"] == "member_a").unwrap();
        assert_eq!(peng_row["feishu_bound"], true);
        assert!(peng_row["feishu_name"].is_null(), "占位名在通讯录不得伪装为 Hub 名");

        // 5. 普通成员不可解绑他人飞书（403），管理员可解绑错绑成员并写审计日志
        let forbid = crate::admin_unbind_member_feishu(State(hub.clone()), xigua_h.clone(), Path("member_a".into())).await;
        assert_eq!(forbid.unwrap_err().0, StatusCode::FORBIDDEN);
        let Json(unbound) = crate::admin_unbind_member_feishu(State(hub.clone()), peng_h.clone(), Path("member_b".into()))
            .await
            .unwrap();
        assert_eq!(unbound["ok"], true);
        assert_eq!(unbound["removed"], true);
        let audit_cnt: i64 = hub
            .db()
            .query_row("SELECT COUNT(*) FROM audit_logs WHERE action='member.feishu_unbind' AND target_id='member_b'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(audit_cnt, 1);

        let _ = pid;
        srv.abort();
        let _ = srv.await;
    }

    #[test]
    fn quoted_intake_formats_blockquote_like_doc_comment_and_selects_title_by_length() {
        // 1. 单行/多行引用块与文档评论 quote 格式一致
        assert_eq!(
            format_quoted_message_block(None, "登录按钮点击无响应"),
            "> 登录按钮点击无响应"
        );
        assert_eq!(
            format_quoted_message_block(Some("张三"), "登录按钮点击无响应"),
            "> 张三：登录按钮点击无响应"
        );
        assert_eq!(
            format_quoted_message_block(Some("张三"), "第一行报错\n\n第二行堆栈"),
            "> 张三：第一行报错\n>\n> 第二行堆栈"
        );
        // 占位名不拼进引用前缀
        assert_eq!(
            format_quoted_message_block(Some("飞书个人用户"), "接口超时"),
            "> 接口超时"
        );

        // 2. 标题优先取提单正文（>= 6 有效字符）
        let long_ctx = QuotedIntakeContext::Fetched {
            parent_id: "om_p1".into(),
            sender_name: Some("张三".into()),
            text: "控制台返回 502 Bad Gateway".into(),
        };
        let c_long = compose_quoted_intake("支付确认接口502超时问题排查", Some(&long_ctx));
        assert_eq!(c_long.title, "支付确认接口502超时问题排查");
        assert_eq!(
            c_long.description,
            "> 张三：控制台返回 502 Bad Gateway\n\n支付确认接口502超时问题排查"
        );

        // 3. 提单正文太短（< 6 有效字符）或为空时，标题取被引用原文
        let c_short = compose_quoted_intake("看下", Some(&long_ctx));
        assert_eq!(c_short.title, "控制台返回 502 Bad Gateway");
        assert_eq!(c_short.description, "> 张三：控制台返回 502 Bad Gateway\n\n看下");

        let c_empty = compose_quoted_intake("", Some(&long_ctx));
        assert_eq!(c_empty.title, "控制台返回 502 Bad Gateway");
        assert_eq!(c_empty.description, "> 张三：控制台返回 502 Bad Gateway");

        // 4. 被引用消息为纯图片占位时：有简短正文优先取正文，无正文则取图片说明
        let img_ctx = QuotedIntakeContext::Fetched {
            parent_id: "om_img".into(),
            sender_name: Some("李四".into()),
            text: "[图片（原图见飞书群消息）]".into(),
        };
        let c_img_short = compose_quoted_intake("登录报错", Some(&img_ctx));
        assert_eq!(c_img_short.title, "登录报错");
        assert_eq!(c_img_short.description, "> 李四：[图片（原图见飞书群消息）]\n\n登录报错");

        let c_img_empty = compose_quoted_intake("", Some(&img_ctx));
        assert_eq!(c_img_empty.title, "[图片（原图见飞书群消息）]");
        assert_eq!(c_img_empty.description, "> 李四：[图片（原图见飞书群消息）]");

        // 5. 拉取失败不阻塞，保留原正文并携带 quote_notice
        let fail_ctx = QuotedIntakeContext::Failed {
            parent_id: "om_fail".into(),
            notice: "未拉到被引用消息原文（原消息已撤回），当前仅保留本次提单正文。".into(),
        };
        let c_fail = compose_quoted_intake("修一下订单金额显示异常", Some(&fail_ctx));
        assert_eq!(c_fail.title, "修一下订单金额显示异常");
        assert_eq!(c_fail.description, "修一下订单金额显示异常");
        assert!(c_fail.quote_notice.as_deref().unwrap().contains("未拉到被引用消息原文"));
    }
}
