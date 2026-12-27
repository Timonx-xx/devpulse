//! 可选未推送 Patch 加密临时附件存储与鉴权接口（P3）。
//!
//! 安全红线（`docs/plan-capsule-slim.md`）：
//! - 项目级开关 `hub_projects.allow_unpushed_patch` **默认关闭**；
//! - 仅允许有仓权限的**指定接收人**（禁止待认领池胶囊上传 patch）；
//! - 强制发送方显式确认（`confirmed: true`）、单次 ≤ 64 KiB、有效期 ≤ 24 小时且不超过胶囊有效期；
//! - 服务端二次扫描敏感路径、生成物、路径穿越与密钥明文，命中即拒发（fail-closed）；
//! - 独立加密存储（Encrypt-then-MAC + 按 `attachment_id:capsule_id` 域分离 AAD），
//!   `capsules.context_json` 仅留不具授权能力的引用元数据（`attachment_id` / `base_commit` / `size_bytes` / `sha256` / `expires_at`）；
//! - 下载时复验双方项目权限、收发身份、开关与有效期并校验 SHA-256；
//! - 撤销、过期或转为已推送立即清理密文；群卡、SSE、列表与审计均不含 patch 正文。

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use devpulse_core::capsule::{
    CapsuleContext, CapsulePatchRef, MAX_PATCH_ATTACHMENT_BYTES, MAX_PATCH_TTL_HOURS,
    MAX_POINTER_FILES, detect_secret_in_text, is_generated_or_artifact_path, is_sensitive_path,
    is_valid_commit_sha, sanitize_safe_rel_path,
};
use devpulse_core::ids::{new_id, now_ms};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{ApiError, ApiResult, Hub, bad, projects};

pub const PATCH_ATTACHMENTS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS capsule_patch_attachments (
  id          TEXT PRIMARY KEY,
  capsule_id  TEXT NOT NULL REFERENCES capsules(id) ON DELETE CASCADE,
  project_id  TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  from_user   TEXT NOT NULL,
  to_user     TEXT NOT NULL,
  base_commit TEXT NOT NULL,
  files_json  TEXT NOT NULL,
  size_bytes  INTEGER NOT NULL,
  sha256      TEXT NOT NULL,
  ciphertext  TEXT NOT NULL,
  expires_at  INTEGER NOT NULL,
  revoked_at  INTEGER,
  created_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_patch_att_capsule ON capsule_patch_attachments(capsule_id);
CREATE INDEX IF NOT EXISTS idx_patch_att_expires ON capsule_patch_attachments(expires_at);
"#;

pub fn ensure_patch_migrations(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(PATCH_ATTACHMENTS_SCHEMA)
}

pub fn prune_expired_patches(db: &Connection, now: i64) -> rusqlite::Result<usize> {
    db.execute(
        "DELETE FROM capsule_patch_attachments WHERE expires_at <= ?1 OR revoked_at IS NOT NULL",
        [now],
    )
}

fn patch_aad(attachment_id: &str, capsule_id: &str) -> String {
    format!("devpulse-hub:capsule-patch:{attachment_id}:{capsule_id}")
}

fn project_allows_unpushed_patch(db: &Connection, project_id: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT allow_unpushed_patch FROM hub_projects WHERE id=?1 AND archived_at IS NULL",
        [project_id],
        |r| Ok(r.get::<_, i64>(0)? != 0),
    )
    .optional()
    .map(|v| v.unwrap_or(false))
}

#[derive(Deserialize)]
pub struct UploadPatchReq {
    /// 必须由发送方在逐文件/片段预览后显式确认。
    #[serde(default)]
    pub confirmed: bool,
    pub base_commit: String,
    #[serde(default)]
    pub files: Vec<String>,
    pub patch_text: String,
    #[serde(default)]
    pub ttl_hours: Option<i64>,
}

/// `POST /api/capsules/{id}/patch`：上传经显式确认的未推送 Patch（独立加密存储，胶囊现场仅写入非授权元数据引用）。
pub async fn upload_patch(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(capsule_id): Path<String>,
    Json(req): Json<UploadPatchReq>,
) -> ApiResult {
    if !req.confirmed {
        return Err(bad("未推送 Patch 附件必须经发送方逐文件预览并显式确认（confirmed=true）"));
    }
    let base_commit = req.base_commit.trim().to_string();
    if !is_valid_commit_sha(&base_commit) {
        return Err(bad("缺少有效的基线提交 SHA（base_commit）"));
    }
    let patch_bytes = req.patch_text.as_bytes();
    if patch_bytes.is_empty() {
        return Err(bad("Patch 正文不能为空"));
    }
    if patch_bytes.len() > MAX_PATCH_ATTACHMENT_BYTES {
        return Err(ApiError(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "未推送 Patch 超过上限（{} / {} 字节），请精简或直接推送分支",
                patch_bytes.len(),
                MAX_PATCH_ATTACHMENT_BYTES
            ),
        ));
    }
    if patch_bytes.contains(&0) {
        return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "检测到二进制内容，已拒绝上传 Patch".into()));
    }
    if let Some(secret_kind) = detect_secret_in_text(&req.patch_text) {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("服务端安全扫描命中敏感内容（{secret_kind}），已拒绝上传 Patch"),
        ));
    }

    let mut clean_files = Vec::new();
    for raw in &req.files {
        let Some(safe) = sanitize_safe_rel_path(raw) else {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("检测到非法或越界文件路径 `{raw}`，已拒绝上传"),
            ));
        };
        if is_sensitive_path(&safe) {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("敏感文件 `{safe}` 禁止纳入 Patch 附件"),
            ));
        }
        if is_generated_or_artifact_path(&safe) {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("锁文件或构建生成物 `{safe}` 禁止纳入 Patch 附件"),
            ));
        }
        if !clean_files.contains(&safe) {
            clean_files.push(safe);
        }
    }
    // 同步核对 patch 头中的文件路径，防止调用方伪造 files 清单偷渡敏感文件
    for line in req.patch_text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git a/")
            && let Some((_, b_part)) = rest.split_once(" b/")
        {
            let Some(safe) = sanitize_safe_rel_path(b_part) else {
                return Err(ApiError(StatusCode::UNPROCESSABLE_ENTITY, "Patch 含非法文件路径，已拒绝".into()));
            };
            if is_sensitive_path(&safe) || is_generated_or_artifact_path(&safe) {
                return Err(ApiError(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    format!("Patch 正文包含受限文件 `{safe}`，已拒绝"),
                ));
            }
            if !clean_files.contains(&safe) {
                clean_files.push(safe);
            }
        }
    }
    if clean_files.is_empty() {
        return Err(bad("请至少显式确认 1 个未推送文件"));
    }

    let ttl_hours = req.ttl_hours.unwrap_or(MAX_PATCH_TTL_HOURS).clamp(1, MAX_PATCH_TTL_HOURS);
    let sha256 = hex::encode(Sha256::digest(patch_bytes));
    let att_id = new_id();
    let aad = patch_aad(&att_id, &capsule_id);
    let ciphertext = hub
        .cipher
        .encrypt(&aad, &req.patch_text)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("加密 Patch 附件失败：{e}")))?;

    let (actor_id, project_id, cap_no, patch_ref, now) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let user = hub.auth_db(&tx, &headers)?;
        let row: Option<(i64, String, Option<String>, Option<String>, String, Option<String>, Option<i64>)> = tx
            .query_row(
                "SELECT no, from_user, to_user, project_id, status, context_json, expires_at
                 FROM capsules WHERE id=?1",
                [&capsule_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .optional()?;
        let Some((cap_no, from_user, to_user, project_id, status, context_json, cap_expires_at)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "胶囊不存在".into()));
        };
        if from_user != user.id {
            return Err(ApiError(StatusCode::FORBIDDEN, "仅胶囊发送人可上传未推送 Patch 附件".into()));
        }
        let Some(to_uid) = to_user.filter(|s| !s.trim().is_empty()) else {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "未推送 Patch 附件仅允许定向发给指定接收人，不支持待认领池胶囊".into(),
            ));
        };
        if matches!(status.as_str(), "done" | "declined" | "cancelled") {
            return Err(ApiError(StatusCode::CONFLICT, "已完结或已取消胶囊不允许再附加 Patch".into()));
        }
        let Some(pid) = project_id.filter(|s| !s.trim().is_empty()) else {
            return Err(ApiError(StatusCode::FORBIDDEN, "未绑定团队项目的胶囊不允许上传 Patch 附件".into()));
        };
        if !project_allows_unpushed_patch(&tx, &pid)? {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "该项目未开启「允许未推送 Patch 附件」开关（默认关闭），请直接推送分支或由项目管理员开启".into(),
            ));
        }
        if !projects::can_access_project(&tx, &user.id, &pid)?
            || !projects::can_access_project(&tx, &to_uid, &pid)?
        {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "发送人与指定接收人均须具备该项目访问权限方可传递未推送 Patch".into(),
            ));
        }

        let now = now_ms();
        let mut expires_at = now + ttl_hours * 3_600_000;
        if let Some(cap_exp) = cap_expires_at
            && cap_exp > 0
        {
            if cap_exp <= now {
                return Err(ApiError(StatusCode::GONE, "胶囊已过期，无法附加 Patch".into()));
            }
            expires_at = expires_at.min(cap_exp);
        }

        // 替换旧附件（及时清理旧密文）
        tx.execute("DELETE FROM capsule_patch_attachments WHERE capsule_id=?1", [&capsule_id])?;

        let files_json = serde_json::to_string(&clean_files).unwrap_or_else(|_| "[]".into());
        tx.execute(
            "INSERT INTO capsule_patch_attachments
             (id, capsule_id, project_id, from_user, to_user, base_commit, files_json,
              size_bytes, sha256, ciphertext, expires_at, revoked_at, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,NULL,?12)",
            params![
                att_id,
                capsule_id,
                pid,
                user.id,
                to_uid,
                base_commit,
                files_json,
                patch_bytes.len() as i64,
                sha256,
                ciphertext,
                expires_at,
                now
            ],
        )?;

        let patch_ref = CapsulePatchRef {
            attachment_id: att_id.clone(),
            base_commit: base_commit.clone(),
            file_count: clean_files.len(),
            files: clean_files.into_iter().take(MAX_POINTER_FILES).collect(),
            size_bytes: patch_bytes.len(),
            sha256: sha256.clone(),
            expires_at,
        };

        let mut ctx = context_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<CapsuleContext>(raw).ok())
            .unwrap_or_else(CapsuleContext::new_v2);
        ctx.patch_attachment = Some(patch_ref.clone());
        ctx.sanitize();
        let encoded_ctx = serde_json::to_string(&ctx)
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "更新胶囊现场引用失败".into()))?;
        tx.execute(
            "UPDATE capsules SET context_json=?1, updated_at=?2 WHERE id=?3",
            params![encoded_ctx, now, capsule_id],
        )?;
        tx.commit()?;
        (user.id, pid, cap_no, patch_ref, now)
    };

    // SSE 仅发精简项目信号（严禁携带 patch 正文）
    hub.stream
        .notify_capsule_project(&project_id, Some(format!("#H-{cap_no}")), now, &actor_id);

    Ok(Json(json!({ "ok": true, "patch": patch_ref })))
}

/// `GET /api/capsules/{id}/patch/{att_id}`：按需下载未推送 Patch（复验双方权限、开关、有效期与 SHA-256）。
pub async fn download_patch(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path((capsule_id, att_id)): Path<(String, String)>,
) -> ApiResult {
    let (base_commit, files, size_bytes, sha256, expires_at, ciphertext) = {
        let db = hub.db();
        let user = hub.auth_db(&db, &headers)?;
        let now = now_ms();
        let row: Option<(String, String, String, String, String, i64, String, String, i64, Option<i64>)> = db
            .query_row(
                "SELECT project_id, from_user, to_user, base_commit, files_json, size_bytes,
                        sha256, ciphertext, expires_at, revoked_at
                 FROM capsule_patch_attachments
                 WHERE id=?1 AND capsule_id=?2",
                params![att_id, capsule_id],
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
                    ))
                },
            )
            .optional()?;
        let Some((project_id, from_user, to_user, base_commit, files_json, size_bytes, sha256, ciphertext, expires_at, revoked_at)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "Patch 附件不存在或已被清理".into()));
        };
        if user.id != from_user && user.id != to_user {
            return Err(ApiError(StatusCode::FORBIDDEN, "仅该胶囊的指定接收人或发送人可读取此 Patch 附件".into()));
        }
        if revoked_at.is_some() {
            return Err(ApiError(StatusCode::GONE, "该 Patch 附件已被撤销".into()));
        }
        if expires_at <= now {
            let _ = db.execute("DELETE FROM capsule_patch_attachments WHERE id=?1", [&att_id]);
            return Err(ApiError(StatusCode::GONE, "该 Patch 附件已过期并清理".into()));
        }
        if !project_allows_unpushed_patch(&db, &project_id)? {
            return Err(ApiError(StatusCode::FORBIDDEN, "该项目已关闭未推送 Patch 附件能力".into()));
        }
        if !projects::can_access_project(&db, &from_user, &project_id)?
            || !projects::can_access_project(&db, &to_user, &project_id)?
        {
            return Err(ApiError(StatusCode::FORBIDDEN, "成员项目权限已变更，已禁止读取该 Patch 附件".into()));
        }
        let files: Vec<String> = serde_json::from_str(&files_json).unwrap_or_default();
        (base_commit, files, size_bytes as usize, sha256, expires_at, ciphertext)
    };

    let aad = patch_aad(&att_id, &capsule_id);
    let patch_text = hub
        .cipher
        .decrypt(&aad, &ciphertext)
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "Patch 附件解密失败或已损坏".into()))?;
    let actual_sha = hex::encode(Sha256::digest(patch_text.as_bytes()));
    if !actual_sha.eq_ignore_ascii_case(&sha256) {
        return Err(ApiError(StatusCode::INTERNAL_SERVER_ERROR, "Patch 附件完整性校验失败".into()));
    }

    Ok(Json(json!({
        "attachment_id": att_id,
        "capsule_id": capsule_id,
        "base_commit": base_commit,
        "files": files,
        "size_bytes": size_bytes,
        "sha256": sha256,
        "expires_at": expires_at,
        "patch_text": patch_text,
    })))
}

/// `DELETE /api/capsules/{id}/patch/{att_id}`：撤销或转为已推送后立即删除密文并清除现场引用。
pub async fn revoke_patch(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path((capsule_id, att_id)): Path<(String, String)>,
) -> ApiResult {
    let (actor_id, project_id, cap_no, now) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let user = hub.auth_db(&tx, &headers)?;
        let row: Option<(i64, String, Option<String>, Option<String>)> = tx
            .query_row(
                "SELECT no, from_user, project_id, context_json FROM capsules WHERE id=?1",
                [&capsule_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((cap_no, from_user, project_id, context_json)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "胶囊不存在".into()));
        };
        if user.id != from_user && user.role != "admin" {
            return Err(ApiError(StatusCode::FORBIDDEN, "仅发送人或管理员可撤销 Patch 附件".into()));
        }
        let deleted = tx.execute(
            "DELETE FROM capsule_patch_attachments WHERE id=?1 AND capsule_id=?2",
            params![att_id, capsule_id],
        )?;
        if deleted == 0 {
            return Err(ApiError(StatusCode::NOT_FOUND, "Patch 附件不存在或已撤销".into()));
        }
        let now = now_ms();
        if let Some(raw) = context_json
            && let Ok(mut ctx) = serde_json::from_str::<CapsuleContext>(&raw)
            && ctx.patch_attachment.as_ref().is_some_and(|p| p.attachment_id == att_id)
        {
            ctx.patch_attachment = None;
            if let Ok(encoded) = serde_json::to_string(&ctx) {
                tx.execute(
                    "UPDATE capsules SET context_json=?1, updated_at=?2 WHERE id=?3",
                    params![encoded, now, capsule_id],
                )?;
            }
        }
        tx.commit()?;
        (user.id, project_id, cap_no, now)
    };

    if let Some(pid) = project_id {
        hub.stream
            .notify_capsule_project(&pid, Some(format!("#H-{cap_no}")), now, &actor_id);
    }
    Ok(Json(json!({ "ok": true, "revoked_id": att_id })))
}
