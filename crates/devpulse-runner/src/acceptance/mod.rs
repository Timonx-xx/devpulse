//! 核验交付：执行回合正常结束不等于完成，由 Runner 逐条核验后才给出结论。
//!
//! - 执行者只能声称完成：结论只来自 Runner 核实的事实，或用户在桌面端的明确操作；
//! - 证据绑定工作区树哈希：只提交不影响结论，改一个字就要重新核验；
//! - 核验期间用户追问会先取消核验；迟到结果凭运行编号识别，只进历史；
//! - 普通任务没有核验记录，以下各入口对它们只做一次存在性查询，不写库、不调用模型。

mod actions;
mod checklist;
pub(crate) mod model;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use devpulse_core::acceptance::*;
use devpulse_core::drift::AcceptanceCriterion;
use devpulse_core::ids::{new_id, now_ms};
use devpulse_core::model::{NewTask, TaskStatus, TurnStatus, WorkspaceMode};
use devpulse_core::store::Store;
use devpulse_core::store::acceptance::*;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::engine::{DispatchInput, Engine, EngineError, EngineEvent, Result};
use crate::{git, snapshot};

/// 清单生成最多等这么久，超时后用整段原话核验。
const DRAFT_WAIT: Duration = Duration::from_secs(150);
const NO_ITEMS: &str = "还没有验收清单";

/// 新任务页打开「核验」时随派活传入。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AcceptanceOptions {
    /// 已关联需求的验收标准
    pub criteria: Vec<AcceptanceCriterion>,
    /// 从项目挂账带入的条目编号
    pub carry: Vec<String>,
}

#[derive(Default)]
pub(crate) struct AcceptanceRuns {
    /// 回合收尾处只有 `&self`，后台核验需要持有引擎
    pub(crate) engine: Mutex<Weak<Engine>>,
    active: Mutex<HashMap<String, Active>>,
    /// 正在生成的清单份数
    drafts: Mutex<HashMap<String, usize>>,
    #[cfg(test)]
    pub(crate) ask: Mutex<Option<model::AskFn>>,
    #[cfg(test)]
    pub(crate) agents: Mutex<Vec<String>>,
}

struct Active {
    run_id: String,
    cancel: watch::Sender<bool>,
}

/// 派发被拒绝时用来恢复原状态。
pub(crate) struct Admitted {
    prev: Acceptance,
    /// 本条消息可能带来新要求，需要补充清单
    source: Option<String>,
}

/// 回合结束后任务该停在哪里。
pub(crate) struct Settled {
    pub status: TaskStatus,
    /// 结论未出，先不发完成通知，也不给 Bot 发结果
    pub verifying: bool,
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AcceptanceItemView {
    #[serde(flatten)]
    pub item: AcceptanceItem,
    pub standing: Standing,
}

#[derive(Debug, Clone, Serialize)]
pub struct AcceptanceView {
    #[serde(flatten)]
    pub acceptance: Acceptance,
    pub headline: String,
    pub tally: Tally,
    pub items: Vec<AcceptanceItemView>,
    /// 原话里没有被任何条目引用、又像是要求的句子
    pub missing: Vec<String>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn invalid(msg: impl Into<String>) -> EngineError {
    EngineError::Invalid(msg.into())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| invalid(format!("后台处理中断：{e}")))?
}

fn status_of(state: AcceptanceState) -> TaskStatus {
    match state {
        AcceptanceState::Running | AcceptanceState::Verifying => TaskStatus::Active,
        AcceptanceState::Gap => TaskStatus::Attention,
        AcceptanceState::Passed | AcceptanceState::Accepted => TaskStatus::Done,
    }
}

pub(crate) fn digest(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update((p.len() as u64).to_le_bytes());
        h.update(p.as_bytes());
    }
    format!("{:x}", h.finalize())
}

/// 内容、命令与清单的指纹；用户的决定不在内，它们不需要重跑。
fn checked_key(tree: &str, commands: &[String], items: &[AcceptanceItem]) -> String {
    let list: Vec<String> = items.iter().map(|i| format!("{}|{}|{}|{}", i.id, i.kind.as_str(), i.required, i.text)).collect();
    digest(&[tree, &commands.join("\n"), &list.join("\n")])
}

impl Engine {
    pub(crate) fn acceptance_db(&self) -> MutexGuard<'_, Store> {
        lock(self.store())
    }

    pub(crate) fn emit_acceptance(&self, task_id: &str) {
        self.emit_public(EngineEvent::AcceptanceUpdated { task_id: task_id.to_string() });
    }

    /// 本机工作区的当前内容。任务已归档释放工作区时为空。
    pub(crate) fn acceptance_tree(&self, task_id: &str) -> Option<String> {
        snapshot::worktree_tree(&self.acceptance_cwd(task_id)?).ok()
    }

    pub(crate) fn acceptance_cwd(&self, task_id: &str) -> Option<PathBuf> {
        let s = self.acceptance_db().current_session(task_id).ok()?;
        s.cwd.map(PathBuf::from).filter(|p| p.is_dir())
    }

    // ------------------------------------------------------------ 派活前后

    /// 哪些任务能开核验。赛马、接力各有自己的结算，飞书提单与 Bot 执行者暂不接入。
    pub(crate) fn acceptance_check_new(&self, input: &NewTask) -> Result<()> {
        if input.scratch {
            return Err(invalid("临时会话不支持核验，请选择项目"));
        }
        if input.engine.as_deref().is_some_and(|e| e.starts_with("bot:")) {
            return Err(invalid("由 Bot 执行的任务暂不支持核验"));
        }
        if input.source.as_ref().is_some_and(|s| s.kind == "feishu" || s.capsule_id.is_some()) {
            return Err(invalid("飞书提单与团队胶囊任务暂不支持核验"));
        }
        let path = input.project_id.as_deref().and_then(|p| self.acceptance_db().get_project(p).ok()).and_then(|p| p.local_path);
        let ready = path.is_some_and(|p| git::toplevel(PathBuf::from(p).as_path()).is_ok_and(|r| git::head_commit(&r).is_some()));
        if !ready {
            return Err(invalid("核验需要项目绑定本机 Git 仓库，且至少有一次提交"));
        }
        Ok(())
    }

    /// 建立核验记录。必须在准备工作区之前：准备失败后重试的任务仍要核验。
    pub(crate) fn acceptance_enable(&self, task_id: &str, text: &str) -> Result<()> {
        let mut s = self.acceptance_db();
        s.create_acceptance(task_id)?;
        s.push_acceptance_source(task_id, text)?;
        Ok(())
    }

    /// 直接改原目录时，工作区里可能已有用户自己的改动，记下起点以免算到执行者头上。
    pub(crate) async fn acceptance_mark_base(self: &Arc<Self>, task_id: &str) {
        let in_place = self.acceptance_db().current_session(task_id).is_ok_and(|s| s.workspace_mode == WorkspaceMode::InPlace);
        if !in_place {
            return;
        }
        let (me, id) = (self.clone(), task_id.to_string());
        let _ = blocking(move || {
            if let Some(tree) = me.acceptance_tree(&id) {
                me.acceptance_db().set_acceptance_base_tree(&id, &tree)?;
            }
            Ok(())
        })
        .await;
    }

    /// 用户发来新消息：先取消进行中的核验，再进入执行。没有开核验的任务原样放行。
    pub(crate) fn acceptance_admit(&self, task_id: &str, input: &DispatchInput) -> Result<Option<Admitted>> {
        let Some(prev) = self.acceptance_db().acceptance(task_id)? else { return Ok(None) };
        if input.agent.as_deref().is_some_and(|a| a.trim().to_lowercase().starts_with("bot:")) {
            return Err(invalid("开了核验的任务不能交给 Bot 执行"));
        }
        self.acceptance_abort(task_id);
        let text = input.text.trim();
        let fresh = input.intent.as_deref() != Some("start") && !input.read_only && !input.no_new_items && !text.is_empty();
        let source = (fresh && !prev.sources.iter().any(|s| s == text)).then(|| text.to_string());
        {
            let mut s = self.acceptance_db();
            let (note, resume) = match prev.state {
                AcceptanceState::Running => (prev.note.clone(), prev.resume_state),
                AcceptanceState::Verifying => ("核验被新消息打断".to_string(), Some(AcceptanceState::Gap)),
                st => (prev.note.clone(), Some(st)),
            };
            s.move_acceptance(task_id, AcceptanceState::Running, &note, resume, None)?;
            if let Some(t) = &source {
                s.push_acceptance_source(task_id, t)?;
            }
        }
        self.emit_acceptance(task_id);
        Ok(Some(Admitted { prev, source }))
    }

    pub(crate) fn acceptance_admit_failed(&self, task_id: &str, a: &Admitted) {
        // 派发失败但回合已落库时，结算已经给出状态，不再覆盖
        let still = self.acceptance_db().acceptance(task_id).ok().flatten().is_some_and(|x| x.state == AcceptanceState::Running);
        if still {
            let (state, note) = match a.prev.state {
                AcceptanceState::Verifying => (AcceptanceState::Gap, "核验中断"),
                st => (st, a.prev.note.as_str()),
            };
            let _ = self.acceptance_db().move_acceptance(task_id, state, note, a.prev.resume_state, None);
        }
        self.emit_acceptance(task_id);
    }

    /// 消息已送达：新要求追加为新条目，原条目保留。
    pub(crate) fn acceptance_admitted(self: &Arc<Self>, task_id: &str, a: &Admitted) {
        if let Some(text) = &a.source {
            self.acceptance_draft(task_id, text, vec![], true);
        }
    }

    // ------------------------------------------------------------ 结算

    /// 回合结束时的接管点。返回空表示任务没开核验，按原来的规则结算。
    pub(crate) fn acceptance_turn_settled(&self, task_id: &str, status: TurnStatus, read_only: bool) -> Option<Settled> {
        let a = self.acceptance_db().acceptance(task_id).ok()??;
        let settled = |state: AcceptanceState, title: String| Settled { status: status_of(state), verifying: state == AcceptanceState::Verifying, title };
        // 压缩上下文等不经派活的回合不改变结论
        if a.state != AcceptanceState::Running {
            return Some(settled(a.state, self.acceptance_headline(task_id).unwrap_or_default()));
        }
        let (state, note) = match status {
            TurnStatus::Completed if !read_only => (AcceptanceState::Verifying, a.note.clone()),
            TurnStatus::Completed => match a.resume_state {
                // 只读追问不改变结论：原来有缺口的仍有缺口
                Some(st) if st != AcceptanceState::Running => (st, a.note.clone()),
                _ => (AcceptanceState::Gap, "只完成了分析，还没有执行".into()),
            },
            TurnStatus::Failed => (AcceptanceState::Gap, "执行失败".into()),
            _ => (AcceptanceState::Gap, "执行已停止".into()),
        };
        let _ = self.acceptance_db().move_acceptance(task_id, state, &note, if state == AcceptanceState::Verifying { a.resume_state } else { None }, None);
        let title = match status {
            TurnStatus::Completed if read_only => format!("已回答 · {}", self.acceptance_headline(task_id).unwrap_or_default()),
            _ => self.acceptance_headline(task_id).unwrap_or_default(),
        };
        self.emit_acceptance(task_id);
        Some(settled(state, title))
    }

    pub(crate) fn acceptance_headline(&self, task_id: &str) -> Option<String> {
        let s = self.acceptance_db();
        let a = s.acceptance(task_id).ok()??;
        let t = tally(&s.acceptance_items(task_id).ok()?, a.tree.as_deref());
        Some(brief_headline(a.state, &t, &a.note, a.stale))
    }

    /// 取消进行中的核验，不改状态。返回是否真的取消了。
    fn acceptance_abort(&self, task_id: &str) -> bool {
        match lock(&self.acceptance_runs.active).remove(task_id) {
            Some(a) => {
                let _ = a.cancel.send(true);
                true
            }
            None => false,
        }
    }

    /// 用户停止核验。任务停在有缺口，可以重跑。
    pub fn acceptance_stop(&self, task_id: &str) -> bool {
        self.acceptance_abort(task_id);
        {
            let mut s = self.acceptance_db();
            if !s.acceptance(task_id).ok().flatten().is_some_and(|a| a.state == AcceptanceState::Verifying) {
                return false;
            }
            let _ = s.move_acceptance(task_id, AcceptanceState::Gap, "核验已停止", None, None);
            let _ = s.set_task_status(task_id, TaskStatus::Attention);
        }
        self.emit_task(task_id);
        self.emit_acceptance(task_id);
        true
    }

    /// 启动一次核验。`turn_id` 是触发它的回合，用来在出结论后给 Bot 发结果；`force` 表示用户要求重跑。
    pub(crate) fn acceptance_begin(&self, task_id: &str, turn_id: Option<&str>, force: bool) -> Result<()> {
        let me = lock(&self.acceptance_runs.engine).upgrade().ok_or_else(|| invalid("引擎已关闭"))?;
        let rt = tokio::runtime::Handle::try_current().map_err(|_| invalid("核验需要在异步环境中运行"))?;
        self.acceptance_abort(task_id);
        let (run_id, (cancel, rx)) = (new_id(), watch::channel(false));
        {
            let mut s = self.acceptance_db();
            let a = s.acceptance(task_id)?.ok_or_else(|| invalid("这个任务没有开启核验"))?;
            let resume = a.resume_state.or((a.state != AcceptanceState::Verifying).then_some(a.state));
            s.move_acceptance(task_id, AcceptanceState::Verifying, &a.note, resume, Some(&run_id))?;
            s.set_task_status(task_id, TaskStatus::Active)?;
            s.log_acceptance(task_id, None, Some(&run_id), None, "run_started", &json!({"turn_id": turn_id, "force": force}))?;
        }
        lock(&self.acceptance_runs.active).insert(task_id.to_string(), Active { run_id: run_id.clone(), cancel });
        self.emit_task(task_id);
        self.emit_acceptance(task_id);
        let run = Run { task_id: task_id.to_string(), run_id, turn_id: turn_id.map(str::to_string), force };
        rt.spawn(async move { me.acceptance_drive(run, rx).await });
        Ok(())
    }

    async fn acceptance_drive(self: Arc<Self>, run: Run, cancel: watch::Receiver<bool>) {
        let res = self.acceptance_examine(&run, cancel.clone()).await;
        let mine = {
            let mut active = lock(&self.acceptance_runs.active);
            let mine = active.get(&run.task_id).is_some_and(|a| a.run_id == run.run_id);
            if mine {
                active.remove(&run.task_id);
            }
            mine
        };
        // 被追问或停止取代：状态由取代它的一方负责，这里只留历史
        if !mine || *cancel.borrow() {
            let _ = self.acceptance_db().log_acceptance(&run.task_id, None, Some(&run.run_id), None, "run_superseded", &json!({}));
            return;
        }
        let out = res.unwrap_or_else(|e| Outcome { note: format!("核验没能完成：{e}"), ..Default::default() });
        self.acceptance_land(&run, out).await;
    }

    /// 结论落库、对齐任务状态，再统一发通知与 Bot 结果。
    async fn acceptance_land(self: &Arc<Self>, run: &Run, out: Outcome) {
        let id = &run.task_id;
        let state = {
            let mut s = self.acceptance_db();
            let saved = s.finish_acceptance_run(id, &run.run_id, out.verdict, &out.note, out.tree.as_deref(), out.key.as_deref(), &out.report, &out.items);
            let _ = s.log_acceptance(
                id,
                None,
                Some(&run.run_id),
                out.tree.as_deref(),
                if matches!(saved, Ok(Some(_))) { "run_finished" } else { "run_discarded" },
                &json!({"state": saved.as_ref().ok().copied().flatten(), "note": out.note, "report": out.report,
                    "items": out.items.iter().map(|i| json!({"id": i.id, "passed": i.passed, "reason": i.reason, "evidence": i.evidence})).collect::<Vec<_>>()}),
            );
            let Ok(Some(state)) = saved else { return };
            let _ = s.set_task_status(id, status_of(state));
            state
        };
        let headline = self.acceptance_headline(id).unwrap_or_default();
        let suffix = if state == AcceptanceState::Passed { self.acceptance_git_suffix(id).await } else { None };
        self.emit_acceptance(id);
        self.emit_task(id);
        if let Some(turn) = &run.turn_id {
            self.acceptance_bot_news(id, turn);
        }
        let title = match (out.unchanged, suffix) {
            (true, _) => format!("已回答 · {headline}"),
            (_, Some(s)) => format!("{headline} · {s}"),
            _ => headline,
        };
        let name = self.acceptance_db().get_task(id).map(|t| t.title).unwrap_or_default();
        self.emit_public(EngineEvent::notify(id, title, name, if state.closed() { "success" } else { "warn" }));
    }

    /// 合并状态另起一说，不影响结论。
    async fn acceptance_git_suffix(self: &Arc<Self>, task_id: &str) -> Option<&'static str> {
        let (me, id) = (self.clone(), task_id.to_string());
        let g = blocking(move || me.glance(&id)).await.ok()??;
        Some(match g.git_state {
            git::GitDeliveryState::Merged => "已合并",
            _ => "未合并",
        })
    }

    /// 逐项核验。返回的结论只在运行编号仍有效时生效。
    async fn acceptance_examine(self: &Arc<Self>, run: &Run, mut cancel: watch::Receiver<bool>) -> Result<Outcome> {
        let id = run.task_id.as_str();
        // 执行者可能比清单先结束
        let waited = tokio::time::Instant::now();
        while self.acceptance_db().acceptance(id)?.is_some_and(|a| a.drafting) && waited.elapsed() < DRAFT_WAIT {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(200)) => {}
                _ = cancel.changed() => return Ok(Outcome::default()),
            }
        }
        self.acceptance_ensure_items(id)?;
        let (me, tid) = (self.clone(), id.to_string());
        let tree = blocking(move || me.acceptance_tree(&tid).ok_or_else(|| invalid("任务的工作区不在本机或已释放"))).await?;
        let (a, items) = {
            let s = self.acceptance_db();
            (s.acceptance(id)?.ok_or_else(|| invalid("核验记录已不存在"))?, s.acceptance_items(id)?)
        };
        let key = checked_key(&tree, &[], &items);
        let unchanged = !run.force && a.checked_key.as_deref() == Some(key.as_str());
        let mut out = Outcome { tree: Some(tree.clone()), key: Some(key), report: a.report.clone(), items, note: a.note.clone(), unchanged, verdict: Verdict::ByItems };
        if !unchanged {
            out.report = AcceptanceReport { at: now_ms(), ..Default::default() };
            for i in out.items.iter_mut() {
                (i.passed, i.source, i.tree) = (Some(false), Some("machine".into()), Some(tree.clone()));
                (i.reason, i.evidence) = ("还没有可用的证据".into(), Evidence::default());
            }
            out.note = if out.items.is_empty() { NO_ITEMS.into() } else { String::new() };
        }
        // 追问没有改动内容时，用户之前收下的结论继续有效
        if unchanged && a.resume_state == Some(AcceptanceState::Accepted) && tally(&out.items, Some(&tree)).gaps == 0 {
            out.verdict = Verdict::Keep;
        }
        Ok(out)
    }

    /// 给发起任务的 Bot 发结果；必须等结论出来再发。
    fn acceptance_bot_news(&self, task_id: &str, turn_id: &str) {
        let (Ok(task), Ok(session)) = ({ self.acceptance_db().get_task(task_id) }, { self.acceptance_db().current_session(task_id) }) else { return };
        self.enqueue_bot_turn_news(task_id, turn_id, &session, &task, TurnStatus::Completed, None);
    }

    // ------------------------------------------------------------ 查看

    pub async fn acceptance_view(self: &Arc<Self>, task_id: &str) -> Result<Option<AcceptanceView>> {
        let (me, id) = (self.clone(), task_id.to_string());
        blocking(move || me.acceptance_view_sync(&id)).await
    }

    fn acceptance_view_sync(&self, task_id: &str) -> Result<Option<AcceptanceView>> {
        let Some(mut a) = self.acceptance_db().acceptance(task_id)? else { return Ok(None) };
        if a.state == AcceptanceState::Passed {
            a.stale = self.acceptance_check_stale(task_id, a.tree.as_deref().unwrap_or_default());
        }
        let items = self.acceptance_db().acceptance_items(task_id)?;
        let tree = a.tree.clone();
        let t = tally(&items, tree.as_deref());
        Ok(Some(AcceptanceView {
            headline: brief_headline(a.state, &t, &a.note, a.stale),
            missing: if a.drafting { vec![] } else { checklist::missing(&a.sources, &items) },
            tally: t,
            items: items
                .into_iter()
                .map(|mut item| {
                    let standing = item.standing(tree.as_deref());
                    if standing == Standing::Gap && (item.passed == Some(true) || item.decision == Some(Decision::Tested)) {
                        item.reason = if item.decision.is_some() { "实测之后内容又变了，请再确认" } else { "内容已变，需要重新核验" }.into();
                    }
                    AcceptanceItemView { standing, item }
                })
                .collect(),
            acceptance: a,
        }))
    }

    /// 通过之后内容是否又变了；工作区已释放时无从比较，维持原结论。
    fn acceptance_check_stale(&self, task_id: &str, tree: &str) -> bool {
        let Some(now) = self.acceptance_tree(task_id) else { return false };
        let stale = now != tree;
        if self.acceptance_db().set_acceptance_stale(task_id, stale).unwrap_or(false) {
            self.emit_task(task_id);
        }
        stale
    }

    /// 侧栏刷新 Git 状态时顺带检查，任务列表与通知里的「核验通过」不会过期。
    pub(crate) fn acceptance_refresh_stale(&self) {
        let list = self.acceptance_db().settled_acceptance_tasks().unwrap_or_default();
        for (id, tree) in list {
            self.acceptance_check_stale(&id, &tree);
        }
    }

    /// 重新核验。
    pub async fn acceptance_rerun(self: &Arc<Self>, task_id: &str) -> Result<AcceptanceView> {
        self.acceptance_idle(task_id)?;
        self.acceptance_begin(task_id, None, true)?;
        self.acceptance_view_now(task_id).await
    }

    async fn acceptance_view_now(self: &Arc<Self>, task_id: &str) -> Result<AcceptanceView> {
        self.acceptance_view(task_id).await?.ok_or_else(|| invalid("这个任务没有开启核验"))
    }

    /// 执行者还在跑时不接受核验操作。
    fn acceptance_idle(&self, task_id: &str) -> Result<()> {
        let s = self.acceptance_db();
        s.ensure_local_exec(task_id)?;
        if s.acceptance(task_id)?.is_none() {
            return Err(invalid("这个任务没有开启核验"));
        }
        if s.is_task_busy(task_id)? {
            return Err(invalid("任务还在执行，请等它结束"));
        }
        Ok(())
    }
}

struct Run {
    task_id: String,
    run_id: String,
    turn_id: Option<String>,
    force: bool,
}

#[derive(Default)]
struct Outcome {
    /// 默认按缺口处理：核验没能完成时不会误报通过
    verdict: Verdict,
    note: String,
    tree: Option<String>,
    key: Option<String>,
    report: AcceptanceReport,
    items: Vec<AcceptanceItem>,
    /// 内容与清单都没变，沿用上次结果
    unchanged: bool,
}
