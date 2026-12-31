//! Private Bot wire v1. The transport only sees the authenticated routing header.
use crate::ids::{new_id, now_ms};
use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit,
    aead::{Aead, Payload},
};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};
type Result<T> = std::result::Result<T, String>;

#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct Identity {
    sign: [u8; 32],
    exchange: [u8; 32],
}
#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Frame {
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
    hex::encode(Sha256::digest(s.as_bytes()))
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
    fn header(&self) -> Vec<u8> {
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
    pub fn seal(
        &self,
        bot: &str,
        peer: &str,
        op: &str,
        value: &serde_json::Value,
    ) -> Result<Frame> {
        let nonce = random::<12>()?;
        let mut f = Frame {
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
}
