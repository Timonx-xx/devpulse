---
category: contract
tags: ["知识库", "派活", "多目录", ".ai"]
covers: ["crates/devpulse-runner/src/knowledge.rs", "crates/devpulse-runner/src/project.rs", "crates/devpulse-runner/src/prompts/base.md"]
---
# 项目知识库约定

知识库自动发现项目仓库内的 `docs/` 与根/子项目 `.ai/` 目录：每篇 Markdown 是一个条目，随代码一起提交和评审。DevPulse 不另存副本，也不上传内容。

## 多目录发现

- 递归发现项目根目录及深度 1～5 层子项目的 `docs/`、`.ai/`（兼容大小写与 `.ai/docs/` 嵌套目录），如前端用户端、前端管理端、后端各自维护的 `.ai/` 与 `docs/`。
- 自动跳过 `node_modules`、`target`、`dist`、`build`、`.git`、`vendor` 等依赖/构建目录以及符号链接。
- 只要项目根或任意子项目存在 `.ai/` 或 `docs/`，即视为已有知识库结构，不再提示缺少骨架或自动在根目录补骨架。
- 条目路径统一使用相对仓库根路径（如 `.ai/AGENT_RULES.md`、`frontend-admin/.ai/AGENT_RULES.md`、`backend/.ai/sop/deploy.md`、`docs/contracts/order.md`），并向下兼容历史不带 `docs/` 前缀的读取路径。

## 骨架自动创建

- 骨架包含：
  - `.ai/AGENT_RULES.md`（规范入口）
  - `.ai/sop/feature-delivery.md`（操作规程模板）
  - `docs/overview.md`（项目速览）
  - `docs/CHANGELOG.md`（变更记录）
  - `AGENTS.md`（根协作规范入口）
- 创建时只补缺失文件，绝不覆盖已有内容。
- 在“设置 → 规范与知识库”中可控制 **「新项目或无目录时自动创建 .ai 与 docs 骨架」**（默认关闭，需用户开启征得同意；关闭时添加项目或进入知识库页仍可手动确认一键补齐）。

## 文件头

写在文件最前面，全部可选：

```yaml
---
category: pitfall
tags: ["登录", "Safari"]
covers: ["src/auth/session.ts", "src/auth"]
verified: 1a2b3c4d5e6f
---
```

| 字段 | 含义 |
| --- | --- |
| category | `rule` 规范、`sop` 操作规程、`decision` 决策、`architecture` 架构、`pitfall` 故障复盘、`contract` 接口（旧称契约），其余归为 `guide` 参考文档。没写时按文件名与目录推断（`AGENT_RULES.md`、`sop/`、`decisions/`、`architecture/`、`pitfalls/`、`contracts/`） |
| policy / tier | 可选显式覆盖派活策略：`priority` / `normal` / `demoted` / `search_only`（或 `inject: false`、`search_only: true`） |
| tags | 标签 |
| covers | 这篇文档描述的代码：文件、目录或通配路径，相对仓库根目录 |
| verified | 最近一次人工核对时的提交，由“内容仍正确”按钮写入，不要手写 |

没写 `covers` 时，非流水/非快照条目正文里用反引号写出、且真实存在的文件路径会被当作关联代码。

## 分层权重与派活注入

| 层级 | 识别规则 | 派活注入策略 | 全文检索 |
| --- | --- | --- | --- |
| 派活必读（`priority`） | `AGENT_RULES.md` / `agent-rules.md`、`sop/` 目录或 `category: rule \| sop` | 优先注入；根 `AGENT_RULES` 与命中子项目的 `AGENT_RULES` 保底注入 | 参与（优先排序） |
| 常规（`normal`） | `decision`、`architecture`、`pitfall`、`contract`、`guide` | 按任务描述相关性注入 | 参与 |
| 变更流水（`demoted`） | `CHANGELOG.md`、`changes/`、`logs/`、`worklog/`、`变更流水` 等 | 显著降权（0.25x），不挤占规则与常规文档席位 | 参与（适当降权） |
| 历史快照（`search_only`） | `snapshots/`、`prd-snapshots/`、`archive/`、`history/`、`历史快照` 或 `inject: false` | **严格不注入** | 参与 |

- 派活按任务涉及的子项目精准注入：结合显式路径前缀、子项目目录词段、中英文端角色（如管理端/用户端/后端/前端）与规则标题/业务文档命中识别目标子项目，优先注入对应子项目的 `AGENT_RULES` 与 `sop`，不向无关子项目串注入规则。
- 按分层权重与任务描述的词语重合度挑选，最多 6 篇，每篇最多 1600 字；没有明显相关条目且无保底规则时不附带。
- 随首条消息、追问和新上下文发送，同一线程内不重复；运行中的纠偏和临时会话不附带。
- 需复核的条目会注明哪些代码改过，提醒 AI 先核对。
- 会话里会显示附带了哪些条目。可在“设置 → 规范与知识库”关闭。
- 读取的是任务工作目录里的 `docs/` 与 `.ai/`；使用隔离工作区时，未提交的文档不会被附带。

## 保鲜状态

| 状态 | 判断 |
| --- | --- |
| 与代码一致 | 文档最近一次提交（或 `verified`）之后，关联代码没有改动 |
| 需复核 | 之后关联代码有改动（含未提交的改动），或关联路径已不存在 |
| 未关联代码 | 没有可比对的路径 |
| 无法比对 | 不是 git 仓库，或文档还没有提交记录 |

保鲜比对覆盖所有已发现的 `docs/` 与 `.ai/` 目录。合并分支前，若改动触及某篇非快照文档声明的 `covers` 而文档没有一起更新，也会提示。

## 检索

空格分隔的词要全部出现，标题和标签命中排在前面，并结合分层权重排序。每次直接扫描文件，不建外置索引；单文件超过 512 KB 或目录深于 5 层的不参与。

## 知识库问答

在「项目知识库」顶部工具栏点击 **「问知识库」**（或在阅读任意文档时点击 **「问这篇」**）可展开右侧流式问答面板：

- **多 Agent 复用本机登录**：自动探测本机已安装的 CLI Agent（Codex / Claude Code / OpenCode / Gemini CLI），选择 Codex 时同时支持挑选模型与推理强度；所有 Agent 均复用本机官方登录，不读不存凭据。
- **自动带知识库检索上下文（发送前可编辑）**：按问题自动结合当前阅读文档（可选）、全文关键词检索与词元相关度筛选最相关条目，并附带知识库目录清单；针对“总结项目信息”等概览问题自动补齐 `docs/overview.md`、`.ai/AGENT_RULES.md` 与核心架构/接口条目。发送前可在输入框上方逐个删除默认附带文档、通过 **「+ 添加文档」** 搜索并自由勾选/取消项目内任意文档、清空或一键恢复默认推荐，发送时严格按编辑后的清单附带正文。
- **只读与流式展示**：问答默认只读（不修改代码，不污染左侧任务栏），回答与思考过程实时流式渲染，支持随时停止、点击引用标签跳转原文或一键「转任务…」。

## Apifox 接口（默认关闭）

安装支持导出的 CLI（已核对 apifox-cli 2.2.12 的命令参数），运行 `apifox auth login`。在「项目知识库 → Apifox」输入数字项目 ID，选择「启用并导入」。DevPulse 调用本机 CLI 导出主分支 OpenAPI 3.0 JSON，按 HTTP 方法和路径生成只读接口摘要，并保留接口名称与所属模块（取 Apifox 目录或首个标签，缺失时按路径前缀推断；此前导入的缓存需点一次「刷新并替换」才有真实模块名）。摘要含参数、请求和响应的主要字段，省略示例值、鉴权配置及深层嵌套结构。请避免在摘要和描述中写入敏感信息。

本机同仓库的 Git worktree 共享一份缓存，可搜索、问答。开启知识库派活注入后，匹配的条目会随任务发送给所选模型。仅手动刷新，超时 60 秒，失败保留原缓存。「关闭并清除接口」移除本机缓存，已发送的历史上下文不受影响。
