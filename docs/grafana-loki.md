---
category: contract
tags: ["Grafana", "Loki", "连接器", "L2按需检索", "系统凭据库", "只读"]
covers: ["crates/devpulse-runner/src/grafana/mod.rs", "crates/devpulse-runner/src/grafana/secrets.rs", "crates/devpulse-runner/src/grafana/loki.rs", "crates/devpulse-runner/src/grafana/mcp.rs", "apps/desktop/src-tauri/src/grafana.rs", "apps/desktop/src/pages/GrafanaSection.tsx", "apps/desktop/src/pages/ConnectorsSection.tsx"]
---

# Grafana / Loki 只读日志连接器（v2-rust）

> 配置入口：设置 →「连接器」→ Grafana / Loki 日志（开关默认关闭）。

## 1. 安全边界与凭据存储

- **地址 + 只读令牌走系统凭据库，绝不落明文**：
  - macOS：系统钥匙串（`/usr/bin/security -i` 通过 stdin 写入，绝不经命令行参数暴露）；
  - Windows：Windows 凭据管理器（`advapi32.dll` 原生 `CredWriteW` / `CredReadW` / `CredDeleteW`）；
  - Linux：系统密钥环（`secret-tool` 通过 stdin 写入）。
  - 凭据库不可用时返回明确错误，**绝不降级明文落盘**；地址与令牌绝不写入 SQLite `devpulse.db` 或同步日志；UI 仅展示已配置状态与后端名，绝不回传令牌明文；内存结构体析构自动 `zeroize`，日志与报错文本自动脱敏。
- **Agent 隔离**：Agent 仅连接 Runner 托管的本机回环随机路径 MCP（`http://127.0.0.1:<port>/grafana/<random>`），绝不接触 Grafana 地址与令牌；每次工具调用实时校验开关、项目范围与系统凭据库状态，关闭开关或清除令牌立即失效。

## 2. L2 按需检索口径（不预塞上下文）

- 派活时**不预先拉取、不预塞**任何日志到提示词或 L0/L1 上下文；仅在 `developerInstructions` 附简短按需指引，并向 Codex App-Server、ACP 与 Claude Code（`--mcp-config`）挂载本机只读 `devpulse_grafana` MCP 服务。
- 仅暴露 3 个严格 HTTP `GET` 只读工具（均声明 `readOnlyHint=true, destructiveHint=false`）：
  1. `loki_list_labels(since_minutes?)`：列出时间窗内可用标签名；
  2. `loki_label_values(label, since_minutes?, limit?)`：列出单个标签的取值（上限 50）；
  3. `loki_query_logs(query, since_minutes?, start?, end?, limit?, direction?)`：按 LogQL 只读查询日志。
- **硬上限与预算控制**：
  - 默认回看时间窗 `30` 分钟，单次最大时间窗默认 `360` 分钟（硬顶 `1440` 分钟）；
  - 单次最大返回条数默认 `100` 条（范围 `10..=200`）；
  - 单行限长 `500` 字符，单次返回硬限 `2,400` tokens（超出自动截断并提示收窄 LogQL 或时间窗）；
  - 每次 `loki_query_logs` 在任务流中追加轻量 `grafana_log_queried` 提示（仅含数据源、查询语句、窗口与条数，不存原始日志正文）。

## 3. 数据源发现与权限兼容

- 点击「测试连接并拉取数据源」时，优先调用 `GET /api/datasources` 过滤 `type=loki`；若只读 Viewer 令牌返回 HTTP 403，自动回退至 `GET /api/frontend/settings` 解析 `datasources` 映射，并探测所选 Loki 数据源最近 15 分钟标签以验证可用性。
- 也支持手动填写数据源 UID 作为兜底，并可选按项目限制生效范围（默认留空表示全部任务可用）。
