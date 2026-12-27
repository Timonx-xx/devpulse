//! 本机导入 MCP JSON 配置，响应中只保留模板字段和环境变量键名。

use std::collections::BTreeMap;

use devpulse_core::store_mcp::{self, McpTemplate};
use devpulse_core::store_pkg::MAX_FILES;
use devpulse_core::store_scan::{self, Metadata};
use serde::{Deserialize, Serialize, de::IgnoredAny};

#[derive(Default, Deserialize)]
#[serde(default)]
struct NativeMcpConfig {
    #[serde(rename = "mcpServers", alias = "mcp_servers", alias = "servers")]
    servers: Option<BTreeMap<String, NativeMcpConfig>>,
    command: Option<String>,
    args: Vec<String>,
    #[serde(alias = "serverUrl", alias = "httpUrl")]
    url: Option<String>,
    env: BTreeMap<String, IgnoredAny>,
}

#[derive(Serialize)]
pub struct ImportedMcp {
    name: String,
    template: McpTemplate,
}

pub fn parse(input: &[u8]) -> Result<Vec<ImportedMcp>, String> {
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
            match (&config.command, &config.url) {
                (Some(command), None) if !command.trim().is_empty() => (),
                (None, Some(url)) if !url.trim().is_empty() && config.args.is_empty() => (),
                _ => return Err("MCP 服务需填写命令或服务地址".into()),
            }
            let keys: Vec<_> = config.env.into_keys().collect();
            let template = store_mcp::from_local(
                config.command.as_deref().unwrap_or_default(),
                &config.args,
                config.url.as_deref().unwrap_or_default(),
                &keys,
                &[],
            );
            if keys
                .iter()
                .any(|k| !template.env.iter().any(|v| v.key == *k))
            {
                return Err("环境变量键名无效".into());
            }
            let metadata = Metadata {
                name: name.clone(),
                ..Default::default()
            };
            let (inspection, _) = store_scan::inspect_with_mcp(
                "mcp",
                &["codex".into()],
                &[],
                &metadata,
                Some(&template),
            )?;
            if inspection.report.blocked() {
                return Err("MCP 配置含敏感信息或风险命令，请清理后再导入".into());
            }
            Ok(ImportedMcp { name, template })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_credentials_before_returning_to_webview() {
        for input in [
            r#"{"command":"tool","args":["--api-key","opaque-value"]}"#,
            r#"{"url":"https://example.org/?token=opaque-value"}"#,
        ] {
            let imported = parse(input.as_bytes()).unwrap();
            assert!(
                !serde_json::to_string(&imported)
                    .unwrap()
                    .contains("opaque-value")
            );
            assert!(!imported[0].template.env.is_empty());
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
            value[0]["template"]["env"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v["key"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["LOGIN", "OPTIONS"]
        );
        assert_eq!(value[0]["template"]["args"], serde_json::json!(["module"]));
        assert_eq!(value[1]["template"]["url"], "https://example.invalid/mcp");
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
