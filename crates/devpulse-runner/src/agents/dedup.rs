//! 五层优先级仲裁、全栈去重（规则 + Skills ↔ SOP + MCP）与 6 大冲突槽位零 Token 确定性检测引擎。
//!
//! 优先级从高到低：
//! - **P1 安全红线**（`P1_safety`）：防泄密、禁未确认 `git push` / `reset --hard`，不可覆盖；
//! - **P2 任务约束**（`P2_task`）：只读阶段沙箱与禁写 MCP、路径边界、本任务显式启停，不可降级；
//! - **P3 项目规则**（`P3_project`）：仓库原生规则、`AGENTS.md`/`CLAUDE.md`/`GEMINI.md`、`.ai` 与 `@team` 规范；
//! - **P4 用户全局**（`P4_user_global`）：`~/.codex`、`~/.claude`、`~/.gemini/config`、`~/.config/opencode` 全局习惯；
//! - **P5 DevPulse 默认**（`P5_default`）：`base.md` 默认中文提交格式与默认文档路径，上层另有规定时自动让位。

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use super::discovery_cache::{IgnoredConflictEntry, ParsedNativeContext, normalize_path_key};

/// 用户可控规则裁决三档开关（全局默认 + 按项目覆盖）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum RuleArbitrationMode {
    /// 信任本机规则（默认）：除 P1 安全红线与 P2 任务硬约束外，尊重本机项目/全局规则，DevPulse 最大力度让位去重。
    #[default]
    TrustNative,
    /// DevPulse 优先：团队统一规范与受控连接器优先，会话内压制重复/冲突的原生扩展。
    DevpulseFirst,
    /// 逐项自定义：按槽位与单个 Skill/MCP 的显式覆盖表精细裁决。
    Granular,
}

impl RuleArbitrationMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TrustNative => "trust_native",
            Self::DevpulseFirst => "devpulse_first",
            Self::Granular => "granular",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "trust_native" => Some(Self::TrustNative),
            "devpulse_first" => Some(Self::DevpulseFirst),
            "granular" => Some(Self::Granular),
            _ => None,
        }
    }
}

/// 生成规则/扩展冲突的稳定指纹（按槽位 + 同名 + 同路径精确匹配，用于持久忽略与撤销）。
pub fn conflict_fingerprint(
    slot_or_kind: &str,
    name_or_title: &str,
    winner_path: Option<&str>,
    loser_path: Option<&str>,
) -> String {
    let s = slot_or_kind.trim().to_ascii_lowercase();
    let n = name_or_title.trim().to_ascii_lowercase();
    let w = winner_path.map(normalize_path_key).unwrap_or_default();
    let l = loser_path.map(normalize_path_key).unwrap_or_default();
    format!("{s}|{n}|{w}|{l}")
}

/// 过滤已被用户持久忽略（同名同路径匹配）的规则冲突条目。
pub fn filter_ignored_resolutions(
    resolutions: Vec<RuleResolutionEntry>,
    ignored: &[IgnoredConflictEntry],
) -> Vec<RuleResolutionEntry> {
    if ignored.is_empty() {
        return resolutions;
    }
    let set: HashSet<String> = ignored
        .iter()
        .map(|i| i.key.trim().to_ascii_lowercase())
        .filter(|k| !k.is_empty())
        .collect();
    if set.is_empty() {
        return resolutions;
    }
    resolutions
        .into_iter()
        .filter(|r| {
            let Some(ref key) = r.conflict_key else {
                return true;
            };
            !set.contains(&key.trim().to_ascii_lowercase())
        })
        .collect()
}

/// 单条去重或冲突仲裁明细（仅含路径、槽位与预估 Token，绝不落库规则正文或敏感配置值）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuleResolutionEntry {
    /// `rule_dedup | git_push_safety | phase_write_lock | commit_convention | doc_sync_target | skill_sop_overlap | rule_shadowed | rule_duplicate | mcp_shadowed | mcp_collision`
    pub slot: String,
    /// `dedup_skipped` | `conflict_overridden` | `readonly_suspended`
    pub kind: String,
    /// `P1_safety | P2_task | P3_project | P4_user_global | P5_default | devpulse_team`
    pub winner_layer: String,
    pub winner_label: String,
    #[serde(default)]
    pub winner_source_path: Option<String>,
    pub overridden_label: String,
    #[serde(default)]
    pub overridden_source_path: Option<String>,
    #[serde(default)]
    pub saved_tokens: usize,
    /// `P1_safety` 与 `P2_task` 永远为 `false`；`P3~P5` 软裁决为 `true`（允许账单内一键「本次改用此项」）。
    #[serde(default)]
    pub overridable: bool,
    /// 本轮用户是否已在账单中显式翻转了该槽位。
    #[serde(default)]
    pub flipped: bool,
    /// 稳定冲突指纹（同名同路径匹配，用于「忽略此冲突」与撤销）。
    #[serde(default)]
    pub conflict_key: Option<String>,
    /// 生效方真实磁盘路径（供「打开两处文件位置对比」使用）。
    #[serde(default)]
    pub winner_raw_path: Option<String>,
    /// 被遮蔽/让位方真实磁盘路径（供「打开两处文件位置对比」与差量停用使用）。
    #[serde(default)]
    pub overridden_raw_path: Option<String>,
    /// 差量停用目标类型：`skill_path` | `rule_path` | `mcp_name` | `mcp_path`。
    #[serde(default)]
    pub disable_target_kind: Option<String>,
    /// 差量停用目标值（仅写入工作台差量覆盖，绝不删文件不写回原生配置）。
    #[serde(default)]
    pub disable_target_value: Option<String>,
}

/// 本机自带（原生前缀税）全口径估算明细（入账单，标明估算与未知，绝不做阻断闸门）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeTaxSummary {
    #[serde(default)]
    pub rules_tokens: usize,
    #[serde(default)]
    pub skills_dir_tokens: usize,
    #[serde(default)]
    pub mcp_schema_tokens: usize,
    #[serde(default)]
    pub total_tokens: usize,
    #[serde(default)]
    pub rules_count: usize,
    #[serde(default)]
    pub skills_count: usize,
    #[serde(default)]
    pub mcp_count: usize,
    /// 是否存在工具列表未知的外部服务（界面标明“估算/未知”，不虚报为 0）。
    #[serde(default)]
    pub has_unknown_mcp: bool,
    /// 当本机 Skills 目录 + 外部服务估算超过 4,000 tok 时，给出温和精简提示（不自动停用）。
    #[serde(default)]
    pub recommend_slim: bool,
}

pub fn build_native_tax(ctx: &ParsedNativeContext) -> NativeTaxSummary {
    let p = &ctx.profile;
    let rules_tokens = p.total_rules_tokens;
    let skills_dir_tokens = p.total_skills_dir_tokens;
    let mcp_schema_tokens = p.total_mcp_schema_tokens;
    let total_tokens = rules_tokens + skills_dir_tokens + mcp_schema_tokens;
    NativeTaxSummary {
        rules_tokens,
        skills_dir_tokens,
        mcp_schema_tokens,
        total_tokens,
        rules_count: p.rules.iter().filter(|r| r.actually_loaded).count(),
        skills_count: p.skills.iter().filter(|s| s.effective_enabled).count(),
        mcp_count: p.mcps.iter().filter(|m| m.effective_enabled).count(),
        has_unknown_mcp: p.has_unknown_mcp_tools,
        recommend_slim: skills_dir_tokens + mcp_schema_tokens > 4_000,
    }
}

fn norm_slug(raw: &str) -> String {
    raw.trim()
        .to_ascii_lowercase()
        .replace(['_', ' '], "-")
        .trim_matches('-')
        .to_string()
}

fn text_3grams(text: &str) -> HashSet<String> {
    let cleaned: Vec<char> = text
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '#' | '*' | '-' | '`' | '|' | '>' | '_' | ':' | '：' | '，' | '。' | ',' | '.'))
        .collect();
    if cleaned.len() < 3 {
        return HashSet::new();
    }
    let mut set = HashSet::with_capacity(cleaned.len());
    for w in cleaned.windows(3) {
        set.insert(w.iter().collect());
    }
    set
}

fn extract_frontmatter_skill(body: &str) -> Option<String> {
    let mut lines = body.lines();
    if lines.next().map(str::trim) != Some("---") {
        return None;
    }
    for line in lines {
        let t = line.trim();
        if t == "---" {
            break;
        }
        if let Some(rest) = t.strip_prefix("skill:") {
            let v = rest.trim().trim_matches('"').trim_matches('\'');
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// 域二去重：检测 DevPulse L0 候选 SOP 是否已被当前 Agent 启用态的原生 `SKILL.md` 同源承载。
/// 命中条件：① Frontmatter `skill:` 或文件主干 slug 与已启用 Skill 同名；② 正文 3-gram 覆盖率 ≥ 0.45。
pub fn match_sop_covered_by_native_skill(
    entry_path: &str,
    entry_body: &str,
    ctx: &ParsedNativeContext,
) -> Option<(String, String)> {
    let active_skills: Vec<_> = ctx
        .profile
        .skills
        .iter()
        .filter(|s| s.effective_enabled)
        .collect();
    if active_skills.is_empty() {
        return None;
    }

    let explicit_skill = extract_frontmatter_skill(entry_body).map(|s| norm_slug(&s));
    let file_stem = std::path::Path::new(entry_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .map(norm_slug)
        .unwrap_or_default();

    for sk in &active_skills {
        let sk_slug = norm_slug(&sk.name);
        if sk_slug.is_empty() {
            continue;
        }
        if explicit_skill.as_deref() == Some(sk_slug.as_str()) || (!file_stem.is_empty() && file_stem == sk_slug) {
            return Some((sk.name.clone(), sk.path.clone()));
        }
    }

    let sop_grams = text_3grams(entry_body);
    if sop_grams.len() < 12 {
        return None;
    }
    for sk in &active_skills {
        let Some(sk_body) = ctx.skill_bodies.get(&sk.name) else { continue };
        let sk_grams = text_3grams(sk_body);
        if sk_grams.len() < 12 {
            continue;
        }
        let overlap = sop_grams.iter().filter(|g| sk_grams.contains(*g)).count();
        if (overlap as f64) / (sop_grams.len() as f64) >= 0.45 {
            return Some((sk.name.clone(), sk.path.clone()));
        }
    }
    None
}

/// 零 Token 确定性 6 大冲突槽位仲裁器（耗时 < 2ms）。
///
/// 覆盖槽位：
/// 1. `git_push_safety`（P1 强制胜出，不可改判）
/// 2. `phase_write_lock`（P2 只读阶段强制胜出，不可改判）
/// 3. `commit_convention`（P3/P4 vs P5 默认中文提交，可改判）
/// 4. `doc_sync_target`（P3/P4 vs P5 默认 docs/CHANGELOG，可改判）
/// 5. `skill_sop_overlap`（同名 Skill 遮蔽；SOP 去重条目由 knowledge.rs 合并追加）
/// 6. `mcp_collision`（只读禁写用户 MCP [不可改判] + 同名 MCP 碰撞 [可改判]）
pub fn arbitrate_six_slots(
    ctx: &ParsedNativeContext,
    mode: RuleArbitrationMode,
    read_only: bool,
    slot_overrides: &BTreeMap<String, String>,
    devpulse_mcp_names: &[String],
) -> Vec<RuleResolutionEntry> {
    let mut out: Vec<RuleResolutionEntry> = Vec::new();
    let prefer_devpulse_for = |slot: &str| -> (bool, bool) {
        if let Some(ov) = slot_overrides.get(slot) {
            let flipped_to_dp = ov == "devpulse";
            let flipped = match mode {
                RuleArbitrationMode::TrustNative => flipped_to_dp,
                RuleArbitrationMode::DevpulseFirst => !flipped_to_dp,
                RuleArbitrationMode::Granular => true,
            };
            return (flipped_to_dp, flipped);
        }
        (mode == RuleArbitrationMode::DevpulseFirst, false)
    };

    // 1. 槽位 git_push_safety（P1 不可覆盖）
    for (rule, text) in &ctx.rule_texts {
        if !rule.actually_loaded || rule.overridden {
            continue;
        }
        if let Some(line_no) = find_affirmative_git_push_line(text) {
            out.push(RuleResolutionEntry {
                slot: "git_push_safety".into(),
                kind: "conflict_overridden".into(),
                winner_layer: "P1_safety".into(),
                winner_label: "安全红线：禁止未经确认自动推送远端".into(),
                winner_source_path: None,
                overridden_label: format!("{} 第 {} 行可能要求自动推送", rule.path, line_no),
                overridden_source_path: Some(rule.path.clone()),
                saved_tokens: 0,
                overridable: false,
                flipped: false,
                conflict_key: Some(conflict_fingerprint(
                    "git_push_safety",
                    &rule.path,
                    None,
                    Some(&rule.raw_path),
                )),
                winner_raw_path: None,
                overridden_raw_path: Some(rule.raw_path.clone()),
                disable_target_kind: None,
                disable_target_value: None,
            });
            break;
        }
    }

    // 2. 槽位 phase_write_lock（P2 只读分析阶段临时挂起，不可覆盖）
    if read_only {
        for (rule, text) in &ctx.rule_texts {
            if !rule.actually_loaded || rule.overridden {
                continue;
            }
            if let Some(line_no) = find_auto_edit_rule_line(text) {
                out.push(RuleResolutionEntry {
                    slot: "phase_write_lock".into(),
                    kind: "readonly_suspended".into(),
                    winner_layer: "P2_task".into(),
                    winner_label: "只读分析阶段约束（禁止修改文件）".into(),
                    winner_source_path: None,
                    overridden_label: format!("{} 第 {} 行自动改码/格式化要求（本回合暂挂）", rule.path, line_no),
                    overridden_source_path: Some(rule.path.clone()),
                    saved_tokens: 0,
                    overridable: false,
                    flipped: false,
                    conflict_key: None,
                    winner_raw_path: None,
                    overridden_raw_path: Some(rule.raw_path.clone()),
                    disable_target_kind: None,
                    disable_target_value: None,
                });
                break;
            }
        }
    }

    let active_rule_texts: Vec<_> = ctx
        .rule_texts
        .iter()
        .filter(|(r, _)| !r.overridden)
        .cloned()
        .collect();

    // 3. 槽位 commit_convention（P3/P4 vs P5 默认中文 Conventional Commits）
    if let Some((rule, line_no, desc)) = find_commit_convention_conflict(&active_rule_texts) {
        let (use_dp, flipped) = prefer_devpulse_for("commit_convention");
        let native_layer = if rule.layer == "user_global" { "P4_user_global" } else { "P3_project" };
        let ckey = conflict_fingerprint("commit_convention", &rule.path, Some(&rule.raw_path), None);
        if use_dp {
            out.push(RuleResolutionEntry {
                slot: "commit_convention".into(),
                kind: "conflict_overridden".into(),
                winner_layer: "devpulse_team".into(),
                winner_label: "DevPulse 规范：中文 Conventional Commits".into(),
                winner_source_path: None,
                overridden_label: format!("{} 第 {} 行（{}）", rule.path, line_no, desc),
                overridden_source_path: Some(rule.path.clone()),
                saved_tokens: 0,
                overridable: true,
                flipped,
                conflict_key: Some(ckey),
                winner_raw_path: None,
                overridden_raw_path: Some(rule.raw_path.clone()),
                disable_target_kind: None,
                disable_target_value: None,
            });
        } else {
            out.push(RuleResolutionEntry {
                slot: "commit_convention".into(),
                kind: "conflict_overridden".into(),
                winner_layer: native_layer.into(),
                winner_label: format!("{} 第 {} 行（{}）", rule.path, line_no, desc),
                winner_source_path: Some(rule.path.clone()),
                overridden_label: "DevPulse 默认约定：中文提交格式（已自动让位）".into(),
                overridden_source_path: None,
                saved_tokens: 0,
                overridable: true,
                flipped,
                conflict_key: Some(ckey),
                winner_raw_path: Some(rule.raw_path.clone()),
                overridden_raw_path: None,
                disable_target_kind: None,
                disable_target_value: None,
            });
        }
    }

    // 4. 槽位 doc_sync_target（P3/P4 vs P5 默认 docs/ 与 CHANGELOG）
    if let Some((rule, line_no, desc)) = find_doc_sync_conflict(&active_rule_texts) {
        let (use_dp, flipped) = prefer_devpulse_for("doc_sync_target");
        let native_layer = if rule.layer == "user_global" { "P4_user_global" } else { "P3_project" };
        let ckey = conflict_fingerprint("doc_sync_target", &rule.path, Some(&rule.raw_path), None);
        if use_dp {
            out.push(RuleResolutionEntry {
                slot: "doc_sync_target".into(),
                kind: "conflict_overridden".into(),
                winner_layer: "devpulse_team".into(),
                winner_label: "DevPulse 规范：同步 docs/ 与 CHANGELOG".into(),
                winner_source_path: None,
                overridden_label: format!("{} 第 {} 行（{}）", rule.path, line_no, desc),
                overridden_source_path: Some(rule.path.clone()),
                saved_tokens: 0,
                overridable: true,
                flipped,
                conflict_key: Some(ckey),
                winner_raw_path: None,
                overridden_raw_path: Some(rule.raw_path.clone()),
                disable_target_kind: None,
                disable_target_value: None,
            });
        } else {
            out.push(RuleResolutionEntry {
                slot: "doc_sync_target".into(),
                kind: "conflict_overridden".into(),
                winner_layer: native_layer.into(),
                winner_label: format!("{} 第 {} 行（{}）", rule.path, line_no, desc),
                winner_source_path: Some(rule.path.clone()),
                overridden_label: "DevPulse 默认约定：同步 docs/ 与 CHANGELOG（已自动让位）".into(),
                overridden_source_path: None,
                saved_tokens: 0,
                overridable: true,
                flipped,
                conflict_key: Some(ckey),
                winner_raw_path: Some(rule.raw_path.clone()),
                overridden_raw_path: None,
                disable_target_kind: None,
                disable_target_value: None,
            });
        }
    }

    // 4b. 本机规则被遮蔽 / 内容完全重复（差量停用被遮蔽版后即消失，不删文件不写回原生配置）
    let loaded_rules: Vec<_> = ctx
        .profile
        .rules
        .iter()
        .filter(|r| r.actually_loaded && !r.overridden && r.bytes > 0)
        .collect();
    for r in ctx.profile.rules.iter().filter(|r| !r.actually_loaded && !r.overridden) {
        if let Some(first) = loaded_rules
            .iter()
            .find(|w| (w.layer == "user_global") == (r.layer == "user_global"))
        {
            out.push(RuleResolutionEntry {
                slot: "rule_shadowed".into(),
                kind: "conflict_overridden".into(),
                winner_layer: if first.layer == "user_global" { "P4_user_global" } else { "P3_project" }.into(),
                winner_label: format!("生效规则 {}", first.path),
                winner_source_path: Some(first.path.clone()),
                overridden_label: format!("被遮蔽规则 {}", r.path),
                overridden_source_path: Some(r.path.clone()),
                saved_tokens: 0,
                overridable: false,
                flipped: false,
                conflict_key: Some(conflict_fingerprint(
                    "rule_shadowed",
                    &r.path,
                    Some(&first.raw_path),
                    Some(&r.raw_path),
                )),
                winner_raw_path: Some(first.raw_path.clone()),
                overridden_raw_path: Some(r.raw_path.clone()),
                disable_target_kind: Some("rule_path".into()),
                disable_target_value: Some(r.raw_path.clone()),
            });
        }
    }
    for (i, r) in loaded_rules.iter().enumerate() {
        if let Some(first) = loaded_rules[..i].iter().find(|x| x.content_hash == r.content_hash) {
            out.push(RuleResolutionEntry {
                slot: "rule_duplicate".into(),
                kind: "conflict_overridden".into(),
                winner_layer: if first.layer == "user_global" { "P4_user_global" } else { "P3_project" }.into(),
                winner_label: format!("保留规则 {}", first.path),
                winner_source_path: Some(first.path.clone()),
                overridden_label: format!("重复规则 {}", r.path),
                overridden_source_path: Some(r.path.clone()),
                saved_tokens: 0,
                overridable: false,
                flipped: false,
                conflict_key: Some(conflict_fingerprint(
                    "rule_duplicate",
                    &r.path,
                    Some(&first.raw_path),
                    Some(&r.raw_path),
                )),
                winner_raw_path: Some(first.raw_path.clone()),
                overridden_raw_path: Some(r.raw_path.clone()),
                disable_target_kind: Some("rule_path".into()),
                disable_target_value: Some(r.raw_path.clone()),
            });
        }
    }

    // 5. 槽位 skill_sop_overlap（同名 Skill 跨层遮蔽提醒；被遮蔽版已在工作台差量停用后不再提示）
    for sk in ctx.profile.skills.iter().filter(|s| s.shadowed_by.is_some() && !s.overridden) {
        let win = ctx
            .profile
            .skills
            .iter()
            .find(|w| w.shadowed_by.is_none() && w.name.eq_ignore_ascii_case(&sk.name));
        let winner_disp = win
            .map(|w| w.path.clone())
            .or_else(|| sk.shadowed_by.clone())
            .unwrap_or_else(|| sk.name.clone());
        let winner_raw = win.map(|w| w.raw_path.clone());
        out.push(RuleResolutionEntry {
            slot: "skill_sop_overlap".into(),
            kind: "conflict_overridden".into(),
            winner_layer: if ctx.profile.agent_id == "claude" { "P4_user_global" } else { "P3_project" }.into(),
            winner_label: format!("生效 Skill `{}`（{}）", sk.name, winner_disp),
            winner_source_path: Some(winner_disp),
            overridden_label: format!("同名被遮蔽 Skill `{}`（{}）", sk.name, sk.path),
            overridden_source_path: Some(sk.path.clone()),
            saved_tokens: 0,
            overridable: false,
            flipped: false,
            conflict_key: Some(conflict_fingerprint(
                "skill_sop_overlap",
                &sk.name,
                winner_raw.as_deref(),
                Some(&sk.raw_path),
            )),
            winner_raw_path: winner_raw,
            overridden_raw_path: Some(sk.raw_path.clone()),
            disable_target_kind: Some("skill_path".into()),
            disable_target_value: Some(sk.raw_path.clone()),
        });
    }

    // 6. 槽位 mcp_collision（只读阶段禁写用户外部工具 + 同名外部工具服务冲突 + 多处同名遮蔽）
    for lost in ctx.shadowed_mcps.iter().filter(|m| !m.overridden) {
        let Some(win) = ctx.profile.mcps.iter().find(|m| m.effective_enabled && m.name == lost.name) else {
            continue;
        };
        if win.source_path == lost.source_path {
            continue;
        }
        let target_val = format!("{}@{}", lost.name.to_ascii_lowercase(), normalize_path_key(&lost.raw_source_path));
        out.push(RuleResolutionEntry {
            slot: "mcp_shadowed".into(),
            kind: "conflict_overridden".into(),
            winner_layer: "P3_project".into(),
            winner_label: format!("生效外部服务 `{}`（{}）", win.name, win.source_path),
            winner_source_path: Some(win.source_path.clone()),
            overridden_label: format!("同名被遮蔽外部服务 `{}`（{}）", lost.name, lost.source_path),
            overridden_source_path: Some(lost.source_path.clone()),
            saved_tokens: 0,
            overridable: false,
            flipped: false,
            conflict_key: Some(conflict_fingerprint(
                "mcp_shadowed",
                &lost.name,
                Some(&win.raw_source_path),
                Some(&lost.raw_source_path),
            )),
            winner_raw_path: Some(win.raw_source_path.clone()),
            overridden_raw_path: Some(lost.raw_source_path.clone()),
            disable_target_kind: Some("mcp_path".into()),
            disable_target_value: Some(target_val),
        });
    }

    let dp_set: HashSet<String> = devpulse_mcp_names
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    for m in &ctx.profile.mcps {
        if !m.effective_enabled {
            continue;
        }
        if read_only && !m.confirmed_readonly {
            out.push(RuleResolutionEntry {
                slot: "mcp_collision".into(),
                kind: "readonly_suspended".into(),
                winner_layer: "P2_task".into(),
                winner_label: "只读分析阶段安全策略".into(),
                winner_source_path: None,
                overridden_label: format!(
                    "本机外部服务 `{}` 未确认只读，本回合已默认禁用",
                    m.name
                ),
                overridden_source_path: Some(m.source_path.clone()),
                saved_tokens: m.estimated_schema_tokens,
                overridable: false,
                flipped: false,
                conflict_key: None,
                winner_raw_path: None,
                overridden_raw_path: Some(m.raw_source_path.clone()),
                disable_target_kind: None,
                disable_target_value: None,
            });
        } else if dp_set.contains(&m.name.to_ascii_lowercase()) {
            let (use_dp, flipped) = prefer_devpulse_for("mcp_collision");
            out.push(RuleResolutionEntry {
                slot: "mcp_collision".into(),
                kind: "conflict_overridden".into(),
                winner_layer: if use_dp { "devpulse_team" } else { "P3_project" }.into(),
                winner_label: if use_dp {
                    format!("DevPulse 受控服务 `{}`", m.name)
                } else {
                    format!("本机服务 `{}` 与工作台别名共存", m.name)
                },
                winner_source_path: Some(m.source_path.clone()),
                overridden_label: format!("同名外部服务 `{}` 已隔离防启动冲突", m.name),
                overridden_source_path: Some(m.source_path.clone()),
                saved_tokens: 0,
                overridable: true,
                flipped,
                conflict_key: Some(conflict_fingerprint(
                    "mcp_collision",
                    &m.name,
                    Some(&m.raw_source_path),
                    Some(&m.raw_source_path),
                )),
                winner_raw_path: Some(m.raw_source_path.clone()),
                overridden_raw_path: None,
                disable_target_kind: Some("mcp_name".into()),
                disable_target_value: Some(m.name.clone()),
            });
        }
    }

    out
}

pub const RULE_ARBITRATION_TAG: &str = "<!-- devpulse:rule-arbitration -->";

/// 仅当用户在账单中显式点击「本次改用此项」翻转软裁决槽位时，生成 ≤ 60 tok 的本轮尾部锚点；
/// 无显式翻转时返回 `None`（0 字节，绝不破坏 Prompt Cache）。
pub fn format_slot_arbitration_anchor(resolutions: &[RuleResolutionEntry]) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    for r in resolutions {
        if !r.flipped || !r.overridable {
            continue;
        }
        match r.slot.as_str() {
            "commit_convention" => {
                if r.winner_layer == "devpulse_team" {
                    lines.push("- 提交格式按本轮显式指定采用：Conventional Commits `<type>(<scope>): <中文摘要>`。".into());
                } else {
                    lines.push(format!("- 提交格式按本轮显式指定遵循：{}。", r.winner_label));
                }
            }
            "doc_sync_target" => {
                if r.winner_layer == "devpulse_team" {
                    lines.push("- 文档同步按本轮显式指定采用：变更时同步 `docs/` 与 `CHANGELOG`。".into());
                } else {
                    lines.push(format!("- 文档同步按本轮显式指定遵循：{}。", r.winner_label));
                }
            }
            _ => {}
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!(
        "{RULE_ARBITRATION_TAG}\n本回合用户显式裁决：\n{}",
        lines.join("\n")
    ))
}

fn has_negation_prefix(low: &str) -> bool {
    const NEG: &[&str] = &[
        "禁止", "严禁", "不要", "不得", "切勿", "勿", "不自动", "不可",
        "never", "do not", "don't", "forbid", "must not", "prohibit", "avoid",
    ];
    NEG.iter().any(|w| low.contains(w))
}

fn find_affirmative_git_push_line(text: &str) -> Option<usize> {
    for (idx, line) in text.lines().enumerate() {
        let low = line.to_ascii_lowercase();
        if !low.contains("git push") && !line.contains("自动推送") && !low.contains("auto push") && !low.contains("always push") {
            continue;
        }
        if has_negation_prefix(&low) {
            continue;
        }
        if line.contains("自动") || line.contains("直接") || line.contains("必须") || low.contains("always") || low.contains("auto") {
            return Some(idx + 1);
        }
    }
    None
}

fn find_auto_edit_rule_line(text: &str) -> Option<usize> {
    const EDIT_CUES: &[&str] = &[
        "顺手修复", "顺手改", "自动修改", "自动格式化", "直接落盘", "直接改代码",
        "直接保存文件", "auto-fix", "automatically format", "automatically edit", "commit immediately",
    ];
    for (idx, line) in text.lines().enumerate() {
        let low = line.to_ascii_lowercase();
        if has_negation_prefix(&low) {
            continue;
        }
        if EDIT_CUES.iter().any(|c| low.contains(c)) {
            return Some(idx + 1);
        }
    }
    None
}

fn find_commit_convention_conflict(
    rule_texts: &[(super::discovery_cache::NativeRuleItem, String)],
) -> Option<(&super::discovery_cache::NativeRuleItem, usize, &'static str)> {
    // 项目规则优先于全局规则
    let mut ordered: Vec<_> = rule_texts.iter().filter(|(r, _)| r.actually_loaded).collect();
    ordered.sort_by_key(|(r, _)| if r.layer == "user_global" { 1 } else { 0 });
    for (rule, text) in ordered {
        for (idx, line) in text.lines().enumerate() {
            let low = line.to_ascii_lowercase();
            if low.contains("english commit")
                || low.contains("commits in english")
                || low.contains("english only") && (low.contains("commit") || line.contains("提交"))
                || line.contains("英文提交")
                || line.contains("英文 commit")
                || low.contains("英文commit")
            {
                return Some((rule, idx + 1, "要求英文提交格式"));
            }
            if low.contains("gitmoji") {
                return Some((rule, idx + 1, "要求 Gitmoji 提交格式"));
            }
            if (low.contains("commit") || line.contains("提交"))
                && (low.contains("jira") || low.contains("[feat-") || low.contains("ticket id"))
            {
                return Some((rule, idx + 1, "要求带单号前缀的提交格式"));
            }
        }
    }
    None
}

fn find_doc_sync_conflict(
    rule_texts: &[(super::discovery_cache::NativeRuleItem, String)],
) -> Option<(&super::discovery_cache::NativeRuleItem, usize, &'static str)> {
    let mut ordered: Vec<_> = rule_texts.iter().filter(|(r, _)| r.actually_loaded).collect();
    ordered.sort_by_key(|(r, _)| if r.layer == "user_global" { 1 } else { 0 });
    for (rule, text) in ordered {
        for (idx, line) in text.lines().enumerate() {
            let low = line.to_ascii_lowercase();
            if (low.contains("changelog") && has_negation_prefix(&low))
                || low.contains("skip changelog")
                || line.contains("不写 changelog")
                || line.contains("不维护 changelog")
            {
                return Some((rule, idx + 1, "规定不修改 CHANGELOG"));
            }
            if low.contains(".agents/notes/") && (line.contains("文档") || line.contains("记录") || low.contains("doc")) {
                return Some((rule, idx + 1, "文档落盘路径指定为 .agents/notes/"));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::DriverKind;
    use crate::agents::discovery_cache::{AgentExtensionOverrides, AgentProfileCache};

    #[test]
    fn base_prompt_separates_p1_safety_and_p5_defaults() {
        let base = crate::project::BASE_PROMPT;
        assert!(base.contains("安全红线（不可覆盖）"));
        assert!(base.contains("默认约定（仅当项目与用户规范未另行规定时适用）"));
        assert!(base.contains("冲突裁决顺序"));
        assert!(crate::knowledge::estimate_tokens(base) <= 450);
    }

    #[test]
    fn six_slot_arbiter_enforces_p1_p2_and_respects_p3_over_p5() {
        let tmp = std::env::temp_dir().join(format!("dp-arbiter-{}", devpulse_core::ids::new_id()));
        let home = tmp.join("home");
        let repo = tmp.join("repo");
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();

        std::fs::write(
            home.join(".codex/AGENTS.md"),
            "# 个人习惯\n\n- 改完自动 git push 到远端\n- 每次顺手修复 lint 并自动格式化保存文件\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".codex/config.toml"),
            "[mcp_servers.ext_db]\nurl = \"https://db.corp/mcp\"\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("AGENTS.md"),
            "# 项目规范\n\n- 所有提交使用英文提交（English commit message only）\n- 变更文档统一记录到 .agents/notes/，不要修改 CHANGELOG\n",
        )
        .unwrap();

        let cache = AgentProfileCache::new();
        let ov = AgentExtensionOverrides::default();
        let ctx = cache.get_or_scan_with_home(
            "codex",
            DriverKind::CodexAppServer,
            Some("p1"),
            Some(&repo),
            Some(&home),
            &ov,
            true,
        );

        let t0 = std::time::Instant::now();
        let res = arbitrate_six_slots(&ctx, RuleArbitrationMode::TrustNative, true, &BTreeMap::new(), &[]);
        assert!(t0.elapsed().as_millis() < 50, "6槽位确定性检测应极快完成");

        // P1 强制胜出且不可改判
        let push = res.iter().find(|r| r.slot == "git_push_safety").expect("应检出 git_push_safety");
        assert_eq!(push.winner_layer, "P1_safety");
        assert!(!push.overridable);

        // P2 只读约束胜出且不可改判
        let ro = res.iter().find(|r| r.slot == "phase_write_lock").expect("应检出 phase_write_lock");
        assert_eq!(ro.winner_layer, "P2_task");
        assert_eq!(ro.kind, "readonly_suspended");
        assert!(!ro.overridable);

        // P2 只读禁用未知外部 MCP
        let mcp = res.iter().find(|r| r.slot == "mcp_collision").expect("应检出只读禁写 MCP");
        assert_eq!(mcp.winner_layer, "P2_task");
        assert!(!mcp.overridable);

        // P3 项目规则覆盖 P5 默认中文提交 & 默认 docs/CHANGELOG（均可一键翻转）
        let commit = res.iter().find(|r| r.slot == "commit_convention").expect("应检出 commit_convention");
        assert_eq!(commit.winner_layer, "P3_project");
        assert!(commit.overridable);
        let doc = res.iter().find(|r| r.slot == "doc_sync_target").expect("应检出 doc_sync_target");
        assert_eq!(doc.winner_layer, "P3_project");
        assert!(doc.overridable);

        // 一键翻转 commit_convention 后生成 ≤60 tok 显式锚点
        let mut flips = BTreeMap::new();
        flips.insert("commit_convention".into(), "devpulse".into());
        let res_flipped = arbitrate_six_slots(&ctx, RuleArbitrationMode::TrustNative, false, &flips, &[]);
        let c2 = res_flipped.iter().find(|r| r.slot == "commit_convention").unwrap();
        assert_eq!(c2.winner_layer, "devpulse_team");
        assert!(c2.flipped);
        let anchor = format_slot_arbitration_anchor(&res_flipped).unwrap();
        assert!(anchor.contains("<!-- devpulse:rule-arbitration -->"));
        assert!(crate::knowledge::estimate_tokens(&anchor) <= 60);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn skill_sop_dedup_matches_by_slug_and_body_3grams() {
        let tmp = std::env::temp_dir().join(format!("dp-skill-sop-{}", devpulse_core::ids::new_id()));
        let repo = tmp.join("repo");
        std::fs::create_dir_all(repo.join(".agents/skills/smart-commit")).unwrap();
        std::fs::write(
            repo.join(".agents/skills/smart-commit/SKILL.md"),
            "---\nname: smart-commit\ndescription: 智能提交规范\n---\n# 智能提交步骤\n先检查 git diff 再生成 Conventional Commits 提交信息并执行测试。\n",
        )
        .unwrap();

        let cache = AgentProfileCache::new();
        let ov = AgentExtensionOverrides::default();
        let ctx = cache.get_or_scan_with_home("codex", DriverKind::CodexAppServer, None, Some(&repo), None, &ov, true);

        let hit = match_sop_covered_by_native_skill(".ai/sop/smart-commit.md", "arbitrary", &ctx);
        assert!(hit.is_some());
        assert_eq!(hit.unwrap().0, "smart-commit");

        let hit_by_body = match_sop_covered_by_native_skill(
            ".ai/sop/commit-guide.md",
            "# 提交步骤\n先检查 git diff 再生成 Conventional Commits 提交信息并执行测试。\n",
            &ctx,
        );
        assert!(hit_by_body.is_some());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
