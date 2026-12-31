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
use devpulse_core::sync::repo_key;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::git;
use crate::knowledge;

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
    pub bot_pointers: Option<Vec<CapsuleCodePointer>>,
    pub task_id: String,
    pub project: Option<CapsuleProject>,
    pub task: CapsuleTask,
    pub conclusion: Option<CapsuleConclusion>,
    pub result_ref: Option<CapsuleResultRef>,
    pub target_env: Option<String>,
    pub cwd: Option<PathBuf>,
    pub fallback_branch: Option<String>,
    pub base_commit: Option<String>,
}

/// 项目侧结构化现场采集输入（`root` 为 `None` 表示免仓库团队项目）。
pub struct ProjectCollectSeed {
    pub project: CapsuleProject,
    pub root: Option<PathBuf>,
}

/// 从本地 Store 提取任务元数据与瘦身结论（不做磁盘/git I/O；不复制完整 `result_text` 全文）。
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

    let raw_goal = detail.turns.first().map(|t| t.prompt.trim().to_string()).filter(|s| !s.is_empty());
    let target_env = crate::env_guard::extract_target_env_from_text(&detail.task.title)
        .or_else(|| raw_goal.as_deref().and_then(crate::env_guard::extract_target_env_from_text));

    let raw_last_msg = detail
        .items
        .iter()
        .rev()
        .find(|i| i.kind == ItemKind::AgentMessage)
        .and_then(|i| i.payload.get("text").and_then(|v| v.as_str()))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let short_summary = raw_last_msg
        .as_deref()
        .map(|s| build_short_result_summary(s, MAX_CONCLUSION_CHARS))
        .filter(|s| !s.is_empty());
    let has_full_result = raw_last_msg
        .as_deref()
        .is_some_and(|full| short_summary.as_deref().is_none_or(|sh| full.len() > sh.len()));

    let verification_status = match detail.turns.last().map(|t| &t.status) {
        Some(TurnStatus::Failed | TurnStatus::Interrupted) => "failed",
        _ => "unverified",
    };

    let failure = detail
        .turns
        .last()
        .filter(|t| matches!(t.status, TurnStatus::Failed | TurnStatus::Interrupted))
        .and_then(|t| t.failure_message.clone())
        .filter(|s| !s.trim().is_empty())
        .map(|s| build_short_result_summary(&s, 240));

    let short_goal = raw_goal
        .as_deref()
        .map(|g| build_short_result_summary(g, MAX_CONCLUSION_CHARS))
        .filter(|s| !s.is_empty());

    let conclusion = short_summary
        .clone()
        .or_else(|| short_goal.clone())
        .map(|summary| CapsuleConclusion {
            summary,
            impact: None,
            next_step: None,
            verification_status: Some(verification_status.to_string()),
            verification_note: failure.clone(),
            acceptance: Vec::new(),
        });

    let result_ref = short_summary.as_ref().map(|sum| CapsuleResultRef {
        run_id: detail.task.id.clone(),
        summary: sum.clone(),
        verification_status: verification_status.to_string(),
        has_full_result,
        owner_only: true,
    });

    // 兼容字段仅保留短摘要与基础状态，绝不复制完整 last_prompt / 全量 result_text / plan 流水
    let task_ctx = CapsuleTask {
        title: detail.task.title.clone(),
        status: Some(detail.task.status.as_str().to_string()),
        workspace_mode: session.map(|s| s.workspace_mode.as_str().to_string()),
        turns: detail.turns.len(),
        goal: short_goal,
        last_prompt: None,
        last_summary: short_summary,
        plan: Vec::new(),
        failure,
    };

    let bot_pointers = if session.is_some_and(|s| s.workspace_mode == WorkspaceMode::RemoteBot) {
        let mut pointers = Vec::new();
        if let Some(item) = detail.items.iter().rev().find(|i| i.payload["type"] == "bot_completed" && detail.turns.last().is_some_and(|t|t.id==i.turn_id)) {
            for raw in item.payload["code_pointers"].as_array().into_iter().flatten().take(8) {
                let mut pointer = raw.clone();
                if pointer.get("commit_sha").is_some() { pointer["commit"] = pointer["commit_sha"].clone(); }
                if let Ok(mut cp) = serde_json::from_value::<CapsuleCodePointer>(pointer)
                    && is_valid_commit_sha(&cp.commit) && cp.base_commit.as_deref().is_some_and(is_valid_commit_sha) {
                    cp.pushed = None;
                    pointers.push(cp);
                }
            }
        }
        Some(pointers)
    } else { None };
    Ok(TaskCollectSeed {
        bot_pointers,
        task_id: detail.task.id,
        project,
        task: task_ctx,
        conclusion,
        result_ref,
        target_env,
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

/// 判断提交是否已存在于任意远端跟踪分支（未推送改动判定依据）。
fn is_commit_pushed(repo: &Path, commit: &str) -> Option<bool> {
    if !is_valid_commit_sha(commit) {
        return None;
    }
    let out = git::run(repo, &["branch", "-r", "--contains", commit]).ok()?;
    Some(!out.trim().is_empty())
}

fn build_code_pointer(
    project: Option<&CapsuleProject>,
    repo: Option<&Path>,
    git_ctx: Option<&CapsuleGit>,
    diff_ctx: Option<&CapsuleDiff>,
) -> Vec<CapsuleCodePointer> {
    let Some(g) = git_ctx else {
        return Vec::new();
    };
    let repo_id = project
        .and_then(|p| p.remote_url.clone().filter(|s| !s.is_empty()).or_else(|| Some(p.name.clone())))
        .unwrap_or_default();
    let commit = g.head_commit.clone().unwrap_or_default();
    if repo_id.is_empty() && commit.is_empty() && g.branch.is_none() {
        return Vec::new();
    }
    let pushed = if g.dirty {
        Some(false)
    } else if let Some(r) = repo
        && !commit.is_empty()
    {
        is_commit_pushed(r, &commit)
    } else {
        None
    };

    let mut files = Vec::new();
    let mut total_files = 0usize;
    let mut files_truncated = false;
    if let Some(d) = diff_ctx {
        total_files = d.total_files;
        files_truncated = d.omitted_files > 0 || d.files.len() > MAX_POINTER_FILES;
        for f in d.files.iter().take(MAX_POINTER_FILES) {
            if let Some(safe) = sanitize_safe_rel_path(&f.path)
                && !is_sensitive_path(&safe)
            {
                files.push(CapsuleFilePointer {
                    path: safe,
                    status: Some(f.status.clone()),
                    symbol: None,
                    line_range: None,
                });
            }
        }
    }

    vec![CapsuleCodePointer {
        repo_id,
        branch: g.branch.clone(),
        commit,
        base_commit: g.base_commit.clone(),
        files,
        total_files,
        files_truncated,
        pushed,
    }]
}

/// 结合任务种子与本机 git 仓库采集瘦身 v2 结构化现场（有仓指针化 + 免仓摘要 + 短结果引用）。
pub fn collect_task_context(seed: TaskCollectSeed) -> CapsuleContext {
    let repo_dir = seed.cwd.as_deref().filter(|d| seed.bot_pointers.is_none() && d.is_dir() && git::is_repo(d));
    let (git_ctx, diff_ctx) = match repo_dir {
        Some(dir) => collect_git_and_diff(dir, seed.base_commit.as_deref(), seed.fallback_branch.as_deref()),
        None => (
            seed.fallback_branch.map(|b| CapsuleGit { branch: Some(b), base_commit: seed.base_commit, ..Default::default() }),
            None,
        ),
    };
    let code_pointers = seed.bot_pointers.unwrap_or_else(|| build_code_pointer(seed.project.as_ref(), repo_dir, git_ctx.as_ref(), diff_ctx.as_ref()));
    let env_evidences = seed
        .target_env
        .as_ref()
        .map(|env| {
            vec![CapsuleEnvEvidence {
                project_id: None,
                environment: env.clone(),
                provider: "unknown".into(),
                observed_at: devpulse_core::ids::now_ms(),
                deployed_version: None,
                deployed_commit: None,
                evidence_status: "unknown".into(),
                call_id: None,
                note: Some("未上报部署证据，请以运行态 provider 核验为准".into()),
            }]
        })
        .unwrap_or_default();

    let mut ctx = CapsuleContext {
        version: CAPSULE_CONTEXT_VERSION,
        project: seed.project,
        conclusion: seed.conclusion,
        code_pointers,
        env_evidences,
        ops_summary: None,
        patch_attachment: None,
        result_ref: seed.result_ref,
        summary: None,
        environment: seed.target_env,
        revision: None,
        git: git_ctx,
        diff: diff_ctx,
        task: Some(seed.task),
        ..Default::default()
    };
    let _ = ctx.normalize_for_v2_write();
    ctx
}

/// 结合项目主检出采集瘦身 v2 结构化现场（免仓库项目仅保留项目信息与业务摘要，不采集 Git）。
pub fn collect_project_context(seed: ProjectCollectSeed) -> CapsuleContext {
    let repo_dir = seed.root.as_deref().filter(|r| r.is_dir() && git::is_repo(r));
    let (git_ctx, diff_ctx) = match repo_dir {
        Some(root) => collect_git_and_diff(root, None, None),
        None => (None, None),
    };
    let code_pointers = build_code_pointer(Some(&seed.project), repo_dir, git_ctx.as_ref(), diff_ctx.as_ref());
    let mut ctx = CapsuleContext {
        version: CAPSULE_CONTEXT_VERSION,
        project: Some(seed.project),
        conclusion: None,
        code_pointers,
        env_evidences: Vec::new(),
        ops_summary: None,
        patch_attachment: None,
        result_ref: None,
        summary: None,
        environment: None,
        revision: None,
        git: git_ctx,
        diff: diff_ctx,
        task: None,
        ..Default::default()
    };
    let _ = ctx.normalize_for_v2_write();
    ctx
}

/// 从 git 仓库采集分支、精确提交、基线与改动文件清单（v2 瘦身：默认不再采集 `recent_commits` 历史串与内联 `diff.summary` 正文）。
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
        recent_commits: Vec::new(),
    };

    let diff_ctx = effective_base.as_deref().and_then(|base| collect_diff_manifest(repo, base).ok());
    (Some(git_ctx), diff_ctx)
}

/// 仅采集改动文件清单与统计（最多保留 20 个关键文件，绝不内联 Diff 正文，跳过敏感文件）。
fn collect_diff_manifest(repo: &Path, base: &str) -> git::Result<CapsuleDiff> {
    let stats = git::diff_stat(repo, base)?;
    let total_files = stats.len();
    let mut additions = 0i64;
    let mut deletions = 0i64;
    let mut files = Vec::with_capacity(stats.len().min(MAX_POINTER_FILES));
    let mut skipped_sensitive = Vec::new();
    let mut omitted_files = 0usize;

    for f in &stats {
        additions += f.additions;
        deletions += f.deletions;
        if is_sensitive_path(&f.path) {
            skipped_sensitive.push(f.path.clone());
            continue;
        }
        if files.len() < MAX_POINTER_FILES {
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

    Ok(CapsuleDiff {
        total_files,
        additions,
        deletions,
        files,
        omitted_files,
        summary: String::new(),
        truncated: omitted_files > 0,
        has_summary: false,
        skipped_sensitive,
    })
}

/// 接收方现场恢复预检结果（P2 严格核对：支持浅克隆补取、同名异仓校验、禁止分支漂移与缺提交静默替换）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RestorePlan {
    /// 隔离工作区可基于的引用（精确 commit 或旧版无 SHA 时的分支）；不可达或分支漂移时为 `None`（除非用户显式选择偏离基准）。
    pub matched_ref: Option<String>,
    pub matched_commit: Option<String>,
    pub current_branch: Option<String>,
    #[serde(default)]
    pub local_head: Option<String>,
    #[serde(default)]
    pub target_branch: Option<String>,
    #[serde(default)]
    pub target_commit: Option<String>,
    #[serde(default)]
    pub target_pushed: Option<bool>,
    #[serde(default)]
    pub remote_branch_ref: Option<String>,
    #[serde(default)]
    pub remote_branch_commit: Option<String>,
    pub fetched: bool,
    #[serde(default)]
    pub fetch_attempted: bool,
    #[serde(default)]
    pub fetch_error: Option<String>,
    pub exact_commit: bool,
    #[serde(default)]
    pub reachable: bool,
    #[serde(default)]
    pub branch_drifted: bool,
    #[serde(default)]
    pub repo_mismatch: bool,
    #[serde(default)]
    pub base_reachable: bool,
    #[serde(default)]
    pub is_shallow: bool,
    /// `exact` | `branch_matched` | `no_baseline` | `commit_missing` | `branch_drifted` | `branch_missing` | `repo_mismatch` | `deviated_remote` | `deviated_local`
    #[serde(default)]
    pub baseline_status: String,
    /// 是否需要接收方显式三选一确认后方可继续（缺失提交/分支漂移/缺分支/同名异仓均为 true，绝不静默错基准）。
    #[serde(default)]
    pub requires_confirmation: bool,
    /// 用户是否显式选择了与胶囊目标不一致的基准继续。
    #[serde(default)]
    pub deviated: bool,
    #[serde(default)]
    pub deviation_note: Option<String>,
    pub note: String,
}

/// 接收方在基准不一致时的显式选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreBaselineChoice {
    Strict,
    RemoteBranch,
    CurrentHead,
}

impl RestoreBaselineChoice {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).unwrap_or("") {
            "remote_branch" => Self::RemoteBranch,
            "current_head" => Self::CurrentHead,
            _ => Self::Strict,
        }
    }
}

/// 在接收方本地仓库定位胶囊对应的分支/提交（绝不修改当前主检出工作区；指定 SHA 或分支不可达时严禁静默替换）。
pub fn prepare_restore(repo: &Path, branch: Option<&str>, head_commit: Option<&str>, fetch_remote: bool) -> RestorePlan {
    prepare_restore_strict(repo, None, branch, head_commit, None, fetch_remote)
}

/// 结合完整胶囊上下文做严格本机定位校验（含同名异仓远端比对、浅克隆精确 SHA 补取、基线可达性与防分支漂移）。
pub fn prepare_restore_with_context(
    repo: &Path,
    ctx: Option<&CapsuleContext>,
    fetch_remote: bool,
) -> RestorePlan {
    let projected = ctx.map(|c| c.project_for_read(false));
    let ptr = projected.as_ref().and_then(|c| c.code_pointers.first());
    let expected_remote = projected
        .as_ref()
        .and_then(|c| c.project.as_ref())
        .and_then(|p| p.remote_url.as_deref())
        .or_else(|| ptr.map(|p| p.repo_id.as_str()).filter(|r| r.contains('/') || r.contains(':')));
    let branch = ptr
        .and_then(|p| p.branch.as_deref())
        .or_else(|| projected.as_ref().and_then(|c| c.git.as_ref()).and_then(|g| g.branch.as_deref()));
    let head = ptr
        .map(|p| p.commit.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| projected.as_ref().and_then(|c| c.git.as_ref()).and_then(|g| g.head_commit.as_deref()));
    let base = ptr
        .and_then(|p| p.base_commit.as_deref())
        .or_else(|| projected.as_ref().and_then(|c| c.git.as_ref()).and_then(|g| g.base_commit.as_deref()));
    let mut plan = prepare_restore_strict(repo, expected_remote, branch, head, base, fetch_remote);
    plan.target_pushed = ptr.and_then(|p| p.pushed);
    plan
}

/// 根据接收方显式选择更新预检结果（`RemoteBranch` / `CurrentHead` 会显式标注基准偏离，绝不静默替换）。
pub fn apply_restore_baseline_choice(
    plan: &mut RestorePlan,
    choice: RestoreBaselineChoice,
) -> Result<(), String> {
    if plan.repo_mismatch {
        return Err("本机仓库远端地址与胶囊不一致，请切换正确项目后再恢复".into());
    }
    match choice {
        RestoreBaselineChoice::Strict => Ok(()),
        RestoreBaselineChoice::RemoteBranch => {
            if plan.reachable && !plan.requires_confirmation {
                return Ok(());
            }
            let Some(ref remote_ref) = plan.remote_branch_ref else {
                return Err("远端暂未找到对应分支（发起方可能尚未推送），请提醒对方推送或改用本机当前版本".into());
            };
            let target_desc = format_target_desc(plan.target_branch.as_deref(), plan.target_commit.as_deref());
            let remote_short = plan
                .remote_branch_commit
                .as_deref()
                .map(|s| short_ref(s, 8))
                .unwrap_or_else(|| "未知".into());
            let dev_note = format!(
                "已改用远端分支 {remote_ref}（{remote_short}）继续；原胶囊目标为 {target_desc}（本机与远端均缺失该精确提交，存在基准偏离）"
            );
            plan.matched_ref = Some(remote_ref.clone());
            plan.matched_commit = plan.remote_branch_commit.clone();
            plan.baseline_status = "deviated_remote".into();
            plan.requires_confirmation = false;
            plan.deviated = true;
            plan.deviation_note = Some(dev_note.clone());
            plan.note = format!("⚠ 基准偏离：{dev_note}");
            Ok(())
        }
        RestoreBaselineChoice::CurrentHead => {
            if plan.reachable && !plan.requires_confirmation {
                return Ok(());
            }
            let target_desc = format_target_desc(plan.target_branch.as_deref(), plan.target_commit.as_deref());
            let local_branch = plan.current_branch.as_deref().unwrap_or("当前 HEAD");
            let local_short = plan
                .local_head
                .as_deref()
                .map(|s| short_ref(s, 8))
                .unwrap_or_else(|| "未知".into());
            let dev_note = format!(
                "已按用户确认改用本机当前版本 {local_branch}（{local_short}）继续；原胶囊目标为 {target_desc}（本机缺失该提交，存在基准偏离）"
            );
            plan.matched_ref = plan.local_head.clone();
            plan.matched_commit = plan.local_head.clone();
            plan.baseline_status = "deviated_local".into();
            plan.requires_confirmation = false;
            plan.deviated = true;
            plan.deviation_note = Some(dev_note.clone());
            plan.note = format!("⚠ 基准偏离：{dev_note}");
            Ok(())
        }
    }
}

fn format_target_desc(branch: Option<&str>, commit: Option<&str>) -> String {
    match (branch, commit) {
        (Some(b), Some(c)) => format!("{b} @ {}", short_ref(c, 8)),
        (None, Some(c)) => short_ref(c, 8),
        (Some(b), None) => format!("分支 {b}"),
        (None, None) => "未指定基准".into(),
    }
}

fn sanitize_fetch_err(raw: &str) -> String {
    let first = raw.lines().find(|l| !l.trim().is_empty()).unwrap_or("拉取远端失败");
    let clean = devpulse_core::sanitize::scan_and_redact_text(first.trim()).redacted;
    clean.chars().take(180).collect()
}

pub fn prepare_restore_strict(
    repo: &Path,
    expected_remote: Option<&str>,
    branch: Option<&str>,
    head_commit: Option<&str>,
    base_commit: Option<&str>,
    fetch_remote: bool,
) -> RestorePlan {
    let current_branch = git::current_branch(repo);
    let local_head = git::head_commit(repo);
    let is_shallow = git::run(repo, &["rev-parse", "--is-shallow-repository"])
        .ok()
        .is_some_and(|s| s.trim() == "true");

    let branch_clean = branch
        .map(str::trim)
        .filter(|b| !b.is_empty() && git::valid_ref_name(b).is_ok());
    let head_clean = head_commit
        .map(str::trim)
        .filter(|h| is_valid_commit_sha(h));
    let base_clean = base_commit
        .map(str::trim)
        .filter(|b| is_valid_commit_sha(b));

    let target_branch = branch_clean.map(str::to_string);
    let target_commit = head_clean.map(str::to_string);

    // 0. 同名异仓校验：胶囊登记远端与本机 origin 远端 repo_key 不一致时阻断，防止静默错仓定位
    if let Some(exp_remote) = expected_remote.and_then(repo_key)
        && let Ok(local_remote) = git::run(repo, &["config", "--get", "remote.origin.url"])
        && let Some(local_key) = repo_key(&local_remote)
        && local_key != exp_remote
    {
        return RestorePlan {
            matched_ref: None,
            matched_commit: None,
            current_branch,
            local_head,
            target_branch,
            target_commit,
            repo_mismatch: true,
            is_shallow,
            baseline_status: "repo_mismatch".into(),
            requires_confirmation: true,
            note: "本机所选仓库远端地址与胶囊登记仓库不一致（同名异仓），已禁止静默匹配，请切换或绑定正确仓库".into(),
            ..Default::default()
        };
    }

    let resolve_commit_local = |sha: &str| -> Option<String> {
        git::run(repo, &["rev-parse", "--verify", &format!("{sha}^{{commit}}")]).ok()
    };

    let mut fetched = false;
    let mut fetch_attempted = false;
    let mut fetch_error: Option<String> = None;
    if fetch_remote && git::is_repo(repo) {
        fetch_attempted = true;
        // 浅克隆或缺失目标提交时，优先按精确 SHA 补取，再尝试按分支补取
        if let Some(h) = head_clean
            && resolve_commit_local(h).is_none()
        {
            match git::run(repo, &["fetch", "--quiet", "origin", h]) {
                Ok(_) => fetched = true,
                Err(e) => fetch_error = Some(sanitize_fetch_err(&e.to_string())),
            }
            if resolve_commit_local(h).is_none()
                && let Some(b) = branch_clean
            {
                match git::run(repo, &["fetch", "--quiet", "origin", b]) {
                    Ok(_) => {
                        fetched = true;
                        fetch_error = None;
                    }
                    Err(e) if fetch_error.is_none() => fetch_error = Some(sanitize_fetch_err(&e.to_string())),
                    Err(_) => {}
                }
            }
            if resolve_commit_local(h).is_none() && is_shallow {
                let _ = git::run(repo, &["fetch", "--quiet", "--deepen=50", "origin"]);
            }
        } else if let Some(b) = branch_clean {
            match git::run(repo, &["fetch", "--quiet", "origin", b]) {
                Ok(_) => fetched = true,
                Err(e) => fetch_error = Some(sanitize_fetch_err(&e.to_string())),
            }
        }
        if !fetched {
            match git::run(repo, &["fetch", "--quiet", "origin"]) {
                Ok(_) => {
                    fetched = true;
                    fetch_error = None;
                }
                Err(e) if fetch_error.is_none() => fetch_error = Some(sanitize_fetch_err(&e.to_string())),
                Err(_) => {}
            }
        }
        if let Some(bc) = base_clean
            && resolve_commit_local(bc).is_none()
        {
            let _ = git::run(repo, &["fetch", "--quiet", "origin", bc]);
        }
    }

    let (remote_branch_ref, remote_branch_commit) = branch_clean
        .and_then(|b| {
            let rr = format!("origin/{b}");
            git::run(repo, &["rev-parse", "--verify", &format!("refs/remotes/{rr}^{{commit}}")])
                .ok()
                .map(|sha| (Some(rr), Some(sha)))
        })
        .unwrap_or((None, None));

    let base_reachable = base_clean.is_none_or(|b| resolve_commit_local(b).is_some());

    // 1. 提供了明确提交 SHA：必须精确命中该 SHA，绝不允许用漂移后的分支头或当前 HEAD 静默替换！
    if let Some(h) = head_clean {
        if let Some(resolved) = resolve_commit_local(h) {
            let short: String = resolved.chars().take(8).collect();
            let label = branch_clean.map(|b| format!("{b} @ {short}")).unwrap_or_else(|| short.clone());
            let base_warn = if !base_reachable {
                "（注意：基线提交在当前浅克隆/本地不可达，精确范围对比需补全历史或单提交查看）"
            } else {
                ""
            };
            return RestorePlan {
                matched_ref: Some(resolved.clone()),
                matched_commit: Some(resolved),
                current_branch,
                local_head,
                target_branch,
                target_commit,
                remote_branch_ref,
                remote_branch_commit,
                fetched,
                fetch_attempted,
                fetch_error: None,
                exact_commit: true,
                reachable: true,
                branch_drifted: false,
                repo_mismatch: false,
                base_reachable,
                is_shallow,
                baseline_status: "exact".into(),
                requires_confirmation: false,
                note: format!("已精确定位到提交 {label}，将在隔离工作区基于该提交继续（不改动当前主检出）{base_warn}"),
                ..Default::default()
            };
        }

        // 目标 SHA 不可达：检测分支是否已漂移，明确告警且绝不静默替换
        let mut drifted_sha: Option<(String, String)> = None;
        if let (Some(rr), Some(rsha)) = (remote_branch_ref.clone(), remote_branch_commit.clone()) {
            drifted_sha = Some((rr, rsha));
        } else if let Some(b) = branch_clean
            && let Ok(r) = git::run(repo, &["rev-parse", "--verify", &format!("refs/heads/{b}^{{commit}}")])
        {
            drifted_sha = Some((b.to_string(), r));
        }
        let h_short = short_ref(h, 8);
        if let Some((ref_name, other_sha)) = drifted_sha {
            let o_short = short_ref(&other_sha, 8);
            return RestorePlan {
                matched_ref: None,
                matched_commit: None,
                current_branch,
                local_head,
                target_branch,
                target_commit,
                remote_branch_ref,
                remote_branch_commit,
                fetched,
                fetch_attempted,
                fetch_error,
                exact_commit: false,
                reachable: false,
                branch_drifted: true,
                repo_mismatch: false,
                base_reachable,
                is_shallow,
                baseline_status: "branch_drifted".into(),
                requires_confirmation: true,
                note: format!(
                    "目标提交 {h_short} 本机与远端不可达（分支 {ref_name} 已指向 {o_short}，分支漂移已禁止静默替换），请选择拉取远端、改用当前版本（标偏离）或联系发起方推送"
                ),
                ..Default::default()
            };
        }
        let shallow_hint = if is_shallow { "（当前为浅克隆，可先补全远端历史）" } else { "" };
        return RestorePlan {
            matched_ref: None,
            matched_commit: None,
            current_branch,
            local_head,
            target_branch,
            target_commit,
            remote_branch_ref,
            remote_branch_commit,
            fetched,
            fetch_attempted,
            fetch_error,
            exact_commit: false,
            reachable: false,
            branch_drifted: false,
            repo_mismatch: false,
            base_reachable,
            is_shallow,
            baseline_status: "commit_missing".into(),
            requires_confirmation: true,
            note: format!(
                "目标提交 {h_short} 本机与远端均不可达{shallow_hint}（发起方可能尚未推送），已阻止静默使用错误基准；请选择拉取远端、改用当前版本（标偏离）或提醒发起方推送/附 Patch"
            ),
            ..Default::default()
        };
    }

    // 2. 兼容无提交 SHA 的旧版分支胶囊：按远端分支 -> 本机分支解析
    if let Some(b) = branch_clean {
        if let (Some(remote_ref), Some(resolved)) = (remote_branch_ref.clone(), remote_branch_commit.clone()) {
            let short: String = resolved.chars().take(8).collect();
            return RestorePlan {
                matched_ref: Some(remote_ref.clone()),
                matched_commit: Some(resolved),
                current_branch,
                local_head,
                target_branch,
                target_commit,
                remote_branch_ref: Some(remote_ref.clone()),
                remote_branch_commit: remote_branch_commit.clone(),
                fetched,
                fetch_attempted,
                fetch_error: None,
                exact_commit: false,
                reachable: true,
                branch_drifted: false,
                repo_mismatch: false,
                base_reachable,
                is_shallow,
                baseline_status: "branch_matched".into(),
                requires_confirmation: false,
                note: format!("已定位到远端分支 {remote_ref}（{short}），将在隔离工作区基于该分支继续"),
                ..Default::default()
            };
        }
        if let Ok(resolved) = git::run(repo, &["rev-parse", "--verify", &format!("refs/heads/{b}^{{commit}}")]) {
            let short: String = resolved.chars().take(8).collect();
            return RestorePlan {
                matched_ref: Some(b.to_string()),
                matched_commit: Some(resolved),
                current_branch,
                local_head,
                target_branch,
                target_commit,
                remote_branch_ref,
                remote_branch_commit,
                fetched,
                fetch_attempted,
                fetch_error: None,
                exact_commit: false,
                reachable: true,
                branch_drifted: false,
                repo_mismatch: false,
                base_reachable,
                is_shallow,
                baseline_status: "branch_matched".into(),
                requires_confirmation: false,
                note: format!("已定位到本机分支 {b}（{short}），将在隔离工作区基于该分支继续"),
                ..Default::default()
            };
        }
        // 指定了分支但本机与远端都找不到：严禁静默落到当前 HEAD！
        return RestorePlan {
            matched_ref: None,
            matched_commit: None,
            current_branch,
            local_head,
            target_branch,
            target_commit,
            remote_branch_ref,
            remote_branch_commit,
            fetched,
            fetch_attempted,
            fetch_error,
            exact_commit: false,
            reachable: false,
            branch_drifted: false,
            repo_mismatch: false,
            base_reachable,
            is_shallow,
            baseline_status: "branch_missing".into(),
            requires_confirmation: true,
            note: format!(
                "本机与远端均未找到目标分支 {b}（发起方可能尚未推送），已阻止静默使用当前版本；请选择拉取远端、改用当前版本（标偏离）或提醒发起方推送"
            ),
            ..Default::default()
        };
    }

    let fallback = current_branch.clone().unwrap_or_else(|| "当前 HEAD".into());
    RestorePlan {
        matched_ref: None,
        matched_commit: local_head.clone(),
        current_branch,
        local_head,
        target_branch,
        target_commit,
        remote_branch_ref,
        remote_branch_commit,
        fetched,
        fetch_attempted,
        fetch_error,
        exact_commit: false,
        reachable: false,
        branch_drifted: false,
        repo_mismatch: false,
        base_reachable,
        is_shallow,
        baseline_status: "no_baseline".into(),
        requires_confirmation: false,
        note: format!("胶囊未附带分支与提交定位，将基于 {fallback} 创建隔离工作区并附带交接上下文"),
        ..Default::default()
    }
}

/// 跨环境部署对照结论（P2：缺一侧标未知，不借另一环境日志补齐；版本一致仍提示配置差异可能）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EnvComparisonReport {
    pub environments: Vec<CapsuleEnvEvidence>,
    /// `same_commit` | `different_commit` | `incomplete` | `mock_present`
    pub status: String,
    pub summary: String,
    pub can_local_diff: bool,
    pub diff_pair: Option<(String, String)>,
}

pub fn compare_env_evidences(evidences: &[CapsuleEnvEvidence]) -> EnvComparisonReport {
    if evidences.is_empty() {
        return EnvComparisonReport {
            environments: Vec::new(),
            status: "incomplete".into(),
            summary: "尚未采集任何环境部署证据（均标未知，不得以分支头或另一环境日志补位）。".into(),
            can_local_diff: false,
            diff_pair: None,
        };
    }
    let has_mock = evidences.iter().any(|e| e.provider == "mock" || e.evidence_status == "mock");
    if has_mock {
        return EnvComparisonReport {
            environments: evidences.to_vec(),
            status: "mock_present".into(),
            summary: "存在 mock 模拟环境数据，不作为真实部署证据。".into(),
            can_local_diff: false,
            diff_pair: None,
        };
    }
    if evidences.len() == 1 {
        let e = &evidences[0];
        let st = if e.deployed_commit.is_some() || e.deployed_version.is_some() {
            format!(
                "仅观测到 {} 环境（{} 上报 {}），缺少对照环境记录，对照侧标未知。",
                e.environment,
                e.provider,
                e.deployed_version
                    .as_deref()
                    .or(e.deployed_commit.as_deref())
                    .unwrap_or("未知")
            )
        } else {
            format!("{} 环境尚未上报部署版本（标待确认），不借其他环境日志补齐。", e.environment)
        };
        return EnvComparisonReport {
            environments: evidences.to_vec(),
            status: "incomplete".into(),
            summary: st,
            can_local_diff: false,
            diff_pair: None,
        };
    }
    let a = &evidences[0];
    let b = &evidences[1];
    match (a.deployed_commit.as_deref(), b.deployed_commit.as_deref()) {
        (Some(ca), Some(cb)) if is_valid_commit_sha(ca) && is_valid_commit_sha(cb) => {
            if ca.eq_ignore_ascii_case(cb) {
                EnvComparisonReport {
                    environments: evidences.to_vec(),
                    status: "same_commit".into(),
                    summary: format!(
                        "{} 与 {} 部署提交一致（{}），但仍可能存在环境配置或数据差异，请分别排查脱敏结论。",
                        a.environment,
                        b.environment,
                        short_ref(ca, 8)
                    ),
                    can_local_diff: false,
                    diff_pair: None,
                }
            } else {
                EnvComparisonReport {
                    environments: evidences.to_vec(),
                    status: "different_commit".into(),
                    summary: format!(
                        "{}（{}）与 {}（{}）部署提交不同，两端提交均可达时可在本机直接比较差异。",
                        a.environment,
                        short_ref(ca, 8),
                        b.environment,
                        short_ref(cb, 8)
                    ),
                    can_local_diff: true,
                    diff_pair: Some((ca.to_string(), cb.to_string())),
                }
            }
        }
        _ => EnvComparisonReport {
            environments: evidences.to_vec(),
            status: "incomplete".into(),
            summary: format!(
                "{} 与 {} 中至少一侧缺少真实部署提交，缺失侧标未知，不可借另一环境日志或分支头补位。",
                a.environment, b.environment
            ),
            can_local_diff: false,
            diff_pair: None,
        },
    }
}

/// P3：未推送 Patch 候选文件条目（供发送方逐文件预览与显式勾选）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UnpushedPatchCandidate {
    pub path: String,
    pub status: String,
    pub additions: i64,
    pub deletions: i64,
    pub bytes: usize,
    pub binary: bool,
    pub excluded_reason: Option<String>,
    pub selected: bool,
}

/// P3：未推送 Patch 扫描与打包预览结果（仅含未推送部分，绝不包含已推送提交、敏感文件、忽略项、二进制或生成物）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UnpushedPatchPreview {
    pub has_unpushed: bool,
    pub base_commit: Option<String>,
    pub files: Vec<UnpushedPatchCandidate>,
    pub total_selected_bytes: usize,
    pub max_bytes: usize,
    pub blocked_reasons: Vec<String>,
    pub sha256: Option<String>,
    pub patch_text: Option<String>,
}

/// 定位“仅未推送改动”的精确基线（排除所有已推送提交）。
fn resolve_unpushed_base(repo: &Path) -> Option<String> {
    if let Ok(st) = git::status(repo)
        && let Some(ref up) = st.upstream
        && let Ok(sha) = git::run(repo, &["rev-parse", "--verify", &format!("{up}^{{commit}}")])
    {
        return Some(sha);
    }
    if let Some(branch) = git::current_branch(repo)
        && let Ok(sha) = git::run(repo, &["rev-parse", "--verify", &format!("refs/remotes/origin/{branch}^{{commit}}")])
    {
        return Some(sha);
    }
    // 新建尚未推远端的分支：与远端默认分支取 merge-base，确保已推送主线提交不会混入 patch
    for cand in ["origin/HEAD", "origin/main", "origin/master"] {
        if let Ok(mb) = git::run(repo, &["merge-base", "HEAD", cand])
            && is_valid_commit_sha(&mb)
        {
            return Some(mb);
        }
    }
    // 纯本地无远端仓库：仅取 HEAD（包含未提交改动，不含历史提交）
    git::head_commit(repo)
}

fn is_git_ignored(repo: &Path, rel_path: &str) -> bool {
    git::run(repo, &["check-ignore", "-q", "--", rel_path]).is_ok()
}

/// 扫描仓库未推送改动（排除已推送提交），过滤敏感/忽略/二进制/生成物，并在选中文件上执行密钥扫描与 64 KiB 上限门禁。
pub fn prepare_unpushed_patch(
    repo: &Path,
    selected_paths: Option<&[String]>,
) -> Result<UnpushedPatchPreview, String> {
    if !repo.is_dir() || !git::is_repo(repo) {
        return Err("当前目录不是有效的 Git 仓库，无法扫描未推送改动".into());
    }
    let Some(base_commit) = resolve_unpushed_base(repo) else {
        return Err("当前仓库尚无有效基线提交，无法构建未推送 Patch".into());
    };
    let stats = git::diff_stat(repo, &base_commit).map_err(|e| e.to_string())?;
    if stats.is_empty() {
        return Ok(UnpushedPatchPreview {
            has_unpushed: false,
            base_commit: Some(base_commit),
            files: Vec::new(),
            total_selected_bytes: 0,
            max_bytes: MAX_PATCH_ATTACHMENT_BYTES,
            blocked_reasons: Vec::new(),
            sha256: None,
            patch_text: None,
        });
    }

    let explicit_set: Option<std::collections::HashSet<String>> = selected_paths.map(|list| {
        list.iter()
            .filter_map(|p| sanitize_safe_rel_path(p))
            .collect()
    });

    let mut files = Vec::with_capacity(stats.len());
    let mut blocked_reasons = Vec::new();
    let mut patch_parts = Vec::new();
    let mut total_selected_bytes = 0usize;

    for f in &stats {
        let Some(safe_path) = sanitize_safe_rel_path(&f.path) else {
            continue;
        };
        let excluded_reason = if is_sensitive_path(&safe_path) {
            Some("敏感凭据/私钥文件（禁止上传）".to_string())
        } else if f.binary {
            Some("二进制文件（禁止上传）".to_string())
        } else if is_generated_or_artifact_path(&safe_path) {
            Some("锁文件或构建生成物（已排除）".to_string())
        } else if is_git_ignored(repo, &safe_path) {
            Some("命中 .gitignore 忽略规则（已排除）".to_string())
        } else {
            None
        };

        let wants_select = match &explicit_set {
            Some(set) => set.contains(&safe_path),
            None => excluded_reason.is_none(),
        };

        if wants_select && let Some(ref reason) = excluded_reason {
            blocked_reasons.push(format!("{safe_path}：{reason}"));
            files.push(UnpushedPatchCandidate {
                path: safe_path,
                status: f.status.clone(),
                additions: f.additions,
                deletions: f.deletions,
                bytes: 0,
                binary: f.binary,
                excluded_reason,
                selected: false,
            });
            continue;
        }

        let mut file_bytes = 0usize;
        if excluded_reason.is_none()
            && let Ok(diff_body) = git::diff_file(repo, &base_commit, &safe_path)
        {
            file_bytes = diff_body.len();
            if wants_select && !diff_body.trim().is_empty() {
                if let Some(secret_kind) = detect_secret_in_text(&diff_body) {
                    blocked_reasons.push(format!("{safe_path}：检测到疑似敏感信息（{secret_kind}），已拒发"));
                } else {
                    total_selected_bytes += file_bytes + 1;
                    patch_parts.push(diff_body);
                }
            }
        }

        files.push(UnpushedPatchCandidate {
            path: safe_path,
            status: f.status.clone(),
            additions: f.additions,
            deletions: f.deletions,
            bytes: file_bytes,
            binary: f.binary,
            excluded_reason,
            selected: wants_select,
        });
    }

    if total_selected_bytes > MAX_PATCH_ATTACHMENT_BYTES {
        blocked_reasons.push(format!(
            "已选未推送 Patch 体积为 {total_selected_bytes} 字节，超过上限 {MAX_PATCH_ATTACHMENT_BYTES} 字节（64 KiB），请精简勾选文件或直接推送分支"
        ));
    }

    let (patch_text, sha256) = if blocked_reasons.is_empty() && !patch_parts.is_empty() {
        let combined = patch_parts.join("\n");
        let digest = hex::encode(Sha256::digest(combined.as_bytes()));
        (Some(combined), Some(digest))
    } else {
        (None, None)
    };

    Ok(UnpushedPatchPreview {
        has_unpushed: true,
        base_commit: Some(base_commit),
        files,
        total_selected_bytes,
        max_bytes: MAX_PATCH_ATTACHMENT_BYTES,
        blocked_reasons,
        sha256,
        patch_text,
    })
}

/// P3：接收端只读校验与预览结果（核基线 + SHA-256，绝不自动应用或送入模型）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VerifiedPatchPreview {
    pub valid_digest: bool,
    pub base_reachable: bool,
    pub base_commit: String,
    pub size_bytes: usize,
    pub files: Vec<String>,
    pub line_count: usize,
    pub warning: Option<String>,
}

pub fn verify_patch_preview(
    repo: Option<&Path>,
    patch_ref: &CapsulePatchRef,
    patch_text: &str,
) -> Result<VerifiedPatchPreview, String> {
    let actual_digest = hex::encode(Sha256::digest(patch_text.as_bytes()));
    if !actual_digest.eq_ignore_ascii_case(&patch_ref.sha256) {
        return Err("Patch 附件 SHA-256 校验失败，内容可能已损坏或被篡改，已拒绝预览".into());
    }
    if patch_text.len() > MAX_PATCH_ATTACHMENT_BYTES {
        return Err("Patch 附件体积超过 64 KiB 上限，已拒绝预览".into());
    }
    if let Some(kind) = detect_secret_in_text(patch_text) {
        return Err(format!("Patch 附件命中安全拦截（{kind}），已拒绝预览"));
    }
    let base_reachable = repo
        .filter(|p| p.is_dir() && git::is_repo(p))
        .is_some_and(|p| {
            git::run(p, &["rev-parse", "--verify", &format!("{}^{{commit}}", patch_ref.base_commit)]).is_ok()
        });
    let mut files = Vec::new();
    for line in patch_text.lines() {
        if let Some(rest) = line.strip_prefix("diff --git a/")
            && let Some((_, b_part)) = rest.split_once(" b/")
            && let Some(safe) = sanitize_safe_rel_path(b_part)
            && !files.contains(&safe)
        {
            files.push(safe);
        }
    }
    if files.is_empty() {
        files.clone_from(&patch_ref.files);
    }
    let warning = if !base_reachable {
        Some(format!(
            "本机暂未找到基线提交 {}，以下仅供只读审阅（不会自动应用，也不送入模型）",
            short_ref(&patch_ref.base_commit, 8)
        ))
    } else {
        None
    };
    Ok(VerifiedPatchPreview {
        valid_digest: true,
        base_reachable,
        base_commit: patch_ref.base_commit.clone(),
        size_bytes: patch_text.len(),
        files,
        line_count: patch_text.lines().count(),
        warning,
    })
}

/// P4：任务所有者按需分页读取本机完整结果全文（避免回写胶囊时复制整份正文）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TaskResultPage {
    pub task_id: String,
    pub turn_id: Option<String>,
    pub start_char: usize,
    pub end_char: usize,
    pub total_chars: usize,
    pub has_more: bool,
    pub next_start_char: Option<usize>,
    pub text: String,
}

pub fn read_task_result_page(
    store: &Store,
    task_id: &str,
    turn_id: Option<&str>,
    start_char: usize,
    max_chars: usize,
) -> Result<TaskResultPage, String> {
    let detail = store.task_detail(task_id).map_err(|e| e.to_string())?;
    let target_item = detail
        .items
        .iter()
        .rev()
        .find(|i| {
            i.kind == ItemKind::AgentMessage
                && turn_id.is_none_or(|tid| i.turn_id == tid)
                && i.payload
                    .get("text")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty())
        })
        .ok_or_else(|| "该任务暂无可读取的完整结果".to_string())?;
    let full = target_item
        .payload
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let chars: Vec<char> = full.chars().collect();
    let total_chars = chars.len();
    let limit = max_chars.clamp(200, 16_000);
    let start = start_char.min(total_chars);
    let end = (start + limit).min(total_chars);
    let slice: String = chars[start..end].iter().collect();
    let has_more = end < total_chars;
    Ok(TaskResultPage {
        task_id: detail.task.id,
        turn_id: Some(target_item.turn_id.clone()),
        start_char: start,
        end_char: end,
        total_chars,
        has_more,
        next_start_char: has_more.then_some(end),
        text: slice,
    })
}

fn short_ref(rev: &str, len: usize) -> String {
    rev.trim().chars().take(len).collect()
}

/// 判断恢复现场时是否可省略内联 Diff 摘要（v2 默认不预塞内联 Diff；旧版 v1 精确命中且干净时同样省略）。
pub fn should_omit_inline_diff(ctx: Option<&CapsuleContext>, plan: Option<&RestorePlan>) -> bool {
    if ctx.is_some_and(|c| c.version >= CAPSULE_CONTEXT_VERSION && !c.code_pointers.is_empty()) {
        return true;
    }
    plan.is_some_and(|p| p.exact_commit)
        && ctx.and_then(|c| c.git.as_ref()).is_some_and(|g| !g.dirty)
}

/// 生成供接收方一键派活的瘦身结构化续接提示词。
///
/// 瘦身策略：
/// - 仅预塞短结论、目标环境与代码指针（仓/分支/提交/≤20 关键文件）；
/// - 绝不预塞提交历史串、完整任务结果全文或未推送 Patch 正文；
/// - 引导 Agent 按需分页调用 `read_incremental_diff`（或本地只读 `git diff`）取证。
pub fn build_restore_prompt(
    capsule_no: i64,
    title: &str,
    body: &str,
    from_name: &str,
    ctx: Option<&CapsuleContext>,
    plan: Option<&RestorePlan>,
) -> String {
    let projected = ctx.map(|c| c.project_for_read(false));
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
        if p.deviated {
            let target = format_target_desc(p.target_branch.as_deref(), p.target_commit.as_deref());
            let actual = p
                .matched_ref
                .as_deref()
                .or(p.matched_commit.as_deref())
                .unwrap_or("当前版本");
            out.push_str(&format!(
                "- ⚠ 基准偏离提醒：当前工作区并非胶囊记录的原始提交（目标 `{target}`，实际基于 `{actual}`）。动手修改前请先核对相关文件与行号是否一致。\n"
            ));
        }
    }

    let omit_inline_diff = should_omit_inline_diff(ctx, plan);

    if let Some(c) = projected.as_ref() {
        if let Some(concl) = &c.conclusion {
            out.push_str("\n## 结论与目标\n");
            if !concl.summary.is_empty() {
                out.push_str(&format!("- 结论：{}\n", concl.summary));
            }
            if let Some(imp) = &concl.impact {
                out.push_str(&format!("- 影响：{imp}\n"));
            }
            if let Some(next) = &concl.next_step {
                out.push_str(&format!("- 下一步：{next}\n"));
            }
            if let Some(vs) = &concl.verification_status {
                out.push_str(&format!("- 验证状态：{vs}\n"));
            }
            if !concl.acceptance.is_empty() {
                out.push_str("\n### 验收要点\n");
                for ac in &concl.acceptance {
                    out.push_str(&format!("- {ac}\n"));
                }
            }
        }

        if !c.env_evidences.is_empty() {
            out.push_str("\n## 环境证据\n");
            for ev in &c.env_evidences {
                let ver = ev
                    .deployed_version
                    .as_deref()
                    .or(ev.deployed_commit.as_deref().map(|h| &h[..h.len().min(8)]))
                    .unwrap_or("未知");
                out.push_str(&format!(
                    "- 目标环境：{} · provider={} · 部署={} · 状态={}\n",
                    ev.environment, ev.provider, ver, ev.evidence_status
                ));
            }
            if c.env_evidences.len() > 1 {
                let cmp = compare_env_evidences(&c.env_evidences);
                out.push_str(&format!("- 跨环境对照：{}\n", cmp.summary));
            }
        } else if let Some(env) = &c.environment {
            out.push_str(&format!("\n## 目标环境\n- 目标环境：{env}（部署证据待核验）\n"));
        }

        if !c.code_pointers.is_empty() {
            out.push_str("\n## 代码指针\n");
            for cp in &c.code_pointers {
                let mut parts = Vec::new();
                if !cp.repo_id.is_empty() {
                    parts.push(cp.repo_id.clone());
                }
                if let Some(b) = &cp.branch {
                    parts.push(format!("分支 `{b}`"));
                }
                if !cp.commit.is_empty() {
                    parts.push(format!("提交 `{}`", short_ref(&cp.commit, 12)));
                }
                if let Some(bc) = &cp.base_commit
                    && bc != &cp.commit
                {
                    parts.push(format!("Diff 基线 `{}`", short_ref(bc, 12)));
                }
                if cp.pushed == Some(false) {
                    parts.push("仅本机未推送".into());
                }
                out.push_str(&format!("- {}\n", parts.join(" · ")));
                if !cp.files.is_empty() {
                    out.push_str(&format!("\n### 改动文件清单（共 {} 个文件）\n", cp.total_files));
                    for f in &cp.files {
                        let st = f.status.as_deref().unwrap_or("M");
                        out.push_str(&format!("- `[{st}]` `{}`\n", f.path));
                    }
                    if cp.files_truncated || cp.total_files > cp.files.len() {
                        let extra = cp.total_files.saturating_sub(cp.files.len());
                        out.push_str(&format!("- …其余 {extra} 个文件已省略\n"));
                    }
                }
            }
            let head_hint = c
                .code_pointers
                .first()
                .map(|p| p.commit.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| plan.and_then(|p| p.matched_commit.as_deref()))
                .map(|h| short_ref(h, 12));
            let base_hint = c
                .code_pointers
                .first()
                .and_then(|p| p.base_commit.as_deref())
                .filter(|b| Some(*b) != c.code_pointers.first().map(|p| p.commit.as_str()))
                .map(|b| short_ref(b, 12));
            if omit_inline_diff {
                let head_disp = head_hint.as_deref().unwrap_or("HEAD");
                if let Some(ref b) = base_hint {
                    out.push_str(&format!(
                        "- 如需查看具体改动，请按需调用 `read_incremental_diff(base_ref=\"{b}\", head_ref=\"{head_disp}\", path=\"<文件路径>\")`（限大小分页），或执行 `git diff {b}..{head_disp} -- <文件路径>`。\n"
                    ));
                } else {
                    out.push_str(&format!(
                        "- 如需查看提交差异，请按需调用 `read_incremental_diff(head_ref=\"{head_disp}\", path=\"<文件路径>\")`，或执行 `git show --stat {head_disp}`。\n"
                    ));
                }
            }
        }

        // 若存在未推送 Patch 附件，仅提示元数据指针，严禁将 patch 正文送入模型
        if let Some(patch) = &c.patch_attachment {
            out.push_str(&format!(
                "\n## 未推送改动提示\n- 发件端附带加密临时 Patch 附件（ID `{}`，基线 `{}`，{} 个文件，{} 字节），仅供人工在工作台只读预览，未自动应用亦未注入模型。\n",
                patch.attachment_id,
                short_ref(&patch.base_commit, 8),
                patch.file_count,
                patch.size_bytes
            ));
        }

        // 兼容旧版 v1 尚未命中精确提交时的降级 Diff 摘要（仅当老记录自带 diff.summary 且未省略）
        if !omit_inline_diff
            && let Some(raw_ctx) = ctx
            && let Some(d) = &raw_ctx.diff
            && !d.summary.is_empty()
        {
            let summary_len = d.summary.chars().count();
            let snippet: String = d.summary.chars().take(PROMPT_DIFF_SUMMARY_CHARS).collect();
            out.push_str("\n### Diff 摘要\n```diff\n");
            out.push_str(&snippet);
            if summary_len > PROMPT_DIFF_SUMMARY_CHARS || d.truncated {
                out.push_str("\n…（更多差异已省略）");
            }
            out.push_str("\n```\n");
        }
    }

    out.push_str("\n请先核对当前工作区代码与上述交接指针，按需只读查看相关文件后继续推进并完成目标。");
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
    fn collects_slim_v2_pointers_without_history_or_inline_diff_and_skips_sensitive() {
        let repo = init_repo();
        let p = repo.path();
        let base = git::head_commit(p).unwrap();

        std::fs::write(p.join("app.rs"), "fn main() { println!(\"hi\"); }\n").unwrap();
        git::run(p, &["add", "app.rs"]).unwrap();
        git::run(p, &["commit", "-qm", "feat: print hi"]).unwrap();

        // 未提交的业务文件 + 敏感文件（v2 默认不采 diff 正文、不采提交历史，且跳过敏感文件）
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
        let (g, d) = collect_git_and_diff(p, Some(&base), None);
        ctx.git = g;
        ctx.diff = d;
        ctx.code_pointers.clear();
        let _ = ctx.normalize_for_v2_write();

        assert_eq!(ctx.version, CAPSULE_CONTEXT_VERSION);
        assert_eq!(ctx.project.as_ref().unwrap().remote_url.as_deref(), Some("https://example.org/org/demo.git"));
        let g = ctx.git.as_ref().unwrap();
        assert_eq!(g.branch.as_deref(), Some("main"));
        assert!(g.dirty);
        assert!(g.recent_commits.is_empty(), "v2 不应默认附带提交历史串");

        let d = ctx.diff.as_ref().unwrap();
        assert!(d.total_files >= 4);
        assert!(d.summary.is_empty(), "v2 不应默认附带内联 Diff 正文");
        assert!(!d.has_summary);
        assert!(d.skipped_sensitive.iter().any(|s| s == ".env"));
        assert!(d.skipped_sensitive.iter().any(|s| s == "cert.pem"));

        assert_eq!(ctx.code_pointers.len(), 1);
        let cp = &ctx.code_pointers[0];
        assert!(cp.files.iter().any(|f| f.path == "app.rs"));
        assert!(cp.files.iter().any(|f| f.path == "helper.rs"));
        assert!(!cp.files.iter().any(|f| f.path == ".env" || f.path == "cert.pem"));
        assert!(ctx.ops_summary.is_some());
    }

    #[test]
    fn prepare_restore_enforces_exact_sha_detects_branch_drift_and_repo_mismatch() {
        let repo = init_repo();
        let p = repo.path();
        git::run(p, &["remote", "add", "origin", "https://example.org/org/demo.git"]).unwrap();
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
        assert!(plan.reachable);
        assert!(!plan.branch_drifted);
        assert_eq!(plan.matched_commit.as_deref(), Some(feat_head.as_str()));

        // 基于 matched_ref 创建隔离 worktree，不干扰接收方主检出
        let wt = p.join(".wt-restore");
        let base = git::add_worktree_from(p, &wt, "devpulse/restore1", plan.matched_ref.as_deref()).unwrap();
        assert_eq!(base, feat_head);
        assert!(std::fs::read_to_string(wt.join("app.rs")).unwrap().contains("capsule"));
        assert_eq!(std::fs::read_to_string(p.join("local-wip.txt")).unwrap(), "do not touch\n");
        assert_eq!(git::current_branch(p).as_deref(), Some("main"));

        // 分支漂移（分支 feat/capsule 存在但目标 SHA 不存在）：严禁静默替换分支头
        let drifted = prepare_restore(p, Some("feat/capsule"), Some("deadbeefdeadbeefdeadbeefdeadbeefdeadbeef"), false);
        assert!(drifted.matched_ref.is_none());
        assert!(!drifted.exact_commit);
        assert!(!drifted.reachable);
        assert!(drifted.branch_drifted);
        assert!(drifted.note.contains("分支漂移") || drifted.note.contains("静默替换"), "{}", drifted.note);

        // 同名异仓远端校验拦截
        let mismatch = prepare_restore_strict(
            p,
            Some("https://example.org/other-org/demo.git"),
            Some("feat/capsule"),
            Some(&feat_head),
            None,
            false,
        );
        assert!(mismatch.repo_mismatch);
        assert!(mismatch.matched_ref.is_none());
        assert!(!mismatch.reachable);

        let prompt = build_restore_prompt(7, "继续修胶囊", "请补完单测", "Alice", None, Some(&plan));
        assert!(prompt.contains("#H-7"));
        assert!(prompt.contains("请补完单测"));
        assert!(prompt.contains("Alice"));
    }

    #[test]
    fn seed_from_task_produces_slim_v2_context_and_paginated_full_result() {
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
                source: None,
                engine: None,
            })
            .unwrap();
        let sid = detail.sessions[0].id.clone();
        store.set_session_workspace(&sid, &p.to_string_lossy(), Some("main"), Some(&base)).unwrap();
        let t1 = store.start_turn(&sid, TurnIntent::Start, "目标环境：test\n请实现胶囊结构化现场").unwrap();
        let full_result = format!(
            "已完成后端接口，待补前端卡片。\n```diff\n+smuggled_patch_line\n```\n{}",
            "详细排查过程与测试输出。".repeat(80)
        );
        store
            .append_item(&t1.id, ItemKind::AgentMessage, None, &serde_json::json!({"text": full_result}))
            .unwrap();

        let seed = seed_from_task(&store, &detail.task.id).unwrap();
        let ctx = collect_task_context(seed);
        assert_eq!(ctx.version, CAPSULE_CONTEXT_VERSION);
        assert_eq!(ctx.project.as_ref().unwrap().name, "devpulse");
        assert_eq!(ctx.project.as_ref().unwrap().remote_url.as_deref(), Some("https://example.org/org/devpulse.git"));
        assert_eq!(ctx.environment.as_deref(), Some("test"));
        assert_eq!(ctx.code_pointers.len(), 1);
        assert!(ctx.diff.as_ref().is_none_or(|d| d.summary.is_empty()));
        assert!(ctx.result_ref.as_ref().unwrap().has_full_result);
        assert_eq!(ctx.result_ref.as_ref().unwrap().run_id, detail.task.id);
        assert!(!ctx.result_ref.as_ref().unwrap().summary.contains("smuggled_patch_line"));
        assert!(ctx.result_ref.as_ref().unwrap().summary.chars().count() <= MAX_CONCLUSION_CHARS + 2);

        // 任务所有者按需分页读取完整结果原文
        let page1 = read_task_result_page(&store, &detail.task.id, None, 0, 300).unwrap();
        assert!(page1.has_more);
        assert_eq!(page1.total_chars, full_result.chars().count());
        assert!(page1.text.contains("已完成后端接口"));
        let page2 = read_task_result_page(&store, &detail.task.id, None, page1.next_start_char.unwrap(), 300).unwrap();
        assert!(!page2.text.is_empty());
    }

    #[test]
    fn restore_prompt_uses_v2_pointers_and_legacy_v1_fallback() {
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
            ..Default::default()
        };
        let _ = ctx.normalize_for_v2_write();

        let plan = prepare_restore_with_context(p, Some(&ctx), false);
        assert!(plan.exact_commit);
        assert!(should_omit_inline_diff(Some(&ctx), Some(&plan)));

        let prompt = build_restore_prompt(12, "验证 TS-06", "请审阅改动", "Alice", Some(&ctx), Some(&plan));
        assert!(prompt.contains("改动文件清单"), "{prompt}");
        assert!(prompt.contains("`app.rs`"), "{prompt}");
        assert!(prompt.contains("`extra.rs`"), "{prompt}");
        assert!(prompt.contains("Diff 基线"), "{prompt}");
        assert!(!prompt.contains("### Diff 摘要"), "{prompt}");
        assert!(!prompt.contains("```diff"), "{prompt}");
        assert!(!prompt.contains("unique_diff_marker_ts06"), "{prompt}");
        assert!(prompt.contains("read_incremental_diff("), "{prompt}");
        assert!(prompt.contains(&base[..12]), "{prompt}");
        assert!(prompt.contains(&feat_head[..12]), "{prompt}");

        // 旧版 v1 含内联 diff.summary 且未命中精确提交时，保留兼容降级视图
        let legacy_v1 = CapsuleContext {
            version: CAPSULE_CONTEXT_V1,
            project: None,
            git: Some(CapsuleGit {
                branch: Some("feat/unpushed".into()),
                head_commit: Some("0000000000000000000000000000000000000000".into()),
                dirty: true,
                ..Default::default()
            }),
            diff: Some(CapsuleDiff {
                total_files: 1,
                additions: 1,
                deletions: 0,
                summary: "+legacy_v1_marker".into(),
                has_summary: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let miss_plan = prepare_restore(p, Some("feat/unpushed"), Some("0000000000000000000000000000000000000000"), false);
        assert!(!should_omit_inline_diff(Some(&legacy_v1), Some(&miss_plan)));
        let legacy_prompt = build_restore_prompt(13, "旧版胶囊", "", "Bob", Some(&legacy_v1), Some(&miss_plan));
        assert!(legacy_prompt.contains("legacy_v1_marker"), "{legacy_prompt}");
    }

    #[test]
    fn unpushed_patch_excludes_pushed_commits_rejects_secrets_and_verifies_receiver() {
        // 搭建 bare 远端 + 本地克隆，验证混合（已推送 + 未推送）仅含未推送部分
        let bare = TempDir::new();
        git::run(bare.path(), &["init", "--bare", "-q", "-b", "main"]).unwrap();

        let repo = init_repo();
        let p = repo.path();
        git::run(p, &["remote", "add", "origin", &bare.path().to_string_lossy()]).unwrap();
        git::run(p, &["push", "-q", "-u", "origin", "main"]).unwrap();

        // 已推送提交（绝不应进入未推送 patch）
        std::fs::write(p.join("pushed.rs"), "pub fn already_pushed_marker() {}\n").unwrap();
        git::commit_all(p, "feat: pushed work").unwrap();
        git::run(p, &["push", "-q", "origin", "main"]).unwrap();
        let pushed_sha = git::head_commit(p).unwrap();

        // 未推送提交 + 工作区改动 + 敏感文件 + 锁文件
        std::fs::write(p.join("unpushed.rs"), "pub fn only_unpushed_marker() -> i32 { 7 }\n").unwrap();
        git::commit_all(p, "feat: local unpushed").unwrap();
        std::fs::write(p.join(".env"), "API_KEY=ghp_1234567890abcdef1234\n").unwrap();
        std::fs::write(p.join("Cargo.lock"), "# lockfile\n").unwrap();

        let preview = prepare_unpushed_patch(p, Some(&["unpushed.rs".into()])).unwrap();
        assert!(preview.has_unpushed);
        assert_eq!(preview.base_commit.as_deref(), Some(pushed_sha.as_str()));
        assert!(preview.blocked_reasons.is_empty(), "{:?}", preview.blocked_reasons);
        let patch = preview.patch_text.as_deref().unwrap();
        assert!(patch.contains("only_unpushed_marker"));
        assert!(!patch.contains("already_pushed_marker"), "已推送提交绝不能混入 patch");
        assert!(!patch.contains("ghp_1234567890abcdef1234"));

        // 接收端校验 SHA-256 与基线可达性
        let pref = CapsulePatchRef {
            attachment_id: "att-1".into(),
            base_commit: pushed_sha.clone(),
            file_count: 1,
            files: vec!["unpushed.rs".into()],
            size_bytes: patch.len(),
            sha256: preview.sha256.clone().unwrap(),
            expires_at: devpulse_core::ids::now_ms() + 3600_000,
        };
        let verified = verify_patch_preview(Some(p), &pref, patch).unwrap();
        assert!(verified.valid_digest);
        assert!(verified.base_reachable);
        assert_eq!(verified.files, vec!["unpushed.rs".to_string()]);
        // 篡改内容 SHA 校验失败
        assert!(verify_patch_preview(Some(p), &pref, "tampered").is_err());

        // 代码中硬编码密钥 -> 扫描失败拒发
        std::fs::write(p.join("leak.rs"), "const TOKEN: &str = \"ghp_1234567890abcdef1234\";\n").unwrap();
        let leaked = prepare_unpushed_patch(p, Some(&["leak.rs".into()])).unwrap();
        assert!(!leaked.blocked_reasons.is_empty());
        assert!(leaked.patch_text.is_none());
    }

    #[test]
    fn cross_env_comparison_handles_diff_same_missing_and_mock() {
        let same = compare_env_evidences(&[
            CapsuleEnvEvidence {
                environment: "test".into(),
                provider: "pds".into(),
                deployed_commit: Some("abcdef1234567890".into()),
                evidence_status: "verified".into(),
                ..Default::default()
            },
            CapsuleEnvEvidence {
                environment: "prod".into(),
                provider: "pds".into(),
                deployed_commit: Some("abcdef1234567890".into()),
                evidence_status: "verified".into(),
                ..Default::default()
            },
        ]);
        assert_eq!(same.status, "same_commit");
        assert!(same.summary.contains("配置"));

        let diff = compare_env_evidences(&[
            CapsuleEnvEvidence {
                environment: "test".into(),
                provider: "local".into(),
                deployed_commit: Some("1111111111111111".into()),
                evidence_status: "verified".into(),
                ..Default::default()
            },
            CapsuleEnvEvidence {
                environment: "prod".into(),
                provider: "local".into(),
                deployed_commit: Some("2222222222222222".into()),
                evidence_status: "verified".into(),
                ..Default::default()
            },
        ]);
        assert_eq!(diff.status, "different_commit");
        assert!(diff.can_local_diff);

        let missing = compare_env_evidences(&[CapsuleEnvEvidence {
            environment: "test".into(),
            provider: "local".into(),
            deployed_commit: Some("1111111111111111".into()),
            evidence_status: "verified".into(),
            ..Default::default()
        }]);
        assert_eq!(missing.status, "incomplete");

        let mock = compare_env_evidences(&[CapsuleEnvEvidence {
            environment: "test".into(),
            provider: "mock".into(),
            evidence_status: "mock".into(),
            ..Default::default()
        }]);
        assert_eq!(mock.status, "mock_present");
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

    #[test]
    fn cross_device_baseline_preflight_fetches_blocks_missing_and_marks_explicit_deviation() {
        let bare = TempDir::new();
        git::run(bare.path(), &["init", "--bare", "-q", "-b", "main"]).unwrap();

        // 设备 A（发起方）：推 main，再建 feat/a 提交推送，再在本地多做一个未推送提交
        let dev_a = init_repo();
        let pa = dev_a.path();
        git::run(pa, &["remote", "add", "origin", &bare.path().to_string_lossy()]).unwrap();
        git::run(pa, &["push", "-q", "-u", "origin", "main"]).unwrap();

        // 设备 B（接收方）：克隆同一远端（仅含初始 main）
        let dev_b = TempDir::new();
        let pb = dev_b.path().join("repo");
        git::run(dev_b.path(), &["clone", "-q", &bare.path().to_string_lossy(), "repo"]).unwrap();
        let local_b_head = git::head_commit(&pb).unwrap();

        // 设备 A 推送一个新分支提交
        git::create_branch(pa, "feat/cross", None).unwrap();
        git::checkout(pa, "feat/cross").unwrap();
        std::fs::write(pa.join("pushed.txt"), "from device A\n").unwrap();
        git::commit_all(pa, "feat: pushed on device A").unwrap();
        let pushed_sha = git::head_commit(pa).unwrap();
        git::run(pa, &["push", "-q", "-u", "origin", "feat/cross"]).unwrap();

        // 1) 未 fetch 时设备 B 缺失该提交 -> 必须拦截（requires_confirmation = true），绝不静默用错基准
        let no_fetch = prepare_restore(&pb, Some("feat/cross"), Some(&pushed_sha), false);
        assert_eq!(no_fetch.baseline_status, "commit_missing");
        assert!(no_fetch.requires_confirmation);
        assert!(no_fetch.matched_ref.is_none());
        assert_eq!(no_fetch.local_head.as_deref(), Some(local_b_head.as_str()));

        // 2) 开启自动 fetch 后，设备 B 自动拉到该提交并精确命中
        let fetched = prepare_restore(&pb, Some("feat/cross"), Some(&pushed_sha), true);
        assert_eq!(fetched.baseline_status, "exact");
        assert!(fetched.fetched);
        assert!(fetched.exact_commit);
        assert!(!fetched.requires_confirmation);
        assert_eq!(fetched.matched_commit.as_deref(), Some(pushed_sha.as_str()));

        // 3) 设备 A 在本地再做一个未推送提交并生成胶囊 -> 采集结果标 pushed = Some(false)
        std::fs::write(pa.join("local_only.txt"), "unpushed\n").unwrap();
        git::commit_all(pa, "wip: unpushed commit").unwrap();
        let unpushed_sha = git::head_commit(pa).unwrap();
        let ctx_a = collect_project_context(ProjectCollectSeed {
            project: CapsuleProject {
                name: "cross".into(),
                remote_url: Some(bare.path().to_string_lossy().into_owned()),
            },
            root: Some(pa.to_path_buf()),
        });
        assert_eq!(ctx_a.code_pointers[0].pushed, Some(false));

        // 设备 B 尝试恢复该未推送提交（即便自动 fetch）：分支 feat/cross 停在 pushed_sha，属于 branch_drifted，严禁静默替换
        let mut missing_plan = prepare_restore_with_context(&pb, Some(&ctx_a), true);
        assert_eq!(missing_plan.baseline_status, "branch_drifted");
        assert!(missing_plan.requires_confirmation);
        assert!(missing_plan.matched_ref.is_none());
        assert_eq!(missing_plan.target_pushed, Some(false));
        assert_eq!(missing_plan.remote_branch_ref.as_deref(), Some("origin/feat/cross"));
        assert_eq!(missing_plan.remote_branch_commit.as_deref(), Some(pushed_sha.as_str()));

        // 4) 用户显式选择「拉远端分支继续」-> 明确标注基准偏离
        let mut remote_plan = missing_plan.clone();
        apply_restore_baseline_choice(&mut remote_plan, RestoreBaselineChoice::RemoteBranch).unwrap();
        assert!(remote_plan.deviated);
        assert!(!remote_plan.requires_confirmation);
        assert_eq!(remote_plan.matched_ref.as_deref(), Some("origin/feat/cross"));
        let remote_prompt = build_restore_prompt(18, "跨设备恢复", "", "Alice", Some(&ctx_a), Some(&remote_plan));
        assert!(remote_prompt.contains("基准偏离"));

        // 5) 用户显式选择「改用当前版本继续」-> 明确标注基准偏离并使用本机 HEAD
        apply_restore_baseline_choice(&mut missing_plan, RestoreBaselineChoice::CurrentHead).unwrap();
        assert!(missing_plan.deviated);
        assert!(!missing_plan.requires_confirmation);
        assert_eq!(missing_plan.matched_ref.as_deref(), Some(local_b_head.as_str()));
        let local_prompt = build_restore_prompt(19, "跨设备恢复", "", "Alice", Some(&ctx_a), Some(&missing_plan));
        assert!(local_prompt.contains("基准偏离"));
        assert!(local_prompt.contains(&unpushed_sha[..8]));

        // 6) 纯分支（无 SHA）在设备 B 缺失时也必须拦截，不得静默落回 main
        let missing_branch = prepare_restore(&pb, Some("feat/never-pushed-branch"), None, false);
        assert_eq!(missing_branch.baseline_status, "branch_missing");
        assert!(missing_branch.requires_confirmation);
        assert!(missing_branch.matched_ref.is_none());
    }
}
