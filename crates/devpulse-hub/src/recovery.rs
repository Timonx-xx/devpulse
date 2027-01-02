//! 一键灾备重建 Hub（`/api/recovery/{status,init,import-blobs,import-events,finalize}`）、
//! 老设备 Ed25519 免密挑战归队（`/api/auth/device-{challenge,verify}`）、
//! 防脑裂旧中心围栏（`/api/replica/fencing-check`）与两类离职轮换核销（`/api/replica/offboard/rotate`）。

use std::collections::HashSet;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use devpulse_core::crypto::{
    Ed25519Key, EncryptedCasBlob, b64_decode_32, b64_encode, random_bytes, verify_ed25519_domain,
};
use devpulse_core::ids::{new_id, now_ms};
use devpulse_core::replica::{
    EncryptedStreamSnapshot, HubVaultInnerPayload, KeyDirectoryEntry, OffboardingChecklist,
    RebindInvite, SealedHubVault, SnapshotBundleManifest, TeamEpochCertificate, WrappedStreamKey,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use zeroize::Zeroize;

use crate::{ApiError, ApiResult, Hub, User, bad, feishu, projects, replica, require_admin};

const DEVICE_AUTH_DOMAIN: &[u8] = b"devpulse-device-auth-challenge-v1\0";
const CHALLENGE_TTL_MS: i64 = 5 * 60_000;
const RECOVERED_PASSWORD_SENTINEL: &str = "!recovered_device_auth_only";

/// 重建完成前拦下恢复写接口：先核对恢复窗口与初始化口令，再读取可能很大的请求体。
pub async fn gate(State(hub): State<Hub>, req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    use axum::response::IntoResponse;
    let supplied = req.headers().get(crate::migration::HEADER_SETUP_TOKEN).and_then(|v| v.to_str().ok()).unwrap_or("");
    let checked = crate::check_setup_token(crate::configured_setup_token().as_deref(), supplied).and_then(|_| {
        let db = hub.db();
        let state = recovery_state(&db)?;
        if state == "in_progress" || (state != "finalized" && !is_hub_initialized(&db)?) {
            Ok(())
        } else {
            Err(ApiError(StatusCode::FORBIDDEN, "当前 Hub 已初始化或已完成恢复，恢复入口已锁定".into()))
        }
    });
    match checked {
        Ok(()) => next.run(req).await,
        Err(e) => e.into_response(),
    }
}

/// 将内部恢复状态持久化在 `replica_meta` 扩展表中（首次使用时惰性建表，幂等无破坏）。
fn ensure_recovery_aux_tables(db: &Connection) -> Result<(), ApiError> {
    db.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS replica_recovery_state (
          id                  INTEGER PRIMARY KEY CHECK (id = 1),
          state               TEXT NOT NULL DEFAULT 'idle',
          staged_dir_json     TEXT NOT NULL DEFAULT '[]',
          rebind_hub_url      TEXT NOT NULL DEFAULT '',
          updated_at          INTEGER NOT NULL
        );
        "#,
    )?;
    Ok(())
}

fn recovery_state(db: &Connection) -> Result<String, ApiError> {
    ensure_recovery_aux_tables(db)?;
    let s: Option<String> = db
        .query_row(
            "SELECT state FROM replica_recovery_state WHERE id=1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(s.unwrap_or_else(|| "idle".to_string()))
}

fn is_hub_initialized(db: &Connection) -> Result<bool, ApiError> {
    let users: i64 = db.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?;
    Ok(users > 0)
}

/// `GET /api/recovery/status`：探测当前空白 Hub 是否开放一键重建入口。
pub async fn recovery_status(State(hub): State<Hub>) -> ApiResult {
    let db = hub.db();
    let initialized = is_hub_initialized(&db)?;
    let state = recovery_state(&db)?;
    let meta = replica::load_replica_meta(&db, &hub.cipher)?;
    let recovery_open = (!initialized && state != "finalized") || state == "in_progress";
    Ok(Json(json!({
        "initialized": initialized,
        "recovery_state": state,
        "recovery_open": recovery_open,
        "hub_instance_id": meta.hub_instance_id,
        "hub_signing_pubkey_b64": meta.hub_signing_pubkey_b64,
        "team_epoch": meta.team_epoch,
        "recovery_gen": meta.recovery_gen,
        "fenced_readonly": meta.fenced_readonly,
    })))
}

#[derive(Deserialize)]
pub struct RecoveryInitReq {
    pub manifest: SnapshotBundleManifest,
    pub sealed_vault: SealedHubVault,
    /// 已在幸存成员客户端内存通过 Shamir M-of-N 或 256-bit 恢复主口令解封并验签的内层载荷。
    pub unlocked_vault: HubVaultInnerPayload,
    #[serde(default)]
    pub prev_epoch_certs: Vec<TeamEpochCertificate>,
    pub key_directory: Vec<KeyDirectoryEntry>,
    pub key_envelopes: Vec<WrappedStreamKey>,
    pub streams: Vec<EncryptedStreamSnapshot>,
    #[serde(default)]
    pub rebind_hub_url: Option<String>,
    #[serde(default)]
    pub recovery_wrap_pubkey_b64: Option<String>,
}

/// `POST /api/recovery/init`：仅在空白未初始化 Hub 开放。
/// 恢复 `.hub-secret.key`、飞书完整加密配置，签发新纪元证书 `TeamEpochCertificate(epoch+1)`
/// 授权本机全新生成的运行态签名子钥，并立即 `zeroize` 团队权威延续根私钥。
pub async fn recovery_init(
    State(hub): State<Hub>,
    Json(req): Json<RecoveryInitReq>,
) -> ApiResult {
    let mut db = hub.db();
    let initialized = is_hub_initialized(&db)?;
    let state = recovery_state(&db)?;
    // 中途断开的重建可以从头重来，写入都是覆盖式的
    if (initialized && state != "in_progress") || state == "finalized" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "当前 Hub 已初始化或已完成恢复，恢复入口已永久锁定".into(),
        ));
    }

    // 1. 强校验清单、SealedHubVault 与已解封载荷的一致性
    req.sealed_vault
        .verify_outer_hash()
        .map_err(|e| bad(&format!("SealedHubVault 外层哈希校验失败：{e}")))?;
    if req.manifest.team_id != req.sealed_vault.team_id
        || req.manifest.team_id != req.unlocked_vault.team_id
        || req.manifest.sealed_vault_sha256 != req.sealed_vault.cipher_sha256
    {
        return Err(bad("恢复请求中的清单、密文保险箱与载荷元数据不一致"));
    }

    // 2. 校验团队权威延续根私钥与 team_genesis_pubkey_b64 匹配，并生成本机全新运行态签名子钥
    let mut authority_seed = b64_decode_32(&req.unlocked_vault.team_authority_recovery_sk_b64)
        .map_err(|e| bad(&format!("team_authority_recovery_sk 无效：{e}")))?;
    let authority_key = Ed25519Key::from_seed(authority_seed);
    authority_seed.zeroize();

    if !req.manifest.team_genesis_pubkey_b64.is_empty()
        && authority_key.pubkey_b64() != req.manifest.team_genesis_pubkey_b64
    {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "ERR_CERT_CHAIN: 权威延续私钥与团队创世公钥不匹配，拒绝接管团队身份".into(),
        ));
    }

    // 3. 恢复 .hub-secret.key（原子写盘 0600 + 替换内存主密钥，零重启无缝恢复既有密文）
    let mut restored_master = b64_decode_32(&req.unlocked_vault.hub_secret_key_b64)
        .map_err(|e| bad(&format!("hub_secret_key 无效：{e}")))?;
    hub.cipher
        .replace_master_key(restored_master)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    restored_master.zeroize();

    // 以已恢复的 .hub-secret.key 重新加密 team_salt，确保后续 load_replica_meta 校验通过
    let mut fresh_salt = devpulse_core::crypto::random_key_32()
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let team_salt_enc = hub
        .cipher
        .encrypt("replica_team_salt", &b64_encode(&fresh_salt))
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    fresh_salt.zeroize();

    // 4. 为新 Hub 生成全新运行态签名子钥，签发 epoch + 1 证书（永久退役旧 Hub 签名子钥）
    let new_hub_key =
        Ed25519Key::generate().map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let new_hub_instance_id = format!("hub_{}", new_id());
    let new_epoch = req.manifest.team_epoch.saturating_add(1);
    let prev_cert_hash = req
        .prev_epoch_certs
        .last()
        .map(|c| c.cert_hash.clone())
        .unwrap_or_default();
    let now = now_ms();
    let new_epoch_cert = TeamEpochCertificate::issue(
        req.manifest.team_id.clone(),
        authority_key.pubkey_b64(),
        new_epoch,
        prev_cert_hash,
        new_hub_instance_id.clone(),
        new_hub_key.pubkey_b64(),
        req.key_directory
            .iter()
            .filter(|d| d.revoked_epoch.is_some())
            .map(|d| d.device_id.clone())
            .collect(),
        req.manifest.recovery_gen,
        now,
        "recovery_authority",
        "recovery_authority".into(),
        |d, p| authority_key.sign_domain(d, p),
    )
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    // 权威延续根密钥使用完毕即销毁
    drop(authority_key);

    // 5. 加密保存恢复的飞书完整密钥组（使用已恢复的 .hub-secret.key）与新 Hub 运行态签名子钥
    let app_secret_enc = match req.unlocked_vault.feishu.app_secret.as_deref() {
        Some(s) if !s.trim().is_empty() => Some(
            hub.cipher
                .encrypt(feishu::AAD_APP_SECRET, s.trim())
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?,
        ),
        _ => None,
    };
    let verify_enc = match req.unlocked_vault.feishu.verification_token.as_deref() {
        Some(s) if !s.trim().is_empty() => Some(
            hub.cipher
                .encrypt("verification_token", s.trim())
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?,
        ),
        _ => None,
    };
    let enc_key_enc = match req.unlocked_vault.feishu.encrypt_key.as_deref() {
        Some(s) if !s.trim().is_empty() => Some(
            hub.cipher
                .encrypt("encrypt_key", s.trim())
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?,
        ),
        _ => None,
    };
    let new_hub_sk_enc = hub
        .cipher
        .encrypt("replica_hub_signing_sk", &new_hub_key.seed_b64())
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE team_meta SET team_id=?1, updated_at=?2 WHERE id=1",
        params![req.manifest.team_id, now],
    )?;

    // 恢复飞书配置（零手工粘贴）
    let brand = if req.unlocked_vault.feishu.brand.trim().is_empty() {
        "feishu"
    } else {
        req.unlocked_vault.feishu.brand.trim()
    };
    tx.execute(
        "INSERT INTO feishu_config(
           id, app_id, app_secret_enc, verification_token_enc, encrypt_key_enc,
           ws_enabled, brand, updated_by, updated_at
         ) VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(id) DO UPDATE SET
           app_id=excluded.app_id,
           app_secret_enc=excluded.app_secret_enc,
           verification_token_enc=excluded.verification_token_enc,
           encrypt_key_enc=excluded.encrypt_key_enc,
           ws_enabled=excluded.ws_enabled,
           brand=excluded.brand,
           updated_by=excluded.updated_by,
           updated_at=excluded.updated_at",
        params![
            req.unlocked_vault.feishu.app_id,
            app_secret_enc,
            verify_enc,
            enc_key_enc,
            if req.unlocked_vault.feishu.ws_enabled { 1i64 } else { 0i64 },
            brand,
            req.unlocked_vault.updated_by_user_id,
            now
        ],
    )?;

    // 更新 replica_meta
    let wrap_pk = req
        .recovery_wrap_pubkey_b64
        .as_deref()
        .map(str::trim)
        .unwrap_or("");
    tx.execute(
        "UPDATE replica_meta
         SET team_genesis_pubkey=?1, team_epoch=?2, recovery_gen=?3, vault_seq=?4,
             team_salt_enc=?5, hub_instance_id=?6, hub_signing_sk_enc=?7, hub_signing_pubkey_b64=?8,
             recovery_wrap_pubkey=?9, fenced_readonly=0, updated_at=?10
         WHERE id=1",
        params![
            new_epoch_cert.team_genesis_pubkey_b64,
            new_epoch as i64,
            req.manifest.recovery_gen as i64,
            req.sealed_vault.vault_seq as i64,
            team_salt_enc,
            new_hub_instance_id,
            new_hub_sk_enc,
            new_hub_key.pubkey_b64(),
            wrap_pk,
            now
        ],
    )?;

    // 写入历史与最新纪元证书
    for cert in &req.prev_epoch_certs {
        let cj = serde_json::to_string(cert)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        tx.execute(
            "INSERT OR REPLACE INTO replica_epoch_certs(epoch, cert_hash, cert_json, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![cert.epoch as i64, cert.cert_hash, cj, now],
        )?;
    }
    let new_cert_json = serde_json::to_string(&new_epoch_cert)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    tx.execute(
        "INSERT OR REPLACE INTO replica_epoch_certs(epoch, cert_hash, cert_json, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![new_epoch as i64, new_epoch_cert.cert_hash, new_cert_json, now],
    )?;

    // 保存 SealedHubVault、流定义、密钥信封（含 L2 盲存私有项目信封）与原清单
    let vault_json = serde_json::to_string(&req.sealed_vault)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    tx.execute(
        "INSERT OR REPLACE INTO replica_vaults(vault_seq, team_epoch, recovery_gen, cipher_sha256, vault_json, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            req.sealed_vault.vault_seq as i64,
            req.sealed_vault.team_epoch as i64,
            req.sealed_vault.recovery_gen as i64,
            req.sealed_vault.cipher_sha256,
            vault_json,
            now
        ],
    )?;

    for env in &req.key_envelopes {
        let tier = serde_json::to_string(&env.enc_tier).unwrap_or_else(|_| "\"tek\"".into());
        let env_json = serde_json::to_string(&env.envelope)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        tx.execute(
            "INSERT OR REPLACE INTO replica_key_envelopes(stream_id, epoch, recipient_kind, recipient_id, enc_tier, envelope_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                env.stream_id,
                env.epoch as i64,
                env.recipient_kind,
                env.recipient_id,
                tier,
                env_json,
                now
            ],
        )?;
    }
    for stream in &req.streams {
        let tier = serde_json::to_string(&stream.enc_tier).unwrap_or_else(|_| "\"tek\"".into());
        let hashes_json = serde_json::to_string(&stream.blob_hashes)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        tx.execute(
            "INSERT OR REPLACE INTO replica_streams(blind_stream_id, enc_tier, stream_epoch, hub_seq, tip_event_hash, blob_hashes_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                stream.blind_stream_id,
                tier,
                stream.stream_epoch as i64,
                stream.hub_seq,
                stream.tip_event_hash,
                hashes_json,
                now
            ],
        )?;
    }

    let manifest_json = serde_json::to_string(&req.manifest)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    tx.execute(
        "INSERT INTO replica_manifests(team_epoch, vault_seq, manifest_json, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![req.manifest.team_epoch as i64, req.manifest.vault_seq as i64, manifest_json, now],
    )?;

    let staged_dir_json = serde_json::to_string(&req.key_directory)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    tx.execute(
        "INSERT INTO replica_recovery_state(id, state, staged_dir_json, rebind_hub_url, updated_at)
         VALUES (1, 'in_progress', ?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET
           state='in_progress', staged_dir_json=excluded.staged_dir_json,
           rebind_hub_url=excluded.rebind_hub_url, updated_at=excluded.updated_at",
        params![
            staged_dir_json,
            req.rebind_hub_url.unwrap_or_default(),
            now
        ],
    )?;

    tx.commit()?;

    Ok(Json(json!({
        "ok": true,
        "team_id": req.manifest.team_id,
        "new_epoch": new_epoch,
        "hub_instance_id": new_hub_instance_id,
        "hub_signing_pubkey_b64": new_hub_key.pubkey_b64(),
        "epoch_cert": new_epoch_cert,
        "feishu_app_id": req.unlocked_vault.feishu.app_id,
        "feishu_ws_enabled": req.unlocked_vault.feishu.ws_enabled,
    })))
}

#[derive(Deserialize)]
pub struct RecoveryImportBlobsReq {
    pub blobs: Vec<EncryptedCasBlob>,
}

/// `POST /api/recovery/import-blobs`：流式灌入全量 L1/L2 加密 CAS Blob，逐块验证密文 SHA-256。
pub async fn recovery_import_blobs(
    State(hub): State<Hub>,
    Json(req): Json<RecoveryImportBlobsReq>,
) -> ApiResult {
    let mut db = hub.db();
    if recovery_state(&db)? != "in_progress" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "当前未处于灾备恢复窗口，禁止导入密文块".into(),
        ));
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_ms();
    let mut imported = 0usize;
    for blob in &req.blobs {
        blob.verify_ciphertext_hash()
            .map_err(|e| bad(&format!("密文块完整性校验失败：{e}")))?;
        let tier = serde_json::to_string(&blob.enc_tier).unwrap_or_else(|_| "\"tek\"".into());
        tx.execute(
            "INSERT OR IGNORE INTO replica_blobs(cipher_sha256, plain_sha256, padded_cipher_len, enc_tier, ciphertext_b64, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                blob.cipher_sha256,
                blob.plain_sha256,
                blob.padded_cipher_len as i64,
                tier,
                blob.ciphertext_b64,
                now
            ],
        )?;
        imported += 1;
    }
    tx.commit()?;
    Ok(Json(json!({ "ok": true, "imported_blobs": imported })))
}

#[derive(Deserialize, Default)]
pub struct RecoveryImportEventsReq {
    /// 已在客户端解封的 L1 团队公开业务快照 JSON（与 `export_public_l1_payload` 同结构）。
    #[serde(default)]
    pub materialized_l1: Option<Value>,
    /// 可选：若恢复法定人数同步解封了 L2 私有项目兜底信封，可一并物化至 Hub SQLite 供原成员直查。
    #[serde(default)]
    pub materialized_l2_projects: Vec<Value>,
    /// 可选：已解封的 L2 双人私密胶囊。
    #[serde(default)]
    pub materialized_l2_capsules: Vec<Value>,
}

fn materialize_kb_entries(tx: &Connection, entries: &[Value]) -> Result<usize, ApiError> {
    let mut count = 0usize;
    let now = now_ms();
    for e in entries {
        let sha = e["content_sha256"].as_str().unwrap_or_default();
        let content = e["content"].as_str().unwrap_or_default();
        if sha.is_empty() {
            continue;
        }
        tx.execute(
            "INSERT OR IGNORE INTO hub_kb_blobs(content_sha256, content, byte_len, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![sha, content, content.len() as i64, now],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO hub_kb_entries(
               id, scope, project_id, env_key, source_branch, path, source_kind, title, category,
               policy, is_milestone, covers_json, tags_json, content_sha256, git_commit,
               source_ref, source_url, version, updated_by, created_at, updated_at, deleted_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
            params![
                e["id"].as_str().unwrap_or_default(),
                e["scope"].as_str().unwrap_or("project"),
                e["project_id"].as_str().unwrap_or(""),
                e["env_key"].as_str().unwrap_or(""),
                e["source_branch"].as_str(),
                e["path"].as_str().unwrap_or_default(),
                e["source_kind"].as_str().unwrap_or("manual"),
                e["title"].as_str().unwrap_or_default(),
                e["category"].as_str().unwrap_or("guide"),
                e["policy"].as_str().unwrap_or("normal"),
                e["is_milestone"].as_i64().unwrap_or(0),
                e["covers_json"].as_str().unwrap_or("[]"),
                e["tags_json"].as_str().unwrap_or("[]"),
                sha,
                e["git_commit"].as_str(),
                e["source_ref"].as_str(),
                e["source_url"].as_str(),
                e["version"].as_i64().unwrap_or(1),
                e["updated_by"].as_str().unwrap_or(""),
                e["created_at"].as_i64().unwrap_or(now),
                e["updated_at"].as_i64().unwrap_or(now),
                e["deleted_at"].as_i64(),
            ],
        )?;
        count += 1;
    }
    Ok(count)
}

pub(crate) fn materialize_capsules(tx: &Connection, capsules: &[Value], events: &[Value]) -> Result<usize, ApiError> {
    let mut count = 0usize;
    let now = now_ms();
    for c in capsules {
        // 旧版副本没有单独导出提单人与预留人，从来源快照里补回
        let meta: Value = c["source_meta_json"]
            .as_str()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(Value::Null);
        let identity = |key: &str| c[key].as_str().or_else(|| meta[key].as_str()).filter(|s| !s.is_empty());
        tx.execute(
            "INSERT OR REPLACE INTO capsules(
               id, no, from_user, to_user, title, body, project_remote, task_title, context_json,
               status, source_kind, source_ref, source_url, source_meta_json, claimed_at,
               created_at, updated_at, project_id, category,
               reporter_open_id, reporter_name, intended_assignee_open_id,
               parent_id, is_parent, subtask_seq, role_label, cancelled_with_parent
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27)",
            params![
                c["id"].as_str().unwrap_or_default(),
                c["no"].as_i64().unwrap_or(0),
                c["from_user"].as_str().unwrap_or_default(),
                c["to_user"].as_str(),
                c["title"].as_str().unwrap_or_default(),
                c["body"].as_str().unwrap_or_default(),
                c["project_remote"].as_str(),
                c["task_title"].as_str(),
                c["context_json"].as_str(),
                c["status"].as_str().unwrap_or("open"),
                c["source_kind"].as_str().unwrap_or("manual"),
                c["source_ref"].as_str(),
                c["source_url"].as_str(),
                c["source_meta_json"].as_str(),
                c["claimed_at"].as_i64(),
                c["created_at"].as_i64().unwrap_or(now),
                c["updated_at"].as_i64().unwrap_or(now),
                c["project_id"].as_str(),
                // 旧版副本没有类别字段，按标题前缀补齐
                c["category"]
                    .as_str()
                    .and_then(devpulse_core::capsule_category::parse_key)
                    .or_else(|| devpulse_core::capsule_category::from_title(c["title"].as_str().unwrap_or_default())),
                identity("reporter_open_id"),
                identity("reporter_name"),
                identity("intended_assignee_open_id"),
                c["parent_id"].as_str(),
                c["is_parent"].as_i64().unwrap_or(0),
                c["subtask_seq"].as_i64(),
                c["role_label"].as_str(),
                c["cancelled_with_parent"].as_i64().unwrap_or(0),
            ],
        )?;
        count += 1;
    }
    for ev in events {
        tx.execute(
            "INSERT OR IGNORE INTO capsule_events(id, capsule_id, user_id, kind, body, created_at)
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                ev["id"].as_str().unwrap_or_default(),
                ev["capsule_id"].as_str().unwrap_or_default(),
                ev["user_id"].as_str().unwrap_or_default(),
                ev["kind"].as_str().unwrap_or("comment"),
                ev["body"].as_str().unwrap_or_default(),
                ev["created_at"].as_i64().unwrap_or(now),
            ],
        )?;
    }
    Ok(count)
}

/// `POST /api/recovery/import-events`：重建物化业务 SQLite 索引与设备公钥目录。
pub async fn recovery_import_events(
    State(hub): State<Hub>,
    Json(req): Json<RecoveryImportEventsReq>,
) -> ApiResult {
    let mut db = hub.db();
    if recovery_state(&db)? != "in_progress" {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "当前未处于灾备恢复窗口，禁止导入业务投影".into(),
        ));
    }

    let staged_dir_json: String = db.query_row(
        "SELECT staged_dir_json FROM replica_recovery_state WHERE id=1",
        [],
        |r| r.get(0),
    )?;
    let staged_dir: Vec<KeyDirectoryEntry> = serde_json::from_str(&staged_dir_json)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = now_ms();
    let mut restored_users = 0usize;
    let mut restored_projects = 0usize;
    let mut restored_kb = 0usize;
    let mut restored_capsules = 0usize;

    if let Some(ref l1) = req.materialized_l1 {
        if let Some(name) = l1["team_meta"]["name"].as_str() {
            tx.execute(
                "UPDATE team_meta SET name=?1, updated_at=?2 WHERE id=1",
                params![name, now],
            )?;
        }
        if let Some(users) = l1["users"].as_array() {
            for u in users {
                tx.execute(
                    "INSERT OR REPLACE INTO users(id, username, display_name, password_hash, role, created_at, last_seen)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![
                        u["id"].as_str().unwrap_or_default(),
                        u["username"].as_str().unwrap_or_default(),
                        u["display_name"].as_str().unwrap_or_default(),
                        RECOVERED_PASSWORD_SENTINEL,
                        u["role"].as_str().unwrap_or("member"),
                        u["created_at"].as_i64().unwrap_or(now),
                        u["last_seen"].as_i64(),
                    ],
                )?;
                restored_users += 1;
            }
        }
        if let Some(dis) = l1["disabled_users"].as_array() {
            for uid in dis.iter().filter_map(Value::as_str) {
                tx.execute("INSERT OR IGNORE INTO disabled_users(user_id) VALUES (?1)", [uid])?;
            }
        }
        if let Some(owner) = l1["team_meta"]["owner_user_id"].as_str() {
            crate::owner::set_owner(&tx, owner)?;
        }
        // 旧快照没有超级管理员，按升级规则补齐
        crate::owner::backfill(&tx)?;
        if let Some(bindings) = l1["feishu_member_bindings"].as_array() {
            for b in bindings {
                tx.execute(
                    "INSERT OR REPLACE INTO feishu_member_bindings(
                       user_id, open_id, union_id, tenant_key, feishu_name, avatar_url, bound_at, updated_at
                     ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                    params![
                        b["user_id"].as_str().unwrap_or_default(),
                        b["open_id"].as_str().unwrap_or_default(),
                        b["union_id"].as_str(),
                        b["tenant_key"].as_str(),
                        b["feishu_name"].as_str().unwrap_or_default(),
                        b["avatar_url"].as_str(),
                        b["bound_at"].as_i64().unwrap_or(now),
                        b["updated_at"].as_i64().unwrap_or(now),
                    ],
                )?;
            }
        }
        if let Some(projs) = l1["projects"].as_array() {
            for p in projs {
                tx.execute(
                    "INSERT OR REPLACE INTO hub_projects(
                       id, slug, name, repo_key, sanitized_remote, visibility,
                       archived_at, created_by, created_at, updated_at
                     ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                    params![
                        p["id"].as_str().unwrap_or_default(),
                        p["slug"].as_str().unwrap_or_default(),
                        p["name"].as_str().unwrap_or_default(),
                        p["repo_key"].as_str(),
                        p["sanitized_remote"].as_str(),
                        p["visibility"].as_str().unwrap_or("team"),
                        p["archived_at"].as_i64(),
                        p["created_by"].as_str().unwrap_or_default(),
                        p["created_at"].as_i64().unwrap_or(now),
                        p["updated_at"].as_i64().unwrap_or(now),
                    ],
                )?;
                restored_projects += 1;
            }
        }
        if let Some(members) = l1["project_members"].as_array() {
            for m in members {
                tx.execute(
                    "INSERT OR REPLACE INTO hub_project_members(project_id, user_id, project_role, added_at)
                     VALUES (?1,?2,?3,?4)",
                    params![
                        m["project_id"].as_str().unwrap_or_default(),
                        m["user_id"].as_str().unwrap_or_default(),
                        m["project_role"].as_str().unwrap_or("developer"),
                        m["added_at"].as_i64().unwrap_or(now),
                    ],
                )?;
            }
        }
        if let Some(kbs) = l1["kb_entries"].as_array() {
            restored_kb += materialize_kb_entries(&tx, kbs)?;
        }
        let caps = l1["capsules"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let cevs = l1["capsule_events"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        restored_capsules += materialize_capsules(&tx, caps, cevs)?;

        if let Some(batches) = l1["requirement_batches"].as_array() {
            for b in batches {
                tx.execute(
                    "INSERT OR REPLACE INTO hub_requirement_batches(
                       id, project_id, title, source_kind, source_title, source_url,
                       binding_id, created_by, confirmed_at, created_at, updated_at
                     ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                    params![
                        b["id"].as_str().unwrap_or_default(),
                        b["project_id"].as_str().unwrap_or_default(),
                        b["title"].as_str().unwrap_or_default(),
                        b["source_kind"].as_str().unwrap_or("local_file"),
                        b["source_title"].as_str().unwrap_or_default(),
                        b["source_url"].as_str(),
                        b["binding_id"].as_str(),
                        b["created_by"].as_str().unwrap_or_default(),
                        b["confirmed_at"].as_i64().unwrap_or(now),
                        b["created_at"].as_i64().unwrap_or(now),
                        b["updated_at"].as_i64().unwrap_or(now),
                    ],
                )?;
            }
        }
        if let Some(items) = l1["requirement_items"].as_array() {
            for it in items {
                tx.execute(
                    "INSERT OR REPLACE INTO hub_requirement_items(
                       id, batch_id, project_id, code, title, description, acceptance_criteria_json,
                       source_quote, source_anchor, suggested_end, suggested_module, priority,
                       dispatch_mode, assignee_user_id, bitable_record_id, bitable_url,
                       bitable_status, bitable_error, capsule_id, capsule_no, created_at, updated_at
                     ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
                    params![
                        it["id"].as_str().unwrap_or_default(),
                        it["batch_id"].as_str().unwrap_or_default(),
                        it["project_id"].as_str().unwrap_or_default(),
                        it["code"].as_str().unwrap_or_default(),
                        it["title"].as_str().unwrap_or_default(),
                        it["description"].as_str().unwrap_or(""),
                        it["acceptance_criteria_json"].as_str().unwrap_or("[]"),
                        it["source_quote"].as_str().unwrap_or(""),
                        it["source_anchor"].as_str(),
                        it["suggested_end"].as_str().unwrap_or(""),
                        it["suggested_module"].as_str().unwrap_or(""),
                        it["priority"].as_str().unwrap_or("P1"),
                        it["dispatch_mode"].as_str().unwrap_or("pool"),
                        it["assignee_user_id"].as_str(),
                        it["bitable_record_id"].as_str(),
                        it["bitable_url"].as_str(),
                        it["bitable_status"].as_str().unwrap_or("skipped"),
                        it["bitable_error"].as_str(),
                        it["capsule_id"].as_str(),
                        it["capsule_no"].as_i64(),
                        it["created_at"].as_i64().unwrap_or(now),
                        it["updated_at"].as_i64().unwrap_or(now),
                    ],
                )?;
            }
        }
    }

    // 可选：L2 私有项目兜底物化（仍保留 L2 盲密文流与原成员信封）
    for l2p in &req.materialized_l2_projects {
        if let Some(p) = l2p.get("project").filter(|v| v.is_object()) {
            tx.execute(
                "INSERT OR REPLACE INTO hub_projects(
                   id, slug, name, repo_key, sanitized_remote, visibility,
                   archived_at, created_by, created_at, updated_at
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
                params![
                    p["id"].as_str().unwrap_or_default(),
                    p["slug"].as_str().unwrap_or_default(),
                    p["name"].as_str().unwrap_or_default(),
                    p["repo_key"].as_str(),
                    p["sanitized_remote"].as_str(),
                    p["visibility"].as_str().unwrap_or("private"),
                    p["archived_at"].as_i64(),
                    p["created_by"].as_str().unwrap_or_default(),
                    p["created_at"].as_i64().unwrap_or(now),
                    p["updated_at"].as_i64().unwrap_or(now),
                ],
            )?;
            restored_projects += 1;
        }
        if let Some(members) = l2p["project_members"].as_array() {
            for m in members {
                tx.execute(
                    "INSERT OR REPLACE INTO hub_project_members(project_id, user_id, project_role, added_at)
                     VALUES (?1,?2,?3,?4)",
                    params![
                        m["project_id"].as_str().unwrap_or_default(),
                        m["user_id"].as_str().unwrap_or_default(),
                        m["project_role"].as_str().unwrap_or("developer"),
                        m["added_at"].as_i64().unwrap_or(now),
                    ],
                )?;
            }
        }
        if let Some(kbs) = l2p["kb_entries"].as_array() {
            restored_kb += materialize_kb_entries(&tx, kbs)?;
        }
        let caps = l2p["capsules"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        let cevs = l2p["capsule_events"].as_array().map(Vec::as_slice).unwrap_or(&[]);
        restored_capsules += materialize_capsules(&tx, caps, cevs)?;
    }

    for l2c in &req.materialized_l2_capsules {
        if l2c["kind"]=="l2_rooms" {
            crate::mesh::restore(&tx,l2c)?;
            continue;
        }
        if matches!(l2c["kind"].as_str(),Some("l2_private_bot"|"l2_private_bot_v2")) {
            crate::private_bots::restore(&tx, l2c)?;
            continue;
        }
        if let Some(cap) = l2c.get("capsule").filter(|v| v.is_object()) {
            let cevs = l2c["capsule_events"].as_array().map(Vec::as_slice).unwrap_or(&[]);
            restored_capsules += materialize_capsules(&tx, std::slice::from_ref(cap), cevs)?;
        }
    }

    // 落库已暂存的设备公钥名册（此时 users 已恢复，满足外键约束）
    for d in &staged_dir {
        tx.execute(
            "INSERT OR REPLACE INTO replica_key_directory(
               device_id, user_id, signing_pubkey_b64, kex_pubkey_b64,
               added_epoch, revoked_epoch, created_at, updated_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?7)",
            params![
                d.device_id,
                d.user_id,
                d.signing_pubkey_b64,
                d.kex_pubkey_b64,
                d.added_epoch as i64,
                d.revoked_epoch.map(|v| v as i64),
                now
            ],
        )?;
    }

    tx.commit()?;

    Ok(Json(json!({
        "ok": true,
        "restored_users": restored_users,
        "restored_projects": restored_projects,
        "restored_kb_entries": restored_kb,
        "restored_capsules": restored_capsules,
    })))
}

#[derive(Deserialize, Default)]
pub struct RecoveryFinalizeReq {
    #[serde(default)]
    pub rebind_hub_url: Option<String>,
    /// 重建后成员密码不可恢复：为每位未停用成员生成新的随机密码，只在本次响应中返回。
    #[serde(default)]
    pub issue_passwords: bool,
    /// 恢复授权私钥：提供后立即为新中心重新封存密钥库并生成首份快照，备份可继续使用。
    #[serde(default)]
    pub authority_sk_b64: Option<String>,
    /// 测试环境可传 `false` 跳过真实外网飞书 WS 拨号，生产默认 `true` 自动重连飞书长连接。
    #[serde(default)]
    pub auto_connect_feishu: Option<bool>,
}

/// `POST /api/recovery/finalize`：校验密文块完整、锁定恢复入口、作废旧令牌/邀请码并签发重绑口令。
pub async fn recovery_finalize(
    State(hub): State<Hub>,
    Json(req): Json<RecoveryFinalizeReq>,
) -> ApiResult {
    let (accounts, rebind_uri, epoch_cert, should_sync_ws) = {
        let mut db = hub.db();
        if recovery_state(&db)? != "in_progress" {
            return Err(ApiError(
                StatusCode::FORBIDDEN,
                "当前未处于灾备恢复窗口，无法 finalize".into(),
            ));
        }
        if !is_hub_initialized(&db)? {
            return Err(bad("尚未导入成员名册，请先调用 /api/recovery/import-events"));
        }

        // 校验每个流声明的所有加密块均已灌入 replica_blobs（完整度门禁）
        let mut st = db.prepare("SELECT blind_stream_id, blob_hashes_json FROM replica_streams")?;
        let stream_rows: Vec<(String, String)> = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(st);
        for (sid, hashes_json) in stream_rows {
            let hashes: Vec<String> = serde_json::from_str(&hashes_json)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            for h in hashes {
                let exists: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM replica_blobs WHERE cipher_sha256=?1)",
                    [&h],
                    |r| r.get(0),
                )?;
                if !exists {
                    return Err(bad(&format!("流 {sid} 缺失加密块 {h}，无法完成恢复")));
                }
            }
        }

        let meta = replica::load_replica_meta(&db, &hub.cipher)?;
        let cert_json: String = db.query_row(
            "SELECT cert_json FROM replica_epoch_certs WHERE epoch=?1",
            [meta.team_epoch as i64],
            |r| r.get(0),
        )?;
        let epoch_cert: TeamEpochCertificate = serde_json::from_str(&cert_json)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        let stored_url: String = db
            .query_row(
                "SELECT rebind_hub_url FROM replica_recovery_state WHERE id=1",
                [],
                |r| r.get(0),
            )
            .unwrap_or_default();
        let final_url = req
            .rebind_hub_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&stored_url)
            .to_string();

        let rebind = RebindInvite::issue(final_url, epoch_cert.clone(), &meta.hub_signing_key)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let rebind_uri = rebind
            .to_uri()
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // 作废一切旧会话令牌与旧邀请码
        tx.execute("DELETE FROM pairing_codes", [])?;
        tx.execute("DELETE FROM tokens", [])?;
        tx.execute("DELETE FROM invites", [])?;
        tx.execute("DELETE FROM login_failures", [])?;
        tx.execute(
            "UPDATE replica_recovery_state SET state='finalized', staged_dir_json='[]', updated_at=?1 WHERE id=1",
            [now_ms()],
        )?;
        let mut accounts = Vec::new();
        if req.issue_passwords {
            let users: Vec<(String, String, String, String)> = tx
                .prepare("SELECT id, username, display_name, role FROM users WHERE id NOT IN (SELECT user_id FROM disabled_users) ORDER BY role, username")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<Result<_, _>>()?;
            for (id, username, display_name, role) in users {
                let raw = random_bytes::<12>().map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                let password: String = raw.iter().map(|b| format!("{b:02x}")).collect();
                tx.execute("UPDATE users SET password_hash=?1 WHERE id=?2", params![crate::hash_password(&password)?, id])?;
                accounts.push(json!({"username": username, "display_name": display_name, "role": role, "password": password}));
            }
        }
        if let Some(sk) = &req.authority_sk_b64 {
            let seed = b64_decode_32(sk).map_err(|_| bad("恢复授权无效"))?;
            if Ed25519Key::from_seed(seed).pubkey_b64() != meta.team_genesis_pubkey {
                return Err(ApiError(StatusCode::FORBIDDEN, "恢复授权与团队不匹配".into()));
            }
            crate::backup::seal_and_snapshot(&tx, &hub.cipher, seed, &meta.recovery_wrap_pubkey, "recovery".into())?;
        }
        tx.commit()?;

        (accounts, rebind_uri, epoch_cert, req.auto_connect_feishu.unwrap_or(true))
    };

    if should_sync_ws {
        hub.sync_feishu_ws();
    }

    Ok(Json(json!({
        "ok": true,
        "locked": true,
        "accounts": accounts,
        "rebind_uri": rebind_uri,
        "epoch_cert": epoch_cert,
    })))
}

// ============================================================================
// 老设备免密挑战-响应归队（无需 password_hash）
// ============================================================================

#[derive(Deserialize)]
pub struct DeviceChallengeReq {
    pub device_id: String,
}

/// `POST /api/auth/device-challenge`：为名册中未吊销的既有设备签发一次性随机挑战。
pub async fn device_challenge(
    State(hub): State<Hub>,
    Json(req): Json<DeviceChallengeReq>,
) -> ApiResult {
    let device_id = req.device_id.trim();
    if device_id.is_empty() {
        return Err(bad("缺少 device_id"));
    }
    let db = hub.db();
    let meta = replica::load_replica_meta(&db, &hub.cipher)?;
    if meta.fenced_readonly {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "当前 Hub 已处于防脑裂只读隔离态".into(),
        ));
    }
    let row: Option<(String, Option<i64>)> = db
        .query_row(
            "SELECT d.user_id, d.revoked_epoch
             FROM replica_key_directory d
             JOIN users u ON u.id = d.user_id
             WHERE d.device_id=?1 AND u.id NOT IN (SELECT user_id FROM disabled_users)",
            [device_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((user_id, revoked_epoch)) = row else {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "设备未登记或成员已停用".into()));
    };
    if revoked_epoch.is_some() {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "该设备已被吊销，请重新邀请加入".into()));
    }

    let nonce = random_bytes::<32>()
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let challenge_id = new_id();
    let nonce_b64 = b64_encode(&nonce);
    let expires_at = now_ms() + CHALLENGE_TTL_MS;
    db.execute(
        "DELETE FROM replica_auth_challenges WHERE expires_at <= ?1",
        [now_ms()],
    )?;
    db.execute(
        "INSERT INTO replica_auth_challenges(challenge_id, device_id, user_id, nonce_b64, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![challenge_id, device_id, user_id, nonce_b64, expires_at],
    )?;

    Ok(Json(json!({
        "challenge_id": challenge_id,
        "nonce_b64": nonce_b64,
        "expires_at": expires_at,
        "team_epoch": meta.team_epoch,
    })))
}

#[derive(Deserialize)]
pub struct DeviceVerifyReq {
    pub challenge_id: String,
    pub device_id: String,
    pub signature_b64: String,
    #[serde(default)]
    pub device_label: Option<String>,
}

/// `POST /api/auth/device-verify`：验签设备 Ed25519 挑战签名，签发新 `dph_*` 会话令牌（0 密码哈希）。
pub async fn device_verify(
    State(hub): State<Hub>,
    Json(req): Json<DeviceVerifyReq>,
) -> ApiResult {
    let db = hub.db();
    let now = now_ms();
    let ch: Option<(String, String, String, i64)> = db
        .query_row(
            "SELECT device_id, user_id, nonce_b64, expires_at
             FROM replica_auth_challenges WHERE challenge_id=?1",
            [&req.challenge_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((dev_id, user_id, nonce_b64, expires_at)) = ch else {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "挑战已失效或不存在".into()));
    };
    // 一次性消耗挑战防重放
    db.execute(
        "DELETE FROM replica_auth_challenges WHERE challenge_id=?1",
        [&req.challenge_id],
    )?;
    if expires_at <= now || dev_id != req.device_id {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "挑战已过期或设备不匹配".into()));
    }

    let pk_row: Option<(String, Option<i64>)> = db
        .query_row(
            "SELECT signing_pubkey_b64, revoked_epoch FROM replica_key_directory WHERE device_id=?1 AND user_id=?2",
            params![dev_id, user_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((signing_pk, revoked)) = pk_row else {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "设备公钥不存在".into()));
    };
    if revoked.is_some() {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "该设备已被吊销".into()));
    }

    let msg = format!("{}:{}:{}", req.challenge_id, dev_id, nonce_b64);
    verify_ed25519_domain(&signing_pk, DEVICE_AUTH_DOMAIN, msg.as_bytes(), &req.signature_b64)
        .map_err(|_| ApiError(StatusCode::UNAUTHORIZED, "设备签名校验失败".into()))?;

    let user: User = db
        .query_row(
            "SELECT id, username, display_name, role FROM users
             WHERE id=?1 AND id NOT IN (SELECT user_id FROM disabled_users)",
            [&user_id],
            |r| {
                Ok(User {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    display_name: r.get(2)?,
                    role: r.get(3)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| ApiError(StatusCode::UNAUTHORIZED, "成员已停用或不存在".into()))?;

    let token = hub.issue_token(&db, &user.id, req.device_label.as_deref().or(Some(&dev_id)))?;
    let (team_id, team_name) = projects::load_team_meta(&db)?;
    let meta = replica::load_replica_meta(&db, &hub.cipher)?;

    Ok(Json(json!({
        "token": token,
        "user": user.json(),
        "team_id": team_id,
        "team_name": team_name,
        "team_epoch": meta.team_epoch,
        "hub_instance_id": meta.hub_instance_id,
        "hub_signing_pubkey_b64": meta.hub_signing_pubkey_b64,
    })))
}

// ============================================================================
// 防脑裂旧 Hub 自锁围栏 & 成员/管理员离职轮换核销
// ============================================================================

#[derive(Deserialize)]
pub struct FencingCheckReq {
    pub epoch_cert: TeamEpochCertificate,
}

/// `POST /api/replica/fencing-check`：若旧 Hub 见到经创世权威签发的更高纪元证书，立即自锁 `fenced_readonly` 并断开飞书连接。
pub async fn fencing_check(
    State(hub): State<Hub>,
    Json(req): Json<FencingCheckReq>,
) -> ApiResult {
    let (fenced, local_epoch, higher_epoch) = {
        let db = hub.db();
        let meta = replica::load_replica_meta(&db, &hub.cipher)?;
        let (team_id, _) = projects::load_team_meta(&db)?;
        if req.epoch_cert.team_id != team_id {
            return Err(bad("纪元证书不属于当前团队"));
        }
        if meta.team_genesis_pubkey.is_empty() {
            return Err(bad("当前 Hub 尚未配置创世公钥"));
        }
        req.epoch_cert
            .verify_with_pubkey(&meta.team_genesis_pubkey)
            .map_err(|e| ApiError(StatusCode::FORBIDDEN, format!("纪元证书验签失败：{e}")))?;

        if req.epoch_cert.epoch > meta.team_epoch {
            db.execute(
                "UPDATE replica_meta SET fenced_readonly=1, updated_at=?1 WHERE id=1",
                [now_ms()],
            )?;
            (true, meta.team_epoch, req.epoch_cert.epoch)
        } else {
            (false, meta.team_epoch, req.epoch_cert.epoch)
        }
    };

    if fenced {
        hub.bot.shutdown();
        hub.stream.disconnect_all();
    }

    Ok(Json(json!({
        "fenced": fenced,
        "local_epoch": local_epoch,
        "observed_epoch": higher_epoch,
    })))
}

#[derive(Deserialize)]
pub struct OffboardRotateReq {
    pub target_user_id: String,
    #[serde(default)]
    pub was_admin_or_custodian: bool,
    #[serde(default)]
    pub feishu_secret_reset_confirmed: bool,
    #[serde(default)]
    pub new_recovery_wrap_pubkey_b64: Option<String>,
    #[serde(default)]
    pub new_epoch_cert: Option<TeamEpochCertificate>,
}

/// `POST /api/replica/offboard/rotate`：成员或管理员/持片骨干离职后的纪元轮换、设备吊销与核销清单。
pub async fn offboard_rotate(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<OffboardRotateReq>,
) -> ApiResult {
    let actor = hub.auth(&headers)?;
    require_admin(&actor)?;
    if actor.id == req.target_user_id {
        return Err(bad("不能对自己执行离职轮换"));
    }

    let (checklist, revoked_devices, new_hub_pubkey) = {
        let mut db = hub.db();
        let meta = replica::load_replica_meta(&db, &hub.cipher)?;
        let new_epoch = meta.team_epoch.saturating_add(1);
        let now = now_ms();

        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // 吊销设备与令牌等同停用，须在写事务内复核角色
        let actor = hub.auth_db(&tx, &headers)?;
        require_admin(&actor)?;
        crate::owner::guard_target(&tx, &actor, &req.target_user_id)?;
        crate::audit::log(&tx, &actor, "member.offboard", ("user", &req.target_user_id), None, json!({}))?;
        let mut dev_st = tx.prepare(
            "SELECT device_id FROM replica_key_directory WHERE user_id=?1 AND revoked_epoch IS NULL",
        )?;
        let revoked_devices: Vec<String> = dev_st
            .query_map([&req.target_user_id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(dev_st);

        tx.execute(
            "UPDATE replica_key_directory SET revoked_epoch=?1, updated_at=?2 WHERE user_id=?3 AND revoked_epoch IS NULL",
            params![new_epoch as i64, now, req.target_user_id],
        )?;
        tx.execute("DELETE FROM pairing_codes WHERE user_id=?1", [&req.target_user_id])?;
        tx.execute("DELETE FROM tokens WHERE user_id=?1", [&req.target_user_id])?;

        // 管理员或持片骨干离职：强制推进 recovery_gen + 1，并轮换全新 Hub 运行态签名子钥以作废旧快照内 Hub 签名密钥
        let (new_recovery_gen, next_hub_pubkey, next_hub_sk_enc, old_hub_key_retired) =
            if req.was_admin_or_custodian {
                let next_gen = meta.recovery_gen.saturating_add(1);
                let fresh_hub_key = Ed25519Key::generate()
                    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                let fresh_sk_enc = hub
                    .cipher
                    .encrypt("replica_hub_signing_sk", &fresh_hub_key.seed_b64())
                    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
                (Some(next_gen), fresh_hub_key.pubkey_b64(), Some(fresh_sk_enc), true)
            } else {
                (None, meta.hub_signing_pubkey_b64.clone(), None, false)
            };

        let effective_gen = new_recovery_gen.unwrap_or(meta.recovery_gen);
        let effective_wrap = req
            .new_recovery_wrap_pubkey_b64
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&meta.recovery_wrap_pubkey);

        if let Some(ref sk_enc) = next_hub_sk_enc {
            tx.execute(
                "UPDATE replica_meta
                 SET team_epoch=?1, recovery_gen=?2, hub_signing_sk_enc=?3, hub_signing_pubkey_b64=?4,
                     recovery_wrap_pubkey=?5, updated_at=?6
                 WHERE id=1",
                params![
                    new_epoch as i64,
                    effective_gen as i64,
                    sk_enc,
                    next_hub_pubkey,
                    effective_wrap,
                    now
                ],
            )?;
        } else {
            tx.execute(
                "UPDATE replica_meta SET team_epoch=?1, updated_at=?2 WHERE id=1",
                params![new_epoch as i64, now],
            )?;
        }

        if let Some(ref cert) = req.new_epoch_cert {
            let cj = serde_json::to_string(cert)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            tx.execute(
                "INSERT OR REPLACE INTO replica_epoch_certs(epoch, cert_hash, cert_json, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![cert.epoch as i64, cert.cert_hash, cj, now],
            )?;
        }

        // 删除已吊销设备的旧流密钥信封
        let revoked_set: HashSet<&str> = revoked_devices.iter().map(String::as_str).collect();
        for did in &revoked_set {
            tx.execute(
                "DELETE FROM replica_key_envelopes WHERE recipient_kind='device' AND recipient_id=?1",
                [did],
            )?;
        }

        let has_feishu = feishu::load_stored_config(&tx)
            .map(|c| !c.app_id.trim().is_empty())
            .unwrap_or(false);

        let mut guidance = Vec::new();
        if req.was_admin_or_custodian {
            guidance.push(format!(
                "已推进团队纪元至 epoch={new_epoch} 并退役旧 Hub 运行态签名子钥"
            ));
            guidance.push(format!(
                "已推进恢复代数至 recovery_gen={effective_gen}，请重分发新版 Shamir 分片与 256-bit 恢复主口令卡"
            ));
            if has_feishu && !req.feishu_secret_reset_confirmed {
                guidance.push(
                    "高危必做：请立即前往飞书开放平台重置 App Secret 与 Encrypt Key，保存新配置并生成新版 SealedHubVault，以使旧快照内飞书密钥失效".into(),
                );
            }
        } else {
            guidance.push(format!(
                "已吊销成员设备 {:?} 并推进至 epoch={new_epoch}；联网端收到吊销回执将自动粉碎本地密钥环与副本目录，无需改动飞书后台",
                revoked_devices
            ));
        }

        let checklist = OffboardingChecklist {
            offboarded_user_id: req.target_user_id.clone(),
            was_admin_or_custodian: req.was_admin_or_custodian,
            epoch_bumped_to: new_epoch,
            recovery_gen_bumped_to: new_recovery_gen,
            require_feishu_secret_reset: req.was_admin_or_custodian && has_feishu,
            feishu_secret_reset_confirmed: req.feishu_secret_reset_confirmed,
            old_hub_signing_key_retired: old_hub_key_retired,
            guidance,
        };

        tx.commit()?;
        (checklist, revoked_devices, next_hub_pubkey)
    };

    hub.stream.disconnect_user(&req.target_user_id);

    Ok(Json(json!({
        "ok": true,
        "revoked_devices": revoked_devices,
        "new_hub_signing_pubkey_b64": new_hub_pubkey,
        "checklist_complete": checklist.is_complete(),
        "checklist": checklist,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_core::crypto::{DeviceKeyPair, b64_encode, random_key_32};
    use devpulse_core::replica::{
        FullSnapshotBundle, HubFeishuVaultSecrets, LocalReplicaStore, RecoveryMasterCard,
        RecoveryRootKeys, combine_secret_shamir, derive_recovery_card_kek_unchecked_cost,
        split_secret_shamir, verify_snapshot_bundle,
    };
    use std::collections::HashMap;

    #[test]
    fn backup_round_trip_keeps_reporter_and_reserved_assignee() {
        let src = Hub::open(std::path::Path::new(":memory:")).unwrap();
        src.db()
            .execute(
                "INSERT INTO capsules(id,no,from_user,title,body,status,source_kind,source_meta_json,reporter_open_id,reporter_name,intended_assignee_open_id,created_at,updated_at)
                 VALUES ('c1',1,'feishu-sync','t','b','pool','feishu_record','{}','ou_rep','小美','ou_dev',1,1)",
                [],
            )
            .unwrap();
        let payload = crate::replica::export_public_l1_payload(&src.db(), &Default::default()).unwrap();
        let mut caps = payload["capsules"].as_array().unwrap().clone();
        // 旧版副本：没有单独字段，只有来源快照
        caps.push(json!({
            "id": "c2", "no": 2, "from_user": "feishu-sync", "title": "t", "status": "pool",
            "source_meta_json": r#"{"reporter_open_id":"ou_old","reporter_name":"老单","intended_assignee_open_id":null}"#,
        }));
        let dst = Hub::open(std::path::Path::new(":memory:")).unwrap();
        materialize_capsules(&dst.db(), &caps, &[]).unwrap();
        let read = |id: &str| -> (Option<String>, Option<String>, Option<String>) {
            dst.db()
                .query_row(
                    "SELECT reporter_open_id,reporter_name,intended_assignee_open_id FROM capsules WHERE id=?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap()
        };
        assert_eq!(read("c1"), (Some("ou_rep".into()), Some("小美".into()), Some("ou_dev".into())));
        assert_eq!(read("c2"), (Some("ou_old".into()), Some("老单".into()), None));
    }

    async fn spawn_test_hub(hub: Hub) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = crate::app(hub);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (format!("http://{addr}"), handle)
    }

    async fn call_json(
        base: &str,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let client = reqwest::Client::new();
        let m = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let mut req = client.request(m, format!("{base}{uri}"));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.unwrap();
        let status = StatusCode::from_u16(resp.status().as_u16()).unwrap();
        let val = resp.json::<Value>().await.unwrap_or(json!({}));
        (status, val)
    }

    #[tokio::test]
    async fn one_click_rebuild_via_shamir_and_recovery_card_restores_feishu_l2_and_device_auth() {
        // 1. Setup Hub-A on real temp dir so .hub-secret.key persistence is also verified!
        let dir_a = std::env::temp_dir().join(format!("dp_hub_a_{}", uuid::Uuid::new_v4()));
        let dir_b = std::env::temp_dir().join(format!("dp_hub_b_{}", uuid::Uuid::new_v4()));
        let pm1_data = std::env::temp_dir().join(format!("dp_pm1_r1_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::create_dir_all(&pm1_data).unwrap();

        let hub_a = Hub::open(&dir_a.join("hub.db")).unwrap();
        let (url_a, srv_a) = spawn_test_hub(hub_a.clone()).await;

        let (st, admin_res) = call_json(
            &url_a,
            "POST",
            "/api/setup",
            None,
            Some(json!({
                "username": "admin_r1",
                "display_name": "Admin",
                "password": "fake_password_admin_r1",
                "team_name": "R1 Recovery Team"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{admin_res}");
        let admin_tok = admin_res["token"].as_str().unwrap().to_string();
        let admin_id = admin_res["user"]["id"].as_str().unwrap().to_string();
        let team_id = admin_res["team_id"].as_str().unwrap().to_string();

        let (st, inv) = call_json(
            &url_a,
            "POST",
            "/api/invites",
            Some(&admin_tok),
            Some(json!({"role": "member", "max_uses": 5, "ttl_hours": 24})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let code = inv["invite"]["code"].as_str().unwrap().to_string();

        let (st, dev2_res) = call_json(
            &url_a,
            "POST",
            "/api/register",
            None,
            Some(json!({"invite_code": code, "username": "dev2_r1", "display_name": "Dev2", "password": "fake_password_dev2_r1"})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let dev2_tok = dev2_res["token"].as_str().unwrap().to_string();
        let dev2_id = dev2_res["user"]["id"].as_str().unwrap().to_string();

        let (st, pm1_res) = call_json(
            &url_a,
            "POST",
            "/api/register",
            None,
            Some(json!({"invite_code": code, "username": "pm1_r1", "display_name": "PM1", "password": "fake_password_pm1_r1"})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let pm1_tok = pm1_res["token"].as_str().unwrap().to_string();

        // Generate recovery root (Shamir 2-of-3 + 256-bit recovery card!)
        let root_keys = RecoveryRootKeys::generate().unwrap();
        let genesis_pk = root_keys.authority_pubkey_b64();
        let shares = split_secret_shamir(root_keys.master_seed(), &team_id, 1, 2, 3).unwrap();
        let card = RecoveryMasterCard::generate(&team_id, 1).unwrap();
        let card_salt = random_key_32().unwrap();
        let card_kek =
            derive_recovery_card_kek_unchecked_cost(card.formatted(), &card_salt, 8192, 1, 1)
                .unwrap();

        let admin_kp = DeviceKeyPair::generate().unwrap();
        let dev2_kp = DeviceKeyPair::generate().unwrap();
        let pm1_kp = DeviceKeyPair::generate().unwrap();

        let (st, reg_a) = call_json(
            &url_a,
            "POST",
            "/api/replica/devices/register",
            Some(&admin_tok),
            Some(json!({
                "device_id": "dev_admin_r1",
                "signing_pubkey_b64": admin_kp.signing_pubkey_b64(),
                "kex_pubkey_b64": admin_kp.kex_pubkey_b64(),
                "team_genesis_pubkey_b64": genesis_pk,
                "recovery_wrap_pubkey_b64": root_keys.recovery_wrap_pubkey_b64()
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let hub_a_inst = reg_a["hub_instance_id"].as_str().unwrap().to_string();
        let hub_a_pk = reg_a["hub_signing_pubkey_b64"].as_str().unwrap().to_string();

        for (tok, did, kp) in [
            (&dev2_tok, "dev_dev2_r1", &dev2_kp),
            (&pm1_tok, "dev_pm1_r1", &pm1_kp),
        ] {
            let (st, _) = call_json(
                &url_a,
                "POST",
                "/api/replica/devices/register",
                Some(tok),
                Some(json!({
                    "device_id": did,
                    "signing_pubkey_b64": kp.signing_pubkey_b64(),
                    "kex_pubkey_b64": kp.kex_pubkey_b64(),
                })),
            )
            .await;
            assert_eq!(st, StatusCode::OK);
        }

        // Create open + private project (Dev2 only!)
        let (st, open_p) = call_json(
            &url_a,
            "POST",
            "/api/projects",
            Some(&admin_tok),
            Some(json!({"name": "open-r1", "visibility": "team"})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let open_pid = open_p["project"]["id"].as_str().unwrap().to_string();

        let (st, priv_p) = call_json(
            &url_a,
            "POST",
            "/api/projects",
            Some(&admin_tok),
            Some(json!({"name": "priv-r1", "visibility": "private"})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let priv_pid = priv_p["project"]["id"].as_str().unwrap().to_string();
        call_json(
            &url_a,
            "POST",
            &format!("/api/projects/{priv_pid}/members"),
            Some(&admin_tok),
            Some(json!({"user_id": dev2_id, "project_role": "maintainer"})),
        )
        .await;
        call_json(
            &url_a,
            "DELETE",
            &format!("/api/projects/{priv_pid}/members/{admin_id}"),
            Some(&admin_tok),
            None,
        )
        .await;

        call_json(
            &url_a,
            "POST",
            "/api/kb/entries",
            Some(&admin_tok),
            Some(json!({"scope": "project", "project_id": open_pid, "path": "open.md", "title": "Open", "content": "OPEN_R1_DOC"})),
        )
        .await;
        call_json(
            &url_a,
            "POST",
            "/api/kb/entries",
            Some(&dev2_tok),
            Some(json!({"scope": "project", "project_id": priv_pid, "path": "priv.md", "title": "Priv", "content": "DEV2_PRIV_R1_EXACT_TEXT"})),
        )
        .await;

        // Seal L3 Vault with BOTH Shamir quorum AND 256-bit recovery card channels!
        let vault_payload = HubVaultInnerPayload {
            v: 1,
            team_id: team_id.clone(),
            team_epoch: 1,
            recovery_gen: 1,
            vault_seq: 1,
            feishu: HubFeishuVaultSecrets {
                app_id: "cli_fake_r1_feishu".into(),
                app_secret: Some("fake_feishu_secret_r1_auto_restore".into()),
                verification_token: Some("fake_verify_r1".into()),
                encrypt_key: Some("fake_encrypt_r1".into()),
                ws_enabled: true,
                brand: "feishu".into(),
            },
            hub_secret_key_b64: b64_encode(&hub_a.cipher.export_master_key()),
            team_authority_recovery_sk_b64: root_keys.authority_signing_key().seed_b64(),
            prev_hub_signing_pubkey_b64: hub_a_pk.clone(),
            updated_by_user_id: admin_id.clone(),
            updated_by_device_id: "dev_admin_r1".into(),
            updated_at_ms: now_ms(),
        };
        let sealed_vault = SealedHubVault::seal(
            &vault_payload,
            &genesis_pk,
            &admin_kp,
            Some(&root_keys.recovery_wrap_pubkey_b64()),
            Some((&card_kek, &card_salt, 8192, 1, 1)),
        )
        .unwrap();

        let (st, _) = call_json(
            &url_a,
            "POST",
            "/api/replica/snapshot/build",
            Some(&admin_tok),
            Some(json!({
                "sealed_vault": sealed_vault,
                "recovery_wrap_pubkey_b64": root_keys.recovery_wrap_pubkey_b64()
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // PM1 (non-admin, NOT in priv-r1) syncs full encrypted snapshot locally
        let (st, snap_res) = call_json(&url_a, "GET", "/api/replica/snapshot", Some(&pm1_tok), None).await;
        assert_eq!(st, StatusCode::OK);
        let bundle_a: FullSnapshotBundle = serde_json::from_value(snap_res["bundle"].clone()).unwrap();

        let mut pm1_store = LocalReplicaStore::open(&pm1_data, &team_id).unwrap();
        let mut signers = HashMap::new();
        signers.insert(hub_a_inst, hub_a_pk);
        let mut admins = HashMap::new();
        admins.insert("dev_admin_r1".to_string(), admin_kp.signing_pubkey_b64());
        pm1_store.ingest_snapshot_bundle(&bundle_a, &signers, &admins).unwrap();

        // 2. DESTROY Hub-A completely (stop server & physically delete dir_a)!
        srv_a.abort();
        let _ = srv_a.await;
        drop(hub_a);
        std::fs::remove_dir_all(&dir_a).unwrap();
        assert!(!dir_a.exists());

        // 3. Spin up brand-new empty Hub-B and rebuild from PM1's local snapshot!
        let hub_b = Hub::open(&dir_b.join("hub.db")).unwrap();
        let (url_b, _srv_b) = spawn_test_hub(hub_b.clone()).await;

        let (st, status_res) = call_json(&url_b, "GET", "/api/recovery/status", None, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(status_res["recovery_open"], true);

        let exported = pm1_store.export_latest_snapshot_bundle().unwrap();

        // Unlock L3 via Shamir 2-of-3 (shares[1] + shares[2], WITHOUT Admin's share[0]!)
        let combined_seed = combine_secret_shamir(&[shares[1].clone(), shares[2].clone()]).unwrap();
        let recovered_root = RecoveryRootKeys::from_master_seed(combined_seed).unwrap();
        let (rep_q, unlocked_q) = verify_snapshot_bundle(
            &exported,
            &signers,
            &admins,
            1,
            Some(recovered_root.recovery_wrap_secret()),
            None,
        )
        .unwrap();
        assert!(rep_q.layer2_vault_inner_admin_sig_ok);
        let unlocked_payload = unlocked_q.unwrap();

        // Also verify standalone 256-bit recovery card channel unlocks the exact same payload!
        let (rep_c, unlocked_c) =
            verify_snapshot_bundle(&exported, &signers, &admins, 1, None, Some(&card_kek)).unwrap();
        assert!(rep_c.layer2_vault_inner_admin_sig_ok);
        assert_eq!(unlocked_c.unwrap().feishu, unlocked_payload.feishu);

        // Decrypt L1 (and L2 via recovery root) to materialize into Hub-B
        let mut l1_val: Option<Value> = None;
        let mut l2_projs: Vec<Value> = Vec::new();
        for s in &exported.streams {
            if let Some(env) = exported
                .key_envelopes
                .iter()
                .find(|e| e.stream_id == s.blind_stream_id && e.recipient_kind == "recovery_root")
            {
                let key = env
                    .unwrap_with_x25519_secret(&team_id, recovered_root.recovery_wrap_secret())
                    .unwrap();
                let blob = exported
                    .blobs
                    .iter()
                    .find(|b| b.cipher_sha256 == s.blob_hashes[0])
                    .unwrap();
                let pt = blob.open(&key, s.blind_stream_id.as_bytes()).unwrap();
                let v: Value = serde_json::from_slice(&pt).unwrap();
                if v["kind"] == "l1_team_public" {
                    l1_val = Some(v);
                } else if v["kind"] == "l2_private_project" {
                    l2_projs.push(v);
                }
            }
        }

        // POST /api/recovery/init -> import-blobs -> import-events -> finalize
        let (st, init_res) = call_json(
            &url_b,
            "POST",
            "/api/recovery/init",
            None,
            Some(json!({
                "manifest": exported.manifest,
                "sealed_vault": exported.sealed_vault,
                "unlocked_vault": unlocked_payload,
                "key_directory": exported.key_directory,
                "key_envelopes": exported.key_envelopes,
                "streams": exported.streams,
                "rebind_hub_url": url_b,
                "recovery_wrap_pubkey_b64": recovered_root.recovery_wrap_pubkey_b64()
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{init_res}");
        assert_eq!(init_res["new_epoch"], 2);
        assert_eq!(init_res["feishu_app_id"], "cli_fake_r1_feishu");

        let (st, _) = call_json(
            &url_b,
            "POST",
            "/api/recovery/import-blobs",
            None,
            Some(json!({ "blobs": exported.blobs })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let (st, imp_res) = call_json(
            &url_b,
            "POST",
            "/api/recovery/import-events",
            None,
            Some(json!({
                "materialized_l1": l1_val,
                "materialized_l2_projects": l2_projs
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{imp_res}");
        assert_eq!(imp_res["restored_users"], 3);

        let (st, fin_res) = call_json(
            &url_b,
            "POST",
            "/api/recovery/finalize",
            None,
            Some(json!({ "auto_connect_feishu": false })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{fin_res}");
        assert_eq!(fin_res["locked"], true);
        let rebind_uri = fin_res["rebind_uri"].as_str().unwrap();
        let parsed_rebind = RebindInvite::from_uri_and_verify(rebind_uri, &team_id, &genesis_pk, 2).unwrap();
        assert_eq!(parsed_rebind.epoch_cert.epoch, 2);

        // Recovery endpoints MUST be permanently locked after finalize!
        let (st, _) = call_json(&url_b, "POST", "/api/recovery/finalize", None, Some(json!({}))).await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        // Verify Feishu secret was automatically restored & decryptable by Hub-B's restored .hub-secret.key!
        let restored_feishu = {
            let db = hub_b.db();
            replica::extract_live_feishu_secrets(&db, &hub_b.cipher).unwrap()
        };
        assert_eq!(restored_feishu.app_id, "cli_fake_r1_feishu");
        assert_eq!(
            restored_feishu.app_secret.as_deref(),
            Some("fake_feishu_secret_r1_auto_restore")
        );

        // 4. Dev2 returns and logs into Hub-B passwordlessly via Ed25519 challenge-response!
        let (st, ch) = call_json(
            &url_b,
            "POST",
            "/api/auth/device-challenge",
            None,
            Some(json!({ "device_id": "dev_dev2_r1" })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{ch}");
        let ch_id = ch["challenge_id"].as_str().unwrap();
        let nonce_b64 = ch["nonce_b64"].as_str().unwrap();
        let sig_msg = format!("{ch_id}:dev_dev2_r1:{nonce_b64}");
        let sig = dev2_kp.sign_domain(DEVICE_AUTH_DOMAIN, sig_msg.as_bytes());
        let (st, auth_res) = call_json(
            &url_b,
            "POST",
            "/api/auth/device-verify",
            None,
            Some(json!({
                "challenge_id": ch_id,
                "device_id": "dev_dev2_r1",
                "signature_b64": sig
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{auth_res}");
        let dev2_new_tok = auth_res["token"].as_str().unwrap();

        // Dev2 reads priv-r1 KB entry word-for-word from Hub-B!
        let (st, kb_list) = call_json(
            &url_b,
            "GET",
            &format!("/api/kb/entries?scope=project&project_id={priv_pid}&include_content=1"),
            Some(dev2_new_tok),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{kb_list}");
        let entries = kb_list["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["content"], "DEV2_PRIV_R1_EXACT_TEXT");

        let _ = std::fs::remove_dir_all(&dir_b);
        let _ = std::fs::remove_dir_all(&pm1_data);
    }
}
