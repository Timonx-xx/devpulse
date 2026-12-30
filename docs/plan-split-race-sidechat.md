---
category: decision
search_only: true
tags: ["分屏", "赛马", "只读边聊", "SideChat", "多模型并行", "worktree隔离", "个人工作台", "两周落地"]
covers:
  - "crates/devpulse-core/src/model.rs"
  - "crates/devpulse-core/src/store/migrations.rs"
  - "crates/devpulse-core/src/store/mod.rs"
  - "crates/devpulse-runner/src/engine.rs"
  - "crates/devpulse-runner/src/git.rs"
  - "crates/devpulse-runner/src/kb_qa.rs"
  - "crates/devpulse-runner/src/auto_archive.rs"
  - "apps/desktop/src-tauri/src/lib.rs"
  - "apps/desktop/src/App.tsx"
  - "apps/desktop/src/store.ts"
  - "apps/desktop/src/layout.ts"
  - "apps/desktop/src/shortcuts.ts"
  - "apps/desktop/src/styles.css"
  - "apps/desktop/src/pages/NewTaskPage.tsx"
  - "apps/desktop/src/pages/TaskPage.tsx"
  - "apps/desktop/src/pages/OverviewPage.tsx"
  - "apps/desktop/src/components/Sidebar.tsx"
  - "apps/desktop/src/components/ModelPicker.tsx"
  - "apps/desktop/src/components/ThreadAnnotations.tsx"
---
# devpulse：分屏、同题赛马与只读边聊（Side Chat）两周落地设计方案

> **方案基线**：主仓 `1dc6d8f`（`2026-12-30`），参考未合并分支四份个人版竞品报告（`docs/report-personal-vs-competitors-{codex,claude,antigravity,grok}.md`）。本回合仅产出可直接派发开发的设计规格，不改动业务代码；设置 `search_only: true` 防止方案文档自身在常规派活时被误注入首轮上下文。

---

## 0. 一页纸决策收口摘要

| 维度 | 1. 主窗口分屏（Split Workspace） | 2. 同题多模型/多 Agent 赛马（Race） | 3. 只读边聊（Side Chat） |
| --- | --- | --- | --- |
| **竞品对标与取舍** | 对标 **Hermesh v0.9 拖拽边缘分屏**，吸收 **Orca `1px` 静谧灰阶分隔**；**不做** Orca 无限嵌套 IDE 终端/浏览器标签树，限定**最多 `2 列 × 2 行 = 4 格`**（两周 MVP 不开多 OS 独立 WebView 进程，保内存与启动速度）。 | 对标 **T3 Code `Shift`-click 多选模型同题并行** + **Orca 多 worktree 赛跑**；**不做** AI 拟人评委自动选优，由客观指标（耗时/Token/`+/-`/测试退出码/偏离检测）+ 跨方案同文件 Diff 横评辅助开发者一键选定合并。 | 对标 **Hermesh v0.9 只读边聊** + **T3 Code `/btw` `/side` 旁聊**；依附主任务并共享其实时工作目录（`session.cwd`），**零新建 worktree**，三层只读锁 + `GIT_OPTIONAL_LOCKS=0` 绝不打断主 Agent、绝不污染主会话 `turns`。 |
| **默认简洁与渐进披露** | 单格态零标签栏、零额外边框，与现行单任务页像素一致；通过**拖侧栏任务入主区四边**、`Alt/中键` 点任务、顶栏 `分屏 (Mod+\)` 渐进展开。 | 首屏仍为清爽单选 `AgentPicker + ModelPicker`；按住 `Shift` 点模型/Agent、或点模型栏右侧 `+` 轻入口才展开 `2~4` 路参赛胶囊条。 | 默认不占右栏；通过**会话划选文字浮条 `[边聊]`**、主输入框 `/btw ` 前缀自动分流、改动文件头 `[边聊问此文件]` 或顶栏气泡 `Mod+Shift+;` 按需滑出。 |
| **个人零团队优先** | 纯前端本机布局状态（`localStorage["dp.splitLayout.<spaceId>"]`），零服务器、零 SQLite 迁移即可运行。 | 本机 SQLite 表 `race_groups` + `race_entries`（迁移 `0018`，**不进 `change_log`**），每个选手本质是标准 `Task + Worktree`，个人本地 SQLite 100% 闭环；团队空间挂起过程回写，仅胜出方案回写胶囊/飞书。 | 本机 SQLite 表 `task_side_chats` + `task_side_messages`（迁移 `0019`，**不进 `change_log`**），不在左栏任务树与概览待处理计数刷屏；结论一键 `[带回主对话]`（入引用条）或 `[转独立任务]`。 |
| **包体与性能门禁** | **0 新增 npm 运行时库**（复用 76 行 `Splitter.tsx` + CSS Grid + `@container`）；`Delta` 事件 `16ms rAF` 合批 + 按 `taskId` 精准订阅 + 非焦点长会话历史折叠。 | 同仓 `git worktree add` 串行拿锁建树（锁死同一 40 位 `base_commit` SHA）+ 多路 Agent 并发派发；发车前联动 `auto_archive` 做磁盘与 worktree 配额预检；合并后一键快照归档释放落选 dirty worktree。 | Codex 复用既有单一共享 `codex app-server` 的 `read-only + ephemeral` 线程；Stream/ACP 按需拉起只读单轮子进程，空闲即回收，0 常驻守护进程开销。 |

---

## 1. 仓库现状审计与竞品报告交叉基线

### 1.1 现行代码底座能力与缺口定位

| 模块 | 仓库已有能力（文件与行号实证） | 落地三项功能的精确缺口 |
| --- | --- | --- |
| **会话模型与多任务并发** | 1. 领域层次 `Space → Project → Task → Session → Turn → TurnItem`（`crates/devpulse-core/src/model.rs:133-287`），`TurnItem` 只追加，流式 `Delta` 只推事件不落库。<br>2. `Engine` 已支持**本机多任务后台真并发**：Codex 共享单一 `app-server` 按 `threadId` 路由（`crates/devpulse-runner/src/engine.rs:11, 869`），ACP（`acp_sessions: HashMap`）与 Claude/Grok（`claude_sessions: HashMap`）按会话隔离。<br>3. 前端 `apps/desktop/src/store.ts:88-93` 中 `details`、`live`、`jobs` **已是 `Record<taskId, ...>` 多实例字典**。 | 1. `store.ts:13-34` 的 `view: View` 与 `App.tsx:266-303` 只能挂载单个 `<TaskPage>`。<br>2. `TaskPage.tsx:58, 134, 730` 耦合了全局 `window.innerWidth >= 1180`、全局单布尔 `layout.setPanel(!!panel)` 与单实例居中 `conv-split`。<br>3. `store.ts:822` 高频 `delta` 逐条触发 `subs.forEach`，4 格同跑流式时需加 `rAF` 帧内合并。 |
| **Worktree 隔离、配额与合并** | 1. `engine.rs:2284-2307` + `git.rs:536-573`：隔离任务在 `<exec_dir>/worktrees/<slug>-<short8>` 建 worktree 与 `devpulse/<short8>` 分支，支持 `NewTask.base_ref` 指定基准引用并记录 `base_commit`，已处理 Windows `core.longpaths` 与短路径联接点回写（`git.rs:495-533`）。<br>2. `auto_archive.rs:22-29`：内置 worktree 配额（默认 `10 GB` / `20 个`）与干净工作区自动释放、保留分支随时 `reattach_worktree`（`git.rs:614`）。<br>3. `TaskPage.tsx:2009-2114` + `GitPage.tsx:218-246` + `git.rs:2133-2267`：已有「一键提交（`CommitDialog` 含敏感文件排除与 `.ai/changes/` 归档）→ `gitPreMergeCheck` + `DriftPreActionDialog` 偏离审计 → `git merge --no-ff`（自动打 `refs/devpulse/undo/<ms>` 撤销点并支持 `undo_to` 回滚）」。 | 1. 同一仓库并发调 `git worktree add` 会碰撞 `.git/config.lock`；且若不预先解析固定 SHA，主仓 HEAD 变动会导致各路基线漂移。<br>2. 缺少把 `2~4` 个同题任务绑定为一组的 `race_groups` 模型、聚合通知防刷屏机制及跨 worktree 同文件 Diff 横评接口。<br>3. 落选 worktree 常含未提交脏改动，现行 `remove_worktree(force=false)`（`git.rs:682`）与 `auto_archive` 会跳过，缺少选定胜出者后的一键安全清理闭环。 |
| **概览页与任务栏** | `OverviewPage.tsx:161-225` 提供待处理内联审批、`LinkMap` 链路图与进行中实时步骤摘要；`Sidebar.tsx:299-360` 提供按状态/项目/Agent/日期分组、三点波浪运行灯与 `merged/pushed` Git 交付徽标。 | 侧栏与概览目前将同题多路任务视为零散独立行，缺少赛马组折叠标识（`🏁 赛马 2/3`）、侧栏拖入分屏手势、`Alt`/右键分屏打开，以及分屏多焦点下的 `markUnread` 可见性协同。 |
| **任务页、选字标记与只读问答** | 1. `TaskPage.tsx:266-352` + `ThreadAnnotations.tsx:10-222`：已有会话选字浮条（`回复` / `标记`）、`ComposerQuoteStrip` 引用回复条与右侧四选一抽屉（`info | jobs | highlights | changes`）。<br>2. `kb_qa.rs:297-980` + `engine.rs:7629-7759`：已有 `codex`（共享 `app-server` 的 `read-only + ephemeral` 线程续聊）、`claude`/`opencode`/`gemini`/`grok`/`acp` 只读流式执行能力。 | `kb_qa` 仅服务 `DocsPage` 知识库问答：内存态按项目暂存（重启即丢）、`cwd` 固定指向主仓（读不到当前任务隔离 `worktree` 内未提交新代码）、不带主会话摘要/选字引用，也无「带回主对话 / 转独立任务」闭环。 |
| **胶囊/快照与需求拆解** | 1. `CapsulesPage.tsx:46-57, 170-180`：个人空间提供本机快照 `#L-xx`（存 `localStorage`），团队空间提供协作胶囊 `#H-xx`，回合结束由 `capsuleAutoSync.ts` 自动回写。<br>2. `RequirementSplitPanel.tsx` + `migrations.rs:248-341`：支持拆解需求批次，任务关联 `task_requirement_links`（验收标准、允许/禁止改动路径、基线哈希）并在提交/合并前跑 `drift` 审计。 | 1. 从需求条目/飞书/胶囊进入 `NewTaskPage` 发起赛马时，需将同一份 `task_requirement_links` 复制给全部参赛任务作为统一验收尺子。<br>2. 团队胶囊关联任务若开启赛马，必须拦截 N 路完成时的并发自动回写，收敛为仅胜出方案回写。 |

### 1.2 四份未合并竞品报告结论提炼（指导设计边界）

综合 `c3d79cfd`（Grok 版）、`6ac11cc8`（Antigravity 版）、`af8879dc`（Claude 版）、`6745d760`（Codex 版）四份十维对照报告：
1. **守住 Tauri 2 + 全 Rust 轻量工程护栏护城河**：T3 Code、Orca、Hermesh 均为 Electron 多进程底座；DevPulse 的核心差异化在「项目知识库 L0–L3 预算账单 + 先只读后执行 + 需求偏离审计 + 本地安全合并撤销点」。三项新功能必须**零重型依赖嵌入既有工作流**，把「赛马 → 偏离检测 → 安全 `--no-ff` 合并（带撤销点）」打造成竞品没有的闭环优势。
2. **警惕 Orca 概念过载**：报告一致指出 Orca 五段式壳层 + 任意窗格树功能强但上手门槛高；DevPulse 分屏必须向 Hermesh v0.9 看齐——**默认单视图零打扰，有界 4 格网格，关闭分屏格只关视图不停后台任务**。
3. **赛马与边聊高度契合节省额度诉求**：赛马若结合 DevPulse 独有的「先看方案（只读分析）」开赛，可先用极低 Token 让 3 个模型同题出方案，挑中 1 家再放开写权限改码；边聊让支线查证不再污染主会话上下文，避免主会话每轮重复携带数千 Token 支线问答历史。

---

## 2. 功能一：主窗口分屏（Split Workspace）

### 2.1 用户路径（User Paths）

1. **默认态（零感知）**：启动应用或新建/点开任意任务时，界面与现行单任务模式 **100% 一致**（无标签栏、无多余窗格头），仅在任务页 `Toolbar` 右侧提供一枚 `分屏` 图标按钮（悬停提示：`向右分屏（⌘\ / Ctrl+\）`）。
2. **开启分屏的 4 条渐进路径**：
   - **拖拽投放（主力直觉路径）**：在左侧栏按住任意任务行拖动超过 `6px` 阈值，主内容区浮现五向投放热区（`左半` / `右半` / `当前列上半` / `当前列下半` / `中心替换当前焦点格`）；拖到边缘松手即并排展开。
   - **修饰键 / 中键快开**：在侧栏 `Alt + 左键`（macOS `⌥ + 左键`）或 `鼠标中键` 点击任务行，直接在右侧分屏格打开该任务。
   - **右键菜单精确投放**：侧栏任务右键菜单新增 `在右侧分屏打开`、`在下方分屏打开`（已处于分屏时额外提供 `在当前焦点格打开`）。
   - **快捷键与顶栏按钮**：
     - `Mod + \`：向右新增一列分屏（新格打开轻量槽位选择器 `QuickSlotPicker`：列出运行中/待处理/最近任务，顶部支持一键 `+ 在此格新建任务`）；
     - `Mod + Shift + \`：将当前焦点所在列上下拆为两格（该列已有 2 行时若总列数为 1 则改为向右拆列，满 4 格时 Toast 提示“最多同时并排 4 个会话窗格”）；
     - `Mod + Alt + 1..4` 或 `Mod + [` / `Mod + ]`：在各分屏格间切换键盘焦点（切格后自动聚焦该格输入框）；
     - `Mod + Shift + Enter`（或双击窗格顶栏空白处）：临时将该格放大铺满主区（`maximizedSlotId`），再按一次无损还原网格比例；
     - `Mod + W`（**仅在 `paneCount >= 2` 时拦截**）或点窗格顶栏 `×`：关闭该分屏格视图（**后台任务继续运行，绝不调用 `interrupt`**）。
3. **全局页切换与一键返回分屏**：
   - 当分屏处于激活态（如 2 格正在跑代码），用户按 `Mod + 1` 看概览或 `Mod + 2` 看 Git 分支图时，主区正常全屏渲染 `OverviewPage` / `GitPage`，**内存与 `localStorage` 中的分屏拓扑原样保留**。
   - 此时侧栏「任务」分组标题右侧（及全局页 `Toolbar` 右侧）显示一枚高亮状态胶囊 `[返回分屏 · 3 格 (2 运行中)]`，点击（或再按 `Mod + \`）立即切回刚才的多格画布；在侧栏普通点击某个**已在分屏中打开的任务**，也直接切回分屏并将焦点定位于该格。

### 2.2 界面布局与设计令牌规范

```
+-------------------+-----------------------------------+-----------------------------------+
| 侧栏 Sidebar      | [焦点格 #1 · 顶缘 2px --accent]   | [分屏格 #2 · 1px --border-subtle] |
| (288px, <1220px   | [Agent] 支付回调幂等修复  [边][改]| [Agent] 订单导出流式改造 [待审批] |
|  双列时自动收起   +-----------------------------------+-----------------------------------+
|  支持 Mod+B peek) |                                   |  步骤流 / 实时流式输出            |
|                   |  步骤流 / 实时流式输出            |  +-------------------------------+|
| [新任务]          |                                   |  | 请求执行 cargo test           ||
| [概览]        ●   |                                   |  | [允许一次] [本会话允许] [拒绝]||
| [代码与分支]      |                                   |  +-------------------------------+|
| [项目知识库]      |                                   +======= Splitter (可拖行高) =======+
|                   |                                   | [分屏格 #3] 前端导出按钮状态同步  |
| 进行中 3          |  [进度清单 3/5 · 折叠单行]        |  步骤流 / 独立输入框              |
|  ▌支付回调幂等 1▸ |  +-------------------------------+|  +-------------------------------+|
|  ▌订单导出流式 2▸ |  | 独立 Composer 输入框      [↑] ||  | 独立 Composer 输入框      [↑] ||
|  ▌前端导出按钮 3▸ |  +-------------------------------+|  +-------------------------------+|
+-------------------+-----------------▲-----------------+-----------------------------------+
                               Splitter (可拖列宽)
```

1. **网格几何与比例约束**：
   - 布局上限：**最多 2 列（`columns.length ∈ {1, 2}`），每列最多 2 行（`col.rows.length ∈ {1, 2}`），总窗格 `1..=4`**。支持：`单格 (1)`、`左右双屏 (1+1)`、`上下双屏 (2)`、`左一右二 (1+2)`、`左二右一 (2+1)`、`四宫格 (2+2)`。
   - 分隔条：复用 `apps/desktop/src/components/Splitter.tsx`（扩展 `orientation?: "vertical" | "horizontal"`，默认 `"vertical"`），仅用 `1px solid var(--border-subtle)` 分隔，拖拽悬停时显现 `2px` `var(--border-selected)`，支持双击重置 `50% / 50%` 与方向键 `16px` 微调。
   - 最小尺寸与自适应折叠：
     - 双列激活且窗口总宽 `< 1220px` 时，`layout.ts` 自动折叠左侧栏（与现行 `NARROW_WITH_PANEL = 1080` 同机制，按 `Mod+B` 或点左上角按钮以浮层 `.side.peek` 呼出），保证 `1024px` 最小窗口宽度下每列仍有 `≥ 511px` 净宽；
     - 每列最小宽度 `380px`，每行最小高度 `240px`（`680px` 最小窗口高下双行各 `≥ 310px`）。
2. **格内组件紧凑自适应（CSS `@container` 容器查询，零硬编码断点冲突）**：
   - `.split-cell` 设 `container-type: size; container-name: pane;`：
     - 当 `pane` 宽度 `< 760px` 时：
       1. 隐藏单任务宽屏专用的居中两侧拖拽把 `.conv-split`，`.thread` 设 `max-width: none`，`.cscroll` 左右内边距从 `28px` 收紧为 `14px`；
       2. 顶栏 `.crumb`（设备 · 项目名）自动仅保留项目名，次要按钮（快照、标记、后台任务）收入 `MoreMenu`，顶栏只留 `标题 + 运行终止按钮/待审批胶囊 + 边聊 + 改动徽标 + 分屏关闭 ×`；
       3. 右侧辅助面板（`info | jobs | highlights | sidechat | changes`）自动从并排挤压列转为**格内右侧浮层抽屉**（`width: min(400px, calc(100% - 28px))`，带半透明轻遮罩与 `Esc` 关闭），保证窄格内打开 Diff 或边聊时清晰可读。
3. **双轨选中与状态视觉（严格对齐 `docs/design-system.md`）**：
   - **焦点格锚点**：仅在 `paneCount >= 2` 时，焦点格顶栏 `.ctool` 顶部绘制 `box-shadow: inset 0 2px 0 var(--accent-border-strong)`，标题文字 `--text-primary`（`600`）；非焦点格顶栏底色采用 `--bg-surface`、标题 `--text-secondary`（`500`），一眼区分键盘输入落点，绝不大面积铺蓝底。
   - **侧栏在屏角标**：已在分屏格中打开的任务，在侧栏 `.row-ind` 右侧显示一枚 `16×16px` 灰底单数字微徽标 `1`..`4`（焦点格用 `--accent-subtle` + `--accent-text`），方便与右侧网格位置一一对应。

### 2.3 数据模型与状态机

分屏属于本机纯视图编排层，**不改 SQLite Schema、不写 `change_log`**，新增独立轻量状态模块 `apps/desktop/src/splitLayout.ts`（与 `layout.ts` 同构 `useSyncExternalStore`）：

```ts
// apps/desktop/src/splitLayout.ts
export type SlotContent =
  | { kind: "task"; taskId: string }
  | { kind: "new"; projectId?: string; baseRef?: string; prompt?: string; scratch?: boolean }
  | { kind: "picker" }; // 空槽快速挑任务或新建任务

export interface SplitSlot {
  id: string;           // "slot-1" .. "slot-4"
  content: SlotContent;
}

export interface SplitColumn {
  id: string;           // "col-1" | "col-2"
  ratio: number;        // 双列宽比，clamp(0.28, 0.72)，默认 0.5
  rowRatio: number;     // 双行高比，clamp(0.28, 0.72)，默认 0.5
  rows: SplitSlot[];    // 1..=2
}

export interface SplitWorkspace {
  columns: SplitColumn[];        // 1..=2
  focusedSlotId: string;
  maximizedSlotId: string | null;
  /** 若当前分屏正在承载某场赛马，记录其 raceId 以渲染顶部 RaceHeaderBar */
  activeRaceId: string | null;
}
```

**分屏状态机不变量（Invariants）**：
1. **任务唯一性不变量**：同一 `taskId` 在 `columns[*].rows[*]` 中最多出现 **1 次**。
   - `openInFocusedSlot(taskId)`：若该 `taskId` 已在 `slot_k`，直接 `focusedSlotId = slot_k`（不重复挂载）；否则替换当前 `focusedSlotId` 的 `content`。
   - `splitWithTask(direction: "right" | "down" | "left" | "up", taskId)`：若 `taskId` 已在另一格 `slot_src`，执行槽位移动/交换；若总格数已达 `4`，优先替换非焦点且非 `running` 的槽位，若其余 3 格均在运行则提示确认或替换目标方向邻格。
2. **退化自动坍缩不变量**：
   - 关闭某格（`closeSlot(slotId)`）或收到 `EngineEvent::TaskRemoved { task_id }` 时，将该槽位从所在列移除；若某列 `rows.length === 0`，移除该列并将其余列 `ratio` 归一为 `1`；若最终只剩 `1 列 1 行`，自动清除 `maximizedSlotId`，无缝退回零装饰单格态；若最后一个任务被删，回落 `{ kind: "new" }`。
3. **空间隔离持久化**：
   - 按 `dp.split.v1.<spaceId>` 存入 `localStorage`；切换个人空间与团队空间（`actions.selectSpace`）时各自恢复对应空间的分屏现场，绝不跨空间串任务。

### 2.4 与现有会话 / Worktree / 合并流程的衔接

1. **多路并发与同目录互斥提示**：
   - 两个分屏格跑各自 `WorkspaceMode::Worktree` 任务时，物理目录与分支完全隔离，可真并发修改与跑测试。
   - **安全护栏**：若两个分屏格打开的是**同一个项目的两个 `WorkspaceMode::InPlace`（直接改主目录）任务**，当其中一格处于 `running` 时，另一格若尝试点发送改码（非 `read_only`），前端在发送前弹出醒目确认提示：“另一个正在运行的任务也在直接修改该项目主目录，并发写入可能互相覆盖，建议等待其完成或分叉到独立 worktree”，防止用户双屏同改一个主检出目录踩踏文件！
2. **格内新建任务原位就绪**：
   - 在分屏格内通过 `NewTaskPage`（紧凑态）点击发送后，调用 `onCreated(newTaskId)` **原位将该分屏格切换为 `{ kind: "task", taskId: newTaskId }`**，而不是调全局 `actions.go` 冲掉旁边的分屏格！
3. **合并面板与 Git 锁串行保护**：
   - 分屏格 A 与格 B 各自打开 `ChangesPanel` 点「合并到主检出…」时，均走项目目标 `project:<projectId>` 的 `gitOps` 队列；`git::merge`（`git.rs:2135`）自带 `st.merging` 与未提交检查，天然互斥，合并后触发 `refreshGitMarks()`，所有可见分屏格与侧栏徽标同步刷新。
4. **未读状态与通知收敛**：
   - `store.ts:1073` `markUnread(taskId)` 改为调 `isTaskVisibleInViewport(taskId)`：只要主视图当前处于工作台画布且该 `taskId` 在任一可见分屏格（若 `maximizedSlotId` 非空则仅计该最大化格）且窗口聚焦，自动视为已读，不弹冗余应用内 Toast 遮挡右下角输入框。

### 2.5 风险与取舍

| 风险 / 诱惑点 | 本方案取舍与工程对策 |
| --- | --- |
| **做不做类似 T3 Code / Hermesh 的「拖出主窗口变独立桌面窗口（Multi-Window）」？** | **两周周期内明确不做多 OS 窗口，专注单主窗口 4 格分屏**。理由：① Tauri 多 `WebviewWindow` 在 Windows WebView2 / macOS WKWebView 下每多开一个窗口会多起一套渲染进程（额外 `+80~150 MB` 内存）并需跨窗口同步 `store.ts` 状态；② 主窗口内 2~4 格分屏 + `Mod+Shift+Enter` 一键单格临时最大化已解决 95% 并排盯盘与赛马对比场景，零内存膨胀、零跨窗口状态撕裂。 |
| **4 格同时高频流式输出导致输入框打字掉帧** | ① `store.ts` 对 `EngineEvent::Delta` 增加 **`16ms requestAnimationFrame` 合并缓冲器**（帧内按 `task_id + item_id` 拼接字符串后单次 `set`）；② `<TaskPane>` 严格按 `taskId` 局部订阅，并把 `<Composer>` 输入草稿保持在组件本地 `useState`，流式输出完全不触发兄弟格与输入框重排；③ 分屏态下非焦点格历史回合超 12 轮自动头折叠。 |
| **拖拽侧栏任务与 `Attach.tsx` 文件拖入上传冲突** | **不使用浏览器原生 HTML5 `draggable`**（原生 DnD 在部分 Windows WebView2 环境会误触发文件拖拽遮罩且拖影生硬），改用 `onPointerDown + setPointerCapture`（与现有 `Splitter.tsx:48` 完全一致的成熟模式）实现 50 行以内的纯指针拖拽与热区命中。 |

---

## 3. 功能二：同题多模型 / 多 Agent 赛马（Multi-Model Race）

### 3.1 用户路径（User Paths）

1. **发车路径（渐进披露，兼容快慢两种用法）**：
   - 用户进入 `NewTaskPage`（或从飞书事项、需求拆解条目、胶囊点击转任务进入，已带项目与提示词）。
   - **选选手（2~4 路）**：
     - **方式 A（`Shift` 快捷多选）**：点开 `AgentPicker` 或 `ModelPicker`，**按住 `Shift` 点击**想要的模型或 Agent（例如先选好 `Codex · gpt-5.4 (高)`，再按住 `Shift` 点 `Codex · gpt-5.4 (中)`，再切 `Claude Code` 按住 `Shift` 点 `claude-opus-4-6`；也支持在同模型旁点 `+1 抽样` 跑同模型 Best-of-N）。
     - **方式 B（显式轻按钮）**：点击 `ModelPicker` 右侧的 `+` 幽灵按钮（`aria-label="添加对比模型（同题赛马）"`），直接将当前 Agent/模型落为 `#1` 号胶囊并弹出 `#2` 号选择菜单。
   - 输入框下方出现 **`RaceRosterStrip`（赛马参赛条）**：展示 `[🏁 同题赛马 · 3 路独立分支]` + 选手胶囊（可点胶囊改模型/强度，点 `×` 移除，减回 1 路即无缝退回普通单任务模式）。
   - **省额度利器（可选组合）**：在高级选项勾选「先看方案，再动手改（`readOnly`）」，则 3 路选手先在各自只读沙箱并行输出排查结论与改动计划；用户看完并排方案后，可**只点选最满意的 1 路「开始执行改码」**，直接省下其余 2 路写代码与跑编译的 Token！
   - 按 `Mod + Enter` 或点击发送：后端原子锁定当前仓库 `base_commit` SHA，串行建好 3 个独立 worktree 后并发启动 3 路 Agent，前端**自动切入分屏赛马场视图（Race Arena）**。
2. **盯盘与中途交互路径**：
   - 2 路默认 `1×2` 左右并排；3~4 路在宽屏（`≥ 1360px`）默认 `2×2` 四宫格（3 路时第 4 格可折叠为右侧实时改动摘要卡），窄屏默认 `1×2` 并排前两路、顶栏胶囊一键切入第 3/4 路。
   - 每路本身是完整 `TaskPane`：某路请求命令审批可就地点击允许；某路跑偏可单独在其输入框纠偏，或点顶栏 `[广播补充…]` 向所有未淘汰路统一追加一句约束。
3. **对比、选优合并与一键清场路径**：
   - 任一路完成时顶栏胶囊即时亮起绿勾、`+/-` 行数、耗时与 Token；全部完成后弹出**单条聚合通知**「同题赛马已完成（3/3），点击对比选优」。
   - 点击顶栏 **`[Diff 横评]`**：滑出全宽对比抽屉，左侧列出各路修改文件的并集（标注 `#1` `#2` `#3` 命中角标），右侧双栏并排展示任意两路（如 `#1 vs #2`）对该文件相对同一 `base_commit` 的 Diff，以及各路测试命令退出状态与偏离检测徽标。
   - 在胜出路（顶栏胶囊、对比抽屉或该格顶栏）点击 **`[选为胜出并合并…]`**：
     1. **步骤 1（未提交改动收口）**：若胜出路 worktree 尚有未提交文件，自动内联打开 `CommitDialog`（复用敏感文件拦截、Conventional Commits 生成与 `.ai/changes/` 归档）完成提交；若 Agent 已提交干净则自动跳过；
     2. **步骤 2（合并护栏校验）**：自动执行 `gitPreMergeCheck` +（若关联了需求）`DriftPreActionDialog` 偏离检测；
     3. **步骤 3（安全 `--no-ff` 合入主检出 + 撤销点）**：合入项目主检出当前分支（如 `main`），生成 `refs/devpulse/undo/<ms>` 撤销点；
     4. **步骤 4（落选清场）**：合并成功弹窗底部默认勾选 **`归档其余 2 个落选方案并释放工作区目录（未提交改动将自动存为本地归档分支快照，不丢代码、零占工作区磁盘）`**，一键确认即清场完毕！若合并后发现问题，顶栏 `[撤销合并]` 一键回退主分支并重新挑另一路。

### 3.2 界面布局（发车条 + 赛马场顶栏 + 跨方案 Diff 横评抽屉）

```
【1. NewTaskPage 输入舱渐进披露：仅多选 >=2 路时展开 RaceRosterStrip】
+----------------------------------------------------------------------------------+
| 重构 token 刷新并发锁，消除 401 瞬时风暴并补齐并发单测                           |
| +------------------------------------------------------------------------------+ |
| | 🏁 赛马 3 路 (同基线 main@a1b2c3d)                                 [清空退出] | |
| | [#1 Codex · gpt-5.4 高 ×] [#2 Claude · opus-4-6 ×] [#3 Gemini · pro ×] [+]  | |
| +------------------------------------------------------------------------------+ |
| [+]  [Codex ▾] [gpt-5.4 高 ▾] [+]                         [高级 ▾]  [并行启动 ⇈] |
+----------------------------------------------------------------------------------+

【2. Race Arena 赛马对比顶栏（挂载于 SplitWorkspace 顶部，48px 高）】
+----------------------------------------------------------------------------------+
| 🏁 token 刷新并发锁 · 基线 main@a1b2c3d                                           |
| [● #1 Codex 41s · 16k · +74/-18 · 测试✓] [● #2 Claude 53s · 22k · +61/-15 · 测试✓]|
| [● #3 Gemini 运行中 38s…]                      [广播追问] [Diff 横评] [选定合并…]|
+----------------------------------------------------------------------------------+
|                     下方直接复用 SplitWorkspace 双栏 / 四宫格                    |
+----------------------------------------------------------------------------------+
```

- **色彩与选中令牌**：
  - `RaceRosterStrip` 容器采用 `background: var(--bg-surface); border: 1px solid var(--border-subtle); border-radius: var(--r-lg)`；每枚选手胶囊采用 `S3a` 激活胶囊令牌（`--accent-subtle` + `--accent-border` + `--accent-text`）。
  - `RaceHeaderBar` 中当前聚焦对比的选手卡使用 `S3b` 方案卡选中态（`border: 1px solid var(--accent-border-strong)`）；已选定胜出合并的选手标 `--success-subtle` + `--success-text` `已采纳合并` 徽标，已归档落选方案标中性 `--fill-subtle` `已淘汰归档`。

### 3.3 数据模型与状态机

#### (1) SQLite 迁移 `0018`（仅本机表，不进 `change_log`）

追加于 `crates/devpulse-core/src/store/migrations.rs`（实现代码放入新模块 `crates/devpulse-core/src/store/race.rs`）：

```sql
-- 0018 —— 同题多模型/多 Agent 赛马批次与参赛槽位（仅本机使用，不进 change_log）
CREATE TABLE IF NOT EXISTS race_groups (
  id                TEXT PRIMARY KEY,
  space_id          TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
  project_id        TEXT REFERENCES projects(id) ON DELETE SET NULL,
  title             TEXT NOT NULL,
  prompt            TEXT NOT NULL,
  base_ref          TEXT,
  base_commit       TEXT,
  scratch           INTEGER NOT NULL DEFAULT 0,
  read_only_start   INTEGER NOT NULL DEFAULT 0,
  status            TEXT NOT NULL DEFAULT 'running'
                    CHECK (status IN ('running','ready_to_pick','merged','picked','abandoned')),
  winner_task_id    TEXT REFERENCES tasks(id) ON DELETE SET NULL,
  target_branch     TEXT,
  undo_ref          TEXT,
  losers_cleaned_at INTEGER,
  created_at        INTEGER NOT NULL,
  updated_at        INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_race_groups_space ON race_groups(space_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_race_groups_project ON race_groups(project_id, created_at DESC);

CREATE TABLE IF NOT EXISTS race_entries (
  race_id       TEXT NOT NULL REFERENCES race_groups(id) ON DELETE CASCADE,
  ordinal       INTEGER NOT NULL CHECK (ordinal BETWEEN 1 AND 4),
  task_id       TEXT NOT NULL UNIQUE REFERENCES tasks(id) ON DELETE CASCADE,
  engine        TEXT NOT NULL,
  model         TEXT,
  effort        TEXT,
  disposition   TEXT NOT NULL DEFAULT 'pending'
                CHECK (disposition IN ('pending','winner','discarded')),
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL,
  PRIMARY KEY (race_id, ordinal)
);
CREATE INDEX IF NOT EXISTS idx_race_entries_task ON race_entries(task_id);
```

#### (2) Rust 核心接口与 Tauri 命令契约

```rust
// crates/devpulse-core/src/store/race.rs
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RaceContestantSpec {
    pub engine: String,
    pub model: Option<String>,
    pub effort: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRaceRequest {
    pub space_id: Option<String>,
    pub project_id: Option<String>,
    pub title: Option<String>,
    pub source: Option<TaskSource>,
    pub scratch: bool,
    pub base_ref: Option<String>,
    pub prompt: String,
    pub attachments: Vec<String>,
    pub read_only: bool,
    pub pinned_kb: Option<Vec<String>>,
    pub excluded_kb: Option<Vec<String>>,
    pub task_profile: Option<String>,
    pub slot_overrides: Option<BTreeMap<String, String>>,
    /// 2..=4 路参赛配置（允许同 engine+model 重复，用于 Best-of-N 抽样）
    pub contestants: Vec<RaceContestantSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RaceEntryScorecard {
    pub ordinal: i64,
    pub task_id: String,
    pub engine: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub disposition: String,
    pub task_status: TaskStatus,
    pub turn_status: Option<TurnStatus>,
    pub branch: Option<String>,
    pub cwd_exists: bool,
    pub elapsed_ms: Option<i64>,
    pub total_tokens: i64,
    pub changed_files: usize,
    pub additions: i64,
    pub deletions: i64,
    pub dirty_count: usize,
    pub test_runs: usize,
    pub test_passed: usize,
    pub test_failed: usize,
    pub drift_status: Option<String>, // compliant | drifted | inconclusive
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RaceGroupDetail {
    pub group: RaceGroup,
    pub entries: Vec<RaceEntryScorecard>,
}
```

新增 Tauri 命令（`apps/desktop/src-tauri/src/lib.rs`）：
- `race_create(req: CreateRaceRequest) -> Result<RaceGroupDetail, String>`：预检 + 锁定 `base_commit` + 串行建 worktree + 并发启动 N 路 `dispatch`，立即返回 `RaceGroupDetail` 供前端切入分屏。
- `race_detail(race_id: String) -> Result<RaceGroupDetail, String>` / `race_by_task(task_id: String) -> Result<Option<RaceGroupDetail>, String>` / `race_list(space_id: Option<String>) -> Result<Vec<RaceGroup>, String>`。
- `race_compare_files(race_id: String) -> Result<Vec<RaceFileMatrixRow>, String>`：聚合各路相对共同 `base_commit` 的 `diff_stat` 并集，返回每个路径在 `#1..#N` 中的状态（`A/M/D/未改`）与 `+/-` 行数。
- `race_pick_winner(race_id: String, winner_task_id: String, target_branch: Option<String>, undo_ref: Option<String>) -> Result<RaceGroupDetail, String>`：标记 `winner` / `discarded` 与 `merged`（无仓库 `scratch` 赛马则为 `picked`）。
- `race_cleanup_losers(race_id: String, snapshot_dirty: bool) -> Result<RaceCleanupReport, String>`：对所有 `disposition = 'discarded'` 且无活跃回合的落选任务，若 `snapshot_dirty == true` 且 worktree 有未提交文件，先在各自落选分支执行一次本地归档快照提交（`git add -A && git commit --no-verify -m "chore(race): snapshot discarded attempt before worktree cleanup"`，**显式 `--no-verify` 不触发 `.ai/changes/` 归档与项目 pre-commit 钩子**），随后 `remove_worktree(repo, dir, force=true)` 并设 `tasks.archived_at = now_ms()`，100% 释放落选工作区磁盘！
- `race_reopen_after_undo(race_id: String) -> Result<RaceGroupDetail, String>`：撤销合并后将 `race_groups.status` 恢复为 `ready_to_pick`，各条目 `disposition` 恢复 `pending`（已归档释放的另一路若被重新选中，调用既有 `reattach_worktree` 秒级从保留分支恢复！）。

#### (3) 赛马状态机流转图

```mermaid
stateDiagram-v2
    [*] --> Preflight: 用户选 2..4 路点击并行启动
    Preflight --> Aborted: 磁盘 < 阈值 / 基准 ref 无效 / 第 k 棵树创建失败(回滚前 k-1 棵)
    Preflight --> Running: 锁定唯一 base_commit + 同仓串行建 N 棵 worktree 成功 + 并发派活
    Running --> Running: 单路追问 / 广播追问 / 单路审批 / 单路重试
    Running --> ReadyToPick: 全部非淘汰路进入非运行态(发单条聚合完成通知)
    ReadyToPick --> Running: 只读方案赛马中点选 1..k 路「开始执行改码」或继续追问
    ReadyToPick --> Merged: 胜出路提交 → pre-merge + 偏离检查 → git merge --no-ff(记 undo_ref)
    ReadyToPick --> Picked: scratch 纯问答赛马选定保留会话
    Merged --> LosersCleaned: 一键快照归档并释放其余 N-1 个落选 worktree
    Merged --> ReadyToPick: 点击「撤销本次合并」(git undo_to + race_reopen_after_undo)
    LosersCleaned --> ReadyToPick: 点击「撤销本次合并」(另一路从保留分支 reattach_worktree 恢复)
    Running --> Abandoned: 全部停止并放弃赛马
```

### 3.4 与现有会话 / Worktree / 合并 / 协同流程的衔接

1. **同仓 Git 锁串行与基线绝对一致**：
   - `Engine` 内新增按规范化仓库根路径索引的 `repo_worktree_locks: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>`。
   - `race_create` 先拿该仓锁，调用一次 `git::resolve_commit(&repo, base_ref)` 得到唯一 40 位 `base_commit` SHA，循环调用 `prepare_workspace(&task_i, &session_i, Some(&base_commit))` 建完 N 棵树后立即释放仓锁，再 `tokio::spawn` 并发调 N 路 `Engine::dispatch`——既杜绝 `.git/config.lock` 报错，又保证所有选手从同一个 commit 起跑，且不阻塞各 Agent 启动与推理。
2. **与 Worktree 配额及自动归档（`auto_archive.rs`）衔接**：
   - `race_create` 发车前先调用一次 `enforce_worktree_quota_before_batch(needed = N)`：若 `cur_count + N > max_count` 或 `used_bytes > quota_bytes` 且 `worktree_auto_clean_enabled == true`，先清理已结束且干净的旧历史 worktree；仍超限且差额大于硬顶时返回人话引导（去设置扩容或一键清理旧工作区）。
   - `auto_archive` 扫描时：凡所属 `race_groups.status IN ('running', 'ready_to_pick')` 的未决参赛任务，标记 `Protected("active_race")` 暂不单方面自动归档，待用户选出胜者后再统一清场。
3. **与需求拆解 / 偏离检测（`drift`）/ 飞书 / 胶囊的衔接**：
   - 若发车时携带 `reqDraft`（或来自需求拆解/飞书需求项），`race_create` 将同一份 `task_requirement_links` 批量写入全部 `N` 个子 `task_id`；对比抽屉直接调用确定性检查（改动路径越界、基线哈希）给每路打上 `合规 / 路径越界` 标签，选定胜出路合并前走完整 AI 偏离审计。
   - **防并发回写污染**：`store.ts` 与 `capsuleAutoSync.ts` 检查 `task_id` 若属于 `race_entries` 且 `disposition != 'winner'`，跳过回合完成时的自动胶囊回写与飞书状态推进；仅在 `race_pick_winner` 成功后对 `winner_task_id` 执行单次回写（`feishuSetItemStatus(..., "converted", winner_task_id)` + `syncCompletedTurnToCapsule`）。
4. **与侧栏、任务页直入及多设备同步的衔接**：
   - **侧栏分组展示**：同一 `race_id` 的任务在侧栏可聚合成带 `🏁` 图标的折叠子组（组头点击直接以赛马分屏模式打开整场赛马；点单个子项可在单格看该路，且该路 `TaskPage` 顶栏自带 `[🏁 赛马 #2/3 · 查看对比]` 胶囊一键切回赛马并排视图）。
   - **测试通过率零额外开销统计**：`RaceEntryScorecard` 中的 `test_runs / test_passed / test_failed` 直接复用 `engine.rs:6467` `task_report` 已有的结构化命令退出码归集逻辑（识别 `cargo test`、`pnpm test`、`vitest`、`pytest`、`go test`、`npm test` 等已记录 `TurnItem(Command)` 的 `exitCode`），无需额外跑测试进程。
   - **同步白名单零突破**：`race_groups` / `race_entries` 不写 `change_log`，`SYNC_FORMAT` 保持 `1` 不变。

### 3.5 风险与取舍

| 风险点 | 取舍与工程对策 |
| --- | --- |
| **3~4 个隔离 worktree 在前端重仓库下缺少 `node_modules` / `.env` 导致跑不起本地测试** | ① 本期**不自动硬拷贝数 GB 的 `node_modules` 或 Rust `target/`**（否则 4 路瞬间吃掉 20 GB 磁盘卡死机器！Rust 已有 `sccache` 共享编译缓存，前端 pnpm 有全局 content-addressable store）；② 在 `race_create` 建 worktree 后，做**白名单轻量环境软链/复制**：仅对主仓根下已存在且被 `.gitignore` 忽略的 `.env.local` / `.dev.vars`（单文件 `≤ 256 KiB`，且不在待提交追踪中）提供项目级可选开关 `复制本地 .env 到新 worktree`（默认关闭，首次在高级面板可勾选），既安全又不爆盘。 |
| **同一提供商并发 3~4 路触发 API Rate Limit (429)** | 并发启动 `dispatch` 时对**同一 `engine` ID** 的选手自动施加 `250ms * idx` 微错峰发包，避免同毫秒并发建连冲垮本地 CLI 配置锁（如 Claude `~/.claude.json` 并发写锁）；若某路撞 `quota_exhausted`，该格正常展示既有额度耗尽卡并允许原位换另一家 Agent 补赛，不拖垮其余选手。 |
| **为什么不做“将两路方案代码由 AI 自动融合成第 4 路”？** | 严守“不做拟人总助调度”约束且防止黑盒拼贴代码引入隐蔽编译错误。若用户喜欢 `#1` 的主体但想吸收 `#2` 的某个单测文件，在 `Diff 横评` 抽屉的文件行上提供确定性 Git 动作 `[检出此文件到胜出候选]`（内部对目标 worktree 执行 `git checkout devpulse/<other> -- <path>`，留未提交状态供用户审阅），100% 确定、0 Token、可随时撤销。 |

---

## 4. 功能三：只读边聊（Side Chat）

### 4.1 用户路径（User Paths）

1. **开启边聊的 4 条无打扰入口（主会话运行中或已结束均可用）**：
   - **路径 A（划选文字查证 · 最高频）**：主会话正在输出或已输出一段代码/报错/方案，用户划选其中一段文字 → 浮动 `SelectionToolbar` 显示 `[回复 | 标记 | 边聊]` → 点 **`边聊`** → 右侧滑出 `SideChatPanel`，顶部挂着刚划选的引用块（标注 `Turn #2 · Codex`），直接输入“这段锁顺序会不会和 `recycle_if_idle` 死锁？”回车即流式作答。
   - **路径 B（主输入框 `/btw ` `/side ` 防误插话分流）**：主会话正在运行中，用户在主 `Composer` 输入 `/btw 帮我查下 migrations.rs 最新到第几号了` 回车 → 前端拦截该前缀，**不调 `Engine::dispatch`（绝不触发 `turn/steer` 打断主 Agent）**，自动滑开右侧 `SideChatPanel` 并发起只读边聊！
   - **路径 C（改动面板单文件追问）**：在右侧 `ChangesPanel` 查看 `src/auth.rs` 的 Diff 时，点文件头右侧 `[边聊问此文件]` → 切换到 `SideChatPanel`，自动附带文件路径与当前 Diff 片段供只读审查。
   - **路径 D（顶栏图标与快捷键）**：点 `TaskPage` 顶栏 `边聊` 气泡图标（位于 `标记` 按钮右侧）或按 **`Mod + Shift + ;`** 随时呼出/收起；一个主任务下默认打开最近一条边聊话题，点面板头部 `+` 可新建第 2 条独立查证话题，点下拉可切换该主任务下的历史边聊。
2. **多轮只读查证过程**：
   - 边聊面板内可独立选择 `Agent` 与 `Model`（默认沿用上次边聊选用的模型，首次跟随主任务 Agent；推荐选响应更快的轻量模型）。
   - Agent 可在主任务当前工作目录（`session.cwd`）内只读搜索代码、读主 Agent 刚改了一半的实时文件、查项目知识库，流式输出思考摘要、引用文件胶囊（点击路径可跳知识库或复制定位）与 Markdown 回答；随时可点 `[停止]` 中止边聊而不影响主会话。
3. **结论落地双出口（闭环收口）**：
   - **出口 1：`[带回主对话]`**（每条已完成边聊回复底部按钮，或在边聊回复中划选文字浮现 `[带回主对话]`）：
     - 将结论（限长或完整段落）生成一枚 `QuoteReply`（`sourceRole: "sidechat"`，头部显示 `来自边聊 · {AgentName}`）推入主会话底部 `ComposerQuoteStrip` 并聚焦主输入框；
     - **绝不自动替用户发消息**：主会话若还在运行，引用安静躺在主输入框上方，由用户决定是等本轮跑完再追问，还是立刻点纠偏发进去。
   - **出口 2：`[转独立任务]`**（发现顺手查出另一个独立 Bug / 技术债，不该塞进当前任务混改时）：
     - 点击后组装结构化初始 Prompt（含问题背景、边聊查明的文件/行号证据与结论），自动继承主任务的 `projectId`：
       - 单屏态：跳转到 `NewTaskPage`（顶部可选基准分支：`主仓库当前分支（默认）` 或 `基于本任务分支 devpulse/xxxx`），确认或补充一句要求即可开独立 worktree；
       - 分屏态：额外提供一键 `[在旁侧分屏新建此任务]`，主任务与新拆出的独立任务左右同屏并跑！

### 4.2 界面布局（复用 `TaskPage` 右侧 `sidepanel` 槽位，零常驻挤压）

```
+------------------------------------------------+-------------------------------------+
| [Codex] 支付回调幂等修复    [标记][边聊 2][改动]| 边聊 · 查锁顺序 ▾  [+] [Codex·mini]×|
+------------------------------------------------+-------------------------------------+
| 主会话步骤流（正在运行中… 互不阻塞）            | 🔒 只读模式 · 共享当前工作区实时文件|
|                                                | +---------------------------------+ |
|  > 正在修改 crates/devpulse-runner/src/...     | | 引用 Turn #2: "workspace_gate..."| |
|  > 运行 cargo test -p devpulse-runner          | +---------------------------------+ |
|    [● 正在执行命令… 已用时 01:18]              |                                     |
|                                                | [用户] 会和自动归档抢同一把锁吗？   |
|                                                |                                     |
|                                                | [Agent] 核查了 `auto_archive.rs:88` |
|                                                | 与 `fork.rs:36`：两者均使用         |
|  +------------------------------------------+  | `workspace_gate`（读锁分叉、写锁归档|
|  | 来自边聊 · Codex: 归档拿写锁会在空闲期执…|× | ），运行中任务标 `rt_busy` 会跳过…  |
|  +------------------------------------------+  | 📄 auto_archive.rs · fork.rs        |
|  | 继续说，或输入 /btw 在边聊提问       [↑] |  | [↩ 带回主对话]   [↗ 转独立任务…]    |
|  +------------------------------------------+  +-------------------------------------+
|                                                | 追问边聊（只读，不改动文件）…   [↑] |
+------------------------------------------------+-------------------------------------+
```

- **槽位复用与宽度记忆**：
  - 将 `TaskPage.tsx:58` 的 `panel` 联合类型平滑扩展为 `"info" | "jobs" | "highlights" | "sidechat" | "changes" | null`；
  - `sidechat` 使用独立宽度记忆键 `usePaneWidth("dp.sidechatWidth", { min: 320, max: 720, def: 420 })`（宽于 `info` 的 `292px` 以保证代码块与 Markdown 阅读舒适度，窄于 `changes` 的 `580px` 不压迫主对话）；在窄分屏格（`< 760px`）内自动变为格内浮层抽屉。
- **显著只读安全感标识**：
  - 边聊头部副栏固定展示一行静谧次级提示：`只读边聊 · 可查当前工作区代码与知识库，不会修改文件或进入主会话上下文`。

### 4.3 数据模型与状态机

#### (1) SQLite 迁移 `0019`（仅本机表，不进 `change_log`）

追加于 `crates/devpulse-core/src/store/migrations.rs`（实现位于 `crates/devpulse-core/src/store/sidechat.rs`）：

```sql
-- 0019 —— 任务附属只读边聊会话与消息（仅本机持久化，不进 change_log，随主任务级联删除）
CREATE TABLE IF NOT EXISTS task_side_chats (
  id                TEXT PRIMARY KEY,
  task_id           TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
  title             TEXT NOT NULL,
  agent             TEXT NOT NULL,
  model             TEXT,
  effort            TEXT,
  context_attachment TEXT, -- JSON: { turn_id?, item_id?, turn_ordinal?, quote?, file_path?, include_main_summary: bool }
  created_at        INTEGER NOT NULL,
  updated_at        INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_side_chats_task ON task_side_chats(task_id, updated_at DESC);

CREATE TABLE IF NOT EXISTS task_side_messages (
  id             TEXT PRIMARY KEY,
  chat_id        TEXT NOT NULL REFERENCES task_side_chats(id) ON DELETE CASCADE,
  ordinal        INTEGER NOT NULL,
  role           TEXT NOT NULL CHECK (role IN ('user','assistant')),
  content        TEXT NOT NULL DEFAULT '',
  reasoning      TEXT,
  status         TEXT NOT NULL DEFAULT 'completed'
                 CHECK (status IN ('streaming','completed','interrupted','failed')),
  error          TEXT,
  citations_json TEXT NOT NULL DEFAULT '[]',
  usage_json     TEXT,
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL,
  UNIQUE (chat_id, ordinal)
);
CREATE INDEX IF NOT EXISTS idx_side_msgs_chat ON task_side_messages(chat_id, ordinal ASC);
```

- **重启异常收敛**：在 `crates/devpulse-core/src/store/mod.rs:1756` `converge_after_restart` 中追加：
  ```sql
  UPDATE task_side_messages
  SET status = 'interrupted', error = COALESCE(error, '应用重启，只读边聊已中断'), updated_at = ?1
  WHERE status = 'streaming';
  ```

#### (2) Rust `SideChatService` 与 Tauri 事件契约

在 `crates/devpulse-runner/src/sidechat.rs` 构建 `SideChatService`（底层提取并复用 `kb_qa.rs` 的多驱动只读流式执行器，不写两套进程管理逻辑）：

- **Tauri 命令**：
  - `sidechat_list(task_id: String) -> Result<Vec<SideChatSummary>, String>`
  - `sidechat_detail(chat_id: String) -> Result<SideChatDetail, String>`
  - `sidechat_ask(req: SideChatAskRequest) -> Result<SideChatAskStarted, String>`（`chat_id: Option<String>` 为空时自动创建新话题并写入 `user` 消息 + `streaming` 态 `assistant` 占位消息，后台启动只读流式推理，流结束后把完整正文、思考摘要、引用路径与 `QaUsage` 落入 `task_side_messages`）
  - `sidechat_stop(chat_id: String) -> Result<(), String>`
  - `sidechat_delete(chat_id: String) -> Result<bool, String>`
- **实时流式事件（独立通道 `dp-sidechat`，绝不混入主引擎 `dp-event` 避免污染 `store.ts` 主任务状态机）**：
  ```rust
  #[derive(Debug, Clone, Serialize)]
  #[serde(tag = "type", rename_all = "snake_case")]
  pub enum SideChatEvent {
      Started { chat_id: String, task_id: String, message_id: String, agent: String, model: Option<String> },
      Status  { chat_id: String, message_id: String, text: String },
      Delta   { chat_id: String, message_id: String, kind: String, delta: String }, // kind: "agent" | "reasoning"
      Done    { chat_id: String, message_id: String, status: String, error: Option<String>, citations: Vec<String>, usage: Option<QaUsage> },
  }
  ```

#### (3) 边聊单轮状态机与四层只读防污染锁

```mermaid
flowchart LR
    Ask["sidechat_ask(task_id, question, quote/file)"] --> ResolveCwd["解析只读 cwd:<br/>1. session.cwd (若在盘)<br/>2. project.local_path (归档已释放回退)<br/>3. 知识库镜像 (免仓回退)"]
    ResolveCwd --> BuildCtx["拼装轻量上下文 (≤1200 tok):<br/>主任务标题/分支 + 最新目标短摘要<br/>+ 选字引用/文件Diff + 知识库 L1 目录"]
    BuildCtx --> Lock["四层硬只读隔离:<br/>① Codex: sandbox=read-only + ephemeral<br/>② Claude/Grok: StreamCliRequest(read_only=true)<br/>③ ACP: plan/read-only mode + 自动拒写权限<br/>④ 全驱动注入 GIT_OPTIONAL_LOCKS=0"]
    Lock --> Stream["推送 dp-sidechat 流式事件<br/>完成后落库 task_side_messages"]
    Stream --> BackMain["[带回主对话]<br/>→ 推入主 ComposerQuoteStrip (不自动发)"]
    Stream --> ToTask["[转独立任务]<br/>→ 预填结论+项目+可选分支基线开新 Worktree"]
```

### 4.4 与现有会话 / Worktree / 合并流程的衔接

1. **与正在改代码的活跃 Worktree 零锁冲突**：
   - 主 Agent 在 `worktrees/<slug>-<short>` 中频繁执行文件写入、`git status`、`git diff`、`cargo check` 时，边聊进程在同一 `cwd` 下强制注入环境变量 **`GIT_OPTIONAL_LOCKS=0`**，并在 `SIDE_CHAT_SYSTEM_PROMPT` 严禁任何写盘、严禁 `git checkout/add/commit/stash` 及构建产生产物的命令。这样边聊既能读到主 Agent **1 秒前刚写进磁盘但尚未 commit 的最新代码**，又绝不会制造 `.git/index.lock` 导致主 Agent 的一键提交或 Git 工具调用报错。
   - **只读工具调用熔断保护**：直接复用 `EngineSettings` 既有的 `readonly_wrap_up_calls`（默认 25）与 `readonly_stop_calls`（默认 40）上限，防止边聊 Agent 在大型仓库无限读文件打转烧光额度。
2. **与已归档/已释放 Worktree 任务的衔接**：
   - 当主任务处于 `archived_at.is_some()` 且 `workspaceReleased == true` 时，**打开边聊或发问绝不静默重建 worktree、也不将任务取消归档**！`SideChatService` 自动把只读 `cwd` 回退到 `project.local_path`，若需查该归档任务原分支的某文件，提示词告知 Agent 当前任务分支名为 `devpulse/<short>`（可通过只读 `git --no-optional-locks show devpulse/<short>:<path>` 零检出查阅！）。
3. **与异地同步任务（`foreign == true`）的衔接**：
   - 若某任务在另一台电脑执行（`session.exec_device != local_device_id`），本机没有它的对话明细与 worktree，但如果该项目在本机也绑定了 `project.local_path`，用户依然可以在本机打开边聊只读查阅本机仓库与知识库；若本机连仓库也未绑定则隐藏边聊按钮。
4. **与概览用量统计及删除清理的衔接**：
   - 边聊不生成 `tasks`/`sessions`/`turns` 记录，左栏任务数、概览「待处理/进行中」计数与通知铃铛保持绝对干净；删除主任务时由 `ON DELETE CASCADE` 自动清理全部边聊记录，且 `Engine::delete_task` 前先调用 `sidechat_service.stop_by_task(task_id)` 终止该任务仍在跑的边聊流，防止子进程持有 worktree 目录句柄导致 Windows 下 `remove_worktree` 报目录占用（`EBUSY` / `Access Denied`）！

### 4.5 风险与取舍

| 风险点 | 取舍与工程对策 |
| --- | --- |
| **Windows 下边聊子进程驻留 `session.cwd` 导致主任务归档/删除 worktree 时报目录句柄占用** | ① `Engine::delete_task` 与 `auto_archive` 释放 worktree 前，强制先调 `sidechat.stop_by_task(task_id).await` 回收活跃边聊子进程；② Codex 共享 `app-server` 自身的进程 `current_dir` 并不在子线程 `cwd` 上，天然不锁目录；Stream/ACP 边聊采取**单轮进程即跑即退**（上下文由本地 `task_side_messages` 最近 6 轮紧凑拼装或 `--resume` 轻量恢复），空闲时 **0 子进程持有 worktree 目录句柄**，彻底规避 Windows 目录锁死！ |
| **把主会话全部历史塞给边聊导致首问就吃掉几万 Token** | **明确否决全量历史拷贝**。默认只带「主任务标题 + 最新一轮 `prompt`（≤600 字）+ 最新结论摘要（≤800 字）+ 用户显式划选的 `quote` 或 `file_diff`（≤4000 字）」，把边聊单次输入严格控制在轻量级；用户若确需追问更早某轮细节，直接在主会话对应气泡划选点 `[边聊]` 即可精准喂入。 |
| **全 21 种 Agent 的只读能力参差不齐** | 按驱动能力分级诚实兜底：① `CodexAppServer`（内核级 `read-only` 沙箱）、`ClaudeStream` / `GrokStream`（工具白名单锁死只读）、主流 `Acp`（`plan`/`read-only` mode + 权限回调硬拒 `write`/`execute`）全量开放给边聊；② 若某个自定义 ACP Agent 既未声明只读 mode 又不走标准权限请求（无法从协议层保证不写文件），在边聊 Agent 选择器中置灰并标注“该自定义驱动未声明只读沙箱，仅可在主会话隔离分支中使用”，宁缺毋滥，守住“边聊 100% 不改文件”承诺。 |

---

## 5. 全局红线、包体与性能预算门禁

1. **绝不做拟人总助调度（`AGENTS.md` 红线）**：
   - 无常驻拟人管家进程、无后台自动拆单派活、无 AI 裁判替人决定合并哪路分支、无边聊自动插话改写主会话。一切并发派发（赛马）、选优合入（Merge）、结论回填（带回主对话 / 转任务）均由开发者显式点击触发。
2. **个人零团队路径优先 + 同步白名单零退化**：
   - 三项功能在默认 `SpaceKind::Local` 下无需连接任何 `devpulse-hub`、无需登录任何云账号即可 100% 完整运行。
   - 新增的 4 张 SQLite 表（`race_groups`、`race_entries`、`task_side_chats`、`task_side_messages`）全部为**纯本机表，0 条写入 `change_log`**；`crates/devpulse-core/src/sync.rs` 的 `SYNC_FORMAT = 1` 与导出白名单一行不破，提示词、边聊正文、本机路径永不出本机。
3. **包体与运行时性能硬预算**：
   - **前端包体**：`apps/desktop/package.json` **0 新增 `dependencies`**（纯 React 19 + 原生 CSS Grid / `@container` + 既有 `Splitter.tsx`），构建产物 JS + CSS Gzip 增量 **`< 25 KiB`**。
   - **Rust 二进制体积**：`Cargo.toml` **0 新增外部第三方 crate**，全部复用既有 `rusqlite`、`tokio`、`serde_json` 与 `devpulse-runner` 驱动层。
   - **渲染与内存指标**：
     - 单格默认态与现行基线相比 DOM 节点增量 `= 0`（除顶栏 2 枚图标按钮）；
     - 4 格同跑流式输出时，`Delta` 经 `16ms rAF` 批处理合并，非输出格 React 组件渲染次数 `= 0`，主输入框键入响应延迟 `< 16ms`；
     - 边聊空闲态 `0` 额外驻留子进程，Windows 工作区删除与归档 `0` 句柄泄漏。

---

## 6. 两周分批开发顺序、改动文件清单与每批验收标准

按 **14 自然日（10 个工作日）** 拆为 **5 个递进批次（`Batch 0` → `Batch 4`）**。通过 **`Batch 0` 半天先把 `0018` 与 `0019` 两个只追加 SQLite 迁移和核心类型一次性落入主干**，`Batch 2（边聊）` 与 `Batch 3（赛马）` 即可在不同开发 worktree 并行推进而**零迁移序号冲突**！

```mermaid
flowchart LR
    B0["Batch 0 (Day 1 上午)<br/>本机 Schema 0018+0019<br/>与 rAF 流式底座"] --> B1["Batch 1 (Day 1 下午 - Day 3)<br/>主窗口 4 格分屏底座<br/>& TaskPane 去单例化"]
    B0 --> B2["Batch 2 (Day 4 - Day 6)<br/>只读边聊 Side Chat<br/>全驱动隔离与回流闭环"]
    B1 --> B2
    B1 --> B3["Batch 3 (Day 7 - Day 11)<br/>Shift 多选同题赛马<br/>Diff 横评 + 合并清场"]
    B2 --> B4["Batch 4 (Day 12 - Day 14)<br/>三件套联动打磨、双主题对比度<br/>性能压测与发帖实机验收"]
    B3 --> B4
```

### Batch 0（Day 1 上午 · 0.5 天）：本机存储迁移底座与前端 `Delta` 帧合并

- **派活范围与改动文件**：
  - `crates/devpulse-core/src/store/migrations.rs`：一次性追加 `0018`（`race_groups` + `race_entries`）与 `0019`（`task_side_chats` + `task_side_messages`）。
  - `crates/devpulse-core/src/store/race.rs`、`crates/devpulse-core/src/store/sidechat.rs`、`crates/devpulse-core/src/store/mod.rs`：实现两套本机表的 CRUD 单测、级联删除验证与 `converge_after_restart` 对 `streaming` 边聊消息的中断收敛。
  - `apps/desktop/src/store.ts`：为 `EngineEvent::Delta` 增加 `16ms requestAnimationFrame` 帧内合并缓冲（支持测试环境同步 `flushPendingDeltas()`），并将 `layout.setPanel(boolean)` 升级为多实例引用计数 `layout.acquirePanel(id)` / `releasePanel(id)`。
- **验收标准**：
  1. `./scripts/sandbox-ci.sh -p devpulse-core` 全绿：覆盖存量库升级 `0017 → 0019`、主任务删除级联清空 `race_entries` 与 `task_side_chats`、重启收敛 `streaming -> interrupted`、**断言 `change_log` 行数在全部赛马/边聊表写入后增量为 `0`**。
  2. `cd apps/desktop && pnpm test` 既有全量测试 100% 不回归，新增 `delta_batching.test.ts` 验证同一帧内 4 个不同 `taskId` 的 100 条 `delta` 仅触发 1 次 store 订阅通知且文本零丢失。

---

### Batch 1（Day 1 下午 – Day 3 · 2.5 天）：主窗口 4 格分屏与 `TaskPage` 多实例容器化

- **派活范围与改动文件**：
  - `apps/desktop/src/splitLayout.ts`（新增）：`SplitWorkspace` 状态机（1~2 列 × 1~2 行 = 上限 4 格、同 `taskId` 去重聚焦/交换、退化自动坍缩、最大化/还原、按 `spaceId` 本机持久化）。
  - `apps/desktop/src/components/SplitWorkspaceView.tsx`（新增）& `apps/desktop/src/components/Splitter.tsx`：扩展 `Splitter` 支持 `orientation="horizontal"` 行高拖拽；实现网格容器、侧栏指针拖拽五向投放遮罩（与 `Attach.tsx` 文件拖放隔离）、`QuickSlotPicker` 空槽选择器与全局页「返回分屏」状态胶囊。
  - `apps/desktop/src/pages/TaskPage.tsx`、`NewTaskPage.tsx`、`App.tsx`、`Sidebar.tsx`、`shortcuts.ts`、`styles.css`：
    - 将 `TaskPage` 改造为接收 `{ taskId, slotId?, paneCount?, focused?, onFocus?, onCloseSlot? }` 的纯多实例组件；
    - 用 `.split-cell` `@container (max-width: 760px)` 替换 `window.innerWidth` 硬编码，窄格内右侧面板自动切换为格内浮层抽屉；
    - 分屏格内 `NewTaskPage` 创建任务后原位替换为该新任务；同项目双 `in_place` 并发改码前弹互斥警告；
    - 补齐 `Alt+点击`/`中键`、侧栏右键菜单、顶栏分屏按钮及 `Mod+\`、`Mod+Shift+\`、`Mod+Alt+1..4`、`Mod+Shift+Enter`、`Mod+W`（仅多格生效）快捷键。
- **验收标准**：
  1. **默认简洁性门禁**：单格状态下 DOM 与视觉同旧版一致，无多余窗格头、无 `Mod+W` 误拦截；`design_system_gate.test.ts` 与 `palette_contrast.test.ts` 深浅双主题全绿（0 硬编码色值、0 亚像素描边）。
  2. **功能与边界单测（新增 `apps/desktop/tests/split_workspace.test.tsx`）**：
     - 验证 `1 → 2（左右）→ 3（左一右二）→ 4（2×2）` 拆分、第 5 格上限保护、关闭窗格只关视图不调 `api.interrupt`；
     - 验证同一 `taskId` 重复打开自动聚焦原格、任务删除事件 `task_removed` 自动坍缩槽位、切换 `spaceId` 布局互不串扰；
     - 验证格 A 收到流式 `delta` 与打开格内 `ChangesPanel` 时，格 B 输入框草稿不丢失、右栏状态不串台；`1024×680` 最小窗口下双列无横向溢出裁切。

---

### Batch 2（Day 4 – Day 6 · 3 天）：只读边聊（Side Chat）全链路与结论回流

- **派活范围与改动文件**：
  - `crates/devpulse-runner/src/sidechat.rs`（新增）、`kb_qa.rs`、`engine.rs`、`lib.rs`：
    - 提炼共享只读多驱动流式执行器（支持 `CodexAppServer` `read-only + ephemeral` 线程续聊、`ClaudeStream`/`GrokStream` `read_only: true`、支持只读模式的 `Acp` 驱动并硬拒一切写/执行审批）；
    - 全驱动统一注入 `GIT_OPTIONAL_LOCKS=0`、接入只读工具调用次数熔断上限；
    - 实现 `cwd` 三级安全解析（`session.cwd` → 归档释放回退 `project.local_path` 绝不触发重建 worktree → 免仓回退知识库镜像）；
    - 在 `Engine::delete_task` 与 `auto_archive` 释放 worktree 前接入 `sidechat.stop_by_task(task_id)` 释放句柄。
  - `apps/desktop/src-tauri/src/lib.rs` & `apps/desktop/src/api.ts`：注册 `sidechat_list/detail/ask/stop/delete` 命令与 `dp-sidechat` 流式事件。
  - `apps/desktop/src/components/SideChatPanel.tsx`（新增）、`ThreadAnnotations.tsx`、`TaskPage.tsx`、`shortcuts.ts`：
    - `SelectionToolbar` 新增 `[边聊]`；主 `Composer` 识别 `/btw ` 与 `/side ` 前缀自动分流至边聊；`ChangesPanel` 文件头新增 `[边聊问此文件]`；顶栏气泡按钮与 `Mod+Shift+;` 快捷键；
    - 完成态回复提供 `[带回主对话]`（推入 `ComposerQuoteStrip`，扩展 `sourceRole: "sidechat"`）与 `[转独立任务]`（单屏跳预填 `NewTaskPage`，分屏支持旁格直接新建）。
- **验收标准**：
  1. **只读与零污染硬门禁（Rust 集成测试 `crates/devpulse-runner/tests/sidechat_isolation.rs`）**：
     - 主任务处于 `Running`（及 `Done`）时发起多轮边聊：主任务 `turns` 与 `turn_items` 行数 **0 新增**、未触发 `turn/steer`、工作区 `git status --porcelain` **0 新增脏文件**、`.git/index.lock` **0 残留**；
     - 删除正在跑边聊的主任务（尤其 Windows 路径下），`sidechat` 先停止子进程后 `remove_worktree` 一次成功不报占用。
  2. **前端交互验收（新增 `apps/desktop/tests/side_chat.test.tsx`）**：
     - 验证划选文字点 `[边聊]`、主框输 `/btw 问题`（断言 `api.dispatch` **未被调用**而 `api.sidechatAsk` 被调用）、`[带回主对话]` 正确插入主输入框引用条且不自动发送、`[转独立任务]` 正确带入项目与分支基线、左栏任务总数与概览待处理计数在边聊全程保持不变。

---

### Batch 3（Day 7 – Day 11 · 4 天）：同题多模型/多 Agent 赛马、横评 Diff 与选优合并清场

- **派活范围与改动文件**：
  - `crates/devpulse-runner/src/race.rs`（新增）、`engine.rs`、`auto_archive.rs`：
    - 实现 `repo_worktree_locks` 同仓建树互斥锁、磁盘与 worktree 配额前置预检、唯一 40 位 `base_commit` SHA 锁定、串行建 `2..=4` 棵 worktree（中途失败原子回滚已建空树）+ 同引擎 `250ms` 微错峰并发启动 `dispatch`；
    - 实现 `race_detail` 计分卡（聚合耗时、`TurnUsage`、`diff_stat`、`task_report` 测试命令通过数、`task_drift_reports` 状态）、`race_compare_files` 跨方案文件矩阵、赛马全部结束时的**单条聚合完成通知**（抑制子任务各自重复弹窗）；
    - 实现 `race_pick_winner`、`race_cleanup_losers(snapshot_dirty)`（`--no-verify` 本地快照后强制释放落选 dirty worktree 并归档）与 `race_reopen_after_undo`；`auto_archive` 对未决 `running/ready_to_pick` 赛马组加保护跳过。
  - `apps/desktop/src-tauri/src/lib.rs` & `apps/desktop/src/api.ts`：暴露 `race_*` 系列命令。
  - `apps/desktop/src/components/ModelPicker.tsx`、`RaceRosterStrip.tsx`（新增）、`RaceArenaBar.tsx`（新增）、`RaceDiffDrawer.tsx`（新增）、`NewTaskPage.tsx`、`TaskPage.tsx`、`Sidebar.tsx`、`capsuleAutoSync.ts`：
    - `AgentPicker` / `ModelPicker` 支持 `Shift`-click 多选、同模型 `+1` 抽样与 `+` 轻入口（单选默认态零视觉负担）；
    - 发车自动切入 `SplitWorkspace` + `RaceArenaBar`；支持 `[广播追问]`、`[Diff 横评]`（双栏并排各自相对共同 `base_commit` 的单文件 Diff 及可选单文件检出）、以及 `[选为胜出并合并…]`（串联 `CommitDialog` → `DriftPreActionDialog` + `gitPreMergeCheck` → `git merge --no-ff` → 一键归档释放落选 worktree → 支持一键撤销合并重选）；
    - 拦截未胜出参赛路的团队胶囊/飞书自动回写，仅在胜出确定时回写一次；侧栏支持 `🏁` 赛马组聚合折叠展示。
- **验收标准**：
  1. **Git 隔离与清理确定性测试（`crates/devpulse-runner/tests/race_workflow.rs`）**：
     - 同一本地 Git 仓并发创建 4 路赛马：断言 4 个会话的 `base_commit` **40 位 SHA 完全相等**、各自位于独立 `worktrees/<slug>-<short>` 与 `devpulse/<short>`、无 `.git/config.lock` 竞争失败；
     - 模拟 3 路各自产生已提交与**未提交脏文件**：选定 `#2` 合入 `main` 后调用 `race_cleanup_losers(snapshot_dirty = true)`，断言 `main` 包含 `#2` 改动且生成有效 `refs/devpulse/undo/<ms>`，`#1` 与 `#3` 的 worktree 物理目录 **已从磁盘彻底移除**、任务标为 `archived`、但 `#1/#3` 的本地分支仍可 `git show` 找回快照代码；接着调用 `undo_to` + `race_reopen_after_undo`，断言 `main` 精确回退且 `#1` 可 `reattach_worktree` 无损恢复！
  2. **前端全流程单测（新增 `apps/desktop/tests/race_mode.test.tsx`）**：
     - 验证 `Shift`-click 勾选 3 个模型展开 `RaceRosterStrip`、勾选 `inPlace` 时自动纠正为独立副本、关联 `reqDraft` 同步下发到全部参赛任务、发车后进入并排对比视图、未决期间不误触发 `syncCompletedTurnToCapsule`、合并向导与落选一键清理交互闭环。

---

### Batch 4（Day 12 – Day 14 · 3 天）：三件套联动收口、性能压测与发帖前实机验收

- **派活范围与改动文件**：
  - 三件套组合场景打通：在**赛马分屏对比视图**的某一路窗格内划选方案细节打开**只读边聊**查证代码 → 点 `[带回主对话]` 纠偏该路选手，或点 `[转独立任务]` 在第 3 格单独拉起修复；
  - 更新 `apps/desktop/src/shortcuts.ts`（快捷键说明弹窗同步收录分屏与边聊快捷键）、`docs/overview.md` 与 `docs/CHANGELOG.md`；
  - 执行全量构建、包体核对、双主题对比度门禁与收尾清理。
- **总验收与资源纪律清单（严格遵守 `AGENTS.md` 第 4 节）**：
  1. 开工前核验 `df -h /` 可用空间 `≥ 30 GiB`；常规 Rust 测试与 `clippy` 优先走 `./scripts/sandbox-ci.sh`（本地必要编译走 `./scripts/cargo-lowprio.sh test --workspace` 且并发 `≤ 2` 路）。
  2. 全量门禁全绿：
     - Rust：`cargo clippy --workspace --all-targets -- -D warnings` 与 `cargo test --workspace` 全绿；
     - 前端：`cd apps/desktop && pnpm test && pnpm build` 全绿（含 `palette_contrast.test.ts`、`design_system_gate.test.ts`、`desktop_shortcuts.test.tsx` 及新增的 `split_workspace` / `side_chat` / `race_mode` 测试套件）；
     - 包体核验：`apps/desktop/dist/assets/` Gzip 体积增量 `< 25 KiB`，`package.json` 运行时依赖零新增。
  3. **真实发帖演示剧本（端到端手工冒烟 1 次通关）**：
     - 在个人空间（零团队、未连 Hub）打开真实本地 Git 仓库 → 按住 `Shift` 选 `Codex` + `Claude Code` 两路同题发起一处 Bug 修复赛马 → 主窗口自动左右双屏实时流式输出 → 运行中在左格划选报错栈开 **Side Chat** 查清调用链（主会话不中断）→ 跑完后打开 **Diff 横评** 对比两路改动与测试结果 → 挑中胜出路走偏离检查 + `--no-ff` 合入本地分支并一键快照释放落选 worktree → 验证一键撤销点可用。
  4. **收尾铁律**：提交验收完成后立即执行 `rm -rf target` 释放本机可再生编译缓存。
