<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="apps/desktop/src/brand/dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="apps/desktop/src/brand/light.svg">
  <img alt="DevPulse" src="apps/desktop/src/brand/light.svg" width="76" height="76">
</picture>

# DevPulse

本地优先的桌面研发工作台：给编码 Agent 派活、认领提单、交接工作。

[English](README.md) · **简体中文**

[![CI](https://github.com/Timonx-xx/devpulse/actions/workflows/ci.yml/badge.svg)](https://github.com/Timonx-xx/devpulse/actions/workflows/ci.yml)

</div>

## 这是什么

DevPulse 调用你电脑上已安装并登录的编码 Agent 命令行工具（Codex、Claude Code、Gemini CLI、Grok、OpenCode 等），让它们在本地仓库里干活，并补上周边环节：任务隔离、改动审阅、项目知识库、飞书提单和同事间的交接。

它不提供模型，也不转售额度。个人使用不需要服务器；团队可以自托管一个轻量的团队中心，用来管理账号、提单、交接和共享知识。

## 解决什么问题

| 问题 | DevPulse 的做法 |
| --- | --- |
| 私聊、文档里 @ 人的事项容易被淹没 | 提单进入待认领池，有负责人和状态 |
| 提单描述不清，改错方向 | 先只读分析，缺信息就追问，确认后才改代码 |
| 每次新开会话都要重讲项目背景 | 派活时附上相关的项目规范和文档 |
| 交接时丢了分支、提交和思路 | 打包成胶囊，接手的人据此恢复现场 |
| 每个 Agent 各有一套界面和历史 | 统一到一个任务列表和一套审阅流程 |

## 核心功能

### 多 Agent 派活

- 内置 21 种 Agent 定义，支持自定义 ACP 或 CLI。Codex、Claude Code 和 Grok 使用原生驱动，其余通过 ACP 接入。
- WorkBuddy Code 使用「CodeBuddy」入口，默认运行 `codebuddy --acp`。请先完成本机 CLI 登录并确认支持该参数。
- 任务可以在隔离的 Git worktree、项目当前目录或临时会话中运行。
- 支持追问、运行中纠偏、命令审批和停止。中途换 Agent 会保留工作区，但会开启新的 Agent 会话。
- 审阅 Diff 后提交，默认排除疑似密钥文件。推送是独立的一步，不提供强制推送。

### 飞书提单与认领

- 在群里 @ 机器人即可提单。提单可写入飞书多维表，并进入待认领池。
- 可以只认领，也可以认领后直接打开已填好内容的 Agent 任务。
- 开启回写后，状态变化会同步到多维表。
- 需求文档可拆成带验收标准的条目，经人工确认后才会分发。

### 项目知识库

- 直接读取仓库里 `docs/` 和 `.ai/` 的 Markdown，文档随代码一起管理版本和评审。
- 支持全文检索、站内编辑和带原文链接的只读问答。
- 文档可以声明关联的代码，代码后来有改动时，文档会标为「需复核」。
- 团队可通过团队中心共享知识，并按环境分支保存不同快照。

### 胶囊接力

- 胶囊（团队 `#H-xx`，本机 `#L-xx`）记录项目、分支、提交、关键文件和说明。
- 接手的人可据此恢复一个隔离工作区。前提是相关提交已推送，且本机有这个项目。

### 团队中心

- 单个 Rust 程序加 SQLite，支持 Docker Compose 和裸机部署。
- 提供账号、邀请码、角色、项目授权、待认领池、胶囊和共享知识库。
- 产品、测试、运营同事不需要本地代码，也能提单和查阅项目知识。

### 全局搜索

按 **Ctrl+K**（macOS 用 **⌘K**）搜索任务、胶囊、知识库、飞书待处理和共享中心。可按来源、项目、状态和时间缩小范围，打开结果查看原条目。团队内容受登录状态和项目权限限制。

### 共享中心

1. 在「团队 → 共享中心 → 上架」选择通用或项目专属范围。从本机目录导入规则、技能，或用表单和 JSON 创建 MCP 模板。环境变量仅保留键名。
2. 桌面预览与 Hub 发布前复扫共用规则。疑似密钥和高危脚本会阻止发布。IP、设备标识和疑似提示词注入等警告需确认，修改内容后要重新检查。
3. 选定版本和目标产品，核对规则差异、技能文件与脚本、MCP 命令和冲突，再一键安装。MCP 凭据在本机填写。安装不会执行脚本。
4. 在条目里查看历史版本和操作记录。在本机「安装记录」钉住版本或卸载。更新只提示，由用户决定是否安装。

[25 套产品配置映射](crates/devpulse-core/src/agent_layouts.json) 用于发现目录、检查冲突和决定写入位置。各产品支持的内容类型不同，详见[安装边界与扫描规则](docs/store-install.md)。

### 多端备份与恢复演练

管理员在「团队 → 备份」设置恢复口令并保存加密恢复文件，初始化后生成首份快照。请分开离线保存文件与口令。在线桌面每 15 分钟检查并拉取最新加密快照，落盘回读校验后发送回执。管理员手动生成后续快照。

状态卡显示快照时间、大小、口令配置、健康状态和持有成员。副本数按最新快照近 24 小时内的回执统计。管理员可以在本机进行只读解密演练。演练不会重建服务器，运维仍需定期备份整个数据卷。

### 规则治理

- 查看本机 Agent 规则、Skills 和 MCP 中，哪些会作用于当前项目。
- 提示不同来源的规则冲突，按优先级裁决；Skills 和 MCP 可按项目启停。

### 额度与用量

- 派活前查看上下文账单，核对将附带的规则和文档。
- 按任务和模型统计 Token 用量，数据存在本机。
- 对提供官方查询接口的 Agent，展示额度窗口、套餐和重置时间；不支持的会注明。
- Agent 反复报同样的错或重复操作时暂停任务。只读分析有调用次数上限，可在设置中调整。

## 技术要点

- **Rust 核心：** 领域模型、派活引擎、团队中心和桌面壳都用 Rust 编写，界面为 Tauri 2 上的 React + TypeScript。
- **本地优先：** Agent 在仓库所在的电脑上运行，任务和对话存入本机 SQLite。
- **按设备追加日志：** 可选的多设备同步使用 GitHub 私有仓库。每台设备只写自己的日志，同一字段的冲突会保留双方版本，由你选择。
- **只读分析先行：** 分析和执行是两个独立阶段，只读限制通过各 Agent 的权限控制实现。
- **知识分级注入：** 必读规范在预算内附正文，其他相关文档只给索引，由 Agent 按需读取。具体数量取决于 Agent 和任务类型。
- **签名更新：** 应用在安装更新前校验签名。

## 架构

```text
 飞书群 / 文档                                  同事的桌面端
      │                                              │
      ▼                                              ▼
┌──────────────────────────────────────────────────────────────┐
│ 团队中心（可选，自托管）                       devpulse-hub  │
│ 账号 · 待认领池 · 胶囊 · 共享知识库 · SQLite                 │
└──────────────────────────────┬───────────────────────────────┘
                               │ HTTP + 事件流
┌──────────────────────────────▼───────────────────────────────┐
│ 桌面端                                     Tauri 2 + React   │
│ 任务 · 审阅 · 知识库 · 胶囊 · 用量                           │
├──────────────────────────────────────────────────────────────┤
│ devpulse-runner                                              │
│ Agent 驱动 · 工作区 · 上下文 · 行为保护 · 提交               │
├──────────────────────────────────────────────────────────────┤
│ devpulse-core                                                │
│ 领域模型 · SQLite 存储 · 同步 · 脱敏                         │
└──────────────┬────────────────────────────────┬──────────────┘
               ▼                                ▼
      本机 Agent 命令行                  本地 Git 仓库
```

| 路径 | 内容 |
| --- | --- |
| `crates/devpulse-core` | 领域模型、存储、同步与脱敏 |
| `crates/devpulse-runner` | Agent 驱动、Git、知识库与连接器 |
| `crates/devpulse-feishu` | 飞书协议、卡片与长连接 |
| `crates/devpulse-hub` | 团队中心服务端 |
| `apps/desktop` | Tauri 壳与 React 界面 |

### 数据去向

- Agent 会把提示词和相关代码发给对应的模型服务商，与在终端里直接使用时一样。
- DevPulse 使用命令行工具已有的登录状态，不读取、不复制其凭据文件。
- 团队中心保存账号、提单、胶囊、知识文档、上架包、加密快照与副本回执。胶囊和飞书结果卡片可能包含文件名或少量代码片段。

## 快速开始

### 在 Windows 上安装

目前预编译安装包**仅提供 Windows x64**。

1. 安装 Git 和至少一个 Agent 命令行工具，并完成登录。以 Codex 为例：
   ```bash
   npm install -g @openai/codex
   codex login
   ```
2. 从 [Releases](https://github.com/Timonx-xx/devpulse/releases) 下载 `DevPulse_…_x64-setup.exe`，不需要管理员权限。
3. 安装包暂无 Windows 代码签名证书，SmartScreen 可能弹出提醒。确认文件来自上述页面后，点 **更多信息 → 仍要运行**。
4. 打开 DevPulse，按首装检查完成配置。第一个任务可以这样试：添加一个项目，勾选「先只读分析」，让 Agent 说明项目结构。

其他 Agent、邀请码和飞书的配置见[首装引导](docs/getting-started.md)。

### 从源码运行

需要 Rust 1.95+、Node.js 22、pnpm 10 和 [Tauri 2 系统依赖](https://v2.tauri.app/start/prerequisites/)。桌面端也可在 macOS 上从源码构建。

```bash
git clone https://github.com/Timonx-xx/devpulse.git
cd devpulse/apps/desktop
pnpm install
pnpm tauri dev
```

在仓库根目录运行测试：

```bash
cargo test --workspace
pnpm --dir apps/desktop test
```

### 部署团队中心（可选）

```bash
docker compose up -d --build
curl http://127.0.0.1:7878/api/health
```

然后在桌面端的「团队」页创建首位管理员。在可信内网之外使用时请配置 HTTPS，详见[团队中心部署](docs/hub-deploy.md)。

已有部署请先冷备原卷，升级 Hub 并验证 `/api/health` 的 `features` 包含 `store_layouts` 和 `replica_backup`，再更新桌面。见[面板、Compose 与回滚步骤](docs/hub-deploy.md#7-多端备份上线与回滚)。

## 当前限制

- [v0.2.62 发布验证](https://github.com/Timonx-xx/devpulse/actions/runs/51786553746)覆盖自动化测试和构建。25 套映射未逐一真机验证，WorkBuddy Code 实际派活、生产团队多机分发及整机恢复均待现场验证。
- Agent 在你的电脑上运行。要接收飞书派活，电脑需开机联网，并保持 DevPulse 运行。
- 运行中的会话不能迁移到另一台设备。
- 没有按 Token 数强制拦截，大任务仍可能消耗较多额度。

## 文档

- [项目速览](docs/overview.md)
- [知识库约定](docs/knowledge-base.md)
- [飞书集成](docs/feishu-docs.md)
- [多设备同步](docs/github-sync.md)
- [用量与额度](docs/usage-and-quota.md)
- [构建与发布](docs/build-and-release.md)
- [协作规范](AGENTS.md)

## 致谢与许可

任务派发和多 Agent 工作流的设计受 [Hermesh](https://github.com/hermeshai/hermesh) 启发，详见 [NOTICE](NOTICE)。

项目尚未选定开源许可证，目前标记为 `UNLICENSED`。
