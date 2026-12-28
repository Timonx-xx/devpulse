//! Hub 整站迁移包加密封装与校验协议（`.dpmig`）。
//!
//! 二进制格式：
//! ```text
//! [8B MAGIC: "DPMIG01\0"]
//! [4B BE manifest_len]
//! [manifest_json (UTF-8 JSON, 含 counts / hashes / kdf 参数 / not_migrated 清单)]
//! [8B BE ciphertext_len]
//! [ciphertext: 24B XNonce || XChaCha20-Poly1305(payload, AAD = manifest_sha256) || 16B Tag]
//! ```
//!
//! 内层 `payload` 二进制布局（避免 Base64 膨胀）：
//! ```text
//! [4B BE payload_version = 1]
//! [32B master_key (.hub-secret.key)]
//! [8B BE db_len][db_bytes (SQLite 一致性快照)]
//! [4B BE attachment_count]
//! repeat attachment_count:
//!   [4B BE sha256_len][sha256 UTF-8]
//!   [4B BE cipher_sha256_len][cipher_sha256 UTF-8]
//!   [4B BE rel_path_len][rel_path UTF-8]
//!   [8B BE size_bytes (i64)]
//!   [8B BE cipher_len][cipher_bytes]
//! ```

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::crypto::{
    argon2id_derive_32, b64_decode_32, b64_encode, canonical_json_serialize, random_bytes,
    sha256_hex, xchacha_decrypt, xchacha_encrypt,
};

pub const MIGRATION_MAGIC: &[u8; 8] = b"DPMIG01\0";
pub const MIGRATION_FORMAT_VERSION: u32 = 1;
const PAYLOAD_VERSION: u32 = 1;
const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024; // 2 MiB
const MAX_ATTACHMENT_COUNT: usize = 100_000;

/// 迁移口令默认 Argon2id 参数（64 MiB / 3 轮 / 1 线程，兼顾抗离线穷举与跨平台速度）。
pub const DEFAULT_KDF_M_KIB: u32 = 64 * 1024;
pub const DEFAULT_KDF_T_COST: u32 = 3;
pub const DEFAULT_KDF_P_COST: u32 = 1;

const MIN_KDF_M_KIB: u32 = 4 * 1024;
const MAX_KDF_M_KIB: u32 = 256 * 1024;
const MIN_KDF_T_COST: u32 = 1;
const MAX_KDF_T_COST: u32 = 10;
const MIN_KDF_P_COST: u32 = 1;
const MAX_KDF_P_COST: u32 = 8;

pub const MIN_MIGRATION_PASSPHRASE_CHARS: usize = 8;

/// Hub 迁移条目计数清单（导出与导入两端逐项比对，确保零遗漏）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MigrationCounts {
    pub users_total: i64,
    pub users_active: i64,
    pub users_disabled: i64,
    pub invites_active: i64,
    pub projects_total: i64,
    pub projects_active: i64,
    pub project_members: i64,
    pub project_env_branches: i64,
    pub capsules: i64,
    pub capsule_events: i64,
    pub capsule_attachments: i64,
    pub capsule_attachment_objects: i64,
    pub capsule_attachment_cipher_bytes: i64,
    pub kb_entries: i64,
    pub kb_revisions: i64,
    pub kb_blobs: i64,
    pub store_items: i64,
    pub store_versions: i64,
    pub store_blobs: i64,
    pub feishu_configured: bool,
    pub feishu_ws_enabled: bool,
    pub feishu_member_bindings: i64,
    pub feishu_project_bindings: i64,
    pub feishu_capsule_cards: i64,
    pub requirement_batches: i64,
    pub requirement_items: i64,
    pub replica_configured: bool,
    pub replica_manifests: i64,
    pub replica_vaults: i64,
    pub replica_epoch_certs: i64,
    pub replica_devices: i64,
    pub audit_logs: i64,
}

/// 迁移包完整性哈希清单（全部小写 SHA-256 hex）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MigrationHashes {
    pub db_sha256: String,
    pub master_key_sha256: String,
    pub attachments_merkle_sha256: String,
    pub payload_sha256: String,
    pub ciphertext_sha256: String,
    pub manifest_sha256: String,
}

/// 显式标注不随迁移包迁移（或迁移后安全重置）的项。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MigrationNotMigratedItem {
    pub key: String,
    pub label: String,
    pub reason: String,
}

pub fn default_not_migrated_items() -> Vec<MigrationNotMigratedItem> {
    vec![
        MigrationNotMigratedItem {
            key: "session_tokens".into(),
            label: "在线登录令牌（tokens）".into(),
            reason: "迁移后统一清零以防跨中心重放；成员切到新地址后使用原用户名密码重新登录一次即可".into(),
        },
        MigrationNotMigratedItem {
            key: "ephemeral_auth".into(),
            label: "临时登录限流计数、OAuth state 与一次性绑定口令".into(),
            reason: "短生命周期运行态，导入新中心时自动清空重置".into(),
        },
        MigrationNotMigratedItem {
            key: "sse_connections".into(),
            label: "实时 SSE 长连接与本机事件游标".into(),
            reason: "成员切换新地址并重新登录后自动建立新连接与游标".into(),
        },
        MigrationNotMigratedItem {
            key: "feishu_webhook_url".into(),
            label: "飞书开放平台 HTTP 事件回调地址与 OAuth 重定向地址".into(),
            reason: "飞书长连接（WebSocket）会在新中心自动重连；如额外配置了公网回调 URL，需在飞书后台改为新地址".into(),
        },
        MigrationNotMigratedItem {
            key: "member_local_assets".into(),
            label: "成员本机代码仓库、本地任务与会话全文".into(),
            reason: "始终驻留成员本机，不上传 Hub；切换团队地址时自动保留原空间与本机目录绑定".into(),
        },
    ]
}

/// 迁移包明文元数据头（外层 `manifest_sha256` 参与 AEAD AAD 绑定防篡改）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MigrationManifest {
    pub format_version: u32,
    pub bundle_id: String,
    pub team_id: String,
    pub team_name: String,
    pub source_hub_version: String,
    pub source_schema_version: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_commit: Option<String>,
    pub exported_at: i64,
    pub exported_by: String,
    pub kdf_salt_b64: String,
    pub kdf_m_kib: u32,
    pub kdf_t_cost: u32,
    pub kdf_p_cost: u32,
    pub counts: MigrationCounts,
    pub hashes: MigrationHashes,
    #[serde(default)]
    pub not_migrated: Vec<MigrationNotMigratedItem>,
}

/// 胶囊加密附件对象条目（保持原加密字节与 SHA-256，不落明文）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationAttachmentEntry {
    pub sha256: String,
    pub cipher_sha256: String,
    pub rel_path: String,
    pub size_bytes: i64,
    pub cipher_bytes: Vec<u8>,
}

/// 迁移包内层受加密载荷（析构时自动清零主密钥）。
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct MigrationInnerPayload {
    pub master_key: [u8; 32],
    #[zeroize(skip)]
    pub db_bytes: Vec<u8>,
    #[zeroize(skip)]
    pub attachments: Vec<MigrationAttachmentEntry>,
}

/// 构造迁移包时的元数据输入。
#[derive(Debug, Clone)]
pub struct MigrationManifestMeta {
    pub bundle_id: String,
    pub team_id: String,
    pub team_name: String,
    pub source_hub_version: String,
    pub source_schema_version: i64,
    pub source_commit: Option<String>,
    pub exported_at: i64,
    pub exported_by: String,
    pub counts: MigrationCounts,
}

/// 计算排序后附件对象集合的确定性汇总哈希。
pub fn compute_attachments_merkle(items: &[MigrationAttachmentEntry]) -> String {
    let mut sorted: Vec<(&str, &str, usize)> = items
        .iter()
        .map(|a| (a.sha256.as_str(), a.cipher_sha256.as_str(), a.cipher_bytes.len()))
        .collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)));
    let mut buf = Vec::with_capacity(sorted.len() * 140 + 32);
    buf.extend_from_slice(b"devpulse-migration-attachments-v1\0");
    for (sha, csha, len) in sorted {
        buf.extend_from_slice(sha.as_bytes());
        buf.push(b':');
        buf.extend_from_slice(csha.as_bytes());
        buf.push(b':');
        buf.extend_from_slice(len.to_string().as_bytes());
        buf.push(b'\n');
    }
    sha256_hex(&buf)
}

fn manifest_core_sha256(manifest: &MigrationManifest) -> Result<String, String> {
    let mut cloned = manifest.clone();
    cloned.hashes.manifest_sha256.clear();
    cloned.hashes.ciphertext_sha256.clear();
    let jcs = canonical_json_serialize(&cloned)
        .map_err(|e| format!("规范序列化迁移清单失败：{e}"))?;
    let mut data = Vec::with_capacity(32 + jcs.len());
    data.extend_from_slice(b"devpulse-migration-manifest-v1\0");
    data.extend_from_slice(jcs.as_bytes());
    Ok(sha256_hex(&data))
}

fn encode_inner_payload(payload: &MigrationInnerPayload) -> Result<Vec<u8>, String> {
    if payload.attachments.len() > MAX_ATTACHMENT_COUNT {
        return Err("迁移包附件对象数量超限".into());
    }
    let att_total: usize = payload
        .attachments
        .iter()
        .map(|a| 4 + a.sha256.len() + 4 + a.cipher_sha256.len() + 4 + a.rel_path.len() + 8 + 8 + a.cipher_bytes.len())
        .sum();
    let mut out = Vec::with_capacity(4 + 32 + 8 + payload.db_bytes.len() + 4 + att_total);
    out.extend_from_slice(&PAYLOAD_VERSION.to_be_bytes());
    out.extend_from_slice(&payload.master_key);
    out.extend_from_slice(&(payload.db_bytes.len() as u64).to_be_bytes());
    out.extend_from_slice(&payload.db_bytes);
    out.extend_from_slice(&(payload.attachments.len() as u32).to_be_bytes());
    for att in &payload.attachments {
        write_str(&mut out, &att.sha256)?;
        write_str(&mut out, &att.cipher_sha256)?;
        write_str(&mut out, &att.rel_path)?;
        out.extend_from_slice(&att.size_bytes.to_be_bytes());
        out.extend_from_slice(&(att.cipher_bytes.len() as u64).to_be_bytes());
        out.extend_from_slice(&att.cipher_bytes);
    }
    Ok(out)
}

fn decode_inner_payload(raw: &[u8]) -> Result<MigrationInnerPayload, String> {
    let mut cursor = 0usize;
    let ver = read_u32(raw, &mut cursor)?;
    if ver != PAYLOAD_VERSION {
        return Err(format!("不支持的迁移载荷版本：{ver}"));
    }
    let key_slice = read_slice(raw, &mut cursor, 32)?;
    let mut master_key = [0u8; 32];
    master_key.copy_from_slice(key_slice);

    let db_len = usize::try_from(read_u64(raw, &mut cursor)?)
        .map_err(|_| "数据库快照长度超出平台范围".to_string())?;
    let db_bytes = read_slice(raw, &mut cursor, db_len)?.to_vec();

    let att_count = read_u32(raw, &mut cursor)? as usize;
    if att_count > MAX_ATTACHMENT_COUNT {
        return Err("附件对象数量超限".into());
    }
    let mut attachments = Vec::with_capacity(att_count);
    for _ in 0..att_count {
        let sha256 = read_str(raw, &mut cursor)?;
        let cipher_sha256 = read_str(raw, &mut cursor)?;
        let rel_path = read_str(raw, &mut cursor)?;
        let size_bytes = read_i64(raw, &mut cursor)?;
        let cipher_len = usize::try_from(read_u64(raw, &mut cursor)?)
            .map_err(|_| "附件密文长度超出平台范围".to_string())?;
        let cipher_bytes = read_slice(raw, &mut cursor, cipher_len)?.to_vec();
        attachments.push(MigrationAttachmentEntry {
            sha256,
            cipher_sha256,
            rel_path,
            size_bytes,
            cipher_bytes,
        });
    }
    if cursor != raw.len() {
        return Err("迁移载荷存在未解析尾随字节".into());
    }
    Ok(MigrationInnerPayload {
        master_key,
        db_bytes,
        attachments,
    })
}

fn write_str(out: &mut Vec<u8>, s: &str) -> Result<(), String> {
    let len = u32::try_from(s.len()).map_err(|_| "字符串长度超限".to_string())?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(s.as_bytes());
    Ok(())
}

fn read_slice<'a>(buf: &'a [u8], cursor: &mut usize, len: usize) -> Result<&'a [u8], String> {
    let end = cursor
        .checked_add(len)
        .ok_or_else(|| "迁移包长度溢出".to_string())?;
    if end > buf.len() {
        return Err("迁移包内容不完整或被截断".into());
    }
    let slice = &buf[*cursor..end];
    *cursor = end;
    Ok(slice)
}

fn read_u32(buf: &[u8], cursor: &mut usize) -> Result<u32, String> {
    let bytes = read_slice(buf, cursor, 4)?;
    Ok(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_u64(buf: &[u8], cursor: &mut usize) -> Result<u64, String> {
    let bytes = read_slice(buf, cursor, 8)?;
    Ok(u64::from_be_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
}

fn read_i64(buf: &[u8], cursor: &mut usize) -> Result<i64, String> {
    let bytes = read_slice(buf, cursor, 8)?;
    Ok(i64::from_be_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
}

fn read_str(buf: &[u8], cursor: &mut usize) -> Result<String, String> {
    let len = read_u32(buf, cursor)? as usize;
    let bytes = read_slice(buf, cursor, len)?;
    std::str::from_utf8(bytes)
        .map(str::to_string)
        .map_err(|_| "迁移包内字符串不是有效 UTF-8".to_string())
}

/// 打包并加密 `.dpmig` 迁移包（默认 Argon2id 参数）。
pub fn pack_migration_bundle(
    payload: &MigrationInnerPayload,
    meta: MigrationManifestMeta,
    passphrase: &str,
) -> Result<(Vec<u8>, MigrationManifest), String> {
    pack_migration_bundle_with_kdf(
        payload,
        meta,
        passphrase,
        DEFAULT_KDF_M_KIB,
        DEFAULT_KDF_T_COST,
        DEFAULT_KDF_P_COST,
    )
}

/// 使用指定 Argon2id 参数打包并加密 `.dpmig` 迁移包。
pub fn pack_migration_bundle_with_kdf(
    payload: &MigrationInnerPayload,
    meta: MigrationManifestMeta,
    passphrase: &str,
    m_kib: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<(Vec<u8>, MigrationManifest), String> {
    let pass = passphrase.trim();
    if pass.chars().count() < MIN_MIGRATION_PASSPHRASE_CHARS {
        return Err(format!("迁移口令至少需要 {MIN_MIGRATION_PASSPHRASE_CHARS} 个字符"));
    }
    validate_kdf_params(m_kib, t_cost, p_cost)?;

    // 打包前校验每个附件的密文哈希，杜绝损坏对象入包
    for att in &payload.attachments {
        let actual_csha = sha256_hex(&att.cipher_bytes);
        if actual_csha != att.cipher_sha256 {
            return Err(format!("附件对象 {} 密文哈希校验失败，中止导出", att.sha256));
        }
    }

    let mut plain_payload = encode_inner_payload(payload)?;
    let db_sha256 = sha256_hex(&payload.db_bytes);
    let master_key_sha256 = sha256_hex(&payload.master_key);
    let attachments_merkle_sha256 = compute_attachments_merkle(&payload.attachments);
    let payload_sha256 = sha256_hex(&plain_payload);

    let salt = random_bytes::<32>().map_err(|e| e.to_string())?;
    let mut manifest = MigrationManifest {
        format_version: MIGRATION_FORMAT_VERSION,
        bundle_id: meta.bundle_id,
        team_id: meta.team_id,
        team_name: meta.team_name,
        source_hub_version: meta.source_hub_version,
        source_schema_version: meta.source_schema_version,
        source_commit: meta.source_commit,
        exported_at: meta.exported_at,
        exported_by: meta.exported_by,
        kdf_salt_b64: b64_encode(&salt),
        kdf_m_kib: m_kib,
        kdf_t_cost: t_cost,
        kdf_p_cost: p_cost,
        counts: meta.counts,
        hashes: MigrationHashes {
            db_sha256,
            master_key_sha256,
            attachments_merkle_sha256,
            payload_sha256,
            ciphertext_sha256: String::new(),
            manifest_sha256: String::new(),
        },
        not_migrated: default_not_migrated_items(),
    };

    let manifest_sha256 = manifest_core_sha256(&manifest)?;
    manifest.hashes.manifest_sha256 = manifest_sha256.clone();

    let mut key = argon2id_derive_32(pass.as_bytes(), &salt, m_kib, t_cost, p_cost)
        .map_err(|e| format!("派生迁移加密密钥失败：{e}"))?;
    let ciphertext = xchacha_encrypt(&key, manifest_sha256.as_bytes(), &plain_payload)
        .map_err(|e| format!("加密迁移包失败：{e}"))?;
    key.zeroize();
    plain_payload.zeroize();

    manifest.hashes.ciphertext_sha256 = sha256_hex(&ciphertext);
    let manifest_json =
        serde_json::to_vec(&manifest).map_err(|e| format!("编码迁移清单失败：{e}"))?;
    if manifest_json.len() > MAX_MANIFEST_BYTES {
        return Err("迁移清单超出最大允许大小".into());
    }

    let mut out = Vec::with_capacity(8 + 4 + manifest_json.len() + 8 + ciphertext.len());
    out.extend_from_slice(MIGRATION_MAGIC);
    out.extend_from_slice(&(manifest_json.len() as u32).to_be_bytes());
    out.extend_from_slice(&manifest_json);
    out.extend_from_slice(&(ciphertext.len() as u64).to_be_bytes());
    out.extend_from_slice(&ciphertext);
    Ok((out, manifest))
}

fn validate_kdf_params(m_kib: u32, t_cost: u32, p_cost: u32) -> Result<(), String> {
    if !(MIN_KDF_M_KIB..=MAX_KDF_M_KIB).contains(&m_kib)
        || !(MIN_KDF_T_COST..=MAX_KDF_T_COST).contains(&t_cost)
        || !(MIN_KDF_P_COST..=MAX_KDF_P_COST).contains(&p_cost)
    {
        return Err("迁移包 KDF 参数超出安全允许范围".into());
    }
    Ok(())
}

fn parse_outer<'a>(bytes: &'a [u8]) -> Result<(MigrationManifest, &'a [u8]), String> {
    if bytes.len() < 8 + 4 + 8 || &bytes[0..8] != MIGRATION_MAGIC {
        return Err("不是有效的 DevPulse 迁移包文件（魔数不匹配）".into());
    }
    let mut cursor = 8usize;
    let manifest_len = read_u32(bytes, &mut cursor)? as usize;
    if manifest_len == 0 || manifest_len > MAX_MANIFEST_BYTES {
        return Err("迁移包清单长度无效".into());
    }
    let manifest_bytes = read_slice(bytes, &mut cursor, manifest_len)?;
    let manifest: MigrationManifest = serde_json::from_slice(manifest_bytes)
        .map_err(|e| format!("解析迁移清单失败：{e}"))?;
    if manifest.format_version != MIGRATION_FORMAT_VERSION {
        return Err(format!("不支持的迁移包格式版本：{}", manifest.format_version));
    }
    validate_kdf_params(manifest.kdf_m_kib, manifest.kdf_t_cost, manifest.kdf_p_cost)?;

    let ct_len = usize::try_from(read_u64(bytes, &mut cursor)?)
        .map_err(|_| "迁移包密文长度超出范围".to_string())?;
    let ciphertext = read_slice(bytes, &mut cursor, ct_len)?;
    if cursor != bytes.len() {
        return Err("迁移包文件末尾存在多余数据".into());
    }

    let expected_manifest_sha = manifest_core_sha256(&manifest)?;
    if expected_manifest_sha != manifest.hashes.manifest_sha256 {
        return Err("迁移清单哈希校验失败，文件可能已被篡改".into());
    }
    let actual_ct_sha = sha256_hex(ciphertext);
    if actual_ct_sha != manifest.hashes.ciphertext_sha256 {
        return Err("迁移包密文哈希校验失败，文件可能损坏或被篡改".into());
    }
    Ok((manifest, ciphertext))
}

/// 免口令核验迁移包外层结构、清单哈希与密文哈希，并返回清单供向导预览。
pub fn inspect_migration_bundle(bytes: &[u8]) -> Result<MigrationManifest, String> {
    let (manifest, _) = parse_outer(bytes)?;
    Ok(manifest)
}

/// 解密并全量校验 `.dpmig` 迁移包（验证口令、AEAD 标签、payload/db/master_key/附件哈希）。
pub fn unpack_migration_bundle(
    bytes: &[u8],
    passphrase: &str,
) -> Result<(MigrationManifest, MigrationInnerPayload), String> {
    let pass = passphrase.trim();
    if pass.is_empty() {
        return Err("请输入迁移包加密口令".into());
    }
    let (manifest, ciphertext) = parse_outer(bytes)?;
    let salt = b64_decode_32(&manifest.kdf_salt_b64)
        .map_err(|e| format!("迁移包盐值格式错误：{e}"))?;
    let mut key = argon2id_derive_32(
        pass.as_bytes(),
        &salt,
        manifest.kdf_m_kib,
        manifest.kdf_t_cost,
        manifest.kdf_p_cost,
    )
    .map_err(|e| format!("派生迁移解密密钥失败：{e}"))?;

    let mut plain = xchacha_decrypt(&key, manifest.hashes.manifest_sha256.as_bytes(), ciphertext)
        .map_err(|_| "迁移口令错误，或迁移包已损坏/被篡改".to_string())?;
    key.zeroize();

    let actual_payload_sha = sha256_hex(&plain);
    if actual_payload_sha != manifest.hashes.payload_sha256 {
        plain.zeroize();
        return Err("迁移包内层载荷哈希校验失败".into());
    }
    let payload = decode_inner_payload(&plain)?;
    plain.zeroize();

    if sha256_hex(&payload.db_bytes) != manifest.hashes.db_sha256 {
        return Err("数据库快照 SHA-256 校验失败".into());
    }
    if sha256_hex(&payload.master_key) != manifest.hashes.master_key_sha256 {
        return Err("主密钥材料 SHA-256 校验失败".into());
    }
    for att in &payload.attachments {
        if sha256_hex(&att.cipher_bytes) != att.cipher_sha256 {
            return Err(format!("附件对象 {} 密文完整性校验失败", att.sha256));
        }
    }
    if compute_attachments_merkle(&payload.attachments) != manifest.hashes.attachments_merkle_sha256 {
        return Err("附件集合汇总哈希校验失败".into());
    }

    Ok((manifest, payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_payload() -> (MigrationInnerPayload, MigrationManifestMeta) {
        let cipher_bytes = b"DPENC1-sample-encrypted-attachment-data".to_vec();
        let att = MigrationAttachmentEntry {
            sha256: sha256_hex(b"plain-attachment"),
            cipher_sha256: sha256_hex(&cipher_bytes),
            rel_path: "ab/abcdef.enc".into(),
            size_bytes: 16,
            cipher_bytes,
        };
        let mut counts = MigrationCounts::default();
        counts.users_total = 4;
        counts.users_active = 3;
        counts.users_disabled = 1;
        counts.projects_total = 2;
        counts.projects_active = 2;
        counts.capsules = 10;
        counts.capsule_attachment_objects = 1;
        counts.capsule_attachment_cipher_bytes = att.cipher_bytes.len() as i64;
        counts.store_items = 5;
        counts.feishu_configured = true;
        counts.feishu_ws_enabled = true;
        counts.replica_configured = true;

        let payload = MigrationInnerPayload {
            master_key: [0x5Au8; 32],
            db_bytes: b"SQLite format 3\0mock-db-content".to_vec(),
            attachments: vec![att],
        };
        let meta = MigrationManifestMeta {
            bundle_id: "mig-test-1".into(),
            team_id: "team-01".into(),
            team_name: "核心研发团队".into(),
            source_hub_version: "0.2.0".into(),
            source_schema_version: 8,
            source_commit: Some("abc1234".into()),
            exported_at: 1_798_200_000_000,
            exported_by: "admin".into(),
            counts,
        };
        (payload, meta)
    }

    #[test]
    fn pack_inspect_and_unpack_roundtrip() {
        let (payload, meta) = sample_payload();
        let (bundle, manifest) =
            pack_migration_bundle_with_kdf(&payload, meta, "StrongPass#2026", 4096, 1, 1).unwrap();

        let inspected = inspect_migration_bundle(&bundle).unwrap();
        assert_eq!(inspected, manifest);
        assert_eq!(inspected.counts.users_total, 4);
        assert_eq!(inspected.counts.store_items, 5);
        assert!(!inspected.not_migrated.is_empty());

        let (unpacked_manifest, unpacked_payload) =
            unpack_migration_bundle(&bundle, "StrongPass#2026").unwrap();
        assert_eq!(unpacked_manifest, manifest);
        assert_eq!(unpacked_payload.master_key, [0x5Au8; 32]);
        assert_eq!(unpacked_payload.db_bytes, b"SQLite format 3\0mock-db-content");
        assert_eq!(unpacked_payload.attachments.len(), 1);
        assert_eq!(unpacked_payload.attachments[0].rel_path, "ab/abcdef.enc");
    }

    #[test]
    fn wrong_passphrase_and_tampering_are_rejected() {
        let (payload, meta) = sample_payload();
        let (bundle, _) =
            pack_migration_bundle_with_kdf(&payload, meta, "StrongPass#2026", 4096, 1, 1).unwrap();

        // 短口令拒绝
        assert!(
            pack_migration_bundle_with_kdf(&payload, sample_payload().1, "short", 4096, 1, 1).is_err()
        );

        // 错误口令拒绝
        assert!(unpack_migration_bundle(&bundle, "WrongPass#2026").is_err());

        // 篡改密文末字节：外层检查即拦截
        let mut tampered_ct = bundle.clone();
        *tampered_ct.last_mut().unwrap() ^= 0x01;
        assert!(inspect_migration_bundle(&tampered_ct).is_err());
        assert!(unpack_migration_bundle(&tampered_ct, "StrongPass#2026").is_err());

        // 篡改清单字节：外层检查即拦截
        let mut tampered_manifest = bundle.clone();
        tampered_manifest[20] ^= 0x01;
        assert!(inspect_migration_bundle(&tampered_manifest).is_err());
    }
}
