//! 签名事件信封（`SignedReplicaEvent`）、外置 `hub_receipt` 与客户端离线三态机。
//!
//! 核心不变量：
//! 1. `event_hash = hex(SHA-256("devpulse-replica-event-v1\0" || JCS(unsigned_core)))`，
//!    **严格不含 `hub_receipt`**，确保离线连续签出子链 `E1 -> E2 -> E3` 重连补推附回执时零字节改动；
//! 2. `signer.kind == HubBridge` 在协议层硬限制仅允许签署 `feishu_intake`、`feishu_card_transition`、
//!    `bitable_sync` 三类业务事件，严禁越权签署名册权限、密钥轮换、Vault 更新或纪元证书。

use serde::{Deserialize, Serialize};

use crate::crypto::{
    CryptoError, DeviceKeyPair, Ed25519Key, EncTier, b64_decode, b64_encode,
    canonical_json_serialize, ct_eq, sha256_hex, verify_ed25519, verify_ed25519_domain,
    xchacha_decrypt, xchacha_encrypt,
};

pub const REPLICA_EVENT_HASH_DOMAIN: &[u8] = b"devpulse-replica-event-v1\0";
pub const HUB_RECEIPT_SIG_DOMAIN: &[u8] = b"devpulse-hub-receipt-v1\0";

/// `hub_bridge`（飞书免绑定入站桥接子密钥）在协议层唯一允许签署的三类业务事件。
pub const HUB_BRIDGE_ALLOWED_ENTITY_KINDS: &[&str] = &[
    "feishu_intake",
    "feishu_card_transition",
    "bitable_sync",
];

/// 客户端与中心之间的三态同步模式。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReplicaSyncState {
    Online,
    Degraded,
    Rebinding,
}

/// 签名者身份类型。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EventSignerKind {
    MemberDevice,
    HubBridge,
}

/// 事件签名者标识。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventSigner {
    pub kind: EventSignerKind,
    pub user_id: String,
    pub device_id: String,
}

/// 事件关联的双哈希加密 CAS Blob 引用。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventBlobRef {
    pub role: String,
    pub plain_sha256: String,
    pub cipher_sha256: String,
    pub padded_cipher_len: usize,
    pub enc_tier: EncTier,
}

#[derive(Serialize)]
struct UnsignedReceiptCore<'a> {
    hub_instance_id: &'a str,
    hub_epoch: u64,
    hub_seq: i64,
    assigned_capsule_no: Option<i64>,
    accepted_at_ms: i64,
    event_hash: &'a str,
}

/// 外置于 `event_hash` 的在线 Hub 定序回执。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HubReceipt {
    pub hub_instance_id: String,
    pub hub_epoch: u64,
    pub hub_seq: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_capsule_no: Option<i64>,
    pub accepted_at_ms: i64,
    pub hub_sig: String,
}

#[derive(Serialize)]
struct UnsignedEventCore<'a> {
    v: u8,
    team_id: &'a str,
    stream_id: &'a str,
    team_epoch: u64,
    proj_epoch: u64,
    event_id: &'a str,
    signer: &'a EventSigner,
    lamport_ts: u64,
    wall_time_ms: i64,
    prev_hashes: &'a [String],
    entity_kind: &'a str,
    entity_id: &'a str,
    op: &'a str,
    base_rev: i64,
    new_rev: i64,
    blob_refs: &'a [EventBlobRef],
    payload_ciphertext: &'a str,
}

/// 签名因果哈希链事件信封（对齐方案 §4.2）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignedReplicaEvent {
    pub v: u8,
    pub team_id: String,
    pub stream_id: String,
    pub team_epoch: u64,
    pub proj_epoch: u64,
    pub event_id: String,
    pub signer: EventSigner,
    pub lamport_ts: u64,
    pub wall_time_ms: i64,
    pub prev_hashes: Vec<String>,
    pub entity_kind: String,
    pub entity_id: String,
    pub op: String,
    pub base_rev: i64,
    pub new_rev: i64,
    pub blob_refs: Vec<EventBlobRef>,
    pub payload_ciphertext: String,
    pub event_hash: String,
    pub author_sig: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub_receipt: Option<HubReceipt>,
}

/// 轻量事件头（供 `StateManifest` 跳跃追平校验从创世至最新的完整哈希链，不含密文体）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EventHeader {
    pub event_hash: String,
    pub stream_id: String,
    pub team_epoch: u64,
    pub signer_device_id: String,
    pub lamport_ts: u64,
    pub wall_time_ms: i64,
    pub prev_hashes: Vec<String>,
    pub entity_kind: String,
    pub entity_id: String,
    pub op: String,
    pub hub_seq: Option<i64>,
}

impl SignedReplicaEvent {
    /// 为离线新建胶囊生成临时占位号 `#H-pending-<前6位>`。
    pub fn temp_capsule_code(event_id: &str) -> String {
        let short: String = event_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .take(6)
            .collect();
        format!("#H-pending-{short}")
    }

    pub fn header(&self) -> EventHeader {
        EventHeader {
            event_hash: self.event_hash.clone(),
            stream_id: self.stream_id.clone(),
            team_epoch: self.team_epoch,
            signer_device_id: self.signer.device_id.clone(),
            lamport_ts: self.lamport_ts,
            wall_time_ms: self.wall_time_ms,
            prev_hashes: self.prev_hashes.clone(),
            entity_kind: self.entity_kind.clone(),
            entity_id: self.entity_id.clone(),
            op: self.op.clone(),
            hub_seq: self.hub_receipt.as_ref().map(|r| r.hub_seq),
        }
    }

    /// 构造并由成员设备私钥签名事件（载荷用流密钥 `stream_key` 做 XChaCha20-Poly1305 加密）。
    #[allow(clippy::too_many_arguments)]
    pub fn create_signed_member(
        team_id: String,
        stream_id: String,
        team_epoch: u64,
        proj_epoch: u64,
        event_id: String,
        user_id: String,
        device_id: String,
        lamport_ts: u64,
        wall_time_ms: i64,
        prev_hashes: Vec<String>,
        entity_kind: String,
        entity_id: String,
        op: String,
        base_rev: i64,
        new_rev: i64,
        blob_refs: Vec<EventBlobRef>,
        stream_key: &[u8; 32],
        payload_plaintext: &[u8],
        signer_kp: &DeviceKeyPair,
    ) -> Result<Self, CryptoError> {
        let signer = EventSigner {
            kind: EventSignerKind::MemberDevice,
            user_id,
            device_id,
        };
        let aad = event_payload_aad(&team_id, &stream_id, &event_id, team_epoch);
        let ct = xchacha_encrypt(stream_key, &aad, payload_plaintext)?;
        Self::finish_sign(
            team_id,
            stream_id,
            team_epoch,
            proj_epoch,
            event_id,
            signer,
            lamport_ts,
            wall_time_ms,
            prev_hashes,
            entity_kind,
            entity_id,
            op,
            base_rev,
            new_rev,
            blob_refs,
            b64_encode(&ct),
            |hash_bytes| signer_kp.sign(hash_bytes),
        )
    }

    /// 构造并由在线 Hub 飞书桥接子密钥代签事件（硬限制 `entity_kind` 白名单）。
    #[allow(clippy::too_many_arguments)]
    pub fn create_signed_hub_bridge(
        team_id: String,
        stream_id: String,
        team_epoch: u64,
        proj_epoch: u64,
        event_id: String,
        hub_instance_id: String,
        lamport_ts: u64,
        wall_time_ms: i64,
        prev_hashes: Vec<String>,
        entity_kind: String,
        entity_id: String,
        op: String,
        base_rev: i64,
        new_rev: i64,
        blob_refs: Vec<EventBlobRef>,
        stream_key: &[u8; 32],
        payload_plaintext: &[u8],
        hub_signing_key: &Ed25519Key,
    ) -> Result<Self, CryptoError> {
        enforce_hub_bridge_scope(&entity_kind)?;
        let signer = EventSigner {
            kind: EventSignerKind::HubBridge,
            user_id: "hub_bridge".into(),
            device_id: hub_instance_id,
        };
        let aad = event_payload_aad(&team_id, &stream_id, &event_id, team_epoch);
        let ct = xchacha_encrypt(stream_key, &aad, payload_plaintext)?;
        Self::finish_sign(
            team_id,
            stream_id,
            team_epoch,
            proj_epoch,
            event_id,
            signer,
            lamport_ts,
            wall_time_ms,
            prev_hashes,
            entity_kind,
            entity_id,
            op,
            base_rev,
            new_rev,
            blob_refs,
            b64_encode(&ct),
            |hash_bytes| hub_signing_key.sign(hash_bytes),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_sign(
        team_id: String,
        stream_id: String,
        team_epoch: u64,
        proj_epoch: u64,
        event_id: String,
        signer: EventSigner,
        lamport_ts: u64,
        wall_time_ms: i64,
        prev_hashes: Vec<String>,
        entity_kind: String,
        entity_id: String,
        op: String,
        base_rev: i64,
        new_rev: i64,
        blob_refs: Vec<EventBlobRef>,
        payload_ciphertext: String,
        sign_fn: impl FnOnce(&[u8]) -> String,
    ) -> Result<Self, CryptoError> {
        let unsigned = UnsignedEventCore {
            v: 1,
            team_id: &team_id,
            stream_id: &stream_id,
            team_epoch,
            proj_epoch,
            event_id: &event_id,
            signer: &signer,
            lamport_ts,
            wall_time_ms,
            prev_hashes: &prev_hashes,
            entity_kind: &entity_kind,
            entity_id: &entity_id,
            op: &op,
            base_rev,
            new_rev,
            blob_refs: &blob_refs,
            payload_ciphertext: &payload_ciphertext,
        };
        let jcs = canonical_json_serialize(&unsigned)?;
        let mut hash_input = Vec::with_capacity(REPLICA_EVENT_HASH_DOMAIN.len() + jcs.len());
        hash_input.extend_from_slice(REPLICA_EVENT_HASH_DOMAIN);
        hash_input.extend_from_slice(jcs.as_bytes());
        let event_hash = sha256_hex(&hash_input);
        let author_sig = sign_fn(event_hash.as_bytes());

        Ok(Self {
            v: 1,
            team_id,
            stream_id,
            team_epoch,
            proj_epoch,
            event_id,
            signer,
            lamport_ts,
            wall_time_ms,
            prev_hashes,
            entity_kind,
            entity_id,
            op,
            base_rev,
            new_rev,
            blob_refs,
            payload_ciphertext,
            event_hash,
            author_sig,
            hub_receipt: None,
        })
    }

    /// 重算 JCS `event_hash`、强制校验 `hub_bridge` 作用域边界并验证作者 Ed25519 签名。
    pub fn verify_author(&self, signer_pubkey_b64: &str) -> Result<(), CryptoError> {
        if self.signer.kind == EventSignerKind::HubBridge {
            enforce_hub_bridge_scope(&self.entity_kind)?;
        }
        let unsigned = UnsignedEventCore {
            v: self.v,
            team_id: &self.team_id,
            stream_id: &self.stream_id,
            team_epoch: self.team_epoch,
            proj_epoch: self.proj_epoch,
            event_id: &self.event_id,
            signer: &self.signer,
            lamport_ts: self.lamport_ts,
            wall_time_ms: self.wall_time_ms,
            prev_hashes: &self.prev_hashes,
            entity_kind: &self.entity_kind,
            entity_id: &self.entity_id,
            op: &self.op,
            base_rev: self.base_rev,
            new_rev: self.new_rev,
            blob_refs: &self.blob_refs,
            payload_ciphertext: &self.payload_ciphertext,
        };
        let jcs = canonical_json_serialize(&unsigned)?;
        let mut hash_input = Vec::with_capacity(REPLICA_EVENT_HASH_DOMAIN.len() + jcs.len());
        hash_input.extend_from_slice(REPLICA_EVENT_HASH_DOMAIN);
        hash_input.extend_from_slice(jcs.as_bytes());
        let expected_hash = sha256_hex(&hash_input);
        if !ct_eq(expected_hash.as_bytes(), self.event_hash.as_bytes()) {
            return Err(CryptoError::EventChain(format!(
                "事件 {} 的 event_hash 重算不匹配",
                self.event_id
            )));
        }
        verify_ed25519(signer_pubkey_b64, self.event_hash.as_bytes(), &self.author_sig)
            .map_err(|e| CryptoError::EventChain(format!("事件 {} 作者签名无效：{e}", self.event_id)))
    }

    /// 在信封外层附加 Hub 定序回执（不改动 `event_hash` 与 `author_sig`）。
    pub fn attach_hub_receipt(
        &mut self,
        hub_instance_id: String,
        hub_epoch: u64,
        hub_seq: i64,
        assigned_capsule_no: Option<i64>,
        accepted_at_ms: i64,
        hub_signing_key: &Ed25519Key,
    ) -> Result<(), CryptoError> {
        let core = UnsignedReceiptCore {
            hub_instance_id: &hub_instance_id,
            hub_epoch,
            hub_seq,
            assigned_capsule_no,
            accepted_at_ms,
            event_hash: &self.event_hash,
        };
        let jcs = canonical_json_serialize(&core)?;
        let hub_sig = hub_signing_key.sign_domain(HUB_RECEIPT_SIG_DOMAIN, jcs.as_bytes());
        self.hub_receipt = Some(HubReceipt {
            hub_instance_id,
            hub_epoch,
            hub_seq,
            assigned_capsule_no,
            accepted_at_ms,
            hub_sig,
        });
        Ok(())
    }

    /// 验证外置 `hub_receipt` 签名。
    pub fn verify_hub_receipt(&self, hub_pubkey_b64: &str) -> Result<(), CryptoError> {
        let Some(ref r) = self.hub_receipt else {
            return Err(CryptoError::EventChain("事件缺少 hub_receipt".into()));
        };
        let core = UnsignedReceiptCore {
            hub_instance_id: &r.hub_instance_id,
            hub_epoch: r.hub_epoch,
            hub_seq: r.hub_seq,
            assigned_capsule_no: r.assigned_capsule_no,
            accepted_at_ms: r.accepted_at_ms,
            event_hash: &self.event_hash,
        };
        let jcs = canonical_json_serialize(&core)?;
        verify_ed25519_domain(
            hub_pubkey_b64,
            HUB_RECEIPT_SIG_DOMAIN,
            jcs.as_bytes(),
            &r.hub_sig,
        )
        .map_err(|e| CryptoError::EventChain(format!("hub_receipt 验签失败：{e}")))
    }

    /// 使用授权流对称密钥在内存中解密事件载荷。
    pub fn decrypt_payload(&self, stream_key: &[u8; 32]) -> Result<Vec<u8>, CryptoError> {
        let aad = event_payload_aad(&self.team_id, &self.stream_id, &self.event_id, self.team_epoch);
        let raw = b64_decode(&self.payload_ciphertext)?;
        xchacha_decrypt(stream_key, &aad, &raw)
    }
}

pub fn enforce_hub_bridge_scope(entity_kind: &str) -> Result<(), CryptoError> {
    if HUB_BRIDGE_ALLOWED_ENTITY_KINDS.contains(&entity_kind) {
        Ok(())
    } else {
        Err(CryptoError::EventChain(format!(
            "hub_bridge 严禁签署越权事件类型 {entity_kind}（仅允许 feishu_intake / feishu_card_transition / bitable_sync）"
        )))
    }
}

fn event_payload_aad(team_id: &str, stream_id: &str, event_id: &str, team_epoch: u64) -> Vec<u8> {
    let mut aad = Vec::new();
    aad.extend_from_slice(b"devpulse-event-payload-v1\0");
    aad.extend_from_slice(team_id.as_bytes());
    aad.push(0);
    aad.extend_from_slice(stream_id.as_bytes());
    aad.push(0);
    aad.extend_from_slice(event_id.as_bytes());
    aad.extend_from_slice(&team_epoch.to_be_bytes());
    aad
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::random_key_32;

    #[test]
    fn offline_chain_event_hash_survives_hub_receipt_attachment() {
        let kp = DeviceKeyPair::generate().unwrap();
        let hub_key = Ed25519Key::generate().unwrap();
        let sk = random_key_32().unwrap();

        let mut e1 = SignedReplicaEvent::create_signed_member(
            "tm1".into(),
            "hmac_stream_01".into(),
            2,
            1,
            "ev_001".into(),
            "u_pm1".into(),
            "dev_pm1".into(),
            10,
            1_798_124_400_000,
            vec![],
            "capsule".into(),
            "cap_1".into(),
            "upsert".into(),
            0,
            1,
            vec![],
            &sk,
            br#"{"title":"offline capsule"}"#,
            &kp,
        )
        .unwrap();

        let mut e2 = SignedReplicaEvent::create_signed_member(
            "tm1".into(),
            "hmac_stream_01".into(),
            2,
            1,
            "ev_002".into(),
            "u_pm1".into(),
            "dev_pm1".into(),
            11,
            1_798_124_401_000,
            vec![e1.event_hash.clone()],
            "capsule_event".into(),
            "cap_1".into(),
            "comment".into(),
            1,
            2,
            vec![],
            &sk,
            br#"{"body":"follow-up offline note"}"#,
            &kp,
        )
        .unwrap();

        let orig_h1 = e1.event_hash.clone();
        let orig_sig1 = e1.author_sig.clone();

        // Attach Hub receipts upon reconnect -> inner hash & author signature remain 100% unchanged!
        e1.attach_hub_receipt("hub_b".into(), 2, 101, Some(19), 1_798_124_500_000, &hub_key)
            .unwrap();
        e2.attach_hub_receipt("hub_b".into(), 2, 102, None, 1_798_124_500_100, &hub_key)
            .unwrap();

        assert_eq!(e1.event_hash, orig_h1);
        assert_eq!(e1.author_sig, orig_sig1);
        assert_eq!(e2.prev_hashes, vec![orig_h1]);

        e1.verify_author(&kp.signing_pubkey_b64()).unwrap();
        e1.verify_hub_receipt(&hub_key.pubkey_b64()).unwrap();
        e2.verify_author(&kp.signing_pubkey_b64()).unwrap();
        e2.verify_hub_receipt(&hub_key.pubkey_b64()).unwrap();
        assert_eq!(e1.decrypt_payload(&sk).unwrap(), br#"{"title":"offline capsule"}"#);
    }

    #[test]
    fn hub_bridge_is_hard_restricted_to_feishu_intake_scope() {
        let hub_key = Ed25519Key::generate().unwrap();
        let sk = random_key_32().unwrap();

        // Allowed: feishu_intake
        let ok_ev = SignedReplicaEvent::create_signed_hub_bridge(
            "tm1".into(),
            "hmac_stream_01".into(),
            1,
            1,
            "ev_fs_1".into(),
            "hub_a".into(),
            1,
            1000,
            vec![],
            "feishu_intake".into(),
            "cap_fs_1".into(),
            "upsert".into(),
            0,
            1,
            vec![],
            &sk,
            b"{}",
            &hub_key,
        );
        assert!(ok_ev.is_ok());

        // Forbidden: member_role / vault_update / epoch_cert / key_rotation
        for forbidden in ["member_role", "vault_update", "epoch_cert", "key_rotation"] {
            let err = SignedReplicaEvent::create_signed_hub_bridge(
                "tm1".into(),
                "hmac_stream_01".into(),
                1,
                1,
                "ev_bad".into(),
                "hub_a".into(),
                2,
                2000,
                vec![],
                forbidden.into(),
                "x".into(),
                "upsert".into(),
                0,
                1,
                vec![],
                &sk,
                b"{}",
                &hub_key,
            )
            .unwrap_err();
            assert_eq!(err.code(), "ERR_EVENT_CHAIN", "forbidden={forbidden}");
        }
    }
}
