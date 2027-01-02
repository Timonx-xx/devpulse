//! 项目规范：多目录知识库发现（`docs/` 与子项目 `.ai/`）、`.ai` + `docs` 骨架引导、文档安全读写、合并前钩子检查。

use std::path::{Path, PathBuf};

use regex::Regex;
use serde::Serialize;

use crate::git;

/// 内置派活提示词（git 规范 + 文档规范 + 工作方式），作为 codex `developerInstructions` 注入。
pub const BASE_PROMPT: &str = include_str!("prompts/base.md");

const IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    "coverage",
    ".next",
    ".nuxt",
    ".output",
    ".astro",
    ".svelte-kit",
    ".venv",
    "venv",
    "__pycache__",
    "vendor",
    "third_party",
    ".gradle",
    ".mvn",
    ".idea",
    ".vscode",
    ".turbo",
    ".cache",
    ".pnpm-store",
    ".yarn",
    ".parcel-cache",
    ".dart_tool",
    ".devpulse",
    "worktrees",
    "Pods",
    "DerivedData",
    "tmp",
    "temp",
    "bower_components",
];

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct KbRoot {
    /// 相对仓库根目录的路径，如 `docs`、`.ai`、`apps/web/.ai`、`packages/api/docs`
    pub path: String,
    /// `docs` 或 `ai`
    pub kind: String,
    /// 归属作用域：根目录为空，子项目为其相对路径（如 `apps/web`）
    pub scope: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocsState {
    pub has_docs_dir: bool,
    pub has_ai_dir: bool,
    pub has_kb_dirs: bool,
    pub has_overview: bool,
    pub has_changelog: bool,
    pub has_agents_md: bool,
    pub has_agent_rules: bool,
    pub has_sop: bool,
    pub kb_roots: Vec<KbRoot>,
    /// 全部已发现知识目录下的 Markdown 文件（相对仓库根，如 `docs/overview.md`、`.ai/AGENT_RULES.md`）
    pub files: Vec<String>,
}

/// 自动发现项目内全部 `docs/` 与 `.ai/` 目录（含根目录及深度 1..=5 的子项目，兼容大小写如 `Docs/`、`.AI/`）。
/// 跳过依赖/构建目录与符号链接，不递归进入已识别的知识库目录内部查找嵌套根（其内部 `.ai/docs/` 等子目录随 `collect_md` 统一索引）。
pub fn discover_kb_roots(root: &Path) -> Vec<KbRoot> {
    let mut out = Vec::new();
    walk_kb_roots(root, root, 0, &mut out);
    out.sort_by(|a, b| {
        fn rank(r: &KbRoot) -> (usize, &str, usize) {
            let top = if r.scope.is_empty() { 0 } else { 1 };
            let kind_rank = if r.kind == "ai" { 0 } else { 1 };
            (top, r.scope.as_str(), kind_rank)
        }
        rank(a).cmp(&rank(b)).then_with(|| a.path.cmp(&b.path))
    });
    out
}

fn walk_kb_roots(root: &Path, dir: &Path, depth: usize, out: &mut Vec<KbRoot>) {
    if depth > 5 || out.len() >= 128 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut subdirs: Vec<(String, PathBuf)> = Vec::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_docs = name.eq_ignore_ascii_case("docs");
        let is_ai = name.eq_ignore_ascii_case(".ai");
        if is_docs || is_ai {
            let p = entry.path();
            if let Ok(rel) = p.strip_prefix(root) {
                let rel_str = rel.to_string_lossy().replace('\\', "/");
                let scope = rel
                    .parent()
                    .map(|par| par.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                let kind = if is_ai { "ai" } else { "docs" };
                out.push(KbRoot {
                    path: rel_str,
                    kind: kind.to_string(),
                    scope,
                });
            }
            continue;
        }
        if name.starts_with('.') || IGNORED_DIRS.contains(&name.as_str()) {
            continue;
        }
        subdirs.push((name, entry.path()));
    }
    subdirs.sort_by(|a, b| a.0.cmp(&b.0));
    for (_, sub) in subdirs {
        walk_kb_roots(root, &sub, depth + 1, out);
    }
}

pub fn docs_state(root: &Path) -> DocsState {
    let kb_roots = discover_kb_roots(root);
    let mut files = Vec::new();
    for kr in &kb_roots {
        let base = root.join(&kr.path);
        collect_md(root, &base, &mut files, 0);
    }
    files.sort();
    files.dedup();

    let has_docs_dir = kb_roots.iter().any(|r| r.kind == "docs")
        || files.iter().any(|f| {
            let low = f.to_lowercase();
            low.starts_with(".ai/docs/") || low.contains("/.ai/docs/")
        });
    let has_ai_dir = kb_roots.iter().any(|r| r.kind == "ai");
    let has_kb_dirs = !kb_roots.is_empty();
    let has_agent_rules = files.iter().any(|f| {
        let low = f.to_lowercase();
        let name = low.rsplit('/').next().unwrap_or(&low);
        name == "agent_rules.md"
            || name == "agent-rules.md"
            || name == "rules.md"
            || name == "agents.md"
            || name.starts_with("agent_rules-")
            || name.starts_with("agent_rules_")
            || name.starts_with("agent-rules-")
            || low.contains("/.ai/rules/")
            || low.starts_with(".ai/rules/")
    });
    let has_sop = files.iter().any(|f| {
        let low = f.to_lowercase();
        let name = low.rsplit('/').next().unwrap_or(&low);
        low.contains("/sop/")
            || low.contains("/sops/")
            || low.contains("/runbook/")
            || low.contains("/runbooks/")
            || low.contains("/playbook/")
            || low.contains("/playbooks/")
            || name.starts_with("sop-")
            || name.starts_with("sop_")
            || name == "sop.md"
    });
    let has_overview = files.iter().any(|f| f.to_lowercase().ends_with("/overview.md"));
    let has_changelog = files.iter().any(|f| f.to_lowercase().ends_with("/changelog.md"));
    let has_agents_md = root.join("AGENTS.md").is_file()
        || root.join("CLAUDE.md").is_file()
        || kb_roots.iter().any(|kr| {
            let base = if kr.scope.is_empty() { root.to_path_buf() } else { root.join(&kr.scope) };
            base.join("AGENTS.md").is_file() || base.join("CLAUDE.md").is_file()
        });

    DocsState {
        has_docs_dir,
        has_ai_dir,
        has_kb_dirs,
        has_overview,
        has_changelog,
        has_agents_md,
        has_agent_rules,
        has_sop,
        kb_roots,
        files,
    }
}

fn collect_md(repo_root: &Path, dir: &Path, out: &mut Vec<String>, depth: usize) {
    if depth > 6 || out.len() >= 2000 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let p = e.path();
        if ft.is_dir() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name != ".git" && name != "node_modules" && name != "target" {
                collect_md(repo_root, &p, out, depth + 1);
            }
        } else if ft.is_file()
            && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("md"))
            && let Ok(rel) = p.strip_prefix(repo_root)
        {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

fn is_safe_md_rel(rel: &str) -> bool {
    let norm = rel.replace('\\', "/");
    !norm.is_empty()
        && !norm.starts_with('/')
        && !norm.split('/').any(|s| s == ".." || s.is_empty())
        && norm.to_ascii_lowercase().ends_with(".md")
}

/// 知识库目录下已存在文档的真实路径（支持仓库相对路径 `docs/...` / `.ai/...` / `<subproj>/.ai/...`，
/// 并向下兼容历史 `docs/` 相对路径）；越界路径与指向知识库目录之外的符号链接一律拒绝。
pub fn doc_path(root: &Path, rel: &str) -> std::io::Result<PathBuf> {
    if !is_safe_md_rel(rel) {
        return Err(std::io::Error::other("非法文档路径"));
    }
    let norm = rel.replace('\\', "/");
    let roots = discover_kb_roots(root);

    // 1. 仓库相对路径命中已发现的知识库目录
    for kr in &roots {
        let prefix = format!("{}/", kr.path);
        if norm.starts_with(&prefix) {
            let base = root.join(&kr.path).canonicalize()?;
            let p = root.join(&norm).canonicalize()?;
            if !p.starts_with(&base) {
                return Err(std::io::Error::other("非法文档路径"));
            }
            return Ok(p);
        }
    }

    // 2. 向下兼容：不带 `docs/` 前缀的旧路径（例如 `overview.md`、`feishu/xxx.md`）
    let docs_dir = root.join("docs");
    if docs_dir.is_dir() {
        let base = docs_dir.canonicalize()?;
        let p = base.join(&norm).canonicalize()?;
        if !p.starts_with(&base) {
            return Err(std::io::Error::other("非法文档路径"));
        }
        return Ok(p);
    }

    Err(std::io::Error::other("非法文档路径"))
}

/// 读取知识库下的 Markdown。
pub fn read_doc(root: &Path, rel: &str) -> std::io::Result<String> {
    if rel.starts_with("@apifox/") {
        return crate::apifox::load(root).and_then(|mut s| s.docs.remove(rel))
            .ok_or_else(|| std::io::Error::other("接口已移除"));
    }
    std::fs::read_to_string(doc_path(root, rel)?)
}

/// 校验一个知识库目录路径是否安全合法（必须是 `docs`、`.ai`，或仓库内的 `<subproj>/docs` / `<subproj>/.ai`）。
pub fn validate_kb_root(root: &Path, kb_root: &str) -> std::io::Result<PathBuf> {
    let norm = kb_root.trim().trim_matches('/').replace('\\', "/");
    if norm.is_empty() || norm.split('/').any(|s| s == ".." || s.is_empty()) {
        return Err(std::io::Error::other("非法知识库目录"));
    }
    let leaf = norm.rsplit('/').next().unwrap_or("");
    if !leaf.eq_ignore_ascii_case("docs") && !leaf.eq_ignore_ascii_case(".ai") {
        return Err(std::io::Error::other("知识库目录必须以 docs 或 .ai 结尾"));
    }
    let repo_canon = root.canonicalize()?;
    let target = root.join(&norm);
    if target.exists() {
        let target_canon = target.canonicalize()?;
        if !target_canon.starts_with(&repo_canon) {
            return Err(std::io::Error::other("知识库目录越出项目边界"));
        }
        return Ok(target_canon);
    }
    // 允许尚未创建的根目录 `docs` 或 `.ai`（以及已存在子项目下的 `docs`/`.ai`）
    let parent = target.parent().unwrap_or(root);
    let parent_canon = parent.canonicalize()?;
    if !parent_canon.starts_with(&repo_canon) {
        return Err(std::io::Error::other("知识库目录越出项目边界"));
    }
    Ok(parent_canon.join(leaf))
}

/// 创建 `.ai/` 与 `docs/` 骨架（只补缺失文件，绝不覆盖已有内容）。
/// 包含：`.ai/AGENT_RULES.md`（规则入口）、`.ai/sop/feature-delivery.md`（SOP 模板）、
/// `docs/overview.md`、`docs/CHANGELOG.md`、`AGENTS.md`。返回新建的文件列表。
pub fn scaffold_docs(root: &Path, project_name: &str) -> std::io::Result<Vec<String>> {
    let mut created = Vec::new();
    let docs = root.join("docs");
    let ai_sop = root.join(".ai").join("sop");
    std::fs::create_dir_all(&docs)?;
    std::fs::create_dir_all(&ai_sop)?;

    let files: [(PathBuf, String); 5] = [
        (
            root.join(".ai").join("AGENT_RULES.md"),
            format!(
                "---\ncategory: rule\ntags: [\"规则\", \"入口\"]\n---\n# {project_name} Agent 规则入口（AGENT_RULES）\n\n> 本文件为高权重规则入口，派活时自动优先注入。保持简洁、可执行，避免堆积过程流水。\n\n## 架构与边界红线\n\n- （列出不可破坏的核心边界、依赖方向、安全与凭据约束）\n\n## 改动与验证约定\n\n- 修改代码前先阅读相关模块与 `docs/overview.md`。\n- 完成改动后必须运行本项目的构建与测试命令并如实报告结果。\n- 接口、配置或数据结构变化时，原位同步更新 `docs/` 对应条目。\n\n## 标准作业程序（SOP）索引\n\n- 功能开发与交付：[feature-delivery.md](sop/feature-delivery.md)\n- （按需补充发布、排障、数据迁移等 SOP 到 `.ai/sop/`）\n\n## 知识库分层约定\n\n- 高权重派活注入：`.ai/AGENT_RULES.md`、`.ai/sop/`\n- 常规知识：`docs/decisions/`、`docs/architecture/`、`docs/pitfalls/`、`docs/contracts/`\n- 变更流水（降权）：`docs/CHANGELOG.md`、`changes/`\n- 历史快照（仅检索不注入）：`docs/snapshots/`、`docs/archive/`\n"
            ),
        ),
        (
            ai_sop.join("feature-delivery.md"),
            format!(
                "---\ncategory: sop\ntags: [\"SOP\", \"交付\", \"模板\"]\n---\n# {project_name} 功能交付标准作业程序（SOP）\n\n> SOP 条目会在匹配任务时高权重注入。请按项目实际命令与流程替换占位说明。\n\n## 适用场景\n\n- 新增功能、接口调整或较复杂缺陷修复的标准研发闭环。\n\n## 前置检查\n\n1. 确认当前分支与工作区干净，拉取最新主干变更。\n2. 阅读 `.ai/AGENT_RULES.md` 及目标模块的关联文档。\n\n## 标准步骤\n\n1. **范围澄清**：明确改动边界、输入输出契约与边界条件。\n2. **最小实现**：遵循既有目录结构与编码规范，不做无关重构。\n3. **补齐测试**：覆盖正常路径、边界与异常回归。\n4. **同步文档**：如有契约或配置变化，原位更新 `docs/` 并在 `docs/CHANGELOG.md` 追加记录。\n\n## 验证清单\n\n- [ ] 单元测试 / 集成测试全部通过\n- [ ] 构建无新增警告或错误\n- [ ] 未提交任何密钥、Token 或本地临时产物\n\n## 异常与回滚\n\n- 若验证失败或线上回归，优先使用 `git revert` 回退对应提交，并记录踩坑文档到 `docs/pitfalls/`。\n"
            ),
        ),
        (
            docs.join("overview.md"),
            format!(
                "# {project_name} 项目速览\n\n> 一分钟读懂本项目：定位、架构、怎么跑、现状。行为变化时原位更新本文。\n\n## 定位\n\n（这个项目解决什么问题、给谁用）\n\n## 架构\n\n（主要模块与依赖关系）\n\n## 本地运行\n\n```bash\n# 安装依赖 / 启动 / 测试命令\n```\n\n## 现状\n\n（已完成能力、进行中事项、已知问题）\n"
            ),
        ),
        (
            docs.join("CHANGELOG.md"),
            "# 变更记录\n\n## 未发布\n\n- 初始化 `.ai/` 与 `docs/` 知识库骨架\n".to_string(),
        ),
        (
            root.join("AGENTS.md"),
            format!(
                "# {project_name} 协作规范（AGENTS.md）\n\n面向在本仓库工作的开发者与 AI Coding Agent。\n\n## 动手前必读\n\n- `.ai/AGENT_RULES.md`（高权重规则入口）\n- `.ai/sop/`（标准作业程序模板与流程）\n- `docs/overview.md`（项目现状速览）\n\n## Git\n\n- 提交信息使用 Conventional Commits：`<type>(<scope>): <中文摘要>`。\n- 不提交真实凭据，只提交 `.env.example`。\n\n## 文档\n\n- 行为、接口、配置变化时同步更新 `docs/`，并在 `docs/CHANGELOG.md` 追加记录。\n\n## 常用命令\n\n- 构建：\n- 测试：\n"
            ),
        ),
    ];

    for (path, content) in files {
        if !path.exists() {
            std::fs::write(&path, content)?;
            created.push(path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(created)
}

#[derive(Debug, Clone, Serialize)]
pub struct HookFinding {
    /// `warn`（提示可继续）/ `block`（建议中止）
    pub level: String,
    pub rule: String,
    pub message: String,
}

/// 合并钩子输出：stderr 优先（失败原因通常在此），再附 stdout，截断到 600 字符。
fn hook_output(stdout: &[u8], stderr: &[u8]) -> String {
    let err = String::from_utf8_lossy(stderr).trim().to_string();
    let out = String::from_utf8_lossy(stdout).trim().to_string();
    let joined = match (err.is_empty(), out.is_empty()) {
        (true, true) => "（无输出）".to_string(),
        (false, true) => err,
        (true, false) => out,
        (false, false) => format!("{err}\n{out}"),
    };
    joined.chars().take(600).collect()
}

const SECRET_PATTERN: &str = r"(-----BEGIN (?:(?:RSA|EC|OPENSSH|DSA|PGP|ENCRYPTED) )?PRIVATE KEY(?: BLOCK)?-----|sk-(?:proj-|ant-)?[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9_]{20,}|github_pat_[A-Za-z0-9_]{12,}|glpat-[A-Za-z0-9_-]{12,}|AKIA[0-9A-Z]{16}|dph_[A-Za-z0-9_-]{12,})";

pub fn safe_title(title: &str) -> String {
    static SENSITIVE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(&format!(r"{SECRET_PATTERN}|(?i:[a-z][a-z0-9+.-]*://[^/\s]*(?:@|…$)|(?:password|passwd|token|api[_-]?key|secret)\s*[:=]\s*\S+|(?:bearer|basic)\s+\S+|(?:sk-(?:proj-|ant-)|github_pat_|ghp_|dph_)\S*)")).unwrap()
    });
    let clean = SENSITIVE.replace_all(title, "[REDACTED]");
    crate::feishu::secrets::redact_patterns(&clean)
}

#[test]
fn base_prompt_output_discipline_stays_within_150_tokens() {
    let section = BASE_PROMPT
        .split_once("## 输出纪律")
        .map(|(_, rest)| format!("## 输出纪律{rest}"))
        .expect("派活提示词应包含输出纪律");
    for phrase in ["结论先行", "关键行", "git diff --stat", "失败项", "不要复述"] {
        assert!(section.contains(phrase), "缺少「{phrase}」");
    }
    let tokens = crate::knowledge::estimate_tokens(&section);
    assert!(tokens <= 150, "输出纪律增加了 {tokens} token，超过 150");
}

#[test]
fn base_prompt_includes_feature_commit_discipline_without_token_bloat() {
    for phrase in ["每完成一个功能点单独提交", "写清功能", "Conventional Commits", "不攒大提交"] {
        assert!(BASE_PROMPT.contains(phrase), "派活基础提示词缺少「{phrase}」");
    }
    let tokens = crate::knowledge::estimate_tokens(BASE_PROMPT);
    assert!(tokens <= 380, "base.md 总 token 为 {tokens}，超过 380 上限");
}

#[test]
fn protects_credentials_and_blocks_failed_diff() {
    let tail = "a".repeat(24);
    let pattern = Regex::new(SECRET_PATTERN).unwrap();
    for sample in [
        ["-----BEGIN", "PRIVATE KEY-----"].join(" "),
        format!("sk-proj-{tail}"),
        format!("sk-ant-{tail}"),
        format!("github_pat_{tail}"),
    ] {
        assert!(pattern.is_match(&sample));
        assert_eq!(safe_title(&sample), "[REDACTED]");
    }
    assert!(!safe_title("https://user:private@internal/a?token=private").contains("private"));
    assert!(
        pre_merge_check(Path::new("/nonexistent-devpulse-test"), "missing")
            .iter()
            .any(|f| f.rule == "secret" && f.level == "block")
    );
}

fn is_kb_file(f: &str) -> bool {
    let low = f.to_lowercase();
    low.starts_with("docs/") || low.starts_with(".ai/") || low.contains("/docs/") || low.contains("/.ai/")
}

/// 合并 `branch` 到当前分支前的钩子检查：提交信息规范、疑似密钥、docs/.ai 同步、项目自定义钩子。
pub fn pre_merge_check(repo: &Path, branch: &str) -> Vec<HookFinding> {
    pre_merge_check_into(repo, branch, None)
}

/// 合并 `branch` 到指定目标分支（省略时为当前 `HEAD`）前的钩子检查。
pub fn pre_merge_check_into(repo: &Path, branch: &str, target_branch: Option<&str>) -> Vec<HookFinding> {
    let mut out = Vec::new();
    let target = target_branch.map(str::trim).filter(|s| !s.is_empty());
    let base_ref = target
        .filter(|t| git::valid_ref_name(t).is_ok() && git::branch_exists(repo, t))
        .unwrap_or("HEAD");
    let target_label = target.unwrap_or("当前分支");
    let range = format!("{base_ref}..{branch}");
    let subjects = git::run(repo, &["log", "--format=%s", &range]).unwrap_or_default();
    let conv = Regex::new(r"^(feat|fix|docs|refactor|test|chore|perf|build|ci|style|revert)(\([^)]+\))?!?: .+").unwrap();
    let bad: Vec<&str> = subjects.lines().filter(|s| !s.is_empty() && !conv.is_match(s) && !s.starts_with("Merge ")).collect();
    if subjects.trim().is_empty() || git::is_branch_merged_into(repo, branch, base_ref) {
        out.push(HookFinding { level: "warn".into(), rule: "empty".into(), message: format!("{branch} 相对 {target_label} 没有待合并的新提交（改动已包含在目标分支）") });
    }
    if !bad.is_empty() {
        out.push(HookFinding {
            level: "warn".into(),
            rule: "commit-message".into(),
            message: format!("{} 条提交信息不符合 Conventional Commits，例如：{}", bad.len(), bad[0]),
        });
    }
    let Ok(diff) = git::run(repo, &["diff", "--no-ext-diff", "-U0", &format!("{base_ref}...{branch}")]) else {
        out.push(HookFinding {
            level: "block".into(),
            rule: "secret".into(),
            message: "无法读取合并差异，凭据检查未完成".into(),
        });
        return out;
    };
    let secret = Regex::new(SECRET_PATTERN).unwrap();
    if diff.lines().any(|l| l.starts_with('+') && secret.is_match(l)) {
        out.push(HookFinding { level: "block".into(), rule: "secret".into(), message: "新增代码中疑似包含明文密钥或私钥".into() });
    }
    let files = git::run(repo, &["diff", "--name-only", &format!("{base_ref}...{branch}")]).unwrap_or_default();
    let code_changed = files.lines().any(|f| !is_kb_file(f) && !f.ends_with(".md"));
    let docs_changed = files.lines().any(is_kb_file);
    let state = docs_state(repo);
    if !state.has_kb_dirs {
        out.push(HookFinding { level: "warn".into(), rule: "docs-missing".into(), message: "项目缺少 .ai/ 与 docs/ 目录（建议创建骨架作为知识库与规则入口）".into() });
    } else if code_changed && !docs_changed {
        out.push(HookFinding { level: "warn".into(), rule: "docs-sync".into(), message: "代码有改动但 docs/ 或 .ai/ 未更新，请确认是否需要同步文档".into() });
    }
    let stale = crate::knowledge::affected(repo, branch);
    if !stale.is_empty() {
        let more = if stale.len() > 5 { format!(" 等 {} 篇", stale.len()) } else { String::new() };
        out.push(HookFinding {
            level: "warn".into(),
            rule: "docs-stale".into(),
            message: format!("改动触及这些文档的关联代码，但文档没有一起更新：{}{more}", stale.iter().take(5).cloned().collect::<Vec<_>>().join("、")),
        });
    }
    // 项目自定义钩子：优先读取 .miaomo/hooks/pre-merge*，兼容存量 .devpulse/hooks/pre-merge*，非零退出视为阻断
    'hook_scan: for dir_name in [".miaomo", ".devpulse"] {
        for name in ["pre-merge", "pre-merge.sh", "pre-merge.cmd", "pre-merge.ps1"] {
            let hook = repo.join(dir_name).join("hooks").join(name);
            if hook.is_file() {
                let mut cmd = if name.ends_with(".ps1") {
                    let mut c = std::process::Command::new("powershell");
                    c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(&hook);
                    c
                } else if name.ends_with(".cmd") {
                    let mut c = std::process::Command::new("cmd");
                    c.arg("/C").arg(&hook);
                    c
                } else {
                    let mut c = std::process::Command::new("sh");
                    c.arg(&hook);
                    c
                };
                cmd.arg(branch).current_dir(repo).env("PATH", crate::env::tool_path());
                match crate::env::quiet_std(&mut cmd).output() {
                    Ok(o) if o.status.success() => {}
                    Ok(o) => out.push(HookFinding {
                        level: "block".into(),
                        rule: "custom-hook".into(),
                        message: format!("自定义钩子 {name} 未通过（退出码 {}）：{}", o.status.code().map_or("信号终止".into(), |c| c.to_string()), hook_output(&o.stdout, &o.stderr)),
                    }),
                    Err(e) => out.push(HookFinding { level: "warn".into(), rule: "custom-hook".into(), message: format!("无法执行 {name}：{e}") }),
                }
                break 'hook_scan;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_output_prefers_stderr_and_keeps_stdout() {
        assert_eq!(hook_output(b"", b"lint failed"), "lint failed");
        assert_eq!(hook_output(b"3 errors", b""), "3 errors");
        assert_eq!(hook_output(b"details", b"lint failed\n"), "lint failed\ndetails");
        assert_eq!(hook_output(b"", b""), "（无输出）");
    }

    #[test]
    fn discovers_docs_and_subproject_ai_while_skipping_deps() {
        let dir = std::env::temp_dir().join(format!("dp-disc-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::create_dir_all(dir.join(".ai/sop")).unwrap();
        std::fs::create_dir_all(dir.join("apps/web/.ai/sop")).unwrap();
        std::fs::create_dir_all(dir.join("services/pay/docs")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules/pkg/docs")).unwrap();
        std::fs::create_dir_all(dir.join("target/debug/.ai")).unwrap();

        let roots = discover_kb_roots(&dir);
        let paths: Vec<&str> = roots.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths, vec![".ai", "docs", "apps/web/.ai", "services/pay/docs"]);
        assert_eq!(roots[2].kind, "ai");
        assert_eq!(roots[2].scope, "apps/web");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn subproject_only_ai_and_docs_satisfy_kb_state_without_root_dirs() {
        // 多端示例项目结构：项目根无 .ai/ 与 docs/，仅前端用户端、前端管理端、后端各自带有 .ai/ 与 docs/
        let dir = std::env::temp_dir().join(format!("dp-demo-project-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(dir.join("frontend-user/.ai/sop")).unwrap();
        std::fs::create_dir_all(dir.join("frontend-user/.ai/docs")).unwrap();
        std::fs::create_dir_all(dir.join("frontend-admin/.ai/sop")).unwrap();
        std::fs::create_dir_all(dir.join("backend/.ai/sop")).unwrap();
        std::fs::create_dir_all(dir.join("backend/docs")).unwrap();
        std::fs::write(dir.join("frontend-user/.ai/AGENT_RULES.md"), "# 用户端规则\n").unwrap();
        std::fs::write(dir.join("frontend-user/.ai/docs/overview.md"), "# 用户端概览\n").unwrap();
        std::fs::write(dir.join("frontend-admin/.ai/AGENT_RULES.md"), "# 管理端规则\n").unwrap();
        std::fs::write(dir.join("backend/.ai/AGENT_RULES.md"), "# 后端规则\n").unwrap();
        std::fs::write(dir.join("backend/.ai/sop/deploy.md"), "# 后端发布 SOP\n").unwrap();
        std::fs::write(dir.join("backend/docs/CHANGELOG.md"), "# 后端变更记录\n").unwrap();

        let st = docs_state(&dir);
        assert!(st.has_kb_dirs);
        assert!(st.has_ai_dir);
        assert!(st.has_docs_dir);
        assert!(st.has_agent_rules);
        assert!(st.has_sop);
        assert!(st.has_overview);
        assert!(st.has_changelog);
        assert!(st.files.contains(&"frontend-user/.ai/docs/overview.md".to_string()));
        assert!(st.files.contains(&"frontend-admin/.ai/AGENT_RULES.md".to_string()));
        assert!(st.files.contains(&"backend/.ai/sop/deploy.md".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scaffold_creates_ai_and_docs_without_overwriting() {
        let dir = std::env::temp_dir().join(format!("dp-scaf-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("docs/overview.md"), "# 已有内容\n").unwrap();

        let created = scaffold_docs(&dir, "测试项目").unwrap();
        assert!(created.contains(&".ai/AGENT_RULES.md".to_string()));
        assert!(created.contains(&".ai/sop/feature-delivery.md".to_string()));
        assert!(created.contains(&"docs/CHANGELOG.md".to_string()));
        assert!(created.contains(&"AGENTS.md".to_string()));
        assert!(!created.contains(&"docs/overview.md".to_string()));
        assert_eq!(std::fs::read_to_string(dir.join("docs/overview.md")).unwrap(), "# 已有内容\n");

        let st = docs_state(&dir);
        assert!(st.has_docs_dir && st.has_ai_dir && st.has_agent_rules && st.has_sop);
        // 再次调用幂等
        assert!(scaffold_docs(&dir, "测试项目").unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn failing_custom_hook_reports_stderr() {
        let dir = std::env::temp_dir().join(format!("dp-hook-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(dir.join(".devpulse/hooks")).unwrap();
        git::run(&dir, &["init", "-q", "-b", "main"]).unwrap();
        git::run(&dir, &["-c", "user.name=t", "-c", "user.email=t@e", "commit", "-q", "--allow-empty", "-m", "feat: init"]).unwrap();
        git::run(&dir, &["branch", "feat"]).unwrap();
        std::fs::write(dir.join(".devpulse/hooks/pre-merge.sh"), "echo 'stdout line'\necho 'tests failed' >&2\nexit 3\n").unwrap();
        let f = pre_merge_check(&dir, "feat");
        let hook = f.iter().find(|x| x.rule == "custom-hook").expect("hook finding");
        assert_eq!(hook.level, "block");
        assert!(hook.message.contains("tests failed") && hook.message.contains("stdout line") && hook.message.contains("3"), "{}", hook.message);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
