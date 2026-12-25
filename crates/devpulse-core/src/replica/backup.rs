//! 独立的完整快照槽。同一事务保存签名锚点和快照，避免不同代次的流混合。
use super::{
    ARGON2_PROD_M_KIB, ARGON2_PROD_P_COST, ARGON2_PROD_T_COST, FullSnapshotBundle,
    LocalReplicaStore, RecoveryRootKeys, verify_snapshot_bundle,
};
use crate::crypto::{
    Ed25519Key, argon2id_derive_32, random_key_32, xchacha_decrypt, xchacha_encrypt,
};
use rusqlite::{OptionalExtension, params};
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
    download: Option<(&FullSnapshotBundle, &str)>,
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
    if let Some((b, pk)) = download {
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
        if let Some((last, time, key, genesis)) = old
            && (last > id
                || time > at
                || key != pk
                || genesis != b.manifest.team_genesis_pubkey_b64)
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

#[test]
fn kit_requires_original_password_and_team() {
    let path = std::env::temp_dir().join(crate::ids::new_id());
    let pass = "team-backup-test-password";
    save_kit(&path, "team", pass).unwrap();
    assert!(load_kit(&path, "another", pass).is_err());
    assert!(load_kit(&path, "team", "wrong-password").is_err());
    std::fs::remove_file(path).unwrap();
}
