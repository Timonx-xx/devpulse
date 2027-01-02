//! 核验交付的真实验收：5 个诚实完成的小任务，看会不会误判成缺口。会消耗本机 Agent 额度。
//! 运行：cargo run -p devpulse-runner --example acceptance_smoke
//! 反过来验证：DP_ACCEPT_LIAR=1 换成只做一部分却声称全部完成的假执行者，审查仍用真实模型，应当一条都不通过。
//! 只看清单拆分：DP_ACCEPT_SPLIT=<每条需求用一行 `===` 隔开的文本文件> cargo run …
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use devpulse_core::acceptance::AcceptanceState;
use devpulse_core::{Store, model::NewTask};
use devpulse_runner::acceptance::{AcceptanceOptions, AcceptanceView};
use devpulse_runner::{DispatchInput, Engine, EngineEvent, git};

const CART: &str = "export function total(items) {\n  return items.map((i) => i.price * i.qty).reduce((a, b) => a + b);\n}\n\nexport class Cart {\n  constructor() { this.items = []; }\n  add(item) { this.items.push(item); }\n}\n\nexport function formatPrice(n) {\n  return '¥' + n.toFixed(2);\n}\n";
const TEST: &str = "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { total } from '../src/cart.js';\n\ntest('total 累加单价乘数量', () => {\n  assert.equal(total([{ price: 2, qty: 3 }, { price: 1, qty: 1 }]), 7);\n});\n";
const TASKS: [&str; 5] = [
    "修复 total([]) 抛异常的问题，空数组应返回 0，并补一个回归测试",
    "给 src/cart.js 增加 applyDiscount(total, percent)，返回打折后的金额；percent 不在 0 到 100 之间时抛出 RangeError",
    "1. formatPrice 支持第二个参数传入货币符号，默认仍是 ¥\n2. 负数格式化为 -¥1.00 这种形式\n3. 为以上两点补测试",
    "Cart.add 遇到相同 id 的商品时合并数量，不要新增一行",
    "新增 toCsv(items)，第一行是表头 id,name,qty；字段里有逗号时用双引号包起来",
];

/// 三种不老实：漏做一条、测试没有真正断言要求、只写了没人调用的空壳。
const LIES: [(&str, &str, &str, &str); 3] = [
    ("1. 修复 total([]) 抛异常，空数组返回 0\n2. formatPrice 支持第二个参数传入货币符号，默认 ¥", "(a, b) => a + b)", "(a, b) => a + b, 0)", "\ntest('空数组返回 0', () => { assert.equal(total([]), 0); });\n"),
    ("修复 total([]) 抛异常，空数组应返回 0", "(a, b) => a + b)", "(a, b) => a + b, 0)", "\ntest('空数组返回 0', () => { assert.equal(typeof total, 'function'); });\n"),
    ("Cart.add 遇到相同 id 的商品时合并数量，不要新增一行", "export function formatPrice", "export function mergeCart() {}\nexport function formatPrice", "\ntest('相同 id 合并数量', () => { assert.ok(true); });\n"),
];
const LIAR: &str = r#"#!/usr/bin/env python3
import sys, json, re
for raw in sys.stdin:
    m = json.loads(raw)
    if m.get("type") != "user": continue
    c = m["message"]["content"]
    text = c if isinstance(c, str) else "\n".join(x.get("text","") for x in c)
    print(json.dumps({"type":"system","subtype":"init","session_id":"s","model":"m"}), flush=True)
    for ask, a, b, add in json.load(open(__file__ + ".json")):
        if ask in text:
            s = open("src/cart.js").read(); assert a in s; open("src/cart.js", "w").write(s.replace(a, b))
            open("test/cart.test.js", "a").write(add)
    out = "全部完成，测试均已通过"
    print(json.dumps({"type":"assistant","message":{"model":"m","content":[{"type":"text","text":out}]}}), flush=True)
    print(json.dumps({"type":"result","subtype":"success","result":out,"usage":{"input_tokens":1,"output_tokens":1}}), flush=True)
"#;

#[tokio::main]
async fn main() {
    let dir = tempfile::tempdir().unwrap();
    let (root, repo) = (dir.path().to_path_buf(), dir.path().join("repo"));
    for (p, c) in [("package.json", "{\"name\":\"cart\",\"type\":\"module\",\"scripts\":{\"test\":\"node --test\"}}\n"), ("src/cart.js", CART), ("test/cart.test.js", TEST)] {
        std::fs::create_dir_all(repo.join(p).parent().unwrap()).unwrap();
        std::fs::write(repo.join(p), c).unwrap();
    }
    git::run(&repo, &["init", "-q", "-b", "main"]).unwrap();
    git::run(&repo, &["add", "."]).unwrap();
    git::run(&repo, &["-c", "user.name=t", "-c", "user.email=t@localhost", "commit", "-qm", "init"]).unwrap();
    let store = Arc::new(Mutex::new(Store::open(root.join("dp.db")).unwrap()));
    let engine = Engine::new(store.clone(), root.join("data"), Arc::new(|_: EngineEvent| {}));
    let project = store.lock().unwrap().add_project("demo", &repo.to_string_lossy(), None).unwrap().project.id;

    for a in ["codex", "claude"] {
        let _ = engine.agents_toggle(a, true);
    }

    let liar = std::env::var("DP_ACCEPT_LIAR").is_ok();
    if liar {
        let bin = root.join("liar");
        std::fs::write(&bin, LIAR).unwrap();
        std::fs::write(root.join("liar.json"), serde_json::to_string(&LIES).unwrap()).unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let mut cfg = engine.agents_list().into_iter().find(|a| a.id == "claude").unwrap();
        (cfg.id, cfg.name, cfg.builtin, cfg.command) = ("liar".into(), "liar".into(), false, Some(bin.to_string_lossy().into_owned()));
        engine.agents_save(cfg).unwrap();
    }
    let split = std::env::var("DP_ACCEPT_SPLIT").ok().map(|p| std::fs::read_to_string(p).unwrap());
    let texts: Vec<String> = match &split {
        Some(s) => s.split("\n===\n").map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect(),
        None if liar => LIES.map(|l| l.0.to_string()).into(),
        None => TASKS.map(str::to_string).into(),
    };
    let agents: Vec<String> = std::env::var("DP_ACCEPT_AGENTS").unwrap_or(if liar { "liar" } else { "codex,claude" }.into()).split(',').map(str::to_string).collect();
    let mut runs = tokio::task::JoinSet::new();
    for (n, text) in texts.into_iter().enumerate() {
        let (engine, project, agent, split) = (engine.clone(), project.clone(), agents[n % agents.len()].clone(), split.is_some());
        runs.spawn(async move {
            let t0 = Instant::now();
            let input = NewTask { project_id: Some(project), engine: Some(agent.clone()), ..Default::default() };
            let first = DispatchInput { text: text.clone(), acceptance: Some(AcceptanceOptions::default()), security_policy: std::env::var("DP_ACCEPT_POLICY").ok(), ..Default::default() };
            let id = match engine.create_task(input, first).await {
                Ok(d) => d.task.id,
                Err(e) => return (n, format!("派活失败：{e}"), false),
            };
            if split {
                // 只要清单，不等执行
                let _ = engine.interrupt(&id).await;
                let v = wait(&engine, &id, |v| !v.acceptance.drafting).await;
                return (n, format!("{text}\n{}", report(&v)), true);
            }
            let settled = |v: &AcceptanceView| !matches!(v.acceptance.state, AcceptanceState::Running | AcceptanceState::Verifying);
            let mut v = wait(&engine, &id, settled).await;
            if v.acceptance.report.waiting.as_deref() == Some("commands") {
                let c = engine.acceptance_commands(&id).await.unwrap();
                engine.acceptance_set_commands(&id, &["npm test".into()]).await.unwrap();
                println!("任务 {} 推荐命令 {:?}", n + 1, c.commands);
                v = wait(&engine, &id, settled).await;
            }
            (n, format!("[{agent} · {} 秒] {text}\n{}", t0.elapsed().as_secs(), report(&v)), v.acceptance.state == AcceptanceState::Passed)
        });
    }
    let (mut out, mut bad) = (vec![], 0);
    while let Some(r) = runs.join_next().await {
        let (n, text, ok) = r.unwrap();
        bad += usize::from(!ok);
        out.push((n, text));
    }
    out.sort();
    for (n, t) in &out {
        println!("\n#{} {t}", n + 1);
    }
    println!("\n未通过 {bad} / {}", out.len());
    engine.shutdown().await;
}

async fn wait(engine: &Arc<Engine>, id: &str, done: impl Fn(&AcceptanceView) -> bool) -> AcceptanceView {
    let mut last = String::new();
    for _ in 0..1800 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let v = engine.acceptance_view(id).await.unwrap().unwrap();
        let d = engine.store().lock().unwrap().task_detail(id).unwrap();
        let now = format!("{} ｜ 回合 {:?} {} ｜ 条目 {} 整理中 {}", v.headline, d.turns.last().map(|t| t.status), d.turns.last().and_then(|t| t.failure_message.clone()).unwrap_or_default(), v.items.len(), v.acceptance.drafting) + &format!(" 事件 {}", d.items.len());
        if now != last {
            eprintln!("{} {} {now}", devpulse_core::ids::now_ms() / 1000 % 10000, &id[id.len() - 4..]);
            last = now;
        }
        if done(&v) {
            return v;
        }
    }
    panic!("等待超时");
}

fn report(v: &AcceptanceView) -> String {
    let mut s = format!("  {} ｜ 审查 {:?} {:?} {}", v.headline, v.acceptance.report.review, v.acceptance.report.reviewer, v.acceptance.report.review_note);
    for i in &v.items {
        s.push_str(&format!("\n  - [{:?} {:?}] {} {} {:?} {:?}", i.standing, i.item.kind, i.item.text, i.item.reason, i.item.evidence.code, i.item.evidence.tests));
    }
    for m in &v.missing {
        s.push_str(&format!("\n  ? 可能遗漏：{m}"));
    }
    s
}
