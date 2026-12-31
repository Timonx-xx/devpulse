//! `miaomo-plugin-sdk`：轻量无额外网络依赖的 Rust 进程外插件 SDK。
//!
//! 仅依赖 `serde` + `serde_json` 与标准库 `BufRead` / `Write`，零异步运行时绑定，
//! 方便外部开发者编译极小单二进制插件（支持常驻/懒启动 `stdio` JSON-RPC 2.0 与单次 `oneshot` 退出码钩子协议）。

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const PLUGIN_API_VERSION: &str = "1.0";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct InitializeParams {
    #[serde(alias = "plugin_api_version")]
    pub api_version: String,
    #[serde(alias = "plugin_slug")]
    pub slug: String,
    #[serde(alias = "plugin_data_dir")]
    pub data_dir: String,
    pub config: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitializeResult {
    pub api_version: String,
    pub protocol_version: String,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KbSyncParams {
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub config: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KbSyncDoc {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub covers: Vec<String>,
    #[serde(alias = "markdown")]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KbSyncResponse {
    pub docs: Vec<KbSyncDoc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookInvokeParams {
    pub event: String,
    #[serde(default)]
    pub payload: Value,
    #[serde(default)]
    pub config: Value,
}

/// 4 个轻量钩子挂载点的标准决策返回。
/// 注意：`on_approval_request` 严禁自动放行，任何 `"allow"` 均会被宿主钳制为 `"pass"`。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HookDecision {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additional_context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacted_text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_patterns: Vec<String>,
}

impl HookDecision {
    pub fn pass() -> Self {
        Self {
            action: Some("pass".into()),
            status: Some("pass".into()),
            ..Default::default()
        }
    }

    pub fn block_gate(message: impl Into<String>) -> Self {
        let msg = message.into();
        Self {
            action: Some("deny".into()),
            status: Some("block".into()),
            reason: Some(msg.clone()),
            message: Some(msg),
            ..Default::default()
        }
    }

    pub fn deny_approval(reason: impl Into<String>) -> Self {
        Self {
            action: Some("deny".into()),
            reason: Some(reason.into()),
            ..Default::default()
        }
    }

    pub fn is_blocking(&self) -> bool {
        self.status.as_deref() == Some("block") || self.action.as_deref() == Some("deny")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelIntakePayload {
    pub channel_id: String,
    pub external_ref: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_external_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_dispatch_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelCardActionPayload {
    pub channel_id: String,
    #[serde(default)]
    pub capsule_id: Option<String>,
    #[serde(default)]
    pub external_ref: Option<String>,
    pub action: String,
    #[serde(default)]
    pub actor_external_id: Option<String>,
    #[serde(default)]
    pub actor_user_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutboundCardPayload {
    pub channel_id: String,
    #[serde(default)]
    pub card_id: Option<String>,
    pub status: String,
    pub title: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandExecuteParams {
    pub command_id: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub config: Value,
}

#[derive(Debug, Clone)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

impl RpcError {
    pub fn method_not_found(method: &str) -> Self {
        Self {
            code: -32601,
            message: format!("插件未实现方法：{method}"),
        }
    }

    pub fn invalid_params(msg: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: msg.into(),
        }
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self {
            code: -32000,
            message: msg.into(),
        }
    }
}

/// 标准插件处理器 Trait：按需覆盖本插件在 `plugin.toml` 中声明的扩展能力。
pub trait PluginHandler {
    fn capabilities(&self) -> Vec<String> {
        Vec::new()
    }

    fn on_initialize(&mut self, _params: &InitializeParams) -> Result<(), RpcError> {
        Ok(())
    }

    fn sync_kb(&mut self, _params: KbSyncParams) -> Result<KbSyncResponse, RpcError> {
        Err(RpcError::method_not_found("kb/sync"))
    }

    fn invoke_hook(&mut self, _params: HookInvokeParams) -> Result<HookDecision, RpcError> {
        Err(RpcError::method_not_found("hook/invoke"))
    }

    fn normalize_channel_intake(
        &mut self,
        raw: Value,
    ) -> Result<ChannelIntakePayload, RpcError> {
        serde_json::from_value(raw).map_err(|e| RpcError::invalid_params(e.to_string()))
    }

    fn on_channel_card_action(
        &mut self,
        raw: Value,
    ) -> Result<ChannelCardActionPayload, RpcError> {
        serde_json::from_value(raw).map_err(|e| RpcError::invalid_params(e.to_string()))
    }

    fn render_channel_card(&mut self, _card: OutboundCardPayload) -> Result<Value, RpcError> {
        Err(RpcError::method_not_found("channel/render_card"))
    }

    fn update_channel_card(&mut self, card: OutboundCardPayload) -> Result<Value, RpcError> {
        self.render_channel_card(card)
    }

    fn execute_command(&mut self, _params: CommandExecuteParams) -> Result<Value, RpcError> {
        Err(RpcError::method_not_found("command/execute"))
    }

    fn custom_method(&mut self, method: &str, _params: Value) -> Result<Value, RpcError> {
        Err(RpcError::method_not_found(method))
    }
}

/// 读取由宿主注入当前插件进程的专属凭据槽位（与 `[[permissions.secrets]]` 对应）。
pub fn secret_slot(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|s| !s.is_empty())
}

/// 在标准输入输出上运行 `stdio` JSON-RPC 2.0 事件循环。
pub fn run_stdio_loop<H: PluginHandler>(handler: &mut H) -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    run_stdio_loop_with_io(&mut reader, &mut writer, handler)
}

/// 可注入读写流的 JSON-RPC 2.0 事件循环（方便单元测试）。
pub fn run_stdio_loop_with_io<R: BufRead, W: Write, H: PluginHandler>(
    reader: &mut R,
    writer: &mut W,
    handler: &mut H,
) -> io::Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(_) => {
                let err_frame = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": "无效的 JSON 帧" }
                });
                writeln!(writer, "{err_frame}")?;
                writer.flush()?;
                continue;
            }
        };

        let id = parsed.get("id").cloned();
        let Some(method) = parsed.get("method").and_then(Value::as_str) else {
            continue;
        };
        let params = parsed.get("params").cloned().unwrap_or_else(|| json!({}));

        let outcome = dispatch_rpc(handler, method, params);
        if let Some(req_id) = id {
            let resp = match outcome {
                Ok(result) => json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": result,
                }),
                Err(err) => json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {
                        "code": err.code,
                        "message": err.message,
                    }
                }),
            };
            writeln!(writer, "{resp}")?;
            writer.flush()?;
        }
    }
    Ok(())
}

fn dispatch_rpc<H: PluginHandler>(
    handler: &mut H,
    method: &str,
    params: Value,
) -> Result<Value, RpcError> {
    match method {
        "miaomo/initialize" | "devpulse/initialize" => {
            let p: InitializeParams = serde_json::from_value(params)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            handler.on_initialize(&p)?;
            let res = InitializeResult {
                api_version: PLUGIN_API_VERSION.to_string(),
                protocol_version: PLUGIN_API_VERSION.to_string(),
                capabilities: handler.capabilities(),
            };
            serde_json::to_value(res).map_err(|e| RpcError::internal(e.to_string()))
        }
        "kb/sync" => {
            let p: KbSyncParams = serde_json::from_value(params)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            let res = handler.sync_kb(p)?;
            serde_json::to_value(res).map_err(|e| RpcError::internal(e.to_string()))
        }
        "hook/invoke" => {
            let p: HookInvokeParams = serde_json::from_value(params)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            let res = handler.invoke_hook(p)?;
            serde_json::to_value(res).map_err(|e| RpcError::internal(e.to_string()))
        }
        "channel/intake" => {
            let res = handler.normalize_channel_intake(params)?;
            serde_json::to_value(res).map_err(|e| RpcError::internal(e.to_string()))
        }
        "channel/card_action" => {
            let res = handler.on_channel_card_action(params)?;
            serde_json::to_value(res).map_err(|e| RpcError::internal(e.to_string()))
        }
        "channel/render_card" => {
            let p: OutboundCardPayload = serde_json::from_value(params)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            handler.render_channel_card(p)
        }
        "channel/update_card" => {
            let p: OutboundCardPayload = serde_json::from_value(params)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            handler.update_channel_card(p)
        }
        "command/execute" => {
            let p: CommandExecuteParams = serde_json::from_value(params)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            handler.execute_command(p)
        }
        other => handler.custom_method(other, params),
    }
}

/// 运行单次 `oneshot` 钩子协议（返回建议进程退出码：`0` 放行，`2` 确定性拦截）。
pub fn run_oneshot_hook_with_io<R: BufRead, W: Write, F>(
    reader: &mut R,
    writer: &mut W,
    mut f: F,
) -> io::Result<i32>
where
    F: FnMut(BTreeMap<String, Value>) -> HookDecision,
{
    let mut buf = String::new();
    reader.read_to_string(&mut buf)?;
    let input: BTreeMap<String, Value> = if buf.trim().is_empty() {
        BTreeMap::new()
    } else {
        serde_json::from_str(buf.trim())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
    };
    let decision = f(input);
    let code = if decision.is_blocking() { 2 } else { 0 };
    let serialized = serde_json::to_string(&decision)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    writeln!(writer, "{serialized}")?;
    writer.flush()?;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct DemoPlugin {
        initialized_slug: String,
    }

    impl PluginHandler for DemoPlugin {
        fn capabilities(&self) -> Vec<String> {
            vec!["kb-source".into(), "task-hook".into()]
        }

        fn on_initialize(&mut self, params: &InitializeParams) -> Result<(), RpcError> {
            self.initialized_slug = params.slug.clone();
            Ok(())
        }

        fn sync_kb(&mut self, _params: KbSyncParams) -> Result<KbSyncResponse, RpcError> {
            Ok(KbSyncResponse {
                docs: vec![KbSyncDoc {
                    path: "arch.md".into(),
                    title: Some("架构速览".into()),
                    category: Some("architecture".into()),
                    tags: vec!["sdk".into()],
                    covers: vec![],
                    body: "# 架构速览\n由 Rust SDK 产出。".into(),
                    source_url: None,
                    updated_at: Some(1_700_000_000_000),
                }],
            })
        }

        fn invoke_hook(&mut self, params: HookInvokeParams) -> Result<HookDecision, RpcError> {
            if params.event == "before_commit" {
                Ok(HookDecision::block_gate("缺少变更单号"))
            } else {
                Ok(HookDecision::pass())
            }
        }
    }

    #[test]
    fn stdio_jsonrpc_loop_handles_handshake_kb_and_hooks() {
        let input = [
            r#"{"jsonrpc":"2.0","id":1,"method":"miaomo/initialize","params":{"plugin_api_version":"1.0","slug":"demo-rs","data_dir":"/tmp/d","config":{}}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"kb/sync","params":{"project_id":"p1","config":{}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"hook/invoke","params":{"event":"before_commit","payload":{}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"unknown/method","params":{}}"#,
        ]
        .join("\n")
            + "\n";

        let mut reader = Cursor::new(input.into_bytes());
        let mut out = Vec::new();
        let mut plugin = DemoPlugin {
            initialized_slug: String::new(),
        };

        run_stdio_loop_with_io(&mut reader, &mut out, &mut plugin).unwrap();
        assert_eq!(plugin.initialized_slug, "demo-rs");

        let lines: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0]["result"]["protocol_version"], "1.0");
        assert_eq!(lines[1]["result"]["docs"][0]["path"], "arch.md");
        assert_eq!(lines[2]["result"]["status"], "block");
        assert_eq!(lines[3]["error"]["code"], -32601);
    }

    #[test]
    fn oneshot_hook_returns_exit_code_2_on_block() {
        let mut reader = Cursor::new(br#"{"event":"before_commit"}"#.to_vec());
        let mut out = Vec::new();
        let code = run_oneshot_hook_with_io(&mut reader, &mut out, |_| {
            HookDecision::block_gate("检测到违规提交")
        })
        .unwrap();
        assert_eq!(code, 2);
        let parsed: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed["status"], "block");
    }
}
