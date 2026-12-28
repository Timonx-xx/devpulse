---
category: decision
search_only: true
tags: ["UI质感", "设计令牌", "Windows端优化", "排版密度", "状态细节", "动效系统", "双主题验收"]
covers:
  - "docs/design-system.md"
  - "apps/desktop/src/palette.css"
  - "apps/desktop/src/styles.css"
  - "apps/desktop/src/theme.ts"
  - "apps/desktop/src/App.tsx"
  - "apps/desktop/src/components/Sidebar.tsx"
  - "apps/desktop/src/components/Toolbar.tsx"
  - "apps/desktop/src/components/Dialog.tsx"
  - "apps/desktop/src/components/Menu.tsx"
  - "apps/desktop/src/components/Select.tsx"
  - "apps/desktop/src/components/Form.tsx"
  - "apps/desktop/src/components/Status.tsx"
  - "apps/desktop/src/components/KbContextBill.tsx"
  - "apps/desktop/src/components/TaskChecklist.tsx"
  - "apps/desktop/src/components/DriftWidgets.tsx"
  - "apps/desktop/src/components/CapsuleCard.tsx"
  - "apps/desktop/src/components/FeishuPipeline.tsx"
  - "apps/desktop/src/components/FeishuBindGuide.tsx"
  - "apps/desktop/src/components/RequirementSplitPanel.tsx"
  - "apps/desktop/src/components/FeedbackDialog.tsx"
  - "apps/desktop/src/pages/NewTaskPage.tsx"
  - "apps/desktop/src/pages/TaskPage.tsx"
  - "apps/desktop/src/pages/OverviewPage.tsx"
  - "apps/desktop/src/pages/CapsulesPage.tsx"
  - "apps/desktop/src/pages/DocsPage.tsx"
  - "apps/desktop/src/pages/TeamPage.tsx"
  - "apps/desktop/src/pages/SettingsPage.tsx"
  - "apps/desktop/src/pages/AgentsSection.tsx"
  - "apps/desktop/src/pages/FeishuSection.tsx"
  - "apps/desktop/src/pages/FeishuBotSection.tsx"
  - "apps/desktop/src/pages/TeamFeishuSection.tsx"
  - "apps/desktop/src/pages/FeishuPage.tsx"
  - "apps/desktop/tests/design_system_gate.test.ts"
---
# devpulse：桌面端（Windows 优先）UI 质感优化与设计令牌收敛方案

> **方案基线**：`main@1dc6d8f`（v0.2.122，2026-12-28）。  
> **实施约束**：本稿为三期设计审计与工程实施方案文档，**本回合不改动任何业务代码**；Frontmatter 标注 `search_only: true` 防止方案文档在日常派活时被误注入首轮上下文。  
> **对标基准**：对齐 Hermesh macOS 客户端的空间秩序、排版呼吸感、状态反馈精度与丝滑微过渡，同时严守 `docs/design-system.md` 原创合规边界（零外部素材/样式拷贝）。

---

## 1. 现状评估与差距根因（为什么目前是 6.5 / 10）

在 `docs/design-system.md`（2026-12-26）完成首轮**色彩语义令牌**（`palette.css`）收口后，DevPulse 已消除了硬编码 `#hex` 与 WCAG 对比度不达标问题；但在 **Windows 端（WebView2 + DirectWrite + 100%/125% 缩放）** 与 Hermesh 桌面端并排对比时，整体质感仍停留在 **6.5 / 10**（观感“散、挤、硬、套娃感重”）。

结合仓库已有界面素材（[overview-notifications.png](assets/overview-notifications.png)、[task-analysis.png](assets/task-analysis.png)、[capsules-pool.png](assets/capsules-pool.png)、[requirement-drift.png](assets/requirement-drift.png)）、Windows 模式（`html[data-os="windows"]`）双主题渲染实测及 `apps/desktop/src/` 全量静态扫描，核心差距归结为 **4 类工程根因**：

| 维度 | 现状评分 | 代码与截图实证（`main@1dc6d8f`） | 造成 Windows 端“粗糙感”的直接机理 |
| --- | :---: | --- | --- |
| **1. 几何与排版令牌失控** | **6.0** | `design-system.md` §4 仅写了文字约定，**未定义间距与字号 CSS 变量，也无门禁**。`styles.css` 现存 **34 种字号声明**（含 `.82em`~`1.02em` 8 种相对字号）、**2 种非标字重**（`550`、`650`）、**28 种圆角值**、**900+ 处脱轨间距**（`10px` 267 处、`5px` 108 处、`14px` 103 处、`7px` 100 处、`9px` 67 处），且 31 个 `.tsx` 文件散落 **187 处内联 `style={{}}`**。 | Windows 下 `--fs: 13.5px` 乘上 `.88em/.92em/.94em` 产出 `11.88px / 12.42px / 12.69px` 等小数像素字号，DirectWrite 渲染 `Microsoft YaHei UI`（无可变字重轴）时笔画粗细发虚、中西文基线跳动；嵌套卡片不满足同心圆角公式，转角歪斜。 |
| **2. 组件一致性与平台割裂** | **6.5** | ① 全仓残存 **11 处原生 `<select>`**（`AgentsSection.tsx` ×4、`RequirementSplitPanel.tsx` ×4、`DriftWidgets.tsx` ×1、`FeedbackDialog.tsx` ×1、`KbContextBill.tsx` ×1）；<br>② 浅色 `--bg-canvas` / `--bg-raised` / `--bg-tile` 同为 `#ffffff`，47 种 `box-shadow` 各自拼写；<br>③ 209 处 `:hover` 中有 **130 处缺少 `:not(:disabled)` 守卫**，多处自定义按钮缺 `:active` 或 `:focus-visible`。 | Windows WebView2 点击原生 `<select>` 弹出白底直角 Win32/Chromium 系统菜单，在深色模式下极其刺眼；浅色卡片叠白底缺乏微投影支撑，深浅模式层次感不对等；Windows 125% DPI 下 `1.5px` 内阴影环粗细不均。 |
| **3. 页面密度与状态细节粗糙** | **6.5** | ① 左栏一级导航间距 `6px` 过松，而设置左栏 `1px` 过紧；空状态分桶直出裸文本，超长运行耗时如 `8760:15:55` 挤压标题；<br>② 胶囊详情窗四层边框“套娃”，并列重复状态徽标（`进行中` + `处理中`），5 个 `发起方未写` 空虚线框占掉首屏 180px；<br>③ 弹窗同时出现两个 `.btn.primary` 实底蓝按钮抢视线；<br>④ **实测发现 `TaskPage.tsx:322/385` Hooks 顺序缺陷**：未命中缓存首次点击任务时触发 `Rendered more hooks than during the previous render` 崩溃进兜底页。 | 高频工作流页面（任务详情、胶囊、知识库、飞书向导）有效信息信噪比低，边框线过多而留白不均，空态/加载态/长文本截断缺乏精致兜底。 |
| **4. 动效曲线分裂与瞬断跳变** | **6.0** | `styles.css` 存在 **41 种 `transition` 组合**与 **18 种 `animation`**：绝大多数 `transition: background var(--t-fast)` **漏写 `var(--ease)`**（退回浏览器默认 `ease`），混用 `.12s/.14s/.15s/.16s/.18s/.2s/.24s/.26s/.28s/.35s` 十档时长；弹窗/菜单/抽屉 **0ms 瞬断卸载**，手风琴折叠块高度瞬跳。 | 点击、展开、弹窗关闭与页签切换缺少物理阻尼延续感，视觉焦点频繁因 DOM 瞬时增删发生跳帧。 |

---

## 2. 主要界面逐页审计与令牌漂移清单

### 2.1 对照 `docs/design-system.md` 全局令牌漂移汇总

| 令牌域 | `design-system.md` §3–§5 规范要求 | 现行代码漂移实证（`styles.css` + `src/**/*.tsx`） | 漂移量级 | 收敛期次 |
| --- | --- | --- | ---: | :---: |
| **间距（Spacing）** | `2 / 4 / 6 / 8 / 12 / 16 / 20 / 24 / 34 px` 9 档阶梯 | 未声明 `--sp-*` 变量；脱轨像素：`10px`(267)、`5px`(108)、`14px`(103)、`7px`(100)、`9px`(67)、`3px`(44)、`18px`(43)、`11px`(37)、`13px`(26)、`22px`(13)、`21px`(13)；外加 TSX 内联 `margin/padding/gap` 160+ 处 | **~920 处** | **P0** |
| **字号（Font Size）** | `11~11.5 / 12 / 13 / 14 / 20~22 / 24~26 px` 6 层级；Windows `--fs: 13.5px` | 未声明 `--fs-*` 变量；共 **34 种写法**：含 `.82em / .85em / .88em / .9em / .92em / .93em / .94em / 1.02em`（20 处相对字号在 Win 下产生小数像素）及 `9px / 10px / 10.5px / 12.5px(73处) / 13.5px / 14.5px / 15px / 16px / 17px / 38px / 44px` | **148 处** | **P0** |
| **字重（Font Weight）** | `400 / 500 / 600 / 700` 四档标准字重 | 散落 `font-weight: 550`（`.report-metrics b` L1959）与 `font-weight: 650`（`.team-hero h2` L1315、`.team-step-no` L1358、`.team-fresh-code` L1393） | **4 处** | **P0** |
| **圆角（Radius）** | `--r-sm(6) / --r-md(8) / --r-lg(12) / --r-xl(14) / 16(.dialog) / --r-2xl(20) / 999px` | 共 **28 种写法**：硬编码 `4px`(16)、`4.5px`(1)、`5px`(17)、`6px`(24)、`7px`(6)、`8px`(14)、`9px`(7)、`10px`(19)、`11px`(7)、`13px`(8)、`15px`(3)、`18px`(1)，且 `req-card` 写错回退值 `var(--r-lg, 10px)` | **141 处** | **P0** |
| **阴影与海拔（Shadow）** | `--shadow-xs / --shadow-lift / --shadow-popover / --shadow-dialog / --shadow-drawer`；`1px` 整数边界 | 47 种 `box-shadow` 组合；浅色 `#ffffff` 卡片内嵌 `#ffffff` 节点无投影；残存 **8 处 `1.5px` 阴影描边**（`.hero .select`、`.task-ring`、`.space-sw-ic .dot`、`.sp-dot` 等）在 Windows 125% 缩放下发虚 | **15 处** | **P0** |
| **交互五态与控件** | Default / Hover / Pressed / Selected / Disabled + `:focus-visible`；全站统一自定义控件 | **11 处原生 `<select>`** 逃逸主题；**130 处 `:hover`** 缺 `:not(:disabled)`；`.agent-row-btn:active` 仍用 `opacity: .88` 而非按下令牌；`.kb-tag`、`.archive-link`、`.cp-m button` 缺标准按钮态 | **146 处** | **P0** |
| **动效与过渡（Motion）** | `--ease: cubic-bezier(0.2, 0, 0, 1)`；`--t-fast(120ms) / --t-mid(180ms) / --t-slow(280ms)`，按下 `80ms` | **35+ 处 `transition`** 省略 `var(--ease)` 退回默认 `ease`；硬编码 `.14s / .15s / .16s / .2s / .24s / .26s / .35s` 及 `ease / ease-out`；浮层/弹窗/手风琴无退场与高度过渡 | **58 处** | **P2** |

---

### 2.2 八大主要界面逐页审计摘要（基于现有截图素材与 Windows 双主题实测）

1. **新任务（`NewTaskPage` + `Sidebar`）**
   - **视觉证据**：Windows 浅/深模式实测画面显示，Hero 标题内联项目下拉 `.hero .select` 底部采用 `0 1.5px 0 var(--bg-control)` 半截灰线 + `border-radius: 6px 6px 0 0`，与两侧 `24px` 粗体中文基线略脱节；副信息行 `D:\Work\pay-gateway · ● Codex 检测中` 在探活态长期挂灰点文字；大输入舱 `.nt-card` 在浅色 `#ffffff` 画布上同样是 `#ffffff` 底色，仅靠极弱 `0.05` 阴影区分，未聚焦时边缘发飘；侧栏进行中任务耗时出现 `8760:15:55` 超长数字把任务标题挤成省略号，且一级导航 `.nav + .nav` 间距 `6px` 偏松散。
2. **任务详情（`TaskPage` + `SessionInfo` + `DriftWidgets`）**
   - **视觉证据**：对照 [task-analysis.png](assets/task-analysis.png) 与 [requirement-drift.png](assets/requirement-drift.png)：
     - **致命状态缺陷**：`TaskPage.tsx:322` 在 `!detail || !session` 时提前 `return <Loading />`，但第 `385` 行又调用了 `useMemo`（`dockedChecklist`），导致首次点击未缓存任务时直接触发 React Hooks 顺序异常进入崩溃兜底页；
     - **结构散乱**：顶部 `.ctool`（`44px`）与 `.drift-bar`（`38px`）双通栏叠压；右侧 `.sidepanel.session-info` 设为 `border: 0; background: none; padding: 20px 20px 20px 0`，三张 `15px` 非标圆角卡片悬空漂在白色画布右侧，既无分栏线也无抽屉锚定感；
     - **密度失衡**：用户消息气泡 `line-height: 23px` + `border-radius: 13px` 偏松垮；`会话汇总`（`.session-summary`）在无 Token 数据时仍撑开大块白底四宫格显示 4 个粗横线 `—`（字重 `550`）；偏离检测弹窗底部 `关闭` 按钮与正文 `走需求变更流程更新基线` 同为实底蓝 `.btn.primary`，双主按钮打架。
3. **概览（`OverviewPage` + `LinkMap` + `Usage` + `Limits` + `NotificationCenter`）**
   - **视觉证据**：对照 [overview-notifications.png](assets/overview-notifications.png)：
     - 链路图 `.route-node` 写死 `width: 27%; height: 54px`、`.route-hub` 写死 `left: 36%; width: 28%` 绝对定位，窄窗口或 Windows `125%` 缩放较长项目名/设备名极易挤压截断；
     - `进行中`、`异常与中断`、`最近完成` 三组列表的左导图标尺寸不一（AgentMark `22px`、警告方块 `.tile` `22×22px` `6px` 圆角、完成绿勾 `18px` 无容器），导致左侧文字起始列视觉参差；
     - `用量` 与 `额度` 子页大数字 `44px` / `38px` 过大且与 `11.5px` 表头落差悬殊，柱状图 `color-mix(in srgb, var(--info-text) 46%, transparent)` 仍残留即兴混色；通知弹窗顶栏塞入分段器 + 两个文字按钮 + 齿轮图标共 5 个控件，略显局促。
4. **协作胶囊（`CapsulesPage` + `CapsuleCard`）**
   - **视觉证据**：对照 [capsules-pool.png](assets/capsules-pool.png)：
     - **典型多层套娃**：`.dialog`（`16px`）内嵌 `.capsule-body`（无边灰块）+ `.cap-tier-box`（有边灰卡 `12px`）+ 5 个 `.cap-handover-item.missing`（虚线框 `8px`）+ `.cap-restore-box`（蓝底框 `8px`），单弹窗出现 4 种容器材质；
     - **空态噪音巨大**：当发起方未填结构化交接时，5 个虚线格子重复渲染 5 遍斜体 `发起方未写`，吃掉约 `180px` 黄金视口；
     - **徽标与按钮失序**：头部同时展示 `进行中`（飞书源状态）与 `处理中`（胶囊状态）两个同义胶囊；`复制 Markdown` 按钮孤立占一整行；底部 `标记完成 / 释放回待认领池 / 取消停止 / 沉淀为知识词条` 四个按钮直接堆在回复输入框上方，缺乏主次分区与底栏分隔。
5. **项目知识库（`DocsPage` + `KbQaPanel` + `KbHealthPanel`）**
   - **视觉证据**：三栏同开（左树 `296px` + 正文 + 右侧「问知识库」`390px`）时，Windows `1440px` 窗口扣除主侧栏 `288px` 后正文区仅剩 `466px`；而左栏头部 `.kb-top` 纵向堆叠了「搜索框 + 环境切换 + 范围下拉 + 分类横滚页签 `.ftabs` + 属性复选胶囊 `.kb-attrs` + 分组切换 `.kb-group`」共 5~6 行（占高近 `190px`），留给文档树的可视高度不足 65%；`KbContextBill` 高级区仍使用原生 `<select>`。
6. **团队管理（`TeamPage` + `StoreSection` + `TeamStoragePanel`）**
   - **视觉证据**：`TeamPage.tsx` 单文件含 **30 处内联 `style={{}}`**（全仓第一）与 `TeamStoragePanel.tsx` **12 处内联样式**；未连接态三张模式卡 `.team-mode` 标题使用非标 `font-weight: 650`；已连接态项目管理列表 `.team-proj-adv` 用 `1px dashed` 虚线分隔并在 `summary::before` 硬写字符 `"▸ "` / `"▾ "`（Windows 下字符箭头与全站 SVG `Icon name="chevron"` 风格不一且垂直不居中）；成员与邀请码操作按钮在小屏换行错位。
7. **设置（`SettingsPage` + `AgentsSection` + `ConnectorsSection`）**
   - **视觉证据**：设置左栏 `.set-nav .nav + .nav` 间距 `1px`，与主侧栏 `.side .nav + .nav` 的 `6px` 形成明显割裂；右侧表单行 `.fr` 内输入框固定 `width: 210px`，而紧凑下拉 `.fr-v .select:not(.block)` 高 `26px`、块级输入 `.input` 高 `32px`、按钮 `.btn.small` 高 `26px` / `.btn` 高 `28px`，同一设置卡片内控件高度存在 `26 / 28 / 32 px` 三种规格；`AgentsSection.tsx` 含 **4 处原生 `<select>`**，且 `.agent-row-btn:active` 用 `opacity: .88` 破坏五态一致性。
8. **飞书向导（`FeishuSection` + `FeishuBotSection` + `TeamFeishuSection` + `FeishuPipeline` + `FeishuBindGuide` + `FeishuPage`）**
   - **视觉证据**：
     - **5 步流水线挤压**：`FeishuPipeline` 的 `.fp-steps` 采用 `grid-template-columns: repeat(5, minmax(0, 1fr))` 嵌在设置页 `max-width: 640px` 表单容器内，扣除内边距后每步卡片仅宽 **`~114px`**，导致步骤标题与副标题在 Windows `13.5px` 字号下全部被截断为 `…`；
     - **双重告警叠床架屋**：当存在 `230013` 可用范围报错时，页面自上而下连续渲染 `FeishuPipeline` 红色修复卡 + `FeishuBindGuide` 红色 `.feishu-scope-alert` + `.feishu-next-card` 必做清单，同一件事重复提示 3 遍，首屏需滚动两屏才能看到配置项；
     - **飞书文档页（`FeishuPage`）**：左栏 `.feishu-all-btn`（`32px` 卡片按钮）+ `.feishu-bind-card` + `.feishu-subtable-tree` 与右栏 `.feishu-subbar` + `.feishu-filters` 双层胶囊栏叠加，筛选控件密度过高。

---

## 3. P0：设计令牌收敛（间距 / 字号 / 圆角 / 阴影 / 选中悬停禁用态）

> **P0 目标**：不动页面业务功能，先将几何、排版、圆角、阴影、交互五态与表单原子控件 100% 收口至令牌体系与自动化门禁，从根源消除 Windows DirectWrite 亚像素发虚与原生控件割裂。

### P0-1 间距阶梯令牌化与脱轨像素、TSX 内联间距清零

- **改前问题**：`docs/design-system.md` §4 规定了 `2 / 4 / 6 / 8 / 12 / 16 / 20 / 24 / 34 px` 间距阶梯，但 `styles.css` 未声明任何 `--sp-*` 令牌，全站散落 `10px`（267 处）、`5px`（108 处）、`14px`（103 处）、`7px`（100 处）、`9px`（67 处）、`3px`（44 处）、`18px`（43 处）、`11px`（37 处）、`13px`（26 处）等约 920 处脱轨间距；同时 31 个 `.tsx` 文件（尤以 `TeamPage.tsx` 30 处、`CapsulesPage.tsx` 27 处、`RequirementSplitPanel.tsx` 15 处、`TeamStoragePanel.tsx` 12 处、`TaskPage.tsx` 10 处为甚）硬写了 187 处 `style={{ marginTop: 6, gap: 10, padding: 12 }}` 内联样式，导致同类卡片内边距在 `10px / 11px / 12px / 13px / 14px / 16px / 18px / 20px` 之间随机漂移。
- **改法**：
  1. 在 `styles.css` `:root` 正式声明 9 档间距令牌：`--sp-1: 2px; --sp-2: 4px; --sp-3: 6px; --sp-4: 8px; --sp-5: 12px; --sp-6: 16px; --sp-7: 20px; --sp-8: 24px; --sp-9: 32px;`（页面主留白保留 `--page-pad-x: 32px` 整数 4 倍数栅格，兼容原 `34px` 视觉宽度）；
  2. 定立三级容器标准内边距契约：紧凑内嵌块 `8px 12px`（`--sp-4 --sp-5`）、标准卡片 `.card / .fg-card / .capsule-card` `12px 16px`（`--sp-5 --sp-6`）、大型面板/弹窗头尾 `16px 20px`（`--sp-6 --sp-7`）；
  3. 将 `styles.css` 中的奇数与脱轨值就近归并至标准档（`3px→2px/4px`、`5px→4px/6px`、`7px→6px/8px`、`9px/10px/11px→8px/12px`、`13px/14px/15px→12px/16px`、`18px/21px/22px→16px/20px/24px`）；
  4. 提取语义布局工具类（`.stack-sm` / `.stack-md` / `.row-gap-sm` / `.card-compact`），清理 `.tsx` 中除动态坐标/列宽 CSS 变量（如 `--side-w`、`maskImage`）以外的全部静态内联间距样式。
- **涉及文件**：
  - `apps/desktop/src/styles.css`
  - `apps/desktop/src/pages/TeamPage.tsx`、`apps/desktop/src/pages/CapsulesPage.tsx`、`apps/desktop/src/pages/TaskPage.tsx`、`apps/desktop/src/pages/TeamFeishuSection.tsx`、`apps/desktop/src/pages/DocsPage.tsx`、`apps/desktop/src/pages/SettingsPage.tsx`、`apps/desktop/src/pages/TeamBackup.tsx`
  - `apps/desktop/src/components/RequirementSplitPanel.tsx`、`apps/desktop/src/components/TeamStoragePanel.tsx`、`apps/desktop/src/components/DriftWidgets.tsx`、`apps/desktop/src/components/HubMigrationWizard.tsx`、`apps/desktop/src/components/ProjectHistoryPanel.tsx`、`apps/desktop/src/components/CapsuleCard.tsx`
  - `docs/design-system.md`
- **验收标准（双主题截图对照）**：
  - 静态扫描 `apps/desktop/src/**/*.tsx` 除动态运行时变量（宽度拖拽、坐标定位、SVG 遮罩）外，静态 `margin / padding / gap` 内联 `style={{}}` 清零；
  - 采集 Windows `100%` 与 `125%` 缩放下 **设置页、团队管理页、胶囊列表页** 的浅色（Light）与深色（Dark）对照截图：所有同级分组卡左/右内边距严格对齐同一垂直参考线（`16px`），卡片间距统一为 `12px`（组内）与 `24px`（组间），无深浅切换或跨页切换时的边缘跳位。

---

### P0-2 Windows 优先字号阶梯、整数行高与字重规范化

- **改前问题**：
  1. `styles.css` 现存 34 种字号写法，其中 `.small`（`.92em`）、`code, pre`（`.92em`）、`.tag`（`.82em`）、`.pill`（`.88em`）、`.cap-st`（`.9em`）、`.cap-block-md`（`.93em`）、`.cap-no / .toast-b / .invite`（`.94em`）、`.cap-card-top .cap-t`（`1.02em`）共 20 处使用相对 `em`；在 `html[data-os="windows"] { --fs: 13.5px }` 下计算出 `11.07px / 11.88px / 12.42px / 12.555px / 12.69px / 13.77px` 等非整数亚像素字号，叠加 `10.5px`（17 处）、`12.5px`（73 处）、`14.5px`（1 处）导致全站出现十余种微差字号；
  2. 散落 `font-weight: 550` 与 `font-weight: 650` 共 4 处，Windows 下 `Segoe UI Variable Text` 按可变轴渲染而中文回退到 `Microsoft YaHei UI` 发生字重阶跃，同一标题内英文与中文粗细不一致；
  3. 字体栈将 `"PingFang SC"` 排在 `"Microsoft YaHei UI"` 前无碍，但等宽栈 `--mono` 未包含 `"Cascadia Code"` 且代码行内混排中文时行高未锁整数像素。
- **改法**：
  1. 在 `styles.css` 声明 7 档固定像素字号与配套整数行高令牌（macOS/Linux 与 Windows 各自显式给定整数或干净 `.5px` 对齐值，彻底废除业务类上的 `.82em ~ 1.02em` 乘法）：
     - `--fs-2xs: 11px`（行高 `16px`：微型角标/HTTP 方法标/快捷键 `kbd`）
     - `--fs-xs: 12px`（行高 `18px`：时间戳/副文案/表头/胶囊标签/代码辅助）
     - `--fs-sm: 13px`（Windows `13px`，行高 `20px`：紧凑按钮/菜单项/表单辅助）
     - `--fs-base: 13px`（Windows `13.5px`，行高 `20px`：默认正文与输入框）
     - `--fs-md: 14px`（行高 `22px`：一级导航/任务行标题/会话流正文）
     - `--fs-lg: 16px`（行高 `24px`：弹窗标题/模块主卡标题）
     - `--fs-xl: 20px`（行高 `28px`：设置与分栏主标题）
     - `--fs-hero: 24px`（行高 `32px`：新任务 Hero 与概览主标题；KPI 数字封顶 `--fs-kpi: 30px`）
  2. 全站字重严格收敛为 `400 / 500 / 600 / 700` 四档（`550 → 600`、`650 → 600`）；所有计数、耗时、版本号、Token 数与百分比强制声明 `font-variant-numeric: tabular-nums`；
  3. 优化 `--font` 与 `--mono` 栈，Windows `html[data-os="windows"]` 启用清晰度渲染属性并确保行高全部取偶数像素（`16 / 18 / 20 / 22 / 24 / 28 / 32 px`），保证图标与单行文字在 Flex 容器中绝对几何居中。
- **涉及文件**：
  - `apps/desktop/src/styles.css`
  - `docs/design-system.md`
- **验收标准（双主题截图对照）**：
  - `styles.css` 中不再出现任何 `em` 相对字号（`.md h1/h2/h3` 除外，或一并改为明确令牌）及 `9px / 10px / 10.5px / 12.5px / 14.5px / 15px / 17px / 38px / 44px` 散落字号，`font-weight` 仅含 `400 / 500 / 600 / 700`；
  - 采集 Windows `data-os="windows"`（`100%` 与 `125%` DPI）下 **新任务页、任务详情页、概览用量页** 浅/深双主题对照截图：徽标、按钮、菜单与时间戳文字边缘锐利无发虚，中西文混排标题粗细均匀、图标与文字垂直中线零偏移。

---

### P0-3 圆角令牌收口与同心嵌套几何纪律

- **改前问题**：`styles.css` 声明了 `--r-sm(6px) / --r-md(8px) / --r-lg(12px) / --r-xl(14px) / --r-2xl(20px)`，但实际代码存在 **141 处硬编码圆角**（`4px / 4.5px / 5px / 6px / 7px / 8px / 9px / 10px / 11px / 13px / 15px / 18px`），例如 `.thc` / `.bubble` / `.approval` / `.err-card` / `.session-summary` 硬写 `13px`，`.session-info section` / `.jobs-panel` / `.kbqa-q .bubble` 硬写 `15px`，`.req-card` 误写 `var(--r-lg, 10px)`；当外层卡片用 `14px`（`--r-xl`）、内边距 `12px` 而内层块用 `12px` 或 `10px` 时，内外圆角曲率中心不重合，视觉上显得“四角臃肿歪斜”。
- **改法**：
  1. 补齐完整圆角令牌族：
     - `--r-xs: 4px`（微型标签 `.tag / .opt-badge / .kb-badge`、复选框 `4px`、代码行内块）
     - `--r-sm: 6px`（紧凑内嵌行、小胶囊按钮、分段滑块内层）
     - `--r-md: 8px`（常规输入框、下拉框、菜单项、侧栏导航/任务行、图标按钮）
     - `--r-lg: 12px`（常规容器卡 `.fg-card / .card / .bubble / .approval / .thc / .menu / .toast`）
     - `--r-xl: 14px`（一级大分组卡 `.ov-card / .capsule-card`、外层分段轨道）
     - `--r-dialog: 16px`（模态弹窗 `.dialog`、全局搜索 `.sp`）
     - `--r-2xl: 20px`（派活与会话大输入舱 `.nt-card / .cmp`、首次欢迎卡）
     - `--r-pill: 999px`（胶囊筛选器与实底/次级药丸按钮，或按钮统一为 `--r-md: 8px` 工具风圆角——见注）
     > **按钮圆角统一裁决**：对标 Hermesh 精密桌面工具感，常规操作按钮 `.btn` 由现行偏移动端药丸感的 `14px` 全圆头收敛为 **`--r-md: 8px` 精密微圆角矩形**（仅筛选芯片 `button.chip / .kb-chips` 与发送圆钮 `.btn.send 50%` 保留 `999px / 50%`），立刻消除大表单与弹窗底栏中“满屏肥圆胶囊按钮”的松散感！
  2. 强制执行**同心圆角嵌套公式**：外层圆角 `R_out`、内边距 `P` 时，紧贴边缘的子容器圆角取 `R_in = max(R_out - P, var(--r-sm))`（如 `--r-xl(14px)` 卡配 `8px` 内边距，内部行用 `--r-sm(6px)`；`--r-dialog(16px)` 配 `12px` 内边距，内部代码块用 `--r-md(8px)`）；
  3. 清零全部 `4.5px / 5px / 7px / 9px / 10px / 11px / 13px / 15px / 18px` 非标圆角。
- **涉及文件**：
  - `apps/desktop/src/styles.css`
  - `docs/design-system.md`
- **验收标准（双主题截图对照）**：
  - `styles.css` 中除 `0`、`50%`（正圆头像/状态灯）与进度条单侧拼接外，全部 `border-radius` 100% 引用 `--r-*` 令牌；
  - 采集 **胶囊详情弹窗、偏离检测弹窗、任务详情右侧面板、设置页表单** 的浅/深双主题截图：按钮统一为 `8px` 利落工具感圆角，卡片嵌套四角曲率同心顺滑，无粗笨药丸堆叠感。

---

### P0-4 阴影海拔校准、浅色同色层分离与整数像素环收口

- **改前问题**：
  1. 浅色模式下 `--bg-canvas`、`--bg-raised`、`--bg-tile` 均为 `#ffffff`：当派活输入舱 `.nt-card`、输入框 `.input`、次级按钮 `.btn` 落在白色主画布上，或链路图 `.route-node` 落在卡片内时，缺少统一的微表面投影，导致浅色模式比深色模式更“扁平苍白”；
  2. 全站散落 47 种手写 `box-shadow`，且残存 **8 处 `1.5px` 半像素阴影环**（`.task-ring` L182、`menu button:focus-visible` L361、`.hero .select` L458、`.us-cells div:hover` L884、`.space-sw-ic .dot` L1665、`.sp-dot` L2625 等），在 Windows `100%`（`1dppx`）与 `125%`（`1.25dppx`）屏幕上四边线宽会出现 `1px` 与 `2px` 不对称跳变。
- **改法**：
  1. 在 `palette.css` 新增 `--shadow-card` 令牌：
     - 浅色：`0 1px 2px rgba(16, 20, 28, 0.04), 0 0 0 1px var(--border-subtle)`（让浅色卡片与白底节点具备克制的纸面微浮起感）；
     - 深色：`0 1px 2px rgba(0, 0, 0, 0.22), 0 0 0 1px var(--border-subtle)`（与深色单调海拔自然衔接）；
  2. 升级浅色 `--shadow-lift`（输入舱专用）为 `0 0 0 1px var(--border-default), 0 4px 14px rgba(16, 20, 28, 0.06), 0 1px 3px rgba(16, 20, 28, 0.04)`，使新任务与任务详情输入舱稳固悬浮于画布之上；
  3. 将全部 8 处 `1.5px` `box-shadow` 描边以及 `.hist-list::before`（`1.5px` 竖线）、`mark.dp-hl`（`1.5px` 底边）、`.cmp-quote`（`2.5px` 左边）统一规整为 **`1px` 或 `2px` 整数像素**。
- **涉及文件**：
  - `apps/desktop/src/palette.css`
  - `apps/desktop/src/styles.css`
  - `apps/desktop/tests/palette_contrast.test.ts`
- **验收标准（双主题截图对照）**：
  - 静态扫描 `styles.css` 不存在任何 `.5px`（含 `1.5px`、`2.5px`、`4.5px`）线宽、圆角或阴影扩散半径；
  - 采集 **新任务页（输入舱与可继续任务卡）、概览页（链路图节点与列表卡）、通知浮层** 浅/深双主题截图：浅色模式下白色输入舱与卡片节点层次分明不发飘，Windows `100%` / `125%` 下圆环与焦点框四边粗细严格一致。

---

### P0-5 交互五态闭环、11 处原生 `<select>` 替换与 Windows 滚动条精细化

- **改前问题**：
  1. 全仓仍有 **11 处原生 `<select>`** 未接入自定义 `<Select>` 组件（分布在 `AgentsSection.tsx` 4 处、`RequirementSplitPanel.tsx` 4 处、`DriftWidgets.tsx` 1 处、`FeedbackDialog.tsx` 1 处、`KbContextBill.tsx` 1 处），在 Windows WebView2 深色主题下展开时出现原生系统白框菜单且字体/内边距与全站脱节；
  2. `styles.css` 中 209 处 `:hover` 选择器有 **130 处未加 `:not(:disabled)` 守卫**（如 `.kb-bill-head:hover`、`.cp-m button:hover`、`.archive-summary-btn:hover`、`.sel-tb-btn:hover`、`.agent-badge:hover` 等）；`.agent-row-btn:active` 仍使用 `opacity: .88` 而非 `--fill-pressed`；部分轻量按钮缺 `:active` 或 `:focus-visible`；
  3. 全局滚动条 `::-webkit-scrollbar` 宽 `11px`，在 Windows 分栏面板（侧栏、知识库树、代码 Diff、弹窗列表）中略显粗重，且未针对小容器统一细滚动条规格。
- **改法**：
  1. 为 `components/Select.tsx` 扩展 `size?: "sm" | "md"`（`sm` 高 `26px` 用于上下文账单/偏离工具栏，`md` 高 `28px/32px` 用于常规与表单块），将上述 **11 处原生 `<select>` 全量替换为 `<Select>`**；
  2. 逐条补齐所有交互按钮/列表行/可点徽标的 `:hover:not(:disabled)`、`:active:not(:disabled)`（统一指向 `--fill-pressed` / `--bg-card-active` / `--bg-rail-pressed`，废除 `opacity: .88`）与 `:focus-visible` 焦点环；
  3. 将全局 WebView2 滚动条收敛为桌面精致窄轨：主区 `8px`（`2px` 透明内衬，实际滑块宽 `4px`、悬停扩至 `6px`），侧栏与内嵌小列表 `6px`，平时透明、容器悬停显现 `--scrollbar-thumb`。
- **涉及文件**：
  - `apps/desktop/src/components/Select.tsx`
  - `apps/desktop/src/components/DriftWidgets.tsx`、`apps/desktop/src/components/FeedbackDialog.tsx`、`apps/desktop/src/components/KbContextBill.tsx`、`apps/desktop/src/components/RequirementSplitPanel.tsx`
  - `apps/desktop/src/pages/AgentsSection.tsx`
  - `apps/desktop/src/styles.css`
- **验收标准（双主题截图对照）**：
  - 全仓扫描 `apps/desktop/src/**/*.tsx` 中裸 `<select` 出现次数为 **0**；
  - 采集 **设置 → Agent 详情页、上下文账单高级区、需求拆解面板、反馈与环境诊断弹窗** 浅/深双主题展开下拉菜单的对照截图：深浅主题下弹出的浮层菜单均采用 `--bg-popover` + `--shadow-popover` + 蓝色单选对勾 `.tick`，禁用态悬停零变色，键盘 Tab 焦点环清晰闭合。

---

### P0-6 设计系统自动化门禁升级（`design_system_gate.test.ts` v2）

- **改前问题**：现行 `apps/desktop/tests/design_system_gate.test.ts` 仅拦截 `#hex / rgba`、`0.5px / 0.75px` 与 `brightness()`，对脱轨字号、相对 `em`、非标字重 `550/650`、非标圆角、`1.5px` 半像素、裸 `<select>`、漏写 `var(--ease)` 的过渡以及 TSX 内联静态间距没有任何防线，导致后续迭代极易再次漂移。
- **改法**：
  1. 在 `tests/design_system_gate.test.ts` 新增 6 条强门禁断言：
     - **字号与字重门禁**：`styles.css` 禁止新增未绑定 `--fs-*` 的字号字面量与相对 `em`（Markdown 标题白名单除外），`font-weight` 仅允许 `400 | 500 | 600 | 700 | inherit | normal`；
     - **圆角门禁**：`border-radius` 仅允许 `0 | 50% | inherit | var(--r-*)` 及其组合；
     - **整数像素门禁**：禁止任何 `\d+\.5px`（含 `1.5px / 2.5px / 4.5px`）出现在边框、圆角、阴影或字号（`--fs: 13.5px` 根字号白名单除外）；
     - **原生控件门禁**：`src/**/*.tsx` 禁止出现裸 `<select\b`；
     - **内联样式门禁**：`src/**/*.tsx` 的 `style={{}}` 仅允许动态 CSS 变量（`--*`）、定位几何（`left/top/width/height/transform`）与 `maskImage`，禁止静态 `margin* / padding* / gap / fontSize / borderRadius`；
     - **动效令牌门禁**：`transition` 与 `animation` 禁止裸写 `.14s / .15s / .16s / .2s / .35s` 或默认 `ease / ease-out`（循环呼吸与线性旋转白名单除外）。
- **涉及文件**：
  - `apps/desktop/tests/design_system_gate.test.ts`
  - `apps/desktop/tests/palette_contrast.test.ts`
- **验收标准（双主题截图对照）**：
  - `pnpm --dir apps/desktop test` 与 `pnpm --dir apps/desktop build` 100% 全绿零警告；故意注入任一违规字号、裸 `<select>` 或非标圆角时单测立即精确报出文件与行号；结合 P0-1~P0-5 基线双主题全屏截图归档为 P1 实施前置基线。

---

## 4. P1：逐页状态细节与排版密度调整（8 大界面 + 全局壳层）

> **P1 目标**：在 P0 统一令牌底座之上，逐页解决“排版松紧失衡、多层卡片套娃、空状态占地吵闹、双主按钮冲突、未缓存状态崩溃”等直接拉低质感的细节问题。

### P1-0 全局壳层（侧栏 `Sidebar` + 顶栏 `Toolbar`）密度与异常态精修

- **改前问题**：
  1. 侧栏一级导航 `.side .nav + .nav` 纵向间距 `6px`，7 个导航项占掉大量首屏高度，且与设置左栏 `.set-nav .nav + .nav`（`1px`）节奏割裂；
  2. 空状态分桶（如 `进行中` 无任务时显示 `.sec-empty`「暂无运行中的任务」）常驻展开占高，视觉噪音大；
  3. 进行中任务计时器 `clock()` 在异常跨天或系统休眠跨度大时输出 `8760:15:55` 长串数字（Windows 实测截图可见），把 `14px` 任务标题挤压截断至不足 8 个汉字；
  4. 侧栏底部空间切换器 `.space-sw` 与任务列表之间缺少底部渐隐过渡，滚动到底时文字生硬撞线。
- **改法**：
  1. 统一主侧栏与设置左栏导航节奏：`.nav` 行高 `30px`、项间距统一为 `2px`（`--sp-1`），分组标题（`团队协同` / `任务`）顶距 `16px`（`--sp-6`），首屏多释放约 `36px` 给高频任务列表；
  2. 任务分桶默认仅渲染**非空分桶**（当全部分桶均为空时展示单一简洁空引导）；
  3. 收敛 `src/time.ts` 中 `clock()` 显示上界：`< 1 小时` 显示 `mm:ss`，`1~24 小时` 显示 `Xh Ym`，`≥ 24 小时` 收敛为 `Xd Xh`（宽度恒 `≤ 48px`），确保任务标题至少保留 `180px+` 可读宽度；
  4. 顶栏 `.ctool` 右侧图标按钮间距统一 `4px`，次要元信息（设备 · 项目 `.crumb`）与主标题间以 `1px` 弱竖线或中点克制分隔，窄窗优先折叠 `.crumb` 保护操作区。
- **涉及文件**：
  - `apps/desktop/src/components/Sidebar.tsx`
  - `apps/desktop/src/components/Toolbar.tsx`
  - `apps/desktop/src/time.ts`
  - `apps/desktop/src/styles.css`
- **验收标准（双主题截图对照）**：
  - 采集 Windows `1440×900` 与 `1120×760` 浅/深双主题侧栏对照截图：一级导航与设置左栏行高/间距完全同构，空分桶零冗余占位，跨天长任务时间标签紧凑不挤占标题，当前选中导航与选中任务行的 `--bg-rail-selected` + `1px` 内描边在深浅主题下均清晰锚定。

---

### P1-1 新任务页（`NewTaskPage` + `OnboardingWizard` + `KbContextBill`）

- **改前问题**：
  1. Hero 标题 `要在 [项目下拉] 里做什么？` 中的 `.hero .select` 采用半圆角顶部 + `1.5px` 灰底线，浅色下像断裂的下划线输入框，项目徽标（`本地` / `团队`）在 `24px` 大字号旁基线偏高；
  2. 副行机器与状态指示 `D:\Work\pay-gateway · ● Codex 检测中` 在探活完成前后的文字宽度变化会引起整行轻微水平抖动；
  3. 输入舱 `.nt-card` 底栏（`.nt-bar`）左侧 `Attach + AgentPicker + ModelPicker` 与右侧 `高级 > + 发送圆钮` 的控件高度混用 `26px / 28px / 30px`；
  4. 展开「高级」面板（`.nt-adv-panel`）后，外层灰卡包着内层 `KbContextBill` 灰卡，形成双层边框叠压。
- **改法**：
  1. 重塑 `.hero .select` 为精致内嵌胶囊触发器：`height: 34px; padding: 0 10px; border-radius: var(--r-md); background: var(--fill-hover); box-shadow: inset 0 0 0 1px var(--border-subtle)`（悬停升至 `--fill-subtle` + `--border-strong`），内部 `本地 / 团队` 徽标与项目名垂直中线对齐；
  2. 副信息行 `.nt-mach` 为探活状态槽设定稳定最小宽度与单行截断，就绪后以克制的 `--light-running` `6px` 圆点 + Agent 名呈现，正常就绪态隐藏多余说明字；
  3. 统一输入舱底栏 `.nt-bar` 全部选择器与触发器高度为 `28px`（发送圆钮维持 `30×30px` 视觉重心），内边距对齐 `8px 12px`；
  4. 拍平 `.nt-adv-panel` 与 `KbContextBill` 双层容器：高级面板展开时作为单一 `--bg-surface` 卡片承载工作区模式芯片与上下文账单明细，去除内层重复外框。
- **涉及文件**：
  - `apps/desktop/src/pages/NewTaskPage.tsx`
  - `apps/desktop/src/components/ReadyLine.tsx`
  - `apps/desktop/src/components/KbContextBill.tsx`
  - `apps/desktop/src/components/OnboardingWizard.tsx`
  - `apps/desktop/src/styles.css`
- **验收标准（双主题截图对照）**：
  - 采集 **新任务默认态、展开高级上下文账单态、首次使用三步向导态** 的浅/深双主题截图：Hero 项目选择器边框闭合干净，输入舱在浅色白底画布上凭借 `--shadow-lift` 稳固浮起，底栏左中右控件严格共线，高级面板展开后仅有单层清晰卡片边界。

---

### P1-2 任务详情页（`TaskPage` + `SessionInfo` + `TaskChecklist` + `DriftWidgets`）

- **改前问题**：
  1. **Hooks 顺序崩溃 Bug**：`TaskPage.tsx:322` 在 `!detail || !session` 时提前返回 `<Loading />`，而第 `385` 行调用了 `useMemo`（计算 `dockedChecklist`）；只要用户点击一个尚未预加载进 `store.details` 的任务，首次渲染走 `L322` 返回、异步加载完成后二次渲染执行到 `L385`，React 19 立即抛出 `Rendered more hooks than during the previous render` 触发整页崩溃兜底；
  2. **右侧会话信息栏悬空散乱**：对照 [task-analysis.png](assets/task-analysis.png)，`.sidepanel.session-info` 去除了左边框与面板底色，3 张 `15px` 圆角灰卡片悬在画布右半边，既浪费水平间距又与「改动面板 / 后台任务面板」的固定分栏结构不一致；
  3. **顶部双栏叠压**：未关联需求时 `.drift-bar` 仍常驻占满一行（`尚未关联需求与验收标准，关联后可在提交前自动检查改动是否偏离` + 两个按钮），压低对话可视区；
  4. **会话流与汇总卡冗余**：`SessionSummary` 在 Token 尚未上报时仍渲染 4 个大号 `—` 空白指标块；偏离检测报告弹窗（[requirement-drift.png](assets/requirement-drift.png)）正文与底栏同时存在两个实底蓝 `.btn.primary` 主按钮。
- **改法**：
  1. **修复 Hooks 顺序并升级会话骨架态**：将 `TaskPage.tsx` 中 `dockedChecklist` 等全部 `useMemo / useEffect / useCallback` 移至 `if (!detail || !session)` 守卫之前；加载期间不再显示居中孤立小转圈，改为与真实布局同宽的会话流轻量骨架屏；
  2. **统一右侧边栏（`SessionInfo` / `JobsPanel` / `HighlightsPanel` / `Changes`）壳层**：统一使用带 `border-left: 1px solid var(--border-subtle)` 与 `--bg-surface`（或浅微沉底）的完整侧分栏结构，内部信息分组以细分隔线平铺代替三张悬浮小卡片，与 Hermesh 右侧检查器（Inspector）质感对齐；
  3. **收敛需求关联条 `.drift-bar`**：未关联需求时收起常驻次级通栏，将「关联需求 / 偏离检测」收入顶栏右侧或输入框上方轻量芯片；仅在**已关联需求**或**检出偏离告警**时展示 `32px` 紧凑单行状态条；
  4. **精简 `SessionSummary` 与审批/弹窗按钮层级**：当回合无 Token 上报时隐藏空白四宫格，仅保留单行紧凑耗时/改动摘要；`DriftWidgets` 报告弹窗底栏 `关闭` 改为常规次级按钮 `.btn`，全弹窗仅保留唯一主操作按钮 `.btn.primary`；底部停靠 `TaskChecklist` 最大宽度与 `.cmp` 输入舱严格同宽对齐（`calc(var(--conv-w) + 32px)`）。
- **涉及文件**：
  - `apps/desktop/src/pages/TaskPage.tsx`
  - `apps/desktop/src/components/SessionInfo.tsx`
  - `apps/desktop/src/components/SessionSummary.tsx`
  - `apps/desktop/src/components/TaskChecklist.tsx`
  - `apps/desktop/src/components/DriftWidgets.tsx`
  - `apps/desktop/src/styles.css`
- **验收标准（双主题截图对照）**：
  - 新增单元回归测试验证 `TaskPage` 从 `detail = undefined` 过渡到 `detail = loaded` 零异常渲染；
  - 采集 **任务详情（含工具折叠组 + 审批卡 + 停靠进度清单 + 右侧会话信息栏）、改动 Diff 分栏、偏离检测报告弹窗** 的浅/深双主题对照截图：右侧检查器分栏边界利落不悬空，顶栏干净无双栏拥挤，汇总卡无空值大白块，弹窗主按钮唯一明确。

---

### P1-3 概览页（`OverviewPage` + `LinkMap` + `Usage` + `Commits` + `Limits`）

- **改前问题**：
  1. 对照 [overview-notifications.png](assets/overview-notifications.png)，`进行中 / 异常与中断 / 最近完成` 列表行 `.lrow` 前导视觉元素不统一：`进行中` 用裸 `22px` AgentLogo、`异常与中断` 用 `22×22px` 圆角方块 `.tile`、`最近完成` 用 `18px` 裸绿勾，三组标题与副文案左边距微妙错位；
  2. 链路图 `.routes` 使用百分比绝对定位（`27% / 36% / 28%`），在 `1024px~1280px` 常见 Windows 笔记本视口或 `125%` DPI 下，中间设备名与右侧项目卡文字挤压过早截断；
  3. 概览模块间距 `gap: 34px` + `.ov-h { margin-bottom: -13px }` 负边距拼凑导致头部与首张卡片间距不稳；
  4. `Usage.tsx` 与 `Limits.tsx` 的 KPI 大字号达 `44px` / `38px`，柱状图使用未进令牌表的即兴 `color-mix(in srgb, var(--info-text) 46%, transparent)` 与紫色渐变，与整体克制工具风略显跳脱。
- **改法**：
  1. 统一概览列表行 `.lrow` 前导槽位为固定 **`24×24px` 居中图标容器**（圆角 `--r-sm`），高度由 `48px` 微调至紧凑精密的 `44px`，右侧操作按钮组固定 `gap: 8px` 右对齐；
  2. 去除 `.ov-h` 负外边距魔法值，`.ov` 纵向节奏统一为 `--sp-7`（`20px`）；重构 `LinkMap` 为 CSS Grid 三列弹性布局 + SVG 背景连线自适应锚点，保证节点最小可读宽度；
  3. 将 `Usage` / `Limits` 核心大数字字号收敛至 `30px` / `28px`（`font-weight: 700; tabular-nums`），柱状图普通柱与高亮柱改用 `palette.css` 受控序列色令牌（新增 `--chart-bar` / `--chart-bar-hover` / `--chart-bar-active`），移除散落 `color-mix`。
- **涉及文件**：
  - `apps/desktop/src/pages/OverviewPage.tsx`
  - `apps/desktop/src/overview/LinkMap.tsx`、`apps/desktop/src/overview/Usage.tsx`、`apps/desktop/src/overview/Limits.tsx`、`apps/desktop/src/overview/Commits.tsx`、`apps/desktop/src/overview/shared.tsx`
  - `apps/desktop/src/palette.css`、`apps/desktop/src/styles.css`
- **验收标准（双主题截图对照）**：
  - 采集 **概览-实时、概览-用量、概览-提交、概览-额度** 四个子视图在浅/深双主题下的对照截图：各列表标题左边缘处于同一垂直基准线，链路图在 `1280px` 视口下无文字挤爆，图表色彩克制清晰且双主题对比度达标。

---

### P1-4 协作胶囊页（`CapsulesPage` + `CapsuleCard`）去套娃与空态折叠

- **改前问题**：
  1. 对照 [capsules-pool.png](assets/capsules-pool.png)，胶囊详情弹窗内存在 **4 层套娃边框**（弹窗外框 → 源详情灰底块 → 结构化交接外框卡 → 5 个内嵌虚线框 → 蓝色恢复任务框）；
  2. 当结构化交接字段为空时，5 个 `.cap-handover-item.missing` 虚线框逐一渲染 `发起方未写`，浪费近 `180px` 纵向高度且毫无信息量；
  3. 头部元数据条同时出现同义状态胶囊（如飞书侧 `进行中` 与胶囊侧 `处理中` 漏网情况，或类别/项目/来源/状态/时间/按钮挤成两行高低不齐的标签墙），`复制 Markdown` 按钮单独占一行；
  4. 弹窗底部 4 个状态流转按钮与底部评论回复输入框直接上下贴合在滚动区末尾，长胶囊需滚到底才能看到操作与回复框；且 `CapsulesPage.tsx` 含 **27 处内联 `style={{}}`**。
- **改法**：
  1. **拍平详情弹窗层级**：源详情正文直接排布在弹窗画布上配左细引用线或单层轻底块；将 `复制 Markdown` 与 `打开飞书原文` 合并至头部右侧紧凑工具组；
  2. **空交接字段智能折叠**：当结构化交接 4 字段全空时，不渲染 5 个空虚线框，仅以单行 `28px` 弱提示「未附带结构化交接字段」呈现；部分填写时仅渲染已填字段卡，彻底消灭“满屏发起方未写”；
  3. **固定弹窗底部操作与回复舱**：将评论回复框与状态动作区固定于 `.dialog-f` 分隔线下方，按「左侧次要/危险动作（`释放回池`、`取消/停止`）+ 右侧唯一主动作（`认领并开工` 或 `标记完成`）」标准桌面对话框范式排布；
  4. 统一胶囊列表卡 `.capsule-card` 徽标高度为 `20px`（`--fs-xs`），清理 `CapsulesPage.tsx` 与 `CapsuleCard.tsx` 全部 32 处静态内联样式。
- **涉及文件**：
  - `apps/desktop/src/pages/CapsulesPage.tsx`
  - `apps/desktop/src/components/CapsuleCard.tsx`
  - `apps/desktop/src/styles.css`
- **验收标准（双主题截图对照）**：
  - 采集 **协作胶囊列表（待认领池/处理中）与胶囊详情弹窗（全空交接字段 vs 完整交接字段）** 浅/深双主题对照截图：无交接字段的胶囊弹窗首屏高度缩减 `≥ 30%`、零虚线空盒，头部无重复状态标签，操作按钮主次分明且固定在底栏。

---

### P1-5 项目知识库页（`DocsPage` + `KbQaPanel` + `KbHealthPanel`）筛选减负

- **改前问题**：
  1. 左栏导航头部 `.kb-top` + `.kb-group` 同时常驻展示：搜索框（`28px`）+ 环境切换（`28px`）+ 作用域下拉（`28px`）+ 7 个分类横滚下划线页签 `.ftabs`（`30px`）+ 3 个属性复选框 `.kb-attrs`（`24px`）+ 分组方式分段器 `.kb-group`（`34px`），纵向堆叠达 `180~200px`，严重挤压下方文档树，视觉上满是零碎小按钮；
  2. 正文区顶部路径面包屑 `.kb-h`、保鲜状态行 `.kb-ok` / 过期告警 `.kb-stale` 与 Markdown 一级标题间距松散（`margin-bottom: 21px`），阅读首屏有效正文偏少；
  3. 三栏同开（左树 + 正文 + 右侧「问知识库」）时，右栏 `.kbqa-agentbar` 与底部引用文档区 `.kbqa-att` 占高偏大。
- **改法**：
  1. **左栏头部折叠瘦身（高度压至 `≤ 112px`）**：保留「搜索框（右侧内嵌筛选漏斗图标按钮）+ 分类横滚页签 `.ftabs`」两行核心高频入口；将低频的「属性筛选（必读/待更新/只检索）、目录范围与按类型/目录/模块分组」收纳进筛选漏斗弹出面板（有激活过滤条件时漏斗按钮亮 `--accent-subtle` 计数角标，下方单行展示已激活过滤芯片可一键叉掉）；
  2. **正文元信息条合一**：将文档路径、策略徽标与代码保鲜状态整合为标题上方单行紧凑元信息栏（仅在 `stale` 待更新时展开紧凑操作横幅），正文容器内边距规范为 `20px 32px 48px`；
  3. **紧凑化「问知识库」面板**：将 Agent/模型选择下沉至问答输入框底栏（与主会话输入舱 `.cmp-bar` 交互范式完全一致！），省去顶部独立 `.kbqa-agentbar` 通栏。
- **涉及文件**：
  - `apps/desktop/src/pages/DocsPage.tsx`
  - `apps/desktop/src/components/KbQaPanel.tsx`
  - `apps/desktop/src/components/KbHealthPanel.tsx`
  - `apps/desktop/src/components/ProjectHistoryPanel.tsx`
  - `apps/desktop/src/styles.css`
- **验收标准（双主题截图对照）**：
  - 采集 **项目知识库三栏同开态（文档树 + 过期文档正文 + 问知识库抽屉）与健康度视图** 浅/深双主题对照截图：左栏筛选头部清爽仅两行、文档树可视条目数增加 `≥ 35%`，「问知识库」输入舱与主派活输入舱操作位置一致。

---

### P1-6 团队管理页（`TeamPage` + `StoreSection` + `TeamStoragePanel`）结构规整

- **改前问题**：
  1. `TeamPage.tsx`（3,620 行）与 `TeamStoragePanel.tsx` 共堆积 **42 处静态内联样式**，卡片内边距混用 `10px / 12px / 14px / 16px / 18px / 20px`；
  2. 项目列表项 `.team-proj-adv` 采用粗糙的 `1px dashed` 虚线顶边与伪元素文字字符 `"▸ "` / `"▾ "`，与全站 SVG 线性图标体系格格不入；
  3. 已连接态顶部团队状态栏、项目列表、邀请码创建器与成员通讯录连续纵向平铺，信息块边界权重雷同，管理员难以快速扫视重点；
  4. 飞书字段映射表（`TeamPage.tsx:3550`）硬写内联 `gridTemplateColumns: "110px 110px 1fr auto auto"`，窄窗下易挤压变形。
- **改法**：
  1. 清零 `TeamPage.tsx`、`TeamStoragePanel.tsx`、`TeamBackup.tsx`、`HubMigrationWizard.tsx` 全部静态内联样式，统一沉淀至 `styles.css` 团队语义类；
  2. 将 `.team-proj-adv` 虚线与字符伪元素替换为标准 `<Icon name="chevron" size={12} />` 旋转折叠行（复用 `.border-subtle` 实线与 `--fill-hover` 悬停底）；
  3. 规范成员通讯录 `.contact` 与邀请码行 `.team-inv-item` 为固定栅格列对齐（头像+姓名角色列 / 飞书绑定与在线状态列 / 右侧紧凑操作菜单或双按钮组，低频危险操作如“永久注销账号/强制下线”统一收入行尾 `···` `<Menu>`，避免每行平铺 4~5 个红灰小按钮造成视觉杂乱）；
  4. 飞书字段映射行改用响应式 CSS Grid 类，在 `< 760px` 下自动折为双行卡片。
- **涉及文件**：
  - `apps/desktop/src/pages/TeamPage.tsx`、`apps/desktop/src/pages/StoreSection.tsx`、`apps/desktop/src/pages/TeamBackup.tsx`
  - `apps/desktop/src/components/TeamStoragePanel.tsx`、`apps/desktop/src/components/HubMigrationWizard.tsx`、`apps/desktop/src/components/ChangeHubUrlDialog.tsx`
  - `apps/desktop/src/styles.css`
- **验收标准（双主题截图对照）**：
  - 采集 **团队未连接三模式选择页、已连接团队管理页（项目 + 邀请码 + 通讯录）、共享中心页** 浅/深双主题对照截图：成员行操作区清爽收敛（每行常驻按钮 `≤ 2` 个 + `···` 更多菜单），无虚线套娃与字符三角箭头，各卡片边距严丝合缝。

---

### P1-7 设置页（`SettingsPage` + `AgentsSection` + `ConnectorsSection` + `EnvCheckPage`）表单对齐

- **改前问题**：
  1. 设置表单行 `.fr` 内控件高度参差：紧凑下拉 `.fr-v .select:not(.block)` 高 `26px`（底 `--bg-control`），按钮 `.btn.small` 高 `26px` / `.btn` 高 `28px`，文本输入框 `.input` 高 `32px`（固定宽 `210px`），开关 `.switch` 高 `20px`；同一分组卡 `.fg-card` 视觉节奏散乱；
  2. 分组行分隔线 `.fr + .fr::before` 误用背景凹槽色 `border-top: 1px solid var(--bg-control)`（L1553），而非边框令牌 `--border-subtle`；
  3. `AgentsSection.tsx` 在 Agent 详情与规则冲突面板中层层嵌套 `.fg-card` → `.agent-detail-block` → `.agent-probe-panel` → `.probe-stage` / `.probe-diag-row`，且保留了 4 处原生 `<select>`。
- **改法**：
  1. 统一设置表单行 `.fr` 右侧控件基准高度：下拉 `.fr-v .select` 与常规操作按钮统一为 **`28px`**（块级单行文本输入 `.input` 为 **`30px`**，标准宽度提升至 `240px`），行间分隔线全部修正为 `1px solid var(--border-subtle)`（同步修正 `.menu hr` 与 `.shortcut-row` 中误用 `--bg-control` 作边框线的规则）；
  2. 外观主题选择卡 `.looks` 增加选中态底部单选圆点或微高光描边过渡，使 Windows 深浅切换预览更精致；
  3. 简化 `AgentsSection` 详情层次：正常就绪的 Agent 默认折叠分阶段探活细节（仅展示单行绿色就绪摘要 + `重新检测` 按钮），仅在探活运行中或失败时自动展开 3 阶段诊断卡，大幅降低日常浏览复杂度。
- **涉及文件**：
  - `apps/desktop/src/pages/SettingsPage.tsx`
  - `apps/desktop/src/pages/AgentsSection.tsx`
  - `apps/desktop/src/pages/ConnectorsSection.tsx`
  - `apps/desktop/src/pages/EnvCheckPage.tsx`
  - `apps/desktop/src/components/AgentProbeView.tsx`
  - `apps/desktop/src/styles.css`
- **验收标准（双主题截图对照）**：
  - 采集 **设置 → 外观与常规、设置 → Agent 列表与详情、设置 → 数据目录、设置 → 连接器** 浅/深双主题对照截图：所有表单行分隔线均使用 `--border-subtle`，右侧控件高度对齐规整，Agent 详情就绪态清爽不堆叠多层子卡。

---

### P1-8 飞书向导（设置 → 飞书绑定 5 步流水线 + 必做清单 + `FeishuPage`）降噪合流

- **改前问题**：
  1. **5 步卡片严重挤扁截断**：设置右栏 `.set-form` 限宽 `640px`，而 `FeishuPipeline` 的 `.fp-steps` 在其中强排 `repeat(5, minmax(0, 1fr))` 5 列卡片，每格仅宽 `~114px`，Windows `13.5px` 下步骤标题（如 `1 创建/连接应用`、`3 自动体检`、`5 验证双向回执`）与状态副文案全部截断为省略号；
  2. **同源错误三重轰炸**：当应用「可用范围」未开放（如错误码 `230013`）时，`FeishuPipeline` 渲染一张告警修复卡，`FeishuBindGuide` 紧接着又渲染一张大号红色 `.feishu-scope-alert` 告警框，下方再挂一张 `.feishu-next-card` 必做步骤清单——同一修复链接在 `500px` 高度内重复出现 3 次；
  3. **飞书文档页（`FeishuPage`）筛选叠压**：右栏顶部同时有子表横条 `.feishu-subbar` 与类型/状态过滤条 `.feishu-filters` 两排胶囊，左栏绑定卡内状态信息拥挤。
- **改法**：
  1. **重构 5 步流水线布局**：将 `.fp-steps` 由挤扁的 5 等分小方卡升级为**带连接线的水平紧凑步进条（Horizontal Stepper Bar）**——每步以「圆标序号/对勾 + 短标题（2~4 字）」横排串联，当前激活步或异常步在下方单一共享详情槽（`.fp-stage-panel`）展开完整说明与操作按钮，彻底消除 5 列窄卡文字截断；同时允许飞书绑定设置页 `.set-form` 放宽至 `720px`；
  2. **合并重复可用范围告警（单一真相源）**：当 `FeishuPipeline` 已挂载并展示体检异常修复项时，`FeishuBindGuide` 自动抑制顶部的重复 `.feishu-scope-alert` 红框，并将必做配置清单整合为流水线第 3/4 步的内联核对项，使整个飞书绑定向导从“三块散装组件拼接”收敛为**单一连贯向导卡**；
  3. **精简 `FeishuPage` 双排筛选栏**：当左侧树已支持点选具体子表时，右侧顶栏不再重复渲染相同子表的 `.feishu-subbar` 胶囊行，仅保留单行「类型筛选芯片 + 状态切换 + 右侧搜索框」（高度由 `~88px` 降至 `44px`）。
- **涉及文件**：
  - `apps/desktop/src/components/FeishuPipeline.tsx`
  - `apps/desktop/src/components/FeishuBindGuide.tsx`
  - `apps/desktop/src/pages/FeishuSection.tsx`、`apps/desktop/src/pages/FeishuBotSection.tsx`、`apps/desktop/src/pages/TeamFeishuSection.tsx`、`apps/desktop/src/pages/FeishuPage.tsx`
  - `apps/desktop/src/styles.css`
- **验收标准（双主题截图对照）**：
  - 采集 **设置 → 飞书绑定（个人版扫码态 + 团队版已连接含 `230013` 体检异常态）与飞书文档待处理页** 浅/深双主题对照截图：5 步向导步骤名 100% 完整显示零省略号，可用范围异常仅在单一焦点修复区清晰提示一次，飞书文档右栏仅单行清爽过滤条。

---

## 5. P2：统一动效曲线与过渡

> **P2 目标**：建立如 Hermesh 原生客户端般克制、跟手、无跳帧的微动效秩序——“快入快出、阻尼一致、高度平滑、尊重无障碍”。

### P2-1 动效曲线与时长令牌收口（清零隐式 `ease` 与十档散落时长）

- **改前问题**：`styles.css` 顶层虽定义了 `--ease: cubic-bezier(.2,0,0,1)` 与 `--t-fast(.12s) / --t-mid(.18s) / --t-slow(.28s)`，但全站 41 种 `transition` 声明中有 **35+ 处仅写了时长而漏写缓动函数**（如 `transition: background var(--t-fast), box-shadow var(--t-fast)`，实际回退到了浏览器生硬的默认 `ease`），另有 20+ 处硬编码 `.14s / .15s / .16s / .2s / .24s / .26s / .35s` 与 `ease / ease-out / ease-in-out`。
- **改法**：
  1. 完善 `styles.css` 顶层动效令牌表（全部使用毫秒或统一秒制）：
     - `--ease-standard: cubic-bezier(0.2, 0, 0, 1)`（兼容别名 `--ease`，用于常规状态切换与位移展开）
     - `--ease-out: cubic-bezier(0.16, 1, 0.3, 1)`（用于浮层、弹窗、抽屉轻快减速入场）
     - `--ease-in: cubic-bezier(0.4, 0, 1, 1)`（用于浮层与弹窗快速干净退场）
     - `--t-press: 80ms`（`:active` 按下瞬时响应）
     - `--t-fast: 120ms`（悬停、选中、颜色/描边/焦点环切换）
     - `--t-mid: 180ms`（下拉菜单、悬浮卡、折叠手风琴、进度条步进）
     - `--t-slow: 240ms`（模态弹窗、侧抽屉、窄屏抽屉侧栏）
  2. 全量补齐 `styles.css` 所有 `transition` 的缓动曲线引用（如 `background var(--t-fast) var(--ease-standard)`），清零全部非令牌时长与裸 `ease / ease-out`；严禁任何选择器使用 `transition: all`。
- **涉及文件**：
  - `apps/desktop/src/styles.css`
  - `docs/design-system.md`
  - `apps/desktop/tests/design_system_gate.test.ts`
- **验收标准（双主题截图对照）**：
  - `design_system_gate.test.ts` 动效令牌扫描 0 违规；在浅/深双主题下录制/连拍按钮按下（`80ms`）→ 释放悬停（`120ms`）→ 开关滑动（`180ms`）帧序列，深浅主题过渡色无中间发灰帧。

---

### P2-2 模态弹窗、浮层菜单、通知中心与侧抽屉进出场双向过渡

- **改前问题**：现行 `Dialog.tsx`、`Menu.tsx`、`NotificationCenter.tsx`、`SearchPanel.tsx` 与提交详情侧抽屉 `.cp` 均采用纯条件渲染 `{open && <Dialog />}`：打开时有 `@keyframes sheet / pop` 入场动画，但**关闭时 DOM 在 0ms 内直接卸载闪退**，背景毛玻璃遮罩 `.scrim` 瞬间消失，在 Windows 高刷屏上产生明显的视觉“断片感”。
- **改法**：
  1. 引入轻量级零依赖退场过渡钩子 `usePresence(open, exitMs = 140)`（放在新增或现有通用 UI 工具模块，如 `src/components/Dialog.tsx` 同层复用）：当 `open` 由 `true → false` 时赋予 `data-closing="true"` 状态，保持挂载 `140ms`（`--t-fast` 略放宽）执行退场动画后再卸载（`prefers-reduced-motion: reduce` 时 `exitMs = 0` 立即卸载）；
  2. 统一进出场视觉曲线：
     - **居中模态窗（`.dialog` / `.sp`）**：入场 `220ms var(--ease-out)`（`opacity: 0 → 1; transform: translateY(6px) scale(0.985) → none`），退场 `140ms var(--ease-in)`（`opacity: 1 → 0; transform: scale(0.985)`），遮罩 `.scrim` 同步淡入淡出；
     - **锚定浮层（`.menu` / `.notif-pop` / `.thc` / `.kbqa-picker`）**：按弹出方向自动设置 `transform-origin`（上弹 `bottom` / 下弹 `top`），入场 `150ms var(--ease-out)`（`opacity: 0 → 1; scale(0.97) → 1`），退场 `100ms var(--ease-in)`（`opacity: 1 → 0; scale(0.98)`）；
     - **侧滑抽屉（`.cp` / 窄屏 `.kbqa` / `.side.peek`）**：入场 `220ms var(--ease-out)` 水平滑入，退场 `160ms var(--ease-in)` 水平滑出。
- **涉及文件**：
  - `apps/desktop/src/components/Dialog.tsx`
  - `apps/desktop/src/components/Menu.tsx`
  - `apps/desktop/src/components/NotificationCenter.tsx`
  - `apps/desktop/src/components/SearchPanel.tsx`
  - `apps/desktop/src/pages/GitPage.tsx`、`apps/desktop/src/pages/DocsPage.tsx`
  - `apps/desktop/src/styles.css`
- **验收标准（双主题截图对照）**：
  - 采集浅/深双主题下 `Dialog`、`Menu`、`NotificationCenter`、`SearchPanel` 的打开态与关闭过渡中点帧截图（并确保既有 Vitest 点击关闭单测兼容无挂起）：遮罩与面板平滑退场无白闪/黑闪，焦点正确归还触发按钮。

---

### P2-3 手风琴与折叠面板平滑高度过渡（消除布局瞬跳）

- **改前问题**：新任务页「高级」面板 `.nt-adv-panel`、上下文账单 `KbContextBill` 展开体 `.kb-bill-body`、停靠进度清单 `.tcheck-body`、会话工具调用组 `.tgroup-b`、项目历史展开详情 `.hist-detail` 以及 Agent 高级配置抽屉目前全部通过 `{open && <div>...</div>}` 直接增删节点，点击展开/收起时下方输入框或列表瞬间跳动数十至数百像素，且部分折叠箭头旋转角度（`0deg→90deg` vs `-90deg→0deg` vs `0deg→180deg`）全站不统一。
- **改法**：
  1. 建立标准纯 CSS 零测高折叠容器模式 `.collapse-grid`：
     - 外层 `display: grid; grid-template-rows: 0fr; opacity: 0; transition: grid-template-rows var(--t-mid) var(--ease-standard), opacity var(--t-fast) var(--ease-standard);`
     - 展开态 `.collapse-grid.is-open { grid-template-rows: 1fr; opacity: 1; }`
     - 内层 `.collapse-inner { min-height: 0; overflow: hidden; }`（关闭时同步加 `inert` 或 `visibility: hidden` 防止 Tab 误入隐藏控件）；
  2. 将 `KbContextBill`、`NewTaskPage` 高级区、`TaskChecklist`、`ProjectHistoryPanel` 详情行、`AgentsSection` 未安装列表与高级区接入平滑折叠模式；
  3. 统一全站折叠箭头（`.chev`）旋转语义：**横向树/分组折叠**统一「收起向右 `0deg` → 展开向下 `90deg`」；**下拉面板/底部抽屉折叠**统一「收起向下 `0deg` → 展开向上 `180deg`」，过渡统一 `transform var(--t-mid) var(--ease-standard)`。
- **涉及文件**：
  - `apps/desktop/src/components/KbContextBill.tsx`
  - `apps/desktop/src/components/TaskChecklist.tsx`
  - `apps/desktop/src/components/ProjectHistoryPanel.tsx`
  - `apps/desktop/src/pages/NewTaskPage.tsx`、`apps/desktop/src/pages/TaskPage.tsx`、`apps/desktop/src/pages/AgentsSection.tsx`
  - `apps/desktop/src/styles.css`
- **验收标准（双主题截图对照）**：
  - 采集 **新任务上下文账单、任务详情停靠进度清单、设置 Agent 未安装折叠组** 在浅/深双主题下的收起态与展开态对照截图：展开/收起帧率稳定 60fps、周围卡片无突变闪烁，所有折叠箭头朝向规律统一，收起态内部按钮不可被键盘 Tab 误聚焦。

---

### P2-4 页面/子页签切换微淡入与骨架屏加载过渡

- **改前问题**：
  1. 侧栏切换一级页面（如「概览 ↔ 协作胶囊 ↔ 项目知识库 ↔ 设置」）或设置页切换子分类（`.set-body key={pane}`）、概览页切换「实时 / 用量 / 提交 / 额度」时，整个主内容区 0ms 硬切；
  2. 异步拉取 Hub 数据（胶囊列表、团队成员、知识库健康度、任务详情）期间，部分页面空白闪烁后再突然撑开，或仅渲染单行文字 `加载中…`，视觉衔接生硬。
- **改法**：
  1. 为主内容切换容器（`.page` 首帧、`.set-form` 子面板切换、概览四视图切换）添加极克制的 **`120ms` 纯透明度 + `2px` 微上浮入场**（`@keyframes view-in { from { opacity: 0; transform: translateY(2px); } to { opacity: 1; transform: none; } }`），既赋予顺滑呼吸感又绝不拖慢高频工具操作；
  2. 在 `components/Status.tsx` 补齐通用双主题骨架屏原子组件 `<SkeletonRow />` / `<SkeletonCard />`（使用 `--fill-hover` 底 + 极柔和 `--fill-subtle` 扫光，深色下不刺眼），仅在异步请求超过 `150ms` 延迟阈值时显现（避免本机极快 SQLite 查询闪一下骨架屏），数据就绪后 `120ms` 淡入替换。
- **涉及文件**：
  - `apps/desktop/src/components/Status.tsx`
  - `apps/desktop/src/pages/TaskPage.tsx`、`apps/desktop/src/pages/CapsulesPage.tsx`、`apps/desktop/src/pages/OverviewPage.tsx`、`apps/desktop/src/pages/TeamPage.tsx`、`apps/desktop/src/pages/SettingsPage.tsx`
  - `apps/desktop/src/styles.css`
- **验收标准（双主题截图对照）**：
  - 采集 **任务详情、胶囊列表、团队管理** 在模拟 `300ms` 网络延迟下的浅/深双主题骨架态截图与加载完成态截图：骨架占位块与真实卡片几何尺寸一致（零 CLS 布局偏移），本机 `< 150ms` 快查询零闪烁。

---

### P2-5 Windows WebView2 合成层性能护栏与无障碍降级闭环

- **改前问题**：
  1. Windows 办公笔记本（尤其集显 + 双屏/高分屏场景）在同时叠加多层 `backdrop-filter: blur(20px)`（顶栏 `.ctool` + 模态遮罩 `.scrim blur(14px)` + 浮层）及多处 `background-clip: text` 跑马灯（侧栏多任务同时运行 + 会话流 `.shimmer`）时易引发 GPU 合成掉帧；
  2. 进度条（`.lim-ticks u`、`.tcheck-bar-fill`、`.storage-bar-fill`、`.kb-prog-bar i`）当前对 `width` 做过渡触发布局重排（Layout Thrashing）。
- **改法**：
  1. **合成层减负**：当 `.scrim` 模态遮罩打开时，主区底层暂停非可见循环动画；将模态遮罩毛玻璃半径从昂贵的 `blur(14px)` 优化为高帧率 `blur(6px)`（深浅遮罩色微调保持同等背景退后感）；
  2. **进度条零重排动画**：所有水平进度条（`.tcheck-bar-fill`、`.kb-prog-bar i`、`.update-prog > i`、`.storage-bar-fill`）改用 `width: 100%; transform-origin: left center; transform: scaleX(var(--p, 0)); transition: transform var(--t-mid) var(--ease-standard)`，全程仅走 GPU 合成层；
  3. **无障碍双媒体查询全覆盖验证**：确保 `@media (prefers-reduced-motion: reduce)` 下所有 `view-in`、`collapse-grid`、`usePresence` 退场延迟及循环脉冲立即归零；`@media (prefers-reduced-transparency: reduce)` 下所有毛玻璃表面无缝切换为不透明 `--bg-popover / --bg-canvas`。
- **涉及文件**：
  - `apps/desktop/src/styles.css`
  - `apps/desktop/src/components/TaskChecklist.tsx`、`apps/desktop/src/components/UpdateBanner.tsx`、`apps/desktop/src/components/TeamStoragePanel.tsx`
  - `apps/desktop/tests/design_system_gate.test.ts`
- **验收标准（双主题截图对照）**：
  - 采集开启与关闭 `prefers-reduced-transparency` / `prefers-reduced-motion` 时的 **弹窗叠加态、顶栏吸顶滚动态、多进度条运行态** 浅/深双主题对照截图：视觉层次清晰不糊底，Chrome DevTools Performance 面板录制弹窗开关与折叠展开过程 **Layout 重排耗时 `< 2ms/帧`、全程无长任务掉帧**。

---

## 6. 分期交付路线与双主题截图验收总矩阵

### 6.1 三期交付边界与预期质感跃升

| 期次 | 核心交付物 | 预计改动面 | 阶段目标评分 | 风险与回滚边界 |
| --- | --- | --- | :---: | --- |
| **P0 设计令牌收敛** | 间距/字号/字重/圆角/阴影五套令牌落地、按钮 `8px` 工具风圆角统一、11 处原生 `<select>` 替换、187 处 TSX 内联魔数样式清理、`design_system_gate.test.ts` v2 门禁 | 纯前端样式、`<Select>` 复用与静态门禁测试，**零 Rust / Hub 接口改动** | **6.5 → 7.8** | 纯 UI 令牌与原子组件层，按子项独立提交，可单提交 `git revert` |
| **P1 逐页密度与状态精修** | 修复 `TaskPage` Hooks 崩溃、侧栏/顶栏节奏统一、任务详情右侧检查器分栏化、胶囊弹窗去套娃与空字段折叠、知识库左栏筛选折叠、飞书 5 步流水线水平步进条化与重复告警合并 | `apps/desktop/src/pages/*` 与 `components/*` 视图结构精简，**零数据库迁移与协议变更** | **7.8 → 8.6** | 保持既有 `data-testid` 与 ARIA 语义契约不变，76+ 份现有 Vitest UI 单测全绿 |
| **P2 统一动效曲线与过渡** | 动效曲线/时长令牌统一、`usePresence` 弹窗/浮层双向进出场、`grid-template-rows` 平滑手风琴、轻量视图切换淡入与延迟骨架屏、GPU `scaleX` 进度条与无障碍降级 | `styles.css` 动效层与浮层/折叠容器包装，**零业务逻辑变更** | **8.6 → 9.0+** | `prefers-reduced-motion: reduce` 一键退回零动画稳态，兼容低配 Windows 集显办公机 |

### 6.2 八大核心界面双主题（Light × Dark）截图验收清单

每期合入前，统一在 **Windows 渲染配置**（`data-os="windows"`、`1440×900` 标准桌面视口 + `1280×800` / `125%` 缩放视口）下输出 **浅色（Light）** 与 **深色（Dark）** 成对截图逐项核验：

| 编号 | 必检界面 | 关键截图状态点 | 双主题合格硬指标 |
| --- | --- | --- | --- |
| **S01** | **新任务页** | 默认居中态 + 高级上下文账单展开态 + 首次三步向导态 | Hero 项目选择器边框完整闭合；浅色输入舱微投影清晰浮起；底栏控件同高共线；高级区单层卡片无套娃。 |
| **S02** | **任务详情页** | 未缓存首次点入骨架态 + 审批/进度清单停靠态 + 右侧会话信息栏 + 改动 Diff 栏 + 偏离弹窗 | 首次点入零崩溃；右侧检查器带分栏线不悬空；无空值 Token 四宫格；停靠清单与输入舱等宽；弹窗仅单一主按钮。 |
| **S03** | **概览页** | 实时链路拓扑与分桶列表 + 用量图表 + 提交列表 + 额度卡 + 通知浮层 | 列表前导图标槽位 `24px` 统一左对齐；链路图 `1280px` 零挤爆；大数字收敛至 `28~30px`；图表零散落即兴混色。 |
| **S04** | **协作胶囊页** | 待认领池列表 + 详情弹窗（空交接字段态 & 完整交接态） | 空交接字段自动折叠为单行（无 5 个虚线空框）；无同义重复状态胶囊；底部操作按钮主次分区并固定于底栏。 |
| **S05** | **项目知识库页** | 三栏同开态（左树 + 待更新正文 + 右侧问知识库）+ 筛选漏斗浮层 + 健康度页 | 左栏头部压缩至 2 行（`≤ 112px`）；正文元数据与标题呼吸紧凑；问知识库 Agent 选择器沉入输入框底栏。 |
| **S06** | **团队管理页** | 未连接三模式选择卡 + 已连接项目/邀请码/成员通讯录 + 共享中心 | 无 `650` 非标字重；无虚线与字符箭头 `"▸"`；成员行低频危险动作收入 `···` 菜单；零静态内联样式。 |
| **S07** | **设置页** | 外观与常规 + Agent 列表及详情页 + 数据目录 + 连接器 | 左栏导航与主侧栏行高间距一致；表单行分隔线统一 `--border-subtle`；下拉全部为自定义双主题 `<Select>`；就绪 Agent 默认折叠探活子卡。 |
| **S08** | **飞书向导** | 设置 → 飞书绑定（个人扫码态 + 团队 5 步流水线含 `230013` 异常态）+ 飞书文档页 | 5 步水平步进条标题完整零截断；可用范围异常仅单一焦点修复卡（无三重告警堆叠）；飞书文档右栏单行紧凑筛选。 |
