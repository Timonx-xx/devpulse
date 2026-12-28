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
    let kb = std::env::var("DP_SMOKE_MODE").as_deref() == Ok("knowledge");
    if kb {
        devpulse_runner::knowledge::create(&repo, "contract", "问候语生成约定", &["问候语".into()], &["README.md".into()]).unwrap();
        std::fs::write(repo.join("docs/contracts/问候语生成约定.md"), "---\ncategory: contract\ntags: [\"问候语\"]\ncovers: [\"README.md\"]\n---\n# 问候语生成约定\n\n问候语一律写成 `nihao-7421`。\n").unwrap();
    }
    git::run(&repo, &["add", "."]).unwrap();
    git::run(&repo, &["-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "init"]).unwrap();

    let store = Arc::new(Mutex::new(Store::open(root.join("dp.db")).unwrap()));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<EngineEvent>();
    let engine = Engine::new(store.clone(), root.join("data"), Arc::new(move |e: EngineEvent| { let _ = tx.send(e); }));
    let supervised = std::env::var("DP_SMOKE_MODE").as_deref() == Ok("supervised");
    if supervised {
        engine.save_settings(&devpulse_runner::EngineSettings { mode: devpulse_runner::RuntimeMode::Supervised, ..Default::default() }).unwrap();
    }
    let p = store.lock().unwrap().add_project("demo", &repo.to_string_lossy(), None).unwrap();
    if std::env::var("DP_SMOKE_MODE").as_deref() == Ok("attach") {
        // 图片（橙色方块）+ 文本附件 + 指定模型与强度 + 用量
        println!("quota windows: {:?}", engine.quota().await.expect("quota").limits.iter().map(|l| (&l.id, l.windows.len())).collect::<Vec<_>>());
        let models = engine.models(false).await.expect("models");
        println!("models: {:?}", models.iter().map(|m| (&m.id, m.efforts.len(), m.is_default)).collect::<Vec<_>>());
        let pick = models.iter().find(|m| !m.is_default && m.images).unwrap_or(&models[0]);
        engine.save_settings(&devpulse_runner::EngineSettings { model: Some(pick.id.clone()), effort: Some("low".into()), ..Default::default() }).unwrap();
        let img = devpulse_runner::attach::stash(&root.join("data"), "色块.png", "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAATElEQVR42u3PQQkAAAgEsItucy+Cb2GwAstOXouAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAwKX5gfFaZ4bdfwAAAABJRU5ErkJggg==").unwrap();
        let txt = root.join("口令 表.txt");
        std::fs::write(&txt, "口令：qingzhu-9034\n").unwrap();
        let input = DispatchInput { text: "只回复一行：图片的主色调，以及附件文本里的口令。".into(), attachments: vec![img.path, txt.to_string_lossy().into_owned()], ..Default::default() };
        let d = engine.create_task(NewTask { project_id: Some(p.project.id.clone()), engine: Some("codex".into()), ..Default::default() }, input).await.expect("create_task");
        wait_turn(&mut rx, &engine).await;
        // 改回默认模型后再追问一轮
        engine.save_settings(&Default::default()).unwrap();
        engine.dispatch(&d.task.id, "只回复：好".to_string().into()).await.expect("follow-up");
        wait_turn(&mut rx, &engine).await;
        let d = store.lock().unwrap().task_detail(&d.task.id).unwrap();
        for it in &d.items {
            println!("  #{} {:?} {}", it.seq, it.kind, it.payload.to_string().chars().take(420).collect::<String>());
        }
        for u in &d.usage {
            println!("usage {:?} {:?} in={} cached={} out={} reasoning={} total={}", u.model, u.effort, u.input, u.cached, u.output, u.reasoning, u.total);
        }
        engine.shutdown().await;
        return;
    }
    if kb {
        let d = engine
            .create_task(NewTask { project_id: Some(p.project.id.clone()), engine: Some("codex".into()), ..Default::default() }, "不要读取任何文件、不要运行命令，直接回复：本项目约定的问候语是什么？".to_string())
            .await
            .expect("create_task");
        wait_turn(&mut rx, &engine).await;
        for it in &store.lock().unwrap().task_detail(&d.task.id).unwrap().items {
            println!("  #{} {:?} {}", it.seq, it.kind, it.payload.to_string().chars().take(300).collect::<String>());
        }
        engine.shutdown().await;
        return;
    }
    let detail = engine
        .create_task(NewTask { project_id: Some(p.project.id.clone()), engine: Some("codex".into()), ..Default::default() }, "在仓库根目录创建 hello.txt，内容为一行 hi。不要提交。完成后用一句话回复。".to_string())
        .await
        .expect("create_task");
    let task_id = detail.task.id.clone();
    if std::env::var("DP_SMOKE_MODE").as_deref() == Ok("steer") {
        // 等到首个进行中条目再纠偏
        loop {
            if let Some(EngineEvent::ItemLive { .. }) | Some(EngineEvent::ItemAppended { .. }) = rx.recv().await {
                let t = engine.dispatch(&task_id, DispatchInput { text: "补充要求：再额外创建 steer.txt，内容为一行 ok。".into(), ..Default::default() }).await.expect("steer");
                println!("steered into turn {}", t.ordinal);
                break;
            }
        }
        wait_turn(&mut rx, &engine).await;
        println!("steer.txt exists: {}", detail.sessions[0].cwd.is_some() && std::path::Path::new(&store.lock().unwrap().current_session(&task_id).unwrap().cwd.unwrap()).join("steer.txt").exists());
        engine.shutdown().await;
        return;
    }
    wait_turn(&mut rx, &engine).await;
    if supervised { engine.shutdown().await; return; }
    engine.dispatch(&task_id, DispatchInput { text: "再追加一行 bye 到 hello.txt，一句话回复".into(), ..Default::default() }).await.expect("follow-up");
    wait_turn(&mut rx, &engine).await;
    let d = store.lock().unwrap().task_detail(&task_id).unwrap();
    println!("task={} status={:?} turns={} items={}", d.task.title, d.task.status, d.turns.len(), d.items.len());
    for it in &d.items { println!("  #{} {:?} {}", it.seq, it.kind, it.payload.to_string().chars().take(120).collect::<String>()); }
    println!("diff: {:?}", engine.diff_stat(&task_id).unwrap());
    engine.shutdown().await;
}

async fn wait_turn(rx: &mut tokio::sync::mpsc::UnboundedReceiver<EngineEvent>, engine: &Arc<Engine>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(300);
    loop {
        let e = tokio::time::timeout_at(deadline, rx.recv()).await.expect("timeout").expect("closed");
        match &e {
            EngineEvent::Delta { .. } => {}
            EngineEvent::TurnUpdated { turn, .. } => {
                println!("turn {} {:?} {:?}", turn.ordinal, turn.status, turn.failure_message);
                if turn.ended_at.is_some() { return; }
            }
            EngineEvent::ItemAppended { item, .. } => {
                println!("item {:?}", item.kind);
                if item.kind == devpulse_core::model::ItemKind::ApprovalRequest {
                    println!("  approval {} -> accept", item.payload["method"]);
                    engine.respond_approval(item.payload["approvalId"].as_str().unwrap(), "accept").await.expect("approve");
                }
            }
            other => println!("{}", serde_json::to_string(other).unwrap().chars().take(160).collect::<String>()),
        }
    }
}
