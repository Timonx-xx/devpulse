//! 清单生成与用户在桌面端的决定。执行者与 Bot 接口都到不了这里。

use super::*;
use super::checklist::{self, Plan};
use super::model::Ask;
use devpulse_core::model::Turn;

const DRAFT_TIMEOUT: Duration = Duration::from_secs(120);
const CONTEXT_TAG: &str = "[核验要求]";

impl Engine {
    // ------------------------------------------------------------ 清单生成

    /// 后台生成清单，不耽误执行。多条消息各生成各的，全部结束才算生成完。
    pub(crate) fn acceptance_draft(self: &Arc<Self>, task_id: &str, text: &str, criteria: Vec<AcceptanceCriterion>, followup: bool) {
        *lock(&self.acceptance_runs.drafts).entry(task_id.to_string()).or_default() += 1;
        let _ = self.acceptance_db().set_acceptance_drafting(task_id, true);
        let (me, id, text) = (self.clone(), task_id.to_string(), text.to_string());
        tokio::spawn(async move {
            let items = me.acceptance_items_from(&id, &text, &criteria, followup).await;
            me.acceptance_add_drafted(&id, items);
            let left = {
                let mut d = lock(&me.acceptance_runs.drafts);
                let n = d.get(&id).copied().unwrap_or(1).saturating_sub(1);
                if n == 0 { d.remove(&id) } else { d.insert(id.clone(), n) };
                n
            };
            if left == 0 {
                let _ = me.acceptance_db().set_acceptance_drafting(&id, false);
            }
            me.emit_acceptance(&id);
            me.emit_task(&id);
        });
    }

    async fn acceptance_items_from(self: &Arc<Self>, task_id: &str, text: &str, criteria: &[AcceptanceCriterion], followup: bool) -> Vec<NewItem> {
        if let Plan::Items(v) = checklist::plan(text, criteria, followup) {
            return v;
        }
        let (session, project, existing) = {
            let s = self.acceptance_db();
            (s.current_session(task_id).ok(), s.get_task(task_id).ok().and_then(|t| t.project_id), s.acceptance_items(task_id).unwrap_or_default())
        };
        let me = self.clone();
        let agents = tokio::task::spawn_blocking(move || me.acceptance_agents()).await.unwrap_or_default();
        // 拆分不需要独立性，优先用执行者自己的账号
        let own = session.map(|s| s.engine).unwrap_or_default();
        let Some(agent) = agents.iter().find(|a| **a == own).or(agents.first()).cloned() else { return checklist::whole(text) };
        let ask = Ask { agent, project_id: project, task_id: task_id.into(), system: checklist::SYSTEM, prompt: checklist::prompt(text, if followup { &existing } else { &[] }), timeout: DRAFT_TIMEOUT };
        let parsed = self.acceptance_ask(ask).await.and_then(|r| checklist::parse(text, &r));
        match parsed {
            Ok(v) if !v.is_empty() || followup => v,
            // 拆分失败时整段原话作一条，不能因此没有清单
            _ => checklist::whole(text),
        }
    }

    fn acceptance_add_drafted(&self, task_id: &str, items: Vec<NewItem>) {
        let mut s = self.acceptance_db();
        let have = s.acceptance_items(task_id).unwrap_or_default();
        let fresh: Vec<NewItem> = items.into_iter().filter(|n| !have.iter().any(|i| i.text == n.text)).take(checklist::MAX_ITEMS.saturating_sub(have.len()).max(1)).collect();
        if fresh.is_empty() {
            return;
        }
        if let Ok(ids) = s.add_acceptance_items(task_id, &fresh) {
            let _ = s.log_acceptance(task_id, None, None, None, "items_drafted", &json!({"ids": ids, "texts": fresh.iter().map(|i| &i.text).collect::<Vec<_>>()}));
        }
    }

    /// 生成中断过（如应用重启）时，核验前至少补上整段原话。
    pub(super) fn acceptance_ensure_items(&self, task_id: &str) -> Result<()> {
        let (a, items) = {
            let s = self.acceptance_db();
            (s.acceptance(task_id)?, s.acceptance_items(task_id)?)
        };
        if let (Some(a), true) = (a, items.iter().all(|i| i.origin_item_id.is_some())) {
            for t in &a.sources {
                let v = match checklist::plan(t, &[], true) {
                    Plan::Items(v) => v,
                    Plan::Ask => checklist::whole(t),
                };
                self.acceptance_add_drafted(task_id, v);
            }
        }
        Ok(())
    }

    /// 随每回合发给执行者的简短说明。只说规则与带入的条目，不让它自己给结论。
    pub(crate) fn acceptance_context(&self, task_id: &str) -> Option<String> {
        let s = self.acceptance_db();
        s.acceptance(task_id).ok()??;
        let mut out = format!(
            "{CONTEXT_TAG}\n本任务开启了核验：结束后由独立流程逐条核对，不以你的说明为准。功能与修复要有覆盖它的自动化测试；不要跳过、只跑部分或弱化测试；没做完或没把握的如实写明。"
        );
        let carried: Vec<String> = s.acceptance_items(task_id).ok()?.into_iter().filter(|i| i.origin_item_id.is_some() && i.decision.is_none() && i.passed != Some(true)).map(|i| format!("\n- {}", i.text)).collect();
        if !carried.is_empty() {
            out.push_str("\n本项目之前的未完成项、这次一并完成的条目：");
            out.extend(carried);
        }
        Some(out)
    }

    // ------------------------------------------------------------ 项目的未完成项

    /// 项目里还没完成的条目。只在本机读取，不进同步、飞书、胶囊与 Bot。
    pub fn acceptance_open(&self, project_id: &str) -> Result<Vec<OpenItem>> {
        Ok(self.acceptance_db().open_acceptance_items(project_id)?)
    }

    /// 用户明确关闭一条未完成项。
    pub fn acceptance_close(&self, item_id: &str) -> Result<()> {
        let mut s = self.acceptance_db();
        let i = s.acceptance_item(item_id)?;
        s.close_acceptance_item(item_id)?;
        s.log_acceptance(&i.task_id, Some(item_id), None, None, "item_closed", &json!({"text": i.text}))?;
        drop(s);
        self.emit_acceptance(&i.task_id);
        Ok(())
    }

    /// 把未完成项带进新任务，作为新条目重新核验；通过时由结算关闭原条目。
    pub(crate) fn acceptance_carry(&self, task_id: &str, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut s = self.acceptance_db();
        let project = s.get_task(task_id)?.project_id.unwrap_or_default();
        let open = s.open_acceptance_items(&project)?;
        let items: Vec<NewItem> = open
            .into_iter()
            .filter(|o| ids.contains(&o.item.id))
            .map(|o| NewItem { quote: String::new(), text: o.item.text, kind: o.item.kind, platform: o.item.platform, required: true, origin_item_id: Some(o.item.id) })
            .collect();
        let added = s.add_acceptance_items(task_id, &items)?;
        s.log_acceptance(task_id, None, None, None, "items_carried", &json!({"ids": added, "from": ids}))?;
        Ok(())
    }

    // ------------------------------------------------------------ 用户的修改与决定

    pub async fn acceptance_add(self: &Arc<Self>, task_id: &str, item: NewItem) -> Result<AcceptanceView> {
        self.acceptance_local(task_id)?;
        let text = clean_text(&item.text)?;
        let fresh = NewItem { quote: String::new(), origin_item_id: None, platform: clean_platform(item.platform), text, ..item };
        {
            let mut s = self.acceptance_db();
            let ids = s.add_acceptance_items(task_id, std::slice::from_ref(&fresh))?;
            s.log_acceptance(task_id, ids.first().map(String::as_str), None, None, "item_added", &json!({"text": fresh.text, "kind": fresh.kind}))?;
        }
        self.acceptance_resettle(task_id).await
    }

    pub async fn acceptance_edit(self: &Arc<Self>, task_id: &str, item_id: &str, item: NewItem) -> Result<AcceptanceView> {
        self.acceptance_local(task_id)?;
        let (text, platform) = (clean_text(&item.text)?, clean_platform(item.platform));
        {
            let mut s = self.acceptance_db();
            let old = s.acceptance_item(item_id)?;
            if old.task_id != task_id {
                return Err(invalid("条目不属于这个任务"));
            }
            s.edit_acceptance_item(item_id, &text, item.kind, platform.as_deref(), item.required)?;
            s.log_acceptance(task_id, Some(item_id), None, None, "item_edited", &json!({"from": {"text": old.text, "kind": old.kind, "required": old.required}, "to": {"text": text, "kind": item.kind, "required": item.required}}))?;
        }
        self.acceptance_resettle(task_id).await
    }

    /// 我已实测 / 免验 / 不做了；`None` 为撤销。「我已实测」只对当前内容有效。
    pub async fn acceptance_decide(self: &Arc<Self>, task_id: &str, item_ids: &[String], decision: Option<Decision>) -> Result<AcceptanceView> {
        self.acceptance_local(task_id)?;
        if decision == Some(Decision::Deferred) {
            return Err(invalid("保留未完成项请用「先收下，保留未完成项」"));
        }
        let tree = if decision == Some(Decision::Tested) {
            self.acceptance_idle(task_id)?;
            let (me, id) = (self.clone(), task_id.to_string());
            Some(blocking(move || me.acceptance_tree(&id).ok_or_else(|| invalid("工作区不在本机，无法绑定实测时的内容"))).await?)
        } else {
            None
        };
        {
            let mut s = self.acceptance_db();
            let mine = s.acceptance_items(task_id)?;
            if item_ids.is_empty() || item_ids.iter().any(|id| !mine.iter().any(|i| i.id == *id)) {
                return Err(invalid("条目已变化，请刷新后重试"));
            }
            for id in item_ids {
                s.decide_acceptance_item(id, decision, tree.as_deref())?;
                s.log_acceptance(task_id, Some(id), None, tree.as_deref(), "item_decided", &json!({"decision": decision}))?;
            }
        }
        self.acceptance_resettle(task_id).await
    }

    /// 先收下，保留未完成项：剩余未通过项保留到项目未完成项列表，任务完成但不显示通过。
    pub async fn acceptance_accept(self: &Arc<Self>, task_id: &str) -> Result<AcceptanceView> {
        self.acceptance_idle(task_id)?;
        self.acceptance_abort(task_id);
        let (me, id) = (self.clone(), task_id.to_string());
        let tree = blocking(move || Ok(me.acceptance_tree(&id))).await?;
        {
            let mut s = self.acceptance_db();
            let a = s.acceptance(task_id)?.ok_or_else(|| invalid("这个任务没有开启核验"))?;
            let mut deferred = vec![];
            for i in s.acceptance_items(task_id)?.iter().filter(|i| i.required && matches!(i.standing(tree.as_deref()), Standing::Gap | Standing::Pending)) {
                s.decide_acceptance_item(&i.id, Some(Decision::Deferred), None)?;
                deferred.push(i.id.clone());
            }
            let note = if a.report.blocked && a.note.is_empty() { "测试未全部通过" } else { a.note.as_str() };
            s.move_acceptance(task_id, AcceptanceState::Accepted, note, None, None)?;
            s.settle_acceptance(task_id, AcceptanceState::Accepted, note, tree.as_deref())?;
            s.log_acceptance(task_id, None, None, tree.as_deref(), "accepted", &json!({"deferred": deferred}))?;
            s.set_task_status(task_id, TaskStatus::Done)?;
        }
        self.emit_task(task_id);
        self.emit_acceptance(task_id);
        self.acceptance_view_now(task_id).await
    }

    /// 退回修改：把未通过项连同原因发给执行者，不产生新条目。
    pub async fn acceptance_return(self: &Arc<Self>, task_id: &str, note: &str) -> Result<Turn> {
        self.acceptance_idle(task_id)?;
        let v = self.acceptance_view_now(task_id).await?;
        let note = note.trim();
        let mut lines: Vec<String> = v
            .items
            .iter()
            // 只等用户实测的条目，执行者做不了什么；用户在补充说明里写哪里不对
            .filter(|i| i.item.required && matches!(i.standing, Standing::Gap | Standing::Pending) && !i.item.kind.user_only())
            .map(|i| if i.item.reason.is_empty() { i.item.text.clone() } else { format!("{}（{}）", i.item.text, i.item.reason) })
            .collect();
        lines.extend(report_problems(&v.acceptance.report));
        if lines.is_empty() && note.is_empty() {
            return Err(invalid("剩下的条目需要你实测；要退回请写明哪里不对"));
        }
        let mut text = String::from("核验没有通过，请继续完成：");
        for (n, l) in lines.iter().enumerate() {
            text.push_str(&format!("\n{}. {l}", n + 1));
        }
        if !note.is_empty() {
            text.push_str(&format!("\n\n补充：{note}"));
        }
        self.dispatch(task_id, DispatchInput { text, no_new_items: true, ..Default::default() }).await
    }

    fn acceptance_local(&self, task_id: &str) -> Result<()> {
        let s = self.acceptance_db();
        s.ensure_local_exec(task_id)?;
        if s.acceptance(task_id)?.is_none() {
            return Err(invalid("这个任务没有开启核验"));
        }
        Ok(())
    }

    /// 用户改了清单或作了决定之后重新得出结论。执行或核验中只记下，由它们收尾时一并计算。
    pub(super) async fn acceptance_resettle(self: &Arc<Self>, task_id: &str) -> Result<AcceptanceView> {
        let (me, id) = (self.clone(), task_id.to_string());
        let tree = blocking(move || Ok(me.acceptance_tree(&id))).await?;
        let changed = {
            let mut s = self.acceptance_db();
            let a = s.acceptance(task_id)?.ok_or_else(|| invalid("这个任务没有开启核验"))?;
            if matches!(a.state, AcceptanceState::Running | AcceptanceState::Verifying) || s.is_task_busy(task_id)? {
                false
            } else {
                let items = s.acceptance_items(task_id)?;
                let t = tally(&items, tree.as_deref().or(a.tree.as_deref()));
                let state = if a.state == AcceptanceState::Accepted && t.gaps == 0 { AcceptanceState::Accepted } else { conclude(&items, tree.as_deref(), a.report.blocked) };
                let note = if state.closed() || (!items.is_empty() && a.note == NO_ITEMS) { "" } else { a.note.as_str() };
                s.settle_acceptance(task_id, state, note, tree.as_deref())?;
                s.set_task_status(task_id, status_of(state))?;
                true
            }
        };
        if changed {
            self.emit_task(task_id);
        }
        self.emit_acceptance(task_id);
        self.acceptance_view_now(task_id).await
    }
}

fn clean_text(t: &str) -> Result<String> {
    let t: String = t.trim().chars().take(checklist::MAX_TEXT).collect();
    if t.is_empty() { Err(invalid("请写明要核对什么")) } else { Ok(t) }
}

fn clean_platform(p: Option<String>) -> Option<String> {
    p.map(|p| p.trim().chars().take(40).collect::<String>()).filter(|p| !p.is_empty())
}

/// 整体性问题，逐条说明。
pub(super) fn report_problems(r: &AcceptanceReport) -> Vec<String> {
    let mut out: Vec<String> = r.commands.iter().filter(|c| c.exit_code != Some(0)).map(|c| format!("命令 `{}` 没有通过", c.command)).collect();
    out.extend(r.skips.iter().map(|s| format!("本次新增了跳过或只跑部分用例的标记：{s}")));
    if !r.mutated.is_empty() {
        out.push(format!("测试命令改动了源码：{}", r.mutated.join("、")));
    }
    out
}
