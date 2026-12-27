//! 需求流程① Hub 侧确认落库、写飞书多维表、定向胶囊/待认领池映射与状态回写。
//!
//! 红线：
//! - 需求拆解全部在执行机本机完成，本模块只接收「人工确认闸」通过后的标准结构化条目，绝不接收或存储需求原文全文与本地代码；
//! - `POST /api/projects/{id}/feishu-doc-preview` 仅为团队免个人飞书凭证时的瞬时只读代读通道，绝不在 Hub 落盘原文。

use std::collections::{HashMap, HashSet};

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use devpulse_core::feishu::{FeishuBinding, FeishuDocKind, FeishuDocType, FeishuItemSource, build_item_source_url, parse_feishu_url};
use devpulse_core::store::bitable::Operation;
use devpulse_core::ids::{new_id, now_ms};
use devpulse_core::requirements::{
    RequirementDispatchMode, RequirementDraftItem, RequirementSourceKind, format_requirement_body, normalize_priority,
};
use devpulse_feishu::api::{FeishuApiError, FeishuBotApi};
use devpulse_feishu::parser::{
    BitableSchemaHint, build_requirement_bitable_fields, collect_docx_open_ids, harvest_bitable_users,
    parse_docx_blocks, parse_hub_bitable_records,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{ApiError, ApiResult, Hub, bad, feishu_sync, projects, push_event};

const MAX_ITEMS_PER_BATCH: usize = 100;
const MAX_PREVIEW_CHARS: usize = 120_000;

pub const HUB_REQUIREMENTS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS hub_requirement_batches (
  id                TEXT PRIMARY KEY,
  project_id        TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  title             TEXT NOT NULL,
  source_kind       TEXT NOT NULL CHECK (source_kind IN ('local_file','feishu_doc')),
  source_title      TEXT NOT NULL,
  source_url        TEXT,
  binding_id        TEXT,
  created_by        TEXT NOT NULL,
  confirmed_at      INTEGER NOT NULL,
  created_at        INTEGER NOT NULL,
  updated_at        INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_hub_req_batches_project ON hub_requirement_batches(project_id, confirmed_at DESC);

CREATE TABLE IF NOT EXISTS hub_requirement_items (
  id                       TEXT PRIMARY KEY,
  batch_id                 TEXT NOT NULL REFERENCES hub_requirement_batches(id) ON DELETE CASCADE,
  project_id               TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  code                     TEXT NOT NULL,
  title                    TEXT NOT NULL,
  description              TEXT NOT NULL DEFAULT '',
  acceptance_criteria_json TEXT NOT NULL DEFAULT '[]',
  source_quote             TEXT NOT NULL DEFAULT '',
  source_anchor            TEXT,
  suggested_end            TEXT NOT NULL DEFAULT '',
  suggested_module         TEXT NOT NULL DEFAULT '',
  priority                 TEXT NOT NULL DEFAULT 'P1',
  dispatch_mode            TEXT NOT NULL CHECK (dispatch_mode IN ('pool','directed')),
  assignee_user_id         TEXT,
  bitable_record_id        TEXT,
  bitable_url              TEXT,
  bitable_status           TEXT NOT NULL DEFAULT 'skipped',
  bitable_error            TEXT,
  capsule_id               TEXT REFERENCES capsules(id) ON DELETE SET NULL,
  capsule_no               INTEGER,
  created_at               INTEGER NOT NULL,
  updated_at               INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_hub_req_items_batch ON hub_requirement_items(batch_id, code ASC);
CREATE INDEX IF NOT EXISTS idx_hub_req_items_project ON hub_requirement_items(project_id, created_at DESC);
"#;

pub fn ensure_requirement_migrations(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(devpulse_core::store::bitable::SCHEMA)?;
    conn.execute_batch(HUB_REQUIREMENTS_SCHEMA)
}

#[derive(Clone, serde::Serialize, Deserialize)]
pub struct DispatchRequirementsReq {
    #[serde(default)]
    pub idempotency_key: Option<String>,
    pub batch_title: String,
    pub source_kind: RequirementSourceKind,
    pub source_title: String,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub binding_id: Option<String>,
    #[serde(default = "default_true")]
    pub write_bitable: bool,
    #[serde(default = "default_true")]
    pub writeback_enabled: bool,
    pub items: Vec<RequirementDraftItem>,
}

fn default_true() -> bool {
    true
}

struct PreparedItem {
    item: RequirementDraftItem,
    code: String,
    title: String,
    priority: String,
    dispatch_mode: RequirementDispatchMode,
    assignee_user_id: Option<String>,
    assignee_name: Option<String>,
    assignee_open_id: Option<String>,
    bitable_record_id: Option<String>,
    bitable_url: Option<String>,
    bitable_status: String,
    bitable_error: Option<String>,
}

struct BitableTarget {
    binding: feishu_sync::BindingRecord,
    app_token: String,
    table_id: String,
    table_name: String,
    hint: BitableSchemaHint,
}

/// 确认后分发需求条目：可选写飞书多维表 → 原子映射为定向胶囊或待认领池 → 返回完整追踪明细。
pub async fn dispatch_requirements(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(req): Json<DispatchRequirementsReq>,
) -> ApiResult {
    let api = hub.feishu_api();
    dispatch_requirements_with_api(&hub, &headers, &project_id, req, api.as_ref()).await
}

pub(crate) async fn dispatch_requirements_with_api(
    hub: &Hub,
    headers: &HeaderMap,
    project_id: &str,
    req: DispatchRequirementsReq,
    api: Option<&FeishuBotApi>,
) -> ApiResult {
    let batch_title = req.batch_title.trim().to_string();
    if batch_title.is_empty() || batch_title.chars().count() > 160 {
        return Err(bad("批次标题不能为空且不超过 160 字"));
    }
    let source_title = req.source_title.trim().to_string();
    if source_title.is_empty() || source_title.chars().count() > 200 {
        return Err(bad("来源文档标题不能为空且不超过 200 字"));
    }
    if req.items.is_empty() {
        return Err(bad("请至少确认 1 条需求后再分发"));
    }
    if req.items.len() > MAX_ITEMS_PER_BATCH {
        return Err(bad(&format!("单次最多分发 {MAX_ITEMS_PER_BATCH} 条需求")));
    }

    let source_url = req
        .source_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(ref u) = source_url
        && (!(u.starts_with("https://") || u.starts_with("http://")) || u.len() > 1024)
    {
        return Err(bad("来源链接格式非法"));
    }

    // 阶段 1：鉴权、校验项目权限、定向接收人资格与可选飞书多维表绑定（不持锁跑网络 IO）
    let payload = serde_json::to_value(&req).map_err(|_| bad("需求内容无法编码"))?;
    let (user, reporter_open_id, target_binding, mut prepared, operation) = {
        let db = hub.db();
        let u = hub.auth_db(&db, headers)?;
        if !projects::can_access_project(&db, &u.id, project_id)? {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权在该项目执行需求拆解分发".into()));
        }
        let reporter_oid: Option<String> = db
            .query_row(
                "SELECT open_id FROM feishu_member_bindings WHERE user_id=?1",
                [&u.id],
                |r| r.get(0),
            )
            .optional()?;

        let mut prepared = Vec::with_capacity(req.items.len());
        for (idx, item) in req.items.into_iter().enumerate() {
            let title = item.title.trim().to_string();
            if title.is_empty() || title.chars().count() > 200 {
                return Err(bad(&format!("第 {} 条需求标题不能为空且不超过 200 字", idx + 1)));
            }
            let code = {
                let c = item.code.trim();
                if c.is_empty() {
                    format!("REQ-{:02}", idx + 1)
                } else {
                    c.chars().take(40).collect()
                }
            };
            let priority = normalize_priority(&item.priority);
            let mut dispatch_mode = item.dispatch_mode;
            let mut assignee_uid = item
                .assignee_user_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let mut assignee_name = None;
            let mut assignee_oid = None;

            if dispatch_mode == RequirementDispatchMode::Directed {
                let Some(ref target_uid) = assignee_uid else {
                    dispatch_mode = RequirementDispatchMode::Pool;
                    assignee_uid = None;
                    prepared.push(PreparedItem {
                        item,
                        code,
                        title,
                        priority,
                        dispatch_mode,
                        assignee_user_id: None,
                        assignee_name: None,
                        assignee_open_id: None,
                        bitable_record_id: None,
                        bitable_url: None,
                        bitable_status: "skipped".into(),
                        bitable_error: None,
                    });
                    continue;
                };
                let found: Option<(String, Option<String>)> = db
                    .query_row(
                        "SELECT u.display_name, b.open_id
                         FROM users u
                         LEFT JOIN feishu_member_bindings b ON b.user_id = u.id
                         WHERE u.id=?1 AND u.id NOT IN (SELECT user_id FROM disabled_users)",
                        [target_uid],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                let Some((dname, oid)) = found else {
                    return Err(bad(&format!("需求 {code} 的定向接收人不存在或已停用")));
                };
                if !projects::can_access_project(&db, target_uid, project_id)? {
                    return Err(ApiError(
                        StatusCode::FORBIDDEN,
                        format!("需求 {code} 的接收人「{dname}」不在该项目成员中，无法定向分发"),
                    ));
                }
                assignee_name = Some(dname);
                assignee_oid = oid;
            } else {
                assignee_uid = None;
            }

            prepared.push(PreparedItem {
                item,
                code,
                title,
                priority,
                dispatch_mode,
                assignee_user_id: assignee_uid,
                assignee_name,
                assignee_open_id: assignee_oid,
                bitable_record_id: None,
                bitable_url: None,
                bitable_status: "skipped".into(),
                bitable_error: None,
            });
        }

        let binding = if req.write_bitable {
            feishu_sync::resolve_bitable_binding_for_project(
                &db,
                project_id,
                req.binding_id.as_deref(),
            )?
        } else {
            None
        };

        let (op, reply) = Operation::begin(
            &db,
            &["dispatch", project_id, &u.id],
            req.idempotency_key.as_deref(),
            &payload,
        )
        .map_err(operation_error)?;
        if let Some(raw) = reply {
            return Ok(Json(serde_json::from_str(&raw).map_err(|_| bad("无法读取已提交批次"))?));
        }
        (u, reporter_oid, binding, prepared, op)
    };

    // 阶段 2：按需写入飞书多维表（每条记录独立容错，权限不足降级为 readonly_fallback，不阻塞胶囊创建）
    let mut bitable_notice: Option<String> = None;
    let mut bitable_target: Option<BitableTarget> = None;
    if req.write_bitable {
        match (api, target_binding) {
            (Some(api), Some(binding)) => {
                match resolve_bitable_target(api, binding).await {
                    Ok(t) => bitable_target = Some(t),
                    Err((status, msg)) => {
                        bitable_notice = Some(msg.clone());
                        for p in &mut prepared {
                            p.bitable_status = status.clone();
                            p.bitable_error = Some(msg.clone());
                        }
                    }
                }
            }
            (None, Some(_)) => {
                let msg = "团队中心尚未配置飞书应用凭证，已跳过多维表写入并仅分发胶囊".to_string();
                bitable_notice = Some(msg.clone());
                for p in &mut prepared {
                    p.bitable_status = "skipped".into();
                    p.bitable_error = Some(msg.clone());
                }
            }
            (_, None) => {
                let msg = "该项目尚未绑定飞书多维表源，已仅分发协作胶囊 / 待认领池".to_string();
                bitable_notice = Some(msg);
            }
        }
    }

    if bitable_target.is_none() && operation.started(&hub.db())? {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "原多维表暂不可用，请恢复绑定后重试，已保留写入进度".into(),
        ));
    }
    if let (Some(api), Some(target)) = (api, bitable_target.as_ref()) {
        for (ordinal, p) in prepared.iter_mut().enumerate() {
            let status_label = match p.dispatch_mode {
                RequirementDispatchMode::Directed => "待处理",
                RequirementDispatchMode::Pool => "待认领",
            };
            let fields = build_requirement_bitable_fields(
                &target.hint,
                &p.item,
                &batch_title,
                &source_title,
                source_url.as_deref(),
                status_label,
                reporter_open_id.as_deref(),
                Some(&user.display_name),
                p.assignee_open_id.as_deref(),
                p.assignee_name.as_deref(),
            );
            let write = operation
                .prepare(
                    &hub.db(),
                    ordinal,
                    &[api.app_id(), &target.binding.id, &target.app_token, &target.table_id],
                )
                .map_err(operation_error)?;
            let column = target
                .hint
                .desc_field
                .as_deref()
                .or(target.hint.title_field.as_deref())
                .unwrap_or("标题");
            match api
                .create_bitable_record(&target.app_token, &target.table_id, fields, column, &write)
                .await
            {
                Ok(rid) => {
                    write.save(&hub.db(), &rid).map_err(operation_error)?;
                    let ext_id = format!("{}:{rid}", target.table_id);
                    let url = build_item_source_url(
                        &target.binding.doc_url,
                        FeishuDocType::Bitable,
                        Some(&target.table_id),
                        FeishuItemSource::Record,
                        &ext_id,
                    );
                    p.bitable_record_id = Some(rid);
                    p.bitable_url = Some(url);
                    p.bitable_status = "written".into();
                    p.bitable_error = None;
                }
                Err(FeishuApiError::NotAllowed(e)) => {
                    p.bitable_status = "readonly_fallback".into();
                    p.bitable_error = Some(format!("飞书应用缺少多维表写权限（已降级仅发胶囊）：{e}"));
                }
                Err(e) => {
                    return Err(ApiError(
                        StatusCode::BAD_GATEWAY,
                        format!("多维表写入未确认，请保持内容不变重试，已保留进度：{e}"),
                    ));
                }
            }
        }
    }

    // 阶段 3：SQLite IMMEDIATE 事务原子写入批次、条目与对应定向胶囊/待认领池
    let batch_id = new_id();
    let now = now_ms();
    let mut user_notifications: Vec<(String, i64)> = Vec::new();
    let target_binding_id = bitable_target.as_ref().map(|t| t.binding.id.clone());

    let response = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO hub_requirement_batches
             (id, project_id, title, source_kind, source_title, source_url, binding_id, created_by, confirmed_at, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?9,?9)",
            params![
                batch_id,
                project_id,
                batch_title,
                req.source_kind.as_str(),
                source_title,
                source_url,
                target_binding_id,
                user.id,
                now,
            ],
        )?;

        let mut out_items = Vec::with_capacity(prepared.len());
        for p in &prepared {
            let cap_id = new_id();
            let cap_no: i64 = tx.query_row("SELECT COALESCE(MAX(no),0)+1 FROM capsules", [], |r| r.get(0))?;
            let cap_title = if p.title.starts_with(&p.code) || p.title.starts_with(&format!("[{}]", p.code)) {
                p.title.clone()
            } else {
                format!("[{}] {}", p.code, p.title)
            };
            let cap_body = format_requirement_body(
                &p.item,
                &batch_title,
                &source_title,
                p.bitable_url.as_deref().or(source_url.as_deref()),
            );

            let (cap_status, cap_to_user) = match (&p.dispatch_mode, &p.assignee_user_id) {
                (RequirementDispatchMode::Directed, Some(uid)) => ("open", Some(uid.as_str())),
                _ => ("pool", None),
            };

            let (src_kind, src_ref, src_url) = match (bitable_target.as_ref(), p.bitable_record_id.as_deref()) {
                (Some(t), Some(rid)) => (
                    "feishu_record",
                    Some(format!("{}:{}:{rid}", t.app_token, t.table_id)),
                    p.bitable_url.clone(),
                ),
                _ => ("requirement_split", None, source_url.clone()),
            };

            let mut meta = Map::new();
            meta.insert("req_batch_id".into(), json!(batch_id));
            meta.insert("req_code".into(), json!(p.code));
            meta.insert("source_title".into(), json!(source_title));
            meta.insert("suggested_end".into(), json!(p.item.suggested_end.trim()));
            meta.insert("suggested_module".into(), json!(p.item.suggested_module.trim()));
            meta.insert("priority".into(), json!(p.priority));
            meta.insert("acceptance_criteria".into(), json!(p.item.acceptance_criteria));
            meta.insert("source_quote".into(), json!(p.item.source_quote.trim()));
            if let Some(ref anchor) = p.item.source_anchor {
                meta.insert("source_anchor".into(), json!(anchor));
            }
            if let Some(ref roid) = reporter_open_id {
                meta.insert("reporter_open_id".into(), json!(roid));
            }
            if let Some(ref aname) = p.assignee_name {
                meta.insert("assignee_name".into(), json!(aname));
            }
            if let Some(ref aoid) = p.assignee_open_id {
                meta.insert("assignee_open_ids".into(), json!([aoid]));
            }
            if let Some(t) = bitable_target.as_ref()
                && let Some(ref rid) = p.bitable_record_id
            {
                meta.insert("binding_id".into(), json!(t.binding.id));
                meta.insert("binding_title".into(), json!(t.binding.title));
                meta.insert("app_token".into(), json!(t.app_token));
                meta.insert("table_id".into(), json!(t.table_id));
                meta.insert("table_name".into(), json!(t.table_name));
                meta.insert("record_id".into(), json!(rid));
                meta.insert(
                    "writeback_enabled".into(),
                    json!(req.writeback_enabled || t.binding.writeback_enabled),
                );
            }
            let meta_json = serde_json::to_string(&Value::Object(meta)).unwrap_or_default();

            tx.execute(
                "INSERT INTO capsules
                 (id, no, from_user, to_user, title, body, project_id, status,
                  source_kind, source_ref, source_url, source_meta_json, created_at, updated_at, category)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?13,'requirement')",
                params![
                    cap_id,
                    cap_no,
                    user.id,
                    cap_to_user,
                    cap_title,
                    cap_body,
                    project_id,
                    cap_status,
                    src_kind,
                    src_ref,
                    src_url,
                    meta_json,
                    now,
                ],
            )?;

            if let Some(target_uid) = cap_to_user
                && let Some(seq) = push_event(
                    &tx,
                    target_uid,
                    &user.id,
                    "capsule",
                    &cap_id,
                    &format!("#H-{cap_no} 需求拆解指派给你"),
                    &cap_title,
                )?
            {
                user_notifications.push((target_uid.to_string(), seq));
            }

            let req_item_id = new_id();
            let ac_json = serde_json::to_string(&p.item.acceptance_criteria).unwrap_or_else(|_| "[]".into());
            tx.execute(
                "INSERT INTO hub_requirement_items
                 (id, batch_id, project_id, code, title, description, acceptance_criteria_json,
                  source_quote, source_anchor, suggested_end, suggested_module, priority,
                  dispatch_mode, assignee_user_id, bitable_record_id, bitable_url, bitable_status,
                  bitable_error, capsule_id, capsule_no, created_at, updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?21)",
                params![
                    req_item_id,
                    batch_id,
                    project_id,
                    p.code,
                    p.title,
                    p.item.description.trim(),
                    ac_json,
                    p.item.source_quote.trim(),
                    p.item.source_anchor,
                    p.item.suggested_end.trim(),
                    p.item.suggested_module.trim(),
                    p.priority,
                    p.dispatch_mode.as_str(),
                    p.assignee_user_id,
                    p.bitable_record_id,
                    p.bitable_url,
                    p.bitable_status,
                    p.bitable_error,
                    cap_id,
                    cap_no,
                    now,
                ],
            )?;

            out_items.push(json!({
                "id": req_item_id,
                "batch_id": batch_id,
                "code": p.code,
                "title": p.title,
                "description": p.item.description.trim(),
                "acceptance_criteria": p.item.acceptance_criteria,
                "source_quote": p.item.source_quote.trim(),
                "source_anchor": p.item.source_anchor,
                "suggested_end": p.item.suggested_end.trim(),
                "suggested_module": p.item.suggested_module.trim(),
                "priority": p.priority,
                "dispatch_mode": p.dispatch_mode.as_str(),
                "assignee_user_id": p.assignee_user_id,
                "assignee_name": p.assignee_name,
                "bitable_record_id": p.bitable_record_id,
                "bitable_url": p.bitable_url,
                "bitable_status": p.bitable_status,
                "bitable_error": p.bitable_error,
                "capsule_id": cap_id,
                "capsule_no": cap_no,
                "capsule_status": cap_status,
                "current_assignee_id": p.assignee_user_id,
                "current_assignee_name": p.assignee_name,
                "last_writeback": Value::Null,
                "created_at": now,
                "updated_at": now,
            }));
        }

        let written_bitable = prepared.iter().filter(|p| p.bitable_status == "written").count();
        let directed_count = prepared
            .iter()
            .filter(|p| p.dispatch_mode == RequirementDispatchMode::Directed && p.assignee_user_id.is_some())
            .count();
        let pool_count = prepared.len().saturating_sub(directed_count);

        let response = json!({
            "batch": {
                "id": batch_id,
                "project_id": project_id,
                "title": batch_title,
                "source_kind": req.source_kind.as_str(),
                "source_title": source_title,
                "source_url": source_url,
                "binding_id": target_binding_id,
                "created_by": user.id,
                "created_by_name": user.display_name,
                "confirmed_at": now,
                "created_at": now,
                "updated_at": now,
                "items": out_items,
            },
            "summary": {
                "total": prepared.len(),
                "directed": directed_count,
                "pool": pool_count,
                "bitable_written": written_bitable,
                "bitable_notice": bitable_notice,
            }
        });
        operation.finish(&tx, &response).map_err(operation_error)?;
        tx.commit()?;
        response
    };

    for (uid, seq) in user_notifications {
        hub.stream.notify_user_event(&uid, seq);
    }
    hub.stream
        .notify_projects(vec![project_id.to_string()], "capsules.updated", &user.id);

    Ok(Json(response))
}

fn operation_error(e: devpulse_core::StoreError) -> ApiError {
    match e {
        devpulse_core::StoreError::Invalid(msg) => ApiError(StatusCode::CONFLICT, msg),
        _ => ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("无法保存分发进度：{e}")),
    }
}

async fn resolve_bitable_target(
    api: &FeishuBotApi,
    binding: feishu_sync::BindingRecord,
) -> Result<BitableTarget, (String, String)> {
    let app_token = if binding.doc_type == "wiki" {
        match api.resolve_wiki_node(&binding.doc_token).await {
            Ok((obj_type, obj_token)) if obj_type == "bitable" => obj_token,
            Ok(_) => {
                return Err(("skipped".into(), "所选知识库节点底层不是多维表，已跳过多维表写入".into()));
            }
            Err(FeishuApiError::NotAllowed(e)) => {
                return Err(("readonly_fallback".into(), format!("知识库节点权限不足（已降级仅发胶囊）：{e}")));
            }
            Err(e) => {
                return Err(("failed".into(), format!("解析知识库多维表失败：{e}")));
            }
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
                None => return Err(("failed".into(), "多维表下没有子表".into())),
            },
            Err(FeishuApiError::NotAllowed(e)) => {
                return Err(("readonly_fallback".into(), format!("多维表权限不足（已降级仅发胶囊）：{e}")));
            }
            Err(e) => return Err(("failed".into(), format!("读取多维表子表失败：{e}"))),
        }
    };

    let fields_def = match api.list_bitable_fields(&app_token, &table_id).await {
        Ok(f) => f,
        Err(FeishuApiError::NotAllowed(e)) => {
            return Err(("readonly_fallback".into(), format!("多维表字段权限不足（已降级仅发胶囊）：{e}")));
        }
        Err(e) => return Err(("failed".into(), format!("读取多维表字段失败：{e}"))),
    };
    let hint = BitableSchemaHint::from_fields(&fields_def);

    Ok(BitableTarget {
        binding,
        app_token,
        table_id,
        table_name,
        hint,
    })
}

/// 查询项目已确认的需求拆解批次，并实时联查关联 `#H-xx` 胶囊当前状态、认领人与飞书状态回写状态。
pub async fn list_batches(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    if user.role != "admin" && !projects::can_access_project(&db, &user.id, &project_id)? {
        return Err(ApiError(StatusCode::FORBIDDEN, "无权查看该项目的需求拆解记录".into()));
    }

    let mut bst = db.prepare(
        "SELECT b.id, b.project_id, b.title, b.source_kind, b.source_title, b.source_url,
                b.binding_id, b.created_by, COALESCE(u.display_name, '已注销成员'),
                b.confirmed_at, b.created_at, b.updated_at
         FROM hub_requirement_batches b
         LEFT JOIN users u ON u.id = b.created_by
         WHERE b.project_id=?1
         ORDER BY b.confirmed_at DESC, b.id DESC
         LIMIT 50",
    )?;

    let raw_batches: Vec<(String, Map<String, Value>)> = bst
        .query_map([&project_id], |r| {
            let id: String = r.get(0)?;
            let mut obj = Map::new();
            obj.insert("id".into(), json!(id));
            obj.insert("project_id".into(), json!(r.get::<_, String>(1)?));
            obj.insert("title".into(), json!(r.get::<_, String>(2)?));
            obj.insert("source_kind".into(), json!(r.get::<_, String>(3)?));
            obj.insert("source_title".into(), json!(r.get::<_, String>(4)?));
            obj.insert("source_url".into(), json!(r.get::<_, Option<String>>(5)?));
            obj.insert("binding_id".into(), json!(r.get::<_, Option<String>>(6)?));
            obj.insert("created_by".into(), json!(r.get::<_, String>(7)?));
            obj.insert("created_by_name".into(), json!(r.get::<_, String>(8)?));
            obj.insert("confirmed_at".into(), json!(r.get::<_, i64>(9)?));
            obj.insert("created_at".into(), json!(r.get::<_, i64>(10)?));
            obj.insert("updated_at".into(), json!(r.get::<_, i64>(11)?));
            Ok((id, obj))
        })?
        .collect::<Result<_, _>>()?;

    let mut ist = db.prepare(
        "SELECT i.id, i.batch_id, i.code, i.title, i.description, i.acceptance_criteria_json,
                i.source_quote, i.source_anchor, i.suggested_end, i.suggested_module, i.priority,
                i.dispatch_mode, i.assignee_user_id, i.bitable_record_id, i.bitable_url,
                i.bitable_status, i.bitable_error, i.capsule_id, i.capsule_no,
                c.status, c.to_user,
                CASE WHEN c.to_user IS NULL THEN NULL ELSE COALESCE(tu.display_name, '已注销成员') END,
                c.claimed_at, c.updated_at, c.source_meta_json, i.created_at, i.updated_at
         FROM hub_requirement_items i
         LEFT JOIN capsules c ON c.id = i.capsule_id
         LEFT JOIN users tu ON tu.id = c.to_user
         WHERE i.batch_id=?1
         ORDER BY i.code ASC, i.created_at ASC",
    )?;

    let mut batches = Vec::with_capacity(raw_batches.len());
    for (bid, mut obj) in raw_batches {
        let items: Vec<Value> = ist
            .query_map([&bid], |r| {
                let ac_raw: String = r.get(5)?;
                let ac: Value = serde_json::from_str(&ac_raw).unwrap_or_else(|_| json!([]));
                let meta_raw: Option<String> = r.get(24)?;
                let last_writeback = meta_raw
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .and_then(|v| v.get("last_writeback").cloned())
                    .unwrap_or(Value::Null);
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "batch_id": r.get::<_, String>(1)?,
                    "code": r.get::<_, String>(2)?,
                    "title": r.get::<_, String>(3)?,
                    "description": r.get::<_, String>(4)?,
                    "acceptance_criteria": ac,
                    "source_quote": r.get::<_, String>(6)?,
                    "source_anchor": r.get::<_, Option<String>>(7)?,
                    "suggested_end": r.get::<_, String>(8)?,
                    "suggested_module": r.get::<_, String>(9)?,
                    "priority": r.get::<_, String>(10)?,
                    "dispatch_mode": r.get::<_, String>(11)?,
                    "assignee_user_id": r.get::<_, Option<String>>(12)?,
                    "bitable_record_id": r.get::<_, Option<String>>(13)?,
                    "bitable_url": r.get::<_, Option<String>>(14)?,
                    "bitable_status": r.get::<_, String>(15)?,
                    "bitable_error": r.get::<_, Option<String>>(16)?,
                    "capsule_id": r.get::<_, Option<String>>(17)?,
                    "capsule_no": r.get::<_, Option<i64>>(18)?,
                    "capsule_status": r.get::<_, Option<String>>(19)?.unwrap_or_else(|| "deleted".into()),
                    "current_assignee_id": r.get::<_, Option<String>>(20)?,
                    "current_assignee_name": r.get::<_, Option<String>>(21)?,
                    "claimed_at": r.get::<_, Option<i64>>(22)?,
                    "capsule_updated_at": r.get::<_, Option<i64>>(23)?,
                    "last_writeback": last_writeback,
                    "created_at": r.get::<_, i64>(25)?,
                    "updated_at": r.get::<_, i64>(26)?,
                }))
            })?
            .collect::<Result<_, _>>()?;
        obj.insert("items".into(), Value::Array(items));
        batches.push(Value::Object(obj));
    }

    Ok(Json(json!({ "batches": batches })))
}

/// 手动重试单条已分发需求条目的飞书多维表状态回写（按关联胶囊当前实时状态回写）。
pub async fn retry_item_writeback(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path((project_id, item_id)): Path<(String, String)>,
) -> ApiResult {
    let (capsule_id, cap_status, assignee_uid, assignee_name, source_meta) = {
        let db = hub.db();
        let u = hub.auth_db(&db, &headers)?;
        if u.role != "admin" && !projects::can_access_project(&db, &u.id, &project_id)? {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权触发该项目状态回写".into()));
        }
        let row: Option<(String, String, Option<String>, Option<String>, Option<String>)> = db
            .query_row(
                "SELECT c.id, c.status, c.to_user, u.display_name, c.source_meta_json
                 FROM hub_requirement_items i
                 JOIN capsules c ON c.id = i.capsule_id
                 LEFT JOIN users u ON u.id = c.to_user
                 WHERE i.id=?1 AND i.project_id=?2",
                params![item_id, project_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((cid, st, to_uid, to_name, meta_raw)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "未找到关联的需求条目或胶囊".into()));
        };
        let meta = meta_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or(Value::Null);
        (cid, st, to_uid, to_name, meta)
    };

    let writeback = match cap_status.as_str() {
        "done" => feishu_sync::maybe_writeback_done(&hub, &capsule_id, &source_meta, None).await,
        "accepted" => {
            feishu_sync::maybe_writeback_claim(
                &hub,
                &capsule_id,
                &source_meta,
                assignee_uid.as_deref().unwrap_or(""),
                assignee_name.as_deref().unwrap_or(""),
            )
            .await
        }
        _ => json!({ "attempted": false, "reason": "当前胶囊尚未被认领/接手或完成，无需回写" }),
    };

    Ok(Json(json!({ "ok": true, "capsule_status": cap_status, "writeback": writeback })))
}

#[derive(Deserialize)]
pub struct PreviewFeishuDocReq {
    pub doc_url: String,
}

/// 瞬时只读代读飞书文档（仅用于团队空间下未配个人飞书凭证的成员拉取飞书文档回本机拆解，绝不落盘 Hub）。
pub async fn preview_feishu_doc(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(req): Json<PreviewFeishuDocReq>,
) -> ApiResult {
    let parsed = parse_feishu_url(&req.doc_url).map_err(|e| bad(&e))?;
    {
        let db = hub.db();
        let u = hub.auth_db(&db, &headers)?;
        if u.role != "admin" && !projects::can_access_project(&db, &u.id, &project_id)? {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权读取该项目关联飞书文档".into()));
        }
    }
    let Some(api) = hub.feishu_api() else {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "团队中心尚未配置飞书应用凭证，无法代读飞书文档".into(),
        ));
    };

    let (effective_type, token) = if parsed.doc_type == FeishuDocType::Wiki {
        let (obj_type, obj_token) = api
            .resolve_wiki_node(&parsed.doc_token)
            .await
            .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("解析飞书知识库节点失败：{e}")))?;
        let dt = match obj_type.as_str() {
            "bitable" => FeishuDocType::Bitable,
            "sheet" => FeishuDocType::Sheet,
            _ => FeishuDocType::Docx,
        };
        (dt, obj_token)
    } else {
        (parsed.doc_type, parsed.doc_token.clone())
    };

    let mut user_names: HashMap<String, String> = {
        let db = hub.db();
        crate::feishu_sync::load_bound_member_display_names(&db)
    };
    let doc_title = format!("飞书文档 ({})", &token[..token.len().min(8)]);
    let markdown = match effective_type {
        FeishuDocType::Docx => {
            let blocks = api
                .list_docx_blocks(&token)
                .await
                .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("读取飞书云文档失败：{e}")))?;
            let mut oids = HashSet::new();
            collect_docx_open_ids(&blocks, &mut oids);
            for oid in oids {
                if let Some(n) = api.resolve_member_name(None, &oid).await {
                    user_names.insert(oid, n);
                }
            }
            let syn = FeishuBinding {
                id: "preview".into(),
                project_id: project_id.clone(),
                doc_url: parsed.normalized_url.clone(),
                doc_type: FeishuDocType::Docx,
                doc_token: token.clone(),
                table_id: None,
                view_id: None,
                kind: FeishuDocKind::Requirement,
                title: doc_title.clone(),
                tables: Vec::new(),
                sync_to_kb: false,
                kb_path: None,
                poll_enabled: false,
                last_polled_at: None,
                last_synced_at: None,
                last_revision: None,
                last_error: None,
                created_at: now_ms(),
                updated_at: now_ms(),
            };
            let (_items, md) = parse_docx_blocks(&syn, None, None, &user_names, &blocks);
            md
        }
        FeishuDocType::Bitable => {
            let tables = if let Some(ref tid) = parsed.table_id {
                vec![(tid.clone(), "默认子表".into())]
            } else {
                api.list_bitable_tables(&token)
                    .await
                    .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("读取多维表子表失败：{e}")))?
            };
            let mut sections = Vec::new();
            for (tid, tname) in tables.into_iter().take(6) {
                let fields = api.list_bitable_fields(&token, &tid).await.unwrap_or_default();
                let field_names: Vec<String> = fields
                    .iter()
                    .filter_map(|f| f.get("field_name").and_then(Value::as_str).map(str::to_string))
                    .collect();
                let records = api
                    .list_bitable_records(&token, &tid)
                    .await
                    .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("读取多维表记录失败：{e}")))?;
                let mut unresolved = HashSet::new();
                harvest_bitable_users(&records, &mut user_names, &mut unresolved);
                let items = parse_hub_bitable_records(
                    &parsed.normalized_url,
                    &token,
                    &tid,
                    Some(&tname),
                    &field_names,
                    &records,
                    &user_names,
                );
                if !items.is_empty() {
                    let mut md = format!("## {tname}\n\n");
                    for it in items.iter().take(120) {
                        md.push_str(&format!("### {}\n{}\n\n", it.title, it.body));
                    }
                    sections.push(md);
                }
            }
            sections.join("\n\n")
        }
        _ => {
            return Err(bad("团队代读当前支持飞书云文档（/docx/）、知识库（/wiki/）与多维表（/base/）"));
        }
    };

    if markdown.trim().is_empty() {
        return Err(bad("飞书文档正文为空或应用暂无阅读权限"));
    }

    let inferred_title = markdown
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .and_then(|l| l.strip_prefix("# "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(doc_title);

    let total_chars = markdown.chars().count();
    let truncated = total_chars > MAX_PREVIEW_CHARS;
    let content: String = if truncated {
        markdown.chars().take(MAX_PREVIEW_CHARS).collect()
    } else {
        markdown
    };

    Ok(Json(json!({
        "source_kind": "feishu_doc",
        "source_title": inferred_title,
        "source_ref": token,
        "source_url": parsed.normalized_url,
        "content": content,
        "char_count": total_chars,
        "truncated": truncated,
        "warnings": if truncated { vec![format!("文档较长，已截断前 {MAX_PREVIEW_CHARS} 字用于本机拆解")] } else { Vec::<String>::new() },
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        extract::Path as AxumPath,
        http::HeaderMap,
        routing::{get, post},
    };
    use devpulse_feishu::Brand;
    use std::sync::{Arc, Mutex};

    fn auth_header(tok: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("authorization", format!("Bearer {tok}").parse().unwrap());
        h
    }

    fn setup_hub() -> (Hub, String, HeaderMap, HeaderMap, HeaderMap) {
        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let db = hub.db();
        db.execute("INSERT INTO users VALUES ('pm','pm','产品经理','h','admin',1,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('alice','alice','爱丽丝','h','member',2,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('bob','bob','小博','h','member',3,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('outsider','outsider','局外人','h','member',4,NULL)", []).unwrap();
        db.execute(
            "INSERT INTO feishu_member_bindings(user_id,open_id,feishu_name,bound_at,updated_at) VALUES ('pm','ou_pm','产品经理',1,1)",
            [],
        )
        .unwrap();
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
            "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('proj_1','core','核心服务','private','pm',1,1)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO hub_project_members VALUES ('proj_1','pm','maintainer',1)", []).unwrap();
        db.execute("INSERT INTO hub_project_members VALUES ('proj_1','alice','developer',1)", []).unwrap();
        db.execute("INSERT INTO hub_project_members VALUES ('proj_1','bob','developer',1)", []).unwrap();
        let now = now_ms();
        for (tok, uid) in [("tok_pm", "pm"), ("tok_alice", "alice"), ("tok_bob", "bob"), ("tok_out", "outsider")] {
            db.execute(
                "INSERT INTO tokens VALUES (?1,?2,'dev',?3,?3)",
                params![crate::sha(tok), uid, now],
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO hub_feishu_bindings
             (id,project_id,doc_url,doc_type,doc_token,table_id,kind,title,writeback_enabled,poll_enabled,created_by,created_at,updated_at)
             VALUES ('bind_req','proj_1','https://acme.feishu.cn/base/AppReq?table=tblReq','bitable','AppReq','tblReq','requirement','需求池',1,1,'pm',1,1)",
            [],
        )
        .unwrap();
        drop(db);
        (hub, "proj_1".into(), auth_header("tok_pm"), auth_header("tok_alice"), auth_header("tok_out"))
    }

    #[tokio::test]
    async fn dispatch_writes_bitable_maps_directed_and_pool_and_supports_writeback() {
        let (hub, pid, h_pm, h_alice, h_out) = setup_hub();
        let h_bob = auth_header("tok_bob");

        let created_records: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let updated_records: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let cr_srv = created_records.clone();
        let list_srv = created_records.clone();
        let ur_srv = updated_records.clone();

        let mock_feishu = Router::new()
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
                                {"field_name": "编号", "type": 1},
                                {"field_name": "标题", "type": 1},
                                {"field_name": "描述", "type": 1},
                                {"field_name": "验收标准", "type": 1},
                                {"field_name": "原文溯源", "type": 1},
                                {"field_name": "建议端与模块", "type": 1},
                                {"field_name": "优先级", "type": 3},
                                {"field_name": "状态", "type": 3},
                                {"field_name": "负责人", "type": 11},
                                {"field_name": "提出人", "type": 11},
                                {"field_name": "处理说明", "type": 1}
                            ],
                            "has_more": false
                        }
                    }))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
                post(move |axum::extract::Query(query): axum::extract::Query<HashMap<String,String>>, Json(body): Json<Value>| {
                    assert_eq!(uuid::Uuid::parse_str(&query["client_token"]).unwrap().get_version_num(), 4);
                    assert!(body["fields"]["描述"].as_str().unwrap().contains(&query["client_token"]));
                    let cr_srv = cr_srv.clone();
                    async move {
                        let mut g = cr_srv.lock().unwrap();
                        let idx = g.len() + 1;
                        g.push(body);
                        // 第二行飞书已落库，但响应中丢失 record_id。
                        if idx == 2 { return Json(json!({"code":0,"data":{}})); }
                        Json(json!({"code": 0, "data": {"record": {"record_id": format!("rec_req_{idx}")}}}))
                    }
                }).get(move |axum::extract::Query(query): axum::extract::Query<HashMap<String,String>>| {
                    let rows = list_srv.clone();
                    async move {
                        let next = query.contains_key("page_token");
                        let index = usize::from(next);
                        let fields = rows.lock().unwrap()[index]["fields"].clone();
                        Json(json!({"code":0,"data":{"items":[{"record_id":format!("rec_req_{}",index+1),"fields":fields}],
                            "has_more":!next, "page_token":"next"}}))
                    }
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records/{rid}",
                get({
                    let w = ur_srv.clone();
                    move |AxumPath((_a, _t, rid)): AxumPath<(String, String, String)>| async move {
                        let mut fields = serde_json::Map::new();
                        for (_, body) in w.lock().unwrap().iter().filter(|(r, _)| *r == rid) {
                            fields.extend(body["fields"].as_object().cloned().unwrap_or_default());
                        }
                        Json(json!({"code": 0, "data": {"record": {"record_id": rid, "fields": fields}}}))
                    }
                })
                .put(move |AxumPath((_app, _tbl, rid)): AxumPath<(String, String, String)>, Json(body): Json<Value>| {
                    let ur_srv = ur_srv.clone();
                    async move {
                        ur_srv.lock().unwrap().push((rid, body));
                        Json(json!({"code": 0, "data": {}}))
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock_feishu).await.unwrap() });
        let api = FeishuBotApi::with_base("cli_req", "sec_req", Brand::Feishu, format!("http://{addr}"));

        // 非项目成员禁止分发
        let denied = dispatch_requirements_with_api(
            &hub,
            &h_out,
            &pid,
            DispatchRequirementsReq {
                idempotency_key: None,
                batch_title: "越权批次".into(),
                source_kind: RequirementSourceKind::LocalFile,
                source_title: "prd.md".into(),
                source_url: None,
                binding_id: None,
                write_bitable: true,
                writeback_enabled: true,
                items: vec![RequirementDraftItem {
                    code: "REQ-01".into(),
                    title: "未授权".into(),
                    description: String::new(),
                    acceptance_criteria: vec![],
                    source_quote: String::new(),
                    source_anchor: None,
                    suggested_end: String::new(),
                    suggested_module: String::new(),
                    priority: "P1".into(),
                    dispatch_mode: RequirementDispatchMode::Pool,
                    assignee_user_id: None,
                    assignee_name: None,
                    assignee_open_id: None,
                }],
            },
            Some(&api),
        )
        .await;
        assert_eq!(denied.unwrap_err().0, StatusCode::FORBIDDEN);

        // 正常分发：REQ-01 定向给爱丽丝，REQ-02 进入项目待认领池
        let request = DispatchRequirementsReq {
            idempotency_key: Some("dispatch-replay".into()),
            batch_title: "需求流程①拆解批次".into(),
            source_kind: RequirementSourceKind::LocalFile,
            source_title: "prd-v2.md".into(),
            source_url: None,
            binding_id: Some("bind_req".into()),
            write_bitable: true,
            writeback_enabled: true,
            items: vec![
                RequirementDraftItem {
                    code: "REQ-01".into(),
                    title: "本机只读拆解".into(),
                    description: "使用本机 Agent 拆解".into(),
                    acceptance_criteria: vec!["不上传原文到 Hub".into()],
                    source_quote: "拆解在本机执行，原文与代码不上传 hub".into(),
                    source_anchor: Some("§1".into()),
                    suggested_end: "桌面端".into(),
                    suggested_module: "requirements".into(),
                    priority: "P0".into(),
                    dispatch_mode: RequirementDispatchMode::Directed,
                    assignee_user_id: Some("alice".into()),
                    assignee_name: Some("爱丽丝".into()),
                    assignee_open_id: None,
                },
                RequirementDraftItem {
                    code: "REQ-02".into(),
                    title: "多维表状态回写".into(),
                    description: "认领与完成自动回写".into(),
                    acceptance_criteria: vec!["认领回写处理中".into(), "完成回写待验收".into()],
                    source_quote: "映射为定向胶囊或待认领池、状态回写".into(),
                    source_anchor: Some("§2".into()),
                    suggested_end: "Hub 后端".into(),
                    suggested_module: "feishu_sync".into(),
                    priority: "P1".into(),
                    dispatch_mode: RequirementDispatchMode::Pool,
                    assignee_user_id: None,
                    assignee_name: None,
                    assignee_open_id: None,
                },
            ],
        };
        let send = || dispatch_requirements_with_api(&hub, &h_pm, &pid, request.clone(), Some(&api));
        let (first, concurrent) = tokio::join!(send(), send());
        assert_eq!(first.unwrap_err().0, StatusCode::BAD_GATEWAY);
        assert_eq!(concurrent.unwrap_err().0, StatusCode::CONFLICT);
        assert_eq!(created_records.lock().unwrap().len(), 2);
        assert_eq!(
            hub.db()
                .query_row(
                    "SELECT count(*) FROM bitable_writes WHERE record_id IS NOT NULL",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        let binding = feishu_sync::load_binding(&hub.db(), "bind_req").unwrap().unwrap();
        let polled = feishu_sync::sync_binding_with_api(&hub, &binding, &api).await.unwrap();
        assert_eq!(
            polled.created_directed + polled.created_pool,
            0,
            "轮询不得抢占尚未提交的记录"
        );
        // 恢复丢失的第二条回执后再注入 SQLite 事务失败，第三次无需访问多维表记录。
        hub.db()
            .execute_batch(
                "CREATE TEMP TRIGGER fail_once BEFORE INSERT ON hub_requirement_items
            BEGIN SELECT RAISE(ABORT,'failure after external write'); END;",
            )
            .unwrap();
        assert_eq!(send().await.unwrap_err().0, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            hub.db()
                .query_row("SELECT count(*) FROM capsules", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        hub.db().execute_batch("DROP TRIGGER fail_once").unwrap();
        let Json(res) = send().await.unwrap();
        assert_eq!(send().await.unwrap().0, res);
        assert_eq!(
            hub.db()
                .query_row("SELECT count(*) FROM hub_requirement_batches", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert_eq!(
            hub.db()
                .query_row("SELECT count(*) FROM capsules", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
        let mut changed = request.clone();
        changed.batch_title = "其他内容".into();
        assert_eq!(
            dispatch_requirements_with_api(&hub, &h_pm, &pid, changed, Some(&api))
                .await
                .unwrap_err()
                .0,
            StatusCode::CONFLICT
        );

        assert_eq!(res["summary"]["total"], 2);
        assert_eq!(res["summary"]["directed"], 1);
        assert_eq!(res["summary"]["pool"], 1);
        assert_eq!(res["summary"]["bitable_written"], 2);

        let items = res["batch"]["items"].as_array().unwrap();
        assert_eq!(items[0]["capsule_status"], "open");
        assert_eq!(items[0]["bitable_record_id"], "rec_req_1");
        assert_eq!(items[1]["capsule_status"], "pool");
        assert_eq!(items[1]["bitable_record_id"], "rec_req_2");

        // 验证多维表写入载荷包含全部标准字段
        let sent = created_records.lock().unwrap().clone();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0]["fields"]["编号"], "REQ-01");
        assert_eq!(sent[0]["fields"]["建议端与模块"], "桌面端 / requirements");
        assert_eq!(sent[0]["fields"]["负责人"], json!([{"id": "ou_alice"}]));
        assert_eq!(sent[1]["fields"]["状态"], "待认领");
        assert!(sent[1]["fields"].get("负责人").is_none());

        // 模拟 Hub 内部配置了同 mock API，测试认领池认领 + 定向接手 + 完成的双向状态回写
        // 通过 직접验证 maybe_writeback_claim / maybe_writeback_done & claim_capsule 联动
        let cap_pool_id = items[1]["capsule_id"].as_str().unwrap().to_string();
        let cap_dir_id = items[0]["capsule_id"].as_str().unwrap().to_string();

        // 小博认领待认领池胶囊
        let Json(claimed) = crate::claim_capsule(State(hub.clone()), h_bob.clone(), Path(cap_pool_id.clone()))
            .await
            .unwrap();
        assert_eq!(claimed["capsule"]["status"], "accepted");
        assert_eq!(claimed["capsule"]["to_user"], "bob");

        // 爱丽丝接收定向胶囊并标记完成
        let Json(_) = crate::capsule_status(
            State(hub.clone()),
            h_alice.clone(),
            Path(cap_dir_id.clone()),
            Json(crate::StatusReq { status: "accepted".into(), note: None }),
        )
        .await
        .unwrap();
        let Json(_) = crate::capsule_status(
            State(hub.clone()),
            h_alice.clone(),
            Path(cap_dir_id.clone()),
            Json(crate::StatusReq { status: "done".into(), note: Some("已完成并补齐单测".into()) }),
        )
        .await
        .unwrap();

        // 验证飞书多维表双向状态回写（认领池 -> 处理中+负责人，完成 -> 待验收+说明）
        let pool_meta = claimed["capsule"]["source_meta"].clone();
        let wb_claim = feishu_sync::maybe_writeback_claim_with_api(
            &hub,
            Some(&api),
            &cap_pool_id,
            &pool_meta,
            "bob",
            "小博",
        )
        .await;
        assert_eq!(wb_claim["ok"], true);
        let dir_meta: Value = {
            let db = hub.db();
            let raw: String = db
                .query_row("SELECT source_meta_json FROM capsules WHERE id=?1", [&cap_dir_id], |r| r.get(0))
                .unwrap();
            serde_json::from_str(&raw).unwrap()
        };
        let wb_done = feishu_sync::maybe_writeback_done_with_api(
            &hub,
            Some(&api),
            &cap_dir_id,
            &dir_meta,
            Some("已完成并补齐单测"),
        )
        .await;
        assert_eq!(wb_done["ok"], true);

        let updates = updated_records.lock().unwrap().clone();
        assert_eq!(updates.len(), 2);
        assert_eq!(updates[0].0, "rec_req_2");
        assert_eq!(updates[0].1["fields"]["状态"], "处理中");
        assert_eq!(updates[0].1["fields"]["负责人"], json!([{"id": "ou_bob"}]));
        assert_eq!(updates[1].0, "rec_req_1");
        assert_eq!(updates[1].1["fields"]["状态"], "待验收");
        assert_eq!(updates[1].1["fields"]["处理说明"], "已完成并补齐单测");

        // list_batches 实时反映胶囊最新状态、认领人与最新回写结果
        let Json(listed) = list_batches(State(hub.clone()), h_pm.clone(), Path(pid.clone()))
            .await
            .unwrap();
        let batch_items = listed["batches"][0]["items"].as_array().unwrap();
        assert_eq!(batch_items[0]["capsule_status"], "done");
        assert_eq!(batch_items[0]["current_assignee_name"], "爱丽丝");
        assert_eq!(batch_items[0]["last_writeback"]["ok"], true);
        assert_eq!(batch_items[0]["last_writeback"]["stage"], "done");
        assert_eq!(batch_items[1]["capsule_status"], "accepted");
        assert_eq!(batch_items[1]["current_assignee_name"], "小博");
        assert_eq!(batch_items[1]["last_writeback"]["ok"], true);
        assert_eq!(batch_items[1]["last_writeback"]["stage"], "claim");

        srv.abort();
        let _ = srv.await;
    }

    #[tokio::test]
    async fn dispatch_falls_back_gracefully_when_bitable_is_readonly() {
        let (hub, pid, h_pm, _h_alice, _h_out) = setup_hub();
        let mock_ro = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "tok_ro", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
                get(|| async {
                    Json(json!({"code": 0, "data": {"items": [{"field_name": "标题", "type": 1}], "has_more": false}}))
                }),
            )
            .route(
                "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
                post(|| async { Json(json!({"code": 99991672, "msg": "permission denied"})) }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, mock_ro).await.unwrap() });
        let api = FeishuBotApi::with_base("cli_ro", "sec_ro", Brand::Feishu, format!("http://{addr}"));

        let Json(res) = dispatch_requirements_with_api(
            &hub,
            &h_pm,
            &pid,
            DispatchRequirementsReq {
                idempotency_key: None,
                batch_title: "只读降级测试".into(),
                source_kind: RequirementSourceKind::FeishuDoc,
                source_title: "需求PRD".into(),
                source_url: Some("https://acme.feishu.cn/docx/Doc1".into()),
                binding_id: Some("bind_req".into()),
                write_bitable: true,
                writeback_enabled: true,
                items: vec![RequirementDraftItem {
                    code: "REQ-01".into(),
                    title: "只读多维表时仍应成功入池".into(),
                    description: "验证降级行为".into(),
                    acceptance_criteria: vec!["返回 readonly_fallback 且创建池胶囊".into()],
                    source_quote: "原文".into(),
                    source_anchor: Some("§1".into()),
                    suggested_end: "后端".into(),
                    suggested_module: "hub".into(),
                    priority: "P1".into(),
                    dispatch_mode: RequirementDispatchMode::Pool,
                    assignee_user_id: None,
                    assignee_name: None,
                    assignee_open_id: None,
                }],
            },
            Some(&api),
        )
        .await
        .unwrap();

        assert_eq!(res["summary"]["bitable_written"], 0);
        assert_eq!(res["summary"]["pool"], 1);
        let item = &res["batch"]["items"][0];
        assert_eq!(item["bitable_status"], "readonly_fallback");
        assert_eq!(item["capsule_status"], "pool");
        assert!(item["capsule_no"].as_i64().unwrap() > 0);

        srv.abort();
        let _ = srv.await;
    }
}
