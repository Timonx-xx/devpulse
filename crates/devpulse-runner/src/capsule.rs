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
use crate::knowledge;

const RECENT_COMMIT_LIMIT: usize = 6;
const DIFF_FILE_SNIPPET_LIMIT: usize = 20;
const PER_FILE_DIFF_LINES: usize = 50;
const PER_FILE_DIFF_CHARS: usize = 2_200;
const TOTAL_DIFF_SUMMARY_BUDGET: usize = 12_000;
const PROMPT_DIFF_SUMMARY_CHARS: usize = 6_000;

pub const DEFAULT_DIFF_PAGE_LINES: usize = 120;
pub const MIN_DIFF_PAGE_LINES: usize = 10;
pub const MAX_DIFF_PAGE_LINES: usize = 250;
pub const DEFAULT_DIFF_PAGE_CHARS: usize = 6_000;
pub const MIN_DIFF_PAGE_CHARS: usize = 500;
pub const MAX_DIFF_PAGE_CHARS: usize = 12_000;
pub const DEFAULT_DIFF_PAGE_MAX_TOKENS: usize = 2_500;
const MAX_SINGLE_DIFF_LINE_CHARS: usize = 400;
const MAX_MULTI_FILE_DIFF_SCAN: usize = 60;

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

fn short_ref(rev: &str, len: usize) -> String {
    rev.trim().chars().take(len).collect()
}

/// 判断恢复现场时是否可省略内联 Diff 摘要（精确命中提交且发送端工作区无未提交改动）。
pub fn should_omit_inline_diff(ctx: Option<&CapsuleContext>, plan: Option<&RestorePlan>) -> bool {
    plan.is_some_and(|p| p.exact_commit)
        && ctx.and_then(|c| c.git.as_ref()).is_some_and(|g| !g.dirty)
}

/// 生成供接收方一键派活的完整结构化续接提示词。
///
/// TS-06 节流策略：
/// - 仅预塞交接摘要 + 改动文件清单；当接收端已精确命中原提交且发送端无未提交改动时，
///   不预塞内联 Diff 正文，改为指引 Agent 按需分页调用 `read_incremental_diff`（或 `git diff`）。
/// - 当发送端含未提交改动或接收端未精确命中原提交时，仍保留限长 Diff 摘要以免丢失现场。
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

    let omit_inline_diff = should_omit_inline_diff(ctx, plan);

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
                meta.push(format!("提交：{}", short_ref(h, 8)));
            }
            if let Some(b) = &g.base_commit
                && Some(b.as_str()) != g.head_commit.as_deref()
            {
                meta.push(format!("Diff 基线：{}", short_ref(b, 8)));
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

            let head_hint = c
                .git
                .as_ref()
                .and_then(|g| g.head_commit.as_deref())
                .or_else(|| plan.and_then(|p| p.matched_commit.as_deref()))
                .map(|h| short_ref(h, 12));
            let base_hint = c
                .git
                .as_ref()
                .and_then(|g| g.base_commit.as_deref())
                .filter(|b| Some(*b) != c.git.as_ref().and_then(|g| g.head_commit.as_deref()))
                .map(|b| short_ref(b, 12));

            if omit_inline_diff {
                let head_disp = head_hint.as_deref().unwrap_or("HEAD");
                out.push_str(&format!(
                    "- 增量 Diff 已按需延迟加载（工作区已精确命中提交 `{head_disp}` 且发送端无未提交改动）。\n"
                ));
                if let Some(ref b) = base_hint {
                    out.push_str(&format!(
                        "- 如需查看具体改动，请按文件清单调用 `read_incremental_diff(base_ref=\"{b}\", head_ref=\"{head_disp}\", path=\"<文件路径>\")`（限大小分页；传 `stat_only=true` 可重查清单），或执行 `git diff {b}..{head_disp} -- <文件路径>`。\n"
                    ));
                } else {
                    out.push_str(&format!(
                        "- 如需查看提交差异，请按需调用 `read_incremental_diff(head_ref=\"{head_disp}\", path=\"<文件路径>\")`（限大小分页），或执行 `git show --stat {head_disp}`。\n"
                    ));
                }
            } else if !d.summary.is_empty() {
                let summary_len = d.summary.chars().count();
                let snippet: String = d.summary.chars().take(PROMPT_DIFF_SUMMARY_CHARS).collect();
                out.push_str("\n### Diff 摘要\n```diff\n");
                out.push_str(&snippet);
                if summary_len > PROMPT_DIFF_SUMMARY_CHARS || d.truncated {
                    out.push_str("\n…（更多差异已省略）");
                }
                out.push_str("\n```\n");
                if (summary_len > PROMPT_DIFF_SUMMARY_CHARS || d.truncated)
                    && let (Some(b), Some(h)) = (base_hint.as_deref(), plan.and_then(|p| p.matched_commit.as_deref()).map(|m| short_ref(m, 12)))
                {
                    out.push_str(&format!(
                        "- 已提交部分的其余增量差异可按需调用 `read_incremental_diff(base_ref=\"{b}\", head_ref=\"{h}\", path=\"<文件路径>\")` 分页拉取。\n"
                    ));
                }
            }
        }
    }

    out.push_str("\n请先核对当前工作区代码与上述交接现场，确认现状后继续推进并完成目标。");
    out
}

/// Agent 按需拉取增量 Diff 的分页请求参数。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct IncrementalDiffRequest {
    /// 基线提交或引用（省略时：有未提交改动取 `HEAD`，否则取目标提交的父提交 `~1` 或空树）。
    #[serde(default)]
    pub base_ref: Option<String>,
    /// 目标提交或引用（省略时对比工作区，包含未提交与未跟踪文件）。
    #[serde(default)]
    pub head_ref: Option<String>,
    /// 可选单文件相对路径（推荐按文件清单逐文件按需拉取）。
    #[serde(default)]
    pub path: Option<String>,
    /// 仅返回改动文件清单与增删行统计，不返回 Diff 正文。
    #[serde(default)]
    pub stat_only: bool,
    /// 起始行号（从 1 开始，默认 1）。
    #[serde(default)]
    pub start_line: Option<usize>,
    /// 单页最多返回行数（默认 120，范围 10..=250）。
    #[serde(default)]
    pub max_lines: Option<usize>,
    /// 单页最大字符数硬上限（默认 6000，范围 500..=12000，同时受 Token 硬上限约束）。
    #[serde(default)]
    pub max_chars: Option<usize>,
}

/// 分页增量 Diff 返回结果。
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct IncrementalDiffPage {
    pub base_commit: String,
    pub head_commit: Option<String>,
    pub path: Option<String>,
    pub stat_only: bool,
    pub total_files: usize,
    pub additions: i64,
    pub deletions: i64,
    pub start_line: usize,
    pub end_line: usize,
    pub total_lines: usize,
    pub returned_chars: usize,
    pub truncated: bool,
    pub next_start_line: Option<usize>,
    pub skipped_sensitive: Vec<String>,
    pub estimated_tokens: usize,
    pub rendered: String,
}

fn sanitize_diff_rel_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().replace('\\', "/");
    let clean = trimmed.strip_prefix("./").unwrap_or(&trimmed).trim().to_string();
    if clean.is_empty()
        || clean.starts_with('/')
        || clean.starts_with('-')
        || clean.contains('\0')
        || clean.split('/').any(|seg| seg == "..")
    {
        return Err(format!("非法文件路径：`{raw}`"));
    }
    if is_sensitive_path(&clean) {
        return Err(format!("已拒绝读取敏感文件 `{clean}` 的 Diff 内容"));
    }
    Ok(clean)
}

fn clamp_diff_line(line: &str) -> String {
    let mut it = line.chars();
    let out: String = it.by_ref().take(MAX_SINGLE_DIFF_LINE_CHARS).collect();
    if it.next().is_some() {
        format!("{out}…（单行超长已截断）")
    } else {
        out
    }
}

fn format_next_call_hint(
    base_short: &str,
    head_short: Option<&str>,
    path: Option<&str>,
    stat_only: bool,
    next_start: usize,
) -> String {
    let mut args = vec![format!("base_ref=\"{base_short}\"")];
    if let Some(h) = head_short {
        args.push(format!("head_ref=\"{h}\""));
    }
    if let Some(p) = path {
        args.push(format!("path=\"{p}\""));
    }
    if stat_only {
        args.push("stat_only=true".into());
    }
    args.push(format!("start_line={next_start}"));
    format!("read_incremental_diff({})", args.join(", "))
}

/// 在本地 Git 工作区按需分页拉取增量 Diff（受行数、字符数与 Token 预算三重硬限，并跳过敏感文件）。
pub fn read_incremental_diff(repo: &Path, req: &IncrementalDiffRequest) -> Result<IncrementalDiffPage, String> {
    if !repo.is_dir() || !git::is_repo(repo) {
        return Err("当前工作区不是有效的 Git 仓库，无法拉取增量 Diff".into());
    }

    let base_arg = req.base_ref.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let head_arg = req.head_ref.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let path_clean = match req.path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => Some(sanitize_diff_rel_path(p)?),
        None => None,
    };

    let (base_commit, head_commit) = match (base_arg, head_arg) {
        (Some(b), Some(h)) => {
            let base = git::resolve_commit_or_tree(repo, b).map_err(|e| e.to_string())?;
            let head = git::resolve_commit(repo, h).map_err(|e| e.to_string())?;
            (base, Some(head))
        }
        (Some(b), None) => {
            let base = git::resolve_commit_or_tree(repo, b).map_err(|e| e.to_string())?;
            (base, None)
        }
        (None, Some(h)) => {
            let head = git::resolve_commit(repo, h).map_err(|e| e.to_string())?;
            let base = git::resolve_commit(repo, &format!("{head}~1"))
                .unwrap_or_else(|_| git::EMPTY_TREE_SHA.to_string());
            (base, Some(head))
        }
        (None, None) => {
            let st = git::status(repo).ok();
            let dirty = st.as_ref().is_some_and(|s| s.staged + s.unstaged + s.untracked > 0);
            let head = git::head_commit(repo).ok_or_else(|| "当前仓库尚无提交记录".to_string())?;
            if dirty {
                (head, None)
            } else {
                let base = git::resolve_commit(repo, "HEAD~1")
                    .unwrap_or_else(|_| git::EMPTY_TREE_SHA.to_string());
                (base, Some(head))
            }
        }
    };

    let stats = match head_commit.as_deref() {
        Some(h) => git::diff_stat_range(repo, &base_commit, h).map_err(|e| e.to_string())?,
        None => git::diff_stat(repo, &base_commit).map_err(|e| e.to_string())?,
    };
    let total_files = stats.len();
    let additions: i64 = stats.iter().map(|f| f.additions).sum();
    let deletions: i64 = stats.iter().map(|f| f.deletions).sum();
    let skipped_sensitive: Vec<String> = stats
        .iter()
        .filter(|f| is_sensitive_path(&f.path))
        .map(|f| f.path.clone())
        .collect();

    let base_short = short_ref(&base_commit, 12);
    let head_short = head_commit.as_deref().map(|h| short_ref(h, 12));
    let range_label = match head_short.as_deref() {
        Some(h) => format!("{base_short}..{h}"),
        None => format!("{base_short}..工作区"),
    };

    let mut header = format!(
        "# 增量 Diff（`{range_label}`，共 {total_files} 个文件，+{additions} / -{deletions}）"
    );
    if let Some(ref p) = path_clean {
        header.push_str(&format!(" · 文件 `{p}`"));
    }
    if req.stat_only {
        header.push_str(" · 仅文件清单");
    }
    header.push('\n');
    if !skipped_sensitive.is_empty() {
        header.push_str(&format!(
            "注：已自动跳过敏感文件内容（{}）\n",
            skipped_sensitive.join("、")
        ));
    }

    let mut omitted_multi_files = 0usize;
    let all_lines: Vec<String> = if req.stat_only {
        stats
            .iter()
            .filter(|f| match path_clean.as_deref() {
                Some(p) => f.path == p || f.path.starts_with(&format!("{p}/")),
                None => true,
            })
            .map(|f| {
                if is_sensitive_path(&f.path) {
                    format!("- [{}] `{}`（敏感文件，已禁止读取内容）", f.status, f.path)
                } else if f.binary {
                    format!("- [{}] `{}`（二进制）", f.status, f.path)
                } else {
                    format!("- [{}] `{}` (+{} / -{})", f.status, f.path, f.additions, f.deletions)
                }
            })
            .collect()
    } else if let Some(ref p) = path_clean {
        if stats.iter().any(|f| f.path == *p && f.binary) {
            vec![format!("二进制文件 `{p}`，已跳过文本 Diff。")]
        } else {
            let raw = match head_commit.as_deref() {
                Some(h) => git::diff_file_range(repo, &base_commit, h, p).map_err(|e| e.to_string())?,
                None => git::diff_file(repo, &base_commit, p).map_err(|e| e.to_string())?,
            };
            raw.lines().map(clamp_diff_line).collect()
        }
    } else {
        let mut lines = Vec::new();
        let mut scanned = 0usize;
        for f in &stats {
            if is_sensitive_path(&f.path) {
                continue;
            }
            if scanned >= MAX_MULTI_FILE_DIFF_SCAN {
                omitted_multi_files += 1;
                continue;
            }
            scanned += 1;
            if f.binary {
                lines.push(format!("diff --git a/{0} b/{0} (binary file skipped)", f.path));
                continue;
            }
            let raw = match head_commit.as_deref() {
                Some(h) => git::diff_file_range(repo, &base_commit, h, &f.path),
                None => git::diff_file(repo, &base_commit, &f.path),
            };
            if let Ok(text) = raw {
                for l in text.lines() {
                    lines.push(clamp_diff_line(l));
                }
            }
        }
        lines
    };

    let total_lines = all_lines.len();
    let start = req.start_line.unwrap_or(1).max(1);
    let max_lines = req
        .max_lines
        .unwrap_or(DEFAULT_DIFF_PAGE_LINES)
        .clamp(MIN_DIFF_PAGE_LINES, MAX_DIFF_PAGE_LINES);
    let max_chars = req
        .max_chars
        .unwrap_or(DEFAULT_DIFF_PAGE_CHARS)
        .clamp(MIN_DIFF_PAGE_CHARS, MAX_DIFF_PAGE_CHARS);

    if total_lines == 0 {
        let rendered = format!("{header}\n指定范围内无文本差异。");
        let estimated_tokens = knowledge::estimate_tokens(&rendered);
        return Ok(IncrementalDiffPage {
            base_commit,
            head_commit,
            path: path_clean,
            stat_only: req.stat_only,
            total_files,
            additions,
            deletions,
            start_line: start,
            end_line: 0,
            total_lines: 0,
            returned_chars: 0,
            truncated: false,
            next_start_line: None,
            skipped_sensitive,
            estimated_tokens,
            rendered,
        });
    }

    if start > total_lines {
        let rendered = format!("{header}\n差异共 {total_lines} 行，请求起始行 L{start} 已超出末尾。");
        let estimated_tokens = knowledge::estimate_tokens(&rendered);
        return Ok(IncrementalDiffPage {
            base_commit,
            head_commit,
            path: path_clean,
            stat_only: req.stat_only,
            total_files,
            additions,
            deletions,
            start_line: start,
            end_line: total_lines,
            total_lines,
            returned_chars: 0,
            truncated: false,
            next_start_line: None,
            skipped_sensitive,
            estimated_tokens,
            rendered,
        });
    }

    let mut body = String::new();
    let mut body_chars = 0usize;
    let mut used_tokens = knowledge::estimate_tokens(&header) + 64;
    let mut end_line = start.saturating_sub(1);

    for (offset, line) in all_lines.iter().skip(start - 1).take(max_lines).enumerate() {
        let line_chars = line.chars().count() + usize::from(!body.is_empty());
        let line_tokens = knowledge::estimate_tokens(line) + 1;
        if offset > 0
            && (body_chars + line_chars > max_chars || used_tokens + line_tokens > DEFAULT_DIFF_PAGE_MAX_TOKENS)
        {
            break;
        }
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(line);
        body_chars += line_chars;
        used_tokens += line_tokens;
        end_line = start + offset;
    }

    let has_more_lines = end_line < total_lines;
    let truncated = has_more_lines || omitted_multi_files > 0;
    let next_start_line = has_more_lines.then_some(end_line + 1);

    let mut rendered = if req.stat_only {
        format!("{header}\n{body}")
    } else {
        format!("{header}\n```diff\n{body}\n```")
    };

    if has_more_lines {
        let next = end_line + 1;
        let next_call = format_next_call_hint(
            &base_short,
            head_short.as_deref(),
            path_clean.as_deref(),
            req.stat_only,
            next,
        );
        rendered.push_str(&format!(
            "\n\n[已分页：第 L{start}-L{end_line} 行 / 共 {total_lines} 行（约 {used_tokens} tokens），继续拉取请调用 `{next_call}`]"
        ));
    }
    if omitted_multi_files > 0 {
        rendered.push_str(&format!(
            "\n[另有 {omitted_multi_files} 个变更文件未展开，请先传 `stat_only=true` 查看清单，再按 `path` 逐文件拉取]"
        ));
    }

    let estimated_tokens = knowledge::estimate_tokens(&rendered);
    Ok(IncrementalDiffPage {
        base_commit,
        head_commit,
        path: path_clean,
        stat_only: req.stat_only,
        total_files,
        additions,
        deletions,
        start_line: start,
        end_line,
        total_lines,
        returned_chars: body_chars,
        truncated,
        next_start_line,
        skipped_sensitive,
        estimated_tokens,
        rendered,
    })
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

    #[test]
    fn restore_prompt_omits_inline_diff_on_exact_clean_commit_and_keeps_manifest() {
        let repo = init_repo();
        let p = repo.path();
        let base = git::head_commit(p).unwrap();

        git::create_branch(p, "feat/ts06", None).unwrap();
        git::checkout(p, "feat/ts06").unwrap();
        std::fs::write(p.join("app.rs"), "fn main() {\n    println!(\"unique_diff_marker_ts06\");\n}\n").unwrap();
        std::fs::write(p.join("extra.rs"), "pub fn extra() -> usize { 7 }\n").unwrap();
        git::commit_all(p, "feat: add extra module").unwrap();
        let feat_head = git::head_commit(p).unwrap();

        let (g, d) = collect_git_and_diff(p, Some(&base), Some("feat/ts06"));
        let mut ctx = CapsuleContext {
            version: CAPSULE_CONTEXT_VERSION,
            project: Some(CapsuleProject { name: "demo".into(), remote_url: None }),
            git: g,
            diff: d,
            task: None,
        };
        ctx.sanitize();
        assert!(!ctx.git.as_ref().unwrap().dirty);
        assert!(ctx.diff.as_ref().unwrap().summary.contains("unique_diff_marker_ts06"));

        let plan = prepare_restore(p, Some("feat/ts06"), Some(&feat_head), false);
        assert!(plan.exact_commit);
        assert!(should_omit_inline_diff(Some(&ctx), Some(&plan)));

        let prompt = build_restore_prompt(12, "验证 TS-06", "请审阅改动", "Alice", Some(&ctx), Some(&plan));
        // 保留摘要与改动文件清单
        assert!(prompt.contains("改动文件清单"), "{prompt}");
        assert!(prompt.contains("`app.rs`"), "{prompt}");
        assert!(prompt.contains("`extra.rs`"), "{prompt}");
        assert!(prompt.contains("Diff 基线"), "{prompt}");
        // 不再预塞内联 Diff 正文
        assert!(!prompt.contains("### Diff 摘要"), "精确命中且干净时不应附带 Diff 摘要: {prompt}");
        assert!(!prompt.contains("```diff"), "精确命中且干净时不应预塞 diff 代码块: {prompt}");
        assert!(!prompt.contains("unique_diff_marker_ts06"), "不应泄露内联 Diff 正文: {prompt}");
        // 附带按需拉取增量 Diff 指引
        assert!(prompt.contains("read_incremental_diff("), "{prompt}");
        assert!(prompt.contains(&base[..12]), "{prompt}");
        assert!(prompt.contains(&feat_head[..12]), "{prompt}");
    }

    #[test]
    fn restore_prompt_keeps_diff_summary_when_dirty_or_commit_not_exact() {
        let repo = init_repo();
        let p = repo.path();
        let base = git::head_commit(p).unwrap();

        std::fs::write(p.join("app.rs"), "fn main() { println!(\"committed_marker\"); }\n").unwrap();
        git::commit_all(p, "feat: committed").unwrap();
        let committed_head = git::head_commit(p).unwrap();

        // 1) 未命中精确提交（如对方未推送）但发送端干净 -> 仍附现有 Diff 摘要
        let (g_clean, d_clean) = collect_git_and_diff(p, Some(&base), Some("feat/unpushed"));
        let ctx_clean = CapsuleContext {
            version: CAPSULE_CONTEXT_VERSION,
            project: None,
            git: g_clean,
            diff: d_clean,
            task: None,
        };
        let miss_plan = prepare_restore(p, Some("feat/unpushed"), Some("0000000000000000000000000000000000000000"), false);
        assert!(!miss_plan.exact_commit);
        assert!(!should_omit_inline_diff(Some(&ctx_clean), Some(&miss_plan)));
        let prompt_miss = build_restore_prompt(13, "未推送分支", "", "Bob", Some(&ctx_clean), Some(&miss_plan));
        assert!(prompt_miss.contains("### Diff 摘要"), "{prompt_miss}");
        assert!(prompt_miss.contains("committed_marker"), "{prompt_miss}");

        // 2) plan 为 None -> 仍附现有 Diff 摘要
        assert!(!should_omit_inline_diff(Some(&ctx_clean), None));
        let prompt_no_plan = build_restore_prompt(14, "无恢复计划", "", "Bob", Some(&ctx_clean), None);
        assert!(prompt_no_plan.contains("### Diff 摘要"), "{prompt_no_plan}");

        // 3) 精确命中提交但发送端有未提交改动 -> 仍附现有 Diff 摘要
        std::fs::write(p.join("wip.rs"), "pub fn wip_marker() {}\n").unwrap();
        let (g_dirty, d_dirty) = collect_git_and_diff(p, Some(&base), Some("main"));
        let ctx_dirty = CapsuleContext {
            version: CAPSULE_CONTEXT_VERSION,
            project: None,
            git: g_dirty,
            diff: d_dirty,
            task: None,
        };
        assert!(ctx_dirty.git.as_ref().unwrap().dirty);
        let exact_plan = prepare_restore(p, Some("main"), Some(&committed_head), false);
        assert!(exact_plan.exact_commit);
        assert!(!should_omit_inline_diff(Some(&ctx_dirty), Some(&exact_plan)));
        let prompt_dirty = build_restore_prompt(15, "含未提交改动", "", "Bob", Some(&ctx_dirty), Some(&exact_plan));
        assert!(prompt_dirty.contains("### Diff 摘要"), "{prompt_dirty}");
        assert!(prompt_dirty.contains("wip_marker"), "{prompt_dirty}");
    }

    #[test]
    fn read_incremental_diff_paginates_by_size_and_enforces_security() {
        let repo = init_repo();
        let p = repo.path();
        let base = git::head_commit(p).unwrap();

        let mut big = String::new();
        for i in 1..=140 {
            big.push_str(&format!("pub fn line_{i:03}() -> &'static str {{ \"payload_item_{i:03}_abcdefghijklmnopqrstuvwxyz\" }}\n"));
        }
        big.push_str(&format!("pub const MINIFIED: &str = \"{}\";\n", "x".repeat(900)));
        std::fs::write(p.join("big.rs"), &big).unwrap();
        std::fs::write(p.join("small.rs"), "pub fn ok() -> bool { true }\n").unwrap();
        std::fs::write(p.join(".env"), "API_SECRET=changeme_secret_ts06\n").unwrap();
        git::run(p, &["add", "."]).unwrap();
        git::run(p, &["commit", "-qm", "feat: large diff"]).unwrap();
        let head = git::head_commit(p).unwrap();

        // 1) stat_only 返回文件清单并标注敏感文件，不含 Diff 正文
        let stat_page = read_incremental_diff(
            p,
            &IncrementalDiffRequest {
                base_ref: Some(base.clone()),
                head_ref: Some(head.clone()),
                stat_only: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(stat_page.total_files, 3);
        assert!(stat_page.rendered.contains("big.rs"));
        assert!(stat_page.rendered.contains("small.rs"));
        assert!(stat_page.rendered.contains("敏感文件"));
        assert!(!stat_page.rendered.contains("```diff"));
        assert!(!stat_page.rendered.contains("changeme_secret_ts06"));

        // 2) 单文件按 max_chars + max_lines 严格分页，逐页翻完无遗漏无重叠
        let mut cursor = 1usize;
        let mut pages = 0usize;
        let mut seen_minified_clamped = false;
        let mut total_lines;
        loop {
            let page = read_incremental_diff(
                p,
                &IncrementalDiffRequest {
                    base_ref: Some(base.clone()),
                    head_ref: Some(head.clone()),
                    path: Some("big.rs".into()),
                    start_line: Some(cursor),
                    max_lines: Some(35),
                    max_chars: Some(900),
                    ..Default::default()
                },
            )
            .unwrap();
            pages += 1;
            total_lines = page.total_lines;
            assert_eq!(page.start_line, cursor);
            assert!(page.end_line >= page.start_line);
            assert!(page.end_line - page.start_line + 1 <= 35);
            assert!(page.returned_chars <= 900 || page.end_line == page.start_line);
            assert!(page.estimated_tokens <= DEFAULT_DIFF_PAGE_MAX_TOKENS + 120);
            if page.rendered.contains("单行超长已截断") {
                seen_minified_clamped = true;
            }
            if let Some(next) = page.next_start_line {
                assert!(page.truncated);
                assert_eq!(next, page.end_line + 1);
                assert!(page.rendered.contains(&format!("start_line={next}")));
                cursor = next;
            } else {
                assert!(!page.truncated);
                assert_eq!(page.end_line, page.total_lines);
                break;
            }
            assert!(pages < 40, "分页不应死循环");
        }
        assert!(pages >= 4, "大文件应拆分为多页，实际 {pages} 页（共 {total_lines} 行）");
        assert!(seen_minified_clamped, "超长单行应被截断保护");

        // 3) 多文件模式跳过敏感文件内容，且默认参数（干净仓库）回退 HEAD~1..HEAD
        let multi = read_incremental_diff(p, &IncrementalDiffRequest::default()).unwrap();
        assert_eq!(multi.base_commit, base);
        assert_eq!(multi.head_commit.as_deref(), Some(head.as_str()));
        assert!(multi.skipped_sensitive.iter().any(|s| s == ".env"));
        assert!(!multi.rendered.contains("changeme_secret_ts06"));

        // 4) 工作区脏改动时默认对比 HEAD..工作区（含未跟踪文件）
        std::fs::write(p.join("untracked.rs"), "pub fn fresh_untracked() {}\n").unwrap();
        let dirty_page = read_incremental_diff(p, &IncrementalDiffRequest::default()).unwrap();
        assert_eq!(dirty_page.base_commit, head);
        assert!(dirty_page.head_commit.is_none());
        assert!(dirty_page.rendered.contains("fresh_untracked"));

        // 5) 起始行超界优雅返回
        let oob = read_incremental_diff(
            p,
            &IncrementalDiffRequest {
                base_ref: Some(base.clone()),
                head_ref: Some(head.clone()),
                path: Some("small.rs".into()),
                start_line: Some(9999),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!oob.truncated);
        assert!(oob.next_start_line.is_none());
        assert!(oob.rendered.contains("已超出末尾"));

        // 6) 安全门禁：拒绝敏感文件、路径穿越与非法引用
        assert!(
            read_incremental_diff(
                p,
                &IncrementalDiffRequest {
                    base_ref: Some(base.clone()),
                    head_ref: Some(head.clone()),
                    path: Some(".env".into()),
                    ..Default::default()
                },
            )
            .is_err()
        );
        for bad_path in ["../etc/passwd", "/etc/passwd", "-p", "a/../../b"] {
            assert!(
                read_incremental_diff(
                    p,
                    &IncrementalDiffRequest {
                        base_ref: Some(base.clone()),
                        head_ref: Some(head.clone()),
                        path: Some(bad_path.into()),
                        ..Default::default()
                    },
                )
                .is_err(),
                "应拒绝非法路径 {bad_path}"
            );
        }
        for bad_ref in ["--output=/tmp/evil", "HEAD..HEAD~1", "bad ref"] {
            assert!(
                read_incremental_diff(
                    p,
                    &IncrementalDiffRequest {
                        base_ref: Some(bad_ref.into()),
                        ..Default::default()
                    },
                )
                .is_err(),
                "应拒绝非法引用 {bad_ref}"
            );
        }
    }
}
