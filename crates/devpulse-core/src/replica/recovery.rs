//! 灾备恢复双通道（GF(2^8) Shamir M-of-N 门限分片 + 256-bit 恢复主口令卡 Argon2id）、
//! `TeamEpochCertificate` 纪元证书链、防回滚棘轮与管理员/成员离职轮换核销清单。

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::crypto::{
    CryptoError, DeviceKeyPair, Ed25519Key, KeyWrapEnvelope, argon2id_derive_32, b64_decode,
    b64_decode_32, b64_encode, canonical_json_serialize, ct_eq, hkdf_derive_32, random_bytes,
    random_key_32, sha256_bytes, sha256_hex, unwrap_key_with_device, verify_ed25519_domain,
    wrap_key_for_x25519, xchacha_decrypt, xchacha_encrypt,
};

pub const EPOCH_CERT_SIG_DOMAIN: &[u8] = b"devpulse-epoch-cert-v1\0";
pub const REBIND_INVITE_SIG_DOMAIN: &[u8] = b"devpulse-rebind-invite-v1\0";
pub const REVOCATION_RECEIPT_DOMAIN: &[u8] = b"devpulse-revocation-receipt-v1\0";
pub const CUSTODIAN_SHARE_AAD_PREFIX: &[u8] = b"devpulse-custodian-share-v1\0";

/// 生产环境恢复主口令强制 Argon2id 内存硬化下限：256 MiB (262144 KiB), t=4, p=4。
pub const ARGON2_PROD_M_KIB: u32 = 256 * 1024;
pub const ARGON2_PROD_T_COST: u32 = 4;
pub const ARGON2_PROD_P_COST: u32 = 4;

const RECOVERY_CARD_PREFIX: &str = "dp-recovery-v1";
const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// 按团队规模推荐的默认 Shamir 法定人数 `(M, N)`（<=5 人 `2-of-3`，>=6 人 `3-of-5`）。
pub fn default_quorum_for_team_size(member_count: usize) -> (u8, u8) {
    if member_count <= 5 {
        (2, 3)
    } else {
        (3, 5)
    }
}

/// 由 32 字节真随机 `RecoveryMasterSeed` 派生的灾备根密钥组（仅在内存短暂存在，用毕 `zeroize`）。
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct RecoveryRootKeys {
    master_seed: [u8; 32],
    authority_signing_seed: [u8; 32],
    recovery_wrap_secret: [u8; 32],
}

impl fmt::Debug for RecoveryRootKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecoveryRootKeys")
            .field("authority_pubkey_b64", &self.authority_pubkey_b64())
            .field("recovery_wrap_pubkey_b64", &self.recovery_wrap_pubkey_b64())
            .field("secrets", &"[REDACTED]")
            .finish()
    }
}

impl RecoveryRootKeys {
    pub fn generate() -> Result<Self, CryptoError> {
        let seed = random_key_32()?;
        Self::from_master_seed(seed)
    }

    pub fn from_master_seed(master_seed: [u8; 32]) -> Result<Self, CryptoError> {
        let authority_signing_seed = hkdf_derive_32(
            &master_seed,
            b"devpulse-recovery-root-v1",
            b"team_authority_recovery_sk",
        )?;
        let recovery_wrap_secret = hkdf_derive_32(
            &master_seed,
            b"devpulse-recovery-root-v1",
            b"team_recovery_wrap_x25519_sk",
        )?;
        Ok(Self {
            master_seed,
            authority_signing_seed,
            recovery_wrap_secret,
        })
    }

    pub fn master_seed(&self) -> &[u8; 32] {
        &self.master_seed
    }

    pub fn authority_signing_key(&self) -> Ed25519Key {
        Ed25519Key::from_seed(self.authority_signing_seed)
    }

    pub fn authority_pubkey_b64(&self) -> String {
        self.authority_signing_key().pubkey_b64()
    }

    pub fn recovery_wrap_secret(&self) -> &[u8; 32] {
        &self.recovery_wrap_secret
    }

    pub fn recovery_wrap_pubkey_bytes(&self) -> [u8; 32] {
        let sk = StaticSecret::from(self.recovery_wrap_secret);
        X25519PublicKey::from(&sk).to_bytes()
    }

    pub fn recovery_wrap_pubkey_b64(&self) -> String {
        b64_encode(&self.recovery_wrap_pubkey_bytes())
    }
}

// ============================================================================
// GF(2^8) Shamir M-of-N Secret Sharing (AES polynomial 0x11b)
// ============================================================================

/// GF(2^8) 乘法（AES 不可约多项式 x^8 + x^4 + x^3 + x + 1 = 0x11b，常量时间循环）。
fn gf256_mul(mut a: u8, mut b: u8) -> u8 {
    let mut p: u8 = 0;
    for _ in 0..8 {
        let mask = 0u8.wrapping_sub(b & 1);
        p ^= a & mask;
        let hi = 0u8.wrapping_sub((a >> 7) & 1);
        a = (a << 1) ^ (0x1b & hi);
        b >>= 1;
    }
    p
}

/// GF(2^8) 幂运算（平方-乘，供求逆 `a^254`）。
fn gf256_pow(mut base: u8, mut exp: u8) -> u8 {
    let mut res: u8 = 1;
    while exp > 0 {
        if exp & 1 == 1 {
            res = gf256_mul(res, base);
        }
        base = gf256_mul(base, base);
        exp >>= 1;
    }
    res
}

fn gf256_inv(a: u8) -> Result<u8, CryptoError> {
    if a == 0 {
        return Err(CryptoError::InvalidShare("GF(2^8) 零元不可求逆".into()));
    }
    Ok(gf256_pow(a, 254))
}

/// 单份 Shamir 恢复分片（仅在内存或 OS Keychain 加密保管）。
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct ShamirShare {
    pub v: u8,
    pub team_id: String,
    pub recovery_gen: u64,
    pub threshold_m: u8,
    pub total_n: u8,
    /// `1..=total_n`（非零 x 坐标）
    pub share_index: u8,
    pub share_data_b64: String,
}

impl fmt::Debug for ShamirShare {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShamirShare")
            .field("v", &self.v)
            .field("team_id", &self.team_id)
            .field("recovery_gen", &self.recovery_gen)
            .field("threshold_m", &self.threshold_m)
            .field("total_n", &self.total_n)
            .field("share_index", &self.share_index)
            .field("share_data_b64", &"[REDACTED]")
            .finish()
    }
}

/// 将 32 字节秘密拆分为 `N` 份 GF(2^8) Shamir 分片，任意 `M` 份可重构，少于 `M` 份信息论泄露 0 bit。
pub fn split_secret_shamir(
    secret: &[u8; 32],
    team_id: &str,
    recovery_gen: u64,
    threshold_m: u8,
    total_n: u8,
) -> Result<Vec<ShamirShare>, CryptoError> {
    if threshold_m < 2 || total_n < threshold_m {
        return Err(CryptoError::InvalidShare(format!(
            "非法门限参数：M={threshold_m}, N={total_n}（要求 2 <= M <= N <= 255）"
        )));
    }
    // 为每个字节位置构造 M-1 次随机多项式 f_j(x) = secret[j] + c_1*x + ... + c_{M-1}*x^{M-1}
    let degree = (threshold_m - 1) as usize;
    let mut coeffs = vec![vec![0u8; degree]; 32];
    for poly in &mut coeffs {
        getrandom::fill(poly).map_err(|e| CryptoError::Rng(e.to_string()))?;
    }

    let mut shares = Vec::with_capacity(total_n as usize);
    for x in 1..=total_n {
        let mut y = [0u8; 32];
        for (byte_idx, y_byte) in y.iter_mut().enumerate() {
            // Horner 求值
            let mut acc = 0u8;
            for &c in coeffs[byte_idx].iter().rev() {
                acc = gf256_mul(acc, x) ^ c;
            }
            acc = gf256_mul(acc, x) ^ secret[byte_idx];
            *y_byte = acc;
        }
        shares.push(ShamirShare {
            v: 1,
            team_id: team_id.to_string(),
            recovery_gen,
            threshold_m,
            total_n,
            share_index: x,
            share_data_b64: b64_encode(&y),
        });
        y.zeroize();
    }
    for poly in &mut coeffs {
        poly.zeroize();
    }
    Ok(shares)
}

/// 从 `>= M` 份 Shamir 分片经拉格朗日插值重构 32 字节原始秘密。
pub fn combine_secret_shamir(shares: &[ShamirShare]) -> Result<[u8; 32], CryptoError> {
    let Some(first) = shares.first() else {
        return Err(CryptoError::InsufficientShares { needed: 2, got: 0 });
    };
    if first.v != 1 || first.threshold_m < 2 || first.total_n < first.threshold_m {
        return Err(CryptoError::InvalidShare("分片头参数无效".into()));
    }
    let needed = first.threshold_m;
    if shares.len() < needed as usize {
        return Err(CryptoError::InsufficientShares {
            needed,
            got: shares.len(),
        });
    }

    let mut seen_x = HashSet::new();
    let mut points: Vec<(u8, [u8; 32])> = Vec::with_capacity(needed as usize);
    for s in shares.iter().take(needed as usize) {
        if s.v != first.v
            || s.team_id != first.team_id
            || s.recovery_gen != first.recovery_gen
            || s.threshold_m != first.threshold_m
            || s.total_n != first.total_n
        {
            return Err(CryptoError::InvalidShare(
                "分片元数据（team_id / recovery_gen / threshold）不一致".into(),
            ));
        }
        if s.share_index == 0 || s.share_index > s.total_n || !seen_x.insert(s.share_index) {
            return Err(CryptoError::InvalidShare(format!(
                "分片索引无效或重复：{}",
                s.share_index
            )));
        }
        let y = b64_decode_32(&s.share_data_b64)
            .map_err(|_| CryptoError::InvalidShare("分片数据不是 32 字节".into()))?;
        points.push((s.share_index, y));
    }

    // 在 x = 0 处做拉格朗日插值：L_i(0) = Π_{j!=i} x_j / (x_j ^ x_i)
    let mut secret = [0u8; 32];
    for (i, &(xi, ref yi)) in points.iter().enumerate() {
        let mut basis = 1u8;
        for (j, &(xj, _)) in points.iter().enumerate() {
            if i == j {
                continue;
            }
            let num = xj;
            let den = xj ^ xi;
            let inv = gf256_inv(den)?;
            basis = gf256_mul(basis, gf256_mul(num, inv));
        }
        for (b, &y_byte) in yi.iter().enumerate() {
            secret[b] ^= gf256_mul(y_byte, basis);
        }
    }
    for (_, y) in &mut points {
        y.zeroize();
    }
    Ok(secret)
}

/// 端到端加密后托管给指定骨干/管理员设备钥匙串的 Shamir 分片信封。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WrappedCustodianShare {
    pub team_id: String,
    pub recovery_gen: u64,
    pub custodian_user_id: String,
    pub custodian_device_id: String,
    pub share_index: u8,
    pub threshold_m: u8,
    pub total_n: u8,
    pub key_envelope: KeyWrapEnvelope,
    pub share_ciphertext_b64: String,
}

fn custodian_share_aad(team_id: &str, recovery_gen: u64, device_id: &str, idx: u8) -> Vec<u8> {
    let mut aad = Vec::new();
    aad.extend_from_slice(CUSTODIAN_SHARE_AAD_PREFIX);
    aad.extend_from_slice(team_id.as_bytes());
    aad.push(0);
    aad.extend_from_slice(&recovery_gen.to_be_bytes());
    aad.extend_from_slice(device_id.as_bytes());
    aad.push(idx);
    aad
}

/// 使用托管人设备 X25519 公钥端到端加密一份 Shamir 分片。
pub fn wrap_share_for_custodian(
    share: &ShamirShare,
    custodian_user_id: &str,
    custodian_device_id: &str,
    custodian_kex_pubkey_b64: &str,
) -> Result<WrappedCustodianShare, CryptoError> {
    let aad = custodian_share_aad(
        &share.team_id,
        share.recovery_gen,
        custodian_device_id,
        share.share_index,
    );
    let mut ephemeral_dek = random_key_32()?;
    let key_envelope = wrap_key_for_x25519(custodian_kex_pubkey_b64, &aad, &ephemeral_dek)?;
    let mut pt = serde_json::to_vec(share)
        .map_err(|e| CryptoError::InvalidFormat(format!("编码分片失败：{e}")))?;
    let ct = xchacha_encrypt(&ephemeral_dek, &aad, &pt)?;
    pt.zeroize();
    ephemeral_dek.zeroize();
    Ok(WrappedCustodianShare {
        team_id: share.team_id.clone(),
        recovery_gen: share.recovery_gen,
        custodian_user_id: custodian_user_id.to_string(),
        custodian_device_id: custodian_device_id.to_string(),
        share_index: share.share_index,
        threshold_m: share.threshold_m,
        total_n: share.total_n,
        key_envelope,
        share_ciphertext_b64: b64_encode(&ct),
    })
}

/// 托管人在灾备批准时用本机设备密钥解封其 Shamir 分片。
pub fn unwrap_share_for_custodian(
    wrapped: &WrappedCustodianShare,
    custodian_device_kp: &DeviceKeyPair,
) -> Result<ShamirShare, CryptoError> {
    let aad = custodian_share_aad(
        &wrapped.team_id,
        wrapped.recovery_gen,
        &wrapped.custodian_device_id,
        wrapped.share_index,
    );
    let mut dek = unwrap_key_with_device(custodian_device_kp, &aad, &wrapped.key_envelope)?;
    let ct = b64_decode(&wrapped.share_ciphertext_b64)?;
    let mut pt = xchacha_decrypt(&dek, &aad, &ct)?;
    dek.zeroize();
    let share: ShamirShare = serde_json::from_slice(&pt)
        .map_err(|e| CryptoError::InvalidShare(format!("解码分片失败：{e}")))?;
    pt.zeroize();
    if share.team_id != wrapped.team_id
        || share.recovery_gen != wrapped.recovery_gen
        || share.share_index != wrapped.share_index
    {
        return Err(CryptoError::InvalidShare("托管分片内容与元数据不匹配".into()));
    }
    Ok(share)
}

// ============================================================================
// 256-bit Recovery Master Passphrase Card + Argon2id Anti-Brute-Force Gate
// ============================================================================

fn base32_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity((data.len() * 8).div_ceil(5));
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for &b in data {
        acc = (acc << 8) | (b as u32);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((acc >> bits) & 0x1f) as usize;
            out.push(BASE32_ALPHABET[idx] as char);
        }
    }
    if bits > 0 {
        let idx = ((acc << (5 - bits)) & 0x1f) as usize;
        out.push(BASE32_ALPHABET[idx] as char);
    }
    out
}

fn base32_decode(input: &str) -> Result<Vec<u8>, CryptoError> {
    let mut out = Vec::with_capacity(input.len() * 5 / 8);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for ch in input.bytes() {
        let val = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'2'..=b'7' => 26 + (ch - b'2'),
            _ => {
                return Err(CryptoError::WeakPassphraseRejected(
                    "恢复主口令包含非法 Base32 字符".into(),
                ));
            }
        };
        acc = (acc << 5) | (val as u32);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

/// 256-bit 高熵恢复主口令救援卡（`dp-recovery-v1:<team_short>:g<gen>:<grouped-base32>`）。
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct RecoveryMasterCard {
    pub team_short: String,
    pub recovery_gen: u64,
    entropy_bytes: [u8; 32],
    formatted: String,
}

impl fmt::Debug for RecoveryMasterCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecoveryMasterCard")
            .field("team_short", &self.team_short)
            .field("recovery_gen", &self.recovery_gen)
            .field("formatted", &"[REDACTED]")
            .finish()
    }
}

impl RecoveryMasterCard {
    /// 由 CSPRNG 生成 256-bit 恢复主口令救援卡（32B 随机熵 + 2B SHA-256 校验码，Base32 分组）。
    pub fn generate(team_id: &str, recovery_gen: u64) -> Result<Self, CryptoError> {
        let entropy = random_bytes::<32>()?;
        Self::from_entropy(team_id, recovery_gen, entropy)
    }

    pub fn from_entropy(
        team_id: &str,
        recovery_gen: u64,
        entropy: [u8; 32],
    ) -> Result<Self, CryptoError> {
        let short = team_short_tag(team_id);
        let checksum = card_checksum(&short, recovery_gen, &entropy);
        let mut raw = [0u8; 34];
        raw[..32].copy_from_slice(&entropy);
        raw[32..34].copy_from_slice(&checksum);
        let b32 = base32_encode(&raw);
        raw.zeroize();
        // 每 5 字符用 `-` 分组，可读性强
        let grouped = b32
            .as_bytes()
            .chunks(5)
            .map(|c| std::str::from_utf8(c).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("-");
        let formatted = format!("{RECOVERY_CARD_PREFIX}:{short}:g{recovery_gen}:{grouped}");
        Ok(Self {
            team_short: short,
            recovery_gen,
            entropy_bytes: entropy,
            formatted,
        })
    }

    pub fn formatted(&self) -> &str {
        &self.formatted
    }

    pub fn entropy_bytes(&self) -> &[u8; 32] {
        &self.entropy_bytes
    }

    /// 强门禁校验：拒绝任何低熵自编口令（如 `Team@2026`）、格式错误或校验码不匹配的输入。
    pub fn parse_and_validate(card: &str) -> Result<Self, CryptoError> {
        let trimmed = card.trim();
        let parts: Vec<&str> = trimmed.split(':').collect();
        if parts.len() != 4 || parts[0] != RECOVERY_CARD_PREFIX {
            return Err(CryptoError::WeakPassphraseRejected(
                "仅接受系统 CSPRNG 生成的 256-bit 恢复主口令卡（dp-recovery-v1:...），严禁使用低熵自定义密码单独加密 Vault".into(),
            ));
        }
        let team_short = parts[1].to_string();
        if team_short.is_empty() || team_short.len() > 24 {
            return Err(CryptoError::WeakPassphraseRejected("无效的团队短标识".into()));
        }
        let gen_str = parts[2]
            .strip_prefix('g')
            .ok_or_else(|| CryptoError::WeakPassphraseRejected("缺少代数前缀 g<N>".into()))?;
        let recovery_gen: u64 = gen_str
            .parse()
            .map_err(|_| CryptoError::WeakPassphraseRejected("恢复代数格式无效".into()))?;
        let cleaned: String = parts[3]
            .chars()
            .filter(|c| *c != '-' && !c.is_whitespace())
            .map(|c| c.to_ascii_uppercase())
            .collect();
        // 34 字节 Base32 精确为 55 字符
        if cleaned.len() != 55 {
            return Err(CryptoError::WeakPassphraseRejected(format!(
                "恢复主口令熵长度不足：期望 256-bit（55 位含校验 Base32），实际 {} 位",
                cleaned.len()
            )));
        }
        let decoded = base32_decode(&cleaned)?;
        if decoded.len() != 34 {
            return Err(CryptoError::WeakPassphraseRejected(
                "恢复主口令解码字节数不足 256-bit".into(),
            ));
        }
        let mut entropy = [0u8; 32];
        entropy.copy_from_slice(&decoded[..32]);
        // 拒绝明显退化的全相同字节
        if entropy.iter().all(|&b| b == entropy[0]) {
            return Err(CryptoError::WeakPassphraseRejected(
                "检测到零熵退化密钥".into(),
            ));
        }
        let expected = card_checksum(&team_short, recovery_gen, &entropy);
        if !ct_eq(&decoded[32..34], &expected) {
            return Err(CryptoError::WeakPassphraseRejected(
                "恢复主口令校验码不匹配（请核对抄录字符）".into(),
            ));
        }
        Ok(Self {
            team_short,
            recovery_gen,
            entropy_bytes: entropy,
            formatted: trimmed.to_string(),
        })
    }

    /// 生产环境派生 KEK：强制 `Argon2id(memory >= 256 MiB, t >= 4, p >= 4)`。
    pub fn derive_kek_prod(&self, salt: &[u8; 32]) -> Result<[u8; 32], CryptoError> {
        derive_recovery_card_kek(
            &self.formatted,
            salt,
            ARGON2_PROD_M_KIB,
            ARGON2_PROD_T_COST,
            ARGON2_PROD_P_COST,
        )
    }
}

fn team_short_tag(team_id: &str) -> String {
    let clean: String = team_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(6)
        .collect::<String>()
        .to_ascii_lowercase();
    if clean.is_empty() {
        "tm0000".into()
    } else {
        format!("tm_{clean}")
    }
}

fn card_checksum(team_short: &str, recovery_gen: u64, entropy: &[u8; 32]) -> [u8; 2] {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"devpulse-recovery-card-chk-v1\0");
    buf.extend_from_slice(team_short.as_bytes());
    buf.push(0);
    buf.extend_from_slice(&recovery_gen.to_be_bytes());
    buf.extend_from_slice(entropy);
    let h = sha256_bytes(&buf);
    [h[0], h[1]]
}

/// 生产门禁：强校验恢复主口令格式 + 强制 Argon2id 内存 `>= 256 MiB`。
pub fn derive_recovery_card_kek(
    card_str: &str,
    salt: &[u8; 32],
    m_kib: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<[u8; 32], CryptoError> {
    let parsed = RecoveryMasterCard::parse_and_validate(card_str)?;
    if m_kib < ARGON2_PROD_M_KIB || t_cost < 2 || p_cost < 1 {
        return Err(CryptoError::WeakPassphraseRejected(format!(
            "Argon2id 内存参数过低（m_kib={m_kib} < 262144 KiB），已拒绝"
        )));
    }
    argon2id_derive_32(parsed.formatted().as_bytes(), salt, m_kib, t_cost, p_cost)
}

/// 仅供低内存快速自动化测试（仍严格校验 256-bit 恢复主口令卡格式，绝不接受低熵弱口令）。
pub fn derive_recovery_card_kek_unchecked_cost(
    card_str: &str,
    salt: &[u8; 32],
    m_kib: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<[u8; 32], CryptoError> {
    let parsed = RecoveryMasterCard::parse_and_validate(card_str)?;
    argon2id_derive_32(parsed.formatted().as_bytes(), salt, m_kib, t_cost, p_cost)
}

// ============================================================================
// TeamEpochCertificate 纪元证书链、防回滚与重绑口令
// ============================================================================

#[derive(Serialize)]
struct UnsignedEpochCert<'a> {
    v: u8,
    team_id: &'a str,
    team_genesis_pubkey_b64: &'a str,
    epoch: u64,
    prev_epoch_cert_hash: &'a str,
    hub_instance_id: &'a str,
    hub_instance_pubkey_b64: &'a str,
    revoked_device_ids: &'a [String],
    recovery_gen: u64,
    issued_at_ms: i64,
    issuer_kind: &'a str,
    issuer_id: &'a str,
}

/// 纪元证书：从创世公钥逐级签发授权新 Hub 实例签名子钥、推进纪元与宣告设备吊销。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TeamEpochCertificate {
    pub v: u8,
    pub team_id: String,
    pub team_genesis_pubkey_b64: String,
    pub epoch: u64,
    pub prev_epoch_cert_hash: String,
    pub hub_instance_id: String,
    pub hub_instance_pubkey_b64: String,
    pub revoked_device_ids: Vec<String>,
    pub recovery_gen: u64,
    pub issued_at_ms: i64,
    /// `"genesis"` | `"admin"` | `"recovery_authority"`
    pub issuer_kind: String,
    pub issuer_id: String,
    pub cert_hash: String,
    pub sig: String,
}

impl TeamEpochCertificate {
    #[allow(clippy::too_many_arguments)]
    pub fn issue(
        team_id: String,
        team_genesis_pubkey_b64: String,
        epoch: u64,
        prev_epoch_cert_hash: String,
        hub_instance_id: String,
        hub_instance_pubkey_b64: String,
        mut revoked_device_ids: Vec<String>,
        recovery_gen: u64,
        issued_at_ms: i64,
        issuer_kind: &str,
        issuer_id: String,
        signer: impl FnOnce(&[u8], &[u8]) -> String,
    ) -> Result<Self, CryptoError> {
        revoked_device_ids.sort();
        revoked_device_ids.dedup();
        let unsigned = UnsignedEpochCert {
            v: 1,
            team_id: &team_id,
            team_genesis_pubkey_b64: &team_genesis_pubkey_b64,
            epoch,
            prev_epoch_cert_hash: &prev_epoch_cert_hash,
            hub_instance_id: &hub_instance_id,
            hub_instance_pubkey_b64: &hub_instance_pubkey_b64,
            revoked_device_ids: &revoked_device_ids,
            recovery_gen,
            issued_at_ms,
            issuer_kind,
            issuer_id: &issuer_id,
        };
        let jcs = canonical_json_serialize(&unsigned)?;
        let cert_hash = sha256_hex(jcs.as_bytes());
        let sig = signer(EPOCH_CERT_SIG_DOMAIN, cert_hash.as_bytes());
        Ok(Self {
            v: 1,
            team_id,
            team_genesis_pubkey_b64,
            epoch,
            prev_epoch_cert_hash,
            hub_instance_id,
            hub_instance_pubkey_b64,
            revoked_device_ids,
            recovery_gen,
            issued_at_ms,
            issuer_kind: issuer_kind.to_string(),
            issuer_id,
            cert_hash,
            sig,
        })
    }

    pub fn verify_with_pubkey(&self, expected_signer_pubkey_b64: &str) -> Result<(), CryptoError> {
        let unsigned = UnsignedEpochCert {
            v: self.v,
            team_id: &self.team_id,
            team_genesis_pubkey_b64: &self.team_genesis_pubkey_b64,
            epoch: self.epoch,
            prev_epoch_cert_hash: &self.prev_epoch_cert_hash,
            hub_instance_id: &self.hub_instance_id,
            hub_instance_pubkey_b64: &self.hub_instance_pubkey_b64,
            revoked_device_ids: &self.revoked_device_ids,
            recovery_gen: self.recovery_gen,
            issued_at_ms: self.issued_at_ms,
            issuer_kind: &self.issuer_kind,
            issuer_id: &self.issuer_id,
        };
        let jcs = canonical_json_serialize(&unsigned)?;
        let actual_hash = sha256_hex(jcs.as_bytes());
        if !ct_eq(actual_hash.as_bytes(), self.cert_hash.as_bytes()) {
            return Err(CryptoError::CertChain("纪元证书哈希不匹配".into()));
        }
        verify_ed25519_domain(
            expected_signer_pubkey_b64,
            EPOCH_CERT_SIG_DOMAIN,
            self.cert_hash.as_bytes(),
            &self.sig,
        )
        .map_err(|e| CryptoError::CertChain(format!("纪元 {} 证书验签失败：{e}", self.epoch)))
    }
}

/// 校验从 `Epoch 1` 到最新纪元的完整证书链，并检查 `min_accepted_epoch` 防回滚棘轮。
pub fn verify_epoch_cert_chain<'a>(
    team_id: &str,
    team_genesis_pubkey_b64: &str,
    certs: &'a [TeamEpochCertificate],
    authorized_admin_pubkeys: &HashMap<String, String>,
    min_accepted_epoch: u64,
) -> Result<&'a TeamEpochCertificate, CryptoError> {
    if certs.is_empty() {
        return Err(CryptoError::CertChain("纪元证书链为空".into()));
    }
    let mut prev_hash = String::new();
    let mut prev_epoch = 0u64;
    for (idx, cert) in certs.iter().enumerate() {
        if cert.team_id != team_id || cert.team_genesis_pubkey_b64 != team_genesis_pubkey_b64 {
            return Err(CryptoError::CertChain(
                "证书链包含跨团队或跨创世公钥条目".into(),
            ));
        }
        if idx == 0 {
            if cert.epoch != 1 {
                return Err(CryptoError::CertChain(format!(
                    "首个纪元证书必须为 epoch 1，实际为 {}",
                    cert.epoch
                )));
            }
        } else {
            if cert.epoch != prev_epoch + 1 {
                return Err(CryptoError::CertChain(format!(
                    "纪元证书不连续：{} -> {}",
                    prev_epoch, cert.epoch
                )));
            }
            if cert.prev_epoch_cert_hash != prev_hash {
                return Err(CryptoError::CertChain(format!(
                    "纪元 {} 的 prev_epoch_cert_hash 断裂",
                    cert.epoch
                )));
            }
        }
        let signer_pk = match cert.issuer_kind.as_str() {
            "genesis" | "recovery_authority" => team_genesis_pubkey_b64,
            "admin" => authorized_admin_pubkeys
                .get(&cert.issuer_id)
                .map(String::as_str)
                .ok_or_else(|| {
                    CryptoError::CertChain(format!(
                        "签发者管理员设备 {} 不在授权名册中",
                        cert.issuer_id
                    ))
                })?,
            other => {
                return Err(CryptoError::CertChain(format!("未知签发者类型：{other}")));
            }
        };
        cert.verify_with_pubkey(signer_pk)?;
        prev_hash = cert.cert_hash.clone();
        prev_epoch = cert.epoch;
    }
    let latest = certs.last().unwrap();
    if latest.epoch < min_accepted_epoch {
        return Err(CryptoError::EpochRollback {
            got: latest.epoch,
            min_accepted: min_accepted_epoch,
        });
    }
    Ok(latest)
}

/// 带签名的重绑口令（`dp-rebind://...`），防钓鱼与防回滚。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RebindInvite {
    pub v: u8,
    pub team_id: String,
    pub new_hub_url: String,
    pub epoch_cert: TeamEpochCertificate,
    pub sig: String,
}

#[derive(Serialize)]
struct UnsignedRebind<'a> {
    v: u8,
    team_id: &'a str,
    new_hub_url: &'a str,
    epoch_cert_hash: &'a str,
}

impl RebindInvite {
    pub fn issue(
        new_hub_url: String,
        epoch_cert: TeamEpochCertificate,
        hub_instance_key: &Ed25519Key,
    ) -> Result<Self, CryptoError> {
        let unsigned = UnsignedRebind {
            v: 1,
            team_id: &epoch_cert.team_id,
            new_hub_url: &new_hub_url,
            epoch_cert_hash: &epoch_cert.cert_hash,
        };
        let jcs = canonical_json_serialize(&unsigned)?;
        let sig = hub_instance_key.sign_domain(REBIND_INVITE_SIG_DOMAIN, jcs.as_bytes());
        Ok(Self {
            v: 1,
            team_id: epoch_cert.team_id.clone(),
            new_hub_url,
            epoch_cert,
            sig,
        })
    }

    pub fn to_uri(&self) -> Result<String, CryptoError> {
        let json = serde_json::to_vec(self)
            .map_err(|e| CryptoError::InvalidFormat(format!("编码重绑口令失败：{e}")))?;
        Ok(format!("dp-rebind://{}", b64_encode(&json)))
    }

    pub fn from_uri_and_verify(
        uri: &str,
        expected_team_id: &str,
        team_genesis_pubkey_b64: &str,
        min_accepted_epoch: u64,
    ) -> Result<Self, CryptoError> {
        let encoded = uri
            .trim()
            .strip_prefix("dp-rebind://")
            .ok_or_else(|| CryptoError::InvalidFormat("无效的 dp-rebind:// 前缀".into()))?;
        let raw = b64_decode(encoded)?;
        let invite: Self = serde_json::from_slice(&raw)
            .map_err(|e| CryptoError::InvalidFormat(format!("解析重绑口令失败：{e}")))?;
        if invite.team_id != expected_team_id || invite.epoch_cert.team_id != expected_team_id {
            return Err(CryptoError::InvalidSignature("重绑口令 team_id 不匹配".into()));
        }
        if invite.epoch_cert.epoch < min_accepted_epoch {
            return Err(CryptoError::EpochRollback {
                got: invite.epoch_cert.epoch,
                min_accepted: min_accepted_epoch,
            });
        }
        // 确认新 Hub 实例公钥由创世权威根签发
        invite.epoch_cert.verify_with_pubkey(team_genesis_pubkey_b64)?;
        let unsigned = UnsignedRebind {
            v: invite.v,
            team_id: &invite.team_id,
            new_hub_url: &invite.new_hub_url,
            epoch_cert_hash: &invite.epoch_cert.cert_hash,
        };
        let jcs = canonical_json_serialize(&unsigned)?;
        verify_ed25519_domain(
            &invite.epoch_cert.hub_instance_pubkey_b64,
            REBIND_INVITE_SIG_DOMAIN,
            jcs.as_bytes(),
            &invite.sig,
        )?;
        Ok(invite)
    }
}

/// 管理员签发的成员离职吊销回执（联网端验签后立即执行钥匙串清空 + 本地副本密码学粉碎）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RevocationReceipt {
    pub v: u8,
    pub team_id: String,
    pub revoked_user_id: String,
    pub revoked_device_ids: Vec<String>,
    pub new_epoch: u64,
    pub issued_at_ms: i64,
    pub admin_device_id: String,
    pub sig: String,
}

#[derive(Serialize)]
struct UnsignedRevocation<'a> {
    v: u8,
    team_id: &'a str,
    revoked_user_id: &'a str,
    revoked_device_ids: &'a [String],
    new_epoch: u64,
    issued_at_ms: i64,
    admin_device_id: &'a str,
}

impl RevocationReceipt {
    pub fn issue(
        team_id: String,
        revoked_user_id: String,
        mut revoked_device_ids: Vec<String>,
        new_epoch: u64,
        issued_at_ms: i64,
        admin_device_id: String,
        admin_kp: &DeviceKeyPair,
    ) -> Result<Self, CryptoError> {
        revoked_device_ids.sort();
        revoked_device_ids.dedup();
        let unsigned = UnsignedRevocation {
            v: 1,
            team_id: &team_id,
            revoked_user_id: &revoked_user_id,
            revoked_device_ids: &revoked_device_ids,
            new_epoch,
            issued_at_ms,
            admin_device_id: &admin_device_id,
        };
        let jcs = canonical_json_serialize(&unsigned)?;
        let sig = admin_kp.sign_domain(REVOCATION_RECEIPT_DOMAIN, jcs.as_bytes());
        Ok(Self {
            v: 1,
            team_id,
            revoked_user_id,
            revoked_device_ids,
            new_epoch,
            issued_at_ms,
            admin_device_id,
            sig,
        })
    }

    pub fn verify(&self, admin_pubkey_b64: &str) -> Result<(), CryptoError> {
        let unsigned = UnsignedRevocation {
            v: self.v,
            team_id: &self.team_id,
            revoked_user_id: &self.revoked_user_id,
            revoked_device_ids: &self.revoked_device_ids,
            new_epoch: self.new_epoch,
            issued_at_ms: self.issued_at_ms,
            admin_device_id: &self.admin_device_id,
        };
        let jcs = canonical_json_serialize(&unsigned)?;
        verify_ed25519_domain(
            admin_pubkey_b64,
            REVOCATION_RECEIPT_DOMAIN,
            jcs.as_bytes(),
            &self.sig,
        )
    }
}

/// 管理员/持片骨干离职核销清单（确保旧快照内飞书密钥与旧 Hub 签名密钥彻底作废）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OffboardingChecklist {
    pub offboarded_user_id: String,
    pub was_admin_or_custodian: bool,
    pub epoch_bumped_to: u64,
    pub recovery_gen_bumped_to: Option<u64>,
    pub require_feishu_secret_reset: bool,
    pub feishu_secret_reset_confirmed: bool,
    pub old_hub_signing_key_retired: bool,
    pub guidance: Vec<String>,
}

impl OffboardingChecklist {
    pub fn is_complete(&self) -> bool {
        if !self.was_admin_or_custodian {
            return true;
        }
        self.recovery_gen_bumped_to.is_some()
            && self.old_hub_signing_key_retired
            && (!self.require_feishu_secret_reset || self.feishu_secret_reset_confirmed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replica::{HubFeishuVaultSecrets, HubVaultInnerPayload, SealedHubVault};

    #[test]
    fn shamir_2_of_3_and_3_of_5_roundtrip_and_threshold_gate() {
        assert_eq!(default_quorum_for_team_size(4), (2, 3));
        assert_eq!(default_quorum_for_team_size(6), (3, 5));

        let secret = random_key_32().unwrap();
        let shares = split_secret_shamir(&secret, "tm_shamir", 1, 2, 3).unwrap();
        assert_eq!(shares.len(), 3);

        // Any 2-of-3 reconstructs exact secret
        assert_eq!(combine_secret_shamir(&[shares[0].clone(), shares[1].clone()]).unwrap(), secret);
        assert_eq!(combine_secret_shamir(&[shares[0].clone(), shares[2].clone()]).unwrap(), secret);
        assert_eq!(combine_secret_shamir(&[shares[1].clone(), shares[2].clone()]).unwrap(), secret);

        // 1 share < M=2 rejected with exact error code
        let err = combine_secret_shamir(&[shares[0].clone()]).unwrap_err();
        assert_eq!(err.code(), "ERR_INSUFFICIENT_SHARES");

        // 3-of-5 test
        let s5 = split_secret_shamir(&secret, "tm_shamir5", 2, 3, 5).unwrap();
        assert_eq!(
            combine_secret_shamir(&[s5[0].clone(), s5[2].clone(), s5[4].clone()]).unwrap(),
            secret
        );
        assert_eq!(
            combine_secret_shamir(&[s5[0].clone(), s5[1].clone()]).unwrap_err().code(),
            "ERR_INSUFFICIENT_SHARES"
        );

        // Custodian X25519 E2E share wrapping
        let dev1 = DeviceKeyPair::generate().unwrap();
        let pm1 = DeviceKeyPair::generate().unwrap();
        let wrapped = wrap_share_for_custodian(&shares[1], "u_dev1", "dev_1", &dev1.kex_pubkey_b64()).unwrap();
        let unwrapped = unwrap_share_for_custodian(&wrapped, &dev1).unwrap();
        assert_eq!(unwrapped.share_data_b64, shares[1].share_data_b64);
        assert!(unwrap_share_for_custodian(&wrapped, &pm1).is_err());
    }

    #[test]
    fn recovery_master_card_rejects_weak_passphrases_and_unlocks_vault() {
        // AC-3: low-entropy custom passwords MUST be rejected!
        for weak in [
            "Team@2026",
            "password123456",
            "dp-recovery-v1:tm_1234:g1:SHORT",
            "dp-recovery-v1:tm_1234:g1:AAAAA-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA",
        ] {
            let err = RecoveryMasterCard::parse_and_validate(weak).unwrap_err();
            assert_eq!(err.code(), "ERR_WEAK_PASSPHRASE_REJECTED", "input={weak}");
        }

        // Production Argon2id floor gate rejects low m_kib
        let card = RecoveryMasterCard::generate("team-abc-123", 1).unwrap();
        let salt = random_key_32().unwrap();
        let low_err = derive_recovery_card_kek(card.formatted(), &salt, 1024, 2, 1).unwrap_err();
        assert_eq!(low_err.code(), "ERR_WEAK_PASSPHRASE_REJECTED");

        // Verify valid card + Argon2id unlocks L3 SealedHubVault (fast params in unit test + prod constant verified)
        assert_eq!(ARGON2_PROD_M_KIB, 262_144);
        let kek = derive_recovery_card_kek_unchecked_cost(card.formatted(), &salt, 8192, 1, 1).unwrap();
        let admin = DeviceKeyPair::generate().unwrap();
        let payload = HubVaultInnerPayload {
            v: 1,
            team_id: "team-abc-123".into(),
            team_epoch: 1,
            recovery_gen: 1,
            vault_seq: 1,
            feishu: HubFeishuVaultSecrets {
                app_id: "cli_fake_card".into(),
                app_secret: Some("fake_secret_card".into()),
                verification_token: None,
                encrypt_key: None,
                ws_enabled: true,
                brand: "feishu".into(),
            },
            hub_secret_key_b64: b64_encode(&[0x33u8; 32]),
            team_authority_recovery_sk_b64: b64_encode(&[0x44u8; 32]),
            prev_hub_signing_pubkey_b64: admin.signing_pubkey_b64(),
            updated_by_user_id: "u_admin".into(),
            updated_by_device_id: "dev_admin".into(),
            updated_at_ms: 1_798_124_400_000,
        };
        let sealed = SealedHubVault::seal(
            &payload,
            &admin.signing_pubkey_b64(),
            &admin,
            None,
            Some((&kek, &salt, ARGON2_PROD_M_KIB, ARGON2_PROD_T_COST, ARGON2_PROD_P_COST)),
        )
        .unwrap();

        let mut admins = HashMap::new();
        admins.insert("dev_admin".to_string(), admin.signing_pubkey_b64());
        let opened = sealed.open_with_card_kek(&kek, &admins).unwrap();
        assert_eq!(opened.feishu.app_secret.as_deref(), Some("fake_secret_card"));
    }

    #[test]
    fn epoch_cert_chain_and_rebind_invite_enforce_anti_rollback() {
        let root = RecoveryRootKeys::generate().unwrap();
        let auth_sk = root.authority_signing_key();
        let genesis_pk = auth_sk.pubkey_b64();
        let hub_a = Ed25519Key::generate().unwrap();
        let hub_b = Ed25519Key::generate().unwrap();

        let c1 = TeamEpochCertificate::issue(
            "tm1".into(),
            genesis_pk.clone(),
            1,
            String::new(),
            "hub_a".into(),
            hub_a.pubkey_b64(),
            vec![],
            1,
            1000,
            "genesis",
            "genesis".into(),
            |d, p| auth_sk.sign_domain(d, p),
        )
        .unwrap();
        let c2 = TeamEpochCertificate::issue(
            "tm1".into(),
            genesis_pk.clone(),
            2,
            c1.cert_hash.clone(),
            "hub_b".into(),
            hub_b.pubkey_b64(),
            vec!["dev_revoked".into()],
            1,
            2000,
            "recovery_authority",
            "recovery_authority".into(),
            |d, p| auth_sk.sign_domain(d, p),
        )
        .unwrap();

        let admins = HashMap::new();
        let chain = [c1.clone(), c2.clone()];
        let latest = verify_epoch_cert_chain("tm1", &genesis_pk, &chain, &admins, 2).unwrap();
        assert_eq!(latest.epoch, 2);

        // Rollback attempt to epoch 1 when client is at min_accepted_epoch=2 -> ERR_EPOCH_ROLLBACK!
        let err = verify_epoch_cert_chain("tm1", &genesis_pk, &[c1.clone()], &admins, 2).unwrap_err();
        assert_eq!(err.code(), "ERR_EPOCH_ROLLBACK");

        // Rebind URI roundtrip & anti-rollback
        let invite = RebindInvite::issue("https://hub-b.example.local".into(), c2, &hub_b).unwrap();
        let uri = invite.to_uri().unwrap();
        assert!(uri.starts_with("dp-rebind://"));
        let parsed = RebindInvite::from_uri_and_verify(&uri, "tm1", &genesis_pk, 2).unwrap();
        assert_eq!(parsed.new_hub_url, "https://hub-b.example.local");
        assert_eq!(
            RebindInvite::from_uri_and_verify(&uri, "tm1", &genesis_pk, 3)
                .unwrap_err()
                .code(),
            "ERR_EPOCH_ROLLBACK"
        );
    }
}
