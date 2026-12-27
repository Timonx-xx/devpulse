//! 「Hub 整机销毁实战演练（Total Destruction GameDay）」五幕全自动端到端门禁测试（AC-1 ~ AC-7）。
//!
//! 全程仅使用假密钥/占位符（`fake_*` / 随机临时密钥），绝不接触任何真实凭据或外网服务。

use std::collections::HashMap;
use std::time::Instant;

use axum::http::StatusCode;
use devpulse_core::crypto::{DeviceKeyPair, b64_encode, random_key_32};
use devpulse_core::ids::now_ms;
use devpulse_core::replica::{
    ARGON2_PROD_M_KIB, CapsuleClaimAttempt, FullSnapshotBundle, GitEncryptedRepoTransport,
    HubFeishuVaultSecrets, HubVaultInnerPayload, LocalReplicaStore, PERSONAL_SYNC_V2_FORMAT,
    PersonalDraftCapsule, PersonalSyncEngine, PersonalSyncKey, PersonalSyncPayload, RebindInvite,
    RecoveryMasterCard, RecoveryRootKeys, RevocationReceipt, SealedHubVault, SignedReplicaEvent,
    SnapshotBundleManifest, TeamEpochCertificate, combine_secret_shamir,
    derive_recovery_card_kek, derive_recovery_card_kek_unchecked_cost, merge_manual_kb_doc_lca,
    merge_signed_event_dag, resolve_concurrent_capsule_claims, split_secret_shamir,
    unwrap_share_for_custodian, verify_snapshot_bundle, wrap_share_for_custodian,
};
use serde_json::{Value, json};

use crate::{Hub, replica};

const DEVICE_AUTH_DOMAIN: &[u8] = b"devpulse-device-auth-challenge-v1\0";

async fn spawn_hub(hub: Hub) -> (String, tokio::task::JoinHandle<()>) {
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

async fn device_login(base: &str, device_id: &str, kp: &DeviceKeyPair) -> String {
    let (st, ch) = call_json(
        base,
        "POST",
        "/api/auth/device-challenge",
        None,
        Some(json!({ "device_id": device_id })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "challenge failed: {ch}");
    let cid = ch["challenge_id"].as_str().unwrap();
    let nonce = ch["nonce_b64"].as_str().unwrap();
    let msg = format!("{cid}:{device_id}:{nonce}");
    let sig = kp.sign_domain(DEVICE_AUTH_DOMAIN, msg.as_bytes());
    let (st, res) = call_json(
        base,
        "POST",
        "/api/auth/device-verify",
        None,
        Some(json!({
            "challenge_id": cid,
            "device_id": device_id,
            "signature_b64": sig
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "verify failed: {res}");
    res["token"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn total_destruction_gameday_five_acts_ac1_through_ac7() {
    let base_tmp = std::env::temp_dir().join(format!("dp_gameday_{}", uuid::Uuid::new_v4()));
    let vol_a = base_tmp.join("vol_a");
    let vol_b = base_tmp.join("vol_b");
    let vol_a_zombie = base_tmp.join("vol_a_zombie");
    let pm1_dir = base_tmp.join("pm1_local");
    let dev1_dir = base_tmp.join("dev1_local");
    let git_personal_dir = base_tmp.join("git_personal_v2");
    for d in [&vol_a, &vol_b, &vol_a_zombie, &pm1_dir, &dev1_dir, &git_personal_dir] {
        std::fs::create_dir_all(d).unwrap();
    }

    // =========================================================================
    // ACT 1: 建制与多级资产注入（4 人团队 + 飞书假凭据 + 2-of-3 分片 + 256-bit 救援卡
    //        + proj-open + proj-priv[仅 Dev2] + 50 篇知识库 + 20 个胶囊 + 3 批需求）
    // =========================================================================
    let hub_a = Hub::open(&vol_a.join("hub.db")).unwrap();
    let (url_a, srv_a) = spawn_hub(hub_a.clone()).await;

    let (st, a_res) = call_json(
        &url_a,
        "POST",
        "/api/setup",
        None,
        Some(json!({
            "username": "gd_admin",
            "display_name": "Admin",
            "password": "fake_gd_password_admin",
            "team_name": "GameDay Team"
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{a_res}");
    let admin_tok = a_res["token"].as_str().unwrap().to_string();
    let admin_id = a_res["user"]["id"].as_str().unwrap().to_string();
    let team_id = a_res["team_id"].as_str().unwrap().to_string();

    let (st, inv) = call_json(
        &url_a,
        "POST",
        "/api/invites",
        Some(&admin_tok),
        Some(json!({"role": "member", "max_uses": 10, "ttl_hours": 24})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let invite_code = inv["invite"]["code"].as_str().unwrap().to_string();

    let reg_member = |uname: &str, dname: &str| {
        let url = url_a.clone();
        let code = invite_code.clone();
        let u = uname.to_string();
        let d = dname.to_string();
        async move {
            let (st, res) = call_json(
                &url,
                "POST",
                "/api/register",
                None,
                Some(json!({
                    "invite_code": code,
                    "username": u,
                    "display_name": d,
                    "password": format!("fake_gd_pw_{u}")
                })),
            )
            .await;
            assert_eq!(st, StatusCode::OK, "{res}");
            (
                res["token"].as_str().unwrap().to_string(),
                res["user"]["id"].as_str().unwrap().to_string(),
            )
        }
    };
    let (dev1_tok, dev1_id) = reg_member("gd_dev1", "Dev1").await;
    let (dev2_tok, dev2_id) = reg_member("gd_dev2", "Dev2").await;
    let (pm1_tok, pm1_id) = reg_member("gd_pm1", "PM1").await;

    // Bind fake Feishu member open_ids directly in Hub-A DB (simulating completed OAuth bindings)
    {
        let db = hub_a.db();
        let now = now_ms();
        for (uid, oid, fname) in [
            (&admin_id, "ou_fake_admin_01", "Admin飞书"),
            (&dev1_id, "ou_fake_dev1_01", "Dev1飞书"),
            (&dev2_id, "ou_fake_dev2_01", "Dev2飞书"),
            (&pm1_id, "ou_fake_pm1_01", "PM1飞书"),
        ] {
            db.execute(
                "INSERT INTO feishu_member_bindings(user_id, open_id, feishu_name, bound_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                rusqlite::params![uid, oid, fname, now],
            )
            .unwrap();
        }
    }

    // Generate device keys & 2-of-3 Shamir shares + 256-bit recovery card
    let root_keys = RecoveryRootKeys::generate().unwrap();
    let genesis_pk = root_keys.authority_pubkey_b64();
    let raw_shares = split_secret_shamir(root_keys.master_seed(), &team_id, 1, 2, 3).unwrap();

    let admin_kp = DeviceKeyPair::generate().unwrap();
    let dev1_kp = DeviceKeyPair::generate().unwrap();
    let dev2_kp = DeviceKeyPair::generate().unwrap();
    let pm1_kp = DeviceKeyPair::generate().unwrap();

    // Wrap 3 shares for Admin, Dev1, PM1 custodian OS keychains
    let _wrapped_admin =
        wrap_share_for_custodian(&raw_shares[0], &admin_id, "dev_gd_admin", &admin_kp.kex_pubkey_b64())
            .unwrap();
    let wrapped_dev1 =
        wrap_share_for_custodian(&raw_shares[1], &dev1_id, "dev_gd_dev1", &dev1_kp.kex_pubkey_b64())
            .unwrap();
    let wrapped_pm1 =
        wrap_share_for_custodian(&raw_shares[2], &pm1_id, "dev_gd_pm1", &pm1_kp.kex_pubkey_b64())
            .unwrap();

    // 256-bit recovery card + AC-3 weak password gate verification
    let recovery_card = RecoveryMasterCard::generate(&team_id, 1).unwrap();
    let card_salt = random_key_32().unwrap();
    assert_eq!(
        RecoveryMasterCard::parse_and_validate("Team@2026").unwrap_err().code(),
        "ERR_WEAK_PASSPHRASE_REJECTED"
    );
    assert_eq!(
        derive_recovery_card_kek(recovery_card.formatted(), &card_salt, 16 * 1024, 2, 1)
            .unwrap_err()
            .code(),
        "ERR_WEAK_PASSPHRASE_REJECTED"
    );
    assert_eq!(ARGON2_PROD_M_KIB, 256 * 1024);
    assert_eq!(
        combine_secret_shamir(&[raw_shares[1].clone()]).unwrap_err().code(),
        "ERR_INSUFFICIENT_SHARES"
    );
    let card_kek = derive_recovery_card_kek_unchecked_cost(
        recovery_card.formatted(),
        &card_salt,
        8192,
        1,
        1,
    )
    .unwrap();

    // Register all 4 member devices
    let (st, reg_a) = call_json(
        &url_a,
        "POST",
        "/api/replica/devices/register",
        Some(&admin_tok),
        Some(json!({
            "device_id": "dev_gd_admin",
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
        (&dev1_tok, "dev_gd_dev1", &dev1_kp),
        (&dev2_tok, "dev_gd_dev2", &dev2_kp),
        (&pm1_tok, "dev_gd_pm1", &pm1_kp),
    ] {
        let (st, _) = call_json(
            &url_a,
            "POST",
            "/api/replica/devices/register",
            Some(tok),
            Some(json!({
                "device_id": did,
                "signing_pubkey_b64": kp.signing_pubkey_b64(),
                "kex_pubkey_b64": kp.kex_pubkey_b64()
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // Create proj-open (team visibility) & proj-priv (private, ONLY Dev2!)
    let (st, open_p) = call_json(
        &url_a,
        "POST",
        "/api/projects",
        Some(&admin_tok),
        Some(json!({"name": "proj-open", "visibility": "team"})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let open_pid = open_p["project"]["id"].as_str().unwrap().to_string();

    let (st, priv_p) = call_json(
        &url_a,
        "POST",
        "/api/projects",
        Some(&admin_tok),
        Some(json!({"name": "proj-priv-classified", "visibility": "private"})),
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
    // Remove Admin so ONLY Dev2 is in proj-priv!
    call_json(
        &url_a,
        "DELETE",
        &format!("/api/projects/{priv_pid}/members/{admin_id}"),
        Some(&admin_tok),
        None,
    )
    .await;

    // Inject 50 KB docs (40 in proj-open + 10 in proj-priv including seq=95 final doc),
    // 20 capsules (15 open pool including #H-18, 3 Dev2 private project capsules, 2 direct private capsules),
    // and 3 requirement batches!
    for i in 1..=40 {
        let (st, _) = call_json(
            &url_a,
            "POST",
            "/api/kb/entries",
            Some(&admin_tok),
            Some(json!({
                "scope": "project",
                "project_id": open_pid,
                "path": format!("docs/open-{i:02}.md"),
                "title": format!("Open KB {i}"),
                "content": format!("# Open Doc {i}\nShared team guidance #{i}.")
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    for i in 1..=10 {
        let body = if i == 10 {
            "DEV2_SEQ_95_FINAL_PRIVATE_DOC_WORD_FOR_WORD".to_string()
        } else {
            format!("DEV2_PRIVATE_KB_BODY_{i}")
        };
        let (st, _) = call_json(
            &url_a,
            "POST",
            "/api/kb/entries",
            Some(&dev2_tok),
            Some(json!({
                "scope": "project",
                "project_id": priv_pid,
                "path": format!("priv/doc-{i:02}.md"),
                "title": format!("Priv KB {i}"),
                "content": body
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // 15 open pool capsules + 3 Dev2 private capsules + 2 direct 1-to-1 private capsules = 20 capsules
    for i in 1..=15 {
        let (st, _) = call_json(
            &url_a,
            "POST",
            "/api/capsules",
            Some(&pm1_tok),
            Some(json!({
                "project_id": open_pid,
                "title": format!("Pool Capsule {i}"),
                "body": format!("Open pool work item #{i}")
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    for i in 16..=18 {
        let (st, _) = call_json(
            &url_a,
            "POST",
            "/api/capsules",
            Some(&dev2_tok),
            Some(json!({
                "project_id": priv_pid,
                "title": format!("Dev2 Private Capsule {i}"),
                "body": format!("DEV2_PRIVATE_CAPSULE_SECRET_{i}")
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    for i in 19..=20 {
        let (st, _) = call_json(
            &url_a,
            "POST",
            "/api/capsules",
            Some(&admin_tok),
            Some(json!({
                "project_id": open_pid,
                "to_user": dev2_id,
                "title": format!("Direct Private Capsule {i}"),
                "body": format!("DIRECT_1TO1_SECRET_BODY_{i}")
            })),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // Inject 3 requirement batches in proj-open
    {
        let db = hub_a.db();
        let now = now_ms();
        for b in 1..=3 {
            let bid = format!("batch_gd_{b}");
            db.execute(
                "INSERT INTO hub_requirement_batches(
                   id, project_id, title, source_kind, source_title, created_by, confirmed_at, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, 'local_file', 'prd.md', ?4, ?5, ?5, ?5)",
                rusqlite::params![bid, open_pid, format!("需求批次 {b}"), admin_id, now],
            )
            .unwrap();
            db.execute(
                "INSERT INTO hub_requirement_items(
                   id, batch_id, project_id, code, title, dispatch_mode, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, 'pool', ?6, ?6)",
                rusqlite::params![
                    format!("req_item_{b}"),
                    bid,
                    open_pid,
                    format!("R-{b:02}"),
                    format!("需求项 {b}"),
                    now
                ],
            )
            .unwrap();
        }
    }

    // Seal L3 Vault with fake Feishu credentials (both Shamir quorum & 256-bit recovery card channels!)
    let fake_feishu_secret = "fake_feishu_app_secret_gameday_zero_paste_v1";
    let vault_payload = HubVaultInnerPayload {
        v: 1,
        team_id: team_id.clone(),
        team_epoch: 1,
        recovery_gen: 1,
        vault_seq: 1,
        feishu: HubFeishuVaultSecrets {
            app_id: "cli_fake_gameday_app".into(),
            app_secret: Some(fake_feishu_secret.into()),
            verification_token: Some("fake_verify_gameday".into()),
            encrypt_key: Some("fake_encrypt_gameday".into()),
            ws_enabled: true,
            brand: "feishu".into(),
        },
        hub_secret_key_b64: b64_encode(&hub_a.cipher.export_master_key()),
        team_authority_recovery_sk_b64: root_keys.authority_signing_key().seed_b64(),
        prev_hub_signing_pubkey_b64: hub_a_pk.clone(),
        updated_by_user_id: admin_id.clone(),
        updated_by_device_id: "dev_gd_admin".into(),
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

    let (st, build_res) = call_json(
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
    assert_eq!(st, StatusCode::OK, "{build_res}");

    // Also save an epoch-1 clone into vol_a_zombie to simulate resurrected old Hub-A in Act 4!
    let zombie_db_path = vol_a_zombie.join("hub.db");
    {
        let db = hub_a.db();
        db.backup("main", &zombie_db_path, None).unwrap();
    }
    std::fs::copy(vol_a.join(".hub-secret.key"), vol_a_zombie.join(".hub-secret.key")).unwrap();

    // =========================================================================
    // ACT 2: 极端双杀（PM1 同步完整盲密文快照后，彻底销毁 Hub-A + vol_a，Admin 与 Dev2 全程离线）
    // =========================================================================
    let (st, snap_res) = call_json(&url_a, "GET", "/api/replica/snapshot", Some(&pm1_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let bundle_a: FullSnapshotBundle = serde_json::from_value(snap_res["bundle"].clone()).unwrap();

    let mut manifest_signers = HashMap::new();
    manifest_signers.insert(hub_a_inst.clone(), hub_a_pk.clone());
    let mut admin_pks = HashMap::new();
    admin_pks.insert("dev_gd_admin".to_string(), admin_kp.signing_pubkey_b64());

    let mut pm1_store = LocalReplicaStore::open(&pm1_dir, &team_id).unwrap();
    pm1_store
        .ingest_snapshot_bundle(&bundle_a, &manifest_signers, &admin_pks)
        .unwrap();

    // AC-2 Forensic disk scan on PM1 before rebuild: ZERO plaintext of proj-priv, direct capsules, Feishu secret, or password_hash!
    for (p, bytes) in pm1_store.collect_all_disk_files().unwrap() {
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("DEV2_SEQ_95_FINAL_PRIVATE_DOC_WORD_FOR_WORD"), "L2 leak in {}", p.display());
        assert!(!text.contains("proj-priv-classified"), "L2 name leak in {}", p.display());
        assert!(!text.contains("DEV2_PRIVATE_CAPSULE_SECRET_16"), "L2 cap leak in {}", p.display());
        assert!(!text.contains("DIRECT_1TO1_SECRET_BODY_19"), "L2 direct leak in {}", p.display());
        assert!(!text.contains(fake_feishu_secret), "L3 leak in {}", p.display());
        assert!(!text.contains("password_hash"), "L0 leak in {}", p.display());
        assert!(!text.contains("$argon2"), "L0 hash leak in {}", p.display());
    }
    // Verify PM1 can ONLY decrypt 1 stream (L1 team:public), and is denied on all L2 streams (proj-priv + 2 direct capsules)
    let mut pm1_ok = 0usize;
    let mut pm1_denied = 0usize;
    for s in &bundle_a.streams {
        match pm1_store.decrypt_stream_in_memory(&s.blind_stream_id, "dev_gd_pm1", &pm1_kp) {
            Ok(_) => pm1_ok += 1,
            Err(e) => {
                assert!(e.to_string().contains("ERR_UNAUTHORIZED_STREAM"));
                pm1_denied += 1;
            }
        }
    }
    assert_eq!(pm1_ok, 1);
    assert_eq!(pm1_denied, 3); // 1 private project + 2 direct 1-to-1 capsules

    // Dev1 also ingests snapshot so Dev1 has a local replica for Act 5 offboarding crypto-shred test
    let mut dev1_store = LocalReplicaStore::open(&dev1_dir, &team_id).unwrap();
    dev1_store
        .ingest_snapshot_bundle(&bundle_a, &manifest_signers, &admin_pks)
        .unwrap();

    // DESTROY Hub-A & physically delete vol_a (including .hub-secret.key)!
    srv_a.abort();
    let _ = srv_a.await;
    drop(hub_a);
    std::fs::remove_dir_all(&vol_a).unwrap();
    assert!(!vol_a.exists());

    // =========================================================================
    // ACT 3: 失联期并发分叉 + 三类恶意投毒包 100% 精准拦截（AC-4 / AC-5）
    // =========================================================================
    let exported = pm1_store.export_latest_snapshot_bundle().unwrap();
    let s_dev1 = unwrap_share_for_custodian(&wrapped_dev1, &dev1_kp).unwrap();
    let s_pm1 = unwrap_share_for_custodian(&wrapped_pm1, &pm1_kp).unwrap();
    let combined_seed = combine_secret_shamir(&[s_dev1, s_pm1]).unwrap();
    let quorum_root = RecoveryRootKeys::from_master_seed(combined_seed).unwrap();

    // Malicious Bundle #1: 1-byte tampered SealedHubVault.enc -> ERR_TAMPERED_VAULT
    {
        let mut bad1 = exported.clone();
        let mut ct = devpulse_core::crypto::b64_decode(&bad1.sealed_vault.ciphertext_b64).unwrap();
        ct[12] ^= 0x01;
        bad1.sealed_vault.ciphertext_b64 = b64_encode(&ct);
        let err = verify_snapshot_bundle(
            &bad1,
            &manifest_signers,
            &admin_pks,
            1,
            Some(quorum_root.recovery_wrap_secret()),
            None,
        )
        .unwrap_err();
        assert_eq!(err.code(), "ERR_TAMPERED_VAULT");
    }

    // Malicious Bundle #2: Forged Feishu Vault WITHOUT valid admin inner signature -> ERR_MISSING_ADMIN_VAULT_SIG
    {
        let forged_vault = SealedHubVault::seal_with_explicit_inner_sig(
            &vault_payload,
            pm1_kp.sign_domain(b"devpulse-hub-vault-inner-v1\0", b"phishing-feishu"),
            &genesis_pk,
            Some(&quorum_root.recovery_wrap_pubkey_b64()),
            None,
        )
        .unwrap();
        let mut bad2 = exported.clone();
        let fake_hub_key = devpulse_core::crypto::Ed25519Key::generate().unwrap();
        let mut fake_signers = HashMap::new();
        fake_signers.insert("hub_forged".to_string(), fake_hub_key.pubkey_b64());
        bad2.manifest = SnapshotBundleManifest::sign_new(
            team_id.clone(),
            genesis_pk.clone(),
            1,
            1,
            1,
            forged_vault.cipher_sha256.clone(),
            bad2.manifest.stream_tips.clone(),
            now_ms(),
            "hub_forged".into(),
            |d, p| fake_hub_key.sign_domain(d, p),
        )
        .unwrap();
        bad2.sealed_vault = forged_vault;
        let err = verify_snapshot_bundle(
            &bad2,
            &fake_signers,
            &admin_pks,
            1,
            Some(quorum_root.recovery_wrap_secret()),
            None,
        )
        .unwrap_err();
        assert_eq!(err.code(), "ERR_MISSING_ADMIN_VAULT_SIG");
    }

    // Malicious Bundle #3: Rollback to epoch=1 when client min_accepted_epoch=2 -> ERR_EPOCH_ROLLBACK
    {
        let err = verify_snapshot_bundle(&exported, &manifest_signers, &admin_pks, 2, None, None)
            .unwrap_err();
        assert_eq!(err.code(), "ERR_EPOCH_ROLLBACK");
    }

    // Offline divergence during outage: PM1 & Dev1 concurrently optimistically claim #H-18 + edit same manual KB doc
    let offline_sk = random_key_32().unwrap();
    let pm1_off_claim = SignedReplicaEvent::create_signed_member(
        team_id.clone(),
        "hmac_stream_open".into(),
        2,
        1,
        "ev_off_pm1_18".into(),
        pm1_id.clone(),
        "dev_gd_pm1".into(),
        96,
        now_ms(),
        vec![],
        "capsule".into(),
        "cap_h18".into(),
        "optimistic_claim".into(),
        1,
        2,
        vec![],
        &offline_sk,
        br#"{"note":"PM1 offline claim notes"}"#,
        &pm1_kp,
    )
    .unwrap();
    let dev1_off_claim = SignedReplicaEvent::create_signed_member(
        team_id.clone(),
        "hmac_stream_open".into(),
        2,
        1,
        "ev_off_dev1_18".into(),
        dev1_id.clone(),
        "dev_gd_dev1".into(),
        96,
        now_ms() + 5,
        vec![],
        "capsule".into(),
        "cap_h18".into(),
        "optimistic_claim".into(),
        1,
        2,
        vec![],
        &offline_sk,
        br#"{"note":"Dev1 offline root-cause logs"}"#,
        &dev1_kp,
    )
    .unwrap();
    pm1_store.enqueue_offline_event(&pm1_off_claim).unwrap();
    dev1_store.enqueue_offline_event(&dev1_off_claim).unwrap();

    // Manual KB doc concurrent edits (cross-section auto-merge + same-line dual-version conflict!)
    let base_doc = "# Runbook\n## Section 1\nbase-1\n## Section 2\nbase-2\n## Shared\nsame-line\n";
    let pm1_doc = "# Runbook\n## Section 1\npm1-sec1\n## Section 2\nbase-2\n## Shared\npm1-shared\n";
    let dev1_doc = "# Runbook\n## Section 1\nbase-1\n## Section 2\ndev1-sec2\n## Shared\ndev1-shared\n";
    let merged_doc = merge_manual_kb_doc_lca(base_doc, pm1_doc, dev1_doc);
    assert!(merged_doc.merged.contains("pm1-sec1"));
    assert!(merged_doc.merged.contains("dev1-sec2"));
    assert_eq!(merged_doc.conflicts.len(), 1);
    assert!(merged_doc.merged.contains("pm1-shared") && merged_doc.merged.contains("dev1-shared"));

    // =========================================================================
    // ACT 4: 仅凭普通成员 PM1 本机完整快照一键满血重建 Hub-B（RTO < 15s）+ 飞书自动就绪
    //        + Dev2 归队读 seq=95 私有项目 + 离线 DAG 合并 + 复活旧 Hub-A 被拦截自锁
    // =========================================================================
    let t_rebuild_start = Instant::now();
    let hub_b = Hub::open(&vol_b.join("hub.db")).unwrap();
    let (url_b, _srv_b) = spawn_hub(hub_b.clone()).await;

    // Unlock via Shamir 2-of-3 (PM1 + Dev1, WITHOUT Admin!) AND double-check standalone 256-bit recovery card
    let (rep_q, unlocked_q) = verify_snapshot_bundle(
        &exported,
        &manifest_signers,
        &admin_pks,
        1,
        Some(quorum_root.recovery_wrap_secret()),
        None,
    )
    .unwrap();
    assert!(rep_q.layer2_vault_inner_admin_sig_ok);
    let unlocked = unlocked_q.unwrap();

    let (_, unlocked_card) =
        verify_snapshot_bundle(&exported, &manifest_signers, &admin_pks, 1, None, Some(&card_kek))
            .unwrap();
    assert_eq!(unlocked_card.unwrap().feishu, unlocked.feishu);

    // Decrypt streams via recovery_root for Hub-B SQLite materialization
    let mut l1_val = None;
    let mut l2_projs = Vec::new();
    let mut l2_caps = Vec::new();
    for s in &exported.streams {
        if let Some(env) = exported
            .key_envelopes
            .iter()
            .find(|e| e.stream_id == s.blind_stream_id && e.recipient_kind == "recovery_root")
        {
            let key = env
                .unwrap_with_x25519_secret(&team_id, quorum_root.recovery_wrap_secret())
                .unwrap();
            let blob = exported
                .blobs
                .iter()
                .find(|b| b.cipher_sha256 == s.blob_hashes[0])
                .unwrap();
            let pt = blob.open(&key, s.blind_stream_id.as_bytes()).unwrap();
            let v: Value = serde_json::from_slice(&pt).unwrap();
            match v["kind"].as_str() {
                Some("l1_team_public") => l1_val = Some(v),
                Some("l2_private_project") => l2_projs.push(v),
                Some("l2_direct_capsule") => l2_caps.push(v),
                _ => {}
            }
        }
    }

    let (st, init_b) = call_json(
        &url_b,
        "POST",
        "/api/recovery/init",
        None,
        Some(json!({
            "manifest": exported.manifest,
            "sealed_vault": exported.sealed_vault,
            "unlocked_vault": unlocked,
            "key_directory": exported.key_directory,
            "key_envelopes": exported.key_envelopes,
            "streams": exported.streams,
            "rebind_hub_url": url_b,
            "recovery_wrap_pubkey_b64": quorum_root.recovery_wrap_pubkey_b64()
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{init_b}");
    assert_eq!(init_b["new_epoch"], 2);
    let cert_epoch2: TeamEpochCertificate =
        serde_json::from_value(init_b["epoch_cert"].clone()).unwrap();

    let (st, _) = call_json(
        &url_b,
        "POST",
        "/api/recovery/import-blobs",
        None,
        Some(json!({ "blobs": exported.blobs })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    let (st, imp_b) = call_json(
        &url_b,
        "POST",
        "/api/recovery/import-events",
        None,
        Some(json!({
            "materialized_l1": l1_val,
            "materialized_l2_projects": l2_projs,
            "materialized_l2_capsules": l2_caps
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{imp_b}");
    assert_eq!(imp_b["restored_users"], 4);
    assert_eq!(imp_b["restored_kb_entries"], 50);
    assert_eq!(imp_b["restored_capsules"], 20);

    let (st, fin_b) = call_json(
        &url_b,
        "POST",
        "/api/recovery/finalize",
        None,
        Some(json!({ "auto_connect_feishu": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{fin_b}");
    let rebuild_elapsed = t_rebuild_start.elapsed();
    assert!(rebuild_elapsed.as_secs() < 15, "AC-1 RTO < 15s exceeded: {rebuild_elapsed:?}");

    // Verify signed dp-rebind:// URI & advance PM1's anti-rollback ratchet to epoch=2
    let rebind_uri = fin_b["rebind_uri"].as_str().unwrap();
    let parsed_rebind = RebindInvite::from_uri_and_verify(rebind_uri, &team_id, &genesis_pk, 2).unwrap();
    assert_eq!(parsed_rebind.epoch_cert.epoch, 2);
    pm1_store.advance_min_accepted_epoch(2).unwrap();

    // AC-1: Verify Feishu credentials & member open_ids restored 100% automatically with ZERO manual paste!
    {
        let db = hub_b.db();
        let restored_fs = replica::extract_live_feishu_secrets(&db, &hub_b.cipher).unwrap();
        assert_eq!(restored_fs.app_id, "cli_fake_gameday_app");
        assert_eq!(restored_fs.app_secret.as_deref(), Some(fake_feishu_secret));
        assert!(restored_fs.ws_enabled);
        let bind_cnt: i64 = db
            .query_row("SELECT COUNT(*) FROM feishu_member_bindings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(bind_cnt, 4);
        let batch_cnt: i64 = db
            .query_row("SELECT COUNT(*) FROM hub_requirement_batches", [], |r| r.get(0))
            .unwrap();
        assert_eq!(batch_cnt, 3);
    }

    // AC-5: Push PM1 & Dev1 offline outbox events to Hub-B & verify deterministic DAG convergence!
    let pm1_new_tok = device_login(&url_b, "dev_gd_pm1", &pm1_kp).await;
    let dev1_new_tok = device_login(&url_b, "dev_gd_dev1", &dev1_kp).await;
    let mut combined_outbox = pm1_store.list_offline_outbox().unwrap();
    combined_outbox.extend(dev1_store.list_offline_outbox().unwrap());
    let (st, push_b) = call_json(
        &url_b,
        "POST",
        "/api/replica/events/push",
        Some(&pm1_new_tok),
        Some(json!({ "events": combined_outbox })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{push_b}");
    let mut signer_map = HashMap::new();
    signer_map.insert("dev_gd_pm1".into(), pm1_kp.signing_pubkey_b64());
    signer_map.insert("dev_gd_dev1".into(), dev1_kp.signing_pubkey_b64());
    let dag = merge_signed_event_dag(
        vec![pm1_off_claim.clone(), dev1_off_claim.clone()],
        &signer_map,
        &HashMap::new(),
        &HashMap::new(),
    );
    assert_eq!(dag.ordered_events.len(), 2);
    let claims: Vec<CapsuleClaimAttempt> = dag
        .ordered_events
        .iter()
        .map(|ev| CapsuleClaimAttempt {
            event_hash: ev.event_hash.clone(),
            capsule_id: "cap_h18".into(),
            claimant_user_id: ev.signer.user_id.clone(),
            has_hub_receipt: false,
            investigation_note: Some(if ev.signer.user_id == pm1_id {
                "PM1 offline claim notes".into()
            } else {
                "Dev1 offline root-cause logs".into()
            }),
        })
        .collect();
    let conv = resolve_concurrent_capsule_claims(&claims).unwrap();
    assert_eq!(conv.merge_notes.len(), 1);
    assert_eq!(conv.merge_notes[0].kind, "merge_note");

    // AC-1: Dev2 returns from vacation, logs into Hub-B passwordlessly, reads proj-priv seq=95 word-for-word!
    let dev2_new_tok = device_login(&url_b, "dev_gd_dev2", &dev2_kp).await;
    let (st, dev2_kb) = call_json(
        &url_b,
        "GET",
        &format!("/api/kb/entries?scope=project&project_id={priv_pid}&include_content=1"),
        Some(&dev2_new_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{dev2_kb}");
    let dev2_entries = dev2_kb["entries"].as_array().unwrap();
    assert_eq!(dev2_entries.len(), 10);
    assert!(
        dev2_entries
            .iter()
            .any(|e| e["content"] == "DEV2_SEQ_95_FINAL_PRIVATE_DOC_WORD_FOR_WORD")
    );
    // Verify PM1 STILL gets 403 on proj-priv after rebuild!
    let (st, _) = call_json(
        &url_b,
        "GET",
        &format!("/api/kb/entries?scope=project&project_id={priv_pid}"),
        Some(&pm1_new_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);

    // AC-4: Resurrected old Hub-A (epoch=1) is rejected by PM1's min_accepted_epoch=2 & fenced_readonly!
    let hub_zombie = Hub::open(&zombie_db_path).unwrap();
    let (url_z, _srv_z) = spawn_hub(hub_zombie).await;
    let z_pm1_tok = device_login(&url_z, "dev_gd_pm1", &pm1_kp).await;
    let (st, z_hs) = call_json(
        &url_z,
        "POST",
        "/api/replica/handshake",
        Some(&z_pm1_tok),
        Some(json!({ "min_accepted_epoch": pm1_store.min_accepted_epoch().unwrap() })),
    )
    .await;
    assert_eq!(st, StatusCode::CONFLICT);
    assert!(z_hs["error"].as_str().unwrap().contains("ERR_EPOCH_ROLLBACK"));

    let (st, fence_res) = call_json(
        &url_z,
        "POST",
        "/api/replica/fencing-check",
        None,
        Some(json!({ "epoch_cert": cert_epoch2 })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{fence_res}");
    assert_eq!(fence_res["fenced"], true);

    // =========================================================================
    // ACT 5: 两类离职轮换对抗（普通成员 Dev1 + 原管理员 Admin）& 多设备二期双通道验收（AC-6 / AC-7）
    // =========================================================================
    let admin_new_tok = device_login(&url_b, "dev_gd_admin", &admin_kp).await;

    // 5a) Ordinary member Dev1 offboards -> online crypto-shredding + new epoch isolation
    let (st, rot_dev1) = call_json(
        &url_b,
        "POST",
        "/api/replica/offboard/rotate",
        Some(&admin_new_tok),
        Some(json!({ "target_user_id": dev1_id, "was_admin_or_custodian": false })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rot_dev1}");
    assert_eq!(rot_dev1["checklist"]["epoch_bumped_to"], 3);
    assert_eq!(rot_dev1["checklist_complete"], true);

    let rev_receipt = RevocationReceipt::issue(
        team_id.clone(),
        dev1_id.clone(),
        vec!["dev_gd_dev1".into()],
        3,
        now_ms(),
        "dev_gd_admin".into(),
        &admin_kp,
    )
    .unwrap();
    rev_receipt.verify(&admin_kp.signing_pubkey_b64()).unwrap();
    let dev1_root = dev1_store.root_dir().to_path_buf();
    dev1_store.crypto_shred().unwrap();
    assert!(!dev1_root.exists());

    // Build epoch=3 snapshot -> Dev1's old device key CANNOT unwrap ANY epoch=3 stream!
    let (st, _) = call_json(
        &url_b,
        "POST",
        "/api/replica/snapshot/build",
        Some(&admin_new_tok),
        Some(json!({})),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, snap3) = call_json(&url_b, "GET", "/api/replica/snapshot", Some(&pm1_new_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    let bundle3: FullSnapshotBundle = serde_json::from_value(snap3["bundle"].clone()).unwrap();
    assert!(
        !bundle3
            .key_envelopes
            .iter()
            .any(|e| e.recipient_id == "dev_gd_dev1")
    );
    // Dev1's old token is rejected with 401
    let (st, _) = call_json(&url_b, "GET", "/api/me", Some(&dev1_new_tok), None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // 5b) Original Admin offboards -> promote PM1 first, then offboard Admin with mandatory Feishu secret reset checklist!
    let (st, _) = call_json(
        &url_b,
        "POST",
        &format!("/api/members/{pm1_id}"),
        Some(&admin_new_tok),
        Some(json!({ "role": "admin" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    // 重建后超级管理员随快照恢复；免密归队的账号没有可用密码，交接走服务器命令行
    assert_eq!(crate::owner::owner_id(&hub_b.db()).unwrap().as_deref(), Some(admin_id.as_str()));
    let pm1_name: String = hub_b.db().query_row("SELECT username FROM users WHERE id=?1", [&pm1_id], |r| r.get(0)).unwrap();
    crate::owner::set_from_cli(&hub_b, &pm1_name).unwrap();
    let pm1_admin_tok = device_login(&url_b, "dev_gd_pm1", &pm1_kp).await;

    let (st, rot_admin_incomplete) = call_json(
        &url_b,
        "POST",
        "/api/replica/offboard/rotate",
        Some(&pm1_admin_tok),
        Some(json!({
            "target_user_id": admin_id,
            "was_admin_or_custodian": true,
            "feishu_secret_reset_confirmed": false
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{rot_admin_incomplete}");
    assert_eq!(rot_admin_incomplete["checklist"]["require_feishu_secret_reset"], true);
    assert_eq!(rot_admin_incomplete["checklist"]["old_hub_signing_key_retired"], true);
    assert_eq!(rot_admin_incomplete["checklist"]["recovery_gen_bumped_to"], 2);
    assert_eq!(rot_admin_incomplete["checklist_complete"], false);
    assert_ne!(
        rot_admin_incomplete["new_hub_signing_pubkey_b64"],
        init_b["hub_signing_pubkey_b64"]
    );

    // Confirm after resetting Feishu App Secret -> checklist completes!
    let (st, rot_admin_done) = call_json(
        &url_b,
        "POST",
        "/api/replica/offboard/rotate",
        Some(&pm1_admin_tok),
        Some(json!({
            "target_user_id": admin_id,
            "was_admin_or_custodian": true,
            "feishu_secret_reset_confirmed": true
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(rot_admin_done["checklist_complete"], true);

    // 5c) AC-7: Personal multi-device sync v2 over Git encrypted repo AND Hub-B blind relay (0 plaintext on Hub!)
    let personal_key = PersonalSyncKey::generate().unwrap();
    let mac_kp = DeviceKeyPair::generate().unwrap();
    let win_kp = DeviceKeyPair::generate().unwrap();
    let mut personal_trusted = HashMap::new();
    personal_trusted.insert("dev_p_mac".into(), mac_kp.signing_pubkey_b64());
    personal_trusted.insert("dev_p_win".into(), win_kp.signing_pubkey_b64());

    let mac_eng = PersonalSyncEngine::new(
        "ps_gd".into(),
        "dev_p_mac".into(),
        personal_key.clone(),
        mac_kp,
    );
    let win_eng = PersonalSyncEngine::new("ps_gd".into(), "dev_p_win".into(), personal_key.clone(), win_kp);

    let mut titles = HashMap::new();
    titles.insert("t_gd_1".into(), "PERSONAL_ENCRYPTED_TITLE_GAMEDAY".into());
    let p_payload = PersonalSyncPayload {
        format: PERSONAL_SYNC_V2_FORMAT,
        device_id: "dev_p_mac".into(),
        device_name: "Mac".into(),
        task_titles: titles,
        draft_capsules: vec![PersonalDraftCapsule {
            id: "dc_1".into(),
            title: "PERSONAL_DRAFT_ZERO_HUB_VISIBILITY".into(),
            summary: "local summary".into(),
            updated_at: now_ms(),
        }],
        prompt_snippets: vec![],
        completed_summaries: HashMap::new(),
        compat_v1_records: vec![],
    };

    // Git encrypted channel
    let mut git_tx = GitEncryptedRepoTransport::new(&git_personal_dir);
    let (p_ev, p_blob) = mac_eng
        .seal_and_push(&mut git_tx, vec![], 1, &p_payload)
        .unwrap();
    let git_out = win_eng.pull_and_open(&git_tx, 0, &personal_trusted).unwrap();
    assert_eq!(
        git_out[0].1.task_titles.get("t_gd_1").map(String::as_str),
        Some("PERSONAL_ENCRYPTED_TITLE_GAMEDAY")
    );

    // Hub-B blind relay channel (Dev2 pushes, Hub DB has 0 plaintext, PM1 admin gets 0 records from Dev2!)
    let (st, p_push) = call_json(
        &url_b,
        "POST",
        "/api/replica/personal/push",
        Some(&dev2_new_tok),
        Some(json!({
            "stream_id": mac_eng.stream_id(),
            "events": [p_ev],
            "blobs": [p_blob]
        })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{p_push}");

    // Verify Hub-B DB stores 0 plaintext of Dev2's personal task title
    {
        let db = hub_b.db();
        let raw_blob: String = db
            .query_row(
                "SELECT ciphertext_b64 FROM replica_personal_blobs LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!raw_blob.contains("PERSONAL_ENCRYPTED_TITLE_GAMEDAY"));
        assert!(!raw_blob.contains("PERSONAL_DRAFT_ZERO_HUB_VISIBILITY"));
    }

    // PM1 (even as admin!) pulls /api/replica/personal/pull -> sees 0 of Dev2's personal events!
    let (st, pm1_personal) = call_json(
        &url_b,
        "GET",
        "/api/replica/personal/pull?after_seq=0",
        Some(&pm1_admin_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(pm1_personal["events"].as_array().unwrap().len(), 0);

    // Dev2's second device pulls & decrypts exact personal payload!
    let (st, dev2_personal) = call_json(
        &url_b,
        "GET",
        "/api/replica/personal/pull?after_seq=0",
        Some(&dev2_new_tok),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(dev2_personal["events"].as_array().unwrap().len(), 1);
    let pulled_blobs: Vec<devpulse_core::crypto::EncryptedCasBlob> =
        serde_json::from_value(dev2_personal["blobs"].clone()).unwrap();
    let opened_pt = pulled_blobs[0]
        .open(personal_key.as_bytes(), mac_eng.stream_id().as_bytes())
        .unwrap();
    let opened_payload: PersonalSyncPayload = serde_json::from_slice(&opened_pt).unwrap();
    assert_eq!(
        opened_payload.task_titles.get("t_gd_1").map(String::as_str),
        Some("PERSONAL_ENCRYPTED_TITLE_GAMEDAY")
    );
    assert!(pulled_blobs[0].open(&[0u8; 32], b"wrong").is_err());

    let _ = std::fs::remove_dir_all(&base_tmp);
}
