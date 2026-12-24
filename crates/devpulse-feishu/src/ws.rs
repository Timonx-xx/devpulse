//! 飞书 WebSocket 长连接客户端与事件解析器（参考 Hermesh `ws.go` & `feishu.go`）。
//!
//! 特性：
//! - 无需公网回调 URL、无需配置 AES Encrypt Key 与签名校验
//! - 自动拉取 `/callback/ws/endpoint`、按服务端 `ClientConfig` 发送 protobuf `ping` 并响应 `pong` 动态调参
//! - 支持按 `sum`/`seq`/`message_id` 分片重组（上限 1024 片）
//! - 每条数据帧必回 `{"code":200}` + `biz_rt` 应答帧；卡片按钮回调可将 `toast` JSON 经 base64 放入 `data` 字段即时回显
//! - 鉴权失败（Unauthorized）立即停止重试；未发布/未开长连接（NotReady）每 60s 重试；断网指数退避重连

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::api::{FeishuApiError, FeishuBotApi, WsClientConfig};
use crate::card::{card_callback_response, parse_button_callback_value};
use crate::proto::{PbFrame, decode_frame, encode_frame};
use crate::{BotConnectionState, BotStatusSnapshot, ChatKind, ChatPlace, now_ms};

/// 入站 `@提及` 信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MentionInfo {
    pub key: String,
    pub open_id: String,
    pub name: String,
}

/// 标准化后的飞书入站消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboundMessage {
    pub event_id: String,
    pub message_id: String,
    pub parent_id: Option<String>,
    pub place: ChatPlace,
    pub sender_open_id: String,
    pub sender_name: Option<String>,
    pub sender_type: String,
    pub from_self: bool,
    pub text: String,
    pub mentions_bot: bool,
    pub reply_to_bot: bool,
    pub other_mentions: Vec<MentionInfo>,
    pub create_time_ms: i64,
}

/// 标准化后的卡片按钮点击回调。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboundCardAction {
    pub event_id: String,
    pub operator_open_id: String,
    pub operator_name: Option<String>,
    pub message_id: String,
    pub place: ChatPlace,
    pub token: String,
}

/// 长连接解析出的高阶事件。
#[derive(Debug, Clone)]
pub enum InboundEvent {
    Message(InboundMessage),
    BotAdded {
        chat_id: String,
        chat_name: Option<String>,
        operator_open_id: Option<String>,
    },
    BotDeleted {
        chat_id: String,
        chat_name: Option<String>,
    },
    CardAction(InboundCardAction),
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 上层业务处理回调（返回可选的卡片回调 JSON，如 `{"toast":{"type":"info","content":"已批准"}}`）。
pub trait EventHandler: Send + Sync + 'static {
    fn on_event(&self, event: InboundEvent) -> BoxFuture<'_, Option<Value>>;
    fn on_connected(&self, _bot_open_id: &str, _bot_name: &str) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

struct Timing {
    ping: Duration,
    reconnect_interval: Duration,
    reconnect_nonce: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            ping: Duration::from_secs(120),
            reconnect_interval: Duration::from_secs(120),
            reconnect_nonce: Duration::from_secs(30),
        }
    }
}

impl Timing {
    fn apply(&mut self, cfg: &WsClientConfig) {
        if let Some(p) = cfg.ping_interval
            && (1.0..=3600.0).contains(&p)
        {
            self.ping = Duration::from_secs_f64(p);
        }
        if let Some(r) = cfg.reconnect_interval
            && (0.0..=3600.0).contains(&r)
        {
            self.reconnect_interval = Duration::from_secs_f64(r);
        }
        if let Some(n) = cfg.reconnect_nonce
            && (0.0..=3600.0).contains(&n)
        {
            self.reconnect_nonce = Duration::from_secs_f64(n);
        }
    }
}

/// 启动并维护飞书 WebSocket 长连接直至收到 `shutdown_rx` 信号或鉴权永久失效。
pub async fn run_long_connection(
    api: FeishuBotApi,
    handler: Arc<dyn EventHandler>,
    status_tx: watch::Sender<BotStatusSnapshot>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let timing = Arc::new(Mutex::new(Timing::default()));
    let mut fails: u32 = 0;

    let update_status = |f: &dyn Fn(&mut BotStatusSnapshot)| {
        status_tx.send_modify(|s| f(s));
    };

    update_status(&|s| {
        s.brand = api.brand();
        s.state = BotConnectionState::Connecting;
        s.reason = None;
    });

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        let res = connect_once(&api, &handler, &timing, &status_tx, &mut shutdown_rx, &mut fails).await;
        if *shutdown_rx.borrow() {
            break;
        }
        match res {
            Ok(()) => {
                // 正常关闭
                break;
            }
            Err(FeishuApiError::Unauthorized(reason)) => {
                update_status(&|s| {
                    s.state = BotConnectionState::Unauthorized;
                    s.reason = Some(reason.clone());
                });
                return;
            }
            Err(FeishuApiError::NotReady(reason)) => {
                update_status(&|s| {
                    s.state = BotConnectionState::NotReady;
                    s.reason = Some(reason.clone());
                });
                if !sleep_or_shutdown(&mut shutdown_rx, Duration::from_secs(60)).await {
                    break;
                }
            }
            Err(err) => {
                let reason = err.to_string();
                update_status(&|s| {
                    s.state = if s.connected_at.is_some() {
                        BotConnectionState::Reconnecting
                    } else {
                        BotConnectionState::Failed
                    };
                    s.reason = Some(reason.clone());
                    s.reconnects = s.reconnects.saturating_add(1);
                });
                let delay = {
                    let t = timing.lock().unwrap_or_else(|e| e.into_inner());
                    if fails == 0 {
                        let max_ms = t.reconnect_nonce.min(Duration::from_secs(5)).as_millis() as u64;
                        let jitter = rand_u64() % (max_ms.max(1));
                        Duration::from_millis(jitter.max(300))
                    } else {
                        let exp = Duration::from_secs(1u64 << fails.min(7));
                        exp.min(t.reconnect_interval.max(Duration::from_secs(2)))
                    }
                };
                fails = fails.saturating_add(1);
                if !sleep_or_shutdown(&mut shutdown_rx, delay).await {
                    break;
                }
            }
        }
    }

    update_status(&|s| {
        s.state = BotConnectionState::Disconnected;
        s.reason = None;
    });
}

async fn connect_once(
    api: &FeishuBotApi,
    handler: &Arc<dyn EventHandler>,
    timing: &Arc<Mutex<Timing>>,
    status_tx: &watch::Sender<BotStatusSnapshot>,
    shutdown_rx: &mut watch::Receiver<bool>,
    fails: &mut u32,
) -> Result<(), FeishuApiError> {
    let bot = api.bot_info().await?;
    let ep = api.ws_endpoint().await?;
    {
        timing.lock().unwrap_or_else(|e| e.into_inner()).apply(&ep.client_config);
    }

    let (ws_stream, _) = tokio::time::timeout(
        Duration::from_secs(30),
        tokio_tungstenite::connect_async(&ep.url),
    )
    .await
    .map_err(|_| FeishuApiError::Other("连接飞书长连接超时".into()))?
    .map_err(|e| FeishuApiError::Other(format!("建立飞书 WebSocket 失败：{e}")))?;

    *fails = 0;
    status_tx.send_modify(|s| {
        s.state = BotConnectionState::Connected;
        s.reason = None;
        s.brand = api.brand();
        s.bot_open_id = Some(bot.open_id.clone());
        s.bot_name = Some(bot.app_name.clone());
        s.connected_at = Some(now_ms());
    });
    handler.on_connected(&bot.open_id, &bot.app_name).await;

    let (mut sink, mut stream) = ws_stream.split();
    let mut parts: HashMap<String, Vec<Option<Vec<u8>>>> = HashMap::new();
    let mut next_ping = Instant::now() + timing.lock().unwrap_or_else(|e| e.into_inner()).ping;

    loop {
        let ping_sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(next_ping));
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    let _ = sink.close().await;
                    return Ok(());
                }
            }
            _ = ping_sleep => {
                let ping_bytes = encode_frame(&PbFrame::ping(ep.service_id));
                sink.send(WsMessage::Binary(ping_bytes.into()))
                    .await
                    .map_err(|e| FeishuApiError::Other(format!("发送长连接心跳失败：{e}")))?;
                let every = timing.lock().unwrap_or_else(|e| e.into_inner()).ping;
                next_ping = Instant::now() + every;
            }
            maybe_msg = stream.next() => {
                let Some(msg_res) = maybe_msg else {
                    return Err(FeishuApiError::Other("飞书长连接已断开".into()));
                };
                let msg = msg_res.map_err(|e| FeishuApiError::Other(format!("读取长连接帧失败：{e}")))?;
                match msg {
                    WsMessage::Binary(data) => {
                        let Ok(mut frame) = decode_frame(&data) else {
                            continue;
                        };
                        if frame.method == 0 {
                            if frame.header("type") == Some("pong") && !frame.payload.is_empty()
                                && let Ok(cfg) = serde_json::from_slice::<WsClientConfig>(&frame.payload)
                            {
                                timing.lock().unwrap_or_else(|e| e.into_inner()).apply(&cfg);
                            }
                            continue;
                        }
                        // 分片重组（最多 1024 片，并限制并发未完成消息数防内存泄漏）
                        let payload = if let Some(sum) = frame.header("sum").and_then(|s| s.parse::<usize>().ok())
                            && sum > 1
                            && sum <= 1024
                        {
                            let mid = frame.header("message_id").unwrap_or("").to_string();
                            let seq = frame.header("seq").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
                            if parts.len() > 256 && !parts.contains_key(&mid) {
                                parts.clear();
                            }
                            let entry = parts.entry(mid.clone()).or_insert_with(|| vec![None; sum]);
                            if seq >= entry.len() {
                                continue;
                            }
                            entry[seq] = Some(frame.payload.clone());
                            if !entry.iter().all(Option::is_some) {
                                continue;
                            }
                            let chunks = parts.remove(&mid).unwrap_or_default();
                            chunks.into_iter().flatten().flatten().collect::<Vec<u8>>()
                        } else {
                            frame.payload.clone()
                        };

                        let started = Instant::now();
                        let is_card_frame = frame.header("type") == Some("card")
                            || payload_is_card_action(&payload);
                        let answer = match parse_ws_payload_checked(api, &payload).await {
                            Ok(Some(ev)) => {
                                let is_card_event = matches!(ev, InboundEvent::CardAction(_));
                                status_tx.send_modify(|s| {
                                    s.last_event_at = Some(now_ms());
                                    s.events_received = s.events_received.saturating_add(1);
                                });
                                match handler.on_event(ev).await {
                                    Some(ans) => Some(ans),
                                    None if is_card_event || is_card_frame => {
                                        let msg = "卡片操作回调未返回处理结果，请刷新状态后重试".to_string();
                                        eprintln!("[devpulse-feishu] {msg}");
                                        api.record_callback_error(msg.clone());
                                        Some(card_callback_response("error", &msg, None))
                                    }
                                    None => None,
                                }
                            }
                            Ok(None) => {
                                if is_card_frame {
                                    let msg = "收到未识别的卡片回调事件，请升级服务端或重新发起任务".to_string();
                                    eprintln!("[devpulse-feishu] {msg}");
                                    api.record_callback_error(msg.clone());
                                    Some(card_callback_response("error", &msg, None))
                                } else {
                                    None
                                }
                            }
                            Err(err) => {
                                let msg = format!("卡片回调解析失败：{err}");
                                eprintln!("[devpulse-feishu] {msg}");
                                api.record_callback_error(msg.clone());
                                if is_card_frame {
                                    Some(card_callback_response("error", &msg, None))
                                } else {
                                    None
                                }
                            }
                        };
                        let mut ack = json!({ "code": 200 });
                        if let Some(ans) = answer
                            && let Ok(raw) = serde_json::to_vec(&ans)
                        {
                            ack["data"] = Value::String(base64::engine::general_purpose::STANDARD.encode(raw));
                        }
                        frame.headers.push(("biz_rt".into(), started.elapsed().as_millis().to_string()));
                        frame.payload = serde_json::to_vec(&ack).unwrap_or_else(|_| br#"{"code":200}"#.to_vec());
                        sink.send(WsMessage::Binary(encode_frame(&frame).into()))
                            .await
                            .map_err(|e| FeishuApiError::Other(format!("回写长连接应答帧失败：{e}")))?;
                    }
                    WsMessage::Ping(p) => {
                        let _ = sink.send(WsMessage::Pong(p)).await;
                    }
                    WsMessage::Close(_) => {
                        return Err(FeishuApiError::Other("服务端关闭了长连接".into()));
                    }
                    _ => {}
                }
            }
        }
    }
}

async fn sleep_or_shutdown(shutdown_rx: &mut watch::Receiver<bool>, dur: Duration) -> bool {
    tokio::select! {
        _ = shutdown_rx.changed() => !*shutdown_rx.borrow(),
        _ = tokio::time::sleep(dur) => !*shutdown_rx.borrow(),
    }
}

fn rand_u64() -> u64 {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    u64::from_le_bytes(b)
}

fn payload_is_card_action(payload: &[u8]) -> bool {
    let Ok(root) = serde_json::from_slice::<Value>(payload) else {
        return false;
    };
    root.pointer("/header/event_type")
        .and_then(Value::as_str)
        == Some("card.action.trigger")
        || root.pointer("/event/action").is_some()
        || root.get("action").is_some()
}

/// 将飞书长连接事件 JSON 载荷解析为标准化 `InboundEvent`。
pub async fn parse_ws_payload(api: &FeishuBotApi, payload: &[u8]) -> Option<InboundEvent> {
    parse_ws_payload_checked(api, payload).await.ok().flatten()
}

/// 将飞书长连接事件 JSON 载荷解析为标准化 `InboundEvent`；卡片回调字段异常时返回明确错误原因，禁止静默丢弃。
pub async fn parse_ws_payload_checked(api: &FeishuBotApi, payload: &[u8]) -> Result<Option<InboundEvent>, String> {
    let root: Value = serde_json::from_slice(payload).map_err(|e| format!("事件 JSON 损坏：{e}"))?;
    let header = root.get("header");
    let event_type = header
        .and_then(|h| h.get("event_type"))
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            if root.get("action").is_some() {
                "card.action.trigger"
            } else {
                ""
            }
        });
    if event_type.is_empty() {
        return Ok(None);
    }
    let event_id = header
        .and_then(|h| h.get("event_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let event = root.get("event").unwrap_or(&root);
    let bot_open_id = api.cached_bot().map(|b| b.open_id).unwrap_or_default();

    match event_type {
        "im.message.receive_v1" => {
            let Some(msg) = event.get("message") else {
                return Ok(None);
            };
            let Some(message_id) = msg.get("message_id").and_then(Value::as_str).map(str::to_string) else {
                return Ok(None);
            };
            if message_id.is_empty() {
                return Ok(None);
            }
            let sender = event.get("sender");
            let sender_open_id = sender
                .and_then(|s| s.pointer("/sender_id/open_id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let sender_type = sender
                .and_then(|s| s.get("sender_type"))
                .and_then(Value::as_str)
                .unwrap_or("user")
                .to_string();
            let from_self = sender_type == "app"
                || (!bot_open_id.is_empty() && sender_open_id == bot_open_id);

            let chat_id = msg.get("chat_id").and_then(Value::as_str).unwrap_or("").to_string();
            let chat_type = msg.get("chat_type").and_then(Value::as_str).unwrap_or("group");
            let kind = ChatKind::parse(chat_type);
            let place = if kind == ChatKind::Dm {
                let id = if !sender_open_id.is_empty() {
                    sender_open_id.clone()
                } else {
                    chat_id.clone()
                };
                ChatPlace { id, kind: ChatKind::Dm, name: None }
            } else {
                let cname = api.resolve_chat_name(&chat_id).await;
                ChatPlace { id: chat_id.clone(), kind: ChatKind::Group, name: cname }
            };

            let mut mentions = Vec::new();
            let mut other_mentions = Vec::new();
            let mut mentions_bot = false;
            if let Some(arr) = msg.get("mentions").and_then(Value::as_array) {
                for m in arr {
                    let key = m.get("key").and_then(Value::as_str).unwrap_or("").to_string();
                    let oid = m
                        .pointer("/id/open_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let name = m.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                    let info = MentionInfo { key, open_id: oid.clone(), name: name.clone() };
                    if !bot_open_id.is_empty() && oid == bot_open_id {
                        mentions_bot = true;
                    } else if !oid.is_empty() {
                        api.cache_user_name(&oid, &name);
                        other_mentions.push(info.clone());
                    }
                    mentions.push(info);
                }
            }

            let msg_type = msg.get("message_type").and_then(Value::as_str).unwrap_or("text");
            let raw_content = msg.get("content").and_then(Value::as_str).unwrap_or("");
            let text = extract_message_text(msg_type, raw_content, &mentions, &bot_open_id);

            let parent_id = msg
                .get("parent_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let reply_to_bot = match parent_id.as_deref() {
                Some(pid) => api.is_our_message(pid).await,
                None => false,
            };

            let create_time_ms = msg
                .get("create_time")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or_else(now_ms);
            let group_chat = (kind == ChatKind::Group).then_some(chat_id.as_str());
            let sender_name = api.resolve_member_name(group_chat, &sender_open_id).await;

            Ok(Some(InboundEvent::Message(InboundMessage {
                event_id,
                message_id,
                parent_id,
                place,
                sender_open_id,
                sender_name,
                sender_type,
                from_self,
                text,
                mentions_bot,
                reply_to_bot,
                other_mentions,
                create_time_ms,
            })))
        }
        "im.chat.member.bot.added_v1" => {
            let Some(chat_id) = event.get("chat_id").and_then(Value::as_str).map(str::to_string) else {
                return Ok(None);
            };
            let chat_name = event.get("name").and_then(Value::as_str).map(str::to_string);
            if let Some(ref name) = chat_name {
                api.cache_chat_name(&chat_id, name);
            }
            let operator_open_id = event
                .pointer("/operator_id/open_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            Ok(Some(InboundEvent::BotAdded { chat_id, chat_name, operator_open_id }))
        }
        "im.chat.member.bot.deleted_v1" => {
            let Some(chat_id) = event.get("chat_id").and_then(Value::as_str).map(str::to_string) else {
                return Ok(None);
            };
            let chat_name = event.get("name").and_then(Value::as_str).map(str::to_string);
            Ok(Some(InboundEvent::BotDeleted { chat_id, chat_name }))
        }
        "card.action.trigger" => {
            let operator_open_id = event
                .pointer("/operator/open_id")
                .or_else(|| event.get("open_id"))
                .or_else(|| event.pointer("/operator/user_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "缺少操作人 open_id".to_string())?
                .to_string();
            let raw_val = event
                .pointer("/action/value")
                .ok_or_else(|| "缺少按钮回调 action.value".to_string())?;
            let val = parse_button_callback_value(raw_val)?;
            let message_id = event
                .pointer("/context/open_message_id")
                .or_else(|| event.get("open_message_id"))
                .or_else(|| event.get("message_id"))
                .or_else(|| event.get("host_message_id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let fallback_chat = event
                .pointer("/context/open_chat_id")
                .or_else(|| event.get("open_chat_id"))
                .or_else(|| event.get("chat_id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let place = if val.dm {
                ChatPlace {
                    id: if !val.p.is_empty() { val.p } else { operator_open_id.clone() },
                    kind: ChatKind::Dm,
                    name: None,
                }
            } else {
                let cid = if !val.p.is_empty() { val.p } else { fallback_chat };
                ChatPlace { id: cid, kind: ChatKind::Group, name: None }
            };
            // 卡片回调须在 3 秒内回包，严禁在此发起阻塞 HTTP 查群成员请求，仅读本地缓存
            let operator_name = api.cached_user_name(&operator_open_id);
            Ok(Some(InboundEvent::CardAction(InboundCardAction {
                event_id,
                operator_open_id,
                operator_name,
                message_id,
                place,
                token: val.t,
            })))
        }
        _ => Ok(None),
    }
}

/// 从飞书 `text` / `post` / `interactive` 原始内容提取可读文本，移除机器人自身 `@` 占位符并将其他人 `@` 替换为 `@人名`。
pub fn extract_message_text(
    msg_type: &str,
    raw_content: &str,
    mentions: &[MentionInfo],
    bot_open_id: &str,
) -> String {
    let v: Value = serde_json::from_str(raw_content).unwrap_or(Value::Null);
    let mut text = match msg_type {
        "text" => v.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
        "post" => extract_post_text(&v),
        "interactive" => extract_interactive_text(&v),
        "image" => "[图片]".into(),
        "file" | "media" => {
            let name = v.get("file_name").and_then(Value::as_str).unwrap_or("文件");
            format!("[文件：{name}]")
        }
        _ => String::new(),
    };

    for mn in mentions {
        if mn.key.is_empty() {
            continue;
        }
        let replacement = if !bot_open_id.is_empty() && mn.open_id == bot_open_id {
            String::new()
        } else if !mn.name.is_empty() {
            format!("@{}", mn.name)
        } else {
            String::new()
        };
        text = text.replace(&mn.key, &replacement);
    }

    if !mentions.is_empty() {
        text = text
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect::<Vec<_>>()
            .join("\n");
    }
    text.trim().to_string()
}

fn extract_post_text(v: &Value) -> String {
    let node = if v.get("content").is_some() {
        v
    } else if let Some(zh) = v.get("zh_cn") {
        zh
    } else if let Some(en) = v.get("en_us") {
        en
    } else {
        v
    };
    let mut lines = Vec::new();
    if let Some(title) = node.get("title").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
        lines.push(title.trim().to_string());
    }
    if let Some(rows) = node.get("content").and_then(Value::as_array) {
        for row in rows {
            let Some(elems) = row.as_array() else { continue };
            let mut line = String::new();
            for el in elems {
                match el.get("tag").and_then(Value::as_str).unwrap_or("") {
                    "text" | "md" => {
                        if let Some(t) = el.get("text").and_then(Value::as_str) {
                            line.push_str(t);
                        }
                    }
                    "a" => {
                        let t = el.get("text").and_then(Value::as_str).unwrap_or("");
                        let h = el.get("href").and_then(Value::as_str).unwrap_or("");
                        if !t.is_empty() && t != h {
                            line.push_str(&format!("{t} ({h})"));
                        } else {
                            line.push_str(h);
                        }
                    }
                    "at" => {
                        let uid = el.get("user_id").and_then(Value::as_str).unwrap_or("");
                        let uname = el.get("user_name").and_then(Value::as_str).unwrap_or("");
                        if uid.starts_with("@_") {
                            line.push_str(uid);
                        } else if !uname.is_empty() {
                            line.push_str(&format!("@{uname}"));
                        }
                    }
                    "code_block" => {
                        let lang = el.get("language").and_then(Value::as_str).unwrap_or("");
                        let body = el.get("text").and_then(Value::as_str).unwrap_or("");
                        line.push_str(&format!("```{lang}\n{body}\n```"));
                    }
                    _ => {}
                }
            }
            lines.push(line);
        }
    }
    lines.join("\n")
}

fn extract_interactive_text(v: &Value) -> String {
    let mut lines = Vec::new();
    if let Some(t) = v.get("title").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
        lines.push(t.trim().to_string());
    }
    if let Some(rows) = v.get("elements").and_then(Value::as_array) {
        for row in rows {
            let Some(elems) = row.as_array() else { continue };
            let mut line = String::new();
            for el in elems {
                if let Some(t) = el.get("text").and_then(Value::as_str) {
                    line.push_str(t);
                }
            }
            if !line.trim().is_empty() {
                lines.push(line.trim().to_string());
            }
        }
    }
    if lines.is_empty() {
        "[卡片消息]".into()
    } else {
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Brand;
    use axum::{Json, Router, routing::{get, post}};

    struct CaptureHandler {
        events: Arc<Mutex<Vec<String>>>,
    }

    impl EventHandler for CaptureHandler {
        fn on_event(&self, event: InboundEvent) -> BoxFuture<'_, Option<Value>> {
            let events = self.events.clone();
            Box::pin(async move {
                match event {
                    InboundEvent::Message(m) => {
                        events.lock().unwrap().push(format!("msg:{}:{}", m.mentions_bot, m.text));
                        None
                    }
                    InboundEvent::CardAction(c) => {
                        events.lock().unwrap().push(format!("card:{}", c.token));
                        Some(json!({"toast": {"type": "info", "content": "已处理"}}))
                    }
                    _ => None,
                }
            })
        }
    }

    #[test]
    fn extracts_group_mention_text_stripping_bot() {
        let mentions = vec![
            MentionInfo { key: "@_user_1".into(), open_id: "ou_bot".into(), name: "DevPulse".into() },
            MentionInfo { key: "@_user_2".into(), open_id: "ou_alice".into(), name: "小周".into() },
        ];
        let cleaned = extract_message_text(
            "text",
            r#"{"text":"@_user_1 帮我看下 @_user_2 提的登录报错"}"#,
            &mentions,
            "ou_bot",
        );
        assert_eq!(cleaned, "帮我看下 @小周 提的登录报错");
    }

    #[tokio::test]
    async fn long_connection_reassembles_chunks_and_sends_ack_with_card_toast() {
        // 1. Mock WebSocket server sending a 2-chunk message event + a card callback event
        let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let acked = Arc::new(Mutex::new(Vec::<PbFrame>::new()));
        let acked_srv = acked.clone();

        let ws_task = tokio::spawn(async move {
            let (stream, _) = ws_listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();

            // 发送一个分 2 片的 im.message.receive_v1 事件
            let msg_payload = serde_json::to_vec(&json!({
                "header": {"event_id": "ev_1", "event_type": "im.message.receive_v1"},
                "event": {
                    "sender": {"sender_id": {"open_id": "ou_u1"}, "sender_type": "user"},
                    "message": {
                        "message_id": "om_1",
                        "chat_id": "oc_grp1",
                        "chat_type": "group",
                        "message_type": "text",
                        "content": "{\"text\":\"@_user_1 修一下构建\"}",
                        "mentions": [{"key": "@_user_1", "id": {"open_id": "ou_bot1"}, "name": "DevPulse"}]
                    }
                }
            }))
            .unwrap();
            let mid = msg_payload.len() / 2;
            for (seq, part) in [(&msg_payload[..mid]), (&msg_payload[mid..])].into_iter().enumerate() {
                let f = PbFrame {
                    seq: (seq + 1) as u64,
                    service: 7,
                    method: 1,
                    headers: vec![
                        ("type".into(), "event".into()),
                        ("message_id".into(), "chunk_msg_1".into()),
                        ("sum".into(), "2".into()),
                        ("seq".into(), seq.to_string()),
                    ],
                    payload: part.to_vec(),
                    ..Default::default()
                };
                ws.send(WsMessage::Binary(encode_frame(&f).into())).await.unwrap();
            }
            if let Some(Ok(WsMessage::Binary(b))) = ws.next().await {
                acked_srv.lock().unwrap().push(decode_frame(&b).unwrap());
            }

            // 发送一个 card.action.trigger 回调帧
            let card_payload = serde_json::to_vec(&json!({
                "header": {"event_id": "ev_2", "event_type": "card.action.trigger"},
                "event": {
                    "operator": {"open_id": "ou_u1"},
                    "action": {"value": {"t": "approve_xyz", "p": "oc_grp1"}},
                    "context": {"open_message_id": "om_card1", "open_chat_id": "oc_grp1"}
                }
            }))
            .unwrap();
            let cf = PbFrame {
                seq: 3,
                service: 7,
                method: 1,
                headers: vec![("type".into(), "card".into())],
                payload: card_payload,
                ..Default::default()
            };
            ws.send(WsMessage::Binary(encode_frame(&cf).into())).await.unwrap();
            if let Some(Ok(WsMessage::Binary(b))) = ws.next().await {
                acked_srv.lock().unwrap().push(decode_frame(&b).unwrap());
            }
        });

        // 2. Mock Feishu Open API server
        let ws_url = format!("ws://{ws_addr}/ws?service_id=7");
        let http_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "tok_ws", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bot/v3/info",
                get(|| async { Json(json!({"code": 0, "bot": {"open_id": "ou_bot1", "app_name": "DevPulse"}})) }),
            )
            .route(
                "/open-apis/im/v1/chats/{id}",
                get(|| async { Json(json!({"code": 0, "data": {"name": "研发群"}})) }),
            )
            .route(
                "/open-apis/im/v1/chats/{id}/members",
                get(|| async { Json(json!({"code": 0, "data": {"items": [{"member_id": "ou_u1", "name": "小张"}]}})) }),
            )
            .route(
                "/callback/ws/endpoint",
                post(move || {
                    let ws_url = ws_url.clone();
                    async move {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "URL": ws_url,
                                "ClientConfig": {"PingInterval": 60, "ReconnectInterval": 30, "ReconnectNonce": 1}
                            }
                        }))
                    }
                }),
            );
        let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let http_srv = tokio::spawn(async move { axum::serve(http_listener, http_app).await.unwrap() });

        let api = FeishuBotApi::with_base("cli_1", "sec_1", Brand::Feishu, format!("http://{http_addr}"));
        let events = Arc::new(Mutex::new(Vec::new()));
        let handler = Arc::new(CaptureHandler { events: events.clone() });
        let (status_tx, status_rx) = watch::channel(BotStatusSnapshot::default());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let runner = tokio::spawn(run_long_connection(api, handler, status_tx, shutdown_rx));
        ws_task.await.unwrap();
        let _ = shutdown_tx.send(true);
        let _ = runner.await;
        http_srv.abort();
        let _ = http_srv.await;

        assert_eq!(status_rx.borrow().events_received, 2);
        let evs = events.lock().unwrap().clone();
        assert_eq!(evs, vec!["msg:true:修一下构建", "card:approve_xyz"]);

        let ack_frames = acked.lock().unwrap();
        assert_eq!(ack_frames.len(), 2);
        let ack1: Value = serde_json::from_slice(&ack_frames[0].payload).unwrap();
        assert_eq!(ack1["code"], 200);
        assert!(ack_frames[0].header("biz_rt").is_some());

        let ack2: Value = serde_json::from_slice(&ack_frames[1].payload).unwrap();
        assert_eq!(ack2["code"], 200);
        let toast_raw = base64::engine::general_purpose::STANDARD
            .decode(ack2["data"].as_str().unwrap())
            .unwrap();
        let toast_json: Value = serde_json::from_slice(&toast_raw).unwrap();
        assert_eq!(toast_json["toast"]["content"], "已处理");
    }

    #[tokio::test]
    async fn card_callback_parse_failure_and_string_dm_are_handled_without_silence() {
        let api = FeishuBotApi::with_base("cli_err", "sec_err", Brand::Feishu, "http://127.0.0.1:9");
        api.cache_user_name("ou_u1", "小周");

        // 1. 兼容 dm="true" 与顶层 message_id/chat_id 字段
        let ok_payload = serde_json::to_vec(&json!({
            "header": {"event_id": "ev_dm_str", "event_type": "card.action.trigger"},
            "event": {
                "operator": {"open_id": "ou_u1"},
                "action": {"value": {"t": "hcan_abc", "dm": "true"}},
                "message_id": "om_top_1",
                "chat_id": "oc_top_1"
            }
        }))
        .unwrap();
        let ev = parse_ws_payload_checked(&api, &ok_payload).await.unwrap().unwrap();
        match ev {
            InboundEvent::CardAction(act) => {
                assert_eq!(act.token, "hcan_abc");
                assert_eq!(act.message_id, "om_top_1");
                assert_eq!(act.place.kind, ChatKind::Dm);
                assert_eq!(act.place.id, "ou_u1");
                assert_eq!(act.operator_name.as_deref(), Some("小周"));
            }
            other => panic!("expected CardAction, got {other:?}"),
        }

        // 2. 缺失令牌的坏卡片帧在长连接里必须回传 error toast 并记录 last_send_error（禁止静默）
        let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let acked = Arc::new(Mutex::new(Vec::<PbFrame>::new()));
        let acked_srv = acked.clone();

        let ws_task = tokio::spawn(async move {
            let (stream, _) = ws_listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let bad_card = serde_json::to_vec(&json!({
                "header": {"event_id": "ev_bad_1", "event_type": "card.action.trigger"},
                "event": {
                    "operator": {"open_id": "ou_u1"},
                    "action": {"value": {"p": "oc_grp1"}}
                }
            }))
            .unwrap();
            let f = PbFrame {
                seq: 1,
                service: 7,
                method: 1,
                headers: vec![("type".into(), "card".into())],
                payload: bad_card,
                ..Default::default()
            };
            ws.send(WsMessage::Binary(encode_frame(&f).into())).await.unwrap();
            if let Some(Ok(WsMessage::Binary(b))) = ws.next().await {
                acked_srv.lock().unwrap().push(decode_frame(&b).unwrap());
            }
        });

        let ws_url = format!("ws://{ws_addr}/ws?service_id=7");
        let http_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "tok_ws", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bot/v3/info",
                get(|| async { Json(json!({"code": 0, "bot": {"open_id": "ou_bot1", "app_name": "DevPulse"}})) }),
            )
            .route(
                "/callback/ws/endpoint",
                post(move || {
                    let ws_url = ws_url.clone();
                    async move { Json(json!({"code": 0, "data": {"URL": ws_url}})) }
                }),
            );
        let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let http_srv = tokio::spawn(async move { axum::serve(http_listener, http_app).await.unwrap() });

        let ws_api = FeishuBotApi::with_base("cli_2", "sec_2", Brand::Feishu, format!("http://{http_addr}"));
        let events = Arc::new(Mutex::new(Vec::new()));
        let handler = Arc::new(CaptureHandler { events });
        let (status_tx, _status_rx) = watch::channel(BotStatusSnapshot::default());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let runner = tokio::spawn(run_long_connection(ws_api.clone(), handler, status_tx, shutdown_rx));
        ws_task.await.unwrap();
        let _ = shutdown_tx.send(true);
        let _ = runner.await;
        http_srv.abort();
        let _ = http_srv.await;

        let frames = acked.lock().unwrap();
        assert_eq!(frames.len(), 1);
        let ack: Value = serde_json::from_slice(&frames[0].payload).unwrap();
        assert_eq!(ack["code"], 200);
        let data_raw = base64::engine::general_purpose::STANDARD
            .decode(ack["data"].as_str().expect("坏卡片帧必须返回可见错误 toast"))
            .unwrap();
        let data_json: Value = serde_json::from_slice(&data_raw).unwrap();
        assert_eq!(data_json["toast"]["type"], "error");
        assert!(data_json["toast"]["content"].as_str().unwrap().contains("卡片回调解析失败"));
        assert!(ws_api.last_send_error().is_some());
    }
}
