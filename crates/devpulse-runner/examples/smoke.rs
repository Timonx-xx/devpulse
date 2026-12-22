//! 真实派活冒烟：临时仓库 → 新建任务 → 等回合完成 → 追问一轮 → 打印 Diff。
//! 运行：cargo run -p devpulse-runner --example smoke
use std::sync::{Arc, Mutex};
use std::time::Duration;

use devpulse_core::{Store, model::NewTask};
use devpulse_runner::{DispatchInput, Engine, EngineEvent, git};

#[tokio::main]
async fn main() {
    let root = std::env::temp_dir().join(format!("dp-smoke-{}", devpulse_core::ids::now_ms()));
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git::run(&repo, &["init", "-q", "-b", "main"]).unwrap();
    std::fs::write(repo.join("README.md"), "# demo\n").unwrap();
    git::run(&repo, &["add", "."]).unwrap();
    git::run(&repo, &["-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "init"]).unwrap();

    let store = Arc::new(Mutex::new(Store::open(root.join("dp.db")).unwrap()));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<EngineEvent>();
    let engine = Engine::new(store.clone(), root.join("data"), Arc::new(move |e: EngineEvent| { let _ = tx.send(e); }));
    let p = store.lock().unwrap().add_project("demo", &repo.to_string_lossy(), None).unwrap();
    let detail = engine
        .create_task(NewTask { project_id: Some(p.project.id.clone()), ..Default::default() }, "在仓库根目录创建 hello.txt，内容为一行 hi。不要提交。完成后用一句话回复。".into())
        .await
        .expect("create_task");
    let task_id = detail.task.id.clone();
    wait_turn(&mut rx).await;
    engine.dispatch(&task_id, DispatchInput { text: "再追加一行 bye 到 hello.txt，一句话回复".into(), intent: None }).await.expect("follow-up");
    wait_turn(&mut rx).await;
    let d = store.lock().unwrap().task_detail(&task_id).unwrap();
    println!("task={} status={:?} turns={} items={}", d.task.title, d.task.status, d.turns.len(), d.items.len());
    for it in &d.items { println!("  #{} {:?} {}", it.seq, it.kind, it.payload.to_string().chars().take(120).collect::<String>()); }
    println!("diff: {:?}", engine.diff_stat(&task_id).unwrap());
    engine.shutdown().await;
}

async fn wait_turn(rx: &mut tokio::sync::mpsc::UnboundedReceiver<EngineEvent>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    loop {
        let e = tokio::time::timeout_at(deadline, rx.recv()).await.expect("timeout").expect("closed");
        match &e {
            EngineEvent::Delta { .. } => {}
            EngineEvent::TurnUpdated { turn, .. } => {
                println!("turn {} {:?} {:?}", turn.ordinal, turn.status, turn.failure_message);
                if turn.ended_at.is_some() { return; }
            }
            EngineEvent::ItemAppended { item, .. } => println!("item {:?}", item.kind),
            other => println!("{}", serde_json::to_string(other).unwrap().chars().take(160).collect::<String>()),
        }
    }
}
