//! 会话自动归档与工作区安全释放 / 恢复：
//! - 完成/闲置达到设定天数（默认 7 天，可配置 1..=365 天）且工作区干净的本地会话自动归档并释放隔离 worktree；
//! - 始终保留会话 Git 分支，取消归档或继续派活时自动从原分支重建 worktree；
//! - 有未提交改动（含未跟踪文件、合并/变基进行中）、运行中（含等待审批/排队）、已置顶或处于游离 HEAD 的会话永不自动归档；
//! - 归档前列表（`auto_archive_preview`）只读评估并展示待归档、即将到期与受保护会话，真正执行前在 `workspace_gate` 写锁下二次核验。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use devpulse_core::ids;
use devpulse_core::model::*;
use serde::{Deserialize, Serialize};

use crate::engine::{Engine, EngineError, EngineEvent, Result};
use crate::{git, storage};

pub const DEFAULT_AUTO_ARCHIVE_DAYS: u32 = 7;
pub const MIN_AUTO_ARCHIVE_DAYS: u32 = 1;
pub const MAX_AUTO_ARCHIVE_DAYS: u32 = 365;
const MS_PER_DAY: i64 = 86_400_000;

pub const DEFAULT_WORKTREE_QUOTA_MB: u64 = 10 * 1024;
pub const MIN_WORKTREE_QUOTA_MB: u64 = 256;
pub const MAX_WORKTREE_QUOTA_MB: u64 = 1024 * 1024;
pub const DEFAULT_WORKTREE_MAX_COUNT: u32 = 20;
pub const MAX_WORKTREE_MAX_COUNT: u32 = 500;
pub const DEFAULT_WORKTREE_AUTO_CLEAN_LIMIT: u32 = 10;
pub const MIN_WORKTREE_AUTO_CLEAN_LIMIT: u32 = 1;
pub const MAX_WORKTREE_AUTO_CLEAN_LIMIT: u32 = 100;
const BYTES_PER_MB: u64 = 1024 * 1024;

pub fn clamp_auto_archive_days(days: u32) -> u32 {
    if days == 0 {
        DEFAULT_AUTO_ARCHIVE_DAYS
    } else {
        days.clamp(MIN_AUTO_ARCHIVE_DAYS, MAX_AUTO_ARCHIVE_DAYS)
    }
}

pub fn clamp_worktree_quota_mb(mb: u64) -> u64 {
    if mb == 0 {
        0
    } else {
        mb.clamp(MIN_WORKTREE_QUOTA_MB, MAX_WORKTREE_QUOTA_MB)
    }
}

pub fn clamp_worktree_max_count(count: u32) -> u32 {
    count.min(MAX_WORKTREE_MAX_COUNT)
}

pub fn clamp_worktree_auto_clean_limit(limit: u32) -> u32 {
    if limit == 0 {
        DEFAULT_WORKTREE_AUTO_CLEAN_LIMIT
    } else {
        limit.clamp(MIN_WORKTREE_AUTO_CLEAN_LIMIT, MAX_WORKTREE_AUTO_CLEAN_LIMIT)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeQuotaEntry {
    pub task_id: Option<String>,
    pub title: String,
    pub project_name: Option<String>,
    pub path: String,
    pub branch: Option<String>,
    pub bytes: u64,
    pub files: usize,
    pub last_activity_at: i64,
    pub archived: bool,
    pub orphan: bool,
    pub reclaimable: bool,
    pub protected_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeQuotaStatus {
    pub quota_mb: u64,
    pub quota_bytes: u64,
    pub used_bytes: u64,
    pub worktree_count: usize,
    pub max_count: u32,
    pub auto_clean_enabled: bool,
    pub auto_clean_limit: u32,
    pub over_quota: bool,
    pub over_count: bool,
    pub reclaimable_bytes: u64,
    pub reclaimable_count: usize,
    pub entries: Vec<WorktreeQuotaEntry>,
    pub checked_at: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorktreeQuotaCleanReport {
    pub cleaned_count: usize,
    pub freed_bytes: u64,
    pub cleaned_task_ids: Vec<String>,
    pub cleaned_paths: Vec<String>,
    pub skipped: Vec<String>,
    pub errors: Vec<String>,
    pub before_bytes: u64,
    pub after_bytes: u64,
    pub hit_clean_limit: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AutoArchiveStatus {
    /// 已满期且工作区干净，等待自动归档（或手动触发立即归档）。
    Ready,
    /// 未满期且工作区干净，满期后若保持干净将被自动归档。
    Upcoming,
    /// 受保护（置顶 / 运行中 / 有未提交改动 / 游离 HEAD / 异常状态），永不自动归档。
    Protected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoArchiveCandidate {
    pub task_id: String,
    pub space_id: String,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub title: String,
    pub task_status: TaskStatus,
    pub workspace_mode: WorkspaceMode,
    pub branch: Option<String>,
    pub worktree_exists: bool,
    pub pinned: bool,
    pub last_activity_at: i64,
    pub idle_ms: i64,
    pub remaining_ms: i64,
    pub status: AutoArchiveStatus,
    pub reason_code: Option<String>,
    pub reason: String,
    pub dirty_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AutoArchivePreview {
    pub enabled: bool,
    pub days: u32,
    pub checked_at: i64,
    pub ready: Vec<AutoArchiveCandidate>,
    pub upcoming: Vec<AutoArchiveCandidate>,
    pub protected: Vec<AutoArchiveCandidate>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AutoArchiveReport {
    pub archived_count: usize,
    pub released_worktrees: usize,
    pub archived_task_ids: Vec<String>,
    pub skipped: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveTaskResult {
    pub task: Task,
    pub worktree_released: bool,
    pub worktree_restored: bool,
    pub note: Option<String>,
}

const OPEN_RACE_REASON: &str = "所在赛马尚未选出胜者，暂不自动清理";
const OPEN_RELAY_REASON: &str = "接力还没有结束，暂不自动清理";
const OPEN_ACCEPTANCE_REASON: &str = "核验还没有闭环，暂不自动清理";

struct TaskSnapshot {
    task: Task,
    project_name: Option<String>,
    project_root: Option<PathBuf>,
    session: Session,
    db_busy: bool,
    rt_busy: bool,
    /// 所在赛马尚未选出胜者
    in_open_race: bool,
    /// 接力还没有结束
    in_open_relay: bool,
    in_open_acceptance: bool,
}

enum WorkspaceCheck {
    Clean {
        worktree_exists: bool,
        actual_branch: Option<String>,
    },
    Protected {
        code: &'static str,
        reason: String,
        dirty_count: usize,
        worktree_exists: bool,
    },
}

fn same_path(a: &Path, b: &Path) -> bool {
    let ca = std::fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let cb = std::fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

fn format_duration_zh(ms: i64) -> String {
    let mins = (ms.max(0) / 60_000).max(1);
    if mins < 60 {
        return format!("{mins} 分钟");
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("{hours} 小时");
    }
    let days = hours / 24;
    let rem_hours = hours % 24;
    if days < 7 && rem_hours > 0 {
        format!("{days} 天 {rem_hours} 小时")
    } else {
        format!("{days} 天")
    }
}

fn check_workspace_safety(session: &Session, project_root: Option<&Path>) -> WorkspaceCheck {
    let cwd = session.cwd.as_deref().map(PathBuf::from);
    match session.workspace_mode {
        WorkspaceMode::RemoteBot => WorkspaceCheck::Clean { worktree_exists:false, actual_branch:None },
        WorkspaceMode::Worktree => {
            let Some(cwd) = cwd else {
                return WorkspaceCheck::Clean {
                    worktree_exists: false,
                    actual_branch: session.branch.clone(),
                };
            };
            if !cwd.exists() {
                return WorkspaceCheck::Clean {
                    worktree_exists: false,
                    actual_branch: session.branch.clone(),
                };
            }
            let Some(root) = project_root.filter(|p| p.is_dir()) else {
                return WorkspaceCheck::Protected {
                    code: "repo_missing",
                    reason: "项目主仓库目录不存在，已保留工作区且不自动归档".into(),
                    dirty_count: 0,
                    worktree_exists: true,
                };
            };
            if same_path(&cwd, root) || !cwd.join(".git").is_file() {
                return WorkspaceCheck::Protected {
                    code: "check_failed",
                    reason: "工作区不是独立 Git worktree，已跳过自动归档".into(),
                    dirty_count: 0,
                    worktree_exists: true,
                };
            }
            match git::inspect_worktree(&cwd) {
                Ok(ws) => {
                    if !ws.clean {
                        let reason = if ws.in_progress_op {
                            "存在进行中的合并或变基操作，永不自动归档".into()
                        } else {
                            format!("存在 {} 处未提交改动，永不自动归档", ws.dirty_count)
                        };
                        return WorkspaceCheck::Protected {
                            code: "dirty",
                            reason,
                            dirty_count: ws.dirty_count,
                            worktree_exists: true,
                        };
                    }
                    if ws.branch.is_none() {
                        return WorkspaceCheck::Protected {
                            code: "detached_head",
                            reason: "工作区处于游离 HEAD（无分支保护），永不自动归档".into(),
                            dirty_count: 0,
                            worktree_exists: true,
                        };
                    }
                    WorkspaceCheck::Clean {
                        worktree_exists: true,
                        actual_branch: ws.branch,
                    }
                }
                Err(_) => WorkspaceCheck::Protected {
                    code: "check_failed",
                    reason: "无法确认工作区是否干净，已跳过自动归档".into(),
                    dirty_count: 0,
                    worktree_exists: true,
                },
            }
        }
        WorkspaceMode::InPlace | WorkspaceMode::ScratchDir => {
            if let Some(cwd) = cwd.filter(|p| p.is_dir() && git::is_repo(p)) {
                match git::inspect_worktree(&cwd) {
                    Ok(ws) if !ws.clean => {
                        let reason = if ws.in_progress_op {
                            "工作区存在进行中的合并或变基操作，永不自动归档".into()
                        } else {
                            format!("工作区存在 {} 处未提交改动，永不自动归档", ws.dirty_count)
                        };
                        return WorkspaceCheck::Protected {
                            code: "dirty",
                            reason,
                            dirty_count: ws.dirty_count,
                            worktree_exists: false,
                        };
                    }
                    Err(_) => {
                        return WorkspaceCheck::Protected {
                            code: "check_failed",
                            reason: "无法确认工作区是否干净，已跳过自动归档".into(),
                            dirty_count: 0,
                            worktree_exists: false,
                        };
                    }
                    Ok(_) => {}
                }
            }
            WorkspaceCheck::Clean {
                worktree_exists: false,
                actual_branch: session.branch.clone(),
            }
        }
        WorkspaceMode::EmptyDir => WorkspaceCheck::Clean {
            worktree_exists: false,
            actual_branch: session.branch.clone(),
        },
    }
}

fn evaluate_snapshot(snap: TaskSnapshot, threshold_ms: i64, now: i64) -> AutoArchiveCandidate {
    let idle_ms = (now - snap.task.last_activity_at).max(0);
    let remaining_ms = (threshold_ms - idle_ms).max(0);
    let worktree_exists_raw = snap.session.workspace_mode == WorkspaceMode::Worktree
        && snap.session.cwd.as_deref().is_some_and(|p| Path::new(p).exists());

    if snap.task.pinned {
        return AutoArchiveCandidate {
            task_id: snap.task.id,
            space_id: snap.task.space_id,
            project_id: snap.task.project_id,
            project_name: snap.project_name,
            title: snap.task.title,
            task_status: snap.task.status,
            workspace_mode: snap.session.workspace_mode,
            branch: snap.session.branch,
            worktree_exists: worktree_exists_raw,
            pinned: true,
            last_activity_at: snap.task.last_activity_at,
            idle_ms,
            remaining_ms,
            status: AutoArchiveStatus::Protected,
            reason_code: Some("pinned".into()),
            reason: "已置顶，永不自动归档".into(),
            dirty_count: 0,
        };
    }

    if snap.rt_busy || snap.db_busy || snap.task.status == TaskStatus::Active {
        return AutoArchiveCandidate {
            task_id: snap.task.id,
            space_id: snap.task.space_id,
            project_id: snap.task.project_id,
            project_name: snap.project_name,
            title: snap.task.title,
            task_status: snap.task.status,
            workspace_mode: snap.session.workspace_mode,
            branch: snap.session.branch,
            worktree_exists: worktree_exists_raw,
            pinned: false,
            last_activity_at: snap.task.last_activity_at,
            idle_ms,
            remaining_ms,
            status: AutoArchiveStatus::Protected,
            reason_code: Some("running".into()),
            reason: "运行中或等待审批，永不自动归档".into(),
            dirty_count: 0,
        };
    }

    if snap.in_open_race || snap.in_open_relay || snap.in_open_acceptance {
        let (code, reason) = if snap.in_open_race {
            ("active_race", OPEN_RACE_REASON)
        } else if snap.in_open_relay {
            ("active_relay", OPEN_RELAY_REASON)
        } else {
            ("open_acceptance", OPEN_ACCEPTANCE_REASON)
        };
        return AutoArchiveCandidate {
            task_id: snap.task.id,
            space_id: snap.task.space_id,
            project_id: snap.task.project_id,
            project_name: snap.project_name,
            title: snap.task.title,
            task_status: snap.task.status,
            workspace_mode: snap.session.workspace_mode,
            branch: snap.session.branch,
            worktree_exists: worktree_exists_raw,
            pinned: false,
            last_activity_at: snap.task.last_activity_at,
            idle_ms,
            remaining_ms,
            status: AutoArchiveStatus::Protected,
            reason_code: Some(code.into()),
            reason: reason.into(),
            dirty_count: 0,
        };
    }

    match check_workspace_safety(&snap.session, snap.project_root.as_deref()) {
        WorkspaceCheck::Protected {
            code,
            reason,
            dirty_count,
            worktree_exists,
        } => AutoArchiveCandidate {
            task_id: snap.task.id,
            space_id: snap.task.space_id,
            project_id: snap.task.project_id,
            project_name: snap.project_name,
            title: snap.task.title,
            task_status: snap.task.status,
            workspace_mode: snap.session.workspace_mode,
            branch: snap.session.branch,
            worktree_exists,
            pinned: false,
            last_activity_at: snap.task.last_activity_at,
            idle_ms,
            remaining_ms,
            status: AutoArchiveStatus::Protected,
            reason_code: Some(code.into()),
            reason,
            dirty_count,
        },
        WorkspaceCheck::Clean {
            worktree_exists,
            actual_branch,
        } => {
            let branch = actual_branch.or(snap.session.branch);
            if remaining_ms == 0 {
                let action = if worktree_exists {
                    "将归档并释放 worktree（分支保留）"
                } else {
                    "将自动归档"
                };
                AutoArchiveCandidate {
                    task_id: snap.task.id,
                    space_id: snap.task.space_id,
                    project_id: snap.task.project_id,
                    project_name: snap.project_name,
                    title: snap.task.title,
                    task_status: snap.task.status,
                    workspace_mode: snap.session.workspace_mode,
                    branch,
                    worktree_exists,
                    pinned: false,
                    last_activity_at: snap.task.last_activity_at,
                    idle_ms,
                    remaining_ms: 0,
                    status: AutoArchiveStatus::Ready,
                    reason_code: None,
                    reason: format!("已闲置 {} · {action}", format_duration_zh(idle_ms)),
                    dirty_count: 0,
                }
            } else {
                let tail = if worktree_exists { "并释放 worktree（分支保留）" } else { "" };
                AutoArchiveCandidate {
                    task_id: snap.task.id,
                    space_id: snap.task.space_id,
                    project_id: snap.task.project_id,
                    project_name: snap.project_name,
                    title: snap.task.title,
                    task_status: snap.task.status,
                    workspace_mode: snap.session.workspace_mode,
                    branch,
                    worktree_exists,
                    pinned: false,
                    last_activity_at: snap.task.last_activity_at,
                    idle_ms,
                    remaining_ms,
                    status: AutoArchiveStatus::Upcoming,
                    reason_code: None,
                    reason: format!("{}后自动归档{tail}", format_duration_zh(remaining_ms)),
                    dirty_count: 0,
                }
            }
        }
    }
}

impl Engine {
    /// 判断某任务的隔离 worktree 是否已被释放（仅本机 `Worktree` 模式有效）。
    pub fn task_workspace_released(&self, task_id: &str) -> Result<bool> {
        let store = self.store().lock().unwrap_or_else(|e| e.into_inner());
        if store.foreign_exec_device(task_id)?.is_some() {
            return Ok(false);
        }
        let s = store.current_session(task_id)?;
        Ok(s.workspace_mode == WorkspaceMode::Worktree
            && s.cwd.as_deref().is_some_and(|p| !Path::new(p).is_dir()))
    }

    /// 归档前预览列表：返回当前配置（或临时预览天数）下待归档、即将到期与受保护会话清单。
    pub async fn auto_archive_preview(
        self: &std::sync::Arc<Self>,
        days_override: Option<u32>,
        now_override: Option<i64>,
    ) -> Result<AutoArchivePreview> {
        let settings = self.settings();
        let days = clamp_auto_archive_days(days_override.unwrap_or(settings.auto_archive_days));
        let now = now_override.unwrap_or_else(ids::now_ms);
        let threshold_ms = i64::from(days) * MS_PER_DAY;

        let snapshots = {
            let store = self.store().lock().unwrap_or_else(|e| e.into_inner());
            let tasks = store.list_local_tasks()?;
            let mut list = Vec::new();
            for task in tasks {
                if task.archived_at.is_some() {
                    continue;
                }
                let Ok(session) = store.current_session(&task.id) else {
                    continue;
                };
                let (project_name, project_root) = match task.project_id.as_deref() {
                    Some(pid) => match store.get_project(pid) {
                        Ok(p) => (Some(p.project.name), p.local_path.map(PathBuf::from)),
                        Err(_) => (None, None),
                    },
                    None => (None, None),
                };
                let db_busy = store.is_task_busy(&task.id).unwrap_or(true);
                let in_open_race = store.is_open_race_task(&task.id).unwrap_or(true);
                let in_open_relay = store.has_open_relay(&task.id).unwrap_or(true);
                let in_open_acceptance = store.has_open_acceptance(&task.id).unwrap_or(true);
                let rt_busy = self.is_task_runtime_busy(&task.id) || self.side_runs.has_task(&task.id);
                list.push(TaskSnapshot {
                    task,
                    project_name,
                    project_root,
                    session,
                    db_busy,
                    rt_busy,
                    in_open_race,
                    in_open_relay,
                    in_open_acceptance,
                });
            }
            list
        };

        let candidates = tokio::task::spawn_blocking(move || {
            snapshots
                .into_iter()
                .map(|snap| evaluate_snapshot(snap, threshold_ms, now))
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|e| EngineError::Invalid(format!("扫描归档列表失败：{e}")))?;

        let mut ready = Vec::new();
        let mut upcoming = Vec::new();
        let mut protected = Vec::new();
        for c in candidates {
            match c.status {
                AutoArchiveStatus::Ready => ready.push(c),
                AutoArchiveStatus::Upcoming => upcoming.push(c),
                AutoArchiveStatus::Protected => protected.push(c),
            }
        }
        ready.sort_by_key(|c| c.last_activity_at);
        upcoming.sort_by_key(|c| (c.remaining_ms, c.last_activity_at));
        protected.sort_by_key(|c| (c.remaining_ms > 0, c.last_activity_at));

        Ok(AutoArchivePreview {
            enabled: settings.auto_archive_enabled,
            days,
            checked_at: now,
            ready,
            upcoming,
            protected,
        })
    }

    /// 执行一次自动归档扫描。`respect_enabled` 为 true 时若设置页关闭则直接跳过。
    pub async fn run_auto_archive(
        self: &std::sync::Arc<Self>,
        respect_enabled: bool,
        now_override: Option<i64>,
    ) -> Result<AutoArchiveReport> {
        let settings = self.settings();
        if respect_enabled && !settings.auto_archive_enabled {
            return Ok(AutoArchiveReport::default());
        }
        let days = clamp_auto_archive_days(settings.auto_archive_days);
        let now = now_override.unwrap_or_else(ids::now_ms);
        let threshold_ms = i64::from(days) * MS_PER_DAY;
        let preview = self.auto_archive_preview(Some(days), Some(now)).await?;
        let mut report = AutoArchiveReport::default();

        for cand in preview.ready {
            match self.try_auto_archive_one(&cand.task_id, threshold_ms, now).await {
                Ok(Some(released)) => {
                    report.archived_count += 1;
                    if released {
                        report.released_worktrees += 1;
                    }
                    report.archived_task_ids.push(cand.task_id);
                }
                Ok(None) => {
                    report.skipped.push(cand.title);
                }
                Err(e) => {
                    report.errors.push(format!("{}：{}", cand.title, e));
                }
            }
        }
        Ok(report)
    }

    async fn try_auto_archive_one(
        self: &std::sync::Arc<Self>,
        task_id: &str,
        threshold_ms: i64,
        now: i64,
    ) -> Result<Option<bool>> {
        let _gate = self.lock_workspace_exclusive().await;

        let (task, sessions, project_root) = {
            let store = self.store().lock().unwrap_or_else(|e| e.into_inner());
            let Ok(task) = store.get_task(task_id) else {
                return Ok(None);
            };
            if task.archived_at.is_some()
                || task.pinned
                || task.status == TaskStatus::Active
                || (now - task.last_activity_at) < threshold_ms
            {
                return Ok(None);
            }
            if store.foreign_exec_device(task_id)?.is_some()
                || store.is_task_busy(task_id)?
                || self.is_task_runtime_busy(task_id)
                || self.side_runs.has_task(task_id)
                || store.is_open_race_task(task_id)?
                || store.has_open_relay(task_id)?
                || store.has_open_acceptance(task_id)?
            {
                return Ok(None);
            }
            let sessions = store.sessions_of(task_id)?;
            if sessions.is_empty() {
                return Ok(None);
            }
            let project_root = task
                .project_id
                .as_deref()
                .and_then(|pid| store.get_project(pid).ok())
                .and_then(|p| p.local_path)
                .map(PathBuf::from);
            (task, sessions, project_root)
        };

        // 写锁下二次核验所有关联工作区是否仍干净
        let current_session = sessions.last().cloned().unwrap();
        let current_check = {
            let sess = current_session.clone();
            let root = project_root.clone();
            tokio::task::spawn_blocking(move || check_workspace_safety(&sess, root.as_deref()))
                .await
                .map_err(|e| EngineError::Invalid(format!("核验工作区失败：{e}")))?
        };
        let actual_branch = match current_check {
            WorkspaceCheck::Clean { actual_branch, .. } => actual_branch,
            WorkspaceCheck::Protected { .. } => return Ok(None),
        };

        // 先停止该任务的空闲常驻句柄（避免 Windows 句柄占用导致无法移除 worktree）
        self.detach_idle_handles(&sessions).await;

        let mut released_any = false;
        let mut seen_cwds: HashSet<PathBuf> = HashSet::new();
        for s in &sessions {
            if s.workspace_mode != WorkspaceMode::Worktree {
                continue;
            }
            let Some(cwd) = s.cwd.as_deref().map(PathBuf::from) else {
                continue;
            };
            if !seen_cwds.insert(cwd.clone()) || !cwd.exists() {
                continue;
            }
            let Some(root) = project_root.clone().filter(|p| p.is_dir()) else {
                return Ok(None);
            };
            if same_path(&cwd, &root) || !cwd.join(".git").is_file() {
                return Ok(None);
            }
            // 若用户在 worktree 内切换了分支，释放前先同步会话记录的分支名，确保恢复时回到同一分支
            if let Some(ref br) = actual_branch
                && s.branch.as_deref() != Some(br.as_str())
            {
                let mut store = self.store().lock().unwrap_or_else(|e| e.into_inner());
                let updated = store.set_session_branch(&s.id, Some(br))?;
                drop(store);
                self.emit_public(EngineEvent::SessionUpdated {
                    task_id: task.id.clone(),
                    session: updated,
                });
            }
            let root_for_rm = root.clone();
            let cwd_for_rm = cwd.clone();
            self.stop_side_chats_in(&cwd).await;
            let removed = tokio::task::spawn_blocking(move || git::remove_worktree(&root_for_rm, &cwd_for_rm, false))
                .await
                .map_err(|e| EngineError::Invalid(format!("释放 worktree 失败：{e}")))??;
            if !removed {
                return Ok(None);
            }
            released_any = true;
        }

        let archived = {
            let mut store = self.store().lock().unwrap_or_else(|e| e.into_inner());
            store.set_task_archived(task_id, true)?
        };
        self.emit_public(EngineEvent::TaskUpdated { task: archived });
        Ok(Some(released_any))
    }

    /// 手动归档任务：若为本机空闲且干净的隔离 worktree，一并释放目录并保留分支；若有未提交改动或运行中，则保留工作区仅标记归档。
    pub async fn archive_task(self: &std::sync::Arc<Self>, task_id: &str) -> Result<ArchiveTaskResult> {
        let _gate = self.lock_workspace_exclusive().await;
        self.stop_side_chats_of_task(task_id).await;
        self.acceptance_stop(task_id);
        let (task, sessions, is_foreign, is_busy, project_root) = {
            let store = self.store().lock().unwrap_or_else(|e| e.into_inner());
            let task = store.get_task(task_id)?;
            let sessions = store.sessions_of(task_id)?;
            let is_foreign = store.foreign_exec_device(task_id)?.is_some();
            let is_busy = store.is_task_busy(task_id)? || self.is_task_runtime_busy(task_id);
            let project_root = task
                .project_id
                .as_deref()
                .and_then(|pid| store.get_project(pid).ok())
                .and_then(|p| p.local_path)
                .map(PathBuf::from);
            (task, sessions, is_foreign, is_busy, project_root)
        };

        let mut worktree_released = false;
        let mut note = None;

        if !is_foreign && !is_busy && let Some(current) = sessions.last() && current.workspace_mode == WorkspaceMode::Worktree {
            let sess_clone = current.clone();
            let root_clone = project_root.clone();
            let check = tokio::task::spawn_blocking(move || check_workspace_safety(&sess_clone, root_clone.as_deref()))
                .await
                .map_err(|e| EngineError::Invalid(format!("检查工作区失败：{e}")))?;

            match check {
                WorkspaceCheck::Clean {
                    worktree_exists: true,
                    actual_branch,
                } => {
                    self.detach_idle_handles(&sessions).await;
                    let mut seen_cwds: HashSet<PathBuf> = HashSet::new();
                    for s in &sessions {
                        if s.workspace_mode != WorkspaceMode::Worktree {
                            continue;
                        }
                        let Some(cwd) = s.cwd.as_deref().map(PathBuf::from) else {
                            continue;
                        };
                        if !seen_cwds.insert(cwd.clone()) || !cwd.exists() {
                            continue;
                        }
                        let Some(root) = project_root.clone().filter(|p| p.is_dir()) else {
                            continue;
                        };
                        if same_path(&cwd, &root) || !cwd.join(".git").is_file() {
                            continue;
                        }
                        if let Some(ref br) = actual_branch
                            && s.branch.as_deref() != Some(br.as_str())
                        {
                            let mut store = self.store().lock().unwrap_or_else(|e| e.into_inner());
                            let updated = store.set_session_branch(&s.id, Some(br))?;
                            drop(store);
                            self.emit_public(EngineEvent::SessionUpdated {
                                task_id: task.id.clone(),
                                session: updated,
                            });
                        }
                        self.stop_side_chats_in(&cwd).await;
                        match tokio::task::spawn_blocking(move || git::remove_worktree(&root, &cwd, false)).await {
                            Ok(Ok(true)) => {
                                worktree_released = true;
                            }
                            _ => {
                                note = Some("工作区暂时无法释放，已保留目录".into());
                            }
                        }
                    }
                    if worktree_released {
                        note = Some("已释放干净的隔离工作区，分支已保留可随时恢复".into());
                    }
                }
                WorkspaceCheck::Protected { reason, .. } => {
                    note = Some(format!("{reason}，仅归档列表记录"));
                }
                WorkspaceCheck::Clean { worktree_exists: false, .. } => {}
            }
        }

        let updated = {
            let mut store = self.store().lock().unwrap_or_else(|e| e.into_inner());
            store.set_task_archived(task_id, true)?
        };
        self.emit_public(EngineEvent::TaskUpdated { task: updated.clone() });
        Ok(ArchiveTaskResult {
            task: updated,
            worktree_released,
            worktree_restored: false,
            note,
        })
    }

    /// 取消归档并恢复会话：若隔离 worktree 已被释放，则从保留的 Git 分支自动重建 worktree。
    pub async fn unarchive_task(self: &std::sync::Arc<Self>, task_id: &str) -> Result<ArchiveTaskResult> {
        let _gate = self.lock_workspace_exclusive().await;
        let (task, session, is_foreign) = {
            let store = self.store().lock().unwrap_or_else(|e| e.into_inner());
            let task = store.get_task(task_id)?;
            let session = store.current_session(task_id)?;
            let is_foreign = store.foreign_exec_device(task_id)?.is_some();
            (task, session, is_foreign)
        };

        let mut worktree_restored = false;
        let mut note = None;
        if !is_foreign {
            worktree_restored = self.restore_worktree_if_missing(&task, &session).await?;
            if worktree_restored {
                let br = session.branch.as_deref().unwrap_or("原分支");
                note = Some(format!("已从分支 {br} 恢复隔离工作区"));
            }
        }

        let updated = {
            let mut store = self.store().lock().unwrap_or_else(|e| e.into_inner());
            store.set_task_archived(task_id, false)?
        };
        self.emit_public(EngineEvent::TaskUpdated { task: updated.clone() });
        Ok(ArchiveTaskResult {
            task: updated,
            worktree_released: false,
            worktree_restored,
            note,
        })
    }

    /// 确保 `Worktree` 会话的工作区目录存在；若因归档已释放，则从保留的分支重建 worktree。
    pub(crate) async fn restore_worktree_if_missing(&self, task: &Task, session: &Session) -> Result<bool> {
        if session.workspace_mode != WorkspaceMode::Worktree {
            return Ok(false);
        }
        let Some(cwd_str) = session.cwd.as_deref().filter(|s| !s.trim().is_empty()) else {
            return Ok(false);
        };
        let cwd = PathBuf::from(cwd_str);
        if cwd.is_dir() && git::is_repo(&cwd) {
            return Ok(false);
        }
        let pid = task
            .project_id
            .as_deref()
            .ok_or_else(|| EngineError::Invalid("无法恢复工作区：任务未关联项目".into()))?;
        let root = {
            let store = self.store().lock().unwrap_or_else(|e| e.into_inner());
            store
                .get_project(pid)?
                .local_path
                .map(PathBuf::from)
                .filter(|p| p.is_dir())
                .ok_or_else(|| EngineError::Invalid("无法恢复工作区：项目本地代码目录不存在或未绑定".into()))?
        };
        let short: String = task.id.chars().rev().take(8).collect::<String>().chars().rev().collect();
        let branch = session
            .branch
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("devpulse/{short}"));
        let fallback_base = session.base_commit.clone();
        let branch_for_git = branch.clone();
        let cwd_for_git = cwd.clone();
        let restored_head = tokio::task::spawn_blocking(move || {
            git::reattach_worktree(&root, &cwd_for_git, &branch_for_git, fallback_base.as_deref())
        })
        .await
        .map_err(|e| EngineError::Invalid(format!("恢复 worktree 失败：{e}")))??;

        let need_base_fix = session
            .base_commit
            .as_deref()
            .is_none_or(|b| git::run(&cwd, &["rev-parse", "--verify", &format!("{b}^{{commit}}")]).is_err());
        if need_base_fix && !restored_head.is_empty() {
            let mut store = self.store().lock().unwrap_or_else(|e| e.into_inner());
            let updated = store.set_session_workspace(&session.id, cwd_str, Some(&branch), Some(&restored_head))?;
            drop(store);
            self.emit_public(EngineEvent::SessionUpdated {
                task_id: task.id.clone(),
                session: updated,
            });
        } else if session.branch.as_deref() != Some(branch.as_str()) {
            let mut store = self.store().lock().unwrap_or_else(|e| e.into_inner());
            let updated = store.set_session_branch(&session.id, Some(&branch))?;
            drop(store);
            self.emit_public(EngineEvent::SessionUpdated {
                task_id: task.id.clone(),
                session: updated,
            });
        }
        Ok(true)
    }

    /// 扫描当前 worktree 磁盘占用、数量与可回收清单。
    pub async fn worktree_quota_status(self: &std::sync::Arc<Self>) -> Result<WorktreeQuotaStatus> {
        let settings = self.settings();
        let quota_mb = clamp_worktree_quota_mb(settings.worktree_quota_mb);
        let max_count = clamp_worktree_max_count(settings.worktree_max_count);
        let auto_clean_limit = clamp_worktree_auto_clean_limit(settings.worktree_auto_clean_limit);
        let quota_bytes = quota_mb.saturating_mul(BYTES_PER_MB);
        self.worktree_quota_status_with_limits(
            quota_mb,
            quota_bytes,
            max_count,
            settings.worktree_auto_clean_enabled,
            auto_clean_limit,
        )
        .await
    }

    async fn worktree_quota_status_with_limits(
        self: &std::sync::Arc<Self>,
        quota_mb: u64,
        quota_bytes: u64,
        max_count: u32,
        auto_clean_enabled: bool,
        auto_clean_limit: u32,
    ) -> Result<WorktreeQuotaStatus> {
        let wt_roots = self.owned_worktree_roots();
        let now = ids::now_ms();

        let snapshots = {
            let store = self.store().lock().unwrap_or_else(|e| e.into_inner());
            let tasks = store.list_local_tasks()?;
            let mut list = Vec::new();
            for task in tasks {
                let Ok(session) = store.current_session(&task.id) else {
                    continue;
                };
                if session.workspace_mode != WorkspaceMode::Worktree {
                    continue;
                }
                let (project_name, project_root) = match task.project_id.as_deref() {
                    Some(pid) => match store.get_project(pid) {
                        Ok(p) => (Some(p.project.name), p.local_path.map(PathBuf::from)),
                        Err(_) => (None, None),
                    },
                    None => (None, None),
                };
                let db_busy = store.is_task_busy(&task.id).unwrap_or(true);
                let in_open_race = store.is_open_race_task(&task.id).unwrap_or(true);
                let in_open_relay = store.has_open_relay(&task.id).unwrap_or(true);
                let in_open_acceptance = store.has_open_acceptance(&task.id).unwrap_or(true);
                let rt_busy = self.is_task_runtime_busy(&task.id) || self.side_runs.has_task(&task.id);
                list.push(TaskSnapshot {
                    task,
                    project_name,
                    project_root,
                    session,
                    db_busy,
                    rt_busy,
                    in_open_race,
                    in_open_relay,
                    in_open_acceptance,
                });
            }
            list
        };

        let kept_store = self.store().clone();
        let entries = tokio::task::spawn_blocking(move || {
            let mut entries = Vec::new();
            let mut tracked_dirs: HashSet<PathBuf> = HashSet::new();

            for snap in snapshots {
                let Some(cwd_str) = snap.session.cwd.as_deref().filter(|s| !s.trim().is_empty()) else {
                    continue;
                };
                let cwd = PathBuf::from(cwd_str);
                if !cwd.is_dir() {
                    continue;
                }
                let canon = std::fs::canonicalize(&cwd).unwrap_or_else(|_| cwd.clone());
                tracked_dirs.insert(canon);

                let (files, bytes) = storage::dir_size(&cwd);
                let (reclaimable, protected_reason, branch) = if snap.task.pinned {
                    (false, Some("已置顶，永不自动清理".into()), snap.session.branch.clone())
                } else if snap.rt_busy || snap.db_busy || snap.task.status == TaskStatus::Active {
                    (false, Some("运行中或等待审批，永不自动清理".into()), snap.session.branch.clone())
                } else if snap.in_open_race {
                    (false, Some(OPEN_RACE_REASON.into()), snap.session.branch.clone())
                } else if snap.in_open_relay {
                    (false, Some(OPEN_RELAY_REASON.into()), snap.session.branch.clone())
                } else if snap.in_open_acceptance {
                    (false, Some(OPEN_ACCEPTANCE_REASON.into()), snap.session.branch.clone())
                } else {
                    match check_workspace_safety(&snap.session, snap.project_root.as_deref()) {
                        WorkspaceCheck::Clean { actual_branch, .. } => {
                            (true, None, actual_branch.or(snap.session.branch.clone()))
                        }
                        WorkspaceCheck::Protected { reason, .. } => {
                            (false, Some(reason), snap.session.branch.clone())
                        }
                    }
                };

                entries.push(WorktreeQuotaEntry {
                    task_id: Some(snap.task.id),
                    title: snap.task.title,
                    project_name: snap.project_name,
                    path: storage::display_path(&cwd),
                    branch,
                    bytes,
                    files,
                    last_activity_at: snap.task.last_activity_at,
                    archived: snap.task.archived_at.is_some(),
                    orphan: false,
                    reclaimable,
                    protected_reason,
                });
            }

            // 扫描各执行区 worktrees/ 中已无对应任务记录的孤立 worktree 目录
            for rd in wt_roots.iter().filter_map(|r| std::fs::read_dir(r).ok()) {
                for dir_entry in rd.flatten() {
                    let path = dir_entry.path();
                    if !path.is_dir() {
                        continue;
                    }
                    let canon = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                    if tracked_dirs.contains(&canon) {
                        continue;
                    }
                    let (files, bytes) = storage::dir_size(&path);
                    let mtime = std::fs::metadata(&path)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    let note = kept_store
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .meta_get(&kept_workspace_key(&canon))
                        .ok()
                        .flatten()
                        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());
                    let (reclaimable, protected_reason, branch) = match inspect_orphan(&path) {
                        Ok(None) => (true, None, None),
                        Ok(Some(ws)) if !ws.clean => (
                            false,
                            Some(format!("孤立目录存在 {} 处未提交改动，已保留", ws.dirty_count)),
                            ws.branch,
                        ),
                        Ok(Some(ws)) => (true, None, ws.branch),
                        Err(reason) => {
                            (false, Some(format!("{reason}，已保留，请确认后手动删除")), None)
                        }
                    };
                    let protected_reason = protected_reason.map(|r| match note.as_ref().and_then(|n| n["reason"].as_str()) {
                        Some(why) => format!("{r}（删除任务时：{why}）"),
                        None => r,
                    });
                    let title = note
                        .as_ref()
                        .and_then(|n| n["title"].as_str())
                        .map(|t| format!("已删除任务「{t}」的工作区"))
                        .or_else(|| path.file_name().map(|n| format!("遗留工作区 {}", n.to_string_lossy())))
                        .unwrap_or_else(|| "遗留工作区".into());
                    entries.push(WorktreeQuotaEntry {
                        task_id: None,
                        title,
                        project_name: None,
                        path: storage::display_path(&path),
                        branch,
                        bytes,
                        files,
                        last_activity_at: mtime,
                        archived: true,
                        orphan: true,
                        reclaimable,
                        protected_reason,
                    });
                }
            }

            // 清理顺序：孤立目录优先 → 已归档优先 → 最久未活跃优先 → 体积大优先
            entries.sort_by(|a, b| {
                b.reclaimable
                    .cmp(&a.reclaimable)
                    .then_with(|| b.orphan.cmp(&a.orphan))
                    .then_with(|| b.archived.cmp(&a.archived))
                    .then_with(|| a.last_activity_at.cmp(&b.last_activity_at))
                    .then_with(|| b.bytes.cmp(&a.bytes))
            });
            entries
        })
        .await
        .map_err(|e| EngineError::Invalid(format!("扫描工作区配额失败：{e}")))?;

        let used_bytes: u64 = entries.iter().map(|e| e.bytes).sum();
        let worktree_count = entries.len();
        let reclaimable_bytes: u64 = entries.iter().filter(|e| e.reclaimable).map(|e| e.bytes).sum();
        let reclaimable_count = entries.iter().filter(|e| e.reclaimable).count();
        let over_quota = quota_bytes > 0 && used_bytes > quota_bytes;
        let over_count = max_count > 0 && worktree_count > max_count as usize;

        Ok(WorktreeQuotaStatus {
            quota_mb,
            quota_bytes,
            used_bytes,
            worktree_count,
            max_count,
            auto_clean_enabled,
            auto_clean_limit,
            over_quota,
            over_count,
            reclaimable_bytes,
            reclaimable_count,
            entries,
            checked_at: now,
        })
    }

    /// 按磁盘配额与工作区数量上限执行清理（最多清理 `worktree_auto_clean_limit` 个，仅清理干净且未置顶/未运行的工作区，分支完整保留）。
    pub async fn run_worktree_quota_clean(
        self: &std::sync::Arc<Self>,
        respect_enabled: bool,
    ) -> Result<WorktreeQuotaCleanReport> {
        let settings = self.settings();
        if respect_enabled && !settings.worktree_auto_clean_enabled {
            return Ok(WorktreeQuotaCleanReport::default());
        }
        let quota_mb = clamp_worktree_quota_mb(settings.worktree_quota_mb);
        let quota_bytes = quota_mb.saturating_mul(BYTES_PER_MB);
        let max_count = clamp_worktree_max_count(settings.worktree_max_count);
        let clean_limit = clamp_worktree_auto_clean_limit(settings.worktree_auto_clean_limit);
        self.enforce_worktree_quota_with_bytes(quota_mb, quota_bytes, max_count, clean_limit)
            .await
    }

    pub(crate) async fn enforce_worktree_quota_with_bytes(
        self: &std::sync::Arc<Self>,
        quota_mb: u64,
        quota_bytes: u64,
        max_count: u32,
        clean_limit: u32,
    ) -> Result<WorktreeQuotaCleanReport> {
        let status = self
            .worktree_quota_status_with_limits(quota_mb, quota_bytes, max_count, true, clean_limit)
            .await?;
        let mut report = WorktreeQuotaCleanReport {
            before_bytes: status.used_bytes,
            after_bytes: status.used_bytes,
            ..Default::default()
        };
        if !status.over_quota && !status.over_count {
            return Ok(report);
        }

        let mut cur_bytes = status.used_bytes;
        let mut cur_count = status.worktree_count;
        let max_clean = clean_limit.max(1) as usize;

        for entry in status.entries.into_iter().filter(|e| e.reclaimable) {
            let still_over_quota = quota_bytes > 0 && cur_bytes > quota_bytes;
            let still_over_count = max_count > 0 && cur_count > max_count as usize;
            if !still_over_quota && !still_over_count {
                break;
            }
            if report.cleaned_count >= max_clean {
                report.hit_clean_limit = true;
                break;
            }

            if let Some(ref tid) = entry.task_id {
                match self.try_release_worktree_for_quota(tid).await {
                    Ok(true) => {
                        report.cleaned_count += 1;
                        report.freed_bytes = report.freed_bytes.saturating_add(entry.bytes);
                        report.cleaned_task_ids.push(tid.clone());
                        report.cleaned_paths.push(entry.path.clone());
                        cur_bytes = cur_bytes.saturating_sub(entry.bytes);
                        cur_count = cur_count.saturating_sub(1);
                    }
                    Ok(false) => {
                        report.skipped.push(entry.title);
                    }
                    Err(e) => {
                        report.errors.push(format!("{}：{}", entry.title, e));
                    }
                }
            } else if entry.orphan {
                let path = PathBuf::from(&entry.path);
                let wt_root = self
                    .owned_worktree_roots()
                    .into_iter()
                    .find(|r| path.starts_with(storage::display_path(r)))
                    .unwrap_or_else(|| self.data_dir().join("worktrees"));
                match self.try_remove_orphan_worktree(&wt_root, &path).await {
                    Ok(true) => {
                        report.cleaned_count += 1;
                        report.freed_bytes = report.freed_bytes.saturating_add(entry.bytes);
                        report.cleaned_paths.push(entry.path.clone());
                        cur_bytes = cur_bytes.saturating_sub(entry.bytes);
                        cur_count = cur_count.saturating_sub(1);
                    }
                    Ok(false) => {
                        report.skipped.push(entry.title);
                    }
                    Err(e) => {
                        report.errors.push(format!("{}：{}", entry.title, e));
                    }
                }
            }
        }

        report.after_bytes = cur_bytes;
        Ok(report)
    }

    async fn try_release_worktree_for_quota(self: &std::sync::Arc<Self>, task_id: &str) -> Result<bool> {
        let _gate = self.lock_workspace_exclusive().await;
        let (task, sessions, project_root) = {
            let store = self.store().lock().unwrap_or_else(|e| e.into_inner());
            let Ok(task) = store.get_task(task_id) else {
                return Ok(false);
            };
            if task.pinned || task.status == TaskStatus::Active {
                return Ok(false);
            }
            if store.foreign_exec_device(task_id)?.is_some()
                || store.is_task_busy(task_id)?
                || self.is_task_runtime_busy(task_id)
                || self.side_runs.has_task(task_id)
                || store.is_open_race_task(task_id)?
                || store.has_open_relay(task_id)?
                || store.has_open_acceptance(task_id)?
            {
                return Ok(false);
            }
            let sessions = store.sessions_of(task_id)?;
            if sessions.is_empty() {
                return Ok(false);
            }
            let project_root = task
                .project_id
                .as_deref()
                .and_then(|pid| store.get_project(pid).ok())
                .and_then(|p| p.local_path)
                .map(PathBuf::from);
            (task, sessions, project_root)
        };

        let current_session = sessions.last().cloned().unwrap();
        let current_check = {
            let sess = current_session.clone();
            let root = project_root.clone();
            tokio::task::spawn_blocking(move || check_workspace_safety(&sess, root.as_deref()))
                .await
                .map_err(|e| EngineError::Invalid(format!("核验工作区失败：{e}")))?
        };
        let actual_branch = match current_check {
            WorkspaceCheck::Clean {
                worktree_exists: true,
                actual_branch,
            } => actual_branch,
            _ => return Ok(false),
        };

        self.detach_idle_handles(&sessions).await;

        let mut released_any = false;
        let mut seen_cwds: HashSet<PathBuf> = HashSet::new();
        for s in &sessions {
            if s.workspace_mode != WorkspaceMode::Worktree {
                continue;
            }
            let Some(cwd) = s.cwd.as_deref().map(PathBuf::from) else {
                continue;
            };
            if !seen_cwds.insert(cwd.clone()) || !cwd.exists() {
                continue;
            }
            let Some(root) = project_root.clone().filter(|p| p.is_dir()) else {
                return Ok(false);
            };
            if same_path(&cwd, &root) || !cwd.join(".git").is_file() {
                return Ok(false);
            }
            if let Some(ref br) = actual_branch
                && s.branch.as_deref() != Some(br.as_str())
            {
                let mut store = self.store().lock().unwrap_or_else(|e| e.into_inner());
                let updated = store.set_session_branch(&s.id, Some(br))?;
                drop(store);
                self.emit_public(EngineEvent::SessionUpdated {
                    task_id: task.id.clone(),
                    session: updated,
                });
            }
            let root_for_rm = root.clone();
            let cwd_for_rm = cwd.clone();
            self.stop_side_chats_in(&cwd).await;
            let removed = tokio::task::spawn_blocking(move || git::remove_worktree(&root_for_rm, &cwd_for_rm, false))
                .await
                .map_err(|e| EngineError::Invalid(format!("释放 worktree 失败：{e}")))??;
            if !removed {
                return Ok(false);
            }
            released_any = true;
        }

        if released_any && task.archived_at.is_none() {
            let archived = {
                let mut store = self.store().lock().unwrap_or_else(|e| e.into_inner());
                store.set_task_archived(task_id, true)?
            };
            self.emit_public(EngineEvent::TaskUpdated { task: archived });
        }
        Ok(released_any)
    }

    async fn try_remove_orphan_worktree(self: &std::sync::Arc<Self>, wt_root: &Path, path: &Path) -> Result<bool> {
        let _gate = self.lock_workspace_exclusive().await;
        let root_c = wt_root.to_path_buf();
        let target = path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let canon_root = std::fs::canonicalize(&root_c).unwrap_or(root_c);
            let canon_target = std::fs::canonicalize(&target).unwrap_or_else(|_| target.clone());
            if !canon_target.starts_with(&canon_root) || canon_target == canon_root || !canon_target.is_dir() {
                return Ok(false);
            }
            match inspect_orphan(&canon_target) {
                Err(_) => return Ok(false),
                Ok(None) => {}
                Ok(Some(ws)) if !ws.clean => return Ok(false),
                Ok(Some(_)) => if let Ok(text) = std::fs::read_to_string(canon_target.join(".git"))
                    && let Some(gd) = text.lines().find_map(|l| l.trim().strip_prefix("gitdir:"))
                    && let Some(main_repo) = PathBuf::from(gd.trim())
                        .parent()
                        .and_then(|p| p.parent())
                        .and_then(|p| p.parent())
                        .filter(|p| p.is_dir())
                {
                    return git::remove_worktree(main_repo, &canon_target, false).map_err(EngineError::from);
                } else {
                    return Ok(false);
                }
            }
            std::fs::remove_dir(&canon_target)
                .map(|_| true)
                .map_err(|e| EngineError::Invalid(format!("清理遗留工作区失败：{e}")))
        })
        .await
        .map_err(|e| EngineError::Invalid(format!("清理遗留工作区失败：{e}")))?
    }
}

/// 删除任务时留下的工作区说明，键为规范化路径。
pub(crate) fn kept_workspace_key(path: &Path) -> String {
    format!("kept_workspace:{}", path.display())
}

/// 检查没有任务记录的工作区。空目录返回 `None`；无法确认是否有未提交改动时返回原因，一律不得清理。
fn inspect_orphan(path: &Path) -> std::result::Result<Option<git::WorktreeState>, String> {
    if std::fs::read_dir(path).map_err(|e| format!("无法读取目录：{e}"))?.next().is_none() {
        return Ok(None);
    }
    // 没有自己的 .git 时 Git 会认上级仓库；.git 是目录则为独立仓库，可能有未推送的提交
    if !path.join(".git").is_file() {
        return Err("不是隔离工作区".into());
    }
    git::inspect_worktree(path).map(Some).map_err(|_| "无法确认是否有未提交改动（原仓库可能已移动、删除或磁盘未连接）".into())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use devpulse_core::Store;

    use super::*;
    use crate::engine::{Engine, EngineSettings};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            let p = std::env::temp_dir().join(format!("{prefix}-{}", ids::new_id()));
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

    fn init_repo(dir: &Path) {
        git::run(dir, &["init", "-q", "-b", "main"]).unwrap();
        git::run(dir, &["config", "core.autocrlf", "false"]).unwrap();
        git::run(dir, &["config", "user.email", "t@example.com"]).unwrap();
        git::run(dir, &["config", "user.name", "t"]).unwrap();
        std::fs::write(dir.join("README.md"), "# demo\n").unwrap();
        git::run(dir, &["add", "."]).unwrap();
        git::run(dir, &["commit", "-qm", "init"]).unwrap();
    }

    fn make_worktree_task(
        engine: &Arc<Engine>,
        project_id: &str,
        repo: &Path,
        title: &str,
        branch: &str,
        status: TaskStatus,
        pinned: bool,
        last_activity_at: i64,
    ) -> (String, PathBuf) {
        let mut store = engine.store().lock().unwrap();
        let detail = store
            .create_task(&NewTask {
                title: Some(title.into()),
                project_id: Some(project_id.into()),
                ..Default::default()
            })
            .unwrap();
        let task_id = detail.task.id.clone();
        let sess_id = detail.sessions[0].id.clone();
        let wt_dir = engine.data_dir().join("worktrees").join(branch.replace('/', "-"));
        let base = git::add_worktree(repo, &wt_dir, branch).unwrap();
        store
            .set_session_workspace(&sess_id, &wt_dir.to_string_lossy(), Some(branch), Some(&base))
            .unwrap();
        if status != TaskStatus::Active {
            store.set_task_status(&task_id, status).unwrap();
        }
        if pinned {
            store.set_task_pinned(&task_id, true).unwrap();
        }
        store.set_task_last_activity_at(&task_id, last_activity_at).unwrap();
        (task_id, wt_dir)
    }

    #[test]
    fn settings_defaults_and_validation() {
        let data = TempDir::new("dp-aa-cfg");
        let store = Arc::new(Mutex::new(Store::open(data.path().join("devpulse.db")).unwrap()));
        let engine = Engine::new(store.clone(), data.path().to_path_buf(), Arc::new(|_| {}));

        // 默认开启 + 7 天
        let s = engine.settings();
        assert!(s.auto_archive_enabled);
        assert_eq!(s.auto_archive_days, 7);

        // 旧版无自动归档字段的 JSON 兼容默认值
        store
            .lock()
            .unwrap()
            .meta_set("engine_settings", Some(r#"{"mode":"auto","knowledge_off":false}"#))
            .unwrap();
        let legacy = engine.settings();
        assert!(legacy.auto_archive_enabled);
        assert_eq!(legacy.auto_archive_days, 7);

        // 天数校验边界
        let mut bad = EngineSettings::default();
        bad.auto_archive_days = 0;
        assert!(engine.save_settings(&bad).is_err());
        bad.auto_archive_days = 366;
        assert!(engine.save_settings(&bad).is_err());

        let mut ok = EngineSettings::default();
        ok.auto_archive_enabled = false;
        ok.auto_archive_days = 14;
        engine.save_settings(&ok).unwrap();
        let loaded = engine.settings();
        assert!(!loaded.auto_archive_enabled);
        assert_eq!(loaded.auto_archive_days, 14);
    }

    #[tokio::test]
    async fn auto_archive_preview_run_protections_and_restore() {
        let data = TempDir::new("dp-aa-data");
        let repo_dir = TempDir::new("dp-aa-repo");
        init_repo(repo_dir.path());

        let store = Arc::new(Mutex::new(Store::open(data.path().join("devpulse.db")).unwrap()));
        let pid = store
            .lock()
            .unwrap()
            .add_project("demo", &repo_dir.path().to_string_lossy(), None)
            .unwrap()
            .project
            .id;
        let engine = Engine::new(store.clone(), data.path().to_path_buf(), Arc::new(|_| {}));

        let now = ids::now_ms();
        let day = MS_PER_DAY;

        // 1) 完成且闲置 8 天、有提交且工作区干净 -> 应进入 ready 并自动归档释放 worktree，保留分支
        let (clean_id, clean_wt) = make_worktree_task(
            &engine,
            &pid,
            repo_dir.path(),
            "已完成可归档",
            "devpulse/clean8d",
            TaskStatus::Done,
            false,
            now - 8 * day,
        );
        std::fs::write(clean_wt.join("feature.txt"), "committed change\n").unwrap();
        git::commit_all(&clean_wt, "feat: clean committed work").unwrap();

        // 2) 闲置 10 天但有未提交修改 -> 永不自动归档
        let (dirty_id, dirty_wt) = make_worktree_task(
            &engine,
            &pid,
            repo_dir.path(),
            "有未提交改动",
            "devpulse/dirty10d",
            TaskStatus::Done,
            false,
            now - 10 * day,
        );
        std::fs::write(dirty_wt.join("README.md"), "# dirty\n").unwrap();

        // 3) 闲置 10 天但有未跟踪文件 -> 永不自动归档
        let (untracked_id, untracked_wt) = make_worktree_task(
            &engine,
            &pid,
            repo_dir.path(),
            "有未跟踪文件",
            "devpulse/untracked10d",
            TaskStatus::Done,
            false,
            now - 10 * day,
        );
        std::fs::write(untracked_wt.join("draft.txt"), "wip\n").unwrap();

        // 4) 闲置 15 天且干净，但已置顶 -> 永不自动归档
        let (pinned_id, pinned_wt) = make_worktree_task(
            &engine,
            &pid,
            repo_dir.path(),
            "置顶任务",
            "devpulse/pinned15d",
            TaskStatus::Done,
            true,
            now - 15 * day,
        );

        // 5) 闲置 15 天且干净，但处于运行中（Active）-> 永不自动归档
        let (running_id, running_wt) = make_worktree_task(
            &engine,
            &pid,
            repo_dir.path(),
            "运行中任务",
            "devpulse/running15d",
            TaskStatus::Active,
            false,
            now - 15 * day,
        );

        // 6) 闲置 3 天且干净 -> 7 天阈值下进入 upcoming；切换 3 天预览时进入 ready
        let (recent_id, recent_wt) = make_worktree_task(
            &engine,
            &pid,
            repo_dir.path(),
            "近期任务",
            "devpulse/recent3d",
            TaskStatus::Done,
            false,
            now - 3 * day,
        );

        // 7) 游离 HEAD 的旧工作区 -> 永不自动归档
        let (detached_id, detached_wt) = make_worktree_task(
            &engine,
            &pid,
            repo_dir.path(),
            "游离HEAD",
            "devpulse/detached10d",
            TaskStatus::Done,
            false,
            now - 10 * day,
        );
        git::run(&detached_wt, &["checkout", "--detach", "HEAD"]).unwrap();

        // 归档前列表核验（默认 7 天）
        let prev7 = engine.auto_archive_preview(None, Some(now)).await.unwrap();
        assert_eq!(prev7.days, 7);
        assert_eq!(prev7.ready.len(), 1);
        assert_eq!(prev7.ready[0].task_id, clean_id);
        assert!(prev7.ready[0].worktree_exists);
        assert_eq!(prev7.upcoming.len(), 1);
        assert_eq!(prev7.upcoming[0].task_id, recent_id);
        assert_eq!(prev7.protected.len(), 5);
        assert_eq!(
            prev7.protected.iter().find(|c| c.task_id == dirty_id).unwrap().reason_code.as_deref(),
            Some("dirty")
        );
        assert_eq!(
            prev7.protected.iter().find(|c| c.task_id == untracked_id).unwrap().reason_code.as_deref(),
            Some("dirty")
        );
        assert_eq!(
            prev7.protected.iter().find(|c| c.task_id == pinned_id).unwrap().reason_code.as_deref(),
            Some("pinned")
        );
        assert_eq!(
            prev7.protected.iter().find(|c| c.task_id == running_id).unwrap().reason_code.as_deref(),
            Some("running")
        );
        assert_eq!(
            prev7.protected.iter().find(|c| c.task_id == detached_id).unwrap().reason_code.as_deref(),
            Some("detached_head")
        );

        // 3 天临时预览包含 recent_id
        let prev3 = engine.auto_archive_preview(Some(3), Some(now)).await.unwrap();
        assert_eq!(prev3.ready.len(), 2);

        // 关闭开关时自动巡检不执行任何归档
        let mut off = engine.settings();
        off.auto_archive_enabled = false;
        engine.save_settings(&off).unwrap();
        let skipped_report = engine.run_auto_archive(true, Some(now)).await.unwrap();
        assert_eq!(skipped_report.archived_count, 0);
        assert!(clean_wt.exists());

        // 开启开关并执行自动归档
        let mut on = engine.settings();
        on.auto_archive_enabled = true;
        engine.save_settings(&on).unwrap();
        let report = engine.run_auto_archive(true, Some(now)).await.unwrap();
        assert_eq!(report.archived_count, 1);
        assert_eq!(report.released_worktrees, 1);
        assert_eq!(report.archived_task_ids, vec![clean_id.clone()]);

        // 验证：clean_id 已归档且 worktree 释放，但分支完整保留；受保护与未满期任务全部完好
        assert!(store.lock().unwrap().get_task(&clean_id).unwrap().archived_at.is_some());
        assert!(!clean_wt.exists(), "干净满期 worktree 必须被释放");
        assert!(engine.task_workspace_released(&clean_id).unwrap());
        assert!(git::branch_exists(repo_dir.path(), "devpulse/clean8d"), "分支必须保留可恢复");

        for (id, wt) in [
            (&dirty_id, &dirty_wt),
            (&untracked_id, &untracked_wt),
            (&pinned_id, &pinned_wt),
            (&running_id, &running_wt),
            (&recent_id, &recent_wt),
            (&detached_id, &detached_wt),
        ] {
            assert!(store.lock().unwrap().get_task(id).unwrap().archived_at.is_none(), "任务 {id} 不应被自动归档");
            assert!(wt.exists(), "任务 {id} 的工作区必须保留");
        }

        // 恢复已归档任务：从保留分支重建 worktree，且提交内容完整，且不会立刻再次被自动归档
        let restored = engine.unarchive_task(&clean_id).await.unwrap();
        assert!(restored.task.archived_at.is_none());
        assert!(restored.worktree_restored);
        assert!(clean_wt.is_dir());
        assert!(!engine.task_workspace_released(&clean_id).unwrap());
        assert_eq!(std::fs::read_to_string(clean_wt.join("feature.txt")).unwrap(), "committed change\n");

        let after_restore = engine.run_auto_archive(true, Some(ids::now_ms())).await.unwrap();
        assert_eq!(after_restore.archived_count, 0, "刚恢复的任务不应立刻再次被自动归档");
    }

    #[tokio::test]
    async fn manual_archive_releases_clean_worktree_and_preserves_dirty_or_inplace() {
        let data = TempDir::new("dp-aa-manual");
        let repo_dir = TempDir::new("dp-aa-manual-repo");
        init_repo(repo_dir.path());

        let store = Arc::new(Mutex::new(Store::open(data.path().join("devpulse.db")).unwrap()));
        let pid = store
            .lock()
            .unwrap()
            .add_project("demo", &repo_dir.path().to_string_lossy(), None)
            .unwrap()
            .project
            .id;
        let engine = Engine::new(store.clone(), data.path().to_path_buf(), Arc::new(|_| {}));
        let now = ids::now_ms();

        // 干净 worktree 手动归档：释放目录但保留分支，取消归档可恢复
        let (clean_id, clean_wt) = make_worktree_task(
            &engine,
            &pid,
            repo_dir.path(),
            "手动归档干净",
            "devpulse/manual-clean",
            TaskStatus::Done,
            false,
            now,
        );
        std::fs::write(clean_wt.join("m.txt"), "manual\n").unwrap();
        git::commit_all(&clean_wt, "feat: manual").unwrap();
        let res = engine.archive_task(&clean_id).await.unwrap();
        assert!(res.task.archived_at.is_some());
        assert!(res.worktree_released);
        assert!(!clean_wt.exists());
        assert!(git::branch_exists(repo_dir.path(), "devpulse/manual-clean"));

        let restored = engine.unarchive_task(&clean_id).await.unwrap();
        assert!(restored.worktree_restored);
        assert_eq!(std::fs::read_to_string(clean_wt.join("m.txt")).unwrap(), "manual\n");

        // 有未提交改动 worktree 手动归档：标记归档但绝对保留目录
        let (dirty_id, dirty_wt) = make_worktree_task(
            &engine,
            &pid,
            repo_dir.path(),
            "手动归档有改动",
            "devpulse/manual-dirty",
            TaskStatus::Done,
            false,
            now,
        );
        std::fs::write(dirty_wt.join("wip.txt"), "keep\n").unwrap();
        let res_dirty = engine.archive_task(&dirty_id).await.unwrap();
        assert!(res_dirty.task.archived_at.is_some());
        assert!(!res_dirty.worktree_released);
        assert!(dirty_wt.exists());
        assert_eq!(std::fs::read_to_string(dirty_wt.join("wip.txt")).unwrap(), "keep\n");

        // InPlace 模式自动归档绝不删除项目主目录
        let in_place_id = {
            let mut st = store.lock().unwrap();
            let d = st
                .create_task(&NewTask {
                    title: Some("直接改主目录".into()),
                    project_id: Some(pid.clone()),
                    in_place: true,
                    ..Default::default()
                })
                .unwrap();
            let tid = d.task.id.clone();
            let sid = d.sessions[0].id.clone();
            st.set_session_workspace(&sid, &repo_dir.path().to_string_lossy(), Some("main"), None)
                .unwrap();
            st.set_task_status(&tid, TaskStatus::Done).unwrap();
            st.set_task_last_activity_at(&tid, now - 10 * MS_PER_DAY).unwrap();
            tid
        };
        let r = engine.run_auto_archive(true, Some(now)).await.unwrap();
        assert!(r.archived_task_ids.contains(&in_place_id));
        assert_eq!(r.released_worktrees, 0);
        assert!(repo_dir.path().join("README.md").is_file(), "主仓库目录绝不能被删除");
    }

    #[tokio::test]
    async fn orphans_are_kept_whenever_git_state_is_unknown() {
        let (data, code) = (TempDir::new("dp-orphan"), TempDir::new("dp-orphan-src"));
        let repo = code.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        init_repo(&repo);
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), data.path().to_path_buf(), Arc::new(|_| {}));
        let pid = store.lock().unwrap().add_project("p", &repo.to_string_lossy(), None).unwrap().project.id;
        let make = |b: &str| make_worktree_task(&engine, &pid, &repo, b, b, TaskStatus::Done, false, 1);

        // 主仓库被移走后删除任务：无法确认状态，目录保留并记下原因
        let (tid, dirty) = make("dirty");
        std::fs::write(dirty.join("未提交.txt"), "重要").unwrap();
        let wt = data.path().join("worktrees");
        std::fs::create_dir_all(wt.join("empty")).unwrap();
        std::fs::create_dir_all(wt.join("clone")).unwrap();
        init_repo(&wt.join("clone"));
        let moved = code.path().join("moved");
        std::fs::rename(&repo, &moved).unwrap();
        let kept = engine.delete_task(&tid).await.unwrap().unwrap();
        assert!(kept.contains("已保留目录"), "{kept}");

        let status = engine.worktree_quota_status().await.unwrap();
        let entry = status.entries.iter().find(|e| e.path.ends_with("dirty")).unwrap();
        assert!(entry.orphan && !entry.reclaimable, "{entry:?}");
        assert!(entry.title.contains("已删除任务「dirty」"), "{entry:?}");
        assert!(entry.protected_reason.as_deref().unwrap().contains("删除任务时"), "{entry:?}");

        // 超出数量上限也只清空目录；独立仓库可能有未推送提交，同样保留
        let report = engine.enforce_worktree_quota_with_bytes(1, 0, 1, 50).await.unwrap();
        assert_eq!(report.cleaned_count, 1, "{report:?}");
        assert!(dirty.join("未提交.txt").is_file() && wt.join("clone").is_dir() && !wt.join("empty").exists());
        assert!(!engine.try_remove_orphan_worktree(&wt, &dirty).await.unwrap());

        // 仓库放回后按真实状态判断：有改动保留，干净的可清理
        std::fs::rename(&moved, &repo).unwrap();
        assert!(!engine.try_remove_orphan_worktree(&wt, &dirty).await.unwrap());
        std::fs::remove_file(dirty.join("未提交.txt")).unwrap();
        assert!(engine.try_remove_orphan_worktree(&wt, &dirty).await.unwrap());
    }

    #[tokio::test]
    async fn worktree_quota_enforces_disk_limit_count_cap_batch_limit_and_protections() {
        let data = TempDir::new("dp-wt-quota");
        let repo_dir = TempDir::new("dp-wt-quota-repo");
        init_repo(repo_dir.path());

        let store = Arc::new(Mutex::new(Store::open(data.path().join("devpulse.db")).unwrap()));
        let pid = store
            .lock()
            .unwrap()
            .add_project("demo", &repo_dir.path().to_string_lossy(), None)
            .unwrap()
            .project
            .id;
        let engine = Engine::new(store.clone(), data.path().to_path_buf(), Arc::new(|_| {}));

        // 校验默认配额与清理上限参数校验
        let def = engine.settings();
        assert_eq!(def.worktree_quota_mb, DEFAULT_WORKTREE_QUOTA_MB);
        assert_eq!(def.worktree_max_count, DEFAULT_WORKTREE_MAX_COUNT);
        assert!(def.worktree_auto_clean_enabled);
        assert_eq!(def.worktree_auto_clean_limit, DEFAULT_WORKTREE_AUTO_CLEAN_LIMIT);

        let mut bad = EngineSettings::default();
        bad.worktree_quota_mb = 64; // 小于 256MB 且非 0
        assert!(engine.save_settings(&bad).is_err());
        bad.worktree_quota_mb = 0; // 0 表示不限制，合法
        bad.worktree_auto_clean_limit = 0; // 0 不合法
        assert!(engine.save_settings(&bad).is_err());
        bad.worktree_auto_clean_limit = 5;
        bad.worktree_max_count = 501; // 超出 500 上限
        assert!(engine.save_settings(&bad).is_err());

        let now = ids::now_ms();
        let day = MS_PER_DAY;
        let payload = "x".repeat(40 * 1024); // 40 KB 已提交文件

        // 1) 最旧的干净 worktree
        let (old1_id, old1_wt) = make_worktree_task(
            &engine,
            &pid,
            repo_dir.path(),
            "最旧任务1",
            "devpulse/q-old1",
            TaskStatus::Done,
            false,
            now - 5 * day,
        );
        std::fs::write(old1_wt.join("blob.txt"), &payload).unwrap();
        git::commit_all(&old1_wt, "feat: blob 1").unwrap();

        // 2) 次旧的干净 worktree
        let (old2_id, old2_wt) = make_worktree_task(
            &engine,
            &pid,
            repo_dir.path(),
            "次旧任务2",
            "devpulse/q-old2",
            TaskStatus::Done,
            false,
            now - 4 * day,
        );
        std::fs::write(old2_wt.join("blob.txt"), &payload).unwrap();
        git::commit_all(&old2_wt, "feat: blob 2").unwrap();

        // 3) 有未提交改动的旧 worktree（受保护，绝不清理）
        let (dirty_id, dirty_wt) = make_worktree_task(
            &engine,
            &pid,
            repo_dir.path(),
            "有改动任务",
            "devpulse/q-dirty",
            TaskStatus::Done,
            false,
            now - 10 * day,
        );
        std::fs::write(dirty_wt.join("wip.txt"), &payload).unwrap();

        // 4) 较新的干净 worktree
        let (fresh_id, fresh_wt) = make_worktree_task(
            &engine,
            &pid,
            repo_dir.path(),
            "较新任务3",
            "devpulse/q-fresh",
            TaskStatus::Done,
            false,
            now - day,
        );
        std::fs::write(fresh_wt.join("blob.txt"), &payload).unwrap();
        git::commit_all(&fresh_wt, "feat: blob 3").unwrap();

        // 场景 A：按磁盘配额清理且受单次清理上限 clean_limit=1 约束
        let status_before = engine.worktree_quota_status().await.unwrap();
        assert_eq!(status_before.worktree_count, 4);
        assert_eq!(status_before.reclaimable_count, 3);
        let tight_quota_bytes = 60 * 1024; // 约 60KB，远小于 4 个 worktree 总占用

        let r1 = engine
            .enforce_worktree_quota_with_bytes(1, tight_quota_bytes, 0, 1)
            .await
            .unwrap();
        assert_eq!(r1.cleaned_count, 1);
        assert!(r1.hit_clean_limit, "仍超配额且触达单次清理上限 1 时应标记 hit_clean_limit");
        assert_eq!(r1.cleaned_task_ids, vec![old1_id.clone()]);
        assert!(!old1_wt.exists());
        assert!(git::branch_exists(repo_dir.path(), "devpulse/q-old1"), "分支必须保留");
        assert!(old2_wt.exists());
        assert!(dirty_wt.exists());
        assert!(fresh_wt.exists());

        // 场景 B：按数量上限 max_count=2 清理（当前剩 3 个：dirty + old2 + fresh -> 清理次旧的 old2，保留 dirty 与 fresh）
        let r2 = engine
            .enforce_worktree_quota_with_bytes(0, 0, 2, 10)
            .await
            .unwrap();
        assert_eq!(r2.cleaned_count, 1);
        assert!(!r2.hit_clean_limit);
        assert_eq!(r2.cleaned_task_ids, vec![old2_id.clone()]);
        assert!(!old2_wt.exists());
        assert!(dirty_wt.exists(), "脏工作区绝不被配额清理误删");
        assert!(fresh_wt.exists(), "数量达标后停止清理，保留较新工作区");
        assert!(store.lock().unwrap().get_task(&dirty_id).unwrap().archived_at.is_none());
        assert!(store.lock().unwrap().get_task(&fresh_id).unwrap().archived_at.is_none());

        // 场景 C：被配额清理释放的 old1 可随时取消归档并从保留分支完整恢复
        let restored = engine.unarchive_task(&old1_id).await.unwrap();
        assert!(restored.worktree_restored);
        assert_eq!(std::fs::read_to_string(old1_wt.join("blob.txt")).unwrap(), payload);
    }
}
