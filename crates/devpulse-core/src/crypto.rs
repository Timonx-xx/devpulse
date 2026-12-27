//! 纯 Rust 跨平台密码学原语（无 OpenSSL/C 依赖，兼容 macOS / Linux / Windows NSIS 交叉编译）。
//!
//! 为团队全员完整加密副本、三级信封解密、签名事件日志哈希链与个人多设备同步二期提供共用底座：
//! - 设备密钥对（Ed25519 签名 + X25519 密钥协商），内存销毁 `zeroize`；
//! - RFC 8785 规范 JSON 序列化（JCS），跨平台哈希 100% 一致；
//! - XChaCha20-Poly1305 AEAD（192-bit 随机 Nonce，彻底消除离线并发 Nonce 碰撞）；
//! - X25519 + HKDF-SHA256 + XChaCha20-Poly1305 非对称密钥信封封装；
//! - HMAC-SHA256 盲化流 ID 与幂次桶长度填充（抑制私有项目体积侧信道）；
//! - 双哈希内容寻址加密块（Encrypted CAS Blob）与 Merkle Root 计算。

use std::fmt;

use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret};
use zeroize::{Zeroize, ZeroizeOnDrop};

type HmacSha256 = Hmac<Sha256>;

/// 固定幂次桶填充档位（字节），抑制 L2 私有项目密文长度侧信道。
pub const PADDING_BUCKETS: &[usize] = &[
    4 * 1024,
    16 * 1024,
    64 * 1024,
    256 * 1024,
    512 * 1024,
];

/// 密钥信封 HKDF 域分离信息。
const KEY_WRAP_INFO: &[u8] = b"devpulse-x25519-keywrap-v1";
const XCHACHA_NONCE_LEN: usize = 24;
const PADDING_HEADER_LEN: usize = 4;

/// 密码学与完整性验真错误码（支持精确断言与门禁拦截）。
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CryptoError {
    #[error("ERR_RNG: 生成密码学随机数失败：{0}")]
    Rng(String),
    #[error("ERR_INVALID_FORMAT: 数据格式无效：{0}")]
    InvalidFormat(String),
    #[error("ERR_JCS_UNSUPPORTED_NUMBER: 规范序列化不支持非有限浮点数")]
    UnsupportedNumber,
    #[error("ERR_INVALID_SIGNATURE: 数字签名校验失败：{0}")]
    InvalidSignature(String),
    #[error("ERR_AEAD_TAG_MISMATCH: 密文认证标签校验失败或 AAD 不匹配：{0}")]
    AeadMismatch(String),
    #[error("ERR_TAMPERED_VAULT: SealedHubVault 完整性或 AAD 校验失败：{0}")]
    TamperedVault(String),
    #[error("ERR_MISSING_ADMIN_VAULT_SIG: SealedHubVault 缺少合法管理员内层签名：{0}")]
    MissingAdminVaultSignature(String),
    #[error("ERR_CIPHER_HASH_MISMATCH: 密文 SHA-256 校验失败：{0}")]
    CipherHashMismatch(String),
    #[error("ERR_PLAIN_HASH_MISMATCH: 明文 SHA-256 校验失败：{0}")]
    PlainHashMismatch(String),
    #[error("ERR_INVALID_PADDING: 桶填充帧格式或长度无效：{0}")]
    InvalidPadding(String),
    #[error("ERR_MANIFEST_SIGNATURE: 快照总清单签名校验失败：{0}")]
    ManifestSignature(String),
    #[error("ERR_EPOCH_ROLLBACK: 检测到纪元回滚（目标纪元 {got} < 已确认最低纪元 {min_accepted}）")]
    EpochRollback { got: u64, min_accepted: u64 },
    #[error("ERR_WEAK_PASSPHRASE_REJECTED: 拒绝低熵或非系统生成的恢复主口令：{0}")]
    WeakPassphraseRejected(String),
    #[error("ERR_INSUFFICIENT_SHARES: Shamir 恢复分片不足（需要 {needed} 份，当前 {got} 份）")]
    InsufficientShares { needed: u8, got: usize },
    #[error("ERR_INVALID_SHARE: Shamir 分片无效或参数不一致：{0}")]
    InvalidShare(String),
    #[error("ERR_UNAUTHORIZED_STREAM: 当前设备无权解密该流：{0}")]
    UnauthorizedStream(String),
    #[error("ERR_CERT_CHAIN: 纪元证书链校验失败：{0}")]
    CertChain(String),
    #[error("ERR_EVENT_CHAIN: 签名事件哈希链或权限校验失败：{0}")]
    EventChain(String),
    #[error("ERR_KDF: 密钥派生失败：{0}")]
    Kdf(String),
}

impl CryptoError {
    /// 返回稳定的机器可读错误码，便于测试与前端告警精确识别。
    pub fn code(&self) -> &'static str {
        match self {
            Self::Rng(_) => "ERR_RNG",
            Self::InvalidFormat(_) => "ERR_INVALID_FORMAT",
            Self::UnsupportedNumber => "ERR_JCS_UNSUPPORTED_NUMBER",
            Self::InvalidSignature(_) => "ERR_INVALID_SIGNATURE",
            Self::AeadMismatch(_) => "ERR_AEAD_TAG_MISMATCH",
            Self::TamperedVault(_) => "ERR_TAMPERED_VAULT",
            Self::MissingAdminVaultSignature(_) => "ERR_MISSING_ADMIN_VAULT_SIG",
            Self::CipherHashMismatch(_) => "ERR_CIPHER_HASH_MISMATCH",
            Self::PlainHashMismatch(_) => "ERR_PLAIN_HASH_MISMATCH",
            Self::InvalidPadding(_) => "ERR_INVALID_PADDING",
            Self::ManifestSignature(_) => "ERR_MANIFEST_SIGNATURE",
            Self::EpochRollback { .. } => "ERR_EPOCH_ROLLBACK",
            Self::WeakPassphraseRejected(_) => "ERR_WEAK_PASSPHRASE_REJECTED",
            Self::InsufficientShares { .. } => "ERR_INSUFFICIENT_SHARES",
            Self::InvalidShare(_) => "ERR_INVALID_SHARE",
            Self::UnauthorizedStream(_) => "ERR_UNAUTHORIZED_STREAM",
            Self::CertChain(_) => "ERR_CERT_CHAIN",
            Self::EventChain(_) => "ERR_EVENT_CHAIN",
            Self::Kdf(_) => "ERR_KDF",
        }
    }
}

/// 生成定长 CSPRNG 随机字节。
pub fn random_bytes<const N: usize>() -> Result<[u8; N], CryptoError> {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).map_err(|e| CryptoError::Rng(e.to_string()))?;
    Ok(buf)
}

/// 生成 32 字节对称密钥。
pub fn random_key_32() -> Result<[u8; 32], CryptoError> {
    random_bytes::<32>()
}

/// SHA-256 原始摘要。
pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let out = hasher.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

/// SHA-256 小写十六进制摘要。
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(sha256_bytes(data))
}

/// 常量时间字节串比较。
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

pub fn b64_encode(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

pub fn b64_decode(raw: &str) -> Result<Vec<u8>, CryptoError> {
    base64::engine::general_purpose::STANDARD
        .decode(raw.trim())
        .map_err(|e| CryptoError::InvalidFormat(format!("base64 解码失败：{e}")))
}

pub fn b64_decode_32(raw: &str) -> Result<[u8; 32], CryptoError> {
    let bytes = b64_decode(raw)?;
    if bytes.len() != 32 {
        return Err(CryptoError::InvalidFormat(format!(
            "期望 32 字节密钥，实际 {} 字节",
            bytes.len()
        )));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Ok(out)
}

/// RFC 8785（JCS）确定性规范 JSON 序列化。
///
/// 规则：
/// - Object 键按 UTF-16 代码单元顺序排序（兼容 RFC 8785）；
/// - 无多余空白；
/// - 整数原样输出，拒绝非有限浮点，契约层建议统一用 `i64` 毫秒时间戳与整数。
pub fn canonical_json(value: &Value) -> Result<String, CryptoError> {
    let mut out = String::new();
    write_jcs(value, &mut out)?;
    Ok(out)
}

pub fn canonical_json_serialize<T: Serialize>(value: &T) -> Result<String, CryptoError> {
    let v = serde_json::to_value(value)
        .map_err(|e| CryptoError::InvalidFormat(format!("序列化为 JSON Value 失败：{e}")))?;
    canonical_json(&v)
}

fn write_jcs(value: &Value, out: &mut String) -> Result<(), CryptoError> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else if let Some(f) = n.as_f64() {
                if !f.is_finite() {
                    return Err(CryptoError::UnsupportedNumber);
                }
                if f == 0.0 {
                    out.push('0');
                } else {
                    out.push_str(&n.to_string());
                }
            } else {
                return Err(CryptoError::UnsupportedNumber);
            }
        }
        Value::String(s) => {
            let escaped = serde_json::to_string(s)
                .map_err(|e| CryptoError::InvalidFormat(format!("字符串转义失败：{e}")))?;
            out.push_str(&escaped);
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_jcs(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|(a, _), (b, _)| {
                let mut ia = a.encode_utf16();
                let mut ib = b.encode_utf16();
                loop {
                    match (ia.next(), ib.next()) {
                        (Some(ca), Some(cb)) if ca != cb => return ca.cmp(&cb),
                        (Some(_), Some(_)) => continue,
                        (None, None) => return std::cmp::Ordering::Equal,
                        (None, Some(_)) => return std::cmp::Ordering::Less,
                        (Some(_), None) => return std::cmp::Ordering::Greater,
                    }
                }
            });
            for (idx, (k, v)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                let escaped_k = serde_json::to_string(k)
                    .map_err(|e| CryptoError::InvalidFormat(format!("键转义失败：{e}")))?;
                out.push_str(&escaped_k);
                out.push(':');
                write_jcs(v, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// 设备公开身份密钥（可公开入名册，不含任何私钥）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DevicePublicKeys {
    pub signing_pubkey_b64: String,
    pub kex_pubkey_b64: String,
}

/// 设备双密钥对：Ed25519（签名）+ X25519（信封密钥协商）。
///
/// 离开作用域时自动 `zeroize` 私钥字节，且 `Debug` 永不回显私钥。
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct DeviceKeyPair {
    signing_seed: [u8; 32],
    kex_secret: [u8; 32],
}

impl fmt::Debug for DeviceKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceKeyPair")
            .field("signing_pubkey_b64", &self.signing_pubkey_b64())
            .field("kex_pubkey_b64", &self.kex_pubkey_b64())
            .field("secrets", &"[REDACTED]")
            .finish()
    }
}

/// 用于序列化存入 OS Keychain 的设备密钥载荷。
#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct StoredDeviceKeyPair {
    pub v: u8,
    pub device_id: String,
    pub signing_seed_b64: String,
    pub kex_secret_b64: String,
}

impl DeviceKeyPair {
    pub fn generate() -> Result<Self, CryptoError> {
        Ok(Self {
            signing_seed: random_bytes::<32>()?,
            kex_secret: random_bytes::<32>()?,
        })
    }

    pub fn from_seeds(signing_seed: [u8; 32], kex_secret: [u8; 32]) -> Self {
        Self {
            signing_seed,
            kex_secret,
        }
    }

    pub fn to_stored(&self, device_id: &str) -> StoredDeviceKeyPair {
        StoredDeviceKeyPair {
            v: 1,
            device_id: device_id.to_string(),
            signing_seed_b64: b64_encode(&self.signing_seed),
            kex_secret_b64: b64_encode(&self.kex_secret),
        }
    }

    pub fn from_stored(stored: &StoredDeviceKeyPair) -> Result<Self, CryptoError> {
        if stored.v != 1 {
            return Err(CryptoError::InvalidFormat(format!(
                "不支持的设备密钥版本：{}",
                stored.v
            )));
        }
        Ok(Self {
            signing_seed: b64_decode_32(&stored.signing_seed_b64)?,
            kex_secret: b64_decode_32(&stored.kex_secret_b64)?,
        })
    }

    pub fn signing_seed(&self) -> &[u8; 32] {
        &self.signing_seed
    }

    pub fn signing_pubkey_bytes(&self) -> [u8; 32] {
        SigningKey::from_bytes(&self.signing_seed)
            .verifying_key()
            .to_bytes()
    }

    pub fn signing_pubkey_b64(&self) -> String {
        b64_encode(&self.signing_pubkey_bytes())
    }

    pub fn kex_pubkey_bytes(&self) -> [u8; 32] {
        let sk = StaticSecret::from(self.kex_secret);
        X25519PublicKey::from(&sk).to_bytes()
    }

    pub fn kex_pubkey_b64(&self) -> String {
        b64_encode(&self.kex_pubkey_bytes())
    }

    pub fn public_keys(&self) -> DevicePublicKeys {
        DevicePublicKeys {
            signing_pubkey_b64: self.signing_pubkey_b64(),
            kex_pubkey_b64: self.kex_pubkey_b64(),
        }
    }

    pub fn sign(&self, message: &[u8]) -> String {
        let sk = SigningKey::from_bytes(&self.signing_seed);
        let sig: Signature = sk.sign(message);
        b64_encode(&sig.to_bytes())
    }

    pub fn sign_domain(&self, domain: &[u8], payload: &[u8]) -> String {
        let mut msg = Vec::with_capacity(domain.len() + payload.len());
        msg.extend_from_slice(domain);
        msg.extend_from_slice(payload);
        self.sign(&msg)
    }

    pub fn x25519_dh(&self, peer_pubkey_bytes: &[u8; 32]) -> [u8; 32] {
        let sk = StaticSecret::from(self.kex_secret);
        let peer = X25519PublicKey::from(*peer_pubkey_bytes);
        *sk.diffie_hellman(&peer).as_bytes()
    }
}

/// 独立 Ed25519 签名密钥封装（用于 Hub 运行态签名子钥与权威延续根）。
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Ed25519Key {
    seed: [u8; 32],
}

impl fmt::Debug for Ed25519Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ed25519Key")
            .field("pubkey_b64", &self.pubkey_b64())
            .field("seed", &"[REDACTED]")
            .finish()
    }
}

impl Ed25519Key {
    pub fn generate() -> Result<Self, CryptoError> {
        Ok(Self {
            seed: random_bytes::<32>()?,
        })
    }

    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self { seed }
    }

    pub fn from_seed_b64(raw: &str) -> Result<Self, CryptoError> {
        Ok(Self {
            seed: b64_decode_32(raw)?,
        })
    }

    pub fn seed_b64(&self) -> String {
        b64_encode(&self.seed)
    }

    pub fn pubkey_bytes(&self) -> [u8; 32] {
        SigningKey::from_bytes(&self.seed).verifying_key().to_bytes()
    }

    pub fn pubkey_b64(&self) -> String {
        b64_encode(&self.pubkey_bytes())
    }

    pub fn sign(&self, message: &[u8]) -> String {
        let sk = SigningKey::from_bytes(&self.seed);
        b64_encode(&sk.sign(message).to_bytes())
    }

    pub fn sign_domain(&self, domain: &[u8], payload: &[u8]) -> String {
        let mut msg = Vec::with_capacity(domain.len() + payload.len());
        msg.extend_from_slice(domain);
        msg.extend_from_slice(payload);
        self.sign(&msg)
    }
}

/// 验证 Ed25519 签名（带显式域分离前缀）。
pub fn verify_ed25519_domain(
    pubkey_b64: &str,
    domain: &[u8],
    payload: &[u8],
    sig_b64: &str,
) -> Result<(), CryptoError> {
    let mut msg = Vec::with_capacity(domain.len() + payload.len());
    msg.extend_from_slice(domain);
    msg.extend_from_slice(payload);
    verify_ed25519(pubkey_b64, &msg, sig_b64)
}

/// 验证 Ed25519 原始消息签名。
pub fn verify_ed25519(
    pubkey_b64: &str,
    message: &[u8],
    sig_b64: &str,
) -> Result<(), CryptoError> {
    let pk_bytes = b64_decode_32(pubkey_b64)?;
    let vk = VerifyingKey::from_bytes(&pk_bytes)
        .map_err(|e| CryptoError::InvalidSignature(format!("公钥格式无效：{e}")))?;
    let sig_bytes = b64_decode(sig_b64)?;
    if sig_bytes.len() != 64 {
        return Err(CryptoError::InvalidSignature(format!(
            "签名长度异常：期望 64 字节，实际 {} 字节",
            sig_bytes.len()
        )));
    }
    let mut sig_arr = [0u8; 64];
    sig_arr.copy_from_slice(&sig_bytes);
    let sig = Signature::from_bytes(&sig_arr);
    vk.verify(message, &sig)
        .map_err(|_| CryptoError::InvalidSignature("Ed25519 验签未通过".into()))
}

/// XChaCha20-Poly1305 AEAD 加密：输出 `24B Nonce || Ciphertext || 16B Poly1305 Tag`。
pub fn xchacha_encrypt(
    key: &[u8; 32],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let nonce_bytes = random_bytes::<XCHACHA_NONCE_LEN>()?;
    let cipher = XChaCha20Poly1305::new(key.into());
    let nonce = XNonce::from_slice(&nonce_bytes);
    let ct = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| CryptoError::AeadMismatch("XChaCha20-Poly1305 加密失败".into()))?;
    let mut out = Vec::with_capacity(XCHACHA_NONCE_LEN + ct.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// XChaCha20-Poly1305 AEAD 解密。
pub fn xchacha_decrypt(
    key: &[u8; 32],
    aad: &[u8],
    raw: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    if raw.len() < XCHACHA_NONCE_LEN + 16 {
        return Err(CryptoError::AeadMismatch("密文长度不足".into()));
    }
    let (nonce_bytes, ct) = raw.split_at(XCHACHA_NONCE_LEN);
    let cipher = XChaCha20Poly1305::new(key.into());
    let nonce = XNonce::from_slice(nonce_bytes);
    cipher
        .decrypt(nonce, Payload { msg: ct, aad })
        .map_err(|_| CryptoError::AeadMismatch("Poly1305 认证失败或 AAD 不匹配".into()))
}

/// 非对称密钥信封（X25519 临时公钥 + HKDF-SHA256 + XChaCha20-Poly1305）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KeyWrapEnvelope {
    pub v: u8,
    pub ephemeral_pubkey_b64: String,
    pub ciphertext_b64: String,
}

/// 使用接收方 X25519 公钥封装 32 字节对称密钥（DEK / TEK / PEK / CEK / VEK）。
pub fn wrap_key_for_x25519(
    recipient_kex_pubkey_b64: &str,
    context_aad: &[u8],
    secret_key: &[u8; 32],
) -> Result<KeyWrapEnvelope, CryptoError> {
    let recipient_pub_bytes = b64_decode_32(recipient_kex_pubkey_b64)?;
    let recipient_pub = X25519PublicKey::from(recipient_pub_bytes);
    let mut eph_bytes = random_bytes::<32>()?;
    let eph_sk = StaticSecret::from(eph_bytes);
    eph_bytes.zeroize();
    let eph_pub = X25519PublicKey::from(&eph_sk);

    let mut shared = *eph_sk.diffie_hellman(&recipient_pub).as_bytes();
    let mut kek = derive_key_wrap_kek(&shared, eph_pub.as_bytes(), &recipient_pub_bytes, context_aad)?;
    shared.zeroize();

    let ct = xchacha_encrypt(&kek, context_aad, secret_key)?;
    kek.zeroize();

    Ok(KeyWrapEnvelope {
        v: 1,
        ephemeral_pubkey_b64: b64_encode(eph_pub.as_bytes()),
        ciphertext_b64: b64_encode(&ct),
    })
}

/// 使用接收方 X25519 私钥解封 32 字节对称密钥。
pub fn unwrap_key_for_x25519(
    recipient_kex_secret: &[u8; 32],
    context_aad: &[u8],
    envelope: &KeyWrapEnvelope,
) -> Result<[u8; 32], CryptoError> {
    if envelope.v != 1 {
        return Err(CryptoError::InvalidFormat(format!(
            "不支持的密钥信封版本：{}",
            envelope.v
        )));
    }
    let eph_pub_bytes = b64_decode_32(&envelope.ephemeral_pubkey_b64)?;
    let sk = StaticSecret::from(*recipient_kex_secret);
    let my_pub_bytes = X25519PublicKey::from(&sk).to_bytes();
    let eph_pub = X25519PublicKey::from(eph_pub_bytes);

    let mut shared = *sk.diffie_hellman(&eph_pub).as_bytes();
    let mut kek = derive_key_wrap_kek(&shared, &eph_pub_bytes, &my_pub_bytes, context_aad)?;
    shared.zeroize();

    let raw_ct = b64_decode(&envelope.ciphertext_b64)?;
    let mut pt = xchacha_decrypt(&kek, context_aad, &raw_ct)?;
    kek.zeroize();
    if pt.len() != 32 {
        pt.zeroize();
        return Err(CryptoError::InvalidFormat("解封密钥长度不是 32 字节".into()));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&pt);
    pt.zeroize();
    Ok(out)
}

/// 使用 `DeviceKeyPair` 便捷解封密钥信封。
pub fn unwrap_key_with_device(
    device: &DeviceKeyPair,
    context_aad: &[u8],
    envelope: &KeyWrapEnvelope,
) -> Result<[u8; 32], CryptoError> {
    unwrap_key_for_x25519(&device.kex_secret, context_aad, envelope)
}

fn derive_key_wrap_kek(
    shared: &[u8; 32],
    eph_pub: &[u8; 32],
    recipient_pub: &[u8; 32],
    context_aad: &[u8],
) -> Result<[u8; 32], CryptoError> {
    let mut salt = Vec::with_capacity(64);
    salt.extend_from_slice(eph_pub);
    salt.extend_from_slice(recipient_pub);
    let hk = Hkdf::<Sha256>::new(Some(&salt), shared);
    let mut info = Vec::with_capacity(KEY_WRAP_INFO.len() + 1 + context_aad.len());
    info.extend_from_slice(KEY_WRAP_INFO);
    info.push(0);
    info.extend_from_slice(context_aad);
    let mut kek = [0u8; 32];
    hk.expand(&info, &mut kek)
        .map_err(|_| CryptoError::Kdf("HKDF 扩展密钥封装 KEK 失败".into()))?;
    Ok(kek)
}

/// HKDF-SHA256 通用子密钥派生。
pub fn hkdf_derive_32(ikm: &[u8], salt: &[u8], info: &[u8]) -> Result<[u8; 32], CryptoError> {
    let hk = Hkdf::<Sha256>::new(Some(salt), ikm);
    let mut out = [0u8; 32];
    hk.expand(info, &mut out)
        .map_err(|_| CryptoError::Kdf("HKDF 派生 32 字节子密钥失败".into()))?;
    Ok(out)
}

/// Argon2id 内存硬化密钥派生（供 256-bit 恢复主口令解封 L3 `SealedHubVault`）。
pub fn argon2id_derive_32(
    secret: &[u8],
    salt: &[u8; 32],
    m_kib: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<[u8; 32], CryptoError> {
    let params = argon2::Params::new(m_kib, t_cost, p_cost, Some(32))
        .map_err(|e| CryptoError::Kdf(format!("Argon2id 参数无效：{e}")))?;
    let a2 = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut out = [0u8; 32];
    a2.hash_password_into(secret, salt, &mut out)
        .map_err(|e| CryptoError::Kdf(format!("Argon2id 派生失败：{e}")))?;
    Ok(out)
}

/// 生成 HMAC-SHA256 盲化流标识，隐藏私有项目 ID / slug 侧信道。
pub fn blind_stream_id(team_salt: &[u8; 32], logical_stream: &str) -> String {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(team_salt)
        .expect("HMAC-SHA256 accepts 32-byte key");
    mac.update(b"stream:");
    mac.update(logical_stream.as_bytes());
    let tag = mac.finalize().into_bytes();
    format!("hmac_stream_{}", hex::encode(&tag[..16]))
}

/// 计算目标幂次填充桶大小（`4 KiB / 16 KiB / 64 KiB / 256 KiB / 512 KiB`，超出按 512 KiB 对齐）。
pub fn target_bucket_size(plain_len: usize) -> usize {
    let needed = plain_len.saturating_add(PADDING_HEADER_LEN);
    for &bucket in PADDING_BUCKETS {
        if needed <= bucket {
            return bucket;
        }
    }
    let unit = *PADDING_BUCKETS.last().unwrap();
    needed.div_ceil(unit) * unit
}

/// 将明文按幂次桶填充：`[4B BE plain_len][plaintext][random_pad]`。
pub fn pad_to_bucket(plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if plaintext.len() > u32::MAX as usize {
        return Err(CryptoError::InvalidPadding("明文超过 4GiB 上限".into()));
    }
    let bucket = target_bucket_size(plaintext.len());
    let mut out = vec![0u8; bucket];
    let len_bytes = (plaintext.len() as u32).to_be_bytes();
    out[..PADDING_HEADER_LEN].copy_from_slice(&len_bytes);
    out[PADDING_HEADER_LEN..PADDING_HEADER_LEN + plaintext.len()].copy_from_slice(plaintext);
    let pad_start = PADDING_HEADER_LEN + plaintext.len();
    if pad_start < bucket {
        getrandom::fill(&mut out[pad_start..])
            .map_err(|e| CryptoError::Rng(e.to_string()))?;
    }
    Ok(out)
}

/// 剥离幂次桶填充，恢复精确明文字节。
pub fn unpad_from_bucket(padded: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if padded.len() < PADDING_HEADER_LEN {
        return Err(CryptoError::InvalidPadding("填充帧长度不足".into()));
    }
    let mut len_arr = [0u8; 4];
    len_arr.copy_from_slice(&padded[..PADDING_HEADER_LEN]);
    let plain_len = u32::from_be_bytes(len_arr) as usize;
    if PADDING_HEADER_LEN + plain_len > padded.len() {
        return Err(CryptoError::InvalidPadding(format!(
            "声明明文长度 {plain_len} 超出桶长度 {}",
            padded.len()
        )));
    }
    Ok(padded[PADDING_HEADER_LEN..PADDING_HEADER_LEN + plain_len].to_vec())
}

/// 加密层级标识。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum EncTier {
    /// L1 团队全局加密密钥（TEK）
    Tek,
    /// L1/L2 项目加密密钥（PEK）
    Pek,
    /// L2 双人私密胶囊随机密钥（CEK）
    Cek,
    /// L3 中心机密保险箱密钥（VEK）
    Vault,
}

/// 双哈希内容寻址加密块（Encrypted CAS Blob）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EncryptedCasBlob {
    pub plain_sha256: String,
    pub cipher_sha256: String,
    pub padded_cipher_len: usize,
    pub enc_tier: EncTier,
    pub ciphertext_b64: String,
}

impl EncryptedCasBlob {
    /// 按幂次桶填充并用 XChaCha20-Poly1305 加密生成双哈希 CAS 对象。
    pub fn seal(
        dek: &[u8; 32],
        aad: &[u8],
        enc_tier: EncTier,
        plaintext: &[u8],
    ) -> Result<Self, CryptoError> {
        let plain_sha256 = sha256_hex(plaintext);
        let mut padded = pad_to_bucket(plaintext)?;
        let ciphertext = xchacha_encrypt(dek, aad, &padded)?;
        padded.zeroize();
        let cipher_sha256 = sha256_hex(&ciphertext);
        let padded_cipher_len = ciphertext.len();
        Ok(Self {
            plain_sha256,
            cipher_sha256,
            padded_cipher_len,
            enc_tier,
            ciphertext_b64: b64_encode(&ciphertext),
        })
    }

    /// 盲验密文 SHA-256 与长度（无需任何解密密钥，供全员盲托管校验）。
    pub fn verify_ciphertext_hash(&self) -> Result<Vec<u8>, CryptoError> {
        let ct = b64_decode(&self.ciphertext_b64)?;
        if ct.len() != self.padded_cipher_len {
            return Err(CryptoError::CipherHashMismatch(format!(
                "密文长度不符：声明 {}，实际 {}",
                self.padded_cipher_len,
                ct.len()
            )));
        }
        let actual = sha256_hex(&ct);
        if !ct_eq(actual.as_bytes(), self.cipher_sha256.as_bytes()) {
            return Err(CryptoError::CipherHashMismatch(format!(
                "期望 {}，实际 {}",
                self.cipher_sha256, actual
            )));
        }
        Ok(ct)
    }

    /// 使用授权 DEK 解密并核验双哈希（先密文 SHA-256，再 AEAD Tag，再去填充，再明文 SHA-256）。
    pub fn open(&self, dek: &[u8; 32], aad: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let ct = self.verify_ciphertext_hash()?;
        let mut padded = xchacha_decrypt(dek, aad, &ct)?;
        let plaintext = unpad_from_bucket(&padded)?;
        padded.zeroize();
        let actual_plain = sha256_hex(&plaintext);
        if !ct_eq(actual_plain.as_bytes(), self.plain_sha256.as_bytes()) {
            return Err(CryptoError::PlainHashMismatch(format!(
                "期望 {}，实际 {}",
                self.plain_sha256, actual_plain
            )));
        }
        Ok(plaintext)
    }
}

/// 计算确定性二叉树 Merkle Root（输入哈希先按字典序排序去重，保证跨端 100% 一致）。
pub fn compute_merkle_root(hashes: &[String]) -> String {
    if hashes.is_empty() {
        return sha256_hex(b"devpulse-merkle-empty-v1");
    }
    let mut leaves: Vec<String> = hashes.to_vec();
    leaves.sort();
    leaves.dedup();
    let mut level: Vec<[u8; 32]> = leaves
        .into_iter()
        .map(|h| {
            let mut hasher = Sha256::new();
            hasher.update(b"leaf:");
            hasher.update(h.as_bytes());
            let mut out = [0u8; 32];
            out.copy_from_slice(&hasher.finalize());
            out
        })
        .collect();
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        for pair in level.chunks(2) {
            let left = pair[0];
            let right = if pair.len() == 2 { pair[1] } else { pair[0] };
            let mut hasher = Sha256::new();
            hasher.update(b"node:");
            hasher.update(left);
            hasher.update(right);
            let mut out = [0u8; 32];
            out.copy_from_slice(&hasher.finalize());
            next.push(out);
        }
        level = next;
    }
    hex::encode(level[0])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn jcs_is_deterministic_across_key_orders() {
        let a = json!({"z": 1, "a": {"d": true, "b": "hello"}, "m": [3, 2, 1]});
        let b = json!({"m": [3, 2, 1], "a": {"b": "hello", "d": true}, "z": 1});
        let ja = canonical_json(&a).unwrap();
        let jb = canonical_json(&b).unwrap();
        assert_eq!(ja, jb);
        assert_eq!(ja, r#"{"a":{"b":"hello","d":true},"m":[3,2,1],"z":1}"#);
    }

    #[test]
    fn device_sign_and_x25519_keywrap_roundtrip() {
        let alice = DeviceKeyPair::generate().unwrap();
        let bob = DeviceKeyPair::generate().unwrap();
        let sig = alice.sign_domain(b"test-domain\0", b"hello-replica");
        verify_ed25519_domain(&alice.signing_pubkey_b64(), b"test-domain\0", b"hello-replica", &sig)
            .unwrap();
        assert!(verify_ed25519_domain(
            &bob.signing_pubkey_b64(),
            b"test-domain\0",
            b"hello-replica",
            &sig
        )
        .is_err());

        let dek = random_key_32().unwrap();
        let aad = b"team:t1|stream:s1|epoch:1";
        let env = wrap_key_for_x25519(&bob.kex_pubkey_b64(), aad, &dek).unwrap();
        let opened = unwrap_key_with_device(&bob, aad, &env).unwrap();
        assert_eq!(opened, dek);
        // Wrong recipient cannot unwrap
        assert!(unwrap_key_with_device(&alice, aad, &env).is_err());
        // Wrong AAD cannot unwrap
        assert!(unwrap_key_with_device(&bob, b"team:t2|stream:s1|epoch:1", &env).is_err());
    }

    #[test]
    fn bucket_padding_hides_exact_size_and_cas_double_hash_verifies() {
        let dek = random_key_32().unwrap();
        let aad = b"stream:priv";
        let small = EncryptedCasBlob::seal(&dek, aad, EncTier::Pek, b"short secret doc").unwrap();
        let medium = EncryptedCasBlob::seal(&dek, aad, EncTier::Pek, &[b'x'; 2500]).unwrap();
        // Both fall into the 4 KiB plaintext bucket -> identical padded ciphertext length!
        assert_eq!(small.padded_cipher_len, medium.padded_cipher_len);
        assert_eq!(small.padded_cipher_len, 4096 + 24 + 16);

        small.verify_ciphertext_hash().unwrap();
        assert_eq!(small.open(&dek, aad).unwrap(), b"short secret doc");

        // Tamper 1 byte -> caught by cipher hash first
        let mut tampered = small.clone();
        let mut raw = b64_decode(&tampered.ciphertext_b64).unwrap();
        raw[30] ^= 0x01;
        tampered.ciphertext_b64 = b64_encode(&raw);
        assert_eq!(
            tampered.verify_ciphertext_hash().unwrap_err().code(),
            "ERR_CIPHER_HASH_MISMATCH"
        );
    }

    #[test]
    fn blind_stream_id_hides_project_name() {
        let salt = random_key_32().unwrap();
        let blind = blind_stream_id(&salt, "project:secret-project-alpha");
        assert!(blind.starts_with("hmac_stream_"));
        assert!(!blind.contains("secret-project-alpha"));
        assert_eq!(blind, blind_stream_id(&salt, "project:secret-project-alpha"));
        assert_ne!(blind, blind_stream_id(&salt, "project:other"));
    }
}
