//! 用假 Agent 走完整条链：真实的 Git 仓库、真实的子进程，只有模型是脚本。

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use devpulse_core::ids;

use super::*;
use crate::agents::AgentConfig;

/// 每收到一条消息就执行同目录 `act.py`，由它决定改什么文件、答什么。
const AGENT: &str = r#"#!/usr/bin/env python3
import sys, json, os, time, re
here = os.path.dirname(os.path.abspath(sys.argv[0]))
me = os.path.basename(sys.argv[0])
def say(o): print(json.dumps(o), flush=True)
for raw in sys.stdin:
    m = json.loads(raw)
    if m.get("type") != "user": continue
    c = m["message"]["content"]
    text = c if isinstance(c, str) else "\n".join(x.get("text","") for x in c)
    open(os.path.join(here, "log.jsonl"), "a").write(json.dumps({"me": me, "text": text}) + "\n")
    say({"type":"system","subtype":"init","session_id":"s","model":"m"})
    r = re.search(r"本棒职责：(\S+)", text)
    ns = {"me": me, "text": text, "role": r.group(1) if r else "", "fail": None, "block": {"summary": "好了"}, "body": "正文"}
    exec(open(os.path.join(here, "act.py")).read(), ns)
    if ns["fail"]:
        say({"type":"result","subtype":"error_during_execution","is_error":True,"result":ns["fail"]})
        continue
    out = ns["body"]
    if ns["block"] is not None: out += "\n\n```relay-handoff\n" + json.dumps(ns["block"], ensure_ascii=False) + "\n```\n"
    say({"type":"assistant","message":{"model":"m","content":[{"type":"text","text":out}]}})
    say({"type":"result","subtype":"success","result":out,"usage":{"input_tokens":5,"output_tokens":2}})
"#;

struct Rig {
    dir: tempfile::TempDir,
    engine: Arc<Engine>,
    project: String,
}

impl Rig {
    fn new(act: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(repo.join("keep.txt"), "keep\n").unwrap();
        for args in [&["init", "-q", "-b", "main"][..], &["add", "-A"], &["-c", "user.name=T", "-c", "user.email=t@localhost", "commit", "-q", "-m", "c"]] {
            git::run(&repo, args).unwrap();
        }
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), root.join("data"), Arc::new(|_: EngineEvent| {}));
        for id in ["carbon", "opus", "grok"] {
            let bin = root.join(id);
            std::fs::write(&bin, AGENT).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            engine
                .agents_save(AgentConfig {
                    id: format!("mock-{id}"),
                    name: id.into(),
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
        }
        let project = lock(&store).add_project("demo", &repo.to_string_lossy(), None).unwrap().project.id;
        let rig = Rig { dir, engine, project };
        rig.act(act);
        rig
    }

    fn act(&self, body: &str) {
        std::fs::write(self.dir.path().join("act.py"), body).unwrap();
    }

    fn plan(&self) -> RelayPlan {
        let leg = |role, e: &str| NewRelayLeg { role, engine: format!("mock-{e}"), model: None, effort: None, instruction: String::new() };
        RelayPlan {
            auto: false,
            legs: vec![leg(RelayRole::Plan, "carbon"), leg(RelayRole::Execute, "opus"), leg(RelayRole::Review, "grok")],
            criteria: vec!["a 改成 ONE".into()],
            allowed_paths: vec!["src/".into()],
            forbidden_paths: vec![],
            verify_commands: vec!["grep -q ONE src/a.txt".into()],
        }
    }

    async fn create(&self) -> (String, PathBuf) {
        self.create_with(self.plan()).await
    }

    async fn create_auto(&self) -> (String, PathBuf) {
        self.create_with(RelayPlan { auto: true, ..self.plan() }).await
    }

    async fn create_with(&self, plan: RelayPlan) -> (String, PathBuf) {
        let input = NewTask { project_id: Some(self.project.clone()), ..Default::default() };
        let first = DispatchInput { text: "把 one 改成 ONE；禁止动 keep.txt".into(), ..Default::default() };
        let d = self.engine.relay_create(input, first, plan).await.unwrap();
        let cwd = self.engine.relay_cwd(&d.task.id).unwrap();
        (d.task.id, cwd)
    }

    /// 等到不再运行、没有后台处理，自动补问也已结束。
    async fn settle(&self, id: &str) -> RelayView {
        for _ in 0..400 {
            tokio::time::sleep(Duration::from_millis(25)).await;
            let v = self.engine.relay_view(id).await.unwrap().unwrap();
            if !v.busy && v.chain.status != "running" && !lock(self.engine.store()).is_task_busy(id).unwrap() {
                return v;
            }
        }
        panic!("等待接力停下超时：{:?}", self.engine.relay_view(id).await.unwrap().unwrap().chain);
    }

    async fn confirm(&self, id: &str, ordinal: i64) -> RelayView {
        self.engine.relay_confirm(id, RelayDecision { ordinal, ..Default::default() }).await.unwrap();
        self.settle(id).await
    }

    fn sent(&self) -> Vec<(String, String)> {
        let raw = std::fs::read_to_string(self.dir.path().join("log.jsonl")).unwrap();
        raw.lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .map(|v| (v["me"].as_str().unwrap().into(), v["text"].as_str().unwrap().into()))
            .collect()
    }

    fn status(&self, id: &str) -> TaskStatus {
        lock(self.engine.store()).get_task(id).unwrap().status
    }
}

fn read(cwd: &Path, f: &str) -> String {
    std::fs::read_to_string(cwd.join(f)).unwrap()
}

#[tokio::test]
async fn silent_leg_is_nudged_once_and_cannot_be_confirmed_empty() {
    // 第一次什么都不说，补问后给出交接块
    let rig = Rig::new("body = '' if '还没有交接内容' not in text else '补上的定稿'\nblock = {'summary':'改一行'} if body else None\n");
    let (id, _) = rig.create().await;
    let v = rig.settle(&id).await;
    let l = v.chain.current_leg().unwrap();
    assert_eq!((l.status.as_str(), l.state.output.as_str(), rig.sent().len()), ("awaiting", "补上的定稿", 2));
    assert!(l.state.packet.is_some());

    // 一直不说：只补问一次，停在卡片上，不允许空手交棒
    let rig = Rig::new("body = ''\nblock = None\n");
    let (id, _) = rig.create().await;
    let v = rig.settle(&id).await;
    assert_eq!((v.chain.current_leg().unwrap().status.as_str(), rig.sent().len()), ("awaiting", 2));
    let empty = rig.engine.relay_confirm(&id, RelayDecision { ordinal: 1, ..Default::default() }).await;
    assert!(empty.unwrap_err().to_string().contains("没有任何产出"));
    rig.act(HAPPY);
    rig.engine.relay_confirm(&id, RelayDecision { ordinal: 1, note: "直接改第一行".into(), ..Default::default() }).await.unwrap();
    assert_eq!(rig.settle(&id).await.chain.current, 2);
    rig.engine.shutdown().await;
}

const HAPPY: &str = r#"
if role == "规划":
    body = "定稿：改 src/a.txt 第 1 行"
    block = {"summary":"改一行","steps":["one→ONE"],"must_read":[{"path":"src/a.txt","lines":"1-2","why":"目标行"}],"inferences":[{"claim":"没人引用 keep","path":"keep.txt"}]}
elif role == "执行":
    open("src/a.txt","w").write("ONE\ntwo\n")
    block = {"summary":"已改","acceptance":[{"id":"AC-1","status":"met","evidence":"src/a.txt:1"}]}
else:
    block = {"summary":"符合","verdict":"pass","acceptance":[{"id":"AC-1","status":"met","evidence":"keep.txt:1"}]}
"#;

#[tokio::test]
async fn full_chain_stops_at_every_leg_and_hands_over_facts() {
    let rig = Rig::new(HAPPY);
    let (id, cwd) = rig.create().await;

    let v = rig.settle(&id).await;
    let l = v.chain.current_leg().unwrap();
    assert_eq!((v.chain.current, l.status.as_str(), rig.status(&id)), (1, "awaiting", TaskStatus::Attention), "棒末停在确认卡");
    assert_eq!(l.state.packet.as_ref().unwrap().summary, "改一行");
    assert_eq!(l.state.output, "定稿：改 src/a.txt 第 1 行", "交接块不混进正文");
    assert!(l.state.checks.as_ref().unwrap().refs.iter().any(|r| r.source == "inference" && r.exists && r.read == "none"));
    assert_eq!(rig.sent().len(), 1, "未确认不得自动进入下一棒");
    assert!(rig.engine.relay_confirm(&id, RelayDecision { ordinal: 2, ..Default::default() }).await.is_err(), "过期的确认被拒绝");

    let v = rig.confirm(&id, 1).await;
    let l = v.chain.current_leg().unwrap();
    let c = l.state.checks.as_ref().unwrap();
    assert_eq!((v.chain.current, l.status.as_str(), read(&cwd, "src/a.txt").as_str()), (2, "awaiting", "ONE\ntwo\n"));
    assert_eq!(c.changed.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["src/a.txt"]);
    assert!(c.violations.is_empty() && c.missing_criteria.is_empty() && c.snapshot_error.is_none(), "{c:?}");
    assert!(v.chain.verify.is_none(), "执行棒之后、检查棒之前才跑验证");

    let v = rig.confirm(&id, 2).await;
    let run = v.chain.verify.as_ref().unwrap();
    assert!(v.verify_fresh && run.results[0].passed(), "{run:?}");
    let l = v.chain.current_leg().unwrap();
    assert_eq!(l.state.packet.as_ref().unwrap().verdict.as_deref(), Some("pass"));
    assert!(l.state.checks.as_ref().unwrap().violations.is_empty());

    let v = rig.confirm(&id, 3).await;
    assert_eq!((v.chain.status.as_str(), rig.status(&id)), ("done", TaskStatus::Done));

    let sent = rig.sent();
    assert_eq!(sent.iter().map(|s| s.0.as_str()).collect::<Vec<_>>(), ["carbon", "opus", "grok"]);
    for (_, t) in &sent {
        assert!(t.contains("把 one 改成 ONE；禁止动 keep.txt") && t.contains("[AC-1] a 改成 ONE"), "原话与验收标准每棒都在\n{t}");
    }
    assert!(sent[1].1.contains("定稿：改 src/a.txt 第 1 行") && sent[1].1.contains("one\ntwo"), "定稿与必读代码内联");
    assert!(sent[2].1.contains("-one\n+ONE") && sent[2].1.contains("通过（退出码 0）"), "检查棒拿到 Diff 与真实测试结果\n{}", sent[2].1);
    let d = lock(rig.engine.store()).task_detail(&id).unwrap();
    assert_eq!(d.turns.len(), 3);
    assert!(!d.items.iter().any(|i| i.kind == ItemKind::UserMessage && i.payload.to_string().contains(RELAY_TAG)), "交接全文不落进对话气泡");

    // 结束后回到普通任务，能照常追问；内容一变，验证结果即过期
    std::fs::write(cwd.join("src/a.txt"), "ONE!\n").unwrap();
    assert!(!rig.engine.relay_view(&id).await.unwrap().unwrap().verify_fresh);
    rig.engine.shutdown().await;
}

#[tokio::test]
async fn violations_block_confirm_and_can_be_restored_or_accepted() {
    let rig = Rig::new(HAPPY);
    let (id, cwd) = rig.create().await;
    rig.settle(&id).await;
    rig.act(r#"
import os
open("src/a.txt","w").write("ONE\n")
os.remove("keep.txt")
open("stray.txt","w").write("x")
"#);
    let v = rig.confirm(&id, 1).await;
    let bad: Vec<String> = v.chain.current_leg().unwrap().state.checks.as_ref().unwrap().violations.iter().map(|v| v.path.clone()).collect();
    assert_eq!(bad, ["keep.txt", "stray.txt"], "删除允许范围外的文件也算越界");
    assert!(rig.engine.relay_confirm(&id, RelayDecision { ordinal: 2, ..Default::default() }).await.is_err());

    let v = rig.engine.relay_rollback(&id, 2, true).await.unwrap();
    assert_eq!((read(&cwd, "keep.txt").as_str(), read(&cwd, "src/a.txt").as_str(), cwd.join("stray.txt").exists()), ("keep\n", "ONE\n", false), "只还原越界文件");
    let l = v.chain.current_leg().unwrap();
    assert!(l.status == "awaiting" && l.state.checks.as_ref().unwrap().violations.is_empty());

    let v = rig.engine.relay_undo_rollback(&id).await.unwrap();
    assert!(cwd.join("stray.txt").exists() && !cwd.join("keep.txt").exists());
    assert_eq!(v.chain.current_leg().unwrap().state.checks.as_ref().unwrap().violations.len(), 2, "撤销后越界重新成立");

    rig.act(HAPPY);
    rig.engine.relay_confirm(&id, RelayDecision { ordinal: 2, accept_violations: true, ..Default::default() }).await.unwrap();
    let v = rig.settle(&id).await;
    assert_eq!(v.chain.current, 3);
    assert!(rig.sent().last().unwrap().1.contains("用户已接受本棒的越界改动"));
    rig.engine.shutdown().await;
}

#[tokio::test]
async fn read_only_leg_writes_are_reported() {
    let rig = Rig::new("open('src/a.txt','w').write('oops')\n");
    let (id, _) = rig.create().await;
    let v = rig.settle(&id).await;
    let c = v.chain.current_leg().unwrap().state.checks.clone().unwrap();
    assert!(c.violations.iter().any(|v| v.path == "src/a.txt" && v.reason.contains("规划棒不应改动")), "{c:?}");
    rig.engine.shutdown().await;
}

#[tokio::test]
async fn quota_exhaustion_keeps_site_then_continue_or_redo_with_undo() {
    let rig = Rig::new(HAPPY);
    let (id, cwd) = rig.create().await;
    rig.settle(&id).await;
    rig.act(r#"
open("src/a.txt","w").write("half\n")
fail = "You've hit your usage limit. Resets 5pm"
"#);
    let v = rig.confirm(&id, 1).await;
    let l = v.chain.current_leg().unwrap();
    assert_eq!((l.status.as_str(), l.state.failure_kind.as_deref()), ("interrupted", Some("quota_exhausted")), "{:?}", l.state.failure);
    assert_eq!(read(&cwd, "src/a.txt"), "half\n", "额度耗尽保留现场");
    let first_before = l.state.before.clone().unwrap();

    // 换 Agent 接着做：新 Agent 看得到半成品，棒前快照不变
    rig.act(HAPPY);
    let agent = Some(RelayAgent { engine: "mock-grok".into(), ..Default::default() });
    rig.engine.relay_run(&id, RelayRunMode::Continue, agent).await.unwrap();
    let v = rig.settle(&id).await;
    let l = v.chain.current_leg().unwrap();
    assert_eq!((l.status.as_str(), l.engine.as_str(), l.state.before.as_ref()), ("awaiting", "mock-grok", Some(&first_before)));
    let (who, text) = rig.sent().last().cloned().unwrap();
    assert!(who == "grok" && text.contains("接着做") && text.contains("+half"), "{text}");

    // 回退到第 1 棒前，再撤销：内容与各棒状态都回来
    let v = rig.engine.relay_rollback(&id, 1, false).await.unwrap();
    assert_eq!((v.chain.current, read(&cwd, "src/a.txt").as_str()), (1, "one\ntwo\n"));
    assert!(v.chain.legs.iter().all(|l| l.status == "pending"));
    let v = rig.engine.relay_undo_rollback(&id).await.unwrap();
    assert_eq!((v.chain.current, read(&cwd, "src/a.txt").as_str()), (2, "ONE\ntwo\n"));
    assert_eq!(v.chain.legs.iter().map(|l| l.status.as_str()).collect::<Vec<_>>(), ["confirmed", "awaiting", "pending"]);

    // 重做：回到棒前，并告诉新一次尝试上次做了什么
    rig.engine.relay_run(&id, RelayRunMode::Redo, None).await.unwrap();
    let v = rig.settle(&id).await;
    assert_eq!((v.chain.current, v.chain.current_leg().unwrap().status.as_str()), (2, "awaiting"));
    let text = rig.sent().last().unwrap().1.clone();
    assert!(text.contains("本棒此前的尝试") && !text.contains("+half"), "{text}");
    assert!(rig.engine.relay_undo_rollback(&id).await.is_err(), "重跑之后不再自动撤销，避免覆盖新改动");
    rig.engine.shutdown().await;
}

#[tokio::test]
async fn missing_block_passes_original_text_and_follow_up_replaces_it() {
    let rig = Rig::new("body = '没按格式的定稿'\nblock = None\n");
    let (id, _) = rig.create().await;
    let v = rig.settle(&id).await;
    let l = v.chain.current_leg().unwrap();
    assert!(l.status == "awaiting" && l.state.packet.is_none() && l.state.packet_error.as_deref().unwrap().contains("交接块"), "{l:?}");

    // 追问视为本棒的补充：重新产出并替换交接包
    rig.act(HAPPY);
    rig.engine.dispatch(&id, DispatchInput { text: "补上交接块".into(), ..Default::default() }).await.unwrap();
    let v = rig.settle(&id).await;
    let l = v.chain.current_leg().unwrap();
    assert_eq!((v.chain.current, l.status.as_str(), l.state.packet_error.as_ref()), (1, "awaiting", None));
    assert!(rig.sent().last().unwrap().1.contains("接力仍停在本棒"));
    let other = DispatchInput { text: "x".into(), agent: Some("mock-grok".into()), ..Default::default() };
    assert!(rig.engine.dispatch(&id, other).await.is_err(), "接力中换 Agent 要走卡片");

    // 又没给交接块：下一棒拿到原文而不是空白
    rig.act("body = '没按格式的定稿'\nblock = None\n");
    rig.engine.dispatch(&id, DispatchInput { text: "再来".into(), ..Default::default() }).await.unwrap();
    rig.settle(&id).await;
    rig.act(HAPPY);
    rig.confirm(&id, 1).await;
    let text = rig.sent().last().unwrap().1.clone();
    assert!(text.contains("没有给出合格的交接块") && text.contains("没按格式的定稿"), "{text}");
    rig.engine.shutdown().await;
}

#[tokio::test]
async fn failed_review_appends_rework_and_end_releases_task() {
    let rig = Rig::new(HAPPY);
    let (id, cwd) = rig.create().await;
    rig.settle(&id).await;
    rig.act("open('src/a.txt','w').write('wrong\\n')\n");
    rig.confirm(&id, 1).await;
    rig.act(r#"block = {"summary":"没改对","verdict":"rework","steps":["改成 ONE"]}"#);
    let v = rig.confirm(&id, 2).await;
    assert_eq!(v.chain.verify.as_ref().unwrap().results[0].exit_code, Some(1), "测试失败如实记录，不阻止检查");
    assert!(rig.sent().last().unwrap().1.contains("未通过（退出码 1）"));

    rig.act(HAPPY);
    let leg = |role, e: &str| NewRelayLeg { role, engine: e.into(), model: None, effort: None, instruction: String::new() };
    let append = vec![leg(RelayRole::Execute, "mock-opus"), leg(RelayRole::Review, "mock-grok")];
    rig.engine.relay_confirm(&id, RelayDecision { ordinal: 3, append, note: "别碰第二行".into(), ..Default::default() }).await.unwrap();
    let v = rig.settle(&id).await;
    assert_eq!((v.chain.current, v.chain.legs.len(), read(&cwd, "src/a.txt").as_str()), (4, 5, "ONE\ntwo\n"));
    let text = rig.sent().last().unwrap().1.clone();
    assert!(text.contains("需要返工") && text.contains("改成 ONE") && text.contains("别碰第二行"), "{text}");

    let v = rig.engine.relay_verify(&id, None).await.unwrap();
    assert!(v.verify_fresh && v.chain.verify.unwrap().results[0].passed());

    let v = rig.engine.relay_end(&id).await.unwrap();
    assert_eq!((v.chain.status.as_str(), rig.status(&id)), ("ended", TaskStatus::Done));
    assert_eq!(read(&cwd, "src/a.txt"), "ONE\ntwo\n", "结束接力不动文件");
    rig.engine.dispatch(&id, DispatchInput { text: "普通追问".into(), ..Default::default() }).await.unwrap();
    rig.settle(&id).await;
    assert!(!rig.sent().last().unwrap().1.contains("接力仍停在本棒"));

    // 在已有任务上再次发起：带上此前的原话
    let first = DispatchInput { text: "第二件事".into(), ..Default::default() };
    rig.engine.relay_start(&id, first, rig.plan()).await.unwrap();
    rig.settle(&id).await;
    let text = rig.sent().last().unwrap().1.clone();
    assert!(text.contains("第二件事") && text.contains("任务此前的情况") && text.contains("普通追问"), "{text}");

    // 删除任务清掉各棒快照引用
    let repo = rig.dir.path().join("repo");
    let refs = || git::run(&repo, &["for-each-ref", "refs/devpulse/relay"]).unwrap();
    assert!(!refs().is_empty());
    rig.engine.delete_task(&id).await.unwrap();
    assert!(refs().is_empty(), "{}", refs());
    rig.engine.shutdown().await;
}

#[tokio::test]
async fn stop_keeps_site_and_rejects_without_git_or_bad_plan() {
    let rig = Rig::new("time = __import__('time'); open('src/a.txt','w').write('mid\\n') if role=='执行' else None\nif role=='执行': time.sleep(60)\n");
    let (id, cwd) = rig.create().await;
    rig.settle(&id).await;
    rig.engine.relay_confirm(&id, RelayDecision { ordinal: 1, ..Default::default() }).await.unwrap();
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        if read(&cwd, "src/a.txt") == "mid\n" {
            break;
        }
    }
    assert!(rig.engine.relay_confirm(&id, RelayDecision { ordinal: 2, ..Default::default() }).await.is_err(), "运行中不能确认");
    rig.engine.interrupt(&id).await.unwrap();
    let v = rig.settle(&id).await;
    let l = v.chain.current_leg().unwrap();
    assert_eq!((l.status.as_str(), read(&cwd, "src/a.txt").as_str()), ("interrupted", "mid\n"));
    assert!(l.state.after.is_some(), "中断也要有棒后快照");

    let n = lock(rig.engine.store()).list_tasks().unwrap().len();
    let first = || DispatchInput { text: "x".into(), ..Default::default() };
    let mut one = rig.plan();
    one.legs.truncate(1);
    let input = NewTask { project_id: Some(rig.project.clone()), ..Default::default() };
    assert!(rig.engine.relay_create(input.clone(), first(), one).await.is_err());
    assert!(rig.engine.relay_create(NewTask { scratch: true, ..Default::default() }, first(), rig.plan()).await.is_err());
    let plain = rig.dir.path().join(format!("plain-{}", ids::new_id()));
    std::fs::create_dir_all(&plain).unwrap();
    let p = lock(rig.engine.store()).add_project("plain", &plain.to_string_lossy(), None).unwrap().project.id;
    assert!(rig.engine.relay_create(NewTask { project_id: Some(p), ..Default::default() }, first(), rig.plan()).await.is_err(), "非 Git 目录不能接力");
    assert_eq!(lock(rig.engine.store()).list_tasks().unwrap().len(), n, "失败不留空任务");
    rig.engine.shutdown().await;
}

#[tokio::test]
async fn auto_chain_runs_to_the_end_without_confirmation() {
    let rig = Rig::new(HAPPY);
    let (id, cwd) = rig.create_auto().await;
    let v = rig.settle(&id).await;
    assert_eq!((v.chain.status.as_str(), rig.status(&id), read(&cwd, "src/a.txt").as_str()), ("done", TaskStatus::Done, "ONE\ntwo\n"), "{:?}", v.chain);
    assert!(v.chain.legs.iter().all(|l| l.status == "confirmed" && l.state.auto_passed && l.state.hold.is_none()));
    assert!(v.verify_fresh && v.chain.verify.as_ref().unwrap().results[0].passed());
    let sent = rig.sent();
    assert_eq!(sent.iter().map(|s| s.0.as_str()).collect::<Vec<_>>(), ["carbon", "opus", "grok"]);
    assert!(sent[1].1.contains("用户没有看过") && !sent[1].1.contains("由用户确认"), "不能把自动放行说成用户确认\n{}", sent[1].1);
    rig.engine.shutdown().await;
}

#[tokio::test]
async fn auto_reworks_until_review_passes_or_gives_up() {
    // 第一次执行没改对，检查打回，自动返工后通过
    let rework = r#"
if role == "执行":
    open("src/a.txt","w").write("ONE\ntwo\n" if "要补的" in text else "TWO\n")
    block = {"summary":"已改","acceptance":[{"id":"AC-1","status":"met","evidence":"src/a.txt:1"}]}
elif role == "检查":
    good = open("src/a.txt").read().startswith("ONE")
    block = {"summary":"结论","verdict":"pass" if good else "rework","steps":[] if good else ["要补的"],"acceptance":[{"id":"AC-1","status":"met" if good else "not_met","evidence":""}]}
"#;
    let rig = Rig::new(rework);
    let (id, _) = rig.create_auto().await;
    let v = rig.settle(&id).await;
    assert_eq!((v.chain.status.as_str(), v.chain.legs.len()), ("done", 5), "{:?}", v.chain);
    assert_eq!(rig.sent().iter().map(|s| s.0.as_str()).collect::<Vec<_>>(), ["carbon", "opus", "grok", "opus", "grok"]);

    // 一直不过：两轮后停下，不会无限消耗额度
    let rig = Rig::new(&rework.replace("good = ", "good = False and "));
    let (id, _) = rig.create_auto().await;
    let v = rig.settle(&id).await;
    let l = v.chain.current_leg().unwrap();
    assert_eq!((v.chain.status.as_str(), v.chain.legs.len(), l.status.as_str(), rig.status(&id)), ("awaiting", 7, "awaiting", TaskStatus::Attention));
    assert!(l.state.hold.as_deref().unwrap().contains("返工 2 轮"), "{:?}", l.state.hold);
    rig.engine.shutdown().await;
}

#[tokio::test]
async fn auto_stops_when_a_human_is_needed() {
    let on_exec = |body: &str| HAPPY.replace("open(\"src/a.txt\",\"w\").write(\"ONE\\ntwo\\n\")", body);
    let cases = [
        (on_exec("open('keep.txt','w').write('x')"), 2, "越界"),
        (HAPPY.replace("\"summary\":\"已改\"", "\"summary\":\"停\",\"blocked\":\"源码里没有这个函数\""), 2, "方案与源码不符"),
        ("body = '没按格式'\nblock = None\n".into(), 1, "交接内容"),
        // 检查棒说通过，但 Runner 跑的验证没过
        (on_exec("open('src/a.txt','w').write('uno\\n')"), 3, "验证命令没有通过"),
        (HAPPY.replace("\"verdict\":\"pass\",\"acceptance\":[{\"id\":\"AC-1\",\"status\":\"met\"", "\"verdict\":\"pass\",\"acceptance\":[{\"id\":\"AC-1\",\"status\":\"unknown\""), 3, "验收标准"),
    ];
    for (act, at, why) in cases {
        let rig = Rig::new(&act);
        let (id, _) = rig.create_auto().await;
        let v = rig.settle(&id).await;
        let l = v.chain.current_leg().unwrap();
        assert_eq!((v.chain.status.as_str(), v.chain.current, l.status.as_str(), rig.status(&id)), ("awaiting", at, "awaiting", TaskStatus::Attention), "{why}：{l:?}");
        assert!(l.state.hold.as_deref().is_some_and(|h| h.contains(why)), "{why}：{:?}", l.state.hold);
        rig.engine.shutdown().await;
    }

    // 额度耗尽：保留现场停下，换 Agent 接着做之后继续自动往下走
    let rig = Rig::new(&format!("{HAPPY}\nif me == 'opus':\n    fail = \"You've hit your usage limit. Resets 5pm\"\n"));
    let (id, _) = rig.create_auto().await;
    let v = rig.settle(&id).await;
    let l = v.chain.current_leg().unwrap();
    assert_eq!((v.chain.current, l.status.as_str(), l.state.failure_kind.as_deref(), rig.status(&id)), (2, "interrupted", Some("quota_exhausted"), TaskStatus::Attention));
    rig.engine.relay_run(&id, RelayRunMode::Continue, Some(RelayAgent { engine: "mock-grok".into(), ..Default::default() })).await.unwrap();
    assert_eq!(rig.settle(&id).await.chain.status, "done");
    rig.engine.shutdown().await;
}

#[tokio::test]
async fn mode_can_be_switched_midway() {
    let rig = Rig::new(&format!("import time\ntime.sleep(0.4)\n{HAPPY}"));
    let (id, _) = rig.create_auto().await;
    // 第 1 棒还在跑时改成半自动：跑完停下
    assert!(!rig.engine.relay_set_auto(&id, false).await.unwrap().chain.auto);
    let v = rig.settle(&id).await;
    let l = v.chain.current_leg().unwrap();
    assert_eq!((v.chain.current, l.status.as_str(), l.state.hold.as_ref(), rig.status(&id)), (1, "awaiting", None, TaskStatus::Attention));
    // 改回全自动不会替用户放行当前这一棒，之后各棒自动
    rig.engine.relay_set_auto(&id, true).await.unwrap();
    assert_eq!(rig.settle(&id).await.chain.current, 1);
    let v = rig.confirm(&id, 1).await;
    assert_eq!(v.chain.status, "done");
    assert_eq!(v.chain.legs.iter().map(|l| l.state.auto_passed).collect::<Vec<_>>(), [false, true, true]);
    rig.engine.shutdown().await;
}
