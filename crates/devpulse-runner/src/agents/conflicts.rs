//! 规则 / Skills / MCP 冲突扫描：把「谁生效、谁让位」整理成设置页可直接展示的清单。
//!
//! 只读取已解析的内存上下文，不碰磁盘上的原生文件；输出只含名称、路径、行号与脱敏目标，
//! 不含规则正文、环境变量值、请求头值或 URL 查询参数。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::dedup::{RuleArbitrationMode, arbitrate_six_slots};
use super::discovery_cache::{NativeMcpView, ParsedNativeContext};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeConflictItem {
    /// `rules` | `skills` | `mcp`，对应设置页同名分区。
    pub area: String,
    /// `rule_slot` | `rule_duplicate` | `skill_shadowed` | `mcp_shadowed` | `mcp_same_target` | `mcp_devpulse_name`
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

/// 扫描当前视角（全局或某项目）下仍然生效的冲突；已停用的项目不再计入。
pub fn scan_conflicts(
    ctx: &ParsedNativeContext,
    mode: RuleArbitrationMode,
    slot_overrides: &BTreeMap<String, String>,
    devpulse_mcp_names: &[String],
) -> Vec<NativeConflictItem> {
    let p = &ctx.profile;
    let mut out = Vec::new();

    // 规则与 DevPulse 约定、MCP 与 DevPulse 服务同名：与派活时使用同一套裁决
    let mut mcp_named = Vec::new();
    for r in arbitrate_six_slots(ctx, mode, false, slot_overrides, devpulse_mcp_names) {
        let (area, kind, advice) = match r.slot.as_str() {
            "skill_sop_overlap" => continue,
            "mcp_collision" => ("mcp", "mcp_devpulse_name", "不需要本机这一份时，可在 MCP 分区停用。"),
            "git_push_safety" => ("rules", "rule_slot", "安全红线始终优先，建议修改规则文件中的这一行。"),
            _ => ("rules", "rule_slot", "可切换到项目视角，用「冲突策略」改变哪一方优先。"),
        };
        let item = NativeConflictItem {
            area: area.into(),
            kind: kind.into(),
            title: slot_title(&r.slot).into(),
            winner: r.winner_label,
            winner_path: r.winner_source_path,
            loser: r.overridden_label,
            loser_path: r.overridden_source_path,
            advice: advice.into(),
        };
        if area == "mcp" { mcp_named.push(item) } else { out.push(item) }
    }

    // 内容完全相同的规则被重复加载
    let loaded: Vec<_> = p.rules.iter().filter(|r| r.actually_loaded && r.bytes > 0).collect();
    for r in p.rules.iter().filter(|r|!r.actually_loaded){
        if let Some(first)=loaded.iter().find(|w|(w.layer=="user_global")== (r.layer=="user_global")){
            out.push(NativeConflictItem{
                area:"rules".into(),kind:"rule_shadowed".into(),title:"规则未加载".into(),
                winner:first.path.clone(),winner_path:Some(first.raw_path.clone()),loser:r.path.clone(),
                loser_path:Some(r.raw_path.clone()),advice:"当前产品按优先级或指定路径加载规则，请核对生效文件。".into()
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
                advice: "两份内容相同，都会加载，可删除其中一份。".into(),
            });
        }
    }

    // 同名 Skill 遮蔽
    for sk in p.skills.iter().filter(|s| s.shadowed_by.is_some() && !s.overridden) {
        let win = p
            .skills
            .iter()
            .find(|w| w.shadowed_by.is_none() && w.name.eq_ignore_ascii_case(&sk.name));
        out.push(NativeConflictItem {
            area: "skills".into(),
            kind: "skill_shadowed".into(),
            title: format!("同名 Skill：{}", sk.name),
            winner: win.map(|w| w.path.clone()).unwrap_or_else(|| sk.name.clone()),
            winner_path: win.map(|w| w.raw_path.clone()),
            loser: sk.path.clone(),
            loser_path: Some(sk.raw_path.clone()),
            advice: "同名时只加载一份，想用另一份请改名或移除当前生效的文件。".into(),
        });
    }

    // MCP：同名多处定义
    let live = |name: &str| p.mcps.iter().find(|m| m.effective_enabled && m.name == name);
    for lost in &ctx.shadowed_mcps {
        let Some(win) = live(&lost.name) else { continue };
        if win.source_path == lost.source_path {
            continue;
        }
        out.push(NativeConflictItem {
            area: "mcp".into(),
            kind: "mcp_shadowed".into(),
            title: format!("同名 MCP：{}", lost.name),
            winner: mcp_label(win),
            winner_path: Some(win.source_path.clone()),
            loser: mcp_label(lost),
            loser_path: Some(lost.source_path.clone()),
            advice: "多处配置了同名服务，只使用其中一处，可在原配置文件中改名。".into(),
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
                winner_path: Some(first.source_path.clone()),
                loser: mcp_label(m),
                loser_path: Some(m.source_path.clone()),
                advice: "两个都会启动，工具会重复，可在 MCP 分区停用其中一个。".into(),
            });
        }
    }
    out.append(&mut mcp_named);
    out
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
}
