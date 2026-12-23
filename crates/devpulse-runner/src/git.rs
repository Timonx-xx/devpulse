//! Git 操作（调用本机 `git` CLI，复用用户自己的凭据与配置，研发侧无感）。
//!
//! - 会话工作区：隔离 worktree（`devpulse/<短 ID>` 分支）与基线提交。
//! - Diff 审阅：相对基线的文件统计 + 按需单文件 unified diff（含未跟踪文件）。
//! - Git 面板：分支（本地/远程、领先落后）、提交列表（含父提交，前端画图）、状态、
//!   fetch / checkout / merge / 中止合并 / 撤销 / 提交 / 删除分支 / 推送。
//! - 合并和拉取执行前写入“撤销点”引用 `refs/devpulse/undo/<毫秒>`，
//!   删除分支单独使用 restore 引用，由 [`undo_to`] 重建分支。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::Serialize;

use crate::env::{find_tool, quiet_std, tool_path};

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("未找到 git，请先安装 Git")]
    NotFound,
    #[error("git {args} 失败：{stderr}")]
    Failed { args: String, stderr: String },
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, GitError>;

fn git_bin() -> Result<PathBuf> {
    find_tool("git").ok_or(GitError::NotFound)
}

/// 去除 git 错误输出中可能带有的内联凭据（`scheme://user:pass@host` -> `scheme://host`）。
fn sanitize_stderr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find("://") {
        let after_scheme = pos + 3;
        out.push_str(&rest[..after_scheme]);
        rest = &rest[after_scheme..];
        let end = rest.find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '<' | '>' | ')' | ']')).unwrap_or(rest.len());
        let auth_end = rest[..end].find('/').unwrap_or(end);
        if let Some(at) = rest[..auth_end].rfind('@') {
            rest = &rest[at + 1..];
        }
    }
    out.push_str(rest);
    out.trim().chars().take(2000).collect()
}

/// 执行 git 并返回 stdout（去除末尾换行）。
pub fn run(cwd: &Path, args: &[&str]) -> Result<String> {
    let out = run_raw(cwd, args)?;
    if !out.status.success() {
        return Err(GitError::Failed {
            args: args.join(" "),
            stderr: sanitize_stderr(&String::from_utf8_lossy(&out.stderr)),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

fn run_raw(cwd: &Path, args: &[&str]) -> Result<std::process::Output> {
    let mut cmd = std::process::Command::new(git_bin()?);
    cmd.args(args)
        .current_dir(cwd)
        .env("PATH", tool_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    Ok(quiet_std(&mut cmd).output()?)
}

pub fn is_repo(path: &Path) -> bool {
    run(path, &["rev-parse", "--is-inside-work-tree"]).map(|s| s == "true").unwrap_or(false)
}

pub fn toplevel(path: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(run(path, &["rev-parse", "--show-toplevel"])?))
}

pub fn head_commit(path: &Path) -> Option<String> {
    run(path, &["rev-parse", "HEAD"]).ok()
}

pub fn current_branch(path: &Path) -> Option<String> {
    run(path, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok()
}

pub fn remote_url(path: &Path) -> Option<String> {
    run(path, &["remote", "get-url", "origin"]).ok().map(|url| devpulse_core::remote::sanitize_remote(&url)).filter(|s| !s.is_empty())
}

/// 新建隔离 worktree：`git worktree add -b <branch> <dir> <base_ref|HEAD>`。返回基线提交。
pub fn add_worktree(repo: &Path, dir: &Path, branch: &str) -> Result<String> {
    add_worktree_from(repo, dir, branch, None)
}

/// 基于指定引用（分支 / `origin/<branch>` / 提交哈希，空则用 `HEAD`）新建隔离 worktree。返回解析后的基线提交哈希。
pub fn add_worktree_from(repo: &Path, dir: &Path, branch: &str, base_ref: Option<&str>) -> Result<String> {
    let target = base_ref.map(str::trim).filter(|s| !s.is_empty());
    if let Some(r) = target {
        valid_ref_name(r)?;
    }
    let base = match target {
        Some(r) => run(repo, &["rev-parse", "--verify", &format!("{r}^{{commit}}")]).map_err(|_| {
            GitError::Invalid(format!("无法定位基准引用 {r}，请先获取远端或改用当前分支"))
        })?,
        None => head_commit(repo).ok_or_else(|| {
            GitError::Invalid("仓库还没有任何提交，无法创建隔离工作区；请先提交一次或改用“直接改项目目录”".into())
        })?,
    };
    if let Some(p) = dir.parent() {
        std::fs::create_dir_all(p)?;
    }
    let d = dir.to_string_lossy();
    run(repo, &["worktree", "add", "-b", branch, &d, &base])?;
    Ok(base)
}

/// 移除 worktree（有未提交改动时保留目录并返回 false）。
pub fn remove_worktree(repo: &Path, dir: &Path, force: bool) -> Result<bool> {
    if !dir.exists() {
        let _ = run(repo, &["worktree", "prune"]);
        return Ok(true);
    }
    if !force && !status_porcelain(dir)?.is_empty() {
        return Ok(false);
    }
    let d = dir.to_string_lossy();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&d);
    run(repo, &args)?;
    Ok(true)
}

fn status_porcelain(dir: &Path) -> Result<String> {
    run(dir, &["status", "--porcelain", "--untracked-files=normal"])
}

// ------------------------------------------------------------------ diff 审阅

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FileStat {
    pub path: String,
    /// `A` / `M` / `D` / `R` / `?`（未跟踪）
    pub status: String,
    pub additions: i64,
    pub deletions: i64,
    pub binary: bool,
}

/// 工作区相对基线（含未提交与未跟踪）的文件统计。
pub fn diff_stat(cwd: &Path, base: &str) -> Result<Vec<FileStat>> {
    let mut files: Vec<FileStat> = Vec::new();
    let names = run(cwd, &["diff", "--name-status", "-M", base, "--"])?;
    for line in names.lines() {
        let mut parts = line.split('\t');
        let st = parts.next().unwrap_or("");
        let path = parts.last().unwrap_or("").to_string();
        if path.is_empty() {
            continue;
        }
        files.push(FileStat { path, status: st.chars().next().unwrap_or('M').to_string(), additions: 0, deletions: 0, binary: false });
    }
    let nums = run(cwd, &["diff", "--numstat", "-M", base, "--"])?;
    for line in nums.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 3 {
            continue;
        }
        let path = normalize_rename(parts[2]);
        if let Some(f) = files.iter_mut().find(|f| f.path == path) {
            f.binary = parts[0] == "-";
            f.additions = parts[0].parse().unwrap_or(0);
            f.deletions = parts[1].parse().unwrap_or(0);
        }
    }
    let untracked = run(cwd, &["ls-files", "--others", "--exclude-standard"])?;
    for path in untracked.lines().filter(|l| !l.is_empty()) {
        let full = cwd.join(path);
        let (adds, binary) = match std::fs::read(&full) {
            Ok(b) if b.contains(&0) => (0, true),
            Ok(b) => (String::from_utf8_lossy(&b).lines().count() as i64, false),
            Err(_) => (0, false),
        };
        files.push(FileStat { path: path.to_string(), status: "?".into(), additions: adds, deletions: 0, binary });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// 工作区一瞥：当前分支、相对基线的改动汇总与最近一次提交（任务悬停卡片用，只读）。
#[derive(Debug, Clone, Serialize)]
pub struct Glance {
    pub branch: Option<String>,
    pub files: usize,
    pub additions: i64,
    pub deletions: i64,
    /// 基线之后的提交数。
    pub commits: i64,
    /// 当前 HEAD；`commits` 为 0 时它就是基线侧的提交，不是任务产出。
    pub last_commit: Option<CommitInfo>,
}

pub fn glance(cwd: &Path, base: &str) -> Result<Glance> {
    let stat = diff_stat(cwd, base)?;
    Ok(Glance {
        branch: current_branch(cwd),
        files: stat.len(),
        additions: stat.iter().map(|f| f.additions).sum(),
        deletions: stat.iter().map(|f| f.deletions).sum(),
        commits: run(cwd, &["rev-list", "--count", &format!("{base}..HEAD")])?.parse().unwrap_or(0),
        last_commit: log(cwd, Some("HEAD"), 1, true)?.pop(),
    })
}

/// `a/{x => y}/b` 或 `x => y` 形式的重命名路径取新路径。
fn normalize_rename(p: &str) -> String {
    if let (Some(l), Some(r)) = (p.find('{'), p.find('}')) {
        let inner = &p[l + 1..r];
        let new = inner.split(" => ").last().unwrap_or(inner);
        return format!("{}{}{}", &p[..l], new, &p[r + 1..]).replace("//", "/");
    }
    p.split(" => ").last().unwrap_or(p).to_string()
}

/// 单文件 unified diff（未跟踪文件以新增文件形式呈现）。
pub fn diff_file(cwd: &Path, base: &str, path: &str) -> Result<String> {
    if path.contains("..") {
        return Err(GitError::Invalid("非法路径".into()));
    }
    let tracked = run(cwd, &["ls-files", "--error-unmatch", "--", path]).is_ok()
        || run(cwd, &["cat-file", "-e", &format!("{base}:{path}")]).is_ok();
    if tracked {
        return run(cwd, &["diff", "-M", base, "--", path]);
    }
    let out = run_raw(cwd, &["diff", "--no-index", "--", null_device(), path])?;
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

// ------------------------------------------------------------------ git 面板

#[derive(Debug, Clone, Serialize)]
pub struct BranchInfo {
    pub name: String,
    pub remote: bool,
    pub current: bool,
    pub upstream: Option<String>,
    pub ahead: i64,
    pub behind: i64,
    pub head: String,
    pub subject: String,
    pub committed_at: i64,
    /// 提交已全部包含在当前 HEAD 中。
    pub merged: bool,
    /// 正被某个工作树检出（含主检出）。
    pub checked_out: bool,
}

/// 由工具为每次会话自动建立的分支：数量多、生命周期短，提交图与列表默认收起。
pub const SESSION_PREFIXES: &[&str] = &["hermesh/", "devpulse/", "codex/", "claude/"];

pub fn branches(repo: &Path) -> Result<Vec<BranchInfo>> {
    let fmt = "%(refname)%09%(refname:short)%09%(HEAD)%09%(upstream:short)%09%(upstream:track,nobracket)%09%(objectname:short)%09%(committerdate:unix)%09%(worktreepath)%09%(contents:subject)";
    let out = run(repo, &["for-each-ref", &format!("--format={fmt}"), "refs/heads", "refs/remotes"])?;
    let merged: std::collections::HashSet<String> = run(repo, &["for-each-ref", "--merged=HEAD", "--format=%(refname)", "refs/heads", "refs/remotes"])
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    let mut v = Vec::new();
    for line in out.lines() {
        let p: Vec<&str> = line.splitn(9, '\t').collect();
        if p.len() < 9 || p[0].ends_with("/HEAD") {
            continue;
        }
        let (mut ahead, mut behind) = (0, 0);
        for part in p[4].split(", ") {
            if let Some(n) = part.strip_prefix("ahead ") {
                ahead = n.parse().unwrap_or(0);
            } else if let Some(n) = part.strip_prefix("behind ") {
                behind = n.parse().unwrap_or(0);
            }
        }
        v.push(BranchInfo {
            name: p[1].to_string(),
            remote: p[0].starts_with("refs/remotes/"),
            current: p[2] == "*",
            upstream: Some(p[3].to_string()).filter(|s| !s.is_empty()),
            ahead,
            behind,
            head: p[5].to_string(),
            committed_at: p[6].parse::<i64>().unwrap_or(0) * 1000,
            merged: merged.contains(p[0]),
            checked_out: !p[7].is_empty(),
            subject: p[8].to_string(),
        });
    }
    Ok(v)
}

#[derive(Debug, Clone, Serialize)]
pub struct CommitInfo {
    pub hash: String,
    pub short: String,
    pub parents: Vec<String>,
    pub author: String,
    pub committed_at: i64,
    pub subject: String,
    /// 指向该提交的引用（分支 / 标签）。
    pub refs: Vec<String>,
}

/// 提交列表（拓扑序，含父提交，供前端绘制提交图）。`rev` 为空时取当前 HEAD、全部分支与标签；
/// `sessions` 为假时略去会话分支。只看分支与标签，不含工具写在其他命名空间下的内部引用。
pub fn log(repo: &Path, rev: Option<&str>, limit: usize, sessions: bool) -> Result<Vec<CommitInfo>> {
    let n = format!("-n{}", limit.clamp(1, 2000));
    let hide: Vec<(String, String)> = SESSION_PREFIXES.iter().map(|p| (format!("--exclude={p}*"), format!("--exclude=*/{p}*"))).collect();
    let mut args = vec!["log", "--topo-order", "--decorate-refs=refs/heads", "--decorate-refs=refs/remotes", "--decorate-refs=refs/tags", "--format=%H%x09%P%x09%an%x09%ct%x09%D%x09%s", &n];
    match rev {
        Some(r) if !r.is_empty() && !r.starts_with('-') => args.push(r),
        _ => {
            if !sessions {
                args.extend(hide.iter().map(|h| h.0.as_str()));
            }
            args.push("--branches");
            if !sessions {
                args.extend(hide.iter().map(|h| h.1.as_str()));
            }
            args.extend(["--remotes", "--tags"]);
            if head_commit(repo).is_some() {
                args.push("HEAD");
            }
        }
    }
    let out = run(repo, &args)?;
    Ok(out
        .lines()
        .filter_map(|line| {
            let p: Vec<&str> = line.splitn(6, '\t').collect();
            (p.len() == 6).then(|| CommitInfo {
                hash: p[0].to_string(),
                short: p[0].chars().take(8).collect(),
                parents: p[1].split_whitespace().map(str::to_string).collect(),
                author: p[2].to_string(),
                committed_at: p[3].parse::<i64>().unwrap_or(0) * 1000,
                refs: p[4].split(", ").filter(|s| !s.is_empty()).map(|s| s.trim_start_matches("HEAD -> ").to_string()).collect(),
                subject: p[5].to_string(),
            })
        })
        .collect())
}

#[derive(Debug, Clone, Serialize)]
pub struct RepoStatus {
    pub branch: Option<String>,
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub ahead: i64,
    pub behind: i64,
    pub staged: i64,
    pub unstaged: i64,
    pub untracked: i64,
    pub conflicted: Vec<String>,
    /// 合并进行中（存在 MERGE_HEAD）。
    pub merging: bool,
    pub files: Vec<(String, String)>,
}

pub fn status(repo: &Path) -> Result<RepoStatus> {
    let out = run(repo, &["status", "--porcelain=v2", "--branch"])?;
    let mut s = RepoStatus {
        branch: None,
        head: None,
        upstream: None,
        ahead: 0,
        behind: 0,
        staged: 0,
        unstaged: 0,
        untracked: 0,
        conflicted: vec![],
        merging: false,
        files: vec![],
    };
    for line in out.lines() {
        if let Some(v) = line.strip_prefix("# branch.head ") {
            s.branch = (v != "(detached)").then(|| v.to_string());
        } else if let Some(v) = line.strip_prefix("# branch.oid ") {
            s.head = (v != "(initial)").then(|| v.to_string());
        } else if let Some(v) = line.strip_prefix("# branch.upstream ") {
            s.upstream = Some(v.to_string());
        } else if let Some(v) = line.strip_prefix("# branch.ab ") {
            for t in v.split_whitespace() {
                if let Some(n) = t.strip_prefix('+') {
                    s.ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = t.strip_prefix('-') {
                    s.behind = n.parse().unwrap_or(0);
                }
            }
        } else if let Some(rest) = line.strip_prefix("1 ").or_else(|| line.strip_prefix("2 ")) {
            let xy: Vec<char> = rest.chars().take(2).collect();
            if xy.first().is_some_and(|c| *c != '.') {
                s.staged += 1;
            }
            if xy.get(1).is_some_and(|c| *c != '.') {
                s.unstaged += 1;
            }
            let path = rest.rsplit(' ').next().unwrap_or("").split('\t').next().unwrap_or("").to_string();
            s.files.push((xy.iter().collect(), path));
        } else if let Some(rest) = line.strip_prefix("u ") {
            let path = rest.rsplit(' ').next().unwrap_or("").to_string();
            s.conflicted.push(path.clone());
            s.files.push(("UU".into(), path));
        } else if let Some(p) = line.strip_prefix("? ") {
            s.untracked += 1;
            s.files.push(("??".into(), p.to_string()));
        }
    }
    s.merging = run(repo, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_ok();
    Ok(s)
}

pub(crate) fn valid_ref_name(name: &str) -> Result<()> {
    if name.is_empty() || name.starts_with('-') || name.contains("..") || name.chars().any(|c| c.is_whitespace() || "~^:?*[\\".contains(c)) {
        return Err(GitError::Invalid(format!("非法分支名：{name}")));
    }
    Ok(())
}

/// 写撤销点：`refs/devpulse/undo/<ms>` → 当前 HEAD。返回引用名。
pub fn create_undo_point(repo: &Path, label: &str) -> Result<String> {
    let head = head_commit(repo).ok_or_else(|| GitError::Invalid("仓库没有提交".into()))?;
    let name = format!("refs/devpulse/undo/{}", devpulse_core::ids::now_ms());
    run(repo, &["update-ref", "-m", label, &name, &head])?;
    Ok(name)
}

#[derive(Debug, Clone, Serialize)]
pub struct OpResult {
    pub ok: bool,
    pub message: String,
    /// 可撤销的操作返回撤销点。
    pub undo_ref: Option<String>,
    pub conflicts: Vec<String>,
    /// 删除未合并分支时为 true：需用户二次确认后以强制方式删除。
    #[serde(default)]
    pub needs_force: bool,
    /// 更新明细（拉取 / 推送的提交、获取到的分支变化），最多 [`MAX_DETAILS`] 条，超出时末行注明余数。
    #[serde(default)]
    pub details: Vec<String>,
}

const MAX_DETAILS: usize = 20;

impl OpResult {
    fn done(message: impl Into<String>) -> Self {
        Self { ok: true, message: message.into(), undo_ref: None, conflicts: vec![], needs_force: false, details: vec![] }
    }
}

fn cap_details(mut list: Vec<String>, total: usize) -> Vec<String> {
    list.truncate(MAX_DETAILS);
    if total > list.len() {
        list.push(format!("还有 {} 条", total - list.len()));
    }
    list
}

/// `from..to` 之间的提交数与摘要列表。只用于展示，读取失败时返回空，不影响操作结果。
fn commits_between(repo: &Path, from: &str, to: &str) -> (usize, Vec<String>) {
    let range = format!("{from}..{to}");
    let total = run(repo, &["rev-list", "--count", &range, "--"]).ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    let n = format!("-n{MAX_DETAILS}");
    let list = run(repo, &["log", &n, "--format=%h %s", &range, "--"]).map(|s| s.lines().map(str::to_string).collect()).unwrap_or_default();
    (total, cap_details(list, total))
}

/// 远程分支与标签快照：完整引用名 → 对象哈希（略去 `origin/HEAD` 这类符号引用）。
fn remote_refs(repo: &Path) -> Result<BTreeMap<String, String>> {
    let out = run(repo, &["for-each-ref", "--format=%(refname)%09%(objectname)%09%(symref)", "refs/remotes", "refs/tags"])?;
    Ok(out
        .lines()
        .filter_map(|l| {
            let mut p = l.split('\t');
            let (name, hash, sym) = (p.next()?, p.next()?, p.next().unwrap_or(""));
            sym.is_empty().then(|| (name.to_string(), hash.to_string()))
        })
        .collect())
}

pub fn fetch(repo: &Path) -> Result<OpResult> {
    let before = remote_refs(repo)?;
    run(repo, &["fetch", "--all", "--prune"])?;
    let after = remote_refs(repo)?;
    let short = |r: &str| r.trim_start_matches("refs/remotes/").trim_start_matches("refs/tags/").to_string();
    let (mut updated, mut added, mut tags, mut removed) = (0, 0, 0, 0);
    let mut details = vec![];
    for (name, hash) in &after {
        let is_tag = name.starts_with("refs/tags/");
        match before.get(name) {
            Some(old) if old == hash => {}
            None if is_tag => {
                tags += 1;
                details.push(format!("{} 新标签", short(name)));
            }
            None => {
                added += 1;
                details.push(format!("{} 新分支", short(name)));
            }
            Some(_) if is_tag => {
                tags += 1;
                details.push(format!("{} 标签已更新", short(name)));
            }
            Some(old) => {
                updated += 1;
                // 只为会展示的条目数提交，避免大量分支更新时逐个起进程
                let n = if details.len() < MAX_DETAILS { commits_between(repo, old, hash).0 } else { 0 };
                details.push(if n > 0 { format!("{} 新增 {n} 个提交", short(name)) } else { format!("{} 已更新", short(name)) });
            }
        }
    }
    for name in before.keys().filter(|n| !after.contains_key(*n)) {
        removed += 1;
        details.push(format!("{} 已在远程删除", short(name)));
    }
    let parts: Vec<String> = [(updated, "个分支有更新"), (added, "个新分支"), (tags, "个标签变化"), (removed, "个分支已在远程删除")]
        .iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, t)| format!("{n} {t}"))
        .collect();
    let total = details.len();
    let message = if parts.is_empty() { "远程没有新内容".to_string() } else { parts.join("，") };
    Ok(OpResult { details: cap_details(details, total), ..OpResult::done(message) })
}

pub fn checkout(repo: &Path, branch: &str) -> Result<OpResult> {
    valid_ref_name(branch)?;
    let st = status(repo)?;
    if st.staged + st.unstaged > 0 {
        return Err(GitError::Invalid("工作区有未提交改动，请先提交或暂存后再切换分支".into()));
    }
    // 远程分支自动建跟踪分支
    let local = branch.split_once('/').filter(|_| run(repo, &["show-ref", "--verify", "--quiet", &format!("refs/remotes/{branch}")]).is_ok());
    match local {
        Some((_, name)) if run(repo, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{name}")]).is_err() => {
            run(repo, &["checkout", "--track", branch])?;
        }
        Some((_, name)) => {
            run(repo, &["checkout", name])?;
        }
        None => {
            run(repo, &["checkout", branch])?;
        }
    }
    Ok(OpResult::done(format!("已切换到 {branch}")))
}

/// 合并 `branch` 到当前分支（`--no-ff`，冲突时保留合并状态并返回冲突列表）。
pub fn merge(repo: &Path, branch: &str, message: Option<&str>) -> Result<OpResult> {
    valid_ref_name(branch)?;
    let st = status(repo)?;
    if st.merging {
        return Err(GitError::Invalid("已有进行中的合并，请先完成或中止".into()));
    }
    if st.staged + st.unstaged > 0 {
        return Err(GitError::Invalid("工作区有未提交改动，请先提交后再合并".into()));
    }
    ensure_source_clean(repo, branch)?;
    let undo = create_undo_point(repo, &format!("before merge {branch}"))?;
    let msg = message.map(str::to_string).unwrap_or_else(|| format!("Merge branch '{branch}'"));
    let out = run_raw(repo, &["merge", "--no-ff", "-m", &msg, branch])?;
    if out.status.success() {
        let (_, details) = commits_between(repo, &undo, "HEAD");
        return Ok(OpResult {
            ok: true,
            message: String::from_utf8_lossy(&out.stdout).lines().last().unwrap_or("合并完成").to_string(),
            undo_ref: Some(undo),
            conflicts: vec![],
            needs_force: false,
            details,
        });
    }
    let st = status(repo)?;
    if st.merging || !st.conflicted.is_empty() {
        return Ok(OpResult { ok: false, message: "合并产生冲突，请解决后提交，或中止合并".into(), undo_ref: Some(undo), conflicts: st.conflicted, needs_force: false, details: vec![] });
    }
    Err(GitError::Failed { args: format!("merge {branch}"), stderr: sanitize_stderr(&String::from_utf8_lossy(&out.stderr)) })
}

pub fn ensure_source_clean(repo: &Path, branch: &str) -> Result<()> {
    if let Some((dir, n)) = dirty_worktree_of(repo, branch)? {
        return Err(GitError::Invalid(format!(
            "分支 {branch} 所在工作区（{}）还有 {n} 处未提交改动，合并只会带入已提交的内容。请先提交这些改动再合并",
            dir.display()
        )));
    }
    Ok(())
}

/// 若 `branch` 正被某个 worktree 检出且该工作区有未提交改动，返回（工作区路径, 改动条目数）。
pub fn dirty_worktree_of(repo: &Path, branch: &str) -> Result<Option<(PathBuf, usize)>> {
    let list = run(repo, &["worktree", "list", "--porcelain", "-z"])?;
    let want = format!("branch refs/heads/{branch}");
    let mut cur: Option<PathBuf> = None;
    for line in list.split('\0') {
        if let Some(p) = line.strip_prefix("worktree ") {
            cur = Some(PathBuf::from(p));
        } else if line == want
            && let Some(dir) = cur.take()
        {
            let n = status_porcelain(&dir)?.lines().filter(|l| !l.is_empty()).count();
            return Ok((n > 0).then_some((dir, n)));
        }
    }
    Ok(None)
}

pub fn merge_abort(repo: &Path) -> Result<OpResult> {
    run(repo, &["merge", "--abort"])?;
    Ok(OpResult::done("已中止合并"))
}

/// 删除仅重建分支，合并和拉取的撤销会 reset，调用方需二次确认。
pub fn undo_to(repo: &Path, undo_ref: &str) -> Result<OpResult> {
    if let Some(rest) = undo_ref.strip_prefix(RESTORE_PREFIX) {
        // 删除分支的撤销：只重建分支，绝不触碰当前分支与工作区
        let name = rest.split_once('/').map(|(_, n)| n).filter(|n| !n.is_empty()).ok_or_else(|| GitError::Invalid("撤销点格式错误".into()))?;
        valid_ref_name(name)?;
        if run(repo, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{name}")]).is_ok() {
            return Err(GitError::Invalid(format!("分支 {name} 已存在，无需恢复")));
        }
        let target = run(repo, &["rev-parse", "--verify", undo_ref])?;
        run(repo, &["branch", name, undo_ref])?;
        let _ = run(repo, &["update-ref", "-d", undo_ref]);
        return Ok(OpResult::done(format!("已恢复分支 {name}（{}）", &target[..8.min(target.len())])));
    }
    if !undo_ref.starts_with("refs/devpulse/undo/") {
        return Err(GitError::Invalid("只能回到 DevPulse 创建的撤销点".into()));
    }
    let target = run(repo, &["rev-parse", "--verify", undo_ref])?;
    let _ = run(repo, &["merge", "--abort"]);
    run(repo, &["reset", "--hard", &target])?;
    Ok(OpResult::done(format!("已撤销到 {}", &target[..8.min(target.len())])))
}

pub fn commit_all(repo: &Path, message: &str) -> Result<OpResult> {
    if message.trim().is_empty() {
        return Err(GitError::Invalid("提交信息不能为空".into()));
    }
    run(repo, &["add", "-A"])?;
    run(repo, &["commit", "-m", message])?;
    Ok(OpResult::done(format!("已提交 {}", head_commit(repo).unwrap_or_default().chars().take(8).collect::<String>())))
}

/// 删除分支的恢复点前缀：`refs/devpulse/restore/<毫秒>/<分支名>`。
pub const RESTORE_PREFIX: &str = "refs/devpulse/restore/";

/// 删除本地分支。默认 `git branch -d`（拒绝删除未合并分支，返回 `needs_force`）；
/// `force` 仅在用户二次确认后传入，使用 `-D`。删除前记录恢复点，撤销时以 `git branch <name> <恢复点>` 重建。
pub fn delete_branch(repo: &Path, branch: &str, force: bool) -> Result<OpResult> {
    valid_ref_name(branch)?;
    if current_branch(repo).as_deref() == Some(branch) {
        return Err(GitError::Invalid("不能删除当前所在分支".into()));
    }
    let tip = run(repo, &["rev-parse", "--verify", &format!("refs/heads/{branch}")])?;
    let name = format!("{RESTORE_PREFIX}{}/{branch}", devpulse_core::ids::now_ms());
    run(repo, &["update-ref", "-m", &format!("before delete {branch}"), &name, &tip, ""])?;
    let flag = if force { "-D" } else { "-d" };
    let out = run_raw(repo, &["branch", flag, "--", branch])?;
    if !out.status.success() {
        let _ = run(repo, &["update-ref", "-d", &name, &tip]);
        let err = String::from_utf8_lossy(&out.stderr);
        if !force && err.contains("not fully merged") {
            return Ok(OpResult {
                ok: false,
                message: format!("分支 {branch} 尚未合并，强制删除后其独有提交将失去该分支引用。"),
                undo_ref: None,
                conflicts: vec![],
                needs_force: true,
                details: vec![],
            });
        }
        return Err(GitError::Failed { args: format!("branch {flag} {branch}"), stderr: err.trim().to_string() });
    }
    Ok(OpResult {
        ok: true,
        message: format!("已删除分支 {branch}（{}，可撤销恢复）", &tip[..8.min(tip.len())]),
        undo_ref: Some(name),
        conflicts: vec![],
        needs_force: false,
        details: vec![],
    })
}

pub fn create_branch(repo: &Path, name: &str, from: Option<&str>) -> Result<OpResult> {
    valid_ref_name(name)?;
    let mut args = vec!["branch", name];
    if let Some(f) = from {
        valid_ref_name(f)?;
        args.push(f);
    }
    run(repo, &args)?;
    Ok(OpResult::done(format!("已创建分支 {name}")))
}

pub fn push(repo: &Path, branch: Option<&str>) -> Result<OpResult> {
    let b = match branch {
        Some(b) => b.to_string(),
        None => current_branch(repo).ok_or_else(|| GitError::Invalid("当前不在分支上".into()))?,
    };
    valid_ref_name(&b)?;
    let out = run(repo, &["push", "--porcelain", "-u", "origin", &b])?;
    // 每个引用一行：`<标志>\t<源>:<目标>\t<摘要>`；`=` 无变化，`*` 新引用，空格为快进（摘要形如 `旧..新`）
    let line = out.lines().find_map(|l| {
        let mut p = l.splitn(3, '\t');
        Some((p.next()?, p.next()?, p.next()?))
    });
    Ok(match line {
        Some(("=", ..)) => OpResult::done(format!("origin/{b} 已是最新，没有需要推送的提交")),
        Some(("*", ..)) => OpResult::done(format!("已在远程新建分支 origin/{b}")),
        Some((_, _, sum)) if sum.contains("..") => {
            let (from, to) = sum
                .split_whitespace()
                .next()
                .and_then(|r| r.split_once(".."))
                .map(|(f, t)| (f, t.trim_start_matches('.')))
                .unwrap_or_default();
            let (n, details) = commits_between(repo, from, to);
            OpResult { details, ..OpResult::done(if n > 0 { format!("已推送 {n} 个提交到 origin/{b}") } else { format!("已推送到 origin/{b}") }) }
        }
        _ => OpResult::done(format!("已推送到 origin/{b}")),
    })
}

pub fn pull(repo: &Path) -> Result<OpResult> {
    let undo = create_undo_point(repo, "before pull")?;
    let drop_undo = || {
        let _ = run(repo, &["update-ref", "-d", &undo]);
    };
    if let Err(e) = run(repo, &["pull", "--ff-only"]) {
        drop_undo();
        return Err(e);
    }
    let (n, details) = commits_between(repo, &undo, "HEAD");
    if n == 0 {
        // 没有变化就不留撤销点，免得界面提示“可撤销”
        drop_undo();
        return Ok(OpResult::done("已是最新，没有新提交"));
    }
    let files = run(repo, &["diff", "--name-only", &undo, "HEAD"]).map(|s| s.lines().count()).unwrap_or(0);
    let summary = if files > 0 { format!("更新了 {n} 个提交，涉及 {files} 个文件") } else { format!("更新了 {n} 个提交") };
    Ok(OpResult { undo_ref: Some(undo), details, ..OpResult::done(summary) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_repo() -> tempdir::TempDir {
        let d = tempdir::TempDir::new();
        let p = d.path();
        run(p, &["init", "-q", "-b", "main"]).unwrap();
        run(p, &["config", "user.email", "t@example.com"]).unwrap();
        run(p, &["config", "user.name", "t"]).unwrap();
        std::fs::write(p.join("a.txt"), "one\n").unwrap();
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-qm", "init"]).unwrap();
        d
    }

    #[test]
    fn worktree_diff_and_merge_with_undo() {
        let repo = init_repo();
        let p = repo.path();
        let wt = p.join(".wt").join("s1");
        let base = add_worktree(p, &wt, "devpulse/s1").unwrap();
        std::fs::write(wt.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(wt.join("new.txt"), "x\ny\n").unwrap();
        let stat = diff_stat(&wt, &base).unwrap();
        assert_eq!(stat.len(), 2);
        assert_eq!(stat[0].path, "a.txt");
        assert_eq!(stat[0].additions, 1);
        assert_eq!(stat[1].status, "?");
        assert!(diff_file(&wt, &base, "new.txt").unwrap().contains("+x"));
        assert!(diff_file(&wt, &base, "a.txt").unwrap().contains("+two"));

        let g = glance(&wt, &base).unwrap();
        assert_eq!((g.files, g.additions, g.deletions, g.commits), (2, 3, 0, 0));
        assert_eq!((g.branch.as_deref(), g.last_commit.unwrap().subject.as_str()), (Some("devpulse/s1"), "init"));

        commit_all(&wt, "feat: two").unwrap();
        let g = glance(&wt, &base).unwrap();
        assert_eq!((g.files, g.additions, g.commits), (2, 3, 1), "提交后仍相对基线统计");
        assert_eq!(g.last_commit.unwrap().subject, "feat: two");
        let br = branches(p).unwrap();
        assert!(br.iter().any(|b| b.name == "devpulse/s1"));
        let r = merge(p, "devpulse/s1", None).unwrap();
        assert!(r.ok);
        assert_eq!(std::fs::read_to_string(p.join("a.txt")).unwrap(), "one\ntwo\n");
        let commits = log(p, None, 10, true).unwrap();
        assert_eq!(commits[0].parents.len(), 2, "no-ff 合并提交");
        undo_to(p, r.undo_ref.as_deref().unwrap()).unwrap();
        assert_eq!(std::fs::read_to_string(p.join("a.txt")).unwrap(), "one\n");
        assert!(remove_worktree(p, &wt, false).unwrap());
    }

    #[test]
    fn remote_ops_report_what_changed() {
        let origin = init_repo();
        let o = origin.path();
        run(o, &["config", "receive.denyCurrentBranch", "updateInstead"]).unwrap();
        let clone = tempdir::TempDir::new();
        let c = clone.path();
        run(c, &["clone", "-q", &o.to_string_lossy(), "."]).unwrap();
        run(c, &["config", "user.email", "t@example.com"]).unwrap();
        run(c, &["config", "user.name", "t"]).unwrap();
        let undo_points = || run(c, &["for-each-ref", "refs/devpulse/undo"]).unwrap();

        // 无变化：如实说明，且不留撤销点
        assert_eq!(fetch(c).unwrap().message, "远程没有新内容");
        let r = pull(c).unwrap();
        assert!(r.ok && r.undo_ref.is_none() && r.details.is_empty());
        assert!(undo_points().is_empty());
        assert!(push(c, None).unwrap().message.contains("没有需要推送的提交"));

        // 远程有新提交与新分支
        std::fs::write(o.join("a.txt"), "two\n").unwrap();
        commit_all(o, "feat: 二").unwrap();
        create_branch(o, "feat/x", None).unwrap();
        let r = fetch(c).unwrap();
        assert_eq!(r.message, "1 个分支有更新，1 个新分支");
        assert_eq!(r.details, ["origin/feat/x 新分支", "origin/main 新增 1 个提交"]);
        let r = pull(c).unwrap();
        assert_eq!(r.message, "更新了 1 个提交，涉及 1 个文件");
        assert!(r.details[0].ends_with("feat: 二"));
        assert!(r.undo_ref.is_some());

        // 推送：提交数、新分支
        std::fs::write(c.join("a.txt"), "three\n").unwrap();
        commit_all(c, "feat: 三").unwrap();
        let r = push(c, None).unwrap();
        assert_eq!(r.message, "已推送 1 个提交到 origin/main");
        assert!(r.details[0].ends_with("feat: 三"));
        create_branch(c, "feat/y", None).unwrap();
        assert_eq!(push(c, Some("feat/y")).unwrap().message, "已在远程新建分支 origin/feat/y");

        // 分叉：拉取失败并清掉撤销点，推送被拒
        let kept = undo_points();
        std::fs::write(o.join("b.txt"), "o\n").unwrap();
        commit_all(o, "o").unwrap();
        std::fs::write(c.join("c.txt"), "c\n").unwrap();
        commit_all(c, "c").unwrap();
        assert!(push(c, None).unwrap_err().to_string().contains("rejected"));
        assert!(pull(c).unwrap_err().to_string().contains("fast-forward"));
        assert_eq!(undo_points(), kept);

        // 远程删除分支与新增标签
        run(o, &["branch", "-D", "feat/x"]).unwrap();
        run(o, &["tag", "v0.1.0"]).unwrap();
        let r = fetch(c).unwrap();
        assert_eq!(r.message, "1 个标签变化，1 个分支已在远程删除");
        assert!(r.details.iter().any(|d| d == "v0.1.0 新标签"));
        assert!(r.details.iter().any(|d| d == "origin/feat/x 已在远程删除"));

        // 明细有上限 & 凭据脱敏
        let many = cap_details((0..30).map(|i| i.to_string()).collect(), 30);
        assert_eq!((many.len(), many[MAX_DETAILS].as_str()), (MAX_DETAILS + 1, "还有 10 条"));
        assert_eq!(
            sanitize_stderr("fatal: unable to access 'https://user:ghp_secret@github.com/a/b.git/': Failed"),
            "fatal: unable to access 'https://github.com/a/b.git/': Failed"
        );
    }

    #[test]
    fn merge_conflict_reports_files() {
        let repo = init_repo();
        let p = repo.path();
        create_branch(p, "feat", None).unwrap();
        std::fs::write(p.join("a.txt"), "main\n").unwrap();
        commit_all(p, "main change").unwrap();
        checkout(p, "feat").unwrap();
        std::fs::write(p.join("a.txt"), "feat\n").unwrap();
        commit_all(p, "feat change").unwrap();
        checkout(p, "main").unwrap();
        let r = merge(p, "feat", None).unwrap();
        assert!(!r.ok);
        assert_eq!(r.conflicts, vec!["a.txt".to_string()]);
        assert!(status(p).unwrap().merging);
        merge_abort(p).unwrap();
        assert!(!status(p).unwrap().merging);
        assert!(valid_ref_name("bad name").is_err());
    }

    #[test]
    fn delete_branch_safe_by_default_and_undo_restores_without_reset() {
        let repo = init_repo();
        let p = repo.path();
        // 已合并分支：-d 直接成功
        create_branch(p, "merged", None).unwrap();
        let r = delete_branch(p, "merged", false).unwrap();
        assert!(r.ok && !r.needs_force);
        // 未合并分支：默认拒绝，要求二次确认
        create_branch(p, "wip", None).unwrap();
        checkout(p, "wip").unwrap();
        std::fs::write(p.join("w.txt"), "w\n").unwrap();
        commit_all(p, "feat: wip").unwrap();
        let wip_tip = head_commit(p).unwrap();
        checkout(p, "main").unwrap();
        let r = delete_branch(p, "wip", false).unwrap();
        assert!(!r.ok && r.needs_force);
        assert!(run(p, &["rev-parse", "--verify", "refs/heads/wip"]).is_ok(), "未确认前分支必须保留");
        // 当前分支上有新提交与未提交改动，撤销删除不得 reset 当前分支
        std::fs::write(p.join("a.txt"), "main2\n").unwrap();
        commit_all(p, "feat: main2").unwrap();
        let main_head = head_commit(p).unwrap();
        std::fs::write(p.join("a.txt"), "keep me\n").unwrap();
        let r = delete_branch(p, "wip", true).unwrap();
        assert!(r.ok);
        assert!(run(p, &["rev-parse", "--verify", "refs/heads/wip"]).is_err());
        let u = undo_to(p, r.undo_ref.as_deref().unwrap()).unwrap();
        assert!(u.ok);
        assert_eq!(run(p, &["rev-parse", "refs/heads/wip"]).unwrap(), wip_tip);
        assert_eq!(head_commit(p).unwrap(), main_head, "当前分支 HEAD 不变");
        assert_eq!(current_branch(p).as_deref(), Some("main"));
        assert_eq!(std::fs::read_to_string(p.join("a.txt")).unwrap(), "keep me\n");
        assert!(delete_branch(p, "main", true).is_err(), "不能删当前分支");
    }

    #[test]
    fn merge_refuses_branch_whose_worktree_is_dirty() {
        let repo = init_repo();
        let p = repo.path();
        let wt = p.join(".wt").join("中文 s2");
        add_worktree(p, &wt, "devpulse/s2").unwrap();
        std::fs::write(wt.join("a.txt"), "one\nuncommitted\n").unwrap();
        let e = merge(p, "devpulse/s2", None).unwrap_err().to_string();
        assert!(e.contains("未提交改动"), "{e}");
        assert!(dirty_worktree_of(p, "devpulse/s2").unwrap().is_some());
        commit_all(&wt, "feat: commit first").unwrap();
        assert!(dirty_worktree_of(p, "devpulse/s2").unwrap().is_none());
        assert!(merge(p, "devpulse/s2", None).unwrap().ok);
        assert_eq!(std::fs::read_to_string(p.join("a.txt")).unwrap(), "one\nuncommitted\n");
    }

    /// 极简临时目录（避免额外依赖）。
    mod tempdir {
        pub struct TempDir(std::path::PathBuf);
        impl TempDir {
            pub fn new() -> Self {
                let p = std::env::temp_dir().join(format!("dp-git-{}", devpulse_core::ids::new_id()));
                std::fs::create_dir_all(&p).unwrap();
                Self(p.canonicalize().unwrap())
            }
            pub fn path(&self) -> &std::path::Path {
                &self.0
            }
        }
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }
}
