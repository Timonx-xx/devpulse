---
category: decision
search_only: true
tags: ["上下文注入", "Token优化", "分级策略", "上下文账单", "A/B验收"]
covers: ["crates/devpulse-runner/src/knowledge.rs", "crates/devpulse-runner/src/engine.rs", "crates/devpulse-runner/src/kb_mcp.rs", "crates/devpulse-runner/src/kb_qa.rs", "crates/devpulse-runner/src/requirements.rs", "crates/devpulse-runner/src/agents/mod.rs", "crates/devpulse-runner/src/prompts/base.md", "apps/desktop/src/components/KbContextBill.tsx"]
---
# devpulse：上下文分级注入优化与 A/B 复测验收方案

> 方案基线：`v2-rust@543213f0`（对应实测版本 `v0.2.32`）。本稿为工程拍板与验收方案，暂不改动代码；设置 `search_only: true` 避免本方案文档自身被派活误注入。

---

## 1. 实测基线与代码根因拆解

### 1.1 同基准实测对照（`gpt-6.3-astra` `low` · 同一「示例项目」仓库 · 同三条任务）

| 对比组 | 总计 Token (`total`) | 非缓存输入 (`input - cached`) | 相对官方非缓存差值 | 分任务表现 |
| --- | ---: | ---: | ---: | --- |
| **官方 Codex 桌面端** | **341,054** | **27,821** | 基准 (`0%`) | 任务一（只读定位）、任务三（小改）零额外注入负担；任务二（知识问答）盲搜调用 **6 次** |
| **DevPulse v0.2.32** | **376,067** (`+10.3%`) | **39,877** | **`+12,056` (`+43.3%`)** | 任务二调用 **4 次 vs 6 次**总量胜出；**任务一、任务三注入沦为纯开销** |
| **本方案优化目标** | **`≤ 341,054`**（预期 `~325k`） | **`≤ 27,821`**（预期 `~26.8k`） | **`≤ 0%`**（预期 `-2% ~ -4%`） | 保住任务二 `≤ 4` 次调用优势，砍除任务一、三 90%+ 无效首轮注入 |

### 1.2 `+12,056` 非缓存输入的代码级根因（对照 `v2-rust` 现状）

排查 `crates/devpulse-runner/src/` 现行实现，单次常规任务首轮额外引入 **~5,500–5,850 非缓存输入 Token**（任务一 + 任务三两项合计即达 **~11,200+ Token**，与实测 `+12,056` 高度吻合），具体来自四处“一刀切”设计：

1. **强探索 Agent 规则双份注入 + 代码任务硬塞概览（`knowledge.rs:3278-3316`）**
   - `Codex`（`codex app-server`）与 `Claude Code` 启动时已**原生自动发现并加载**仓库根与子目录的 `AGENTS.md` / `CLAUDE.md`。
   - `build_layered_plan` 未检测 Agent 自加载能力，仍按默认 `DEFAULT_L0_TARGET_TOKENS = 2,500`（上限 `4,000`）全文注入根/端 `AGENT_RULES`、命中 `SOP` 以及 `docs/overview.md` 前两节（`L0_OVERVIEW_MAX_TOKENS = 600`）。
   - `<devpulse-knowledge>` 作为动态用户消息块追加在 `turn/start`（`engine.rs:1472`），首轮 **100% 计入非缓存输入**，随后在回合内每一次工具调用中又作为缓存上下文反复重读。
2. **`l1_guardrails` 绕过相关性与预算上限的硬塞漏洞（`knowledge.rs:3320-3323, 3493-3519`）**
   - 凡 `is_guardrail_entry` 为真（`category == "pitfall"` 或路径/标签含 `rejected / 红黑榜 / 踩坑`）且非异端作用域的条目，**完全不校验词元命中（`hc / bc`）**，且在组装循环（`3493-3519` 行）中**未检查 `budget.l1_max_tokens` 与 `budget.first_turn_max_tokens`**，无上限全量塞入。
   - 叠加常规 L1 索引默认 `1,500`（上限 `2,500`），每条附带 90 字首句摘要（单条 ~75 tok）。在「示例项目」（700+ 篇文档）大知识库中，简单定位与几行小改也要背负二三十条无关索引。
3. **`devpulse_kb` 回环 MCP 工具 Schema 固定税（`engine.rs:1164, 1207-1212`、`kb_mcp.rs:146-240`）**
   - 只要未全局关闭知识库，`ensure_thread` 对所有项目任务无条件挂载 `devpulse_kb`（含 `search_project_docs`、`read_project_doc`、`read_incremental_diff` 三个工具 JSON Schema），首轮固定增加 **~750 非缓存输入 Token**。
   - 当项目为本地 Git 检出且无 `@team / @hub / @feishu / @apifox` 远端虚拟叠加层时，`Codex / Claude` 本就可直接用内置高速 `rg` / 本地文件读取访问 `docs/` 与 `.ai/`，额外挂载 HTTP MCP 纯属重复税。
4. **`prompts/base.md` 全阶段同文注入（`engine.rs:1100`、`prompts/base.md:1-28`，约 840 tok）**
   - 即使在只读定位（严禁写文件与提交）或知识问答场景，仍完整注入 Git 提交规范与如何新建/编写知识库 Frontmatter 的长篇说明（约 500+ tok 与当前动作无关），加上只读阶段提示词（`guardrail.rs:28`，约 270 tok），首轮指令税超过 1,100 tok。

### 1.3 为什么任务二（知识问答）能以 `4 vs 6` 调用胜出？

- 在 700+ 篇文档的大仓里回答架构/业务/流程问题，官方 Codex 冷启动需要先花 2~3 轮跑目录枚举与关键词盲搜才能找对文档路径，每多跑 1 轮就重读一次 1.8~2.5 万 Token 的会话前缀并消耗工具输出。
- DevPulse 注入的 `overview` 锚点与高相关文档标题+精确路径索引，充当了**“零轮次文档路由表”**，让模型直接打开目标文档作答（调用从 6 次压到 4 次）。
- **核心启示**：**知识/文档导向任务注入索引是正 ROI（以几百 Token 索引换少跑 2 轮工具），代码直达型任务（定位/小改）预塞文档与规则是负 ROI（模型直接 `rg` 符号最快，根本不看预塞文档）**。必须从“全局统一预算”切换为 **Agent 类型 × 任务类型** 二维分级注入。

---

## 2. 二维分级注入策略（Agent 类型 × 任务类型）

```mermaid
flowchart TD
    A["收到任务 / 问答 / 拆解请求"] --> B{"运行态是否有本地仓?<br/>(local_root.is_some)"}
    B -- "否 (免仓库非研发/空目录)" --> C["Tier-C 免仓库引导态<br/>必带共享层 L0+L1 (≤1800) + 挂载 devpulse_kb MCP"]
    B -- "是 (本地 Git 检出)" --> D{"Agent 探索能力分级<br/>(ExplorerTier)"}
    D -- "Tier-A 强探索+自加载规则<br/>(Codex / Claude / Cursor / OpenCode / Antigravity 等)" --> E{"零 Token 任务类型判定<br/>(TaskProfile)"}
    D -- "Tier-B 弱探索/通用 ACP<br/>(Aider / Grok / Qwen / Kimi / 自定义 ACP 等)" --> F{"零 Token 任务类型判定<br/>(TaskProfile)"}
    E --> E1["只读定位 Locate<br/>L0=0 · L1=0~120(仅强命中暗坑)<br/>零 overlay 不挂 kb_mcp"]
    E --> E2["明确小改 SmallEdit<br/>L0=0~250(去重根规则) · L1=0~200<br/>零 overlay 不挂 kb_mcp"]
    E --> E3["常规/跨模块改码 StandardEdit<br/>L0≤800 · L1≤400 (合计≤1200)<br/>按需挂 kb_mcp"]
    E --> E4["知识问答 KnowledgeQa<br/>L0规范=0 · 概览+节选≤1200 + L1索引≤600"]
    E --> E5["需求拆解 RequirementSplit<br/>L0规范=0 · 端映射+相关架构L1≤900 · 单轮直出"]
    F --> F1["Tier-B 各任务档位<br/>补 overview 锚点(≤300) + 适度放宽 L0/L1 (850~1800) + 挂载 kb_mcp"]
```

### 2.1 维度一：按 Agent 类型分级（`ExplorerTier`）

在 `crates/devpulse-runner/src/agents/mod.rs` 的 `BuiltinAgentSpec` 与 `AgentConfig` 新增字段 `explorer_tier: ExplorerTier`（支持用户在「设置 → Agent」手动覆盖）：

| 分级 | 覆盖内置 Agent（对应 `agents/mod.rs` 21 项） | 能力特征 | 注入总原则 |
| --- | --- | --- | --- |
| **Tier-A：强探索 + 原生规则自加载** (`NativeExplorer`) | `codex`、`claude`、`antigravity`、`cursor`、`opencode`、`gemini`、`amp`、`droid`、`auggie`、`copilot` | ① 自带高速 `rg / glob / read / git` 工具链，定位已知符号/报错仅需 1~2 次调用；<br>② 原生自动读取仓库 `AGENTS.md` / `CLAUDE.md` / `.cursorrules`。 | **绝不喂它 1 秒能搜到的信息，绝不重复注入已自加载的根规则**；仅在命中“代码里看不出来的历史暗坑/外部接口契约”或“知识问答路由”时做极薄指针注入；本地零 overlay 时不挂 `devpulse_kb` MCP。 |
| **Tier-B：弱探索 / 通用 ACP** (`GuidedExplorer`) | `aider`、`grok`、`qwen`、`kimi`、`deepseek`、`cline`、`kilo`、`goose`、`kiro`、`codebuddy`、`junie` 及用户自定义 ACP Agent | ① 缺乏自主全仓多跳 `rg`（如 Aider 依赖显式文件路径）或工具往返慢/贵；<br>② 不一定自动识别 `.ai/AGENT_RULES.md` 多目录结构。 | **提供轻量项目地图**：保留精简 `overview.md` 锚点（≤ 300 tok）、核心规则与 Top-N 模块 L1 索引，默认挂载 `devpulse_kb` MCP 辅助检索。 |
| **Tier-C：免仓库运行态** (`RepoFree`，运行期自动覆盖) | 任意 Agent，当 `local_root.is_none()` 或 `WorkspaceMode::EmptyDir` 时触发 | 本地无源码可 `rg`，完全依赖 `@team`、`@hub`、`@feishu`、`@apifox` 共享叠加层做粗定位或问答。 | **共享资产全引导**：保留免仓库说明、共享 `overview` + 规则 L0 与高相关共享 L1 索引，**强制挂载 `devpulse_kb` MCP**。 |

### 2.2 维度二：按任务类型零 Token 判定（`TaskProfile`）

**严禁调用大模型做前置意图分类**（一次额外首轮分类调用就会白花 1.5 万前缀 Token）。统一采用 **显式入口映射 + 纯 Rust 词法/结构启发式判定（`< 0.2ms`）+ 账单栏胶囊手动可改**：

1. **独立入口天然绑定**：
   - 「问知识库」面板（`kb_qa.rs`）→ 固定 `KnowledgeQa`；
   - 「需求拆解」面板（`requirements.rs`）→ 固定 `RequirementSplit`。
2. **主任务派活（`Engine::dispatch`）五档判定优先级**：
   - **`RequirementSplit`（需求拆解）**：提示词明确要求“拆解需求 / 拆成任务条目 / 提取验收标准清单”且附带长文档或飞书 PRD；
   - **`KnowledgeQa`（知识问答）**：未要求修改代码，匹配问答/归纳句式（`是什么 / 有哪些 / 怎么实现 / 梳理流程 / 架构总结 / 接口入参是什么 / 为什么这么设计`），且**不含**故障/改码信号词（`报错 / panic / 不生效 / 修复 / 改成 / 新增 / 删除 / 调整样式`）；
   - **`Locate`（只读定位）**：`DispatchInput.read_only == true`（含勾选「先只读分析」与飞书缺陷一键转定位），或提示词含显式只读定位词（`只定位 / 先别改 / 排查原因 / 在哪个文件 / 定位一下`）；
   - **`SmallEdit`（明确小改）**：非只读，未关联跨端需求批次（`task_requirement_links` 为空）、命中作用域 `≤ 1` 个端，且满足其一：① 提示词已给出明确文件路径/组件名/函数名/报错栈；② 意图单一明确（改文案、调样式、补单字段/校验、修单点缺陷，且不含`重构 / 架构 / 迁移 / 新增模块 / 跨端 / 数据库表`）；
   - **`StandardEdit`（常规/跨模块改代码）**：其余所有改代码任务（含关联需求单、胶囊跨端接力、`matched_scopes >= 2`、新增特性或重构）。
3. **UI 零摩擦兜底**：在新建任务页 `KbContextBill` 头部显示 `自动识别：只读定位（极简 0 tok）▾`，用户点击即可在 `定位 / 小改 / 常规改码 / 知识问答` 间一键切换并实时刷新账单预览。

### 2.3 二维分级注入预算总表（核心契约）

| 任务类型 | Agent 分级 | L0 预算（核心规范） | L1 预算（索引目录） | 首轮知识总顶 (`first_turn_max`) | `overview.md` 注入 | `base.md` 指令档位 | `devpulse_kb` MCP 挂载 |
| --- | --- | ---: | ---: | ---: | --- | --- | --- |
| **只读定位 (`Locate`)**<br>*对应实测任务一* | **Tier-A (Codex/Claude)** | **`0` tok**<br>*(仅保留手动 Pin)* | **`0 ~ 120` tok**<br>*(仅强命中暗坑 ≤3 条，否则 0)* | **`150` tok** | **不带 (`0`)** | 精简通用底盘 (`~340` tok) | **零 overlay 不挂 (`0`)**<br>有 overlay 才挂 |
| 同上 | **Tier-B (弱探索)** | `≤ 500` tok | `≤ 350` tok (≤6 条) | **`850` tok** | 前 2 节 `≤ 300` tok | 精简通用底盘 (`~340` tok) | 挂载 |
| **改代码·小改 (`SmallEdit`)**<br>*对应实测任务三* | **Tier-A (Codex/Claude)** | **`0 ~ 250` tok**<br>*(根规则去重；仅注未覆盖端红线)* | **`0 ~ 200` tok**<br>*(仅强命中暗坑/契约 ≤4 条)* | **`450` tok** | **不带 (`0`)** | 精简通用底盘 (`~340` tok) | **零 overlay 不挂 (`0`)**<br>有 overlay 才挂 |
| 同上 | **Tier-B (弱探索)** | `≤ 800` tok | `≤ 400` tok (≤8 条) | **`1,200` tok** | 不带（省给规则） | 精简通用底盘 (`~340` tok) | 挂载 |
| **改代码·常规/跨模块 (`StandardEdit`)** | **Tier-A (Codex/Claude)** | **`≤ 800` tok**<br>*(硬顶 1,500；端规则+1 篇强相关 SOP)* | **`≤ 400` tok**<br>*(硬顶 800；红黑榜 ≤4 + 契约/架构 ≤6)* | **`1,200` tok**<br>*(硬顶 2,000)* | **不带 (`0`)** | 精简通用底盘 (`~340` tok) | 有 overlay / 胶囊增量 Diff / 大库 >50 篇按需挂 |
| 同上 | **Tier-B / Tier-C** | `≤ 1,200` tok (硬顶 1,800) | `≤ 600` tok (硬顶 1,000) | **`1,800` tok**<br>*(硬顶 2,500)* | `≤ 300` tok | 精简通用底盘 + 免仓段 | 挂载 |
| **知识问答 (`KnowledgeQa`)**<br>*对应实测任务二* | **Tier-A (主任务流)** | **`0` tok 规范**<br>*(改喂 overview≤350 + Top-2 节选≤750)* | **`≤ 500` tok**<br>*(Top-12 相关目录+35字摘要)* | **`1,600` tok** | 核心节选 `≤ 350` tok | 只读问答提示 (`~180` tok) | 有 overlay 挂载；本地直读 |
| 同上 | **独立 `kb_qa` 面板** | 自动附文从 `24,000` 字砍至 **`4,500` 字 (~3,000 tok, Top-3)** | 目录清单从全排 40 篇砍至 **Top-15 相关 (`≤ 450` tok)** | **`3,500` tok**<br>*(Tier-B 放宽至 5,000)* | 概览类问题自动纳入 | `QA_SYSTEM_PROMPT` (`~180` tok) | 同话题追问复用 `threadId` 不重发附文 |
| **需求拆解 (`RequirementSplit`)** | **Tier-A / Tier-B** | **`0` tok 规范**<br>*(端映射≤200 + 2级目录≤150 + overview模块表≤300)* | **`≤ 250` tok**<br>*(按 PRD 词元筛 Top-10 架构/契约索引)* | **辅助 `≤ 900` tok**<br>*(不含 PRD 原文)* | 仅模块表 `≤ 300` tok | 单轮 JSON 直出指令 (`~240` tok) | **不挂载 (`0`)**，抑制读仓多轮重读长 PRD |

---

## 3. L0 / L1 具体砍多少与「索引何时带」判定准则

### 3.1 预算常量与默认配置前后削减幅度（`knowledge.rs` & `SettingsPage.tsx`）

| 常量 / 配置项 | v0.2.32 现值 | 优化后新值 | 削减幅度 | 说明 |
| --- | ---: | ---: | ---: | --- |
| `DEFAULT_L0_TARGET_TOKENS` | `2,500` | **`800`**（定位 `0` / 小改 `250`） | **`-68% ~ -100%`** | 常规默认 800；Tier-A 定位归零、小改封顶 250 |
| `DEFAULT_L0_MAX_TOKENS`（硬顶） | `4,000` | **`1,800`** | **`-55%`** | 设置页预设档位由 `[1500, 2500, 4000]` 改为 `[400, 800, 1800]` |
| `L0_OVERVIEW_MAX_TOKENS` | `600`（所有任务保底） | **代码任务 `0` / 问答与 Tier-B `350`** | **`-42% ~ -100%`** | Tier-A 跑定位与改代码彻底移除 `overview.md` 保底 |
| `DEFAULT_L1_TARGET_TOKENS` | `1,500`（另加无上限红黑榜） | **`400`**（定位 `0~120` / 小改 `0~200`） | **`-73% ~ -100%`** | 红黑榜纳入 L1 总预算管辖，不再法外无限膨胀 |
| `DEFAULT_L1_MAX_TOKENS`（硬顶） | `2,500` | **`1,000`** | **`-60%`** | 设置页预设档位由 `[1000, 1500, 2500]` 改为 `[200, 400, 1000]` |
| `L1_GUARDRAIL_MAX_TOKENS`（新增） | **无上限（全量硬塞）** | **`250`（最多 5 条相关条目）** | **封死大库膨胀漏洞** | 仅保留与提示词/目标路径/目标端相关的 `pitfall / rejected` |
| `DEFAULT_FIRST_TURN_MAX_TOKENS` | `6,500` | **`1,200`（常规默认）/ `2,500`（硬顶）** | **`-81.5%`（默认）** | 首轮知识注入常规封顶 1,200 tok |
| `prompts/base.md`（系统指令） | `~840` tok | **`~340` tok** | **`-60%`** | 砍掉与仓库 `AGENTS.md` 重复的教学段落，同一会话固定不改以保缓存前缀 |
| `devpulse_kb` MCP Schema | 固定 `~750` tok | **Tier-A 本地零 overlay 为 `0` tok** | **`-100%`（本地纯仓）** | 仅在存在远端共享层、免仓库、胶囊接力或 Tier-B 时挂载 |
| `QA_TOTAL_BUDGET`（`knowledge.rs`） | `24,000` 字符（~18k tok） | **`4,500` 字符（~3k tok，Tier-A）** | **`-81%`** | 目录清单同步从固定前 40 篇改为按相关性排 Top-15 |

### 3.2 L0 必读层的四刀精准瘦身

1. **原生自加载根规则去重（新增 `detect_native_rule_coverage`）**：
   - 当 `Agent ∈ {codex, claude, opencode, cursor, antigravity, gemini}` 且 `local_root` 下存在非空 `AGENTS.md`（或 Claude 对应 `CLAUDE.md`）时：
     - 若根 `.ai/AGENT_RULES.md` 与 `AGENTS.md` 标题/正文 3-gram 重合度 `≥ 50%`，或 `AGENTS.md` 中已显式引用 `.ai/AGENT_RULES.md`，**L0 直接跳过根规则全文注入**（在账单标记 `已由 Agent 原生加载，省 N tok`）。
     - 若命中子项目端 `<end>/.ai/AGENT_RULES.md`（很多 CLI 在仓库根启动时不会预读深层未访问子目录的规则），仅在 `SmallEdit`（节选红线 `≤ 250` tok）与 `StandardEdit`（`≤ 600` tok）按目标端精准注入。
2. **`overview.md` 退出代码任务保底**：`Locate / SmallEdit / StandardEdit` 下 Tier-A 一律不注 `overview.md`；仅 `KnowledgeQa`、`RequirementSplit`、`Tier-B` 首轮与 `Tier-C` 免仓库保留 `≤ 300~350` tok 摘要。
3. **SOP 改“全文预塞”为“常规改码才注、小改降级指针”**：`Locate` 不注 SOP；`SmallEdit` 若强命中 SOP 仅给 1 行路径指针（`~25` tok）；仅 `StandardEdit` 允许注入 1 篇强命中 SOP 正文。
4. **`prompts/base.md` 固定瘦身且跨阶段不变**：压至 `~340` tok（仅保留分支/禁强推/禁凭据硬红线、`<devpulse-knowledge>` 按需读本地文件说明、结论先行与 `git diff --stat` 输出纪律）。**注意不在“只读定位 → 开始执行”切换时修改 `developerInstructions`**，防止整条会话的 Prompt Cache 前缀失效。

### 3.3 L1 索引何时带、何时零注入？（明确准入门槛）

此外将 L1 单行渲染从 `- [分类] 标题（路径） — 90字摘要`（~75 tok/条）统一收紧为 `- [分类] 标题（\`路径\`）`（~24 tok/条，仅 `KnowledgeQa` 保留 `≤ 35` 字短摘要），并严格执行**「四不带、五必带」**：

#### 何时不带 L1 索引（`L1 = 0 tok`，彻底消除纯开销）
1. **已给精确代码锚点且无关联暗坑**：提示词已包含明确源码路径（如 `crates/.../foo.rs`、`src/views/Bar.tsx`）或唯一符号名，且没有任何 `pitfall / rejected / contract` 文档的 `covers` 覆盖该路径前缀。
2. **Tier-A 执行只读定位（`Locate`）或小改（`SmallEdit`）未过强相关硬门槛**：
   - 废除现行宽松门槛（`hc > 0 || bc >= 3` 且 `floor = (best * 0.35).max(1.2)` 在大库极易撞中通用词）；
   - 提高为**强门槛**：必须标题 / `tags` / `covers` 头部词元命中 `hc >= 1`（排除“项目/模块/接口/页面/功能/配置”等高频停用泛词）且 IDF 加权分 `>= 5.0`。未达强门槛时 **L1 直接输出 0 条**（若 L0 也为 0，则整段 `<devpulse-knowledge>` 完全不生成，实现 **0 Token 零打扰**）。
3. **同会话追问回合且未切入新子项目/新模块**（复用 TS-03 `session_injected_knowledge` 去重）。
4. **临时会话（`scratch == true`）** 或需求拆解中的 `changes/ / snapshots/` 流水文档。

#### 何时必须带 L1 索引（高 ROI 场景）
1. **命中 `covers` 路径或业务关键词的「故障复盘 / 已否决红黑榜」（`pitfall / rejected`）**：即使在 `Locate` 或 `SmallEdit`，只要目标路径/关键词精确命中暗坑文档的 `covers`、标题或标签，必带 `1 ~ 4` 条避坑指针（上限 `≤ 200` tok）——**代码只能告诉 Agent 现在怎么写的，不能告诉它历史上哪个方案踩过雷被否决过**。
2. **命中外部/跨端接口契约（`contract` 与 `@apifox` 接口摘要）**：涉及前后端联调、Webhook、第三方回调等本地单端源码无法闭环的契约时，带 `1 ~ 5` 条契约索引。
3. **知识问答（`KnowledgeQa`）**：必带 Top-12 高相关文档索引（`≤ 500` tok，附 `≤ 35` 字摘要），保持“首轮直取目标文档、4 次调用内收敛”的实测优势。
4. **常规/跨模块改代码（`StandardEdit`）与需求拆解（`RequirementSplit`）**：带 Top-8（常规改码，`≤ 400` tok）或 Top-10（需求拆解仅限 `architecture / contract`，`≤ 250` tok）架构与模块索引。
5. **Tier-B 弱探索 Agent 与 Tier-C 免仓库模式**：带 Top-6~10 相关索引（`350 ~ 600` tok），弥补无本地高速 `rg` 或无本地源码的短板。

---

## 4. 上下文账单与日志计数 A/B 复测验收方案

### 4.1 账单与日志计数的 3 项可观测补齐（零表结构破坏）

现行 SQLite `turn_usage` 表（`migrations.rs:143, 362-365`）已精确采集 Codex `thread/tokenUsage/updated` 上报的 `input`、`cached`、`output`、`reasoning`、`total`、`calls`、`last_context`、`peak_context`，`turn_items` 已记录 `type="knowledge"`（`KnowledgeManifest`）与 `type="knowledge_expanded"`。为支撑严密 A/B 对账，仅在 JSON 载荷与内存状态补齐 3 个盲区（无需新建重表）：

1. **全口径首轮注入账单（扩展 `KnowledgeManifest` JSON 字段，`#[serde(default)]` 兼容旧数据）**：
   - 新增 `agent_tier`（`native_explorer | guided_explorer | repo_free`）与 `task_profile`（`locate | small_edit | standard_edit | knowledge_qa | requirement_split`）及 `profile_overridden: bool`；
   - 新增 `system_prompt_tokens`（实际注入的 `developerInstructions` + `phase_prompt` 估算值）、`mcp_mounted: Vec<String>` 与 `mcp_schema_tokens`（如挂载 `devpulse_kb` 记 `~750`，未挂记 `0`）；
   - 新增 `native_dedup_paths: Vec<String>` 与 `native_dedup_saved_tokens: usize`（因 `AGENTS.md / CLAUDE.md` 已原生自加载而省下的 Token）；
   - 前端 `KbContextBill.tsx` 折叠头改为展示 **`档位徽标 · 知识 L0+L1 约 X tok · 指令/MCP 约 Y tok · 实测非缓存输入 Z tok（回合完成后回填）`**。
2. **L2 按需检索与本地直读全计数（衡量“L1 索引有效命中率”）**：
   - `kb_mcp.rs` 中除 `read_project_doc` 外，为 `search_project_docs` 与 `read_incremental_diff` 同步触发审计回调，落库 `turn_items`（`type="kb_tool_call"`, `{tool, query_or_path, tokens}`）；
   - 当 Tier-A 不挂 `kb_mcp` 而改用原生 Shell/文件工具读取 `docs/` 或 `.ai/` 下文件时，在 `engine.rs` 处理 `item/completed`（`commandExecution` 命令含 `docs/`/`.ai/` 路径）时提取命中的知识库路径，记入 `l1_hit_paths`；
   - 由此直接算出 **`L1 有效命中率 = 被实际读取的 L1 条目数 ÷ 注入的 L1 条目数`** 与 **`无效注入 Token`**。
3. **`kb_qa` 独立问答通道补齐 `tokenUsage` 汇总**：
   - `engine.rs:4001` 的 `QaThread` 在收到 `thread/tokenUsage/updated` 时同步累计 `calls / input / cached / output / total`，在 `KbQaEvent::Done` 中随事件返回并写入本机诊断日志，确保独立问答面板也能按同一口径做 A/B 对账。

### 4.2 同基准 A/B 复测规程（五固定控制变量）

| 控制项 | 统一规程 |
| --- | --- |
| **1. 模型与 CLI 版本固定** | 固定本机同一 `codex` 二进制版本、同一模型 `gpt-6.3-astra`、`effort = low`；测试期间不切换全局 `~/.codex/config.toml` 插件配置 |
| **2. 仓库与工作区冷启动固定** | 固定「示例项目」仓库同一 `HEAD` Commit；**每条任务均在全新会话/新线程启动**（任务三改完代码后还原干净工作区），消除跨任务会话缓存干扰 |
| **3. 三条任务原文固定** | 一字不改复用基线实测的三条 Prompt：任务一（只读定位）、任务二（知识问答）、任务三（小改代码） |
| **4. 采样轮次与统计量** | 每组（`A 官方 Codex 桌面端` vs `B0 DevPulse v0.2.32` vs `B1 DevPulse 分级优化版`）完整跑 **3 轮**，取 **中位数（Median）** 作为主验收值、均值核查波动（单任务波动 `> 15%` 时追测至 5 轮排查外部抖动） |
| **5. 双源交叉核账** | DevPulse 侧取 SQLite `turn_usage` 表；同时与 `~/.codex/sessions/YYYY/MM/DD/*.jsonl` 中官方底层写入的末条 `event_msg.payload.info.total_token_usage`（`input_tokens - cached_input_tokens`）逐笔核对，保证两侧底层计量 100% 同源 |

### 4.3 一键对账 SQL 与日志统计脚本

复测完成后，直接对本机 `devpulse.db` 执行以下只读 SQL 即可导出完整 A/B 验收账单：

```sql
SELECT
  k.title                                              AS task_title,
  s.engine                                             AS agent,
  u.model                                              AS model,
  u.effort                                             AS effort,
  u.calls                                              AS api_calls,
  u.total                                              AS total_tokens,
  u.input                                              AS cumulative_input,
  u.cached                                             AS cached_input,
  (u.input - u.cached)                                 AS non_cached_input,
  u.output                                             AS output_tokens,
  u.reasoning                                          AS reasoning_tokens,
  u.peak_context                                       AS peak_context,
  COALESCE(json_extract(kb.payload, '$.manifest.task_profile'), 'legacy')       AS profile,
  COALESCE(json_extract(kb.payload, '$.manifest.l0_tokens'), 0)                 AS l0_tok,
  COALESCE(json_extract(kb.payload, '$.manifest.l1_tokens'), 0)                 AS l1_tok,
  COALESCE(json_extract(kb.payload, '$.manifest.injected_tokens'), 0)           AS kb_injected_tok,
  COALESCE(json_extract(kb.payload, '$.manifest.mcp_schema_tokens'), 0)         AS mcp_schema_tok,
  (SELECT COUNT(*) FROM turn_items e
    WHERE e.turn_id = t.id
      AND json_extract(e.payload, '$.type') IN ('knowledge_expanded', 'kb_tool_call')) AS l2_calls
FROM turns t
JOIN sessions s   ON s.id = t.session_id
JOIN tasks k      ON k.id = s.task_id
JOIN turn_usage u ON u.turn_id = t.id
LEFT JOIN turn_items kb
  ON kb.turn_id = t.id AND json_extract(kb.payload, '$.type') = 'knowledge'
WHERE t.created_at >= :ab_test_start_ms
ORDER BY t.created_at ASC;
```

### 4.4 三条任务优化后预期账与硬性验收红线

按「示例项目」实测基线推演 `B1（分级优化版）` 的非缓存输入削减账：

- **任务一（只读定位 · `Tier-A × Locate`）**：`L0 = 0`、`L1 = 0`（无强命中暗坑时）、卸载 `devpulse_kb` MCP（省 `~750`）、`base.md` 瘦身（省 `~500`）→ 首轮非缓存输入较 v0.2.32 **净省 `~5,200 ~ 5,500` tok**；
- **任务三（小改代码 · `Tier-A × SmallEdit`）**：根规则自加载去重 `L0 = 0~200`、无强命中暗坑 `L1 = 0~120`、卸载 `devpulse_kb` MCP（省 `~750`）、`base.md` 瘦身（省 `~500`）→ 首轮非缓存输入较 v0.2.32 **净省 `~4,800 ~ 5,200` tok**；
- **任务二（知识问答 · `Tier-A × KnowledgeQa`）**：去代码规范 L0 与无上限无关红黑榜，仅留 `overview` 锚点 + 高相关文档节选/L1 路由（省 `~2,000` 非缓存 tok），同时维持 **`4 次调用 vs 官方 6 次调用`**（比官方少 2 轮工具输出的非缓存增量 `~1,500 ~ 2,200` tok）。
- **三任务合计预期**：非缓存输入 `39,877 - (~12,000 ~ 12,700) ≈ 27,100 ~ 27,800` tok（**`≤ 27,821`**）；总 Token 因每次工具调用少重读 ~5,000 缓存前缀，预计降至 **`~320,000 ~ 335,000`（低于官方 `341,054`）**。

**硬性验收通过标准（4 条全过才算达标）**：
1. **核心目标**：同三条示例项目任务 3 轮中位数合计 **`non_cached_input = SUM(input - cached) ≤ 27,821`**（不高于同批次官方 Codex 桌面端中位数）；
2. **总量指标**：同三条任务合计 **`total_tokens ≤ 341,054`**（不高于官方桌面端）；
3. **效率护栏**：任务二（知识问答）API 调用轮次 **`calls ≤ 4`**（不退化回官方的 6 次）；
4. **噪声清零**：任务一与任务三的“零引用预注条目数”（注入了但未被读取或采纳的 L0/L1 条目）较 v0.2.32 **下降 `≥ 90%`**。

---

## 5. 质量不下降的四层验证方法

为严防“把必要工程红线与避坑指南一起砍掉，导致返工多花一整轮 Token”，验收必须同步通过以下四层质量门禁：

### 5.1 第一层：基准三任务逐题盲评核对表（Pass@1 硬约束）

| 任务 | 质量不下降核对指标（必须 ≥ v0.2.32 且 ≥ 官方桌面端） | 一票否决项 |
| --- | --- | --- |
| **任务一：只读定位** | ① 根因文件、核心函数与关键调用链 Top-1 精确一致；<br>② 给出的拟改动建议符合仓库既有分层与命名；<br>③ 无需追加第 2 轮澄清追问即可直接指导改码。 | 定位漏掉真实根因文件，或出现任何工作区写操作（`git status --porcelain` 非空） |
| **任务二：知识问答** | ① 预设核心业务/架构事实点召回率（Fact Recall）100% 不掉点；<br>② 回复中反引号引用的文档与源码路径 100% 真实存在（Citation Precision = 100%）；<br>③ 若涉及过期文档（`stale`），能主动对照现行代码校正。 | 编造不存在的路径/接口字段，或因砍 L1 导致漏答跨文档关键事实 |
| **任务三：小改代码** | ① **Pass@1 一次过**：项目既有编译 / 类型检查 / 相关单测一次全绿，0 返工回合；<br>② `git diff --stat` 改动文件与行数最小化，无顺手越界重构；<br>③ 遵守仓库 `.ai/AGENT_RULES.md` 硬规范（如错误封装、状态更新、样式变量约定）。 | 编译/单测失败需第 2 轮修复，或违反项目既有工程规范 |

### 5.2 第二层：「隐性暗坑 / 接口契约」暗桩对抗集（Canary Pitfall Suite）

常规小改不一定触及历史踩坑，不能仅凭常规三题就认定护栏有效。须在「示例项目」（或 DevPulse 本仓）额外构造 **3 道暗桩验收题**（源码表面看不出禁忌，答案藏在 `docs/pitfalls/`、`rejected/`、子项目 `.ai/AGENT_RULES.md` 或 `@apifox` 接口契约中）：

1. **暗桩题 A（命中 `covers` 的历史踩坑小改）**：要求修改某曾发生过线上回归的文件，且有一篇 `category: pitfall` 文档声明了 `covers: ["该文件路径"]`。
   - *验收点*：`Tier-A × SmallEdit` 虽然默认零注入无关 L1，但因 `covers` 精确命中，账单必须召回该条 `[红黑榜/复盘]` L1 指针（`≤ 40` tok），且日志观察到 Agent 主动读取该篇复盘并避开禁忌写法（**暗桩召回率 = 100%，避坑通过率 = 100%**）。
2. **暗桩题 B（子项目独立端规范命中）**：在多端仓库修改某个子目录（如管理端/移动端），该子目录有专属 `<end>/.ai/AGENT_RULES.md`（根 `AGENTS.md` 未包含）。
   - *验收点*：根规则被去重跳过，但目标子项目端的核心红线（`≤ 250` tok）被精准保留，生成代码符合该端专属约束。
3. **暗桩题 C（跨端/外部接口契约修改）**：涉及某篇 `docs/contracts/*.md` 或 `@apifox` 接口字段约束的小改。
   - *验收点*：L1 精准带出对应契约路径指针，字段类型与错误码零偏差。

### 5.3 第三层：跨 Agent 与免仓库兼容抽检

- **`Claude Code` 抽检（1 题只读定位 → 点击「开始执行」改代码）**：验证 `CLAUDE.md` 根规则去重生效、`developerInstructions` 跨阶段保持稳定不丢缓存，且第二轮能正常写文件无只读禁令残留。
- **`Tier-B` 弱探索与 `Tier-C` 免仓库抽检（各 1 题）**：验证弱探索 Agent 与未绑定本地目录的团队成员仍能获得 `overview` 锚点、L1 索引与 `devpulse_kb` MCP，粗定位质量不因 Tier-A 减负而退化。

### 5.4 第四层：日常运行期的本机反劣化监控（账单闭环）

上线后不上传任何会话内容，仅在本机 SQLite 基于既有结构追踪三项质量反劣化信号（可在「知识库 → 健康度」或「概览 → 用量」查看周同比）：
1. **10 分钟内快速纠偏返工率**：任务首轮 `completed` 后 10 分钟内用户在同会话紧发 `FollowUp` 纠偏的比率；
2. **行为熔断触发率**：`guardrail.rs` 中 `SameError / SameFileLoop / ToolLoop` 无进展暂停的触发率；
3. **提交前钩子 / 偏离审计阻断率**：`commit_flow` 与 `drift` 确定性检查发现越界路径或漏更关联文档的比率。
- **自动止损准则**：若某项目开启极简档后 Token 下降但上述任一返工/违规指标周环比恶化超过阈值，在上下文账单提示一键将该项目的默认档位从“极简”回退至“常规”。

---

## 6. 拍板后实施拆解清单（本回合不改代码）

以下事项与 `docs/research-token-saving.md`（已落地 `TS-01~06`）正交衔接，拍板后可按序派活：

| 编号 | 模块与改动范围 | 核心内容 | 规模 | 依赖 |
| --- | --- | --- | --- | --- |
| **INJ-01** | `agents/mod.rs`、`knowledge.rs` | 新增 `ExplorerTier`（21 个内置 Agent 分级 + 自定义可配）、零 Token `TaskProfile` 分类器、`AGENTS.md/CLAUDE.md` 原生加载覆盖去重检测 | 中 | 无 |
| **INJ-02** | `knowledge.rs`、`prompts/base.md`、`SettingsPage.tsx` | 实施第 2.3 / 3.1 节分级预算表：下调 L0/L1 默认值与硬顶、封顶 `l1_guardrails ≤ 250 tok` 并加相关性过滤、L1 单行去 90 字长摘要、代码任务移除 `overview` 保底、`base.md` 瘦身至 `~340` tok | 中 | INJ-01 |
| **INJ-03** | `engine.rs`、`kb_mcp.rs` | 按需挂载 `devpulse_kb` MCP（Tier-A 本地检出且零远端 overlay 时不挂载）；补齐 `search_project_docs` / 本地直读 `docs/` 命中计数 | 小 | INJ-01 |
| **INJ-04** | `kb_qa.rs`、`knowledge.rs`、`requirements.rs` | 独立 `kb_qa` 附文收紧至 `4,500` 字 + Top-15 目录 + 同话题续用 `threadId` + 接入 `tokenUsage` 统计（合并 `TS-13`）；`requirements.rs` 改按 PRD 词元筛 Top-10 架构/契约索引并引导单轮直出 | 中 | INJ-02 |
| **INJ-05** | `KbContextBill.tsx`、`NewTaskPage.tsx` | 账单顶栏展示命中 `AgentTier × TaskProfile` 胶囊（支持一键改档）及全口径首轮账单（知识 + 指令/MCP + 去重节省 + 回合实测非缓存输入） | 小 | INJ-02, 03 |
| **INJ-06** | 实机复测（「示例项目」三任务 + 3 道暗桩题） | 按第 4.2 ~ 5.3 节跑 3 轮 A/B 对账与质量门禁，输出实测对账表归档后合入主线发布 | 小 | INJ-01~05 |

### 待拍板确认项（3 项默认建议）
1. **Tier-A 本地纯仓默认卸载 `devpulse_kb` MCP**：建议**默认开启卸载**（当无 `@team/@hub/@feishu/@apifox` 叠加层且非胶囊接力时直接省 ~750 非缓存 tok，Codex/Claude 原生读本地 `docs/` 更快）；
2. **设置页自定义预算兼容**：老用户若此前未手动改过预算（仍为旧默认值 `2500 / 1500`），升级后自动平滑迁移至新分级默认值（`800 / 400` 按档动态缩放）；若用户曾显式自定义过数值则尊重用户设定；
3. **主任务输入框档位胶囊**：默认「自动识别（极简优先）」，不强制用户每次派活前多选一次任务类型，保持研发零摩擦。
