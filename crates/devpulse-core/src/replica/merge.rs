//! 因果哈希链 Merkle-DAG 确定性拓扑合并与实体级无损冲突裁决（复用 `sync::merge::merge_lines_3way`）。
//!
//! 规则严格对齐方案 §6.2：
//! 1. **安全撤权优先**：被合法管理员纪元证书吊销的设备，其无早先有效 `hub_receipt` 背书的离线事件一律拒入主链并转入隔离审计表；
//! 2. **确定性全序键**：`(has_valid_old_hub_receipt DESC, old_hub_seq ASC, causal_depth ASC, lamport_ts ASC, wall_time_ms ASC, signer_id ASC, event_hash ASC)`；
//! 3. **多分支闭合**：识别全部无后继 DAG 尖端（`dag_tips`），多分支汇合时生成多父 `merge` 锚点事件；
//! 4. **手动知识库文档**：以最近公共祖先（LCA）为基线调用 `merge_lines_3way`，跨节自动合并、同行冲突保留双版本零丢失；
//! 5. **胶囊并发乐观认领**：已定序 `hub_receipt` 优先；双离线抢单按全序首位胜出，落败方离线排查笔记自动转为 `merge_note` 楼层，临时号 `#H-pending-*` 映射至正式 `#H-<no>` 永久别名。

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::crypto::{CryptoError, DeviceKeyPair};
use crate::replica::events::SignedReplicaEvent;
use crate::sync::merge::{LineMergeResult, merge_lines_3way};

/// 被隔离的违规/吊销设备离线事件记录。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuarantinedEvent {
    pub event: SignedReplicaEvent,
    pub reason: String,
}

/// DAG 合并输出结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DagMergeResult {
    /// 按确定性全序排列后的合法事件列表（已获旧 Hub 回执的事件永远排在离线草稿之前）。
    pub ordered_events: Vec<SignedReplicaEvent>,
    /// 被隔离审计的非法/吊销设备事件。
    pub quarantined: Vec<QuarantinedEvent>,
    /// 合并前各并发分支的尖端 `event_hash`（长度 > 1 时需生成多父 `merge` 锚点闭合 DAG）。
    pub dag_tips: Vec<String>,
    /// 是否需要生成多父 `merge` 锚点事件。
    pub needs_merge_anchor: bool,
}

/// 合并多源异构进度（如 `seq=80` 重建端 + `seq=81..95` 晚归端 + 多端离线草稿）的签名事件集合。
pub fn merge_signed_event_dag(
    events: Vec<SignedReplicaEvent>,
    signer_pubkeys: &HashMap<String, String>,
    trusted_hub_pubkeys: &HashMap<String, String>,
    revoked_device_epochs: &HashMap<String, u64>,
) -> DagMergeResult {
    // 1. 按 event_hash 去重并做作者验签 + 回执验签 + 吊销优先过滤
    let mut unique: HashMap<String, SignedReplicaEvent> = HashMap::new();
    let mut quarantined: Vec<QuarantinedEvent> = Vec::new();

    for ev in events {
        // 已存在同 hash 时优先保留带有效 hub_receipt 的副本
        if let Some(existing) = unique.get(&ev.event_hash) {
            if existing.hub_receipt.is_none() && ev.hub_receipt.is_some() {
                unique.insert(ev.event_hash.clone(), ev);
            }
            continue;
        }
        unique.insert(ev.event_hash.clone(), ev);
    }

    let mut admitted: HashMap<String, (SignedReplicaEvent, bool, i64)> = HashMap::new();

    for (_, ev) in unique {
        // 验证作者签名
        let Some(signer_pk) = signer_pubkeys.get(&ev.signer.device_id) else {
            quarantined.push(QuarantinedEvent {
                reason: format!("签名设备 {} 不在公钥名册中", ev.signer.device_id),
                event: ev,
            });
            continue;
        };
        if let Err(e) = ev.verify_author(signer_pk) {
            quarantined.push(QuarantinedEvent {
                reason: format!("作者验签失败：{e}"),
                event: ev,
            });
            continue;
        }

        // 检查是否具备可信历史 hub_receipt
        let (has_valid_receipt, old_hub_seq) = if let Some(ref r) = ev.hub_receipt {
            let ok = trusted_hub_pubkeys
                .get(&r.hub_instance_id)
                .is_some_and(|pk| ev.verify_hub_receipt(pk).is_ok());
            if ok {
                (true, r.hub_seq)
            } else {
                (false, i64::MAX)
            }
        } else {
            (false, i64::MAX)
        };

        // 安全撤权优先：已被吊销设备若无早先有效 hub_receipt 背书，一律拒入主链并转入隔离审计表
        if let Some(&rev_epoch) = revoked_device_epochs.get(&ev.signer.device_id)
            && !has_valid_receipt
            && ev.team_epoch >= rev_epoch.saturating_sub(1)
        {
            quarantined.push(QuarantinedEvent {
                reason: format!(
                    "设备 {} 已于 epoch={} 被吊销，无早先有效 hub_receipt 背书的离线事件已隔离",
                    ev.signer.device_id, rev_epoch
                ),
                event: ev,
            });
            continue;
        }

        admitted.insert(ev.event_hash.clone(), (ev, has_valid_receipt, old_hub_seq));
    }

    // 2. 计算 DAG 因果深度（带防环保护）与识别所有尖端（无子节点的 event_hash）
    let mut depth_cache: HashMap<String, usize> = HashMap::new();
    let hashes: Vec<String> = admitted.keys().cloned().collect();
    for h in &hashes {
        let mut visiting = HashSet::new();
        compute_depth(h, &admitted, &mut depth_cache, &mut visiting);
    }

    let mut referenced_as_parent: HashSet<String> = HashSet::new();
    for (ev, _, _) in admitted.values() {
        for p in &ev.prev_hashes {
            if admitted.contains_key(p) {
                referenced_as_parent.insert(p.clone());
            }
        }
    }
    let mut dag_tips: Vec<String> = admitted
        .keys()
        .filter(|h| !referenced_as_parent.contains(*h))
        .cloned()
        .collect();
    dag_tips.sort();

    // 3. 按方案 §6.2 确定性全序键排序：
    // (has_valid_old_hub_receipt DESC, old_hub_seq ASC, causal_depth ASC, lamport_ts ASC, wall_time_ms ASC, signer_id ASC, event_hash ASC)
    let mut rows: Vec<(SignedReplicaEvent, bool, i64, usize)> = admitted
        .into_iter()
        .map(|(h, (ev, has_r, seq))| {
            let depth = *depth_cache.get(&h).unwrap_or(&0);
            (ev, has_r, seq, depth)
        })
        .collect();

    rows.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.3.cmp(&b.3))
            .then_with(|| a.0.lamport_ts.cmp(&b.0.lamport_ts))
            .then_with(|| a.0.wall_time_ms.cmp(&b.0.wall_time_ms))
            .then_with(|| a.0.signer.device_id.cmp(&b.0.signer.device_id))
            .then_with(|| a.0.event_hash.cmp(&b.0.event_hash))
    });

    quarantined.sort_by(|a, b| a.event.event_hash.cmp(&b.event.event_hash));

    let ordered_events: Vec<SignedReplicaEvent> = rows.into_iter().map(|(ev, _, _, _)| ev).collect();
    let needs_merge_anchor = dag_tips.len() > 1;

    DagMergeResult {
        ordered_events,
        quarantined,
        dag_tips,
        needs_merge_anchor,
    }
}

fn compute_depth(
    hash: &str,
    admitted: &HashMap<String, (SignedReplicaEvent, bool, i64)>,
    cache: &mut HashMap<String, usize>,
    visiting: &mut HashSet<String>,
) -> usize {
    if let Some(&d) = cache.get(hash) {
        return d;
    }
    if !visiting.insert(hash.to_string()) {
        return 0;
    }
    let depth = admitted
        .get(hash)
        .map(|(ev, _, _)| {
            ev.prev_hashes
                .iter()
                .filter(|p| admitted.contains_key(*p))
                .map(|p| compute_depth(p, admitted, cache, visiting) + 1)
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0);
    visiting.remove(hash);
    cache.insert(hash.to_string(), depth);
    depth
}

/// 生成闭合多分支 DAG 的多父 `merge` 锚点事件。
#[allow(clippy::too_many_arguments)]
pub fn create_dag_merge_anchor(
    team_id: String,
    stream_id: String,
    team_epoch: u64,
    proj_epoch: u64,
    event_id: String,
    user_id: String,
    device_id: String,
    lamport_ts: u64,
    wall_time_ms: i64,
    dag_tips: Vec<String>,
    stream_key: &[u8; 32],
    signer_kp: &DeviceKeyPair,
) -> Result<SignedReplicaEvent, CryptoError> {
    let payload = serde_json::json!({
        "merged_tips": dag_tips,
    });
    SignedReplicaEvent::create_signed_member(
        team_id,
        stream_id,
        team_epoch,
        proj_epoch,
        event_id,
        user_id,
        device_id,
        lamport_ts,
        wall_time_ms,
        dag_tips,
        "merge_anchor".into(),
        "dag_tip".into(),
        "merge".into(),
        0,
        1,
        vec![],
        stream_key,
        payload.to_string().as_bytes(),
        signer_kp,
    )
}

/// 手动知识库文档基于最近公共祖先（LCA）的整行三方合并（直接复用 `sync::merge::merge_lines_3way`）。
pub fn merge_manual_kb_doc_lca(base: &str, local: &str, remote: &str) -> LineMergeResult {
    merge_lines_3way(base, local, remote)
}

/// 单个待裁决的胶囊认领动作（已按 DAG 确定性全序排列）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CapsuleClaimAttempt {
    pub event_hash: String,
    pub capsule_id: String,
    pub claimant_user_id: String,
    pub has_hub_receipt: bool,
    pub investigation_note: Option<String>,
}

/// 落败方离线排查记录自动转成的 `merge_note` 评论楼层。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeNoteFloor {
    pub capsule_id: String,
    pub author_user_id: String,
    pub source_event_hash: String,
    pub kind: String,
    pub body: String,
}

/// 胶囊并发乐观认领收敛结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CapsuleClaimConvergence {
    pub capsule_id: String,
    pub winner_user_id: String,
    pub winner_event_hash: String,
    pub merge_notes: Vec<MergeNoteFloor>,
}

/// 对同一胶囊的并发认领（含在线 `hub_receipt` 与双离线 `optimistic_claim`）执行确定性收敛：
/// - 输入列表已按 DAG 全序排列，首位（尤其是带 `hub_receipt` 者）当选唯一负责人；
/// - 其余落败方的离线排查记录自动转为 `merge_note` 楼层，零信息丢失。
pub fn resolve_concurrent_capsule_claims(
    ordered_claims: &[CapsuleClaimAttempt],
) -> Option<CapsuleClaimConvergence> {
    let winner = ordered_claims.first()?;
    let mut merge_notes = Vec::new();
    for loser in ordered_claims.iter().skip(1) {
        if loser.claimant_user_id == winner.claimant_user_id {
            continue;
        }
        let body = match loser.investigation_note.as_deref().map(str::trim) {
            Some(note) if !note.is_empty() => format!(
                "[离线并发认领合并记录] 成员 {} 的离线排查记录已自动保留：\n{}",
                loser.claimant_user_id, note
            ),
            _ => format!(
                "[离线并发认领合并记录] 成员 {} 曾在离线期间乐观认领，已按全局拓扑序收敛给 {}",
                loser.claimant_user_id, winner.claimant_user_id
            ),
        };
        merge_notes.push(MergeNoteFloor {
            capsule_id: winner.capsule_id.clone(),
            author_user_id: loser.claimant_user_id.clone(),
            source_event_hash: loser.event_hash.clone(),
            kind: "merge_note".into(),
            body,
        });
    }
    Some(CapsuleClaimConvergence {
        capsule_id: winner.capsule_id.clone(),
        winner_user_id: winner.claimant_user_id.clone(),
        winner_event_hash: winner.event_hash.clone(),
        merge_notes,
    })
}

/// 离线临时胶囊号 `#H-pending-*` 到正式 `#H-<no>` 的永久跳转别名映射表。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CapsuleAliasTable {
    pub pending_to_formal: BTreeMap<String, i64>,
}

impl CapsuleAliasTable {
    pub fn bind(&mut self, temp_code: String, formal_no: i64) {
        self.pending_to_formal.insert(temp_code, formal_no);
    }

    pub fn resolve(&self, code: &str) -> Option<String> {
        self.pending_to_formal
            .get(code)
            .map(|no| format!("#H-{no}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{Ed25519Key, random_key_32};

    #[test]
    fn dag_merge_orders_receipted_ahead_of_offline_and_quarantines_revoked_devices() {
        let pm1 = DeviceKeyPair::generate().unwrap();
        let dev1 = DeviceKeyPair::generate().unwrap();
        let revoked_dev = DeviceKeyPair::generate().unwrap();
        let hub_a = Ed25519Key::generate().unwrap();
        let sk = random_key_32().unwrap();

        let mut pks = HashMap::new();
        pks.insert("dev_pm1".into(), pm1.signing_pubkey_b64());
        pks.insert("dev_dev1".into(), dev1.signing_pubkey_b64());
        pks.insert("dev_revoked".into(), revoked_dev.signing_pubkey_b64());

        let mut hub_pks = HashMap::new();
        hub_pks.insert("hub_a".into(), hub_a.pubkey_b64());

        // Event with Hub-A receipt (seq=95, higher wall_time than offline draft, must still come FIRST!)
        let mut e_receipted = SignedReplicaEvent::create_signed_member(
            "tm1".into(),
            "s1".into(),
            2,
            1,
            "ev_95".into(),
            "u_pm1".into(),
            "dev_pm1".into(),
            95,
            5000,
            vec![],
            "capsule".into(),
            "cap_18".into(),
            "upsert".into(),
            0,
            1,
            vec![],
            &sk,
            b"{}",
            &pm1,
        )
        .unwrap();
        e_receipted
            .attach_hub_receipt("hub_a".into(), 2, 95, Some(18), 5010, &hub_a)
            .unwrap();

        // Two concurrent offline optimistic claims from PM1 & Dev1 branching from e_receipted
        let e_pm1_claim = SignedReplicaEvent::create_signed_member(
            "tm1".into(),
            "s1".into(),
            2,
            1,
            "ev_pm1_claim".into(),
            "u_pm1".into(),
            "dev_pm1".into(),
            96,
            6000,
            vec![e_receipted.event_hash.clone()],
            "capsule".into(),
            "cap_18".into(),
            "optimistic_claim".into(),
            1,
            2,
            vec![],
            &sk,
            br#"{"note":"PM1 offline triage"}"#,
            &pm1,
        )
        .unwrap();

        let e_dev1_claim = SignedReplicaEvent::create_signed_member(
            "tm1".into(),
            "s1".into(),
            2,
            1,
            "ev_dev1_claim".into(),
            "u_dev1".into(),
            "dev_dev1".into(),
            96,
            6001,
            vec![e_receipted.event_hash.clone()],
            "capsule".into(),
            "cap_18".into(),
            "optimistic_claim".into(),
            1,
            2,
            vec![],
            &sk,
            br#"{"note":"Dev1 root cause trace"}"#,
            &dev1,
        )
        .unwrap();

        // Offline event from a revoked device without hub_receipt -> MUST be quarantined!
        let e_revoked = SignedReplicaEvent::create_signed_member(
            "tm1".into(),
            "s1".into(),
            2,
            1,
            "ev_evil".into(),
            "u_ex".into(),
            "dev_revoked".into(),
            97,
            6002,
            vec![e_receipted.event_hash.clone()],
            "capsule".into(),
            "cap_18".into(),
            "upsert".into(),
            1,
            2,
            vec![],
            &sk,
            b"{}",
            &revoked_dev,
        )
        .unwrap();

        let mut revoked = HashMap::new();
        revoked.insert("dev_revoked".to_string(), 2u64);

        let res = merge_signed_event_dag(
            vec![e_dev1_claim.clone(), e_revoked.clone(), e_pm1_claim.clone(), e_receipted.clone()],
            &pks,
            &hub_pks,
            &revoked,
        );

        assert_eq!(res.quarantined.len(), 1);
        assert_eq!(res.quarantined[0].event.event_id, "ev_evil");
        assert_eq!(res.ordered_events.len(), 3);
        assert_eq!(res.ordered_events[0].event_id, "ev_95");
        assert!(res.needs_merge_anchor);
        assert_eq!(res.dag_tips.len(), 2);

        // Concurrent optimistic claims converge to single winner + loser's note becomes merge_note!
        let attempts = vec![
            CapsuleClaimAttempt {
                event_hash: res.ordered_events[1].event_hash.clone(),
                capsule_id: "cap_18".into(),
                claimant_user_id: res.ordered_events[1].signer.user_id.clone(),
                has_hub_receipt: false,
                investigation_note: Some("PM1 offline triage".into()),
            },
            CapsuleClaimAttempt {
                event_hash: res.ordered_events[2].event_hash.clone(),
                capsule_id: "cap_18".into(),
                claimant_user_id: res.ordered_events[2].signer.user_id.clone(),
                has_hub_receipt: false,
                investigation_note: Some("Dev1 root cause trace".into()),
            },
        ];
        let conv = resolve_concurrent_capsule_claims(&attempts).unwrap();
        assert_eq!(conv.winner_user_id, "u_pm1");
        assert_eq!(conv.merge_notes.len(), 1);
        assert_eq!(conv.merge_notes[0].kind, "merge_note");
        assert!(conv.merge_notes[0].body.contains("Dev1 root cause trace"));
    }

    #[test]
    fn manual_kb_lca_3way_auto_merges_sections_and_preserves_same_line_conflict() {
        let base = "# Doc\n## Sec A\nalpha\n## Sec B\nbeta\n";
        let local = "# Doc\n## Sec A\nalpha-from-pm1\n## Sec B\nbeta\n";
        let remote = "# Doc\n## Sec A\nalpha\n## Sec B\nbeta-from-dev1\n";
        let clean = merge_manual_kb_doc_lca(base, local, remote);
        assert!(clean.is_clean());
        assert!(clean.merged.contains("alpha-from-pm1"));
        assert!(clean.merged.contains("beta-from-dev1"));

        // Same line edited differently -> preserves BOTH versions cleanly with zero loss!
        let local2 = "# Doc\n## Sec A\nalpha-pm1\n## Sec B\nbeta\n";
        let remote2 = "# Doc\n## Sec A\nalpha-dev1\n## Sec B\nbeta\n";
        let conflicted = merge_manual_kb_doc_lca(base, local2, remote2);
        assert!(!conflicted.is_clean());
        assert_eq!(conflicted.conflicts.len(), 1);
        assert!(conflicted.merged.contains("alpha-pm1"));
        assert!(conflicted.merged.contains("alpha-dev1"));
    }
}
