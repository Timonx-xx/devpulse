//! 换服务器整站迁移控制面（Schema v8 · feature `hub_migration`）：
//!
//! - `GET  /api/migration/status`   ：查询当前迁移状态（`active|frozen|migrated`）、条目计数清单与飞书长连接状态；
//! - `POST /api/migration/freeze`   ：超级管理员只读冻结旧中心防双写，并立即断开旧中心飞书长连接（防双机器人）；
//! - `POST /api/migration/unfreeze` ：失败回滚解冻旧中心，恢复写入并重新拉起旧中心飞书长连接；
//! - `POST /api/migration/export`   ：超级管理员一键生成加密迁移包（`.dpmig`，含 SQLite 一致性快照、
//!   `.hub-secret.key`、全部胶囊附件加密对象、共享中心、飞书配置密文与多端备份密钥材料，附完整计数与 SHA-256 清单）；
//! - `POST /api/migration/import`   ：空白未初始化新中心导入 `.dpmig`，在隔离暂存库校验全部哈希、逐项计数与密文解密能力，
//!   校验 100% 通过后原子替换新中心数据与主密钥并可选重连飞书长连接；失败零污染新中心；
//! - `POST /api/migration/complete` ：超级管理员封存旧中心并登记 `target_hub_url`，向在线成员广播切换指引。

use std::path::PathBuf;

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use devpulse_core::crypto::sha256_hex;
use devpulse_core::ids::{new_id, now_ms};
use devpulse_core::migration::{
    MIN_MIGRATION_PASSPHRASE_CHARS, MigrationAttachmentEntry, MigrationCounts,
    MigrationInnerPayload, MigrationManifestMeta, default_not_migrated_items,
    pack_migration_bundle, unpack_migration_bundle,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    ApiError, ApiResult, Hub, attachment_store, audit, bad, build_commit, ensure_open, feishu,
    owner, projects, replica, upgrade, valid_setup_token,
};

/// 导入迁移包路由请求体上限（512 MiB）。
pub const IMPORT_BODY_LIMIT: usize = 512 * 1024 * 1024;

pub const HEADER_PASSPHRASE_B64: &str = "x-devpulse-migration-passphrase-b64";
pub const HEADER_PASSPHRASE_RAW: &str = "x-devpulse-migration-passphrase";
pub const HEADER_SETUP_TOKEN: &str = "x-devpulse-setup-token";
pub const HEADER_RECONNECT_FEISHU: &str = "x-devpulse-reconnect-feishu";

pub const MIGRATION_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS migration_state (
  id              INTEGER PRIMARY KEY CHECK (id = 1),
  status          TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active','frozen','migrated')),
  target_hub_url  TEXT,
  frozen_at       INTEGER,
  frozen_by       TEXT,
  migrated_at     INTEGER,
  bundle_sha256   TEXT,
  note            TEXT,
  updated_at      INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO migration_state(id, status, updated_at) VALUES (1, 'active', 0);
"#;

pub fn ensure_migration_tables(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(MIGRATION_SCHEMA)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MigrationStateRow {
    pub status: String,
    pub target_hub_url: Option<String>,
    pub frozen_at: Option<i64>,
    pub frozen_by: Option<String>,
    pub migrated_at: Option<i64>,
    pub bundle_sha256: Option<String>,
    pub note: Option<String>,
    pub updated_at: i64,
}

impl Default for MigrationStateRow {
    fn default() -> Self {
        Self {
            status: "active".into(),
            target_hub_url: None,
            frozen_at: None,
            frozen_by: None,
            migrated_at: None,
            bundle_sha256: None,
            note: None,
            updated_at: 0,
        }
    }
}

pub fn load_state(db: &Connection) -> MigrationStateRow {
    db.query_row(
        "SELECT status, target_hub_url, frozen_at, frozen_by, migrated_at, bundle_sha256, note, updated_at
         FROM migration_state WHERE id=1",
        [],
        |r| {
            Ok(MigrationStateRow {
                status: r.get(0)?,
                target_hub_url: r.get(1)?,
                frozen_at: r.get(2)?,
                frozen_by: r.get(3)?,
                migrated_at: r.get(4)?,
                bundle_sha256: r.get(5)?,
                note: r.get(6)?,
                updated_at: r.get(7)?,
            })
        },
    )
    .optional()
    .ok()
    .flatten()
    .unwrap_or_default()
}

pub fn is_write_frozen(db: &Connection) -> bool {
    let st = load_state(db);
    st.status == "frozen" || st.status == "migrated"
}

fn sanitize_optional_hub_url(raw: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(u) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let clean = u.trim_end_matches('/');
    if !(clean.starts_with("http://") || clean.starts_with("https://")) || clean.len() > 512 {
        return Err(bad("目标团队中心地址需以 http:// 或 https:// 开头"));
    }
    Ok(Some(clean.to_string()))
}

fn table_count(db: &Connection, sql: &str) -> i64 {
    db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap_or(0)
}

/// 采集当前 Hub 全量核心条目计数清单（导出与导入两端共用，确保口径 100% 一致）。
pub fn collect_counts(db: &Connection) -> MigrationCounts {
    let users_total = table_count(db, "SELECT COUNT(*) FROM users");
    let users_disabled = table_count(db, "SELECT COUNT(*) FROM disabled_users");
    let users_active = (users_total - users_disabled).max(0);
    let invites_active = table_count(
        db,
        "SELECT COUNT(*) FROM invites WHERE revoked_at IS NULL AND used < max_uses",
    );
    let projects_total = table_count(db, "SELECT COUNT(*) FROM hub_projects");
    let projects_active = table_count(db, "SELECT COUNT(*) FROM hub_projects WHERE archived_at IS NULL");
    let project_members = table_count(db, "SELECT COUNT(*) FROM hub_project_members");
    let project_env_branches = table_count(db, "SELECT COUNT(*) FROM hub_project_env_branches");
    let capsules = table_count(db, "SELECT COUNT(*) FROM capsules");
    let capsule_events = table_count(db, "SELECT COUNT(*) FROM capsule_events");
    let capsule_attachments = table_count(db, "SELECT COUNT(*) FROM capsule_attachments");
    let capsule_attachment_objects = table_count(db, "SELECT COUNT(*) FROM capsule_attachment_objects");
    let capsule_attachment_cipher_bytes = table_count(
        db,
        "SELECT COALESCE(SUM(cipher_bytes), 0) FROM capsule_attachment_objects",
    );
    let kb_entries = table_count(db, "SELECT COUNT(*) FROM hub_kb_entries");
    let kb_revisions = table_count(db, "SELECT COUNT(*) FROM hub_kb_revisions");
    let kb_blobs = table_count(db, "SELECT COUNT(*) FROM hub_kb_blobs");
    let store_items = table_count(db, "SELECT COUNT(*) FROM store_items");
    let store_versions = table_count(db, "SELECT COUNT(*) FROM store_versions");
    let store_blobs = table_count(db, "SELECT COUNT(*) FROM store_blobs");
    let (feishu_configured, feishu_ws_enabled) = db
        .query_row(
            "SELECT app_id, ws_enabled FROM feishu_config WHERE id=1",
            [],
            |r| Ok((!r.get::<_, String>(0)?.trim().is_empty(), r.get::<_, i64>(1)? != 0)),
        )
        .optional()
        .ok()
        .flatten()
        .unwrap_or((false, false));
    let feishu_member_bindings = table_count(db, "SELECT COUNT(*) FROM feishu_member_bindings");
    let feishu_project_bindings = table_count(db, "SELECT COUNT(*) FROM hub_feishu_bindings");
    let feishu_capsule_cards = table_count(db, "SELECT COUNT(*) FROM feishu_capsule_cards");
    let requirement_batches = table_count(db, "SELECT COUNT(*) FROM hub_requirement_batches");
    let requirement_items = table_count(db, "SELECT COUNT(*) FROM hub_requirement_items");
    let replica_configured = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM replica_meta WHERE id=1 AND (vault_seq > 0 OR recovery_wrap_pubkey != ''))",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap_or(false);
    let replica_manifests = table_count(db, "SELECT COUNT(*) FROM replica_manifests");
    let replica_vaults = table_count(db, "SELECT COUNT(*) FROM replica_vaults");
    let replica_epoch_certs = table_count(db, "SELECT COUNT(*) FROM replica_epoch_certs");
    let replica_devices = table_count(db, "SELECT COUNT(*) FROM replica_key_directory");
    let audit_logs = table_count(db, "SELECT COUNT(*) FROM audit_logs");

    MigrationCounts {
        users_total,
        users_active,
        users_disabled,
        invites_active,
        projects_total,
        projects_active,
        project_members,
        project_env_branches,
        capsules,
        capsule_events,
        capsule_attachments,
        capsule_attachment_objects,
        capsule_attachment_cipher_bytes,
        kb_entries,
        kb_revisions,
        kb_blobs,
        store_items,
        store_versions,
        store_blobs,
        feishu_configured,
        feishu_ws_enabled,
        feishu_member_bindings,
        feishu_project_bindings,
        feishu_capsule_cards,
        requirement_batches,
        requirement_items,
        replica_configured,
        replica_manifests,
        replica_vaults,
        replica_epoch_certs,
        replica_devices,
        audit_logs,
    }
}

/// 临时文件 RAII 清理守卫，确保失败退出不残留含敏感数据的 SQLite 快照。
struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("db-wal"));
        let _ = std::fs::remove_file(self.0.with_extension("db-shm"));
    }
}

fn new_temp_db_path(prefix: &str) -> TempFileGuard {
    let dir = std::env::temp_dir();
    TempFileGuard(dir.join(format!("devpulse-{prefix}-{}.db", new_id())))
}

/// `GET /api/migration/status`：查询迁移状态、数据计数清单与飞书长连接状态。
pub async fn status(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    let (team_id, team_name) = projects::load_team_meta(&db)?;
    let is_owner = owner::is_owner(&db, &user.id)?;
    let state = load_state(&db);
    let counts = collect_counts(&db);
    let bot_status = hub.bot.status();
    Ok(Json(json!({
        "team_id": team_id,
        "team_name": team_name,
        "is_owner": is_owner,
        "is_admin": user.role == "admin",
        "status": state.status,
        "target_hub_url": state.target_hub_url,
        "frozen_at": state.frozen_at,
        "frozen_by": state.frozen_by,
        "migrated_at": state.migrated_at,
        "bundle_sha256": state.bundle_sha256,
        "note": state.note,
        "updated_at": state.updated_at,
        "feishu_ws_enabled": counts.feishu_ws_enabled,
        "feishu_ws_connected": matches!(bot_status.state, devpulse_feishu::BotConnectionState::Connected),
        "counts": counts,
        "estimated_bundle_bytes": estimate_bundle_bytes(&db)?,
        "max_bundle_bytes": IMPORT_BODY_LIMIT,
        "not_migrated": default_not_migrated_items(),
        "version": crate::build_version(),
        "schema": upgrade::VERSION,
        "commit": build_commit(),
    })))
}

#[derive(Deserialize, Default)]
pub struct FreezeReq {
    #[serde(default)]
    pub target_hub_url: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// 估算迁移包大小：数据库整库 + 全部附件密文。打包不压缩，只多出少量头部。
fn estimate_bundle_bytes(db: &Connection) -> rusqlite::Result<u64> {
    let n: i64 = db.query_row(
        "SELECT (SELECT page_count FROM pragma_page_count) * (SELECT page_size FROM pragma_page_size)
              + (SELECT COALESCE(SUM(cipher_bytes),0) + 256*COUNT(*) FROM capsule_attachment_objects)",
        [],
        |r| r.get(0),
    )?;
    Ok(n.max(0) as u64 + 1024 * 1024)
}

/// 新中心收不下的包不值得冻结旧中心，提前拦住并说明怎么办。
fn check_bundle_size(estimated: u64, limit: u64) -> Result<(), ApiError> {
    if estimated <= limit {
        return Ok(());
    }
    let mb = |n: u64| n.div_ceil(1024 * 1024);
    Err(ApiError(
        StatusCode::PAYLOAD_TOO_LARGE,
        format!(
            "团队数据约 {} MB，超过迁移包上限 {} MB，新中心无法导入，旧中心未冻结。请先清理不需要的胶囊附件，或停服后复制整个数据目录到新服务器",
            mb(estimated),
            mb(limit)
        ),
    ))
}

/// `POST /api/migration/freeze`：超级管理员只读冻结旧中心并断开飞书长连接。
pub async fn freeze(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<FreezeReq>,
) -> ApiResult {
    let target_url = sanitize_optional_hub_url(req.target_hub_url.as_deref())?;
    let note = req.note.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let (actor_id, state) = {
        let mut db = hub.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure_open(&tx)?;
        let user = hub.auth_db(&tx, &headers)?;
        owner::require_owner(&tx, &user)?;
        let cur = load_state(&tx);
        if cur.status == "migrated" {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "旧中心已标记完成迁移；如需重新恢复服务，请先执行回滚解冻".into(),
            ));
        }
        let now = now_ms();
        tx.execute(
            "UPDATE migration_state
             SET status='frozen', target_hub_url=COALESCE(?1, target_hub_url),
                 frozen_at=COALESCE(frozen_at, ?2), frozen_by=?3, note=COALESCE(?4, note), updated_at=?2
             WHERE id=1",
            params![target_url, now, user.display_name, note],
        )?;
        let (team_id, _) = projects::load_team_meta(&tx)?;
        audit::log(
            &tx,
            &user,
            "migration.freeze",
            ("team", &team_id),
            None,
            json!({ "target_hub_url": target_url }),
        )?;
        let st = load_state(&tx);
        tx.commit()?;
        (user.id, st)
    };
    // 立刻断开旧中心飞书长连接，防止双机器人同时在线
    hub.bot.shutdown();
    hub.stream.notify_team("team.updated", &actor_id);
    Ok(Json(json!({
        "ok": true,
        "status": state.status,
        "target_hub_url": state.target_hub_url,
        "frozen_at": state.frozen_at,
        "feishu_ws_disconnected": true,
    })))
}

/// `POST /api/migration/unfreeze`：迁移失败回滚，解除旧中心只读冻结并重连飞书长连接。
pub async fn unfreeze(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let (actor_id, prev_status) = {
        let mut db = hub.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure_open(&tx)?;
        let user = hub.auth_db(&tx, &headers)?;
        owner::require_owner(&tx, &user)?;
        let cur = load_state(&tx);
        let now = now_ms();
        tx.execute(
            "UPDATE migration_state
             SET status='active', target_hub_url=NULL, frozen_at=NULL, frozen_by=NULL,
                 migrated_at=NULL, note=NULL, updated_at=?1
             WHERE id=1",
            [now],
        )?;
        let (team_id, _) = projects::load_team_meta(&tx)?;
        audit::log(
            &tx,
            &user,
            "migration.rollback",
            ("team", &team_id),
            None,
            json!({ "previous_status": cur.status }),
        )?;
        tx.commit()?;
        (user.id, cur.status)
    };
    // 旧中心恢复服务时自动重连飞书长连接（前提：未启用新中心机器人）
    hub.sync_feishu_ws();
    hub.stream.notify_team("team.updated", &actor_id);
    let counts = collect_counts(&hub.db());
    Ok(Json(json!({
        "ok": true,
        "status": "active",
        "previous_status": prev_status,
        "feishu_ws_enabled": counts.feishu_ws_enabled,
        "feishu_ws_reconnecting": counts.feishu_ws_enabled,
    })))
}

#[derive(Deserialize)]
pub struct ExportReq {
    pub passphrase: String,
    #[serde(default)]
    pub target_hub_url: Option<String>,
    #[serde(default = "default_true")]
    pub freeze: bool,
}

fn default_true() -> bool {
    true
}

/// `POST /api/migration/export`：冻结旧中心（默认开启）并一键生成加密 `.dpmig` 迁移包。
pub async fn export_bundle(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<ExportReq>,
) -> Result<Response, ApiError> {
    let pass = req.passphrase.trim().to_string();
    if pass.chars().count() < MIN_MIGRATION_PASSPHRASE_CHARS {
        return Err(bad(&format!(
            "迁移包加密口令至少需要 {MIN_MIGRATION_PASSPHRASE_CHARS} 个字符"
        )));
    }
    let target_url = sanitize_optional_hub_url(req.target_hub_url.as_deref())?;
    let should_freeze = req.freeze;

    // 第一阶段：验权、按需冻结并记录审计，随后在持有写锁状态下采集 100% 一致的快照 + 附件密文
    let (actor_id, did_freeze, payload, meta) = {
        let mut db = hub.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure_open(&tx)?;
        let user = hub.auth_db(&tx, &headers)?;
        owner::require_owner(&tx, &user)?;
        let (team_id, team_name) = projects::load_team_meta(&tx)?;
        check_bundle_size(estimate_bundle_bytes(&tx)?, IMPORT_BODY_LIMIT as u64)?;
        let now = now_ms();
        let mut froze = false;
        if should_freeze {
            let cur = load_state(&tx);
            if cur.status == "active" {
                froze = true;
            }
            tx.execute(
                "UPDATE migration_state
                 SET status=CASE WHEN status='migrated' THEN 'migrated' ELSE 'frozen' END,
                     target_hub_url=COALESCE(?1, target_hub_url),
                     frozen_at=COALESCE(frozen_at, ?2),
                     frozen_by=COALESCE(frozen_by, ?3),
                     updated_at=?2
                 WHERE id=1",
                params![target_url, now, user.display_name],
            )?;
            if froze {
                audit::log(
                    &tx,
                    &user,
                    "migration.freeze",
                    ("team", &team_id),
                    None,
                    json!({ "target_hub_url": target_url, "via": "export" }),
                )?;
            }
        }
        let bundle_id = format!("mig_{}", new_id());
        audit::log(
            &tx,
            &user,
            "migration.export",
            ("team", &team_id),
            None,
            json!({ "bundle_id": bundle_id, "frozen": should_freeze }),
        )?;
        tx.commit()?;

        // 读取全量计数（含刚写入的 migration.export 审计记录）
        let counts = collect_counts(&db);

        // 收集所有胶囊加密附件对象密文（磁盘或内存 inline_cipher）
        let mut stmt = db.prepare(
            "SELECT sha256, cipher_sha256, size_bytes, rel_path
             FROM capsule_attachment_objects ORDER BY sha256 ASC",
        )?;
        let rows: Vec<(String, String, i64, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        drop(stmt);

        let mut attachments = Vec::with_capacity(rows.len());
        for (sha256, cipher_sha256, size_bytes, rel_path) in rows {
            let (cipher_bytes, stored_csha, _) =
                attachment_store::read_object_ciphertext(&db, hub.objects_dir.as_deref(), &sha256)?;
            if stored_csha != cipher_sha256 || sha256_hex(&cipher_bytes) != cipher_sha256 {
                return Err(ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("附件对象 {sha256} 密文哈希损坏，已中止导出"),
                ));
            }
            attachments.push(MigrationAttachmentEntry {
                sha256,
                cipher_sha256,
                rel_path,
                size_bytes,
                cipher_bytes,
            });
        }

        // 使用 SQLite Backup API 导出一致性单文件数据库快照（兼容 WAL 与 :memory:）
        let tmp = new_temp_db_path("export");
        db.backup("main", &tmp.0, None)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("导出数据库快照失败：{e}")))?;
        let db_bytes = std::fs::read(&tmp.0)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("读取快照文件失败：{e}")))?;
        drop(tmp);

        let master_key = hub.cipher.export_master_key();
        let payload = MigrationInnerPayload {
            master_key,
            db_bytes,
            attachments,
        };
        let meta = MigrationManifestMeta {
            bundle_id,
            team_id,
            team_name,
            source_hub_version: crate::build_version().into(),
            source_schema_version: upgrade::VERSION,
            source_commit: build_commit().map(str::to_string),
            exported_at: now,
            exported_by: user.username,
            counts,
        };
        (user.id, should_freeze || froze, payload, meta)
    };

    // 冻结时立刻断开旧中心飞书长连接
    if did_freeze {
        hub.bot.shutdown();
        hub.stream.notify_team("team.updated", &actor_id);
    }

    // 在阻塞线程池中执行 Argon2id 密钥派生与 XChaCha20-Poly1305 加密打包，避免阻塞 tokio 运行时
    let (bundle_bytes, manifest) = tokio::task::spawn_blocking(move || {
        pack_migration_bundle(&payload, meta, &pass)
    })
    .await
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "打包线程异常退出".into()))?
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    // 记录最近导出的迁移包哈希（不修改已导出快照自身）
    let _ = hub.db().execute(
        "UPDATE migration_state SET bundle_sha256=?1, updated_at=?2 WHERE id=1",
        params![manifest.hashes.ciphertext_sha256, now_ms()],
    );

    let mut resp = (StatusCode::OK, bundle_bytes).into_response();
    let h = resp.headers_mut();
    h.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(v) = HeaderValue::from_str(&manifest.hashes.ciphertext_sha256) {
        h.insert("x-devpulse-migration-sha256", v);
    }
    if let Ok(v) = HeaderValue::from_str(&manifest.bundle_id) {
        h.insert("x-devpulse-migration-bundle-id", v);
    }
    if let Ok(v) = HeaderValue::from_str(&manifest.team_id) {
        h.insert("x-devpulse-migration-team-id", v);
    }
    Ok(resp)
}

fn extract_passphrase(headers: &HeaderMap) -> Result<String, ApiError> {
    if let Some(b64) = headers.get(HEADER_PASSPHRASE_B64).and_then(|v| v.to_str().ok()) {
        let bytes = B64
            .decode(b64.trim())
            .map_err(|_| bad("迁移口令请求头 Base64 格式无效"))?;
        let s = String::from_utf8(bytes).map_err(|_| bad("迁移口令不是有效 UTF-8"))?;
        if !s.trim().is_empty() {
            return Ok(s);
        }
    }
    if let Some(raw) = headers.get(HEADER_PASSPHRASE_RAW).and_then(|v| v.to_str().ok())
        && !raw.trim().is_empty()
    {
        return Ok(raw.to_string());
    }
    Err(bad("缺少迁移包加密口令"))
}

fn compare_counts(expected: &MigrationCounts, actual: &MigrationCounts) -> Vec<String> {
    let mut diffs = Vec::new();
    macro_rules! cmp_field {
        ($field:ident, $label:expr) => {
            if expected.$field != actual.$field {
                diffs.push(format!(
                    "{} 不一致（清单={}，导入后={}）",
                    $label, expected.$field, actual.$field
                ));
            }
        };
    }
    cmp_field!(users_total, "成员总数");
    cmp_field!(users_active, "启用成员数");
    cmp_field!(users_disabled, "停用成员数");
    cmp_field!(invites_active, "有效邀请码数");
    cmp_field!(projects_total, "项目总数");
    cmp_field!(projects_active, "活跃项目数");
    cmp_field!(project_members, "项目成员关系数");
    cmp_field!(project_env_branches, "环境分支映射数");
    cmp_field!(capsules, "胶囊总数");
    cmp_field!(capsule_events, "胶囊评论/事件数");
    cmp_field!(capsule_attachments, "胶囊附件记录数");
    cmp_field!(capsule_attachment_objects, "胶囊附件加密对象数");
    cmp_field!(capsule_attachment_cipher_bytes, "胶囊附件密文总字节");
    cmp_field!(kb_entries, "共享知识库条目数");
    cmp_field!(kb_revisions, "共享知识库修订数");
    cmp_field!(kb_blobs, "共享知识库正文对象数");
    cmp_field!(store_items, "共享中心条目数");
    cmp_field!(store_versions, "共享中心版本数");
    cmp_field!(store_blobs, "共享中心文件对象数");
    cmp_field!(feishu_configured, "飞书应用配置状态");
    cmp_field!(feishu_ws_enabled, "飞书长连接开关");
    cmp_field!(feishu_member_bindings, "飞书成员绑定数");
    cmp_field!(feishu_project_bindings, "飞书项目源绑定数");
    cmp_field!(feishu_capsule_cards, "飞书卡片状态数");
    cmp_field!(requirement_batches, "需求拆解批次数");
    cmp_field!(requirement_items, "需求拆解条目数");
    cmp_field!(replica_configured, "多端备份配置状态");
    cmp_field!(replica_manifests, "备份快照清单数");
    cmp_field!(replica_vaults, "备份密钥保险箱数");
    cmp_field!(replica_epoch_certs, "备份纪元证书数");
    cmp_field!(replica_devices, "备份设备数");
    cmp_field!(audit_logs, "审计日志条数");
    diffs
}

/// `POST /api/migration/import`：仅在空白未初始化新 Hub 开放。
/// 在隔离暂存库校验全部哈希、逐项条目计数、飞书与备份密文可解密性，通过后原子切入并可选重连飞书长连接。
pub async fn import_bundle(
    State(hub): State<Hub>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult {
    // 1. 仅空白未关闭的新中心允许导入，并校验可选的 DEVPULSE_HUB_SETUP_TOKEN
    {
        let db = hub.db();
        ensure_open(&db)?;
        let users: i64 = db.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
        if users > 0 {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "目标 Hub 已初始化并存在团队数据，拒绝覆盖导入；请使用全新空白 Hub 实例".into(),
            ));
        }
    }
    let supplied_setup = headers
        .get(HEADER_SETUP_TOKEN)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !valid_setup_token(
        crate::configured_setup_token().as_deref(),
        supplied_setup,
    ) {
        let msg = if supplied_setup.trim().is_empty() {
            "目标新 Hub 已设置初始化口令（MIAOMO_HUB_SETUP_TOKEN / DEVPULSE_HUB_SETUP_TOKEN），请填写后再导入"
        } else {
            "目标新 Hub 的初始化口令（MIAOMO_HUB_SETUP_TOKEN / DEVPULSE_HUB_SETUP_TOKEN）无效或不正确，请向运维确认后重试"
        };
        return Err(ApiError(StatusCode::FORBIDDEN, msg.into()));
    }

    let passphrase = extract_passphrase(&headers)?;
    let reconnect_feishu = headers
        .get(HEADER_RECONNECT_FEISHU)
        .and_then(|v| v.to_str().ok())
        .map(|s| !matches!(s.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
        .unwrap_or(true);

    if body.is_empty() {
        return Err(bad("迁移包内容为空"));
    }

    // 2. 阻塞线程池解密并完成 5 项密码学哈希验真（错口令/篡改立即失败，新中心零变动）
    let raw_bytes = body.to_vec();
    let (manifest, payload) = tokio::task::spawn_blocking(move || {
        unpack_migration_bundle(&raw_bytes, &passphrase)
    })
    .await
    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "解包线程异常退出".into()))?
    .map_err(|e| bad(&e))?;

    if manifest.source_schema_version > upgrade::VERSION {
        return Err(ApiError(
            StatusCode::CONFLICT,
            format!(
                "迁移包数据库版本（v{}）高于目标 Hub 支持版本（v{}），请先升级新 Hub 镜像",
                manifest.source_schema_version,
                upgrade::VERSION
            ),
        ));
    }

    // 3. 在独立暂存 SQLite 文件中还原、校验完整性、逐项比对条目计数并验证主密钥可解密密文
    let staged_guard = new_temp_db_path("import-staged");
    std::fs::write(&staged_guard.0, &payload.db_bytes)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("写入暂存数据库失败：{e}")))?;

    let staged_cipher = feishu::HubSecretCipher::from_memory_key(payload.master_key);

    let (actual_counts, feishu_verified, feishu_app_id, backup_verified, team_id, team_name) = {
        let mut staged = Connection::open(&staged_guard.0)
            .map_err(|e| bad(&format!("迁移包内数据库文件无法打开：{e}")))?;
        let integrity: String = staged
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))
            .map_err(|e| bad(&format!("数据库完整性校验失败：{e}")))?;
        if integrity != "ok" {
            return Err(bad(&format!("数据库完整性校验未通过：{integrity}")));
        }

        // 确保暂存库包含当前 Schema 全部幂等表与列
        crate::run_all_migrations(&mut staged, &staged_guard.0, &staged_cipher)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("暂存库迁移对齐失败：{e}")))?;
        staged
            .pragma_update(None, "user_version", upgrade::VERSION)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("更新 schema 版本失败：{e}")))?;

        // 逐项核对条目计数（在任何导入清理前比对，确保与导出清单 100% 吻合）
        let actual_counts = collect_counts(&staged);
        let diffs = compare_counts(&manifest.counts, &actual_counts);
        if !diffs.is_empty() {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!("迁移包条目计数校验未通过：{}", diffs.join("；")),
            ));
        }
        if payload.attachments.len() as i64 != manifest.counts.capsule_attachment_objects {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "附件密文对象数量不匹配（包内 {}，清单 {}）",
                    payload.attachments.len(),
                    manifest.counts.capsule_attachment_objects
                ),
            ));
        }

        // 核验 team_id 一致
        let (tid, tname) = projects::load_team_meta(&staged)?;
        if tid != manifest.team_id {
            return Err(bad("数据库内 team_id 与迁移清单不一致"));
        }

        // 核验主密钥可正确解密已存飞书密文与多端备份签名密钥（零明文输出）
        let stored_fs = feishu::load_stored_config(&staged)?;
        let mut fs_verified = !stored_fs.app_id.trim().is_empty();
        if let Some(ref enc) = stored_fs.app_secret_enc {
            staged_cipher
                .decrypt(feishu::AAD_APP_SECRET, enc)
                .map_err(|e| bad(&format!("飞书 App Secret 密文与主密钥校验失败：{e}")))?;
            fs_verified = true;
        }
        if let Some(ref enc) = stored_fs.verification_token_enc {
            staged_cipher
                .decrypt("verification_token", enc)
                .map_err(|e| bad(&format!("飞书 Verification Token 密文校验失败：{e}")))?;
        }
        if let Some(ref enc) = stored_fs.encrypt_key_enc {
            staged_cipher
                .decrypt("encrypt_key", enc)
                .map_err(|e| bad(&format!("飞书 Encrypt Key 密文校验失败：{e}")))?;
        }

        let backup_verified = replica::load_replica_meta(&staged, &staged_cipher).is_ok();
        if !backup_verified {
            return Err(bad("备份密钥材料（replica_meta）与主密钥校验失败"));
        }

        // 清理不应跨中心复用的瞬态表，并在新中心重置迁移状态为 active
        staged.execute_batch(
            "DELETE FROM pairing_codes;
             DELETE FROM tokens;
             DELETE FROM login_failures;
             DELETE FROM feishu_oauth_states;
             DELETE FROM feishu_member_bind_codes;
             DELETE FROM replica_auth_challenges;
             UPDATE migration_state
             SET status='active', target_hub_url=NULL, frozen_at=NULL, frozen_by=NULL,
                 migrated_at=NULL, note=NULL, updated_at=0
             WHERE id=1;",
        )?;

        // 对于内存型测试库（无 objects_dir），将附件密文同步写入 inline_cipher 以支持完整解密下载
        if hub.objects_dir.is_none() {
            for att in &payload.attachments {
                staged.execute(
                    "UPDATE capsule_attachment_objects SET inline_cipher=?1 WHERE sha256=?2",
                    params![att.cipher_bytes, att.sha256],
                )?;
            }
        }

        (
            actual_counts,
            fs_verified,
            stored_fs.app_id,
            backup_verified,
            tid,
            tname,
        )
    };

    // 4. 全部校验通过：先将胶囊附件加密对象写入新中心磁盘目录并逐个回读验证 SHA-256
    let mut restored_attachment_bytes: i64 = 0;
    let restored_attachment_files = payload.attachments.len();
    if let Some(ref objects_dir) = hub.objects_dir {
        for att in &payload.attachments {
            attachment_store::write_object_file(objects_dir, &att.rel_path, &att.cipher_bytes)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let written = std::fs::read(objects_dir.join(&att.rel_path)).map_err(|e| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("回读已写入附件对象失败：{e}"),
                )
            })?;
            if sha256_hex(&written) != att.cipher_sha256 {
                return Err(ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("附件对象 {} 落盘回读哈希不匹配", att.sha256),
                ));
            }
            restored_attachment_bytes += written.len() as i64;
        }
    } else {
        restored_attachment_bytes = payload
            .attachments
            .iter()
            .map(|a| a.cipher_bytes.len() as i64)
            .sum();
    }

    // 5. 原子切换新中心主密钥（.hub-secret.key）与 SQLite 数据库，并重建只读连接池
    let imported_at = now_ms();
    {
        let mut db = hub.db();
        // 二次检查并发竞态：仍须为空白未初始化库
        let users: i64 = db.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
        if users > 0 {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "并发初始化冲突：目标 Hub 已被其他请求初始化".into(),
            ));
        }

        hub.cipher
            .replace_master_key(payload.master_key)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        db.restore("main", &staged_guard.0, None::<fn(rusqlite::backup::Progress)>)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("恢复主数据库失败：{e}")))?;

        // 写导入成功审计记录与更新时间戳
        db.execute(
            "UPDATE migration_state SET status='active', bundle_sha256=?1, updated_at=?2 WHERE id=1",
            params![manifest.hashes.ciphertext_sha256, imported_at],
        )?;
        audit::log(
            &db,
            &audit::system(),
            "migration.imported",
            ("team", &team_id),
            None,
            json!({
                "bundle_id": manifest.bundle_id,
                "bundle_sha256": manifest.hashes.ciphertext_sha256,
                "source_schema": manifest.source_schema_version,
                "users": actual_counts.users_total,
                "projects": actual_counts.projects_total,
                "capsules": actual_counts.capsules,
                "attachments": actual_counts.capsule_attachment_objects,
                "store_items": actual_counts.store_items,
            }),
        )?;
    }

    if let Some(ref pool) = hub.read_pool {
        pool.reopen()
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }

    // 6. 按需在新 Hub 重连飞书长连接
    let feishu_ws_reconnected = if reconnect_feishu && actual_counts.feishu_ws_enabled {
        hub.sync_feishu_ws();
        true
    } else {
        hub.bot.shutdown();
        false
    };

    Ok(Json(json!({
        "ok": true,
        "bundle_id": manifest.bundle_id,
        "team_id": team_id,
        "team_name": team_name,
        "imported_at": imported_at,
        "counts_matched": true,
        "expected_counts": manifest.counts,
        "actual_counts": actual_counts,
        "hashes_verified": manifest.hashes,
        "restored_attachment_files": restored_attachment_files,
        "restored_attachment_bytes": restored_attachment_bytes,
        "feishu_config_verified": feishu_verified,
        "feishu_app_id": feishu_app_id,
        "feishu_ws_enabled": actual_counts.feishu_ws_enabled,
        "feishu_ws_reconnected": feishu_ws_reconnected,
        "backup_material_verified": backup_verified,
        "not_migrated": manifest.not_migrated,
    })))
}

#[derive(Deserialize)]
pub struct CompleteReq {
    pub target_hub_url: String,
    #[serde(default)]
    pub bundle_sha256: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// `POST /api/migration/complete`：超级管理员确认新中心验收通过后，封存旧中心并广播新地址引导成员切换。
pub async fn complete(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<CompleteReq>,
) -> ApiResult {
    let target_url = sanitize_optional_hub_url(Some(&req.target_hub_url))?
        .ok_or_else(|| bad("请填写迁移目标新 Hub 地址"))?;
    let note = req.note.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let (actor_id, state) = {
        let mut db = hub.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure_open(&tx)?;
        let user = hub.auth_db(&tx, &headers)?;
        owner::require_owner(&tx, &user)?;
        let now = now_ms();
        tx.execute(
            "UPDATE migration_state
             SET status='migrated', target_hub_url=?1, frozen_at=COALESCE(frozen_at, ?2),
                 frozen_by=COALESCE(frozen_by, ?3), migrated_at=?2,
                 bundle_sha256=COALESCE(?4, bundle_sha256), note=COALESCE(?5, note), updated_at=?2
             WHERE id=1",
            params![target_url, now, user.display_name, req.bundle_sha256, note],
        )?;
        let (team_id, _) = projects::load_team_meta(&tx)?;
        audit::log(
            &tx,
            &user,
            "migration.completed",
            ("team", &team_id),
            None,
            json!({ "target_hub_url": target_url }),
        )?;
        let st = load_state(&tx);
        tx.commit()?;
        (user.id, st)
    };
    // 封存旧中心确保飞书长连接保持断开
    hub.bot.shutdown();
    hub.stream.notify_team("team.updated", &actor_id);
    Ok(Json(json!({
        "ok": true,
        "status": state.status,
        "target_hub_url": state.target_hub_url,
        "migrated_at": state.migrated_at,
        "feishu_ws_disconnected": true,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    async fn spawn_hub_server(hub: Hub) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                crate::app(hub).into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn oversized_export_is_refused_before_freezing() {
        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let headers = {
            let db = hub.db();
            db.execute("INSERT INTO users(id,username,display_name,password_hash,role,created_at) VALUES('o','o','O','','admin',1)", []).unwrap();
            owner::set_owner(&db, "o").unwrap();
            db.execute("INSERT INTO capsule_attachment_objects VALUES('s','c',?1,?1,'r',NULL,1)", [IMPORT_BODY_LIMIT as i64]).unwrap();
            let mut h = HeaderMap::new();
            h.insert("authorization", format!("Bearer {}", hub.issue_token(&db, "o", None).unwrap()).parse().unwrap());
            h
        };
        let st = status(State(hub.clone()), headers.clone()).await.unwrap().0;
        assert!(st["estimated_bundle_bytes"].as_u64() > st["max_bundle_bytes"].as_u64());
        let req: ExportReq = serde_json::from_value(json!({"passphrase":"changeme-changeme","freeze":true})).unwrap();
        let e = export_bundle(State(hub.clone()), headers, Json(req)).await.unwrap_err();
        assert_eq!(e.0, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(load_state(&hub.db()).status, "active");
    }

    #[tokio::test]
    async fn full_server_migration_freeze_export_import_verify_and_rollback() {
        let dir_old = std::env::temp_dir().join(format!("dp-mig-old-{}", new_id()));
        let dir_new = std::env::temp_dir().join(format!("dp-mig-new-{}", new_id()));
        std::fs::create_dir_all(&dir_old).unwrap();
        std::fs::create_dir_all(&dir_new).unwrap();

        let old_hub = Hub::open(&dir_old.join("hub.db")).unwrap();
        let new_hub = Hub::open(&dir_new.join("hub.db")).unwrap();

        let (old_url, old_srv) = spawn_hub_server(old_hub.clone()).await;
        let (new_url, new_srv) = spawn_hub_server(new_hub.clone()).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        // 1. 在旧中心准备完整数据：超级管理员 + 普通成员 + 项目 + 知识库 + 胶囊含大附件(>256KiB) + 共享中心 + 飞书配置密文
        let setup_val: Value = client
            .post(format!("{old_url}/api/setup"))
            .json(&json!({
                "username": "owner1",
                "password": "OwnerPass123",
                "display_name": "超管",
                "device": "mac-owner",
                "team_name": "核心迁移测试团队"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let owner_token = setup_val["token"].as_str().unwrap().to_string();
        let team_id = setup_val["team_id"].as_str().unwrap().to_string();

        // 创建邀请码并注册普通成员 alice
        let inv_val: Value = client
            .post(format!("{old_url}/api/invites"))
            .bearer_auth(&owner_token)
            .json(&json!({"role":"member","max_uses":5,"ttl_hours":24}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let invite_code = inv_val["invite"]["code"].as_str().unwrap().to_string();

        let reg_resp = client
            .post(format!("{old_url}/api/register"))
            .json(&json!({
                "username": "alice",
                "password": "AlicePass456",
                "display_name": "爱丽丝",
                "device": "win-alice",
                "invite_code": invite_code
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(reg_resp.status(), StatusCode::OK);

        // 新建项目
        let proj_val: Value = client
            .post(format!("{old_url}/api/projects"))
            .bearer_auth(&owner_token)
            .json(&json!({"name":"支付网关","slug":"pay-gw","visibility":"team"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let project_id = proj_val["project"]["id"].as_str().unwrap().to_string();

        // 写入共享知识库条目
        let kb_resp = client
            .post(format!("{old_url}/api/kb/entries"))
            .bearer_auth(&owner_token)
            .json(&json!({
                "scope": "project",
                "project_id": project_id,
                "path": "docs/arch.md",
                "title": "架构说明",
                "category": "architecture",
                "content": "# 支付网关架构\n迁移验证正文。"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(kb_resp.status(), StatusCode::OK);

        // 写入胶囊并上传一个 >256KiB 的大附件（验证完整磁盘对象迁移）
        let cap_val: Value = client
            .post(format!("{old_url}/api/capsules"))
            .bearer_auth(&owner_token)
            .json(&json!({
                "project_id": project_id,
                "title": "支付超时排查",
                "body": "附带完整堆栈日志。"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let capsule_id = cap_val["capsule"]["id"].as_str().unwrap().to_string();

        let big_log = vec![b'L'; 300 * 1024]; // 300 KiB > 256 KiB
        let big_sha = sha256_hex(&big_log);
        let att_resp = client
            .post(format!("{old_url}/api/capsules/{capsule_id}/attachments"))
            .bearer_auth(&owner_token)
            .json(&json!({
                "filename": "gateway.log",
                "mime_type": "text/plain",
                "sha256": big_sha,
                "data_b64": B64.encode(&big_log),
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(att_resp.status(), StatusCode::OK);
        let att_val: Value = att_resp.json().await.unwrap();
        let att_id = att_val["attachment"]["id"].as_str().unwrap().to_string();

        // 上架一条共享中心规则
        let store_resp = client
            .post(format!("{old_url}/api/store/items"))
            .bearer_auth(&owner_token)
            .json(&json!({
                "kind": "rule",
                "slug": "rust-style",
                "name": "Rust 编码规范",
                "summary": "团队统一规范",
                "agents": ["codex"],
                "files": [{
                    "path": "RULE.md",
                    "content": B64.encode(b"# Rust Style\nKeep it clean.\n")
                }]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(store_resp.status(), StatusCode::OK);

        // 保存飞书加密配置（写入加密后的 App Secret + ws_enabled=true）
        {
            let db = old_hub.db();
            let enc_secret = old_hub
                .cipher
                .encrypt(feishu::AAD_APP_SECRET, "cli_secret_migrate_999")
                .unwrap();
            db.execute(
                "INSERT OR REPLACE INTO feishu_config
                 (id, app_id, app_secret_enc, ws_enabled, brand, updated_by, updated_at)
                 VALUES (1, 'cli_app_migrate_01', ?1, 1, 'feishu', 'owner1', ?2)",
                params![enc_secret, now_ms()],
            )
            .unwrap();
        }

        // 2. 导出加密迁移包（默认自动只读冻结旧 Hub）
        let export_resp = client
            .post(format!("{old_url}/api/migration/export"))
            .bearer_auth(&owner_token)
            .json(&json!({
                "passphrase": "MigratePass#2026!",
                "target_hub_url": new_url,
                "freeze": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(export_resp.status(), StatusCode::OK);
        let bundle_bytes = export_resp.bytes().await.unwrap();

        // 3. 验证旧中心已只读冻结：普通写入被 423 Locked 拦截，GET 读取与健康检查正常
        let blocked_write = client
            .post(format!("{old_url}/api/projects"))
            .bearer_auth(&owner_token)
            .json(&json!({"name":"冻结期间新项目","slug":"blocked"}))
            .send()
            .await
            .unwrap();
        assert_eq!(blocked_write.status(), StatusCode::LOCKED);
        let blocked_val: Value = blocked_write.json().await.unwrap();
        assert_eq!(blocked_val["code"], "HUB_MIGRATION_FROZEN");

        let old_health_val: Value = client
            .get(format!("{old_url}/api/health"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(old_health_val["migration_status"], "frozen");
        assert_eq!(old_health_val["migrated_to"], new_url);

        // 4. 在新中心验证错误口令被拒绝且新中心保持空白
        let bad_import = client
            .post(format!("{new_url}/api/migration/import"))
            .header(HEADER_PASSPHRASE_B64, B64.encode("WrongPass#999"))
            .header(HEADER_RECONNECT_FEISHU, "false")
            .body(bundle_bytes.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(bad_import.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            new_hub
                .db()
                .query_row("SELECT COUNT(*) FROM users", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );

        // 5. 使用正确口令导入新中心，验证计数、哈希、主密钥、附件与共享中心 100% 恢复
        let ok_import = client
            .post(format!("{new_url}/api/migration/import"))
            .header(HEADER_PASSPHRASE_B64, B64.encode("MigratePass#2026!"))
            .header(HEADER_RECONNECT_FEISHU, "false")
            .body(bundle_bytes.clone())
            .send()
            .await
            .unwrap();
        assert_eq!(ok_import.status(), StatusCode::OK);
        let imp_val: Value = ok_import.json().await.unwrap();
        assert_eq!(imp_val["ok"], true);
        assert_eq!(imp_val["counts_matched"], true);
        assert_eq!(imp_val["team_id"], team_id);
        assert_eq!(imp_val["restored_attachment_files"], 1);
        assert_eq!(imp_val["feishu_config_verified"], true);
        assert_eq!(imp_val["backup_material_verified"], true);

        // 验证旧令牌已清空（防重放），新中心必须重新登录
        let old_tok_rejected = client
            .get(format!("{new_url}/api/me"))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap();
        assert_eq!(old_tok_rejected.status(), StatusCode::UNAUTHORIZED);

        // 验证普通成员 alice 与超管 owner1 均可用原密码在新中心直接登录！
        let alice_login = client
            .post(format!("{new_url}/api/login"))
            .json(&json!({"username":"alice","password":"AlicePass456","device":"win-alice"}))
            .send()
            .await
            .unwrap();
        assert_eq!(alice_login.status(), StatusCode::OK);
        let alice_val: Value = alice_login.json().await.unwrap();
        assert_eq!(alice_val["team_id"], team_id);

        let owner_login: Value = client
            .post(format!("{new_url}/api/login"))
            .json(&json!({"username":"owner1","password":"OwnerPass123","device":"mac-owner"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let new_owner_token = owner_login["token"].as_str().unwrap().to_string();

        // 验证新中心附件可完整下载且与原文逐字节一致（证明 .hub-secret.key 与磁盘对象均已恢复）
        let dl_resp = client
            .get(format!("{new_url}/api/capsules/{capsule_id}/attachments/{att_id}"))
            .bearer_auth(&new_owner_token)
            .send()
            .await
            .unwrap();
        assert_eq!(dl_resp.status(), StatusCode::OK);
        let dl_val: Value = dl_resp.json().await.unwrap();
        let downloaded = B64.decode(dl_val["data_b64"].as_str().unwrap()).unwrap();
        assert_eq!(downloaded, big_log);

        // 验证新中心飞书密文可正确用恢复后的主密钥解密
        {
            let db = new_hub.db();
            let stored = feishu::load_stored_config(&db).unwrap();
            assert_eq!(stored.app_id, "cli_app_migrate_01");
            let dec = new_hub
                .cipher
                .decrypt(feishu::AAD_APP_SECRET, stored.app_secret_enc.as_deref().unwrap())
                .unwrap();
            assert_eq!(dec, "cli_secret_migrate_999");
        }

        // 验证新中心共享中心条目可读（覆盖 ReadPool 重建）
        let store_list: Value = client
            .get(format!("{new_url}/api/store/items"))
            .bearer_auth(&new_owner_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(store_list["items"].as_array().unwrap().len(), 1);

        // 6. 验证旧中心回滚解冻后立即恢复可写
        let rollback_resp = client
            .post(format!("{old_url}/api/migration/unfreeze"))
            .bearer_auth(&owner_token)
            .send()
            .await
            .unwrap();
        assert_eq!(rollback_resp.status(), StatusCode::OK);

        let resumed_write = client
            .post(format!("{old_url}/api/projects"))
            .bearer_auth(&owner_token)
            .json(&json!({"name":"回滚后可建项目","slug":"after-rollback"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resumed_write.status(), StatusCode::OK);

        // 7. 验证封存完成状态
        let comp_resp = client
            .post(format!("{old_url}/api/migration/complete"))
            .bearer_auth(&owner_token)
            .json(&json!({"target_hub_url": new_url}))
            .send()
            .await
            .unwrap();
        assert_eq!(comp_resp.status(), StatusCode::OK);
        let sealed_val: Value = client
            .get(format!("{old_url}/api/health"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sealed_val["migration_status"], "migrated");

        old_srv.abort();
        new_srv.abort();
        drop(old_hub);
        drop(new_hub);
        let _ = std::fs::remove_dir_all(&dir_old);
        let _ = std::fs::remove_dir_all(&dir_new);
    }
}
