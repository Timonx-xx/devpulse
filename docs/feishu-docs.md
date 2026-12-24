---
category: guide
tags: ["飞书", "飞书派活", "长连接", "扫码建应用", "文档绑定", "OAuth", "知识库"]
covers: ["crates/devpulse-feishu/src/lib.rs", "crates/devpulse-core/src/feishu.rs", "crates/devpulse-runner/src/feishu/bot.rs", "crates/devpulse-runner/src/feishu/mod.rs", "crates/devpulse-hub/src/feishu_bot.rs", "crates/devpulse-hub/src/feishu.rs"]
---

# 飞书派活（长连接 + 扫码建应用）与文档绑定指南

> 支持在飞书单聊或群聊中直接 `@机器人` 派活给 DevPulse（个人版本地长连接、团队版 Hub 中心长连接），一键扫码创建企业自建应用、免公网回调地址、受理加 `GLANCE`（👀）表情回应、执行结果与审批均以飞书卡片 JSON 2.0 呈现；同时支持为项目绑定飞书 Buglist（多维表）、需求文档（云文档/知识库）与电子表格。

## 0. 飞书派活：扫码建应用 + 长连接收事件 + 卡片回消息

### 0.1 个人版（本机直连长连接）
无需部署任何服务器或配置公网 HTTPS 回调地址：
1. 打开 DevPulse **「设置 → 飞书」**，在顶部 **「飞书派活（个人版本地长连接）」** 点击 **「扫码创建应用」**。
2. 用手机飞书扫描本地生成的离线 SVG 二维码，一步完成自建应用创建并自动申请最小权限集合（不申请全量群消息 `im:message.group_msg`）、长连接事件（`im.message.receive_v1`、`im.chat.member.bot.added_v1`、`im.chat.member.bot.deleted_v1`）与卡片回调（`card.action.trigger`）。
3. 扫码完成后 DevPulse 自动将 `App Secret` 加密写入 `.feishu-vault.enc`（ChaCha20-Poly1305 + Unix `0600`），绑定扫码人为主人并立即建立本机 WebSocket 长连接；连上后机器人会发首条欢迎卡片。
4. **放开可用范围并拉群测试（扫码应用必做）**：扫码创建的企业自建应用默认「可用范围」仅创建者本人，机器人拉不进群。请按绑定成功页的下一步清单依次完成：① 点击直达链接前往开放平台「版本管理与发布」将可用范围改为全部成员或指定部门并发布版本；② 把机器人拉入目标飞书群；③ 在群里 `@机器人 /help` 测试。若拉群或发消息失败，错误提示会直接指出疑似可用范围未开放并附上开放平台直达链接。
5. 若所在企业受限或使用 Lark 国际版，可展开「手动配置」复制批量导入权限 JSON，填入 `App ID / App Secret` 并生成 6 位认领码（内存暂存、1 小时有效、错 5 次锁定），在单聊发送 `pair <6位码>` 完成认领。

### 0.2 团队版（Hub 中心长连接）
连接 `devpulse-hub` 后，管理员在 **「团队 → 飞书配置」** 或 **「设置 → 飞书」** 中：
1. 点击 **「扫码创建团队应用」**（或复用已有团队应用并开启 **「启用 Hub 中心 WebSocket 长连接」**），保存后 Hub 立即建立唯一中心长连接，无需重启 Hub、无需公网反代回调 URL（原 HTTP 回调 `/api/feishu/events/callback` 仍保留作为备用）。
2. 扫码绑定完成后，按页面下一步清单完成：① 在开放平台修改「可用范围」为全部成员/指定部门并发布版本（附直达链接）；② 把团队机器人拉入目标群；③ 群里 `@机器人` 测试。
2. 团队成员在 DevPulse 桌面端绑定自己的飞书身份后：
   - **单聊机器人**：直接派活到本人在线的 DevPulse 桌面端；
   - **群聊 `@机器人`**：默认派活给发消息本人，若同时 `@某已绑定成员` 则派活给该成员的桌面端；
   - **执行驻留红线**：目标桌面端原子领取任务后在本机隔离 worktree 中调用本地 Agent 执行，**代码、对话与模型凭据绝不上传 Hub**，仅把执行摘要/审批请求回传给 Hub 渲染飞书卡片。

### 0.3 群/单聊派活指令与卡片交互
- **群聊触发**：`@机器人 任务描述` 或引用回复机器人历史卡片（引用回复自动续接对应任务线程，运行中走纠偏、空闲走追问）。
- **单聊触发**：直接发消息即可派活。
- **快捷指令**：
  - `#项目名 任务描述` 或 `/project 项目名 任务描述`：指定本机项目；
  - `/new 任务描述`：强制新建任务而不续接旧会话；
  - `/projects`（个人版）/ `/tasks`：卡片列出本机项目或近期任务；
  - `/stop`（个人版）：中止当前关联任务；
  - `/help`：显示指令速查卡片。
- **卡片回消息与审批**：
  - 受理消息先回 `GLANCE`（👀）表情；
  - 结果以 **卡片 JSON 2.0**（`update_multi: true`）回复，超 20KB 自动按代码块围栏安全分片发送；
  - 任务需要命令/文件修改审批时，推送橙色审批卡片（按钮仅携带短不透明令牌），**仅应用主人（个人版）或执行成员本人（团队版）可点击批准/拒绝**，点后原位改卡并回传 toast。

Hub 团队版飞书派活接口一览：

| 接口 | 权限 | 用途 |
| :--- | :--- | :--- |
| `GET /api/feishu/bot/status` | 登录成员 | 查看中心长连接状态、手动权限 JSON 与最近派活记录 |
| `POST /api/feishu/bot/register/begin` / `poll` / `cancel` | 仅管理员 | 扫码一步创建团队自建应用并加密落库、热启中心长连接 |
| `POST /api/feishu/bot/reconnect` | 仅管理员 | 手动触发中心长连接重连 |
| `GET /api/feishu/dispatches/pending` | 登录成员 | 成员桌面端拉取待领取的飞书派活与已决审批 |
| `POST /api/feishu/dispatches/{id}/claim` | 登录成员 | 原子领取派活任务（防多设备双跑）并更新进展卡片 |
| `POST /api/feishu/dispatches/{id}/result` | 登录成员 | 回传执行结果摘要，Hub 原位改卡或分片卡片回复 |
| `POST /api/feishu/dispatches/{id}/approval` | 登录成员 | 上报审批请求，Hub 发出带短令牌按钮的橙色审批卡 |
| `DELETE /api/feishu/dispatches/{id}/approvals/{approval_id}` | 登录成员 | 确认桌面端已消费飞书审批决定 |

## 1. 在飞书开放平台创建自建应用（约 3 分钟）

个人版无需部署任何服务器，在本机桌面端直接调用飞书开放平台 API：

1. **创建应用**：登录 [飞书开放平台](https://open.feishu.cn/app) → 点击「创建企业自建应用」→ 填写名称（例如 `DevPulse 个人助手`）并创建。
2. **获取凭证**：在左侧「凭证与基础信息」复制 **App ID**（`cli_...`）与 **App Secret**。
3. **配置 OAuth 重定向 URL**：进入左侧「安全设置」→ 在「重定向 URL」中添加本机回环回调地址：
   ```text
   http://127.0.0.1:17879/feishu/oauth/callback
   ```
   （如端口 `17879` 冲突，可在 DevPulse「设置 → 飞书文档」修改端口后同步替换此处端口号。）
4. **开通只读权限**：进入左侧「权限管理」→ 开通以下**用户身份 / 应用身份只读权限**（不申请任何写文档权限）：
   - `docx:document:readonly`（查看云文档）
   - `bitable:app:readonly`（查看多维表格）
   - `sheets:spreadsheet:readonly`（查看电子表格）
   - `drive:drive:readonly`（查看云空间文件与评论）
   - `wiki:wiki:readonly`（解析知识库节点）
   - `contact:user.base:readonly`（获取本人基础身份信息用于识别 `@我`）
5. **发布版本**：进入左侧「版本管理与发布」→ 创建版本（如 `0.1.0`）→ 提交发布。自建应用仅面向自己或小团队使用时，设置好「可用范围」包含自己即可生效。

## 2. 在 DevPulse 中启用（个人版）

1. 打开「设置 → 飞书文档」：
   - 填写 **App ID** 与 **App Secret** 并点击「保存配置」。
   - **安全边界**：App Secret、OAuth `access_token` 与 `refresh_token` 与本机 Hub 登录令牌均以 ChaCha20-Poly1305 加密存储在数据目录的 `.feishu-vault.enc`（Unix 强制 `0600` 权限），绝不进入 `devpulse.db`、不进入 GitHub 多设备同步、不落明文日志。
   - 点击「测试连接」验证应用凭证有效。
2. 点击「打开飞书授权」：
   - DevPulse 会在本机临时监听回环回调端口并在浏览器打开飞书授权页；确认授权后自动回跳完成身份绑定（若浏览器被策略拦截，可复制授权链接或手动粘贴回跳 URL / 授权码）。
3. 进入侧栏「飞书文档」：
   - 选择项目 → 点击「绑定文档」→ 粘贴飞书链接（支持 `/base/` 多维表自动枚举全部子表、`/docx/` 云文档、`/sheets/` 电子表格、`/wiki/` 知识库节点），选择默认用途（Buglist / 需求 / 文档；多维表子表会按表名自动识别 Buglist / 需求）。
   - 左侧支持在「全部文档聚合」、单个多维表与任意子表间一键切换；右侧支持按子表分组查看，并按已绑定 `open_id` 精准筛选 `@我`（自动将评论与富文本中的 `ou_...` 解析为真实人名）。
   - 勾选「同步文档正文进项目知识库」后，每次同步会自动写入 `docs/feishu/<类型>-<标题>-<短token>.md`（多维表按子表分节），可在「项目知识库」全文检索，派活时也会自动按相关性附带。
   - 本地轮询默认每 5 分钟执行一次（可在设置调整为 1–30 分钟），感知到新的 `@我` 评论或指派记录时会在侧栏红点与系统通知提醒。
   - 点击任意 Bug / 需求 / 评论 / `@提及` 卡片上的「一键转任务」，自动携带所属子表、飞书状态、优先级、跟进人/提出人、原文直达链接和字段明细进入派活页，创建任务后自动回联该条目状态。

## 3. 团队版配置（DevPulse Hub）

团队部署 `devpulse-hub` 后，管理员可直接在 DevPulse 桌面端 **「团队 → 飞书配置」** 或 **「设置 → 飞书文档」** 在线配置团队版飞书凭证（**不再依赖环境变量**，保存后立即生效、无需重启 Hub）：

1. 填写团队飞书自建应用的 **App ID**、**App Secret**、**Verification Token** 与 **Encrypt Key** 并点击「保存团队飞书配置」。
2. **安全存储边界**：`App Secret`、`Verification Token` 与 `Encrypt Key` 在 Hub 端采用 Encrypt-then-MAC（SHA-256 CTR + RFC 2104 HMAC-SHA256，按字段域分离密钥 + 随机 16 字节 nonce）加密存入 `hub.db` 的 `feishu_config` 表；32 字节主密钥保存于 Hub 数据目录的 `.hub-secret.key`（Unix 强制 `0600` 权限）。所有接口仅返回脱敏状态，绝不回显明文密钥。
3. 在配置页一键复制展示的 **事件订阅回调地址**（`<Hub地址>/api/feishu/events/callback`），粘贴到飞书开放平台 **「事件与回调 → 事件配置 → 请求地址」**（如 Hub 前置了公网 HTTPS 反代域名，替换为公网域名即可，路径保持不变）。

Hub 团队版飞书接口一览：

| 接口 | 权限 | 用途 |
| :--- | :--- | :--- |
| `GET /api/feishu/capabilities` | 登录成员 | 查询中心飞书模式（`reserved` / `configured`）与回调路径 |
| `GET / PUT / DELETE /api/feishu/config` | 仅管理员 | 查看脱敏配置视图、加密保存/局部更新或清空团队飞书 4 项配置 |
| `POST /api/feishu/oauth/start` | 登录成员 | 签发单次 OAuth `state`（10 分钟过期）并返回授权地址 |
| `POST /api/feishu/oauth/callback` | 登录成员 | 仅接收 `state` 和 `code`。Hub 消费当前成员的一次性状态，向飞书换取身份，建立 Hub 成员 `user_id ↔ open_id` 唯一绑定 |
| `GET / DELETE /api/feishu/oauth/binding` | 登录成员 | 查看或解绑当前成员的团队飞书身份 |
| `POST /api/feishu/events/callback` | 飞书回调 | 事件订阅 2.0 回调（未配置 Token 和 Key 时拒绝请求，配置 Key 后先验签再解密 AES-256-CBC 信封，支持 `url_verification` 挑战、`X-Lark-Signature` 验签、`event_id` 幂等去重，并将 `@提及` 路由到成员 `/api/events`） |


个人版同步遇到超过 5 页的正文或多维表、超过 12 张工作表或单表超出 200 行 × 26 列时会报告超限。评论读取失败会在绑定条目显示警告。旧版本地保险箱在首次成功读取后升级，升级前请备份数据目录，旧版客户端不能读取新格式。
