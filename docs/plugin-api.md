---
title: 轻量标准插件开发与打包指南
category: guide
tags: [plugin, sdk, mpkg, channel, mcp, hook, kb]
summary: 10 分钟用 miaomo-plugin CLI 与 @miaomo/plugin-sdk 开发、本地热重载、签名打包并上架进程外标准插件。
---

# 轻量标准插件开发指南（Plugin API v1.0）

工作台内置**轻量进程外标准插件基座**，在保持「单人零中心、不搬代码、复用本机官方登录、上下文精简」的前提下，把 5 类扩展能力统一为单一 `.mpkg` 插件包契约：

| 扩展能力 | `plugin.toml` 声明段 | 协议与运行边界 |
| :--- | :--- | :--- |
| **Agent 驱动** | `[[contributes.agents]]` | 标准 ACP (`stdio` JSON-RPC) 或纯声明目录映射（`driver = "layout"`） |
| **消息渠道** | `[[contributes.channels]]` | `channel/intake`、`channel/card_action`、`channel/render_card` / `update_card` |
| **MCP 工具** | `[[contributes.mcp]]` | 挂载至本机回环网关 `/mcp/plugin/<16hex>`，支持请求头凭据代注入、`readonly_only` 与 `env_guard` 防穿透 `prod` |
| **外部知识库源** | `[[contributes.kb_sources]]` | `kb/sync` 写入本机虚拟叠加层 `@plugin/<slug>/*.md`（不污染 Git 仓库与同步日志） |
| **任务钩子** | `[[contributes.hooks]]` | `before_turn_start`、`on_approval_request`（仅限收紧）、`before_commit` / `before_merge`、`before_outbound_share` |

> **Token 预算保护**：单轮所有插件（`@plugin/<slug>/*.md` + `before_turn_start`）合计动态注入硬封顶 **≤ 1,200 Token**，超出部分自动降级为 1 行路径索引按需读取；协作胶囊 `plugin_refs` 仅携带无密钥指针（整体瘦身预算 ≤ 2 KiB）。

---

## 一、10 分钟快速上手（`init → dev → scan → pack`）

> **获取 `miaomo-plugin` CLI**：可直接从 [GitHub Releases](https://github.com/Timonx-xx/miaomo/releases/latest) 下载对应平台预编译二进制（`miaomo-plugin-macos-aarch64`、`miaomo-plugin-macos-x86_64`、`miaomo-plugin-windows-x86_64.exe`、`miaomo-plugin-linux-x86_64-musl`、`miaomo-plugin-linux-aarch64-musl`），重命名为 `miaomo-plugin` 并加入 `PATH`；也可在源码仓库内用 `cargo run -p devpulse-runner --bin miaomo-plugin -- <命令>` 运行。

### 1. 生成作者签名密钥对（首次一次）
```bash
miaomo-plugin keygen --out ~/.miaomo/keys
# 产出 author.key（32B Ed25519 私钥种子，请妥善保管）与 author.pub（公钥指纹）
```

### 2. 初始化插件模板
支持 5 种单文件模板：`channel`（含钉钉/Webhook 样板）、`mcp`、`kb`、`hook`、`acp`：
```bash
miaomo-plugin init my-dingtalk --kind channel
```

### 3. 本地免打包热重载联调
在桌面端打开 **「设置 → 插件 → 开发者模式」**，点击「挂载本地开发目录」选择 `./my-dingtalk`（或运行 `miaomo-plugin dev ./my-dingtalk` 自检握手）。修改代码后点击插件卡片上的 **「热重载」** 立即生效。

### 4. 静态扫描与签名打包 `.mpkg`
```bash
miaomo-plugin scan ./my-dingtalk
miaomo-plugin pack ./my-dingtalk --sign ~/.miaomo/keys/author.key
# 产出确定性签名的 my-dingtalk-0.1.0.mpkg（上限 ≤ 15 MiB）
```
生成的 `.mpkg` 可直接在「设置 → 插件」导入、放入 GitHub Release 供 HTTPS 直装，或在团队「共享中心 → 上架 → 插件」发布。
> **团队 HTTP 渠道入站校验**：调用 Hub `POST /api/plugins/channels/{slug}/{intake,card-action}` 时，对应 `slug` 必须已在团队共享中心上架启用、未触发安全风险停用、作用域匹配目标项目且清单声明 `channel-provider` 能力，否则 Hub 将返回 `404` / `403` 拦截。

---

## 二、`plugin.toml` 清单与权限模型

```toml
schema_version = 1
slug = "my-dingtalk"
name = "钉钉群机器人"
version = "0.1.0"
plugin_api_version = "1.0"
summary = "钉钉群 Webhook 提单与脱敏进度卡片"
author = "Acme DevInfra"

[permissions]
fs = ["plugin_data"]             # 可选: plugin_data | workspace_read | workspace_write
net = ["oapi.dingtalk.com"]      # 显式出站域名清单

[[permissions.secrets]]
key = "DINGTALK_TOKEN"           # 仅声明槽位名，严禁夹带真实密钥值（否则静态扫描直接拦截）
label = "钉钉机器人 Token"
required = true
# inject_header = "Authorization" # HTTP MCP 可选：由宿主网关代注入请求头，零明文进子进程

[permissions.process]
runtime = "node"                 # node | python3 | sh | binary
entrypoint = "index.mjs"
args = []

[[contributes.channels]]
id = "dingtalk"
title = "钉钉"
supports_cards = true
supports_webhook = true

[config_schema.properties.default_project]
type = "string"                  # string | number | integer | boolean（含 enum 下拉）
title = "默认项目"
default = ""
```

- **系统凭据库隔离**：所有 `[[permissions.secrets]]` 密钥仅保存在系统凭据库（macOS 钥匙串 / Windows 凭据管理器 / Linux Secret Service），绝不落入 SQLite、`change_log` 或备份包。
- **纯净子进程环境**：`ProcessSupervisor` 启动插件前强制 `env_clear()`，仅注入 `PATH`、代理变量与该插件自身声明的凭据槽位；禁止访问 `~/.ssh`、`~/.aws`、`~/.codex`、`~/.claude` 等宿主敏感路径。
- **TOFU 公钥钉住与权限升级挂起**：同一 `slug` 升级时若作者 Ed25519 公钥变化将直接拒绝（`ERR_PUBKEY_CHANGED`）；若新版本多申请任一权限，自动暂停并在设置页高亮差异等待二次确认。

---

## 三、双语言轻量 SDK（`stdio` JSON-RPC 2.0 / `oneshot`）

- **TypeScript / Node ESM**：`packages/plugin-sdk`（`@miaomo/plugin-sdk`，零第三方依赖），提供 `runStdioPlugin({ channel, kb, hook, commands })` 与 `runOneshotHook(fn)`；完整钉钉渠道示例见 `packages/plugin-sdk/examples/dingtalk-webhook-channel/`。
- **Rust**：`crates/miaomo-plugin-sdk`，提供强类型协议结构（`InitializeParams`、`KbSyncDoc`、`HookInvokeParams`、`HookDecision`、`ChannelIntakePayload`、`OutboundCardPayload`）与 `run_stdio_loop` / `run_oneshot_hook`。

### 核心 JSON-RPC 2.0 方法速查
1. `miaomo/initialize`（同时向后兼容 `devpulse/initialize`，宿主同步注入 `MIAOMO_PLUGIN_*` 与 `DEVPULSE_PLUGIN_*` 环境变量）：握手校验 `plugin_api_version`（主版本一致兼容），下发 `data_dir` 与非敏感 `config`。
2. `kb/sync`：返回 `{ docs: [{ path, title, category, tags, markdown }] }`（单篇 ≤ 512 KiB，宿主强制扫描凭据与隐藏双向控制字符后落盘 `@plugin/<slug>/`）。
3. `hook/invoke`（或 `protocol = "oneshot"` 单次进程，退出码 `0` 放行 / `2` 拦截）：
   - `before_turn_start` → `{ additional_context }`
   - `on_approval_request` → `{ action: "pass" | "deny" | "force_human", reason }`（**禁止自动放行**，返回 `"allow"` 会被宿主钳制为 `"pass"`）
   - `before_commit` / `before_merge` → `{ status: "pass" | "warn" | "block", message }`
   - `before_outbound_share` → `{ redacted_text, extra_patterns }`（宿主在调用前后均执行内置硬脱敏）
4. `channel/intake` / `channel/card_action` / `channel/render_card` / `channel/update_card`：第三方渠道入站默认创建待认领胶囊（团队无明确归属强制进 `pool`），支持未绑定身份按同一外部发送人 ID 停止/取消，出站卡片只含脱敏摘要。
5. `command/execute`：响应全局搜索面板（`Ctrl+K` / `⌘K`）中触发的 `[[contributes.commands]]` 快捷命令。
