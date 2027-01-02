<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="apps/desktop/src/brand/dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="apps/desktop/src/brand/light.svg">
  <img alt="Miaomo" src="apps/desktop/src/brand/light.svg" width="76" height="76">
</picture>

# Miaomo


本地优先的桌面研发工作台：给编码 Agent 派活、认领提单、拆解需求、交接工作。

**简体中文** · [English](README.en.md) · [新手图文入门手册](https://timonx-xx.github.io/miaomo/) · [下载最新版本](https://github.com/Timonx-xx/miaomo/releases/latest) · [变更记录](CHANGELOG.md)

[![CI](https://github.com/Timonx-xx/miaomo/actions/workflows/ci.yml/badge.svg)](https://github.com/Timonx-xx/miaomo/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Timonx-xx/miaomo?label=%E6%9C%80%E6%96%B0%E7%89%88%E6%9C%AC)](https://github.com/Timonx-xx/miaomo/releases/latest)

</div>

## 多 Bot 群聊

在「群聊」邀请已绑定的 Bot，群名右侧叠放显示参与 Bot 官方品牌图标（覆盖 Doubao、Grok、HermesAgent、MiniMax、Muse、OpenClaw、Zhipu 等），指定主 Bot（未 `@` 发消息默认由主 Bot 回复，输入 `@` 可呼出快捷菜单选 Bot），支持圆桌讨论以及列表右键/顶栏归档与删除。互相点名默认 2 轮，可按群设置。群聊始终归个人所有，其他成员和管理员无权查看。普通成员可绑定 Bot，默认勾选当前团队中本人有权访问的本机项目。明确授权后才会打开任务草稿。本机群可离线使用，跨设备群需要 Hub Schema 15（连接旧版 Hub 时会给出明确升级提示并可一键切回本机群聊）。详见[群聊图文手册](docs/rooms.md)。

## 私人绑定 Bot 与轻量标准插件

- **私人绑定 Bot（三步绑定、配对自动带通知、真实连通校验、默认 `0600` 文件凭据、权限隔离与代审批）**：在「设置 → Bot」点 **「连接 Bot」** 按三步闭环完成接入：① 设定**项目白名单**、是否允许本机开任务、**允许调用的本机 Agent 白名单**与**审批严格度**（强制独立 worktree）；② 一键复制**发给 Bot 的接入指令**或**终端配对命令**（支持 macOS / Linux 与 Windows PowerShell 切换；Windows 桌面端会自动安装 `miaomo-bot` 到 `%LOCALAPPDATA%\miaomo-bot` 并写入用户 PATH，未安装时亦可在「设置 → Bot」一键安装；Bot 可通过 `--wake-url` 或 `MIAOMO_WAKE_URL` 随配对自动携带通知配置，实时等待握手，取消即清零不留僵尸）；③ 手动输入 Bot 端返回的 **6 位确认码**（桌面绝不代填防盲点，Hub v2 先远端确认授权再落库；随配对附带的通知配置核验后自动启用）并执行**真实连通校验**——严格区分「待首次连通 / 已连通 / 连接异常」，支持一键「验证连接」。已绑定卡片顶层提供极简 **「唤醒配置」** 入口，默认只需填 Webhook 地址即可保存（签名密钥自动生成/沿用、本机/内网/Tailscale 地址自动识别），密钥、Authorization 头、角色过滤、内网开关、30 分钟一次性网页配置链接（本机网关与 Hub HTTPS 均支持，CLI 亦支持 `miaomo-bot wake --link`）与唤醒历史全部折叠在高级区。已授权 Bot 可在白名单项目内通过 `miaomo-bot remote start / answer / steer / approvals / approve` 发起、纠偏与代审批（不再限制单 Bot 或全局并发任务数；`remote start --title` 与远程 MCP `start_task` 支持独立标题字段，留空自动提取标题并去除模型/Agent 前缀）：默认工作区内常规操作自动放行免打扰，递归删除、提权、`git push` / `reset --hard`、越界与敏感路径写入等危险操作强制桌面确认并硬拒绝 Bot 代批准；严格模式下常规操作可由 Bot 代审且「本会话允许」会粘住本会话后续常规操作；回合结束若检测到未完成步骤或提前收尾会自动拦截标为「未闭环」而非误报已完成（严格区分 HTTP `429` 限流、`403` 鉴权失效、透传业务报错与 CLI 未登录提示；待审批态严禁静默走 `turn/steer` 返回假成功，`remote approve` 或 `remote answer --decision ...` / 明确审批口令可真实解审并回传最新 `pending_approval` 状态）。凭据**默认采用 `0600` 文件存储**（`~/.miaomo-bot/profiles/` 与桌面端 `0600` 密钥文件，SSH/无头/后台常驻直读不卡钥匙串），已有系统钥匙串凭据自动透明迁移，亦支持 `miaomo-bot auth migrate` 显式迁移。单人默认本机直连零 Hub；登录 Hub 启用**双向加密邮局 v2**（Schema v13）后首台配对 1 次、其余电脑按本机白名单一键授权接入，支持离线目录/排队 `outbox`、6 态幂等 `ack/nack` 与 Wake 2.0。[配对、唤醒与命令示例](docs/private-bots.md)
- **远程使用（v0.2.170，需 Hub Schema v14）**：在一台电脑上管理自己其他电脑的 Agent；手机扫码后批准或拒绝任务请求；claude.ai 等客户端通过远程 MCP 派活。Bot 接入支持按品牌一键安装，Claude Code / Codex 可自动带入新消息，授权默认 30 天。[远程使用说明](docs/private-bots.md#8-远程使用)
- **轻量标准插件（`.mpkg`）**：在「设置 → 插件」导入签名插件包、填 HTTPS 地址直装，或开启开发者模式挂载本地目录免打包热重载，按需扩展 Agent 驱动、消息渠道（如钉钉/Webhook）、MCP 工具、外部知识库叠加层与任务钩子；Releases 同步提供 `miaomo-plugin` 预编译脚手架 CLI（Linux / Windows / macOS）。**单机使用无需 Hub；仅团队共享中心上架插件、风险联动停用与团队渠道托管需升级 Hub 至 Schema v12。**[10 分钟插件开发指南](docs/plugin-api.md)

## 下载与快速入口

| 你需要什么 | 直达入口 | 说明 |
| --- | --- | --- |
| **Windows 桌面安装包** | [前往 Releases 下载最新 x64 安装包](https://github.com/Timonx-xx/miaomo/releases/latest) | 下载 `Miaomo_<版本>_x64-setup.exe`，无需管理员权限 |
| **macOS 桌面安装包** | [前往 Releases 下载 Apple Silicon / Intel 安装包](https://github.com/Timonx-xx/miaomo/releases/latest) | M 系列芯片下载 `Miaomo_<版本>_aarch64.dmg`，Intel 芯片下载 `Miaomo_<版本>_x64.dmg`（需 macOS 13 以上）；首次打开需[手动放行一次](#在-macos-上安装) |
| **新手图文入门手册** | [在线阅读图文手册（含真实截图）](https://timonx-xx.github.io/miaomo/) | 面向零门槛同事：安装向导、连 Agent、飞书个人/成员/管理员三路径绑定、胶囊协作、需求拆解与偏离检测；桌面端「设置 → 关于」也可一键打开 |
| **Bot / 插件开发者 CLI** | [Releases 预编译二进制](https://github.com/Timonx-xx/miaomo/releases/latest) | 随版发布 `miaomo-bot-*`与 `miaomo-plugin-*`（Linux musl / macOS arm64 & x86_64 / Windows x64） |
| **团队中心（Hub，可选）** | [Releases 原生二进制](https://github.com/Timonx-xx/miaomo/releases/latest) · [部署指南](docs/hub-deploy.md) | 个人使用无需部署；团队支持免 Docker 静态二进制（`x86_64` / `aarch64`，包内含 `devpulse-hub` 与 `miaomo-hub` 软链）与 Docker / GHCR 镜像 |
| **版本更新记录** | [近期版本速览](CHANGELOG.md) · [完整变更明细](docs/CHANGELOG.md) | 团队升级请留意每版是否标注「先升 Hub 再升桌面端」 |

## 界面预览

> 以下截图均来自沙箱演示环境，人名、项目与群名均为虚构脱敏数据。

<table>
  <tr>
    <td colspan="2">
      <img src="docs/assets/widget-idle.png" alt="空闲时的猫咪" />
      <br /><sub><strong>空闲时的猫咪</strong>　空闲时，线条小猫趴着看爪边的蓝色毛线球。鼠标移近，它就抬头、翘起尾巴。点击「去派活」即可新建任务。</sub>
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <img src="docs/assets/desktop-widget.png" alt="小猫用前爪拨动品牌毛线球，浮云与吊牌分别显示任务进度、待审批、失败和完成未读" />
      <br /><sub><strong>桌面状态小组件（macOS + Windows）</strong>　看球上的标志就知道哪个 Agent 在工作。前爪拨球表示运行，抬头停球表示待审批。失败时球滚远，完成时球回到爪边。悬停定格，用「浮云」或「吊牌」查看进度，点击直达任务。</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/new-task-home-light.png" alt="新任务首页（浅色）：小猫玩毛线球主视觉与单层沉底输入舱" />
      <br /><sub><strong>新任务首页（浅色）</strong>：上半区延续桌面小组件形象的小猫玩毛线球主视觉展示项目路径与工作区模式，下半区单层沉底输入舱集成项目/分支、Agent/模型、赛马、高级选项与附件。</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/new-task-home-dark.png" alt="新任务首页（深色）：小猫玩毛线球主视觉与单层沉底输入舱" />
      <br /><sub><strong>新任务首页（深色）</strong>：中性深灰无蓝偏，去掉冗余续接列表，专注一次派活与多路同题赛马。</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/overview-notifications.png" alt="工作台概览、通知中心与侧栏状态灯" />
      <br /><sub><strong>工作台概览与通知中心</strong>：链路图串起设备、空间与项目；铃铛按时间分组列出任务结果与 <code>+/-</code> 代码行数。</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/task-analysis.png" alt="任务详情页与只读分析结论" />
      <br /><sub><strong>先只读分析，再动手改</strong>：任务在独立副本运行，右侧卡片列出分支与改动、飞书来源、执行环境和用量。</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/relay-plan.png" alt="新任务页的接力编排" />
      <br /><sub><strong>接力编排</strong>：一句话安排规划、执行、检查三棒，默认全自动，也可改为半自动。</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/relay-stop.png" alt="接力因越界改动停下" />
      <br /><sub><strong>有问题才停下</strong>：越界改动会被列出，可以只还原这些文件，或接受后继续。</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/race-compare.png" alt="同题赛马改动对比" />
      <br /><sub><strong>同题赛马</strong>：同一需求交给多个 Agent，逐文件对比改动，由你选定一个合并。</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/side-chat.png" alt="任务旁的边聊面板" />
      <br /><sub><strong>边聊</strong>：不打断主任务，在右侧只读提问，结论可带回主对话或转成新任务。</sub>
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <img src="docs/assets/usage-card.png" alt="Miaomo 用量分享页" />
      <br /><sub><strong>用量分享页</strong>：在用量页点「分享」，把本机 Token 用量导出成 5× 超清长图（默认 4400px 宽，项目名默认脱敏）。</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/capsules-pool.png" alt="协作胶囊详情、释放回待认领池与恢复任务" />
      <br /><sub><strong>协作胶囊接力与闭环</strong>：统一流转提单、认领、恢复隔离工作区、释放回待认领池、取消与沉淀知识词条。</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/requirement-drift.png" alt="需求偏离检测报告" />
      <br /><sub><strong>需求偏离检测</strong>：提交/合并前自动做确定性路径与基线哈希检查 + AI 只读 Diff 审计，逐条给出代码证据。</sub>
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <img src="docs/assets/capsules-collab.png" alt="协作需求列表与子任务进度" />
      <br /><sub><strong>一条群消息分给多人</strong>：飞书群里 @ 多位成员自动建需求和子任务，列表显示每项进度，全部完成后需求自动完成。</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/onboarding-gate.png" alt="首次打开的全屏引导" />
      <br /><sub><strong>首次引导</strong>：打开主界面前全屏走完三步，选好 Agent 与项目，再跑一条只读示例任务。</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/update-dialog.png" alt="发现新版本弹窗" />
      <br /><sub><strong>应用内更新</strong>：发现新版时弹窗展示版本号与更新内容，可安装或稍后再说。</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/macos-task-light.png" alt="macOS 浅色：任务等待审批" />
      <br /><sub><strong>macOS 浅色</strong>：等待审批的任务，命令与原因直接显示；侧栏「工作区」可收起，给任务列表腾出空间。</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/macos-task-dark.png" alt="macOS 深色：任务运行中" />
      <br /><sub><strong>macOS 深色</strong>：运行中的任务，长时间没有输出时可以重试、取消或导出诊断。</sub>
    </td>
  </tr>
</table>

## 这是什么

Miaomo调用你电脑上已安装并登录的编码 Agent 命令行工具（Codex、Claude Code、Gemini CLI、Grok、OpenCode 等），让它们在本地仓库里干活，并补上周边环节：任务隔离、改动审阅、项目知识库、需求拆解与偏离检测、飞书提单和同事间的交接。

它不提供模型，也不转售额度。个人使用不需要服务器；团队可以自托管一个轻量的团队中心，用来管理账号、提单、交接、共享知识与共享中心。

## 核心功能

### 多 Agent 派活

- 内置 21 种 Agent 定义，支持自定义 ACP 或 CLI。Codex、Claude Code 和 Grok 使用原生驱动，其余通过 ACP 接入。不再预设默认 Agent（不会强制回退 Codex）：新任务与派活前复用本机发现与登录检测校验就绪态，未选择或所选 Agent 未启用/未安装/未登录时，先明确提示并引导一键切换已就绪 Agent 或直达「设置 → Agent」绑定登录，不直接报错失败。
- WorkBuddy Code 使用「CodeBuddy」入口，默认运行 `codebuddy --acp`。请先完成本机 CLI 登录并确认支持该参数。
- 任务默认在隔离的 Git worktree（独立副本）中运行，也支持项目当前目录或临时会话。绑定或添加本地仓库时即预检独立工作区可用性（Git/worktree 支持、锁文件、路径权限、磁盘余量）并决定默认模式，建任务时再兜底复检；不可用时自动降级为「直接改原项目目录」且绝不静默，新任务页与任务页持续明示本机、当前分支、工作区模式、降级原因与分支保护提示，环境修复后可一键重新检测恢复独立副本。
- 接入 Agent 时可选默认模型与思考强度，也可以跟随 Agent 自己的设置，之后随时能改。
- 支持追问、运行中纠偏、吸底常驻审批卡与停止：**最新待审批卡片始终吸底可见**（后端实时 `pending_approvals` 快照与前端防竞态对账双保险，窗口回前台、分屏切回或刷新后自动补拉不丢失、补齐 Claude 工具命令展示且防裁切；右侧会话信息待审批时以「等待审批」入口卡替代旋转状态卡，概览「待处理」行直接露出审批按钮；多条并发审批默认聚焦最新一条并支持翻页，历史已审批留痕在对话流中），提供 **允许一次 / 本会话允许 / 本会话全部允许 / 拒绝**；点击 **「本会话允许」** 会粘住当前会话后续常规操作（危险操作仍拦截），点击 **「本会话全部允许」**（含私人 Bot 发起的任务在桌面端本人确认授权）会立即将当前对话切为 `full_access`、一并放行当前并发待审批，并在 ACP / Codex / Claude 同回合后续操作中即时自动放行；每个对话下方均提供对标 Hermesh 的**安全策略选择器**（**只读 / 每次询问 / 工作区自动 / 全部允许**），按对话独立持久化并即时切换；任务进度清单覆盖 Codex / ACP（原生 `plan` 与 `update_steps` 等进度工具调用）/ Claude Code 全引擎实时同步、活跃 `live_plan` 快照回填与回合末落库；运行中任务实时缓存并推送模型与中文推理强度（LiveStatusCard、底栏与右侧「上下文与运行」同步展示，刷新即还原），任务清单与运行卡配备流动进度条动效（待审批或减弱动态时自动静止）。中途换 Agent 会保留工作区，但会开启新的 Agent 会话。
- 回合结束后，会话末尾直接给出改动概况与单一主操作（看改动 / 提交 / 合并）；改动卡、合并确认与偏离门禁清晰显示**实际合并目标分支**并支持快捷与弹窗内切换目标分支（已合并判定兼容普通/变基/拣选/压缩合并）；审阅 Diff 后提交，默认排除疑似密钥文件，推送是独立的一步且不提供强制推送。支持扫描本机 Git 仓库一键添加，以及将会话导出为默认脱敏的 Markdown（预览即最终内容）。
- **安装、代理与历史**：支持的 Agent 可在应用内直接安装，终端登录后自动重新检测，也可等空闲时升级；每个 Agent 可单独设代理；终端里的 Claude Code、Codex 会话可导入为任务接着聊。

### 接力、分屏、同题赛马与边聊

- **分屏**：主窗口最多并排 4 个会话。按 `⌘\` / `Ctrl+\`，按住 `Alt` 点左栏任务，或把任务拖到主区边缘。关闭窗格只收起视图，任务继续运行。
- **新任务首页**：上半区为延续桌面小组件形象的小猫玩毛线球主视觉与本机/路径/工作区摘要，下半区为单层沉底输入舱——顶栏槽直选项目（含临时会话）、实时分支、工作区模式与 Agent/模型，底栏统一提供安全策略（只读 / 每次询问 / 工作区自动 / 全部允许）、同题赛马、接力、附件上传与「高级」（关联需求、项目参考资料），零重复开关。
- **同题赛马**：新任务页点「同题赛马」，把同一个需求交给 2–4 个 Agent 或模型。三路同屏三列，四路排成 2×2。各路从同一提交出发、各用独立工作区；逐文件对比后由你选定一个合并，其余可一键清理，合并后也能撤销重选。不做 AI 评分，额度按路数消耗。
- **核验**：新任务打开「核验」（窄窗格同样常驻文字标签与高辨识选中态）后，Agent 说完成不算数。Miaomo 把需求拆成清单（自动剥离分期/暂缓限定语防误判遗漏，并按 Diff 文件清单核对「只改某文件/不改其他文件」等范围约束）、自己运行测试，再请另一个 Agent 只读审查，逐条给出依据；没做、没测的列为未通过项，由你退回修改、确认实测，或先收下、保留未完成项。普通模式回合结束也会做确定性未闭环拦截，防止提前收尾误报完成。详见[入门手册](docs/getting-started.md#让-miaomo-核验做完没有)。
- **接力**：在输入框写 `@Gemini规划→@Claude执行→@Grok检查 修复登录超时`，多个 Agent 在同一工作区依次规划、执行、检查。默认全自动，检查不通过会自动返工；越界、额度耗尽、方案受阻或验证没过时停下等你处理。也可以选半自动，每棒看过交接内容再放行。验证命令由 Miaomo 直接运行，可回退到任意一棒之前。概览和桌面小组件会画出进行到第几棒。输入 `@` 会列出 Agent 和模型，支持品牌名与模糊匹配。详见[接力模式](docs/relay.md)。
- **边聊**：任务运行时按 `⌘⇧;` / `Ctrl+Shift+;` 随时提问，只读代码、不改文件、不打断主任务。回答可带回主对话，或转成独立任务。
- **打开目录与终端**：任务页顶栏可在访达 / 文件管理器打开项目目录或独立工作区，或在项目根目录打开终端。

### 飞书绑定、提单与认领

- **一个入口**：都在「设置 → 飞书」完成（团队页不再重复挂载飞书设置，点击绑定一键直达对应团队）。没有团队时先选「我自己用」或「和团队一起用」；个人空间未绑定飞书时侧栏自动隐藏「飞书文档」（绑定后或有待处理 `@我` 时自动出现，按 `⌘4`/`Ctrl+4` 直达飞书设置），「协作胶囊」仅在团队空间展示（`⌘5`/`Ctrl+5`），加入团队后可在页顶切换团队飞书与个人独立飞书。向导每次只显示一步，完成后自动变绿进入下一步，可随时点「稍后再说」。
- **自己用（2 步）**：手机飞书扫码建好机器人，再在飞书点一下「确认收到」。同一个机器人既能聊天派活，也能读飞书表格和文档。
- **团队用**：管理员 3 步启用（扫码、开放给同事、拉进首个群）；成员不用自己建机器人，2 步绑定（把自动准备好的口令发给机器人、核对身份）。飞书昵称自动补拉，暂未拿到时显示已有名字。
- **关联表格或文档**：先把机器人加进文档，再粘贴链接，Miaomo 立刻检查能不能读，没加好会直接给出处理按钮。
- 在群里 `@机器人` 即可提单并写入飞书多维表、进入待认领池，绝不自动启动任何成员本机 AI；`@机器人 @某成员` 走定向待接手卡。
- **一条消息分给多人**：`@机器人` 再 @ 2–8 位成员，自动建 1 个需求和每人 1 个子任务，例如 `@机器人 #支付 优惠券支持叠加 @成员甲 前端 @成员乙 后端`。各自接手、各自交付，全部完成后需求自动完成；多维表只占一行，负责人列写入全部成员。只想知会的人写成 `抄送 @某人`。默认开启，可在「团队管理」页的项目菜单里关闭，需要 Hub v0.2.130 或更高版本。
- 可以只认领，也可以认领后直接打开已填好内容的 Agent 任务；忙时支持一键「释放回待认领池」，状态四端同步回写并回读校验 `open_id`。从飞书直接发起任务、在卡片或桌面端认领胶囊/待认领池并开工时，若本机没有已就绪 Agent，飞书卡片与桌面端会先提示绑定 Agent 并给出入口（胶囊认领态予以保留，支持绑定后点「已就绪，开始分析」或「仅认领，暂不开工」），不再启动后报错。
- 未绑定 Miaomo 的原提单人也可直接在群里引用补充信息或点击取消提单。

### 需求拆解分发与偏离检测

- **需求拆解分发**：导入本地文档或飞书文档，在本机只读拆解为带验收标准与原文出处的草稿；经人工核对修改后，一键批量写入多维表并分发协作胶囊。
- **需求偏离检测**：任务关联需求条目与验收标准后，提交或合并前自动执行确定性检查（需求单号、允许/禁止路径、基线文档 SHA-256 哈希）与 AI 只读 Diff 审计；发现偏离可走需求变更流程更新基线，默认提示确认，管理员可按项目设为强制阻断。个人空间没有关联需求的任务，合并只需普通确认，也不会自动向用户仓库写入演进记录文件。

### 项目知识库

- 直接读取仓库里 `docs/` 和根/子项目 `.ai/` 的 Markdown，文档随代码一起管理版本和评审。
- 支持全文检索、站内编辑、分层权重派活注入和带原文引用的只读「问知识库」。
- 文档可声明关联代码，关联代码改动而文档未更新时自动标为「需复核」。
- 团队可通过团队中心共享知识，并按环境分支保存不同快照。

### 胶囊接力

- 胶囊（团队 `#H-xx`，本机 `#L-xx`）记录项目、分支、提交、关键文件、结构化交接信息与加密附件。
- 接手的人可据此恢复一个隔离工作区继续处理，完成后可沉淀为知识库词条。

### 团队中心与审计

- 单个 Rust 程序加 SQLite，支持免 Docker 原生二进制、Docker Compose 与 GHCR 镜像部署。
- 提供账号、邀请码、角色、密码重置与本人改密、项目授权、待认领池、胶囊、共享知识库与按动作类型筛选的不可篡改审计日志。
- 产品、测试、运营同事不需要本地代码，也能提单、拆解需求和查阅项目知识。

### 全局搜索与通知中心

- 按 **Ctrl+K**（macOS 用 **⌘K**）一次搜索任务、协作胶囊、飞书待处理、知识库和共享中心，支持多维筛选与分支交付标。
- 顶栏铃铛提供按时间分组的通知中心，展示 Agent 头像、任务状态与 `+/-` 代码行数；应用内即时提示（任务完成、操作结果等）全平台统一出现在右上角顶栏下方，不遮挡正文与底部输入舱；Windows 与 macOS 共用同一套精简布局（侧栏「工作区」分组与按「进行中 / 已结束」分组的任务行、右侧栏按任务/进展/改动/参数平铺）；概览页同步提供「实时 / 用量 / 提交（仅本人本地只读）/ 额度」四视角，「实时」汇总个人空间与全部团队的待处理和进行中任务，链路图显示执行设备列并可收起记住，进行中任务以运行卡呈现。

### 共享中心与标准插件

1. 在「团队 → 共享中心 → 上架」选择通用或项目专属范围，可上架规则、技能、MCP 模板（环境变量仅保留键名）以及带 Ed25519 数字签名的标准插件（`.mpkg`，≤ 15 MiB）。
2. 桌面预览与 Hub 入库前共用安全扫描与签名核验，疑似密钥、越界路径与高危脚本直接拦截；管理员标记风险插件后，成员桌面端同步时自动停止并禁用该插件。
3. 支持 [25 套产品配置映射](crates/devpulse-core/src/agent_layouts.json) 预览安装、钉住版本与卸载，MCP 与插件凭据只存本机系统凭据库；单轮所有插件动态注入硬封顶 ≤ 1,200 Token。详见 [安装边界与扫描规则](docs/store-install.md) 与 [插件开发指南](docs/plugin-api.md)。

### 多端备份与换服务器迁移

- 管理员在「团队 → 备份」初始化加密快照后，在线桌面每 15 分钟自动检查、拉取、落盘验签并回传回执，支持本机只读解密演练。
- 更换服务器时支持 4 步加密迁移向导（冻结旧中心、生成校验迁移包、导入空白新 Hub 并强校验 `team_id` 防连错团队）。

### 规则治理与额度保护

- 查看本机 Agent 规则、Skills 和 MCP 的生效范围与冲突裁决；Skills 与连接器可按项目启停。
- 派活前可核对上下文账单；「概览 → 用量」查看本机任务与 Token 趋势，点「分享」可按模型厂家、模型、思考强度和项目生成用量卡，导出 5× 超清（默认 4400px 宽、项目名默认脱敏）长图；展示部分 Agent 官方额度窗口；内置无进展暂停与只读分析调用上限。

## 技术要点

- **Rust 核心：** 领域模型、派活引擎、团队中心和桌面壳均用 Rust 编写，界面为 Tauri 2 上的 React + TypeScript。
- **本地优先：** Agent 在仓库所在的电脑上运行，任务和对话存入本机 SQLite。
- **按设备追加日志：** 底层保留 GitHub 私有仓多设备同步能力（当前版本暂隐藏设置入口，待后续重新设计）。
- **只读分析先行：** 分析和执行是两个独立阶段，只读限制通过各 Agent 权限控制实现。
- **知识分级注入：** 必读规范在预算内附正文，其他相关文档给索引按需读取。
- **签名更新与脱敏诊断：** 发现新版时弹窗展示更新内容，可安装或稍后再说；更新包校验 Ed25519 签名。支持一键复制或导出自动脱敏的环境诊断信息。

## 架构

```text
 飞书群 / 文档                                  同事的桌面端
      │                                              │
      ▼                                              ▼
┌──────────────────────────────────────────────────────────────┐
│ 团队中心（可选，自托管）                       devpulse-hub  │
│ 账号 · 待认领池 · 胶囊 · 共享知识库 · 共享中心 · SQLite      │
└──────────────────────────────┬───────────────────────────────┘
                               │ HTTP + 事件流
┌──────────────────────────────▼───────────────────────────────┐
│ 桌面端                                     Tauri 2 + React   │
│ 任务 · 审阅 · 知识库 · 需求拆解 · 胶囊 · 通知 · 概览         │
├──────────────────────────────────────────────────────────────┤
│ devpulse-runner                                              │
│ Agent 驱动 · 工作区 · 知识注入 · 偏离检测 · 行为保护 · 提交  │
├──────────────────────────────────────────────────────────────┤
│ devpulse-core                                                │
│ 领域模型 · SQLite 存储 · 同步 · 脱敏                         │
└──────────────┬────────────────────────────────┬──────────────┘
               ▼                                ▼
      本机 Agent 命令行                  本地 Git 仓库
```

| 路径 | 内容 |
| --- | --- |
| `crates/devpulse-core` | 领域模型、存储、插件清单/验签、同步与脱敏 |
| `crates/devpulse-runner` | Agent 驱动、进程外插件监督器、`miaomo-plugin` CLI、Git、知识库、偏离检测与连接器 |
| `crates/devpulse-feishu` | 飞书协议、卡片与长连接 |
| `crates/miaomo-bot` | 私人绑定 Bot 独立 CLI |
| `crates/devpulse-hub` | 团队中心服务端 |
| `crates/miaomo-telemetry` | 最小匿名统计服务（HTTPS 限流、不存 IP 明细、内置管理后台） |
| `crates/miaomo-plugin-sdk` | Rust 标准插件薄 SDK |
| `packages/plugin-sdk` | 零依赖 Node/TS 标准插件 SDK（`@miaomo/plugin-sdk`）与渠道示例 |
| `apps/desktop` | Tauri 壳与 React 界面 |

### 数据去向

- **模型调用**：Agent 会把提示词和相关代码发给对应的模型服务商，与在终端里直接使用时一样。
- **凭据隔离**：Miaomo 复用本机 CLI 已有的登录状态，不读取、不复制其凭据文件。
- **本地任务与对话**：在桌面端直接发起的任务、完整多轮思考与工具调用日志、代码仓库与本机路径仅留在执行设备本机 SQLite（`miaomo.db`，升级用户自动沿用既有 `devpulse.db`），不上传团队中心。
- **团队中心（Hub）存储内容**：账号、提单、胶囊、共享知识文档、上架包、加密快照与副本回执。
- **远程使用**：管理其他电脑与手机签批的内容端到端加密，Hub 只中转密文。**远程 MCP 例外**：连接器密钥由 Hub 保管，Hub 管理员技术上可见经过它的任务内容，结果也会发给所连接的客户端；需手动创建，默认不启用。
- **匿名基础统计（默认开启，可随时手动关闭）**：
  - **上报什么**：仅上报 4 项匿名基础信息——**机型**（如 `Mac15,12`，不含主机名与序列号）、**系统版本与架构**（如 `macOS 15.3 (aarch64)`、`Windows 11 24H2 (x86_64)`）、**Miaomo 应用版本**、**本机随机生成的匿名安装 ID**（UUIDv4，与团队/同步设备 ID 严格隔离）。**绝不收集**代码、提示词、对话、项目名、本机路径、用户名、Agent/模型用量或任何个人数据；统计服务端通过 HTTPS 限流接收，**不保存客户端 IP 明细**（关闭访问日志且数据库无 IP 列）。
  - **为什么收集**：了解整体下载安装量、活跃情况及各操作系统/机型/版本的分布，**方便后续安排跨平台适配与功能优化优先级**。
  - **如何手动关闭**：在桌面端 **「设置 → 关于 → 匿名使用统计」** 中一键关闭（同一处可点击「查看上报内容」实时核对本机上报的 4 项值），关闭后立即停止一切统计请求；也可通过环境变量 `MIAOMO_TELEMETRY_DISABLED=1` 禁用。详见 [匿名基础统计说明](docs/telemetry.md)。
- **飞书派活的数据边界（上传什么 / 脱敏什么 / 存哪）**：
  - **上传什么**：仅当任务由**团队飞书派活**触发时，桌面端会把 Agent **本轮最终回复正文**（分析报告、完成回复或报错摘要）与审批操作描述发给 Hub，用于渲染/分片更新飞书卡片与回写协作胶囊；本机完整思考过程、工具中间日志、源码与本地绝对路径不上传。
  - **脱敏什么**：桌面端出站前与 Hub 入库前双重经过凭据脱敏（掩码 PEM 私钥块、URI/DSN 连接串密码、GitHub / AWS / 阿里云 / OpenAI / Anthropic / Slack / JWT / Bearer 令牌及硬编码 `api_key=` / `password=` 等 KV 赋值）；写回胶囊与多维表的短结论还会剥离代码块和 diff 并截断至 ≤300 字。普通技术说明、文件名或少量代码片段会保留。
  - **存哪与谁可见**：脱敏后的完整回复存于自托管 Hub 的 `hub.db`（`feishu_dispatches.result_full`；分析待确认期暂存于 `feishu_dispatch_actions.summary` 并在结束后清理），按需读取接口严格仅限该派活执行人本人（他人返回 403）；短结论存于 `feishu_dispatches.result_summary` 与 `capsule_events`；渲染后的飞书卡片会发往对应飞书单聊/群聊（受该飞书会话成员范围可见）。

## 快速开始

### 在 Windows 上安装

1. 安装 Git 和至少一个 Agent 命令行工具，并完成登录。以 Codex 为例：
   ```bash
   npm install -g @openai/codex
   codex login
   ```
2. 从 [Releases](https://github.com/Timonx-xx/miaomo/releases/latest) 下载 `Miaomo_…_x64-setup.exe`，不需要管理员权限。
3. 安装包暂无 Windows 代码签名证书，SmartScreen 可能弹出提醒。确认文件来自上述页面后，点 **更多信息 → 仍要运行**。
4. 打开 Miaomo，按全屏引导第 1 步直接从本机扫描结果点选已安装的 Agent（选中即自动启用），选好或扫描添加本机 Git 仓库，再跑一条只读示例任务（可跳过，之后能在设置里重新打开）；详细图文步骤见 **[新手图文入门手册](https://timonx-xx.github.io/miaomo/)** 或 [首装引导](docs/getting-started.md)。

### 在 macOS 上安装

适用于 Apple Silicon（M 系列芯片）与 Intel（`x86_64`）机型，要求 macOS 13 以上。

1. 安装 Git（终端运行 `xcode-select --install`）和至少一个 Agent 命令行工具，并完成登录。
2. 从 [Releases](https://github.com/Timonx-xx/miaomo/releases/latest) 下载对应架构的安装包：Apple Silicon 选 `Miaomo_…_aarch64.dmg`，Intel 选 `Miaomo_…_x64.dmg`，打开后把 Miaomo 拖入「应用程序」。
3. 安装包没有 Apple 开发者签名与公证，首次打开会被拦截。确认文件来自上述页面后放行一次：
   - **macOS 15 及以上**：先双击打开一次并关闭提示，再到 **系统设置 → 隐私与安全性**，向下滚动点 **仍要打开**。
   - **macOS 13 / 14**：在「应用程序」里按住 Control 点按（或右键）Miaomo，选 **打开**，再点 **打开**。
   - **或用终端移除隔离属性**（各版本通用）：`xattr -dr com.apple.quarantine /Applications/Miaomo.app`
4. 之后的版本在 Apple Silicon 与 Intel 机型上均支持应用内直接静默热更新（分别拉取 `darwin-aarch64` / `darwin-x86_64` 签名包，校验 Ed25519 签名、不带隔离属性，不需要重复 Gatekeeper 放行；因使用免费 ad-hoc 签名，升级后系统可能重新询问钥匙串权限，点 **始终允许** 即可）。若需手动覆盖升级（例如旧版 DevPulse 希望清理旧 `.app` 名称或网络受限时），直接下载对应架构的最新 `.dmg` 拖入「应用程序」替换并放行一次，本地数据与凭据完整保留。更多说明见[首装引导](docs/getting-started.md#macos-首次打开放行)。

### 从源码运行

需要 Rust 1.95+、Node.js 22、pnpm 10 和 [Tauri 2 系统依赖](https://v2.tauri.app/start/prerequisites/)。Linux 桌面目前用这种方式运行。

```bash
git clone https://github.com/Timonx-xx/miaomo.git
cd miaomo/apps/desktop
pnpm install
pnpm tauri dev
```

在仓库根目录运行测试：

```bash
cargo test --workspace
pnpm --dir apps/desktop test
```

### 部署团队中心（可选）

Miaomo 不提供官方 Hub。单机使用无需部署。跨设备使用时，在「加入或部署团队 → 自己部署中心 → 一键部署」输入域名，复制命令到自己的 Linux 服务器。需要 Docker Compose v2、指向该服务器的域名和空闲的 TCP 80、443 端口。将示例域名换成你的域名。

```bash
curl -fsSL https://raw.githubusercontent.com/Timonx-xx/miaomo/main/scripts/install-hub.sh -o install-hub.sh && bash install-hub.sh hub.example.com
```

脚本自动配置 HTTPS，终端显示地址和初始化口令。首台电脑可在「设置 → Hub」或空间切换器点「检查状态」并创建管理员（支持个人与团队 Hub 免密初始化，Hub Schema 17）。其他电脑在已连接电脑的「设置 → Hub → 设备配对」（或空间「设备授权」）生成 5 分钟一次性配对码即可免密接入并支持逐台撤销，个人 Hub 与多个团队 Hub 隔离共存。在「设置 → Bot」逐台授权同一 Hub v2 Bot，保存一次唤醒 Webhook 即可共用。详见[部署与配对指南](docs/hub-deploy.md#pairing)和[多端唤醒](docs/private-bots.md#shared-wake)。

也支持直接从 [Releases](https://github.com/Timonx-xx/miaomo/releases/latest) 下载免 Docker 的 Linux 静态二进制运行。`MIAOMO_HUB_SETUP_TOKEN`（兼容旧 `DEVPULSE_HUB_SETUP_TOKEN`，初始化口令）为可选项：**团队内网部署可不设**，**公网部署或换机迁移前建议设置**；在可信内网之外使用时请配置 HTTPS，详见 [团队中心部署](docs/hub-deploy.md)。

## 当前限制

- 预编译桌面安装包目前发布 Windows x64 与 macOS（Apple Silicon `aarch64` / Intel `x64`），Linux 桌面需从源码运行；安装包均未做商业代码签名；25 套产品映射与 WorkBuddy Code 真机派活仍在持续完善验收。
- Agent 在你的电脑上运行。要接收飞书派活，电脑需开机联网并保持 Miaomo 运行。
- 运行中的会话不能迁移到另一台设备。
- 手机签批没有推送通知，需打开网页查看；管理其他电脑不包含远程派活，派活请用私人 Bot 或远程 MCP。
- 没有按 Token 数强制拦截，大任务仍可能消耗较多额度。

## 文档与社区

- [新手图文入门手册（在线版）](https://timonx-xx.github.io/miaomo/)
- [变更记录速览](CHANGELOG.md) · [完整变更明细](docs/CHANGELOG.md)
- [参与贡献指南](CONTRIBUTING.md) · [安全策略](SECURITY.md)
- [项目速览](docs/overview.md)
- [轻量标准插件开发指南](docs/plugin-api.md)
- [私人 Bot 操作手册](docs/private-bots.md)
- [知识库约定](docs/knowledge-base.md)
- [飞书集成](docs/feishu-docs.md)
- [多设备同步](docs/github-sync.md)
- [用量与额度](docs/usage-and-quota.md)
- [匿名基础统计](docs/telemetry.md)
- [构建与发布](docs/build-and-release.md)
- [仓库协作规范](AGENTS.md)

## 致谢与许可

任务派发和多 Agent 工作流的设计受 [Hermesh](https://github.com/hermeshai/hermesh) 启发，详见 [NOTICE](NOTICE)。

项目尚未选定开源许可证，目前标记为 `UNLICENSED`。
