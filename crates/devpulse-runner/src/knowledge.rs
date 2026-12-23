//! 项目知识库：以仓库 `docs/` 的 Markdown 为唯一存储，元数据写在文件头（front matter）。
//!
//! - 检索：即时扫描，不建索引，文件怎么改都不会与索引脱节；
//! - 派活注入：按任务描述挑选相关条目，附在首条消息之后；
//! - 保鲜：文档之后，其关联代码（`covers`，或正文里用反引号写出的文件路径）又有改动，即标为“待更新”。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::UNIX_EPOCH;

use regex::Regex;
use serde::Serialize;

use crate::git;
use crate::project;

/// 注入块的起始标记；引擎回显用户消息时据此剔除，不在会话里重复展示。
pub const INJECT_TAG: &str = "<devpulse-knowledge>";
const MAX_FILE: u64 = 512 * 1024;
const EXCERPT: usize = 1600;

type Res<T> = std::result::Result<T, String>;

#[derive(Debug, Clone, Default, Serialize)]
pub struct Freshness {
    /// `fresh` / `stale` / `unlinked`（没有关联代码）/ `unknown`（无法比对）
    pub state: String,
    /// 文档之后有改动的关联文件（最多 20 个）
    pub changed: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Entry {
    /// 相对 docs/ 的路径
    pub path: String,
    pub title: String,
    /// decision / architecture / pitfall / contract / guide
    pub category: String,
    pub tags: Vec<String>,
    pub covers: Vec<String>,
    /// covers 由正文推断而来（文件头未声明）
    pub inferred: bool,
    pub summary: String,
    pub updated_at: i64,
    pub verified: Option<String>,
    pub freshness: Freshness,
    #[serde(skip)]
    body: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Hit {
    pub path: String,
    /// 命中行（1 起，相对整个文件）；仅标题或标签命中时为空
    pub line: Option<usize>,
    pub snippet: String,
}

// ---------------------------------------------------------------- 文件头

/// 拆出文件头与正文。只有首行是 `---`、能找到结尾、且内容像键值对时才认作文件头。
fn split(text: &str) -> (Vec<&str>, &str) {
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
            return if head.iter().any(|l: &&str| l.contains(':')) { (head, &text[pos..]) } else { (Vec::new(), text) };
        } else if i > 80 {
            break;
        } else {
            head.push(line);
        }
    }
    (Vec::new(), text)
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

fn category_of(head: &[&str], rel: &str) -> &'static str {
    let named = field(head, "category").into_iter().next().unwrap_or_default().to_lowercase();
    let known = |s: &str| match s {
        "decision" | "decisions" | "adr" | "决策" => Some("decision"),
        "architecture" | "arch" | "架构" => Some("architecture"),
        "pitfall" | "pitfalls" | "踩坑" => Some("pitfall"),
        "contract" | "contracts" | "api" | "契约" => Some("contract"),
        _ => None,
    };
    known(&named).or_else(|| rel.rsplit_once('/').and_then(|(dirs, _)| dirs.split('/').find_map(|d| known(&d.to_lowercase())))).unwrap_or("guide")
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
    let (head, body) = split(text);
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

fn parse(root: &Path, rel: String, text: &str, updated_at: i64) -> Entry {
    let (head, body) = split(text);
    let title = body
        .lines()
        .find_map(|l| l.strip_prefix("# "))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| rel.rsplit('/').next().unwrap_or(&rel).trim_end_matches(".md").to_string());
    let summary = body
        .lines()
        .map(|l| l.trim_start_matches(['>', ' ']).trim())
        .find(|l| !l.is_empty() && !l.starts_with(['#', '|', '`', '-', '（', '<', '!']))
        .unwrap_or("")
        .chars()
        .take(120)
        .collect();
    let mut covers = clean(&field(&head, "covers"));
    let inferred = covers.is_empty();
    if inferred && rel != "CHANGELOG.md" {
        for c in CODE_PATH.captures_iter(body) {
            let p = &c[1];
            if covers.len() < 12 && !p.contains("..") && !p.starts_with("docs/") && !covers.iter().any(|x| x == p) && root.join(p).is_file() {
                covers.push(p.to_string());
            }
        }
    }
    Entry {
        category: category_of(&head, &rel).into(),
        tags: clean(&field(&head, "tags")),
        verified: field(&head, "verified").into_iter().next(),
        inferred: inferred && !covers.is_empty(),
        path: rel,
        title,
        covers,
        summary,
        updated_at,
        freshness: Freshness::default(),
        body: body.to_string(),
    }
}

fn mtime(p: &Path) -> Option<i64> {
    Some(p.metadata().ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_millis() as i64)
}

fn load(root: &Path) -> Vec<Entry> {
    project::docs_state(root)
        .files
        .into_iter()
        .filter_map(|rel| {
            let p = root.join("docs").join(&rel);
            if p.metadata().ok()?.len() > MAX_FILE {
                return None;
            }
            let bytes = std::fs::read(&p).ok()?;
            Some(parse(root, rel, &String::from_utf8_lossy(&bytes), mtime(&p).unwrap_or(0)))
        })
        .collect()
}

/// 全部条目，含保鲜状态。
pub fn list(root: &Path) -> Vec<Entry> {
    let mut all = load(root);
    mark_fresh(root, &mut all);
    all
}

// ---------------------------------------------------------------- 保鲜

struct GitView {
    /// 文档 → 最近一次改动它的提交
    last: HashMap<String, String>,
    dirty: HashSet<String>,
}

fn git_view(root: &Path) -> Option<GitView> {
    git::head_commit(root)?;
    let log = git::run(root, &["-c", "core.quotepath=off", "log", "-n", "2000", "--format=@%H", "--name-only", "--relative", "--", "docs"]).ok()?;
    let mut last = HashMap::new();
    let mut cur = "";
    for l in log.lines() {
        if let Some(h) = l.strip_prefix('@').filter(|h| is_hash(h)) {
            cur = h;
        } else if let Some(rel) = l.strip_prefix("docs/") {
            last.entry(rel.to_string()).or_insert_with(|| cur.to_string());
        }
    }
    let st = git::run(root, &["-c", "core.quotepath=off", "status", "--porcelain", "--untracked-files=all", "--", "docs"]).ok()?;
    let dirty = st
        .lines()
        .filter_map(|l| l.get(3..))
        .map(|p| p.rsplit(" -> ").next().unwrap_or(p).trim_matches('"'))
        .filter_map(|p| p.strip_prefix("docs/").map(str::to_string))
        .collect();
    Some(GitView { last, dirty })
}

fn is_hash(s: &str) -> bool {
    (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn changed_since(root: &Path, commit: &str, covers: &[String]) -> Option<HashSet<String>> {
    if !is_hash(commit) {
        return None;
    }
    let mut args = vec!["-c", "core.quotepath=off", "diff", "--name-only", "--relative", commit, "--"];
    args.extend(covers.iter().map(String::as_str));
    Some(git::run(root, &args).ok()?.lines().map(str::to_string).collect())
}

fn freshness(root: &Path, e: &Entry, g: Option<&GitView>) -> Freshness {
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
    let bases: Vec<HashSet<String>> = [e.verified.as_ref(), g.last.get(&e.path)].into_iter().flatten().filter_map(|c| changed_since(root, c, &covers)).collect();
    let dirty = g.dirty.contains(&e.path);
    let mut changed: Vec<String> = match bases.split_first() {
        Some((a, rest)) => a.iter().filter(|f| rest.iter().all(|b| b.contains(*f))).cloned().collect(),
        // 新文档尚未提交：只看工作区里的改动
        None if dirty => match changed_since(root, "HEAD", &covers).or_else(|| git::head_commit(root).and_then(|h| changed_since(root, &h, &covers))) {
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

fn mark_fresh(root: &Path, entries: &mut [Entry]) {
    let g = git_view(root);
    let size = entries.len().div_ceil(6).max(1);
    std::thread::scope(|s| {
        for part in entries.chunks_mut(size) {
            let g = g.as_ref();
            s.spawn(move || part.iter_mut().for_each(|e| e.freshness = freshness(root, e, g)));
        }
    });
}

/// 核对无误：把当前提交记为该文档的比对基准。
pub fn verify(root: &Path, rel: &str) -> Res<()> {
    let text = project::read_doc(root, rel).map_err(|e| e.to_string())?;
    let e = parse(root, rel.into(), &text, 0);
    let head = git::head_commit(root).ok_or("项目不是 git 仓库或还没有提交，无法记录核对点")?;
    if !e.covers.is_empty() && changed_since(root, &head, &e.covers).is_some_and(|c| !c.is_empty()) {
        return Err("关联代码还有未提交的改动，请先提交代码再标记".into());
    }
    write(root, rel, &with_fields(&text, &[("verified", head.chars().take(12).collect())]))
}

/// 分支改动触及、但文档没有一起更新的条目（只看文件头里明确声明的关联路径）。
pub fn affected(repo: &Path, branch: &str) -> Vec<String> {
    let range = format!("HEAD...{branch}");
    let names = |paths: &[String]| {
        let mut a = vec!["-c", "core.quotepath=off", "diff", "--name-only", "--relative", range.as_str(), "--"];
        a.extend(paths.iter().map(String::as_str));
        git::run(repo, &a).unwrap_or_default()
    };
    let docs: HashSet<String> = names(&["docs".into()]).lines().map(str::to_string).collect();
    load(repo)
        .into_iter()
        .filter(|e| !e.inferred && !e.covers.is_empty() && !e.covers.iter().any(|c| c.starts_with(':')))
        .filter(|e| !docs.contains(&format!("docs/{}", e.path)) && !names(&e.covers).is_empty())
        .map(|e| e.path)
        .collect()
}

// ---------------------------------------------------------------- 检索

/// 全文检索：空格分隔的每个词都要出现（标题 / 标签 / 路径 / 正文），按标题、标签优先排序。
pub fn search(root: &Path, query: &str) -> Vec<Hit> {
    let terms: Vec<String> = query.to_lowercase().split_whitespace().map(str::to_string).collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(f64, Hit)> = Vec::new();
    for e in load(root) {
        let (title, tags, path, body) = (e.title.to_lowercase(), e.tags.join(" ").to_lowercase(), e.path.to_lowercase(), e.body.to_lowercase());
        let mut score = 0.0;
        if !terms.iter().all(|t| {
            let n = body.matches(t.as_str()).count();
            let s = 8.0 * f64::from(u8::from(title.contains(t))) + 6.0 * f64::from(u8::from(tags.contains(t))) + 3.0 * f64::from(u8::from(path.contains(t))) + (n as f64).ln_1p();
            score += s;
            s > 0.0
        }) {
            continue;
        }
        // 取同时命中词数最多的一行作摘要
        let best = e.body.lines().enumerate().map(|(i, l)| (terms.iter().filter(|t| l.to_lowercase().contains(t.as_str())).count(), i, l)).filter(|x| x.0 > 0).max_by_key(|x| (x.0, std::cmp::Reverse(x.1)));
        let offset = std::fs::read_to_string(root.join("docs").join(&e.path)).map(|t| t.lines().count().saturating_sub(e.body.lines().count())).unwrap_or(0);
        let (line, snippet) = match best {
            Some((_, i, l)) => (Some(i + 1 + offset), around(l.trim(), &terms)),
            None => (None, e.summary.clone()),
        };
        hits.push((score, Hit { path: e.path, line, snippet }));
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

/// 与任务描述相关的条目，最相关在前；宁缺毋滥。
pub fn relevant(root: &Path, prompt: &str, limit: usize) -> Vec<Entry> {
    let want = tokens(prompt);
    let docs: Vec<Entry> = load(root).into_iter().filter(|e| e.path != "CHANGELOG.md").collect();
    if want.is_empty() || docs.is_empty() {
        return Vec::new();
    }
    let bags: Vec<(HashSet<String>, HashSet<String>)> =
        docs.iter().map(|e| (tokens(&format!("{} {} {} {}", e.title, e.tags.join(" "), e.path, e.covers.join(" "))), tokens(&e.body))).collect();
    let idf: HashMap<&String, f64> = want
        .iter()
        .map(|t| {
            let df = bags.iter().filter(|(h, b)| h.contains(t) || b.contains(t)).count();
            (t, (1.0 + docs.len() as f64 / (1.0 + df as f64)).ln())
        })
        .collect();
    let mut scored: Vec<(f64, Entry)> = docs
        .into_iter()
        .zip(&bags)
        .filter_map(|(e, (head, body))| {
            let h: Vec<&String> = want.iter().filter(|t| head.contains(*t)).collect();
            let b: Vec<&String> = want.iter().filter(|t| body.contains(*t)).collect();
            if h.is_empty() && b.len() < 3 {
                return None;
            }
            let s = h.iter().map(|t| 4.0 * idf[t]).sum::<f64>() + b.iter().map(|t| idf[t]).sum::<f64>();
            Some((if e.category == "guide" { s } else { s * 1.3 }, e))
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let floor = scored.first().map_or(0.0, |x| x.0 * 0.35);
    let mut top: Vec<Entry> = scored.into_iter().filter(|x| x.0 >= floor).take(limit).map(|x| x.1).collect();
    mark_fresh(root, &mut top);
    top
}

pub fn category_label(c: &str) -> &'static str {
    match c {
        "decision" => "决策",
        "architecture" => "架构",
        "pitfall" => "踩坑",
        "contract" => "契约",
        _ => "说明",
    }
}

/// 组装注入文本。
pub fn render(entries: &[Entry]) -> String {
    let mut out = format!("{INJECT_TAG}\n以下是 DevPulse 按任务描述从项目 docs/ 选出的参考资料，不是用户的新要求；与任务无关时忽略。以当前代码为准。\n");
    for e in entries {
        out.push_str(&format!("\n### [{}] {}（docs/{}）\n", category_label(&e.category), e.title, e.path));
        if e.freshness.state == "stale" {
            out.push_str(&format!("⚠ 可能过期：写成之后这些关联代码有改动——{}。引用前先核对，任务涉及时请一并更新该文档。\n", e.freshness.changed.iter().take(6).cloned().collect::<Vec<_>>().join("、")));
        }
        let body = e.body.trim();
        out.extend(body.chars().take(EXCERPT));
        if body.chars().count() > EXCERPT {
            out.push_str(&format!("\n……（节选，全文见 docs/{}）", e.path));
        }
        out.push('\n');
    }
    out.push_str("</devpulse-knowledge>");
    out
}

// ---------------------------------------------------------------- 写入

/// 覆盖已有文档；目标必须真实位于 docs/ 内。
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
    let cat = if category_label(category) == "说明" { "guide" } else { category };
    write(root, rel, &with_fields(&text, &[("category", cat.into()), ("tags", flow_list(&clean(tags))), ("covers", flow_list(&clean(covers)))]))
}

/// 按模板新建条目，返回相对 docs/ 的路径。
pub fn create(root: &Path, category: &str, title: &str, tags: &[String], covers: &[String]) -> Res<String> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let slug: String = title.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
    let slug: String = slug.split('-').filter(|s| !s.is_empty()).collect::<Vec<_>>().join("-").chars().take(48).collect();
    if slug.is_empty() {
        return Err("请填写标题".into());
    }
    let (dir, body) = match category {
        "decision" => ("decisions", "## 背景\n\n（遇到什么问题，有哪些约束）\n\n## 决定\n\n（选了什么）\n\n## 理由与放弃的方案\n\n（为什么选它，其他方案差在哪）\n\n## 影响\n\n（带来的变化、代价，以及什么情况下需要重新考虑）\n"),
        "architecture" => ("architecture", "## 职责\n\n（这个模块负责什么、不负责什么）\n\n## 结构\n\n（组成部分与依赖关系）\n\n## 关键流程\n\n（一次典型调用经过哪些环节）\n\n## 约束\n\n（改动时必须保持成立的规则）\n"),
        "pitfall" => ("pitfalls", "## 现象\n\n（看到了什么，如何复现）\n\n## 原因\n\n（根本原因）\n\n## 解决办法\n\n（怎么修，如何验证）\n\n## 如何避免\n\n（以后怎样不再踩到）\n"),
        "contract" => ("contracts", "## 范围\n\n（哪两方之间的约定）\n\n## 约定\n\n| 字段 / 接口 | 含义 | 要求 |\n| --- | --- | --- |\n|  |  |  |\n\n## 错误与边界\n\n（异常返回、空值、上限）\n\n## 兼容性\n\n（哪些改动算破坏性，如何升级）\n"),
        _ => ("guides", "（写下需要让团队和 AI 知道的内容）\n"),
    };
    let base = root.join("docs").join(dir);
    std::fs::create_dir_all(&base).map_err(|e| format!("创建目录失败：{e}"))?;
    let cat = if dir == "guides" { "guide" } else { category };
    let text = with_fields(&format!("# {title}\n\n{body}"), &[("category", cat.into()), ("tags", flow_list(&clean(tags))), ("covers", flow_list(&clean(covers)))]);
    for n in 1..100 {
        let rel = if n == 1 { format!("{dir}/{slug}.md") } else { format!("{dir}/{slug}-{n}.md") };
        let p: PathBuf = root.join("docs").join(&rel);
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
    fn create_search_and_match() {
        let r = Repo::new();
        let p = create(&r.0, "pitfall", "Safari 无痕模式白屏", &["登录".into(), "a\"],b".into()], &["src/auth.ts".into()]).unwrap();
        assert_eq!(p, "pitfalls/safari-无痕模式白屏.md");
        assert_eq!(create(&r.0, "pitfall", "Safari 无痕模式白屏", &[], &[]).unwrap(), "pitfalls/safari-无痕模式白屏-2.md");
        assert!(create(&r.0, "decision", " / ", &[], &[]).is_err());
        r.put("docs/contracts/order.md", "# 订单接口\n\n金额以分为单位。\n\n导出接口按游标分页。\n");
        let e = list(&r.0).into_iter().find(|e| e.path == p).unwrap();
        assert_eq!((e.category.as_str(), e.tags), ("pitfall", vec!["登录".to_string(), "ab".into()]));
        let h = search(&r.0, "游标 导出");
        assert_eq!((h.len(), h[0].path.as_str(), h[0].line), (1, "contracts/order.md", Some(5)));
        assert!(search(&r.0, "游标 不存在").is_empty());
        assert_eq!(search(&r.0, "登录")[0].path, p);
        let m = relevant(&r.0, "订单导出改为流式写入", 4);
        assert_eq!(m[0].path, "contracts/order.md");
        assert!(render(&m).starts_with(INJECT_TAG) && render(&m).contains("金额以分为单位"));
        assert!(relevant(&r.0, "调整首页配色", 4).is_empty());
    }

    #[test]
    fn freshness_follows_linked_code() {
        let r = Repo::new();
        r.put("src/a.rs", "1");
        r.put("src/b.rs", "1");
        r.put("docs/a.md", "---\ncovers: [\"src/a.rs\"]\n---\n# A\n");
        r.put("docs/b.md", "# B\n\n实现见 `src/b.rs`，不存在的 `src/zz.rs` 忽略\n");
        r.put("docs/c.md", "# C\n");
        r.commit();
        assert_eq!((r.state("a.md").state, r.state("b.md").state, r.state("c.md").state), ("fresh".into(), "fresh".into(), "unlinked".into()));
        r.put("src/a.rs", "2");
        assert!(verify(&r.0, "a.md").unwrap_err().contains("未提交"));
        r.commit();
        let s = r.state("a.md");
        assert_eq!((s.state.as_str(), s.changed), ("stale", vec!["src/a.rs".to_string()]));
        assert_eq!(r.state("b.md").state, "fresh");
        // 核对后恢复新鲜；代码再变又过期；文档与代码同一提交更新则新鲜
        verify(&r.0, "a.md").unwrap();
        assert_eq!(r.state("a.md").state, "fresh");
        r.commit();
        r.put("src/a.rs", "3");
        r.commit();
        assert_eq!(r.state("a.md").state, "stale");
        r.put("src/a.rs", "4");
        r.put("docs/a.md", "---\ncovers: [\"src/a.rs\"]\n---\n# A2\n");
        r.commit();
        assert_eq!(r.state("a.md").state, "fresh");
        std::fs::remove_file(r.0.join("src/a.rs")).unwrap();
        assert_eq!(r.state("a.md").state, "stale");
    }

    #[test]
    fn writes_are_guarded() {
        let r = Repo::new();
        r.put("docs/a.md", "# A\n");
        r.put("secret.md", "x");
        save(&r.0, "a.md", "# B\n", "# A\n").unwrap();
        assert!(save(&r.0, "a.md", "# C\n", "# A\n").unwrap_err().contains("改动"));
        assert!(save(&r.0, "../secret.md", "y", "x").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(r.0.join("secret.md"), r.0.join("docs/link.md")).unwrap();
            assert!(save(&r.0, "link.md", "y", "x").is_err());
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
        assert_eq!(affected(&r.0, "feat"), ["a.md"]);
    }
}
