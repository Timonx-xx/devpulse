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
   - **安全边界**：App Secret、OAuth `access_token` 与 `refresh_token` 均以 Encrypt-then-MAC 独立加密存储在数据目录的 `.feishu-vault.enc`（Unix 强制 `0600` 权限），绝不进入 `devpulse.db`、不进入 GitHub 多设备同步、不落明文日志。
   - 点击「测试连接」验证应用凭证有效。
2. 点击「打开飞书授权」：
   - DevPulse 会在本机临时监听回环回调端口并在浏览器打开飞书授权页；确认授权后自动回跳完成身份绑定（若浏览器被策略拦截，可复制授权链接或手动粘贴回跳 URL / 授权码）。
3. 进入侧栏「飞书文档」：
   - 选择项目 → 点击「绑定文档」→ 粘贴飞书链接（支持 `/base/` 多维表自动枚举全部子表、`/docx/` 云文档、`/sheets/` 电子表格、`/wiki/` 知识库节点），选择默认用途（Buglist / 需求 / 文档；多维表子表会按表名自动识别 Buglist / 需求）。
   - 左侧支持在「全部文档聚合」、单个多维表与任意子表间一键切换；右侧支持按子表分组查看，并按已绑定 `open_id` 精准筛选 `@我`（自动将评论与富文本中的 `ou_...` 解析为真实人名）。
   - 勾选「同步文档正文进项目知识库」后，每次同步会自动写入 `docs/feishu/<类型>-<标题>-<短token>.md`（多维表按子表分节），可在「项目知识库」全文检索，派活时也会自动按相关性附带。
   - 本地轮询默认每 5 分钟执行一次（可在设置调整为 1–30 分钟），感知到新的 `@我` 评论或指派记录时会在侧栏红点与系统通知提醒。
   - 点击任意 Bug / 需求 / 评论 / `@提及` 卡片上的「一键转任务」，自动携带所属子表、飞书状态、优先级、跟进人/提出人、原文直达链接和字段明细进入派活页，创建任务后自动回联该条目状态。

## 3. 团队版预留（DevPulse Hub）

团队部署 `devpulse-hub` 后，中心已预留以下接口（不配置环境变量时默认处于 `reserved` 预留态，不影响个人版使用）：

| 接口 | 用途 |
| :--- | :--- |
| `GET /api/feishu/capabilities` | 查询中心飞书模式（`reserved` / `configured`）与回调路径 |
| `POST /api/feishu/oauth/start` | 签发单次 OAuth `state`（10 分钟过期）并返回授权地址 |
| `POST /api/feishu/oauth/callback` | 校验并消费 `state`，建立 Hub 成员 `user_id ↔ open_id` 唯一绑定 |
| `GET / DELETE /api/feishu/oauth/binding` | 查看或解绑当前成员的团队飞书身份 |
| `POST /api/feishu/events/callback` | 飞书事件订阅 2.0 回调（支持 `url_verification` 挑战、`X-Lark-Signature` 验签、`event_id` 幂等去重，并将 `@提及` 路由到成员 `/api/events`） |

团队管理员在启动 `devpulse-hub` 时配置以下环境变量即可激活中心校验：

```bash
DEVPULSE_HUB_FEISHU_APP_ID=cli_...
DEVPULSE_HUB_FEISHU_APP_SECRET=...
DEVPULSE_HUB_FEISHU_VERIFICATION_TOKEN=...
DEVPULSE_HUB_FEISHU_ENCRYPT_KEY=...
```
