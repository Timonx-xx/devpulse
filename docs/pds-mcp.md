---
category: contract
tags: ["PDS", "MCP", "只读插件", "按项目启用", "环境变量"]
covers: ["crates/devpulse-runner/src/pds/mod.rs", "crates/devpulse-runner/src/pds/relay.rs", "crates/devpulse-runner/src/pds/secrets.rs", "apps/desktop/src-tauri/src/pds.rs", "apps/desktop/src/pages/PdsSection.tsx", "apps/desktop/src/pages/ConnectorsSection.tsx"]
---

# PDS 可选只读 MCP 数据源插件（v2-rust）

> PDS 在 DevPulse v2 中已降级为**可选只读 MCP 数据源插件**，**不参与登录鉴权**。不是所有人和项目都有 PDS：默认关闭，开启后仅需填写 **PDS 地址、环境变量名并选择启用项目**；未启用项目与临时会话完全不注入 MCP。

> 配置入口：设置 →「连接器」→ PDS。

## 1. 边界与定位

- **不参与登录鉴权**：单人零中心模式无需登录；团队模式统一走自托管 `devpulse-hub` 鉴权。旧版 `contracts/pds-api.md` 中的 `verify-token`、`verify-credentials`、`verify-subject` 接口在 v2 中完全剥离。
- **开关默认关闭、按项目隔离**：
  - 总开关 `enabled` 默认 `false`；关闭时对所有项目零影响。
  - 开启后需显式勾选 `enabled_project_ids`（启用项目列表）。
  - 派活时仅对已勾选项目的线程在 `thread/start` / `thread/resume` 注入 `config.mcp_servers.pds` 与只读指引；**未勾选项目与临时会话零探测、零注入**，也不向全局 `codex app-server` 注册 PDS MCP。
- **只读优先**：探测工具列表（`initialize` + `tools/list`）时依据 MCP `annotations`（`readOnlyHint` / `destructiveHint`）与工具命名自动过滤写/发布/鉴权工具，仅将只读工具放行到 `enabled_tools`。

## 2. 参考只读接口范围（对齐旧版 `contracts/pds-api.md`）

| 能力范围 | 旧版 `contracts/pds-api.md` 只读接口 | 用途与边界 |
| :--- | :--- | :--- |
| 项目与运行版本 | `GET /api/v1/internal/projects/runtime-summary` | 查询项目列表及 `test / gray / prod` 部署版本、提交与健康状态 |
| 项目活跃成员 | `GET /api/v1/internal/projects/{id}/members` | 查询项目活跃个人成员基础标识（`subject_id` / `login_name` / `kind` / `status`），不含凭据 |
| 错误日志快照 | `POST /api/v1/internal/projects/{project_id}/recent-errors` | 只读查询脱敏历史错误日志快照，不触发诊断链、不新增审计记录 |

## 3. 环境变量凭据与配置项

开启 PDS 开关后仅需三项配置（非敏感配置存于本地 SQLite `meta["pds_mcp_config"]`，不进同步日志）：

1. **PDS 地址**：Streamable HTTP MCP 端点（如 `https://pds.internal/mcp`），自动剥离 URL 中的 `user:pass`。
2. **环境变量名**：默认 `DEVPULSE_PDS_MCP_TOKEN`。令牌统一由操作系统环境变量提供，**绝不写入 `devpulse.db` 或任何磁盘文件**，也绝不出现在命令行或 JSON-RPC 报文明文中：
   - Windows：支持一键**「打开系统环境变量设置」**（`rundll32.exe sysdm.cpl,EditEnvironmentVariables`）及实时读取用户/系统注册表环境变量，改完点「重新检测」即生效，无需重启；附不落盘的变量名/值/PowerShell 命令复制助手。
   - macOS / Linux：除当前进程环境外，GUI 启动时自动回退读取登录 Shell 环境变量；附 `export` 命令复制助手。
3. **启用项目**：从本机已登记项目中勾选需要 PDS 的项目；未勾选项目与临时会话不注入任何 MCP。

## 4. 派活注入机制

1. Runner 启动 Agent 子进程时清除默认及已配置的令牌环境变量。共享 `codex app-server` 不持有 PDS 令牌。
2. 首次探测失败、没有工具或白名单为空时，线程不加载 PDS，仍可处理本地任务。已启用的项目使用独立的本机回环地址和随机路径。线程配置只包含本机地址、只读 `enabled_tools` 和超时选项。
3. Runner 在每次转发前重新检查项目开关、上游地址、变量名及只读工具列表，仅对发往 PDS 的请求添加认证头。关闭项目授权后，旧连接的后续请求也会被拒绝。
4. 连接测试只更新探测结果。探测期间地址或变量名改变时丢弃旧结果，保留最新的项目选择。
5. 只读工具的成功结果默认限制约 2000 token（PDS 以及同样走该中继的连接器响应）。超限时截断并保持 JSON 或 SSE 合法；列表注明总条数和本次返回条数，并提示缩小过滤、缩短时间窗口或使用 `limit` / `offset` / `cursor` / `page`。JSON-RPC `error`、`isError: true` 以及非成功 HTTP 正文不截断。`initialize` 与 `tools/list` 不截断。
