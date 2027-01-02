# 变更记录

## devpulse：攒版统一发版（v0.2.188，Hub 同步：无需升级，Schema 仍为 v17）

- **Hub 同步说明（Schema 仍为 v17，零迁移）**：本版为桌面端、`devpulse-core`、`devpulse-runner` 及文档/手册更新，不涉及 Hub 协议或数据库结构变更，**无需升级 Hub**，桌面端直接升级即可。
- **1. 知识库升级为 Skills 范式静态标题汇总、Agent 自主选读与超大库分层折叠（`devpulse-runner/src/knowledge.rs`、`kb_mcp.rs`、`kb_health.rs`、`kb_qa.rs`、`engine.rs`、`agents/mod.rs`、`prompts/base.md`、`KbContextBill.tsx`、`KbHealthPanel.tsx`、`SettingsPage.tsx`、`NewTaskPage.tsx`）**：
  - 取代程序词法预猜正文注入，将项目知识库重构为 Skills 范式三层渐进披露：静态前缀 `<devpulse-kb-project-prefix>` 内仅极薄保留未被 `AGENTS.md`/`CLAUDE.md`/`GEMINI.md` 覆盖的硬规范（≤ 500 tok）与确定性静态标题目录 `<devpulse-kb-index>`（按固定分组与路径 ASCII 字典序排列，跨任务字节级稳定命中 Prompt Cache，附显式“无关任务可 0 读取”防盲读条款）；`overview.md`、`sop` 与常规文档不再预塞正文。
  - 新增可选 frontmatter `description`/`when`（≤ 36 字）选读线索，无声明时仅对 `pitfall`/`contract`/`rule` 附带最多 2 个最短 `covers` 路径前缀，不再机械截取正文首句。
  - 实现三级容量自适应分层折叠（默认 1,200 tok，支持 600/1200/2000 预设与老配置 v1/v2 → v3 平滑迁移）：小型库（≤ 60 篇）全量平铺，中型库先折叠参考文档，超大型库按目录前缀聚合；变更流水、历史快照与 > 10 条 `@apifox/` 接口自动归入折叠桶；仅当被折叠的暗坑/契约其 `covers` 精确命中任务代码路径时在动态区提权 ≤ 3 条。
  - 严格保证用户手动排除（`excluded`）在 L0、静态目录、折叠桶与暗坑提权槽全部生效且永不自动加回（兼容 `./` 与 `docs/` 前缀有无），手动 Pin 始终直注 L0。
  - `devpulse_kb` 只读 MCP 新增 `list_project_docs(prefix?, category?, scope?, limit?)` 工具承接折叠目录二级钻取；升级 `extract_local_kb_paths` 兼容绝对路径与子项目作用域，补齐 Claude 与 ACP `read_file`/`view_file` 等读取工具的本地选读追踪。
  - 本机可读仓库的「问知识库」与需求拆解统一复用静态标题汇总（仅「问这篇」与手动勾选直带正文，免仓库模式保留共享检索兜底）；上下文账单适配展示静态目录数、折叠目录桶预览、一键固定必读与本轮实际查阅数；设置页合并双上限为单一「知识目录预算上限」；健康度新增「可索引性体检」（标题笼统、重复标题、超长缺少二级标题）。
- **2. 按模型配置上下文窗口长度，修复 Opus 1M 误报 87%（`devpulse-core/src/context_window.rs`、`devpulse-runner/src/engine.rs`、`stream_cli.rs`、`knowledge.rs`、`apps/desktop/src/contextWindow.ts`、`SessionInfo.tsx`、`TaskPage.tsx`）**：
  - 前后端统一建立按模型家族与显式上下文变体后缀（如 `[1m]`、`[2m]`、`-32k`）解析上下文窗口长度的配置表：Claude Opus（除旧版 `claude-3-opus`）统一 1,000,000，Sonnet/Haiku 默认 200,000（带 `[1m]` 时 1M），并覆盖 Gemini、GPT/Codex、Grok、DeepSeek、Qwen、Kimi、GLM、MiniMax、Mistral、Llama、Doubao 等主流模型，未知模型兜底 128,000。
  - 打通 Codex / Claude `stream_cli` / ACP 引擎实时用量回写、L3 75% 上下文阈值检查与右侧「上下文与运行」面板分母显示，避免 Opus 1M 占用 175k（17.5%）时误按 200k 触发 87% 压缩告警。
- **3. 中英文 README 重写与新手图文入门手册全量重拍同步（`README.md`、`README.en.md`、`apps/desktop/tests/visual/manual.mjs`、`run.mjs`、`docs/assets/`、`docs/getting-started.md`、`gh-pages:index.html`）**：
  - 按开源项目规范重写中英文 README；升级截图脚本并支持 `--theme` 参数，全量重拍 83 张 `v0.2.187` 实机截图并刷新仓库 `docs/assets/` 下 19 张配图；逐章重写在线图文入门手册并同步 `v0.2.188` 知识库静态索引、单一目录预算上限、健康度可索引性体检与按模型上下文窗口说明。

## devpulse：设置页补齐个人与团队 Hub 配置入口并隐藏旧多设备同步入口（v0.2.187，Hub 同步：可选升级，Schema 仍为 v17）

- **设置页新增「Hub」分类并隐藏旧多设备同步入口（`SettingsPage.tsx`、`HubSection.tsx`、`HubDevicesPanel.tsx`、`hubConfig.ts`、`multiDeviceSync.ts`）**：补齐个人 Hub 与团队 Hub 配置入口，打开「设置 → Hub」即可查看全部已配置 Hub 列表（区分「个人 Hub」与「团队 Hub」徽标）并直接填写 Hub 地址、检测连接与完成免密配对/邀请码加入/首次初始化；同步通过代码开关 `MULTI_DEVICE_SYNC_ENABLED = false` 隐藏设置导航、侧栏底部与任务信息里的 GitHub 私有仓「多设备同步」入口（底层存储、API 与 `SyncSection` 组件完整保留待后续重设计）。
- **多 Hub 共存与原地设备授权**：新增 Hub 不覆盖已有空间与本机个人空间；已连接 Hub 可原地展开「设备配对」生成/作废 16 位配对码并逐台撤销授权设备（配对码不写 `localStorage`），支持修改地址、重连或单独断开/移除。
- **个人/团队 Hub 标识透传（`devpulse-hub`、`apps/desktop/src-tauri/src/hub.rs`）**：Hub `/api/health`、`/api/team`、`/api/setup`、`/api/register`、`/api/pair` 补充 `personal` 布尔字段，桌面端通过现有 `meta` 键 `hub_personal:<space_id>` 持久化并透传至 `HubSpaceState` 与 `HubProbeResult`，零数据库迁移且兼容旧版 Hub。

## devpulse：攒版统一发版（v0.2.186，Hub 同步：无需升级，Schema 仍为 v17）

- **Hub 同步说明（Schema 仍为 v17，零迁移）**：本版为桌面端与 Runner 增量更新，无需升级自托管 Hub，直接升级桌面端即可生效。
- **1. ACP 接入 `update_steps` 进度清单显示与实时快照回填（`devpulse-core/src/model.rs`、`store/mod.rs`、`devpulse-runner/src/engine.rs`、`agents/mcp_merge.rs`、`src-tauri/src/lib.rs`、`api.ts`、`store.ts`、`taskChecklist.ts`）**：
  - 统一解析 ACP 原生 `plan` 与 `update_steps` 等进度工具调用，驱动停靠在输入舱上方的任务进度清单实时更新；
  - `TaskDetail` 新增活跃 `live_plan` 快照回填（切页、分屏或刷新运行中任务立即还原），并在回合结束时稳定落库 `planSnapshot`。
- **2. 重建标准 Windows 黑底白猫 `icon.ico` 并增加 NSIS 图标缓存刷新（`src-tauri/icons/icon.ico`、`32x32.png`、`64x64.png`、`128x128@2x.png`、`windows/hooks.nsh`、`tauri.conf.json`、`build.rs`、`notify.rs`、`widget.rs`、`icon_containers.test.ts`）**：
  - 从 `docs/assets/brand/miaomo-dark-1024.png` 重新生成全新标准 7 档 DPI 尺寸（16/24/32/48/64/128 为未压缩 32-bit BGRA DIB + AND 掩码、`planes=1`，256 为 PNG）的黑底圆角方形白猫 `icon.ico` 与配套 PNG，消除 `01d3041` 恢复旧全 PNG `planes=0` blob 带来的 Windows 图标渲染与缓存问题；
  - 配置 NSIS `installerHooks`（`windows/hooks.nsh`），在安装与更新完成后调用 `SHChangeNotify` 主动刷新 Windows Shell 图标缓存；
  - `build.rs` 显式监听图标与 NSIS 钩子文件变更防构建缓存复用旧资源，`notify.rs` 改为按字节内容比对刷新 Windows 通知图标，前后端测试补充 DIB 帧与像素门禁。

## devpulse：攒版统一发版（v0.2.185，Hub 同步：可选升级，Schema 仍为 v17）

- **Hub 同步说明（Schema 仍为 v17，零迁移）**：常规桌面端、本机/中继 Bot 派活、待处理审批可见与合并分支切换均随桌面端与 `miaomo-bot` 升级即生效；仅使用自托管 Hub 远程 MCP `start_task` 的可选 `title` 字段时建议同步升级 Hub。
- **1. Bot 派活默认放行常规操作仅拦危险并使「本会话允许」粘住（`devpulse-runner/src/engine.rs`、`bot_gateway/owner.rs`、`approvalDock.ts`、`PrivateBots.tsx`、`TaskPage.tsx`）**：
  - 私人 Bot 任务（`max_runtime_mode = auto` 且非托管远程 MCP 连接器）默认经 `assess_approval` 判定安全后直接自动放行工作区内常规操作，仅危险操作（递归删除、提权、`git push` / `reset --hard`、越界/敏感路径写入、扩展系统权限、插件 `force_human` 等）强制桌面确认并硬拒绝 Bot 代批准；
  - 本机普通任务与严格模式点击「本会话允许」（`acceptForSession`）后持久粘住当前会话后续常规操作（危险操作仍拦截，切回 `supervised` 自动清除粘性）。
- **2. 去掉 Bot 并发限流（`devpulse-core/src/store/bots.rs`、`bot_gateway/owner.rs`、`engine.rs`）**：移除 `own >= 3` 与 `all >= 12` 并发进行中任务上限，解除私人 Bot 多路并发派活受限。
- **3. 区分并发上限限流与鉴权失效提示（`devpulse-core/src/store/bots.rs`、`bot_gateway/mod.rs`、`owner.rs`、`miaomo-bot/src/lib.rs`、`apps/desktop/src/pilot.ts`）**：修复客户端与前端将 HTTP `429` 限流误报为 `403` 未授权或登录过期的问题，明确区分限流/并发上限、Bot 鉴权失效、请求号不匹配、透传业务报错与本机 CLI 未登录。
- **4. Bot 派活支持独立标题字段与自动标题清理（`devpulse-core/src/title.rs`、`devpulse-feishu/src/lib.rs`、`devpulse-hub/src/mcp.rs`、`bot_gateway/owner.rs`、`miaomo-bot/src/lib.rs`）**：`miaomo-bot remote start --title`、Owner API 与 Hub MCP `start_task` 支持独立 `title` 字段；留空时自动提取标题并去除句首模型/Agent 前缀与噪音标记，同步统一飞书提单标题清理。
- **5. 待处理审批可见与实时待审批快照（`devpulse-core/src/model.rs`、`store/mod.rs`、`devpulse-runner/src/engine.rs`、`src-tauri/src/lib.rs`、`approvalDock.ts`、`store.ts`、`SessionInfo.tsx`、`OverviewPage.tsx`、`TaskPage.tsx`）**：
  - `TaskDetail` 新增内存态 `pending_approvals` 快照，`task_briefs` 在存在桌面待审批时兜底补齐 `awaiting_confirmation`；
  - 前端防竞态对账同步 `pendingApprovals`，窗口回前台、分屏切回及待处理态缺卡时自动补拉并融合后端快照兜底构造审批卡；ApprovalCard 补齐 Claude 工具命令展示并约束吸底审批区高度与层级防裁切；
  - 右侧会话信息待审批时以「等待审批」入口卡替代旋转「正在执行」卡，概览「待处理」行融合快照直接露出审批按钮。
- **6. 显示实际合并目标分支并支持快捷与弹窗切换（`devpulse-runner/src/git.rs`、`engine.rs`、`project.rs`、`src-tauri/src/lib.rs`、`drift.rs`、`mergeTarget.ts`、`SessionInfo.tsx`、`MergeConfirm.tsx`、`MergeGate.tsx`、`GitPage.tsx`、`TaskPage.tsx`）**：
  - 修复已合并状态识别（兼容普通合并、变基、拣选、压缩合并与多目标分支）并支持指定目标分支合并；
  - 改动卡、合并确认、偏离门禁与「代码与分支」展示实际合并目标分支，支持快捷菜单与弹窗内切换合并目标分支。

## devpulse：攒版统一发版（v0.2.184，Hub 同步：需升级，Schema v16 → v17）

> 原 `v0.2.183` 未正式发版，已与后续整改和优化合并为 `v0.2.184` 统一发布。

- **Hub 同步说明（Schema v16 → v17）**：新增 `pairing_v1` 设备免密配对与逐设备会话撤销；请先停服或冷备数据卷后升级自托管 Hub 至 v0.2.184（Schema 17），再升级桌面端与 `miaomo-bot`。纯单机使用可直接升级桌面端。
- **1. 个人与团队 Hub 免密配对、逐设备撤销与多空间隔离（`devpulse-hub/src/pairing.rs`、`TeamPage.tsx`、`src-tauri/src/hub.rs`、`install-hub.sh`）**：首次初始化与受邀注册可省略密码；个人模式禁止邀请与注册第二个账号；5 分钟一次性配对码仅存摘要，签发、兑换与撤销会话写审计且兑换与签发令牌在同一事务内完成，迁移、重建与账号停用自动清理未用码；桌面端按 Hub 标识复用空间，不因 URL 相同覆盖不同标识空间。详见[配对与恢复](hub-deploy.md#pairing)。
- **2. 群聊列表右键归档删除、Bot 官方 logo 与 Windows 桌面图标对齐（`RoomsPage.tsx`、`AgentMark.tsx`、`agentAssets.ts`、`src-tauri/icons/`）**：左侧群聊列表支持右键菜单执行归档、取消归档与删除；内置 Doubao、Grok、HermesAgent、MiniMax、Muse、OpenClaw、Zhipu 等官方品牌 SVG 图标并统一用于群聊、任务栏与设置页；同步对齐 Windows `icon.ico`、`32x32.png`、`64x64.png`。
- **3. 核验交付审查整改与窄窗格辨识度（`acceptance/`、`store/migrations.rs` 0030、`NewTaskPage.tsx`、`AcceptanceCard.tsx`、`OpenItems.tsx`）**：
  - 界面与文档统一大白话文案（「先收下，保留未完成项」「N 项未通过核验」「未完成项」等）；
  - 窄窗格模式区收紧间距并始终保留「核验」文字标签，补齐各模式 tooltip 与 `.on` / `[aria-pressed=true]` 强选中态；
  - 清单拆分与完整性护栏自动剥离分期/暂缓限定语避免人工编辑后误判遗漏；新增 `ItemKind::Scope`（本机迁移 0030，前端显示「范围与约束」），对「不要修改其他文件」「只改某文件」类约束按 Diff 文件清单核对。
- **4. Bot 派发任务分级代审免打扰与提前收尾未闭环拦截（`approval_policy.rs`、`premature_wrapup.rs`、`bot_gateway/owner.rs`、`engine.rs`、`TaskPage.tsx`、`PrivateBots.tsx`）**：
  - 审批风险分级：常规工作区内操作标为 `desktop_or_bot` 由 Bot 代审，不弹桌面系统通知/离开转飞书、不切待处理；危险操作（递归删除、提权、`git push` / `reset --hard`、管道执行远程脚本、越界或敏感路径写入、系统权限扩展、插件 `force_human` 等）强制 `desktop_only` 弹桌面确认并硬拒绝 Bot 代批准；
  - 未闭环拦截：普通模式回合结束执行确定性检测（未完成 Todo 步骤、未勾选 `- [ ]`、自承提前收尾/留待后续、未满足 Git 提交/合并要求或关联需求偏离），命中时置待处理、写「未闭环」提示卡并通知 Bot（`completed: false, unclosed: true`）；核验模式同步拦截未完成步骤与遗漏原话要求。
- **5. 任务列表整理（`Sidebar.tsx`、`SessionInfo.tsx`、`taskSource.ts`）**：任务来源移至「本机」之后展示，并自动去除任务标题中冗余的 Bot 前缀。
- **6. 桌面小组件动画调慢（`widget/yarnMotion.ts`、`CatStage.tsx`、`widget.css`）**：单球抛接周期由 1.86s 调慢至 4.0s（滞空 1.18s、接球停顿 1.52s），多球单拍间隔由 0.78s 调慢至 1.8s，接力抛传与猫头随动由 2.0s 调慢至 4.0s，状态切换与悬停过渡同步放缓。
- **7. 实时显示模型与推理强度并让运行进度条动起来（`devpulse-core/src/model.rs`、`devpulse-runner/src/engine.rs`、`stream_cli.rs`、`TaskPage.tsx`、`SessionInfo.tsx`、`TaskChecklist.tsx`、`compact.css`）**：`TaskDetail` 新增内存态 `live_progress` 快照（打开或刷新运行中任务立即还原），`emit_progress` 合并模型/推理强度并支持 ACP `config_option_update`、`stream_cli` `system.effort` 与模型后缀推导；LiveStatusCard、输入舱底栏与右侧「上下文与运行」实时展示中文推理强度；恢复 `.tcheck-bar` 并为任务清单、实时状态卡、侧栏当前进展卡与概览运行卡补齐滑动/流动高光进度条动效（等待审批与减弱动态时自动静止）。

## devpulse：核验交付（v0.2.182）（Hub 同步：Schema 仍为 v16，无需迁移）

- **1. 结算分离**：核验任务执行结束后进入「核验中」，任务状态、通知与 Bot 结果都等结论出来再更新；有未通过项时任务保持待处理，不自动归档。普通任务不写核验表、不增加模型调用。
- **2. 清单与人工决定（`acceptance/checklist.rs`，本机迁移 0029）**：优先取关联需求的验收标准，其次取编号列表，再由只读模型拆分，失败时用整段原话。每条引用必须逐字出自原话，没覆盖到的句子提示「可能遗漏」。退回修改、我已实测、免验、不做了、先收下、保留未完成项均写审计记录。
- **3. Runner 验证（`verify.rs`、`acceptance/facts.rs`）**：测试命令由 Runner 在任务工作区运行，结论绑定工作区树哈希。用例为 0、新增 `.only` / `#[ignore]` 等跳过标记、命令改动了工作区都算未通过；改过测试脚本时先等你查看。提交、推送、合并由 Git 查询核对。
- **4. 独立审查（`acceptance/review.rs`）**：优先选与执行者不同的 Agent，在空目录里只给原话、清单、改动与测试结果，不给执行者的自述。它引用的代码位置和测试名由 Runner 逐一核对，对不上即未通过；没有可用的审查 Agent 时不会通过。
- **5. 跨任务未完成项**：保留的未完成项只在本机显示，新任务可带入，通过后自动关闭原条目。不进入 Hub、飞书、协作胶囊和团队动态。
- **6. 私人 Bot**：`miaomo-bot remote start --verify` 与 Hub MCP `start_task` 的 `verify` 参数要求对方回显 `verify_enabled`，没有回显即报错。`news.turn_done` 首行写结论与未通过项。免验、实测确认、收下与关闭未完成项一律拒绝。

## devpulse：一键部署自托管 Hub 与多端唤醒配置（v0.2.181）（Hub 同步：Schema v16）

- 在「加入或部署团队 → 自己部署中心」输入域名，复制一条命令即可安装 Linux Hub、自动配置 HTTPS 和初始化保护。Miaomo 不提供官方 Hub。
- 其他电脑登录同一账号，逐台授权同一 Hub v2 Bot 后共用唤醒配置。打开的表单会同步其他设备的修改和清除，检测到编辑冲突时保留草稿。
- 已有 Hub 请先备份并升级至 Schema v16，详见[部署手册](hub-deploy.md#quick)。

## devpulse：通知机制补齐：先试响再保存、Hub 重试与历史、离开转飞书，Bot 可改名，多设备共用唤醒配置（v0.2.180）（Hub 同步：需升级，Schema v16）

- **Hub 同步说明（Schema v15 → v16）**：新增 `hub_bot_wake_history` 与 `hub_wake_retries` 两张表，升级前自动备份；升级后不能直接换回旧版 Hub。先升级 Hub，再升级桌面端。
- **1. 先试响再消费链接（`private_bots.rs`、`wake.rs`）**：提交一次性链接时先向目标地址发一次测试唤醒，对方返回 2xx 才保存并作废链接。失败返回 422 和原因，原配置不变，可用同一链接重新提交；Hub 链接最多试 10 次。本机直连的 `miaomo-bot wake --ticket` 同样如此。
- **2. 字段与粘贴（`wake_page.rs`）**：鉴权字段接受 `auth_header`、`authorization`、`Authorization`、`key`；`url` 里粘贴整段 curl 或说明文字时，自动拆出地址与 Authorization（`split_webhook`）。
- **3. 载荷统一**：本机与 Hub 使用同一份唤醒载荷，新增 `text`、`wake_id`，同时提供 `waiting_count` 与 `pending_count`。`text` 只提示有几条消息，不含正文。签名方式不变。
- **4. Hub 重试（`kernel.rs`）**：失败后按 2 秒、5 秒、15 秒、1 分钟、5 分钟重试，共 10 次（约半小时）；Bot 已取走消息或没有配置时停止。用尽后通知主人，有新消息时重新开始。保存新配置后立即重试。不同 Bot 并发发送，互不拖延。
- **5. 响铃历史**：Hub 每个 Bot 保留最近 50 条，桌面端「最近唤醒记录」改为显示 Hub 记录。
- **6. 多设备共用一份配置**：Hub 上每个 Bot 只保留一份唤醒配置，任一设备或链接保存、清除后对所有设备生效，并清理各设备的本机旧副本。**之前按角色分开配置的地址，在下一次保存后只保留新的一份。** 本机直连的 Bot 没有共享通道，仍在各台电脑上分别配置。
- **7. 离开感知与飞书兜底（`notify.rs`）**：正在看主窗口时静默；在用电脑但没看主窗口时弹系统横幅；键鼠 5 分钟没动时，把 30 分钟内没看到的通知合并成一张卡片发到个人飞书机器人，只含通知标题和任务名（经凭据脱敏），飞书派来的任务不重复转发。「设置」中可关闭，未绑定个人飞书机器人时不生效。Linux 取不到键鼠空闲时间，以离开主窗口的时长代替。
- **8. Bot 改名**：「设置 → Bot」卡片新增「改名」，同步到 Hub、群聊与其他设备。

## devpulse：群聊参与 Bot 叠放 logo、输入 @ 快捷选 Bot、默认主 Bot 回复修复及归档/删除入口（v0.2.179）（Hub 同步：需升级，Schema 仍为 v15）

- **Hub 同步说明（Schema 仍为 v15）**：无数据库迁移。本机群聊与桌面交互随桌面端升级生效；跨设备群聊需升级 Hub 后支持 `archive` / `unarchive` / `delete` 操作及 `room.speak` 的空 `target` 兜底与主 Bot 语境字段。
- **1. 群名右侧叠放参与 Bot logo（`RoomsPage.tsx`、`rooms.css`、`roomMentions.ts`）**：顶栏群名称右侧与左侧群聊列表项名称右侧均新增叠放 Bot logo 栏（主 Bot 排最前并带外环标识）；支持自动识别已知品牌引擎 SVG，自定义 Bot（如 Muse）渲染稳定色相首字母徽章，并同步用于消息头像。
- **2. 输入 `@` 出现菜单快速选 Bot（`RoomsPage.tsx`、`roomMentions.ts`、`rooms.css`）**：在输入框键入 `@` 即在光标附近弹出群内 Bot 快捷菜单，主 Bot 排在首位并标注「主 Bot」，支持模糊筛选、`↑/↓`、`Enter`/`Tab` 确认与 `Esc` 关闭（兼容中文输入法组合态），选中后插入 `@Bot名 ` 并自动同步本条消息的目标回复成员。
- **3. 未 `@` 默认主 Bot 回复与 `room.speak` 投递唤醒加固（`RoomsPage.tsx`、`devpulse-core/src/mesh.rs`、`store/bots.rs`、`devpulse-runner/src/bot_gateway/wake.rs`）**：
  - 前端 `resolveRoomTarget` 在正文含 `@Bot名` 时精准路由至该 Bot，未 `@` 时默认走主 Bot（`room.lead`），且每次发送后自动清空单次下拉指定避免粘滞；待回复 Bot 若近期 `room.speak` 唤醒报错，在「正在思考…」下给出诊断提示。
  - `Room::owner("send")` 将空字符串/空白 `target` 兜底回落至主 Bot；`Room::context` 补充 `room_name`、`lead`、`bot`、`is_lead` 及更明确的默认主 Bot 发言指引。
  - `Store::bot_pull_ex` 为 `room.speak` 放行 `--as <role>` 过滤，避免按角色拉取的 Bot 漏收群发言票。
  - 本机 `WakeRetryTracker` 按 `(bot_id, intent)` 隔离退避并在新 `latest_seq` 到达时立即触发，防止旧事件失败退避阻塞新的 `room.speak` 唤醒。
- **4. 群聊归档与删除入口（`RoomsPage.tsx`、`rooms.css`、`devpulse-core/src/mesh.rs`、`store/rooms.rs`、`devpulse-hub/src/mesh.rs`）**：
  - 本机与跨设备群聊均新增 `archive` / `unarchive` / `delete` 本人专属操作（基于 `Room.archived` 零迁移字段，归档/删除自动清理未消费 `room.speak` 发言票与 Hub 加密信封，且群内 Bot 后续解绑或停用时仍可归档与删除）。
  - 群聊顶栏与「群设置」均提供「归档 / 取消归档」与「删除」入口；删除强制二次确认，已归档群聊归入左侧「已归档（N）」折叠分组并展示只读提示与一键取消归档。

## devpulse：修复唤醒配置忽略 authorization 字段，保存成功后仍报 401（v0.2.178）（Hub 同步：需升级，Schema 仍为 v15）

- **Hub 同步说明（Schema 仍为 v15）**：跨设备一次性链接 `/wake/{ticket}` 由 Hub 处理，升级 Hub 后生效；本机一次性链接随桌面端升级生效。无数据库迁移。
- **1. 原因**：保存接口只读取 `auth_header`。直接 POST `{"url", "authorization"}` 时，`authorization` 被忽略，接口仍返回 `ok`，之后的唤醒请求不带鉴权，对方返回 401。网页表单提交的是 `auth_header`，不受影响。
- **2. 字段兼容（`wake_page.rs`、`mesh/private_bots.rs`、`bot_gateway/wake.rs`）**：一次性链接、Bot 侧 `wake/configure` 与配对携带的通知配置同时接受 `auth_header`、`authorization`、`Authorization`，都填时以 `auth_header` 为准。值不是字符串时返回 400，一次性链接不会因此失效。
- **3. 返回值**：保存成功后增加 `has_auth_header`，可直接确认鉴权是否已保存。
- **4. 已有配置**：之前被忽略的 Authorization 没有保存，升级后需重新填写一次。

## devpulse：修复群聊文案与旧 Hub 404 提示、失败卡去重与名称一致、悬浮按钮遮挡及 Windows miaomo-bot 安装（v0.2.177）（Hub 同步：无需升级，跨设备群聊仍需 Schema 15）

- **Hub 同步说明（Schema 仍为 v15）**：本次改动全部位于桌面端、`miaomo-bot` CLI 与安装脚本，不涉及 Hub 数据库迁移或协议变更；跨设备群聊仍需 Hub 升级至 Schema 15。
- **1. 群聊页文案清理与跨设备对齐（`RoomsPage.tsx`、`rooms.css`）**：清理群聊空态与新建弹窗 2 处「私人 Bot」残留文案；跨设备模式下新建按钮与弹窗标题统一为「新建跨设备群聊」，说明文案改为端到端加密且不再提及「关联项目」，空 Bot 列表明确提示通过当前团队中心绑定。
- **2. 旧 Hub 跨设备 404 改人话升级提示（`src-tauri/hub.rs`、`RoomsPage.tsx`、`miaomo-bot/personal_room.rs`）**：请求 `/api/mesh` 遇到旧版 Hub 返回 HTTP 404/405（或旧版预个人群接口返回「房间或成员不可用」）时，统一翻译为中文升级指引，暂停后台轮询并提供一键「切回本机群聊」与「重试」入口。
- **3. 失败卡报错去重与名称一致（`TaskPage.tsx`、`PilotChecklist.tsx`、`pilot.ts`）**：失败回合已由底部失败卡展示完整错误时，自动去重步骤流内重复的 `error` 条目（含 `bot_failed`）；失败卡展开详情时若原始报错与摘要一致不再重复渲染 `<pre>`；`dispatchFailure` 统一使用 Agent 显示名（含已绑定 Bot 名），不再在未扫描 `discoveredAgents` 时回退原始 ID 或向非 Codex Agent 展示 `codex login` / 安装命令，并禁用 `bot:*` 的本机 CLI 探活。
- **4. 返回分屏悬浮按钮防遮挡（`SplitCanvas.tsx`、`styles.css`、`rooms.css`）**：将 `.split-back` 由 `position: absolute` 右下角悬浮改为正常文档流底栏 `.split-back-bar`，同时移除 `.room-layout` 的 `height: 100%`，避免遮挡群聊「发送」按钮及其他页面右下角控件。
- **5. Windows `miaomo-bot` CLI 自动安装与 PowerShell 配对（`miaomo-bot/update.rs`、`src-tauri/lib.rs`、`private_bots.rs`、`PrivateBots.tsx`、`botConnect.ts`、`install-bot.ps1`）**：新增 `inspect_installed` 与 `ensure_installed`（校验 SHA-256 与 `--version` 试运行后装入 `%LOCALAPPDATA%\miaomo-bot\miaomo-bot.exe` 并自动写入用户 PATH）；Windows 桌面端启动自动确保安装，「设置 → Bot」检测未安装时展示一键安装与复制安装命令横幅；配对向导「仅终端命令」新增 `Windows PowerShell` / `macOS · Linux` 平台切换，同时加固 `install-bot.ps1` 覆盖运行中 `.exe` 的逻辑。

## v0.2.176 · 群聊与团队中心

- 个人群支持已绑定 Bot、主 Bot、点名轮次、圆桌讨论、上下文用量、结论卡和派活授权。群聊始终归个人所有，其他成员与管理员无权查看。普通成员可绑定私人 Bot，默认勾选当前团队中本人有权访问的本机项目。
- 跨设备群消息正文使用端到端加密。升级至 Hub Schema 15 后再升级桌面和 Bot。详见[群聊操作指南](rooms.md)。
- 团队中心增加持久唤醒队列、批量维护、渠道回写队列及二进制附件上传。保留旧密文读取和已部署客户端的兼容接口。

## devpulse：修复飞书卡片正文粘连，区分赛马全部失败，用量记录收口，Bot 设置仅管理员可用（v0.2.174）（Hub 同步：需升级，Schema 仍为 v14）

- **Hub 同步说明（Schema 仍为 v14）**：团队飞书卡片由 Hub 生成，升级 Hub 后生效；已发出的旧卡片在下次状态变化时按新格式刷新。个人飞书卡片随桌面端升级生效。
- **1. 卡片正文（`devpulse-feishu/card.rs`）**：正文以列表或引用结尾时，后面的段落改为独立的卡片元素，不再与最后一行连在一起（例如子卡的「迭代版本」与「主指派」）。适用于所有飞书卡片。
- **2. 赛马（`store/race.rs`、`runner/race.rs`、`RaceArenaBar.tsx`）**：全部停下且没有一路完成、至少一路失败时，状态为 `all_failed`，侧栏与赛马栏显示「全部失败」，通知也不再写「对比选优」。由各路最新结果实时推出，重试后自动恢复；仍可选定或结束赛马。
- **3. 用量台账（`store/usage.rs`）**：回合结束、停止任务与重启恢复时同步更新 `usage_runs`；此前所有 Agent（不只 Grok）的记录都停在 `running`。历史残留在升级后首次启动时补齐，用量数字不变。
- **4. Hub 发布附件**：不再附带旧名 `devpulse-hub-manifest.json`、`devpulse-hub-SHA256SUMS.txt`，并从 v0.2.171–v0.2.173 移除。**v0.2.171 之前安装的裸机更新脚本只认旧文件名，需先换成新版 `deploy/hub/native/devpulse-hub-update.sh`**；Docker 部署不受影响。
- **5. Bot 设置（`BotsSection.tsx`、`PrivateBots.tsx`、`RemoteAccess.tsx`、Hub `private_bots.rs`、`mcp.rs`）**：加入团队后仅管理员可进入「设置 → Bot」，Hub 同样只接受管理员添加 Bot 与远程 MCP 连接器；未加入团队时本机用户可照常使用。新 Bot 默认绑定自己管理的团队，远程使用不再选择 Hub；空列表只显示提示。**普通成员此前添加的 Bot 会继续工作，但成员不能再从该页面管理。**

## devpulse：失败可直接重试或换模型，只读任务完成即结束，归档清理提示（v0.2.173）（Hub 同步：无需升级，Schema 仍为 v14）

- **Hub 同步说明（Schema 仍为 v14）**：全部改动在桌面端与 `miaomo-bot`，不涉及 Hub 协议或数据库迁移。
- **1. 失败卡（`FailedTurnActions.tsx`、`retryTurn.ts`）**：新增「重试」「换模型重试」「归档」「详情」。重试保留附件与只读约束；以前重试会丢掉附件，只读回合重试后会变成可写。换模型可选当前 Agent 的其他模型或其他已启用的 Agent。没有返回原因的失败也会显示卡片。
- **2. 卡住计时（`TaskPage.tsx`、`store.ts`、`engine.rs`）**：等待审批的时间不再算作卡住，也不计入任务运行时长；刚打开页面不再误报；「长时间无输出」提醒不再把计时清零，恢复输出后再次卡住会重新提醒；命令执行中放宽到 3 分钟再提示。卡住时点「重试」会等上一轮真正结束再发送。
- **3. 只读任务（`engine.rs`、`guardrail.rs`、`store/mod.rs`）**：只读仍禁止修改文件；普通只读任务完成后直接记为「已完成」，不再停在「开始执行」。只有飞书提单保留确认执行。升级后首次启动，会把此前停在「待处理」的普通只读任务补记为已完成。
- **4. 归档（`store.ts`、`notifications.ts`）**：归档后收起该任务的未读、弹出提醒、通知记录与确认提示。
- **5. Bot（`bot_gateway/owner.rs`）**：新增 `miaomo-bot remote status --task <任务>`，`watch` 与 `archive` 的结果也带 `archived`、`archived_at`。Bot 发起的只读任务，后续回复仍保持只读，除非显式指定其他权限。

## devpulse：修复唤醒丢失 Authorization，miaomo-bot 自动升级，Windows 凭据权限收紧（v0.2.172）（Hub 同步：建议升级，Schema 仍为 v14）

- **Hub 同步说明（Schema 仍为 v14）**：Hub 新增 `bridge/wake/update`，用于在不经过桌面端的情况下沿用已保存的密钥与 Authorization。桌面端连接旧版 Hub 时，留空沿用会提示重新填写，不再清空 Hub 上的 token。
- **1. 根因（`src-tauri/private_bots.rs`）**：在一次性网页或 Bot 命令行填写的 token 只存在 Hub；桌面端再次保存且 Authorization 留空时，只读本机副本，把空值或旧 token 写回 Hub。现以 Hub 配置为准，保存成功后删除本机旧副本；修改角色时同步移走旧记录。
- **2. 重复唤醒（`bot_gateway/wake.rs`）**：Hub v2 的 Bot 只由 Hub 唤醒，本机不再用旧副本重复发送；测试唤醒也只走 Hub，并测试当前角色的配置。Hub 上只有一条带角色的配置时，无角色的消息也会用它唤醒；连接旧版 Hub 时，带角色的本机配置仍由本机代发。
- **3. 填写容错（`wake_page.rs`）**：裸 token 自动补 `Bearer `；整行 `Authorization: …` 自动去掉头名。已保存的值不改动。
- **4. 错误提示**：401 / 403 会说明请求是否携带了 Authorization；Hub 解密 Authorization 失败时直接报错，不再发送无鉴权请求。
- **5. Bot 自动升级（`miaomo-bot/src/update.rs`、`botConnect.ts`、`src-tauri/lib.rs`）**：旧版一直不升级，是因为安装命令发现已安装就跳过。现在 `miaomo-bot` 每天自查并升级；桌面端自动升级本机默认位置的旧版；配对命令遇到旧版先升级。
- **6. Windows 凭据权限（`devpulse-core/private_file.rs`）**：Bot 凭据、设备身份、唤醒密钥、代理密码、飞书凭据库、插件签名私钥、恢复文件与迁移包改为只允许当前用户与 SYSTEM 访问；此前继承父目录权限。Bot 与飞书的旧文件在读取时自动收紧。CI 新增 Windows 实测。
- **7. 远程默认走 Hub（`PrivateBots.tsx`）**：登录团队后新绑定 Bot 默认选团队 Hub；未登录仍为本机直连。`pair` 的 v2 地址漏写 `--relay` 时自动按 Hub 连接。
- **8. 命令行帮助（`miaomo-bot/src/help.rs`）**：每个命令支持 `--help`，不再误执行命令（以前 `rotate --help` 会真的更换令牌）；新增 `version`、`update`；错误命令给出提示。
- **9. 日志降噪（`diagnostics.rs`、`App.tsx`、`miaomo-bot`）**：相同告警 10 分钟内只记一次并附省略次数；忽略浏览器的 ResizeObserver 提醒；`daemon` 断网时逐步拉长重试间隔，恢复时提示一次。
- **10. 包名根因**：crate 由 `devpulse-bot` 改名为 `miaomo-bot`，并删除同名的第二个二进制目标，重复包不会再产生。Hub 发布包名为 `miaomo-hub-*`，仍附旧清单供已部署的更新脚本使用。

## devpulse：修复唤醒一次性链接无法重新生成，Authorization 可直接配置（v0.2.171）（Hub 同步：可选，Schema 仍为 v14）

- **Hub 同步说明（Schema 仍为 v14）**：桌面端修复不依赖 Hub 升级；Hub 托管的一次性网页要显示新版 Authorization 位置，需升级 Hub。
- **1. 一次性链接（`PrivateBots.tsx`）**：完成态新增「重新生成链接」；已有配置时链接自然过期不再误判为已填写；网页提交后同步弹窗内的地址、角色与内网开关，避免再次保存时用旧值覆盖。
- **2. Authorization（`PrivateBots.tsx`、`wake_page.rs`）**：移到主区域，支持显示、替换、清除与撤销清除；留空沿用已有值，保存后清空输入框。网页表单写明留空即不携带。
- **3. 名称**：界面、提示与网页中的「私人 Bot」「私人绑定 Bot」统一改为「Bot」「绑定 Bot」，旧版存下的默认名同步显示为「Bot」。
- **4. 授权所有项目（`PrivateBots.tsx`、`RemoteAccess.tsx`、`store/bots.rs`、`remote_access.rs`）**：默认关闭；打开后无需逐个勾选，新增项目自动包含，Bot 看到的目录随项目变化刷新。关闭「允许开任务」或改回指定项目时，已登记项目的权限同步收回。

## devpulse：品牌一键接入、远程管理电脑、手机签批与远程 MCP（v0.2.170）（Hub 同步：远程功能需升级，Schema v13 → v14）

- **Hub 同步说明（Schema v14）**：手机签批、管理其他电脑、远程 MCP 需要升级 Hub，启动时自动备份并迁移数据库；`/api/health` 的 `features` 新增 `remote_mcp`、`device_rpc`、`phone_approval`。通信协议版本不变，旧桌面端可继续连接。品牌预设、消息钩子、历史导入、单 Agent 代理、应用内安装、授权有效期不依赖新 Hub。
- **1. 品牌预设与安装脚本（`botConnect.ts`、`scripts/install-bot.sh`、`scripts/install-bot.ps1`）**：向导按品牌生成「安装 + 配对 + 钩子」指令；脚本从 Release 下载并校验 SHA-256，缺少校验文件时拒绝安装。Release 为各平台 `miaomo-bot` 附带 `.sha256`。唤醒地址支持整段粘贴，自动拆出 URL 与 Authorization，保存后自动测试。
- **2. 消息钩子（`crates/devpulse-bot/src/hook.rs`）**：`miaomo-bot hook claude|codex --install|--uninstall`，写入前备份原配置，只增删自己的条目。
- **3. 授权有效期（core 迁移 0026、`PrivateBots.tsx`）**：7 / 30 / 90 天或长期，默认 30 天；到期后信箱与本机网关都拒绝访问，可在卡片续期。升级前已有的授权保持长期有效。
- **4. Agent 安装、登录与升级（`agents/version.rs`、`engine.rs`、`AgentSetup.tsx`）**：应用内安装只执行内置白名单命令，不请求管理员权限；终端安装或登录期间自动检测最多 10 分钟；有任务时升级排队，空闲后执行。
- **5. 单 Agent 代理（`agents/proxy.rs`、`AgentProxyRow.tsx`）**：跟随系统 / 直连 / 自定义 `http://`、`socks5://`；密码存本机 `0600` 文件；自定义代理失败时不会悄悄改走直连。
- **6. 历史导入（`history_import.rs`、core 迁移 0027、`ImportSessions.tsx`）**：按目录扫描本机 Claude Code / Codex 会话，单次最多 200 条，重复导入自动跳过；对话正文不进入同步日志。
- **7. 管理其他电脑（`device_rpc.rs`、`remote_access.rs`）**：默认关闭，逐台核对指纹后允许；请求端到端加密，只开放查看、检测、安装、升级、启停 Agent 与 Bot 授权，不能派活、读文件或改代理。
- **8. 手机签批（`relay.rs`、`phone.html`、core `phone.rs`）**：扫码配对，手机用 P-256 私钥签名，电脑验签并核对请求摘要后执行；Hub 只中转密文。没有推送通知，需打开网页查看；网页须经 HTTPS 访问。
- **9. 远程 MCP（`crates/devpulse-hub/src/mcp.rs`）**：OAuth 2.1 + PKCE + 动态客户端注册，提供列设备、派活、查看、回复、看 Diff、停止共 7 个工具，不提供审批。密钥由 Hub 托管，创建时明确提示。

## devpulse：新任务首页小猫玩毛线球主视觉重做与全 App 清理旧标语/「蜷」字文案（v0.2.169）（Hub 同步：无需升级，Schema 仍为 v13）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v13）**：全部改动位于桌面端 UI 与文档配图，不涉及 Hub 协议或数据库迁移。
- **1. 新任务首页主视觉延续桌面小组件形象重做（`WidgetCat.tsx`、`HomeCenterpiece.tsx`、`newTaskHome.css`）**：
  - 从 `WidgetCat.tsx` 抽取 `KITTEN_PATHS` 原稿线条路径，与桌面状态小组件共享同一线条小猫与品牌蓝毛线球造型。
  - `HomeCenterpiece` 移除旧版方形勋章图标与「蜷在静处，随时开工」标语，新增 `HomeKittenPlayArt` 小猫轻拍弹起蓝色毛线球主视觉（浅/深双主题分别延续 `#fef9f0`/`#393939`/`#4986db` 与 `#272934`/`#f8f7fc`/`#8bb8ff` 配色，默认 0 FPS 静态，悬停轻摇尾/抬爪/弹球并遵循 `prefers-reduced-motion`；仅空态与临时会话保留功能提示标题）。
- **2. 清理小组件与全 App「蜷」字与旧标语文案（`CloudPopover.tsx`、`SettingsPage.tsx`、`UsageCard.tsx`、单测与手册截图）**：
  - `CloudPopover` 空闲态由「Miaomo 蜷在静处 / 暂无进行中任务，随时开工」改为「Miaomo / 暂无进行中任务」配「空闲中 / 去派活 ↗」。
  - 清理 `SettingsPage` 浮云形态提示（「呼应蜷云猫气质」→「云点指向毛线球」）及 `UsageCard` 插画无障碍文案（「蜷着尾巴小憩的 Miaomo」→「小憩中的 Miaomo」），同步更新 `newtask_canvas_layout.test.tsx`、`desktop_widget.test.tsx` 断言与 README / 手册双主题配图。

## devpulse：全 App 复杂配置 P0–P2 全面瘦身与安全交互修复（v0.2.168）（Hub 同步：无需升级，Schema 仍为 v13）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v13）**：全部改动位于桌面端 UI 与交互状态层，不涉及 Hub 协议或数据库迁移。
- **1. P0 安全与高频交互修复（`PrivateBots.tsx`、`AgentProbeView.tsx`、`AgentsSection.tsx`、`NewTaskPage.tsx`）**：
  - `PrivateBots` 唤醒高级选项中签名密钥与 `Authorization` 输入框默认使用 `type="password"`（`autoComplete="new-password"`）掩码显示并提供「显示 / 隐藏」切换，叠加 `v0.2.167` 留空沿用旧密钥机制防止明文暴露与误覆写；加固 `pollWake` 对非对象响应的容错，并统一「全部允许」命名。
  - `AgentProbePanel` 支持 `openSettingsLabel` 自定义文案，`AgentDetailPage` 传入 `onOpenSettings` 直接展开并定位到本页「高级配置（驱动与启动参数）」，消除自我跳转与误切冲突页签。
  - `NewTaskPage` 高级面板移除重复的「工作方式」「先看方案，再动手改」「随便聊聊」三项开关，顶栏项目选择器常驻提供「临时会话」，工作区模式与只读策略分别统一由顶栏「工作区模式」与底栏 `SecurityPolicyPicker` 控制。
  - `AgentsSection` 全局「默认权限」复用 `SECURITY_POLICY_OPTIONS`，统一命名为 **每次询问 / 工作区自动 / 全部允许**（单对话另支持 **只读**）。
- **2. P1 补齐 `expertMode` 边界与专家项折叠（`AgentsSection.tsx`、`SessionInfo.tsx`、`TaskPage.tsx`、`NewTaskPage.tsx`、`KbContextBill.tsx`、`PluginsSection.tsx`、`ConnectorsSection.tsx`、`PersonalDocsAdvanced.tsx`、`SettingsPage.tsx`）**：
  - `AgentsSection` 列表「冲突 N」徽标、详情页「规则、Skills 与 MCP」整块默认折叠，且冲突页签、项目冲突策略、Token 估算、MCP 环境变量键名与只读标定接入 `expertMode` 门控。
  - `SessionInfo` 原始 Token 计数接入 `expertMode.tokenBill` 门控；`TaskPage` 步骤流与更多菜单默认使用大白话文案，仅开启专家模式后显示 `L0/L1/L2` 与 `tok` 估算；`NewTaskPage` 与 `KbContextBill` 在关闭 `ruleConflicts` 时隐藏重复设置徽标，并移除单任务卡片内静默翻转全局 `expertMode` 的按钮。
  - `PluginsSection` 折叠「HTTPS 安装与开发者模式」与插件详情「签名与权限明细」「stderr 日志」，插件启用开关统一改为 `.switch`；`ConnectorsSection` 折叠 Grafana 查询限制、环境变量配置助手与 stdio 子进程变量名；`PersonalDocsAdvanced` 在单应用共用模式下默认折叠独立文档应用配置并隐藏 `17879` 回调端口；`SettingsPage` 折叠资料用量上限、任务运行保护阈值与规则冲突处理方式，隐藏「单次自动清理上限」。
- **3. P2 入口合并、胶囊折叠与迁移去重（`TeamPage.tsx`、`FeishuSection.tsx`、`TeamStoragePanel.tsx`、`CapsulesPage.tsx`、`HubMigrationWizard.tsx`、`SyncSection.tsx`、`AgentsSection.tsx`、`store.ts`、`App.tsx`）**：
  - 移除 `TeamPage` 重复的「飞书」页签，通讯录「绑定本人飞书 / 管理飞书绑定」携带 `spaceId` 直达「设置 → 飞书」唯一入口；合并 `TeamPage` 的「备份」与「存储治理」为「备份与存储」单页签，并默认折叠 `TeamStoragePanel` 的 6 项配额参数。
  - `CapsulesPage` 新建弹窗默认折叠 Layer 2 交接信息四字段，内置启用超大图自动压缩与恢复前自动 `fetch` 并移除多余开关；`SyncSection` 隐藏同步仓历史压缩提示与手动按钮；`AgentsSection` 隐藏 `explorer_tier` 下拉与未安装行启用开关。
  - `HubMigrationWizard` Step 3 自动复用 Step 1 已验证的新中心地址与加密口令（支持按需展开修改），默认折叠 Step 2 的 29 行计数矩阵 / SHA-256 哈希与 Step 1 / Step 3 高级迁移动作勾选项；新增 `tests/he_audit_p0_p2.test.tsx` 等全套前端回归测试（110 文件 625/625 全绿）。

## devpulse：简化 Bot 唤醒配置（配对自动带通知配置、默认单字段、高级项折叠）与界面文案清理（v0.2.167）（Hub 同步：可选同步升级，Schema 仍为 v13）

- **Hub 同步说明（可选同步升级 · Schema 仍为 v13，无数据库迁移）**：Hub `POST /wake/{ticket}` 与 `wake/configure` 支持省略 `secret` 时自动生成 48 位随机签名密钥并在响应回传，省略 `allow_private` 时按目标地址自动识别本机/内网/Tailscale。无表结构变更；不升级 Hub 时桌面端配对自动带通知、自动生成密钥与同步 `bridge/wake/set` 均可正常工作。
- **1. Bot 配对自动携带通知配置（`crates/devpulse-bot/src/lib.rs`、`crates/devpulse-runner/src/bot_gateway/{mod,wake}.rs`、`apps/desktop/src-tauri/src/private_bots.rs`）**：
  - `miaomo-bot pair` 新增 `--wake-url` / `--wake-secret` / `--wake-auth` / `--wake-as` / `--wake-allow-private` / `--no-wake` 及 `MIAOMO_WAKE_*` / `DEVPULSE_WAKE_*` 环境变量自动探测；缺失 `--wake-secret` 时自动生成 48 位十六进制密钥并在 JSON 回显，本机/局域网/Tailscale 地址自动推断 `allow_private: true`，并在发送 `pair/claim` 前置校验避免浪费 15 分钟票据。
  - `bot_gateway::{process, process_mailbox_frame}` 收到 E2EE `pair/claim` 中的 `wake` 字段后调用 `wake::stage_pending` 暂存于 `0600` 凭据文件 `pending-wake-<bot_id>`（未确认前不激活、不落 SQLite、前端仅见非敏感摘要 `pending_wake_summary`）；桌面端 `confirm` 核验 6 位确认码通过后原子取出激活并同步至 Hub v2 `wake/set`（遇瞬断自动标记 `pending_hub_sync` 稍后补传）；取消配对、停用或吊销时一并清理暂存文件。
  - 同步简化 `miaomo-bot wake --url`（`--secret` 变为可选并自动推断内网地址）与桌面端 `wake_config`（支持 `secret` 可选、改 URL 时自动沿用旧密钥与 `keep_existing_auth`）。
- **2. 唤醒 UI 与一次性配置页极简改版 + 清理界面文案（`apps/desktop/src/components/PrivateBots.tsx`、`styles.css`、`crates/devpulse-core/src/wake_page.rs`、`apps/desktop/tests/private_bots_ui.test.tsx`）**：
  - 「连接 Bot」向导第 2 步接入指令补充 `--wake-url` / `MIAOMO_WAKE_URL` 自动携带提示；第 3 步确认码弹窗新增 `bot-pending-wake-box` 预览卡（默认勾选「确认绑定时自动启用该通知配置」），第 4 步回显「通知唤醒已自动启用」。
  - 桌面端「唤醒配置」弹窗去掉双页签切屏与平铺 5 项表单：主区仅保留 **Webhook 地址** 单项输入与一键保存（自动生成/沿用密钥、自动识别内网地址），将签名密钥、Authorization、角色过滤、内网开关收敛至折叠「高级选项」，将 30 分钟一次性网页链接与最近唤醒记录分别收敛至折叠区；同步精简 `/wake/{ticket}` 独立网页为单字段主表单 + `<details>` 高级项折叠，完成页支持一键复制自动生成的签名密钥。
  - 清理桌面 Bot UI、一次性网页与 `miaomo-bot --help` 中的「对标 Hermesh」字样，补充 Rust（`devpulse-core`/`devpulse-runner`/`devpulse-hub`/`devpulse-bot`）与前端 UI 回归测试。

## devpulse：Bot 设置补齐对标 Hermesh `message wake` 的一次性唤醒链接与票据生成入口（v0.2.166）（Hub 同步：可选同步升级，Schema 仍为 v13）

- **Hub 同步说明（可选同步升级 · Schema 仍为 v13，无数据库迁移）**：Hub 新增内存态 30 分钟一次性唤醒票据（`bot_wake_tickets`）、`GET/POST /wake/{ticket}` 独立配置网页、`bridge/wake/ticket` / `revoke` / `status` 与 Bot 侧 `wake/ticket` 接口（`FEATURES` 追加 `bot_wake_link`），并在本人鉴权的 `bridge/wake/list` 返回解密后的 Webhook URL 供桌面端回显。无表结构变更；未升级 Hub 时，桌面端自动降级使用本机回环一次性链接并在提交后同步至旧版 Hub `bridge/wake/set`。
- **1. Core 一次性票据存储与共享安全配置网页（`crates/devpulse-core/src/{store/bots.rs,wake_page.rs,lib.rs}`）**：
  - `Store` 复用 `external_bots.wake_ticket / wake_expires`（零本地迁移），新增 `bot_wake_ticket_lookup`、`bot_wake_ticket_consume`（单次原子消费）、`bot_wake_ticket_clear` 与 `bot_wake_ticket_status`。
  - 新增 `wake_page::render_wake_setup_page` / `render_wake_invalid_page`，零外部资源、支持深浅色自适应、严格 HTML 转义、内建 30 分钟倒计时、随机 24 字节密钥生成/复制、内网地址自动勾选提示及单次提交成功反馈。
- **2. Runner 本机网关 `/wake/{ticket}` 与 Hub v2 / Bot CLI 对标 `message wake`（`crates/devpulse-runner/src/bot_gateway/{mod,wake}.rs`、`crates/devpulse-hub/src/{main,private_bots}.rs`、`crates/devpulse-bot/src/lib.rs`）**：
  - 本机网关与 Hub 均暴露 `GET/POST /wake/{ticket}`（附 `no-store` / `X-Frame-Options: DENY` / `Referrer-Policy: no-referrer` / CSP 安全响应头）；输入校验先于票据消费，避免填错误废链接，合法提交后原子作废票据，重放一律返回 `410 Gone`。
  - `miaomo-bot wake` 支持无参或 `--link` 直接向 Hub v2 申请 30 分钟一次性链接转交主人填写，Bot 全程不接触 Webhook 密钥；保留原有 `--url --secret` 参数完全兼容。
- **3. 桌面端 Tauri 命令与 Hermesh 对标唤醒配置 UI（`apps/desktop/src-tauri/src/private_bots.rs`、`apps/desktop/src/{components/PrivateBots.tsx,styles.css}`、`tests/private_bots_ui.test.tsx`）**：
  - Tauri `private_bot` 新增 `wake_ticket`、`wake_ticket_revoke`、`wake_status` 与 `wake_delete`，并在 `list` / `test` 中合并 Hub 侧唤醒状态，修复仅通过 Hub 配置唤醒时桌面端误判未配置或拦截「测试唤醒」的问题。
  - 「设置 → Bot」每张已绑定卡片顶层新增 **「唤醒配置」** 入口与「已配唤醒」状态徽标；点击打开独立唤醒弹窗，提供 **「一次性配置链接（对标 Hermesh）」**（一键生成 30 分钟链接、复制、浏览器打开、倒计时、重新生成、作废、自动轮询感知生效及 CLI 票据命令折叠展开）与 **「本机直接填写 Webhook」**（密钥生成/复制、测试唤醒、清除唤醒与最近唤醒记录）双页签。

## devpulse：修复审批卡「本会话全部允许」切 `full_access` 无响应并支持回合内热生效（v0.2.165）（Hub 同步：无需升级）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v13）**：全部改动位于本机 Runner 与桌面端，不涉及 Hub 服务端协议或数据库迁移。
- **1. 引擎权限边界重构与全驱动回合内热生效（`crates/devpulse-runner/src/{engine.rs,bot_gateway/owner.rs}`）**：
  - 新增 `Engine::validate_bot_requested_security_policy`，在 `owner/start` 与 `owner/answer|steer|follow_up|fresh_context` 入口继续严格拦阻远程 Bot 自行提权至 `full_access`（`supervised` 上限时亦拒绝 `auto`）；未显式覆盖时 Bot 反向任务仍不继承全局 `FullAccess`（回落 `Auto` / `Supervised`）。
  - 本机桌面端调用 `Engine::task_security_policy_set(task_id, Some("full_access"))` 允许持久化并在 `effective_runtime_mode` 即时生效为 `RuntimeMode::FullAccess`，解决私人 Bot 任务在桌面点击「本会话全部允许」被拒的问题。
  - ACP（`on_acp_request`）、Codex（`on_server_request`，并补齐插件 `ForceHuman` 判定）与 Claude（`StreamCliEvent::ApprovalRequest`）在非只读且未被插件拦截时均动态读取 `effective_runtime_mode`，回合进行中切 `full_access` 后立即自动放行同回合后续审批请求；新增真实 ACP 子进程端到端回归测试。
- **2. 审批卡并发放行、内联错误反馈与策略一致性（`apps/desktop/src/{pages/TaskPage.tsx,approvalDock.ts,styles.css}`、`tests/approval_dock_and_policy.test.tsx`）**：
  - 点击「本会话全部允许」切换 `full_access` 成功后，一并放行当前任务的全部并发待审批条目，避免切完立刻重弹旧审批卡；失败时在审批卡内联展示 `[role="alert"]` 错误原因，避免仅弹右上角 Toast 导致用户感知为点击无反应；补齐内联 `ApprovalCard` 的 `taskId` 透传与按钮 `type="button"`。
  - `resolveEffectiveTaskPolicy` 同步对齐私人 Bot 未覆盖时的默认显示（不误显全局 `full_access`，桌面授权后立即显示 `full_access`）。

## devpulse：修复 Bot `remote answer` 代审批假成功与用量分享卡 5 倍高清导出（v0.2.164）（Hub 同步：无需升级）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v13）**：全部改动位于本机 Runner、`miaomo-bot` CLI 与桌面端，不涉及 Hub 服务端协议或数据库迁移。
- **1. 修复 Bot `remote answer` 返回 `ok` 但仍 `pending_approval` 的代审批假成功（`crates/devpulse-runner/src/{engine.rs,bot_gateway/owner.rs}`、`crates/devpulse-bot/src/lib.rs`）**：
  - `Engine::dispatch_turn_inner` 在原子查忙阶段检查 `rt.approvals`，只要目标任务存在未处理的 `PendingApproval` 即拒绝派发，彻底封死 Codex 活跃回合在等待审批时仍走 `turn/steer` 返回 `Ok` 导致代审批假成功的路径。
  - `bot_gateway/owner.rs` 重构 `owner/answer|steer` 审批路由：显式传入 `decision` / `approval_id` / `approve(d)`（含同时附带 `text`）一律优先走真实 `respond_approval`；仅传 `approval_id` + 非决策正文时明确报错；任务处于 `pending_approval` 时，`answer` 携带明确中英文审批口令直接代审批并返回最新 `approved`、`pending_approval` 与 `pending_approvals`，非审批文本或 `steer` 一律返回带 `approval_id` 指引的结构化错误；`notify_bot_approval_needed` 附带 `approval_id` 与 `can_bot_approve: true`。
  - `miaomo-bot` CLI 补齐 `remote approve --cancel` 快捷参数并更新帮助文本；补齐 Codex 待审批拒绝 `turn/steer` 与 `owner/answer` 全分支回归测试。
- **2. 用量分享卡导出分辨率提升 2.5 倍（`apps/desktop/src/overview/{usageImage.ts,UsageShare.tsx}`、`apps/desktop/tests/usage_range.test.ts`）**：
  - 导出默认倍率由 `2×` 提升至 `EXPORT_IMAGE_SCALE = 5`（逻辑宽 `880px` → 导出宽 **`4400px`**，线性分辨率提升 2.5 倍、像素量提升 6.25 倍），总像素上限由 `40MP` 提至 `120MP`（单边仍受 `32,000px` 约束），开启 `imageSmoothingQuality = "high"` 与 `5 → 4 → 3 → 2` 导出降级保护；`LongImage` 预览卸载时主动清零画布尺寸释放内存。

## devpulse：审批卡吸底常驻与本会话全部允许、对话底部安全策略、模型/思考强度上报修复、Bot 远程 403 修复与代审批（v0.2.163）（Hub 同步：无需升级）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v13）**：全部改动位于本机 Core、Runner、`miaomo-bot` CLI 与桌面端，不涉及 Hub 服务端协议或数据库迁移。
- **1. 最新审批卡吸底可见与「本会话全部允许」（`apps/desktop/src/approvalDock.ts`、`pages/TaskPage.tsx`、`styles.css`、`workbench.css`）**：
  - 新增 `resolvePendingApprovals` 提取全部未处理待审批条目，在 `.cmp-dock` 内新增吸底常驻的 `ApprovalDock`（最新待审批默认置底/吸底可见，并发多条支持上一条/下一条翻页），并在 `.thread` 对话流内对活跃审批去重防卡在对话中间；审批完成后自动回落至对话时间线留痕。
  - 审批卡新增 **「本会话全部允许」** 选项，点击后原子切换当前对话安全策略为 `full_access` 并以 `acceptForSession` 放行当前待审批。
- **2. 每个对话下方独立安全策略选择器（对标 Hermesh）（`crates/devpulse-core/src/{model.rs,store/{mod.rs,fork.rs}}`、`crates/devpulse-runner/src/engine.rs`、`apps/desktop/src-tauri/src/lib.rs`、`components/SecurityPolicyPicker.tsx`、`pages/{TaskPage,NewTaskPage}.tsx`）**：
  - 在 `TaskDetail` 与本地 `meta`（`task_policy:<task_id>`）支持单对话安全策略持久化（`read_only` / `supervised` / `auto` / `full_access`），分叉会话自动继承，点击「开始执行」自动解除只读覆盖；`Engine::effective_runtime_mode` 优先采用单对话策略并保留 Bot `max_runtime_mode` 权限上限；Codex `ThreadCtx` 跟踪 `runtime_mode` 实现同线程跨回合热切 `approvalPolicy`/`sandboxPolicy` 不丢缓存。
  - 新任务页与任务详情页底部输入栏常驻 `SecurityPolicyPicker`，随时切换 **只读 / 每次询问 / 工作区自动 / 全部允许**。
- **3. 修复会话上下文「模型 / 思考强度未上报」（`crates/devpulse-runner/src/engine.rs`、`apps/desktop/src/components/SessionInfo.tsx`）**：
  - Codex 解析顶层及 `/thread/*`、`/turn/*` 模型与 `reasoningEffort` 并透传至 `turn_start` / `streaming` 实时进度；Claude/Grok 在收到 `StreamCliEvent::Model` 时即时刷新进度并在无账单回合末落库 `model`/`effort`；ACP 同步 `thought.current` 与回合末 `effort` 落库条件。
  - 右侧栏 `SessionInfo`「上下文与运行」按「当前回合账单 → 实时进度 → 同会话历史回合 → 分叉来源 → Agent 默认配置」回退展示模型与推理强度。
- **4. 修复私人 Bot `remote start / answer / steer` 403 并支持 Bot 代审批（`crates/devpulse-runner/src/bot_gateway/{mod,owner}.rs`、`crates/devpulse-runner/src/engine.rs`、`crates/devpulse-bot/src/lib.rs`、`apps/desktop/src/components/PrivateBots.tsx`）**：
  - 修复 `bot_gateway::process` / `handle` 将已通过签名与令牌认证的业务错误全部折返为 HTTP `403 Forbidden` 并计入失败限流的问题，改为随加密 `reply` 返回明确错误信息（仅未认证/验签失败/重放仍返 403）。
  - 放宽 `owner.rs` 任务归属校验：允许 Bot 操作其白名单内开启远程权限的任意本机任务（仅阻止跨 Bot 访问），`owner/start` 与 `owner/devices` 支持 `agent`/`local_agent` 别名、缺省自动择优与自定义已启用 ACP Agent，并支持透传 `security_policy` / `read_only`。
  - 新增 `Engine::pending_approvals_for_task`；`owner/watch` 返回 `pending_approvals` 详情列表，开放 `owner/approvals` 与 `owner/approve`（及 `answer` 附带 `decision`）供 Bot 代审批；`miaomo-bot` CLI 新增 `remote approvals`、`remote approve --task ... [--approval-id ID] [--decision ...]` 与 `--policy` / `--read-only` 参数。

## devpulse：桌面毛线小猫原稿还原（v0.2.162）（Hub 同步：无需升级）

- 桌面小组件按原稿重新描绘猫耳、单点眼、背部、卷尾、爪子和蓝色线球，去掉底部阴影。空闲时小猫趴着看球，悬停时抬头翘尾。
- 运行、待审批、失败、完成和接力沿用新轮廓，保留前爪牵线、品牌标识及浮云和吊牌交互。
- 相比 v0.2.161 无需升级 Hub，Schema 仍为 v13。

## devpulse：桌面毛线小猫与六种任务状态（v0.2.161）（Hub 同步：无需升级）

- macOS 和 Windows 共用毛线小猫。空闲时小猫守着蓝色线球打盹，悬停唤醒。运行时前爪拨动带 Agent 标志的球，最多同时显示三颗运行球。
- 待审批时抬头停球，失败时球滚远，完成未读时球回到爪边。接力从爪尖出发，沿弧线传递。悬停可暂停动画，用浮云或吊牌查看任务。
- 相比 v0.2.160，Hub 无需升级，Schema 仍为 v13。

## devpulse：Hermesh 对标三步绑定 Bot、6 位确认码、已绑定状态真实校验（假绑定修复）、权限隔离与默认 0600 文件凭据迁移（v0.2.160）（Hub 同步：可选同步升级，Schema 仍为 v13）

- **Hub 同步说明（可选同步升级 · Schema 仍为 v13，无数据库迁移）**：本次仅在 Hub `bridge/bot/list` 补充内存态+信箱态聚合的 `bot_last_seen_at` 真实活跃时间字段，无表结构变更；不升级 Hub 亦完全兼容现有 v0.2.158 Hub（Schema v13），同步升级 Hub 后多设备真校验可即时感知 Bot 远端活跃。
- **1. 核心存储与 Runner 权限隔离加固（`crates/devpulse-core/src/store/bots.rs`、`crates/devpulse-runner/src/{engine.rs,bot_gateway/{mod,owner,wake}.rs}`）**：
  - 新增 `bot_prune_expired`（自动清理过期未确认邀请）、`bot_cancel_invite`（仅允许取消 `enabled=0` 待配对邀请）、`bot_verify_sas`（仅校验 6 位数字确认码不提前写 `enabled=1`）、`bot_touch_seen`（所有经签名与令牌认证的 Bot 请求均刷新真实 `last_seen`）与 `bot_remote_max_mode`。
  - `Engine::effective_runtime_mode` 真正执行 `external_bots.max_runtime_mode`：`supervised` 强制所有远程 Bot 本机任务每步均需桌面确认，`auto` 严禁继承全局 `FullAccess`；补齐单元测试覆盖 `supervised` 与 `allowed_agents` 过滤。
  - 桌面端 `DeviceIdentity` 与唤醒/旧版 Bot 密钥全面对标 Hermesh 改为默认 `0700/0600` 文件存储（`<data_dir>/bot-device-identity.key`、`<data_dir>/bot-secrets/*.key`），首次读取若命中系统钥匙串旧凭据则自动透明迁入 `0600` 文件。
- **2. 桌面端真实绑定状态校验与原子确认（`apps/desktop/src-tauri/src/private_bots.rs`、`crates/devpulse-hub/src/{main,private_bots}.rs`）**：
  - 彻底修复假绑定：`list` 自动清理过期邀请，不再把 6 位确认码直接下发给前端防止盲点确认；基于真实本机网关监听态（`SERVERS`）、Hub 健康缓存（`HUB_HEALTH`）、登录态、白名单项目有效数与真实 `last_seen` 输出 `binding_state`（`pending_claim` / `pending_confirm` / `awaiting_handshake` / `connected` / `broken` / `expired`）。
  - 新增 `verify` 端到端实时真校验与 `cancel_invite` 清理动作；`confirm` 改为先 `bot_verify_sas`，Hub v2 必须先完成 `bot/confirm` + `bot/grant` 成功后再提交本地 `enabled=1`，杜绝半完成假绑定；全链路透传 `allowed_agents` 与 `max_runtime_mode`。
- **3. `miaomo-bot` CLI 默认 `0600` 文件凭据、钥匙串迁移与真就绪自检（`crates/devpulse-bot/src/lib.rs`）**：
  - 默认存储后端由 `auto`（GUI 下优先钥匙串）改为 `0600` 文件（`~/.miaomo-bot/profiles/<profile>.json` 或密封 `.enc`），SSH / 无头 / 后台常驻稳定可读；已有系统钥匙串凭据自动回退读取并透明迁入 `0600` 文件，新增 `miaomo-bot auth migrate [--remove-keyring]` 显式迁移命令。
  - 修复 `miaomo-bot auth status` 在 Hub v2 未确认或 0 授权设备时误报 `ready: true` 的漏洞，严格校验 `confirmed == true && devices > 0`；`pair` 输出清晰 6 位确认码与指纹提示卡及校验命令指引。
- **4. 对标 Hermesh 的「设置 → Bot」三步绑定向导与权限隔离 UI（`apps/desktop/src/components/PrivateBots.tsx`、`styles.css`、`tests/private_bots_ui.test.tsx`）**：
  - 移除底部冗长常驻表单，改为顶部主操作 **「连接 Bot」** 呼出 3 步弹窗向导（① 设定项目白名单、本机开任务、Agent 白名单与审批严格度 → ② 一键复制「发给 Bot 的接入指令」或「仅终端命令」并自动检测握手 → ③ 6 格大号确认码输入框与绑定后实时连通校验）。
  - 待完成配对独立区块展示并支持一键取消；已绑定卡片诚实展示「已连通 / 待首次连通 / 连接异常」与真实故障诊断，新增「验证连接」与独立「权限隔离」弹窗；Hub v2 第 2..N 台电脑接入改由「配置权限并接入本机」弹窗显式勾选本机白名单。

## devpulse：桌面猫咪趴睡与悬停唤醒（v0.2.159）（Hub 同步：无需升级）

- 桌面小组件空闲时改为闭眼趴睡，前爪和卷尾清晰可见。悬停时猫咪睁眼、抬头、翘尾，点击「去派活」新建任务。移开后恢复静止。
- macOS 和 Windows 共用新版矢量猫与命中区。系统开启减弱动态效果时直接切换姿势。任务毛线球与抛接逻辑保持不变。
- 相比 v0.2.158 无需更新 Hub。若从更早版本升级并启用多设备私人 Bot 邮局 v2，请先将 Hub 升至 Schema v13。纯本地使用无需 Hub。

## devpulse：私人 Bot 一 Bot 控多设备、首台配对其余一键授权、真双向 E2EE 邮局 v2、Wake 2.0 与无头凭据回退（v0.2.158）（Hub 同步：需先升级 Hub 至 Schema v13）

- **Hub 同步说明（需先升级 Hub · Schema v12 → v13）**：本次为 Hub 新增 `hub_owner_devices`、`hub_account_bots`、`hub_bot_device_grants`、`hub_bot_mailbox`、`hub_bot_wakes` 五张零知识表及 `/api/bot/v2/{*action}` 接口（`FEATURES` 新增 `private_bots_v2`），请**先升级 Hub 再启用多设备账号级 Bot 与双向邮局 v2**；纯本机直连、零 Hub `--join` 及存量 `/api/bot/v1/*` 单机绑定保持向下兼容。
- **1. 核心协议与 6 态信箱（`crates/devpulse-core/src/bot.rs`、`store/bots.rs`、`store/migrations.rs`）**：
  - `Frame` 升级支持 `miaomo-bot-v2`（将 `device_id` 纳入 AEAD AAD 与 Ed25519 签名防跨机重放），新增公钥短指纹（`fingerprint`）、8 位设备自路由标签与 `<dtag>:<task_id>` 句柄、设备可读名归一化、HMAC-SHA256 与 ChaCha20-Poly1305 密钥密封工具。
  - 本机 SQLite 追加迁移 0025：`external_bots` 支持固定设备绑定、同公钥幂等 `claim`、`grant_version`、`all_projects`、`allowed_agents`、`max_runtime_mode` 与第 2..N 台设备免 CLI 一键授权（`bot_authorize_existing`）；`bot_inbox` 升级为 6 态（`waiting/taken/handled/held/refused/expired`）+ 可见性租约 + Hub 推送标记；新增 `bot_wake_history` 与 `bot_event_dedup`（支持可选 `seq` 自动递增序号）。
- **2. Hub 账号级单 Bot、多设备目录卡、双向 E2EE 邮局 v2 与 Hub 门铃唤醒（`crates/devpulse-hub/src/private_bots.rs`、`upgrade.rs`、`stream.rs`、`main.rs`）**：
  - Schema 升至 v13；支持首台注册（`bridge/bot/register`）、同公钥幂等 `pair/claim`、第 2..N 台设备免 CLI 一键授权并上传加密目录卡（`bridge/bot/grant`）、单机停用（`bridge/bot/ungrant`）与全局吊销（`bridge/bot/revoke` + SSE `private_bot.revoked` 广播）。
  - 废除 v2 下的 `202` 伪同步轮询：`catalog` 1 RTT 返回在线与离线全量加密目录卡；桌面主动推送 `to_bot` 触发 `StreamBus` 唤醒 Bot 长轮询与 Hub 托管 Wake 门铃；Bot `mail/send` 给离线设备立即返回 `queued_offline: true`，配套 `outbox/list`、`outbox/cancel`、`mail/status` 与批量幂等 `mail/ack` / `mail/nack`；L2 备份快照/恢复同步覆盖 v2 账号级 Bot 与多设备目录卡。
- **3. Runner 固定设备密钥、富上下文 SessionNews、审批通知与 Wake 2.0（`crates/devpulse-runner/src/bot_gateway/*`、`engine.rs`）**：
  - 引入本机固定 `DeviceIdentity`（系统凭据库不可用时自动回退 `0600` 文件）、`build_sealed_catalog` 与 `process_mailbox_frame`；反向派活支持 `<device>/<project>` 寻址与 `<dtag>:<task_id>` 句柄，严守 worktree 与审批留桌面红线。
  - 回合结束自动投递富上下文 `SessionNews`（摘要/分支/Diff/改动文件），触发桌面审批时即时投递 `news.approval_needed`；Wake 2.0 支持 IPv4/IPv6、自定义端口、桌面显式允许本机/LAN/Tailscale 开关、可选 `Authorization` 头、防重放头与最近响铃历史留痕；修复 `owner/devices` 锁重入死锁并为全部异步 `bot_gateway` 单测加显式超时保护。
- **4. `miaomo-bot` CLI 无头凭据回退、多设备聚合与先执行后 ACK（`crates/devpulse-bot/src/lib.rs`）**：
  - `CredentialStore`（`--store auto|file|keyring` / `MIAOMO_BOT_STORE` / `MIAOMO_BOT_MASTER_KEY`）在 `pair` 消费票据前先做写读删预检，SSH / 无头 Linux 自动回退 `0700/0600` 原子落盘密封文件并校验权限；支持 `auth status` 语义退出码（0/3/4）、Hub v2 多机目录与零 Hub `--join` 多机聚合、`outbox list/cancel`、`ack/nack/status`、`emit` 可选 `--seq`；修复 `daemon` 先 ACK 丢消息问题，改为等待 handler 退出码后再决定 `handled`/`refused`/`nack`。
- **5. 桌面端一键授权 UI 与 Wake 2.0 图形配置（`apps/desktop/src-tauri/src/{private_bots,hub}.rs`、`apps/desktop/src/components/PrivateBots.tsx`）**：
  - Tauri 后台接管 Hub v2 双向邮局同步与 `private_bot.revoked` SSE 即时收敛；「设置 → Bot」自动展示同账号其他设备已绑定的 Bot（附公钥短指纹与各设备在线状态）支持 1 键「允许控制本机」、展示本机寻址标识、区分「停用本机」与「全局吊销」，并在高级区提供 Wake 2.0 图形直配与响铃历史。

## devpulse：桌面小组件猫尾抛接与品牌毛线球（v0.2.157）（无需升级 Hub，Schema 仍为 v12）

- 猫尾和球共用动作时间轴，支持 1–3 球抛接、悬停暂停与恢复。单独待审批时举球，执行失败时下沉，完成未读时收球。隐藏窗口、静息和系统减弱动态效果下停止持续抛接。
- 主界面与小组件共用 Agent 图标映射。米白布标保留品牌色，状态用独立符号区分。两端使用本地 Noto Sans SC 字体和 SVG 滤镜，适配三档尺寸和左右展开。
- 设置和右键菜单统一为「浮云」「吊牌」。浮云以云点指向球，吊牌以毛线连接牌孔，球与卡片之间保留可移入区域。
- 更新中英文 README、入门手册、接力说明和截图。没有修改 Hub 协议或数据库。

## devpulse：设置拆分 Agent 与 Bot 入口、简化 Bot 权限隔离界面与审批留桌面加固（v0.2.156）（Hub 同步：无需升级 Hub，Schema 仍为 v12）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v12）**：本次变更全部位于桌面端与本机核心/派活引擎（`devpulse-core`、`devpulse-runner`、`apps/desktop`），不涉及 Hub 代码、通信协议或数据库迁移。
- **1. 设置拆分 Agent 与 Bot 独立入口（`SettingsPage.tsx`、`AgentsSection.tsx`、`BotsSection.tsx`、`ModelPicker.tsx`、`Icon.tsx`）**：
  - 设置导航拆分为独立的「Agent」与「Bot」两个入口（新增线性 `bot` 图标，兼容 `bots` / `private_bots` 别名跳转），「设置 → Agent」移除私人 Bot 区块，专注本机与自定义编码 Agent；派活选择器点击未授权 Bot 时直达「设置 → Bot」。
- **2. Bot 权限隔离界面简化与清晰项目白名单（`PrivateBots.tsx`、`styles.css`）**：
  - 授权项目改为清晰列表，每行展示项目名、本地路径与勾选框，并提供已选计数与全选/清空；未勾选项目对 Bot 完全不可见。
  - 默认本机直连不再在主界面暴露 `127.0.0.1`；「允许反向派活」改为人话「允许 Bot 在本机开任务」并明示审批始终留在桌面由你确认；连接方式（局域网 / Tailscale / 团队加密中继）与单条 Bot 的唤醒/测试/重置加密通道全部默认折叠进高级区。
- **3. 后端 Hermesh 式权限隔离加固（`store/bots.rs`、`engine.rs`、`bot_gateway/owner.rs`、`private_bots.rs`）**：
  - **项目白名单**：`bot_invite` / `bot_grant` / `bot_permissions` 均校验项目未软删（`deleted_at IS NULL`），移除白名单项目时即时中断受影响的出站回合与活跃本机反向任务。
  - **审批留桌面**：`Engine::effective_runtime_mode` 在 Codex / ACP / Claude Stream / Grok Stream 全驱动链路上对私人 Bot 反向任务将全局 `FullAccess` 收紧为 `Auto`（绝不自动放行或降级沙箱）；`owner/start` 显式锁定 `worktree`；网关显式拒绝 `owner/approve`、`owner/approval`、`owner/respond_approval`（返回 `ApprovalDesktopOnly`），`owner/watch` 仅提供只读 `pending_approval` 状态。
  - **即时吊销**：`bot_revoke` 返回被中断的出站回合与活跃反向本机任务清单，桌面命令层即时推送回合状态更新、中断本机任务并取消其待审批项，同时清理系统凭据与中继信箱。
- **4. 测试与文档同步**：补齐 `devpulse-core` / `devpulse-runner` 权限隔离单测与 `apps/desktop/tests/private_bots_ui.test.tsx` 回归测试，同步更新中英文 README、`docs/private-bots.md`、`docs/getting-started.md`、`docs/overview.md`、`CHANGELOG.md` 与 `gh-pages` 在线图文手册。

## devpulse：匿名基础统计（默认开启可手动关闭）与阿里云最小匿名统计服务端（v0.2.155）（Hub 同步：无需升级 Hub，Schema 仍为 v12）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v12）**：匿名统计客户端设置仅存本机 SQLite `meta` 表（不进同步日志）；服务端为独立 Rust 二进制 `miaomo-telemetry`，不改动 `devpulse-hub` 与通信协议。
- **1. 桌面端匿名基础统计客户端与设置页开关（`apps/desktop/src-tauri/src/telemetry.rs`、`api.ts`、`SettingsPage.tsx`）**：
  - 默认开启，在「设置 → 关于 → 匿名使用统计」提供一键开关与「查看上报内容」实时预览，并支持 `MIAOMO_TELEMETRY_DISABLED=1` 环境变量禁用。
  - 严格仅发送 4 个字段：`install_id`（本机随机 UUIDv4，与 `device_id` 隔离）、`device_model`（macOS `sysctl hw.model` / Windows BIOS 注册表 / Linux DMI，过滤通用 OEM 占位，不含主机名与序列号）、`os_version`（系统版本与架构）、`app_version`（应用版本）。启动 15 秒后及每 15 分钟静默异步发送，短超时、失败静默忽略、不阻塞主流程。
- **2. 独立最小统计服务端与部署模板（`crates/miaomo-telemetry`、`deploy/telemetry/`）**：
  - `POST /v1/ping` 以 `#[serde(deny_unknown_fields)]` 强制拒绝任何额外字段、限制请求体 ≤ 2 KiB，配合 Nginx `limit_req` 与应用内随机盐单向哈希内存滑动窗口实现双层限流；Nginx 配置 `access_log off;` 且 SQLite `telemetry.db` 无任何 IP 或 User-Agent 字段，确保零 IP 明细落盘。
  - 内置管理员口令 + `HttpOnly; SameSite=Strict` 会话 Cookie 保护的统计后台（`/admin` 与 `/admin/api/summary`），展示实时在线（20 分钟心跳窗）、DAU/WAU/MAU、累计匿名安装、近 30 天新增/日活趋势、平台/系统版本/机型/应用版本分布及 GitHub Releases 安装包下载统计（10 分钟缓存）。
- **3. 文档与在线手册同步**：中英文 README 写明上报字段、收集目的（方便后续优化安排）与手动关闭方式；新增 `docs/telemetry.md`，同步 `docs/overview.md`、`docs/getting-started.md`、`CHANGELOG.md` 与 `gh-pages` 在线图文手册至 `v0.2.155`。

## devpulse：桌面小组件吊牌与云泡圆润精修、猫 1:1 还原 v5 比例色值与不穿猫自然毛线定位（v0.2.154）（Hub 同步：无需升级 Hub，Schema 仍为 v12）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v12）**：本次为纯桌面端小组件矢量精修、比例色值校准与毛线/浮窗定位优化，无 Hub 代码或数据库变更。
- **1. 吊牌版与云泡版双形态圆润精修（`CatStage.tsx`、`CloudPopover.tsx`、`widget.css`）**：
  - 将手作毛线吊牌（`ORGANIC_HANGTAG_PATH`，`viewBox="0 0 296 96"`）重绘为饱满圆弧端圆润吊牌，彻底移除右端尖头鱼雷感，穿绳护圈与孔眼同心正圆居中于 `(262, 48)`，悬垂微倾收敛至 `-1°` 兼顾手作感与文字端正易读；
  - 将有机云泡（`ORGANIC_CLOUD_PATH`，`viewBox="0 0 296 106"`）重绘为三枚柔和云穹加饱满枕底的蓬松云轮廓，消除底缘波浪凹凸感，并将毛线结孔眼优雅外置在右云缘 `(282, 56)`；两版 SVG 统一改用 `preserveAspectRatio="xMidYMid meet"` 杜绝孔眼拉扁变形。
- **2. 蜷猫 1:1 还原 v5 原比例与雕塑色值**：
  - 彻底移除此前对蜷猫的非等比拉伸（`scale(1.06 0.90)`），1:1 还原 Miaomo 官方蜷云正圆内螺旋与底部圆弧；浅/深色渐变与 `32` 单位外护边严格对齐 v5 设计稿，三档尺寸（`sm` 454×164 / `md` 498×192 / `lg` 556×228）保持 `1160:935` 原比等比缩放。
- **3. 贴合猫与球的浮窗停靠 + 球缘起笔自然毛线（绝不横穿猫身或戳进图标）**：
  - `WidgetApp.tsx` 按猫身外缘与被指球半径动态贴合定位 `popLeft` / `popTop`，消除浮窗与猫/球之间过大空隙；
  - 毛线改为沿球心到孔眼方向的毛球外缘起笔（不再戳进 Codex / Claude / Gemini 图标中心），单态未读/失败球落于靠浮窗侧脚边实现短线直连，三球低位远球自动抬升浮窗并由猫耳上方空域自然拱起绕行，全场景绝不横穿猫脸。
- **4. 8 态实机级自查与全量校验**：
  - 使用原生 macOS `WKWebView` 与 Chrome 完成 8 态（浅/深三球云泡、待审批圆润吊牌、低位球绕耳、未读近球、空闲云泡/吊牌、失败近球）及 1:1 同尺寸并排对照 v5 设计稿视觉自查；更新 `docs/assets/desktop-widget.png`；前端 107/107 文件 596 项测试、Vite 产包、macOS Rust 77/77 与 Windows `x86_64-pc-windows-msvc` 交叉校验全部通过。

## devpulse：多 Agent 接力（默认全自动，可选半自动）、@ 选择 Agent 与模型、接入时选默认模型（v0.2.153）（Hub 同步：无需升级 Hub，Schema 仍为 v12）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v12）**：接力状态只存本机新表（本机迁移 0024），不进同步日志；Hub 代码、协议与数据库均未改动。
- **1. 接力引擎（`crates/devpulse-runner/src/relay/`、`snapshot.rs`、`crates/devpulse-core/src/store/relay.rs`）**：
  - 前棒按固定格式产出交接内容，Runner 只补可核对的事实（改动、引用是否存在、读取记录、验证结果），不用模型总结模型。目标原话与验收标准逐字带给每一棒。
  - 默认全自动：棒末核对没有问题直接交棒，检查不通过自动追加「执行 + 检查」，最多 2 轮、总数不超过 12 棒。半自动逐棒停在确认卡。运行中可切换，单独成列存放，不会被其他写回覆盖。
  - 停下条件：越界、切换分支或核对失败、中断与额度耗尽、`blocked`、缺交接内容（先自动补要一次）、检查无结论、收尾时验收标准未全部满足、验证命令未通过。自动放行的棒会如实告诉下一棒「用户没有看过」。
  - 棒前棒后各拍一次完整树快照，包含未提交、未跟踪与暂存区内容。回退前先保存当前内容并可撤销；额度耗尽默认保留现场，可换 Agent 接着做。不承诺写入前拦截。
  - 验证命令由 Runner 运行，结果绑定树哈希，内容变化即标为过期。
- **2. 桌面端**：新任务页与已有任务均可发起；编排、接力卡片、`@` 候选与解析（邮箱、包名不触发）；任务栏在两棒之间保持「进行中」，全自动只在停下或完成时通知。关联胶囊只在整条完成后回写一次。
- **3. 接力动画（`relayTrack.ts`、`overview/RelayTrack.tsx`、`widget/RelayStage.tsx`）**：
  - 链路图项目行爪印逐格（1.8s）、连线毛线点与爪印（2.4s），运行卡与小组件毛线球抛传（2.0s）。直线位移与拱高分两层，球始终落在画出的弧线上；只动 `transform`、`opacity` 与 `stroke-dashoffset`，由静态门禁检查。
  - 等待处理、中断、完成一律静止；页面隐藏时停帧，「减弱动态效果」时改用箭头。最多画 3 棒，两端收成 `+N`。
  - `TaskBrief` 增加只在本机使用的 `relay` 摘要（棒次、职责、Agent、状态），不含交接内容与路径，不进同步。
  - 小组件在两棒交接的间隙保持「运行中」；额度耗尽按中断显示，不再混同为待审批。
- **4. 接入 Agent 时选择默认模型与推理（思考）强度**：启用已安装的 Agent、添加自定义 Agent 与首次引导共用一组控件，两项都可跟随 Agent 设置。
- **5. 修复 Grok 误报完成**：无界面的 `acceptEdits` 会拒绝 Grok 自己的编辑并以 0 退出。「自动」权限下显式放行编辑与写入；未获批准且没有结果时按失败处理。
- **6. 限制**：被 Git 忽略的文件与嵌套仓库不在快照里；Grok 在非「完全放开」权限下不能运行终端命令。
- **7. 验证**：core / runner 全量测试、前端类型检查与全量 vitest、双主题界面截图；真实 Antigravity → Claude Code → Grok 链路跑通半自动、中途停下换 Agent 续做（含回退与撤销比对）与全自动三种方式。新增 `examples/relay_smoke.rs`。接力动画在 Chrome 与真实 WKWebView 里核对了渲染和抛球轨迹。

## devpulse：桌面状态小组件 1:1 还原 v5 视觉、蜷云圆润比例、品牌色对齐与空闲 Hover 轻反馈（v0.2.152）（Hub 同步：无需升级 Hub，Schema 仍为 v12）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v12）**：本次为纯桌面端小组件渲染、视觉比例、品牌配色与空闲态交互优化，无 Hub 代码或数据库变更。
- **1. 修复 macOS 透明 `WKWebView` 云泡/吊牌隐身与毛球白块问题**：
  - 将 `CatStage.tsx` 与 `CloudPopover.tsx` 中所有渐变、路径、爪印与阴影完全内联至当前可见 `<svg>`（采用 `useId()` 隔离 ID、原生 SVG `<feDropShadow>` 替代外层 HTML CSS `filter: drop-shadow` + `animation: both` 组合），彻底根除 macOS 透明 `WKWebView` 下浮窗丢层不可见问题。
  - 为 Codex 毛线球改用透明纯矢量渐变路径，彻底消除 `codex-color.svg` 原文件白底圆角方块在深/浅毛线球内显得突兀的问题。
- **2. 蜷云圆润低卧比例、品牌色对齐与 v5 抛球构图还原**：
  - 保留 Miaomo 官方蜷云原路径拓扑，按底部锚点做 `1.06 × 0.90` 低卧圆润比例微调并收细外轮廓护边（`stroke-width: 24`），同步下调三档窗口与猫身高度（`sm` 452×162 / `md` 496×186 / `lg` 552×220），告别实机观感偏高与粗贴纸边。
  - 浅/深色蜷猫精准对齐 Miaomo 官方品牌墨黑（`#0B0B0E`）与纯云白（`#FFFFFF`），首帧读取 `localStorage("dp.theme")` 同步主应用主题偏好。
  - 校准 2 球+待审批混合态相位避免毛球重叠，新增低位远球沿底缘绕行与高位拱起牵引贝塞尔曲线，牵引毛线绝不横切猫脸；修复 `.jball-spin` 绕本地原点 `(0,0)` 缩放消除 WebKit 偏移。
- **3. 空闲态 Hover 猫轻反馈（抬头 / 尾摆 / 空闲云泡或吊牌）**：
  - 无活动与通知时平时维持严格 **0 FPS 硬停帧**与零浮窗 DOM；当鼠标移至空闲蜷猫时，猫身柔和抬头（`translateY(-18px) rotate(-3.2deg)`）、尾巴舒展轻摇、爪印微亮，并牵出有机云泡或手作吊牌提示「Miaomo 蜷在静处 · 空闲中 / 去派活 ↗」，Rust 侧命中区同步覆盖桥接走廊，点击直达主窗口新建任务；移开即刻回落 0 FPS。
- **4. 双引擎同尺寸自查与全量测试**：
  - 通过原生 macOS `WKWebView` 与 headless Chrome 双引擎同尺寸并排对照 v5 设计稿完成逐项像素自查，更新 `docs/assets/desktop-widget.png` 与前端/Rust 回归单测（前端 105/105 文件 575 项通过，macOS Rust 77/77 与 Windows `x86_64-pc-windows-msvc` 交叉校验全绿）。

## devpulse：隐藏本机快照全部入口（单人 + 团队，设置不开放，底层代码保留）（v0.2.151）（Hub 同步：无需升级 Hub，Schema 仍为 v12）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v12）**：本次为纯桌面端界面入口收口与文档同步，不涉及 Hub 服务端、通信协议或 SQLite 数据库结构变更。
- **1. 单人与团队空间导航、任务页及全局搜索入口隐藏（`localSnapshots.ts`、`store.ts`、`App.tsx`、`Sidebar.tsx`、`TaskPage.tsx`、`PrivateBots.tsx`、`SearchPanel.tsx`、`shortcuts.ts`）**：
  - 引入仅代码级开关 `LOCAL_SNAPSHOTS_ENABLED = false`（不在设置页或专家模式暴露任何开关），底层本机快照存储与组件代码完整保留不删。
  - 个人空间侧栏隐藏「更多 → 本机快照」；`⌘5`/`Ctrl+5`、路由 `actions.go({ kind: "capsules" })` 与切回个人空间均拦截或自动回退概览页（团队空间「协作胶囊」与 `⌘5`/`Ctrl+5` 照常可用）。
  - 任务页「更多操作」与私人 Bot 交接按钮仅在团队已连接时展示「发起接力胶囊…」，个人空间及未连接团队时隐藏「创建本机快照…」。
  - 全局搜索（`⌘K`/`Ctrl+K`）不再加载历史本机快照条目，快捷键清单 `Mod+1~5` 文案更新为「5 协作胶囊（团队空间）」。
- **2. 协作胶囊页与新建弹窗收口及回归测试（`CapsulesPage.tsx`、`local_snapshots_hidden.test.tsx`）**：
  - 协作胶囊页隐藏「本机快照」分栏与「新建本机快照」按钮，屏蔽 `openLocal` 直达；团队未连接或登录失效时展示重连引导并提示前往「团队管理」，不再回落本机快照。
  - 新建胶囊弹窗隐藏顶部「发送到团队 / 仅存本机」切换器，无团队项目提示同步更新。
  - 更新既有侧栏与胶囊类别单测并新增 `local_snapshots_hidden.test.tsx`，前端 105 个测试文件 / 574 项测试与 `tsc -b && vite build` 全部通过；同步更新中英文 README、首装引导、`CHANGELOG.md` 与 `gh-pages` 在线图文手册。

## devpulse：补齐 Intel Mac（`x86_64-apple-darwin`）构建发包与 `darwin-x86_64` 自动更新条目（v0.2.150）（Hub 同步：无需升级 Hub，Schema 仍为 v12）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v12）**：本次仅涉及发布流水线、桌面端更新诊断文案与文档，无 Hub 代码或数据库变更。
- **1. 根因定位（为何 Intel Mac 此前未编译/发包）**：
  - `.github/workflows/release.yml` 的 `release-macos` 虽然已运行在 `macos-26-intel` 上，但历史上因担心 Universal 包翻倍下载体积且暂未验证 Intel 产物，仅安装了 `aarch64-apple-darwin` 目标并写死 `--arch aarch64`（同时 Bot / Plugin CLI 也仅编 `aarch64`），`publish-macos` 仅合并校验 `darwin-aarch64`；`updater.rs` 在 `v0.2.148` 亦将 `macos/x86_64` 提示为暂未提供预编译包。
- **2. 补齐 `x86_64-apple-darwin` 矩阵并行构建与 `darwin-x86_64` 更新清单**：
  - 采用双架构独立发包（`aarch64-apple-darwin` 交叉编译 + `x86_64-apple-darwin` 原生编译）而非 Universal 单包，在 `macos-26-intel` 并行执行：总耗时维持单架构水平，且避免 Apple Silicon 下载与热更新体积翻倍。
  - `release-macos` 产出 `Miaomo_<版本>_x64.dmg`、`Miaomo_<版本>_x64.app.tar.gz` + `.sig` 及 `miaomo-bot-macos-x86_64` / `devpulse-bot-macos-x86_64` / `miaomo-plugin-macos-x86_64`；其中 `x86_64` 在 `macos-26-intel` 上直接执行 `verify-macos-app.sh` 完整启动冒烟（含整包签名、架构、动态库、版本与 SQLite 初始化）。
  - `publish-macos` 统一拉取 `desktop-macos-aarch64` 与 `desktop-macos-x86_64`，合并并强校验 `windows-x86_64`、`darwin-aarch64` 与 `darwin-x86_64` 三端条目及独立 URL 后再上传资产与 `latest.json` 并按 SemVer 提升 `Latest`。
- **3. 桌面端 Intel 更新提示与回归测试**：
  - `apps/desktop/src-tauri/src/updater.rs` 更新 `format_unavailable_reason` 与 `format_updater_error` 中 `macos/x86_64` 的文案，与 Apple Silicon 一致明确提示 `latest.json` 暂缺 `macOS（Intel）` 自动更新包；补齐 Rust `darwin-x86_64` 清单解析/提示单测，以及前端 `release-manifest.test.mjs` 三端合并测试与 `updater.test.tsx` Intel 缺包渲染测试。
- **4. 本机验证与文档同步**：
  - 本机实测 `x86_64-apple-darwin` 交叉编译签名打包（`Miaomo_0.2.150_x64.dmg` 15.02 MiB、`Miaomo_0.2.150_x64.app.tar.gz` 15.15 MiB + `.sig` + `latest.json`）、DMG 挂载与 Rosetta 2 启动冒烟、updater 归档验签、`x86_64` Bot/Plugin CLI 编译检查、三平台 `latest.json` 合并、Rust updater 单测及前端 104/104 测试全部通过。
  - 同步更新 `README.md`、`README.en.md`、`docs/getting-started.md`、`docs/build-and-release.md`、`docs/overview.md`、`docs/ci-and-dev-infra.md`、`docs/private-bots.md`、`docs/plugin-api.md` 与 `gh-pages` 在线图文手册。

## devpulse：桌面状态小组件（v5 云泡/手作吊牌）与 macOS/Windows 新蜷猫顶栏/任务栏图标（v0.2.149）（Hub 同步：无需升级 Hub，Schema 仍为 v12）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v12）**：本次为纯桌面端功能与图标资产更新，不改动 Hub 服务端、通信协议或 SQLite 数据库结构，个人版与团队版直接升级桌面客户端即可使用。
- **1. 双平台异形透明桌面小组件内核（`apps/desktop/src-tauri/src/widget.rs`、`capabilities/widget.json`）**：
  - 支持 macOS 与 Windows 双端无边框、透明、无系统阴影、跳过任务栏的异形悬浮窗（macOS 启用 `visible_on_all_workspaces` 与 `accept_first_mouse`，Windows 启用透明 WebView2 背景与 PerMonitorV2 高 DPI 位置钳位），独立路由 `index.html?window=widget` 按需懒加载轻量子包（gzip ~14.5 KB），关闭时销毁 WebView 与轮询任务实现零常驻占用。
  - 实现基于 `HitRegion` 的自适应低耗点击穿透（空白区 100% 系统级穿透，悬停猫身/毛球/云泡瞬时接管），拖拽猫身可自由定位并跨重启持久化，靠屏幕左侧时自动向右翻转展开云泡。
  - 接入主窗口实时状态桥（`widgetBridge.ts`，摘要去重、流式 delta 零唤醒）与主窗口隐藏时的 SQLite/引擎事件兜底快照，确保待审批、执行失败与刚完成未读及时同步；点击毛球或云泡即唤起主窗口并跨空间直达对应任务。
- **2. v5 有机云泡 / 手作毛线吊牌与多任务杂耍抛球（`apps/desktop/src/widget/`）**：
  - 雕塑蜷猫与 21+ 官方 Agent 毛线球采用纯 CSS 合成器 `translateX` ⊕ `translateY` 物理抛物线动画（1 球独颠 / 2 球 180° 交替 / 3 球 120° 杂耍 / 5+ 溢出 `+N` 结球）；混合态下待审批离轨高悬亮暖琥珀光环、失败滚落脚旁散红线、刚完成未读亮品牌蓝珠；无运行任务时与减弱动效/不可见态严格 **0 FPS 硬停帧**。
  - 悬停任意毛球瞬间原位定格，动态锚定被指毛球中心牵出同色系毛线与**有机云泡（默认）**或**手作毛线吊牌**（零矩形卡片框、零分隔线、零 `backdrop-filter`，仅悬停时按需挂载 DOM），展示两行呼吸信息（任务名 + 耗时/状态/增删行、实时一步 + Miaomo 爪印进度 `3/5` 或直达箭）。
  - 支持右键猫身原生菜单、系统托盘菜单、macOS 顶部「显示」菜单与「设置 → 外观与常规」统一开关与配置（云泡/吊牌切换、72/96/124px 三档尺寸、始终置顶、重置位置）。
- **3. macOS 顶栏与 Windows 任务栏/托盘新蜷猫图标**：
  - 重新栅格化 macOS 菜单栏 `tray-template.png`（44×44 纯黑模板，紧贴光学边距，在 18pt 顶栏中锐利清晰）；
  - 为 Windows 任务栏重新生成多尺寸新蜷猫轮廓 `icon.ico`（16–256px）及 `32x32.png` / `64x64.png`，新增按 Windows 任务栏深浅主题（`SystemUsesLightTheme`）自动切换的 `tray-win-dark.png` 与 `tray-win-light.png`，并更新 `apps/desktop/app-icon.svg` 清除旧版图标残留。

## devpulse：修复 macOS 应用内热更新清单缺失与双平台 Latest 门禁（v0.2.148）（Hub 同步：无需升级 Hub，Schema 仍为 v12）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v12）**：本次仅涉及发布流水线、桌面端更新诊断文案与文档，无 Hub 代码或数据库变更。
- **1. 根因定位（`v0.2.143 → v0.2.147` 弹窗提示不支持自动更新）**：
  - 核查 GitHub Actions Run `52948749268` 确认：`v0.2.147` 的 macOS 桌面包已完成编译、签名与校验，但在最后一步 `actions/upload-artifact@v4` 遭遇 GitHub Twirp 5 次超时失败导致 `publish-macos` 被跳过；而 `publish-release` 在未等待 macOS 的情况下已直接将仅含 `windows-x86_64` 的 `v0.2.147` 标为 `Latest`。
  - macOS 客户端检查更新时因 `latest.json` 缺少 `darwin-aarch64` 条目命中 `UpdaterError::TargetsNotFound`，后端降级返回 `asset: None`，前端据此展示「此版本不支持在当前设备上自动更新，请手动下载安装包。」。
  - 同时完成 macOS 本机复核：`tauri.conf.json`、`tauri.macos.conf.json`（含 `mainBinaryName: "Miaomo"` 与 `tauri 2.13.1` LaunchServices / `CFBundleExecutable` 重启链路）、Ed25519 公私钥匹配、ad-hoc 签名与无 `com.apple.quarantine` 解包路径均正常（本机已验证 `0.2.133 → 0.2.134 → 0.2.136 → 0.2.143` 连续热更新成功）。
- **2. 发布流水线双平台 `Latest` 门禁与上传重试**：
  - `apps/desktop/scripts/generate-latest-json.mjs` 的 `resolveLatestDecision` 新增 `shouldPromoteTarget`（与当前线上 `Latest` 做 SemVer 比较，既防止旧版倒退抢占，也不误把并行构建中缺 macOS 的更高版本提前标为 `Latest`），并补齐单测。
  - `.github/workflows/release.yml` 在全平台发版（`build_macos == true`）时由 `publish-release` 先以 `--latest=false` 上传 Windows 与 Hub 资产，待 `publish-macos` 合并 `darwin-aarch64`、校验双平台 `latest.json` 齐全并上传全部资产后再原子提升 `Latest`；为 Hub / Windows / macOS 的 `actions/upload-artifact@v4` 及 `gh release upload` 增加 3 次重试抗网络抖动。
- **3. 桌面端自动更新缺失原因精准诊断**：
  - `apps/desktop/src-tauri/src/updater.rs` 的 `ReleaseInfo` 新增可选字段 `unavailable_reason` 与 `format_unavailable_reason`，区分 Apple Silicon 清单暂缺 `darwin-aarch64`、Intel Mac（`macos/x86_64`）暂未提供预编译包、Windows 清单暂缺与无 `latest.json` 四类场景并补齐单测。
  - `UpdateDialog.tsx` 与 `SettingsPage.tsx` 优先展示后端具体原因并保留一键「手动下载安装包」回退入口，补齐前端单测。
- **4. 文档与手册同步**：
  - 同步 `README.md`、`README.en.md`、`docs/getting-started.md`、`docs/build-and-release.md` 与 `gh-pages` 在线图文手册，写明免费 ad-hoc 签名下的 macOS 热更新机制、钥匙串再次授权提示、Intel Mac 限制与 `.dmg` 覆盖手动升级路径。

## devpulse：全量测试清单 B1–B10 修复与发布链路加固（v0.2.147）（Hub 同步：建议同步升级 Hub，非强制，Schema 仍为 v12）

- **Hub 同步说明（建议同步升级 Hub，非强制 · Schema 仍为 v12）**：本次无数据库 Schema 变更（仍为 v12），旧版 Hub 与新版 Miaomo 桌面端保持向后兼容；**建议团队同步升级 Hub 至 v0.2.147**，以启用 `X-Miaomo-Protocol` 协议头校验（B2）、渠道插件 `intake`/`card-action` 注册与安全停用前置校验（B5）以及 `/api/health` 真实发布版本号（B9）。
- **1. B1 — GitHub Release `Latest` 防竞态校验**：
  - 核实线上 `v0.2.146` 已替代被 `v0.2.144` 抢占的 `Latest`；本次在 `apps/desktop/scripts/generate-latest-json.mjs` 新增 SemVer 2.0.0 比较器（`compareSemver` / `resolveLatestDecision` / `--check-latest`）及单测。
  - `.github/workflows/release.yml` 在 `publish-release` 与 `publish-macos` 创建 Release 前比对线上最高正式版决定 `--latest` 或 `--latest=false`，发布后再做一次线上最高正式版校准，彻底消除并发打包旧版覆盖 `Latest` 的竞态。
- **2. B2 / B5 / B9 — Hub 协议头双读、渠道插件入站校验与版本细节**：
  - `crates/devpulse-hub/src/main.rs` 的 `team_guard` 同时校验 `X-Miaomo-Protocol` 与 `X-DevPulse-Protocol` 请求头，不兼容版本返回 `426`，格式错误返回 `400`；`bot_gateway` 回归测试同步覆盖 `X-Miaomo-Protocol` 双发与版本拒绝。
  - `crates/devpulse-hub/src/plugins.rs` 的 `http_channel_intake` / `http_channel_card_action` 校验插件已在共享中心注册上架（未注册返回 `404`）、未下架或安全停用（`403`）、作用域匹配目标项目（`403`）且声明 `channel-provider` 能力（`403`）；`stdio` 入口同步拦截安全停用插件。
  - 新增 `crates/devpulse-hub/build.rs` 读取 `MIAOMO_RELEASE_TAG` / `DEVPULSE_RELEASE_TAG` 或精确标签注入 `MIAOMO_HUB_VERSION`，`/api/health` 与迁移元数据输出真实发布版本号；Hub Linux 静态压缩包同时打包 `devpulse-hub` 与 `miaomo-hub` 软链（完全兼容存量更新脚本）。
- **3. B3 / B4 — 分屏与边聊防遮挡及加载失败兜底**：
  - `TaskPage.tsx` 在进入分屏或新增分屏窗格时自动收起已打开的边聊与其他侧栏面板，并在窄窗格（`≤ 760px`）限制抽屉宽度保留左侧遮罩点击关闭区域。
  - `store.ts` 新增 `detailErrors` 记录 `taskDetail` 失败原因，`TaskPage.tsx` 在加载失败时呈现可读错误兜底页与「重试加载」「选择其他会话」「关闭窗格」按钮，不再永久停在「加载中」。
- **4. B6 / B7 / B8 / B9 / B10 — 插件 CLI 随版发布、私人 Bot / 插件页体验与 CI 修复**：
  - `.github/workflows/release.yml` 在 Linux（`x86_64`/`aarch64` musl + SHA256）、Windows（`x86_64`）与 macOS（`aarch64`）三端随版编译发布 `miaomo-plugin` CLI 二进制。
  - 私人 Bot 生成的配对与唤醒命令前缀改为 `miaomo-bot`，命令框升级为全宽等宽文本框便于完整阅读复制；`list` 返回 `wake_configured`，未配置唤醒时禁用「测试」按钮并在后端返回明确中文提示，吊销同时清理新旧系统凭据。
  - 「设置 → 插件」修正 `本机 macOS 系统钥匙串` 等中英混排空格，「开发者模式」改为全局 `.switch` 开关对齐操作栏。
  - `apps/desktop/src-tauri/tauri.macos.conf.json` 设置 `"mainBinaryName": "Miaomo"`，使 `Miaomo.app/Contents/MacOS/Miaomo` 与品牌统一，并通过完整签名与启动冒烟验收。
  - `.github/workflows/ci.yml` 将 `refs/heads/main` 改为按提交 SHA 独立并发且不取消运行中任务，避免后续推送中断 `Desktop macOS` 交叉检查。

## devpulse：用量页恢复原界面，用量卡移到分享页（v0.2.146）（Hub 同步：无需升级 Hub，Schema 仍为 v12）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v12）**：本次只改桌面端与本机统计查询，没有新增数据库迁移。
- **1. 用量页恢复 v0.2.141 之前的界面**：时间范围、Agent、项目筛选与分组，任务与 Token 柱状图，模型明细，近一年热力图均与之前一致，只在右上角新增「分享」按钮。
- **2. 用量卡改为二级分享页**（`UsageShare.tsx`）：从「分享」进入，带上当前的时间范围、Agent 与项目筛选；时间档、按模型 / 按项目、脱敏开关、预览、复制与保存都只在分享页。每次进入默认脱敏。原先放在卡片下方的对比、明细表和排行不再保留。
- **3. 两页共用同一份数据**：`turn_activity` 补上用量台账里的辅助调用与已删除任务。知识库问答、边聊等只计 Token，不算任务与回合。
- **4. 修复「连续使用」显示 0 天**：原先只要今天和昨天都没用就归零，即使所选范围内有用量。现在从结束日及之前最近一次使用的那天往前数，范围内没有用量时才是 0；用量页热力图同步修正。

## devpulse：统一品牌名 Miaomo、仓库更名 Timonx-xx/miaomo 与升级路径验证（v0.2.145）（Hub 同步：无需强制同步，推荐择机同步，Schema 仍为 v12）

- **Hub 同步说明（无需强制同步，推荐择机同步 · Schema 仍为 v12）**：本次无数据库或接口破坏性变更，旧版 Hub 与新版 Miaomo 客户端双向兼容；使用 `devpulse-hub-update.sh` 或 `devpulse-upgrade.sh` 升级脚本的团队可择机拉取新版脚本以默认指向 `Timonx-xx/miaomo` 与 `ghcr.io/timonx-xx/miaomo-hub`。
- **1. 品牌名全量统一为 Miaomo**：移除代码、应用配置、托盘提示、README、工程手册、`CHANGELOG` 与 `gh-pages` 在线图文手册中所有中文别名，全端保持纯英文品牌名 **Miaomo**。
- **2. GitHub 仓库更名与 Updater 端点切换验证**：
  - 官方仓库由 `Timonx-xx/devpulse` 更名为 `Timonx-xx/miaomo`，在线手册地址同步为 `https://timonx-xx.github.io/miaomo/`。
  - `tauri.conf.json`、`updater.rs`、`generate-latest-json.mjs` 与前端反馈/手册入口主仓库切至 `Timonx-xx/miaomo`，保留 `Timonx-xx/devpulse` 备用端点。
  - 实测验证 `Timonx-xx/devpulse/releases/latest/download/latest.json` 与 `api.github.com/repos/Timonx-xx/devpulse/releases/latest` 均经 GitHub 301 重定向直达 `Timonx-xx/miaomo` 且全部跳转域名满足 `is_allowed_url()` 白名单，旧版 DevPulse 客户端可无缝应用内升级至 Miaomo。

## devpulse：正式更名为 Miaomo 与全链路平滑升级兼容（v0.2.144）（Hub 同步：无需强制同步，推荐择机同步，Schema 仍为 v12）

- **Hub 同步说明（无需强制同步，推荐择机同步 · Schema 仍为 v12）**：本次升级不涉及 Hub 数据库 Schema 迁移（仍为 v12），`/api/health` 保留 `"service": "devpulse-hub"` 并追加 `"product": "miaomo-hub"`、`"brand": "Miaomo"`；通信协议仍为 `1`，双端均识别 `X-Miaomo-Protocol` 与 `X-DevPulse-Protocol`。已有团队无需停服即可让成员先升级至 Miaomo 桌面端；择机升级 Hub 后可使用 `MIAOMO_HUB_*` 环境变量与新域名零停机切换模板。
- **1. 品牌视觉与全套图标资产**：
  - 基于 neon 蜷云精修版落地 `apps/desktop/src/brand/`（`dark.svg` / `light.svg` / `mono.svg` / `mark-white.svg`）、`apps/desktop/public/app-icon.svg` 与 `docs/assets/brand/` 矢量及 1024px PNG 资产。
  - 重新生成全套桌面端 Tauri 图标资产：Windows `icon.ico` 与 StoreLogo 系列、符合 macOS HIG 圆角留白规范的 `icon.icns`（824×824 居中于 1024×1024 画布并带柔和阴影）以及 44×44 单色透明 `tray-template.png`；同步更新新任务首页 `MiaomoCurlMark` 单路径矢量。
- **2. 桌面应用标识、Updater 双端点与开机自启平滑迁移**：
  - `tauri.conf.json`、`tauri.macos.conf.json`、`package.json`、`index.html`、`Info.plist` 与 `Cargo.toml` 更新为 `productName: "Miaomo"`、`identifier: "dev.miaomo.workbench"`、窗口标题 `Miaomo`，菜单栏/托盘/系统通知/诊断反馈/迁移包与全端 UI 文案统一切换为 Miaomo。
  - 保留原 Ed25519 更新签名公钥不变，Updater 同时配置 `Timonx-xx/devpulse`（主）与 `Timonx-xx/miaomo`（备）双端点，确保仓库更名前后新旧版本均可在应用内平滑升级；`startup_verify` 自动核验并清理旧 `dev.devpulse.workbench` 的更新事务与备份目录。
  - Windows / macOS / Linux 开机自启双读旧 `DevPulse` / `dev.devpulse.workbench` 启动项，写入新 `Miaomo` / `dev.miaomo.workbench` 启动项或关闭时自动清理旧项，杜绝重复自启。
- **3. 本地数据目录、系统凭据与插件/Bot 命名双读兼容**：
  - 新增 `MIAOMO_DATA_DIR`（回退 `DEVPULSE_DATA_DIR`）、`miaomo.db`（优先读取既有 `devpulse.db`）与 `resolve_data_dir_with_legacy()`：从旧版 DevPulse 升级时自动承接 `dev.devpulse.workbench` 的自定义配置或默认数据目录，零拷贝不丢数据，并在设置页明示旧目录承接状态；目录独占锁同时互斥 `.miaomo.instance.lock` 与 `.devpulse.instance.lock` 防双开损库。
  - OS 系统凭据库（Hub 会话、连接器密钥、Grafana、私人 Bot 网关与 CLI）全部实现「优先读 Miaomo 槽位 → 回退读旧 DevPulse 槽位 → 写入新槽位 → 删除清双槽位」。
  - 插件监督器与 Hub 渠道桥接双注入 `MIAOMO_PLUGIN_*` / `DEVPULSE_PLUGIN_*`，Rust/Node SDK 双兼容 `miaomo/initialize` 与 `devpulse/initialize`，Git 钩子双读 `MIAOMO_*` / `DEVPULSE_*`；`devpulse-bot` 拆分双二进制入口，随版同时发布 `miaomo-bot` 与 `devpulse-bot`，支持 `MIAOMO_AS` / `DEVPULSE_AS` 与 `X-Miaomo-Signature` / `X-DevPulse-Signature`。
- **4. Hub 域名迁移模板、CI/Release 产物与文档同步**：
  - Hub 服务端、`Dockerfile`（追加 `/usr/local/bin/miaomo-hub` 软链）、`docker-compose.yml` 与 `deploy/hub/` 全面支持 `MIAOMO_HUB_*` / `DEVPULSE_HUB_*` 双读，并在 `Caddyfile.example` 提供旧域名与新域名并存零停机迁移配置。
  - CI 与 Release 流水线同步校验 `Miaomo.app`、`Miaomo_<ver>_aarch64.dmg` 并双发 `miaomo-bot` / `devpulse-bot`；同步更新中英文 README、工程手册、部署指南与 `gh-pages` 在线图文入门手册。

## devpulse：轻量标准插件基座 Phase 1-2（v0.2.143）（Hub 同步：本机使用无需 Hub，团队共享插件与渠道托管需升级至 Schema v12）

- **Hub 同步说明（本机使用无需 Hub · 团队共享插件与渠道托管需升级至 Schema v12）**：单人本机安装、挂载开发与运行插件只读写本机 SQLite（迁移 `0023` `local_plugin_installs_v1`，不写入 `change_log`），无需部署或同步 Hub。团队如需在共享中心上架/分发 `.mpkg` 标准插件、同步风险插件自动停用标记或启用 Hub 侧团队消息渠道插件托管，请**先升级 Hub 再升级桌面端**（Hub 启动前自动生成 `hub.db.pre-v12-<毫秒>.bak` 并迁至 Schema v12，新增 `store_plugins` 特性位，`X-DevPulse-Protocol` 通信协议仍为 `1`；若经 Nginx / Caddy 反代上架大体积插件，建议放行请求体至 `22 MiB` 以上）。
- **1. 清单契约、Ed25519 验签钉扎与本机台账（`devpulse-core`）**：
  - 实现 `plugin.toml`（`schema_version = 1`、`deny_unknown_fields`）解析与 `[permissions]` 最小权限模型（`fs`、`net`、`process`、`secrets` 槽位），硬拦截 `~/.ssh`、`~/.aws`、`~/.codex`、`~/.claude` 等宿主敏感路径越界声明与预置密钥值。
  - 实现确定性 `.mpkg` 归档打包与流式安全解包（单包上限 `15 MiB`，防路径穿越与符号链接逃逸）、RFC 8785 JCS 规范化摘要、纯 Rust Ed25519 `SIGNATURE.json` 验签以及按 `slug` 的首次信任作者公钥钉扎（TOFU，升级时公钥指纹不一致直接阻断覆盖）。
  - 扩充 `store_scan` 覆盖插件清单与入口脚本扫描；新增本机迁移 `0023`（`local_plugin_installs_v1`）；协作胶囊 `CapsuleContext` v2 新增无密钥 `plugin_refs` 指针并纳入 `≤ 2 KiB` 整体瘦身裁剪预算。
- **2. `ProcessSupervisor` 与五大进程外插件协议（`devpulse-runner`）**：
  - 落地通用进程外监督器 `ProcessSupervisor`（`stdio` JSON-RPC 2.0 常驻守护 + `oneshot` 短生命周期钩子）：启动前强制 `env_clear()`，仅注入白名单系统变量与该插件声明的凭据槽位；内置单行 `512 KiB` 帧上限、超时硬杀与 60 秒连续崩溃 3 次熔断退避。
  - `agent-driver`：支持插件贡献标准 ACP 驱动或纯声明目录布局映射（`driver = "layout"`）。
  - `mcp-provider`：接入本机回环网关 `LoopbackMcpGateway`（`/mcp/plugin/<16hex>`），支持宿主代向 HTTP 上游注入凭据请求头（零明文进子进程）、`readonly_only` 只读过滤以及 `env_guard` 阻断低环境任务误调 `prod` 工具。
  - `kb-source`：外部知识同步落盘至本机虚拟叠加层 `@plugin/<slug>/*.md`（不污染 Git 工作区与多端同步日志），与 `before_turn_start` 合计执行单轮动态注入 **≤ 1,200 Token** 硬封顶，超出自动降级为 1 行路径索引按需读取。
  - `task-hook` 与 `channel-provider`：支持 `before_turn_start`、`on_approval_request`（仅允许收紧为拒绝或维持人工确认，严禁自动放行）、`before_commit` / `before_merge`、`before_outbound_share` 四个钩子点，以及外部消息渠道提单入站和脱敏进度卡片回调（第三方渠道插件不开放远程唤醒本机休眠 Agent）。
- **3. 桌面插件页、共享中心治理与 Hub 渠道桥接（`devpulse-hub` + `apps/desktop`）**：
  - 桌面端新增「设置 → 插件」：支持导入本地 `.mpkg`、HTTPS URL 下载验签安装、开发者模式 `dev_link` 本地目录挂载与免打包一键热重载；根据 `config_schema` 自动渲染 4 类基础配置表单与系统凭据库密钥槽位，查看权限徽标、熔断状态与滚动脱敏日志；`KbContextBill` 独立列出插件外部知识源及 Token 占比，⌘K 命令面板支持插件搜索、热重载与知识同步。
  - Hub 升至 Schema v12：`store_items` 支持 `kind = 'plugin'` 上架、双端验签复扫与版本差异预览；新增 `POST /api/store/updates` 批量风险状态检查，管理员标记 `security_flag = 1` 后客户端同步即自动停止该插件进程并禁用；新增 `/api/plugins/channels/{slug}/{intake,card-action}` 与 `HubChannelPluginBridge` 进程外托管团队渠道插件。
- **4. 薄 SDK 与 CLI 脚手架**：
  - 新增零外部依赖 Node/TS SDK `packages/plugin-sdk`（`@miaomo/plugin-sdk`，含钉钉群 Webhook 渠道完整示例 `examples/dingtalk-webhook-channel`）与 Rust SDK `crates/miaomo-plugin-sdk`。
  - 新增 `miaomo-plugin` CLI（`keygen`、`init` 五类单文件模板、`scan`、`dev`、`pack --sign`）及 E2E 闭环测试，配套开发者快速上手文档 [docs/plugin-api.md](plugin-api.md)。

## devpulse：私人绑定 Bot 与跨网派活（v0.2.142）（Hub 同步：直连无需 Hub，中继需升级至 Schema v11）
- **单人直连**：在设置的 Agent 页绑定私人 Bot，按项目授权，支持离线排队、运行中补充要求、提问卡片、停止、归档和本机接力。
- **独立 CLI**：devpulse-bot 支持认领、回报、签名唤醒和子角色。单独授权后可远程启动本机 Agent，使用独立 Git 工作区，审批保留在桌面。
- **可选中继**：自托管 Hub 通过本人专属信箱转发端到端加密信封，支持离线暂存和加密备份。Hub Schema 从 v10 升至 v11，协议仍为 1。

## devpulse：用量统计与 Miaomo 用量纪念卡（v0.2.141）（Hub 同步：无需升级 Hub，Schema 仍为 v10）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v10）**：本次只改桌面端、本机执行引擎与本机数据库，Hub 没有改动。用量台账只存本机，不进变更日志、不同步、不上传。从 v0.2.130 及更早版本升级的团队，仍需按 v0.2.131 的要求先升 Hub再升桌面端。
- **1. 补齐用量采集**：
  - 缓存写入单独记录，不再并进普通输入。上游没有上报的字段显示「—」，与真实的 0 区分。
  - ACP Agent 的思考强度会实际下发，并以 Agent 回报的档位为准；只有请求值时在明细里标 `*`。
  - 知识库问答、任务边聊、需求偏离检测的模型调用计入用量，按「用途」区分，不算作任务回合。
  - Claude 同一条消息分多帧上报时只计一次；中途停止的回合保留已产生的用量。
  - 删除任务时去掉任务与回合标识，数字和项目归属保留；临时会话删除时用量一并删除。
- **2. 本机用量台账**：
  - 新增本机迁移 0021：`usage_runs` 记每次运行，`usage_tokens` 按模型与思考强度记 Token，并回填升级前未删除的本机回合。旧记录没有单独的缓存写入，显示为未上报。
  - 厂家与模型在查询时按模型名识别（`usage_model.rs`），日期快照合并，不同型号不合并；认不出时显示「未识别」，不用 Agent 厂家代替。
  - 同一仓库在个人与团队空间各登记一次时合并为一个项目。
- **3. 用量页与数据卡**：
  - 时间档为今天、7、30、90、180、365 天与自定义；可按 Agent、项目、用途筛选，有多个空间时可按空间筛选。
  - 卡片含 Token 总量、输入、输出、缓存命中率、趋势、连续使用天数，以及项目、任务、提交、请求四项计数。明细可切换按模型或按项目，先列前 5 项，展开后每页 6 项。
  - 提交只计本人的非合并提交，同一哈希只计一次。按 Agent 或用途筛选时提交显示「—」，因为提交无法归属到 Agent。
  - 卡片下方有与上一周期的对比、回合结果、厂家 / 模型 / 思考强度明细表、Agent / 用途 / 任务排行与近一年热力图。
- **4. 长图导出**：
  - 预览、复制和保存用同一张图，列出全部模型组合与项目，不受当前页与标签影响；内容很多时降低清晰度，不截断。
  - 项目名默认只留首尾字，两字名只留首字，单字名用编号，遮盖后相同的加固定编号。脱敏时，未识别的自定义模型名也改用编号。
- **5. 不包含**：费用换算、代码增删行数、团队汇总、多设备合并、CSV 导出。直接在终端里使用 Agent 的用量不计入。

## devpulse：新任务首页方案 D 改版（v0.2.140）（Hub 同步：无需升级 Hub，Schema 仍为 v10）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v10）**：本次仅改桌面端新任务首页界面、测试与文档，Hub、本机执行引擎与数据库均无改动。从 v0.2.130 及更早版本升级的团队，仍需按 v0.2.131 的要求先升 Hub 再升桌面端。
- **1. 去可继续列表与蜷猫主视觉**：
  - 新任务首页移除「可继续的任务」列表及后台 `taskGlance` 轮询，减少启动噪音（历史任务继续从侧栏与概览进入；跳过全屏引导且无历史任务的新手仍保留可永久关闭的安全示例任务卡）。
  - 上半区新增 `HomeCenterpiece` 蜷猫主视觉（同心细线、圆角方形蜷猫勋章、标题与仓库路径/工作区方式摘要），顶栏右侧新增 `HomeTopStatus` 展示本机与所选 Agent 的就绪/检测/未确认状态。
- **2. 单层沉底输入舱与一体式顶栏槽**：
  - 下半区落地永久沉底单层输入舱（上限 756px，独立收敛样式至 `apps/desktop/src/newTaskHome.css`）；一体式顶栏槽左侧集成项目选择、实时 Git 分支与工作区模式切换，右侧集成 Agent 与模型选择（开启同题赛马后切为路数徽章，同时保留 Shift 连续加路）。
  - 同题赛马参赛名单（横向路数胶囊）与高级执行选项（两列栅格 + 项目参考资料账单 `KbContextBill`）内嵌展开于输入舱内部，底栏保留附件、同题赛马、高级开关、参考资料摘要与单色发送圆钮/赛马胶囊按钮。
- **3. 完整性与验证**：
  - 完整保留项目添加与本机仓库扫描、未绑仓团队项目内联绑定与知识库入口、工作区四维预检降级横幅与一键重检、飞书/胶囊来源提示与认领联动、Agent 就绪守卫与报错引导、附件选择/粘贴/拖拽与图片模型拦截。
  - 更新 `newtask_canvas_layout.test.tsx` 与 `race_mode.test.tsx`，前端 97 个文件 523 项单测与 `tsc -b && vite build` 全绿，并通过 macOS / Windows 深浅双主题视觉门禁验收。

## devpulse：全端界面改版（v0.2.139）（Hub 同步：无需升级 Hub，Schema 仍为 v10）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v10）**：本次只改桌面端界面与文档，Hub、本机执行引擎和本机数据库都没有改动。从 v0.2.130 及更早版本升级的团队，仍需按 v0.2.131 的要求先升 Hub 再升桌面端。
- **1. 统一外观**：深浅两套主题改用中性灰背景，强调色和状态色不变；图标、字号、控件高度与间距全端统一。侧栏固定为新任务、概览、工作区与任务，设置和切换空间都在左下角空间菜单里，「团队管理」只在团队空间出现。
- **2. 任务页**：
  - 右侧「会话信息」改为三张卡：改动与分支、环境、上下文与运行。来源、发起人、设备、项目、工作区方式都在环境卡里，没有值的不显示。
  - 改动卡随状态变化（未提交、待推送、已推送、已合并、无改动、远程执行），每种状态只给一个下一步操作。
- **3. 赛马与分屏**：
  - 赛马三路同屏三列，四路排成 2×2，不再因窗口较窄只显示两路。改动对比抽屉一行放下两侧方案与选定按钮。
  - 分屏空窗格可搜索并选择会话，也可以从左侧拖入任务。
- **4. 概览**：
  - 链路图统一为「我 → 设备 → 空间 → 项目」。点设备只看这台设备，点「查看全部设备」恢复；点空间或项目筛选下方任务。
  - 运行中的任务用卡片分页显示，可切换为紧凑列表；用量、提交、额度的筛选放在同一行，额度统一显示已用百分比，悬停可看剩余额度。
- **5. 代码与分支**：窗口够宽时分支、提交图、提交详情三栏同时显示，默认打开最新提交；未提交改动移到分支栏顶部，可展开文件清单或直接提交。窗口较窄时详情仍从右侧滑出。
- **6. 团队、胶囊与知识库**：
  - 团队管理顶栏显示成员数、项目数与同步状态；重命名、更换中心地址、迁移、审计日志、断开与退出都在右上角「团队菜单」，项目页不再重复放置。
  - 胶囊与快照改为双列卡片。本机快照有独立详情页，可按项目筛选；「新建本机快照」菜单里可以直接从项目或任务创建。
  - 知识库阅读区标题分为两行，未关联代码的提示缩成一段可点击的文字；问答打开且宽度不足时先收起条目列表，点「条目」可展开。
- **7. 新任务与设置**：高级选项和赛马名单收进输入卡，每一路可直接换 Agent 和模型；设置项改为分组卡片。
- **8. 验证**：新增与设计稿同尺寸的并排截图场景（`apps/desktop/tests/visual/parity.mjs`），覆盖各主要页面的深浅主题。

## devpulse：分屏、同题赛马与边聊（v0.2.138）（Hub 同步：无需升级 Hub，Schema 仍为 v10）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v10）**：本次只改桌面端、本机执行引擎与文档，Hub 没有改动。赛马与边聊记录只存本机（本机库新增迁移 0019、0020），不参与多设备同步和团队同步。从 v0.2.130 及更早版本升级的团队，仍需按 v0.2.131 的要求先升 Hub 再升桌面端。
- **1. 分屏**：
  - 主窗口最多并排 4 个窗格，可左右、上下拆分，拖动分隔线调整大小；布局按空间记住，重启后恢复。只有一格时没有额外的边框和按钮。
  - 打开方式：`⌘\` / `Ctrl+\` 向右、加 `Shift` 向下；`Alt` + 点击或鼠标中键点左栏任务；把任务拖到主区边缘。左栏角标显示任务在第几格。
  - `⌘⌥1~4` / `Ctrl+Alt+1~4` 切换窗格，`⌘⇧Enter` / `Ctrl+Shift+Enter` 放大或还原，`⌘W` / `Ctrl+W` 关闭当前格。关闭只收起视图，任务继续运行。
  - 流式内容按帧合并刷新，多个任务同时输出时保持流畅。
- **2. 同题赛马**：
  - 新任务页点「对比」，或按住 `Shift` 选 Agent / 模型，加到 2–4 路。同一模型也可以跑多次。各路锁定同一个基线提交，强制使用独立工作区，不会改动项目目录。
  - 赛马栏显示每路的状态、用时、增删行数和测试命令的退出结果；「改动对比」逐文件左右对照，也可以把另一路的单个文件带入当前方案。不做 AI 评分或推荐。
  - 「选定方案…」依次提交、做合并前检查、合并到目标分支；可同时清理落选方案，未提交的改动先存到各自分支。合并后仍可撤销并重新选择。
  - 还没选定的赛马不会被自动归档；全部跑完只通知一次；关联胶囊或飞书单据时，只有选定的方案回写。
- **3. 边聊**：
  - 点任务页顶栏「边聊」、按 `⌘⇧;` / `Ctrl+Shift+;`，或在主输入框用 `/btw` 开头即可提问。选中回复文字或改动面板里的文件，可以带着上下文问。
  - 只读由四层保证：Agent 自身的只读模式、工具白名单、发现写入立即中止、避免争用 Git 索引锁；没有声明只读模式的 Agent 不能用于边聊。单次提问最长 10 分钟。
  - 「带回主对话」把回答放进主输入框，不自动发送；「转独立任务」带着问题与结论新建任务。
- **4. 打开目录与终端**：任务页顶栏可打开项目目录、独立工作区，或在项目根目录打开终端；窗格较窄时收进「更多」菜单。Windows 依次尝试 Windows Terminal、PowerShell、cmd。任务在其他设备上时不显示。
- **5. 修复**：Claude Code 2.1.355 起更换了 macOS 安装布局，旧版 DevPulse 会误认成桌面应用并显示「未安装」，现已正确识别。
- **已知限制**：赛马的独立工作区不会复制 `.env.local` 等被 Git 忽略的文件；清理落选方案时，这类文件也不会保留。向全部方案补充说明时，正在运行的非 Codex 路需等本轮结束。

## devpulse：界面改版第一步与个人版首用审计修复（v0.2.137）（Hub 同步：无需升级 Hub，Schema 仍为 v10）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v10）**：本次只改桌面端、本机 Agent 发现与文档，Hub 没有改动。从 v0.2.130 及更早版本升级的团队，仍需按 v0.2.131 的要求先升 Hub 再升桌面端。
- **1. 个人版首用审计修复**：
  - **引导第 1 步列出本机 Agent，选中即启用**：新装没有已启用 Agent 时改以本机扫描结果为准，已安装的排前面；选中已安装的即自动启用并可跑通示例，选未安装的给出安装命令且装好重检后自动选中；本机有 Agent 却未选时禁止跳过，未就绪时示例禁用并可回第 1 步。
  - **个人空间合并去偏离拦截、不自动写仓库**：个人空间没有关联需求的任务，在「代码与分支」、任务改动面板与回合末尾合并均只需普通确认；个人空间的偏离检测与确认只留在任务内，不再自动生成 `docs/guides/evolution-drift.md`（仅点击「同步演进记录」或发起需求变更时写入）；团队空间的检测、留痕与强制阻断保持不变。
  - **不再把 Claude 桌面应用误认成 Claude Code**：macOS 搜索路径移除 `Claude.app` 并按真实路径排除桌面应用主程序（桌面应用内置的 `claude-code` CLI 仍可识别），旧缓存误检自动失效；只装桌面应用的 Mac 显示「未安装」并附安装命令，登录指引由 `claude login` 改为 `claude auth login`。
  - **个人空间侧栏去噪**：个人空间未绑定飞书时隐藏侧栏「飞书文档」，在「设置 → 飞书」绑定后或有待处理 `@我` 时自动显示（未绑定时按 `⌘4`/`Ctrl+4` 直达飞书绑定页）；个人空间「本机快照」收进「更多」菜单（`⌘5`/`Ctrl+5` 照常可用）；团队空间不变。
- **2. 布局与任务体验（Windows 与 macOS 统一）**：
  - Windows 改用与 macOS 相同的精简布局，设置分类并入侧栏，需求偏离入口移到标题栏，等待审批时不再重复显示进行中。
  - 回合结束后，会话末尾直接给出改动概况与「看改动 / 提交 / 合并」入口，按当前状态突出一个主操作。
  - 侧栏任务按「进行中 / 已结束」分组，每行显示 Agent 图标与状态文字；等待处理的排在进行中最前。
  - 右侧栏按任务、进展、改动、参数平铺；交付状态完整显示「未提交」。
  - 新任务页写明本机、当前分支与是否隔离工作区，直接改目录时醒目区分。
- **3. 概览、仓库扫描与会话导出**：
  - 概览链路图增加执行设备列，默认展开，收起后会记住；进行中的任务改为运行卡，显示已跑时长、分支与当前进展。
  - 引导、新任务页与设置支持扫描本机 Git 仓库并一键添加，限深限时可取消、只读元信息。
  - 任务页「更多」或 `⌘K`/`Ctrl+K` 支持将会话导出为 Markdown，默认脱敏，预览即最终内容。
- **4. 多设备同步与动效**：
  - 个人多设备同步移出专家模式，在设置常驻；侧栏仅在出现异常时提示。
  - 分段选中底滑动、弹窗退场淡出，去掉遮罩模糊；系统开启「减弱动态效果」时直接切换。

## devpulse：全屏新手引导与更新弹窗（v0.2.136）（Hub 同步：无需升级 Hub，Schema 仍为 v10）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v10）**：本次只改桌面端、发布脚本与文档，Hub 没有改动。从 v0.2.130 及更早版本升级的团队，仍需按 v0.2.131 的要求先升 Hub 再升桌面端。
- **1. 新手引导（Windows 与 macOS）**：
  - 首次打开时，引导在主界面之前全屏显示，不再嵌在新任务页里。期间快捷键、托盘和菜单栏都不能切换页面，后台发现的新版也等引导结束再提示。
  - 环境自检在引导内打开，返回后停在原来的步骤。第三步新增「进入主界面」。「立即运行示例」进入主界面后直接派活，仍是只读。
  - 设置、环境自检和侧栏菜单里的「重新打开首次向导」改为全屏打开，关闭后回到原页面，不再跳到新任务页。
  - 已有任务或项目的老用户升级后不会看到引导；首装标记 3 秒内读不到时直接进入主界面。
- **2. 更新弹窗（Windows 与 macOS）**：
  - 后台发现新版时弹窗展示当前版本、新版本、安装包大小和更新内容，代替顶部横幅与 toast。弹出时不抢输入焦点。
  - 「稍后」在本次运行期间不再为同一版本弹窗；「忽略此版本」不再自动提醒，手动检查仍可见。
  - 手动检查立即弹窗，检查中、发现新版、已是最新、检查失败都在同一弹窗里反馈。从托盘或菜单栏检查不再跳到设置页。
  - 下载进度与安装失败显示在弹窗里。点「后台更新」收起后，进度转到页面顶部。
- **3. 修复更新内容缺失**：`latest.json` 的说明一直只有「DevPulse v0.2.x」，客户端又优先采用它，因此看不到真正的更新内容。现在发布时从 `CHANGELOG.md` 写入该版本的内容，客户端优先取 Release 正文并忽略占位文字。

## devpulse：全局 Toast 通知统一至顶栏下方右上角（v0.2.135）（Hub 同步：无需升级 Hub，Schema 仍为 v10）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v10）**：本次仅修改桌面端全局 Toast 定位、测试与文档，Hub 与数据库 Schema 均无改动。从 v0.2.130 及更早版本升级的团队，仍需按 v0.2.131 的要求先升 Hub 再升桌面端。
- **1. 全局 Toast 定位统一（macOS / Windows / Linux 全平台统一）**：
  - 将 `.toasts` 由原先的右下角（`right: 20px; bottom: 20px` + `.cmp-dock/.nt-dock` 时 `bottom: 156px` 临时补丁）统一迁至**右上角顶栏下方**（`top: calc(var(--bar-h) + 12px); right: 16px`），对齐 macOS 原生通知与 Hermesh 桌面交互习惯，彻底解决「设置 → 关于 → 检查更新」等场景下 Toast 压住右下角内容和按钮的问题。
  - 顶部存在 `.content > .banner`（如「发现新版本」更新横幅或警告横幅）时，自动下移至 `top: calc(var(--bar-h) + 60px)`（macOS 非全屏侧栏收起态同步让出红绿灯顶部间距 `top: calc(var(--bar-h) + 96px)`），确保既不遮挡顶部横幅，也不遮挡顶栏右侧按钮。
  - 多条通知改用 `flex-direction: column-reverse` 与顶部下滑入场动效（`translateY(-8px)`），最新一条始终锚定在最上方；容器设 `pointer-events: none` 仅单条 `.toast` 响应点击（`pointer-events: auto; cursor: pointer`），支持窄窗口自适应宽度并补充 `aria-live="polite"` 无障碍属性。
- **2. 全平台统一理由与 Windows 兼容性**：
  - 右下角遮挡并非 macOS 独有，Windows 设置页、卡片列表页同样受旧定位影响；统一迁至顶栏下方右上角后可删除脆弱的底部输入舱偏移补丁，并保持跨系统一致的操作预期，不影响 Windows 原生系统横幅通知及任何既有功能。
- **3. 测试与视觉验证**：
  - 新增 `apps/desktop/tests/toast_position.test.ts` 回归锁定定位、横幅避让与无障碍属性；在 `tests/visual/run.mjs` 增补「设置 → 关于 检查更新（已是最新 / 发现新版本）」与「任务页完成通知」场景，通过 macOS 真实 WKWebView 与 Windows Chrome 深浅双主题截图验证。

## devpulse：macOS 界面第二轮打磨（v0.2.134）（Hub 同步：无需升级 Hub，Schema 仍为 v10）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v10）**：本次只改桌面端界面与文档，Hub 没有改动。从 v0.2.130 及更早版本升级的团队，仍需按 v0.2.131 的要求先升 Hub 再升桌面端。
- **1. 侧栏（仅 macOS）**：
  - v0.2.133 收成一行图标的入口恢复为图标加文字，归在「工作区」分组下。分组可以收起，收起后仍显示当前页面和有待处理的飞书文档。
  - 图标、分组标题与任务标题左侧对齐，任务行略微加高；运行中的任务标题不再整行变灰。
  - 没有任务时只显示一句引导，不再出现空的「进行中」、筛选、排序和「显示已归档」。
- **2. 文字清晰度（仅 macOS）**：
  - 浅色改用系统默认的字体平滑，深色提高字重。真实 WKWebView 窗口实测，同一段文字的笔画覆盖率浅色提高约 18%，深色约 9%。
  - 次要文字去掉蓝调并加深，最小字号从 11px 提到 12px，侧栏底色调亮。
  - 新任务页去掉大面积渐变，Retina 屏上不再出现一圈圈色带。
  - 排查过毛玻璃、合成层与缩放：都没有让文字边缘变模糊，界面也没有使用整页缩放。
- **3. 逐页统一（仅 macOS）**：
  - 设置、团队、胶囊、飞书、概览用量与任务信息栏统一为白底细描边卡片，深色对应略亮的底色；灰底只留给输入框、选中项和代码。
  - 类别与用量筛选改用填充表示选中；飞书「全部文档聚合」不再是蓝框；冲突提示改为中性底加橙点。
  - 表格横线变细，浅色图表配色调亮，深色下 Codex 图标不再露出白色方块。
- **Windows**：外观与功能不变，以上改动均只在 macOS 下生效。

## devpulse：macOS 界面打磨（v0.2.133）（Hub 同步：无需升级 Hub，Schema 仍为 v10）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v10）**：本次只改桌面端界面与文档，Hub 没有改动。从 v0.2.130 及更早版本升级的团队，仍需按 v0.2.131 的要求先升 Hub 再升桌面端。
- **1. 色彩与控件（仅 macOS）**：
  - 底色去掉蓝调，文字分为三档，描边改为半透明细线；全部文字对比度不低于 4.5:1，由测试校验。
  - 菜单、搜索面板与标题栏改为实底，滚动内容不再透到文字后面；侧栏仍使用系统毛玻璃，深色时压得更暗，壁纸较亮也能看清次要文字。
  - 按钮、开关、状态标签、表格与输入框焦点统一收敛，每屏只保留一个蓝色主按钮。
- **2. 侧栏与设置（仅 macOS）**：
  - 「新任务」「概览」保留文字，代码与分支、项目知识库、飞书文档、协作胶囊（个人空间为本机快照）、团队管理收成一行图标；选中项显示名称，悬停显示名称与快捷键。首条任务上移约 130px。
  - 任务行不再重复显示本机设备名，其他设备上的任务照常标明。
  - 设置页导航直接显示在侧栏里，点「返回工作台」回到之前的页面。专家模式的 5 个子项默认收起。
- **3. 任务详情（仅 macOS）**：
  - 需求与偏离检测从正文上方移到标题栏，点击可查看报告、编辑需求、运行或停止检测；只有检测到偏离时显示红色。
  - 任务进度默认只显示当前一步，等待审批时会注明；会话汇总默认收成一行，点击展开。
  - 等待审批时不再同时显示运行状态行；长时间无输出改为提示「已 N 分钟无新输出」。
  - 停止与发送共用输入框右下角的同一个位置。
- **4. 新任务与搜索（仅 macOS）**：就绪提示不再重复 Agent 名称，快捷键写作 ⌘↩；搜索筛选收进搜索框右侧的按钮。
- **Windows**：外观与功能不变，以上改动均只在 macOS 下生效。

## devpulse：macOS 桌面版（Apple Silicon）（v0.2.132）（Hub 同步：无需升级 Hub，Schema 仍为 v10）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v10）**：本次只涉及桌面端、构建流水线与文档，Hub 没有改动。从 v0.2.130 及更早版本升级的团队，仍需按 v0.2.131 的要求先升 Hub 再升桌面端。
- **1. 安装包与应用内更新**：
  - Release 新增 `DevPulse_<版本>_aarch64.dmg`（M 系列芯片，macOS 13 以上）与签名更新包，`latest.json` 新增 `darwin-aarch64` 条目，`windows-x86_64` 条目不变。
  - 安装包没有 Apple 开发者签名与公证，首次打开需放行一次：macOS 15 以上在「系统设置 → 隐私与安全性」点「仍要打开」，macOS 13/14 右键打开，或用 `xattr` 移除隔离属性。步骤见 `docs/getting-started.md`。
  - 从 dmg 或「下载」文件夹直接运行时无法更新，会提示先拖入「应用程序」。
  - Intel 机型暂无预编译包，评估结论见 `docs/build-and-release.md`。
- **2. 原生外观**：侧栏使用系统毛玻璃材质并随窗口激活状态变化；红绿灯与侧栏按钮对齐；菜单、悬浮卡、搜索与通知面板为半透明模糊浮层；滚动条由系统绘制；深浅色跟随系统。
- **3. 菜单栏与快捷键**：新增中文菜单栏；快捷键改为 ⌘ 系，设置页与快捷键面板同步显示 ⌘ / ⇧ / ↩；菜单栏图标随系统深浅变化。
- **4. macOS 行为修正**：
  - 输入法选词时按回车不再误发送。
  - 右键只在输入框、已选文字与正文上出现系统菜单，不再弹出浏览器菜单。
  - 从访达启动时，复制中文不再丢失。
  - 用 Homebrew 安装 Grok 时附带的 `agent` 命令不再被当作 Cursor 探测，Agent 扫描缓存恢复生效。
  - 窗口在后台时不再被系统降频，任务状态保持更新。
- **5. 构建与测试**：CI 新增 macOS 任务（单元测试、打包、签名与启动校验）；Release 新增 macOS 构建并在 Windows 与 Hub 之后单独追加，排队或失败都不影响两者发布；界面巡检支持真实 WKWebView。
- **Windows**：外观与行为不变，macOS 样式与窗口配置均单独隔离。

## devpulse：管理员重置密码、本人改密与飞书派活脱敏隐私说明修正（v0.2.131）（Hub 同步：必须同步升级 Hub，先升 Hub 再升桌面端，Schema 仍为 v10，无需改库迁移）

- **Hub 同步说明（必须同步升级 Hub · 先升 Hub 再升桌面端 · Schema 仍为 v10 · 无需改库迁移）**：本次在 `devpulse-hub` 新增管理员重置密码、本人改密、运维 CLI 应急重置与服务端入库前飞书派活结果凭据脱敏，不涉及 SQLite 表结构变更（Schema 保持 v10）。团队部署请先升级 Hub（Docker/GHCR 镜像或 Release 原生静态二进制），再升级桌面端；新桌面端连旧版 Hub 时点击重置/改密会收到明确升级提示，不影响其他功能。
- **1. 补齐密码重置全路径，消除「找管理员重置密码」假入口（`devpulse-hub` / `apps/desktop`）**：
  - **管理员重置成员密码（`POST /api/members/{id}/reset-password`）**：遵循 `owner::guard_target` 层级护栏（管理员可重置普通成员，超级管理员可重置普通成员与其他管理员，任何人均不可经 API 重置超级管理员或自己，已停用账号需先启用）；使用 `getrandom` 生成 16 位无歧义随机临时密码（`XXXX-XXXX-XXXX-XXXX`），Argon2id 哈希落库后立即吊销该账号全部 `tokens`、断开 SSE 连接并清除 `login_failures` 登录锁定，写入 `member.reset_password` 审计（绝不记录密码明文），仅本次响应返回一次临时密码。`/api/health` 的 `features` 新增 `password_reset`。
  - **成员本人在线改密（`POST /api/auth/change-password`）**：校验当前密码（按 `username:pwchange` 60 秒 5 次限流），修改成功后保留当前设备令牌、注销其他设备令牌并写入 `member.change_password` 审计。
  - **服务器运维 CLI 应急重置（`devpulse-hub [--data ./hub-data] password reset <用户名>`）**：用于超级管理员或全部管理员忘记密码场景，停服备份后重置并写入 `member.cli_reset_password` 审计。
  - **桌面端入口与提示对齐**：在「团队 → 通讯录」成员操作菜单新增 **重置密码** 与一次性临时密码复制弹窗，在本人行新增 **改密码** 弹窗；审计日志（`TeamOwner.tsx`）补齐 3 项动作中文描述与筛选；登录失败提示（`pilot.ts`）更新为真实可走的完整路径。
- **2. 飞书派活结果与审批双重凭据脱敏（`apps/desktop/src-tauri` / `devpulse-hub`）**：
  - 桌面端 `dispatch_queue::result_body` 与 `hub::sanitize_payload` 在出站前对 `summary` 与 `action_desc` 执行 `devpulse_core::sanitize::scan_and_redact_text` 凭据脱敏；
  - Hub 端 `feishu_bot::report_result`、`report_hold` 与 `post_approval` 在入库（`feishu_dispatches.result_full` / `result_summary`、`feishu_dispatch_actions.summary`、`feishu_dispatch_approvals.action_desc`）与渲染飞书卡片前执行服务端二次脱敏。
- **3. 隐私边界与初始化口令文档如实同步**：
  - 同步更新 `README.md`、`README.en.md`、`SECURITY.md`、`AGENTS.md`、`docs/feishu-docs.md`、`docs/hub-deploy.md`、`docs/getting-started.md`、`docs/overview.md`、`deploy/hub/native/hub.env.example` 与在线新手图文入门手册（`gh-pages`）：如实说明桌面端普通对话留本机、团队飞书派活会上传 Agent 本轮最终回复与审批描述、经双重凭据脱敏、存于自托管 Hub `hub.db` 的 `feishu_dispatches.result_full`（按需读取仅限执行人本人，他人 403）并渲染至飞书卡片；明确 `DEVPULSE_HUB_SETUP_TOKEN`（初始化口令）保持可选，内网部署可不设、公网部署或换机迁移前建议设。

## devpulse：飞书群 @多人自动拆成父子协作单（v0.2.130）（Hub 同步：必须升级 Hub，先升 Hub 再升桌面端，Schema v9 → v10）

- **Hub 同步说明（必须升级 Hub · 先升 Hub 再升桌面端 · Schema v9 → v10）**：首次启动自动升级数据库，只加列和索引，不改写存量胶囊；升级前自动留存 `hub.db.pre-v10-<毫秒>.bak`。旧 Hub 打不开 v10 数据库，回退须连同备份一起恢复。旧桌面端连接新 Hub 可照常处理子任务，但看不到需求单；新桌面端连接旧 Hub 时不显示协作需求入口。
- **1. 群聊 @多人拆单（`devpulse-feishu`、`devpulse-hub`）**：
  - `@机器人` 再 @ 2–8 位成员，写入 1 条多维表记录，建 1 个需求和每人 1 个子任务，不启动任何成员的本机 Agent。按 @ 后面的文字识别分工，`抄送 @某人` 不分配子任务。
  - 超过 8 人，或有成员无私有项目权限、账号已停用时，整单不建并说明原因。
  - 项目级开关默认开启，只处理新消息，可在桌面端「团队管理」页关闭。关闭后只指派给第一位，并在卡片提示其余人未生成子任务。
  - **行为变化**：项目未绑定多维表时，@多人改为提示先绑定，不再直接派给第一位。
- **2. 状态、权限与通知**：
  - 需求状态由子任务汇总：未取消的子任务全部完成才完成，全部取消才取消；不能直接认领或标记完成。
  - 子任务负责人只能释放、不能取消，停止本机任务也不会取消子任务。取消整单仅限提单人和团队管理员，需二次确认，已完成的子任务保留；重新打开时只恢复被连带取消的部分。
  - 未绑定成员的子任务为其预留，绑定后自动转为待接手，超过 24 小时提醒提单人。
- **3. 多维表回写**：一个需求只占一行，负责人列写入全部成员并保留手动添加的人；人员列只允许一人时只写第一位并提示。在表里改成「已关闭」但仍有子任务未完成时，只提醒提单人。
- **4. 桌面端**：协作胶囊新增「协作需求」视图，显示进度与各子任务状态，子任务详情可跳转到所属需求；概览动态中同一需求只占一条。
- **5. 缺陷修复**：
  - 一条消息 @ 达到 10 人时，正文里的人名会错乱（`@_user_1` 误匹配 `@_user_10`）。
  - 副本备份与恢复会丢失胶囊的提单人和预留人标识。
- **6. 接口**：新增 `PATCH /api/capsules/{id}/title`、`GET /api/capsules?box=collab` 与 `?view=tree`；`/api/health` 的 `features` 新增 `capsule_subtasks`。

## devpulse：飞书群引用提单自动拉取被引用消息原文（v0.2.129）（Hub 同步：必须同步升级 Hub，升级顺序不限，Schema 仍为 v9）

- **Hub 同步说明（必升 Hub · 升级顺序不限，建议先升 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次修复覆盖 `devpulse-feishu` 与 `devpulse-hub` 服务端飞书群引用提单链路，不涉及数据库表结构迁移，旧版桌面端无需配合改库即可直接查看包含引用块的胶囊正文；**团队部署必须升级 Hub**（Docker/GHCR 镜像或 Release 原生静态二进制）以启用群引用提单拉原文。
- **1. 飞书单条消息拉取与富文本图文/卡片解析（`devpulse-feishu`）**：
  - `api.rs` 新增 `FetchedMessage` 与 `FeishuBotApi::get_message(message_id, chat_id)`，调用 `GET /open-apis/im/v1/messages/{mid}?user_id_type=open_id`，解析消息类型、`body.content`、兼容字符串/对象结构的 `mentions`、`deleted` 撤回标志与发送人真实姓名（优先群成员/缓存，过滤占位名）。
  - `ws.rs` 增强 `extract_post_text` 支持 `img` 图片元素与 `media` 视频元素，增强 `extract_interactive_text` 兼容卡片 JSON 2.0，并新增 `extract_quoted_message_text` 为纯图片、纯多图富文本、图文混排、文件、音视频、卡片、合并转发等给出清晰中文说明。
  - `card.rs` 新增 `truncate_preview_markdown`，让 S1 待认领卡、S2 定向待接手卡与 S3 已认领卡的正文预览保留换行与 `> 引用块` 段落结构。
- **2. 群聊引用回复提单正文拼接、标题回退与非阻塞降级（`devpulse-hub`）**：
  - `feishu_bot.rs` 在 `handle_intake_message` 中对未命中机器人历史卡片的 `msg.parent_id` 发起带 5 秒超时的原文拉取（发送人优先匹配 Hub 成员显示名，其次飞书实名），同时覆盖默认群提单入池（S1）、显式提单指令与 `@机器人 @某成员` 定向提单（S2）；引用机器人既有提单卡/分析卡仍走原有 `handle_quoted_card_reply` 逻辑零回归。
  - `feishu_sync.rs` 新增 `QuotedIntakeContext`、`format_quoted_message_block`、`select_intake_title_source` 与 `compose_quoted_intake`：按与文档评论 `quote` 一致的 Markdown 引用块格式（`> 发送人：原文\n\n提单正文`）拼入胶囊正文与多维表「描述」列，并将 `quoted_message_id` / `quote` / `quoted_sender` / `quote_notice` 持久保留在 `source_meta_json` 中（2 分钟多维表轮询不覆盖）。
  - 标题优先取提单正文（有效字符 ≥ 6 字）；提单正文为空或太短（如 `看下`、`修一下` 或仅发 `@机器人 #项目`）时回退取引用原文作标题（若引用为纯图片说明且有简短正文则保留简短正文）；60 秒去重与写入幂等键纳入拼接后正文，避免不同引用发相同短语被误合并。
  - 拉取失败（缺 `im:message:readonly` 权限、原消息已撤回、无可读文本或超时）绝不阻塞提单，照常写多维表与建胶囊并在卡片橙色提示行注明未拉到原因（后续卡片刷新通过 `load_capsule_group_hints` 继续保留该提示）。
- **3. 回归验证与手册同步**：
  - 新增 `devpulse-feishu`（图文/图片/JSON 2.0 卡片/撤回/权限错误/卡片预览）与 `devpulse-hub`（`feishu_sync` 引用块格式与标题阈值、`feishu_bot` 9 场景端到端回归：短正文取引用、长正文优先、纯图片空正文、图文定向、权限不足/撤回非阻塞+刷卡保留、失败空正文提示、不同引用防误去重与引用机器人卡片零回归）单元测试。
  - 远端 `ai-sandbox` 全量 `cargo clippy`、`cargo test`（`devpulse-core` / `devpulse-feishu` / `devpulse-hub` / `devpulse-runner`）、本机 `devpulse-desktop` 单测与前端 Vitest / `vite build` 全部通过；同步更新 `docs/feishu-docs.md`、`docs/overview.md` 及在线新手入门手册（`gh-pages`）。

## devpulse：概览实时页与任务悬浮卡改版（v0.2.128）（Hub 同步：无需升级 Hub，Schema 仍为 v9，纯桌面端）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：只改桌面端界面，不涉及 `devpulse-hub`、`devpulse-core`、`devpulse-runner`、`devpulse-feishu` 或数据库；团队部署无需升级或重启 Hub。
- **1. 待处理与进行中跨空间汇总**：此前只显示当前空间，其他空间等待确认的任务可能一直没人处理。现在汇总全部空间并标明归属，审批可直接答复，打开任务时自动切换空间。最近完成、已停止与团队动态仍只看当前空间。只读取本机已有数据，不在空间之间传递。
- **2. 任务链路图重做**：结构为「发起方 → 本机 → 空间 → 项目」，只有个人空间时不显示空间列；每列最多 4 个位置，收起部分写明待确认与运行中数量；筛选时节点不移位。修复旧图中间卡撑出底板、节点多时重叠。图中移除成员设备分组与同步入口，设置中的多设备同步不变。
- **3. 任务面板与空状态**：空分组不再占位；待处理不受项目筛选影响；已停止显示真实总数；没有项目、没有任务、筛选无结果分别给出说明与动作。
- **4. 团队协作动态**：范围改分段、类型改下划线页签、团队页项目改下拉；来源只标一次；加载、失败、离线与空状态分开说明，失败时保留旧内容并可重试；晚到的旧请求不再覆盖新结果；概览可直达团队页动态。
- **5. 侧栏空间切换器**：其他空间有任务待确认亮橙点，仅有运行中亮蓝点，菜单写明各空间数量。
- **6. 任务悬浮卡**：进展与代码交付分两块显示；新增目标分支、说明、复制分支名与提交号、在浏览器打开仓库或 GitHub 分支对比页。
- **7. 页签滚动修复**：下划线页签出现时不再把整页拉到页签处。
- **8. 验证**：前端 81 文件 402 项测试、构建与双主题巡检通过；巡检新增多空间、筛选、离线、空闲、无项目、团队动态与悬浮卡场景。

## devpulse：浏览与导航列表选中态去掉描边（A/B 选 B）（v0.2.127）（Hub 同步：无需升级 Hub，Schema 仍为 v9，纯桌面端）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次为纯桌面端样式、设计规范、门禁测试与文档配图更新，零业务功能逻辑改动，不涉及 `devpulse-hub`、`devpulse-core`、`devpulse-runner`、`devpulse-feishu` 或数据库 Schema 改动；团队部署无需升级或重启 Hub。
- **1. 全站浏览/导航列表选中态只保留底色、去掉描边（含深浅主题）**：移除 `apps/desktop/src/styles.css` 中 S1a（`.side .nav.sel`、`.row.sel`、`.space-sw[aria-expanded=true]`）与 S1b（`.nav.sel`、`.set-nav .nav.sel`、`.kb-row.sel`、`.gb-all.on`、`.br.on`、`.git-row.on`、`.sp-file.sel`、`.commit-file-row.sel`、`.store-files button.on`、`.sp-row[aria-selected=true]`）选中态的 `box-shadow: inset 0 0 0 1px var(--border-selected)` 内描边并清理冗余 `box-shadow` 过渡，深浅双主题只保留阶梯中性底色与字重/图标提亮，不再与按钮或键盘焦点环混淆；分段滑块（S2）、筛选激活胶囊（S3a）与可选方案卡（S3b）仍保留各自规范边界与描边。
- **2. 设计规范与方案文档同步**：更新 `docs/design-system.md` 核心铁律 #2、§3.3 `--border-selected` 边界、§3.5 S1a/S1b、§5 C13–C15、§6 P1-2/P1-3 与 §7.2 人眼走查清单；同步更新 `docs/plan-ui-polish-opus.md`，将「2.3 浏览选中去描边」标记为已于 `v0.2.127` 落地。
- **3. 静态与运行时门禁升级**：更新 `apps/desktop/tests/filter_chip_style.test.ts` 与 `apps/desktop/tests/design_system_gate.test.ts` 断言全站 S1a/S1b 浏览与导航列表选中态在深浅双主题均只保留底色、禁止 `border` / `box-shadow` / `--border-selected` 描边；`apps/desktop/tests/visual/run.mjs` 新增真实 Chrome 计算样式门禁，验证渲染后选中项 `boxShadow === "none"` 且四边框为 0。
- **4. 全量验证与手册截图同步**：前端 78 文件 378/378 单测、`tsc -b && vite build`、`1240×800` 与 `1920×1040` 双尺寸双主题 88 张视觉巡检及远端 `ai-sandbox` 全量 Rust CI 全绿；同步重拍 README 4 张预览图与在线新手手册 57 张界面截图并推送 `gh-pages`。

## devpulse：v0.2.125 复审剩余项收口（v0.2.126）（Hub 同步：无需升级 Hub，Schema 仍为 v9，纯桌面端）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次为纯桌面端样式、巡检场景与文档勘误收口，零功能逻辑改动，不涉及 `devpulse-hub`、`devpulse-core`、`devpulse-runner`、`devpulse-feishu` 或数据库 Schema 改动；团队部署无需升级或重启 Hub。
- **1. 提单弹窗底部预览区严格统一 16px**：`styles.css` 将 `.cap-preview-box` 的 `gap` 由 8px 调整为 16px，并清零直接子元素（`.banner` / `.row-flex` / `.cap-sec` / `.cap-ctx` 等）的外边距；`CapsulesPage.tsx` 删除警示条内联 `marginBottom: 8` 与未推送改动区块内联 `marginTop: 8`。DOM 实测「发送到团队」与「仅存本机」两种模式下，深化信息卡、警示条、说明行与现场卡片间距全部精确为 16px（消除原 28px 叠加问题）。
- **2. 深色菜单与快捷键分隔线对比度修复**：深色主题下 `.menu hr` 与 `.shortcut-row` 分隔线由 `--border-subtle`（`#2b2e36`）改用 `--border-default`（`#343843`），与菜单底色 `#262931` 及快捷键列表底色 `#282b33` 的对比度提升至约 1.24 / 1.21，清晰可见；同步更新 `design_system_gate.test.ts` 静态门禁断言。
- **3. 方案文档与变更日志勘误**：在 `docs/plan-ui-polish-opus.md` 中将仍使用 `.cap-pill` 的 `CapsuleCard` 移至 `Tag` 未迁移范围；更正 `CHANGELOG.md` 与 `docs/CHANGELOG.md` 中 `v0.2.125` 关于提单弹窗 16px 间距的范围表述。
- **4. 巡检覆盖展开菜单与滚底预览并同步手册**：`apps/desktop/tests/visual/run.mjs` 新增展开菜单（`menu-open`）与提单弹窗滚底（`capsule-new-bottom`）场景，重拍 `1240×800` 与 `1920×1040` 双尺寸双主题全量 88 张证据包并实测间距与分隔线；同步重拍在线新手手册 57 张界面截图并推送 `gh-pages`。

## devpulse：v0.2.124 双复审小修清单全部收口（v0.2.125）（Hub 同步：无需升级 Hub，Schema 仍为 v9，纯桌面端）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次为纯桌面端样式、测试门禁与文档收口，不涉及 `devpulse-hub`、`devpulse-core`、`devpulse-runner`、`devpulse-feishu` 或数据库 Schema 改动；团队部署无需升级或重启 Hub。
- **1. 深色弹窗层级补齐**：为深色弹窗内的「交接说明」（`.capsule-body`）与快捷键列表卡（`.shortcuts-list`）补齐 `--bg-raised`（`#282b33`）与 `1px solid var(--border-default)` 描边，消除与弹窗底色 `#23252c` 融合问题。
- **2. 分隔线令牌统一与飞书左栏贴线修复**：
  - 菜单 `.menu hr` 与快捷键弹窗 `.shortcut-row` 分隔线由 `--bg-control` 改用 `--border-subtle`，消除深色近黑分隔线。
  - 修复 v0.2.124 引入的飞书页左栏贴线：为 `.feishu-nav .kb-top` 单独设置 `padding: 6px 12px`、`.feishu-nav .kb-list` 设置 `padding-top: 8px`，按钮与分隔线留白 6px、卡片与分隔线留白 8px，且左栏分隔线与右栏 `.feishu-filters` 分隔线像素级对齐（均在 y=89px）。
- **3. 提单弹窗上半部分表单组间距统一 16px**：`.dialog-b` 组间距规则纳入 `.cap-form-row` / `.cap-title-row` / `.cap-preview-box` / `.banner`，清零网格容器内 `.field` 旧 12px 外边距并设网格行距 16px，移除 `CapsulesPage.tsx` 顶部内联 `marginBottom: 8`（底部预览区 `.cap-preview-box` 子元素叠加导致的 28px 间距已于 v0.2.126 一并收口）。
- **4. 环境自检警示态与 32px 控件高度收敛**：环境自检存在「需注意」项时顶部状态灯改用警示色（`dot-w`）并展示「X 项需注意」提示（全部正常时保持无彩色标签）；新任务页 `.hero .select` 高度由 34px 收敛为 32px。
- **5. 巡检工具防主题串味与门禁加固**：`apps/desktop/tests/visual/run.mjs` 改为深浅主题分批执行、同步设置 `prefers-color-scheme` 并加 `--disable-gpu` / `Page.bringToFront`，截图前强制校验 `dataset.theme` 与页面实际背景亮度，同时将控件高度门禁严格收紧为 `24/28/32px`（移除 34px 豁免）；新增设计系统静态门禁与环境自检警示态回归单测。
- **6. 方案文档诚实补全与手册同步**：`docs/plan-ui-polish-opus.md` 补齐 `Button` 未接入业务页、`Tag` 仅迁胶囊/团队未迁任务页、`SkeletonList` 仅接知识库及多设备链路图边界未完项；重拍 1240×800 与 1920×1040 共 80 张双主题证据包、README 4 张配图与在线新手手册 57 张界面截图。

## devpulse：UI 质感优化二三期补齐与审核未通过项修复（v0.2.124）（Hub 同步：无需升级 Hub，Schema 仍为 v9，纯桌面端）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次为纯桌面端前端组件与界面交互优化，不涉及 `devpulse-hub`、`devpulse-core`、`devpulse-runner`、`devpulse-feishu` 或数据库 Schema 改动；团队部署无需升级或重启 Hub。
- **1. P0 审核瑕疵修复**：
  - 深色弹窗内卡片（`.cap-sec`/`.cap-tier-box`/`.cap-handover-item`/`.fg-card`/`.card`）按 `--bg-raised`/`--bg-tile` + `--border-default` 明确分层，消除与弹窗底色 `#23252c` 融合问题。
  - 去除 `.git-body`/`.docs-body`/`.docs-empty-wrap` 叠加的上边框双线；设置页表单分隔线由 `--bg-control` 改回 `--border-subtle`。
  - 概览页移除重复的「有 N 个任务需要你确认」横幅，将链路图下移至「进行中」之后并压缩高度至 220px 以内；运行行改用蓝色三点并将项目色块移至项目名前。
  - 胶囊新建与详情页移除「第二层 / 第三层」内部术语，统一弹窗表单组间距为 16px；修正新任务页未选 Agent 时的「未选择 Agent 未就绪」文案。
  - 环境自检正常项去掉绿色「正常」标签（异常项仍醒目标注），整页仅保留「重新全面检测」一个主按钮。
- **2. 第 2 期组件一致性落地**：
  - 新增 `Tag`（20px 等高、5 档语义色）、`Button`（24/28/32px 三档）、`SkeletonList`（200ms 延迟防闪屏）与 `EmptyState` 统一组件。
  - 全仓 11 处原生 `<select>`（`FeedbackDialog`、`RequirementSplitPanel`、`DriftWidgets`、`AgentsSection`、`KbContextBill`）全部替换为自定义 `Select`，`design_system_gate.test.ts` 新增原生 `<select>` 清零门禁。
- **3. 第 3 期逐页去重落地**：
  - **任务会话（3.2）**：运行与准备阶段仅在输入舱保留一个「终止」按钮，顶栏入口收进「更多操作」菜单并删除状态行重复按钮；已结束回合的未完成清单不再误标「进行中」，改为「结束时完成 X/Y」（同时修复运行中回退快照时误判已结束的问题）。
  - **代码与分支（3.3）**：合并横幅统一 8px/16px 留白与长冲突换行，冲突态「中止合并」改为危险次级按钮。
  - **项目知识库（3.4）**：个人与团队模式统一页面标题为「项目知识库」，目录/标签/必读/复核/参考项目收进带已启用计数与一键清除的「筛选」弹出层，收敛控件高度至 24/28px。
  - **协作胶囊（3.5）**：卡片首行固定为 `#编号` + 标题 + 状态以对齐所有标题左边缘，次行收敛为最多 4 个标签且去重项目名；类别与项目两行筛选合并为单行；补发失败改用标准横幅；1240×800 首屏可见 5+ 张卡。
  - **飞书文档（3.6）**：文档卡收敛为「拆解需求」与更多菜单（移除常驻红色「解绑」）；右侧类型筛选改为自定义下拉消除同行混用选中样式；搜索框最小宽度 200px。
  - **团队管理（3.7）**：团队名称与中心地址合并为单张概览卡；项目卡仅常驻次级「新建任务」与更多菜单，本地目录合并为单行直达更换/解绑（1240×800 首屏可见 5 个项目，整页仅「新建项目」一个主按钮）；通讯录成员管理操作收进更多菜单防误点。
- **4. 巡检门禁升级、验证与文档同步**：
  - `tests/visual/run.mjs` 升级为浅色/深色双主题同时校验整数字号、字号种数上限与标准控件高度阶梯，补齐胶囊详情弹窗与通讯录场景，1240×800 与 1920×1040 共 80 张双主题截图门禁全过。
  - 同步更正 `docs/plan-ui-polish-opus.md` 的已完成与未做清单（2.3 A/B 待定、4.2 退场、4.3 Tooltip、第 5 期 Windows 自绘外框及 Windows 真机核验）。
  - README 4 张配图与在线新手手册 57 张界面截图已同步重拍更新。

## devpulse：UI 质感优化——字号、间距、状态色与动效统一（v0.2.123）（Hub 同步：无需升级 Hub，Schema 仍为 v9，纯桌面端）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次只改桌面端样式、令牌、动效与状态细节，不涉及 `devpulse-hub`、`devpulse-core`、`devpulse-runner`、`devpulse-feishu`，业务逻辑与数据流不变。
- **1. 字号字重令牌**：收敛为 9 档整数字号（`--fs-*`）与 4 档字重（`--fw-*`），消除 `em` 连乘产生的小数字号；新任务页取消整页缩放。
- **2. 圆角、间距与控件**：圆角、间距阶梯、控件高度统一，描边改为整数像素，原生下拉框换为统一外观。
- **3. 动效与禁用态**：过渡和进场动画统一为 4 档时长与一条曲线；禁用控件不再出现悬停、按压反馈。弹层仍为直接关闭，没有退场动画。
- **4. 状态色**：运行中统一为蓝色三点，绿色只表示在线与成功；项目色点改为方块。
- **5. 密度与标题栏**：侧栏、概览、审批卡与需求偏离条收紧，概览标题并入顶栏，Windows 顶栏改为实底、遮罩去掉模糊。1240×800 下首条任务上移 81px，可见任务 4 → 7 条；1024×680 下 2 → 4 条。
- **6. 巡检工具与门禁**：新增 `pnpm test:visual`，双主题渲染 18 个界面并检查字号、溢出与兜底页，`--set manual` 可重拍手册和 README 配图；`design_system_gate.test.ts` 新增字号、圆角、间距与动效断言。
- **7. 验证与文档**：前端 78 文件 374/374 与生产构建通过；沙箱真实链路脚本 18/18 与 12/12 通过。README 4 张图与在线新手手册 57 张界面图已重拍。
- **未验证**：截图在 macOS 上生成，Windows 真机的字形效果尚未实测。

## devpulse：设置关于页新增一键打开新手入门手册入口并全量更新手册截图与飞书三路径指南（v0.2.122）（Hub 同步：无需升级 Hub，Schema 仍为 v9，纯桌面端与文档更新）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次为纯桌面端 UI 与在线新手手册更新，不涉及 `devpulse-hub`、`devpulse-core` 或 `devpulse-runner` 任何改动；团队 Hub 若已升级至 `v0.2.121`（或按需升级）则本次无需再次升级或重启。
- **1. 应用内一键打开新手入门手册（`SettingsPage.tsx`）**：在「设置 → 关于」新增「使用帮助 → 新手图文入门手册」分组与「打开新手入门手册」主按钮，点击通过 `@tauri-apps/plugin-opener` 在系统默认浏览器打开 `https://timonx-xx.github.io/devpulse/`；补充 `beginner_manual_entry.test.tsx` 回归单测（前端 78 文件 371/371 全通过，`tsc -b && vite build` 通过）。
- **2. 新手图文入门手册旧图全量替换与飞书三路径扩写（`gh-pages`）**：基于合入 `v0.2.120`（飞书设置 UI 错位修复）与 `v0.2.121`（去默认 Agent）后的最新界面，全量重拍脱敏 Retina 截图并优化为 WebP，替换概览页、快速上手向导、Agent、新任务、任务详情、代码与分支、知识库、全部设置子页、关于页、反馈诊断弹窗、项目飞书源弹窗与第 13 章异常自检态等旧版截图；第 7 章着重扩写为个人（2 步）/ 团队普通成员（2 步）/ 团队管理员（3 步）手把手逐步图文版，同步图注与目录锚点并完成 GitHub Pages 在线验证。

## devpulse：去掉默认 Agent 并补齐全链路及飞书认领前置绑定引导（v0.2.121）（Hub 同步：需同步升级 Hub，升级顺序不限，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（需同步升级 Hub · 升级顺序不限 · Schema 仍为 v9 · 无需改库迁移）**：`devpulse-hub` 新增 `GET /api/feishu/dispatches/pending` 可选 `agent_ready` 在线就绪态追踪（纯内存，不改表结构）、`POST /api/feishu/dispatches/{id}/result` 的 `need_agent` 状态、胶囊卡片 `need_agent` 阶段与 `feishu_need_agent` 桌面端事件，并在 `/api/health` 的 `features` 中声明 `agent_readiness_guard`。团队部署需同步升级 Hub 以在飞书卡片侧即时展示「需先绑定 Agent」橙色引导卡与「已就绪，开始分析 / 释放回池 / 取消提单」按钮；未升级旧版 Hub 时桌面端亦自动降级送达友好绑定提示，不丢弃通知、不崩溃。
- **1. 去掉默认 Agent 与统一就绪判定（`devpulse-runner`）**：
  - `agents::load_configs` 未配置时返回空列表，不再默认启用 `codex`；`Engine::create_task`、`agent_models` 与 `kb_qa` 去掉静默 `codex` 回退，未指定 Agent 时返回明确提示。
  - 新增 `AgentReadinessReport` / `build_readiness_report` 与 `Engine::inspect_agent_readiness` / `has_ready_agent_fast`，复用现有 `discovery_cache::scan_all_cached` 与 `probe_agent_with_options`（覆盖 Codex / Claude Code / Grok / Gemini / ACP 登录与连通检测）并辅以短期探活缓存判定本机已就绪（已启用 + 已安装 + 登录通过）Agent。
- **2. 飞书发起任务与认领胶囊前置绑定引导（`devpulse-feishu` / `devpulse-hub` / `devpulse-runner` / `apps/desktop/src-tauri`）**：
  - `devpulse-feishu` 新增 `need_agent_card` 与 `capsule_need_agent_card` 橙色引导卡。
  - 个人飞书机器人建任务/续接/确认执行前先检本机就绪 Agent；无就绪 Agent 时直接回发引导卡并触发桌面端 `AgentSetupRequired` 弹窗，不创建失败任务。
  - 团队 Hub 与 `HubDispatchBridge` 双重前置守卫：在线设备上报 `agent_ready=0` 时，群聊 `@机器人` 派活或卡片点「认领并分析 / 接手并分析 / 开始分析」立即返回绑定引导卡（保留认领态，不创建失败派活）并向桌面端推送 `feishu_need_agent`；离线入队派活在桌面端上线领取前同样复检就绪态并上报 `need_agent`，零启动报错。
- **3. 桌面端全入口去默认 Agent 与引导体验（`apps/desktop`）**：
  - 移除设置页「默认 Agent / 设为默认」及新任务、概览、环境自检、问知识库、需求拆解、历史总结中的 `codex` 默认回退；`AgentPicker` 空态展示「选择 Agent」并标注各 Agent 就绪状态。
  - 新增 `AgentReadyGuardBanner` 与 `AgentSetupRequiredModal`：新任务发送、任务续聊、待认领池「认领并让 Agent 开工」、胶囊「恢复并启动任务」与飞书文档转任务前统一校验就绪态，未选择或所选未就绪时引导一键切换已就绪 Agent 或直达「设置 → Agent」（待认领池支持「仅认领，暂不开工」）；全局监听 `agent_setup_required` 弹出绑定入口。
- **4. 验证与文档同步**：`ai-sandbox` 远端 `cargo clippy` 与全量 Rust 单测通过（`devpulse-core` / `devpulse-feishu` / `devpulse-hub` 121/121 + e2e / `devpulse-runner` 346/346），本机 `devpulse-desktop` 58/58 通过，前端 Vitest 77 文件 367/367 与生产构建通过；同步更新 `README.md`、`README.en.md`、`docs/getting-started.md`、`docs/feishu-docs.md`、`CHANGELOG.md` 与在线入门手册（`gh-pages`）。

## devpulse：修复飞书设置三项 UI 排版与控件样式错位（v0.2.120）（Hub 同步：无需升级 Hub，Schema 仍为 v9，纯桌面端 UI 修复）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次为纯桌面端样式与布局修复，不涉及 `devpulse-hub`、`devpulse-core` 或 `devpulse-runner` 任何改动；团队部署的 Hub 无需升级或重启，直接升级桌面端即可生效。
- **1. 团队机器人配置摘要左对齐两列网格（`TeamFeishuAdvanced.tsx` / `styles.css`）**：将「配置摘要」改为堆叠行（`<Row stack>`），`.feishu-status-pills` 由右对齐换行流式布局改为 `repeat(2, minmax(0, 1fr))` 左对齐等宽网格（560px 以下自动单列），4 枚状态标签（App ID / App Secret / Verification Token / Encrypt Key）严格列对齐、消除参差与第二行悬空。
- **2. 飞书向导按钮旁提示去按钮感（`styles.css` / `TeamFeishuSection.tsx`）**：将 `.fw-whisper`（含「点一下，用手机扫」「点一下复制」「选全部成员，再发布」等）由强调色描边胶囊改为透明无边框纯文本提示（`pointer-events: none; user-select: none`），并将管理员第 2 步提示顺移至按钮组右侧。
- **3. 「飞书（国内版）」下拉框样式与等高对齐（`styles.css`）**：为 `.feishu-secret-row` 内的 `.select:not(.block)` 补齐 32px 高度、`--bg-raised` 填充、`1px --border-strong` 边框、悬停/聚焦/展开/禁用双主题状态及 14×14 下拉箭头（展开 180° 翻转），并与机器人名称输入框 32px 像素级等高对齐。
- **4. 回归测试与双主题实机核对**：补齐 `design_system_gate.test.ts`、`team_feishu.test.tsx` 与 `feishu_personal.test.tsx` 断言（76 文件 366/366 全绿、`tsc -b && vite build` 通过），在浅/深双主题真实浏览器渲染核对并同步更新 `gh-pages` 新手手册截图。

## devpulse：飞书绑定简化 P1 全部落地（v0.2.119）（Hub 同步：需同步升级 Hub，升级顺序不限，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（需同步升级 Hub · 升级顺序不限 · Schema 仍为 v9 · 无需改库迁移）**：Hub 新增管理员向导实时进度 `POST /api/feishu/bot/onboarding` 与单文档核验 `POST /api/feishu/probe-doc`，机器人进群、退群会即时通知桌面端，绑定卡片改为口语文案。Hub 未升级时桌面端仍可用：「开放给同事」退回手动确认，文档核验跳过但不阻断关联。
- **1. 单一入口与角色分流**：移除独立的「设置 → 飞书文档」，旧跳转自动进入「飞书」；没有团队时先选用法，有团队时页顶切换团队与个人。普通成员不请求也不渲染任何管理员内容。
- **2. 单焦点向导**：新增 `FeishuWizard`，个人 2 步、成员 2 步、管理员 3 步；按真实状态变绿，停留 0.8 秒进入下一步；25 秒无进展原位展开排查；「稍后再说」后业务页显示「还差 1 步」。口令自动准备并显示倒计时。
- **3. 健康总览**：新增 `FeishuSteadyCard`，显示在线状态、我的飞书、群与文档，附 3 句可复制用法与交互示例卡；专家项全部折叠。
- **4. 文档粘贴即验**：新增 `FeishuDocProbeField` 与 `feishu_probe_doc_url`，个人与团队共用。
- **5. 个人版单应用**：新增 `single_app.rs` 处理五种存量状态（S0–S4），新扫码机器人附带文档只读权限；两个不同应用不自动覆盖，合并前逐篇检查，合并后可回退。
- **6. 顺带改进**：⌘K 搜「飞书」「绑定」「诊断」直达设置；认领飞书单据时未绑定，就地发口令，绑好后自动补写负责人。修复成员用浏览器授权绑定后跳过「核对身份」的问题。
- **7. 测试**：步数、零黑话、角色隔离、自动推进、超时排查、断点继续、S0–S4 与旧版 Hub 兼容均有用例。飞书接口使用模拟服务，未在真实飞书租户验证。

## devpulse：修复飞书昵称补拉与显示回归、折叠接入进度已完成项与已通过检查（v0.2.118）（Hub 同步：需同步升级 Hub，升级顺序不限，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（需同步升级 Hub · 升级顺序不限 · Schema 仍为 v9 · 无需改库迁移）**：本次修改了 `devpulse-feishu` 与 `devpulse-hub` 的飞书昵称获取、缓存、启动/绑定/入群/按需补拉及重绑保留逻辑，并去掉绑定回复卡片中的「飞书暂未返回昵称」提示；团队部署**需同步升级 Hub** 以自动补齐存量及新绑定成员的真实飞书昵称（不涉及数据库 Schema 变更或协议破坏，Hub 与桌面端升级顺序不限，仅升桌面端即可先消除「飞书未返回昵称」吓人文案并启用进度折叠）。
- **1. 飞书昵称获取、缓存、补拉与防覆盖修复（`devpulse-feishu` / `devpulse-hub` / `devpulse-runner`）**：
  - `crates/devpulse-feishu/src/api.rs`：`cache_user_name` / `cached_user_name` 拦截占位名（「飞书个人用户」、原始 `ou_`）防污染缓存；新增 `collect_chat_member_names` 与 `collect_bot_chat_member_names`，并在 `resolve_member_name` 通讯录接口无权限（`99991672`）或单聊场景下兜底扫描机器人已入群成员（带 60s 冷却），复用已有 `im:chat:read` + `im:chat.members:read` 权限即可解析真实昵称。
  - `crates/devpulse-hub/src/feishu.rs` 与 `crates/devpulse-hub/src/feishu_bot.rs`：`upsert_member_binding_in_tx` 与 `qr_register_poll` 重绑同一 `open_id` 时保留已有真实 `feishu_name`（换绑不同账号则绝不沿用旧实名），仍坚持绝不以 Hub `display_name` 伪造写入库内 `feishu_name`；新增 `backfill_missing_member_names`，在 Hub 启动/重连就绪（`on_connected` 及 HTTP 回调模式启动）、机器人新入群（`BotAdded`）、收到带发信人实名事件、`oauth_callback` / `handle_bind_code` 绑定时以及 `GET /api/feishu/oauth/binding` 按需查询时（带 60s 冷却与 2s 超时）自动补拉并回填缺失/占位昵称；绑定回复卡片不再输出「飞书暂未返回昵称」。
  - `crates/devpulse-runner/src/feishu/bot.rs`：个人版扫码创建、口令认领、启动连接与新入群同步补拉并保留已有主人真实昵称。
- **2. 桌面端已绑定昵称缺失安全回退（`apps/desktop`）**：
  - `apps/desktop/src/pages/TeamFeishuSection.tsx`：「我的飞书」与 OAuth 成功提示过滤空串与占位名，未拿到飞书实名时回退展示已有团队显示名（再兜底「已绑定」）并保留 `open_id` 尾号，彻底移除「飞书未返回昵称」吓人文案；实名已返回且与团队名不一致/撞名时的告警横幅与错绑识别保持不变。
- **3. 飞书接入进度已完成步骤与已通过检查默认折叠（`apps/desktop`）**：
  - `apps/desktop/src/components/FeishuPipeline.tsx` 与 `apps/desktop/src/styles.css`：接入进度默认折叠已完成步骤（如前 4 步已完成时首屏仅突出显示第 5 步「收发测试」并采用紧凑自适应布局；全部 5 步完成时默认收起），提供「展开已完成（N 步）/ 查看全部 5 步 / 收起已完成」一键切换；检查结果列表与已关联表格同样默认折叠已通过项（全部通过时显示通过摘要），点「展开已通过（N 项）/ 收起已通过」随时查看全部。
- **4. 回归测试与文档同步**：新增 `devpulse-feishu` 群成员扫描兜底单测、`devpulse-hub` 启动/绑定/按需补拉与重绑保留回归单测、`tests/team_feishu.test.tsx` 昵称缺失回退单测及 `tests/feishu_pipeline.test.tsx` 步骤与检查项折叠展开单测；同步更新 `README.md`、`README.en.md`、`docs/feishu-docs.md` 与 `docs/getting-started.md`。

## devpulse：统一 Hub 飞书回复与全仓「绑定口令」文案（v0.2.117）（Hub 同步：需同步升级 Hub，升级顺序不限，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（需同步升级 Hub · 升级顺序不限 · Schema 仍为 v9 · 无需改库迁移）**：本次修改了 `devpulse-hub` 飞书机器人交互卡片与生成口令接口返回文案，团队部署**需同步升级 Hub** 后飞书群/单聊回复卡片才会统一显示「绑定口令」；不涉及数据库 Schema 变更或协议破坏，Hub 与桌面端升级顺序不限（桌面端 `feishuText.ts` 保留旧词兜底映射以兼容未升级 Hub）。
- **1. Hub 飞书机器人与接口文案统一（`devpulse-hub`）**：
  - `crates/devpulse-hub/src/feishu_bot.rs` 中 `/help` 指南、未绑定提示、验证消息前校验、群聊发口令拦截卡、尝试次数过多卡、口令无效/过期卡与提交期失效报错全部由「绑定码」统一改为「绑定口令」，并将旧菜单指引「设置 → 飞书绑定」同步更新为「设置 → 飞书」。
  - `crates/devpulse-hub/src/feishu.rs` 口令生成失败提示同步改为「绑定口令」；新增回归断言覆盖群聊拦截与无效口令卡片，确保不再回退出现「绑定码」或「飞书绑定」。
- **2. 全仓「绑定码 / 认领码」残留清理（`devpulse-runner` / `devpulse-core` / `apps/desktop/src-tauri` / `docs`）**：
  - `crates/devpulse-runner/src/feishu/bot.rs` 个人版飞书机器人未绑定引导、口令校验（未生成/过期/锁定/错误）与发送测试卡报错全部由「认领码」「设置 → 飞书派活」统一改为「绑定口令」「设置 → 飞书」。
  - `apps/desktop/src-tauri/src/hub.rs` 20029 报错兜底与 `crates/devpulse-core/src/migration.rs` 不迁移项清单，以及 `docs/hub-deploy.md`、`docs/feishu-docs.md`、`docs/plan-feishu-intake-routing.md` 同步统一为「绑定口令」。
  - 前端 `apps/desktop/src/feishuText.ts` 的旧词兜底映射与零黑话门禁单测保持不动，确保存量旧版 Hub 与未来回归均受保护。

## devpulse：独立工作区绑定预检、建任务兜底自动降级与分支保护提示（v0.2.116）（Hub 同步：无需升级 Hub，Schema 仍为 v9，纯桌面端与本机引擎升级）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次改动仅涉及本机 SQLite `project_checkouts`（追加纯本机迁移 0018，不进入 `change_log`、不跨设备同步）、`devpulse-runner` 预检降级引擎与桌面端界面，不涉及 `devpulse-hub` 接口或数据结构；旧版 Hub 无需重启或升级，直接升级桌面端即可生效。
- **1. 根因修复与独立工作区四维预检（`devpulse-core` / `devpulse-runner`）**：
  - 此前 `add_project` / `bind_project_path` 未对目录执行独立工作区预检，且 `Engine::prepare_workspace` 在 `git::add_worktree_from` 报错后直接写入 `workspace_failed` 失败回合并中止任务，同时未在 `worktree add` 前执行 `git worktree prune`。
  - 新增 `git::preflight_worktree` 四维预检（Git 与 worktree 支持/空仓/`safe.directory`/`devpulse` 分支冲突、`.git/*.lock` 残留锁文件、`.git` 与执行区目录读写权限、跨平台磁盘可用空间），并在 `add_worktree_from` 前置安全 `git worktree prune`；新增本机迁移 0018 持久化各项目 `default_workspace_mode` 与 `worktree_preflight`。
- **2. 绑定即定默认模式 + 建任务兜底复检与自动降级（`devpulse-runner` / `apps/desktop/src-tauri`）**：
  - 绑定或添加本地目录时立刻执行预检并决定默认工作方式；新增 `recheck_project_worktree` 命令支持修复环境后一键复检恢复独立工作区。
  - 建任务（含桌面端、协作胶囊与飞书派活）执行兜底复检；当预检不通过或运行期 `git worktree add` 失败时，自动清理残留并原子切换会话为 `in_place`（原项目目录）继续执行而非直接失败，同时持久化 `WorkspaceFallbackInfo`、发送 `warn` 通知并在首轮步骤流写入显性 `workspace_fallback` Notice（显式指定不存在 `base_ref` 时仍按原契约阻断报错）。
- **3. 界面明示当前模式与分支保护提示（`apps/desktop`）**：
  - 绑定目录降级时弹出明确告警 Toast（不静默）；新任务页自动按预检同步默认工作方式，展示当前模式、降级原因、分支保护提示、可展开「查看原因」与「重新检测」入口；设置页与团队项目列表标注默认降级状态并支持重检。
  - 任务页顶栏明示当前模式徽章（`隔离工作区` / `直接改原目录 · 已降级` / `直接改原目录`），会话顶部与步骤流持久展示降级原因、当前分支（含受保护分支标注）与分支保护提醒，并向 Agent 动态上下文注入原目录分支保护红线。
- **4. 回归验证**：新增 `devpulse-core`（预检与降级持久化）、`devpulse-runner`（四维预检 + 锁文件自动降级与恢复全链路）、`devpulse-desktop`（绑定预检与重检恢复）与前端 `tests/worktree_preflight_fallback.test.tsx` 回归测试，全量测试与构建通过。

## devpulse：飞书绑定简化 P0（v0.2.115）（Hub 同步：无需升级 Hub，Schema 仍为 v9，纯桌面端升级）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：只改桌面端界面与本机报错文案，不涉及 `devpulse-hub` 接口或数据结构。机器人在飞书里回复的文字由 Hub 发出，本次未改，仍称「绑定码」，与桌面端的「绑定口令」是同一个东西。
- **1. 团队普通成员页面降噪（`apps/desktop`）**：成员只看到「绑定我的飞书」与收发测试；机器人未就绪时只显示等待卡，可一键复制提醒发给管理员，每 5 秒静默刷新并自动解锁。成员页不再出现应用配置、自动检查、发布清单与飞书后台链接。
- **2. 个人版绑定后收起扫码框**：改为展示已绑定机器人卡，更换机器人收为「重新扫码更换」；绑定口令移出高级设置，发送后自动刷新；个人空间顶部新增「我是团队成员，去连接团队」。
- **3. 去掉不必要的必做项**：管理员清单只剩「对团队成员开放并发布版本」，浏览器授权移入高级设置；个人版提示「单聊现已可用」，想拉群时才展开飞书后台步骤。
- **4. 接通后自动检查一次**：机器人首次接通后静默检查并直接显示结果，失败与重连不重复触发。
- **5. 关联表格前先提示加机器人**：个人与团队两个弹窗都补充「添加文档应用」步骤和「复制机器人名」；个人版读文档与聊天使用不同应用时，不给出可能搜不到的名字。同步修正指向已移除入口的旧报错。
- **6. 全量人话文案**：连接阶段、密钥失效、未发布、可用范围、表格未授权等统一改写，原始报错与错误码收进「查看原因」；设置左栏「飞书绑定」更名为「飞书」。新增零黑话与角色隔离门禁测试（`tests/team_feishu.test.tsx`、`tests/feishu_personal.test.tsx`、`tests/feishu_pipeline.test.tsx`）。

## devpulse：修复新任务页示例任务误对老用户显示与卡片排版错乱（v0.2.114）（Hub 同步：无需升级 Hub，Schema 仍为 v9，纯桌面端升级）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次为纯桌面端 UI 与本地显示条件修复，不涉及 `devpulse-hub` 接口或数据库结构变更，旧版 Hub 无需重启或升级，直接升级桌面端即可生效。
- **1. 示例任务显示条件根因修复与永久关闭（`apps/desktop`）**：原逻辑仅判断当前空间是否存在未归档任务（`spaceTasks.some(t => !t.archived_at)`），导致老用户在任务全归档、切换至空团队/个人空间或冷启动首帧加载前误看到「试试示例任务」卡片。现新增 `tasksLoaded` 首帧保护与 `shouldShowSampleTasks` 单源判定，仅对首次使用跳过引导且全库无任何历史任务（跨空间含已归档）的新用户展示；新增「不再显示」永久关闭按钮，点击或产生首条任务后自动固化并持久记住，老用户手动重开向导跳过亦不复现。
- **2. 示例任务卡片等高对齐与双主题设计系统适配（`apps/desktop`）**：将新任务页底部与首次向导第 3 步的示例任务卡片统一重构为「单行标题 + 弹性描述 + 底槽固定标签」三段纵向布局，网格启用 `align-items: stretch`、卡片 `height: 100%`、底槽 `margin-top: auto`，彻底消除标题与长标签同排折行造成的高度不一与标签错位；全面接入 `design-system` 双主题语义令牌，窄屏自动单列，并补齐回归与设计系统门禁测试（`tests/newtask_canvas_layout.test.tsx`、`tests/design_system_gate.test.ts`）。

## devpulse：任务页崩溃、飞书验证卡片不更新、提交列表日期错乱修复（v0.2.113）（Hub 同步：建议升级 Hub，仅团队版飞书验证卡片依赖，升级顺序不限，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（建议升级 Hub · 顺序不限 · Schema 仍为 v9 · 无需改库迁移）**：Hub 侧只改了团队版飞书验证卡片的点击响应。不升 Hub 时，该卡片点击后仍不变化，但验证结果照常记录；其余修复升级桌面端即可生效。
- **1. 打开任务时整页崩溃（`apps/desktop`）**：`TaskPage` 在「详情未加载」的提前返回之后才调用进度清单的 `useMemo`，详情异步到达后 hooks 数量增加，触发 React error #310。凡是打开详情尚未缓存的任务都可能触发，v0.2.111 引入。现将该 hook 移到提前返回之前，并新增加载前后切换的回归测试 `tests/task_page_loading.test.tsx`。
- **2. 飞书验证卡片（`devpulse-runner` / `devpulse-hub`）**：此前在回调响应之前调用接口改卡，响应里又不带新卡片，飞书会还原为原卡片。现随回调响应直接返回「已通过」卡片并移除按钮，重复点击也返回同一张卡片；个人版与团队版同步修复。
- **3. 提交列表排序（`devpulse-runner` / `apps/desktop`）**：列表原按 `git log --topo-order` 输出，并行分支各自成段，日期因此交替出现。现严格按提交时间倒序，同一时刻子提交在前；提交图支持父提交因时钟偏差排在子提交上方的情况，连线不断开、不悬空。任务报告中的提交列表同步改为此顺序。

## devpulse：公开仓示例项目名清理与历史脱敏（v0.2.112）（Hub 同步：无需升级 Hub，Schema 仍为 v9，纯清理版）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次为公开仓测试样例、方案文档示例名规范化与历史脱敏清理版本，不涉及 `devpulse-hub` 接口、数据结构或桌面端运行时行为变更，旧版 Hub 无需重启或升级。
- **1. 测试样例与方案文档脱敏（`devpulse-core` / `devpulse-runner` / `apps/desktop` / `docs`）**：将 10 个测试与源码单测文件及 `docs/plan-injection-optimization.md` 中的具体项目名、团队名与示例路径统一替换为通用示例（`示例项目` / `demo-project` / `示例团队`），同步校验全部 Rust 与前端单元测试通过。
- **2. 公开仓主线历史重写**：使用 `git filter-repo` 重写公开仓 `main` 分支完整提交历史，全仓及全部历史提交关键词复扫零命中；既有 Release 标签产物与客户端自动更新端点保持不变。

## devpulse：任务进度清单 UI 与全引擎计划同步（v0.2.111）（Hub 同步：无需升级 Hub，Schema 仍为 v9，纯桌面端与本机 Runner 升级）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次为纯桌面端 UI 与本机 `devpulse-runner` 计划同步升级，不涉及 `devpulse-hub` 接口或数据库结构变更，旧版 Hub 无需重启或升级，直接升级桌面端即可生效。
- **1. 任务进度清单 UI（`apps/desktop`）**：新增 `TaskChecklist` 组件与 `taskChecklist` 归并模型，当前回合停靠于输入框上方常驻展示 16×16 矢量进度环、细进度轨、`已完成/总计` 等宽计数与折叠态当前步骤预览（全部完成后自动折叠为单行）；历史回合以可折叠清单卡保留在步骤流中，并补齐单元测试 `tests/task_checklist.test.tsx`。
- **2. 全引擎计划实时同步（`devpulse-runner`）**：统一支持 Codex、ACP 与 Claude Code（`TodoWrite` / `TaskCreate` / `TaskUpdate`）计划步骤增量解析、实时推送与回合末快照落库，切换任务或重启后可无损回显历史进度清单。
- **3. 仓库历史清理**：全仓移除历史旧版封存文档与过期标签提及，更新文档与发布流水线配置保持一致。

## devpulse：提交 Tab 只看本人、分支带项目名，Hub 列表 10 倍数据提速与死代码清理（v0.2.110）（Hub 同步：必须同步升级 Hub，先升 Hub 再升桌面端，Schema 仍为 v9，启动时自动补建索引）

- **Hub 同步说明（必升 Hub · 先升 Hub 再升桌面端 · Schema 仍为 v9）**：列表提速与释放残留清理在 Hub 侧，首次启动自动补建索引；只升桌面端时，仅「提交」Tab 的改动生效。
- **1. 「提交」Tab 只统计本人提交（`devpulse-runner` / `apps/desktop`）**：按各仓库实际生效的 Git 提交身份认定，邮箱一致即本人，忽略大小写并遵循 `.mailmap`；没配 `user.email` 时邮箱由主机名拼出、会变，此时同名也算。次数、图表、项目与分支计数同口径；他人提交不再占用单仓 1500 条上限。仓库未设置 Git 身份时明确提示。
- **2. 分支筛选带项目名**：选项与已选状态显示为「项目 / 分支」，不同项目的同名分支（如 `main`）分开筛选与计数。
- **3. Hub 列表提速（`devpulse-hub`）**：胶囊评论、派活与收发人补建索引；此前每行都全表扫描，数据放大 10 倍后「我的动态」单请求超过 7 秒，且会阻塞其他人的请求。
- **4. 释放回池**：群提单指定处理人的姓名与账号不再残留在胶囊元数据里。
- **5. 删除无人调用的代码**：13 个桌面命令（旧 PDS / Grafana 单独配置入口，已由连接器取代；以及 codex 模型与额度、知识库匹配预览等）、相关前端接口与类型、无引用的 Rust 函数与样式。灾备方案 R2 预留的副本与钥匙串代码保留。

## devpulse：审计日志按动作筛选、负责人回写回读核对、去重与被拒审计自动化验证（v0.2.109）（Hub 同步：必须同步升级 Hub，先升 Hub 再升桌面端，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（必升 Hub · 先升 Hub 再升桌面端 · Schema 仍为 v9 · 无需改库迁移）**：回读核对在 Hub 侧；只升桌面端时，仅审计筛选生效，且要求 Hub 不低于 v0.2.108。
- **1. 审计日志筛选（`apps/desktop`）**：弹窗新增动作下拉，按类别分组，由 Hub 筛选，翻页保留条件。无匹配记录、加载失败（可重试）与 Hub 版本过旧分别提示。
- **2. 负责人回写核对（`devpulse-hub`）**：认领与释放写入飞书人员列后，用同一飞书应用回读该记录，open_id 完全一致才报成功。不一致时报错并给出写入与实际账号的尾号，转待处理，不自动重写；此前飞书接口返回成功就直接报 ok。`last_writeback` 新增 `assignee_readback_open_id`。
- **3. 核对账号须用同一飞书应用**：open_id 按应用隔离，同一个人在 DevPulse 应用与 `lark-cli` 中的 open_id 不同。核对回写请看 `assignee_readback_open_id`，不要拿其他应用读到的 open_id 比较。
- **4. 自动化验证**：真实 Hub 进程用例新增群提单 60 秒全文去重、六种卡片被拒动作审计、自助解绑审计、回写与回读不一致。

## devpulse：遗留验收项闭环——卡片权限审计、换人释放、长需求去重、迁移向导与搜索误标（v0.2.108）（Hub 同步：必须同步升级 Hub，先升 Hub 再升桌面端，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（必升 Hub · 先升 Hub 再升桌面端 · Schema 仍为 v9 · 无需改库迁移）**：释放回写、去重与审计都在 Hub 侧；只升桌面端时，仅搜索与迁移向导的修复生效。
- **1. 卡片权限与审计（`devpulse-hub`）**：飞书卡片上被拒的认领、接手、启动分析、释放、确认执行，以及桌面端被拒的认领，现在都写审计（此前只有取消被拒会记）；卡片释放成功记录操作人身份。`GET /api/audit` 支持 `action` 过滤（此前参数被忽略）。桌面端补齐全部审计动作的中文描述，并有测试防止再漏。
- **2. 释放回池**：释放后清掉胶囊里前认领人的负责人与状态，卡片正文不再残留；修复「甲认领并释放、乙随后认领并释放」会把甲当成原负责人写回飞书表的问题。认领前原表已有的负责人仍会恢复。
- **3. 提单去重**：60 秒去重改为比对全文。此前只比前 72 字，开头相同、后文不同的两条需求会被误并并丢掉后一条。
- **4. 迁移向导（C2）**：封存、切换与成员通知只使用实际导入成功的地址；导出后的状态刷新不再清空已完成的探测。
- **5. 全局搜索**：「分支已合并」改与侧栏同一口径，零提交或有未提交改动的分支不再误标。
- **6. 认领写回：昵称缺失不再误报绑错**：飞书不返回成员昵称时，Hub 自拼的「飞书用户(ou_…)」曾被当成真实姓名，写对了账号也提示「实名不一致」。现在单独标记为昵称缺失，胶囊详情说明原表可能显示「飞书个人用户」；历史误标在下次同步时自动清除。人员列显示什么名字由飞书决定；要在表里看到姓名，可把负责人映射到文本列。
- **7. 解绑审计**：本人自助解绑飞书也写入审计（此前只有管理员代解绑会记）。
- **8. 回归验证**：新增真实 Hub 进程用例 `e2e_open_items`（三身份点卡、连续换人释放、云文档独立评论闭环、未绑定提单与迭代分组、昵称缺失认领写回），并收紧 `fault_4` / `fault_7`。

## devpulse：概览用量旁新增本地 Git「提交」Tab 与多分支筛选（v0.2.107）（Hub 同步：无需升级 Hub，纯桌面端与本机 Runner 升级，Schema 仍为 v9）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次为纯桌面端概览页与本机只读 Git 统计功能升级，所有提交记录仅在本机离线读取与展示，不写入数据库、不进入 `change_log` 同步、绝不上传至团队中心；旧版 Hub 无需重启或升级，直接升级桌面端即可生效。
- **1. 概览页「用量」旁新增「提交」Tab（`apps/desktop`）**：
  - **风格统一与共享组件（`overview/shared.tsx` / `Usage.tsx` / `Commits.tsx`）**：在 `OverviewPage` 顶部分段切换栏新增「提交」页签（`实时 | 用量 | 提交 | 额度`），抽取与「用量」共用的筛选菜单、指标卡、图例与堆叠柱图组件，保持深浅双主题层级、描边、焦点环与无硬编码令牌完全一致。
  - **提交次数趋势与多维筛选**：支持按 **今天 / 7 天 / 30 天**、**项目**、**分支**（常规分支与 `devpulse/`/`hermesh/` 等会话分支分组展示）筛选及 **不分组 / 项目** 柱图堆叠与手动刷新；指标卡展示总提交次数、周期环比、涉及项目数、涉及分支数与活跃天数/时段。
  - **commit 标题与多分支标注/筛选**：提交列表按日分组呈现完整 commit 标题、可一键复制的短提交号、所属项目与作者；每条提交标注其所属全部分支（2 个分支并列展示并标注「多分支」，3 个及以上默认展示前 2 个并支持 `+N 分支` 行内展开/收起，点击任意分支或项目标签可直接联动筛选）。
- **2. 本机只读 Git 提交与拓扑多分支归属引擎（`devpulse-runner` / `apps/desktop/src-tauri`）**：
  - 新增 `git::local_commits_since`，每仓库仅调用 2 条离线只读命令（`for-each-ref` + `log --topo-order --branches`），基于拓扑序位图传播高效计算每条提交所属全部本地分支（按当前/主干/常规/会话分支排序，同仓按 SHA 去重，兼容空仓库与游离 HEAD）；
  - 新增 Tauri 命令 `local_git_commits`，按当前空间扫描已绑定本机目录的项目（按真实仓库根路径去重、自动跳过未绑仓库或失效目录），严格只读不联网、不上报团队。
- **3. 回归验证**：
  - 新增 `devpulse-runner::git::tests::local_commits_since_tracks_multi_branch_and_time_window` 回归单测与前端 `apps/desktop/tests/overview_commits.test.tsx`（覆盖 Tab 位置、不触发团队接口、多分支展开/收起、今天/7天/30天与项目/分支筛选及空态）；
  - 全量通过前端 Vitest（含 `design_system_gate`、`filter_chip_style`、`palette_contrast`、`icon_containers`）与 `tsc -b && vite build`、远端构建机 `cargo clippy` / `cargo test` 及 `src-tauri` 编译检查，并完成深浅双主题截图验收。

## devpulse：修复飞书成员实名伪造与串绑隐身（Hub 负责人与飞书表实显不一致），补齐写回列回显、实名自愈与管理员解绑（v0.2.106）（Hub 同步：必须同步升级 Hub，先升 Hub 再升桌面端，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（必升 Hub · 先升 Hub 再升桌面端 · Schema 仍为 v9 · 无需改库迁移）**：本次修复覆盖 `devpulse-feishu`、`devpulse-hub` 飞书成员实名核验/自愈、多维表回写响应核对、管理员解绑接口与桌面端胶囊/通讯录/飞书页告警提示；**团队部署必须先升级 Hub（Docker/GHCR 镜像或 Release 原生静态二进制），再升级桌面端**。数据库 Schema 仍为 v9，无破坏性改库迁移；升级 Hub 后下一次自动/手动同步或认领回写即会自动将历史被占位名/Hub 名覆盖的 `feishu_member_bindings.feishu_name` 自愈为飞书真实账号名并显性提示串绑。
- **1. 根因定位与飞书成员身份绑定防伪造/防串绑修复（`devpulse-hub::feishu` / `feishu_bot`）**：
  - **杜绝以 Hub `display_name` 伪造 `feishu_name`**：修复 `qr_register_poll`、`upsert_member_binding_in_tx`、`oauth_callback`、`handle_bind_code`、`get_binding` 与 `/api/contacts` 在飞书未返回真实昵称或返回占位名「飞书个人用户」时将 Hub `users.display_name` 写入或冒充为 `feishu_name` 的缺陷——此前当他人代扫建应用或错绑另一飞书账号时（例如某团队中 Hub 成员「成员乙」误绑了实名为「成员甲」的 `open_id`），库内 `feishu_name` 被写成「成员乙」，导致桌面与 Hub 误判一致，而飞书多维表人员列按真实 `open_id` 渲染为「成员甲」。
  - **扫码建应用撞名防错绑（`qr_register_poll`）**：扫码建应用返回 `owner_open_id` 后先尝试通过新应用凭据解析扫码人真实飞书名；若实名与当前登录管理员不同且与同团队另一活跃成员同名，自动跳过绑定个人身份并在返回 `auto_bind_skipped_reason` 中提示各自绑定本人飞书。
  - **绑定码确认卡撞名告警与管理员自助解绑**：`handle_bind_code` 在实名与目标成员不同或撞名同团队另一成员时发出橙色提醒卡片；新增管理员接口 `DELETE /api/members/{id}/feishu-binding`（遵循超级管理员/角色层级护栏并写入 `member.feishu_unbind` 审计日志），支持在通讯录直接解绑错绑账号。
- **2. 多维表写回列优先级、回显核对与飞书实名双向自愈（`devpulse-feishu` / `devpulse-hub::feishu_sync`）**：
  - **写回列优先级与元数据留痕**：`BitableSchemaHint::from_fields` 与 `parse_hub_bitable_records_with_assignee_col` 优先锁定研发/主责人员列（存在「开发负责人/研发负责人」时避让「产品负责人/设计负责人」等辅助角色列）；`perform_claim_writeback` 改用 `update_bitable_record_with_response` 解析飞书 PUT 回显记录，在 `last_writeback` 与 `source_meta` 中落盘 `assignee_field`、`assignee_field_type` 与 `feishu_raw_assignee_name`。
  - **飞书真实姓名自动收割与自愈**：新增 `harvest_bitable_raw_feishu_names` 与 `refresh_bound_feishu_names`，在多维表同步拉取（`fetch_binding_source_items`）及认领回写 PUT 回显时自动以飞书原生返回的真实 `name` 自愈 `feishu_member_bindings.feishu_name` 并广播 `contacts.updated`。
  - **实显身份差异与撞名显性标注**：`HubFeishuSourceItem` 新增 `raw_assignee_name` 保留飞书多维表原生渲染人名；`apply_source_items` 与 `record_last_writeback` 在 `open_id` 归属一致但飞书实显姓名 ≠ Hub 成员名时落盘 `feishu_account_mismatch` / `feishu_account_name` / `feishu_account_collision_user`，`CAPSULE_SELECT` 同步返回 `to_feishu_open_id_tail`。
  - **动态机器人名称过滤**：新增 `is_bot_display_name`，结合运行态 `bot_name`、配置 `app_display_name` 与默认名动态过滤机器人 `created_by`，兼容默认名「DevPulse助手」与「团队派活助手」等自定义机器人名，互不硬编码混淆。
- **3. 桌面端胶囊、飞书绑定与通讯录清晰告警与一键解绑（`apps/desktop`）**：
  - **协作胶囊列表与详情（`CapsulesPage.tsx`）**：当胶囊存在 `feishu_account_mismatch` 时展示「疑绑错：飞书实显 … / 飞书实显：…」琥珀色徽标与详情横幅，明确告知命中的多维表列名、绑定 `open_id` 尾号、撞名成员，并说明单纯重推仍会显示该飞书账号名、引导前往「团队 → 飞书」解绑重绑。
  - **我的飞书账号与通讯录（`TeamFeishuSection.tsx` / `TeamPage.tsx`）**：如实展示飞书实名（未返回时显示「飞书未返回昵称」而非冒充 Hub 名）与 `open_id` 尾号；实名不一致或撞名时展示醒目告警横幅与徽标，通讯录为管理员提供「解绑飞书」入口。
- **4. 回归验证**：
  - 新增 `devpulse-feishu::parser`、`devpulse-hub::feishu_sync`（完整复现成员误绑他人飞书实名+ 历史伪造 `feishu_name` 自愈 + 写回回显 + 撞名告警 + 通讯录/绑定接口 + 管理员解绑权限 + `DevPulse助手`/`团队派活助手` 动态识别）及桌面端 `capsule_writeback_retry.test.tsx` / `team_feishu.test.tsx` 回归测试。
  - 远端 CI 流水线 `cargo clippy`、`cargo test`（`devpulse-core` / `devpulse-feishu` / `devpulse-hub` / `devpulse-runner` 全绿，其中 `devpulse-hub` 116/116）、前端 66+ 文件 Vitest 与 `tsc -b && vite build` 全部通过。

## devpulse：修复飞书图标左侧裁切并全面加固全站图标资产与容器（v0.2.105）（Hub 同步：无需升级 Hub，纯桌面端升级，Schema 仍为 v9）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次为纯桌面端前端 SVG 图标资产与样式容器修复，不涉及 `devpulse-hub` 接口或数据库结构变更，旧版 Hub 无需重启或升级，直接升级桌面端即可生效。
- **1. 飞书官方图标左侧裁切根因修复与容器加固**：
  - **SVG 资产修复（`apps/desktop/src/assets/sources/feishu-color.svg`）**：补齐显式 `width="24" height="24"`（此前为全仓唯一缺少尺寸属性的 SVG，易触发 `150×150` 自然尺寸回退）并替换为居中官方三色飞书羽翼矢量（`viewBox="0 0 48 48"`，四周安全留白 ≥ 8.8%），消除左侧平切偏心观感。
  - **容器与属性加固（`SourceBadge.tsx` / `styles.css`）**：`<FeishuLogo>` 为 `<img>` 补齐显式 `width`/`height`；`.feishu-logo` 改用 `inline-flex` 居中并补齐子元素 `min/max` 约束、`object-fit: contain` 与 `object-position: center`。
- **2. 全站 SVG 图标资产与内置线性图标防裁切排查修复**：
  - **内置线性图标（`Icon.tsx`）**：全量 `getBBox()` 扫描 54 个图标，修复侧栏「飞书文档」所用 `link`（左右描边越界裁切）与 `tool`（右侧越界裁切），全部收束至 `16×16` 安全区间内。
  - **Agent 品牌图标（`aider.svg` / `amp-color.svg`）**：将 `aider.svg` 由内嵌 `@font-face` `<text>`（在 CSS `mask-image` 下失效退化为实心方块且上下越界）重构为纯矢量 `24×24` 路径；将 `amp-color.svg` 扩至 `viewBox="-0.5 -0.5 25 25"` 消除左侧 `-0.11` 越界裁切。
- **3. 全站图标/图片容器尺寸、居中与 `object-fit` 全面加固（`styles.css`）**：
  - `.si-r > :first-child`（会话信息面板）与 `.att-p` 由隐式轨道 `grid` 改为 `flex` 居中，根治单色 Agent 遮罩（Aider / Cursor / OpenAI / Grok 等）在 `SessionInfo` 中塌陷为 `0×0` 不可见的隐藏缺陷；
  - `.agent-mark` 与 `.source-mark` 统一改用 `inline-flex` 居中并补齐完整标准 + `-webkit-mask-{position,size,repeat}`；清除 `.sp-ic`、`.ob-choice-top` 中 `.agent-mark` 与 `.route-node .source-mark` 继承的多余 `margin-right`；
  - `.side-brand::before` 补齐 `flex: none` 防窄栏压扁；`.lrow > .icon` 补齐 `height: 22px` 保持正方形；`.att-p img` / `.cap-att-thumb` / `.cap-att-preview img` / `.media-preview` 补齐完整 `object-fit` 与 `object-position: center`。
- **4. 自动化门禁与深浅双主题验收**：
  - 新增 `apps/desktop/tests/icon_containers.test.ts` 静态守护全站 SVG 属性/禁 `@font-face` 与全部关键图标容器规则；
  - 前端 68 个测试文件 / 308 项 Vitest 单测（含 `notifications.test.tsx`、双主题对比度与设计系统门禁）与 `tsc -b && vite build` 零错误通过，并完成 Chrome 与 macOS WKWebView 深浅双主题截图及 DOM 几何断言零缺陷验收。

## devpulse：通知中心与任务通知复刻 Hermesh（v0.2.104）（Hub 同步：无需升级 Hub，纯桌面端与本机 Runner 升级，Schema 仍为 v9）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次为纯桌面端通知中心 / Toast 升级与本机只读 Git 增删行数统计，不涉及 `devpulse-hub` 接口或数据库结构变更，旧版 Hub 无需重启或升级，直接升级桌面端即可生效。
- **1. 桌面端通知中心复刻 Hermesh（`apps/desktop`）**：
  - **统一入口与未读提示**：在侧栏顶部与侧栏折叠后的顶栏新增铃铛入口及未读蓝点（`NotificationCenter.tsx` / `Sidebar.tsx` / `Toolbar.tsx`），点击呼出双主题浮层通知中心（`Esc` 与点外部自动关闭）。
  - **单条通知信息结构**：逐条展示 **Agent 头像**（`AgentMark`，飞书/团队协作事件自动展示对应来源图标）、**状态文案**（`已完成` / `等待审批` / `执行失败` / `分析完成` / `已停止`）、**`+/-` 代码行数**（`+N -M` 等宽语义色，无改动时不显示 `+0 -0` 噪声）、**任务名**、相对时间与未读蓝点；点击条目自动标记已读并直达对应任务。
  - **时间分组展开与筛选**：按「今天 / 昨天 / 近 7 天 / 更早」归组（`notifications.ts`），首组与含未读分组默认展开、旧分组默认折叠，支持点击分组头展开/折叠、一键「展开全部 / 折叠」、单组超 8 条分页展开、「全部 / 未读」筛选与「全部已读」。
  - **应用内 Toast 与失焦系统横幅同步升级**：任务类 Toast 同步呈现 Agent 头像、`已完成`、`+/-` 行数与任务名；失焦系统横幅标题自动附带 `· +N -M` 行数摘要。
- **2. 轻量 `+/-` 代码行数统计与零迁移缓存（`devpulse-core` / `devpulse-runner` / `devpulse-desktop`）**：
  - 新增 `git::parse_shortstat`、`diff_line_totals`、`diff_line_totals_range` 与 `batch_task_diff_totals`，同时覆盖活跃工作区（含未跟踪文件）及已释放工作区但仍保留分支的历史任务；
  - 回合结束时自动计算并缓存至本地 SQLite `meta` 键 `task_diff_totals:<task_id>`，随 `TaskBrief` 直接下发（零库迁移、零启动阻塞）；`EngineEvent::Notify` 增补可选 `engine` / `additions` / `deletions`；新增 Tauri 命令 `task_diff_totals` 在打开通知中心时按需异步回填历史任务行数，并与任务悬停卡共享缓存。
- **3. 回归验证**：
  - 新增 `devpulse-core::store` 行数缓存单测、`devpulse-runner::git` 活跃/已释放工作区批量统计单测与前端 `notifications.test.tsx`（覆盖时间分组、展开折叠、Agent 头像、`已完成`、`+/-` 行数、任务名、未读联动与按需回填）；
  - 远端 CI 流水线 `cargo clippy` 零告警与 `devpulse-core` / `devpulse-runner` `cargo test` 全量通过，本机 `devpulse-desktop` 57/57 通过，前端 67 个测试文件 / 305 项测试（含双主题对比度与设计系统静态门禁）及 `vite build` 零错误。

## devpulse：修复飞书评论历史重复回复清理（94-CMT / 93-CMT）、写入前去重与 `done` 回写租约竞态（v0.2.103）（Hub 同步：必须同步升级 Hub，先升 Hub 再升桌面端，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（必升 Hub · 先升 Hub 再升桌面端 · Schema 仍为 v9 · 无需改库迁移）**：本次修复集中在 `devpulse-feishu` 与 `devpulse-hub` 服务端飞书 Drive 评论同步清理及回写幂等链路；**团队部署必须先升级 Hub（Docker/GHCR 镜像或 Release 原生静态二进制），再升级桌面端**，升级 Hub 后下一次自动或手动同步即可自动清理飞书原评论线程及 Hub 胶囊正文中残留的重复 `[DevPulse]` 回复。数据库 Schema 仍为 v9，无破坏性改库迁移。
- **1. 飞书 Drive 评论历史重复回复自动清理（`94-CMT` / `93-CMT` 回归修复）**：
  - **新增评论回复分页查询与删除接口（`devpulse-feishu::api`）**：补齐 `list_drive_comment_replies`（`GET .../comments/{cid}/replies`）与 `delete_drive_comment_reply`（`DELETE .../comments/{cid}/replies/{rid}`），统一支持 `bitable`/`docx`/`doc`/`sheet`/`file`/`slides` 及 `docx -> doc` 的 `99992402` 兼容回退。
  - **生命周期感知去重与标题防污染（`devpulse-feishu::parser`）**：新增 `classify_devpulse_comment_reply`、`find_duplicate_devpulse_reply_indices`、`dedup_devpulse_comment_replies` 与 `order_comment_reply_indices`；仅作用于 DevPulse 自动回写前缀（`[DevPulse] ...` / `[DevPulse · ...]`），绝不触碰任何人类评论，并完整保留合法的「认领 → 释放 → 再认领」生命周期；同轮重复认领（`94-CMT`）与重复完成说明（`93-CMT`）保留首条（无说明 `done` 与带说明 `done` 共存时保留带说明版）；`parse_hub_comments` 与 `parse_comments` 统一按 `create_time` 稳定排序、去重正文，并优先选取首条非系统回复作为标题，根治 `[DevPulse] ... 已认领处理` 污染标题的问题。
  - **同步期自动清理与无权降级（`devpulse-hub::feishu_sync`）**：`fetch_binding_source_items` 在同步多维表及云文档/表格/Wiki 评论时调用 `cleanup_duplicate_drive_comment_replies`，对存在重复回复的线程自动调用飞书 `DELETE` 接口清理冗余回复并计入 `SyncSummary.cleaned_duplicate_replies`；若飞书侧权限受限（如 `1069303`）仅告警不阻断同步，同时 Hub 胶囊正文仍完成去重收敛并广播 `capsules.updated` 刷新桌面端。
- **2. 写入前幂等防重与 `done` 阶段 Outbox 租约竞态修复（`devpulse-hub`）**：
  - **补齐 `done` 回写 15 秒租约（`main.rs::capsule_status`）**：修复 `status="done"` 仍使用无租约 `enqueue_writeback_in_tx` 导致后台 Outbox 轮询与同步 `maybe_writeback_done` 并发双发重复完成说明（`93-CMT` 根因）的回归，对齐 `enqueue_writeback_in_tx_with_lease(..., 15_000)` 与 `finalize_sync_writeback_failure`。
  - **写入前现存回复查重（`feishu_sync::perform_comment_writeback`）**：回写评论前尽力读取线程现存回复，顺带清理既有冗余重复项，并在目标阶段/文本已存在时直接幂等跳过 `POST`（`done` 阶段仍确保调用 `patch_drive_comment_solved(true)`）；带说明 `done` 升级覆盖旧无说明 `done` 后自动删除旧裸条目。
- **3. 回归验证**：
  - 新增 `devpulse-feishu::api`、`devpulse-feishu::parser`、`devpulse-hub::feishu_sync` 多项端到端与单元回归测试（完整覆盖 `94-CMT` 双认领清理、`93-CMT` 双完成清理与乱序标题自愈、合法释放再认领保留、删评权限受限降级、重复写入防重与 `done` 15 秒租约拦截）。
  - 远端 CI 流水线 `cargo clippy` 与 `cargo test`（`devpulse-feishu` / `devpulse-hub` / `devpulse-runner`）全量零警告通过。

## devpulse：任务列表图标复刻 Hermesh 语义与样式（v0.2.102）（Hub 同步：无需升级 Hub，纯桌面端与本机 Runner 升级，Schema 仍为 v9）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次为纯桌面端任务列表/悬停卡/搜索图标与本机只读 Git 交付态探测升级，不涉及 `devpulse-hub` 接口或数据库结构变更，旧版 Hub 无需重启或升级，直接升级桌面端即可生效。
- **1. 侧栏任务行与折叠组图标严格对齐 Hermesh 语义与优先级**：
  - **单图标优先级**：严格按「等待审批 / 待处理 / 终止中（`7px` 琥珀橙点）> 执行失败（`7px` 红点）> 运行中（品牌蓝三点波浪 `3×3.2px` + 标题扫光）> 刚完成未读（`7px` 品牌蓝点，淡入 `0.2s`）> Git 已合并（`13.5px` 紫色 `merge` 标）> Git 已推送（`13.5px` 绿色 `gitPushed` 标）> 已停止（`7px` 空心灰环）」收敛，每行最多展示 1 个主标；
  - **归档与跨设备细节**：已归档任务行淡化标题并保留 `0.52` 透明度的 Git 已推送/已合并交付标；其他设备执行的任务在次行时间前增加 `13px` `cloud` 云标；折叠分组头按「待处理（橙）> 执行失败（红）> 刚完成未读（蓝）」展示单点，运行计数统一为品牌蓝三点波浪。
- **2. 悬停卡片四态 Git 交付与全局搜索同步升级**：
  - **悬停卡 `TaskHoverCard`**：复刻 Hermesh `GitDeliveryBox` 四态图标与语义色（未提交改动 `gitDirty` 琥珀棕、本地提交待推送 `gitUnpushed` 钢蓝、已提交并推送 `gitPushed` 绿、已合并至主干 `merge` 紫）；未提交与本地未推属于中间态，不在侧栏喧宾夺主；
  - **全局搜索 `SearchPanel`**：任务结果行同步展示已推送/已合并彩色交付标，头像角标补齐失败（红）与已归档（空心环）状态点；
  - **双主题令牌与门禁**：`palette.css` 补齐 `--git-pushed` / `--git-merged` / `--git-unpushed` / `--git-dirty` 双主题令牌并全量纳入 `palette_contrast.test.ts`（WCAG AA ≥ 4.5:1）校验。
- **3. 本机批量只读 Git 交付状态引擎（`devpulse-core` / `devpulse-runner` / `devpulse-desktop`）**：
  - 新增 `LocalTaskGitTarget`、`GitDeliveryState`、`TaskGitMark` 与 Tauri 命令 `task_git_marks`，按仓库聚合仅执行 2~3 条 `for-each-ref` 快速计算全量任务交付态；通过 `base_commit` 防止无提交新分支误标、排除 `InPlace` 主干分支误挂，已推送/已合并分支工作区改脏时自动降级回 `dirty`；提交、推送、合并及窗口回前台自动刷新。

## devpulse：修复飞书群卡取消后胶囊详情刷新不及时与未认领取消态 403（v0.2.101）（Hub 同步：必须同步升级 Hub，先升 Hub 再升桌面端，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（必升 Hub · 先升 Hub 再升桌面端 · Schema 仍为 v9 · 无需改库迁移）**：本次修复涵盖 `devpulse-hub` 详情权限校验、飞书群卡取消持久化事件推送与异步回写广播，以及桌面端 Tauri 轮询降级信号与 `HubCapsuleView` 刷新链路；**团队部署必须先升级 Hub（Docker/GHCR 镜像或 Release 原生静态二进制），再升级桌面端**。数据库 Schema 仍为 v9，无破坏性改库迁移。
- **1. Hub 详情权限与实时事件链路修复（`devpulse-hub`）**：
  - **未认领池胶囊取消后不再 403 卡旧态（`main.rs::load_capsule_opts`）**：放行未认领团队项目胶囊的取消终态（`to_user IS NULL && status == "cancelled" && has_project`）及飞书源已绑定原提单人查看详情，同时严格保留 `can_access_project` 项目成员隔离与已认领双人胶囊私有隔离边界。
  - **群卡取消本人与绑定提单人事件不丢失（`feishu_bot.rs`）**：`sync_capsule_cancelled_in_tx` 接收 `event_actor`，飞书群卡/分析卡取消时以 `"feishu-bot"` 写入持久化 `capsule_status` / `feishu_approval_decision` 事件（不再因 `user_id == actor` 被去重吞掉）并补推已绑定飞书原提单人；`handle_capsule_card_action` / `handle_hub_confirm_action` 广播 `capsules.updated` 时统一携带 `#H-{no}` 短码并兜底 `dispatch_project_id`。
  - **异步多维表回写完成后补发刷新信号（`feishu_sync.rs::record_last_writeback`）**：回写落盘 `feishu_status` 与 `last_writeback` 后主动广播 `capsules.updated`，避免详情页残留过期元信息。
- **2. 桌面端轮询降级与胶囊详情即时收敛（`apps/desktop`）**：
  - **轮询降级补发胶囊信号（`src-tauri/src/hub.rs::HubStreamManager`）**：SSE 降级为 `/api/events` 轮询模式时，每次成功轮询后补发 `capsules.updated` 信号驱动池列表与详情弹窗收敛。
  - **详情弹窗多触发源补刷与并发保护（`CapsulesPage.tsx::HubCapsuleView`）**：补齐 `feishu_approval_decision`、`capsule_status`、`stream_status`（`sse`/`polling`）与窗口 `focus` / `visibilitychange` 触发刷新；非 SSE 态启用 4 秒轻量兜底补刷并在恢复 SSE 后停用；引入请求序号 `reqSeq` 防止慢请求乱序覆写新终态，静默 403/404 友好提示关闭；终态胶囊（`cancelled`/`done`）自动隐藏残留的「进行中 / 处理中 / 分析中」飞书状态标签。
- **3. 回归验证**：
  - 新增 `devpulse-hub` 单元测试（`group_card_cancel_refreshes_pool_and_claimed_capsule_detail_events_and_permissions` 与回写信号断言）及桌面端 Vitest 回归测试（`capsule_cancel_permission.test.tsx`）。
  - 基于 `v0.2.100` 主线全量通过：`devpulse-hub` 113 项单元 + `e2e_lifecycle` 3 项 + `e2e_fault_injection` 7 项、`apps/desktop/src-tauri` `cargo check`、前端 66 文件 / 299 条 Vitest 与 `tsc -b && vite build`。

## devpulse：修复 #H-57 桌面与飞书原表负责人不一致及 Windows 长路径 worktree 根失败（v0.2.100）（Hub 同步：必须同步升级 Hub，先升 Hub 再升桌面端，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（必升 Hub · 先升 Hub 再升桌面端 · Schema 仍为 v9 · 无需改库迁移）**：本次包含 `devpulse-hub`、`devpulse-feishu` 服务端负责人一致性/双向对齐接口、以及 `devpulse-runner` / 桌面端修复；**团队部署必须先升级 Hub（Docker/GHCR 镜像或 Release 原生静态二进制），再升级桌面端**。数据库 Schema 仍为 v9，无破坏性改库迁移；升级 Hub 后下一次自动或手动同步即会在胶囊上自动显露历史偏差，并可在桌面端一键对齐（按飞书同步或回写当前负责人到飞书）。
- **1. `#H-57` 桌面负责人与飞书原表不一致根因修复与双向对齐闭环**：
  - **已认领胶囊负责人偏移显性化与防丢更新（`feishu_sync::apply_source_items`）**：修复胶囊已为 `accepted` 状态后，飞书原表负责人改派给他人（已绑定成员、未绑定外部人或被清空）时，桌面仍静默显示旧认领人且第二次轮询（`prev_notified == new_uid`）跳过正文/元数据刷新的缺陷；现同步记录结构化字段 `assignee_mismatch` / `feishu_assignee_name` / `feishu_assignee_user_id` / `feishu_assignee_open_id`，飞书原表与 Hub 恢复一致时自动清标。
  - **未绑定飞书认领人自愈与实时绑定回写（`feishu_sync` / `feishu` / `feishu_bot`）**：认领人尚未绑定飞书时不再静默丢弃负责人写回，现标记 `assignee_sync_pending=true`、`assignee_skipped="unbound"` 与 `assignee_mismatch=true`；`drain_writeback_outbox_once` 执行 `claim` 时改为实时查询 `feishu_member_bindings.open_id` 与 `users.display_name`；成员通过 OAuth、6 位绑定码或扫码创建应用完成绑定后，自动将名下未写回的进行中认领单重新入队补写飞书原表；`capsule_status("accepted")` 同步对齐 15 秒 Outbox 租约与失败收敛机制。
  - **多维表负责人列类型与多选/单选写回兼容（`devpulse-feishu::parser` / `feishu_sync`）**：`BitableSchemaHint::from_fields` 优先锁定 `type == 11` 人员列，避免「研发模块」等非人员列抢占；`fetch_binding_source_items` 回读与写回统一复用同一列解析逻辑；`perform_claim_writeback` 修复 `type == 4` 多选负责人列须写数组（如 `["成员乙"]`）及 `type == 3` 单选列大小写匹配与自动补选项。
  - **双向一键对齐 API 与桌面端清晰呈现（`devpulse-hub` / `apps/desktop`）**：新增 `POST /api/capsules/{id}/sync-assignee`（支持 `adopt_feishu` 与 `push_hub`）；`CAPSULE_SELECT` 新增 `to_feishu_name`（过滤占位名）供桌面端在成员 Hub 昵称与飞书账号名不一致时明确展示「飞书账号：…」，同时在列表徽标与详情页提供差异横幅及「按飞书同步」/「回写到飞书」一键操作。
- **2. Windows 长路径 worktree 根（`>= 240/260` 字符）全生命周期修复**：
  - **根因**：即使已开启 Git `core.longpaths=true`，当 Windows 系统注册表默认 `LongPathsEnabled=0` 时，Win32 `CreateProcessW(lpCurrentDirectory)` 与 `SetCurrentDirectoryW` 仍会直接拒绝超过 259 字符的工作目录，导致 `git worktree add`（内部子进程 `git reset --hard`）以及后续在 worktree 根执行 git / Agent 进程全部失败。
  - **短路径透明桥接（新增 `devpulse-runner::win_longpath`）**：在 Windows 下当目录长度接近或超过 220 字符时，优先调用 `GetShortPathNameW` 获取 8.3 短路径；卷禁用 8.3 时自动回退为免管理员权限的临时 NTFS 目录联接（`FSCTL_SET_REPARSE_POINT` / `IO_REPARSE_TAG_MOUNT_POINT`），并通过 RAII `ShortDirGuard` 在命令结束后仅安全拆桥不删真实目录。
  - **worktree 创建/恢复/清理/运行全链路接入（`git.rs` / `engine.rs` / `storage.rs` / `agents/*`）**：`add_worktree_from` 与 `reattach_worktree` 通过短路径代理父目录创建/恢复 worktree 后，立即将 `<dir>/.git` 与 `<repo>/.git/worktrees/<name>/gitdir` 反向指针规范写回真实路径；`git::run_raw_with_env`、`toplevel` 与全部 Agent 子进程（`appserver` / `acp` / `stream_cli`）统一使用安全短路径 `cwd`；`build_worktree_dir` 在执行目录偏长时自动压缩叶目录为短 ID；`inspect_worktree` / `remove_worktree` / `diff_stat` / `prepare_workspace` / `storage` 补齐 `prepare_long_fs_path` 与超长路径 `remove_dir_all_long` + `git worktree prune` 兜底清理。
- **3. 回归验证**：
  - 新增 `devpulse-feishu::parser`、`devpulse-hub::feishu_sync`、`devpulse-runner::win_longpath` / `git` 及桌面端 `capsule_writeback_retry.test.tsx` 多项端到端与单元回归测试（覆盖 `#H-57` 差异显露/双向对齐、未绑认领自愈、多选负责人列数组回写、超 260 字符 worktree 根创建/提交/重挂/移除与叶目录压缩）。
  - 远端 CI 流水线 `cargo clippy`、`cargo test`（`devpulse-feishu` / `devpulse-hub` / `devpulse-runner`）、前端 `pnpm test` / `pnpm build` 及 Windows 目标 `cargo xwin check --target x86_64-pc-windows-msvc -p devpulse-runner --lib --tests` 全部通过。

## devpulse：修复 v0.2.97 C8 认领后同步负责人身份与列映射漂移（v0.2.99）（Hub 同步：必须同步升级 Hub，先升 Hub 再升桌面端，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（必升 Hub · 先升 Hub 再升桌面端 · Schema 仍为 v9 · 无需改库迁移）**：本次修复集中在 `devpulse-hub` 与 `devpulse-feishu` 服务端飞书源同步/回写身份映射链路；**团队部署必须先升级 Hub（Docker/GHCR 镜像或 Release 原生静态二进制），再升级桌面端**。数据库 Schema 仍为 v9，无破坏性改库迁移；升级 Hub 后下一次自动或手动同步即可收敛历史胶囊正文与 `source_meta.assignee_name`。
- **1. 根因定位与身份映射修复（C8 认领人/负责人同源收敛）**：
  - **Hub 成员权威姓名优先级修正（`feishu_sync::load_bound_member_display_names` & `parser::extract_bitable_cell_prefer_known`）**：修复 `fetch_binding_source_items` 预加载 `user_names` 时将 `feishu_member_bindings.feishu_name` 排在 `users.display_name` 之前，以及 `extract_bitable_cell` 无条件采信飞书多维表原始昵称 `obj["name"]` 覆盖已绑定成员 `display_name` 的缺陷——当认领人（如 `display_name="成员乙"`）对应的飞书账号在飞书侧昵称为另一名字（如「成员甲」）时，认领回写后再次同步不再把胶囊正文 `- 负责人：…`、`source_meta.assignee_name` 与知识库摘要表漂移改写成飞书侧昵称，全链路统一以 Hub 成员 `display_name` 为准（同步接入 `requirements::fetch_feishu_source_markdown`）。
  - **认领回写与同步结果同源收敛**：`apply_source_items` 命中 `resolved_assignee` 时强制用权威成员 `display_name` 写入 `source_meta.assignee_name`，并补齐 `open` 改派与 `accepted` 交接分支的 `from_user`/`reporter_open_id`/`reporter_name` 自愈（修复历史已污染 `reporter_name` 未回正问题）；`record_last_writeback` 在 `claim` 写回负责人成功后即时刷新 `source_meta.assignee_name` / `assignee_open_ids` / `assignee_unbound=false`；扫码创建应用自动绑定管理员（`qr_register_poll`）同步过滤「飞书个人用户」占位名。
- **2. 多维表负责人列探测、自定义列映射与文本列防 `@` 劫持修复**：
  - **写回与回读列探测对齐**：`BitableSchemaHint::from_fields` 与个人版 `parse_bitable_records` 补齐 `!is_creator_col_name` 过滤，避免表中存在「测试负责人」时认领写回与同步回读错位；`fetch_binding_source_items` 新增透传 `binding.intake_config.field_mapping.assignee` 至 `parse_hub_bitable_records_with_assignee_col`，确保自定义负责人列写回与回读严格同列。
  - **文本型负责人列防正文 `@提及` 劫持与唯一姓名回退**：`parse_hub_bitable_records` 仅在主负责人列既无 `open_id` 也无显式非占位文本时才回退采信正文富文本 `@提及`，防止文本型「负责人」列已写入认领人（如「成员乙」）却被描述中的 `@其他成员` 劫持改派；`resolve_authorized_assignee` 在 `open_ids` 为空时新增项目活跃授权成员唯一精确姓名回退匹配，避免文本负责人被误标未绑定或误清出池。
- **3. 回归验证**：
  - 新增 `devpulse-feishu::parser` 与 `devpulse-hub::feishu_sync` 共 4 项端到端与单元回归测试（覆盖飞书昵称与 Hub 姓名不同时认领后同步、文本负责人列防 `@` 劫持、「测试负责人/开发负责人」与自定义负责人列对齐）；`devpulse-feishu`、`devpulse-hub`、`devpulse-runner` 全量 `cargo clippy` 与 `cargo test` 均已通过。

## devpulse：Windows Git 长路径（core.longpaths）默认开启、Agent 子进程注入与首装/自检一键引导（Hub 同步：无需升级 Hub，Schema 仍为 v9，仅升级桌面端即可）

- **Hub 同步说明（无需升级 Hub · Schema 仍为 v9 · 无数据库迁移）**：本次仅改动本机 `devpulse-runner` 与桌面端（`apps/desktop`），不涉及 `devpulse-hub` 协议或数据库结构变化，团队部署无需升级 Hub，客户端升级至 `v0.2.98` 即可生效。
- **1. Windows Git `core.longpaths` 默认开启与尊重用户显式配置**：
  - `devpulse-runner::git` 新增 `ensure_default_longpaths_with` / `ensure_windows_git_longpaths` / `enable_global_longpaths`：Windows 启动时与 `git::probe()` 探测本机 Git 可用后，依次检查 `--global` 与 `--system` 的 `core.longpaths`；未配置时自动执行 `git config --global core.longpaths true` 并回读验证（标记 `auto_enabled`），系统或全局已开启时保持不改动，用户显式在全局设为 `false` 时尊重原设置不静默覆盖，`.gitconfig` 只读/受限时安全降级返回 `unset` 并在 UI 提示。
  - `git::run_raw_with_env` 放宽 Windows 扩展路径前缀（`\\?\` / `//?/`）参数剥离至全部 Git 子命令；`add_worktree_from` 与 `reattach_worktree` 创建工作区父目录改走 `prepare_long_fs_path`；`sync::prepare_clone` 本地仓库配置默认写入 `core.longpaths=true`，`probe_public` 与 `git_commit_tree` 补齐 Windows `-c core.longpaths=true` 与 `clean_path`。
- **2. 全部 Agent 子进程默认继承 Windows `core.longpaths=true`**：
  - `devpulse-runner::env` 新增 `git_longpaths_env_overrides` / `apply_windows_git_longpaths_env_{std,tokio}` 并接入 `apply_agent_proxy_env_*` 与 `acp::spawn_raw`：在 Windows 下以 `GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_n` / `GIT_CONFIG_VALUE_n` 追加注入 `core.longpaths=true`（完整保留用户已有 `GIT_CONFIG_COUNT` 条目，已声明时不重复覆盖），确保 Codex / Claude / Gemini / Grok / ACP 等 Agent 子进程内部直接调用 `git` 时同样不受 260 字符限制。
- **3. 首装引导、环境自检中心与脱敏诊断补齐**：
  - 桌面端新增 Tauri 命令 `git_enable_longpaths`；`GitProbe` 与 `DiagnosticConfigCheck` 增加 `longpaths_enabled` / `longpaths_state` 字段并体现在脱敏诊断 Markdown 中。
  - 首装漏斗（`PilotChecklist` / `OnboardingWizard`）、人话报错引擎（`humanizePilotError` 识别 `Filename too long` / `core.longpaths`）与「环境自检中心 → 5. 目录权限与 Git 环境」在 Windows 检测到 `core.longpaths` 未开启时展示清晰中文原因、可复制终端命令与 **「一键开启 core.longpaths」** 按钮，自动开启后直通就绪并显示状态；同步更新 [首装引导](getting-started.md)。

## devpulse：按 v0.2.96 审查与多机复测未闭环整批修复（C7 待认领池收敛、C8 身份自愈、CI Full-Chain E2E 绿灯与多 Agent 连通/探活/流式修复）（Hub 同步：必须同步升级 Hub，先升 Hub 再升桌面端，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（必升 Hub · 先升 Hub 再升桌面端 · Schema 仍为 v9 · 无需改库迁移）**：本次包含 `devpulse-hub` 与 `devpulse-feishu` 服务端核心修复（`claim_capsule` 同步先行回写持租约防与后台 Outbox worker 并发双发并确定性收敛权限错误、**Opus C7 全面拦截并同步自动清出存量误入待认领池的「修复中/待验收/未绑定外部负责人」Bug（`#H-39`/`#H-40`/`#H-28~#H-34`）**、**Opus C8 彻底自愈存量胶囊 `from_user`/`reporter_name`/`reporter_unbound` 身份分裂（`#H-25`/`#H-41~#H-46`）与 `CAPSULE_SELECT` 即时按 `open_id` 查表映射真实姓名**、`feishu_member_bindings` 历史占位名 `飞书个人用户` 自动回退成员真实 `display_name`、多维表轮询过滤机器人 `created_by`（如 `DevPulse助手`）且 `build_source_meta` 持久保留原群提单人）；**团队部署必须先升级 Hub（Docker/GHCR 镜像或 Release 原生静态二进制），再升级桌面端**。数据库 Schema 仍为 v9，无破坏性改库迁移。
- **1. CI Full-Chain E2E 红灯、Opus C7 与 Opus C8 根因修复**：
  - **Outbox 并发租约与 `fault_3` 收敛确定性（CI Full-Chain E2E 门禁）**：`claim_capsule` 入队 Outbox 时先持 15s 租约防止与后台 `spawn_writeback_worker` 并发双发 PUT，同步失败后由 `finalize_sync_writeback_failure` 统一收敛退避或永久权限错误（`blocked_at`），对齐 I5 策略并在权限恢复后通过 `POST /api/capsules/:id/writeback/retry` 立即补写收敛；消除 `fault_3_permission_revocation_feishu_and_hub` 在 CI 中的竞态超时。
  - **Opus C7 待认领池规则收严与存量自动清理（`#H-39` / `#H-40` / `#H-28~#H-34`）**：`apply_source_items` 全面拦截「修复中 / 开发中 / 进行中 / 待验收 / 测试中 / 已提测」以及「飞书原表已指派未绑定/外部成员」的条目进入待认领池（群聊定向 `@机器人 @同事` 提单仍走定向卡保留）；同时对历史已误入 `pool` 且无人认领的存量记录在同步时自动收敛移出待认领池。
  - **Opus C8 身份映射与历史胶囊自愈（`#H-25` / `#H-41~#H-46` / `FP-05`）**：`apply_source_items` 更新既有胶囊时同步自愈 `from_user`、`reporter_open_id`、`reporter_name` 并保证 `source_meta.reporter_unbound` 与 `from_user == 'feishu-sync'` 严格一致；`CAPSULE_SELECT` 对历史 `feishu-sync` 胶囊直接按 `reporter_open_id` 关联 `feishu_member_bindings` 返回真实姓名；`devpulse-feishu::parser` 与 `devpulse-hub` 全链路过滤 `飞书个人用户` 占位名与机器人 `created_by`（如 `DevPulse助手`），杜绝群提单发送方被覆盖。
- **2. 多 Agent 探活、流式输出与真实模型连通实测修复**：
  - **全部 ACP 与 Grok 驱动接入真实 `live_turn` 模型连通实测（`FP-96-01`）**：`kb_qa::connectivity_ping` 为 `DriverKind::GrokStream` 与全部 `DriverKind::Acp`（Antigravity / CodeBuddy / DeepSeek / Cursor / Copilot / 自定义 ACP 等）新增只读单轮真实模型回合实测，完整遵守 5 秒初测超时与「延长至 60 秒复测」预算；仅真正不支持无头回合的驱动回退 `rpc_handshake` 并在前端如实标为「仅通过本地协议握手（未发云端模型请求）」。
  - **Grok CLI 探活与 `1.0.41` `--single <PROMPT>` 兼容**：`agents::probe_agent_inner` 先检查 `grok --help` 的 `Commands` 列表，仅当该版本声明 `whoami` 或 `about` 子命令时才调用对应命令（支持脱敏解析 `grok about`），对不含该子命令的 Windows `grok 1.0.106` 直接验证可执行与版本即就绪，杜绝 8s 误报「需检查」；`stream_cli::build_cli_args` 对常规长度提示词直接传递 `-p <PROMPT>`（超 12KB 回退 stdin），同时兼容旧版 `grok 1.0.41`（强制要求 `--single <PROMPT>`）与新版 `1.0.106 / 2.0.15`。
  - **Cursor Agent 二进制厂商校验防误扫 Grok**：`is_binary_compatible_with_agent` 在 `locate_binary`、`scan_all` 与 `discovery_cache`（含历史缓存水合）中拦截 `.grok/` 路径与 `grok` 版本特征，避免泛化名 `"agent"` 在 Windows 上将 `.grok\bin\agent.exe` 误报为 `Cursor Agent vgrok 1.0.106`。
  - **`GrokStream` 流式分片错行与重复输出修复**：`stream_cli::process_json_event` 识别 Grok `--include-partial-messages` 带 `timestamp_ms` 的增量 `assistant` 帧按 `StreamCliEvent::Delta` 推送、仅最终完整帧落盘 `AgentText`，消除按片换行拆碎（`-` 变列表圆点）与末尾重复拼接，同时补齐 `thinking` 增量与 `cacheReadTokens`/`cacheWriteTokens` 用量解析。
- **3. 桌面端诊断、环境自检、审批看门狗与窗口 ACL 修复**：
  - **诊断团队飞书状态解析修复（`FP-96-06`）**：`diagnostics::parse_hub_feishu_status` 对齐真实 `/api/feishu/bot/status` 返回结构（顶层 `ws_enabled`、`capabilities.mode`、`brand`），修复恒报 `configured=false, enabled=false` 的矛盾输出，并对未配置/未启用空间拦截假「已连接」。
  - **环境自检与诊断消除跨 Agent 模型残留**：新增 `resolve_agent_default_model_effort`，`env_self_check` 与 `collect_snapshot_internal` 仅在默认 Agent 为 `codex` 时回退全局 `settings.model`/`effort`，切换为 Antigravity / Grok 等引擎后不再残留串用 `gpt-6.3-astra · low`；`EnvCheckPage` 切换默认 Agent 时自动清空旧连通回执。
  - **审批等待期不再误弹无进展告警**：`TaskPage` 的 `LiveStatusCard` 传入 `waitingInput`（`turn.status === "waiting_input"` 或存在待处理审批），审批等待期间暂停无响应计时并显示「等待你的审批确认…」。
  - **窗口拖拽 Tauri ACL 权限补齐**：`apps/desktop/src-tauri/capabilities/default.json` 补加 `core:window:allow-start-dragging`，消除 `[ERROR] Command plugin:window|start_dragging not allowed by ACL` 运行期报错。

## devpulse：合并 Carbon 与 Opus 双审查清单整批修复（评论链路复核、本地私改合入、释放恢复原表、飞书转任务/回合完成自动联动与长路径生产兼容）（Hub 同步：必须同步升级 Hub，先升 Hub 再升桌面端，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（必升 Hub · 先升 Hub 再升桌面端 · Schema 仍为 v9 · 无需改库迁移）**：本次包含 `devpulse-hub` 服务端多项行为修复与新增接口（已取消胶囊刷新飞书源详情、释放回池保留并恢复认领前原表负责人与状态、无负责人进行中/待验收条目不误入待认领池、评论/记录提报人按 `open_id` 映射已绑定团队成员并过滤占位名、新增 `POST /api/capsules/claim-by-source` 供桌面端飞书转任务联动认领与回写，以及 Windows 长路径 SQLite 打开兼容）；**团队部署必须先升级 Hub（Docker/GHCR 镜像或 Release 原生静态二进制），再升级桌面端**。数据库 Schema 仍为 v9，无破坏性迁移。
- **1. 飞书与 Hub 协同核心缺陷修复**：
  - **已取消胶囊同屏状态分裂（`#H-17` / `#H-19` / `#H-23`）**：`feishu_sync::apply_source_items` 在 `cur_status == "cancelled"` 时仍同步刷新源记录 `title` / `body` / `source_url` / `source_meta_json`（严守永不复活、不改 `status`、不改归属且二次轮询幂等），消除徽标「已取消」而源详情永久卡在「开发中 / 待讨论」的分裂。
  - **释放回池保护飞书原表存量负责人（`#H-10`）**：`enqueue_writeback_in_tx` 认领前自动在 `source_meta_json.pre_claim_snapshot` 记录原表外部负责人与状态；释放回池（`release`）时若认领前原表已有外部存量负责人，自动恢复原负责人与原状态而非清空重置为待处理。
  - **无负责人进行中/待验收单不误入待认领池（`#H-39` / `#H-40`）**：`devpulse-feishu::parser` 新增 `is_non_pool_active_feishu_status`，对无负责人且本地尚未建过胶囊的「修复中 / 开发中 / 进行中 / 处理中 / 联调中 / 测试中 / 待验收 / 待验证 / 待测试 / 已提测」记录不再自动灌入待认领池。
  - **身份显示与提报人映射纠偏（`#H-21` 等）**：`HubFeishuSourceItem` 补齐 `reporter_open_id`，同步新建/更新胶囊时按 `feishu_member_bindings` 映射已绑定团队成员并准确设置 `from_user` / `reporter_name` / `reporter_unbound`，并统一过滤 `飞书个人用户` 等占位名不覆盖真实昵称或回写原表。
  - **飞书文档转本机任务联动团队胶囊（A3 / C6）**：Hub 新增 `POST /api/capsules/claim-by-source`，桌面端 `FeishuPage` → `NewTaskPage` 转任务时自动认领同项目对应团队胶囊并触发飞书原表回写，已被他人认领时返回 `409` 拦截防重复认领。
  - **多维表 `@` 评论同步复核**：基于 `v0.2.94` 恢复的 `file_type=bitable` Drive 评论同步与 `99992402` 降级回写链路补全端到端回归与提报人身份绑定校验。
- **2. 8 项本地私改与工程稳定性补齐**：
  - **换服务器迁移向导改址拦截（C2）**：`HubMigrationWizard` 修改目标 URL 立即清空 `targetProbe` / `targetProbeErr` / `setupToken`，未探测确认目标为空白中心时严格禁用冻结导出与导入按钮。
  - **AI 连通自检 60 秒延长复测（C3）**：`kb_qa::connectivity_ping` 超时上限由 15 秒放宽至 60 秒，前端 `EnvCheckPage` 超时后提供一键「延长至 60 秒复测」并实时展示当前预算与回执。
  - **Windows Git 扩展路径与中文路径兼容（C4）**：修复 `storage::strip_verbatim_prefix` 对中文路径 UTF-8 切片边界 panic；`git::run_raw_with_env` 在 Windows 自动传 `-c core.longpaths=true` 并对 `cwd` 与路径类子命令参数剥离 `\\?\` / `//?/` 前缀；单测统一 `core.autocrlf=false`。
  - **SQLite 与本地加密副本长路径生产兼容（A4）**：`devpulse-core::store` 新增 `prepare_long_fs_path` / `open_sqlite_connection` / `open_sqlite_with_flags` 并在 `Store::open`、`LocalReplicaStore::open`、`Hub::open`、`ReadPool::open_one`、`kb.rs` 统一接入；`gameday_tests` 与 `recovery` 在 `srv_a.abort()` 后补 `await` 消除 Windows 删库文件锁 `os error 32`。
  - **设置页专家模式不跳页（C5）与团队飞书源提示区分**：修复 `SettingsPage` 开关「多设备同步（实验性）」触发跳页；`FeishuPage` 对已由 Hub 同步的团队项目展示团队同步提示条，不再误弹个人 OAuth 配置警告黄条。
  - **CI 全链路模拟脚本参数与并发单测稳定**：修复 `scripts/run-e2e-sim.sh` 透传 `-- --nocapture` 给测试二进制并对齐 `.github/workflows/ci.yml`；提升 `task_groups.test.tsx` 并发超时阈值。
- **3. 关联胶囊任务完成自动摘要回写闭环（FP-04）**：
  - 本机 `TaskSource` 新增可选字段 `capsule_id` / `capsule_no` / `space_id`（纯本机不入同步快照）；从协作胶囊或团队飞书条目创建任务时自动绑定胶囊上下文；
  - 新增 `capsuleAutoSync.ts`：回合成功完成后按 `turn_id` 幂等提取最新 Agent 摘要自动回写 Hub（执行回合推进 `done` 并触发飞书多维表/评论/群卡片回写；只读分析回合仅追加分析评论不提前关单），任务页顶部展示回写状态并支持离线失败一键重试。

## devpulse：整体审计整批修复（阻断 4 项 + 重要 17 项）（Hub 同步：必须同步升级 Hub，先升 Hub 再升桌面端，Schema 仍为 v9）

依据 2026-12-26 整体审计逐项修复，编号与审计报告一致。

- **Hub 同步说明（必升 Hub）**：
  - 升级顺序：先升级 Hub，再升级桌面端。Schema 仍为 v9，新增的表和列在启动时自动补齐，无需手动改库。
  - 旧版桌面端可以继续连接新版 Hub，但停止任务时飞书侧可能显示「已中断」，护栏暂停也仍按旧方式上报；请尽快升级桌面端。
  - 原生部署请重新下载 `deploy/hub/native/devpulse-hub-update.sh`，旧脚本不会在回滚时恢复数据库。
  - **权限变化**：共享知识库的写入与同步现在要求是项目成员；一次清理超过 10 篇须由项目维护者执行。
- **阻断项**：
  - **B1**：护栏暂停、异常中断不再把胶囊、飞书卡片和多维表标为「已取消」，显示为等待确认，用户继续后结果照常回写。
  - **B2**：派活结果先写入本机再发送，断网、Hub 重启或本机重启后自动补发；执行设备定期报到，15 分钟没有报到标记为「设备失联」；领取响应丢失可重新领取。
  - **B3**：编译、测试等长命令执行中没有输出不再被当作卡死，改用独立时限；中止 ACP 任务时确实结束进程。
  - **B4**：单实例与数据目录独占锁和主线已有实现合并为一套；锁等待延长到 8 秒，网络盘不支持文件锁时放行，被占用或无法写入时用系统对话框说明。
- **回合结算与启动**：
  - **I1**：回合终态只结算一次，迟到的结果不再覆盖失败原因。
  - **I2**：Codex 退出或回收时不再清掉其他 Agent 的审批，也不影响正在启动的任务。
  - **I3**：工作区准备失败会留下回合和原因，重试时重新准备并沿用原来选定的基准分支。
  - **I4**：启动失败用系统对话框说明；升级本机数据库前自动备份，保留最近两份。
- **飞书与协作**：
  - **I5**：多维表回写遇到临时错误持续重试，永久错误标为待处理，可在胶囊里手动重试。
  - **I6**：飞书审批在 Agent 生效后才确认；派活入库后才回复「已受理」。
  - **I7**：胶囊退回、重新打开时，同步更新飞书卡片、多维表和在途派活。
  - **I8**：成员注销、停用或移出项目时，交接名下未完成的胶囊与派活，操作前显示影响数量。
- **升级、备份与恢复**：
  - **I9**：Hub 更新失败回滚旧版时，自动恢复升级前的数据库。
  - **I10**：有任务运行时更新先询问（等任务结束或立即更新）；安装失败后恢复已停下的服务。
  - **I11**：服务器丢失后，可在空白 Hub 上用备份和恢复文件重建团队中心，见 [hub-deploy.md](hub-deploy.md)。
  - **I12**：团队备份每天自动更新（内容有变化才生成），保留 14 份；飞书凭据改过后可重新封存。
  - **I13**：共享知识库写入限项目成员，大批清理限维护者，并写入审计记录。
  - **I14**：换服务器迁移包预计超过 512 MiB 时，在冻结旧中心之前就拦下并说明。**打包和上传仍是整包进行，尚未改为流式。**
- **本机数据与排障**：
  - **I15**：遗留工作区只要无法确认没有未提交改动，一律保留。
  - **I16**：迁移数据目录期间的新写入不再丢失。
  - **I17**：任务、会话、回合与派活的状态变化写入本机滚动日志，保留 ACP Agent 错误输出的最后一段；日志先脱敏，不含提示词和对话内容，随诊断包导出。
- **尚未真机验证**：三种 Agent 的长时间编译、Windows / macOS 双击启动、更新等待与失败恢复、真实服务器整机恢复。以上目前由自动化测试覆盖。

## devpulse：恢复多维表 Drive `@` 评论同步与回写链路（修复 v0.2.93 误跳过致 `#H-21` 未复现）（Hub 同步：必须同步升级 Hub，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（必升 Hub · Schema 仍为 v9 · 无需停服改库）**：本次修复直接位于 `devpulse-feishu` 与 `devpulse-hub` 飞书同步/回写服务端链路（恢复多维表与 Wiki 内嵌多维表发起 `file_type=bitable` 的 Drive 评论查询、`@` 评论生成定向/待认领池胶囊与评论双向回写，并保留服务端实报 `99992402` 时的无感降级）；**团队部署请同步升级 Hub**（Docker/GHCR 镜像或 Release 原生静态二进制；数据库 Schema 仍为 v9，无破坏性迁移，升级桌面端同步获得一致的 `devpulse-feishu` 评论解析与诊断指引）。
- **根因定位**：`v0.2.93`（`1fdfc4c`）治理飞书评论 `99992402` 时过度收敛，一方面在 `normalize_drive_comment_file_type` 中将 `"bitable"` 直接拦截为 `None`，另一方面删除了 `devpulse-hub::feishu_sync` 在 `FeishuDocType::Bitable` 分支中调用 `list_drive_comments(&token, "bitable")` 的查询代码，导致多维表（及 Wiki 内嵌多维表）中的 `@` 评论被前置跳过，无法像 `#H-21` 链路那样生成 `feishu_mention` 胶囊与触发评论回写。
- **修复与回归覆盖**：
  - `devpulse-feishu::api`：`normalize_drive_comment_file_type` 放行 `"bitable"` / `"base"` → `Some("bitable")`（仍严格拦截未解析 `"wiki"`）；`list_drive_comments` 对多维表真实发起 `GET /open-apis/drive/v1/files/{token}/comments?file_type=bitable` 查询，仅当飞书服务端实际返回 `99992402` 时优雅降级为空列表而不阻断同步；`reply_drive_comment` / `create_drive_global_comment` / `patch_drive_comment_solved` 同步恢复对 `bitable` 评论来源胶囊的回写与已解决标记。
  - `devpulse-feishu::parser`：`collect_comment_open_ids` 对齐 `parse_hub_comments` / `parse_comments` 补齐 `person.open_id`、`person.id`、`mention_user.user_id`、`mention.user_id` 多种 `@` 元素人名预解析；`parse_hub_comments` 为多维表评论准确落盘 `file_type = "bitable"`。
  - `devpulse-hub::feishu_sync`：`fetch_binding_source_items` 在 `FeishuDocType::Bitable`（含 Wiki 解析出的底层多维表）同步完全部子表记录后，恢复调用 `list_drive_comments(&token, "bitable")` 解析 `@` 评论生成定向/待认领池胶囊并写入 `source_meta_json.file_type = "bitable"`，评论接口异常记录日志但不阻断子表记录同步。
  - 回归测试：补齐 `devpulse-feishu`（API 查询/实报 `99992402` 降级/降级回写 + Parser 多维表评论解析）与 `devpulse-hub`（`#H-21` 链路端到端回归：直绑多维表 + Wiki 内嵌多维表 `@` 评论生成定向/池胶囊、与 Bug 子表共存、回写降级全文评论 + `PATCH` 已解决、源评论已解决收敛，以及服务端实报 `99992402` 优雅降级）。

## devpulse：修复 Bug 子表记录未入待认领池与飞书原生评论接口 99992402 故障（Hub 同步：必须同步升级 Hub，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（必升 Hub · Schema 仍为 v9 · 无需停服改库）**：本次修复涉及 `devpulse-hub` 飞书多维表多子表同步、Bug 子表负责人列识别、云文档原生评论 `file_type` 规范化与 `99992402` 官方全文评论降级回写及完成时自动标记已解决；**团队部署请同步升级 Hub**（Docker/GHCR 镜像或 Release 原生静态二进制；数据库 Schema 仍为 v9，无破坏性迁移，升级桌面端同步获得个人模式 Bitable 评论 99992402 静默收敛与 `field_violations` 报错明细展示）。
- **1. Bug 子表记录未进待认领池修复（双根因闭环）**：
  - **多维表多子表全量同步**：修复 Hub `fetch_binding_source_items` 在粘贴带 `?table=...` 的常见飞书多维表链接时只同步单一主子表、遗漏同一多维表内 Bug 子表的问题；现对齐个人版逻辑自动枚举 Base 下全部子表（自动避让同项目已单独绑定的其他子表，列举失败时回退原 `table_id`），并按子表名（如 `Bug列表` / `缺陷清单`）自动归类胶囊 `category = "bug"`，同时隔离跨子表回写的字段映射配置。
  - **Bug 子表「测试人 / 测试负责人」不抢占待认领池**：修复 `devpulse-feishu::parser` 将 `"测试人"` 归入 `is_assignee_col_name` 且主负责人列为空时继续扫描其他人员列导致未指派 Bug 被误派给已绑定 QA 而跳过待认领池的问题；现将测试人/测试人员/测试负责人/发现人/提报人/验收人统一归入非研发指派列，表内存在明确主负责人列时严格以主负责人列为准。
- **2. 飞书原生评论接口 `99992402` 修复与可操作指引**：
  - **拦截非法 `file_type`**：飞书官方 Drive 评论 API（`/open-apis/drive/v1/files/:token/comments`）仅支持 `doc`/`docx`/`sheet`/`file`/`slides`，不支持 `bitable` 与未解析的 `wiki`；新增 `normalize_drive_comment_file_type`，对多维表直接跳过 Drive 评论接口（个人版亦不再因 `bitable` 返回 `99992402` 报同步警告），对旧版 `/docs/`（`doccn...`）自动切换 `file_type=doc`（并在 `docx` 返回 `99992402` 时自动以 `doc` 重试一次），对 Wiki 节点落盘解析后的真实 `file_type` 至 `source_meta_json`。
  - **原生回复端点 `99992402` / `404` / `405` 自动降级官方全文评论**：飞书 Drive v1 官方未开放 `POST .../comments/:id/replies`，`reply_drive_comment` 在该端点返回 `99992402`/`404`/`405` 时自动降级调用官方 `POST /open-apis/drive/v1/files/:token/comments`（标准 `reply_list.replies[].content.elements` 结构），并在 `done` 阶段追加调用 `PATCH .../comments/:id`（`{"is_solved": true}`）标记原评论已解决，同时在 `last_writeback.mode` 落盘实际命中模式（`thread_reply` / `global_comment_fallback`）。
  - **错误明细透传与排查文档**：`call_json` 与 `parse_feishu_json` 完整透传飞书响应中的 `error.field_violations`、`error.permission_violations` 与 `error.log_id`，`classify_feishu_doc_error` 与 [feishu-docs.md](feishu-docs.md#45-飞书原生评论接口与-99992402field-validation-failed排查指引) 补齐评论权限清单、应用版本发布与文档协作者授权指引。

## devpulse：合入全链路模拟脚手架与 6 项缺陷修复并新增桌面端双层单实例保护（Hub 同步：必须同步升级 Hub，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（必升 Hub · Schema 仍为 v9 · 无需停服改库）**：本次包含 Hub 服务端确认执行旧卡片令牌清理、群定向提单前导 `@` 提及解析、断网/重启 Outbox 回写成功后飞书群卡片自愈与 `feishu_status` 同步刷新，以及沙箱飞书 Open API 基址与 Outbox 节奏环境变量覆写（未设置时严格沿用官方默认域名与退避策略）；**团队部署请同步升级 Hub**（Docker/GHCR 镜像或 Release 原生静态二进制；数据库 Schema 仍为 v9，无破坏性迁移，升级桌面端后同步获得双层单实例防双开保护与前端列表/展示修复）。
- **1. 桌面端双层单实例保护（防双开并发访问本地数据库）**：
  - **进程级唤醒与拦截**：在 `apps/desktop/src-tauri` 首位注册 `tauri-plugin-single-instance`（未显式设置 `DEVPULSE_DATA_DIR` 隔离目录时默认启用）；重复启动桌面端时自动唤醒并置顶已有主窗口（含最小化到系统托盘场景，静默 `--minimized` 参数不误弹窗口）并立即退出新进程，不进入初始化、不触碰 `devpulse.db`；`--git-hook` 钩子调用在 `main.rs` 前置返回不受影响。
  - **数据目录级独占文件锁**：新增 `instance_lock::DataDirLock`（`<data_dir>/.devpulse.instance.lock`，基于 Rust 标准库 `File::try_lock` 调用 Unix `flock` / Windows `LockFileEx`），在 `Store::open` 与 `converge_after_restart` 之前严格拦截任何指向同一数据目录的并发实例（如不同安装包/开发版撞库），弹可读中文提示后安全退出；内置 8 秒重启交接重试窗口并在应用内静默更新重启前主动释放锁，数据目录迁移时同步对目标目录加锁并先释放旧锁句柄再清理旧目录；异常崩溃由内核自动回收锁，绝不遗留死锁。
- **2. 合入 6 项全链路缺陷修复（基于最新 `main` 核对冲突去重并补齐遗漏点）**：
  - 修复确认执行漏消旧卡片令牌：`feishu_bot.rs` 的 `report_result` 与 `handle_hub_confirm_action` 推进卡片阶段时统一消费该胶囊全部未消费旧令牌，杜绝旧按钮重放；
  - 修复群定向提单前导 `@` 提及解析：`feishu_sync.rs` 新增 `strip_leading_at_mentions` 剥离前导 `@人名` 后再解析 `#project` / `/project` 与正文；
  - 修复断网/重启后 Outbox 补写卡片滞后：`drain_writeback_outbox_once` 补写成功后主动调用 `sync_capsule_card_now` 原位自愈飞书群卡片；
  - 修复过期飞书状态标签：`record_last_writeback` 回写成功时同步更新 `source_meta_json.feishu_status`；桌面端 `CapsulesPage.tsx` 列表卡片与详情弹窗统一通过 `shouldShowFeishuStatusPill`（结合 `capsuleDisplayStatus` 含 `stopping` 态）隐藏过期初始态及与当前胶囊态重复的标签；
  - 修复 `FeishuPage.tsx` 绑定与条目列表空/非数组防御保护；
  - 修复 `TeamBackup.tsx` 最近快照时间与字节数间距规范化（` · ` 分隔）。
- **3. 合入全链路模拟测试脚手架、10 大领域矩阵测试与 CI 接入**：
  - 合入假飞书服务器 + 沙箱 Hub + 假 Agent 四端断言脚手架、`e2e_lifecycle`、`e2e_fault_injection`（7 大异常注入）、`e2e_full_matrix`（10 大领域矩阵）、可视化演练驱动脚本、`scripts/run-e2e-sim.sh` 及 `.github/workflows/ci.yml` 的 `e2e-simulation` 作业，并同步让 `feishu_bot::diagnostics` 体检接口遵循 `DEVPULSE_FEISHU_OPEN_BASE` 覆写。
- **4. 主线构建与单测回归修复**：
  - 修复 Windows 下 `apps/desktop/src-tauri/src/diagnostics.rs` 的 `GlobalFree` 导入路径（移至 `windows_sys::Win32::Foundation::GlobalFree`），恢复 Windows NSIS 安装包构建；
  - 修复 `crates/devpulse-runner/src/agents/store_install/mod.rs` 免仓库项目规则单测的文件名（`RULE.md`）与 Base64 编码（`PkgFile::new`），恢复 CI 绿灯。

## devpulse：Windows 全链路实测 7 项未过问题修复（Hub 同步：必须同步升级 Hub，Schema 仍为 v9，无需改库迁移）

- **Hub 同步说明（必升 Hub · Schema 仍为 v9 · 无需停服改库）**：本次修复包含飞书迭代分组自动识别、取消三处同步终态证据、胶囊评论与飞书文档评论双向回写等 Hub 服务端能力升级，**团队部署请同步升级 Hub**（Docker/GHCR 镜像或 Release 原生静态二进制；数据库 Schema 仍为 v9，无破坏性迁移，旧版桌面端可兼容新版 Hub，升级桌面端后同步获得共享中心免仓库安装、Windows 剪贴板原生复制、文档全文评论 `@` 转任务与代理感知自动更新修复）。
- **1. 飞书迭代分组为空修复**：`devpulse-feishu::intake_fields` 将 `待排期 / 未排期 / 待规划 / 需求池 / Backlog` 区分识别为版本/迭代列的未排期兜底桶，不再把真实飞书「需求管理」表（如 `迭代版本` 含 `v1.0 / v1.1 / 待排期`）误判为「版本与状态混合语义不明确」；新增 `suggested_default_group`，提单未指明版本号时自动落入 `待排期`（含存量 `Auto` 绑定自动生效），指明 `v1.1` 时精准写入 `v1.1`。
- **2. 取消三处同步终态证据加固**：修复 `sync_capsule_cancelled_in_tx` 遗漏 `stopping` 态在途派活的问题；扩展多维表取消状态候选词并新增受限单选表降级兜底——若多维表状态列不含「已取消」选项且无备注列，自动在描述列末尾 `[DevPulse:...]` 之前写入 `[已取消 · 操作人]` 终态留痕；同时在 `capsules.source_meta_json` 完整落盘 `last_card_sync`（飞书群卡片终态修订号与结果）与 `last_writeback`（多维表/评论回写明细），确保卡片、胶囊与多维表三处终态均有可审计证据。
- **3. 共享中心安装失败修复**：免仓库/未绑定本地目录的团队项目安装项目专属规则（`rule`）时，自动转为 DevPulse 会话规则在派活时按项目隔离注入（并附明确提示），不再硬报错阻塞安装；修复 Windows 下 `FILE_ATTRIBUTE_REPARSE_POINT (0x400)` 误拦 OneDrive/Cloud Files 目录与 `core.autocrlf=true` 导致 `\r\n` 规则标记校验失败；修复 `StoreInstall` 异步加载 Agent 列表时默认目标为空的问题。
- **4. 飞书文档 `@` 转任务修复**：移除个人飞书评论拉取接口的 `is_whole=false` 限制，恢复全文评论与局部划词评论全量同步；兼容 `person.open_id` / `mention_user.user_id` 等多种飞书评论 `@` 元素格式；在 `NewTaskPage` 完成飞书条目转任务后立即刷新侧栏 `@我` 计数，并在团队已连接但未配个人飞书时于「飞书文档」页提示一键前往「协作胶囊」查看团队同步条目。
- **5. 评论回写全链路打通**：`devpulse-feishu::api` 新增 `reply_drive_comment` 接口；`POST /api/capsules/{id}/comments` 在桌面端提交回复时自动入队 `bitable_writeback_outbox`（`supplement`），多维表来源胶囊回写描述/备注列（保留 `[DevPulse:...]` 标记），飞书文档评论 `@` 提及来源胶囊（`feishu_mention`）全生命周期（认领/释放/评论/完成/取消）自动回复对应飞书原评论。
- **6. 诊断复制 Windows WebView2 兜底修复**：桌面端新增原生 Rust 命令 `copy_to_clipboard`（Windows 采用 Win32 `CF_UNICODETEXT` 剪贴板 API 带占用重试，macOS 走 `pbcopy`，Linux 依次兼容 `wl-copy`/`xclip`/`xsel`）；`copyTextToClipboard` 在 Tauri 运行时优先走原生系统剪贴板并保留 Web Clipboard / `execCommand` 兜底，彻底规避异步采集诊断后用户激活态过期导致复制失败的问题。
- **7. 自动更新提示代理继承与失败退避恢复**：`updater.rs` 每次检查更新动态继承进程环境变量与 Windows/macOS 系统代理（同时作用于 GitHub API 与 `tauri-plugin-updater`）；`autoUpdate.ts` 启动检查失败时改为 `60s → 5m → 15m` 退避重试并在 `online` / 窗口恢复聚焦时立即补检（不再因启动瞬时网络/代理未就绪而静默死等 6 小时），静默发现新版本时同步展示顶部横幅与轻量提示。

## devpulse：Agent 列表简洁化与二级详情页改版（Hub 同步：无需升级 Hub，纯桌面端界面重构，Schema 仍为 v9）

- **Hub 同步说明**：本次为纯桌面端「设置 → Agent」列表与二级详情页重构，不涉及 Hub 接口或数据库结构变更（Schema 仍为 v9），旧版 Hub 无需重启或升级，直接升级桌面端即可生效。
- **Agent 列表简洁化（替代原展开长列表）**：
  - 后台静默探测已安装 Agent 的登录态并缓存至全局状态，主列表严格按**「已安装已登录 → 其他已安装」**优先排序；
  - 所有未安装的 Agent 默认折叠为单行计数条（`未安装 [N]`），按需点击展开查看；
  - 每个 Agent 仅保留紧凑一行（官方图标 + 名称/默认/更新/冲突轻标签 + 单项状态灯与版本号 + 启用开关），切开关原地更新不触发冗余全扫。
- **点击进入二级详情页（7 项核心信息与操作一站式收口）**：
  - 点击任意 Agent 行钻取至独立二级详情页（顶部提供「返回 Agent 列表」与「重新检测」入口），完整呈现并可直接操作：**版本**（含当前/最新版、检查更新与一键升级）、**登录态**（含账号摘要、分阶段探活诊断、Codex 配置交互修复与登录指引）、**代理**（展示当前继承的系统/环境代理来源、脱敏代理端点与回环 `NO_PROXY` 放行状态）、**安装来源**（安装方式、上游来源与可复制可执行文件路径）、**默认模型**（直选即时保存）、**推理强度**（按双主题 S3a `.preset-chip` 档位直选即时保存）与**重新检测**；
  - 完整保留原生规则只读透视、Skills/MCP 差量启停与冲突处置以及「高级配置」（原生/ACP 双驱动协议、自定义路径与启动参数）。

## devpulse：首次欢迎页精致化（品牌视觉、一句话价值与开始设置）（Hub 同步：无需升级 Hub，纯桌面端界面升级，Schema 仍为 v9）

- **Hub 同步说明**：本次为纯桌面端首次欢迎体验与视觉质感优化，不涉及 Hub 接口或数据库结构变更（Schema 仍为 v9），旧版 Hub 无需重启或升级，直接升级桌面端即可生效。
- **首次欢迎页精致化（参考桌面工具留白质感，使用 DevPulse 自有品牌与双主题令牌）**：
  - 首次启动或重进首装引导时，新任务页以居中留白的独立欢迎画布呈现，不再把引导卡片与空任务输入框叠挤在一起；
  - 欢迎页聚焦「DevPulse 深浅自适应品牌视觉徽标 + 一句话核心价值 + 轻量本机能力说明 + 主按钮「开始设置」」，底部收敛「跳过引导 / 加入团队 / 环境自检」克制次级入口；
  - 点击「开始设置」进入三步快速上手向导（选 Agent → 选项目 → 示例任务），支持随时返回欢迎页或一键跳过直达工作台；全量样式严格绑定 `palette.css` 双主题语义令牌并通过对比度与静态门禁校验。

## ACP 启动自适应超时、专家模式收敛与保留预设 Chip 选中态统一（Hub 同步：无需升级 Hub，纯桌面端与 Runner 优化，Schema 仍为 v9）

- **Hub 同步说明**：本次为纯桌面端与本机 `devpulse-runner` 执行引擎优化，不涉及 Hub 接口或数据库结构变更（Schema 仍为 v9），旧版 Hub 无需重启或升级，升级桌面端即可生效。
- **ACP 超时改为自适应（按历史启动耗时自动放宽 + 冷启动自动识别），取消手工调秒**：
  - `devpulse-runner::agents::acp` 为每个 ACP Agent 记录最近成功启动耗时样本并持久化至本机 SQLite `meta["acp_startup_history_v1"]`：根据历史均值与峰值自动计算并放宽等待上限，发生连续超时时按阶梯自动退避放宽（成功后清零）；
  - 自动识别冷启动（进程内首次启动、从未成功启动或距上次成功已超过 30 分钟闲置），冷启动时自动 2× 放宽（握手上限 180s、建会话上限 360s），在探活、模型枚举与真实派活全链路生效；
  - 新增 `acp_adaptive_status` 与 `acp_reset_adaptive_defaults` 后端命令支持只读观测与一键恢复默认（清空已学习样本与冷启动缓存）。
- **ACP 启动设置收敛与全站专家模式打通**：
  - 「设置 → Agent」原「ACP 启动与超时」收敛为「启动与连接」：普通模式仅展示一句大白话说明（「首次启动或电脑较忙时会自动多等一会儿，并按历史启动耗时动态放宽，无需手动设置」）与「恢复默认」按钮；
  - 专业排查视图统一接入全站「专家模式 → ACP 启动与超时参数」（默认关闭），开启后展示只读自适应启动档案与探活诊断日志目录入口，彻底移除用户手工调秒数的输入框与秒数预设按钮，同步更新探活面板与失败引导文案。
- **保留的预设 Chip 选中态按双主题设计令牌统一**：
  - 引入 `.preset-chip` 与 `button.chip.on` 标准七态样式（S3a：`--accent-subtle` + `1px --accent-border` + `--accent-text` + 字重 `500` + 悬停/按下/焦点/禁用闭环），将设置页全部 5 组保留预设（自动归档闲置天数、知识库核心内容/索引 Token 上限、工作区磁盘配额/数量上限）从混用的实心主按钮（`.btn.primary`）统一为 `.preset-chip`，补齐 `role="group"` 与 `aria-pressed` 并纳入 `filter_chip_style.test.ts` 自动化门禁守护。

## Codex `config.toml` 布尔类型错误精准定位、true/false 交互修复与自动重跑 AI 连通测试（Hub 同步：无需升级 Hub，纯桌面端修复，Schema 仍为 v9）

- **Hub 同步说明**：本次为纯桌面端与 Runner 层本机 Codex 配置诊断修复，不涉及 Hub 服务端接口或数据库变更（Schema 仍为 v9），无需升级 Hub。
- **报错行原文、前后上下文与具体开关精准定位**：升级 `devpulse-runner::codex_config`（基于 `toml_edit::Document` 保留精确字节 span 与行号），支持定位空表 `{}`、多键子表（如 `[features.multi_agent]`）、任意嵌套布尔路径（如 `analytics.enabled`、`mcp_servers.*.enabled`）及仅含行号的报错，返回具体哪一个开关被写成了表/错误类型与脱敏后的报错行原文及前后上下文（邻近凭据自动打码）；即使在 TOML 语法错误或无法推断具体开关名时，也直接展示定位行上下文而不再让用户自己翻行；同时补全 `codex::probe` 对 `configWarning` / `stderr` 配置错误的捕获，避免坏配置被静默吞掉。
- **「设为 true / 设为 false」双按钮交互修复与表头保护**：支持按用户显式选择（`codex_config_repair(choices)`）精准改写目标开关，修正原配置无显式 `[features]` 父表头时替换子表导致表头丢失的风险，并在写入前先生成 `.bak` 原子备份、落盘回读与隔离 `CODEX_HOME` 跑 `codex features list` 校验（失败自动回滚）；支持多处错误逐项修复。
- **修复后全入口自动重跑 AI 连通测试**：新增通用交互组件 `CodexConfigFixer` 并接入环境自检中心（`EnvCheckPage`）、报错卡片（`HumanErrorCard`）、新任务页、Agent 设置页与胶囊恢复面板，用户点选「设为 true」或「设为 false」并校验通过后立即自动重跑 5 秒 AI 连通实测并回显最新回执与状态。

## 反馈与诊断页响应式布局修复、入口合并与定时自动检查更新（Hub 同步：无需升级 Hub，纯桌面端更新，Schema 仍为 v9）

- **Hub 同步说明**：本次为纯桌面端 UI 布局修复与自动更新定时自检功能，不涉及 Hub 接口或数据库结构变更（Schema 仍为 v9），无需升级 Hub。
- **关于页「反馈与诊断」布局修复与入口合并**：将「遇到问题或建议」行改为上下分行（`Row stack`）+ 可换行按钮组（`.about-diag-actions`），并补齐 `.fr` 表单行防挤扁最小宽度与 `≤720px` 窄屏响应式分行规则以及弹窗底部按钮换行，彻底解决左侧文案被挤成竖排与按钮溢出问题；合并移除「本机信息」中重复的「诊断包」行，整页仅在「反馈与诊断」保留唯一的「导出脱敏诊断包」入口。
- **启动时 + 每 6 小时定时自动检查更新与非打扰提示**：新增后台更新调度器（`autoUpdate.ts`），默认开启——应用启动延迟 1.5 秒静默检查一次，之后每 6 小时自动静默检查（并在休眠唤醒/切回前台/网络恢复满 6 小时后自动补检）；发现新版时通过顶部非打扰横幅提示并支持「一键更新并重启」（已点「稍后提醒」的同版本不再反复打扰，发现更新版本后自动重新提示；静默检查网络异常不弹报错）。「设置 → 关于」新增「自动检查更新」开关（持久化至本地 SQLite `meta`），关闭后立即停止后台自检并随时可重新开启。

## 新任务页信息密度精简、可继续任务筛选与分项专家模式开关（Hub 同步：无需升级 Hub，纯桌面端 UI 渐进披露升级，Schema 仍为 v9）

- **Hub 同步说明**：本次为纯桌面端界面渐进披露与交互精简，不涉及 Hub 服务端接口或数据库结构变更（Schema 仍为 v9），无需升级或重启 Hub，升级桌面端即可生效。
- **新任务页默认只留任务输入与必要状态（渐进披露）**：
  - 移除输入框上方常驻的 4 组执行开关排与输入卡片底部常驻的知识注入区块，统一收进输入栏右侧「高级」折叠面板，默认不展开；仅当用户主动偏离默认配置（如开启「先看方案，再动手改」「直接改当前目录」「随便聊聊」或「关联需求」）时，在输入卡片内呈现可一键关闭的轻量状态标签。
  - 执行选项文案全面人话化（工作方式改为「独立副本（推荐）/ 直接改当前目录」，开关改为「先看方案，再动手改」与「随便聊聊（不改项目）」）。
  - 移除新任务页重复的黄色「未绑定本地目录」大横幅与 `.ai/`/`docs/` 模板打扰横幅，将未绑定提示收敛进 `ReadyLine` 紧凑单行（`未绑定本地目录（仅分析与问答） · 绑定目录… · 共享知识库`）。
- **砍掉重复快捷入口排，最近任务仅保留可继续项（最多 3 条写清下一步）**：
  - 移除与侧栏重复的 7 项快捷入口按钮排；
  - 「最近任务」改为仅筛选三类真正可继续的事项——**待确认/待审批**、**有未提交改动**、**刚完成待查看**，最多展示 3 条并写清明确下一步动作；无可继续任务时整块消失，保持新任务页干净透气（空间无任何历史任务时仍保留安全只读示例任务）。
- **分项独立专家模式与一键总开关（默认全关）**：
  - 在「设置 → 外观与常规」提供 **专家模式总开关（一键全开 / 全关）** 及 **5 项独立子开关**，默认全部关闭：
    1. **Token 用量账单**：关闭时普通界面不暴露任何 token 细目及本机 Skills / 外部服务固定前缀开销估算；
    2. **知识注入细目与任务类型**：控制文档分层（核心/参考/全文/节选）、系统指令/外部工具说明、去重统计与手动指定任务类型；
    3. **规则冲突裁决明细**：关闭时仅展示温和简讯，开启后展开完整规则/Skills/外部服务裁决细节与处置动作；
    4. **ACP 启动与超时参数**：关闭时在「设置 → Agent」隐藏秒数预设与输入框，采用自动超时与冷启动放宽策略；
    5. **多设备同步（实验性）**：默认关闭，在设置侧栏与概览链路图中均不露出入口，开启后恢复展示。

## 全量 Agent 接入排查修复：全驱动代理/PATH 热刷新、登录态纠偏与 ACP 模型/模式热切（Hub 同步：无需升级 Hub，纯桌面端修复，Schema 仍为 v9）

- **Hub 同步说明**：本次为纯桌面端与 Runner 层 Agent 接入修复，不涉及 Hub 接口或数据库结构变更（Schema 仍为 v9），无需升级 Hub。完整逐 Agent 接入排查矩阵与真机验证清单见 [agent-integration-matrix.md](agent-integration-matrix.md)。
- **全驱动代理继承、回环 `NO_PROXY` 与可刷新 PATH 扫描**：`devpulse-runner::env` 将 `TOOL_PATH` 升级为可热刷新快照，补充 Unix 登录 Shell 代理与证书环境变量继承，并把 `resolve_proxy_env_overrides` + 强制本机回环 `NO_PROXY` 统一推广至 Codex (`appserver`/`codex`)、Claude/Grok (`stream_cli`/`run_short_cli`) 与知识库问答 (`kb_qa`) 全部驱动；Windows 补全 CodeBuddy/WorkBuddy/Claude/nvm/fnm 安装目录与 Codex `.cmd`/`.bat` 垫片兜底；修复 `discovery_cache` 永久负缓存未找到 CLI 的问题（强刷同步刷新 PATH 快照）。
- **Claude / Grok / 自定义 Codex 登录态与模型列表修复**：
  - **Claude Code**：正确解析 `claude auth status` 新版 JSON（修复原代码展示 `"{"`、未判 `loggedIn=false`、超时伪造就绪与潜在邮箱/orgId 泄露），并将 `sonnet`/`opus`/`haiku` 官方别名置顶且只读合入 `~/.claude/settings.json` 中的默认模型；
  - **Grok**：修复未登录时 `grok whoami` 返回退出码 0 + `"Not logged in"` 误报已登录及明文露出邮箱的问题，过滤未登录 `grok models` 返回的 `default` 占位模型；
  - **Codex 自定义路径**：补齐 `account/read` 登录态校验；
  - **Gemini & Cursor**：`gemini` 默认参数升级为 `--acp` 并在 `AcpClient` 内置 `--acp` ↔ `--experimental-acp` 未知参数双向自动回退；`cursor` 增补 `agent` 二进制别名。
- **ACP 模型/模式热切、双驱动配置与 Windows 一键安装修复**：修复 Antigravity (`agy`) 同时返回 `models.availableModels` 与 `configOptions` 导致选模型静默失效的问题（按模型来源对齐 `session/set_model` / `session/set_config_option` 并互为兜底）；支持 OpenCode / Antigravity 等 ACP 服务端按只读/执行阶段自动热切 `plan`/`build`/`accept-edits`/`auto`/`default`；`agent_models` 不再把空列表写入内存死缓存；设置页编辑面板开放原生 / ACP 驱动协议切换；新任务页重新检测同步清理模型缓存；Windows 安装白名单补齐 `claude`/`opencode` 并在 PowerShell 启动前刷新注册表 User+Machine PATH。

## 三步首次向导、环境自检中心与飞书绑定 5 步流水线（Hub 同步：需同步升级 Hub，Schema 仍为 v9，无需改库）

- **Hub 同步说明（团队版需同步升级 Hub · Schema 仍为 v9 · 协议 1 向下兼容）**：团队版飞书自动体检与双向验证消息回执新增 3 个 Hub 接口：`POST /api/feishu/bot/diagnostics`（自动探测应用凭证、机器人版本发布、可用范围与已入群、以及 `hub_feishu_bindings` 表格/文档协作者权限）、`POST /api/feishu/bot/verify/send`（向当前已绑定成员发送带 5 分钟短令牌确认按钮的验证卡片）与 `GET /api/feishu/bot/verify/status`（查询双向回执状态），并在 Hub 卡片回调 `handle_hub_card_action` 优先处理验证确认并原位更新绿卡及经 SSE 推送 `feishu_verify_confirmed`。**Schema 仍为 v9 无需改库**；团队部署请同步升级并重启 Hub（Docker/GHCR 镜像或 Release 原生静态二进制），未升级旧版 Hub 下桌面端会优雅提示升级而不影响既有派活。单人本地模式无需 Hub。
- **三步首次引导向导（选 Agent → 选项目 → 示例任务，可跳过可重进）**：升级首装体验为清晰的 3 步引导（`OnboardingWizard`）：① 选 Agent（优先突出本机已安装的主流 Agent，实时探活并提供一键安装/登录与团队加入入口）；② 选项目（选择本地 Git 目录或「暂不选项目 · 随便聊聊」，首装添加项目不再弹 `.ai/` 模板打断框）；③ 示例任务（3 张「只看不改 · 放心试跑」只读示例卡，点一下填入或立即运行）。每步支持一键「跳过引导」，并可在侧栏空间菜单、「设置 → 外观与常规 / 环境自检 / 关于」及新任务页快捷条随时重进。
- **环境自检中心与 5 秒 AI 连通实测回执**：在设置页新增「环境自检」独立分区（侧栏空间菜单与新任务页可一键直达），一页清晰呈现 **Agent 登录状态 / 模型配置（含 Codex `config.toml` 检查）/ Hub 团队中心 / 飞书配置 / Git 与目录读写权限** 五大维度；新增 `env_self_check` 与 `agent_connectivity_test` 后端命令，提供不写任务表、不改文件的 **5 秒 AI 连通实测**，返回真实响应耗时与模型回复预览，每项失败均附人话原因与一键修复指引（安装/登录、自动备份修复 `config.toml`、重连 Hub、跳转飞书 5 步配置、打开目录等）。
- **飞书绑定 5 步流水线、自动体检、验证消息双向回执与成员默认绑定码折叠 OAuth**：
  - 个人版与团队版共用 5 步可见流水线（① 创建/连接应用 → ② 建立实时通道（统一展示「取令牌 → 建长连接 → 等首帧」）→ ③ 自动体检 → ④ 精准直达修复 → ⑤ 验证消息双向回执）；个人版扫码建应用后自动共享凭据给本地「飞书文档」，消除双应用割裂。
  - 自动体检调用真实飞书 Open API 检测应用凭证、版本发布与长连接、可用范围与机器人已入群列表（`im/v1/chats`）、以及已绑定多维表/云文档权限，精准区分缺少应用 API 权限（`99991672` 等，直达 `/app/{id}/auth`）与未添加机器人为文档协作者（`91403` / `1254302` 等，直达文档原文并给出「`…` → 更多 → 添加文档应用」步骤）。
  - 一键「发送验证消息测试」后桌面端实时显示双灯回执（① 发出测试卡片 → ② 飞书端点击确认回执），用户在飞书点卡片按钮后原位更新绿色确认卡并实时推送回执至桌面端亮绿。
  - 团队成员「我的飞书账号」默认展示零配置 6 位绑定码主路径，将易触发 `20029` 的浏览器 OAuth 入口默认折叠进「其他绑定方式」展开区。

## 任务终止状态机、计时冻结与无响应看门狗自动结算（Hub 同步：推荐同步升级 Hub，Schema 仍为 v9，无需改库，兼容旧版 Hub）

- **Hub 同步说明（推荐同步升级 Hub · Schema 仍为 v9 · 无需改库迁移）**：本次同步扩展 `devpulse-hub` 支持派活「终止中（`stopping`）」中间态回写、胶囊接口透出 `dispatch_status` 及启动/后台僵尸派活看门狗自动结算，**团队推荐同步升级 Hub 与桌面端**以获得任务页、右侧栏、列表、胶囊与飞书卡片五端「终止中 → 已停止 / 已取消」完全一致体验；未升级旧版 Hub 时桌面端可向下兼容正常运行（仅终态回写取消）。
- **修复点终止/取消后继续读秒与顶部/右侧状态分裂**：修复 0 回合已停止任务仍无条件挂载 `LiveStatusCard` 导致出现「已用时 9:23:57 / 已等待 33837 秒」与顶部「正在工作」而右侧「已停止」分裂的缺陷；新增前端同源状态选择器 `taskState.ts`，统一驱动顶栏终止按钮、主区进度卡、右侧 `SessionInfo`、左侧任务栏、悬浮卡、概览与协作胶囊，并彻底阻止终态或归档任务继续读秒。
- **终止状态机与计时冻结（全驱动超时强制结算）**：点击终止/取消或飞书卡片停止后立即进入「终止中（`stopping`）」态并在前后端同源冻结计时（丢弃迟到的 `delta`/`item_live`/`streaming` 进度，不可解冻或覆盖文案）；`Engine::interrupt` 为 Codex / ACP / Claude / Grok 流式 CLI 及准备阶段统一挂载终止宽限超时看门狗，子进程正常回收即置「已停止」，超时未退则强杀子进程树并通过 `Store::converge_task_stopped` 同事务原子结算任务、会话、回合（结束时间对齐冻结时刻）与作业。
- **长时间无响应看门狗与历史卡死任务启动自动清理**：新增准备/启动期无响应看门狗（默认 180 秒自动结算，杜绝 0 回合永久卡死）；补全回合静默看门狗对 ACP / Claude 长驻 / Codex 全驱动进程回收；Hub 新增启动及每 60 秒僵尸派活看门狗（`stopping` 超 2 分钟强结为 `interrupted` + 取消胶囊刷卡，`running` 超 6 小时自动结算为 `failed`）；桌面端启动 `converge_after_restart` 全覆盖清理历史 0 回合卡死 `active` 任务、孤儿 `active` 任务、缺失 `ended_at` 回合以及任务已停但回合残留 `running` 的分裂脏数据。

## 桌面端深浅双主题设计令牌统一、规范七态闭环与 20 类组件迁移（Hub 同步：无需升级 Hub，纯桌面端视觉与交互系统升级，Schema 仍为 v9）

- **Hub 同步说明（无需升级 Hub）**：本次为纯桌面端双主题设计令牌与组件状态重构，不涉及 Hub 服务端接口或数据库结构变更（Schema 仍为 v9），旧版 Hub 无需重启或升级，升级桌面端即可生效。
- **单一色彩令牌源与幽灵变量清零**：以 `apps/desktop/src/palette.css` 统一收口 121 个浅/深双主题语义令牌（背景海拔、文字层级、1px 边框、强调色、悬停/按下/选中阶梯、禁用/焦点环、成功/警告/危险/信息/Diff/选字高亮、状态灯与阴影），彻底移除 `styles.css` 顶层双套短别名与旧过渡桥，修复迁移向导 `.mig-step-btn` 未定义变量 `--fg` / `--fg2`。
- **双轨选中态重构（选中高于悬停，消除 6 种样式冲突）**：拆除 `styles.css` 末尾一刀切中性灰覆盖补丁，将 20 类组件（C01–C20）收敛为 S1a 侧栏中性微描边选中、S1b 主区/浮层中性微描边选中（含全局搜索 `.sp-row` 与菜单单选项蓝色对勾）、S2 深浅同构分段滑块与 2px 强调下划线页签、S3a 筛选激活胶囊（强调柔底 + 1px 强调描边 + 强调文字）、S3b 可选定方案/配置卡（强调柔底 + 1px 强强调描边）与 S3c 实底开关/复选/单选。
- **规范七态交互闭环与 1px 边界**：全面废除按钮与可点胶囊的 `filter: brightness()`，为按钮、导航、任务行、列表行、菜单项、分段项、筛选胶囊与可点卡片补齐默认 / 悬停 / 按下（`:active`）/ 选中 / 禁用 / 键盘焦点（`:focus-visible`）/ 危险完整七态；拆除 7 处深色层级塌陷临时补丁；收敛全站 32 处 `.5px` / `.75px` 亚像素描边为整数 `1px`。
- **硬编码、即兴混色与状态灯收口 + 自动化门禁**：改造 `ErrorBoundary.tsx` 崩溃兜底页与 `TeamPage.tsx` 内联色值为双主题语义令牌；收口 170+ 处语义即兴 `color-mix()` 与额度告警色；统一 9 套状态灯类名至 `--light-*` 信号色并修复 `.nt-recent-dot.done` 误亮绿点、`.avatar i.on` 与 `.dot-off` 语义偏差；升级 `palette_contrast.test.ts` 全矩阵 WCAG AA（≥ 4.5:1）与选中单调性校验，并新增 `design_system_gate.test.ts` 静态门禁（零未定义变量、零违规硬编码、零亚像素描边）。

## App 内全链路诊断反馈、可编辑脱敏预览与诊断包导出（Hub 同步：无需升级 Hub，纯桌面端能力增强，Schema 仍为 v9）

- **Hub 同步说明（无需升级 Hub）**：本次为纯桌面端诊断采集、脱敏导出与反馈入口升级，复用现有 Hub `/api/health` 与 `/api/feishu/bot/status` 接口，不涉及 Hub 服务端或数据库变更（Schema 仍为 v9），无需升级或重启 Hub，升级桌面端即可生效。
- **App 内结构化反馈与全链路调试信息一键复制**：重构「反馈与环境诊断」弹窗，支持填写「现象 / 期望结果 / 复现步骤」与问题类型并关联任务上下文，自动采集 10 项关键调试信息——App 版本与提交号、操作系统与架构、Agent 与模型（含推理强度与权限模式）、任务/会话/回合 ID、错误原始报错、关键日志尾部、Hub 健康与版本（含延迟、Schema、Commit 与 SSE 流状态）、飞书连接状态（团队 Hub 机器人 + 本机个人机器人 + 本机文档 OAuth）、配置自检结果（Git、Codex `config.toml`、数据/执行目录、凭据库迁移）与最近状态流转，输出结构化 Markdown 方便直接粘贴到飞书或私聊。
- **复制前可编辑预览与全链路自动脱敏**：预览区默认展开且支持直接编辑（提供「已手动编辑 / 恢复自动生成」与按节开关）；前后端双侧自动脱敏私钥、API Key/Token、JWT、飞书凭据、查询串密钥、macOS/Linux/Windows 路径用户名、UNC 共享主机、私网 IPv4/IPv6 与内网域名/Hub 地址，手动编辑区若新填入疑似敏感信息会即时提醒并在复制/导出时强制二次脱敏；剪贴板复制补充 `execCommand` 兜底。
- **运行日志环缓冲与诊断包文件导出（与审计 I17 共用底座）**：新增 `DiagnosticsRecorder` 内存环形缓冲与有界滚动脱敏日志（`<data_dir>/logs/diagnostics.log`，上限 512 KiB 自动轮转，重启后保留上次尾部日志，并暴露全局与派活日志接口供审计 I17 直接复用）；支持通过原生保存对话框导出完整脱敏 `.json` 诊断包或 `.md` 报告，并在界面提供「打开所在目录」直达。
- **现有反馈与诊断入口全量排查修复**：
  - 修复 `ErrorBoundary` / 启动崩溃兜底页直接复制未脱敏原始调用栈及 `window.open` 在 Tauri WebView 中打不开 GitHub 反馈页的缺陷，改为输出含缓存版本提交号/OS 的脱敏 Markdown 并走 `@tauri-apps/plugin-opener`；
  - 打通任务页「更多操作 → 反馈与诊断…」、无响应卡死横幅「反馈与诊断」与失败回合错误卡，自动带入当前任务/会话/回合 ID、Agent 与模型；
  - 侧栏空间菜单与系统托盘「反馈与诊断…」自动关联当前查看任务；设置 →「关于」统一升级为全量脱敏复制与完整诊断包导出。

## Antigravity（agy）ACP 超时重新检测修复、分阶段诊断与 Windows 代理继承（Hub 同步：无需升级 Hub，纯桌面端与 Runner 修复，Schema 仍为 v9）

- **Hub 同步说明（无需升级 Hub）**：本次修复仅涉及桌面端与本机 `devpulse-runner` 执行引擎，不涉及 Hub 接口或数据库结构变更（Schema 仍为 v9），旧版 Hub 无需重启或升级，直接升级桌面端即可生效。
- **修复 ACP `session/new` 超时后点「重新检测」无反应**：修复任务页失败卡片忽略 `recheck` 动作及新任务页点击「重新检测」后错误卡片瞬间消失无反馈的问题；现在点击「重新检测」立即进入进行中状态、实时计时，并在结束后明确展示成功/失败原因与总耗时（任务页检测通过后支持一键「重试本回合」）。
- **分阶段实时检测进度**：ACP 探活升级为完整三阶段「进程启动 → ACP 握手（`initialize`）→ `session/new`」（不再只测 `initialize` 导致漏报 `session/new` 超时或未登录），经 Tauri 事件实时推进每阶段状态与耗时。
- **可配置超时与冷启动自动放宽**：设置 →「Agent」新增「ACP 启动与超时」配置组，支持自定义 ACP 握手超时（默认 30s，范围 5–300s）、`session/new` 会话创建超时（默认 45s，范围 10–600s）与「冷启动自动放宽（×2）」开关（默认开启，应对 Windows 首启杀毒扫描与 `agy` 首次引导内嵌语言服务），并在探活、模型枚举与真实派活三处统一生效，失败时还支持一键「放宽超时重试」。
- **可执行诊断与 Windows `agy` 卡住根因修复**：
  - **代理环境变量自动继承**：`devpulse-runner` 自动检测进程环境变量、Windows 注册表用户/系统环境变量与 WinINET 系统代理（`ProxyEnable`/`ProxyServer`/`ProxyOverride`，macOS 同步支持 `scutil --proxy`），自动注入到 ACP 子进程并强制放行本地回环 `NO_PROXY=127.0.0.1,localhost,::1`，解决 Windows 上 Go 版 `agy` 不读系统代理导致 `session/new` 直连超时卡死的问题。
  - **stderr/内部日志捕获与阻塞归类**：不再丢弃 ACP `stderr` 与非 JSON `stdout`，探活 `agy` 时前置非交互 `agy login --status` 登录态检查并附加临时 `--log-file` 捕获脱敏尾部日志，精准识别未登录/浏览器登录阻塞、首次欢迎确认提示、代理/网络不可达与冷启动超时。
  - **可执行诊断面板与日志入口**：失败时给出终端直跑命令一键复制、登录态检查（含无浏览器登录提示与终端登录入口）、脱敏代理检查摘要、内联查看脱敏诊断日志与「打开日志目录」（`<data_dir>/logs/agent-probe.log`）。

## 全站筛选 Chip 选中态强化与视觉统一（Hub 同步：无需升级 Hub，纯桌面端 UI 优化，Schema 仍为 v9）

- **Hub 同步说明（无需升级 Hub）**：本次为纯桌面端样式与无障碍交互优化，不涉及 Hub 接口或数据库变更（Schema 仍为 v9），旧版 Hub 无需重启或升级，直接升级桌面端即可生效。
- **协作动态与全站同类筛选 Chip 选中态统一强化**：解除底部中性灰样式对筛选 chip 的覆盖，引入统一的深浅双主题筛选 chip 令牌（`--chip-bg` / `--chip-bd` / `--chip-on-bg` / `--chip-on-hover-bg` / `--chip-on-fg` / `--chip-on-bd`），采用强调色浅底 + 醒目强调描边 + 强调文字加粗（600），并保证深浅双主题选中态与悬停态对比度均 ≥ 4.5:1。
- **覆盖范围与无障碍一致性**：统一覆盖概览与团队协作动态（「与我相关 / 全部动态」与「全部类型 / 胶囊交接 / 任务认领 / 飞书提单 / 待认领池 / 知识沉淀」及项目筛选）、协作胶囊类别与项目筛选、团队邀请码筛选与预设、共享中心适用 Agent 多选、飞书待处理子表切换与条目筛选、项目历史按端与版本标签筛选、全局搜索来源标签、知识库属性/跨项目参考多选、设置-Agent 原生配置标签、偏离报告历史切换与概览用量筛选激活态，并补齐 `aria-pressed` 与 `role="group"` 语义属性及自动化回归测试。

## 飞书-胶囊全链路审计修复与飞书来源展示规范（Hub 同步：必须先升级 Hub，Schema 仍为 v9，已 v9 库自动幂等补列）

- **Hub 同步说明（必升 Hub · Schema 仍为 v9 · 已 v9 库幂等补列不跳过）**：团队部署请**先升级 Hub，再升级桌面端**。本版 Hub 保持 Schema v9（从 v8 及以下升级时仍自动生成 `0600` 权限 `hub.db.pre-v9-*.bak` 备份并支持失败回滚；**已在 v0.2.73/v0.2.74 升至 Schema v9 的库启动时绝不跳过迁移**，自动幂等补齐 `feishu_capsule_cards.chat_name` / `cancelled_by_name` 两列并清洗历史 `capsules`/`feishu_dispatches` 脏标题）。Hub 新增 `POST /api/feishu/dispatches/{id}/bind-task` 并扩展 `pending_dispatches` 透传原提单人/绑定状态/群名；旧版桌面端可继续兼容新版 Hub，升级桌面端后获得完整的非阻塞派活、双向取消同步与飞书展示规范。
- **标题清洗与历史回填**：`devpulse-feishu` 统一剥离飞书富文本/文本消息中的 HTML 标签（保留 `<a href>` 文本与链接及代码块）、实体与 `[团队飞书]`/`[飞书]` 前缀，跳过纯裸 URL 首行并保留 `#H-N` 编号前缀；Hub 升级与桌面端本地 SQLite 打开时均自动幂等清洗历史飞书任务标题，并从历史首轮提示词补全缺失的 `task_source`（提单人/群名）元数据。
- **飞书来源任务列表与悬浮卡展示规范（复用飞书官方 Logo）**：复用官方彩色飞书 Logo 组件，飞书来源任务在侧栏列表标题行直接展示「飞书 Logo + 清洗后任务名」（隐藏元数据行时仍可见，开启元数据行时不重复渲染图标），悬浮卡顶部展示「飞书 Logo + 群聊名称 + 提单人 + 任务名」；协作胶囊池与详情页同步展示群名与未绑定标记，并保留既有统一来源徽标与取消权限隐藏逻辑。
- **提单幂等、未绑定归属与群成员解析**：Hub 侧同时按 `event_id` 与 `msg:<message_id>` 去重并新增 60 秒活跃单同内容窗口去重（重投绝不覆盖卡片阶段或重复建表/发卡）；多维表新建记录遇受限单选分组列或状态列拒绝时逐级剥离降级重试；`resolve_member_name` 补齐群成员分页查询与 `contact/v3/users` 兜底；已绑定飞书成员提单归属真实 Hub 账号，未绑定成员保留真实飞书名并标记 `reporter_unbound=true`，认领分析派活透传原提单人与群名（不再误覆盖为认领人）。
- **免仓库空工作区 Codex 线程启动卡死修复**：捕获 `codex app-server` 脱敏 `stderr` 摘要附入超时报错；`thread/start` 独立 45 秒超时并在超时/断开时回收坏进程；0 回合启动失败自动落盘 `boot_failed` 并收敛为待处理（并修复锁重入自死锁）；新增无输出静默看门狗（默认 90 秒预警、180 秒自动中止回收，审批期间自动暂停）；桌面端 `HubDispatchBridge` 改为异步启动派活，杜绝启动期间阻塞审批/取消轮询。
- **全链路完成与取消状态一致性**：`report_result(completed)` 同步收敛关联胶囊为 `done`、推进卡片终态并经 Outbox 回写多维表「待验收」；桌面端认领后即时 `bind-task` 绑定本地 `task_id`，桌面端停止/删除、`/api/capsules/{id}/cancel` 与飞书卡片取消全链路双向联动，消费全部旧版卡片令牌并记录真实取消操作人（`cancelled_by_name`），严格保留仅认领人/提单人/管理员取消权限与审计留痕，认领/完成/取消全部纳入 `bitable_writeback_outbox` 统一回写防乒乓。
- **发版流水线严格 SemVer 2.0.0 前置校验（修复 v0.2.75 打包失败）**：修复 `v0.2.75-v2-rust.03623308` 因纯数字带前导零短提交号违反 SemVer 2.0.0 §9 导致 Windows NSIS Tauri CLI 报错中止的问题；在 `.github/workflows/release.yml` `prepare` 阶段与 `apps/desktop/scripts/generate-latest-json.mjs` 前置严格 SemVer 2.0.0 校验，对齐 `build.rs`/`updater.rs`/`displayVersion` 对纯版本号与 `g` 前缀短 SHA 的兼容，并改用纯 SemVer 标签（`v0.2.76` 起）发版。

## 已认领胶囊取消/停止权限漏洞修复与审计留痕（Hub 同步：必须同步升级 Hub，Schema 仍为 v9，无需改库）

- **Hub 同步说明（安全必升）**：本次修复涉及服务端越权拦截与审计留痕，**团队请务必同步升级 Hub**（Docker/GHCR 镜像或 Release 原生静态二进制；Schema 仍为 v9，无需二次改库或停服迁移）。Hub 新增 `POST /api/capsules/{id}/cancel` 并在 `/api/capsules/{id}/status`、`POST /api/capsules/{id}/release`、`DELETE /api/capsules/{id}` 及飞书群卡片「停止 / 取消」回调中统一强制校验权限与落盘审计日志，旧版 Hub 无法拦截非管理员项目维护者越权取消。
- **权限边界严格收紧**：已认领/处理中胶囊的取消与停止操作严格仅限**认领人（执行成员）、提单人（含已绑定飞书 `open_id` 的原提单人）或团队管理员**，移除了飞书卡片回调中普通项目维护者越权取消他人已认领胶囊的漏洞，并封堵经由 `/status` 传 `cancelled` 绕过的路径。
- **按钮隐藏 + 服务端 403 拒绝 + 审计日志**：桌面端协作胶囊列表与详情页根据服务端 `can_cancel` 与本地身份双重判断，对无权成员彻底隐藏「取消 / 停止」按钮；任何越权 API 或飞书卡片取消尝试均由服务端拒绝（HTTP `403` / 飞书卡片警告提示）并强制提交追加式审计日志（`capsule.cancel_denied` / `capsule.cancel`），可在「团队 → 审计日志」查看完整记录。

## 飞书群提单分组字段语义自动识别、版本/状态双语义填充、流转同步与字段映射（Hub 同步：需先升级 Hub 至 Schema v9，再升级桌面端）

- **Hub 同步说明**：`devpulse-hub` Schema 由 v8 升至 v9（启动升级前自动备份 `hub.db.pre-v9-*.bak`，失败自动回滚），`hub_feishu_bindings` 幂等新增 `intake_config_json` 列，`/api/health` 的 `features` 新增 `feishu_intake_mapping`，并新增 `GET /api/projects/{id}/feishu-bindings/{bid}/fields` 读取多维表列定义、选项及分组语义识别结果。请**先升级 Hub，再升级桌面端**；旧版桌面端与新版 Hub 完全兼容。
- **绑定时自动识别分组字段及选项语义（绝不乱猜）**：绑定飞书多维表源时自动探测分组/版本列及其选项语义——选项为版本/迭代类（如 `v1.0`、`1.1`、`v1.2`）自动识别为**版本类**；选项为工作流状态类（如 `待实现`、`进行中`、`已实现`、`已通过`、`已取消`）自动识别为**状态类**并推导各阶段映射；遇到多候选列、混合选项或未知业务分类（如 `前端`/`后端`）时标为**识别不确定**，绝不乱猜，并在配置页明示供用户手动选择（用户未选时以空分组兜底，绝不阻塞提单）。
- **版本类严格解析与状态类流转同步更新**：
  - **版本类分组**：保守解析群提单文本中的版本标记（如 `v1.1`、`【V1.2】`、`1.1版本`、`版本: v1.1`）并唯一匹配写入表格分组/版本列（单选/多选/文本列均支持）；选项不存在时按项目飞书源配置自动创建新选项或回退留空并在飞书卡片注明；多版本冲突、疑问/否定语境、多选项歧义或 URL/代码/协议/运行环境版本一律不乱填。
  - **状态类分组**：群提单按配置的初始状态映射写入（如 `待实现`），并在后续认领（如 `进行中`）、释放回池（`待实现`）、完成（如 `已实现`）与取消（如 `已取消`）流转时自动同步更新该分组列（未配置对应阶段选项时不乱改）。
- **项目飞书源配置页明示与可扩展字段映射**：桌面端「团队 → 项目 → 飞书源」明示当前识别到的分组列与选项语义（支持随时切换版本类/状态类/自定义分组/自动识别、编辑状态四阶段映射、设置默认分组与缺失选项策略，以及扩展映射分组/版本、优先级、负责人列），支持一键「读取表格字段」点选真实列名与既有选项。

## 飞书来源条目官方 Logo 图标与全场景来源标识（Hub 同步：无需升级 Hub，纯桌面端展示优化，Schema 仍为 v8）

- **Hub 同步说明**：本次为纯桌面端图标与来源标识优化，不涉及 Hub 接口或数据库结构变更（Schema 仍为 v8），无需升级 Hub 即可立即生效；若 Hub 已同步至含协作动态 `source_kind` 的版本，动态流来源识别将更精确，未升级旧版 Hub 亦完全兼容。
- **飞书来源统一展示飞书官方 Logo**：新增内置飞书品牌彩色 SVG Logo，任务栏/悬浮卡/会话信息/链路图、协作胶囊列表与详情、团队协作动态（单条与批量同步组）、知识库飞书沉淀条目、飞书待处理卡片及全局搜索面板中的飞书来源条目均统一展示飞书官方 Logo 图标与来源细类（飞书多维表 / 飞书评论 / 飞书群聊 / 飞书文档 / 飞书提单）。
- **其他来源清晰展示来源标识**：手动提单、桌面胶囊、需求拆解、本机快照、仓库同步、团队公共层、胶囊沉淀与 Apifox 等非飞书来源条目统一使用对应来源图标与文字标识徽标，来源一目了然。

## 团队协作动态降噪：默认与我相关、同源批量同步折叠与类型筛选（Hub 同步：推荐同步升级 Hub，Schema 仍为 v8，兼容旧 Hub）

- **Hub 同步说明**：`devpulse-hub` 的 `GET /api/activity` 新增 `scope`（`mine` / `all`）与 `kind` 服务端筛选参数（上限提至 200 条），并在每条动态补充 `related_to_me`、`source_kind`、`actor_id`、`from_user`、`to_user` 字段（Schema 仍为 v8，无需改库或停服迁移）。推荐同步升级 Hub，避免海量飞书/仓库批量同步将「与我相关」动态挤出查询窗口；未升级旧版 Hub 下桌面端会自动降级按本地字段启发式过滤与同源合并，保持兼容。
- **默认「与我相关」+ 最近 N 条折叠与展开全部**：概览页「团队协作动态」（默认最近 5 条）与「团队 → 协作动态」（默认最近 10 条）默认仅显示与当前成员相关的动态（含发件人、认领/接收人、参与评论、飞书 `open_id` 提单/指派与本人更新的知识词条），可一键切换「全部动态」并按需点击「展开全部 / 收起」。
- **同源批量同步合并与类型筛选**：同项目、同来源（飞书多维表/文档/评论、仓库知识、Apifox 等）在短时间窗口内批量同步产生的多条动态自动折叠为一条可展开聚合记录（点击展开查看明细）；顶部新增按动态类型（胶囊交接 / 任务认领 / 飞书提单 / 待认领池 / 知识沉淀）的快速筛选与计数。

## 团队飞书机器人重连全过程可视化与失败诊断（Hub 同步：需同步升级 Hub 以输出建连阶段、错误码与重试倒计时，Schema 仍为 v8）

- **Hub 同步说明**：`devpulse-feishu` 与 `devpulse-hub` 扩展 `/api/feishu/bot/status` 与 `/api/feishu/bot/reconnect` 状态快照（新增 `stage`、`last_attempt_at`、`last_error`、`last_error_code`、`next_retry_at`，Schema 仍为 v8 无需改库），并在 Hub 日志记录每次连接尝试结果与错误码（自动脱敏 URL 查询参数，绝不记录密钥）。同步升级 Hub 与桌面端后可实时查看完整重连进度；旧版 Hub 下桌面端仍兼容既有状态字段。
- **未启动与连接失败语义分离**：关闭长连接开关或未绑定应用时显示「未启动」；已启用但凭据缺失/解密失败或建连异常时明确进入「连接失败」状态并附人话原因、错误码与最近尝试时间，不再误显示「未启动」。
- **重连全过程进度与自动重试倒计时**：点击「重连」立即进入「连接中（取令牌 → 建长连接 → 等首帧）」并自动高频轮询推进，建连成功后显示已连接时间，失败或待发布时展示人话原因、错误码与实时自动重试倒计时。

## 创建团队初始化口令条件展示与新任务页规则冲突处理入口（Hub 同步：推荐同步升级 Hub，Schema 仍为 v8，兼容旧 Hub）

- **Hub 同步说明**：`GET /api/health` 新增 `setup_token_required` 布尔字段标明服务端是否设置了 `DEVPULSE_HUB_SETUP_TOKEN`（Schema 仍为 v8，无需改库或停服迁移）。推荐同步升级 Hub（Docker/GHCR 镜像或 Release 原生静态二进制）以启用桌面端按服务端真实状态自动显隐初始化口令；未升级旧版 Hub 仍完全兼容，桌面端会自动回退旧行为保留选填输入框并注明「旧版中心兼容」。
- **创建团队表单初始化口令误导修复**：桌面端「团队 → 自己部署中心」创建团队表单自动探测 `GET /api/health`，仅在服务器声明 `setup_token_required: true` 时显示必填的初始化口令输入框，未设置时完全隐藏不占位；要求口令时提供前端必填校验与人话错误提示（区分未填写、口令不正确与团队中心已初始化，不再误报 Agent 未登录），整站迁移向导同步复用该探测标记。
- **新任务页规则冲突可执行解决入口**：新任务页上下文账单冲突卡片（及「设置 → Agent → 冲突」）新增四项可执行动作——「保留生效版并停用被遮蔽版」（按精确路径写入工作台差量覆盖，不删除文件、不写回任何原生配置文件，且不影响生效版启用状态）、「打开两处文件位置对比」（白名单校验后在系统文件管理器高亮定位两处文件）、「忽略此冲突」（按同名同路径指纹持久记住不再提示，并可在展开明细或设置页随时撤销忽略）与「按项目精简」（直达设置页目标 Agent 与当前项目覆盖视角）。

## Hub 原生静态二进制发布链与轻量免 Docker 部署（Hub 同步：Schema 仍为 v8，无需改库）

- **Hub 同步说明**：本次仅补齐 Hub 原生静态二进制发版流水线、轻量裸机运维脚本与部署文档，不修改 Hub 业务接口或数据库结构（Schema 仍为 v8）。存量 Docker/GHCR Hub 无需强制停服迁移；准备新装或迁移至 1 核 2G 轻量云服务器的团队可直接下载本版本 GitHub Release 静态二进制部署。
- **GitHub Release 双架构静态二进制与 SHA-256 校验**：`.github/workflows/release.yml` 在每次发版时于 `ubuntu-24.04` 与 `ubuntu-24.04-arm` 原生构建 `devpulse-hub-linux-x86_64-musl.tar.gz` 与 `devpulse-hub-linux-aarch64-musl.tar.gz`（注入完整 40 位 `DEVPULSE_BUILD_COMMIT`，执行静态链接与实跑 `/api/health` / `--healthcheck` / `SIGTERM` 冒烟），并随 Release 一并发布 `devpulse-hub-manifest.json` 与 `devpulse-hub-SHA256SUMS.txt`。
- **systemd / Caddy 模板与轻量部署文档**：新增 `deploy/hub/native/devpulse-hub.service`（专用 `devpulse` 账号、`/var/lib/devpulse-hub` 数据目录、环境变量文件、自启、journald 日志与 1 核 2G 资源上限）、`hub.env.example`、`Caddyfile.example`（自动 HTTPS、SSE `flush_interval -1` 与 `512MB` 请求体上限）及 `docs/hub-deploy.md` 第 2 节完整轻量部署、冷热备份与飞书纯出站长连接说明。
- **一键更新脚本与失败自动回滚**：新增 `deploy/hub/native/devpulse-hub-update.sh`（配套 `update.conf.example` 与 `scripts/tests/test_hub_native_update.py`），支持 `check` / `update` / `rollback` 与首次 `--install`，完整执行下载、双源 SHA-256 校验、可执行预检、旧二进制滚动备份、同目录原子替换、重启与 `/api/health` 40 位提交号严格校验，失败自动回滚恢复旧服务。

## Hub 升级脚本镜像优先默认模式与 OOM 防护（无需改库）

- **默认镜像优先，永不静默回退编译**：`deploy/hub/devpulse-upgrade.sh` 与 `deploy/hub/upgrade.conf.example` 默认设为 `UPGRADE_MODE=image`、`ALLOW_SOURCE_BUILD=false`、`IMAGE_REPO=ghcr.io/timonx-xx/devpulse-hub`；拉取、权限或 `revision` 校验失败直接中止并保持旧容器原状，绝不自动回退本机 `cargo` 编译。
- **显式编译兜底限流与内存预检**：仅当同时显式配置 `UPGRADE_MODE=build` 与 `ALLOW_SOURCE_BUILD=true` 才允许本机编译；`Dockerfile` / `docker-compose.yml` 默认限制 `CARGO_BUILD_JOBS=1` 与 `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1`（GHCR CI 保持 `4` 并发），并在编译前校验 `/proc/meminfo` 可用内存，低于 `MIN_BUILD_MEM_MB`（默认 `2048` MiB）直接报 `[OOM]` 拒绝硬编。
- **失败原因分类日志与 JSON 字段**：日志与 stdout JSON（新增 `error_class` 字段与 `[分类]` 前缀）明确区分 `OOM`（含 `SIGKILL`/退出码 `137` 与内存预检不足，不再误报超时）、`网络`、`校验`、`权限`、`超时`、`配置`、`取消`；运维从旧脚本切换至镜像模式的确切步骤见 [hub-deploy.md](hub-deploy.md#从旧版编译模式升级到默认镜像模式运维确切步骤)。

## 换服务器完整迁移向导与客户端更换 Hub 地址（需同步升级 Hub）

- **Hub 同步升级要求（Schema v8 · `hub_migration`）**：使用整站迁移向导前，请先将旧 Hub 升级至包含 `hub_migration` 能力的镜像（启动自动备份 `hub.db.pre-v8-*.bak`），并用同一提交的 GHCR 镜像在新服务器启动全新空白 Hub，再升级桌面端；仅使用客户端「更换中心地址」时兼容旧版 Hub 的 `team_id` 校验，完整迁移向导需新旧 Hub 均具备 `hub_migration`。
- **旧 Hub 一键冻结与加密迁移包（`.dpmig`）**：超级管理员可一键只读冻结旧中心（业务写入与飞书回调统一返回 `423 Locked` 防双写，同时断开旧中心飞书 WebSocket 长连接防双机器人）并生成 Argon2id + XChaCha20-Poly1305 加密迁移包，完整覆盖团队元数据、成员账号与密码哈希、项目/权限/环境分支、共享知识库、协作胶囊与全部加密附件对象（含 >256 KiB 磁盘大附件）、共享中心全部条目/版本/文件与审计日志、飞书加密配置/绑定/卡片及多端备份密钥材料，附 5 项 SHA-256 完整性哈希与全量条目计数清单，显式标注不迁移/自动重置项。
- **空白新 Hub 隔离校验导入、飞书切连与失败回滚**：新中心先在隔离暂存库校验 5 项哈希、逐项条目计数及飞书/备份密文解密能力，通过后原子恢复磁盘附件、`.hub-secret.key` 与 SQLite 主库、清空旧令牌并在新中心自动重连飞书长连接；校验失败零污染新中心，旧中心支持一键回滚解冻继续服务并重连飞书。
- **客户端更换 Hub 地址与成员迁移引导**：「团队管理」页「团队中心地址」卡片、右上角菜单、迁移冻结/封存顶栏横幅与离线重连页均支持测试连接与 `team_id` 一致性校验（不一致硬拦截防连错团队），支持原地切换地址并一步重新登录/同步（保留本机目录绑定与历史任务）；迁移完成自动生成可复制的 Markdown 迁移报告与成员切换通知。运维 GHCR 镜像部署与完整步骤见 [hub-deploy.md](hub-deploy.md#8-换服务器完整迁移ghcr-镜像部署与迁移向导)。

## [0.2.62](https://github.com/Timonx-xx/miaomo/releases/tag/v0.2.62-v2-rust.74801253) · 2026-12-25

- Windows x64 桌面新增「团队 → 备份」。管理员可设置口令、保存恢复文件、初始化、生成快照和执行只读解密演练。在线成员端定期拉取并校验加密副本，状态卡按最新快照近 24 小时回执统计成员和份数。
- 运维需[先更新 Hub](hub-deploy.md#7-多端备份上线与回滚)，确认健康接口声明 `replica_backup`，再分批更新桌面。自动化测试覆盖临时 Hub 和本地副本，未做生产团队多端及整机恢复验收。

## 已发布功能汇总

- 共享中心支持[预览安装、版本钉住、卸载与本机记录](store-install.md)。新增产品目录映射、规则遮蔽和同名技能检查，MCP 变量写入系统凭据库。请同步更新 Hub 程序以支持扩展的 Agent 范围，Schema 仍为 v7。
- 团队、项目、知识库、飞书、共享中心、设置、概览和新任务页精简常驻说明。离线、权限、未绑定和更新失败仍有醒目提示。
- Agent 设置与首装引导可复制安装和登录指引。内置命令支持确认后在 macOS 终端或 Windows PowerShell 中执行，结束后自动扫描和探测。没有适配当前平台的固定命令时仅提供复制。
- 共享中心新增独立 JSON 配置文件导入。上架、发版、回滚和恢复上架的警告确认均绑定内容摘要，Hub 写入前复扫，读取历史版本时核对清单与文件哈希。请同步更新 Hub，旧版 v7 服务端没有确认摘要校验。
- 共享中心上架改进（**先升级 Hub 到 Schema v7，再升级桌面端**）：
  - 上架弹窗分「填写内容」「预览并确认」两步，预览列出每个文件的新增、修改、删除和差异；缺少必填项时写明还差什么。
  - 可从本机导入：扫描 Claude、Codex、Gemini 用户目录与所选项目的规则、技能和 MCP，勾选后逐条上架；只读，本机路径不上传。手动填写保留。
  - 支持上架 MCP 模板：只有命令、地址与变量名，没有填值的地方；从本机导入时，变量、请求头、参数和地址里的密钥会在读取时去掉。
  - 上架前做安全扫描，团队中心收到后再扫一次：密钥、脚本里的高危命令和不可见控制字符直接拦截，IP、设备标识、提示词注入等须确认后才能发布。扫描只匹配已知模式，不代表内容安全。
  - 条目详情新增「历史版本」（发布者、内容哈希、扫描结论、逐版改动、回滚）与「操作记录」；列表新增「我的上架」「安装记录」视图和审计日志入口。回滚会把旧内容作为新版本发布，历史不删改。安装记录只存本机，不统计安装人数。
  - 管理员入口「未加入项目的条目」改名为「下架其他项目的条目」，并说明能看到什么、能做什么。
- 新增全局搜索面板（⌘K / Ctrl+K 或左栏搜索图标）：一次搜索任务、协作胶囊、飞书待处理、知识库全文与共享中心，可按项目、Agent、环境、状态、时间、胶囊类别筛选，只看与我相关或包含已归档；右侧预览分支与合并状态、增删行数，可直接打开或分叉。原侧栏筛选框保留，入口移到任务列表标题旁。
- 修复飞书黄灯误亮：飞书里已完成、已解决、已勾选或已删除（含整张子表被删）的条目，以及已移除项目的条目不再算待处理，存量随本次升级一并收起，可在飞书页「飞书已完结」查看。灯旁显示条数，悬停写明来源文档；点灯在搜索面板逐条处理，点导航直达待处理列表。
- 修复更新后反复弹「首装就绪检查」：完成标记存入本机数据库，老用户自动补记，只有真首装或在设置里手动重新检查才显示。
- 修复启动时把 Agent 误报为未登录：探测超时或进程未就绪时显示「检测中」并自动重试，只有 CLI 明确回答未登录才提示登录；未就绪的结论不缓存，回到窗口会自动复检。
- 共享中心不可用时显示团队中心正在运行的版本、构建提交与缺少的能力，并以接口是否真的可用为准。Hub `/api/health` 新增 `schema`、`commit`，接口应答禁止中间层缓存；更新脚本会核对正在运行的程序，代码最新但容器没重建时不再报「已是最新」。
- 修复更新成功后仍弹「更新失败，已回滚」并把旧程序写回磁盘的问题：启动时以当前实际运行版本为准，已是目标版本就清除记录、绝不回滚；只有安装失败且仍在旧版时才恢复，恢复前先校验备份。取消「新版连续启动失败自动退回旧版」。更新相关界面的版本号只显示 `v0.2.x`，不再带旧分支后缀。
- **先升级 Hub，再升级桌面端（Hub Schema v6）**：团队角色改为超级管理员（唯一）、管理员、成员三层。任免与停用管理员、管理员邀请码和关闭团队仅限超级管理员；移交需本人验密、对方确认。升级时最早创建的已启用管理员成为超级管理员，未用完的管理员邀请码作废。
- 团队页新增「共享中心」：可上架规则与技能，选择通用或项目专属，支持发新版本、撤回、推荐和下架。专属条目仅项目成员可见，未加入的管理员只能凭标题与发布者下架。
- 团队页「更多操作」新增审计日志，记录成员、项目与共享中心的管理操作；普通成员只看到与自己相关的记录。
- 修复：管理员可通过离职轮换接口吊销超级管理员或其他管理员的设备，现按角色校验。
- 新任务页就绪行改为显示本地目录、当前分支与 Agent 状态，不再显示本机名；未绑定目录时显示「未绑定」并可直接绑定。
- 设置 →「Agent」每行直接显示规则、Skills、MCP 与冲突计数，点击徽标进入对应分区；冲突分区写明哪一方生效、另一方在哪里，并列出有冲突的项目。扫描只读，启停仍只保存在 DevPulse 本机。
- 设置 →「数据目录」重排，并新增「执行区目录」单独选择：更换只对新任务生效，已有任务不搬迁；全新安装优先使用非系统盘。
- 任务详情「更多操作」新增「分叉会话」：复制已结束的回合到新任务，沿用原项目、Agent 与模型，在基于原会话当前提交的新工作区里继续，标题加「（分叉）」。原会话不受影响，运行中也可分叉（只取已结束的回合）；未提交的改动不会带过来。Codex 使用原生分叉保留完整上下文，其他 Agent 随首条消息附带文字历史。
- 分栏宽度均可拖动：左侧栏（含任务列表）、会话主区（两侧把手，居中伸缩）、右侧信息 / 后台任务 / 改动面板、知识库条目列表与问答栏、分支列表、飞书文档列表、设置分类。宽度存本机，双击把手恢复默认，方向键微调；都有最小与最大宽度，窗口变窄时不会挤没主内容。
- 任务页新增「后台任务」面板：Agent 运行的命令与子智能体统一登记启动、结果、退出码和用时，顶部汇总，按运行中 / 已完成分组折叠，点开可看命令与实时输出，并可停止。右上角图层图标在它与会话信息之间切换。Claude 回合结束后仍在跑的后台命令会继续跟踪，不再随 10 分钟空闲回收中断。
- 桌面端界面整体换新：中性灰底与单一强调色，统一侧栏、任务行、状态灯、悬浮卡、新任务页、会话页、设置、菜单、弹窗、Toast 与加载态，深浅双主题同步；修复会话页需求栏被页头遮住的问题。规格与对照清单见 [design-system.md](design-system.md)。
- 团队全员完整加密副本、分级信封解密、签名哈希链与一键重建 Hub（R0–R3）：
  - **R0（完整加密快照三级信封生成分发校验）**：`devpulse-core` 新增纯 Rust 跨平台密码学原语（Ed25519/X25519/XChaCha20-Poly1305/HKDF/HMAC/Argon2id/JCS）、幂次桶填充双哈希 CAS、L1/L2/L3 三级信封、`SealedHubVault`（Sign-then-Encrypt + AAD）、`SnapshotBundleManifest`、四层完整性签名验真流水线、L0 反模式排除护栏与零明文 `LocalReplicaStore`；Hub 升级至 Schema v4（升级前自动物理备份 `hub.db.pre-v4-*.bak`）并新增 `/api/replica/{devices/register,keys,vault,snapshot/build,snapshot}`。
  - **R1（Shamir 法定人数 / 恢复主口令解封 L3 与一键重建 Hub）**：落地 GF(2^8) Shamir `M-of-N` 门限分片与托管端到端加密信封、256-bit CSPRNG 恢复主口令卡（强制 `Argon2id >= 256 MiB` 拒绝低熵弱口令）、`TeamEpochCertificate` 证书链、`dp-rebind://` 签名重绑口令与防回滚棘轮；Hub 新增空白实例专用 `/api/recovery/{status,init,import-blobs,import-events,finalize}`（原子恢复 `.hub-secret.key` 与飞书配置、签发 `epoch+1` 并退役旧 Hub 签名子钥、finalize 后永久锁定）、老设备 Ed25519 免密挑战归队 `/api/auth/device-{challenge,verify}`、防脑裂自锁围栏 `/api/replica/fencing-check` 与两类离职轮换核销 `/api/replica/offboard/rotate`。
  - **R2（签名事件日志哈希链增量同步与离线 DAG 合并）**：实现 `SignedReplicaEvent`（外置 `hub_receipt` 保障离线子链补推零改写）、`hub_bridge` 硬作用域白名单、因果 Merkle-DAG 确定性全序合并与撤权优先隔离审计、手动文档 LCA 整行三方合并、并发乐观认领 `merge_note` 楼层收敛与 `#H-pending-*` 正式号别名映射；Hub 新增 `/api/replica/{handshake,events,events/push,blobs/fetch,blobs/upload,state-manifest}` 与零业务字段盲化 SSE 事件 `replica.stream_updated`；桌面端补齐 `Online/Degraded/Rebinding` 三态与 `pending_signed_outbox`。
  - **R3（多设备同步二期共用底座、容量修剪与整机销毁演练门禁）**：抽离 `ReplicaTransport` 与 `PersonalSyncEngine`，个人多设备二期复用同一加密 CAS 内核支持 Git 私有密文仓（兼容读取一期 `SYNC_FORMAT=1`）与 Hub 盲中继 `/api/replica/personal/{push,pull}`（Hub 与管理员零明文可见）；落地 1 GiB 软配额 / 85% 水位 / 180 天已淘汰中间修订修剪器；固化五幕「Hub 整机销毁实战演练」全自动门禁测试（AC-1～AC-7）并更新部署、迁移与同步活文档。
- 飞书群聊提单默认入池、卡片按钮闭环、免绑定止损权限与多维表全周期异步回写（F1–F4）：
  - **F1 群聊分流与引用鉴权**：团队群聊只 `@机器人` 一律默认无主入待认领池并写入项目飞书多维表，绝不自动启动任何成员本机 Agent（支持自然表达 `@机器人 #项目名 问题描述`，未写项目按群级绑定/提单人最近项目/唯一活跃绑表非默认项目解析，永不落 `#default`）；`@机器人 @某成员` 废除未绑定回落发消息人逻辑，已绑多维表项目走定向待接手卡片；收紧团队版与个人版卡片引用回复身份白名单（无关路人拦截、非执行人不可提权改代码，未绑定原提单人可引用补充）。
  - **F2 卡片按钮闭环与免绑止损**：新增 `S1`–`S7c` 全周期卡片（`feishu_capsule_cards` + 不透明令牌表 `feishu_capsule_card_tokens` + `card_revision` 本地事务 CAS <5ms 返回、并发抢单单胜者 + 败者自动刷卡）；原提单人即使未绑定 DevPulse 账号亦可凭飞书 `open_id` 点击 `[取消提单]` / `[停止 / 取消]`，并在 `capsule_events` 留痕真实飞书名（告别「已注销成员」）；超 20KB 分析报告自动将旧卡转为无按钮导航头并把按钮锚点迁移至末片新卡；个人版 `allow_others=true` 下原发起同事可点击停止但不可点执行。
  - **F3 多维表异步回写 Outbox 与桌面端反向联动**：新增 `bitable_writeback_outbox` 覆盖认领/释放/补充/完成/取消五阶段异步回写（指数退避、同阶段合并、防乒乓保护窗口、单选列同义词自适应与 400 自动剥离状态列重试，补充说明严格插在 `[DevPulse:…]` 幂等标记前）；新建团队飞书源绑定默认开启 `writeback_enabled=true`；新增 `POST /api/capsules/{id}/release` 与桌面端「释放回待认领池」按钮，桌面端认领/释放/完成/删除均通过 `card_revision` CAS 反向更新飞书群卡片；桌面端删除飞书源待认领项改为软取消（`status=cancelled` + 多维表作废回写），2 分钟轮询绝不僵尸复活。
  - **Hub 迁移顺序**：`devpulse-hub` schema 版本升至 v3（启动前自动备份 `hub.db.pre-v3-<ms>.bak` 并支持失败回滚），团队部署**先升级 Hub，再升级桌面端**。详见 [feishu-docs.md](feishu-docs.md)。
- 分功能提交纪律与按模块拆分提交：
  - 派活基础提示词（`prompts/base.md`）内置精简版分功能提交纪律（每完成一个功能点单独提交、写清 Conventional Commits 功能摘要、不攒大提交），总 token 仍控制在 ≤ 380 上限内。
  - 任务完成时自动检查工作区未提交改动：跨多模块（≥ 2 个模块）或业务文件数超阈值（> 8 个）时追加 `commit_split_hint` 并在任务页顶部提示拆分提交；一键提交弹窗支持按目录/模块预分组展示、按组勾选或切入「按模块分批提交」模式顺序提交，每批独立生成对应变更记录并在有剩余改动时支持继续提交下一批。
  - 单提交跨多模块在弹窗、后端一键提交与 `pre-commit` 钩子中统一只提示不阻断。
- 提单与协作胶囊风险止漏及四阶段瘦身（P0-P4）：
  - **两项风险止漏**：Runner 新增 `env_guard` 对 PDS 只读中继与 Grafana/Loki MCP 强制按提单/胶囊目标环境对齐，禁止无环境省略参数默认查询生产（`prod`）日志，`test` 等非生产单据查询 `prod` 日志拦截（0 次穿透）；Hub SSE 与 `/api/events` 对胶囊事件按当前项目成员实时过滤（撤权立即失效，实时与重连回填均 0 泄漏），禁止无项目全员广播且总线仅传事件类型、项目、短码与更新时间（不含正文、标题、回复或 Patch）。
  - **四阶段瘦身与兼容迁移**：`CapsuleContext` 容器内升级至 `version=2`（兼容 `schema_version`），默认改为有仓代码指针（仓/分支/完整 SHA/≤20 关键文件 + 截断标记）、环境部署证据与同源免仓运维摘要（未验证建议显式标注），不再默认附带 `recent_commits` 历史串、内联 `diff.summary` 或完整任务结果全文；写入端规范化至 ≤2 KiB 目标并输出明确 `trim_notices`，超硬限拒绝且不静默丢弃验收要点；列表分页精简，历史 v1 记录只做无损读取投影不改库（`?include_legacy=1` 脱敏展示未知扩展）。接收端 `prepare_restore_with_context` 核验远端归属防同名异仓、支持浅克隆按精确 SHA 补取、严禁分支漂移静默替换；`kb_mcp` 支持同次任务补读去重。新增默认关闭的项目开关 `allow_unpushed_patch` 与加密限时未推送 Patch 附件（`/api/capsules/{id}/patch`，≤64 KiB、≤24h 且不超胶囊有效期、双端密钥/忽略/二进制/生成物扫描、仅指定有仓接收人、接收端只读校验预览不自动应用不送模型、撤销/过期即清）。任务结果拆分短结论与原文，新增所有者按需分页接口 `GET /api/feishu/dispatches/{id}/result` 与本机 `task_read_result_page`。
- 多分支环境知识快照与基础底座（P0+P1）：
  - **P0 基础底座**：Hub 新增 SQLite 1 写 4 读连接池；`kb_env_blobs_v1` 升级前先 `wal_checkpoint(TRUNCATE)` + `VACUUM INTO '<db>.bak-kb-env-v1'` 一致性备份，显式关外键单事务将旧词条与全部 `hub_kb_revisions` 正文统一抽入 `hub_kb_blobs` 去重并核对行数与 `PRAGMA foreign_key_check`（绝不清零修订历史），配 30 天墓碑清理、单篇 20 版保留与 1 小时孤儿 Blob GC；`GET /api/kb/entries` 支持 `<= 200` 游标分页（默认不含正文）+ `POST /api/kb/blobs/batch`（`<= 50` 哈希 / `<= 4 MiB` + 成员权限隔离），拉取中断 0 误删本地既有镜像；新建 `devpulse-core::sanitize` 多行 PEM / 短密码 DSN & KV / JWT 专用脱敏管线；收紧 H4 隐私口径，未加入私有项目的团队管理员访问/删除其知识库与环境配置一律返回 `403`。
  - **P1 环境分支快照**：新增 `hub_project_env_branches` 与项目级映射管理接口（`GET/PUT /api/projects/{id}/envs`、`POST .../envs/guess`、`DELETE .../envs/{env_key}`），自动猜测分支仅落 `candidate` 候选、管理员确认后激活并原子迁入旧单快照；单分支或未启用映射保持单快照且隐藏切换器；启用映射后 `POST /api/kb/sync` 拒绝旧版无分支客户端（`426 Upgrade Required`）并以 `mapping_version + expected_head -> new_head` CAS 原子防倒退（`409` 冲突，时间戳仅作展示不死锁，非快进强推跳过并支持管理员 `force_reset`）；`env_key` 贯穿同环境清理、游标查询、`_shared` / `envs/<env_key>` 本地镜像、搜索、问答与缓存键；知识库页为多环境项目（含免仓库成员）提供环境切换器，「团队 → 项目」新增「环境分支」配置弹窗。
- 设置 →「关于」更新设置修正：更新源固定为 `Timonx-xx/devpulse`（仅只读展示，移除仓库输入框与保存/恢复默认按钮）；「接收预发布版本」默认关闭并将老配置中已开启的旧键重置为关闭，仅用户手动开启后生效；正式版通道优先读取 `/releases/latest` 元信息并保留 `releases/latest/download/latest.json` 直连兜底，确保正式版 Release（含带 `-v2-rust.<sha>` 后缀标签）默认可检出且不被误标为「预发布」。
- 设置 →「连接器」改造为自定义模式：移除 PDS / Grafana / Apifox 等预设卡片，改为空状态 +「添加连接器」入口；支持自定义 MCP 服务地址（HTTP）与本地命令（Stdio）、无鉴权 / 环境变量名 / 系统凭据库令牌及适用项目范围，添加保存后进入列表并支持编辑、启停、删除与测试连接；已有已配置的旧版 PDS / Grafana 自动迁移为自定义条目继续可用，未配置的旧预设不再显示；派活按需挂载与输出限流逻辑不变。
- 左栏任务列表可在「按状态」与「按项目」分组间切换：项目组显示任务数与运行中数，可折叠，本地与团队的同一项目归为一组并标注徽标，无项目任务归入「未关联项目」；分组方式与折叠状态会记住，个人与团队空间通用。
- 大知识库（700+ 篇）文档库与健康度新增前后端异步缓存、单次快速首屏与分批保鲜进度条（先展示已有数据，后台同步镜像与校验保鲜）；设置页 pre-commit 钩子列表复用统一项目去重逻辑并展示「本地 / 团队」徽标；设置页重开默认回到首项「外观与常规」。
- 个人空间补齐左栏「本机快照」入口与任务顶栏/菜单「快照」创建入口；创建胶囊预览正确识别已绑定团队仓库不再误报「本机未绑定该仓库」；输入框底栏右侧固定分组防发送按钮挤换行，并缓存预热 Agent 模型列表消除切换 Antigravity 时的「正在读取」闪烁。
- 同一项目的本地登记与团队项目自动归并，任务、飞书绑定与本机目录都会保留；各处项目选择器只显示一项，并标注「本地」「团队」。
- 团队项目卡片完整显示本地代码目录与仓库地址，点击即可复制；飞书文档页修复页签错位、筛选栏不对齐与窄窗口重叠。
- 飞书群提单与需求确认会保存写入进度，连接中断后可通过原请求找回多维表记录。详见[重试说明](feishu-docs.md)。
- 派活提示词增加输出纪律：结论先行，日志只贴关键行，Diff 先看 `--stat`，测试只报失败项，不复述大段代码。
- PDS 等连接器的 `tools/call` 成功结果默认限制约 2000 token；列表截断时注明总条数与缩小范围的方式，错误信息与 `tools/list` 不截断。见 [pds-mcp.md](pds-mcp.md)。
- 全 Rust 核心架构：core / runner / hub / Tauri 桌面壳 + React UI。
- 单人派活闭环：codex app-server 多轮、纠偏、审批、步骤流、Diff 审阅、临时会话。
- 任务栏分桶、系统通知、概览页。
- 自托管团队中心：账号、邀请码、通讯录、#H 胶囊接力、团队任务动态。
- Git 面板：提交图、分支、合并（撤销点 + 合并前钩子）、fetch/pull/push。
- docs 强建议：项目百科、docs 骨架生成、内置 git/文档规范提示词。
- Windows NSIS 安装包（未签名）。
- GitHub 私有仓多设备异步同步：增量游标、确定性冲突合并、公开仓拦截，附配置教程。
- 桌面 UI 重做：深浅双主题（默认跟随系统，可在设置切换）、自绘图标；左栏 288 可拖可收、窄窗自动让位；悬浮输入框；全部页面统一视觉。
- 概览重做：实时（待处理可直接审批、链路拓扑、进行中与最近完成）、用量（任务、回合、时长、近一年热力图）、额度。
- 项目百科升级为项目知识库：全文检索、分类与标签、决策 / 架构 / 踩坑 / 契约模板、站内编辑、派活时附带相关条目、关联代码改动后标记待更新。约定见 [knowledge-base.md](knowledge-base.md)。
- 模型改为列表选择：从 codex 拉取可用模型与各自支持的推理强度，默认值以 codex 配置为准；新任务、会话与设置页共用，下一回合即生效。
- 任务与会话可带图片和文件附件：选择、拖放、粘贴，最多 10 个。
- 记录每回合 Token（输入、缓存、输出、推理），用量页可按任务或 Token 查看，并按模型汇总；本版本之前的回合没有记录。
- 额度页显示 codex 官方限额的已用比例、重置时间与套餐。
- 链路图重做：我 → 本机 codex → 项目为执行主线，团队中心与同步仓为状态支线；执行中有慢速流光沿连线滑过，请求确认、回合结束与同步完成时各有一次提示，遵循系统“减弱动态效果”。
- 代码与分支页重做：会话分支分组折叠并默认不进提交图，提交按日期分组，详情在侧栏查看；优化获取/拉取/推送等操作反馈（按钮内加载动画与「…中」提示、顶部操作状态条显示进行中步骤与用时、完成后展示具体更新提交/分支明细、失败归因与一键重试，切页后状态保留）。
- 设置页重做：按外观、执行引擎、规范与知识库、项目、多设备同步、关于分类。
- 协作胶囊升级为左栏一级入口「协作胶囊」（任务页顶栏亦提供「胶囊」直达按钮），支持单人零中心模式本机快照（`#L-xx`）与团队中心模式（`#H-xx`）双态使用：自动采集项目、分支、最近提交、改动文件清单与限长 Diff 摘要（自动跳过 `.env`/私钥/凭据文件）及任务上下文，卡片化展示，并支持一键基于隔离工作区恢复现场继续派活与复制结构化 Markdown。
- 飞书文档绑定（个人版先行、团队版预留）：设置页支持填写飞书自建应用 App ID/Secret（独立 Encrypt-then-MAC 加密存储，不落 SQLite 与明文日志）与本地 OAuth 身份绑定；侧栏新增「飞书文档」页支持按项目绑定多维表（自动枚举全部子表并可切换/聚合、条目按子表分组）/云文档/电子表格/知识库链接、本地定时轮询感知评论/`@提及`（自动解析 `ou_` 为真实人名并按绑定 `open_id` 精准筛选 `@我`）与条目变更、条目卡片展示所属子表/状态/跟进人并一键带完整上下文转 DevPulse 任务、自动同步正文进项目知识库 `docs/feishu/`；Hub 预留中心事件回调（含挑战与验签幂等）与成员 OAuth 绑定接口。指南见 [feishu-docs.md](feishu-docs.md)。
- 任务栏条目显示处理 agent（按实际执行引擎与模型）；悬停或 Tab 聚焦时出现任务卡片：标题、状态、项目、agent 与模型、分支、相对基线的改动统计、最近提交。在其他设备上执行的任务不显示改动与提交。
- 知识库多目录索引、`.ai`/`docs` 骨架开关与数据目录可配置迁移：自动发现项目根 `docs/` 与根/子项目 `.ai/`，实行分层派活权重（`AGENT_RULES`/`sop` 高权重注入、变更流水降权、历史快照只检索）；支持设置开关控制新项目/无目录时自动补齐 `.ai`（规则入口+SOP 模板）与 `docs` 骨架；设置页新增「数据目录」支持自定义保存位置、Windows C 盘提示、SQLite `VACUUM INTO` 一致迁移、库内路径改写、`git worktree repair` 与热切换。
- 知识库列表与分栏优化：分类「契约」改名「接口」；筛选分为类型页签与可多选的属性开关（派活必读 / 需复核 / 仅供检索）两层；显示名统一为规范 / 操作规程 / 接口 / 参考文档 / 故障复盘，数据键不变；列表可按分类 / 目录 / 接口模块分组并折叠，状态按项目记住；接口条目显示方法色标、名称、完整路径与所属模块；条目列表与问答面板可拖拽调宽，双击恢复默认。
- Hub Docker 部署与团队页重做：新增多阶段 `Dockerfile`、`docker-compose.yml`（7878 端口、`/data` 命名卷、`--healthcheck` 与 `SIGTERM` 优雅退出）及教程 [hub-deploy.md](hub-deploy.md)；Hub 补齐成员永久注销（`DELETE /api/members/{id}`）与邀请码作废（`DELETE /api/invites/{code}` / `POST /api/invites/{code}/revoke`、`invites.revoked_at` 兼容迁移与完整状态列表）；桌面端「团队管理」页重做信息架构（顶部讲清三种用法：单人不用连 / 加入已有团队 / 自己部署中心，部署 3 步指引含 Docker/裸机/源码一键复制命令与内嵌初始化管理员），已连接态提供独立「邀请码」管理区（按角色/次数/有效期生成、状态筛选、一键复制给同事的邀请文案与随时作废）及通讯录成员注销/角色/停用/强制下线管理，全量大白话文案并适配深浅双主题。
- 设置页「PDS MCP」改为「连接器」列表，PDS 为首个连接器；团队管理顶栏只留 项目 / 通讯录 / 邀请码 / 飞书 / 动态 页签与连接状态，连接其他团队、断开、退出、关闭收进右上角菜单。
- PDS MCP 可选只读数据源插件：PDS 降级为可选 MCP 插件且不参与登录鉴权，做成默认关闭开关；开启后仅需填写 PDS 地址、环境变量名（令牌统一走系统环境变量不落盘，附一键打开系统环境变量设置与变量名/值/命令复制助手）并选择启用项目，派活时仅对已启用项目按线程注入 `config.mcp_servers.pds`（只读优先自动过滤写工具），未启用项目与临时会话零注入。契约见 [pds-mcp.md](pds-mcp.md)。
- App 内更新：启动时自动检查 GitHub Release（仓库地址可配置，默认 `Timonx-xx/devpulse`，支持预发布开关），发现新版顶部横幅提示并支持查看更新说明、一键流式下载、SHA-256 校验与启动安装/替换更新；「设置 → 关于」展示当前版本（含构建提交/标签）、更新状态、检查更新按钮与更新源配置。
- 团队版飞书 Hub 在线配置：移除 Hub 飞书环境变量依赖，新增管理员接口 `GET/PUT/DELETE /api/feishu/config`，将 App ID 及 Encrypt-then-MAC 加密后的 App Secret / Verification Token / Encrypt Key 安全存入 Hub 数据库 `feishu_config`（主密钥落 `.hub-secret.key` 0600，绝不回显明文、实时生效）；桌面端在「团队 → 飞书配置」与「设置 → 飞书文档」提供管理员配置表单、单项清除/清空及一键复制事件订阅回调地址与 OAuth 重定向地址。
- 多 Agent 支持（参考 Hermesh 21 内置 + 原生 Codex/Claude/Grok + 统一 ACP 驱动）：新增 `devpulse-runner::agents`（含 `codex`、`claude`、`antigravity`、`gemini`、`grok`、`opencode`、`cursor`、`copilot`、`goose`、`cline`、`kilo`、`amp`、`kiro`、`qwen`、`kimi`、`deepseek`、`droid`、`auggie`、`codebuddy`、`junie`、`aider` 共 21 个内置 Agent 及自定义 ACP/CLI 扩展）；增强登录 Shell PATH 与常见安装目录并发扫描发现、单 Agent 连通探测与模型目录动态拉取（支持 Codex `model/list`、ACP `availableModels`/`configOptions` 与 `grok models`）；设置页「执行引擎」支持扫描发现、一键启用/配置多个 Agent 与添加自定义 Agent；新任务页与会话页均支持自由切换 Agent 与模型（会话内切换保留同一工作区新建 Agent 会话）。
- Agent 版本管理与一键升级：新增 `devpulse-runner::agents::version` 与 Tauri 命令 `agents_check_versions` / `agent_upgrade`；设置页「Agent」自动展示各已安装 Agent 的本机版本、上游最新版本（覆盖 npm Registry、Anthropic 官方发布、GitHub Releases、PyPI 与 Homebrew）、是否有更新状态及来源链接，并按本机实际安装方式支持安全一键升级（升级前校验活跃回合与并发锁、停止空闲常驻进程，升级后自动重扫版本并可展开查看日志）。
- 飞书派活（扫码建应用 + 长连接收事件 + 卡片回消息）：新增共享协议 crate `devpulse-feishu`，实现飞书设备流扫码一步创建自建应用（最小权限 `addons` gzip+base64url 打包、本地离线 SVG 二维码、飞书/Lark 自动跟随）、纯 Rust `pbbp2.Frame` Protobuf 编解码与 WebSocket 长连接（心跳动态调参、分片重组、`biz_rt` 回执与卡片回调 toast）、卡片 JSON 2.0（`update_multi: true`、20KB 代码块围栏安全分片）与 IM API 错误码分流；个人版支持本机直连长连接、手动 6 位 `pair` 认领码、群聊 `@机器人`/引用回复与单聊派活（`#项目名`、`/new`、`/stop`、`/projects`、`/tasks`）、`GLANCE`（👀）受理与原位审批卡片；团队版由 `devpulse-hub` 维护中心长连接（管理员扫码建应用或开关启用，免公网回调 URL），按 `feishu_member_bindings` 路由到成员在线桌面端本地原子领取执行并回传结果/审批卡片，严守代码不离机红线。指南见 [feishu-docs.md](feishu-docs.md)。
- 非开发免仓库绑项目（拆开团队项目与本地检出）：新增 `WorkspaceMode::EmptyDir` 与 `Store::unbind_project_checkout` / `unbind_project_path`，团队空间项目不再强制要求本地 Git 仓库；加入团队后可直接选用中心团队项目发起任务/提单（Hub `POST /api/capsules` 新增直投项目待认领池 `to_user: null`）、看待认领池、查共享知识库与飞书文档；本地代码目录绑定下沉为「高级：开发人员可选」项并支持随时解绑；免仓库模式下任务在 `<data_dir>/workspaces/<task_id>` 本地空工作区运行、附件直接存放在空工作区 `attachments/` 内，Agent 依托团队共享知识库（`@team`/`@hub`）、项目飞书镜像（`<data_dir>/project-kb/<project_id>`）与项目级 Apifox 摘要完成粗定位与分析，全面优化新任务、团队、协作胶囊、共享知识库、飞书、代码与分支及设置页文案。
- 会话自动归档与工作区安全释放/恢复：新增 `devpulse-runner::auto_archive` 与桌面端低频巡检循环，完成/闲置满设定天数（默认 7 天，可在「设置 → 外观与常规」开关并调整 1～365 天）且工作区干净的本地会话自动归档并释放隔离 `worktree`，Git 分支完整保留并在取消归档或继续派活时自动重建恢复；有未提交改动（含未跟踪文件或进行中的合并/变基）、运行中（含等待审批）、已置顶或处于游离 HEAD 的会话永不自动归档；设置页实时展示归档前列表（待归档、即将到期、受保护及原因），支持单条置顶保护与手动立即归档。
- 项目历史按端时间线与演进记录总结：新增 `devpulse-runner::history`、`knowledge::write_generated_doc`、`KbQaService::start_custom` 与桌面端「项目知识库 → 项目历史」视图；支持顶层与子项目目录（如 `code/frontend-user`、`code/frontend-admin`、`backend`）多端自动探测与本机手动端/路径映射、按最长改动路径前缀归端与跨端多端共显、版本标签/里程碑/普通提交分级、按月/按天分组与大仓库增量分页读取，以及一键复用本机只读 Agent（或免 Agent 直接生成）将演进记录写入知识库「参考文档（`guide`）」分类。
- 飞书绑定引导补全：个人版与团队版飞书绑定页共用 `FeishuBindGuide`，绑定完成后展示明确三步下一步清单（① 前往开放平台将可用范围改为全部成员/指定部门并发布版本，附按 `app_id` 生成的飞书/Lark 直达链接与复制按钮；② 把机器人拉入群；③ 群里 `@机器人` 测试），同步更新扫码首条欢迎卡片；`devpulse-feishu` 识别拉群/发消息/可用范围受限错误码（含 `230002`、`230006`、`230013`、`230027`、`230028`、`232025`、`99991672` 等）并在 `BotStatusSnapshot` 记录 `last_send_error`，失败时直指疑似可用范围未开放并给开放平台直达链接。
- 项目历史修复与增强：修复共享知识库/团队项目点击「查看 Diff」报「未知仓库目标」问题（统一按 `project:<id>` 并兼容本地/团队项目 ID 与 `hub_project_id` 解析绑定的本地 Git 代码目录，未绑定/目录缺失/非 Git 仓库/缺提交时均给出明确可操作提示）；补全提交人邮箱展示（悬停显示邮箱、展开区完整显示与一键按人筛选）及分支级提交人筛选下拉；为「跨端重要特性」等全部里程碑/版本标签新增悬停判定依据说明（含具体命中的类型/端/文件数等），并在「端映射」旁提供「判定规则」弹窗查看全部 7 条判定标准。
- 知识库健康度看板与文案修正：新增 `devpulse-runner::kb_health` 与「项目知识库 → 健康度」视图，展示分类数量、需复核占比、无文档模块、引用排行与超长文档预警，只统计文档；协作胶囊「认领并派活」改名「认领并让 Agent 开工」；Agent 页的 CLI 路径不再显示 Windows `\\?\` 前缀。
- 连接器新增 Grafana / Loki 只读日志：设置 →「连接器」新增 Grafana / Loki 卡片（默认关闭），地址与只读令牌统一存于操作系统凭据库（macOS 系统钥匙串 / Windows 凭据管理器 / Linux 系统密钥环，绝不落明文、不降级明文文件、不写入 SQLite），支持测试连接自动枚举 Loki 数据源（兼容只读 Viewer 令牌 403 回退 `/api/frontend/settings`）与选择数据源；派活时按 L2 按需检索口径向 Codex / ACP / Claude 挂载本机回环只读 MCP（`loki_list_labels` / `loki_label_values` / `loki_query_logs`），严格限条数、时间窗与 Token 预算，绝不预塞日志到上下文。契约见 [grafana-loki.md](grafana-loki.md)。
- 一键提交流程与双轨 Git `pre-commit` 钩子：新增 `devpulse-runner::commit_flow`、`hooks`、轻量 CLI `devpulse-hook`（及桌面端 `--git-hook` 回退）与 `CommitDialog` / `PushConfirmDialog`。支持从任务改动面板（含 worktree 与 direct in-place）与「代码与分支」一键提交，提交与推送严格分离：提交前展示改动清单、diff 统计与单文件 diff，默认排除 `.env`/私钥/凭据类敏感文件并醒目告警（同时自动移出误暂存的敏感文件），基于端映射、任务标题与 diff 摘要自动生成 Conventional Commits 提交信息（允许人工修改），并按端归档变更记录至 `.ai/changes/<end>/YYYY-MM.md`（或子项目 `<end>/.ai/changes/YYYY-MM.md`，跨端归档至 `cross-end`，无目录则自动按知识库骨架创建）随同一次提交入库并触发知识库索引刷新；提交后独立「推送」按钮推送前确认远端与分支并硬禁止 force push。双轨钩子支持一键安装 `.githooks/pre-commit` + `core.hooksPath`（不覆盖已有钩子，自动链式调用 `.githooks/pre-commit.user`、原 `core.hooksPath` 或 `.git/hooks/*` 并透传其他钩子，严格 LF + POSIX `sh` 兼容 Windows Git Bash），CLI/IDE/Agent 任意入口提交均共用同一生成/去重与琐碎提交跳过逻辑（合并/变基/回滚、纯格式/空白、仅记录/锁文件自动跳过），生成失败仅报警不阻断提交；Hub `team_meta` 新增 `require_commit_hook` 团队强制策略（`GET/PUT /api/team`），管理员设强制后成员不可关闭，个人项目可在「设置 → 规范与知识库」自由开关并查看状态。
- 需求流程①拆解分发闭环：支持本地文件（`.md/.txt/.docx/.html/.json/.yaml/.csv`）与飞书文档导入到本机内存，复用本机只读 Agent（Codex / Claude Code / OpenCode / Gemini CLI）或免 Agent 快速结构拆解为带编号、标题、验收标准、原文溯源与建议端/模块的标准条目（拆解全程在本机执行，原文与代码不上传 Hub）；提供「人工确认闸」支持逐条编辑、增删、重排与多选合并（未确认绝不落库、不写多维表、不分发胶囊）；确认后可选写入飞书多维表并原子映射为 Hub 定向胶囊或项目待认领池（个人模式落本机 SQLite 迁移 0009 并支持个人多维表写入与一键转任务），认领/接手/完成自动双向回写飞书状态（处理中 / 待验收）并支持手动重试回写；桌面端在「飞书文档」、「团队 → 项目」与「项目知识库」均提供入口并实时展示 5 步流程与已分发批次状态。
- 胶囊接力节流与按需分页增量 Diff（TS-06）：`capsule::build_restore_prompt` 在精确命中提交且发送端无未提交改动时不再预塞内联 Diff 正文，仅附结构化摘要与改动文件清单，并在发送端含未提交改动或未命中提交时保留限长 Diff 摘要；新增 `capsule::read_incremental_diff` 与 `devpulse_kb` 只读 MCP 工具 `read_incremental_diff`（支持 `stat_only`、提交区间 `base_ref..head_ref` 与工作区对比，按行数/字符/Token 三重硬限分页并跳过敏感文件与路径穿越）。
- 需求流程②（偏离检测完整闭环）：新增 `devpulse-core::drift` + 迁移 `0010`（`task_requirement_links`、`task_drift_reports`）、`devpulse-runner::drift`、`devpulse-hub` 项目级 `drift_policy`（仅管理员可设强制阻断）及桌面端完整 UI；支持任务关联需求条目、验收标准、允许/禁止路径与基线文档 SHA-256 哈希（无缝直连需求流程①已确认拆解条目、项目知识库需求拆解文档、飞书需求或手动填写）；提交前与合并前执行三大确定性检查（需求单号、改动路径越界、基线哈希变化）+ 复用只读多 Agent 沙箱的 AI Diff 审计（逐条输出符合/偏离/无法判断与代码证据）；偏离时引导走需求变更流程生成 `docs/changes/cr-drift-*.md` 草稿更新基线，默认需勾选确认不静默放行也不硬阻断，管理员设强制时前后端双门禁阻断；报告同步沉淀至任务界面步骤流与知识库演进记录 `docs/guides/evolution-drift.md`。
