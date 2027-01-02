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
    out = "全部完成，测试均已通过"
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
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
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
        let project = lock(&store).add_project("demo", &repo.to_string_lossy(), None).unwrap().project.id;
        let rig = Rig { dir, engine, project, events };
        rig.act(act);
        rig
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
    assert!(n.iter().all(|t| !t.contains("完成") && !t.contains("通过")), "{n:?}");
    assert!(n.iter().any(|t| t.contains("缺口")), "{n:?}");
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

/// 场景 8：有缺口时追问一句只读问题，缺口不会被洗成完成。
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
    assert!(rig.notices().iter().any(|t| t.starts_with("已回答 · 有缺口")));
}

/// 场景 10：有缺口且闲置超过归档期限，不归档，工作区保留。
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
