//! 上架仅接受单个模板，禁止原生配置、环境变量值和请求头。
use serde::Deserialize;
use std::collections::HashSet;

#[derive(Deserialize)]
#[serde(tag = "transport", rename_all = "lowercase", deny_unknown_fields)]
enum Template {
    Stdio {
        command: String,
        args: Vec<String>,
        env_keys: Vec<String>,
    },
    Http {
        url: String,
        env_keys: Vec<String>,
    },
}

/// 将分散在 JSON 数组里的参数还原，供共享扫描器识别跨参数的凭据和命令。
pub(crate) fn scan_input(text: &str) -> Result<String, String> {
    let template: Template = serde_json::from_str(text)
        .map_err(|_| "MCP 模板格式无效，只允许命令与参数或 HTTP 地址，以及环境变量键名")?;
    let plain = |s: &str| !s.chars().any(char::is_control);
    let (mut input, keys) = match template {
        Template::Stdio {
            command,
            args,
            env_keys,
        } => {
            if command.trim().is_empty() || !plain(&command) || args.iter().any(|a| !plain(a)) {
                return Err("请填写启动命令，参数中不能有控制字符".into());
            }
            (
                std::iter::once(command)
                    .chain(args)
                    .collect::<Vec<_>>()
                    .join(" "),
                env_keys,
            )
        }
        Template::Http { url, env_keys } => {
            let host = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))
                .and_then(|s| s.split('/').next())
                .unwrap_or_default();
            if host.is_empty()
                || host.contains('@')
                || url.contains(['?', '#', '\\'])
                || !plain(&url)
                || url.contains(char::is_whitespace)
            {
                return Err("请填写不含身份信息、查询参数和片段的 HTTP(S) 地址".into());
            }
            (url, env_keys)
        }
    };
    let mut seen = HashSet::new();
    for key in &keys {
        if key.is_empty()
            || key.starts_with(|c: char| c.is_ascii_digit())
            || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            || !seen.insert(key)
        {
            return Err("环境变量只填不重复的键名，不能填写值".into());
        }
        input.push('\n');
        input.push_str(key);
    }
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{store_pkg::PkgFile, store_scan::inspect};

    #[test]
    fn rejects_native_values_and_scans_decoded_arguments() {
        for invalid in [
            r#""env":{"A":"value"}"#,
            r#""env_keys":["A=value"]"#,
            r#""env_keys":[],"headers":{}"#,
            r#""env_keys":["A","A"]"#,
        ] {
            assert!(
                scan_input(&format!(
                    r#"{{"transport":"stdio","command":"tool","args":[],{invalid}}}"#
                ))
                .is_err()
            );
        }
        for (command, args, blocked) in [
            ("npx", r#"["-y","example"]"#, false),
            ("tool", r#"["--token","opaque-value"]"#, true),
            ("rm", r#"["-rf","\u002f"]"#, true),
        ] {
            let json = format!(
                r#"{{"transport":"stdio","command":"{command}","args":{args},"env_keys":["API_KEY"]}}"#
            );
            let file = PkgFile::new("mcp.json".into(), json.as_bytes(), false);
            let report = inspect("mcp", &["codex".into()], &[file], &Default::default())
                .unwrap()
                .0
                .report;
            assert_eq!(report.blocked(), blocked, "{command}");
        }
    }
}
