//! 团队全员完整加密副本与个人多设备同步二期共用内核（`devpulse-core::replica`）。
//!
//! 分层设计：
//! - [`envelope`]：L1/L2/L3 三级信封、`SealedHubVault`（Sign-then-Encrypt + AAD）、
//!   `SnapshotBundleManifest`、四层完整性签名校验器与 L0 反模式排除护栏；
//! - [`store`]：本机 `team-replicas/<team_id>/` 零明文加密副本库、内存按需解密与密码学粉碎。

pub mod envelope;
pub mod store;

pub use envelope::{
    EncryptedStreamSnapshot, FullSnapshotBundle, HubFeishuVaultSecrets, HubVaultInnerPayload,
    KeyDirectoryEntry, SealedHubVault, SnapshotBundleManifest, StreamTip, VaultKeyEnvelope,
    VaultKeyEnvelopeKind, VerificationReport, WrappedStreamKey, build_vault_aad,
    sanitize_l0_excluded_fields, verify_snapshot_bundle,
};
pub use store::{LocalReplicaStore, ReplicaStoreError};
