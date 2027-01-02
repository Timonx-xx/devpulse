//! 知识库健康度：只统计文档自身（分类、保鲜、模块覆盖、引用、篇幅），不涉及任何成员维度。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

use crate::history::HistoryEnd;
use crate::knowledge::{self, DEFAULT_L2_READ_MAX_TOKENS, Entry, KbOverlay, POLICY_DEMOTED, POLICY_PRIORITY, POLICY_SEARCH_ONLY};
use crate::project;

#[derive(Debug, Clone, Serialize)]
pub struct CategoryStat {
    pub category: String,
    pub count: usize,
    pub stale: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModuleStat {
    pub name: String,
    pub paths: Vec<String>,
    /// 位于模块目录内，或关联代码落在模块内的文档数（不含变更流水与历史快照）
    pub docs: usize,
    pub stale: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocRef {
    pub path: String,
    pub title: String,
    pub category: String,
    /// 正文被派活附带或被 Agent 展开阅读的回合数（本机记录）
    pub uses: usize,
    /// 链接到它的其他文档数
    pub links: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct LongDoc {
    pub path: String,
    pub title: String,
    /// 超出收录上限的文件没有解析，为 0
    pub tokens: usize,
    pub limit: usize,
    pub bytes: u64,
    /// `budget`（必读文档超出派活预算）/ `read`（单次阅读放不下）/ `skipped`（文件过大，未收录）
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct IndexabilityIssue {
    pub path: String,
    pub title: String,
    /// `generic_title`（标题过于笼统）| `duplicate_title`（标题重复）| `missing_headings`（超长无二级标题）
    pub reason: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct KbHealth {
    /// 文档总数，不含 Apifox 接口条目
    pub total: usize,
    pub api_entries: usize,
    pub categories: Vec<CategoryStat>,
    pub fresh: usize,
    pub stale: usize,
    pub unlinked: usize,
    pub unknown: usize,
    /// 免仓库项目没有本机代码，无法统计，为空
    pub modules: Option<Vec<ModuleStat>>,
    /// 按引用次数降序，仅含被引用过的文档
    pub refs: Vec<DocRef>,
    pub unreferenced: usize,
    pub long_docs: Vec<LongDoc>,
    /// Skills 静态标题目录可索引性体检（标题笼统、重复标题、超长无二级标题）
    #[serde(default)]
    pub indexability_issues: Vec<IndexabilityIssue>,
}

static MD_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\]\(\s*<?([^)>#\n]+?\.md)[)>#\s]|`([^`\s]+\.md)`|\[\[([^\]|#\n]+)").unwrap());

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// 以 `base` 目录解析相对路径；越出仓库返回 `None`。
fn join_rel(base: &str, rel: &str) -> Option<String> {
    let mut segs: Vec<&str> = base.split('/').filter(|s| !s.is_empty()).collect();
    for s in rel.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                segs.pop()?;
            }
            s => segs.push(s),
        }
    }
    Some(segs.join("/"))
}

/// 正文链接到的其他文档（去重，不含自身）。
fn linked_docs<'a>(e: &Entry, paths: &HashSet<&'a str>) -> BTreeSet<&'a str> {
    let dir = e.path.rsplit_once('/').map_or("", |(d, _)| d);
    let mut out = BTreeSet::new();
    for c in MD_LINK.captures_iter(&e.body) {
        let Some(m) = c.get(1).or_else(|| c.get(2)).or_else(|| c.get(3)) else { continue };
        let mut raw = percent_decode(m.as_str().trim()).replace('\\', "/");
        if raw.contains("://") {
            continue;
        }
        if !raw.to_ascii_lowercase().ends_with(".md") {
            raw.push_str(".md");
        }
        let bases = if raw.starts_with('/') { vec![""] } else { vec![dir, "", e.scope.as_str(), e.root.as_str()] };
        let hit = bases.into_iter().filter_map(|b| join_rel(b, &raw)).find_map(|p| paths.get(p.as_str()).copied());
        if let Some(p) = hit.filter(|p| *p != e.path) {
            out.insert(p);
        }
    }
    out
}

fn within(path: &str, dir: &str) -> bool {
    dir == "." || path == dir || path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

/// 文档是否描述了该模块：放在模块目录里，或关联代码与模块有交集。
fn covers_module(e: &Entry, module: &str) -> bool {
    if module == "." {
        return true;
    }
    if matches!(e.source_kind.as_str(), "docs" | "ai") && within(&e.path, module) {
        return true;
    }
    e.covers.iter().any(|c| {
        // 通配路径取通配符之前的完整目录段
        let lit = match c.find(['*', '?', '[']) {
            Some(i) => c[..i].rsplit_once('/').map_or("", |(d, _)| d),
            None => c.as_str(),
        };
        let lit = lit.trim_start_matches("./").trim_end_matches('/');
        !lit.is_empty() && (within(lit, module) || within(module, lit))
    })
}

/// 汇总健康度。`ends` 为项目模块（端映射或自动探测），`uses` 为文档路径 → 派活引用回合数，
/// `must_read_limit` 为必读文档的派活 token 预算。
pub fn compute(
    local_root: Option<&Path>,
    overlays: &[KbOverlay],
    ends: Option<&[HistoryEnd]>,
    uses: &HashMap<String, usize>,
    must_read_limit: usize,
) -> KbHealth {
    let all = knowledge::list_with_overlays(local_root, overlays);
    compute_from_entries(local_root, &all, None, ends, uses, must_read_limit)
}

/// 基于已加载/缓存的知识库条目直接统计健康度，避免大项目重复读盘与重复执行 git 保鲜检查。
pub fn compute_from_entries(
    local_root: Option<&Path>,
    all: &[Entry],
    docs_files: Option<&[String]>,
    ends: Option<&[HistoryEnd]>,
    uses: &HashMap<String, usize>,
    must_read_limit: usize,
) -> KbHealth {
    let (apis, docs): (Vec<&Entry>, Vec<&Entry>) = all.iter().partition(|e| e.source_kind == "apifox");
    let is_stale = |e: &&&Entry| e.freshness.state == "stale";
    let state = |s: &str| docs.iter().filter(|e| e.freshness.state == s).count();
    let archival = |e: &Entry| e.policy == POLICY_DEMOTED || e.policy == POLICY_SEARCH_ONLY;

    let categories = ["rule", "sop", "contract", "guide", "pitfall", "decision", "architecture"]
        .into_iter()
        .map(|c| {
            let of = || docs.iter().filter(move |e| e.category == c);
            CategoryStat { category: c.into(), count: of().count(), stale: of().filter(is_stale).count() }
        })
        .collect();

    let modules = ends.map(|ends| {
        ends.iter()
            .map(|end| {
                let of = || docs.iter().filter(|e| !archival(e) && end.paths.iter().any(|p| covers_module(e, p)));
                ModuleStat { name: end.name.clone(), paths: end.paths.clone(), docs: of().count(), stale: of().filter(is_stale).count() }
            })
            .collect()
    });

    let paths: HashSet<&str> = docs.iter().map(|e| e.path.as_str()).collect();
    let mut links: HashMap<&str, usize> = HashMap::new();
    for e in &docs {
        for p in linked_docs(e, &paths) {
            *links.entry(p).or_default() += 1;
        }
    }
    let mut refs: Vec<DocRef> = docs
        .iter()
        .map(|e| DocRef {
            path: e.path.clone(),
            title: e.title.clone(),
            category: e.category.clone(),
            uses: uses.get(&e.path).copied().unwrap_or(0),
            links: links.get(e.path.as_str()).copied().unwrap_or(0),
        })
        .filter(|r| r.uses + r.links > 0)
        .collect();
    refs.sort_by(|a, b| (b.uses + b.links).cmp(&(a.uses + a.links)).then(b.uses.cmp(&a.uses)).then_with(|| a.path.cmp(&b.path)));

    let mut long_docs: Vec<LongDoc> = docs
        .iter()
        .filter(|e| !archival(e))
        .filter_map(|e| {
            let tokens = knowledge::estimate_tokens(&e.body);
            let (limit, reason) = if e.policy == POLICY_PRIORITY { (must_read_limit, "budget") } else { (DEFAULT_L2_READ_MAX_TOKENS, "read") };
            (tokens > limit).then(|| LongDoc {
                path: e.path.clone(),
                title: e.title.clone(),
                tokens,
                limit,
                bytes: e.body.len() as u64,
                reason: reason.into(),
            })
        })
        .collect();
    if let Some(root) = local_root {
        let owned_files;
        let files: &[String] = match docs_files {
            Some(f) => f,
            None => {
                owned_files = project::docs_state(root).files;
                &owned_files
            }
        };
        for rel in files {
            if rel.starts_with('@') {
                continue;
            }
            if let Some(bytes) = root.join(rel).metadata().ok().map(|m| m.len()).filter(|n| *n > knowledge::MAX_FILE) {
                let title = rel.rsplit('/').next().unwrap_or(rel).to_string();
                long_docs.push(LongDoc { path: rel.clone(), title, tokens: 0, limit: 0, bytes, reason: "skipped".into() });
            }
        }
    }
    long_docs.sort_by(|a, b| (b.reason == "skipped").cmp(&(a.reason == "skipped")).then(b.bytes.cmp(&a.bytes)));

    // 可索引性体检（仅检查活跃文档，不含变更流水与历史快照）：帮助 Agent 仅靠静态标题准确选读
    let active_docs: Vec<&&Entry> = docs.iter().filter(|e| !archival(e)).collect();
    let mut title_counts: HashMap<String, usize> = HashMap::new();
    for e in &active_docs {
        let key = e.title.trim().to_lowercase();
        if !key.is_empty() {
            *title_counts.entry(key).or_default() += 1;
        }
    }
    let mut indexability_issues: Vec<IndexabilityIssue> = Vec::new();
    for e in &active_docs {
        let trimmed_title = e.title.trim();
        let low = trimmed_title.to_lowercase();
        let is_generic = matches!(
            low.as_str(),
            "readme"
                | "index"
                | "doc"
                | "docs"
                | "note"
                | "notes"
                | "draft"
                | "todo"
                | "untitled"
                | "文档"
                | "说明"
                | "笔记"
                | "草稿"
                | "未命名"
                | "目录"
                | "记录"
        ) || (trimmed_title.chars().count() <= 2 && e.description.trim().is_empty());
        if is_generic {
            indexability_issues.push(IndexabilityIssue {
                path: e.path.clone(),
                title: e.title.clone(),
                reason: "generic_title".into(),
                detail: "标题过于笼统，建议改为具体业务主题或在文件头补充 description".into(),
            });
        } else if title_counts.get(&low).copied().unwrap_or(0) > 1 {
            indexability_issues.push(IndexabilityIssue {
                path: e.path.clone(),
                title: e.title.clone(),
                reason: "duplicate_title".into(),
                detail: "与仓库内其他文档标题重复，容易让 Agent 选读混淆".into(),
            });
        }
        let tokens = knowledge::estimate_tokens(&e.body);
        let has_h2 = e.body.lines().any(|l| l.trim_start().starts_with("## "));
        if tokens > 1200 && !has_h2 {
            indexability_issues.push(IndexabilityIssue {
                path: e.path.clone(),
                title: e.title.clone(),
                reason: "missing_headings".into(),
                detail: format!("篇幅约 {tokens} token 且缺少 ## 二级标题，不利于分段选读"),
            });
        }
    }
    indexability_issues.sort_by(|a, b| a.reason.cmp(&b.reason).then_with(|| a.path.cmp(&b.path)));

    KbHealth {
        total: docs.len(),
        api_entries: apis.len(),
        categories,
        fresh: state("fresh"),
        stale: state("stale"),
        unlinked: state("unlinked"),
        unknown: state("unknown"),
        modules,
        unreferenced: docs.len() - refs.len(),
        refs,
        long_docs,
        indexability_issues,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{git, history};

    #[test]
    fn health_counts_modules_refs_and_long_docs() {
        let root = std::env::temp_dir().join(format!("dp-kbh-{}", devpulse_core::ids::new_id()));
        let put = |rel: &str, text: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        let commit = || {
            git::run(&root, &["add", "-A"]).unwrap();
            git::run(&root, &["-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "feat: x"]).unwrap();
        };
        for m in ["api", "web", "worker", "api-gateway"] {
            put(&format!("apps/{m}/package.json"), "{}");
            put(&format!("apps/{m}/src/a.ts"), "1");
        }
        put("docs/overview.md", "# 概览\n见 [接口](contracts/pay.md#x)、[接口](./contracts/pay.md) 与 `docs/guide/长 文.md`、[长文](guide/%E9%95%BF.md)\n");
        put("docs/contracts/pay.md", "---\ncovers: [\"apps/api/src/*.ts\"]\n---\n# 支付\n[自己](pay.md) [外部](https://x.y/overview.md) [概览](../overview.md)\n");
        put("docs/guide/长.md", &format!("# 长文\n{}", "字".repeat(4000)));
        put("docs/CHANGELOG.md", &format!("# 变更\n`apps/worker/src/a.ts`\n{}", "字".repeat(9000)));
        put("docs/huge.md", &"x".repeat(knowledge::MAX_FILE as usize + 1));
        put("apps/web/.ai/AGENT_RULES.md", "# 前端规范\n正文\n");
        git::run(&root, &["init", "-q", "-b", "main"]).unwrap();
        commit();
        put("apps/api/src/a.ts", "2");
        commit();

        let uses = HashMap::from([("docs/overview.md".to_string(), 3), ("docs/已删除.md".to_string(), 9)]);
        let ends = history::detect_ends(&root);
        let h = compute(Some(&root), &[], Some(&ends), &uses, 2500);

        assert_eq!((h.total, h.stale, h.api_entries), (5, 1, 0));
        assert_eq!(h.categories.iter().map(|c| c.count).sum::<usize>(), h.total);
        let docs_of = |p: &str| h.modules.as_ref().unwrap().iter().find(|m| m.paths == [p]).map(|m| (m.docs, m.stale)).unwrap();
        assert_eq!(docs_of("apps/api"), (1, 1));
        assert_eq!(docs_of("apps/web"), (1, 0));
        assert_eq!(docs_of("apps/worker"), (0, 0), "变更流水不算模块文档");
        assert_eq!(docs_of("apps/api-gateway"), (0, 0), "同前缀目录不算覆盖");
        let refs: Vec<_> = h.refs.iter().map(|r| (r.path.as_str(), r.uses, r.links)).collect();
        assert_eq!(refs, [("docs/overview.md", 3, 1), ("docs/contracts/pay.md", 0, 1), ("docs/guide/长.md", 0, 1)]);
        assert_eq!(h.unreferenced, 2);
        let long: Vec<_> = h.long_docs.iter().map(|l| (l.path.as_str(), l.reason.as_str())).collect();
        assert_eq!(long, [("docs/huge.md", "skipped"), ("docs/guide/长.md", "read")]);
        assert!(compute(None, &[], None, &uses, 2500).modules.is_none());
        let cached = knowledge::list_with_overlays(Some(&root), &[]);
        let h2 = compute_from_entries(Some(&root), &cached, None, Some(&ends), &uses, 2500);
        assert_eq!((h2.total, h2.stale, h2.fresh, h2.unreferenced, h2.long_docs.len()), (h.total, h.stale, h.fresh, h.unreferenced, h.long_docs.len()));

        // 可索引性体检：检测笼统标题、重复标题、超长无二级标题
        put("docs/notes.md", "# notes\n随便写点笔记\n");
        put("docs/dup1.md", "# 重复的架构文档\n正文 1\n");
        put("docs/dup2.md", "# 重复的架构文档\n正文 2\n");
        let h3 = compute(Some(&root), &[], Some(&ends), &uses, 2500);
        assert!(h3.indexability_issues.iter().any(|i| i.path == "docs/notes.md" && i.reason == "generic_title"));
        assert!(h3.indexability_issues.iter().any(|i| i.path == "docs/dup1.md" && i.reason == "duplicate_title"));
        assert!(h3.indexability_issues.iter().any(|i| i.path == "docs/dup2.md" && i.reason == "duplicate_title"));
        assert!(h3.indexability_issues.iter().any(|i| i.path == "docs/guide/长.md" && i.reason == "missing_headings"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
