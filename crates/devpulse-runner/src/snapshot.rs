//! 工作区完整树快照与还原。
//!
//! 撤销点（[`git::create_undo_point`]）只记录 HEAD，回退时会丢掉未提交和未跟踪的内容。这里把整个工作区
//! 写成一棵 Git 树并用引用保住：未提交、未跟踪的文件都在内；**被 Git 忽略的文件与嵌套仓库的内容不在内**。
//! 拍快照不动工作区、暂存区和 HEAD，还原只改动有差异的文件。

use std::io::Write;
use std::path::{Path, PathBuf};

use devpulse_core::ids::now_ms;
use devpulse_core::store::relay::TreeSnapshot;

use crate::git::{self, GitError, Result};

pub const REF_PREFIX: &str = "refs/devpulse/relay/";

/// 用完即删的临时文件（临时索引、路径清单）。
struct TempFile(PathBuf);

impl TempFile {
    fn new(tag: &str) -> Self {
        Self(std::env::temp_dir().join(format!("devpulse-{tag}-{}", devpulse_core::ids::new_id())))
    }

    fn with(tag: &str, bytes: &[u8]) -> Result<Self> {
        let f = Self::new(tag);
        std::fs::File::create(&f.0)?.write_all(bytes)?;
        Ok(f)
    }

    fn path(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(self.0.with_extension("lock"));
    }
}

fn index_path(root: &Path) -> Result<PathBuf> {
    let p = PathBuf::from(git::run(root, &["rev-parse", "--git-path", "index"])?);
    Ok(if p.is_absolute() { p } else { root.join(p) })
}

/// 把当前工作区写成一棵树，返回树哈希。复制现有索引可复用其 stat 缓存，大仓库也只需重新哈希变过的文件。
pub fn worktree_tree(cwd: &Path) -> Result<String> {
    let root = git::toplevel(cwd)?;
    let tmp = TempFile::new("index");
    let index = index_path(&root)?;
    if index.is_file() {
        std::fs::copy(&index, &tmp.0)?;
    }
    let path = tmp.path();
    let env = [("GIT_INDEX_FILE", path.as_str())];
    git::run_with_env(&root, &["-c", "advice.addEmbeddedRepo=false", "add", "-A", "--", "."], &env)?;
    git::run_with_env(&root, &["write-tree"], &env)
}

fn commit_tree(root: &Path, tree: &str, parents: &[&str], message: &str) -> Result<String> {
    let mut args = vec!["-c", "commit.gpgsign=false", "commit-tree", tree, "-m", message];
    for p in parents {
        args.extend(["-p", p]);
    }
    let who = [
        ("GIT_AUTHOR_NAME", "Miaomo"),
        ("GIT_AUTHOR_EMAIL", "miaomo@localhost"),
        ("GIT_COMMITTER_NAME", "Miaomo"),
        ("GIT_COMMITTER_EMAIL", "miaomo@localhost"),
    ];
    git::run_with_env(root, &args, &who)
}

/// 拍下完整快照并写入引用 `refs/devpulse/relay/<name>`。提交结构与 `git stash` 相同：父提交依次为 HEAD、暂存区。
pub fn take(cwd: &Path, name: &str) -> Result<TreeSnapshot> {
    let root = git::toplevel(cwd)?;
    let tree = worktree_tree(&root)?;
    let head = git::head_commit(&root);
    let parents: Vec<&str> = head.as_deref().into_iter().collect();
    // 有未解决的冲突时暂存区无法写成树，此时只保存工作区内容
    let staged = git::run(&root, &["write-tree"]).ok().and_then(|t| commit_tree(&root, &t, &parents, "miaomo: staged").ok());
    let mut all = parents.clone();
    all.extend(staged.as_deref());
    let commit = commit_tree(&root, &tree, &all, "miaomo: workspace snapshot")?;
    let reference = format!("{REF_PREFIX}{name}");
    git::run(&root, &["update-ref", "--create-reflog", &reference, &commit])?;
    Ok(TreeSnapshot { tree, commit, reference, branch: git::current_branch(&root), head, at: now_ms() })
}

/// 两棵树之间有差异的路径（相对仓库根）。`true` 表示目标树里存在该路径。
fn differing(root: &Path, from: &str, to: &str) -> Result<Vec<(String, bool)>> {
    let raw = git::run_bytes(root, &["diff", "--no-ext-diff", "--name-status", "--no-renames", "-z", from, to, "--"])?;
    let mut parts = raw.split(|b| *b == 0).filter(|s| !s.is_empty());
    let mut out = Vec::new();
    while let (Some(st), Some(p)) = (parts.next(), parts.next()) {
        let path = std::str::from_utf8(p).map_err(|_| GitError::Invalid("文件名不是有效的 UTF-8，无法自动还原".into()))?;
        out.push((path.to_string(), st != b"D"));
    }
    Ok(out)
}

/// 把工作区内容还原为 `target`，返回改动过的路径（相对仓库根）。`only` 非空时只还原列出的路径。
///
/// 不负责保存当前内容：调用方必须先 [`take`]。整体还原时一并恢复当时的暂存区与分支位置。
pub fn restore(cwd: &Path, target: &TreeSnapshot, only: Option<&[String]>) -> Result<Vec<String>> {
    let root = git::toplevel(cwd)?;
    if git::inspect_worktree(&root)?.in_progress_op {
        return Err(GitError::Invalid("有进行中的合并或变基，请先完成或中止后再回退".into()));
    }
    let branch = git::current_branch(&root);
    let head = git::head_commit(&root);
    let move_head = only.is_none() && head != target.head;
    if move_head && branch != target.branch {
        return Err(GitError::Invalid(format!(
            "当前位于 {}，快照拍摄于 {}，请先切回原分支再回退",
            branch.as_deref().unwrap_or("游离 HEAD"),
            target.branch.as_deref().unwrap_or("游离 HEAD")
        )));
    }

    let current = worktree_tree(&root)?;
    let mut diff = differing(&root, &current, &target.tree)?;
    if let Some(only) = only {
        diff.retain(|(p, _)| only.iter().any(|o| o == p));
    }
    // 嵌套仓库在树里只是一个指针，内容没有存进快照：动手之前就拒绝，不留还原一半的现场
    let is_dir = |p: &str| std::fs::symlink_metadata(root.join(p)).is_ok_and(|m| m.is_dir());
    if let Some((p, _)) = diff.iter().find(|(p, keep)| !keep && is_dir(p)) {
        return Err(GitError::Invalid(format!("{p} 是嵌套的 Git 仓库，内容不在快照里，请手动处理后再回退")));
    }
    // 先删后写：同一路径在文件与目录之间变化时，写入前要先腾出位置
    for (p, _) in diff.iter().filter(|(_, keep)| !keep) {
        let full = root.join(p);
        if std::fs::symlink_metadata(&full).is_err() {
            continue;
        }
        std::fs::remove_file(&full)?;
        let mut dir = full.parent();
        while let Some(d) = dir.filter(|d| *d != root) {
            if std::fs::remove_dir(d).is_err() {
                break;
            }
            dir = d.parent();
        }
    }
    let keep: Vec<&str> = diff.iter().filter(|(_, keep)| *keep).map(|(p, _)| p.as_str()).collect();
    if !keep.is_empty() {
        let list = TempFile::with("paths", keep.join("\0").as_bytes())?;
        let (src, from) = (format!("--source={}", target.tree), format!("--pathspec-from-file={}", list.path()));
        git::run_with_env(&root, &["restore", &src, "--worktree", &from, "--pathspec-file-nul"], &[("GIT_LITERAL_PATHSPECS", "1")])?;
    }
    if move_head && let Some(h) = target.head.as_deref() {
        git::run(&root, &["reset", "-q", "--soft", h])?;
    }
    if only.is_none() {
        let staged = git::run(&root, &["rev-parse", "--verify", "--quiet", &format!("{}^2^{{tree}}", target.commit)]);
        if let Ok(t) = staged {
            git::run(&root, &["read-tree", &t])?;
            // 只刷新 stat 缓存；有未暂存改动时返回非零属正常
            let _ = git::run(&root, &["update-index", "-q", "--refresh"]);
        }
    }
    Ok(diff.into_iter().map(|(p, _)| p).collect())
}

/// 工作目录相对仓库根的前缀（以 `/` 结尾；位于根目录时为空）。
pub fn prefix(cwd: &Path) -> Result<String> {
    git::run(cwd, &["rev-parse", "--show-prefix"])
}

/// 删除某条接力的各棒快照引用；回退前的保底快照保留，仍可用 Git 找回。
pub fn drop_refs(repo: &Path, relay_id: &str) {
    let pattern = format!("{REF_PREFIX}{relay_id}/");
    let Ok(list) = git::run(repo, &["for-each-ref", "--format=%(refname)", &pattern]) else { return };
    for r in list.lines().filter(|r| !r.contains("/saved-")) {
        let _ = git::run(repo, &["update-ref", "-d", r]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let p = std::fs::canonicalize(dir.path()).unwrap();
        git::run(&p, &["init", "-q", "-b", "main"]).unwrap();
        for (k, v) in [("user.name", "t"), ("user.email", "t@e"), ("commit.gpgsign", "false"), ("core.autocrlf", "false")] {
            git::run(&p, &["config", k, v]).unwrap();
        }
        std::fs::create_dir_all(p.join("src")).unwrap();
        std::fs::write(p.join("src/a.txt"), "one\n").unwrap();
        std::fs::write(p.join("src/b.txt"), "keep\n").unwrap();
        std::fs::write(p.join(".gitignore"), ".env\n").unwrap();
        git::run(&p, &["add", "-A"]).unwrap();
        git::run(&p, &["commit", "-qm", "init"]).unwrap();
        (dir, p)
    }

    fn read(p: &Path, f: &str) -> String {
        std::fs::read_to_string(p.join(f)).unwrap()
    }

    #[test]
    fn restores_uncommitted_untracked_staged_and_commits() {
        let (_d, p) = repo();
        // 用户手上的半成品：已暂存、未暂存、未跟踪各一份
        std::fs::write(p.join("src/a.txt"), "user staged\n").unwrap();
        git::run(&p, &["add", "src/a.txt"]).unwrap();
        std::fs::write(p.join("src/a.txt"), "user unstaged\n").unwrap();
        std::fs::write(p.join("草稿 [1].txt"), "draft\n").unwrap();
        std::fs::write(p.join(".env"), "K=1\n").unwrap();
        let status = git::run(&p, &["status", "--porcelain"]).unwrap();
        let before = take(&p, "r/1-before").unwrap();
        assert_eq!(git::run(&p, &["status", "--porcelain"]).unwrap(), status, "拍快照不得改变暂存区");

        // 本棒：提交、删文件、新建目录、文件变目录
        std::fs::remove_file(p.join("草稿 [1].txt")).unwrap();
        std::fs::remove_file(p.join("src/b.txt")).unwrap();
        std::fs::create_dir_all(p.join("src/b.txt")).unwrap();
        std::fs::write(p.join("src/b.txt/inner"), "x").unwrap();
        std::fs::create_dir_all(p.join("new/deep")).unwrap();
        std::fs::write(p.join("new/deep/f"), "x").unwrap();
        git::run(&p, &["add", "-A"]).unwrap();
        git::run(&p, &["commit", "-qm", "agent"]).unwrap();
        std::fs::write(p.join("src/a.txt"), "agent\n").unwrap();
        std::fs::write(p.join(".env"), "K=2\n").unwrap();

        let saved = take(&p, "r/saved-1").unwrap();
        let files = restore(&p, &before, None).unwrap();
        assert!(files.contains(&"草稿 [1].txt".to_string()) && files.contains(&"new/deep/f".to_string()), "{files:?}");
        assert_eq!(read(&p, "src/a.txt"), "user unstaged\n");
        assert_eq!(read(&p, "草稿 [1].txt"), "draft\n");
        assert_eq!(read(&p, "src/b.txt"), "keep\n");
        assert!(!p.join("new").exists(), "空目录一并清掉");
        assert_eq!(git::run(&p, &["status", "--porcelain"]).unwrap(), status, "暂存区与 HEAD 也恢复");
        assert_eq!(git::head_commit(&p), before.head);
        assert_eq!(read(&p, ".env"), "K=2\n", "被忽略的文件不在快照里，也不去动它");

        // 回退本身也能反悔
        restore(&p, &saved, None).unwrap();
        assert_eq!(read(&p, "src/a.txt"), "agent\n");
        assert_eq!(read(&p, "src/b.txt/inner"), "x");
        assert_eq!(git::head_commit(&p), saved.head);
        assert_eq!(worktree_tree(&p).unwrap(), saved.tree);

        drop_refs(&p, "r");
        let refs = git::run(&p, &["for-each-ref", "--format=%(refname)", REF_PREFIX]).unwrap();
        assert_eq!(refs, "refs/devpulse/relay/r/saved-1");
    }

    #[test]
    fn restores_only_listed_paths_and_refuses_unsafe_states() {
        let (_d, p) = repo();
        let before = take(&p, "r/1-before").unwrap();
        std::fs::write(p.join("src/a.txt"), "ok\n").unwrap();
        std::fs::write(p.join("src/b.txt"), "out of scope\n").unwrap();
        assert_eq!(restore(&p, &before, Some(&["src/b.txt".into()])).unwrap(), ["src/b.txt"]);
        assert_eq!((read(&p, "src/a.txt"), read(&p, "src/b.txt")), ("ok\n".into(), "keep\n".into()));

        // 切到别的分支并提交后，不能把另一条分支重置过去
        git::run(&p, &["checkout", "-qb", "other"]).unwrap();
        git::run(&p, &["commit", "-qam", "c"]).unwrap();
        assert!(restore(&p, &before, None).unwrap_err().to_string().contains("切回原分支"));

        // 嵌套仓库的内容不在树里：拒绝而不是删掉
        git::run(&p, &["checkout", "-q", "main"]).unwrap();
        let nested = p.join("vendor/lib");
        std::fs::create_dir_all(&nested).unwrap();
        git::run(&nested, &["init", "-q"]).unwrap();
        std::fs::write(nested.join("x"), "x").unwrap();
        git::run(&nested, &["add", "-A"]).unwrap();
        git::run(&nested, &["-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "n"]).unwrap();
        assert!(restore(&p, &before, None).unwrap_err().to_string().contains("嵌套"));
        assert!(nested.join("x").exists());
    }

    #[test]
    fn works_without_commits_and_in_linked_worktrees() {
        let dir = tempfile::tempdir().unwrap();
        let p = std::fs::canonicalize(dir.path()).unwrap();
        git::run(&p, &["init", "-q", "-b", "main"]).unwrap();
        std::fs::write(p.join("a"), "1").unwrap();
        let s = take(&p, "e/1").unwrap();
        assert!(s.head.is_none());
        std::fs::write(p.join("a"), "2").unwrap();
        restore(&p, &s, None).unwrap();
        assert_eq!(read(&p, "a"), "1");

        let (_d, main) = repo();
        let wt = dir.path().join("wt");
        git::add_worktree(&main, &wt, "devpulse/x").unwrap();
        std::fs::write(wt.join("src/a.txt"), "wt\n").unwrap();
        let s = take(&wt, "w/1").unwrap();
        std::fs::write(wt.join("src/a.txt"), "later\n").unwrap();
        restore(&wt, &s, None).unwrap();
        assert_eq!(read(&wt, "src/a.txt"), "wt\n");
        assert_eq!(read(&main, "src/a.txt"), "one\n");
    }
}
