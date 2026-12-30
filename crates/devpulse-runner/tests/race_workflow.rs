//! 同题赛马的隔离、选优与清场：模拟 Agent 走真实子进程，Git 操作全部落在临时仓库。
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use devpulse_core::Store;
use devpulse_core::model::{NewTask, WorkspaceMode};
use devpulse_runner::agents::{AgentConfig, DriverKind};
use devpulse_runner::race::{ContestantSpec, CreateRaceRequest, RaceGroupDetail};
use devpulse_runner::{DispatchInput, Engine, EngineEvent, git};

/// 每路写一个以自己分支命名的已提交文件，再留一个未提交文件；HANG 不结束，FAIL 直接退出。
const AGENT: &str = r##"#!/usr/bin/env python3
import sys, json, os, time, subprocess
def out(o): print(json.dumps(o), flush=True)
def sh(*a): return subprocess.run(a, capture_output=True, text=True, check=True).stdout.strip()
for line in sys.stdin:
    m = json.loads(line); mid = m.get("id"); k = m.get("method")
    if k == "initialize":
        out({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentInfo":{"name":"mock"},"agentCapabilities":{}}})
    elif k == "session/new":
        out({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"s"}})
    elif k == "session/prompt":
        t = m["params"]["prompt"][-1]["text"]
        me = sys.argv[0].split("/")[-1][:-3]
        if me == "bad": sys.exit(3)
        if me == "slow": time.sleep(60)
        if "WORK" in t and os.path.exists("shared.txt"):
            br = sh("git", "branch", "--show-current").split("/")[-1]
            open("shared.txt", "w").write("base\n" + br + "\n")
            open("only-" + br + ".txt", "w").write("committed\n")
            sh("git", "add", "-A"); sh("git", "commit", "-qm", "work " + br)
            open("dirty.txt", "w").write("dirty " + br + "\n")
        out({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"done"}}}})
        out({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}})
"##;

struct Env {
    dir: PathBuf,
    repo: PathBuf,
    engine: Arc<Engine>,
    store: Arc<Mutex<Store>>,
    project: String,
    notices: Arc<Mutex<Vec<(String, String)>>>,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn g(dir: &Path, args: &[&str]) -> String {
    git::run(dir, args).unwrap().trim().to_string()
}

fn setup() -> Env {
    let dir = std::env::temp_dir().join(format!("dp-race-{}", devpulse_core::ids::new_id()));
    std::fs::create_dir_all(dir.join("repo")).unwrap();
    let dir = dir.canonicalize().unwrap();
    let repo = dir.join("repo");
    g(&repo, &["init", "-q", "-b", "main"]);
    g(&repo, &["config", "user.email", "t@example.com"]);
    g(&repo, &["config", "user.name", "T"]);
    std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
    std::fs::write(repo.join(".gitignore"), "*.log\n").unwrap();
    g(&repo, &["add", "."]);
    g(&repo, &["commit", "-qm", "init"]);
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let notices: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let sink = notices.clone();
    let engine = Engine::new(
        store.clone(),
        dir.join("data"),
        Arc::new(move |e: EngineEvent| {
            if let EngineEvent::Notify { title, body, .. } = e {
                sink.lock().unwrap().push((title, body));
            }
        }),
    );
    for id in ["ok", "bad", "slow"] {
        let path = dir.join(format!("{id}.py"));
        std::fs::write(&path, AGENT).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cfg: AgentConfig = serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "driver": DriverKind::Acp, "command": path.to_string_lossy(),
        }))
        .unwrap();
        engine.agents_save(cfg).unwrap();
    }
    let project = store.lock().unwrap().add_project("demo", &repo.to_string_lossy(), None).unwrap().project.id;
    Env { dir, repo, engine, store, project, notices }
}

impl Env {
    fn req(&self, agents: &[&str]) -> CreateRaceRequest {
        CreateRaceRequest {
            input: NewTask { project_id: Some(self.project.clone()), in_place: true, ..Default::default() },
            first: DispatchInput { text: "WORK 修复并发".into(), ..Default::default() },
            contestants: agents.iter().map(|a| ContestantSpec { engine: (*a).into(), model: None, effort: None }).collect(),
        }
    }

    async fn race(&self, agents: &[&str]) -> RaceGroupDetail {
        self.engine.race_create(self.req(agents)).await.unwrap()
    }

    /// 等全部停下。只看库里的状态，不调用会顺带校正进度的 `race_detail`。
    async fn settled(&self, id: &str) -> RaceGroupDetail {
        for _ in 0..1500 {
            if self.store.lock().unwrap().get_race(id).unwrap().status == "ready_to_pick" {
                return self.engine.race_detail(id).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("赛马未在时限内结束");
    }

    fn cwd(&self, task: &str) -> PathBuf {
        self.store.lock().unwrap().current_session(task).unwrap().cwd.unwrap().into()
    }

    fn main_untouched(&self, head: &str) {
        assert_eq!(g(&self.repo, &["rev-parse", "HEAD"]), head);
        assert_eq!(g(&self.repo, &["status", "--porcelain"]), "");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn four_lanes_share_one_base_then_pick_merge_cleanup_and_undo() {
    let e = setup();
    let base = g(&e.repo, &["rev-parse", "HEAD"]);
    let d = e.race(&["ok", "ok", "ok", "ok"]).await;
    assert_eq!(d.group.base_commit.as_deref(), Some(base.as_str()));
    let d = e.settled(&d.group.id).await;
    let race = d.group.id.clone();
    let tasks: Vec<String> = d.entries.iter().map(|x| x.task_id.clone()).collect();
    let mut dirs = std::collections::HashSet::new();
    for t in &tasks {
        let s = e.store.lock().unwrap().current_session(t).unwrap();
        assert_eq!(s.workspace_mode, WorkspaceMode::Worktree, "勾选直接改原目录时也必须隔离");
        assert_eq!(s.base_commit.as_deref(), Some(base.as_str()));
        assert!(dirs.insert(s.cwd.unwrap()));
    }
    e.main_untouched(&base);
    for c in &d.entries {
        assert_eq!((c.changed_files, c.dirty_count, c.busy, c.additions), (3, 1, false, 3), "{c:?}");
    }
    {
        let n = e.notices.lock().unwrap();
        assert_eq!(n.len(), 1, "整场只发一条通知：{n:?}");
        assert!(n[0].0.contains("4/4"), "{n:?}");
    }
    let rows = e.engine.race_compare_files(&race).unwrap();
    assert_eq!(rows.iter().find(|r| r.path == "shared.txt").unwrap().cells.len(), 4);
    assert_eq!(rows.iter().filter(|r| r.path.starts_with("only-")).map(|r| r.cells.len()).max(), Some(1));

    // 未决时不受自动归档影响，也不能先清场
    let later = devpulse_core::ids::now_ms() + 400 * 86_400_000;
    let p = e.engine.auto_archive_preview(Some(1), Some(later)).await.unwrap();
    assert!(p.ready.is_empty() && p.protected.iter().all(|c| c.reason_code.as_deref() == Some("active_race")));
    assert!(e.engine.race_cleanup_losers(&race).await.is_err());

    // 单文件带入：保留为未提交改动，目标已有未提交改动时拒绝，不允许越界
    let (one, two) = (&tasks[0], &tasks[1]);
    let only1 = rows.iter().find(|r| r.path.starts_with("only-") && r.cells[0].ordinal == 1).unwrap().path.clone();
    e.engine.race_take_file(&race, one, two, &only1).await.unwrap();
    assert_eq!(std::fs::read_to_string(e.cwd(two).join(&only1)).unwrap(), "committed\n");
    assert!(e.engine.race_take_file(&race, one, two, "dirty.txt").await.is_err());
    assert!(e.engine.race_take_file(&race, one, two, "../repo/shared.txt").await.is_err());

    // 未合入时不能记为已合并
    let wd = e.cwd(two);
    g(&wd, &["add", "-A"]);
    g(&wd, &["commit", "-qm", "finish"]);
    assert!(e.engine.race_pick_winner(&race, two, Some("main".into()), None).await.is_err());
    let br2 = e.store.lock().unwrap().current_session(two).unwrap().branch.unwrap();
    let merged = git::merge(&e.repo, &br2, None).unwrap();
    assert!(merged.ok);
    let undo = merged.undo_ref.clone().unwrap();
    let d = e.engine.race_pick_winner(&race, two, Some("main".into()), Some(undo)).await.unwrap();
    assert_eq!((d.group.status.as_str(), d.entries[1].disposition.as_str(), d.entries[0].disposition.as_str()), ("merged", "winner", "discarded"));

    // 忽略文件不会阻止清场
    std::fs::write(e.cwd(one).join("x.log"), "log").unwrap();
    let report = e.engine.race_cleanup_losers(&race).await.unwrap();
    assert_eq!((report.cleaned, report.snapshots, report.kept.len()), (3, 3, 0), "{report:?}");
    for t in [0, 2, 3].map(|i| &tasks[i]) {
        assert!(!e.cwd(t).exists());
        let s = e.store.lock().unwrap();
        assert!(s.get_task(t).unwrap().archived_at.is_some());
        let br = s.current_session(t).unwrap().branch.unwrap();
        assert!(g(&e.repo, &["show", &format!("{br}:dirty.txt")]).starts_with("dirty"), "未提交改动必须能从分支找回");
    }
    assert!(e.cwd(two).exists() && e.store.lock().unwrap().get_race(&race).unwrap().losers_cleaned_at.is_some());
    // 目录释放后仍能横评
    assert_eq!(e.engine.race_detail(&race).await.unwrap().entries[0].changed_files, 3);
    assert!(e.engine.race_file_diff(&race, one, "dirty.txt").unwrap().contains("+dirty"));

    // 主检出有未提交改动时不回退；收拾干净后精确回到合并前，落选方案恢复
    std::fs::write(e.repo.join("shared.txt"), "mine\n").unwrap();
    assert!(e.engine.race_undo_merge(&race).await.is_err());
    assert_eq!(std::fs::read_to_string(e.repo.join("shared.txt")).unwrap(), "mine\n");
    g(&e.repo, &["checkout", "-q", "--", "shared.txt"]);
    let u = e.engine.race_undo_merge(&race).await.unwrap();
    assert!(u.warnings.is_empty(), "{:?}", u.warnings);
    e.main_untouched(&base);
    assert_eq!(u.detail.group.status, "ready_to_pick");
    assert!(std::fs::read_to_string(e.cwd(one).join("dirty.txt")).unwrap().starts_with("dirty"));
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_setup_rolls_everything_back() {
    let e = setup();
    let base = g(&e.repo, &["rev-parse", "HEAD"]);
    let count = |e: &Env| e.store.lock().unwrap().list_tasks().unwrap().len();
    for agents in [&["ok"][..], &["ok"; 5][..], &["ok", "nope"][..]] {
        assert!(e.engine.race_create(e.req(agents)).await.is_err());
    }
    let mut r = e.req(&["ok", "ok"]);
    r.input.base_ref = Some("no-such-branch".into());
    assert!(e.engine.race_create(r).await.is_err());
    // 预检通过、建工作区却失败：占住 devpulse/ 命名空间，新分支无法创建
    g(&e.repo, &["branch", "devpulse"]);
    let err = e.engine.race_create(e.req(&["ok", "ok"])).await.unwrap_err().to_string();
    assert!(err.contains("独立工作区"), "{err}");
    assert_eq!(count(&e), 0);
    assert!(e.store.lock().unwrap().list_races(None).unwrap().is_empty());
    e.main_untouched(&base);
    assert_eq!(g(&e.repo, &["worktree", "list"]).lines().count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_stops_and_follow_ups_keep_progress_honest() {
    let e = setup();
    let d = e.race(&["ok", "bad", "slow"]).await;
    let (race, slow) = (d.group.id.clone(), d.entries[2].task_id.clone());
    let run = |t: String| e.store.lock().unwrap().is_task_busy(&t).unwrap();
    for _ in 0..500 {
        if run(slow.clone()) && !run(d.entries[0].task_id.clone()) && !run(d.entries[1].task_id.clone()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(e.notices.lock().unwrap().is_empty(), "还有一路在跑，不得提前通知");
    assert!(e.engine.race_pick_winner(&race, &slow, None, None).await.is_err(), "运行中的方案不能选定");
    e.engine.interrupt(&slow).await.unwrap();
    let d = e.settled(&race).await;
    assert_eq!(d.group.status, "ready_to_pick");
    {
        let n = e.notices.lock().unwrap();
        assert_eq!(n.len(), 1, "{n:?}");
        assert!(n[0].0.contains("1/3") && n[0].1.contains("2 路未正常完成"), "{n:?}");
    }
    // 追问后重新进入进行中，停下再通知一次
    let first = d.entries[0].task_id.clone();
    e.engine.dispatch(&first, DispatchInput { text: "再看看".into(), ..Default::default() }).await.unwrap();
    e.settled(&race).await;

    // 删到只剩一路：比赛不再成立，剩下的恢复为普通任务
    e.engine.delete_task(&slow).await.unwrap();
    assert!(e.store.lock().unwrap().is_open_race_task(&first).unwrap());
    e.engine.delete_task(&d.entries[1].task_id).await.unwrap();
    assert!(!e.store.lock().unwrap().is_open_race_task(&first).unwrap());
    assert_eq!(e.store.lock().unwrap().get_race(&race).unwrap().status, "abandoned");
}

#[tokio::test(flavor = "multi_thread")]
async fn losers_that_cannot_be_saved_are_kept() {
    let e = setup();
    let d = e.race(&["ok", "ok", "ok"]).await;
    let race = d.group.id.clone();
    e.settled(&race).await;
    let (win, nested, detached) = (&d.entries[0].task_id, e.cwd(&d.entries[1].task_id), e.cwd(&d.entries[2].task_id));
    let sub = nested.join("vendor");
    std::fs::create_dir_all(&sub).unwrap();
    g(&sub, &["init", "-q"]);
    std::fs::write(sub.join("a.txt"), "x").unwrap();
    g(&sub, &["add", "."]);
    g(&sub, &["-c", "user.name=T", "-c", "user.email=t@example.com", "commit", "-qm", "n"]);
    g(&detached, &["checkout", "-q", "--detach"]);
    e.engine.race_pick_winner(&race, win, None, None).await.unwrap();
    let r = e.engine.race_cleanup_losers(&race).await.unwrap();
    assert_eq!((r.cleaned, r.kept.len()), (0, 2), "{r:?}");
    assert!(sub.join("a.txt").exists() && detached.join("dirty.txt").exists());
    assert!(e.store.lock().unwrap().get_race(&race).unwrap().losers_cleaned_at.is_none());
}
