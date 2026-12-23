---
category: guide
tags: ["飞书", "文档绑定", "OAuth", "知识库"]
covers: ["crates/devpulse-core/src/feishu.rs", "crates/devpulse-runner/src/feishu/mod.rs", "crates/devpulse-hub/src/feishu.rs"]
---

# 飞书文档绑定与配置指南（个人版先行 · 团队版预留）

> 为项目绑定飞书 Buglist（多维表）、需求文档（云文档/知识库）或电子表格，自动感知文档评论、`@提及` 与条目变更，支持一键带原文上下文转成 DevPulse 派活任务，并把文档内容同步进项目知识库（`docs/feishu/`）。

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
