//! 团队飞书派活的可靠回报：先落盘再发送，断网、Hub 重启或本机重启后继续补发；
//! 启动时按本机任务的真实状态对账，运行中定期向 Hub 报到。
use super::*;
use devpulse_core::ids::now_ms;
use devpulse_core::model::{TaskDetail, Turn};
use devpulse_core::store::hub_dispatch::HubDispatchLink;
use devpulse_runner::oplog::warn;

/// 超过该时长仍送不出去的回报不再保留（团队已解散、账号已更换等）。
const REPORT_TTL_MS: i64 = 30 * 24 * 3600 * 1000;

enum Delivery {
    Done,
    /// Hub 明确拒绝，重试也不会成功。
    Rejected(String),
    /// 仅这条派活暂时送不出去。
    RetryDispatch(String),
    /// 整个团队中心暂不可用（断网、登录失效、迁移冻结）。
    RetrySpace(String),
}

/// 按派活编号写入本机运行日志。只记状态与错误原因，不记结果摘要。
pub(super) fn trace(dispatch_id: &str, task_id: Option<&str>, status: &str, detail: Option<&str>) {
    if let Some(rec) = crate::diagnostics::global() {
        rec.log_dispatch(dispatch_id, task_id, status, detail);
    }
}

/// 派活结果摘要：优先本轮最终回复，其次失败原因。
pub(super) fn turn_summary(detail: Option<&TaskDetail>, turn: &Turn, latest_reply: &str) -> String {
    let paused = turn.failure_kind.as_deref().is_some_and(|k| k.starts_with("guardrail_"));
    if turn.status == TurnStatus::Interrupted && paused {
        return turn.failure_message.clone().unwrap_or_else(|| "任务已触发护栏暂停，等待确认。".into());
    }
    if !latest_reply.trim().is_empty() {
        return latest_reply.to_string();
    }
    let stored = detail.and_then(|d| {
        d.items
            .iter()
            .rev()
            .find(|i| i.turn_id == turn.id && i.kind == ItemKind::AgentMessage)
            .and_then(|i| i.payload.get("text").and_then(Value::as_str))
            .filter(|t| !t.trim().is_empty())
            .map(str::to_string)
    });
    stored
        .or_else(|| turn.failure_message.as_ref().map(|m| format!("错误信息：{m}")))
        .unwrap_or_default()
}

pub(super) fn result_body(status: &str, task_id: &str, detail: Option<&TaskDetail>, project: Option<&str>, summary: &str) -> Value {
    let sess = detail.and_then(|d| d.sessions.last());
    let redacted_summary = devpulse_core::sanitize::scan_and_redact_text(summary).redacted;
    json!({
        "status": status,
        "task_id": task_id,
        "task_title": detail.map(|d| d.task.title.clone()),
        "project_name": project,
        "branch": sess.and_then(|s| s.branch.clone()),
        "agent": sess.map(|s| s.engine.clone()),
        "summary": redacted_summary,
    })
}

impl HubClient {
    async fn deliver_report(&self, url: &str, token: &str, path: &str, body: &Value) -> Delivery {
        if let Err(e) = self.handshake(url).await {
            return Delivery::RetrySpace(e);
        }
        let mut body = body.clone();
        sanitize_payload(&mut body);
        let sent = self
            .http
            .post(format!("{url}{path}"))
            .header(protocol::HEADER, protocol::CURRENT)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await;
        let resp = match sent {
            Ok(r) => r,
            Err(e) => return Delivery::RetrySpace(net_err(e)),
        };
        let code = resp.status().as_u16();
        let Err(msg) = parse(resp).await else {
            return Delivery::Done;
        };
        match code {
            401 | 423 => Delivery::RetrySpace(msg),
            // 403 多为换了登录账号，换回来后仍可送达
            403 | 408 | 429 | 500.. => Delivery::RetryDispatch(msg),
            _ => Delivery::Rejected(msg),
        }
    }
}

impl HubDispatchBridge {
    pub(super) fn db(&self) -> std::sync::MutexGuard<'_, Store> {
        self.engine.store().lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn save_link(&self, link: &HubDispatchLink) {
        if let Err(e) = self.db().hub_dispatch_link_put(link) {
            warn("dispatch", &format!("保存派活关联失败 dispatch={}: {e}", link.dispatch_id));
        }
    }

    pub(super) fn drop_link(&self, dispatch_id: &str) {
        if let Err(e) = self.db().hub_dispatch_link_remove(dispatch_id) {
            warn("dispatch", &format!("移除派活关联失败 dispatch={dispatch_id}: {e}"));
        }
    }

    pub(super) fn link_of(task_id: &str, a: &ActiveHubDispatch, phase: &str) -> HubDispatchLink {
        HubDispatchLink {
            dispatch_id: a.dispatch_id.clone(),
            space_id: a.space_id.clone(),
            task_id: Some(task_id.to_string()),
            project_name: a.project_name.clone(),
            phase: phase.into(),
            read_only: a.read_only,
            created_at: now_ms(),
        }
    }

    /// 回报先落盘，再立即尝试发送。
    pub(super) fn report(self: &Arc<Self>, space_id: &str, dispatch_id: &str, op: &str, body: Value, closes_link: bool) {
        if let Err(e) = self.db().hub_dispatch_report(space_id, dispatch_id, op, &body, closes_link) {
            warn("dispatch", &format!("派活回报入队失败 dispatch={dispatch_id}: {e}"));
            return;
        }
        trace(dispatch_id, body["task_id"].as_str(), body["status"].as_str().unwrap_or(op), None);
        // 应用启动阶段没有异步运行时，由轮询循环补发
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let me = self.clone();
            rt.spawn(async move { me.flush_reports().await });
        }
    }

    /// 按顺序补发待发回报。同一派活前一条没送达时，后面的不越过它。
    pub(super) async fn flush_reports(&self) {
        let _one = self.flushing.lock().await;
        let rows = match self.db().hub_dispatch_reports() {
            Ok(r) => r,
            Err(e) => {
                warn("dispatch", &format!("读取派活回报队列失败：{e}"));
                return;
            }
        };
        let mut blocked: HashSet<String> = HashSet::new();
        for r in rows {
            if blocked.contains(&r.space_id) || blocked.contains(&r.dispatch_id) {
                continue;
            }
            if now_ms() - r.created_at > REPORT_TTL_MS {
                let _ = self.db().hub_dispatch_report_done(&r.id);
                continue;
            }
            let auth = {
                let s = self.db();
                self.hub.token_for(&s, &r.space_id).ok().flatten()
            };
            let Some((url, token)) = auth else {
                blocked.insert(r.space_id);
                continue;
            };
            let path = format!("/api/feishu/dispatches/{}/{}", r.dispatch_id, r.op);
            let outcome = self.hub.deliver_report(&url, &token, &path, &r.payload).await;
            // 长时间断网会反复重试，只记第一次和之后每 100 次
            let trace_retry = |e: &str| {
                if r.attempts % 100 == 0 {
                    trace(&r.dispatch_id, None, "retrying", Some(&format!("op={} 第 {} 次：{e}", r.op, r.attempts + 1)));
                }
            };
            let saved = match outcome {
                Delivery::Done => {
                    trace(&r.dispatch_id, None, "delivered", Some(&format!("op={}", r.op)));
                    self.db().hub_dispatch_report_done(&r.id)
                }
                Delivery::Rejected(e) => {
                    // 兼容旧版 Hub（尚未支持 status="need_agent"）：降级改用 status="failed" 送达同一条绑定提示，不丢弃卡片更新
                    if r.op == "result" && r.payload.get("status").and_then(Value::as_str) == Some("need_agent") {
                        let mut fallback = r.payload.clone();
                        fallback["status"] = json!("failed");
                        let _ = self.hub.deliver_report(&url, &token, &path, &fallback).await;
                    } else {
                        warn("dispatch", &format!("团队中心拒绝派活回报 dispatch={} op={}：{e}", r.dispatch_id, r.op));
                    }
                    self.db().hub_dispatch_report_done(&r.id)
                }
                Delivery::RetryDispatch(e) => {
                    trace_retry(&e);
                    blocked.insert(r.dispatch_id);
                    self.db().hub_dispatch_report_failed(&r.id, &e)
                }
                Delivery::RetrySpace(e) => {
                    trace_retry(&e);
                    blocked.insert(r.space_id);
                    self.db().hub_dispatch_report_failed(&r.id, &e)
                }
            };
            if let Err(e) = saved {
                warn("dispatch", &format!("更新派活回报队列失败：{e}"));
            }
        }
    }

    /// 启动对账：恢复派活关联，并把上次退出时没来得及上报的状态补进队列。
    pub(super) fn restore(self: &Arc<Self>) {
        let links = self.db().hub_dispatch_links().unwrap_or_default();
        for l in links {
            if l.phase == "claiming" {
                // 没收到领取结果：移除占位，Hub 会把同设备已领取的派活重新给出
                self.drop_link(&l.dispatch_id);
                continue;
            }
            let fail = |why: &str| json!({"status":"failed","task_id":l.task_id,"project_name":l.project_name,"summary":why});
            const NOT_STARTED: &str = "DevPulse 在启动任务时退出，任务没有开始执行，请重新派发。";
            let Some(tid) = l.task_id.clone() else {
                self.report(&l.space_id, &l.dispatch_id, "result", fail(NOT_STARTED), true);
                continue;
            };
            let detail = match self.db().task_detail(&tid) {
                Ok(d) => d,
                Err(devpulse_core::StoreError::NotFound(_)) => {
                    let body = json!({"status":"cancelled","task_id":tid,"project_name":l.project_name,"summary":"本机任务已删除。"});
                    self.report(&l.space_id, &l.dispatch_id, "result", body, true);
                    continue;
                }
                Err(e) => {
                    warn("dispatch", &format!("派活对账失败 task={tid}: {e}"));
                    continue;
                }
            };
            let entry = ActiveHubDispatch {
                inflight_key: format!("{}:{}", l.space_id, l.dispatch_id),
                dispatch_id: l.dispatch_id.clone(),
                space_id: l.space_id.clone(),
                project_name: l.project_name.clone(),
                latest_reply: String::new(),
                read_only: l.read_only,
                on_hold: true,
            };
            if l.phase == "awaiting" {
                self.awaiting_confirm.lock().unwrap_or_else(|e| e.into_inner()).insert(tid, entry.into());
                continue;
            }
            // 续接旧任务时，早于本次派活的回合不能当作它的结果
            let Some(turn) = detail.turns.iter().filter(|t| t.created_at >= l.created_at).max_by_key(|t| (t.created_at, t.ordinal)) else {
                self.report(&l.space_id, &l.dispatch_id, "result", fail(NOT_STARTED), true);
                continue;
            };
            let summary = turn_summary(Some(&detail), turn, "");
            let status = match turn.status {
                TurnStatus::Completed | TurnStatus::Failed | TurnStatus::Interrupted => hub_result_status(turn, l.read_only, &summary),
                _ => "suspended",
            };
            let body = result_body(status, &tid, Some(&detail), l.project_name.as_deref(), &summary);
            match status {
                "paused" | "suspended" => {
                    if l.phase != "paused" {
                        self.report(&l.space_id, &l.dispatch_id, "result", body, false);
                        self.save_link(&HubDispatchLink { phase: "paused".into(), ..l.clone() });
                    }
                    self.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).insert(entry.inflight_key.clone());
                    self.active.lock().unwrap_or_else(|e| e.into_inner()).insert(tid, entry);
                }
                "analysis_ready" | "needs_info" => {
                    self.report(&l.space_id, &l.dispatch_id, "result", body, false);
                    self.save_link(&HubDispatchLink { phase: "awaiting".into(), ..l.clone() });
                    self.awaiting_confirm.lock().unwrap_or_else(|e| e.into_inner()).insert(tid, entry.into());
                }
                _ => self.report(&l.space_id, &l.dispatch_id, "result", body, true),
            }
        }
    }

    /// 向 Hub 报到本机持有的派活；中心已结束的派活不再跟踪。旧版 Hub 没有该接口时忽略。
    pub(super) async fn heartbeat(&self, space_id: &str, url: &str, token: &str, device_id: &str) {
        let ids: Vec<String> = {
            let s = self.db();
            s.hub_dispatch_links()
                .unwrap_or_default()
                .into_iter()
                .filter(|l| l.space_id == space_id && l.phase != "claiming")
                .map(|l| l.dispatch_id)
                .collect()
        };
        if ids.is_empty() {
            return;
        }
        let body = json!({"device":device_id,"dispatch_ids":ids});
        let Ok(resp) = self.hub.request(url, token, "POST", "/api/feishu/dispatches/heartbeat", Some(body)).await else {
            return;
        };
        for did in resp["closed"].as_array().into_iter().flatten().filter_map(|c| c["id"].as_str()) {
            trace(did, None, "closed_by_hub", None);
            self.drop_link(did);
            self.active.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, a| a.dispatch_id != did);
            self.awaiting_confirm.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, a| a.dispatch_id != did);
            self.inflight_dispatches.lock().unwrap_or_else(|e| e.into_inner()).remove(&format!("{space_id}:{did}"));
        }
    }
}

/// B2 回归：断网时结果落盘；重启后补发，崩溃的回合上报为中断并保留关联；领取响应丢失可重新领取。
#[tokio::test]
async fn results_survive_outage_and_restart_and_lost_claim_is_reclaimed() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = std::env::temp_dir().join(devpulse_core::ids::new_id());
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("devpulse.db");
    let online = Arc::new(AtomicBool::new(false));
    let drop_claim = Arc::new(AtomicBool::new(true));
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (up, lose, log) = (online.clone(), drop_claim.clone(), seen.clone());
    let srv = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let (line, body) = loop {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw).to_string();
                let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                let line = head.lines().next().unwrap().to_string();
                if line.starts_with("GET") {
                    break (line, Value::Null);
                }
                if let Ok(v) = serde_json::from_str::<Value>(body) {
                    break (line, v);
                }
            };
            let mut code = "200 OK";
            let mut out = "{}".to_string();
            if line.starts_with("GET /api/health") {
                out = HEALTH.to_string();
            } else if !up.load(Ordering::SeqCst) {
                code = "503 Service Unavailable";
            } else if line.contains("/pending?device=dev-1") {
                out = json!({"dispatches":[{"id":"d-new","prompt":"看下日志","project_id":"missing"}]}).to_string();
            } else if line.contains("/claim") {
                log.lock().unwrap().push("claim".into());
                if lose.swap(false, Ordering::SeqCst) {
                    continue; // 领取已生效，但响应没有送达
                }
            } else if line.contains("/result") {
                let did = line.split('/').nth(4).unwrap();
                log.lock().unwrap().push(format!("{did}:{}", body["status"].as_str().unwrap()));
            }
            let resp = format!("HTTP/1.1 {code}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}", out.len());
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let hub = HubClient::new(Arc::new(SecretVault::new(&dir)));
    let mut store = Store::open(&db).unwrap();
    let sid = store.upsert_team_space(&url, Some("t"), "team").unwrap().id;
    hub.set_session(&mut store, &sid, Some(&url), Some("tok"), None).unwrap();
    let mut mk = |did: &str| {
        let d = store.create_task(&NewTask { title: Some(did.into()), scratch: true, ..Default::default() }).unwrap();
        store
            .hub_dispatch_link_put(&HubDispatchLink {
                dispatch_id: did.into(),
                space_id: sid.clone(),
                task_id: Some(d.task.id.clone()),
                project_name: None,
                phase: "active".into(),
                read_only: false,
                created_at: 1,
            })
            .unwrap();
        let turn = store.start_turn(&d.sessions[0].id, devpulse_core::model::TurnIntent::Start, "修").unwrap();
        (d.task.id, turn)
    };
    let (done_task, mut done_turn) = mk("d-done");
    let (crash_task, mut crash_turn) = mk("d-crash");
    let engine = Engine::new(Arc::new(Mutex::new(store)), dir.clone(), Arc::new(|_| {}));
    let bridge = HubDispatchBridge::new(engine.clone(), hub.clone());

    // 断网期间任务完成：结果必须留在本机
    done_turn = engine.store().lock().unwrap().finish_turn(&done_turn.id, TurnStatus::Completed, None).unwrap();
    bridge.on_engine_event(&EngineEvent::TurnUpdated { task_id: done_task, turn: done_turn });
    // 先让后台补发跑完，避免“重启”后旧实例还在发送
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    bridge.flush_reports().await;
    assert!(seen.lock().unwrap().is_empty());
    assert!(engine.store().lock().unwrap().hub_dispatch_reports().unwrap().iter().any(|r| r.dispatch_id == "d-done"));

    // 重启：重新打开数据库会把未结束的回合收敛为崩溃
    let store = Store::open(&db).unwrap();
    let engine = Engine::new(Arc::new(Mutex::new(store)), dir.clone(), Arc::new(|_| {}));
    let bridge = HubDispatchBridge::new(engine.clone(), hub.clone());
    online.store(true, Ordering::SeqCst);
    bridge.flush_reports().await;
    let sent = seen.lock().unwrap().clone();
    assert!(sent.contains(&"d-done:completed".to_string()), "{sent:?}");
    assert!(sent.contains(&"d-crash:suspended".to_string()), "{sent:?}");
    assert!(engine.store().lock().unwrap().hub_dispatch_reports().unwrap().is_empty());

    // 用户继续崩溃的任务后，结果仍回写到原派活
    crash_turn.status = TurnStatus::Completed;
    bridge.on_engine_event(&EngineEvent::TurnUpdated { task_id: crash_task, turn: crash_turn });
    bridge.flush_reports().await;
    assert!(seen.lock().unwrap().contains(&"d-crash:completed".to_string()));
    assert!(engine.store().lock().unwrap().hub_dispatch_links().unwrap().is_empty());

    // 领取响应丢失：第一次放弃占位，第二次重新领取并回报
    seen.lock().unwrap().clear();
    bridge.poll_space(&sid, &url, "tok", "dev-1").await;
    assert!(!engine.store().lock().unwrap().hub_dispatch_known("d-new").unwrap());
    bridge.poll_space(&sid, &url, "tok", "dev-1").await;
    bridge.flush_reports().await;
    assert_eq!(*seen.lock().unwrap(), ["claim", "claim", "d-new:failed"]);

    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn result_body_and_sanitize_payload_redact_secrets() {
    let raw = "定位完成，配置文件存在泄漏：\nDATABASE_URL=postgres://admin:s3cr3tPass@db.internal:5432/app\napi_key=sk-ant-1234567890abcdefghijklmnop\n-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC\n-----END PRIVATE KEY-----\n其余正常分析说明保留。";
    let body = result_body("analysis_ready", "t-1", None, Some("demo"), raw);
    let summary = body["summary"].as_str().unwrap();
    assert!(!summary.contains("s3cr3tPass"), "{summary}");
    assert!(!summary.contains("sk-ant-1234567890abcdefghijklmnop"), "{summary}");
    assert!(!summary.contains("MIIEvQIBADAN"), "{summary}");
    assert!(summary.contains("[REDACTED]"), "{summary}");
    assert!(summary.contains("[REDACTED:PEM_KEY]"), "{summary}");
    assert!(summary.contains("其余正常分析说明保留"), "{summary}");

    let mut approval = json!({
        "approval_id": "ap-1",
        "action_desc": "执行命令 curl -H 'Authorization: Bearer ghp_1234567890abcdefghij123456' https://api.example.com"
    });
    sanitize_payload(&mut approval);
    let desc = approval["action_desc"].as_str().unwrap();
    assert!(!desc.contains("ghp_1234567890abcdefghij123456"), "{desc}");
    assert!(desc.contains("[REDACTED]"), "{desc}");
}
