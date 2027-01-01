//! 胶囊加密附件对象存储与存储治理（非 P2P）：
//!
//! - 加密落盘：密文按 `sha256` 去重存入 `<data_dir>/capsule-objects/<h[0..2]>/<h>.enc`（内存测试库退回 `inline_cipher` 列），
//!   采用 `HubSecretCipher::encrypt_bytes`（Encrypt-then-MAC，域分离 AAD）；
//! - 治理配额（管理员可调）：单文件默认 10 MiB、单胶囊默认 30 MiB / 8 个、团队默认 1 GiB、保留期默认 30 天、水位告警默认 80%；
//! - 安全扫描：白名单 MIME + 魔数校验 + 拒绝可执行/SVG/宏/含明文凭据文本 + SHA-256 校验；
//! - 生命周期：胶囊完成/取消/退回/删除/过期连带清理附件记录并回收引用计数为 0 的孤儿对象及残留磁盘文件；
//! - 备份快照集成：<= 256 KiB 小附件可内联密文，> 256 KiB 大附件仅带元数据与哈希，通过 `/api/replica/attachment-blobs/{sha256}` 按需拉取。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use devpulse_core::capsule::{
    CapsuleAttachmentRef, CapsuleContext, MAX_CAPSULE_ATTACHMENTS, is_valid_sha256,
    sanitize_attachment_filename, scan_capsule_attachment,
};
use devpulse_core::ids::{new_id, now_ms};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{ApiError, ApiResult, Hub, audit, bad, load_capsule, projects, require_admin};

pub const DEFAULT_MAX_FILE_BYTES: i64 = 10 * 1024 * 1024; // 10 MiB
pub const DEFAULT_MAX_CAPSULE_BYTES: i64 = 30 * 1024 * 1024; // 30 MiB
pub const DEFAULT_MAX_CAPSULE_FILES: i64 = 8;
pub const DEFAULT_MAX_TEAM_BYTES: i64 = 1024 * 1024 * 1024; // 1 GiB
pub const DEFAULT_RETENTION_DAYS: i64 = 30;
pub const DEFAULT_WARN_PERCENT: i64 = 80;
/// 多端备份快照内联阈值：<= 256 KiB 直接内联密文，超过则仅带元数据+哈希按需拉取，防成员副本膨胀。
pub const SNAPSHOT_ATTACHMENT_INLINE_MAX_BYTES: usize = 256 * 1024;
/// 附件上传路由请求体上限（允许最大 100 MiB 文件经 Base64 编码，具体限额仍由策略强控）。
pub const UPLOAD_ROUTE_BODY_LIMIT: usize = 140 * 1024 * 1024;

pub const ATTACHMENT_STORE_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS capsule_attachment_policy (
  id                INTEGER PRIMARY KEY CHECK (id = 1),
  max_file_bytes    INTEGER NOT NULL DEFAULT 10485760,
  max_capsule_bytes INTEGER NOT NULL DEFAULT 31457280,
  max_capsule_files INTEGER NOT NULL DEFAULT 8,
  max_team_bytes    INTEGER NOT NULL DEFAULT 1073741824,
  retention_days    INTEGER NOT NULL DEFAULT 30,
  warn_percent      INTEGER NOT NULL DEFAULT 80,
  updated_at        INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO capsule_attachment_policy (id) VALUES (1);

CREATE TABLE IF NOT EXISTS capsule_attachment_objects (
  sha256        TEXT PRIMARY KEY,
  cipher_sha256 TEXT NOT NULL,
  size_bytes    INTEGER NOT NULL,
  cipher_bytes  INTEGER NOT NULL,
  rel_path      TEXT NOT NULL,
  inline_cipher BLOB,
  created_at    INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS capsule_attachments (
  id          TEXT PRIMARY KEY,
  capsule_id  TEXT NOT NULL REFERENCES capsules(id) ON DELETE CASCADE,
  project_id  TEXT,
  uploader_id TEXT NOT NULL,
  filename    TEXT NOT NULL,
  mime_type   TEXT NOT NULL,
  size_bytes  INTEGER NOT NULL,
  sha256      TEXT NOT NULL REFERENCES capsule_attachment_objects(sha256),
  width       INTEGER,
  height      INTEGER,
  compressed  INTEGER NOT NULL DEFAULT 0,
  created_at  INTEGER NOT NULL,
  expires_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_cap_att_capsule ON capsule_attachments(capsule_id, created_at ASC);
CREATE INDEX IF NOT EXISTS idx_cap_att_sha ON capsule_attachments(sha256);
CREATE INDEX IF NOT EXISTS idx_cap_att_expires ON capsule_attachments(expires_at);
"#;

pub fn ensure_attachment_migrations(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(ATTACHMENT_STORE_SCHEMA)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoragePolicy {
    pub max_file_bytes: i64,
    pub max_capsule_bytes: i64,
    pub max_capsule_files: i64,
    pub max_team_bytes: i64,
    pub retention_days: i64,
    pub warn_percent: i64,
    pub updated_at: i64,
}

pub fn load_policy(db: &Connection) -> rusqlite::Result<StoragePolicy> {
    db.query_row(
        "SELECT max_file_bytes, max_capsule_bytes, max_capsule_files, max_team_bytes, retention_days, warn_percent, updated_at
         FROM capsule_attachment_policy WHERE id=1",
        [],
        |r| {
            Ok(StoragePolicy {
                max_file_bytes: r.get(0)?,
                max_capsule_bytes: r.get(1)?,
                max_capsule_files: r.get(2)?,
                max_team_bytes: r.get(3)?,
                retention_days: r.get(4)?,
                warn_percent: r.get(5)?,
                updated_at: r.get(6)?,
            })
        },
    )
    .optional()
    .map(|opt| {
        opt.unwrap_or(StoragePolicy {
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_capsule_bytes: DEFAULT_MAX_CAPSULE_BYTES,
            max_capsule_files: DEFAULT_MAX_CAPSULE_FILES,
            max_team_bytes: DEFAULT_MAX_TEAM_BYTES,
            retention_days: DEFAULT_RETENTION_DAYS,
            warn_percent: DEFAULT_WARN_PERCENT,
            updated_at: 0,
        })
    })
}

fn object_aad(sha256: &str) -> String {
    format!("devpulse-hub:capsule-object:{sha256}")
}

fn object_rel_path(sha256: &str) -> String {
    let prefix = &sha256[..2.min(sha256.len())];
    format!("{prefix}/{sha256}.enc")
}

pub(crate) fn write_object_file(objects_dir: &Path, rel_path: &str, data: &[u8]) -> Result<(), String> {
    let dest = objects_dir.join(rel_path);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建附件对象目录失败：{e}"))?;
    }
    let tmp = dest.with_extension(format!("enc.tmp.{}", new_id()));
    std::fs::write(&tmp, data).map_err(|e| format!("写入加密对象失败：{e}"))?;
    std::fs::rename(&tmp, &dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("落盘加密对象失败：{e}")
    })
}

pub(crate) fn read_object_ciphertext(
    db: &Connection,
    objects_dir: Option<&Path>,
    sha256: &str,
) -> Result<(Vec<u8>, String, i64), ApiError> {
    let row: Option<(String, String, i64, Option<Vec<u8>>)> = db
        .query_row(
            "SELECT rel_path, cipher_sha256, size_bytes, inline_cipher FROM capsule_attachment_objects WHERE sha256=?1",
            [sha256],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((rel_path, cipher_sha256, size_bytes, inline_cipher)) = row else {
        return Err(ApiError(StatusCode::NOT_FOUND, "附件加密对象不存在或已被清理".into()));
    };
    let bytes = if let Some(dir) = objects_dir {
        let full = dir.join(&rel_path);
        match std::fs::read(&full) {
            Ok(b) => b,
            Err(_) => inline_cipher.ok_or_else(|| {
                ApiError(StatusCode::NOT_FOUND, "附件密文文件缺失，可能已被磁盘清理".into())
            })?,
        }
    } else {
        inline_cipher.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "附件密文不可用".into()))?
    };
    Ok((bytes, cipher_sha256, size_bytes))
}

fn human_bytes(b: i64) -> String {
    if b >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", b as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if b >= 1024 * 1024 {
        format!("{:.1} MiB", b as f64 / (1024.0 * 1024.0))
    } else if b >= 1024 {
        format!("{:.1} KiB", b as f64 / 1024.0)
    } else {
        format!("{b} B")
    }
}

/// 将 `capsule_attachments` 表中该胶囊的附件清单同步写回 `capsules.context_json`，保持前后端单一事实源。
pub fn sync_capsule_context_attachments(db: &Connection, capsule_id: &str) -> rusqlite::Result<Vec<CapsuleAttachmentRef>> {
    let mut stmt = db.prepare(
        "SELECT id, filename, mime_type, size_bytes, sha256, width, height, compressed, created_at, expires_at
         FROM capsule_attachments WHERE capsule_id=?1 ORDER BY created_at ASC",
    )?;
    let refs: Vec<CapsuleAttachmentRef> = stmt
        .query_map([capsule_id], |r| {
            Ok(CapsuleAttachmentRef {
                id: r.get(0)?,
                filename: r.get(1)?,
                mime_type: r.get(2)?,
                size_bytes: r.get::<_, i64>(3)?.max(0) as usize,
                sha256: r.get(4)?,
                width: r.get::<_, Option<i64>>(5)?.and_then(|v| u32::try_from(v).ok()),
                height: r.get::<_, Option<i64>>(6)?.and_then(|v| u32::try_from(v).ok()),
                compressed: r.get::<_, i64>(7)? != 0,
                created_at: r.get(8)?,
                expires_at: Some(r.get(9)?),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let existing_ctx: Option<Option<String>> = db
        .query_row("SELECT context_json FROM capsules WHERE id=?1", [capsule_id], |r| r.get(0))
        .optional()?;
    if let Some(ctx_opt) = existing_ctx {
        let mut ctx: CapsuleContext = ctx_opt
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_else(CapsuleContext::new_v2);
        ctx.attachments = refs.clone();
        if let Ok(raw) = serde_json::to_string(&ctx) {
            let _ = db.execute("UPDATE capsules SET context_json=?1 WHERE id=?2", params![raw, capsule_id]);
        }
    }
    Ok(refs)
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct GcReport {
    pub removed_attachments: usize,
    pub removed_objects: usize,
    pub removed_disk_files: usize,
    pub freed_bytes: i64,
}

/// 清理指定胶囊的全部附件并回收孤儿密文对象（用于胶囊完成/删除/退回/取消或管理员手动清理）。
pub fn cleanup_capsule_attachments(
    db: &Connection,
    objects_dir: Option<&Path>,
    capsule_id: &str,
) -> rusqlite::Result<GcReport> {
    let removed_attachments = db.execute("DELETE FROM capsule_attachments WHERE capsule_id=?1", [capsule_id])?;
    let _ = sync_capsule_context_attachments(db, capsule_id);
    let mut report = collect_orphan_objects(db, objects_dir)?;
    report.removed_attachments = removed_attachments;
    Ok(report)
}

/// 定期与手动 GC：清理过期附件、已终态胶囊残留附件，以及引用计数为 0 的孤儿密文对象与磁盘孤儿文件。
pub fn prune_expired_and_orphans(
    db: &Connection,
    objects_dir: Option<&Path>,
    now: i64,
) -> rusqlite::Result<GcReport> {
    // 找出所有将被清理附件的胶囊 ID，以便同步刷新其 context_json
    let affected_capsules: Vec<String> = {
        let mut st = db.prepare(
            "SELECT DISTINCT a.capsule_id FROM capsule_attachments a
             LEFT JOIN capsules c ON c.id = a.capsule_id
             WHERE a.expires_at <= ?1
                OR c.id IS NULL
                OR c.status IN ('done','declined','cancelled')
                OR (c.expires_at IS NOT NULL AND c.expires_at > 0 AND c.expires_at <= ?1)",
        )?;
        st.query_map([now], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };

    let removed_attachments = db.execute(
        "DELETE FROM capsule_attachments
         WHERE expires_at <= ?1
            OR capsule_id NOT IN (SELECT id FROM capsules)
            OR capsule_id IN (
                SELECT id FROM capsules
                WHERE status IN ('done','declined','cancelled')
                   OR (expires_at IS NOT NULL AND expires_at > 0 AND expires_at <= ?1)
            )",
        [now],
    )?;

    for cid in affected_capsules {
        let _ = sync_capsule_context_attachments(db, &cid);
    }

    let mut report = collect_orphan_objects(db, objects_dir)?;
    report.removed_attachments = removed_attachments;
    Ok(report)
}

fn collect_orphan_objects(db: &Connection, objects_dir: Option<&Path>) -> rusqlite::Result<GcReport> {
    let orphans: Vec<(String, String, i64)> = {
        let mut st = db.prepare(
            "SELECT o.sha256, o.rel_path, o.cipher_bytes
             FROM capsule_attachment_objects o
             WHERE NOT EXISTS (SELECT 1 FROM capsule_attachments a WHERE a.sha256 = o.sha256)",
        )?;
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut report = GcReport::default();
    for (sha256, rel_path, cipher_bytes) in orphans {
        db.execute("DELETE FROM capsule_attachment_objects WHERE sha256=?1", [&sha256])?;
        report.removed_objects += 1;
        report.freed_bytes += cipher_bytes;
        if let Some(dir) = objects_dir {
            let full = dir.join(&rel_path);
            if full.exists() && std::fs::remove_file(&full).is_ok() {
                report.removed_disk_files += 1;
            }
        }
    }

    // 扫描磁盘目录中数据库已无登记的残留 .enc 孤儿文件
    if let Some(dir) = objects_dir
        && dir.is_dir()
    {
        let known: HashSet<String> = {
            let mut st = db.prepare("SELECT rel_path FROM capsule_attachment_objects")?;
            st.query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<HashSet<_>>>()?
        };
        if let Ok(buckets) = std::fs::read_dir(dir) {
            for bucket in buckets.flatten() {
                let bpath = bucket.path();
                if !bpath.is_dir() {
                    continue;
                }
                let bname = bucket.file_name().to_string_lossy().to_string();
                if let Ok(files) = std::fs::read_dir(&bpath) {
                    for entry in files.flatten() {
                        let fname = entry.file_name().to_string_lossy().to_string();
                        if !fname.ends_with(".enc") {
                            continue;
                        }
                        let rel = format!("{bname}/{fname}");
                        if !known.contains(&rel) {
                            let sz = entry.metadata().map(|m| m.len() as i64).unwrap_or(0);
                            if std::fs::remove_file(entry.path()).is_ok() {
                                report.removed_disk_files += 1;
                                report.freed_bytes += sz;
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(report)
}

#[derive(Deserialize)]
pub struct UploadAttachmentReq {
    pub filename: String,
    #[serde(default)]
    pub mime_type: String,
    pub data_b64: String,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub compressed: bool,
}

/// `POST /api/capsules/{id}/attachments`：加密上传附件（去重、安全扫描、配额校验）。
pub async fn upload_attachment(
    State(hub): State<Hub>,
    headers: HeaderMap,
    AxumPath(capsule_id): AxumPath<String>,
    Json(req): Json<UploadAttachmentReq>,
) -> ApiResult {
    let plain_bytes = B64
        .decode(req.data_b64.trim())
        .map_err(|_| bad("附件内容 Base64 编码无效"))?;

    store_upload(hub,headers,capsule_id,req,&plain_bytes)
}

/// Receive octets with bounded buffering. Authentication and quota limit precede body collection.
pub async fn upload_binary(State(hub):State<Hub>,headers:HeaderMap,AxumPath(id):AxumPath<String>,body:axum::body::Body)->ApiResult{
    let _=hub.auth(&headers)?;
    let limit=load_policy(&hub.read_db())?.max_file_bytes.clamp(1,100*1024*1024) as usize;
    let encoded=headers.get("x-miaomo-attachment").and_then(|s|s.to_str().ok()).filter(|s|s.len()<=8192).ok_or_else(||bad("缺少附件信息"))?;
    let meta=B64.decode(encoded).map_err(|_|bad("附件信息编码无效"))?;
    let req:UploadAttachmentReq=serde_json::from_slice(&meta).map_err(|_|bad("附件信息无效"))?;
    let bytes=axum::body::to_bytes(body,limit).await.map_err(|_|ApiError(StatusCode::PAYLOAD_TOO_LARGE,"附件超出项目限制或传输中断".into()))?;
    store_upload(hub,headers,id,req,&bytes)
}

fn store_upload(hub:Hub,headers:HeaderMap,capsule_id:String,req:UploadAttachmentReq,plain_bytes:&[u8])->ApiResult{
    let safe_name = sanitize_attachment_filename(&req.filename)
        .ok_or_else(|| bad("附件文件名无效，请检查后重试"))?;
    let canonical_mime = scan_capsule_attachment(&safe_name, &req.mime_type, plain_bytes)
        .map_err(|msg| ApiError(StatusCode::UNPROCESSABLE_ENTITY, msg))?;

    let actual_sha = hex::encode(Sha256::digest(plain_bytes));
    if let Some(expected) = req.sha256.as_deref().map(str::trim).filter(|s| !s.is_empty())
        && !expected.eq_ignore_ascii_case(&actual_sha)
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("附件内容哈希校验失败（期望 {expected}，实际 {actual_sha}）"),
        ));
    }
    let size_bytes = plain_bytes.len() as i64;

    let (att_ref, deduplicated, project_id, actor_id, cap_no) = {
        let mut conn = hub.db();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let user = hub.auth_db(&tx, &headers)?;
        let policy = load_policy(&tx)?;

        if size_bytes > policy.max_file_bytes {
            return Err(ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "单个附件 {} 超过上限 {}，请改用外部链接、开启图片压缩或拆分文件后重试",
                    human_bytes(size_bytes),
                    human_bytes(policy.max_file_bytes)
                ),
            ));
        }

        let row: Option<(i64, String, Option<String>, String, Option<i64>)> = tx
            .query_row(
                "SELECT no, from_user, project_id, status, expires_at FROM capsules WHERE id=?1",
                [&capsule_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        let Some((cap_no, from_user, project_id, status, cap_expires_at)) = row else {
            return Err(ApiError(StatusCode::NOT_FOUND, "胶囊不存在".into()));
        };
        if from_user != user.id && user.role != "admin" {
            return Err(ApiError(StatusCode::FORBIDDEN, "仅胶囊发起人或管理员可上传附件".into()));
        }
        if matches!(status.as_str(), "done" | "declined" | "cancelled") {
            return Err(ApiError(StatusCode::CONFLICT, "已完结或已取消的胶囊不能继续上传附件".into()));
        }
        if let Some(ref pid) = project_id
            && !projects::can_access_project(&tx, &user.id, pid)?
        {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权访问该团队项目".into()));
        }

        // 单胶囊数量与体积配额校验
        let (cap_cnt, cap_bytes): (i64, i64) = tx.query_row(
            "SELECT COUNT(*), COALESCE(SUM(size_bytes), 0) FROM capsule_attachments WHERE capsule_id=?1",
            [&capsule_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let max_files = policy.max_capsule_files.min(MAX_CAPSULE_ATTACHMENTS as i64);
        if cap_cnt >= max_files {
            return Err(ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("单胶囊附件数已达上限（{max_files} 个），请删除旧附件、拆分胶囊或改用外部链接"),
            ));
        }
        if cap_bytes + size_bytes > policy.max_capsule_bytes {
            return Err(ApiError(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "单胶囊附件总量将达 {}，超过上限 {}，请开启图片压缩、拆分或改用外部链接",
                    human_bytes(cap_bytes + size_bytes),
                    human_bytes(policy.max_capsule_bytes)
                ),
            ));
        }

        let now = now_ms();
        let mut expires_at = now + policy.retention_days.max(1) * 86_400_000;
        if let Some(cap_exp) = cap_expires_at
            && cap_exp > 0
        {
            if cap_exp <= now {
                return Err(ApiError(StatusCode::GONE, "胶囊已过期，无法上传附件".into()));
            }
            expires_at = expires_at.min(cap_exp);
        }

        // 内容哈希去重：相同密文对象已存在则 0 额外磁盘开销
        let existing_obj: Option<i64> = tx
            .query_row(
                "SELECT cipher_bytes FROM capsule_attachment_objects WHERE sha256=?1",
                [&actual_sha],
                |r| r.get(0),
            )
            .optional()?;
        let deduplicated = existing_obj.is_some();

        if !deduplicated {
            let team_used: i64 = tx.query_row(
                "SELECT COALESCE(SUM(size_bytes), 0) FROM capsule_attachment_objects",
                [],
                |r| r.get(0),
            )?;
            if team_used + size_bytes > policy.max_team_bytes {
                return Err(ApiError(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!(
                        "团队附件总配额不足（已用 {} / 上限 {}），请联系管理员在存储治理面板清理旧附件或改用外部链接",
                        human_bytes(team_used),
                        human_bytes(policy.max_team_bytes)
                    ),
                ));
            }
            let aad = object_aad(&actual_sha);
            let cipher_bytes_vec = hub
                .cipher
                .encrypt_bytes(&aad, plain_bytes)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("加密附件失败：{e}")))?;
            let cipher_sha256 = hex::encode(Sha256::digest(&cipher_bytes_vec));
            let cipher_len = cipher_bytes_vec.len() as i64;
            let rel_path = object_rel_path(&actual_sha);

            let inline_blob: Option<&[u8]> = if let Some(dir) = hub.objects_dir.as_deref() {
                write_object_file(dir, &rel_path, &cipher_bytes_vec)
                    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                None
            } else {
                Some(cipher_bytes_vec.as_slice())
            };

            tx.execute(
                "INSERT INTO capsule_attachment_objects (sha256, cipher_sha256, size_bytes, cipher_bytes, rel_path, inline_cipher, created_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![actual_sha, cipher_sha256, size_bytes, cipher_len, rel_path, inline_blob, now],
            )?;
        }

        let att_id = new_id();
        tx.execute(
            "INSERT INTO capsule_attachments
             (id, capsule_id, project_id, uploader_id, filename, mime_type, size_bytes, sha256, width, height, compressed, created_at, expires_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![
                att_id,
                capsule_id,
                project_id,
                user.id,
                safe_name,
                canonical_mime,
                size_bytes,
                actual_sha,
                req.width.map(i64::from),
                req.height.map(i64::from),
                if req.compressed { 1i64 } else { 0i64 },
                now,
                expires_at,
            ],
        )?;
        let _ = sync_capsule_context_attachments(&tx, &capsule_id)?;
        tx.execute("UPDATE capsules SET updated_at=?1 WHERE id=?2", params![now, capsule_id])?;
        tx.commit()?;

        let att_ref = CapsuleAttachmentRef {
            id: att_id,
            filename: safe_name,
            mime_type: canonical_mime,
            size_bytes: size_bytes as usize,
            sha256: actual_sha,
            width: req.width,
            height: req.height,
            compressed: req.compressed,
            created_at: now,
            expires_at: Some(expires_at),
        };
        (att_ref, deduplicated, project_id, user.id, cap_no)
    };

    if let Some(pid) = project_id {
        hub.stream.notify_capsule_project(&pid, Some(format!("#H-{cap_no}")), now_ms(), &actor_id);
    }

    Ok(Json(json!({
        "ok": true,
        "deduplicated": deduplicated,
        "attachment": att_ref,
    })))
}

/// `GET /api/capsules/{id}/attachments/{att_id}`：鉴权解密并验证内容哈希，返回明文 Base64 供桌面端本地缓存。
pub async fn download_attachment(
    State(hub): State<Hub>,
    headers: HeaderMap,
    AxumPath((capsule_id, att_id)): AxumPath<(String, String)>,
) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    // 复验当前成员对该胶囊的读取权限
    let _cap = load_capsule(&db, &capsule_id, &user)?;

    let row: Option<(String, String, i64, String, i64)> = db
        .query_row(
            "SELECT filename, mime_type, size_bytes, sha256, expires_at
             FROM capsule_attachments WHERE id=?1 AND capsule_id=?2",
            params![att_id, capsule_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((filename, mime_type, size_bytes, sha256, expires_at)) = row else {
        return Err(ApiError(StatusCode::NOT_FOUND, "附件不存在或已被清理".into()));
    };
    if expires_at <= now_ms() {
        return Err(ApiError(StatusCode::GONE, "附件已超过保留期并失效".into()));
    }

    let (cipher_bytes, _cipher_sha, _obj_size) =
        read_object_ciphertext(&db, hub.objects_dir.as_deref(), &sha256)?;
    let plain = hub
        .cipher
        .decrypt_bytes(&object_aad(&sha256), &cipher_bytes)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("解密附件失败：{e}")))?;

    let actual_sha = hex::encode(Sha256::digest(&plain));
    if actual_sha != sha256 {
        return Err(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "附件解密后内容哈希校验失败，文件可能已损坏".into(),
        ));
    }

    Ok(Json(json!({
        "id": att_id,
        "capsule_id": capsule_id,
        "filename": filename,
        "mime_type": mime_type,
        "size_bytes": size_bytes,
        "sha256": sha256,
        "data_b64": B64.encode(&plain),
    })))
}

/// `DELETE /api/capsules/{id}/attachments/{att_id}`：发起人或管理员删除单条附件并回收孤儿密文。
pub async fn delete_attachment(
    State(hub): State<Hub>,
    headers: HeaderMap,
    AxumPath((capsule_id, att_id)): AxumPath<(String, String)>,
) -> ApiResult {
    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let user = hub.auth_db(&tx, &headers)?;
    let row: Option<(String, Option<String>, String)> = tx
        .query_row(
            "SELECT c.from_user, c.project_id, a.filename
             FROM capsule_attachments a JOIN capsules c ON c.id = a.capsule_id
             WHERE a.id=?1 AND a.capsule_id=?2",
            params![att_id, capsule_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((from_user, project_id, filename)) = row else {
        return Err(ApiError(StatusCode::NOT_FOUND, "附件不存在".into()));
    };
    if from_user != user.id && user.role != "admin" {
        return Err(ApiError(StatusCode::FORBIDDEN, "仅发起人或管理员可删除附件".into()));
    }
    tx.execute("DELETE FROM capsule_attachments WHERE id=?1 AND capsule_id=?2", params![att_id, capsule_id])?;
    let _ = sync_capsule_context_attachments(&tx, &capsule_id)?;
    let gc = collect_orphan_objects(&tx, hub.objects_dir.as_deref())?;
    let _ = audit::log(
        &tx,
        &user,
        "capsule_storage.delete_attachment",
        ("capsule_attachment", &att_id),
        project_id.as_deref(),
        json!({ "capsule_id": capsule_id, "filename": filename, "freed_bytes": gc.freed_bytes }),
    );
    tx.commit()?;
    Ok(Json(json!({ "ok": true, "gc": gc })))
}

/// `GET /api/capsule-storage/policy`：成员读取当前配额策略与已用情况（用于上传前校验与提示）。
pub async fn get_public_policy(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    let _user = hub.auth_db(&db, &headers)?;
    let policy = load_policy(&db)?;
    let used_bytes: i64 = db.query_row(
        "SELECT COALESCE(SUM(size_bytes), 0) FROM capsule_attachment_objects",
        [],
        |r| r.get(0),
    )?;
    Ok(Json(json!({
        "policy": policy,
        "used_bytes": used_bytes,
    })))
}

/// `GET /api/admin/storage`：管理员存储治理面板（总去重用量、水位告警、按胶囊用量排行与当前策略）。
pub async fn admin_storage_overview(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    require_admin(&user)?;
    let policy = load_policy(&db)?;

    let (object_count, used_bytes, cipher_bytes): (i64, i64, i64) = db.query_row(
        "SELECT COUNT(*), COALESCE(SUM(size_bytes), 0), COALESCE(SUM(cipher_bytes), 0) FROM capsule_attachment_objects",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let (attachment_count, logical_bytes): (i64, i64) = db.query_row(
        "SELECT COUNT(*), COALESCE(SUM(size_bytes), 0) FROM capsule_attachments",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let orphan_objects: i64 = db.query_row(
        "SELECT COUNT(*) FROM capsule_attachment_objects o
         WHERE NOT EXISTS (SELECT 1 FROM capsule_attachments a WHERE a.sha256 = o.sha256)",
        [],
        |r| r.get(0),
    )?;
    let dedup_saved_bytes = (logical_bytes - used_bytes).max(0);
    let usage_percent = if policy.max_team_bytes > 0 {
        ((used_bytes as f64 / policy.max_team_bytes as f64) * 1000.0).round() / 10.0
    } else {
        0.0
    };
    let warning_triggered = usage_percent >= policy.warn_percent as f64;

    let mut stmt = db.prepare(
        "SELECT a.capsule_id, c.no, c.title, c.status, COALESCE(hp.name, ''), COUNT(a.id), COALESCE(SUM(a.size_bytes), 0), c.updated_at
         FROM capsule_attachments a
         JOIN capsules c ON c.id = a.capsule_id
         LEFT JOIN hub_projects hp ON hp.id = c.project_id
         GROUP BY a.capsule_id
         ORDER BY SUM(a.size_bytes) DESC, COUNT(a.id) DESC
         LIMIT 20",
    )?;
    let top_capsules: Vec<Value> = stmt
        .query_map([], |r| {
            Ok(json!({
                "capsule_id": r.get::<_, String>(0)?,
                "no": r.get::<_, i64>(1)?,
                "title": r.get::<_, String>(2)?,
                "status": r.get::<_, String>(3)?,
                "project_name": r.get::<_, String>(4)?,
                "attachment_count": r.get::<_, i64>(5)?,
                "total_bytes": r.get::<_, i64>(6)?,
                "updated_at": r.get::<_, i64>(7)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    Ok(Json(json!({
        "policy": policy,
        "usage": {
            "used_bytes": used_bytes,
            "cipher_bytes": cipher_bytes,
            "logical_bytes": logical_bytes,
            "dedup_saved_bytes": dedup_saved_bytes,
            "object_count": object_count,
            "attachment_count": attachment_count,
            "orphan_objects": orphan_objects,
            "usage_percent": usage_percent,
            "warning_triggered": warning_triggered,
        },
        "top_capsules": top_capsules,
        "snapshot_inline_limit_bytes": SNAPSHOT_ATTACHMENT_INLINE_MAX_BYTES,
    })))
}

#[derive(Deserialize)]
pub struct UpdatePolicyReq {
    pub max_file_bytes: Option<i64>,
    pub max_capsule_bytes: Option<i64>,
    pub max_capsule_files: Option<i64>,
    pub max_team_bytes: Option<i64>,
    pub retention_days: Option<i64>,
    pub warn_percent: Option<i64>,
}

/// `PUT /api/admin/storage/policy`：管理员调整附件存储配额、保留期与水位告警阈值（进审计）。
pub async fn admin_update_policy(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<UpdatePolicyReq>,
) -> ApiResult {
    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let user = hub.auth_db(&tx, &headers)?;
    require_admin(&user)?;
    let cur = load_policy(&tx)?;

    let max_file_bytes = req
        .max_file_bytes
        .unwrap_or(cur.max_file_bytes)
        .clamp(1024 * 1024, 100 * 1024 * 1024);
    let max_capsule_bytes = req
        .max_capsule_bytes
        .unwrap_or(cur.max_capsule_bytes)
        .clamp(max_file_bytes, 500 * 1024 * 1024);
    let max_capsule_files = req
        .max_capsule_files
        .unwrap_or(cur.max_capsule_files)
        .clamp(1, MAX_CAPSULE_ATTACHMENTS as i64);
    let max_team_bytes = req
        .max_team_bytes
        .unwrap_or(cur.max_team_bytes)
        .clamp(max_capsule_bytes.max(50 * 1024 * 1024), 100 * 1024 * 1024 * 1024);
    let retention_days = req.retention_days.unwrap_or(cur.retention_days).clamp(1, 365);
    let warn_percent = req.warn_percent.unwrap_or(cur.warn_percent).clamp(50, 95);
    let now = now_ms();

    tx.execute(
        "UPDATE capsule_attachment_policy
         SET max_file_bytes=?1, max_capsule_bytes=?2, max_capsule_files=?3,
             max_team_bytes=?4, retention_days=?5, warn_percent=?6, updated_at=?7
         WHERE id=1",
        params![
            max_file_bytes,
            max_capsule_bytes,
            max_capsule_files,
            max_team_bytes,
            retention_days,
            warn_percent,
            now
        ],
    )?;
    let updated = load_policy(&tx)?;
    let _ = audit::log(
        &tx,
        &user,
        "capsule_storage.policy_updated",
        ("capsule_storage", "policy"),
        None,
        json!({
            "max_file_bytes": updated.max_file_bytes,
            "max_capsule_bytes": updated.max_capsule_bytes,
            "max_capsule_files": updated.max_capsule_files,
            "max_team_bytes": updated.max_team_bytes,
            "retention_days": updated.retention_days,
            "warn_percent": updated.warn_percent,
        }),
    );
    tx.commit()?;
    Ok(Json(json!({ "ok": true, "policy": updated })))
}

#[derive(Deserialize, Default)]
pub struct AdminGcReq {
    #[serde(default)]
    pub capsule_id: Option<String>,
}

/// `POST /api/admin/storage/gc`：管理员触发过期/孤儿清理或指定胶囊附件清理（全部写审计日志）。
pub async fn admin_run_gc(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<AdminGcReq>,
) -> ApiResult {
    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let user = hub.auth_db(&tx, &headers)?;
    require_admin(&user)?;

    let (action, target_id, report) = if let Some(cid) = req.capsule_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let rep = cleanup_capsule_attachments(&tx, hub.objects_dir.as_deref(), cid)?;
        ("capsule_storage.purge_capsule", cid.to_string(), rep)
    } else {
        let rep = prune_expired_and_orphans(&tx, hub.objects_dir.as_deref(), now_ms())?;
        ("capsule_storage.gc", "global".to_string(), rep)
    };

    let _ = audit::log(
        &tx,
        &user,
        action,
        ("capsule_storage", &target_id),
        None,
        json!({
            "removed_attachments": report.removed_attachments,
            "removed_objects": report.removed_objects,
            "removed_disk_files": report.removed_disk_files,
            "freed_bytes": report.freed_bytes,
        }),
    );
    tx.commit()?;
    Ok(Json(json!({ "ok": true, "report": report })))
}

/// 供 `replica.rs` 快照导出调用：列出指定胶囊集合的附件元数据，小附件（<= 256 KiB）内联密文，大附件仅带哈希按需拉取。
pub fn export_snapshot_attachments(
    db: &Connection,
    objects_dir: Option<&Path>,
    capsule_ids: &HashSet<String>,
) -> rusqlite::Result<Vec<Value>> {
    if capsule_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut st = db.prepare(
        "SELECT a.id, a.capsule_id, a.filename, a.mime_type, a.size_bytes, a.sha256,
                a.width, a.height, a.compressed, a.created_at, a.expires_at,
                o.cipher_sha256, o.cipher_bytes, o.rel_path, o.inline_cipher
         FROM capsule_attachments a
         JOIN capsule_attachment_objects o ON o.sha256 = a.sha256
         ORDER BY a.created_at ASC",
    )?;
    let mut out = Vec::new();
    for row in st.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, Option<i64>>(6)?,
            r.get::<_, Option<i64>>(7)?,
            r.get::<_, i64>(8)? != 0,
            r.get::<_, i64>(9)?,
            r.get::<_, i64>(10)?,
            r.get::<_, String>(11)?,
            r.get::<_, i64>(12)?,
            r.get::<_, String>(13)?,
            r.get::<_, Option<Vec<u8>>>(14)?,
        ))
    })? {
        let (id, cid, filename, mime, size_bytes, sha256, width, height, compressed, created_at, expires_at, cipher_sha256, cipher_bytes, rel_path, inline_cipher) = row?;
        if !capsule_ids.contains(&cid) {
            continue;
        }
        let inline_cipher_b64 = if (cipher_bytes as usize) <= SNAPSHOT_ATTACHMENT_INLINE_MAX_BYTES {
            let raw = if let Some(dir) = objects_dir {
                std::fs::read(dir.join(&rel_path)).ok().or(inline_cipher)
            } else {
                inline_cipher
            };
            raw.map(|b| B64.encode(b))
        } else {
            None
        };
        let fetch_on_demand = inline_cipher_b64.is_none();
        out.push(json!({
            "id": id,
            "capsule_id": cid,
            "filename": filename,
            "mime_type": mime,
            "size_bytes": size_bytes,
            "sha256": sha256,
            "cipher_sha256": cipher_sha256,
            "cipher_bytes": cipher_bytes,
            "width": width,
            "height": height,
            "compressed": compressed,
            "created_at": created_at,
            "expires_at": expires_at,
            "fetch_on_demand": fetch_on_demand,
            "inline_cipher_b64": inline_cipher_b64,
        }));
    }
    Ok(out)
}

/// `GET /api/replica/attachment-blobs/{sha256}`：多端备份快照对大附件按需拉取原始密文（防成员本地副本膨胀）。
pub async fn download_replica_attachment_blob(
    State(hub): State<Hub>,
    headers: HeaderMap,
    AxumPath(sha256): AxumPath<String>,
) -> ApiResult {
    let clean_sha = sha256.trim().to_ascii_lowercase();
    if !is_valid_sha256(&clean_sha) {
        return Err(bad("无效的附件哈希值"));
    }
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;

    // 鉴权：管理员或对引用该对象的至少一个胶囊具备访问权限的成员
    if user.role != "admin" {
        let cap_ids: Vec<String> = {
            let mut st = db.prepare("SELECT DISTINCT capsule_id FROM capsule_attachments WHERE sha256=?1")?;
            st.query_map([&clean_sha], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut allowed = false;
        for cid in cap_ids {
            if load_capsule(&db, &cid, &user).is_ok() {
                allowed = true;
                break;
            }
        }
        if !allowed {
            return Err(ApiError(StatusCode::FORBIDDEN, "无权拉取该附件密文对象".into()));
        }
    }

    let (cipher_bytes, cipher_sha256, size_bytes) =
        read_object_ciphertext(&db, hub.objects_dir.as_deref(), &clean_sha)?;
    Ok(Json(json!({
        "sha256": clean_sha,
        "cipher_sha256": cipher_sha256,
        "size_bytes": size_bytes,
        "cipher_bytes": cipher_bytes.len(),
        "ciphertext_b64": B64.encode(&cipher_bytes),
    })))
}

/// 辅助：从数据库路径派生对象目录（`:memory:` 返回 `None`）。
pub fn objects_dir_for_db(db_path: &Path) -> Option<PathBuf> {
    let raw = db_path.to_string_lossy();
    if raw.is_empty() || raw == ":memory:" {
        return None;
    }
    Some(db_path.parent().unwrap_or_else(|| Path::new(".")).join("capsule-objects"))
}

/// 从已打开的 SQLite 连接解析 `main` 数据库文件路径，自动定位对象目录（`:memory:` 返回 `None`）。
pub fn objects_dir_for_conn(db: &Connection) -> Option<PathBuf> {
    let mut st = db.prepare("PRAGMA database_list").ok()?;
    let rows = st
        .query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
        .ok()?;
    for row in rows.flatten() {
        if row.0 == "main" && !row.1.is_empty() {
            return objects_dir_for_db(Path::new(&row.1));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StatusReq, capsule_status, delete_capsule, sha};

    fn sample_png(extra: &[u8]) -> Vec<u8> {
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        out.extend_from_slice(extra);
        out
    }

    fn seed_admin_and_capsules(hub: &Hub) -> (HeaderMap, String, String, String) {
        let now = now_ms();
        let uid = "u-admin".to_string();
        let tok = "dph_test_admin_token_123456";
        let pid = "proj-1".to_string();
        let cid1 = "cap-1".to_string();
        let cid2 = "cap-2".to_string();
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO users(id,username,display_name,password_hash,role,created_at) VALUES (?1,'admin','管理员','x','admin',?2)",
                params![uid, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO tokens(token_hash,user_id,created_at,last_seen) VALUES (?1,?2,?3,?3)",
                params![sha(tok), uid, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at) VALUES (?1,'demo','Demo','team',?2,?3,?3)",
                params![pid, uid, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO hub_project_members(project_id,user_id,project_role,added_at) VALUES (?1,?2,'maintainer',?3)",
                params![pid, uid, now],
            )
            .unwrap();
            for (cid, no, title) in [(&cid1, 1i64, "缺陷：截图上传测试 1"), (&cid2, 2i64, "缺陷：截图上传测试 2")] {
                db.execute(
                    "INSERT INTO capsules(id,no,from_user,to_user,title,body,project_id,status,created_at,updated_at,category) VALUES (?1,?2,?3,NULL,?4,'',?5,'pool',?6,?6,'bug')",
                    params![cid, no, uid, title, pid, now],
                )
                .unwrap();
            }
        }
        let mut hdr = HeaderMap::new();
        hdr.insert("authorization", format!("Bearer {tok}").parse().unwrap());
        (hdr, uid, cid1, cid2)
    }

    #[tokio::test]
    async fn encrypted_upload_dedup_scan_quota_lifecycle_gc_and_snapshot_split() {
        let test_dir = std::env::temp_dir().join(format!("devpulse-att-test-{}", new_id()));
        std::fs::create_dir_all(&test_dir).unwrap();
        let db_path = test_dir.join("hub.db");
        let hub = Hub::open(&db_path).unwrap();
        let (hdr, uid, cid1, cid2) = seed_admin_and_capsules(&hub);

        // 1. 安全扫描拒绝可执行文件、SVG 与含密钥日志
        let elf_res = upload_attachment(
            State(hub.clone()),
            hdr.clone(),
            AxumPath(cid1.clone()),
            Json(UploadAttachmentReq {
                filename: "bad.png".into(),
                mime_type: "image/png".into(),
                data_b64: B64.encode(b"\x7fELF\x02\x01\x01\x00"),
                sha256: None,
                width: None,
                height: None,
                compressed: false,
            }),
        )
        .await;
        assert!(elf_res.is_err());

        let secret_res = upload_attachment(
            State(hub.clone()),
            hdr.clone(),
            AxumPath(cid1.clone()),
            Json(UploadAttachmentReq {
                filename: "err.log".into(),
                mime_type: "text/plain".into(),
                data_b64: B64.encode(b"token=ghp_1234567890abcdef1234"),
                sha256: None,
                width: None,
                height: None,
                compressed: false,
            }),
        )
        .await;
        assert!(secret_res.is_err());

        // 2. 合法 PNG 上传：落盘加密对象 + SHA256 校验 + 相同文件上传到 c2 触发去重
        let small_png = sample_png(b"small-image-payload-1234567890");
        let small_sha = hex::encode(Sha256::digest(&small_png));
        let u1 = upload_attachment(
            State(hub.clone()),
            hdr.clone(),
            AxumPath(cid1.clone()),
            Json(UploadAttachmentReq {
                filename: "shot.png".into(),
                mime_type: "image/png".into(),
                data_b64: B64.encode(&small_png),
                sha256: Some(small_sha.clone()),
                width: Some(800),
                height: Some(600),
                compressed: true,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(u1["deduplicated"], json!(false));
        let att1_id = u1["attachment"]["id"].as_str().unwrap().to_string();

        // 验证磁盘对象已加密（不含明文 magic PNG 头）
        let enc_file = test_dir.join("capsule-objects").join(object_rel_path(&small_sha));
        assert!(enc_file.exists());
        let disk_raw = std::fs::read(&enc_file).unwrap();
        assert!(disk_raw.starts_with(b"DPENC2"));
        assert!(!disk_raw.windows(8).any(|w| w == &small_png[..8]));

        // 下载解密还原明文且哈希一致
        let dl = download_attachment(
            State(hub.clone()),
            hdr.clone(),
            AxumPath((cid1.clone(), att1_id.clone())),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(B64.decode(dl["data_b64"].as_str().unwrap()).unwrap(), small_png);

        // 相同内容上传到 c2 -> 命中去重，0 额外磁盘空间
        let mut binary_headers=hdr.clone();
        let meta=json!({"filename":"shot-copy.png","mime_type":"image/png","data_b64":"","width":800,"height":600,"compressed":true});
        binary_headers.insert("x-miaomo-attachment",B64.encode(meta.to_string()).parse().unwrap());
        let u2 = upload_binary(
            State(hub.clone()),
            binary_headers,
            AxumPath(cid2.clone()),
            axum::body::Body::from(small_png.clone()),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(u2["deduplicated"], json!(true));

        // 3. 大附件（> 256 KiB）在快照中仅导出元数据+哈希（fetch_on_demand=true），小附件内联密文
        let big_png = sample_png(&vec![0x5Au8; SNAPSHOT_ATTACHMENT_INLINE_MAX_BYTES + 1024]);
        let big_sha = hex::encode(Sha256::digest(&big_png));
        let _u_big = upload_attachment(
            State(hub.clone()),
            hdr.clone(),
            AxumPath(cid1.clone()),
            Json(UploadAttachmentReq {
                filename: "big.png".into(),
                mime_type: "image/png".into(),
                data_b64: B64.encode(&big_png),
                sha256: Some(big_sha.clone()),
                width: Some(2560),
                height: Some(1440),
                compressed: false,
            }),
        )
        .await
        .unwrap();

        let snap_atts = {
            let db = hub.db();
            let mut set = HashSet::new();
            set.insert(cid1.clone());
            export_snapshot_attachments(&db, hub.objects_dir.as_deref(), &set).unwrap()
        };
        assert_eq!(snap_atts.len(), 2);
        let small_snap = snap_atts.iter().find(|v| v["sha256"] == small_sha).unwrap();
        let big_snap = snap_atts.iter().find(|v| v["sha256"] == big_sha).unwrap();
        assert_eq!(small_snap["fetch_on_demand"], json!(false));
        assert!(small_snap["inline_cipher_b64"].as_str().is_some());
        assert_eq!(big_snap["fetch_on_demand"], json!(true));
        assert!(big_snap["inline_cipher_b64"].is_null());

        // 大附件按需拉取密文接口可用且校验 cipher_sha256
        let blob = download_replica_attachment_blob(
            State(hub.clone()),
            hdr.clone(),
            AxumPath(big_sha.clone()),
        )
        .await
        .unwrap()
        .0;
        let fetched_ct = B64.decode(blob["ciphertext_b64"].as_str().unwrap()).unwrap();
        assert_eq!(hex::encode(Sha256::digest(&fetched_ct)), blob["cipher_sha256"].as_str().unwrap());

        // 4. 管理员存储治理面板：统计去重节省、排行榜、可调配额并记审计
        let ov = admin_storage_overview(State(hub.clone()), hdr.clone()).await.unwrap().0;
        assert_eq!(ov["usage"]["object_count"], json!(2));
        assert_eq!(ov["usage"]["attachment_count"], json!(3));
        assert_eq!(ov["usage"]["dedup_saved_bytes"], json!(small_png.len() as i64));
        assert_eq!(ov["top_capsules"].as_array().unwrap().len(), 2);

        let _pol = admin_update_policy(
            State(hub.clone()),
            hdr.clone(),
            Json(UpdatePolicyReq {
                max_file_bytes: Some(2 * 1024 * 1024),
                max_capsule_bytes: Some(6 * 1024 * 1024),
                max_capsule_files: Some(4),
                max_team_bytes: Some(100 * 1024 * 1024),
                retention_days: Some(14),
                warn_percent: Some(75),
            }),
        )
        .await
        .unwrap();

        // 超单文件配额拒绝（> 2 MiB）
        let over_png = sample_png(&vec![0x11u8; 2 * 1024 * 1024 + 64]);
        let over_res = upload_attachment(
            State(hub.clone()),
            hdr.clone(),
            AxumPath(cid2.clone()),
            Json(UploadAttachmentReq {
                filename: "huge.png".into(),
                mime_type: "image/png".into(),
                data_b64: B64.encode(&over_png),
                sha256: None,
                width: None,
                height: None,
                compressed: false,
            }),
        )
        .await;
        assert!(over_res.is_err());

        // 5. 生命周期清理：删除 c1 后，big_png 立即从磁盘回收，而 small_png 因仍被 c2 引用得以保留
        let _del1 = delete_capsule(State(hub.clone()), hdr.clone(), AxumPath(cid1.clone()))
            .await
            .unwrap();
        let big_enc_file = test_dir.join("capsule-objects").join(object_rel_path(&big_sha));
        assert!(!big_enc_file.exists(), "big object should be removed once unreferenced");
        assert!(enc_file.exists(), "shared small object must survive while c2 still references it");

        // 将 c2 认领并标记完成 -> small_png 也被连带清理且孤儿归零
        {
            let db = hub.db();
            db.execute("UPDATE capsules SET to_user=?1, status='accepted' WHERE id=?2", params![uid, cid2]).unwrap();
        }
        let _done = capsule_status(
            State(hub.clone()),
            hdr.clone(),
            AxumPath(cid2.clone()),
            Json(StatusReq { status: "done".into(), note: None }),
        )
        .await
        .unwrap();
        assert!(!enc_file.exists(), "shared object should be purged after c2 completes");

        // 手动 GC 写审计日志
        let _gc = admin_run_gc(State(hub.clone()), hdr.clone(), Json(AdminGcReq::default()))
            .await
            .unwrap();
        let audit_cnt: i64 = hub
            .db()
            .query_row(
                "SELECT COUNT(*) FROM audit_logs WHERE action IN ('capsule_storage.policy_updated','capsule_storage.gc')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(audit_cnt >= 2);
        let _ = std::fs::remove_dir_all(&test_dir);
    }
}
