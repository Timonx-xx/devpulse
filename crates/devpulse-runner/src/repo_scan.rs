//! 查找本机已有的 Git 仓库：只读目录结构与 `.git` 元信息，不启动 git、不读代码内容。
//! 限深度、限时、可取消；不进入依赖目录、应用数据、系统受保护目录与 worktree。

use std::{
    collections::{HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, UNIX_EPOCH},
};

use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FoundRepo {
    pub path: String,
    pub name: String,
    /// 当前检出的分支；游离 HEAD 时为空。
    pub branch: Option<String>,
    /// 最近一次提交、切换或暂存的时间（毫秒），读不到为 0。
    pub last_used_at: i64,
    /// 已在 DevPulse 中，由调用方填写。
    pub added: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ScanReport {
    /// 按最近使用倒序。
    pub repos: Vec<FoundRepo>,
    pub scanned_dirs: u32,
    /// 没有权限而跳过的目录数。
    pub denied: u32,
    /// 到达时间或数量上限，结果可能不完整。
    pub truncated: bool,
    pub cancelled: bool,
}

#[derive(Debug, Clone)]
pub struct ScanLimits {
    pub max_depth: usize,
    pub max_time: Duration,
    pub max_repos: usize,
}
impl Default for ScanLimits {
    fn default() -> Self {
        Self { max_depth: 5, max_time: Duration::from_secs(8), max_repos: 200 }
    }
}

/// 不会放仓库、或进去代价很大的目录。
const SKIP: &[&str] = &[
    "node_modules", "bower_components", "target", "vendor", "dist", "build", "out", "venv", "__pycache__", "pods", "deriveddata",
    "worktrees", "$recycle.bin", "system volume information", "windows", "program files", "program files (x86)", "programdata",
];
/// 个人目录第一层不进入：应用数据与媒体目录；macOS 上读「文稿」「桌面」「下载」还会弹出系统授权。
const HOME_SKIP: &[&str] = &[
    "library", "applications", "appdata", "documents", "desktop", "downloads", "pictures", "movies", "videos", "music", "public",
    "onedrive", "dropbox", "saved games", "contacts", "favorites", "links", "searches", "3d objects", "snap",
];

fn skipped(name: &str) -> bool {
    let n = name.to_lowercase();
    n.starts_with('.') || SKIP.contains(&n.as_str()) || [".app", ".photoslibrary", ".bundle", ".framework"].iter().any(|x| n.ends_with(x))
}

/// 默认范围：个人目录；Windows 另加 Documents 下的 GitHub 目录与各盘常用代码目录。
pub fn default_roots(home: &Path) -> Vec<PathBuf> {
    let mut roots = vec![home.to_path_buf()];
    if cfg!(windows) {
        roots.push(home.join("Documents").join("GitHub"));
        for drive in 'C'..='H' {
            for dir in ["dev", "code", "src", "work", "workspace", "project", "projects", "repos", "git"] {
                roots.push(PathBuf::from(format!("{drive}:\\{dir}")));
            }
        }
    }
    roots.retain(|p| p.is_dir());
    roots
}

fn modified_ms(p: &Path) -> i64 {
    fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64)
}

fn describe(dir: &Path) -> FoundRepo {
    let git = dir.join(".git");
    let branch = fs::read_to_string(git.join("HEAD")).ok().and_then(|h| h.trim().strip_prefix("ref: refs/heads/").map(str::to_owned));
    FoundRepo {
        name: dir.file_name().map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into_owned()),
        path: dir.display().to_string(),
        branch,
        last_used_at: ["HEAD", "index", "logs/HEAD"].iter().map(|f| modified_ms(&git.join(f))).max().unwrap_or(0),
        added: false,
    }
}

/// 逐层查找，先浅后深，到时限时已找到的是最靠近根目录的仓库。
pub fn scan(roots: &[PathBuf], home: Option<&Path>, limits: &ScanLimits, cancelled: &dyn Fn() -> bool) -> ScanReport {
    let started = Instant::now();
    let mut report = ScanReport::default();
    let mut seen = HashSet::new();
    let mut queue: VecDeque<(PathBuf, usize)> = roots.iter().map(|r| (r.clone(), 0)).collect();
    while let Some((dir, depth)) = queue.pop_front() {
        if cancelled() {
            report.cancelled = true;
            break;
        }
        if started.elapsed() >= limits.max_time || report.repos.len() >= limits.max_repos {
            report.truncated = true;
            break;
        }
        if !seen.insert(dir.clone()) {
            continue;
        }
        // `.git` 为文件的是 worktree 或子模块，主仓库会单独找到
        if let Ok(meta) = fs::symlink_metadata(dir.join(".git")) {
            if meta.is_dir() && dir.join(".git").join("HEAD").is_file() {
                report.repos.push(describe(&dir));
            }
            continue;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) => {
                report.denied += u32::from(e.kind() == std::io::ErrorKind::PermissionDenied);
                continue;
            }
        };
        report.scanned_dirs += 1;
        if depth >= limits.max_depth {
            continue;
        }
        let at_home = home == Some(dir.as_path());
        for entry in entries.flatten() {
            // 不跟随符号链接，避免绕圈或走出范围
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if skipped(&name) || (at_home && HOME_SKIP.contains(&name.to_lowercase().as_str())) {
                continue;
            }
            queue.push_back((entry.path(), depth + 1));
        }
    }
    report.repos.sort_by(|a, b| b.last_used_at.cmp(&a.last_used_at).then_with(|| a.path.cmp(&b.path)));
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(dir: &Path, branch: &str) {
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(dir.join(".git/HEAD"), format!("ref: refs/heads/{branch}\n")).unwrap();
    }
    fn names(r: &ScanReport) -> Vec<&str> {
        let mut v: Vec<_> = r.repos.iter().map(|x| x.name.as_str()).collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn finds_repos_and_skips_dependencies_worktrees_and_protected_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        repo(&home.join("dev/pay"), "feat/a");
        repo(&home.join("dev/pay/third_party/inner"), "main");
        repo(&home.join("dev/team/ops"), "main");
        repo(&home.join("dev/web/node_modules/pkg"), "main");
        repo(&home.join("Library/cache"), "main");
        repo(&home.join("Documents/private"), "main");
        repo(&home.join(".hidden/x"), "main");
        fs::create_dir_all(home.join("dev/linked")).unwrap();
        fs::write(home.join("dev/linked/.git"), "gitdir: /elsewhere").unwrap();

        let r = scan(&[home.to_path_buf()], Some(home), &ScanLimits::default(), &|| false);
        assert_eq!(names(&r), ["ops", "pay"]);
        let pay = r.repos.iter().find(|x| x.name == "pay").unwrap();
        assert_eq!(pay.branch.as_deref(), Some("feat/a"));
        assert!(pay.last_used_at > 0 && !r.truncated && !r.cancelled);

        // 用户主动选中的目录不受个人目录排除名单限制
        let r = scan(&[home.join("Documents")], Some(home), &ScanLimits::default(), &|| false);
        assert_eq!(names(&r), ["private"]);
    }

    #[test]
    fn honours_depth_time_count_and_cancel() {
        let tmp = tempfile::tempdir().unwrap();
        repo(&tmp.path().join("a/b/c/deep"), "main");
        for n in ["r1", "r2", "r3"] {
            repo(&tmp.path().join(n), "main");
        }
        let roots = [tmp.path().to_path_buf()];
        let with = |max_depth, ms, max_repos| ScanLimits { max_depth, max_time: Duration::from_millis(ms), max_repos };
        assert_eq!(scan(&roots, None, &with(3, 60_000, 99), &|| false).repos.len(), 3);
        assert_eq!(scan(&roots, None, &with(4, 60_000, 99), &|| false).repos.len(), 4);
        let r = scan(&roots, None, &with(9, 60_000, 2), &|| false);
        assert!(r.truncated && r.repos.len() == 2);
        assert!(scan(&roots, None, &with(9, 0, 99), &|| false).truncated);
        let r = scan(&roots, None, &with(9, 60_000, 99), &|| true);
        assert!(r.cancelled && r.repos.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn does_not_follow_symlinks_and_counts_denied() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let tmp = tempfile::tempdir().unwrap();
        let (inside, outside) = (tmp.path().join("in"), tmp.path().join("out"));
        repo(&outside.join("repo"), "main");
        fs::create_dir_all(inside.join("locked")).unwrap();
        symlink(&outside, inside.join("link")).unwrap();
        symlink(&inside, inside.join("loop")).unwrap();
        fs::set_permissions(inside.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let readable = fs::read_dir(inside.join("locked")).is_ok();
        let r = scan(&[inside.clone()], None, &ScanLimits::default(), &|| false);
        fs::set_permissions(inside.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(r.repos.is_empty());
        // root 用户不受权限位限制
        assert_eq!(r.denied, u32::from(!readable));
    }
}
