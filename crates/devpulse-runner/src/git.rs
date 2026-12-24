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

/// 本机 Git 可用性探测结果（首装漏斗自检与脱敏诊断共用）。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GitProbe {
    pub found: bool,
    pub ok: bool,
    pub version: Option<String>,
    pub raw_output: Option<String>,
    pub error: Option<String>,
}

/// 从 `git --version` 输出中提取版本号（例如 `git version 2.47.1.windows.1` → `2.47.1`）。
pub fn parse_git_version(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    for token in trimmed.split_whitespace() {
        let cleaned = token.trim_start_matches('v');
        let mut parts = cleaned.split('.');
        let major = parts.next().and_then(|s| s.parse::<u32>().ok());
        let minor = parts.next().and_then(|s| s.parse::<u32>().ok());
        if let (Some(maj), Some(min)) = (major, minor) {
            let patch = parts
                .next()
                .map(|p| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>())
                .filter(|s| !s.is_empty())
                .and_then(|s| s.parse::<u32>().ok());
            return Some(match patch {
                Some(p) => format!("{maj}.{min}.{p}"),
                None => format!("{maj}.{min}"),
            });
        }
    }
    None
}

/// 探测本机 Git 是否已安装且可执行 `git --version`。
pub fn probe() -> GitProbe {
    let Some(bin) = find_tool("git") else {
        return GitProbe {
            found: false,
            ok: false,
            version: None,
            raw_output: None,
            error: Some("未检测到 Git，请先安装 Git 后重试".into()),
        };
    };
    probe_binary(&bin)
}

pub(crate) fn probe_binary(bin: &Path) -> GitProbe {
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("--version")
        .env("PATH", tool_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    match quiet_std(&mut cmd).output() {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let stderr = sanitize_stderr(&String::from_utf8_lossy(&out.stderr));
            let combined = if !stdout.is_empty() { stdout.clone() } else { stderr.clone() };
            let version = parse_git_version(&stdout).or_else(|| parse_git_version(&stderr));
            if out.status.success() && version.is_some() {
                GitProbe {
                    found: true,
                    ok: true,
                    version,
                    raw_output: Some(stdout),
                    error: None,
                }
            } else {
                let msg = if stderr.to_lowercase().contains("xcode-select")
                    || stderr.to_lowercase().contains("command line developer tools")
                {
                    "macOS 命令行开发者工具尚未完成安装，请在终端运行 xcode-select --install 并同意协议".into()
                } else if !combined.is_empty() {
                    format!("Git 无法正常运行：{combined}")
                } else {
                    "Git 命令返回异常，请重新安装 Git".into()
                };
                GitProbe {
                    found: true,
                    ok: false,
                    version,
                    raw_output: if combined.is_empty() { None } else { Some(combined) },
                    error: Some(msg),
                }
            }
        }
        Err(e) => GitProbe {
            found: true,
            ok: false,
            version: None,
            raw_output: None,
            error: Some(format!("无法启动 Git：{e}")),
        },
    }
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
    run_with_env(cwd, args, &[])
}

/// 带附加环境变量执行 git 并返回 stdout（去除末尾换行）。
pub fn run_with_env(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Result<String> {
    let out = run_raw_with_env(cwd, args, envs)?;
    if !out.status.success() {
        return Err(GitError::Failed {
            args: args.join(" "),
            stderr: sanitize_stderr(&String::from_utf8_lossy(&out.stderr)),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

fn run_raw(cwd: &Path, args: &[&str]) -> Result<std::process::Output> {
    run_raw_with_env(cwd, args, &[])
}

fn run_raw_with_env(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Result<std::process::Output> {
    let mut cmd = std::process::Command::new(git_bin()?);
    cmd.args(["-c", "core.quotepath=false"])
        .args(args)
        .current_dir(cwd)
        .env("PATH", tool_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    Ok(quiet_std(&mut cmd).output()?)
}

pub(crate) fn run_bytes(cwd: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = run_raw(cwd, args)?;
    if !out.status.success() {
        return Err(GitError::Failed {
            args: args.join(" "),
            stderr: sanitize_stderr(&String::from_utf8_lossy(&out.stderr)),
        });
    }
    Ok(out.stdout)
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

/// 枚举远端 `origin/*` 分支名（不含 `HEAD`）；若尚未配置远端则回退枚举本地分支名。
pub fn list_remote_branches(repo: &Path) -> Result<Vec<String>> {
    let mut out = Vec::new();
    if let Ok(raw) = run(repo, &["for-each-ref", "--format=%(refname:short)", "refs/remotes/origin"]) {
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed == "origin" || trimmed == "origin/HEAD" {
                continue;
            }
            let name = trimmed.strip_prefix("origin/").unwrap_or(trimmed);
            if !name.is_empty() && name != "HEAD" && !out.iter().any(|x| x == name) {
                out.push(name.to_string());
            }
        }
    }
    if out.is_empty()
        && let Ok(raw) = run(repo, &["for-each-ref", "--format=%(refname:short)", "refs/heads"])
    {
        for line in raw.lines() {
            let name = line.trim();
            if !name.is_empty() && !out.iter().any(|x| x == name) {
                out.push(name.to_string());
            }
        }
    }
    Ok(out)
}

/// 判断提交 `older` 是否为 `newer` 的祖先（用于快进校验，防非快进强推覆盖）。
pub fn check_is_ancestor(repo: &Path, older: &str, newer: &str) -> Result<bool> {
    let out = run_raw(repo, &["merge-base", "--is-ancestor", older.trim(), newer.trim()])?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(GitError::Failed {
            args: format!("merge-base --is-ancestor {older} {newer}"),
            stderr: sanitize_stderr(&String::from_utf8_lossy(&out.stderr)),
        }),
    }
}

/// 零检出获取目标分支最新提交 SHA（40 位）与提交毫秒时间戳：
/// 若仓库配置了 `origin`，先执行 `git fetch --no-tags origin <branch>` 并读取 `refs/remotes/origin/<branch>`；
/// 若为无远端本地测试仓，则直接解析 `refs/heads/<branch>`。
pub fn fetch_branch_head(repo: &Path, branch: &str) -> Result<(String, i64)> {
    let br = branch.trim();
    valid_ref_name(br)?;
    let has_origin = run(repo, &["remote", "get-url", "origin"]).is_ok();
    let target_ref = if has_origin {
        let _ = run(repo, &["fetch", "--no-tags", "origin", br]);
        let remote_ref = format!("refs/remotes/origin/{br}");
        if run(repo, &["rev-parse", "--verify", "--quiet", &format!("{remote_ref}^{{commit}}")]).is_ok() {
            remote_ref
        } else {
            format!("refs/heads/{br}")
        }
    } else {
        format!("refs/heads/{br}")
    };
    let sha = run(repo, &["rev-parse", "--verify", &format!("{target_ref}^{{commit}}")])?;
    let secs: i64 = run(repo, &["show", "-s", "--format=%ct", &sha])
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(0);
    Ok((sha, secs.saturating_mul(1000)))
}

/// 零检出列出指定提交树中的所有相对文件路径。
pub fn list_tree_paths(repo: &Path, commit_ref: &str) -> Result<Vec<String>> {
    let raw = run(repo, &["ls-tree", "-r", "--name-only", commit_ref.trim()])?;
    Ok(raw
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect())
}

/// 零检出读取指定提交中的单个文本文件内容。
pub fn show_file_at_commit(repo: &Path, commit_ref: &str, rel_path: &str) -> Result<String> {
    let bytes = run_bytes(repo, &["show", &format!("{}:{rel_path}", commit_ref.trim())])?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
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

/// 工作区洁净度快照，用于自动归档前安全判定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeState {
    pub clean: bool,
    pub dirty_count: usize,
    pub in_progress_op: bool,
    pub branch: Option<String>,
}

/// 检测工作区是否存在未提交改动或进行中的合并/变基/拣选操作。
pub fn inspect_worktree(dir: &Path) -> Result<WorktreeState> {
    let porcelain = status_porcelain(dir)?;
    let dirty_count = porcelain.lines().filter(|l| !l.is_empty()).count();
    let git_dir_raw = run(dir, &["rev-parse", "--git-dir"])?;
    let git_dir = {
        let p = PathBuf::from(&git_dir_raw);
        if p.is_absolute() { p } else { dir.join(p) }
    };
    let in_progress_op = ["MERGE_HEAD", "REBASE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-merge", "rebase-apply"]
        .iter()
        .any(|marker| git_dir.join(marker).exists());
    let branch = current_branch(dir);
    Ok(WorktreeState {
        clean: dirty_count == 0 && !in_progress_op,
        dirty_count,
        in_progress_op,
        branch,
    })
}

pub fn branch_exists(repo: &Path, branch: &str) -> bool {
    valid_ref_name(branch).is_ok()
        && run(repo, &["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok()
}

/// 返回分支当前被哪个工作区检出（若未被任何工作区检出则返回 `None`）。
pub fn branch_worktree_path(repo: &Path, branch: &str) -> Result<Option<PathBuf>> {
    let list = run(repo, &["worktree", "list", "--porcelain", "-z"])?;
    let want = format!("branch refs/heads/{branch}");
    let mut cur: Option<PathBuf> = None;
    for line in list.split('\0') {
        if let Some(p) = line.strip_prefix("worktree ") {
            cur = Some(PathBuf::from(p));
        } else if line == want {
            return Ok(cur.take());
        }
    }
    Ok(None)
}

/// 从已保留的会话分支重建隔离 worktree（归档恢复用）；分支若已被用户手动删除则按基线或 HEAD 重建。
pub fn reattach_worktree(repo: &Path, dir: &Path, branch: &str, fallback_base: Option<&str>) -> Result<String> {
    valid_ref_name(branch)?;
    if dir.is_dir() && is_repo(dir) {
        return Ok(head_commit(dir).unwrap_or_default());
    }
    if dir.exists() {
        let is_empty_dir = dir.is_dir()
            && std::fs::read_dir(dir)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false);
        if is_empty_dir {
            let _ = std::fs::remove_dir(dir);
        } else {
            return Err(GitError::Invalid(format!(
                "目标工作区路径已存在非空目录，无法覆盖恢复：{}",
                dir.display()
            )));
        }
    }
    let _ = run(repo, &["worktree", "prune"]);
    if branch_exists(repo, branch) {
        if let Some(other) = branch_worktree_path(repo, branch)? {
            let other_canon = std::fs::canonicalize(&other).unwrap_or(other.clone());
            let dir_canon = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
            if other_canon != dir_canon {
                return Err(GitError::Invalid(format!(
                    "分支 {branch} 当前已在其他工作区（{}）检出，请先在对应目录切换分支后再恢复",
                    other.display()
                )));
            }
        }
        if let Some(p) = dir.parent() {
            std::fs::create_dir_all(p)?;
        }
        let d = dir.to_string_lossy();
        run(repo, &["worktree", "add", &d, branch])?;
        let head = head_commit(dir)
            .or_else(|| run(repo, &["rev-parse", &format!("refs/heads/{branch}")]).ok())
            .unwrap_or_default();
        return Ok(head);
    }
    // 分支已被用户手动清理时，优先按原基线（若仍在库中），否则按当前 HEAD 重建分支
    let base_valid = fallback_base
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|b| run(repo, &["rev-parse", "--verify", &format!("{b}^{{commit}}")]).is_ok());
    add_worktree_from(repo, dir, branch, base_valid)
}

/// 移除 worktree（有未提交改动或进行中的合并/变基时保留目录并返回 false；分支本身始终保留）。
pub fn remove_worktree(repo: &Path, dir: &Path, force: bool) -> Result<bool> {
    if !dir.exists() {
        let _ = run(repo, &["worktree", "prune"]);
        return Ok(true);
    }
    if !force && !inspect_worktree(dir)?.clean {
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

fn is_ancestor(cwd: &Path, ancestor: &str, descendant: &str) -> bool {
    run_raw(cwd, &["merge-base", "--is-ancestor", ancestor, descendant])
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn commit_exists(cwd: &Path, rev: &str) -> Option<String> {
    let r = rev.trim();
    if r.is_empty() {
        return None;
    }
    run(cwd, &["rev-parse", "--verify", &format!("{r}^{{commit}}")]).ok()
}

fn merge_base(cwd: &Path, a: &str, b: &str) -> Option<String> {
    run(cwd, &["merge-base", a, b]).ok().filter(|s| !s.is_empty())
}

/// 解析当前工作区实际有效的 Diff 基线提交，避免切换分支、变基、合并主干或拉取上游后
/// 将无关历史提交（例如数百个上游文件）误算入本任务改动统计。
pub fn resolve_diff_base(
    cwd: &Path,
    recorded_base: &str,
    expected_branch: Option<&str>,
    in_place: bool,
) -> String {
    let Some(head) = head_commit(cwd) else {
        return recorded_base.to_string();
    };
    let Some(base) = commit_exists(cwd, recorded_base) else {
        return head;
    };
    let cur_branch = current_branch(cwd);
    let expected = expected_branch.map(str::trim).filter(|s| !s.is_empty());
    let branch_switched = match (expected, cur_branch.as_deref()) {
        (Some(exp), Some(cur)) => exp != cur,
        _ => false,
    };

    // 直接改项目目录模式下用户切换了分支：旧分支上的基线不再适用，仅统计当前工作区未提交改动
    if in_place && branch_switched {
        return head;
    }

    if !is_ancestor(cwd, &base, &head) {
        // 基线已不在当前 HEAD 祖先链上（变基 / reset / 切换分支）：
        if in_place || branch_switched {
            return head;
        }
        // Worktree 变基到更新的主干：尝试找包含原基线（或默认主干）的分支并取 merge-base
        let mut candidates: Vec<String> = Vec::new();
        if let Ok(containing) = run(
            cwd,
            &[
                "for-each-ref",
                "--contains",
                &base,
                "--format=%(refname)",
                "refs/heads",
                "refs/remotes",
            ],
        ) {
            for r in containing.lines().map(str::trim).filter(|s| !s.is_empty() && !s.ends_with("/HEAD")) {
                if cur_branch.as_deref().is_some_and(|b| r == format!("refs/heads/{b}")) {
                    continue;
                }
                candidates.push(r.to_string());
            }
        }
        for fallback_ref in ["@{u}", "origin/HEAD", "refs/heads/main", "refs/heads/master", "refs/remotes/origin/main", "refs/remotes/origin/master"] {
            if commit_exists(cwd, fallback_ref).is_some() {
                candidates.push(fallback_ref.to_string());
            }
        }
        // 在所有候选主干分支中，挑选离 HEAD 最近（即提交距离最短）的 merge-base
        let mut best: Option<(i64, String)> = None;
        for cand in candidates {
            let Some(mb) = merge_base(cwd, &head, &cand) else { continue };
            if mb == base {
                continue;
            }
            let dist = run(cwd, &["rev-list", "--count", &format!("{mb}..HEAD")])
                .ok()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(i64::MAX);
            if best.as_ref().is_none_or(|(bd, _)| dist < *bd) {
                best = Some((dist, mb));
            }
        }
        return best.map(|(_, mb)| mb).unwrap_or(head);
    }

    let mut effective = base;

    // 1. 直接改项目目录模式下，若上游追踪分支已快进（例如用户执行了 git pull），推进基线至上游以避免把他人提交算入本任务
    if in_place
        && let Some(upstream) = commit_exists(cwd, "@{u}")
        && upstream != effective
        && is_ancestor(cwd, &effective, &upstream)
        && is_ancestor(cwd, &upstream, &head)
    {
        effective = upstream;
    }

    // 2. 若在基线之后合并过主干（最新一 parent 链上的合并提交 M，其第二父提交 M^2 包含原基线），
    //    说明 M^2 是被合入的主干新基线，推进至 M^2 可精确只保留本任务自身改动，排除合入主干带来的大量文件。
    if let Ok(merge_tip) = run(
        cwd,
        &["rev-list", "--merges", "--first-parent", "-n", "1", &format!("{effective}..HEAD")],
    ) {
        let m = merge_tip.trim();
        if !m.is_empty()
            && let Some(p2) = commit_exists(cwd, &format!("{m}^2"))
            && p2 != effective
            && is_ancestor(cwd, &effective, &p2)
        {
            effective = p2;
        }
    }

    effective
}

/// Git 规范空树对象哈希（用于首个提交无父提交时的全量增量 Diff 兜底基线）。
pub const EMPTY_TREE_SHA: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// 校验允许作为只读 Diff 基准/目标的修订表达式（允许提交哈希、分支、标签及 `~`/`^` 祖先写法，拒绝 `-` 选项注入与 `..` 范围拼接）。
pub(crate) fn valid_rev_spec(rev: &str) -> Result<()> {
    let r = rev.trim();
    if r.is_empty()
        || r.starts_with('-')
        || r.contains("..")
        || r.chars().any(|c| c.is_whitespace() || c.is_control() || ":?*[\\".contains(c))
    {
        return Err(GitError::Invalid(format!("非法提交引用：{rev}")));
    }
    Ok(())
}

/// 校验修订表达式并解析为规范提交哈希。
pub fn resolve_commit(cwd: &Path, rev: &str) -> Result<String> {
    valid_rev_spec(rev)?;
    let r = rev.trim();
    run(cwd, &["rev-parse", "--verify", &format!("{r}^{{commit}}")])
        .map_err(|_| GitError::Invalid(format!("无法解析提交引用：{r}")))
}

/// 校验修订表达式并解析为提交或树对象哈希（支持空树基线）。
pub fn resolve_commit_or_tree(cwd: &Path, rev: &str) -> Result<String> {
    valid_rev_spec(rev)?;
    let r = rev.trim();
    if r == EMPTY_TREE_SHA {
        return Ok(EMPTY_TREE_SHA.to_string());
    }
    run(cwd, &["rev-parse", "--verify", &format!("{r}^{{commit}}")])
        .or_else(|_| run(cwd, &["rev-parse", "--verify", &format!("{r}^{{tree}}")]))
        .map_err(|_| GitError::Invalid(format!("无法解析基线引用：{r}")))
}

fn validate_rel_diff_path(path: &str) -> Result<()> {
    if path.is_empty()
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.starts_with('-')
        || path.contains('\0')
        || path.split(['/', '\\']).any(|seg| seg == "..")
    {
        return Err(GitError::Invalid("非法路径".into()));
    }
    Ok(())
}

fn parse_diff_stat_bytes(names_raw: &[u8], nums_raw: &[u8]) -> Vec<FileStat> {
    let mut files: Vec<FileStat> = Vec::new();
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
        files.push(FileStat { path, status: code.to_string(), additions: 0, deletions: 0, binary: false });
    }

    let mut toks = nums_raw.split(|&b| b == 0);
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
            // `-z` 重命名/复制：`<add>\t<del>\t\0<old>\0<new>\0`
            let _old = toks.next();
            match toks.next() {
                Some(new_b) => String::from_utf8_lossy(new_b).into_owned(),
                None => continue,
            }
        } else {
            segs[2].to_string()
        };
        if let Some(f) = files.iter_mut().find(|f| f.path == path) {
            f.binary = segs[0] == "-";
            f.additions = segs[0].parse().unwrap_or(0);
            f.deletions = segs[1].parse().unwrap_or(0);
        }
    }
    files
}

/// 工作区相对基线（含未提交与未跟踪）的文件统计。使用 `-z` NUL 分隔解析，兼容中文与含空格路径。
pub fn diff_stat(cwd: &Path, base: &str) -> Result<Vec<FileStat>> {
    let names_raw = run_bytes(cwd, &["diff", "--no-ext-diff", "--relative", "--name-status", "-z", "-M", base, "--"])?;
    let nums_raw = run_bytes(cwd, &["diff", "--no-ext-diff", "--relative", "--numstat", "-z", "-M", base, "--"])?;
    let mut files = parse_diff_stat_bytes(&names_raw, &nums_raw);

    let seen: std::collections::HashSet<String> = files.iter().map(|f| f.path.clone()).collect();
    let untracked_raw = run_bytes(cwd, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    for path_b in untracked_raw.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let path = String::from_utf8_lossy(path_b).into_owned();
        if seen.contains(&path) {
            continue;
        }
        let full = cwd.join(&path);
        let (adds, binary) = match std::fs::read(&full) {
            Ok(b) if b.contains(&0) => (0, true),
            Ok(b) => (String::from_utf8_lossy(&b).lines().count() as i64, false),
            Err(_) => (0, false),
        };
        files.push(FileStat { path, status: "?".into(), additions: adds, deletions: 0, binary });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// 两个提交/树对象（`base` → `head`）之间的文件变更统计，不包含工作区未提交改动。
pub fn diff_stat_range(cwd: &Path, base: &str, head: &str) -> Result<Vec<FileStat>> {
    let names_raw = run_bytes(cwd, &["diff", "--no-ext-diff", "--relative", "--name-status", "-z", "-M", base, head, "--"])?;
    let nums_raw = run_bytes(cwd, &["diff", "--no-ext-diff", "--relative", "--numstat", "-z", "-M", base, head, "--"])?;
    let mut files = parse_diff_stat_bytes(&names_raw, &nums_raw);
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
    glance_with_context(cwd, base, None, false)
}

pub fn glance_with_context(cwd: &Path, base: &str, expected_branch: Option<&str>, in_place: bool) -> Result<Glance> {
    let effective = resolve_diff_base(cwd, base, expected_branch, in_place);
    let stat = diff_stat(cwd, &effective)?;
    Ok(Glance {
        branch: current_branch(cwd),
        files: stat.len(),
        additions: stat.iter().map(|f| f.additions).sum(),
        deletions: stat.iter().map(|f| f.deletions).sum(),
        commits: run(cwd, &["rev-list", "--count", "--no-merges", &format!("{effective}..HEAD")])?.parse().unwrap_or(0),
        last_commit: log(cwd, Some("HEAD"), 1, true)?.pop(),
    })
}

/// 单文件 unified diff（未跟踪文件以新增文件形式呈现）。
pub fn diff_file(cwd: &Path, base: &str, path: &str) -> Result<String> {
    validate_rel_diff_path(path)?;
    let tracked = run(cwd, &["ls-files", "--error-unmatch", "--", path]).is_ok()
        || run(cwd, &["cat-file", "-e", &format!("{base}:{path}")]).is_ok();
    if tracked {
        return run(cwd, &["diff", "--no-ext-diff", "--relative", "-M", base, "--", path]);
    }
    let out = run_raw(cwd, &["diff", "--no-ext-diff", "--no-index", "--", null_device(), path])?;
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// 工作区单文件 unified diff（相对 HEAD，包含暂存与未暂存改动；未跟踪或无 HEAD 时以新增文件呈现）。
pub fn working_diff_file(cwd: &Path, path: &str) -> Result<String> {
    if path.is_empty() || path.contains("..") || path.starts_with('/') {
        return Err(GitError::Invalid("非法路径".into()));
    }
    if let Some(head) = head_commit(cwd) {
        let tracked = run(cwd, &["ls-files", "--error-unmatch", "--", path]).is_ok()
            || run(cwd, &["cat-file", "-e", &format!("{head}:{path}")]).is_ok();
        if tracked {
            return run(cwd, &["diff", "--no-ext-diff", "--relative", "-M", "HEAD", "--", path]);
        }
    } else if run(cwd, &["ls-files", "--error-unmatch", "--", path]).is_ok() {
        // 尚无提交但已暂存：直接对空树求 diff
        let staged = run(cwd, &["diff", "--no-ext-diff", "--cached", "--", path]).unwrap_or_default();
        if !staged.is_empty() {
            return Ok(staged);
        }
    }
    let out = run_raw(cwd, &["diff", "--no-ext-diff", "--no-index", "--", null_device(), path])?;
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// 两个提交/树对象（`base` → `head`）之间的单文件 unified diff。
pub fn diff_file_range(cwd: &Path, base: &str, head: &str, path: &str) -> Result<String> {
    validate_rel_diff_path(path)?;
    run(cwd, &["diff", "--no-ext-diff", "--relative", "-M", base, head, "--", path])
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
    log_inner(repo, rev, limit, sessions, false)
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskReport {
    pub branch: Option<String>,
    pub files: Vec<FileStat>,
    pub commits: Vec<CommitInfo>,
    pub truncated: bool,
}

pub fn task_report(repo: &Path, base: &str) -> Result<TaskReport> {
    let mut commits = log_inner(repo, Some(&format!("{base}..HEAD")), 201, true, true)?;
    let truncated = commits.len() > 200;
    commits.truncate(200);
    Ok(TaskReport { branch: current_branch(repo), files: diff_stat(repo, base)?, commits, truncated })
}

fn log_inner(repo: &Path, rev: Option<&str>, limit: usize, sessions: bool, no_merges: bool) -> Result<Vec<CommitInfo>> {
    let n = format!("-n{}", limit.clamp(1, 2000));
    let hide: Vec<(String, String)> = SESSION_PREFIXES.iter().map(|p| (format!("--exclude={p}*"), format!("--exclude=*/{p}*"))).collect();
    let mut args = vec!["log", "--topo-order", "--decorate-refs=refs/heads", "--decorate-refs=refs/remotes", "--decorate-refs=refs/tags", "--format=%H%x09%P%x09%an%x09%ct%x09%D%x09%s", &n];
    if no_merges {
        args.push("--no-merges");
    }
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
    let raw = run_bytes(repo, &["status", "--porcelain=v2", "--branch", "-z"])?;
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
    let mut tokens = raw.split(|&b| b == 0).filter(|t| !t.is_empty());
    while let Some(tok_b) = tokens.next() {
        let line = String::from_utf8_lossy(tok_b);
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
        } else if let Some(rest) = line.strip_prefix("1 ") {
            // `1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>`
            let xy: Vec<char> = rest.chars().take(2).collect();
            if xy.first().is_some_and(|c| *c != '.') {
                s.staged += 1;
            }
            if xy.get(1).is_some_and(|c| *c != '.') {
                s.unstaged += 1;
            }
            let path = rest.splitn(8, ' ').nth(7).unwrap_or("").to_string();
            s.files.push((xy.iter().collect(), path));
        } else if let Some(rest) = line.strip_prefix("2 ") {
            // `2 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <X><score> <path>\0<origPath>\0`
            let xy: Vec<char> = rest.chars().take(2).collect();
            if xy.first().is_some_and(|c| *c != '.') {
                s.staged += 1;
            }
            if xy.get(1).is_some_and(|c| *c != '.') {
                s.unstaged += 1;
            }
            let path = rest.splitn(9, ' ').nth(8).unwrap_or("").to_string();
            let _orig_path = tokens.next();
            s.files.push((xy.iter().collect(), path));
        } else if let Some(rest) = line.strip_prefix("u ") {
            // `u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>`
            let path = rest.splitn(10, ' ').nth(9).unwrap_or("").to_string();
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

const UNDO_PREFIX: &str = "refs/devpulse/undo/";
const UNDO_AFTER_PREFIX: &str = "refs/devpulse/undo-after/";

fn parse_undo_ref(undo_ref: &str) -> Option<(&str, Option<&str>)> {
    let rest = undo_ref.strip_prefix(UNDO_PREFIX)?;
    if rest.is_empty() {
        return None;
    }
    match rest.split_once('/') {
        Some((ms, branch)) if !ms.is_empty() && !branch.is_empty() => Some((ms, Some(branch))),
        Some(_) => None,
        None => Some((rest, None)),
    }
}

/// 写撤销点：`refs/devpulse/undo/<ms>/<branch>`（游离 HEAD 时无分支后缀）→ 当前 HEAD。返回引用名。
pub fn create_undo_point(repo: &Path, label: &str) -> Result<String> {
    let head = head_commit(repo).ok_or_else(|| GitError::Invalid("仓库没有提交".into()))?;
    let ms = devpulse_core::ids::now_ms();
    let name = match current_branch(repo) {
        Some(branch) => format!("{UNDO_PREFIX}{ms}/{branch}"),
        None => format!("{UNDO_PREFIX}{ms}"),
    };
    run(repo, &["update-ref", "-m", label, &name, &head])?;
    Ok(name)
}

/// 记录操作完成后的预期 HEAD，撤销时核对当前 HEAD 未被后续提交推进。
fn record_undo_after(repo: &Path, undo_ref: &str, after_head: &str) {
    if let Some((ms, _)) = parse_undo_ref(undo_ref) {
        let after_ref = format!("{UNDO_AFTER_PREFIX}{ms}");
        let _ = run(repo, &["update-ref", &after_ref, after_head]);
    }
}

fn drop_undo_point(repo: &Path, undo_ref: &str) {
    let _ = run(repo, &["update-ref", "-d", undo_ref]);
    if let Some((ms, _)) = parse_undo_ref(undo_ref) {
        let _ = run(repo, &["update-ref", "-d", &format!("{UNDO_AFTER_PREFIX}{ms}")]);
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct OpResult {
    pub ok: bool,
    pub message: String,
    /// 可撤销的操作返回撤销点。
    pub undo_ref: Option<String>,
    /// 撤销点绑定的分支名（用于前端二次确认展示）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_branch: Option<String>,
    /// 撤销目标提交 SHA（操作前 HEAD）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_before: Option<String>,
    /// 操作完成后的预期 HEAD SHA。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_after: Option<String>,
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
        Self {
            ok: true,
            message: message.into(),
            undo_ref: None,
            undo_branch: None,
            undo_before: None,
            undo_after: None,
            conflicts: vec![],
            needs_force: false,
            details: vec![],
        }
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
    let before_head = head_commit(repo);
    let undo_branch = current_branch(repo);
    let undo = create_undo_point(repo, &format!("before merge {branch}"))?;
    let msg = message.map(str::to_string).unwrap_or_else(|| format!("Merge branch '{branch}'"));
    let out = run_raw(repo, &["merge", "--no-ff", "-m", &msg, branch])?;
    if out.status.success() {
        let after_head = head_commit(repo);
        if let Some(ref ah) = after_head {
            record_undo_after(repo, &undo, ah);
        }
        let (_, details) = commits_between(repo, &undo, "HEAD");
        return Ok(OpResult {
            ok: true,
            message: String::from_utf8_lossy(&out.stdout).lines().last().unwrap_or("合并完成").to_string(),
            undo_ref: Some(undo),
            undo_branch,
            undo_before: before_head,
            undo_after: after_head,
            conflicts: vec![],
            needs_force: false,
            details,
        });
    }
    let st = status(repo)?;
    if st.merging || !st.conflicted.is_empty() {
        let after_head = head_commit(repo);
        if let Some(ref ah) = after_head {
            record_undo_after(repo, &undo, ah);
        }
        return Ok(OpResult {
            ok: false,
            message: "合并产生冲突，请解决后提交，或中止合并".into(),
            undo_ref: Some(undo),
            undo_branch,
            undo_before: before_head,
            undo_after: after_head,
            conflicts: st.conflicted,
            needs_force: false,
            details: vec![],
        });
    }
    drop_undo_point(repo, &undo);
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

/// 删除仅重建分支；合并和拉取的撤销强校验当前分支与预期 HEAD，严禁跨分支或覆盖后续提交。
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
    let Some((ms, expected_branch)) = parse_undo_ref(undo_ref) else {
        return Err(GitError::Invalid("只能回到 DevPulse 创建的撤销点".into()));
    };
    let cur_branch = current_branch(repo);
    if let Some(exp_b) = expected_branch {
        if cur_branch.as_deref() != Some(exp_b) {
            let cur_desc = cur_branch.as_deref().unwrap_or("游离 HEAD");
            return Err(GitError::Invalid(format!(
                "无法撤销：该撤销点属于分支 {exp_b}，当前位于 {cur_desc}，已阻止跨分支重置"
            )));
        }
    }
    let target = run(repo, &["rev-parse", "--verify", undo_ref])?;
    let after_ref = format!("{UNDO_AFTER_PREFIX}{ms}");
    if let Ok(expected_after) = run(repo, &["rev-parse", "--verify", &after_ref]) {
        let cur_head = head_commit(repo).unwrap_or_default();
        if cur_head != expected_after {
            let cur_short = &cur_head[..8.min(cur_head.len())];
            let exp_short = &expected_after[..8.min(expected_after.len())];
            return Err(GitError::Invalid(format!(
                "无法撤销：当前分支在操作之后已有新提交（当前 {cur_short}，预期 {exp_short}），为避免丢失提交已阻止重置"
            )));
        }
    }
    let _ = run(repo, &["merge", "--abort"]);
    run(repo, &["reset", "--hard", &target])?;
    drop_undo_point(repo, undo_ref);
    let label = match cur_branch {
        Some(b) => format!("已将分支 {b} 撤销到 {}", &target[..8.min(target.len())]),
        None => format!("已撤销到 {}", &target[..8.min(target.len())]),
    };
    Ok(OpResult::done(label))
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
                undo_branch: None,
                undo_before: None,
                undo_after: None,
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
        undo_branch: Some(branch.to_string()),
        undo_before: Some(tip),
        undo_after: None,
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

#[derive(Debug, Clone, Serialize)]
pub struct PushTargetInfo {
    pub branch: Option<String>,
    pub remote_name: String,
    pub remote_url: Option<String>,
    pub upstream: Option<String>,
    pub remote_branch: Option<String>,
    pub ahead: i64,
    pub behind: i64,
    pub can_push: bool,
    pub reason: Option<String>,
}

/// 读取当前（或指定）分支的推送目标信息：远端名称、脱敏远端地址、目标分支与领先/落后提交数。
pub fn push_target_info(repo: &Path, branch: Option<&str>) -> Result<PushTargetInfo> {
    let st = status(repo)?;
    let cur = branch
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| st.branch.clone());

    let Some(b) = cur else {
        return Ok(PushTargetInfo {
            branch: None,
            remote_name: "origin".into(),
            remote_url: remote_url(repo),
            upstream: None,
            remote_branch: None,
            ahead: 0,
            behind: 0,
            can_push: false,
            reason: Some("当前处于游离 HEAD，请先切换到本地分支后再推送".into()),
        });
    };

    let configured_remote = run(repo, &["config", "--get", &format!("branch.{b}.remote")])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let upstream_remote = st
        .upstream
        .as_deref()
        .and_then(|u| u.split_once('/').map(|(r, _)| r.to_string()));
    let remote_name = configured_remote
        .or(upstream_remote)
        .or_else(|| {
            let remotes = run(repo, &["remote"]).ok()?;
            let mut list = remotes.lines().map(str::trim).filter(|s| !s.is_empty());
            let first = list.next()?.to_string();
            if first == "origin" || remotes.lines().any(|l| l.trim() == "origin") {
                Some("origin".to_string())
            } else {
                Some(first)
            }
        })
        .unwrap_or_else(|| "origin".into());

    let raw_remote_url = run(repo, &["remote", "get-url", &remote_name])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let has_remote = raw_remote_url.is_some();
    let remote_url = raw_remote_url.as_deref().and_then(|url| {
        let sanitized = devpulse_core::remote::sanitize_remote(url);
        if !sanitized.is_empty() {
            Some(sanitized)
        } else if !url.contains("://") && !url.contains('@') {
            // 本地目录远端（如 /path/to/repo.git）不含凭据，保留原路径供推送确认展示
            Some(url.to_string())
        } else {
            None
        }
    });

    let upstream = if st.branch.as_deref() == Some(b.as_str()) {
        st.upstream.clone()
    } else {
        run(repo, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", &format!("{b}@{{u}}")])
            .ok()
            .filter(|s| !s.is_empty())
    };
    let remote_branch = upstream
        .as_deref()
        .and_then(|u| u.split_once('/').map(|(_, rb)| rb.to_string()))
        .or_else(|| Some(b.clone()));

    let (ahead, behind) = if st.branch.as_deref() == Some(b.as_str()) {
        (st.ahead, st.behind)
    } else if let Some(ref up) = upstream {
        let counts = run(repo, &["rev-list", "--left-right", "--count", &format!("{b}...{up}")]).unwrap_or_default();
        let mut parts = counts.split_whitespace();
        let a = parts.next().and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
        let bh = parts.next().and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
        (a, bh)
    } else {
        let a = run(repo, &["rev-list", "--count", &b])
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        (a, 0)
    };

    let (can_push, reason) = if !has_remote {
        (false, Some(format!("未配置远端仓库（{remote_name}），请先添加 remote 再推送")))
    } else if head_commit(repo).is_none() {
        (false, Some("仓库还没有任何提交，无法推送".into()))
    } else {
        (true, None)
    };

    Ok(PushTargetInfo {
        branch: Some(b),
        remote_name,
        remote_url,
        upstream,
        remote_branch,
        ahead,
        behind,
        can_push,
        reason,
    })
}

/// 安全推送（严格禁止 force push / `+refspec` / 删除远端分支）。
pub fn safe_push(repo: &Path, remote: Option<&str>, branch: Option<&str>) -> Result<OpResult> {
    let info = push_target_info(repo, branch)?;
    let b = match branch {
        Some(raw) => {
            let t = raw.trim();
            if t.starts_with('+') || t.contains(':') || t.starts_with('-') {
                return Err(GitError::Invalid("禁止使用 force push 或自定义 refspec".into()));
            }
            valid_ref_name(t)?;
            t.to_string()
        }
        None => info
            .branch
            .clone()
            .ok_or_else(|| GitError::Invalid("当前不在分支上".into()))?,
    };
    let remote_name = match remote.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => {
            if r.starts_with('-') || r.starts_with('+') || r.contains(':') {
                return Err(GitError::Invalid(format!("非法远端名：{r}")));
            }
            valid_ref_name(r)?;
            r.to_string()
        }
        None => info.remote_name.clone(),
    };
    if run(repo, &["remote", "get-url", &remote_name]).is_err() {
        return Err(GitError::Invalid(format!("未找到远端仓库 {remote_name}")));
    }
    let refspec = format!("refs/heads/{b}:refs/heads/{b}");
    let out = run(repo, &["push", "--porcelain", "-u", &remote_name, &refspec])?;
    // 每个引用一行：`<标志>\t<源>:<目标>\t<摘要>`；`=` 无变化，`*` 新引用，空格为快进（摘要形如 `旧..新`）
    let line = out.lines().find_map(|l| {
        let mut p = l.splitn(3, '\t');
        Some((p.next()?, p.next()?, p.next()?))
    });
    Ok(match line {
        Some(("=", ..)) => OpResult::done(format!("{remote_name}/{b} 已是最新，没有需要推送的提交")),
        Some(("*", ..)) => OpResult::done(format!("已在远程新建分支 {remote_name}/{b}")),
        Some((_, _, sum)) if sum.contains("..") => {
            let (from, to) = sum
                .split_whitespace()
                .next()
                .and_then(|r| r.split_once(".."))
                .map(|(f, t)| (f, t.trim_start_matches('.')))
                .unwrap_or_default();
            let (n, details) = commits_between(repo, from, to);
            OpResult {
                details,
                ..OpResult::done(if n > 0 {
                    format!("已推送 {n} 个提交到 {remote_name}/{b}")
                } else {
                    format!("已推送到 {remote_name}/{b}")
                })
            }
        }
        _ => OpResult::done(format!("已推送到 {remote_name}/{b}")),
    })
}

pub fn push(repo: &Path, branch: Option<&str>) -> Result<OpResult> {
    safe_push(repo, None, branch)
}

pub fn pull(repo: &Path) -> Result<OpResult> {
    let before_head = head_commit(repo);
    let undo_branch = current_branch(repo);
    let undo = create_undo_point(repo, "before pull")?;
    if let Err(e) = run(repo, &["pull", "--ff-only"]) {
        drop_undo_point(repo, &undo);
        return Err(e);
    }
    let (n, details) = commits_between(repo, &undo, "HEAD");
    if n == 0 {
        // 没有变化就不留撤销点，免得界面提示“可撤销”
        drop_undo_point(repo, &undo);
        return Ok(OpResult::done("已是最新，没有新提交"));
    }
    let after_head = head_commit(repo);
    if let Some(ref ah) = after_head {
        record_undo_after(repo, &undo, ah);
    }
    let files = run(repo, &["diff", "--name-only", &undo, "HEAD"]).map(|s| s.lines().count()).unwrap_or(0);
    let summary = if files > 0 { format!("更新了 {n} 个提交，涉及 {files} 个文件") } else { format!("更新了 {n} 个提交") };
    Ok(OpResult {
        undo_ref: Some(undo),
        undo_branch,
        undo_before: before_head,
        undo_after: after_head,
        details,
        ..OpResult::done(summary)
    })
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

        assert!(task_report(&wt, &base).unwrap().commits.is_empty());
        commit_all(&wt, "feat: two").unwrap();
        let report = task_report(&wt, &base).unwrap();
        assert_eq!(report.commits.len(), 1);
        assert_eq!(report.commits[0].subject, "feat: two");
        assert_eq!(report.files.len(), 2);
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

    #[test]
    fn undo_rejects_cross_branch_and_subsequent_commits() {
        let repo = init_repo();
        let p = repo.path();
        create_branch(p, "feat", None).unwrap();
        checkout(p, "feat").unwrap();
        std::fs::write(p.join("f.txt"), "feat\n").unwrap();
        commit_all(p, "feat: add f").unwrap();

        checkout(p, "main").unwrap();
        let merged = merge(p, "feat", None).unwrap();
        assert!(merged.ok);
        let undo_ref = merged.undo_ref.clone().unwrap();
        assert_eq!(merged.undo_branch.as_deref(), Some("main"));
        assert!(merged.undo_before.is_some() && merged.undo_after.is_some());

        // 切到其他分支后必须拒绝撤销，绝不重置 feat
        checkout(p, "feat").unwrap();
        let feat_head = head_commit(p).unwrap();
        let err = undo_to(p, &undo_ref).unwrap_err().to_string();
        assert!(err.contains("属于分支 main"), "{err}");
        assert_eq!(head_commit(p).unwrap(), feat_head);

        // 切回 main 并新增提交后必须拒绝撤销，避免丢失新提交
        checkout(p, "main").unwrap();
        std::fs::write(p.join("after.txt"), "keep\n").unwrap();
        commit_all(p, "feat: after merge").unwrap();
        let main_after = head_commit(p).unwrap();
        let err2 = undo_to(p, &undo_ref).unwrap_err().to_string();
        assert!(err2.contains("已有新提交"), "{err2}");
        assert_eq!(head_commit(p).unwrap(), main_after);
    }

    #[test]
    fn handles_chinese_and_space_paths_in_status_and_diff() {
        let repo = init_repo();
        let p = repo.path();
        let base = head_commit(p).unwrap();
        let tracked_name = "文档 目录/测试 文件.txt";
        std::fs::create_dir_all(p.join("文档 目录")).unwrap();
        std::fs::write(p.join(tracked_name), "第一行\n").unwrap();
        commit_all(p, "feat: 中文带空格文件").unwrap();

        // 修改已跟踪中文带空格文件 + 新增未跟踪中文带空格文件
        std::fs::write(p.join(tracked_name), "第一行\n第二行\n").unwrap();
        let untracked_name = "说明 稿/新增 笔记.md";
        std::fs::create_dir_all(p.join("说明 稿")).unwrap();
        std::fs::write(p.join(untracked_name), "一\n二\n三\n").unwrap();

        let st = status(p).unwrap();
        assert!(st.files.iter().any(|(_, path)| path == tracked_name), "{:?}", st.files);
        assert!(st.files.iter().any(|(_, path)| path == "说明 稿/"), "{:?}", st.files);

        let stats = diff_stat(p, &base).unwrap();
        let t_stat = stats.iter().find(|f| f.path == tracked_name).expect("tracked Chinese path");
        assert_eq!(t_stat.additions, 2);
        let u_stat = stats.iter().find(|f| f.path == untracked_name).expect("untracked Chinese path");
        assert_eq!(u_stat.status, "?");
        assert_eq!(u_stat.additions, 3);

        let d = diff_file(p, &base, tracked_name).unwrap();
        assert!(d.contains("+第二行"), "{d}");
        let du = diff_file(p, &base, untracked_name).unwrap();
        assert!(du.contains("+三"), "{du}");
    }

    #[test]
    fn remove_and_reattach_worktree_preserves_branch_and_commits() {
        let repo = init_repo();
        let p = repo.path();
        let wt = p.join(".wt").join("restore-s1");
        let base = add_worktree(p, &wt, "devpulse/restore-s1").unwrap();

        // 干净工作区检测
        let ws = inspect_worktree(&wt).unwrap();
        assert!(ws.clean && ws.dirty_count == 0 && !ws.in_progress_op);
        assert_eq!(ws.branch.as_deref(), Some("devpulse/restore-s1"));

        // 有未提交改动时检测为脏，remove_worktree(false) 拒绝删除
        std::fs::write(wt.join("work.txt"), "saved work\n").unwrap();
        let ws_dirty = inspect_worktree(&wt).unwrap();
        assert!(!ws_dirty.clean && ws_dirty.dirty_count == 1);
        assert!(!remove_worktree(p, &wt, false).unwrap());
        assert!(wt.exists());

        // 提交后干净：释放 worktree，分支与提交完整保留
        commit_all(&wt, "feat: keep me on branch").unwrap();
        let tip = head_commit(&wt).unwrap();
        assert!(remove_worktree(p, &wt, false).unwrap());
        assert!(!wt.exists());
        assert!(branch_exists(p, "devpulse/restore-s1"));

        // 从保留分支重建 worktree，提交与文件内容完整恢复
        let restored_head = reattach_worktree(p, &wt, "devpulse/restore-s1", Some(&base)).unwrap();
        assert_eq!(restored_head, tip);
        assert!(wt.is_dir());
        assert_eq!(current_branch(&wt).as_deref(), Some("devpulse/restore-s1"));
        assert_eq!(std::fs::read_to_string(wt.join("work.txt")).unwrap(), "saved work\n");

        // 若分支已在主仓库检出，重建到其他路径必须明确拒绝
        assert!(remove_worktree(p, &wt, false).unwrap());
        checkout(p, "devpulse/restore-s1").unwrap();
        let err = reattach_worktree(p, &wt, "devpulse/restore-s1", Some(&base)).unwrap_err().to_string();
        assert!(err.contains("已在其他工作区"), "{err}");
    }

    #[test]
    fn resolve_diff_base_ignores_merged_mainline_and_in_place_branch_switch() {
        let repo = init_repo();
        let p = repo.path();
        let main_branch = current_branch(p).unwrap();

        // 场景 A：工作区从 base 拉出，随后主线新增大量文件（模拟 470 文件），工作区合并主线后只改了 1 个文件
        let wt_parent = tempdir::TempDir::new();
        let wt = wt_parent.path().join("merge-mainline");
        let recorded_base = add_worktree(p, &wt, "devpulse/merge-mainline").unwrap();

        // 主线提交 20 个新文件
        for i in 0..20 {
            std::fs::write(p.join(format!("main_bulk_{i}.txt")), format!("bulk line {i}\n")).unwrap();
        }
        commit_all(p, "chore: mainline bulk changes").unwrap();
        let main_tip = head_commit(p).unwrap();

        // worktree 先改 1 个自己的文件并提交，然后 merge 主线
        std::fs::write(wt.join("my_fix.txt"), "only my fix\n").unwrap();
        commit_all(&wt, "fix: single file change").unwrap();
        let mr = merge(&wt, &main_branch, None).unwrap();
        assert!(mr.ok, "merge mainline failed: {:?}", mr.message);

        // 原始 recorded_base 对比会误算主线的 20 个文件（共 21 个），修正基线后只应统计 1 个文件！
        let raw_stats = diff_stat(&wt, &recorded_base).unwrap();
        assert!(raw_stats.len() >= 21, "raw diff should include bulk files, got {}", raw_stats.len());

        let resolved = resolve_diff_base(&wt, &recorded_base, Some("devpulse/merge-mainline"), false);
        assert_eq!(resolved, main_tip, "合并主线后基线应前推到并入的主线尖端");
        let fixed_stats = diff_stat(&wt, &resolved).unwrap();
        assert_eq!(fixed_stats.len(), 1, "只应计入本任务修改的 1 个文件：{fixed_stats:?}");
        assert_eq!(fixed_stats[0].path, "my_fix.txt");

        let gl = glance_with_context(&wt, &recorded_base, Some("devpulse/merge-mainline"), false).unwrap();
        assert_eq!(gl.files, 1);
        assert_eq!(gl.additions, 1);
        assert_eq!(gl.commits, 1, "merge 提交本身不应计作任务新增提交");

        // 场景 B：InPlace 模式切分支后，不应把两分支间历史差异算作任务改动
        let in_place_base = recorded_base.clone();
        create_branch(p, "other-feature", None).unwrap();
        checkout(p, "other-feature").unwrap();
        std::fs::write(p.join("dirty_only.txt"), "hello\n").unwrap();
        let gl_ip = glance_with_context(p, &in_place_base, Some(&main_branch), true).unwrap();
        assert_eq!(gl_ip.files, 1, "InPlace 切分支后只应计入当前未提交改动");
        assert_eq!(gl_ip.additions, 1);
    }

    #[test]
    fn parses_git_versions_and_probes_missing_binary() {
        assert_eq!(parse_git_version("git version 2.47.1"), Some("2.47.1".into()));
        assert_eq!(
            parse_git_version("git version 2.46.0.windows.1"),
            Some("2.46.0".into())
        );
        assert_eq!(
            parse_git_version("git version 2.39.5 (Apple Git-154)"),
            Some("2.39.5".into())
        );
        assert_eq!(parse_git_version("not a version"), None);

        let missing = probe_binary(Path::new("/nonexistent-devpulse-git-bin"));
        assert!(!missing.ok);
        assert!(missing.error.as_deref().unwrap_or("").contains("无法启动 Git"));

        let live = probe();
        assert!(live.found && live.ok, "测试环境应已安装 Git: {live:?}");
        assert!(live.version.is_some());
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
