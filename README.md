<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="apps/desktop/src/brand/dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="apps/desktop/src/brand/light.svg">
  <img alt="Miaomo" src="apps/desktop/src/brand/light.svg" width="80" height="80">
</picture>

# Miaomo

**本地优先的多 Agent 桌面研发工作台**
给本机已安装的编码 Agent 派活、隔离审阅改动、编排接力与赛马，并按需扩展团队提单、知识库与交接协作。

**简体中文** · [English](README.en.md) · [新手图文手册](https://timonx-xx.github.io/miaomo/) · [下载最新版本](https://github.com/Timonx-xx/miaomo/releases/latest) · [变更记录](CHANGELOG.md)

[![CI](https://github.com/Timonx-xx/miaomo/actions/workflows/ci.yml/badge.svg)](https://github.com/Timonx-xx/miaomo/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/Timonx-xx/miaomo?label=%E6%9C%80%E6%96%B0%E7%89%88%E6%9C%AC)](https://github.com/Timonx-xx/miaomo/releases/latest)
[![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux%20%28source%29-blue)](#快速开始)
[![Stack](https://img.shields.io/badge/built%20with-Rust%20%2B%20Tauri%202%20%2B%20React-orange)](#架构概览)
[![License](https://img.shields.io/badge/license-UNLICENSED-lightgrey)](#致谢与许可)

[为什么用 Miaomo](#为什么用-miaomo) · [核心能力](#核心能力) · [界面预览](#界面预览) · [快速开始](#快速开始) · [支持的 Agent](#支持的-agent) · [架构概览](#架构概览) · [隐私与安全边界](#隐私与安全边界) · [文档索引](#文档索引)

</div>

---

## 为什么用 Miaomo

在终端里单独使用 Codex、Claude Code、Gemini CLI 等编码 Agent 很顺手，但一旦进入真实项目和多任务并行，周边工程环节往往会成为瓶颈：工作区互相污染、缺少统一审批与 Diff 审阅、无法把同一需求交给多个 Agent 对比或接力、团队里缺少提单与知识沉淀。

**Miaomo** 直接驱动你电脑上已安装并登录的编码 Agent 命令行工具，在本地 Git 仓库中完成任务执行，并补齐整套工作台能力：

- **不提供模型、不转售额度**：复用本机官方 CLI 的既有登录态，不读取也不转存任何凭据文件。
- **单人零服务器**：纯本地 SQLite 与本机 Git worktree 即可开箱使用，不依赖任何远端服务。
- **按需扩展团队协作**：团队可自托管一个轻量级 Rust + SQLite 团队中心（Hub），用于账号管理、飞书提单、协作胶囊交接、共享知识库与共享中心。

| 维度 | 个人单机（默认，零服务器） | 团队协作（可选自托管 Hub） |
| --- | --- | --- |
| **执行与存储** | 本机执行，任务、对话与审阅全存本机 SQLite | 执行仍驻留各自电脑，Hub 仅存协作元数据与加密快照 |
| **多 Agent 编排** | 21 种内置 Agent、worktree 隔离、分屏、接力、同题赛马、核验、边聊 | 继承全部本机能力，支持非开发成员免仓库提单与只读分析 |
| **Bot 与外部集成** | 私人 Bot 直连、本机多 Bot 群聊、个人飞书 2 步绑定、本地 `.mpkg` 插件 | 跨设备 E2EE 邮局与群聊、远程设备管理/手机签批、团队共享中心 |
| **知识与交付** | 仓库内 `docs/` 与 `.ai/` 知识库、需求拆解、偏离检测、一键提交 | 团队共享知识库、飞书多维表/待认领池、协作胶囊交接、审计日志 |

---

## 核心能力

### 1. 多 Agent 派活与隔离执行

- **安全工作区隔离**：默认在独立 Git worktree 分支中运行任务，也支持直接修改原目录或临时会话；绑定仓库时自动预检 Git/worktree、锁文件、权限与磁盘空间，不可用时显性降级并支持修复后一键恢复。
- **只读分析先行与细粒度审批**：支持先只读定位再动手修改；待审批卡片常驻输入框上方，提供 **允许一次 / 本会话允许 / 本会话全部允许 / 拒绝**，每个对话可独立切换安全策略（**只读 / 每次询问 / 工作区自动 / 全部允许**）。
- **完整执行闭环**：实时同步任务进度清单与运行状态，支持多轮追问、运行中纠偏与中途切换 Agent；回合结束后集中审阅 Diff、默认排除疑似敏感文件后一键提交，推送独立确认且禁止强推。
- **开箱环境管理**：支持扫描本机 Git 仓库、应用内安装/升级 Agent、单 Agent 独立代理，以及导入终端里已有的 Claude Code / Codex 会话继续对话。

### 2. 多 Agent 编排：接力、同题赛马、核验与分屏

- **接力（Relay）**：一句 `@Gemini规划→@Claude执行→@Grok检查 修复登录超时` 即可在同一工作区串联多个 Agent 自动规划、实现与复查；支持全自动/半自动模式、Runner 直接执行验证命令以及任意一棒回退。详见 [接力模式指南](docs/relay.md)。
- **同题赛马（Race Mode）**：同一需求同时交给 2–4 个 Agent 或模型，各自从相同基线在独立 worktree 中运行；逐文件对比 Diff 后人工选定胜出方案合并，落选工作区一键清理，不做黑盒 AI 打分。
- **核验交付（Verified Delivery）**：开启「核验」后，Agent 自称完成不算数——Miaomo 自动拆解验收清单、独立运行测试并调用另一 Agent 只读审查代码与范围约束，逐条给出证据；普通模式回合结束亦会自动拦截未闭环步骤。详见 [入门手册](docs/getting-started.md#让-miaomo-核验做完没有)。
- **分屏与边聊**：主窗口最多 4 窗格并排（`⌘\` / `Ctrl+\`）；运行中按 `⌘⇧;` / `Ctrl+Shift+;` 呼出右侧只读「边聊」，不打断主任务且可将结论带回主对话或转为独立任务。

### 3. 私人 Bot、多 Bot 群聊与远程使用

- **私人绑定 Bot**：在「设置 → Bot」通过 3 步向导接入外部 Bot，强制隔离 worktree 并按项目白名单、允许 Agent 白名单与审批严格度管控；凭据默认采用 `0600` 文件存储，支持极简 Webhook 唤醒配置、真实连通校验与安全代审批（危险操作硬锁桌面本人确认）。详见 [私人 Bot 手册](docs/private-bots.md)。
- **多 Bot 群聊**：邀请已绑定 Bot 进行私人讨论或圆桌协作，支持指定主 Bot、`@` 快捷点名与归档管理；群聊始终归个人私有，跨设备同步经端到端加密，仅在明确授权后才会生成任务草稿。详见 [群聊图文手册](docs/rooms.md)。
- **远程使用**：支持在自托管 Hub 上端到端加密管理自己其他电脑的 Agent、手机扫码签批任务请求，以及按需开启远程 MCP 连接器（支持 claude.ai 等客户端派活）。详见 [远程使用说明](docs/private-bots.md#8-远程使用)。

### 4. 项目知识库、需求拆解与偏离检测

- **代码仓原生知识库**：直接索引项目 `docs/` 与 `.ai/` 下的 Markdown，采用 Skills 范式静态标题汇总 + Agent 自主选读（静态前缀复用缓存、超大库自动按目录分层折叠、手动排除绝不加回），支持全文检索、站内编辑、健康度可索引性体检、只读「问知识库」，以及关联代码变更后的文档保鲜提醒（`需复核`）。详见 [知识库约定](docs/knowledge-base.md)。
- **需求拆解与偏离检测**：导入本地文档或飞书文档，在本地只读拆解为带验收标准的条目；任务关联需求后，提交或合并前自动执行确定性检查（需求单号、路径范围、基线哈希）与 AI 只读 Diff 审计。

### 5. 团队协作：自托管 Hub 与飞书集成（可选）

- **轻量团队中心（Hub）**：单个 Rust 二进制 + SQLite，支持账号、邀请码、角色权限、项目授权、待认领池、协作胶囊（`#H-xx`）、不可篡改审计日志、多端定时加密备份与换服务器迁移向导。详见 [Hub 部署指南](docs/hub-deploy.md)。
- **飞书提单与认领**：统一在「设置 → 飞书」完成个人（2 步）/ 成员（2 步）/ 管理员（3 步）向导；群里 `@机器人` 即可提单入池并同步多维表，`@机器人` 同时 `@` 2–8 位成员自动拆分为协同需求与子任务；支持非开发成员免本地仓库提单、看知识库与发起只读分析。详见 [飞书集成文档](docs/feishu-docs.md)。

### 6. 标准插件（`.mpkg`）与团队共享中心

- **轻量标准插件**：基于进程外 JSON-RPC 2.0 监督器，支持导入 Ed25519 签名的 `.mpkg` 插件包、HTTPS 直装或本地目录热重载，可扩展 Agent 驱动、消息渠道、MCP 工具、外部知识库叠加层（单轮动态注入硬封顶 ≤ 1,200 Token）与任务钩子。配套 `@miaomo/plugin-sdk`、`miaomo-plugin-sdk` 与 `miaomo-plugin` CLI，详见 [插件开发指南](docs/plugin-api.md)。
- **团队共享中心**：支持按通用或项目范围分发规则、技能、MCP 模板与签名插件，覆盖 [25 套产品配置映射](crates/devpulse-core/src/agent_layouts.json)，入库与安装前双重安全扫描，凭据仅存本机系统凭据库。详见 [安装边界与扫描规则](docs/store-install.md)。

### 7. 桌面小组件、全局搜索与用量洞察

- **桌面状态小组件（macOS + Windows）**：无边框点击穿透小猫交互组件，通过前爪拨动品牌毛线球直观展示任务运行、待审批、失败与完成状态，悬停查看进度并点击直达任务。
- **全局搜索与通知中心**：`⌘K` / `Ctrl+K` 跨任务、胶囊、飞书待处理、知识库与共享中心多维检索；通知中心按时间分组汇总结果与 `+/-` 代码变更行数。
- **概览、用量分享与脱敏诊断**：概览页提供实时状态、本机 Token 用量（按模型配置表精确计算上下文窗口占比，如 Opus 1M；支持导出 5× 超清脱敏分享长图）、本地 Git 提交与部分 Agent 官方额度视图；内置一键脱敏环境诊断导出。详见 [用量与额度说明](docs/usage-and-quota.md)。

---

## 界面预览

> 以下截图均来自沙箱演示环境，人名、项目与群名均为脱敏虚构数据。

<table>
  <tr>
    <td colspan="2">
      <img src="docs/assets/desktop-widget.png" alt="桌面状态小组件：小猫与品牌毛线球状态反馈" />
      <br /><sub><strong>桌面状态小组件（macOS + Windows）</strong>：球面图标标识运行中的 Agent；拨球表示运行，抬头停球表示待审批，悬停以浮云或吊牌查看进度并点击直达任务。</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/new-task-home-light.png" alt="新任务首页（浅色）" />
      <br /><sub><strong>新任务首页（浅色）</strong>：小猫主视觉与单层沉底输入舱，集成项目/分支、工作区模式、Agent/模型、安全策略、赛马与接力。</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/new-task-home-dark.png" alt="新任务首页（深色）" />
      <br /><sub><strong>新任务首页（深色）</strong>：深浅双主题随系统切换，专注一次派活与多路编排。</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/overview-notifications.png" alt="工作台概览与通知中心" />
      <br /><sub><strong>工作台概览与通知中心</strong>：设备/空间/项目链路图与按时间分组的通知列表（含 <code>+/-</code> 改动行数）。</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/task-analysis.png" alt="任务详情页与只读分析" />
      <br /><sub><strong>只读分析先行</strong>：独立工作区执行，右侧展示分支改动、来源上下文、运行环境与用量。</sub>
    </td>
  </tr>
</table>

<details>
<summary><strong>展开更多界面截图（接力、同题赛马、边聊、多 Bot 群聊、协作胶囊、偏离检测、用量分享、引导与双平台）</strong></summary>

<table>
  <tr>
    <td colspan="2">
      <img src="docs/assets/widget-idle.png" alt="空闲状态的桌面小组件" />
      <br /><sub><strong>空闲时的桌面小猫</strong>：悬停抬头翘尾，点击「去派活」即可新建任务。</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/relay-plan.png" alt="接力编排" />
      <br /><sub><strong>接力编排</strong>：一句话串联规划、执行、检查多棒任务，支持全自动与半自动。</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/relay-stop.png" alt="接力越界拦截" />
      <br /><sub><strong>越界与异常拦截</strong>：列出越界改动，支持只还原异常文件或确认继续。</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/race-compare.png" alt="同题赛马对比" />
      <br /><sub><strong>同题赛马</strong>：多路独立工作区并行实现，逐文件对比后由你选定方案合并。</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/side-chat.png" alt="只读边聊面板" />
      <br /><sub><strong>只读边聊</strong>：不打断主任务随时提问，结论可带回主对话或转为新任务。</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/rooms/rooms-light.png" alt="多 Bot 群聊（浅色）" />
      <br /><sub><strong>多 Bot 群聊（浅色）</strong>：邀请已绑定 Bot 协同讨论，支持主 Bot 与 <code>@</code> 点名。</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/rooms/rooms-dark.png" alt="多 Bot 群聊（深色）" />
      <br /><sub><strong>多 Bot 群聊（深色）</strong>：群聊归个人私有，支持本机离线与 Hub 加密跨设备同步。</sub>
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <img src="docs/assets/usage-card.png" alt="用量分享长图" />
      <br /><sub><strong>用量分享页</strong>：一键导出 5× 超清用量长图（默认 4400px 宽，项目名默认脱敏）。</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/capsules-pool.png" alt="协作胶囊与待认领池" />
      <br /><sub><strong>协作胶囊与待认领池</strong>：提单、认领、恢复工作区、释放回池与沉淀知识库。</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/requirement-drift.png" alt="需求偏离检测报告" />
      <br /><sub><strong>需求偏离检测</strong>：确定性路径/哈希检查 + AI 只读 Diff 审计并逐条给证据。</sub>
    </td>
  </tr>
  <tr>
    <td colspan="2">
      <img src="docs/assets/capsules-collab.png" alt="多人协同需求与子任务进度" />
      <br /><sub><strong>一条消息分给多人</strong>：飞书群 <code>@</code> 多位成员自动拆分协同需求与子任务并汇总进度。</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/onboarding-gate.png" alt="首次全屏引导" />
      <br /><sub><strong>首次引导</strong>：3 步完成 Agent 扫描选择、仓库绑定与只读示例任务体验。</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/update-dialog.png" alt="应用内更新弹窗" />
      <br /><sub><strong>应用内签名更新</strong>：Ed25519 验签静默热更新，支持查看变更说明或稍后安装。</sub>
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="docs/assets/macos-task-light.png" alt="macOS 浅色待审批" />
      <br /><sub><strong>macOS 浅色</strong>：待审批命令与原因常驻可见，侧栏工作区支持收起。</sub>
    </td>
    <td width="50%">
      <img src="docs/assets/macos-task-dark.png" alt="macOS 深色运行中" />
      <br /><sub><strong>macOS 深色</strong>：运行状态实时呈现，无进展时可重试、取消或导出脱敏诊断。</sub>
    </td>
  </tr>
</table>

</details>

---

## 快速开始

### 下载入口

| 组件 | 平台 / 交付物 | 获取方式 |
| --- | --- | --- |
| **桌面端（Windows）** | `Miaomo_<版本>_x64-setup.exe`（免管理员权限） | [GitHub Releases](https://github.com/Timonx-xx/miaomo/releases/latest) |
| **桌面端（macOS 13+）** | Apple Silicon `aarch64.dmg` / Intel `x64.dmg` | [GitHub Releases](https://github.com/Timonx-xx/miaomo/releases/latest) |
| **桌面端（Linux）** | 暂需源码构建运行 | 见 [从源码运行](#从源码运行含-linux) |
| **配套 CLI** | `miaomo-bot`、`miaomo-plugin`（Linux / macOS / Windows） | [GitHub Releases](https://github.com/Timonx-xx/miaomo/releases/latest) |
| **团队中心 Hub（可选）** | 一键 Docker Compose、GHCR 镜像、Linux 静态二进制 | [Hub 部署指南](docs/hub-deploy.md) |
| **新手图文手册** | 安装向导、Agent 配置、飞书绑定与协作演示 | [在线阅读](https://timonx-xx.github.io/miaomo/) |

### 在 Windows 上安装

1. 安装 Git 和至少一个编码 Agent CLI 并完成登录（以 Codex 为例）：
   ```bash
   npm install -g @openai/codex
   codex login
   ```
2. 前往 [Releases](https://github.com/Timonx-xx/miaomo/releases/latest) 下载 `Miaomo_<版本>_x64-setup.exe` 并运行（无需管理员权限）。
3. 安装包暂未购买商业代码签名证书；若 Windows SmartScreen 弹出提醒，确认来源后点击 **更多信息 → 仍要运行**。
4. 启动后按 3 步引导选定已检测到的 Agent 与本机 Git 仓库即可开始派活（详见 [首装引导](docs/getting-started.md)）。

### 在 macOS 上安装

支持 Apple Silicon（`aarch64`）与 Intel（`x64`），要求 macOS 13 及以上。

1. 安装 Git（`xcode-select --install`）和至少一个编码 Agent CLI 并完成登录。
2. 从 [Releases](https://github.com/Timonx-xx/miaomo/releases/latest) 下载对应架构的 `.dmg`，将 **Miaomo** 拖入「应用程序」。
3. 安装包暂未做 Apple 开发者公证，首次打开需手动放行一次：
   - **macOS 15+**：双击尝试打开后关闭弹窗，在 **系统设置 → 隐私与安全性** 底部点击 **仍要打开**。
   - **macOS 13 / 14**：在「应用程序」中按住 Control 右键点击 Miaomo → **打开**。
   - **或终端执行**：`xattr -dr com.apple.quarantine /Applications/Miaomo.app`
4. 后续版本支持应用内 Ed25519 签名静默热更新，无需重复 Gatekeeper 放行（ad-hoc 签名升级后系统可能提示重新授权钥匙串，点击 **始终允许** 即可）。详见 [macOS 首次放行说明](docs/getting-started.md#macos-首次打开放行)。

### 从源码运行（含 Linux）

**环境要求**：Rust 1.95+、Node.js 22+、pnpm 10+ 以及 [Tauri 2 系统依赖](https://v2.tauri.app/start/prerequisites/)。

```bash
git clone https://github.com/Timonx-xx/miaomo.git
cd miaomo

# 启动桌面开发模式
pnpm --dir apps/desktop install
pnpm --dir apps/desktop tauri dev
```

运行全量测试：

```bash
cargo test --workspace
pnpm --dir apps/desktop test
```

### 部署团队中心 Hub（可选）

Miaomo 不提供官方托管服务，个人单机无需部署。团队或跨设备使用可在自有 Linux 服务器（需 Docker Compose v2、域名及 80/443 端口）一键部署并自动配置 HTTPS：

```bash
curl -fsSL https://raw.githubusercontent.com/Timonx-xx/miaomo/main/scripts/install-hub.sh -o install-hub.sh \
  && bash install-hub.sh hub.example.com
```

也支持直接从 [Releases](https://github.com/Timonx-xx/miaomo/releases/latest) 下载免 Docker 的 Linux 静态二进制（`x86_64` / `aarch64`）。部署完成后在桌面端 **「设置 → Hub」** 初始化管理员账号并生成一次性设备配对码即可免密接入，个人 Hub 与多个团队 Hub 彼此隔离共存。详见 [部署与配对指南](docs/hub-deploy.md#pairing) 与 [多端唤醒配置](docs/private-bots.md#shared-wake)。

---

## 支持的 Agent

Miaomo 内置 **21 种编码 Agent 定义**，并支持自定义 ACP/CLI 与私人 Bot；所有内置 Agent 均复用本机既有 CLI 登录态，不接管账号凭据。

| 接入方式 | 支持列表 |
| --- | --- |
| **原生驱动（3）** | **Codex**（`codex app-server`）、**Claude Code**（`stream-json`）、**Grok**（`stream-json`） |
| **统一 ACP 驱动（18）** | **Antigravity**、**Gemini CLI**、**OpenCode**、**Cursor**、**GitHub Copilot**、**Goose**、**Cline**、**Kilo**、**Amp**、**Kiro**、**Qwen**、**Kimi**、**DeepSeek**、**Droid**、**Auggie**、**CodeBuddy**（WorkBuddy Code，默认 `codebuddy --acp`）、**Junie**、**Aider** |
| **自定义与扩展** | 任意自定义 ACP / CLI Agent、私人绑定 Bot（`miaomo-bot`）、标准插件驱动（`.mpkg`） |

> 详细能力支持矩阵（审批、续接、用量、推理强度等）见 [Agent 集成矩阵](docs/agent-integration-matrix.md)。

---

## 架构概览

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
│ Agent 驱动 · 工作区 · 知识注入 · 偏离检测 · 插件监督 · Git   │
├──────────────────────────────────────────────────────────────┤
│ devpulse-core                                                │
│ 领域模型 · SQLite 存储 · 同步 · 插件验签 · 凭据脱敏          │
└──────────────┬────────────────────────────────┬──────────────┘
               ▼                                ▼
      本机 Agent 命令行                  本地 Git 仓库
```

### 仓库结构

| 路径 | 职责 |
| --- | --- |
| `crates/devpulse-core` | 领域模型、SQLite 存储与迁移、插件清单/Ed25519 验签、同步与凭据脱敏 |
| `crates/devpulse-runner` | 多 Agent 驱动、进程外插件监督器、`miaomo-plugin` CLI、Git、知识库、核验/接力/赛马与偏离检测 |
| `crates/devpulse-feishu` | 飞书协议、交互卡片与长连接客户端 |
| `crates/miaomo-bot` | 私人绑定 Bot 独立 CLI（配对、远程派活、双向加密邮局、唤醒） |
| `crates/devpulse-hub` | 自托管团队中心服务端 |
| `crates/miaomo-telemetry` | 最小匿名统计服务（HTTPS 限流、零 IP 落盘、内置统计面板） |
| `crates/miaomo-plugin-sdk` | Rust 进程外标准插件薄 SDK |
| `packages/plugin-sdk` | 零依赖 Node/TS 标准插件 SDK（`@miaomo/plugin-sdk`）与渠道示例 |
| `apps/desktop` | Tauri 2 桌面壳与 React + TypeScript 工作台界面 |

---

## 隐私与安全边界

| 数据类别 | 处理方式与边界 |
| --- | --- |
| **模型调用与 CLI 凭据** | 本地 Agent CLI 直接向其配置的模型服务商发送提示词与相关代码，行为与终端直接使用一致；Miaomo 复用既有登录态，**绝不读取或复制外部 CLI 凭据文件**。 |
| **本机任务与代码资产** | 普通桌面任务、完整思考与工具调用日志、Git 仓库与本机路径仅留在执行设备 SQLite（`miaomo.db`，旧版自动沿用 `devpulse.db`），不上传团队中心。 |
| **自托管 Hub 与远程使用** | Hub 仅存账号、提单、胶囊、共享知识、上架包与加密快照；跨设备远程管理、群聊与手机签批均端到端加密（Hub 仅中转密文）。**远程 MCP 例外**：连接器密钥由 Hub 保管（默认关闭，需手动创建），Hub 管理员技术上可见经过它的任务内容，结果也会返回给所连客户端。 |
| **团队飞书派活边界** | 仅当任务由团队飞书派活触发时，桌面端会将 Agent **本轮最终回复正文**与审批描述经**出站 + 入库双重凭据脱敏**后发往自托管 Hub 以渲染飞书卡片并回写胶囊；源码、本机路径与工具中间日志不上传，完整回复接口严格仅限该执行人本人读取（他人返回 `403`）。 |
| **匿名基础统计（默认开启，可随时关闭）** | 仅上报 4 项匿名基础信息：**机型**（不含主机名/序列号）、**系统版本与架构**、**Miaomo 应用版本**、**本地随机匿名安装 ID**（UUIDv4，与设备/团队 ID 隔离）；**绝不收集**代码、对话、项目名、路径、用户名或用量，服务端不存客户端 IP 明细。用途为评估跨平台适配与优化优先级。可在 **「设置 → 关于 → 匿名使用统计」** 一键关闭并实时查看上报内容，或设环境变量 `MIAOMO_TELEMETRY_DISABLED=1`。详见 [匿名基础统计说明](docs/telemetry.md)。 |

> 安全漏洞请勿通过公开 Issue 披露，请查阅 [SECURITY.md](SECURITY.md) 私密上报。

---

## 当前限制

- 预编译桌面安装包目前覆盖 Windows x64 与 macOS（Apple Silicon / Intel），Linux 桌面需从源码运行；安装包暂未做商业代码签名。
- Agent 在本机执行，接收飞书派活或远程调度需要电脑开机联网并保持 Miaomo 运行。
- 运行中的会话暂不支持中途迁移至另一台设备。
- 手机网页签批暂不提供系统推送通知，需打开网页查看；管理其他电脑不含远程派活，远程派活请使用私人 Bot 或远程 MCP。
- 暂不按 Token 数量硬性截断，大型任务仍可能消耗较多模型额度（内置无进展暂停与只读分析上限保护）。

---

## 文档索引

| 分类 | 文档 |
| --- | --- |
| **上手与指南** | [新手图文入门手册（在线）](https://timonx-xx.github.io/miaomo/) · [首装引导](docs/getting-started.md) · [项目速览](docs/overview.md) · [接力模式](docs/relay.md) · [多 Bot 群聊](docs/rooms.md) |
| **集成与扩展** | [私人 Bot 与远程使用](docs/private-bots.md) · [轻量标准插件开发](docs/plugin-api.md) · [共享中心安装边界](docs/store-install.md) · [飞书集成](docs/feishu-docs.md) · [项目知识库约定](docs/knowledge-base.md) |
| **部署与运维** | [团队中心 Hub 部署与迁移](docs/hub-deploy.md) · [构建与发布](docs/build-and-release.md) · [用量与额度](docs/usage-and-quota.md) · [匿名基础统计](docs/telemetry.md) · [多设备同步说明](docs/github-sync.md) |
| **工程与版本** | [近期版本速览](CHANGELOG.md) · [完整变更明细](docs/CHANGELOG.md) · [参与贡献指南](CONTRIBUTING.md) · [安全策略](SECURITY.md) · [仓库协作规范](AGENTS.md) |

---

## 参与贡献

欢迎通过 Issue 反馈问题、提出建议或提交 Pull Request：

- 报 Bug 请使用 [Bug 反馈模板](https://github.com/Timonx-xx/miaomo/issues/new?template=bug_report.yml)，建议附带应用内「设置 → 关于 → 反馈与诊断」一键复制的脱敏诊断信息。
- 功能建议请使用 [功能建议模板](https://github.com/Timonx-xx/miaomo/issues/new?template=feature_request.yml)。
- 代码提交前请阅读 [CONTRIBUTING.md](CONTRIBUTING.md) 与 [AGENTS.md](AGENTS.md)，并启用仓库钩子 `git config core.hooksPath .githooks`。

---

## 致谢与许可

- 任务派发与多 Agent 交互工作流受 [Hermesh](https://github.com/hermeshai/hermesh) 启发，详见 [NOTICE](NOTICE)。
- 项目尚未选定开源许可证，当前标记为 `UNLICENSED`。
