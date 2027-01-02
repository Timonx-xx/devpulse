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
    /// Windows 下本机 Git `core.longpaths` 是否已启用（非 Windows 平台为 `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longpaths_enabled: Option<bool>,
    /// Windows 下 `core.longpaths` 状态：`enabled` / `auto_enabled` / `disabled` / `unset`（非 Windows 为 `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longpaths_state: Option<String>,
}

/// Windows Git `core.longpaths` 探测/自动开启结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LongPathsOutcome {
    pub enabled: bool,
    pub state: &'static str,
    pub error: Option<String>,
}

#[cfg_attr(not(windows), allow(dead_code))]
fn read_git_bool_config(bin: &Path, scope_flag: &str, key: &str, envs: &[(&str, &str)]) -> Option<bool> {
    let mut cmd = std::process::Command::new(bin);
    cmd.args(["config", scope_flag, "--get", "--bool", key])
        .current_dir(std::env::temp_dir())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env("PATH", tool_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = quiet_std(&mut cmd).output().ok()?;
    if !out.status.success() {
        return None;
    }
    match String::from_utf8_lossy(&out.stdout).trim() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn enable_global_longpaths_with(bin: &Path, envs: &[(&str, &str)]) -> Result<()> {
    let mut cmd = std::process::Command::new(bin);
    cmd.args(["config", "--global", "core.longpaths", "true"])
        .current_dir(std::env::temp_dir())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env("PATH", tool_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = quiet_std(&mut cmd).output()?;
    if !out.status.success() {
        return Err(GitError::Failed {
            args: "config --global core.longpaths true".into(),
            stderr: sanitize_stderr(&String::from_utf8_lossy(&out.stderr)),
        });
    }
    Ok(())
}

/// 检查并在未显式配置时默认开启全局 `core.longpaths = true`（尊重用户在 `--global` 中显式设为 `false` 的选择）。
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn ensure_default_longpaths_with(bin: &Path, envs: &[(&str, &str)]) -> LongPathsOutcome {
    match read_git_bool_config(bin, "--global", "core.longpaths", envs) {
        Some(true) => {
            return LongPathsOutcome {
                enabled: true,
                state: "enabled",
                error: None,
            };
        }
        Some(false) => {
            return LongPathsOutcome {
                enabled: false,
                state: "disabled",
                error: None,
            };
        }
        None => {}
    }
    if read_git_bool_config(bin, "--system", "core.longpaths", envs) == Some(true) {
        return LongPathsOutcome {
            enabled: true,
            state: "enabled",
            error: None,
        };
    }
    match enable_global_longpaths_with(bin, envs) {
        Ok(()) => {
            if read_git_bool_config(bin, "--global", "core.longpaths", envs) == Some(true) {
                LongPathsOutcome {
                    enabled: true,
                    state: "auto_enabled",
                    error: None,
                }
            } else {
                LongPathsOutcome {
                    enabled: false,
                    state: "unset",
                    error: Some("已执行 git config --global core.longpaths true，但复读未生效".into()),
                }
            }
        }
        Err(e) => LongPathsOutcome {
            enabled: false,
            state: "unset",
            error: Some(e.to_string()),
        },
    }
}

/// 显式执行 `git config --global core.longpaths true`（供首装引导 / 环境自检中心一键开启按钮调用）。
pub fn enable_global_longpaths() -> Result<()> {
    let bin = git_bin()?;
    enable_global_longpaths_with(&bin, &[])
}

/// Windows 启动期自动检查并在未配置时默认开启 Git `core.longpaths = true`；非 Windows 平台返回 `None`。
pub fn ensure_windows_git_longpaths() -> Option<LongPathsOutcome> {
    #[cfg(windows)]
    {
        let bin = find_tool("git")?;
        Some(ensure_default_longpaths_with(&bin, &[]))
    }
    #[cfg(not(windows))]
    {
        None
    }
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
            longpaths_enabled: None,
            longpaths_state: None,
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
                #[cfg(windows)]
                let (longpaths_enabled, longpaths_state) = {
                    let lp = ensure_default_longpaths_with(bin, &[]);
                    (Some(lp.enabled), Some(lp.state.to_string()))
                };
                #[cfg(not(windows))]
                let (longpaths_enabled, longpaths_state) = (None, None);
                GitProbe {
                    found: true,
                    ok: true,
                    version,
                    raw_output: Some(stdout),
                    error: None,
                    longpaths_enabled,
                    longpaths_state,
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
                    longpaths_enabled: None,
                    longpaths_state: None,
                }
            }
        }
        Err(e) => GitProbe {
            found: true,
            ok: false,
            version: None,
            raw_output: None,
            error: Some(format!("无法启动 Git：{e}")),
            longpaths_enabled: None,
            longpaths_state: None,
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
    // Git for Windows 会把 canonicalize 返回的扩展路径前缀 `\\?\` 转为无效的 `//?/C:/...`，
    // 同时默认受限于 260 字符 MAX_PATH（即使开启 core.longpaths，CreateProcessW 的 lpCurrentDirectory
    // 在未开启系统注册表 LongPathsEnabled 时仍拒绝 >= 260 字符 cwd）。
    // 此处统一启用 core.longpaths=true、对长 cwd 自动解析短路径/临时 NTFS 联接点，并对参数剥离 verbatim 前缀。
    #[cfg(windows)]
    cmd.args(["-c", "core.longpaths=true"]);
    #[cfg(windows)]
    let clean_cwd = crate::storage::clean_path(cwd);
    #[cfg(windows)]
    let cwd_guard = crate::win_longpath::resolve_short_dir(&clean_cwd);
    #[cfg(windows)]
    let effective_cwd = cwd_guard.path();
    #[cfg(not(windows))]
    let effective_cwd = cwd;
    #[cfg(windows)]
    let args = args.iter().map(|&arg| {
        if arg.starts_with(r"\\?\") || arg.starts_with("//?/") {
            std::borrow::Cow::Owned(std::ffi::OsString::from(crate::storage::strip_verbatim_prefix(arg)))
        } else {
            std::borrow::Cow::Borrowed(std::ffi::OsStr::new(arg))
        }
    });
    cmd.args(["-c", "core.quotepath=false"])
        .args(args)
        .current_dir(effective_cwd)
        .env("PATH", tool_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = quiet_std(&mut cmd).output()?;
    #[cfg(windows)]
    drop(cwd_guard);
    Ok(out)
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

fn run_with_stdin(cwd: &Path, args: &[&str], input: &[u8]) -> Result<String> {
    use std::io::Write;
    let mut cmd = std::process::Command::new(git_bin()?);
    #[cfg(windows)]
    cmd.args(["-c", "core.longpaths=true"]);
    #[cfg(windows)]
    let clean_cwd = crate::storage::clean_path(cwd);
    #[cfg(windows)]
    let cwd_guard = crate::win_longpath::resolve_short_dir(&clean_cwd);
    #[cfg(windows)]
    let effective_cwd = cwd_guard.path();
    #[cfg(not(windows))]
    let effective_cwd = cwd;
    cmd.args(["-c", "core.quotepath=false"])
        .args(args)
        .current_dir(effective_cwd)
        .env("PATH", tool_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = quiet_std(&mut cmd).spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input);
    }
    let out = child.wait_with_output()?;
    #[cfg(windows)]
    drop(cwd_guard);
    if !out.status.success() {
        return Err(GitError::Failed {
            args: args.join(" "),
            stderr: sanitize_stderr(&String::from_utf8_lossy(&out.stderr)),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

pub fn is_repo(path: &Path) -> bool {
    run(path, &["rev-parse", "--is-inside-work-tree"]).map(|s| s == "true").unwrap_or(false)
}

pub fn toplevel(path: &Path) -> Result<PathBuf> {
    #[cfg(windows)]
    {
        let clean = crate::storage::clean_path(path);
        let guard = crate::win_longpath::resolve_short_dir(&clean);
        let raw = run(guard.path(), &["rev-parse", "--show-toplevel"])?;
        let restored = match guard.alias_mapping() {
            Some((alias, real)) => crate::win_longpath::rewrite_alias_prefix(&raw, alias, real),
            None => raw,
        };
        Ok(PathBuf::from(restored))
    }
    #[cfg(not(windows))]
    {
        Ok(PathBuf::from(run(path, &["rev-parse", "--show-toplevel"])?))
    }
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

/// 当 `worktree add` 经由短路径/临时 NTFS 联接点创建长路径 worktree 后，将双向指针
/// （`<dir>/.git` 中的 `gitdir:` 与 `<repo>/.git/worktrees/<name>/gitdir`）统一回写为真实路径，
/// 确保释放临时联接点后 `git worktree list` / `prune` / 后续 git 操作保持完整一致。
pub(crate) fn sync_worktree_gitdir_backpointers(
    repo: &Path,
    dir: &Path,
    repo_alias: Option<(&Path, &Path)>,
) {
    let clean_dir = crate::storage::clean_path(dir);
    let clean_repo = crate::storage::clean_path(repo);
    let dot_git_path = devpulse_core::store::prepare_long_fs_path(&clean_dir.join(".git"));
    let Ok(dot_git_raw) = std::fs::read_to_string(&dot_git_path) else {
        return;
    };
    let Some(gitdir_raw) = dot_git_raw
        .lines()
        .find_map(|l| l.trim().strip_prefix("gitdir:"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return;
    };

    let restored_admin = match repo_alias {
        Some((alias, real)) => crate::win_longpath::rewrite_alias_prefix(gitdir_raw, alias, real),
        None => gitdir_raw.to_string(),
    };
    let admin_dir_path = {
        let p = PathBuf::from(&restored_admin);
        if p.is_absolute() {
            p
        } else {
            clean_repo.join(p)
        }
    };
    if restored_admin != gitdir_raw {
        let _ = std::fs::write(&dot_git_path, format!("gitdir: {}\n", restored_admin.replace('\\', "/")));
    }

    let admin_gitdir_file = devpulse_core::store::prepare_long_fs_path(&admin_dir_path.join("gitdir"));
    if admin_gitdir_file.is_file() {
        let real_dot_git_fwd = format!("{}/.git\n", clean_dir.to_string_lossy().replace('\\', "/").trim_end_matches('/'));
        let _ = std::fs::write(&admin_gitdir_file, real_dot_git_fwd);
    }
}

/// 基于指定引用（分支 / `origin/<branch>` / 提交哈希，空则用 `HEAD`）新建隔离 worktree。返回解析后的基线提交哈希。
pub fn add_worktree_from(repo: &Path, dir: &Path, branch: &str, base_ref: Option<&str>) -> Result<String> {
    let target = base_ref.map(str::trim).filter(|s| !s.is_empty());
    if let Some(r) = target {
        valid_ref_name(r)?;
    }
    let repo_guard = crate::win_longpath::resolve_short_dir(repo);
    let effective_repo = repo_guard.path();
    let base = match target {
        Some(r) => run(effective_repo, &["rev-parse", "--verify", &format!("{r}^{{commit}}")]).map_err(|_| {
            GitError::Invalid(format!("无法定位基准引用 {r}，请先获取远端或改用当前分支"))
        })?,
        None => head_commit(effective_repo).ok_or_else(|| {
            GitError::Invalid("仓库还没有任何提交，无法创建隔离工作区；请先提交一次或改用“直接改项目目录”".into())
        })?,
    };
    if let Some(p) = dir.parent() {
        std::fs::create_dir_all(devpulse_core::store::prepare_long_fs_path(p))?;
    }
    let clean_dir = crate::storage::clean_path(dir);
    let parent_guard = if cfg!(windows) && crate::win_longpath::needs_windows_short_alias(&clean_dir) {
        clean_dir.parent().map(crate::win_longpath::resolve_short_dir_forced)
    } else {
        None
    };
    let effective_dir = match (parent_guard.as_ref(), clean_dir.file_name()) {
        (Some(pg), Some(leaf)) => pg.path().join(leaf),
        _ => clean_dir.clone(),
    };
    let d = effective_dir.to_string_lossy();
    // 先清理失效/残留的 worktree 登记记录，避免历史删除或移动的 worktree 元数据阻断新建
    let _ = run(effective_repo, &["worktree", "prune"]);
    run(effective_repo, &["worktree", "add", "-b", branch, &d, &base])?;
    if parent_guard.as_ref().is_some_and(|g| g.alias_mapping().is_some())
        || repo_guard.alias_mapping().is_some()
    {
        sync_worktree_gitdir_backpointers(repo, &clean_dir, repo_guard.alias_mapping());
    }
    drop(parent_guard);
    drop(repo_guard);
    Ok(base)
}

/// 隔离工作区预检建议的最低磁盘可用空间（256 MiB）。
pub const MIN_WORKTREE_FREE_DISK_BYTES: u64 = 256 * 1024 * 1024;

/// 判断分支名是否属于常见受保护主干/发布分支（用于在自动降级或直接改原目录时加强保护提醒）。
pub fn is_protected_branch(branch: Option<&str>) -> bool {
    let Some(raw) = branch.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let low = raw.to_ascii_lowercase();
    matches!(
        low.as_str(),
        "main" | "master" | "develop" | "dev" | "prod" | "production" | "trunk" | "staging"
    ) || low.starts_with("release/")
        || low.starts_with("release-")
        || low.starts_with("hotfix/")
        || low.starts_with("prod/")
        || low.starts_with("production/")
}

/// 生成降级或直接改原项目目录时的分支保护提示文案，返回 `(是否受保护分支, 提示文案)`。
pub fn format_branch_protection_notice(branch: Option<&str>) -> (bool, String) {
    let clean = branch.map(str::trim).filter(|s| !s.is_empty());
    let protected = is_protected_branch(clean);
    let notice = match (clean, protected) {
        (Some(b), true) => format!(
            "分支保护提醒：当前直接在受保护分支「{b}」的原项目目录修改（无独立工作区隔离）；严禁擅自切/删分支、git push 或改写历史，建议先切出开发分支或在提交前逐项核对改动。"
        ),
        (Some(b), false) => format!(
            "分支保护提醒：当前直接在原项目目录的「{b}」分支修改，与你本地工作区共用文件；Agent 已被约束严禁擅自切/合/删分支或 git push，提交前请核对改动。"
        ),
        (None, _) => {
            "目录保护提醒：当前直接在原项目目录修改（无独立工作区隔离）；Agent 已被约束严禁擅自切分支或执行破坏性 Git 操作，修改后请及时核对文件变更。"
                .into()
        }
    };
    (protected, notice)
}

/// 从 `git --version` 文本中解析 `(major, minor)`，用于判定是否支持 `git worktree`（需 >= 2.5）。
fn parse_git_major_minor(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.trim().split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    Some((major, minor))
}

/// 查询路径所在卷的可用磁盘字节数（跨平台零额外 crate 依赖；查询失败返回 `None` 不误拦截）。
pub fn available_disk_bytes(path: &Path) -> Option<u64> {
    let existing = path.ancestors().find(|p| p.exists())?;
    let clean = crate::storage::clean_path(existing);
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetDiskFreeSpaceExW(
                lpDirectoryName: *const u16,
                lpFreeBytesAvailableToCaller: *mut u64,
                lpTotalNumberOfBytes: *mut u64,
                lpTotalNumberOfFreeBytes: *mut u64,
            ) -> i32;
        }
        let prepared = devpulse_core::store::prepare_long_fs_path(&clean);
        let wide: Vec<u16> = prepared.to_string_lossy().encode_utf16().chain(Some(0)).collect();
        let mut free_avail: u64 = 0;
        let mut total: u64 = 0;
        let mut total_free: u64 = 0;
        // SAFETY: `wide` 为 NUL 结尾有效 UTF-16，三个输出指针均为有效本地 u64。
        let ok = unsafe {
            GetDiskFreeSpaceExW(wide.as_ptr(), &mut free_avail, &mut total, &mut total_free)
        };
        if ok != 0 { Some(free_avail) } else { None }
    }
    #[cfg(not(windows))]
    {
        let mut cmd = std::process::Command::new("df");
        cmd.args(["-Pk"])
            .arg(&clean)
            .env("LC_ALL", "C")
            .stdin(Stdio::null());
        let out = quiet_std(&mut cmd).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        // POSIX `df -Pk` 输出第二行（或末行）字段：Filesystem 1024-blocks Used Available Capacity Mounted
        let line = stdout.lines().rev().find(|l| !l.trim().is_empty())?;
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            return None;
        }
        let avail_kib = cols[3].parse::<u64>().ok()?;
        avail_kib.checked_mul(1024)
    }
}

fn resolve_git_dir_path(repo: &Path, flag: &str) -> Option<PathBuf> {
    let raw = run(repo, &["rev-parse", flag]).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = PathBuf::from(trimmed);
    Some(if p.is_absolute() {
        crate::storage::clean_path(&p)
    } else {
        crate::storage::clean_path(&repo.join(p))
    })
}

fn collect_git_lock_files(repo: &Path, git_dir: Option<&Path>, common_dir: Option<&Path>) -> Vec<String> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for d in [git_dir, common_dir].into_iter().flatten() {
        if !dirs.iter().any(|x| x == d) {
            dirs.push(d.to_path_buf());
        }
    }
    let mut found: Vec<String> = Vec::new();
    let mut record = |p: &Path| {
        let label = p
            .strip_prefix(repo)
            .map(|rel| rel.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| crate::storage::display_path(p));
        if !found.iter().any(|x| x == &label) {
            found.push(label);
        }
    };
    const TOP_LOCKS: &[&str] = &[
        "index.lock",
        "HEAD.lock",
        "packed-refs.lock",
        "config.lock",
        "shallow.lock",
    ];
    for dir in &dirs {
        for name in TOP_LOCKS {
            let p = dir.join(name);
            if devpulse_core::store::prepare_long_fs_path(&p).exists() {
                record(&p);
            }
        }
        // 检查 refs/heads 与 refs/heads/devpulse 下的分支锁文件
        for sub in ["refs/heads", "refs/heads/devpulse", "worktrees"] {
            let sub_dir = dir.join(sub);
            if let Ok(rd) = std::fs::read_dir(devpulse_core::store::prepare_long_fs_path(&sub_dir)) {
                for entry in rd.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.ends_with(".lock") {
                        record(&entry.path());
                    }
                }
            }
        }
    }
    found
}

fn probe_dir_writable(dir: &Path) -> std::result::Result<(), String> {
    let probe_target = if devpulse_core::store::prepare_long_fs_path(dir).exists() {
        dir.to_path_buf()
    } else {
        let Some(anc) = dir.ancestors().find(|p| devpulse_core::store::prepare_long_fs_path(p).exists()) else {
            return Err(format!("目录及上级路径不存在：{}", crate::storage::display_path(dir)));
        };
        anc.to_path_buf()
    };
    let prepared_dir = devpulse_core::store::prepare_long_fs_path(&probe_target);
    if !prepared_dir.is_dir() {
        return Err(format!("目标路径不是目录：{}", crate::storage::display_path(&probe_target)));
    }
    let probe_file = prepared_dir.join(format!(".devpulse-wt-probe-{}", devpulse_core::ids::new_id()));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe_file) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe_file);
            Ok(())
        }
        Err(e) => Err(format!("{}：{e}", crate::storage::display_path(&probe_target))),
    }
}

/// 绑定目录与建任务兜底通用的独立工作区（git worktree）可用性预检。
/// 依次检查：Git/worktree 支持、锁文件残留、路径读写权限、磁盘余量；不可用时给出降级原因与分支保护提示。
pub fn preflight_worktree(repo: &Path, worktrees_root: &Path) -> devpulse_core::model::WorktreePreflight {
    preflight_worktree_with_min_free_bytes(repo, worktrees_root, MIN_WORKTREE_FREE_DISK_BYTES)
}

/// 可配置最低可用磁盘阈值的独立工作区预检（便于回归测试覆盖低磁盘场景）。
pub fn preflight_worktree_with_min_free_bytes(
    repo: &Path,
    worktrees_root: &Path,
    min_free_bytes: u64,
) -> devpulse_core::model::WorktreePreflight {
    use devpulse_core::model::{WorkspaceMode, WorktreePreflight, WorktreePreflightCheck};

    let checked_at = devpulse_core::ids::now_ms();
    let mut checks: Vec<WorktreePreflightCheck> = Vec::with_capacity(4);
    let mut suggestions: Vec<String> = Vec::new();
    let mut add_suggestion = |s: String| {
        if !suggestions.iter().any(|x| x == &s) {
            suggestions.push(s);
        }
    };

    let clean_repo = crate::storage::clean_path(repo);
    let mut git_dir: Option<PathBuf> = None;
    let mut common_dir: Option<PathBuf> = None;
    let mut branch: Option<String> = None;
    let mut is_valid_git_worktree = false;

    // 1. Git 与 worktree 支持度检查
    let git_probe = probe();
    if !git_probe.ok {
        let raw = git_probe.error.clone().or(git_probe.raw_output.clone());
        checks.push(WorktreePreflightCheck {
            id: "worktree_support".into(),
            label: "Git 与 worktree 支持".into(),
            ok: false,
            detail: "本机未检测到可用 Git，无法创建隔离工作区".into(),
            raw_error: raw,
        });
        add_suggestion("安装或修复本机 Git 后点击「重新检测」".into());
    } else if git_probe
        .version
        .as_deref()
        .and_then(parse_git_major_minor)
        .is_some_and(|(maj, min)| maj < 2 || (maj == 2 && min < 5))
    {
        let ver = git_probe.version.clone().unwrap_or_default();
        checks.push(WorktreePreflightCheck {
            id: "worktree_support".into(),
            label: "Git 与 worktree 支持".into(),
            ok: false,
            detail: format!("本机 Git 版本过旧（{ver}），需要 Git >= 2.5 才支持隔离工作区"),
            raw_error: git_probe.raw_output,
        });
        add_suggestion("升级本机 Git 至 2.5 以上版本后点击「重新检测」".into());
    } else if !devpulse_core::store::prepare_long_fs_path(&clean_repo).is_dir() {
        checks.push(WorktreePreflightCheck {
            id: "worktree_support".into(),
            label: "Git 与 worktree 支持".into(),
            ok: false,
            detail: format!("项目目录不存在：{}", crate::storage::display_path(&clean_repo)),
            raw_error: None,
        });
        add_suggestion("请重新选择有效的本地项目目录".into());
    } else {
        match run(&clean_repo, &["rev-parse", "--is-inside-work-tree"]) {
            Ok(out) if out.trim() == "true" => {
                branch = current_branch(&clean_repo);
                git_dir = resolve_git_dir_path(&clean_repo, "--git-dir");
                common_dir = resolve_git_dir_path(&clean_repo, "--git-common-dir");
                let is_bare = run(&clean_repo, &["rev-parse", "--is-bare-repository"])
                    .map(|s| s.trim() == "true")
                    .unwrap_or(false);
                if is_bare {
                    checks.push(WorktreePreflightCheck {
                        id: "worktree_support".into(),
                        label: "Git 与 worktree 支持".into(),
                        ok: false,
                        detail: "当前目录是裸仓库（bare repo），不支持默认工作区隔离流程".into(),
                        raw_error: None,
                    });
                } else if head_commit(&clean_repo).is_none() {
                    checks.push(WorktreePreflightCheck {
                        id: "worktree_support".into(),
                        label: "Git 与 worktree 支持".into(),
                        ok: false,
                        detail: "当前 Git 仓库还没有任何提交（空仓库），无法基于 HEAD 建立隔离工作区".into(),
                        raw_error: Some("fatal: ambiguous argument 'HEAD': unborn branch".into()),
                    });
                    add_suggestion("先在仓库做一次初始提交后点击「重新检测」，或直接使用原目录修改".into());
                } else if let Err(e) = run(&clean_repo, &["worktree", "list", "--porcelain"]) {
                    checks.push(WorktreePreflightCheck {
                        id: "worktree_support".into(),
                        label: "Git 与 worktree 支持".into(),
                        ok: false,
                        detail: "当前仓库执行 git worktree 失败，无法创建隔离工作区".into(),
                        raw_error: Some(e.to_string()),
                    });
                    add_suggestion("查看原始报错修复仓库元数据后点击「重新检测」".into());
                } else if branch_exists(&clean_repo, "devpulse") {
                    checks.push(WorktreePreflightCheck {
                        id: "worktree_support".into(),
                        label: "Git 与 worktree 支持".into(),
                        ok: false,
                        detail: "仓库已存在名为 devpulse 的本地分支，与隔离工作区分支前缀 devpulse/* 冲突".into(),
                        raw_error: Some("refs/heads/devpulse conflicts with refs/heads/devpulse/<id>".into()),
                    });
                    add_suggestion("重命名或删除本地分支 devpulse 后点击「重新检测」".into());
                } else {
                    is_valid_git_worktree = true;
                    let ver_label = git_probe
                        .version
                        .as_deref()
                        .map(|v| format!("Git {v} 支持隔离工作区"))
                        .unwrap_or_else(|| "支持隔离工作区".into());
                    checks.push(WorktreePreflightCheck {
                        id: "worktree_support".into(),
                        label: "Git 与 worktree 支持".into(),
                        ok: true,
                        detail: ver_label,
                        raw_error: None,
                    });
                }
            }
            Ok(_) => {
                checks.push(WorktreePreflightCheck {
                    id: "worktree_support".into(),
                    label: "Git 与 worktree 支持".into(),
                    ok: false,
                    detail: "当前目录不是有效 Git 工作树，无法创建隔离工作区".into(),
                    raw_error: None,
                });
            }
            Err(e) => {
                let raw = e.to_string();
                let low = raw.to_ascii_lowercase();
                if low.contains("dubious ownership") {
                    checks.push(WorktreePreflightCheck {
                        id: "worktree_support".into(),
                        label: "Git 与 worktree 支持".into(),
                        ok: false,
                        detail: "Git 安全策略拒绝访问该仓库（目录所有者不匹配 / safe.directory）".into(),
                        raw_error: Some(raw),
                    });
                    add_suggestion(format!(
                        "执行 git config --global --add safe.directory \"{}\" 后点击「重新检测」",
                        crate::storage::display_path(&clean_repo)
                    ));
                } else {
                    checks.push(WorktreePreflightCheck {
                        id: "worktree_support".into(),
                        label: "Git 与 worktree 支持".into(),
                        ok: false,
                        detail: "当前目录不是 Git 仓库（缺少 .git），无法创建隔离工作区".into(),
                        raw_error: Some(raw),
                    });
                    add_suggestion("若需要隔离副本，请在仓库根目录执行 git init 并提交一次，或改选包含 .git 的目录".into());
                }
            }
        }
    }

    // 2. 仓库锁文件检查
    if git_dir.is_some() || common_dir.is_some() {
        let locks = collect_git_lock_files(&clean_repo, git_dir.as_deref(), common_dir.as_deref());
        if locks.is_empty() {
            checks.push(WorktreePreflightCheck {
                id: "lock_files".into(),
                label: "仓库锁文件".into(),
                ok: true,
                detail: "未发现残留锁文件".into(),
                raw_error: None,
            });
        } else {
            let joined = locks.join("、");
            checks.push(WorktreePreflightCheck {
                id: "lock_files".into(),
                label: "仓库锁文件".into(),
                ok: false,
                detail: format!("检测到仓库锁文件残留（{joined}），Git 暂时无法创建隔离工作区"),
                raw_error: Some(format!("lock files: {}", locks.join(", "))),
            });
            add_suggestion(format!(
                "确认无其他 Git 进程占用后，清理 {joined} 并点击「重新检测」"
            ));
        }
    } else {
        checks.push(WorktreePreflightCheck {
            id: "lock_files".into(),
            label: "仓库锁文件".into(),
            ok: true,
            detail: "跳过（非 Git 仓库）".into(),
            raw_error: None,
        });
    }

    // 3. 路径读写权限检查（仓库 .git 管理目录 + 执行区 worktrees 目录）
    let mut perm_errors: Vec<String> = Vec::new();
    let mut perm_raws: Vec<String> = Vec::new();
    if is_valid_git_worktree {
        if let Some(ref cdir) = common_dir {
            if let Err(e) = probe_dir_writable(cdir) {
                perm_errors.push("仓库 .git 目录不可写（权限不足或只读）".into());
                perm_raws.push(format!(".git dir: {e}"));
            } else {
                let wt_meta = cdir.join("worktrees");
                if devpulse_core::store::prepare_long_fs_path(&wt_meta).is_dir()
                    && let Err(e) = probe_dir_writable(&wt_meta)
                {
                    perm_errors.push("仓库 .git/worktrees 目录不可写（权限不足或只读）".into());
                    perm_raws.push(format!(".git/worktrees: {e}"));
                }
            }
        }
    }
    if let Err(e) = probe_dir_writable(worktrees_root) {
        perm_errors.push("执行区隔离工作区目录不可写（权限不足、磁盘只读或目录不可达）".into());
        perm_raws.push(format!("worktrees root: {e}"));
        add_suggestion("检查目录权限，或在「设置 → 存储」更换可写的执行区目录后点击「重新检测」".into());
    }
    if perm_errors.is_empty() {
        checks.push(WorktreePreflightCheck {
            id: "permissions".into(),
            label: "路径读写权限".into(),
            ok: true,
            detail: "仓库管理目录与执行区均可写".into(),
            raw_error: None,
        });
    } else {
        checks.push(WorktreePreflightCheck {
            id: "permissions".into(),
            label: "路径读写权限".into(),
            ok: false,
            detail: perm_errors.join("；"),
            raw_error: Some(perm_raws.join(" | ")),
        });
        if perm_errors.iter().any(|s| s.contains(".git")) {
            add_suggestion("检查仓库 .git 目录权限或是否被杀毒软件/只读挂载锁定".into());
        }
    }

    // 4. 磁盘可用空间检查
    let avail_exec = available_disk_bytes(worktrees_root);
    let avail_repo = available_disk_bytes(&clean_repo);
    let min_avail = match (avail_exec, avail_repo) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    if let Some(avail) = min_avail {
        let avail_mib = avail / (1024 * 1024);
        let min_mib = (min_free_bytes / (1024 * 1024)).max(1);
        if avail < min_free_bytes {
            checks.push(WorktreePreflightCheck {
                id: "disk_space".into(),
                label: "磁盘可用空间".into(),
                ok: false,
                detail: format!("磁盘可用空间不足（仅剩 {avail_mib} MiB，低于隔离工作区最低要求 {min_mib} MiB）"),
                raw_error: Some(format!("available_bytes={avail}, required_bytes={min_free_bytes}")),
            });
            add_suggestion("释放磁盘空间或在「设置 → 存储」将执行区目录切换至空间充足的磁盘后点击「重新检测」".into());
        } else {
            let human = if avail_mib >= 1024 {
                format!("{:.1} GiB", avail as f64 / (1024.0 * 1024.0 * 1024.0))
            } else {
                format!("{avail_mib} MiB")
            };
            checks.push(WorktreePreflightCheck {
                id: "disk_space".into(),
                label: "磁盘可用空间".into(),
                ok: true,
                detail: format!("可用空间充足（约 {human}）"),
                raw_error: None,
            });
        }
    } else {
        checks.push(WorktreePreflightCheck {
            id: "disk_space".into(),
            label: "磁盘可用空间".into(),
            ok: true,
            detail: "未探测到磁盘空间异常".into(),
            raw_error: None,
        });
    }

    let failed: Vec<&WorktreePreflightCheck> = checks.iter().filter(|c| !c.ok).collect();
    let supported = failed.is_empty();
    let recommended_mode = if supported {
        WorkspaceMode::Worktree
    } else {
        WorkspaceMode::InPlace
    };
    let reason = if supported {
        None
    } else {
        Some(
            failed
                .iter()
                .map(|c| c.detail.as_str())
                .collect::<Vec<_>>()
                .join("；"),
        )
    };
    let raw_error = {
        let raws: Vec<&str> = failed
            .iter()
            .filter_map(|c| c.raw_error.as_deref())
            .filter(|s| !s.trim().is_empty())
            .collect();
        if raws.is_empty() { None } else { Some(raws.join("\n")) }
    };
    let (protected_branch, branch_protection_notice) = format_branch_protection_notice(branch.as_deref());

    WorktreePreflight {
        supported,
        recommended_mode,
        reason,
        raw_error,
        suggestions,
        checks,
        current_branch: branch,
        protected_branch,
        branch_protection_notice: Some(branch_protection_notice),
        checked_at,
    }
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
        .any(|marker| devpulse_core::store::prepare_long_fs_path(&git_dir.join(marker)).exists());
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
    let clean_dir = crate::storage::clean_path(dir);
    let prepared_dir = devpulse_core::store::prepare_long_fs_path(&clean_dir);
    if prepared_dir.is_dir() && is_repo(&clean_dir) {
        return Ok(head_commit(&clean_dir).unwrap_or_default());
    }
    if prepared_dir.exists() {
        let is_empty_dir = prepared_dir.is_dir()
            && std::fs::read_dir(&prepared_dir)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false);
        if is_empty_dir {
            let _ = std::fs::remove_dir(&prepared_dir);
        } else {
            return Err(GitError::Invalid(format!(
                "目标工作区路径已存在非空目录，无法覆盖恢复：{}",
                clean_dir.display()
            )));
        }
    }
    let _ = run(repo, &["worktree", "prune"]);
    if branch_exists(repo, branch) {
        if let Some(other) = branch_worktree_path(repo, branch)? {
            let other_canon = crate::storage::clean_path(
                &std::fs::canonicalize(devpulse_core::store::prepare_long_fs_path(&other)).unwrap_or(other.clone()),
            );
            let dir_canon = crate::storage::clean_path(
                &std::fs::canonicalize(&prepared_dir).unwrap_or_else(|_| clean_dir.clone()),
            );
            if other_canon != dir_canon {
                return Err(GitError::Invalid(format!(
                    "分支 {branch} 当前已在其他工作区（{}）检出，请先在对应目录切换分支后再恢复",
                    other.display()
                )));
            }
        }
        if let Some(p) = clean_dir.parent() {
            std::fs::create_dir_all(devpulse_core::store::prepare_long_fs_path(p))?;
        }
        let repo_guard = crate::win_longpath::resolve_short_dir(repo);
        let parent_guard = if cfg!(windows) && crate::win_longpath::needs_windows_short_alias(&clean_dir) {
            clean_dir.parent().map(crate::win_longpath::resolve_short_dir)
        } else {
            None
        };
        let effective_dir = match (parent_guard.as_ref(), clean_dir.file_name()) {
            (Some(pg), Some(leaf)) => pg.path().join(leaf),
            _ => clean_dir.clone(),
        };
        let d = effective_dir.to_string_lossy();
        run(repo_guard.path(), &["worktree", "add", &d, branch])?;
        if parent_guard.as_ref().is_some_and(|g| g.alias_mapping().is_some())
            || repo_guard.alias_mapping().is_some()
        {
            sync_worktree_gitdir_backpointers(repo, &clean_dir, repo_guard.alias_mapping());
        }
        drop(parent_guard);
        drop(repo_guard);
        let head = head_commit(&clean_dir)
            .or_else(|| run(repo, &["rev-parse", &format!("refs/heads/{branch}")]).ok())
            .unwrap_or_default();
        return Ok(head);
    }
    // 分支已被用户手动清理时，优先按原基线（若仍在库中），否则按当前 HEAD 重建分支
    let base_valid = fallback_base
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|b| run(repo, &["rev-parse", "--verify", &format!("{b}^{{commit}}")]).is_ok());
    add_worktree_from(repo, &clean_dir, branch, base_valid)
}

/// 移除 worktree（有未提交改动或进行中的合并/变基时保留目录并返回 false；分支本身始终保留）。
pub fn remove_worktree(repo: &Path, dir: &Path, force: bool) -> Result<bool> {
    let clean_dir = crate::storage::clean_path(dir);
    let prepared_dir = devpulse_core::store::prepare_long_fs_path(&clean_dir);
    if !prepared_dir.exists() {
        let _ = run(repo, &["worktree", "prune"]);
        return Ok(true);
    }
    if !force && !inspect_worktree(&clean_dir)?.clean {
        return Ok(false);
    }
    let d = clean_dir.to_string_lossy();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&d);
    if let Err(err) = run(repo, &args) {
        // Windows 长路径 worktree 根在 `git worktree remove` 内部递归删除时可能触发 MAX_PATH 失败；
        // 已通过 clean/force 校验，降级用长路径安全删目录并执行 `git worktree prune` 清理登记记录。
        if cfg!(windows) || crate::win_longpath::needs_windows_short_alias(&clean_dir) {
            crate::win_longpath::remove_dir_all_long(&clean_dir)?;
            let _ = run(repo, &["worktree", "prune"]);
            return Ok(true);
        }
        return Err(err);
    }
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

pub(crate) fn validate_rel_diff_path(path: &str) -> Result<()> {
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
        let full = devpulse_core::store::prepare_long_fs_path(&cwd.join(&path));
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

/// 解析 `git diff --shortstat` 输出中的新增/删除行数。
pub fn parse_shortstat(raw: &str) -> devpulse_core::model::DiffLineTotals {
    let mut additions = 0i64;
    let mut deletions = 0i64;
    for part in raw.split(',') {
        let trimmed = part.trim();
        let Some(first) = trimmed.split_whitespace().next() else {
            continue;
        };
        let Ok(n) = first.parse::<i64>() else {
            continue;
        };
        if trimmed.contains("insertion") {
            additions = n;
        } else if trimmed.contains("deletion") {
            deletions = n;
        }
    }
    devpulse_core::model::DiffLineTotals { additions, deletions }
}

/// 轻量统计工作区相对基线的增删行数（使用 `--shortstat` + 未跟踪文件行数，避免全量解析文件名）。
pub fn diff_line_totals(
    cwd: &Path,
    base: &str,
    expected_branch: Option<&str>,
    in_place: bool,
) -> Result<devpulse_core::model::DiffLineTotals> {
    let effective = resolve_diff_base(cwd, base, expected_branch, in_place);
    let raw = run(cwd, &["diff", "--no-ext-diff", "--relative", "--shortstat", &effective, "--"])?;
    let mut totals = parse_shortstat(&raw);

    if let Ok(untracked_raw) = run_bytes(cwd, &["ls-files", "--others", "--exclude-standard", "-z"]) {
        for path_b in untracked_raw.split(|&b| b == 0).filter(|s| !s.is_empty()) {
            let path = String::from_utf8_lossy(path_b);
            let full = devpulse_core::store::prepare_long_fs_path(&cwd.join(path.as_ref()));
            // 跳过超过 2 MiB 的大文件，保持通知统计轻量
            if std::fs::metadata(&full).map(|m| m.len() > 2 * 1024 * 1024).unwrap_or(true) {
                continue;
            }
            if let Ok(bytes) = std::fs::read(&full)
                && !bytes.contains(&0)
            {
                totals.additions += String::from_utf8_lossy(&bytes).lines().count() as i64;
            }
        }
    }
    Ok(totals)
}

/// 轻量统计两个引用之间（`base..head`）的增删行数（适用于已释放工作区但仍保留分支的任务）。
pub fn diff_line_totals_range(repo: &Path, base: &str, head: &str) -> Result<devpulse_core::model::DiffLineTotals> {
    let raw = run(repo, &["diff", "--no-ext-diff", "--shortstat", &format!("{base}..{head}")])?;
    Ok(parse_shortstat(&raw))
}

/// 批量计算本机任务的增删行数（供通知中心补齐历史任务的 `+N -M` 统计）。
/// - 优先对仍存在的工作区目录跑 `diff_line_totals`；
/// - 若工作区已释放但仓库与分支仍在，则退回 `diff_line_totals_range(repo, base, branch)`；
/// - 跳过 `EmptyDir`、缺少 `base_commit` 或无改动仓库，单次最多处理 40 条。
pub fn batch_task_diff_totals(
    targets: &[devpulse_core::model::LocalTaskGitTarget],
    filter_ids: Option<&std::collections::HashSet<String>>,
) -> BTreeMap<String, devpulse_core::model::DiffLineTotals> {
    use devpulse_core::model::WorkspaceMode;

    const MAX_BATCH: usize = 40;
    let mut out = BTreeMap::new();
    for t in targets {
        if out.len() >= MAX_BATCH {
            break;
        }
        if let Some(ids) = filter_ids
            && !ids.contains(&t.task_id)
        {
            continue;
        }
        if t.workspace_mode == WorkspaceMode::EmptyDir {
            continue;
        }
        let Some(base) = t.base_commit.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let in_place = t.workspace_mode == WorkspaceMode::InPlace;
        if let Some(cwd) = t.cwd.as_deref().map(Path::new).filter(|p| p.is_dir())
            && is_repo(cwd)
        {
            if let Ok(totals) = diff_line_totals(cwd, base, t.branch.as_deref(), in_place) {
                out.insert(t.task_id.clone(), totals);
            }
            continue;
        }
        if let Some(repo) = t.project_path.as_deref().map(Path::new).filter(|p| p.is_dir())
            && let Some(branch) = t.branch.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && is_repo(repo)
            && commit_exists(repo, base).is_some()
            && commit_exists(repo, &format!("refs/heads/{branch}")).is_some()
            && let Ok(totals) = diff_line_totals_range(repo, base, branch)
        {
            out.insert(t.task_id.clone(), totals);
        }
    }
    out
}

/// 两个提交/树对象（`base` → `head`）之间的文件变更统计，不包含工作区未提交改动。
pub fn diff_stat_range(cwd: &Path, base: &str, head: &str) -> Result<Vec<FileStat>> {
    let names_raw = run_bytes(cwd, &["diff", "--no-ext-diff", "--relative", "--name-status", "-z", "-M", base, head, "--"])?;
    let nums_raw = run_bytes(cwd, &["diff", "--no-ext-diff", "--relative", "--numstat", "-z", "-M", base, head, "--"])?;
    let mut files = parse_diff_stat_bytes(&names_raw, &nums_raw);
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// 任务 Git 交付状态（语义与 Hermesh `GitState` 完整对齐）：
/// - `clean`: 工作区干净且相对基线无新提交（无代码改动）
/// - `dirty`: 工作区存在未提交改动（含暂存/未暂存/未跟踪）
/// - `unpushed`: 工作区干净，相对基线有本地提交，但尚未推送至远端
/// - `pushed`: 工作区干净，相对基线有提交且分支已同步推送至远端
/// - `merged`: 任务分支改动已合入目标主干（如 `main` / `master`）
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GitDeliveryState {
    Clean,
    Dirty,
    Unpushed,
    Pushed,
    Merged,
}

/// 任务列表侧栏/搜索面板用的轻量 Git 交付摘要。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TaskGitMark {
    pub state: GitDeliveryState,
    pub branch: Option<String>,
    pub target_ref: Option<String>,
    pub dirty_files: usize,
    pub commits_ahead: i64,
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
    /// 工作区相对 HEAD 的未提交改动文件数（含未跟踪文件）。
    pub dirty_files: usize,
    /// 尚未推送至远端的本地提交数（无上游跟踪分支时回退为 `commits`）。
    pub commits_ahead: i64,
    /// 当前生效的合并目标分支名（优先用户指定目标，其次项目主目录当前检出分支，其次默认主干）；
    /// 若未显式指定目标且改动已合入主干/项目检出分支，则为实际合入的分支名。
    pub target_ref: Option<String>,
    /// 项目主目录当前实际检出的分支名（与任务分支相同时为空）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_branch: Option<String>,
    /// 用户是否为该任务显式指定了合并目标分支。
    #[serde(default)]
    pub target_pinned: bool,
    /// 已检测到的实际合入分支名（即使当前切换了其他目标分支，也可提示已合入的分支）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_into: Option<String>,
    /// Hermesh 语义对齐的 Git 交付状态。
    pub git_state: GitDeliveryState,
}

/// 统计工作区相对 HEAD 的未提交改动文件数（暂存 + 未暂存 + 未跟踪），兼容中文与含空格路径。
pub fn working_tree_dirty_count(cwd: &Path) -> Result<usize> {
    let raw = run_bytes(cwd, &["status", "--porcelain", "-z"])?;
    let mut count = 0usize;
    let mut tokens = raw.split(|&b| b == 0).filter(|t| !t.is_empty());
    while let Some(tok) = tokens.next() {
        count += 1;
        // 重命名/复制条目在 `-z` 格式下会紧跟原路径的额外 NUL 段
        if tok.len() >= 2 && (matches!(tok[0], b'R' | b'C') || matches!(tok[1], b'R' | b'C')) {
            let _ = tokens.next();
        }
    }
    Ok(count)
}

/// 解析仓库默认主干分支名（优先 `origin/HEAD`，其次 `main`/`master` 本地或远端分支）。
pub(crate) fn default_target_branch(repo: &Path) -> Option<String> {
    if let Ok(sym) = run(repo, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"]) {
        let name = sym.trim().strip_prefix("origin/").unwrap_or(sym.trim());
        if !name.is_empty() && name != "HEAD" {
            return Some(name.to_string());
        }
    }
    for cand in ["main", "master"] {
        if commit_exists(repo, &format!("refs/heads/{cand}")).is_some()
            || commit_exists(repo, &format!("refs/remotes/origin/{cand}")).is_some()
        {
            return Some(cand.to_string());
        }
    }
    current_branch(repo)
}

fn upstream_ahead_count(cwd: &Path, branch: Option<&str>) -> Option<i64> {
    if commit_exists(cwd, "@{u}").is_some() {
        return run(cwd, &["rev-list", "--count", "@{u}..HEAD"]).ok()?.parse::<i64>().ok();
    }
    if let Some(b) = branch {
        let remote_ref = format!("refs/remotes/origin/{b}");
        if commit_exists(cwd, &remote_ref).is_some() {
            return run(cwd, &["rev-list", "--count", &format!("{remote_ref}..HEAD")]).ok()?.parse::<i64>().ok();
        }
    }
    None
}

/// 解析目标分支对应的全部本地与远端提交 OID（去重，兼容任意远端名）。
fn target_oids_for_branch(cwd: &Path, target: &str) -> Vec<String> {
    let mut oids = Vec::new();
    let mut push = |oid: String| {
        if !oids.contains(&oid) {
            oids.push(oid);
        }
    };
    if let Some(oid) = commit_exists(cwd, &format!("refs/heads/{target}")) {
        push(oid);
    }
    if let Some(oid) = commit_exists(cwd, &format!("refs/remotes/origin/{target}")) {
        push(oid);
    }
    if let Some(oid) = commit_exists(cwd, &format!("refs/remotes/{target}")) {
        push(oid);
    }
    if let Ok(raw) = run(cwd, &["for-each-ref", "--format=%(refname)%09%(objectname)", "refs/remotes"]) {
        for line in raw.lines() {
            let Some((refname, oid)) = line.split_once('\t') else { continue };
            if refname.ends_with("/HEAD") {
                continue;
            }
            if let Some(rest) = refname.strip_prefix("refs/remotes/")
                && let Some((_, short)) = rest.split_once('/')
                && short == target
            {
                push(oid.to_string());
            }
        }
    }
    oids
}

fn stable_patch_ids(cwd: &Path, patch: &[u8]) -> Vec<String> {
    if patch.is_empty() {
        return Vec::new();
    }
    let Ok(out) = run_with_stdin(cwd, &["patch-id", "--stable"], patch) else {
        return Vec::new();
    };
    out.lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|id| !id.is_empty() && !id.chars().all(|c| c == '0'))
        .map(str::to_string)
        .collect()
}

/// 检查 `head`（相对基线 `effective_base`）的提交或净改动是否已完整合入单个目标提交 `t_oid`：
/// 1. 祖先链判定（普通 merge / fast-forward merge）；
/// 2. `git cherry` 逐提交 patch-id 判定（rebase / cherry-pick 合并）；
/// 3. Squash merge 判定：先走零写库 `diff --quiet` 快路径，目标后续再改同文件时回退 `git patch-id --stable` 精确比对。
fn is_merged_into_oid(cwd: &Path, head: &str, effective_base: Option<&str>, t_oid: &str) -> bool {
    if is_ancestor(cwd, head, t_oid) {
        return true;
    }

    let mb = merge_base(cwd, t_oid, head);
    // 目标提交相对分叉点没有任何推进，不可能已通过 rebase/cherry-pick/squash 合入本分支
    if mb.as_deref() == Some(t_oid) {
        return false;
    }

    // 2. Rebase / Cherry-pick：每个提交的 patch-id 均已在目标提交中出现
    let limit = effective_base.filter(|b| !b.is_empty() && is_ancestor(cwd, b, head));
    let cherry_out = match limit {
        Some(lim) => run(cwd, &["cherry", t_oid, head, lim]),
        None => run(cwd, &["cherry", t_oid, head]),
    };
    if let Ok(out) = cherry_out {
        let mut saw_any = false;
        let mut all_merged = true;
        for line in out.lines().map(str::trim).filter(|l| !l.is_empty()) {
            saw_any = true;
            if !line.starts_with("- ") {
                all_merged = false;
                break;
            }
        }
        if saw_any && all_merged {
            return true;
        }
    }

    // 3. Squash merge：比较分叉点到 HEAD 的净改动是否已完整落入目标分支
    let Some(base_ref) = mb.as_deref().or(limit) else {
        return false;
    };
    if base_ref == head {
        return false;
    }
    let Ok(names_raw) = run_bytes(cwd, &["diff", "--no-ext-diff", "--name-only", "-z", base_ref, head]) else {
        return false;
    };
    let changed_files: Vec<String> = names_raw
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    if changed_files.is_empty() {
        return false;
    }

    // 3a. 快路径：任务改动的全部文件在目标分支中与 HEAD 内容一致
    if changed_files.len() <= 200 {
        let mut args: Vec<&str> = vec!["diff", "--no-ext-diff", "--quiet", t_oid, head, "--"];
        args.extend(changed_files.iter().map(String::as_str));
        if let Ok(out) = run_raw(cwd, &args)
            && out.status.success()
        {
            return true;
        }
    }

    // 3b. 目标分支在 squash 合并后又修改了同一文件：比对分支净 diff 与目标分支候选非合并提交的 stable patch-id
    let Ok(branch_patch) = run_bytes(cwd, &["diff", "--no-ext-diff", base_ref, head]) else {
        return false;
    };
    let Some(branch_pid) = stable_patch_ids(cwd, &branch_patch).into_iter().next() else {
        return false;
    };
    let range = format!("{base_ref}..{t_oid}");
    let Ok(cands_raw) = run(
        cwd,
        &["log", "--no-merges", "--format=%H", "-n", "30", &range, "--", &changed_files[0]],
    ) else {
        return false;
    };
    let cands: Vec<&str> = cands_raw.lines().map(str::trim).filter(|s| !s.is_empty()).collect();
    if cands.is_empty() {
        return false;
    }
    let mut show_args: Vec<&str> = vec!["show", "--no-ext-diff", "--format=commit %H"];
    show_args.extend(cands);
    if let Ok(target_patches) = run_bytes(cwd, &show_args) {
        return stable_patch_ids(cwd, &target_patches).iter().any(|pid| pid == &branch_pid);
    }
    false
}

fn is_merged_into_target(cwd: &Path, head: &str, effective_base: Option<&str>, target: &str) -> bool {
    for t_oid in target_oids_for_branch(cwd, target) {
        if is_merged_into_oid(cwd, head, effective_base, &t_oid) {
            return true;
        }
    }
    false
}

/// 检查分支 `branch` 是否已合入目标分支 `target`（支持普通/快进/变基/拣选/压缩合并，供合并前门禁复用）。
pub fn is_branch_merged_into(repo: &Path, branch: &str, target: &str) -> bool {
    if branch == target {
        return true;
    }
    let Some(head) = commit_exists(repo, &format!("refs/heads/{branch}")).or_else(|| commit_exists(repo, branch)) else {
        return false;
    };
    if target == "HEAD" {
        if let Some(cur) = current_branch(repo) {
            return cur == branch || is_merged_into_target(repo, &head, None, &cur);
        }
        return commit_exists(repo, "HEAD")
            .is_some_and(|t_oid| is_merged_into_oid(repo, &head, None, &t_oid));
    }
    is_merged_into_target(repo, &head, None, target)
}

pub fn glance(cwd: &Path, base: &str) -> Result<Glance> {
    glance_with_context(cwd, base, None, false)
}

pub fn glance_with_context(cwd: &Path, base: &str, expected_branch: Option<&str>, in_place: bool) -> Result<Glance> {
    glance_with_targets(cwd, base, expected_branch, in_place, None, None)
}

pub fn glance_with_targets(
    cwd: &Path,
    base: &str,
    expected_branch: Option<&str>,
    in_place: bool,
    project_repo: Option<&Path>,
    preferred_target: Option<&str>,
) -> Result<Glance> {
    let effective = resolve_diff_base(cwd, base, expected_branch, in_place);
    let stat = diff_stat(cwd, &effective)?;
    let branch = current_branch(cwd);
    let commits = run(cwd, &["rev-list", "--count", "--no-merges", &format!("{effective}..HEAD")])?
        .parse()
        .unwrap_or(0);
    let dirty_files = working_tree_dirty_count(cwd).unwrap_or(0);
    let repo_for_targets = project_repo.filter(|p| p.is_dir() && is_repo(p)).unwrap_or(cwd);
    let default_target = default_target_branch(repo_for_targets).or_else(|| default_target_branch(cwd));
    let project_branch = project_repo
        .filter(|p| p.is_dir() && is_repo(p))
        .and_then(current_branch)
        .filter(|b| branch.as_deref() != Some(b.as_str()));
    let pinned_target = preferred_target
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter(|b| branch.as_deref() != Some(*b))
        .filter(|b| !target_oids_for_branch(repo_for_targets, b).is_empty())
        .map(str::to_string);
    let target_pinned = pinned_target.is_some();
    let active_target = pinned_target
        .clone()
        .or_else(|| project_branch.clone())
        .or_else(|| default_target.clone());
    let head = head_commit(cwd);
    let ahead_opt = upstream_ahead_count(cwd, branch.as_deref());

    let mut target_ref = active_target.clone();
    let mut merged_into: Option<String> = None;
    let mut is_merged = false;

    if commits > 0
        && let Some(ref h) = head
    {
        let merged_active = active_target
            .as_deref()
            .is_some_and(|t| branch.as_deref() != Some(t) && is_merged_into_target(repo_for_targets, h, Some(&effective), t));
        if target_pinned {
            is_merged = merged_active;
            if merged_active {
                merged_into = active_target.clone();
            } else {
                for fallback in [project_branch.as_deref(), default_target.as_deref()].into_iter().flatten() {
                    if active_target.as_deref() == Some(fallback) || branch.as_deref() == Some(fallback) {
                        continue;
                    }
                    if is_merged_into_target(repo_for_targets, h, Some(&effective), fallback) {
                        merged_into = Some(fallback.to_string());
                        break;
                    }
                }
            }
        } else if merged_active {
            is_merged = true;
            merged_into = active_target.clone();
            target_ref = active_target.clone();
        } else if let Some(ref dt) = default_target
            && active_target.as_deref() != Some(dt.as_str())
            && branch.as_deref() != Some(dt.as_str())
            && is_merged_into_target(repo_for_targets, h, Some(&effective), dt)
        {
            is_merged = true;
            merged_into = Some(dt.clone());
            target_ref = Some(dt.clone());
        }
    }

    let (git_state, commits_ahead) = if dirty_files > 0 {
        (GitDeliveryState::Dirty, ahead_opt.unwrap_or(commits))
    } else if commits > 0 {
        if is_merged {
            (GitDeliveryState::Merged, 0)
        } else if let Some(ahead) = ahead_opt {
            if ahead == 0 {
                (GitDeliveryState::Pushed, 0)
            } else {
                (GitDeliveryState::Unpushed, ahead)
            }
        } else {
            (GitDeliveryState::Unpushed, commits)
        }
    } else {
        (GitDeliveryState::Clean, 0)
    };

    Ok(Glance {
        branch,
        files: stat.len(),
        additions: stat.iter().map(|f| f.additions).sum(),
        deletions: stat.iter().map(|f| f.deletions).sum(),
        commits,
        last_commit: log(cwd, Some("HEAD"), 1, true)?.pop(),
        dirty_files,
        commits_ahead,
        target_ref,
        project_branch,
        target_pinned,
        merged_into,
        git_state,
    })
}

/// 批量计算本机任务的侧栏 Git 交付状态：按仓库聚合，每个仓库仅跑 2~3 条 `for-each-ref`，
/// 仅对处于 `pushed` / `merged` 候选且工作区目录仍存在的任务抽查一次 `status --porcelain`。
pub fn batch_task_git_marks(targets: &[devpulse_core::model::LocalTaskGitTarget]) -> BTreeMap<String, TaskGitMark> {
    use devpulse_core::model::WorkspaceMode;
    use std::collections::{HashMap, HashSet};

    struct LocalRef {
        oid: String,
        upstream: Option<String>,
        ahead: i64,
    }

    let mut by_repo: BTreeMap<PathBuf, Vec<&devpulse_core::model::LocalTaskGitTarget>> = BTreeMap::new();
    for t in targets {
        if t.workspace_mode == WorkspaceMode::EmptyDir {
            continue;
        }
        let repo_cand = t
            .project_path
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .or_else(|| t.cwd.as_deref().map(PathBuf::from).filter(|p| p.is_dir()));
        let Some(repo) = repo_cand else { continue };
        by_repo.entry(repo).or_default().push(t);
    }

    let mut out = BTreeMap::new();
    for (repo, list) in by_repo {
        if !is_repo(&repo) {
            continue;
        }
        let Ok(raw_refs) = run(
            &repo,
            &[
                "for-each-ref",
                "--format=%(refname)%09%(objectname)%09%(upstream)%09%(upstream:track,nobracket)",
                "refs/heads",
                "refs/remotes",
            ],
        ) else {
            continue;
        };
        let mut local_refs: HashMap<String, LocalRef> = HashMap::new();
        let mut remote_refs: HashMap<String, String> = HashMap::new();
        for line in raw_refs.lines() {
            let p: Vec<&str> = line.splitn(4, '\t').collect();
            if p.len() < 2 || p[0].ends_with("/HEAD") {
                continue;
            }
            if let Some(short) = p[0].strip_prefix("refs/heads/") {
                let upstream = p.get(2).map(|s| s.trim()).filter(|s| !s.is_empty()).map(str::to_string);
                let mut ahead = 0i64;
                if let Some(track) = p.get(3) {
                    for part in track.split(", ") {
                        if let Some(n) = part.strip_prefix("ahead ") {
                            ahead = n.parse().unwrap_or(0);
                        }
                    }
                }
                local_refs.insert(short.to_string(), LocalRef { oid: p[1].to_string(), upstream, ahead });
            } else if p[0].starts_with("refs/remotes/") {
                remote_refs.insert(p[0].to_string(), p[1].to_string());
            }
        }

        let default_target = default_target_branch(&repo);
        let project_branch = current_branch(&repo);
        let mut candidate_targets: Vec<String> = Vec::new();
        let mut add_cand = |name: Option<&str>| {
            if let Some(n) = name.map(str::trim).filter(|s| !s.is_empty())
                && !candidate_targets.iter().any(|x| x == n)
            {
                candidate_targets.push(n.to_string());
            }
        };
        add_cand(project_branch.as_deref());
        add_cand(default_target.as_deref());
        for t in &list {
            add_cand(t.target_branch.as_deref());
        }

        let mut merged_by_target: HashMap<String, HashSet<String>> = HashMap::new();
        for target in &candidate_targets {
            let mut merged_set: HashSet<String> = HashSet::new();
            let mut seen_oids: HashSet<String> = HashSet::new();
            let mut refs_to_check: Vec<(String, String)> = Vec::new();
            if let Some(r) = local_refs.get(target) {
                refs_to_check.push((format!("refs/heads/{target}"), r.oid.clone()));
            }
            for (rname, roid) in &remote_refs {
                if let Some(rest) = rname.strip_prefix("refs/remotes/")
                    && (rest == target || rest.split_once('/').is_some_and(|(_, short)| short == target))
                {
                    refs_to_check.push((rname.clone(), roid.clone()));
                }
            }
            for (candidate_ref, oid) in refs_to_check {
                if !seen_oids.insert(oid) {
                    continue;
                }
                if let Ok(m) = run(&repo, &["for-each-ref", &format!("--merged={candidate_ref}"), "--format=%(refname:short)", "refs/heads"]) {
                    for b in m.lines().map(str::trim).filter(|s| !s.is_empty()) {
                        merged_set.insert(b.to_string());
                    }
                }
            }
            merged_by_target.insert(target.clone(), merged_set);
        }

        for t in list {
            let Some(branch) = t.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            // 直接在默认主干或项目当前分支上运行的 InPlace 任务与其他任务共享分支移动，批量扫描不误挂交付徽标
            if t.workspace_mode == WorkspaceMode::InPlace
                && (default_target.as_deref() == Some(branch) || project_branch.as_deref() == Some(branch))
            {
                continue;
            }
            let Some(lref) = local_refs.get(branch) else {
                continue;
            };
            // 未相对基线产生任何提交的新建分支不算已合并或已推送
            if t.base_commit.as_deref().is_some_and(|base| base == lref.oid) {
                continue;
            }

            let pinned = t
                .target_branch
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != branch)
                .filter(|s| local_refs.contains_key(*s) || remote_refs.keys().any(|r| r.strip_prefix("refs/remotes/").is_some_and(|rest| rest == *s || rest.split_once('/').is_some_and(|(_, short)| short == *s))));
            let active_target = pinned
                .or_else(|| project_branch.as_deref().filter(|b| *b != branch))
                .or_else(|| default_target.as_deref().filter(|b| *b != branch));

            let check_merged_into = |target: &str| -> bool {
                if target == branch {
                    return false;
                }
                if merged_by_target.get(target).is_some_and(|s| s.contains(branch)) {
                    return true;
                }
                is_merged_into_target(&repo, &lref.oid, t.base_commit.as_deref(), target)
            };

            let merged_target = if let Some(target) = active_target {
                if check_merged_into(target) {
                    Some(target.to_string())
                } else if pinned.is_none()
                    && let Some(dt) = default_target.as_deref()
                    && dt != target
                    && check_merged_into(dt)
                {
                    Some(dt.to_string())
                } else {
                    None
                }
            } else {
                None
            };

            let is_merged = merged_target.is_some();
            let resolved_target = merged_target.or_else(|| active_target.map(str::to_string));
            let is_pushed = if is_merged {
                false
            } else if let Some(ref up) = lref.upstream {
                remote_refs.contains_key(up) && lref.ahead == 0
            } else if let Some(r_oid) = remote_refs.get(&format!("refs/remotes/origin/{branch}")) {
                r_oid == &lref.oid || is_ancestor(&repo, &lref.oid, r_oid)
            } else {
                false
            };

            let mut state = if is_merged {
                GitDeliveryState::Merged
            } else if is_pushed {
                GitDeliveryState::Pushed
            } else {
                GitDeliveryState::Unpushed
            };
            let mut dirty_files = 0usize;

            // 若工作区目录仍存在且候选为已推送/已合并，确认工作区无新的未提交改动（与 Hermesh 一致）
            if matches!(state, GitDeliveryState::Merged | GitDeliveryState::Pushed)
                && let Some(cwd) = t.cwd.as_deref().map(Path::new).filter(|p| p.is_dir())
                && let Ok(dirty) = working_tree_dirty_count(cwd)
                && dirty > 0
            {
                state = GitDeliveryState::Dirty;
                dirty_files = dirty;
            }

            out.insert(
                t.task_id.clone(),
                TaskGitMark {
                    state,
                    branch: Some(branch.to_string()),
                    target_ref: resolved_target,
                    dirty_files,
                    commits_ahead: if state == GitDeliveryState::Unpushed { lref.ahead.max(1) } else { 0 },
                },
            );
        }
    }
    out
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

/// 提交列表（严格按提交时间倒序，同一时刻子提交在前；含父提交，供前端绘制提交图）。
/// 时钟偏差时父提交可能排在子提交之前，绘图方须能处理。`rev` 为空时取当前 HEAD、全部分支与标签；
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

/// 本机在某仓库提交时实际使用的 Git 身份，用来判定哪些提交属于本人。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitIdentity {
    pub name: String,
    pub email: String,
    /// 未配置 user.email 时 Git 用「用户名@主机名」拼邮箱，换网络或改主机名就会变，此时同名也算本人。
    email_is_guessed: bool,
}

impl CommitIdentity {
    /// 与 `git commit` 取同一身份（环境变量、仓库与全局配置、自动推断）；无法确定时返回 None。
    pub fn of(repo: &Path) -> Option<Self> {
        let ident = run(repo, &["var", "GIT_AUTHOR_IDENT"]).ok()?;
        let (name, rest) = ident.split_once(" <")?;
        let (email, _) = rest.split_once('>')?;
        let configured = ["user.email", "author.email"]
            .iter()
            .any(|k| run(repo, &["config", k]).is_ok_and(|v| !v.trim().is_empty()))
            || ["GIT_AUTHOR_EMAIL", "EMAIL"].iter().any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()));
        // 经 .mailmap 归一，历史旧邮箱可由仓库自行合并到同一人
        let raw = format!("{name} <{email}>");
        let mapped = run(repo, &["check-mailmap", &raw]).unwrap_or(raw);
        let (name, email) = mapped
            .split_once(" <")
            .map(|(n, e)| (n.to_string(), e.trim_end_matches('>').to_string()))
            .unwrap_or((name.to_string(), email.to_string()));
        Some(Self { name, email, email_is_guessed: !configured })
    }

    fn matches(&self, name: &str, email: &str) -> bool {
        self.email.eq_ignore_ascii_case(email) || (self.email_is_guessed && self.name == name)
    }
}

/// 概览「提交」页签使用的单条本地 Git 提交记录（含所属全部分支）。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LocalCommitEntry {
    pub hash: String,
    pub short: String,
    pub subject: String,
    pub author: String,
    pub committed_at: i64,
    pub is_merge: bool,
    /// 包含该提交的全部本地分支（按当前/主干/常规/会话分支排序）。
    pub branches: Vec<String>,
}

/// 单个本地仓库在指定时间窗口内的提交汇总（只读本机，绝不联网或上传）。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RepoCommitsReport {
    /// 判定「本人」所用的身份（`名字 <邮箱>`）；为 None 表示该仓库未设置 Git 身份，此时不返回任何提交。
    pub identity: Option<String>,
    pub current_branch: Option<String>,
    /// 该仓库的全部本地分支名（按优先级与活跃度排序）。
    pub branches: Vec<String>,
    pub commits: Vec<LocalCommitEntry>,
    pub truncated: bool,
}

fn is_session_branch(name: &str) -> bool {
    SESSION_PREFIXES.iter().any(|p| name.starts_with(p))
}

fn branch_priority(name: &str, current: Option<&str>) -> u8 {
    let is_sess = is_session_branch(name);
    let is_cur = current == Some(name);
    if !is_sess && is_cur {
        0
    } else if !is_sess && matches!(name, "main" | "master" | "develop" | "dev") {
        1
    } else if !is_sess {
        2
    } else if is_cur {
        3
    } else {
        4
    }
}

/// 单仓库参与分支归属计算的提交上限；他人提交也要参与传播，因此远大于返回条数上限。
const LOCAL_COMMITS_SCAN_CAP: usize = 20_000;

/// 读取单个本机仓库自 `since_ms` 以来**本人**的本地提交，及每条提交所属的全部本地分支。
/// `limit` 只计本人提交，不会被他人提交挤占。仅调用本地只读 `git` 命令，不触发任何网络请求。
pub fn local_commits_since(repo: &Path, since_ms: i64, limit: usize) -> Result<RepoCommitsReport> {
    if !is_repo(repo) {
        return Err(GitError::Invalid("该目录不是 git 仓库".into()));
    }
    let current = current_branch(repo);
    let head = head_commit(repo);
    let me = CommitIdentity::of(repo);
    let identity = me.as_ref().map(|m| format!("{} <{}>", m.name, m.email));

    let refs_raw = run(
        repo,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname:short)%09%(objectname)",
            "refs/heads",
        ],
    )?;
    let mut branch_tips: Vec<(String, String, usize)> = refs_raw
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            let (name, sha) = line.split_once('\t')?;
            let name = name.trim();
            let sha = sha.trim();
            (!name.is_empty() && !sha.is_empty()).then(|| (name.to_string(), sha.to_string(), idx))
        })
        .collect();

    branch_tips.sort_by(|a, b| {
        branch_priority(&a.0, current.as_deref())
            .cmp(&branch_priority(&b.0, current.as_deref()))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut ordered_tips: Vec<(String, String)> =
        branch_tips.into_iter().map(|(n, sha, _)| (n, sha)).collect();

    if current.is_none()
        && let Some(ref h) = head
        && !ordered_tips.iter().any(|(_, sha)| sha == h)
    {
        ordered_tips.insert(0, ("HEAD (游离)".to_string(), h.clone()));
    }

    let branch_names: Vec<String> = ordered_tips.iter().map(|(n, _)| n.clone()).collect();
    let Some(me) = me.filter(|_| !ordered_tips.is_empty() || head.is_some()) else {
        return Ok(RepoCommitsReport {
            identity,
            current_branch: current,
            branches: branch_names,
            commits: Vec::new(),
            truncated: false,
        });
    };

    let max_arg = format!("-n{}", LOCAL_COMMITS_SCAN_CAP + 1);
    let since_arg = if since_ms > 0 {
        let secs = (since_ms / 1000).saturating_sub(7 * 86_400).max(0);
        Some(format!("--since={secs}"))
    } else {
        None
    };

    let mut args: Vec<&str> = vec![
        "log",
        "--topo-order",
        "--format=%H%x09%P%x09%aN%x09%aE%x09%ct%x09%s",
        &max_arg,
    ];
    if let Some(ref s) = since_arg {
        args.push(s);
    }
    args.push("--branches");
    if head.is_some() {
        args.push("HEAD");
    }

    let out = run(repo, &args)?;
    struct RawCommit {
        hash: String,
        parents: Vec<String>,
        author: String,
        mine: bool,
        committed_at: i64,
        subject: String,
    }
    let mut raw: Vec<RawCommit> = out
        .lines()
        .filter_map(|line| {
            let p: Vec<&str> = line.splitn(6, '\t').collect();
            (p.len() == 6).then(|| RawCommit {
                hash: p[0].to_string(),
                parents: p[1].split_whitespace().map(str::to_string).collect(),
                author: p[2].to_string(),
                mine: me.matches(p[2], p[3]),
                committed_at: p[4].parse::<i64>().unwrap_or(0).saturating_mul(1000),
                subject: p[5].to_string(),
            })
        })
        .collect();

    let scan_truncated = raw.len() > LOCAL_COMMITS_SCAN_CAP;
    raw.truncate(LOCAL_COMMITS_SCAN_CAP);

    // 拓扑序下子提交必定先于父提交出现，按位图传播各本地分支可达集合（O(V+E)）。
    let branch_count = ordered_tips.len();
    let words = branch_count.div_ceil(64).max(1);
    let mut bits: Vec<Vec<u64>> = vec![vec![0u64; words]; raw.len()];
    let hash_to_idx: std::collections::HashMap<&str, usize> = raw
        .iter()
        .enumerate()
        .map(|(i, c)| (c.hash.as_str(), i))
        .collect();

    for (b_idx, (_, tip_sha)) in ordered_tips.iter().enumerate() {
        if let Some(&ci) = hash_to_idx.get(tip_sha.as_str()) {
            bits[ci][b_idx / 64] |= 1u64 << (b_idx % 64);
        }
    }
    for ci in 0..raw.len() {
        for parent in &raw[ci].parents {
            if let Some(&pi) = hash_to_idx.get(parent.as_str()) {
                for w in 0..words {
                    bits[pi][w] |= bits[ci][w];
                }
            }
        }
    }

    let mut entries: Vec<(usize, LocalCommitEntry)> = Vec::new();
    for (ci, c) in raw.iter().enumerate() {
        if !c.mine || (since_ms > 0 && c.committed_at < since_ms) {
            continue;
        }
        let mut containing = Vec::new();
        for (b_idx, (name, _)) in ordered_tips.iter().enumerate() {
            if (bits[ci][b_idx / 64] & (1u64 << (b_idx % 64))) != 0 {
                containing.push(name.clone());
            }
        }
        entries.push((
            ci,
            LocalCommitEntry {
                short: c.hash.chars().take(8).collect(),
                hash: c.hash.clone(),
                subject: c.subject.clone(),
                author: c.author.clone(),
                committed_at: c.committed_at,
                is_merge: c.parents.len() > 1,
                branches: containing,
            },
        ));
    }

    entries.sort_by(|a, b| {
        b.1.committed_at
            .cmp(&a.1.committed_at)
            .then_with(|| a.0.cmp(&b.0))
    });
    let cap = limit.max(1);
    let truncated = scan_truncated || entries.len() > cap;
    entries.truncate(cap);

    Ok(RepoCommitsReport {
        identity,
        current_branch: current,
        branches: branch_names,
        commits: entries.into_iter().map(|(_, e)| e).collect(),
        truncated,
    })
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
    let mut args = vec!["log", "--date-order", "--decorate-refs=refs/heads", "--decorate-refs=refs/remotes", "--decorate-refs=refs/tags", "--format=%H%x09%P%x09%an%x09%ct%x09%D%x09%s", &n];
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
    let mut commits: Vec<CommitInfo> = out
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
        .collect();
    // --date-order 仍保证子先父后，遇时钟偏差会打乱时间；稳定排序后同一时刻保留子先父后。
    commits.sort_by_key(|c| std::cmp::Reverse(c.committed_at));
    Ok(commits)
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
    merge_into(repo, branch, None, message)
}

/// 合并 `branch` 到指定目标分支 `target_branch`（省略时合入当前检出分支；
/// 指定其他目标分支前先校验源/目标工作区均干净且目标分支未被其他 worktree 占用，再切换并执行 `--no-ff` 合并）。
pub fn merge_into(repo: &Path, branch: &str, target_branch: Option<&str>, message: Option<&str>) -> Result<OpResult> {
    valid_ref_name(branch)?;
    let st = status(repo)?;
    if st.merging {
        return Err(GitError::Invalid("已有进行中的合并，请先完成或中止".into()));
    }
    if st.staged + st.unstaged > 0 {
        return Err(GitError::Invalid("工作区有未提交改动，请先提交后再合并".into()));
    }
    ensure_source_clean(repo, branch)?;

    if let Some(target) = target_branch.map(str::trim).filter(|s| !s.is_empty()) {
        valid_ref_name(target)?;
        if target == branch {
            return Err(GitError::Invalid(format!("目标分支不能与源分支相同（{branch}）")));
        }
        let cur = current_branch(repo);
        if cur.as_deref() != Some(target) {
            if !branch_exists(repo, target)
                && run(repo, &["show-ref", "--verify", "--quiet", &format!("refs/remotes/{target}")]).is_err()
            {
                return Err(GitError::Invalid(format!("目标分支 {target} 不存在，请先获取远端或重新选择")));
            }
            if let Some(other) = branch_worktree_path(repo, target)? {
                let other_canon = crate::storage::clean_path(
                    &std::fs::canonicalize(devpulse_core::store::prepare_long_fs_path(&other)).unwrap_or(other.clone()),
                );
                let repo_canon = crate::storage::clean_path(
                    &std::fs::canonicalize(devpulse_core::store::prepare_long_fs_path(repo)).unwrap_or_else(|_| repo.to_path_buf()),
                );
                if other_canon != repo_canon {
                    return Err(GitError::Invalid(format!(
                        "目标分支 {target} 正被其他工作区（{}）检出，请先在该工作区切换分支后再合并",
                        other.display()
                    )));
                }
            }
            checkout(repo, target)?;
        }
    }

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
        run(p, &["config", "core.autocrlf", "false"]).unwrap();
        run(p, &["config", "user.email", "t@example.com"]).unwrap();
        run(p, &["config", "user.name", "t"]).unwrap();
        std::fs::write(p.join("a.txt"), "one\n").unwrap();
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-qm", "init"]).unwrap();
        d
    }

    /// 以指定提交时间（作者时间故意取反向值）创建空提交。
    fn commit_at(p: &Path, subject: &str, secs: i64) {
        let ok = std::process::Command::new("git")
            .current_dir(p)
            .args(["commit", "-q", "--allow-empty", "-m", subject])
            .env("GIT_COMMITTER_DATE", format!("{secs} +0000"))
            .env("GIT_AUTHOR_DATE", format!("{} +0000", 4_000_000_000 - secs))
            .status()
            .unwrap()
            .success();
        assert!(ok, "创建提交失败：{subject}");
    }

    #[test]
    fn log_is_strictly_ordered_by_commit_time_across_branches_and_clock_skew() {
        const DAY: i64 = 86_400;
        // 晚于 init 提交，避免与真实时钟交错
        let t0 = 2_500_000_000;
        let repo = init_repo();
        let p = repo.path();
        run(p, &["checkout", "-qb", "feat/a"]).unwrap();
        commit_at(p, "a1", t0);
        commit_at(p, "a2", t0 + 2 * DAY);
        run(p, &["checkout", "-q", "main"]).unwrap();
        commit_at(p, "m1", t0 + DAY);
        commit_at(p, "m2", t0 + 3 * DAY);
        let subjects = |limit| -> Vec<String> {
            log(p, None, limit, true).unwrap().into_iter().map(|c| c.subject).collect()
        };
        assert_eq!(subjects(10), ["m2", "a2", "m1", "a1", "init"], "并行分支按提交时间交错，不按分支成段");
        assert_eq!(subjects(2), ["m2", "a2"], "截断时保留最新提交");

        // 同一时刻：子提交在父提交之前
        commit_at(p, "m3", t0 + 3 * DAY);
        assert_eq!(subjects(3), ["m3", "m2", "a2"]);

        // 时钟偏差：子提交时间早于父提交，仍严格按提交时间排
        commit_at(p, "skew", t0 + DAY + 60);
        assert_eq!(subjects(10), ["m3", "m2", "a2", "skew", "m1", "a1", "init"]);
        let all = log(p, None, 10, true).unwrap();
        assert!(all.windows(2).all(|w| w[0].committed_at >= w[1].committed_at));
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

    #[test]
    fn ensure_default_longpaths_auto_enables_respects_explicit_false_and_handles_system() {
        let bin = git_bin().expect("git binary");
        let dir = tempdir::TempDir::new();

        // 1. 未配置 global 且无 system 时：自动写入 --global core.longpaths true，返回 auto_enabled；再次检查返回 enabled
        let g1 = dir.path().join("global1.gitconfig");
        let g1s = g1.to_string_lossy().to_string();
        let env1 = [("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_GLOBAL", g1s.as_str())];
        let r1 = ensure_default_longpaths_with(&bin, &env1);
        assert!(r1.enabled, "应默认开启 core.longpaths: {r1:?}");
        assert_eq!(r1.state, "auto_enabled");
        assert_eq!(read_git_bool_config(&bin, "--global", "core.longpaths", &env1), Some(true));

        let r1_again = ensure_default_longpaths_with(&bin, &env1);
        assert!(r1_again.enabled);
        assert_eq!(r1_again.state, "enabled");

        // 2. 用户在 --global 显式设为 false 时：尊重用户设置，不静默覆盖；显式一键开启后转为 enabled
        let g2 = dir.path().join("global2.gitconfig");
        std::fs::write(&g2, "[core]\n\tlongpaths = false\n").unwrap();
        let g2s = g2.to_string_lossy().to_string();
        let env2 = [("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_GLOBAL", g2s.as_str())];
        let r2 = ensure_default_longpaths_with(&bin, &env2);
        assert!(!r2.enabled);
        assert_eq!(r2.state, "disabled");
        assert_eq!(read_git_bool_config(&bin, "--global", "core.longpaths", &env2), Some(false));

        enable_global_longpaths_with(&bin, &env2).unwrap();
        let r2_after = ensure_default_longpaths_with(&bin, &env2);
        assert!(r2_after.enabled);
        assert_eq!(r2_after.state, "enabled");

        // 3. 系统级 gitconfig 已设为 true 且 global 未设置时：直接视为 enabled 且不写入 global 文件
        let g3 = dir.path().join("global3.gitconfig");
        let sys3 = dir.path().join("system3.gitconfig");
        std::fs::write(&sys3, "[core]\n\tlongpaths = true\n").unwrap();
        let g3s = g3.to_string_lossy().to_string();
        let sys3s = sys3.to_string_lossy().to_string();
        let env3 = [("GIT_CONFIG_SYSTEM", sys3s.as_str()), ("GIT_CONFIG_GLOBAL", g3s.as_str())];
        let r3 = ensure_default_longpaths_with(&bin, &env3);
        assert!(r3.enabled);
        assert_eq!(r3.state, "enabled");
        assert!(!g3.exists(), "系统级已启用时不应多余创建全局 gitconfig");

        // 4. 全局配置路径不可写（指向目录）时：安全降级返回 unset 并携带错误，不 panic
        let g4_dir = dir.path().join("unwritable-dir");
        std::fs::create_dir_all(&g4_dir).unwrap();
        let g4s = g4_dir.to_string_lossy().to_string();
        let env4 = [("GIT_CONFIG_NOSYSTEM", "1"), ("GIT_CONFIG_GLOBAL", g4s.as_str())];
        let r4 = ensure_default_longpaths_with(&bin, &env4);
        assert!(!r4.enabled);
        assert_eq!(r4.state, "unset");
        assert!(r4.error.is_some());
    }

    #[test]
    fn long_path_worktree_root_add_inspect_commit_reattach_and_remove() {
        let repo = init_repo();
        let p = repo.path();
        let wt_base = tempdir::TempDir::new();
        // 构造超过 270 字符的 worktree 根目录（覆盖 Windows MAX_PATH=260 与父目录逼近阈值场景）
        let deep_parent = wt_base
            .path()
            .join("segment_alpha_0123456789_0123456789_0123456789")
            .join("segment_bravo_0123456789_0123456789_0123456789")
            .join("segment_charlie_0123456789_0123456789_0123456789")
            .join("segment_delta_0123456789_0123456789_0123456789");
        let long_wt = deep_parent.join("worktree-root-long-01");
        assert!(
            long_wt.to_string_lossy().len() >= 260,
            "worktree 根路径须超过 260 字符以覆盖长路径回归: len={}",
            long_wt.to_string_lossy().len()
        );

        let base = add_worktree(p, &long_wt, "devpulse/long-wt-root").unwrap();
        assert!(devpulse_core::store::prepare_long_fs_path(&long_wt).is_dir());

        // 模拟临时别名回写后，admin gitdir 与 .git 指向真实路径
        sync_worktree_gitdir_backpointers(p, &long_wt, None);
        let ws = inspect_worktree(&long_wt).unwrap();
        assert!(ws.clean && ws.dirty_count == 0 && !ws.in_progress_op);
        assert_eq!(ws.branch.as_deref(), Some("devpulse/long-wt-root"));

        // 在长路径 worktree 根内创建未跟踪文件、统计 diff 并提交
        let new_file = devpulse_core::store::prepare_long_fs_path(&long_wt.join("deep_note.txt"));
        std::fs::write(&new_file, "line1\nline2\n").unwrap();
        let stats = diff_stat(&long_wt, &base).unwrap();
        assert!(stats.iter().any(|f| f.path == "deep_note.txt" && f.additions == 2));
        commit_all(&long_wt, "feat: commit inside long worktree root").unwrap();
        let tip = head_commit(&long_wt).unwrap();

        // 干净移除长路径 worktree，分支保留
        assert!(remove_worktree(p, &long_wt, false).unwrap());
        assert!(!devpulse_core::store::prepare_long_fs_path(&long_wt).exists());
        assert!(branch_exists(p, "devpulse/long-wt-root"));

        // 在同一超长 worktree 根重建恢复，提交与文件完好
        let restored = reattach_worktree(p, &long_wt, "devpulse/long-wt-root", Some(&base)).unwrap();
        assert_eq!(restored, tip);
        assert_eq!(
            std::fs::read_to_string(devpulse_core::store::prepare_long_fs_path(&long_wt.join("deep_note.txt"))).unwrap(),
            "line1\nline2\n"
        );
        assert!(remove_worktree(p, &long_wt, false).unwrap());
    }

    #[test]
    fn build_worktree_dir_compacts_leaf_when_exec_dir_is_long() {
        let short_root = PathBuf::from("/tmp/worktrees");
        assert_eq!(
            crate::engine::build_worktree_dir(&short_root, "my-project", "abcd1234"),
            short_root.join("my-project-abcd1234")
        );
        let long_root = PathBuf::from(format!("/{}/worktrees", "a".repeat(165)));
        assert_eq!(
            crate::engine::build_worktree_dir(&long_root, "very-long-project-slug", "abcd1234"),
            long_root.join("abcd1234")
        );
    }

    #[test]
    fn computes_hermesh_git_delivery_states_across_clean_dirty_unpushed_pushed_merged() {
        use devpulse_core::model::{LocalTaskGitTarget, WorkspaceMode};

        // 构造带远端裸仓的真实测试仓库
        let bare = tempdir::TempDir::new();
        run(bare.path(), &["init", "--bare"]).unwrap();
        let repo = tempdir::TempDir::new();
        let p = repo.path();
        run(p, &["init"]).unwrap();
        run(p, &["config", "user.name", "Test"]).unwrap();
        run(p, &["config", "user.email", "test@example.com"]).unwrap();
        std::fs::write(p.join("README.md"), "init\n").unwrap();
        commit_all(p, "init").unwrap();
        let main_branch = current_branch(p).unwrap();
        run(p, &["remote", "add", "origin", bare.path().to_str().unwrap()]).unwrap();
        run(p, &["push", "-u", "origin", &main_branch]).unwrap();

        let wt_root = tempdir::TempDir::new();

        // 1. 干净无提交分支 -> Clean（批量标记不应误标 merged 或 pushed）
        let wt_clean = wt_root.path().join("clean");
        let base_clean = add_worktree(p, &wt_clean, "devpulse/clean").unwrap();
        let gl_clean = glance_with_context(&wt_clean, &base_clean, Some("devpulse/clean"), false).unwrap();
        assert_eq!(gl_clean.git_state, GitDeliveryState::Clean);
        assert_eq!(gl_clean.dirty_files, 0);

        // 2. 未提交改动 -> Dirty
        let wt_dirty = wt_root.path().join("dirty");
        let base_dirty = add_worktree(p, &wt_dirty, "devpulse/dirty").unwrap();
        std::fs::write(wt_dirty.join("wip.txt"), "draft\n").unwrap();
        let gl_dirty = glance_with_context(&wt_dirty, &base_dirty, Some("devpulse/dirty"), false).unwrap();
        assert_eq!(gl_dirty.git_state, GitDeliveryState::Dirty);
        assert_eq!(gl_dirty.dirty_files, 1);

        // 3. 本地提交未推送 -> Unpushed
        let wt_unpushed = wt_root.path().join("unpushed");
        let base_unpushed = add_worktree(p, &wt_unpushed, "devpulse/unpushed").unwrap();
        std::fs::write(wt_unpushed.join("local.txt"), "local commit\n").unwrap();
        commit_all(&wt_unpushed, "feat: local only").unwrap();
        let gl_unpushed = glance_with_context(&wt_unpushed, &base_unpushed, Some("devpulse/unpushed"), false).unwrap();
        assert_eq!(gl_unpushed.git_state, GitDeliveryState::Unpushed);
        assert_eq!(gl_unpushed.commits_ahead, 1);

        // 4. 已推送分支 -> Pushed
        let wt_pushed = wt_root.path().join("pushed");
        let base_pushed = add_worktree(p, &wt_pushed, "devpulse/pushed").unwrap();
        std::fs::write(wt_pushed.join("pushed.txt"), "pushed commit\n").unwrap();
        commit_all(&wt_pushed, "feat: pushed work").unwrap();
        run(&wt_pushed, &["push", "-u", "origin", "devpulse/pushed"]).unwrap();
        let gl_pushed = glance_with_context(&wt_pushed, &base_pushed, Some("devpulse/pushed"), false).unwrap();
        assert_eq!(gl_pushed.git_state, GitDeliveryState::Pushed);
        assert_eq!(gl_pushed.commits_ahead, 0);

        // 5. 已合并回主分支 -> Merged
        let wt_merged = wt_root.path().join("merged");
        let base_merged = add_worktree(p, &wt_merged, "devpulse/merged").unwrap();
        std::fs::write(wt_merged.join("merged.txt"), "merged commit\n").unwrap();
        commit_all(&wt_merged, "feat: merged work").unwrap();
        let mr = merge(p, "devpulse/merged", None).unwrap();
        assert!(mr.ok, "merge into main failed: {:?}", mr.message);
        let gl_merged = glance_with_context(&wt_merged, &base_merged, Some("devpulse/merged"), false).unwrap();
        assert_eq!(gl_merged.git_state, GitDeliveryState::Merged);
        assert_eq!(gl_merged.target_ref.as_deref(), Some(main_branch.as_str()));

        // 6. 已推送后又改脏工作区 -> 降级回 Dirty（侧栏不误显绿标）
        let wt_pushed_dirty = wt_root.path().join("pushed-dirty");
        let base_pd = add_worktree(p, &wt_pushed_dirty, "devpulse/pushed-dirty").unwrap();
        std::fs::write(wt_pushed_dirty.join("pd.txt"), "v1\n").unwrap();
        commit_all(&wt_pushed_dirty, "feat: v1").unwrap();
        run(&wt_pushed_dirty, &["push", "-u", "origin", "devpulse/pushed-dirty"]).unwrap();
        std::fs::write(wt_pushed_dirty.join("pd.txt"), "v2 uncommitted\n").unwrap();

        let targets = vec![
            LocalTaskGitTarget {
                task_id: "t-clean".into(),
                project_path: Some(p.to_string_lossy().into()),
                workspace_mode: WorkspaceMode::Worktree,
                cwd: Some(wt_clean.to_string_lossy().into()),
                branch: Some("devpulse/clean".into()),
                base_commit: Some(base_clean),
                target_branch: None,
            },
            LocalTaskGitTarget {
                task_id: "t-unpushed".into(),
                project_path: Some(p.to_string_lossy().into()),
                workspace_mode: WorkspaceMode::Worktree,
                cwd: Some(wt_unpushed.to_string_lossy().into()),
                branch: Some("devpulse/unpushed".into()),
                base_commit: Some(base_unpushed),
                target_branch: None,
            },
            LocalTaskGitTarget {
                task_id: "t-pushed".into(),
                project_path: Some(p.to_string_lossy().into()),
                workspace_mode: WorkspaceMode::Worktree,
                cwd: Some(wt_pushed.to_string_lossy().into()),
                branch: Some("devpulse/pushed".into()),
                base_commit: Some(base_pushed),
                target_branch: None,
            },
            LocalTaskGitTarget {
                task_id: "t-merged".into(),
                project_path: Some(p.to_string_lossy().into()),
                workspace_mode: WorkspaceMode::Worktree,
                cwd: Some(wt_merged.to_string_lossy().into()),
                branch: Some("devpulse/merged".into()),
                base_commit: Some(base_merged),
                target_branch: None,
            },
            LocalTaskGitTarget {
                task_id: "t-pushed-dirty".into(),
                project_path: Some(p.to_string_lossy().into()),
                workspace_mode: WorkspaceMode::Worktree,
                cwd: Some(wt_pushed_dirty.to_string_lossy().into()),
                branch: Some("devpulse/pushed-dirty".into()),
                base_commit: Some(base_pd),
                target_branch: None,
            },
        ];

        let marks = batch_task_git_marks(&targets);
        assert!(!marks.contains_key("t-clean"), "无新提交分支不应返回交付标记");
        assert_eq!(marks["t-unpushed"].state, GitDeliveryState::Unpushed);
        assert_eq!(marks["t-pushed"].state, GitDeliveryState::Pushed);
        assert_eq!(marks["t-merged"].state, GitDeliveryState::Merged);
        assert_eq!(marks["t-pushed-dirty"].state, GitDeliveryState::Dirty);
        assert_eq!(marks["t-pushed-dirty"].dirty_files, 1);
    }

    #[test]
    fn parse_shortstat_and_batch_diff_totals_cover_active_and_released_worktrees() {
        use devpulse_core::model::{DiffLineTotals, LocalTaskGitTarget, WorkspaceMode};

        assert_eq!(
            parse_shortstat(" 3 files changed, 128 insertions(+), 45 deletions(-)\n"),
            DiffLineTotals { additions: 128, deletions: 45 }
        );
        assert_eq!(
            parse_shortstat(" 1 file changed, 7 insertions(+)\n"),
            DiffLineTotals { additions: 7, deletions: 0 }
        );
        assert_eq!(
            parse_shortstat(" 2 files changed, 9 deletions(-)\n"),
            DiffLineTotals { additions: 0, deletions: 9 }
        );
        assert_eq!(parse_shortstat(""), DiffLineTotals { additions: 0, deletions: 0 });

        let dir = tempdir::TempDir::new();
        let p = dir.path();
        run(p, &["init", "-b", "main"]).unwrap();
        run(p, &["config", "user.name", "t"]).unwrap();
        run(p, &["config", "user.email", "t@t"]).unwrap();
        std::fs::write(p.join("a.txt"), "l1\nl2\nl3\n").unwrap();
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-m", "init"]).unwrap();
        let base = head_commit(p).unwrap();

        // 活跃 worktree：修改 1 行 + 删除 1 行 + 新增未跟踪文件 2 行 => +3 / -2
        let wt1 = p.join("wt-active");
        add_worktree_from(p, &wt1, "devpulse/diff-active", Some(&base)).unwrap();
        std::fs::write(wt1.join("a.txt"), "l1\nchanged\n").unwrap();
        std::fs::write(wt1.join("new.txt"), "n1\nn2\n").unwrap();

        // 已释放 worktree（仅留分支提交）：新增 4 行 => +4 / -0
        let wt2 = p.join("wt-released");
        add_worktree_from(p, &wt2, "devpulse/diff-released", Some(&base)).unwrap();
        std::fs::write(wt2.join("b.txt"), "b1\nb2\nb3\nb4\n").unwrap();
        run(&wt2, &["add", "."]).unwrap();
        run(&wt2, &["commit", "-m", "add b"]).unwrap();
        remove_worktree(p, &wt2, true).unwrap();

        let targets = vec![
            LocalTaskGitTarget {
                task_id: "t-active".into(),
                project_path: Some(p.to_string_lossy().into()),
                workspace_mode: WorkspaceMode::Worktree,
                cwd: Some(wt1.to_string_lossy().into()),
                branch: Some("devpulse/diff-active".into()),
                base_commit: Some(base.clone()),
                target_branch: None,
            },
            LocalTaskGitTarget {
                task_id: "t-released".into(),
                project_path: Some(p.to_string_lossy().into()),
                workspace_mode: WorkspaceMode::Worktree,
                cwd: Some(wt2.to_string_lossy().into()),
                branch: Some("devpulse/diff-released".into()),
                base_commit: Some(base),
                target_branch: None,
            },
        ];

        let totals = batch_task_diff_totals(&targets, None);
        assert_eq!(totals["t-active"], DiffLineTotals { additions: 3, deletions: 2 });
        assert_eq!(totals["t-released"], DiffLineTotals { additions: 4, deletions: 0 });
    }

    #[test]
    fn local_commits_since_tracks_multi_branch_and_time_window() {
        let repo = init_repo();
        let p = repo.path();

        // 在 feat/login 分支提交一条独有提交
        run(p, &["checkout", "-qb", "feat/login"]).unwrap();
        std::fs::write(p.join("login.txt"), "ok\n").unwrap();
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-qm", "feat(auth): 登录表单校验"]).unwrap();

        // 在会话分支 devpulse/s99 提交一条独有提交
        run(p, &["checkout", "-q", "main"]).unwrap();
        run(p, &["checkout", "-qb", "devpulse/s99"]).unwrap();
        std::fs::write(p.join("exp.txt"), "exp\n").unwrap();
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-qm", "chore: 临时实验"]).unwrap();

        // 切回 main 提交并创建 release/v1 指向同一提交（多分支包含）
        run(p, &["checkout", "-q", "main"]).unwrap();
        std::fs::write(p.join("ui.txt"), "ui\n").unwrap();
        run(p, &["add", "."]).unwrap();
        run(p, &["commit", "-qm", "fix(ui): 修复顶部对齐"]).unwrap();
        run(p, &["branch", "release/v1"]).unwrap();

        let report = local_commits_since(p, 0, 100).unwrap();
        assert_eq!(report.current_branch.as_deref(), Some("main"));
        assert!(!report.truncated);
        assert_eq!(report.commits.len(), 4, "跨分支提交按 SHA 去重，共 4 条");

        let find = |subj: &str| report.commits.iter().find(|c| c.subject == subj).expect(subj);

        let init_c = find("init");
        assert_eq!(init_c.branches.len(), 4, "init 被全部 4 个本地分支包含");
        assert_eq!(init_c.branches[0], "main", "当前主干分支优先排第一位");
        assert_eq!(init_c.branches.last().map(String::as_str), Some("devpulse/s99"), "会话分支排在常规分支之后");

        let ui_c = find("fix(ui): 修复顶部对齐");
        assert_eq!(ui_c.branches, vec!["main".to_string(), "release/v1".to_string()]);

        let feat_c = find("feat(auth): 登录表单校验");
        assert_eq!(feat_c.branches, vec!["feat/login".to_string()]);

        let sess_c = find("chore: 临时实验");
        assert_eq!(sess_c.branches, vec!["devpulse/s99".to_string()]);

        // 未来时间窗口应过滤全部旧提交
        let future_ms = devpulse_core::ids::now_ms() + 86_400_000;
        let empty_window = local_commits_since(p, future_ms, 100).unwrap();
        assert!(empty_window.commits.is_empty());
        assert_eq!(empty_window.branches.len(), 4);

        // 空仓库（尚无任何提交）应安全返回空结果而非报错
        let empty_dir = tempdir::TempDir::new();
        run(empty_dir.path(), &["init", "-q", "-b", "main"]).unwrap();
        let empty_repo = local_commits_since(empty_dir.path(), 0, 100).unwrap();
        assert!(empty_repo.commits.is_empty());

        // 非 Git 目录返回错误
        let plain_dir = tempdir::TempDir::new();
        assert!(local_commits_since(plain_dir.path(), 0, 100).is_err());
    }

    #[test]
    fn local_commits_since_only_returns_own_commits() {
        let repo = init_repo();
        let p = repo.path();
        run(p, &["config", "user.name", "Me"]).unwrap();
        run(p, &["config", "user.email", "me@example.com"]).unwrap();
        let commit = |name: &str, email: &str, subject: &str| {
            let author = format!("--author={name} <{email}>");
            run(p, &["commit", "-q", "--allow-empty", &author, "-m", subject]).unwrap();
        };
        commit("Me", "ME@example.com", "本人：邮箱大小写不同");
        commit("Old Name", "me@example.com", "本人：改过名字");
        commit("Me", "someone@example.com", "他人：恰好同名");
        for i in 0..3 {
            commit("Peer", "peer@example.com", &format!("他人 {i}"));
        }

        let r = local_commits_since(p, 0, 2).unwrap();
        assert_eq!(r.identity.as_deref(), Some("Me <me@example.com>"));
        let mut subjects: Vec<_> = r.commits.iter().map(|c| c.subject.as_str()).collect();
        subjects.sort_unstable();
        assert_eq!(subjects, ["本人：改过名字", "本人：邮箱大小写不同"]);
        assert!(r.commits.iter().all(|c| c.branches == ["main"]), "归属须穿过他人提交传播");
        assert!(!r.truncated, "他人提交不占条数上限");
        assert!(local_commits_since(p, 0, 1).unwrap().truncated);

        // .mailmap 把旧邮箱归到本人
        std::fs::write(p.join(".mailmap"), "Me <me@example.com> <someone@example.com>\n").unwrap();
        assert_eq!(local_commits_since(p, 0, 100).unwrap().commits.len(), 3);
    }

    #[test]
    fn guessed_email_falls_back_to_name() {
        let id = |guessed| CommitIdentity { name: "Me".into(), email: "me@mac.local".into(), email_is_guessed: guessed };
        assert!(id(true).matches("Me", "me@mac.lan"), "主机名变化后仍认得本人");
        assert!(!id(true).matches("Peer", "peer@mac.lan"));
        assert!(!id(false).matches("Me", "me@mac.lan"), "已配置邮箱时只认邮箱");
    }

    #[test]
    fn worktree_preflight_detects_healthy_locks_empty_devpulse_branch_disk_and_permissions() {
        use devpulse_core::model::WorkspaceMode;

        // 1. 健康仓库（feat 分支）-> 支持 worktree，同时附带分支保护提醒文案
        let dir = tempdir::TempDir::new();
        let repo = dir.path().join("demo-repo");
        let exec_wt = dir.path().join("exec").join("worktrees");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&exec_wt).unwrap();
        run(&repo, &["init", "-b", "feat"]).unwrap();
        run(&repo, &["config", "user.name", "Tester"]).unwrap();
        run(&repo, &["config", "user.email", "tester@example.com"]).unwrap();

        // 空仓库（无提交）-> 预检失败，默认降级 in_place
        let pf_empty = preflight_worktree(&repo, &exec_wt);
        assert!(!pf_empty.supported);
        assert_eq!(pf_empty.recommended_mode, WorkspaceMode::InPlace);
        assert!(pf_empty.reason.as_deref().unwrap_or("").contains("还没有任何提交"));

        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        run(&repo, &["add", "."]).unwrap();
        run(&repo, &["commit", "-q", "-m", "chore: init"]).unwrap();

        let pf_ok = preflight_worktree(&repo, &exec_wt);
        assert!(pf_ok.supported, "健康仓库预检应通过: {:?}", pf_ok);
        assert_eq!(pf_ok.recommended_mode, WorkspaceMode::Worktree);
        assert_eq!(pf_ok.current_branch.as_deref(), Some("feat"));
        assert!(!pf_ok.protected_branch);
        assert!(pf_ok.branch_protection_notice.as_deref().unwrap_or("").contains("feat"));

        // 2. 锁文件残留（.git/index.lock）-> 预检失败并精确定位锁文件
        let lock_file = repo.join(".git").join("index.lock");
        std::fs::write(&lock_file, b"locked").unwrap();
        let pf_lock = preflight_worktree(&repo, &exec_wt);
        assert!(!pf_lock.supported);
        assert_eq!(pf_lock.recommended_mode, WorkspaceMode::InPlace);
        assert!(pf_lock.reason.as_deref().unwrap_or("").contains("index.lock"));
        assert!(pf_lock.checks.iter().any(|c| c.id == "lock_files" && !c.ok));
        std::fs::remove_file(&lock_file).unwrap();

        // 3. 存在同名本地分支 devpulse -> 与 devpulse/* 冲突，预检拦截
        run(&repo, &["branch", "devpulse"]).unwrap();
        let pf_conflict = preflight_worktree(&repo, &exec_wt);
        assert!(!pf_conflict.supported);
        assert_eq!(pf_conflict.recommended_mode, WorkspaceMode::InPlace);
        assert!(pf_conflict.reason.as_deref().unwrap_or("").contains("devpulse"));
        run(&repo, &["branch", "-D", "devpulse"]).unwrap();

        // 4. 磁盘可用空间低于阈值 -> 预检失败并降级
        let pf_disk = preflight_worktree_with_min_free_bytes(&repo, &exec_wt, u64::MAX);
        assert!(!pf_disk.supported);
        assert_eq!(pf_disk.recommended_mode, WorkspaceMode::InPlace);
        assert!(pf_disk.checks.iter().any(|c| c.id == "disk_space" && !c.ok));

        // 5. 执行区路径指向普通文件（不可写目录）-> permissions 检查失败并降级
        let bad_exec = dir.path().join("not-a-dir");
        std::fs::write(&bad_exec, b"file").unwrap();
        let pf_perm = preflight_worktree(&repo, &bad_exec);
        assert!(!pf_perm.supported);
        assert_eq!(pf_perm.recommended_mode, WorkspaceMode::InPlace);
        assert!(pf_perm.checks.iter().any(|c| c.id == "permissions" && !c.ok));

        // 6. 非 Git 目录 -> worktree_support 失败并降级
        let plain = dir.path().join("plain-dir");
        std::fs::create_dir_all(&plain).unwrap();
        let pf_plain = preflight_worktree(&plain, &exec_wt);
        assert!(!pf_plain.supported);
        assert_eq!(pf_plain.recommended_mode, WorkspaceMode::InPlace);
        assert!(pf_plain.reason.as_deref().unwrap_or("").contains("不是 Git 仓库"));

        // 7. 受保护分支判定与提示文案
        assert!(is_protected_branch(Some("main")));
        assert!(is_protected_branch(Some("master")));
        assert!(is_protected_branch(Some("release/1.2")));
        assert!(!is_protected_branch(Some("feat")));
        let (prot_main, msg_main) = format_branch_protection_notice(Some("main"));
        assert!(prot_main && msg_main.contains("受保护分支") && msg_main.contains("main"));
        let (prot_feat, msg_feat) = format_branch_protection_notice(Some("feat"));
        assert!(!prot_feat && msg_feat.contains("分支保护提醒") && msg_feat.contains("feat"));
    }

    #[test]
    fn merged_detection_handles_squash_cherry_pick_and_multi_branch_targets() {
        use devpulse_core::model::{LocalTaskGitTarget, WorkspaceMode};

        let repo = tempdir::TempDir::new();
        let p = repo.path();
        run(p, &["init", "-b", "main"]).unwrap();
        run(p, &["config", "user.name", "Test"]).unwrap();
        run(p, &["config", "user.email", "test@example.com"]).unwrap();
        std::fs::write(p.join("README.md"), "init\n").unwrap();
        std::fs::write(p.join("app.txt"), "base\n").unwrap();
        commit_all(p, "chore: init").unwrap();
        run(p, &["branch", "dev"]).unwrap();

        let wt_root = tempdir::TempDir::new();

        // 1. Squash merge 到 main 且之后 main 继续推进（含再改同一文件），仍应识别为已合并
        let wt_squash = wt_root.path().join("squash");
        let base_squash = add_worktree(p, &wt_squash, "devpulse/squash-feat").unwrap();
        std::fs::write(wt_squash.join("app.txt"), "base\nfeature line 1\n").unwrap();
        commit_all(&wt_squash, "feat: step 1").unwrap();
        std::fs::write(wt_squash.join("app.txt"), "base\nfeature line 1\nfeature line 2\n").unwrap();
        commit_all(&wt_squash, "feat: step 2").unwrap();
        run(p, &["merge", "--squash", "devpulse/squash-feat"]).unwrap();
        run(p, &["commit", "-m", "feat: squash merged release"]).unwrap();
        // 模拟发版后继续改同一文件（触发 patch-id 兜底路径）
        std::fs::write(p.join("app.txt"), "base\nfeature line 1\nfeature line 2\nrelease v1.0\n").unwrap();
        commit_all(p, "chore: release bump").unwrap();

        let gl_squash = glance_with_targets(&wt_squash, &base_squash, Some("devpulse/squash-feat"), false, Some(p), None).unwrap();
        assert_eq!(gl_squash.git_state, GitDeliveryState::Merged);
        assert_eq!(gl_squash.target_ref.as_deref(), Some("main"));
        assert_eq!(gl_squash.merged_into.as_deref(), Some("main"));

        // 2. Cherry-pick 到 main（提交哈希不同），也应识别为已合并
        let wt_cherry = wt_root.path().join("cherry");
        let base_cherry = add_worktree(p, &wt_cherry, "devpulse/cherry-feat").unwrap();
        std::fs::write(wt_cherry.join("cherry.txt"), "picked\n").unwrap();
        commit_all(&wt_cherry, "fix: cherry picked").unwrap();
        let cherry_sha = head_commit(&wt_cherry).unwrap();
        run(p, &["cherry-pick", &cherry_sha]).unwrap();

        let gl_cherry = glance_with_targets(&wt_cherry, &base_cherry, Some("devpulse/cherry-feat"), false, Some(p), None).unwrap();
        assert_eq!(gl_cherry.git_state, GitDeliveryState::Merged);
        assert_eq!(gl_cherry.target_ref.as_deref(), Some("main"));

        // 3. 多分支：主目录切到 dev，新建分支合入 dev 后应显示已合入 dev；切目标为 main 时应显示未合入 main 且提示已合入 dev
        checkout(p, "dev").unwrap();
        let wt_dev = wt_root.path().join("dev-task");
        let base_dev = add_worktree(p, &wt_dev, "devpulse/dev-only").unwrap();
        std::fs::write(wt_dev.join("dev.txt"), "dev change\n").unwrap();
        commit_all(&wt_dev, "feat: dev change").unwrap();

        let gl_before = glance_with_targets(&wt_dev, &base_dev, Some("devpulse/dev-only"), false, Some(p), None).unwrap();
        assert_eq!(gl_before.git_state, GitDeliveryState::Unpushed);
        assert_eq!(gl_before.target_ref.as_deref(), Some("dev"));
        assert_eq!(gl_before.project_branch.as_deref(), Some("dev"));
        assert!(!gl_before.target_pinned);

        // 主目录切回 main，通过 merge_into 直接指定目标分支 dev 完成切换与合并
        checkout(p, "main").unwrap();
        let mr = merge_into(p, "devpulse/dev-only", Some("dev"), None).unwrap();
        assert!(mr.ok, "merge_into dev failed: {}", mr.message);
        assert_eq!(current_branch(p).as_deref(), Some("dev"));

        let gl_after_dev = glance_with_targets(&wt_dev, &base_dev, Some("devpulse/dev-only"), false, Some(p), None).unwrap();
        assert_eq!(gl_after_dev.git_state, GitDeliveryState::Merged);
        assert_eq!(gl_after_dev.target_ref.as_deref(), Some("dev"));
        assert_eq!(gl_after_dev.merged_into.as_deref(), Some("dev"));

        // 显式将目标切换为 main：尚未合入 main，同时带出已合入 dev 的提示
        let gl_pinned_main = glance_with_targets(&wt_dev, &base_dev, Some("devpulse/dev-only"), false, Some(p), Some("main")).unwrap();
        assert_eq!(gl_pinned_main.git_state, GitDeliveryState::Unpushed);
        assert_eq!(gl_pinned_main.target_ref.as_deref(), Some("main"));
        assert!(gl_pinned_main.target_pinned);
        assert_eq!(gl_pinned_main.merged_into.as_deref(), Some("dev"));

        // 主目录虽在 dev，但此前已合入 main 发版的分支仍保持已合并至 main
        let gl_old_main = glance_with_targets(&wt_squash, &base_squash, Some("devpulse/squash-feat"), false, Some(p), None).unwrap();
        assert_eq!(gl_old_main.git_state, GitDeliveryState::Merged);
        assert_eq!(gl_old_main.target_ref.as_deref(), Some("main"));

        // 4. 侧栏批量标记同样准确覆盖 squash / cherry-pick / 多分支 / 用户锁定目标
        let marks = batch_task_git_marks(&[
            LocalTaskGitTarget {
                task_id: "t-squash".into(),
                project_path: Some(p.to_string_lossy().into()),
                workspace_mode: WorkspaceMode::Worktree,
                cwd: Some(wt_squash.to_string_lossy().into()),
                branch: Some("devpulse/squash-feat".into()),
                base_commit: Some(base_squash),
                target_branch: None,
            },
            LocalTaskGitTarget {
                task_id: "t-cherry".into(),
                project_path: Some(p.to_string_lossy().into()),
                workspace_mode: WorkspaceMode::Worktree,
                cwd: Some(wt_cherry.to_string_lossy().into()),
                branch: Some("devpulse/cherry-feat".into()),
                base_commit: Some(base_cherry),
                target_branch: None,
            },
            LocalTaskGitTarget {
                task_id: "t-dev".into(),
                project_path: Some(p.to_string_lossy().into()),
                workspace_mode: WorkspaceMode::Worktree,
                cwd: Some(wt_dev.to_string_lossy().into()),
                branch: Some("devpulse/dev-only".into()),
                base_commit: Some(base_dev.clone()),
                target_branch: None,
            },
            LocalTaskGitTarget {
                task_id: "t-dev-pinned-main".into(),
                project_path: Some(p.to_string_lossy().into()),
                workspace_mode: WorkspaceMode::Worktree,
                cwd: Some(wt_dev.to_string_lossy().into()),
                branch: Some("devpulse/dev-only".into()),
                base_commit: Some(base_dev),
                target_branch: Some("main".into()),
            },
        ]);
        assert_eq!(marks["t-squash"].state, GitDeliveryState::Merged);
        assert_eq!(marks["t-squash"].target_ref.as_deref(), Some("main"));
        assert_eq!(marks["t-cherry"].state, GitDeliveryState::Merged);
        assert_eq!(marks["t-cherry"].target_ref.as_deref(), Some("main"));
        assert_eq!(marks["t-dev"].state, GitDeliveryState::Merged);
        assert_eq!(marks["t-dev"].target_ref.as_deref(), Some("dev"));
        assert_eq!(marks["t-dev-pinned-main"].state, GitDeliveryState::Unpushed);
        assert_eq!(marks["t-dev-pinned-main"].target_ref.as_deref(), Some("main"));

        // 5. 目标分支与源分支同名或主目录有未提交改动时，merge_into 安全拒绝
        assert!(merge_into(p, "devpulse/dev-only", Some("devpulse/dev-only"), None).is_err());
        std::fs::write(p.join("README.md"), "dirty\n").unwrap();
        assert!(merge_into(p, "devpulse/dev-only", Some("main"), None).is_err());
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
