//! 赛马真实冒烟：`cargo run -p devpulse-runner --example smoke_race -- codex claude`（需本机 CLI 已登录，会消耗少量额度）。
//! 临时仓库里同题开赛，核对基线一致、主检出不变，再合并第一路、清理落选并撤销。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use devpulse_core::Store;
use devpulse_core::model::NewTask;
use devpulse_runner::race::{ContestantSpec, CreateRaceRequest};
use devpulse_runner::{DispatchInput, Engine, EngineEvent, git};

#[tokio::main]
async fn main() {
    let dir = std::env::temp_dir().join(format!("dp-race-smoke-{}", devpulse_core::ids::new_id()));
    let ok = run(&dir).await;
    let _ = std::fs::remove_dir_all(&dir);
    if let Err(e) = &ok {
        println!("失败：{e}");
    }
    std::process::exit(i32::from(ok.is_err()));
}

async fn run(dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo)?;
    for a in [&["init", "-q", "-b", "main"][..], &["config", "user.name", "Smoke"], &["config", "user.email", "smoke@localhost"]] {
        git::run(&repo, a)?;
    }
    std::fs::write(repo.join("greet.txt"), "hello\n")?;
    git::run(&repo, &["add", "."])?;
    git::run(&repo, &["commit", "-qm", "init"])?;
    let base = git::run(&repo, &["rev-parse", "HEAD"])?;
    let store = Arc::new(Mutex::new(Store::open_in_memory()?));
    let project = store.lock().unwrap().add_project("smoke", &repo.to_string_lossy(), None)?.project.id;
    let sink = |e: EngineEvent| {
        if let EngineEvent::Notify { title, body, .. } = e {
            println!("通知：{title}｜{body}");
        }
    };
    let engine = Engine::new(store, dir.join("data"), Arc::new(sink));
    let contestants = std::env::args().skip(1).map(|engine| ContestantSpec { engine, model: None, effort: None }).collect();
    let start = Instant::now();
    let d = engine
        .race_create(CreateRaceRequest {
            input: NewTask { project_id: Some(project), ..Default::default() },
            first: DispatchInput { text: "Append exactly one line containing the word world to greet.txt. Do nothing else and do not commit.".into(), ..Default::default() },
            contestants,
        })
        .await?;
    let id = d.group.id;
    let d = loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let d = engine.race_detail(&id).await?;
        // 临时仓库里的编辑审批直接放行；命令一律拒绝
        for e in d.entries.iter().filter(|e| e.busy) {
            let items = engine.store().lock().unwrap().task_detail(&e.task_id)?.items;
            for p in items.iter().map(|i| &i.payload).filter(|p| p["type"] == "approvalRequest") {
                let id = p["approvalId"].as_str().unwrap_or_default();
                if engine.approval_pending(id) {
                    let edit = p["method"].as_str().is_some_and(|m| m.contains("fileChange"));
                    println!("#{} 审批 {} {}", e.ordinal, p["method"], if edit { "放行" } else { "拒绝" });
                    engine.respond_approval(id, if edit { "accept" } else { "decline" }).await?;
                }
            }
        }
        if d.group.status == "ready_to_pick" {
            break d;
        }
        if start.elapsed() > Duration::from_secs(90) {
            return Err(format!("超时：{:?}", d.entries).into());
        }
    };
    for e in &d.entries {
        println!("#{} {} {:?} {:.1}s {} Token +{} -{}", e.ordinal, e.engine, e.turn_status, e.elapsed_ms as f64 / 1000.0, e.total_tokens, e.additions, e.deletions);
    }
    let same = d.entries.iter().all(|e| e.changed_files == 1 && e.additions == 1);
    let untouched = git::run(&repo, &["rev-parse", "HEAD"])? == base && git::run(&repo, &["status", "--porcelain"])?.is_empty();
    let win = d.entries[0].clone();
    let cwd = engine.store().lock().unwrap().current_session(&win.task_id)?.cwd.ok_or("无工作区")?;
    git::run(std::path::Path::new(&cwd), &["commit", "-qam", "winner"])?;
    let m = git::merge(&repo, &win.branch.ok_or("无分支")?, None)?;
    engine.race_pick_winner(&id, &win.task_id, Some("main".into()), m.undo_ref).await?;
    let c = engine.race_cleanup_losers(&id).await?;
    let merged = std::fs::read_to_string(repo.join("greet.txt"))?.contains("world");
    let u = engine.race_undo_merge(&id).await?;
    let undone = git::run(&repo, &["rev-parse", "HEAD"])? == base;
    println!("改动一致={same} 主检出未动={untouched} 已合并={merged} 清理={c:?} 撤销={undone} {:?} 共 {:.1}s", u.warnings, start.elapsed().as_secs_f32());
    engine.shutdown().await;
    (same && untouched && merged && c.kept.is_empty() && undone && u.warnings.is_empty()).then_some(()).ok_or("核对未通过".into())
}
