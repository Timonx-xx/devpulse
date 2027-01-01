//! 同题赛马：同一需求、同一基线提交，2–4 路 Agent 各自在独立工作区完成，由用户横评后选优合并。
//!
//! 不做 AI 裁判：这里只汇总可核对的事实（改动、耗时、Token、测试命令退出码、偏离检查），胜者一律由用户点选。
//! 落选方案清理前先把未提交改动提交到各自分支，工作区目录释放后仍可从分支找回。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use devpulse_core::model::{NewTask, Session, Task, TaskStatus, TitleSource, TurnStatus, WorkspaceMode};
use devpulse_core::store::jobs::{JobStatus, TaskJob};
use devpulse_core::store::race::{MAX_CONTESTANTS, MIN_CONTESTANTS, NewRaceEntry, NewRaceGroup, RaceEntry, RaceGroup};
use serde::{Deserialize, Serialize};

use crate::engine::{DispatchInput, Engine, EngineError, EngineEvent, Result, auto_title};
use crate::{agents, git};

/// 同一 Agent 的多路依次错开启动，避免同时读写它自己的本机配置。
const SAME_ENGINE_STAGGER: Duration = Duration::from_millis(250);
const SNAPSHOT_MESSAGE: &str = "chore(race): snapshot discarded attempt before worktree cleanup";
const TEST_COMMANDS: [&str; 20] = [
    "cargo test", "cargo nextest", "npm test", "npm run test", "pnpm test", "pnpm run test", "yarn test", "bun test",
    "vitest", "jest", "playwright test", "pytest", "unittest", "go test", "mvn test", "gradle test", "gradlew test",
    "dotnet test", "swift test", "make test",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContestantSpec {
    pub engine: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateRaceRequest {
    pub input: NewTask,
    pub first: DispatchInput,
    pub contestants: Vec<ContestantSpec>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RaceEntryScorecard {
    pub ordinal: i64,
    pub task_id: String,
    pub engine: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub disposition: String,
    pub task_status: TaskStatus,
    pub turn_status: Option<TurnStatus>,
    /// 回合进行中，或尚未启动首轮
    pub busy: bool,
    pub branch: Option<String>,
    /// 工作区目录仍在（未被清场释放）
    pub cwd_exists: bool,
    pub archived: bool,
    /// 已结束回合的累计用时
    pub elapsed_ms: i64,
    /// 进行中回合的开始时间，界面据此继续计时
    pub running_since: Option<i64>,
    pub total_tokens: i64,
    pub changed_files: usize,
    pub additions: i64,
    pub deletions: i64,
    pub dirty_count: usize,
    /// 按每条测试命令最近一次的退出结果统计
    pub test_passed: usize,
    pub test_failed: usize,
    pub drift_status: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RaceGroupDetail {
    pub group: RaceGroup,
    pub entries: Vec<RaceEntryScorecard>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RaceFileCell {
    pub ordinal: i64,
    pub status: String,
    pub additions: i64,
    pub deletions: i64,
    pub binary: bool,
}

/// 各路改动文件的并集；`cells` 只含改动过该文件的参赛路。
#[derive(Debug, Clone, Serialize)]
pub struct RaceFileRow {
    pub path: String,
    pub cells: Vec<RaceFileCell>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RaceKept {
    pub task_id: String,
    pub ordinal: i64,
    pub reason: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct RaceCleanupReport {
    /// 已归档的落选方案数
    pub cleaned: usize,
    /// 其中先提交了快照的方案数
    pub snapshots: usize,
    pub kept: Vec<RaceKept>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RaceUndoResult {
    pub detail: RaceGroupDetail,
    pub message: String,
    /// 未能恢复工作区的方案说明
    pub warnings: Vec<String>,
}

/// 一路方案的取数位置：工作区还在就读目录，已释放则读保留的分支。
struct Lane {
    entry: RaceEntry,
    base: String,
    at: LaneAt,
}

enum LaneAt {
    Dir(PathBuf),
    Branch { repo: PathBuf, branch: String },
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn invalid(msg: impl Into<String>) -> EngineError {
    EngineError::Invalid(msg.into())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| invalid(format!("后台处理中断：{e}")))?
}

fn is_test_command(command: &str) -> bool {
    TEST_COMMANDS.iter().any(|t| {
        command.match_indices(t).any(|(i, _)| {
            let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && !matches!(c, '-' | '_'));
            edge(command[..i].chars().next_back()) && edge(command[i + t.len()..].chars().next())
        })
    })
}

/// 每条测试命令只看最近一次结果：先失败后修好算通过。`jobs` 按开始时间倒序。
fn test_results(jobs: &[TaskJob]) -> (usize, usize) {
    let mut latest: BTreeMap<&str, bool> = BTreeMap::new();
    for j in jobs.iter().filter(|j| j.kind == "command" && is_test_command(&j.command)) {
        let ok = match (j.status, j.exit_code) {
            (JobStatus::Completed, None | Some(0)) => true,
            (JobStatus::Completed | JobStatus::Failed, _) => false,
            _ => continue,
        };
        latest.entry(j.command.trim()).or_insert(ok);
    }
    let passed = latest.values().filter(|ok| **ok).count();
    (passed, latest.len() - passed)
}

impl Lane {
    fn stat(&self) -> Result<Vec<git::FileStat>> {
        Ok(match &self.at {
            LaneAt::Dir(d) => git::diff_stat(d, &self.base)?,
            LaneAt::Branch { repo, branch } => git::diff_stat_range(repo, &self.base, branch)?,
        })
    }

    fn file_diff(&self, path: &str) -> Result<String> {
        Ok(match &self.at {
            LaneAt::Dir(d) => git::diff_file(d, &self.base, path)?,
            LaneAt::Branch { repo, branch } => git::diff_file_range(repo, &self.base, branch, path)?,
        })
    }
}

/// `root` 内的相对路径对应的真实位置；经符号链接跳出目录的一律拒绝。
fn inside(root: &Path, rel: &str) -> Result<PathBuf> {
    git::validate_rel_diff_path(rel)?;
    let root = std::fs::canonicalize(root).map_err(|e| invalid(format!("工作区不可用：{e}")))?;
    let full = root.join(rel);
    let mut parent = full.parent();
    while let Some(p) = parent {
        if let Ok(real) = std::fs::canonicalize(p) {
            if real.starts_with(&root) {
                return Ok(full);
            }
            break;
        }
        parent = p.parent();
    }
    Err(invalid("该路径指向工作区之外，不能带入"))
}

/// 把落选工作区的未提交改动提交到它自己的分支。返回是否产生了快照；无法完整保存时报错并保留现场。
fn snapshot_worktree(cwd: &Path) -> Result<bool> {
    let state = git::inspect_worktree(cwd)?;
    if state.in_progress_op {
        return Err(invalid("有进行中的合并或变基"));
    }
    if state.branch.is_none() {
        return Err(invalid("当前不在任何分支上，提交后无法找回"));
    }
    if state.clean {
        return Ok(false);
    }
    git::run(cwd, &["add", "-A"])?;
    let res = (|| -> Result<()> {
        // 嵌套仓库只会记成一个指针，内容不会进入快照
        let staged = git::run(cwd, &["diff", "--cached", "--raw", "--no-renames"])?;
        if staged.lines().any(|l| l.split_whitespace().nth(1) == Some("160000")) {
            return Err(invalid("包含嵌套的 Git 仓库，其内容无法存入快照"));
        }
        let mut args = vec!["-c", "core.hooksPath=.devpulse-no-hooks", "-c", "commit.gpgsign=false"];
        if git::run(cwd, &["config", "user.email"]).map_or(true, |s| s.trim().is_empty()) {
            args.extend(["-c", "user.name=DevPulse", "-c", "user.email=devpulse@localhost"]);
        }
        args.extend(["commit", "-q", "--no-verify", "-m", SNAPSHOT_MESSAGE]);
        git::run(cwd, &args)?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = git::run(cwd, &["reset", "-q"]);
        return Err(e);
    }
    if !git::inspect_worktree(cwd)?.clean {
        return Err(invalid("快照后仍有未提交改动"));
    }
    Ok(true)
}

fn take_file(from: &Lane, target: &Path, path: &str) -> Result<()> {
    let dst = inside(target, path)?;
    if !git::run(target, &["status", "--porcelain", "--untracked-files=all", "--", path])?.trim().is_empty() {
        return Err(invalid(format!("{path} 在目标方案里还有未提交的改动，请先提交或放弃后再带入")));
    }
    let io = |e: std::io::Error| invalid(format!("带入 {path} 失败：{e}"));
    let is_link = |p: &Path| p.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink());
    if is_link(&dst) {
        return Err(invalid("目标是符号链接，不能带入"));
    }
    let remove = |dst: &Path| if dst.is_file() { std::fs::remove_file(dst).map_err(io) } else { Ok(()) };
    match &from.at {
        LaneAt::Dir(d) => {
            let src = inside(d, path)?;
            if is_link(&src) || src.is_dir() {
                return Err(invalid("只能带入普通文件"));
            }
            if !src.exists() {
                return remove(&dst);
            }
            if let Some(p) = dst.parent() {
                std::fs::create_dir_all(p).map_err(io)?;
            }
            std::fs::copy(&src, &dst).map_err(io)?;
        }
        LaneAt::Branch { repo, branch } => {
            let entry = git::run(repo, &["ls-tree", branch, "--", path])?;
            match entry.split_whitespace().next() {
                None => return remove(&dst),
                Some("100644" | "100755") => {
                    git::run(target, &["restore", &format!("--source={branch}"), "--worktree", "--", path])?;
                }
                Some(_) => return Err(invalid("只能带入普通文件")),
            }
        }
    }
    Ok(())
}

impl Engine {
    // ------------------------------------------------------------ 发车

    /// 锁定同一基线提交，为每路建好独立工作区后并发启动。任何一路准备失败都整体撤回，不留半场。
    pub async fn race_create(self: &Arc<Self>, req: CreateRaceRequest) -> Result<RaceGroupDetail> {
        let CreateRaceRequest { mut input, first, contestants } = req;
        let prompt = first.text.trim().to_string();
        if prompt.is_empty() {
            return Err(invalid("请输入任务内容"));
        }
        if !(MIN_CONTESTANTS..=MAX_CONTESTANTS).contains(&contestants.len()) {
            return Err(invalid(format!("赛马需要 {MIN_CONTESTANTS}–{MAX_CONTESTANTS} 路参赛")));
        }
        let clean = |v: &Option<String>| v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        let contestants: Vec<ContestantSpec> = contestants
            .iter()
            .map(|c| ContestantSpec { engine: c.engine.trim().to_lowercase(), model: clean(&c.model), effort: clean(&c.effort) })
            .collect();
        for c in &contestants {
            if agents::resolve_config(&lock(self.store()), &c.engine).is_none() {
                return Err(invalid(format!("未找到 Agent 配置：{}", c.engine)));
            }
        }
        let title = clean(&input.title).unwrap_or_else(|| auto_title(&prompt));
        let auto_named = clean(&input.title).is_none();
        input.title = Some(title.clone());
        input.in_place = false;

        let _gate = self.race_gate.lock().await;
        let repo = match (&input.project_id, input.scratch) {
            (Some(pid), false) => lock(self.store()).get_project(pid)?.local_path.filter(|p| !p.trim().is_empty()).map(PathBuf::from),
            _ => None,
        };
        let base_commit = match &repo {
            None => None,
            Some(root) => {
                let (me, root, base_ref) = (self.clone(), root.clone(), clean(&input.base_ref));
                Some(
                    blocking(move || {
                        let pre = me.preflight_worktree(&root);
                        if !pre.supported {
                            let why = pre.reason.unwrap_or_else(|| "当前仓库不支持独立工作区".into());
                            return Err(invalid(format!("赛马需要为每路建立独立工作区：{why}")));
                        }
                        let rev = base_ref.as_deref().unwrap_or("HEAD");
                        git::valid_ref_name(rev)?;
                        git::resolve_commit(&root, rev).map_err(|_| invalid(format!("找不到基准 {rev}，请先获取远端或改用当前分支")))
                    })
                    .await?,
                )
            }
        };

        let mut lanes: Vec<(Task, Session)> = Vec::new();
        let prepared = async {
            for c in &contestants {
                let d = lock(self.store()).create_task(&NewTask { engine: Some(c.engine.clone()), ..input.clone() })?;
                let task = if auto_named {
                    lock(self.store()).rename_task(&d.task.id, &title, TitleSource::Auto)?
                } else {
                    d.task
                };
                let session = d.sessions.last().cloned().ok_or_else(|| invalid("会话创建失败"))?;
                lanes.push((task.clone(), session.clone()));
                let (me, base, t) = (self.clone(), base_commit.clone(), task.clone());
                blocking(move || me.prepare_workspace(&t, &session, base.as_deref())).await?;
                let ready = lock(self.store()).current_session(&task.id)?;
                // 建工作区失败时单任务会退回直接改原目录，赛马不能接受
                if repo.is_some() && (ready.workspace_mode != WorkspaceMode::Worktree || ready.base_commit != base_commit) {
                    return Err(invalid("未能为每路都建立同一基线的独立工作区，已撤回本次赛马"));
                }
            }
            let space_id = lanes[0].0.space_id.clone();
            let entries: Vec<NewRaceEntry> = lanes
                .iter()
                .zip(&contestants)
                .map(|((t, _), c)| NewRaceEntry {
                    task_id: t.id.clone(),
                    engine: c.engine.clone(),
                    model: c.model.clone(),
                    effort: c.effort.clone(),
                })
                .collect();
            Ok(lock(self.store()).create_race(
                NewRaceGroup {
                    space_id,
                    project_id: input.project_id.clone().filter(|_| !input.scratch),
                    title: title.clone(),
                    prompt,
                    base_ref: clean(&input.base_ref),
                    base_commit: base_commit.clone(),
                    scratch: input.scratch,
                    read_only_start: first.read_only,
                },
                &entries,
            )?)
        }
        .await;
        let group = match prepared {
            Ok(g) => g,
            Err(e) => {
                self.race_rollback(&lanes, repo.as_deref(), base_commit.as_deref()).await;
                return Err(e);
            }
        };
        drop(_gate);

        self.emit_race(&group);
        for (i, ((task, session), c)) in lanes.into_iter().zip(&contestants).enumerate() {
            let same = contestants[..i].iter().filter(|p| p.engine == c.engine).count() as u32;
            let first = DispatchInput {
                agent: Some(c.engine.clone()),
                model: c.model.clone(),
                effort: c.effort.clone(),
                ..first.clone()
            };
            self.emit_task(&task.id);
            self.arm_prep_watchdog(&task.id, &session.id);
            let me = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(SAME_ENGINE_STAGGER * same).await;
                // 错峰等待期间可能已被停止或删除
                if lock(me.store()).get_task(&task.id).is_ok_and(|t| t.status == TaskStatus::Active) {
                    let _ = me.dispatch_first(&task.id, &session.id, first).await;
                }
            });
        }
        self.race_detail(&group.id).await
    }

    async fn race_rollback(self: &Arc<Self>, lanes: &[(Task, Session)], repo: Option<&Path>, base: Option<&str>) {
        for (task, _) in lanes {
            let branch = lock(self.store())
                .current_session(&task.id)
                .ok()
                .filter(|s| s.workspace_mode == WorkspaceMode::Worktree)
                .and_then(|s| s.branch);
            let _ = self.delete_task(&task.id).await;
            // 只删刚建出来、仍停在基线上的分支
            if let (Some(repo), Some(base), Some(br)) = (repo, base, branch)
                && git::resolve_commit(repo, &br).is_ok_and(|c| c == base)
            {
                let _ = git::run(repo, &["branch", "-D", &br]);
            }
        }
    }

    // ------------------------------------------------------------ 进度与通知

    fn emit_race(&self, g: &RaceGroup) {
        self.emit_public(EngineEvent::RaceUpdated { race_id: g.id.clone(), status: g.status.clone() });
    }

    /// 按各路真实状态校正整场进度，返回刚刚变为「全部停下」的赛马。
    fn race_sync_progress(&self, race_id: &str) -> Option<RaceGroup> {
        let mut s = lock(self.store());
        let g = s.get_race(race_id).ok().filter(RaceGroup::is_open)?;
        let entries = s.race_entries(race_id).ok()?;
        let ready = !entries.is_empty()
            && entries.iter().all(|e| {
                !s.is_task_busy(&e.task_id).unwrap_or(true) && s.get_task(&e.task_id).map_or(true, |t| t.status != TaskStatus::Active)
            });
        let changed = s.set_race_progress(&g.id, ready).unwrap_or(false);
        let g = s.get_race(race_id).ok()?;
        drop(s);
        if changed {
            self.emit_race(&g);
        }
        (changed && ready).then_some(g)
    }

    /// 参赛任务停下后调用：全部停下时只发一条汇总通知。返回该任务是否属于未决赛马（其单独通知应省略）。
    pub(crate) fn race_lane_settled(&self, task_id: &str) -> bool {
        let entry = {
            let s = lock(self.store());
            if !s.is_open_race_task(task_id).unwrap_or(false) {
                return false;
            }
            s.race_entry_of_task(task_id).ok().flatten()
        };
        let Some(entry) = entry else { return false };
        if let Some(g) = self.race_sync_progress(&entry.race_id) {
            let (total, failed) = {
                let s = lock(self.store());
                let entries = s.race_entries(&g.id).unwrap_or_default();
                let failed = entries.iter().filter(|e| last_turn_status(&s, &e.task_id).is_some_and(|t| t != TurnStatus::Completed)).count();
                (entries.len(), failed)
            };
            let all_failed = g.status == "all_failed";
            let title = if all_failed {
                format!("同题赛马 {total} 路全部失败")
            } else {
                format!("同题赛马已完成（{}/{total}），对比选优", total - failed)
            };
            let body = if all_failed {
                format!("{}：没有可选的方案，请查看原因后重试或结束赛马", g.title)
            } else if failed > 0 { format!("{}：{failed} 路未正常完成", g.title) } else { g.title.clone() };
            self.emit_public(EngineEvent::notify(task_id.to_string(), title, body, if all_failed { "error" } else if failed > 0 { "warn" } else { "success" }));
        }
        true
    }

    /// 追问或重试让某一路重新运行后，整场回到进行中。
    pub(crate) fn race_lane_dispatched(&self, task_id: &str) {
        let race = {
            let s = lock(self.store());
            if !s.is_open_race_task(task_id).unwrap_or(false) {
                return;
            }
            s.race_entry_of_task(task_id).ok().flatten().map(|e| e.race_id)
        };
        if let Some(id) = race {
            self.race_sync_progress(&id);
        }
    }

    /// 参赛任务被删除后：剩余不足两路时比赛不再成立，余下的恢复为普通任务。
    pub(crate) fn race_lane_removed(&self, race_id: &str) {
        let left = lock(self.store()).race_entries(race_id).map_or(0, |v| v.len());
        let open = lock(self.store()).get_race(race_id).is_ok_and(|g| g.is_open());
        if !open {
            return;
        }
        if left < MIN_CONTESTANTS {
            let g = lock(self.store()).abandon_race(race_id);
            if let Ok(g) = g {
                self.emit_race(&g);
            }
        } else {
            self.race_sync_progress(race_id);
        }
    }

    // ------------------------------------------------------------ 查看与对比

    pub async fn race_detail(self: &Arc<Self>, race_id: &str) -> Result<RaceGroupDetail> {
        self.race_sync_progress(race_id);
        let (me, id) = (self.clone(), race_id.to_string());
        blocking(move || me.race_detail_sync(&id)).await
    }

    fn race_detail_sync(&self, race_id: &str) -> Result<RaceGroupDetail> {
        let (group, entries) = {
            let s = lock(self.store());
            (s.get_race(race_id)?, s.race_entries(race_id)?)
        };
        let cards = std::thread::scope(|sc| {
            let hs: Vec<_> = entries.into_iter().map(|e| sc.spawn(|| self.race_scorecard(&group, e))).collect();
            hs.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(invalid("读取参赛方案失败")))).collect::<Result<Vec<_>>>()
        })?;
        Ok(RaceGroupDetail { group, entries: cards })
    }

    fn race_scorecard(&self, group: &RaceGroup, e: RaceEntry) -> Result<RaceEntryScorecard> {
        let (task, session, turns, usage, jobs, drift, busy) = {
            let s = lock(self.store());
            let task = s.get_task(&e.task_id)?;
            let busy = s.is_task_busy(&e.task_id)? || task.status == TaskStatus::Active;
            (
                task,
                s.current_session(&e.task_id)?,
                s.race_lane_turns(&e.task_id)?,
                s.race_lane_tokens(&e.task_id)?,
                s.jobs_of_task(&e.task_id)?,
                s.latest_drift_report(&e.task_id)?,
                busy,
            )
        };
        let cwd = session.cwd.as_deref().map(PathBuf::from).filter(|p| p.is_dir());
        let (test_passed, test_failed) = test_results(&jobs);
        let files = self.race_lane(group, &e).ok().and_then(|l| l.stat().ok()).unwrap_or_default();
        let dirty_count = match &cwd {
            Some(d) if session.base_commit.is_some() => git::inspect_worktree(d).map_or(0, |w| w.dirty_count),
            _ => 0,
        };
        Ok(RaceEntryScorecard {
            ordinal: e.ordinal,
            task_id: e.task_id,
            engine: e.engine,
            model: e.model,
            effort: e.effort,
            disposition: e.disposition,
            task_status: task.status,
            turn_status: turns.last().map(|t| t.0),
            busy,
            branch: session.branch,
            cwd_exists: cwd.is_some(),
            archived: task.archived_at.is_some(),
            elapsed_ms: turns.iter().filter_map(|(_, a, b)| Some(((*b)? - (*a)?).max(0))).sum(),
            running_since: turns.last().filter(|(_, _, end)| busy && end.is_none()).and_then(|(_, a, _)| *a),
            total_tokens: usage,
            changed_files: files.len(),
            additions: files.iter().map(|f| f.additions).sum(),
            deletions: files.iter().map(|f| f.deletions).sum(),
            dirty_count,
            test_passed,
            test_failed,
            drift_status: drift.map(|d| d.overall_status),
        })
    }

    fn race_lane(&self, group: &RaceGroup, entry: &RaceEntry) -> Result<Lane> {
        let s = lock(self.store());
        let session = s.current_session(&entry.task_id)?;
        let base = group
            .base_commit
            .clone()
            .or(session.base_commit)
            .ok_or_else(|| invalid("这路没有 Git 基线，无法对比改动"))?;
        let at = match session.cwd.map(PathBuf::from).filter(|p| p.is_dir()) {
            Some(d) => LaneAt::Dir(d),
            None => {
                let repo = group.project_id.as_deref().and_then(|p| s.get_project(p).ok()).and_then(|p| p.local_path);
                match (repo, session.branch) {
                    (Some(repo), Some(branch)) => LaneAt::Branch { repo: repo.into(), branch },
                    _ => return Err(invalid("这路的工作目录已不存在")),
                }
            }
        };
        Ok(Lane { entry: entry.clone(), base, at })
    }

    fn race_lane_of(&self, group: &RaceGroup, task_id: &str) -> Result<Lane> {
        let entry = lock(self.store()).race_entries(&group.id)?.into_iter().find(|e| e.task_id == task_id);
        self.race_lane(group, &entry.ok_or_else(|| invalid("该任务不属于这场赛马"))?)
    }

    /// 各路相对同一基线的改动文件并集。
    pub fn race_compare_files(&self, race_id: &str) -> Result<Vec<RaceFileRow>> {
        let (group, entries) = {
            let s = lock(self.store());
            (s.get_race(race_id)?, s.race_entries(race_id)?)
        };
        let mut rows: BTreeMap<String, Vec<RaceFileCell>> = BTreeMap::new();
        for e in &entries {
            let Ok(lane) = self.race_lane(&group, e) else { continue };
            for f in lane.stat()? {
                rows.entry(f.path).or_default().push(RaceFileCell {
                    ordinal: lane.entry.ordinal,
                    status: f.status,
                    additions: f.additions,
                    deletions: f.deletions,
                    binary: f.binary,
                });
            }
        }
        Ok(rows.into_iter().map(|(path, cells)| RaceFileRow { path, cells }).collect())
    }

    pub fn race_file_diff(&self, race_id: &str, task_id: &str, path: &str) -> Result<String> {
        let group = lock(self.store()).get_race(race_id)?;
        self.race_lane_of(&group, task_id)?.file_diff(path)
    }

    /// 把 `from` 方案的单个文件原样带入 `to` 的工作区，留作未提交改动供用户审阅。
    pub async fn race_take_file(self: &Arc<Self>, race_id: &str, from: &str, to: &str, path: &str) -> Result<()> {
        let _gate = self.lock_workspace_exclusive().await;
        let group = lock(self.store()).get_race(race_id)?;
        if from == to {
            return Err(invalid("请选择另一路方案"));
        }
        if self.race_lane_busy(to)? {
            return Err(invalid("目标方案还在运行，请等它停下再带入"));
        }
        let (from, target) = (self.race_lane_of(&group, from)?, self.race_lane_of(&group, to)?);
        let LaneAt::Dir(dir) = target.at else {
            return Err(invalid("目标方案的工作区已释放，请先恢复"));
        };
        let p = path.to_string();
        blocking(move || take_file(&from, &dir, &p)).await?;
        self.emit_task(to);
        Ok(())
    }

    fn race_lane_busy(&self, task_id: &str) -> Result<bool> {
        Ok(self.is_task_runtime_busy(task_id) || lock(self.store()).is_task_busy(task_id)?)
    }

    // ------------------------------------------------------------ 选优、清场与撤销

    /// 记录用户选定的胜者。`target_branch` 非空表示胜者已合入该分支，会先核对确实已合入。
    pub async fn race_pick_winner(
        self: &Arc<Self>,
        race_id: &str,
        winner: &str,
        target_branch: Option<String>,
        undo_ref: Option<String>,
    ) -> Result<RaceGroupDetail> {
        if self.race_lane_busy(winner)? {
            return Err(invalid("这路还在运行，请等它停下再选定"));
        }
        let (repo, branch) = self.race_repo_branch(race_id, winner)?;
        let target = target_branch.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        if let Some(target) = target.clone() {
            let (Some(repo), Some(branch)) = (repo, branch) else {
                return Err(invalid("这场赛马没有可合并的分支"));
            };
            blocking(move || {
                git::valid_ref_name(&target)?;
                git::run(&repo, &["merge-base", "--is-ancestor", &branch, &target])
                    .map(|_| ())
                    .map_err(|_| invalid(format!("{branch} 尚未合入 {target}，不能记为已合并")))
            })
            .await?;
        }
        let g = lock(self.store()).pick_race_winner(race_id, winner, target.is_some(), target.as_deref(), undo_ref.as_deref())?;
        self.emit_race(&g);
        self.race_detail(race_id).await
    }

    fn race_repo_branch(&self, race_id: &str, task_id: &str) -> Result<(Option<PathBuf>, Option<String>)> {
        let s = lock(self.store());
        let g = s.get_race(race_id)?;
        let repo = g.project_id.as_deref().and_then(|p| s.get_project(p).ok()).and_then(|p| p.local_path).map(PathBuf::from);
        Ok((repo, s.current_session(task_id)?.branch))
    }

    /// 归档全部落选方案并释放工作区：未提交改动先提交到各自分支，无法完整保存的保留原样并说明原因。
    pub async fn race_cleanup_losers(self: &Arc<Self>, race_id: &str) -> Result<RaceCleanupReport> {
        let (group, entries) = {
            let s = lock(self.store());
            (s.get_race(race_id)?, s.race_entries(race_id)?)
        };
        if !matches!(group.status.as_str(), "merged" | "picked") {
            return Err(invalid("请先选定胜者，再清理落选方案"));
        }
        let mut report = RaceCleanupReport::default();
        for e in entries.into_iter().filter(|e| e.disposition == "discarded") {
            match self.race_retire(&e.task_id).await {
                Ok(snap) => {
                    report.cleaned += 1;
                    report.snapshots += usize::from(snap);
                }
                Err(err) => report.kept.push(RaceKept { task_id: e.task_id, ordinal: e.ordinal, reason: err.to_string() }),
            }
        }
        if report.kept.is_empty() {
            lock(self.store()).mark_race_losers_cleaned(race_id)?;
        }
        self.emit_race(&group);
        Ok(report)
    }

    async fn race_retire(self: &Arc<Self>, task_id: &str) -> Result<bool> {
        if lock(self.store()).get_task(task_id)?.archived_at.is_some() {
            let s = lock(self.store()).current_session(task_id)?;
            if s.cwd.is_none_or(|c| !Path::new(&c).is_dir()) {
                return Ok(false);
            }
        }
        if self.race_lane_busy(task_id)? {
            let _ = self.interrupt(task_id).await;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
            while self.race_lane_busy(task_id)? {
                if tokio::time::Instant::now() >= deadline {
                    return Err(invalid("仍在运行，请先停止"));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        self.stop_side_chats_of_task(task_id).await;
        let session = lock(self.store()).current_session(task_id)?;
        let dir = session.cwd.as_deref().map(PathBuf::from).filter(|p| p.is_dir());
        let isolated = session.workspace_mode == WorkspaceMode::Worktree;
        let mut snap = false;
        if isolated && let Some(d) = dir.clone() {
            let _gate = self.lock_workspace_exclusive().await;
            if self.race_lane_busy(task_id)? {
                return Err(invalid("又开始运行了，请先停止"));
            }
            snap = blocking(move || snapshot_worktree(&d)).await?;
        }
        let res = self.archive_task(task_id).await?;
        if isolated && dir.is_some() && !res.worktree_released {
            let why = res.note.unwrap_or_else(|| "工作区暂时无法释放".into());
            return Err(invalid(format!("已归档，但目录未释放：{why}")));
        }
        Ok(snap)
    }

    /// 撤销合并并重新开放选优：主检出回到合并前，落选方案从各自分支恢复工作区。
    pub async fn race_undo_merge(self: &Arc<Self>, race_id: &str) -> Result<RaceUndoResult> {
        let group = lock(self.store()).get_race(race_id)?;
        if !matches!(group.status.as_str(), "merged" | "picked") {
            return Err(invalid("这场赛马还没有选定胜者"));
        }
        let mut message = "已重新开放选优".to_string();
        if group.status == "merged" {
            let winner = group.winner_task_id.clone().unwrap_or_default();
            let (repo, branch) = match self.race_repo_branch(race_id, &winner) {
                Ok(v) => v,
                Err(_) => return Err(invalid("胜出任务已删除，请到 Git 页撤销合并")),
            };
            let (undo_ref, target) = (group.undo_ref.clone(), group.target_branch.clone());
            let _gate = self.lock_workspace_exclusive().await;
            message = blocking(move || {
                let (Some(repo), Some(branch), Some(target)) = (repo, branch, target) else {
                    return Err(invalid("缺少合并记录，请到 Git 页处理"));
                };
                if git::run(&repo, &["merge-base", "--is-ancestor", &branch, &target]).is_err() {
                    return Ok("合并此前已被撤销，已重新开放选优".to_string());
                }
                let Some(undo) = undo_ref else {
                    return Err(invalid("这次合并没有撤销点，请到 Git 页处理"));
                };
                // 回退会重置主检出，绝不能带走用户手头的改动
                if git::run(&repo, &["status", "--porcelain", "--untracked-files=no"])?.lines().any(|l| !l.is_empty()) {
                    return Err(invalid("项目目录里有未提交的改动，请先提交或收好再撤销合并"));
                }
                Ok(git::undo_to(&repo, &undo)?.message)
            })
            .await?;
        }
        let discarded: Vec<RaceEntry> =
            lock(self.store()).race_entries(race_id)?.into_iter().filter(|e| e.disposition == "discarded").collect();
        let g = lock(self.store()).reopen_race(race_id)?;
        let mut warnings = Vec::new();
        for e in discarded {
            if lock(self.store()).get_task(&e.task_id).is_ok_and(|t| t.archived_at.is_some())
                && let Err(err) = self.unarchive_task(&e.task_id).await
            {
                warnings.push(format!("#{} 未能恢复：{err}", e.ordinal));
            }
        }
        self.emit_race(&g);
        Ok(RaceUndoResult { detail: self.race_detail(race_id).await?, message, warnings })
    }

    /// 结束赛马但不选胜者：参赛任务全部保留，恢复为普通任务。
    pub fn race_abandon(&self, race_id: &str) -> Result<RaceGroup> {
        let g = lock(self.store()).abandon_race(race_id)?;
        self.emit_race(&g);
        Ok(g)
    }
}

fn last_turn_status(s: &devpulse_core::Store, task_id: &str) -> Option<TurnStatus> {
    s.race_lane_turns(task_id).ok()?.last().map(|t| t.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_core::ids;

    #[test]
    fn test_commands_are_recognized_by_word() {
        for c in ["cargo test -p core", "/bin/zsh -lc 'pnpm test'", "cd x && npx vitest run", "python -m pytest tests/"] {
            assert!(is_test_command(c), "{c}");
        }
        for c in ["cat jest-setup.ts", "cargo testify", "git log --grep=tests", "ls my-vitest"] {
            assert!(!is_test_command(c), "{c}");
        }
    }

    #[test]
    fn latest_result_of_each_test_command_wins() {
        let job = |command: &str, status, exit_code| TaskJob {
            id: ids::new_id(), task_id: "t".into(), session_id: "s".into(), turn_id: "r".into(), item_key: String::new(),
            engine_job_id: None, kind: "command".into(), title: String::new(), command: command.into(), background: false,
            status, exit_code, output_path: None, started_at: 0, ended_at: None,
        };
        let newest_first = [
            job("cargo test", JobStatus::Completed, Some(0)),
            job("pnpm test", JobStatus::Stopped, None),
            job("pnpm test", JobStatus::Failed, Some(1)),
            job("cargo test", JobStatus::Failed, Some(101)),
            job("ls", JobStatus::Failed, Some(1)),
        ];
        assert_eq!(test_results(&newest_first), (1, 1));
    }
}
