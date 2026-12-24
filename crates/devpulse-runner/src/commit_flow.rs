//! 一键提交流程与双轨变更记录生成核心（UI 一键提交与 Git `pre-commit` 钩子共用同一引擎）。
//!
//! 职责：
//! - 收集工作区/暂存区改动文件清单与 diff 统计（兼容未跟踪目录展开、中文与空格路径、无 HEAD 初始仓库）；
//! - 敏感文件（`.env` / 私钥 / 凭据类）自动识别、默认排除与醒目告警；
//! - 基于项目端映射（`history::detect_ends`）、任务标题与 diff 摘要自动生成 Conventional Commits 提交信息；
//! - 自动识别琐碎提交（合并/变基/回滚、纯格式/空白改动、仅变更记录/锁文件/钩子文件）跳过防垃圾；
//! - 按端归档变更记录到 `.ai/changes/<end>/YYYY-MM.md`（或子项目 `<end>/.ai/changes/YYYY-MM.md`），
//!   项目无 `.ai`/`docs` 目录时自动按知识库骨架创建，随同一次提交入库；
//! - 通过环境变量、暂存区已含记录检测与内容指纹三层去重，确保一键提交与 `pre-commit` 钩子绝不重复落盘。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{git, history, project};

pub const ENV_CHANGELOG_WRITTEN: &str = "DEVPULSE_CHANGELOG_WRITTEN";
pub const ENV_ONE_CLICK_COMMIT: &str = "DEVPULSE_ONE_CLICK_COMMIT";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommitFileItem {
    pub path: String,
    /// `A` / `M` / `D` / `R` / `?`
    pub status: String,
    pub staged: bool,
    pub unstaged: bool,
    pub additions: i64,
    pub deletions: i64,
    pub binary: bool,
    pub sensitive: bool,
    pub sensitive_reason: Option<String>,
    pub end_id: Option<String>,
    pub end_name: Option<String>,
    /// 默认勾选状态：敏感文件默认 `false`，普通文件默认 `true`。
    pub selected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChangelogPlan {
    pub will_generate: bool,
    pub skip_reason: Option<String>,
    pub target_path: Option<String>,
    pub end_label: String,
    pub end_ids: Vec<String>,
    pub cross_end: bool,
    pub will_scaffold_kb: bool,
    pub preview_entry: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommitPreview {
    pub repo_path: String,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub files: Vec<CommitFileItem>,
    pub sensitive_files: Vec<CommitFileItem>,
    pub total_files: usize,
    pub selected_files: usize,
    pub total_additions: i64,
    pub total_deletions: i64,
    pub suggested_message: String,
    pub inferred_type: String,
    pub inferred_scopes: Vec<String>,
    pub changelog: ChangelogPlan,
    pub push_info: git::PushTargetInfo,
    pub in_progress_op: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExecuteCommitReq {
    pub message: String,
    #[serde(default)]
    pub selected_paths: Vec<String>,
    #[serde(default = "default_true")]
    pub generate_changelog: bool,
    #[serde(default)]
    pub allow_sensitive: bool,
    #[serde(default)]
    pub task_title: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
pub struct ExecuteCommitResult {
    pub commit_hash: String,
    pub short_hash: String,
    pub branch: Option<String>,
    pub message: String,
    pub committed_files: Vec<String>,
    pub excluded_sensitive: Vec<String>,
    pub changelog_path: Option<String>,
    pub changelog_skipped_reason: Option<String>,
    pub scaffolded_files: Vec<String>,
    pub kb_refreshed: bool,
    pub push_info: git::PushTargetInfo,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HookRunReport {
    /// `written` / `skipped` / `warn`
    pub action: String,
    pub reason: Option<String>,
    pub changelog_path: Option<String>,
    pub scaffolded_files: Vec<String>,
}

// ------------------------------------------------------------------ 敏感文件识别

/// 判断路径是否为敏感文件并返回中文告警原因（`.env.example` 等模板文件安全放行）。
pub fn sensitive_reason(path: &str) -> Option<&'static str> {
    let norm = path.trim().replace('\\', "/");
    let lower = norm.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);

    if matches!(
        name,
        ".env.example" | ".env.sample" | ".env.template" | ".env.dist" | "env.example" | "env.sample"
    ) {
        return None;
    }
    if name == ".env" || name.starts_with(".env.") || name.ends_with(".env") {
        return Some("环境变量文件（可能包含密钥或连接串）");
    }
    if [
        ".pem",
        ".key",
        ".p12",
        ".pfx",
        ".jks",
        ".keystore",
        ".kdbx",
        ".p8",
        ".mobileprovision",
    ]
    .iter()
    .any(|ext| name.ends_with(ext))
    {
        return Some("私钥或证书文件");
    }
    if matches!(name, "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa")
        || ((name.starts_with("id_rsa.") || name.starts_with("id_ed25519.") || name.starts_with("private_key"))
            && !name.ends_with(".pub"))
    {
        return Some("SSH / 非对称私钥文件");
    }
    if matches!(
        name,
        ".npmrc"
            | ".netrc"
            | ".pypirc"
            | "auth.json"
            | "credentials.json"
            | "secrets.json"
            | "secrets.yaml"
            | "secrets.yml"
            | "kubeconfig"
    ) || name.ends_with(".secret")
        || name.ends_with(".secrets")
        || (name.starts_with("service-account") && name.ends_with(".json"))
    {
        return Some("凭据或密钥配置文件");
    }
    // 配置文件名包含 secret / credential（排除源码与测试文件）
    let is_config_ext = [
        ".json",
        ".yaml",
        ".yml",
        ".toml",
        ".ini",
        ".conf",
        ".properties",
        ".cfg",
    ]
    .iter()
    .any(|ext| name.ends_with(ext));
    if is_config_ext
        && !name.contains("example")
        && !name.contains("sample")
        && !name.contains("template")
        && (name.contains("secret") || name.contains("credential"))
    {
        return Some("疑似包含密钥的配置数据文件");
    }
    if devpulse_core::capsule::is_sensitive_path(&norm) {
        return Some("敏感凭据或密钥文件");
    }
    None
}

// ------------------------------------------------------------------ 改动采集

#[derive(Debug, Clone)]
struct RawChange {
    path: String,
    status: String,
    staged: bool,
    unstaged: bool,
    additions: i64,
    deletions: i64,
    binary: bool,
}

fn parse_numstat_z(raw: &[u8]) -> HashMap<String, (i64, i64, bool)> {
    let mut map = HashMap::new();
    let mut toks = raw.split(|&b| b == 0);
    while let Some(tok_b) = toks.next() {
        if tok_b.is_empty() {
            continue;
        }
        let tok = String::from_utf8_lossy(tok_b);
        let segs: Vec<&str> = tok.splitn(3, '\t').collect();
        if segs.len() < 3 {
            continue;
        }
        let path = if segs[2].is_empty() {
            let _old = toks.next();
            match toks.next() {
                Some(new_b) => String::from_utf8_lossy(new_b).into_owned(),
                None => continue,
            }
        } else {
            segs[2].to_string()
        };
        let binary = segs[0] == "-";
        let adds = segs[0].parse::<i64>().unwrap_or(0);
        let dels = segs[1].parse::<i64>().unwrap_or(0);
        map.insert(path, (adds, dels, binary));
    }
    map
}

fn inspect_untracked_file(repo: &Path, rel: &str) -> (i64, bool) {
    let full = repo.join(rel);
    match std::fs::read(&full) {
        Ok(b) if b.contains(&0) => (0, true),
        Ok(b) => (String::from_utf8_lossy(&b).lines().count() as i64, false),
        Err(_) => (0, false),
    }
}

fn primary_status(x: char, y: char) -> String {
    if x == '?' && y == '?' {
        return "?".into();
    }
    if x == 'R' || y == 'R' {
        return "R".into();
    }
    if x == 'A' || y == 'A' {
        return "A".into();
    }
    if x == 'D' || y == 'D' {
        return "D".into();
    }
    "M".into()
}

/// 采集工作区全部未提交改动（含已暂存、未暂存与全部展开后的未跟踪文件）。
fn collect_working_changes(repo: &Path) -> Result<Vec<RawChange>, String> {
    let raw = git::run_bytes(
        repo,
        &["status", "--porcelain=v2", "-z", "--untracked-files=all"],
    )
    .map_err(|e| e.to_string())?;

    let has_head = git::head_commit(repo).is_some();
    let numstat = if has_head {
        git::run_bytes(
            repo,
            &["diff", "--no-ext-diff", "--relative", "--numstat", "-z", "-M", "HEAD", "--"],
        )
        .map(|b| parse_numstat_z(&b))
        .unwrap_or_default()
    } else {
        git::run_bytes(
            repo,
            &["diff", "--no-ext-diff", "--cached", "--numstat", "-z", "-M", "--"],
        )
        .map(|b| parse_numstat_z(&b))
        .unwrap_or_default()
    };

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut tokens = raw.split(|&b| b == 0).filter(|t| !t.is_empty());
    while let Some(tok_b) = tokens.next() {
        let line = String::from_utf8_lossy(tok_b);
        if let Some(rest) = line.strip_prefix("1 ") {
            let mut chars = rest.chars();
            let x = chars.next().unwrap_or('.');
            let y = chars.next().unwrap_or('.');
            let path = rest.splitn(8, ' ').nth(7).unwrap_or("").to_string();
            if path.is_empty() || !seen.insert(path.clone()) {
                continue;
            }
            let (adds, dels, bin) = numstat.get(&path).copied().unwrap_or_else(|| {
                if !has_head && x == 'A' {
                    let (a, b) = inspect_untracked_file(repo, &path);
                    (a, 0, b)
                } else {
                    (0, 0, false)
                }
            });
            out.push(RawChange {
                path,
                status: primary_status(x, y),
                staged: x != '.',
                unstaged: y != '.',
                additions: adds,
                deletions: dels,
                binary: bin,
            });
        } else if let Some(rest) = line.strip_prefix("2 ") {
            let mut chars = rest.chars();
            let x = chars.next().unwrap_or('.');
            let y = chars.next().unwrap_or('.');
            let path = rest.splitn(9, ' ').nth(8).unwrap_or("").to_string();
            let _orig = tokens.next();
            if path.is_empty() || !seen.insert(path.clone()) {
                continue;
            }
            let (adds, dels, bin) = numstat.get(&path).copied().unwrap_or((0, 0, false));
            out.push(RawChange {
                path,
                status: primary_status(x, y),
                staged: x != '.',
                unstaged: y != '.',
                additions: adds,
                deletions: dels,
                binary: bin,
            });
        } else if let Some(rest) = line.strip_prefix("u ") {
            let path = rest.splitn(10, ' ').nth(9).unwrap_or("").to_string();
            if path.is_empty() || !seen.insert(path.clone()) {
                continue;
            }
            let (adds, dels, bin) = numstat.get(&path).copied().unwrap_or((0, 0, false));
            out.push(RawChange {
                path,
                status: "U".into(),
                staged: false,
                unstaged: true,
                additions: adds,
                deletions: dels,
                binary: bin,
            });
        } else if let Some(path) = line.strip_prefix("? ") {
            let path = path.to_string();
            if path.is_empty() || !seen.insert(path.clone()) {
                continue;
            }
            let (adds, bin) = inspect_untracked_file(repo, &path);
            out.push(RawChange {
                path,
                status: "?".into(),
                staged: false,
                unstaged: true,
                additions: adds,
                deletions: 0,
                binary: bin,
            });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// 采集当前已暂存（`--cached`）的改动清单，供 `pre-commit` 钩子使用。
fn collect_staged_changes(repo: &Path) -> Result<Vec<RawChange>, String> {
    let names_raw = git::run_bytes(
        repo,
        &["diff", "--cached", "--no-ext-diff", "--relative", "--name-status", "-z", "-M", "--"],
    )
    .map_err(|e| e.to_string())?;
    let nums_raw = git::run_bytes(
        repo,
        &["diff", "--cached", "--no-ext-diff", "--relative", "--numstat", "-z", "-M", "--"],
    )
    .map_err(|e| e.to_string())?;
    let numstat = parse_numstat_z(&nums_raw);

    let mut out = Vec::new();
    let mut parts = names_raw.split(|&b| b == 0).filter(|s| !s.is_empty());
    while let Some(st_b) = parts.next() {
        let st = String::from_utf8_lossy(st_b);
        let code = st.chars().next().unwrap_or('M');
        let path = if matches!(code, 'R' | 'C') {
            let _old = parts.next();
            let Some(new_b) = parts.next() else { break };
            String::from_utf8_lossy(new_b).into_owned()
        } else {
            let Some(p_b) = parts.next() else { break };
            String::from_utf8_lossy(p_b).into_owned()
        };
        if path.is_empty() {
            continue;
        }
        let (adds, dels, bin) = numstat.get(&path).copied().unwrap_or((0, 0, false));
        out.push(RawChange {
            path,
            status: code.to_string(),
            staged: true,
            unstaged: false,
            additions: adds,
            deletions: dels,
            binary: bin,
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn detect_in_progress_op(repo: &Path) -> Option<String> {
    let git_dir_raw = git::run(repo, &["rev-parse", "--git-dir"]).ok()?;
    let git_dir = {
        let p = PathBuf::from(&git_dir_raw);
        if p.is_absolute() { p } else { repo.join(p) }
    };
    if git_dir.join("MERGE_HEAD").exists() {
        Some("merge".into())
    } else if git_dir.join("REBASE_HEAD").exists()
        || git_dir.join("rebase-merge").exists()
        || git_dir.join("rebase-apply").exists()
    {
        Some("rebase".into())
    } else if git_dir.join("CHERRY_PICK_HEAD").exists() {
        Some("cherry-pick".into())
    } else if git_dir.join("REVERT_HEAD").exists() {
        Some("revert".into())
    } else {
        None
    }
}

fn file_end_of<'a>(ends: &'a [history::HistoryEnd], path: &str) -> Option<&'a history::HistoryEnd> {
    let (matched, _, _, _, _) = history::attribute_commit(ends, &[path.to_string()]);
    let first = matched.first()?;
    ends.iter().find(|e| e.id == *first)
}

// ------------------------------------------------------------------ Conventional Commit 生成

fn compact_scope_id(end: &history::HistoryEnd) -> Option<String> {
    let id = end.id.trim().to_lowercase();
    if id.is_empty() || id == "main" || id == "root" {
        return None;
    }
    let clean = id
        .strip_prefix("devpulse-")
        .filter(|s| !s.is_empty())
        .unwrap_or(&id);
    Some(clean.to_string())
}

fn infer_scopes(ends: &[history::HistoryEnd], files: &[&CommitFileItem]) -> Vec<String> {
    let paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
    let (matched_ids, counts, _, _, _) = history::attribute_commit(ends, &paths);
    let mut ranked: Vec<(usize, String)> = matched_ids
        .into_iter()
        .filter_map(|id| {
            let end = ends.iter().find(|e| e.id == id)?;
            let scope = compact_scope_id(end)?;
            let cnt = counts.get(&id).copied().unwrap_or(0);
            Some((cnt, scope))
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut scopes = Vec::new();
    for (_, sc) in ranked {
        if !scopes.contains(&sc) {
            scopes.push(sc);
        }
        if scopes.len() >= 3 {
            break;
        }
    }
    if scopes.is_empty() {
        // 全是知识库/文档或单端项目时，从顶层目录推断简洁 scope
        if !files.is_empty() && files.iter().all(|f| is_doc_path(&f.path)) {
            return vec!["docs".into()];
        }
        if let Some(top) = files
            .iter()
            .filter_map(|f| f.path.split_once('/').map(|(d, _)| d))
            .next()
        {
            let same_top = files.iter().all(|f| f.path.starts_with(&format!("{top}/")));
            if same_top && !top.starts_with('.') && top.len() <= 24 {
                return vec![top.to_lowercase()];
            }
        }
    }
    scopes
}

fn is_doc_path(path: &str) -> bool {
    let low = path.to_ascii_lowercase();
    low.ends_with(".md")
        || low.starts_with("docs/")
        || low.starts_with(".ai/")
        || low.contains("/docs/")
        || low.contains("/.ai/")
}

fn is_test_path(path: &str) -> bool {
    let low = path.to_ascii_lowercase();
    low.contains("/tests/")
        || low.starts_with("tests/")
        || low.contains(".test.")
        || low.contains(".spec.")
        || low.ends_with("_test.rs")
        || low.ends_with("_test.go")
        || low.ends_with("_test.py")
}

fn is_style_path(path: &str) -> bool {
    let low = path.to_ascii_lowercase();
    low.ends_with(".css") || low.ends_with(".scss") || low.ends_with(".less") || low.ends_with(".sass")
}

fn is_config_or_chore_path(path: &str) -> bool {
    let low = path.to_ascii_lowercase();
    let name = low.rsplit('/').next().unwrap_or(&low);
    matches!(
        name,
        "cargo.toml"
            | "cargo.lock"
            | "package.json"
            | "pnpm-lock.yaml"
            | "package-lock.json"
            | "yarn.lock"
            | "tsconfig.json"
            | ".gitignore"
            | "dockerfile"
            | "docker-compose.yml"
    ) || low.starts_with(".github/")
        || low.starts_with(".githooks/")
}

fn infer_commit_type(task_title: Option<&str>, files: &[&CommitFileItem]) -> &'static str {
    if let Some(raw) = task_title.map(str::trim).filter(|s| !s.is_empty()) {
        let low = raw.to_lowercase();
        // 已带 conventional 前缀直接复用其类型
        for ty in ["fix", "feat", "refactor", "perf", "docs", "test", "style", "chore", "build", "ci"] {
            if low.starts_with(&format!("{ty}:")) || low.starts_with(&format!("{ty}(")) {
                return ty;
            }
        }
        if ["修复", "修正", "解决", "缺陷", "故障", "报错", "异常", "崩溃", "bug", "fix", "hotfix", "crash", "error"]
            .iter()
            .any(|k| low.contains(k))
        {
            return "fix";
        }
        if ["重构", "拆解", "整理", "refactor", "cleanup"].iter().any(|k| low.contains(k)) {
            return "refactor";
        }
        if ["性能", "提速", "加速", "降耗", "perf", "optimiz"].iter().any(|k| low.contains(k)) {
            return "perf";
        }
        if ["单测", "测试", "回归", "test"].iter().any(|k| low.contains(k)) && files.iter().all(|f| is_test_path(&f.path)) {
            return "test";
        }
        if ["文档", "说明", "手册", "readme", "docs"].iter().any(|k| low.contains(k))
            && files.iter().all(|f| is_doc_path(&f.path))
        {
            return "docs";
        }
        if ["样式", "主题", "配色", "排版", "style"].iter().any(|k| low.contains(k))
            && files.iter().all(|f| is_style_path(&f.path))
        {
            return "style";
        }
        if ["依赖", "构建", "发布", "配置", "chore", "ci", "bump"].iter().any(|k| low.contains(k))
            && files.iter().all(|f| is_config_or_chore_path(&f.path))
        {
            return "chore";
        }
    }

    if !files.is_empty() {
        if files.iter().all(|f| is_doc_path(&f.path)) {
            return "docs";
        }
        if files.iter().all(|f| is_test_path(&f.path)) {
            return "test";
        }
        if files.iter().all(|f| is_style_path(&f.path)) {
            return "style";
        }
        if files.iter().all(|f| is_config_or_chore_path(&f.path)) {
            return "chore";
        }
        if files.iter().any(|f| f.status == "A" || f.status == "?") {
            return "feat";
        }
    }
    "feat"
}

fn strip_conventional_prefix(title: &str) -> &str {
    let trimmed = title.trim();
    if let Some((head, rest)) = trimmed.split_once(':') {
        let h = head.trim();
        let ty = h.split('(').next().unwrap_or(h).trim_end_matches('!');
        if matches!(
            ty,
            "feat" | "fix" | "docs" | "refactor" | "test" | "chore" | "perf" | "build" | "ci" | "style" | "revert"
        ) {
            return rest.trim();
        }
    }
    trimmed
}

fn truncate_chars(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

/// 基于任务标题、改动文件列表与端映射生成 Conventional Commits 提交信息。
pub fn suggest_commit_message(
    ends: &[history::HistoryEnd],
    files: &[&CommitFileItem],
    task_title: Option<&str>,
) -> (String, String, Vec<String>) {
    let ty = infer_commit_type(task_title, files);
    let scopes = infer_scopes(ends, files);
    let adds: i64 = files.iter().map(|f| f.additions).sum();
    let dels: i64 = files.iter().map(|f| f.deletions).sum();

    let summary = if let Some(raw) = task_title.map(str::trim).filter(|s| !s.is_empty()) {
        let safe = project::safe_title(raw);
        let clean = strip_conventional_prefix(&safe)
            .lines()
            .next()
            .unwrap_or("")
            .trim();
        if clean.is_empty() {
            summarize_files(files, adds, dels)
        } else {
            truncate_chars(clean, 64)
        }
    } else {
        summarize_files(files, adds, dels)
    };

    let msg = if scopes.is_empty() {
        format!("{ty}: {summary}")
    } else {
        format!("{ty}({}): {summary}", scopes.join(","))
    };
    (msg, ty.to_string(), scopes)
}

fn summarize_files(files: &[&CommitFileItem], adds: i64, dels: i64) -> String {
    if files.is_empty() {
        return "更新工作区改动".into();
    }
    let stems: Vec<String> = files
        .iter()
        .take(2)
        .map(|f| {
            let name = f.path.rsplit('/').next().unwrap_or(&f.path);
            name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name).to_string()
        })
        .collect();
    let verb = if files.iter().all(|f| f.status == "A" || f.status == "?") {
        "新增"
    } else if files.iter().all(|f| f.status == "D") {
        "移除"
    } else {
        "更新"
    };
    let head = if files.len() == 1 {
        format!("{verb} {}", stems[0])
    } else if files.len() == 2 {
        format!("{verb} {} 与 {}", stems[0], stems[1])
    } else {
        format!("{verb} {} 等 {} 个文件", stems[0], files.len())
    };
    if adds > 0 || dels > 0 {
        format!("{head}（+{adds}/-{dels}）")
    } else {
        head
    }
}

// ------------------------------------------------------------------ 琐碎提交识别与变更记录落盘

/// 判断文件是否属于变更记录、钩子或锁文件（仅含这类文件时跳过生成变更记录）。
pub fn is_record_or_meta_file(path: &str) -> bool {
    let low = path.trim().replace('\\', "/").to_ascii_lowercase();
    let name = low.rsplit('/').next().unwrap_or(&low);
    if is_changelog_archive_path(&low) {
        return true;
    }
    if low.starts_with(".githooks/") || low.contains("/.githooks/") {
        return true;
    }
    matches!(
        name,
        "changelog.md"
            | "cargo.lock"
            | "pnpm-lock.yaml"
            | "package-lock.json"
            | "yarn.lock"
            | "bun.lockb"
            | "poetry.lock"
            | "go.sum"
            | "composer.lock"
            | "gemfile.lock"
    )
}

pub fn is_changelog_archive_path(path: &str) -> bool {
    let low = path.trim().replace('\\', "/").to_ascii_lowercase();
    low.starts_with(".ai/changes/")
        || low.contains("/.ai/changes/")
        || low.starts_with("docs/changes/")
        || low.contains("/docs/changes/")
}

fn is_whitespace_only_diff(repo: &Path, files: &[&CommitFileItem], staged_only: bool) -> bool {
    if files.is_empty() {
        return false;
    }
    // 有新增、删除、未跟踪或二进制文件时不是纯格式改动
    if files
        .iter()
        .any(|f| f.binary || matches!(f.status.as_str(), "A" | "D" | "?" | "R"))
    {
        return false;
    }
    if !staged_only && git::head_commit(repo).is_none() {
        return false;
    }
    let mut args = vec!["diff", "--no-ext-diff", "-w", "-b", "--ignore-blank-lines", "--name-only"];
    if staged_only {
        args.push("--cached");
    } else {
        args.push("HEAD");
    }
    args.push("--");
    for f in files {
        args.push(&f.path);
    }
    match git::run(repo, &args) {
        Ok(out) => out.trim().is_empty(),
        Err(_) => false,
    }
}

fn detect_trivial_reason(
    repo: &Path,
    files: &[&CommitFileItem],
    commit_message: Option<&str>,
    staged_only: bool,
) -> Option<String> {
    if let Some(op) = detect_in_progress_op(repo) {
        return Some(format!("当前处于 {op} 合并/变基流程，自动跳过变更记录"));
    }
    if let Some(msg) = commit_message.map(str::trim) {
        let low = msg.to_ascii_lowercase();
        if low.starts_with("merge ")
            || low.starts_with("revert ")
            || low.starts_with("fixup!")
            || low.starts_with("squash!")
            || low.starts_with("amend!")
        {
            return Some("合并/回滚/修补提交，自动跳过变更记录".into());
        }
        if low.starts_with("style:") || low.starts_with("style(") {
            return Some("纯格式/样式提交（style），自动跳过变更记录".into());
        }
    }
    if files.is_empty() {
        return Some("无业务代码改动，跳过变更记录".into());
    }
    if files.iter().all(|f| is_record_or_meta_file(&f.path)) {
        return Some("仅包含变更记录/锁文件/钩子文件，自动跳过防重复".into());
    }
    if is_whitespace_only_diff(repo, files, staged_only) {
        return Some("仅含空白或纯格式调整，自动跳过变更记录".into());
    }
    None
}

fn now_ymd_hm() -> (String, String, String) {
    let ms = devpulse_core::ids::now_ms();
    // 统一采用 UTC+8（与中文团队本地日期保持一致；如系统时间偏移较小亦稳定可读）
    let secs = ms / 1000 + 8 * 3600;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let (y, m, d) = civil_from_days(days);
    (
        format!("{y:04}-{m:02}"),
        format!("{y:04}-{m:02}-{d:02}"),
        format!("{y:04}-{m:02}-{d:02} {hour:02}:{min:02}"),
    )
}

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

fn compute_change_fingerprint(
    branch: Option<&str>,
    head: Option<&str>,
    ymd: &str,
    files: &[&CommitFileItem],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(branch.unwrap_or("detached").as_bytes());
    hasher.update(b"\n");
    hasher.update(head.unwrap_or("unborn").as_bytes());
    hasher.update(b"\n");
    hasher.update(ymd.as_bytes());
    hasher.update(b"\n");
    let mut sorted: Vec<&&CommitFileItem> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    for f in sorted {
        hasher.update(f.path.as_bytes());
        hasher.update(b"|");
        hasher.update(f.status.as_bytes());
        hasher.update(b"|");
        hasher.update(f.additions.to_string().as_bytes());
        hasher.update(b"|");
        hasher.update(f.deletions.to_string().as_bytes());
        hasher.update(b"\n");
    }
    let hex_str = hex::encode(hasher.finalize());
    hex_str.chars().take(16).collect()
}

/// 根据命中端解析变更记录归档路径（按端归档到 `.ai/changes/.../YYYY-MM.md`）。
fn resolve_archive_target(
    repo: &Path,
    ends: &[history::HistoryEnd],
    files: &[&CommitFileItem],
    ym: &str,
) -> (String, String, Vec<String>, bool, Vec<String>) {
    let paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
    let (matched_ids, _, cross_end, _, _) = history::attribute_commit(ends, &paths);
    let mut tags = vec!["变更流水".to_string(), "演进记录".to_string()];

    if cross_end {
        let names: Vec<String> = matched_ids
            .iter()
            .filter_map(|id| ends.iter().find(|e| e.id == *id).map(|e| e.name.clone()))
            .collect();
        tags.push("跨端".into());
        for n in &names {
            if !tags.contains(n) {
                tags.push(n.clone());
            }
        }
        let label = format!("跨端（{}）", names.join("、"));
        return (
            format!(".ai/changes/cross-end/{ym}.md"),
            label,
            matched_ids,
            true,
            tags,
        );
    }

    if let Some(eid) = matched_ids.first()
        && let Some(end) = ends.iter().find(|e| e.id == *eid)
    {
        if !tags.contains(&end.name) {
            tags.push(end.name.clone());
        }
        // 若该端自身已有 `<end_path>/.ai/` 目录，优先就近归档到 `<end_path>/.ai/changes/YYYY-MM.md`
        for p in &end.paths {
            let norm = p.trim().trim_matches('/');
            if !norm.is_empty() && norm != "." && repo.join(norm).join(".ai").is_dir() {
                return (
                    format!("{norm}/.ai/changes/{ym}.md"),
                    end.name.clone(),
                    matched_ids,
                    false,
                    tags,
                );
            }
        }
        let bucket = if end.id.trim().is_empty() { "main" } else { end.id.trim() };
        return (
            format!(".ai/changes/{bucket}/{ym}.md"),
            end.name.clone(),
            matched_ids,
            false,
            tags,
        );
    }

    tags.push("仓库根".into());
    (
        format!(".ai/changes/root/{ym}.md"),
        "仓库根 / 公共".into(),
        vec![],
        false,
        tags,
    )
}

fn format_changelog_entry(
    timestamp: &str,
    subject: &str,
    end_label: &str,
    task_title: Option<&str>,
    branch: Option<&str>,
    files: &[&CommitFileItem],
    fingerprint: &str,
) -> String {
    let adds: i64 = files.iter().map(|f| f.additions).sum();
    let dels: i64 = files.iter().map(|f| f.deletions).sum();
    let clean_subject = project::safe_title(subject.lines().next().unwrap_or("代码变更").trim());
    let mut lines = Vec::new();
    lines.push(format!("## {timestamp} · {clean_subject}"));
    lines.push(String::new());
    lines.push(format!("- **归属端**：{end_label}"));
    if let Some(t) = task_title.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("- **关联任务**：{}", project::safe_title(t)));
    }
    if let Some(b) = branch.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("- **分支**：`{b}`"));
    }
    lines.push(format!(
        "- **变更统计**：{} 个文件（+{adds} / -{dels}）",
        files.len()
    ));
    let sample: Vec<String> = files
        .iter()
        .take(8)
        .map(|f| format!("`{}` ({})", f.path, if f.status == "?" { "A" } else { &f.status }))
        .collect();
    if !sample.is_empty() {
        let more = if files.len() > 8 {
            format!(" 等共 {} 个文件", files.len())
        } else {
            String::new()
        };
        lines.push(format!("- **主要文件**：{}{more}", sample.join("、")));
    }
    lines.push(format!("<!-- devpulse-change-fp: {fingerprint} -->"));
    lines.push(String::new());
    lines.join("\n")
}

fn build_monthly_doc_header(end_label: &str, ym: &str, tags: &[String]) -> String {
    let tag_list = tags
        .iter()
        .map(|t| format!("\"{}\"", t.replace('"', "")))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "---\ncategory: guide\npolicy: demoted\ntags: [{tag_list}]\n---\n\n# {end_label} 变更流水（{ym}）\n\n> 由 DevPulse 提交引擎按端自动归档，随代码同一次提交入库并自动进入知识库索引（变更流水层级，不挤占派活规则预算）。\n\n"
    )
}

fn plan_changelog(
    repo: &Path,
    ends: &[history::HistoryEnd],
    files: &[&CommitFileItem],
    subject: &str,
    task_title: Option<&str>,
    branch: Option<&str>,
    staged_only: bool,
) -> (ChangelogPlan, String, String, Vec<String>) {
    let (ym, ymd, ts) = now_ymd_hm();
    let business_files: Vec<&CommitFileItem> = files
        .iter()
        .copied()
        .filter(|f| !f.sensitive && !is_changelog_archive_path(&f.path))
        .collect();

    if let Some(reason) = detect_trivial_reason(repo, &business_files, Some(subject), staged_only) {
        return (
            ChangelogPlan {
                will_generate: false,
                skip_reason: Some(reason),
                target_path: None,
                end_label: "—".into(),
                end_ids: vec![],
                cross_end: false,
                will_scaffold_kb: false,
                preview_entry: None,
            },
            String::new(),
            ym,
            vec![],
        );
    }

    let (target_path, end_label, end_ids, cross_end, tags) =
        resolve_archive_target(repo, ends, &business_files, &ym);
    let head = git::head_commit(repo);
    let fp = compute_change_fingerprint(branch, head.as_deref(), &ymd, &business_files);
    let entry = format_changelog_entry(&ts, subject, &end_label, task_title, branch, &business_files, &fp);
    let ds = project::docs_state(repo);
    let will_scaffold_kb = !ds.has_kb_dirs;

    (
        ChangelogPlan {
            will_generate: true,
            skip_reason: None,
            target_path: Some(target_path),
            end_label,
            end_ids,
            cross_end,
            will_scaffold_kb,
            preview_entry: Some(entry),
        },
        fp,
        ym,
        tags,
    )
}

struct WrittenChangelog {
    changelog_path: Option<String>,
    skipped_reason: Option<String>,
    scaffolded_files: Vec<String>,
    /// 写入前目标文件的原始内容（`None` 表示新建，供提交失败时回滚）。
    prev_content: Option<String>,
}

/// 统一落盘变更记录（一键提交与 `pre-commit` 钩子共用此函数）。
fn write_changelog_record(
    repo: &Path,
    project_name: &str,
    ends: &[history::HistoryEnd],
    files: &[&CommitFileItem],
    subject: &str,
    task_title: Option<&str>,
    branch: Option<&str>,
    staged_only: bool,
) -> Result<WrittenChangelog, String> {
    let (plan, fp, ym, tags) = plan_changelog(repo, ends, files, subject, task_title, branch, staged_only);
    if !plan.will_generate {
        return Ok(WrittenChangelog {
            changelog_path: None,
            skipped_reason: plan.skip_reason,
            scaffolded_files: vec![],
            prev_content: None,
        });
    }
    let Some(target_rel) = plan.target_path else {
        return Ok(WrittenChangelog {
            changelog_path: None,
            skipped_reason: Some("未确定变更记录落盘路径".into()),
            scaffolded_files: vec![],
            prev_content: None,
        });
    };
    let Some(entry_md) = plan.preview_entry else {
        return Ok(WrittenChangelog {
            changelog_path: None,
            skipped_reason: Some("变更记录内容为空".into()),
            scaffolded_files: vec![],
            prev_content: None,
        });
    };

    // 校验目标路径不出仓库边界
    if target_rel.starts_with('/') || target_rel.split('/').any(|s| s == ".." || s.is_empty()) {
        return Err(format!("非法的变更记录落盘路径：{target_rel}"));
    }

    let mut scaffolded_files = Vec::new();
    if plan.will_scaffold_kb {
        scaffolded_files = project::scaffold_docs(repo, project_name)
            .map_err(|e| format!("初始化知识库骨架失败：{e}"))?;
    }

    let full_path = repo.join(&target_rel);
    if let Some(parent) = full_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建变更记录目录失败：{e}"))?;
    }
    let repo_canon = repo.canonicalize().map_err(|e| format!("校验仓库根目录失败：{e}"))?;
    let parent_canon = full_path
        .parent()
        .unwrap_or(repo)
        .canonicalize()
        .map_err(|e| format!("校验变更记录目录失败：{e}"))?;
    if !parent_canon.starts_with(&repo_canon) {
        return Err("变更记录目录越出仓库边界".into());
    }

    let marker = format!("<!-- devpulse-change-fp: {fp} -->");
    let prev_content = if full_path.exists() {
        let existing = std::fs::read_to_string(&full_path)
            .map_err(|e| format!("读取已有变更记录失败：{e}"))?;
        if existing.contains(&marker) {
            return Ok(WrittenChangelog {
                changelog_path: None,
                skipped_reason: Some("变更记录已存在（指纹命中），跳过重复写入".into()),
                scaffolded_files,
                prev_content: None,
            });
        }
        Some(existing)
    } else {
        None
    };

    let next_content = match &prev_content {
        Some(existing) => {
            let trimmed = existing.trim_end();
            format!("{trimmed}\n\n{entry_md}")
        }
        None => {
            let header = build_monthly_doc_header(&plan.end_label, &ym, &tags);
            format!("{header}{entry_md}")
        }
    };
    std::fs::write(&full_path, next_content.as_bytes())
        .map_err(|e| format!("写入变更记录失败：{e}"))?;

    Ok(WrittenChangelog {
        changelog_path: Some(target_rel),
        skipped_reason: None,
        scaffolded_files,
        prev_content,
    })
}

// ------------------------------------------------------------------ 一键提交 API（预览 & 执行）

fn enrich_changes(
    ends: &[history::HistoryEnd],
    raw: Vec<RawChange>,
    selected_override: Option<&[String]>,
) -> Vec<CommitFileItem> {
    let selected_set: Option<HashSet<&str>> =
        selected_override.map(|list| list.iter().map(String::as_str).collect());
    raw.into_iter()
        .map(|r| {
            let s_reason = sensitive_reason(&r.path);
            let sensitive = s_reason.is_some();
            let end = file_end_of(ends, &r.path);
            let selected = match &selected_set {
                Some(set) => set.contains(r.path.as_str()),
                None => !sensitive,
            };
            CommitFileItem {
                path: r.path,
                status: r.status,
                staged: r.staged,
                unstaged: r.unstaged,
                additions: r.additions,
                deletions: r.deletions,
                binary: r.binary,
                sensitive,
                sensitive_reason: s_reason.map(str::to_string),
                end_id: end.map(|e| e.id.clone()),
                end_name: end.map(|e| e.name.clone()),
                selected,
            }
        })
        .collect()
}

/// 一键提交前预览：改动清单、diff 统计、敏感文件告警、自动生成的 commit message、变更记录落盘预览与推送目标信息。
pub fn prepare_commit(
    repo: &Path,
    _project_name: &str,
    task_title: Option<&str>,
    custom_ends: Option<&[history::HistoryEnd]>,
    selected_paths: Option<&[String]>,
) -> Result<CommitPreview, String> {
    if !git::is_repo(repo) {
        return Err("目标目录不是有效的 Git 仓库".into());
    }
    let ends: Vec<history::HistoryEnd> = match custom_ends {
        Some(list) if !list.is_empty() => list.to_vec(),
        _ => history::detect_ends(repo),
    };
    let raw = collect_working_changes(repo)?;
    let files = enrich_changes(&ends, raw, selected_paths);
    let sensitive_files: Vec<CommitFileItem> = files.iter().filter(|f| f.sensitive).cloned().collect();
    let active_refs: Vec<&CommitFileItem> = files.iter().filter(|f| f.selected).collect();
    let total_additions: i64 = active_refs.iter().map(|f| f.additions).sum();
    let total_deletions: i64 = active_refs.iter().map(|f| f.deletions).sum();

    let (suggested_message, inferred_type, inferred_scopes) =
        suggest_commit_message(&ends, &active_refs, task_title);
    let branch = git::current_branch(repo);
    let (changelog, _, _, _) = plan_changelog(
        repo,
        &ends,
        &active_refs,
        &suggested_message,
        task_title,
        branch.as_deref(),
        false,
    );
    let push_info = git::push_target_info(repo, None).map_err(|e| e.to_string())?;
    let in_progress_op = detect_in_progress_op(repo);

    Ok(CommitPreview {
        repo_path: repo.to_string_lossy().into_owned(),
        branch,
        head: git::head_commit(repo),
        total_files: files.len(),
        selected_files: active_refs.len(),
        total_additions,
        total_deletions,
        files,
        sensitive_files,
        suggested_message,
        inferred_type,
        inferred_scopes,
        changelog,
        push_info,
        in_progress_op,
    })
}

fn stage_paths(repo: &Path, paths: &[String]) -> Result<(), String> {
    for chunk in paths.chunks(80) {
        let mut args = vec!["--literal-pathspecs", "add", "--"];
        args.extend(chunk.iter().map(String::as_str));
        git::run(repo, &args).map_err(|e| format!("暂存改动失败：{e}"))?;
    }
    Ok(())
}

fn unstage_paths(repo: &Path, paths: &[String]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let has_head = git::head_commit(repo).is_some();
    for chunk in paths.chunks(80) {
        let mut args = if has_head {
            vec!["--literal-pathspecs", "reset", "-q", "HEAD", "--"]
        } else {
            vec!["--literal-pathspecs", "rm", "--cached", "-q", "--"]
        };
        args.extend(chunk.iter().map(String::as_str));
        git::run(repo, &args).map_err(|e| format!("移出未勾选的暂存文件失败：{e}"))?;
    }
    Ok(())
}

/// 执行一键提交（不含推送）：
/// 1. 按勾选清单过滤并强制排除未授权的敏感文件（同时取消暂存区中未勾选/敏感文件，确保绝不误入库）；
/// 2. 如需生成变更记录，调用共享落盘逻辑写入 `.ai/changes/...`（无知识库目录时自动创建骨架）；
/// 3. 精准暂存勾选文件 + 变更记录 + 新建骨架，并带 `DEVPULSE_ONE_CLICK_COMMIT=1` / `DEVPULSE_CHANGELOG_WRITTEN=1` 执行 `git commit`；
/// 4. 若提交失败，自动还原本次新写/追加的变更记录，避免残留半成品；
/// 5. 返回提交结果与最新推送目标信息，由用户独立触发推送。
pub fn execute_commit(
    repo: &Path,
    project_name: &str,
    custom_ends: Option<&[history::HistoryEnd]>,
    req: ExecuteCommitReq,
) -> Result<ExecuteCommitResult, String> {
    if !git::is_repo(repo) {
        return Err("目标目录不是有效的 Git 仓库".into());
    }
    let message = req.message.trim().to_string();
    if message.is_empty() {
        return Err("提交信息不能为空".into());
    }
    let ends: Vec<history::HistoryEnd> = match custom_ends {
        Some(list) if !list.is_empty() => list.to_vec(),
        _ => history::detect_ends(repo),
    };
    let raw = collect_working_changes(repo)?;
    if raw.is_empty() {
        return Err("当前工作区没有可提交的改动".into());
    }
    let all_items = enrich_changes(&ends, raw, None);
    let wanted: HashSet<String> = if req.selected_paths.is_empty() {
        all_items
            .iter()
            .filter(|f| !f.sensitive)
            .map(|f| f.path.clone())
            .collect()
    } else {
        req.selected_paths.iter().cloned().collect()
    };

    let mut excluded_sensitive = Vec::new();
    let mut selected_items: Vec<&CommitFileItem> = Vec::new();
    for item in &all_items {
        if item.sensitive && (!req.allow_sensitive || !wanted.contains(&item.path)) {
            excluded_sensitive.push(item.path.clone());
            continue;
        }
        if wanted.contains(&item.path) {
            selected_items.push(item);
        }
    }

    if selected_items.is_empty() {
        return Err(if !excluded_sensitive.is_empty() {
            format!(
                "已自动排除 {} 个敏感文件（{}），当前没有其余可提交改动",
                excluded_sensitive.len(),
                excluded_sensitive.join("、")
            )
        } else {
            "请至少勾选一个要提交的改动文件".into()
        });
    }

    let branch = git::current_branch(repo);
    let written = if req.generate_changelog {
        write_changelog_record(
            repo,
            project_name,
            &ends,
            &selected_items,
            &message,
            req.task_title.as_deref(),
            branch.as_deref(),
            false,
        )?
    } else {
        WrittenChangelog {
            changelog_path: None,
            skipped_reason: Some("用户已取消生成变更记录".into()),
            scaffolded_files: vec![],
            prev_content: None,
        }
    };

    let mut commit_paths: Vec<String> = selected_items.iter().map(|i| i.path.clone()).collect();
    for p in &written.scaffolded_files {
        if !commit_paths.contains(p) {
            commit_paths.push(p.clone());
        }
    }
    if let Some(ref cp) = written.changelog_path
        && !commit_paths.contains(cp)
    {
        commit_paths.push(cp.clone());
    }
    let commit_set: HashSet<&str> = commit_paths.iter().map(String::as_str).collect();

    // 若暂存区此前已加入未勾选或被排除的敏感文件，先将其移出暂存区（不动工作区文件）
    let to_unstage: Vec<String> = all_items
        .iter()
        .filter(|i| i.staged && !commit_set.contains(i.path.as_str()))
        .map(|i| i.path.clone())
        .collect();
    if let Err(e) = unstage_paths(repo, &to_unstage) {
        rollback_written_changelog(repo, &written);
        return Err(e);
    }
    if let Err(e) = stage_paths(repo, &commit_paths) {
        rollback_written_changelog(repo, &written);
        return Err(e);
    }

    let mut envs = vec![(ENV_ONE_CLICK_COMMIT, "1")];
    if written.changelog_path.is_some() {
        envs.push((ENV_CHANGELOG_WRITTEN, "1"));
    }

    if let Err(e) = git::run_with_env(repo, &["commit", "-m", &message], &envs) {
        rollback_written_changelog(repo, &written);
        // 把刚才新加入暂存区的变更记录与新建骨架也移出暂存区
        let mut revert_stage = written.scaffolded_files.clone();
        if let Some(ref cp) = written.changelog_path {
            revert_stage.push(cp.clone());
        }
        let _ = unstage_paths(repo, &revert_stage);
        return Err(format!("Git 提交失败：{e}"));
    }

    let commit_hash = git::head_commit(repo).unwrap_or_default();
    let short_hash: String = commit_hash.chars().take(8).collect();
    let push_info = git::push_target_info(repo, None).map_err(|e| e.to_string())?;
    let kb_refreshed = written.changelog_path.is_some() || !written.scaffolded_files.is_empty();

    Ok(ExecuteCommitResult {
        commit_hash,
        short_hash,
        branch: git::current_branch(repo),
        message,
        committed_files: commit_paths,
        excluded_sensitive,
        changelog_path: written.changelog_path,
        changelog_skipped_reason: written.skipped_reason,
        scaffolded_files: written.scaffolded_files,
        kb_refreshed,
        push_info,
    })
}

fn rollback_written_changelog(repo: &Path, written: &WrittenChangelog) {
    if let Some(ref rel) = written.changelog_path {
        let full = repo.join(rel);
        match &written.prev_content {
            Some(prev) => {
                let _ = std::fs::write(&full, prev.as_bytes());
            }
            None => {
                let _ = std::fs::remove_file(&full);
            }
        }
    }
    for rel in &written.scaffolded_files {
        let _ = std::fs::remove_file(repo.join(rel));
    }
}

// ------------------------------------------------------------------ Git pre-commit 钩子统一执行入口

/// 任意入口（CLI / IDE / Fork / Sourcetree / Agent）提交时由 `.githooks/pre-commit` 调用的共享逻辑。
///
/// 铁律：
/// - 与一键提交共用 [`write_changelog_record`] 与琐碎提交/指纹去重逻辑；
/// - 一键提交已设置环境变量或暂存区已含 `.ai/changes/` 记录时自动跳过避免重复；
/// - 任何异常均降级为 `action = "warn"` 并返回，绝不阻断用户的 `git commit`。
pub fn run_pre_commit_hook(repo: &Path) -> HookRunReport {
    match run_pre_commit_hook_inner(repo) {
        Ok(rep) => rep,
        Err(e) => HookRunReport {
            action: "warn".into(),
            reason: Some(format!("自动生成变更记录失败（已跳过，不阻断提交）：{e}")),
            changelog_path: None,
            scaffolded_files: vec![],
        },
    }
}

fn run_pre_commit_hook_inner(repo: &Path) -> Result<HookRunReport, String> {
    if std::env::var(ENV_CHANGELOG_WRITTEN).ok().as_deref() == Some("1")
        || std::env::var(ENV_ONE_CLICK_COMMIT).ok().as_deref() == Some("1")
    {
        return Ok(HookRunReport {
            action: "skipped".into(),
            reason: Some("一键提交已处理变更记录，钩子自动跳过".into()),
            changelog_path: None,
            scaffolded_files: vec![],
        });
    }

    let root = git::toplevel(repo).unwrap_or_else(|_| repo.to_path_buf());
    if !git::is_repo(&root) {
        return Ok(HookRunReport {
            action: "skipped".into(),
            reason: Some("当前目录不是 Git 仓库".into()),
            changelog_path: None,
            scaffolded_files: vec![],
        });
    }

    // 检查仓库本地开关（devpulse.hookEnabled=false 时跳过）
    if let Ok(val) = git::run(&root, &["config", "--local", "--get", "devpulse.hookEnabled"])
        && val.trim().eq_ignore_ascii_case("false")
    {
        return Ok(HookRunReport {
            action: "skipped".into(),
            reason: Some("当前仓库已关闭 DevPulse 提交记录钩子".into()),
            changelog_path: None,
            scaffolded_files: vec![],
        });
    }

    if let Some(op) = detect_in_progress_op(&root) {
        return Ok(HookRunReport {
            action: "skipped".into(),
            reason: Some(format!("当前处于 {op} 流程，自动跳过变更记录")),
            changelog_path: None,
            scaffolded_files: vec![],
        });
    }

    let raw = collect_staged_changes(&root)?;
    if raw.is_empty() {
        return Ok(HookRunReport {
            action: "skipped".into(),
            reason: Some("暂存区无改动".into()),
            changelog_path: None,
            scaffolded_files: vec![],
        });
    }

    // 暂存区已包含 .ai/changes/ 记录（例如一键提交或人工已写入），跳过防重复
    if raw.iter().any(|r| is_changelog_archive_path(&r.path)) {
        return Ok(HookRunReport {
            action: "skipped".into(),
            reason: Some("暂存区已包含变更记录，跳过重复生成".into()),
            changelog_path: None,
            scaffolded_files: vec![],
        });
    }

    let ends = history::detect_ends(&root);
    let items = enrich_changes(&ends, raw, None);
    let non_sensitive: Vec<&CommitFileItem> = items.iter().filter(|f| !f.sensitive).collect();
    if non_sensitive.is_empty() {
        return Ok(HookRunReport {
            action: "skipped".into(),
            reason: Some("暂存区仅含敏感文件，未写入变更记录".into()),
            changelog_path: None,
            scaffolded_files: vec![],
        });
    }

    let (subject, _, _) = suggest_commit_message(&ends, &non_sensitive, None);
    let branch = git::current_branch(&root);
    let project_name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "项目".into());

    let written = write_changelog_record(
        &root,
        &project_name,
        &ends,
        &non_sensitive,
        &subject,
        None,
        branch.as_deref(),
        true,
    )?;

    if written.changelog_path.is_none() {
        return Ok(HookRunReport {
            action: "skipped".into(),
            reason: written.skipped_reason,
            changelog_path: None,
            scaffolded_files: vec![],
        });
    }

    let mut to_stage = written.scaffolded_files.clone();
    if let Some(ref cp) = written.changelog_path {
        to_stage.push(cp.clone());
    }
    stage_paths(&root, &to_stage)?;

    Ok(HookRunReport {
        action: "written".into(),
        reason: None,
        changelog_path: written.changelog_path,
        scaffolded_files: written.scaffolded_files,
    })
}

/// 读取暂存区中可能存在的敏感文件（供钩子打印醒目提醒，不阻断提交）。
pub fn staged_sensitive_files(repo: &Path) -> Vec<String> {
    collect_staged_changes(repo)
        .unwrap_or_default()
        .into_iter()
        .filter(|f| sensitive_reason(&f.path).is_some())
        .map(|f| f.path)
        .collect()
}

/// 汇总项目端映射，供外部模块复用（按端统计文件数）。
pub fn summarize_ends_map(ends: &[history::HistoryEnd], files: &[CommitFileItem]) -> BTreeMap<String, usize> {
    let paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
    let (_, counts, _, _, _) = history::attribute_commit(ends, &paths);
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            let p = std::env::temp_dir().join(format!("{prefix}-{}", devpulse_core::ids::new_id()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p.canonicalize().unwrap())
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn init_multi_end_repo() -> TempDir {
        let d = TempDir::new("dp-commit-flow");
        let p = d.path();
        git::run(p, &["init", "-q", "-b", "main"]).unwrap();
        git::run(p, &["config", "user.email", "dev@example.com"]).unwrap();
        git::run(p, &["config", "user.name", "Dev"]).unwrap();
        std::fs::create_dir_all(p.join("apps/desktop/src")).unwrap();
        std::fs::create_dir_all(p.join("backend/src")).unwrap();
        std::fs::write(p.join("apps/desktop/package.json"), "{}").unwrap();
        std::fs::write(p.join("apps/desktop/src/app.ts"), "export const a = 1;\n").unwrap();
        std::fs::write(p.join("backend/go.mod"), "module demo\n").unwrap();
        std::fs::write(p.join("backend/src/main.go"), "package main\n").unwrap();
        git::run(p, &["add", "."]).unwrap();
        git::run(p, &["commit", "-qm", "feat: init"]).unwrap();
        d
    }

    #[test]
    fn sensitive_detection_excludes_secrets_and_allows_examples() {
        for s in [
            ".env",
            ".env.local",
            "backend/.env.production",
            "certs/server.pem",
            "keys/private.key",
            "config/credentials.json",
            "secrets.yaml",
            "id_rsa",
        ] {
            assert!(sensitive_reason(s).is_some(), "expected sensitive: {s}");
        }
        for ok in [
            ".env.example",
            ".env.template",
            "src/auth/secrets.rs",
            "id_rsa.pub",
            "apps/desktop/src/App.tsx",
        ] {
            assert!(sensitive_reason(ok).is_none(), "expected safe: {ok}");
        }
    }

    #[test]
    fn stage_only_literal_file_names() {
        let repo = init_multi_end_repo();
        let p = repo.path();
        std::fs::write(p.join("config[1]"), "one").unwrap();
        std::fs::write(p.join("config1"), "two").unwrap();
        stage_paths(p, &["config[1]".into()]).unwrap();
        assert_eq!(git::run(p, &["diff", "--cached", "--name-only"]).unwrap().trim(), "config[1]");
    }

    #[test]
    fn one_click_commit_excludes_sensitive_scaffolds_kb_and_records_by_end() {
        let repo = init_multi_end_repo();
        let p = repo.path();

        // 修改桌面端文件 + 新增敏感 .env（甚至预先 git add .env 模拟误暂存）
        std::fs::write(p.join("apps/desktop/src/app.ts"), "export const a = 1;\nexport const b = 2;\n").unwrap();
        std::fs::write(p.join(".env"), "API_KEY=secret_123\n").unwrap();
        git::run(p, &["add", ".env"]).unwrap();

        let preview = prepare_commit(p, "演示项目", Some("新增桌面端登录按钮"), None, None).unwrap();
        assert_eq!(preview.sensitive_files.len(), 1);
        assert_eq!(preview.sensitive_files[0].path, ".env");
        assert!(!preview.files.iter().find(|f| f.path == ".env").unwrap().selected);
        assert!(preview.suggested_message.starts_with("feat(desktop):"), "msg={}", preview.suggested_message);
        assert!(preview.changelog.will_generate);
        assert!(preview.changelog.will_scaffold_kb, "无 .ai/docs 时应提示自动创建骨架");
        assert!(
            preview.changelog.target_path.as_deref().unwrap().starts_with(".ai/changes/desktop/"),
            "path={:?}",
            preview.changelog.target_path
        );

        let res = execute_commit(
            p,
            "演示项目",
            None,
            ExecuteCommitReq {
                message: preview.suggested_message.clone(),
                selected_paths: vec!["apps/desktop/src/app.ts".into(), ".env".into()],
                generate_changelog: true,
                allow_sensitive: false,
                task_title: Some("新增桌面端登录按钮".into()),
            },
        )
        .unwrap();

        assert!(res.kb_refreshed);
        assert_eq!(res.excluded_sensitive, vec![".env".to_string()]);
        assert!(!res.committed_files.contains(&".env".to_string()));
        assert!(res.changelog_path.as_deref().unwrap().starts_with(".ai/changes/desktop/"));
        assert!(res.scaffolded_files.contains(&".ai/AGENT_RULES.md".to_string()));

        // 验证 .env 未进入提交且工作区文件完好保留
        let committed_in_git = git::run(p, &["show", "--name-only", "--format=", "HEAD"]).unwrap();
        assert!(!committed_in_git.lines().any(|l| l == ".env"), "敏感文件绝不可入库: {committed_in_git}");
        assert!(committed_in_git.lines().any(|l| l.starts_with(".ai/changes/desktop/")));
        assert!(p.join(".env").is_file(), "工作区原 .env 文件必须保留");

        // 知识库索引立即可见该变更流水条目（且降权）
        let kb_entries = crate::knowledge::list(p);
        let entry = kb_entries
            .iter()
            .find(|e| e.path == res.changelog_path.as_deref().unwrap())
            .expect("变更记录应立即可被知识库索引");
        assert_eq!(entry.policy, crate::knowledge::POLICY_DEMOTED);
    }

    #[test]
    fn trivial_commits_are_skipped_and_cross_end_archives_together() {
        let repo = init_multi_end_repo();
        let p = repo.path();

        // 1. 纯空白改动跳过
        std::fs::write(p.join("apps/desktop/src/app.ts"), "export const a = 1;   \n\n").unwrap();
        let prev = prepare_commit(p, "演示项目", None, None, None).unwrap();
        assert!(!prev.changelog.will_generate, "纯空白改动应跳过: {:?}", prev.changelog);
        assert!(prev.changelog.skip_reason.as_deref().unwrap().contains("纯格式"));

        // 2. 跨端改动归档到 cross-end
        std::fs::write(p.join("apps/desktop/src/app.ts"), "export const a = 10;\n").unwrap();
        std::fs::write(p.join("backend/src/main.go"), "package main\nfunc run() {}\n").unwrap();
        let prev2 = prepare_commit(p, "演示项目", Some("修复跨端接口字段"), None, None).unwrap();
        assert!(prev2.suggested_message.starts_with("fix("), "msg={}", prev2.suggested_message);
        assert!(prev2.changelog.will_generate && prev2.changelog.cross_end);
        assert!(prev2.changelog.target_path.as_deref().unwrap().starts_with(".ai/changes/cross-end/"));

        // 3. 仅锁文件改动跳过
        git::run(p, &["checkout", "--", "."]).unwrap();
        std::fs::write(p.join("Cargo.lock"), "# lock\n").unwrap();
        let prev3 = prepare_commit(p, "演示项目", None, None, None).unwrap();
        assert!(!prev3.changelog.will_generate);
    }

    #[test]
    fn pre_commit_hook_generates_changelog_once_and_deduplicates() {
        let repo = init_multi_end_repo();
        let p = repo.path();

        std::fs::write(p.join("backend/src/main.go"), "package main\nfunc hello() {}\n").unwrap();
        git::run(p, &["add", "backend/src/main.go"]).unwrap();

        let rep1 = run_pre_commit_hook(p);
        assert_eq!(rep1.action, "written", "rep1={rep1:?}");
        let cp = rep1.changelog_path.clone().unwrap();
        assert!(cp.starts_with(".ai/changes/backend/"), "cp={cp}");

        // 再次执行钩子：暂存区已含变更记录，必须跳过不重复
        let rep2 = run_pre_commit_hook(p);
        assert_eq!(rep2.action, "skipped", "rep2={rep2:?}");
        assert!(rep2.reason.as_deref().unwrap().contains("已包含变更记录"));

        // 提交后再把相同指纹改动写入也不重复
        git::run(p, &["commit", "-qm", "feat(backend): add hello"]).unwrap();
        let show = git::run(p, &["show", "--name-only", "--format=", "HEAD"]).unwrap();
        assert!(show.lines().any(|l| l == cp), "变更记录应随同一次提交入库: {show}");
    }

    #[test]
    fn safe_push_blocks_force_push_and_reports_target() {
        let origin = init_multi_end_repo();
        let o = origin.path();
        git::run(o, &["config", "receive.denyCurrentBranch", "updateInstead"]).unwrap();
        let clone = TempDir::new("dp-safe-push");
        let c = clone.path();
        git::run(c, &["clone", "-q", &o.to_string_lossy(), "."]).unwrap();
        git::run(c, &["config", "user.email", "dev@example.com"]).unwrap();
        git::run(c, &["config", "user.name", "Dev"]).unwrap();

        // 禁止 +refspec 或 --force 参数
        assert!(git::safe_push(c, None, Some("+main")).is_err());
        assert!(git::safe_push(c, None, Some("--force")).is_err());
        assert!(git::safe_push(c, Some("--force"), Some("main")).is_err());
        assert!(git::safe_push(c, None, Some(":main")).is_err());

        // 正常提交并查询推送目标信息
        std::fs::write(c.join("backend/src/main.go"), "package main\nfunc v2() {}\n").unwrap();
        let res = execute_commit(
            c,
            "演示项目",
            None,
            ExecuteCommitReq {
                message: "feat(backend): 添加 v2 方法".into(),
                selected_paths: vec!["backend/src/main.go".into()],
                generate_changelog: true,
                allow_sensitive: false,
                task_title: None,
            },
        )
        .unwrap();
        assert!(res.push_info.can_push);
        assert_eq!(res.push_info.remote_name, "origin");
        assert_eq!(res.push_info.branch.as_deref(), Some("main"));
        assert_eq!(res.push_info.ahead, 1);

        // 推送成功
        let pushed = git::safe_push(c, Some("origin"), Some("main")).unwrap();
        assert!(pushed.ok);
        assert!(pushed.message.contains("已推送 1 个提交到 origin/main"));

        // 远端分叉时安全推送必须被拒绝（绝不 force push）
        std::fs::write(o.join("remote_only.txt"), "remote\n").unwrap();
        git::commit_all(o, "feat: remote commit").unwrap();
        std::fs::write(c.join("local_only.txt"), "local\n").unwrap();
        git::commit_all(c, "feat: local commit").unwrap();
        assert!(git::safe_push(c, Some("origin"), Some("main")).is_err());
    }
}
