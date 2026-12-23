---
category: contract
tags: ["PDS", "MCP", "只读插件", "Windows环境变量"]
covers: ["crates/devpulse-runner/src/pds/mod.rs", "crates/devpulse-runner/src/pds/secrets.rs", "apps/desktop/src-tauri/src/pds.rs", "apps/desktop/src/pages/PdsSection.tsx"]
---

# PDS 可选只读 MCP 数据源插件（v2-rust）

> PDS 在 DevPulse v2 中已降级为**可选只读 MCP 数据源插件**，**不参与登录鉴权**。未配置或关闭时，对无 PDS 的团队零影响。

## 1. 边界与定位

- **不参与登录鉴权**：单人零中心模式无需登录；团队模式统一走自托管 `devpulse-hub` 鉴权。旧版 `contracts/pds-api.md` 中的 `verify-token`、`verify-credentials`、`verify-subject` 接口在 v2 中完全剥离。
- **默认关闭、零影响**：`pds_mcp_config.enabled` 默认为 `false`。未启用或未填地址时：
  - `codex app-server` 启动参数与环境变量零附加；
  - `developerInstructions` 零附加；
  - 不发起任何网络探测，不创建凭据文件。
- **只读优先**：默认开启 `read_only_only = true`。测试连接（`initialize` + `tools/list`）时依据 MCP `annotations`（`readOnlyHint` / `destructiveHint`）与工具命名自动识别只读工具与写/发布/鉴权类工具，并在 `codex app-server` 工具注册层通过 `mcp_servers.<name>.enabled_tools` 过滤掉非只读工具。

## 2. 参考只读接口范围（对齐旧版 `contracts/pds-api.md`）

| 能力范围 | 旧版 `contracts/pds-api.md` 只读接口 | 用途与边界 |
| :--- | :--- | :--- |
| 项目与运行版本 | `GET /api/v1/internal/projects/runtime-summary` | 查询项目列表及 `test / gray / prod` 部署版本、提交与健康状态 |
| 项目活跃成员 | `GET /api/v1/internal/projects/{id}/members` | 查询项目活跃个人成员基础标识（`subject_id` / `login_name` / `kind` / `status`），不含凭据 |
| 错误日志快照 | `POST /api/v1/internal/projects/{project_id}/recent-errors` | 只读查询脱敏历史错误日志快照，不触发诊断链、不新增审计记录 |

## 3. 凭据安全存储（macOS / Linux vs Windows）

- **macOS / Linux（默认加密保险箱）**：
  - 令牌采用纯 Rust SHA-256 CTR + HMAC-SHA256（Encrypt-then-MAC）存入数据目录 `.pds-vault.enc`（主密钥 `.pds-vault.key`），Unix 强制 `0600` 权限，内存析构调用 `zeroize`。
  - 绝不写入 `devpulse.db`、绝不进入 `change_log` 与 GitHub 多设备同步、绝不出现在命令行 `-c` 参数或明文日志中。
  - 派活时仅在内存中经子进程环境变量（`bearer_token_env_var`，默认 `DEVPULSE_PDS_MCP_TOKEN`）注入给 `codex app-server`。
  - 也支持在「设置 → PDS MCP」手动切换为系统环境变量模式。
- **Windows（系统环境变量模式）**：
  - Windows 版强制走操作系统环境变量（默认 `DEVPULSE_PDS_MCP_TOKEN`，可自定义变量名），令牌绝不写入 `devpulse.db` 或任何本地磁盘文件。
  - 「设置 → PDS MCP」提供：
    - 一键**复制变量名**、临时输入区**复制变量值**（仅内存不落盘）与**复制 PowerShell 设置命令**；
    - 一键**「打开系统环境变量设置」**按钮（调用 `rundll32.exe sysdm.cpl,EditEnvironmentVariables` 直达环境变量窗口）；
    - **「重新检测」**实时读取 Windows 用户/系统注册表环境变量，创建或修改后无需重启 DevPulse 即可生效。

## 4. 派活注入机制

当 PDS MCP 处于启用状态时：

1. 启动 `codex app-server` 时附加 `-c mcp_servers.<name>.enabled=true`、`-c mcp_servers.<name>.url="..."`、`-c mcp_servers.<name>.bearer_token_env_var="..."` 及只读白名单 `-c mcp_servers.<name>.enabled_tools=[...]`（命令行中绝不含令牌明文）。
2. 在 `developerInstructions` 末尾追加精简只读优先指引，说明 PDS 仅用于查项目/成员/错误日志快照，不可达时不阻塞本地开发。
3. 保存配置或变更环境变量后，若当前无运行中回合，引擎自动回收空闲 `app-server`，下次派活即生效并通过 `thread/resume` 无缝续接既有会话。
