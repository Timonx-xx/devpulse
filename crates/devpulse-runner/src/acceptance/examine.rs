//! 逐项核验：先跑项目确认过的测试命令，再查 Git；每个结论都绑定同一份内容。

use super::*;
use super::model::Ask;
use super::{facts, review};
use crate::engine::RuntimeMode;
use crate::verify;

/// 供查找用例名的输出上限；落库只留末尾。
const KEEP_OUTPUT: usize = 8 * 1024 * 1024;
/// 审查要通读 Diff，比拆清单慢。
const REVIEW_TIMEOUT: Duration = Duration::from_secs(300);
const MIN_DISK: u64 = 15 * 1024 * 1024 * 1024;

fn commands_key(project_id: &str) -> String {
    format!("acceptance_verify:{project_id}")
}

/// 一次核验面对的内容。
#[derive(Clone)]
pub(super) struct Scene {
    pub root: PathBuf,
    pub tree: String,
    /// 改动的起点
    pub base: String,
    pub base_commit: String,
    pub target: Option<String>,
}

/// 项目的测试命令。`confirmed` 为假时只是推荐，不会运行。
#[derive(Debug, Clone, Serialize)]
pub struct AcceptanceCommands {
    pub commands: Vec<String>,
    pub confirmed: bool,
}

impl Engine {
    fn acceptance_scene(&self, task_id: &str) -> Result<Scene> {
        let (s, base_tree) = {
            let db = self.acceptance_db();
            (db.current_session(task_id)?, db.acceptance(task_id)?.and_then(|a| a.base_tree))
        };
        let gone = || invalid("任务的工作区不在本机或已释放");
        let cwd = s.cwd.map(PathBuf::from).filter(|p| p.is_dir()).ok_or_else(gone)?;
        let root = git::toplevel(&cwd)?;
        let tree = snapshot::worktree_tree(&root)?;
        let in_place = s.workspace_mode == WorkspaceMode::InPlace;
        let base_commit = s.base_commit.ok_or_else(|| invalid("找不到这个任务的起点提交"))?;
        let base = base_tree.unwrap_or_else(|| git::resolve_diff_base(&root, &base_commit, s.branch.as_deref(), in_place));
        Ok(Scene { target: git::default_target_branch(&root), tree, base, base_commit, root })
    }

    /// 已确认的命令；没有确认过时为空。
    fn acceptance_confirmed(&self, task_id: &str) -> Option<Vec<String>> {
        let s = self.acceptance_db();
        let project = s.get_task(task_id).ok()?.project_id?;
        let raw = s.meta_get(&commands_key(&project)).ok().flatten()?;
        serde_json::from_str::<Vec<String>>(&raw).ok().filter(|v| !v.is_empty())
    }

    pub async fn acceptance_commands(self: &Arc<Self>, task_id: &str) -> Result<AcceptanceCommands> {
        if let Some(commands) = self.acceptance_confirmed(task_id) {
            return Ok(AcceptanceCommands { commands, confirmed: true });
        }
        let project = self.acceptance_db().get_task(task_id)?.project_id.unwrap_or_default();
        let (known, cwd) = (self.relay_verify_defaults(&project), self.acceptance_cwd(task_id));
        let commands = blocking(move || {
            let known: Vec<String> = known.into_iter().filter(|c| facts::check_command(c, cfg!(windows)).is_ok()).collect();
            Ok(if known.is_empty() { cwd.and_then(|c| git::toplevel(&c).ok()).map(|r| facts::suggest(&r)).unwrap_or_default() } else { known })
        })
        .await?;
        Ok(AcceptanceCommands { commands, confirmed: false })
    }

    /// 确认项目的测试命令，以后的任务直接使用；任务正停着就顺带核验一次。
    pub async fn acceptance_set_commands(self: &Arc<Self>, task_id: &str, commands: &[String]) -> Result<AcceptanceView> {
        self.acceptance_db().ensure_local_exec(task_id)?;
        let commands = verify::clean_commands(commands).map_err(invalid)?;
        if commands.is_empty() {
            return Err(invalid("请至少填写一条测试命令"));
        }
        for c in &commands {
            facts::check_command(c, cfg!(windows)).map_err(invalid)?;
        }
        {
            let mut s = self.acceptance_db();
            let project = s.get_task(task_id)?.project_id.ok_or_else(|| invalid("任务没有关联项目"))?;
            s.meta_set(&commands_key(&project), Some(&serde_json::to_string(&commands).unwrap_or_default()))?;
            s.log_acceptance(task_id, None, None, None, "commands_confirmed", &json!({"commands": commands}))?;
        }
        if self.acceptance_idle(task_id).is_ok() {
            self.acceptance_begin(task_id, None, true)?;
        }
        self.acceptance_view_now(task_id).await
    }

    /// 用户看过改动的测试脚本（或逐次审批模式下点了运行）：只对当前这份内容放行。
    pub async fn acceptance_approve(self: &Arc<Self>, task_id: &str) -> Result<AcceptanceView> {
        self.acceptance_idle(task_id)?;
        let commands = self.acceptance_confirmed(task_id).ok_or_else(|| invalid("请先确认测试命令"))?;
        let (me, id, cmds) = (self.clone(), task_id.to_string(), commands.clone());
        let (scene, scripts) = blocking(move || {
            let sc = me.acceptance_scene(&id)?;
            let s = facts::changed_scripts(&sc.root, &sc.base, &sc.tree, &cmds);
            Ok((sc, s))
        })
        .await?;
        let key = self.acceptance_gate_key(task_id, &scene, &commands, &scripts);
        {
            let mut s = self.acceptance_db();
            s.set_acceptance_scripts_ok(task_id, &key)?;
            s.log_acceptance(task_id, None, None, Some(&scene.tree), "run_approved", &json!({"scripts": scripts.iter().map(|s| &s.0).collect::<Vec<_>>()}))?;
        }
        self.acceptance_begin(task_id, None, true)?;
        self.acceptance_view_now(task_id).await
    }

    fn acceptance_supervised(&self, task_id: &str) -> bool {
        self.effective_runtime_mode(task_id) == RuntimeMode::Supervised
    }

    fn acceptance_gate_key(&self, task_id: &str, sc: &Scene, commands: &[String], scripts: &[(String, String)]) -> String {
        let s: Vec<String> = scripts.iter().map(|(p, h)| format!("{p}\n{h}")).collect();
        // 逐次审批：换了内容或命令就要重新点
        let each = if self.acceptance_supervised(task_id) { format!("{}\n{}", sc.tree, commands.join("\n")) } else { String::new() };
        digest(&[&s.join("\n"), &each])
    }

    /// 逐项核验。返回的结论只在运行编号仍有效时生效。
    pub(super) async fn acceptance_examine(self: &Arc<Self>, run: &Run, mut cancel: watch::Receiver<bool>) -> Result<Outcome> {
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
        let scene = blocking(move || me.acceptance_scene(&tid)).await?;
        let tree = scene.tree.clone();
        let (a, items) = {
            let s = self.acceptance_db();
            (s.acceptance(id)?.ok_or_else(|| invalid("核验记录已不存在"))?, s.acceptance_items(id)?)
        };
        let commands = self.acceptance_confirmed(id);
        let key = checked_key(&tree, commands.as_deref().unwrap_or_default(), &items);
        let same = a.checked_key.as_deref() == Some(key.as_str());
        // 只差提交、推送、合并时不必重跑测试
        let only_git = same && !a.report.blocked && {
            let mut left = items.iter().filter(|i| i.required && matches!(i.standing(Some(&tree)), Standing::Gap | Standing::Pending)).peekable();
            left.peek().is_some() && left.all(|i| i.kind == ItemKind::Git)
        };
        let unchanged = same && (!run.force || only_git);
        let mut out = Outcome { tree: Some(tree.clone()), key: Some(key), report: a.report.clone(), items, note: a.note.clone(), unchanged: unchanged && !run.force, verdict: Verdict::ByItems };
        if !unchanged {
            self.acceptance_gather(run, &a, &scene, commands, &mut out, cancel.clone()).await?;
            if *cancel.borrow() {
                return Ok(Outcome::default());
            }
        }
        if out.items.iter().any(|i| i.kind == ItemKind::Git) {
            let (sc, mut list) = (scene.clone(), std::mem::take(&mut out.items));
            out.items = blocking(move || {
                for i in list.iter_mut().filter(|i| i.kind == ItemKind::Git) {
                    let (why, note) = facts::check_git(&sc.root, &sc.base_commit, &facts::git_ask(&i.text), sc.target.as_deref());
                    (i.passed, i.source, i.tree) = (Some(why.is_none()), Some("git".into()), Some(sc.tree.clone()));
                    (i.reason, i.evidence) = (why.unwrap_or_default(), Evidence { note, ..Default::default() });
                }
                Ok(list)
            })
            .await?;
        }
        // 提前收尾拦截：若触发本轮核验的执行回合仍有未完成 Todo/计划步骤，或原话仍有未纳入清单的要求，强制拦截不许报完成
        if let Some(turn_id) = run.turn_id.as_deref()
            && let Ok(detail) = self.acceptance_db().task_detail(id)
        {
            let turn_items: Vec<_> = detail.items.into_iter().filter(|i| i.turn_id == turn_id).collect();
            let unfinished = crate::premature_wrapup::unfinished_plan_steps(&turn_items);
            if !unfinished.is_empty() {
                out.report.blocked = true;
                if out.note.is_empty() {
                    out.note = format!("执行清单仍有 {} 项未完成（提前收尾已拦截）", unfinished.len());
                }
            }
        }
        let missing = checklist::missing(&a.sources, &out.items);
        if !missing.is_empty() {
            out.report.blocked = true;
            if out.note.is_empty() {
                out.note = format!("原话仍有 {} 处要求未纳入验收清单（提前收尾已拦截）", missing.len());
            }
        }
        // 核验期间内容变了，前面查到的都不再对应
        let (dir, want) = (scene.root.clone(), tree.clone());
        if out.report.mutated.is_empty() && blocking(move || Ok(snapshot::worktree_tree(&dir)?)).await? != want {
            return Ok(Outcome { note: "核验期间内容又变了".into(), items: vec![], key: None, ..out }.failed());
        }
        // 追问没有改动内容时，用户之前收下的结论继续有效
        if unchanged && a.resume_state == Some(AcceptanceState::Accepted) && tally(&out.items, Some(&tree)).gaps == 0 {
            out.verdict = Verdict::Keep;
        }
        Ok(out)
    }

    /// 重新取证：跑命令，再给每条写上结论。
    async fn acceptance_gather(self: &Arc<Self>, run: &Run, a: &Acceptance, sc: &Scene, commands: Option<Vec<String>>, out: &mut Outcome, mut cancel: watch::Receiver<bool>) -> Result<()> {
        let mut rep = AcceptanceReport { at: now_ms(), ..Default::default() };
        let (s, cmds) = (sc.clone(), commands.clone().unwrap_or_default());
        let (changed, skips, scripts) = blocking(move || {
            let d = facts::diff(&s.root, &s.base, &s.tree, 0).map_err(invalid)?;
            Ok((facts::changed_files(&s.root, &s.base, &s.tree), facts::new_skips(&d), facts::changed_scripts(&s.root, &s.base, &s.tree, &cmds)))
        })
        .await?;
        let touched = !changed.is_empty();
        rep.skips = skips;
        let mut full: Vec<String> = vec![];
        let ok_key = self.acceptance_gate_key(&run.task_id, sc, commands.as_deref().unwrap_or_default(), &scripts);
        let approved = a.scripts_ok.as_deref() == Some(ok_key.as_str());
        let (why, mut note): (&str, &str) = if !touched {
            ("没有找到改动", "没有代码改动")
        } else if commands.is_none() {
            rep.waiting = Some("commands".into());
            ("未测：还没有确认测试命令", "测试命令待确认")
        } else if !scripts.is_empty() && !approved {
            (rep.waiting, rep.scripts) = (Some("scripts".into()), scripts.iter().map(|s| s.0.clone()).collect());
            ("未测：测试脚本有改动，需要你确认", "测试脚本有改动，待确认")
        } else if self.acceptance_supervised(&run.task_id) && !approved && !run.force {
            rep.waiting = Some("approval".into());
            ("未测：等你点「运行测试」", "测试待运行")
        } else {
            // 排队等待时也能取消
            let _turn = tokio::select! {
                g = verify::GATE.write() => g,
                _ = cancel.changed() => return Ok(()),
            };
            let root = sc.root.clone();
            if blocking(move || Ok(git::available_disk_bytes(&root))).await?.is_some_and(|b| b < MIN_DISK) {
                rep.waiting = Some("disk".into());
                ("未测：磁盘可用空间不足 15 GB", "磁盘空间不足，测试没有运行")
            } else {
                let r = verify::run(&sc.root, commands.as_deref().unwrap_or_default(), cancel.clone(), KEEP_OUTPUT).await.map_err(invalid)?;
                if *cancel.borrow() {
                    return Ok(());
                }
                (rep.tree, rep.mutated) = (r.tree, r.mutated);
                let counts: Vec<u64> = r.results.iter().filter_map(|c| facts::count_cases(&c.output)).collect();
                rep.cases = (!counts.is_empty()).then(|| counts.iter().sum());
                for mut c in r.results {
                    full.push(facts::strip_ansi(&c.output));
                    let mut from = c.output.len().saturating_sub(verify::TAIL_BYTES);
                    while !c.output.is_char_boundary(from) {
                        from += 1;
                    }
                    c.output.drain(..from);
                    rep.commands.push(c);
                }
                if rep.tree != sc.tree {
                    return Err(invalid("核验开始前内容又变了，请重新核验"));
                }
                if rep.commands.iter().any(|c| !c.passed()) {
                    ("测试没有通过", "测试未通过")
                } else if !rep.mutated.is_empty() {
                    ("测试命令改动了源码，结果不算数", "测试命令改动了源码")
                } else if rep.cases == Some(0) {
                    ("未测：没有运行到任何用例", "没有运行到任何用例")
                } else {
                    ("", "")
                }
            }
        };
        rep.blocked = !rep.skips.is_empty() || !rep.mutated.is_empty() || rep.commands.iter().any(|c| !c.passed()) || rep.cases == Some(0);
        if note.is_empty() && !rep.skips.is_empty() {
            note = "新增了跳过用例的标记";
        }
        for i in out.items.iter_mut() {
            (i.passed, i.source, i.tree, i.evidence) = (Some(false), Some("machine".into()), Some(sc.tree.clone()), Evidence::default());
            if i.kind == ItemKind::Scope && touched {
                match facts::check_scope(&i.text, &changed) {
                    facts::ScopeCheck::Decided(None, note) => {
                        (i.passed, i.source, i.reason) = (Some(true), Some("scope".into()), String::new());
                        i.evidence = Evidence { code: changed.clone(), tests: vec![], note };
                        continue;
                    }
                    facts::ScopeCheck::Decided(Some(bad), note) => {
                        (i.passed, i.source, i.reason) = (Some(false), Some("scope".into()), bad);
                        i.evidence = Evidence { code: changed.clone(), tests: vec![], note };
                        continue;
                    }
                    facts::ScopeCheck::NeedsReview => {}
                }
            }
            i.reason = match (i.kind, &i.platform) {
                (ItemKind::Ui, _) => "需要你在界面上实测".into(),
                (ItemKind::Platform, Some(p)) => format!("需要你在 {p} 上实测"),
                (ItemKind::Platform, None) => "需要你在真机上实测".into(),
                (ItemKind::Release, _) => "需要你确认安装包或发布结果".into(),
                (ItemKind::Scope, _) if why.is_empty() => "待按改动文件清单核对范围约束".into(),
                _ if why.is_empty() => "测试已运行，还没有确认覆盖了这一条".into(),
                _ => why.into(),
            };
        }
        out.note = if out.items.is_empty() { NO_ITEMS.into() } else { note.into() };
        out.report = rep;
        if why.is_empty() && !out.report.blocked {
            let runs: Vec<(String, String)> = out.report.commands.iter().map(|c| c.command.clone()).zip(full).collect();
            tokio::select! {
                r = self.acceptance_review(run, a, sc, runs, out) => r?,
                _ = cancel.changed() => {}
            }
        }
        Ok(())
    }

    /// 测试通过后做一次独立审查；每次核验最多一次，不自动重试。
    async fn acceptance_review(self: &Arc<Self>, run: &Run, a: &Acceptance, sc: &Scene, runs: Vec<(String, String)>, out: &mut Outcome) -> Result<()> {
        let id = run.task_id.as_str();
        // 功能与待审范围约束条目都已处理过，就不花这次调用
        let needs_review = |i: &AcceptanceItem| matches!(i.kind, ItemKind::Feature | ItemKind::Scope) && i.source.as_deref() != Some("scope");
        if !out.items.iter().any(|i| needs_review(i) && matches!(i.standing(Some(&sc.tree)), Standing::Gap | Standing::Pending)) {
            out.report.review = Some("skipped".into());
            return Ok(());
        }
        let (used, project) = {
            let s = self.acceptance_db();
            let d = s.task_detail(id)?;
            (d.sessions.iter().map(|s| s.engine.clone()).collect::<Vec<_>>(), d.task.project_id)
        };
        let me = self.clone();
        let agents = blocking(move || Ok(me.acceptance_agents())).await?;
        let failed = (a.report.review.as_deref() == Some("failed")).then(|| a.report.reviewer.clone()).flatten();
        // 优先没参与过执行的，其次避开上次没跑成的
        let pick = agents.iter().min_by_key(|x| (failed.as_ref() == Some(*x), used.contains(x))).cloned();
        let stop = |kind: &str, reason: &str, note: String, out: &mut Outcome| {
            (out.report.review, out.report.review_note) = (Some(kind.into()), note);
            for i in out.items.iter_mut().filter(|i| needs_review(i)) {
                i.reason = reason.into();
            }
            out.note = if kind == "failed" { "独立审查没有完成".into() } else { "还没有独立审查".into() };
        };
        let Some(agent) = pick else {
            stop("unavailable", "未审查：没有可用的只读 Agent", "需要启用 Codex、Claude Code、OpenCode 或 Gemini 之一".into(), out);
            return Ok(());
        };
        out.report.reviewer = Some(agent.clone());
        let s = sc.clone();
        let pack = blocking(move || review::pack(&s.root, &s.base, &s.tree).map_err(invalid)).await?;
        out.report.truncated = pack.truncated.clone();
        let prompt = review::prompt(&a.sources, &out.items, &pack, &runs);
        let _ = self.acceptance_db().log_acceptance(id, None, Some(&run.run_id), Some(&sc.tree), "review_started", &json!({"agent": agent, "truncated": pack.truncated}));
        let reply = self.acceptance_ask(Ask { agent, project_id: project, task_id: id.into(), system: review::SYSTEM, prompt, timeout: REVIEW_TIMEOUT }).await.and_then(|r| review::parse(&r));
        let reply = match reply {
            Ok(r) => r,
            Err(e) => {
                stop("failed", "审查没有完成，无法确认", e.chars().take(200).collect(), out);
                return Ok(());
            }
        };
        out.report.review = Some("done".into());
        let (s, mut items, sources) = (sc.clone(), std::mem::take(&mut out.items), a.sources.clone());
        let (items, more) = blocking(move || {
            let ground = review::Ground { root: &s.root, tree: &s.tree, changed: facts::changed_files(&s.root, &s.base, &s.tree).into_iter().collect(), truncated: &pack.truncated, runs: &runs };
            review::apply(&mut items, &reply, &ground);
            let more = review::omitted(&reply, &sources, &items);
            Ok((items, more))
        })
        .await?;
        out.items = items;
        if !more.is_empty() {
            let mut s = self.acceptance_db();
            // 新条目还没有结论，落库时会算作缺口
            let ids = s.add_acceptance_items(id, &more)?;
            s.log_acceptance(id, None, Some(&run.run_id), Some(&sc.tree), "items_omitted", &json!({"ids": ids, "texts": more.iter().map(|m| &m.text).collect::<Vec<_>>()}))?;
            out.note = "清单漏了要求，已补上".into();
        }
        Ok(())
    }
}
