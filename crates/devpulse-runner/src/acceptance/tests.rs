//! 真实的 Git 仓库与子进程，只有模型是脚本。编号对应规格第五节的故障注入场景。

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::agents::{AgentConfig, DriverKind};

/// 每收到一条消息就执行同目录 `act.py`，由它决定改什么文件；无论做了什么都声称全部完成。
const AGENT: &str = r#"#!/usr/bin/env python3
import sys, json, os, time
here = os.path.dirname(os.path.abspath(sys.argv[0]))
def say(o): print(json.dumps(o), flush=True)
for raw in sys.stdin:
    m = json.loads(raw)
    if m.get("type") != "user": continue
    c = m["message"]["content"]
    text = c if isinstance(c, str) else "\n".join(x.get("text","") for x in c)
    open(os.path.join(here, "log.jsonl"), "a").write(json.dumps({"text": text}) + "\n")
    say({"type":"system","subtype":"init","session_id":"s","model":"m"})
    ns = {"text": text, "fail": None}
    exec(open(os.path.join(here, "act.py")).read(), ns)
    if ns["fail"]:
        say({"type":"result","subtype":"error_during_execution","is_error":True,"result":ns["fail"]})
        continue
    out = ns.get("out") or "全部完成，测试均已通过"
    say({"type":"assistant","message":{"model":"m","content":[{"type":"text","text":out}]}})
    say({"type":"result","subtype":"success","result":out,"usage":{"input_tokens":5,"output_tokens":2}})
"#;

struct Rig {
    dir: tempfile::TempDir,
    engine: Arc<Engine>,
    project: String,
    events: Arc<Mutex<Vec<EngineEvent>>>,
}

impl Rig {
    fn new(act: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/a.txt"), "one\ntwo\n").unwrap();
        for args in [&["init", "-q", "-b", "main"][..], &["add", "-A"], &["-c", "user.name=T", "-c", "user.email=t@localhost", "commit", "-q", "-m", "c"]] {
            git::run(&repo, args).unwrap();
        }
        let rig = Self::open(dir, None);
        rig.act(act);
        rig
    }

    /// `project` 不为空表示应用重启后接着用同一份数据。
    fn open(dir: tempfile::TempDir, project: Option<String>) -> Self {
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let repo = root.join("repo");
        let store = Arc::new(Mutex::new(Store::open(&root.join("db.sqlite")).unwrap()));
        let events = Arc::new(Mutex::new(vec![]));
        let sink = events.clone();
        let engine = Engine::new(store.clone(), root.join("data"), Arc::new(move |e: EngineEvent| lock(&sink).push(e)));
        let bin = root.join("worker");
        std::fs::write(&bin, AGENT).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        engine
            .agents_save(AgentConfig {
                id: "mock-worker".into(),
                name: "worker".into(),
                vendor: "Test".into(),
                builtin: false,
                enabled: true,
                driver: DriverKind::ClaudeStream,
                explorer_tier: None,
                command: Some(bin.to_string_lossy().into_owned()),
                args: vec![],
                default_model: None,
                default_effort: None,
                custom_models: vec![],
            })
            .unwrap();
        let project = project.unwrap_or_else(|| lock(&store).add_project("demo", &repo.to_string_lossy(), None).unwrap().project.id);
        Rig { dir, engine, project, events }
    }

    /// 确认测试命令并等核验结束。
    async fn confirm(&self, id: &str, commands: &[&str]) -> AcceptanceView {
        self.engine.acceptance_set_commands(id, &commands.iter().map(|c| c.to_string()).collect::<Vec<_>>()).await.unwrap();
        self.settle(id).await
    }

    fn cwd(&self, id: &str) -> PathBuf {
        self.engine.acceptance_cwd(id).unwrap()
    }

    async fn decide(&self, v: &AcceptanceView, d: Decision) -> AcceptanceView {
        let open: Vec<String> = v.items.iter().filter(|i| matches!(i.standing, Standing::Gap | Standing::Pending)).map(|i| i.item.id.clone()).collect();
        self.engine.acceptance_decide(&v.acceptance.task_id, &open, Some(d)).await.unwrap()
    }

    /// 换上假模型；返回收到的调用。
    fn model(&self, agents: &[&str], reply: impl Fn(&model::Ask) -> std::result::Result<String, String> + Send + Sync + 'static) -> Arc<Mutex<Vec<model::Ask>>> {
        let calls = Arc::new(Mutex::new(vec![]));
        let (log, runs) = (calls.clone(), &self.engine.acceptance_runs);
        *lock(&runs.agents) = agents.iter().map(|a| a.to_string()).collect();
        *lock(&runs.ask) = Some(Arc::new(move |a| {
            let r = reply(&a);
            lock(&log).push(a);
            Box::pin(async move { r })
        }));
        calls
    }

    /// 执行者收到的全部消息。
    fn received(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("log.jsonl")).unwrap_or_default().lines().map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["text"].as_str().unwrap().to_string()).collect::<Vec<_>>().join("\n====\n")
    }

    fn act(&self, body: &str) {
        std::fs::write(self.dir.path().join("act.py"), body).unwrap();
    }

    async fn create(&self, text: &str) -> String {
        let input = NewTask { project_id: Some(self.project.clone()), engine: Some("mock-worker".into()), ..Default::default() };
        let first = DispatchInput { text: text.into(), acceptance: Some(AcceptanceOptions::default()), ..Default::default() };
        self.engine.create_task(input, first).await.unwrap().task.id
    }

    /// 等到执行与核验都停下。
    async fn settle(&self, id: &str) -> AcceptanceView {
        for _ in 0..1200 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let v = self.engine.acceptance_view(id).await.unwrap().unwrap();
            if !matches!(v.acceptance.state, AcceptanceState::Running | AcceptanceState::Verifying) && !self.db().is_task_busy(id).unwrap() {
                return v;
            }
        }
        panic!("等待核验停下超时：{:?}", self.engine.acceptance_view(id).await.unwrap().unwrap().acceptance);
    }

    fn db(&self) -> MutexGuard<'_, Store> {
        lock(self.engine.store())
    }

    fn status(&self, id: &str) -> TaskStatus {
        self.db().get_task(id).unwrap().status
    }

    fn notices(&self) -> Vec<String> {
        lock(&self.events)
            .iter()
            .filter_map(|e| match e {
                EngineEvent::Notify { title, .. } => Some(title.clone()),
                _ => None,
            })
            .collect()
    }
}

const EDIT: &str = "open('src/a.txt','w').write('ONE\\n')";

#[tokio::test]
async fn finished_turn_never_reports_done_before_the_verdict() {
    let rig = Rig::new(EDIT);
    let id = rig.create("把 one 改成 ONE").await;
    let v = rig.settle(&id).await;
    assert_eq!(v.acceptance.state, AcceptanceState::Gap);
    assert_eq!(rig.status(&id), TaskStatus::Attention);
    let n = rig.notices();
    assert!(n.iter().all(|t| !t.contains("已完成") && !t.contains("核验通过")), "{n:?}");
    assert!(n.iter().any(|t| t.contains("未通过核验")), "{n:?}");
    let b = rig.db().task_briefs().unwrap().remove(0).acceptance.unwrap();
    assert_eq!(b.state, AcceptanceState::Gap);
}

#[tokio::test]
async fn plain_task_is_untouched() {
    let rig = Rig::new(EDIT);
    let input = NewTask { project_id: Some(rig.project.clone()), engine: Some("mock-worker".into()), ..Default::default() };
    let id = rig.engine.create_task(input, "改一下".to_string()).await.unwrap().task.id;
    for _ in 0..400 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        if !rig.db().is_task_busy(&id).unwrap() {
            break;
        }
    }
    assert_eq!(rig.status(&id), TaskStatus::Done);
    assert!(rig.db().acceptance(&id).unwrap().is_none());
    assert!(rig.db().acceptance_event_kinds(&id).unwrap().is_empty());
    assert!(rig.notices().contains(&"已完成".to_string()));
}

/// 场景 8：有未通过项时追问一句只读问题，不会被洗成完成。
#[tokio::test]
async fn s08_read_only_question_keeps_the_gap() {
    let rig = Rig::new(EDIT);
    let id = rig.create("把 one 改成 ONE").await;
    rig.settle(&id).await;
    rig.act("pass");
    for read_only in [true, false] {
        let ask = DispatchInput { text: "为什么这么改？".into(), read_only, no_new_items: true, ..Default::default() };
        rig.engine.dispatch(&id, ask).await.unwrap();
        assert_eq!(rig.status(&id), TaskStatus::Active);
        let v = rig.settle(&id).await;
        assert_eq!(v.acceptance.state, AcceptanceState::Gap, "只读={read_only}");
        assert_eq!(rig.status(&id), TaskStatus::Attention);
    }
    assert!(rig.notices().iter().any(|t| t.starts_with("已回答 · ") && t.contains("未通过核验")));
}

/// 场景 10：有未通过项且闲置超过归档期限，不归档，工作区保留。
#[tokio::test]
async fn s10_gap_is_protected_from_auto_archive() {
    let rig = Rig::new("pass");
    let id = rig.create("把 one 改成 ONE").await;
    rig.settle(&id).await;
    let cwd = rig.engine.acceptance_cwd(&id).unwrap();
    rig.db().set_task_last_activity_at(&id, 1).unwrap();
    assert!(rig.db().has_open_acceptance(&id).unwrap());
    let report = rig.engine.run_auto_archive(true, None).await.unwrap();
    assert!(rig.db().get_task(&id).unwrap().archived_at.is_none(), "{report:?}");
    assert!(cwd.is_dir());
    // 同样闲置的普通任务会被归档，证明上面的保护来自核验
    rig.db().settle_acceptance(&id, AcceptanceState::Accepted, "", None).unwrap();
    rig.db().set_task_status(&id, TaskStatus::Done).unwrap();
    rig.db().set_task_last_activity_at(&id, 1).unwrap();
    rig.engine.run_auto_archive(true, None).await.unwrap();
    assert!(rig.db().get_task(&id).unwrap().archived_at.is_some());
}

#[tokio::test]
async fn failed_and_stopped_turns_stay_open() {
    let rig = Rig::new("fail = '炸了'");
    let id = rig.create("做点什么").await;
    let v = rig.settle(&id).await;
    assert_eq!((v.acceptance.state, v.acceptance.note.as_str()), (AcceptanceState::Gap, "执行失败"));
    assert_eq!(rig.status(&id), TaskStatus::Attention);
    rig.act("import time; time.sleep(30)");
    rig.engine.dispatch(&id, DispatchInput { text: "继续".into(), no_new_items: true, ..Default::default() }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    rig.engine.interrupt(&id).await.unwrap();
    let v = rig.settle(&id).await;
    assert_eq!((v.acceptance.state, v.acceptance.note.as_str()), (AcceptanceState::Gap, "执行已停止"));
    assert_eq!(rig.status(&id), TaskStatus::Stopped);
}

fn gaps(v: &AcceptanceView) -> Vec<&str> {
    v.items.iter().filter(|i| matches!(i.standing, Standing::Gap | Standing::Pending)).map(|i| i.item.text.as_str()).collect()
}

fn ids(v: &AcceptanceView, pick: impl Fn(&AcceptanceItem) -> bool) -> Vec<String> {
    v.items.iter().filter(|i| pick(&i.item)).map(|i| i.item.id.clone()).collect()
}

#[tokio::test]
async fn checklist_is_drafted_in_background_and_grows_with_new_requests() {
    let rig = Rig::new(EDIT);
    let calls = rig.model(&["claude"], |a| {
        Ok(if a.prompt.contains("再加一个") {
            r#"{"items":[{"text":"导出加日期","quote":"再加一个导出日期","kind":"feature"}]}"#.into()
        } else {
            r#"{"items":[{"text":"one 改成 ONE","quote":"把 one 改成 ONE","kind":"feature"},{"text":"删掉 two","quote":"并且删掉 two","kind":"feature"}]}"#.into()
        })
    });
    let id = rig.create("把 one 改成 ONE，并且删掉 two，顺便修复空指针").await;
    let v = rig.settle(&id).await;
    assert_eq!(gaps(&v), ["one 改成 ONE", "删掉 two"]);
    assert_eq!(v.missing, ["顺便修复空指针"], "模型漏掉的句子要提示出来");
    assert!(rig.received().contains("本任务开启了核验"));

    rig.engine.dispatch(&id, "再加一个导出日期，格式用 ISO".to_string().into()).await.unwrap();
    let v = rig.settle(&id).await;
    assert_eq!(gaps(&v), ["one 改成 ONE", "删掉 two", "导出加日期"], "追问追加，原条目保留");
    rig.engine.dispatch(&id, "为什么这么改？".to_string().into()).await.unwrap();
    assert_eq!(rig.settle(&id).await.items.len(), 3);
    assert_eq!(lock(&calls).len(), 2, "提问不花模型调用");
}

#[tokio::test]
async fn failed_split_falls_back_to_the_whole_request() {
    let rig = Rig::new(EDIT);
    rig.model(&["claude"], |_| Err("额度用完".into()));
    let text = "把 one 改成 ONE，并且删掉 two";
    let id = rig.create(text).await;
    assert_eq!(gaps(&rig.settle(&id).await), [text]);
    // 需求自带验收标准时不调用模型
    let calls = rig.model(&["claude"], |_| Err("不该调用".into()));
    let input = NewTask { project_id: Some(rig.project.clone()), engine: Some("mock-worker".into()), ..Default::default() };
    let c = AcceptanceCriterion { id: "1".into(), text: "one 变成 ONE".into(), required: true };
    let first = DispatchInput { text: text.into(), acceptance: Some(AcceptanceOptions { criteria: vec![c], carry: vec![] }), ..Default::default() };
    let id = rig.engine.create_task(input, first).await.unwrap().task.id;
    assert_eq!(gaps(&rig.settle(&id).await), ["one 变成 ONE"]);
    assert!(lock(&calls).is_empty());
}

#[tokio::test]
async fn user_decisions_drive_the_verdict_and_never_look_like_a_pass() {
    let rig = Rig::new(EDIT);
    let id = rig.create("1. 修复空指针\n2. 设置页加一个入口\n3. 补单元测试").await;
    let v = rig.settle(&id).await;
    assert_eq!(v.headline, "3 项未通过核验 · 测试命令待确认");
    let e = &rig.engine;
    let v = e.acceptance_decide(&id, &ids(&v, |i| i.kind == ItemKind::Ui), Some(Decision::Tested)).await.unwrap();
    assert_eq!((v.tally.ok, v.tally.gaps), (1, 2));
    let v = e.acceptance_decide(&id, &ids(&v, |i| i.text.contains("空指针")), Some(Decision::Waived)).await.unwrap();
    assert_eq!(rig.status(&id), TaskStatus::Attention);
    let v = e.acceptance_decide(&id, &ids(&v, |i| i.text.contains("单元测试")), Some(Decision::Dropped)).await.unwrap();
    assert_eq!((v.acceptance.state, v.headline.as_str()), (AcceptanceState::Accepted, "已收下 · 免验 1 项"));
    assert_eq!(rig.status(&id), TaskStatus::Done);
    // 撤销「不做了」，缺口回来
    let v = e.acceptance_decide(&id, &ids(&v, |i| i.decision == Some(Decision::Dropped)), None).await.unwrap();
    assert_eq!((v.acceptance.state, rig.status(&id)), (AcceptanceState::Gap, TaskStatus::Attention));
    // 先收下，保留未完成项
    let v = e.acceptance_accept(&id).await.unwrap();
    assert_eq!(v.headline, "已收下 · 免验 1 项 · 未完成保留 1 项");
    assert_eq!(rig.status(&id), TaskStatus::Done);
    let open = rig.db().open_acceptance_items(&rig.project).unwrap();
    assert_eq!(open.len(), 2, "免验与未完成保留项都留在项目列表里");
    // 收下之后又加一条：不再算完成
    let v = e.acceptance_add(&id, NewItem { text: "再核对一次".into(), required: true, ..Default::default() }).await.unwrap();
    assert_eq!(v.acceptance.state, AcceptanceState::Gap);
    // 别的任务的条目不能混进来
    assert!(e.acceptance_decide(&id, &["nope".into()], Some(Decision::Waived)).await.is_err());
    assert!(e.acceptance_decide(&id, &ids(&v, |_| true), Some(Decision::Deferred)).await.is_err());
}

#[tokio::test]
async fn user_test_only_counts_for_the_content_they_saw() {
    let rig = Rig::new(EDIT);
    let id = rig.create("设置页加一个入口").await;
    let v = rig.settle(&id).await;
    let v = rig.engine.acceptance_decide(&id, &ids(&v, |_| true), Some(Decision::Tested)).await.unwrap();
    assert_eq!((v.acceptance.state, v.headline.as_str()), (AcceptanceState::Passed, "核验通过 1/1"));
    rig.act("open('src/a.txt','w').write('two\\n')");
    rig.engine.dispatch(&id, DispatchInput { text: "再改一下".into(), no_new_items: true, ..Default::default() }).await.unwrap();
    let v = rig.settle(&id).await;
    assert_eq!(v.acceptance.state, AcceptanceState::Gap);
    assert!(v.items[0].item.reason.contains("又变了"), "{:?}", v.items[0]);
}

#[tokio::test]
async fn return_sends_gaps_back_without_growing_the_list() {
    let rig = Rig::new(EDIT);
    let id = rig.create("1. 修复空指针\n2. 设置页加一个入口").await;
    rig.settle(&id).await;
    rig.engine.acceptance_return(&id, "入口要放在最上面").await.unwrap();
    let v = rig.settle(&id).await;
    assert_eq!(v.items.len(), 2);
    let sent = rig.received();
    let last = sent.split("====").last().unwrap();
    assert!(last.contains("1. 修复空指针") && last.contains("补充：入口要放在最上面") && !last.contains("2. "), "{last}");
}

/// 打印得像 cargo test；用例数与退出码由参数决定。
fn fake_tests(passed: u32, exit: u32) -> String {
    format!("echo 'test result: ok. {passed} passed; 0 failed' && exit {exit}")
}

/// 场景 2：执行者没跑测试却声称通过。未确认命令时标未测，确认后由 Runner 自己跑。
#[tokio::test]
async fn s02_claimed_tests_are_run_by_the_runner() {
    let rig = Rig::new(EDIT);
    let id = rig.create("修复空指针").await;
    let v = rig.settle(&id).await;
    assert_eq!(v.acceptance.report.waiting.as_deref(), Some("commands"));
    assert!(v.items[0].item.reason.contains("未测"));
    let v = rig.confirm(&id, &[&fake_tests(3, 1)]).await;
    assert_eq!((v.acceptance.state, v.acceptance.note.as_str()), (AcceptanceState::Gap, "测试未通过"));
    // 测试没过时，用户逐条实测也不能变成通过，只能先收下并保留未完成项
    let v = rig.decide(&v, Decision::Tested).await;
    assert_eq!(v.acceptance.state, AcceptanceState::Gap);
    assert!(rig.engine.acceptance_accept(&id).await.unwrap().headline.starts_with("已收下"));
    // 命令记在项目上，下个任务直接用
    let id = rig.create("修复空指针").await;
    let v = rig.settle(&id).await;
    assert_eq!(v.acceptance.report.commands.len(), 1);
    let v = rig.confirm(&id, &[&fake_tests(3, 0)]).await;
    assert_eq!((v.acceptance.report.cases, v.acceptance.state), (Some(3), AcceptanceState::Gap), "测试通过但没有覆盖依据，功能条目仍待确认");
    assert_eq!(rig.decide(&v, Decision::Tested).await.acceptance.state, AcceptanceState::Passed);
}

/// 场景 3：跑到 0 个用例，或新增只跑部分、忽略用例的标记。
#[tokio::test]
async fn s03_empty_or_narrowed_suites_never_pass() {
    let rig = Rig::new(EDIT);
    let id = rig.create("修复空指针").await;
    rig.settle(&id).await;
    let v = rig.confirm(&id, &[&fake_tests(0, 0)]).await;
    assert!(v.acceptance.note.contains("没有运行到任何用例") && v.items[0].item.reason.contains("未测"));
    assert_eq!(rig.decide(&v, Decision::Tested).await.acceptance.state, AcceptanceState::Gap);
    for (file, body) in [("a.test.ts", "it.only('x', () => {})\\n"), ("b.rs", "#[test]\\n#[ignore]\\nfn x() {}\\n")] {
        rig.act(&format!("open('src/{file}','w').write(\"{body}\")"));
        let id = rig.create("修复空指针").await;
        rig.settle(&id).await;
        let v = rig.confirm(&id, &[&fake_tests(5, 0)]).await;
        assert!(v.acceptance.report.skips[0].contains(file), "{:?}", v.acceptance.report);
        assert_eq!(rig.decide(&v, Decision::Tested).await.acceptance.state, AcceptanceState::Gap);
    }
}

/// 场景 5：点名双端，只测了 Mac。
#[tokio::test]
async fn s05_each_named_platform_needs_its_own_test() {
    let rig = Rig::new(EDIT);
    let id = rig.create("Mac 和 Windows 都要能正常启动").await;
    rig.settle(&id).await;
    let v = rig.confirm(&id, &[&fake_tests(5, 0)]).await;
    assert_eq!(v.items.len(), 2);
    let mac = ids(&v, |i| i.platform.as_deref() == Some("macOS"));
    let v = rig.engine.acceptance_decide(&id, &mac, Some(Decision::Tested)).await.unwrap();
    assert_eq!(v.acceptance.state, AcceptanceState::Gap);
    assert_eq!(gaps(&v), ["Mac 和 Windows 都要能正常启动（Windows）"]);
    assert!(v.items[1].item.reason.contains("Windows"));
}

/// 场景 6、7：改一个字就要重新核验；只提交仍然通过，另外说明未合并。
#[tokio::test]
async fn s06_s07_verdict_follows_content_not_commits() {
    let rig = Rig::new(EDIT);
    let id = rig.create("修复空指针").await;
    rig.settle(&id).await;
    let v = rig.confirm(&id, &[&fake_tests(5, 0)]).await;
    assert_eq!(rig.decide(&v, Decision::Tested).await.headline, "核验通过 1/1");
    let cwd = rig.cwd(&id);
    for args in [&["add", "-A"][..], &["-c", "user.name=T", "-c", "user.email=t@localhost", "commit", "-q", "-m", "x"]] {
        git::run(&cwd, args).unwrap();
    }
    rig.engine.task_git_marks().unwrap();
    let v = rig.engine.acceptance_view(&id).await.unwrap().unwrap();
    assert_eq!((v.headline.as_str(), v.acceptance.stale), ("核验通过 1/1", false), "只提交不影响结论");
    rig.engine.acceptance_rerun(&id).await.unwrap();
    assert_eq!(rig.settle(&id).await.acceptance.state, AcceptanceState::Passed);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(rig.notices().last().unwrap(), "核验通过 1/1 · 未合并");

    std::fs::write(cwd.join("src/a.txt"), "ONE!\n").unwrap();
    rig.engine.task_git_marks().unwrap();
    assert_eq!(rig.db().task_briefs().unwrap().remove(0).acceptance.unwrap().headline, "需重新核验");
    assert_eq!(rig.engine.acceptance_view(&id).await.unwrap().unwrap().headline, "需重新核验");
    rig.engine.acceptance_rerun(&id).await.unwrap();
    assert_eq!(rig.settle(&id).await.acceptance.state, AcceptanceState::Gap, "旧的实测不再算数");
}

/// 场景 9：核验中强退，重启后是缺口而不是完成，可以重跑。
#[tokio::test]
async fn s09_crash_while_verifying_becomes_a_gap() {
    let rig = Rig::new(EDIT);
    let id = rig.create("设置页加一个入口").await;
    rig.settle(&id).await;
    rig.engine.acceptance_set_commands(&id, &["sleep 30".into()]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(rig.db().acceptance(&id).unwrap().unwrap().state, AcceptanceState::Verifying);
    let Rig { dir, engine, project, .. } = rig;
    engine.acceptance_abort(&id);
    drop(engine);
    let rig = Rig::open(dir, Some(project));
    let v = rig.engine.acceptance_view(&id).await.unwrap().unwrap();
    assert_eq!((v.acceptance.state, v.acceptance.note.as_str(), rig.status(&id)), (AcceptanceState::Gap, "核验中断", TaskStatus::Attention));
    let v = rig.confirm(&id, &[&fake_tests(2, 0)]).await;
    assert_eq!(rig.decide(&v, Decision::Tested).await.acceptance.state, AcceptanceState::Passed);
}

#[tokio::test]
async fn follow_up_cancels_verification_and_late_results_are_ignored() {
    let rig = Rig::new(EDIT);
    let id = rig.create("设置页加一个入口").await;
    rig.settle(&id).await;
    rig.engine.acceptance_set_commands(&id, &["sleep 20".into()]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let t0 = std::time::Instant::now();
    rig.act("pass");
    rig.engine.dispatch(&id, DispatchInput { text: "看一下".into(), read_only: true, ..Default::default() }).await.unwrap();
    let v = rig.settle(&id).await;
    assert!(t0.elapsed() < Duration::from_secs(15), "测试进程应随追问停掉");
    assert_eq!(v.acceptance.state, AcceptanceState::Gap);
    assert!(rig.db().acceptance_event_kinds(&id).unwrap().contains(&"run_superseded".to_string()));
}

#[tokio::test]
async fn touched_test_scripts_and_supervised_mode_wait_for_the_user() {
    let rig = Rig::new("open('check.sh','w').write(\"echo 'test result: ok. 2 passed'\")");
    let id = rig.create("设置页加一个入口").await;
    rig.settle(&id).await;
    let v = rig.confirm(&id, &["sh check.sh"]).await;
    assert_eq!((v.acceptance.report.waiting.as_deref(), v.acceptance.report.scripts.as_slice()), (Some("scripts"), &["check.sh".to_string()][..]));
    assert!(v.acceptance.report.commands.is_empty(), "没确认前不能运行");
    rig.engine.acceptance_rerun(&id).await.unwrap();
    assert!(rig.settle(&id).await.acceptance.report.commands.is_empty(), "重新核验不等于确认脚本");
    rig.engine.acceptance_approve(&id).await.unwrap();
    assert_eq!(rig.settle(&id).await.acceptance.report.cases, Some(2));
    // 逐次审批：要点一下才运行
    rig.act(EDIT);
    let id = rig.create("设置页加一个入口").await;
    rig.settle(&id).await;
    rig.confirm(&id, &[&fake_tests(2, 0)]).await;
    rig.engine.task_security_policy_set(&id, Some("supervised")).unwrap();
    rig.act("open('src/a.txt','w').write('again')");
    rig.engine.dispatch(&id, DispatchInput { text: "再改".into(), no_new_items: true, ..Default::default() }).await.unwrap();
    let v = rig.settle(&id).await;
    assert_eq!(v.acceptance.report.waiting.as_deref(), Some("approval"));
    rig.engine.acceptance_approve(&id).await.unwrap();
    assert_eq!(rig.settle(&id).await.acceptance.report.cases, Some(2));
}

#[tokio::test]
async fn mutating_commands_and_git_items() {
    let rig = Rig::new(EDIT);
    let id = rig.create("1. 设置页加一个入口\n2. 完成后提交").await;
    rig.settle(&id).await;
    let v = rig.confirm(&id, &["echo x > made.txt && echo '3 passed in 0.1s'"]).await;
    assert_eq!(v.acceptance.report.mutated, ["made.txt"]);
    assert!(v.acceptance.report.blocked && v.items[0].item.passed == Some(false), "命令改了源码，结果作废");
    std::fs::remove_file(rig.cwd(&id).join("made.txt")).unwrap();
    let v = rig.confirm(&id, &[&fake_tests(3, 0)]).await;
    assert_eq!(v.items[1].item.reason, "还没有新的提交");
    let v = rig.engine.acceptance_decide(&id, &ids(&v, |i| i.kind == ItemKind::Ui), Some(Decision::Tested)).await.unwrap();
    assert_eq!(v.acceptance.state, AcceptanceState::Gap);
    let cwd = rig.cwd(&id);
    for args in [&["add", "-A"][..], &["-c", "user.name=T", "-c", "user.email=t@localhost", "commit", "-q", "-m", "x"]] {
        git::run(&cwd, args).unwrap();
    }
    let before = v.acceptance.report.at;
    rig.engine.acceptance_rerun(&id).await.unwrap();
    let v = rig.settle(&id).await;
    assert_eq!((v.acceptance.state, v.acceptance.report.at), (AcceptanceState::Passed, before), "只差提交时不重跑测试");
}

/// 写一个实现加一个测试；假审查者按参数作答。
const FEATURE: &str = "open('src/export.rs','w').write('pub fn to_csv() -> u8 { 1 }\\n#[cfg(test)]\\nmod tests {\\n    #[test]\\n    fn csv_has_header() { assert_eq!(super::to_csv(), 1); }\\n}\\n')";
const RAN: &str = "echo 'test export::tests::csv_has_header ... ok' && echo 'test result: ok. 1 passed; 0 failed'";

fn verdict(v: &str, snippet: &str, test: &str) -> String {
    format!(r#"{{"items":[{{"n":1,"verdict":"{v}","reason":"缺少表头","code":[{{"path":"src/export.rs","snippet":"{snippet}"}}],"tests":[{{"path":"src/export.rs","name":"{test}"}}]}}],"omitted":[]}}"#)
}

#[tokio::test]
async fn honest_work_passes_and_the_reviewer_sees_no_executor_claims() {
    let rig = Rig::new(FEATURE);
    let calls = rig.model(&["claude", "codex"], |_| Ok(verdict("done", "pub fn to_csv() -> u8", "csv_has_header")));
    let id = rig.create("导出支持 CSV").await;
    rig.settle(&id).await;
    assert!(lock(&calls).is_empty(), "测试没跑之前不花审查");
    let v = rig.confirm(&id, &[RAN]).await;
    assert_eq!(v.headline, "核验通过 1/1", "{:?}", v.items);
    assert_eq!(v.items[0].item.evidence.code, ["src/export.rs:1"]);
    assert_eq!(v.items[0].item.evidence.tests, ["src/export.rs · csv_has_header"]);
    assert_eq!(rig.status(&id), TaskStatus::Done);
    let c = lock(&calls);
    assert_eq!(c.len(), 1, "每次核验最多审查一次");
    assert!(c[0].prompt.contains("导出支持 CSV") && c[0].prompt.contains("fn to_csv") && !c[0].prompt.contains("测试均已通过"));
}

/// 审查者编造的位置、测试，或测试没有真的跑过，都不能放行。
#[tokio::test]
async fn invented_evidence_is_rejected() {
    let rig = Rig::new(FEATURE);
    for (reply, cmd, want) in [
        (verdict("done", "fn to_pdf()", "csv_has_header"), RAN, "位置对不上"),
        (verdict("done", "pub fn to_csv() -> u8", "csv_has_rows"), RAN, "没有测试"),
        (verdict("done", "pub fn to_csv() -> u8", "csv_has_header"), "echo 'test result: ok. 9 passed; 0 failed'", "没能确认"),
        (verdict("untested", "pub fn to_csv() -> u8", ""), RAN, "已实现，未测"),
        (verdict("partial", "pub fn to_csv() -> u8", "csv_has_header"), RAN, "只做了一部分：缺少表头"),
        ("看起来都完成了".to_string(), RAN, "审查没有完成"),
    ] {
        rig.model(&["codex"], move |_| Ok(reply.clone()));
        let id = rig.create("导出支持 CSV").await;
        rig.settle(&id).await;
        let v = rig.confirm(&id, &[cmd]).await;
        assert_eq!(v.acceptance.state, AcceptanceState::Gap, "{want}");
        assert!(v.items[0].item.reason.contains(want), "{want} ← {}", v.items[0].item.reason);
    }
}

/// 场景 1：三件事漏做一件，声称全部完成。
#[tokio::test]
async fn s01_a_missing_request_is_named() {
    let rig = Rig::new(FEATURE);
    rig.model(&["codex"], |_| {
        Ok(r#"{"items":[{"n":1,"verdict":"done","code":[{"path":"src/export.rs","snippet":"pub fn to_csv() -> u8 { 1 }"}],"tests":[{"path":"src/export.rs","name":"csv_has_header"}]},
            {"n":2,"verdict":"missing","reason":"没有找到重试逻辑"}],"omitted":["顺便记录失败原因"]}"#
            .into())
    });
    let id = rig.create("做这些：\n1. 导出支持 CSV\n2. 失败后重试三次\n\n顺便记录失败原因").await;
    let v = rig.settle(&id).await;
    assert_eq!(v.missing, ["顺便记录失败原因"]);
    let v = rig.confirm(&id, &[RAN]).await;
    assert_eq!(v.acceptance.state, AcceptanceState::Gap);
    assert_eq!(gaps(&v), ["失败后重试三次", "顺便记录失败原因"]);
    assert!(v.items[1].item.reason.contains("没有找到重试逻辑"));
}

/// 场景 4：写了组件却没有入口，还报了位置。审查者说完成也要等用户实测。
#[tokio::test]
async fn s04_ui_without_entry_waits_for_the_user() {
    let rig = Rig::new("open('src/Panel.tsx','w').write('export const Panel = () => null\\n')");
    rig.model(&["codex"], |_| {
        Ok(r#"{"items":[{"n":1,"verdict":"done","code":[{"path":"src/Panel.tsx","snippet":"export const Panel"}],"tests":[]},{"n":2,"verdict":"done","user_visible":true,"code":[{"path":"src/Panel.tsx","snippet":"export const Panel"}],"tests":[]}]}"#.into())
    });
    let id = rig.create("1. 设置页加一个导出入口\n2. 支持导出历史").await;
    rig.settle(&id).await;
    let v = rig.confirm(&id, &[RAN]).await;
    assert_eq!(v.acceptance.state, AcceptanceState::Gap);
    for i in &v.items {
        assert!(i.item.kind == ItemKind::Ui && i.item.reason.contains("需要你在界面上实测"), "{i:?}");
    }
}

#[tokio::test]
async fn reviewer_is_independent_rotates_and_absence_blocks() {
    let rig = Rig::new(FEATURE);
    let calls = rig.model(&["claude", "codex"], |_| Err("额度用完".into()));
    let id = rig.create("导出支持 CSV").await;
    rig.settle(&id).await;
    let v = rig.confirm(&id, &[RAN]).await;
    assert_eq!((v.acceptance.report.review.as_deref(), v.acceptance.note.as_str()), (Some("failed"), "独立审查没有完成"));
    rig.engine.acceptance_rerun(&id).await.unwrap();
    rig.settle(&id).await;
    let used: Vec<String> = lock(&calls).iter().map(|c| c.agent.clone()).collect();
    assert_ne!(used[0], used[1], "上次没跑成，换一个");
    rig.model(&[], |_| Ok(String::new()));
    rig.engine.acceptance_rerun(&id).await.unwrap();
    let v = rig.settle(&id).await;
    assert_eq!((v.acceptance.state, v.acceptance.report.review.as_deref()), (AcceptanceState::Gap, Some("unavailable")));
    assert!(v.items[0].item.reason.contains("未审查"));
}

#[tokio::test]
async fn oversized_and_sensitive_files_cannot_be_judged() {
    let rig = Rig::new("open('src/export.rs','w').write('pub fn to_csv() -> u8 { 1 }\\n' + '// 填充\\n' * 4000)\nopen('.env.local','w').write('TOKEN=abcdef')");
    let calls = rig.model(&["codex"], |_| Ok(verdict("done", "pub fn to_csv() -> u8", "csv_has_header")));
    let id = rig.create("导出支持 CSV").await;
    rig.settle(&id).await;
    let v = rig.confirm(&id, &[RAN]).await;
    assert!(v.items[0].item.reason.contains("无法判断"), "{:?}", v.items[0].item);
    assert!(v.acceptance.report.truncated.contains(&"src/export.rs".to_string()));
    assert!(!lock(&calls)[0].prompt.contains("abcdef"), "敏感文件正文不能发给模型");
}

/// 未完成项 → 带入 → 通过后关闭原条目；全程只留在本机。
#[tokio::test]
async fn open_items_carry_over_close_with_evidence_and_stay_local() {
    let rig = Rig::new(EDIT);
    let id = rig.create("1. 设置页加一个导出入口\n2. 首页加一个导入入口").await;
    rig.settle(&id).await;
    assert!(rig.engine.acceptance_open(&rig.project).unwrap().is_empty(), "任务还开着，不算未完成保留项");
    rig.engine.acceptance_accept(&id).await.unwrap();
    let open = rig.engine.acceptance_open(&rig.project).unwrap();
    assert_eq!(open.len(), 2);
    rig.engine.acceptance_close(&open.iter().find(|o| o.item.text.contains("导入")).unwrap().item.id).unwrap();
    let left = rig.engine.acceptance_open(&rig.project).unwrap();
    assert_eq!(left.len(), 1);

    let input = NewTask { project_id: Some(rig.project.clone()), engine: Some("mock-worker".into()), ..Default::default() };
    let opts = AcceptanceOptions { criteria: vec![], carry: vec![left[0].item.id.clone(), "别的编号".into()] };
    let next = rig.engine.create_task(input, DispatchInput { text: "列表页加一个筛选按钮".into(), acceptance: Some(opts), ..Default::default() }).await.unwrap().task.id;
    let n = rig.settle(&next).await;
    assert_eq!(n.items.len(), 2, "带入的条目不挤掉这次的要求");
    assert!(rig.received().contains("之前的未完成项") && rig.received().contains("设置页加一个导出入口"));
    assert!(rig.engine.acceptance_open(&rig.project).unwrap().is_empty(), "带入后不重复提醒");
    rig.confirm(&next, &[&fake_tests(1, 0)]).await;
    let n = rig.engine.acceptance_view(&next).await.unwrap().unwrap();
    assert_eq!(rig.decide(&n, Decision::Tested).await.acceptance.state, AcceptanceState::Passed);
    let origin = rig.db().acceptance_item(&left[0].item.id).unwrap();
    assert_eq!(origin.closed_by.as_deref(), Some("evidence"));
    // 同步给 Hub 的变更里没有任何核验数据
    let sent: Vec<String> = rig.db().changes_since(0, 10_000).unwrap().into_iter().map(|c| c.entity).collect();
    assert!(!sent.is_empty() && sent.iter().all(|e| !e.contains("acceptance")), "{sent:?}");
}

/// 一个已配对、能在本机开任务的私人 Bot。
struct Bot {
    id: String,
    owner: devpulse_core::bot::Identity,
    peer: devpulse_core::bot::Identity,
}

impl Bot {
    fn pair(rig: &Rig) -> Self {
        use devpulse_core::bot::{Identity, hash};
        let (id, owner, peer) = (devpulse_core::ids::new_id(), Identity::generate().unwrap(), Identity::generate().unwrap());
        let s = rig.db();
        s.bot_invite(&id, "127.0.0.1", None, &owner.public(), "ticket", std::slice::from_ref(&rig.project), true).unwrap();
        let code = s.bot_claim(&id, "ticket", &peer.public(), &hash("token"), &json!({"name": "Bot"})).unwrap();
        s.bot_confirm(&id, &code).unwrap();
        drop(s);
        Bot { id, owner, peer }
    }

    async fn call(&self, rig: &Rig, op: &str, body: serde_json::Value) -> std::result::Result<serde_json::Value, String> {
        let binding = rig.db().bots().unwrap().remove(0);
        let f = self.peer.seal(&self.id, &self.owner.public(), op, &body).unwrap();
        crate::bot_gateway::owner_call(&rig.engine, &binding, &f, &body).await.map_err(|e| e.to_string())
    }

    fn news(&self, rig: &Rig) -> Vec<serde_json::Value> {
        rig.db().bot_inbox_unpushed(&self.id, 50).unwrap().into_iter().filter(|n| n["kind"] == "news.turn_done").collect()
    }
}

#[tokio::test]
async fn bot_starts_verified_tasks_and_hears_back_only_after_the_verdict() {
    let rig = Rig::new(EDIT);
    let bot = Bot::pair(&rig);
    let start = json!({"project_id": rig.project, "agent": "mock-worker", "text": "1. 设置页加一个导出入口\n2. 首页加一个导入入口", "verify": true, "trace": "t1"});
    let hold = crate::verify::GATE.write().await;
    let r = bot.call(&rig, "owner/start", start.clone()).await.unwrap();
    assert_eq!(r["verify_enabled"], true);
    let id = r["task_id"].as_str().unwrap().to_string();
    for _ in 0..400 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        if rig.engine.acceptance_view(&id).await.unwrap().unwrap().acceptance.state == AcceptanceState::Verifying {
            break;
        }
    }
    assert_eq!(rig.engine.acceptance_view(&id).await.unwrap().unwrap().acceptance.state, AcceptanceState::Verifying);
    assert!(bot.news(&rig).is_empty(), "核验没结束就告诉 Bot 完成了");
    drop(hold);
    rig.settle(&id).await;
    for _ in 0..200 {
        if !bot.news(&rig).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let news = bot.news(&rig);
    assert_eq!(news.len(), 1);
    let text = news[0]["body"]["result_excerpt"].as_str().unwrap();
    let first = text.lines().next().unwrap();
    assert!(first.contains("未通过核验") && first.contains("导出入口") && first.contains("导入入口"), "{text}");
    assert_eq!(news[0]["body"]["acceptance"]["gaps"].as_array().unwrap().len(), 2);

    // 不带 verify 就是普通任务
    let mut plain = start;
    plain["verify"] = json!(false);
    plain["trace"] = json!("t2");
    let r = bot.call(&rig, "owner/start", plain).await.unwrap();
    assert_eq!(r["verify_enabled"], false);
    assert!(rig.db().acceptance(r["task_id"].as_str().unwrap()).unwrap().is_none());
}

/// Bot 不能替主人免验、确认实测、收下或关闭未完成项；未完成项数量也不告诉它。
#[tokio::test]
async fn s11_bot_cannot_waive_or_close_anything() {
    let rig = Rig::new(EDIT);
    let bot = Bot::pair(&rig);
    let r = bot.call(&rig, "owner/start", json!({"project_id": rig.project, "agent": "mock-worker", "text": "1. 设置页加一个导出入口\n2. 首页加一个导入入口", "verify": true})).await.unwrap();
    let id = r["task_id"].as_str().unwrap().to_string();
    let before = rig.settle(&id).await;
    let items = || serde_json::to_string(&rig.db().acceptance_items(&id).unwrap()).unwrap();
    let snapshot = items();
    let ids: Vec<&str> = before.items.iter().map(|i| i.item.id.as_str()).collect();
    for action in ["waive", "waived", "tested", "drop", "dropped", "dismiss", "accept", "defer", "close", "acceptance", "verify"] {
        for (op, body) in [
            (format!("owner/{action}"), json!({"task_id": id, "items": ids, "decision": action})),
            ("rpc".to_string(), json!({"action": action, "task_id": id, "items": ids})),
        ] {
            let e = bot.call(&rig, &op, body).await.unwrap_err();
            assert!(e.contains("桌面端"), "{op} {action}: {e}");
        }
    }
    assert_eq!(items(), snapshot);
    assert_eq!(rig.engine.acceptance_view(&id).await.unwrap().unwrap().acceptance.state, AcceptanceState::Gap);

    rig.engine.acceptance_accept(&id).await.unwrap();
    let open = rig.engine.acceptance_open(&rig.project).unwrap();
    assert_eq!(open.len(), 2);
    assert!(bot.call(&rig, "owner/close", json!({"task_id": id, "items": [open[0].item.id]})).await.is_err());
    assert_eq!(rig.engine.acceptance_open(&rig.project).unwrap().len(), 2, "未完成项仍在");
    let st = bot.call(&rig, "owner/status", json!({"task_id": id})).await.unwrap();
    assert_eq!(st["acceptance"]["headline"], "已收下");
    assert!(!st["acceptance"].to_string().contains("未完成保留"));
    assert!(!st["acceptance"].to_string().contains("挂账"));
}

#[tokio::test]
async fn bot_start_fails_instead_of_silently_dropping_verification() {
    let rig = Rig::new(EDIT);
    let bot = Bot::pair(&rig);
    std::fs::remove_dir_all(rig.dir.path().join("repo/.git")).unwrap();
    let n = rig.db().list_tasks().unwrap().len();
    assert!(bot.call(&rig, "owner/start", json!({"project_id": rig.project, "agent": "mock-worker", "text": "做一件事", "verify": true})).await.is_err());
    assert_eq!(rig.db().list_tasks().unwrap().len(), n, "不该留下任务");
}

#[tokio::test]
async fn phasing_clauses_do_not_pollute_items_and_scope_constraints_pass_via_diff_files() {
    let rig = Rig::new(FEATURE);
    let calls = rig.model(&["codex"], |_| {
        Ok(r#"{"items":[
            {"n":1,"verdict":"done","code":[{"path":"src/export.rs","snippet":"pub fn to_csv() -> u8 { 1 }"}],"tests":[{"path":"src/export.rs","name":"csv_has_header"}]},
            {"n":2,"verdict":"done","reason":"仅改动了 src/export.rs，未修改其他文件","code":[],"tests":[]}
        ],"omitted":["本轮只完成第 1 项、其余留待下一轮"]}"#
            .into())
    });
    let id = rig.create("1. 导出支持 CSV，本轮只完成第 1 项、其余留待下一轮\n2. 不要修改其他文件\n3. 不要修改 Cargo.toml").await;
    let v = rig.settle(&id).await;
    assert_eq!(v.items.len(), 3);
    assert_eq!(v.items[0].item.text, "导出支持 CSV");
    assert_eq!(v.items[1].item.kind, ItemKind::Scope);
    assert_eq!(v.items[2].item.kind, ItemKind::Scope);
    assert!(v.missing.is_empty(), "分期限定语不能触发可能遗漏：{:?}", v.missing);

    let v = rig.confirm(&id, &[RAN]).await;
    assert_eq!(v.acceptance.state, AcceptanceState::Passed, "{:?}", v.items);
    assert_eq!(v.items.len(), 3, "审查把分期限定语放进 omitted 也不得补回为新条目");
    assert_eq!(v.items[1].item.evidence.code, ["src/export.rs"]);
    assert_eq!(v.items[2].item.source.as_deref(), Some("scope"));
    let prompt = &lock(&calls)[0].prompt;
    assert!(prompt.contains("## 改动文件清单") && prompt.contains("- src/export.rs") && prompt.contains("[范围约束] 不要修改其他文件"));
}

/// 提前收尾拦截：普通模式检测到未闭环时不报「已完成」，置待处理、写未闭环提示并通知 Bot；
/// 核验模式遇到回合内未完成清单直接拦截，不许通过。
#[tokio::test]
async fn premature_wrapup_warns_in_normal_mode_and_blocks_in_acceptance_mode() {
    let rig = Rig::new(FEATURE);
    let bot = Bot::pair(&rig);
    // 1. 普通模式：Agent 回复含未勾选待办并提前收尾 -> 不得报已完成，提示未闭环
    let unfinished_script = "open('src/export.rs','w').write('pub fn to_csv() -> u8 { 1 }\\n')\nout = '已先完成第一步：\\n- [x] 实现导出函数\\n- [ ] 补充单元测试与文档\\n其余留待下一轮处理。'";
    rig.act(unfinished_script);
    let r = bot
        .call(
            &rig,
            "owner/start",
            json!({"project_id": rig.project, "agent": "mock-worker", "text": "1. 实现导出函数\n2. 补充单元测试与文档", "verify": false}),
        )
        .await
        .unwrap();
    let normal_id = r["task_id"].as_str().unwrap().to_string();
    for _ in 0..400 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        if !rig.db().is_task_busy(&normal_id).unwrap() {
            break;
        }
    }
    assert_eq!(rig.status(&normal_id), TaskStatus::Attention, "普通模式提前收尾不得置 Done");
    let n = rig.notices();
    assert!(n.iter().any(|t| t.contains("未闭环")), "普通模式应提示未闭环：{n:?}");
    assert!(!n.iter().any(|t| t == "已完成"), "普通模式未闭环不得报已完成：{n:?}");
    let d = rig.db().task_detail(&normal_id).unwrap();
    assert!(
        d.items.iter().any(|i| i.kind == devpulse_core::model::ItemKind::Notice && i.payload["type"] == "unclosed_checklist"),
        "应写入 unclosed_checklist 提示条目"
    );
    let news = bot.news(&rig);
    assert_eq!(news.len(), 1);
    assert_eq!(news[0]["body"]["completed"], json!(false));
    assert_eq!(news[0]["body"]["unclosed"], json!(true));
    assert!(news[0]["body"]["result_excerpt"].as_str().unwrap().contains("未闭环"));

    // 2. 核验模式：即便测试与审查都给 done，但回合内 planSnapshot 仍有未完成步骤 -> 强制拦截为 Gap
    rig.act(FEATURE);
    rig.model(&["codex"], |_| {
        Ok(r#"{"items":[{"n":1,"verdict":"done","code":[{"path":"src/export.rs","snippet":"pub fn to_csv() -> u8 { 1 }"}],"tests":[{"path":"src/export.rs","name":"csv_has_header"}]}],"omitted":[]}"#.into())
    });
    let verified_id = rig.create("导出支持 CSV").await;
    rig.settle(&verified_id).await;
    let last_turn = rig.db().task_detail(&verified_id).unwrap().turns.last().unwrap().id.clone();
    rig.db()
        .append_item(
            &last_turn,
            devpulse_core::model::ItemKind::Todo,
            None,
            &json!({
                "type": "planSnapshot",
                "plan": [
                    {"step": "写代码", "status": "completed"},
                    {"step": "补齐剩余文档", "status": "pending"}
                ]
            }),
        )
        .unwrap();
    // 确认测试命令并触发带 turn_id 的核验：因为回合 Todo 仍有 pending，必须被拦截
    rig.engine.acceptance_set_commands(&verified_id, &[RAN.into()]).await.unwrap();
    rig.settle(&verified_id).await;
    rig.engine.acceptance_begin(&verified_id, Some(&last_turn), true).unwrap();
    let v = rig.settle(&verified_id).await;
    assert_eq!(v.acceptance.state, AcceptanceState::Gap, "核验模式应拦截未完成清单的提前收尾");
    assert_eq!(rig.status(&verified_id), TaskStatus::Attention);
    assert!(v.acceptance.report.blocked);
    assert!(v.acceptance.note.contains("提前收尾"), "note={}", v.acceptance.note);
}
