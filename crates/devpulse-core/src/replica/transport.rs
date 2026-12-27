//! 可插拔传输层（`ReplicaTransport`）与个人多设备同步二期共用加密 CAS 引擎。
//!
//! 与团队完整加密副本共用同一套密码学（`XChaCha20-Poly1305` + `Ed25519` + 双哈希 CAS + `SignedReplicaEvent`）：
//! - `GitEncryptedRepoTransport`：无服务器 Git 私有密文仓（远端零明文，兼容读取一期 `SYNC_FORMAT=1`）；
//! - `PersonalSyncEngine`：使用本人 `PersonalSyncKey` 端到端加密个人任务标题、个人草稿胶囊、
//!   跨机提示词/规则片段与已完成任务结论摘要，同时支持 `GitEncryptedRepoTransport` 与团队 Hub 盲中继双通道
//!   （Hub 与团队管理员 0 明文可见）。

use std::collections::HashMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::crypto::{
    CryptoError, DeviceKeyPair, EncTier, EncryptedCasBlob, b64_decode_32, b64_encode,
    hkdf_derive_32, random_key_32,
};
use crate::ids::{new_id, now_ms};
use crate::replica::events::{EventBlobRef, SignedReplicaEvent};
use crate::replica::store::ReplicaStoreError;
use crate::sync::SyncRecord;

/// 个人多设备同步二期加密格式版本号（同时兼容导入一期 `SYNC_FORMAT=1`）。
pub const PERSONAL_SYNC_V2_FORMAT: i64 = 2;

/// 个人多设备端到端加密主密钥（绝不离开本人设备，Hub 盲中继与 Git 远端均 0 明文可见）。
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct PersonalSyncKey([u8; 32]);

impl fmt::Debug for PersonalSyncKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PersonalSyncKey([REDACTED])")
    }
}

impl PersonalSyncKey {
    pub fn generate() -> Result<Self, CryptoError> {
        Ok(Self(random_key_32()?))
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn derive_from_seed(seed: &[u8; 32], personal_space_id: &str) -> Result<Self, CryptoError> {
        let key = hkdf_derive_32(
            seed,
            b"devpulse-personal-sync-v2",
            personal_space_id.as_bytes(),
        )?;
        Ok(Self(key))
    }

    pub fn from_b64(raw: &str) -> Result<Self, CryptoError> {
        Ok(Self(b64_decode_32(raw)?))
    }

    pub fn to_b64(&self) -> String {
        b64_encode(&self.0)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// 个人多设备同步二期载荷（端到端加密后入 CAS，仍严守不搬代码仓与会话全文红线）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PersonalSyncPayload {
    pub format: i64,
    pub device_id: String,
    pub device_name: String,
    /// 加密保护的任务标题映射（task_id -> title）
    #[serde(default)]
    pub task_titles: HashMap<String, String>,
    /// 个人本机草稿胶囊摘要
    #[serde(default)]
    pub draft_capsules: Vec<PersonalDraftCapsule>,
    /// 跨机复用的提示词/规则片段
    #[serde(default)]
    pub prompt_snippets: Vec<PromptRuleSnippet>,
    /// 已完成任务结论摘要（仅结论，不含代码与会话全文）
    #[serde(default)]
    pub completed_summaries: HashMap<String, String>,
    /// 兼容携带的一期结构化 `SyncRecord`
    #[serde(default)]
    pub compat_v1_records: Vec<SyncRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PersonalDraftCapsule {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PromptRuleSnippet {
    pub id: String,
    pub title: String,
    pub content: String,
    pub updated_at: i64,
}

/// 统一可插拔加密副本传输层接口（团队副本与个人多设备二期共用）。
pub trait ReplicaTransport {
    fn transport_name(&self) -> &'static str;

    fn push_batch(
        &mut self,
        stream_id: &str,
        events: &[SignedReplicaEvent],
        blobs: &[EncryptedCasBlob],
    ) -> Result<usize, ReplicaStoreError>;

    fn pull_batch(
        &self,
        stream_id: &str,
        after_index: usize,
    ) -> Result<(Vec<SignedReplicaEvent>, Vec<EncryptedCasBlob>), ReplicaStoreError>;
}

/// 基于私有 Git 工作目录的加密 CAS + 签名事件传输层（远端零明文，兼容一期 `devices/` 目录共存）。
pub struct GitEncryptedRepoTransport {
    repo_root: PathBuf,
}

impl GitEncryptedRepoTransport {
    pub fn new(repo_root: impl AsRef<Path>) -> Self {
        Self {
            repo_root: repo_root.as_ref().to_path_buf(),
        }
    }

    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    fn safe_stream_dir(&self, stream_id: &str) -> Result<PathBuf, ReplicaStoreError> {
        let safe: String = stream_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if safe.is_empty() {
            return Err(ReplicaStoreError::Invalid("无效 stream_id".into()));
        }
        Ok(self.repo_root.join("v2-replica").join("streams").join(safe))
    }

    fn blob_file(&self, cipher_sha256: &str) -> Result<PathBuf, ReplicaStoreError> {
        if cipher_sha256.len() < 4 || !cipher_sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ReplicaStoreError::Invalid("非法 cipher_sha256".into()));
        }
        Ok(self
            .repo_root
            .join("v2-replica")
            .join("blobs")
            .join(&cipher_sha256[..2])
            .join(format!("{cipher_sha256}.json")))
    }

    /// 兼容读取一期明文 `SYNC_FORMAT=1` 目录 `devices/<device_id>/log/*.jsonl`。
    pub fn read_legacy_v1_records(&self) -> Result<Vec<(String, Vec<SyncRecord>)>, ReplicaStoreError> {
        let devices_dir = self.repo_root.join("devices");
        if !devices_dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        for entry in fs::read_dir(&devices_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let dev_id = entry.file_name().to_string_lossy().to_string();
            let log_dir = path.join("log");
            if !log_dir.exists() {
                continue;
            }
            let mut files: Vec<PathBuf> = fs::read_dir(&log_dir)?
                .filter_map(|e| e.ok().map(|x| x.path()))
                .filter(|p| p.extension().is_some_and(|ext| ext == "jsonl"))
                .collect();
            files.sort();
            let mut records = Vec::new();
            for f in files {
                let text = fs::read_to_string(&f)?;
                for line in text.lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(rec) = serde_json::from_str::<SyncRecord>(trimmed) {
                        records.push(rec);
                    }
                }
            }
            out.push((dev_id, records));
        }
        Ok(out)
    }
}

impl ReplicaTransport for GitEncryptedRepoTransport {
    fn transport_name(&self) -> &'static str {
        "git_encrypted_repo"
    }

    fn push_batch(
        &mut self,
        stream_id: &str,
        events: &[SignedReplicaEvent],
        blobs: &[EncryptedCasBlob],
    ) -> Result<usize, ReplicaStoreError> {
        let stream_dir = self.safe_stream_dir(stream_id)?;
        fs::create_dir_all(&stream_dir)?;

        for blob in blobs {
            blob.verify_ciphertext_hash()?;
            let path = self.blob_file(&blob.cipher_sha256)?;
            if !path.exists() {
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let raw = serde_json::to_vec(blob)?;
                fs::write(&path, raw)?;
            }
        }

        let events_file = stream_dir.join("events.jsonl");
        let mut existing_hashes = std::collections::HashSet::new();
        if events_file.exists() {
            let text = fs::read_to_string(&events_file)?;
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                if let Ok(ev) = serde_json::from_str::<SignedReplicaEvent>(line) {
                    existing_hashes.insert(ev.event_hash);
                }
            }
        }

        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&events_file)?;
        let mut pushed = 0usize;
        for ev in events {
            if existing_hashes.insert(ev.event_hash.clone()) {
                writeln!(f, "{}", serde_json::to_string(ev)?)?;
                pushed += 1;
            }
        }
        Ok(pushed)
    }

    fn pull_batch(
        &self,
        stream_id: &str,
        after_index: usize,
    ) -> Result<(Vec<SignedReplicaEvent>, Vec<EncryptedCasBlob>), ReplicaStoreError> {
        let events_file = self.safe_stream_dir(stream_id)?.join("events.jsonl");
        if !events_file.exists() {
            return Ok((Vec::new(), Vec::new()));
        }
        let text = fs::read_to_string(&events_file)?;
        let mut events = Vec::new();
        let mut needed = std::collections::BTreeSet::new();
        for (idx, line) in text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .enumerate()
        {
            if idx < after_index {
                continue;
            }
            let ev: SignedReplicaEvent = serde_json::from_str(line)?;
            for b in &ev.blob_refs {
                needed.insert(b.cipher_sha256.clone());
            }
            events.push(ev);
        }
        let mut blobs = Vec::with_capacity(needed.len());
        for h in needed {
            let path = self.blob_file(&h)?;
            let raw = fs::read(&path)?;
            let blob: EncryptedCasBlob = serde_json::from_slice(&raw)?;
            blob.verify_ciphertext_hash()?;
            blobs.push(blob);
        }
        Ok((events, blobs))
    }
}

/// 内存盲中继模拟传输层（或供 Hub 盲中继客户端封装），验证 Hub/管理员 0 明文可见。
#[derive(Default)]
pub struct InMemoryBlindRelayTransport {
    pub events_by_stream: HashMap<String, Vec<SignedReplicaEvent>>,
    pub blobs: HashMap<String, EncryptedCasBlob>,
}

impl ReplicaTransport for InMemoryBlindRelayTransport {
    fn transport_name(&self) -> &'static str {
        "hub_blind_relay"
    }

    fn push_batch(
        &mut self,
        stream_id: &str,
        events: &[SignedReplicaEvent],
        blobs: &[EncryptedCasBlob],
    ) -> Result<usize, ReplicaStoreError> {
        for b in blobs {
            b.verify_ciphertext_hash()?;
            self.blobs.entry(b.cipher_sha256.clone()).or_insert_with(|| b.clone());
        }
        let list = self.events_by_stream.entry(stream_id.to_string()).or_default();
        let mut pushed = 0usize;
        for ev in events {
            if !list.iter().any(|x| x.event_hash == ev.event_hash) {
                list.push(ev.clone());
                pushed += 1;
            }
        }
        Ok(pushed)
    }

    fn pull_batch(
        &self,
        stream_id: &str,
        after_index: usize,
    ) -> Result<(Vec<SignedReplicaEvent>, Vec<EncryptedCasBlob>), ReplicaStoreError> {
        let Some(list) = self.events_by_stream.get(stream_id) else {
            return Ok((Vec::new(), Vec::new()));
        };
        let events: Vec<SignedReplicaEvent> = list.iter().skip(after_index).cloned().collect();
        let mut needed = std::collections::BTreeSet::new();
        for ev in &events {
            for r in &ev.blob_refs {
                needed.insert(r.cipher_sha256.clone());
            }
        }
        let mut blobs = Vec::new();
        for h in needed {
            if let Some(b) = self.blobs.get(&h) {
                blobs.push(b.clone());
            }
        }
        Ok((events, blobs))
    }
}

/// 个人多设备同步二期引擎（复用统一加密 CAS + `SignedReplicaEvent` 内核，兼容 Git 密文仓与 Hub 盲中继）。
pub struct PersonalSyncEngine {
    personal_space_id: String,
    device_id: String,
    personal_key: PersonalSyncKey,
    device_kp: DeviceKeyPair,
}

impl PersonalSyncEngine {
    pub fn new(
        personal_space_id: String,
        device_id: String,
        personal_key: PersonalSyncKey,
        device_kp: DeviceKeyPair,
    ) -> Self {
        Self {
            personal_space_id,
            device_id,
            personal_key,
            device_kp,
        }
    }

    pub fn stream_id(&self) -> String {
        format!("personal:{}", self.personal_space_id)
    }

    /// 将个人二期载荷加密装入 CAS Blob、签发 `SignedReplicaEvent`，并经指定传输层推送。
    pub fn seal_and_push<T: ReplicaTransport>(
        &self,
        transport: &mut T,
        prev_hashes: Vec<String>,
        lamport_ts: u64,
        payload: &PersonalSyncPayload,
    ) -> Result<(SignedReplicaEvent, EncryptedCasBlob), ReplicaStoreError> {
        let stream_id = self.stream_id();
        let plain = serde_json::to_vec(payload)?;
        let blob = EncryptedCasBlob::seal(
            self.personal_key.as_bytes(),
            stream_id.as_bytes(),
            EncTier::Tek,
            &plain,
        )?;
        let blob_ref = EventBlobRef {
            role: "personal_sync_v2".into(),
            plain_sha256: blob.plain_sha256.clone(),
            cipher_sha256: blob.cipher_sha256.clone(),
            padded_cipher_len: blob.padded_cipher_len,
            enc_tier: EncTier::Tek,
        };
        let event = SignedReplicaEvent::create_signed_member(
            self.personal_space_id.clone(),
            stream_id.clone(),
            1,
            1,
            new_id(),
            "personal_owner".into(),
            self.device_id.clone(),
            lamport_ts,
            now_ms(),
            prev_hashes,
            "personal_sync_v2".into(),
            self.device_id.clone(),
            "upsert".into(),
            0,
            lamport_ts as i64,
            vec![blob_ref],
            self.personal_key.as_bytes(),
            serde_json::json!({ "blob": blob.cipher_sha256 })
                .to_string()
                .as_bytes(),
            &self.device_kp,
        )?;
        transport.push_batch(&stream_id, std::slice::from_ref(&event), std::slice::from_ref(&blob))?;
        Ok((event, blob))
    }

    /// 从传输层拉取并验签解密所有个人二期加密载荷。
    pub fn pull_and_open<T: ReplicaTransport>(
        &self,
        transport: &T,
        after_index: usize,
        trusted_device_pubkeys: &HashMap<String, String>,
    ) -> Result<Vec<(SignedReplicaEvent, PersonalSyncPayload)>, ReplicaStoreError> {
        let stream_id = self.stream_id();
        let (events, blobs) = transport.pull_batch(&stream_id, after_index)?;
        let blob_map: HashMap<String, EncryptedCasBlob> = blobs
            .into_iter()
            .map(|b| (b.cipher_sha256.clone(), b))
            .collect();
        let mut out = Vec::with_capacity(events.len());
        for ev in events {
            let pk = trusted_device_pubkeys
                .get(&ev.signer.device_id)
                .ok_or_else(|| {
                    ReplicaStoreError::Crypto(CryptoError::EventChain(format!(
                        "个人设备 {} 不在受信任设备列表",
                        ev.signer.device_id
                    )))
                })?;
            ev.verify_author(pk)?;
            let blob_ref = ev.blob_refs.first().ok_or_else(|| {
                ReplicaStoreError::Invalid("个人同步事件缺少加密块引用".into())
            })?;
            let blob = blob_map.get(&blob_ref.cipher_sha256).ok_or_else(|| {
                ReplicaStoreError::Crypto(CryptoError::CipherHashMismatch(format!(
                    "缺少个人加密块 {}",
                    blob_ref.cipher_sha256
                )))
            })?;
            let pt = blob.open(self.personal_key.as_bytes(), stream_id.as_bytes())?;
            let payload: PersonalSyncPayload = serde_json::from_slice(&pt)?;
            out.push((ev, payload));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_sync_v2_reuses_encrypted_cas_over_git_and_blind_relay_with_zero_plaintext() {
        let tmp = std::env::temp_dir().join(format!("dp_personal_v2_{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();

        let personal_key = PersonalSyncKey::generate().unwrap();
        let mac_kp = DeviceKeyPair::generate().unwrap();
        let win_kp = DeviceKeyPair::generate().unwrap();
        let mut trusted = HashMap::new();
        trusted.insert("dev_mac".into(), mac_kp.signing_pubkey_b64());
        trusted.insert("dev_win".into(), win_kp.signing_pubkey_b64());

        let mac_engine = PersonalSyncEngine::new(
            "ps_001".into(),
            "dev_mac".into(),
            personal_key.clone(),
            mac_kp,
        );
        let win_engine = PersonalSyncEngine::new(
            "ps_001".into(),
            "dev_win".into(),
            personal_key,
            win_kp,
        );

        let mut titles = HashMap::new();
        titles.insert("task_1".into(), "SECRET_PERSONAL_TASK_TITLE_MAC".into());
        let payload = PersonalSyncPayload {
            format: PERSONAL_SYNC_V2_FORMAT,
            device_id: "dev_mac".into(),
            device_name: "DevWorkstation".into(),
            task_titles: titles,
            draft_capsules: vec![PersonalDraftCapsule {
                id: "draft_1".into(),
                title: "DRAFT_CAPSULE_PRIVATE".into(),
                summary: "investigated root cause".into(),
                updated_at: now_ms(),
            }],
            prompt_snippets: vec![PromptRuleSnippet {
                id: "snip_1".into(),
                title: "Rust Checklist".into(),
                content: "always run clippy".into(),
                updated_at: now_ms(),
            }],
            completed_summaries: HashMap::new(),
            compat_v1_records: vec![],
        };

        // Channel 1: GitEncryptedRepoTransport (zero plaintext on disk!)
        let mut git_tx = GitEncryptedRepoTransport::new(&tmp);
        mac_engine.seal_and_push(&mut git_tx, vec![], 1, &payload).unwrap();

        // Scan entire repo dir: ZERO plaintext of personal task title or draft capsule!
        for entry in walk_files(&tmp) {
            let content = fs::read_to_string(&entry).unwrap_or_default();
            assert!(!content.contains("SECRET_PERSONAL_TASK_TITLE_MAC"));
            assert!(!content.contains("DRAFT_CAPSULE_PRIVATE"));
        }

        let pulled_git = win_engine.pull_and_open(&git_tx, 0, &trusted).unwrap();
        assert_eq!(pulled_git.len(), 1);
        assert_eq!(
            pulled_git[0].1.task_titles.get("task_1").map(String::as_str),
            Some("SECRET_PERSONAL_TASK_TITLE_MAC")
        );

        // Channel 2: HubBlindRelayTransport (same kernel, Hub sees 0 plaintext!)
        let mut relay_tx = InMemoryBlindRelayTransport::default();
        mac_engine
            .seal_and_push(&mut relay_tx, vec![], 2, &payload)
            .unwrap();
        let relay_dump = serde_json::to_string(&relay_tx.blobs).unwrap();
        assert!(!relay_dump.contains("SECRET_PERSONAL_TASK_TITLE_MAC"));
        let pulled_relay = win_engine.pull_and_open(&relay_tx, 0, &trusted).unwrap();
        assert_eq!(pulled_relay.len(), 1);
        assert_eq!(pulled_relay[0].1.draft_capsules[0].title, "DRAFT_CAPSULE_PRIVATE");

        let _ = fs::remove_dir_all(&tmp);
    }

    fn walk_files(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(rd) = fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    out.extend(walk_files(&p));
                } else {
                    out.push(p);
                }
            }
        }
        out
    }
}
