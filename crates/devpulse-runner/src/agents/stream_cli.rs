//! 原生流式 CLI 驱动：支持 Claude Code (`claude -p --output-format stream-json`)
//! 与 Grok (`grok -p --output-format stream-json`)。
//!
//! 特点：
//! - 复用本机官方 CLI 登录态，绝不触碰凭据文件；
//! - 支持 `--resume <session_id>` 多轮续接、`--model`、`--effort` / `--reasoning-effort`、`--permission-mode`；
//! - 实时解析 NDJSON 流式文本、思考过程、工具调用与 Token 用量；
//! - 支持通过取消通道随时中断子进程。

use std::path::Path;
use std::process::Stdio;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::oneshot;

use crate::agents::DriverKind;
use crate::engine::RuntimeMode;
use crate::env::{ProcessTreeGuard, isolate_process_group, kill_process_tree, quiet_tokio, tool_path};

#[derive(Debug, Clone)]
pub struct StreamCliRequest {
    pub driver: DriverKind,
    pub binary: std::path::PathBuf,
    pub extra_args: Vec<String>,
    pub cwd: std::path::PathBuf,
    pub prompt: String,
    pub system_append: Option<String>,
    pub resume_session_id: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub mode: RuntimeMode,
    /// 只读分析阶段：禁止编辑/写入任何文件。
    pub read_only: bool,
    /// 可选 MCP 配置 JSON（供 Claude Code `--mcp-config` 按需挂接只读 L2 工具）。
    pub mcp_config_json: Option<String>,
    /// 本会话需要禁用的原生 MCP 服务名列表（Claude 生成 `mcp__<srv>__*`，Grok 追加 `--disallowed-tools`）。
    pub disabled_mcp_servers: Vec<String>,
    /// 本会话需要停用的原生 Skill 名称列表（Claude 同时写 `Skill(<name>)` 与 `--settings skillOverrides`）。
    pub disabled_skills: Vec<String>,
    pub extra_env: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ObservedRateWindow {
    pub minutes: i64,
    pub used_percent: f64,
    pub resets_at: Option<i64>,
    pub group: Option<String>,
}

#[derive(Debug, Clone)]
pub enum StreamCliEvent {
    SessionId(String),
    Model(String),
    Delta { item_id: String, kind: String, text: String },
    Reasoning(String),
    AgentText(String),
    ToolUse { id: String, name: String, input: Value },
    ToolResult { tool_use_id: String, content: String, is_error: bool },
    Usage {
        input: i64,
        cached: i64,
        output: i64,
        reasoning: i64,
        total: i64,
        /// `true` 表示回合末汇总累计值（如 `result.usage`）；`false` 表示单次模型调用的实时上下文占用（如 `assistant.message.usage`）。
        is_cumulative: bool,
        /// 引擎上报的真实上下文窗口（如 Claude `result.modelUsage.<model>.contextWindow`）。
        context_window: Option<i64>,
    },
    RateLimit(ObservedRateWindow),
}

#[derive(Debug, Clone)]
pub struct StreamCliOutcome {
    pub session_id: Option<String>,
    pub final_text: Option<String>,
    pub interrupted: bool,
    pub error: Option<String>,
}

fn permission_mode_arg(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::Supervised => "default",
        RuntimeMode::Auto => "acceptEdits",
        RuntimeMode::FullAccess => "bypassPermissions",
    }
}

/// 为 Claude / Grok 构建确定性命令行参数列表（纯函数，便于单测验证只读禁写与前缀稳定性）。
pub fn build_cli_args(req: &StreamCliRequest) -> Result<Vec<String>, String> {
    let mut args: Vec<String> = Vec::new();
    match req.driver {
        DriverKind::ClaudeStream => {
            let perm = if req.read_only { "plan" } else { permission_mode_arg(req.mode) };
            args.extend(
                [
                    "-p",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "--include-partial-messages",
                    "--permission-mode",
                    perm,
                ]
                .into_iter()
                .map(str::to_string),
            );
            let (disallowed, extra_after_dis) = crate::agents::mcp_merge::merge_claude_disallowed_tools(
                req.read_only,
                &req.disabled_mcp_servers,
                &req.disabled_skills,
                &req.extra_args,
            );
            if !disallowed.is_empty() {
                args.push("--disallowedTools".into());
                args.push(disallowed.join(","));
            }
            let (settings_json, remaining_extra) =
                crate::agents::mcp_merge::merge_claude_settings_arg(&req.disabled_skills, &extra_after_dis);
            if let Some(sj) = settings_json {
                args.push("--settings".into());
                args.push(sj);
            }
            if let Some(ref m) = req.model {
                args.push("--model".into());
                args.push(m.clone());
            }
            if let Some(ref e) = req.effort {
                args.push("--effort".into());
                args.push(e.clone());
            }
            if let Some(ref sid) = req.resume_session_id {
                args.push("--resume".into());
                args.push(sid.clone());
            }
            if let Some(ref sys) = req.system_append
                && !sys.trim().is_empty()
            {
                args.push("--append-system-prompt".into());
                args.push(sys.clone());
            }
            if let Some(ref mcp_json) = req.mcp_config_json
                && !mcp_json.trim().is_empty()
            {
                args.push("--mcp-config".into());
                args.push(mcp_json.clone());
            }
            args.extend(remaining_extra);
            Ok(args)
        }
        DriverKind::GrokStream => {
            // ARC-03：Grok 只读阶段升级为 `--permission-mode plan` + `--disallowed-tools Edit,Write`，
            // 系统指令升级为原生 `--rules <RULES>`（不再降格拼入 stdin 用户文本）。
            let perm = if req.read_only { "plan" } else { permission_mode_arg(req.mode) };
            args.extend(
                [
                    "-p",
                    "--output-format",
                    "stream-json",
                    "--include-partial-messages",
                    "--permission-mode",
                    perm,
                ]
                .into_iter()
                .map(str::to_string),
            );
            if req.read_only {
                let mut dis: Vec<String> = vec!["Edit".into(), "Write".into()];
                for srv in &req.disabled_mcp_servers {
                    let s = srv.trim();
                    if !s.is_empty() {
                        dis.push(format!("mcp__{s}__*"));
                    }
                }
                dis.sort();
                dis.dedup();
                args.push("--disallowed-tools".into());
                args.push(dis.join(","));
            } else if req.mode == RuntimeMode::FullAccess {
                args.push("--always-approve".into());
            }
            if let Some(ref sys) = req.system_append
                && !sys.trim().is_empty()
            {
                args.push("--rules".into());
                args.push(sys.clone());
            }
            if let Some(ref m) = req.model {
                args.push("--model".into());
                args.push(m.clone());
            }
            if let Some(ref e) = req.effort {
                args.push("--reasoning-effort".into());
                args.push(e.clone());
            }
            if let Some(ref sid) = req.resume_session_id {
                args.push("--resume".into());
                args.push(sid.clone());
            }
            args.extend(req.extra_args.iter().cloned());
            Ok(args)
        }
        _ => Err("不支持的流式 CLI 驱动类型".into()),
    }
}

/// 启动并执行单轮 Claude / Grok CLI 流式任务，直到结束或收到 `cancel_rx` 中断信号。
pub async fn run_turn(
    req: StreamCliRequest,
    mut cancel_rx: oneshot::Receiver<()>,
    mut on_event: impl FnMut(StreamCliEvent),
) -> StreamCliOutcome {
    let args = match build_cli_args(&req) {
        Ok(a) => a,
        Err(e) => {
            return StreamCliOutcome {
                session_id: None,
                final_text: None,
                interrupted: false,
                error: Some(e),
            };
        }
    };
    let mut cmd = Command::new(&req.binary);
    cmd.current_dir(&req.cwd)
        .env("PATH", tool_path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in &req.extra_env {
        cmd.env(k, v);
    }
    cmd.args(&args);

    quiet_tokio(&mut cmd);
    isolate_process_group(&mut cmd);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return StreamCliOutcome {
                session_id: None,
                final_text: None,
                interrupted: false,
                error: Some(format!("无法启动 {}：{e}", req.binary.display())),
            };
        }
    };
    let mut pg_guard = ProcessTreeGuard::new(child.id());

    // 将 prompt 通过 stdin 写入，规避命令行长度限制与特殊字符转义问题
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(req.prompt.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            kill_process_tree(&mut child).await;
            pg_guard.disarm();
            return StreamCliOutcome {
                session_id: None,
                final_text: None,
                interrupted: false,
                error: Some("无法读取子进程标准输出".into()),
            };
        }
    };
    let stderr_handle = child.stderr.take().map(|err| {
        tokio::spawn(async move {
            let mut buf = String::new();
            let mut r = BufReader::new(err);
            let mut line = String::new();
            while r.read_line(&mut line).await.unwrap_or(0) > 0 {
                if buf.len() < 4096 {
                    buf.push_str(&line);
                }
                line.clear();
            }
            buf
        })
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut session_id: Option<String> = None;
    let mut final_text: Option<String> = None;
    let mut plain_buf = String::new();
    let mut stream_err: Option<String> = None;
    let mut interrupted = false;
    let delta_item_id = format!("stream-{}", devpulse_core::ids::new_id());

    loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                interrupted = true;
                if let Some(ref h) = stderr_handle {
                    h.abort();
                }
                kill_process_tree(&mut child).await;
                pg_guard.disarm();
                break;
            }
            line_res = lines.next_line() => {
                match line_res {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
                            process_json_event(&v, &delta_item_id, &mut session_id, &mut final_text, &mut stream_err, &mut on_event);
                        } else {
                            // 兼容某些 CLI 输出非 JSON 纯文本行
                            if !plain_buf.is_empty() {
                                plain_buf.push('\n');
                            }
                            plain_buf.push_str(trimmed);
                            on_event(StreamCliEvent::Delta {
                                item_id: delta_item_id.clone(),
                                kind: "agent".into(),
                                text: format!("{trimmed}\n"),
                            });
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        stream_err = Some(format!("读取输出失败：{e}"));
                        break;
                    }
                }
            }
        }
    }

    drop(lines);
    let status = if interrupted {
        None
    } else {
        let st = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
            .await
            .ok()
            .and_then(|r| r.ok());
        if st.is_none() {
            kill_process_tree(&mut child).await;
        }
        pg_guard.disarm();
        st
    };
    let stderr_text = if interrupted {
        String::new()
    } else {
        match stderr_handle {
            Some(h) => tokio::time::timeout(std::time::Duration::from_secs(2), h)
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_default()
                .trim()
                .to_string(),
            None => String::new(),
        }
    };

    if final_text.is_none() && !plain_buf.trim().is_empty() {
        final_text = Some(plain_buf);
    }

    let error = if interrupted {
        None
    } else if stream_err.is_some() {
        stream_err
    } else if !status.is_some_and(|s| s.success()) {
        let msg = if !stderr_text.is_empty() {
            stderr_text
        } else if let Some(ref t) = final_text {
            t.chars().take(400).collect()
        } else {
            format!("进程以非零状态退出（{:?}）", status.and_then(|s| s.code()))
        };
        Some(msg)
    } else {
        None
    };

    StreamCliOutcome { session_id, final_text, interrupted, error }
}

pub fn process_json_event(
    v: &Value,
    delta_item_id: &str,
    session_id: &mut Option<String>,
    final_text: &mut Option<String>,
    stream_err: &mut Option<String>,
    on_event: &mut impl FnMut(StreamCliEvent),
) {
    if let Some(sid) = v
        .get("session_id")
        .or_else(|| v.get("sessionId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        && session_id.as_deref() != Some(sid)
    {
        *session_id = Some(sid.to_string());
        on_event(StreamCliEvent::SessionId(sid.to_string()));
    }

    let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
    match ty {
        "system" => {
            if let Some(model) = v.get("model").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                on_event(StreamCliEvent::Model(model.to_string()));
            }
        }
        "stream_event" => {
            let ev = v.get("event").unwrap_or(&Value::Null);
            let et = ev.get("type").and_then(Value::as_str).unwrap_or("");
            if et == "content_block_delta" {
                let d = ev.get("delta").unwrap_or(&Value::Null);
                match d.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text_delta" => {
                        if let Some(t) = d.get("text").and_then(Value::as_str) {
                            on_event(StreamCliEvent::Delta {
                                item_id: delta_item_id.to_string(),
                                kind: "agent".into(),
                                text: t.to_string(),
                            });
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = d.get("thinking").and_then(Value::as_str) {
                            on_event(StreamCliEvent::Delta {
                                item_id: format!("{delta_item_id}-think"),
                                kind: "reasoning".into(),
                                text: t.to_string(),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        "delta" | "content_block_delta" => {
            if let Some(t) = v
                .get("text")
                .or_else(|| v.pointer("/delta/text"))
                .and_then(Value::as_str)
            {
                on_event(StreamCliEvent::Delta {
                    item_id: delta_item_id.to_string(),
                    kind: "agent".into(),
                    text: t.to_string(),
                });
            }
        }
        "assistant" => {
            if let Some(model) = v.pointer("/message/model").and_then(Value::as_str) {
                on_event(StreamCliEvent::Model(model.to_string()));
            }
            if let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) {
                for b in blocks {
                    match b.get("type").and_then(Value::as_str).unwrap_or("") {
                        "text" => {
                            if let Some(t) = b.get("text").and_then(Value::as_str)
                                && !t.is_empty()
                            {
                                *final_text = Some(t.to_string());
                                on_event(StreamCliEvent::AgentText(t.to_string()));
                            }
                        }
                        "thinking" => {
                            if let Some(t) = b.get("thinking").and_then(Value::as_str)
                                && !t.is_empty()
                            {
                                on_event(StreamCliEvent::Reasoning(t.to_string()));
                            }
                        }
                        "tool_use" => {
                            let id = b.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                            let name = b.get("name").and_then(Value::as_str).unwrap_or("tool").to_string();
                            let input = b.get("input").cloned().unwrap_or(json!({}));
                            on_event(StreamCliEvent::ToolUse { id, name, input });
                        }
                        _ => {}
                    }
                }
            } else if let Some(t) = v.get("text").or_else(|| v.get("content")).and_then(Value::as_str)
                && !t.is_empty()
            {
                *final_text = Some(t.to_string());
                on_event(StreamCliEvent::AgentText(t.to_string()));
            }
            emit_usage(v.pointer("/message/usage"), false, None, on_event);
        }
        "user" => {
            if let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array) {
                for b in blocks {
                    if b.get("type").and_then(Value::as_str) == Some("tool_result") {
                        let tool_use_id = b.get("tool_use_id").and_then(Value::as_str).unwrap_or("").to_string();
                        let is_error = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                        let content = match b.get("content") {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Array(arr)) => arr
                                .iter()
                                .filter_map(|x| x.get("text").and_then(Value::as_str))
                                .collect::<Vec<_>>()
                                .join("\n"),
                            Some(other) => other.to_string(),
                            None => String::new(),
                        };
                        on_event(StreamCliEvent::ToolResult { tool_use_id, content, is_error });
                    }
                }
            }
        }
        "result" => {
            let is_err = v.get("is_error").and_then(Value::as_bool).unwrap_or(false)
                || v.get("subtype").and_then(Value::as_str).is_some_and(|s| s.contains("error"));
            if let Some(res) = v.get("result").and_then(Value::as_str)
                && !res.is_empty()
            {
                if is_err {
                    *stream_err = Some(res.to_string());
                } else {
                    *final_text = Some(res.to_string());
                }
            } else if is_err {
                let err_msg = v
                    .get("errors")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(Value::as_str)
                    .unwrap_or("执行返回错误");
                *stream_err = Some(err_msg.to_string());
            }
            let ctx_window = extract_model_context_window(v);
            emit_usage(v.get("usage"), true, ctx_window, on_event);
        }
        "rate_limit_event" => {
            if let Some(w) = parse_rate_limit_event(v) {
                on_event(StreamCliEvent::RateLimit(w));
            }
        }
        "error" => {
            let msg = v
                .pointer("/error/message")
                .or_else(|| v.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("CLI 报告错误");
            *stream_err = Some(msg.to_string());
        }
        _ => {}
    }
}

fn parse_rate_limit_event(v: &Value) -> Option<ObservedRateWindow> {
    let info = v.get("rate_limit_info").or_else(|| v.get("rateLimitInfo")).unwrap_or(v);
    let ty = info
        .get("rateLimitType")
        .or_else(|| info.get("rate_limit_type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let minutes = match ty {
        "five_hour" | "5h" => 300,
        "seven_day" | "weekly" | "7d" => 10_080,
        "seven_day_sonnet" | "seven_day_opus" | "seven_day_oauth_apps" => 10_080,
        _ => info
            .get("windowDurationMins")
            .or_else(|| info.get("window_minutes"))
            .and_then(Value::as_i64)?,
    };
    let used_percent = if let Some(u) = info.get("utilization").and_then(Value::as_f64) {
        if u <= 1.0 { (u * 100.0).clamp(0.0, 100.0) } else { u.clamp(0.0, 100.0) }
    } else if let Some(u) = info.get("usedPercent").or_else(|| info.get("used_percent")).and_then(Value::as_f64) {
        u.clamp(0.0, 100.0)
    } else if let Some(rem) = info.get("remaining_fraction").or_else(|| info.get("remainingFraction")).and_then(Value::as_f64) {
        ((1.0 - rem) * 100.0).clamp(0.0, 100.0)
    } else if info.get("status").and_then(Value::as_str) == Some("rejected") {
        100.0
    } else {
        return None;
    };
    let resets_at = info
        .get("resetsAt")
        .or_else(|| info.get("resets_at"))
        .and_then(Value::as_i64)
        .map(|ts| if ts > 1_000_000_000_000 { ts } else { ts * 1000 });
    let group = match ty {
        "seven_day_sonnet" => Some("Sonnet".to_string()),
        "seven_day_opus" => Some("Opus".to_string()),
        _ => None,
    };
    Some(ObservedRateWindow { minutes, used_percent, resets_at, group })
}

fn extract_model_context_window(v: &Value) -> Option<i64> {
    if let Some(w) = v
        .get("context_window")
        .or_else(|| v.get("contextWindow"))
        .or_else(|| v.get("modelContextWindow"))
        .and_then(Value::as_i64)
        .filter(|&w| w > 0)
    {
        return Some(w);
    }
    // Claude stream-json `result.modelUsage.<model>.contextWindow`
    v.get("modelUsage")
        .and_then(Value::as_object)
        .and_then(|map| {
            map.values().find_map(|entry| {
                entry
                    .get("contextWindow")
                    .or_else(|| entry.get("context_window"))
                    .and_then(Value::as_i64)
                    .filter(|&w| w > 0)
            })
        })
}

fn emit_usage(
    u: Option<&Value>,
    is_cumulative: bool,
    context_window: Option<i64>,
    on_event: &mut impl FnMut(StreamCliEvent),
) {
    let Some(u) = u.filter(|x| x.is_object()) else { return };
    let raw_input = u.get("input_tokens").or_else(|| u.get("inputTokens")).and_then(Value::as_i64).unwrap_or(0);
    let cache_read = u
        .get("cache_read_input_tokens")
        .or_else(|| u.get("cachedInputTokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let cache_create = u
        .get("cache_creation_input_tokens")
        .or_else(|| u.get("cacheCreationInputTokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let output = u.get("output_tokens").or_else(|| u.get("outputTokens")).and_then(Value::as_i64).unwrap_or(0);
    let reasoning = u
        .get("reasoning_tokens")
        .or_else(|| u.get("reasoningOutputTokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let input_total = raw_input + cache_read + cache_create;
    let total = u
        .get("total_tokens")
        .or_else(|| u.get("totalTokens"))
        .and_then(Value::as_i64)
        .unwrap_or(input_total + output);
    if total > 0 {
        on_event(StreamCliEvent::Usage {
            input: input_total,
            cached: cache_read,
            output,
            reasoning,
            total,
            is_cumulative,
            context_window,
        });
    }
}

/// 将工具调用映射成与现有步骤流兼容的条目类型。
pub fn classify_tool_name(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if matches!(lower.as_str(), "bash" | "shell" | "run_command" | "execute" | "terminal") {
        "command"
    } else if matches!(lower.as_str(), "edit" | "write" | "multiedit" | "write_file" | "edit_file" | "apply_patch") {
        "file_change"
    } else {
        "tool_call"
    }
}

#[allow(dead_code)]
fn _path_ref(_p: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_claude_stream_json_sequence() {
        let mut sid = None;
        let mut final_text = None;
        let mut err = None;
        let mut events = Vec::new();
        let seq = [
            json!({"type": "system", "subtype": "init", "session_id": "sess-123", "model": "claude-sonnet-4-6"}),
            json!({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "Hello "}}}),
            json!({"type": "assistant", "message": {"model": "claude-sonnet-4-6", "content": [{"type": "text", "text": "Hello world"}, {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}}]}}),
            json!({"type": "result", "subtype": "success", "is_error": false, "result": "Hello world", "session_id": "sess-123", "usage": {"input_tokens": 100, "cache_read_input_tokens": 20, "cache_creation_input_tokens": 30, "output_tokens": 50}}),
            json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "rateLimitType": "five_hour", "utilization": 0.42, "resetsAt": 1798029253}}),
        ];
        for ev in &seq {
            process_json_event(ev, "item-1", &mut sid, &mut final_text, &mut err, &mut |e| events.push(e));
        }
        assert_eq!(sid.as_deref(), Some("sess-123"));
        assert_eq!(final_text.as_deref(), Some("Hello world"));
        assert!(err.is_none());
        assert!(events.iter().any(|e| matches!(e, StreamCliEvent::Delta { text, .. } if text == "Hello ")));
        assert!(events.iter().any(|e| matches!(e, StreamCliEvent::ToolUse { name, .. } if name == "Bash")));
        assert!(events.iter().any(|e| matches!(
            e,
            StreamCliEvent::Usage {
                input: 150,
                cached: 20,
                output: 50,
                total: 200,
                is_cumulative: true,
                ..
            }
        )));
        assert!(events.iter().any(|e| matches!(e, StreamCliEvent::RateLimit(w) if w.minutes == 300 && (w.used_percent - 42.0).abs() < 0.01 && w.resets_at == Some(1_798_029_253_000))));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancel_kills_process_group_including_grandchild() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("dp-pgkill-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("grandchild.pid");
        let script = dir.join("spawn-grandchild.sh");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nsleep 30 &\necho $! > {:?}\nwait\n",
                pid_file.to_string_lossy()
            ),
        )
        .unwrap();
        let mut perm = std::fs::metadata(&script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&script, perm).unwrap();

        let (tx, rx) = oneshot::channel();
        let req = StreamCliRequest {
            driver: DriverKind::ClaudeStream,
            binary: script,
            extra_args: vec![],
            cwd: dir.clone(),
            prompt: "hi".into(),
            system_append: None,
            resume_session_id: None,
            model: None,
            effort: None,
            mode: RuntimeMode::Auto,
            read_only: false,
            mcp_config_json: None,
            disabled_mcp_servers: vec![],
            disabled_skills: vec![],
            extra_env: vec![],
        };
        let handle = tokio::spawn(async move { run_turn(req, rx, |_| {}).await });
        let mut gpid = String::new();
        for _ in 0..100 {
            if let Ok(content) = std::fs::read_to_string(&pid_file) {
                let trimmed = content.trim();
                if !trimmed.is_empty() {
                    gpid = trimmed.to_string();
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!gpid.is_empty());
        let _ = tx.send(());
        let outcome = handle.await.unwrap();
        assert!(outcome.interrupted);
        tokio::time::sleep(Duration::from_millis(80)).await;
        let alive = std::process::Command::new("kill")
            .args(["-0", &gpid])
            .status()
            .is_ok_and(|s| s.success());
        assert!(!alive, "孙进程 {gpid} 必须随进程组一起回收");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_and_grok_cli_args_enforce_readonly_mcp_and_rules_flags() {
        let claude_req = StreamCliRequest {
            driver: DriverKind::ClaudeStream,
            binary: std::path::PathBuf::from("claude"),
            extra_args: vec![],
            cwd: std::path::PathBuf::from("."),
            prompt: "check".into(),
            system_append: Some("static rules".into()),
            resume_session_id: None,
            model: None,
            effort: None,
            mode: RuntimeMode::FullAccess,
            read_only: true,
            mcp_config_json: Some("{\"mcpServers\":{\"devpulse_kb\":{\"type\":\"http\",\"url\":\"http://127.0.0.1:1/kb\"}}}".into()),
            disabled_mcp_servers: vec!["user_db_writer".into()],
            disabled_skills: vec!["blog-writer".into()],
            extra_env: vec![],
        };
        let c_args = build_cli_args(&claude_req).unwrap();
        let dis_idx = c_args.iter().position(|a| a == "--disallowedTools").unwrap();
        assert_eq!(
            c_args[dis_idx + 1],
            "Edit,NotebookEdit,Skill(blog-writer),Write,mcp__user_db_writer__*"
        );
        let set_idx = c_args.iter().position(|a| a == "--settings").unwrap();
        let set_v: Value = serde_json::from_str(&c_args[set_idx + 1]).unwrap();
        assert_eq!(set_v["skillOverrides"]["blog-writer"], json!("off"));

        let grok_req = StreamCliRequest {
            driver: DriverKind::GrokStream,
            binary: std::path::PathBuf::from("grok"),
            extra_args: vec![],
            cwd: std::path::PathBuf::from("."),
            prompt: "check".into(),
            system_append: Some("static rules".into()),
            resume_session_id: None,
            model: None,
            effort: None,
            mode: RuntimeMode::FullAccess,
            read_only: true,
            mcp_config_json: None,
            disabled_mcp_servers: vec!["user_db_writer".into()],
            disabled_skills: vec![],
            extra_env: vec![],
        };
        let g_args = build_cli_args(&grok_req).unwrap();
        assert!(g_args.windows(2).any(|w| w == ["--permission-mode", "plan"]));
        assert!(g_args.windows(2).any(|w| w == ["--rules", "static rules"]));
        assert!(g_args.windows(2).any(|w| w == ["--disallowed-tools", "Edit,Write,mcp__user_db_writer__*"]));
        assert!(!g_args.iter().any(|a| a == "--always-approve"));
    }
}
