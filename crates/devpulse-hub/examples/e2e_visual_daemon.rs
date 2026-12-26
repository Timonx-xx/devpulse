//! 真实全链路可视化演练驱动守护进程：
//! 复用 `tests/e2e_harness` 的真实假飞书服务器 + 真实沙箱 `devpulse-hub` 子进程 + 真实 `devpulse-core::Store` 假 Agent
//! + 本地隔离 Git 仓库（零 remote、绝不推送任何远端），供真实桌面端 UI（Chrome CDP + Vite）实时交互联调与宣传截图采集。

#[path = "../tests/e2e_harness/mod.rs"]
mod e2e_harness;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use devpulse_core::model::{ItemKind, SessionStatus, TurnIntent, TurnStatus};
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Mutex;
use tower_http::cors::CorsLayer;

use e2e_harness::SimulationWorld;

struct DaemonState {
    world: Mutex<SimulationWorld>,
    _git_temp: TempDir,
    git_path: PathBuf,
    http: reqwest::Client,
}

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("git {:?} failed: {e}", args));
    if !out.status.success() {
        panic!(
            "git {:?} exited {}: {}",
            args,
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn init_local_only_git_repo() -> (TempDir, PathBuf) {
    let td = tempfile::Builder::new()
        .prefix("dp-e2e-git-")
        .tempdir()
        .expect("create local-only git tempdir");
    let dir = td.path().join("pay-gateway-sandbox");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(dir.join(".ai/changes")).unwrap();
    std::fs::write(
        dir.join("README.md"),
        "# 支付网关（沙箱演练仓库 · 仅本地提交绝不推送远端）\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("src/callback.rs"),
        "pub fn handle_pay_callback(order_no: &str) -> bool {\n    !order_no.is_empty()\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".ai/AGENT_RULES.md"),
        "# 支付网关开发规范\n- 回调接口必须具备 order_no + event_id 幂等保护\n- 仅本地提交，严禁未确认推送远端\n",
    )
    .unwrap();

    run_git(&dir, &["init", "-b", "main"]);
    run_git(&dir, &["config", "user.name", "DevPulse Sandbox"]);
    run_git(&dir, &["config", "user.email", "sandbox@devpulse.local"]);
    run_git(&dir, &["add", "."]);
    run_git(&dir, &["commit", "-m", "chore(init): 初始化支付网关沙箱基线（仅本地无远端）"]);
    // 严格确保零 remote，物理上杜绝任何远端推送
    assert!(
        run_git(&dir, &["remote"]).trim().is_empty(),
        "沙箱 Git 仓库严禁配置任何 remote"
    );
    (td, dir)
}

fn commit_local_fix(dir: &Path, branch: &str, file_rel: &str, content: &str, msg: &str) {
    let _ = Command::new("git")
        .current_dir(dir)
        .args(["checkout", "-B", branch])
        .output();
    let target = dir.join(file_rel);
    if let Some(p) = target.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    std::fs::write(&target, content).unwrap();
    run_git(dir, &["add", "."]);
    let status = run_git(dir, &["status", "--porcelain"]);
    if !status.trim().is_empty() {
        run_git(dir, &["commit", "-m", msg]);
    }
}

fn collect_git_overview(dir: &Path) -> Value {
    let branch = run_git(dir, &["rev-parse", "--abbrev-ref", "HEAD"])
        .trim()
        .to_string();
    let head = run_git(dir, &["rev-parse", "HEAD"]).trim().to_string();
    let log_raw = run_git(
        dir,
        &[
            "log",
            "--all",
            "--max-count=20",
            "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ct%x1f%s%x1f%D",
        ],
    );
    let commits: Vec<Value> = log_raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let parts: Vec<&str> = line.split('\x1f').collect();
            let parents: Vec<String> = parts
                .get(2)
                .unwrap_or(&"")
                .split_whitespace()
                .map(str::to_string)
                .collect();
            let refs: Vec<String> = parts
                .get(6)
                .unwrap_or(&"")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            json!({
                "hash": parts.first().copied().unwrap_or(""),
                "short": parts.get(1).copied().unwrap_or(""),
                "parents": parents,
                "author": parts.get(3).copied().unwrap_or(""),
                "committed_at": parts.get(4).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0) * 1000,
                "subject": parts.get(5).copied().unwrap_or(""),
                "refs": refs,
            })
        })
        .collect();

    let branches_raw = run_git(
        dir,
        &[
            "for-each-ref",
            "--format=%(refname:short)%09%(HEAD)%09%(objectname)%09%(subject)%09%(committerdate:unix)",
            "refs/heads",
        ],
    );
    let branches: Vec<Value> = branches_raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let p: Vec<&str> = line.split('\t').collect();
            let name = p.first().copied().unwrap_or("");
            let is_cur = p.get(1).copied().unwrap_or("") == "*";
            json!({
                "name": name,
                "remote": false,
                "current": is_cur,
                "upstream": Value::Null,
                "ahead": 0,
                "behind": 0,
                "head": p.get(2).copied().unwrap_or(""),
                "subject": p.get(3).copied().unwrap_or(""),
                "committed_at": p.get(4).and_then(|s| s.parse::<i64>().ok()).unwrap_or(0) * 1000,
                "merged": name == "main",
                "checked_out": is_cur,
            })
        })
        .collect();

    json!({
        "path": dir.display().to_string(),
        "status": {
            "branch": branch,
            "head": head,
            "upstream": Value::Null,
            "ahead": 0,
            "behind": 0,
            "staged": 0,
            "unstaged": 0,
            "untracked": 0,
            "conflicted": [],
            "merging": false,
            "files": []
        },
        "branches": branches,
        "commits": commits
    })
}

async fn get_sim_state(State(st): State<Arc<DaemonState>>) -> Json<Value> {
    let w = st.world.lock().await;
    let bot_status = w.hub.bot_status(&w.admin.token).await;

    let collect_agent = |agent: &e2e_harness::fake_agent::FakeAgent| -> Value {
        let store = agent.store.lock().unwrap();
        let store_device_id = store.device_id().to_string();
        let tasks = store.list_tasks().unwrap_or_default();
        let mut details = serde_json::Map::new();
        let mut briefs = Vec::new();
        for t in &tasks {
            if let Ok(d) = store.task_detail(&t.id) {
                let last_turn = d.turns.last();
                let first_sess = d.sessions.first();
                briefs.push(json!({
                    "task_id": t.id,
                    "engine": first_sess.map(|s| s.engine.clone()).unwrap_or_else(|| "codex".into()),
                    "model": "gpt-5.4",
                    "exec_device": store_device_id,
                    "branch": first_sess.and_then(|s| s.branch.clone()),
                    "turns": d.turns.len(),
                    "turn_status": last_turn.map(|tu| tu.status),
                    "started_at": last_turn.and_then(|tu| tu.started_at),
                    "ended_at": last_turn.and_then(|tu| tu.ended_at),
                    "failure_message": last_turn.and_then(|tu| tu.failure_message.clone()),
                    "source": d.source,
                    "awaiting_confirmation": false,
                }));
                details.insert(t.id.clone(), serde_json::to_value(&d).unwrap_or(Value::Null));
            }
        }
        let projects = store.list_projects().unwrap_or_default();
        json!({
            "space_id": agent.space_id,
            "device_id": agent.device_id,
            "store_device_id": store_device_id,
            "tasks": tasks,
            "briefs": briefs,
            "details": details,
            "projects": projects,
            "acked_cancels": agent.acked_cancels,
        })
    };

    let cards: Vec<Value> = w
        .feishu
        .all_cards()
        .into_iter()
        .map(|c| {
            json!({
                "message_id": c.message_id,
                "parent_id": c.parent_id,
                "chat_id": c.chat_id,
                "template": c.template,
                "title": c.title,
                "markdown": c.markdown,
                "revisions": c.revisions,
                "buttons": c.buttons.iter().map(|b| json!({"label": b.label, "token": b.token})).collect::<Vec<_>>(),
            })
        })
        .collect();

    let records: Vec<Value> = w
        .feishu
        .bitable_records()
        .into_iter()
        .map(|r| {
            json!({
                "record_id": r.record_id,
                "app_token": r.app_token,
                "table_id": r.table_id,
                "fields": r.fields,
            })
        })
        .collect();

    Json(json!({
        "hub_url": w.hub.base_url,
        "feishu_url": w.feishu.base_url,
        "chat_id": w.chat_id,
        "chat_name": w.chat_name,
        "pay_project_id": w.pay_project_id,
        "secret_project_id": w.secret_project_id,
        "users": {
            "admin": { "id": w.admin.id, "token": w.admin.token, "open_id": w.admin.open_id, "display_name": w.admin.display_name, "username": "sim_admin", "role": "admin" },
            "alice": { "id": w.alice.id, "token": w.alice.token, "open_id": w.alice.open_id, "display_name": w.alice.display_name, "username": "sim_alice", "role": "member" },
            "bob": { "id": w.bob.id, "token": w.bob.token, "open_id": w.bob.open_id, "display_name": w.bob.display_name, "username": "sim_bob", "role": "member" },
            "maintainer": { "id": w.maintainer.id, "token": w.maintainer.token, "open_id": w.maintainer.open_id, "display_name": w.maintainer.display_name, "username": "sim_mnt", "role": "member" },
            "outsider": { "id": w.outsider.id, "token": w.outsider.token, "open_id": w.outsider.open_id, "display_name": w.outsider.display_name, "username": "sim_out", "role": "member" }
        },
        "bot_status": bot_status,
        "feishu_cards": cards,
        "bitable_records": records,
        "ws_connect_count": w.feishu.ws_connect_count(),
        "agents": {
            "alice": collect_agent(&w.alice_agent),
            "bob": collect_agent(&w.bob_agent),
        },
        "git_overview": collect_git_overview(&st.git_path),
    }))
}

#[derive(Deserialize)]
struct GroupMsgReq {
    event_id: String,
    message_id: String,
    sender_open_id: String,
    text: String,
    #[serde(default)]
    extra_mentions: Vec<(String, String)>,
    #[serde(default)]
    parent_id: Option<String>,
}

async fn sim_group_msg(
    State(st): State<Arc<DaemonState>>,
    Json(req): Json<GroupMsgReq>,
) -> Json<Value> {
    let w = st.world.lock().await;
    let refs: Vec<(&str, &str)> = req
        .extra_mentions
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let res = w
        .feishu
        .send_group_message(
            &req.event_id,
            &req.message_id,
            &w.chat_id,
            &req.sender_open_id,
            &req.text,
            &refs,
            req.parent_id.as_deref(),
        )
        .await;
    let card_mid = w
        .feishu
        .latest_card_for_parent(&req.message_id)
        .map(|c| c.message_id);
    match res {
        Ok(ack) => Json(json!({"ok": true, "ack": ack, "card_mid": card_mid})),
        Err(e) => Json(json!({"ok": false, "error": e})),
    }
}

#[derive(Deserialize)]
struct ClickReq {
    card_mid: String,
    label: String,
    operator_open_id: String,
}

async fn sim_click(State(st): State<Arc<DaemonState>>, Json(req): Json<ClickReq>) -> Json<Value> {
    let w = st.world.lock().await;
    match w
        .feishu
        .click_card_button(&req.card_mid, &req.label, &req.operator_open_id)
        .await
    {
        Ok(cb) => Json(json!({"ok": true, "callback": cb})),
        Err(e) => Json(json!({"ok": false, "error": e})),
    }
}

#[derive(Deserialize)]
struct RaceClaimReq {
    card_mid: String,
    label: String,
    op_a: String,
    op_b: String,
}

async fn sim_race_claim(
    State(st): State<Arc<DaemonState>>,
    Json(req): Json<RaceClaimReq>,
) -> Json<Value> {
    let w = st.world.lock().await;
    let Some(btn) = w.feishu.find_button(&req.card_mid, &req.label) else {
        return Json(json!({"ok": false, "error": "button not found"}));
    };
    let (a, b) = tokio::join!(
        w.feishu
            .click_card_token(&req.card_mid, &btn.place_id, btn.dm, &btn.token, &req.op_a),
        w.feishu
            .click_card_token(&req.card_mid, &btn.place_id, btn.dm, &btn.token, &req.op_b),
    );
    Json(json!({
        "ok": true,
        "a": a.unwrap_or_else(|e| json!({"error": e})),
        "b": b.unwrap_or_else(|e| json!({"error": e})),
    }))
}

#[derive(Deserialize)]
struct RaceApiClaimReq {
    capsule_id: String,
}

async fn sim_race_api_claim(
    State(st): State<Arc<DaemonState>>,
    Json(req): Json<RaceApiClaimReq>,
) -> Json<Value> {
    let w = st.world.lock().await;
    let ((sa, ba), (sb, bb)) = tokio::join!(
        w.hub.claim_capsule(&w.alice.token, &req.capsule_id),
        w.hub.claim_capsule(&w.bob.token, &req.capsule_id),
    );
    Json(json!({
        "ok": true,
        "alice": { "status": sa.as_u16(), "body": ba },
        "bob": { "status": sb.as_u16(), "body": bb }
    }))
}

#[derive(Deserialize)]
struct AgentClaimReq {
    agent: String,
    #[serde(default)]
    branch: Option<String>,
}

async fn sim_agent_claim(
    State(st): State<Arc<DaemonState>>,
    Json(req): Json<AgentClaimReq>,
) -> Json<Value> {
    let mut w = st.world.lock().await;
    let agent = if req.agent == "bob" {
        &mut w.bob_agent
    } else {
        &mut w.alice_agent
    };
    let claimed = agent.wait_and_claim_dispatch(Duration::from_secs(6)).await;
    // 在真实 devpulse-core::Store 里写入回合与用户提问项，确保 TaskPage 完整展示真实对话流
    {
        let mut store = agent.store.lock().unwrap();
        if let Ok(detail) = store.task_detail(&claimed.task_id)
            && let Some(sess) = detail.sessions.first()
        {
            if let Some(ref br) = req.branch {
                let _ = store.set_session_workspace(
                    &sess.id,
                    &st.git_path.display().to_string(),
                    Some(br),
                    None,
                );
            }
            let _ = store.set_session_status(&sess.id, SessionStatus::Running);
            let intent = if claimed.mode == "execute" {
                TurnIntent::FollowUp
            } else {
                TurnIntent::Start
            };
            let prompt_text = if claimed.mode == "execute" {
                "已在飞书卡片点击「开始执行」，请按确认方案实施修复、补充单测并在本地提交（绝不推送远端）。".to_string()
            } else {
                claimed.prompt.clone()
            };
            if let Ok(turn) = store.start_turn(&sess.id, intent, &prompt_text) {
                let _ = store.append_item(
                    &turn.id,
                    ItemKind::UserMessage,
                    None,
                    &json!({"content": [{"type": "text", "text": prompt_text}]}),
                );
            }
        }
    }
    Json(json!({
        "ok": true,
        "dispatch_id": claimed.dispatch_id,
        "task_id": claimed.task_id,
        "mode": claimed.mode,
        "capsule_id": claimed.capsule_id,
        "chat_name": claimed.chat_name,
        "reporter_name": claimed.reporter_name,
        "reporter_bound": claimed.reporter_bound,
    }))
}

#[derive(Deserialize)]
struct AgentReportReq {
    agent: String,
    dispatch_id: String,
    task_id: String,
    status: String,
    project_name: String,
    branch: String,
    summary: String,
    #[serde(default)]
    make_local_commit: bool,
}

async fn sim_agent_report(
    State(st): State<Arc<DaemonState>>,
    Json(req): Json<AgentReportReq>,
) -> Json<Value> {
    if req.make_local_commit {
        commit_local_fix(
            &st.git_path,
            &req.branch,
            "src/callback.rs",
            "use std::collections::HashSet;\n\npub fn handle_pay_callback(seen: &mut HashSet<String>, order_no: &str, event_id: &str) -> bool {\n    if order_no.is_empty() || event_id.is_empty() { return false; }\n    seen.insert(format!(\"{order_no}:{event_id}\"))\n}\n",
            "fix(pay): 补齐支付回调 order_no + event_id 幂等防重（沙箱仅本地提交）",
        );
    }
    let mut w = st.world.lock().await;
    let agent = if req.agent == "bob" {
        &mut w.bob_agent
    } else {
        &mut w.alice_agent
    };
    // 写入真实步骤条目（reasoning / command / file_change / agent_message）供真实桌面端 TaskPage 渲染
    {
        let mut store = agent.store.lock().unwrap();
        if let Ok(detail) = store.task_detail(&req.task_id)
            && let Some(turn) = detail.turns.last()
        {
            let _ = store.append_item(
                &turn.id,
                ItemKind::Reasoning,
                None,
                &json!({"text": if req.status == "analysis_ready" {
                    "只读检索 .ai/AGENT_RULES.md 与 src/callback.rs，确认未对 order_no + event_id 做幂等去重。"
                } else {
                    "按已确认方案实施幂等防重改造，执行本地测试并在隔离分支完成仅本地提交（不推送远端）。"
                }}),
            );
            if req.make_local_commit {
                let _ = store.append_item(
                    &turn.id,
                    ItemKind::FileChange,
                    None,
                    &json!({"path": "src/callback.rs", "status": "modified", "additions": 6, "deletions": 2}),
                );
                let _ = store.append_item(
                    &turn.id,
                    ItemKind::Command,
                    None,
                    &json!({"command": "cargo test --locked (local sandbox)", "exit_code": 0, "output": "test callback_idempotent ... ok"}),
                );
            }
            let _ = store.append_item(
                &turn.id,
                ItemKind::AgentMessage,
                None,
                &json!({"text": req.summary}),
            );
            let t_st = match req.status.as_str() {
                "completed" | "analysis_ready" => TurnStatus::Completed,
                "cancelled" | "interrupted" => TurnStatus::Interrupted,
                _ => TurnStatus::Failed,
            };
            let _ = store.finish_turn(&turn.id, t_st, None);
            if let Some(sess) = detail.sessions.first() {
                let _ = store.set_session_status(&sess.id, SessionStatus::Idle);
            }
        }
    }

    let (code, body) = agent
        .report_result(
            &req.dispatch_id,
            &req.task_id,
            &req.status,
            &req.project_name,
            &req.branch,
            &req.summary,
        )
        .await;
    Json(json!({"ok": code.is_success(), "status": code.as_u16(), "body": body}))
}

#[derive(Deserialize)]
struct AgentCancelReq {
    agent: String,
}

async fn sim_agent_cancels(
    State(st): State<Arc<DaemonState>>,
    Json(req): Json<AgentCancelReq>,
) -> Json<Value> {
    let mut w = st.world.lock().await;
    let agent = if req.agent == "bob" {
        &mut w.bob_agent
    } else {
        &mut w.alice_agent
    };
    let handled = agent.process_decided_actions().await;
    let mut store = agent.store.lock().unwrap();
    for (did, tid_opt) in &handled {
        if let Some(tid) = tid_opt
            && let Ok(detail) = store.task_detail(tid)
            && let Some(turn) = detail.turns.last()
        {
            let _ = store.append_item(
                &turn.id,
                ItemKind::Notice,
                Some(&format!("feishu_cancel:{did}")),
                &json!({"type": "feishu_cancelled", "text": "已在飞书卡片点击「停止 / 取消」，本地任务已同步停止并 ACK。"}),
            );
            let _ = store.finish_turn(&turn.id, TurnStatus::Interrupted, None);
        }
    }
    Json(json!({"ok": true, "handled": handled}))
}

#[derive(Deserialize)]
struct FaultReq {
    action: String,
    #[serde(default)]
    code: Option<i64>,
    #[serde(default)]
    value: Option<bool>,
}

async fn sim_fault(State(st): State<Arc<DaemonState>>, Json(req): Json<FaultReq>) -> Json<Value> {
    let mut w = st.world.lock().await;
    match req.action.as_str() {
        "cut_network" => {
            w.feishu.cut_network();
            Json(json!({"ok": true}))
        }
        "restore_network" => {
            let before = w.feishu.ws_connect_count();
            w.feishu.restore_network();
            w.feishu
                .wait_ws_connected(before + 1, Duration::from_secs(10))
                .await;
            let st_val = w.wait_bot_state("connected", Duration::from_secs(8)).await;
            Json(json!({"ok": true, "bot_status": st_val}))
        }
        "restart_hub" => {
            let before = w.feishu.ws_connect_count();
            w.hub.restart().await;
            let can_reconnect = {
                let f = w.feishu.state.faults.lock().unwrap();
                !f.network_down && !f.auth_unauthorized
            };
            if can_reconnect {
                w.feishu
                    .wait_ws_connected(before + 1, Duration::from_secs(10))
                    .await;
                let _ = w.wait_bot_state("connected", Duration::from_secs(8)).await;
            }
            Json(json!({"ok": true, "ws_connect_count": w.feishu.ws_connect_count()}))
        }
        "bitable_perm" => {
            w.feishu.set_faults(|f| f.bitable_perm_code = req.code);
            Json(json!({"ok": true}))
        }
        "auth_unauthorized" => {
            let v = req.value.unwrap_or(true);
            w.feishu.set_faults(|f| f.auth_unauthorized = v);
            if v {
                let st_val = w
                    .wait_bot_state("unauthorized", Duration::from_secs(8))
                    .await;
                return Json(json!({"ok": true, "bot_status": st_val}));
            }
            Json(json!({"ok": true}))
        }
        "reject_single_select_once" => {
            w.feishu.set_faults(|f| {
                f.reject_single_select_once = req.value.unwrap_or(true);
                f.single_select_rejected = false;
            });
            Json(json!({"ok": true}))
        }
        other => Json(json!({"ok": false, "error": format!("unknown fault: {other}")})),
    }
}

async fn hub_proxy(
    State(st): State<Arc<DaemonState>>,
    AxumPath(rest): AxumPath<String>,
    method: Method,
    headers: HeaderMap,
    Query(query): Query<Vec<(String, String)>>,
    body: Bytes,
) -> Response {
    let hub_base = {
        let w = st.world.lock().await;
        w.hub.base_url.clone()
    };
    let mut url = format!("{hub_base}/{}", rest.trim_start_matches('/'));
    if !query.is_empty() {
        let qs: Vec<String> = query
            .into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        url.push('?');
        url.push_str(&qs.join("&"));
    }
    let req_method = reqwest::Method::from_bytes(method.as_str().as_bytes()).unwrap();
    let mut req = st.http.request(req_method, &url);
    if let Some(auth) = headers.get("authorization")
        && let Ok(s) = auth.to_str()
    {
        req = req.header("authorization", s);
    }
    if !body.is_empty() {
        req = req.header("content-type", "application/json").body(body);
    }
    match req.send().await {
        Ok(resp) => {
            let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let bytes = resp.bytes().await.unwrap_or_default();
            (status, [("content-type", "application/json")], bytes).into_response()
        }
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": format!("沙箱 Hub 代理失败：{e}")})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct FeishuViewQuery {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    highlight_card: Option<String>,
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// 渲染假飞书服务器的实时真实状态视图（飞书群交互卡片 JSON 2.0 + 飞书多维表实时记录）。
async fn feishu_visual_view(
    State(st): State<Arc<DaemonState>>,
    Query(q): Query<FeishuViewQuery>,
) -> Html<String> {
    let w = st.world.lock().await;
    let cards = w.feishu.all_cards();
    let records = w.feishu.bitable_records();
    let banner_title = q.title.unwrap_or_else(|| "假飞书群聊卡片 × 多维表实时同步状态".into());

    let mut cards_html = String::new();
    for c in cards.iter().rev().take(4) {
        let color = match c.template.as_str() {
            "blue" => "#2563eb",
            "green" => "#16a34a",
            "orange" => "#ea580c",
            "red" => "#dc2626",
            "grey" => "#64748b",
            _ => "#334155",
        };
        let highlight = q.highlight_card.as_deref() == Some(c.message_id.as_str());
        let border = if highlight { "2px solid #2563eb" } else { "1px solid #e2e8f0" };
        let btns: String = if c.buttons.is_empty() {
            "<span class=\"muted-tag\">终态卡片 · 零交互按钮（旧令牌全部消费）</span>".into()
        } else {
            c.buttons
                .iter()
                .map(|b| format!("<span class=\"btn\">{}</span>", html_escape(&b.label)))
                .collect::<Vec<_>>()
                .join("")
        };
        cards_html.push_str(&format!(
            "<div class=\"card\" style=\"border:{border}\">\
               <div class=\"card-hdr\" style=\"background:{color}\">{}<span class=\"rev\">rev {} · {}</span></div>\
               <div class=\"card-body\"><pre>{}</pre></div>\
               <div class=\"card-btns\">{btns}</div>\
             </div>",
            html_escape(&c.title),
            c.revisions,
            html_escape(&c.message_id),
            html_escape(&c.markdown),
        ));
    }

    let mut rows_html = String::new();
    for r in &records {
        let f = &r.fields;
        let title = f.get("标题").and_then(Value::as_str).unwrap_or("");
        let status = f.get("状态").and_then(Value::as_str).unwrap_or("");
        let reporter = f.get("提出人").and_then(Value::as_str).unwrap_or("");
        let desc = f.get("描述").and_then(Value::as_str).unwrap_or("");
        let note = f.get("处理说明").and_then(Value::as_str).unwrap_or("");
        let st_cls = match status {
            "待认领" => "st-pool",
            "进行中" => "st-run",
            "待验收" | "已完成" => "st-done",
            "已取消" => "st-cancel",
            _ => "st-pool",
        };
        rows_html.push_str(&format!(
            "<tr><td><code>{}</code></td><td><strong>{}</strong></td><td><span class=\"pill {st_cls}\">{}</span></td><td>{}</td><td class=\"desc\">{}</td><td>{}</td></tr>",
            html_escape(&r.record_id),
            html_escape(title),
            html_escape(status),
            html_escape(reporter),
            html_escape(desc),
            html_escape(note),
        ));
    }

    Html(format!(
        r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<title>{}</title>
<style>
  * {{ box-sizing: border-box; }}
  body {{ margin: 0; font-family: -apple-system, BlinkMacSystemFont, "PingFang SC", "Helvetica Neue", sans-serif; background: #f5f7fb; color: #0f172a; }}
  .top {{ background: #ffffff; border-bottom: 1px solid #e2e8f0; padding: 18px 28px; display: flex; justify-content: space-between; align-items: center; }}
  .top h1 {{ margin: 0; font-size: 18px; font-weight: 700; color: #0f172a; }}
  .badge {{ font-size: 12px; background: #eff6ff; color: #1d4ed8; padding: 4px 10px; border-radius: 999px; font-weight: 600; }}
  .grid {{ display: grid; grid-template-columns: 470px 1fr; gap: 22px; padding: 24px 28px; }}
  .panel {{ background: #fff; border: 1px solid #e2e8f0; border-radius: 14px; padding: 18px; box-shadow: 0 2px 10px rgba(15,23,42,.04); }}
  .panel h2 {{ margin: 0 0 14px; font-size: 14px; color: #334155; letter-spacing: .2px; }}
  .card {{ border-radius: 10px; overflow: hidden; margin-bottom: 14px; background: #fff; }}
  .card-hdr {{ color: #fff; padding: 10px 14px; font-size: 13px; font-weight: 600; display: flex; justify-content: space-between; align-items: center; }}
  .rev {{ font-size: 11px; opacity: .88; font-weight: 500; }}
  .card-body {{ padding: 12px 14px; font-size: 12.5px; line-height: 1.55; color: #334155; }}
  .card-body pre {{ margin: 0; white-space: pre-wrap; font-family: inherit; }}
  .card-btns {{ padding: 10px 14px; border-top: 1px solid #f1f5f9; display: flex; gap: 8px; flex-wrap: wrap; background: #fafcff; }}
  .btn {{ font-size: 12px; padding: 5px 11px; border-radius: 6px; border: 1px solid #cbd5e1; background: #fff; color: #0f172a; font-weight: 500; }}
  .btn:first-child {{ background: #2563eb; border-color: #2563eb; color: #fff; }}
  .muted-tag {{ font-size: 12px; color: #64748b; }}
  table {{ width: 100%; border-collapse: collapse; font-size: 12.5px; }}
  th, td {{ text-align: left; padding: 10px 10px; border-bottom: 1px solid #f1f5f9; vertical-align: top; }}
  th {{ color: #64748b; font-weight: 600; background: #f8fafc; white-space: nowrap; }}
  td:nth-child(3), td:nth-child(4) {{ white-space: nowrap; }}
  .desc {{ max-width: 280px; white-space: pre-wrap; color: #475569; }}
  .pill {{ display: inline-block; padding: 2px 9px; border-radius: 999px; font-size: 12px; font-weight: 600; white-space: nowrap; }}
  .st-pool {{ background: #eff6ff; color: #1d4ed8; }}
  .st-run {{ background: #fff7ed; color: #c2410c; }}
  .st-done {{ background: #f0fdf4; color: #15803d; }}
  .st-cancel {{ background: #f1f5f9; color: #475569; }}
</style>
</head>
<body>
  <div class="top">
    <h1>{}</h1>
    <span class="badge">假飞书 Protobuf WS 连接数: {} · 多维表记录: {} 条</span>
  </div>
  <div class="grid">
    <div class="panel">
      <h2>飞书群「{}」实时交互卡片（JSON 2.0）</h2>
      {}
    </div>
    <div class="panel">
      <h2>飞书多维表「支付缺陷表」实时同步真相源</h2>
      <table>
        <thead><tr><th>Record ID</th><th>标题（已清洗）</th><th>状态</th><th>提出人</th><th>描述 / 补充</th><th>处理说明</th></tr></thead>
        <tbody>{}</tbody>
      </table>
    </div>
  </div>
</body>
</html>"#,
        html_escape(&banner_title),
        html_escape(&banner_title),
        w.feishu.ws_connect_count(),
        records.len(),
        html_escape(&w.chat_name),
        cards_html,
        rows_html
    ))
}

#[tokio::main]
async fn main() {
    let (git_temp, git_path) = init_local_only_git_repo();
    let world = SimulationWorld::bootstrap().await;
    let hub_url = world.hub.base_url.clone();
    let feishu_url = world.feishu.base_url.clone();

    let state = Arc::new(DaemonState {
        world: Mutex::new(world),
        _git_temp: git_temp,
        git_path,
        http: reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap(),
    });

    let app = Router::new()
        .route("/__sim/state", get(get_sim_state))
        .route("/__sim/feishu/group-msg", post(sim_group_msg))
        .route("/__sim/feishu/click", post(sim_click))
        .route("/__sim/feishu/race-claim", post(sim_race_claim))
        .route("/__sim/feishu/race-api-claim", post(sim_race_api_claim))
        .route("/__sim/agent/claim", post(sim_agent_claim))
        .route("/__sim/agent/report", post(sim_agent_report))
        .route("/__sim/agent/process-cancels", post(sim_agent_cancels))
        .route("/__sim/fault", post(sim_fault))
        .route("/__sim/feishu-view", get(feishu_visual_view))
        .route("/__hub_proxy/{*rest}", any(hub_proxy))
        .layer(CorsLayer::permissive())
        .with_state(state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    println!(
        "READY {}",
        json!({
            "control_url": format!("http://{addr}"),
            "hub_url": hub_url,
            "feishu_url": feishu_url,
            "git_path": state.git_path.display().to_string(),
        })
    );

    let shutdown = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
        .unwrap();
    drop(state);
}
