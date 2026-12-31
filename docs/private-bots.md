# 私人绑定 Bot（一 Bot 控多设备与双向 E2EE 邮局 v2）

在「设置 → Bot」把外部执行器（如 Muse、Grok Bot 或自定义脚本）加入自己的项目白名单。单人使用默认本机直连、无需登录团队；多设备场景既支持零 Hub 的局域网/Tailscale `--join` 聚合，也支持登录自托管 Hub 启用 **双向加密邮局 v2**（**首台配对 1 次，其余电脑点一次「允许控制本机」即刻接入**）。

> **Hub 同步说明（Schema v12 → v13）**：单机直连与零 Hub 多机 `--join` 无需 Hub；启用**账号级多设备一键授权、离线目录卡、双向 E2EE 邮局 v2 与 Hub 代发 Wake 2.0** 需先升级 Hub 至 `v0.2.158+`（Schema v13，`features` 含 `private_bots_v2`）。存量 v1 单机绑定（`/api/bot/v1/*`）继续向下兼容，无需推倒重配。

## 1. 身份模型与权限隔离边界

- **身份拆分（1 Bot × N Devices）**：每个私人 Bot 全局仅持 1 对 `BotIdentity` 密钥；每台 Miaomo 桌面端仅持 1 对固定的 `DeviceIdentity` 密钥，并在本机维护可读寻址标识 `device_slug`（如 `timonx-mac-mini`、`timonx-pc`）。
- **项目白名单**：以清晰列表展示本机已登记项目的名称与路径，按需勾选；未勾选项目对 Bot 完全不可见，取消勾选或删除项目后立即生效并终止该项目的未完成任务。
- **允许 Bot 在本机开任务（默认关闭）**：仅在你显式打开该开关后，Bot 才能在白名单项目中调用本机 Agent 执行任务，且强制使用独立 Git worktree（绝不降级直接改原目录）。
- **审批留桌面**：Bot 反向发起的本机任务绝不继承全局「完全放开」模式，网关拒绝任何远程审批 RPC（`ApprovalDesktopOnly`）；触发桌面审批时会即时向 Bot 推送 `news.approval_needed` 提醒你回桌面点确认。
- **单机停用 vs 全局吊销**：Hub v2 模式下可在某台电脑单独点「停用本机」（仅收回该设备授权，不影响其他电脑）；点「全局吊销」会删除账号级 Bot、清空全部信箱密文，并通过 Hub SSE `private_bot.revoked` 广播让名下所有在线设备即时终止关联回合与本机任务。

## 2. 选择通道与多设备配对

| 使用环境 | 桌面设置（高级连接选项） | 多设备接入方式 | 需要升级 Hub 吗 |
| --- | --- | --- | --- |
| 同一台电脑 | 保持默认「本机直连」（不露地址） | 单机直连 | 无需 Hub |
| 局域网或 Tailscale | 选「局域网或 Tailscale」填本机 IPv4 | 第 2..N 台电脑在 Bot 端追加 `--join` 复用同一 `bot_key` 聚合进同一 Profile | 无需 Hub |
| 跨网多机 / 离线休眠 | 登录本人团队空间，选「双向加密邮局 v2」 | **首台电脑配对 1 次，其余电脑在「设置 → Bot」核对指纹点「允许控制本机」一键授权（0 CLI 命令）** | **需先升级 Hub 至 Schema v13** |

## 3. 无头环境凭据与配对前预检

`miaomo-bot`（兼容别名 `devpulse-bot`）内置三级凭据存储与配对前写读预检，根治 SSH / 无头 Linux / Docker 环境下的钥匙串 `NoEntry` 与一次性票据误消费：

- **配对前预检**：执行 `miaomo-bot pair` 触发网络 `pair/claim` 之前，先在目标后端做一次写/读/删探针；不可写立即本地报错退出，绝不浪费 15 分钟一次性票据。同公钥在有效期内因网络超时重试 `pair/claim` 幂等返回同一六位码。
- **自动回退 `0600` 密封文件**：`--store auto|file|keyring`（或环境变量 `MIAOMO_BOT_STORE`，默认 `auto`）。在 SSH 或无图形会话的 Linux 环境下自动落盘至 `~/.miaomo-bot/profiles/<profile>.json`（目录 `0700`、文件 `0600` 原子落盘，启动强制校验权限）；设置 `MIAOMO_BOT_MASTER_KEY` 时使用 `ChaCha20-Poly1305` 密封为 `.enc` 文件。可用 `MIAOMO_BOT_CONFIG_DIR` 自定义配置目录。

## 4. 配对、发现与多设备命令示例

### 首台设备配对与自检
```sh
# 1. 运行桌面端生成的配对命令（Hub v2 指向 /api/bot/v2，直连指向 /api/bot/v1）
miaomo-bot pair https://hub.example.com/api/bot/v2 --bot <BOT_ID> --ticket <TICKET> --peer-key <DEVICE_PUB> --relay --name Muse

# 2. 核对两端六位码并在桌面确认；其余电脑在桌面「设置 → Bot」直接点「允许控制本机」即可
# 3. 检查本地凭据、指纹与在线/离线设备数（退出码：0 就绪 / 3 未配对或吊销 / 4 网络不可达）
miaomo-bot auth status
```

### 多设备发现、离线排队与反向派活
```sh
# 1 RTT 解密查看全网在线与离线设备的 <device>/<project> 目录卡
miaomo-bot remote devices

# 按 <device>/<project> 精准派活（若项目全网唯一可省略设备前缀）；设备休眠时立即返回 queued_offline=true
miaomo-bot remote start --project timonx-pc/miaomo --agent codex --text '运行单测并汇报结果' --ttl 24h --idempotency-key run-001

# 查看或撤销尚未被离线设备认领的排队指令
miaomo-bot outbox list
miaomo-bot outbox cancel <MSG_ID>

# 使用返回的自路由句柄 <dtag>:<task_id> 查进展、纠偏、停机或看 Diff（自动路由至目标设备）
miaomo-bot remote watch --task <DTAG:TASK_ID>
miaomo-bot remote diff --task <DTAG:TASK_ID>
miaomo-bot remote steer --task <DTAG:TASK_ID> --text '优先跑核心单测'
miaomo-bot remote stop --task <DTAG:TASK_ID>
```

### 双向邮局收发、6 态幂等 ACK 与自动序号上报
```sh
# 拉取待处理指令与富上下文 SessionNews（news.turn_done / news.approval_needed / news.turn_failed）
# Hub v2 直接读 Hub to_bot 信箱，即使桌面电脑已合盖休眠照常可读；--peek 只看不领租约
miaomo-bot pull --wait 25s --as ops

# 批量幂等确认（支持 handled / --held / --refused --reason "..."），重复 ACK 恒成功
miaomo-bot ack 7 8
miaomo-bot nack 9                    # 消费临时失败退回 waiting 重投
miaomo-bot status <MSG_ID_1> <MSG_ID_2>

# 上报进度与结果（--seq 已变为可选，未传时自动生成 event_id 并由服务端原子递增序号去重）
miaomo-bot emit --turn <TURN_ID> --kind progress --text '正在梳理测试范围'
miaomo-bot emit --turn <TURN_ID> --kind completed --text '已完成测试计划'
```

## 5. 崩溃安全守护（`daemon`）与 Wake 2.0 唤醒

- **先执行后 ACK（零丢消息）**：`miaomo-bot daemon --handler /path/to/handler` 拉取时先领 60 秒租约（`taken`），将 JSON 写入 handler 标准输入并等待子进程退出码：`0` 自动 `ack handled`、`77` 自动 `ack refused`（附首行脱敏 stderr 原因，桌面即时失败不再干等超时）、其他非零或崩溃自动 `nack` 退回队列重投。
- **Wake 2.0 桌面图形直配与 Hub 离线代响铃**：
  - 在已绑定 Bot 卡片展开「高级操作 → 配置唤醒」即可直接填写 Webhook URL、签名密钥与可选 `Authorization` 头（原生兼容 `Bearer <token>` 平台如 Grok Bot / OpenClaw / n8n），并可显式勾选 **「允许唤醒本机回环或局域网 / Tailscale 地址」**（支持 IPv4 / IPv6 与自定义端口）；卡片直接展示最近唤醒状态码与耗时历史。
  - 在 Hub v2 模式下，唤醒配置会加密同步至 Hub `hub_bot_wakes`：任意设备推送新信件或 `SessionNews` 到 `to_bot` 时，即便桌面随后休眠，也由 Hub 统一发送无明文 HMAC-SHA256 签名唤醒请求（附 `X-Miaomo-Signature`、`X-DevPulse-Signature`、`X-Miaomo-Timestamp`、`X-Miaomo-Wake-Id`）。

## 6. 零知识隐私与换服恢复

Hub 只存储经过 Ed25519 + X25519 + ChaCha20-Poly1305 签名加密的 `miaomo-bot-v2` 帧（将 `device_id` 纳入 AEAD AAD 防止跨机重放）与加密目录卡 `sealed_catalog`，看不到任何项目名、路径、提示词或回复；非本人账号（含团队管理员）访问私人信箱恒返回 `404`。Hub 灾备快照（L2）同步覆盖 `hub_account_bots` 与多设备授权目录卡；换服后用 `miaomo-bot endpoint https://新域名/api/bot/v2` 更新地址即可继续使用。
