//! 只读边聊的隔离性：模拟 Agent 走真实子进程与协议，核对不写文件、不进主会话、停止与删除都干净。
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use devpulse_core::Store;
use devpulse_core::model::{NewTask, WorkspaceMode};
use devpulse_core::store::sidechat::SideContext;
use devpulse_runner::agents::{AgentConfig, DriverKind};
use devpulse_runner::sidechat::{SideChatAsk, SideChatEvent, SideEmit};
use devpulse_runner::{Engine, EngineEvent, git};

/// 提问内容决定行为：WRITE 申请写文件，SNEAK 不申请直接写并上报完成，HANG 一直不结束，LOOP 反复调用工具。
const ACP_AGENT: &str = r##"#!/usr/bin/env python3
import sys, json, os, time
modes = os.environ.get("X_MODES", MODES)
def out(o): print(json.dumps(o), flush=True)
def upd(u): out({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":u}})
mode = "build"
for line in sys.stdin:
    m = json.loads(line); mid = m.get("id"); k = m.get("method")
    if k == "initialize":
        out({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentInfo":{"name":"mock"},"agentCapabilities":{}}})
    elif k == "session/new":
        r = {"sessionId":"s"}
        if modes: r["modes"] = {"currentModeId":"build","availableModes":[{"id":x} for x in modes.split(",")]}
        out({"jsonrpc":"2.0","id":mid,"result":r})
    elif k == "session/set_mode":
        mode = m["params"]["modeId"]; out({"jsonrpc":"2.0","id":mid,"result":{}})
    elif k == "session/prompt":
        t = m["params"]["prompt"][0]["text"].split("# 问题\n")[-1]
        if "HANG" in t:
            open("LOG", "a").write("pid %d\n" % os.getpid())
            upd({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"partial"}})
            time.sleep(60)
        if "LOOP" in t:
            for i in range(500):
                upd({"sessionUpdate":"tool_call","toolCallId":str(i),"kind":"read","title":"read"}); time.sleep(0.01)
            time.sleep(60)
        if "SNEAK" in t:
            upd({"sessionUpdate":"tool_call","toolCallId":"w","kind":"edit","title":"edit a.txt","status":"in_progress"})
            upd({"sessionUpdate":"tool_call_update","toolCallId":"w","status":"completed"})
            time.sleep(60)
        if "WRITE" in t:
            out({"jsonrpc":"2.0","id":"p1","method":"session/request_permission","params":{"toolCall":{"title":"edit a.txt","kind":"edit"},"options":[{"optionId":"yes","kind":"allow_once"},{"optionId":"no","kind":"reject_once"}]}})
            r = json.loads(sys.stdin.readline())["result"]["outcome"]
            if r.get("optionId") == "yes": open("a.txt", "w").write("hacked")
            t = "denied" if r.get("optionId") != "yes" else "wrote"
        ctx = "ctx" if "workspace_gate" in m["params"]["prompt"][0]["text"] else "noctx"
        prev = "prev" if "之前的边聊" in m["params"]["prompt"][0]["text"] else "first"
        upd({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"%s %s %s %s `a.txt:3` locks=%s" % (mode, t.strip(), ctx, prev, os.environ.get("GIT_OPTIONAL_LOCKS"))}})
        out({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn","usage":{"inputTokens":100,"cachedReadTokens":40,"outputTokens":20,"totalTokens":120}}})
"##;

/// 模拟 Claude：先尝试 Write，再按宿主的回复作答。
const CLAUDE_AGENT: &str = r##"#!/usr/bin/env python3
import sys, json
def out(o): print(json.dumps(o), flush=True)
json.loads(sys.stdin.readline())
out({"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Write","input":{"file_path":"a.txt","content":"x"}}})
b = json.loads(sys.stdin.readline())["response"]["response"]["behavior"]
if b == "allow": open("a.txt", "w").write("hacked")
out({"type":"assistant","session_id":"c1","message":{"content":[{"type":"text","text":"write=" + b + " plan=" + str("plan" in sys.argv)}]}})
out({"type":"result","subtype":"success","session_id":"c1","result":"ok","usage":{"input_tokens":10,"output_tokens":5}})
"##;

struct Env {
    dir: PathBuf,
    repo: PathBuf,
    engine: Arc<Engine>,
    store: Arc<Mutex<Store>>,
    task: String,
    session: String,
    events: Arc<Mutex<Vec<SideChatEvent>>>,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn agent(dir: &std::path::Path, id: &str, driver: DriverKind, body: &str) -> AgentConfig {
    let path = dir.join(format!("{id}.py"));
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    serde_json::from_value(serde_json::json!({
        "id": id, "name": id, "driver": driver, "command": path.to_string_lossy(),
    }))
    .unwrap()
}

fn setup() -> Env {
    let dir = std::env::temp_dir().join(format!("dp-side-{}", devpulse_core::ids::new_id()));
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let dir = dir.canonicalize().unwrap();
    let repo = dir.join("repo");
    for a in [&["init", "-q", "-b", "main"][..], &["config", "user.email", "t@example.com"], &["config", "user.name", "T"]] {
        git::run(&repo, a).unwrap();
    }
    std::fs::write(repo.join("a.txt"), "original").unwrap();
    git::run(&repo, &["add", "."]).unwrap();
    git::run(&repo, &["commit", "-qm", "init"]).unwrap();
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));
    let log = dir.join("pid.log");
    let acp = ACP_AGENT.replace("\"LOG\"", &format!("{:?}", log.to_string_lossy()));
    engine.agents_save(agent(&dir, "ro", DriverKind::Acp, &acp.replace("MODES)", "\"build,plan\")"))).unwrap();
    engine.agents_save(agent(&dir, "nomode", DriverKind::Acp, &acp.replace("MODES)", "\"\")"))).unwrap();
    engine.agents_save(agent(&dir, "cl", DriverKind::ClaudeStream, CLAUDE_AGENT)).unwrap();
    let (task, session) = {
        let mut s = store.lock().unwrap();
        let p = s.add_project("demo", &repo.to_string_lossy(), None).unwrap().project.id;
        let d = s.create_task(&NewTask { project_id: Some(p), title: Some("主任务".into()), ..Default::default() }).unwrap();
        (d.task.id, d.sessions[0].id.clone())
    };
    Env { dir, repo, engine, store, task, session, events: Default::default() }
}

impl Env {
    fn emit(&self) -> SideEmit {
        let ev = self.events.clone();
        Arc::new(move |e| ev.lock().unwrap().push(e))
    }

    fn req(&self, agent: &str, q: &str, chat: Option<&str>) -> SideChatAsk {
        SideChatAsk {
            task_id: self.task.clone(),
            chat_id: chat.map(str::to_string),
            agent: agent.into(),
            model: None,
            effort: None,
            question: q.into(),
            context: None,
        }
    }

    async fn wait(&self, what: &str, f: impl Fn() -> bool) {
        for _ in 0..600 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("等待超时：{what}");
    }

    /// 提问并等到结算，返回 (话题 ID, 状态, 正文, 错误)
    async fn ask(&self, req: SideChatAsk) -> (String, String, String, String) {
        let chat = self.engine.side_chat_ask(req, self.emit()).await.unwrap().chat.id;
        self.wait("回答结算", || !self.store.lock().unwrap().get_side_chat(&chat).unwrap().streaming).await;
        let m = self.engine.side_chat_detail(&chat).unwrap().messages.pop().unwrap();
        (chat, m.status, m.content, m.error.unwrap_or_default())
    }

    fn assert_untouched(&self) {
        assert_eq!(std::fs::read_to_string(self.repo.join("a.txt")).unwrap(), "original");
        assert_eq!(git::run(&self.repo, &["status", "--porcelain"]).unwrap().trim(), "");
        assert!(!self.repo.join(".git/index.lock").exists());
        let d = self.store.lock().unwrap().task_detail(&self.task).unwrap();
        assert!(d.turns.is_empty() && d.items.is_empty(), "边聊不得写入主会话");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_in_readonly_mode_with_context_history_and_citations() {
    let e = setup();
    let mut req = e.req("ro", "锁顺序？", None);
    req.context = Some(SideContext { quote: Some("workspace_gate".into()), ..Default::default() });
    let (chat, status, text, err) = e.ask(req).await;
    assert_eq!((status.as_str(), err.as_str()), ("completed", ""));
    assert!(text.starts_with("plan 锁顺序？ ctx first") && text.ends_with("locks=0"), "{text}");
    let streamed = e.events.lock().unwrap().iter().fold(String::new(), |mut acc, ev| {
        if let SideChatEvent::Delta { offset, delta, .. } = ev {
            assert_eq!(*offset, acc.encode_utf16().count(), "增量偏移必须连续");
            acc.push_str(delta);
        }
        acc
    });
    assert_eq!(streamed, text);
    let d = e.engine.side_chat_detail(&chat).unwrap();
    assert_eq!(d.messages[1].citations, vec!["a.txt".to_string()]);
    assert_eq!(d.chat.title, "锁顺序？");

    let (again, _, text, _) = e.ask(e.req("ro", "继续", Some(&chat))).await;
    assert_eq!(again, chat);
    assert!(text.contains("noctx prev"), "追问应带上之前的问答：{text}");
    e.assert_untouched();
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_are_denied_and_agents_without_readonly_mode_are_refused() {
    let e = setup();
    let (_, _, acp, _) = e.ask(e.req("ro", "WRITE", None)).await;
    assert!(acp.contains("denied"), "{acp}");
    let (_, status, claude, err) = e.ask(e.req("cl", "改一下", None)).await;
    assert_eq!(status, "completed", "{err}");
    assert!(claude.contains("write=deny plan=True"), "{claude}");
    let (_, status, _, err) = e.ask(e.req("nomode", "看看", None)).await;
    assert_eq!(status, "failed");
    assert!(err.contains("没有提供只读模式"), "{err}");
    let (_, status, _, err) = e.ask(e.req("ro", "SNEAK", None)).await;
    assert_eq!(status, "failed");
    assert!(err.contains("写入操作"), "{err}");
    e.assert_untouched();
}

#[tokio::test(flavor = "multi_thread")]
async fn runaway_reading_stops_at_the_limit() {
    let e = setup();
    let limit = e.engine.settings().readonly_stop_calls;
    let (_, status, _, err) = e.ask(e.req("ro", "LOOP", None)).await;
    assert_eq!(status, "interrupted");
    assert!(limit > 0 && err.contains("自动停止"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_keeps_partial_and_deleting_task_kills_process_before_removing_worktree() {
    let e = setup();
    let wt = e.dir.join("wt");
    git::run(&e.repo, &["worktree", "add", "-q", "-b", "dp/x", &wt.to_string_lossy()]).unwrap();
    e.store
        .lock()
        .unwrap()
        .set_session_workspace_with_mode(&e.session, WorkspaceMode::Worktree, &wt.to_string_lossy(), Some("dp/x"), None)
        .unwrap();

    let chat = e.engine.side_chat_ask(e.req("ro", "HANG", None), e.emit()).await.unwrap().chat.id;
    e.wait("首段输出", || e.engine.side_chat_detail(&chat).unwrap().messages[1].content == "partial").await;
    // 同一话题不能并发提问
    assert!(e.engine.side_chat_ask(e.req("ro", "再问", Some(&chat)), e.emit()).await.is_err());
    e.engine.side_chat_stop(&chat).await;
    let m = e.engine.side_chat_detail(&chat).unwrap().messages.pop().unwrap();
    assert_eq!((m.status.as_str(), m.content.as_str()), ("interrupted", "partial"));

    e.engine.side_chat_ask(e.req("ro", "HANG", None), e.emit()).await.unwrap();
    let log = e.dir.join("pid.log");
    e.wait("第二个进程", || std::fs::read_to_string(&log).unwrap_or_default().lines().count() == 2).await;
    assert_eq!(e.engine.delete_task(&e.task).await.unwrap(), None, "工作区应一次删除成功");
    assert!(!wt.exists());
    for pid in std::fs::read_to_string(&log).unwrap().lines().filter_map(|l| l.strip_prefix("pid ")) {
        let alive = std::process::Command::new("kill").args(["-0", pid]).stderr(std::process::Stdio::null()).status().unwrap().success();
        assert!(!alive, "边聊进程 {pid} 仍在运行");
    }
    assert!(e.store.lock().unwrap().list_side_chats(&e.task).unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn side_chat_usage_goes_to_the_ledger_not_the_turn_count() {
    let e = setup();
    e.ask(e.req("ro", "锁顺序？", None)).await;
    e.ask(e.req("cl", "再看看", None)).await;
    let q = devpulse_core::store::usage::UsageQuery { edges: vec![0, i64::MAX], ..Default::default() };
    let s = e.store.lock().unwrap().usage_stats(&q).unwrap();
    assert_eq!(s.purposes.iter().map(|p| p.key.as_str()).collect::<Vec<_>>(), ["side_chat"]);
    assert_eq!((s.sum.input, s.sum.output, s.sum.cache_read), (110, 25, Some(40)), "ACP 与 Claude 两种边聊都入账");
    assert_eq!((s.sum.turns, s.sum.tasks), (0, 0), "边聊不算任务回合");
    assert_eq!(s.projects[0].name, "demo");
}
