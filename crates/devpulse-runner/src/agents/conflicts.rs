//! 规则 / Skills / MCP 冲突扫描：把「谁生效、谁让位」整理成设置页可直接展示的清单。
//!
//! 只读取已解析的内存上下文，不碰磁盘上的原生文件；输出只含名称、路径、行号与脱敏目标，
//! 不含规则正文、环境变量值、请求头值或 URL 查询参数。

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use super::dedup::{RuleArbitrationMode, arbitrate_six_slots, conflict_fingerprint};
use super::discovery_cache::{IgnoredConflictEntry, NativeMcpView, ParsedNativeContext, normalize_path_key};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeConflictItem {
    /// `rules` | `skills` | `mcp`，对应设置页同名分区。
    pub area: String,
    /// `rule_slot` | `rule_shadowed` | `rule_duplicate` | `skill_shadowed` | `mcp_shadowed` | `mcp_same_target` | `mcp_devpulse_name`
    pub kind: String,
    pub title: String,
    /// 现在生效的一方。
    pub winner: String,
    pub winner_path: Option<String>,
    /// 被覆盖、让位或重复的一方。
    pub loser: String,
    pub loser_path: Option<String>,
    /// 怎么处理。
    pub advice: String,
    /// 稳定冲突指纹（用于「忽略此冲突」同名同路径持久匹配与撤销）。
    #[serde(default)]
    pub conflict_key: Option<String>,
    /// 差量停用目标类型：`skill_path` | `rule_path` | `mcp_name` | `mcp_path`。
    #[serde(default)]
    pub disable_target_kind: Option<String>,
    /// 差量停用目标值（仅保存在 DevPulse 本机覆盖，不删文件不写回原生配置）。
    #[serde(default)]
    pub disable_target_value: Option<String>,
}

fn slot_title(slot: &str) -> &'static str {
    match slot {
        "git_push_safety" => "自动推送要求与安全红线冲突",
        "commit_convention" => "提交格式要求不一致",
        "doc_sync_target" => "文档同步位置不一致",
        "mcp_collision" => "MCP 与 DevPulse 服务同名",
        _ => "规则要求不一致",
    }
}

fn mcp_label(m: &NativeMcpView) -> String {
    if m.sanitized_target.is_empty() {
        m.name.clone()
    } else {
        format!("{}（{}）", m.name, m.sanitized_target)
    }
}

/// 扫描当前视角（全局或某项目）下仍然生效的冲突；已停用或已忽略的不再计入。
pub fn scan_conflicts(
    ctx: &ParsedNativeContext,
    mode: RuleArbitrationMode,
    slot_overrides: &BTreeMap<String, String>,
    devpulse_mcp_names: &[String],
) -> Vec<NativeConflictItem> {
    scan_conflicts_with_ignored(ctx, mode, slot_overrides, devpulse_mcp_names, &[])
}

/// 扫描冲突并过滤已持久忽略（同名同路径）的条目。
pub fn scan_conflicts_with_ignored(
    ctx: &ParsedNativeContext,
    mode: RuleArbitrationMode,
    slot_overrides: &BTreeMap<String, String>,
    devpulse_mcp_names: &[String],
    ignored: &[IgnoredConflictEntry],
) -> Vec<NativeConflictItem> {
    let p = &ctx.profile;
    let mut out = Vec::new();

    // 规则与 DevPulse 约定、MCP 与 DevPulse 服务同名：与派活时使用同一套裁决
    let mut mcp_named = Vec::new();
    for r in arbitrate_six_slots(ctx, mode, false, slot_overrides, devpulse_mcp_names) {
        let (area, kind, advice) = match r.slot.as_str() {
            "skill_sop_overlap" | "rule_shadowed" | "rule_duplicate" | "mcp_shadowed" => continue,
            "mcp_collision" => ("mcp", "mcp_devpulse_name", "不需要本机这一份时，可在 MCP 分区停用。"),
            "git_push_safety" => ("rules", "rule_slot", "安全红线始终优先，建议修改规则文件中的这一行。"),
            _ => ("rules", "rule_slot", "可切换到项目视角，用「冲突策略」改变哪一方优先。"),
        };
        let item = NativeConflictItem {
            area: area.into(),
            kind: kind.into(),
            title: slot_title(&r.slot).into(),
            winner: r.winner_label,
            winner_path: r.winner_raw_path.or(r.winner_source_path),
            loser: r.overridden_label,
            loser_path: r.overridden_raw_path.or(r.overridden_source_path),
            advice: advice.into(),
            conflict_key: r.conflict_key,
            disable_target_kind: r.disable_target_kind,
            disable_target_value: r.disable_target_value,
        };
        if area == "mcp" { mcp_named.push(item) } else { out.push(item) }
    }

    // 内容完全相同或被遮蔽的规则（已在工作台差量停用则不再计入）
    let loaded: Vec<_> = p.rules.iter().filter(|r| r.actually_loaded && !r.overridden && r.bytes > 0).collect();
    for r in p.rules.iter().filter(|r| !r.actually_loaded && !r.overridden) {
        if let Some(first) = loaded.iter().find(|w| (w.layer == "user_global") == (r.layer == "user_global")) {
            out.push(NativeConflictItem {
                area: "rules".into(),
                kind: "rule_shadowed".into(),
                title: "规则未加载".into(),
                winner: first.path.clone(),
                winner_path: Some(first.raw_path.clone()),
                loser: r.path.clone(),
                loser_path: Some(r.raw_path.clone()),
                advice: "当前产品按优先级或指定路径加载规则，可保留生效版并停用被遮蔽版。".into(),
                conflict_key: Some(conflict_fingerprint(
                    "rule_shadowed",
                    &r.path,
                    Some(&first.raw_path),
                    Some(&r.raw_path),
                )),
                disable_target_kind: Some("rule_path".into()),
                disable_target_value: Some(r.raw_path.clone()),
            });
        }
    }
    for (i, r) in loaded.iter().enumerate() {
        if let Some(first) = loaded[..i].iter().find(|x| x.content_hash == r.content_hash) {
            out.push(NativeConflictItem {
                area: "rules".into(),
                kind: "rule_duplicate".into(),
                title: "规则内容重复".into(),
                winner: first.path.clone(),
                winner_path: Some(first.raw_path.clone()),
                loser: r.path.clone(),
                loser_path: Some(r.raw_path.clone()),
                advice: "两份内容相同，可保留生效版并在工作台停用重复版，不删原文件。".into(),
                conflict_key: Some(conflict_fingerprint(
                    "rule_duplicate",
                    &r.path,
                    Some(&first.raw_path),
                    Some(&r.raw_path),
                )),
                disable_target_kind: Some("rule_path".into()),
                disable_target_value: Some(r.raw_path.clone()),
            });
        }
    }

    // 同名 Skill 遮蔽
    for sk in p.skills.iter().filter(|s| s.shadowed_by.is_some() && !s.overridden) {
        let win = p
            .skills
            .iter()
            .find(|w| w.shadowed_by.is_none() && w.name.eq_ignore_ascii_case(&sk.name));
        let winner_raw = win.map(|w| w.raw_path.clone());
        out.push(NativeConflictItem {
            area: "skills".into(),
            kind: "skill_shadowed".into(),
            title: format!("同名 Skill：{}", sk.name),
            winner: win.map(|w| w.path.clone()).unwrap_or_else(|| sk.name.clone()),
            winner_path: winner_raw.clone(),
            loser: sk.path.clone(),
            loser_path: Some(sk.raw_path.clone()),
            advice: "同名时只加载一份，可直接保留生效版并在工作台停用被遮蔽版（不删文件）。".into(),
            conflict_key: Some(conflict_fingerprint(
                "skill_sop_overlap",
                &sk.name,
                winner_raw.as_deref(),
                Some(&sk.raw_path),
            )),
            disable_target_kind: Some("skill_path".into()),
            disable_target_value: Some(sk.raw_path.clone()),
        });
    }

    // MCP：同名多处定义
    let live = |name: &str| p.mcps.iter().find(|m| m.effective_enabled && m.name == name);
    for lost in ctx.shadowed_mcps.iter().filter(|m| !m.overridden) {
        let Some(win) = live(&lost.name) else { continue };
        if win.source_path == lost.source_path {
            continue;
        }
        let target_val = format!("{}@{}", lost.name.to_ascii_lowercase(), normalize_path_key(&lost.raw_source_path));
        out.push(NativeConflictItem {
            area: "mcp".into(),
            kind: "mcp_shadowed".into(),
            title: format!("同名 MCP：{}", lost.name),
            winner: mcp_label(win),
            winner_path: Some(win.raw_source_path.clone()),
            loser: mcp_label(lost),
            loser_path: Some(lost.raw_source_path.clone()),
            advice: "多处配置了同名服务，只使用其中一处，可停用被遮蔽项或对比原配置文件。".into(),
            conflict_key: Some(conflict_fingerprint(
                "mcp_shadowed",
                &lost.name,
                Some(&win.raw_source_path),
                Some(&lost.raw_source_path),
            )),
            disable_target_kind: Some("mcp_path".into()),
            disable_target_value: Some(target_val),
        });
    }
    // MCP：不同名称指向同一服务
    let active: Vec<_> = p.mcps.iter().filter(|m| m.effective_enabled && !m.target_key.is_empty()).collect();
    for (i, m) in active.iter().enumerate() {
        if let Some(first) = active[..i].iter().find(|x| x.target_key == m.target_key) {
            out.push(NativeConflictItem {
                area: "mcp".into(),
                kind: "mcp_same_target".into(),
                title: "两个 MCP 指向同一服务".into(),
                winner: mcp_label(first),
                winner_path: Some(first.raw_source_path.clone()),
                loser: mcp_label(m),
                loser_path: Some(m.raw_source_path.clone()),
                advice: "两个都会启动，工具会重复，可在 MCP 分区停用其中一个。".into(),
                conflict_key: Some(conflict_fingerprint(
                    "mcp_same_target",
                    &m.name,
                    Some(&first.raw_source_path),
                    Some(&m.raw_source_path),
                )),
                disable_target_kind: Some("mcp_name".into()),
                disable_target_value: Some(m.name.clone()),
            });
        }
    }
    out.append(&mut mcp_named);

    if ignored.is_empty() {
        return out;
    }
    let ignored_set: HashSet<String> = ignored
        .iter()
        .map(|i| i.key.trim().to_ascii_lowercase())
        .filter(|k| !k.is_empty())
        .collect();
    if ignored_set.is_empty() {
        return out;
    }
    out.into_iter()
        .filter(|c| {
            let Some(ref key) = c.conflict_key else {
                return true;
            };
            !ignored_set.contains(&key.trim().to_ascii_lowercase())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::DriverKind;
    use crate::agents::discovery_cache::{AgentExtensionOverrides, AgentOverrideScope, AgentProfileCache};

    #[test]
    fn scans_real_conflicts_without_secrets_or_native_writes() {
        let tmp = std::env::temp_dir().join(format!("dp-conflicts-{}", devpulse_core::ids::new_id()));
        let (home, repo) = (tmp.join("home"), tmp.join("repo"));
        let write = |p: std::path::PathBuf, s: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, s).unwrap();
        };
        let user_cfg = r#"{"mcpServers":{
            "tickets":{"type":"http","url":"https://a.example/mcp?token=SECRET_Q","headers":{"Authorization":"Bearer SECRET_H"}},
            "tickets_copy":{"type":"http","url":"https://b.example/mcp"},
            "pds":{"command":"pds-mcp","env":{"PDS_TOKEN":"SECRET_E"}}}}"#;
        write(home.join(".cursor/mcp.json"), user_cfg);
        write(
            repo.join(".cursor/mcp.json"),
            r#"{"mcpServers":{"tickets":{"type":"http","url":"https://b.example/mcp"}}}"#,
        );

        let cache = AgentProfileCache::new();
        let mut ov = AgentExtensionOverrides::default();
        let scan = |ov: &AgentExtensionOverrides| {
            let ctx = cache.get_or_scan_with_home(
                "cursor", DriverKind::Acp, Some("p1"), Some(&repo), Some(&home), ov, true,
            );
            scan_conflicts(&ctx, RuleArbitrationMode::TrustNative, &BTreeMap::new(), &["pds".into()])
        };
        let kinds = |v: &[NativeConflictItem]| v.iter().map(|c| c.kind.clone()).collect::<Vec<_>>();

        let found = scan(&ov);
        assert_eq!(kinds(&found), ["mcp_shadowed", "mcp_same_target", "mcp_devpulse_name"]);
        assert!(found[0].winner.contains("b.example") && found[0].loser.contains("a.example"));
        assert!(!serde_json::to_string(&found).unwrap().contains("SECRET"));

        // 停用后冲突消失，原生文件一个字节都不变
        ov.set_scope("cursor", None, AgentOverrideScope {
            disabled_mcps: vec!["pds".into(), "tickets_copy".into()],
            ..Default::default()
        });
        assert_eq!(kinds(&scan(&ov)), ["mcp_shadowed"]);
        assert_eq!(std::fs::read_to_string(home.join(".cursor/mcp.json")).unwrap(), user_cfg);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scans_rule_and_skill_conflicts() {
        let tmp = std::env::temp_dir().join(format!("dp-conflicts-rs-{}", devpulse_core::ids::new_id()));
        let (home, repo) = (tmp.join("home"), tmp.join("repo"));
        let write = |p: std::path::PathBuf, s: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, s).unwrap();
        };
        let skill = "---\nname: deploy\ndescription: 发布\n---\n步骤\n";
        write(home.join(".claude/CLAUDE.md"), "- 提交使用英文提交\n");
        write(repo.join("CLAUDE.md"), "- 提交使用英文提交\n");
        write(home.join(".claude/skills/deploy/SKILL.md"), skill);
        write(repo.join(".claude/skills/deploy/SKILL.md"), skill);

        let ctx = AgentProfileCache::new().get_or_scan_with_home(
            "claude", DriverKind::ClaudeStream, Some("p1"), Some(&repo), Some(&home),
            &AgentExtensionOverrides::default(), true,
        );
        let found = scan_conflicts(&ctx, RuleArbitrationMode::TrustNative, &BTreeMap::new(), &[]);
        let kinds: Vec<_> = found.iter().map(|c| c.kind.as_str()).collect();
        assert_eq!(kinds, ["rule_slot", "rule_duplicate", "skill_shadowed"]);
        // Claude 个人级优先于项目级
        assert!(found[2].winner.starts_with("~/.claude") && found[2].loser.starts_with(".claude"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn delta_disable_shadowed_and_ignore_undo_preserve_native_files() {
        let tmp = std::env::temp_dir().join(format!("dp-conflicts-res-{}", devpulse_core::ids::new_id()));
        let (home, repo) = (tmp.join("home"), tmp.join("repo"));
        let write = |p: std::path::PathBuf, s: &str| {
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, s).unwrap();
        };
        let skill = "---\nname: deploy\ndescription: 发布\n---\n步骤\n";
        let home_skill = home.join(".claude/skills/deploy/SKILL.md");
        let repo_skill = repo.join(".claude/skills/deploy/SKILL.md");
        let home_rule = home.join(".claude/CLAUDE.md");
        let repo_rule = repo.join("CLAUDE.md");
        write(home_rule.clone(), "- 统一规则内容\n");
        write(repo_rule.clone(), "- 统一规则内容\n");
        write(home_skill.clone(), skill);
        write(repo_skill.clone(), skill);

        let cache = AgentProfileCache::new();
        let mut ov = AgentExtensionOverrides::default();
        let scan_ctx = |ov: &AgentExtensionOverrides| {
            cache.get_or_scan_with_home(
                "claude", DriverKind::ClaudeStream, Some("p1"), Some(&repo), Some(&home), ov, true,
            )
        };

        // 初始：存在同名 Skill 遮蔽和重复规则
        let ctx0 = scan_ctx(&ov);
        let res0 = arbitrate_six_slots(&ctx0, RuleArbitrationMode::TrustNative, false, &BTreeMap::new(), &[]);
        let sk_entry = res0.iter().find(|r| r.slot == "skill_sop_overlap").expect("应检出同名 Skill 遮蔽");
        assert_eq!(sk_entry.disable_target_kind.as_deref(), Some("skill_path"));
        assert!(sk_entry.winner_raw_path.is_some());
        assert!(sk_entry.overridden_raw_path.is_some());
        let dup_entry = res0.iter().find(|r| r.slot == "rule_duplicate").expect("应检出重复规则");
        assert_eq!(dup_entry.disable_target_kind.as_deref(), Some("rule_path"));

        // 1. 保留生效版并差量停用被遮蔽版 Skill：生效版仍启用、冲突消失、磁盘原生文件原样保留
        ov.set_scope("claude", Some("p1"), AgentOverrideScope {
            disabled_skill_paths: vec![sk_entry.disable_target_value.clone().unwrap()],
            ..Default::default()
        });
        let ctx1 = scan_ctx(&ov);
        let active_deploy = ctx1.profile.skills.iter().find(|s| s.name == "deploy" && s.shadowed_by.is_none()).unwrap();
        let shadowed_deploy = ctx1.profile.skills.iter().find(|s| s.name == "deploy" && s.shadowed_by.is_some()).unwrap();
        assert!(active_deploy.effective_enabled && !active_deploy.overridden, "生效版必须保持启用");
        assert!(!shadowed_deploy.effective_enabled && shadowed_deploy.overridden, "被遮蔽版应被差量停用");
        let res1 = arbitrate_six_slots(&ctx1, RuleArbitrationMode::TrustNative, false, &BTreeMap::new(), &[]);
        assert!(res1.iter().all(|r| r.slot != "skill_sop_overlap"), "停用被遮蔽版后冲突应消失");
        let conf1 = scan_conflicts_with_ignored(&ctx1, RuleArbitrationMode::TrustNative, &BTreeMap::new(), &[], &[]);
        assert!(conf1.iter().all(|c| c.kind != "skill_shadowed"));
        assert_eq!(std::fs::read_to_string(&repo_skill).unwrap(), skill, "绝不删改磁盘原生 Skill 文件");

        // 2. 持久忽略重复规则冲突：同名同路径不再提示；撤销忽略后恢复提示
        let dup_key = dup_entry.conflict_key.clone().unwrap();
        let ignored = vec![IgnoredConflictEntry {
            key: dup_key.clone(),
            label: "重复规则 CLAUDE.md".into(),
            winner_path: dup_entry.winner_raw_path.clone(),
            loser_path: dup_entry.overridden_raw_path.clone(),
        }];
        let filtered_res = super::super::dedup::filter_ignored_resolutions(res1.clone(), &ignored);
        assert!(filtered_res.iter().all(|r| r.slot != "rule_duplicate"));
        let filtered_conf = scan_conflicts_with_ignored(&ctx1, RuleArbitrationMode::TrustNative, &BTreeMap::new(), &[], &ignored);
        assert!(filtered_conf.iter().all(|c| c.kind != "rule_duplicate"));

        // 撤销忽略后立即重新可见
        let unignored_res = super::super::dedup::filter_ignored_resolutions(res1, &[]);
        assert!(unignored_res.iter().any(|r| r.slot == "rule_duplicate"));
        assert_eq!(std::fs::read_to_string(&repo_rule).unwrap(), "- 统一规则内容\n");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
