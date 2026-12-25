//! 本机选择的 JSON 文件按大小限制读取，解析和脱敏由 runner 完成。
use devpulse_core::store_pkg::MAX_FILE;
use devpulse_runner::agents::store_mcp_import::{ImportedMcp, parse};
use std::io::Read;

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
