---
title: DevPulse v2 全 Rust 架构与派活/同步契约
status: implemented
related_tickets: [v2-rust, B1, B2, B3, B4, H-5, H-6, H-7, H-8, M-4, M-5, M-6, M-10, M-12, L-1, L-5, L-6, L-8]
date: 2026-12-23
---

# DevPulse v2 全 Rust 架构

## 背景与定案
- 定案：全 Rust 核心（core / runner / hub / Tauri 壳）+ React/TS UI；单人零中心（本地 SQLite）；自托管 hub 做团队协作；
  多设备“同步状态、执行驻留、不搬资产”；不做 Her；派活体验复刻 Hermesh；codex 复用本机官方登录走 app-server。

## 分层
- `devpulse-core`：模型 Space → Project → Task → Session → Turn → TurnItem。ID 为 UUIDv7，时间为 i64 毫秒。
  - 可变行带 `rev` + `origin_device`（行级 LWW 预留）；`turn_items` 只追加，`(session_id, seq)` 唯一，`engine_item_id` 幂等。
  - 所有写入同事务追加 `change_log`（自增 seq 即推送游标）；临时会话（scratch）不写 change_log，转正时补记快照。
  - `project_checkouts` 为本机表：项目在每台设备的路径，不同步。
  - 进程重启时把 running/waiting 回合收敛为 interrupted（agent_crashed），任务置 attention。
- `devpulse-runner`
  - `agents`（多 Agent 发现扫描与驱动，参考 Hermesh 机制）：
    - 21 个内置 Agent 注册表（`codex`、`claude`、`antigravity`、`gemini`、`grok`、`opencode`、`cursor`、`copilot`、`goose`、`cline`、`kilo`、`amp`、`kiro`、`qwen`、`kimi`、`deepseek`、`droid`、`auggie`、`codebuddy`、`junie`、`aider`）+ 自定义 Agent 配置（持久化于本机 `meta["agent_configs"]`，不进同步）。
    - 三类驱动：`CodexAppServer`（原生 `codex app-server`）、`ClaudeStream`/`GrokStream`（原生 `-p --output-format stream-json --include-partial-messages --resume` 流式 CLI）、`Acp`（统一 Agent Client Protocol v1 stdio JSON-RPC，支持 `initialize`/`session/new`/`session/load`/`session/set_model`/`session/set_config_option`/`session/prompt`/`session/cancel`/`session/request_permission`）。
    - `env` 合并当前 PATH、登录 Shell PATH（Unix）/ 注册表 PATH（Windows）与常见工具链及各 Agent 专属安装目录，并发扫描本机已安装 CLI 与版本，复用本机官方登录、零凭据触碰。
    - `agents::version` 负责 Agent 本机版本解析（SemVer 2.0）、上游最新版本并发检测（npm Registry、Anthropic Claude 发布通道、GitHub Releases、PyPI、Homebrew JSON API / `brew info`）、更新状态比对与安全一键升级（按实际安装方式以结构化参数执行 `npm`/`pnpm`/`bun`/`brew`/`brew --cask`/`uv`/`pip`/CLI 自带 `update`/`upgrade`，升级前校验活跃回合与并发锁并停止空闲常驻子进程，升级后重扫版本并清理模型缓存）。
    - `Engine` 支持在新建任务或会话追问时自由切换 Agent 与模型（会话内切换通过 `Store::add_session_for_agent` 在同一工作区新建归属新 Agent 的会话，历史回合归属原会话）。
  - `codex`：定位顺序 `DEVPULSE_CODEX_BIN` → 合并 PATH（登录 Shell / Windows 注册表 PATH）→ 常见目录；npm 垫片穿透到
    `@openai/codex-<platform>/vendor/<triple>/bin/codex(.exe)`。探活只读 `account/read {refreshToken:false}`。
  - `appserver`：stdio 换行 JSON-RPC；`account/chatgptAuthTokens/refresh`、`attestation/generate` 反向请求一律 -32601。
  - `engine`：单个共享 app-server 进程，按 threadId 路由。
    - 首轮/追问 `turn/start`（clientUserMessageId = 本地 turn id）；运行中追加输入 `turn/steer`（expectedTurnId）；
      `fresh_context` 中断后 `thread/start` 新线程（同工作区）；重启后 `thread/resume {excludeTurns:true}` 续接。
    - 引擎 turn id 通过 turn/start 响应或首个带 turnId 的通知绑定到等待中的本地回合（容忍乱序）。
    - `item/completed` 落库；delta / item/started / turn/plan/updated / turn/diff/updated 只推实时事件；回合结束时计划快照落为 todo 条目。
    - 审批：`item/commandExecution|fileChange|permissions/requestApproval` → approval_request 条目 + 任务 attention；
      权限允许时仅回传所请求的非空权限（turn / session），拒绝不授权。决定后回包并追加 `approvalResolved` notice 条目。其他反向请求回 -32601。
    - 权限档位：supervised=untrusted / auto=on-request+workspace-write（默认）/ full_access=never+danger-full-access。
    - 工作区：worktree 放在数据目录 `worktrees/<slug>-<短ID>`，分支 `devpulse/<短ID>`，基线 = 创建时 HEAD；
      in_place 基线 = 当前 HEAD；scratch 在 `scratch/<task>` 并 git init 以支持 Diff，临时线程 ephemeral=true 且重启不 resume。删除任务时 worktree 无未提交改动才释放。
    - 转正与派发、删除互斥。空闲后整体重命名至 `tasks/<task>`，保留 Git 基线与文件，事务内更新 cwd、改为 in_place、清空临时线程并补记快照。数据库报错时移回原目录。旧版已转正的 scratch_dir 删除任务时保留目录。
  - `jobs`：作业登记，落本机表 `task_jobs`（不进 `change_log`，随任务删除）。各驱动的命令都登记，Claude 的 Agent / Monitor 工具也登记；`background` 表示已脱离回合运行。
    - 状态只取结构化字段：codex `item/started|completed`、Claude `task_started` / `task_notification` / `tool_use_result`、ACP `tool_call`（kind=execute）。不从命令输出里猜。
    - 输出保留末尾 64 KiB；运行中读实时缓冲或 Claude 给出的输出文件。UI 经 `JobUpdated` 事件更新列表，输出按需查询。
    - Claude 后台任务结束后会自动续跑一轮并多发一个 `result`，回合之间由 `pump_background` 读掉并记入上一回合，否则下一回合会误用它；续跑期间需审批的工具一律拒绝。最长等待 2 小时。
    - 回合结束：codex 仍在运行的命令转为后台，其他驱动的前台命令记为停止。会话进程退出或应用重启时，运行中的作业记为停止。
  - `fork`：会话分叉。`Store::copy_ended_turns` 把来源任务各会话已结束的回合与条目复制到新任务（新 ID、原时间，不复制用量与知识库注入提示），来源只读；复制的回合不重复计入用量与时长统计。
    - 工作区：项目任务基于来源工作区的 HEAD 新建 worktree，不带未提交改动；临时会话、空工作区、转正任务的目录在数据目录下，整目录复制。
    - 上下文在首次派活时送达，状态存本机 `meta` 的 `task_fork:<id>`。Codex 用 `thread/fork` + `lastTurnId`（来源运行中也可用）；失败或其他 Agent 则随首条消息附带文字历史（上限 4.8 万字符，先舍弃最早回合，从最近一次新上下文算起）。
  - `git`：调用本机 git CLI（GIT_TERMINAL_PROMPT=0）。合并预检和执行前检查源 worktree，未提交时阻断。合并和拉取使用 `refs/devpulse/undo/<ms>`。
    删除分支默认 -d，未合并返回 needs_force，二次确认后才用 -D。撤销删除按 `refs/devpulse/restore/<ms>/<branch>` 重建分支，保留当前工作区。
  - `project`：内置提示词 `prompts/base.md`（git/文档规范）作为 developerInstructions 注入；docs 骨架；合并前钩子
    （Conventional Commits、疑似密钥=block、docs 未同步、`.devpulse/hooks/pre-merge*` 自定义钩子非零=block）。
  - `kb_qa`：项目知识库只读多 Agent 流式问答。`knowledge::retrieve_for_qa` 融合当前阅读文档、全文关键词命中、词元 TF-IDF 相关度与项目概览兜底并附带知识库目录清单，`retrieve_for_qa_selected` 支持发送前严格按用户编辑后的 `selected_paths`（可逐个删除默认条目、自由搜索勾选任意知识库条目或清空为 0 篇，路径仅限已发现知识库条目）组装正文上下文；支持探测本机 `codex`（复用共享 `app-server` 的 `read-only` + `ephemeral` 线程并支持选模型/推理强度）、`claude`（`stream-json` 只读工具白名单）、`opencode` 与 `gemini`，经 Tauri 事件 `dp-kb-qa` 实时流式推送正文/思考增量与状态，支持随时中止且不污染任务栏。
- 团队页允许停止本机任务上报，自动标题和出站标题在本机脱敏。知识库问答中 OpenCode 限制为计划模式和只读工具，Gemini 启用计划模式与沙箱。
- `devpulse-hub`：axum + SQLite 单二进制。argon2 密码，令牌 `dph_…` 以 sha256 存储；首个管理员 `/api/setup`，其余邀请码注册。支持可选初始化口令 `DEVPULSE_HUB_SETUP_TOKEN`，登录按连接 IP 与用户名限流，Argon2 在阻塞线程池中执行，通知与飞书去重事件保留 30 天。
  - 首次初始化与注册在 SQLite IMMEDIATE 事务内复核，邀请码按未过期及剩余次数条件扣减，与建号、签发令牌同事务。
  - 登录按去空格、忽略大小写的用户名计数，60 秒固定窗口内失败 5 次后返回 429，成功清零。令牌自签发起 30 天失效，POST /api/logout 吊销当前令牌。旧库追加 disabled_users、login_failures 与索引。
  - POST /api/members/{id} 仅管理员可管理他人，支持 role、disabled、revoke；DELETE /api/members/{id} 仅管理员可永久注销他人（不可注销自己），同事务清理令牌、停用标记、团队任务、待投递事件、飞书绑定与登录失败计数并作废其签发的有效邀请码；历史胶囊通过 LEFT JOIN 保留并显示为「已注销成员」。停用、变更角色或主动吊销清除全部令牌，降级及停用使其发出的有效邀请码作废。
  - 邀请码管理：`POST /api/invites`（校验 `role`、`max_uses` 1–100、`ttl_hours` 1–720）、`GET /api/invites`（返回 `active|used_up|expired|revoked` 状态、创建人名与作废时间）与 `DELETE /api/invites/{code}`（兼容 `POST /api/invites/{code}/revoke`）立即作废；旧库启动自动补齐 `invites.revoked_at` 列。
  - 容器化部署：`Dockerfile` + `docker-compose.yml` + `.dockerignore`，支持 `DEVPULSE_HUB_LISTEN` / `DEVPULSE_HUB_DATA` 环境变量默认值、`--healthcheck` 轻量健康检查与 `SIGINT`/`SIGTERM` 优雅退出；教程见 `docs/hub-deploy.md`。
  - 胶囊仅收发双方可查看、回复。收件人 open → accepted / declined、accepted → done，发件人 done / declined → open。状态、历史与提醒同事务。
  - 胶囊支持结构化现场（`capsules.context_json`，容器内版本化 `version=2` 兼容 `schema_version`，旧库无损自动补列 `expires_at`）：
    - **风险止漏（P0）**：
      - Runner 日志环境对齐（`devpulse-runner::env_guard`）：PDS 只读中继与 Grafana/Loki MCP 端点均按任务绑定提单/胶囊目标环境（`target_env`）；省略环境参数时非生产单自动对齐目标环境、无环境时禁止默认查 `prod` 生产日志、`test` 等非生产单据查询 `prod` 日志直接拦截（0 次穿透）。
      - Hub SSE 胶囊隔离（`stream.rs` / `main.rs`）：禁止 `notify_team("capsules.updated")` 全员广播；持久化胶囊事件与实时信号均按当前 `projects::can_access_project` 过滤，撤权立即失效（实时推送与断线重连回填均为 0 条），且总线仅发事件类型、项目、短码与更新时间，严禁胶囊正文、标题、回复或 Patch 上总线。
    - **瘦身 v2 与兼容迁移（P1-P4）**：
      - 发送端默认采集瘦身 v2 现场（`code_pointers` 按仓一条、完整 SHA、≤20 关键文件 + 截断标记、`conclusion` ≤300 字、`env_evidences`、`ops_summary` 免仓业务/运维摘要与未验证标注、`result_ref` 短结论指针），不再默认采集 `recent_commits` 历史串、内联 `diff.summary` 或完整任务结果全文；常规单仓写入经 `normalize_for_v2_write` 渐进压缩至 ≤2 KiB，超硬限拒绝且不静默丢失唯一验收要点，同时返回明确 `trim_notices`。
      - 列表接口分页（`limit`/`offset`）并仅返回轻量摘要与计数；历史 v1 现场仅做无损读取投影（不批量改库），保留 `summary`/`environment`/`revision` 别名，`?include_legacy=1` 仅对授权详情脱敏展示旧扩展字段。
      - 接收端 `prepare_restore_with_context` 严格核对远端归属（防同名异仓）、支持浅克隆按精确 SHA 补取、**禁止分支漂移静默替换目标提交**；`kb_mcp` 对同任务相同文档分页/不可变提交 Diff 做按需去重。
      - **可选未推送 Patch 临时附件（P3）**：项目开关 `hub_projects.allow_unpushed_patch` 默认关闭；仅允许有仓权限的指定接收人（不支持待认领池）、排除已推送提交/敏感/忽略/二进制/生成物、双端密钥扫描 fail-closed、上限 64 KiB 与 ≤24h（且不超胶囊有效期）、独立表 `capsule_patch_attachments` 经 Encrypt-then-MAC 域分离加密存储，现场仅留非授权 `patch_attachment` 元数据，下载复验双方项目权限与 SHA-256，接收端仅只读预览不自动应用亦不送模型，撤销/过期立即清理。
      - **任务结果按需拉取（P4）**：飞书派活回报拆分短结论 `result_summary`（剔除偷渡 diff/日志块）与 `result_full`，新增所有者专属分页接口 `GET /api/feishu/dispatches/{id}/result` 与本机命令 `task_read_result_page`。
  - 胶囊编号 `#H-<no>` 全局递增；事件表按收件人投递，`/api/events?after=` 游标轮询（after<0 只取游标）。
  `/api/tasks/sync` 按 (user, device) 全量快照，仅元数据。项目远端在本机入库、任务和胶囊发送、Hub 写入及返回时统一拒绝本地路径并清除 userinfo、查询串与片段，启动时清理旧记录。
- 桌面壳：Tauri 2，命令层见 `apps/desktop/src-tauri/src/lib.rs`；引擎事件经 `dp-event` 推给 UI；窗口失焦时发系统通知。
  hub 访问经 Rust 侧 reqwest(rustls) 代理（避免 webview 混合内容/CORS），路径限制 `/api/` 前缀。

## 团队策略和派活回调
- 桌面端通过 `PUT /api/projects/{id}` 更新偏离策略，通过 `PUT /api/team` 更新钩子策略。仅当 Hub 回显值与请求一致时提示成功。
- 团队飞书审批和执行确认要求当前有效的执行人绑定与发卡身份一致。停止允许仍有绑定的执行人、发起人和管理员。桌面端领取成功后才能上报结果，终态忽略迟到回报。
- Grafana 变更服务地址时须重新提供令牌或显式清除原令牌。

## 飞书多维表写入与重试

- 本地迁移 `0012` 和 Hub 启动迁移创建 `bitable_operations`、`bitable_writes`。意图、目标摘要、逐条回执和完成响应只存当前数据库，不进入跨设备同步。
- 团队需求按项目、用户和 `idempotency_key` 去重，个人模式按项目和键去重，旧客户端缺键时使用请求摘要。相同键的内容不同或同进程并发提交时拒绝。桌面端只在 localStorage 保存待确认请求的摘要和随机键，收到成功响应后移除。
- 群提单按发送人和消息 ID 去重，缺少消息 ID 时用事件 ID。飞书新增记录前持久化每行 UUIDv4 `client_token`，这是外部协议参数。业务实体仍用 UUIDv7。缺失回执时按标识查原表，已有回执直接复用。轮询跳过进行中的写入标识。
- 需求批次和完成响应在同一事务提交。群提单依靠项目和飞书源记录的唯一约束收敛。外部请求期间不持有 SQLite 锁。

## 飞书文档绑定契约（个人版先行、团队版预留）
- 领域与本地存储：`devpulse-core::feishu` + 迁移 `0004`/`0005`（`feishu_bindings` 含 `tables_json`、`feishu_items` 含 `table_id`/`table_name`，均为本机表，不写 `change_log`，不随 GitHub 同步外传）。
- 桌面 Hub 令牌按 space_id 写入系统凭据库（Windows Credential Manager、macOS Keychain、Linux Secret Service），凭据内绑定中心地址。启动时迁移 SQLite 和旧飞书保险箱中的令牌，校验后清理旧值，系统库不可用时不回退写盘。
- 凭据隔离：`devpulse-runner::feishu::secrets::SecretVault` 使用 ChaCha20-Poly1305（v1 验证通过后自动升级）将 `app_secret`、`user_access_token`、`user_refresh_token` 存于数据目录 `.feishu-vault.enc`（Unix 0600，主密钥 `.feishu-vault.key` 0600，析构 `zeroize`）；`SecretString` 的 Debug/Display 恒输出 `[REDACTED]`，所有错误回传前经 `vault.redact` 脱敏；绝不落 SQLite 或明文日志。
- 个人版直连：`devpulse-runner::feishu::FeishuService` 支持本机回环 OAuth 授权（默认 `http://127.0.0.1:17879/feishu/oauth/callback`，180 秒超时、单次 state 校验，附手动粘贴回调 URL/授权码兜底）、后台本地轮询（枚举多维表 Base 全部子表与电子表格工作表、解析 `docx` / `bitable` / `sheet` / `wiki`、收割多维表人员映射并结合 `/contact/v3/users/batch` 解析 `@ou_...` 为真实人名、按绑定 `open_id` 精确识别评论/富文本 `@提及` 与跟进人指派）、自动同步全部子表正文进项目知识库 `docs/feishu/*.md`（内容哈希去重），以及条目按子表分组展示并一键带所属子表/状态/跟进人/原文链接完整上下文转 DevPulse 任务。
- 团队版预留：`devpulse-hub` 新增 `feishu_member_bindings` / `feishu_oauth_states` / `feishu_webhook_events` 与 `/api/feishu/{capabilities,oauth/start,oauth/callback,oauth/binding,events/callback}`，凭一次性 state 与 code 向飞书换取用户身份。回调未配置凭据时拒绝，支持 `url_verification`、`X-Lark-Signature` 验签后 AES-256-CBC 解密、`event_id` 幂等去重与按绑定 `open_id` 路由进 `/api/events`；配置指南见 `docs/feishu-docs.md`。

## PDS MCP 可选只读数据源契约
- 定位与按项目隔离：`devpulse-runner::pds` 将 PDS 降级为可选只读 MCP 数据源插件，**绝不参与登录鉴权**；配置存于本地 `meta["pds_mcp_config"]`（不进 `change_log` 与同步），默认关闭开关，开启后仅需填 PDS 地址、环境变量名（默认 `DEVPULSE_PDS_MCP_TOKEN`）与 `enabled_project_ids`。
- 环境变量凭据：令牌统一走操作系统环境变量，绝不落 SQLite 或磁盘文件；Windows 实时读取 User/Machine 注册表并提供一键打开系统环境变量窗口（`rundll32.exe sysdm.cpl,EditEnvironmentVariables`），Unix 回退读取登录 Shell 环境变量；设置页提供不落盘的变量名/值/命令复制助手。
- 线程级只读注入仅在项目授权有效且有非空只读工具列表时启用。Runner 按项目分配回环 MCP 地址，逐次核对授权与白名单并附加上游凭据。共享 Codex、ACP 和 Stream CLI 不透传 PDS 令牌。探测按地址和变量名匹配后仅合并探测字段。详见 `docs/pds-mcp.md`。

## GitHub 私有仓同步契约
- 领域层 `devpulse-core::sync`（含 `sync::merge` 整行三方合并与迁移 `0008` 的 `sync_bases` / `sync_conflicts` / `sync_project_aliases`），传输层 `devpulse-runner::sync`，桌面壳每 120 秒一轮（失败指数退避）。教程见 `docs/github-sync.md`。
- 导出是**结构化白名单**，不做自由文本脱敏：提示词、回复、failure_message、remote_url、路径、自定义分支一律不出本机；任务标题**默认不共享**，仅当本地 `meta["sync_share_task_titles"] = "1"` 时携带限长清洗后的 `title` 字段（`#[serde(default, skip_serializing_if = "Option::is_none")]` 向下兼容）。仓库只传归一化地址（忽略协议、用户名、默认端口、`.git`、尾斜杠与大小写）的 UUIDv5（`repo_key`）。
- 布局 `devices/<设备ID>/{device.json,log/<首seq>.jsonl}`，每台设备只写自己的目录。记录 `seq` = 来源设备 `change_log.seq`，可选附带 `base_rev`/`base_origin` 以区分顺延更新与并发分支。
- **三方行级/字段级冲突合并**：同实体不同字段（行）并发改动基于 `sync_bases` 自动合并并写回 `change_log` 传播；同字段（行）并发冲突按 `(已删除, rev, origin_device)` 收敛暂态值，同时将本机与远端双版本持久化至 `sync_conflicts`，由用户在设置页选择保留本机、采用远端或逐字段合并（`sync_resolve_conflict`）。会话/回合保持单写者，任务只能由执行设备删除。
- **跨设备同仓项目识别合并**：两设备各自登记同一仓库（`repo_key` 一致）时，按不可变全序键 `(created_at, id)` 确定性选定规范项目，迁移检出路径、任务、飞书绑定及条目、需求批次及条目、偏离报告与 PDS/Grafana 启用项并写入 `sync_project_aliases`，后续任务引用自动改挂至规范项目。
- **本地登记与团队项目归并**（`store/project_merge.rs`）：同一团队空间内，团队项目同步后、登记目录后及启动时，把同一项目的本地登记并入团队项目（复用 `merge_project_into`，旧 ID 记入 `sync_project_aliases`）。判定依次为同仓库、同本机目录、中心标识（`projects.hub_slug`）与本地项目名一致；仓库地址冲突、两侧绑定不同目录或同时命中多个团队项目时不归并。跨空间不合并数据，仅由 `list_projects` 标注 `group_id`，前端 `src/projects.ts` 统一合并展示，连接器勾选对两侧同时生效。
- **同步仓历史压缩**：提交数满 200 且距上次压缩 ≥ 24h 自动触发（亦支持 `sync_compact_now` 手动触发），用 `git commit-tree` 将窗口之前旧提交 squash 为单一根提交并逐条重放保留最近 50 条提交，强校验树对象一致后以 `--force-with-lease` 原子推送，并发写入时自动让步；其他设备经 `fetch + hard reset` 透明适配。
- 推送进度以远端自己日志的末条 seq 为真相（`sync_peers.push_cursor` 仅作展示）；拉取游标按设备存于 `sync_peers.pull_cursor`(JSON)，与导入同事务。格式不兼容时递增 `SYNC_FORMAT`，旧客户端跳过该设备目录。仓库地址仅允许 github.com 两种规范写法，推送与压缩前匿名探测，公开仓拒绝。

## 已知未做
- 同步：GitHub 以外托管。
- 会话跨设备迁移；队列（queue）意图。

## 本机接口文档与团队生命周期

- 可选 Apifox CLI 导出至临时目录，仅缓存筛选后的只读摘要于用户目录 `.devpulse/apifox/`，按 Git 公共目录或非 Git 项目路径散列隔离。虚拟路径 `@apifox/` 复用知识库检索与相关性派活，不进入 Hub 或 Git。
- Hub 的 POST /api/team/leave 在即时事务内拒绝超级管理员并复用账号注销清理。POST /api/team/close 仅超级管理员可用，写入单行 team_closure.closed_at 毫秒时间戳、停用全员、撤销令牌与邀请并关闭飞书入口。健康检查仍可读 closed，原数据目录不能重新初始化。

## Hub 协议、恢复与离线发送

- 匿名 health 返回 protocol_min / protocol_max。桌面协议 1 先检查范围，带 X-DevPulse-Protocol 调用业务接口和 SSE。缺少范围时要求先升级 Hub。兼容矩阵和冷恢复见 docs/hub-deploy.md。
- Hub 使用 SQLite user_version 2，后续迁移须递增 upgrade::VERSION。已有文件库跨版本时先备份，迁移返回错误则恢复并退出。配套密钥需随卷另行保存。
- POST /api/members/{id}/transfer 已停用并返回 410。离开或注销时未完认领回池、定向退回，历史归属保留。邀请在 expires_at 毫秒即失效。
- 桌面发送团队胶囊时先写本机 meta，按空间与成员隔离，随 HubSyncScheduler 补发。POST /api/capsules 携带 request_id，Hub 在同一事务内保存成员请求回执、胶囊和通知。同键不同内容返回 409。Patch 附件与管理操作不排队。诊断包仅导出固定构建信息和连接统计。
### 桌面会话来源
- 创建时将入口类别、可用的群名与发起人名写入本机 meta 的 `task_source:<task_id>`，随任务删除。仅 TaskDetail / TaskBrief 读取，不进入任务同步。飞书派活取 dispatch 或个人机器人消息，胶囊取 source_meta（需求批次优先），不从历史正文猜测姓名。
- 桌面 task_report 仅在执行设备按改动面板有效基线统计工作区，含未提交文件，列出最近 200 条非合并提交。测试按已记录的命令退出状态统计。
- attach_preview 使用本机文件头识别图片、音视频，最多读取 20 MiB 加一个越界检测字节；音视频仍按普通文件派活，播放器仅使用 data URL。
- TaskBrief.awaiting_confirmation 仅反映当前会话真实等待输入、只读完成或保护性暂停，概览再按任务终态和归档状态过滤。
### Hub 角色、审计与共享中心（Schema v7）
- 超级管理员存 `team_meta.owner_user_id`，`users.role` 仍为 admin。影响他人账号的接口必须在写事务内调用 `owner::guard_target`，含离职轮换。
- 移交走 `/api/team/owner/transfer`，`owner_transfers` 以部分唯一索引保证同时只有一笔待处理，过期在下次访问时落库。
- `audit::log` 与业务同事务，表触发器拒绝 UPDATE 与 DELETE。detail 不写正文、密钥、邀请码和路径。
- 共享中心专属条目的权限只用 `projects::is_project_member`，不用 `can_access_project`（后者放行团队可见项目）。SSE 主题 `store.updated` 同理。
- 未加入项目的管理员只能经 `/api/store/moderation` 取标题与发布者，并可下架、恢复。
- 包校验与 digest 在 `devpulse_core::store_pkg`，`Manifest` 字段按字母序声明，改动会使已有 digest 失效。版本与文件不可变，`store_blobs` 不清理。
- 桌面预览和 Hub 发布共用 `store_scan::inspect_with_mcp`。Hub 写入前用 `enforce_scan` 拒绝拦截项和缺少匹配确认摘要的警告，回滚与恢复也须按现行规则复扫。扫描结果只含位置与类别，警告存 `store_versions.scan_json`，旧版本为空。
- MCP 模板 `store_mcp::McpTemplate` 没有存放值的字段且拒绝未知字段；本机导入经 `from_local` 去值，两端共用 `validate`。
- 本机导入在 `devpulse_runner::agents::store_import`：只读，正文只能按扫描清单内的路径读取；`raw_path` 不上传。
- 桌面端按 `/api/health` 的 `features` 判断能力（`store_mcp`、`store_scan`、`store_history`），协议号仍为 1。

### 核验交付
- `Engine::finish_turn` 是唯一结算点；`Store::set_task_status` 在核验未通过时把 Done 改写为 Attention，其他入口不能绕过。
- 结论由 `finish_acceptance_run` 按落库时的条目重新计算，run_id 不匹配的迟到结果丢弃。「需重新核验」是 `snapshot::worktree_tree` 与结论树哈希的比较结果，不落库。
- 测试命令存 meta `acceptance_verify:{project_id}`。`verify::GATE` 全机串行：核验取写锁，接力验证取读锁。
- 审查在空临时目录运行，只拿原话、清单、Diff 与测试结果；它给出的代码片段和测试名必须由 Runner 在工作区找到才算依据。没有审查结果时不得通过。
- 界面、平台、发布类条目不由模型放行。同时要求合并与发版的条目按发布类处理。
- 核验数据不写 change log，不进 Hub、飞书、胶囊与团队动态。Bot 只拿到本任务的结论与未通过项（`acceptance_for_bot`）。
