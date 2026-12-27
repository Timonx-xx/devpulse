//! 本地加密副本容量水位修剪器（默认 1 GiB 软配额 / 85% 触发水位 / 保留 180 天历史中间修订）。
//!
//! 硬性保护不变量：
//! - **永不删除**最新 `SnapshotBundleManifest` / `replica_streams` 引用的所有活跃加密块；
//! - **永不删除** `vault/sealed-hub-vault-v*.enc`；
//! - **永不删除**自创世起的 `replica_events` 轻量签名事件头链与 `manifests/`。

use std::collections::HashSet;
use std::fs;

use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::replica::store::{LocalReplicaStore, ReplicaStoreError};

pub const DEFAULT_SOFT_QUOTA_BYTES: u64 = 1024 * 1024 * 1024; // 1 GiB
pub const MIN_SOFT_QUOTA_BYTES: u64 = 256 * 1024 * 1024; // 256 MiB
pub const MAX_SOFT_QUOTA_BYTES: u64 = 4 * 1024 * 1024 * 1024; // 4 GiB
pub const DEFAULT_TRIGGER_WATERMARK_PCT: u8 = 85;
pub const DEFAULT_REVISION_RETENTION_DAYS: u64 = 180;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReplicaGcPolicy {
    pub soft_quota_bytes: u64,
    pub trigger_watermark_pct: u8,
    pub revision_retention_days: u64,
}

impl Default for ReplicaGcPolicy {
    fn default() -> Self {
        Self {
            soft_quota_bytes: DEFAULT_SOFT_QUOTA_BYTES,
            trigger_watermark_pct: DEFAULT_TRIGGER_WATERMARK_PCT,
            revision_retention_days: DEFAULT_REVISION_RETENTION_DAYS,
        }
    }
}

impl ReplicaGcPolicy {
    pub fn clamped(soft_quota_bytes: u64, trigger_watermark_pct: u8, revision_retention_days: u64) -> Self {
        Self {
            soft_quota_bytes: soft_quota_bytes.clamp(MIN_SOFT_QUOTA_BYTES, MAX_SOFT_QUOTA_BYTES),
            trigger_watermark_pct: trigger_watermark_pct.clamp(50, 99),
            revision_retention_days: revision_retention_days.max(7),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReplicaGcReport {
    pub triggered: bool,
    pub total_bytes_before: u64,
    pub total_bytes_after: u64,
    pub protected_active_blobs: usize,
    pub pruned_blobs: usize,
    pub freed_bytes: u64,
}

/// 标记已被新版本覆盖的旧中间修订块为非活跃（可供 180 天后水位修剪）。
pub fn mark_blob_superseded(
    store: &LocalReplicaStore,
    cipher_sha256: &str,
    stored_at_override: Option<i64>,
) -> Result<(), ReplicaStoreError> {
    if let Some(ts) = stored_at_override {
        store.conn().execute(
            "UPDATE replica_blobs_index SET is_active=0, stored_at=?2 WHERE cipher_sha256=?1",
            params![cipher_sha256, ts],
        )?;
    } else {
        store.conn().execute(
            "UPDATE replica_blobs_index SET is_active=0 WHERE cipher_sha256=?1",
            [cipher_sha256],
        )?;
    }
    Ok(())
}

/// 按软配额与 85% 水位修剪超过 180 天的已淘汰中间修订 Blob。
/// 最新 `SnapshotBundleManifest` 活跃块、`SealedHubVault` 与事件头链 100% 免疫修剪。
pub fn prune_local_replica_blobs(
    store: &LocalReplicaStore,
    policy: &ReplicaGcPolicy,
    now_ms: i64,
) -> Result<ReplicaGcReport, ReplicaStoreError> {
    let conn = store.conn();

    // 1. 收集所有受保护的活跃块（最新快照流引用 + 所有 is_active=1 块）
    let mut protected: HashSet<String> = HashSet::new();
    let mut st = conn.prepare("SELECT blob_hashes_json FROM replica_streams")?;
    for row in st.query_map([], |r| r.get::<_, String>(0))? {
        let hashes: Vec<String> = serde_json::from_str(&row?)?;
        for h in hashes {
            protected.insert(h);
        }
    }
    drop(st);

    let mut idx_st = conn.prepare(
        "SELECT cipher_sha256, padded_cipher_len, stored_at, is_active
         FROM replica_blobs_index ORDER BY stored_at ASC",
    )?;
    let rows: Vec<(String, u64, i64, bool)> = idx_st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?.max(0) as u64,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)? != 0,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(idx_st);

    let total_before: u64 = rows.iter().map(|(_, len, _, _)| *len).sum();
    let trigger_bytes =
        policy.soft_quota_bytes.saturating_mul(policy.trigger_watermark_pct as u64) / 100;
    if total_before < trigger_bytes {
        return Ok(ReplicaGcReport {
            triggered: false,
            total_bytes_before: total_before,
            total_bytes_after: total_before,
            protected_active_blobs: protected.len(),
            pruned_blobs: 0,
            freed_bytes: 0,
        });
    }

    let retention_ms = (policy.revision_retention_days as i64).saturating_mul(86_400_000);
    let cutoff = now_ms.saturating_sub(retention_ms);

    let mut pruned_blobs = 0usize;
    let mut freed_bytes = 0u64;

    for (hash, len, stored_at, is_active) in rows {
        // 严禁触碰活跃流块
        if is_active || protected.contains(&hash) {
            continue;
        }
        // 仅修剪超出保留期（默认 180 天）的历史中间修订块
        if stored_at > cutoff {
            continue;
        }
        let path = store.blob_path(&hash)?;
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        conn.execute(
            "DELETE FROM replica_blobs_index WHERE cipher_sha256=?1",
            [&hash],
        )?;
        pruned_blobs += 1;
        freed_bytes = freed_bytes.saturating_add(len);
    }

    Ok(ReplicaGcReport {
        triggered: true,
        total_bytes_before: total_before,
        total_bytes_after: total_before.saturating_sub(freed_bytes),
        protected_active_blobs: protected.len(),
        pruned_blobs,
        freed_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{DeviceKeyPair, EncTier, EncryptedCasBlob, b64_encode, random_key_32};
    use crate::ids::now_ms;
    use crate::replica::{
        EncryptedStreamSnapshot, FullSnapshotBundle, HubFeishuVaultSecrets, HubVaultInnerPayload,
        KeyDirectoryEntry, SealedHubVault, SnapshotBundleManifest, StreamTip,
    };
    use std::collections::{BTreeMap, HashMap};

    #[test]
    fn gc_prunes_only_old_superseded_blobs_and_never_touches_active_manifest_or_vault() {
        let tmp = std::env::temp_dir().join(format!("dp_gc_test_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();

        let team_id = "tm_gc";
        let admin = DeviceKeyPair::generate().unwrap();
        let root = DeviceKeyPair::generate().unwrap();
        let tek = random_key_32().unwrap();
        let active_blob = EncryptedCasBlob::seal(&tek, b"s1", EncTier::Tek, b"active latest").unwrap();
        let old_rev_blob =
            EncryptedCasBlob::seal(&tek, b"s1", EncTier::Tek, &[b'a'; 10_000]).unwrap();
        let recent_rev_blob =
            EncryptedCasBlob::seal(&tek, b"s1", EncTier::Tek, &[b'b'; 10_000]).unwrap();

        let now = now_ms();
        let vault_payload = HubVaultInnerPayload {
            v: 1,
            team_id: team_id.into(),
            team_epoch: 1,
            recovery_gen: 1,
            vault_seq: 1,
            feishu: HubFeishuVaultSecrets::default(),
            hub_secret_key_b64: b64_encode(&[1u8; 32]),
            team_authority_recovery_sk_b64: b64_encode(&[2u8; 32]),
            prev_hub_signing_pubkey_b64: admin.signing_pubkey_b64(),
            updated_by_user_id: "u_a".into(),
            updated_by_device_id: "dev_a".into(),
            updated_at_ms: now,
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
            "s1".to_string(),
            StreamTip {
                hub_seq: 1,
                tip_event_hash: "h1".into(),
                state_merkle_root: crate::crypto::compute_merkle_root(&[
                    active_blob.cipher_sha256.clone()
                ]),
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
            now,
            "dev_a".into(),
            |d, p| admin.sign_domain(d, p),
        )
        .unwrap();
        let bundle = FullSnapshotBundle {
            manifest,
            sealed_vault,
            key_directory: vec![KeyDirectoryEntry {
                user_id: "u_a".into(),
                device_id: "dev_a".into(),
                role: "admin".into(),
                signing_pubkey_b64: admin.signing_pubkey_b64(),
                kex_pubkey_b64: admin.kex_pubkey_b64(),
                added_epoch: 1,
                revoked_epoch: None,
            }],
            key_envelopes: vec![],
            streams: vec![EncryptedStreamSnapshot {
                blind_stream_id: "s1".into(),
                enc_tier: EncTier::Tek,
                stream_epoch: 1,
                hub_seq: 1,
                tip_event_hash: "h1".into(),
                blob_hashes: vec![active_blob.cipher_sha256.clone()],
            }],
            blobs: vec![active_blob.clone()],
        };

        let mut pks = HashMap::new();
        pks.insert("dev_a".to_string(), admin.signing_pubkey_b64());

        let mut store = LocalReplicaStore::open(&tmp, team_id).unwrap();
        store.ingest_snapshot_bundle(&bundle, &pks, &pks).unwrap();
        store.put_encrypted_blob(&old_rev_blob).unwrap();
        store.put_encrypted_blob(&recent_rev_blob).unwrap();

        let days_200_ago = now - 200 * 86_400_000;
        let days_10_ago = now - 10 * 86_400_000;
        mark_blob_superseded(&store, &old_rev_blob.cipher_sha256, Some(days_200_ago)).unwrap();
        mark_blob_superseded(&store, &recent_rev_blob.cipher_sha256, Some(days_10_ago)).unwrap();

        // Use low quota in unit test to trigger watermark immediately
        let policy = ReplicaGcPolicy {
            soft_quota_bytes: 1024,
            trigger_watermark_pct: 85,
            revision_retention_days: 180,
        };
        let report = prune_local_replica_blobs(&store, &policy, now).unwrap();
        assert!(report.triggered);
        assert_eq!(report.pruned_blobs, 1);
        assert_eq!(report.freed_bytes, old_rev_blob.padded_cipher_len as u64);

        // Old superseded blob (>180d) pruned; recent superseded (<180d), active blob, and vault 100% preserved!
        assert!(store.get_encrypted_blob(&old_rev_blob.cipher_sha256).unwrap().is_none());
        assert!(store.get_encrypted_blob(&recent_rev_blob.cipher_sha256).unwrap().is_some());
        assert!(store.get_encrypted_blob(&active_blob.cipher_sha256).unwrap().is_some());
        assert!(store.vault_path(1).exists());

        let _ = fs::remove_dir_all(&tmp);
    }
}
