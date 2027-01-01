//! Hub 完整加密快照生成、三级信封分发与签名验真接口（R0，后续 R1/R2/R3 扩展增量与重建）。
//!
//! 分层原则：
//! - L1（公开与团队流）：`TEK` 加密，向全体活跃成员设备 + `recovery_root` 封装；
//! - L2（`visibility='private'` 私有项目与 `to_user IS NOT NULL` 双人私密胶囊）：
//!   `PEK` / `CEK` 加密 + `HMAC-SHA256` 盲化流 ID + 幂次桶填充，密文随快照分发全员抗灾，
//!   密钥信封仅对授权成员 + `recovery_root` 封装（未入项成员含未入项 `admin` 本地 0 明文）；
//! - L3（`SealedHubVault`）：飞书应用密钥组 + `.hub-secret.key` + Hub 权威延续根，
//!   Sign-then-Encrypt + AAD，普通成员设备永远不可解；
//! - L0（`password_hash`、`dph_*` 会话令牌、`invites`、`login_failures`、
//!   `feishu_oauth_states`、`feishu_member_bind_codes`、`capsule_patch_attachments`）：0 字节入包。

use std::collections::{BTreeMap, HashMap, HashSet};

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use devpulse_core::crypto::{
    Ed25519Key, EncTier, EncryptedCasBlob, b64_decode_32, b64_encode, blind_stream_id,
    compute_merkle_root, random_key_32, sha256_hex,
};
use devpulse_core::ids::{new_id, now_ms};
use devpulse_core::replica::{
    EncryptedStreamSnapshot, EventHeader, EventSignerKind, FullSnapshotBundle,
    HubFeishuVaultSecrets, KeyDirectoryEntry, SealedHubVault, SignedReplicaEvent,
    SnapshotBundleManifest, StreamTip, WrappedStreamKey, enforce_hub_bridge_scope,
    sanitize_l0_excluded_fields,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use zeroize::Zeroize;

use crate::{ApiError, ApiResult, Hub, bad, feishu, projects, require_admin};

pub const REPLICA_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS replica_receipts (
 user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
 installation TEXT NOT NULL, snapshot INTEGER NOT NULL, checked_at INTEGER NOT NULL,
 PRIMARY KEY(user_id,installation)
);
CREATE TABLE IF NOT EXISTS replica_sizes (snapshot INTEGER PRIMARY KEY, bytes INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS replica_auto (id INTEGER PRIMARY KEY CHECK(id=1), checked_at INTEGER NOT NULL, fingerprint TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS replica_bootstrap (id INTEGER PRIMARY KEY CHECK(id=1), vault_hash TEXT NOT NULL, wrap TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS replica_meta (
  id                     INTEGER PRIMARY KEY CHECK (id = 1),
  team_genesis_pubkey    TEXT NOT NULL DEFAULT '',
  team_epoch             INTEGER NOT NULL DEFAULT 1,
  recovery_gen           INTEGER NOT NULL DEFAULT 1,
  vault_seq              INTEGER NOT NULL DEFAULT 0,
  team_salt_enc          TEXT NOT NULL,
  hub_instance_id        TEXT NOT NULL,
  hub_signing_sk_enc     TEXT NOT NULL,
  hub_signing_pubkey_b64 TEXT NOT NULL,
  recovery_wrap_pubkey   TEXT NOT NULL DEFAULT '',
  fenced_readonly        INTEGER NOT NULL DEFAULT 0,
  updated_at             INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS replica_key_directory (
  device_id          TEXT PRIMARY KEY,
  user_id            TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  signing_pubkey_b64 TEXT NOT NULL,
  kex_pubkey_b64     TEXT NOT NULL,
  added_epoch        INTEGER NOT NULL,
  revoked_epoch      INTEGER,
  created_at         INTEGER NOT NULL,
  updated_at         INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_replica_key_dir_user ON replica_key_directory(user_id);
CREATE TABLE IF NOT EXISTS replica_key_envelopes (
  stream_id      TEXT NOT NULL,
  epoch          INTEGER NOT NULL,
  recipient_kind TEXT NOT NULL,
  recipient_id   TEXT NOT NULL,
  enc_tier       TEXT NOT NULL,
  envelope_json  TEXT NOT NULL,
  updated_at     INTEGER NOT NULL,
  PRIMARY KEY (stream_id, epoch, recipient_kind, recipient_id)
);
CREATE TABLE IF NOT EXISTS replica_vaults (
  vault_seq      INTEGER PRIMARY KEY,
  team_epoch     INTEGER NOT NULL,
  recovery_gen   INTEGER NOT NULL,
  cipher_sha256  TEXT NOT NULL,
  vault_json     TEXT NOT NULL,
  updated_at     INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS replica_blobs (
  cipher_sha256     TEXT PRIMARY KEY,
  plain_sha256      TEXT NOT NULL,
  padded_cipher_len INTEGER NOT NULL,
  enc_tier          TEXT NOT NULL,
  ciphertext_b64    TEXT NOT NULL,
  created_at        INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS replica_streams (
  blind_stream_id  TEXT PRIMARY KEY,
  enc_tier         TEXT NOT NULL,
  stream_epoch     INTEGER NOT NULL,
  hub_seq          INTEGER NOT NULL,
  tip_event_hash   TEXT NOT NULL,
  blob_hashes_json TEXT NOT NULL,
  updated_at       INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS replica_manifests (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  team_epoch    INTEGER NOT NULL,
  vault_seq     INTEGER NOT NULL,
  manifest_json TEXT NOT NULL,
  created_at    INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS replica_epoch_certs (
  epoch      INTEGER PRIMARY KEY,
  cert_hash  TEXT NOT NULL,
  cert_json  TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS replica_events (
  hub_seq            INTEGER PRIMARY KEY AUTOINCREMENT,
  event_hash         TEXT NOT NULL UNIQUE,
  blind_stream_id    TEXT NOT NULL,
  team_epoch         INTEGER NOT NULL,
  signer_device_id   TEXT NOT NULL,
  lamport_ts         INTEGER NOT NULL,
  wall_time_ms       INTEGER NOT NULL,
  event_json         TEXT NOT NULL,
  quarantined        INTEGER NOT NULL DEFAULT 0,
  quarantine_reason  TEXT,
  created_at         INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_replica_events_stream ON replica_events(blind_stream_id, hub_seq);
CREATE TABLE IF NOT EXISTS replica_auth_challenges (
  challenge_id TEXT PRIMARY KEY,
  device_id    TEXT NOT NULL,
  user_id      TEXT NOT NULL,
  nonce_b64    TEXT NOT NULL,
  expires_at   INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS replica_personal_events (
  seq          INTEGER PRIMARY KEY AUTOINCREMENT,
  user_id      TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  stream_id    TEXT NOT NULL,
  event_hash   TEXT NOT NULL UNIQUE,
  event_json   TEXT NOT NULL,
  created_at   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_replica_personal_user ON replica_personal_events(user_id, seq);
CREATE TABLE IF NOT EXISTS replica_personal_blobs (
  user_id           TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  cipher_sha256     TEXT NOT NULL,
  plain_sha256      TEXT NOT NULL,
  padded_cipher_len INTEGER NOT NULL,
  ciphertext_b64    TEXT NOT NULL,
  created_at        INTEGER NOT NULL,
  PRIMARY KEY (user_id, cipher_sha256)
);
"#;

const AAD_TEAM_SALT: &str = "replica_team_salt";
const AAD_HUB_SIGNING_SK: &str = "replica_hub_signing_sk";

#[derive(Clone)]
pub(crate) struct ReplicaMetaRow {
    pub team_genesis_pubkey: String,
    pub team_epoch: u64,
    pub recovery_gen: u64,
    pub vault_seq: u64,
    pub team_salt: [u8; 32],
    pub hub_instance_id: String,
    pub hub_signing_key: Ed25519Key,
    pub hub_signing_pubkey_b64: String,
    pub recovery_wrap_pubkey: String,
    pub fenced_readonly: bool,
}

pub fn ensure_replica_migrations(
    conn: &Connection,
    cipher: &feishu::HubSecretCipher,
) -> Result<(), String> {
    conn.execute_batch(REPLICA_SCHEMA)
        .map_err(|e| format!("初始化副本表失败：{e}"))?;
    let has_meta: bool = conn
        .query_row("SELECT EXISTS(SELECT 1 FROM replica_meta WHERE id=1)", [], |r| r.get(0))
        .map_err(|e| format!("检查 replica_meta 失败：{e}"))?;
    if !has_meta {
        let mut salt = random_key_32().map_err(|e| e.to_string())?;
        let salt_b64 = b64_encode(&salt);
        let salt_enc = cipher.encrypt(AAD_TEAM_SALT, &salt_b64)?;
        salt.zeroize();

        let hub_key = Ed25519Key::generate().map_err(|e| e.to_string())?;
        let sk_enc = cipher.encrypt(AAD_HUB_SIGNING_SK, &hub_key.seed_b64())?;
        let hub_instance_id = format!("hub_{}", new_id());

        conn.execute(
            "INSERT INTO replica_meta(
               id, team_genesis_pubkey, team_epoch, recovery_gen, vault_seq,
               team_salt_enc, hub_instance_id, hub_signing_sk_enc, hub_signing_pubkey_b64,
               recovery_wrap_pubkey, fenced_readonly, updated_at
             ) VALUES (1, '', 1, 1, 0, ?1, ?2, ?3, ?4, '', 0, ?5)",
            params![
                salt_enc,
                hub_instance_id,
                sk_enc,
                hub_key.pubkey_b64(),
                now_ms()
            ],
        )
        .map_err(|e| format!("写入初始 replica_meta 失败：{e}"))?;
    }
    Ok(())
}

pub(crate) fn load_replica_meta(
    db: &Connection,
    cipher: &feishu::HubSecretCipher,
) -> Result<ReplicaMetaRow, ApiError> {
    let row = db
        .query_row(
            "SELECT team_genesis_pubkey, team_epoch, recovery_gen, vault_seq,
                    team_salt_enc, hub_instance_id, hub_signing_sk_enc, hub_signing_pubkey_b64,
                    recovery_wrap_pubkey, fenced_readonly
             FROM replica_meta WHERE id=1",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)? as u64,
                    r.get::<_, i64>(2)? as u64,
                    r.get::<_, i64>(3)? as u64,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, i64>(9)? != 0,
                ))
            },
        )
        .map_err(ApiError::from)?;
    let salt_b64 = cipher
        .decrypt(AAD_TEAM_SALT, &row.4)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let team_salt = b64_decode_32(&salt_b64)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut sk_b64 = cipher
        .decrypt(AAD_HUB_SIGNING_SK, &row.6)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let hub_signing_key = Ed25519Key::from_seed_b64(&sk_b64)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    sk_b64.zeroize();

    Ok(ReplicaMetaRow {
        team_genesis_pubkey: row.0,
        team_epoch: row.1,
        recovery_gen: row.2,
        vault_seq: row.3,
        team_salt,
        hub_instance_id: row.5,
        hub_signing_key,
        hub_signing_pubkey_b64: row.7,
        recovery_wrap_pubkey: row.8,
        fenced_readonly: row.9,
    })
}

pub(crate) fn load_key_directory(db: &Connection) -> Result<Vec<KeyDirectoryEntry>, ApiError> {
    let mut st = db.prepare(
        "SELECT d.user_id, d.device_id, u.role, d.signing_pubkey_b64, d.kex_pubkey_b64,
                d.added_epoch, d.revoked_epoch
         FROM replica_key_directory d
         JOIN users u ON u.id = d.user_id
         ORDER BY d.device_id ASC",
    )?;
    let rows = st
        .query_map([], |r| {
            Ok(KeyDirectoryEntry {
                user_id: r.get(0)?,
                device_id: r.get(1)?,
                role: r.get(2)?,
                signing_pubkey_b64: r.get(3)?,
                kex_pubkey_b64: r.get(4)?,
                added_epoch: r.get::<_, i64>(5)? as u64,
                revoked_epoch: r.get::<_, Option<i64>>(6)?.map(|v| v as u64),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[derive(Deserialize)]
pub struct RegisterDeviceReq {
    pub device_id: String,
    pub signing_pubkey_b64: String,
    pub kex_pubkey_b64: String,
    /// 可选：首个管理员注册时登记团队创世公钥与恢复根 X25519 公钥。
    #[serde(default)]
    pub team_genesis_pubkey_b64: Option<String>,
    #[serde(default)]
    pub recovery_wrap_pubkey_b64: Option<String>,
}

/// `POST /api/replica/devices/register`：登记当前成员设备的 Ed25519 + X25519 公钥。
pub async fn register_device(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<RegisterDeviceReq>,
) -> ApiResult {
    let user = hub.auth(&headers)?;
    let device_id = req.device_id.trim();
    if device_id.is_empty() || device_id.len() > 128 {
        return Err(bad("无效的 device_id"));
    }
    b64_decode_32(&req.signing_pubkey_b64).map_err(|e| bad(&format!("signing_pubkey 无效：{e}")))?;
    b64_decode_32(&req.kex_pubkey_b64).map_err(|e| bad(&format!("kex_pubkey 无效：{e}")))?;

    let db = hub.db();
    let meta = load_replica_meta(&db, &hub.cipher)?;
    if meta.fenced_readonly {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "当前 Hub 已处于防脑裂只读隔离态，请连接最新纪元 Hub".into(),
        ));
    }

    let now = now_ms();
    // 防止跨用户劫持已有 device_id
    if let Some(existing_owner) = db
        .query_row(
            "SELECT user_id FROM replica_key_directory WHERE device_id=?1",
            [device_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        && existing_owner != user.id
    {
        return Err(ApiError(StatusCode::FORBIDDEN, "该 device_id 已被其他成员占用".into()));
    }

    db.execute(
        "INSERT INTO replica_key_directory(
           device_id, user_id, signing_pubkey_b64, kex_pubkey_b64,
           added_epoch, revoked_epoch, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?6)
         ON CONFLICT(device_id) DO UPDATE SET
           signing_pubkey_b64=excluded.signing_pubkey_b64,
           kex_pubkey_b64=excluded.kex_pubkey_b64,
           revoked_epoch=NULL,
           updated_at=excluded.updated_at",
        params![
            device_id,
            user.id,
            req.signing_pubkey_b64,
            req.kex_pubkey_b64,
            meta.team_epoch as i64,
            now
        ],
    )?;

    if user.role == "admin" {
        if let Some(ref gpk) = req.team_genesis_pubkey_b64
            && !gpk.trim().is_empty()
            && meta.team_genesis_pubkey.is_empty()
        {
            b64_decode_32(gpk).map_err(|e| bad(&format!("team_genesis_pubkey 无效：{e}")))?;
            db.execute(
                "UPDATE replica_meta SET team_genesis_pubkey=?1, updated_at=?2 WHERE id=1",
                params![gpk.trim(), now],
            )?;
        }
        if let Some(ref rwp) = req.recovery_wrap_pubkey_b64
            && !rwp.trim().is_empty()
        {
            b64_decode_32(rwp).map_err(|e| bad(&format!("recovery_wrap_pubkey 无效：{e}")))?;
            db.execute(
                "UPDATE replica_meta SET recovery_wrap_pubkey=?1, updated_at=?2 WHERE id=1",
                params![rwp.trim(), now],
            )?;
        }
    }

    let meta_after = load_replica_meta(&db, &hub.cipher)?;
    let (team_id, _) = projects::load_team_meta(&db)?;
    Ok(Json(json!({
        "ok": true,
        "team_id": team_id,
        "device_id": device_id,
        "team_epoch": meta_after.team_epoch,
        "recovery_gen": meta_after.recovery_gen,
        "team_genesis_pubkey_b64": meta_after.team_genesis_pubkey,
        "hub_instance_id": meta_after.hub_instance_id,
        "hub_signing_pubkey_b64": meta_after.hub_signing_pubkey_b64,
    })))
}

/// `GET /api/replica/keys`：获取公钥名册与当前用户已封装的流密钥信封。
pub async fn get_keys(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let user = hub.auth(&headers)?;
    let db = hub.db();
    let meta = load_replica_meta(&db, &hub.cipher)?;
    let (team_id, _) = projects::load_team_meta(&db)?;
    let directory = load_key_directory(&db)?;

    let my_devices: HashSet<String> = directory
        .iter()
        .filter(|d| d.user_id == user.id && d.revoked_epoch.is_none())
        .map(|d| d.device_id.clone())
        .collect();

    let mut st = db.prepare(
        "SELECT stream_id, enc_tier, epoch, recipient_kind, recipient_id, envelope_json
         FROM replica_key_envelopes ORDER BY stream_id ASC, epoch ASC",
    )?;
    let mut envelopes = Vec::new();
    for row in st.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)? as u64,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
        ))
    })? {
        let (stream_id, tier_json, epoch, recipient_kind, recipient_id, env_json) = row?;
        if recipient_kind == "device" && my_devices.contains(&recipient_id) {
            envelopes.push(WrappedStreamKey {
                stream_id,
                enc_tier: serde_json::from_str(&tier_json).unwrap_or(EncTier::Tek),
                epoch,
                recipient_kind,
                recipient_id,
                envelope: serde_json::from_str(&env_json)
                    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
            });
        }
    }

    Ok(Json(json!({
        "team_id": team_id,
        "team_genesis_pubkey_b64": meta.team_genesis_pubkey,
        "team_epoch": meta.team_epoch,
        "recovery_gen": meta.recovery_gen,
        "vault_seq": meta.vault_seq,
        "hub_instance_id": meta.hub_instance_id,
        "hub_signing_pubkey_b64": meta.hub_signing_pubkey_b64,
        "recovery_wrap_pubkey_b64": meta.recovery_wrap_pubkey,
        "key_directory": directory,
        "my_envelopes": envelopes,
    })))
}

#[derive(Deserialize)]
pub struct UploadVaultReq {
    pub sealed_vault: SealedHubVault,
    #[serde(default)]
    pub recovery_wrap_pubkey_b64: Option<String>,
}

/// `POST /api/replica/vault`：管理员上传已签名并加密的 L3 `SealedHubVault`。
pub async fn upload_vault(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<UploadVaultReq>,
) -> ApiResult {
    let user = hub.auth(&headers)?;
    require_admin(&user)?;

    req.sealed_vault
        .verify_outer_hash()
        .map_err(|e| bad(&format!("SealedHubVault 外层哈希校验失败：{e}")))?;

    let db = hub.db();
    let meta = load_replica_meta(&db, &hub.cipher)?;
    if meta.fenced_readonly {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "当前 Hub 已处于防脑裂只读隔离态".into(),
        ));
    }
    let (team_id, _) = projects::load_team_meta(&db)?;
    if req.sealed_vault.team_id != team_id {
        return Err(bad("SealedHubVault 的 team_id 与当前团队不匹配"));
    }
    if req.sealed_vault.vault_seq <= meta.vault_seq {
        return Err(bad("vault_seq 必须严格递增"));
    }

    let now = now_ms();
    let vault_json = serde_json::to_string(&req.sealed_vault)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    db.execute(
        "INSERT INTO replica_vaults(vault_seq, team_epoch, recovery_gen, cipher_sha256, vault_json, updated_at)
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

    let next_genesis = if meta.team_genesis_pubkey.is_empty() {
        req.sealed_vault.team_genesis_pubkey_b64.clone()
    } else {
        meta.team_genesis_pubkey.clone()
    };
    let next_wrap_pk = req
        .recovery_wrap_pubkey_b64
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(meta.recovery_wrap_pubkey.clone());

    db.execute(
        "UPDATE replica_meta
         SET vault_seq=?1, recovery_gen=?2, team_genesis_pubkey=?3, recovery_wrap_pubkey=?4, updated_at=?5
         WHERE id=1",
        params![
            req.sealed_vault.vault_seq as i64,
            req.sealed_vault.recovery_gen as i64,
            next_genesis,
            next_wrap_pk,
            now
        ],
    )?;

    Ok(Json(json!({
        "ok": true,
        "vault_seq": req.sealed_vault.vault_seq,
        "cipher_sha256": req.sealed_vault.cipher_sha256,
    })))
}

/// 供管理员端收集当前 Hub 的明文飞书配置与 `.hub-secret.key`（仅在内部构造 Vault 时使用，绝不经普通 API 回显）。
#[allow(dead_code)]
pub(crate) fn extract_live_feishu_secrets(
    db: &Connection,
    cipher: &feishu::HubSecretCipher,
) -> Result<HubFeishuVaultSecrets, String> {
    let stored = feishu::load_stored_config(db).map_err(|e| format!("读取飞书配置失败：{e}"))?;
    let app_secret = match stored.app_secret_enc.as_deref() {
        Some(enc) => Some(cipher.decrypt(feishu::AAD_APP_SECRET, enc)?),
        None => None,
    };
    let verification_token = match stored.verification_token_enc.as_deref() {
        Some(enc) => Some(cipher.decrypt("verification_token", enc)?),
        None => None,
    };
    let encrypt_key = match stored.encrypt_key_enc.as_deref() {
        Some(enc) => Some(cipher.decrypt("encrypt_key", enc)?),
        None => None,
    };
    Ok(HubFeishuVaultSecrets {
        app_id: stored.app_id,
        app_secret,
        verification_token,
        encrypt_key,
        ws_enabled: stored.ws_enabled,
        brand: stored.brand,
    })
}

#[derive(Deserialize, Default)]
pub struct BuildSnapshotReq {
    /// 可选：随快照构建一并上传更新的 `SealedHubVault`。
    #[serde(default)]
    pub sealed_vault: Option<SealedHubVault>,
    #[serde(default)]
    pub recovery_wrap_pubkey_b64: Option<String>,
}

/// 导出指定项目列表及公共层的非 L0 业务投影（严格不含 `password_hash`、`tokens`、`invites`、`capsule_patch_attachments`）。
pub(crate) fn export_public_l1_payload(db: &Connection, private_project_ids: &HashSet<String>) -> Result<Value, ApiError> {
    let (team_id, team_name) = projects::load_team_meta(db)?;
    let team_closed: Option<i64> = db
        .query_row("SELECT closed_at FROM team_closure WHERE id=1", [], |r| r.get(0))
        .optional()?;

    // Users projection: STRICTLY NO password_hash!
    let mut u_st = db.prepare(
        "SELECT id, username, display_name, role, created_at, last_seen FROM users ORDER BY id ASC",
    )?;
    let users: Vec<Value> = u_st
        .query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "username": r.get::<_, String>(1)?,
                "display_name": r.get::<_, String>(2)?,
                "role": r.get::<_, String>(3)?,
                "created_at": r.get::<_, i64>(4)?,
                "last_seen": r.get::<_, Option<i64>>(5)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut dis_st = db.prepare("SELECT user_id FROM disabled_users ORDER BY user_id ASC")?;
    let disabled_users: Vec<String> = dis_st
        .query_map([], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;

    let mut fb_st = db.prepare(
        "SELECT user_id, open_id, union_id, tenant_key, feishu_name, avatar_url, bound_at, updated_at
         FROM feishu_member_bindings ORDER BY user_id ASC",
    )?;
    let feishu_bindings: Vec<Value> = fb_st
        .query_map([], |r| {
            Ok(json!({
                "user_id": r.get::<_, String>(0)?,
                "open_id": r.get::<_, String>(1)?,
                "union_id": r.get::<_, Option<String>>(2)?,
                "tenant_key": r.get::<_, Option<String>>(3)?,
                "feishu_name": r.get::<_, String>(4)?,
                "avatar_url": r.get::<_, Option<String>>(5)?,
                "bound_at": r.get::<_, i64>(6)?,
                "updated_at": r.get::<_, i64>(7)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    // Public projects only (private project names & metadata stay inside their L2 streams to prevent side-channel leaks!)
    let mut p_st = db.prepare(
        "SELECT id, slug, name, repo_key, sanitized_remote, visibility, archived_at, created_by, created_at, updated_at
         FROM hub_projects WHERE visibility != 'private' ORDER BY id ASC",
    )?;
    let public_projects: Vec<Value> = p_st
        .query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "slug": r.get::<_, String>(1)?,
                "name": r.get::<_, String>(2)?,
                "repo_key": r.get::<_, Option<String>>(3)?,
                "sanitized_remote": r.get::<_, Option<String>>(4)?,
                "visibility": r.get::<_, String>(5)?,
                "archived_at": r.get::<_, Option<i64>>(6)?,
                "created_by": r.get::<_, String>(7)?,
                "created_at": r.get::<_, i64>(8)?,
                "updated_at": r.get::<_, i64>(9)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut pm_st = db.prepare(
        "SELECT m.project_id, m.user_id, m.project_role, m.added_at
         FROM hub_project_members m
         JOIN hub_projects p ON p.id = m.project_id
         WHERE p.visibility != 'private'
         ORDER BY m.project_id ASC, m.user_id ASC",
    )?;
    let public_members: Vec<Value> = pm_st
        .query_map([], |r| {
            Ok(json!({
                "project_id": r.get::<_, String>(0)?,
                "user_id": r.get::<_, String>(1)?,
                "project_role": r.get::<_, String>(2)?,
                "added_at": r.get::<_, i64>(3)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    // Public/Team KB entries & blobs
    let mut kb_st = db.prepare(
        "SELECT e.id, e.scope, e.project_id, e.env_key, e.source_branch, e.path, e.source_kind,
                e.title, e.category, e.policy, e.is_milestone, e.covers_json, e.tags_json,
                e.content_sha256, b.content, e.git_commit, e.source_ref, e.source_url,
                e.version, e.updated_by, e.created_at, e.updated_at, e.deleted_at
         FROM hub_kb_entries e
         JOIN hub_kb_blobs b ON b.content_sha256 = e.content_sha256
         ORDER BY e.id ASC",
    )?;
    let mut kb_entries = Vec::new();
    for row in kb_st.query_map([], |r| {
        Ok((
            r.get::<_, String>(2)?,
            json!({
                "id": r.get::<_, String>(0)?,
                "scope": r.get::<_, String>(1)?,
                "project_id": r.get::<_, String>(2)?,
                "env_key": r.get::<_, String>(3)?,
                "source_branch": r.get::<_, Option<String>>(4)?,
                "path": r.get::<_, String>(5)?,
                "source_kind": r.get::<_, String>(6)?,
                "title": r.get::<_, String>(7)?,
                "category": r.get::<_, String>(8)?,
                "policy": r.get::<_, String>(9)?,
                "is_milestone": r.get::<_, i64>(10)?,
                "covers_json": r.get::<_, String>(11)?,
                "tags_json": r.get::<_, String>(12)?,
                "content_sha256": r.get::<_, String>(13)?,
                "content": r.get::<_, String>(14)?,
                "git_commit": r.get::<_, Option<String>>(15)?,
                "source_ref": r.get::<_, Option<String>>(16)?,
                "source_url": r.get::<_, Option<String>>(17)?,
                "version": r.get::<_, i64>(18)?,
                "updated_by": r.get::<_, String>(19)?,
                "created_at": r.get::<_, i64>(20)?,
                "updated_at": r.get::<_, i64>(21)?,
                "deleted_at": r.get::<_, Option<i64>>(22)?,
            }),
        ))
    })? {
        let (pid, val) = row?;
        if !private_project_ids.contains(&pid) {
            kb_entries.push(val);
        }
    }

    // Public pool capsules (non-private project AND to_user IS NULL; 1-to-1 private capsules go to L2 CEK!)
    let mut cap_st = db.prepare(
        "SELECT id, no, from_user, to_user, title, body, project_remote, task_title, context_json,
                status, source_kind, source_ref, source_url, source_meta_json, claimed_at,
                created_at, updated_at, project_id, category,
                reporter_open_id, reporter_name, intended_assignee_open_id,
                parent_id, is_parent, subtask_seq, role_label, cancelled_with_parent
         FROM capsules ORDER BY no ASC",
    )?;
    let mut public_capsules = Vec::new();
    let mut public_cap_ids = HashSet::new();
    for row in cap_st.query_map([], |r| {
        let to_user: Option<String> = r.get(3)?;
        let project_id: Option<String> = r.get(17)?;
        let id: String = r.get(0)?;
        Ok((
            id.clone(),
            to_user.clone(),
            project_id.clone(),
            json!({
                "id": id,
                "no": r.get::<_, i64>(1)?,
                "from_user": r.get::<_, String>(2)?,
                "to_user": to_user,
                "title": r.get::<_, String>(4)?,
                "body": r.get::<_, String>(5)?,
                "project_remote": r.get::<_, Option<String>>(6)?,
                "task_title": r.get::<_, Option<String>>(7)?,
                "context_json": r.get::<_, Option<String>>(8)?,
                "status": r.get::<_, String>(9)?,
                "source_kind": r.get::<_, String>(10)?,
                "source_ref": r.get::<_, Option<String>>(11)?,
                "source_url": r.get::<_, Option<String>>(12)?,
                "source_meta_json": r.get::<_, Option<String>>(13)?,
                "claimed_at": r.get::<_, Option<i64>>(14)?,
                "category": r.get::<_, Option<String>>(18)?,
                "reporter_open_id": r.get::<_, Option<String>>(19)?,
                "reporter_name": r.get::<_, Option<String>>(20)?,
                "intended_assignee_open_id": r.get::<_, Option<String>>(21)?,
                "parent_id": r.get::<_, Option<String>>(22)?,
                "is_parent": r.get::<_, i64>(23)?,
                "subtask_seq": r.get::<_, Option<i64>>(24)?,
                "role_label": r.get::<_, Option<String>>(25)?,
                "cancelled_with_parent": r.get::<_, i64>(26)?,
                "created_at": r.get::<_, i64>(15)?,
                "updated_at": r.get::<_, i64>(16)?,
                "project_id": project_id,
            }),
        ))
    })? {
        let (id, to_user, pid, val) = row?;
        let in_private_proj = pid
            .as_deref()
            .is_some_and(|p| private_project_ids.contains(p));
        if !in_private_proj && to_user.is_none() {
            public_cap_ids.insert(id);
            public_capsules.push(val);
        }
    }

    let mut ce_st = db.prepare(
        "SELECT id, capsule_id, user_id, kind, body, created_at FROM capsule_events ORDER BY created_at ASC, id ASC",
    )?;
    let mut public_capsule_events = Vec::new();
    for row in ce_st.query_map([], |r| {
        let cid: String = r.get(1)?;
        Ok((
            cid.clone(),
            json!({
                "id": r.get::<_, String>(0)?,
                "capsule_id": cid,
                "user_id": r.get::<_, String>(2)?,
                "kind": r.get::<_, String>(3)?,
                "body": r.get::<_, String>(4)?,
                "created_at": r.get::<_, i64>(5)?,
            }),
        ))
    })? {
        let (cid, val) = row?;
        if public_cap_ids.contains(&cid) {
            public_capsule_events.push(val);
        }
    }

    // Public requirements batches & items
    let mut rb_st = db.prepare(
        "SELECT id, project_id, title, source_kind, source_title, source_url, binding_id,
                created_by, confirmed_at, created_at, updated_at
         FROM hub_requirement_batches ORDER BY created_at ASC, id ASC",
    )?;
    let mut public_req_batches = Vec::new();
    let mut public_batch_ids = HashSet::new();
    for row in rb_st.query_map([], |r| {
        let id: String = r.get(0)?;
        let pid: String = r.get(1)?;
        Ok((
            id.clone(),
            pid.clone(),
            json!({
                "id": id,
                "project_id": pid,
                "title": r.get::<_, String>(2)?,
                "source_kind": r.get::<_, String>(3)?,
                "source_title": r.get::<_, String>(4)?,
                "source_url": r.get::<_, Option<String>>(5)?,
                "binding_id": r.get::<_, Option<String>>(6)?,
                "created_by": r.get::<_, String>(7)?,
                "confirmed_at": r.get::<_, i64>(8)?,
                "created_at": r.get::<_, i64>(9)?,
                "updated_at": r.get::<_, i64>(10)?,
            }),
        ))
    })? {
        let (bid, pid, val) = row?;
        if !private_project_ids.contains(&pid) {
            public_batch_ids.insert(bid);
            public_req_batches.push(val);
        }
    }

    let mut ri_st = db.prepare(
        "SELECT id, batch_id, project_id, code, title, description, acceptance_criteria_json,
                source_quote, source_anchor, suggested_end, suggested_module, priority,
                dispatch_mode, assignee_user_id, bitable_record_id, bitable_url,
                bitable_status, bitable_error, capsule_id, capsule_no, created_at, updated_at
         FROM hub_requirement_items ORDER BY batch_id ASC, code ASC",
    )?;
    let mut public_req_items = Vec::new();
    for row in ri_st.query_map([], |r| {
        let bid: String = r.get(1)?;
        Ok((
            bid.clone(),
            json!({
                "id": r.get::<_, String>(0)?,
                "batch_id": bid,
                "project_id": r.get::<_, String>(2)?,
                "code": r.get::<_, String>(3)?,
                "title": r.get::<_, String>(4)?,
                "description": r.get::<_, String>(5)?,
                "acceptance_criteria_json": r.get::<_, String>(6)?,
                "source_quote": r.get::<_, String>(7)?,
                "source_anchor": r.get::<_, Option<String>>(8)?,
                "suggested_end": r.get::<_, String>(9)?,
                "suggested_module": r.get::<_, String>(10)?,
                "priority": r.get::<_, String>(11)?,
                "dispatch_mode": r.get::<_, String>(12)?,
                "assignee_user_id": r.get::<_, Option<String>>(13)?,
                "bitable_record_id": r.get::<_, Option<String>>(14)?,
                "bitable_url": r.get::<_, Option<String>>(15)?,
                "bitable_status": r.get::<_, String>(16)?,
                "bitable_error": r.get::<_, Option<String>>(17)?,
                "capsule_id": r.get::<_, Option<String>>(18)?,
                "capsule_no": r.get::<_, Option<i64>>(19)?,
                "created_at": r.get::<_, i64>(20)?,
                "updated_at": r.get::<_, i64>(21)?,
            }),
        ))
    })? {
        let (bid, val) = row?;
        if public_batch_ids.contains(&bid) {
            public_req_items.push(val);
        }
    }

    let public_capsule_attachments = crate::attachment_store::export_snapshot_attachments(
        db,
        crate::attachment_store::objects_dir_for_conn(db).as_deref(),
        &public_cap_ids,
    )?;
    let mut payload = json!({
        "kind": "l1_team_public",
        "team_meta": {
            "team_id": team_id,
            "name": team_name,
            "owner_user_id": crate::owner::owner_id(db)?,
            "closed_at": team_closed,
        },
        "users": users,
        "disabled_users": disabled_users,
        "feishu_member_bindings": feishu_bindings,
        "projects": public_projects,
        "project_members": public_members,
        "kb_entries": kb_entries,
        "capsules": public_capsules,
        "capsule_events": public_capsule_events,
        "capsule_attachments": public_capsule_attachments,
        "requirement_batches": public_req_batches,
        "requirement_items": public_req_items,
    });
    sanitize_l0_excluded_fields(&mut payload);
    Ok(payload)
}

/// 导出单个 `private` 项目的完整 L2 载荷（含项目元信息、成员、知识库、胶囊与需求，外部看不到项目名）。
pub(crate) fn export_private_project_l2_payload(db: &Connection, project_id: &str) -> Result<(Vec<String>, Value), ApiError> {
    let proj = db.query_row(
        "SELECT id, slug, name, repo_key, sanitized_remote, visibility, archived_at, created_by, created_at, updated_at
         FROM hub_projects WHERE id=?1",
        [project_id],
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "slug": r.get::<_, String>(1)?,
                "name": r.get::<_, String>(2)?,
                "repo_key": r.get::<_, Option<String>>(3)?,
                "sanitized_remote": r.get::<_, Option<String>>(4)?,
                "visibility": r.get::<_, String>(5)?,
                "archived_at": r.get::<_, Option<i64>>(6)?,
                "created_by": r.get::<_, String>(7)?,
                "created_at": r.get::<_, i64>(8)?,
                "updated_at": r.get::<_, i64>(9)?,
            }))
        },
    )?;

    let mut pm_st = db.prepare(
        "SELECT project_id, user_id, project_role, added_at
         FROM hub_project_members WHERE project_id=?1 ORDER BY user_id ASC",
    )?;
    let mut member_ids = Vec::new();
    let mut members = Vec::new();
    for row in pm_st.query_map([project_id], |r| {
        let uid: String = r.get(1)?;
        Ok((
            uid.clone(),
            json!({
                "project_id": r.get::<_, String>(0)?,
                "user_id": uid,
                "project_role": r.get::<_, String>(2)?,
                "added_at": r.get::<_, i64>(3)?,
            }),
        ))
    })? {
        let (uid, val) = row?;
        member_ids.push(uid);
        members.push(val);
    }

    let mut kb_st = db.prepare(
        "SELECT e.id, e.scope, e.project_id, e.env_key, e.source_branch, e.path, e.source_kind,
                e.title, e.category, e.policy, e.is_milestone, e.covers_json, e.tags_json,
                e.content_sha256, b.content, e.git_commit, e.source_ref, e.source_url,
                e.version, e.updated_by, e.created_at, e.updated_at, e.deleted_at
         FROM hub_kb_entries e
         JOIN hub_kb_blobs b ON b.content_sha256 = e.content_sha256
         WHERE e.project_id=?1 ORDER BY e.id ASC",
    )?;
    let kb_entries: Vec<Value> = kb_st
        .query_map([project_id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "scope": r.get::<_, String>(1)?,
                "project_id": r.get::<_, String>(2)?,
                "env_key": r.get::<_, String>(3)?,
                "source_branch": r.get::<_, Option<String>>(4)?,
                "path": r.get::<_, String>(5)?,
                "source_kind": r.get::<_, String>(6)?,
                "title": r.get::<_, String>(7)?,
                "category": r.get::<_, String>(8)?,
                "policy": r.get::<_, String>(9)?,
                "is_milestone": r.get::<_, i64>(10)?,
                "covers_json": r.get::<_, String>(11)?,
                "tags_json": r.get::<_, String>(12)?,
                "content_sha256": r.get::<_, String>(13)?,
                "content": r.get::<_, String>(14)?,
                "git_commit": r.get::<_, Option<String>>(15)?,
                "source_ref": r.get::<_, Option<String>>(16)?,
                "source_url": r.get::<_, Option<String>>(17)?,
                "version": r.get::<_, i64>(18)?,
                "updated_by": r.get::<_, String>(19)?,
                "created_at": r.get::<_, i64>(20)?,
                "updated_at": r.get::<_, i64>(21)?,
                "deleted_at": r.get::<_, Option<i64>>(22)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut cap_st = db.prepare(
        "SELECT id, no, from_user, to_user, title, body, project_remote, task_title, context_json,
                status, source_kind, source_ref, source_url, source_meta_json, claimed_at,
                created_at, updated_at, project_id, category,
                reporter_open_id, reporter_name, intended_assignee_open_id,
                parent_id, is_parent, subtask_seq, role_label, cancelled_with_parent
         FROM capsules WHERE project_id=?1 ORDER BY no ASC",
    )?;
    let mut capsules = Vec::new();
    let mut cap_ids = HashSet::new();
    for row in cap_st.query_map([project_id], |r| {
        let id: String = r.get(0)?;
        Ok((
            id.clone(),
            json!({
                "id": id,
                "no": r.get::<_, i64>(1)?,
                "from_user": r.get::<_, String>(2)?,
                "to_user": r.get::<_, Option<String>>(3)?,
                "title": r.get::<_, String>(4)?,
                "body": r.get::<_, String>(5)?,
                "project_remote": r.get::<_, Option<String>>(6)?,
                "task_title": r.get::<_, Option<String>>(7)?,
                "context_json": r.get::<_, Option<String>>(8)?,
                "status": r.get::<_, String>(9)?,
                "source_kind": r.get::<_, String>(10)?,
                "source_ref": r.get::<_, Option<String>>(11)?,
                "source_url": r.get::<_, Option<String>>(12)?,
                "source_meta_json": r.get::<_, Option<String>>(13)?,
                "claimed_at": r.get::<_, Option<i64>>(14)?,
                "category": r.get::<_, Option<String>>(18)?,
                "reporter_open_id": r.get::<_, Option<String>>(19)?,
                "reporter_name": r.get::<_, Option<String>>(20)?,
                "intended_assignee_open_id": r.get::<_, Option<String>>(21)?,
                "parent_id": r.get::<_, Option<String>>(22)?,
                "is_parent": r.get::<_, i64>(23)?,
                "subtask_seq": r.get::<_, Option<i64>>(24)?,
                "role_label": r.get::<_, Option<String>>(25)?,
                "cancelled_with_parent": r.get::<_, i64>(26)?,
                "created_at": r.get::<_, i64>(15)?,
                "updated_at": r.get::<_, i64>(16)?,
                "project_id": r.get::<_, Option<String>>(17)?,
            }),
        ))
    })? {
        let (id, val) = row?;
        cap_ids.insert(id);
        capsules.push(val);
    }

    let mut ce_st = db.prepare(
        "SELECT id, capsule_id, user_id, kind, body, created_at FROM capsule_events ORDER BY created_at ASC, id ASC",
    )?;
    let mut capsule_events = Vec::new();
    for row in ce_st.query_map([], |r| {
        let cid: String = r.get(1)?;
        Ok((
            cid.clone(),
            json!({
                "id": r.get::<_, String>(0)?,
                "capsule_id": cid,
                "user_id": r.get::<_, String>(2)?,
                "kind": r.get::<_, String>(3)?,
                "body": r.get::<_, String>(4)?,
                "created_at": r.get::<_, i64>(5)?,
            }),
        ))
    })? {
        let (cid, val) = row?;
        if cap_ids.contains(&cid) {
            capsule_events.push(val);
        }
    }

    let project_capsule_attachments = crate::attachment_store::export_snapshot_attachments(
        db,
        crate::attachment_store::objects_dir_for_conn(db).as_deref(),
        &cap_ids,
    )?;
    let mut payload = json!({
        "kind": "l2_private_project",
        "project": proj,
        "project_members": members,
        "kb_entries": kb_entries,
        "capsules": capsules,
        "capsule_events": capsule_events,
        "capsule_attachments": project_capsule_attachments,
    });
    sanitize_l0_excluded_fields(&mut payload);
    Ok((member_ids, payload))
}

/// 导出双人定向私密胶囊（非私有项目且 `to_user IS NOT NULL`）至独立 L2 CEK 流。
fn export_direct_capsules_l2(
    db: &Connection,
    private_project_ids: &HashSet<String>,
) -> Result<Vec<(String, Vec<String>, Value)>, ApiError> {
    let mut st = db.prepare(
        "SELECT id, no, from_user, to_user, title, body, project_remote, task_title, context_json,
                status, source_kind, source_ref, source_url, source_meta_json, claimed_at,
                created_at, updated_at, project_id, category,
                reporter_open_id, reporter_name, intended_assignee_open_id,
                parent_id, is_parent, subtask_seq, role_label, cancelled_with_parent
         FROM capsules WHERE to_user IS NOT NULL ORDER BY no ASC",
    )?;
    let mut out = Vec::new();
    for row in st.query_map([], |r| {
        let id: String = r.get(0)?;
        let from_user: String = r.get(2)?;
        let to_user: String = r.get(3)?;
        let project_id: Option<String> = r.get(17)?;
        Ok((
            id.clone(),
            from_user.clone(),
            to_user.clone(),
            project_id.clone(),
            json!({
                "kind": "l2_direct_capsule",
                "capsule": {
                    "id": id,
                    "no": r.get::<_, i64>(1)?,
                    "from_user": from_user,
                    "to_user": to_user,
                    "title": r.get::<_, String>(4)?,
                    "body": r.get::<_, String>(5)?,
                    "project_remote": r.get::<_, Option<String>>(6)?,
                    "task_title": r.get::<_, Option<String>>(7)?,
                    "context_json": r.get::<_, Option<String>>(8)?,
                    "status": r.get::<_, String>(9)?,
                    "source_kind": r.get::<_, String>(10)?,
                    "source_ref": r.get::<_, Option<String>>(11)?,
                    "source_url": r.get::<_, Option<String>>(12)?,
                    "source_meta_json": r.get::<_, Option<String>>(13)?,
                    "claimed_at": r.get::<_, Option<i64>>(14)?,
                    "category": r.get::<_, Option<String>>(18)?,
                    "reporter_open_id": r.get::<_, Option<String>>(19)?,
                    "reporter_name": r.get::<_, Option<String>>(20)?,
                    "intended_assignee_open_id": r.get::<_, Option<String>>(21)?,
                    "parent_id": r.get::<_, Option<String>>(22)?,
                    "is_parent": r.get::<_, i64>(23)?,
                    "subtask_seq": r.get::<_, Option<i64>>(24)?,
                    "role_label": r.get::<_, Option<String>>(25)?,
                    "cancelled_with_parent": r.get::<_, i64>(26)?,
                    "created_at": r.get::<_, i64>(15)?,
                    "updated_at": r.get::<_, i64>(16)?,
                    "project_id": project_id,
                }
            }),
        ))
    })? {
        let (cap_id, from_user, to_user, pid, mut val) = row?;
        if pid.as_deref().is_some_and(|p| private_project_ids.contains(p)) {
            continue;
        }
        // 附带该私密胶囊的回复事件
        let mut ce_st = db.prepare(
            "SELECT id, capsule_id, user_id, kind, body, created_at
             FROM capsule_events WHERE capsule_id=?1 ORDER BY created_at ASC, id ASC",
        )?;
        let events: Vec<Value> = ce_st
            .query_map([&cap_id], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "capsule_id": r.get::<_, String>(1)?,
                    "user_id": r.get::<_, String>(2)?,
                    "kind": r.get::<_, String>(3)?,
                    "body": r.get::<_, String>(4)?,
                    "created_at": r.get::<_, i64>(5)?,
                }))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        val["capsule_events"] = Value::Array(events);
        let mut single_set = HashSet::new();
        single_set.insert(cap_id.clone());
        let cap_atts = crate::attachment_store::export_snapshot_attachments(
            db,
            crate::attachment_store::objects_dir_for_conn(db).as_deref(),
            &single_set,
        )?;
        val["capsule_attachments"] = Value::Array(cap_atts);
        sanitize_l0_excluded_fields(&mut val);
        let mut participants = vec![from_user];
        if !participants.contains(&to_user) {
            participants.push(to_user);
        }
        out.push((cap_id, participants, val));
    }
    Ok(out)
}

/// 快照业务内容的摘要，用于判断是否需要自动生成；不含随访问变化的在线时间。
pub(crate) fn content_fingerprint(db: &Connection) -> Result<String, ApiError> {
    let private: Vec<String> = db
        .prepare("SELECT id FROM hub_projects WHERE visibility='private' ORDER BY id")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    let set: HashSet<String> = private.iter().cloned().collect();
    let mut l1 = export_public_l1_payload(db, &set)?;
    for u in l1["users"].as_array_mut().into_iter().flatten() {
        u["last_seen"] = Value::Null;
    }
    let mut parts = vec![sha256_hex(l1.to_string().as_bytes())];
    for id in &private {
        parts.push(sha256_hex(export_private_project_l2_payload(db, id)?.1.to_string().as_bytes()));
    }
    for (_, _, v) in export_direct_capsules_l2(db, &set)?.into_iter().chain(crate::private_bots::snapshots(db)?).chain(crate::mesh::snapshots(db)?) {
        parts.push(sha256_hex(v.to_string().as_bytes()));
    }
    Ok(sha256_hex(parts.join("\n").as_bytes()))
}

const KEEP_MANIFESTS: i64 = 14;

/// 内部核心：从当前 Hub SQLite 构建完整三级加密快照并持久化到副本表。
pub(crate) fn build_and_persist_snapshot(
    db: &Connection,
    cipher: &feishu::HubSecretCipher,
    incoming_vault: Option<SealedHubVault>,
    override_wrap_pk: Option<&str>,
) -> Result<FullSnapshotBundle, ApiError> {
    let mut meta = load_replica_meta(db, cipher)?;
    if meta.fenced_readonly {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "当前 Hub 已处于防脑裂只读隔离态".into(),
        ));
    }
    let (team_id, _) = projects::load_team_meta(db)?;
    let now = now_ms();

    // 1. 解析并持久化最新 L3 SealedHubVault
    let sealed_vault = if let Some(v) = incoming_vault {
        v.verify_outer_hash()
            .map_err(|e| bad(&format!("SealedHubVault 外层哈希无效：{e}")))?;
        if v.team_id != team_id {
            return Err(bad("SealedHubVault 的 team_id 与当前团队不一致"));
        }
        let v_json = serde_json::to_string(&v)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        db.execute(
            "INSERT OR REPLACE INTO replica_vaults(vault_seq, team_epoch, recovery_gen, cipher_sha256, vault_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                v.vault_seq as i64,
                v.team_epoch as i64,
                v.recovery_gen as i64,
                v.cipher_sha256,
                v_json,
                now
            ],
        )?;
        let next_genesis = if meta.team_genesis_pubkey.is_empty() {
            v.team_genesis_pubkey_b64.clone()
        } else {
            meta.team_genesis_pubkey.clone()
        };
        let next_wrap = override_wrap_pk
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or(meta.recovery_wrap_pubkey.clone());
        db.execute(
            "UPDATE replica_meta SET vault_seq=?1, recovery_gen=?2, team_genesis_pubkey=?3, recovery_wrap_pubkey=?4, updated_at=?5 WHERE id=1",
            params![v.vault_seq as i64, v.recovery_gen as i64, next_genesis, next_wrap, now],
        )?;
        meta = load_replica_meta(db, cipher)?;
        v
    } else {
        let vault_json: String = db
            .query_row(
                "SELECT vault_json FROM replica_vaults ORDER BY vault_seq DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| bad("尚未上传 L3 SealedHubVault，请先由管理员密封飞书与中心密钥"))?;
        serde_json::from_str(&vault_json)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    };

    let key_directory = load_key_directory(db)?;
    let active_devices: Vec<&KeyDirectoryEntry> = key_directory
        .iter()
        .filter(|d| d.revoked_epoch.is_none())
        .collect();
    let mut devices_by_user: HashMap<&str, Vec<&KeyDirectoryEntry>> = HashMap::new();
    for dev in &active_devices {
        devices_by_user
            .entry(dev.user_id.as_str())
            .or_default()
            .push(*dev);
    }

    // 收集所有 private 项目 ID
    let mut priv_st = db.prepare(
        "SELECT id FROM hub_projects WHERE visibility='private' ORDER BY id ASC",
    )?;
    let private_project_ids_vec: Vec<String> = priv_st
        .query_map([], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let private_project_ids: HashSet<String> = private_project_ids_vec.iter().cloned().collect();

    let mut key_envelopes = Vec::new();
    let mut streams = Vec::new();
    let mut blobs = Vec::new();
    let mut stream_tips = BTreeMap::new();

    let wrap_pk_opt = if meta.recovery_wrap_pubkey.is_empty() {
        None
    } else {
        Some(meta.recovery_wrap_pubkey.as_str())
    };

    // 当前事件总序（无签名事件时以 1 兜底）
    let latest_event_seq: i64 = db
        .query_row(
            "SELECT COALESCE(MAX(hub_seq), 0) FROM replica_events WHERE quarantined=0",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);

    // 2. 构建 L1 公开/团队流（TEK -> 全体活跃成员设备 + recovery_root）
    let l1_blind = blind_stream_id(&meta.team_salt, "team:public");
    let l1_payload = export_public_l1_payload(db, &private_project_ids)?;
    let l1_bytes = serde_json::to_vec(&l1_payload)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let mut tek = random_key_32().map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let l1_blob = EncryptedCasBlob::seal(&tek, l1_blind.as_bytes(), EncTier::Tek, &l1_bytes)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    for dev in &active_devices {
        let env = WrappedStreamKey::wrap(
            &team_id,
            &l1_blind,
            EncTier::Tek,
            meta.team_epoch,
            "device",
            &dev.device_id,
            &dev.kex_pubkey_b64,
            &tek,
        )
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        key_envelopes.push(env);
    }
    if let Some(rwp) = wrap_pk_opt {
        key_envelopes.push(
            WrappedStreamKey::wrap(
                &team_id,
                &l1_blind,
                EncTier::Tek,
                meta.team_epoch,
                "recovery_root",
                "recovery_root",
                rwp,
                &tek,
            )
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
        );
    }
    tek.zeroize();

    let l1_tip_hash = sha256_hex(format!("l1:{}:{}", l1_blob.cipher_sha256, latest_event_seq).as_bytes());
    let l1_root = compute_merkle_root(&[l1_blob.cipher_sha256.clone()]);
    stream_tips.insert(
        l1_blind.clone(),
        StreamTip {
            hub_seq: latest_event_seq,
            tip_event_hash: l1_tip_hash.clone(),
            state_merkle_root: l1_root,
        },
    );
    streams.push(EncryptedStreamSnapshot {
        blind_stream_id: l1_blind,
        enc_tier: EncTier::Tek,
        stream_epoch: meta.team_epoch,
        hub_seq: latest_event_seq,
        tip_event_hash: l1_tip_hash,
        blob_hashes: vec![l1_blob.cipher_sha256.clone()],
    });
    blobs.push(l1_blob);

    // 3. 构建 L2 私有项目流（PEK -> 仅该项目显式成员设备 + recovery_root；未入项成员含 admin 零信封）
    for proj_id in &private_project_ids_vec {
        let (member_ids, payload) = export_private_project_l2_payload(db, proj_id)?;
        let blind = blind_stream_id(&meta.team_salt, &format!("project:{proj_id}"));
        let bytes = serde_json::to_vec(&payload)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let mut pek = random_key_32()
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let blob = EncryptedCasBlob::seal(&pek, blind.as_bytes(), EncTier::Pek, &bytes)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        for uid in &member_ids {
            if let Some(devs) = devices_by_user.get(uid.as_str()) {
                for dev in devs {
                    key_envelopes.push(
                        WrappedStreamKey::wrap(
                            &team_id,
                            &blind,
                            EncTier::Pek,
                            meta.team_epoch,
                            "device",
                            &dev.device_id,
                            &dev.kex_pubkey_b64,
                            &pek,
                        )
                        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
                    );
                }
            }
        }
        if let Some(rwp) = wrap_pk_opt {
            key_envelopes.push(
                WrappedStreamKey::wrap(
                    &team_id,
                    &blind,
                    EncTier::Pek,
                    meta.team_epoch,
                    "recovery_root",
                    "recovery_root",
                    rwp,
                    &pek,
                )
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
            );
        }
        pek.zeroize();

        let tip_hash = sha256_hex(format!("l2p:{}:{}", blob.cipher_sha256, latest_event_seq).as_bytes());
        let root = compute_merkle_root(&[blob.cipher_sha256.clone()]);
        stream_tips.insert(
            blind.clone(),
            StreamTip {
                hub_seq: latest_event_seq,
                tip_event_hash: tip_hash.clone(),
                state_merkle_root: root,
            },
        );
        streams.push(EncryptedStreamSnapshot {
            blind_stream_id: blind,
            enc_tier: EncTier::Pek,
            stream_epoch: meta.team_epoch,
            hub_seq: latest_event_seq,
            tip_event_hash: tip_hash,
            blob_hashes: vec![blob.cipher_sha256.clone()],
        });
        blobs.push(blob);
    }

    // 4. 构建 L2 双人定向私密胶囊流（CEK -> 仅收发双方设备 + recovery_root）
    for (cap_id, participants, payload) in export_direct_capsules_l2(db, &private_project_ids)?.into_iter().chain(crate::private_bots::snapshots(db)?).chain(crate::mesh::snapshots(db)?) {
        let blind = blind_stream_id(&meta.team_salt, &format!("capsule:{cap_id}"));
        let bytes = serde_json::to_vec(&payload)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let mut cek = random_key_32()
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let blob = EncryptedCasBlob::seal(&cek, blind.as_bytes(), EncTier::Cek, &bytes)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        for uid in &participants {
            if let Some(devs) = devices_by_user.get(uid.as_str()) {
                for dev in devs {
                    key_envelopes.push(
                        WrappedStreamKey::wrap(
                            &team_id,
                            &blind,
                            EncTier::Cek,
                            meta.team_epoch,
                            "device",
                            &dev.device_id,
                            &dev.kex_pubkey_b64,
                            &cek,
                        )
                        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
                    );
                }
            }
        }
        if let Some(rwp) = wrap_pk_opt {
            key_envelopes.push(
                WrappedStreamKey::wrap(
                    &team_id,
                    &blind,
                    EncTier::Cek,
                    meta.team_epoch,
                    "recovery_root",
                    "recovery_root",
                    rwp,
                    &cek,
                )
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
            );
        }
        cek.zeroize();

        let tip_hash = sha256_hex(format!("l2c:{}:{}", blob.cipher_sha256, latest_event_seq).as_bytes());
        let root = compute_merkle_root(&[blob.cipher_sha256.clone()]);
        stream_tips.insert(
            blind.clone(),
            StreamTip {
                hub_seq: latest_event_seq,
                tip_event_hash: tip_hash.clone(),
                state_merkle_root: root,
            },
        );
        streams.push(EncryptedStreamSnapshot {
            blind_stream_id: blind,
            enc_tier: EncTier::Cek,
            stream_epoch: meta.team_epoch,
            hub_seq: latest_event_seq,
            tip_event_hash: tip_hash,
            blob_hashes: vec![blob.cipher_sha256.clone()],
        });
        blobs.push(blob);
    }

    // 5. 生成并由当前纪元 Hub 实例签名密钥签署 SnapshotBundleManifest
    let genesis = if meta.team_genesis_pubkey.is_empty() {
        sealed_vault.team_genesis_pubkey_b64.clone()
    } else {
        meta.team_genesis_pubkey.clone()
    };
    let manifest = SnapshotBundleManifest::sign_new(
        team_id.clone(),
        genesis,
        meta.team_epoch,
        meta.recovery_gen,
        sealed_vault.vault_seq,
        sealed_vault.cipher_sha256.clone(),
        stream_tips,
        now,
        meta.hub_instance_id.clone(),
        |d, p| meta.hub_signing_key.sign_domain(d, p),
    )
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    // 6. 持久化加密块、流索引、密钥信封与总清单
    // 每份快照用全新密钥加密，旧快照的密文块不会再被引用
    let stale: Vec<String> = db
        .prepare("SELECT blob_hashes_json FROM replica_streams")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?
        .iter()
        .flat_map(|j| serde_json::from_str::<Vec<String>>(j).unwrap_or_default())
        .collect();
    for h in stale {
        db.execute("DELETE FROM replica_blobs WHERE cipher_sha256=?1", [h])?;
    }
    db.execute("DELETE FROM replica_streams", [])?;
    db.execute("DELETE FROM replica_key_envelopes", [])?;
    for blob in &blobs {
        let tier = serde_json::to_string(&blob.enc_tier).unwrap_or_else(|_| "\"tek\"".into());
        db.execute(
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
    }
    for env in &key_envelopes {
        let tier = serde_json::to_string(&env.enc_tier).unwrap_or_else(|_| "\"tek\"".into());
        let env_json = serde_json::to_string(&env.envelope)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        db.execute(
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
    for stream in &streams {
        let tier = serde_json::to_string(&stream.enc_tier).unwrap_or_else(|_| "\"tek\"".into());
        let hashes_json = serde_json::to_string(&stream.blob_hashes)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        db.execute(
            "INSERT INTO replica_streams(blind_stream_id, enc_tier, stream_epoch, hub_seq, tip_event_hash, blob_hashes_json, updated_at)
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
    let manifest_json = serde_json::to_string(&manifest)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    db.execute(
        "INSERT INTO replica_manifests(team_epoch, vault_seq, manifest_json, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![meta.team_epoch as i64, sealed_vault.vault_seq as i64, manifest_json, now],
    )?;

    let bundle = FullSnapshotBundle {
        manifest,
        sealed_vault,
        key_directory,
        key_envelopes,
        streams,
        blobs,
    };
    let bytes = serde_json::to_vec(&bundle).map_err(|_|bad("快照编码失败"))?.len() as i64;
    db.execute("INSERT OR REPLACE INTO replica_sizes VALUES(?1,?2)", params![db.last_insert_rowid(), bytes])?;
    // 只有最新一份可下载，更早的只留签名清单备查
    db.execute("DELETE FROM replica_manifests WHERE id NOT IN (SELECT id FROM replica_manifests ORDER BY id DESC LIMIT ?1)", [KEEP_MANIFESTS])?;
    db.execute("DELETE FROM replica_sizes WHERE snapshot NOT IN (SELECT id FROM replica_manifests)", [])?;
    db.execute("DELETE FROM replica_receipts WHERE snapshot NOT IN (SELECT id FROM replica_manifests)", [])?;
    Ok(bundle)
}

/// `POST /api/replica/snapshot/build`：管理员触发生成最新完整三级加密快照。
pub async fn build_snapshot(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<BuildSnapshotReq>,
) -> ApiResult {
    let user = hub.auth(&headers)?;
    require_admin(&user)?;
    let db = hub.db();
    let bundle = build_and_persist_snapshot(
        &db,
        &hub.cipher,
        req.sealed_vault,
        req.recovery_wrap_pubkey_b64.as_deref(),
    )?;
    Ok(Json(json!({
        "ok": true,
        "manifest": bundle.manifest,
        "stream_count": bundle.streams.len(),
        "blob_count": bundle.blobs.len(),
        "envelope_count": bundle.key_envelopes.len(),
    })))
}

/// `GET /api/replica/snapshot`：任意已认证成员下载完整加密快照包（L1 + L2 盲密文 + L3 SealedHubVault）。
pub async fn get_snapshot(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let _user = hub.auth(&headers)?;
    let db = hub.db();
    let meta = load_replica_meta(&db, &hub.cipher)?;

    let (snapshot,manifest_json): (i64,String) = db
        .query_row(
            "SELECT id,manifest_json FROM replica_manifests ORDER BY id DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?,r.get(1)?)),
        )
        .optional()?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "尚未生成完整加密快照".into()))?;
    let manifest: SnapshotBundleManifest = serde_json::from_str(&manifest_json)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let vault_json: String = db
        .query_row(
            "SELECT vault_json FROM replica_vaults WHERE vault_seq=?1",
            [manifest.vault_seq as i64],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "未找到对应版本的 SealedHubVault".into()))?;
    let sealed_vault: SealedHubVault = serde_json::from_str(&vault_json)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let key_directory = load_key_directory(&db)?;

    let mut env_st = db.prepare(
        "SELECT stream_id, enc_tier, epoch, recipient_kind, recipient_id, envelope_json
         FROM replica_key_envelopes ORDER BY stream_id ASC, epoch ASC, recipient_id ASC",
    )?;
    let mut key_envelopes = Vec::new();
    for row in env_st.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)? as u64,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
        ))
    })? {
        let (stream_id, tier_json, epoch, recipient_kind, recipient_id, env_json) = row?;
        key_envelopes.push(WrappedStreamKey {
            stream_id,
            enc_tier: serde_json::from_str(&tier_json).unwrap_or(EncTier::Tek),
            epoch,
            recipient_kind,
            recipient_id,
            envelope: serde_json::from_str(&env_json)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?,
        });
    }

    let mut st_stmt = db.prepare(
        "SELECT blind_stream_id, enc_tier, stream_epoch, hub_seq, tip_event_hash, blob_hashes_json
         FROM replica_streams ORDER BY blind_stream_id ASC",
    )?;
    let mut streams = Vec::new();
    let mut needed = std::collections::BTreeSet::new();
    for row in st_stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)? as u64,
            r.get::<_, i64>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
        ))
    })? {
        let (blind_stream_id, tier_json, stream_epoch, hub_seq, tip_event_hash, hashes_json) = row?;
        let blob_hashes: Vec<String> = serde_json::from_str(&hashes_json)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        for h in &blob_hashes {
            needed.insert(h.clone());
        }
        streams.push(EncryptedStreamSnapshot {
            blind_stream_id,
            enc_tier: serde_json::from_str(&tier_json).unwrap_or(EncTier::Tek),
            stream_epoch,
            hub_seq,
            tip_event_hash,
            blob_hashes,
        });
    }

    let mut blobs = Vec::with_capacity(needed.len());
    for h in needed {
        let row = db.query_row(
            "SELECT plain_sha256, cipher_sha256, padded_cipher_len, enc_tier, ciphertext_b64
             FROM replica_blobs WHERE cipher_sha256=?1",
            [&h],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? as usize,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )?;
        blobs.push(EncryptedCasBlob {
            plain_sha256: row.0,
            cipher_sha256: row.1,
            padded_cipher_len: row.2,
            enc_tier: serde_json::from_str(&row.3).unwrap_or(EncTier::Tek),
            ciphertext_b64: row.4,
        });
    }

    let bundle = FullSnapshotBundle {
        manifest,
        sealed_vault,
        key_directory,
        key_envelopes,
        streams,
        blobs,
    };

    // 从备份重建过的中心附上纪元证书，成员据此接受新的签名密钥
    let epoch_cert = db
        .query_row("SELECT cert_json FROM replica_epoch_certs WHERE epoch=?1", [bundle.manifest.team_epoch as i64], |r| r.get::<_, String>(0))
        .optional()?
        .and_then(|c| serde_json::from_str::<Value>(&c).ok());

    Ok(Json(json!({
        "hub_instance_id": meta.hub_instance_id,
        "hub_signing_pubkey_b64": meta.hub_signing_pubkey_b64,
        "epoch_cert": epoch_cert,
        "snapshot": snapshot,
        "bundle": bundle,
    })))
}

const MAX_EVENT_PAGE_LIMIT: i64 = 200;
const MAX_BLOB_FETCH_HASHES: usize = 50;
const MAX_BLOB_FETCH_BYTES: usize = 4 * 1024 * 1024;
const STATE_MANIFEST_JUMP_LAG: i64 = 2000;

#[derive(Deserialize, Default)]
pub struct HandshakeReq {
    #[serde(default)]
    pub min_accepted_epoch: u64,
    #[serde(default)]
    pub client_vault_seq: u64,
    #[serde(default)]
    pub client_after_seq: i64,
    #[serde(default)]
    pub stream_cursors: HashMap<String, i64>,
}

/// `POST /api/replica/handshake`：增量同步对账（含防回滚纪元检测、`vault_seq` 更新提示与 >2000 条落后时的 `state_manifest` 跳跃模式）。
pub async fn handshake(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<HandshakeReq>,
) -> ApiResult {
    let _user = hub.auth(&headers)?;
    let db = hub.db();
    let meta = load_replica_meta(&db, &hub.cipher)?;
    let (team_id, _) = projects::load_team_meta(&db)?;

    // 若客户端已确认更高纪元，显式告知回滚风险（409 + ERR_EPOCH_ROLLBACK）
    if req.min_accepted_epoch > meta.team_epoch {
        return Err(ApiError(
            StatusCode::CONFLICT,
            format!(
                "ERR_EPOCH_ROLLBACK: 目标中心纪元 {} 低于本机已确认纪元 {}，可能为过期快照或回滚攻击",
                meta.team_epoch, req.min_accepted_epoch
            ),
        ));
    }

    let latest_seq: i64 = db
        .query_row(
            "SELECT COALESCE(MAX(hub_seq), 0) FROM replica_events WHERE quarantined=0",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let lag = (latest_seq - req.client_after_seq).max(0);
    let catch_up_mode = if lag > STATE_MANIFEST_JUMP_LAG {
        "state_manifest"
    } else {
        "incremental"
    };

    let mut st = db.prepare(
        "SELECT blind_stream_id, MAX(hub_seq), COUNT(*)
         FROM replica_events WHERE quarantined=0
         GROUP BY blind_stream_id ORDER BY blind_stream_id ASC",
    )?;
    let mut streams = Vec::new();
    for row in st.query_map([], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
    })? {
        let (sid, max_seq, count) = row?;
        let client_seq = req.stream_cursors.get(&sid).copied().unwrap_or(0);
        streams.push(json!({
            "blind_stream_id": sid,
            "hub_seq": max_seq,
            "client_seq": client_seq,
            "behind": (max_seq - client_seq).max(0),
            "event_count": count,
        }));
    }

    Ok(Json(json!({
        "team_id": team_id,
        "team_genesis_pubkey_b64": meta.team_genesis_pubkey,
        "team_epoch": meta.team_epoch,
        "recovery_gen": meta.recovery_gen,
        "vault_seq": meta.vault_seq,
        "vault_needs_update": meta.vault_seq > req.client_vault_seq,
        "latest_hub_seq": latest_seq,
        "lag": lag,
        "catch_up_mode": catch_up_mode,
        "fenced_readonly": meta.fenced_readonly,
        "hub_instance_id": meta.hub_instance_id,
        "hub_signing_pubkey_b64": meta.hub_signing_pubkey_b64,
        "streams": streams,
    })))
}

#[derive(Deserialize, Default)]
pub struct ListEventsQuery {
    #[serde(default)]
    pub after_seq: i64,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub blind_stream_id: Option<String>,
}

/// `GET /api/replica/events`：分页拉取已定序签名事件（单页 `<= 200` 条，仅返回密文信封）。
pub async fn list_events(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Query(q): Query<ListEventsQuery>,
) -> ApiResult {
    let _user = hub.auth(&headers)?;
    let db = hub.db();
    let limit = q.limit.unwrap_or(MAX_EVENT_PAGE_LIMIT).clamp(1, MAX_EVENT_PAGE_LIMIT);

    let mut events = Vec::new();
    let mut next_after = q.after_seq;

    if let Some(ref sid) = q.blind_stream_id
        && !sid.trim().is_empty()
    {
        let mut st = db.prepare(
            "SELECT hub_seq, event_json FROM replica_events
             WHERE quarantined=0 AND blind_stream_id=?1 AND hub_seq>?2
             ORDER BY hub_seq ASC LIMIT ?3",
        )?;
        for row in st.query_map(params![sid.trim(), q.after_seq, limit], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })? {
            let (seq, raw) = row?;
            next_after = seq;
            let ev: SignedReplicaEvent = serde_json::from_str(&raw)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            events.push(ev);
        }
    } else {
        let mut st = db.prepare(
            "SELECT hub_seq, event_json FROM replica_events
             WHERE quarantined=0 AND hub_seq>?1
             ORDER BY hub_seq ASC LIMIT ?2",
        )?;
        for row in st.query_map(params![q.after_seq, limit], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })? {
            let (seq, raw) = row?;
            next_after = seq;
            let ev: SignedReplicaEvent = serde_json::from_str(&raw)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            events.push(ev);
        }
    }

    let has_more = (events.len() as i64) >= limit;
    Ok(Json(json!({
        "events": events,
        "next_after_seq": next_after,
        "has_more": has_more,
    })))
}

#[derive(Deserialize)]
pub struct PushEventsReq {
    pub events: Vec<SignedReplicaEvent>,
}

/// `POST /api/replica/events/push`：批量接收客户端签名事件（含离线子链 `E1 -> E2 -> E3`）。
/// 校验 `event_hash`、作者签名、`hub_bridge` 作用域与设备吊销态（被吊销设备的无回执离线事件转入隔离审计表）；
/// 合法事件在信封外层附加 `hub_receipt`（绝不改动内层 `event_hash`）并通过盲化 SSE 广播更新。
pub async fn push_events(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<PushEventsReq>,
) -> ApiResult {
    let _user = hub.auth(&headers)?;
    if req.events.len() > MAX_EVENT_PAGE_LIMIT as usize {
        return Err(bad("单次推送事件数不可超过 200 条"));
    }

    let (accepted, quarantined, sse_notices) = {
        let db = hub.db();
        let meta = load_replica_meta(&db, &hub.cipher)?;
        if meta.fenced_readonly {
            return Err(ApiError(
                StatusCode::CONFLICT,
                "当前 Hub 已处于防脑裂只读隔离态，拒绝写入事件".into(),
            ));
        }
        let (team_id, _) = projects::load_team_meta(&db)?;
        let dir = load_key_directory(&db)?;
        let dir_map: HashMap<String, KeyDirectoryEntry> = dir
            .into_iter()
            .map(|d| (d.device_id.clone(), d))
            .collect();

        let mut accepted: Vec<SignedReplicaEvent> = Vec::new();
        let mut quarantined: Vec<Value> = Vec::new();
        let mut sse_notices: Vec<(String, i64, String)> = Vec::new();
        let now = now_ms();

        for mut ev in req.events {
            if ev.team_id != team_id {
                return Err(bad("事件 team_id 与当前团队不匹配"));
            }
            // 幂等去重：同 event_hash 已落库直接返回既有带回执事件
            if let Some(existing_json) = db
                .query_row(
                    "SELECT event_json FROM replica_events WHERE event_hash=?1 AND quarantined=0",
                    [&ev.event_hash],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
            {
                let existing: SignedReplicaEvent = serde_json::from_str(&existing_json)
                    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                accepted.push(existing);
                continue;
            }

            // 校验签名者公钥与权限范围
            if ev.signer.kind == EventSignerKind::HubBridge {
                if let Err(e) = enforce_hub_bridge_scope(&ev.entity_kind) {
                    return Err(ApiError(StatusCode::FORBIDDEN, e.to_string()));
                }
                if ev.signer.device_id != meta.hub_instance_id {
                    return Err(ApiError(
                        StatusCode::FORBIDDEN,
                        "未知的 hub_bridge 实例标识".into(),
                    ));
                }
                ev.verify_author(&meta.hub_signing_pubkey_b64)
                    .map_err(|e| bad(&format!("hub_bridge 事件验签失败：{e}")))?;
            } else {
                let Some(entry) = dir_map.get(&ev.signer.device_id) else {
                    return Err(ApiError(
                        StatusCode::FORBIDDEN,
                        format!("签名设备 {} 未登记在公钥名册中", ev.signer.device_id),
                    ));
                };
                ev.verify_author(&entry.signing_pubkey_b64)
                    .map_err(|e| bad(&format!("成员事件验签失败：{e}")))?;

                // 安全撤权优先：已被吊销设备的无回执离线事件拒入主链并转入隔离审计表
                if let Some(rev_ep) = entry.revoked_epoch
                    && ev.hub_receipt.is_none()
                {
                    let reason = format!(
                        "设备 {} 已于 epoch={rev_ep} 被吊销，离线事件已隔离审计",
                        ev.signer.device_id
                    );
                    let raw = serde_json::to_string(&ev)
                        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                    db.execute(
                        "INSERT OR IGNORE INTO replica_events(
                           event_hash, blind_stream_id, team_epoch, signer_device_id,
                           lamport_ts, wall_time_ms, event_json, quarantined, quarantine_reason, created_at
                         ) VALUES (?1,?2,?3,?4,?5,?6,?7,1,?8,?9)",
                        params![
                            ev.event_hash,
                            ev.stream_id,
                            ev.team_epoch as i64,
                            ev.signer.device_id,
                            ev.lamport_ts as i64,
                            ev.wall_time_ms,
                            raw,
                            reason,
                            now
                        ],
                    )?;
                    quarantined.push(json!({
                        "event_hash": ev.event_hash,
                        "event_id": ev.event_id,
                        "reason": reason,
                    }));
                    continue;
                }
            }

            // 为离线新建胶囊顺延分配正式 #H-<no>
            let assigned_no = if ev.entity_kind == "capsule" && ev.op == "upsert" && ev.base_rev == 0 {
                let max_cap: i64 = db
                    .query_row("SELECT COALESCE(MAX(no), 0) FROM capsules", [], |r| r.get(0))
                    .unwrap_or(0);
                let max_ev_no: i64 = db
                    .query_row(
                        "SELECT COUNT(*) FROM replica_events WHERE quarantined=0",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                Some(max_cap + max_ev_no + 1)
            } else {
                None
            };

            // 插入获取单调 hub_seq 后在外层附加 hub_receipt（不改动 event_hash！）
            db.execute(
                "INSERT INTO replica_events(
                   event_hash, blind_stream_id, team_epoch, signer_device_id,
                   lamport_ts, wall_time_ms, event_json, quarantined, quarantine_reason, created_at
                 ) VALUES (?1,?2,?3,?4,?5,?6,'{}',0,NULL,?7)",
                params![
                    ev.event_hash,
                    ev.stream_id,
                    ev.team_epoch as i64,
                    ev.signer.device_id,
                    ev.lamport_ts as i64,
                    ev.wall_time_ms,
                    now
                ],
            )?;
            let hub_seq = db.last_insert_rowid();
            ev.attach_hub_receipt(
                meta.hub_instance_id.clone(),
                meta.team_epoch,
                hub_seq,
                assigned_no,
                now,
                &meta.hub_signing_key,
            )
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

            let final_json = serde_json::to_string(&ev)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            db.execute(
                "UPDATE replica_events SET event_json=?1 WHERE hub_seq=?2",
                params![final_json, hub_seq],
            )?;

            sse_notices.push((ev.stream_id.clone(), hub_seq, ev.event_hash.clone()));
            accepted.push(ev);
        }

        (accepted, quarantined, sse_notices)
    };

    for (sid, seq, hash) in sse_notices {
        hub.stream.notify_replica_stream_updated(sid, seq, hash);
    }

    Ok(Json(json!({
        "ok": true,
        "accepted": accepted,
        "quarantined": quarantined,
    })))
}

#[derive(Deserialize)]
pub struct FetchBlobsReq {
    pub hashes: Vec<String>,
}

/// `POST /api/replica/blobs/fetch`：按 `cipher_sha256` 批量拉取缺失加密块（严格限流 `<= 50` 个哈希且 `<= 4 MiB`）。
pub async fn fetch_blobs(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<FetchBlobsReq>,
) -> ApiResult {
    let _user = hub.auth(&headers)?;
    if req.hashes.len() > MAX_BLOB_FETCH_HASHES {
        return Err(bad("单批最多拉取 50 个加密块哈希"));
    }
    let db = hub.db();
    let mut blobs = Vec::new();
    let mut missing = Vec::new();
    let mut total_bytes = 0usize;

    for h in req.hashes {
        let row: Option<(String, String, i64, String, String)> = db
            .query_row(
                "SELECT plain_sha256, cipher_sha256, padded_cipher_len, enc_tier, ciphertext_b64
                 FROM replica_blobs WHERE cipher_sha256=?1",
                [&h],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        match row {
            Some((plain_sha256, cipher_sha256, padded_cipher_len, tier_json, ciphertext_b64)) => {
                let sz = padded_cipher_len.max(0) as usize;
                if total_bytes + sz > MAX_BLOB_FETCH_BYTES && !blobs.is_empty() {
                    missing.push(h);
                    continue;
                }
                total_bytes += sz;
                blobs.push(EncryptedCasBlob {
                    plain_sha256,
                    cipher_sha256,
                    padded_cipher_len: sz,
                    enc_tier: serde_json::from_str(&tier_json).unwrap_or(EncTier::Tek),
                    ciphertext_b64,
                });
            }
            None => missing.push(h),
        }
    }

    Ok(Json(json!({
        "blobs": blobs,
        "missing": missing,
        "total_bytes": total_bytes,
    })))
}

#[derive(Deserialize)]
pub struct UploadBlobsReq {
    pub blobs: Vec<EncryptedCasBlob>,
}

/// `POST /api/replica/blobs/upload`：上传客户端签发离线事件引用的加密 CAS 块（逐块校验密文 SHA-256）。
pub async fn upload_blobs(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<UploadBlobsReq>,
) -> ApiResult {
    let _user = hub.auth(&headers)?;
    if req.blobs.len() > MAX_BLOB_FETCH_HASHES {
        return Err(bad("单批最多上传 50 个加密块"));
    }
    let db = hub.db();
    let meta = load_replica_meta(&db, &hub.cipher)?;
    if meta.fenced_readonly {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "当前 Hub 已处于防脑裂只读隔离态".into(),
        ));
    }
    let now = now_ms();
    let mut stored = 0usize;
    for blob in &req.blobs {
        blob.verify_ciphertext_hash()
            .map_err(|e| bad(&format!("加密块密文 SHA-256 校验失败：{e}")))?;
        let tier = serde_json::to_string(&blob.enc_tier).unwrap_or_else(|_| "\"tek\"".into());
        db.execute(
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
        stored += 1;
    }
    Ok(Json(json!({ "ok": true, "stored": stored })))
}

/// `GET /api/replica/state-manifest`：落后 >2000 条事件的设备冷启动跳跃追平（最新签名清单 + 全链轻量事件头 + 活跃加密块哈希表）。
pub async fn state_manifest(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let _user = hub.auth(&headers)?;
    let db = hub.db();
    let meta = load_replica_meta(&db, &hub.cipher)?;

    let manifest: Option<SnapshotBundleManifest> = db
        .query_row(
            "SELECT manifest_json FROM replica_manifests ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .map(|raw| serde_json::from_str(&raw))
        .transpose()
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let mut ev_st = db.prepare(
        "SELECT event_json FROM replica_events WHERE quarantined=0 ORDER BY hub_seq ASC",
    )?;
    let mut headers_chain: Vec<EventHeader> = Vec::new();
    for row in ev_st.query_map([], |r| r.get::<_, String>(0))? {
        let ev: SignedReplicaEvent = serde_json::from_str(&row?)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        headers_chain.push(ev.header());
    }

    let mut active_hashes = std::collections::BTreeSet::new();
    let mut st = db.prepare("SELECT blob_hashes_json FROM replica_streams")?;
    for row in st.query_map([], |r| r.get::<_, String>(0))? {
        let hashes: Vec<String> = serde_json::from_str(&row?).unwrap_or_default();
        for h in hashes {
            active_hashes.insert(h);
        }
    }

    Ok(Json(json!({
        "team_epoch": meta.team_epoch,
        "vault_seq": meta.vault_seq,
        "manifest": manifest,
        "event_headers": headers_chain,
        "active_blob_hashes": active_hashes.into_iter().collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
pub struct PersonalRelayPushReq {
    pub stream_id: String,
    pub events: Vec<SignedReplicaEvent>,
    #[serde(default)]
    pub blobs: Vec<EncryptedCasBlob>,
}

/// `POST /api/replica/personal/push`：个人多设备同步二期借团队 Hub 盲中继上传密文事件与 CAS 块。
/// Hub 与团队管理员均无 `PersonalSyncKey`，全程 0 明文可见，仅做密文哈希校验与按 `user_id` 隔离存储。
pub async fn personal_relay_push(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<PersonalRelayPushReq>,
) -> ApiResult {
    let user = hub.auth(&headers)?;
    let stream_id = req.stream_id.trim();
    if !stream_id.starts_with("personal:") {
        return Err(bad("个人盲中继仅接受 personal:<id> 流"));
    }
    let db = hub.db();
    let now = now_ms();
    let mut stored_blobs = 0usize;
    for blob in &req.blobs {
        blob.verify_ciphertext_hash()
            .map_err(|e| bad(&format!("个人密文块校验失败：{e}")))?;
        db.execute(
            "INSERT OR IGNORE INTO replica_personal_blobs(
               user_id, cipher_sha256, plain_sha256, padded_cipher_len, ciphertext_b64, created_at
             ) VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                user.id,
                blob.cipher_sha256,
                blob.plain_sha256,
                blob.padded_cipher_len as i64,
                blob.ciphertext_b64,
                now
            ],
        )?;
        stored_blobs += 1;
    }
    let mut stored_events = 0usize;
    for ev in &req.events {
        let raw = serde_json::to_string(ev)
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let n = db.execute(
            "INSERT OR IGNORE INTO replica_personal_events(user_id, stream_id, event_hash, event_json, created_at)
             VALUES (?1,?2,?3,?4,?5)",
            params![user.id, stream_id, ev.event_hash, raw, now],
        )?;
        stored_events += n;
    }
    Ok(Json(json!({
        "ok": true,
        "stored_events": stored_events,
        "stored_blobs": stored_blobs,
    })))
}

#[derive(Deserialize, Default)]
pub struct PersonalRelayPullQuery {
    #[serde(default)]
    pub after_seq: i64,
    #[serde(default)]
    pub stream_id: Option<String>,
}

/// `GET /api/replica/personal/pull`：仅返回当前登录成员自己的个人加密同步事件与密文块（跨成员 100% 隔离）。
pub async fn personal_relay_pull(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Query(q): Query<PersonalRelayPullQuery>,
) -> ApiResult {
    let user = hub.auth(&headers)?;
    let db = hub.db();

    let mut events = Vec::new();
    let mut next_seq = q.after_seq;
    let mut needed = std::collections::BTreeSet::new();

    if let Some(ref sid) = q.stream_id
        && !sid.trim().is_empty()
    {
        let mut st = db.prepare(
            "SELECT seq, event_json FROM replica_personal_events
             WHERE user_id=?1 AND stream_id=?2 AND seq>?3 ORDER BY seq ASC LIMIT 200",
        )?;
        for row in st.query_map(params![user.id, sid.trim(), q.after_seq], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })? {
            let (seq, raw) = row?;
            next_seq = seq;
            let ev: SignedReplicaEvent = serde_json::from_str(&raw)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            for b in &ev.blob_refs {
                needed.insert(b.cipher_sha256.clone());
            }
            events.push(ev);
        }
    } else {
        let mut st = db.prepare(
            "SELECT seq, event_json FROM replica_personal_events
             WHERE user_id=?1 AND seq>?2 ORDER BY seq ASC LIMIT 200",
        )?;
        for row in st.query_map(params![user.id, q.after_seq], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })? {
            let (seq, raw) = row?;
            next_seq = seq;
            let ev: SignedReplicaEvent = serde_json::from_str(&raw)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            for b in &ev.blob_refs {
                needed.insert(b.cipher_sha256.clone());
            }
            events.push(ev);
        }
    }

    let mut blobs = Vec::new();
    for h in needed {
        if let Some(row) = db
            .query_row(
                "SELECT plain_sha256, cipher_sha256, padded_cipher_len, ciphertext_b64
                 FROM replica_personal_blobs WHERE user_id=?1 AND cipher_sha256=?2",
                params![user.id, h],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)? as usize,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?
        {
            blobs.push(EncryptedCasBlob {
                plain_sha256: row.0,
                cipher_sha256: row.1,
                padded_cipher_len: row.2,
                enc_tier: EncTier::Tek,
                ciphertext_b64: row.3,
            });
        }
    }

    Ok(Json(json!({
        "events": events,
        "blobs": blobs,
        "next_after_seq": next_seq,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_core::crypto::DeviceKeyPair;
    use devpulse_core::replica::{HubVaultInnerPayload, LocalReplicaStore};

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
    async fn backup_status_and_receipts() {
        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let (app, _srv) = spawn_test_hub(hub.clone()).await;

        // 1. Setup Admin, invite Dev2 and PM1
        let (st, admin_res) = call_json(
            &app,
            "POST",
            "/api/setup",
            None,
            Some(json!({
                "username": "admin_r0",
                "display_name": "Admin",
                "password": "fake_password_admin_01",
                "team_name": "R0 Team"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{admin_res}");
        let admin_tok = admin_res["token"].as_str().unwrap().to_string();

        let team_id = admin_res["team_id"].as_str().unwrap().to_string();

        let (st, inv) = call_json(
            &app,
            "POST",
            "/api/invites",
            Some(&admin_tok),
            Some(json!({"role": "member", "max_uses": 5, "ttl_hours": 24})),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{inv}");
        let code = inv["invite"]["code"].as_str().unwrap().to_string();

        let (st, dev2_res) = call_json(
            &app,
            "POST",
            "/api/register",
            None,
            Some(json!({"invite_code": code, "username": "dev2_r0", "display_name": "Dev2", "password": "fake_password_dev2_01"})),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{dev2_res}");
        let dev2_tok = dev2_res["token"].as_str().unwrap().to_string();
        let status = "/api/replica/status";
        let init = "/api/replica/initialize";
        let ack = "/api/replica/ack";
        assert_eq!(call_json(&app,"GET",status,None,None).await.0,StatusCode::UNAUTHORIZED);
        let a = Some(admin_tok.as_str());
        let d = Some(dev2_tok.as_str());
        let get = || call_json(&app,"GET",status,a,None);
        assert_eq!(get().await.1["health"],"empty");
        let root = devpulse_core::replica::RecoveryRootKeys::generate().unwrap();
        let body = || Some(json!({"team_id":team_id,"wrap":root.recovery_wrap_pubkey_b64()}));
        assert_eq!(call_json(&app,"POST",init,d,body()).await.0,StatusCode::FORBIDDEN);
        let (code,v)=call_json(&app,"POST",init,a,body()).await;
        assert_eq!(code,StatusCode::OK,"{v}");
        assert_eq!(call_json(&app,"POST",init,a,body()).await.0,StatusCode::CONFLICT);
        let state=get().await.1;
        assert_eq!(state["health"],"pending","{state}");
        assert_eq!(state["password_set"],true);
        assert!(state["bytes"].as_i64().unwrap()>0);
        assert!(!state.to_string().contains("pubkey"));
        let response=call_json(&app,"GET","/api/replica/snapshot",d,None).await.1;
        assert_eq!(response["snapshot"],state["snapshot"]);
        use devpulse_core::replica::backup::check_copy;
        let dir=std::env::temp_dir().join(new_id());
        let pk=response["hub_signing_pubkey_b64"].as_str().unwrap();
        let mut bundle: FullSnapshotBundle=serde_json::from_value(response["bundle"].clone()).unwrap();
        let id=state["snapshot"].as_i64().unwrap();
        let at=state["created_at"].as_i64().unwrap();
        check_copy(&dir,&team_id,id,at,Some((&bundle,pk,None)),None).unwrap();
        check_copy(&dir,&team_id,id,at,None,Some(&root)).unwrap();
        let wrong=devpulse_core::replica::RecoveryRootKeys::generate().unwrap();
        assert!(check_copy(&dir,&team_id,id,at,None,Some(&wrong)).is_err());
        bundle.manifest.signature.clear();
        assert!(check_copy(&dir,&team_id,id,at,Some((&bundle,pk,None)),None).is_err());
        check_copy(&dir,&team_id,id,at,None,None).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        let receipt = || Some(json!({"snapshot":state["snapshot"],"installation":"a".repeat(64)}));
        for tok in [a,a,d] {
            assert_eq!(call_json(&app,"POST",ack,tok,receipt()).await.0,StatusCode::OK);
        }
        let s=get().await.1;
        assert_eq!(s["members"],2);
        assert_eq!(s["copies"],2);
        assert_eq!(s["health"],"healthy");
        // 自动快照：未满一天不做；内容没变只记检查时间；有变化才生成，旧密文块随之清除
        use crate::backup::auto_snapshot;
        let day=86_400_000;
        let count=|sql:&str| hub.db().query_row(sql,[],|r|r.get::<_,i64>(0)).unwrap();
        assert!(!auto_snapshot(&hub,now_ms()).unwrap());
        hub.db().execute("UPDATE replica_manifests SET created_at=created_at-?1",[2*day]).unwrap();
        assert_eq!(get().await.1["health"],"stale");
        let blobs=count("SELECT COUNT(*) FROM replica_blobs");
        assert!(auto_snapshot(&hub,now_ms()).unwrap());
        assert_ne!(get().await.1["health"],"stale");
        // 有人访问不算变化，只记检查时间
        assert!(!auto_snapshot(&hub,now_ms()+2*day).unwrap());
        hub.db().execute("UPDATE team_meta SET name='改名'",[]).unwrap();
        assert!(!auto_snapshot(&hub,now_ms()+2*day).unwrap(),"当天已检查");
        assert!(auto_snapshot(&hub,now_ms()+4*day).unwrap());
        assert_eq!(count("SELECT COUNT(*) FROM replica_blobs"),blobs);

        // 飞书凭据改过后提示重新封存，用密钥库里的授权才能封
        assert_eq!(get().await.1["reseal_needed"],false);
        hub.db().execute("INSERT OR REPLACE INTO feishu_config(id,app_id,ws_enabled,brand,updated_by,updated_at) VALUES(1,'cli_x',0,'feishu','',?1)",[now_ms()+1]).unwrap();
        assert_eq!(get().await.1["reseal_needed"],true);
        let v=call_json(&app,"GET","/api/replica/snapshot",a,None).await.1;
        let latest: FullSnapshotBundle=serde_json::from_value(v["bundle"].clone()).unwrap();
        let trust=HashMap::from([("hub-bootstrap-v1".to_string(),latest.manifest.team_genesis_pubkey_b64.clone())]);
        let inner=latest.sealed_vault.open_with_quorum_secret(root.recovery_wrap_secret(),&trust).unwrap();
        let reseal="/api/replica/reseal";
        let key=|k:&str| Some(json!({"authority_sk_b64":k}));
        assert_eq!(call_json(&app,"POST",reseal,d,key(&inner.team_authority_recovery_sk_b64)).await.0,StatusCode::FORBIDDEN);
        assert_eq!(call_json(&app,"POST",reseal,a,key(&wrong.authority_signing_key().seed_b64())).await.0,StatusCode::FORBIDDEN);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        assert_eq!(call_json(&app,"POST",reseal,a,key(&inner.team_authority_recovery_sk_b64)).await.0,StatusCode::OK);
        let after=get().await.1;
        assert_eq!((&after["reseal_needed"],&after["current"],&after["managed"]),(&json!(false),&json!(true),&json!(true)));
        let v=call_json(&app,"GET","/api/replica/snapshot",a,None).await.1;
        let latest: FullSnapshotBundle=serde_json::from_value(v["bundle"].clone()).unwrap();
        assert_eq!(latest.sealed_vault.open_with_quorum_secret(root.recovery_wrap_secret(),&trust).unwrap().feishu.app_id,"cli_x");
        hub.db().execute("UPDATE replica_receipts SET checked_at=0",[]).unwrap();
        assert_eq!(get().await.1["copies"],0);
        assert_eq!(call_json(&app,"POST","/api/replica/refresh",a,None).await.0,StatusCode::OK);
        assert_eq!(call_json(&app,"POST",ack,d,receipt()).await.0,StatusCode::CONFLICT);
    }

    /// 完整演练：旧中心丢失后，用本机快照和恢复文件在空白 Hub 上重建，成员副本能继续更新。
    #[tokio::test]
    async fn team_rebuilds_on_blank_hub_from_local_copy_and_recovery_root() {
        use devpulse_core::replica::{RecoveryRootKeys, TeamEpochCertificate, backup::{check_copy, restore_plan}};
        let (ha, hb) = (std::env::temp_dir().join(new_id()), std::env::temp_dir().join(new_id()));
        let local = std::env::temp_dir().join(new_id());
        std::fs::create_dir_all(&ha).unwrap();
        std::fs::create_dir_all(&hb).unwrap();
        let (a, _sa) = spawn_test_hub(Hub::open(&ha.join("hub.db")).unwrap()).await;
        let post = async |app: &str, path: &str, tok: Option<&str>, body: Value| {
            let (st, v) = call_json(app, "POST", path, tok, Some(body)).await;
            assert_eq!(st, StatusCode::OK, "{path} {v}");
            v
        };
        let admin = post(&a, "/api/setup", None, json!({"username":"boss","display_name":"Boss","password":"changeme-01","team_name":"T"})).await;
        let tok = admin["token"].as_str().unwrap().to_string();
        let team = admin["team_id"].as_str().unwrap().to_string();
        let code = post(&a, "/api/invites", Some(&tok), json!({"role":"member","max_uses":1,"ttl_hours":24})).await["invite"]["code"].clone();
        let dev = post(&a, "/api/register", None, json!({"invite_code":code,"username":"dev","display_name":"Dev","password":"changeme-02"})).await;
        let pid = post(&a, "/api/projects", Some(&tok), json!({"name":"私有","slug":"priv","visibility":"private"})).await["project"]["id"].clone();
        post(&a, "/api/kb/entries", Some(&tok), json!({"scope":"project","project_id":pid,"path":"p.md","title":"P","content":"PRIVATE_DOC"})).await;
        let open = post(&a, "/api/projects", Some(&tok), json!({"name":"公开","slug":"open","visibility":"team"})).await["project"]["id"].clone();
        post(&a, "/api/capsules", Some(&tok), json!({"project_id":open,"to_user":dev["user"]["id"],"title":"交接","body":"正文"})).await;

        let root = RecoveryRootKeys::generate().unwrap();
        post(&a, "/api/replica/initialize", Some(&tok), json!({"team_id":team,"wrap":root.recovery_wrap_pubkey_b64()})).await;
        post(&a, "/api/replica/refresh", Some(&tok), json!({})).await;
        let pull = async |app: &str, tok: &str, with_cert: bool, root: Option<&RecoveryRootKeys>| {
            let v = call_json(app, "GET", "/api/replica/snapshot", Some(tok), None).await.1;
            let b: FullSnapshotBundle = serde_json::from_value(v["bundle"].clone()).unwrap();
            let cert: Option<TeamEpochCertificate> = serde_json::from_value(v["epoch_cert"].clone()).unwrap();
            let pk = v["hub_signing_pubkey_b64"].as_str().unwrap();
            check_copy(&local, &team, v["snapshot"].as_i64().unwrap(), b.manifest.issued_at_ms, Some((&b, pk, cert.as_ref().filter(|_| with_cert))), root)
        };
        pull(&a, &tok, true, None).await.unwrap();

        assert!(restore_plan(&local, &team, &RecoveryRootKeys::generate().unwrap()).is_err(), "恢复文件不对应时拒绝");
        let plan = restore_plan(&local, &team, &root).unwrap();
        let hub_b = Hub::open(&hb.join("hub.db")).unwrap();
        // 登录限流需要来源地址，所以按正式方式启动
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let b = format!("http://{}", listener.local_addr().unwrap());
        let service = crate::app(hub_b.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
        assert_eq!(call_json(&a, "POST", "/api/recovery/init", None, Some(plan.init.clone())).await.0, StatusCode::FORBIDDEN, "已有团队的中心不可覆盖");
        for _ in 0..2 {
            // 第二轮模拟中途断开后重来
            post(&b, "/api/recovery/init", None, plan.init.clone()).await;
            for batch in &plan.blobs {
                post(&b, "/api/recovery/import-blobs", None, batch.clone()).await;
            }
            post(&b, "/api/recovery/import-events", None, plan.events.clone()).await;
        }
        let wrong = json!({"authority_sk_b64": RecoveryRootKeys::generate().unwrap().authority_signing_key().seed_b64()});
        assert_eq!(call_json(&b, "POST", "/api/recovery/finalize", None, Some(wrong)).await.0, StatusCode::FORBIDDEN);
        let fin = json!({"issue_passwords":true,"auto_connect_feishu":false,"authority_sk_b64":plan.authority_sk_b64.as_str()});
        let done = post(&b, "/api/recovery/finalize", None, fin.clone()).await;
        assert_eq!(call_json(&b, "POST", "/api/recovery/finalize", None, Some(fin)).await.0, StatusCode::FORBIDDEN);
        assert_eq!(done["accounts"].as_array().unwrap().len(), 2);

        assert_ne!(call_json(&b, "POST", "/api/login", None, Some(json!({"username":"boss","password":"changeme-01"}))).await.0, StatusCode::OK);
        let mut toks = std::collections::HashMap::new();
        for acc in done["accounts"].as_array().unwrap() {
            let v = post(&b, "/api/login", None, json!({"username":acc["username"],"password":acc["password"]})).await;
            assert_eq!(v["team_id"], json!(team));
            toks.insert(acc["username"].as_str().unwrap().to_string(), v["token"].as_str().unwrap().to_string());
        }
        let count = |sql: &str| hub_b.db().query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(count("SELECT COUNT(*) FROM hub_projects WHERE slug='priv' AND visibility='private'"), 1);
        assert_eq!(count("SELECT COUNT(*) FROM capsules WHERE title='交接'"), 1);
        assert_eq!(count("SELECT COUNT(*) FROM hub_kb_blobs WHERE content='PRIVATE_DOC'"), 1);

        // 备份无需重新初始化；成员凭纪元证书接受新中心的签名
        let st = call_json(&b, "GET", "/api/replica/status", Some(&toks["boss"]), None).await.1;
        assert_eq!((&st["current"], &st["managed"]), (&json!(true), &json!(true)), "{st}");
        assert!(pull(&b, &toks["dev"], false, None).await.is_err());
        pull(&b, &toks["dev"], true, Some(&root)).await.unwrap();
        assert!(pull(&a, &tok, true, None).await.is_err(), "旧中心复活后不能覆盖新副本");
        for d in [ha, hb, local] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[tokio::test]
    async fn hub_r0_three_tier_snapshot_build_distribute_and_verify() {
        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let (app, _srv) = spawn_test_hub(hub.clone()).await;

        // 1. Setup Admin, invite Dev2 and PM1
        let (st, admin_res) = call_json(
            &app,
            "POST",
            "/api/setup",
            None,
            Some(json!({
                "username": "admin_r0",
                "display_name": "Admin",
                "password": "fake_password_admin_01",
                "team_name": "R0 Team"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{admin_res}");
        let admin_tok = admin_res["token"].as_str().unwrap().to_string();
        let admin_id = admin_res["user"]["id"].as_str().unwrap().to_string();
        let team_id = admin_res["team_id"].as_str().unwrap().to_string();

        let (st, inv) = call_json(
            &app,
            "POST",
            "/api/invites",
            Some(&admin_tok),
            Some(json!({"role": "member", "max_uses": 5, "ttl_hours": 24})),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{inv}");
        let code = inv["invite"]["code"].as_str().unwrap().to_string();

        let (st, dev2_res) = call_json(
            &app,
            "POST",
            "/api/register",
            None,
            Some(json!({"invite_code": code, "username": "dev2_r0", "display_name": "Dev2", "password": "fake_password_dev2_01"})),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{dev2_res}");
        let dev2_tok = dev2_res["token"].as_str().unwrap().to_string();
        let dev2_id = dev2_res["user"]["id"].as_str().unwrap().to_string();

        let (st, pm1_res) = call_json(
            &app,
            "POST",
            "/api/register",
            None,
            Some(json!({"invite_code": code, "username": "pm1_r0", "display_name": "PM1", "password": "fake_password_pm1_01"})),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{pm1_res}");
        let pm1_tok = pm1_res["token"].as_str().unwrap().to_string();

        // 2. Register device keys
        let admin_kp = DeviceKeyPair::generate().unwrap();
        let dev2_kp = DeviceKeyPair::generate().unwrap();
        let pm1_kp = DeviceKeyPair::generate().unwrap();
        let recovery_kp = DeviceKeyPair::generate().unwrap();

        let (st, reg_a) = call_json(
            &app,
            "POST",
            "/api/replica/devices/register",
            Some(&admin_tok),
            Some(json!({
                "device_id": "dev_admin_r0",
                "signing_pubkey_b64": admin_kp.signing_pubkey_b64(),
                "kex_pubkey_b64": admin_kp.kex_pubkey_b64(),
                "team_genesis_pubkey_b64": admin_kp.signing_pubkey_b64(),
                "recovery_wrap_pubkey_b64": recovery_kp.kex_pubkey_b64()
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{reg_a}");
        let hub_inst_id = reg_a["hub_instance_id"].as_str().unwrap().to_string();
        let hub_sign_pk = reg_a["hub_signing_pubkey_b64"].as_str().unwrap().to_string();

        for (tok, did, kp) in [
            (&dev2_tok, "dev_dev2_r0", &dev2_kp),
            (&pm1_tok, "dev_pm1_r0", &pm1_kp),
        ] {
            let (st, _) = call_json(
                &app,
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

        // 3. Create open project + private project (Dev2 only!) + fake Feishu config
        let (st, open_p) = call_json(
            &app,
            "POST",
            "/api/projects",
            Some(&admin_tok),
            Some(json!({"name": "proj-open", "visibility": "team"})),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{open_p}");
        let open_pid = open_p["project"]["id"].as_str().unwrap().to_string();

        let (st, priv_p) = call_json(
            &app,
            "POST",
            "/api/projects",
            Some(&admin_tok),
            Some(json!({"name": "proj-priv-secret", "visibility": "private"})),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{priv_p}");
        let priv_pid = priv_p["project"]["id"].as_str().unwrap().to_string();

        // Add Dev2 to priv_p and remove Admin so ONLY Dev2 is member of priv_p
        let (st, _) = call_json(
            &app,
            "POST",
            &format!("/api/projects/{priv_pid}/members"),
            Some(&admin_tok),
            Some(json!({"user_id": dev2_id, "project_role": "maintainer"})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let (st, _) = call_json(
            &app,
            "DELETE",
            &format!("/api/projects/{priv_pid}/members/{admin_id}"),
            Some(&admin_tok),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // Write KB entry to open project & private project
        let (st, _) = call_json(
            &app,
            "POST",
            "/api/kb/entries",
            Some(&admin_tok),
            Some(json!({
                "scope": "project",
                "project_id": open_pid,
                "path": "guide.md",
                "title": "Open Guide",
                "content": "OPEN_GUIDE_CONTENT_R0"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let (st, _) = call_json(
            &app,
            "POST",
            "/api/kb/entries",
            Some(&dev2_tok),
            Some(json!({
                "scope": "project",
                "project_id": priv_pid,
                "path": "secret.md",
                "title": "Secret Doc",
                "content": "DEV2_PRIVATE_SECRET_CONTENT_R0"
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // Seal L3 vault with fake Feishu credentials
        let vault_payload = HubVaultInnerPayload {
            v: 1,
            team_id: team_id.clone(),
            team_epoch: 1,
            recovery_gen: 1,
            vault_seq: 1,
            feishu: HubFeishuVaultSecrets {
                app_id: "cli_fake_r0_app".into(),
                app_secret: Some("fake_feishu_secret_r0_only".into()),
                verification_token: Some("fake_verify_r0".into()),
                encrypt_key: Some("fake_enc_r0".into()),
                ws_enabled: true,
                brand: "feishu".into(),
            },
            hub_secret_key_b64: b64_encode(&hub.cipher.export_master_key()),
            team_authority_recovery_sk_b64: b64_encode(&[0x55u8; 32]),
            prev_hub_signing_pubkey_b64: hub_sign_pk.clone(),
            updated_by_user_id: admin_id.clone(),
            updated_by_device_id: "dev_admin_r0".into(),
            updated_at_ms: now_ms(),
        };
        let sealed_vault = SealedHubVault::seal(
            &vault_payload,
            &admin_kp.signing_pubkey_b64(),
            &admin_kp,
            Some(&recovery_kp.kex_pubkey_b64()),
            None,
        )
        .unwrap();

        let (st, build_res) = call_json(
            &app,
            "POST",
            "/api/replica/snapshot/build",
            Some(&admin_tok),
            Some(json!({
                "sealed_vault": sealed_vault,
                "recovery_wrap_pubkey_b64": recovery_kp.kex_pubkey_b64()
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{build_res}");
        assert_eq!(build_res["stream_count"], 2);

        // 4. PM1 downloads full snapshot and ingests into LocalReplicaStore
        let (st, snap_res) = call_json(&app, "GET", "/api/replica/snapshot", Some(&pm1_tok), None).await;
        assert_eq!(st, StatusCode::OK, "{snap_res}");
        let bundle: FullSnapshotBundle = serde_json::from_value(snap_res["bundle"].clone()).unwrap();

        let tmp = std::env::temp_dir().join(format!("dp_hub_r0_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&tmp).unwrap();
        let mut pm1_store = LocalReplicaStore::open(&tmp, &team_id).unwrap();

        let mut manifest_signers = HashMap::new();
        manifest_signers.insert(hub_inst_id, hub_sign_pk);
        let mut admin_pks = HashMap::new();
        admin_pks.insert("dev_admin_r0".to_string(), admin_kp.signing_pubkey_b64());

        let rep = pm1_store
            .ingest_snapshot_bundle(&bundle, &manifest_signers, &admin_pks)
            .unwrap();
        assert!(rep.layer1_manifest_ok && rep.layer2_vault_outer_ok && rep.layer3_cas_merkle_ok);

        // Forensic check on PM1's disk: 0 plaintext, 0 password_hash, 0 private project name, 0 Feishu secret!
        for (p, bytes) in pm1_store.collect_all_disk_files().unwrap() {
            let txt = String::from_utf8_lossy(&bytes);
            assert!(!txt.contains("DEV2_PRIVATE_SECRET_CONTENT_R0"), "leak in {}", p.display());
            assert!(!txt.contains("proj-priv-secret"), "leak in {}", p.display());
            assert!(!txt.contains("fake_feishu_secret_r0_only"), "leak in {}", p.display());
            assert!(!txt.contains("password_hash"), "leak in {}", p.display());
            assert!(!txt.contains("$argon2"), "leak in {}", p.display());
        }

        // PM1 decrypts L1 stream in memory (contains Open Guide, NO password_hash), CANNOT decrypt L2 stream!
        let mut decrypted_l1 = 0;
        let mut denied_l2 = 0;
        for s in &bundle.streams {
            match pm1_store.decrypt_stream_in_memory(&s.blind_stream_id, "dev_pm1_r0", &pm1_kp) {
                Ok(pts) => {
                    decrypted_l1 += 1;
                    let text = String::from_utf8(pts[0].clone()).unwrap();
                    assert!(text.contains("OPEN_GUIDE_CONTENT_R0"));
                    assert!(!text.contains("password_hash"));
                    assert!(!text.contains("DEV2_PRIVATE_SECRET_CONTENT_R0"));
                }
                Err(_) => denied_l2 += 1,
            }
        }
        assert_eq!(decrypted_l1, 1);
        assert_eq!(denied_l2, 1);

        // Dev2 CAN decrypt the L2 private stream from PM1's exported snapshot!
        let mut dev2_priv_ok = 0;
        for s in &bundle.streams {
            if let Ok(pts) = pm1_store.decrypt_stream_in_memory(&s.blind_stream_id, "dev_dev2_r0", &dev2_kp) {
                let text = String::from_utf8(pts[0].clone()).unwrap();
                if text.contains("DEV2_PRIVATE_SECRET_CONTENT_R0") {
                    dev2_priv_ok += 1;
                }
            }
        }
        assert_eq!(dev2_priv_ok, 1);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn hub_r2_incremental_signed_event_chain_offline_push_quarantine_and_blob_fetch() {
        let hub = Hub::open(std::path::Path::new(":memory:")).unwrap();
        let (app, _srv) = spawn_test_hub(hub.clone()).await;

        // Setup Admin, Dev1, PM1
        let (st, a_res) = call_json(
            &app,
            "POST",
            "/api/setup",
            None,
            Some(json!({"username": "admin_r2", "display_name": "Admin", "password": "fake_password_r2_a", "team_name": "R2 Team"})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let admin_tok = a_res["token"].as_str().unwrap().to_string();
        let team_id = a_res["team_id"].as_str().unwrap().to_string();

        let (st, inv) = call_json(
            &app,
            "POST",
            "/api/invites",
            Some(&admin_tok),
            Some(json!({"role": "member", "max_uses": 5, "ttl_hours": 24})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let code = inv["invite"]["code"].as_str().unwrap().to_string();

        let (st, dev1_res) = call_json(
            &app,
            "POST",
            "/api/register",
            None,
            Some(json!({"invite_code": code, "username": "dev1_r2", "display_name": "Dev1", "password": "fake_password_r2_d1"})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let dev1_tok = dev1_res["token"].as_str().unwrap().to_string();
        let dev1_id = dev1_res["user"]["id"].as_str().unwrap().to_string();

        let (st, pm1_res) = call_json(
            &app,
            "POST",
            "/api/register",
            None,
            Some(json!({"invite_code": code, "username": "pm1_r2", "display_name": "PM1", "password": "fake_password_r2_pm"})),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let pm1_tok = pm1_res["token"].as_str().unwrap().to_string();
        let pm1_id = pm1_res["user"]["id"].as_str().unwrap().to_string();

        let admin_kp = DeviceKeyPair::generate().unwrap();
        let dev1_kp = DeviceKeyPair::generate().unwrap();
        let pm1_kp = DeviceKeyPair::generate().unwrap();

        let (st, reg_a) = call_json(
            &app,
            "POST",
            "/api/replica/devices/register",
            Some(&admin_tok),
            Some(json!({
                "device_id": "dev_admin_r2",
                "signing_pubkey_b64": admin_kp.signing_pubkey_b64(),
                "kex_pubkey_b64": admin_kp.kex_pubkey_b64(),
                "team_genesis_pubkey_b64": admin_kp.signing_pubkey_b64()
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let hub_pk = reg_a["hub_signing_pubkey_b64"].as_str().unwrap().to_string();

        for (tok, did, kp) in [
            (&dev1_tok, "dev_dev1_r2", &dev1_kp),
            (&pm1_tok, "dev_pm1_r2", &pm1_kp),
        ] {
            let (st, _) = call_json(
                &app,
                "POST",
                "/api/replica/devices/register",
                Some(tok),
                Some(json!({"device_id": did, "signing_pubkey_b64": kp.signing_pubkey_b64(), "kex_pubkey_b64": kp.kex_pubkey_b64()})),
            )
            .await;
            assert_eq!(st, StatusCode::OK);
        }

        // Upload an encrypted CAS blob & sign an offline 2-event chain E1 -> E2 from PM1
        let sk = random_key_32().unwrap();
        let stream_id = "hmac_stream_r2_001".to_string();
        let blob = EncryptedCasBlob::seal(&sk, stream_id.as_bytes(), EncTier::Tek, b"offline kb revision body").unwrap();
        let (st, up) = call_json(
            &app,
            "POST",
            "/api/replica/blobs/upload",
            Some(&pm1_tok),
            Some(json!({ "blobs": [blob] })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{up}");

        let e1 = SignedReplicaEvent::create_signed_member(
            team_id.clone(),
            stream_id.clone(),
            1,
            1,
            "ev_r2_1".into(),
            pm1_id.clone(),
            "dev_pm1_r2".into(),
            1,
            now_ms(),
            vec![],
            "capsule".into(),
            "cap_r2_1".into(),
            "upsert".into(),
            0,
            1,
            vec![],
            &sk,
            br#"{"title":"offline cap"}"#,
            &pm1_kp,
        )
        .unwrap();
        let e2 = SignedReplicaEvent::create_signed_member(
            team_id.clone(),
            stream_id.clone(),
            1,
            1,
            "ev_r2_2".into(),
            pm1_id.clone(),
            "dev_pm1_r2".into(),
            2,
            now_ms() + 10,
            vec![e1.event_hash.clone()],
            "capsule_event".into(),
            "cap_r2_1".into(),
            "comment".into(),
            1,
            2,
            vec![],
            &sk,
            br#"{"body":"offline reply"}"#,
            &pm1_kp,
        )
        .unwrap();

        let (st, push_res) = call_json(
            &app,
            "POST",
            "/api/replica/events/push",
            Some(&pm1_tok),
            Some(json!({ "events": [e1, e2] })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{push_res}");
        let acc: Vec<SignedReplicaEvent> =
            serde_json::from_value(push_res["accepted"].clone()).unwrap();
        assert_eq!(acc.len(), 2);
        assert_eq!(acc[0].event_hash, e1.event_hash);
        assert_eq!(acc[1].prev_hashes, vec![e1.event_hash.clone()]);
        acc[0].verify_hub_receipt(&hub_pk).unwrap();
        assert!(acc[0].hub_receipt.as_ref().unwrap().assigned_capsule_no.is_some());

        // Handshake & incremental pull by Dev1
        let (st, hs) = call_json(
            &app,
            "POST",
            "/api/replica/handshake",
            Some(&dev1_tok),
            Some(json!({ "min_accepted_epoch": 1, "client_after_seq": 0 })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{hs}");
        assert_eq!(hs["catch_up_mode"], "incremental");
        assert_eq!(hs["latest_hub_seq"], 2);

        // Anti-rollback check in handshake: client at min_accepted_epoch=5 rejects epoch=1 Hub!
        let (st, hs_rb) = call_json(
            &app,
            "POST",
            "/api/replica/handshake",
            Some(&dev1_tok),
            Some(json!({ "min_accepted_epoch": 5 })),
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT);
        assert!(hs_rb["error"].as_str().unwrap().contains("ERR_EPOCH_ROLLBACK"));

        let (st, ev_page) = call_json(
            &app,
            "GET",
            "/api/replica/events?after_seq=0&limit=50",
            Some(&dev1_tok),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(ev_page["events"].as_array().unwrap().len(), 2);

        // Batch fetch blob & verify >50 hashes rejected
        let (st, bf) = call_json(
            &app,
            "POST",
            "/api/replica/blobs/fetch",
            Some(&dev1_tok),
            Some(json!({ "hashes": [blob.cipher_sha256] })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(bf["blobs"].as_array().unwrap().len(), 1);

        let too_many: Vec<String> = (0..51).map(|i| format!("{i:064x}")).collect();
        let (st, _) = call_json(
            &app,
            "POST",
            "/api/replica/blobs/fetch",
            Some(&dev1_tok),
            Some(json!({ "hashes": too_many })),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // Offboard Dev1 -> Dev1's un-receipted offline event pushed later MUST be quarantined!
        let (st, _) = call_json(
            &app,
            "POST",
            "/api/replica/offboard/rotate",
            Some(&admin_tok),
            Some(json!({ "target_user_id": dev1_id, "was_admin_or_custodian": false })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        let dev1_offline = SignedReplicaEvent::create_signed_member(
            team_id.clone(),
            stream_id.clone(),
            1,
            1,
            "ev_dev1_late".into(),
            dev1_id,
            "dev_dev1_r2".into(),
            3,
            now_ms() + 20,
            vec![e2.event_hash.clone()],
            "capsule".into(),
            "cap_r2_1".into(),
            "upsert".into(),
            1,
            2,
            vec![],
            &sk,
            b"{}",
            &dev1_kp,
        )
        .unwrap();
        let (st, q_res) = call_json(
            &app,
            "POST",
            "/api/replica/events/push",
            Some(&pm1_tok),
            Some(json!({ "events": [dev1_offline] })),
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{q_res}");
        assert_eq!(q_res["accepted"].as_array().unwrap().len(), 0);
        assert_eq!(q_res["quarantined"].as_array().unwrap().len(), 1);

        // State manifest returns lightweight header chain (2 admitted events, NOT quarantined one!)
        let (st, sm) = call_json(&app, "GET", "/api/replica/state-manifest", Some(&pm1_tok), None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(sm["event_headers"].as_array().unwrap().len(), 2);
    }
}
