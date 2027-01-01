//! 独立的完整快照槽。同一事务保存签名锚点和快照，避免不同代次的流混合。
use super::{
    ARGON2_PROD_M_KIB, ARGON2_PROD_P_COST, ARGON2_PROD_T_COST, FullSnapshotBundle,
    LocalReplicaStore, RecoveryRootKeys, TeamEpochCertificate, verify_snapshot_bundle,
};
use crate::crypto::{
    Ed25519Key, argon2id_derive_32, random_key_32, xchacha_decrypt, xchacha_encrypt,
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::OpenOptions,
    io::{Read, Write},
    path::Path,
};
use zeroize::Zeroizing;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
fn derive(password: &str, salt: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>> {
    if password.trim().chars().count() < 12 {
        return Err("口令至少 12 个字符".into());
    }
    Ok(Zeroizing::new(argon2id_derive_32(
        password.as_bytes(),
        salt,
        ARGON2_PROD_M_KIB,
        ARGON2_PROD_T_COST,
        ARGON2_PROD_P_COST,
    )?))
}
const MAGIC: &[u8; 4] = b"DPR1";
pub fn save_kit(path: &Path, team: &str, password: &str) -> Result<RecoveryRootKeys> {
    let root = RecoveryRootKeys::generate()?;
    let salt = random_key_32()?;
    let key = derive(password, &salt)?;
    let ct = xchacha_encrypt(&key, team.as_bytes(), root.master_seed())?;
    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    #[cfg(windows)]
    crate::private_file::restrict(path)?;
    f.write_all(MAGIC)?;
    f.write_all(&salt)?;
    f.write_all(&ct)?;
    f.sync_all()?;
    drop(f);
    let restored = load_kit(path, team, password)?;
    if restored.recovery_wrap_pubkey_bytes() != root.recovery_wrap_pubkey_bytes() {
        return Err("恢复文件校验失败".into());
    }
    Ok(restored)
}
pub fn load_kit(path: &Path, team: &str, password: &str) -> Result<RecoveryRootKeys> {
    let mut bytes = Zeroizing::new(Vec::new());
    std::fs::File::open(path)?
        .take(109)
        .read_to_end(&mut bytes)?;
    if bytes.len() != 108 || &bytes[..4] != MAGIC {
        return Err("恢复文件格式错误".into());
    }
    let key = derive(password, bytes[4..36].try_into()?)?;
    let seed = Zeroizing::new(xchacha_decrypt(&key, team.as_bytes(), &bytes[36..])?);
    Ok(RecoveryRootKeys::from_master_seed(
        seed.as_slice().try_into()?,
    )?)
}

fn verify(
    b: &FullSnapshotBundle,
    team: &str,
    at: i64,
    pk: &str,
    min_epoch: u64,
    root: Option<&RecoveryRootKeys>,
) -> Result<()> {
    let m = &b.manifest;
    if m.team_id != team || m.issued_at_ms != at || m.stream_tips.is_empty() {
        return Err("团队或快照时间不匹配".into());
    }
    let signers = HashMap::from([(m.signer_device_id.clone(), pk.to_owned())]);
    let admins = HashMap::from([(
        "hub-bootstrap-v1".to_owned(),
        m.team_genesis_pubkey_b64.clone(),
    )]);
    let (_, payload) = verify_snapshot_bundle(
        b,
        &signers,
        &admins,
        min_epoch,
        root.map(RecoveryRootKeys::recovery_wrap_secret),
        None,
    )?;
    if let Some(root) = root {
        let inner = payload.ok_or("缺少恢复载荷")?;
        if Ed25519Key::from_seed_b64(&inner.team_authority_recovery_sk_b64)?.pubkey_b64()
            != m.team_genesis_pubkey_b64
        {
            return Err("无法验证恢复授权".into());
        }
        let blobs: HashMap<_, _> = b
            .blobs
            .iter()
            .map(|blob| (&blob.cipher_sha256, blob))
            .collect();
        for stream in &b.streams {
            let id = &stream.blind_stream_id;
            let env = b
                .key_envelopes
                .iter()
                .find(|e| e.stream_id == *id && e.recipient_kind == "recovery_root")
                .ok_or("缺少恢复信封")?;
            let key =
                Zeroizing::new(env.unwrap_with_x25519_secret(team, root.recovery_wrap_secret())?);
            for hash in &stream.blob_hashes {
                let plain = Zeroizing::new(
                    blobs
                        .get(hash)
                        .ok_or("缺少密文块")?
                        .open(&key, id.as_bytes())?,
                );
                serde_json::from_slice::<serde::de::IgnoredAny>(&plain)?;
            }
        }
    }
    Ok(())
}

/// 首次从认证的团队连接固定签名公钥。更新失败保留原副本；必须重新读取已提交的内容才能回执。
pub fn check_copy(
    dir: &Path,
    team: &str,
    id: i64,
    at: i64,
    download: Option<(&FullSnapshotBundle, &str, Option<&TeamEpochCertificate>)>,
    root: Option<&RecoveryRootKeys>,
) -> Result<()> {
    if !team
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err("无效团队".into());
    }
    let mut store = LocalReplicaStore::open(dir, team)?;
    let min = store.min_accepted_epoch()?;
    let db = store.conn_mut();
    db.execute_batch("CREATE TABLE IF NOT EXISTS backup_slot(singleton INTEGER PRIMARY KEY CHECK(singleton=1),snapshot INTEGER,issued INTEGER,signer TEXT,genesis TEXT,bundle BLOB)")?;
    if let Some((b, pk, cert)) = download {
        verify(b, team, at, pk, min, root)?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let old = tx
            .query_row(
                "SELECT snapshot,issued,signer,genesis FROM backup_slot",
                [],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        // 从备份重建的新中心会换签名密钥、快照编号重新开始，须有团队恢复授权签发的更高纪元证书
        let rebuilt = cert.is_some_and(|c| {
            c.team_id == team
                && c.epoch == b.manifest.team_epoch
                && c.epoch > min
                && c.hub_instance_pubkey_b64 == pk
                && c.hub_instance_id == b.manifest.signer_device_id
                && c.verify_with_pubkey(&b.manifest.team_genesis_pubkey_b64).is_ok()
        });
        if let Some((last, time, key, genesis)) = old
            && (genesis != b.manifest.team_genesis_pubkey_b64
                || (!rebuilt && (last > id || time > at || key != pk)))
        {
            return Err("检测到回退或签名变化".into());
        }
        tx.execute(
            "INSERT OR REPLACE INTO backup_slot VALUES(1,?1,?2,?3,?4,?5)",
            params![
                id,
                at,
                pk,
                b.manifest.team_genesis_pubkey_b64,
                serde_json::to_vec(b)?
            ],
        )?;
        tx.commit()?;
    }
    let (pk, bytes): (String, Vec<u8>) = db.query_row(
        "SELECT signer,bundle FROM backup_slot WHERE snapshot=?1 AND issued=?2",
        params![id, at],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let b: FullSnapshotBundle = serde_json::from_slice(&bytes)?;
    verify(&b, team, at, &pk, min, root)?;
    store.advance_min_accepted_epoch(b.manifest.team_epoch)?;
    Ok(())
}

/// 从本机最新快照的密钥库取出团队恢复授权私钥，用于重新封存。
pub fn authority_key(dir: &Path, team: &str, root: &RecoveryRootKeys) -> Result<Zeroizing<String>> {
    Ok(restore_plan(dir, team, root)?.authority_sk_b64)
}

/// 重建团队中心要依次提交的内容。
pub struct RestorePlan {
    pub team: String,
    pub issued_at: i64,
    pub init: Value,
    pub blobs: Vec<Value>,
    pub events: Value,
    /// 封在密钥库里的团队恢复授权私钥，供新中心重新封存。
    pub authority_sk_b64: Zeroizing<String>,
}

const BLOB_BATCH_BYTES: usize = 8 * 1024 * 1024;

/// 用本机已校验的最新快照和恢复根，准备在空白 Hub 上重建团队所需的数据。
pub fn restore_plan(dir: &Path, team: &str, root: &RecoveryRootKeys) -> Result<RestorePlan> {
    let mut store = LocalReplicaStore::open(dir, team)?;
    let min = store.min_accepted_epoch()?;
    let (at, pk, bytes): (i64, String, Vec<u8>) = store
        .conn_mut()
        .query_row("SELECT issued,signer,bundle FROM backup_slot", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(|_| "本机没有这个团队的备份快照")?;
    let b: FullSnapshotBundle = serde_json::from_slice(&bytes)?;
    verify(&b, team, at, &pk, min, Some(root))?;
    let admins = HashMap::from([(
        "hub-bootstrap-v1".to_owned(),
        b.manifest.team_genesis_pubkey_b64.clone(),
    )]);
    let vault = b
        .sealed_vault
        .open_with_quorum_secret(root.recovery_wrap_secret(), &admins)?;

    let (mut l1, mut projects, mut capsules) = (Value::Null, vec![], vec![]);
    for stream in &b.streams {
        let id = &stream.blind_stream_id;
        let env = b
            .key_envelopes
            .iter()
            .find(|e| e.stream_id == *id && e.recipient_kind == "recovery_root")
            .ok_or("缺少恢复信封")?;
        let key = Zeroizing::new(env.unwrap_with_x25519_secret(team, root.recovery_wrap_secret())?);
        for hash in &stream.blob_hashes {
            let blob = b.blobs.iter().find(|x| x.cipher_sha256 == *hash).ok_or("缺少密文块")?;
            let v: Value = serde_json::from_slice(&Zeroizing::new(blob.open(&key, id.as_bytes())?))?;
            match v["kind"].as_str() {
                Some("l1_team_public") => l1 = v,
                Some("l2_private_project") => projects.push(v),
                Some("l2_direct_capsule" | "l2_private_bot" | "l2_private_bot_v2" | "l2_rooms") => capsules.push(v),
                other => return Err(format!("快照含未知数据类型 {}，请升级 DevPulse", other.unwrap_or("空")).into()),
            }
        }
    }
    if l1.is_null() {
        return Err("快照缺少团队数据".into());
    }

    let (mut blobs, mut batch, mut size) = (vec![], vec![], 0);
    for blob in &b.blobs {
        size += blob.ciphertext_b64.len();
        batch.push(blob);
        if size >= BLOB_BATCH_BYTES {
            blobs.push(json!({ "blobs": std::mem::take(&mut batch) }));
            size = 0;
        }
    }
    if !batch.is_empty() {
        blobs.push(json!({ "blobs": batch }));
    }
    Ok(RestorePlan {
        team: team.to_owned(),
        issued_at: at,
        authority_sk_b64: Zeroizing::new(vault.team_authority_recovery_sk_b64.clone()),
        init: json!({
            "manifest": b.manifest,
            "sealed_vault": b.sealed_vault,
            "unlocked_vault": vault,
            "key_directory": b.key_directory,
            "key_envelopes": b.key_envelopes,
            "streams": b.streams,
            "recovery_wrap_pubkey_b64": root.recovery_wrap_pubkey_b64(),
        }),
        blobs,
        events: json!({
            "materialized_l1": l1,
            "materialized_l2_projects": projects,
            "materialized_l2_capsules": capsules,
        }),
    })
}

#[test]
fn kit_requires_original_password_and_team() {
    let path = std::env::temp_dir().join(crate::ids::new_id());
    let pass = "team-backup-test-password";
    save_kit(&path, "team", pass).unwrap();
    assert!(load_kit(&path, "another", pass).is_err());
    assert!(load_kit(&path, "team", "wrong-password").is_err());
    std::fs::remove_file(path).unwrap();
}
