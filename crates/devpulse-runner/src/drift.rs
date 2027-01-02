//! 需求流程②：偏离检测引擎（需求拆解条目发现、确定性检查、AI 只读 Diff 审计、知识库演进记录与需求变更草稿）。
//!
//! 设计原则：
//! - **确定性检查零依赖**：需求单号、改动路径越界（支持前缀与 `*`/`**`/`?` glob）、基线文档 SHA-256 哈希变化均在本机即时完成；
//! - **AI 审计严格只读**：通过 `KbQaService::start_custom` 复用本机已登录 Agent 的只读沙箱/计划模式，绝不修改任何文件；
//! - **凭据脱敏**：Diff 收集阶段跳过 `.env`、私钥等敏感文件，并对正文做脱敏，避免密钥进入提示词或知识库；
//! - **报告双落点**：结构化报告入库供任务界面展示，同时幂等写入知识库演进记录（`docs/guides/evolution-drift.md`）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use devpulse_core::capsule::is_sensitive_path;
use devpulse_core::drift::{
    AcceptanceCriterion, AiAuditResult, CriterionVerdict, DeterministicCheck, DriftReport,
    RequirementCandidate, TaskRequirementSpec, normalize_criteria, normalize_path_rules,
    normalize_verdict,
};
use devpulse_core::feishu::{FeishuItem, FeishuItemStatus, FeishuItemType};
use regex::Regex;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{git, knowledge, project};

const MAX_AUDIT_DIFF_BYTES: usize = 48_000;
const MAX_SINGLE_FILE_DIFF_BYTES: usize = 12_000;
pub const DRIFT_EVOLUTION_SLUG: &str = "evolution-drift";

pub const DRIFT_AUDIT_SYSTEM_PROMPT: &str = "\
你是 DevPulse 的需求偏离只读审计员。请严格对照用户提供的「需求条目与验收标准」和「代码 Diff」，逐条审计实现是否存在偏离。\n\
铁律：\n\
1. 严格只读：不得修改、创建或删除任何文件，不得执行任何有副作用的命令。\n\
2. 逐条给证据：每一条验收标准都必须给出判定（compliant=符合 / drifted=偏离 / inconclusive=无法判断）以及具体的 Diff/文件路径/代码符号证据，严禁臆造未在 Diff 或只读查阅中看到的代码。\n\
3. 只输出一个合法的 JSON 对象，不要输出多余说明文字，格式如下：\n\
{\n\
  \"overall\": \"compliant | drifted | inconclusive\",\n\
  \"summary\": \"一句话中文审计结论\",\n\
  \"items\": [\n\
    {\n\
      \"criterion_id\": \"AC-1\",\n\
      \"criterion_text\": \"原验收标准\",\n\
      \"verdict\": \"compliant | drifted | inconclusive\",\n\
      \"evidence\": \"具体文件、函数、行号或 Diff 证据\",\n\
      \"suggestion\": \"偏离或无法判断时的修复或需求变更建议（符合时为空字符串）\"\n\
    }\n\
  ],\n\
  \"extra_scope_findings\": [\"Diff 中存在但验收标准未提及的额外高风险或越界改动（无则为空数组）\"]\n\
}\n\
4. 若 Diff 被截断或缺少足够上下文且无法确认，请如实判定为 inconclusive 并说明缺少什么证据。";

static REQ_ID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b((?:REQ|CR|FEAT|TASK|BUG|ISSUE|STORY|JIRA|EPIC|SPEC)[-_]?\d{1,6})\b").unwrap()
});

// ------------------------------------------------------------------ 哈希与文档读取

/// 计算文本内容的规范化 SHA-256 十六进制哈希（统一 `\r\n` 为 `\n` 保证跨平台一致）。
pub fn compute_content_hash(content: &str) -> String {
    let normalized = content.replace("\r\n", "\n");
    let digest = Sha256::digest(normalized.as_bytes());
    hex::encode(digest)
}

/// 校验并定位仓库内安全相对文档路径（拒绝 `..` 与越出仓库边界的符号链接）。
pub fn resolve_repo_doc_path(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let norm = rel.trim().replace('\\', "/").trim_start_matches("./").to_string();
    if norm.is_empty()
        || norm.starts_with('/')
        || norm.split('/').any(|s| s.is_empty() || s == "..")
    {
        return Err(format!("非法基线文档路径：{rel}"));
    }
    if let Ok(p) = project::doc_path(root, &norm) {
        return Ok(p);
    }
    let repo_canon = root.canonicalize().map_err(|e| format!("校验仓库根目录失败：{e}"))?;
    let target = root.join(&norm);
    if !target.is_file() {
        return Err(format!("基线文档不存在：{norm}"));
    }
    let target_canon = target.canonicalize().map_err(|e| format!("校验基线文档路径失败：{e}"))?;
    if !target_canon.starts_with(&repo_canon) {
        return Err(format!("基线文档越出项目边界：{norm}"));
    }
    Ok(target_canon)
}

/// 读取基线文档并计算其 SHA-256 哈希与前 2000 字符摘要快照。
pub fn compute_doc_hash(root: &Path, doc_path: &str) -> Result<(String, String), String> {
    let full = resolve_repo_doc_path(root, doc_path)?;
    let content = std::fs::read_to_string(&full).map_err(|e| format!("读取基线文档失败：{e}"))?;
    let hash = compute_content_hash(&content);
    let snapshot: String = content.trim().chars().take(2000).collect();
    Ok((hash, snapshot))
}

// ------------------------------------------------------------------ 需求拆解条目发现

/// 从单篇 Markdown 需求/拆解文档解析出一个或多个候选需求条目。
pub fn parse_requirements_from_markdown(doc_path: &str, content: &str) -> Vec<RequirementCandidate> {
    let hash = compute_content_hash(content);
    let norm_path = doc_path.replace('\\', "/");
    let low_path = norm_path.to_lowercase();
    let is_req_path = low_path.contains("requirement")
        || low_path.contains("spec")
        || low_path.contains("prd")
        || low_path.contains("breakdown")
        || low_path.contains("feishu")
        || low_path.contains("需求")
        || low_path.contains("拆解");

    // 拆出可选 frontmatter
    let (fm_lines, body) = split_frontmatter(content);
    let fm_req_id = fm_field(&fm_lines, "requirement_id")
        .or_else(|| fm_field(&fm_lines, "req_id"))
        .or_else(|| fm_field(&fm_lines, "ticket"))
        .or_else(|| fm_field(&fm_lines, "id"));
    let fm_title = fm_field(&fm_lines, "title");
    let fm_cat = fm_field(&fm_lines, "category").unwrap_or_default().to_lowercase();
    let is_req_fm = fm_req_id.is_some()
        || matches!(fm_cat.as_str(), "requirement" | "spec" | "prd" | "需求" | "需求拆解");

    // 检查是否包含多个按 `## REQ-xxx` / `### REQ-xxx` 拆解的二级/三级需求节
    let sections = split_requirement_sections(body);
    if !sections.is_empty() {
        return sections
            .into_iter()
            .map(|(sec_id, sec_title, sec_body)| {
                let criteria = extract_acceptance_criteria(&sec_body);
                let paths = extract_allowed_paths(&sec_body);
                let summary = extract_summary(&sec_body);
                RequirementCandidate {
                    source: "breakdown".into(),
                    requirement_id: sec_id,
                    title: sec_title,
                    summary,
                    doc_path: Some(norm_path.clone()),
                    baseline_hash: Some(hash.clone()),
                    feishu_item_id: None,
                    source_url: None,
                    acceptance_criteria: criteria,
                    allowed_paths: paths,
                }
            })
            .collect();
    }

    // 单文档模式：只有路径/frontmatter 像需求文档，或正文含需求单号且含验收标准时才作为候选
    let criteria = extract_acceptance_criteria(body);
    let req_id_in_body = extract_first_req_id(body);
    let req_id_in_path = extract_first_req_id(&norm_path);
    let req_id = fm_req_id.or(req_id_in_body).or(req_id_in_path).unwrap_or_default();

    if !is_req_path && !is_req_fm && !( !req_id.is_empty() && !criteria.is_empty() ) {
        return Vec::new();
    }
    if req_id.is_empty() && criteria.is_empty() && !is_req_path && !is_req_fm {
        return Vec::new();
    }

    let h1 = body
        .lines()
        .find_map(|l| l.trim().strip_prefix("# ").map(str::trim))
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let title = fm_title
        .or(h1)
        .unwrap_or_else(|| {
            norm_path
                .rsplit('/')
                .next()
                .unwrap_or(&norm_path)
                .trim_end_matches(".md")
                .to_string()
        });
    let summary = extract_summary(body);
    let paths = extract_allowed_paths(body);

    vec![RequirementCandidate {
        source: "breakdown".into(),
        requirement_id: req_id,
        title,
        summary,
        doc_path: Some(norm_path),
        baseline_hash: Some(hash),
        feishu_item_id: None,
        source_url: None,
        acceptance_criteria: criteria,
        allowed_paths: paths,
    }]
}

/// 扫描项目知识库与飞书需求条目，返回可供任务关联的候选需求列表。
pub fn discover_requirement_candidates(
    root: Option<&Path>,
    feishu_items: &[FeishuItem],
) -> Vec<RequirementCandidate> {
    let mut out = Vec::new();
    let mut seen_keys: HashSet<String> = HashSet::new();

    if let Some(repo) = root {
        let state = project::docs_state(repo);
        for rel in state.files {
            // 跳过偏离检测自身生成的演进记录，避免循环引用
            if rel.ends_with(&format!("{DRIFT_EVOLUTION_SLUG}.md")) {
                continue;
            }
            let Ok(content) = project::read_doc(repo, &rel) else {
                continue;
            };
            for cand in parse_requirements_from_markdown(&rel, &content) {
                let key = format!(
                    "doc:{}:{}:{}",
                    cand.doc_path.as_deref().unwrap_or(""),
                    cand.requirement_id.to_uppercase(),
                    cand.title
                );
                if seen_keys.insert(key) {
                    out.push(cand);
                }
            }
        }
    }

    for item in feishu_items {
        if item.item_type != FeishuItemType::Requirement || item.status == FeishuItemStatus::Dismissed {
            continue;
        }
        let req_id = extract_first_req_id(&item.title)
            .or_else(|| extract_first_req_id(&item.content))
            .unwrap_or_else(|| {
                let short: String = item.external_id.chars().take(8).collect();
                format!("FEISHU-{short}")
            });
        let criteria = extract_acceptance_criteria(&item.content);
        let paths = extract_allowed_paths(&item.content);
        let summary: String = item
            .content
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(3)
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(240)
            .collect();
        let key = format!("feishu:{}", item.id);
        if seen_keys.insert(key) {
            out.push(RequirementCandidate {
                source: "feishu".into(),
                requirement_id: req_id,
                title: item.title.clone(),
                summary,
                doc_path: None,
                baseline_hash: Some(item.revision_hash.clone()),
                feishu_item_id: Some(item.id.clone()),
                source_url: Some(item.source_url.clone()),
                acceptance_criteria: criteria,
                allowed_paths: paths,
            });
        }
    }

    out
}

fn split_frontmatter(text: &str) -> (Vec<&str>, &str) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut pos = 0;
    let mut head = Vec::new();
    for (i, raw) in text.split_inclusive('\n').enumerate() {
        pos += raw.len();
        let line = raw.trim_end_matches(['\n', '\r']);
        if i == 0 {
            if line != "---" {
                return (Vec::new(), text);
            }
        } else if line == "---" {
            return if head.iter().any(|l: &&str| l.contains(':')) {
                (head, &text[pos..])
            } else {
                (Vec::new(), text)
            };
        } else if i > 60 {
            break;
        } else {
            head.push(line);
        }
    }
    (Vec::new(), text)
}

fn fm_field(head: &[&str], key: &str) -> Option<String> {
    head.iter().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        if k.trim().eq_ignore_ascii_case(key) {
            let val = v.trim().trim_matches(['"', '\'']).trim();
            (!val.is_empty()).then(|| val.to_string())
        } else {
            None
        }
    })
}

fn extract_first_req_id(text: &str) -> Option<String> {
    REQ_ID_RE
        .captures(text)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_uppercase())
}

fn split_requirement_sections(body: &str) -> Vec<(String, String, String)> {
    let mut sections: Vec<(String, String, String)> = Vec::new();
    let mut cur: Option<(String, String, String)> = None;
    let mut cur_level = 0usize;

    for line in body.lines() {
        let trimmed = line.trim();
        let level = if trimmed.starts_with("### ") {
            3
        } else if trimmed.starts_with("## ") {
            2
        } else {
            0
        };
        if level > 0 {
            let heading = trimmed[level + 1..].trim();
            if let Some(req_id) = extract_first_req_id(heading) {
                if let Some(prev) = cur.take() {
                    sections.push(prev);
                }
                let clean_title = heading.to_string();
                cur = Some((req_id, clean_title, String::new()));
                cur_level = level;
                continue;
            } else if cur.is_some() && level <= cur_level {
                // 遇到同级或更高级的非需求标题，结束当前需求节
                if let Some(prev) = cur.take() {
                    sections.push(prev);
                }
            }
        }
        if let Some((_, _, ref mut buf)) = cur {
            buf.push_str(line);
            buf.push('\n');
        }
    }
    if let Some(prev) = cur.take() {
        sections.push(prev);
    }
    sections
}

fn extract_acceptance_criteria(body: &str) -> Vec<AcceptanceCriterion> {
    let mut in_ac = false;
    let mut ac_heading_level = 0usize;
    let mut explicit_items: Vec<AcceptanceCriterion> = Vec::new();
    let mut fallback_checks: Vec<AcceptanceCriterion> = Vec::new();

    for line in body.lines() {
        let trimmed = line.trim();
        let heading_level = trimmed.chars().take_while(|&c| c == '#').count();
        if heading_level > 0 && trimmed.chars().nth(heading_level) == Some(' ') {
            let heading = trimmed[heading_level + 1..].trim().to_lowercase();
            if heading.contains("验收标准")
                || heading.contains("验收条件")
                || heading.contains("完成标准")
                || heading.contains("acceptance criteria")
                || heading == "ac"
            {
                in_ac = true;
                ac_heading_level = heading_level;
                continue;
            } else if in_ac && heading_level <= ac_heading_level {
                in_ac = false;
            }
        }

        // 也支持行内粗体标题如 `**验收标准**` / `验收标准：`
        let low = trimmed.to_lowercase();
        if low.starts_with("**验收标准")
            || low.starts_with("验收标准：")
            || low.starts_with("验收标准:")
            || low.starts_with("acceptance criteria")
        {
            in_ac = true;
            ac_heading_level = 6;
            continue;
        }
        if in_ac
            && (low.starts_with("**允许路径")
                || low.starts_with("**改动路径")
                || low.starts_with("**影响范围")
                || low.starts_with("允许路径")
                || low.starts_with("改动路径"))
        {
            in_ac = false;
            continue;
        }

        if let Some(item_text) = strip_list_item(trimmed) {
            if in_ac {
                explicit_items.push(AcceptanceCriterion {
                    id: String::new(),
                    text: item_text,
                    required: true,
                });
            } else if trimmed.starts_with("- [ ] ") || trimmed.starts_with("- [x] ") || trimmed.starts_with("- [X] ") {
                fallback_checks.push(AcceptanceCriterion {
                    id: String::new(),
                    text: item_text,
                    required: true,
                });
            }
        }
    }

    let chosen = if !explicit_items.is_empty() {
        explicit_items
    } else {
        fallback_checks
    };
    normalize_criteria(chosen)
}

fn strip_list_item(trimmed: &str) -> Option<String> {
    for prefix in ["- [ ] ", "- [x] ", "- [X] ", "* [ ] ", "* [x] ", "- ", "* "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let t = rest.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    // 有序列表 `1. xxx`
    let digits = trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 {
        let rest = &trimmed[digits..];
        if let Some(after) = rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") ")) {
            let t = after.trim();
            if !t.is_empty() {
                return Some(t.to_string());
            }
        }
    }
    None
}

fn extract_allowed_paths(body: &str) -> Vec<String> {
    static CODE_PATH_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"`([A-Za-z0-9_./*?-]+/[A-Za-z0-9_./*?-]*)`").unwrap());
    let mut in_scope = false;
    let mut paths = Vec::new();

    for line in body.lines() {
        let trimmed = line.trim();
        let low = trimmed.to_lowercase();
        if low.contains("允许路径")
            || low.contains("改动路径")
            || low.contains("改动范围")
            || low.contains("影响路径")
            || low.contains("涉及路径")
            || low.contains("allowed_paths")
            || low.contains("allowed paths")
        {
            in_scope = true;
            for cap in CODE_PATH_RE.captures_iter(trimmed) {
                if let Some(m) = cap.get(1) {
                    paths.push(m.as_str().to_string());
                }
            }
            continue;
        }
        if in_scope {
            if trimmed.starts_with('#') || trimmed.is_empty() && !paths.is_empty() {
                in_scope = false;
                continue;
            }
            for cap in CODE_PATH_RE.captures_iter(trimmed) {
                if let Some(m) = cap.get(1) {
                    paths.push(m.as_str().to_string());
                }
            }
            if let Some(item) = strip_list_item(trimmed) {
                let plain = item.trim_matches('`').trim();
                if plain.contains('/') && !plain.contains(' ') {
                    paths.push(plain.to_string());
                }
            }
        }
    }
    normalize_path_rules(paths)
}

fn extract_summary(body: &str) -> String {
    body.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("```"))
        .take(3)
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(260)
        .collect()
}

// ------------------------------------------------------------------ 路径规则匹配

/// 匹配改动路径是否命中允许/禁止规则：
/// - 支持精确路径（`apps/desktop/src/api.ts`）；
/// - 支持目录前缀（`crates/devpulse-runner/` 或 `crates/devpulse-runner`）；
/// - 支持通配符（`**`、`*`、`?`）。
pub fn path_matches_rule(file: &str, rule: &str) -> bool {
    let f_owned = file.trim().replace('\\', "/");
    let r_owned = rule.trim().replace('\\', "/");
    let f = f_owned.trim_start_matches("./").trim_start_matches('/');
    let r = r_owned.trim_start_matches("./").trim_start_matches('/');
    if f.is_empty() || r.is_empty() {
        return false;
    }
    if r == "." || r == "*" || r == "**" || r == "**/*" {
        return true;
    }
    if r.contains('*') || r.contains('?') {
        return glob_to_regex(r).is_match(f);
    }
    let dir_prefix = r.trim_end_matches('/');
    f == dir_prefix
        || (f.len() > dir_prefix.len()
            && f.starts_with(dir_prefix)
            && f.as_bytes()[dir_prefix.len()] == b'/')
}

fn glob_to_regex(pattern: &str) -> Regex {
    let mut re = String::from("^");
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' => {
                if i + 1 < chars.len() && chars[i + 1] == '*' {
                    // `**/` 匹配零或多级目录
                    if i + 2 < chars.len() && chars[i + 2] == '/' {
                        re.push_str("(?:.*/)?");
                        i += 3;
                    } else {
                        re.push_str(".*");
                        i += 2;
                    }
                } else {
                    re.push_str("[^/]*");
                    i += 1;
                }
            }
            '?' => {
                re.push_str("[^/]");
                i += 1;
            }
            c => {
                re.push_str(&regex::escape(&c.to_string()));
                i += 1;
            }
        }
    }
    re.push('$');
    Regex::new(&re).unwrap_or_else(|_| Regex::new("^$").unwrap())
}

// ------------------------------------------------------------------ 确定性检查

pub struct DeterministicInput<'a> {
    pub repo_root: Option<&'a Path>,
    pub work_cwd: Option<&'a Path>,
    /// `pre_commit` | `pre_merge` | `manual`
    pub trigger: &'a str,
    pub commit_message: Option<&'a str>,
    pub branch: Option<&'a str>,
    pub changed_files: &'a [String],
    pub commit_subjects: &'a [String],
    pub spec: Option<&'a TaskRequirementSpec>,
    pub current_feishu_revision: Option<&'a str>,
}

fn contains_req_id(haystack: &str, req_id: &str) -> bool {
    let id = req_id.trim();
    if id.is_empty() {
        return false;
    }
    let pat = format!(r"(?i)(?:^|[^A-Za-z0-9]){}(?:$|[^A-Za-z0-9])", regex::escape(id));
    Regex::new(&pat)
        .map(|re| re.is_match(haystack))
        .unwrap_or_else(|_| haystack.to_ascii_lowercase().contains(&id.to_ascii_lowercase()))
}

/// 运行三大确定性检查：需求单号、改动路径越界、基线哈希变化。
pub fn run_deterministic_checks(input: &DeterministicInput<'_>) -> Vec<DeterministicCheck> {
    let mut checks = Vec::with_capacity(3);

    // 1. 需求单号检查
    checks.push(check_requirement_id(input));

    // 2. 改动路径越界检查
    checks.push(check_path_scope(input));

    // 3. 基线哈希变化检查
    checks.push(check_baseline_hash(input));

    checks
}

fn check_requirement_id(input: &DeterministicInput<'_>) -> DeterministicCheck {
    let req_id = input
        .spec
        .map(|s| s.requirement_id.trim())
        .filter(|s| !s.is_empty());

    let Some(req_id) = req_id else {
        // 未关联或未填需求单号：检查提交里是否带有任意规范单号作为提示
        let mut texts: Vec<String> = Vec::new();
        if let Some(msg) = input.commit_message.map(str::trim).filter(|s| !s.is_empty()) {
            texts.push(msg.to_string());
        }
        texts.extend(input.commit_subjects.iter().cloned());
        let found: Vec<String> = texts
            .iter()
            .filter_map(|t| extract_first_req_id(t))
            .collect();
        let msg = if input.spec.is_some() {
            "任务已关联需求条目但未填写需求单号（建议补充 REQ-xxx / CR-xx）".to_string()
        } else {
            "任务尚未关联需求条目与需求单号（建议先在任务顶部关联需求条目）".to_string()
        };
        let evidence = if !found.is_empty() {
            vec![format!("提交中检测到候选单号：{}", found.join("、"))]
        } else {
            vec!["未在任务需求绑定或提交信息中检测到需求单号".to_string()]
        };
        return DeterministicCheck {
            rule: "requirement_id".into(),
            label: "需求单号检查".into(),
            status: "warn".into(),
            message: msg,
            evidence,
        };
    };

    match input.trigger {
        "pre_commit" => {
            if let Some(msg) = input.commit_message.map(str::trim).filter(|s| !s.is_empty()) {
                if contains_req_id(msg, req_id) {
                    return DeterministicCheck {
                        rule: "requirement_id".into(),
                        label: "需求单号检查".into(),
                        status: "pass".into(),
                        message: format!("本次提交信息已包含关联需求单号 {req_id}"),
                        evidence: vec![format!("提交信息：{msg}")],
                    };
                }
                return DeterministicCheck {
                    rule: "requirement_id".into(),
                    label: "需求单号检查".into(),
                    status: "drift".into(),
                    message: format!("本次提交信息未包含关联需求单号 {req_id}"),
                    evidence: vec![
                        format!("期望需求单号：{req_id}"),
                        format!("待提交信息：{msg}"),
                    ],
                };
            }
            // 未提供待提交信息时，检查已有提交记录
            let matched: Vec<String> = input
                .commit_subjects
                .iter()
                .filter(|s| contains_req_id(s, req_id))
                .cloned()
                .collect();
            if !matched.is_empty() {
                DeterministicCheck {
                    rule: "requirement_id".into(),
                    label: "需求单号检查".into(),
                    status: "pass".into(),
                    message: format!("分支提交已关联需求单号 {req_id}"),
                    evidence: matched.into_iter().take(5).collect(),
                }
            } else {
                DeterministicCheck {
                    rule: "requirement_id".into(),
                    label: "需求单号检查".into(),
                    status: "drift".into(),
                    message: format!("未填写含需求单号 {req_id} 的提交信息，且分支历史提交中也未引用该单号"),
                    evidence: vec![format!("期望需求单号：{req_id}")],
                }
            }
        }
        "pre_merge" => {
            let mut matched: Vec<String> = input
                .commit_subjects
                .iter()
                .filter(|s| contains_req_id(s, req_id))
                .cloned()
                .collect();
            if let Some(m) = input.commit_message.map(str::trim).filter(|s| !s.is_empty())
                && contains_req_id(m, req_id)
            {
                matched.push(format!("合并信息：{m}"));
            }
            if !matched.is_empty() {
                DeterministicCheck {
                    rule: "requirement_id".into(),
                    label: "需求单号检查".into(),
                    status: "pass".into(),
                    message: format!("待合并提交已引用关联需求单号 {req_id}"),
                    evidence: matched.into_iter().take(5).collect(),
                }
            } else {
                let mut ev = vec![format!("期望需求单号：{req_id}")];
                if let Some(br) = input.branch.filter(|b| !b.trim().is_empty()) {
                    ev.push(format!("源分支：{br}"));
                }
                for subj in input.commit_subjects.iter().take(5) {
                    ev.push(format!("未含单号提交：{subj}"));
                }
                if input.commit_subjects.is_empty() {
                    ev.push("源分支相对当前目标分支无新提交".into());
                }
                DeterministicCheck {
                    rule: "requirement_id".into(),
                    label: "需求单号检查".into(),
                    status: "drift".into(),
                    message: format!("待合并分支的提交记录均未包含关联需求单号 {req_id}"),
                    evidence: ev,
                }
            }
        }
        _ => {
            // manual 审计：有提交则核对是否含单号，尚未提交则给出通过并提醒提交时附带
            if input.commit_subjects.is_empty() {
                return DeterministicCheck {
                    rule: "requirement_id".into(),
                    label: "需求单号检查".into(),
                    status: "pass".into(),
                    message: format!("已关联需求单号 {req_id}（当前尚无新提交，提交时请在提交信息中附带 {req_id}）"),
                    evidence: vec![format!("已绑定需求单号：{req_id}")],
                };
            }
            let matched: Vec<String> = input
                .commit_subjects
                .iter()
                .filter(|s| contains_req_id(s, req_id))
                .cloned()
                .collect();
            if !matched.is_empty() {
                DeterministicCheck {
                    rule: "requirement_id".into(),
                    label: "需求单号检查".into(),
                    status: "pass".into(),
                    message: format!("当前分支提交已包含需求单号 {req_id}"),
                    evidence: matched.into_iter().take(5).collect(),
                }
            } else {
                let mut ev = vec![format!("期望需求单号：{req_id}")];
                for subj in input.commit_subjects.iter().take(5) {
                    ev.push(format!("未含单号提交：{subj}"));
                }
                DeterministicCheck {
                    rule: "requirement_id".into(),
                    label: "需求单号检查".into(),
                    status: "drift".into(),
                    message: format!("已有 {} 条提交未包含需求单号 {req_id}", input.commit_subjects.len()),
                    evidence: ev,
                }
            }
        }
    }
}

fn check_path_scope(input: &DeterministicInput<'_>) -> DeterministicCheck {
    let Some(spec) = input.spec else {
        return DeterministicCheck {
            rule: "path_scope".into(),
            label: "改动路径越界检查".into(),
            status: "skipped".into(),
            message: "未关联需求路径范围，跳过路径越界检查".into(),
            evidence: vec![format!("本次变动文件数：{}", input.changed_files.len())],
        };
    };
    if spec.allowed_paths.is_empty() && spec.forbidden_paths.is_empty() {
        return DeterministicCheck {
            rule: "path_scope".into(),
            label: "改动路径越界检查".into(),
            status: "skipped".into(),
            message: "未配置允许或禁止改动路径规则".into(),
            evidence: vec![format!("本次变动文件数：{}", input.changed_files.len())],
        };
    }

    let mut violations: Vec<String> = Vec::new();
    for file in input.changed_files {
        // 偏离报告演进记录自身不视为越界
        if file.ends_with(&format!("{DRIFT_EVOLUTION_SLUG}.md")) {
            continue;
        }
        if let Some(hit) = spec.forbidden_paths.iter().find(|rule| path_matches_rule(file, rule)) {
            violations.push(format!("禁止路径：{file}（命中规则 {hit}）"));
            continue;
        }
        if !spec.allowed_paths.is_empty()
            && !spec.allowed_paths.iter().any(|rule| path_matches_rule(file, rule))
        {
            violations.push(format!("越出允许范围：{file}"));
        }
    }

    if violations.is_empty() {
        DeterministicCheck {
            rule: "path_scope".into(),
            label: "改动路径越界检查".into(),
            status: "pass".into(),
            message: format!("全部 {} 个改动文件均在需求允许路径范围内", input.changed_files.len()),
            evidence: vec![
                format!("允许路径规则：{}", if spec.allowed_paths.is_empty() { "不限".into() } else { spec.allowed_paths.join("、") }),
                format!("禁止路径规则：{}", if spec.forbidden_paths.is_empty() { "无".into() } else { spec.forbidden_paths.join("、") }),
            ],
        }
    } else {
        let total = violations.len();
        let mut ev: Vec<String> = violations.into_iter().take(25).collect();
        if total > 25 {
            ev.push(format!("…… 其余 {} 处越界未展开", total - 25));
        }
        if !spec.allowed_paths.is_empty() {
            ev.push(format!("允许范围：{}", spec.allowed_paths.join("、")));
        }
        DeterministicCheck {
            rule: "path_scope".into(),
            label: "改动路径越界检查".into(),
            status: "drift".into(),
            message: format!("发现 {total} 个改动文件越出需求允许路径范围或触及禁止路径"),
            evidence: ev,
        }
    }
}

fn check_baseline_hash(input: &DeterministicInput<'_>) -> DeterministicCheck {
    let Some(spec) = input.spec else {
        return DeterministicCheck {
            rule: "baseline_hash".into(),
            label: "基线哈希变化检查".into(),
            status: "skipped".into(),
            message: "未绑定需求基线文档，跳过基线哈希检查".into(),
            evidence: vec![],
        };
    };

    if let Some(doc_path) = spec.baseline_doc_path.as_deref().filter(|s| !s.trim().is_empty()) {
        let lookup_root = input.repo_root.or(input.work_cwd);
        let Some(root) = lookup_root else {
            return DeterministicCheck {
                rule: "baseline_hash".into(),
                label: "基线哈希变化检查".into(),
                status: "warn".into(),
                message: format!("项目未绑定本地目录，无法读取基线文档 {doc_path} 核对哈希"),
                evidence: vec![format!("基线文档：{doc_path}")],
            };
        };
        let doc_modified_in_task = input.changed_files.iter().any(|f| f == doc_path);
        match compute_doc_hash(root, doc_path) {
            Ok((current_hash, _)) => match spec.baseline_hash.as_deref().filter(|s| !s.trim().is_empty()) {
                Some(expected) if expected == current_hash => {
                    let mut ev = vec![
                        format!("基线文档：{doc_path}"),
                        format!("SHA-256：{}", &current_hash[..current_hash.len().min(12)]),
                    ];
                    if doc_modified_in_task {
                        ev.push("提示：当前任务工作区也修改了该基线文档，合并前请确认是否已走需求变更流程".into());
                    }
                    DeterministicCheck {
                        rule: "baseline_hash".into(),
                        label: "基线哈希变化检查".into(),
                        status: "pass".into(),
                        message: "需求基线文档内容与锁定基线哈希一致".into(),
                        evidence: ev,
                    }
                }
                Some(expected) => DeterministicCheck {
                    rule: "baseline_hash".into(),
                    label: "基线哈希变化检查".into(),
                    status: "drift".into(),
                    message: "需求基线文档内容已变化（基线哈希不一致），当前实现可能与最新基线偏离".into(),
                    evidence: vec![
                        format!("基线文档：{doc_path}"),
                        format!("锁定基线哈希：{}", &expected[..expected.len().min(12)]),
                        format!("当前文档哈希：{}", &current_hash[..current_hash.len().min(12)]),
                    ],
                },
                None => DeterministicCheck {
                    rule: "baseline_hash".into(),
                    label: "基线哈希变化检查".into(),
                    status: "warn".into(),
                    message: "已指定基线文档但尚未锁定基线哈希，建议刷新并锁定基线哈希".into(),
                    evidence: vec![
                        format!("基线文档：{doc_path}"),
                        format!("当前文档哈希：{}", &current_hash[..current_hash.len().min(12)]),
                    ],
                },
            },
            Err(e) => DeterministicCheck {
                rule: "baseline_hash".into(),
                label: "基线哈希变化检查".into(),
                status: "drift".into(),
                message: format!("无法校验需求基线文档：{e}"),
                evidence: vec![
                    format!("基线文档：{doc_path}"),
                    format!(
                        "锁定基线哈希：{}",
                        spec.baseline_hash
                            .as_deref()
                            .map(|h| &h[..h.len().min(12)])
                            .unwrap_or("无")
                    ),
                ],
            },
        }
    } else if spec.feishu_item_id.is_some()
        && let Some(expected) = spec.baseline_hash.as_deref().filter(|s| !s.trim().is_empty())
    {
        match input.current_feishu_revision.filter(|s| !s.trim().is_empty()) {
            Some(curr) if curr == expected => DeterministicCheck {
                rule: "baseline_hash".into(),
                label: "基线哈希变化检查".into(),
                status: "pass".into(),
                message: "飞书需求条目版本哈希与关联时基线一致".into(),
                evidence: vec![format!("飞书版本哈希：{}", &curr[..curr.len().min(12)])],
            },
            Some(curr) => DeterministicCheck {
                rule: "baseline_hash".into(),
                label: "基线哈希变化检查".into(),
                status: "drift".into(),
                message: "飞书需求条目内容已更新（基线哈希已变化），请核对最新需求并更新基线".into(),
                evidence: vec![
                    format!("锁定基线哈希：{}", &expected[..expected.len().min(12)]),
                    format!("当前飞书哈希：{}", &curr[..curr.len().min(12)]),
                ],
            },
            None => DeterministicCheck {
                rule: "baseline_hash".into(),
                label: "基线哈希变化检查".into(),
                status: "warn".into(),
                message: "未找到关联飞书条目的最新修订记录，无法核对基线是否变化".into(),
                evidence: vec![format!("锁定基线哈希：{}", &expected[..expected.len().min(12)])],
            },
        }
    } else {
        DeterministicCheck {
            rule: "baseline_hash".into(),
            label: "基线哈希变化检查".into(),
            status: "skipped".into(),
            message: "未绑定需求基线文档或飞书条目基线哈希".into(),
            evidence: vec![],
        }
    }
}

// ------------------------------------------------------------------ Diff 安全采集与 AI 审计 Prompt

/// 采集供 AI 只读审计使用的脱敏、限长 Diff 文本（跳过敏感凭据文件与二进制文件）。
pub fn collect_audit_diff(
    cwd: &Path,
    base: &str,
    merge_branch: Option<&str>,
) -> Result<(Vec<String>, String), String> {
    if let Some(branch) = merge_branch {
        let names_out = git::run(cwd, &["diff", "--name-only", &format!("HEAD...{branch}")])
            .map_err(|e| e.to_string())?;
        let files: Vec<String> = names_out
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let mut acc = String::new();
        acc.push_str(&format!("改动文件总数：{}\n", files.len()));
        for f in &files {
            acc.push_str(&format!("- {f}\n"));
        }
        acc.push('\n');
        for f in &files {
            if acc.len() >= MAX_AUDIT_DIFF_BYTES {
                acc.push_str("\n（后续文件 Diff 已达长度上限，省略；如需核查可只读查阅仓库文件）\n");
                break;
            }
            if is_sensitive_path(f) {
                acc.push_str(&format!("=== {f} ===\n（敏感文件，已跳过正文）\n\n"));
                continue;
            }
            let patch = git::run(
                cwd,
                &["diff", "--no-ext-diff", "-U3", &format!("HEAD...{branch}"), "--", f],
            )
            .unwrap_or_default();
            let clean = project::safe_title(&patch);
            let clipped: String = clean.chars().take(MAX_SINGLE_FILE_DIFF_BYTES).collect();
            acc.push_str(&format!("=== {f} ===\n{clipped}\n\n"));
        }
        return Ok((files, acc));
    }

    let stats = git::diff_stat(cwd, base).map_err(|e| e.to_string())?;
    let files: Vec<String> = stats.iter().map(|s| s.path.clone()).collect();
    let mut acc = String::new();
    acc.push_str(&format!("改动文件总数：{}\n", stats.len()));
    for s in &stats {
        acc.push_str(&format!("- [{}] {} (+{} / -{})\n", s.status, s.path, s.additions, s.deletions));
    }
    acc.push('\n');
    for s in &stats {
        if acc.len() >= MAX_AUDIT_DIFF_BYTES {
            acc.push_str("\n（后续文件 Diff 已达长度上限，省略；如需核查可只读查阅仓库文件）\n");
            break;
        }
        if is_sensitive_path(&s.path) {
            acc.push_str(&format!("=== {} ===\n（敏感文件，已跳过正文）\n\n", s.path));
            continue;
        }
        if s.binary {
            acc.push_str(&format!("=== {} ===\n（二进制文件，已跳过正文）\n\n", s.path));
            continue;
        }
        let patch = git::diff_file(cwd, base, &s.path).unwrap_or_default();
        let clean = project::safe_title(&patch);
        let clipped: String = clean.chars().take(MAX_SINGLE_FILE_DIFF_BYTES).collect();
        acc.push_str(&format!("=== {} ===\n{clipped}\n\n", s.path));
    }
    Ok((files, acc))
}

/// 组装发送给只读 AI 审计员的完整输入提示词。
pub fn build_audit_prompt(
    project_name: &str,
    task_title: &str,
    spec: &TaskRequirementSpec,
    deterministic: &[DeterministicCheck],
    diff_text: &str,
) -> String {
    let mut out = String::new();
    out.push_str(&format!("# 偏离检测审计输入\n\n- 项目：{project_name}\n- 任务：{task_title}\n"));
    if !spec.requirement_id.trim().is_empty() {
        out.push_str(&format!("- 需求单号：{}\n", spec.requirement_id));
    }
    if !spec.requirement_title.trim().is_empty() {
        out.push_str(&format!("- 需求标题：{}\n", spec.requirement_title));
    }
    if !spec.requirement_summary.trim().is_empty() {
        out.push_str(&format!("- 需求说明：{}\n", spec.requirement_summary));
    }
    if !spec.allowed_paths.is_empty() {
        out.push_str(&format!("- 允许改动路径：{}\n", spec.allowed_paths.join("、")));
    }
    if !spec.forbidden_paths.is_empty() {
        out.push_str(&format!("- 禁止改动路径：{}\n", spec.forbidden_paths.join("、")));
    }

    out.push_str("\n## 验收标准列表（必须逐条判定并给出证据）\n");
    for c in &spec.acceptance_criteria {
        out.push_str(&format!(
            "- [{}] {}（{}）\n",
            c.id,
            c.text,
            if c.required { "必选" } else { "可选" }
        ));
    }

    out.push_str("\n## 确定性检查摘要\n");
    for chk in deterministic {
        out.push_str(&format!("- {} [{}]: {}\n", chk.label, chk.status, chk.message));
        for ev in chk.evidence.iter().take(6) {
            out.push_str(&format!("  - {ev}\n"));
        }
    }

    out.push_str("\n## 代码 Diff（已脱敏）\n");
    if diff_text.trim().is_empty() {
        out.push_str("（当前工作区无代码改动 Diff）\n");
    } else {
        out.push_str(diff_text);
    }
    out.push_str("\n请严格按照系统提示词规定的 JSON 格式输出偏离检测报告。");
    out
}

#[derive(Debug, Deserialize)]
struct RawAiAudit {
    #[serde(default)]
    summary: String,
    #[serde(default)]
    items: Vec<RawCriterionVerdict>,
    #[serde(default)]
    extra_scope_findings: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct RawCriterionVerdict {
    #[serde(default)]
    criterion_id: String,
    #[serde(default)]
    criterion_text: String,
    #[serde(default)]
    verdict: String,
    #[serde(default)]
    evidence: String,
    #[serde(default)]
    suggestion: Option<String>,
}

pub(crate) fn extract_json_object(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        return Some(trimmed);
    }
    // 优先提取 ```json ... ``` 或 ``` ... ``` 中的对象
    for marker in ["```json", "```JSON", "```"] {
        if let Some(idx) = trimmed.find(marker) {
            let after = &trimmed[idx + marker.len()..];
            if let Some(end) = after.find("```") {
                let inner = after[..end].trim();
                if let Some(s) = inner.find('{')
                    && let Some(e) = inner.rfind('}')
                    && e > s
                {
                    return Some(&inner[s..=e]);
                }
            }
        }
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    (end > start).then_some(&trimmed[start..=end])
}

/// 解析 AI 只读审计输出，确保每条验收标准都有合法的 `compliant | drifted | inconclusive` 判定与证据。
pub fn parse_ai_audit_output(
    agent: &str,
    model: Option<String>,
    raw_output: &str,
    criteria: &[AcceptanceCriterion],
) -> AiAuditResult {
    let Some(json_str) = extract_json_object(raw_output) else {
        let fallback_items = criteria
            .iter()
            .map(|c| CriterionVerdict {
                criterion_id: c.id.clone(),
                criterion_text: c.text.clone(),
                verdict: "inconclusive".into(),
                evidence: "AI 审计输出非结构化 JSON，请人工复核原始输出".into(),
                suggestion: Some("可重新运行偏离检测或人工逐条核对 Diff".into()),
            })
            .collect();
        return AiAuditResult {
            agent: agent.to_string(),
            model,
            status: "failed".into(),
            summary: "AI 审计输出格式无法解析为结构化 JSON".into(),
            items: fallback_items,
            extra_scope_findings: vec![],
            error: Some(raw_output.trim().chars().take(400).collect()),
        };
    };

    let parsed: RawAiAudit = match serde_json::from_str(json_str) {
        Ok(p) => p,
        Err(e) => {
            let fallback_items = criteria
                .iter()
                .map(|c| CriterionVerdict {
                    criterion_id: c.id.clone(),
                    criterion_text: c.text.clone(),
                    verdict: "inconclusive".into(),
                    evidence: format!("AI 审计 JSON 解析失败：{e}"),
                    suggestion: Some("请重试 AI 审计或人工复核".into()),
                })
                .collect();
            return AiAuditResult {
                agent: agent.to_string(),
                model,
                status: "failed".into(),
                summary: "AI 审计 JSON 解析失败".into(),
                items: fallback_items,
                extra_scope_findings: vec![],
                error: Some(e.to_string()),
            };
        }
    };

    // 按原始验收标准顺序对齐，缺失项补为 inconclusive，避免静默漏检
    let mut reconciled = Vec::with_capacity(criteria.len().max(parsed.items.len()));
    let mut used_indices: HashSet<usize> = HashSet::new();

    for c in criteria {
        let found_idx = parsed
            .items
            .iter()
            .enumerate()
            .find(|(idx, it)| !used_indices.contains(idx) && it.criterion_id.trim().eq_ignore_ascii_case(&c.id))
            .or_else(|| {
                parsed.items.iter().enumerate().find(|(idx, it)| {
                    !used_indices.contains(idx)
                        && !it.criterion_text.trim().is_empty()
                        && (it.criterion_text.trim() == c.text.trim()
                            || it.criterion_text.contains(&c.text)
                            || c.text.contains(it.criterion_text.trim()))
                })
            })
            .map(|(idx, _)| idx);

        if let Some(idx) = found_idx {
            used_indices.insert(idx);
            let raw_item = &parsed.items[idx];
            let verdict = normalize_verdict(&raw_item.verdict).to_string();
            let evidence = if raw_item.evidence.trim().is_empty() {
                "AI 未附具体代码证据，请人工复核".to_string()
            } else {
                raw_item.evidence.trim().to_string()
            };
            let suggestion = raw_item
                .suggestion
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            reconciled.push(CriterionVerdict {
                criterion_id: c.id.clone(),
                criterion_text: c.text.clone(),
                verdict,
                evidence,
                suggestion,
            });
        } else {
            reconciled.push(CriterionVerdict {
                criterion_id: c.id.clone(),
                criterion_text: c.text.clone(),
                verdict: "inconclusive".into(),
                evidence: "AI 审计结果未覆盖该验收条目，请人工复核".into(),
                suggestion: Some("可重新运行偏离检测或在 Diff 面板逐行核查".into()),
            });
        }
    }

    // 若验收标准列表为空但 AI 仍返回了条目，保留 AI 条目
    if criteria.is_empty() {
        for (idx, raw_item) in parsed.items.iter().enumerate() {
            reconciled.push(CriterionVerdict {
                criterion_id: if raw_item.criterion_id.trim().is_empty() {
                    format!("AC-{}", idx + 1)
                } else {
                    raw_item.criterion_id.trim().to_string()
                },
                criterion_text: raw_item.criterion_text.trim().to_string(),
                verdict: normalize_verdict(&raw_item.verdict).to_string(),
                evidence: raw_item.evidence.trim().to_string(),
                suggestion: raw_item
                    .suggestion
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            });
        }
    }

    let summary = if parsed.summary.trim().is_empty() {
        let drifted = reconciled.iter().filter(|i| i.verdict == "drifted").count();
        let inc = reconciled.iter().filter(|i| i.verdict == "inconclusive").count();
        let ok = reconciled.iter().filter(|i| i.verdict == "compliant").count();
        format!("共审计 {} 条验收标准：符合 {ok}、偏离 {drifted}、无法判断 {inc}", reconciled.len())
    } else {
        parsed.summary.trim().to_string()
    };

    AiAuditResult {
        agent: agent.to_string(),
        model,
        status: "completed".into(),
        summary,
        items: reconciled,
        extra_scope_findings: parsed
            .extra_scope_findings
            .into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        error: None,
    }
}

/// 汇总确定性检查与 AI 审计结果，得出最终综合结论（`compliant` / `drifted` / `inconclusive`）。
pub fn compute_overall_status(
    spec: Option<&TaskRequirementSpec>,
    deterministic: &[DeterministicCheck],
    ai_audit: Option<&AiAuditResult>,
) -> &'static str {
    if deterministic.iter().any(|c| c.status == "drift") {
        return "drifted";
    }
    if let Some(ai) = ai_audit
        && ai.items.iter().any(|i| i.verdict == "drifted")
    {
        return "drifted";
    }
    let Some(spec) = spec else {
        return "inconclusive";
    };
    if !spec.acceptance_criteria.is_empty() {
        match ai_audit {
            Some(ai) if ai.status == "completed" => {
                if ai.items.iter().any(|i| i.verdict == "inconclusive") {
                    return "inconclusive";
                }
            }
            _ => return "inconclusive",
        }
    }
    if deterministic.iter().any(|c| c.status == "warn") {
        return "inconclusive";
    }
    "compliant"
}

// ------------------------------------------------------------------ 知识库演进记录 & 需求变更草稿

fn status_zh(s: &str) -> &'static str {
    match s {
        "compliant" | "pass" => "符合",
        "drifted" | "drift" => "偏离",
        "warn" => "需关注",
        "skipped" => "跳过",
        _ => "无法判断",
    }
}

fn trigger_zh(t: &str) -> &'static str {
    match t {
        "pre_commit" => "提交前检查",
        "pre_merge" => "合并前检查",
        _ => "手动偏离审计",
    }
}

fn action_zh(a: &str) -> &'static str {
    match a {
        "proceeded_with_ack" => "用户已确认偏离风险后继续",
        "change_flow_started" => "已发起需求变更流程更新基线",
        "blocked" => "策略阻断（未放行）",
        _ => "待处理",
    }
}

fn format_utc_ms(ms: i64) -> String {
    // 轻量格式化为 `YYYY-MM-DD HH:MM UTC`（零额外时间库依赖）
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02} {hour:02}:{min:02} UTC")
}

/// Howard Hinnant 算法：自 1970-01-01 的天数转公历 `(year, month, day)`。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m as u32, d as u32)
}

/// 将单份偏离检测报告渲染为 Markdown 节（带幂等边界注释，便于后续更新决策时原位刷新）。
pub fn render_report_evolution_section(
    task_title: &str,
    spec: Option<&TaskRequirementSpec>,
    report: &DriftReport,
) -> String {
    let start_mark = format!("<!-- devpulse-drift-report:{}:start -->", report.id);
    let end_mark = format!("<!-- devpulse-drift-report:{}:end -->", report.id);
    let clean_title = project::safe_title(task_title);
    let req_badge = report
        .requirement_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("未关联单号");

    let mut out = String::new();
    out.push_str(&start_mark);
    out.push('\n');
    out.push_str(&format!(
        "## [{}] {} · {}（{}）\n\n",
        status_zh(&report.overall_status),
        req_badge,
        clean_title,
        format_utc_ms(report.created_at)
    ));
    out.push_str(&format!(
        "- **触发时机**：{} · **策略**：{} · **处理动作**：{}\n",
        trigger_zh(&report.trigger),
        if report.enforcement_mode == "block" { "管理员强制阻断" } else { "提示确认（不静默放行）" },
        action_zh(&report.user_action)
    ));
    if let Some(ref br) = report.target_branch {
        out.push_str(&format!("- **分支**：`{br}`"));
        if let Some(ref head) = report.head_commit {
            let short: String = head.chars().take(8).collect();
            out.push_str(&format!(" · **提交**：`{short}`"));
        }
        out.push('\n');
    }
    if let Some(sp) = spec
        && let Some(ref doc) = sp.baseline_doc_path
    {
        let h = sp
            .baseline_hash
            .as_deref()
            .map(|x| x.chars().take(12).collect::<String>())
            .unwrap_or_else(|| "未锁定".into());
        out.push_str(&format!("- **基线文档**：`{doc}`（锁定哈希 `{h}`）\n"));
    }
    if let Some(ref note) = report.user_note {
        out.push_str(&format!("- **处理说明**：{}\n", project::safe_title(note)));
    }
    out.push_str(&format!("- **涉及改动文件数**：{}\n\n", report.changed_files.len()));

    out.push_str("### 确定性检查\n\n");
    out.push_str("| 检查项 | 结论 | 说明与证据 |\n| --- | --- | --- |\n");
    for chk in &report.deterministic_checks {
        let ev = if chk.evidence.is_empty() {
            chk.message.clone()
        } else {
            format!("{}（{}）", chk.message, chk.evidence.iter().take(4).cloned().collect::<Vec<_>>().join("；"))
        };
        let safe_ev = project::safe_title(&ev).replace('|', "\\|").replace('\n', " ");
        out.push_str(&format!("| {} | {} | {} |\n", chk.label, status_zh(&chk.status), safe_ev));
    }
    out.push('\n');

    if let Some(ref ai) = report.ai_audit {
        out.push_str(&format!(
            "### AI 只读 Diff 审计（{}{}）\n\n",
            ai.agent,
            ai.model.as_deref().map(|m| format!(" / {m}")).unwrap_or_default()
        ));
        out.push_str(&format!("> {}\n\n", project::safe_title(&ai.summary)));
        if !ai.items.is_empty() {
            out.push_str("| 编号 | 验收标准 | 判定 | 证据与建议 |\n| --- | --- | --- | --- |\n");
            for it in &ai.items {
                let text = project::safe_title(&it.criterion_text).replace('|', "\\|").replace('\n', " ");
                let mut detail = project::safe_title(&it.evidence);
                if let Some(ref sug) = it.suggestion {
                    detail.push_str("；建议：");
                    detail.push_str(&project::safe_title(sug));
                }
                let detail = detail.replace('|', "\\|").replace('\n', " ");
                out.push_str(&format!(
                    "| {} | {} | {} | {} |\n",
                    it.criterion_id,
                    text,
                    status_zh(&it.verdict),
                    detail
                ));
            }
            out.push('\n');
        }
        if !ai.extra_scope_findings.is_empty() {
            out.push_str("**额外改动提醒**：\n");
            for f in &ai.extra_scope_findings {
                out.push_str(&format!("- {}\n", project::safe_title(f)));
            }
            out.push('\n');
        }
    }

    out.push_str(&end_mark);
    out.push('\n');
    out
}

/// 将偏离检测报告幂等写入（或原位更新到）项目知识库演进记录 `docs/guides/evolution-drift.md`。
pub fn sync_report_to_kb_evolution(
    root: &Path,
    project_name: &str,
    task_title: &str,
    spec: Option<&TaskRequirementSpec>,
    report: &DriftReport,
) -> Result<String, String> {
    let kb_root = choose_evolution_kb_root(root);
    let rel_path = format!("{kb_root}/guides/{DRIFT_EVOLUTION_SLUG}.md");
    let section = render_report_evolution_section(task_title, spec, report);
    let start_mark = format!("<!-- devpulse-drift-report:{}:start -->", report.id);
    let end_mark = format!("<!-- devpulse-drift-report:{}:end -->", report.id);

    let existing_body = project::read_doc(root, &rel_path)
        .ok()
        .map(|raw| {
            let (_, body) = split_frontmatter(&raw);
            body.trim().to_string()
        })
        .unwrap_or_default();

    let header = format!(
        "# {project_name} 需求偏离检测演进记录\n\n> 本文件由 DevPulse 偏离检测自动维护，记录每次提交前/合并前/手动需求偏离审计的确定性证据、逐条验收标准判定及需求变更基线决策。"
    );

    let merged_body = if existing_body.is_empty() {
        format!("{header}\n\n{section}")
    } else if let Some(s_idx) = existing_body.find(&start_mark)
        && let Some(e_rel) = existing_body[s_idx..].find(&end_mark)
    {
        let e_idx = s_idx + e_rel + end_mark.len();
        let before = existing_body[..s_idx].trim_end();
        let after = existing_body[e_idx..].trim_start();
        if after.is_empty() {
            format!("{before}\n\n{section}")
        } else {
            format!("{before}\n\n{section}\n{after}\n")
        }
    } else if let Some(first_h2) = existing_body.find("\n<!-- devpulse-drift-report:")
        .or_else(|| existing_body.find("\n## "))
    {
        let before = existing_body[..first_h2].trim_end();
        let after = existing_body[first_h2..].trim_start();
        format!("{before}\n\n{section}\n{after}\n")
    } else {
        format!("{existing_body}\n\n{section}")
    };

    let tags = vec![
        "演进记录".to_string(),
        "偏离检测".to_string(),
        "需求基线".to_string(),
    ];
    knowledge::write_generated_doc(
        root,
        Some(&kb_root),
        "guides",
        DRIFT_EVOLUTION_SLUG,
        "guide",
        &format!("{project_name} 需求偏离检测演进记录"),
        &tags,
        &merged_body,
        true,
    )
}

fn choose_evolution_kb_root(root: &Path) -> String {
    let roots = project::discover_kb_roots(root);
    if let Some(r) = roots.iter().find(|r| r.scope.is_empty() && r.kind == "docs") {
        return r.path.clone();
    }
    if let Some(r) = roots.iter().find(|r| r.kind == "docs") {
        return r.path.clone();
    }
    "docs".to_string()
}

/// 偏离时生成需求变更流程草稿文档（写入 `docs/changes/cr-drift-<slug>.md`），供团队走需求变更流程更新基线。
pub fn write_change_flow_draft(
    root: &Path,
    project_name: &str,
    task_title: &str,
    spec: Option<&TaskRequirementSpec>,
    report: &DriftReport,
) -> Result<String, String> {
    let kb_root = choose_evolution_kb_root(root);
    let req_id = report
        .requirement_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("UNLINKED");
    let short_id: String = report.id.chars().filter(|c| c.is_ascii_alphanumeric()).take(8).collect();
    let slug = format!("cr-drift-{}-{}", req_id.to_lowercase(), short_id.to_lowercase());
    let title = format!("需求变更申请（偏离触发）：{} · {}", req_id, project::safe_title(task_title));

    let mut md = String::new();
    md.push_str(&format!("# {title}\n\n"));
    md.push_str(&format!("- **项目**：{project_name}\n"));
    md.push_str(&format!("- **关联需求单号**：`{req_id}`\n"));
    md.push_str(&format!("- **触发报告**：`{}`（{}）\n", report.id, format_utc_ms(report.created_at)));
    if let Some(sp) = spec
        && let Some(ref doc) = sp.baseline_doc_path
    {
        md.push_str(&format!("- **原基线文档**：`{doc}`\n"));
        if let Some(ref h) = sp.baseline_hash {
            md.push_str(&format!("- **原锁定基线哈希**：`{}`\n", &h[..h.len().min(12)]));
        }
    }
    md.push_str("\n## 1. 检出的偏离项与证据\n\n");
    for chk in report.deterministic_checks.iter().filter(|c| c.status == "drift" || c.status == "warn") {
        md.push_str(&format!("- **{} [{}]**：{}\n", chk.label, status_zh(&chk.status), chk.message));
        for ev in &chk.evidence {
            md.push_str(&format!("  - {}\n", project::safe_title(ev)));
        }
    }
    if let Some(ref ai) = report.ai_audit {
        for it in ai.items.iter().filter(|i| i.verdict != "compliant") {
            md.push_str(&format!(
                "- **{} [{}]**：{}\n  - 证据：{}\n",
                it.criterion_id,
                status_zh(&it.verdict),
                project::safe_title(&it.criterion_text),
                project::safe_title(&it.evidence)
            ));
            if let Some(ref sug) = it.suggestion {
                md.push_str(&format!("  - 建议：{}\n", project::safe_title(sug)));
            }
        }
    }

    md.push_str("\n## 2. 需求基线变更方案（待填写）\n\n");
    md.push_str("- [ ] 变更原因：\n");
    md.push_str("- [ ] 调整后的验收标准：\n");
    md.push_str("- [ ] 调整后的允许改动路径：\n");
    md.push_str("- [ ] 评审确认人：\n\n");
    md.push_str("## 3. 更新基线后续步骤\n\n");
    md.push_str("1. 经产品/负责人确认后，原位修订关联需求基线文档并提交。\n");
    md.push_str("2. 回到 DevPulse 任务顶部点击「刷新基线哈希」重新锁定最新基线。\n");
    md.push_str("3. 重新运行偏离检测确认全部通过后再提交或合并。\n");

    let tags = vec![
        "需求变更".to_string(),
        "偏离检测".to_string(),
        "基线更新".to_string(),
    ];
    knowledge::write_generated_doc(
        root,
        Some(&kb_root),
        "changes",
        &slug,
        "decision",
        &title,
        &tags,
        &md,
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_core::ids::{new_id, now_ms};

    fn make_spec() -> TaskRequirementSpec {
        TaskRequirementSpec {
            task_id: "task-1".into(),
            source: "breakdown".into(),
            requirement_id: "REQ-204".into(),
            requirement_title: "支付订单导出".into(),
            requirement_summary: "支持按时间段导出 CSV".into(),
            baseline_doc_path: Some("docs/requirements/req-204.md".into()),
            baseline_hash: None,
            baseline_snapshot: None,
            feishu_item_id: None,
            acceptance_criteria: vec![
                AcceptanceCriterion { id: "AC-1".into(), text: "支持按开始与结束日期筛选".into(), required: true },
                AcceptanceCriterion { id: "AC-2".into(), text: "导出文件包含订单号与实付金额".into(), required: true },
            ],
            allowed_paths: vec!["crates/devpulse-runner/".into(), "apps/desktop/src/**/*.tsx".into()],
            forbidden_paths: vec!["crates/devpulse-hub/".into()],
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn parses_single_and_multi_section_requirement_breakdown_docs() {
        let multi = r#"# 需求拆解

## REQ-101 导出权限校验
校验当前用户角色后再允许导出。

### 验收标准
- [ ] 非管理员调用返回 403
- [ ] 记录审计日志

### 允许路径
- `crates/devpulse-hub/`
- `apps/desktop/src/pages/TeamPage.tsx`

## CR-02 导出支持进度提示
导出耗时较长时显示进度条。

### 验收标准
1. 展示已导出条数
2. 支持随时取消
"#;
        let items = parse_requirements_from_markdown("docs/requirements/sprint-12.md", multi);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].requirement_id, "REQ-101");
        assert_eq!(items[0].acceptance_criteria.len(), 2);
        assert_eq!(items[0].acceptance_criteria[0].id, "AC-1");
        assert_eq!(items[0].allowed_paths, vec!["crates/devpulse-hub/", "apps/desktop/src/pages/TeamPage.tsx"]);
        assert_eq!(items[1].requirement_id, "CR-02");
        assert_eq!(items[1].acceptance_criteria.len(), 2);
        assert!(items[0].baseline_hash.as_deref().is_some_and(|h| h.len() == 64));
    }

    #[test]
    fn path_matching_supports_prefixes_and_globs() {
        assert!(path_matches_rule("crates/devpulse-runner/src/drift.rs", "crates/devpulse-runner/"));
        assert!(path_matches_rule("crates/devpulse-runner/src/drift.rs", "crates/devpulse-runner"));
        assert!(!path_matches_rule("crates/devpulse-runner-extra/src/lib.rs", "crates/devpulse-runner"));
        assert!(path_matches_rule("apps/desktop/src/pages/TaskPage.tsx", "apps/desktop/src/**/*.tsx"));
        assert!(!path_matches_rule("apps/desktop/src/styles.css", "apps/desktop/src/**/*.tsx"));
        assert!(path_matches_rule("docs/a.md", "docs/*.md"));
        assert!(!path_matches_rule("docs/sub/a.md", "docs/*.md"));
    }

    #[test]
    fn deterministic_checks_catch_missing_id_path_violation_and_baseline_change() {
        let dir = std::env::temp_dir().join(format!("dp-drift-det-{}", new_id()));
        std::fs::create_dir_all(dir.join("docs/requirements")).unwrap();
        let doc = dir.join("docs/requirements/req-204.md");
        std::fs::write(&doc, "# REQ-204 支付订单导出\n初始基线\n").unwrap();
        let (h1, _) = compute_doc_hash(&dir, "docs/requirements/req-204.md").unwrap();

        let mut spec = make_spec();
        spec.baseline_hash = Some(h1.clone());

        // 1. 全部符合场景
        let ok_checks = run_deterministic_checks(&DeterministicInput {
            repo_root: Some(&dir),
            work_cwd: Some(&dir),
            trigger: "pre_commit",
            commit_message: Some("feat(order): 实现支付订单导出 (REQ-204)"),
            branch: Some("devpulse/req-204"),
            changed_files: &[
                "crates/devpulse-runner/src/drift.rs".into(),
                "apps/desktop/src/pages/TaskPage.tsx".into(),
            ],
            commit_subjects: &[],
            spec: Some(&spec),
            current_feishu_revision: None,
        });
        assert!(ok_checks.iter().all(|c| c.status == "pass"), "{ok_checks:?}");

        // 2. 改写基线文档 + 提交缺少单号 + 路径越界 + 触碰禁止路径
        std::fs::write(&doc, "# REQ-204 支付订单导出\n产品新增导出上限 5000 条\n").unwrap();
        let bad_checks = run_deterministic_checks(&DeterministicInput {
            repo_root: Some(&dir),
            work_cwd: Some(&dir),
            trigger: "pre_commit",
            commit_message: Some("feat(order): 临时提交"),
            branch: Some("devpulse/req-204"),
            changed_files: &[
                "crates/devpulse-hub/src/main.rs".into(),
                "apps/desktop/src/styles.css".into(),
            ],
            commit_subjects: &[],
            spec: Some(&spec),
            current_feishu_revision: None,
        });
        assert_eq!(bad_checks[0].rule, "requirement_id");
        assert_eq!(bad_checks[0].status, "drift");
        assert_eq!(bad_checks[1].rule, "path_scope");
        assert_eq!(bad_checks[1].status, "drift");
        assert!(bad_checks[1].evidence.iter().any(|e| e.contains("禁止路径")));
        assert!(bad_checks[1].evidence.iter().any(|e| e.contains("越出允许范围")));
        assert_eq!(bad_checks[2].rule, "baseline_hash");
        assert_eq!(bad_checks[2].status, "drift");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_ai_audit_json_with_fences_and_fills_missing_criteria() {
        let spec = make_spec();
        let raw = r#"
这是审计结果：
```json
{
  "overall": "drifted",
  "summary": "AC-1 符合，AC-2 缺失",
  "items": [
    {
      "criterion_id": "AC-1",
      "criterion_text": "支持按开始与结束日期筛选",
      "verdict": "符合",
      "evidence": "crates/devpulse-runner/src/drift.rs 新增 start/end 过滤参数",
      "suggestion": ""
    }
  ],
  "extra_scope_findings": ["额外修改了导航样式"]
}
```
"#;
        let parsed = parse_ai_audit_output("codex", Some("gpt-5".into()), raw, &spec.acceptance_criteria);
        assert_eq!(parsed.status, "completed");
        assert_eq!(parsed.items.len(), 2);
        assert_eq!(parsed.items[0].verdict, "compliant");
        // 未覆盖的 AC-2 必须补全为 inconclusive，不可静默放行
        assert_eq!(parsed.items[1].criterion_id, "AC-2");
        assert_eq!(parsed.items[1].verdict, "inconclusive");
        assert_eq!(parsed.extra_scope_findings, vec!["额外修改了导航样式"]);

        let overall = compute_overall_status(Some(&spec), &[], Some(&parsed));
        assert_eq!(overall, "inconclusive");
    }

    #[test]
    fn syncs_report_idempotently_to_kb_evolution_and_writes_change_draft() {
        let dir = std::env::temp_dir().join(format!("dp-drift-kb-{}", new_id()));
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        let spec = make_spec();
        let now = now_ms();
        let mut rep = DriftReport {
            id: new_id(),
            task_id: "task-1".into(),
            project_id: Some("proj-1".into()),
            trigger: "pre_merge".into(),
            requirement_id: Some("REQ-204".into()),
            requirement_title: Some("支付订单导出".into()),
            target_branch: Some("v2-rust".into()),
            base_commit: Some("aaaa1111".into()),
            head_commit: Some("bbbb2222".into()),
            changed_files: vec!["crates/devpulse-runner/src/drift.rs".into()],
            deterministic_checks: vec![DeterministicCheck {
                rule: "baseline_hash".into(),
                label: "基线哈希变化检查".into(),
                status: "drift".into(),
                message: "基线已变".into(),
                evidence: vec!["docs/requirements/req-204.md".into()],
            }],
            ai_audit: Some(AiAuditResult {
                agent: "codex".into(),
                model: None,
                status: "completed".into(),
                summary: "存在 1 处偏离".into(),
                items: vec![CriterionVerdict {
                    criterion_id: "AC-1".into(),
                    criterion_text: "支持按开始与结束日期筛选".into(),
                    verdict: "drifted".into(),
                    evidence: "仅实现了开始日期".into(),
                    suggestion: Some("补齐结束日期参数".into()),
                }],
                extra_scope_findings: vec![],
                error: None,
            }),
            overall_status: "drifted".into(),
            enforcement_mode: "warn_confirm".into(),
            user_action: "pending".into(),
            user_note: None,
            kb_doc_path: None,
            created_at: now,
            updated_at: now,
        };

        let p1 = sync_report_to_kb_evolution(&dir, "测试项目", "导出任务", Some(&spec), &rep).unwrap();
        assert_eq!(p1, "docs/guides/evolution-drift.md");
        let text1 = std::fs::read_to_string(dir.join(&p1)).unwrap();
        assert!(text1.contains("REQ-204") && text1.contains("待处理"));

        // 更新用户决定后再次同步，应原位更新而不重复追加
        rep.user_action = "proceeded_with_ack".into();
        rep.user_note = Some("已沟通产品，下期补结束日期".into());
        let p2 = sync_report_to_kb_evolution(&dir, "测试项目", "导出任务", Some(&spec), &rep).unwrap();
        assert_eq!(p2, p1);
        let text2 = std::fs::read_to_string(dir.join(&p2)).unwrap();
        assert_eq!(text2.matches(&format!("<!-- devpulse-drift-report:{}:start -->", rep.id)).count(), 1);
        assert!(text2.contains("用户已确认偏离风险后继续"));
        assert!(text2.contains("已沟通产品，下期补结束日期"));

        // 生成需求变更草稿
        let cr_path = write_change_flow_draft(&dir, "测试项目", "导出任务", Some(&spec), &rep).unwrap();
        assert!(cr_path.starts_with("docs/changes/cr-drift-req-204-"));
        let cr_text = std::fs::read_to_string(dir.join(&cr_path)).unwrap();
        assert!(cr_text.contains("需求变更申请") && cr_text.contains("AC-1"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
