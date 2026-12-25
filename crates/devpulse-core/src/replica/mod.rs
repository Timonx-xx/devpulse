//! 团队全员完整加密副本与个人多设备同步二期共用内核（`devpulse-core::replica`）。
//!
//! 分层设计：
//! - [`envelope`]：L1/L2/L3 三级信封、`SealedHubVault`（Sign-then-Encrypt + AAD）、
//!   `SnapshotBundleManifest`、四层完整性签名校验器与 L0 反模式排除护栏；
//! - [`store`]：本机 `team-replicas/<team_id>/` 零明文加密副本库、内存按需解密与密码学粉碎。

pub mod backup;
pub mod envelope;
pub mod events;
pub mod gc;
pub mod merge;
pub mod recovery;
pub mod store;
pub mod transport;

pub use envelope::{
    EncryptedStreamSnapshot, FullSnapshotBundle, HubFeishuVaultSecrets, HubVaultInnerPayload,
    KeyDirectoryEntry, SealedHubVault, SnapshotBundleManifest, StreamTip, VaultKeyEnvelope,
    VaultKeyEnvelopeKind, VerificationReport, WrappedStreamKey, build_vault_aad,
    sanitize_l0_excluded_fields, verify_snapshot_bundle,
};
pub use events::{
    EventBlobRef, EventHeader, EventSigner, EventSignerKind, HUB_BRIDGE_ALLOWED_ENTITY_KINDS,
    HubReceipt, ReplicaSyncState, SignedReplicaEvent, enforce_hub_bridge_scope,
};
pub use gc::{
    DEFAULT_REVISION_RETENTION_DAYS, DEFAULT_SOFT_QUOTA_BYTES, DEFAULT_TRIGGER_WATERMARK_PCT,
    MAX_SOFT_QUOTA_BYTES, MIN_SOFT_QUOTA_BYTES, ReplicaGcPolicy, ReplicaGcReport,
    mark_blob_superseded, prune_local_replica_blobs,
};
pub use merge::{
    CapsuleAliasTable, CapsuleClaimAttempt, CapsuleClaimConvergence, DagMergeResult,
    MergeNoteFloor, QuarantinedEvent, create_dag_merge_anchor, merge_manual_kb_doc_lca,
    merge_signed_event_dag, resolve_concurrent_capsule_claims,
};
pub use recovery::{
    ARGON2_PROD_M_KIB, ARGON2_PROD_P_COST, ARGON2_PROD_T_COST, OffboardingChecklist, RebindInvite,
    RecoveryMasterCard, RecoveryRootKeys, RevocationReceipt, ShamirShare, TeamEpochCertificate,
    WrappedCustodianShare, combine_secret_shamir, default_quorum_for_team_size,
    derive_recovery_card_kek, derive_recovery_card_kek_unchecked_cost, split_secret_shamir,
    unwrap_share_for_custodian, verify_epoch_cert_chain, wrap_share_for_custodian,
};
pub use store::{LocalReplicaStore, ReplicaStoreError};
pub use transport::{
    GitEncryptedRepoTransport, InMemoryBlindRelayTransport, PERSONAL_SYNC_V2_FORMAT,
    PersonalDraftCapsule, PersonalSyncEngine, PersonalSyncKey, PersonalSyncPayload,
    PromptRuleSnippet, ReplicaTransport,
};
