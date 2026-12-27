//! 项目历史按端时间线：
//!
//! - **多端自动探测与手动映射**：扫描仓库顶层与子项目目录（如 `code/frontend-user`、`code/frontend-admin`、`backend`、
//!   `apps/desktop`、`crates/*`），结合项目清单文件、`.ai/` 作用域与目录角色关键词自动识别各端，支持手动编辑映射并持久化。
//! - **提交按改动路径归端**：每个提交按变动文件最长前缀归属到端；同时改动多个端时标记 `cross_end = true` 并在涉及的各端均显示。
//! - **版本标签与里程碑分级**：区分 `tag`（Git 版本标签）、`milestone`（阶段/版本里程碑、分支合并、破坏性变更、跨端重要特性、大型变更）
//!   与 `normal`（普通提交）。
//! - **大仓库分页/增量读取**：按端筛选走 `git log -- <paths>` 精准剪枝 + 批量 `--no-walk` 一次回查全量路径（保留跨端标记），
//!   跨端/里程碑/关键词筛选走受控增量分批扫描，避免大仓库卡死 UI。
//! - **演进记录总结**：支持构造紧凑提交摘要交由本机 Agent 流式总结，也支持免 Agent 确定性生成，最终统一以 `guide`（参考文档）写入知识库。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::git;
use crate::project;

pub const FILTER_ALL: &str = "all";
pub const FILTER_CROSS: &str = "__cross__";
pub const FILTER_ROOT: &str = "__root__";

pub const HISTORY_SUMMARY_SYSTEM_PROMPT: &str = "\
你是 DevPulse 的项目演进记录整理助手。请根据用户提供的 Git 提交历史摘要，撰写一篇清晰、克制、可读性强的中文项目演进记录（Markdown）。\n\
要求：\n\
1. 严格只读：不得修改、创建或删除项目中的任何文件，也不得执行有副作用的命令。\n\
2. 仅输出纯 Markdown 正文，不要在最外层包裹 ```markdown 代码块，不要输出 YAML front matter（系统会自动补充文档分类与标签头）。\n\
3. 第一行以一级标题 `# ` 开头；建议包含：\n\
   - 演进概览（覆盖时间范围、端范围、核心主线）\n\
   - 版本与关键里程碑（如有版本标签或阶段里程碑）\n\
   - 分阶段演进脉络（按时间倒序或阶段梳理主要功能、架构调整、重要修复与跨端协同，引用关键短哈希）\n\
4. 严禁臆造提交记录中不存在的功能或版本；对琐碎提交做归类合并，避免照抄流水账。";

/// 目录遍历忽略的依赖、构建与非代码端目录。
const SKIP_DIRS: &[&str] = &[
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

/// 非业务代码端（文档、脚本、CI、部署与静态资源目录），自动探测默认跳过，用户仍可手动映射。
const NON_END_DIRS: &[&str] = &[
    "docs",
    "doc",
    "documentation",
    "scripts",
    "script",
    "bin",
    "tools",
    "tool",
    "deployments",
    "deploy",
    "infra",
    "ci",
    "presentations",
    "contracts",
    "database",
    "migrations",
    "assets",
    "public",
    "static",
    "media",
    "images",
    "img",
    "tests",
    "test",
    "e2e",
    "fixtures",
    "examples",
    "example",
    "samples",
    "benchmarks",
    "bench",
    "mocks",
    "mock",
    "docker",
    "k8s",
    "helm",
    "charts",
    "config",
    "configs",
    "locales",
    "i18n",
];

/// 常见的多端/多包容器目录：本身不是端，应向下探测其直接子项目。
const CONTAINER_DIRS: &[&str] = &[
    "code",
    "apps",
    "packages",
    "services",
    "crates",
    "modules",
    "projects",
    "clients",
    "frontends",
    "backends",
    "subprojects",
    "workspaces",
    "libs",
    "src-apps",
    "platforms",
];

/// 项目清单文件：命中任意一个即可认定该目录是一个独立子项目/端。
const MANIFEST_FILES: &[&str] = &[
    "package.json",
    "Cargo.toml",
    "go.mod",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "pyproject.toml",
    "requirements.txt",
    "setup.py",
    "composer.json",
    "pubspec.yaml",
    "project.config.json",
    "manifest.json",
    "Gemfile",
    "mix.exs",
    "Package.swift",
    "CMakeLists.txt",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryEnd {
    pub id: String,
    pub name: String,
    pub paths: Vec<String>,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub auto: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HistoryMilestoneRule {
    pub id: String,
    pub label: String,
    /// `tag` | `milestone`
    pub level: String,
    pub condition: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryEndsConfig {
    pub ends: Vec<HistoryEnd>,
    pub custom: bool,
    pub detected: Vec<HistoryEnd>,
    pub dirs: Vec<String>,
    pub milestone_rules: Vec<HistoryMilestoneRule>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HistoryTag {
    pub name: String,
    pub hash: String,
    pub short: String,
    pub committed_at: i64,
    pub subject: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HistoryAuthor {
    pub name: String,
    pub email: String,
    pub count: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HistoryCommit {
    pub hash: String,
    pub short: String,
    pub parents: Vec<String>,
    pub author: String,
    pub author_email: String,
    pub authored_at: i64,
    pub committed_at: i64,
    pub subject: String,
    pub tags: Vec<String>,
    /// `tag`（版本标签）/ `milestone`（里程碑式重要提交）/ `normal`（普通提交）
    pub importance: String,
    pub importance_reason: Option<String>,
    /// 命中版本标签或里程碑时的具体判定依据说明（含实际命中的类型/端/文件数/关键词等）
    pub importance_detail: Option<String>,
    /// `feat` / `fix` / `refactor` / `docs` / `perf` / `test` / `style` / `chore` / `merge` / `other`
    pub commit_kind: String,
    /// 命中的端 ID（按配置端顺序排列）
    pub ends: Vec<String>,
    /// 同时命中 ≥2 个端时为 true
    pub cross_end: bool,
    /// 各端改动文件数
    pub end_file_counts: BTreeMap<String, usize>,
    /// 未命中任何配置端的文件数（如仓库根配置/文档）
    pub unmatched_files: usize,
    /// 本次提交总改动文件数
    pub file_count: usize,
    /// 代表性改动路径样本（最多 12 条，兼顾各命中端）
    pub sample_files: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HistoryQuery {
    /// 目标分支/引用，默认 `HEAD`
    #[serde(default)]
    pub rev: Option<String>,
    /// `all` / `__cross__` / `__root__` / 具体端 ID
    #[serde(default)]
    pub end_id: Option<String>,
    /// 仅显示版本标签与里程碑重要提交
    #[serde(default)]
    pub only_important: bool,
    /// 按提交人筛选（支持 `Name <email>`、邮箱或作者名）
    #[serde(default)]
    pub author: Option<String>,
    /// 关键词筛选（匹配标题、作者、邮箱、标签、哈希或样本路径）
    #[serde(default)]
    pub query: Option<String>,
    /// 分页游标（当前流偏移）
    #[serde(default)]
    pub cursor: usize,
    /// 每页数量（默认 60，范围 10..=200）
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryPage {
    pub rev: String,
    pub items: Vec<HistoryCommit>,
    pub next_cursor: Option<usize>,
    pub has_more: bool,
    /// 本次请求新扫描过的提交条数
    pub scanned: usize,
    /// 当前筛选分支的总提交数（快速 `rev-list --count`，失败时为空）
    pub total_commits: Option<usize>,
    /// 仓库版本标签速览（仅首页返回以减少分页负载）
    pub tags: Vec<HistoryTag>,
    /// 当前分支提交人列表（按提交数降序，仅首页返回以减少分页负载）
    pub authors: Vec<HistoryAuthor>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct HistorySummarySpec {
    #[serde(default)]
    pub rev: Option<String>,
    #[serde(default)]
    pub end_id: Option<String>,
    #[serde(default)]
    pub only_important: bool,
    #[serde(default)]
    pub max_commits: Option<usize>,
    #[serde(default)]
    pub title: Option<String>,
}

// ------------------------------------------------------------------ 路径归一化与端探测

fn norm_rel_path(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    s = s.trim_matches('/').to_string();
    s
}

pub fn validate_end_path(raw: &str) -> Result<String, String> {
    let s = norm_rel_path(raw);
    if s == "." || s == "*" {
        return Ok(".".into());
    }
    if s.is_empty() {
        return Err("路径前缀不能为空".into());
    }
    if s.starts_with('-') || s.starts_with(':') {
        return Err(format!("非法路径前缀：{raw}"));
    }
    if s.chars().any(|c| c.is_control()) || s.split('/').any(|seg| seg.is_empty() || seg == "..") {
        return Err(format!("路径前缀不能包含控制字符或 ..：{raw}"));
    }
    Ok(s)
}

fn slug_id(raw: &str, fallback_idx: usize) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().to_lowercase().chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let out = out.trim_matches('-').chars().take(40).collect::<String>();
    if out.is_empty() { format!("end-{fallback_idx}") } else { out }
}

/// 校验并规范化用户提交的端与路径映射列表。
pub fn normalize_ends(raw: Vec<HistoryEnd>) -> Result<Vec<HistoryEnd>, String> {
    if raw.is_empty() {
        return Err("至少需要保留一个端配置".into());
    }
    let mut used_ids: HashSet<String> = HashSet::new();
    let mut out: Vec<HistoryEnd> = Vec::with_capacity(raw.len());
    for (idx, item) in raw.into_iter().enumerate() {
        let name = item.name.trim().to_string();
        if name.is_empty() {
            return Err(format!("第 {} 个端的名称不能为空", idx + 1));
        }
        let mut paths = Vec::new();
        for p in &item.paths {
            let clean = validate_end_path(p)?;
            if !paths.contains(&clean) {
                paths.push(clean);
            }
        }
        if paths.is_empty() {
            return Err(format!("端「{name}」至少需要配置一个路径前缀"));
        }
        let base_id = if item.id.trim().is_empty() {
            slug_id(&paths[0], idx + 1)
        } else {
            slug_id(&item.id, idx + 1)
        };
        let mut id = base_id.clone();
        let mut n = 2usize;
        while !used_ids.insert(id.clone()) {
            id = format!("{base_id}-{n}");
            n += 1;
        }
        let role = if item.role.trim().is_empty() {
            infer_role_and_name(&paths[0]).0.to_string()
        } else {
            item.role.trim().to_string()
        };
        out.push(HistoryEnd { id, name, paths, role, auto: item.auto });
    }
    Ok(out)
}

fn has_manifest(dir: &Path) -> bool {
    MANIFEST_FILES.iter().any(|f| dir.join(f).is_file())
}

fn has_code_layout(dir: &Path) -> bool {
    ["src", "app", "pages", "cmd", "internal", "lib", "pkg", "components", "views", "api", "server"]
        .iter()
        .any(|d| dir.join(d).is_dir())
}

fn looks_like_end_name(name_low: &str) -> bool {
    let segs: Vec<&str> = name_low.split(['-', '_', '.']).filter(|s| !s.is_empty()).collect();
    const KWS: &[&str] = &[
        "frontend", "front", "fe", "backend", "back", "be", "server", "api", "admin", "manage",
        "manager", "console", "cms", "backoffice", "ops", "user", "client", "portal", "mall", "h5",
        "wap", "web", "miniapp", "miniprogram", "mp", "wechat", "wx", "wxapp", "mobile", "ios",
        "android", "flutter", "rn", "desktop", "electron", "tauri", "app", "gateway", "worker",
        "hub", "runner", "cli", "sdk", "core", "service",
    ];
    segs.iter().any(|s| KWS.contains(s))
        || name_low.contains("前端")
        || name_low.contains("后端")
        || name_low.contains("管理端")
        || name_low.contains("用户端")
        || name_low.contains("小程序")
        || name_low.contains("移动端")
        || name_low.contains("桌面端")
}

/// 根据相对路径推断角色（配色/分类）与人类可读名称。
pub fn infer_role_and_name(rel: &str) -> (&'static str, String) {
    let norm = norm_rel_path(rel);
    if norm.is_empty() || norm == "." {
        return ("other", "主项目".into());
    }
    let leaf = norm.rsplit('/').next().unwrap_or(&norm);
    let low = leaf.to_lowercase();
    let segs: Vec<&str> = low.split(['-', '_', '.']).filter(|s| !s.is_empty()).collect();
    let has = |list: &[&str]| segs.iter().any(|s| list.contains(s));

    // 优先识别明确的角色
    if has(&["admin", "manage", "manager", "console", "cms", "backoffice", "ops", "boss", "mis"])
        || low.contains("管理端")
        || low.contains("管理后台")
    {
        let label = if matches!(
            low.as_str(),
            "admin" | "frontend-admin" | "admin-web" | "web-admin" | "admin-frontend" | "console" | "cms" | "manage" | "backoffice"
        ) {
            "管理端".to_string()
        } else {
            leaf.to_string()
        };
        return ("frontend_admin", label);
    }
    if has(&["miniapp", "miniprogram", "mp", "wxapp", "wechat"]) || low.contains("小程序") {
        let label = if matches!(low.as_str(), "miniapp" | "miniprogram" | "mp" | "wxapp" | "wechat" | "frontend-miniapp") {
            "小程序端".to_string()
        } else {
            leaf.to_string()
        };
        return ("mobile", label);
    }
    if has(&["user", "customer", "consumer", "portal", "storefront", "mall", "h5", "wap", "client"])
        || low.contains("用户端")
        || low.contains("客户端")
    {
        let label = match low.as_str() {
            "h5" | "wap" | "frontend-h5" => "H5 端".to_string(),
            "user" | "frontend-user" | "user-web" | "web-user" | "user-frontend" | "c-end" | "portal" | "mall" => "用户端".to_string(),
            "client" | "frontend-client" => "客户端".to_string(),
            _ => leaf.to_string(),
        };
        return ("frontend_user", label);
    }
    if has(&["mobile", "ios", "android", "flutter", "rn"]) || low.contains("移动端") {
        let label = match low.as_str() {
            "mobile" | "app-mobile" => "移动端".to_string(),
            "ios" => "iOS 端".to_string(),
            "android" => "Android 端".to_string(),
            _ => leaf.to_string(),
        };
        return ("mobile", label);
    }
    if has(&["desktop", "electron", "tauri"]) || low.contains("桌面端") {
        let label = if matches!(low.as_str(), "desktop" | "electron" | "tauri" | "desktop-app") {
            "桌面端".to_string()
        } else {
            leaf.to_string()
        };
        return ("desktop", label);
    }
    if has(&["backend", "back", "be", "server", "api", "gateway", "worker", "hub", "runner", "service", "rpc"])
        || low.contains("后端")
        || low.contains("服务端")
    {
        let label = match low.as_str() {
            "backend" | "back" | "be" => "后端".to_string(),
            "server" => "服务端".to_string(),
            "api" => "API 后端".to_string(),
            _ => leaf.to_string(),
        };
        return ("backend", label);
    }
    if has(&["frontend", "front", "fe", "web", "ui", "view"]) || low.contains("前端") {
        let label = match low.as_str() {
            "frontend" | "front" | "fe" => "前端".to_string(),
            "web" => "Web 端".to_string(),
            _ => leaf.to_string(),
        };
        return ("frontend", label);
    }
    if has(&["shared", "common", "core", "sdk", "types", "proto", "utils", "ui-kit"]) {
        return ("shared", leaf.to_string());
    }
    ("other", leaf.to_string())
}

fn is_container_dir(dir: &Path, name_low: &str) -> bool {
    if CONTAINER_DIRS.contains(&name_low) {
        // 如果容器目录自身同时有 src/ 与独立应用清单，则按普通端处理；但 Cargo workspace / pnpm workspace / 纯目录按容器展开
        if has_code_layout(dir) && has_manifest(dir) {
            return false;
        }
        return true;
    }
    // 非知名容器名，但如果自身没有清单、也没有直接源码布局，且子目录里有 ≥2 个带清单/角色名的子项目，也视为容器（如 `src-code/`）
    if !has_manifest(dir) && !has_code_layout(dir) {
        let sub_hits = read_clean_subdirs(dir)
            .into_iter()
            .filter(|(sub_name, sub_path)| {
                let low = sub_name.to_lowercase();
                !NON_END_DIRS.contains(&low.as_str())
                    && (has_manifest(sub_path) || has_code_layout(sub_path) || looks_like_end_name(&low) || sub_path.join(".ai").is_dir())
            })
            .count();
        return sub_hits >= 2;
    }
    false
}

fn read_clean_subdirs(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || SKIP_DIRS.contains(&name.as_str()) {
            continue;
        }
        out.push((name, entry.path()));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// 列出仓库 1..=3 层的候选目录路径，供“手动调整端与路径映射”弹窗快速点选。
pub fn list_repo_dirs(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
        if depth > 3 || out.len() >= 120 {
            return;
        }
        for (name, sub) in read_clean_subdirs(dir) {
            let low = name.to_lowercase();
            if let Ok(rel) = sub.strip_prefix(root) {
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
            if depth < 3 && !NON_END_DIRS.contains(&low.as_str()) {
                walk(root, &sub, depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, 1, &mut out);
    out.sort();
    out.dedup();
    out
}

/// 自动探测项目各端（顶层与 1..=3 层子项目目录）：
/// - 容器目录（`code/`、`apps/`、`packages/`、`services/`、`crates/` 等）自动下钻探测；
/// - 融合 `.ai/` / `docs/` 子项目作用域信号与清单文件/端角色名信号；
/// - 叶子端不再向内拆分（如 `apps/desktop` 不再拆出 `apps/desktop/src-tauri`）；
/// - 若为单端项目（无子项目端），兜底返回 `main`（主项目，路径 `.`）。
pub fn detect_ends(root: &Path) -> Vec<HistoryEnd> {
    let mut found_paths: Vec<String> = Vec::new();

    // 1. 递归探测目录树（深度 1..=3）
    fn walk(root: &Path, dir: &Path, depth: usize, out: &mut Vec<String>) {
        if depth > 3 || out.len() >= 32 {
            return;
        }
        for (name, sub) in read_clean_subdirs(dir) {
            let low = name.to_lowercase();
            if NON_END_DIRS.contains(&low.as_str()) {
                continue;
            }
            if is_container_dir(&sub, &low) {
                walk(root, &sub, depth + 1, out);
                continue;
            }
            let is_end = has_manifest(&sub)
                || sub.join(".ai").is_dir()
                || sub.join("docs").is_dir()
                || (looks_like_end_name(&low) && (has_code_layout(&sub) || has_non_empty_entries(&sub)))
                || (depth >= 2 && has_code_layout(&sub));
            if is_end {
                if let Ok(rel) = sub.strip_prefix(root) {
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }

    walk(root, root, 1, &mut found_paths);

    // 2. 补充知识库已发现的子项目作用域（例如仅有 .ai/docs 的子项目，排除已被已有端覆盖的子路径）
    for kr in project::discover_kb_roots(root) {
        if kr.scope.is_empty() {
            continue;
        }
        let scope = norm_rel_path(&kr.scope);
        let top_seg = scope.split('/').next().unwrap_or("").to_lowercase();
        if NON_END_DIRS.contains(&top_seg.as_str()) {
            continue;
        }
        let already_covered = found_paths.iter().any(|p| {
            p == &scope
                || (scope.len() > p.len() && scope.starts_with(p) && scope.as_bytes()[p.len()] == b'/')
                || (p.len() > scope.len() && p.starts_with(&scope) && p.as_bytes()[scope.len()] == b'/')
        });
        if !already_covered {
            found_paths.push(scope);
        }
    }

    found_paths.sort();
    found_paths.dedup();

    if found_paths.is_empty() {
        return vec![HistoryEnd {
            id: "main".into(),
            name: "主项目".into(),
            paths: vec![".".into()],
            role: "other".into(),
            auto: true,
        }];
    }

    // 生成端列表；重名时附带相对路径消歧
    let mut raw_items: Vec<(String, String, &'static str)> = found_paths
        .into_iter()
        .map(|p| {
            let (role, name) = infer_role_and_name(&p);
            (p, name, role)
        })
        .collect();
    let mut name_counts: HashMap<String, usize> = HashMap::new();
    for (_, name, _) in &raw_items {
        *name_counts.entry(name.clone()).or_insert(0) += 1;
    }
    let mut used_ids: HashSet<String> = HashSet::new();
    let mut ends = Vec::with_capacity(raw_items.len());
    for (idx, (path, name, role)) in raw_items.drain(..).enumerate() {
        let display = if name_counts.get(&name).copied().unwrap_or(0) > 1 {
            format!("{name} ({path})")
        } else {
            name
        };
        let leaf = path.rsplit('/').next().unwrap_or(&path);
        let base_id = slug_id(leaf, idx + 1);
        let id = if used_ids.insert(base_id.clone()) {
            base_id
        } else {
            let full_id = slug_id(&path, idx + 1);
            let mut cand = full_id.clone();
            let mut n = 2usize;
            while !used_ids.insert(cand.clone()) {
                cand = format!("{full_id}-{n}");
                n += 1;
            }
            cand
        };
        ends.push(HistoryEnd {
            id,
            name: display,
            paths: vec![path],
            role: role.into(),
            auto: true,
        });
    }
    ends
}

fn has_non_empty_entries(dir: &Path) -> bool {
    std::fs::read_dir(dir).map(|mut rd| rd.next().is_some()).unwrap_or(false)
}

// ------------------------------------------------------------------ 提交归端与重要性分类

fn path_match_len(file: &str, prefix: &str) -> Option<usize> {
    if prefix == "." || prefix == "*" || prefix.is_empty() {
        return Some(0);
    }
    if file == prefix || (file.len() > prefix.len() && file.starts_with(prefix) && file.as_bytes()[prefix.len()] == b'/') {
        Some(prefix.len())
    } else {
        None
    }
}

/// 将单次提交的改动文件集合按最长前缀归属到各端：
/// - 单个文件归属到最长匹配前缀对应的端（避免 `code` 与 `code/frontend-user` 重叠误判）；
/// - 一次提交命中 ≥2 个不同端时 `cross_end = true`；
/// - 返回 `(命中端 ID 列表, 各端文件数, cross_end, 未命中端文件数, 代表性路径样本)`。
pub fn attribute_commit(
    ends: &[HistoryEnd],
    files: &[String],
) -> (Vec<String>, BTreeMap<String, usize>, bool, usize, Vec<String>) {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_end_samples: HashMap<String, Vec<String>> = HashMap::new();
    let mut unmatched_samples: Vec<String> = Vec::new();
    let mut unmatched = 0usize;

    for raw_file in files {
        let file = norm_rel_path(raw_file);
        if file.is_empty() {
            continue;
        }
        let mut best_len: Option<usize> = None;
        let mut best_ends: Vec<&str> = Vec::new();
        for end in ends {
            let end_best = end.paths.iter().filter_map(|p| path_match_len(&file, p)).max();
            if let Some(len) = end_best {
                match best_len {
                    None => {
                        best_len = Some(len);
                        best_ends.clear();
                        best_ends.push(end.id.as_str());
                    }
                    Some(cur) if len > cur => {
                        best_len = Some(len);
                        best_ends.clear();
                        best_ends.push(end.id.as_str());
                    }
                    Some(cur) if len == cur => {
                        best_ends.push(end.id.as_str());
                    }
                    _ => {}
                }
            }
        }
        if best_ends.is_empty() {
            unmatched += 1;
            if unmatched_samples.len() < 4 {
                unmatched_samples.push(file);
            }
        } else {
            for eid in best_ends {
                *counts.entry(eid.to_string()).or_insert(0) += 1;
                let s = by_end_samples.entry(eid.to_string()).or_default();
                if s.len() < 4 {
                    s.push(file.clone());
                }
            }
        }
    }

    // 保持与配置端顺序一致
    let matched_ends: Vec<String> = ends
        .iter()
        .filter(|e| counts.contains_key(&e.id))
        .map(|e| e.id.clone())
        .collect();
    let cross_end = matched_ends.len() >= 2;

    // 构造最多 12 条样本路径（轮询各命中端确保跨端提交每端都有样本展示）
    let mut sample_files: Vec<String> = Vec::new();
    let max_samples = 12usize;
    for round in 0..4 {
        for eid in &matched_ends {
            if sample_files.len() >= max_samples {
                break;
            }
            if let Some(f) = by_end_samples.get(eid).and_then(|v| v.get(round))
                && !sample_files.contains(f)
            {
                sample_files.push(f.clone());
            }
        }
    }
    for f in unmatched_samples {
        if sample_files.len() >= max_samples {
            break;
        }
        if !sample_files.contains(&f) {
            sample_files.push(f);
        }
    }

    (matched_ends, counts, cross_end, unmatched, sample_files)
}

/// 返回版本标签与里程碑的完整判定规则说明（按优先级顺序，供前端悬停提示与「判定规则」面板直接展示）。
pub fn milestone_rules() -> Vec<HistoryMilestoneRule> {
    vec![
        HistoryMilestoneRule {
            id: "tag".into(),
            label: "版本标签".into(),
            level: "tag".into(),
            condition: "提交关联任意 Git Tag（refs/tags/*）".into(),
            detail: "最高优先级：只要提交上打有 Git 版本标签（如 v1.0.0），即标记为版本标签并在顶部速览条展示。".into(),
        },
        HistoryMilestoneRule {
            id: "init".into(),
            label: "仓库初始化".into(),
            level: "milestone".into(),
            condition: "无父提交（parents = 0）".into(),
            detail: "仓库首个根提交，用于标示项目演进起点。".into(),
        },
        HistoryMilestoneRule {
            id: "breaking".into(),
            label: "破坏性变更".into(),
            level: "milestone".into(),
            condition: "标题含 !:（如 feat!:/refactor(api)!:）或 BREAKING CHANGE".into(),
            detail: "Conventional Commits 破坏性变更标记，提示可能影响接口兼容、数据结构或部署方式。".into(),
        },
        HistoryMilestoneRule {
            id: "phase_keyword".into(),
            label: "阶段/版本里程碑".into(),
            level: "milestone".into(),
            condition: "标题命中 release / milestone / phase N / M1~M9 / vX.Y(.Z) / 发版 / 正式发布 / 里程碑 / 阶段N".into(),
            detail: "当提交信息明确包含版本号或阶段交付关键词时自动归入里程碑。".into(),
        },
        HistoryMilestoneRule {
            id: "merge".into(),
            label: "分支合并".into(),
            level: "milestone".into(),
            condition: "Merge Commit（父提交数 ≥ 2）".into(),
            detail: "通过 --diff-merges=first-parent 统计合入改动文件并归属到对应端。".into(),
        },
        HistoryMilestoneRule {
            id: "cross_end_feat".into(),
            label: "跨端重要特性".into(),
            level: "milestone".into(),
            condition: "提交类型为 feat 或 refactor，且同时改动 ≥ 2 个已配置端".into(),
            detail: "提交标题以 feat:/refactor:（可带作用域）开头，且改动文件按最长路径前缀命中至少 2 个端（可在「端映射」中调整各端目录）。".into(),
        },
        HistoryMilestoneRule {
            id: "large_change".into(),
            label: "大型功能/重构".into(),
            level: "milestone".into(),
            condition: "提交类型为 feat 或 refactor，且单次改动文件数 ≥ 10".into(),
            detail: "即使只涉及单个端，只要类型为 feat/refactor 且变动文件达到 10 个及以上，即视为重要功能或重构里程碑。".into(),
        },
    ]
}

fn milestone_keyword_match(subject: &str) -> Option<String> {
    static MILESTONE_RE: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[\s(\[【:/-])(?:release|milestone|phase[\s_-]*\d+|m[1-9]\b|v\d+\.\d+(?:\.\d+)?)(?:$|[\s)\]】:,./-])|发版|正式发布|里程碑|阶段[一二三四五六七八九十0-9]").unwrap()
    });
    MILESTONE_RE.find(subject).map(|m| {
        m.as_str()
            .trim_matches(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | '【' | '】' | ':' | '/' | '-' | ',' | '.'))
            .to_string()
    })
}

/// 识别 Conventional Commits 类型及是否破坏性变更，并判定提交重要性级别。
pub fn classify_importance(
    subject: &str,
    parents: &[String],
    tags: &[String],
    cross_end: bool,
    file_count: usize,
) -> (&'static str, Option<String>, &'static str) {
    static CONV: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"^(feat|fix|refactor|docs|perf|test|style|chore|build|ci|revert|merge)(?:\([^)]+\))?(!)?:\s*").unwrap()
    });

    let trimmed = subject.trim();
    let low = trimmed.to_lowercase();
    let (commit_kind, breaking) = if let Some(caps) = CONV.captures(&low) {
        let kind = match caps.get(1).map(|m| m.as_str()).unwrap_or("") {
            "feat" => "feat",
            "fix" => "fix",
            "refactor" => "refactor",
            "docs" => "docs",
            "perf" => "perf",
            "test" => "test",
            "style" => "style",
            "merge" => "merge",
            "chore" | "build" | "ci" | "revert" => "chore",
            _ => "other",
        };
        (kind, caps.get(2).is_some())
    } else if parents.len() > 1 || low.starts_with("merge ") {
        ("merge", false)
    } else {
        ("other", false)
    };

    if !tags.is_empty() {
        return ("tag", Some("版本标签".into()), commit_kind);
    }
    if parents.is_empty() {
        return ("milestone", Some("仓库初始化".into()), commit_kind);
    }
    if breaking || low.contains("breaking change") {
        return ("milestone", Some("破坏性变更".into()), commit_kind);
    }
    if milestone_keyword_match(trimmed).is_some() {
        return ("milestone", Some("阶段/版本里程碑".into()), commit_kind);
    }
    if parents.len() > 1 {
        return ("milestone", Some("分支合并".into()), commit_kind);
    }
    if matches!(commit_kind, "feat" | "refactor") && cross_end {
        return ("milestone", Some("跨端重要特性".into()), commit_kind);
    }
    if matches!(commit_kind, "feat" | "refactor") && file_count >= 10 {
        return ("milestone", Some("大型功能/重构".into()), commit_kind);
    }
    ("normal", None, commit_kind)
}

fn build_importance_detail(
    reason: Option<&str>,
    commit_kind: &str,
    subject: &str,
    parents: &[String],
    tags: &[String],
    matched_end_names: &[String],
    file_count: usize,
) -> Option<String> {
    let reason = reason?;
    let detail = match reason {
        "版本标签" => format!(
            "命中规则「版本标签」：关联 Git 标签 {}（带 Git Tag 的提交按最高优先级归入版本标签）。",
            tags.join("、")
        ),
        "仓库初始化" => "命中规则「仓库初始化」：此提交无父提交（parents = 0），为仓库首个根提交。".to_string(),
        "破坏性变更" => {
            if subject.to_lowercase().contains("breaking change") {
                "命中规则「破坏性变更」：提交标题包含 BREAKING CHANGE 标记。".to_string()
            } else {
                format!("命中规则「破坏性变更」：提交标题带 Conventional Commits 破坏性前缀（{commit_kind}!:）。")
            }
        }
        "阶段/版本里程碑" => {
            let kw = milestone_keyword_match(subject.trim()).filter(|s| !s.is_empty());
            match kw {
                Some(k) => format!(
                    "命中规则「阶段/版本里程碑」：提交标题包含关键词「{k}」（匹配 release / milestone / phase N / M1~M9 / vX.Y / 发版 / 里程碑 / 阶段等）。"
                ),
                None => "命中规则「阶段/版本里程碑」：提交标题命中版本/阶段关键词。".to_string(),
            }
        }
        "分支合并" => format!(
            "命中规则「分支合并」：此提交为 Merge Commit（{} 个父提交），本次合入涉及 {} 个文件。",
            parents.len(),
            file_count
        ),
        "跨端重要特性" => {
            let ends_desc = if matched_end_names.is_empty() {
                "多个已配置端".to_string()
            } else {
                format!("{} 个端（{}）", matched_end_names.len(), matched_end_names.join("、"))
            };
            format!(
                "命中规则「跨端重要特性」：提交类型为 {commit_kind}（规则：feat / refactor）且同时改动了 {ends_desc}，共改动 {file_count} 个文件。"
            )
        }
        "大型功能/重构" => format!(
            "命中规则「大型功能/重构」：提交类型为 {commit_kind}（规则：feat / refactor）且单次改动 {file_count} 个文件（达到 ≥ 10 个文件阈值）。"
        ),
        other => format!("命中规则「{other}」。"),
    };
    Some(detail)
}

// ------------------------------------------------------------------ Git 历史读取与分页

const LOG_FORMAT: &str = "--format=%x1e%H%x1f%P%x1f%an%x1f%ae%x1f%at%x1f%ct%x1f%D%x1f%s";

struct RawCommit {
    hash: String,
    parents: Vec<String>,
    author: String,
    author_email: String,
    authored_at: i64,
    committed_at: i64,
    tags: Vec<String>,
    subject: String,
    files: Vec<String>,
}

fn parse_tags_from_decorate(deco: &str) -> Vec<String> {
    let mut tags = Vec::new();
    for part in deco.split(", ") {
        let p = part.trim();
        if let Some(t) = p.strip_prefix("tag: ")
            && !t.is_empty()
        {
            tags.push(t.to_string());
        }
    }
    tags
}

fn parse_raw_log(out: &str) -> Vec<RawCommit> {
    let mut commits = Vec::new();
    for rec in out.split('\x1e') {
        let rec = rec.trim_start_matches(['\r', '\n']);
        if rec.is_empty() {
            continue;
        }
        let mut lines = rec.lines();
        let Some(header) = lines.next() else { continue };
        let parts: Vec<&str> = header.splitn(8, '\x1f').collect();
        if parts.len() < 8 {
            continue;
        }
        let hash = parts[0].trim().to_string();
        if hash.is_empty() {
            continue;
        }
        let parents = parts[1].split_whitespace().map(str::to_string).collect();
        let author = parts[2].to_string();
        let author_email = parts[3].trim().to_string();
        let authored_at = parts[4].parse::<i64>().unwrap_or(0) * 1000;
        let committed_at = parts[5].parse::<i64>().unwrap_or(0) * 1000;
        let tags = parse_tags_from_decorate(parts[6]);
        let subject = parts[7].to_string();
        let mut files: Vec<String> = Vec::new();
        for line in lines {
            let f = line.trim();
            if !f.is_empty() {
                files.push(f.to_string());
            }
        }
        commits.push(RawCommit {
            hash,
            parents,
            author,
            author_email,
            authored_at,
            committed_at,
            tags,
            subject,
            files,
        });
    }
    commits
}

fn run_log_with_files(repo: &Path, extra_args: &[&str]) -> Result<Vec<RawCommit>, String> {
    let mut args = vec![
        "log",
        "--date-order",
        "--decorate-refs=refs/tags",
        "--diff-merges=first-parent",
        "--no-renames",
        "--name-only",
        LOG_FORMAT,
    ];
    args.extend_from_slice(extra_args);
    match git::run(repo, &args) {
        Ok(out) => Ok(parse_raw_log(&out)),
        Err(_) => {
            // 兼容旧版 Git（< 2.31 不支持 --diff-merges=first-parent）
            let mut fb = vec![
                "log",
                "--date-order",
                "--decorate-refs=refs/tags",
                "--no-renames",
                "--name-only",
                LOG_FORMAT,
            ];
            fb.extend_from_slice(extra_args);
            let out = git::run(repo, &fb).map_err(|e| e.to_string())?;
            Ok(parse_raw_log(&out))
        }
    }
}

/// 对给定提交哈希列表一次批量读取元数据与全量改动文件（保证按端筛选时仍保留跨端标记）。
fn fetch_commits_by_hashes(repo: &Path, hashes: &[String]) -> Result<Vec<RawCommit>, String> {
    if hashes.is_empty() {
        return Ok(Vec::new());
    }
    let mut args: Vec<&str> = vec!["--no-walk=unsorted"];
    args.extend(hashes.iter().map(String::as_str));
    run_log_with_files(repo, &args)
}

fn to_history_commit(raw: RawCommit, ends: &[HistoryEnd]) -> HistoryCommit {
    let file_count = raw.files.len();
    let (matched_ends, end_file_counts, cross_end, unmatched_files, sample_files) =
        attribute_commit(ends, &raw.files);
    let (importance, importance_reason, commit_kind) =
        classify_importance(&raw.subject, &raw.parents, &raw.tags, cross_end, file_count);
    let matched_end_names: Vec<String> = matched_ends
        .iter()
        .map(|eid| {
            ends.iter()
                .find(|e| e.id == *eid)
                .map(|e| e.name.clone())
                .unwrap_or_else(|| eid.clone())
        })
        .collect();
    let importance_detail = build_importance_detail(
        importance_reason.as_deref(),
        commit_kind,
        &raw.subject,
        &raw.parents,
        &raw.tags,
        &matched_end_names,
        file_count,
    );
    HistoryCommit {
        short: raw.hash.chars().take(8).collect(),
        hash: raw.hash,
        parents: raw.parents,
        author: raw.author,
        author_email: raw.author_email,
        authored_at: raw.authored_at,
        committed_at: raw.committed_at,
        subject: raw.subject,
        tags: raw.tags,
        importance: importance.into(),
        importance_reason,
        importance_detail,
        commit_kind: commit_kind.into(),
        ends: matched_ends,
        cross_end,
        end_file_counts,
        unmatched_files,
        file_count,
        sample_files,
    }
}

fn matches_author(c: &HistoryCommit, author_filter: Option<&str>) -> bool {
    let Some(af) = author_filter else { return true };
    let af_low = af.to_lowercase();
    if af_low.contains('<') && af_low.ends_with('>') {
        let full = format!("{} <{}>", c.author, c.author_email).to_lowercase();
        full == af_low
    } else {
        c.author.to_lowercase().contains(&af_low)
            || c.author_email.to_lowercase().contains(&af_low)
    }
}

fn matches_query(c: &HistoryCommit, q_terms: &[String]) -> bool {
    if q_terms.is_empty() {
        return true;
    }
    let hay = format!(
        "{} {} {} {} {} {}",
        c.subject.to_lowercase(),
        c.author.to_lowercase(),
        c.author_email.to_lowercase(),
        c.hash.to_lowercase(),
        c.tags.join(" ").to_lowercase(),
        c.sample_files.join(" ").to_lowercase(),
    );
    q_terms.iter().all(|t| hay.contains(t.as_str()))
}

fn matches_filters(
    c: &HistoryCommit,
    end_filter: &str,
    only_important: bool,
    author_filter: Option<&str>,
    q_terms: &[String],
) -> bool {
    if only_important && c.importance == "normal" {
        return false;
    }
    if !matches_author(c, author_filter) {
        return false;
    }
    let end_ok = match end_filter {
        "" | FILTER_ALL => true,
        FILTER_CROSS => c.cross_end,
        FILTER_ROOT => c.ends.is_empty(),
        eid => c.ends.iter().any(|x| x == eid),
    };
    end_ok && matches_query(c, q_terms)
}

/// 列出指定分支上的提交人列表（按提交数降序，最多 `limit` 位）。
pub fn list_authors(repo: &Path, rev: &str, limit: usize) -> Vec<HistoryAuthor> {
    let Ok(out) = git::run(repo, &["shortlog", "-sne", rev]) else {
        return Vec::new();
    };
    out.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            let (cnt_str, ident) = trimmed.split_once('\t')?;
            let count = cnt_str.trim().parse::<usize>().ok()?;
            let ident = ident.trim();
            let (name, email) = if let Some((n, rest)) = ident.rsplit_once('<') {
                if let Some(em) = rest.strip_suffix('>') {
                    (n.trim().to_string(), em.trim().to_string())
                } else {
                    (ident.to_string(), String::new())
                }
            } else {
                (ident.to_string(), String::new())
            };
            if name.is_empty() && email.is_empty() {
                return None;
            }
            Some(HistoryAuthor { name, email, count })
        })
        .take(limit)
        .collect()
}

/// 列出仓库版本标签（按提交时间倒序，最多 40 个）。
pub fn list_tags(repo: &Path, limit: usize) -> Vec<HistoryTag> {
    let fmt = "%(refname:short)%09%(*objectname)%09%(objectname)%09%(creatordate:unix)%09%(contents:subject)";
    let Ok(out) = git::run(repo, &["for-each-ref", "--sort=-creatordate", &format!("--format={fmt}"), "refs/tags"]) else {
        return Vec::new();
    };
    out.lines()
        .filter_map(|line| {
            let p: Vec<&str> = line.splitn(5, '\t').collect();
            if p.len() < 5 || p[0].is_empty() {
                return None;
            }
            let hash = if !p[1].is_empty() { p[1] } else { p[2] };
            Some(HistoryTag {
                name: p[0].to_string(),
                short: hash.chars().take(8).collect(),
                hash: hash.to_string(),
                committed_at: p[3].parse::<i64>().unwrap_or(0) * 1000,
                subject: p[4].to_string(),
            })
        })
        .take(limit)
        .collect()
}

fn resolve_rev(repo: &Path, rev: Option<&str>) -> Result<String, String> {
    let target = rev.map(str::trim).filter(|s| !s.is_empty());
    if let Some(r) = target {
        git::valid_ref_name(r).map_err(|e| e.to_string())?;
        git::run(repo, &["rev-parse", "--verify", &format!("{r}^{{commit}}")])
            .map_err(|_| format!("找不到分支或提交引用：{r}"))?;
        Ok(r.to_string())
    } else {
        Ok("HEAD".to_string())
    }
}

/// 分页/增量读取项目历史时间线：
/// - 若按具体端筛选（且该端配置了非 `.` 路径前缀），先通过 `git log --format=%H -- <paths>` 在 git 内核级快速定位候选提交，
///   再批量一次回查全量改动文件，既保证大仓库毫秒级响应，又完整保留跨端标记；
/// - 若筛选跨端 / 仅里程碑 / 关键词，使用有界增量分批扫描（每批 120 条，单次最多扫描 1200 条），避免大仓库卡死 UI。
pub fn load_page(repo: &Path, ends: &[HistoryEnd], query: &HistoryQuery) -> Result<HistoryPage, String> {
    if !git::is_repo(repo) {
        return Err("当前项目目录不是 Git 仓库".into());
    }
    if git::head_commit(repo).is_none() {
        return Ok(HistoryPage {
            rev: query.rev.clone().unwrap_or_else(|| "HEAD".into()),
            items: Vec::new(),
            next_cursor: None,
            has_more: false,
            scanned: 0,
            total_commits: Some(0),
            tags: Vec::new(),
            authors: Vec::new(),
        });
    }

    let rev = resolve_rev(repo, query.rev.as_deref())?;
    let limit = query.limit.unwrap_or(60).clamp(10, 200);
    let end_filter = query.end_id.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(FILTER_ALL);
    let author_filter_clean: Option<String> = query
        .author
        .as_deref()
        .map(|s| s.chars().filter(|c| !c.is_control()).collect::<String>())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let author_filter = author_filter_clean.as_deref();
    let author_flag = author_filter.map(|a| format!("--author={a}"));
    let q_terms: Vec<String> = query
        .query
        .as_deref()
        .unwrap_or("")
        .to_lowercase()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let has_post_filter = query.only_important || !q_terms.is_empty() || matches!(end_filter, FILTER_CROSS | FILTER_ROOT);

    // 若按具体端筛选，检查该端是否具备具体的 pathspec（可用于 git 原生剪枝）
    let end_pathspecs: Option<Vec<String>> = if !matches!(end_filter, FILTER_ALL | FILTER_CROSS | FILTER_ROOT) {
        ends.iter().find(|e| e.id == end_filter).and_then(|e| {
            let concrete: Vec<String> = e
                .paths
                .iter()
                .filter(|p| !p.is_empty() && *p != "." && *p != "*")
                .cloned()
                .collect();
            (!concrete.is_empty()).then_some(concrete)
        })
    } else {
        None
    };

    let tags = if query.cursor == 0 { list_tags(repo, 40) } else { Vec::new() };
    let authors = if query.cursor == 0 { list_authors(repo, &rev, 100) } else { Vec::new() };
    let total_commits = if query.cursor == 0 {
        let mut count_args: Vec<&str> = vec!["rev-list", "--count"];
        if let Some(ref af) = author_flag {
            count_args.extend(["-i", "-F", af.as_str()]);
        }
        count_args.push(&rev);
        if let Some(ref ps) = end_pathspecs {
            count_args.push("--");
            count_args.extend(ps.iter().map(String::as_str));
        }
        git::run(repo, &count_args).ok().and_then(|s| s.parse::<usize>().ok())
    } else {
        None
    };

    // 单次请求最多扫描 1200 条提交，防止大仓库在强过滤条件下阻塞 UI
    let scan_budget: usize = if has_post_filter { 1200 } else { limit + 1 };
    let batch_size: usize = if has_post_filter { 120 } else { limit + 1 };

    let mut cur_skip = query.cursor;
    let mut scanned = 0usize;
    let mut items: Vec<HistoryCommit> = Vec::new();
    let mut exhausted = false;

    while items.len() < limit && scanned < scan_budget {
        let take = batch_size.min(scan_budget - scanned);
        let skip_arg = format!("--skip={cur_skip}");
        let n_arg = format!("-n{take}");

        let raw_batch: Vec<RawCommit> = if let Some(ref ps) = end_pathspecs {
            let mut h_args: Vec<&str> = vec!["log", "--date-order", "--format=%H"];
            if let Some(ref af) = author_flag {
                h_args.extend(["-i", "-F", af.as_str()]);
            }
            h_args.extend([skip_arg.as_str(), n_arg.as_str(), rev.as_str(), "--"]);
            h_args.extend(ps.iter().map(String::as_str));
            let out = git::run(repo, &h_args).map_err(|e| e.to_string())?;
            let hashes: Vec<String> = out.lines().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
            if hashes.is_empty() {
                exhausted = true;
                break;
            }
            let got = hashes.len();
            let batch = fetch_commits_by_hashes(repo, &hashes)?;
            if got < take {
                exhausted = true;
            }
            batch
        } else {
            let mut extra: Vec<&str> = Vec::new();
            if let Some(ref af) = author_flag {
                extra.extend(["-i", "-F", af.as_str()]);
            }
            extra.extend([skip_arg.as_str(), n_arg.as_str(), rev.as_str()]);
            let batch = run_log_with_files(repo, &extra)?;
            if batch.len() < take {
                exhausted = true;
            }
            batch
        };

        if raw_batch.is_empty() {
            exhausted = true;
            break;
        }

        let raw_len = raw_batch.len();
        let mut consumed = 0usize;
        for raw in raw_batch {
            consumed += 1;
            let hc = to_history_commit(raw, ends);
            if matches_filters(&hc, end_filter, query.only_important, author_filter, &q_terms) {
                items.push(hc);
                if items.len() >= limit {
                    break;
                }
            }
        }
        cur_skip += consumed;
        scanned += consumed;

        if consumed < raw_len {
            // 本批还有未消费提交，必然存在下一页
            exhausted = false;
        }
        if items.len() >= limit || exhausted {
            break;
        }
    }

    // 当正好耗尽预算或拉满 limit 时，精确判断 has_more
    let has_more = if exhausted {
        false
    } else if !has_post_filter && total_commits.is_some_and(|t| cur_skip >= t) {
        false
    } else {
        true
    };
    let next_cursor = has_more.then_some(cur_skip);

    Ok(HistoryPage {
        rev,
        items,
        next_cursor,
        has_more,
        scanned,
        total_commits,
        tags,
        authors,
    })
}

// ------------------------------------------------------------------ 演进记录摘要与知识库沉淀

fn format_date(ms: i64) -> String {
    // 无额外日期依赖：纯整数换算 UTC+8 日期（YYYY-MM-DD）
    let secs = ms / 1000 + 8 * 3600;
    let days = secs.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn format_month(ms: i64) -> String {
    let secs = ms / 1000 + 8 * 3600;
    let days = secs.div_euclid(86_400);
    let (y, m, _) = civil_from_days(days);
    format!("{y:04} 年 {m:02} 月")
}

/// Howard Hinnant 算法：自 1970-01-01 的天数 → `(year, month, day)`。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

fn end_display_label(ends: &[HistoryEnd], end_id: Option<&str>) -> String {
    match end_id.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some(FILTER_ALL) => "全项目".into(),
        Some(FILTER_CROSS) => "跨端协同".into(),
        Some(FILTER_ROOT) => "仓库公共".into(),
        Some(id) => ends.iter().find(|e| e.id == id).map(|e| e.name.clone()).unwrap_or_else(|| id.to_string()),
    }
}

fn collect_for_summary(repo: &Path, ends: &[HistoryEnd], spec: &HistorySummarySpec) -> Result<(String, Vec<HistoryCommit>, Vec<HistoryTag>), String> {
    let want = spec.max_commits.unwrap_or(180).clamp(20, 500);
    let mut cursor = 0usize;
    let mut all: Vec<HistoryCommit> = Vec::new();
    let mut rev_used = spec.rev.clone().unwrap_or_else(|| "HEAD".into());
    let mut tags = Vec::new();

    for _ in 0..4 {
        if all.len() >= want {
            break;
        }
        let page = load_page(
            repo,
            ends,
            &HistoryQuery {
                rev: spec.rev.clone(),
                end_id: spec.end_id.clone(),
                only_important: spec.only_important,
                author: None,
                query: None,
                cursor,
                limit: Some((want - all.len()).min(200)),
            },
        )?;
        rev_used = page.rev;
        if cursor == 0 {
            tags = page.tags;
        }
        all.extend(page.items);
        match page.next_cursor {
            Some(next) if page.has_more => cursor = next,
            _ => break,
        }
    }
    Ok((rev_used, all, tags))
}

/// 构造发送给本机 Agent 的演进总结提示词；返回 `(prompt, commit_count, default_title)`。
pub fn build_summary_prompt(
    project_name: &str,
    repo: &Path,
    ends: &[HistoryEnd],
    spec: &HistorySummarySpec,
) -> Result<(String, usize, String), String> {
    let (rev, commits, _) = collect_for_summary(repo, ends, spec)?;
    if commits.is_empty() {
        return Err("当前筛选条件下没有可总结的提交记录".into());
    }
    let scope_label = end_display_label(ends, spec.end_id.as_deref());
    let title = spec
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{project_name} 项目演进记录（{scope_label}）"));

    let end_name_map: HashMap<&str, &str> = ends.iter().map(|e| (e.id.as_str(), e.name.as_str())).collect();
    let newest = commits.first().map(|c| format_date(c.committed_at)).unwrap_or_default();
    let oldest = commits.last().map(|c| format_date(c.committed_at)).unwrap_or_default();

    let mut prompt = String::new();
    prompt.push_str(&format!("请为项目「{project_name}」整理一份演进记录，目标标题：`# {title}`。\n"));
    prompt.push_str(&format!(
        "- 统计范围：{scope_label}（分支/引用 `{rev}`，时间跨度 {oldest} ~ {newest}，共 {} 条提交）\n",
        commits.len()
    ));
    if !ends.is_empty() {
        let mapping = ends
            .iter()
            .map(|e| format!("{}（`{}`）", e.name, e.paths.join(", ")))
            .collect::<Vec<_>>()
            .join("、");
        prompt.push_str(&format!("- 项目多端映射：{mapping}\n"));
    }
    prompt.push_str("\n## Git 提交摘要（按时间倒序）\n\n");

    // 限制字符预算避免超长上下文
    let mut budget = 26_000usize;
    let mut cur_month = String::new();
    for c in &commits {
        let m = format_month(c.committed_at);
        if m != cur_month {
            cur_month = m.clone();
            let header = format!("\n### {cur_month}\n");
            prompt.push_str(&header);
        }
        let end_names: Vec<&str> = c
            .ends
            .iter()
            .map(|id| end_name_map.get(id.as_str()).copied().unwrap_or(id.as_str()))
            .collect();
        let end_tag = if end_names.is_empty() {
            "仓库公共".to_string()
        } else if c.cross_end {
            format!("{}｜跨端", end_names.join("+"))
        } else {
            end_names.join("+")
        };
        let imp = match c.importance.as_str() {
            "tag" => format!(" [版本标签: {}]", c.tags.join(", ")),
            "milestone" => format!(" [里程碑: {}]", c.importance_reason.as_deref().unwrap_or("重要提交")),
            _ => String::new(),
        };
        let safe_sub = project::safe_title(&c.subject);
        let sample = if c.sample_files.is_empty() {
            String::new()
        } else {
            let preview: Vec<&str> = c.sample_files.iter().take(4).map(String::as_str).collect();
            format!("（改动 {} 个文件：{}）", c.file_count, preview.join(", "))
        };
        let line = format!(
            "- {} `{}` [{}]{} {} — {}{}\n",
            format_date(c.committed_at),
            c.short,
            end_tag,
            imp,
            safe_sub,
            c.author,
            sample,
        );
        if line.len() > budget {
            prompt.push_str("\n（其余较早提交因长度限制已省略）\n");
            break;
        }
        budget -= line.len();
        prompt.push_str(&line);
    }

    Ok((prompt, commits.len(), title))
}

/// 无需 Agent 的确定性演进记录生成（用于离线/未安装 CLI Agent 或快速一键归档）。
pub fn build_deterministic_evolution_md(
    project_name: &str,
    repo: &Path,
    ends: &[HistoryEnd],
    spec: &HistorySummarySpec,
) -> Result<(String, usize, String), String> {
    let (rev, commits, _) = collect_for_summary(repo, ends, spec)?;
    if commits.is_empty() {
        return Err("当前筛选条件下没有可生成的提交记录".into());
    }
    let scope_label = end_display_label(ends, spec.end_id.as_deref());
    let title = spec
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{project_name} 项目演进记录（{scope_label}）"));

    let end_name_map: HashMap<&str, &str> = ends.iter().map(|e| (e.id.as_str(), e.name.as_str())).collect();
    let newest = commits.first().map(|c| format_date(c.committed_at)).unwrap_or_default();
    let oldest = commits.last().map(|c| format_date(c.committed_at)).unwrap_or_default();
    let tag_commits: Vec<&HistoryCommit> = commits.iter().filter(|c| c.importance == "tag").collect();
    let milestone_commits: Vec<&HistoryCommit> = commits.iter().filter(|c| c.importance == "milestone").collect();
    let cross_count = commits.iter().filter(|c| c.cross_end).count();

    let mut md = String::new();
    md.push_str(&format!("# {title}\n\n"));
    md.push_str(&format!(
        "> 基于 Git 分支 `{rev}` 的提交历史自动整理（时间跨度 {oldest} ～ {newest}，共 {n} 条提交，含 {tags} 个版本标签、{ms} 个里程碑、{cross} 次跨端协同）。\n\n",
        n = commits.len(),
        tags = tag_commits.len(),
        ms = milestone_commits.len(),
        cross = cross_count,
    ));

    if !tag_commits.is_empty() {
        md.push_str("## 版本标签\n\n");
        for c in &tag_commits {
            md.push_str(&format!(
                "- **{}**（{} · `{}`）：{}\n",
                c.tags.join(" / "),
                format_date(c.committed_at),
                c.short,
                project::safe_title(&c.subject)
            ));
        }
        md.push('\n');
    }

    if !milestone_commits.is_empty() {
        md.push_str("## 关键里程碑\n\n");
        for c in milestone_commits.iter().take(25) {
            let reason = c.importance_reason.as_deref().unwrap_or("里程碑");
            let end_names: Vec<&str> = c
                .ends
                .iter()
                .map(|id| end_name_map.get(id.as_str()).copied().unwrap_or(id.as_str()))
                .collect();
            let scope = if end_names.is_empty() {
                "仓库公共".to_string()
            } else if c.cross_end {
                format!("{} · 跨端", end_names.join(" + "))
            } else {
                end_names.join(" + ")
            };
            md.push_str(&format!(
                "- {} `{}` [{} · {}] {}\n",
                format_date(c.committed_at),
                c.short,
                reason,
                scope,
                project::safe_title(&c.subject)
            ));
        }
        md.push('\n');
    }

    md.push_str("## 分阶段演进脉络\n");
    let mut cur_month = String::new();
    for c in &commits {
        let m = format_month(c.committed_at);
        if m != cur_month {
            cur_month = m.clone();
            md.push_str(&format!("\n### {cur_month}\n\n"));
        }
        let end_names: Vec<&str> = c
            .ends
            .iter()
            .map(|id| end_name_map.get(id.as_str()).copied().unwrap_or(id.as_str()))
            .collect();
        let scope = if end_names.is_empty() {
            "仓库公共".to_string()
        } else if c.cross_end {
            format!("{} · 跨端", end_names.join(" + "))
        } else {
            end_names.join(" + ")
        };
        let badge = match c.importance.as_str() {
            "tag" => format!("`{}` ", c.tags.join(", ")),
            "milestone" => format!("**【{}】** ", c.importance_reason.as_deref().unwrap_or("里程碑")),
            _ => String::new(),
        };
        md.push_str(&format!(
            "- {} `{}` [{}] {}{}（{}）\n",
            format_date(c.committed_at),
            c.short,
            scope,
            badge,
            project::safe_title(&c.subject),
            c.author
        ));
    }
    Ok((md, commits.len(), title))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge;

    struct TempRepo(PathBuf);
    impl TempRepo {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("dp-hist-{}", devpulse_core::ids::new_id()));
            std::fs::create_dir_all(&p).unwrap();
            let p = p.canonicalize().unwrap();
            git::run(&p, &["init", "-q", "-b", "main"]).unwrap();
            Self(p)
        }
        fn put(&self, rel: &str, text: &str) {
            let full = self.0.join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        }
        fn commit(&self, msg: &str, ts_secs: i64) -> String {
            self.commit_as(msg, ts_secs, "Dev", "dev@example.com")
        }
        fn commit_as(&self, msg: &str, ts_secs: i64, name: &str, email: &str) -> String {
            git::run(&self.0, &["add", "-A"]).unwrap();
            let date = format!("{ts_secs} +0800");
            let mut cmd = std::process::Command::new("git");
            cmd.current_dir(&self.0)
                .env("GIT_AUTHOR_DATE", &date)
                .env("GIT_COMMITTER_DATE", &date)
                .args(["-c", &format!("user.name={name}"), "-c", &format!("user.email={email}"), "commit", "-qm", msg]);
            let out = cmd.output().unwrap();
            assert!(out.status.success(), "commit failed: {}", String::from_utf8_lossy(&out.stderr));
            git::head_commit(&self.0).unwrap()
        }
        fn tag(&self, name: &str) {
            git::run(&self.0, &["tag", name]).unwrap();
        }
    }
    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn detects_demo_project_nested_and_top_level_ends() {
        let r = TempRepo::new();
        r.put("code/frontend-user/package.json", r#"{"name":"user"}"#);
        r.put("code/frontend-admin/package.json", r#"{"name":"admin"}"#);
        r.put("backend/go.mod", "module example/backend\n");
        r.put("docs/overview.md", "# 概览\n");
        r.put("scripts/deploy.sh", "#!/bin/sh\n");

        let ends = detect_ends(&r.0);
        let paths: Vec<Vec<String>> = ends.iter().map(|e| e.paths.clone()).collect();
        assert_eq!(
            paths,
            vec![
                vec!["backend".to_string()],
                vec!["code/frontend-admin".to_string()],
                vec!["code/frontend-user".to_string()],
            ]
        );
        let by_path = |p: &str| ends.iter().find(|e| e.paths[0] == p).unwrap();
        assert_eq!(by_path("code/frontend-user").name, "用户端");
        assert_eq!(by_path("code/frontend-user").role, "frontend_user");
        assert_eq!(by_path("code/frontend-admin").name, "管理端");
        assert_eq!(by_path("code/frontend-admin").role, "frontend_admin");
        assert_eq!(by_path("backend").name, "后端");
        assert_eq!(by_path("backend").role, "backend");
    }

    #[test]
    fn detects_monorepo_without_splitting_leaf_app_internals() {
        let r = TempRepo::new();
        r.put("apps/desktop/package.json", r#"{"name":"desktop"}"#);
        r.put("apps/desktop/src-tauri/Cargo.toml", "[package]\nname=\"t\"\n");
        r.put("crates/devpulse-core/Cargo.toml", "[package]\nname=\"c\"\n");
        r.put("crates/devpulse-hub/Cargo.toml", "[package]\nname=\"h\"\n");

        let ends = detect_ends(&r.0);
        let paths: Vec<&str> = ends.iter().map(|e| e.paths[0].as_str()).collect();
        assert_eq!(paths, vec!["apps/desktop", "crates/devpulse-core", "crates/devpulse-hub"]);
        assert_eq!(ends[0].name, "桌面端");
    }

    #[test]
    fn falls_back_to_single_main_end_for_flat_repo() {
        let r = TempRepo::new();
        r.put("Cargo.toml", "[package]\nname=\"solo\"\n");
        r.put("src/main.rs", "fn main() {}\n");

        let ends = detect_ends(&r.0);
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].id, "main");
        assert_eq!(ends[0].paths, vec!["."]);
    }

    #[test]
    fn attributes_cross_end_commits_and_shows_in_all_involved_ends() {
        let r = TempRepo::new();
        r.put("code/frontend-user/package.json", "{}");
        r.put("code/frontend-admin/package.json", "{}");
        r.put("backend/go.mod", "module be\n");
        r.commit("chore: 初始化仓库结构", 1_760_000_000);

        r.put("code/frontend-user/src/home.ts", "export const a = 1;");
        r.commit("feat(user): 新增用户端首页", 1_760_086_400);

        r.put("code/frontend-admin/src/orders.ts", "export const o = 1;");
        r.put("backend/internal/order.go", "package internal");
        let cross_hash = r.commit("feat(order): 管理端与后端联调订单导出", 1_760_172_800);
        r.tag("v1.0.0");

        r.put("README.md", "# root change");
        r.commit("docs: 更新根目录说明", 1_760_259_200);

        let ends = detect_ends(&r.0);
        let user_id = ends.iter().find(|e| e.paths[0] == "code/frontend-user").unwrap().id.clone();
        let admin_id = ends.iter().find(|e| e.paths[0] == "code/frontend-admin").unwrap().id.clone();
        let be_id = ends.iter().find(|e| e.paths[0] == "backend").unwrap().id.clone();

        // 1. 全量视角：跨端提交同时带 admin + backend 与 cross_end=true，且带版本标签
        let all = load_page(&r.0, &ends, &HistoryQuery::default()).unwrap();
        assert_eq!(all.items.len(), 4);
        let cross = all.items.iter().find(|c| c.hash == cross_hash).unwrap();
        assert!(cross.cross_end);
        assert!(cross.ends.contains(&admin_id) && cross.ends.contains(&be_id));
        assert!(!cross.ends.contains(&user_id));
        assert_eq!(cross.importance, "tag");
        assert_eq!(cross.tags, vec!["v1.0.0"]);

        // 2. 按管理端筛选：跨端提交仍显示，且保留跨端与后端标记！
        let admin_page = load_page(
            &r.0,
            &ends,
            &HistoryQuery { end_id: Some(admin_id.clone()), ..Default::default() },
        )
        .unwrap();
        let admin_cross = admin_page.items.iter().find(|c| c.hash == cross_hash).expect("cross commit in admin");
        assert!(admin_cross.cross_end);
        assert!(admin_cross.ends.contains(&be_id));

        // 3. 按后端筛选：同一跨端提交同样显示，且保留管理端标记！
        let be_page = load_page(
            &r.0,
            &ends,
            &HistoryQuery { end_id: Some(be_id.clone()), ..Default::default() },
        )
        .unwrap();
        let be_cross = be_page.items.iter().find(|c| c.hash == cross_hash).expect("cross commit in backend");
        assert!(be_cross.cross_end);
        assert!(be_cross.ends.contains(&admin_id));

        // 4. 仅跨端筛选
        let cross_only = load_page(
            &r.0,
            &ends,
            &HistoryQuery { end_id: Some(FILTER_CROSS.into()), ..Default::default() },
        )
        .unwrap();
        assert!(cross_only.items.iter().all(|c| c.cross_end));
        assert!(cross_only.items.iter().any(|c| c.hash == cross_hash));

        // 5. 仅仓库公共筛选（只改 README.md）
        let root_only = load_page(
            &r.0,
            &ends,
            &HistoryQuery { end_id: Some(FILTER_ROOT.into()), ..Default::default() },
        )
        .unwrap();
        assert_eq!(root_only.items.len(), 1);
        assert!(root_only.items[0].subject.contains("根目录说明"));
    }

    #[test]
    fn longest_prefix_avoids_false_cross_end_for_nested_mapping() {
        let ends = vec![
            HistoryEnd { id: "code".into(), name: "通用代码".into(), paths: vec!["code".into()], role: "shared".into(), auto: false },
            HistoryEnd { id: "user".into(), name: "用户端".into(), paths: vec!["code/frontend-user".into()], role: "frontend_user".into(), auto: false },
        ];
        let (matched, _, cross, _, _) = attribute_commit(&ends, &["code/frontend-user/src/a.ts".into()]);
        assert_eq!(matched, vec!["user"]);
        assert!(!cross);
    }

    #[test]
    fn paginates_incrementally_across_pages() {
        let r = TempRepo::new();
        r.put("frontend/package.json", "{}");
        r.put("backend/go.mod", "module be\n");
        let base_ts = 1_760_000_000;
        for i in 0..25 {
            if i % 2 == 0 {
                r.put("frontend/a.txt", &format!("{i}"));
                r.commit(&format!("feat(fe): 第 {i} 次前端提交"), base_ts + i * 3600);
            } else {
                r.put("backend/b.txt", &format!("{i}"));
                r.commit(&format!("fix(be): 第 {i} 次后端提交"), base_ts + i * 3600);
            }
        }
        let ends = detect_ends(&r.0);
        let p1 = load_page(&r.0, &ends, &HistoryQuery { limit: Some(10), ..Default::default() }).unwrap();
        assert_eq!(p1.items.len(), 10);
        assert!(p1.has_more);
        assert_eq!(p1.next_cursor, Some(10));
        assert_eq!(p1.total_commits, Some(25));

        let p2 = load_page(&r.0, &ends, &HistoryQuery { cursor: 10, limit: Some(10), ..Default::default() }).unwrap();
        assert_eq!(p2.items.len(), 10);
        assert!(p2.has_more);
        assert_eq!(p2.next_cursor, Some(20));

        let p3 = load_page(&r.0, &ends, &HistoryQuery { cursor: 20, limit: Some(10), ..Default::default() }).unwrap();
        assert_eq!(p3.items.len(), 5);
        assert!(!p3.has_more);
        assert_eq!(p3.next_cursor, None);

        // 三页无重复且覆盖全部 25 条
        let mut seen: HashSet<String> = HashSet::new();
        for c in p1.items.into_iter().chain(p2.items).chain(p3.items) {
            assert!(seen.insert(c.hash));
        }
        assert_eq!(seen.len(), 25);

        // 后置过滤（only_important / query）在批次内提前满页时也必须正确返回 has_more 与下一页
        let q1 = load_page(
            &r.0,
            &ends,
            &HistoryQuery { query: Some("前端".into()), limit: Some(10), ..Default::default() },
        )
        .unwrap();
        assert_eq!(q1.items.len(), 10);
        assert!(q1.has_more, "仍有剩余前端提交，has_more 应为 true");
        let q2 = load_page(
            &r.0,
            &ends,
            &HistoryQuery { query: Some("前端".into()), cursor: q1.next_cursor.unwrap(), limit: Some(10), ..Default::default() },
        )
        .unwrap();
        assert_eq!(q2.items.len(), 3);
        assert!(!q2.has_more);
    }

    #[test]
    fn manual_mapping_validation_and_kb_evolution_doc_write() {
        let bad = normalize_ends(vec![HistoryEnd {
            id: "x".into(),
            name: "非法".into(),
            paths: vec!["../escape".into()],
            role: "other".into(),
            auto: false,
        }]);
        assert!(bad.is_err());

        let r = TempRepo::new();
        r.put("frontend/package.json", "{}");
        r.put("frontend/src/a.ts", "1");
        r.commit("feat(fe): v0.1.0 首个里程碑发布", 1_760_000_000);
        r.tag("v0.1.0");
        r.put("frontend/src/a.ts", "2");
        r.commit("fix(fe): 修复登录 token=secret123 泄露", 1_760_086_400);

        let ends = detect_ends(&r.0);
        let (md, count, title) = build_deterministic_evolution_md(
            "测试项目",
            &r.0,
            &ends,
            &HistorySummarySpec {
                rev: None,
                end_id: Some("frontend".into()),
                only_important: false,
                max_commits: Some(50),
                title: None,
            },
        )
        .unwrap();
        assert_eq!(count, 2);
        assert!(md.contains("v0.1.0"));
        assert!(!md.contains("secret123"), "敏感词应脱敏: {md}");

        let rel = knowledge::write_generated_doc(
            &r.0,
            None,
            "guides",
            "evolution-frontend",
            "guide",
            &title,
            &["项目历史".into(), "演进记录".into(), "前端".into()],
            &md,
            true,
        )
        .unwrap();
        assert_eq!(rel, "docs/guides/evolution-frontend.md");
        let entries = knowledge::list(&r.0);
        let written = entries.iter().find(|e| e.path == rel).expect("written doc in KB");
        assert_eq!(written.category, "guide");
        assert_eq!(written.policy, knowledge::POLICY_NORMAL);
        assert!(written.tags.contains(&"演进记录".to_string()));
    }

    #[test]
    fn empty_repo_returns_empty_page_without_error() {
        let r = TempRepo::new();
        let ends = detect_ends(&r.0);
        let page = load_page(&r.0, &ends, &HistoryQuery::default()).unwrap();
        assert!(page.items.is_empty());
        assert!(!page.has_more);
        assert_eq!(page.total_commits, Some(0));
    }

    #[test]
    fn classifies_milestones_merge_commits_and_filters_only_important() {
        let r = TempRepo::new();
        r.put("frontend/package.json", "{}");
        r.put("backend/go.mod", "module be\n");
        r.commit("chore: init repo", 1_760_000_000);

        // 普通提交
        r.put("frontend/a.ts", "1");
        r.commit("fix(fe): 修复按钮间距", 1_760_010_000);

        // 破坏性变更 -> milestone
        r.put("backend/api.go", "package be\n");
        r.commit("feat(api)!: 统一错误码协议", 1_760_020_000);

        // 特性分支合并（--no-ff）-> merge commit 既归端又标 milestone
        git::run(&r.0, &["checkout", "-qb", "feat/login"]).unwrap();
        r.put("frontend/login.ts", "export const login = () => {};");
        r.put("backend/auth.go", "package be\n");
        r.commit("feat(auth): 登录页与鉴权接口", 1_760_030_000);
        git::run(&r.0, &["checkout", "-q", "main"]).unwrap();
        let date = "1760040000 +0800";
        let merge_out = std::process::Command::new("git")
            .current_dir(&r.0)
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .args(["-c", "user.name=Dev", "-c", "user.email=dev@example.com", "merge", "--no-ff", "-m", "merge: 合并登录功能", "feat/login"])
            .output()
            .unwrap();
        assert!(merge_out.status.success());

        let ends = detect_ends(&r.0);
        let imp = load_page(
            &r.0,
            &ends,
            &HistoryQuery { only_important: true, ..Default::default() },
        )
        .unwrap();
        assert!(!imp.items.iter().any(|c| c.subject.contains("修复按钮间距")));
        assert!(imp.items.iter().all(|c| c.importance != "normal"));
        let merge_c = imp.items.iter().find(|c| c.subject.contains("合并登录功能")).expect("merge commit");
        assert_eq!(merge_c.importance, "milestone");
        assert!(merge_c.cross_end, "merge commit 应通过 --diff-merges=first-parent 识别跨端改动");
        assert!(imp.items.iter().any(|c| c.importance_reason.as_deref() == Some("破坏性变更")));

        // build_summary_prompt 产出完整中文摘要提示词
        let (prompt, cnt, title) = build_summary_prompt(
            "示例项目",
            &r.0,
            &ends,
            &HistorySummarySpec {
                rev: None,
                end_id: Some(FILTER_ALL.into()),
                only_important: true,
                max_commits: Some(50),
                title: None,
            },
        )
        .unwrap();
        assert_eq!(cnt, imp.items.len());
        assert!(title.contains("示例项目"));
        assert!(prompt.contains("合并登录功能"));
        assert!(prompt.contains("跨端"));
    }

    #[test]
    fn write_generated_doc_strips_fence_and_supports_non_overwrite_numbering() {
        let r = TempRepo::new();
        let raw = "```markdown\n---\ncategory: pitfall\n---\n# 演进记录\n\n- 第一条\n```";
        let p1 = knowledge::write_generated_doc(
            &r.0,
            None,
            "guides",
            "evolution-test",
            "guide",
            "演进记录",
            &["演进记录".into()],
            raw,
            false,
        )
        .unwrap();
        let p2 = knowledge::write_generated_doc(
            &r.0,
            None,
            "guides",
            "evolution-test",
            "guide",
            "演进记录",
            &["演进记录".into()],
            "正文无一级标题",
            false,
        )
        .unwrap();
        assert_eq!(p1, "docs/guides/evolution-test.md");
        assert_eq!(p2, "docs/guides/evolution-test-2.md");
        let t1 = std::fs::read_to_string(r.0.join(&p1)).unwrap();
        assert!(t1.contains("category: guide"));
        assert!(!t1.contains("```markdown"));
        assert!(!t1.contains("category: pitfall"));
        let t2 = std::fs::read_to_string(r.0.join(&p2)).unwrap();
        assert!(t2.contains("# 演进记录"));
        assert!(t2.contains("正文无一级标题"));
    }

    #[test]
    fn author_email_and_author_filtering_work_with_shortlog() {
        let r = TempRepo::new();
        r.put("frontend/package.json", "{}");
        r.put("backend/go.mod", "module be\n");
        r.commit_as("chore: init", 1_760_000_000, "Alice", "alice@team.dev");
        r.put("frontend/a.ts", "1");
        r.commit_as("feat(fe): 首页重构", 1_760_010_000, "Bob", "bob@team.dev");
        r.put("backend/b.go", "package be\n");
        r.commit_as("fix(be): 修复分页", 1_760_020_000, "Alice", "alice@team.dev");

        let ends = detect_ends(&r.0);
        let page = load_page(&r.0, &ends, &HistoryQuery::default()).unwrap();
        assert_eq!(page.authors.len(), 2);
        assert_eq!(page.authors[0].name, "Alice");
        assert_eq!(page.authors[0].email, "alice@team.dev");
        assert_eq!(page.authors[0].count, 2);
        assert_eq!(page.authors[1].name, "Bob");
        assert_eq!(page.authors[1].email, "bob@team.dev");
        assert_eq!(page.authors[1].count, 1);

        let bob_commit = page.items.iter().find(|c| c.author == "Bob").unwrap();
        assert_eq!(bob_commit.author_email, "bob@team.dev");

        // 精确按 Name <email> 筛选
        let only_bob = load_page(
            &r.0,
            &ends,
            &HistoryQuery { author: Some("Bob <bob@team.dev>".into()), ..Default::default() },
        )
        .unwrap();
        assert_eq!(only_bob.items.len(), 1);
        assert_eq!(only_bob.total_commits, Some(1));
        assert_eq!(only_bob.items[0].author_email, "bob@team.dev");
        // 即使按人筛选，首页仍返回全分支提交人列表方便切换
        assert_eq!(only_bob.authors.len(), 2);

        // 按邮箱关键词筛选
        let only_alice = load_page(
            &r.0,
            &ends,
            &HistoryQuery { author: Some("alice@team.dev".into()), ..Default::default() },
        )
        .unwrap();
        assert_eq!(only_alice.items.len(), 2);
        assert!(only_alice.items.iter().all(|c| c.author == "Alice"));
    }

    #[test]
    fn milestone_rules_and_importance_detail_explain_exact_basis() {
        let rules = milestone_rules();
        assert_eq!(rules.len(), 7);
        assert!(rules.iter().any(|r| r.label == "跨端重要特性" && r.condition.contains("feat") && r.condition.contains("2")));
        assert!(rules.iter().any(|r| r.label == "大型功能/重构" && r.condition.contains("10")));

        let r = TempRepo::new();
        r.put("frontend/package.json", "{}");
        r.put("backend/go.mod", "module be\n");
        r.commit("chore: init", 1_760_000_000);

        // 跨端重要特性
        r.put("frontend/x.ts", "1");
        r.put("backend/x.go", "package be\n");
        let cross_h = r.commit("feat(sync): 跨端同步状态", 1_760_010_000);

        // 大型功能/重构（单端 ≥10 文件）
        for i in 0..10 {
            r.put(&format!("frontend/f{i}.ts"), "export const v = 1;");
        }
        let large_h = r.commit("refactor(fe): 批量重构组件", 1_760_020_000);

        let ends = detect_ends(&r.0);
        let page = load_page(&r.0, &ends, &HistoryQuery::default()).unwrap();

        let cross = page.items.iter().find(|c| c.hash == cross_h).unwrap();
        assert_eq!(cross.importance_reason.as_deref(), Some("跨端重要特性"));
        let cd = cross.importance_detail.as_deref().unwrap();
        assert!(cd.contains("feat") && cd.contains("2 个端") && cd.contains("前端") && cd.contains("后端"), "detail={cd}");

        let large = page.items.iter().find(|c| c.hash == large_h).unwrap();
        assert_eq!(large.importance_reason.as_deref(), Some("大型功能/重构"));
        let ld = large.importance_detail.as_deref().unwrap();
        assert!(ld.contains("refactor") && ld.contains("10 个文件"), "detail={ld}");
    }
}
