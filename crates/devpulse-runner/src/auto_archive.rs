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
use crate::git;

pub const DEFAULT_AUTO_ARCHIVE_DAYS: u32 = 7;
pub const MIN_AUTO_ARCHIVE_DAYS: u32 = 1;
pub const MAX_AUTO_ARCHIVE_DAYS: u32 = 365;
const MS_PER_DAY: i64 = 86_400_000;

pub fn clamp_auto_archive_days(days: u32) -> u32 {
    if days == 0 {
        DEFAULT_AUTO_ARCHIVE_DAYS
    } else {
        days.clamp(MIN_AUTO_ARCHIVE_DAYS, MAX_AUTO_ARCHIVE_DAYS)
    }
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

struct TaskSnapshot {
    task: Task,
    project_name: Option<String>,
    project_root: Option<PathBuf>,
    session: Session,
    db_busy: bool,
    rt_busy: bool,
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
                let rt_busy = self.is_task_runtime_busy(&task.id);
                list.push(TaskSnapshot {
                    task,
                    project_name,
                    project_root,
                    session,
                    db_busy,
                    rt_busy,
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
}
