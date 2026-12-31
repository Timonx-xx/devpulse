//! 真实接力冒烟：临时仓库里由三家真实 Agent 依次规划 → 执行 → 检查，默认逐棒确认，验证命令由 Runner 运行。
//! 运行：cargo run -p devpulse-runner --example relay_smoke
//!
//! - `DP_RELAY_LEGS=antigravity:gemini-4-carbon-high,claude:opus,grok` 指定三棒的 Agent 与模型
//! - `DP_RELAY_MODE=auto` 全自动：中途不做任何确认，直到完成或自己停下
//! - `DP_RELAY_MODE=handoff` 执行棒改到一半时停下，保留现场换第三棒的 Agent 接着做（模拟额度耗尽后换人）
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use devpulse_core::Store;
use devpulse_core::model::NewTask;
use devpulse_core::store::relay::{NewRelayLeg, RelayRole};
use devpulse_runner::relay::{RelayAgent, RelayDecision, RelayPlan, RelayRunMode, RelayView};
use devpulse_runner::{DispatchInput, Engine, EngineEvent, git};

const CART: &str = r#""""购物车金额计算，金额单位为分。"""


def subtotal(items):
    return sum(i["price"] * i["qty"] for i in items)


def total(items, coupon=None):
    amount = subtotal(items)
    if coupon and coupon["type"] == "percent":
        amount = amount * (100 - coupon["value"]) // 100
    if coupon and coupon["type"] == "minus":
        amount = amount - coupon["value"]
    return amount
"#;

const TEST: &str = r#"import unittest

from cart import total

ITEMS = [{"price": 1000, "qty": 2}]


class T(unittest.TestCase):
    def test_percent(self):
        self.assertEqual(total(ITEMS, {"type": "percent", "value": 10}), 1800)

    def test_minus(self):
        self.assertEqual(total(ITEMS, {"type": "minus", "value": 500}), 1500)


if __name__ == "__main__":
    unittest.main()
"#;

const GOAL: &str = "满减券面额大于小计时，total 会算出负数。改成最低为 0，并在 test_cart.py 里补一条对应的测试。百分比折扣的行为不变，不要改 README.md。";

#[tokio::main]
async fn main() {
    let root = std::env::temp_dir().join(format!("dp-relay-{}-{}", devpulse_core::ids::now_ms(), std::process::id()));
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("cart.py"), CART).unwrap();
    std::fs::write(repo.join("test_cart.py"), TEST).unwrap();
    std::fs::write(repo.join("README.md"), "# cart\n\n运行测试：python3 -m unittest\n").unwrap();
    std::fs::write(repo.join(".gitignore"), "__pycache__/\n").unwrap();
    git::run(&repo, &["init", "-q", "-b", "main"]).unwrap();
    git::run(&repo, &["add", "."]).unwrap();
    git::run(&repo, &["-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "init"]).unwrap();

    let spec = std::env::var("DP_RELAY_LEGS").unwrap_or_else(|_| "antigravity:gemini-4-carbon-high,claude:opus,grok".into());
    let legs: Vec<NewRelayLeg> = spec
        .split(',')
        .zip([RelayRole::Plan, RelayRole::Execute, RelayRole::Review])
        .map(|(s, role)| {
            let (e, m) = s.split_once(':').map_or((s, None), |(e, m)| (e, Some(m.to_string())));
            NewRelayLeg { role, engine: e.into(), model: m, effort: None, instruction: String::new() }
        })
        .collect();
    let handoff = std::env::var("DP_RELAY_MODE").as_deref() == Ok("handoff");
    let last = RelayAgent { engine: legs[2].engine.clone(), model: legs[2].model.clone(), effort: None };

    let store = Arc::new(Mutex::new(Store::open(root.join("dp.db")).unwrap()));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<EngineEvent>();
    let engine = Engine::new(store.clone(), root.join("data"), Arc::new(move |e: EngineEvent| drop(tx.send(e))));
    // 只读棒里的越权请求一律拒绝，其余放行；写了文件就记下来，供 handoff 模式判断何时打断
    let wrote = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (e2, w2) = (engine.clone(), wrote.clone());
    tokio::spawn(async move {
        while let Some(e) = rx.recv().await {
            if let EngineEvent::ItemAppended { item, .. } = e {
                match item.kind {
                    devpulse_core::model::ItemKind::ApprovalRequest => {
                        println!("    审批 {} → 同意", item.payload["method"]);
                        let _ = e2.respond_approval(item.payload["approvalId"].as_str().unwrap_or_default(), "accept").await;
                    }
                    devpulse_core::model::ItemKind::FileChange => w2.store(true, std::sync::atomic::Ordering::SeqCst),
                    _ => {}
                }
            }
        }
    });

    let project = store.lock().unwrap().add_project("cart", &repo.to_string_lossy(), None).unwrap().project.id;
    let auto = std::env::var("DP_RELAY_MODE").as_deref() == Ok("auto");
    let plan = RelayPlan {
        auto,
        legs,
        criteria: vec!["满减面额大于小计时 total 返回 0".into(), "百分比折扣结果不变".into(), "新增一条覆盖该情况的测试".into()],
        allowed_paths: vec!["cart.py".into(), "test_cart.py".into()],
        forbidden_paths: vec!["README.md".into()],
        verify_commands: vec!["python3 -m unittest -v".into()],
    };
    let first = DispatchInput { text: GOAL.into(), ..Default::default() };
    let d = engine.relay_create(NewTask { project_id: Some(project), ..Default::default() }, first, plan).await.expect("relay_create");
    let id = d.task.id;
    println!("临时目录 {}", root.display());

    let v = settle(&engine, &id).await;
    if auto {
        for l in &v.chain.legs {
            let mut one = v.clone();
            one.chain.current = l.ordinal;
            show(&root, &one);
            println!("自动放行 {}，停下原因 {:?}", l.state.auto_passed, l.state.hold);
        }
        println!("验证 {:?}，仍对应当前内容 {}", v.chain.verify.as_ref().map(|r| r.results.iter().map(|r| r.exit_code).collect::<Vec<_>>()), v.verify_fresh);
        println!("=== 接力 {}，任务 {:?}", v.chain.status, store.lock().unwrap().get_task(&id).unwrap().status);
        let cwd = store.lock().unwrap().current_session(&id).unwrap().cwd.unwrap();
        println!("{}", git::run(Path::new(&cwd), &["diff", "HEAD"]).unwrap());
        engine.shutdown().await;
        return;
    }
    show(&root, &v);
    confirm(&engine, &id, 1).await;

    if handoff {
        let begin = Instant::now();
        while !wrote.load(std::sync::atomic::Ordering::SeqCst) && begin.elapsed() < Duration::from_secs(240) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        engine.interrupt(&id).await.expect("interrupt");
        let v = settle(&engine, &id).await;
        show(&root, &v);
        assert_eq!(v.chain.current_leg().unwrap().status, "interrupted");
        println!("--- 保留现场，换 {} 接着做", last.engine);
        engine.relay_run(&id, RelayRunMode::Continue, Some(last)).await.expect("continue");
    }
    let v = settle(&engine, &id).await;
    show(&root, &v);

    // 回退到执行前再撤销：内容须一字不差
    let cwd = store.lock().unwrap().current_session(&id).unwrap().cwd.unwrap();
    let cart = || std::fs::read_to_string(Path::new(&cwd).join("cart.py")).unwrap();
    let done = cart();
    engine.relay_rollback(&id, 2, false).await.expect("rollback");
    assert_eq!(cart(), CART, "回退后应与执行前一致");
    engine.relay_undo_rollback(&id).await.expect("undo");
    assert_eq!(cart(), done, "撤销回退后应恢复执行棒的内容");
    println!("--- 回退与撤销：内容一致");

    confirm(&engine, &id, 2).await;
    let v = settle(&engine, &id).await;
    show(&root, &v);
    confirm(&engine, &id, 3).await;
    let v = settle(&engine, &id).await;
    println!("=== 接力 {}，任务 {:?}", v.chain.status, store.lock().unwrap().get_task(&id).unwrap().status);
    println!("{}", git::run(Path::new(&cwd), &["diff", "HEAD"]).unwrap());
    engine.shutdown().await;
}

async fn confirm(engine: &Arc<Engine>, id: &str, ordinal: i64) {
    engine.relay_confirm(id, RelayDecision { ordinal, ..Default::default() }).await.expect("confirm");
}

async fn settle(engine: &Arc<Engine>, id: &str) -> RelayView {
    let begin = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let v = engine.relay_view(id).await.unwrap().unwrap();
        if !v.busy && v.chain.status != "running" {
            return v;
        }
        assert!(begin.elapsed() < Duration::from_secs(900), "等待超过 15 分钟");
    }
}

fn show(root: &Path, v: &RelayView) {
    let l = v.chain.current_leg().unwrap();
    let s = &l.state;
    let secs = (s.ended_at.unwrap_or(0) - s.started_at.unwrap_or(0)) / 1000;
    println!("\n=== 第 {} 棒 {} · {} {:?} → {}（{secs} 秒）", l.ordinal, l.role.label(), l.engine, l.model, l.status);
    std::fs::write(root.join(format!("leg-{}-{}-context.md", l.ordinal, s.attempt)), &s.context).unwrap();
    println!("上下文 {} 字，答复 {} 字", s.context.chars().count(), s.output.chars().count());
    if let Some(f) = &s.failure {
        println!("中断：{f}");
    }
    match &s.packet {
        Some(p) => println!("交接包：{}", serde_json::to_string_pretty(p).unwrap()),
        None => println!("没有交接包：{:?}\n{}", s.packet_error, s.output.chars().take(1500).collect::<String>()),
    }
    println!("核对：{}", serde_json::to_string(&s.checks).unwrap());
    if let Some(r) = &v.chain.verify {
        println!("验证（对应当前内容：{}）：{:?}", v.verify_fresh, r.results.iter().map(|r| (&r.command, r.exit_code)).collect::<Vec<_>>());
    }
}
