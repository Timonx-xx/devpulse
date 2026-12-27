//! 成员本机完整加密副本存储（`team-replicas/<team_id>/`）。
//!
//! 磁盘目录布局严格对齐方案 §5.1，且**零业务明文落盘**：
//! ```text
//! <data_dir>/team-replicas/<team_id>/
//! ├── replica.db                              # SQLite WAL：盲化流游标、公钥名册、信封、事件链与快照索引
//! ├── vault/sealed-hub-vault-v<seq>.enc       # L3 中心机密保险箱密文（普通成员不可解，Unix 0600）
//! ├── blobs/<cipher_sha256前2位>/<hash>.enc   # L1/L2 按幂次桶填充密文块（Unix 0600）
//! └── manifests/epoch-<e>-seq-<n>.manifest.json
//! ```

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, params};

use crate::crypto::{
    CryptoError, DeviceKeyPair, EncTier, EncryptedCasBlob, b64_encode,
};
use crate::ids::now_ms;
use crate::replica::envelope::{
    EncryptedStreamSnapshot, FullSnapshotBundle, KeyDirectoryEntry, SealedHubVault,
    SnapshotBundleManifest, VerificationReport, WrappedStreamKey, verify_snapshot_bundle,
};

const LOCAL_REPLICA_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS replica_meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS replica_key_directory (
  device_id TEXT PRIMARY KEY,
  user_id TEXT NOT NULL,
  role TEXT NOT NULL,
  signing_pubkey_b64 TEXT NOT NULL,
  kex_pubkey_b64 TEXT NOT NULL,
  added_epoch INTEGER NOT NULL,
  revoked_epoch INTEGER
);
CREATE TABLE IF NOT EXISTS replica_key_envelopes (
  stream_id TEXT NOT NULL,
  epoch INTEGER NOT NULL,
  recipient_kind TEXT NOT NULL,
  recipient_id TEXT NOT NULL,
  enc_tier TEXT NOT NULL,
  envelope_json TEXT NOT NULL,
  PRIMARY KEY (stream_id, epoch, recipient_kind, recipient_id)
);
CREATE TABLE IF NOT EXISTS replica_streams (
  blind_stream_id TEXT PRIMARY KEY,
  enc_tier TEXT NOT NULL,
  stream_epoch INTEGER NOT NULL,
  hub_seq INTEGER NOT NULL,
  tip_event_hash TEXT NOT NULL,
  blob_hashes_json TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS replica_blobs_index (
  cipher_sha256 TEXT PRIMARY KEY,
  plain_sha256 TEXT NOT NULL,
  padded_cipher_len INTEGER NOT NULL,
  enc_tier TEXT NOT NULL,
  stored_at INTEGER NOT NULL,
  is_active INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE IF NOT EXISTS replica_manifests (
  epoch INTEGER NOT NULL,
  vault_seq INTEGER NOT NULL,
  issued_at_ms INTEGER NOT NULL,
  manifest_path TEXT NOT NULL,
  manifest_json TEXT NOT NULL,
  PRIMARY KEY (epoch, vault_seq, issued_at_ms)
);
CREATE TABLE IF NOT EXISTS replica_events (
  event_hash TEXT PRIMARY KEY,
  stream_id TEXT NOT NULL,
  hub_seq INTEGER,
  lamport_ts INTEGER NOT NULL,
  wall_time_ms INTEGER NOT NULL,
  event_json TEXT NOT NULL,
  quarantined INTEGER NOT NULL DEFAULT 0,
  quarantine_reason TEXT
);
CREATE INDEX IF NOT EXISTS idx_local_replica_events_stream ON replica_events(stream_id, hub_seq);
CREATE TABLE IF NOT EXISTS pending_signed_outbox (
  event_hash TEXT PRIMARY KEY,
  stream_id TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  event_json TEXT NOT NULL
);
"#;

#[derive(Debug, thiserror::Error)]
pub enum ReplicaStoreError {
    #[error("密码学/完整性错误：{0}")]
    Crypto(#[from] CryptoError),
    #[error("SQLite 错误：{0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("IO 错误：{0}")]
    Io(#[from] std::io::Error),
    #[error("序列化错误：{0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Invalid(String),
}

pub struct LocalReplicaStore {
    team_id: String,
    root_dir: PathBuf,
    conn: Connection,
}

fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let target = crate::store::prepare_long_fs_path(path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = crate::store::prepare_long_fs_path(&path.with_extension("tmp"));
    fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(&tmp, &target)?;
    Ok(())
}

impl LocalReplicaStore {
    /// 打开或创建 `<data_dir>/team-replicas/<team_id>/` 本地加密副本库。
    pub fn open(data_dir: &Path, team_id: &str) -> Result<Self, ReplicaStoreError> {
        if team_id.trim().is_empty()
            || team_id.contains('/')
            || team_id.contains('\\')
            || team_id.contains("..")
        {
            return Err(ReplicaStoreError::Invalid("无效的 team_id".into()));
        }
        let root_dir = data_dir.join("team-replicas").join(team_id);
        fs::create_dir_all(crate::store::prepare_long_fs_path(&root_dir.join("vault")))?;
        fs::create_dir_all(crate::store::prepare_long_fs_path(&root_dir.join("blobs")))?;
        fs::create_dir_all(crate::store::prepare_long_fs_path(&root_dir.join("manifests")))?;
        let db_path = root_dir.join("replica.db");
        let conn = crate::store::open_sqlite_connection(&db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.execute_batch(LOCAL_REPLICA_SCHEMA)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&db_path, fs::Permissions::from_mode(0o600));
        }
        Ok(Self {
            team_id: team_id.to_string(),
            root_dir,
            conn,
        })
    }

    pub fn team_id(&self) -> &str {
        &self.team_id
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn conn_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    pub fn meta_get(&self, key: &str) -> Result<Option<String>, ReplicaStoreError> {
        Ok(self
            .conn
            .query_row("SELECT value FROM replica_meta WHERE key=?1", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn meta_set(&self, key: &str, value: &str) -> Result<(), ReplicaStoreError> {
        self.conn.execute(
            "INSERT INTO replica_meta(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// 读取不可逆的 `min_accepted_epoch` 棘轮（防旧快照回滚与旧 Hub 复活）。
    pub fn min_accepted_epoch(&self) -> Result<u64, ReplicaStoreError> {
        Ok(self
            .meta_get("min_accepted_epoch")?
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0))
    }

    /// 单调推进 `min_accepted_epoch`（永不倒退）。
    pub fn advance_min_accepted_epoch(&self, epoch: u64) -> Result<u64, ReplicaStoreError> {
        let cur = self.min_accepted_epoch()?;
        if epoch < cur {
            return Err(ReplicaStoreError::Crypto(CryptoError::EpochRollback {
                got: epoch,
                min_accepted: cur,
            }));
        }
        if epoch > cur {
            self.meta_set("min_accepted_epoch", &epoch.to_string())?;
        }
        Ok(epoch)
    }

    pub fn blob_path(&self, cipher_sha256: &str) -> Result<PathBuf, ReplicaStoreError> {
        if cipher_sha256.len() < 4 || !cipher_sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ReplicaStoreError::Invalid("非法 cipher_sha256".into()));
        }
        Ok(self
            .root_dir
            .join("blobs")
            .join(&cipher_sha256[..2])
            .join(format!("{cipher_sha256}.enc")))
    }

    pub fn vault_path(&self, vault_seq: u64) -> PathBuf {
        self.root_dir
            .join("vault")
            .join(format!("sealed-hub-vault-v{vault_seq}.enc"))
    }

    /// 写入单个已验密文哈希的加密 CAS Blob（按 `<cipher_sha256前2位>/<hash>.enc` 落盘，Unix 0600）。
    pub fn put_encrypted_blob(&self, blob: &EncryptedCasBlob) -> Result<(), ReplicaStoreError> {
        let ct = blob.verify_ciphertext_hash()?;
        let path = self.blob_path(&blob.cipher_sha256)?;
        if !path.exists() {
            write_private_file(&path, &ct)?;
        }
        let tier = serde_json::to_string(&blob.enc_tier)?;
        self.conn.execute(
            "INSERT INTO replica_blobs_index(cipher_sha256, plain_sha256, padded_cipher_len, enc_tier, stored_at, is_active)
             VALUES (?1, ?2, ?3, ?4, ?5, 1)
             ON CONFLICT(cipher_sha256) DO UPDATE SET is_active=1",
            params![
                blob.cipher_sha256,
                blob.plain_sha256,
                blob.padded_cipher_len as i64,
                tier,
                now_ms()
            ],
        )?;
        Ok(())
    }

    /// 从本地密文池加载指定 `cipher_sha256` 的加密 CAS Blob。
    pub fn get_encrypted_blob(
        &self,
        cipher_sha256: &str,
    ) -> Result<Option<EncryptedCasBlob>, ReplicaStoreError> {
        let row: Option<(String, i64, String)> = self
            .conn
            .query_row(
                "SELECT plain_sha256, padded_cipher_len, enc_tier
                 FROM replica_blobs_index WHERE cipher_sha256=?1",
                [cipher_sha256],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((plain_sha256, padded_cipher_len, tier_json)) = row else {
            return Ok(None);
        };
        let path = self.blob_path(cipher_sha256)?;
        if !path.exists() {
            return Ok(None);
        }
        let ct = fs::read(&path)?;
        let enc_tier: EncTier = serde_json::from_str(&tier_json)?;
        let blob = EncryptedCasBlob {
            plain_sha256,
            cipher_sha256: cipher_sha256.to_string(),
            padded_cipher_len: padded_cipher_len as usize,
            enc_tier,
            ciphertext_b64: b64_encode(&ct),
        };
        blob.verify_ciphertext_hash()?;
        Ok(Some(blob))
    }

    /// 验证并落盘完整加密快照包（L1 + L2 盲密文 + L3 `SealedHubVault` + 签名清单），全程零明文写盘。
    pub fn ingest_snapshot_bundle(
        &mut self,
        bundle: &FullSnapshotBundle,
        trusted_manifest_signers: &HashMap<String, String>,
        authorized_admin_pubkeys: &HashMap<String, String>,
    ) -> Result<VerificationReport, ReplicaStoreError> {
        if bundle.manifest.team_id != self.team_id {
            return Err(ReplicaStoreError::Invalid(format!(
                "快照 team_id ({}) 与当前副本库 ({}) 不匹配",
                bundle.manifest.team_id, self.team_id
            )));
        }
        let min_epoch = self.min_accepted_epoch()?;
        let (report, _) = verify_snapshot_bundle(
            bundle,
            trusted_manifest_signers,
            authorized_admin_pubkeys,
            min_epoch,
            None,
            None,
        )?;

        // Write vault ciphertext atomically
        let vault_bytes = serde_json::to_vec_pretty(&bundle.sealed_vault)?;
        let vault_path = self.vault_path(bundle.sealed_vault.vault_seq);
        write_private_file(&vault_path, &vault_bytes)?;

        // Write blobs
        for blob in &bundle.blobs {
            self.put_encrypted_blob(blob)?;
        }

        // Write manifest file
        let max_seq: i64 = bundle
            .manifest
            .stream_tips
            .values()
            .map(|t| t.hub_seq)
            .max()
            .unwrap_or(0);
        let manifest_path = self.root_dir.join("manifests").join(format!(
            "epoch-{}-seq-{}.manifest.json",
            bundle.manifest.team_epoch, max_seq
        ));
        let manifest_json = serde_json::to_string_pretty(&bundle.manifest)?;
        write_private_file(&manifest_path, manifest_json.as_bytes())?;

        // Update SQLite metadata atomically
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO replica_meta(key, value) VALUES ('team_genesis_pubkey_b64', ?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [&bundle.manifest.team_genesis_pubkey_b64],
        )?;
        tx.execute(
            "INSERT INTO replica_meta(key, value) VALUES ('min_accepted_epoch', ?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [bundle.manifest.team_epoch.to_string()],
        )?;
        tx.execute(
            "INSERT INTO replica_meta(key, value) VALUES ('latest_vault_seq', ?1)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [bundle.sealed_vault.vault_seq.to_string()],
        )?;

        for entry in &bundle.key_directory {
            tx.execute(
                "INSERT INTO replica_key_directory(device_id, user_id, role, signing_pubkey_b64, kex_pubkey_b64, added_epoch, revoked_epoch)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(device_id) DO UPDATE SET
                   user_id=excluded.user_id, role=excluded.role,
                   signing_pubkey_b64=excluded.signing_pubkey_b64,
                   kex_pubkey_b64=excluded.kex_pubkey_b64,
                   added_epoch=excluded.added_epoch,
                   revoked_epoch=excluded.revoked_epoch",
                params![
                    entry.device_id,
                    entry.user_id,
                    entry.role,
                    entry.signing_pubkey_b64,
                    entry.kex_pubkey_b64,
                    entry.added_epoch as i64,
                    entry.revoked_epoch.map(|v| v as i64)
                ],
            )?;
        }

        for env in &bundle.key_envelopes {
            let tier = serde_json::to_string(&env.enc_tier)?;
            let env_json = serde_json::to_string(&env.envelope)?;
            tx.execute(
                "INSERT INTO replica_key_envelopes(stream_id, epoch, recipient_kind, recipient_id, enc_tier, envelope_json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(stream_id, epoch, recipient_kind, recipient_id) DO UPDATE SET
                   enc_tier=excluded.enc_tier, envelope_json=excluded.envelope_json",
                params![
                    env.stream_id,
                    env.epoch as i64,
                    env.recipient_kind,
                    env.recipient_id,
                    tier,
                    env_json
                ],
            )?;
        }

        let now = now_ms();
        for stream in &bundle.streams {
            let tier = serde_json::to_string(&stream.enc_tier)?;
            let hashes_json = serde_json::to_string(&stream.blob_hashes)?;
            tx.execute(
                "INSERT INTO replica_streams(blind_stream_id, enc_tier, stream_epoch, hub_seq, tip_event_hash, blob_hashes_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(blind_stream_id) DO UPDATE SET
                   enc_tier=excluded.enc_tier, stream_epoch=excluded.stream_epoch,
                   hub_seq=excluded.hub_seq, tip_event_hash=excluded.tip_event_hash,
                   blob_hashes_json=excluded.blob_hashes_json, updated_at=excluded.updated_at",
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

        tx.execute(
            "INSERT OR REPLACE INTO replica_manifests(epoch, vault_seq, issued_at_ms, manifest_path, manifest_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                bundle.manifest.team_epoch as i64,
                bundle.manifest.vault_seq as i64,
                bundle.manifest.issued_at_ms,
                manifest_path.to_string_lossy().to_string(),
                manifest_json
            ],
        )?;
        tx.commit()?;

        Ok(report)
    }

    /// 从本地磁盘重新组装完整加密快照包（供任意幸存成员一键重建 Hub 时导出上传）。
    pub fn export_latest_snapshot_bundle(&self) -> Result<FullSnapshotBundle, ReplicaStoreError> {
        let manifest_json: String = self
            .conn
            .query_row(
                "SELECT manifest_json FROM replica_manifests
                 ORDER BY epoch DESC, vault_seq DESC, issued_at_ms DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .map_err(|_| ReplicaStoreError::Invalid("本地副本尚未同步任何快照清单".into()))?;
        let manifest: SnapshotBundleManifest = serde_json::from_str(&manifest_json)?;

        let vault_path = self.vault_path(manifest.vault_seq);
        let vault_raw = fs::read(&vault_path)?;
        let sealed_vault: SealedHubVault = serde_json::from_slice(&vault_raw)?;

        let mut dir_stmt = self.conn.prepare(
            "SELECT user_id, device_id, role, signing_pubkey_b64, kex_pubkey_b64, added_epoch, revoked_epoch
             FROM replica_key_directory ORDER BY device_id ASC",
        )?;
        let key_directory = dir_stmt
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

        let mut env_stmt = self.conn.prepare(
            "SELECT stream_id, enc_tier, epoch, recipient_kind, recipient_id, envelope_json
             FROM replica_key_envelopes ORDER BY stream_id ASC, epoch ASC, recipient_id ASC",
        )?;
        let mut key_envelopes = Vec::new();
        for row in env_stmt.query_map([], |r| {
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
                enc_tier: serde_json::from_str(&tier_json)?,
                epoch,
                recipient_kind,
                recipient_id,
                envelope: serde_json::from_str(&env_json)?,
            });
        }

        let mut st_stmt = self.conn.prepare(
            "SELECT blind_stream_id, enc_tier, stream_epoch, hub_seq, tip_event_hash, blob_hashes_json
             FROM replica_streams ORDER BY blind_stream_id ASC",
        )?;
        let mut streams = Vec::new();
        let mut needed_hashes = std::collections::BTreeSet::new();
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
            let (blind_stream_id, tier_json, stream_epoch, hub_seq, tip_event_hash, hashes_json) =
                row?;
            let blob_hashes: Vec<String> = serde_json::from_str(&hashes_json)?;
            for h in &blob_hashes {
                needed_hashes.insert(h.clone());
            }
            streams.push(EncryptedStreamSnapshot {
                blind_stream_id,
                enc_tier: serde_json::from_str(&tier_json)?,
                stream_epoch,
                hub_seq,
                tip_event_hash,
                blob_hashes,
            });
        }

        let mut blobs = Vec::with_capacity(needed_hashes.len());
        for h in needed_hashes {
            let blob = self.get_encrypted_blob(&h)?.ok_or_else(|| {
                ReplicaStoreError::Crypto(CryptoError::CipherHashMismatch(format!(
                    "本地副本缺少加密块 {h}"
                )))
            })?;
            blobs.push(blob);
        }

        Ok(FullSnapshotBundle {
            manifest,
            sealed_vault,
            key_directory,
            key_envelopes,
            streams,
            blobs,
        })
    }

    /// 严格在内存中按需解密成员有权访问的 L1 流（严禁写盘；无权访问的 L2 流直接报 `ERR_UNAUTHORIZED_STREAM`）。
    pub fn decrypt_stream_in_memory(
        &self,
        blind_stream_id: &str,
        device_id: &str,
        device_kp: &DeviceKeyPair,
    ) -> Result<Vec<Vec<u8>>, ReplicaStoreError> {
        let stream_row: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT stream_epoch, blob_hashes_json FROM replica_streams WHERE blind_stream_id=?1",
                [blind_stream_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((stream_epoch, hashes_json)) = stream_row else {
            return Err(ReplicaStoreError::Invalid(format!(
                "未找到盲化流 {blind_stream_id}"
            )));
        };

        let env_row: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT enc_tier, envelope_json FROM replica_key_envelopes
                 WHERE stream_id=?1 AND epoch=?2 AND recipient_kind='device' AND recipient_id=?3",
                params![blind_stream_id, stream_epoch, device_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((tier_json, env_json)) = env_row else {
            return Err(ReplicaStoreError::Crypto(CryptoError::UnauthorizedStream(
                format!("设备 {device_id} 未持有流 {blind_stream_id} 的解封信封"),
            )));
        };

        let wrapped = WrappedStreamKey {
            stream_id: blind_stream_id.to_string(),
            enc_tier: serde_json::from_str(&tier_json)?,
            epoch: stream_epoch as u64,
            recipient_kind: "device".into(),
            recipient_id: device_id.to_string(),
            envelope: serde_json::from_str(&env_json)?,
        };
        let mut stream_key = wrapped.unwrap_with_device(&self.team_id, device_kp)?;
        let blob_hashes: Vec<String> = serde_json::from_str(&hashes_json)?;
        let mut out = Vec::with_capacity(blob_hashes.len());
        for h in blob_hashes {
            let blob = self.get_encrypted_blob(&h)?.ok_or_else(|| {
                ReplicaStoreError::Crypto(CryptoError::CipherHashMismatch(format!(
                    "本地缺失密文块 {h}"
                )))
            })?;
            let pt = blob.open(&stream_key, blind_stream_id.as_bytes())?;
            out.push(pt);
        }
        zeroize::Zeroize::zeroize(&mut stream_key);
        Ok(out)
    }

    /// 列出本地副本目录中所有密文文件的原始字节（供取证测试扫描确认 0 明文落盘）。
    pub fn collect_all_disk_files(&self) -> Result<Vec<(PathBuf, Vec<u8>)>, ReplicaStoreError> {
        let mut out = Vec::new();
        collect_files_rec(&self.root_dir, &mut out)?;
        Ok(out)
    }

    /// 离线降级期将本地签名的事件写入 `pending_signed_outbox` 等待重连补推。
    pub fn enqueue_offline_event(
        &self,
        event: &crate::replica::SignedReplicaEvent,
    ) -> Result<(), ReplicaStoreError> {
        let json = serde_json::to_string(event)?;
        self.conn.execute(
            "INSERT OR IGNORE INTO pending_signed_outbox(event_hash, stream_id, created_at, event_json)
             VALUES (?1, ?2, ?3, ?4)",
            params![event.event_hash, event.stream_id, now_ms(), json],
        )?;
        Ok(())
    }

    /// 读取所有待补推的离线签名事件（按创建时间升序保持因果链顺序）。
    pub fn list_offline_outbox(
        &self,
    ) -> Result<Vec<crate::replica::SignedReplicaEvent>, ReplicaStoreError> {
        let mut st = self.conn.prepare(
            "SELECT event_json FROM pending_signed_outbox ORDER BY created_at ASC, event_hash ASC",
        )?;
        let mut out = Vec::new();
        for row in st.query_map([], |r| r.get::<_, String>(0))? {
            let ev: crate::replica::SignedReplicaEvent = serde_json::from_str(&row?)?;
            out.push(ev);
        }
        Ok(out)
    }

    /// 重连补推获 Hub 签发回执后移除本地 outbox 条目并归档到主事件链。
    pub fn ack_offline_event(
        &self,
        acked_event: &crate::replica::SignedReplicaEvent,
    ) -> Result<(), ReplicaStoreError> {
        self.append_verified_event(acked_event)?;
        self.conn.execute(
            "DELETE FROM pending_signed_outbox WHERE event_hash=?1",
            [&acked_event.event_hash],
        )?;
        Ok(())
    }

    /// 将已验签的增量事件落盘至本地 `replica_events`（零明文，仅存密文信封）。
    pub fn append_verified_event(
        &self,
        event: &crate::replica::SignedReplicaEvent,
    ) -> Result<(), ReplicaStoreError> {
        let json = serde_json::to_string(event)?;
        let hub_seq = event.hub_receipt.as_ref().map(|r| r.hub_seq);
        self.conn.execute(
            "INSERT OR REPLACE INTO replica_events(
               event_hash, stream_id, hub_seq, lamport_ts, wall_time_ms, event_json, quarantined, quarantine_reason
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, NULL)",
            params![
                event.event_hash,
                event.stream_id,
                hub_seq,
                event.lamport_ts as i64,
                event.wall_time_ms,
                json
            ],
        )?;
        Ok(())
    }

    /// 列出本地已归档的全部非隔离签名事件（用于离线合并与重启后恢复）。
    pub fn list_verified_events(
        &self,
    ) -> Result<Vec<crate::replica::SignedReplicaEvent>, ReplicaStoreError> {
        let mut st = self.conn.prepare(
            "SELECT event_json FROM replica_events WHERE quarantined=0
             ORDER BY COALESCE(hub_seq, 9223372036854775807) ASC, lamport_ts ASC, event_hash ASC",
        )?;
        let mut out = Vec::new();
        for row in st.query_map([], |r| r.get::<_, String>(0))? {
            out.push(serde_json::from_str(&row?)?);
        }
        Ok(out)
    }

    /// 密码学粉碎：覆写 vault 与所有密文块并删除整个 `team-replicas/<team_id>/` 目录。
    pub fn crypto_shred(self) -> Result<(), ReplicaStoreError> {
        let root = self.root_dir.clone();
        drop(self.conn);
        if root.exists() {
            overwrite_and_remove_rec(&root)?;
        }
        Ok(())
    }
}

fn collect_files_rec(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) -> std::io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_files_rec(&path, out)?;
        } else if path.is_file() {
            let bytes = fs::read(&path)?;
            out.push((path, bytes));
        }
    }
    Ok(())
}

fn overwrite_and_remove_rec(dir: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            overwrite_and_remove_rec(&path)?;
        } else if path.is_file() {
            if let Ok(meta) = fs::metadata(&path) {
                let len = meta.len().min(4 * 1024 * 1024) as usize;
                let zeros = vec![0u8; len];
                let _ = fs::write(&path, &zeros);
            }
            let _ = fs::remove_file(&path);
        }
    }
    fs::remove_dir_all(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{blind_stream_id, compute_merkle_root, random_key_32, sha256_hex};
    use crate::replica::envelope::{HubFeishuVaultSecrets, HubVaultInnerPayload, StreamTip};
    use std::collections::BTreeMap;

    #[test]
    fn local_replica_store_persists_zero_plaintext_and_decrypts_l1_only_in_memory() {
        let tmp = std::env::temp_dir().join(format!("dp_replica_store_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();

        let team_id = "tm_r0_disk_test";
        let salt = random_key_32().unwrap();
        let admin = DeviceKeyPair::generate().unwrap();
        let dev2 = DeviceKeyPair::generate().unwrap();
        let pm1 = DeviceKeyPair::generate().unwrap();
        let root = DeviceKeyPair::generate().unwrap();

        let tek = random_key_32().unwrap();
        let pek_priv = random_key_32().unwrap();

        let s_pub = blind_stream_id(&salt, "team:public");
        let s_priv = blind_stream_id(&salt, "project:proj-priv");
        let pub_secret_text = "PUBLIC_DOC_VISIBLE_TO_PM1";
        let priv_secret_text = "TOP_SECRET_PROJ_PRIV_BODY_ONLY_DEV2";
        let feishu_secret_text = "FAKE_FEISHU_APP_SECRET_9999";

        let b_pub =
            EncryptedCasBlob::seal(&tek, s_pub.as_bytes(), EncTier::Tek, pub_secret_text.as_bytes())
                .unwrap();
        let b_priv = EncryptedCasBlob::seal(
            &pek_priv,
            s_priv.as_bytes(),
            EncTier::Pek,
            priv_secret_text.as_bytes(),
        )
        .unwrap();

        let vault_payload = HubVaultInnerPayload {
            v: 1,
            team_id: team_id.into(),
            team_epoch: 1,
            recovery_gen: 1,
            vault_seq: 1,
            feishu: HubFeishuVaultSecrets {
                app_id: "cli_fake_000".into(),
                app_secret: Some(feishu_secret_text.into()),
                verification_token: None,
                encrypt_key: None,
                ws_enabled: true,
                brand: "feishu".into(),
            },
            hub_secret_key_b64: b64_encode(&[7u8; 32]),
            team_authority_recovery_sk_b64: b64_encode(&[9u8; 32]),
            prev_hub_signing_pubkey_b64: admin.signing_pubkey_b64(),
            updated_by_user_id: "u_admin".into(),
            updated_by_device_id: "dev_admin".into(),
            updated_at_ms: now_ms(),
        };
        let sealed_vault = SealedHubVault::seal(
            &vault_payload,
            &admin.signing_pubkey_b64(),
            &admin,
            Some(&root.kex_pubkey_b64()),
            None,
        )
        .unwrap();

        let mut tips = BTreeMap::new();
        tips.insert(
            s_pub.clone(),
            StreamTip {
                hub_seq: 1,
                tip_event_hash: sha256_hex(b"h1"),
                state_merkle_root: compute_merkle_root(&[b_pub.cipher_sha256.clone()]),
            },
        );
        tips.insert(
            s_priv.clone(),
            StreamTip {
                hub_seq: 2,
                tip_event_hash: sha256_hex(b"h2"),
                state_merkle_root: compute_merkle_root(&[b_priv.cipher_sha256.clone()]),
            },
        );
        let manifest = SnapshotBundleManifest::sign_new(
            team_id.into(),
            admin.signing_pubkey_b64(),
            1,
            1,
            1,
            sealed_vault.cipher_sha256.clone(),
            tips,
            now_ms(),
            "dev_admin".into(),
            |d, p| admin.sign_domain(d, p),
        )
        .unwrap();

        let bundle = FullSnapshotBundle {
            manifest,
            sealed_vault,
            key_directory: vec![KeyDirectoryEntry {
                user_id: "u_admin".into(),
                device_id: "dev_admin".into(),
                role: "admin".into(),
                signing_pubkey_b64: admin.signing_pubkey_b64(),
                kex_pubkey_b64: admin.kex_pubkey_b64(),
                added_epoch: 1,
                revoked_epoch: None,
            }],
            key_envelopes: vec![
                WrappedStreamKey::wrap(
                    team_id,
                    &s_pub,
                    EncTier::Tek,
                    1,
                    "device",
                    "dev_pm1",
                    &pm1.kex_pubkey_b64(),
                    &tek,
                )
                .unwrap(),
                WrappedStreamKey::wrap(
                    team_id,
                    &s_priv,
                    EncTier::Pek,
                    1,
                    "device",
                    "dev_dev2",
                    &dev2.kex_pubkey_b64(),
                    &pek_priv,
                )
                .unwrap(),
            ],
            streams: vec![
                EncryptedStreamSnapshot {
                    blind_stream_id: s_pub.clone(),
                    enc_tier: EncTier::Tek,
                    stream_epoch: 1,
                    hub_seq: 1,
                    tip_event_hash: sha256_hex(b"h1"),
                    blob_hashes: vec![b_pub.cipher_sha256.clone()],
                },
                EncryptedStreamSnapshot {
                    blind_stream_id: s_priv.clone(),
                    enc_tier: EncTier::Pek,
                    stream_epoch: 1,
                    hub_seq: 2,
                    tip_event_hash: sha256_hex(b"h2"),
                    blob_hashes: vec![b_priv.cipher_sha256.clone()],
                },
            ],
            blobs: vec![b_pub, b_priv],
        };

        let mut admin_pks = HashMap::new();
        admin_pks.insert("dev_admin".to_string(), admin.signing_pubkey_b64());

        let mut store = LocalReplicaStore::open(&tmp, team_id).unwrap();
        let report = store
            .ingest_snapshot_bundle(&bundle, &admin_pks, &admin_pks)
            .unwrap();
        assert_eq!(report.verified_blob_count, 2);

        // Forensic disk scan: ZERO plaintext of L1, L2, L3, or private project name on disk!
        for (path, bytes) in store.collect_all_disk_files().unwrap() {
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains(pub_secret_text), "L1 明文落盘：{}", path.display());
            assert!(!text.contains(priv_secret_text), "L2 明文落盘：{}", path.display());
            assert!(!text.contains("proj-priv"), "私有项目名落盘：{}", path.display());
            assert!(!text.contains(feishu_secret_text), "L3 飞书密钥落盘：{}", path.display());
        }

        // PM1 decrypts L1 in memory, rejected on L2
        let l1 = store.decrypt_stream_in_memory(&s_pub, "dev_pm1", &pm1).unwrap();
        assert_eq!(l1[0], pub_secret_text.as_bytes());
        let err = store
            .decrypt_stream_in_memory(&s_priv, "dev_pm1", &pm1)
            .unwrap_err();
        assert!(err.to_string().contains("ERR_UNAUTHORIZED_STREAM"));

        // Export full snapshot from PM1's disk preserves L2 & L3 intact!
        let exported = store.export_latest_snapshot_bundle().unwrap();
        assert_eq!(exported.blobs.len(), 2);
        assert_eq!(exported.sealed_vault.cipher_sha256, bundle.sealed_vault.cipher_sha256);

        // Crypto-shred wipes everything cleanly
        let root_dir = store.root_dir().to_path_buf();
        store.crypto_shred().unwrap();
        assert!(!root_dir.exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn long_path_replica_and_store_open_succeeds() {
        let base = std::env::temp_dir().join(format!("dp-lp-{}", crate::ids::new_id()));
        // 构造总长度超过 260 字符的深层嵌套目录，验证生产 SQLite 与加密副本库长路径兼容
        let deep = base
            .join("segment_alpha_0123456789_0123456789")
            .join("segment_beta_0123456789_0123456789")
            .join("segment_gamma_0123456789_0123456789")
            .join("segment_delta_0123456789_0123456789")
            .join("segment_epsilon_0123456789_0123456789");
        let rep = LocalReplicaStore::open(&deep, "team_long_path_01").unwrap();
        rep.meta_set("k", "v").unwrap();
        assert_eq!(rep.meta_get("k").unwrap().as_deref(), Some("v"));
        drop(rep);

        let st = crate::Store::open(deep.join("devpulse.db")).unwrap();
        assert!(st.schema_version().unwrap() >= 1);
        drop(st);

        let _ = fs::remove_dir_all(crate::store::prepare_long_fs_path(&base));
    }
}
