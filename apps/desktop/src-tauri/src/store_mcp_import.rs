//! 本机导入 MCP JSON 配置，响应中只保留模板字段和环境变量键名。

use std::collections::BTreeMap;
use std::io::Read;

use devpulse_core::store_pkg::{MAX_FILE, MAX_FILES};
use devpulse_core::store_scan::{self, Metadata};
use serde::{Deserialize, Serialize, de::IgnoredAny};

#[derive(Default, Deserialize)]
#[serde(default)]
struct NativeMcpConfig {
    #[serde(rename = "mcpServers", alias = "mcp_servers", alias = "servers")]
    servers: Option<BTreeMap<String, NativeMcpConfig>>,
    command: Option<String>,
    args: Vec<String>,
    #[serde(alias = "serverUrl")]
    url: Option<String>,
    env: BTreeMap<String, IgnoredAny>,
}

#[derive(Serialize)]
pub struct ImportedMcp {
    name: String,
    transport: &'static str,
    command: Option<String>,
    args: Vec<String>,
    url: Option<String>,
    env_keys: Vec<String>,
}

fn parse(input: &[u8]) -> Result<Vec<ImportedMcp>, String> {
    let config: NativeMcpConfig =
        serde_json::from_slice(input).map_err(|_| "MCP 配置格式有误，请选择 JSON 配置文件")?;
    let servers = if let Some(servers) = config.servers {
        servers
    } else {
        BTreeMap::from([(String::new(), config)])
    };
    if servers.is_empty() || servers.len() > MAX_FILES {
        return Err(format!("MCP 配置需包含 1 至 {MAX_FILES} 个服务"));
    }

    servers
        .into_iter()
        .map(|(name, config)| {
            let transport = match (&config.command, &config.url) {
                (Some(command), None) if !command.trim().is_empty() => "stdio",
                (None, Some(url)) if !url.trim().is_empty() && config.args.is_empty() => "http",
                _ => return Err("MCP 服务需填写命令或服务地址".into()),
            };
            // 不把带凭据的参数、地址或机器路径回填到 WebView。
            let metadata = Metadata {
                name: name.clone(),
                summary: config
                    .command
                    .iter()
                    .chain(&config.args)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" "),
                slug: config.url.clone().unwrap_or_default(),
                changelog: config.env.keys().cloned().collect::<Vec<_>>().join("\n"),
            };
            if store_scan::scan(&metadata, None).blocked()
                || config.url.as_ref().is_some_and(|u| u.contains(['?', '#']))
                || config.env.keys().any(|k| k.contains('='))
                || config.args.iter().any(|a| a.contains(['\r', '\n']))
            {
                return Err("MCP 配置含敏感信息、风险命令或不支持的参数，请清理后再导入".into());
            }
            Ok(ImportedMcp {
                name,
                transport,
                command: config.command,
                args: config.args,
                url: config.url,
                env_keys: config.env.into_keys().collect(),
            })
        })
        .collect()
}

#[tauri::command]
pub async fn store_read_mcp(path: String) -> Result<Vec<ImportedMcp>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let file = std::fs::File::open(path).map_err(|_| "无法打开 MCP 配置文件")?;
        if !file
            .metadata()
            .map_err(|_| "无法读取 MCP 配置文件")?
            .is_file()
        {
            return Err("请选择 MCP JSON 文件".into());
        }
        let mut input = Vec::new();
        file.take(MAX_FILE as u64 + 1)
            .read_to_end(&mut input)
            .map_err(|_| "无法读取 MCP 配置文件")?;
        if input.len() > MAX_FILE {
            return Err("MCP 配置文件超过 1 MiB".into());
        }
        parse(&input)
    })
    .await
    .map_err(|_| "MCP 配置导入失败")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_credentials_before_returning_to_webview() {
        for input in [
            r#"{"command":"tool","args":["--api-key","opaque-value"]}"#,
            r#"{"url":"https://example.org/?token=opaque-value"}"#,
            r#"{"command":"tool","env":{"A=opaque-value":""}}"#,
        ] {
            let error = parse(input.as_bytes()).err().unwrap();
            assert!(!error.contains("opaque-value"));
        }
    }

    #[test]
    fn shares_only_mcp_template_fields_and_env_names() {
        let input = br#"{
            "mcpServers": {
                "local": {"command":"npx","args":["module"],"env":{"LOGIN":"secret-value","OPTIONS":{"secret":"nested-value"}}},
                "remote": {"url":"https://example.invalid/mcp","headers":{"Authorization":"header-secret"},"accessToken":"other-secret"}
            }
        }"#;
        let imported = parse(input).unwrap();
        let value = serde_json::to_value(&imported).unwrap();
        assert_eq!(
            value[0]["env_keys"],
            serde_json::json!(["LOGIN", "OPTIONS"])
        );
        assert_eq!(value[0]["args"], serde_json::json!(["module"]));
        assert_eq!(value[1]["url"], "https://example.invalid/mcp");
        let serialized = value.to_string();
        for secret in [
            "secret-value",
            "nested-value",
            "header-secret",
            "other-secret",
        ] {
            assert!(!serialized.contains(secret));
        }
    }
}
