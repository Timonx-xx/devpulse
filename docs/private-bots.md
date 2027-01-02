# 私人绑定 Bot（三步绑定、配对自动带通知、真实连通校验、0600 默认凭据与权限隔离）

<a id="shared-wake"></a>
## 多台电脑共用唤醒配置

1. [一键部署自托管 Hub](hub-deploy.md#quick) 或将原 Hub 升级到 Schema v16。各台电脑登录同一个账号。首台配对 Hub v2 Bot，其他电脑在「设置 → Bot → 同账号其他设备已绑定的 Bot → 配置权限并接入本机」核对指纹，分别授权项目与 Agent。
2. 在任一台打开「唤醒配置」，填写 Hub 可访问的 Webhook，保存并核对测试结果。另一台打开同一 Bot 的配置即可看到地址，点「发送测试唤醒」检查最近记录。此处唤醒的是 Bot 接收程序，不能让休眠电脑开机。
3. 修改和清除会影响全部设备。弹窗自动刷新共享地址，发现其他设备改动时会保留未保存草稿并提示重新打开。签名密钥和 Authorization 不回显。直连 Bot 在各设备单独配置，项目授权也始终按设备独立管理。

新增[群聊操作指南](rooms.md)，包含本机与跨设备私人 Bot 的绑定、自动收信、授权与撤销。


团队成员都能在「设置 → Bot」绑定自己的 Bot。默认勾选当前团队中本人有权访问且已在本机登记的项目。获取权限失败时不预选。请核对清单后确认，只有主动开启「授权所有项目」才会包含以后新增的项目。远程 MCP 连接器仍由管理员创建，不能加入群聊。

在「设置 → Bot」点击 **「连接 Bot」**，按三步闭环把外部执行器（如 Muse、Claude Code、Codex、Grok Bot 或自定义脚本）接入自己的项目白名单。单人使用默认本机直连、无需登录团队；登录团队后默认经团队 Hub 连接；多设备场景既支持零 Hub 的局域网/Tailscale `--join` 聚合，也支持登录自托管 Hub 启用 **双向加密邮局 v2**（**首台配对 1 次，其余电脑核对指纹后按本机白名单一键授权接入**）。

> **v0.2.170**：「管理其他电脑、手机签批、远程 MCP」需要 Hub 升级至 v0.2.170+（Schema v14），其余 Bot 功能沿用下述要求。
>
> **Hub 同步说明（Schema v13 起）**：单机直连与零 Hub 多机 `--join` 无需 Hub；启用**账号级多设备一键授权、离线目录卡、双向 E2EE 邮局 v2 与 Hub 代发 Wake 2.0** 需要 Hub `v0.2.158+`（Schema v13，`features` 含 `private_bots_v2`）。升级 Hub 至 `v0.2.166+` 可额外支持 **跨设备 HTTPS 一次性唤醒链接 `/wake/{ticket}`**、Bot 侧 `miaomo-bot wake --link` 与极简提交自动生成密钥（内存态 30 分钟单次票据，零数据库迁移；未升级 Hub 时桌面端自动降级为本机一次性链接并同步至 Hub）。

## 1. 三步绑定与自动携带通知流程

在「设置 → Bot」右上角点击 **「连接 Bot」** 打开三步向导：

1. **① 设定权限隔离（先定边界，再出命令）**：
   - 勾选 **可见项目白名单**（展示项目名与本地路径，未勾选项目对 Bot 完全不可见），或打开 **「授权所有项目」**（含以后新增的项目，默认关闭）；
   - 按需开启 **允许 Bot 在本机开任务**（默认关闭），开启后可进一步限定 **允许调用的本机 Agent 白名单**（如仅允许 Codex / Claude Code）与 **审批策略**（常规操作可由 Bot 代审批、人不用盯，危险操作始终锁定桌面确认；绝不继承全局「全部允许」）；
   - 选择 **授权有效期**（7 / 30 / 90 天或长期，默认 30 天）。到期后 Bot 立即不能访问本机，剩余 7 天内或到期后可在卡片点 **「续期」**；在「权限隔离」中改有效期会从当时重新计时。升级前已有的授权保持长期有效；
   - 登录团队后默认选「团队 Hub」（内容端到端加密，Bot 在其他电脑或服务器上也能用）；未登录时默认「本机直连」。可展开切换为「本机直连」或「局域网 / Tailscale」。
2. **② 一键复制命令给 Bot（支持配对自动带通知配置）**：
   - 先选品牌（Claude Code / Codex / Grok / OpenClaw / Muse / 其他）。指令会在缺少 `miaomo-bot` 时先运行安装脚本：从 GitHub Release 下载、校验 SHA-256、装到用户目录（macOS / Linux 用 `install-bot.sh`，Windows 用 `install-bot.ps1`）；
   - 提供双模式复制：**「发给 Bot 的接入指令（推荐）」**（整段可直接贴给 Muse / Claude / Codex / Grok Bot 对话框）与 **「仅终端命令」**（单行 `miaomo-bot pair ...`）；
   - **配对自动携带通知**：Bot 执行 `miaomo-bot pair` 时可直接附加 `--wake-url <通知地址>`（可选 `--wake-secret`、`--wake-auth`、`--wake-as`、`--wake-allow-private`），或提前配置环境变量 `MIAOMO_WAKE_URL`（未传密钥自动生成 48 位随机密钥并回显、本机/内网/Tailscale 地址自动识别，如需显式跳过可加 `--no-wake`）；通知配置随 `pair/claim` 端到端加密到达桌面端并暂存于 `0600` 文件，确认前绝不提前生效；
   - 向导实时等待 Bot 握手（显示 15 分钟倒计时），一旦收到 Bot 配对请求**自动跳到第 3 步**；取消配对会立即清理未完成记录与暂存通知配置，绝不残留僵尸条目。
3. **③ 输入 6 位确认码 + 自动启用通知 + 真实连通校验**：
   - 桌面端不自动代填确认码，防止盲点与中间人劫持；你查看 Bot 端返回的 **6 位确认码** 与 **公钥短指纹**，在 6 格输入框输入核验（支持直接粘贴 6 位数字）；
   - 若 Bot 配对时附带了通知配置，确认弹窗会清晰展示通知地址与网络徽标预览（默认勾选「确认绑定时自动启用该通知配置」），核验 6 位码通过后自动激活并同步至 Hub v2，无需再手动配置唤醒；
   - Hub v2 模式下先完成远端 `bot/confirm` 与 `bot/grant` 成功后再提交本地授权，根治半完成假绑定；
   - 确认完成后立即进入实时握手校验，Bot 执行 `miaomo-bot auth status` 后通过真校验才亮起绿色 **「已连通」**。

## 2. 已绑定状态真实校验（彻底修复假绑定）

- **待确认请求与已绑定列表严格分离**：尚未完成 6 位确认码核验的邀请只停留在独立「待完成的配对请求」区（15 分钟自动过期清理），绝不混入「已绑定的 Bot」。
- **三态真实健康检测（绝不假绿）**：
  - **`已连通`**：已确认授权 + 本机网关正在监听 / Hub 授权有效 + 已收到 Bot 真实认证请求（`last_seen`）；
  - **`待首次连通`**：已通过 6 位确认码或第 2 台设备授权，但尚未收到 Bot 真实认证心跳（提供一键复制 `miaomo-bot auth status` 与 **「验证连接」** 按钮）；
  - **`连接异常`**：本机网关未监听、Hub 已吊销/无此记录、未登录团队 Hub 或白名单项目已全部移除时，直接标红并展示真实原因。
- **CLI 真就绪门禁**：`miaomo-bot auth status` 在 Hub v2 模式下严格核验 `confirmed == true` 且至少存在 1 台已授权设备，未确认前返回退出码 `3`，不再误报 `ready: true`。

## 3. 身份模型与权限隔离边界

- **身份拆分（1 Bot × N Devices）**：每个私人 Bot 全局仅持 1 对 `BotIdentity` 密钥；每台 Miaomo 桌面端仅持 1 对固定的 `DeviceIdentity` 密钥，并在本机维护可读寻址标识 `device_slug`（如 `timonx-mac-mini`、`timonx-pc`）。
- **多设备最小权限接入**：Hub v2 模式下，第 2..N 台电脑在「同账号其他设备已绑定的 Bot」区点击 **「配置权限并接入本机」**，核对指纹并**明确勾选当前电脑的白名单项目与隔离策略**后生效（不继承其他设备目录权限）。
- **严格隔离执行**：
  - 项目白名单：未勾选项目对 Bot 彻底不可见；取消勾选或删除项目后立即中断关联回合与本机任务；
  - 允许调用的本机 Agent 白名单：支持所有已启用的本地内置及自定义 ACP 编码 Agent（按白名单过滤）；
  - 独立 worktree、权限上限与分级 Bot 代审批：Bot 发起的本机任务强制使用独立 Git worktree、默认绝不继承全局 `FullAccess`（远程 Bot RPC 自身亦不可通过 `security_policy` 自行提权至 `full_access`；若由用户在**本机桌面端**审批卡点击「本会话全部允许」或在底部安全策略选择器手动授权 `full_access`，则按桌面本人意愿即时生效并自动放行同回合后续审批）。触发审批时由引擎统一做风险分级：**常规工作区内操作**（测试、构建、本地提交等）标记为 `can_bot_approve: true` / `approval_location: "desktop_or_bot"`，通过 `news.approval_needed` 与 Wake 2.0 通知 Bot 自动代审批，**不弹桌面系统通知/离开转飞书、不切待处理打扰人**；**危险操作**（递归删除 `rm -r`、`sudo`、推送远端/强推 `git push`、`git reset --hard`、管道执行远程脚本、越界写入/敏感凭据路径、扩展系统权限、破坏性云/容器/SQL 操作或插件 `force_human`）强制标记为 `can_bot_approve: false` / `approval_location: "desktop_only"`，弹出桌面危险确认提醒，并由后端硬拒绝 Bot 代批准（仅允许 Bot 拒绝或取消）。已授权 Bot 可在白名单项目内通过 `remote watch` / `remote approvals` 查看待审批详情与风险标记并通过 `remote approve`（或 `remote answer --decision ...` / 明确审批口令）代审批常规操作并留痕「Bot 代审」（待审批期间发送普通非审批文本或 `steer` 一律明确报错，绝不静默 `turn/steer` 返回假成功）；认证通过后的业务错误均随加密响应返回可读原因，不再误报 403；
  - 单机停用 vs 全局吊销：Hub v2 可在单台电脑点「停用本机」（不影响他机），点「全局吊销」通过 Hub SSE `private_bot.revoked` 广播让所有在线设备即时终止关联任务。

## 4. 默认 `0600` 文件凭据存储与已有钥匙串迁移

为避免仅存系统钥匙串导致 SSH、无头 Linux、Docker 或 macOS 后台守护/ad-hoc 更新读不到凭据：

- **默认 `0600` 文件存储**：
  - **`miaomo-bot` CLI**：默认落盘 `~/.miaomo-bot/profiles/<profile>.json`（目录 `0700`、文件 `0600` 原子落盘，启动强制校验权限过宽即拒绝；设置 `MIAOMO_BOT_MASTER_KEY` 时使用 `ChaCha20-Poly1305` 密封为 `.enc`；可用 `MIAOMO_BOT_CONFIG_DIR` 自定义目录；仅显式传 `--store keyring` 或 `MIAOMO_BOT_STORE=keyring` 时才使用系统钥匙串）；
  - **配对前预检**：`miaomo-bot pair` 触发网络 `pair/claim` 前先做写/读/删探针，不可写立即退出绝不浪费 15 分钟票据；同公钥重试幂等返回同一六位码；
  - **桌面端设备与唤醒密钥**：本机固定 `DeviceIdentity` 与唤醒密钥同样默认落盘为 `<data_dir>/bot-device-identity.key` 与 `<data_dir>/bot-secrets/*.key`（`0700`/`0600`），不再因 macOS 钥匙串权限锁死。
- **已有系统钥匙串凭据平滑迁移**：
  - **自动透明迁移**：新版本 `miaomo-bot` 与桌面端首次读取时，若 `0600` 文件尚不存在但系统钥匙串（含旧 `dev.devpulse.*`）中存在已有凭据，会**自动读取并原子迁入 `0600` 文件**；
  - **显式 CLI 迁移命令**：也可主动执行 `miaomo-bot auth migrate`（附 `--remove-keyring` 可在回读校验通过后一并清理旧钥匙串条目）。

## 5. 配对、迁移、发现与多设备命令示例

### 首台设备配对、自检与旧钥匙串迁移
```sh
# 1. 运行桌面端「连接 Bot」向导生成的配对命令（默认存入 ~/.miaomo-bot/profiles/default.json，权限 0600）
#    若 Bot 有通知 Webhook，可加 --wake-url（或提前设置 MIAOMO_WAKE_URL）随配对自动带上，确认后即刻生效
miaomo-bot pair https://hub.example.com/api/bot/v2 --bot <BOT_ID> --ticket <TICKET> --peer-key <DEVICE_PUB> --relay --name Muse --wake-url https://bot.example.com/wake

# 2. 把终端返回的 6 位确认码与指纹发给桌面端，在向导第 3 步输入确认码完成绑定
# 3. 真实连通校验（退出码：0 已确认且就绪 / 3 未配对、未确认或无授权设备 / 4 网络不可达）
miaomo-bot auth status

# 4. 如本机曾使用旧版钥匙串存储凭据，可一键迁移至 0600 文件（加 --remove-keyring 可清理旧钥匙串项）
miaomo-bot auth migrate
```

### 多设备发现、离线排队与反向派活
```sh
# 1 RTT 解密查看全网在线与离线设备的 <device>/<project> 目录卡
miaomo-bot remote devices

# 按 <device>/<project> 精准派活（若项目全网唯一可省略设备前缀）；设备休眠时立即返回 queued_offline=true
miaomo-bot remote start --project timonx-pc/miaomo --agent codex --text '运行单测并汇报结果' --ttl 24h --idempotency-key run-001

# 开启核验交付：由对方电脑自己跑测试、独立审查后再回报。对方没有回显 verify_enabled 时命令直接报错（旧版桌面端不支持）
miaomo-bot remote start --project timonx-pc/miaomo --agent codex --text '给导出加上 CSV 格式' --verify

# 查看或撤销尚未被离线设备认领的排队指令
miaomo-bot outbox list
miaomo-bot outbox cancel <MSG_ID>

# 使用返回的自路由句柄 <dtag>:<task_id> 查进展、纠偏、代审批、停机或看 Diff（自动路由至目标设备；支持白名单项目内任意本机任务）
miaomo-bot remote watch --task <DTAG:TASK_ID>
miaomo-bot remote approvals --task <DTAG:TASK_ID>
miaomo-bot remote approve --task <DTAG:TASK_ID> --decision accept        # 支持 accept / acceptForSession / decline / cancel（亦支持 --allow / --allow-session / --decline / --cancel，默认最新一条待审批）
miaomo-bot remote diff --task <DTAG:TASK_ID>
miaomo-bot remote answer --task <DTAG:TASK_ID> --text '按确认方案继续修改' # 待审批态传 --decision ... 或明确审批口令（如 --text 同意/拒绝）真实代审批，普通正文则明确报错防假成功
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

## 只读任务与归档状态

- `remote start --verify` 开的任务等核验结束才发 `news.turn_done`，正文首行是结论和本任务的未通过项。免验、实测确认、收下与关闭未完成项只能由主人在桌面端操作，Bot 请求一律拒绝；未完成项数量也不会告诉 Bot。
- 普通模式回合结束同样执行确定性未闭环检测（未完成 Todo 步骤、未勾选 `- [ ]`、自承提前收尾或未满足提交/合并要求等），命中时任务置待处理、写入「未闭环」提示并向 Bot 发送 `completed: false, unclosed: true`，避免提前收尾误报完成。
- `remote start --policy read_only` 开的任务禁止修改文件，完成后直接结束，不需要确认；后续回复仍为只读，需要改代码时显式指定其他 `--policy`。
- `remote status --task <任务>` 返回任务状态与 `archived`、`archived_at`；归档后的任务仍可查询。需要桌面端 v0.2.173 及以上。

## 安装与升级 miaomo-bot

- **Windows 自动安装与一键安装（v0.2.177 起）**：Windows 桌面端启动后若检测到本机未安装 `miaomo-bot`，会自动从最新正式版下载、校验 SHA-256 并安装到 `%LOCALAPPDATA%\miaomo-bot\miaomo-bot.exe`，同时自动写入当前用户的 `PATH` 环境变量（新开 PowerShell / 终端窗口即可直接使用）；在「设置 → Bot」顶部检测到未安装时也可直接点 **「一键安装 miaomo-bot」** 或复制 PowerShell 安装命令。「连接 Bot」第 2 步「仅终端命令」同步支持切换 **macOS / Linux** 与 **Windows PowerShell**。
- **自动升级（v0.2.172 起）**：`miaomo-bot` 每天最多检查一次新版，校验 SHA-256 并试运行通过后才替换，失败时保留当前版本。`daemon` 在 macOS / Linux 上升级后自动重启，Windows 在下次启动时生效。设置 `MIAOMO_BOT_AUTO_UPDATE=0` 可关闭自动安装与升级；手动升级用 `miaomo-bot update`。
- **v0.2.171 及更早的版本**没有自升级能力：
  - 装在本机默认位置（macOS / Linux `~/.local/bin`，Windows `%LOCALAPPDATA%\miaomo-bot`）的，由桌面端启动后自动升级；
  - 桌面端生成的配对命令会先把旧版升级再配对；
  - 其他服务器上的旧版需手动运行一次安装脚本：macOS / Linux 执行 `curl -fsSL https://raw.githubusercontent.com/Timonx-xx/miaomo/main/scripts/install-bot.sh | sh`，Windows PowerShell 执行 `irm https://raw.githubusercontent.com/Timonx-xx/miaomo/main/scripts/install-bot.ps1 | iex`。已在运行的 `daemon` 需重启一次。
- **凭据文件权限**：macOS / Linux 为 `0600`；Windows 关闭权限继承，只允许当前用户与 SYSTEM 访问，旧文件在下次读取时自动收紧。

## 6. 崩溃安全守护（`daemon`）与极简唤醒配置（Wake 2.0）

- **先执行后 ACK（零丢消息）**：`miaomo-bot daemon --handler /path/to/handler` 拉取时先领 60 秒租约（`taken`），将 JSON 写入 handler 标准输入并等待子进程退出码：`0` 自动 `ack handled`、`77` 自动 `ack refused`（附首行脱敏 stderr 原因，桌面即时失败不再干等超时）、其他非零或崩溃自动 `nack` 退回队列重投。
- **配对自动带通知（免二次设置）**：在 `miaomo-bot pair` 附带 `--wake-url <地址>`（或环境设置 `MIAOMO_WAKE_URL`）即可将通知配置端到端加密随配对送达桌面端；未传 `--wake-secret` 时自动生成 48 位随机 HMAC 密钥并在输出返回，本机/局域网/Tailscale 地址自动放行；桌面端输入 6 位确认码核验通过后自动启用并同步至团队 Hub v2。
- **极简桌面配置 + 高级项折叠**：
  - 在「设置 → Bot」每张已绑定 Bot 卡片顶层点击 **「唤醒配置」** 打开弹窗，默认展示 **Webhook 地址** 与可选的 **Authorization**（只粘贴 token 会自动补 `Bearer `；其他格式填写整行 `Authorization: 内容`；已配置时留空保持不变，可替换或点「清除鉴权」。Hub v2 的留空沿用需要同时升级 Hub，旧版 Hub 会提示重新填写）：首次保存自动生成 48 位安全密钥、修改地址自动沿用既有密钥与 Authorization、输入本机/内网/Tailscale 地址自动识别；支持一键「发送测试唤醒」与「清除」。
  - **高级选项默认折叠**：按需展开查看或修改 HMAC-SHA256 签名密钥（随机生成/复制）、可选角色过滤 `as_role` 与「允许本机回环 / 局域网 / Tailscale」开关。
  - **一次性网页配置链接（默认折叠，30 分钟单次有效）**：适合手机或其他设备浏览器填写——展开后一键签发 30 分钟单次有效链接（本机/局域网模式托管于本机网关 `/wake/{ticket}`；Hub v2 模式托管于团队 Hub HTTPS `/wake/{ticket}`，未升级 Hub 时自动降级为本机链接并同步至 Hub）；独立网页同样采用「Webhook 地址 + 高级选项折叠」，合法提交后原子保存并立即失效（桌面可随时点「重新生成链接」签发新的；网页中 Authorization 留空表示不携带），完成页支持一键复制自动生成的签名密钥；桌面弹窗自动感知生效。
  - **直接 POST 一次性链接**：提交 JSON `{"url": "https://bot.example.com/wake", "auth_header": "Bearer <token>"}`；鉴权字段也可写作 `authorization` 或 `key`，`url` 里可以直接粘贴整段 curl。v0.2.180 起先试响：对方返回 2xx 才保存并作废链接，失败返回 422 和原因，可用同一链接重新提交。返回的 `has_auth_header` 为 `true` 表示鉴权已保存。
  - **所有设备共用一份（v0.2.180 起，需升级 Hub）**：走团队 Hub 的 Bot 只有一份唤醒配置，任一设备修改或清除后全部生效。本机直连的 Bot 仍需在每台电脑上分别配置。
  - **失败重试**：按 2 秒、5 秒、15 秒、1 分钟、5 分钟退避，Hub 共试 10 次后提醒主人；有新消息时重新开始。
  - **唤醒请求体**：`bot_id`、`device_id`、`as_role`、`intent`、`waiting_count`（同 `pending_count`）、`wake_id`、`timestamp`、`text`。`text` 可直接作为提示词，不含消息正文。
  - **Bot CLI 便捷唤醒**：Hub v2 模式下 `miaomo-bot wake` / `miaomo-bot wake --link` 可申请 30 分钟一次性链接转交主人填写；直接命令行配置时 `miaomo-bot wake --url <URL>` 亦支持省略 `--secret` 自动生成密钥。
  - 在 Hub v2 模式下，唤醒配置会加密同步至 Hub `hub_bot_wakes`：任意设备推送新信件或 `SessionNews` 到 `to_bot` 时，即便桌面随后休眠，也由 Hub 统一发送无明文 HMAC-SHA256 签名唤醒请求（附 `X-Miaomo-Signature`、`X-DevPulse-Signature`、`X-Miaomo-Timestamp`、`X-Miaomo-Wake-Id`）。

- **整段粘贴**：在 Webhook 地址框粘贴 curl 命令或平台给出的说明，会自动拆出地址与 `Authorization`；保存后自动发送一次测试，未送达时配置仍会保留并说明原因。

### 让 Claude Code / Codex 自动收到新消息

```sh
miaomo-bot hook claude --install     # 写入 ~/.claude/settings.json
miaomo-bot hook codex --install      # 写入 ~/.codex/hooks.json
miaomo-bot hook claude --uninstall   # 只移除自己写入的条目
```

打开会话、提交消息或准备结束时，会把你发给 Bot 的新消息带入上下文。修改前会备份原文件（`.miaomo-bak`）；`--dir` 可只对某个目录生效，`--profile` 指定 Bot 身份。Codex 可能要求先信任该钩子。由 Miaomo 启动的 Agent 不会触发，避免重复。

## 7. 零知识隐私与换服恢复

Hub 只存储经过 Ed25519 + X25519 + ChaCha20-Poly1305 签名加密的 `miaomo-bot-v2` 帧（将 `device_id` 纳入 AEAD AAD 防止跨机重放）与加密目录卡 `sealed_catalog`，看不到任何项目名、路径、提示词或回复；非本人账号（含团队管理员）访问私人信箱恒返回 `404`。Hub 灾备快照（L2）同步覆盖 `hub_account_bots` 与多设备授权目录卡；换服后用 `miaomo-bot endpoint https://新域名/api/bot/v2` 更新地址即可继续使用。


远程 MCP 连接器是例外，见下节。

## 8. 远程使用

入口在「设置 → Bot」下方，需登录团队，Hub 为 v0.2.170+（Schema v14）。

### 管理我的其他电脑

1. 在被管理的电脑上找到对方设备，核对指纹后打开 **「允许它管理本机」**。默认全部关闭，且只对同一账号的设备开放。
2. 在另一台电脑点 **「管理 Agent」**：可查看、检测、安装、升级、启停 Agent，也可把已绑定的 Bot 授权到那台电脑的指定项目。
3. 对方重装后身份会变化，需重新核对指纹才能继续。

请求端到端加密，10 分钟未送达即失效。不支持远程派活、读取文件或修改代理；登录 Agent 仍需在那台电脑上完成。

### 手机签批

点 **「配对手机」** 并扫码，10 分钟内有效。之后在手机网页查看待审批请求并批准或拒绝，每次都由手机私钥签名，电脑核对签名与请求内容后才执行。

- 电脑需开机并运行 Miaomo；请求内容仅以密文经过 Hub，短时保存。
- **手机不会收到推送**，需打开网页查看。网页须通过 HTTPS 访问。
- 手机丢失时在同一处点 **「移除」**。

### 远程 MCP（claude.ai 等）

1. 点 **「新建」**，选择项目、审批严格度与有效期。
2. 点 **「连接客户端」**，在客户端添加自定义连接器并填入地址，在授权页输入一次性连接码（10 分钟有效）。
3. 可用工具：列出设备、派活、列任务、查看进展、回复、看 Diff、停止。**不能代你审批**，待审批时只能在桌面或手机处理。

> **数据边界**：云端客户端无法自行保管设备密钥，因此连接器密钥由团队 Hub 保管，Hub 管理员技术上能看到经过它的任务内容，客户端厂商也会收到工具返回的结果。介意时请使用普通 Bot。停用开关会立即断开已连接的客户端。
