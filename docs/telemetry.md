# 匿名基础统计说明与服务端部署

Miaomo 从 `v0.2.155` 起提供轻量、透明、可随时关闭的匿名基础统计，以及独立部署的最小统计服务端 `miaomo-telemetry`。

## 1. 上报什么 & 绝不收集什么

桌面端默认开启匿名基础统计，并在启动 15 秒后及每 15 分钟向统计接口发送一次轻量 JSON 心跳，**严格只包含以下 4 个字段**（服务端通过 `#[serde(deny_unknown_fields)]` 拒绝任何多余字段）：

```json
{
  "install_id": "550e8400-e29b-41d4-a716-446655440000",
  "device_model": "Mac15,12",
  "os_version": "macOS 15.3 (aarch64)",
  "app_version": "0.2.155"
}
```

| 字段 | 含义 | 来源 |
| --- | --- | --- |
| `install_id` | 随机生成的匿名安装 ID（UUIDv4） | 首次本地生成并写入本机 `meta` 表，与团队/同步 `device_id` 严格隔离 |
| `device_model` | 硬件机型标识 | macOS 读 `sysctl -n hw.model`；Windows 读 BIOS `SystemManufacturer`/`SystemProductName`（过滤通用 OEM 占位）；Linux 读 DMI `product_name` |
| `os_version` | 系统版本与 CPU 架构 | 如 `macOS 15.3 (aarch64)`、`Windows 11 24H2 (x86_64)`、`Ubuntu 24.04 (x86_64)` |
| `app_version` | Miaomo 应用版本号 | 如 `0.2.155` |

**绝不收集**：代码、提示词、对话内容、项目名、仓库路径、用户名、主机名、硬件序列号、Agent/模型/Token 用量、团队地址、飞书信息或任何凭据。

**不存 IP 明细**：
- Nginx 统计路由显式配置 `access_log off;`，访问日志不落盘客户端 IP；
- 服务端与 Nginx 限流仅在内存中对 IP 做进程期随机盐单向哈希计数，SQLite 数据库没有任何 IP 或 User-Agent 字段。

## 2. 为什么收集 & 如何手动关闭

- **为什么收集**：了解整体下载安装量、实时在线与活跃趋势，以及 macOS（Apple Silicon / Intel）、Windows、Linux 等不同机型、系统与版本的分布，**方便安排后续各平台的兼容性适配、性能与功能优化优先级**。
- **如何手动关闭**：
  - 在桌面端打开 **「设置 → 关于 → 匿名使用统计」**，关闭 **「发送匿名基础统计」** 开关，关闭后立即停止所有统计请求；同一位置也可点击 **「查看上报内容」** 透明预览本机实际发送的 4 项值。
  - 或在启动环境设置 `MIAOMO_TELEMETRY_DISABLED=1` 硬禁用。

## 3. 服务端部署（`crates/miaomo-telemetry`）

独立 Rust 静态二进制 + SQLite WAL，与团队中心 `devpulse-hub` 物理隔离，内存占用极低（通常 < 15 MiB）。

### 接口清单
- `POST /v1/ping`：接收上述 4 字段 JSON（请求体上限 2 KiB，内存 IP 哈希限流 + `install_id` 限流），成功返回 `204 No Content`。
- `GET /health`：健康检查。
- `GET /admin`：内置单页统计后台（口令登录后下发 `HttpOnly; SameSite=Strict` 会话 Cookie），展示：
  - 当前在线（近 20 分钟心跳窗）、近 1 小时活跃、DAU / WAU / MAU；
  - 累计匿名安装数与近 30 天每日新增/日活趋势；
  - 系统平台、系统版本、机型、应用版本分布（支持切换「全部安装 / 近 30 天 / 近 7 天 / 当前在线」）；
  - GitHub Releases 桌面安装包与更新包下载统计（10 分钟缓存）。
- `GET /admin/api/summary?scope=all|30d|7d|online`：受管理员口令或会话 Cookie 保护的 JSON 汇总接口。

### 部署模板
见 `deploy/telemetry/`：
- [miaomo-telemetry.service](../deploy/telemetry/miaomo-telemetry.service)：systemd 守护单元（监听 `127.0.0.1:7879`，数据目录 `/var/lib/miaomo-telemetry`）
- [telemetry.env.example](../deploy/telemetry/telemetry.env.example)：环境变量模板（`chmod 600`，填入至少 32 位随机管理员口令）
- [nginx-telemetry.conf.example](../deploy/telemetry/nginx-telemetry.conf.example)：HTTPS 反向代理 + `limit_req` 限流 + `access_log off;` 零 IP 日志配置片段
