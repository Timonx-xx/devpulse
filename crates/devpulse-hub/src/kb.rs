//! Hub 两级共享知识库（M4：团队公共层 + 项目隔离层）。
//!
//! 职责：
//! - 团队公共层（`scope='team', project_id=''`）：存放全团队共享编码规范/SOP/通用文档（管理员维护、全员只读）；
//! - 项目隔离层（`scope='project', project_id=<hub_project_id>`）：严格按 M1 项目成员权限隔离（非项目成员 403 不可读/写）；
//! - 三大来源：
//!   1. `repo_sync`：桌面端扫描主分支已提交的 `docs/` 与 `.ai/` Markdown 经脱敏门禁按 SHA-256 增量同步；
//!   2. `feishu`：M3 飞书绑定文档/多维表同步时自动转为 `@feishu/*.md` 沉淀入库；
//!   3. `capsule`：已完结 `#H-xx` 协作胶囊一键脱敏沉淀为 `@capsules/H-xx-*.md` 踩坑/决策词条；
//!   4. `manual`：云端暗知识 / 团队规范直接编辑与版本留痕（`hub_kb_revisions` 防覆盖丢失）。
//! - 服务端纵深防御：同步与写入前强制拦截敏感路径与疑似密钥内容（100% 拒绝入库），变更后实时广播 SSE `kb.updated`。

use std::sync::LazyLock;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use devpulse_core::capsule::is_sensitive_path;
use devpulse_core::ids::{new_id, now_ms};
use regex::Regex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{ApiError, ApiResult, Hub, bad, load_capsule, projects, require_admin};

pub const HUB_KB_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS hub_kb_entries (
  id             TEXT PRIMARY KEY,
  scope          TEXT NOT NULL CHECK (scope IN ('team','project')),
  project_id     TEXT NOT NULL DEFAULT '',
  path           TEXT NOT NULL,
  source_kind    TEXT NOT NULL CHECK (source_kind IN ('repo_sync','feishu','capsule','manual')),
  title          TEXT NOT NULL,
  category       TEXT NOT NULL DEFAULT 'guide',
  policy         TEXT NOT NULL DEFAULT 'normal',
  tags_json      TEXT NOT NULL DEFAULT '[]',
  content        TEXT NOT NULL,
  content_sha256 TEXT NOT NULL,
  git_commit     TEXT,
  source_ref     TEXT,
  source_url     TEXT,
  version        INTEGER NOT NULL DEFAULT 1,
  updated_by     TEXT NOT NULL,
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL,
  deleted_at     INTEGER,
  UNIQUE(scope, project_id, path)
);
CREATE INDEX IF NOT EXISTS idx_hub_kb_scope_proj ON hub_kb_entries(scope, project_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_hub_kb_source_ref ON hub_kb_entries(project_id, source_ref) WHERE source_ref IS NOT NULL;
CREATE TABLE IF NOT EXISTS hub_kb_revisions (
  id             TEXT PRIMARY KEY,
  entry_id       TEXT NOT NULL REFERENCES hub_kb_entries(id) ON DELETE CASCADE,
  version        INTEGER NOT NULL,
  title          TEXT NOT NULL,
  content        TEXT NOT NULL,
  content_sha256 TEXT NOT NULL,
  updated_by     TEXT NOT NULL,
  created_at     INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_hub_kb_rev_entry ON hub_kb_revisions(entry_id, version DESC);
"#;

const MAX_KB_CONTENT_BYTES: usize = 512 * 1024;
const MAX_SYNC_BATCH: usize = 300;

pub fn ensure_kb_migrations(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(HUB_KB_SCHEMA)
}

// ---------------------------------------------------------------- 脱敏与安全门禁

static SECRET_PATTERNS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    vec![
        ("私钥 PEM 块", Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----").unwrap()),
        ("GitHub 访问令牌", Regex::new(r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b").unwrap()),
        ("GitHub Fine-Grained Token", Regex::new(r"\bgithub_pat_[A-Za-z0-9_]{20,}\b").unwrap()),
        ("AWS Access Key", Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap()),
        ("OpenAI / Anthropic API Key", Regex::new(r"\bsk-(?:proj-|ant-)?[A-Za-z0-9_-]{20,}\b").unwrap()),
        ("Slack Token", Regex::new(r"\bxox[baprs]-[A-Za-z0-9-]{16,}\b").unwrap()),
        ("Bearer 令牌", Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._-]{24,}\b").unwrap()),
        (
            "硬编码敏感凭据赋值",
            Regex::new(r#"(?i)\b(?:app_secret|client_secret|api_key|api_secret|access_token|private_key|db_password|password)\s*[:=]\s*["']?([A-Za-z0-9/+_=-]{16,})["']?"#).unwrap(),
        ),
    ]
});

/// 校验路径与正文是否包含敏感文件或疑似明文密钥；命中即返回阻断原因。
pub fn detect_secret_reason(path: &str, content: &str) -> Option<&'static str> {
    if is_sensitive_path(path) {
        return Some("敏感凭据文件路径");
    }
    for (label, re) in SECRET_PATTERNS.iter() {
        if let Some(m) = re.find(content) {
            let matched = m.as_str().to_lowercase();
            // 放行明显的占位符示例（changeme / example / placeholder / xxxx / your_xxx）
            if matched.contains("changeme")
                || matched.contains("example")
                || matched.contains("placeholder")
                || matched.contains("your_")
                || matched.contains("xxxxxxxx")
                || matched.contains("<token>")
                || matched.contains("<secret>")
            {
                continue;
            }
            return Some(*label);
        }
    }
    None
}

fn sha256_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn normalize_kb_path(raw: &str, scope: &str) -> Result<String, ApiError> {
    let cleaned = raw.trim().replace('\\', "/").trim_start_matches('/').to_string();
    if cleaned.is_empty() || cleaned.len() > 240 {
        return Err(bad("知识库路径长度非法"));
    }
    if cleaned.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
        return Err(bad("知识库路径包含非法片段"));
    }
    if cleaned.chars().any(|c| c.is_control()) {
        return Err(bad("知识库路径包含非法控制字符"));
    }
    let with_md = if cleaned.to_ascii_lowercase().ends_with(".md") {
        cleaned
    } else {
        format!("{cleaned}.md")
    };
    if scope == "team" && !with_md.starts_with("@team/") {
        Ok(format!("@team/{with_md}"))
    } else {
        Ok(with_md)
    }
}

fn normalize_category(raw: Option<&str>) -> String {
    match raw.map(str::trim).unwrap_or("guide").to_lowercase().as_str() {
        "rule" | "sop" | "decision" | "architecture" | "pitfall" | "contract" | "guide" => {
            raw.unwrap_or("guide").trim().to_lowercase()
        }
        _ => "guide".into(),
    }
}

fn normalize_policy(raw: Option<&str>, category: &str) -> String {
    match raw.map(str::trim).unwrap_or("").to_lowercase().as_str() {
        "priority" | "normal" | "demoted" | "search_only" => raw.unwrap().trim().to_lowercase(),
        _ => {
            if matches!(category, "rule" | "sop") {
                "priority".into()
            } else {
                "normal".into()
            }
        }
    }
}

fn clean_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for t in tags {
        let s = t.trim();
        if !s.is_empty() && s.chars().count() <= 32 && !out.iter().any(|x| x == s) {
            out.push(s.to_string());
        }
    }
    out.truncate(16);
    out
}

fn entry_row_json(r: &rusqlite::Row, include_content: bool) -> rusqlite::Result<Value> {
    let scope: String = r.get(1)?;
    let pid: String = r.get(2)?;
    let tags_raw: String = r.get(8)?;
    let tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
    let content: String = r.get(9)?;
    let mut obj = json!({
        "id": r.get::<_, String>(0)?,
        "scope": scope,
        "project_id": if pid.is_empty() { Value::Null } else { json!(pid) },
        "project_name": r.get::<_, Option<String>>(18)?,
        "path": r.get::<_, String>(3)?,
        "source_kind": r.get::<_, String>(4)?,
        "title": r.get::<_, String>(5)?,
        "category": r.get::<_, String>(6)?,
        "policy": r.get::<_, String>(7)?,
        "tags": tags,
        "content_sha256": r.get::<_, String>(10)?,
        "git_commit": r.get::<_, Option<String>>(11)?,
        "source_ref": r.get::<_, Option<String>>(12)?,
        "source_url": r.get::<_, Option<String>>(13)?,
        "version": r.get::<_, i64>(14)?,
        "updated_by": r.get::<_, String>(15)?,
        "updated_by_name": r.get::<_, String>(19)?,
        "created_at": r.get::<_, i64>(16)?,
        "updated_at": r.get::<_, i64>(17)?,
        "deleted_at": r.get::<_, Option<i64>>(20)?,
    });
    if include_content {
        obj["content"] = json!(content);
    }
    Ok(obj)
}

const KB_SELECT: &str = "
SELECT k.id, k.scope, k.project_id, k.path, k.source_kind, k.title, k.category, k.policy,
       k.tags_json, k.content, k.content_sha256, k.git_commit, k.source_ref, k.source_url,
       k.version, k.updated_by, k.created_at, k.updated_at,
       hp.name,
       CASE WHEN k.updated_by='feishu-sync' THEN '飞书源同步' ELSE COALESCE(u.display_name, '已注销成员') END,
       k.deleted_at
FROM hub_kb_entries k
LEFT JOIN hub_projects hp ON hp.id = k.project_id AND k.project_id <> ''
LEFT JOIN users u ON u.id = k.updated_by
";

// ---------------------------------------------------------------- 共享写入原语（供 REST / 飞书同步 / 胶囊沉淀共用）

#[derive(Debug, Clone)]
pub struct UpsertHubKbInput {
    pub scope: String,
    pub project_id: String,
    pub path: String,
    pub source_kind: String,
    pub title: String,
    pub category: String,
    pub policy: String,
    pub tags: Vec<String>,
    pub content: String,
    pub git_commit: Option<String>,
    pub source_ref: Option<String>,
    pub source_url: Option<String>,
    pub actor_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertOutcome {
    Created,
    Updated,
    Unchanged,
}

pub fn upsert_kb_entry_tx(tx: &Connection, input: &UpsertHubKbInput, now: i64) -> Result<(String, UpsertOutcome), ApiError> {
    if input.content.len() > MAX_KB_CONTENT_BYTES {
        return Err(bad("知识库单篇内容超出 512 KiB 上限"));
    }
    if let Some(reason) = detect_secret_reason(&input.path, &input.content) {
        return Err(bad(&format!("拦截疑似敏感内容（{reason}），禁止写入共享知识库")));
    }
    let sha = sha256_hex(&input.content);
    let tags_json = serde_json::to_string(&clean_tags(&input.tags)).unwrap_or_else(|_| "[]".into());

    let existing: Option<(String, String, String, String, String, String, String, i64, Option<i64>)> = tx
        .query_row(
            "SELECT id, title, category, policy, tags_json, content, content_sha256, version, deleted_at
             FROM hub_kb_entries
             WHERE scope=?1 AND project_id=?2 AND path=?3",
            params![input.scope, input.project_id, input.path],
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
                ))
            },
        )
        .optional()?;

    match existing {
        None => {
            let id = new_id();
            tx.execute(
                "INSERT INTO hub_kb_entries
                 (id, scope, project_id, path, source_kind, title, category, policy, tags_json,
                  content, content_sha256, git_commit, source_ref, source_url, version, updated_by, created_at, updated_at, deleted_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,1,?15,?16,?16,NULL)",
                params![
                    id,
                    input.scope,
                    input.project_id,
                    input.path,
                    input.source_kind,
                    input.title,
                    input.category,
                    input.policy,
                    tags_json,
                    input.content,
                    sha,
                    input.git_commit,
                    input.source_ref,
                    input.source_url,
                    input.actor_id,
                    now
                ],
            )?;
            Ok((id, UpsertOutcome::Created))
        }
        Some((id, cur_title, cur_cat, cur_pol, cur_tags, cur_content, cur_sha, cur_ver, cur_del)) => {
            if cur_del.is_none()
                && cur_sha == sha
                && cur_title == input.title
                && cur_cat == input.category
                && cur_pol == input.policy
                && cur_tags == tags_json
            {
                return Ok((id, UpsertOutcome::Unchanged));
            }
            // 内容变更时将旧版本归档至 hub_kb_revisions，防止误覆盖丢失历史
            if cur_sha != sha {
                tx.execute(
                    "INSERT INTO hub_kb_revisions(id, entry_id, version, title, content, content_sha256, updated_by, created_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                    params![new_id(), id, cur_ver, cur_title, cur_content, cur_sha, input.actor_id, now],
                )?;
            }
            let next_ver = cur_ver + 1;
            tx.execute(
                "UPDATE hub_kb_entries
                 SET source_kind=?1, title=?2, category=?3, policy=?4, tags_json=?5,
                     content=?6, content_sha256=?7, git_commit=COALESCE(?8, git_commit),
                     source_ref=COALESCE(?9, source_ref), source_url=COALESCE(?10, source_url),
                     version=?11, updated_by=?12, updated_at=?13, deleted_at=NULL
                 WHERE id=?14",
                params![
                    input.source_kind,
                    input.title,
                    input.category,
                    input.policy,
                    tags_json,
                    input.content,
                    sha,
                    input.git_commit,
                    input.source_ref,
                    input.source_url,
                    next_ver,
                    input.actor_id,
                    now,
                    id
                ],
            )?;
            Ok((id, UpsertOutcome::Updated))
        }
    }
}

/// 供 M3 飞书源同步调用：把飞书文档/多维表摘要幂等沉淀到项目共享知识库 `@feishu/*.md`。
pub fn upsert_feishu_kb_digest(
    hub: &Hub,
    project_id: &str,
    doc_token: &str,
    title: &str,
    doc_url: &str,
    kind: &str,
    markdown_body: &str,
) -> Result<UpsertOutcome, ApiError> {
    if markdown_body.trim().is_empty() {
        return Ok(UpsertOutcome::Unchanged);
    }
    let category = match kind {
        "requirement" => "contract",
        "buglist" => "pitfall",
        _ => "guide",
    };
    let short_tok: String = doc_token
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(24)
        .collect();
    let path = format!("@feishu/{}.md", if short_tok.is_empty() { "doc".into() } else { short_tok });
    let front = format!(
        "---\ntitle: \"{}\"\ncategory: {category}\ntags: [\"feishu\", \"{kind}\"]\n---\n\n> 飞书源文档（只读镜像）：{doc_url}\n\n{}\n",
        title.replace('"', "'"),
        markdown_body.trim()
    );
    // 飞书同步时若检测到敏感内容则静默跳过，避免阻断正常胶囊同步
    if detect_secret_reason(&path, &front).is_some() {
        return Ok(UpsertOutcome::Unchanged);
    }
    let now = now_ms();
    let outcome = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (_, outcome) = upsert_kb_entry_tx(
            &tx,
            &UpsertHubKbInput {
                scope: "project".into(),
                project_id: project_id.to_string(),
                path,
                source_kind: "feishu".into(),
                title: title.to_string(),
                category: category.into(),
                policy: "normal".into(),
                tags: vec!["feishu".into(), kind.to_string()],
                content: front,
                git_commit: None,
                source_ref: Some(doc_token.to_string()),
                source_url: Some(doc_url.to_string()),
                actor_id: "feishu-sync".into(),
            },
            now,
        )?;
        tx.commit()?;
        outcome
    };
    if outcome != UpsertOutcome::Unchanged {
        hub.stream
            .notify_projects(vec![project_id.to_string()], "kb.updated", "feishu-sync");
    }
    Ok(outcome)
}

// ---------------------------------------------------------------- REST 接口

#[derive(Deserialize, Default)]
pub struct ListKbQuery {
    /// `all`（默认，团队公共层 + 全部授权项目）| `team` | `project`
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub since: Option<i64>,
    #[serde(default, deserialize_with = "crate::de_opt_bool")]
    pub include_content: Option<bool>,
}

pub async fn list_entries(State(hub): State<Hub>, headers: HeaderMap, Query(q): Query<ListKbQuery>) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    let scope_mode = q.scope.as_deref().unwrap_or("all");
    let include_content = q.include_content.unwrap_or(true);
    let since = q.since.unwrap_or(0);
    let include_deleted = since > 0;

    if let Some(pid) = q.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty())
        && !projects::can_access_project(&db, &user.id, pid)?
    {
        return Err(ApiError(StatusCode::FORBIDDEN, "无权访问该项目共享知识库".into()));
    }

    let del_clause = if include_deleted { "1=1" } else { "k.deleted_at IS NULL" };
    let since_clause = if since > 0 { "k.updated_at > ?2" } else { "1=1" };

    let entries: Vec<Value> = match (scope_mode, q.project_id.as_deref().map(str::trim).filter(|s| !s.is_empty())) {
        ("team", _) => {
            let sql = format!(
                "{KB_SELECT} WHERE k.scope='team' AND {del_clause} AND {since_clause} ORDER BY k.updated_at DESC LIMIT 500"
            );
            let mut st = db.prepare(&sql)?;
            if since > 0 {
                st.query_map(params![user.id, since], |r| entry_row_json(r, include_content))?
                    .collect::<Result<_, _>>()?
            } else {
                st.query_map([], |r| entry_row_json(r, include_content))?
                    .collect::<Result<_, _>>()?
            }
        }
        ("project", Some(pid)) => {
            let sql = format!(
                "{KB_SELECT} WHERE k.scope='project' AND k.project_id=?1 AND {del_clause} AND {since_clause} ORDER BY k.updated_at DESC LIMIT 500"
            );
            let mut st = db.prepare(&sql)?;
            if since > 0 {
                st.query_map(params![pid, since], |r| entry_row_json(r, include_content))?
                    .collect::<Result<_, _>>()?
            } else {
                st.query_map([pid], |r| entry_row_json(r, include_content))?
                    .collect::<Result<_, _>>()?
            }
        }
        (_, Some(pid)) => {
            // 返回团队公共层 + 指定已授权项目层
            let sql = format!(
                "{KB_SELECT} WHERE (k.scope='team' OR (k.scope='project' AND k.project_id=?1)) AND {del_clause} AND {since_clause} ORDER BY (k.scope='team') DESC, k.updated_at DESC LIMIT 500"
            );
            let mut st = db.prepare(&sql)?;
            if since > 0 {
                st.query_map(params![pid, since], |r| entry_row_json(r, include_content))?
                    .collect::<Result<_, _>>()?
            } else {
                st.query_map([pid], |r| entry_row_json(r, include_content))?
                    .collect::<Result<_, _>>()?
            }
        }
        ("project", None) => {
            let sql = format!(
                "{KB_SELECT}
                 WHERE k.scope='project'
                   AND EXISTS(SELECT 1 FROM hub_projects p WHERE p.id=k.project_id AND p.archived_at IS NULL
                              AND (p.visibility='team' OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?1)))
                   AND {del_clause} AND {since_clause}
                 ORDER BY k.updated_at DESC LIMIT 500"
            );
            let mut st = db.prepare(&sql)?;
            if since > 0 {
                st.query_map(params![user.id, since], |r| entry_row_json(r, include_content))?
                    .collect::<Result<_, _>>()?
            } else {
                st.query_map([&user.id], |r| entry_row_json(r, include_content))?
                    .collect::<Result<_, _>>()?
            }
        }
        _ => {
            let sql = format!(
                "{KB_SELECT}
                 WHERE (k.scope='team'
                        OR (k.scope='project' AND EXISTS(SELECT 1 FROM hub_projects p WHERE p.id=k.project_id AND p.archived_at IS NULL
                            AND (p.visibility='team' OR EXISTS(SELECT 1 FROM hub_project_members m WHERE m.project_id=p.id AND m.user_id=?1)))))
                   AND {del_clause} AND {since_clause}
                 ORDER BY (k.scope='team') DESC, k.updated_at DESC LIMIT 500"
            );
            let mut st = db.prepare(&sql)?;
            if since > 0 {
                st.query_map(params![user.id, since], |r| entry_row_json(r, include_content))?
                    .collect::<Result<_, _>>()?
            } else {
                st.query_map([&user.id], |r| entry_row_json(r, include_content))?
                    .collect::<Result<_, _>>()?
            }
        }
    };

    Ok(Json(json!({ "entries": entries, "server_time": now_ms() })))
}

pub async fn get_entry(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    let entry = db
        .query_row(&format!("{KB_SELECT} WHERE k.id=?1 AND k.deleted_at IS NULL"), [&id], |r| {
            entry_row_json(r, true)
        })
        .optional()?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "知识词条不存在".into()))?;
    if entry["scope"] == "project"
        && let Some(pid) = entry["project_id"].as_str()
        && !projects::can_access_project(&db, &user.id, pid)?
    {
        return Err(ApiError(StatusCode::FORBIDDEN, "无权访问该项目共享知识词条".into()));
    }
    let mut st = db.prepare(
        "SELECT r.id, r.version, r.title, r.content_sha256, r.created_at,
                CASE WHEN r.updated_by='feishu-sync' THEN '飞书源同步' ELSE COALESCE(u.display_name, '已注销成员') END
         FROM hub_kb_revisions r
         LEFT JOIN users u ON u.id = r.updated_by
         WHERE r.entry_id=?1
         ORDER BY r.version DESC LIMIT 20",
    )?;
    let revisions: Vec<Value> = st
        .query_map([&id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "version": r.get::<_, i64>(1)?,
                "title": r.get::<_, String>(2)?,
                "content_sha256": r.get::<_, String>(3)?,
                "created_at": r.get::<_, i64>(4)?,
                "updated_by_name": r.get::<_, String>(5)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok(Json(json!({ "entry": entry, "revisions": revisions })))
}

#[derive(Deserialize)]
pub struct UpsertEntryReq {
    /// `team` | `project`
    pub scope: String,
    #[serde(default)]
    pub project_id: Option<String>,
    pub path: String,
    pub title: String,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub policy: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub content: String,
}

pub async fn upsert_entry(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<UpsertEntryReq>) -> ApiResult {
    let scope = req.scope.trim();
    if !matches!(scope, "team" | "project") {
        return Err(bad("scope 仅支持 team 或 project"));
    }
    let title = req.title.trim();
    if title.is_empty() || title.chars().count() > 160 {
        return Err(bad("标题需为 1-160 个字符"));
    }
    let path = normalize_kb_path(&req.path, scope)?;
    let category = normalize_category(req.category.as_deref());
    let policy = normalize_policy(req.policy.as_deref(), &category);
    let project_id = if scope == "team" {
        String::new()
    } else {
        req.project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("项目知识词条必须指定 project_id"))?
            .to_string()
    };

    let (actor_id, entry, notify_pid) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let actor = hub.auth_db(&tx, &headers)?;
        if scope == "team" {
            require_admin(&actor)?;
        } else if !projects::can_access_project(&tx, &actor.id, &project_id)? {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权写入该项目共享知识库".into()));
        }
        let now = now_ms();
        let (id, _) = upsert_kb_entry_tx(
            &tx,
            &UpsertHubKbInput {
                scope: scope.to_string(),
                project_id: project_id.clone(),
                path,
                source_kind: "manual".into(),
                title: title.to_string(),
                category,
                policy,
                tags: req.tags,
                content: req.content,
                git_commit: None,
                source_ref: None,
                source_url: None,
                actor_id: actor.id.clone(),
            },
            now,
        )?;
        let saved = tx.query_row(&format!("{KB_SELECT} WHERE k.id=?1"), [&id], |r| entry_row_json(r, true))?;
        tx.commit()?;
        (actor.id, saved, (!project_id.is_empty()).then_some(project_id))
    };

    if let Some(pid) = notify_pid {
        hub.stream.notify_projects(vec![pid], "kb.updated", &actor_id);
    } else {
        hub.stream.notify_team("kb.updated", &actor_id);
    }
    Ok(Json(json!({ "ok": true, "entry": entry })))
}

pub async fn delete_entry(State(hub): State<Hub>, headers: HeaderMap, Path(id): Path<String>) -> ApiResult {
    let (actor_id, scope, project_id) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let actor = hub.auth_db(&tx, &headers)?;
        let row: Option<(String, String, String)> = tx
            .query_row(
                "SELECT scope, project_id, updated_by FROM hub_kb_entries WHERE id=?1 AND deleted_at IS NULL",
                [&id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((scope, pid, author)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "知识词条不存在".into()));
        };
        if scope == "team" {
            require_admin(&actor)?;
        } else {
            let can_del = author == actor.id || projects::can_manage_project(&tx, &actor, &pid)?;
            if !can_del {
                return Err(ApiError(StatusCode::FORBIDDEN, "仅作者或项目维护者可删除该项目知识词条".into()));
            }
        }
        let now = now_ms();
        tx.execute("UPDATE hub_kb_entries SET deleted_at=?1, updated_at=?1 WHERE id=?2", params![now, id])?;
        tx.commit()?;
        (actor.id, scope, pid)
    };
    if scope == "project" && !project_id.is_empty() {
        hub.stream.notify_projects(vec![project_id], "kb.updated", &actor_id);
    } else {
        hub.stream.notify_team("kb.updated", &actor_id);
    }
    Ok(Json(json!({ "ok": true, "deleted_id": id })))
}

#[derive(Deserialize)]
pub struct SyncKbEntryInput {
    pub path: String,
    pub title: String,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub policy: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub content: String,
}

#[derive(Deserialize)]
pub struct SyncKbReq {
    pub project_id: String,
    #[serde(default)]
    pub git_commit: Option<String>,
    pub entries: Vec<SyncKbEntryInput>,
    #[serde(default)]
    pub prune_repo_paths: bool,
}

#[derive(Serialize, Default)]
pub struct SyncKbReport {
    pub created: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub pruned: usize,
    pub blocked_sensitive: Vec<String>,
}

/// 桌面端将项目主分支已提交的 `docs/` 与 `.ai/` 脱敏哈希增量同步至项目隔离知识库。
pub async fn sync_project_kb(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<SyncKbReq>) -> ApiResult {
    if req.entries.len() > MAX_SYNC_BATCH {
        return Err(bad("单次最多同步 300 篇文档"));
    }
    let pid = req.project_id.trim().to_string();
    if pid.is_empty() {
        return Err(bad("缺少 project_id"));
    }

    let (actor_id, report, changed) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let actor = hub.auth_db(&tx, &headers)?;
        if !projects::can_access_project(&tx, &actor.id, &pid)? {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权向该项目同步共享知识库".into()));
        }

        let now = now_ms();
        let mut rep = SyncKbReport::default();
        let mut kept_paths = std::collections::HashSet::new();

        for item in &req.entries {
            let Ok(norm_path) = normalize_kb_path(&item.path, "project") else {
                continue;
            };
            // 纵深防御：服务端再次校验路径与正文，100% 阻断敏感凭据
            if let Some(reason) = detect_secret_reason(&norm_path, &item.content) {
                rep.blocked_sensitive.push(format!("{norm_path}（{reason}）"));
                continue;
            }
            if item.content.len() > MAX_KB_CONTENT_BYTES {
                continue;
            }
            kept_paths.insert(norm_path.clone());
            let category = normalize_category(item.category.as_deref());
            let policy = normalize_policy(item.policy.as_deref(), &category);
            let title = if item.title.trim().is_empty() {
                norm_path.clone()
            } else {
                item.title.trim().to_string()
            };
            let (_, outcome) = upsert_kb_entry_tx(
                &tx,
                &UpsertHubKbInput {
                    scope: "project".into(),
                    project_id: pid.clone(),
                    path: norm_path,
                    source_kind: "repo_sync".into(),
                    title,
                    category,
                    policy,
                    tags: item.tags.clone(),
                    content: item.content.clone(),
                    git_commit: req.git_commit.clone(),
                    source_ref: None,
                    source_url: None,
                    actor_id: actor.id.clone(),
                },
                now,
            )?;
            match outcome {
                UpsertOutcome::Created => rep.created += 1,
                UpsertOutcome::Updated => rep.updated += 1,
                UpsertOutcome::Unchanged => rep.unchanged += 1,
            }
        }

        if req.prune_repo_paths {
            let mut st = tx.prepare(
                "SELECT id, path FROM hub_kb_entries
                 WHERE scope='project' AND project_id=?1 AND source_kind='repo_sync' AND deleted_at IS NULL",
            )?;
            let existing_repo: Vec<(String, String)> = st
                .query_map([&pid], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?;
            drop(st);
            for (eid, epath) in existing_repo {
                if !kept_paths.contains(&epath) {
                    tx.execute("UPDATE hub_kb_entries SET deleted_at=?1, updated_at=?1 WHERE id=?2", params![now, eid])?;
                    rep.pruned += 1;
                }
            }
        }

        let changed = rep.created > 0 || rep.updated > 0 || rep.pruned > 0;
        tx.commit()?;
        (actor.id, rep, changed)
    };

    if changed {
        hub.stream.notify_projects(vec![pid], "kb.updated", &actor_id);
    }
    Ok(Json(json!({ "ok": true, "report": report })))
}

#[derive(Deserialize, Default)]
pub struct DistillCapsuleReq {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub summary: Option<String>,
}

/// 将已完结（或处理中）的 `#H-xx` 协作胶囊一键脱敏沉淀为项目共享知识库词条（默认 `pitfall`）。
pub async fn distill_capsule(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(capsule_id): Path<String>,
    Json(req): Json<DistillCapsuleReq>,
) -> ApiResult {
    let (actor_id, project_id, entry) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let actor = hub.auth_db(&tx, &headers)?;
        let cap = load_capsule(&tx, &capsule_id, &actor)?;
        let pid = cap["project_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| bad("该胶囊未关联具体团队项目，无法沉淀至项目知识库"))?
            .to_string();

        let cap_no = cap["no"].as_i64().unwrap_or(0);
        let cap_title = req
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| cap["title"].as_str().unwrap_or("协作胶囊沉淀"))
            .to_string();
        let category = normalize_category(req.category.as_deref().or(Some("pitfall")));
        let policy = normalize_policy(None, &category);

        let mut tags = req.tags;
        if !tags.iter().any(|t| t == "capsule") {
            tags.push("capsule".into());
        }
        tags.push(format!("H-{cap_no}"));
        let tags = clean_tags(&tags);

        // 收集胶囊评论与处理结论
        let mut st = tx.prepare(
            "SELECT CASE WHEN e.user_id='feishu-sync' THEN '飞书源同步' ELSE COALESCE(u.display_name,'已注销成员') END,
                    e.kind, e.body
             FROM capsule_events e
             LEFT JOIN users u ON u.id = e.user_id
             WHERE e.capsule_id=?1 AND e.kind='comment'
             ORDER BY e.created_at ASC LIMIT 30",
        )?;
        let comments: Vec<(String, String)> = st
            .query_map([&capsule_id], |r| Ok((r.get(0)?, r.get(2)?)))?
            .collect::<Result<_, _>>()?;
        drop(st);

        let mut md = format!(
            "---\ntitle: \"{}\"\ncategory: {category}\ntags: [{}]\n---\n\n# #H-{cap_no} {cap_title}\n",
            cap_title.replace('"', "'"),
            tags.iter().map(|t| format!("\"{t}\"")).collect::<Vec<_>>().join(", ")
        );
        if let Some(src_url) = cap["source_url"].as_str().filter(|s| !s.is_empty()) {
            md.push_str(&format!("\n- 飞书源链接：{src_url}\n"));
        }
        if let Some(sum) = req.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            md.push_str(&format!("\n## 沉淀结论\n\n{sum}\n"));
        }
        if let Some(body) = cap["body"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            md.push_str(&format!("\n## 问题背景\n\n{body}\n"));
        }
        if let Some(last_sum) = cap.pointer("/context/task/last_summary").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            md.push_str(&format!("\n## 任务处理摘要\n\n{last_sum}\n"));
        }
        if !comments.is_empty() {
            md.push_str("\n## 协作记录与排障结论\n\n");
            for (who, text) in comments {
                md.push_str(&format!("- **{who}**：{text}\n"));
            }
        }

        let path = format!("@capsules/H-{cap_no}.md");
        let now = now_ms();
        let (entry_id, _) = upsert_kb_entry_tx(
            &tx,
            &UpsertHubKbInput {
                scope: "project".into(),
                project_id: pid.clone(),
                path: path.clone(),
                source_kind: "capsule".into(),
                title: format!("#H-{cap_no} {cap_title}"),
                category,
                policy,
                tags,
                content: md,
                git_commit: None,
                source_ref: Some(capsule_id.clone()),
                source_url: cap["source_url"].as_str().map(str::to_string),
                actor_id: actor.id.clone(),
            },
            now,
        )?;
        tx.execute(
            "INSERT INTO capsule_events(id,capsule_id,user_id,kind,body,created_at) VALUES (?1,?2,?3,'comment',?4,?5)",
            params![new_id(), capsule_id, actor.id, format!("已沉淀为项目共享知识词条 `{path}`"), now],
        )?;
        let saved = tx.query_row(&format!("{KB_SELECT} WHERE k.id=?1"), [&entry_id], |r| entry_row_json(r, true))?;
        tx.commit()?;
        (actor.id, pid, saved)
    };

    hub.stream.notify_projects(vec![project_id], "kb.updated", &actor_id);
    Ok(Json(json!({ "ok": true, "entry": entry })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BoxQuery;

    fn auth_header(tok: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("authorization", format!("Bearer {tok}").parse().unwrap());
        h
    }

    fn seed_hub() -> (Hub, HeaderMap, HeaderMap, HeaderMap) {
        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let db = hub.db();
        db.execute("INSERT INTO users VALUES ('admin','admin','管理员','h','admin',1,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('alice','alice','爱丽丝','h','member',2,NULL)", []).unwrap();
        db.execute("INSERT INTO users VALUES ('bob','bob','小博','h','member',3,NULL)", []).unwrap();
        db.execute(
            "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES ('p_sec','sec','机密项目','private','admin',1,1)",
            [],
        )
        .unwrap();
        db.execute("INSERT INTO hub_project_members VALUES ('p_sec','admin','maintainer',1)", []).unwrap();
        db.execute("INSERT INTO hub_project_members VALUES ('p_sec','alice','developer',1)", []).unwrap();
        let ta = hub.issue_token(&db, "admin", None).unwrap();
        let t1 = hub.issue_token(&db, "alice", None).unwrap();
        let t2 = hub.issue_token(&db, "bob", None).unwrap();
        drop(db);
        (hub, auth_header(&ta), auth_header(&t1), auth_header(&t2))
    }

    #[tokio::test]
    async fn two_tier_kb_isolation_secret_gate_and_revision_history() {
        let (hub, admin_h, alice_h, bob_h) = seed_hub();

        // 1. 团队公共层：仅管理员可写，普通成员写入被 403，全员可读
        let non_admin_write = upsert_entry(
            State(hub.clone()),
            alice_h.clone(),
            Json(UpsertEntryReq {
                scope: "team".into(),
                project_id: None,
                path: "rules/coding.md".into(),
                title: "研发规范".into(),
                category: Some("rule".into()),
                policy: Some("priority".into()),
                tags: vec!["rust".into()],
                content: "# 规范\n禁止硬编码密钥".into(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(non_admin_write.0, StatusCode::FORBIDDEN);

        let team_doc = upsert_entry(
            State(hub.clone()),
            admin_h.clone(),
            Json(UpsertEntryReq {
                scope: "team".into(),
                project_id: None,
                path: "rules/coding.md".into(),
                title: "研发规范".into(),
                category: Some("rule".into()),
                policy: Some("priority".into()),
                tags: vec!["rust".into()],
                content: "# 规范 v1\n禁止硬编码密钥".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(team_doc["entry"]["path"], "@team/rules/coding.md");

        // 2. 项目同步：敏感路径 (.env) 与含疑似密钥正文 100% 拦截，正常文档成功入库并支持版本留痕
        let sync_res = sync_project_kb(
            State(hub.clone()),
            alice_h.clone(),
            Json(SyncKbReq {
                project_id: "p_sec".into(),
                git_commit: Some("abc1234".into()),
                prune_repo_paths: true,
                entries: vec![
                    SyncKbEntryInput {
                        path: "docs/overview.md".into(),
                        title: "机密项目概览".into(),
                        category: Some("architecture".into()),
                        policy: Some("normal".into()),
                        tags: vec!["core".into()],
                        content: "# 机密项目\n核心支付架构".into(),
                    },
                    SyncKbEntryInput {
                        path: ".env.production".into(),
                        title: "环境变量".into(),
                        category: None,
                        policy: None,
                        tags: vec![],
                        content: "DATABASE_URL=postgres://user:pass@host/db".into(),
                    },
                    SyncKbEntryInput {
                        path: "docs/leak.md".into(),
                        title: "误贴密钥".into(),
                        category: None,
                        policy: None,
                        tags: vec![],
                        content: "token: ghp_1234567890abcdef1234567890abcdef".into(),
                    },
                ],
            }),
        )
        .await
        .unwrap();
        assert_eq!(sync_res["report"]["created"], 1);
        assert_eq!(sync_res["report"]["blocked_sensitive"].as_array().unwrap().len(), 2);

        // 再次同步不同内容 -> 产生版本 2 并保留版本 1 历史
        let sync2 = sync_project_kb(
            State(hub.clone()),
            alice_h.clone(),
            Json(SyncKbReq {
                project_id: "p_sec".into(),
                git_commit: Some("def5678".into()),
                prune_repo_paths: false,
                entries: vec![SyncKbEntryInput {
                    path: "docs/overview.md".into(),
                    title: "机密项目概览".into(),
                    category: Some("architecture".into()),
                    policy: Some("normal".into()),
                    tags: vec!["core".into()],
                    content: "# 机密项目 v2\n新增分库分表方案".into(),
                }],
            }),
        )
        .await
        .unwrap();
        assert_eq!(sync2["report"]["updated"], 1);

        // 3. 权限硬隔离：非项目成员 Bob 无法枚举/读取/同步 p_sec 知识库，但能读团队公共层
        let bob_forbid = list_entries(
            State(hub.clone()),
            bob_h.clone(),
            Query(ListKbQuery { scope: Some("project".into()), project_id: Some("p_sec".into()), ..Default::default() }),
        )
        .await
        .unwrap_err();
        assert_eq!(bob_forbid.0, StatusCode::FORBIDDEN);

        let bob_all = list_entries(State(hub.clone()), bob_h, Query(ListKbQuery::default())).await.unwrap();
        let bob_paths: Vec<&str> = bob_all["entries"].as_array().unwrap().iter().map(|e| e["path"].as_str().unwrap()).collect();
        assert_eq!(bob_paths, vec!["@team/rules/coding.md"]);

        // Alice 能读到团队公共层 + 机密项目文档，且能看到历史版本
        let alice_all = list_entries(State(hub.clone()), alice_h.clone(), Query(ListKbQuery::default())).await.unwrap();
        assert_eq!(alice_all["entries"].as_array().unwrap().len(), 2);
        let proj_doc_id = alice_all["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["path"] == "docs/overview.md")
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_string();
        let detail = get_entry(State(hub.clone()), alice_h, Path(proj_doc_id)).await.unwrap();
        assert_eq!(detail["entry"]["version"], 2);
        assert_eq!(detail["revisions"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn capsule_distill_and_feishu_digest_create_project_kb_entries() {
        let (hub, admin_h, alice_h, _bob_h) = seed_hub();

        // 创建并完成一条项目胶囊
        let created = crate::create_capsule(
            State(hub.clone()),
            admin_h.clone(),
            Json(serde_json::from_value(json!({
                "to_user": "alice",
                "project_id": "p_sec",
                "title": "Redis 分布式锁续期失效排查",
                "body": "高并发下 watchdog 未续期导致并发写脏"
            })).unwrap()),
        )
        .await
        .unwrap();
        let cap_id = created["capsule"]["id"].as_str().unwrap().to_string();
        let _ = crate::capsule_status(
            State(hub.clone()),
            alice_h.clone(),
            Path(cap_id.clone()),
            Json(crate::StatusReq { status: "accepted".into(), note: None }),
        )
        .await
        .unwrap();
        let _ = crate::capsule_status(
            State(hub.clone()),
            alice_h.clone(),
            Path(cap_id.clone()),
            Json(crate::StatusReq { status: "done".into(), note: Some("改用 Redisson 看门狗 + Lua 原子解锁".into()) }),
        )
        .await
        .unwrap();

        // 一键沉淀胶囊为项目知识词条
        let distilled = distill_capsule(
            State(hub.clone()),
            alice_h.clone(),
            Path(cap_id),
            Json(DistillCapsuleReq {
                summary: Some("核心根因是解锁未校验 token".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(distilled["entry"]["source_kind"], "capsule");
        assert_eq!(distilled["entry"]["category"], "pitfall");
        assert_eq!(distilled["entry"]["path"], "@capsules/H-1.md");
        assert!(distilled["entry"]["content"].as_str().unwrap().contains("核心根因是解锁未校验 token"));

        // 飞书文档中心沉淀为 @feishu/*.md
        let out = upsert_feishu_kb_digest(
            &hub,
            "p_sec",
            "doxcnSpec01",
            "支付结算需求说明",
            "https://acme.feishu.cn/docx/doxcnSpec01",
            "requirement",
            "## 结算周期\nT+1 凌晨自动对账。",
        )
        .unwrap();
        assert_eq!(out, UpsertOutcome::Created);

        // 重复写入相同内容严格幂等
        let out2 = upsert_feishu_kb_digest(
            &hub,
            "p_sec",
            "doxcnSpec01",
            "支付结算需求说明",
            "https://acme.feishu.cn/docx/doxcnSpec01",
            "requirement",
            "## 结算周期\nT+1 凌晨自动对账。",
        )
        .unwrap();
        assert_eq!(out2, UpsertOutcome::Unchanged);

        let listed = list_entries(
            State(hub.clone()),
            alice_h,
            Query(ListKbQuery { scope: Some("project".into()), project_id: Some("p_sec".into()), ..Default::default() }),
        )
        .await
        .unwrap();
        let _ = BoxQuery::default();
        assert_eq!(listed["entries"].as_array().unwrap().len(), 2);
    }
}
