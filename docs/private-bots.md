# 私人绑定 Bot

在「设置 → Bot」把外部执行器加入自己的项目白名单。单人使用默认本机直连、无需登录团队。Bot 只能访问勾选的白名单项目，且仅能看到你发给它的文本与去除账号信息的远端仓库地址；未勾选项目对其完全不可见，也不会自动获得本地目录、仓库凭据或其他会话。需要它修改代码时，在 Bot 一侧单独配置仓库权限。

## 权限隔离边界

- **项目白名单**：以清晰列表展示本机已登记项目的名称与路径，按需勾选；取消勾选或删除项目后立即生效并终止该项目的未完成任务。
- **允许 Bot 在本机开任务（默认关闭）**：仅在你显式打开该开关后，Bot 才能在白名单项目中调用本机 Agent 执行任务，且强制使用独立 Git worktree（绝不降级直接改原目录）。
- **审批留桌面**：Bot 反向发起的本机任务绝不继承全局「完全放开」模式，网关也拒绝任何远程审批请求，所有命令与文件改动审批始终留在桌面端由你亲自确认。
- **即时吊销**：在「设置 → Bot」点「吊销」会立即断开连接、删除凭据与中继信箱，并终止该 Bot 全部未完成任务（包含它在本机发起的任务）。

## 选择通道（高级连接选项）

默认保持**本机直连**即可，无需手动填写地址；仅跨设备或跨网使用时展开「高级连接选项」切换：

| 使用环境 | 桌面设置（高级连接选项） | 需要升级 Hub 吗 |
| --- | --- | --- |
| 同一台电脑 | 保持默认「本机直连」（无需填写地址） | 无需 Hub |
| 局域网或 Tailscale | 选「局域网或 Tailscale」并填本机 IPv4，仅向可信设备开放端口 | 无需 Hub |
| 两端只能出站 | 登录本人团队空间，选对应团队的「加密中继」 | 需要 Schema v11，协议版本仍为 1 |

直连只在有绑定或配对时监听。请勿把 HTTP 网关映射到公网。双端需要能使用系统凭据库。Linux 还需要会话 D-Bus 和已解锁的 Secret Service。服务器上运行服务时要使用配对时的同一系统账号与凭据库。

## 配对与第一条任务

1. 从 [Releases](https://github.com/Timonx-xx/miaomo/releases) 下载匹配的 `miaomo-bot-linux-x86_64-musl`、`miaomo-bot-linux-aarch64-musl`、`miaomo-bot-macos-aarch64`、`miaomo-bot-macos-x86_64` 或 `miaomo-bot-windows-x86_64.exe`（同时提供等价的旧别名 `devpulse-bot-*`，环境变量 `MIAOMO_AS` / `DEVPULSE_AS` 与系统凭据槽位均双向兼容）。Linux 核对同名 SHA256 文件。重命名为 `miaomo-bot`（Windows 保留 .exe）并加入 PATH，macOS 和 Linux 赋予执行权限。
2. 在「设置 → Bot」勾选「允许访问的项目（白名单）」，首次试用保持「允许 Bot 在本机开任务」关闭，点「绑定私人 Bot」。在 15 分钟内把生成的完整命令交给可信的执行器运行。勿将票据贴入群聊、工单或日志。可在命令末尾追加 `--name Muse --roles ops,plan`。同一账号绑定多个 Bot 时，每次命令均带对应的 `--profile 名称`，避免覆盖默认配置。
3. 核对 CLI 和桌面两端的六位码，完全相同才点确认。异常时吊销重配。新建任务，选择已授权项目和该 Bot，发一句「请先给出测试计划」。Bot 未认领时任务排队，认领后才开始计时。
4. 在 Bot 端执行以下命令。用返回的 `cmd_seq` 替换 7，用 `turn_id` 替换 TURN。选择了子角色时可给 pull 追加 `--as ops`。每条新指令都要单独 ACK，只有成功认领的消费者才执行。

```sh
miaomo-bot pull --wait 25s
miaomo-bot ack --seq 7
miaomo-bot emit --turn TURN --seq 1 --kind progress --text '正在梳理测试范围'
miaomo-bot emit --turn TURN --seq 2 --kind question --json '{"text":"测试哪些平台？","options":["macOS","Windows"],"multiple":true}'
miaomo-bot pull --wait 25s
# 在桌面回答后，认领返回的 turn.answer，换成实际序号
miaomo-bot ack --seq 8
miaomo-bot emit --turn TURN --seq 3 --kind completed --text '已整理两个平台的测试计划'
```

命令序号与回合事件序号相互独立。每回合从 1 连续上报。长任务定期发 heartbeat，180 秒未续租会显示中断。增量文本 delta 仅用于临时展示，不消耗持久事件序号，最终内容请用 completed 提交。运行中补充要求会收到 turn.steer，停止会收到 turn.stop，桌面约 10 秒后强制收敛。停止后执行器仍须主动取消外部进程。已完成的任务可继续追问、切换本机 Agent 接力或手动审阅交接胶囊。远端提交可拉取比对，合并另行确认。

## 常驻与唤醒

`miaomo-bot daemon --handler /path/to/handler` 持续拉取并认领指令，每条通过标准输入传一份 JSON（同时保留旧别名 `devpulse-bot`）。处理器按 turn_id 协调并发的启动、回答、补充、停止与归档，负责实际执行和 emit。认领后处理器崩溃不会自动重新执行，请监控处理器并主动报告失败。无需开放 Bot 入站端口。

可选在已绑定 Bot 卡片展开「高级操作 → 配置唤醒」生成 30 分钟一次性票据（未完成唤醒配置前，「测试」按钮保持禁用）。使用可信的公网 HTTPS 域名、443 端口和至少 32 字节的随机密钥执行生成的 `miaomo-bot wake` 命令。避免将参数留在 shell 历史或日志。接收方用共享密钥对原始正文做 HMAC-SHA256，核对 `X-Miaomo-Signature`（同时随发兼容头 `X-DevPulse-Signature`）十六进制值、时间和重复投递。通知只含路由、角色、意图和计数等信息。收到通知后再拉取，Webhook 故障时仍可轮询。

## 允许 Bot 在本机开任务（反向派活）

仅对可信 Bot 打开「允许 Bot 在本机开任务」。以下示例中的设备、项目和本机 Agent 标识均取自 devices（仅返回白名单中已绑本地目录的项目）。目标项目要有本地 Git 仓库，强制使用独立 worktree，审批始终留在桌面（即使全局设为完全放开也会自动收紧，且拒绝任何远程审批请求）。默认五分钟未认领作废，最多两跳，禁止同一 Bot 重入。

```sh
miaomo-bot remote devices
miaomo-bot remote start --json '{"target_device_id":"DEVICE","project_id":"PROJECT","local_agent":"codex","text":"运行项目测试","hop_count":1,"expire_if_unclaimed_ms":300000}'
miaomo-bot remote watch --json '{"task_id":"TASK","after":0}'
miaomo-bot remote steer --json '{"task_id":"TASK"}' --text '优先跑单测'
miaomo-bot remote stop --json '{"task_id":"TASK"}'
```

按任务状态使用 answer、follow_up、fresh_context 或 archive。桌面可修改授权、吊销绑定。用 `miaomo-bot rotate` 轮换令牌，运行中的 daemon 随后重启。

## 离线、换服与隐私

中继只转发已签名的端到端加密信封。Hub 能看到归属账号、公钥、随机标识、方向、时间与流量大小。项目、指令、回答和 Bot 显示名位于密文内。非本人账号（包括管理员）访问私人信箱返回 404。桌面休眠时中继可暂存请求，最长 24 小时，唤醒联网后由原执行设备处理，过期的派活不会补跑。CLI 等待期间不要重复提交相同任务。

换服前备份并保留原端凭据库。恢复后用 `miaomo-bot endpoint https://新域名/api/bot/v1` 更新中继地址。备份内容密钥可封装给本人设备，内层信封仍需原配对端密钥。密钥遗失时，在绑定行点「重置加密通道」并重新配对，未解密内容不能靠 Hub 找回。
