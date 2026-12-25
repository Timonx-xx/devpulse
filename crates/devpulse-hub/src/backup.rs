//! 备份控制面。仅当前快照的近期客户端回执参与统计。
use super::*;
use devpulse_core::{
    crypto::{DeviceKeyPair, Ed25519Key, b64_decode_32, b64_encode, random_key_32},
    replica::{HubVaultInnerPayload, SealedHubVault},
};
const DAY: i64 = 86_400_000;

fn pristine(db: &Connection, m: &replica::ReplicaMetaRow) -> Result<bool, ApiError> {
    Ok(m.vault_seq==0 && m.team_genesis_pubkey.is_empty() && m.recovery_wrap_pubkey.is_empty() &&
 db.query_row("SELECT NOT EXISTS(SELECT 1 FROM replica_manifests) AND NOT EXISTS(SELECT 1 FROM replica_vaults) AND NOT EXISTS(SELECT 1 FROM replica_bootstrap)",[],|r|r.get::<_,bool>(0))?)
}

pub async fn status(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    let m = replica::load_replica_meta(&db, &hub.cipher)?;
    let (team_id, _) = projects::load_team_meta(&db)?;
    let empty = pristine(&db, &m)?;
    let latest=db.query_row("SELECT id,created_at,team_epoch,vault_seq,bytes FROM replica_manifests LEFT JOIN replica_sizes ON snapshot=id ORDER BY id DESC LIMIT 1",[],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?,r.get::<_,Option<i64>>(4)?))).optional()?;
    let vault = db
        .query_row(
            "SELECT vault_json FROM replica_vaults WHERE vault_seq=?1",
            [m.vault_seq as i64],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|v| serde_json::from_str::<SealedHubVault>(&v).ok());
    let managed = managed(&db, &m)?;
    let configured = vault.as_ref().is_some_and(|v| {
        v.team_epoch == m.team_epoch
            && v.recovery_gen == m.recovery_gen
            && v.team_id == team_id
            && v.verify_outer_hash().is_ok()
    }) && !m.recovery_wrap_pubkey.is_empty();
    let current =
        configured && latest.is_some_and(|(_, _, e, v, _)| e == m.team_epoch as i64 && v == m.vault_seq as i64);
    let now = now_ms();
    let mut stmt=db.prepare("SELECT u.display_name,count(*),max(checked_at) FROM replica_receipts r JOIN users u ON u.id=r.user_id WHERE snapshot=?1 AND checked_at>=?2 AND u.id NOT IN (SELECT user_id FROM disabled_users) GROUP BY u.id ORDER BY 1")?;
    let holders=stmt.query_map(params![latest.map(|x|x.0),now-DAY],|r|Ok(json!({"name":r.get::<_,String>(0)?,"copies":r.get::<_,i64>(1)?,"verified_at":r.get::<_,i64>(2)?})))?.collect::<Result<Vec<_>,_>>()?;
    let health = if m.fenced_readonly {
        "fenced"
    } else if empty {
        "empty"
    } else if !current {
        "incomplete"
    } else if latest.is_some_and(|x| x.1 < now - DAY) {
        "stale"
    } else if holders.is_empty() {
        "pending"
    } else if holders.len() < 2 {
        "limited"
    } else {
        "healthy"
    };
    Ok(Json(
        json!({"team_id":team_id,"admin":user.role=="admin","initialized":configured,"can_initialize":empty && !m.fenced_readonly,"current":current && !m.fenced_readonly,"health":health,"snapshot":latest.map(|x|x.0),"created_at":latest.map(|x|x.1),"bytes":latest.and_then(|x|x.4),"managed":managed,"password_set":managed || vault.is_some_and(|v|v.card_argon2_params().is_ok()),"copies":holders.iter().filter_map(|h|h["copies"].as_i64()).sum::<i64>(),"members":holders.len(),"holders":holders}),
    ))
}
fn managed(db: &Connection, m: &replica::ReplicaMetaRow) -> Result<bool, ApiError> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM replica_bootstrap b JOIN replica_vaults v ON b.vault_hash=v.cipher_sha256 WHERE v.vault_seq=?1 AND b.wrap=?2)",params![m.vault_seq as i64,m.recovery_wrap_pubkey],|r|r.get(0))?)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Init {
    team_id: String,
    wrap: String,
}
pub async fn initialize(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Json(req): Json<Init>,
) -> ApiResult {
    let mut db = hub.db();
    let tx = db.transaction()?;
    let user = hub.auth_db(&tx, &headers)?;
    require_admin(&user)?;
    let m = replica::load_replica_meta(&tx, &hub.cipher)?;
    let (team_id, _) = projects::load_team_meta(&tx)?;
    if req.team_id != team_id || !pristine(&tx, &m)? || m.fenced_readonly {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "团队已变化、已有备份配置或只读，请刷新".into(),
        ));
    }
    let fail = |_| bad("无法初始化恢复材料");
    let pk = b64_decode_32(&req.wrap).map_err(fail)?;
    // 管理员授权 Hub 使用一次性创世密钥代封，不注册虚拟成员设备。
    let seed = random_key_32().map_err(fail)?;
    let authority = Ed25519Key::from_seed(seed);
    let signer = DeviceKeyPair::from_seeds(seed, random_key_32().map_err(fail)?);
    if signer.x25519_dh(&pk) == [0; 32] {
        return Err(bad("无效恢复公钥"));
    }
    let payload = HubVaultInnerPayload {
        v: 1,
        team_id,
        team_epoch: m.team_epoch,
        recovery_gen: m.recovery_gen,
        vault_seq: 1,
        feishu: replica::extract_live_feishu_secrets(&tx, &hub.cipher)
            .map_err(|_| bad("无法封存飞书配置"))?,
        hub_secret_key_b64: b64_encode(&hub.cipher.export_master_key()),
        team_authority_recovery_sk_b64: authority.seed_b64(),
        prev_hub_signing_pubkey_b64: m.hub_signing_pubkey_b64,
        updated_by_user_id: user.id,
        updated_by_device_id: "hub-bootstrap-v1".into(),
        updated_at_ms: now_ms(),
    };
    let vault = SealedHubVault::seal(
        &payload,
        &authority.pubkey_b64(),
        &signer,
        Some(&req.wrap),
        None,
    )
    .map_err(fail)?;
    tx.execute(
        "INSERT INTO replica_bootstrap VALUES(1,?1,?2)",
        params![vault.cipher_sha256, req.wrap],
    )?;
    replica::build_and_persist_snapshot(&tx, &hub.cipher, Some(vault), Some(&req.wrap))?;
    tx.commit()?;
    Ok(Json(json!({"ok":true})))
}
pub async fn refresh(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let mut db = hub.db();
    let tx = db.transaction()?;
    require_admin(&hub.auth_db(&tx, &headers)?)?;
    let m = replica::load_replica_meta(&tx, &hub.cipher)?;
    if !managed(&tx, &m)? {
        return Err(bad("请通过原恢复方案更新备份"));
    }
    let b = replica::build_and_persist_snapshot(&tx, &hub.cipher, None, None)?;
    if b.sealed_vault.team_epoch != m.team_epoch || b.sealed_vault.recovery_gen != m.recovery_gen {
        return Err(bad("恢复代次已变化"));
    }
    tx.commit()?;
    Ok(Json(json!({"ok":true})))
}
#[derive(Deserialize)]
pub struct Ack {
    snapshot: i64,
    installation: String,
}
pub async fn ack(State(hub): State<Hub>, headers: HeaderMap, Json(req): Json<Ack>) -> ApiResult {
    let db = hub.db();
    let u = hub.auth_db(&db, &headers)?;
    if req.installation.len() != 64 || !req.installation.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad("无效回执"));
    }
    if db.execute("INSERT OR REPLACE INTO replica_receipts SELECT ?1,?2,replica_manifests.id,?3 FROM replica_manifests JOIN replica_meta m ON m.id=1 WHERE replica_manifests.id=?4 AND replica_manifests.id=(SELECT MAX(id) FROM replica_manifests) AND replica_manifests.team_epoch=m.team_epoch AND replica_manifests.vault_seq=m.vault_seq AND NOT m.fenced_readonly",params![u.id,req.installation,now_ms(),req.snapshot])?!=1{return Err(ApiError(StatusCode::CONFLICT,"快照已变化".into()))}
    Ok(Json(json!({"ok":true})))
}
