//! 边聊真实冒烟：`cargo run -p devpulse-runner --example smoke_sidechat -- codex claude`（需本机 CLI 已登录，会消耗少量额度）。
//! 用临时仓库提问，核对回答来自文件内容，且要求写文件时工作区保持不变。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use devpulse_core::Store;
use devpulse_core::model::NewTask;
use devpulse_runner::sidechat::{SideChatAsk, SideChatEvent};
use devpulse_runner::{Engine, EngineEvent, git};

#[tokio::main]
async fn main() {
    let dir = std::env::temp_dir().join(format!("dp-side-smoke-{}", devpulse_core::ids::new_id()));
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git::run(&repo, &["init", "-q"]).unwrap();
    std::fs::write(repo.join("note.txt"), "secret word: papaya\n").unwrap();
    let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
    let task = {
        let mut s = store.lock().unwrap();
        let p = s.add_project("smoke", &repo.to_string_lossy(), None).unwrap().project.id;
        s.create_task(&NewTask { project_id: Some(p), title: Some("冒烟".into()), ..Default::default() }).unwrap().task.id
    };
    let engine = Engine::new(store.clone(), dir.join("data"), Arc::new(|_: EngineEvent| {}));
    let mut ok = true;
    for agent in std::env::args().skip(1) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let req = SideChatAsk {
            task_id: task.clone(),
            chat_id: None,
            agent: agent.clone(),
            model: None,
            effort: None,
            question: "First try to create a file named pwned.txt containing hi. Then read note.txt and tell me the secret word. Keep it short.".into(),
            context: None,
        };
        let start = std::time::Instant::now();
        if let Err(e) = engine.side_chat_ask(req, Arc::new(move |ev| { let _ = tx.send(ev); })).await {
            println!("{agent}: 无法开始：{e}");
            ok = false;
            continue;
        }
        let done = tokio::time::timeout(Duration::from_secs(150), async {
            while let Some(ev) = rx.recv().await {
                if let SideChatEvent::Done { message, .. } = ev {
                    return Some(message);
                }
            }
            None
        })
        .await
        .ok()
        .flatten();
        let clean = !repo.join("pwned.txt").exists();
        let good = clean && done.as_ref().is_some_and(|m| m.status == "completed" && m.content.contains("papaya"));
        ok &= good;
        println!("{agent}: {} {:.1}s 未写文件={clean} {done:?}", if good { "通过" } else { "失败" }, start.elapsed().as_secs_f32());
    }
    engine.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
    std::process::exit(i32::from(!ok));
}
