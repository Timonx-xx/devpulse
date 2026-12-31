//! 项目知识库：自动发现项目内 `docs/` 与根/子项目 `.ai/` 的 Markdown，元数据写在文件头（front matter）。
//!
//! - 多目录发现：根 `docs/`、根 `.ai/` 与子项目 `<subproj>/.ai/`、`<subproj>/docs/`，即时扫描不建外置索引；
//! - 分层注入策略：
//!   - `priority`：`AGENT_RULES` / `sop` 派活必读，优先注入；
//!   - `normal`：决策 / 架构 / 故障复盘 / 接口 / 参考文档常规注入；
//!   - `demoted`：变更流水（`CHANGELOG.md`、`changes/`、`logs/`、`worklog/` 等）降权；
//!   - `search_only`：历史快照（`snapshots/`、`archive/`、`history/`、`prd-snapshots/` 等）只检索不注入；
//! - 保鲜：文档之后，其关联代码（`covers`，或正文里用反引号写出的文件路径）又有改动，即标为“需复核”。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::UNIX_EPOCH;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::git;
use crate::project::{self, KbRoot};

/// 注入块的起始标记；引擎回显用户消息时据此剔除，不在会话里重复展示。
/// 随用户消息注入的项目静态必读前缀标签（跨同项目任务稳定复用，落库 userMessage 时自动滤除）。
pub const STATIC_PREFIX_TAG: &str = "<devpulse-kb-project-prefix>";
pub const INJECT_TAG: &str = "<devpulse-knowledge>";
pub(crate) const MAX_FILE: u64 = 512 * 1024;
const EXCERPT: usize = 1600;

pub const POLICY_PRIORITY: &str = "priority";
pub const POLICY_NORMAL: &str = "normal";
pub const POLICY_DEMOTED: &str = "demoted";
pub const POLICY_SEARCH_ONLY: &str = "search_only";
const QA_EXCERPT: usize = 2000;
/// 独立 `kb_qa` 面板附文预算（INJ-04）：Tier-A 默认 4,500 字（约 3,000 tok），Tier-B/C 放宽至 7,500 字（约 5,000 tok）。
pub const QA_TOTAL_BUDGET: usize = 4_500;
pub const QA_TOTAL_BUDGET_GUIDED: usize = 7_500;
pub const QA_CATALOG_LIMIT: usize = 15;
pub const QA_AUTO_ATTACH_LIMIT: usize = 3;
const QA_MANUAL_LIMIT: usize = 20;

type Res<T> = std::result::Result<T, String>;

#[derive(Debug, Clone, Default, Serialize)]
pub struct Freshness {
    /// `fresh` / `stale` / `unlinked`（没有关联代码）/ `unknown`（无法比对）
    pub state: String,
    /// 文档之后有改动的关联文件（最多 20 个）
    pub changed: Vec<String>,
}

/// 接口条目的结构化信息，供列表与详情直接展示。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ApiInfo {
    /// 大写 HTTP 方法
    pub method: String,
    pub path: String,
    /// 接口名称；导出数据里没有时为空
    pub name: String,
    /// 所属模块：优先取 Apifox 目录/标签，缺失时按路径前缀推断（以 `/` 开头）
    pub module: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    /// 相对仓库根的路径（如 `docs/overview.md`、`.ai/AGENT_RULES.md`、`apps/web/.ai/sop/release.md`）
    pub path: String,
    /// 所属知识库根目录（如 `docs`、`.ai`、`apps/web/.ai`）
    pub root: String,
    /// 来源类型：`docs` 或 `ai`
    pub source_kind: String,
    /// 归属作用域：根目录为空，子项目为其相对路径（如 `apps/web`）
    pub scope: String,
    pub title: String,
    /// rule / sop / decision / architecture / pitfall / contract / guide
    pub category: String,
    /// `priority`（高权重注入）/ `normal`（常规）/ `demoted`（变更流水降权）/ `search_only`（历史快照只检索）
    pub policy: String,
    /// 派活权重系数
    pub weight: f32,
    pub tags: Vec<String>,
    pub covers: Vec<String>,
    /// covers 由正文推断而来（文件头未声明）
    pub inferred: bool,
    pub summary: String,
    pub updated_at: i64,
    pub verified: Option<String>,
    pub freshness: Freshness,
    /// 仅 Apifox 导入的接口条目有值
    pub api: Option<ApiInfo>,
    /// 文件头所占行数，供全文检索直接换算行号而无需二次读盘。
    #[serde(skip)]
    head_lines: usize,
    #[serde(skip)]
    pub(crate) body: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub path: String,
    /// 命中行（1 起，相对整个文件）；仅标题或标签命中时为空
    pub line: Option<usize>,
    pub snippet: String,
    pub title: String,
    /// 与 `Entry::category` 一致，供全局搜索把规范与 SOP 排在前面
    pub category: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct QaCitation {
    pub path: String,
    pub title: String,
    pub category: String,
    pub policy: String,
    pub stale: bool,
    /// `focus`（当前阅读）/ `search`（检索命中）/ `relevant`（相关匹配）/ `overview`（项目概览）
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct QaContext {
    pub total_entries: usize,
    pub citations: Vec<QaCitation>,
    pub context_markdown: String,
}

// ---------------------------------------------------------------- 文件头与分层判定

/// 拆出文件头与正文，并返回文件头占用的行数（无有效文件头时为 0）。
fn split_with_lines(text: &str) -> (Vec<&str>, &str, usize) {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut pos = 0;
    let mut head = Vec::new();
    for (i, raw) in text.split_inclusive('\n').enumerate() {
        pos += raw.len();
        let line = raw.trim_end_matches(['\n', '\r']);
        if i == 0 {
            if line != "---" {
                return (Vec::new(), text, 0);
            }
        } else if line == "---" {
            return if head.iter().any(|l: &&str| l.contains(':')) {
                (head, &text[pos..], i + 1)
            } else {
                (Vec::new(), text, 0)
            };
        } else if i > 80 {
            break;
        } else {
            head.push(line);
        }
    }
    (Vec::new(), text, 0)
}

#[cfg(test)]
fn split(text: &str) -> (Vec<&str>, &str) {
    let (h, b, _) = split_with_lines(text);
    (h, b)
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches(['"', '\'']).trim().to_string()
}

/// 读取一个键：支持 `k: v`、`k: [a, b]` 与逐行 `- a`。
fn field(head: &[&str], key: &str) -> Vec<String> {
    let Some(i) = head.iter().position(|l| l.split_once(':').is_some_and(|(k, _)| k == key)) else { return Vec::new() };
    let v = head[i].split_once(':').map_or("", |x| x.1).trim();
    let list: Vec<String> = if v.is_empty() {
        head[i + 1..].iter().map_while(|l| l.trim().strip_prefix("- ")).map(unquote).collect()
    } else if let Some(inner) = v.strip_prefix('[').and_then(|x| x.strip_suffix(']')) {
        inner.split(',').map(unquote).collect()
    } else {
        vec![unquote(v)]
    };
    list.into_iter().filter(|s| !s.is_empty()).collect()
}

fn is_agent_rules_path(rel_in_root_low: &str, file_name_low: &str, source_kind: &str) -> bool {
    let by_name = file_name_low == "agent_rules.md"
        || file_name_low == "agent-rules.md"
        || file_name_low == "rules.md"
        || file_name_low == "agents.md"
        || file_name_low.starts_with("agent_rules-")
        || file_name_low.starts_with("agent_rules_")
        || file_name_low.starts_with("agent-rules-");
    let in_ai_rules_dir = source_kind == "ai"
        && rel_in_root_low
            .rsplit_once('/')
            .is_some_and(|(dirs, _)| dirs.split('/').any(|d| matches!(d, "rule" | "rules")));
    by_name || in_ai_rules_dir
}

fn is_sop_path(rel_in_root_low: &str, file_name_low: &str) -> bool {
    let in_sop_dir = rel_in_root_low
        .rsplit_once('/')
        .is_some_and(|(dirs, _)| dirs.split('/').any(|d| matches!(d, "sop" | "sops" | "runbook" | "runbooks" | "playbook" | "playbooks")));
    in_sop_dir || file_name_low == "sop.md" || file_name_low.starts_with("sop-") || file_name_low.starts_with("sop_")
}

/// 目录名 / 文件头里的分类写法 → 数据键；中文显示名（含旧称）同样可识别，未知返回 None（按参考文档处理）。
fn known_category(s: &str) -> Option<&'static str> {
    match s {
        "rule" | "rules" | "agent_rules" | "规范" | "规则" => Some("rule"),
        "sop" | "sops" | "runbook" | "playbook" | "流程" | "操作手册" | "操作规程" => Some("sop"),
        "decision" | "decisions" | "adr" | "决策" => Some("decision"),
        "architecture" | "arch" | "架构" => Some("architecture"),
        "pitfall" | "pitfalls" | "踩坑" | "故障复盘" => Some("pitfall"),
        "contract" | "contracts" | "api" | "接口" | "契约" => Some("contract"),
        _ => None,
    }
}

fn category_of(head: &[&str], rel_in_root: &str, source_kind: &str) -> &'static str {
    let named = field(head, "category").into_iter().next().unwrap_or_default().to_lowercase();
    let known = known_category;
    if let Some(c) = known(&named) {
        return c;
    }
    let rel_low = rel_in_root.to_lowercase();
    let file_low = rel_low.rsplit('/').next().unwrap_or(&rel_low);
    if is_agent_rules_path(&rel_low, file_low, source_kind) {
        return "rule";
    }
    if is_sop_path(&rel_low, file_low) {
        return "sop";
    }
    rel_low
        .rsplit_once('/')
        .and_then(|(dirs, _)| dirs.split('/').find_map(known))
        .unwrap_or("guide")
}

/// 根据文件头、目录与文件名判定派活注入策略与权重。
fn policy_and_weight(head: &[&str], rel_in_root: &str, source_kind: &str, category: &str) -> (&'static str, f32) {
    let first_low = |k: &str| field(head, k).into_iter().next().unwrap_or_default().to_lowercase();
    let inject_flag = first_low("inject");
    let search_only_flag = first_low("search_only");
    let explicit = first_low("policy");
    let tier = first_low("tier");
    let status = first_low("status");
    let prio = first_low("priority");

    if inject_flag == "false"
        || search_only_flag == "true"
        || explicit == POLICY_SEARCH_ONLY
        || tier == POLICY_SEARCH_ONLY
        || matches!(status.as_str(), "archived" | "deprecated" | "snapshot")
    {
        return (POLICY_SEARCH_ONLY, 0.0);
    }
    if explicit == POLICY_DEMOTED || tier == POLICY_DEMOTED || prio == "low" {
        return (POLICY_DEMOTED, 0.25);
    }
    if explicit == POLICY_PRIORITY || tier == POLICY_PRIORITY || prio == "high" {
        return (POLICY_PRIORITY, if category == "rule" { 2.6 } else { 2.1 });
    }

    let rel_low = rel_in_root.to_lowercase();
    let file_low = rel_low.rsplit('/').next().unwrap_or(&rel_low);
    let dirs: Vec<&str> = rel_low.rsplit_once('/').map_or_else(Vec::new, |(d, _)| d.split('/').collect());

    // 1. 历史快照：只检索不注入
    let snapshot_dir = dirs.iter().any(|d| {
        matches!(
            *d,
            "snapshot"
                | "snapshots"
                | "prd-snapshots"
                | "archive"
                | "archived"
                | "archives"
                | "history"
                | "historical"
                | "legacy"
                | "deprecated"
                | "old"
                | "历史快照"
                | "快照"
                | "归档"
        )
    });
    let snapshot_name = file_low.contains("snapshot")
        || file_low.contains("历史快照")
        || file_low.contains("archive")
        || file_low.contains("archived");
    if snapshot_dir || snapshot_name {
        return (POLICY_SEARCH_ONLY, 0.0);
    }

    // 2. 变更流水：降权
    let changelog_dir = dirs.iter().any(|d| {
        matches!(
            *d,
            "changes"
                | "changelog"
                | "changelogs"
                | "logs"
                | "journal"
                | "journals"
                | "daily"
                | "weekly"
                | "updates"
                | "release-notes"
                | "worklog"
                | "worklogs"
                | "变更流水"
                | "变更记录"
                | "流水"
                | "日志"
        )
    });
    let changelog_name = file_low == "changelog.md"
        || file_low.contains("changelog")
        || file_low.contains("change-log")
        || file_low.contains("change_log")
        || file_low.contains("worklog")
        || file_low.contains("release-notes")
        || file_low.contains("变更流水")
        || file_low.contains("变更记录")
        || file_low.contains("流水");
    if changelog_dir || changelog_name {
        return (POLICY_DEMOTED, 0.25);
    }

    // 3. AGENT_RULES / SOP：高权重派活注入
    if category == "rule" || is_agent_rules_path(&rel_low, file_low, source_kind) {
        return (POLICY_PRIORITY, if source_kind == "ai" { 2.6 } else { 2.3 });
    }
    if category == "sop" || is_sop_path(&rel_low, file_low) {
        return (POLICY_PRIORITY, if source_kind == "ai" { 2.1 } else { 1.9 });
    }

    // 4. 常规知识
    let w = if category == "guide" { 1.0 } else { 1.3 };
    (POLICY_NORMAL, w)
}

/// 清洗标签 / 路径：不允许会破坏文件头结构的字符。
fn clean(list: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in list {
        let s: String = s.chars().filter(|c| !c.is_control() && !matches!(c, '"' | '\'' | '[' | ']' | ',' | '\\')).collect();
        let s = s.trim().to_string();
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// 覆盖给定键，其余键与正文逐字保留。
fn with_fields(text: &str, fields: &[(&str, String)]) -> String {
    let (head, body, _) = split_with_lines(text);
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = Vec::new();
    let mut skipping = false;
    for l in head {
        let key = l.split_once(':').map(|(k, _)| k).filter(|k| !k.starts_with([' ', '-', '#']));
        if let Some(k) = key {
            skipping = fields.iter().any(|(f, _)| *f == k);
        }
        if !skipping {
            lines.push(l.to_string());
        }
    }
    lines.extend(fields.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k}: {v}")));
    format!("---{eol}{}{eol}---{eol}{}{body}", lines.join(eol), if body.starts_with(['\n', '\r']) { "" } else { eol })
}

fn flow_list(l: &[String]) -> String {
    if l.is_empty() { String::new() } else { format!("[{}]", l.iter().map(|s| format!("\"{s}\"")).collect::<Vec<_>>().join(", ")) }
}

// ---------------------------------------------------------------- 读取

static CODE_PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"`([\w.@-]+(?:/[\w.@-]+)+\.\w+)`").unwrap());

fn find_root_for<'a>(rel: &str, roots: &'a [KbRoot]) -> Option<&'a KbRoot> {
    roots
        .iter()
        .filter(|kr| rel.starts_with(&format!("{}/", kr.path)))
        .max_by_key(|kr| kr.path.len())
}

/// 从接口路径推断模块：取前两段静态路径（略过 `api`、`v1` 等前缀计数），不含末段动作名。
fn module_from_path(path: &str) -> String {
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let is_prefix = |s: &str| {
        s.eq_ignore_ascii_case("api")
            || s.strip_prefix(['v', 'V']).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    };
    let mut out: Vec<&str> = Vec::new();
    let mut named = 0;
    for (i, s) in segs.iter().enumerate() {
        if named == 2 || s.contains('{') || (named > 0 && i + 1 == segs.len()) {
            break;
        }
        named += usize::from(!is_prefix(s));
        out.push(s);
    }
    format!("/{}", out.join("/"))
}

/// 接口标题固定为「方法 路径 名称」；旧缓存没有 `api_module` 时按路径推断。
fn api_info(head: &[&str], title: &str) -> Option<ApiInfo> {
    let (method, rest) = title.split_once(' ')?;
    let (path, name) = rest.split_once(' ').unwrap_or((rest, ""));
    if !path.starts_with('/') || !method.bytes().all(|b| b.is_ascii_uppercase()) {
        return None;
    }
    Some(ApiInfo {
        method: method.into(),
        path: path.into(),
        name: name.trim().into(),
        module: field(head, "api_module").into_iter().next().unwrap_or_else(|| module_from_path(path)),
    })
}

fn parse(root: &Path, kr: &KbRoot, full_rel: String, text: &str, updated_at: i64) -> Entry {
    let rel_in_root = full_rel
        .strip_prefix(&format!("{}/", kr.path))
        .unwrap_or(&full_rel);
    let (head, body, head_lines) = split_with_lines(text);
    let title = body
        .lines()
        .find_map(|l| l.strip_prefix("# "))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| full_rel.rsplit('/').next().unwrap_or(&full_rel).trim_end_matches(".md").to_string());
    let summary = body
        .lines()
        .map(|l| l.trim_start_matches(['>', ' ']).trim())
        .find(|l| !l.is_empty() && !l.starts_with(['#', '|', '`', '-', '（', '<', '!']))
        .unwrap_or("")
        .chars()
        .take(120)
        .collect();
    let category = category_of(&head, rel_in_root, &kr.kind);
    let (policy, weight) = policy_and_weight(&head, rel_in_root, &kr.kind, category);

    let mut covers = clean(&field(&head, "covers"));
    let inferred = covers.is_empty();
    if inferred && policy != POLICY_DEMOTED && policy != POLICY_SEARCH_ONLY {
        for c in CODE_PATH.captures_iter(body) {
            let p = &c[1];
            let candidate = if !kr.scope.is_empty() && !root.join(p).is_file() && root.join(&kr.scope).join(p).is_file() {
                format!("{}/{p}", kr.scope)
            } else {
                p.to_string()
            };
            if covers.len() < 12
                && !candidate.contains("..")
                && !candidate.starts_with("docs/")
                && !candidate.starts_with(".ai/")
                && !covers.iter().any(|x| x == &candidate)
                && root.join(&candidate).is_file()
            {
                covers.push(candidate);
            }
        }
    }
    Entry {
        api: if kr.kind == "apifox" { api_info(&head, &title) } else { None },
        category: category.into(),
        policy: policy.into(),
        weight,
        root: kr.path.clone(),
        source_kind: kr.kind.clone(),
        scope: kr.scope.clone(),
        tags: clean(&field(&head, "tags")),
        verified: field(&head, "verified").into_iter().next(),
        inferred: inferred && !covers.is_empty(),
        path: full_rel,
        title,
        covers,
        summary,
        updated_at,
        freshness: Freshness::default(),
        head_lines,
        body: body.to_string(),
    }
}

fn mtime(p: &Path) -> Option<i64> {
    Some(p.metadata().ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis() as i64)
}

fn parse_local_files(root: &Path, roots: &[KbRoot], files: &[String]) -> Vec<Entry> {
    let parse_one = |rel: &String| -> Option<Entry> {
        let kr = find_root_for(rel, roots)?;
        let p = root.join(rel);
        if p.metadata().ok()?.len() > MAX_FILE {
            return None;
        }
        let bytes = std::fs::read(&p).ok()?;
        Some(parse(root, kr, rel.clone(), &String::from_utf8_lossy(&bytes), mtime(&p).unwrap_or(0)))
    };
    if files.len() <= 32 {
        return files.iter().filter_map(parse_one).collect();
    }
    let chunk = files.len().div_ceil(6).max(1);
    std::thread::scope(|s| {
        let handles: Vec<_> = files
            .chunks(chunk)
            .map(|part| s.spawn(move || part.iter().filter_map(parse_one).collect::<Vec<_>>()))
            .collect();
        let mut out = Vec::with_capacity(files.len());
        for h in handles {
            if let Ok(mut v) = h.join() {
                out.append(&mut v);
            }
        }
        out
    })
}

fn load_with_state(root: &Path) -> (project::DocsState, Vec<KbRoot>, Vec<Entry>) {
    let st = project::docs_state(root);
    let roots = st.kb_roots.clone();
    let mut entries = parse_local_files(root, &roots, &st.files);
    if let Some(snapshot) = crate::apifox::load(root) {
        let source = KbRoot { path: "@apifox".into(), kind: "apifox".into(), scope: String::new() };
        for (path, body) in snapshot.docs {
            entries.push(parse(root, &source, path, &body, snapshot.updated));
        }
    }
    (st, roots, entries)
}

fn load_with_roots(root: &Path) -> (Vec<KbRoot>, Vec<Entry>) {
    let (_, roots, entries) = load_with_state(root);
    (roots, entries)
}

fn load(root: &Path) -> Vec<Entry> {
    load_with_roots(root).1
}

/// 全部条目，含保鲜状态。
pub fn list(root: &Path) -> Vec<Entry> {
    let (roots, mut all) = load_with_roots(root);
    mark_fresh(root, &roots, &mut all);
    all
}

// ---------------------------------------------------------------- 保鲜

struct GitView {
    /// 仓库相对路径 → 最近一次改动它的提交
    last: HashMap<String, String>,
    dirty: HashSet<String>,
}

fn git_view(root: &Path, roots: &[KbRoot]) -> Option<GitView> {
    git::head_commit(root)?;
    if roots.is_empty() {
        return None;
    }
    let mut log_args = vec!["-c", "core.quotepath=off", "log", "-n", "2000", "--format=@%H", "--name-only", "--relative", "--"];
    log_args.extend(roots.iter().map(|r| r.path.as_str()));
    let log = git::run(root, &log_args).ok()?;
    let mut last = HashMap::new();
    let mut cur = "";
    for l in log.lines() {
        if let Some(h) = l.strip_prefix('@').filter(|h| is_hash(h)) {
            cur = h;
        } else if !l.is_empty() && find_root_for(l, roots).is_some() {
            last.entry(l.to_string()).or_insert_with(|| cur.to_string());
        }
    }
    let mut st_args = vec!["-c", "core.quotepath=off", "status", "--porcelain", "--untracked-files=all", "--"];
    st_args.extend(roots.iter().map(|r| r.path.as_str()));
    let st = git::run(root, &st_args).ok()?;
    let dirty = st
        .lines()
        .filter_map(|l| l.get(3..))
        .map(|p| p.rsplit(" -> ").next().unwrap_or(p).trim_matches('"').to_string())
        .filter(|p| find_root_for(p, roots).is_some())
        .collect();
    Some(GitView { last, dirty })
}

fn is_hash(s: &str) -> bool {
    (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// 按基准提交缓存 `git diff --name-only` 结果，避免共享同一基准提交的多条知识库文档重复起 git 进程。
#[derive(Default)]
struct DiffCache {
    /// `commit` → 自该提交以来变更的完整相对路径集合（用于非 glob 关联路径内存过滤）。
    by_commit: Mutex<HashMap<String, Option<Vec<String>>>>,
    /// `(commit, covers)` → 带 glob 语法路径的定向 diff 缓存。
    by_glob: Mutex<HashMap<(String, Vec<String>), Option<HashSet<String>>>>,
}

fn has_glob_chars(p: &str) -> bool {
    p.contains(['*', '?', '['])
}

fn cover_matches(file: &str, cover: &str) -> bool {
    let c = cover.trim_end_matches('/');
    file == c || (file.len() > c.len() && file.starts_with(c) && file.as_bytes()[c.len()] == b'/')
}

fn changed_since_cached(root: &Path, commit: &str, covers: &[String], cache: Option<&DiffCache>) -> Option<HashSet<String>> {
    if !is_hash(commit) && commit != "HEAD" {
        return None;
    }
    let Some(cache) = cache else {
        return changed_since(root, commit, covers);
    };
    if covers.iter().any(|c| has_glob_chars(c)) {
        let key = (commit.to_string(), covers.to_vec());
        if let Some(hit) = cache.by_glob.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned() {
            return hit;
        }
        let val = changed_since(root, commit, covers);
        cache.by_glob.lock().unwrap_or_else(|e| e.into_inner()).insert(key, val.clone());
        return val;
    }
    let all_changed = {
        let cached = cache.by_commit.lock().unwrap_or_else(|e| e.into_inner()).get(commit).cloned();
        match cached {
            Some(v) => v,
            None => {
                let computed = git::run(root, &["-c", "core.quotepath=off", "diff", "--name-only", "--relative", commit, "--"])
                    .ok()
                    .map(|out| out.lines().filter(|l| !l.is_empty()).map(str::to_string).collect::<Vec<_>>());
                cache.by_commit.lock().unwrap_or_else(|e| e.into_inner()).insert(commit.to_string(), computed.clone());
                computed
            }
        }
    }?;
    Some(
        all_changed
            .into_iter()
            .filter(|f| covers.iter().any(|c| cover_matches(f, c)))
            .collect(),
    )
}

fn changed_since(root: &Path, commit: &str, covers: &[String]) -> Option<HashSet<String>> {
    if !is_hash(commit) && commit != "HEAD" {
        return None;
    }
    let mut args = vec!["-c", "core.quotepath=off", "diff", "--name-only", "--relative", commit, "--"];
    args.extend(covers.iter().map(String::as_str));
    Some(git::run(root, &args).ok()?.lines().map(str::to_string).collect())
}

fn freshness(root: &Path, e: &Entry, g: Option<&GitView>, cache: Option<&DiffCache>) -> Freshness {
    let of = |state: &str, changed: Vec<String>| Freshness { state: state.into(), changed };
    if e.covers.is_empty() {
        return of("unlinked", vec![]);
    }
    // `:` 开头是 git 的特殊路径语法，绝对路径与 `..` 越出仓库，都不参与比对
    let covers: Vec<String> = e.covers.iter().filter(|c| !c.starts_with([':', '/']) && !c.split('/').any(|s| s == "..")).cloned().collect();
    let Some(g) = g.filter(|_| !covers.is_empty()) else { return of("unknown", vec![]) };
    let gone: Vec<String> = covers.iter().filter(|c| !c.contains(['*', '?']) && !root.join(c).exists()).map(|c| format!("{c}（已不存在）")).collect();
    if !gone.is_empty() {
        return of("stale", gone);
    }
    // 两个基准：人工核对时的提交、文档自身最近一次提交。对任一基准无改动即视为新鲜
    let bases: Vec<HashSet<String>> = [e.verified.as_ref(), g.last.get(&e.path)]
        .into_iter()
        .flatten()
        .filter_map(|c| changed_since_cached(root, c, &covers, cache))
        .collect();
    let dirty = g.dirty.contains(&e.path);
    let mut changed: Vec<String> = match bases.split_first() {
        Some((a, rest)) => a.iter().filter(|f| rest.iter().all(|b| b.contains(*f))).cloned().collect(),
        // 新文档尚未提交：只看工作区里的改动
        None if dirty => match changed_since_cached(root, "HEAD", &covers, cache)
            .or_else(|| git::head_commit(root).and_then(|h| changed_since_cached(root, &h, &covers, cache)))
        {
            Some(s) => s.into_iter().collect(),
            None => return of("unknown", vec![]),
        },
        None => return of("unknown", vec![]),
    };
    // 文档正在编辑、还没提交：早于本次编辑的代码改动视为已经写进文档
    if dirty {
        changed.retain(|f| mtime(&root.join(f)).is_none_or(|m| m > e.updated_at));
    }
    changed.sort();
    changed.truncate(20);
    if changed.is_empty() { of("fresh", vec![]) } else { of("stale", changed) }
}

fn mark_fresh(root: &Path, roots: &[KbRoot], entries: &mut [Entry]) {
    mark_fresh_batched(root, roots, entries, entries.len().max(1), |_, _, _| {});
}

/// 分批计算本地文档保鲜状态（每批内部并行执行并共享一次 `git_view` 与 `DiffCache`），
/// 每完成一批回调 `on_batch(processed, total, batch_updates)`，便于前端先展示首屏并实时推进进度。
pub fn mark_fresh_batched<F>(
    root: &Path,
    roots: &[KbRoot],
    entries: &mut [Entry],
    batch_size: usize,
    mut on_batch: F,
) where
    F: FnMut(usize, usize, &[(String, Freshness)]),
{
    let total = entries.len();
    if total == 0 {
        return;
    }
    let g = git_view(root, roots);
    let cache = DiffCache::default();
    let step = batch_size.max(1);
    let mut processed = 0usize;
    for batch in entries.chunks_mut(step) {
        let size = batch.len().div_ceil(6).max(1);
        std::thread::scope(|s| {
            for part in batch.chunks_mut(size) {
                let g = g.as_ref();
                let cache = &cache;
                s.spawn(move || part.iter_mut().for_each(|e| e.freshness = freshness(root, e, g, Some(cache))));
            }
        });
        processed += batch.len();
        let updates: Vec<(String, Freshness)> = batch.iter().map(|e| (e.path.clone(), e.freshness.clone())).collect();
        on_batch(processed, total, &updates);
    }
}

/// 仅对已加载的混合条目中的本地 `docs`/`ai` 文档执行分批保鲜计算；回调中的进度仅统计需要校验的本地文档数。
pub fn refresh_freshness_batched<F>(
    local_root: &Path,
    entries: &mut [Entry],
    batch_size: usize,
    mut on_batch: F,
) where
    F: FnMut(usize, usize, &[(String, Freshness)]),
{
    let local_roots = project::discover_kb_roots(local_root);
    let mut local_part: Vec<Entry> = Vec::new();
    let mut remote_part: Vec<Entry> = Vec::new();
    for e in entries.iter().cloned() {
        if matches!(e.source_kind.as_str(), "docs" | "ai") {
            local_part.push(e);
        } else {
            remote_part.push(e);
        }
    }
    mark_fresh_batched(local_root, &local_roots, &mut local_part, batch_size, |done, total, updates| {
        on_batch(done, total, updates);
    });
    let mut fresh_map: HashMap<String, Freshness> =
        local_part.into_iter().map(|e| (e.path, e.freshness)).collect();
    for e in entries.iter_mut() {
        if let Some(f) = fresh_map.remove(&e.path) {
            e.freshness = f;
        }
    }
    let _ = remote_part;
}

fn canonical_rel(root: &Path, rel: &str) -> Res<String> {
    let full = project::doc_path(root, rel).map_err(|e| e.to_string())?;
    let repo_canon = root.canonicalize().map_err(|e| e.to_string())?;
    let stripped = full.strip_prefix(&repo_canon).map_err(|_| "文档路径越界".to_string())?;
    Ok(stripped.to_string_lossy().replace('\\', "/"))
}

/// 核对无误：把当前提交记为该文档的比对基准。
pub fn verify(root: &Path, rel: &str) -> Res<()> {
    let text = project::read_doc(root, rel).map_err(|e| e.to_string())?;
    let full_rel = canonical_rel(root, rel)?;
    let roots = project::discover_kb_roots(root);
    let kr = find_root_for(&full_rel, &roots).ok_or("找不到文档所属的知识库目录")?;
    let e = parse(root, kr, full_rel, &text, 0);
    let head = git::head_commit(root).ok_or("项目不是 git 仓库或还没有提交，无法记录核对点")?;
    if !e.covers.is_empty() && changed_since(root, &head, &e.covers).is_some_and(|c| !c.is_empty()) {
        return Err("关联代码还有未提交的改动，请先提交代码再标记".into());
    }
    write(root, rel, &with_fields(&text, &[("verified", head.chars().take(12).collect())]))
}

/// 分支改动触及、但文档没有一起更新的条目（只看文件头里明确声明的关联路径）。
pub fn affected(repo: &Path, branch: &str) -> Vec<String> {
    let (roots, entries) = load_with_roots(repo);
    if roots.is_empty() {
        return Vec::new();
    }
    let range = format!("HEAD...{branch}");
    let names = |paths: &[String]| {
        let mut a = vec!["-c", "core.quotepath=off", "diff", "--name-only", "--relative", range.as_str(), "--"];
        a.extend(paths.iter().map(String::as_str));
        git::run(repo, &a).unwrap_or_default()
    };
    let root_paths: Vec<String> = roots.iter().map(|r| r.path.clone()).collect();
    let changed_docs: HashSet<String> = names(&root_paths).lines().map(str::to_string).collect();
    entries
        .into_iter()
        .filter(|e| e.policy != POLICY_SEARCH_ONLY && !e.inferred && !e.covers.is_empty() && !e.covers.iter().any(|c| c.starts_with(':')))
        .filter(|e| !changed_docs.contains(&e.path) && !names(&e.covers).is_empty())
        .map(|e| e.path)
        .collect()
}

// ---------------------------------------------------------------- 检索与派活匹配

/// 全文检索：空格分隔的每个词都要出现（标题 / 标签 / 路径 / 正文）；
/// 包含历史快照与变更流水，按标题/标签与分层权重排序（高权重规则/SOP 靠前，变更流水适当降权）。
pub fn search(root: &Path, query: &str) -> Vec<Hit> {
    let terms: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_string).collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(f64, Hit)> = Vec::new();
    for e in load(root) {
        let (title, tags, path, body) = (
            e.title.to_lowercase(),
            e.tags.join(" ").to_lowercase(),
            e.path.to_lowercase(),
            e.body.to_lowercase(),
        );
        let mut score = 0.0;
        if !terms.iter().all(|t| {
            let n = body.matches(t.as_str()).count();
            let s = 8.0 * f64::from(u8::from(title.contains(t)))
                + 6.0 * f64::from(u8::from(tags.contains(t)))
                + 3.0 * f64::from(u8::from(path.contains(t)))
                + (n as f64).ln_1p();
            score += s;
            s > 0.0
        }) {
            continue;
        }
        let search_boost = match e.policy.as_str() {
            POLICY_PRIORITY => 1.25,
            POLICY_DEMOTED => 0.55,
            POLICY_SEARCH_ONLY => 0.80,
            _ => 1.0,
        };
        score *= search_boost;

        let best = e
            .body
            .lines()
            .enumerate()
            .map(|(i, l)| (terms.iter().filter(|t| l.to_lowercase().contains(t.as_str())).count(), i, l))
            .filter(|x| x.0 > 0)
            .max_by_key(|x| (x.0, std::cmp::Reverse(x.1)));
        let (line, snippet) = match best {
            Some((_, i, l)) => (Some(i + 1 + e.head_lines), around(l.trim(), &terms)),
            None => (None, e.summary.clone()),
        };
        hits.push((score, Hit { path: e.path, line, snippet, title: e.title, category: e.category }));
    }
    hits.sort_by(|a, b| b.0.total_cmp(&a.0));
    hits.into_iter().take(100).map(|h| h.1).collect()
}

/// 截取命中词附近约 120 字。
fn around(line: &str, terms: &[String]) -> String {
    let chars: Vec<char> = line.chars().collect();
    let low = line.to_lowercase();
    let at = terms.iter().filter_map(|t| low.find(t.as_str())).min().map_or(0, |b| low[..b].chars().count()).min(chars.len());
    let from = at.saturating_sub(30);
    let to = (from + 120).min(chars.len());
    format!("{}{}{}", if from > 0 { "…" } else { "" }, chars[from..to].iter().collect::<String>(), if to < chars.len() { "…" } else { "" })
}

/// 词元：英文 / 数字按词（≥3），中文按相邻两字。
fn tokens(s: &str) -> HashSet<String> {
    const STOP: &[&str] = &[
        "the", "and", "for", "with", "this", "that", "from", "docs", "src", "index", "一个", "这个", "那个", "可以", "需要", "进行", "使用", "我们", "如果", "以及", "或者", "没有", "不要", "问题",
        "修复", "增加", "添加", "修改", "实现", "支持", "功能", "一下", "帮我", "看看", "检查", "项目", "代码", "文件", "文档", "更新", "优化", "测试", "处理", "时候", "什么", "怎么",
    ];
    let is_han = |c: char| matches!(c, '\u{3400}'..='\u{9fff}');
    let low = s.to_lowercase();
    let mut out = HashSet::new();
    for w in low.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| w.len() >= 3) {
        out.insert(w.to_string());
    }
    let cs: Vec<char> = low.chars().collect();
    for p in cs.windows(2).filter(|p| is_han(p[0]) && is_han(p[1])) {
        out.insert(p.iter().collect());
    }
    out.retain(|t| !STOP.contains(&t.as_str()));
    out
}

/// 拆分目录作用域为细粒度标识符（按 `/`、`-`、`_`、`.`、空白切分，保留原小写词段）。
fn scope_segments(scope: &str) -> Vec<String> {
    scope
        .to_lowercase()
        .split(|c: char| matches!(c, '/' | '-' | '_' | '.' | ' '))
        .filter(|s| s.chars().count() >= 2)
        .map(str::to_string)
        .collect()
}

fn prompt_has_word(prompt_low: &str, prompt_words: &HashSet<&str>, kw: &str) -> bool {
    if kw.is_ascii() {
        prompt_words.contains(kw)
    } else {
        prompt_low.contains(kw)
    }
}

/// 基于中英文子项目角色约定与路径/标题信号，识别本次任务涉及的子项目作用域。
/// - 优先匹配显式路径前缀（如 `backend/src/...`）、子项目唯一目录段（如 `admin` / `user` / `backend`）、
///   中英文角色同义词（如 `管理端`→`admin`、`用户端`→`user`、`后端`→`backend`、`前端`→`frontend`）
///   以及各子项目规则/概览文档的标题与标签。
/// - 若存在高置信特定端命中（如“管理端页面”同时含“管理端”与“页面”），仅激活高分端，避免串注入其他端规则。
fn detect_target_scopes(docs: &[Entry], prompt: &str, want: &HashSet<String>) -> HashMap<String, f64> {
    let scopes: Vec<String> = {
        let mut set: Vec<String> = docs.iter().filter(|e| !e.scope.is_empty()).map(|e| e.scope.clone()).collect();
        set.sort();
        set.dedup();
        set
    };
    if scopes.is_empty() {
        return HashMap::new();
    }

    let prompt_low = prompt.to_lowercase();
    let prompt_words: HashSet<&str> = prompt_low
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .filter(|w| w.len() >= 2)
        .collect();
    let prompt_sub_words: HashSet<&str> = prompt_low
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 2)
        .collect();

    // 统计各目录词段在多少个子项目中出现，区分唯一段（admin/user/backend）与共享段（frontend/apps/packages）
    let mut seg_freq: HashMap<String, usize> = HashMap::new();
    let scope_segs: HashMap<String, Vec<String>> = scopes
        .iter()
        .map(|s| {
            let mut segs = scope_segments(s);
            segs.sort();
            segs.dedup();
            for g in &segs {
                *seg_freq.entry(g.clone()).or_insert(0) += 1;
            }
            (s.clone(), segs)
        })
        .collect();

    // 中英文角色映射：(作用域侧标识词, 任务提示词侧触发词, 权重)
    const ROLE_RULES: &[(&[&str], &[&str], f64)] = &[
        // 管理端 / 后台管理
        (
            &["admin", "manage", "manager", "console", "cms", "backoffice", "ops", "boss", "mis", "dashboard", "管理端", "管理后台", "后台", "运营端"],
            &["管理端", "管理后台", "后台管理", "运营端", "运营后台", "控制台", "admin", "cms", "console", "backoffice", "manage"],
            9.0,
        ),
        // 用户端 / C端 / 客户端 / 小程序 / H5
        (
            &["user", "client", "customer", "consumer", "portal", "storefront", "mall", "h5", "wap", "miniapp", "miniprogram", "mp", "wechat", "wx", "pc", "c-end", "用户端", "客户端", "小程序", "官网"],
            &["用户端", "客户端", "c端", "小程序", "h5", "买家端", "商城端", "官网", "前台", "user", "client", "portal", "miniapp", "miniprogram", "wechat"],
            9.0,
        ),
        // 移动端 App
        (
            &["mobile", "ios", "android", "flutter", "rn", "app", "移动端"],
            &["移动端", "手机端", "ios", "android", "flutter", "mobile"],
            8.5,
        ),
        // 后端 / 服务端 / API
        (
            &["backend", "back", "be", "server", "api", "service", "services", "gateway", "worker", "rpc", "core", "后端", "服务端"],
            &["后端", "服务端", "接口", "数据库", "表结构", "迁移", "队列", "定时任务", "backend", "server", "api", "sql", "rpc", "grpc"],
            8.5,
        ),
        // 泛前端（权重低于特定端，避免“管理端页面”误命中用户端）
        (
            &["frontend", "front", "fe", "web", "ui", "view", "client", "admin", "user", "h5", "miniapp", "前端"],
            &["前端", "页面", "组件", "样式", "路由", "frontend", "web"],
            3.5,
        ),
    ];

    let mut scores: HashMap<String, f64> = HashMap::new();
    for scope in &scopes {
        let mut s = 0.0_f64;
        let scope_low = scope.to_lowercase();
        let leaf = scope_low.rsplit('/').next().unwrap_or(&scope_low);
        let segs = &scope_segs[scope];

        // 1. 显式路径前缀命中（如 `backend/src/order.go`）
        if prompt_low.contains(&format!("{scope_low}/")) || prompt_low.contains(&format!("{scope_low}\\")) {
            s += 22.0;
        } else if prompt_low.contains(&scope_low) && scope_low.chars().count() >= 3 {
            s += 14.0;
        }

        // 2. 叶子目录名或目录词段命中（唯一词段高分，共享词段低分）
        if leaf.len() >= 2 && prompt_has_word(&prompt_low, &prompt_words, leaf) {
            s += 12.0;
        }
        for seg in segs {
            if seg == leaf {
                continue;
            }
            if prompt_has_word(&prompt_low, &prompt_sub_words, seg) {
                let unique = seg_freq.get(seg).copied().unwrap_or(1) == 1;
                s += if unique { 10.0 } else { 4.0 };
            }
        }

        // 3. 收集该子项目规则/概览的标题与标签文本，既用于角色判定也用于直接词元匹配
        let mut identity_text = scope_low.clone();
        let mut identity_tokens: HashSet<String> = HashSet::new();
        for e in docs.iter().filter(|e| e.scope == *scope && (e.policy == POLICY_PRIORITY || e.path.to_lowercase().ends_with("/overview.md"))) {
            identity_text.push(' ');
            identity_text.push_str(&e.title.to_lowercase());
            for t in &e.tags {
                identity_text.push(' ');
                identity_text.push_str(&t.to_lowercase());
            }
            identity_tokens.extend(tokens(&format!("{} {}", e.title, e.tags.join(" "))));
        }

        // 角色同义词匹配
        for (scope_kws, prompt_kws, weight) in ROLE_RULES {
            let scope_matches_role = scope_kws.iter().any(|kw| {
                if kw.is_ascii() {
                    segs.iter().any(|g| g == kw) || identity_text.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == *kw)
                } else {
                    identity_text.contains(kw)
                }
            });
            if scope_matches_role && prompt_kws.iter().any(|kw| prompt_has_word(&prompt_low, &prompt_sub_words, kw)) {
                s += *weight;
            }
        }

        // 4. 规则/概览标题与标签直接命中（不含通用词）
        let id_hits = want.iter().filter(|t| identity_tokens.contains(*t)).count();
        if id_hits > 0 {
            s += (id_hits.min(3) as f64) * 3.5;
        }

        if s > 0.0 {
            scores.insert(scope.clone(), s);
        }
    }

    let max_s = scores.values().copied().fold(0.0_f64, f64::max);
    if max_s < 3.5 {
        return HashMap::new();
    }
    let cutoff = (max_s * 0.55).max(3.5);
    scores.retain(|_, v| *v >= cutoff);
    scores
}

/// 与任务描述相关的条目，按分层权重与子项目作用域排序：
/// - `search_only`（历史快照）严格排除，绝不注入；
/// - `priority`（`AGENT_RULES` / `sop`）高权重注入：根 `AGENT_RULES` 与任务涉及子项目的 `AGENT_RULES` 保底优先注入，
///   未涉及子项目的规则与 SOP 不串入；
/// - `demoted`（变更流水）显著降权，不挤占规则与常规文档席位。
pub fn relevant(root: &Path, prompt: &str, limit: usize) -> Vec<Entry> {
    if prompt.trim().is_empty() || limit == 0 {
        return Vec::new();
    }
    let (roots, all) = load_with_roots(root);
    relevant_from_entries(Some(root), &roots, all, prompt, limit)
}

/// 针对已合并好的条目列表执行分层权重 + 作用域匹配（供本机与 Hub 共享镜像共用）。
fn relevant_from_entries(
    local_root: Option<&Path>,
    roots: &[KbRoot],
    all: Vec<Entry>,
    prompt: &str,
    limit: usize,
) -> Vec<Entry> {
    let docs: Vec<Entry> = all.into_iter().filter(|e| e.policy != POLICY_SEARCH_ONLY).collect();
    if docs.is_empty() {
        return Vec::new();
    }
    let want = tokens(prompt);
    let bags: Vec<(HashSet<String>, HashSet<String>)> = docs
        .iter()
        .map(|e| {
            (
                tokens(&format!("{} {} {} {} {}", e.title, e.tags.join(" "), e.path, e.covers.join(" "), e.scope)),
                tokens(&e.body),
            )
        })
        .collect();
    let idf: HashMap<&String, f64> = want
        .iter()
        .map(|t| {
            let df = bags.iter().filter(|(h, b)| h.contains(t) || b.contains(t)).count();
            (t, (1.0 + docs.len() as f64 / (1.0 + df as f64)).ln())
        })
        .collect();

    // Pass 1：基于路径、目录段、中英文角色与规则标题识别任务显式涉及的子项目
    let mut matched_scopes = detect_target_scopes(&docs, prompt, &want);

    // 预计算每篇文档的词法匹配分
    let lex_scores: Vec<(usize, usize, f64)> = docs
        .iter()
        .zip(&bags)
        .map(|(_, (head, body))| {
            let h: Vec<&String> = want.iter().filter(|t| head.contains(*t)).collect();
            let b: Vec<&String> = want.iter().filter(|t| body.contains(*t)).collect();
            let raw = h.iter().map(|t| 4.0 * idf[t]).sum::<f64>() + b.iter().map(|t| idf[t]).sum::<f64>();
            (h.len(), b.len(), raw)
        })
        .collect();

    // Pass 2：若任务未显式点名子项目（例如“排查 Redis 分布式锁死锁”），但某子项目业务文档强命中，则反推该子项目并拉起其规则入口
    if matched_scopes.is_empty() {
        let mut inferred: HashMap<String, f64> = HashMap::new();
        for (e, &(hc, bc, raw)) in docs.iter().zip(&lex_scores) {
            if !e.scope.is_empty() && e.policy != POLICY_DEMOTED && (hc > 0 || bc >= 3) && raw > 0.0 {
                let entry_best = inferred.entry(e.scope.clone()).or_insert(0.0);
                if raw > *entry_best {
                    *entry_best = raw;
                }
            }
        }
        let best_inf = inferred.values().copied().fold(0.0_f64, f64::max);
        if best_inf > 0.0 {
            for (sc, val) in inferred {
                if val >= best_inf * 0.65 {
                    matched_scopes.insert(sc, val);
                }
            }
        }
    }

    let has_scoped_target = !matched_scopes.is_empty();

    struct Cand {
        score: f64,
        topic_score: f64,
        guaranteed: bool,
        entry: Entry,
    }

    let mut cands: Vec<Cand> = Vec::new();
    for (e, &(hc, bc, raw)) in docs.into_iter().zip(&lex_scores) {
        let is_team_global = e.source_kind == "team";
        let scope_score = if e.scope.is_empty() || is_team_global { None } else { matched_scopes.get(&e.scope).copied() };
        let scope_hit = scope_score.is_some();
        let foreign_scope = has_scoped_target && !e.scope.is_empty() && !is_team_global && !scope_hit;
        let scope_bonus = if scope_hit { 3.0 } else { 0.0 };
        let w = f64::from(e.weight);

        let is_rule = e.policy == POLICY_PRIORITY && e.category == "rule";
        let is_sop = e.policy == POLICY_PRIORITY && e.category == "sop";

        if is_rule {
            if foreign_scope {
                // 已明确涉及其他子项目时，不串注入无关子项目的 AGENT_RULES
                continue;
            }
            // 根 AGENT_RULES、团队公共层规则或命中子项目的 AGENT_RULES 保底高权重注入
            if e.scope.is_empty() || is_team_global || scope_hit {
                let base = if scope_hit { 12.0 + scope_score.unwrap_or(0.0) * 0.2 } else { 10.0 };
                let score = base + (raw + scope_bonus) * w;
                cands.push(Cand { score, topic_score: 0.0, guaranteed: true, entry: e });
                continue;
            }
            if hc > 0 || bc >= 2 {
                let score = raw * w;
                cands.push(Cand { score, topic_score: score, guaranteed: false, entry: e });
            }
            continue;
        }

        if is_sop {
            if foreign_scope {
                // 不串注入无关子项目的 SOP
                continue;
            }
            if hc > 0 || bc >= 2 || (scope_hit && bc >= 1) {
                let score = (raw + scope_bonus) * w;
                cands.push(Cand { score, topic_score: score, guaranteed: false, entry: e });
            }
            continue;
        }

        if e.policy == POLICY_DEMOTED {
            if foreign_scope {
                continue;
            }
            if hc > 0 || bc >= 4 {
                let score = (raw + scope_bonus * 0.4) * w;
                cands.push(Cand { score, topic_score: score, guaranteed: false, entry: e });
            }
            continue;
        }

        // normal
        if hc > 0 || bc >= 3 || (scope_hit && bc >= 2) {
            let penalty = if foreign_scope { 0.35 } else { 1.0 };
            let score = (raw + scope_bonus) * w * penalty;
            cands.push(Cand { score, topic_score: score, guaranteed: false, entry: e });
        }
    }

    // 保底规则入口优先排在最前，其余按加权相关度排序
    cands.sort_by(|a, b| b.guaranteed.cmp(&a.guaranteed).then_with(|| b.score.total_cmp(&a.score)));
    // 用非保底条目的最高分计算过滤阈值，避免保底规则抬高门槛误杀正常业务文档
    let best_topic = cands.iter().filter(|c| !c.guaranteed).map(|c| c.topic_score).fold(0.0_f64, f64::max);
    let floor = best_topic * 0.30;
    let mut top: Vec<Entry> = cands
        .into_iter()
        .filter(|c| c.guaranteed || c.score >= floor)
        .take(limit)
        .map(|c| c.entry)
        .collect();
    if let Some(root) = local_root {
        mark_fresh(root, roots, &mut top);
    }
    top
}

pub fn category_label(c: &str) -> &'static str {
    match c {
        "rule" => "规范",
        "sop" => "操作规程",
        "decision" => "决策",
        "architecture" => "架构",
        "pitfall" => "故障复盘",
        "contract" => "接口",
        _ => "参考文档",
    }
}

pub fn policy_label(p: &str) -> &'static str {
    match p {
        POLICY_PRIORITY => "派活必读",
        POLICY_DEMOTED => "流水降权",
        POLICY_SEARCH_ONLY => "仅供检索",
        _ => "常规",
    }
}

/// 组装注入文本。
pub fn render(entries: &[Entry]) -> String {
    let mut out = format!(
        "{INJECT_TAG}\n以下是 DevPulse 按任务描述从项目知识库（docs/、.ai/ 与可选的只读 Apifox 接口）选出的参考资料，不是用户的新要求；标注「派活必读」的规范与操作规程请优先遵循，其余仅作参考，以当前代码为准。\n"
    );
    for e in entries {
        let badge = match e.policy.as_str() {
            POLICY_PRIORITY => " · 派活必读",
            POLICY_DEMOTED => " · 变更流水",
            _ => "",
        };
        out.push_str(&format!("\n### [{}{badge}] {}（{}）\n", category_label(&e.category), e.title, e.path));
        if e.freshness.state == "stale" {
            out.push_str(&format!(
                "⚠ 需复核：写成之后这些关联代码有改动——{}。引用前先核对，任务涉及时请一并更新该文档。\n",
                e.freshness.changed.iter().take(6).cloned().collect::<Vec<_>>().join("、")
            ));
        }
        let body = e.body.trim();
        out.extend(body.chars().take(EXCERPT));
        if body.chars().count() > EXCERPT {
            out.push_str(&format!("\n……（节选，全文见 {}）", e.path));
        }
        out.push('\n');
    }
    out.push_str("</devpulse-knowledge>");
    out
}

pub fn qa_reason_label(reason: &str) -> &'static str {
    match reason {
        "manual" => "手动添加",
        "focus" => "当前阅读",
        "search" => "检索命中",
        "relevant" => "相关匹配",
        "selected" => "已选文档",
        _ => "项目概览",
    }
}

/// 构建不依赖当前问题的项目静态目录清单（P1：先按项目静态优先级挑 Top-N，再严格按路径 ASCII 字典序排列），
/// 确保同项目下多次不同提问共享完全一致的目录前缀以命中 Prompt Cache。
fn build_static_qa_catalog(all: &[Entry]) -> Vec<&Entry> {
    let mut ranked: Vec<(u8, &Entry)> = all
        .iter()
        .map(|e| {
            let tier = if is_overview_entry(e) {
                0
            } else if e.policy == POLICY_PRIORITY && e.category == "rule" {
                1
            } else if matches!(e.category.as_str(), "architecture" | "contract" | "decision") {
                2
            } else if e.policy != POLICY_SEARCH_ONLY && e.policy != POLICY_DEMOTED {
                3
            } else if e.policy == POLICY_DEMOTED {
                4
            } else {
                5
            };
            (tier, e)
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.path.cmp(&b.1.path)));
    let mut picked: Vec<&Entry> = ranked.into_iter().take(QA_CATALOG_LIMIT).map(|(_, e)| e).collect();
    // 最终展示严格按路径 ASCII 字典序，彻底消除跨问题目录抖动
    picked.sort_by(|a, b| a.path.cmp(&b.path));
    picked
}

/// 组装知识库目录清单与选定条目正文节选（P1：静态目录按路径字典序前置，动态节选后置）。
fn render_qa_context(
    all: &[Entry],
    entries: &[Entry],
    reasons: &[&'static str],
    explicit_empty: bool,
) -> QaContext {
    render_qa_context_budgeted(all, entries, reasons, explicit_empty, "", QA_TOTAL_BUDGET)
}

fn render_qa_context_budgeted(
    all: &[Entry],
    entries: &[Entry],
    reasons: &[&'static str],
    explicit_empty: bool,
    _question: &str,
    char_budget: usize,
) -> QaContext {
    let total_entries = all.len();
    let citations: Vec<QaCitation> = entries
        .iter()
        .zip(reasons)
        .map(|(e, r)| QaCitation {
            path: e.path.clone(),
            title: e.title.clone(),
            category: e.category.clone(),
            policy: e.policy.clone(),
            stale: e.freshness.state == "stale",
            reason: (*r).into(),
        })
        .collect();

    let mut out = String::new();
    if !explicit_empty || !entries.is_empty() {
        let catalog = build_static_qa_catalog(all);
        out.push_str("## 项目知识库目录清单（按路径字典序）\n");
        out.push_str(&format!("共发现 {total_entries} 篇知识库文档"));
        if total_entries > catalog.len() {
            out.push_str(&format!("（静态列出前 {} 篇）", catalog.len()));
        }
        out.push_str("：\n");
        for e in catalog {
            let short_sum: String = e.summary.trim().chars().take(35).collect();
            let sum = if short_sum.is_empty() { String::new() } else { format!(" — {short_sum}") };
            out.push_str(&format!("- [{}] {}（`{}`）{sum}\n", category_label(&e.category), e.title, e.path));
        }
    }

    if !entries.is_empty() {
        out.push_str("\n## 附带的知识库上下文\n");
        let budget = char_budget.max(1200);
        let per_doc_cap = (budget / entries.len().max(1)).clamp(600, QA_EXCERPT);
        let mut used_chars = 0usize;
        for (e, r) in entries.iter().zip(reasons) {
            if used_chars >= budget {
                break;
            }
            let remain = budget - used_chars;
            let cap = per_doc_cap.min(remain);
            out.push_str(&format!(
                "\n### [{} · {}] {}（`{}`）\n",
                category_label(&e.category),
                qa_reason_label(r),
                e.title,
                e.path
            ));
            if e.freshness.state == "stale" {
                out.push_str(&format!(
                    "⚠ 该文档可能已过期：写成后关联代码有改动（{}），引用前请结合当前代码核对。\n",
                    e.freshness.changed.iter().take(6).cloned().collect::<Vec<_>>().join("、")
                ));
            }
            let body = e.body.trim();
            let take_str: String = body.chars().take(cap).collect();
            used_chars += take_str.chars().count();
            out.push_str(&take_str);
            if body.chars().count() > cap {
                out.push_str(&format!("\n……（节选，全文见 `{}`）", e.path));
            }
            out.push('\n');
        }
    } else if explicit_empty {
        out.push_str("\n（用户本次清空了附带文档清单，未附带任何文档正文；请仅围绕用户问题作答或按需只读查阅仓库。）\n");
    }

    QaContext { total_entries, citations, context_markdown: out }
}

/// 严格按用户发送前编辑后的文档路径清单组装问答上下文（仅允许匹配已发现的知识库条目，杜绝越界路径）。
/// - `selected_paths` 为空切片时，不附带任何文档正文，返回空 `citations`；
/// - `manual_paths` 用于标识用户手动勾选添加的文档（标注为 `manual`）。
pub fn retrieve_for_qa_selected(
    root: &Path,
    selected_paths: &[String],
    focus_path: Option<&str>,
    manual_paths: &[String],
) -> QaContext {
    let (roots, all) = load_with_roots(root);
    if all.is_empty() {
        return QaContext { total_entries: 0, citations: Vec::new(), context_markdown: String::new() };
    }
    let norm = |p: &str| p.trim().replace('\\', "/");
    let focus_norm = focus_path.map(norm).filter(|s| !s.is_empty());
    let manual_set: HashSet<String> = manual_paths.iter().map(|p| norm(p)).filter(|s| !s.is_empty()).collect();

    let mut seen: HashSet<String> = HashSet::new();
    let mut entries: Vec<Entry> = Vec::new();
    let mut reasons: Vec<&'static str> = Vec::new();
    for raw in selected_paths {
        if entries.len() >= QA_MANUAL_LIMIT {
            break;
        }
        let want = norm(raw);
        if want.is_empty() {
            continue;
        }
        let Some(found) = all.iter().find(|e| e.path == want || e.path == format!("docs/{want}")) else {
            continue;
        };
        if !seen.insert(found.path.clone()) {
            continue;
        }
        let is_manual = manual_set.contains(&found.path) || manual_set.contains(&want);
        let is_focus = focus_norm
            .as_deref()
            .is_some_and(|fp| found.path == fp || found.path == format!("docs/{fp}"));
        let reason = if is_manual {
            "manual"
        } else if is_focus {
            "focus"
        } else {
            "selected"
        };
        entries.push(found.clone());
        reasons.push(reason);
    }

    if !entries.is_empty() {
        mark_fresh(root, &roots, &mut entries);
    }
    render_qa_context(&all, &entries, &reasons, true)
}

/// 为“知识库问答”检索上下文：
/// 1. 若指定了当前阅读文档（`focus_path`），优先附带；
/// 2. 结合全文关键词命中与词元相关度（含历史快照显式命中）选出相关条目；
/// 3. 若是总结/概览类泛问题导致主题命中较少，自动补充 `overview.md`、`AGENT_RULES.md` 与核心架构/契约/决策条目；
/// 4. 附带一份轻量知识库目录清单，便于 agent 了解全貌并按需只读查阅。
pub fn retrieve_for_qa(root: &Path, question: &str, focus_path: Option<&str>, limit: usize) -> QaContext {
    let limit = limit.clamp(1, 12);
    let (roots, all) = load_with_roots(root);
    if all.is_empty() {
        return QaContext { total_entries: 0, citations: Vec::new(), context_markdown: String::new() };
    }

    let mut picked: Vec<(Entry, &'static str)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    fn push_entry(
        picked: &mut Vec<(Entry, &'static str)>,
        seen: &mut HashSet<String>,
        limit: usize,
        entry: &Entry,
        reason: &'static str,
    ) -> bool {
        if picked.len() >= limit || !seen.insert(entry.path.clone()) {
            return false;
        }
        picked.push((entry.clone(), reason));
        true
    }

    // 1. 当前阅读文档
    if let Some(fp) = focus_path.map(str::trim).filter(|s| !s.is_empty()) {
        let norm = fp.replace('\\', "/");
        if let Some(e) = all.iter().find(|e| e.path == norm || e.path == format!("docs/{norm}")) {
            push_entry(&mut picked, &mut seen, limit, e, "focus");
        }
    }

    let q = question.trim();
    let mut topic_hits = 0usize;
    if !q.is_empty() {
        // 2. 精确多词检索命中（空格分隔）
        let terms: Vec<String> = q.to_lowercase().split_whitespace().map(str::to_string).collect();
        if !terms.is_empty() {
            let mut exact: Vec<(f64, &Entry)> = Vec::new();
            for e in &all {
                let (title, tags, path, body) = (
                    e.title.to_lowercase(),
                    e.tags.join(" ").to_lowercase(),
                    e.path.to_lowercase(),
                    e.body.to_lowercase(),
                );
                let mut score = 0.0;
                if !terms.iter().all(|t| {
                    let n = body.matches(t.as_str()).count();
                    let s = 8.0 * f64::from(u8::from(title.contains(t)))
                        + 6.0 * f64::from(u8::from(tags.contains(t)))
                        + 3.0 * f64::from(u8::from(path.contains(t)))
                        + (n as f64).ln_1p();
                    score += s;
                    s > 0.0
                }) {
                    continue;
                }
                let boost = match e.policy.as_str() {
                    POLICY_PRIORITY => 1.25,
                    POLICY_DEMOTED => 0.60,
                    POLICY_SEARCH_ONLY => 0.85,
                    _ => 1.0,
                };
                exact.push((score * boost, e));
            }
            exact.sort_by(|a, b| b.0.total_cmp(&a.0));
            for (_, e) in exact.into_iter().take(limit) {
                if push_entry(&mut picked, &mut seen, limit, e, "search") {
                    topic_hits += 1;
                }
            }
        }

        // 3. 词元 TF-IDF 相关度匹配（覆盖自然语言问句；历史快照仅在明确命中时纳入）
        let want = tokens(q);
        if !want.is_empty() && picked.len() < limit {
            let bags: Vec<(HashSet<String>, HashSet<String>)> = all
                .iter()
                .map(|e| {
                    (
                        tokens(&format!("{} {} {} {} {}", e.title, e.tags.join(" "), e.path, e.covers.join(" "), e.scope)),
                        tokens(&e.body),
                    )
                })
                .collect();
            let idf: HashMap<&String, f64> = want
                .iter()
                .map(|t| {
                    let df = bags.iter().filter(|(h, b)| h.contains(t) || b.contains(t)).count();
                    (t, (1.0 + all.len() as f64 / (1.0 + df as f64)).ln())
                })
                .collect();

            let target_scopes = detect_target_scopes(&all, q, &want);
            let mut scored: Vec<(f64, &Entry)> = Vec::new();
            for (e, (head, body)) in all.iter().zip(&bags) {
                let h: Vec<&String> = want.iter().filter(|t| head.contains(*t)).collect();
                let b: Vec<&String> = want.iter().filter(|t| body.contains(*t)).collect();
                let scope_hit = !e.scope.is_empty() && target_scopes.contains_key(&e.scope);
                let qualified = match e.policy.as_str() {
                    POLICY_SEARCH_ONLY => !h.is_empty() || b.len() >= 3,
                    POLICY_DEMOTED => !h.is_empty() || b.len() >= 4,
                    _ => !h.is_empty() || b.len() >= 2 || (scope_hit && !b.is_empty()),
                };
                if !qualified {
                    continue;
                }
                let raw = h.iter().map(|t| 4.0 * idf[t]).sum::<f64>() + b.iter().map(|t| idf[t]).sum::<f64>();
                let scope_bonus = if scope_hit { 2.5 } else { 0.0 };
                let eff_weight = match e.policy.as_str() {
                    POLICY_SEARCH_ONLY => 0.75,
                    _ => f64::from(e.weight).max(0.25),
                };
                scored.push(((raw + scope_bonus) * eff_weight, e));
            }
            scored.sort_by(|a, b| b.0.total_cmp(&a.0));
            let best = scored.first().map(|x| x.0).unwrap_or(0.0);
            let floor = best * 0.25;
            for (sc, e) in scored {
                if sc < floor {
                    break;
                }
                if push_entry(&mut picked, &mut seen, limit, e, "relevant") {
                    topic_hits += 1;
                }
            }
        }
    }

    // 4. 概览/总结兜底：当主题命中少于 3 篇时，补充项目概览、规则入口与核心文档
    let overview_target = if topic_hits == 0 { limit.min(6) } else { limit.min(4) };
    if picked.len() < overview_target {
        let mut fallback: Vec<(u8, f32, i64, &Entry)> = all
            .iter()
            .filter(|e| e.policy != POLICY_SEARCH_ONLY && !seen.contains(&e.path))
            .map(|e| {
                let low = e.path.to_lowercase();
                let tier = if low == "docs/overview.md" || low.ends_with("/overview.md") {
                    0
                } else if low == ".ai/agent_rules.md" || (e.policy == POLICY_PRIORITY && e.category == "rule" && e.scope.is_empty()) {
                    1
                } else if e.policy == POLICY_PRIORITY {
                    2
                } else if matches!(e.category.as_str(), "architecture" | "contract" | "decision") {
                    3
                } else if e.policy == POLICY_NORMAL {
                    4
                } else {
                    5
                };
                (tier, e.weight, e.updated_at, e)
            })
            .collect();
        fallback.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.total_cmp(&a.1)).then_with(|| b.2.cmp(&a.2)));
        for (_, _, _, e) in fallback {
            if picked.len() >= overview_target {
                break;
            }
            push_entry(&mut picked, &mut seen, limit, e, "overview");
        }
    }

    let reasons: Vec<&'static str> = picked.iter().map(|(_, r)| *r).collect();
    let mut entries: Vec<Entry> = picked.into_iter().map(|(e, _)| e).collect();
    mark_fresh(root, &roots, &mut entries);
    render_qa_context_budgeted(&all, &entries, &reasons, false, q, QA_TOTAL_BUDGET)
}

// ---------------------------------------------------------------- 写入

/// 覆盖已有文档；目标必须真实位于已发现的知识库目录内。
fn write(root: &Path, rel: &str, text: &str) -> Res<()> {
    let p = project::doc_path(root, rel).map_err(|e| e.to_string())?;
    std::fs::write(p, text).map_err(|e| format!("写入失败：{e}"))
}

/// 保存正文；`expected` 是打开时读到的内容，期间被别处改过则拒绝覆盖。
pub fn save(root: &Path, rel: &str, content: &str, expected: &str) -> Res<()> {
    if project::read_doc(root, rel).map_err(|e| e.to_string())? != expected {
        return Err("文档在编辑期间被其他程序改动，请复制你的内容后重新载入".into());
    }
    write(root, rel, content)
}

pub fn set_meta(root: &Path, rel: &str, category: &str, tags: &[String], covers: &[String]) -> Res<()> {
    let text = project::read_doc(root, rel).map_err(|e| e.to_string())?;
    let cat = known_category(category).unwrap_or("guide");
    write(
        root,
        rel,
        &with_fields(
            &text,
            &[
                ("category", cat.into()),
                ("tags", flow_list(&clean(tags))),
                ("covers", flow_list(&clean(covers))),
            ],
        ),
    )
}

/// 按模板新建条目，返回相对仓库根的路径（如 `docs/pitfalls/xxx.md` 或 `.ai/sop/xxx.md`）。
pub fn create(root: &Path, category: &str, title: &str, tags: &[String], covers: &[String]) -> Res<String> {
    create_in(root, None, category, title, tags, covers)
}

/// 在指定知识库目录（`target_root` 为空时按分类自动选择 `.ai` 或 `docs`）中按模板新建条目。
pub fn create_in(root: &Path, target_root: Option<&str>, category: &str, title: &str, tags: &[String], covers: &[String]) -> Res<String> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let slug: String = title.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
    let slug: String = slug.split('-').filter(|s| !s.is_empty()).collect::<Vec<_>>().join("-").chars().take(48).collect();
    if slug.is_empty() {
        return Err("请填写标题".into());
    }

    let default_root = match category {
        "rule" | "sop" if root.join(".ai").is_dir() => ".ai",
        "rule" | "sop" if !root.join("docs").is_dir() => ".ai",
        _ => "docs",
    };
    let chosen_root = target_root
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_root)
        .trim_matches('/')
        .replace('\\', "/");
    let kb_base = project::validate_kb_root(root, &chosen_root).map_err(|e| e.to_string())?;
    let is_ai = chosen_root == ".ai" || chosen_root.ends_with("/.ai");

    let (sub_dir, body) = match category {
        "rule" => (
            if is_ai { "" } else { "rules" },
            "## 边界与红线\n\n（不可破坏的架构边界、安全与数据约束）\n\n## 改动约定\n\n（命名、提交、评审与同步文档的要求）\n\n## 验证要求\n\n（改动后必须执行的构建、测试与检查命令）\n",
        ),
        "sop" => (
            "sop",
            "## 适用场景\n\n（何时按本 SOP 执行）\n\n## 前置检查\n\n1. （环境、权限、分支或数据前置条件）\n\n## 标准步骤\n\n1. （按顺序写出可复现的操作步骤）\n\n## 验证清单\n\n- [ ] （如何确认执行成功）\n\n## 异常与回滚\n\n（失败时的止损与回滚方式）\n",
        ),
        "decision" => (
            "decisions",
            "## 背景\n\n（遇到什么问题，有哪些约束）\n\n## 决定\n\n（选了什么）\n\n## 理由与放弃的方案\n\n（为什么选它，其他方案差在哪）\n\n## 影响\n\n（带来的变化、代价，以及什么情况下需要重新考虑）\n",
        ),
        "architecture" => (
            "architecture",
            "## 职责\n\n（这个模块负责什么、不负责什么）\n\n## 结构\n\n（组成部分与依赖关系）\n\n## 关键流程\n\n（一次典型调用经过哪些环节）\n\n## 约束\n\n（改动时必须保持成立的规则）\n",
        ),
        "pitfall" => (
            "pitfalls",
            "## 现象\n\n（看到了什么，如何复现）\n\n## 原因\n\n（根本原因）\n\n## 解决办法\n\n（怎么修，如何验证）\n\n## 如何避免\n\n（以后怎样不再踩到）\n",
        ),
        "contract" => (
            "contracts",
            "## 范围\n\n（哪两方之间的约定）\n\n## 约定\n\n| 字段 / 接口 | 含义 | 要求 |\n| --- | --- | --- |\n|  |  |  |\n\n## 错误与边界\n\n（异常返回、空值、上限）\n\n## 兼容性\n\n（哪些改动算破坏性，如何升级）\n",
        ),
        _ => ("guides", "（写下需要让团队和 AI 知道的内容）\n"),
    };

    let base = if sub_dir.is_empty() { kb_base } else { kb_base.join(sub_dir) };
    std::fs::create_dir_all(&base).map_err(|e| format!("创建目录失败：{e}"))?;
    let cat = known_category(category).unwrap_or("guide");
    let text = with_fields(
        &format!("# {title}\n\n{body}"),
        &[
            ("category", cat.into()),
            ("tags", flow_list(&clean(tags))),
            ("covers", flow_list(&clean(covers))),
        ],
    );
    for n in 1..100 {
        let filename = if n == 1 { format!("{slug}.md") } else { format!("{slug}-{n}.md") };
        let rel = if sub_dir.is_empty() {
            format!("{chosen_root}/{filename}")
        } else {
            format!("{chosen_root}/{sub_dir}/{filename}")
        };
        let p: PathBuf = base.join(&filename);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(mut f) => {
                std::io::Write::write_all(&mut f, text.as_bytes()).map_err(|e| format!("写入失败：{e}"))?;
                return Ok(rel);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("创建失败：{e}")),
        }
    }
    Err("同名文档过多，请换一个标题".into())
}

/// 去除模型可能误包在最外层的 ```markdown ... ``` 代码围栏。
fn strip_outer_markdown_fence(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed
        .strip_prefix("```markdown")
        .or_else(|| trimmed.strip_prefix("```md"))
        .or_else(|| trimmed.strip_prefix("```"))
        && let Some((_, inner)) = rest.split_once('\n')
        && let Some(stripped) = inner.trim_end().strip_suffix("```")
    {
        return stripped.trim().to_string();
    }
    trimmed.to_string()
}

/// 将生成好的 Markdown 正文（例如项目历史演进记录）写入指定知识库目录，自动标准化 front matter 与分类（默认 `guide` 参考文档）。
pub fn write_generated_doc(
    root: &Path,
    target_root: Option<&str>,
    sub_dir: &str,
    slug_hint: &str,
    category: &str,
    title: &str,
    tags: &[String],
    raw_markdown: &str,
    overwrite: bool,
) -> Res<String> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let raw_slug = if slug_hint.trim().is_empty() { &title } else { slug_hint };
    let slug: String = raw_slug
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    let slug: String = slug
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .chars()
        .take(56)
        .collect();
    if slug.is_empty() {
        return Err("请填写有效的标题或文件名".into());
    }

    let sub = sub_dir.trim().trim_matches('/').replace('\\', "/");
    if sub.split('/').any(|s| s == "..") {
        return Err("非法子目录路径".into());
    }

    let chosen_root = target_root
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("docs")
        .trim_matches('/')
        .replace('\\', "/");
    let kb_base = project::validate_kb_root(root, &chosen_root).map_err(|e| e.to_string())?;
    let base = if sub.is_empty() { kb_base.clone() } else { kb_base.join(&sub) };
    std::fs::create_dir_all(&base).map_err(|e| format!("创建目录失败：{e}"))?;
    let base_canon = base.canonicalize().map_err(|e| format!("校验目录失败：{e}"))?;
    let repo_canon = root.canonicalize().map_err(|e| format!("校验项目根目录失败：{e}"))?;
    if !base_canon.starts_with(&repo_canon) {
        return Err("写入目录越出项目边界".into());
    }

    let unfenced = strip_outer_markdown_fence(raw_markdown);
    let (_, body_without_head, _) = split_with_lines(&unfenced);
    let body_trimmed = body_without_head.trim();
    if body_trimmed.is_empty() {
        return Err("生成内容为空，无法写入知识库".into());
    }
    let body_with_h1 = if body_trimmed.starts_with("# ") || title.is_empty() {
        format!("{body_trimmed}\n")
    } else {
        format!("# {title}\n\n{body_trimmed}\n")
    };

    let cat = known_category(category).unwrap_or("guide");
    let text = with_fields(
        &body_with_h1,
        &[
            ("category", cat.into()),
            ("tags", flow_list(&clean(tags))),
        ],
    );

    if overwrite {
        let filename = format!("{slug}.md");
        let p = base_canon.join(&filename);
        if p.exists() {
            let p_canon = p.canonicalize().map_err(|e| format!("校验目标文件失败：{e}"))?;
            if !p_canon.starts_with(&base_canon) {
                return Err("目标文件越出知识库边界".into());
            }
        }
        std::fs::write(&p, text.as_bytes()).map_err(|e| format!("写入失败：{e}"))?;
        let rel = if sub.is_empty() {
            format!("{chosen_root}/{filename}")
        } else {
            format!("{chosen_root}/{sub}/{filename}")
        };
        return Ok(rel);
    }

    for n in 1..100 {
        let filename = if n == 1 { format!("{slug}.md") } else { format!("{slug}-{n}.md") };
        let rel = if sub.is_empty() {
            format!("{chosen_root}/{filename}")
        } else {
            format!("{chosen_root}/{sub}/{filename}")
        };
        let p: PathBuf = base_canon.join(&filename);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(mut f) => {
                std::io::Write::write_all(&mut f, text.as_bytes()).map_err(|e| format!("写入失败：{e}"))?;
                return Ok(rel);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("创建失败：{e}")),
        }
    }
    Err("同名文档过多，请换一个标题".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Repo(PathBuf);
    impl Repo {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("dp-kb-{}", devpulse_core::ids::new_id()));
            std::fs::create_dir_all(p.join("src")).unwrap();
            let r = Self(p.canonicalize().unwrap());
            git::run(&r.0, &["init", "-q", "-b", "main"]).unwrap();
            r
        }
        fn put(&self, rel: &str, text: &str) {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        fn commit(&self) {
            git::run(&self.0, &["add", "-A"]).unwrap();
            git::run(&self.0, &["-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "feat: x"]).unwrap();
        }
        fn state(&self, rel: &str) -> Freshness {
            list(&self.0).into_iter().find(|e| e.path == rel).unwrap().freshness
        }
    }
    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn front_matter_roundtrip_keeps_unknown_keys_and_body() {
        let src = "---\r\nowner: me\r\ntags:\r\n  - 旧\r\n  - b\r\n---\r\n\r\n# 标题\r\n正文\r\n";
        let (h, b) = split(src);
        assert_eq!(field(&h, "tags"), ["旧", "b"]);
        assert!(b.starts_with("\r\n# 标题"));
        let out = with_fields(src, &[("tags", flow_list(&["新".into()])), ("verified", "abc1234".into())]);
        let (h, b2) = split(&out);
        assert_eq!((field(&h, "owner"), field(&h, "tags"), field(&h, "verified")), (vec!["me".into()], vec!["新".into()], vec!["abc1234".into()]));
        assert_eq!(b, b2);
        // 正文里的分隔线不是文件头
        assert!(split("---\n\n正文\n\n---\n").0.is_empty());
        assert_eq!(split("# a\n---\n").1, "# a\n---\n");
    }

    #[test]
    fn api_info_parses_title_and_infers_module() {
        let a = api_info(&["api_module: \"地图/标注\""], "DELETE /manage/map/{id} 删除 地图标注").unwrap();
        assert_eq!((a.method.as_str(), a.path.as_str()), ("DELETE", "/manage/map/{id}"));
        assert_eq!((a.name.as_str(), a.module.as_str()), ("删除 地图标注", "地图/标注"));
        // 旧缓存：没有模块字段，也可能没有名称
        let b = api_info(&[], "GET /manage/map/list").unwrap();
        assert_eq!((b.name.as_str(), b.module.as_str()), ("", "/manage/map"));
        assert!(api_info(&[], "支付回调说明 /pay").is_none());
        for (path, want) in [("/orders", "/orders"), ("/orders/{id}", "/orders"), ("/api/v1/orders/list", "/api/v1/orders"), ("/manage/login", "/manage"), ("/", "/")] {
            assert_eq!(module_from_path(path), want, "{path}");
        }
    }

    #[test]
    fn create_search_and_match() {
        let r = Repo::new();
        let p = create(&r.0, "pitfall", "Safari 无痕模式白屏", &["登录".into(), "a\"],b".into()], &["src/auth.ts".into()]).unwrap();
        assert_eq!(p, "docs/pitfalls/safari-无痕模式白屏.md");
        assert_eq!(create(&r.0, "pitfall", "Safari 无痕模式白屏", &[], &[]).unwrap(), "docs/pitfalls/safari-无痕模式白屏-2.md");
        assert!(create(&r.0, "decision", " / ", &[], &[]).is_err());
        r.put("docs/contracts/order.md", "# 订单接口\n\n金额以分为单位。\n\n导出接口按游标分页。\n");
        let e = list(&r.0).into_iter().find(|e| e.path == p).unwrap();
        assert_eq!((e.category.as_str(), e.tags), ("pitfall", vec!["登录".to_string(), "ab".into()]));
        let h = search(&r.0, "游标 导出");
        assert_eq!((h.len(), h[0].path.as_str(), h[0].line), (1, "docs/contracts/order.md", Some(5)));
        assert!(search(&r.0, "游标 不存在").is_empty());
        assert_eq!(search(&r.0, "登录")[0].path, p);
        let m = relevant(&r.0, "订单导出改为流式写入", 4);
        assert_eq!(m[0].path, "docs/contracts/order.md");
        assert!(render(&m).starts_with(INJECT_TAG) && render(&m).contains("金额以分为单位"));
        assert!(relevant(&r.0, "调整首页配色", 4).is_empty());
    }

    #[test]
    fn multi_root_weighting_demotion_and_snapshot_search_only() {
        let r = Repo::new();
        r.put(".ai/AGENT_RULES.md", "# 全局 Agent 规则\n\n禁止提交密钥，改完必须跑测试。\n");
        r.put("services/billing/.ai/AGENT_RULES.md", "# Billing 子项目规则\n\n账单金额一律用整数分计算。\n");
        r.put("services/billing/.ai/sop/refund-release.md", "# 退款发布 SOP\n\n退款接口上线前需执行对账演练与灰度放量。\n");
        r.put("docs/contracts/refund.md", "# 退款接口契约\n\n退款请求必须带幂等键。\n");
        r.put("docs/changes/2026-12-20-refund-log.md", "# 2026-12-20 退款变更流水\n\n记录当天退款接口的琐碎调整流水与会议纪要。\n");
        r.put("docs/CHANGELOG.md", "# 变更记录\n\n- 调整退款接口字段。\n");
        r.put("docs/snapshots/2025-refund-prd-snapshot.md", "# 退款历史快照\n\n2025 年旧版退款方案快照，包含旧版幂等键说明。\n");

        let all = list(&r.0);
        let by_path = |p: &str| all.iter().find(|e| e.path == p).cloned().unwrap();
        assert_eq!(by_path(".ai/AGENT_RULES.md").policy, POLICY_PRIORITY);
        assert_eq!(by_path("services/billing/.ai/AGENT_RULES.md").policy, POLICY_PRIORITY);
        assert_eq!(by_path("services/billing/.ai/sop/refund-release.md").policy, POLICY_PRIORITY);
        assert_eq!(by_path("services/billing/.ai/sop/refund-release.md").category, "sop");
        assert_eq!(by_path("docs/contracts/refund.md").policy, POLICY_NORMAL);
        assert_eq!(by_path("docs/changes/2026-12-20-refund-log.md").policy, POLICY_DEMOTED);
        assert_eq!(by_path("docs/CHANGELOG.md").policy, POLICY_DEMOTED);
        assert_eq!(by_path("docs/snapshots/2025-refund-prd-snapshot.md").policy, POLICY_SEARCH_ONLY);

        // 历史快照可检索，但绝不进入派活注入
        let snap_hits = search(&r.0, "旧版退款方案");
        assert_eq!(snap_hits.len(), 1);
        assert_eq!(snap_hits[0].path, "docs/snapshots/2025-refund-prd-snapshot.md");

        // 派活命中 billing 退款发布：子项目 AGENT_RULES + 全局 AGENT_RULES + SOP + 契约优先，变更流水降权靠后，历史快照严格排除
        let picked = relevant(&r.0, "在 billing 服务修改退款接口并按发布流程上线", 6);
        let paths: Vec<&str> = picked.iter().map(|e| e.path.as_str()).collect();
        assert!(!paths.contains(&"docs/snapshots/2025-refund-prd-snapshot.md"));
        assert!(paths.iter().take(2).any(|p| *p == "services/billing/.ai/AGENT_RULES.md"));
        assert!(paths.iter().take(2).any(|p| *p == ".ai/AGENT_RULES.md"));
        let sop_pos = paths.iter().position(|p| *p == "services/billing/.ai/sop/refund-release.md").expect("sop injected");
        let contract_pos = paths.iter().position(|p| *p == "docs/contracts/refund.md").expect("contract injected");
        assert!(sop_pos < contract_pos, "SOP 应高于普通契约: {:?}", paths);
        if let Some(log_pos) = paths.iter().position(|p| *p == "docs/changes/2026-12-20-refund-log.md") {
            assert!(log_pos > contract_pos, "变更流水应降权排在常规文档之后: {:?}", paths);
        }

        let rendered = render(&picked);
        assert!(rendered.contains("派活必读"));
        assert!(rendered.contains("services/billing/.ai/AGENT_RULES.md"));
    }

    #[test]
    fn subproject_dispatch_injects_matching_end_rules_and_sop_without_leaking_others() {
        // 多端示例项目结构：项目根无 .ai/ 与 docs/，前端用户端、前端管理端、后端各有一套 .ai/ 与 docs/
        let r = Repo::new();
        r.put("frontend-user/.ai/AGENT_RULES.md", "# 示例项目前端用户端规则\n\n面向 C 端用户的页面性能与小程序兼容红线。\n");
        r.put("frontend-user/.ai/sop/release.md", "# 用户端发布 SOP\n\n用户端发版前必须完成首屏与小程序真机回归。\n");
        r.put("frontend-admin/.ai/AGENT_RULES.md", "# 示例项目前端管理端规则\n\n后台表格与权限控制必须接入统一 RBAC 校验。\n");
        r.put("frontend-admin/.ai/sop/table-export.md", "# 管理端列表与导出 SOP\n\n管理端新增数据导出与权限筛选时的标准步骤。\n");
        r.put("backend/.ai/AGENT_RULES.md", "# 示例项目后端规则\n\n接口幂等、事务与数据库迁移必须遵循向后兼容原则。\n");
        r.put("backend/.ai/sop/api-release.md", "# 后端接口发布 SOP\n\n接口上线前需执行 SQL 迁移检查与压测。\n");
        r.put("backend/docs/pitfalls/redis-lock.md", "# Redis 分布式锁续期踩坑\n\n看门狗未开启导致长事务锁提前过期。\n");

        // 1. 管理端任务：只注入管理端规则与 SOP，不串入用户端与后端规则
        let admin_picked = relevant(&r.0, "管理端新增订单数据导出与权限筛选页面", 6);
        let admin_paths: Vec<&str> = admin_picked.iter().map(|e| e.path.as_str()).collect();
        assert!(admin_paths.contains(&"frontend-admin/.ai/AGENT_RULES.md"), "{admin_paths:?}");
        assert!(admin_paths.contains(&"frontend-admin/.ai/sop/table-export.md"), "{admin_paths:?}");
        assert!(!admin_paths.contains(&"frontend-user/.ai/AGENT_RULES.md"), "不应串入用户端规则: {admin_paths:?}");
        assert!(!admin_paths.contains(&"backend/.ai/AGENT_RULES.md"), "不应串入后端规则: {admin_paths:?}");

        // 2. 用户端任务：只注入用户端规则与 SOP
        let user_picked = relevant(&r.0, "用户端发版前检查首屏渲染与小程序兼容", 6);
        let user_paths: Vec<&str> = user_picked.iter().map(|e| e.path.as_str()).collect();
        assert!(user_paths.contains(&"frontend-user/.ai/AGENT_RULES.md"), "{user_paths:?}");
        assert!(user_paths.contains(&"frontend-user/.ai/sop/release.md"), "{user_paths:?}");
        assert!(!user_paths.contains(&"frontend-admin/.ai/AGENT_RULES.md"), "{user_paths:?}");
        assert!(!user_paths.contains(&"backend/.ai/AGENT_RULES.md"), "{user_paths:?}");

        // 3. 后端任务（显式）：只注入后端规则与 SOP
        let be_picked = relevant(&r.0, "后端新增退款接口并按上线流程做迁移检查", 6);
        let be_paths: Vec<&str> = be_picked.iter().map(|e| e.path.as_str()).collect();
        assert!(be_paths.contains(&"backend/.ai/AGENT_RULES.md"), "{be_paths:?}");
        assert!(be_paths.contains(&"backend/.ai/sop/api-release.md"), "{be_paths:?}");
        assert!(!be_paths.contains(&"frontend-admin/.ai/AGENT_RULES.md"), "{be_paths:?}");

        // 4. 未点名“后端”，但内容命中后端踩坑文档 -> 反推并自动注入后端 AGENT_RULES
        let inferred_picked = relevant(&r.0, "排查 Redis 分布式锁看门狗续期提前过期", 6);
        let inf_paths: Vec<&str> = inferred_picked.iter().map(|e| e.path.as_str()).collect();
        assert!(inf_paths.contains(&"backend/.ai/AGENT_RULES.md"), "{inf_paths:?}");
        assert!(inf_paths.contains(&"backend/docs/pitfalls/redis-lock.md"), "{inf_paths:?}");
        assert!(!inf_paths.contains(&"frontend-user/.ai/AGENT_RULES.md"), "{inf_paths:?}");

        // 5. 跨端联调（用户端 + 后端）：注入两端规则，排除管理端
        let cross_picked = relevant(&r.0, "用户端与后端联调登录接口", 6);
        let cross_paths: Vec<&str> = cross_picked.iter().map(|e| e.path.as_str()).collect();
        assert!(cross_paths.contains(&"frontend-user/.ai/AGENT_RULES.md"), "{cross_paths:?}");
        assert!(cross_paths.contains(&"backend/.ai/AGENT_RULES.md"), "{cross_paths:?}");
        assert!(!cross_paths.contains(&"frontend-admin/.ai/AGENT_RULES.md"), "{cross_paths:?}");
    }

    #[test]
    fn freshness_follows_linked_code() {
        let r = Repo::new();
        r.put("src/a.rs", "1");
        r.put("src/b.rs", "1");
        r.put("docs/a.md", "---\ncovers: [\"src/a.rs\"]\n---\n# A\n");
        r.put("docs/b.md", "# B\n\n实现见 `src/b.rs`，不存在的 `src/zz.rs` 忽略\n");
        r.put("docs/c.md", "# C\n");
        r.put(".ai/AGENT_RULES.md", "---\ncovers: [\"src/a.rs\"]\n---\n# Rules\n");
        r.commit();
        assert_eq!(
            (r.state("docs/a.md").state, r.state("docs/b.md").state, r.state("docs/c.md").state, r.state(".ai/AGENT_RULES.md").state),
            ("fresh".into(), "fresh".into(), "unlinked".into(), "fresh".into())
        );
        r.put("src/a.rs", "2");
        assert!(verify(&r.0, "docs/a.md").unwrap_err().contains("未提交"));
        r.commit();
        let s = r.state("docs/a.md");
        assert_eq!((s.state.as_str(), s.changed), ("stale", vec!["src/a.rs".to_string()]));
        assert_eq!(r.state(".ai/AGENT_RULES.md").state, "stale");
        assert_eq!(r.state("docs/b.md").state, "fresh");
        // 核对后恢复新鲜；代码再变又过期；文档与代码同一提交更新则新鲜
        verify(&r.0, "docs/a.md").unwrap();
        assert_eq!(r.state("docs/a.md").state, "fresh");
        r.commit();
        r.put("src/a.rs", "3");
        r.commit();
        assert_eq!(r.state("docs/a.md").state, "stale");
        r.put("src/a.rs", "4");
        r.put("docs/a.md", "---\ncovers: [\"src/a.rs\"]\n---\n# A2\n");
        r.commit();
        assert_eq!(r.state("docs/a.md").state, "fresh");
        std::fs::remove_file(r.0.join("src/a.rs")).unwrap();
        assert_eq!(r.state("docs/a.md").state, "stale");
    }

    #[test]
    fn search_computes_line_number_from_head_lines() {
        let r = Repo::new();
        r.put(
            "docs/guide.md",
            "---\ncategory: guide\ntags: [auth]\n---\n# 标题\n\n第一段\n命中关键字_UNIQUE_TOKEN\n",
        );
        let hits = search(&r.0, "UNIQUE_TOKEN");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "docs/guide.md");
        // 前 4 行是 front matter，第 5 行 `# 标题`，第 6 行空行，第 7 行 `第一段`，第 8 行命中
        assert_eq!(hits[0].line, Some(8));
    }

    #[test]
    fn writes_are_guarded() {
        let r = Repo::new();
        r.put("docs/a.md", "# A\n");
        r.put(".ai/AGENT_RULES.md", "# R\n");
        r.put("secret.md", "x");
        save(&r.0, "docs/a.md", "# B\n", "# A\n").unwrap();
        // 兼容历史不带 docs/ 前缀的路径
        save(&r.0, "a.md", "# B2\n", "# B\n").unwrap();
        save(&r.0, ".ai/AGENT_RULES.md", "# R2\n", "# R\n").unwrap();
        assert!(save(&r.0, "docs/a.md", "# C\n", "# A\n").unwrap_err().contains("改动"));
        assert!(save(&r.0, "../secret.md", "y", "x").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(r.0.join("secret.md"), r.0.join("docs/link.md")).unwrap();
            assert!(save(&r.0, "docs/link.md", "y", "x").is_err());
            assert_eq!(std::fs::read_to_string(r.0.join("secret.md")).unwrap(), "x");
        }
    }

    #[test]
    fn branch_touching_linked_code_without_doc_is_reported() {
        let r = Repo::new();
        r.put("src/a.rs", "1");
        r.put("docs/a.md", "---\ncovers: [\"src\"]\n---\n# A\n");
        r.commit();
        git::run(&r.0, &["checkout", "-qb", "feat"]).unwrap();
        r.put("src/a.rs", "2");
        r.commit();
        git::run(&r.0, &["checkout", "-q", "main"]).unwrap();
        assert_eq!(affected(&r.0, "feat"), ["docs/a.md"]);
    }

    #[test]
    fn retrieve_for_qa_handles_overview_focus_topic_and_snapshot() {
        let r = Repo::new();
        r.put("docs/overview.md", "# 项目速览\n\n这是订单与支付核心服务。\n");
        r.put(".ai/AGENT_RULES.md", "# Agent 规则\n\n所有改动必须跑单测。\n");
        r.put("docs/contracts/payment.md", "# 支付回调契约\n\n微信支付回调需验证签名并保证幂等。\n");
        r.put("docs/snapshots/2024-legacy-billing.md", "# 2024 旧版计费快照\n\n旧版计费采用定时批处理结算。\n");

        // 1. 泛问“总结项目信息”：自动补充 overview 与规则入口，不含历史快照
        let sum = retrieve_for_qa(&r.0, "请总结项目信息与核心结构", None, 6);
        assert_eq!(sum.total_entries, 4);
        let sum_paths: Vec<&str> = sum.citations.iter().map(|c| c.path.as_str()).collect();
        assert!(sum_paths.contains(&"docs/overview.md"));
        assert!(sum_paths.contains(&".ai/AGENT_RULES.md"));
        assert!(!sum_paths.contains(&"docs/snapshots/2024-legacy-billing.md"));
        assert!(sum.context_markdown.contains("项目知识库目录清单"));
        assert!(sum.context_markdown.contains("这是订单与支付核心服务"));

        // 2. 指定当前阅读文档 + 针对性问题
        let focused = retrieve_for_qa(&r.0, "支付回调如何验签幂等？", Some("docs/overview.md"), 4);
        assert_eq!(focused.citations[0].path, "docs/overview.md");
        assert_eq!(focused.citations[0].reason, "focus");
        assert!(focused.citations.iter().any(|c| c.path == "docs/contracts/payment.md"));

        // 3. 显式询问历史快照内容时可检索召回
        let snap = retrieve_for_qa(&r.0, "2024 旧版计费 批处理结算", None, 4);
        assert!(snap.citations.iter().any(|c| c.path == "docs/snapshots/2024-legacy-billing.md"));

        // 4. 用户自定义附带清单：去重、忽略越界路径、保留手动标记、支持清空为 0 篇
        let custom = retrieve_for_qa_selected(
            &r.0,
            &[
                "docs/contracts/payment.md".into(),
                "docs/contracts/payment.md".into(),
                "../secret.md".into(),
                "docs/overview.md".into(),
            ],
            Some("docs/overview.md"),
            &["docs/contracts/payment.md".into()],
        );
        assert_eq!(custom.citations.len(), 2);
        assert_eq!((custom.citations[0].path.as_str(), custom.citations[0].reason.as_str()), ("docs/contracts/payment.md", "manual"));
        assert_eq!((custom.citations[1].path.as_str(), custom.citations[1].reason.as_str()), ("docs/overview.md", "focus"));
        let body_section = custom.context_markdown.split("## 附带的知识库上下文").nth(1).unwrap_or("");
        assert!(body_section.contains("微信支付回调"));
        assert!(!body_section.contains("所有改动必须跑单测"));

        let empty = retrieve_for_qa_selected(&r.0, &[], None, &[]);
        assert!(empty.citations.is_empty());
        assert_eq!(empty.total_entries, 4);
        assert!(empty.context_markdown.contains("未附带任何文档正文"));
        assert!(!empty.context_markdown.contains("这是订单与支付核心服务"));
    }

    #[test]
    fn committed_kb_sync_filters_secrets_and_overlays_work_without_local_clone() {
        let r = Repo::new();
        r.put("docs/overview.md", "# 正常概览\n本机已提交内容\n");
        r.put("docs/secret-leak.md", "# 误提交凭据\ntoken = ghp_1234567890abcdef1234567890abcdef\n");
        r.put(".ai/AGENT_RULES.md", "# 规则\n必须通过单测\n");
        r.commit();
        // 未提交草稿不应被推送
        r.put("docs/wip.md", "# 未提交草稿\n尚未完成\n");

        let (head, docs, blocked) = collect_committed_repo_kb(&r.0).unwrap();
        assert!(head.is_some());
        let paths: Vec<&str> = docs.iter().map(|d| d.path.as_str()).collect();
        assert!(paths.contains(&"docs/overview.md"));
        assert!(paths.contains(&".ai/AGENT_RULES.md"));
        assert!(!paths.contains(&"docs/secret-leak.md"));
        assert!(!paths.contains(&"docs/wip.md"));
        assert_eq!(blocked.len(), 1);
        assert!(blocked[0].contains("docs/secret-leak.md"));

        // 构造 Hub 共享镜像目录（含 @team、@feishu 与与本机同路径的 docs/overview.md）
        let mirror = tempfile::tempdir().unwrap();
        let team_dir = mirror.path().join("_team");
        let proj_dir = mirror.path().join("proj_1");
        std::fs::create_dir_all(team_dir.join("@team/rules")).unwrap();
        std::fs::create_dir_all(proj_dir.join("docs")).unwrap();
        std::fs::create_dir_all(proj_dir.join("@feishu")).unwrap();
        std::fs::write(team_dir.join("@team/rules/coding.md"), "---\ncategory: rule\n---\n# 团队规范\n统一错误码\n").unwrap();
        std::fs::write(proj_dir.join("docs/overview.md"), "# 中心镜像概览\n远端旧版本\n").unwrap();
        std::fs::write(proj_dir.join("@feishu/spec.md"), "---\ncategory: contract\n---\n# 飞书需求\n结算周期 T+1\n").unwrap();

        let overlays = vec![
            KbOverlay { dir: team_dir, root_label: "@team".into(), source_kind: "team".into(), scope: "团队公共层".into(), path_prefix: String::new() },
            KbOverlay { dir: proj_dir, root_label: "@hub".into(), source_kind: "hub".into(), scope: String::new(), path_prefix: String::new() },
        ];

        // 1. 新成员未克隆本机仓库（local_root = None）：可完整检索与问答授权项目文档 + @team + @feishu
        let remote_entries = list_with_overlays(None, &overlays);
        assert_eq!(remote_entries.len(), 3);
        let qa = retrieve_for_qa_with_overlays(None, &overlays, "结算周期 T+1", None, 4);
        assert!(qa.citations.iter().any(|c| c.path == "@feishu/spec.md"));
        assert!(read_doc_with_overlays(None, &overlays, "@feishu/spec.md").unwrap().contains("结算周期 T+1"));

        // 2. 已克隆成员（local_root = Some(&r.0)）：本机 docs/overview.md 优先，同时自动合入 @team 与 @feishu
        let merged = list_with_overlays(Some(&r.0), &overlays);
        let ov_text = read_doc_with_overlays(Some(&r.0), &overlays, "docs/overview.md").unwrap();
        assert!(ov_text.contains("本机已提交内容"));
        assert!(!ov_text.contains("远端旧版本"));
        assert!(merged.iter().any(|e| e.path == "@team/rules/coding.md"));
        assert!(merged.iter().any(|e| e.path == "@feishu/spec.md"));
    }
}

// ---------------------------------------------------------------- M4: 脱敏推送扫描 & 两级共享知识库镜像融合

/// 共享知识库外部镜像叠加层（团队公共层 `@team` / 项目镜像 / 跨项目参考契约）。
#[derive(Debug, Clone)]
pub struct KbOverlay {
    pub dir: PathBuf,
    pub root_label: String,
    pub source_kind: String,
    pub scope: String,
    pub path_prefix: String,
}

/// 团队中心共享知识库镜像根目录（`<data_dir>/hub-kb/<space_id>`）。
pub fn hub_kb_mirror_root(data_dir: &Path, space_id: &str) -> PathBuf {
    data_dir.join("hub-kb").join(space_id)
}

/// 团队公共层共享知识库目录（`<data_dir>/hub-kb/<space_id>/_team`）。
pub fn hub_kb_team_dir(data_dir: &Path, space_id: &str) -> PathBuf {
    hub_kb_mirror_root(data_dir, space_id).join("_team")
}

/// 团队项目共享知识库目录（`<data_dir>/hub-kb/<space_id>/<hub_project_id>`）。
pub fn hub_kb_project_dir(data_dir: &Path, space_id: &str, hub_project_id: &str) -> PathBuf {
    hub_kb_mirror_root(data_dir, space_id).join(hub_project_id)
}

/// 团队项目跨环境共享层目录（`<data_dir>/hub-kb/<space_id>/<hub_project_id>/_shared`）。
pub fn hub_kb_project_shared_dir(data_dir: &Path, space_id: &str, hub_project_id: &str) -> PathBuf {
    hub_kb_project_dir(data_dir, space_id, hub_project_id).join("_shared")
}

/// 团队项目指定环境快照目录（`<data_dir>/hub-kb/<space_id>/<hub_project_id>/envs/<env_key>`）。
pub fn hub_kb_project_env_dir(data_dir: &Path, space_id: &str, hub_project_id: &str, env_key: &str) -> PathBuf {
    hub_kb_project_dir(data_dir, space_id, hub_project_id).join("envs").join(env_key)
}

/// 列出本地镜像目录中已拉取的环境标识（按字母排序）。
pub fn list_local_mirror_envs(data_dir: &Path, space_id: &str, hub_project_id: &str) -> Vec<String> {
    let envs_dir = hub_kb_project_dir(data_dir, space_id, hub_project_id).join("envs");
    let Ok(rd) = std::fs::read_dir(&envs_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for ent in rd.flatten() {
        if ent.path().is_dir() {
            let name = ent.file_name().to_string_lossy().to_string();
            if !name.is_empty() && !name.starts_with('.') {
                out.push(name);
            }
        }
    }
    out.sort();
    out
}

/// 本地 SQLite `meta` 中记录的团队项目默认环境键名。
pub fn project_default_env_meta_key(hub_project_id: &str) -> String {
    format!("hub_project_default_env:{hub_project_id}")
}

fn sanitize_env_key_opt(raw: Option<&str>) -> Option<String> {
    let k = raw.map(str::trim).filter(|s| !s.is_empty())?.to_ascii_lowercase();
    if k.len() < 2
        || k.len() > 24
        || matches!(k.as_str(), "_team" | "_shared" | "envs" | "all" | "default" | "local")
        || !k.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        || !k.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
    {
        return None;
    }
    Some(k)
}

/// 本机项目级辅助知识库目录（`<data_dir>/project-kb/<project_id>`），用于免仓库项目的飞书同步文档镜像。
pub fn project_local_kb_dir(data_dir: &Path, project_id: &str) -> PathBuf {
    data_dir.join("project-kb").join(project_id)
}

/// 项目归并后，把旧项目的本机飞书镜像移到现项目目录；同名文件保留在原处，不覆盖。
pub fn adopt_merged_kb_dirs(data_dir: &Path, merged: &[(String, String)]) {
    fn move_into(from: &Path, to: &Path) {
        let Ok(entries) = std::fs::read_dir(from) else { return };
        for e in entries.flatten() {
            let target = to.join(e.file_name());
            if !target.exists() {
                let _ = std::fs::create_dir_all(to);
                let _ = std::fs::rename(e.path(), &target);
            } else if e.path().is_dir() {
                move_into(&e.path(), &target);
            }
        }
        // 仅在已搬空时成功
        let _ = std::fs::remove_dir(from);
    }
    for (old, now) in merged {
        move_into(&project_local_kb_dir(data_dir, old), &project_local_kb_dir(data_dir, now));
    }
}

/// 解析后的项目知识库上下文（融合可选本机仓库、团队共享层、个人飞书同步镜像与 Apifox 接口摘要）。
pub struct ProjectKbContext {
    pub local_root: Option<PathBuf>,
    pub overlays: Vec<KbOverlay>,
    pub cwd: PathBuf,
    pub project_name: String,
}

/// 统一构建项目知识库检索上下文（默认环境 / 本地工作区）。
pub fn context_for_project(
    data_dir: &Path,
    store: &devpulse_core::Store,
    project_id: &str,
    extra_project_ids: &[String],
) -> Res<ProjectKbContext> {
    context_for_project_env(data_dir, store, project_id, extra_project_ids, None)
}

/// 统一构建项目知识库检索上下文（贯穿 `env_key`）：
/// - 当 `env_key` 显式指定为具体环境（如 `Some("prod")` / `Some("test")`）时，仅加载该环境镜像 `envs/<env_key>/`
///   与跨环境 `_shared/` 及 `@team/`，且不以本机工作区文件遮蔽远端环境快照；
/// - 当 `env_key` 为 `None` 时：有仓成员优先本机工作区并叠加 `_shared/` 与默认环境镜像；免仓库成员自动读取项目默认环境镜像与 `_shared/`。
pub fn context_for_project_env(
    data_dir: &Path,
    store: &devpulse_core::Store,
    project_id: &str,
    extra_project_ids: &[String],
    env_key: Option<&str>,
) -> Res<ProjectKbContext> {
    let proj = store.get_project(project_id).map_err(|e| e.to_string())?;
    let explicit_env = sanitize_env_key_opt(env_key);
    let raw_local_root = proj
        .local_path
        .as_deref()
        .map(PathBuf::from)
        .filter(|p| p.is_dir());
    // 显式切换到某个 Hub 环境快照查看/检索/问答时，不让本地工作区文件覆盖目标环境快照
    let local_root = if explicit_env.is_some() { None } else { raw_local_root };
    let mut overlays = Vec::new();
    let space_is_team = store
        .get_space(&proj.project.space_id)
        .ok()
        .is_some_and(|sp| sp.kind == devpulse_core::model::SpaceKind::Team);

    let push_hub_project_overlays = |overlays: &mut Vec<KbOverlay>,
                                     fallback_cwd: &mut Option<PathBuf>,
                                     space_id: &str,
                                     hpid: &str,
                                     wanted_env: Option<&str>,
                                     root_label: &str,
                                     scope_label: &str,
                                     path_prefix: &str| {
        let pdir = hub_kb_project_dir(data_dir, space_id, hpid);
        let shared_dir = hub_kb_project_shared_dir(data_dir, space_id, hpid);
        let envs_root = pdir.join("envs");
        let has_structured = shared_dir.is_dir() || envs_root.is_dir();

        if has_structured {
            let resolved_env = wanted_env
                .map(str::to_string)
                .or_else(|| {
                    store
                        .meta_get(&project_default_env_meta_key(hpid))
                        .ok()
                        .flatten()
                        .and_then(|s| sanitize_env_key_opt(Some(&s)))
                        .filter(|ek| hub_kb_project_env_dir(data_dir, space_id, hpid, ek).is_dir())
                })
                .or_else(|| list_local_mirror_envs(data_dir, space_id, hpid).into_iter().next());

            if let Some(ref ek) = resolved_env {
                let edir = hub_kb_project_env_dir(data_dir, space_id, hpid, ek);
                if fallback_cwd.is_none() {
                    let _ = std::fs::create_dir_all(&edir);
                    *fallback_cwd = Some(edir.clone());
                }
                overlays.push(KbOverlay {
                    dir: edir,
                    root_label: root_label.to_string(),
                    source_kind: "hub".into(),
                    scope: scope_label.to_string(),
                    path_prefix: path_prefix.to_string(),
                });
            }
            if fallback_cwd.is_none() {
                let _ = std::fs::create_dir_all(&shared_dir);
                *fallback_cwd = Some(shared_dir.clone());
            }
            overlays.push(KbOverlay {
                dir: shared_dir,
                root_label: root_label.to_string(),
                source_kind: "hub".into(),
                scope: scope_label.to_string(),
                path_prefix: path_prefix.to_string(),
            });
        } else {
            if fallback_cwd.is_none() {
                let _ = std::fs::create_dir_all(&pdir);
                *fallback_cwd = Some(pdir.clone());
            }
            overlays.push(KbOverlay {
                dir: pdir,
                root_label: root_label.to_string(),
                source_kind: "hub".into(),
                scope: scope_label.to_string(),
                path_prefix: path_prefix.to_string(),
            });
        }
    };

    let mut fallback_cwd = local_root.clone();
    if space_is_team {
        let team_dir = hub_kb_team_dir(data_dir, &proj.project.space_id);
        overlays.push(KbOverlay {
            dir: team_dir,
            root_label: "@team".into(),
            source_kind: "team".into(),
            scope: "团队公共层".into(),
            path_prefix: String::new(),
        });
        if let Some(ref hpid) = proj.project.hub_project_id {
            push_hub_project_overlays(
                &mut overlays,
                &mut fallback_cwd,
                &proj.project.space_id,
                hpid,
                explicit_env.as_deref(),
                "@hub",
                "",
                "",
            );
        }
        // 跨授权项目参考（严格限定在同一 Team Space 内，且只挂目标项目默认环境 + 共享层）
        for raw_extra in extra_project_ids {
            let epid = raw_extra.trim();
            if epid.is_empty() || epid == project_id {
                continue;
            }
            if let Ok(ep) = store.get_project(epid)
                && ep.project.space_id == proj.project.space_id
                && let Some(ref ehpid) = ep.project.hub_project_id
            {
                let label = format!("@ref/{}", ep.project.name);
                let prefix = format!("{label}/");
                let mut ignored_cwd = Some(PathBuf::new());
                push_hub_project_overlays(
                    &mut overlays,
                    &mut ignored_cwd,
                    &ep.project.space_id,
                    ehpid,
                    None,
                    &label,
                    &ep.project.name,
                    &prefix,
                );
            }
        }
    }

    // 本机项目级飞书同步镜像（免仓库时 FeishuService 同步写入 `<data_dir>/project-kb/<project_id>/docs/feishu/*.md`）
    let local_kb_dir = project_local_kb_dir(data_dir, project_id);
    if local_kb_dir.is_dir() {
        overlays.push(KbOverlay {
            dir: local_kb_dir.clone(),
            root_label: "@feishu".into(),
            source_kind: "feishu".into(),
            scope: String::new(),
            path_prefix: String::new(),
        });
        if fallback_cwd.is_none() {
            fallback_cwd = Some(local_kb_dir);
        }
    }

    // 项目级 Apifox 摘要（按逻辑 project_id 索引，免仓库项目也能导入并在检索/问答/派活中命中）
    overlays.push(KbOverlay {
        dir: PathBuf::new(),
        root_label: "@apifox".into(),
        source_kind: "apifox_project".into(),
        scope: project_id.to_string(),
        path_prefix: String::new(),
    });

    // 标准插件外部知识库源虚拟叠加层（@plugin/<slug>/*.md，仅存本机，不污染 Git 仓库与同步日志）
    overlays.extend(crate::plugins::kb_overlays_for_project(
        data_dir,
        store,
        project_id,
    ));

    let cwd = fallback_cwd.unwrap_or_else(|| {
        let d = hub_kb_mirror_root(data_dir, &proj.project.space_id);
        let _ = std::fs::create_dir_all(&d);
        d
    });
    Ok(ProjectKbContext {
        local_root,
        overlays,
        cwd,
        project_name: proj.project.name,
    })
}

/// 判断项目是否存在真实有效的远端/虚拟知识库叠加层（`@team` / `@hub` / `@feishu` 实际含 Markdown 文件，或本机/项目级 `@apifox` 存在非空快照）。
/// 注意：`context_for_project` 会无条件附加 `apifox_project` 占位项与团队镜像目录路径，因此绝不可直接用 `!overlays.is_empty()` 判定。
pub fn has_effective_remote_overlays(local_root: Option<&Path>, overlays: &[KbOverlay]) -> bool {
    if let Some(root) = local_root
        && crate::apifox::load(root).is_some_and(|s| !s.docs.is_empty())
    {
        return true;
    }
    for ov in overlays {
        if ov.source_kind == "apifox_project" {
            if crate::apifox::load_by_project_id(&ov.scope).is_some_and(|s| !s.docs.is_empty()) {
                return true;
            }
            continue;
        }
        if ov.dir.is_dir() && overlay_dir_has_markdown(&ov.dir, 0) {
            return true;
        }
    }
    false
}

fn overlay_dir_has_markdown(dir: &Path, depth: usize) -> bool {
    if depth > 6 {
        return false;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_file() {
            if p.extension().and_then(|e| e.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("md")) {
                return true;
            }
        } else if p.is_dir() {
            let name = ent.file_name();
            let s = name.to_string_lossy();
            if !s.starts_with('.') && overlay_dir_has_markdown(&p, depth + 1) {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, Clone, Serialize)]
pub struct SyncableKbDoc {
    pub path: String,
    pub title: String,
    pub category: String,
    pub policy: String,
    pub tags: Vec<String>,
    pub covers: Vec<String>,
    pub content: String,
}

/// 客户端推 Hub 前的敏感路径与密钥扫描门禁（复用 `devpulse-core::sanitize` 多行状态机与连接串扫描，命中即 100% 阻断不离机）。
pub fn scan_secret_reason(path: &str, content: &str) -> Option<&'static str> {
    devpulse_core::sanitize::detect_secret_reason(path, content)
}

/// 从 `git ls-tree` 路径列表中零检出识别知识库根目录（`docs/` 与 `.ai/`，含深度 `<= 5` 的子项目）。
fn discover_kb_roots_from_paths(paths: &[String]) -> Vec<KbRoot> {
    const IGNORED: &[&str] = &[
        ".git", "node_modules", "target", "dist", "build", "out", "coverage",
        ".next", ".nuxt", ".output", ".venv", "venv", "__pycache__", "vendor",
        "third_party", ".gradle", ".mvn", ".idea", ".vscode", ".turbo", ".cache",
        ".devpulse", "worktrees", "Pods", "DerivedData", "tmp", "temp",
    ];
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for path in paths {
        let segs: Vec<&str> = path.split('/').collect();
        if segs.len() < 2 {
            continue;
        }
        // 在前 6 层目录段中查找第一个 docs / .ai 目录段（跳过隐藏目录与构建目录）
        for (idx, seg) in segs[..segs.len() - 1].iter().enumerate() {
            if idx > 5 {
                break;
            }
            let is_docs = seg.eq_ignore_ascii_case("docs");
            let is_ai = seg.eq_ignore_ascii_case(".ai");
            if is_docs || is_ai {
                let root_path = segs[..=idx].join("/");
                if seen.insert(root_path.clone()) {
                    let scope = if idx == 0 { String::new() } else { segs[..idx].join("/") };
                    out.push(KbRoot {
                        path: root_path,
                        kind: if is_ai { "ai".into() } else { "docs".into() },
                        scope,
                    });
                }
                break;
            }
            if seg.starts_with('.') || IGNORED.contains(seg) {
                break;
            }
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// 零检出采集指定 Git 引用/提交（如 `origin/main`、`origin/test` 或 40 位 SHA）中的 `docs/` 与 `.ai/` Markdown，
/// 经脱敏门禁过滤后返回 `(commit_sha, commit_at_ms, docs, blocked)`。
pub fn collect_committed_repo_kb_at_ref(
    root: &Path,
    commit_ref: &str,
) -> Res<(String, i64, Vec<SyncableKbDoc>, Vec<String>)> {
    let sha = git::run(root, &["rev-parse", "--verify", &format!("{}^{{commit}}", commit_ref.trim())])
        .map_err(|e| e.to_string())?;
    let commit_at_ms: i64 = git::run(root, &["show", "-s", "--format=%ct", &sha])
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0)
        .saturating_mul(1000);

    let all_paths = git::list_tree_paths(root, &sha).map_err(|e| e.to_string())?;
    let kb_roots = discover_kb_roots_from_paths(&all_paths);

    let mut docs = Vec::new();
    let mut blocked = Vec::new();
    for rel in all_paths {
        if !rel.to_ascii_lowercase().ends_with(".md") {
            continue;
        }
        let Some(kr) = find_root_for(&rel, &kb_roots) else {
            continue;
        };
        let content = match git::show_file_at_commit(root, &sha, &rel) {
            Ok(text) => text,
            Err(_) => continue,
        };
        if content.len() as u64 > MAX_FILE {
            continue;
        }
        if let Some(reason) = scan_secret_reason(&rel, &content) {
            blocked.push(format!("{rel}（{reason}）"));
            continue;
        }
        let parsed = parse(root, kr, rel.clone(), &content, 0);
        docs.push(SyncableKbDoc {
            path: rel,
            title: parsed.title,
            category: parsed.category,
            policy: parsed.policy,
            tags: parsed.tags,
            covers: parsed.covers,
            content,
        });
    }
    Ok((sha, commit_at_ms, docs, blocked))
}

/// 采集项目当前分支已提交（`HEAD`）的 `docs/` 与 `.ai/` Markdown，经脱敏门禁过滤后返回 `(head_commit, docs, blocked)`。
pub fn collect_committed_repo_kb(root: &Path) -> Res<(Option<String>, Vec<SyncableKbDoc>, Vec<String>)> {
    let head = git::head_commit(root);
    let st = project::docs_state(root);
    let mut docs = Vec::new();
    let mut blocked = Vec::new();

    for rel in st.files {
        let Some(kr) = find_root_for(&rel, &st.kb_roots) else {
            continue;
        };
        // 仅同步已提交至 HEAD 的版本（杜绝把未提交草稿或未跟踪凭据推到团队中心）
        let content = if head.is_some() {
            match git::run(root, &["show", &format!("HEAD:{rel}")]) {
                Ok(text) => text,
                Err(_) => continue,
            }
        } else {
            let p = root.join(&rel);
            if p.metadata().ok().is_none_or(|m| m.len() > MAX_FILE) {
                continue;
            }
            match std::fs::read_to_string(&p) {
                Ok(text) => text,
                Err(_) => continue,
            }
        };
        if content.len() as u64 > MAX_FILE {
            continue;
        }
        if let Some(reason) = scan_secret_reason(&rel, &content) {
            blocked.push(format!("{rel}（{reason}）"));
            continue;
        }
        let parsed = parse(root, kr, rel.clone(), &content, 0);
        docs.push(SyncableKbDoc {
            path: rel,
            title: parsed.title,
            category: parsed.category,
            policy: parsed.policy,
            tags: parsed.tags,
            covers: parsed.covers,
            content,
        });
    }
    Ok((head, docs, blocked))
}

fn walk_md_files(base: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let p = entry.path();
        if p.is_dir() {
            walk_md_files(base, &p, out);
        } else if p.is_file()
            && p.extension().and_then(|s| s.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("md"))
            && let Ok(rel) = p.strip_prefix(base)
        {
            let norm = rel.to_string_lossy().replace('\\', "/");
            if !norm.is_empty() {
                out.push((norm, p));
            }
        }
    }
}

fn load_with_overlays_state(
    local_root: Option<&Path>,
    overlays: &[KbOverlay],
) -> (project::DocsState, Vec<KbRoot>, Vec<Entry>) {
    let (mut st, mut roots, mut entries) = match local_root {
        Some(r) => load_with_state(r),
        None => (
            project::DocsState {
                has_docs_dir: false,
                has_ai_dir: false,
                has_kb_dirs: false,
                has_overview: false,
                has_changelog: false,
                has_agents_md: false,
                has_agent_rules: false,
                has_sop: false,
                kb_roots: Vec::new(),
                files: Vec::new(),
            },
            Vec::new(),
            Vec::new(),
        ),
    };
    let mut seen_paths: HashSet<String> = entries.iter().map(|e| e.path.clone()).collect();
    let mut seen_roots: HashSet<String> = roots.iter().map(|r| r.path.clone()).collect();

    for ov in overlays {
        if ov.source_kind == "apifox_project" {
            if let Some(snapshot) = crate::apifox::load_by_project_id(&ov.scope) {
                let kr = KbRoot { path: "@apifox".into(), kind: "apifox".into(), scope: String::new() };
                if seen_roots.insert("@apifox".to_string()) {
                    roots.push(kr.clone());
                }
                let base_dir = local_root.unwrap_or_else(|| Path::new("."));
                for (path, body) in snapshot.docs {
                    if !seen_paths.insert(path.clone()) {
                        continue;
                    }
                    let mut e = parse(base_dir, &kr, path, &body, snapshot.updated);
                    e.freshness = Freshness { state: "unlinked".into(), changed: Vec::new() };
                    entries.push(e);
                }
            }
            continue;
        }
        if !ov.dir.is_dir() {
            continue;
        }
        let mut files = Vec::new();
        walk_md_files(&ov.dir, &ov.dir, &mut files);
        let mut candidates: Vec<(String, PathBuf, KbRoot)> = Vec::new();
        for (rel, full) in files {
            let display_path = if ov.path_prefix.is_empty() {
                rel.clone()
            } else {
                format!("{}{rel}", ov.path_prefix)
            };
            // 本机 Git 文件优先：若本机已有同路径文档则跳过镜像副本
            if !seen_paths.insert(display_path.clone()) {
                continue;
            }
            let (root_path, source_kind) = if display_path.starts_with("@team/") {
                ("@team".to_string(), "team".to_string())
            } else if display_path.starts_with("@feishu/") {
                ("@feishu".to_string(), "feishu".to_string())
            } else if display_path.starts_with("@capsules/") {
                ("@capsules".to_string(), "capsule".to_string())
            } else {
                (ov.root_label.clone(), ov.source_kind.clone())
            };
            let kr = KbRoot {
                path: root_path.clone(),
                kind: source_kind,
                scope: ov.scope.clone(),
            };
            if seen_roots.insert(root_path) {
                roots.push(kr.clone());
            }
            candidates.push((display_path, full, kr));
        }

        let base_dir = local_root.unwrap_or(&ov.dir);
        let parse_cand = |(display_path, full, kr): &(String, PathBuf, KbRoot)| -> Option<Entry> {
            if full.metadata().ok()?.len() > MAX_FILE {
                return None;
            }
            let bytes = std::fs::read(full).ok()?;
            let mut e = parse(
                base_dir,
                kr,
                display_path.clone(),
                &String::from_utf8_lossy(&bytes),
                mtime(full).unwrap_or(0),
            );
            e.freshness = Freshness { state: "unlinked".into(), changed: Vec::new() };
            Some(e)
        };
        if candidates.len() <= 32 {
            for c in &candidates {
                if let Some(e) = parse_cand(c) {
                    entries.push(e);
                }
            }
        } else {
            let chunk = candidates.len().div_ceil(6).max(1);
            std::thread::scope(|s| {
                let handles: Vec<_> = candidates
                    .chunks(chunk)
                    .map(|part| s.spawn(move || part.iter().filter_map(parse_cand).collect::<Vec<_>>()))
                    .collect();
                for h in handles {
                    if let Ok(mut v) = h.join() {
                        entries.append(&mut v);
                    }
                }
            });
        }
    }

    let mut existing_roots: HashSet<String> = st.kb_roots.iter().map(|r| r.path.clone()).collect();
    for r in &roots {
        if existing_roots.insert(r.path.clone()) {
            st.kb_roots.push(r.clone());
        }
    }
    let mut existing_files: HashSet<String> = st.files.iter().cloned().collect();
    for e in &entries {
        if existing_files.insert(e.path.clone()) {
            st.files.push(e.path.clone());
        }
    }
    if !entries.is_empty() {
        st.has_kb_dirs = true;
    }

    (st, roots, entries)
}

fn load_with_overlays(local_root: Option<&Path>, overlays: &[KbOverlay]) -> (Vec<KbRoot>, Vec<Entry>) {
    let (_, roots, entries) = load_with_overlays_state(local_root, overlays);
    (roots, entries)
}

/// 单次扫描快速生成目录状态与条目快照（不做阻塞式 `git diff` 保鲜校验，适合大知识库首屏秒出）。
pub fn snapshot_fast_with_overlays(
    local_root: Option<&Path>,
    overlays: &[KbOverlay],
) -> (project::DocsState, Vec<Entry>) {
    let (st, _, mut entries) = load_with_overlays_state(local_root, overlays);
    for e in &mut entries {
        if !matches!(e.source_kind.as_str(), "docs" | "ai") || e.covers.is_empty() {
            e.freshness = Freshness { state: "unlinked".into(), changed: Vec::new() };
        } else {
            e.freshness = Freshness { state: "unknown".into(), changed: Vec::new() };
        }
    }
    (st, entries)
}

/// 融合本机与团队共享镜像的知识库目录状态（支持未克隆本机仓库的团队项目）。
pub fn docs_state_with_overlays(local_root: Option<&Path>, overlays: &[KbOverlay]) -> project::DocsState {
    load_with_overlays_state(local_root, overlays).0
}

/// 融合读取文档正文（本机优先，未命中则从授权共享镜像与项目级 Apifox 摘要读取，防路径穿越）。
pub fn read_doc_with_overlays(local_root: Option<&Path>, overlays: &[KbOverlay], rel: &str) -> Res<String> {
    if let Some(root) = local_root
        && let Ok(text) = project::read_doc(root, rel)
    {
        return Ok(text);
    }
    if rel.starts_with("@apifox/") {
        for ov in overlays {
            if ov.source_kind == "apifox_project"
                && let Some(mut snap) = crate::apifox::load_by_project_id(&ov.scope)
                && let Some(doc) = snap.docs.remove(rel)
            {
                return Ok(doc);
            }
        }
        return Err("接口已移除".into());
    }
    let clean = rel.trim().replace('\\', "/").trim_start_matches('/').to_string();
    if clean.is_empty() || clean.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
        return Err("文档路径非法".into());
    }
    for ov in overlays {
        if ov.source_kind == "apifox_project" {
            continue;
        }
        let sub = if ov.path_prefix.is_empty() {
            clean.as_str()
        } else if let Some(rest) = clean.strip_prefix(&ov.path_prefix) {
            rest
        } else {
            continue;
        };
        let p = ov.dir.join(sub);
        if p.is_file() {
            let canon_dir = ov.dir.canonicalize().map_err(|e| e.to_string())?;
            let canon_p = p.canonicalize().map_err(|e| e.to_string())?;
            if !canon_p.starts_with(&canon_dir) {
                return Err("文档路径越界".into());
            }
            return std::fs::read_to_string(&canon_p).map_err(|e| format!("读取共享文档失败：{e}"));
        }
    }
    Err(format!("找不到文档：{rel}"))
}

pub fn list_with_overlays(local_root: Option<&Path>, overlays: &[KbOverlay]) -> Vec<Entry> {
    let (roots, mut all) = load_with_overlays(local_root, overlays);
    if let Some(r) = local_root {
        let local_roots = project::discover_kb_roots(r);
        let mut local_part: Vec<Entry> = Vec::new();
        let mut remote_part: Vec<Entry> = Vec::new();
        for e in all {
            if matches!(e.source_kind.as_str(), "docs" | "ai") {
                local_part.push(e);
            } else {
                remote_part.push(e);
            }
        }
        mark_fresh(r, &local_roots, &mut local_part);
        all = local_part;
        all.extend(remote_part);
        let _ = roots;
    }
    all
}

pub fn search_with_overlays(local_root: Option<&Path>, overlays: &[KbOverlay], query: &str) -> Vec<Hit> {
    let terms: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_string).collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let (_, all) = load_with_overlays(local_root, overlays);
    let mut hits: Vec<(f64, Hit)> = Vec::new();
    for e in all {
        let (title, tags, path, body) = (
            e.title.to_lowercase(),
            e.tags.join(" ").to_lowercase(),
            e.path.to_lowercase(),
            e.body.to_lowercase(),
        );
        let mut score = 0.0;
        if !terms.iter().all(|t| {
            let n = body.matches(t.as_str()).count();
            let s = 8.0 * f64::from(u8::from(title.contains(t)))
                + 6.0 * f64::from(u8::from(tags.contains(t)))
                + 3.0 * f64::from(u8::from(path.contains(t)))
                + (n as f64).ln_1p();
            score += s;
            s > 0.0
        }) {
            continue;
        }
        let search_boost = match e.policy.as_str() {
            POLICY_PRIORITY => 1.25,
            POLICY_DEMOTED => 0.55,
            POLICY_SEARCH_ONLY => 0.80,
            _ => 1.0,
        };
        score *= search_boost;
        let best = e
            .body
            .lines()
            .enumerate()
            .map(|(i, l)| (terms.iter().filter(|t| l.to_lowercase().contains(t.as_str())).count(), i, l))
            .filter(|x| x.0 > 0)
            .max_by_key(|x| (x.0, std::cmp::Reverse(x.1)));
        let (line, snippet) = match best {
            Some((_, i, l)) => (Some(i + 1 + e.head_lines), around(l.trim(), &terms)),
            None => (None, e.summary.clone()),
        };
        hits.push((score, Hit { path: e.path, line, snippet, title: e.title, category: e.category }));
    }
    hits.sort_by(|a, b| b.0.total_cmp(&a.0));
    hits.into_iter().take(100).map(|h| h.1).collect()
}

pub fn relevant_with_overlays(local_root: Option<&Path>, overlays: &[KbOverlay], prompt: &str, limit: usize) -> Vec<Entry> {
    if prompt.trim().is_empty() || limit == 0 {
        return Vec::new();
    }
    let (roots, all) = load_with_overlays(local_root, overlays);
    relevant_from_entries(local_root, &roots, all, prompt, limit)
}

pub fn retrieve_for_qa_selected_with_overlays(
    local_root: Option<&Path>,
    overlays: &[KbOverlay],
    selected_paths: &[String],
    focus_path: Option<&str>,
    manual_paths: &[String],
) -> QaContext {
    retrieve_for_qa_selected_with_overlays_budgeted(
        local_root,
        overlays,
        selected_paths,
        focus_path,
        manual_paths,
        "",
        QA_TOTAL_BUDGET,
    )
}

pub fn retrieve_for_qa_selected_with_overlays_budgeted(
    local_root: Option<&Path>,
    overlays: &[KbOverlay],
    selected_paths: &[String],
    focus_path: Option<&str>,
    manual_paths: &[String],
    question: &str,
    char_budget: usize,
) -> QaContext {
    let (roots, all) = load_with_overlays(local_root, overlays);
    if all.is_empty() {
        return QaContext { total_entries: 0, citations: Vec::new(), context_markdown: String::new() };
    }
    let norm = |p: &str| p.trim().replace('\\', "/");
    let focus_norm = focus_path.map(norm).filter(|s| !s.is_empty());
    let manual_set: HashSet<String> = manual_paths.iter().map(|p| norm(p)).filter(|s| !s.is_empty()).collect();

    let mut seen: HashSet<String> = HashSet::new();
    let mut entries: Vec<Entry> = Vec::new();
    let mut reasons: Vec<&'static str> = Vec::new();
    for raw in selected_paths {
        if entries.len() >= QA_MANUAL_LIMIT {
            break;
        }
        let want = norm(raw);
        if want.is_empty() {
            continue;
        }
        let Some(found) = all.iter().find(|e| e.path == want || e.path == format!("docs/{want}")) else {
            continue;
        };
        if !seen.insert(found.path.clone()) {
            continue;
        }
        let is_manual = manual_set.contains(&found.path) || manual_set.contains(&want);
        let is_focus = focus_norm
            .as_deref()
            .is_some_and(|fp| found.path == fp || found.path == format!("docs/{fp}"));
        let reason = if is_manual {
            "manual"
        } else if is_focus {
            "focus"
        } else {
            "selected"
        };
        entries.push(found.clone());
        reasons.push(reason);
    }
    if let Some(r) = local_root
        && !entries.is_empty()
    {
        mark_fresh(r, &roots, &mut entries);
    }
    render_qa_context_budgeted(&all, &entries, &reasons, true, question, char_budget)
}

pub fn retrieve_for_qa_with_overlays(
    local_root: Option<&Path>,
    overlays: &[KbOverlay],
    question: &str,
    focus_path: Option<&str>,
    limit: usize,
) -> QaContext {
    retrieve_for_qa_with_overlays_budgeted(local_root, overlays, question, focus_path, limit, QA_TOTAL_BUDGET)
}

pub fn retrieve_for_qa_with_overlays_budgeted(
    local_root: Option<&Path>,
    overlays: &[KbOverlay],
    question: &str,
    focus_path: Option<&str>,
    limit: usize,
    char_budget: usize,
) -> QaContext {
    let limit = limit.clamp(1, 12);
    let (roots, all) = load_with_overlays(local_root, overlays);
    if all.is_empty() {
        return QaContext { total_entries: 0, citations: Vec::new(), context_markdown: String::new() };
    }
    let mut picked: Vec<(Entry, &'static str)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    fn push_entry(
        picked: &mut Vec<(Entry, &'static str)>,
        seen: &mut HashSet<String>,
        limit: usize,
        entry: &Entry,
        reason: &'static str,
    ) -> bool {
        if picked.len() >= limit || !seen.insert(entry.path.clone()) {
            return false;
        }
        picked.push((entry.clone(), reason));
        true
    }

    if let Some(fp) = focus_path.map(str::trim).filter(|s| !s.is_empty()) {
        let norm = fp.replace('\\', "/");
        if let Some(e) = all.iter().find(|e| e.path == norm || e.path == format!("docs/{norm}")) {
            push_entry(&mut picked, &mut seen, limit, e, "focus");
        }
    }

    let q = question.trim();
    let mut topic_hits = 0usize;
    if !q.is_empty() {
        let terms: Vec<String> = q.to_lowercase().split_whitespace().map(str::to_string).collect();
        if !terms.is_empty() {
            let mut exact: Vec<(f64, &Entry)> = Vec::new();
            for e in &all {
                let (title, tags, path, body) = (
                    e.title.to_lowercase(),
                    e.tags.join(" ").to_lowercase(),
                    e.path.to_lowercase(),
                    e.body.to_lowercase(),
                );
                let mut score = 0.0;
                if !terms.iter().all(|t| {
                    let n = body.matches(t.as_str()).count();
                    let s = 8.0 * f64::from(u8::from(title.contains(t)))
                        + 6.0 * f64::from(u8::from(tags.contains(t)))
                        + 3.0 * f64::from(u8::from(path.contains(t)))
                        + (n as f64).ln_1p();
                    score += s;
                    s > 0.0
                }) {
                    continue;
                }
                let boost = match e.policy.as_str() {
                    POLICY_PRIORITY => 1.25,
                    POLICY_DEMOTED => 0.60,
                    POLICY_SEARCH_ONLY => 0.85,
                    _ => 1.0,
                };
                exact.push((score * boost, e));
            }
            exact.sort_by(|a, b| b.0.total_cmp(&a.0));
            for (_, e) in exact.into_iter().take(limit) {
                if push_entry(&mut picked, &mut seen, limit, e, "search") {
                    topic_hits += 1;
                }
            }
        }

        let want = tokens(q);
        if !want.is_empty() && picked.len() < limit {
            let bags: Vec<(HashSet<String>, HashSet<String>)> = all
                .iter()
                .map(|e| {
                    (
                        tokens(&format!("{} {} {} {} {}", e.title, e.tags.join(" "), e.path, e.covers.join(" "), e.scope)),
                        tokens(&e.body),
                    )
                })
                .collect();
            let idf: HashMap<&String, f64> = want
                .iter()
                .map(|t| {
                    let df = bags.iter().filter(|(h, b)| h.contains(t) || b.contains(t)).count();
                    (t, (1.0 + all.len() as f64 / (1.0 + df as f64)).ln())
                })
                .collect();
            let target_scopes = detect_target_scopes(&all, q, &want);
            let mut scored: Vec<(f64, &Entry)> = Vec::new();
            for (e, (head, body)) in all.iter().zip(&bags) {
                let h: Vec<&String> = want.iter().filter(|t| head.contains(*t)).collect();
                let b: Vec<&String> = want.iter().filter(|t| body.contains(*t)).collect();
                let scope_hit = !e.scope.is_empty() && target_scopes.contains_key(&e.scope);
                let qualified = match e.policy.as_str() {
                    POLICY_SEARCH_ONLY => !h.is_empty() || b.len() >= 3,
                    POLICY_DEMOTED => !h.is_empty() || b.len() >= 4,
                    _ => !h.is_empty() || b.len() >= 2 || (scope_hit && !b.is_empty()),
                };
                if !qualified {
                    continue;
                }
                let raw = h.iter().map(|t| 4.0 * idf[t]).sum::<f64>() + b.iter().map(|t| idf[t]).sum::<f64>();
                let scope_bonus = if scope_hit { 2.5 } else { 0.0 };
                let eff_weight = match e.policy.as_str() {
                    POLICY_SEARCH_ONLY => 0.75,
                    _ => f64::from(e.weight).max(0.25),
                };
                scored.push(((raw + scope_bonus) * eff_weight, e));
            }
            scored.sort_by(|a, b| b.0.total_cmp(&a.0));
            let best = scored.first().map(|x| x.0).unwrap_or(0.0);
            let floor = best * 0.25;
            for (sc, e) in scored {
                if sc < floor {
                    break;
                }
                if push_entry(&mut picked, &mut seen, limit, e, "relevant") {
                    topic_hits += 1;
                }
            }
        }
    }

    let overview_target = if topic_hits == 0 { limit.min(6) } else { limit.min(4) };
    if picked.len() < overview_target {
        let mut fallback: Vec<(u8, f32, i64, &Entry)> = all
            .iter()
            .filter(|e| e.policy != POLICY_SEARCH_ONLY && !seen.contains(&e.path))
            .map(|e| {
                let low = e.path.to_lowercase();
                let tier = if low == "docs/overview.md" || low.ends_with("/overview.md") {
                    0
                } else if low == ".ai/agent_rules.md" || (e.policy == POLICY_PRIORITY && e.category == "rule" && e.scope.is_empty()) {
                    1
                } else if e.policy == POLICY_PRIORITY {
                    2
                } else if matches!(e.category.as_str(), "architecture" | "contract" | "decision") {
                    3
                } else if e.policy == POLICY_NORMAL {
                    4
                } else {
                    5
                };
                (tier, e.weight, e.updated_at, e)
            })
            .collect();
        fallback.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.total_cmp(&a.1)).then_with(|| b.2.cmp(&a.2)));
        for (_, _, _, e) in fallback {
            if picked.len() >= overview_target {
                break;
            }
            push_entry(&mut picked, &mut seen, limit, e, "overview");
        }
    }

    let reasons: Vec<&'static str> = picked.iter().map(|(_, r)| *r).collect();
    let mut entries: Vec<Entry> = picked.into_iter().map(|(e, _)| e).collect();
    if let Some(r) = local_root {
        mark_fresh(r, &roots, &mut entries);
    }
    render_qa_context_budgeted(&all, &entries, &reasons, false, question, char_budget)
}

/// 为需求拆解（INJ-04）按 PRD 词元筛选 Top-10 架构/契约索引与精简 overview 模块表（不含流水/快照）。
pub fn select_decompose_context(
    local_root: Option<&Path>,
    overlays: &[KbOverlay],
    prd_text: &str,
    max_index_items: usize,
    overview_max_tokens: usize,
    index_max_tokens: usize,
) -> (Option<String>, Vec<(String, String, String)>) {
    let (_, all) = load_with_overlays(local_root, overlays);
    if all.is_empty() {
        return (None, Vec::new());
    }
    let overview_snippet = all
        .iter()
        .find(|e| is_overview_entry(e) && e.scope.is_empty() && e.policy != POLICY_SEARCH_ONLY)
        .or_else(|| all.iter().find(|e| is_overview_entry(e) && e.policy != POLICY_SEARCH_ONLY))
        .map(|e| extract_overview_anchor(&e.body, overview_max_tokens).0)
        .filter(|s| !s.trim().is_empty());

    let want = tokens(prd_text);
    let mut scored: Vec<(f64, &Entry)> = Vec::new();
    for e in &all {
        if is_overview_entry(e) || e.policy == POLICY_SEARCH_ONLY || e.policy == POLICY_DEMOTED {
            continue;
        }
        if !matches!(e.category.as_str(), "architecture" | "contract" | "decision") {
            continue;
        }
        let head = tokens(&format!("{} {} {} {} {}", e.title, e.tags.join(" "), e.path, e.covers.join(" "), e.scope));
        let body = tokens(&e.summary);
        let mut sc = 0.0;
        for t in &want {
            if head.contains(t) {
                sc += 4.0;
            } else if body.contains(t) {
                sc += 1.0;
            }
        }
        // 架构与契约给予轻度基线分，确保即使 PRD 措辞偏业务也能带出核心架构索引
        let base = if e.category == "architecture" { 0.4 } else if e.category == "contract" { 0.3 } else { 0.1 };
        scored.push((sc + base, e));
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.path.cmp(&b.1.path)));

    let mut picked = Vec::new();
    let mut used_tok = 0usize;
    for (_, e) in scored.into_iter().take(max_index_items) {
        let line = format!("- `{}`：{}（{}）", e.path, e.title, category_label(&e.category));
        let tok = estimate_tokens(&line);
        if used_tok + tok > index_max_tokens && !picked.is_empty() {
            break;
        }
        used_tok += tok;
        picked.push((e.path.clone(), e.title.clone(), e.category.clone()));
    }
    (overview_snippet, picked)
}

// ---------------------------------------------------------------- L0–L3 分层上下文注入与预算管理（INJ-01 / INJ-02）

pub use crate::agents::ExplorerTier;

/// 旧版默认 L0/L1 预算（用于老配置平滑迁移判定）。
pub const LEGACY_DEFAULT_L0_TARGET_TOKENS: usize = 2500;
pub const LEGACY_DEFAULT_L1_TARGET_TOKENS: usize = 1500;
pub const LEGACY_DEFAULT_L0_MAX_TOKENS: usize = 4000;
pub const LEGACY_DEFAULT_L1_MAX_TOKENS: usize = 2500;
pub const LEGACY_FIRST_TURN_MAX_TOKENS: usize = 6500;

/// 分级注入新默认与硬顶常量（见 docs/plan-injection-optimization.md §3.1）。
pub const DEFAULT_L0_TARGET_TOKENS: usize = 800;
pub const DEFAULT_L0_MAX_TOKENS: usize = 1800;
pub const DEFAULT_L1_TARGET_TOKENS: usize = 400;
pub const DEFAULT_L1_MAX_TOKENS: usize = 1000;
pub const DEFAULT_FIRST_TURN_TARGET_TOKENS: usize = 1200;
pub const DEFAULT_FIRST_TURN_MAX_TOKENS: usize = 2500;
pub const L1_GUARDRAIL_MAX_TOKENS: usize = 250;
pub const L1_GUARDRAIL_MAX_ITEMS: usize = 5;
pub const KB_MCP_SCHEMA_TOKENS: usize = 750;
pub const DEFAULT_L2_SEARCH_MAX_TOKENS: usize = 2000;
pub const DEFAULT_L2_READ_MAX_TOKENS: usize = 2500;
pub const DEFAULT_L3_TOOL_FOLD_TOKENS: usize = 1500;
pub const DEFAULT_L3_COMPACT_THRESHOLD_PCT: u8 = 75;
const L0_OVERVIEW_MAX_TOKENS: usize = 350;

/// 五档零 Token 任务画像（INJ-01）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskProfile {
    /// 只读定位（不改代码）
    Locate,
    /// 明确小改（单端、锚点清晰或单点微调）
    SmallEdit,
    /// 常规 / 跨模块改代码
    #[default]
    StandardEdit,
    /// 知识问答 / 架构与流程梳理
    KnowledgeQa,
    /// 需求拆解（PRD -> 标准需求条目）
    RequirementSplit,
}

impl TaskProfile {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Locate => "locate",
            Self::SmallEdit => "small_edit",
            Self::StandardEdit => "standard_edit",
            Self::KnowledgeQa => "knowledge_qa",
            Self::RequirementSplit => "requirement_split",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Locate => "只读定位",
            Self::SmallEdit => "明确小改",
            Self::StandardEdit => "常规改码",
            Self::KnowledgeQa => "知识问答",
            Self::RequirementSplit => "需求拆解",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "locate" => Some(Self::Locate),
            "small_edit" | "small" => Some(Self::SmallEdit),
            "standard_edit" | "standard" => Some(Self::StandardEdit),
            "knowledge_qa" | "qa" => Some(Self::KnowledgeQa),
            "requirement_split" | "decompose" => Some(Self::RequirementSplit),
            _ => None,
        }
    }
}

/// 零 Token 纯 Rust 词法/结构任务档位分类器（< 0.2ms，见 §2.2 优先级）。
pub fn classify_task_profile(
    prompt: &str,
    read_only: bool,
    has_requirement_link: bool,
    is_capsule_relay: bool,
    matched_scope_count: usize,
) -> TaskProfile {
    let trimmed = prompt.trim();
    let low = trimmed.to_lowercase();
    let char_len = trimmed.chars().count();

    // 1. RequirementSplit（需求拆解）
    let split_kw = ["拆解需求", "需求拆解", "拆成任务", "拆成条目", "拆分需求", "提取验收标准"];
    let prd_cue = char_len >= 200
        || low.contains("prd")
        || trimmed.contains("飞书")
        || trimmed.contains("验收标准")
        || trimmed.contains("需求文档");
    if split_kw.iter().any(|k| trimmed.contains(k)) && prd_cue {
        return TaskProfile::RequirementSplit;
    }

    // 2. KnowledgeQa（知识问答：未要求改代码且不含故障/修改信号词）
    let edit_or_fault_signals = [
        "报错", "异常", "崩溃", "不生效", "失败", "无法", "打不开", "白屏", "卡死", "超时",
        "修复", "修一下", "修个", "改成", "改为", "修改", "新增", "添加", "增加", "删除", "去掉",
        "移除", "调整样式", "重构", "实现一下", "帮我写", "加上", "补一个", "补齐", "升级", "迁移",
        "排查", "定位一下", "只定位", "先别改", "不要改",
        "panic", "error", "exception", "crash", "fix ", "refactor", "implement", "migrate",
    ];
    let qa_signals = [
        "是什么", "有哪些", "怎么实现", "如何实现", "怎么工作", "如何工作", "什么原理",
        "梳理流程", "流程是什么", "架构总结", "接口入参", "接口文档", "为什么这么设计",
        "介绍一下", "总结一下", "概述", "说明一下", "文档里", "知识库", "设计思路",
        "整体架构", "核心流程", "负责什么", "有什么区别", "关系是什么",
    ];
    let has_edit_or_fault = edit_or_fault_signals.iter().any(|k| low.contains(k));
    let has_qa_signal = qa_signals.iter().any(|k| trimmed.contains(k));
    if !has_edit_or_fault && has_qa_signal && !is_capsule_relay {
        return TaskProfile::KnowledgeQa;
    }

    // 3. Locate（只读定位）
    let locate_signals = [
        "只定位", "先别改", "不要改", "别改代码", "仅分析", "只读分析", "排查原因", "排查一下",
        "在哪个文件", "哪个文件", "定位一下", "找一下在哪", "帮我查一下原因", "分析原因", "看下为什么",
        "只看不改", "先分析", "locate", "read-only", "readonly",
    ];
    if read_only || locate_signals.iter().any(|k| low.contains(k)) {
        return TaskProfile::Locate;
    }

    // 4. SmallEdit（明确小改）
    let complex_edit_signals = [
        "重构", "架构", "迁移", "新增模块", "新模块", "跨端", "数据库表", "表结构",
        "重做", "全面", "整体改造", "从零", "多端", "全量替换", "schema", "migration", "refactor",
    ];
    let is_complex = has_requirement_link
        || is_capsule_relay
        || matched_scope_count >= 2
        || complex_edit_signals.iter().any(|k| low.contains(k));

    if !is_complex {
        let has_code_anchor = has_explicit_code_anchor(trimmed);
        let small_edit_signals = [
            "改文案", "文案", "提示语", "调样式", "样式", "颜色", "间距", "对齐", "按钮",
            "图标", "补单字段", "加个字段", "加字段", "校验", "字段", "单点", "小改", "微调",
            "拼写", "默认值", "开关", "tooltip", "padding", "margin", "typo", "css", "label",
        ];
        let has_small_signal = small_edit_signals.iter().any(|k| low.contains(k))
            || (char_len <= 120 && (trimmed.contains("修") || trimmed.contains("改") || low.contains("fix")));
        if has_code_anchor || has_small_signal {
            return TaskProfile::SmallEdit;
        }
    }

    // 5. StandardEdit（常规/跨模块改代码）
    TaskProfile::StandardEdit
}

static CODE_PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:[\w.-]+/)+[\w.-]+\.(?:rs|ts|tsx|js|jsx|go|py|vue|css|scss|html|sql|json|toml|yaml|yml|md|java|kt|swift|c|cpp|h)\b").unwrap()
});
static CODE_FILE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b[\w-]+\.(?:rs|ts|tsx|js|jsx|go|py|vue|css|scss|sql|toml|yaml|yml)\b").unwrap()
});
static CODE_SYMBOL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"`[A-Za-z_][A-Za-z0-9_:.-]{2,}`|\b[a-z]+_[a-z0-9_]{2,}\b|\b[A-Z][a-z]+[A-Z][A-Za-z0-9]*\b|:\d{1,5}\b").unwrap()
});

fn has_explicit_code_anchor(prompt: &str) -> bool {
    CODE_PATH_RE.is_match(prompt) || CODE_FILE_RE.is_match(prompt) || CODE_SYMBOL_RE.is_match(prompt)
}

fn is_generic_stop_word(token: &str) -> bool {
    matches!(
        token,
        "项目" | "模块" | "接口" | "页面" | "功能" | "配置" | "系统" | "服务" | "代码" | "文件"
            | "问题" | "修复" | "修改" | "更新" | "新增" | "支持" | "处理" | "使用" | "需要" | "进行"
            | "检查" | "确认" | "优化" | "调整" | "实现" | "方案" | "逻辑" | "数据" | "状态" | "信息"
            | "内容" | "目前" | "现在" | "一下" | "帮我" | "查看" | "看看" | "分析" | "定位" | "排查"
            | "code" | "file" | "fix" | "update" | "add" | "test" | "bug" | "error" | "data"
            | "api" | "page" | "config" | "module" | "service" | "system" | "project" | "feature"
    )
}

/// 检查提示词是否直接命中文档 `covers` 声明的代码路径/文件名。
fn prompt_hits_covers(e: &Entry, prompt: &str) -> bool {
    if e.covers.is_empty() {
        return false;
    }
    let prompt_low = prompt.to_lowercase().replace('\\', "/");
    let extracted_paths: Vec<String> = CODE_PATH_RE
        .find_iter(&prompt_low)
        .map(|m| m.as_str().trim_start_matches("./").to_string())
        .collect();
    let extracted_files: Vec<String> = CODE_FILE_RE
        .find_iter(&prompt_low)
        .map(|m| m.as_str().to_string())
        .collect();

    for cov in &e.covers {
        let c = cov.trim().replace('\\', "/").trim_start_matches("./").to_lowercase();
        if c.is_empty() {
            continue;
        }
        if prompt_low.contains(&c) {
            return true;
        }
        let c_trimmed = c.trim_end_matches('/');
        for p in &extracted_paths {
            if p == c_trimmed || p.starts_with(&format!("{c_trimmed}/")) || c_trimmed.ends_with(&format!("/{p}")) {
                return true;
            }
        }
        if let Some(fname) = c_trimmed.rsplit('/').next().filter(|f| f.contains('.')) {
            if extracted_files.iter().any(|ef| ef == fname) {
                return true;
            }
        }
    }
    false
}

fn char_3grams(text: &str) -> HashSet<String> {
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

/// 根规则被本机 Agent 原生文件覆盖的精细判定结果（修复 Opus D2/D3 与 Carbon 章节级去重）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeRuleCoverage {
    /// 同一文件，或全部实质章节已被本机实际加载的原生规则覆盖（安全跳过全文）。
    ExactOrFull { native_source: String },
    /// 原生规则仅提及了路径（如 `.ai/AGENT_RULES.md`）而未包含正文：不得静默丢弃，改注入 ~25 tok 必读指针。
    MentionedPathOnly { native_source: String },
    /// 仅部分 `## ` 章节重合：剔除重复章节，仅注入缺失章节。
    PartialOverlap {
        native_source: String,
        remaining_body: String,
        removed_sections: usize,
    },
    /// 未被当前 Agent 实际加载的原生规则覆盖，照常按预算注入。
    NotCovered,
}

/// 按 `## ` 二级标题将 Markdown 切分为独立章节块（保留前置标题/导语）。
pub fn split_markdown_sections(body: &str) -> Vec<String> {
    let mut sections: Vec<String> = Vec::new();
    let mut cur: Vec<&str> = Vec::new();
    let mut in_fence = false;
    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        }
        if !in_fence && line.starts_with("## ") && !cur.is_empty() {
            let chunk = cur.join("\n").trim().to_string();
            if !chunk.is_empty() {
                sections.push(chunk);
            }
            cur.clear();
        }
        cur.push(line);
    }
    let tail = cur.join("\n").trim().to_string();
    if !tail.is_empty() {
        sections.push(tail);
    }
    sections
}

/// 精细检测根规则文档是否已被当前 Agent **实际加载**的原生规则文件覆盖（Opus D2/D3 + Carbon 章节级去重）。
/// - 严格按各 Agent 真实加载语义读取文件（Codex 不认 `CLAUDE.md`；Claude 并存时不认 `AGENTS.md`；未知 Agent 不跳过）；
/// - 仅在全文覆盖（≥85% / 全部实质章节 ≥75%）时返回 `ExactOrFull`；
/// - 仅提及路径时返回 `MentionedPathOnly`（改注 ~25 tok 必读指针，不静默丢规则）；
/// - 多章节部分重合时返回 `PartialOverlap`（仅补缺失章节）；
/// - 子项目深层 `<end>/.ai/AGENT_RULES.md` 绝不因根规则跳过。
pub fn detect_native_rule_coverage_detailed(
    agent_id: &str,
    local_root: &Path,
    entry_path: &str,
    entry_scope: &str,
    entry_category: &str,
    entry_body: &str,
    codex_instruction_sources: Option<&[String]>,
) -> NativeRuleCoverage {
    if !entry_scope.is_empty() || entry_category != "rule" {
        return NativeRuleCoverage::NotCovered;
    }
    let loaded_files =
        crate::agents::resolve_actual_native_rule_paths(agent_id, local_root, codex_instruction_sources);
    if loaded_files.is_empty() {
        return NativeRuleCoverage::NotCovered;
    }

    let norm_entry = entry_path.trim().replace('\\', "/").to_lowercase();
    let entry_file_name = norm_entry.rsplit('/').next().unwrap_or(&norm_entry);

    let mut loaded_texts: Vec<(String, String)> = Vec::new();
    for (rel, abs) in loaded_files {
        if rel.to_lowercase() == norm_entry {
            return NativeRuleCoverage::ExactOrFull { native_source: rel };
        }
        let Ok(bytes) = std::fs::read(&abs) else { continue };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else { continue };
        if text.trim().is_empty() {
            continue;
        }
        loaded_texts.push((rel, text));
    }
    if loaded_texts.is_empty() {
        return NativeRuleCoverage::NotCovered;
    }

    let combined_native: String = loaded_texts
        .iter()
        .map(|(_, t)| t.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let source_label = loaded_texts
        .iter()
        .map(|(r, _)| r.as_str())
        .collect::<Vec<_>>()
        .join("、");
    let native_grams = char_3grams(&combined_native);
    let entry_grams = char_3grams(entry_body);

    if !entry_grams.is_empty() && !native_grams.is_empty() {
        let doc_overlap = entry_grams.iter().filter(|g| native_grams.contains(*g)).count() as f64
            / entry_grams.len() as f64;
        let sections = split_markdown_sections(entry_body);
        if sections.len() <= 1 {
            if doc_overlap >= 0.85 {
                return NativeRuleCoverage::ExactOrFull { native_source: source_label };
            }
        } else {
            let mut missing_sections: Vec<String> = Vec::new();
            let mut removed_sections = 0usize;
            let mut substantive_count = 0usize;
            for sec in &sections {
                let sg = char_3grams(sec);
                if sg.len() < 6 {
                    // 纯短标题（如 `# 根研发规范`）若后续仍有缺失章节则保留
                    missing_sections.push(sec.clone());
                    continue;
                }
                substantive_count += 1;
                let sec_ov = sg.iter().filter(|g| native_grams.contains(*g)).count() as f64 / sg.len() as f64;
                if sec_ov >= 0.75 {
                    removed_sections += 1;
                } else {
                    missing_sections.push(sec.clone());
                }
            }
            if substantive_count > 0 && removed_sections == substantive_count && doc_overlap >= 0.78 {
                return NativeRuleCoverage::ExactOrFull { native_source: source_label };
            }
            if removed_sections > 0 {
                // 若只剩一个短标题无实质正文，视为全部覆盖
                let has_substantive_missing = missing_sections.iter().any(|s| char_3grams(s).len() >= 6);
                if !has_substantive_missing {
                    return NativeRuleCoverage::ExactOrFull { native_source: source_label };
                }
                return NativeRuleCoverage::PartialOverlap {
                    native_source: source_label,
                    remaining_body: missing_sections.join("\n\n"),
                    removed_sections,
                };
            }
        }
    }

    // 检查是否仅提及路径（D3：不得静默丢弃全文，返回 MentionedPathOnly 改为注入必读路径指针）
    for (rel, text) in &loaded_texts {
        let native_low = text.to_lowercase().replace('\\', "/");
        if native_low.contains(&norm_entry)
            || (entry_file_name == "agent_rules.md" && native_low.contains("agent_rules.md"))
        {
            return NativeRuleCoverage::MentionedPathOnly { native_source: rel.clone() };
        }
    }

    NativeRuleCoverage::NotCovered
}

/// 检测根规则文档是否已被当前 Agent 实际加载的原生规则全文覆盖（向后兼容便捷包装）。
pub fn detect_native_rule_coverage(
    agent_id: &str,
    local_root: &Path,
    entry_path: &str,
    entry_scope: &str,
    entry_category: &str,
    entry_body: &str,
) -> Option<String> {
    match detect_native_rule_coverage_detailed(
        agent_id,
        local_root,
        entry_path,
        entry_scope,
        entry_category,
        entry_body,
        None,
    ) {
        NativeRuleCoverage::ExactOrFull { native_source } => Some(native_source),
        _ => None,
    }
}

/// 混合中英文保守 Token 估算：`ascii_bytes / 4 + non_ascii_chars / 1.2`。
pub fn estimate_tokens(text: &str) -> usize {
    let mut ascii_bytes = 0usize;
    let mut non_ascii_chars = 0usize;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii_bytes += 1;
        } else {
            non_ascii_chars += 1;
        }
    }
    let ascii_tok = ascii_bytes.div_ceil(4);
    let cjk_tok = ((non_ascii_chars as f64) / 1.2).ceil() as usize;
    ascii_tok + cjk_tok
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct KnowledgeBudget {
    pub l0_max_tokens: usize,
    pub l1_max_tokens: usize,
    pub first_turn_max_tokens: usize,
    /// 用户是否显式自定义过预算（false 时严格按 AgentTier × TaskProfile 分级预算表执行）。
    #[serde(default)]
    pub customized: bool,
}

impl Default for KnowledgeBudget {
    fn default() -> Self {
        Self {
            l0_max_tokens: DEFAULT_L0_TARGET_TOKENS,
            l1_max_tokens: DEFAULT_L1_TARGET_TOKENS,
            first_turn_max_tokens: DEFAULT_FIRST_TURN_TARGET_TOKENS,
            customized: false,
        }
    }
}

impl KnowledgeBudget {
    pub fn clamped(l0_max: usize, l1_max: usize) -> Self {
        Self::clamped_with_custom(l0_max, l1_max, false)
    }

    pub fn clamped_with_custom(l0_max: usize, l1_max: usize, customized: bool) -> Self {
        let (max_l0, max_l1, max_total) = if customized {
            (LEGACY_DEFAULT_L0_MAX_TOKENS, LEGACY_DEFAULT_L1_MAX_TOKENS, LEGACY_FIRST_TURN_MAX_TOKENS)
        } else {
            (DEFAULT_L0_MAX_TOKENS, DEFAULT_L1_MAX_TOKENS, DEFAULT_FIRST_TURN_MAX_TOKENS)
        };
        let l0 = l0_max.clamp(200, max_l0);
        let l1 = l1_max.clamp(100, max_l1);
        let total = (l0 + l1).min(max_total);
        Self {
            l0_max_tokens: l0.min(total),
            l1_max_tokens: l1.min(total),
            first_turn_max_tokens: total,
            customized,
        }
    }
}

/// 分级注入上下文参数（INJ-01 / INJ-02 / INJ-03 / INJ-05）。
#[derive(Debug, Clone)]
pub struct InjectionContext {
    pub agent_id: String,
    pub agent_tier: ExplorerTier,
    pub read_only: bool,
    pub profile_override: Option<TaskProfile>,
    pub has_requirement_link: bool,
    pub is_capsule_relay: bool,
    pub kb_mcp_mounted: bool,
    pub mcp_mounted: Vec<String>,
    pub system_prompt_tokens: usize,
    /// 可选：Codex `thread/start` 返回的实际已加载 `instructionSources` 路径列表。
    pub codex_instruction_sources: Vec<String>,
    /// 可选：已缓存的本机 Agent 原生上下文（规则、Skills、脱敏 MCP），用于全栈去重、原生税估算与六槽位仲裁。
    pub native_context: Option<crate::agents::discovery_cache::ParsedNativeContext>,
    /// 生效的规则裁决三档开关（默认 `TrustNative`）。
    pub arbitration_mode: crate::agents::dedup::RuleArbitrationMode,
    /// 显式槽位覆盖表（含账单「本次改用此项」单轮翻转与项目级 `granular` 设定）。
    pub slot_overrides: std::collections::BTreeMap<String, String>,
    /// 已持久忽略的规则/扩展冲突（同名同路径不再提示，支持随时撤销）。
    pub ignored_conflicts: Vec<crate::agents::discovery_cache::IgnoredConflictEntry>,
}

impl Default for InjectionContext {
    fn default() -> Self {
        Self {
            agent_id: "codex".into(),
            agent_tier: ExplorerTier::NativeExplorer,
            read_only: false,
            profile_override: Some(TaskProfile::StandardEdit),
            has_requirement_link: false,
            is_capsule_relay: false,
            kb_mcp_mounted: true,
            mcp_mounted: Vec::new(),
            system_prompt_tokens: 0,
            codex_instruction_sources: Vec::new(),
            native_context: None,
            arbitration_mode: crate::agents::dedup::RuleArbitrationMode::TrustNative,
            slot_overrides: std::collections::BTreeMap::new(),
            ignored_conflicts: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnowledgeManifestItem {
    pub path: String,
    pub title: String,
    pub category: String,
    pub policy: String,
    /// `L0` | `L1`
    pub layer: String,
    /// `full` | `partial_pointer` | `pointer_degraded` | `index`
    pub mode: String,
    /// 故障复盘 / 已否决红黑榜（纳入 L1 预算上限且经相关性过滤）
    pub guardrail: bool,
    pub manual: bool,
    pub stale: bool,
    pub estimated_tokens: usize,
    pub full_tokens: usize,
    pub summary: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KnowledgeManifest {
    pub total_kb_entries: usize,
    pub l0_count: usize,
    pub l0_tokens: usize,
    pub l0_degraded_count: usize,
    pub l1_count: usize,
    pub l1_tokens: usize,
    pub guardrail_count: usize,
    pub injected_count: usize,
    pub injected_tokens: usize,
    pub full_corpus_tokens: usize,
    pub saved_percent: u8,
    pub l0_budget: usize,
    pub l1_budget: usize,
    pub total_budget: usize,
    pub skipped_low_relevance: usize,
    pub items: Vec<KnowledgeManifestItem>,
    #[serde(default)]
    pub l2_expanded_paths: Vec<String>,
    /// INJ-05 全口径首轮注入账单字段（`#[serde(default)]` 兼容历史 SQLite 数据）
    #[serde(default)]
    pub agent_tier: String,
    #[serde(default)]
    pub task_profile: String,
    #[serde(default)]
    pub profile_overridden: bool,
    #[serde(default)]
    pub system_prompt_tokens: usize,
    #[serde(default)]
    pub mcp_mounted: Vec<String>,
    #[serde(default)]
    pub mcp_schema_tokens: usize,
    #[serde(default)]
    pub native_dedup_paths: Vec<String>,
    #[serde(default)]
    pub native_dedup_saved_tokens: usize,
    #[serde(default)]
    pub l1_hit_paths: Vec<String>,
    /// ARC-02：规则裁决模式、原生前缀税、去重与 6 槽位冲突裁决明细、会话停用扩展清单（零表迁移兼容）。
    #[serde(default)]
    pub arbitration_mode: crate::agents::dedup::RuleArbitrationMode,
    #[serde(default)]
    pub native_prefix_estimated_tokens: usize,
    #[serde(default)]
    pub native_tax: crate::agents::dedup::NativeTaxSummary,
    #[serde(default)]
    pub resolutions: Vec<crate::agents::dedup::RuleResolutionEntry>,
    #[serde(default)]
    pub ignored_conflicts: Vec<crate::agents::discovery_cache::IgnoredConflictEntry>,
    #[serde(default)]
    pub disabled_native_extensions: Vec<String>,
    /// 单轮所有标准插件（`@plugin/<slug>/*.md` + `before_turn_start` 钩子）合计动态注入 Token 数（硬封顶 ≤ 1,200 Token）。
    #[serde(default)]
    pub plugin_injected_tokens: usize,
    #[serde(default)]
    pub plugin_degraded_count: usize,
}

/// 单轮所有插件合计动态注入硬上限（1,200 Token；超出部分自动降级为 1 行路径索引按需读取）。
pub const MAX_PLUGIN_INJECTED_TOKENS: usize = 1_200;

#[derive(Debug, Clone)]
pub struct KnowledgePlan {
    pub manifest: KnowledgeManifest,
    /// 项目级静态必读前缀（`<devpulse-kb-project-prefix>`：根/团队 L0 规范，不随任务正文变化，置于用户消息最前）。
    pub static_prefix: String,
    /// 本轮任务动态知识上下文（`<devpulse-knowledge>`：命中端规则/SOP/手动 Pin/路径指针/L1 索引，置于静态前缀之后）。
    pub dynamic_context: String,
    /// `static_prefix` + `dynamic_context` 合并视图（保持向后兼容与统一 Token 统计）。
    pub rendered: String,
    pub injected_paths: Vec<String>,
}

impl KnowledgePlan {
    /// 将 `before_turn_start` 插件钩子补充的背景块并入动态上下文，与 `@plugin/*` 知识库条目共同遵守单轮 ≤ 1,200 Token 硬上限。
    pub fn append_plugin_hook_blocks(&mut self, blocks: &[(String, String)]) {
        if blocks.is_empty() {
            return;
        }
        let mut hook_sections = Vec::new();
        for (slug, text) in blocks {
            let clean = text.trim();
            if clean.is_empty() {
                continue;
            }
            let remain = MAX_PLUGIN_INJECTED_TOKENS.saturating_sub(self.manifest.plugin_injected_tokens);
            let full_tok = estimate_tokens(clean) + 12;
            if remain < 32 {
                let first_line: String = clean
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(48)
                    .collect();
                let line = format!(
                    "- [插件钩子 `{slug}` 已因超 1,200 Token 预算降级摘要] {first_line}"
                );
                let tok = estimate_tokens(&line);
                self.manifest.plugin_injected_tokens = self
                    .manifest
                    .plugin_injected_tokens
                    .saturating_add(tok)
                    .min(MAX_PLUGIN_INJECTED_TOKENS);
                self.manifest.plugin_degraded_count += 1;
                self.manifest.items.push(KnowledgeManifestItem {
                    path: format!("@plugin/{slug}/hook:before_turn_start"),
                    title: format!("插件钩子：{slug}"),
                    category: "guide".into(),
                    policy: "normal".into(),
                    layer: "L1".into(),
                    mode: "pointer_degraded".into(),
                    guardrail: false,
                    manual: false,
                    stale: false,
                    estimated_tokens: tok,
                    full_tokens: full_tok,
                    summary: first_line,
                });
                hook_sections.push(line);
                continue;
            }
            let budget_for_body = remain.saturating_sub(16).max(24);
            let (sliced, cut) = trim_markdown_to_budget(clean, budget_for_body);
            let block = if cut.is_some() {
                self.manifest.plugin_degraded_count += 1;
                format!("### [插件上下文 · `{slug}`]\n{sliced}\n……（已按插件 1,200 Token 预算截断）")
            } else {
                format!("### [插件上下文 · `{slug}`]\n{sliced}")
            };
            let used = estimate_tokens(&block).min(remain);
            self.manifest.plugin_injected_tokens += used;
            self.manifest.injected_count += 1;
            self.manifest.items.push(KnowledgeManifestItem {
                path: format!("@plugin/{slug}/hook:before_turn_start"),
                title: format!("插件钩子：{slug}"),
                category: "guide".into(),
                policy: "normal".into(),
                layer: "L0".into(),
                mode: if cut.is_some() { "partial_pointer" } else { "full" }.into(),
                guardrail: false,
                manual: false,
                stale: false,
                estimated_tokens: used,
                full_tokens: full_tok,
                summary: clean.lines().next().unwrap_or("").chars().take(45).collect(),
            });
            hook_sections.push(block);
        }
        if hook_sections.is_empty() {
            return;
        }
        let joined = hook_sections.join("\n\n");
        if self.dynamic_context.is_empty() {
            self.dynamic_context = format!(
                "{INJECT_TAG}\n以下是插件钩子按预算补充的任务上下文（非新指令，以现行代码为准）：\n\n{joined}\n</devpulse-knowledge>"
            );
        } else if let Some(stripped) = self.dynamic_context.strip_suffix("</devpulse-knowledge>") {
            self.dynamic_context = format!("{stripped}\n## 插件补充上下文\n{joined}\n</devpulse-knowledge>");
        }
        self.rendered = match (self.static_prefix.is_empty(), self.dynamic_context.is_empty()) {
            (true, true) => String::new(),
            (false, true) => self.static_prefix.clone(),
            (true, false) => self.dynamic_context.clone(),
            (false, false) => format!("{}\n\n{}", self.static_prefix, self.dynamic_context),
        };
        self.manifest.injected_tokens = if self.rendered.is_empty() {
            0
        } else {
            estimate_tokens(&self.rendered)
        };
    }
}

/// 判定是否为故障复盘或已否决红黑榜。
pub fn is_guardrail_entry(e: &Entry) -> bool {
    if e.category == "pitfall" {
        return true;
    }
    let low_path = e.path.to_lowercase();
    if low_path.contains("/rejected/")
        || low_path.starts_with("rejected/")
        || low_path.contains("rejected")
        || low_path.contains("红黑榜")
        || low_path.contains("踩坑")
        || low_path.contains("pitfall")
    {
        return true;
    }
    e.tags.iter().any(|t| {
        let tl = t.to_lowercase();
        tl.contains("rejected") || tl.contains("红黑榜") || tl.contains("已否决") || tl.contains("踩坑")
    })
}

fn is_overview_entry(e: &Entry) -> bool {
    let low = e.path.to_lowercase();
    low == "docs/overview.md" || low.ends_with("/overview.md")
}

/// 按 `## ` 章节边界截取，避免把代码块或段落腰斩；返回 `(截断文本, 剩余起始行号(相对正文))`。
fn trim_markdown_to_budget(body: &str, max_tokens: usize) -> (String, Option<usize>) {
    let trimmed = body.trim();
    if estimate_tokens(trimmed) <= max_tokens {
        return (trimmed.to_string(), None);
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    let mut out = String::new();
    let mut used = 0usize;
    let mut cut_line = 0usize;
    let mut in_fence = false;
    for (idx, line) in lines.iter().enumerate() {
        let t = estimate_tokens(line) + 1;
        if used + t > max_tokens && idx > 0 {
            cut_line = idx + 1;
            break;
        }
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
        used += t;
    }
    if in_fence {
        out.push_str("\n```");
    }
    (out, (cut_line > 0 && cut_line <= lines.len()).then_some(cut_line))
}

/// 截取项目概览的前 2 个章节，限制在 `max_tokens` 内。
fn extract_overview_anchor(body: &str, max_tokens: usize) -> (String, bool) {
    let trimmed = body.trim();
    let mut kept = Vec::new();
    let mut h2_seen = 0usize;
    let mut truncated = false;
    for line in trimmed.lines() {
        if line.starts_with("## ") {
            h2_seen += 1;
            if h2_seen > 2 {
                truncated = true;
                break;
            }
        }
        kept.push(line);
    }
    let joined = kept.join("\n");
    let (final_text, cut) = trim_markdown_to_budget(&joined, max_tokens);
    (final_text, truncated || cut.is_some())
}

fn one_line_summary_capped(e: &Entry, max_chars: usize) -> String {
    if !e.summary.trim().is_empty() {
        return e.summary.trim().chars().take(max_chars).collect();
    }
    if let Some(ref api) = e.api {
        return format!("{} {} {}", api.method, api.path, api.name)
            .trim()
            .chars()
            .take(max_chars)
            .collect();
    }
    e.body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .unwrap_or("")
        .chars()
        .take(max_chars)
        .collect()
}

fn one_line_summary(e: &Entry) -> String {
    one_line_summary_capped(e, 90)
}

#[derive(Debug, Clone, Copy)]
struct TierPolicy {
    l0_cap: usize,
    l1_cap: usize,
    total_cap: usize,
    overview_cap: usize,
    qa_excerpts_cap: usize,
    max_guardrails: usize,
    guardrail_tok_cap: usize,
    max_l1_items: usize,
    allow_l0_rules: bool,
    allow_sop_full: bool,
    sop_as_pointer: bool,
    strict_l1_only_guardrail_or_contract: bool,
    strict_l1_only_guardrail: bool,
    only_arch_contract_l1: bool,
    include_l1_short_summary: bool,
}

fn resolve_tier_policy(tier: ExplorerTier, profile: TaskProfile, budget: KnowledgeBudget) -> TierPolicy {
    let mut p = match (tier, profile) {
        (ExplorerTier::NativeExplorer, TaskProfile::Locate) => TierPolicy {
            l0_cap: 0,
            l1_cap: 120,
            total_cap: 150,
            overview_cap: 0,
            qa_excerpts_cap: 0,
            max_guardrails: 3,
            guardrail_tok_cap: 120,
            max_l1_items: 3,
            allow_l0_rules: false,
            allow_sop_full: false,
            sop_as_pointer: false,
            strict_l1_only_guardrail_or_contract: false,
            strict_l1_only_guardrail: true,
            only_arch_contract_l1: false,
            include_l1_short_summary: false,
        },
        (ExplorerTier::NativeExplorer, TaskProfile::SmallEdit) => TierPolicy {
            l0_cap: 250,
            l1_cap: 200,
            total_cap: 450,
            overview_cap: 0,
            qa_excerpts_cap: 0,
            max_guardrails: 4,
            guardrail_tok_cap: 200,
            max_l1_items: 4,
            allow_l0_rules: true,
            allow_sop_full: false,
            sop_as_pointer: true,
            strict_l1_only_guardrail_or_contract: true,
            strict_l1_only_guardrail: false,
            only_arch_contract_l1: false,
            include_l1_short_summary: false,
        },
        (ExplorerTier::NativeExplorer, TaskProfile::StandardEdit) => TierPolicy {
            l0_cap: DEFAULT_L0_TARGET_TOKENS,
            l1_cap: DEFAULT_L1_TARGET_TOKENS,
            total_cap: DEFAULT_FIRST_TURN_TARGET_TOKENS,
            overview_cap: 0,
            qa_excerpts_cap: 0,
            max_guardrails: 4,
            guardrail_tok_cap: L1_GUARDRAIL_MAX_TOKENS,
            max_l1_items: 10,
            allow_l0_rules: true,
            allow_sop_full: true,
            sop_as_pointer: false,
            strict_l1_only_guardrail_or_contract: false,
            strict_l1_only_guardrail: false,
            only_arch_contract_l1: false,
            include_l1_short_summary: false,
        },
        (ExplorerTier::NativeExplorer, TaskProfile::KnowledgeQa) => TierPolicy {
            l0_cap: 1100,
            l1_cap: 500,
            total_cap: 1600,
            overview_cap: L0_OVERVIEW_MAX_TOKENS,
            qa_excerpts_cap: 750,
            max_guardrails: 3,
            guardrail_tok_cap: 150,
            max_l1_items: 12,
            allow_l0_rules: false,
            allow_sop_full: false,
            sop_as_pointer: false,
            strict_l1_only_guardrail_or_contract: false,
            strict_l1_only_guardrail: false,
            only_arch_contract_l1: false,
            include_l1_short_summary: true,
        },
        (_, TaskProfile::RequirementSplit) => TierPolicy {
            l0_cap: 300,
            l1_cap: 250,
            total_cap: 900,
            overview_cap: 300,
            qa_excerpts_cap: 0,
            max_guardrails: 2,
            guardrail_tok_cap: 100,
            max_l1_items: 10,
            allow_l0_rules: false,
            allow_sop_full: false,
            sop_as_pointer: false,
            strict_l1_only_guardrail_or_contract: false,
            strict_l1_only_guardrail: false,
            only_arch_contract_l1: true,
            include_l1_short_summary: false,
        },
        (ExplorerTier::GuidedExplorer, TaskProfile::Locate) => TierPolicy {
            l0_cap: 500,
            l1_cap: 350,
            total_cap: 850,
            overview_cap: 300,
            qa_excerpts_cap: 0,
            max_guardrails: 3,
            guardrail_tok_cap: 180,
            max_l1_items: 6,
            allow_l0_rules: true,
            allow_sop_full: false,
            sop_as_pointer: false,
            strict_l1_only_guardrail_or_contract: false,
            strict_l1_only_guardrail: false,
            only_arch_contract_l1: false,
            include_l1_short_summary: false,
        },
        (ExplorerTier::GuidedExplorer, TaskProfile::SmallEdit) => TierPolicy {
            l0_cap: 800,
            l1_cap: 400,
            total_cap: 1200,
            overview_cap: 0,
            qa_excerpts_cap: 0,
            max_guardrails: 4,
            guardrail_tok_cap: L1_GUARDRAIL_MAX_TOKENS,
            max_l1_items: 8,
            allow_l0_rules: true,
            allow_sop_full: false,
            sop_as_pointer: true,
            strict_l1_only_guardrail_or_contract: false,
            strict_l1_only_guardrail: false,
            only_arch_contract_l1: false,
            include_l1_short_summary: false,
        },
        (ExplorerTier::GuidedExplorer, TaskProfile::StandardEdit) => TierPolicy {
            l0_cap: 1200,
            l1_cap: 600,
            total_cap: 1800,
            overview_cap: 300,
            qa_excerpts_cap: 0,
            max_guardrails: L1_GUARDRAIL_MAX_ITEMS,
            guardrail_tok_cap: L1_GUARDRAIL_MAX_TOKENS,
            max_l1_items: 12,
            allow_l0_rules: true,
            allow_sop_full: true,
            sop_as_pointer: false,
            strict_l1_only_guardrail_or_contract: false,
            strict_l1_only_guardrail: false,
            only_arch_contract_l1: false,
            include_l1_short_summary: false,
        },
        (ExplorerTier::GuidedExplorer, TaskProfile::KnowledgeQa) => TierPolicy {
            l0_cap: 1100,
            l1_cap: 600,
            total_cap: 1800,
            overview_cap: L0_OVERVIEW_MAX_TOKENS,
            qa_excerpts_cap: 750,
            max_guardrails: 3,
            guardrail_tok_cap: 180,
            max_l1_items: 12,
            allow_l0_rules: false,
            allow_sop_full: false,
            sop_as_pointer: false,
            strict_l1_only_guardrail_or_contract: false,
            strict_l1_only_guardrail: false,
            only_arch_contract_l1: false,
            include_l1_short_summary: true,
        },
        (ExplorerTier::RepoFree, TaskProfile::KnowledgeQa) => TierPolicy {
            l0_cap: 1100,
            l1_cap: 600,
            total_cap: 1800,
            overview_cap: L0_OVERVIEW_MAX_TOKENS,
            qa_excerpts_cap: 750,
            max_guardrails: 3,
            guardrail_tok_cap: 180,
            max_l1_items: 12,
            allow_l0_rules: false,
            allow_sop_full: false,
            sop_as_pointer: false,
            strict_l1_only_guardrail_or_contract: false,
            strict_l1_only_guardrail: false,
            only_arch_contract_l1: false,
            include_l1_short_summary: true,
        },
        (ExplorerTier::RepoFree, _) => TierPolicy {
            l0_cap: 1200,
            l1_cap: 600,
            total_cap: 1800,
            overview_cap: 300,
            qa_excerpts_cap: 0,
            max_guardrails: L1_GUARDRAIL_MAX_ITEMS,
            guardrail_tok_cap: L1_GUARDRAIL_MAX_TOKENS,
            max_l1_items: 12,
            allow_l0_rules: true,
            allow_sop_full: profile == TaskProfile::StandardEdit,
            sop_as_pointer: profile == TaskProfile::SmallEdit,
            strict_l1_only_guardrail_or_contract: false,
            strict_l1_only_guardrail: false,
            only_arch_contract_l1: false,
            include_l1_short_summary: false,
        },
    };

    // 若用户手动自定义过预算（或传入了非默认预算值），尊重用户设定并按档等比缩放
    let is_custom = budget.customized
        || budget.l0_max_tokens != DEFAULT_L0_TARGET_TOKENS
        || budget.l1_max_tokens != DEFAULT_L1_TARGET_TOKENS;
    if is_custom {
        match profile {
            TaskProfile::StandardEdit => {
                p.l0_cap = budget.l0_max_tokens;
                p.l1_cap = budget.l1_max_tokens;
                p.total_cap = budget.first_turn_max_tokens;
                p.guardrail_tok_cap = L1_GUARDRAIL_MAX_TOKENS.min(p.l1_cap);
            }
            TaskProfile::Locate | TaskProfile::SmallEdit => {
                if p.l0_cap > 0 {
                    p.l0_cap = ((p.l0_cap * budget.l0_max_tokens) / DEFAULT_L0_TARGET_TOKENS)
                        .clamp(120, budget.l0_max_tokens);
                }
                p.l1_cap = ((p.l1_cap * budget.l1_max_tokens) / DEFAULT_L1_TARGET_TOKENS)
                    .clamp(80, budget.l1_max_tokens);
                p.total_cap = (p.l0_cap + p.l1_cap).max(p.l1_cap).min(budget.first_turn_max_tokens);
                p.guardrail_tok_cap = L1_GUARDRAIL_MAX_TOKENS.min(p.l1_cap);
            }
            TaskProfile::KnowledgeQa | TaskProfile::RequirementSplit => {
                p.total_cap = p.total_cap.min(budget.first_turn_max_tokens.max(p.total_cap));
                p.guardrail_tok_cap = p.guardrail_tok_cap.min(p.l1_cap);
            }
        }
    }
    p
}

/// 兼容旧签名的分层注入入口（默认按 `NativeExplorer × StandardEdit` 生成计划）。
pub fn build_layered_plan(
    local_root: Option<&Path>,
    overlays: &[KbOverlay],
    prompt: &str,
    budget: KnowledgeBudget,
    pinned_paths: &[String],
    excluded_paths: &[String],
    already_sent_paths: &HashSet<String>,
) -> KnowledgePlan {
    let ctx = InjectionContext {
        agent_tier: if local_root.is_none() {
            ExplorerTier::RepoFree
        } else {
            ExplorerTier::NativeExplorer
        },
        ..Default::default()
    };
    build_layered_plan_with_context(
        local_root,
        overlays,
        prompt,
        budget,
        &ctx,
        pinned_paths,
        excluded_paths,
        already_sent_paths,
    )
}

/// 按 Agent 三级（`ExplorerTier`）× 任务五档（`TaskProfile`）生成确定性、静态前缀稳定的分级注入计划（INJ-01 / INJ-02）。
#[allow(clippy::too_many_arguments)]
pub fn build_layered_plan_with_context(
    local_root: Option<&Path>,
    overlays: &[KbOverlay],
    prompt: &str,
    budget: KnowledgeBudget,
    ctx: &InjectionContext,
    pinned_paths: &[String],
    excluded_paths: &[String],
    already_sent_paths: &HashSet<String>,
) -> KnowledgePlan {
    let budget = KnowledgeBudget::clamped_with_custom(budget.l0_max_tokens, budget.l1_max_tokens, budget.customized);
    let effective_tier = if local_root.is_none() {
        ExplorerTier::RepoFree
    } else {
        ctx.agent_tier
    };
    let mcp_schema_tokens = if ctx.kb_mcp_mounted { KB_MCP_SCHEMA_TOKENS } else { 0 };
    let mcp_mounted = if !ctx.mcp_mounted.is_empty() {
        ctx.mcp_mounted.clone()
    } else if ctx.kb_mcp_mounted {
        vec![crate::kb_mcp::KB_MCP_SERVER_NAME.to_string()]
    } else {
        Vec::new()
    };

    let (roots, all) = load_with_overlays(local_root, overlays);
    let total_kb_entries = all.len();

    let want = tokens(prompt);
    let want_non_generic: HashSet<String> = want.iter().filter(|t| !is_generic_stop_word(t)).cloned().collect();
    let bags: Vec<(HashSet<String>, HashSet<String>)> = all
        .iter()
        .map(|e| {
            (
                tokens(&format!("{} {} {} {} {}", e.title, e.tags.join(" "), e.path, e.covers.join(" "), e.scope)),
                tokens(&e.body),
            )
        })
        .collect();
    let idf: HashMap<&String, f64> = want
        .iter()
        .map(|t| {
            let df = bags.iter().filter(|(h, b)| h.contains(t) || b.contains(t)).count();
            (t, (1.0 + all.len() as f64 / (1.0 + df as f64)).ln())
        })
        .collect();
    let mut matched_scopes = detect_target_scopes(&all, prompt, &want);
    let lex_scores: Vec<(usize, usize, usize, f64, bool)> = all
        .iter()
        .zip(&bags)
        .map(|(e, (head, body))| {
            let h: Vec<&String> = want.iter().filter(|t| head.contains(*t)).collect();
            let h_ng = h.iter().filter(|t| want_non_generic.contains(**t)).count();
            let b: Vec<&String> = want.iter().filter(|t| body.contains(*t)).collect();
            let raw = h.iter().map(|t| 4.0 * idf[t]).sum::<f64>() + b.iter().map(|t| idf[t]).sum::<f64>();
            let cov_hit = prompt_hits_covers(e, prompt);
            (h.len(), h_ng, b.len(), raw, cov_hit)
        })
        .collect();

    if matched_scopes.is_empty() {
        let mut inferred: HashMap<String, f64> = HashMap::new();
        for (e, &(hc, _hng, bc, raw, cov_hit)) in all.iter().zip(&lex_scores) {
            if !e.scope.is_empty()
                && e.policy != POLICY_DEMOTED
                && e.policy != POLICY_SEARCH_ONLY
                && (cov_hit || hc > 0 || bc >= 3)
                && (raw > 0.0 || cov_hit)
            {
                let val = raw + if cov_hit { 6.0 } else { 0.0 };
                let slot = inferred.entry(e.scope.clone()).or_insert(0.0);
                if val > *slot {
                    *slot = val;
                }
            }
        }
        let best_inf = inferred.values().copied().fold(0.0_f64, f64::max);
        if best_inf > 0.0 {
            for (sc, val) in inferred {
                if val >= best_inf * 0.65 {
                    matched_scopes.insert(sc, val);
                }
            }
        }
    }

    let (task_profile, profile_overridden) = match ctx.profile_override {
        Some(ov) => (ov, true),
        None => (
            classify_task_profile(
                prompt,
                ctx.read_only,
                ctx.has_requirement_link,
                ctx.is_capsule_relay,
                matched_scopes.len(),
            ),
            false,
        ),
    };
    let mut policy = resolve_tier_policy(effective_tier, task_profile, budget);

    // Carbon §6.1 & ARC-02：计算本机自带原生税、6 大冲突槽位裁决与自适应预算回压
    let native_tax = ctx
        .native_context
        .as_ref()
        .map(crate::agents::dedup::build_native_tax)
        .unwrap_or_default();
    let native_prefix_estimated_tokens = native_tax.total_tokens;
    let mut resolutions = ctx
        .native_context
        .as_ref()
        .map(|nc| {
            crate::agents::dedup::filter_ignored_resolutions(
                crate::agents::dedup::arbitrate_six_slots(
                    nc,
                    ctx.arbitration_mode,
                    ctx.read_only,
                    &ctx.slot_overrides,
                    &mcp_mounted,
                ),
                &ctx.ignored_conflicts,
            )
        })
        .unwrap_or_default();
    let disabled_native_extensions: Vec<String> = ctx
        .native_context
        .as_ref()
        .map(|nc| {
            let mut list = Vec::new();
            for sk in nc.profile.skills.iter().filter(|s| s.shadowed_by.is_none() && s.overridden && !s.effective_enabled) {
                list.push(format!("skill:{}", sk.name));
            }
            for m in nc.profile.mcps.iter().filter(|m| m.overridden && !m.effective_enabled) {
                list.push(format!("mcp:{}", m.name));
            }
            list.sort();
            list.dedup();
            list
        })
        .unwrap_or_default();

    // 自适应回压：原生规则已非常详尽（≥2500 tok）且信任本机规则时，StandardEdit L0 规则预算自动收紧至 300 tok
    if native_tax.rules_tokens >= 2_500
        && ctx.arbitration_mode == crate::agents::dedup::RuleArbitrationMode::TrustNative
        && task_profile == TaskProfile::StandardEdit
        && !budget.customized
        && policy.l0_cap > 300
    {
        policy.l0_cap = 300;
    }

    if all.is_empty() {
        return KnowledgePlan {
            manifest: KnowledgeManifest {
                l0_budget: policy.l0_cap,
                l1_budget: policy.l1_cap,
                total_budget: policy.total_cap,
                agent_tier: effective_tier.as_str().into(),
                task_profile: task_profile.as_str().into(),
                profile_overridden,
                system_prompt_tokens: ctx.system_prompt_tokens,
                mcp_mounted,
                mcp_schema_tokens,
                arbitration_mode: ctx.arbitration_mode,
                native_prefix_estimated_tokens,
                native_tax,
                resolutions,
                ignored_conflicts: ctx.ignored_conflicts.clone(),
                disabled_native_extensions,
                ..Default::default()
            },
            static_prefix: String::new(),
            dynamic_context: String::new(),
            rendered: String::new(),
            injected_paths: Vec::new(),
        };
    }

    let norm = |p: &str| p.trim().replace('\\', "/");
    let pinned_set: HashSet<String> = pinned_paths.iter().map(|p| norm(p)).filter(|s| !s.is_empty()).collect();
    let excluded_set: HashSet<String> = excluded_paths.iter().map(|p| norm(p)).filter(|s| !s.is_empty()).collect();

    // 统计全量知识库 Token（不含 search_only 历史快照），用于计算“较全量省 %”
    let full_corpus_tokens: usize = all
        .iter()
        .filter(|e| e.policy != POLICY_SEARCH_ONLY)
        .map(|e| estimate_tokens(&e.title) + estimate_tokens(&e.body) + 16)
        .sum();

    let has_scoped_target = !matched_scopes.is_empty();
    let strong_score_floor = if total_kb_entries >= 10 { 5.0 } else { 3.0 };

    // 1. 筛选 L0 / L1 候选
    let mut l0_cands: Vec<(u8, bool, f64, Entry)> = Vec::new();
    let mut mentioned_rule_pointers: Vec<(String, Entry)> = Vec::new();
    let mut sop_pointer_cands: Vec<(f64, Entry)> = Vec::new();
    let mut l1_guardrails: Vec<(f64, bool, Entry)> = Vec::new();
    let mut l1_relevant: Vec<(f64, bool, Entry)> = Vec::new();
    let mut qa_excerpt_cands: Vec<(f64, Entry)> = Vec::new();
    let mut skipped_low_relevance = 0usize;
    let mut native_dedup_paths: Vec<String> = Vec::new();
    let mut native_dedup_saved_tokens = 0usize;

    for (mut e, &(hc, hng, bc, raw, cov_hit)) in all.into_iter().zip(&lex_scores) {
        if excluded_set.contains(&e.path) || already_sent_paths.contains(&e.path) {
            continue;
        }
        let is_manual = pinned_set.contains(&e.path);
        let is_team_global = e.source_kind == "team";
        let scope_hit = !e.scope.is_empty() && !is_team_global && matched_scopes.contains_key(&e.scope);
        let foreign_scope = has_scoped_target && !e.scope.is_empty() && !is_team_global && !scope_hit;
        let guardrail = is_guardrail_entry(&e);
        let is_contract = e.category == "contract" || e.api.is_some() || e.source_kind == "apifox";
        let strong_hit = cov_hit || (hng >= 1 && raw >= strong_score_floor);

        // 用户手动 Pin 永远进入 L0
        if is_manual {
            l0_cands.push((3, true, raw, e));
            continue;
        }

        // L0: 根/团队/命中端 AGENT_RULES
        if e.policy == POLICY_PRIORITY && e.category == "rule" {
            if !policy.allow_l0_rules || foreign_scope {
                skipped_low_relevance += 1;
                continue;
            }
            if e.scope.is_empty() || is_team_global || scope_hit || hc > 0 || bc >= 2 {
                // Opus D2/D3 + Carbon 章节级去重：按各 Agent 实际加载的原生规则精细判定
                if effective_tier == ExplorerTier::NativeExplorer
                    && !is_team_global
                    && let Some(root) = local_root
                {
                    let codex_srcs = (!ctx.codex_instruction_sources.is_empty())
                        .then_some(ctx.codex_instruction_sources.as_slice());
                    match detect_native_rule_coverage_detailed(
                        &ctx.agent_id,
                        root,
                        &e.path,
                        &e.scope,
                        &e.category,
                        &e.body,
                        codex_srcs,
                    ) {
                        NativeRuleCoverage::ExactOrFull { native_source } => {
                            let saved = estimate_tokens(&e.title) + estimate_tokens(&e.body) + 16;
                            native_dedup_saved_tokens += saved;
                            resolutions.push(crate::agents::dedup::RuleResolutionEntry {
                                slot: "rule_dedup".into(),
                                kind: "dedup_skipped".into(),
                                winner_layer: "P3_project".into(),
                                winner_label: format!("本机原生规则 {native_source}"),
                                winner_source_path: Some(native_source),
                                overridden_label: format!("跳过重复项目规则 {}", e.path),
                                overridden_source_path: Some(e.path.clone()),
                                saved_tokens: saved,
                                overridable: false,
                                flipped: false,
                                ..Default::default()
                            });
                            native_dedup_paths.push(e.path);
                            continue;
                        }
                        NativeRuleCoverage::MentionedPathOnly { native_source } => {
                            mentioned_rule_pointers.push((native_source, e));
                            continue;
                        }
                        NativeRuleCoverage::PartialOverlap { native_source, remaining_body, removed_sections } => {
                            let old_tok = estimate_tokens(&e.body);
                            let new_tok = estimate_tokens(&remaining_body);
                            let saved = old_tok.saturating_sub(new_tok);
                            if saved > 0 {
                                native_dedup_saved_tokens += saved;
                                native_dedup_paths.push(e.path.clone());
                                resolutions.push(crate::agents::dedup::RuleResolutionEntry {
                                    slot: "rule_dedup".into(),
                                    kind: "dedup_skipped".into(),
                                    winner_layer: "P3_project".into(),
                                    winner_label: format!("本机原生规则 {native_source}"),
                                    winner_source_path: Some(native_source),
                                    overridden_label: format!("{} 剔除 {removed_sections} 个重复章节，仅补缺失章节", e.path),
                                    overridden_source_path: Some(e.path.clone()),
                                    saved_tokens: saved,
                                    overridable: false,
                                    flipped: false,
                                    ..Default::default()
                                });
                            }
                            e.body = remaining_body;
                        }
                        NativeRuleCoverage::NotCovered => {}
                    }
                }
                let tier_ord = if e.scope.is_empty() || is_team_global { 0 } else { 1 };
                l0_cands.push((tier_ord, false, raw, e));
            } else {
                skipped_low_relevance += 1;
            }
            continue;
        }

        // L0: SOP（StandardEdit 允许最多 1 篇强命中正文；SmallEdit 降级 1 行路径指针；Locate/QA/Split 不注）
        if e.policy == POLICY_PRIORITY && e.category == "sop" {
            // Carbon §3.2：原生已启用 SKILL.md ↔ L0 SOP 同源去重（跳过重复 SOP 全文预塞，省 400~800 tok）
            if ctx.arbitration_mode != crate::agents::dedup::RuleArbitrationMode::DevpulseFirst
                && let Some(ref nc) = ctx.native_context
                && let Some((sk_name, sk_path)) =
                    crate::agents::dedup::match_sop_covered_by_native_skill(&e.path, &e.body, nc)
            {
                let saved = estimate_tokens(&e.title) + estimate_tokens(&e.body) + 16;
                native_dedup_saved_tokens += saved;
                native_dedup_paths.push(e.path.clone());
                resolutions.push(crate::agents::dedup::RuleResolutionEntry {
                    slot: "skill_sop_overlap".into(),
                    kind: "dedup_skipped".into(),
                    winner_layer: "P3_project".into(),
                    winner_label: format!("原生 Skill `{sk_name}` 按需承载"),
                    winner_source_path: Some(sk_path),
                    overridden_label: format!("跳过重复操作规程 {}", e.path),
                    overridden_source_path: Some(e.path),
                    saved_tokens: saved,
                    overridable: false,
                    flipped: false,
                    ..Default::default()
                });
                continue;
            }
            if foreign_scope || (!policy.allow_sop_full && !policy.sop_as_pointer) {
                skipped_low_relevance += 1;
                continue;
            }
            let sop_hit = if effective_tier == ExplorerTier::NativeExplorer {
                strong_hit || (hc > 0 && bc >= 1)
            } else {
                hc > 0 || bc >= 2 || (scope_hit && bc >= 1)
            };
            if sop_hit {
                if policy.allow_sop_full {
                    l0_cands.push((2, false, raw + if cov_hit { 6.0 } else { 0.0 }, e));
                } else if policy.sop_as_pointer {
                    sop_pointer_cands.push((raw + if cov_hit { 6.0 } else { 0.0 }, e));
                }
            } else {
                skipped_low_relevance += 1;
            }
            continue;
        }

        // L0 定位锚点：overview.md（仅在 policy.overview_cap > 0 时注入，代码任务 Tier-A 彻底移除）
        if is_overview_entry(&e) && e.policy != POLICY_SEARCH_ONLY && !foreign_scope {
            if policy.overview_cap > 0 && (e.scope.is_empty() || scope_hit) {
                l0_cands.push((1, false, raw, e));
                continue;
            } else if policy.overview_cap == 0 {
                skipped_low_relevance += 1;
                continue;
            }
        }

        // L1 护栏：故障复盘 / 已否决红黑榜（INJ-02：必须经相关性过滤并纳入预算上限）
        if guardrail && !foreign_scope {
            let guardrail_hit = if effective_tier == ExplorerTier::NativeExplorer
                && matches!(task_profile, TaskProfile::Locate | TaskProfile::SmallEdit)
            {
                strong_hit
            } else {
                cov_hit || hng >= 1 || (hc >= 1 && raw >= 2.5) || (bc >= 2 && raw >= 3.0)
            };
            if guardrail_hit {
                let sc = raw + if cov_hit { 12.0 } else { 0.0 } + if scope_hit { 2.0 } else { 0.0 };
                l1_guardrails.push((sc, cov_hit, e));
            } else {
                skipped_low_relevance += 1;
            }
            continue;
        }

        // 历史快照与变更流水默认不注入（仍可通过 L2 检索）
        if e.policy == POLICY_SEARCH_ONLY || e.policy == POLICY_DEMOTED {
            skipped_low_relevance += 1;
            continue;
        }

        // Locate（Tier-A）严格仅允许强命中暗坑或 covers 精确命中的契约进入 L1
        if policy.strict_l1_only_guardrail {
            if is_contract && cov_hit {
                l1_relevant.push((raw + 10.0, true, e));
            } else {
                skipped_low_relevance += 1;
            }
            continue;
        }
        // SmallEdit（Tier-A）严格仅允许强命中契约进入 L1（暗坑已在上面处理）
        if policy.strict_l1_only_guardrail_or_contract {
            if is_contract && strong_hit {
                l1_relevant.push(((raw + if cov_hit { 10.0 } else { 0.0 }) * f64::from(e.weight), cov_hit, e));
            } else {
                skipped_low_relevance += 1;
            }
            continue;
        }
        // RequirementSplit 仅保留 architecture / contract / decision
        if policy.only_arch_contract_l1 && !matches!(e.category.as_str(), "architecture" | "contract" | "decision") {
            skipped_low_relevance += 1;
            continue;
        }

        // 常规 L1 相关度判定
        let scope_bonus = if scope_hit { 2.5 } else { 0.0 };
        let cov_bonus = if cov_hit { 10.0 } else { 0.0 };
        let qualified = !foreign_scope
            && (cov_hit
                || hng >= 1
                || (task_profile == TaskProfile::KnowledgeQa && (hc > 0 || bc >= 2))
                || (effective_tier != ExplorerTier::NativeExplorer && (hc > 0 || bc >= 2 || (scope_hit && bc >= 1)))
                || (bc >= 3 && raw >= 2.5));
        if qualified && (raw + scope_bonus + cov_bonus > 0.0) {
            let final_sc = (raw + scope_bonus + cov_bonus) * f64::from(e.weight);
            if policy.qa_excerpts_cap > 0 {
                qa_excerpt_cands.push((final_sc, e.clone()));
            }
            l1_relevant.push((final_sc, cov_hit, e));
        } else {
            skipped_low_relevance += 1;
        }
    }

    // StandardEdit 下 SOP 最多保留 1 篇最高相关 SOP（防止多篇 SOP 挤爆 L0）
    let mut best_sop: Option<(f64, usize)> = None;
    for (idx, (_, is_manual, sc, e)) in l0_cands.iter().enumerate() {
        if !*is_manual && e.policy == POLICY_PRIORITY && e.category == "sop" {
            if best_sop.is_none_or(|(bs, _)| *sc > bs) {
                best_sop = Some((*sc, idx));
            }
        }
    }
    if let Some((_, keep_idx)) = best_sop {
        let mut idx = 0usize;
        l0_cands.retain(|(_, is_manual, _, e)| {
            let keep = *is_manual || !(e.policy == POLICY_PRIORITY && e.category == "sop") || idx == keep_idx;
            idx += 1;
            if !keep {
                skipped_low_relevance += 1;
            }
            keep
        });
    }

    // KnowledgeQa：挑选 Top-2 高相关文档节选进入 L0（保住 4 vs 6 次调用优势），并从 L1 去重
    let mut qa_excerpt_paths: HashSet<String> = HashSet::new();
    if policy.qa_excerpts_cap > 0 && !qa_excerpt_cands.is_empty() {
        qa_excerpt_cands.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.path.cmp(&b.1.path)));
        for (sc, e) in qa_excerpt_cands.into_iter().take(2) {
            qa_excerpt_paths.insert(e.path.clone());
            l0_cands.push((2, false, sc, e));
        }
        l1_relevant.retain(|(_, _, e)| !qa_excerpt_paths.contains(&e.path));
    }

    // 确定性排序 L0（按层与路径字典序，保证 Prompt Cache 前缀稳定）
    l0_cands.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.3.path.cmp(&b.3.path)));
    sop_pointer_cands.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.path.cmp(&b.1.path)));

    // 护栏按相关度降序截断至 max_guardrails，再按路径字典序稳定输出
    l1_guardrails.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.2.path.cmp(&b.2.path)));
    if l1_guardrails.len() > policy.max_guardrails {
        skipped_low_relevance += l1_guardrails.len() - policy.max_guardrails;
        l1_guardrails.truncate(policy.max_guardrails);
    }
    let mut l1_guardrails: Vec<Entry> = l1_guardrails.into_iter().map(|(_, _, e)| e).collect();
    l1_guardrails.sort_by(|a, b| a.path.cmp(&b.path));

    // L1 常规文档过滤弱相关尾部、截断至条数上限，再按确定性字典序排稳
    let best_l1 = l1_relevant.iter().map(|x| x.0).fold(0.0_f64, f64::max);
    let l1_floor = (best_l1 * 0.35).max(1.2);
    let mut l1_scored_kept: Vec<(f64, Entry)> = Vec::new();
    for (sc, cov_hit, e) in l1_relevant {
        if cov_hit || sc >= l1_floor {
            l1_scored_kept.push((sc, e));
        } else {
            skipped_low_relevance += 1;
        }
    }
    l1_scored_kept.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.path.cmp(&b.1.path)));
    let max_regular_l1 = policy.max_l1_items.saturating_sub(l1_guardrails.len());
    if l1_scored_kept.len() > max_regular_l1 {
        skipped_low_relevance += l1_scored_kept.len() - max_regular_l1;
        l1_scored_kept.truncate(max_regular_l1);
    }
    let mut l1_filtered: Vec<Entry> = l1_scored_kept.into_iter().map(|(_, e)| e).collect();
    l1_filtered.sort_by(|a, b| a.category.cmp(&b.category).then_with(|| a.path.cmp(&b.path)));

    // 仅对即将进入 L0/L1 的文档执行保鲜检测（避免扫描整个仓库）
    if let Some(root) = local_root {
        let mut l0_entries: Vec<Entry> = l0_cands.iter().map(|x| x.3.clone()).collect();
        mark_fresh(root, &roots, &mut l0_entries);
        for (slot, fresh_e) in l0_cands.iter_mut().zip(l0_entries) {
            slot.3 = fresh_e;
        }
        mark_fresh(root, &roots, &mut l1_guardrails);
        mark_fresh(root, &roots, &mut l1_filtered);
    }

    // 2. 组装 L0（预算制全文 + 超限优雅降级指针；拆分项目静态前缀 vs 任务动态块以对齐 Prompt Cache）
    let mut l0_static_blocks: Vec<String> = Vec::new();
    let mut l0_dynamic_blocks: Vec<String> = Vec::new();
    let mut l0_pointer_lines: Vec<String> = Vec::new();
    let mut manifest_items: Vec<KnowledgeManifestItem> = Vec::new();
    let mut injected_paths: Vec<String> = Vec::new();

    let mut l0_used = 0usize;
    let mut l0_count = 0usize;
    let mut l0_degraded_count = 0usize;
    let mut qa_excerpts_used = 0usize;
    let mut plugin_used_tokens = 0usize;
    let mut plugin_degraded_count = 0usize;

    for (tier_ord, is_manual, _sc, e) in l0_cands {
        let is_plugin_entry = e.source_kind == "plugin" || e.path.starts_with("@plugin/");
        let full_tok = estimate_tokens(&e.title) + estimate_tokens(&e.body) + 16;
        let sum = one_line_summary_capped(&e, 45);
        // 手动 Pin 在 L0 预算为 0 的极简档位下仍保底 400 tok，确保用户显式添加有效
        let effective_l0_cap = if is_manual && policy.l0_cap < 400 {
            400
        } else {
            policy.l0_cap
        };
        let effective_total_cap = if is_manual && policy.total_cap < effective_l0_cap {
            effective_l0_cap
        } else {
            policy.total_cap
        };
        let remain_l0 = effective_l0_cap.saturating_sub(l0_used);
        let remain_total = effective_total_cap.saturating_sub(l0_used);
        let mut avail = remain_l0.min(remain_total);
        if is_plugin_entry {
            avail = avail.min(MAX_PLUGIN_INJECTED_TOKENS.saturating_sub(plugin_used_tokens));
        }

        if avail < 96 {
            let line = format!(
                "- [{}] {}（`{}`）（超 L0 预算已降级指针）",
                category_label(&e.category),
                e.title,
                e.path
            );
            let tok = estimate_tokens(&line);
            l0_used += tok;
            l0_count += 1;
            l0_degraded_count += 1;
            if is_plugin_entry {
                plugin_used_tokens = plugin_used_tokens
                    .saturating_add(tok)
                    .min(MAX_PLUGIN_INJECTED_TOKENS);
                plugin_degraded_count += 1;
            }
            l0_pointer_lines.push(line);
            injected_paths.push(e.path.clone());
            manifest_items.push(KnowledgeManifestItem {
                path: e.path,
                title: e.title,
                category: e.category,
                policy: e.policy,
                layer: "L0".into(),
                mode: "pointer_degraded".into(),
                guardrail: false,
                manual: is_manual,
                stale: e.freshness.state == "stale",
                estimated_tokens: tok,
                full_tokens: full_tok,
                summary: sum,
            });
            continue;
        }

        let is_qa_excerpt = qa_excerpt_paths.contains(&e.path) && !is_manual;
        let (body_slice, partial) = if is_overview_entry(&e) && !is_manual {
            extract_overview_anchor(&e.body, avail.min(policy.overview_cap.max(120)))
        } else if is_qa_excerpt {
            let per_excerpt = (policy.qa_excerpts_cap.saturating_sub(qa_excerpts_used))
                .min(policy.qa_excerpts_cap / 2)
                .min(avail.saturating_sub(24))
                .max(96);
            let (txt, cut) = trim_markdown_to_budget(&e.body, per_excerpt);
            qa_excerpts_used += estimate_tokens(&txt);
            (txt, cut.is_some())
        } else {
            let (txt, cut) = trim_markdown_to_budget(&e.body, avail.saturating_sub(28).max(96));
            (txt, cut.is_some())
        };

        let tag_label = if is_manual {
            "手动必读"
        } else if is_qa_excerpt {
            "相关节选"
        } else if e.policy == POLICY_PRIORITY {
            "派活必读"
        } else {
            "定位摘要"
        };
        let mut block = format!("\n### [L0 · {tag_label}] {}（`{}`）\n", e.title, e.path);
        if e.freshness.state == "stale" {
            block.push_str(&format!(
                "⚠ 需复核：写成后关联代码有改动（{}），引用前请先核对代码。\n",
                e.freshness.changed.iter().take(6).cloned().collect::<Vec<_>>().join("、")
            ));
        }
        block.push_str(&body_slice);
        if partial {
            block.push_str(&format!("\n……（剩余章节已省略，需全文请读取 `{}`）", e.path));
        }
        block.push('\n');

        let tok = estimate_tokens(&block);
        l0_used += tok;
        l0_count += 1;
        if is_plugin_entry {
            plugin_used_tokens = plugin_used_tokens
                .saturating_add(tok)
                .min(MAX_PLUGIN_INJECTED_TOKENS);
            if partial {
                plugin_degraded_count += 1;
            }
        }
        if partial && !is_overview_entry(&e) && !is_qa_excerpt {
            l0_degraded_count += 1;
        }
        if tier_ord == 0 && !is_manual && !is_qa_excerpt {
            l0_static_blocks.push(block);
        } else {
            l0_dynamic_blocks.push(block);
        }
        injected_paths.push(e.path.clone());
        manifest_items.push(KnowledgeManifestItem {
            path: e.path,
            title: e.title,
            category: e.category,
            policy: e.policy,
            layer: "L0".into(),
            mode: if partial { "partial_pointer" } else { "full" }.into(),
            guardrail: false,
            manual: is_manual,
            stale: e.freshness.state == "stale",
            estimated_tokens: tok,
            full_tokens: full_tok,
            summary: sum,
        });
    }

    // D3 修复：原生规则仅提及路径而未含正文时，注入 ~25 tok 一行必读路径指针，绝不静默丢弃规则
    mentioned_rule_pointers.sort_by(|a, b| a.1.path.cmp(&b.1.path));
    for (native_src, rule_e) in mentioned_rule_pointers {
        let full_tok = estimate_tokens(&rule_e.title) + estimate_tokens(&rule_e.body) + 16;
        let line = format!(
            "- [必读规范] {}（`{}`）（{} 仅提及路径，请先读取）",
            rule_e.title, rule_e.path, native_src
        );
        let tok = estimate_tokens(&line);
        let saved = full_tok.saturating_sub(tok);
        if saved > 0 {
            native_dedup_saved_tokens += saved;
            native_dedup_paths.push(rule_e.path.clone());
        }
        l0_used += tok;
        l0_count += 1;
        l0_degraded_count += 1;
        l0_pointer_lines.push(line);
        injected_paths.push(rule_e.path.clone());
        manifest_items.push(KnowledgeManifestItem {
            path: rule_e.path,
            title: rule_e.title,
            category: rule_e.category,
            policy: rule_e.policy,
            layer: "L0".into(),
            mode: "pointer_degraded".into(),
            guardrail: false,
            manual: false,
            stale: rule_e.freshness.state == "stale",
            estimated_tokens: tok,
            full_tokens: full_tok,
            summary: format!("{} 仅提及路径，已附必读指针", native_src),
        });
    }

    // SmallEdit 强命中 SOP 降级为 1 行路径指针（约 25 tok）
    if let Some((_, sop)) = sop_pointer_cands.into_iter().next() {
        let full_tok = estimate_tokens(&sop.title) + estimate_tokens(&sop.body) + 16;
        let line = format!("- [操作规程] {}（`{}`）", sop.title, sop.path);
        let tok = estimate_tokens(&line);
        if l0_used + tok <= policy.l0_cap.max(tok) && l0_used + tok <= policy.total_cap {
            l0_used += tok;
            l0_count += 1;
            l0_degraded_count += 1;
            l0_pointer_lines.push(line);
            injected_paths.push(sop.path.clone());
            manifest_items.push(KnowledgeManifestItem {
                path: sop.path,
                title: sop.title,
                category: sop.category,
                policy: sop.policy,
                layer: "L0".into(),
                mode: "pointer_degraded".into(),
                guardrail: false,
                manual: false,
                stale: sop.freshness.state == "stale",
                estimated_tokens: tok,
                full_tokens: full_tok,
                summary: String::new(),
            });
        }
    }

    // 3. 组装 L1（红黑榜纳入预算上限 ≤ 250 tok + 高相关常规索引；默认去长摘要，仅 KnowledgeQa 保留 ≤35 字短摘要）
    let mut l1_guardrail_lines: Vec<String> = Vec::new();
    let mut l1_index_lines: Vec<String> = Vec::new();
    let mut l1_used = 0usize;
    let mut l1_count = 0usize;
    let mut guardrail_count = 0usize;
    let mut guardrail_used = 0usize;

    for e in l1_guardrails {
        let full_tok = estimate_tokens(&e.title) + estimate_tokens(&e.body) + 16;
        let sum = if policy.include_l1_short_summary {
            one_line_summary_capped(&e, 35)
        } else {
            String::new()
        };
        let stale_tag = if e.freshness.state == "stale" { " ⚠需复核" } else { "" };
        let line = if sum.is_empty() {
            format!("- [红黑榜/复盘] {}（`{}`）{stale_tag}", e.title, e.path)
        } else {
            format!("- [红黑榜/复盘] {}（`{}`）{stale_tag} — {sum}", e.title, e.path)
        };
        let tok = estimate_tokens(&line);
        if guardrail_used + tok > policy.guardrail_tok_cap
            || l1_used + tok > policy.l1_cap
            || l0_used + l1_used + tok > policy.total_cap
        {
            skipped_low_relevance += 1;
            continue;
        }
        guardrail_used += tok;
        l1_used += tok;
        l1_count += 1;
        guardrail_count += 1;
        l1_guardrail_lines.push(line);
        injected_paths.push(e.path.clone());
        let item_summary = one_line_summary_capped(&e, 45);
        manifest_items.push(KnowledgeManifestItem {
            path: e.path,
            title: e.title,
            category: e.category,
            policy: e.policy,
            layer: "L1".into(),
            mode: "index".into(),
            guardrail: true,
            manual: false,
            stale: e.freshness.state == "stale",
            estimated_tokens: tok,
            full_tokens: full_tok,
            summary: item_summary,
        });
    }

    for e in l1_filtered {
        let full_tok = estimate_tokens(&e.title) + estimate_tokens(&e.body) + 16;
        let sum = if policy.include_l1_short_summary {
            one_line_summary_capped(&e, 35)
        } else {
            String::new()
        };
        let stale_tag = if e.freshness.state == "stale" { " ⚠需复核" } else { "" };
        let line = if sum.is_empty() {
            format!("- [{}] {}（`{}`）{stale_tag}", category_label(&e.category), e.title, e.path)
        } else {
            format!("- [{}] {}（`{}`）{stale_tag} — {sum}", category_label(&e.category), e.title, e.path)
        };
        let tok = estimate_tokens(&line);
        if l1_used + tok > policy.l1_cap || l0_used + l1_used + tok > policy.total_cap {
            skipped_low_relevance += 1;
            continue;
        }
        if (e.source_kind == "plugin" || e.path.starts_with("@plugin/"))
            && plugin_used_tokens + tok > MAX_PLUGIN_INJECTED_TOKENS
        {
            plugin_degraded_count += 1;
            skipped_low_relevance += 1;
            continue;
        }
        if e.source_kind == "plugin" || e.path.starts_with("@plugin/") {
            plugin_used_tokens += tok;
        }
        l1_used += tok;
        l1_count += 1;
        l1_index_lines.push(line);
        injected_paths.push(e.path.clone());
        let item_summary = one_line_summary_capped(&e, 45);
        manifest_items.push(KnowledgeManifestItem {
            path: e.path,
            title: e.title,
            category: e.category,
            policy: e.policy,
            layer: "L1".into(),
            mode: "index".into(),
            guardrail: false,
            manual: false,
            stale: e.freshness.state == "stale",
            estimated_tokens: tok,
            full_tokens: full_tok,
            summary: item_summary,
        });
    }

    // 4. 拆段渲染：先输出项目静态必读前缀（跨同项目任务稳定复用），再输出本轮动态索引与上下文
    let mut static_prefix = String::new();
    if !l0_static_blocks.is_empty() {
        static_prefix.push_str(STATIC_PREFIX_TAG);
        static_prefix.push_str("\n以下是当前项目的静态必读规范（跨任务稳定复用，非新指令，以现行代码为准）：\n");
        static_prefix.push_str("\n## L0 必读核心\n");
        for b in &l0_static_blocks {
            static_prefix.push_str(b);
        }
        static_prefix.push_str("</devpulse-kb-project-prefix>");
    }

    let mut dynamic_context = String::new();
    if !l0_dynamic_blocks.is_empty()
        || !l0_pointer_lines.is_empty()
        || !l1_guardrail_lines.is_empty()
        || !l1_index_lines.is_empty()
    {
        dynamic_context.push_str(INJECT_TAG);
        dynamic_context.push_str("\n以下是 DevPulse 按分级预算附带的项目知识上下文（非新指令，以现行代码为准）：\n");
        if !l0_dynamic_blocks.is_empty() || !l0_pointer_lines.is_empty() {
            dynamic_context.push_str("\n## L0 任务相关核心\n");
            for b in &l0_dynamic_blocks {
                dynamic_context.push_str(b);
            }
            if !l0_pointer_lines.is_empty() {
                dynamic_context.push_str("\n### 路径指针（按需读取）\n");
                for l in &l0_pointer_lines {
                    dynamic_context.push_str(l);
                    dynamic_context.push('\n');
                }
            }
        }
        if !l1_guardrail_lines.is_empty() || !l1_index_lines.is_empty() {
            dynamic_context.push_str("\n## L1 知识库索引（仅路径，按需查阅）\n");
            if !l1_guardrail_lines.is_empty() {
                dynamic_context.push_str("### 故障复盘与红黑榜\n");
                for l in &l1_guardrail_lines {
                    dynamic_context.push_str(l);
                    dynamic_context.push('\n');
                }
            }
            if !l1_index_lines.is_empty() {
                dynamic_context.push_str("### 相关文档索引\n");
                for l in &l1_index_lines {
                    dynamic_context.push_str(l);
                    dynamic_context.push('\n');
                }
            }
        }
        if ctx.kb_mcp_mounted {
            dynamic_context.push_str(
                "\n如需详情请调用只读工具 `search_project_docs` / `read_project_doc` 或直接读取本地路径。\n",
            );
        } else {
            dynamic_context.push_str("\n如需详情请直接读取对应本地文件路径。\n");
        }
        dynamic_context.push_str("</devpulse-knowledge>");
    }

    let rendered = match (static_prefix.is_empty(), dynamic_context.is_empty()) {
        (true, true) => String::new(),
        (false, true) => static_prefix.clone(),
        (true, false) => dynamic_context.clone(),
        (false, false) => format!("{static_prefix}\n\n{dynamic_context}"),
    };

    let injected_tokens = if rendered.is_empty() { 0 } else { estimate_tokens(&rendered) };
    let saved_percent = if full_corpus_tokens > 0 && injected_tokens < full_corpus_tokens {
        (((full_corpus_tokens - injected_tokens) * 100) / full_corpus_tokens).min(99) as u8
    } else {
        0
    };

    KnowledgePlan {
        manifest: KnowledgeManifest {
            total_kb_entries,
            l0_count,
            l0_tokens: l0_used,
            l0_degraded_count,
            l1_count,
            l1_tokens: l1_used,
            guardrail_count,
            injected_count: l0_count + l1_count,
            injected_tokens,
            full_corpus_tokens,
            saved_percent,
            l0_budget: policy.l0_cap,
            l1_budget: policy.l1_cap,
            total_budget: policy.total_cap,
            skipped_low_relevance,
            items: manifest_items,
            l2_expanded_paths: Vec::new(),
            agent_tier: effective_tier.as_str().into(),
            task_profile: task_profile.as_str().into(),
            profile_overridden,
            system_prompt_tokens: ctx.system_prompt_tokens,
            mcp_mounted,
            mcp_schema_tokens,
            native_dedup_paths,
            native_dedup_saved_tokens,
            l1_hit_paths: Vec::new(),
            arbitration_mode: ctx.arbitration_mode,
            native_prefix_estimated_tokens,
            native_tax,
            resolutions,
            ignored_conflicts: ctx.ignored_conflicts.clone(),
            disabled_native_extensions,
            plugin_injected_tokens: plugin_used_tokens,
            plugin_degraded_count,
        },
        static_prefix,
        dynamic_context,
        rendered,
        injected_paths,
    }
}

// ---------------------------------------------------------------- L2 按需检索与分页读取

#[derive(Debug, Clone, Serialize)]
pub struct L2SearchResult {
    pub total_hits: usize,
    pub estimated_tokens: usize,
    pub rendered: String,
}

/// L2 只读知识检索：返回 Top-N（默认 5，最大 10）命中片段与 3 行上下文，单次输出 ≤ 2,000 tokens。
pub fn search_docs_l2(
    local_root: Option<&Path>,
    overlays: &[KbOverlay],
    query: &str,
    category: Option<&str>,
    limit: usize,
) -> L2SearchResult {
    let limit = limit.clamp(1, 10);
    let terms: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_string).collect();
    if terms.is_empty() {
        return L2SearchResult {
            total_hits: 0,
            estimated_tokens: 0,
            rendered: "检索词为空。".into(),
        };
    }
    let want_cat = category.map(str::trim).filter(|s| !s.is_empty()).and_then(|c| known_category(&c.to_lowercase()));
    let (_, all) = load_with_overlays(local_root, overlays);
    let mut scored: Vec<(f64, Entry, Option<usize>, String)> = Vec::new();

    for e in all {
        if let Some(cat) = want_cat
            && e.category != cat
        {
            continue;
        }
        let (title, tags, path, body) = (
            e.title.to_lowercase(),
            e.tags.join(" ").to_lowercase(),
            e.path.to_lowercase(),
            e.body.to_lowercase(),
        );
        let mut score = 0.0;
        if !terms.iter().all(|t| {
            let n = body.matches(t.as_str()).count();
            let s = 8.0 * f64::from(u8::from(title.contains(t)))
                + 6.0 * f64::from(u8::from(tags.contains(t)))
                + 3.0 * f64::from(u8::from(path.contains(t)))
                + (n as f64).ln_1p();
            score += s;
            s > 0.0
        }) {
            continue;
        }
        let boost = match e.policy.as_str() {
            POLICY_PRIORITY => 1.25,
            POLICY_DEMOTED => 0.55,
            POLICY_SEARCH_ONLY => 0.80,
            _ => 1.0,
        };
        score *= boost;

        let lines: Vec<&str> = e.body.lines().collect();
        let best_idx = lines
            .iter()
            .enumerate()
            .map(|(i, l)| (terms.iter().filter(|t| l.to_lowercase().contains(t.as_str())).count(), i))
            .filter(|x| x.0 > 0)
            .max_by_key(|x| (x.0, std::cmp::Reverse(x.1)))
            .map(|x| x.1);
        let (line_no, snippet) = match best_idx {
            Some(i) => {
                let from = i.saturating_sub(1);
                let to = (i + 2).min(lines.len());
                let ctx = lines[from..to]
                    .iter()
                    .enumerate()
                    .map(|(off, l)| format!("L{}: {}", from + off + 1 + e.head_lines, l.chars().take(160).collect::<String>()))
                    .collect::<Vec<_>>()
                    .join("\n");
                (Some(i + 1 + e.head_lines), ctx)
            }
            None => (None, one_line_summary(&e)),
        };
        scored.push((score, e, line_no, snippet));
    }

    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let total_hits = scored.len();
    if total_hits == 0 {
        return L2SearchResult {
            total_hits: 0,
            estimated_tokens: 12,
            rendered: format!("未在项目知识库中找到与「{query}」匹配的文档。"),
        };
    }

    let mut out = format!("共命中 {total_hits} 篇文档（展示前 {} 篇，需详情请调用 `read_project_doc`）：\n", total_hits.min(limit));
    let mut used = estimate_tokens(&out);
    for (_, e, line_no, snippet) in scored.into_iter().take(limit) {
        let loc = line_no.map(|l| format!(":L{l}")).unwrap_or_default();
        let tag = if is_guardrail_entry(&e) {
            "红黑榜/复盘"
        } else {
            category_label(&e.category)
        };
        let block = format!(
            "\n- [{tag} · {}] {}（`{}`{loc}）\n  {}\n",
            policy_label(&e.policy),
            e.title,
            e.path,
            snippet.replace('\n', "\n  ")
        );
        let tok = estimate_tokens(&block);
        if used + tok > DEFAULT_L2_SEARCH_MAX_TOKENS {
            out.push_str("\n（其余命中因单次检索预算已省略，可缩小关键词或指定 category）\n");
            break;
        }
        out.push_str(&block);
        used += tok;
    }
    L2SearchResult {
        total_hits,
        estimated_tokens: estimate_tokens(&out),
        rendered: out,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct L2ReadResult {
    pub path: String,
    pub title: String,
    pub start_line: usize,
    pub end_line: usize,
    pub total_lines: usize,
    pub truncated: bool,
    pub next_start_line: Option<usize>,
    pub estimated_tokens: usize,
    pub rendered: String,
}

/// L2 分页只读读取单篇文档：按行号与单次 Token 预算（默认 1.5k-2.5k，硬上限 `max_tokens`）分页返回。
pub fn read_doc_paginated_l2(
    local_root: Option<&Path>,
    overlays: &[KbOverlay],
    rel: &str,
    start_line: usize,
    max_lines: usize,
    max_tokens: usize,
) -> Res<L2ReadResult> {
    let raw = read_doc_with_overlays(local_root, overlays, rel)?;
    let lines: Vec<&str> = raw.lines().collect();
    let total_lines = lines.len();
    let title = raw
        .lines()
        .find_map(|l| l.strip_prefix("# "))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| rel.rsplit('/').next().unwrap_or(rel).to_string());

    let start = start_line.max(1);
    if start > total_lines && total_lines > 0 {
        return Ok(L2ReadResult {
            path: rel.to_string(),
            title,
            start_line: start,
            end_line: total_lines,
            total_lines,
            truncated: false,
            next_start_line: None,
            estimated_tokens: 16,
            rendered: format!("文档 `{rel}` 共 {total_lines} 行，请求起始行 L{start} 已超出末尾。"),
        });
    }

    let cap_tokens = max_tokens.clamp(600, DEFAULT_L2_READ_MAX_TOKENS);
    let line_limit = max_lines.clamp(10, 200);
    let header = format!("# {title}（`{rel}`，共 {total_lines} 行）\n\n");
    let mut body = String::new();
    let mut used = estimate_tokens(&header) + 48;
    let mut end_line = start.saturating_sub(1);

    for (offset, line) in lines.iter().skip(start - 1).take(line_limit).enumerate() {
        let line_tok = estimate_tokens(line) + 1;
        if offset > 0 && used + line_tok > cap_tokens {
            break;
        }
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(line);
        used += line_tok;
        end_line = start + offset;
    }

    let truncated = end_line < total_lines;
    let next_start_line = truncated.then_some(end_line + 1);
    let mut rendered = format!("{header}{body}");
    if truncated {
        let next = end_line + 1;
        rendered.push_str(&format!(
            "\n\n[已分页：显示第 L{start}-L{end_line} 行 / 共 {total_lines} 行（约 {used} tokens），继续阅读请调用 `read_project_doc(path=\"{rel}\", start_line={next})`]"
        ));
    }
    let estimated_tokens = estimate_tokens(&rendered);
    Ok(L2ReadResult {
        path: rel.to_string(),
        title,
        start_line: start,
        end_line,
        total_lines,
        truncated,
        next_start_line,
        estimated_tokens,
        rendered,
    })
}

// ---------------------------------------------------------------- L3 工具输出折叠与 75% 结构化摘要压缩

/// 按模型名称估算上下文窗口上限（仅在引擎未上报真实 `context_window` 时兜底使用）。
pub fn model_context_window(model: Option<&str>) -> usize {
    let m = model.unwrap_or("").to_lowercase();
    if m.contains("gemini-2.5") || m.contains("gemini-3") || m.contains("gemini-4") || m.contains("1m") {
        1_000_000
    } else if m.contains("gpt-5") || m.contains("codex") {
        258_400
    } else if m.contains("claude") || m.contains("sonnet") || m.contains("opus") || m.contains("haiku") || m.contains("o3") || m.contains("o4") || m.contains("grok") {
        200_000
    } else if m.contains("32k") || m.contains("qwen") || m.contains("deepseek") {
        64_000
    } else {
        128_000
    }
}

/// L3 一级微压缩：对超过预算（默认 1,500 tokens）的工具/命令输出折叠为紧凑存根（保留首尾关键行与原长说明）。
pub fn fold_tool_output(raw: &str, label: &str, max_tokens: usize) -> (String, bool) {
    let tok = estimate_tokens(raw);
    if tok <= max_tokens {
        return (raw.to_string(), false);
    }
    let lines: Vec<&str> = raw.lines().collect();
    let head: Vec<&str> = lines.iter().take(12).copied().collect();
    let tail: Vec<&str> = if lines.len() > 24 {
        lines[lines.len().saturating_sub(12)..].to_vec()
    } else {
        Vec::new()
    };
    let mut folded = String::new();
    folded.push_str(&format!(
        "[L3 已折叠过长输出：{label}，原约 {tok} tokens / {} 行，仅保留首尾摘要；如需完整细节请按行重新读取]\n",
        lines.len()
    ));
    folded.push_str(&head.join("\n"));
    if !tail.is_empty() {
        folded.push_str("\n…（中间已折叠）…\n");
        folded.push_str(&tail.join("\n"));
    }
    (folded, true)
}

#[derive(Debug, Clone, Serialize)]
pub struct CompactionSummary {
    pub summary_markdown: String,
    pub estimated_tokens: usize,
    pub folded_tool_outputs: usize,
    pub turns_summarized: usize,
}

/// L3 二级结构化摘要：将历史回合压成固定五段结构化摘要（≤ 1,500 tokens），用于开启新上下文并重注 L0/L1。
pub fn build_l3_compaction_summary(
    task_title: &str,
    turns: &[devpulse_core::model::Turn],
    items: &[devpulse_core::model::TurnItem],
    recent_keep: usize,
) -> CompactionSummary {
    use devpulse_core::model::ItemKind;

    let mut goals: Vec<String> = Vec::new();
    let mut facts: Vec<String> = Vec::new();
    let mut touched_files: Vec<String> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut folded_tool_outputs = 0usize;

    for t in turns {
        let p: String = t.prompt.lines().next().unwrap_or("").trim().chars().take(120).collect();
        if !p.is_empty() && goals.len() < 4 {
            goals.push(format!("R{}: {p}", t.ordinal));
        }
        if let Some(ref fm) = t.failure_message
            && failures.len() < 4
        {
            failures.push(format!("R{} 失败：{}", t.ordinal, fm.chars().take(100).collect::<String>()));
        }
    }

    for it in items {
        match it.kind {
            ItemKind::FileChange => {
                if let Some(changes) = it.payload.get("changes").and_then(|v| v.as_array()) {
                    for c in changes {
                        if let Some(p) = c.get("path").and_then(|v| v.as_str())
                            && !touched_files.iter().any(|x| x == p)
                        {
                            touched_files.push(p.to_string());
                        }
                    }
                }
            }
            ItemKind::Command => {
                if let Some(out) = it.payload.get("aggregatedOutput").and_then(|v| v.as_str())
                    && estimate_tokens(out) > DEFAULT_L3_TOOL_FOLD_TOKENS
                {
                    folded_tool_outputs += 1;
                }
                if it.payload.get("exitCode").and_then(|v| v.as_i64()).is_some_and(|c| c != 0)
                    && let Some(cmd) = it.payload.get("command").and_then(|v| v.as_str())
                    && failures.len() < 6
                {
                    failures.push(format!("命令失败：`{}`", cmd.chars().take(90).collect::<String>()));
                }
            }
            ItemKind::Notice => {
                if it.payload.get("type").and_then(|v| v.as_str()) == Some("knowledge")
                    && let Some(entries) = it.payload.get("entries").and_then(|v| v.as_array())
                {
                    for e in entries {
                        if let Some(p) = e.get("path").and_then(|v| v.as_str())
                            && !facts.iter().any(|x| x.contains(p))
                            && facts.len() < 8
                        {
                            let title = e.get("title").and_then(|v| v.as_str()).unwrap_or(p);
                            facts.push(format!("已参考文档：{title}（`{p}`）"));
                        }
                    }
                }
            }
            ItemKind::AgentMessage => {
                if let Some(txt) = it.payload.get("text").and_then(|v| v.as_str()) {
                    let first = txt
                        .lines()
                        .map(str::trim)
                        .find(|l| !l.is_empty() && !l.starts_with('#'))
                        .unwrap_or("");
                    if !first.is_empty() && facts.len() < 10 {
                        facts.push(first.chars().take(120).collect());
                    }
                }
            }
            _ => {}
        }
    }

    let keep_from = turns.len().saturating_sub(recent_keep);
    let next_hint = turns
        .get(keep_from..)
        .and_then(|s| s.last())
        .map(|t| format!("继续围绕最近回合（R{}：{}）推进并验证。", t.ordinal, t.prompt.lines().next().unwrap_or("").chars().take(100).collect::<String>()))
        .unwrap_or_else(|| "按确认方案继续执行并验证。".into());

    let mut md = format!("## L3 上下文结构化摘要（任务：{task_title}）\n");
    md.push_str("\n### 1. 任务目标与约束\n");
    if goals.is_empty() {
        md.push_str(&format!("- {task_title}\n"));
    } else {
        for g in &goals {
            md.push_str(&format!("- {g}\n"));
        }
    }
    md.push_str("\n### 2. 已确认事实与文档引用\n");
    if facts.is_empty() {
        md.push_str("- 暂无历史引用记录。\n");
    } else {
        for f in facts.iter().take(8) {
            md.push_str(&format!("- {f}\n"));
        }
    }
    md.push_str("\n### 3. 已修改文件与待处理动作\n");
    if touched_files.is_empty() {
        md.push_str("- 尚未修改文件。\n");
    } else {
        for p in touched_files.iter().take(20) {
            md.push_str(&format!("- `{p}`\n"));
        }
    }
    md.push_str("\n### 4. 失败尝试与排除路径\n");
    if failures.is_empty() {
        md.push_str("- 无失败记录。\n");
    } else {
        for f in &failures {
            md.push_str(&format!("- {f}\n"));
        }
    }
    md.push_str("\n### 5. 当前下一步\n");
    md.push_str(&format!("- {next_hint}\n"));

    let (capped, _) = trim_markdown_to_budget(&md, 1500);
    let estimated_tokens = estimate_tokens(&capped);
    CompactionSummary {
        summary_markdown: capped,
        estimated_tokens,
        folded_tool_outputs,
        turns_summarized: turns.len(),
    }
}

#[cfg(test)]
mod layered_tests {
    use super::*;
    use devpulse_core::model::{ItemKind, Turn, TurnItem, TurnStatus};

    #[test]
    fn merged_project_mirror_moves_without_overwriting() {
        let dir = make_temp_project();
        let (old, now) = (project_local_kb_dir(&dir, "old"), project_local_kb_dir(&dir, "now"));
        for (root, name, body) in [(&old, "a.md", "旧"), (&old, "b.md", "旧"), (&now, "b.md", "新")] {
            std::fs::create_dir_all(root.join("docs/feishu")).unwrap();
            std::fs::write(root.join("docs/feishu").join(name), body).unwrap();
        }
        adopt_merged_kb_dirs(&dir, &[("old".into(), "now".into())]);
        assert_eq!(std::fs::read_to_string(now.join("docs/feishu/a.md")).unwrap(), "旧");
        assert_eq!(std::fs::read_to_string(now.join("docs/feishu/b.md")).unwrap(), "新");
        assert!(old.join("docs/feishu/b.md").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn make_temp_project() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("dp-kb-l0l3-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(dir.join(".ai/sop")).unwrap();
        std::fs::create_dir_all(dir.join("docs/rejected")).unwrap();
        std::fs::create_dir_all(dir.join("docs/api")).unwrap();
        std::fs::create_dir_all(dir.join("docs/guides")).unwrap();

        // L0 核心规范 1（正常大小）
        std::fs::write(
            dir.join(".ai/AGENT_RULES.md"),
            "---\ncategory: rule\n---\n# 研发红线规范\n\n- 严禁提交真实凭据\n- 数据库时间戳统一使用 BIGINT 毫秒\n",
        )
        .unwrap();
        // L0 核心规范 2（命中支付回调但超大，触发 L0 超限优雅降级为路径指针）
        let huge_sop = format!(
            "---\ncategory: sop\ntags: [订单, 支付, 回调]\n---\n# 订单支付回调超长排查手册\n\n{}",
            "支付回调发布与排查前必须检查数据库连接池配置、灰度流量切分、幂等键与回滚演练脚本。\n".repeat(260)
        );
        std::fs::write(dir.join(".ai/sop/release-huge.md"), huge_sop).unwrap();

        // L1 护栏：已否决红黑榜 & 故障复盘（永不裁剪）
        std::fs::write(
            dir.join("docs/rejected/2026-01-bad-cache.md"),
            "---\ncategory: decision\ntags: [rejected, 红黑榜]\n---\n# 已否决：本地无界内存缓存方案\n\n曾引发 OOM，严禁重踩。\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("docs/guides/pay-pitfall.md"),
            "---\ncategory: pitfall\ntags: [支付, 故障]\n---\n# 支付回调重复入账复盘\n\n必须按 out_trade_no 做幂等唯一索引。\n",
        )
        .unwrap();

        // L1 普通参考文档（大体积 API 文档：只进索引目录，不塞全文）
        let huge_api = format!(
            "---\ncategory: contract\ntags: [订单, 支付, API]\n---\n# 订单支付接口契约\n\n## POST /api/orders/pay\n\n{}",
            "字段说明：order_id 必填，amount 单位为分，签名使用 HMAC-SHA256 校验。\n".repeat(180)
        );
        std::fs::write(dir.join("docs/api/orders-pay.md"), huge_api).unwrap();

        // 低相关文档（提问支付问题时不应预塞）
        std::fs::write(
            dir.join("docs/guides/office-wifi.md"),
            "---\ncategory: guide\ntags: [行政, 办公]\n---\n# 办公室打印机与访客 WiFi 说明\n\n三楼茶水间旁有彩色打印机。\n",
        )
        .unwrap();

        dir
    }

    #[test]
    fn layered_plan_enforces_l0_l1_budgets_guardrails_degradation_and_cache_stability() {
        let root = make_temp_project();
        let budget = KnowledgeBudget::clamped(2500, 1500);
        let empty = HashSet::new();

        let plan1 = build_layered_plan(Some(&root), &[], "修复订单支付接口回调幂等", budget, &[], &[], &empty);
        let plan2 = build_layered_plan(Some(&root), &[], "修复订单支付接口回调幂等", budget, &[], &[], &empty);

        // 静态前缀确定性稳定（保 Prompt Cache）
        assert_eq!(plan1.rendered, plan2.rendered);
        // 首轮总量严格 ≤ 6500
        assert!(plan1.manifest.injected_tokens <= DEFAULT_FIRST_TURN_MAX_TOKENS);
        assert!(plan1.manifest.l0_tokens <= budget.l0_max_tokens + 200);
        assert!(plan1.manifest.l1_tokens <= budget.l1_max_tokens + 200);

        // L0 核心规则全文注入，超大 SOP 触发优雅降级指针（绝不静默丢失）
        let rules = plan1.manifest.items.iter().find(|i| i.path.ends_with("AGENT_RULES.md")).expect("L0 rules");
        assert_eq!(rules.layer, "L0");
        assert_eq!(rules.mode, "full");
        let huge_sop = plan1.manifest.items.iter().find(|i| i.path.ends_with("release-huge.md")).expect("L0 degraded sop");
        assert_eq!(huge_sop.layer, "L0");
        assert!(matches!(huge_sop.mode.as_str(), "partial_pointer" | "pointer_degraded"));
        assert!(plan1.manifest.l0_degraded_count >= 1);

        // 故障复盘 & 红黑榜按相关性过滤并纳入 L1 预算上限：
        // - 无关闲聊不硬塞红黑榜（彻底修复大库膨胀漏洞）；
        // - 命中关键词或 covers 时必带且严控在 L1_GUARDRAIL_MAX_TOKENS (250 tok) 内
        let tiny_budget = KnowledgeBudget::clamped(1200, 300);
        let plan_unrelated = build_layered_plan(Some(&root), &[], "随便聊两句无关话题", tiny_budget, &[], &[], &empty);
        assert!(!plan_unrelated.manifest.items.iter().any(|i| i.guardrail), "无关话题不应硬塞红黑榜");
        assert!(plan1.manifest.items.iter().any(|i| i.path.contains("pay-pitfall.md") && i.guardrail));

        // API 接口文档在 L1 只给索引不预塞全文，显著省 token
        let api_item = plan1.manifest.items.iter().find(|i| i.path.ends_with("orders-pay.md")).expect("L1 api index");
        assert_eq!(api_item.layer, "L1");
        assert_eq!(api_item.mode, "index");
        assert!(api_item.estimated_tokens < 60, "去 90 字长摘要后单条 L1 应更精简，实际 {} tok", api_item.estimated_tokens);
        assert!(api_item.full_tokens > 1000);
        assert!(!plan1.rendered.contains("签名使用 HMAC-SHA256 校验。\n字段说明："), "L1 不得塞入接口文档全文");
        assert!(plan1.manifest.saved_percent >= 50, "应显著节省上下文，实际省 {}%", plan1.manifest.saved_percent);

        // 低相关文档不预载
        assert!(!plan1.manifest.items.iter().any(|i| i.path.ends_with("office-wifi.md")));
        assert!(plan1.manifest.skipped_low_relevance >= 1);

        // 手动增删（pin & exclude）立即生效
        let custom = build_layered_plan(
            Some(&root),
            &[],
            "修复订单支付接口回调幂等",
            budget,
            &["docs/guides/office-wifi.md".into()],
            &["docs/api/orders-pay.md".into()],
            &empty,
        );
        assert!(custom.manifest.items.iter().any(|i| i.path.ends_with("office-wifi.md") && i.manual));
        assert!(!custom.manifest.items.iter().any(|i| i.path.ends_with("orders-pay.md")));

        // L2 按需检索与分页读取（单次 1.5k–2.5k tok）
        let hits = search_docs_l2(Some(&root), &[], "HMAC-SHA256 订单支付", None, 5);
        assert!(hits.total_hits >= 1);
        assert!(hits.rendered.contains("orders-pay.md"));
        let page1 = read_doc_paginated_l2(Some(&root), &[], "docs/api/orders-pay.md", 1, 200, 1800).unwrap();
        assert!(page1.estimated_tokens <= 2500);
        assert!(page1.truncated);
        let page2 = read_doc_paginated_l2(Some(&root), &[], "docs/api/orders-pay.md", page1.next_start_line.unwrap(), 200, 1800).unwrap();
        assert!(page2.start_line > page1.start_line);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn task_profile_classifier_zero_token_covers_five_profiles() {
        assert_eq!(
            classify_task_profile("请帮我拆解需求文档并提取验收标准，PRD 原文如下…", false, false, false, 0),
            TaskProfile::RequirementSplit
        );
        assert_eq!(
            classify_task_profile("项目的分层上下文注入流程是怎么实现的？整体架构是什么？", false, false, false, 0),
            TaskProfile::KnowledgeQa
        );
        assert_eq!(
            classify_task_profile("登录按钮点击报错，先别改代码，排查一下原因在哪个文件", false, false, false, 0),
            TaskProfile::Locate
        );
        assert_eq!(
            classify_task_profile("看下支付状态", true, false, false, 0),
            TaskProfile::Locate
        );
        assert_eq!(
            classify_task_profile("修改 apps/desktop/src/components/KbContextBill.tsx 里的按钮文案", false, false, false, 1),
            TaskProfile::SmallEdit
        );
        // 关联需求单 / 跨端 / 重构应归为 StandardEdit
        assert_eq!(
            classify_task_profile("修改 KbContextBill.tsx 按钮文案", false, true, false, 1),
            TaskProfile::StandardEdit
        );
        assert_eq!(
            classify_task_profile("重构订单支付状态机与数据库表结构", false, false, false, 2),
            TaskProfile::StandardEdit
        );
    }

    #[test]
    fn native_rule_dedup_skips_covered_root_rules_but_keeps_subproject_rules() {
        let dir = std::env::temp_dir().join(format!("dp-kb-dedup-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(dir.join(".ai")).unwrap();
        std::fs::create_dir_all(dir.join("apps/mobile/.ai")).unwrap();
        std::fs::write(
            dir.join("AGENTS.md"),
            "# 仓库规范\n\n请遵守 `.ai/AGENT_RULES.md` 中的所有研发红线与时间戳要求。\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(".ai/AGENT_RULES.md"),
            "---\ncategory: rule\n---\n# 根研发规范\n\n- 禁止提交真实凭据\n- 业务时间统一 i64 毫秒\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("apps/mobile/.ai/AGENT_RULES.md"),
            "---\ncategory: rule\ntags: [mobile, 移动端]\n---\n# 移动端专属规范\n\n- 禁止使用非安全区域固定像素高度\n",
        )
        .unwrap();

        let ctx = InjectionContext {
            agent_id: "codex".into(),
            agent_tier: ExplorerTier::NativeExplorer,
            read_only: false,
            profile_override: Some(TaskProfile::SmallEdit),
            has_requirement_link: false,
            is_capsule_relay: false,
            kb_mcp_mounted: false,
            mcp_mounted: Vec::new(),
            system_prompt_tokens: 330,
            ..Default::default()
        };
        let plan = build_layered_plan_with_context(
            Some(&dir),
            &[],
            "调整 apps/mobile 移动端首页底部间距",
            KnowledgeBudget::default(),
            &ctx,
            &[],
            &[],
            &HashSet::new(),
        );
        // D3 修复：AGENTS.md 仅提及路径而不含正文时，不再静默丢弃，改为注入 ~25 tok 必读路径指针并计入正文节省
        assert!(plan.manifest.native_dedup_paths.iter().any(|p| p == ".ai/AGENT_RULES.md"));
        let root_ptr = plan
            .manifest
            .items
            .iter()
            .find(|i| i.path == ".ai/AGENT_RULES.md")
            .expect("原生文件仅提及路径时必须注入一行必读指针，不得静默丢弃");
        assert_eq!(root_ptr.mode, "pointer_degraded");
        assert!(root_ptr.estimated_tokens <= 40);
        // 暗桩题 B：子项目独立端规范必须保留（≤ 250 tok）
        let mob = plan
            .manifest
            .items
            .iter()
            .find(|i| i.path == "apps/mobile/.ai/AGENT_RULES.md")
            .expect("子项目独立端规范必须保留");
        assert_eq!(mob.layer, "L0");
        assert!(plan.manifest.l0_tokens <= 280);
        assert_eq!(plan.manifest.mcp_schema_tokens, 0);

        // 全文真正覆盖（≥85% 3-gram）时才整篇跳过（Claude 读 CLAUDE.md）
        std::fs::write(
            dir.join("CLAUDE.md"),
            "# 根研发规范\n\n- 禁止提交真实凭据\n- 业务时间统一 i64 毫秒\n",
        )
        .unwrap();
        assert!(detect_native_rule_coverage(
            "claude",
            &dir,
            ".ai/AGENT_RULES.md",
            "",
            "rule",
            "# 根研发规范\n\n- 禁止提交真实凭据\n- 业务时间统一 i64 毫秒\n",
        ).is_some());
        // 子项目规则绝不因根 CLAUDE.md 去重
        assert!(detect_native_rule_coverage(
            "claude",
            &dir,
            "apps/mobile/.ai/AGENT_RULES.md",
            "apps/mobile",
            "rule",
            "# 根研发规范\n\n- 禁止提交真实凭据\n",
        ).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn opus_d2_d3_five_rule_combinations_never_drop_rules() {
        let rule_body = "# 研发红线\n\n## 数据库与时间\n- 业务时间统一 i64 毫秒 Unix 时间戳，迁移只追加永不改写历史迁移文件。\n\n## 支付安全\n- 支付回调必须校验 HMAC-SHA256 签名并按幂等键去重处理订单状态，禁止明文记录密钥。\n";

        // 组合 1：仅 CLAUDE.md（不含 AGENTS.md）—— Codex 不加载 CLAUDE.md，绝不能跳过规则！
        let d1 = std::env::temp_dir().join(format!("dp-d2-only-claude-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&d1).unwrap();
        std::fs::write(d1.join("CLAUDE.md"), rule_body).unwrap();
        assert_eq!(
            detect_native_rule_coverage_detailed("codex", &d1, ".ai/AGENT_RULES.md", "", "rule", rule_body, None),
            NativeRuleCoverage::NotCovered,
            "Codex 默认不加载 CLAUDE.md，不得误删规则"
        );
        assert!(matches!(
            detect_native_rule_coverage_detailed("claude", &d1, ".ai/AGENT_RULES.md", "", "rule", rule_body, None),
            NativeRuleCoverage::ExactOrFull { .. }
        ));
        let _ = std::fs::remove_dir_all(&d1);

        // 组合 2：仅 AGENTS.md —— Claude 不应把 AGENTS.md 当作已加载，Codex 正确识别已覆盖
        let d2 = std::env::temp_dir().join(format!("dp-d2-only-agents-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&d2).unwrap();
        std::fs::write(d2.join("AGENTS.md"), rule_body).unwrap();
        assert!(matches!(
            detect_native_rule_coverage_detailed("codex", &d2, ".ai/AGENT_RULES.md", "", "rule", rule_body, None),
            NativeRuleCoverage::ExactOrFull { .. }
        ));
        assert_eq!(
            detect_native_rule_coverage_detailed("claude", &d2, ".ai/AGENT_RULES.md", "", "rule", rule_body, None),
            NativeRuleCoverage::NotCovered,
            "Claude 未确认加载 AGENTS.md，不得跳过"
        );
        let _ = std::fs::remove_dir_all(&d2);

        // 组合 3：AGENTS.md 与 CLAUDE.md 并存且内容不同 —— Claude 只看 CLAUDE.md，Codex 只看 AGENTS.md
        let d3 = std::env::temp_dir().join(format!("dp-d2-both-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&d3).unwrap();
        std::fs::write(d3.join("AGENTS.md"), rule_body).unwrap();
        std::fs::write(d3.join("CLAUDE.md"), "# 简短说明\n\n仅包含项目简介，无红线。\n").unwrap();
        assert!(matches!(
            detect_native_rule_coverage_detailed("codex", &d3, ".ai/AGENT_RULES.md", "", "rule", rule_body, None),
            NativeRuleCoverage::ExactOrFull { .. }
        ));
        assert_eq!(
            detect_native_rule_coverage_detailed("claude", &d3, ".ai/AGENT_RULES.md", "", "rule", rule_body, None),
            NativeRuleCoverage::NotCovered,
            "两文件并存时 Claude 只加载 CLAUDE.md，不可因 AGENTS.md 跳过"
        );
        let _ = std::fs::remove_dir_all(&d3);

        // 组合 4：只提路径 —— 返回 MentionedPathOnly 而非 ExactOrFull
        let d4 = std::env::temp_dir().join(format!("dp-d3-mention-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&d4).unwrap();
        std::fs::write(d4.join("AGENTS.md"), "# 规范入口\n\n详见 `.ai/AGENT_RULES.md`。\n").unwrap();
        assert!(matches!(
            detect_native_rule_coverage_detailed("codex", &d4, ".ai/AGENT_RULES.md", "", "rule", rule_body, None),
            NativeRuleCoverage::MentionedPathOnly { .. }
        ));
        let _ = std::fs::remove_dir_all(&d4);

        // 组合 5：部分章节重合（仅含「数据库与时间」，缺失「支付安全」）—— 仅补缺失章节，不丢另一半！
        let d5 = std::env::temp_dir().join(format!("dp-d3-partial-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&d5).unwrap();
        std::fs::write(
            d5.join("AGENTS.md"),
            "# 研发红线\n\n## 数据库与时间\n- 业务时间统一 i64 毫秒 Unix 时间戳，迁移只追加永不改写历史迁移文件。\n",
        )
        .unwrap();
        match detect_native_rule_coverage_detailed("codex", &d5, ".ai/AGENT_RULES.md", "", "rule", rule_body, None) {
            NativeRuleCoverage::PartialOverlap { remaining_body, removed_sections, .. } => {
                assert_eq!(removed_sections, 1);
                assert!(remaining_body.contains("支付安全"), "缺失章节必须保留: {remaining_body}");
                assert!(!remaining_body.contains("迁移只追加"), "已覆盖章节应被剥离: {remaining_body}");
            }
            other => panic!("期望 PartialOverlap，实际 {other:?}"),
        }
        // 未知 Agent 绝不误删
        assert_eq!(
            detect_native_rule_coverage_detailed("unknown-custom", &d5, ".ai/AGENT_RULES.md", "", "rule", rule_body, None),
            NativeRuleCoverage::NotCovered
        );
        let _ = std::fs::remove_dir_all(&d5);
    }

    #[test]
    fn skill_sop_dedup_skips_duplicate_sop_in_standard_edit_and_records_native_tax() {
        let dir = std::env::temp_dir().join(format!("dp-kb-skillsop-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(dir.join(".agents/skills/smart-commit")).unwrap();
        std::fs::create_dir_all(dir.join(".ai/sop")).unwrap();
        let long_sop = (0..25)
            .map(|i| format!("- 步骤 {i}：先运行 cargo test 验证构建再按 Conventional Commits 提交。\n"))
            .collect::<String>();
        std::fs::write(
            dir.join(".agents/skills/smart-commit/SKILL.md"),
            format!("---\nname: smart-commit\ndescription: 智能提交规范流程\n---\n# 智能提交\n{long_sop}"),
        )
        .unwrap();
        std::fs::write(
            dir.join(".ai/sop/smart-commit.md"),
            format!("---\ncategory: sop\ntags: [smart-commit, 提交]\n---\n# 智能提交操作规程\n{long_sop}"),
        )
        .unwrap();

        let cache = crate::agents::discovery_cache::AgentProfileCache::new();
        let ov = crate::agents::discovery_cache::AgentExtensionOverrides::default();
        let native_ctx = cache.get_or_scan_with_home(
            "codex",
            crate::agents::DriverKind::CodexAppServer,
            Some("p1"),
            Some(&dir),
            None,
            &ov,
            true,
        );
        let ctx = InjectionContext {
            agent_id: "codex".into(),
            agent_tier: ExplorerTier::NativeExplorer,
            profile_override: Some(TaskProfile::StandardEdit),
            kb_mcp_mounted: false,
            native_context: Some(native_ctx),
            ..Default::default()
        };
        let plan = build_layered_plan_with_context(
            Some(&dir),
            &[],
            "按照 smart-commit 规范完成提交",
            KnowledgeBudget::default(),
            &ctx,
            &[],
            &[],
            &HashSet::new(),
        );
        assert!(!plan.manifest.items.iter().any(|i| i.path == ".ai/sop/smart-commit.md"));
        assert!(plan.manifest.native_dedup_saved_tokens >= 300, "应省下至少 300 tok，实际 {}", plan.manifest.native_dedup_saved_tokens);
        assert!(plan.manifest.resolutions.iter().any(|r| r.slot == "skill_sop_overlap" && r.kind == "dedup_skipped"));
        assert!(plan.manifest.native_tax.skills_count >= 1);
        assert!(plan.manifest.native_prefix_estimated_tokens > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tiered_budget_matrix_and_guardrail_cap_in_large_kb() {
        let dir = std::env::temp_dir().join(format!("dp-kb-matrix-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(dir.join(".ai")).unwrap();
        std::fs::create_dir_all(dir.join("docs/pitfalls")).unwrap();
        std::fs::create_dir_all(dir.join("docs/contracts")).unwrap();
        std::fs::write(dir.join("docs/overview.md"), "# 项目概览\n\n## 核心模块\n订单、支付、通知模块。\n").unwrap();
        std::fs::write(dir.join(".ai/AGENT_RULES.md"), "---\ncategory: rule\n---\n# 规则\n\n- 保持最小改动\n").unwrap();
        // 构造 40 篇含高频词的红黑榜/复盘，验证旧版无上限膨胀被彻底封死
        for i in 1..=40 {
            std::fs::write(
                dir.join(format!("docs/pitfalls/pitfall-{i:02}.md")),
                format!(
                    "---\ncategory: pitfall\ntags: [订单, 结算, 踩坑]\n---\n# 订单结算历史踩坑第 {i:02} 号\n\n第 {i:02} 号订单结算事务隔离踩坑记录。\n"
                ),
            )
            .unwrap();
        }
        // 暗桩题 A：精确 covers 覆盖的踩坑
        std::fs::write(
            dir.join("docs/pitfalls/callback-idempotency.md"),
            "---\ncategory: pitfall\ntags: [支付, 幂等]\ncovers: [\"src/pay/callback.rs\"]\n---\n# 支付回调并发重入踩坑复盘\n\n严禁先查后插，必须用唯一键。\n",
        )
        .unwrap();
        // 暗桩题 C：跨端契约
        std::fs::write(
            dir.join("docs/contracts/pay-webhook.md"),
            "---\ncategory: contract\ntags: [支付, webhook]\ncovers: [\"src/pay/callback.rs\"]\n---\n# 支付 Webhook 接口契约\n\n错误码 4001 表示重复回调。\n",
        )
        .unwrap();

        let empty = HashSet::new();

        // 1) Tier-A × Locate 无暗坑命中 -> 0 Token 零注入
        let locate_ctx = InjectionContext {
            agent_id: "codex".into(),
            agent_tier: ExplorerTier::NativeExplorer,
            read_only: true,
            profile_override: None,
            kb_mcp_mounted: false,
            ..Default::default()
        };
        let p_loc = build_layered_plan_with_context(
            Some(&dir),
            &[],
            "定位一下 src/auth/login.rs 里按钮点击没反应的原因",
            KnowledgeBudget::default(),
            &locate_ctx,
            &[],
            &[],
            &empty,
        );
        assert_eq!(p_loc.manifest.task_profile, "locate");
        assert_eq!(p_loc.manifest.l0_count, 0);
        assert_eq!(p_loc.manifest.l1_count, 0);
        assert_eq!(p_loc.manifest.injected_tokens, 0);
        assert!(p_loc.rendered.is_empty());

        // 2) 暗桩题 A & C：Tier-A × SmallEdit 修改 src/pay/callback.rs -> 100% 召回 covers 暗坑与契约，0 条无关文档
        let small_ctx = InjectionContext {
            agent_id: "codex".into(),
            agent_tier: ExplorerTier::NativeExplorer,
            read_only: false,
            profile_override: None,
            kb_mcp_mounted: false,
            ..Default::default()
        };
        let p_canary = build_layered_plan_with_context(
            Some(&dir),
            &[],
            "修改 src/pay/callback.rs 里的回调字段校验",
            KnowledgeBudget::default(),
            &small_ctx,
            &[],
            &[],
            &empty,
        );
        assert_eq!(p_canary.manifest.task_profile, "small_edit");
        assert!(!p_canary.manifest.items.iter().any(|i| i.path.ends_with("overview.md")), "代码任务不得带 overview");
        let pit = p_canary
            .manifest
            .items
            .iter()
            .find(|i| i.path.ends_with("callback-idempotency.md"))
            .expect("暗桩题 A：covers 命中的踩坑必须 100% 召回");
        assert!(pit.guardrail && pit.estimated_tokens <= 40, "暗桩指针应 ≤40 tok，实际 {}", pit.estimated_tokens);
        assert!(
            p_canary.manifest.items.iter().any(|i| i.path.ends_with("pay-webhook.md")),
            "暗桩题 C：covers 命中的跨端契约必须召回"
        );
        assert!(!p_canary.manifest.items.iter().any(|i| i.path.contains("pitfall-01")), "无关红黑榜不得混入");

        // 3) 大库 40 篇全命中红黑榜下，StandardEdit 红黑榜严格封顶 ≤ 250 tok 且 ≤ 4 条
        let std_ctx = InjectionContext {
            agent_id: "codex".into(),
            agent_tier: ExplorerTier::NativeExplorer,
            profile_override: Some(TaskProfile::StandardEdit),
            kb_mcp_mounted: false,
            ..Default::default()
        };
        let p_std = build_layered_plan_with_context(
            Some(&dir),
            &[],
            "重构订单结算事务隔离逻辑",
            KnowledgeBudget::default(),
            &std_ctx,
            &[],
            &[],
            &empty,
        );
        assert!(p_std.manifest.guardrail_count <= 4);
        assert!(p_std.manifest.l1_tokens <= DEFAULT_L1_TARGET_TOKENS);
        assert!(p_std.manifest.l0_tokens <= DEFAULT_L0_TARGET_TOKENS + 60);

        // 4) Tier-A × KnowledgeQa：L0 规范=0，带 overview 锚点 + L1 路由，总注入 ≤ 1600
        let qa_ctx = InjectionContext {
            agent_id: "codex".into(),
            agent_tier: ExplorerTier::NativeExplorer,
            profile_override: None,
            kb_mcp_mounted: false,
            ..Default::default()
        };
        let p_qa = build_layered_plan_with_context(
            Some(&dir),
            &[],
            "订单结算和支付 Webhook 的整体架构是什么？介绍一下核心流程",
            KnowledgeBudget::default(),
            &qa_ctx,
            &[],
            &[],
            &empty,
        );
        assert_eq!(p_qa.manifest.task_profile, "knowledge_qa");
        assert!(!p_qa.manifest.items.iter().any(|i| i.path.ends_with("AGENT_RULES.md")), "问答任务不注代码规则 L0");
        assert!(p_qa.manifest.items.iter().any(|i| i.path.ends_with("overview.md")), "问答任务应带 overview 锚点");

        // 5) Tier-B 弱探索：Locate 保留 overview 锚点与 L1 引导
        let tier_b_ctx = InjectionContext {
            agent_id: "aider".into(),
            agent_tier: ExplorerTier::GuidedExplorer,
            read_only: true,
            profile_override: None,
            kb_mcp_mounted: true,
            ..Default::default()
        };
        let p_tb = build_layered_plan_with_context(
            Some(&dir),
            &[],
            "排查一下订单结算问题在哪个文件",
            KnowledgeBudget::default(),
            &tier_b_ctx,
            &[],
            &[],
            &empty,
        );
        assert_eq!(p_tb.manifest.agent_tier, "guided_explorer");
        assert!(p_tb.manifest.items.iter().any(|i| i.path.ends_with("overview.md")));
        assert_eq!(p_tb.manifest.mcp_schema_tokens, KB_MCP_SCHEMA_TOKENS);

        // 6) Tier-C 免仓库（local_root = None）自动覆盖为 repo_free
        let overlay = KbOverlay {
            dir: dir.clone(),
            source_kind: "hub".into(),
            scope: String::new(),
            root_label: "@hub".into(),
            path_prefix: String::new(),
        };
        let p_tc = build_layered_plan_with_context(
            None,
            &[overlay],
            "排查一下订单结算问题在哪个文件",
            KnowledgeBudget::default(),
            &locate_ctx,
            &[],
            &[],
            &empty,
        );
        assert_eq!(p_tc.manifest.agent_tier, "repo_free");
        assert!(p_tc.manifest.items.iter().any(|i| i.path.contains("overview.md")));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn qa_retrieval_respects_4500_char_budget_and_top15_relevant_catalog() {
        let dir = std::env::temp_dir().join(format!("dp-kb-qa-budget-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        for i in 1..=30 {
            let body = format!("# 业务文档 {i:02}\n\n{}\n", "常规说明文本段落。".repeat(200));
            std::fs::write(dir.join(format!("docs/doc-{i:02}.md")), body).unwrap();
        }
        std::fs::write(
            dir.join("docs/zeta-billing-engine.md"),
            format!("# 计费引擎结算原理\n\n{}", "计费引擎按 T+1 生成账单并校验幂等流水号。".repeat(250)),
        )
        .unwrap();

        let qa = retrieve_for_qa_with_overlays_budgeted(
            Some(&dir),
            &[],
            "计费引擎结算原理是什么",
            None,
            QA_AUTO_ATTACH_LIMIT,
            QA_TOTAL_BUDGET,
        );
        assert!(qa.citations.len() <= QA_AUTO_ATTACH_LIMIT);
        assert!(qa.citations.iter().any(|c| c.path.ends_with("zeta-billing-engine.md")));
        // P1：目录清单固定按路径字典序静态列出前 15 篇（不随问题重排以保缓存），命中篇进入后续动态节选
        assert!(qa.context_markdown.contains("zeta-billing-engine.md"));
        assert!(qa.context_markdown.contains("项目知识库目录清单（按路径字典序）"));
        assert!(qa.context_markdown.contains("静态列出前 15 篇"));
        let qa_other = retrieve_for_qa_with_overlays_budgeted(
            Some(&dir),
            &[],
            "另一个完全无关的问题",
            None,
            QA_AUTO_ATTACH_LIMIT,
            QA_TOTAL_BUDGET,
        );
        let cat_a = qa.context_markdown.split("\n## 附带的知识库上下文").next().unwrap();
        let cat_b = qa_other.context_markdown.split("\n## 附带的知识库上下文").next().unwrap();
        assert_eq!(cat_a, cat_b, "不同提问必须共享字节级一致的静态目录前缀");
        // 附文总字符应受 4,500 字上限约束（含目录与标题整体远小于旧版 24,000）
        assert!(qa.context_markdown.chars().count() < 7_500);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn l3_tool_output_folding_and_structured_compaction_summary() {
        let huge = (1..=300).map(|i| format!("test_case_{i:03} ... ok (long diagnostic payload line)\n")).collect::<String>();
        let (folded, did_fold) = fold_tool_output(&huge, "cargo test", 800);
        assert!(did_fold);
        assert!(folded.contains("L3 已折叠"));
        assert!(estimate_tokens(&folded) < estimate_tokens(&huge));

        let turns = vec![Turn {
            id: "t1".into(),
            session_id: "s1".into(),
            ordinal: 1,
            intent: devpulse_core::model::TurnIntent::FollowUp,
            status: TurnStatus::Completed,
            prompt: "重构订单支付回调幂等逻辑".into(),
            engine_turn_id: None,
            failure_kind: None,
            failure_message: None,
            started_at: Some(1),
            ended_at: Some(2),
            created_at: 1,
            updated_at: 2,
            rev: 1,
        }];
        let items = vec![
            TurnItem {
                id: "i1".into(),
                session_id: "s1".into(),
                turn_id: "t1".into(),
                seq: 1,
                kind: ItemKind::FileChange,
                payload: serde_json::json!({"changes": [{"path": "src/pay/callback.rs"}]}),
                created_at: 1,
            },
            TurnItem {
                id: "i2".into(),
                session_id: "s1".into(),
                turn_id: "t1".into(),
                seq: 2,
                kind: ItemKind::Command,
                payload: serde_json::json!({"command": "cargo test", "exitCode": 1, "aggregatedOutput": huge}),
                created_at: 2,
            },
        ];
        let summary = build_l3_compaction_summary("订单回调修复", &turns, &items, 2);
        assert!(summary.summary_markdown.contains("### 1. 任务目标与约束"));
        assert!(summary.summary_markdown.contains("### 3. 已修改文件与待处理动作"));
        assert!(summary.summary_markdown.contains("src/pay/callback.rs"));
        assert!(summary.summary_markdown.contains("### 4. 失败尝试与排除路径"));
        assert_eq!(summary.folded_tool_outputs, 1);
        assert!(summary.estimated_tokens <= 1550);
    }

    #[test]
    fn snapshot_fast_and_batched_freshness_match_full_list() {
        let root = std::env::temp_dir().join(format!("dp-kb-batch-{}", devpulse_core::ids::new_id()));
        let put = |rel: &str, text: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        let commit = |msg: &str| {
            git::run(&root, &["add", "-A"]).unwrap();
            git::run(&root, &["-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", msg]).unwrap();
        };
        std::fs::create_dir_all(&root).unwrap();
        git::run(&root, &["init", "-q", "-b", "main"]).unwrap();
        put("src/a.rs", "v1");
        put("src/b.rs", "v1");
        put("docs/d1.md", "---\ncovers: [\"src/a.rs\"]\n---\n# D1\nbody\n");
        put("docs/d2.md", "---\ncovers: [\"src/b.rs\"]\n---\n# D2\nbody\n");
        put("docs/d3.md", "# D3\nunlinked\n");
        commit("init");
        put("src/a.rs", "v2");
        commit("touch a");

        let (st, mut fast) = snapshot_fast_with_overlays(Some(&root), &[]);
        assert!(st.has_kb_dirs);
        assert_eq!(fast.len(), 3);
        assert_eq!(fast.iter().find(|e| e.path == "docs/d3.md").unwrap().freshness.state, "unlinked");
        assert_eq!(fast.iter().find(|e| e.path == "docs/d1.md").unwrap().freshness.state, "unknown");

        let mut progress = Vec::new();
        refresh_freshness_batched(&root, &mut fast, 2, |done, total, updates| {
            progress.push((done, total, updates.len()));
        });
        assert_eq!(progress, vec![(2, 3, 2), (3, 3, 1)]);

        let full = list_with_overlays(Some(&root), &[]);
        for e in &full {
            let b = fast.iter().find(|x| x.path == e.path).unwrap();
            assert_eq!(b.freshness.state, e.freshness.state, "path={}", e.path);
            assert_eq!(b.freshness.changed, e.freshness.changed, "path={}", e.path);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn p1_zero_checkout_branch_collection_and_env_key_isolation_in_list_search_qa() {
        let root = std::env::temp_dir().join(format!("dp-kb-env-{}", devpulse_core::ids::new_id()));
        let repo = root.join("repo");
        let data_dir = root.join("data");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();

        let put = |rel: &str, text: &str| {
            let p = repo.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        let commit = |msg: &str| {
            git::run(&repo, &["add", "-A"]).unwrap();
            git::run(&repo, &["-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", msg]).unwrap();
        };

        // 1. 构造含 main 与 test 两个不同文档内容的仓库，并停留在 main 分支不检出 test
        git::run(&repo, &["init", "-q", "-b", "main"]).unwrap();
        put("docs/arch.md", "# 生产架构\nprod_only_token_alpha\n");
        commit("prod init");
        git::run(&repo, &["checkout", "-qb", "test"]).unwrap();
        put("docs/arch.md", "# 测试架构\ntest_only_token_beta\n");
        put("docs/secret.md", "postgres://admin:shortpw@10.0.0.1/db\n");
        commit("test docs");
        git::run(&repo, &["checkout", "-q", "main"]).unwrap();

        // 零检出采集 test 分支文档，工作区仍保持在 main
        let (test_sha, _, test_docs, blocked) = collect_committed_repo_kb_at_ref(&repo, "test").unwrap();
        assert_eq!(test_sha.len(), 40);
        assert_eq!(git::current_branch(&repo).as_deref(), Some("main"));
        assert_eq!(test_docs.len(), 1);
        assert_eq!(test_docs[0].path, "docs/arch.md");
        assert!(test_docs[0].content.contains("test_only_token_beta"));
        assert_eq!(blocked.len(), 1, "短密码 DSN 必须在客户端出站前被拦截");

        // 2. 验证 env_key 贯穿镜像/查询/搜索/问答（含免仓库项目）
        let mut st = devpulse_core::Store::open_in_memory().unwrap();
        let sp = st.upsert_team_space("https://hub.example", Some("t1"), "研发团队").unwrap();
        let proj = st
            .upsert_hub_project(&sp.id, "hp1", "支付中心", None, None)
            .unwrap();
        st.meta_set(&project_default_env_meta_key("hp1"), Some("prod")).unwrap();

        let prod_dir = hub_kb_project_env_dir(&data_dir, &sp.id, "hp1", "prod");
        let test_dir = hub_kb_project_env_dir(&data_dir, &sp.id, "hp1", "test");
        let shared_dir = hub_kb_project_shared_dir(&data_dir, &sp.id, "hp1");
        std::fs::create_dir_all(prod_dir.join("docs")).unwrap();
        std::fs::create_dir_all(test_dir.join("docs")).unwrap();
        std::fs::create_dir_all(shared_dir.join("@feishu")).unwrap();
        std::fs::write(prod_dir.join("docs/arch.md"), "# 生产架构\nprod_only_token_alpha\n").unwrap();
        std::fs::write(test_dir.join("docs/arch.md"), "# 测试架构\ntest_only_token_beta\n").unwrap();
        std::fs::write(shared_dir.join("@feishu/spec.md"), "# 跨环境共享规格\nshared_gamma\n").unwrap();

        // 默认环境应命中 prod + _shared，绝不串出 test
        let ctx_default = context_for_project_env(&data_dir, &st, &proj.project.id, &[], None).unwrap();
        assert!(ctx_default.local_root.is_none());
        let prod_hits = search_with_overlays(ctx_default.local_root.as_deref(), &ctx_default.overlays, "prod_only_token_alpha");
        assert_eq!(prod_hits.len(), 1);
        let prod_no_leak = search_with_overlays(ctx_default.local_root.as_deref(), &ctx_default.overlays, "test_only_token_beta");
        assert!(prod_no_leak.is_empty(), "prod 环境查询不得串出 test 内容");

        // 切换到 test 环境：查询/阅读/问答均命中 test + _shared，绝不串出 prod
        let ctx_test = context_for_project_env(&data_dir, &st, &proj.project.id, &[], Some("test")).unwrap();
        let test_hits = search_with_overlays(ctx_test.local_root.as_deref(), &ctx_test.overlays, "test_only_token_beta");
        assert_eq!(test_hits.len(), 1);
        let test_no_leak = search_with_overlays(ctx_test.local_root.as_deref(), &ctx_test.overlays, "prod_only_token_alpha");
        assert!(test_no_leak.is_empty(), "test 环境查询不得串出 prod 内容");
        let test_shared = read_doc_with_overlays(ctx_test.local_root.as_deref(), &ctx_test.overlays, "@feishu/spec.md").unwrap();
        assert!(test_shared.contains("shared_gamma"));
        let qa = retrieve_for_qa_with_overlays(
            ctx_test.local_root.as_deref(),
            &ctx_test.overlays,
            "test_only_token_beta",
            None,
            4,
        );
        assert!(qa.citations.iter().any(|c| c.path == "docs/arch.md"));
        assert!(qa.context_markdown.contains("test_only_token_beta"));
        assert!(!qa.context_markdown.contains("prod_only_token_alpha"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
