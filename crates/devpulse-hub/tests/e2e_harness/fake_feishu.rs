//! 假飞书开放平台服务器（HTTP Open API + 真实 Protobuf WebSocket 长连接 + 故障注入）。
//!
//! 特点：
//! - 绑定本地 `127.0.0.1:0` 临时端口，绝不访问外网，绝不使用真实凭据；
//! - 完整实现飞书 `pbbp2.Frame` Protobuf 长连接（Ping/Pong、入站事件推送、卡片回调同步 ACK 与原位刷新）；
//! - 维护有状态的群消息、交互卡片 JSON 2.0（自动解析按钮与回调 token）、表情回应与多维表记录；
//! - 支持运行时故障注入：断网/掐断 WS、应用鉴权失效（401/99991660）、多维表/IM 权限收回（99991672/230027）、受限单选拒绝（1254064）。

#![allow(dead_code)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use base64::Engine as _;
use devpulse_feishu::proto::{PbFrame, decode_frame, encode_frame};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message as WsMessage;

#[derive(Debug, Clone, Default)]
pub struct FaultConfig {
    /// 模拟全链路断网：拒绝 HTTP 请求与 WS 握手，并断开已有 WS。
    pub network_down: bool,
    /// 模拟飞书应用凭据失效 / 被吊销（触发 Hub WS 进入 Unauthorized 并停止无限重试）。
    pub auth_unauthorized: bool,
    /// 模拟飞书多维表权限收回错误码（如 99991672 / 230027）。
    pub bitable_perm_code: Option<i64>,
    /// 模拟飞书 IM 发消息/改卡权限收回错误码（如 230027）。
    pub im_perm_code: Option<i64>,
    /// 模拟多维表建记录首次携带「状态」单选字段返回 1254064，验证 Hub 自动降级重试。
    pub reject_single_select_once: bool,
    /// 记录是否已触发过一次 1254064。
    pub single_select_rejected: bool,
    /// 人员列写入返回成功，但单元格实际落成此 open_id（验证回写后的回读核对）
    pub person_write_lands_as: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StoredButton {
    pub label: String,
    pub token: String,
    pub place_id: String,
    pub dm: bool,
}

#[derive(Debug, Clone)]
pub struct StoredCard {
    pub message_id: String,
    pub parent_id: Option<String>,
    pub chat_id: String,
    pub raw_json: Value,
    pub template: String,
    pub title: String,
    pub markdown: String,
    pub buttons: Vec<StoredButton>,
    pub revisions: usize,
}

#[derive(Debug, Clone)]
pub struct BitableRecord {
    pub record_id: String,
    pub app_token: String,
    pub table_id: String,
    pub fields: serde_json::Map<String, Value>,
}

struct WsOutbound {
    frame: PbFrame,
    ack_tx: oneshot::Sender<Result<PbFrame, String>>,
}

struct ActiveWsSession {
    id: u64,
    tx: mpsc::UnboundedSender<WsOutbound>,
    close_tx: oneshot::Sender<()>,
}

pub struct FakeFeishuState {
    pub bot_open_id: String,
    pub bot_name: String,
    pub app_id: String,
    pub app_secret: String,
    pub ws_url: String,
    pub faults: Mutex<FaultConfig>,
    pub chats: Mutex<HashMap<String, String>>,
    pub chat_members: Mutex<HashMap<String, Vec<(String, String)>>>,
    pub users: Mutex<HashMap<String, String>>,
    pub reactions: Mutex<Vec<(String, String)>>,
    pub cards: Mutex<HashMap<String, StoredCard>>,
    pub card_order: Mutex<Vec<String>>,
    pub bitable_fields: Mutex<HashMap<(String, String), Vec<Value>>>,
    pub bitable_records: Mutex<Vec<BitableRecord>>,
    /// 云文档评论：file_token -> 评论列表（飞书原始 JSON 结构，含 reply_list 与 is_solved）。
    pub drive_comments: Mutex<HashMap<String, Vec<Value>>>,
    pub bitable_create_calls: AtomicUsize,
    pub bitable_update_calls: AtomicUsize,
    pub ws_connect_count: AtomicUsize,
    ws_session_seq: AtomicU64,
    ws_frame_seq: AtomicU64,
    record_seq: AtomicUsize,
    msg_seq: AtomicUsize,
    active_ws: Mutex<Option<ActiveWsSession>>,
    ws_connected_tx: watch::Sender<usize>,
    ws_connected_rx: watch::Receiver<usize>,
}

impl FakeFeishuState {
    fn default_bitable_fields() -> Vec<Value> {
        vec![
            json!({"field_id": "fld_title", "field_name": "标题", "type": 1}),
            json!({"field_id": "fld_desc", "field_name": "描述", "type": 1}),
            json!({
                "field_id": "fld_status",
                "field_name": "状态",
                "type": 3,
                "property": {
                    "options": [
                        {"id": "opt_1", "name": "待认领"},
                        {"id": "opt_2", "name": "进行中"},
                        {"id": "opt_3", "name": "待验收"},
                        {"id": "opt_4", "name": "已完成"},
                        {"id": "opt_5", "name": "已取消"}
                    ]
                }
            }),
            json!({"field_id": "fld_assignee", "field_name": "负责人", "type": 11}),
            json!({"field_id": "fld_reporter", "field_name": "提出人", "type": 1}),
            json!({"field_id": "fld_note", "field_name": "处理说明", "type": 1}),
        ]
    }
}

pub struct FakeFeishuServer {
    pub base_url: String,
    pub ws_addr: SocketAddr,
    pub state: Arc<FakeFeishuState>,
    http_task: tokio::task::JoinHandle<()>,
    ws_task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeFeishuServer {
    fn drop(&mut self) {
        self.drop_ws_connections();
        self.http_task.abort();
        self.ws_task.abort();
    }
}

impl FakeFeishuServer {
    pub async fn start() -> Self {
        let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake feishu ws");
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_url = format!("ws://{ws_addr}/ws?service_id=1001");

        let (ws_connected_tx, ws_connected_rx) = watch::channel(0usize);
        let state = Arc::new(FakeFeishuState {
            bot_open_id: "ou_fake_bot_devpulse".into(),
            bot_name: "DevPulse沙箱助手".into(),
            app_id: "cli_fake_e2e_app".into(),
            app_secret: "sec_fake_e2e_secret".into(),
            ws_url,
            faults: Mutex::new(FaultConfig::default()),
            chats: Mutex::new(HashMap::new()),
            chat_members: Mutex::new(HashMap::new()),
            users: Mutex::new(HashMap::new()),
            reactions: Mutex::new(Vec::new()),
            cards: Mutex::new(HashMap::new()),
            card_order: Mutex::new(Vec::new()),
            bitable_fields: Mutex::new(HashMap::new()),
            bitable_records: Mutex::new(Vec::new()),
            drive_comments: Mutex::new(HashMap::new()),
            bitable_create_calls: AtomicUsize::new(0),
            bitable_update_calls: AtomicUsize::new(0),
            ws_connect_count: AtomicUsize::new(0),
            ws_session_seq: AtomicU64::new(0),
            ws_frame_seq: AtomicU64::new(0),
            record_seq: AtomicUsize::new(0),
            msg_seq: AtomicUsize::new(0),
            active_ws: Mutex::new(None),
            ws_connected_tx,
            ws_connected_rx,
        });

        let ws_state = state.clone();
        let ws_task = tokio::spawn(async move {
            run_fake_ws_listener(ws_listener, ws_state).await;
        });

        let http_app = build_http_router(state.clone());
        let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake feishu http");
        let http_addr = http_listener.local_addr().unwrap();
        let http_task = tokio::spawn(async move {
            let _ = axum::serve(http_listener, http_app).await;
        });

        Self {
            base_url: format!("http://{http_addr}"),
            ws_addr,
            state,
            http_task,
            ws_task,
        }
    }

    pub fn register_chat(&self, chat_id: &str, name: &str, members: &[(&str, &str)]) {
        self.state
            .chats
            .lock()
            .unwrap()
            .insert(chat_id.to_string(), name.to_string());
        let list: Vec<(String, String)> = members
            .iter()
            .map(|(oid, uname)| ((*oid).to_string(), (*uname).to_string()))
            .collect();
        for (oid, uname) in &list {
            self.state
                .users
                .lock()
                .unwrap()
                .insert(oid.clone(), uname.clone());
        }
        self.state
            .chat_members
            .lock()
            .unwrap()
            .insert(chat_id.to_string(), list);
    }

    pub fn register_user(&self, open_id: &str, name: &str) {
        self.state
            .users
            .lock()
            .unwrap()
            .insert(open_id.to_string(), name.to_string());
    }

    pub fn register_bitable(&self, app_token: &str, table_id: &str) {
        self.state.bitable_fields.lock().unwrap().insert(
            (app_token.to_string(), table_id.to_string()),
            FakeFeishuState::default_bitable_fields(),
        );
    }

    pub fn register_bitable_with_fields(&self, app_token: &str, table_id: &str, fields: Vec<Value>) {
        self.state
            .bitable_fields
            .lock()
            .unwrap()
            .insert((app_token.to_string(), table_id.to_string()), fields);
    }

    /// 在云文档里新增一条独立评论；`mention` 为被 @ 的人。
    pub fn add_drive_comment(&self, file: &str, comment_id: &str, author: &str, text: &str, mention: Option<&str>) {
        let mut elements = vec![json!({"type": "text_run", "text_run": {"text": text}})];
        if let Some(oid) = mention {
            elements.push(json!({"type": "person", "person": {"user_id": oid}}));
        }
        self.state
            .drive_comments
            .lock()
            .unwrap()
            .entry(file.to_string())
            .or_default()
            .push(json!({
                "comment_id": comment_id,
                "user_id": author,
                "is_solved": false,
                "is_whole": true,
                "reply_list": {"replies": [{
                    "reply_id": format!("{comment_id}_r0"),
                    "user_id": author,
                    "create_time": 1,
                    "content": {"elements": elements}
                }]}
            }));
    }

    /// 返回某文档全部评论的（评论 ID、是否已解决、各条回复文本）。
    pub fn drive_threads(&self, file: &str) -> Vec<(String, bool, Vec<String>)> {
        let all = self.state.drive_comments.lock().unwrap();
        all.get(file)
            .into_iter()
            .flatten()
            .map(|c| {
                let texts = c["reply_list"]["replies"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|r| {
                        r["content"]["elements"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|e| e.pointer("/text_run/text").and_then(Value::as_str))
                            .collect()
                    })
                    .collect();
                (c["comment_id"].as_str().unwrap().to_string(), c["is_solved"] == true, texts)
            })
            .collect()
    }

    pub fn set_faults<F: FnOnce(&mut FaultConfig)>(&self, f: F) {
        let mut g = self.state.faults.lock().unwrap();
        f(&mut g);
        let drop_now = g.network_down || g.auth_unauthorized;
        drop(g);
        if drop_now {
            self.drop_ws_connections();
        }
    }

    pub fn cut_network(&self) {
        self.set_faults(|f| f.network_down = true);
    }

    pub fn restore_network(&self) {
        self.set_faults(|f| f.network_down = false);
    }

    pub fn drop_ws_connections(&self) {
        if let Some(sess) = self.state.active_ws.lock().unwrap().take() {
            let _ = sess.close_tx.send(());
        }
    }

    pub fn ws_connect_count(&self) -> usize {
        self.state.ws_connect_count.load(Ordering::SeqCst)
    }

    pub async fn wait_ws_connected(&self, min_count: usize, timeout: Duration) {
        let mut rx = self.state.ws_connected_rx.clone();
        tokio::time::timeout(timeout, async {
            loop {
                if *rx.borrow() >= min_count && self.state.active_ws.lock().unwrap().is_some() {
                    return;
                }
                if rx.changed().await.is_err() {
                    return;
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "等待沙箱 Hub 建立第 {min_count} 次假飞书长连接超时（当前计数={}）",
                self.ws_connect_count()
            )
        });
    }

    /// 推送原始事件帧到当前在线的沙箱 Hub 并等待其返回 Protobuf ACK 帧。
    pub async fn push_ws_frame(&self, frame_type: &str, payload: Value) -> Result<Value, String> {
        let seq = self.state.ws_frame_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let frame = PbFrame {
            seq,
            log_id: seq,
            service: 1001,
            method: 1,
            headers: vec![("type".into(), frame_type.into())],
            payload: serde_json::to_vec(&payload).map_err(|e| e.to_string())?,
            ..Default::default()
        };
        let tx = {
            let g = self.state.active_ws.lock().unwrap();
            g.as_ref()
                .map(|s| s.tx.clone())
                .ok_or_else(|| "当前无活跃假飞书 WebSocket 会话".to_string())?
        };
        let (ack_tx, ack_rx) = oneshot::channel();
        tx.send(WsOutbound { frame, ack_tx })
            .map_err(|_| "向假飞书 WS 会话发送事件失败".to_string())?;
        let ack_frame = tokio::time::timeout(Duration::from_secs(10), ack_rx)
            .await
            .map_err(|_| "等待 Hub 长连接 ACK 超时".to_string())?
            .map_err(|_| "假飞书 WS 会话在 ACK 前断开".to_string())??;
        let ack_json: Value = serde_json::from_slice(&ack_frame.payload)
            .map_err(|e| format!("解码 Hub ACK JSON 失败：{e}"))?;
        Ok(ack_json)
    }

    /// 模拟用户在飞书群内发消息（可 `@机器人`、可额外 `@成员`、可引用回复 `parent_id`）。
    pub async fn send_group_message(
        &self,
        event_id: &str,
        message_id: &str,
        chat_id: &str,
        sender_open_id: &str,
        text_with_bot: &str,
        extra_mentions: &[(&str, &str)],
        parent_id: Option<&str>,
    ) -> Result<Value, String> {
        let mut mentions = vec![json!({
            "key": "@_user_1",
            "id": { "open_id": self.state.bot_open_id },
            "name": self.state.bot_name,
        })];
        let mut text = format!("@_user_1 {text_with_bot}");
        for (idx, (oid, name)) in extra_mentions.iter().enumerate() {
            let key = format!("@_user_{}", idx + 2);
            mentions.push(json!({
                "key": key,
                "id": { "open_id": oid },
                "name": name,
            }));
            text = format!("{key} {text}");
        }
        let mut msg = json!({
            "message_id": message_id,
            "chat_id": chat_id,
            "chat_type": "group",
            "message_type": "text",
            "content": serde_json::to_string(&json!({ "text": text })).unwrap(),
            "mentions": mentions,
            "create_time": devpulse_feishu::now_ms().to_string(),
        });
        if let Some(pid) = parent_id {
            msg["parent_id"] = json!(pid);
        }
        let payload = json!({
            "header": {
                "event_id": event_id,
                "event_type": "im.message.receive_v1"
            },
            "event": {
                "sender": {
                    "sender_id": { "open_id": sender_open_id },
                    "sender_type": "user"
                },
                "message": msg
            }
        });
        self.push_ws_frame("event", payload).await
    }

    /// 模拟用户在飞书单聊发送消息（如发送 `绑定 <6位码>` 完成身份配对）。
    pub async fn send_dm_message(
        &self,
        event_id: &str,
        message_id: &str,
        sender_open_id: &str,
        text: &str,
    ) -> Result<Value, String> {
        let payload = json!({
            "header": {
                "event_id": event_id,
                "event_type": "im.message.receive_v1"
            },
            "event": {
                "sender": {
                    "sender_id": { "open_id": sender_open_id },
                    "sender_type": "user"
                },
                "message": {
                    "message_id": message_id,
                    "chat_id": format!("oc_dm_{sender_open_id}"),
                    "chat_type": "p2p",
                    "message_type": "text",
                    "content": serde_json::to_string(&json!({ "text": text })).unwrap(),
                    "create_time": devpulse_feishu::now_ms().to_string(),
                }
            }
        });
        self.push_ws_frame("event", payload).await
    }

    /// 按卡片按钮文案查找并点击按钮，完整走 `card.action.trigger` 真实 WS 帧 + 同步原位改卡！
    pub async fn click_card_button(
        &self,
        card_message_id: &str,
        label_contains: &str,
        operator_open_id: &str,
    ) -> Result<Value, String> {
        let btn = self
            .find_button(card_message_id, label_contains)
            .ok_or_else(|| {
                let avail: Vec<String> = self
                    .card(card_message_id)
                    .map(|c| c.buttons.iter().map(|b| b.label.clone()).collect())
                    .unwrap_or_default();
                format!(
                    "卡片 {card_message_id} 上未找到包含 `{label_contains}` 的按钮（现有按钮={avail:?}）"
                )
            })?;
        self.click_card_token(
            card_message_id,
            &btn.place_id,
            btn.dm,
            &btn.token,
            operator_open_id,
        )
        .await
    }

    /// 按指定按钮 token 点击卡片按钮（用于双人并发抢单 / 取消竞态场景）。
    pub async fn click_card_token(
        &self,
        card_message_id: &str,
        chat_id: &str,
        dm: bool,
        token: &str,
        operator_open_id: &str,
    ) -> Result<Value, String> {
        let seq = self.state.ws_frame_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let payload = json!({
            "header": {
                "event_id": format!("ev_card_{seq}"),
                "event_type": "card.action.trigger"
            },
            "event": {
                "operator": { "open_id": operator_open_id },
                "action": {
                    "value": { "t": token, "p": chat_id, "dm": dm }
                },
                "context": {
                    "open_message_id": card_message_id,
                    "open_chat_id": chat_id
                }
            }
        });
        let ack = self.push_ws_frame("card", payload).await?;
        let data_b64 = ack
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("卡片回调 ACK 缺少 data：{ack}"))?;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(data_b64)
            .map_err(|e| format!("base64 解码卡片回调响应失败：{e}"))?;
        let callback_json: Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("解析卡片回调响应 JSON 失败：{e}"))?;

        // 模拟真实飞书客户端：若回调返回 card.data，则立即原位更新卡片内容与按钮集
        if let Some(card_data) = callback_json.pointer("/card/data") {
            let mut cards = self.state.cards.lock().unwrap();
            if let Some(existing) = cards.get_mut(card_message_id) {
                apply_card_json(existing, card_data.clone());
            }
        }
        Ok(callback_json)
    }

    pub fn find_button(&self, card_message_id: &str, label_contains: &str) -> Option<StoredButton> {
        let cards = self.state.cards.lock().unwrap();
        let card = cards.get(card_message_id)?;
        card.buttons
            .iter()
            .find(|b| b.label.contains(label_contains))
            .cloned()
    }

    pub fn card(&self, card_message_id: &str) -> Option<StoredCard> {
        self.state.cards.lock().unwrap().get(card_message_id).cloned()
    }

    pub fn cards_replying_to(&self, parent_message_id: &str) -> Vec<StoredCard> {
        let cards = self.state.cards.lock().unwrap();
        let order = self.state.card_order.lock().unwrap();
        order
            .iter()
            .filter_map(|id| cards.get(id))
            .filter(|c| c.parent_id.as_deref() == Some(parent_message_id))
            .cloned()
            .collect()
    }

    pub fn latest_card_for_parent(&self, parent_message_id: &str) -> Option<StoredCard> {
        self.cards_replying_to(parent_message_id).into_iter().last()
    }

    pub fn all_cards(&self) -> Vec<StoredCard> {
        let cards = self.state.cards.lock().unwrap();
        let order = self.state.card_order.lock().unwrap();
        order
            .iter()
            .filter_map(|id| cards.get(id).cloned())
            .collect()
    }

    pub fn reactions_for(&self, message_id: &str) -> Vec<String> {
        self.state
            .reactions
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == message_id)
            .map(|(_, emoji)| emoji.clone())
            .collect()
    }

    pub fn bitable_records(&self) -> Vec<BitableRecord> {
        self.state.bitable_records.lock().unwrap().clone()
    }

    pub fn bitable_record(&self, record_id: &str) -> Option<BitableRecord> {
        self.state
            .bitable_records
            .lock()
            .unwrap()
            .iter()
            .find(|r| r.record_id == record_id)
            .cloned()
    }

    pub fn bitable_create_calls(&self) -> usize {
        self.state.bitable_create_calls.load(Ordering::SeqCst)
    }

    pub fn bitable_update_calls(&self) -> usize {
        self.state.bitable_update_calls.load(Ordering::SeqCst)
    }
}

async fn run_fake_ws_listener(listener: tokio::net::TcpListener, state: Arc<FakeFeishuState>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            break;
        };
        if state.faults.lock().unwrap().network_down {
            drop(stream);
            continue;
        }
        let st = state.clone();
        tokio::spawn(async move {
            let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
                return;
            };
            let (mut sink, mut stream) = ws.split();
            let (tx, mut rx) = mpsc::unbounded_channel::<WsOutbound>();
            let (close_tx, mut close_rx) = oneshot::channel::<()>();
            let sess_id = st.ws_session_seq.fetch_add(1, Ordering::SeqCst) + 1;
            {
                let mut g = st.active_ws.lock().unwrap();
                if let Some(prev) = g.take() {
                    let _ = prev.close_tx.send(());
                }
                *g = Some(ActiveWsSession {
                    id: sess_id,
                    tx,
                    close_tx,
                });
            }
            let mut pending_acks: HashMap<u64, oneshot::Sender<Result<PbFrame, String>>> =
                HashMap::new();
            let mut handshake_announced = false;

            loop {
                tokio::select! {
                    _ = &mut close_rx => {
                        let _ = sink.close().await;
                        break;
                    }
                    maybe_out = rx.recv() => {
                        let Some(out) = maybe_out else {
                            break;
                        };
                        let seq = out.frame.seq;
                        pending_acks.insert(seq, out.ack_tx);
                        if sink.send(WsMessage::Binary(encode_frame(&out.frame).into())).await.is_err() {
                            if let Some(ack) = pending_acks.remove(&seq) {
                                let _ = ack.send(Err("发送帧失败，WS 已断开".into()));
                            }
                            break;
                        }
                    }
                    maybe_in = stream.next() => {
                        let Some(Ok(msg)) = maybe_in else {
                            break;
                        };
                        match msg {
                            WsMessage::Binary(raw) => {
                                let Ok(frame) = decode_frame(&raw) else { continue; };
                                if frame.method == 0 && frame.header("type") == Some("ping") {
                                    let pong = PbFrame {
                                        seq: frame.seq,
                                        log_id: frame.log_id,
                                        service: frame.service,
                                        method: 0,
                                        headers: vec![("type".into(), "pong".into())],
                                        payload: br#"{"PingInterval":30,"ReconnectInterval":1,"ReconnectNonce":0}"#.to_vec(),
                                        ..Default::default()
                                    };
                                    if sink.send(WsMessage::Binary(encode_frame(&pong).into())).await.is_err() {
                                        break;
                                    }
                                    if !handshake_announced {
                                        handshake_announced = true;
                                        let count = st.ws_connect_count.fetch_add(1, Ordering::SeqCst) + 1;
                                        let _ = st.ws_connected_tx.send(count);
                                    }
                                } else if frame.method == 1 {
                                    if let Some(ack_tx) = pending_acks.remove(&frame.seq) {
                                        let _ = ack_tx.send(Ok(frame));
                                    }
                                }
                            }
                            WsMessage::Ping(p) => {
                                let _ = sink.send(WsMessage::Pong(p)).await;
                            }
                            WsMessage::Close(_) => break,
                            _ => {}
                        }
                    }
                }
            }

            for (_, tx) in pending_acks {
                let _ = tx.send(Err("假飞书 WS 连接已关闭".into()));
            }
            let mut g = st.active_ws.lock().unwrap();
            if g.as_ref().is_some_and(|s| s.id == sess_id) {
                *g = None;
            }
        });
    }
}

fn check_network_or_auth(st: &FakeFeishuState) -> Option<Response> {
    let f = st.faults.lock().unwrap();
    if f.network_down {
        return Some((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"code": 503, "msg": "simulated network outage"})),
        )
            .into_response());
    }
    if f.auth_unauthorized {
        return Some((
            StatusCode::UNAUTHORIZED,
            Json(json!({"code": 99991660, "msg": "simulated app credential revoked"})),
        )
            .into_response());
    }
    None
}

fn build_http_router(state: Arc<FakeFeishuState>) -> Router {
    Router::new()
        .route(
            "/open-apis/auth/v3/tenant_access_token/internal",
            post(|State(st): State<Arc<FakeFeishuState>>| async move {
                if let Some(err) = check_network_or_auth(&st) {
                    return err;
                }
                Json(json!({
                    "code": 0,
                    "tenant_access_token": "t-fake-e2e-token",
                    "expire": 7200
                }))
                .into_response()
            }),
        )
        .route(
            "/open-apis/bot/v3/info",
            get(|State(st): State<Arc<FakeFeishuState>>| async move {
                if let Some(err) = check_network_or_auth(&st) {
                    return err;
                }
                Json(json!({
                    "code": 0,
                    "bot": {
                        "open_id": st.bot_open_id,
                        "app_name": st.bot_name
                    }
                }))
                .into_response()
            }),
        )
        .route(
            "/callback/ws/endpoint",
            post(|State(st): State<Arc<FakeFeishuState>>| async move {
                if let Some(err) = check_network_or_auth(&st) {
                    return err;
                }
                Json(json!({
                    "code": 0,
                    "data": {
                        "URL": st.ws_url,
                        "ClientConfig": {
                            "PingInterval": 30,
                            "ReconnectInterval": 1,
                            "ReconnectNonce": 0
                        }
                    }
                }))
                .into_response()
            }),
        )
        .route(
            "/open-apis/im/v1/chats/{chat_id}",
            get(|State(st): State<Arc<FakeFeishuState>>, Path(chat_id): Path<String>| async move {
                if let Some(err) = check_network_or_auth(&st) {
                    return err;
                }
                let name = st
                    .chats
                    .lock()
                    .unwrap()
                    .get(&chat_id)
                    .cloned()
                    .unwrap_or_else(|| "沙箱群聊".into());
                Json(json!({"code": 0, "data": {"name": name}})).into_response()
            }),
        )
        .route(
            "/open-apis/im/v1/chats/{chat_id}/members",
            get(|State(st): State<Arc<FakeFeishuState>>, Path(chat_id): Path<String>| async move {
                if let Some(err) = check_network_or_auth(&st) {
                    return err;
                }
                let items: Vec<Value> = st
                    .chat_members
                    .lock()
                    .unwrap()
                    .get(&chat_id)
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(oid, name)| json!({"member_id": oid, "name": name}))
                    .collect();
                Json(json!({"code": 0, "data": {"items": items, "has_more": false}})).into_response()
            }),
        )
        .route(
            "/open-apis/contact/v3/users/{open_id}",
            get(|State(st): State<Arc<FakeFeishuState>>, Path(open_id): Path<String>| async move {
                if let Some(err) = check_network_or_auth(&st) {
                    return err;
                }
                let name = st
                    .users
                    .lock()
                    .unwrap()
                    .get(&open_id)
                    .cloned()
                    .unwrap_or_else(|| format!("用户_{open_id}"));
                Json(json!({"code": 0, "data": {"user": {"name": name}}})).into_response()
            }),
        )
        .route(
            "/open-apis/im/v1/messages/{mid}",
            get(|State(st): State<Arc<FakeFeishuState>>, Path(mid): Path<String>| async move {
                if let Some(err) = check_network_or_auth(&st) {
                    return err;
                }
                let is_bot_msg = st.cards.lock().unwrap().contains_key(&mid);
                let sender = if is_bot_msg {
                    json!({"sender_type": "app", "id": st.app_id})
                } else {
                    json!({"sender_type": "user", "id": "ou_unknown"})
                };
                Json(json!({"code": 0, "data": {"items": [{"message_id": mid, "sender": sender}]}}))
                    .into_response()
            })
            .patch(
                |State(st): State<Arc<FakeFeishuState>>,
                 Path(mid): Path<String>,
                 Json(body): Json<Value>| async move {
                    if let Some(err) = check_network_or_auth(&st) {
                        return err;
                    }
                    if let Some(code) = st.faults.lock().unwrap().im_perm_code {
                        return Json(json!({"code": code, "msg": "simulated im permission revoked"}))
                            .into_response();
                    }
                    let content_str = body["content"].as_str().unwrap_or("{}");
                    let card_val: Value =
                        serde_json::from_str(content_str).unwrap_or_else(|_| json!({}));
                    let mut cards = st.cards.lock().unwrap();
                    if let Some(existing) = cards.get_mut(&mid) {
                        apply_card_json(existing, card_val);
                    } else {
                        let mut stored = StoredCard {
                            message_id: mid.clone(),
                            parent_id: None,
                            chat_id: String::new(),
                            raw_json: Value::Null,
                            template: String::new(),
                            title: String::new(),
                            markdown: String::new(),
                            buttons: Vec::new(),
                            revisions: 0,
                        };
                        apply_card_json(&mut stored, card_val);
                        cards.insert(mid.clone(), stored);
                        st.card_order.lock().unwrap().push(mid);
                    }
                    Json(json!({"code": 0, "data": {}})).into_response()
                },
            ),
        )
        .route(
            "/open-apis/im/v1/messages/{mid}/reactions",
            post(
                |State(st): State<Arc<FakeFeishuState>>,
                 Path(mid): Path<String>,
                 Json(body): Json<Value>| async move {
                    if let Some(err) = check_network_or_auth(&st) {
                        return err;
                    }
                    if let Some(code) = st.faults.lock().unwrap().im_perm_code {
                        return Json(json!({"code": code, "msg": "simulated im permission revoked"}))
                            .into_response();
                    }
                    let emoji = body
                        .pointer("/reaction_type/emoji_type")
                        .and_then(Value::as_str)
                        .unwrap_or("GLANCE")
                        .to_string();
                    st.reactions.lock().unwrap().push((mid, emoji));
                    Json(json!({"code": 0, "data": {"reaction_id": "rx_fake"}})).into_response()
                },
            ),
        )
        .route(
            "/open-apis/im/v1/messages/{mid}/reply",
            post(
                |State(st): State<Arc<FakeFeishuState>>,
                 Path(parent_mid): Path<String>,
                 Json(body): Json<Value>| async move {
                    if let Some(err) = check_network_or_auth(&st) {
                        return err;
                    }
                    if let Some(code) = st.faults.lock().unwrap().im_perm_code {
                        return Json(json!({"code": code, "msg": "simulated im permission revoked"}))
                            .into_response();
                    }
                    let idx = st.msg_seq.fetch_add(1, Ordering::SeqCst) + 1;
                    let mid = format!("om_fake_card_{idx}");
                    let content_str = body["content"].as_str().unwrap_or("{}");
                    let card_val: Value =
                        serde_json::from_str(content_str).unwrap_or_else(|_| json!({}));
                    let mut stored = StoredCard {
                        message_id: mid.clone(),
                        parent_id: Some(parent_mid),
                        chat_id: String::new(),
                        raw_json: Value::Null,
                        template: String::new(),
                        title: String::new(),
                        markdown: String::new(),
                        buttons: Vec::new(),
                        revisions: 0,
                    };
                    apply_card_json(&mut stored, card_val);
                    st.cards.lock().unwrap().insert(mid.clone(), stored);
                    st.card_order.lock().unwrap().push(mid.clone());
                    Json(json!({"code": 0, "data": {"message_id": mid}})).into_response()
                },
            ),
        )
        .route(
            "/open-apis/im/v1/messages",
            post(
                |State(st): State<Arc<FakeFeishuState>>,
                 Query(_q): Query<HashMap<String, String>>,
                 Json(body): Json<Value>| async move {
                    if let Some(err) = check_network_or_auth(&st) {
                        return err;
                    }
                    if let Some(code) = st.faults.lock().unwrap().im_perm_code {
                        return Json(json!({"code": code, "msg": "simulated im permission revoked"}))
                            .into_response();
                    }
                    let idx = st.msg_seq.fetch_add(1, Ordering::SeqCst) + 1;
                    let mid = format!("om_fake_direct_{idx}");
                    let content_str = body["content"].as_str().unwrap_or("{}");
                    let card_val: Value =
                        serde_json::from_str(content_str).unwrap_or_else(|_| json!({}));
                    let chat_id = body["receive_id"].as_str().unwrap_or("").to_string();
                    let mut stored = StoredCard {
                        message_id: mid.clone(),
                        parent_id: None,
                        chat_id,
                        raw_json: Value::Null,
                        template: String::new(),
                        title: String::new(),
                        markdown: String::new(),
                        buttons: Vec::new(),
                        revisions: 0,
                    };
                    apply_card_json(&mut stored, card_val);
                    st.cards.lock().unwrap().insert(mid.clone(), stored);
                    st.card_order.lock().unwrap().push(mid.clone());
                    Json(json!({"code": 0, "data": {"message_id": mid}})).into_response()
                },
            ),
        )
        .route(
            "/open-apis/bitable/v1/apps/{app}/tables",
            get(|State(st): State<Arc<FakeFeishuState>>, Path(app): Path<String>| async move {
                if let Some(err) = check_network_or_auth(&st) {
                    return err;
                }
                let tables: Vec<Value> = st
                    .bitable_fields
                    .lock()
                    .unwrap()
                    .keys()
                    .filter(|(a, _)| a == &app)
                    .map(|(_, t)| json!({"table_id": t, "name": t}))
                    .collect();
                Json(json!({"code": 0, "data": {"items": tables, "has_more": false}}))
                    .into_response()
            }),
        )
        .route(
            "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields",
            get(
                |State(st): State<Arc<FakeFeishuState>>,
                 Path((app, tbl)): Path<(String, String)>| async move {
                    if let Some(err) = check_network_or_auth(&st) {
                        return err;
                    }
                    let items = st
                        .bitable_fields
                        .lock()
                        .unwrap()
                        .get(&(app, tbl))
                        .cloned()
                        .unwrap_or_else(FakeFeishuState::default_bitable_fields);
                    Json(json!({"code": 0, "data": {"items": items, "has_more": false}}))
                        .into_response()
                },
            ),
        )
        .route(
            "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/fields/{fid}",
            put(
                |State(st): State<Arc<FakeFeishuState>>,
                 Path((_app, _tbl, fid)): Path<(String, String, String)>,
                 Json(body): Json<Value>| async move {
                    if let Some(err) = check_network_or_auth(&st) {
                        return err;
                    }
                    if let Some(code) = st.faults.lock().unwrap().bitable_perm_code {
                        return Json(json!({"code": code, "msg": "simulated bitable permission revoked"}))
                            .into_response();
                    }
                    Json(json!({"code": 0, "data": {"field": {"field_id": fid, "body": body}}}))
                        .into_response()
                },
            ),
        )
        .route(
            "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records",
            get(
                |State(st): State<Arc<FakeFeishuState>>,
                 Path((app, tbl)): Path<(String, String)>| async move {
                    if let Some(err) = check_network_or_auth(&st) {
                        return err;
                    }
                    let items: Vec<Value> = st
                        .bitable_records
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|r| r.app_token == app && r.table_id == tbl)
                        .map(|r| json!({"record_id": r.record_id, "fields": r.fields}))
                        .collect();
                    Json(json!({"code": 0, "data": {"items": items, "has_more": false}}))
                        .into_response()
                },
            )
            .post(
                |State(st): State<Arc<FakeFeishuState>>,
                 Path((app, tbl)): Path<(String, String)>,
                 Json(body): Json<Value>| async move {
                    if let Some(err) = check_network_or_auth(&st) {
                        return err;
                    }
                    {
                        let mut f = st.faults.lock().unwrap();
                        if let Some(code) = f.bitable_perm_code {
                            return Json(json!({
                                "code": code,
                                "msg": "simulated bitable write permission revoked"
                            }))
                            .into_response();
                        }
                        if f.reject_single_select_once
                            && !f.single_select_rejected
                            && body["fields"].get("状态").is_some()
                        {
                            f.single_select_rejected = true;
                            return Json(json!({
                                "code": 1254064,
                                "msg": "simulated invalid single select option"
                            }))
                            .into_response();
                        }
                    }
                    st.bitable_create_calls.fetch_add(1, Ordering::SeqCst);
                    let idx = st.record_seq.fetch_add(1, Ordering::SeqCst) + 1;
                    let rid = format!("rec_fake_{idx}");
                    let mut fields = body["fields"].as_object().cloned().unwrap_or_default();
                    // 多维表默认状态若降级未写入，补默认待认领供展示，真实保留写入字段
                    fields
                        .entry("状态".to_string())
                        .or_insert_with(|| json!("待认领"));
                    st.bitable_records.lock().unwrap().push(BitableRecord {
                        record_id: rid.clone(),
                        app_token: app,
                        table_id: tbl,
                        fields: fields.clone(),
                    });
                    Json(json!({
                        "code": 0,
                        "data": {
                            "record": {
                                "record_id": rid,
                                "fields": fields
                            }
                        }
                    }))
                    .into_response()
                },
            ),
        )
        .route(
            "/open-apis/bitable/v1/apps/{app}/tables/{tbl}/records/{rid}",
            get(
                |State(st): State<Arc<FakeFeishuState>>,
                 Path((app, tbl, rid)): Path<(String, String, String)>| async move {
                    if let Some(err) = check_network_or_auth(&st) {
                        return err;
                    }
                    let rec = st
                        .bitable_records
                        .lock()
                        .unwrap()
                        .iter()
                        .find(|r| r.app_token == app && r.table_id == tbl && r.record_id == rid)
                        .cloned();
                    match rec {
                        Some(r) => Json(json!({
                            "code": 0,
                            "data": {"record": {"record_id": r.record_id, "fields": r.fields}}
                        }))
                        .into_response(),
                        None => (
                            StatusCode::NOT_FOUND,
                            Json(json!({"code": 1254043, "msg": "record not found"})),
                        )
                            .into_response(),
                    }
                },
            )
            .put(
                |State(st): State<Arc<FakeFeishuState>>,
                 Path((app, tbl, rid)): Path<(String, String, String)>,
                 Json(body): Json<Value>| async move {
                    if let Some(err) = check_network_or_auth(&st) {
                        return err;
                    }
                    if let Some(code) = st.faults.lock().unwrap().bitable_perm_code {
                        return Json(json!({
                            "code": code,
                            "msg": "simulated bitable update permission revoked"
                        }))
                        .into_response();
                    }
                    st.bitable_update_calls.fetch_add(1, Ordering::SeqCst);
                    let patch = body["fields"].as_object().cloned().unwrap_or_default();
                    let mut records = st.bitable_records.lock().unwrap();
                    let Some(rec) = records
                        .iter_mut()
                        .find(|r| r.app_token == app && r.table_id == tbl && r.record_id == rid)
                    else {
                        return (
                            StatusCode::NOT_FOUND,
                            Json(json!({"code": 1254043, "msg": "record not found"})),
                        )
                            .into_response();
                    };
                    for (k, v) in patch {
                        rec.fields.insert(k, v);
                    }
                    let echoed = rec.fields.clone();
                    if let Some(other) = st.faults.lock().unwrap().person_write_lands_as.clone() {
                        for v in rec.fields.values_mut() {
                            if v.as_array().is_some_and(|a| a.iter().any(|p| p.get("id").is_some())) {
                                *v = json!([{"id": other}]);
                            }
                        }
                    }
                    Json(json!({
                        "code": 0,
                        "data": {"record": {"record_id": rec.record_id, "fields": echoed}}
                    }))
                    .into_response()
                },
            ),
        )
        .route(
            "/open-apis/docx/v1/documents/{doc}/blocks",
            get(|| async { Json(json!({"code": 0, "data": {"items": [], "has_more": false}})) }),
        )
        .route(
            "/open-apis/drive/v1/files/{file}/comments",
            get(|State(st): State<Arc<FakeFeishuState>>, Path(file): Path<String>| async move {
                let items = st.drive_comments.lock().unwrap().get(&file).cloned().unwrap_or_default();
                Json(json!({"code": 0, "data": {"items": items, "has_more": false}}))
            })
            .post(
                |State(st): State<Arc<FakeFeishuState>>, Path(file): Path<String>, Json(body): Json<Value>| async move {
                    let mut all = st.drive_comments.lock().unwrap();
                    let list = all.entry(file).or_default();
                    let cid = format!("cmt_global_{}", list.len());
                    list.push(json!({
                        "comment_id": cid, "user_id": st.bot_open_id, "is_solved": false,
                        "reply_list": body["reply_list"]
                    }));
                    Json(json!({"code": 0, "data": {"comment_id": cid}}))
                },
            ),
        )
        .route(
            "/open-apis/drive/v1/files/{file}/comments/{cid}",
            patch(
                |State(st): State<Arc<FakeFeishuState>>,
                 Path((file, cid)): Path<(String, String)>,
                 Json(body): Json<Value>| async move {
                    with_comment(&st, &file, &cid, |c| {
                        c["is_solved"] = body["is_solved"].clone();
                        json!({})
                    })
                },
            ),
        )
        .route(
            "/open-apis/drive/v1/files/{file}/comments/{cid}/replies",
            get(
                |State(st): State<Arc<FakeFeishuState>>, Path((file, cid)): Path<(String, String)>| async move {
                    with_comment(&st, &file, &cid, |c| {
                        json!({"items": c["reply_list"]["replies"], "has_more": false})
                    })
                },
            )
            .post(
                |State(st): State<Arc<FakeFeishuState>>,
                 Path((file, cid)): Path<(String, String)>,
                 Json(body): Json<Value>| async move {
                    let bot = st.bot_open_id.clone();
                    let seq = st.msg_seq.fetch_add(1, Ordering::SeqCst) + 1;
                    with_comment(&st, &file, &cid, |c| {
                        let rid = format!("{cid}_bot{seq}");
                        c["reply_list"]["replies"].as_array_mut().unwrap().push(json!({
                            "reply_id": rid, "user_id": bot, "create_time": 1 + seq, "content": body["content"]
                        }));
                        json!({"reply_id": rid})
                    })
                },
            ),
        )
        .route(
            "/open-apis/drive/v1/files/{file}/comments/{cid}/replies/{rid}",
            delete(
                |State(st): State<Arc<FakeFeishuState>>,
                 Path((file, cid, rid)): Path<(String, String, String)>| async move {
                    with_comment(&st, &file, &cid, |c| {
                        c["reply_list"]["replies"].as_array_mut().unwrap().retain(|r| r["reply_id"] != rid.as_str());
                        json!({})
                    })
                },
            ),
        )
        .with_state(state)
}

fn with_comment(st: &FakeFeishuState, file: &str, cid: &str, f: impl FnOnce(&mut Value) -> Value) -> Json<Value> {
    let mut all = st.drive_comments.lock().unwrap();
    match all.get_mut(file).and_then(|l| l.iter_mut().find(|c| c["comment_id"] == cid)) {
        Some(c) => Json(json!({"code": 0, "data": f(c)})),
        None => Json(json!({"code": 1069307, "msg": "comment not found"})),
    }
}

fn apply_card_json(target: &mut StoredCard, card_val: Value) {
    target.template = card_val
        .pointer("/header/template")
        .and_then(Value::as_str)
        .unwrap_or("default")
        .to_string();
    target.title = card_val
        .pointer("/header/title/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let mut md_parts = Vec::new();
    let mut buttons = Vec::new();
    if let Some(elements) = card_val.pointer("/body/elements").and_then(Value::as_array) {
        for elem in elements {
            match elem.get("tag").and_then(Value::as_str) {
                Some("markdown") => {
                    if let Some(c) = elem.get("content").and_then(Value::as_str) {
                        md_parts.push(c.to_string());
                    }
                }
                Some("column_set") => {
                    if let Some(cols) = elem.get("columns").and_then(Value::as_array) {
                        for col in cols {
                            if let Some(col_els) = col.get("elements").and_then(Value::as_array) {
                                for cel in col_els {
                                    if cel.get("tag").and_then(Value::as_str) == Some("button")
                                        && let Some(btn) = parse_stored_button(cel)
                                    {
                                        if target.chat_id.is_empty() && !btn.place_id.is_empty() {
                                            target.chat_id = btn.place_id.clone();
                                        }
                                        buttons.push(btn);
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    target.markdown = md_parts.join("\n");
    target.buttons = buttons;
    target.raw_json = card_val;
    target.revisions += 1;
}

fn parse_stored_button(el: &Value) -> Option<StoredButton> {
    let label = el.pointer("/text/content")?.as_str()?.to_string();
    let val = el.pointer("/behaviors/0/value")?;
    let parsed = devpulse_feishu::card::parse_button_callback_value(val).ok()?;
    Some(StoredButton {
        label,
        token: parsed.t,
        place_id: parsed.p,
        dm: parsed.dm,
    })
}
