//! 协作胶囊结构化现场采集与接收方一键恢复辅助。
//!
//! - 发送端：从任务工作区或项目主检出采集项目、分支、最近提交、改动文件清单与 Diff 摘要、任务上下文。
//!   敏感文件（`.env`、私钥、凭据文件）仅记录文件名提醒跳过，绝不读取内容。
//! - 接收端：根据胶囊中的分支/提交安全定位基准引用（可选 best-effort fetch），生成结构化续接提示词；
//!   通过隔离 worktree 基于该引用直接派活，不破坏接收方主检出的未提交改动。

use std::path::{Path, PathBuf};

use devpulse_core::Store;
use devpulse_core::capsule::*;
use devpulse_core::model::*;
use serde::{Deserialize, Serialize};

use crate::git;

const RECENT_COMMIT_LIMIT: usize = 6;
const DIFF_FILE_SNIPPET_LIMIT: usize = 20;
const PER_FILE_DIFF_LINES: usize = 50;
const PER_FILE_DIFF_CHARS: usize = 2_200;
const TOTAL_DIFF_SUMMARY_BUDGET: usize = 12_000;

/// 任务侧结构化现场采集输入（在锁内从 SQLite 读出，避免持锁执行 git CLI）。
pub struct TaskCollectSeed {
    pub project: Option<CapsuleProject>,
    pub task: CapsuleTask,
    pub cwd: Option<PathBuf>,
    pub fallback_branch: Option<String>,
    pub base_commit: Option<String>,
}

/// 项目侧结构化现场采集输入（`root` 为 `None` 表示免仓库团队项目）。
pub struct ProjectCollectSeed {
    pub project: CapsuleProject,
    pub root: Option<PathBuf>,
}

/// 从本地 Store 提取任务元数据与上下文（不做磁盘/git I/O）。
pub fn seed_from_task(store: &Store, task_id: &str) -> Result<TaskCollectSeed, String> {
    let detail = store.task_detail(task_id).map_err(|e| e.to_string())?;
    let project = detail.task.project_id.as_deref().and_then(|pid| store.get_project(pid).ok()).map(|p| CapsuleProject {
        name: p.project.name,
        remote_url: p.project.remote_url,
    });
    let session = detail.sessions.last();
    let cwd = session
        .and_then(|s| s.cwd.as_deref())
        .map(PathBuf::from)
        .or_else(|| {
            detail
                .task
                .project_id
                .as_deref()
                .and_then(|pid| store.get_project(pid).ok())
                .and_then(|p| p.local_path.map(PathBuf::from))
        });

    let goal = detail.turns.first().map(|t| t.prompt.trim().to_string()).filter(|s| !s.is_empty());
    let last_prompt = if detail.turns.len() > 1 {
        detail
            .turns
            .last()
            .map(|t| t.prompt.trim().to_string())
            .filter(|s| !s.is_empty() && Some(s) != goal.as_ref())
    } else {
        None
    };
    let last_summary = detail
        .items
        .iter()
        .rev()
        .find(|i| i.kind == ItemKind::AgentMessage)
        .and_then(|i| i.payload.get("text").and_then(|v| v.as_str()))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let plan = detail
        .items
        .iter()
        .rev()
        .find(|i| i.kind == ItemKind::Todo && i.payload.get("type").and_then(|v| v.as_str()) == Some("planSnapshot"))
        .and_then(|i| i.payload.get("plan").and_then(|v| v.as_array()))
        .map(|arr| {
            arr.iter()
                .filter_map(|s| {
                    let step = s.get("step").and_then(|v| v.as_str())?.trim().to_string();
                    let status = s.get("status").and_then(|v| v.as_str()).unwrap_or("pending").to_string();
                    (!step.is_empty()).then_some(CapsulePlanStep { step, status })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let failure = detail
        .turns
        .last()
        .filter(|t| matches!(t.status, TurnStatus::Failed | TurnStatus::Interrupted))
        .and_then(|t| t.failure_message.clone())
        .filter(|s| !s.trim().is_empty());

    let task_ctx = CapsuleTask {
        title: detail.task.title.clone(),
        status: Some(detail.task.status.as_str().to_string()),
        workspace_mode: session.map(|s| s.workspace_mode.as_str().to_string()),
        turns: detail.turns.len(),
        goal,
        last_prompt,
        last_summary,
        plan,
        failure,
    };

    Ok(TaskCollectSeed {
        project,
        task: task_ctx,
        cwd,
        fallback_branch: session.and_then(|s| s.branch.clone()),
        base_commit: session.and_then(|s| s.base_commit.clone()),
    })
}

/// 从本地 Store 提取项目信息（免仓库团队项目 `root` 为 `None`，仍可附带项目元数据发起胶囊）。
pub fn seed_from_project(store: &Store, project_id: &str) -> Result<ProjectCollectSeed, String> {
    let p = store.get_project(project_id).map_err(|e| e.to_string())?;
    Ok(ProjectCollectSeed {
        project: CapsuleProject { name: p.project.name, remote_url: p.project.remote_url },
        root: p.local_path.map(PathBuf::from),
    })
}

/// 结合任务种子与本机 git 仓库采集完整结构化现场。
pub fn collect_task_context(seed: TaskCollectSeed) -> CapsuleContext {
    let (git_ctx, diff_ctx) = match seed.cwd.as_deref() {
        Some(dir) if dir.is_dir() && git::is_repo(dir) => collect_git_and_diff(dir, seed.base_commit.as_deref(), seed.fallback_branch.as_deref()),
        _ => (
            seed.fallback_branch.map(|b| CapsuleGit { branch: Some(b), base_commit: seed.base_commit, ..Default::default() }),
            None,
        ),
    };
    let mut ctx = CapsuleContext {
        version: CAPSULE_CONTEXT_VERSION,
        project: seed.project,
        git: git_ctx,
        diff: diff_ctx,
        task: Some(seed.task),
    };
    ctx.sanitize();
    ctx
}

/// 结合项目主检出采集完整结构化现场（免仓库项目仅保留项目信息，不采集 Git Diff）。
pub fn collect_project_context(seed: ProjectCollectSeed) -> CapsuleContext {
    let (git_ctx, diff_ctx) = match seed.root.as_deref() {
        Some(root) if root.is_dir() && git::is_repo(root) => collect_git_and_diff(root, None, None),
        _ => (None, None),
    };
    let mut ctx = CapsuleContext {
        version: CAPSULE_CONTEXT_VERSION,
        project: Some(seed.project),
        git: git_ctx,
        diff: diff_ctx,
        task: None,
    };
    ctx.sanitize();
    ctx
}

/// 从 git 仓库采集分支、最近提交、改动文件清单与安全限长的 Diff 摘要。
pub fn collect_git_and_diff(repo: &Path, base_commit: Option<&str>, fallback_branch: Option<&str>) -> (Option<CapsuleGit>, Option<CapsuleDiff>) {
    let st = git::status(repo).ok();
    let branch = st
        .as_ref()
        .and_then(|s| s.branch.clone())
        .or_else(|| git::current_branch(repo))
        .or_else(|| fallback_branch.map(str::to_string));
    let head = st.as_ref().and_then(|s| s.head.clone()).or_else(|| git::head_commit(repo));
    let (staged, unstaged, untracked) = st.as_ref().map(|s| (s.staged, s.unstaged, s.untracked)).unwrap_or((0, 0, 0));
    let dirty = staged + unstaged + untracked > 0;

    let recent_commits = git::log(repo, Some("HEAD"), RECENT_COMMIT_LIMIT, true)
        .unwrap_or_default()
        .into_iter()
        .map(|c| CapsuleCommit {
            hash: c.hash,
            short: c.short,
            author: c.author,
            committed_at: c.committed_at,
            subject: c.subject,
        })
        .collect();

    // 选择 Diff 基线：任务传入的 base_commit 经有效基线校准后优先；否则若领先上游则以 upstream 为基线，否则以 HEAD 采集未提交改动。
    let effective_base = base_commit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|b| git::resolve_diff_base(repo, b, fallback_branch, false))
        .or_else(|| {
            st.as_ref()
                .filter(|s| s.ahead > 0)
                .and_then(|s| s.upstream.as_deref())
                .and_then(|u| git::run(repo, &["rev-parse", "--verify", &format!("{u}^{{commit}}")]).ok())
        })
        .or_else(|| head.clone());

    let git_ctx = CapsuleGit {
        branch,
        head_commit: head,
        base_commit: effective_base.clone(),
        dirty,
        staged,
        unstaged,
        untracked,
        recent_commits,
    };

    let diff_ctx = effective_base.as_deref().and_then(|base| collect_diff_summary(repo, base).ok());
    (Some(git_ctx), diff_ctx)
}

fn collect_diff_summary(repo: &Path, base: &str) -> git::Result<CapsuleDiff> {
    let stats = git::diff_stat(repo, base)?;
    let total_files = stats.len();
    let mut additions = 0i64;
    let mut deletions = 0i64;
    let mut files = Vec::with_capacity(stats.len().min(MAX_DIFF_FILES));
    let mut skipped_sensitive = Vec::new();
    let mut omitted_files = 0usize;

    for f in &stats {
        additions += f.additions;
        deletions += f.deletions;
        if is_sensitive_path(&f.path) {
            skipped_sensitive.push(f.path.clone());
        }
        if files.len() < MAX_DIFF_FILES {
            files.push(CapsuleFile {
                path: f.path.clone(),
                status: f.status.clone(),
                additions: f.additions,
                deletions: f.deletions,
                binary: f.binary,
            });
        } else {
            omitted_files += 1;
        }
    }

    let mut summary = String::new();
    let mut truncated = omitted_files > 0;
    let mut snippet_files = 0usize;

    for f in &stats {
        if f.binary || is_sensitive_path(&f.path) {
            continue;
        }
        if snippet_files >= DIFF_FILE_SNIPPET_LIMIT || summary.chars().count() >= TOTAL_DIFF_SUMMARY_BUDGET {
            truncated = true;
            break;
        }
        let Ok(raw) = git::diff_file(repo, base, &f.path) else { continue };
        if raw.trim().is_empty() {
            continue;
        }
        let (piece, cut) = clip_file_diff(&raw, PER_FILE_DIFF_LINES, PER_FILE_DIFF_CHARS);
        if cut {
            truncated = true;
        }
        let remain = TOTAL_DIFF_SUMMARY_BUDGET.saturating_sub(summary.chars().count());
        if remain < 120 {
            truncated = true;
            break;
        }
        if !summary.is_empty() {
            summary.push('\n');
        }
        if piece.chars().count() > remain {
            summary.extend(piece.chars().take(remain));
            summary.push_str("\n…（Diff 摘要已截断）");
            truncated = true;
            break;
        }
        summary.push_str(&piece);
        snippet_files += 1;
    }

    let has_summary = !summary.is_empty();
    Ok(CapsuleDiff {
        total_files,
        additions,
        deletions,
        files,
        omitted_files,
        summary,
        truncated,
        has_summary,
        skipped_sensitive,
    })
}

fn clip_file_diff(diff: &str, max_lines: usize, max_chars: usize) -> (String, bool) {
    let mut out = String::new();
    let mut cut = false;
    let mut chars = 0usize;
    for (idx, line) in diff.lines().enumerate() {
        if idx >= max_lines {
            cut = true;
            break;
        }
        let line_len = line.chars().count() + 1;
        if chars + line_len > max_chars {
            cut = true;
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
        chars += line_len;
    }
    if cut {
        out.push_str("\n…（该文件其余差异已省略）");
    }
    (out, cut)
}

/// 接收方现场恢复预检结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RestorePlan {
    /// 隔离工作区可基于的引用（commit / `origin/<branch>` / `<branch>`）；`None` 表示回退当前 HEAD。
    pub matched_ref: Option<String>,
    pub matched_commit: Option<String>,
    pub current_branch: Option<String>,
    pub fetched: bool,
    pub exact_commit: bool,
    pub note: String,
}

/// 在接收方本地仓库定位胶囊对应的分支/提交（绝不修改当前主检出工作区）。
pub fn prepare_restore(repo: &Path, branch: Option<&str>, head_commit: Option<&str>, fetch_remote: bool) -> RestorePlan {
    let current_branch = git::current_branch(repo);
    let branch_clean = branch
        .map(str::trim)
        .filter(|b| !b.is_empty() && git::valid_ref_name(b).is_ok());
    let head_clean = head_commit
        .map(str::trim)
        .filter(|h| h.len() >= 7 && h.len() <= 64 && h.chars().all(|c| c.is_ascii_hexdigit()));

    let mut fetched = false;
    if fetch_remote && git::is_repo(repo) {
        if let Some(b) = branch_clean {
            fetched = git::run(repo, &["fetch", "--quiet", "origin", b]).is_ok();
        }
        if !fetched {
            fetched = git::run(repo, &["fetch", "--quiet", "origin"]).is_ok();
        }
    }

    // 1. 优先精确命中原提交（若本机已存在该提交对象）
    if let Some(h) = head_clean
        && let Ok(resolved) = git::run(repo, &["rev-parse", "--verify", &format!("{h}^{{commit}}")])
    {
        let short: String = resolved.chars().take(8).collect();
        let label = branch_clean.map(|b| format!("{b} @ {short}")).unwrap_or_else(|| short.clone());
        return RestorePlan {
            matched_ref: Some(resolved.clone()),
            matched_commit: Some(resolved),
            current_branch,
            fetched,
            exact_commit: true,
            note: format!("已精确定位到提交 {label}，将在隔离工作区基于该提交继续（不改动当前主检出）"),
        };
    }

    // 2. 次选远端跟踪分支 origin/<branch>
    if let Some(b) = branch_clean {
        let remote_ref = format!("origin/{b}");
        if let Ok(resolved) = git::run(repo, &["rev-parse", "--verify", &format!("refs/remotes/{remote_ref}^{{commit}}")]) {
            let short: String = resolved.chars().take(8).collect();
            return RestorePlan {
                matched_ref: Some(remote_ref.clone()),
                matched_commit: Some(resolved),
                current_branch,
                fetched,
                exact_commit: false,
                note: format!("已定位到远端分支 {remote_ref}（{short}），将在隔离工作区基于该分支继续"),
            };
        }
        // 3. 再次选本地同名分支
        if let Ok(resolved) = git::run(repo, &["rev-parse", "--verify", &format!("refs/heads/{b}^{{commit}}")]) {
            let short: String = resolved.chars().take(8).collect();
            return RestorePlan {
                matched_ref: Some(b.to_string()),
                matched_commit: Some(resolved),
                current_branch,
                fetched,
                exact_commit: false,
                note: format!("已定位到本机分支 {b}（{short}），将在隔离工作区基于该分支继续"),
            };
        }
    }

    let fallback = current_branch.as_deref().unwrap_or("当前 HEAD");
    let reason = match branch_clean {
        Some(b) => format!("本机与远端暂未找到分支 {b}（对方可能尚未推送），将基于 {fallback} 创建隔离工作区并附带完整现场摘要"),
        None => format!("胶囊未附带分支信息，将基于 {fallback} 创建隔离工作区并附带交接上下文"),
    };
    RestorePlan {
        matched_ref: None,
        matched_commit: git::head_commit(repo),
        current_branch,
        fetched,
        exact_commit: false,
        note: reason,
    }
}

/// 生成供接收方一键派活的完整结构化续接提示词。
pub fn build_restore_prompt(
    capsule_no: i64,
    title: &str,
    body: &str,
    from_name: &str,
    ctx: Option<&CapsuleContext>,
    plan: Option<&RestorePlan>,
) -> String {
    let mut out = String::new();
    out.push_str(&format!("请接续处理来自 {from_name} 的协作胶囊 #H-{capsule_no}：{title}\n"));

    if !body.trim().is_empty() {
        out.push_str("\n## 交接说明\n");
        out.push_str(body.trim());
        out.push('\n');
    }

    if let Some(p) = plan {
        out.push_str("\n## 现场恢复基准\n- ");
        out.push_str(&p.note);
        out.push('\n');
    }

    if let Some(c) = ctx {
        let mut meta = Vec::new();
        if let Some(proj) = &c.project {
            meta.push(format!("项目：{}", proj.name));
        }
        if let Some(g) = &c.git {
            if let Some(b) = &g.branch {
                meta.push(format!("原分支：{b}"));
            }
            if let Some(h) = &g.head_commit {
                let short: String = h.chars().take(8).collect();
                meta.push(format!("提交：{short}"));
            }
            if g.dirty {
                meta.push(format!("发件端工作区有未提交改动（暂存 {} / 未暂存 {} / 未跟踪 {}）", g.staged, g.unstaged, g.untracked));
            }
        }
        if !meta.is_empty() {
            out.push_str("\n## 来源现场\n");
            for line in meta {
                out.push_str(&format!("- {line}\n"));
            }
        }

        if let Some(t) = &c.task {
            out.push_str("\n## 原任务上下文\n");
            out.push_str(&format!("- 任务标题：{}\n", t.title));
            if let Some(st) = &t.status {
                out.push_str(&format!("- 原状态：{st}（共 {} 轮）\n", t.turns));
            }
            if let Some(goal) = &t.goal {
                out.push_str(&format!("\n### 原任务目标\n{goal}\n"));
            }
            if let Some(last_p) = &t.last_prompt {
                out.push_str(&format!("\n### 最近补充指令\n{last_p}\n"));
            }
            if let Some(sum) = &t.last_summary {
                out.push_str(&format!("\n### 最近进展摘要\n{sum}\n"));
            }
            if !t.plan.is_empty() {
                out.push_str("\n### 待办计划\n");
                for step in &t.plan {
                    let mark = match step.status.as_str() {
                        "completed" => "[x]",
                        "inProgress" => "[-]",
                        _ => "[ ]",
                    };
                    out.push_str(&format!("- {mark} {}\n", step.step));
                }
            }
            if let Some(fail) = &t.failure {
                out.push_str(&format!("\n### 上次中断/失败信息\n{fail}\n"));
            }
        }

        if let Some(g) = &c.git
            && !g.recent_commits.is_empty()
        {
            out.push_str("\n## 最近提交\n");
            for cm in &g.recent_commits {
                out.push_str(&format!("- `{}` {}（{}）\n", cm.short, cm.subject, cm.author));
            }
        }

        if let Some(d) = &c.diff
            && d.total_files > 0
        {
            out.push_str(&format!("\n## 改动文件清单（共 {} 个文件，+{} / -{}）\n", d.total_files, d.additions, d.deletions));
            for f in d.files.iter().take(40) {
                if f.binary {
                    out.push_str(&format!("- `[{}]` `{}`（二进制）\n", f.status, f.path));
                } else {
                    out.push_str(&format!("- `[{}]` `{}` (+{} / -{})\n", f.status, f.path, f.additions, f.deletions));
                }
            }
            if d.omitted_files > 0 || d.files.len() > 40 {
                let extra = d.omitted_files + d.files.len().saturating_sub(40);
                out.push_str(&format!("- …其余 {extra} 个文件已省略\n"));
            }
            if !d.skipped_sensitive.is_empty() {
                out.push_str(&format!("- 注：已跳过敏感文件内容（{}）\n", d.skipped_sensitive.join("、")));
            }
            if !d.summary.is_empty() {
                let snippet: String = d.summary.chars().take(6_000).collect();
                out.push_str("\n### Diff 摘要\n```diff\n");
                out.push_str(&snippet);
                if d.summary.chars().count() > 6_000 || d.truncated {
                    out.push_str("\n…（更多差异已省略）");
                }
                out.push_str("\n```\n");
            }
        }
    }

    out.push_str("\n请先核对当前工作区代码与上述交接现场，确认现状后继续推进并完成目标。");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("dp-cap-{}", devpulse_core::ids::new_id()));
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

    fn init_repo() -> TempDir {
        let d = TempDir::new();
        let p = d.path();
        git::run(p, &["init", "-q", "-b", "main"]).unwrap();
        git::run(p, &["config", "user.email", "t@example.com"]).unwrap();
        git::run(p, &["config", "user.name", "Alice"]).unwrap();
        std::fs::write(p.join("app.rs"), "fn main() {}\n").unwrap();
        git::run(p, &["add", "."]).unwrap();
        git::run(p, &["commit", "-qm", "chore: init"]).unwrap();
        d
    }

    #[test]
    fn collects_git_diff_and_skips_sensitive_files() {
        let repo = init_repo();
        let p = repo.path();
        let base = git::head_commit(p).unwrap();

        std::fs::write(p.join("app.rs"), "fn main() { println!(\"hi\"); }\n").unwrap();
        git::run(p, &["add", "app.rs"]).unwrap();
        git::run(p, &["commit", "-qm", "feat: print hi"]).unwrap();

        // 未提交的业务文件 + 敏感文件（绝不能把敏感文件内容采集进 diff.summary）
        std::fs::write(p.join("helper.rs"), "pub fn help() -> i32 { 42 }\n").unwrap();
        std::fs::write(p.join(".env"), "API_TOKEN=changeme_super_secret\n").unwrap();
        std::fs::write(p.join("cert.pem"), "-----BEGIN PRIVATE KEY-----\nchangeme\n").unwrap();

        let seed = ProjectCollectSeed {
            project: CapsuleProject {
                name: "demo".into(),
                remote_url: Some("https://changeme:changeme@example.org/org/demo.git".into()),
            },
            root: Some(p.to_path_buf()),
        };
        let mut ctx = collect_project_context(seed);
        // 用任务基线重采一次，验证同时包含已提交与未提交变更
        let (g, d) = collect_git_and_diff(p, Some(&base), None);
        ctx.git = g;
        ctx.diff = d;
        ctx.sanitize();

        assert_eq!(ctx.project.as_ref().unwrap().remote_url.as_deref(), Some("https://example.org/org/demo.git"));
        let g = ctx.git.as_ref().unwrap();
        assert_eq!(g.branch.as_deref(), Some("main"));
        assert!(g.dirty);
        assert_eq!(g.recent_commits.len(), 2);
        assert_eq!(g.recent_commits[0].subject, "feat: print hi");

        let d = ctx.diff.as_ref().unwrap();
        assert!(d.total_files >= 4);
        assert!(d.summary.contains("println!"));
        assert!(d.summary.contains("pub fn help"));
        assert!(!d.summary.contains("changeme_super_secret"), "绝不读取 .env 内容");
        assert!(!d.summary.contains("BEGIN PRIVATE KEY"), "绝不读取 pem 内容");
        assert!(d.skipped_sensitive.iter().any(|s| s == ".env"));
        assert!(d.skipped_sensitive.iter().any(|s| s == "cert.pem"));
    }

    #[test]
    fn prepare_restore_resolves_commit_branch_and_worktree_without_touching_main() {
        let repo = init_repo();
        let p = repo.path();
        git::create_branch(p, "feat/capsule", None).unwrap();
        git::checkout(p, "feat/capsule").unwrap();
        std::fs::write(p.join("app.rs"), "fn main() { /* capsule */ }\n").unwrap();
        git::commit_all(p, "feat: capsule work").unwrap();
        let feat_head = git::head_commit(p).unwrap();

        // 接收方回到 main 且有未提交本地改动
        git::checkout(p, "main").unwrap();
        std::fs::write(p.join("local-wip.txt"), "do not touch\n").unwrap();

        let plan = prepare_restore(p, Some("feat/capsule"), Some(&feat_head), false);
        assert!(plan.exact_commit);
        assert_eq!(plan.matched_commit.as_deref(), Some(feat_head.as_str()));

        // 基于 matched_ref 创建隔离 worktree，不干扰接收方主检出
        let wt = p.join(".wt-restore");
        let base = git::add_worktree_from(p, &wt, "devpulse/restore1", plan.matched_ref.as_deref()).unwrap();
        assert_eq!(base, feat_head);
        assert!(std::fs::read_to_string(wt.join("app.rs")).unwrap().contains("capsule"));
        assert_eq!(std::fs::read_to_string(p.join("local-wip.txt")).unwrap(), "do not touch\n");
        assert_eq!(git::current_branch(p).as_deref(), Some("main"));

        // 未推送分支优雅回退
        let missing = prepare_restore(p, Some("unpushed/xyz"), Some("0000000000000000000000000000000000000000"), false);
        assert!(missing.matched_ref.is_none());
        assert!(!missing.exact_commit);
        assert!(missing.note.contains("unpushed/xyz"));

        let prompt = build_restore_prompt(7, "继续修胶囊", "请补完单测", "Alice", None, Some(&plan));
        assert!(prompt.contains("#H-7"));
        assert!(prompt.contains("请补完单测"));
        assert!(prompt.contains("Alice"));
    }

    #[test]
    fn seed_from_task_collects_full_task_and_git_context() {
        let repo = init_repo();
        let p = repo.path();
        let base = git::head_commit(p).unwrap();
        std::fs::write(p.join("app.rs"), "fn main() { println!(\"v2\"); }\n").unwrap();

        let mut store = Store::open_in_memory().unwrap();
        let proj = store.add_project("devpulse", &p.to_string_lossy(), Some("https://changeme@example.org/org/devpulse.git")).unwrap();
        let detail = store
            .create_task(&NewTask {
                title: Some("实现结构化胶囊".into()),
                project_id: Some(proj.project.id.clone()),
                space_id: None,
                scratch: false,
                in_place: true,
                base_ref: None,
                engine: None,
            })
            .unwrap();
        let sid = detail.sessions[0].id.clone();
        store.set_session_workspace(&sid, &p.to_string_lossy(), Some("main"), Some(&base)).unwrap();
        let t1 = store.start_turn(&sid, TurnIntent::Start, "请实现胶囊结构化现场").unwrap();
        store
            .append_item(&t1.id, ItemKind::AgentMessage, None, &serde_json::json!({"text": "已完成后端接口，待补前端卡片"}))
            .unwrap();
        store
            .append_item(
                &t1.id,
                ItemKind::Todo,
                None,
                &serde_json::json!({"type": "planSnapshot", "plan": [{"step": "后端接口", "status": "completed"}, {"step": "前端卡片", "status": "inProgress"}]}),
            )
            .unwrap();

        let seed = seed_from_task(&store, &detail.task.id).unwrap();
        let ctx = collect_task_context(seed);
        assert_eq!(ctx.project.as_ref().unwrap().name, "devpulse");
        assert_eq!(ctx.project.as_ref().unwrap().remote_url.as_deref(), Some("https://example.org/org/devpulse.git"));
        let task = ctx.task.as_ref().unwrap();
        assert_eq!(task.title, "实现结构化胶囊");
        assert_eq!(task.turns, 1);
        assert_eq!(task.goal.as_deref(), Some("请实现胶囊结构化现场"));
        assert_eq!(task.last_summary.as_deref(), Some("已完成后端接口，待补前端卡片"));
        assert_eq!(task.plan.len(), 2);
        assert_eq!(ctx.diff.as_ref().unwrap().total_files, 1);
        assert!(ctx.diff.as_ref().unwrap().summary.contains("v2"));
    }
}
