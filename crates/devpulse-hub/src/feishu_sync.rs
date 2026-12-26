//! Hub 项目级飞书源头绑定、幂等同步（定向胶囊 / 待认领池）、非开发提单写回与双向状态回写（M3）。
//!
//! 铁律：飞书文档（多维表负责人字段、文档评论 `@`）是业务指派与认领的唯一真相源；
//! Hub 仅把飞书源头事项幂等同步为 `#H-xx` 定向胶囊（`status='open'`）或项目待认领池（`status='pool', to_user IS NULL`），
//! 并支持非开发成员在飞书群 `@机器人 #项目 提单` 先写飞书多维表源记录再生成胶囊/池项，以及可选的认领/完成回写飞书。

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use devpulse_core::capsule_category;
use devpulse_core::feishu::{FeishuBinding, FeishuDocKind, FeishuDocType, FeishuItemSource, build_item_source_url, parse_feishu_url};
use devpulse_core::ids::{new_id, now_ms};
use devpulse_feishu::api::{FeishuApiError, FeishuBotApi};
use devpulse_feishu::intake_fields::{
    GroupFieldDetection, IntakeFieldConfig, VersionFieldPlan, build_bitable_field_value,
    detect_group_field_and_semantic, plan_version_field_write, resolve_status_group_transition,
};
use devpulse_feishu::parser::{
    BitableSchemaHint, HubFeishuSourceItem, collect_comment_open_ids, collect_docx_open_ids, harvest_bitable_users,
    parse_docx_blocks, parse_hub_bitable_records, parse_hub_comments,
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
         CREATE INDEX IF NOT EXISTS idx_capsules_pool ON capsules(project_id, status, updated_at DESC);",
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
        Ok((resolved_app_token, items, kb_markdown)) => {
            let summary = apply_source_items(
                hub,
                &binding.project_id,
                &binding.id,
                &binding.title,
                &resolved_app_token,
                &items,
            )?;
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

async fn fetch_binding_source_items(
    hub: &Hub,
    binding: &BindingRecord,
    api: &FeishuBotApi,
) -> Result<(String, Vec<HubFeishuSourceItem>, String), ApiError> {
    let mut doc_type = FeishuDocType::parse(&binding.doc_type).unwrap_or(FeishuDocType::Docx);
    let mut token = binding.doc_token.clone();

    if doc_type == FeishuDocType::Wiki {
        let (obj_type, obj_token) = api
            .resolve_wiki_node(&token)
            .await
            .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("解析飞书 Wiki 节点失败：{e}")))?;
        token = obj_token;
        doc_type = match obj_type.as_str() {
            "bitable" => FeishuDocType::Bitable,
            "sheet" => FeishuDocType::Sheet,
            _ => FeishuDocType::Docx,
        };
    }

    // 预加载 Hub 成员飞书名字映射
    let mut user_names: HashMap<String, String> = {
        let db = hub.db();
        let mut out = HashMap::new();
        if let Ok(mut st) = db.prepare("SELECT open_id, feishu_name FROM feishu_member_bindings")
            && let Ok(rows) = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        {
            for (oid, name) in rows.flatten() {
                out.insert(oid, name);
            }
        }
        out
    };

    let mut items = Vec::new();
    let mut kb_sections: Vec<String> = Vec::new();
    match doc_type {
        FeishuDocType::Bitable => {
            let tables: Vec<(String, String)> = if !binding.table_id.is_empty() {
                vec![(binding.table_id.clone(), binding.title.clone())]
            } else {
                api.list_bitable_tables(&token)
                    .await
                    .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("读取多维表子表列表失败：{e}")))?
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
                let mut unresolved = HashSet::new();
                harvest_bitable_users(&records, &mut user_names, &mut unresolved);
                let parsed_items = parse_hub_bitable_records(
                    &binding.doc_url,
                    &token,
                    &tid,
                    Some(&tname),
                    &field_names,
                    &records,
                    &user_names,
                );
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
            if let Ok(comments) = api.list_drive_comments(&token, "bitable").await {
                let mut oids = HashSet::new();
                collect_comment_open_ids(&comments, &mut oids);
                for oid in oids {
                    if !user_names.contains_key(&oid)
                        && let Some(n) = api.resolve_member_name(None, &oid).await
                    {
                        user_names.insert(oid, n);
                    }
                }
                items.extend(parse_hub_comments(
                    &binding.doc_url,
                    FeishuDocType::Bitable,
                    &token,
                    &comments,
                    &user_names,
                ));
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
            let file_type = match doc_type {
                FeishuDocType::Sheet => "sheet",
                _ => "docx",
            };
            let comments = api
                .list_drive_comments(&token, file_type)
                .await
                .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("读取飞书文档评论失败：{e}")))?;
            let mut oids = HashSet::new();
            collect_comment_open_ids(&comments, &mut oids);
            for oid in oids {
                if !user_names.contains_key(&oid)
                    && let Some(n) = api.resolve_member_name(None, &oid).await
                {
                    user_names.insert(oid, n);
                }
            }
            items.extend(parse_hub_comments(
                &binding.doc_url,
                doc_type,
                &token,
                &comments,
                &user_names,
            ));
        }
    }

    Ok((token, items, kb_sections.join("\n\n")))
}

fn resolve_authorized_assignee(
    db: &Connection,
    project_id: &str,
    open_ids: &[String],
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
    Ok(None)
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
    // 保留已有扩展字段（例如完结备注、已通知的交接人、最近一次回写状态、卡片关联、回写开关与提单人信息）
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
            "reporter_open_id",
            "intended_assignee_open_id",
            "intended_assignee_name",
            "group_field",
            "group_value",
            "group_label",
            "group_notice",
            "comment_id",
            "file_type",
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
    if let Some(ref an) = item.assignee_name {
        obj.insert("assignee_name".into(), json!(an));
    }
    if !item.assignee_open_ids.is_empty() {
        obj.insert("assignee_open_ids".into(), json!(item.assignee_open_ids));
    }
    obj.insert("assignee_unbound".into(), json!(assignee_unbound));
    if let Some(ref rn) = item.reporter_name {
        obj.insert("reporter_name".into(), json!(rn));
    }
    if let Some(ref prio) = item.priority {
        obj.insert("priority".into(), json!(prio));
    }
    if let Some(ref st) = item.feishu_status {
        obj.insert("feishu_status".into(), json!(st));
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
                "SELECT EXISTS(SELECT 1 FROM bitable_writeback_outbox WHERE source_ref=?1)",
                [&item.source_ref],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if has_pending_outbox {
            continue;
        }

        let resolved_assignee = resolve_authorized_assignee(&tx, project_id, &item.assignee_open_ids)?;
        let has_feishu_assignee = !item.assignee_open_ids.is_empty()
            || item.assignee_name.as_deref().is_some_and(|s| !s.trim().is_empty());
        let assignee_unbound = has_feishu_assignee && resolved_assignee.is_none();

        let existing: Option<(String, i64, Option<String>, String, String, String, Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT id, no, to_user, status, title, body, source_url, source_meta_json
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
                    ))
                },
            )
            .optional()?;

        match existing {
            None => {
                if item.is_closed {
                    summary.skipped_closed += 1;
                    continue;
                }
                let meta_val = build_source_meta(binding_id, binding_title, app_token, item, assignee_unbound, None);
                let meta_json = serde_json::to_string(&meta_val).unwrap_or_default();
                let no: i64 = tx.query_row("SELECT COALESCE(MAX(no),0)+1 FROM capsules", [], |r| r.get(0))?;
                let id = new_id();

                if let Some((uid, _uname, _oid)) = resolved_assignee {
                    tx.execute(
                        "INSERT INTO capsules
                         (id, no, from_user, to_user, title, body, project_id, status,
                          source_kind, source_ref, source_url, source_meta_json, created_at, updated_at)
                         VALUES (?1,?2,'feishu-sync',?3,?4,?5,?6,'open',?7,?8,?9,?10,?11,?11)",
                        params![
                            id,
                            no,
                            uid,
                            item.title,
                            item.body,
                            project_id,
                            item.source_kind,
                            item.source_ref,
                            item.source_url,
                            meta_json,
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
                          source_kind, source_ref, source_url, source_meta_json, created_at, updated_at)
                         VALUES (?1,?2,'feishu-sync',NULL,?3,?4,?5,'pool',?6,?7,?8,?9,?10,?10)",
                        params![
                            id,
                            no,
                            item.title,
                            item.body,
                            project_id,
                            item.source_kind,
                            item.source_ref,
                            item.source_url,
                            meta_json,
                            now
                        ],
                    )?;
                    summary.created_pool += 1;
                }
                project_dirty = true;
                summary.last_capsule_id = Some(id);
                summary.last_capsule_no = Some(no);
            }
            Some((cap_id, cap_no, cur_to, cur_status, cur_title, cur_body, cur_url, cur_meta_raw)) => {
                let mut meta_val = build_source_meta(
                    binding_id,
                    binding_title,
                    app_token,
                    item,
                    assignee_unbound,
                    cur_meta_raw.as_deref(),
                );
                let mut meta_json = serde_json::to_string(&meta_val).unwrap_or_default();
                let content_changed = cur_title != item.title
                    || cur_body != item.body
                    || cur_url.as_deref() != Some(item.source_url.as_str())
                    || cur_meta_raw.as_deref() != Some(meta_json.as_str());

                if cur_status == "cancelled" {
                    // 消灭僵尸单：本地已软取消（取消提单/桌面删除飞书池项）的记录绝不因轮询被复活或改成 done
                    summary.skipped_closed += 1;
                } else if item.is_closed {
                    if cur_status != "done" {
                        tx.execute(
                            "UPDATE capsules SET status='done', title=?1, body=?2, source_url=?3, source_meta_json=?4, updated_at=?5 WHERE id=?6",
                            params![item.title, item.body, item.source_url, meta_json, now, cap_id],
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
                            "UPDATE capsules SET title=?1, body=?2, source_url=?3, source_meta_json=?4 WHERE id=?5",
                            params![item.title, item.body, item.source_url, meta_json, cap_id],
                        )?;
                        summary.updated += 1;
                    }
                } else {
                    match cur_status.as_str() {
                        "pool" => {
                            if let Some((new_uid, new_name, _)) = resolved_assignee {
                                tx.execute(
                                    "UPDATE capsules SET to_user=?1, status='open', title=?2, body=?3, source_url=?4, source_meta_json=?5, updated_at=?6 WHERE id=?7",
                                    params![new_uid, item.title, item.body, item.source_url, meta_json, now, cap_id],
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
                            } else if content_changed {
                                tx.execute(
                                    "UPDATE capsules SET title=?1, body=?2, source_url=?3, source_meta_json=?4, updated_at=?5 WHERE id=?6",
                                    params![item.title, item.body, item.source_url, meta_json, now, cap_id],
                                )?;
                                project_dirty = true;
                                summary.updated += 1;
                            }
                        }
                        "open" => {
                            if let Some((new_uid, new_name, _)) = resolved_assignee {
                                if cur_to.as_deref() != Some(new_uid.as_str()) {
                                    tx.execute(
                                        "UPDATE capsules SET to_user=?1, title=?2, body=?3, source_url=?4, source_meta_json=?5, updated_at=?6 WHERE id=?7",
                                        params![new_uid, item.title, item.body, item.source_url, meta_json, now, cap_id],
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
                                        "UPDATE capsules SET title=?1, body=?2, source_url=?3, source_meta_json=?4, updated_at=?5 WHERE id=?6",
                                        params![item.title, item.body, item.source_url, meta_json, now, cap_id],
                                    )?;
                                    summary.updated += 1;
                                }
                            } else {
                                // 飞书清空负责人（或改为未绑定人）且尚未认领 -> 退回待认领池
                                tx.execute(
                                    "UPDATE capsules SET to_user=NULL, status='pool', title=?1, body=?2, source_url=?3, source_meta_json=?4, updated_at=?5 WHERE id=?6",
                                    params![item.title, item.body, item.source_url, meta_json, now, cap_id],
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
                            // 已接手进行中的任务绝不强行抢夺；若飞书改派给他人，追加交接评论并双向提醒（同目标幂等去重）
                            if let Some((new_uid, new_name, _)) = resolved_assignee
                                && cur_to.as_deref() != Some(new_uid.as_str())
                            {
                                let prev_notified = meta_val
                                    .get("handover_notified_to")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                if prev_notified != new_uid {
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
                                        "UPDATE capsules SET title=?1, body=?2, source_url=?3, source_meta_json=?4, updated_at=?5 WHERE id=?6",
                                        params![item.title, item.body, item.source_url, meta_json, now, cap_id],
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
                                        &new_uid,
                                        "feishu-sync",
                                        "capsule_comment",
                                        &cap_id,
                                        &format!("#H-{cap_no} 飞书指派交接提醒"),
                                        &note,
                                    )? {
                                        user_notifications.push((new_uid, seq));
                                    }
                                    project_dirty = true;
                                    summary.handover_notified += 1;
                                }
                            } else if content_changed {
                                tx.execute(
                                    "UPDATE capsules SET title=?1, body=?2, source_url=?3, source_meta_json=?4, updated_at=?5 WHERE id=?6",
                                    params![item.title, item.body, item.source_url, meta_json, now, cap_id],
                                )?;
                                summary.updated += 1;
                            }
                        }
                        _ => {
                            if content_changed {
                                tx.execute(
                                    "UPDATE capsules SET title=?1, body=?2, source_url=?3, source_meta_json=?4 WHERE id=?5",
                                    params![item.title, item.body, item.source_url, meta_json, cap_id],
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
        // 自动类别：标题前缀优先，其次绑定表用途；已有类别不覆盖
        if let Some(category) = capsule_category::from_title(&item.title).or(binding_category) {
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

fn binding_file_type(doc_type: &str) -> &'static str {
    match doc_type {
        "bitable" => "bitable",
        "sheet" => "sheet",
        _ => "docx",
    }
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
        return Ok(Some(WritebackTarget::BitableRecord {
            app_token,
            table_id: table_id.to_string(),
            record_id: record_id.to_string(),
            intake_config: binding.intake_config,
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
        let file_type = source_meta
            .get("file_type")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| binding_file_type(&binding.doc_type))
            .to_string();
        return Ok(Some(WritebackTarget::DriveComment {
            file_token: app_token,
            file_type,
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
    let (target, claimer_open_id) = {
        let db = hub.db();
        let source_ref: Option<String> = db
            .query_row("SELECT source_ref FROM capsules WHERE id=?1", [capsule_id], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
            .flatten();
        let target = resolve_writeback_target(&db, source_meta, source_ref.as_deref()).ok().flatten();
        let oid: Option<String> = db
            .query_row(
                "SELECT open_id FROM feishu_member_bindings WHERE user_id=?1",
                [claimer_uid],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        (target, oid)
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
                claimer_name,
                &intake_config,
            )
            .await;
            match res {
                Ok(outcome) => {
                    let mut obj = json!({
                        "attempted": true,
                        "ok": true,
                        "stage": "claim",
                        "assignee_written": outcome.assignee_written,
                        "at": now_ms(),
                    });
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
                Ok(()) => json!({
                    "attempted": true,
                    "ok": true,
                    "stage": "claim",
                    "target": "drive_comment",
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
    if let Some((ref col, ftype)) = hint.resolve_assignee_field(intake_config.field_mapping.assignee.as_deref()) {
        if ftype == 11 {
            if let Some(oid) = claimer_open_id {
                patch.insert(col.clone(), json!([{ "id": oid }]));
                assignee_written = true;
            } else {
                assignee_skipped_unbound = true;
            }
        } else {
            patch.insert(col.clone(), json!(claimer_name));
            assignee_written = true;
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
    match api
        .update_bitable_record(app_token, table_id, record_id, Value::Object(patch.clone()))
        .await
    {
        Ok(()) => Ok(ClaimWritebackOutcome {
            assignee_written,
            assignee_skipped_unbound,
        }),
        Err(e) if !select_cols.is_empty() && patch.len() > select_cols.len() => {
            // 单选列被受限表拒收时剥离状态/分组单选列仅回写负责人
            for col in &select_cols {
                patch.remove(col.as_str());
            }
            api.update_bitable_record(app_token, table_id, record_id, Value::Object(patch))
                .await
                .map_err(|e2| format!("回写多维表失败：{e}（降级重试亦失败：{e2}）"))?;
            Ok(ClaimWritebackOutcome {
                assignee_written,
                assignee_skipped_unbound,
            })
        }
        Err(e) => Err(format!("回写多维表失败：{e}")),
    }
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
                Ok(()) => json!({ "attempted": true, "ok": true, "stage": "done", "target": "drive_comment", "at": now_ms() }),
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

const OUTBOX_BACKOFF_MS: [i64; 3] = [5_000, 20_000, 60_000];
const OUTBOX_LEASE_MS: i64 = 30_000;
const SUPPLEMENT_MAX_BYTES: usize = 8 * 1024;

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
    parse_outbox_backoff_ms(std::env::var("DEVPULSE_FEISHU_OUTBOX_BACKOFF_MS").ok().as_deref())
}

fn outbox_lease_ms() -> i64 {
    std::env::var("DEVPULSE_FEISHU_OUTBOX_LEASE_MS")
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .map(|v| v.clamp(200, 300_000))
        .unwrap_or(OUTBOX_LEASE_MS)
}

fn outbox_tick_duration() -> Duration {
    let ms = std::env::var("DEVPULSE_FEISHU_OUTBOX_TICK_MS")
        .ok()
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
    let source_meta: Value = meta_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or(Value::Null);
    let Some(target) = resolve_writeback_target(tx, &source_meta, source_ref_opt.as_deref())? else {
        return Ok(false);
    };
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

    let id = new_id();
    let mut payload = payload;
    if let Some(intake_config) = intake_cfg_opt
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("intake_config".into(), json!(intake_config));
    }
    let payload_str = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
    tx.execute(
        "INSERT INTO bitable_writeback_outbox
         (id, capsule_id, source_ref, app_token, table_id, record_id, stage, payload_json,
          attempts, next_retry_at, lease_until, created_at, updated_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,0,?9,0,?9,?9)",
        params![
            id,
            capsule_id,
            source_ref,
            outbox_app_token,
            outbox_table_id,
            outbox_record_id,
            stage,
            payload_str,
            now
        ],
    )?;
    Ok(true)
}

async fn perform_release_writeback(
    api: &FeishuBotApi,
    app_token: &str,
    table_id: &str,
    record_id: &str,
    intake_config: &IntakeFieldConfig,
) -> Result<(), String> {
    let fields_def = api
        .list_bitable_fields(app_token, table_id)
        .await
        .map_err(|e| format!("读取多维表字段失败：{e}"))?;
    let hint = BitableSchemaHint::from_fields(&fields_def);
    let mut patch = Map::new();
    if let Some((ref col, ftype)) = hint.resolve_assignee_field(intake_config.field_mapping.assignee.as_deref()) {
        if ftype == 11 {
            patch.insert(col.clone(), json!([]));
        } else {
            patch.insert(col.clone(), json!(""));
        }
    }
    let mut select_cols: Vec<String> = Vec::new();
    if let Some(ref col) = hint.status_field {
        patch.insert(col.clone(), json!(hint.resolve_status_value("release")));
        select_cols.push(col.clone());
    }
    if let Some((gcol, gval)) = resolve_status_group_transition(&hint, intake_config, "release") {
        patch.insert(gcol.clone(), gval);
        if !select_cols.contains(&gcol) {
            select_cols.push(gcol);
        }
    }
    if patch.is_empty() {
        return Ok(());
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
                .map_err(|e2| format!("回写释放退池失败：{e}（降级重试亦失败：{e2}）"))
        }
        Err(e) => Err(format!("回写释放退池失败：{e}")),
    }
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
) -> Result<(), String> {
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
                return Ok(());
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
    api.reply_drive_comment(file_token, file_type, comment_id, &text)
        .await
        .map_err(|e| format!("回写飞书文档评论失败：{e}"))
}

/// 立即拉取并投递当前到期的 Outbox 回写任务（单次批处理，返回已处理条数；支持测试直接驱动）。
pub(crate) async fn drain_writeback_outbox_once(hub: &Hub, api: &FeishuBotApi) -> usize {
    #[allow(clippy::type_complexity)]
    let batch: Vec<(String, String, String, String, String, String, String, i64)> = {
        let now = now_ms();
        let lease_until = now + outbox_lease_ms();
        let mut conn = hub.db();
        let res: rusqlite::Result<Vec<_>> = (|| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mut st = tx.prepare(
                "SELECT id, capsule_id, app_token, table_id, record_id, stage, payload_json, attempts
                 FROM bitable_writeback_outbox
                 WHERE next_retry_at <= ?1 AND lease_until <= ?1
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
    for (oid, capsule_id, app_token, table_id, record_id, stage, payload_raw, attempts) in batch {
        let payload: Value = serde_json::from_str(&payload_raw).unwrap_or(Value::Null);
        let intake_config: IntakeFieldConfig = payload
            .get("intake_config")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let exec_res: Result<Value, String> = if let Some(file_type) = table_id.strip_prefix(COMMENT_OUTBOX_TABLE_PREFIX) {
            perform_comment_writeback(api, &app_token, file_type, &record_id, &stage, &payload)
                .await
                .map(|()| {
                    json!({
                        "attempted": true,
                        "ok": true,
                        "stage": stage,
                        "target": "drive_comment",
                        "comment_id": record_id,
                        "at": now_ms(),
                    })
                })
        } else {
            match stage.as_str() {
                "claim" => {
                    let claimer_oid = payload.get("assignee_open_id").and_then(Value::as_str).filter(|s| !s.is_empty());
                    let claimer_name = payload.get("assignee_name").and_then(Value::as_str).unwrap_or("成员");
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
                            let mut rep = json!({
                                "attempted": true,
                                "ok": true,
                                "stage": "claim",
                                "assignee_written": o.assignee_written,
                                "at": now_ms(),
                            });
                            if o.assignee_skipped_unbound {
                                rep["assignee_skipped"] = json!("unbound");
                            }
                            rep
                        })
                }
                "release" => perform_release_writeback(api, &app_token, &table_id, &record_id, &intake_config)
                    .await
                    .map(|()| json!({"attempted": true, "ok": true, "stage": "release", "at": now_ms()})),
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
                let backoffs = outbox_backoff_ms();
                if let Some(&backoff) = backoffs.get(attempts as usize) {
                    let _ = hub.db().execute(
                        "UPDATE bitable_writeback_outbox
                         SET attempts=?1, next_retry_at=?2, lease_until=0, last_error=?3, updated_at=?4
                         WHERE id=?5",
                        params![next_attempts, now + backoff, err_msg, now, oid],
                    );
                } else {
                    let _ = hub.db().execute("DELETE FROM bitable_writeback_outbox WHERE id=?1", [&oid]);
                }
                let report = json!({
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
            let Some(api) = hub.feishu_api() else {
                continue;
            };
            while drain_writeback_outbox_once(&hub, &api).await > 0 {}
        }
    });
}

fn record_last_writeback(hub: &Hub, capsule_id: &str, report: &Value) {
    let db = hub.db();
    let existing: Option<String> = db
        .query_row("SELECT source_meta_json FROM capsules WHERE id=?1", [capsule_id], |r| r.get(0))
        .optional()
        .ok()
        .flatten();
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
            "claim" => Some("进行中"),
            "release" => Some("待认领"),
            "done" => Some("待验收"),
            "cancel" => Some("已取消"),
            _ => None,
        };
        if let Some(st_label) = synced_status {
            obj.insert("feishu_status".into(), json!(st_label));
        }
    }
    if let Ok(encoded) = serde_json::to_string(&Value::Object(obj)) {
        let _ = db.execute(
            "UPDATE capsules SET source_meta_json=?1 WHERE id=?2",
            params![encoded, capsule_id],
        );
    }
}

// ---------------------------------------------------------------- 非开发提单流（写飞书源头 -> 同步入池/定向）

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedIntake {
    pub project_hint: Option<String>,
    pub kind_hint: &'static str,
    pub text: String,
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
    pub replayed: bool,
    #[serde(default)]
    pub replayed_from_window: bool,
    #[serde(default)]
    pub reporter_unbound: bool,
}

#[derive(Debug)]
pub enum IntakeError {
    MissingDescription,
    ProjectNotFound { hint: Option<String>, available: Vec<String> },
    NoBitableBinding { project_name: String },
    ReadOnlyFallback { project_name: String, form_url: String },
    AssigneeUnauthorized { project_name: String, assignee_name: String },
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
    let clean_description = devpulse_feishu::sanitize_feishu_text(&parsed.text);
    if clean_description.trim().is_empty() {
        return Err(IntakeError::MissingDescription);
    }

    let fail = |e: devpulse_core::StoreError| IntakeError::Failed(e.to_string());
    let (operation, previous) = devpulse_core::store::bitable::Operation::begin(
        &hub.db(),
        &["intake", reporter_open_id],
        Some(message_id),
        &(&parsed.project_hint, parsed.kind_hint, &clean_description, assignee_open_id),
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
    let title = devpulse_feishu::clean_feishu_title(&clean_description, 72);
    let description = clean_description;

    // 短窗口重复提单幂等（60 秒内同项目 + 同提单人 + 同标题 + 同指派人的活跃非终态单据直接复用，防止手抖连发写双表建双卡）
    if !reporter_open_id.is_empty() {
        let cutoff = now_ms().saturating_sub(60_000);
        let dup_hit: Option<(String, i64, String, Option<String>, Option<String>, Option<String>, Option<String>)> = {
            let db = hub.db();
            db.query_row(
                "SELECT c.id, c.no, c.status, c.source_url, u.display_name, c.intended_assignee_open_id, c.source_meta_json
                 FROM capsules c
                 LEFT JOIN users u ON u.id = c.to_user
                 WHERE c.project_id=?1
                   AND c.reporter_open_id=?2
                   AND c.title=?3
                   AND c.status IN ('pool','open','accepted')
                   AND c.created_at >= ?4
                   AND COALESCE(c.intended_assignee_open_id, '') = COALESCE(?5, '')
                 ORDER BY c.created_at DESC
                 LIMIT 1",
                params![project_id, reporter_open_id, title, cutoff, assignee_open_id],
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
                replayed: true,
                replayed_from_window: true,
                reporter_unbound,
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
        reporter_name: (!effective_reporter_name.is_empty()).then(|| effective_reporter_name.clone()),
        priority: None,
        feishu_status: Some("待处理".into()),
        is_closed: false,
    };

    let summary = apply_source_items(
        hub,
        &project_id,
        &binding.id,
        &binding.title,
        &app_token,
        &[source_item],
    )
    .map_err(|e| IntakeError::Failed(e.1))?;

    let capsule_id = summary.last_capsule_id.unwrap_or_default();
    let capsule_no = summary.last_capsule_no.unwrap_or(0);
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
        replayed: false,
        replayed_from_window: false,
        reporter_unbound,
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
            reporter_name: Some("产品小美".into()),
            priority: Some("P1".into()),
            feishu_status: Some(if closed { "已解决" } else { "待修复" }.into()),
            is_closed: closed,
        };

        // 1. 首次同步：无负责人入池、未绑定/非项目成员入池（保留原名+未绑定标记）、已绑定项目成员直发定向胶囊、已关闭历史跳过
        let batch1 = vec![
            mk_item("r_pool", "无负责人 Bug", vec![], None, false),
            mk_item("r_unbound", "未绑定研发 Bug", vec!["ou_stranger"], Some("外包张三"), false),
            mk_item("r_unauth", "非项目成员 Bug", vec!["ou_charlie"], Some("局外人"), false),
            mk_item("r_alice", "指派给爱丽丝", vec!["ou_alice"], Some("爱丽丝"), false),
            mk_item("r_hist_closed", "历史已关闭", vec![], None, true),
        ];
        let s1 = apply_source_items(&hub, &pid, "bind_1", "支付缺陷表", "App1", &batch1).unwrap();
        assert_eq!(s1.created_pool, 3);
        assert_eq!(s1.created_directed, 1);
        assert_eq!(s1.skipped_closed, 1);

        // 校验未绑定与无权成员的 assignee_unbound=true 标记
        {
            let db = hub.db();
            let meta_raw: String = db
                .query_row("SELECT source_meta_json FROM capsules WHERE source_ref='App1:tbl1:r_unbound'", [], |r| r.get(0))
                .unwrap();
            let meta: Value = serde_json::from_str(&meta_raw).unwrap();
            assert_eq!(meta["assignee_unbound"], true);
            assert_eq!(meta["assignee_name"], "外包张三");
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
            reporter_name: Some("测试".into()),
            priority: Some("P0".into()),
            feishu_status: Some("待处理".into()),
            is_closed: false,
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
                put(move |AxumPath((_app, _tbl, rid)): AxumPath<(String, String, String)>, Json(body): Json<Value>| {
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
            reporter_name: None,
            priority: None,
            feishu_status: None,
            is_closed: false,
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
            routing::{get, post, put},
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
                put(move |AxumPath((_a, _t, rid)): AxumPath<(String, String, String)>, Json(body): Json<Value>| {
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
            reporter_name: Some("产品小美".into()),
            priority: None,
            feishu_status: Some("待认领".into()),
            is_closed: false,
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
                 VALUES ('owner','ou_owner','彭彭',1,1)",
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
        let out1 = create_intake_from_feishu(&hub, &api, &parsed_no_ver, "msg_win_1", "ou_owner", "彭彭", None, None)
            .await
            .unwrap();
        assert_eq!(out1.group_field.as_deref(), Some("迭代版本"));
        assert_eq!(out1.group_value.as_deref(), Some("待排期"));
        assert!(out1.group_notice.is_none());
        assert_eq!(created_records.lock().unwrap()[0]["fields"]["迭代版本"], "待排期");

        let parsed_v11 = parse_default_group_intake("#pay v1.1 结算按钮错位");
        let out2 = create_intake_from_feishu(&hub, &api, &parsed_v11, "msg_win_2", "ou_owner", "彭彭", None, None)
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
                json!({"actor_name": "彭彭", "text": "已补充复现步骤"}),
            )
            .unwrap());
            tx.commit().unwrap();
        }
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 1);
        let desc_after_comment = stored_desc.lock().unwrap().clone();
        assert!(desc_after_comment.contains("[补充 · 彭彭] 已补充复现步骤"), "{desc_after_comment}");
        assert!(desc_after_comment.ends_with("[DevPulse:op_keep_win]"), "{desc_after_comment}");

        // 3. 取消回写：即使多维表状态列无「已取消」选项且无备注列，仍降级把终态取消留痕写入描述列并记录 last_writeback
        {
            let mut conn = hub.db();
            let tx = conn.transaction().unwrap();
            assert!(enqueue_writeback_in_tx(
                &tx,
                &out1.capsule_id,
                "cancel",
                json!({"actor_name": "彭彭"}),
            )
            .unwrap());
            tx.commit().unwrap();
        }
        assert_eq!(drain_writeback_outbox_once(&hub, &api).await, 1);
        let desc_after_cancel = stored_desc.lock().unwrap().clone();
        assert!(desc_after_cancel.contains("[已取消 · 彭彭]"), "{desc_after_cancel}");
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
                json!({"actor_name": "彭彭", "text": "已在桌面端修复并提交"}),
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
            .contains("[DevPulse · 彭彭] 已在桌面端修复并提交"));
        assert!(replies[1].2["content"]["elements"][0]["text_run"]["text"]
            .as_str()
            .unwrap()
            .contains("[DevPulse] 已完成（待验收）：请验收"));

        srv.abort();
        let _ = srv.await;
    }

    #[test]
    fn parses_outbox_backoff_override_with_safe_fallback() {
        assert_eq!(parse_outbox_backoff_ms(None), vec![5_000, 20_000, 60_000]);
        assert_eq!(parse_outbox_backoff_ms(Some("")), vec![5_000, 20_000, 60_000]);
        assert_eq!(parse_outbox_backoff_ms(Some("5,abc")), vec![5_000, 20_000, 60_000]);
        assert_eq!(parse_outbox_backoff_ms(Some("100, 250, 500")), vec![100, 250, 500]);
    }
}
