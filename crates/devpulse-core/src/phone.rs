//! 手机签批的密码学部分。手机浏览器用 WebCrypto 生成不可导出的 P-256 密钥：
//! 待审批内容由桌面端加密给手机，决定由手机签名、桌面端验签。Hub 只转发，读不到内容也伪造不了决定。
use crate::bot::{hmac_sha256_hex, random};
use aes_gcm::{
    Aes256Gcm, KeyInit,
    aead::{Aead, Payload},
};
use p256::{
    PublicKey, SecretKey,
    ecdsa::{Signature, VerifyingKey, signature::Verifier},
    elliptic_curve::sec1::ToEncodedPoint,
};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;
type Result<T> = std::result::Result<T, String>;

const INFO: &[u8] = b"miaomo-phone-v1";

fn public(hex_key: &str) -> Result<PublicKey> {
    let raw = hex::decode(hex_key).map_err(|_| "公钥格式无效")?;
    PublicKey::from_sec1_bytes(&raw).map_err(|_| "公钥格式无效".into())
}
pub fn valid_key(hex_key: &str) -> bool {
    hex_key.len() == 130 && public(hex_key).is_ok()
}
/// 生成桌面端的封装密钥（十六进制私钥）。
pub fn generate_secret() -> Result<Zeroizing<String>> {
    loop {
        let bytes = Zeroizing::new(random::<32>()?);
        if SecretKey::from_slice(&*bytes).is_ok() {
            return Ok(Zeroizing::new(hex::encode(*bytes)));
        }
    }
}
fn secret(hex_key: &str) -> Result<SecretKey> {
    let raw = Zeroizing::new(hex::decode(hex_key.trim()).map_err(|_| "私钥格式无效")?);
    SecretKey::from_slice(&raw).map_err(|_| "私钥格式无效".into())
}
pub fn public_of(secret_hex: &str) -> Result<String> {
    Ok(hex::encode(secret(secret_hex)?.public_key().to_encoded_point(false).as_bytes()))
}
fn cipher(secret_hex: &str, peer: &str) -> Result<Aes256Gcm> {
    let shared = p256::ecdh::diffie_hellman(secret(secret_hex)?.to_nonzero_scalar(), public(peer)?.as_affine());
    let mut key = Zeroizing::new([0u8; 32]);
    hkdf::Hkdf::<Sha256>::new(None, shared.raw_secret_bytes())
        .expand(INFO, &mut *key)
        .map_err(|_| "hkdf")?;
    Aes256Gcm::new_from_slice(&*key).map_err(|_| "key".into())
}
/// 输出 `nonce(12) || 密文` 的十六进制；`aad` 绑定设备与手机，防止挪用到别的配对。
pub fn seal(secret_hex: &str, peer: &str, aad: &str, text: &str) -> Result<String> {
    let nonce = random::<12>()?;
    let ct = cipher(secret_hex, peer)?
        .encrypt((&nonce).into(), Payload { msg: text.as_bytes(), aad: aad.as_bytes() })
        .map_err(|_| "seal")?;
    Ok(hex::encode([&nonce[..], &ct].concat()))
}
pub fn open(secret_hex: &str, peer: &str, aad: &str, sealed: &str) -> Result<String> {
    let raw = hex::decode(sealed).map_err(|_| "hex")?;
    if raw.len() < 28 {
        return Err("密文无效".into());
    }
    let nonce: [u8; 12] = raw[..12].try_into().unwrap();
    let pt = cipher(secret_hex, peer)?
        .decrypt((&nonce).into(), Payload { msg: &raw[12..], aad: aad.as_bytes() })
        .map_err(|_| "open")?;
    String::from_utf8(pt).map_err(|_| "utf8".into())
}
/// 校验 WebCrypto `ECDSA/P-256/SHA-256` 签名（`r || s`）。
pub fn verify(peer: &str, message: &str, signature: &str) -> Result<()> {
    let sig = hex::decode(signature)
        .ok()
        .and_then(|b| Signature::from_slice(&b).ok())
        .ok_or("签名无效")?;
    VerifyingKey::from(public(peer)?)
        .verify(message.as_bytes(), &sig)
        .map_err(|_| "签名无效".into())
}
/// 手机 ID 即签名公钥摘要，Hub 无法给同一 ID 换钥。
pub fn phone_id(sign_key: &str) -> String {
    hex::encode(&Sha256::digest(sign_key.as_bytes())[..16])
}
/// 二维码里的密钥不经过 Hub；手机用它给自己的公钥做 MAC，桌面端据此确认公钥没有被替换。
pub fn pair_mac(qr_secret: &str, sign_key: &str, seal_key: &str, name: &str) -> String {
    hmac_sha256_hex(qr_secret, format!("pair\n{sign_key}\n{seal_key}\n{name}").as_bytes())
}
/// 手机签名的原文。`digest` 为手机所见内容的摘要，保证批的就是看到的那一条。
pub fn decision_message(device: &str, item: &str, digest: &str, decision: &str, sent: i64) -> String {
    format!("miaomo-phone-v1\n{device}\n{item}\n{digest}\n{decision}\n{sent}")
}
pub fn pull_message(phone: &str, sent: i64) -> String {
    format!("miaomo-phone-pull-v1\n{phone}\n{sent}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::{SigningKey, signature::Signer};

    #[test]
    fn seals_to_phone_and_verifies_decisions() {
        let (desk, phone) = (generate_secret().unwrap(), generate_secret().unwrap());
        let (dp, pp) = (public_of(&desk).unwrap(), public_of(&phone).unwrap());
        assert!(valid_key(&dp) && !valid_key(&dp[2..]));
        let sealed = seal(&desk, &pp, "dev|phone", "rm -rf target").unwrap();
        assert_eq!(open(&phone, &dp, "dev|phone", &sealed).unwrap(), "rm -rf target");
        assert!(open(&phone, &dp, "dev2|phone", &sealed).is_err());

        let key = SigningKey::from(secret(&phone).unwrap());
        let msg = decision_message("dev", "a1", "d", "accept", 1);
        let sig: Signature = key.sign(msg.as_bytes());
        let sig = hex::encode(sig.to_bytes());
        verify(&pp, &msg, &sig).unwrap();
        assert!(verify(&pp, &decision_message("dev", "a1", "d", "decline", 1), &sig).is_err());
        assert!(verify(&dp, &msg, &sig).is_err());
    }
}
