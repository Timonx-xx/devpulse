//! Private Bot wire v1 & v2. The transport only sees the authenticated routing header.
use crate::ids::{new_id, now_ms};
use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit,
    aead::{Aead, Payload},
};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};
type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct Identity {
    sign: [u8; 32],
    exchange: [u8; 32],
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    pub bot: String,
    pub id: String,
    pub sent: i64,
    pub op: String,
    pub sender: String,
    pub recipient: String,
    pub nonce: String,
    pub sealed: String,
    pub signature: String,
}
pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0; N];
    getrandom::fill(&mut b).map_err(|_| "随机源不可用")?;
    Ok(b)
}
pub fn hash(s: &str) -> String {
    sha256_hex(s.as_bytes())
}
pub fn sha256_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}
pub fn hmac_sha256_hex(secret: &str, payload: &[u8]) -> String {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(payload);
    hex::encode(mac.finalize().into_bytes())
}
/// 8 位可读公钥短指纹（例如 `ab12 cd34`），用于在多设备一键授权界面核对身份。
pub fn fingerprint(pub_hex: &str) -> String {
    let d = hex::encode(Sha256::digest(pub_hex.as_bytes()));
    format!("{} {}", &d[..4], &d[4..8])
}
/// 设备自路由 8 位短标签（用于 `<dtag>:<task_id>` 句柄寻址）。
pub fn device_tag(device_id: &str) -> String {
    hex::encode(Sha256::digest(device_id.as_bytes()))[..8].to_string()
}
pub fn format_task_handle(device_id: &str, task_id: &str) -> String {
    format!("{}:{task_id}", device_tag(device_id))
}
pub fn parse_task_handle(raw: &str) -> (Option<&str>, &str) {
    if let Some((tag, rest)) = raw.split_once(':')
        && tag.len() == 8
        && tag.bytes().all(|b| b.is_ascii_hexdigit())
        && !rest.is_empty()
    {
        return (Some(tag), rest);
    }
    (None, raw)
}
pub fn normalize_device_slug(raw: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true;
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 48 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "device".into()
    } else {
        trimmed
    }
}
/// 使用对称密钥材料（经 HKDF-SHA256 派生）与 ChaCha20-Poly1305 密封任意字节（前 12 字节为随机 nonce）。
pub fn seal_bytes_with_key(key_material: &[u8], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
    let nonce = random::<12>()?;
    let mut key = Zeroizing::new([0u8; 32]);
    hkdf::Hkdf::<Sha256>::new(None, key_material)
        .expand(aad, &mut *key)
        .map_err(|_| "hkdf")?;
    let cipher = ChaCha20Poly1305::new((&*key).into());
    let mut ct = cipher
        .encrypt(
            (&nonce).into(),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| "seal")?;
    let mut out = Vec::with_capacity(12 + ct.len());
    out.extend_from_slice(&nonce);
    out.append(&mut ct);
    Ok(out)
}
/// 解封 `seal_bytes_with_key` 生成的密文。
pub fn open_bytes_with_key(key_material: &[u8], aad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>> {
    if ciphertext.len() < 12 + 16 {
        return Err("invalid ciphertext".into());
    }
    let (nonce, body) = ciphertext.split_at(12);
    let mut key = Zeroizing::new([0u8; 32]);
    hkdf::Hkdf::<Sha256>::new(None, key_material)
        .expand(aad, &mut *key)
        .map_err(|_| "hkdf")?;
    let cipher = ChaCha20Poly1305::new((&*key).into());
    cipher
        .decrypt(nonce.into(), Payload { msg: body, aad })
        .map_err(|_| "open".into())
}
fn bytes<const N: usize>(s: &str) -> Result<[u8; N]> {
    hex::decode(s)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or("invalid key".into())
}
pub fn sas(owner: &str, bot: &str) -> String {
    let digest = Sha256::digest(format!("DevPulse SAS v1/{owner}/{bot}"));
    format!(
        "{:06}",
        u32::from_be_bytes(digest[..4].try_into().unwrap()) % 1000000
    )
}
impl Frame {
    pub fn is_v2(&self) -> bool {
        self.v == Some(2)
    }
    fn header(&self) -> Vec<u8> {
        if self.v == Some(2) || self.device.is_some() {
            serde_json::to_vec(&(
                if self.v == Some(3) {
                    "miaomo-envelope-v3"
                } else {
                    "miaomo-bot-v2"
                },
                "POST",
                &self.bot,
                self.device.as_deref().unwrap_or(""),
                &self.id,
                self.sent,
                &self.op,
                &self.sender,
                &self.recipient,
                &self.nonce,
            ))
            .unwrap()
        } else {
            serde_json::to_vec(&(
                "devpulse-bot-v1",
                "POST",
                &self.bot,
                &self.id,
                self.sent,
                &self.op,
                &self.sender,
                &self.recipient,
                &self.nonce,
            ))
            .unwrap()
        }
    }
    fn signed(&self) -> Vec<u8> {
        [
            self.header(),
            Sha256::digest(self.sealed.as_bytes()).to_vec(),
        ]
        .concat()
    }
    pub fn verify(&self, peer: &str, max_age: u64) -> Result<()> {
        if self.sender != peer
            || peer.len() != 128
            || !peer.bytes().all(|b| b.is_ascii_hexdigit())
            || self.recipient.len() != 128
            || !self.recipient.bytes().all(|b| b.is_ascii_hexdigit())
            || self.sent.abs_diff(now_ms()) > max_age
            || self.sealed.len() < 32
            || self.sealed.len() > 1_000_000
            || !self.sealed.bytes().all(|b| b.is_ascii_hexdigit())
            || uuid::Uuid::parse_str(&self.id).is_err()
        {
            return Err("invalid frame".into());
        }
        bytes::<12>(&self.nonce)?;
        VerifyingKey::from_bytes(&bytes(&peer[..64])?)
            .and_then(|k| {
                k.verify_strict(
                    &self.signed(),
                    &Signature::from_slice(&hex::decode(&self.signature).unwrap_or_default())?,
                )
            })
            .map_err(|_| "invalid signature".into())
    }
}
impl Identity {
    pub fn generate() -> Result<Self> {
        Ok(Self {
            sign: random()?,
            exchange: random()?,
        })
    }
    pub fn public(&self) -> String {
        format!(
            "{}{}",
            hex::encode(
                SigningKey::from_bytes(&self.sign)
                    .verifying_key()
                    .as_bytes()
            ),
            hex::encode(PublicKey::from(&StaticSecret::from(self.exchange)).as_bytes())
        )
    }
    fn cipher(&self, peer: &str, header: &[u8]) -> Result<ChaCha20Poly1305> {
        let x = PublicKey::from(bytes::<32>(peer.get(64..).ok_or("invalid peer")?)?);
        let shared = StaticSecret::from(self.exchange).diffie_hellman(&x);
        if !shared.was_contributory() {
            return Err("invalid peer".into());
        }
        let mut key = Zeroizing::new([0u8; 32]);
        hkdf::Hkdf::<Sha256>::new(None, shared.as_bytes())
            .expand(header, &mut *key)
            .map_err(|_| "hkdf")?;
        Ok(ChaCha20Poly1305::new((&*key).into()))
    }
    /// A new X25519 key per recipient and event. The Ed25519 signature covers
    /// the routing header, ephemeral public key and ciphertext together.
    pub fn seal_room(&self, room: &str, event: &str, recipient: &str, text: &str) -> Result<Frame> {
        let ephemeral = Identity::generate()?;
        let nonce = random::<12>()?;
        let mut frame = Frame {
            v: Some(3),
            device: Some(event.into()),
            bot: room.into(),
            id: new_id(),
            sent: now_ms(),
            op: "room.message".into(),
            sender: self.public(),
            recipient: recipient.into(),
            nonce: hex::encode(nonce),
            sealed: String::new(),
            signature: String::new(),
        };
        let aad = frame.header();
        let ephemeral_public = PublicKey::from(&StaticSecret::from(ephemeral.exchange));
        let ciphertext = ephemeral
            .cipher(recipient, &aad)?
            .encrypt(
                (&nonce).into(),
                Payload {
                    msg: text.as_bytes(),
                    aad: &aad,
                },
            )
            .map_err(|_| "群消息加密失败")?;
        frame.sealed = hex::encode([ephemeral_public.as_bytes().as_slice(), &ciphertext].concat());
        frame.signature = hex::encode(
            SigningKey::from_bytes(&self.sign)
                .sign(&frame.signed())
                .to_bytes(),
        );
        Ok(frame)
    }

    pub fn open_room(&self, f: &Frame, room: &str, sender: &str) -> Result<String> {
        if f.v != Some(3)
            || f.op != "room.message"
            || f.bot != room
            || f.recipient != self.public()
            || f.device.is_none()
        {
            return Err("群消息来源错误".into());
        }
        f.verify(sender, u64::MAX)?;
        if f.sealed.len() < 96 {
            return Err("群消息不完整".into());
        }
        let (public, ct) = f.sealed.split_at(64);
        let peer = format!("{}{public}", &sender[..64]);
        let aad = f.header();
        let bytes = self
            .cipher(&peer, &aad)?
            .decrypt(
                (&bytes::<12>(&f.nonce)?).into(),
                Payload {
                    msg: &hex::decode(ct).map_err(|_| "群消息编码错误")?,
                    aad: &aad,
                },
            )
            .map_err(|_| "群消息解密失败")?;
        String::from_utf8(bytes).map_err(|_| "群消息格式错误".into())
    }
    pub fn seal(
        &self,
        bot: &str,
        peer: &str,
        op: &str,
        value: &serde_json::Value,
    ) -> Result<Frame> {
        self.seal_inner(None, None, bot, peer, op, value)
    }
    pub fn seal_v2(
        &self,
        bot: &str,
        device: &str,
        peer: &str,
        op: &str,
        value: &serde_json::Value,
    ) -> Result<Frame> {
        self.seal_inner(Some(2), Some(device.into()), bot, peer, op, value)
    }
    fn seal_inner(
        &self,
        v: Option<u8>,
        device: Option<String>,
        bot: &str,
        peer: &str,
        op: &str,
        value: &serde_json::Value,
    ) -> Result<Frame> {
        let nonce = random::<12>()?;
        let mut f = Frame {
            v,
            device,
            bot: bot.into(),
            id: new_id(),
            sent: now_ms(),
            op: op.into(),
            sender: self.public(),
            recipient: peer.into(),
            nonce: hex::encode(nonce),
            sealed: String::new(),
            signature: String::new(),
        };
        let h = f.header();
        f.sealed = hex::encode(
            self.cipher(peer, &h)?
                .encrypt(
                    (&nonce).into(),
                    Payload {
                        msg: Zeroizing::new(value.to_string()).as_bytes(),
                        aad: &h,
                    },
                )
                .map_err(|_| "seal")?,
        );
        f.signature = hex::encode(
            SigningKey::from_bytes(&self.sign)
                .sign(&f.signed())
                .to_bytes(),
        );
        Ok(f)
    }
    pub fn open(&self, f: &Frame, peer: &str, max_age: u64) -> Result<serde_json::Value> {
        f.verify(peer, max_age)?;
        if f.recipient != self.public() {
            return Err("wrong recipient".into());
        }
        let h = f.header();
        let raw = Zeroizing::new(
            self.cipher(peer, &h)?
                .decrypt(
                    (&bytes::<12>(&f.nonce)?).into(),
                    Payload {
                        msg: &hex::decode(&f.sealed).map_err(|_| "hex")?,
                        aad: &h,
                    },
                )
                .map_err(|_| "open")?,
        );
        serde_json::from_slice(&raw).map_err(|_| "invalid payload".into())
    }
    pub fn open_v2(
        &self,
        f: &Frame,
        expected_device: &str,
        peer: &str,
        max_age: u64,
    ) -> Result<serde_json::Value> {
        if !f.is_v2() || f.device.as_deref() != Some(expected_device) {
            return Err("wrong device".into());
        }
        self.open(f, peer, max_age)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sealed_roundtrip() {
        let a = Identity::generate().unwrap();
        let b = Identity::generate().unwrap();
        let mut f = a
            .seal("bot", &b.public(), "rpc", &serde_json::json!("private"))
            .unwrap();
        assert_eq!(b.open(&f, &a.public(), 300000).unwrap(), "private");
        assert!(!serde_json::to_string(&f).unwrap().contains("private"));
        f.op = "claim".into();
        assert!(b.open(&f, &a.public(), 300000).is_err());
    }

    #[test]
    fn sealed_v2_binds_device_and_helpers_work() {
        let dev = Identity::generate().unwrap();
        let bot = Identity::generate().unwrap();
        let mut f = dev
            .seal_v2(
                "bot-1",
                "dev-mac",
                &bot.public(),
                "catalog",
                &serde_json::json!({"ok":true}),
            )
            .unwrap();
        assert!(f.is_v2());
        assert_eq!(
            bot.open_v2(&f, "dev-mac", &dev.public(), 300000).unwrap()["ok"],
            true
        );
        assert!(bot.open_v2(&f, "dev-win", &dev.public(), 300000).is_err());
        f.device = Some("dev-win".into());
        assert!(bot.open(&f, &dev.public(), 300000).is_err());

        let fp = fingerprint(&bot.public());
        assert_eq!(fp.len(), 9);
        let h = format_task_handle("dev-mac", "task-123");
        let (tag, tid) = parse_task_handle(&h);
        assert_eq!(tag, Some(device_tag("dev-mac").as_str()));
        assert_eq!(tid, "task-123");
        assert_eq!(parse_task_handle("plain-task"), (None, "plain-task"));
        assert_eq!(
            normalize_device_slug("Timonx's Mac Mini!"),
            "timonx-s-mac-mini"
        );

        let ct = seal_bytes_with_key(b"master-secret", b"aad-v2", b"hello-headless").unwrap();
        assert_eq!(
            open_bytes_with_key(b"master-secret", b"aad-v2", &ct).unwrap(),
            b"hello-headless"
        );
        assert!(open_bytes_with_key(b"wrong", b"aad-v2", &ct).is_err());
    }
}
