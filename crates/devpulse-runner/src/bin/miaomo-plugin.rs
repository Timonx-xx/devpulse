//! `miaomo-plugin`：标准插件开发者脚手架与签名打包工具。
//!
//! 子命令：
//! - `miaomo-plugin keygen [--out <dir>]`：生成 Ed25519 作者签名密钥对（`author.key` + `author.pub`）
//! - `miaomo-plugin init <slug> [--kind <channel|mcp|kb|hook|acp>] [--dir <dir>]`：生成单文件可运行模板与 `plugin.toml`
//! - `miaomo-plugin scan <dir>`：本地校验 `plugin.toml` 最小权限清单与 `store_scan` 敏感信息静态扫描
//! - `miaomo-plugin pack <dir> --sign <key_file> [--out <file.mpkg>]`：扫描 + 注入 `SIGNATURE.json` + 产出确定性 `.mpkg`
//! - `miaomo-plugin dev <dir> [--data-dir <dir>]`：在开发目录执行进程外 `miaomo/initialize` 握手自检（传入 `--data-dir` 时自动登记 `dev_link`）

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use devpulse_core::Store;
use devpulse_core::crypto::Ed25519Key;
use devpulse_core::plugin_pkg::{
    is_valid_plugin_slug, pack_mpkg_tar_gz, sign_plugin_package, verify_plugin_package,
};
use devpulse_core::store_pkg::Manifest as StoreManifest;
use devpulse_core::store_scan::{self, Metadata, Severity};
use devpulse_runner::mcp_loopback::LoopbackMcpGateway;
use devpulse_runner::plugins::supervisor::{
    DEFAULT_HANDSHAKE_TIMEOUT, ProcessSupervisor, SpawnPluginSpec, check_process_runtime,
};
use devpulse_runner::plugins::{PluginManager, read_plugin_dir_files};
use serde_json::json;

fn usage() -> &'static str {
    "\
用法：
  miaomo-plugin keygen [--out <dir>]
  miaomo-plugin init <slug> [--kind <channel|mcp|kb|hook|acp>] [--dir <target_dir>]
  miaomo-plugin scan <plugin_dir>
  miaomo-plugin pack <plugin_dir> --sign <author.key> [--out <output.mpkg>]
  miaomo-plugin dev <plugin_dir> [--data-dir <miaomo_data_dir>]
"
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!("{}", usage());
        return;
    }
    if let Err(err) = dispatch(&args).await {
        eprintln!("错误：{err}");
        std::process::exit(1);
    }
}

async fn dispatch(args: &[String]) -> Result<(), String> {
    match args[0].as_str() {
        "keygen" => cmd_keygen(&args[1..]),
        "init" => cmd_init(&args[1..]),
        "scan" => cmd_scan(&args[1..]),
        "pack" => cmd_pack(&args[1..]),
        "dev" => cmd_dev(&args[1..]).await,
        other => Err(format!("未知子命令：{other}\n\n{}", usage())),
    }
}

fn cmd_keygen(args: &[String]) -> Result<(), String> {
    let mut out_dir = PathBuf::from(".");
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" | "-o" => {
                i += 1;
                let val = args.get(i).ok_or("`--out` 缺少目录路径")?;
                out_dir = PathBuf::from(val);
            }
            other => return Err(format!("未知参数：{other}")),
        }
        i += 1;
    }
    std::fs::create_dir_all(&out_dir).map_err(|e| format!("创建密钥输出目录失败：{e}"))?;
    let key_path = out_dir.join("author.key");
    let pub_path = out_dir.join("author.pub");
    if key_path.exists() {
        return Err(format!(
            "私钥文件已存在（避免覆盖）：{}",
            key_path.display()
        ));
    }
    let key = Ed25519Key::generate().map_err(|e| e.to_string())?;
    std::fs::write(&key_path, format!("{}\n", key.seed_b64()))
        .map_err(|e| format!("写入私钥失败：{e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
    }
    let pubkey = key.pubkey_b64();
    std::fs::write(&pub_path, format!("{pubkey}\n"))
        .map_err(|e| format!("写入公钥失败：{e}"))?;
    println!("已生成 Ed25519 插件签名密钥对：");
    println!("  私钥（请妥善保管，切勿入库）：{}", key_path.display());
    println!("  公钥指纹（TOFU 固定身份）：{pubkey}");
    Ok(())
}

fn cmd_init(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err("请指定插件 slug，例如：miaomo-plugin init my-dingtalk --kind channel".into());
    }
    let slug = args[0].trim();
    if !is_valid_plugin_slug(slug) {
        return Err("插件 slug 须为 1-64 位小写字母、数字或短横线".into());
    }
    let mut kind = "channel".to_string();
    let mut target_dir: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--kind" | "-k" => {
                i += 1;
                kind = args
                    .get(i)
                    .ok_or("`--kind` 缺少类型（channel|mcp|kb|hook|acp）")?
                    .to_lowercase();
            }
            "--dir" | "-d" => {
                i += 1;
                target_dir = Some(PathBuf::from(
                    args.get(i).ok_or("`--dir` 缺少目标目录")?,
                ));
            }
            other => return Err(format!("未知参数：{other}")),
        }
        i += 1;
    }

    let dir = target_dir.unwrap_or_else(|| PathBuf::from(slug));
    if dir.join("plugin.toml").exists() {
        return Err(format!("目标目录已包含 plugin.toml：{}", dir.display()));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建插件目录失败：{e}"))?;

    let (toml_body, entry_file, entry_body) = generate_template(slug, &kind)?;
    std::fs::write(dir.join("plugin.toml"), toml_body)
        .map_err(|e| format!("写入 plugin.toml 失败：{e}"))?;
    if let Some((rel, content)) = entry_file.zip(entry_body) {
        let dest = dir.join(rel);
        if let Some(p) = dest.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        std::fs::write(&dest, content).map_err(|e| format!("写入入口脚本失败：{e}"))?;
    }

    println!("已初始化 `{kind}` 插件骨架：{}", dir.display());
    println!("下一步：");
    println!("  1. 扫描校验：miaomo-plugin scan {}", dir.display());
    println!("  2. 握手联调：miaomo-plugin dev {}", dir.display());
    println!(
        "  3. 签名打包：miaomo-plugin pack {} --sign author.key",
        dir.display()
    );
    Ok(())
}

fn generate_template(
    slug: &str,
    kind: &str,
) -> Result<(String, Option<&'static str>, Option<String>), String> {
    match kind {
        "channel" => {
            let toml = format!(
                r#"schema_version = 1
slug = "{slug}"
name = "{slug} 渠道插件"
version = "0.1.0"
plugin_api_version = "1.0"
summary = "钉钉 / Webhook 入站提单与脱敏进度卡片"
author = "Plugin Author"
activation_events = ["onChannel:webhook"]

[permissions]
fs = ["plugin_data"]
net = ["oapi.dingtalk.com"]

[[permissions.secrets]]
key = "WEBHOOK_ACCESS_TOKEN"
label = "机器人 Webhook Token"
required = true

[permissions.process]
runtime = "node"
entrypoint = "index.mjs"
args = []

[[contributes.channels]]
id = "webhook"
title = "钉钉 / Webhook"
supports_cards = true
supports_webhook = true

[config_schema.properties.card_prefix]
type = "string"
title = "卡片标题前缀"
default = "[工作台]"
"#
            );
            let js = format!(
                r#"import {{ createInterface }} from "node:readline";

let config = {{ card_prefix: "[工作台]" }};
const rl = createInterface({{ input: process.stdin, crlfDelay: Infinity }});

rl.on("line", (line) => {{
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.method === "miaomo/initialize") {{
    config = {{ ...config, ...(msg.params?.config ?? {{}}) }};
    reply(msg.id, {{ api_version: "1.0", protocol_version: "1.0", capabilities: ["channel-provider"] }});
  }} else if (msg.method === "channel/intake") {{
    const p = msg.params ?? {{}};
    reply(msg.id, {{
      channel_id: "webhook",
      external_ref: String(p.external_ref ?? p.msgId ?? "ref-1"),
      title: String(p.title ?? p.text?.content ?? "群消息提单").slice(0, 120),
      body: String(p.body ?? p.text?.content ?? ""),
      sender_external_id: p.sender_external_id ?? p.senderStaffId ?? null,
      sender_name: p.sender_name ?? p.senderNick ?? "外部同事",
    }});
  }} else if (msg.method === "channel/card_action") {{
    reply(msg.id, msg.params ?? {{}});
  }} else if (msg.method === "channel/render_card" || msg.method === "channel/update_card") {{
    const c = msg.params ?? {{}};
    reply(msg.id, {{
      card_id: c.card_id ?? "{slug}-card-1",
      markdown: `### ${{config.card_prefix}} ${{c.title}}\n状态：${{c.status}}\n${{c.summary}}`,
    }});
  }} else if (msg.id !== undefined) {{
    process.stdout.write(JSON.stringify({{ jsonrpc: "2.0", id: msg.id, error: {{ code: -32601, message: "未知方法" }} }}) + "\n");
  }}
}});

function reply(id, result) {{
  if (id !== undefined && id !== null) {{
    process.stdout.write(JSON.stringify({{ jsonrpc: "2.0", id, result }}) + "\n");
  }}
}}
"#
            );
            Ok((toml, Some("index.mjs"), Some(js)))
        }
        "mcp" => {
            let toml = format!(
                r#"schema_version = 1
slug = "{slug}"
name = "{slug} MCP 工具"
version = "0.1.0"
plugin_api_version = "1.0"
summary = "由宿主回环网关挂载并代注入凭据头的远程只读 MCP 服务"
author = "Plugin Author"

[permissions]
fs = []
net = ["mcp.example.com"]

[[permissions.secrets]]
key = "MCP_API_TOKEN"
label = "MCP 只读访问令牌"
required = true
inject_header = "Authorization"

[[contributes.mcp]]
id = "primary"
title = "{slug} 服务"
transport = "http"
url = "https://mcp.example.com/mcp"
readonly_only = true
env_guard = true
"#
            );
            Ok((toml, None, None))
        }
        "kb" => {
            let toml = format!(
                r#"schema_version = 1
slug = "{slug}"
name = "{slug} 知识库源"
version = "0.1.0"
plugin_api_version = "1.0"
summary = "同步外部知识文档至本机虚拟叠加层 @plugin/{slug}/"
author = "Plugin Author"
activation_events = ["onKbSync:docs", "onCommand:{slug}.sync"]

[permissions]
fs = ["plugin_data"]
net = ["wiki.example.com"]

[[permissions.secrets]]
key = "WIKI_READ_TOKEN"
label = "知识库只读令牌"
required = false

[permissions.process]
runtime = "sh"
entrypoint = "plugin.sh"
args = []

[[contributes.kb_sources]]
id = "docs"
title = "外部知识源"

[[contributes.commands]]
id = "{slug}.sync"
title = "刷新 {slug} 外部文档缓存"

[config_schema.properties.space_key]
type = "string"
title = "知识空间标识"
default = "eng"
"#
            );
            let sh = format!(
                r##"#!/bin/sh
while IFS= read -r line; do
  [ -z "$line" ] && continue
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *"miaomo/initialize"*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"api_version":"1.0","protocol_version":"1.0","capabilities":["kb-source","command"]}}}}\n' "$id"
      ;;
    *"kb/sync"*|*"command/execute"*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"docs":[{{"path":"overview.md","title":"外部架构规范","category":"architecture","body":"# 外部架构规范\\n来自插件 `{slug}` 同步。"}}],"message":"同步完成"}}}}\n' "$id"
      ;;
    *)
      [ -n "$id" ] && printf '{{"jsonrpc":"2.0","id":%s,"error":{{"code":-32601,"message":"unsupported"}}}}\n' "$id"
      ;;
  esac
done
"##
            );
            Ok((toml, Some("plugin.sh"), Some(sh)))
        }
        "hook" => {
            let toml = format!(
                r#"schema_version = 1
slug = "{slug}"
name = "{slug} 提交门禁钩子"
version = "0.1.0"
plugin_api_version = "1.0"
summary = "提交前校验改动说明（单次 oneshot 退出码协议）"
author = "Plugin Author"

[permissions]
fs = ["plugin_data", "workspace_read"]
net = []

[permissions.process]
runtime = "sh"
entrypoint = "hook.sh"
args = []

[[contributes.hooks]]
event = "before_commit"
protocol = "oneshot"
timeout_ms = 2000
"#
            );
            let sh = r#"#!/bin/sh
payload=$(cat)
case "$payload" in
  *"WIP"*)
    printf '{"status":"block","action":"deny","message":"提交信息包含 WIP，请整理后再提交"}\n'
    exit 2
    ;;
  *)
    printf '{"status":"pass","action":"pass"}\n'
    exit 0
    ;;
esac
"#
            .to_string();
            Ok((toml, Some("hook.sh"), Some(sh)))
        }
        "acp" => {
            let toml = format!(
                r#"schema_version = 1
slug = "{slug}"
name = "{slug} Agent 布局声明"
version = "0.1.0"
plugin_api_version = "1.0"
summary = "纯声明接入兼容 ACP 协议的本机 CLI Agent"
author = "Plugin Author"

[permissions]
fs = []
net = []

[permissions.process]
runtime = "external"
entrypoint = "{slug}-cli"
args = ["acp"]

[[contributes.agents]]
id = "{slug}"
name = "{slug} Agent"
driver = "acp"
command = "{slug}-cli"
args = ["acp"]
rule_dir = ".{slug}/rules"
skills_dir = ".{slug}/skills"
"#
            );
            Ok((toml, None, None))
        }
        other => Err(format!(
            "不支持的模板类型 `{other}`（可选：channel | mcp | kb | hook | acp）"
        )),
    }
}

fn scan_directory(dir: &Path) -> Result<(devpulse_core::plugin_pkg::VerifiedPluginPackage, Vec<devpulse_core::store_pkg::PkgFile>, store_scan::ScanReport), String> {
    let files = read_plugin_dir_files(dir)?;
    let verified = verify_plugin_package(&files, None, true)?;
    let mut blobs = Vec::with_capacity(files.len());
    for f in &files {
        use base64::Engine as _;
        let b = base64::engine::general_purpose::STANDARD
            .decode(&f.content)
            .map_err(|_| format!("文件编码无效：{}", f.path))?;
        blobs.push(b);
    }
    let meta = Metadata {
        name: verified.manifest.name.clone(),
        summary: verified.manifest.summary.clone(),
        slug: verified.manifest.slug.clone(),
        changelog: String::new(),
    };
    let synth = StoreManifest {
        agents: vec!["all".into()],
        files: verified.files.clone(),
        format: 1,
        kind: "plugin".into(),
        mcp: None,
        plugin: Some(verified.summary_meta()),
    };
    let report = store_scan::scan(&meta, Some((&synth, &blobs)));
    Ok((verified, files, report))
}

fn cmd_scan(args: &[String]) -> Result<(), String> {
    let dir_str = args.first().ok_or("请提供要扫描的插件目录")?;
    let dir = Path::new(dir_str);
    let (verified, files, report) = scan_directory(dir)?;
    println!(
        "清单校验通过：{} ({} v{}, API {})",
        verified.manifest.name,
        verified.manifest.slug,
        verified.manifest.version,
        verified.manifest.plugin_api_version
    );
    println!("  文件数：{} · JCS 摘要：{}", files.len(), verified.jcs_digest);
    println!("  扩展能力：{}", verified.capabilities().join(", "));
    for f in &report.findings {
        let tag = match f.severity {
            Severity::Block => "[拦截]",
            Severity::Warning => "[警告]",
        };
        println!("  {tag} {} ({}): {}", f.location, f.code, f.message);
    }
    if report.blocked() {
        return Err("静态安全扫描存在阻断项，请修复后再打包".into());
    }
    println!("静态安全扫描通过（0 阻断项）。");
    Ok(())
}

fn cmd_pack(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err("用法：miaomo-plugin pack <plugin_dir> --sign <author.key> [--out <output.mpkg>]".into());
    }
    let dir = Path::new(&args[0]);
    let mut key_file: Option<PathBuf> = None;
    let mut out_file: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--sign" | "-s" => {
                i += 1;
                key_file = Some(PathBuf::from(
                    args.get(i).ok_or("`--sign` 缺少私钥文件路径")?,
                ));
            }
            "--out" | "-o" => {
                i += 1;
                out_file = Some(PathBuf::from(
                    args.get(i).ok_or("`--out` 缺少输出 .mpkg 路径")?,
                ));
            }
            other => return Err(format!("未知参数：{other}")),
        }
        i += 1;
    }
    let key_path = key_file.ok_or("打包发布版 `.mpkg` 必须通过 `--sign <author.key>` 指定 Ed25519 私钥")?;
    let seed_raw = std::fs::read_to_string(&key_path)
        .map_err(|e| format!("读取签名私钥 {} 失败：{e}", key_path.display()))?;
    let signing_key = Ed25519Key::from_seed_b64(seed_raw.trim())
        .map_err(|e| format!("解析签名私钥失败：{e}"))?;

    let (_, raw_files, report) = scan_directory(dir)?;
    if report.blocked() {
        let msg = report
            .findings
            .iter()
            .find(|f| f.severity == Severity::Block)
            .map(|f| format!("{}：{}", f.location, f.message))
            .unwrap_or_else(|| "命中敏感信息拦截".into());
        return Err(format!("静态扫描未通过，已拒绝签名打包（{msg}）"));
    }

    let (verified, signed_files) = sign_plugin_package(&raw_files, &signing_key)?;
    let archive_bytes = pack_mpkg_tar_gz(&signed_files)?;
    let dest = out_file.unwrap_or_else(|| {
        PathBuf::from(format!(
            "{}-{}.mpkg",
            verified.manifest.slug, verified.manifest.version
        ))
    });
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建输出目录失败：{e}"))?;
    }
    std::fs::write(&dest, &archive_bytes)
        .map_err(|e| format!("写入 {} 失败：{e}", dest.display()))?;

    println!("已签名并生成插件包：{}", dest.display());
    println!("  体积：{} 字节", archive_bytes.len());
    println!("  JCS 摘要：{}", verified.jcs_digest);
    println!("  作者公钥：{}", signing_key.pubkey_b64());
    Ok(())
}

async fn cmd_dev(args: &[String]) -> Result<(), String> {
    let dir_str = args.first().ok_or("请提供本地插件开发目录")?;
    let dir = Path::new(dir_str)
        .canonicalize()
        .map_err(|e| format!("无法访问开发目录：{e}"))?;
    let mut data_dir: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--data-dir" => {
                i += 1;
                data_dir = Some(PathBuf::from(
                    args.get(i).ok_or("`--data-dir` 缺少路径")?,
                ));
            }
            other => return Err(format!("未知参数：{other}")),
        }
        i += 1;
    }

    let (verified, _, report) = scan_directory(&dir)?;
    if report.blocked() {
        return Err("开发目录命中敏感扫描阻断项，请清理硬编码密钥后再挂载".into());
    }
    println!(
        "开发目录校验通过：{} ({} v{})",
        verified.manifest.name, verified.manifest.slug, verified.manifest.version
    );

    if let Some(ref ddir) = data_dir {
        std::fs::create_dir_all(ddir).map_err(|e| e.to_string())?;
        let store = Store::open(devpulse_runner::storage::resolve_db_path(&ddir))
            .map_err(|e| e.to_string())?;
        let store_arc = std::sync::Arc::new(std::sync::Mutex::new(store));
        let gw = LoopbackMcpGateway::new_ephemeral();
        let mgr = PluginManager::new(store_arc, ddir.clone(), gw, None);
        mgr.set_developer_mode(true)?;
        let outcome = mgr.link_dev_dir(&dir, true).await?;
        println!(
            "已在数据目录 {} 挂载 dev_link：{}",
            ddir.display(),
            outcome.record.slug
        );
    }

    if let Some(ref proc) = verified.manifest.permissions.process {
        let rt = check_process_runtime(proc);
        if !rt.available {
            println!(
                "提示：本机尚未检测到运行环境 `{}`（{}），跳过子进程握手自检。",
                proc.runtime,
                rt.hint.unwrap_or_default()
            );
            return Ok(());
        }
        let is_oneshot_only = !verified.manifest.contributes.hooks.is_empty()
            && verified
                .manifest
                .contributes
                .hooks
                .iter()
                .all(|h| h.protocol == "oneshot")
            && verified.manifest.contributes.channels.is_empty()
            && verified.manifest.contributes.kb_sources.is_empty()
            && verified.manifest.contributes.commands.is_empty();
        if is_oneshot_only {
            println!("插件采用单次 `oneshot` 钩子协议，无需常驻 JSON-RPC 握手，就绪可用。");
            return Ok(());
        }
        let temp_data = tempfile::tempdir().map_err(|e| e.to_string())?;
        let secrets = BTreeMap::new();
        let cfg = json!({});
        let spec = SpawnPluginSpec {
            manifest: &verified.manifest,
            install_dir: &dir,
            plugin_data_dir: temp_data.path(),
            task_workspace: None,
            granted_fs: &verified.manifest.permissions.fs,
            injected_secrets: &secrets,
            config: &cfg,
            skip_miaomo_handshake: false,
        };
        let sup = ProcessSupervisor::spawn(spec, None, DEFAULT_HANDSHAKE_TIMEOUT)
            .await
            .map_err(|e| format!("miaomo/initialize 握手自检失败：{e}"))?;
        let _ = tokio::time::timeout(Duration::from_secs(2), sup.shutdown()).await;
        println!("进程外 `miaomo/initialize` 握手自检成功！");
    } else {
        println!("纯声明式插件（无子进程），清单已就绪。");
    }
    Ok(())
}
