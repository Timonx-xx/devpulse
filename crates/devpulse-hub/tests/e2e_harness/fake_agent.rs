//! 假 Agent（模拟桌面端 HubDispatchBridge + 本机 SQLite Store 任务状态机）。
//!
//! 特点：
//! - 复用真实 `devpulse_core::store::Store` 持久化本地任务态（`Active` / `Done` / `Stopped` / `Attention`）；
//! - 严格遵循桌面端派活协议：`GET /pending` -> `POST /claim` -> `POST /bind-task` -> `POST /result` + `DELETE /actions/ack`；
//! - 支持分阶段受控推进（先领取并绑定 task_id，暂停在中途以便测试注入 Hub 重启或取消竞态，再回报结果）；
//! - 临时目录在 `Drop` 时自动删除，零磁盘残留。

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use axum::http::StatusCode;
use devpulse_core::model::{NewTask, TaskSource, TaskStatus};
use devpulse_core::store::Store;
use serde_json::{Value, json};
use tempfile::TempDir;

#[derive(Debug, Clone)]
pub struct ClaimedDispatch {
    pub dispatch_id: String,
    pub task_id: String,
    pub mode: String,
    pub capsule_id: Option<String>,
    pub chat_name: Option<String>,
    pub reporter_name: Option<String>,
    pub reporter_bound: bool,
    pub prompt: String,
}

pub struct FakeAgent {
    _temp_dir: TempDir,
    pub store: Mutex<Store>,
    pub hub_url: String,
    pub token: String,
    pub user_id: String,
    pub display_name: String,
    pub device_id: String,
    pub space_id: String,
    pub project_map: HashMap<String, String>,
    pub active_dispatches: HashMap<String, ClaimedDispatch>,
    pub acked_cancels: Vec<(String, Option<String>)>,
    http: reqwest::Client,
}

impl FakeAgent {
    pub fn new(
        hub_url: &str,
        token: &str,
        user_id: &str,
        display_name: &str,
        device_id: &str,
        hub_projects: &[(&str, &str)],
    ) -> Self {
        let temp_dir = tempfile::Builder::new()
            .prefix(&format!("dp-e2e-agent-{device_id}-"))
            .tempdir()
            .expect("create fake agent temp dir");
        let db_path = temp_dir.path().join("local-agent.db");
        let mut store = Store::open(&db_path).expect("open fake agent local store");
        let sp = store
            .upsert_team_space(hub_url, Some("team-e2e"), "沙箱团队")
            .expect("upsert fake agent team space");
        let mut project_map = HashMap::new();
        for (hpid, name) in hub_projects {
            let p = store
                .upsert_hub_project(&sp.id, hpid, name, None, None)
                .expect("upsert fake agent hub project");
            project_map.insert((*hpid).to_string(), p.project.id);
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("fake agent http client");
        Self {
            _temp_dir: temp_dir,
            store: Mutex::new(store),
            hub_url: hub_url.to_string(),
            token: token.to_string(),
            user_id: user_id.to_string(),
            display_name: display_name.to_string(),
            device_id: device_id.to_string(),
            space_id: sp.id,
            project_map,
            active_dispatches: HashMap::new(),
            acked_cancels: Vec::new(),
            http,
        }
    }

    pub async fn call_json(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let m = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let mut req = self
            .http
            .request(m, format!("{}{}", self.hub_url, uri))
            .bearer_auth(&self.token);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req
            .send()
            .await
            .unwrap_or_else(|e| panic!("FakeAgent({}) 请求 {method} {uri} 失败：{e}", self.display_name));
        let status = StatusCode::from_u16(resp.status().as_u16()).unwrap();
        let val = resp.json::<Value>().await.unwrap_or_else(|_| json!({}));
        (status, val)
    }

    pub async fn poll_pending(&self) -> (StatusCode, Value) {
        self.call_json("GET", "/api/feishu/dispatches/pending", None)
            .await
    }

    /// 消费飞书卡片/桌面取消产生的 `decided_actions`，将本地任务同步置为 `TaskStatus::Stopped` 并 ACK。
    pub async fn process_decided_actions(&mut self) -> Vec<(String, Option<String>)> {
        let (st, resp) = self.poll_pending().await;
        assert_eq!(st, StatusCode::OK, "poll_pending failed: {resp}");
        let mut handled = Vec::new();
        let Some(actions) = resp.get("decided_actions").and_then(Value::as_array) else {
            return handled;
        };
        for act in actions {
            let Some(did) = act.get("dispatch_id").and_then(Value::as_str) else {
                continue;
            };
            let tid = act
                .get("task_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| self.active_dispatches.get(did).map(|c| c.task_id.clone()));

            if let Some(ref local_tid) = tid {
                let _ = self.store.lock().unwrap().set_task_status(local_tid, TaskStatus::Stopped);
            }
            self.active_dispatches.remove(did);
            let (ack_st, ack_val) = self
                .call_json(
                    "DELETE",
                    &format!("/api/feishu/dispatches/{did}/actions/ack"),
                    None,
                )
                .await;
            assert_eq!(ack_st, StatusCode::OK, "ack_action failed: {ack_val}");
            handled.push((did.to_string(), tid.clone()));
            self.acked_cancels.push((did.to_string(), tid));
        }
        handled
    }

    /// 轮询并领取下一条待执行派活（自动 `claim` + 建/复用本地任务 + `bind-task`），返回后停在执行中态。
    pub async fn claim_next_dispatch(&mut self) -> Option<ClaimedDispatch> {
        let (st, resp) = self.poll_pending().await;
        assert_eq!(st, StatusCode::OK, "poll_pending failed: {resp}");
        let dispatches = resp.get("dispatches").and_then(Value::as_array)?;
        let item = dispatches.first()?;
        let did = item["id"].as_str()?.to_string();
        let mode = item
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("analysis")
            .to_string();
        let prompt = item
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let parent_task_id = item
            .get("parent_task_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let hub_project_id = item
            .get("project_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        let chat_name = item
            .get("chat_name")
            .and_then(Value::as_str)
            .map(str::to_string);
        let reporter_name = item
            .get("reporter_name")
            .and_then(Value::as_str)
            .map(str::to_string);
        let reporter_bound = item
            .get("reporter_bound")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let capsule_id = item
            .get("capsule_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        let title_clean = {
            let c = devpulse_feishu::clean_feishu_title(&prompt, 48);
            if c.is_empty() { "飞书派活任务".into() } else { c }
        };

        let mut claim_body = json!({
            "device": self.device_id,
            "task_title": title_clean,
        });
        if let Some(ref ptid) = parent_task_id {
            claim_body["task_id"] = json!(ptid);
        }
        let (cst, cval) = self
            .call_json(
                "POST",
                &format!("/api/feishu/dispatches/{did}/claim"),
                Some(claim_body),
            )
            .await;
        assert_eq!(cst, StatusCode::OK, "claim_dispatch failed: {cval}");

        let task_id = {
            let mut st_guard = self.store.lock().unwrap();
            if let Some(ptid) = parent_task_id
                && st_guard.get_task(&ptid).is_ok()
            {
                let _ = st_guard.set_task_status(&ptid, TaskStatus::Active);
                ptid
            } else {
                let local_pid = hub_project_id
                    .as_deref()
                    .and_then(|h| self.project_map.get(h))
                    .cloned();
                let detail = st_guard
                    .create_task(&NewTask {
                        title: Some(title_clean.clone()),
                        project_id: local_pid.clone(),
                        space_id: Some(self.space_id.clone()),
                        scratch: local_pid.is_none(),
                        source: Some(TaskSource::feishu(
                            reporter_name.as_deref(),
                            chat_name.as_deref(),
                        )),
                        engine: Some("fake-agent".into()),
                        ..Default::default()
                    })
                    .expect("create fake agent local task");
                detail.task.id
            }
        };

        let (bst, bval) = self
            .call_json(
                "POST",
                &format!("/api/feishu/dispatches/{did}/bind-task"),
                Some(json!({
                    "task_id": task_id,
                    "task_title": title_clean,
                })),
            )
            .await;
        assert_eq!(bst, StatusCode::OK, "bind_dispatch_task failed: {bval}");

        let claimed = ClaimedDispatch {
            dispatch_id: did.clone(),
            task_id,
            mode,
            capsule_id,
            chat_name,
            reporter_name,
            reporter_bound,
            prompt,
        };
        self.active_dispatches.insert(did, claimed.clone());
        Some(claimed)
    }

    /// 等待直到成功领取一条待执行派活。
    pub async fn wait_and_claim_dispatch(&mut self, timeout: Duration) -> ClaimedDispatch {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(d) = self.claim_next_dispatch().await {
                return d;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "FakeAgent({}) 等待可领取派活超时",
                self.display_name
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// 模拟假 Agent 完成分析或执行并向 Hub 回报结果，同时推进本地 SQLite 任务状态。
    pub async fn report_result(
        &mut self,
        dispatch_id: &str,
        task_id: &str,
        status: &str,
        project_name: &str,
        branch: &str,
        summary: &str,
    ) -> (StatusCode, Value) {
        let task_title = self
            .store
            .lock()
            .unwrap()
            .get_task(task_id)
            .map(|t| t.title)
            .unwrap_or_else(|_| "假Agent任务".into());
        let (st, val) = self
            .call_json(
                "POST",
                &format!("/api/feishu/dispatches/{dispatch_id}/result"),
                Some(json!({
                    "status": status,
                    "task_id": task_id,
                    "task_title": task_title,
                    "project_name": project_name,
                    "branch": branch,
                    "agent": "fake-agent",
                    "summary": summary
                })),
            )
            .await;
        if st == StatusCode::OK && val.get("ignored").is_none() {
            let local_st = match status {
                "completed" => TaskStatus::Done,
                "analysis_ready" | "needs_info" => TaskStatus::Attention,
                "interrupted" | "cancelled" | "stopped" => TaskStatus::Stopped,
                _ => TaskStatus::Attention,
            };
            let _ = self.store.lock().unwrap().set_task_status(task_id, local_st);
            self.active_dispatches.remove(dispatch_id);
        }
        (st, val)
    }

    pub fn task_status(&self, task_id: &str) -> TaskStatus {
        self.store
            .lock()
            .unwrap()
            .get_task(task_id)
            .expect("get fake agent local task")
            .status
    }
}
