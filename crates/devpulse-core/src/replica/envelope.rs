//! 三级信封分级解密（L1/L2/L3）、`SealedHubVault`（Sign-then-Encrypt + AAD）、
//! `SnapshotBundleManifest` 与四层完整性验真流水线。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::crypto::{
    CryptoError, DeviceKeyPair, EncTier, EncryptedCasBlob, KeyWrapEnvelope, b64_decode,
    b64_decode_32, b64_encode, canonical_json_serialize, compute_merkle_root, ct_eq, random_key_32,
    sha256_hex, unwrap_key_for_x25519, unwrap_key_with_device, verify_ed25519_domain,
    wrap_key_for_x25519, xchacha_decrypt, xchacha_encrypt,
};

pub const MANIFEST_SIG_DOMAIN: &[u8] = b"devpulse-snapshot-manifest-v1\0";
pub const VAULT_INNER_SIG_DOMAIN: &[u8] = b"devpulse-hub-vault-inner-v1\0";
pub const VAULT_AAD_PREFIX: &[u8] = b"devpulse-sealed-vault-aad-v1\0";
pub const STREAM_KEY_AAD_PREFIX: &[u8] = b"devpulse-stream-key-wrap-v1\0";

/// L0 严格禁止进入完整加密快照的字段与表名（防离线撞库与临时凭据外泄）。
pub const L0_FORBIDDEN_FIELDS: &[&str] = &[
    "password_hash",
    "dph_",
    "login_failures",
    "feishu_oauth_states",
    "feishu_member_bind_codes",
    "capsule_patch_attachments",
];

/// L3 中心密钥层内的飞书应用完整配置（全部为结构化字段，内存销毁 `zeroize`，`Debug` 脱敏）。
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct HubFeishuVaultSecrets {
    pub app_id: String,
    pub app_secret: Option<String>,
    pub verification_token: Option<String>,
    pub encrypt_key: Option<String>,
    pub ws_enabled: bool,
    pub brand: String,
}

impl fmt::Debug for HubFeishuVaultSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HubFeishuVaultSecrets")
            .field("app_id", &self.app_id)
            .field("has_app_secret", &self.app_secret.is_some())
            .field("has_verification_token", &self.verification_token.is_some())
            .field("has_encrypt_key", &self.encrypt_key.is_some())
            .field("ws_enabled", &self.ws_enabled)
            .field("brand", &self.brand)
            .finish()
    }
}

/// `SealedHubVault` 内部明文载荷（含飞书应用密钥组、`.hub-secret.key` 与 Hub 权威延续根）。
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct HubVaultInnerPayload {
    pub v: u8,
    pub team_id: String,
    pub team_epoch: u64,
    pub recovery_gen: u64,
    pub vault_seq: u64,
    pub feishu: HubFeishuVaultSecrets,
    /// `.hub-secret.key` 原始 32 字节的 Base64 编码，供重建后无缝解密库内既有加密字段。
    pub hub_secret_key_b64: String,
    /// 团队权威延续根 Ed25519 私钥种子（Base64），仅在灾备重建签发 `epoch+1` 证书后立即 `zeroize`。
    pub team_authority_recovery_sk_b64: String,
    /// 上一任 Hub 实例运行态签名公钥指纹，用于审计与退役校验。
    pub prev_hub_signing_pubkey_b64: String,
    pub updated_by_user_id: String,
    pub updated_by_device_id: String,
    pub updated_at_ms: i64,
}

impl fmt::Debug for HubVaultInnerPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HubVaultInnerPayload")
            .field("v", &self.v)
            .field("team_id", &self.team_id)
            .field("team_epoch", &self.team_epoch)
            .field("recovery_gen", &self.recovery_gen)
            .field("vault_seq", &self.vault_seq)
            .field("feishu", &self.feishu)
            .field("hub_secret_key_b64", &"[REDACTED]")
            .field("team_authority_recovery_sk_b64", &"[REDACTED]")
            .field("prev_hub_signing_pubkey_b64", &self.prev_hub_signing_pubkey_b64)
            .field("updated_by_user_id", &self.updated_by_user_id)
            .field("updated_by_device_id", &self.updated_by_device_id)
            .field("updated_at_ms", &self.updated_at_ms)
            .finish()
    }
}

#[derive(Serialize, Deserialize)]
struct SignedVaultInnerEnvelope {
    payload: HubVaultInnerPayload,
    admin_sig: String,
}

/// 保护 `SealedHubVault` 对称密钥 `VEK` 的解锁通道类型。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VaultKeyEnvelopeKind {
    /// 通道一：由 M-of-N Shamir 分片合成的 `TeamRecoveryWrapKey`（X25519）封装。
    QuorumX25519,
    /// 通道二：由 256-bit 随机恢复主口令经 Argon2id(>=256MiB) 派生的对称 KEK 封装。
    RecoveryCardArgon2id,
}

/// `VEK` 解锁信封（同时支持 Shamir 法定人数通道与 256-bit 恢复主口令通道）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VaultKeyEnvelope {
    pub kind: VaultKeyEnvelopeKind,
    /// 若为 `QuorumX25519`，存非对称封装信封。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x25519_envelope: Option<KeyWrapEnvelope>,
    /// 若为 `RecoveryCardArgon2id`，存 Argon2id 参数与 XChaCha20-Poly1305 密文。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub argon2_salt_b64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub argon2_m_kib: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub argon2_t_cost: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub argon2_p_cost: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wrapped_vek_b64: Option<String>,
}

/// L3 中心机密保险箱（Sign-then-Encrypt + AAD），随完整快照分发全员保底，普通成员永远不可解。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SealedHubVault {
    pub v: u8,
    pub team_id: String,
    pub team_genesis_pubkey_b64: String,
    pub team_epoch: u64,
    pub recovery_gen: u64,
    pub vault_seq: u64,
    pub updated_by_device_id: String,
    pub updated_at_ms: i64,
    pub cipher_sha256: String,
    pub ciphertext_b64: String,
    pub vek_envelopes: Vec<VaultKeyEnvelope>,
}

/// 构造 `SealedHubVault` 外层 AEAD 的域绑定 AAD，彻底防跨团队/跨代数嫁接。
pub fn build_vault_aad(
    team_id: &str,
    team_genesis_pubkey_b64: &str,
    recovery_gen: u64,
    vault_seq: u64,
) -> Vec<u8> {
    let mut aad = Vec::new();
    aad.extend_from_slice(VAULT_AAD_PREFIX);
    aad.extend_from_slice(team_id.as_bytes());
    aad.push(0);
    aad.extend_from_slice(team_genesis_pubkey_b64.as_bytes());
    aad.push(0);
    aad.extend_from_slice(&recovery_gen.to_be_bytes());
    aad.extend_from_slice(&vault_seq.to_be_bytes());
    aad
}

impl SealedHubVault {
    /// 生成 L3 `SealedHubVault`：先由合法管理员设备私钥对内层载荷签名（Sign），
    /// 再用随机 256-bit `VEK` + AAD 做 XChaCha20-Poly1305 加密（Encrypt），
    /// 并按需封装至 `QuorumX25519` 恢复根公钥与/或 `RecoveryCardArgon2id` 派生 KEK。
    #[allow(clippy::too_many_arguments)]
    pub fn seal(
        payload: &HubVaultInnerPayload,
        team_genesis_pubkey_b64: &str,
        admin_signer: &DeviceKeyPair,
        quorum_wrap_pubkey_b64: Option<&str>,
        card_kek: Option<(&[u8; 32], &[u8; 32], u32, u32, u32)>,
    ) -> Result<Self, CryptoError> {
        if quorum_wrap_pubkey_b64.is_none() && card_kek.is_none() {
            return Err(CryptoError::InvalidFormat(
                "SealedHubVault 至少需要一个法定人数分片通道或 256-bit 恢复主口令通道".into(),
            ));
        }
        let jcs_payload = canonical_json_serialize(payload)?;
        let admin_sig = admin_signer.sign_domain(VAULT_INNER_SIG_DOMAIN, jcs_payload.as_bytes());
        Self::seal_with_explicit_inner_sig(
            payload,
            admin_sig,
            team_genesis_pubkey_b64,
            quorum_wrap_pubkey_b64,
            card_kek,
        )
    }

    /// 供核心与安全测试构造指定内层签名的 `SealedHubVault`（含测试无管理员签名伪造包的反例）。
    pub fn seal_with_explicit_inner_sig(
        payload: &HubVaultInnerPayload,
        admin_sig: String,
        team_genesis_pubkey_b64: &str,
        quorum_wrap_pubkey_b64: Option<&str>,
        card_kek: Option<(&[u8; 32], &[u8; 32], u32, u32, u32)>,
    ) -> Result<Self, CryptoError> {
        let inner = SignedVaultInnerEnvelope {
            payload: payload.clone(),
            admin_sig,
        };
        let mut inner_bytes = canonical_json_serialize(&inner)?.into_bytes();
        let mut vek = random_key_32()?;
        let aad = build_vault_aad(
            &payload.team_id,
            team_genesis_pubkey_b64,
            payload.recovery_gen,
            payload.vault_seq,
        );
        let ct = xchacha_encrypt(&vek, &aad, &inner_bytes)?;
        inner_bytes.zeroize();

        let mut vek_envelopes = Vec::new();
        if let Some(q_pub) = quorum_wrap_pubkey_b64 {
            let env = wrap_key_for_x25519(q_pub, &aad, &vek)?;
            vek_envelopes.push(VaultKeyEnvelope {
                kind: VaultKeyEnvelopeKind::QuorumX25519,
                x25519_envelope: Some(env),
                argon2_salt_b64: None,
                argon2_m_kib: None,
                argon2_t_cost: None,
                argon2_p_cost: None,
                wrapped_vek_b64: None,
            });
        }
        if let Some((kek, salt, m_kib, t_cost, p_cost)) = card_kek {
            let wrapped = xchacha_encrypt(kek, &aad, &vek)?;
            vek_envelopes.push(VaultKeyEnvelope {
                kind: VaultKeyEnvelopeKind::RecoveryCardArgon2id,
                x25519_envelope: None,
                argon2_salt_b64: Some(b64_encode(salt)),
                argon2_m_kib: Some(m_kib),
                argon2_t_cost: Some(t_cost),
                argon2_p_cost: Some(p_cost),
                wrapped_vek_b64: Some(b64_encode(&wrapped)),
            });
        }
        vek.zeroize();

        let cipher_sha256 = sha256_hex(&ct);
        Ok(Self {
            v: 1,
            team_id: payload.team_id.clone(),
            team_genesis_pubkey_b64: team_genesis_pubkey_b64.to_string(),
            team_epoch: payload.team_epoch,
            recovery_gen: payload.recovery_gen,
            vault_seq: payload.vault_seq,
            updated_by_device_id: payload.updated_by_device_id.clone(),
            updated_at_ms: payload.updated_at_ms,
            cipher_sha256,
            ciphertext_b64: b64_encode(&ct),
            vek_envelopes,
        })
    }

    /// 任意成员无需密钥即可校验外层密文 SHA-256。
    pub fn verify_outer_hash(&self) -> Result<Vec<u8>, CryptoError> {
        let ct = b64_decode(&self.ciphertext_b64)
            .map_err(|e| CryptoError::TamperedVault(format!("密文 Base64 损坏：{e}")))?;
        let actual = sha256_hex(&ct);
        if !ct_eq(actual.as_bytes(), self.cipher_sha256.as_bytes()) {
            return Err(CryptoError::TamperedVault(format!(
                "外层密文 SHA-256 不匹配：期望 {}，实际 {}",
                self.cipher_sha256, actual
            )));
        }
        Ok(ct)
    }

    /// 使用法定人数合成的 `TeamRecoveryWrapKey`（X25519 私钥）解封并验证内层管理员签名。
    pub fn open_with_quorum_secret(
        &self,
        quorum_wrap_secret: &[u8; 32],
        authorized_admin_pubkeys: &HashMap<String, String>,
    ) -> Result<HubVaultInnerPayload, CryptoError> {
        let aad = build_vault_aad(
            &self.team_id,
            &self.team_genesis_pubkey_b64,
            self.recovery_gen,
            self.vault_seq,
        );
        let env = self
            .vek_envelopes
            .iter()
            .find(|e| e.kind == VaultKeyEnvelopeKind::QuorumX25519)
            .and_then(|e| e.x25519_envelope.as_ref())
            .ok_or_else(|| {
                CryptoError::TamperedVault("Vault 未包含法定人数 X25519 解锁信封".into())
            })?;
        let mut vek = unwrap_key_for_x25519(quorum_wrap_secret, &aad, env)
            .map_err(|e| CryptoError::TamperedVault(format!("解封 VEK 失败：{e}")))?;
        let res = self.open_with_vek(&vek, &aad, authorized_admin_pubkeys);
        vek.zeroize();
        res
    }

    /// 使用 256-bit 恢复主口令派生的对称 KEK 解封并验证内层管理员签名。
    pub fn open_with_card_kek(
        &self,
        card_kek: &[u8; 32],
        authorized_admin_pubkeys: &HashMap<String, String>,
    ) -> Result<HubVaultInnerPayload, CryptoError> {
        let aad = build_vault_aad(
            &self.team_id,
            &self.team_genesis_pubkey_b64,
            self.recovery_gen,
            self.vault_seq,
        );
        let env = self
            .vek_envelopes
            .iter()
            .find(|e| e.kind == VaultKeyEnvelopeKind::RecoveryCardArgon2id)
            .ok_or_else(|| {
                CryptoError::TamperedVault("Vault 未包含 256-bit 恢复主口令解锁信封".into())
            })?;
        let raw_wrapped = env
            .wrapped_vek_b64
            .as_deref()
            .ok_or_else(|| CryptoError::TamperedVault("缺少 wrapped_vek_b64".into()))?;
        let wrapped_bytes = b64_decode(raw_wrapped)
            .map_err(|e| CryptoError::TamperedVault(format!("wrapped_vek 解码失败：{e}")))?;
        let mut vek_vec = xchacha_decrypt(card_kek, &aad, &wrapped_bytes)
            .map_err(|_| CryptoError::TamperedVault("恢复主口令解封 VEK 认证失败".into()))?;
        if vek_vec.len() != 32 {
            vek_vec.zeroize();
            return Err(CryptoError::TamperedVault("解封 VEK 长度异常".into()));
        }
        let mut vek = [0u8; 32];
        vek.copy_from_slice(&vek_vec);
        vek_vec.zeroize();
        let res = self.open_with_vek(&vek, &aad, authorized_admin_pubkeys);
        vek.zeroize();
        res
    }

    /// 提取恢复主口令通道的 Argon2id 参数（salt / m_kib / t_cost / p_cost）。
    pub fn card_argon2_params(&self) -> Result<([u8; 32], u32, u32, u32), CryptoError> {
        let env = self
            .vek_envelopes
            .iter()
            .find(|e| e.kind == VaultKeyEnvelopeKind::RecoveryCardArgon2id)
            .ok_or_else(|| CryptoError::InvalidFormat("Vault 不包含恢复主口令通道".into()))?;
        let salt = b64_decode_32(
            env.argon2_salt_b64
                .as_deref()
                .ok_or_else(|| CryptoError::InvalidFormat("缺少 Argon2id salt".into()))?,
        )?;
        let m_kib = env
            .argon2_m_kib
            .ok_or_else(|| CryptoError::InvalidFormat("缺少 Argon2id m_kib".into()))?;
        let t_cost = env
            .argon2_t_cost
            .ok_or_else(|| CryptoError::InvalidFormat("缺少 Argon2id t_cost".into()))?;
        let p_cost = env
            .argon2_p_cost
            .ok_or_else(|| CryptoError::InvalidFormat("缺少 Argon2id p_cost".into()))?;
        Ok((salt, m_kib, t_cost, p_cost))
    }

    fn open_with_vek(
        &self,
        vek: &[u8; 32],
        aad: &[u8],
        authorized_admin_pubkeys: &HashMap<String, String>,
    ) -> Result<HubVaultInnerPayload, CryptoError> {
        let ct = self.verify_outer_hash()?;
        let mut pt = xchacha_decrypt(vek, aad, &ct)
            .map_err(|e| CryptoError::TamperedVault(format!("Vault AEAD 解密失败：{e}")))?;
        let inner: SignedVaultInnerEnvelope = serde_json::from_slice(&pt)
            .map_err(|e| CryptoError::TamperedVault(format!("Vault 内层结构解析失败：{e}")))?;
        pt.zeroize();

        // 严格一致性校对：防元数据篡改嫁接
        if inner.payload.team_id != self.team_id
            || inner.payload.recovery_gen != self.recovery_gen
            || inner.payload.vault_seq != self.vault_seq
            || inner.payload.team_epoch != self.team_epoch
            || inner.payload.updated_by_device_id != self.updated_by_device_id
        {
            return Err(CryptoError::TamperedVault(
                "Vault 内层元数据与外层信封不一致".into(),
            ));
        }

        // 第二层核心：验证内层管理员 Ed25519 签名，防无管理员私钥者伪造钓鱼飞书配置包
        if inner.admin_sig.trim().is_empty() {
            return Err(CryptoError::MissingAdminVaultSignature(
                "内层管理员签名为空".into(),
            ));
        }
        let admin_pk = authorized_admin_pubkeys
            .get(&inner.payload.updated_by_device_id)
            .ok_or_else(|| {
                CryptoError::MissingAdminVaultSignature(format!(
                    "签名设备 {} 不在合法管理员名册中",
                    inner.payload.updated_by_device_id
                ))
            })?;
        let jcs_payload = canonical_json_serialize(&inner.payload)?;
        verify_ed25519_domain(
            admin_pk,
            VAULT_INNER_SIG_DOMAIN,
            jcs_payload.as_bytes(),
            &inner.admin_sig,
        )
        .map_err(|_| {
            CryptoError::MissingAdminVaultSignature(format!(
                "设备 {} 的管理员内层签名验签未通过",
                inner.payload.updated_by_device_id
            ))
        })?;

        Ok(inner.payload)
    }
}

/// 单个盲化流的最新游标与 Merkle 摘要。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamTip {
    pub hub_seq: i64,
    pub tip_event_hash: String,
    pub state_merkle_root: String,
}

#[derive(Serialize)]
struct UnsignedManifest<'a> {
    v: u8,
    team_id: &'a str,
    team_genesis_pubkey_b64: &'a str,
    team_epoch: u64,
    recovery_gen: u64,
    vault_seq: u64,
    sealed_vault_sha256: &'a str,
    stream_tips: &'a BTreeMap<String, StreamTip>,
    issued_at_ms: i64,
    signer_device_id: &'a str,
}

/// 快照总清单（第一层完整性验真入口）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotBundleManifest {
    pub v: u8,
    pub team_id: String,
    pub team_genesis_pubkey_b64: String,
    pub team_epoch: u64,
    pub recovery_gen: u64,
    pub vault_seq: u64,
    pub sealed_vault_sha256: String,
    pub stream_tips: BTreeMap<String, StreamTip>,
    pub issued_at_ms: i64,
    pub signer_device_id: String,
    pub signature: String,
}

impl SnapshotBundleManifest {
    #[allow(clippy::too_many_arguments)]
    pub fn sign_new(
        team_id: String,
        team_genesis_pubkey_b64: String,
        team_epoch: u64,
        recovery_gen: u64,
        vault_seq: u64,
        sealed_vault_sha256: String,
        stream_tips: BTreeMap<String, StreamTip>,
        issued_at_ms: i64,
        signer_device_id: String,
        signer_fn: impl FnOnce(&[u8], &[u8]) -> String,
    ) -> Result<Self, CryptoError> {
        let unsigned = UnsignedManifest {
            v: 1,
            team_id: &team_id,
            team_genesis_pubkey_b64: &team_genesis_pubkey_b64,
            team_epoch,
            recovery_gen,
            vault_seq,
            sealed_vault_sha256: &sealed_vault_sha256,
            stream_tips: &stream_tips,
            issued_at_ms,
            signer_device_id: &signer_device_id,
        };
        let jcs = canonical_json_serialize(&unsigned)?;
        let signature = signer_fn(MANIFEST_SIG_DOMAIN, jcs.as_bytes());
        Ok(Self {
            v: 1,
            team_id,
            team_genesis_pubkey_b64,
            team_epoch,
            recovery_gen,
            vault_seq,
            sealed_vault_sha256,
            stream_tips,
            issued_at_ms,
            signer_device_id,
            signature,
        })
    }

    pub fn verify_signature(&self, trusted_pubkeys: &HashMap<String, String>) -> Result<(), CryptoError> {
        let pk = trusted_pubkeys.get(&self.signer_device_id).ok_or_else(|| {
            CryptoError::ManifestSignature(format!(
                "清单签名者 {} 不在可信签名公钥列表中",
                self.signer_device_id
            ))
        })?;
        let unsigned = UnsignedManifest {
            v: self.v,
            team_id: &self.team_id,
            team_genesis_pubkey_b64: &self.team_genesis_pubkey_b64,
            team_epoch: self.team_epoch,
            recovery_gen: self.recovery_gen,
            vault_seq: self.vault_seq,
            sealed_vault_sha256: &self.sealed_vault_sha256,
            stream_tips: &self.stream_tips,
            issued_at_ms: self.issued_at_ms,
            signer_device_id: &self.signer_device_id,
        };
        let jcs = canonical_json_serialize(&unsigned)?;
        verify_ed25519_domain(pk, MANIFEST_SIG_DOMAIN, jcs.as_bytes(), &self.signature)
            .map_err(|e| CryptoError::ManifestSignature(format!("总清单签名无效：{e}")))
    }
}

/// 成员设备公钥名册条目（L1 公开元信息，不含任何私钥或 password_hash）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KeyDirectoryEntry {
    pub user_id: String,
    pub device_id: String,
    pub role: String,
    pub signing_pubkey_b64: String,
    pub kex_pubkey_b64: String,
    pub added_epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_epoch: Option<u64>,
}

/// L1/L2 流对称密钥（TEK/PEK/CEK）对单个设备或恢复根的封装信封。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WrappedStreamKey {
    pub stream_id: String,
    pub enc_tier: EncTier,
    pub epoch: u64,
    /// `"device"` 或 `"recovery_root"`
    pub recipient_kind: String,
    pub recipient_id: String,
    pub envelope: KeyWrapEnvelope,
}

impl WrappedStreamKey {
    pub fn aad(team_id: &str, stream_id: &str, epoch: u64, recipient_id: &str) -> Vec<u8> {
        let mut aad = Vec::new();
        aad.extend_from_slice(STREAM_KEY_AAD_PREFIX);
        aad.extend_from_slice(team_id.as_bytes());
        aad.push(0);
        aad.extend_from_slice(stream_id.as_bytes());
        aad.push(0);
        aad.extend_from_slice(&epoch.to_be_bytes());
        aad.extend_from_slice(recipient_id.as_bytes());
        aad
    }

    pub fn wrap(
        team_id: &str,
        stream_id: &str,
        enc_tier: EncTier,
        epoch: u64,
        recipient_kind: &str,
        recipient_id: &str,
        recipient_kex_pubkey_b64: &str,
        stream_key: &[u8; 32],
    ) -> Result<Self, CryptoError> {
        let aad = Self::aad(team_id, stream_id, epoch, recipient_id);
        let envelope = wrap_key_for_x25519(recipient_kex_pubkey_b64, &aad, stream_key)?;
        Ok(Self {
            stream_id: stream_id.to_string(),
            enc_tier,
            epoch,
            recipient_kind: recipient_kind.to_string(),
            recipient_id: recipient_id.to_string(),
            envelope,
        })
    }

    pub fn unwrap_with_device(
        &self,
        team_id: &str,
        device: &DeviceKeyPair,
    ) -> Result<[u8; 32], CryptoError> {
        let aad = Self::aad(team_id, &self.stream_id, self.epoch, &self.recipient_id);
        unwrap_key_with_device(device, &aad, &self.envelope)
    }

    pub fn unwrap_with_x25519_secret(
        &self,
        team_id: &str,
        secret: &[u8; 32],
    ) -> Result<[u8; 32], CryptoError> {
        let aad = Self::aad(team_id, &self.stream_id, self.epoch, &self.recipient_id);
        unwrap_key_for_x25519(secret, &aad, &self.envelope)
    }
}

/// 单个加密流的快照描述符（流 ID 已用 HMAC 盲化，不暴露私有项目名或 slug）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EncryptedStreamSnapshot {
    pub blind_stream_id: String,
    pub enc_tier: EncTier,
    pub stream_epoch: u64,
    pub hub_seq: i64,
    pub tip_event_hash: String,
    /// 该流包含的所有加密 CAS Blob 的 `cipher_sha256` 列表。
    pub blob_hashes: Vec<String>,
}

/// 分发给全员设备的【完整加密快照包】（L1 + L2 盲密文 + L3 `SealedHubVault` + 总清单）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FullSnapshotBundle {
    pub manifest: SnapshotBundleManifest,
    pub sealed_vault: SealedHubVault,
    pub key_directory: Vec<KeyDirectoryEntry>,
    pub key_envelopes: Vec<WrappedStreamKey>,
    pub streams: Vec<EncryptedStreamSnapshot>,
    pub blobs: Vec<EncryptedCasBlob>,
}

/// 四层完整性验真结果摘要。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerificationReport {
    pub layer1_manifest_ok: bool,
    pub layer2_vault_outer_ok: bool,
    pub layer2_vault_inner_admin_sig_ok: bool,
    pub layer3_cas_merkle_ok: bool,
    pub layer4_anti_rollback_ok: bool,
    pub verified_blob_count: usize,
    pub verified_stream_count: usize,
    pub team_epoch: u64,
    pub vault_seq: u64,
}

/// 剔除任意 JSON 对象树中的 L0 禁止入包字段（防御性深度护栏，确保 0 `password_hash` 与临时令牌）。
pub fn sanitize_l0_excluded_fields(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|k, v| {
                let low = k.to_ascii_lowercase();
                if low == "password_hash"
                    || low == "token_hash"
                    || low == "invite_code"
                    || low == "oauth_state"
                    || low == "bind_code"
                {
                    return false;
                }
                if let Some(s) = v.as_str()
                    && s.starts_with("dph_")
                {
                    return false;
                }
                true
            });
            for v in map.values_mut() {
                sanitize_l0_excluded_fields(v);
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                sanitize_l0_excluded_fields(item);
            }
        }
        _ => {}
    }
}

/// 执行完整的四层快照完整性与真实性签名校验（Fail-Closed，任一层失败即返回精确错误码）。
///
/// - Layer 1：`SnapshotBundleManifest` 签名 + `sealed_vault_sha256` 绑定校验；
/// - Layer 2：`SealedHubVault` 外层密文 SHA-256（及当提供恢复密钥时校验 AEAD + AAD + 内层管理员 Ed25519 签名）；
/// - Layer 3：全量 CAS Blob 密文 SHA-256 逐块验真 + 每个流 `state_merkle_root` 重算一致；
/// - Layer 4：`min_accepted_epoch` 棘轮防旧快照回滚攻击。
pub fn verify_snapshot_bundle(
    bundle: &FullSnapshotBundle,
    trusted_manifest_signers: &HashMap<String, String>,
    authorized_admin_pubkeys: &HashMap<String, String>,
    min_accepted_epoch: u64,
    quorum_wrap_secret: Option<&[u8; 32]>,
    card_kek: Option<&[u8; 32]>,
) -> Result<(VerificationReport, Option<HubVaultInnerPayload>), CryptoError> {
    // Layer 4: Anti-rollback check first / fail fast if older epoch
    if bundle.manifest.team_epoch < min_accepted_epoch {
        return Err(CryptoError::EpochRollback {
            got: bundle.manifest.team_epoch,
            min_accepted: min_accepted_epoch,
        });
    }

    // Layer 1: Manifest signature & cross-field binding
    bundle.manifest.verify_signature(trusted_manifest_signers)?;
    if bundle.sealed_vault.team_id != bundle.manifest.team_id
        || bundle.sealed_vault.team_genesis_pubkey_b64 != bundle.manifest.team_genesis_pubkey_b64
        || bundle.sealed_vault.team_epoch != bundle.manifest.team_epoch
        || bundle.sealed_vault.recovery_gen != bundle.manifest.recovery_gen
        || bundle.sealed_vault.vault_seq != bundle.manifest.vault_seq
    {
        return Err(CryptoError::TamperedVault(
            "SealedHubVault 元数据与总清单不一致".into(),
        ));
    }
    if !ct_eq(
        bundle.sealed_vault.cipher_sha256.as_bytes(),
        bundle.manifest.sealed_vault_sha256.as_bytes(),
    ) {
        return Err(CryptoError::TamperedVault(
            "SealedHubVault cipher_sha256 与总清单绑定值不符".into(),
        ));
    }

    // Layer 2: Vault outer hash + optional full AEAD/AAD/inner-admin-sig unlock
    bundle.sealed_vault.verify_outer_hash()?;
    let mut unlocked_vault = None;
    let mut layer2_inner_ok = false;
    if let Some(q_sk) = quorum_wrap_secret {
        let payload = bundle
            .sealed_vault
            .open_with_quorum_secret(q_sk, authorized_admin_pubkeys)?;
        unlocked_vault = Some(payload);
        layer2_inner_ok = true;
    } else if let Some(c_kek) = card_kek {
        let payload = bundle
            .sealed_vault
            .open_with_card_kek(c_kek, authorized_admin_pubkeys)?;
        unlocked_vault = Some(payload);
        layer2_inner_ok = true;
    }

    // Layer 3: Every CAS blob cipher hash + per-stream Merkle root verification
    let mut blob_map: HashMap<&str, &EncryptedCasBlob> = HashMap::with_capacity(bundle.blobs.len());
    for blob in &bundle.blobs {
        blob.verify_ciphertext_hash()?;
        blob_map.insert(blob.cipher_sha256.as_str(), blob);
    }

    let mut seen_streams: HashSet<&str> = HashSet::new();
    for stream in &bundle.streams {
        seen_streams.insert(stream.blind_stream_id.as_str());
        let expected_tip = bundle
            .manifest
            .stream_tips
            .get(&stream.blind_stream_id)
            .ok_or_else(|| {
                CryptoError::ManifestSignature(format!(
                    "快照流 {} 未在已签名总清单中声明",
                    stream.blind_stream_id
                ))
            })?;
        if expected_tip.hub_seq != stream.hub_seq
            || expected_tip.tip_event_hash != stream.tip_event_hash
        {
            return Err(CryptoError::ManifestSignature(format!(
                "快照流 {} 游标与总清单不符",
                stream.blind_stream_id
            )));
        }
        for h in &stream.blob_hashes {
            if !blob_map.contains_key(h.as_str()) {
                return Err(CryptoError::CipherHashMismatch(format!(
                    "流 {} 引用的加密块 {} 缺失",
                    stream.blind_stream_id, h
                )));
            }
        }
        let actual_root = compute_merkle_root(&stream.blob_hashes);
        if !ct_eq(
            actual_root.as_bytes(),
            expected_tip.state_merkle_root.as_bytes(),
        ) {
            return Err(CryptoError::CipherHashMismatch(format!(
                "流 {} Merkle Root 校验失败：期望 {}，实际 {}",
                stream.blind_stream_id, expected_tip.state_merkle_root, actual_root
            )));
        }
    }
    if seen_streams.len() != bundle.manifest.stream_tips.len() {
        return Err(CryptoError::ManifestSignature(
            "快照包含的流集合与总清单声明数量不一致".into(),
        ));
    }

    Ok((
        VerificationReport {
            layer1_manifest_ok: true,
            layer2_vault_outer_ok: true,
            layer2_vault_inner_admin_sig_ok: layer2_inner_ok,
            layer3_cas_merkle_ok: true,
            layer4_anti_rollback_ok: true,
            verified_blob_count: bundle.blobs.len(),
            verified_stream_count: bundle.streams.len(),
            team_epoch: bundle.manifest.team_epoch,
            vault_seq: bundle.manifest.vault_seq,
        },
        unlocked_vault,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{blind_stream_id, random_key_32};

    fn fake_vault_payload(team_id: &str, admin_dev_id: &str) -> HubVaultInnerPayload {
        HubVaultInnerPayload {
            v: 1,
            team_id: team_id.into(),
            team_epoch: 2,
            recovery_gen: 1,
            vault_seq: 1,
            feishu: HubFeishuVaultSecrets {
                app_id: "cli_fake_app_0001".into(),
                app_secret: Some("fake_feishu_secret_placeholder_01".into()),
                verification_token: Some("fake_verify_token_placeholder".into()),
                encrypt_key: Some("fake_encrypt_key_placeholder".into()),
                ws_enabled: true,
                brand: "feishu".into(),
            },
            hub_secret_key_b64: b64_encode(&[0x42u8; 32]),
            team_authority_recovery_sk_b64: b64_encode(&[0x24u8; 32]),
            prev_hub_signing_pubkey_b64: b64_encode(&[0x11u8; 32]),
            updated_by_user_id: "u_admin".into(),
            updated_by_device_id: admin_dev_id.into(),
            updated_at_ms: 1_798_124_400_000,
        }
    }

    #[test]
    fn three_tier_snapshot_envelope_isolation_and_four_layer_verify() {
        let team_id = "team_test_r0";
        let team_salt = random_key_32().unwrap();
        let admin_kp = DeviceKeyPair::generate().unwrap();
        let dev2_kp = DeviceKeyPair::generate().unwrap();
        let pm1_kp = DeviceKeyPair::generate().unwrap();
        let recovery_root_kp = DeviceKeyPair::generate().unwrap();

        let genesis_pk = admin_kp.signing_pubkey_b64();
        let tek = random_key_32().unwrap();
        let pek_priv = random_key_32().unwrap();

        // L1 public stream
        let s_public = blind_stream_id(&team_salt, "team:public");
        let b_public = EncryptedCasBlob::seal(
            &tek,
            s_public.as_bytes(),
            EncTier::Tek,
            br##"{"kb":"shared guide","capsule":"#H-1"}"##,
        )
        .unwrap();

        // L2 private stream (only Dev2 + recovery root have PEK!)
        let s_priv = blind_stream_id(&team_salt, "project:proj-priv");
        let b_priv = EncryptedCasBlob::seal(
            &pek_priv,
            s_priv.as_bytes(),
            EncTier::Pek,
            br#"{"project":"proj-priv","secret":"only dev2 can read"}"#,
        )
        .unwrap();

        // L3 SealedHubVault
        let vault_payload = fake_vault_payload(team_id, "dev_admin");
        let sealed_vault = SealedHubVault::seal(
            &vault_payload,
            &genesis_pk,
            &admin_kp,
            Some(&recovery_root_kp.kex_pubkey_b64()),
            None,
        )
        .unwrap();

        let mut stream_tips = BTreeMap::new();
        stream_tips.insert(
            s_public.clone(),
            StreamTip {
                hub_seq: 10,
                tip_event_hash: sha256_hex(b"tip-pub"),
                state_merkle_root: compute_merkle_root(&[b_public.cipher_sha256.clone()]),
            },
        );
        stream_tips.insert(
            s_priv.clone(),
            StreamTip {
                hub_seq: 12,
                tip_event_hash: sha256_hex(b"tip-priv"),
                state_merkle_root: compute_merkle_root(&[b_priv.cipher_sha256.clone()]),
            },
        );

        let manifest = SnapshotBundleManifest::sign_new(
            team_id.into(),
            genesis_pk.clone(),
            2,
            1,
            1,
            sealed_vault.cipher_sha256.clone(),
            stream_tips,
            1_798_124_400_500,
            "dev_admin".into(),
            |d, p| admin_kp.sign_domain(d, p),
        )
        .unwrap();

        let envelopes = vec![
            WrappedStreamKey::wrap(
                team_id,
                &s_public,
                EncTier::Tek,
                2,
                "device",
                "dev_pm1",
                &pm1_kp.kex_pubkey_b64(),
                &tek,
            )
            .unwrap(),
            WrappedStreamKey::wrap(
                team_id,
                &s_priv,
                EncTier::Pek,
                2,
                "device",
                "dev_dev2",
                &dev2_kp.kex_pubkey_b64(),
                &pek_priv,
            )
            .unwrap(),
            WrappedStreamKey::wrap(
                team_id,
                &s_priv,
                EncTier::Pek,
                2,
                "recovery_root",
                "recovery_root",
                &recovery_root_kp.kex_pubkey_b64(),
                &pek_priv,
            )
            .unwrap(),
        ];

        let bundle = FullSnapshotBundle {
            manifest,
            sealed_vault,
            key_directory: vec![
                KeyDirectoryEntry {
                    user_id: "u_admin".into(),
                    device_id: "dev_admin".into(),
                    role: "admin".into(),
                    signing_pubkey_b64: admin_kp.signing_pubkey_b64(),
                    kex_pubkey_b64: admin_kp.kex_pubkey_b64(),
                    added_epoch: 1,
                    revoked_epoch: None,
                },
                KeyDirectoryEntry {
                    user_id: "u_dev2".into(),
                    device_id: "dev_dev2".into(),
                    role: "member".into(),
                    signing_pubkey_b64: dev2_kp.signing_pubkey_b64(),
                    kex_pubkey_b64: dev2_kp.kex_pubkey_b64(),
                    added_epoch: 1,
                    revoked_epoch: None,
                },
                KeyDirectoryEntry {
                    user_id: "u_pm1".into(),
                    device_id: "dev_pm1".into(),
                    role: "member".into(),
                    signing_pubkey_b64: pm1_kp.signing_pubkey_b64(),
                    kex_pubkey_b64: pm1_kp.kex_pubkey_b64(),
                    added_epoch: 1,
                    revoked_epoch: None,
                },
            ],
            key_envelopes: envelopes,
            streams: vec![
                EncryptedStreamSnapshot {
                    blind_stream_id: s_public.clone(),
                    enc_tier: EncTier::Tek,
                    stream_epoch: 2,
                    hub_seq: 10,
                    tip_event_hash: sha256_hex(b"tip-pub"),
                    blob_hashes: vec![b_public.cipher_sha256.clone()],
                },
                EncryptedStreamSnapshot {
                    blind_stream_id: s_priv.clone(),
                    enc_tier: EncTier::Pek,
                    stream_epoch: 2,
                    hub_seq: 12,
                    tip_event_hash: sha256_hex(b"tip-priv"),
                    blob_hashes: vec![b_priv.cipher_sha256.clone()],
                },
            ],
            blobs: vec![b_public.clone(), b_priv.clone()],
        };

        let mut admin_pks = HashMap::new();
        admin_pks.insert("dev_admin".to_string(), admin_kp.signing_pubkey_b64());

        // 1) Normal member PM1 can verify bundle outer layers without unlocking L3 or L2
        let (rep_pm1, unlocked_pm1) =
            verify_snapshot_bundle(&bundle, &admin_pks, &admin_pks, 2, None, None).unwrap();
        assert!(rep_pm1.layer1_manifest_ok && rep_pm1.layer2_vault_outer_ok && rep_pm1.layer3_cas_merkle_ok);
        assert!(!rep_pm1.layer2_vault_inner_admin_sig_ok);
        assert!(unlocked_pm1.is_none());

        // PM1 can decrypt L1 public stream, CANNOT decrypt L2 private stream or L3 vault
        let pm1_tek = bundle.key_envelopes[0]
            .unwrap_with_device(team_id, &pm1_kp)
            .unwrap();
        assert!(b_public.open(&pm1_tek, s_public.as_bytes()).is_ok());
        assert!(bundle.key_envelopes[1].unwrap_with_device(team_id, &pm1_kp).is_err());
        assert!(b_priv.open(&pm1_tek, s_priv.as_bytes()).is_err());

        // Dev2 CAN decrypt L2 private stream
        let dev2_pek = bundle.key_envelopes[1]
            .unwrap_with_device(team_id, &dev2_kp)
            .unwrap();
        let priv_pt = b_priv.open(&dev2_pek, s_priv.as_bytes()).unwrap();
        assert!(String::from_utf8(priv_pt).unwrap().contains("only dev2 can read"));

        // 2) Quorum unlock opens L3 vault and verifies admin inner signature
        let recovery_sk = {
            let stored = recovery_root_kp.to_stored("root");
            b64_decode_32(&stored.kex_secret_b64).unwrap()
        };
        let (rep_full, unlocked) =
            verify_snapshot_bundle(&bundle, &admin_pks, &admin_pks, 2, Some(&recovery_sk), None)
                .unwrap();
        assert!(rep_full.layer2_vault_inner_admin_sig_ok);
        assert_eq!(unlocked.unwrap().feishu.app_id, "cli_fake_app_0001");

        // 3) Malicious Case 1: 1-byte tampered SealedHubVault
        let mut tampered_bundle = bundle.clone();
        let mut ct_bytes = b64_decode(&tampered_bundle.sealed_vault.ciphertext_b64).unwrap();
        ct_bytes[10] ^= 0xff;
        tampered_bundle.sealed_vault.ciphertext_b64 = b64_encode(&ct_bytes);
        let err1 = verify_snapshot_bundle(
            &tampered_bundle,
            &admin_pks,
            &admin_pks,
            2,
            Some(&recovery_sk),
            None,
        )
        .unwrap_err();
        assert_eq!(err1.code(), "ERR_TAMPERED_VAULT");

        // 4) Malicious Case 2: forged Feishu config vault WITHOUT valid admin inner signature
        let forged_vault = SealedHubVault::seal_with_explicit_inner_sig(
            &vault_payload,
            pm1_kp.sign_domain(VAULT_INNER_SIG_DOMAIN, b"forged"),
            &genesis_pk,
            Some(&recovery_root_kp.kex_pubkey_b64()),
            None,
        )
        .unwrap();
        let mut forged_bundle = bundle.clone();
        forged_bundle.manifest.sealed_vault_sha256 = forged_vault.cipher_sha256.clone();
        // Re-sign manifest with a hub/admin key to isolate Layer 2 check
        forged_bundle.manifest = SnapshotBundleManifest::sign_new(
            team_id.into(),
            genesis_pk.clone(),
            2,
            1,
            1,
            forged_vault.cipher_sha256.clone(),
            forged_bundle.manifest.stream_tips.clone(),
            1_798_124_400_500,
            "dev_admin".into(),
            |d, p| admin_kp.sign_domain(d, p),
        )
        .unwrap();
        forged_bundle.sealed_vault = forged_vault;
        let err2 = verify_snapshot_bundle(
            &forged_bundle,
            &admin_pks,
            &admin_pks,
            2,
            Some(&recovery_sk),
            None,
        )
        .unwrap_err();
        assert_eq!(err2.code(), "ERR_MISSING_ADMIN_VAULT_SIG");

        // 5) Malicious Case 3: epoch rollback (bundle epoch=2 < min_accepted_epoch=3)
        let err3 = verify_snapshot_bundle(&bundle, &admin_pks, &admin_pks, 3, None, None)
            .unwrap_err();
        assert_eq!(err3.code(), "ERR_EPOCH_ROLLBACK");
    }
}
