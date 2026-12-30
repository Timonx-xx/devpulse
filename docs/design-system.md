# devpulse：桌面端深色/浅色双主题设计规范

> **版本状态**：v2 双主题统一规范（用户定版 · 2026-12-26；2026-12-29 A/B 选 B 修订：浏览/导航列表选中态去描边）  
> **适用范围**：`apps/desktop/src/` 全部页面、弹窗、浮层、图表与兜底异常页  
> **唯一色彩源**：`apps/desktop/src/palette.css`（几何、阴影与组件规则位于 `apps/desktop/src/styles.css`）  
> **自动化门禁**：`apps/desktop/tests/palette_contrast.test.ts`、`apps/desktop/tests/filter_chip_style.test.ts`、`apps/desktop/tests/design_system_gate.test.ts`、`apps/desktop/tests/nav_lights.test.tsx`

---

## 1. 设计目标与质感准则

DevPulse 桌面端提供**浅色（Light）**与**深色（Dark）**两套一等公民主题，默认「跟随系统」并支持手动切换（持久化于 `localStorage["dp.theme"]`，同步原生窗口标题栏主题）。

视觉与交互质感对标 **Hermesh / Codex 桌面客户端**的精密工具感，但**严守原创与合规边界**：仅对齐空间层次、灰度阶梯、交互反馈与克制用色；应用 Logo（`src/brand/`）、名称、21 个 Agent 官方标识（`src/assets/agents/`）、飞书官方标识（`src/assets/sources/`）与线性图标（`src/components/Icon.tsx`）均为自有或官方授权素材，**严禁复制、引用或打包任何参考客户端的图片、字体、样式文件或文案**。

### 五条核心铁律

1. **冷中性单调海拔，深浅同构不塌陷**  
   浅色以清透冷白画布配微沉侧栏与细描边卡片；深色以带微冷石板底调的石墨灰分层递进（代码凹槽 `<` 侧栏/分段凹槽 `<` 主画布 `<` 容器卡片 `<` 浮层 `<` 凸起控件/分段滑块），绝不使用纯黑 `#000000`，也绝不允许相邻两个层级坍缩为同一色值。
2. **双轨语义选中态：浏览沉静高辨识、激活鲜明零歧义**  
   - **浏览与导航定位**（你在看哪一页/哪一行）：采用**阶梯中性选中底 + 字重与图标提亮（深浅主题均不加描边）**，描边仅留给键盘焦点环、分段滑块、筛选胶囊与可选方案卡，严禁给浏览列表加按钮式边框、大面积铺满高饱和蓝底，或退化为低于悬停态的 5% 极弱灰底。  
   - **状态开启、筛选激活与方案选定**（你打开了什么开关、激活了哪个过滤器、选定了哪张配置卡）：采用**强调色柔底 + `1px` 强调描边 + 强调文字**（表单开关/勾选采用**实底强调色**），让激活条件一眼可辨。
3. **完整交互五态 + 键盘焦点环闭环**  
   所有可交互元素必须具备语义一致的 **默认（Default）→ 悬停（Hover）→ 按下（Pressed `:active`）→ 选中（Selected）→ 禁用（Disabled）** 及 **键盘焦点环（`:focus-visible`）**。全面废除 `filter: brightness()` 变色，避免深色模式下文字与图标发灰发脏。
4. **颜色只表达语义与状态，零硬编码、零即兴混色、不反色**  
   业务组件与页面严禁直写 `#hex` / `rgb()` / `hsl()` 或随手拼写 `color-mix()` 任意百分比。浅色模式不出现深底白字 Tooltip/标签/勾选，深色模式不出现白底黑字浮层（实底主按钮、危险主按钮、开关圆钮与二维码白底静区除外）。
5. **整数像素边界与全矩阵 WCAG AA 门禁**  
   全站分隔线与描边统一使用 `1px` 整数像素（废除在 Windows 100%/125% 缩放下发虚断线的 `0.5px` / `0.75px`）。一/二/三级正文、强调文字、成功/警告/危险/信息文字及扩展分类文字，在全部背景层、选中底和同色柔底徽标上对比度**一律 `≥ 4.5:1`**；实底按钮文字对比度**一律 `≥ 4.5:1`**。

---

## 2. 现有界面问题审计（基线快照）

对 `apps/desktop/src/palette.css`、`apps/desktop/src/styles.css`（2,184 行）及全部 80+ 个 `.tsx/.ts` 文件的全量扫描共定位 **7 类系统性问题**：

| 编号 | 问题类别 | 现有代码实证（文件与行号） | 视觉与工程后果 |
| --- | --- | --- | --- |
| **A1** | **双轨令牌分裂与未定义幽灵变量** | `palette.css:2-35` 定义 `--canvas`/`--ink`/`--primary`/`--positive`/`--caution`/`--negative`；`styles.css:3-48` 又重造 `--win`/`--l1`/`--accent`/`--ok`/`--warn`/`--danger` 等 50+ 别名；`styles.css:1601-1603` `.mig-step-btn` 引用了**全仓未定义**的 `var(--fg)` 与 `var(--fg2)`。 | 同一语义在全站有 2~4 个名字（如运行绿混用 `--presence`/`--live`/`--dot-ok`/`--ok`），迁移向导步骤按钮文字因变量未定义回退异常。 |
| **A2** | **选中态过弱、悬停倒挂与 6 种样式打架** | ① `styles.css:1974-1983` 末尾 `:is(...)` 补丁把 `.team-mode.on`、`.feishu-bind-card.sel`、`.sync-ver.sel`、`.hist-chip.on`、`.drift-hist-tab.on` 强行拍成 `var(--fill)`（5% 透明灰），在 `--surface` 上对比度仅 **1.09:1（浅）/ 1.13:1（深）**，比 `:hover`（`--fill2` 8% / `--win3` 9%）更浅，产生**悬停比选中更明显**的倒挂；<br>② 主区列表选中（`.kb-row.sel`、`.git-row.on`、`.set-nav .nav.sel`）仅 8% 灰底（浅 **1.17:1** / 深 **1.23:1**），无内描边与图标提亮；<br>③ 补丁漏网处（`.sp-row[aria-selected=true]` L2131、`.kb-cats .on` L779、`.mig-step-btn.on` L1602、`.req-step.active` L1670、`.hl-card.active` L487）仍保留蓝底蓝边，全站并存 6 套冲突选中态。 | 用户在高密度任务、分支、知识库、飞书子表与筛选栏中难以一眼定位当前项，筛选器是否激活无法分辨。 |
| **A3** | **深浅背景层级塌陷，靠暗色补丁硬撑** | 浅色 `--canvas`、`--raised`、`--tile` 同为 `#ffffff`，`--surface` 与 `--rail` 同为 `#f4f4f7`；深色 `palette.css:17` 中 `--surface` 与 `--raised` 同为 `#29292d`！导致 `styles.css:908, 1070, 1087, 1264, 1846, 1869` 被迫手写 `[data-theme="dark"]` 临时补丁，甚至借用代码块底 `--code`（`#18181b`）充当普通信息行背景；`styles.css:45` 深色 `--seg-on: #56565b` 硬编码，其上次要文字对比度跌至 **3.51:1**。 | 深浅模式海拔逻辑不一致，卡片嵌卡片时边界消失，新增组件极易在深色下糊成一片。 |
| **A4** | **按下态（Pressed）全站缺失，禁用态与焦点环碎片化** | ① 2,184 行 CSS 仅 `styles.css:209` `.btn:active` 1 处定义了按下态（且用 `filter: brightness(.93)`），导航、任务行、菜单项、列表行、分段项、胶囊均无 `:active` 反馈；<br>② 深色 `--primary-hover: #5b75ff` 配白字对比度仅 **3.87:1**（未达 4.5:1）；<br>③ 禁用透明度散落 `0.4`（L57）、`0.45`（L240）、`0.5`（L224）、`0.66`（L972）、`0.68`（L2077）、`0.72`（L964）；<br>④ 焦点环并存 4 种写法，`.side-filter:focus-within`（L112）用灰线，`.ftabs-l button:focus-visible`（L756）和 `.job-row:focus-visible`（L1876）关掉 `outline` 仅改灰底，与悬停混同。 | 点击缺乏桌面原生踏实感；键盘 Tab 导航在筛选栏与后台任务列表中丢失焦点位置。 |
| **A5** | **70+ 处即兴 `color-mix` 与三种“警告色”串味** | 成功柔底混出 `6%/7%/9%/10%/11%/12%/13%/14%/15%` 9 档；警告柔底混出 `6%~18%` 10 档，且混用 `--warn`（棕褐文字色）、`--pending`（琥珀指示灯）、`--orange`/`--apricot`（杏红图表色，L692/L705 额度告警）；`styles.css:1412-1519` 多处用 `color-mix(..., var(--l1))` 二次混调文字色。 | 同类状态徽标与横幅在不同页面深浅不一、色相漂移，且脱离 `palette_contrast.test.ts` 对比度守护。 |
| **A6** | **硬编码色值散落于 CSS 与 TSX** | ① `components/ErrorBoundary.tsx:84-173` 硬编码整套旧暗色值（`#141518`、`#1d1f24`、`#3b82f6`、`rgba(239,68,68,...)`），浅色模式下崩溃兜底页风格割裂；<br>② `styles.css:12` `--danger-bg: #d7333f`、`styles.css:476-491` `mark.dp-hl` 6 处硬编码琥珀 `rgba(...)`、`styles.css:2182-2183` `.source-badge-feishu` 硬编码 `#3370ff/#1456f0/#8cb4ff`、`styles.css:369` `.nt-agents` `#fbfbfc/#1f2222`、`styles.css:1062` `.look-w` 8 处主题缩略图硬编码、10+ 处裸写 `#fff`/`white`、`pages/TeamPage.tsx:2966` 内联 `#d97706`。 | 换肤或校准色板时多处漏改，部分硬编码区缺乏深浅适配与对比度校验。 |
| **A7** | **状态灯类名分裂、语义串色与亚像素描边** | ① 状态灯散为 `.task-light`/`.nav-light`/`.dot`/`.nt-dot`/`.nt-recent-dot`/`.presence`/`.route-live`/`.sp-dot`/`.dot-mini` 9 套类名；<br>② `.nt-recent-dot.done`（L405）对“已完成”亮绿点（违反“已完成不亮灯、绿灯专属运行/在线”），且与 `.avatar i.on`（L267）均误用暗沉文字绿 `--ok`（`#0f6b39`）代替信号亮绿 `--presence`；`.dot-off`（L1198）误用 `--l4`（`#e1e1e2`）在浅色下近乎隐形；<br>③ 30+ 处 `0.5px` / `0.75px` 描边在 Windows 非整数 DPI 下发虚。 | 绿灯语义混淆（分不清是已完成还是运行中），离线灰点深浅不一，Windows 端卡片边缘模糊。 |

---

## 3. 统一设计令牌规范（Design Tokens）

所有颜色与材质令牌统一收口至 `apps/desktop/src/palette.css`，按**语义角色**命名，浅色（`:root`）与深色（`:root[data-theme="dark"]`）一一对应、语义严格一致。

### 3.1 背景层级（Background Hierarchy）

深浅两套模式均遵循清晰的**海拔分层（Elevation Layering）**：

- **浅色海拔逻辑**：画布 `#ffffff` 清透舒展；侧栏 `#f3f4f7` 微沉锚定框架；容器卡片 `#f6f7fa` 配 `1px` 细描边承载分组；卡片内节点/主输入舱/分段滑块 `#ffffff` 再次浮起；分段凹槽 `#e9ebf0` 明确内陷。
- **深色海拔逻辑**：严格单调递增——代码凹槽 `#141519` / 分段凹槽 `#15161a` `<` 侧栏 `#17181c` `<` 主画布 `#1b1c21` `<` 对话气泡 `#22242b` `<` 容器卡片 `#23252c` `<` 浮层 `#262931` `<` 凸起输入舱 `#282b33` `<` 内嵌块 `#2b2e37` `<` 分段滑块 `#2d3039`。**彻底消除深色 `--surface == --raised` 塌陷，禁止再写 `[data-theme="dark"]` 借用 `--bg-editor` 充当普通卡片底。**

| 层级 | 标准令牌 | 旧变量映射（待收敛） | 浅色（Light） | 深色（Dark） | 语义用途与边界 |
| --- | --- | --- | --- | --- | --- |
| **L0 侧栏底** | `--bg-rail` | `--rail` `--side` | `#f3f4f7` | `#17181c` | 主窗口左侧导航栏、抽屉式侧栏底色 |
| **L1 主画布** | `--bg-canvas` | `--canvas` `--win` | `#ffffff` | `#1b1c21` | 主工作区、会话流、知识库正文、设置右栏、分支图画布 |
| **L2 容器卡片** | `--bg-surface` | `--surface` `--win2` | `#f6f7fa` | `#23252c` | 概览链路图与指标卡、设置分组卡（`.fg-card`）、胶囊卡、分栏筛选头 |
| **L2b 列表面板** | `--bg-canvas` + `1px --border-default` | — | `#ffffff` | 随画布 | 概览「实时」的待处理、任务与团队动态（`.ov-panel`）：不铺灰底，让链路图成为页内唯一灰底区域 |
| **L3 凸起层** | `--bg-raised` | `--raised` `--btn` `--field` | `#ffffff` | `#282b33` | 派活主输入舱（`.nt-card`/`.cmp`）、次级实底按钮、标准输入框底 |
| **L3b 卡片内节点** | `--bg-tile` | `--tile` `--node` `--hub` | `#ffffff` | `#2b2e37` | 位于 `--bg-surface` 内部的二次凸起节点（链路图节点、附件角标） |
| **L4 凹槽轨道** | `--bg-control` | `--control` `--inset` `--seg` | `#e9ebf0` | `#15161a` | 分段控件外槽、紧凑下拉底、内嵌进度条底槽 |
| **L4b 分段滑块** | `--bg-seg-thumb` | `--seg-on` | `#ffffff` | `#2d3039` | 分段控件（`.seg` / `.commit-mode-tab`）当前激活滑块实底 |
| **L5 浮层面板** | `--bg-popover` | `--popover` `--glass` | `#fcfcfd` | `#262931` | 下拉菜单、右键菜单、任务悬浮卡（`.thc`）、图表 Tooltip、Toast |
| **L6 模态弹窗** | `--bg-dialog` | —（原混用 `--win`） | `#ffffff` | `#23252c` | 居中模态对话框（`.dialog`）主体底色，深色下高于画布与遮罩分离 |
| **顶栏毛玻璃** | `--bg-toolbar` | —（原内联 `color-mix`） | `rgba(255, 255, 255, 0.86)` | `rgba(27, 28, 33, 0.84)` | 主区吸顶工具栏（`.ctool`），配 `backdrop-filter: blur(20px) saturate(1.4)` |
| **模态遮罩** | `--bg-scrim` | `--scrim` | `rgba(18, 21, 28, 0.24)` | `rgba(0, 0, 0, 0.52)` | 弹窗与全局搜索背景遮罩（`.scrim` / `.peek-scrim`） |
| **代码/终端底** | `--bg-editor` | `--editor` `--code` | `#f5f6f9` | `#141519` | 代码块、Diff 视图、命令输出（`.out`）、只读日志井 |
| **行内代码底** | `--bg-code` | `--code-bg` | `#eceef3` | `#282a32` | Markdown 与说明文案中的行内 `code` 标签底 |
| **用户气泡底** | `--bg-bubble` | `--bubble-bg` `--bubble` | `#f4f5f8` | `#22242b` | 会话流用户消息气泡、计划清单卡（`.todo`）、会话摘要卡底 |
| **新任务柔光 A** | `--glow-a` | `--glow-a` | `#d8eef2` | `#1c2f34` | 新任务空白页左上极弱环境径向柔光（仅装饰，不承载对比度） |
| **新任务柔光 B** | `--glow-b` | `--glow-b` | `#e7dfff` | `#2a2540` | 新任务空白页右上极弱环境径向柔光 |

---

### 3.2 文字层级（Text Hierarchy）

三级可读正文全部采用**不透明实色**（禁止用透明度降级正文导致在深浅复杂底色上对比度失控），在全部 16 种实色背景与全部透明叠加选中底上对比度均 **`≥ 4.5:1`**，且严格保持 `一级 > 二级 > 三级` 对比度阶梯。

| 层级 | 标准令牌 | 旧变量映射 | 浅色（Light） | 浅色画布对比度 | 深色（Dark） | 深色画布对比度 | 语义用途与边界 |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **一级主文字** | `--text-primary` | `--ink` `--l1` `--bubble-fg` | `#181a20` | **17.39 : 1** | `#eaecf2` | **14.40 : 1** | 页标题、任务标题、正文、输入框文字、选中项文字、主图标 |
| **二级次要文字** | `--text-secondary` | `--secondary` `--l2` | `#484c56` | **8.68 : 1** | `#b9bdc9` | **9.11 : 1** | 卡片说明、表头、表单标签、未选中页签/列表副文案、常规操作图标 |
| **三级弱辅文字** | `--text-tertiary` | `--quiet` `--l3` | `#565b66` | **6.82 : 1** | `#a9aebc` | **7.73 : 1** | 时间戳、快捷键提示、分组标题、字数统计、输入框 `::placeholder`、折叠箭头 |
| **禁用态文字** | `--text-disabled` | — | `#989ea9` | 2.68 : 1（豁免） | `#686d7b` | 3.04 : 1（豁免） | 仅用于 `disabled` 控件文字与图标（WCAG 禁用控件豁免项，严禁用于可读说明） |
| **实底反白文字** | `--text-on-solid` | `--contrast`（及散落 `#fff`） | `#ffffff` | ≥ 4.50 : 1（对实底） | `#ffffff` | ≥ 4.50 : 1（对实底） | 实底主按钮（`--accent`）、危险主按钮（`--danger`）、成功实底、计数徽标与勾选对勾 |
| **纯装饰暗纹** | `--decorative-faint` | `--faint` `--c0` | `#989ea9` | — | `#686d7b` | — | 空心停止环、跑马灯扫光过渡峰、离线默认底点；**严禁用于任何文字** |

---

### 3.3 边框层级（Border Hierarchy）

全站统一 **`1px` 整数像素线宽**（禁止新增 `0.5px` / `0.75px`），按视觉权重分 5 级：

| 层级 | 标准令牌 | 旧变量映射 | 浅色（Light） | 深色（Dark） | 语义用途与边界 |
| --- | --- | --- | --- | --- | --- |
| **弱分隔线** | `--border-subtle` | `--rule` `--sep` | `#eceef2` | `#2b2e36` | 页面内部分栏线、顶栏底线、表格行线、设置项内部分隔线、折叠面板顶线 |
| **侧栏分隔线** | `--border-rail` | `--rail-rule` | `#e3e5ec` | `#292c34` | 左侧栏与主画布右边界、侧栏底部空间切换器顶部分隔线 |
| **常规容器边** | `--border-default` | `--stroke` `--edge` `--bubble-line` | `#dfe2e9` | `#343843` | 容器卡片外框、对话气泡描边、浮层菜单与弹窗外轮廓、次级按钮 `1px` 环 |
| **强控件描边** | `--border-strong` | `--field-line` `--field-bd` | `#cfd3dd` | `#454a58` | 文本输入框、下拉框、未勾选复选框/单选框外框、卡片悬停态升级描边 |
| **中性锚定描边** | `--border-selected` | — | `#c1c7d4` | `#4d5365` | 分段激活滑块、次级按钮激活态、输入框/下拉悬停态与分栏拖拽线的 `1px` 锚定边（**严禁用于浏览/导航列表选中行**） |

---

### 3.4 强调色（Accent）

单一品牌冷靛蓝（Indigo-Blue），深浅模式独立校准色相明度：浅色沉稳锐利，深色实底保证与纯白文字对比度 **`≥ 4.5:1`**（修复旧版深色 `--primary-hover: #5b75ff` 仅 `3.87:1` 的缺陷），深色文字态提亮至清透冰蓝 `#a3b4ff` 以在各级暗底上达到 `≥ 4.9:1`。

| 令牌 | 旧变量映射 | 浅色（Light） | 深色（Dark） | 对比度核验 | 语义用途与边界 |
| --- | --- | --- | --- | --- | --- |
| `--accent` | `--primary` `--accent` | `#3655f5` | `#3b59f8` | 对 `#fff`：浅 **5.55:1** / 深 **5.19:1** | 主操作按钮（`.btn.primary`）、已开启开关、已勾选框、进度条填充、计数红蓝角标 |
| `--accent-hover` | `--primary-hover` `--accent-h` | `#2946e0` | `#4764ff` | 对 `#fff`：浅 **6.82:1** / 深 **4.52:1** | 实底主按钮 `:hover` 态 |
| `--accent-active` | — | `#1f3ac7` | `#2e4be6` | 对 `#fff`：浅 **8.47:1** / 深 **6.34:1** | 实底主按钮 `:active` 按下态 |
| `--accent-text` | `--primary-text` `--accent-fg` | `#2541d4` | `#a3b4ff` | 全底色 **≥ 5.05:1** | 文字链接（`.link` / `.md a`）、激活胶囊文字、进行中状态字、引用源标题 |
| `--accent-subtle` | `--accent-bg` | `rgba(54, 85, 245, 0.10)` | `rgba(92, 120, 255, 0.15)` | 承载 `--accent-text` **≥ 5.4:1** | 筛选激活胶囊底、可选配置卡选中底、分类主标签底、拖拽投放高亮底 |
| `--accent-subtle-hover` | — | `rgba(54, 85, 245, 0.15)` | `rgba(92, 120, 255, 0.21)` | 承载 `--accent-text` **≥ 4.9:1** | 激活胶囊与已选定卡片的 `:hover` 态 |
| `--accent-subtle-active` | — | `rgba(54, 85, 245, 0.20)` | `rgba(92, 120, 255, 0.26)` | — | 激活胶囊与已选定卡片的 `:active` 按下瞬态 |
| `--accent-border` | — | `rgba(54, 85, 245, 0.30)` | `rgba(118, 142, 255, 0.38)` | — | 激活筛选胶囊、强调信息框（`.banner.update`）、忙碌按钮的 `1px` 描边 |
| `--accent-border-strong` | — | `#3655f5` | `#5c78ff` | 对画布 **≥ 3.8:1** | 可选定方案卡（`.team-mode.on`）、焦点步骤卡、下划线页签底部 `2px` 激活线 |

---

### 3.5 选中态规范（Selection States）—— 根治“选中态弱”

全站严禁再使用随意的 5% 透明灰或无差别涂蓝，所有选中态严格按**控件职责**归入 **S1 / S2 / S3** 三级语义体系：浏览/导航定位（S1）采用**纯中性选中底 + 字重与图标提亮（去描边）**，分段滑块（S2）与状态/筛选/方案激活（S3）保留明确边界或强调描边：

| 级别 | 适用组件范围 | 选中底令牌 | 选中悬停令牌 | 边界与字重锚点 | 设计判定准则 |
| --- | --- | --- | --- | --- | --- |
| **S1a 侧栏浏览选中** | 侧栏一级导航 `.side .nav.sel`、侧栏任务行 `.side .row.sel`、空间切换展开态 `.space-sw[aria-expanded=true]` | `--bg-rail-selected`<br>浅 `#dfe2ea` / 深 `#2c2f39` | `--bg-rail-selected-hover`<br>浅 `#d7dbe5` / 深 `#323642` | **无描边**（不加 `border` 或 `inset box-shadow`）；文字 `--text-primary`（导航 `600`、任务行 `500`）；图标 `--text-primary` | 侧栏定位当前页面或当前任务，中性冷静不抢右侧正文，去描边后不与按钮及键盘焦点环混淆 |
| **S1b 主区/浮层列表浏览选中** | 通用导航 `.nav.sel`、设置左栏 `.set-nav .nav.sel`、知识库树 `.kb-row.sel`、Git 全部/分支/提交/文件行 `.gb-all.on`/`.br.on`/`.git-row.on`/`.sp-file.sel`/`.commit-file-row.sel`、全局搜索当前行 `.sp-row[aria-selected=true]`、共享中心文件行 `.store-files button.on`、菜单当前单选项 `.menu button[aria-checked=true]` | `--fill-selected`<br>浅 `rgba(24,26,32,0.08)`<br>深 `rgba(234,236,242,0.09)` | `--fill-selected-hover`<br>浅 `rgba(24,26,32,0.11)`<br>深 `rgba(234,236,242,0.125)` | **无描边**（不加 `border` 或 `inset box-shadow`）；标题字重升至 `500/600`、文字与主图标升至 `--text-primary`（菜单单选项右侧附 `--accent-text` 对勾 `.tick`） | 严格保证 `默认 < 悬停(5%) < 选中(8%~9%) < 选中悬停(11%~12.5%)`，彻底杜绝悬停比选中更深，且不与焦点环混淆 |
| **S2 分段与页签切换选中** | ① 分段控件 `.seg button.on`、提交模式 `.commit-mode-tab.on`；<br>② 下划线页签 `.ftabs-l button.on`、透视抽屉页签 `.agent-inspector-tabs button.on` | ① `--bg-seg-thumb`<br>浅 `#ffffff` / 深 `#2d3039`<br>② 透明底（下划线式） | ① 保持 `--bg-seg-thumb`<br>② `--fill-hover` | ① `box-shadow: 0 0 0 1px var(--border-selected), var(--shadow-xs)`，字重 `500`；<br>② 底部 `box-shadow: inset 0 -2px 0 var(--accent-border-strong)`，文字 `--text-primary` 字重 `600` | 凹槽内滑块深浅同构浮起；同一区域有多组筛选时按层级拆控件：范围用分段、类型用下划线页签、数量不定的项目用下拉，不把它们排成一串胶囊（见团队协作动态）；下划线页签用 `2px` 强调色底线明确当前分类视图 |
| **S3a 筛选与预设激活胶囊** | `.kb-chips button.on`、`.feishu-subtab.on`、`.team-chip.on`、`.preset-chip.on`、`button.chip.on`、`.hist-chip.on`、`.hist-tag-pill.on`、`.us-pop.on`、`.drift-hist-tab.on`、`.kbqa-att-btn.on` | `--accent-subtle` | `--accent-subtle-hover` | `box-shadow: inset 0 0 0 1px var(--accent-border)`；文字与图标 `--accent-text`，字重 `500` | 明确提示用户“当前列表存在激活的过滤条件或已选中的预设值”，与未激活的灰色胶囊拉开语义差距，禁止用实心主按钮（`.btn.primary`）充当预设选项 |
| **S3b 可选定方案/配置卡** | 团队模式卡 `.team-mode.on`、飞书绑定卡 `.feishu-bind-card.sel`、飞书全量入口 `.feishu-all-btn.sel`/`.feishu-sub-row.sel`、同步冲突版本 `.sync-ver.sel`、需求草稿卡 `.req-draft-item.sel`、知识分类卡 `.kb-cats .on`、高亮卡 `.hl-card.active`、迁移步骤 `.mig-step-btn.on`、链路节点 `.route-node[aria-pressed=true]` | `--accent-subtle` | `--accent-subtle-hover` | `border: 1px solid var(--accent-border-strong)`；标题 `--text-primary`（`600`），角标/前导图标 `--accent-text`（外观卡 `.look.on .look-s` 用 `2px` `--accent-border-strong` 外框） | 多卡择一或当前激活目标卡，必须具备强结构边框与微柔底，杜绝旧版 5% 灰底看不出选了哪张卡 |
| **S3c 表单勾选与开关** | `.switch:checked`、`input[type="checkbox"]:checked`、`.pick input:checked`、`.meta-toggle`、`.kbqa-chk.on`、`.kb-attrs .on i` | `--accent` | `--accent-hover` | 对勾/圆点使用 `--text-on-solid`（`#ffffff`），去内描边 | 布尔开启/勾选态统一实底强调色 |

---

### 3.6 悬停（Hover）与按下（Pressed `:active`）令牌

按元素所在表面提供严格单调的交互阶梯（`Default < Hover < Pressed`），**全面替代 `filter: brightness()`**：

| 宿主场景 | 交互态 | 标准令牌 | 旧变量映射 | 浅色（Light） | 深色（Dark） | 说明 |
| --- | --- | --- | --- | --- | --- | --- |
| **侧栏（Rail）** | 悬停 `:hover` | `--bg-rail-hover` | `--rail-hover` | `#e9ebf0` | `#22242b` | 侧栏导航、任务行、空间切换器未选中悬停 |
| **侧栏（Rail）** | 按下 `:active` | `--bg-rail-pressed` | —（新增） | `#d3d7e2` | `#272a33` | 侧栏导航、任务行点击瞬态（`80ms`） |
| **画布 / 卡片 / 浮层** | 悬停 `:hover` | `--fill-hover` | `--fill` | `rgba(24, 26, 32, 0.05)` | `rgba(234, 236, 242, 0.055)` | 列表行、菜单项、幽灵按钮、链接背景悬停 |
| **画布 / 卡片 / 浮层** | 强悬停 / 浅填充底 | `--fill-subtle` | `--fill2` | `rgba(24, 26, 32, 0.075)` | `rgba(234, 236, 242, 0.08)` | 幽灵图标按钮悬停、中性胶囊/标签默认浅灰底、搜索框底 |
| **画布 / 卡片 / 浮层** | 按下 `:active` | `--fill-pressed` | `--fill3` | `rgba(24, 26, 32, 0.10)` | `rgba(234, 236, 242, 0.11)` | 幽灵按钮、列表行、菜单项、下拉触发器按下瞬态 |
| **次级实底按钮（`.btn`）** | 默认 / 悬停 / 按下 | `--bg-btn` / `--bg-btn-hover` / `--bg-btn-active` | `--btn` | `#ffffff` / `#f2f4f8` / `#e7eaf0` | `#282b33` / `#30343e` / `#24272f` | 配 `1px` `--border-default`（悬停升至 `--border-strong`），文字清晰不发灰 |
| **可点击容器卡** | 悬停 / 按下 | `--bg-card-hover` / `--bg-card-active` | `--win3` | `#eef0f5` / `#e6e9f0` | `#292c35` / `#24272f` | `.capsule-card`、`.nt-recent-item`、`.drift-cand-item` 整卡可点反馈 |

---

### 3.7 禁用态（Disabled）令牌

结束全站 `0.4 ~ 0.72` 六档随意透明度的混乱，区分**“独立原子控件禁用”**、**“复合容器禁用”**与**“忙碌执行态（Busy）”**：

| 令牌 | 浅色（Light） | 深色（Dark） | 适用规则 |
| --- | --- | --- | --- |
| `--bg-disabled` | `#f1f2f6` | `#202229` | 禁用的输入框（`.input:disabled`）、块级下拉（`.select.block:disabled`）、实底按钮禁用底 |
| `--text-disabled` | `#989ea9` | `#686d7b` | 禁用按钮、禁用菜单项、禁用输入框与发送圆钮（`.btn.send:disabled`）文字及图标色 |
| `--border-disabled` | `#e4e6ec` | `#2c2f38` | 禁用输入框与次级按钮外框色 |
| `--opacity-disabled` | `0.45` | `0.45` | 开关（`.switch:disabled`）、复选/单选框、含多色图标的复合按钮统一透明度；**已停用/已归档只读展示行**（非表单禁用，如 `.contact.is-disabled`、`.team-inv-item.is-inactive`）统一使用 `--opacity-muted-row: 0.65` |

> **禁用交互铁律**：所有 `:disabled` / `[aria-disabled="true"]` 元素统一设置 `cursor: not-allowed`（静态不可点分组标题除外），且 `:hover`、`:active` 选择器必须带 `:not(:disabled)` 守卫，严禁禁用控件在悬停时变色或浮起。异步提交中（`.btn.busy:disabled`）不属于常规禁用：保持 `opacity: 1`、底色 `--accent-subtle`、文字 `--accent-text`、边框 `--accent-border` 并展示 `.spin` 转圈。

---

### 3.8 焦点环（Focus Ring）令牌

仅对键盘聚焦（`:focus-visible`）及输入舱聚焦（`:focus-within`）展示，鼠标点击（`:focus:not(:focus-visible)`）一律不留残影；**严禁任何组件写 `outline: none` 后仅靠灰色背景充当焦点态**。

| 令牌 | 浅色（Light） | 深色（Dark） | 组合样式与适用组件 |
| --- | --- | --- | --- |
| `--focus-ring-color` | `rgba(54, 85, 245, 0.72)` | `rgba(118, 142, 255, 0.78)` | 通用键盘焦点描边色（对画布与侧栏对比度均 `≥ 3.2:1`） |
| `--focus-ring-halo` | `rgba(54, 85, 245, 0.16)` | `rgba(92, 120, 255, 0.24)` | 输入框与输入舱聚焦外扩柔光环 |
| `--focus-ring-input` | `0 0 0 1px var(--accent) inset, 0 0 0 3px var(--focus-ring-halo)` | 同左（随令牌切换） | `.input:focus`、`.select.block:focus-visible`、`.side-filter:focus-within`、`.gb-q:focus-within`、`.kb-edit:focus`、`.kbqa-box:focus-within` |
| `--focus-ring-danger` | `0 0 0 1px var(--danger) inset, 0 0 0 3px var(--danger-subtle)` | 同左（随令牌切换） | `.input.is-error:focus` 校验错误态输入框聚焦 |

- **通用按钮/页签/胶囊/链接 `:focus-visible`**：`outline: 2px solid var(--focus-ring-color); outline-offset: 2px;`
- **紧凑列表行/侧栏行 `:focus-visible`**（防父容器 `overflow: hidden` 裁切）：`outline: 2px solid var(--focus-ring-color); outline-offset: -2px;`
- **浮层菜单项 `.menu button:focus-visible`**：`background: var(--fill-hover); box-shadow: inset 0 0 0 1.5px var(--focus-ring-color);`
- **派活大输入舱 `.nt-card.glass:focus-within, .cmp.glass:focus-within`**：`box-shadow: 0 0 0 1px var(--accent-border-strong), 0 0 0 3px var(--focus-ring-halo), var(--shadow-xs);`

---

### 3.9 语义状态色：成功 / 警告 / 危险 / 信息 / Diff / 高亮

每类状态配齐 **实底（Solid）+ 悬停（Hover）+ 按下（Active）+ 文字（Text）+ 柔底（Subtle）+ 描边（Border）** 完整契约，**彻底取代全站 70+ 处随手拼写的 `color-mix()`**：

| 状态域 | 令牌组 | 旧变量映射 | 浅色（Light） | 深色（Dark） | 对比度与用途 |
| --- | --- | --- | --- | --- | --- |
| **成功（Success）** | `--success`<br>`--success-hover`<br>`--success-active`<br>`--success-text`<br>`--success-subtle`<br>`--success-border` | `--positive` `--ok`<br>（实底/悬停/按下/柔底/描边原缺失） | `#127d48`<br>`#0e6b3d`<br>`#0a5933`<br>`#0c6137`<br>`rgba(12, 97, 55, 0.11)`<br>`rgba(12, 97, 55, 0.28)` | `#117a46`<br>`#13834c`<br>`#0e693c`<br>`#4ad890`<br>`rgba(74, 216, 144, 0.14)`<br>`rgba(74, 216, 144, 0.32)` | 实底配 `#fff` **≥ 4.58:1**；`--success-text` 在全表面与 `--success-subtle` 上 **≥ 5.4:1**。用于已完成/校验通过徽标、`.banner.ok`、探针通过卡、安全提示。 |
| **警告（Warning）** | `--warning`<br>`--warning-hover`<br>`--warning-active`<br>`--warning-text`<br>`--warning-subtle`<br>`--warning-border` | `--caution` `--warn`<br>（收编原误用 `--pending` 与 `--orange` 的告警区） | `#994c05`<br>`#854104`<br>`#703603`<br>`#783f04`<br>`rgba(184, 92, 7, 0.12)`<br>`rgba(184, 92, 7, 0.32)` | `#9c4e07`<br>`#ab5608`<br>`#874305`<br>`#f5b55c`<br>`rgba(245, 181, 92, 0.15)`<br>`rgba(245, 181, 92, 0.35)` | 实底配 `#fff` **≥ 4.79:1**；`--warning-text` 在全表面与 `--warning-subtle` 上 **≥ 5.6:1**。统一用于 `.banner.warn`、审批待确认卡 `.approval.active`、额度超阈值告警、冲突/过期胶囊。 |
| **危险（Danger）** | `--danger`<br>`--danger-hover`<br>`--danger-active`<br>`--danger-text`<br>`--danger-subtle`<br>`--danger-border` | `--danger-bg` (`#d7333f`)<br>`--negative` `--danger` | `#cf2736`<br>`#b51e2c`<br>`#9c1723`<br>`#a81c29`<br>`rgba(207, 39, 54, 0.10)`<br>`rgba(207, 39, 54, 0.30)` | `#c72837`<br>`#d42f3e`<br>`#ad202d`<br>`#ff8f98`<br>`rgba(255, 143, 152, 0.14)`<br>`rgba(255, 143, 152, 0.35)` | 实底配 `#fff` **≥ 4.66:1**；`--danger-text` 在全表面与 `--danger-subtle` 上 **≥ 5.0:1**。用于 `.btn.primary.danger`、删除/吊销菜单项、`.banner.danger`、敏感文件阻断框、表单报错。 |
| **信息（Info）** | `--info-text`<br>`--info-subtle`<br>`--info-border` | `--information` | `#2541d4`<br>`rgba(54, 85, 245, 0.09)`<br>`rgba(54, 85, 245, 0.26)` | `#9eb2ff`<br>`rgba(92, 120, 255, 0.14)`<br>`rgba(118, 142, 255, 0.34)` | `--info-text` 全表面 **≥ 4.8:1**。用于更新进度条 `.banner.update`（发现新版改用弹窗 `UpdateDialog`，此条只在弹窗收起后显示安装进度）、胶囊恢复提示框 `.cap-restore-box`、推送引导框。 |
| **Diff 增删** | `--diff-add-text`<br>`--diff-add-bg`<br>`--diff-del-text`<br>`--diff-del-bg` | `--add-fg` `--add-bg`<br>`--del-fg` `--del-bg` | `var(--success-text)`<br>`rgba(12, 97, 55, 0.10)`<br>`var(--danger-text)`<br>`rgba(207, 39, 54, 0.09)` | `var(--success-text)`<br>`rgba(74, 216, 144, 0.12)`<br>`var(--danger-text)`<br>`rgba(255, 143, 152, 0.12)` | 代码 Diff 新增/删除行、文件改动统计块 `.dstat`、偏离审计通过/偏离胶囊。 |
| **会话选字高亮** | `--hl-bg`<br>`--hl-bg-hover`<br>`--hl-border` | —（收编 `mark.dp-hl` 6 处硬编码） | `rgba(245, 184, 20, 0.30)`<br>`rgba(245, 184, 20, 0.46)`<br>`rgba(180, 105, 6, 0.52)` | `rgba(245, 180, 40, 0.22)`<br>`rgba(245, 180, 40, 0.34)`<br>`rgba(245, 180, 40, 0.60)` | 会话持久化标记 `mark.dp-hl` 与标记抽屉引用竖线 `.hl-card-quote`，文字保持 `--text-primary` 不反色。 |

---

### 3.10 状态灯规范（Status Lights）

状态灯是高信噪比的**纯图形信号令牌**（与用于阅读的正文暗绿 `--success-text` / 暗棕 `--warning-text` 严格分离，避免信号灯在浅色模式下发黑暗淡）。

#### 状态灯色彩令牌

| 信号含义 | 标准令牌 | 旧变量映射 | 浅色（Light） | 深色（Dark） | 配套光晕令牌 |
| --- | --- | --- | --- | --- | --- |
| **实时在线 / 就绪 / 成功**（任务运行中改用 `--light-unread` 三点） | `--light-running` | `--presence` `--live` `--dot-ok` | `#28c052` | `#32d45e` | — |
| **需注意 / 等待审批 / 待确认** | `--light-attention` | `--pending` `--dot-w` | `#d97706` | `#f59e0b` | `--light-attention-halo`：浅 `rgba(217,119,6,0.22)` / 深 `rgba(245,158,11,0.28)` |
| **执行失败 / 阻断异常** | `--light-failed` | —（原借用 `--negative`） | `#dc2626` | `#f87171` | — |
| **未读结果** | `--light-unread` | —（原借用 `--primary`） | `#3655f5` | `#5c78ff` | — |
| **已停止 / 离线 / 空闲** | `--light-idle` | —（原散落 `--faint`/`--l3`/`--l4`） | `#8b919e` | `#727887` | — |

#### Git 交付语义令牌（复刻 Hermesh 四态）

| 交付状态 | 令牌组 | 浅色（Light） | 深色（Dark） | 语义与呈现部位 |
| --- | --- | --- | --- | --- |
| **已推送（`pushed`）** | `--git-pushed` / `--git-pushed-bg` / `--git-pushed-border` | `#256e3f` / `rgba(47,125,74,0.08)` / `rgba(47,125,74,0.24)` | `#73a968` / `rgba(115,169,104,0.11)` / `rgba(115,169,104,0.28)` | 分支有提交且已同步推送远端；侧栏 `.gmark.pushed`、搜索行与悬停卡展示 `gitPushed` 图标 |
| **已合并（`merged`）** | `--git-merged` / `--git-merged-bg` / `--git-merged-border` | `#6e59a5` / `rgba(110,89,165,0.08)` / `rgba(110,89,165,0.24)` | `#a897d6` / `rgba(148,130,196,0.11)` / `rgba(148,130,196,0.28)` | 任务分支已合入目标主干；侧栏 `.gmark.merged`、搜索行与悬停卡展示 `merge` 图标 |
| **本地已提交待推送（`unpushed`）** | `--git-unpushed` / `--git-unpushed-bg` / `--git-unpushed-border` | `#2f6199` / `rgba(59,110,168,0.08)` / `rgba(59,110,168,0.24)` | `#779ed2` / `rgba(119,158,210,0.11)` / `rgba(119,158,210,0.28)` | 工作区干净、有本地提交尚未推送；侧栏不喧宾夺主，悬停卡展示 `gitUnpushed` 图标与提交数 |
| **工作区未提交改动（`dirty`）** | `--git-dirty` / `--git-dirty-bg` / `--git-dirty-border` | `#875417` / `rgba(158,103,34,0.08)` / `rgba(158,103,34,0.24)` | `#c49a55` / `rgba(196,154,85,0.11)` / `rgba(196,154,85,0.28)` | 工作区存在未提交改动；侧栏不喧宾夺主，悬停卡展示 `gitDirty` 图标与文件数 |

#### 全站三类状态灯形态与纪律（任务列表复刻 Hermesh 语义与样式）

| 应用部位 | 状态枚举 | 视觉形态与尺寸 | 动画规范（`prefers-reduced-motion: reduce` 时停用循环动画） | 硬性纪律 |
| --- | --- | --- | --- | --- |
| **1. 任务状态灯与交付图标**<br>（侧栏 `.task-light` / `.gmark`、折叠组 `.sec-stat`、悬浮卡 `.thc-st`、全局搜索 `.sp-dot` / `.gmark`） | **等待审批 / 待处理 / 终止中**<br>**执行失败**<br>**运行中**<br>**刚完成未读**<br>**Git 已合并**<br>**Git 已推送**<br>**已停止**<br>**已归档 / 已完成（无交付标）** | `7×7` 实心圆点 `--light-attention`（橙）<br>`7×7` 实心圆点 `--light-failed`（红）<br>3 颗 `3.2×3.2` 圆点（`gap: 2.2px`），**品牌蓝 `--accent`**<br>`7×7` 实心圆点 `--light-unread`（品牌蓝）<br>`13.5×13.5` `merge` 图标，`--git-merged`（紫，`opacity: .74` / 选中 `.88` / 归档 `.52`）<br>`13.5×13.5` `gitPushed` 图标，`--git-pushed`（绿，同上透明度）<br>`7×7` 空心圆环（`1.5px` `--light-idle` 内描边）<br>已归档无交付标时显弱化 `archive` 图标；已完成且无交付标不亮灯（**严禁亮绿点**） | 静态实心（高信噪比不抢眼）<br>无动画<br>三点依次波浪起伏（周期 `1.2s`，相位 `-0.4s/-0.2s/0s`），侧栏运行中标题同步扫光<br>淡入 `dot-in .2s`<br>无动画<br>无动画<br>无动画<br>无动画 | 侧栏单行最多展示 1 个主标，严格按 **等待确认 > 失败 > 运行中 > 未读 > Git 已合并 / 已推送 > 已停止** 优先；其他设备执行任务在次行时间前附 `13×13` `cloud` 图标；折叠分组按 **等待 > 失败 > 未读** 显点 |
| **2. 导航指示灯**<br>（一级导航与设置左栏 `.nav-light`） | **需注意（`nl-attention`）**<br>**未读（`nl-unread`）**<br>**运行中（`nl-running`）**<br>**无事项** | `7×7` 实心圆点 `--light-attention`（飞书待处理可带计数胶囊 `.nav-todo`）<br>`7×7` 实心圆点 `--light-unread`<br>3 颗 `3×3` 圆点（静态）`--light-unread`<br>**不亮灯** | 静态常亮（导航栏不闪烁，避免余光干扰） | 同一导航项最多亮 1 盏灯，优先级：**需注意 > 未读 > 运行**；必须带 `title` 与 `aria-label` 具体数量说明；**App 与 Agent 版本更新严禁亮导航灯** |
| **3. 连接与在线点**<br>（空间切换器、成员头像、新任务机器行、其他空间提示灯） | **在线 / 已连接**<br>**重连中 / 半连接**<br>**离线 / 未连接** | `7×7`（头像角标 `9×9` 带 `2px` 宿主底色描边）`--light-running`<br>`7×7` `--light-attention`<br>`7×7` `--light-idle` | 静态实心 | 统一引用 `--light-running` / `--light-idle`，修复 `.avatar i.on` 误用暗文字绿与 `.dot-off` 误用浅描边色；空间切换器右侧另有一盏**其他空间提示灯**：有任务待确认亮 `dot-w`，仅有运行中亮 `dot-u`，都没有则不亮，须写明数量 |

---

### 3.11 阴影、滚动条与扩展分类/品牌令牌

| 类别 | 标准令牌 | 旧变量映射 | 浅色（Light） | 深色（Dark） | 用途 |
| --- | --- | --- | --- | --- | --- |
| **微控件阴影** | `--shadow-xs` | `--sh-1` | `0 1px 2px rgba(16, 20, 28, 0.06)` | `0 1px 2px rgba(0, 0, 0, 0.28)` | 分段滑块、小徽标、卡片悬停微投影 |
| **输入舱浮起** | `--shadow-lift` | `--lift` | `0 0 0 1px var(--border-default), 0 2px 6px rgba(16, 20, 28, 0.05)` | `0 0 0 1px var(--border-default), 0 2px 8px rgba(0, 0, 0, 0.26)` | 派活与会话底部输入舱（`.nt-card.glass` / `.cmp.glass`） |
| **浮层阴影** | `--shadow-popover` | `--shadow` | `0 0 0 1px var(--border-default), 0 4px 12px rgba(16, 20, 28, 0.08), 0 16px 40px rgba(16, 20, 28, 0.14)` | `0 0 0 1px var(--border-default), 0 4px 12px rgba(0, 0, 0, 0.32), 0 18px 44px rgba(0, 0, 0, 0.52)` | 菜单、任务悬浮卡、知识库选择器、Toast |
| **模态窗阴影** | `--shadow-dialog` | `--sheet` | `0 0 0 1px var(--border-default), 0 24px 72px rgba(16, 20, 28, 0.22)` | `0 0 0 1px var(--border-default), 0 24px 72px rgba(0, 0, 0, 0.64)` | 居中模态弹窗（`.dialog`）、全局搜索面板（`.sp`） |
| **抽屉侧投影** | `--shadow-drawer` | —（收编 2 处硬编码） | `-12px 0 34px rgba(16, 20, 28, 0.10)` | `-12px 0 36px rgba(0, 0, 0, 0.42)` | 提交详情侧抽屉 `.cp`、窄屏知识库问答抽屉 `.kbqa` |
| **滚动条滑块** | `--scrollbar-thumb`<br>`--scrollbar-thumb-hover` | `--thumb` | `rgba(24, 26, 32, 0.20)`<br>`rgba(24, 26, 32, 0.36)` | `rgba(234, 236, 242, 0.20)`<br>`rgba(234, 236, 242, 0.36)` | 容器悬停时显现，平时透明不抢视线 |
| **分类与语法色** | `--cat-violet`<br>`--cat-aqua`<br>`--cat-rose`<br>`--cat-apricot` | `--violet`<br>`--aqua`<br>`--rose`<br>`--apricot` | `#663ea0`<br>`#066068`<br>`#913166`<br>`#8f3d1c` | `#c9acff`<br>`#6cd5d8`<br>`#f2a3cf`<br>`#ffaa8b` | 全部通过全底色 **≥ 4.5:1** 校验；映射 `--series-1..8`（分支图/项目圆点/用量堆叠图）与 `--syntax-*`（代码高亮） |
| **飞书来源徽标** | `--feishu-badge-bg`<br>`--feishu-badge-text` | —（收编 L2182 硬编码） | `rgba(51, 112, 255, 0.11)`<br>`#1749c9` | `rgba(78, 131, 255, 0.18)`<br>`#9abaff` | `.source-badge-feishu` 专用，文字对比度 **≥ 5.8:1** |
| **成员头像色盘** | `--avatar-bg-sl`<br>`--avatar-fg-sl` | `--av-bg`<br>`--av-fg` | `26% 89%`<br>`28% 30%` | `18% 28%`<br>`36% 84%` | `.avatar` 基于姓名哈希 `--h` 的 `hsl(var(--h) ...)` 底与字 |
| **开关圆钮实色** | `--knob-bg` | —（收编裸 `white`/`#fff`） | `#ffffff` | `#ffffff` | `.switch::after` 与 `.meta-toggle::before` 滑块圆钮 |

---

### 3.12 `apps/desktop/src/palette.css` 标准落地参考实现

> [!IMPORTANT]
> 为保证 `tests/palette_contrast.test.ts` 可直接解析全部实色并平滑完成分批迁移，`palette.css` 顶层先完整声明 v2 标准语义令牌（所有实色统一采用 6 位小写十六进制 `#rrggbb`），紧随其后保留一节**过渡期旧变量别名桥**，待 `styles.css` 全量替换完毕后即可删除旧别名桥。

```css
/* DevPulse v2 双主题唯一色彩令牌源。所有实色采用 #rrggbb 供 tests/palette_contrast.test.ts 逐项校验 WCAG AA (>= 4.5:1)。 */
:root {
  color-scheme: light;

  /* 1. 背景层级 */
  --bg-rail: #f3f4f7;
  --bg-canvas: #ffffff;
  --bg-surface: #f6f7fa;
  --bg-raised: #ffffff;
  --bg-tile: #ffffff;
  --bg-control: #e9ebf0;
  --bg-seg-thumb: #ffffff;
  --bg-popover: #fcfcfd;
  --bg-dialog: #ffffff;
  --bg-editor: #f5f6f9;
  --bg-bubble: #f4f5f8;
  --bg-code: #eceef3;
  --bg-toolbar: rgba(255, 255, 255, 0.86);
  --bg-scrim: rgba(18, 21, 28, 0.24);
  --glow-a: #d8eef2;
  --glow-b: #e7dfff;

  /* 2. 文字层级 */
  --text-primary: #181a20;
  --text-secondary: #484c56;
  --text-tertiary: #565b66;
  --text-disabled: #989ea9;
  --text-on-solid: #ffffff;
  --decorative-faint: #989ea9;

  /* 3. 边框层级（全站统一 1px） */
  --border-subtle: #eceef2;
  --border-rail: #e3e5ec;
  --border-default: #dfe2e9;
  --border-strong: #cfd3dd;
  --border-selected: #c1c7d4;

  /* 4. 强调色 */
  --accent: #3655f5;
  --accent-hover: #2946e0;
  --accent-active: #1f3ac7;
  --accent-text: #2541d4;
  --accent-subtle: rgba(54, 85, 245, 0.10);
  --accent-subtle-hover: rgba(54, 85, 245, 0.15);
  --accent-subtle-active: rgba(54, 85, 245, 0.20);
  --accent-border: rgba(54, 85, 245, 0.30);
  --accent-border-strong: #3655f5;

  /* 5. 悬停、按下与浏览选中阶梯 */
  --bg-rail-hover: #e9ebf0;
  --bg-rail-selected: #dfe2ea;
  --bg-rail-selected-hover: #d7dbe5;
  --bg-rail-pressed: #d3d7e2;
  --fill-hover: rgba(24, 26, 32, 0.05);
  --fill-subtle: rgba(24, 26, 32, 0.075);
  --fill-selected: rgba(24, 26, 32, 0.08);
  --fill-pressed: rgba(24, 26, 32, 0.10);
  --fill-selected-hover: rgba(24, 26, 32, 0.11);
  --bg-btn: #ffffff;
  --bg-btn-hover: #f2f4f8;
  --bg-btn-active: #e7eaf0;
  --bg-card-hover: #eef0f5;
  --bg-card-active: #e6e9f0;

  /* 6. 禁用与焦点环 */
  --bg-disabled: #f1f2f6;
  --border-disabled: #e4e6ec;
  --opacity-disabled: 0.45;
  --opacity-muted-row: 0.65;
  --focus-ring-color: rgba(54, 85, 245, 0.72);
  --focus-ring-halo: rgba(54, 85, 245, 0.16);

  /* 7. 成功 / 警告 / 危险 / 信息 / Diff / 选字高亮 */
  --success: #127d48;
  --success-hover: #0e6b3d;
  --success-active: #0a5933;
  --success-text: #0c6137;
  --success-subtle: rgba(12, 97, 55, 0.11);
  --success-border: rgba(12, 97, 55, 0.28);

  --warning: #994c05;
  --warning-hover: #854104;
  --warning-active: #703603;
  --warning-text: #783f04;
  --warning-subtle: rgba(184, 92, 7, 0.12);
  --warning-border: rgba(184, 92, 7, 0.32);

  --danger: #cf2736;
  --danger-hover: #b51e2c;
  --danger-active: #9c1723;
  --danger-text: #a81c29;
  --danger-subtle: rgba(207, 39, 54, 0.10);
  --danger-border: rgba(207, 39, 54, 0.30);

  --info-text: #2541d4;
  --info-subtle: rgba(54, 85, 245, 0.09);
  --info-border: rgba(54, 85, 245, 0.26);

  --diff-add-text: var(--success-text);
  --diff-add-bg: rgba(12, 97, 55, 0.10);
  --diff-del-text: var(--danger-text);
  --diff-del-bg: rgba(207, 39, 54, 0.09);

  --hl-bg: rgba(245, 184, 20, 0.30);
  --hl-bg-hover: rgba(245, 184, 20, 0.46);
  --hl-border: rgba(180, 105, 6, 0.52);

  /* 8. 状态灯 */
  --light-running: #28c052;
  --light-attention: #d97706;
  --light-attention-halo: rgba(217, 119, 6, 0.22);
  --light-failed: #dc2626;
  --light-unread: #3655f5;
  --light-idle: #8b919e;

  /* 9. 阴影、滚动条与分类/品牌扩展 */
  --shadow-xs: 0 1px 2px rgba(16, 20, 28, 0.06);
  --shadow-lift: 0 0 0 1px var(--border-default), 0 2px 6px rgba(16, 20, 28, 0.05);
  --shadow-popover: 0 0 0 1px var(--border-default), 0 4px 12px rgba(16, 20, 28, 0.08), 0 16px 40px rgba(16, 20, 28, 0.14);
  --shadow-dialog: 0 0 0 1px var(--border-default), 0 24px 72px rgba(16, 20, 28, 0.22);
  --shadow-drawer: -12px 0 34px rgba(16, 20, 28, 0.10);
  --scrollbar-thumb: rgba(24, 26, 32, 0.20);
  --scrollbar-thumb-hover: rgba(24, 26, 32, 0.36);

  --cat-violet: #663ea0;
  --cat-aqua: #066068;
  --cat-rose: #913166;
  --cat-apricot: #8f3d1c;
  --feishu-badge-bg: rgba(51, 112, 255, 0.11);
  --feishu-badge-text: #1749c9;
  --avatar-bg-sl: 26% 89%;
  --avatar-fg-sl: 28% 30%;
  --knob-bg: #ffffff;
}

:root[data-theme="dark"] {
  color-scheme: dark;

  /* 1. 背景层级 */
  --bg-editor: #141519;
  --bg-control: #15161a;
  --bg-rail: #17181c;
  --bg-canvas: #1b1c21;
  --bg-bubble: #22242b;
  --bg-surface: #23252c;
  --bg-dialog: #23252c;
  --bg-popover: #262931;
  --bg-code: #282a32;
  --bg-raised: #282b33;
  --bg-tile: #2b2e37;
  --bg-seg-thumb: #2d3039;
  --bg-toolbar: rgba(27, 28, 33, 0.84);
  --bg-scrim: rgba(0, 0, 0, 0.52);
  --glow-a: #1c2f34;
  --glow-b: #2a2540;

  /* 2. 文字层级 */
  --text-primary: #eaecf2;
  --text-secondary: #b9bdc9;
  --text-tertiary: #a9aebc;
  --text-disabled: #686d7b;
  --text-on-solid: #ffffff;
  --decorative-faint: #686d7b;

  /* 3. 边框层级 */
  --border-subtle: #2b2e36;
  --border-rail: #292c34;
  --border-default: #343843;
  --border-strong: #454a58;
  --border-selected: #4d5365;

  /* 4. 强调色 */
  --accent: #3b59f8;
  --accent-hover: #4764ff;
  --accent-active: #2e4be6;
  --accent-text: #a3b4ff;
  --accent-subtle: rgba(92, 120, 255, 0.15);
  --accent-subtle-hover: rgba(92, 120, 255, 0.21);
  --accent-subtle-active: rgba(92, 120, 255, 0.26);
  --accent-border: rgba(118, 142, 255, 0.38);
  --accent-border-strong: #5c78ff;

  /* 5. 悬停、按下与浏览选中阶梯 */
  --bg-rail-hover: #22242b;
  --bg-rail-selected: #2c2f39;
  --bg-rail-selected-hover: #323642;
  --bg-rail-pressed: #272a33;
  --fill-hover: rgba(234, 236, 242, 0.055);
  --fill-subtle: rgba(234, 236, 242, 0.08);
  --fill-selected: rgba(234, 236, 242, 0.09);
  --fill-pressed: rgba(234, 236, 242, 0.11);
  --fill-selected-hover: rgba(234, 236, 242, 0.125);
  --bg-btn: #282b33;
  --bg-btn-hover: #30343e;
  --bg-btn-active: #24272f;
  --bg-card-hover: #292c35;
  --bg-card-active: #24272f;

  /* 6. 禁用与焦点环 */
  --bg-disabled: #202229;
  --border-disabled: #2c2f38;
  --focus-ring-color: rgba(118, 142, 255, 0.78);
  --focus-ring-halo: rgba(92, 120, 255, 0.24);

  /* 7. 成功 / 警告 / 危险 / 信息 / Diff / 选字高亮 */
  --success: #117a46;
  --success-hover: #13834c;
  --success-active: #0e693c;
  --success-text: #4ad890;
  --success-subtle: rgba(74, 216, 144, 0.14);
  --success-border: rgba(74, 216, 144, 0.32);

  --warning: #9c4e07;
  --warning-hover: #ab5608;
  --warning-active: #874305;
  --warning-text: #f5b55c;
  --warning-subtle: rgba(245, 181, 92, 0.15);
  --warning-border: rgba(245, 181, 92, 0.35);

  --danger: #c72837;
  --danger-hover: #d42f3e;
  --danger-active: #ad202d;
  --danger-text: #ff8f98;
  --danger-subtle: rgba(255, 143, 152, 0.14);
  --danger-border: rgba(255, 143, 152, 0.35);

  --info-text: #9eb2ff;
  --info-subtle: rgba(92, 120, 255, 0.14);
  --info-border: rgba(118, 142, 255, 0.34);

  --diff-add-bg: rgba(74, 216, 144, 0.12);
  --diff-del-bg: rgba(255, 143, 152, 0.12);

  --hl-bg: rgba(245, 180, 40, 0.22);
  --hl-bg-hover: rgba(245, 180, 40, 0.34);
  --hl-border: rgba(245, 180, 40, 0.60);

  /* 8. 状态灯 */
  --light-running: #32d45e;
  --light-attention: #f59e0b;
  --light-attention-halo: rgba(245, 158, 11, 0.28);
  --light-failed: #f87171;
  --light-unread: #5c78ff;
  --light-idle: #727887;

  /* 9. 阴影、滚动条与分类/品牌扩展 */
  --shadow-xs: 0 1px 2px rgba(0, 0, 0, 0.28);
  --shadow-lift: 0 0 0 1px var(--border-default), 0 2px 8px rgba(0, 0, 0, 0.26);
  --shadow-popover: 0 0 0 1px var(--border-default), 0 4px 12px rgba(0, 0, 0, 0.32), 0 18px 44px rgba(0, 0, 0, 0.52);
  --shadow-dialog: 0 0 0 1px var(--border-default), 0 24px 72px rgba(0, 0, 0, 0.64);
  --shadow-drawer: -12px 0 36px rgba(0, 0, 0, 0.42);
  --scrollbar-thumb: rgba(234, 236, 242, 0.20);
  --scrollbar-thumb-hover: rgba(234, 236, 242, 0.36);

  --cat-violet: #c9acff;
  --cat-aqua: #6cd5d8;
  --cat-rose: #f2a3cf;
  --cat-apricot: #ffaa8b;
  --feishu-badge-bg: rgba(78, 131, 255, 0.18);
  --feishu-badge-text: #9abaff;
  --avatar-bg-sl: 18% 28%;
  --avatar-fg-sl: 36% 84%;
  --knob-bg: #ffffff;
}

/* 衍生焦点环、语法高亮与 8 色图表序列（双主题自动联动） */
:root {
  --focus-ring-input: 0 0 0 1px var(--accent) inset, 0 0 0 3px var(--focus-ring-halo);
  --focus-ring-danger: 0 0 0 1px var(--danger) inset, 0 0 0 3px var(--danger-subtle);

  --syntax-keyword: var(--cat-violet);
  --syntax-string: var(--success-text);
  --syntax-call: var(--accent-text);
  --syntax-number: var(--cat-apricot);
  --syntax-comment: var(--text-tertiary);

  --series-1: var(--accent-text);
  --series-2: var(--success-text);
  --series-3: var(--warning-text);
  --series-4: var(--cat-violet);
  --series-5: var(--cat-rose);
  --series-6: var(--cat-aqua);
  --series-7: var(--cat-apricot);
  --series-8: var(--text-tertiary);
}
```

---

## 4. 几何尺寸、排版与动效基线

颜色令牌升级的同时，全站空间尺度与排版节奏保持统一基线：

- **间距阶梯**：`2 / 4 / 6 / 8 / 12 / 16 / 20 / 24 / 32 / 40 / 48 px`，`1px` 只用于微调。紧凑内嵌块 `8px 12px`，标准卡片 `12px 16px`。
- **圆角阶梯**：`--r-bar: 2px`（进度条、色块）、`--r-xs: 4px`（标签、勾选框）、`--r-sm: 6px`（内嵌行、分段滑块）、`--r-md: 8px`（按钮、输入框、菜单项、列表行）、`--r-lg: 12px`（卡片、菜单）、`--r-xl: 16px`（模态框、全局搜索）、`--r-2xl: 20px`（派活输入舱）、`--r-pill: 999px`（筛选胶囊、状态标签、开关）。常规按钮不用胶囊形。
- **控件高度**：`24px`（紧凑）、`28px`（默认）、`32px`（表单）；发送圆钮 `30px`。
- **字号**（只引用令牌，全部为整数，禁止 `em` 连乘）：

  | 令牌 | 值 | 用途 |
  | --- | --- | --- |
  | `--fs-micro` | 11px（Windows 12px） | 角标、计数 |
  | `--fs-caption` / `--fs-code` | 12px | 时间、副信息、分组名 / 等宽辅助 |
  | `--fs-body` | 13px | 控件、菜单、说明 |
  | `--fs-reading` | 14px | 会话正文、任务标题、导航 |
  | `--fs-heading` | 16px | 弹窗与区块标题 |
  | `--fs-title` | 20px | 页面标题 |
  | `--fs-hero` | 24px | 新任务页大标题 |
  | `--fs-display` | 28px | 概览关键数字 |

- **字重**：`--fw-regular`（400）、`--fw-medium`（按钮、选中态；macOS 500，Windows 400）、`--fw-title`（列表里的对象名；macOS 500，Windows 600）、`--fw-strong`（标题，600）。微软雅黑只有常规与粗体，500 会落回常规，因此状态不能只靠 500 字重区分。
- **新任务页**：内容列最宽 760px，字号与控件不随窗口缩放，大窗口留白。
- **图标与线宽**：常规功能图标 `16×16`（顶栏紧凑按钮内 `14×14`），描边线宽 `1.5px`；分隔线与容器描边统一 `1px`。
- **关键部位尺寸**：
  - 侧栏：默认宽 `288px`（可拖拽调整），内边距 `8px`；一级导航行高 `30px`、间隔 `1px`；分组标题高 `24px`；任务行高 `47px`（紧凑单行模式 `30px`）；底部空间切换器高 `36px`。
  - 顶栏（`.ctool`）：高 `44px`，内部按钮/下拉统一高 `28px`；页面标题与视图切换放在顶栏内；Windows 用不透明底、弹窗遮罩不做模糊；macOS 隐藏侧栏时左侧预留 `78px` 红绿灯安全区。
  - 任务悬浮卡（`.thc`）：宽 `336px`，悬停 `350ms` 出现，移出 `180ms` 收起，指针可移入卡片操作。「进展」与「代码交付」分为两块，互不覆盖；已结束且代码已提交时只留交付块。卡内按钮 `20×20px`，只作鼠标快捷方式，不进入 Tab 顺序。
  - 概览链路图（`.route`）：底板四边内边距 `20px`；节点高 `44px`、间隔 `8px`；标志 `56×56px`；画布高取 `104px` 与最高一列中的较大值。空闲连线为 `1px --border-strong` 虚线，运行中为 `2px --light-unread` 实线加移动圆点，待确认为 `1.5px --light-attention` 实线加静止圆点；减少动态效果时圆点全部静止。当前空间用 `--text-tertiary` 中性描边，不用蓝色。内容宽低于 `560px` 改为上下排列并隐藏连线。
  - 派活输入舱：会话列默认宽 `728px`，发送/停止圆钮 `30×30px`。
  - 全局 Toast 通知（`.toasts` / `.toast`）：全平台统一锚定于顶栏下方右上角（`top: calc(var(--bar-h) + 12px); right: 16px`），宽 `min(320px, calc(100vw - 32px))`，不压顶栏按钮、底部输入舱或设置页卡片；顶部存在 `.content > .banner` 时自动下移（`calc(var(--bar-h) + 60px)`，macOS 非全屏侧栏收起态 `calc(var(--bar-h) + 96px)`）；多条通知 `column-reverse` 最新居上、顶部下滑 `8px` 入场，容器 `pointer-events: none` 透传空白区点击，`aria-live="polite"`。
  - 浮层菜单项高 `≥ 30px`；开关 `34×20px`（紧凑芯片内 `27×16px`）；复选框 `15×15px`；单选框 `16×16px`；分段项高 `24px`（外槽高 `28px`）。
- **精简布局**（`src/compact.css`，`html[data-os]` 下全平台生效）：侧栏分组、设置并入侧栏、需求状态进标题栏、任务进度默认一行；这里不写毛玻璃与半透明底，细线用 `--hair`（Windows `1px`，macOS `0.5px`）。
- **动效**：只用于悬停按压、分段选中底滑动（`src/segMotion.ts`）、弹窗进出与改动条淡入一次；开启「减弱动态效果」时全部直接切换。遮罩不做模糊。
- **macOS 专属外观**（`src/macos.css` 与 `src/macos.ts`，只在 `html[data-os="mac"]` 下生效）：
  - 侧栏底色来自系统材质（`NSVisualEffectView` 的 sidebar，随窗口激活状态变化），`--bg-rail*` 改为半透明叠色；深色再压一层 `rgba(20, 20, 22, 0.6)`，保证壁纸较亮时三级文字仍 ≥ 4.5:1（选中行的次要文字提一档）。透明窗口只能写在 `tauri.macos.conf.json`，写进共享配置会让 Windows 窗口变透明。
  - 菜单、悬浮卡、搜索面板、通知面板与标题栏（`.ctool`）一律实底，不用背景模糊：WKWebView 合成动画时会丢掉模糊，底层文字直接透上来。描边为 `0.5px`（仅此处允许亚像素，Retina 下对应 1 物理像素）。毛玻璃只留给侧栏；新任务页标题栏保持透明。
  - 文字清晰度：浅色用系统默认平滑（`-webkit-font-smoothing: auto`），深色用 `antialiased` 并把四档字重提到 450 / 550 / 550 / 650；`--fs-micro` 为 12px。实测合成层、毛玻璃、遮罩与位移都不影响字形边缘，「发虚」来自笔画偏细和灰字偏淡，因此调平滑方式、字重与对比度，不要靠加 `transform` 或缩放。界面不做整页等比缩放。
  - 色阶为中性灰，不带蓝调；文字分主、次、弱三档，弱档在画布、侧栏与浮层上都不低于 4.5:1（`tests/macos_native.test.ts` 校验）。描边用半透明叠色，不写死灰值。
  - 内容卡统一用 `--bg-group`（浅色为白，深色略高于画布）加 `0.5px` 描边，灰底只留给输入框、选中项和代码块。卡片规则用 `:where()` 压低优先级，不覆盖选中与警告状态。筛选项只用填充表示选中，不描边。
  - 表格边框用等效实色：WebKit 会把合并边框里的半透明线画两遍。
  - 每屏只有一个实心蓝按钮；警示色只给需要处理的事项，其余状态用中性色。
  - 侧栏每个入口都是图标加文字，不做纯图标入口。「新任务」「概览」之下是可收起的「工作区」分组（`.side-group`），收起后仍显示当前页面和有待处理的飞书入口。图标、分组标题与任务标题共用距侧栏 `18px` 的左边线；任务行高 `47px`。没有任务时只留一句引导，不显示空分组、筛选与排序。设置导航经 `src/sideSlot.ts` 挂进侧栏；侧栏收起时回到设置页内。
  - 需求状态放标题栏；任务进度与会话汇总默认一行。同一状态在一屏内只说一次，等待审批时不再显示运行状态行。
  - 滚动条交给系统（自动隐藏、不占位），自定义样式用 `:where(html:not([data-os="mac"]))` 排除 macOS。
  - 红绿灯与侧栏按钮同一水平线，旁边不再显示应用名；全屏时取消 `78px` 让位。
  - 右键：输入框、已选文字与可选正文保留系统菜单，其他区域不弹浏览器菜单；文案用「菜单栏」不用「托盘」。
  - 巡检：`pnpm test:visual --engine webkit --dpr 2` 在真实 WKWebView 中截图。该方式不渲染系统材质，侧栏需打开应用核对。
- **动效时长与无障碍**：
  - `--ease: cubic-bezier(0.2, 0, 0, 1)`；`--t-fast: 120ms`（悬停/焦点过渡，按下 `:active` 用 `--t-press: 80ms`）；`--t-mid: 180ms`（菜单/分段弹出）；`--t-slow: 240ms`（模态窗/侧抽屉）。除循环动画外不写死时长，过渡一律带 `var(--ease)`。
  - 系统开启 `prefers-reduced-motion: reduce` 时停用所有循环动画与位移过渡；开启 `prefers-reduced-transparency: reduce` 时 `.glass` 与 `.ctool` 回退为不透明 `--bg-surface` / `--bg-canvas`。

---

## 5. 组件状态矩阵（Component State Matrix）

所有组件在浅色与深色模式下**引用同一套语义令牌**，严禁为单个组件在深色下另写一套孤立硬编码：

| 序号 | 组件类别（代表选择器） | 默认（Default） | 悬停（Hover） | 按下（Pressed `:active`） | 选中 / 开启（Selected / On） | 选中悬停（Selected + Hover） | 键盘焦点（`:focus-visible`） | 禁用（Disabled） |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **C01** | **实底主按钮**<br>`.btn.primary` | 底 `--accent`<br>字 `--text-on-solid` (`500`)<br>无描边 | 底 `--accent-hover`<br>字 `--text-on-solid` | 底 `--accent-active`<br>字 `--text-on-solid` | —（忙碌 `.busy`：底 `--accent-subtle`、字 `--accent-text`、边 `--accent-border`） | — | `2px` `--focus-ring-color` 外环，`offset: 2px` | 底 `--bg-disabled`、字 `--text-disabled`、边 `1px --border-disabled`、`not-allowed` |
| **C02** | **次级常规按钮**<br>`.btn` | 底 `--bg-btn`<br>字 `--text-primary`<br>环 `1px --border-default` | 底 `--bg-btn-hover`<br>环 `1px --border-strong` | 底 `--bg-btn-active`<br>环 `1px --border-strong` | `.btn.on`：底 `--fill-selected`、环 `1px --border-selected`、字重 `500` | 底 `--fill-selected-hover` | `2px` `--focus-ring-color` 外环，`offset: 2px` | 底 `--bg-disabled`、字 `--text-disabled`、环 `1px --border-disabled` |
| **C03** | **幽灵 / 图标按钮**<br>`.btn.ghost` `.btn.icon` | 底 `transparent`<br>字/图标 `--text-secondary` | 底 `--fill-subtle`<br>字/图标 `--text-primary` | 底 `--fill-pressed`<br>字/图标 `--text-primary` | `.on` / `[aria-expanded=true]`：底 `--fill-selected`、字/图标 `--text-primary` | 底 `--fill-selected-hover` | `2px` `--focus-ring-color` 外环，`offset: 1px` | 底 `transparent`、字/图标 `--text-disabled` |
| **C04** | **危险按钮**<br>① `.btn.danger`（次级警示）<br>② `.btn.primary.danger`（实底破坏） | ① 底 `--bg-btn`、字 `--danger-text`、环 `1px --danger-border`<br>② 底 `--danger`、字 `--text-on-solid` | ① 底 `--danger-subtle`、环 `1px --danger-border`<br>② 底 `--danger-hover` | ① 底 `color-mix` 省略 → 直接 `--danger-subtle` + `--danger-text`<br>② 底 `--danger-active` | — | — | `2px` `--danger-text` 或 `--focus-ring-color` 外环，`offset: 2px` | 底 `--bg-disabled`、字 `--text-disabled`、环 `1px --border-disabled` |
| **C05** | **文字链接按钮**<br>`.link` `.md a` | 底 `transparent`<br>字 `--accent-text`（危险 `.link.danger` 用 `--danger-text`） | `.link` 底 `--fill-hover`；`.md a` 下划线 | 底 `--fill-pressed` | — | — | `2px` `--focus-ring-color` 外环，`offset: 1px` | 字 `--text-disabled`、无下划线 |
| **C06** | **文本输入框 / 搜索框**<br>`.input` `.side-filter` `.gb-q` `.kb-edit` `.kbqa-box` | `.input`：底 `--bg-raised`、字 `--text-primary`、占位 `--text-tertiary`、内边 `1px --border-strong`；内嵌搜索框：底 `--fill-subtle`、边 `1px transparent` | 内边升至 `1px --border-selected` | — | 错误态 `.is-error`：内边 `1px --danger` | — | `box-shadow: var(--focus-ring-input)`（错误态 `var(--focus-ring-danger)`） | 底 `--bg-disabled`、字 `--text-disabled`、内边 `1px --border-disabled` |
| **C07** | **派活大输入舱与发送圆钮**<br>`.nt-card.glass` `.cmp.glass` `.btn.send` | 舱底 `--bg-raised`、投影 `--shadow-lift`；发送钮底 `--accent`、图标 `--text-on-solid`；停止钮 `.halt` 底 `--bg-canvas`、内边 `1.5px --border-strong` | 发送钮底 `--accent-hover`；停止钮底 `--fill-subtle` | 发送钮底 `--accent-active`；停止钮底 `--fill-pressed` | 拖拽文件悬停 `.over`：`2px --accent` 外框 + `--accent-subtle` | — | 输入舱 `:focus-within`：`1px --accent-border-strong` + `3px --focus-ring-halo` | 发送钮无输入 `:disabled`：底 `transparent`、图标 `--text-disabled` |
| **C08** | **下拉选择器**<br>① 紧凑 `.select`<br>② 表单块 `.select.block` | ① 底 `transparent`（顶栏内 `--fill-hover`）、字 `--text-primary`、箭头 `--text-tertiary`<br>② 底 `--bg-raised`、内边 `1px --border-strong` | ① 底 `--fill-subtle`<br>② 内边 `1px --border-selected` | ① 底 `--fill-pressed`<br>② 底 `--bg-btn-active` | 展开 `.open`：① 底 `--fill-selected`；② `var(--focus-ring-input)` | — | `2px` `--focus-ring-color`（块级用 `--focus-ring-input`） | 字 `--text-disabled`，块级底 `--bg-disabled`、边 `--border-disabled` |
| **C09** | **浮层菜单项**<br>`.menu button` | 底 `transparent`、字 `--text-primary`、图标 `--text-secondary`、快捷键 `--text-tertiary`（危险项字与图标 `--danger-text`） | 底 `--fill-hover`（危险项底 `--danger-subtle`） | 底 `--fill-pressed` | 单选 `[aria-checked=true]` / `[aria-selected=true]`：底 `--fill-selected`、字重 `500`、右侧对勾 `.tick` 色 `--accent-text` | 底 `--fill-selected-hover` | 底 `--fill-hover` + `inset 0 0 0 1.5px var(--focus-ring-color)` | 字/图标 `--text-disabled`，底 `transparent` |
| **C10** | **开关 / 复选框 / 单选框**<br>`.switch` `checkbox` `.pick input` | 开关槽 `--border-strong`、圆钮 `--knob-bg`；复选/单选底 `--bg-raised`、内边 `1px --border-strong` | 未选中边升至 `--text-tertiary`；开关槽微深 | 轻微按压过渡 | **S3c**：底 `--accent`，圆钮/对勾/圆心 `--text-on-solid`，无灰边 | 底 `--accent-hover` | `2px` `--focus-ring-color` 外环，`offset: 2px` | `opacity: var(--opacity-disabled)`，`not-allowed` |
| **C11** | **分段控件**<br>`.seg button` `.commit-mode-tab` | 外槽底 `--bg-control`；未选中项底 `transparent`、字 `--text-secondary` | 未选中项底 `--fill-hover`、字 `--text-primary` | 未选中项底 `--fill-pressed` | **S2**：底 `--bg-seg-thumb`、字 `--text-primary` (`500`)、`box-shadow: 0 0 0 1px var(--border-selected), var(--shadow-xs)` | 保持 `--bg-seg-thumb` | `2px` `--focus-ring-color` 内/外环 | `opacity: var(--opacity-disabled)` |
| **C12** | **下划线筛选页签**<br>`.ftabs-l button` | 底 `transparent`、字 `--text-secondary` (`500`)、计数 `--text-tertiary` | 字 `--text-primary` | 底 `--fill-hover` | **S2**：字 `--text-primary` (`600`)、底部 `inset 0 -2px 0 var(--accent-border-strong)` | 底 `--fill-hover` + 保留底线 | `outline: 2px solid var(--focus-ring-color); outline-offset: -2px`（废除旧版仅灰底无轮廓） | 字 `--text-disabled` |
| **C13** | **侧栏一级导航与空间切换**<br>`.side .nav` `.space-sw` | 底 `transparent`、字与图标 `--text-primary` | 底 `--bg-rail-hover`（显现快捷键 `--text-tertiary`） | 底 `--bg-rail-pressed` | **S1a**：底 `--bg-rail-selected`、**无描边**、字重 `600` | 底 `--bg-rail-selected-hover`（无描边） | `outline: 2px solid var(--focus-ring-color); outline-offset: -2px` | 字/图标 `--text-disabled` |
| **C14** | **侧栏任务行**<br>`.side .row` | 底 `transparent`；常规标题 `--text-primary`、运行中标题 `--text-secondary` 扫光、已完成标题 `--text-tertiary`；副信息/时间 `--text-tertiary` | 底 `--bg-rail-hover`（右侧显操作图标，隐藏非运行态指示灯） | 底 `--bg-rail-pressed` | **S1a**：底 `--bg-rail-selected`、**无描边**、标题 `--text-primary` (`500`)、副信息升至 `--text-secondary` | 底 `--bg-rail-selected-hover`（无描边） | `outline: 2px solid var(--focus-ring-color); outline-offset: -2px` | — |
| **C15** | **主区与分栏浏览列表行**<br>`.nav.sel` `.set-nav .nav` `.kb-row` `.gb-all` `.git-row` `.br` `.sp-file` `.commit-file-row` `.store-files button` `.sp-row` `.job-row` `.store-row` | 底 `transparent`、主字 `--text-primary`、副字 `--text-secondary`、图标 `--text-secondary` | 底 `--fill-hover`、图标升至 `--text-primary` | 底 `--fill-pressed` | **S1b**：底 `--fill-selected`、**无描边**、主字 `--text-primary` (`500/600`)、图标 `--text-primary` | 底 `--fill-selected-hover`（无描边） | `outline: 2px solid var(--focus-ring-color); outline-offset: -2px` | `.kbh-row:disabled` 等：字 `--text-disabled`，无悬停底 |
| **C16** | **筛选与预设激活胶囊（Filter & Preset Chips）**<br>`.kb-chips button` `.feishu-subtab` `.team-chip` `.preset-chip` `button.chip` `.hist-chip` `.hist-tag-pill` `.us-pop` `.drift-hist-tab` `.kbqa-att-btn` | 底 `--fill-hover`（或 `--fill-subtle`）、字 `--text-secondary`、无边（或 `1px --border-subtle`） | 底 `--fill-subtle`、字 `--text-primary` | 底 `--fill-pressed` | **S3a**：底 `--accent-subtle`、内边 `1px --accent-border`、字与图标 `--accent-text` (`500`) | 底 `--accent-subtle-hover`、内边 `1px --accent-border` | `2px` `--focus-ring-color` 外环，`offset: 1px` | `opacity: var(--opacity-disabled)` |
| **C17** | **可选定方案 / 配置卡片**<br>`.team-mode` `.feishu-bind-card` `.sync-ver` `.req-draft-item` `.kb-cats button` `.hl-card` `.mig-step-btn` `.route-node` | 底 `--bg-surface`（嵌于卡片内用 `--bg-raised`）、边 `1px --border-subtle`（或 `--border-default`）、标题 `--text-primary` | 底 `--bg-card-hover`、边 `1px --border-strong` | 底 `--bg-card-active` | **S3b**：底 `--accent-subtle`、边 `1px --accent-border-strong`、标题 `--text-primary` (`600`)、前导图标/步骤号 `--accent-text` | 底 `--accent-subtle-hover`、边 `1px --accent-border-strong` | `2px` `--focus-ring-color` 外环，`offset: 2px` | `opacity: var(--opacity-disabled)` |
| **C18** | **可点击内容展示卡**<br>`.capsule-card` `.capsule` `.nt-recent-item` `.drift-cand-item` | 底 `--bg-surface`（新任务页浮起卡用 `--bg-raised`）、边 `1px --border-subtle` | 底 `--bg-card-hover`、边 `1px --border-strong`、投影 `--shadow-xs` | 底 `--bg-card-active` | —（点击进入详情页/弹窗） | — | `2px` `--focus-ring-color` 外环，`offset: 2px` | — |
| **C19** | **语义徽标与胶囊标签**<br>`.pill` `.kb-badge` `.cap-st` `.team-st-*` `.source-badge` | 中性：底 `--fill-subtle`、字 `--text-secondary`；<br>强调/池中：底 `--accent-subtle`、字 `--accent-text`；<br>成功：底 `--success-subtle`、字 `--success-text`；<br>警告：底 `--warning-subtle`、字 `--warning-text`；<br>危险：底 `--danger-subtle`、字 `--danger-text`；<br>飞书：底 `--feishu-badge-bg`、字 `--feishu-badge-text` | 可点徽标 `.pill.clickable:hover`：叠加对应 `*-border` `1px` 描边（废除 `brightness(.95)`） | 可点徽标 `:active`：底切至对应柔底加深档 | — | — | 可点徽标：`2px` `--focus-ring-color` | — |
| **C20** | **提示横幅 / 审批卡 / Toast**<br>`.banner` `.approval` `.toast` | `info`：底 `--bg-surface`、边 `1px --border-default`、图标 `--text-secondary`；<br>`update`：底 `--info-subtle`、边 `1px --info-border`、图标 `--info-text`；<br>`ok`：底 `--success-subtle`、边 `1px --success-border`、字/图标 `--success-text`；<br>`warn` / `.approval.active`：底 `--warning-subtle`、边 `1px --warning-border`、图标 `--warning-text`、正文 `--text-primary`；<br>`danger`：底 `--danger-subtle`、边 `1px --danger-border`、图标 `--danger-text`、正文 `--text-primary`；<br>`.toast`：底 `--bg-popover`、投影 `--shadow-popover`、左图标按 `info/success/warn/error` 着语义文字色 | — | — | — | — | 内部操作按钮遵循 C01~C05 | — |

---

## 6. 开发落地迁移清单（按优先级分批执行）

开发落地时严禁“边改边猜”，须按 **P0 → P1 → P2 → P3** 四个独立批次推进，每批完成后跑通单测与双主题视觉回归。

### P0：令牌底座收口与对比度门禁升级（必先落地）

- [x] **P0-1 重写 `apps/desktop/src/palette.css`**：按本规范 §3.12 写入浅色（`:root`）与深色（`:root[data-theme="dark"]`）全量语义令牌，并在同文件末尾附上过渡期旧变量兼容桥（如 `--canvas: var(--bg-canvas); --ink: var(--text-primary);` 等），确保单一文件统管全部色彩。
- [x] **P0-2 清理 `apps/desktop/src/styles.css:3-48` 顶层色彩重复定义**：移除 `--danger-bg: #d7333f`（L12）、`--scrim: rgba(...)`（L17/L45）、`--seg-on: #56565b`（L45）及重复阴影色值，令 `styles.css` 顶层仅保留布局尺寸（`--side-w`、`--conv-w`、`--bar-h`、`--dock-h`）、圆角（`--r-*`）、字体（`--font`、`--mono`、`--fs`）和动效时长（`--ease`、`--t-*`），或将旧短别名全部指向 `palette.css` 标准令牌。
- [x] **P0-3 修复未定义幽灵变量**：将 `apps/desktop/src/styles.css:1601-1603` 中 `.mig-step-btn` 的 `var(--fg2)` 改为 `var(--text-secondary)`，`var(--fg)` 改为 `var(--text-primary)`。
- [x] **P0-4 升级 `apps/desktop/tests/palette_contrast.test.ts`**：
  1. 校验 `--text-primary`、`--text-secondary`、`--text-tertiary`、`--accent-text`、`--success-text`、`--warning-text`、`--danger-text`、`--info-text`、`--cat-violet`、`--cat-aqua`、`--cat-rose`、`--cat-apricot`、`--feishu-badge-text` 在全部实色底（`bg-editor`、`bg-control`、`bg-rail`、`bg-canvas`、`bg-bubble`、`bg-surface`、`bg-code`、`bg-raised`、`bg-tile`、`bg-seg-thumb`、`bg-popover`、`bg-dialog`、`bg-rail-hover`、`bg-rail-selected`、`bg-rail-selected-hover`、`bg-rail-pressed`）及透明合成底（`fill-selected`、`fill-selected-hover`）上对比度 **`≥ 4.5:1`**；
  2. 校验同色柔底徽标（`accent-subtle`、`success-subtle`、`warning-subtle`、`danger-subtle`、`info-subtle`、`feishu-badge-bg` 在 `bg-canvas` 与 `bg-surface` 上合成后）承载对应 `*-text` 对比度 **`≥ 4.5:1`**；
  3. 校验实底按钮（`accent`、`accent-hover`、`accent-active`、`danger`、`danger-hover`、`danger-active`、`success`、`success-hover`、`warning`）承载 `--text-on-solid`（`#ffffff`）对比度 **`≥ 4.5:1`**；
  4. 校验选中阶梯单调性：`lum_delta(hover) < lum_delta(selected) < lum_delta(selected-hover)`。

### P1：选中态重构与末尾覆盖补丁拆除（解决“选中态弱”）

- [x] **P1-1 拆除末尾一刀切补丁**：删除 `apps/desktop/src/styles.css:1974-1983` 中强制把筛选胶囊、绑定卡、团队模式卡拍成 5% `--fill` 灰底的 `:is(...)` 覆盖规则块。
- [x] **P1-2 落地 S1a 侧栏选中态**：`.side .nav.sel`、`.row.sel` 与 `.space-sw[aria-expanded=true]` 统一使用 `background: var(--bg-rail-selected)`（2026-12-29 A/B 选 B 修订：去掉 `--border-selected` 内描边，深浅主题只保留底色与字重/图标提亮），补齐 `:hover` 为 `var(--bg-rail-selected-hover)` 及 `:active` 为 `var(--bg-rail-pressed)`。
- [x] **P1-3 落地 S1b 主区与浮层浏览列表选中态**：统一 `.nav.sel`、`.set-nav .nav.sel`、`.kb-row.sel`、`.gb-all.on`、`.br.on`、`.git-row.on`、`.sp-file.sel`、`.commit-file-row.sel`、`.store-files button.on`、**`.sp-row[aria-selected=true]`**（原漏网蓝底改为中性浏览选中）与 `.menu button[aria-checked=true]` 为 `--fill-selected`（2026-12-29 A/B 选 B 修订：去掉 `--border-selected` 内描边，深浅主题只保留底色与字重/图标提亮）+ `--fill-selected-hover`（菜单单选项对勾 `.tick` 改用 `--accent-text`）。
- [x] **P1-4 落地 S2 分段控件与下划线页签**（`styles.css:250-252, 756, 1522-1524, 2073`）：合并 `.seg button.on` 与 `.commit-mode-tab.on` 样式为 `--bg-seg-thumb` + `1px --border-selected` + `--shadow-xs`；将 `.ftabs-l button.on` 下划线由 `var(--l1)` 升级为 `2px var(--accent-border-strong)`。
- [x] **P1-5 落地 S3a 筛选激活胶囊与 S3b 可选定方案卡**（`styles.css:487, 599, 761, 779, 836, 857, 889, 949, 1116, 1146, 1152, 1159, 1334, 1356, 1530, 1602, 1661, 1670, 1686, 1781, 1946, 1960`）：
  - 筛选胶囊（`.kb-chips button.on`、`.feishu-subtab.on`、`.team-chip.on`、`.hist-chip.on`、`.hist-tag-pill.on`、`.us-pop.on`、`.drift-hist-tab.on`、`.kbqa-att-btn.on`）统一为 `--accent-subtle` + `inset 0 0 0 1px var(--accent-border)` + `--accent-text`；
  - 可选配置卡（`.team-mode.on`、`.feishu-bind-card.sel`、`.feishu-all-btn.sel`、`.feishu-sub-row.sel`、`.sync-ver.sel`、`.req-draft-item.sel`、`.kb-cats .on`、`.hl-card.active`、`.mig-step-btn.on`、`.route-node[aria-pressed=true]`）统一为 `--accent-subtle` + `1px var(--accent-border-strong)` + `--accent-subtle-hover`。

### P2：五态闭环（Hover / Pressed / Disabled / Focus）、暗色补丁清理与 `1px` 边界

- [x] **P2-1 替换按钮 `filter: brightness()` 并补齐整站 `:active`**（`styles.css:207-222` 及各列表/卡片组件）：`.btn` 改用 `--bg-btn` / `--bg-btn-hover` / `--bg-btn-active`；`.btn.primary` 补齐 `--accent-active`；`.btn.primary.danger` 改用 `--danger` / `--danger-hover` / `--danger-active`；为 `.nav`、`.row`、`.menu button`、`.list-row`、`.lrow`、`.kb-row`、`.git-row`、`.seg button`、筛选胶囊、`.capsule-card` 全部补齐 `:active` 态。
- [x] **P2-2 统一禁用态令牌**（`styles.css:57, 218, 224, 240, 245, 317, 808, 964, 972, 2077`）：收敛 `button:disabled`、`.input:disabled`、`.select:disabled`、`.switch:disabled`、`checkbox:disabled` 为 `--bg-disabled` / `--text-disabled` / `--border-disabled` 与 `--opacity-disabled`（`0.45`），只读停用列表行统一为 `--opacity-muted-row`（`0.65`）。
- [x] **P2-3 统一键盘焦点环**（`styles.css:37, 62, 112, 223, 321, 756, 778, 867, 912, 1505, 1876, 2089`）：将 `.side-filter:focus-within`、`.gb-q:focus-within`、`.kb-edit:focus`、`.kbqa-box:focus-within` 统一为 `var(--focus-ring-input)`；修复 `.ftabs-l button:focus-visible`、`.job-row:focus-visible`、`.store-row:focus-visible` 丢失焦点外框问题。
- [x] **P2-4 拆除深色层级塌陷临时补丁**：删除 `styles.css:908`（`.team-cmd`）、`958`（`.team-fresh-code`）、`1070`（`.feishu-callback-row`）、`1087-1088`（`.feishu-next-card`）、`1264`（`.archive-list`）、`1846`（`.session-info section`）、`1869`（`.jobs-panel`）处的 `[data-theme="dark"]` 背景覆写，统一按容器/内嵌节点语义使用 `--bg-surface` / `--bg-raised` / `--bg-editor`。
- [x] **P2-5 清理亚像素边框**：将 `styles.css` 中全部 `.5px` 与 `.75px` 描边/内阴影（L223, 231, 369, 588, 675, 719, 759, 778, 850, 866, 907, 956, 957, 1024, 1061, 1069, 1075, 1081, 1085, 1114, 1134, 1250, 1263, 1372, 1504, 1519, 1566, 1673, 1776, 1788 等）统一收敛为 `1px` 对应层级边框令牌。

### P3：散落硬编码色值、70+ 处即兴混色与状态灯收口

- [x] **P3-1 改造 `apps/desktop/src/components/ErrorBoundary.tsx:76-174`**：移除 `STYLES` 中全部旧暗色硬编码回退值与直写 `rgba(239, 68, 68, ...)` / `#3b82f6` / `#141518`，改为引用 `--bg-canvas`、`--bg-surface`、`--border-default`、`--text-primary`、`--text-secondary`、`--danger-subtle`、`--danger-border`、`--danger-text`、`--bg-editor`、`--accent`、`--text-on-solid`、`--shadow-dialog`（保留浅色安全默认值以防极端情况下样式表未加载）。
- [x] **P3-2 清理 TSX 与 CSS 散落硬编码**：
  - `apps/desktop/src/pages/TeamPage.tsx:2966`：`style={{ color: "var(--warn, #d97706)" }}` 改为语义类 `.pill` 警告变体（`--warning-subtle` + `--warning-text`）；
  - `styles.css:476-491`：`mark.dp-hl` 与 `.hl-card-quote` 改用 `--hl-bg` / `--hl-bg-hover` / `--hl-border`；
  - `styles.css:2182-2183`：`.source-badge-feishu` 改用 `--feishu-badge-bg` / `--feishu-badge-text`；
  - `styles.css:177, 199, 213, 239, 745, 746, 760, 858, 1059, 1411`：裸写的 `white` / `#fff` 统一替换为 `--knob-bg` 或 `--text-on-solid`；
  - `styles.css:1062`：设置页主题缩略图 `.look-w.light` / `.look-w.dark` 同步对齐新版浅色（`#f3f4f7 / #ffffff / #eceef2 / #dfe2ea`）与深色（`#17181c / #1b1c21 / #23252c / #2c2f39`）真实色值；`styles.css:1076` `.feishu-qr-svg` 保留 `#ffffff` 并注释说明“二维码扫码光学静区豁免”。
- [x] **P3-3 收口 70+ 处语义状态即兴 `color-mix()`**：将全站横幅、胶囊状态、知识库徽标、偏离审计卡、迁移探针卡、飞书阶段条、额度告警（L692/705 由 `--orange` 归位 `--warning-*`）中的 `color-mix(in srgb, var(--ok/--warn/--danger/--accent) ...)` 全部替换为 `--success-subtle`/`--success-border`/`--success-text`、`--warning-*`、`--danger-*`、`--info-*`，并移除 `color-mix(..., var(--l1))` 二次文字混色。
- [x] **P3-4 统一状态灯语义与类名**：
  - 将 `.task-light`、`.nav-light`、`.dot-*`、`.nt-dot`、`.nt-recent-dot`、`.presence`、`.route-live`、`.sp-dot`、`.dot-mini` 统一绑定至 `--light-running`、`--light-attention`、`--light-failed`、`--light-unread`、`--light-idle`；
  - 修复 `.avatar i.on`（L267）改用 `--light-running`；
  - 修复 `.nt-recent-dot.done`（L405）取消绿点（改为不显示或 `--light-idle`，绿点仅保留给 `.active` 运行中）；
  - 修复 `.dot-off`（L1198）改用 `--light-idle`。

---

## 7. 验收门禁与人眼走查清单

每次涉及 `palette.css`、`styles.css` 或新增 UI 组件的改动，合并前必须通过以下两道门禁：

### 7.1 自动化门禁
1. `pnpm --dir apps/desktop test` 全绿（其中 `tests/palette_contrast.test.ts` 全矩阵 0 失败、`tests/nav_lights.test.tsx` 导航灯与菜单选中态断言全绿）。
2. `pnpm --dir apps/desktop build` 零警告零报错。
3. 静态扫描门禁：`apps/desktop/src/`（排除 `assets/`、`brand/`、`palette.css`、二维码静区与主题预览缩略图常量）无新增 `#hex` / `rgba()` 硬编码，无未定义 `var(--*)` 引用；字号、字重、圆角、间距、动效时长不得绕开 §4 令牌（`tests/design_system_gate.test.ts`）。
4. `pnpm --dir apps/desktop test:visual`：渲染 18 个界面的双主题截图，出现兜底页、横向溢出、非整数字号或同屏超过 6 种字号即失败（需本机 Chrome）。加 `--set manual --size 1440x900 --dpr 1.25` 改拍新手手册与 README 配图。

### 7.2 深浅双主题 × 跨平台 10 项人眼走查
在 **浅色** 与 **深色** 两种模式下（含 Windows `100%` / `125%` 缩放与 macOS Retina），逐项核对：
1. **侧栏与任务行**：当前导航项与当前任务行以纯底色及字重/图标提亮清晰可辨（深浅主题均无描边，不与按钮或键盘焦点环混淆），鼠标悬停到未选中行时不会比选中行更突出，按下有瞬时反馈。
2. **状态灯语义**：运行中一律为蓝色三点（绿色只表示在线、成功与已推送；项目色点为小方块）、等待审批为琥珀呼吸点、失败为红点、未读为蓝点、已停止为空心灰圈、已完成无绿点；Agent/App 有更新时导航栏不亮灯。
3. **分段控件与下划线页签**：深浅模式下分段滑块均清晰浮起于凹槽之上，次要计数文字清晰可读；知识库筛选下划线页签当前项带 `2px` 强调底线，键盘 Tab 聚焦有清晰焦点环。
4. **筛选胶囊与可选卡片**：激活任意筛选胶囊（知识库、飞书子表、项目历史、用量筛选）或选中团队模式卡/飞书绑定卡/同步冲突版本卡时，强调色柔底与强调描边一眼锁定，无灰底糊片。
5. **派活页与会话流**：主输入舱聚焦有双层柔光环，代码块、行内代码、用户气泡、审批卡与会话选字高亮在深浅模式下层次分明、不反色。
6. **一键提交与改动 Diff**：新增绿/删除红行底色克制、代码可读，敏感文件危险告警框醒目。
7. **概览与图表**：链路图四边留白一致、标志垂直居中、筛选后节点不移位；待处理列表、链路拓扑节点（含按下/选中态）、用量柱状图/热力图与额度告警条无刺眼撞色。
8. **浮层菜单、悬浮卡与全局搜索（⌘K / Ctrl+K）**：菜单当前单选项带中性选中底与蓝色对勾；全局搜索键盘上下移动时当前行中性高亮清晰，不与状态胶囊撞色。
9. **设置页与迁移向导**：左栏导航选中清晰，开关/复选/单选开启态统一强调色，输入框禁用态与错误聚焦态符合规范，换服务器迁移向导 4 步按钮文字正常显色。
10. **异常兜底页（`ErrorBoundary`）**：手动触发渲染异常演练时，浅色与深色下均为标准令牌外观，绝不出现浅色模式闪出黑底暗卡。
