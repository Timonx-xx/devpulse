---
category: decision
search_only: true
tags: ["飞书分流", "群聊提单", "待认领池", "卡片按钮闭环", "权限矩阵", "多维表回写", "原位更新"]
covers:
  - "crates/devpulse-feishu/src/card.rs"
  - "crates/devpulse-feishu/src/ws.rs"
  - "crates/devpulse-feishu/src/api.rs"
  - "crates/devpulse-feishu/src/parser.rs"
  - "crates/devpulse-feishu/src/lib.rs"
  - "crates/devpulse-hub/src/feishu.rs"
  - "crates/devpulse-hub/src/feishu_bot.rs"
  - "crates/devpulse-hub/src/feishu_sync.rs"
  - "crates/devpulse-hub/src/main.rs"
  - "crates/devpulse-runner/src/feishu/bot.rs"
  - "apps/desktop/src-tauri/src/hub.rs"
  - "apps/desktop/src/pages/CapsulesPage.tsx"
  - "docs/feishu-docs.md"
---
# devpulse：飞书群聊提单默认入池分流、卡片按钮闭环与免绑定权限矩阵方案

> **方案基线**：`v2-rust@c4d794ef`（2026-12-24）。本稿基于代码审计事实完成方案定稿，**本回合不改动任何业务代码**；设置 `search_only: true` 防止本方案文档在常规派活时被误注入首轮上下文。

---

## 0. 一页纸决策摘要（审计现状 → 应然目标）

| 维度 | 审计事实（`v2-rust@c4d794ef` 现行代码行为） | 应然目标（本方案定调口径） |
| --- | --- | --- |
| **① 群聊 `@机器人` 默认分流** | 仅显式写 `提单 / 报bug / 需求 / /intake` 才走 `create_intake_from_feishu` 写多维表入池且不启动；普通群聊 `@机器人` 落入 `resolve_team_target` **回落发消息人本人**，不入池、不写表，直接唤醒本人桌面端跑只读分析（未绑定同事则报错拦截）；群聊 `@机器人 @未绑定同事` 甚至会静默掉回发送人自己机器。 | **团队群聊只 `@机器人` 不 `@人` → 一律默认入待认领池 + 写飞书文档（多维表）+ 绝不自动启动任何本机 Agent**（无需背诵 `提单` 关键词，兼容旧前缀自动清洗）；群聊 `@机器人 @某人` 走**有主定向指派**（写表建单 + 卡片按钮锁定该被 `@` 人接手，绝不回落发送人本人，也不静默消耗他人本机订阅额度）。 |
| **② 提单卡交互与引用回复鉴权** | 提单回执卡为纯静态绿卡、**无任何按钮**，研发只能切回桌面端 `CapsulesPage` 认领；引用回复机器人卡片时，`resolve_team_target` **完全不校验回复者身份**——未绑定原提单人引用提单卡被拒，而任意群友引用分析卡说“动手吧”甚至可越权把他人任务推进 `mode='execute'`。 | **卡片全生命周期按钮闭环**（待认领卡支持 `[认领并分析]` / `[仅认领]` / `[取消提单]`；定向卡锁定被指派人 `[接手并分析]` / `[仅接手]` / `[退回待认领池]`）；**引用回复严格按卡片类型验权**：提单人/处理人/项目成员可引用补充上下文，非执行人回复永远锁定只读或记评论，严禁路人乱入或越权改码。 |
| **③ 按钮权限与未绑定提单人误拦** | 只读分析卡 `[开始执行]` 仅限执行人；`[停止 / 取消]` 代码本意允许 `发起人 / 执行人 / 管理员`，但 `handle_hub_confirm_action` 先调 `lookup_bound_member_with_role` 强验团队账号绑定，导致**免账号提单的 PM/QA/运营点击停止时被前置误拦**。 | **按钮指定人员防误按 + 提单人 `open_id` 免绑定鉴权**：拆分卡片操作者身份枚举（`BoundMember` vs `UnboundFeishuUser`），凡 `operator_open_id` 命中 `reporter_open_id` 或 `sender_open_id`，无需绑定 DevPulse 账号即可执行 `[取消提单]`、`[停止 / 取消]`、定向未接手 `[退回池]` 与引用补充说明；`[开始执行]` 与 `[允许执行]` 严格锁死执行人本人；无关人员误点仅弹 `warning` Toast，**绝不改动原卡片**。 |
| **④ 个人版与三端状态同步** | 个人版（`devpulse-runner`）单机 SQLite **无待认领池**；团队版桌面端认领/完成/删除胶囊时不会反向刷新飞书群提单卡，导致群内残留“僵尸按钮”；桌面物理 `DELETE` 飞书源池项后，2 分钟轮询会从多维表把已删单据**“僵尸复活”**。 | **明确个人版与团队版边界**：个人版维持单人直派体验，仅同步补齐 `allow_others` 下原发起人 `open_id` 可停与引用鉴权；团队版建立 `feishu_capsule_cards`（含 `card_revision` CAS）+ `bitable_writeback_outbox`，实现 **飞书卡片 ↔ 桌面端 ↔ 飞书多维表** 三端状态原位同步与软取消回写闭环。 |

---

## 1. 审计事实与代码级根因定位

对照当前 `v2-rust@c4d794ef` 代码，四项审计问题的精确触发链路如下：

1. **群聊普通 `@机器人` 误回落本人启动只读分析、不入池不写表**
   - `crates/devpulse-hub/src/feishu_bot.rs:1118-1130`：仅当 `feishu_sync::parse_intake_command(trimmed)` 命中硬编码前缀（`/intake`、`提单`、`报bug`、`提bug`、`缺陷`、`报缺陷`、`提需求`、`需求`，见 `feishu_sync.rs:1554-1565`）时才进入 `handle_intake_message`。
   - 一旦群成员自然表达 `@机器人 #pay 导出订单报 502`（无上述前缀），逻辑直落 `resolve_team_target`（`feishu_bot.rs:2063-2097`）：
     - 若未 `@其他人`，第 3 步 `lookup_bound_member(&db, &msg.sender_open_id)` 直接把**发消息人自己**当成 `target_user_id`，既不写飞书多维表、也不进 `capsules(status='pool')`，而是插入 `feishu_dispatches(mode='analysis', status='queued')` 自动唤醒本人桌面端跑 Agent；
     - 若发消息人为免账号 PM/QA，直接被 `feishu_bot.rs:1164` 橙卡「尚未绑定团队飞书账号」拒之门外；
     - 若已绑定成员发 `@机器人 @未绑定同事 查下问题`，`feishu_bot.rs:2083-2088` 循环查不到该同事后，**静默掉入第 3 步回落给发消息人自己**，造成严重错派。
2. **提单卡无交互按钮，引用回复无身份门禁且存在越权推进风险**
   - `feishu_bot.rs:1395-1425`：`handle_intake_message` 发出的回执卡 `buttons` 为空（且模板用了表示完结的 `CardTemplate::Green`，群内易误判为“已解决”），`intake_card_message_id` 仅塞在 `capsules.source_meta_json` 字符串中靠 `LIKE` 模糊查找（`feishu_bot.rs:1908`）。
   - 未绑定的原提单人引用回复自己的提单卡补充复现步骤时，因 `feishu_dispatches` 无对应 `reply_card_id` 且本人未绑账号，直接被回「尚未绑定团队飞书账号」。
   - 更严重的是，当某任务发出 `analysis_result_card` 后，群内**任何成员**引用回复该卡，`resolve_team_target`（`feishu_bot.rs:2066-2079`）仅按 `d.reply_card_id = msg.parent_id` 就无条件返回原执行人 `(uid, name, task_id)`；若回复内容含 `"动手吧"` / `"开始执行"` / `"/fix"`，`feishu_bot.rs:1236-1237` 直接判定 `direct_exec = true` 并以 `mode='execute'` 派进原执行人工作区改代码，绕开了按钮鉴权。
3. **分析确认卡「停止 / 取消」前置强验绑定，误拦未绑定提单人**
   - `feishu_bot.rs:1718-1737`：`handle_hub_confirm_action` 在第 1729 行原本写了 `is_sender = sender_open_id == action.operator_open_id`，但第 1718 行提前执行了 `let Some(...) = lookup_bound_member_with_role(&hub.db(), &action.operator_open_id) else { return ... "请先绑定有效的团队成员账号" }`，导致未绑定 DevPulse 账号的飞书提单人永远走不到 `is_sender` 判断。
   - 此外，待认领池单据被研发认领后，若派活记录的 `sender_open_id` 记成了认领触发者而非原单 `reporter_open_id`，或未绑定提单人触发了 `capsule_events` 写入，现行 `main.rs:1462`（`COALESCE(u.display_name, '已注销成员')`）还会把无 Hub `user_id` 的飞书提单人渲染成“已注销成员”。
4. **个人版无池，且团队版三端状态与多维表回写存在断链**
   - 个人版（`crates/devpulse-runner/src/feishu/bot.rs`）直连本机 `Store` 与 `Engine`，无 `capsules` 表与多成员池；当开启 `allow_others = true` 时，群内同事发起的任务在 `PendingConfirmButton`（`bot.rs:110-123`）中仅校验 `owner_open_id`，发起同事本人无法点击 `[停止 / 取消]`，引用回复也未做身份收口。
   - 团队版 `CreateBindingReq.writeback_enabled` 默认 `false`（`feishu_sync.rs:288`），导致群提单虽能写多维表，认领与完结默认却不回写；取消、退池、补充说明均无回写；且 `main.rs:1525` `delete_capsule` 对飞书源池项做物理 `DELETE` 后，多维表原记录仍为“待处理”，2 分钟轮询（`feishu_sync.rs:1901`）会将其重新同步入池形成“僵尸单”。

---

## 2. 分流规则设计（全场景确定性路由树）

### 2.1 路由总览图

```mermaid
flowchart TD
    In["飞书入站消息 im.message.receive_v1<br/>(过滤 from_self / >24h过期 / 群内未@且非回复机器人)"] --> Cmd{"一级：系统指令?<br/>(/help · 绑定口令 · /pool · /tasks)"}
    Cmd -- "是" --> CmdRun["执行系统指令<br/>(群发绑定口令拦截改单聊; /pool 支持免绑查本群/本人所提单)"]
    Cmd -- "否" --> Mode{"运行架构模式?"}

    Mode -- "个人版 (devpulse-runner · 无池)" --> Personal["个人本机直派 (维持单机零中心)<br/>默认 Analysis 只读 · 补齐 allow_others 发起人可停与引用验权"]

    Mode -- "团队版 (devpulse-hub)" --> ChatType{"会话类型 & 是否引用卡片?"}

    ChatType -- "单聊 (Dm)" --> DmCheck{"显式提单指令?<br/>(#项目 提单 / /intake)"}
    DmCheck -- "是" --> PoolFlow
    DmCheck -- "否" --> DmDispatch["直派发消息人本人桌面端<br/>(默认只读分析; 未绑定则提示绑定或用 #项目 提单)"]

    ChatType -- "引用回复机器人卡片<br/>(parent_id 命中且无 /new)" --> ReplyKind{"被引用卡片类型?"}
    ReplyKind -- "提单卡 / 定向卡<br/>(feishu_capsule_cards)" --> ReplyIntake["校验身份: 原提单人(open_id免绑) / 认领人 / 项目成员<br/>→ 追加胶囊评论+更新描述+回写表; 未开跑绝不启动 Agent"]
    ReplyKind -- "分析卡 / 进展卡<br/>(feishu_dispatches)" --> ReplyDispatch["校验身份:<br/>1. 执行人本人: 可追问/纠偏/确认执行<br/>2. 原提单人(open_id免绑): 仅限只读阶段补充上下文(禁升 execute)<br/>3. 路人: 拦截提示, 严禁串入会话"]

    ChatType -- "群聊新消息 (Group @机器人)" --> HasMention{"除机器人外是否 @人?<br/>(other_mentions.is_empty?)"}

    HasMention -- "只 @机器人 不 @人" --> PoolFlow["【默认无主提单入池】<br/>1. 自动剥离可选 提单/报bug/需求 前缀并推断分类<br/>2. 幂等写入项目飞书多维表(或云文档/收集表降级)<br/>3. 生成 #H-xx 待认领池项 (status='pool', to_user=NULL)<br/>4. 不创建 dispatch、不启动任何本机 Agent<br/>5. 回发蓝色「待认领提单卡」含 [认领并分析][仅认领][取消提单]"]

    HasMention -- "@机器人 同时 @指定人" --> SelfOrExplicit{"@自己 或 已绑成员显式 /analyze·/fix?"}
    SelfOrExplicit -- "否 (常规群内指派/提单)" --> DirectedFlow["【有主定向指派 · 待本人点按钮接手】<br/>1. 取首位非机器人 @人为主指派人 (严禁回落发送人!)<br/>2. 写飞书多维表(负责人=被@人) + 建 #H-xx (open 或待绑标记)<br/>3. 不静默启动被@人本机 Agent (防偷跑个人额度)<br/>4. 回发「待 @某某 接手卡」, 接手按钮严格锁被@人 open_id"]
    SelfOrExplicit -- "是 (研发快捷自派/显式分析)" --> FastDispatch["写表建单(accepted) + 入队 feishu_dispatches<br/>(他人发起最高仅限 analysis, 仅执行人本人发 /fix 才允许直进 execute)"]
```

### 2.2 分流判定细则与边界

1. **群聊「只 `@机器人` 不 `@人`」无感提单语法清洗**
   - 触发条件：`place.kind == ChatKind::Group && msg.mentions_bot && msg.other_mentions.is_empty()` 且不属于系统指令或已有卡片引用续接。
   - **兼容与去噪**：
     - 保留对 `#项目 提单 <正文>`、`报bug #项目 <正文>`、`需求 <正文>`、`/intake <正文>` 的 100% 兼容，解析时剥离引导词，杜绝多维表出现 `"提单 登录报错"` 这类脏标题；
     - 未带引导词（如 `@机器人 #pay 结算页优惠券金额没扣减`）直接提取 `#pay` 与正文；
     - 子表倾向推断（零 Token）：显式写 `需求 / 提需求` 或正文命中 `新增支持 / 需求 / 优化建议 / PRD` 时 `kind_hint = "requirement"`，其余默认 `kind_hint = "buglist"`；优先匹配同 `kind` 的绑定表，无同 `kind` 时回退该项目任一可用多维表/文档绑定。
2. **目标项目解析优先级（坚守“绝不落 `#default`”铁律）**
   - 优先级依次为：
     1. 消息显式携带 `#项目标识` 或 `/project 项目标识`（精确匹配项目 `slug` 或唯一 `name`）；
     2. **群级默认项目绑定（可选配置 `hub_feishu_chat_projects(chat_id -> project_id)`）**：适合“一个专项群对应一个业务项目”的高频场景，绑定后群成员直接 `@机器人 问题描述` 连 `#项目` 都无需输入；
     3. 提单人 `sender_open_id` 最近一次成功提单的活跃绑表非 `default` 项目（改按 `capsules.reporter_open_id` 与 `feishu_member_bindings` 双路查找，让**未绑定 DevPulse 的 PM/QA** 同样享有最近项目记忆，且完全兼容既有单测）；
     4. 团队内仅存在唯一 1 个已绑定飞书源的活跃非 `default` 项目时自动选用；
     5. 仍无法唯一确定时：不瞎猜、不写错表，回复橙色提示卡列出可用 `#slug（项目名）` 列表（不含 `default`）。
3. **群聊「`@机器人` + `@指定人`」防错派规则**
   - **彻底废除未绑定回落本人逻辑**：只要 `!msg.other_mentions.is_empty()`，目标只能是 `other_mentions[0]`（若同时 `@` 了多人，以首位非机器人成员为主指派人，其余 `@人名` 保留在单据正文中作为抄送上下文，卡片头部明示 `主指派：@某某`）。
   - 若被 `@` 人已绑定团队账号但**无目标项目访问权限**（`private` 私有项目隔离）：直接返回橙色权限拦截卡，不写越权胶囊、不派活。
   - 若被 `@` 人**尚未绑定团队飞书账号**：仍正常写入飞书多维表（多维表人员列照常填该同事 `open_id`），胶囊入 `pool` 并记录 `intended_assignee_open_id` 与 `assignee_unbound = true`；群卡片渲染为「已入库 · 待 @某某 绑定后接手」，按钮锁该 `open_id`（该同事完成绑定后直接点原卡即可接手，或由提单人/管理员点 `[退回公共待认领池]` 开放给其他人）。
4. **飞书文档源形态覆盖（多维表主路径 + 云文档/收集表降级）**
   - **多维表（`bitable` / `wiki->bitable`）**：标准主路径，先写多维表正式记录拿到 `record_id`，再同步生成 `#H-xx`。
   - **云文档（`docx` / `wiki->docx`，项目仅绑需求/问题文档未绑多维表时）**：若应用具备 `docx:document` 写权限，在文档末尾（或“待处理提单”小节）追加带 `[DevPulse:<token>]` 锚点的待办块（`todo block`）并同步生成 `#H-xx`；若仅只读权限，则进入下方只读降级。
   - **应用仅只读权限降级**：若绑定配置了 `intake_form_url`（飞书收集表链接），维持回发收集表入口卡；若未配收集表但管理员在项目飞书源开启了 `allow_pool_without_write = true`（可选开关，默认关闭以守住“飞书源头唯一真相”），可降级仅生成 Hub 待认领池胶囊并在卡片显著标注“未写回飞书表（应用只读）”。
5. **个人版（`devpulse-runner`）兼容定位**
   - 个人版无中心 Hub、无项目待认领池，群聊/单聊 `@个人机器人` 保持直派本机 `Engine`（默认 `Analysis` 只读定位阶段），不改变单人用户既有肌肉记忆；
   - 仅同步加固两项安全体验：① `allow_others = true` 时，触发任务的群同事（`sender_open_id`）可点击自己发起任务的 `[停止 / 取消]`；② 引用回复卡片校验 `sender_open_id ∈ {owner_open_id, task.sender_open_id}`，且非主人永远不可将任务切入 `Execution` 写代码阶段。

---

## 3. 卡片按钮闭环设计（JSON 2.0 + 不透明令牌 + 3 秒内原位响应）

### 3.1 按钮令牌安全与 3 秒回调预算铁律

1. **零明文参数按钮载荷**：延续 `crates/devpulse-feishu/src/card.rs` 的 `ButtonCallbackValue { t, p, dm }` 设计，飞书客户端拿到的按钮 `value` 仅含 128-bit 随机不透明短令牌（如 `hca_9f3a...`），**绝不在按钮 JSON 中存放 `capsule_id`、`action` 或 `authorized_open_id`**，杜绝抓包伪造动作。
2. **严守飞书 `card.action.trigger` 3 秒同步回包红线**：
   - 卡片点击回调处理函数内 **严禁发起任何阻塞式外部 HTTP 请求**（包括不调飞书查群成员接口、**不在回调协程内同步等待飞书多维表 `list_bitable_fields / update_bitable_record` 网络往返**）。
   - 回调内仅执行 **Hub 本地 SQLite `BEGIN IMMEDIATE` 原子状态跃迁（耗时 `< 5ms`）** → 立即构造 `card_callback_response(toast_type, toast_msg, Some((&new_card, &place)))` 随 WebSocket 应答帧返回飞书客户端原位刷卡 → 异步唤醒桌面端 SSE 并投递 `bitable_writeback_outbox` 后台完成多维表回写。

### 3.2 各阶段卡片视觉与按钮规格（卡片 JSON 2.0 · `update_multi: true`）

> 配色语义修正：原提单入库卡使用 `Green` 易被群成员误认为“Bug 已修完”。统一改为：**待认领/待接手/处理中/分析完成待确认 = `Blue`**；**待补充信息/待审批/权限告警 = `Orange`**；**执行失败 = `Red`**；**已完成待验收 = `Green`**；**已取消/已停止 = `Grey`（`muted: true`）**。

| 卡片阶段 | 卡片标题格式 | 模板色 | 正文核心要素 | 底部按钮组（按顺序） |
| --- | --- | --- | --- | --- |
| **`S1` 待认领提单卡** (`pool`) | `待认领 · #H-{no} · {项目名}` | `Blue` | 问题标题、清洗后描述预览、提单人姓名、`[查看飞书源记录](url)` | 1. `认领并分析` (`Primary`)<br>2. `仅认领` (`Default`)<br>3. `取消提单` (`Default`) |
| **`S2` 定向待接手卡** (`directed_open`) | `待 @{被指派人} 接手 · #H-{no} · {项目名}` | `Blue` | 同上 + 指派说明（若未绑定则附“请先在桌面端绑定飞书后点击接手”） | 1. `接手并分析` (`Primary`)<br>2. `仅接手` (`Default`)<br>3. `退回待认领池` (`Default`)<br>4. `取消提单` (`Default`) |
| **`S3` 已认领待启动卡** (`claimed_idle`) | `处理中（已认领）· #H-{no} · {认领人}` | `Blue` | 原单摘要与链接 + `认领人：{认领人}（桌面端处理中，或点下方启动只读分析）` | 1. `开始只读分析` (`Primary`)<br>2. `释放回池` (`Default`)<br>3. `取消提单` (`Default`) |
| **`S4` 只读分析中卡** (`analyzing`) | `只读分析中 · #H-{no} · {执行人}` | `Blue` | 原单摘要 + 实时子态（`等待桌面端上线领取…` / `桌面端正在本机只读分析，不修改任何文件…`） | 1. `停止 / 取消` (`Default`)<br>2. `释放回池` (`Default`) |
| **`S5` 分析结果确认卡** (`awaiting_confirm`) | `分析完成 · 待确认执行 · #H-{no}`（缺信息时：`待补充信息 · #H-{no}`） | `Blue` / `Orange` | `项目 · 分支 · Agent · 只读分析（未改文件）` + 定位结论 + `原提单人或执行人可直接引用回复本卡补充信息` | 1. `开始执行` (`Primary`)<br>2. `释放回池` (`Default`)<br>3. `停止 / 取消` (`Default`) |
| **`S6a` 代码执行中卡** (`executing`) | `执行中 · #H-{no} · {执行人}` | `Blue` | `已确认方案，正在本机隔离工作区修改代码并验证…` | 1. `停止 / 取消` (`Default`) |
| **`S6b` 敏感操作审批子卡** (`approval`) | `等待审批 · #H-{no} · {任务标题}` | `Orange` | 具体待批命令/文件操作描述（独立引用子卡，不覆盖主卡） | 1. `允许执行` (`Primary`)<br>2. `拒绝` (`Danger`) |
| **`S7a` 完成回执卡** (`done`) | `已完成（待验收）· #H-{no} · {执行人}` | `Green` | `项目 · 分支 · Agent` + 修复/完成摘要 + `[查看飞书源记录](url)` | **无按钮**（终态收敛） |
| **`S7b` 失败回执卡** (`failed`) | `执行失败 · #H-{no} · {执行人}` | `Red` | 脱敏失败原因提示 | 1. `重试只读分析` (`Primary`)<br>2. `释放回池` (`Default`) |
| **`S7c` 已取消/已停止卡** (`cancelled`) | `已取消 · #H-{no} · {项目名}` | `Grey` (`muted`) | 保留标题与最后摘要 + `已由 {操作人} 取消` | **无按钮**（终态收敛） |

---

## 4. 权限矩阵（提单人 `open_id` 免绑定 & 指定人员防误按）

### 4.1 双轨身份解析模型（消除前置绑定一刀切）

将原本单一的 `lookup_bound_member_with_role` 拆解为**先解析两级操作者上下文 `CardOperator`，再按动作验权**：

1. **`BoundMember { user_id, display_name, role, open_id }`**：`operator_open_id` 在 `feishu_member_bindings` 存在有效映射且对应 `users.id` 未在 `disabled_users` 中。
   - 派生布尔量：
     - `is_team_admin = (role == "admin")`
     - `can_access_proj = projects::can_access_project(db, user_id, project_id)`
     - `is_proj_maintainer = projects::can_manage_project(db, user, project_id)`
     - `is_current_executor = (Some(user_id) == target_user_id && authorized_open_id == operator_open_id)`（若解绑或换绑过飞书账号，旧卡自动失权）。
2. **`UnboundFeishuUser { open_id, display_name }`**：未在 `feishu_member_bindings` 中绑定 DevPulse 账号的非研发同事（PM / QA / 运营 / 客服 / 业务方）。
3. **免绑定提单人/发起人判定（`is_reporter_or_sender`）**：
   - **唯一可信凭据**：严格比对飞书平台签发的 `operator_open_id`（同应用 `ou_xxx` 不可由客户端伪造，严禁按可变昵称比对）：
     ```text
     is_reporter_or_sender = !operator_open_id.is_empty() && (
         Some(operator_open_id) == capsule.reporter_open_id ||
         Some(operator_open_id) == dispatch.sender_open_id
     )
     ```
   - **关键继承规则**：当池项 `#H-xx` 由 PM（`reporter_open_id = ou_pm`）发起，随后由研发张三点击 `[认领并分析]` 生成 `feishu_dispatches` 时，该 `dispatch` 必须同时关联 `capsule_id` 并继承 `reporter_open_id = ou_pm`，确保在后续 `analyzing / awaiting_confirm` 阶段，原提单人 `ou_pm` 依然被识别为合法提单发起人！
4. **未绑定提单人操作留痕署名（修复“已注销成员”显示缺陷）**：
   - `capsule_events` 表追加可空列 `actor_name TEXT` 与 `actor_open_id TEXT`；
   - 未绑定提单人执行取消或引用补充时，`user_id` 记 `'feishu-reporter'`，`actor_name` 记解析到的飞书真实姓名（如 `'产品小美（飞书）'`），`GET /api/capsules/{id}` 优先读取 `actor_name`，彻底避免被 `LEFT JOIN users` 回退渲染成 `'已注销成员'`。

### 4.2 全动作 × 全角色权限矩阵

| 动作 / 入口 | 未绑提单人 (`open_id` 命中) | 指定接手人 / 当前执行人 | 同项目已绑其他研发 | 项目维护者 / 团队管理员 | 跨项目已绑成员 / 无关群友 | 越权/误按时的响应（**原卡片保持不变**） |
| --- | :---: | :---: | :---: | :---: | :---: | --- |
| **群聊提单入池**（只 `@机器人`） | **✅（免绑）** | ✅ | ✅ | ✅ | **✅（免绑提单）** | —（项目不存在或未绑表时回引导卡） |
| **`S1` 点 `[认领并分析]` / `[仅认领]`** | ❌ | — | **✅** | **✅** | ❌ | 未绑账号 → Toast `warning`: `请先在 DevPulse 绑定团队飞书账号后再认领`<br>无项目权限 → Toast `warning`: `你不在该项目成员中，无权认领` |
| **`S1` 点 `[取消提单]`** | **✅（免绑）** | — | ❌（非本人提单） | **✅** | ❌ | Toast `warning`: `仅提单发起人或项目管理员可取消此提单` |
| **`S2` 点 `[接手并分析]` / `[仅接手]`** | ❌ | **✅（锁 `intended_assignee_open_id` 且须已绑有权限）** | ❌ | ❌（防误替他人开跑本机） | ❌ | 本人未绑 → Toast `warning`: `此单指派给你，请先在桌面端绑定飞书后再点击接手`<br>他人误按 → Toast `warning`: `此单已指定给 @{姓名}，仅本人可接手` |
| **`S2` 点 `[退回待认领池]`** | **✅（免绑）** | **✅（含未绑被@人本人婉拒退池！）** | ❌ | **✅** | ❌ | Toast `warning`: `仅被指派人、提单发起人或管理员可退回待认领池` |
| **`S3` 点 `[开始只读分析]`** | ❌ | **✅（仅认领人本人）** | ❌ | ❌ | ❌ | Toast `warning`: `仅当前认领人（{姓名}）可启动本机只读分析` |
| **`S3/S4/S5/S7b` 点 `[释放回池]`** | ❌ | **✅（仅认领/执行人）** | ❌ | **✅（人员离线兜底）** | ❌ | Toast `warning`: `仅当前处理人或项目管理员可释放回待认领池` |
| **`S5` 点 `[开始执行]`（改代码）** | ❌ | **✅（严格仅执行人本人）** | ❌ | ❌（严禁遥控他人机器改码） | ❌ | Toast `warning`: `仅任务执行成员本人（{姓名}）可确认修改代码` |
| **`S2~S6a` 点 `[停止 / 取消]`** | **✅（免绑！修复误拦）** | **✅** | ❌ | **✅** | ❌ | Toast `warning`: `仅提单发起人、执行成员或管理员可停止/取消` |
| **`S6b` 点 `[允许执行]` / `[拒绝]`** | ❌ | **✅（严格仅执行人本人）** | ❌ | ❌ | ❌ | Toast `warning`: `仅任务执行成员本人可审批本机操作` |
| **引用回复 `S1/S2/S3` 提单卡补充** | **✅（免绑）** | **✅** | **✅（项目内协同补充）** | **✅** | ❌ | 灰卡轻提示：`仅原提单人或该项目成员可在此单补充信息`（不污染单据） |
| **引用回复 `S4/S5` 分析卡补充** | **✅（免绑，强制锁 `analysis` 只读复核）** | **✅（可执行确认短语）** | ❌（防串会话，引导评论或新提单） | ❌（非执行人不注入他人会话） | ❌ | 灰卡轻提示：`该任务由 {执行人} 分析中，仅提单人或执行人本人可引用补充` |
| **引用回复 `S6a` 执行中卡** | **✅（免绑，仅记入胶囊评论提醒，不直注写码会话）** | **✅（本人运行中纠偏 steer）** | ❌ | ❌ | ❌ | 同上（彻底阻断借引用回复向他人写代码 Agent 注入指令） |

> **亮点细节**：在 `S2` 定向指派卡上，假如 PM 误 `@` 了不负责该模块（甚至还没装 DevPulse）的同事 B，同事 B 无需注册绑定 DevPulse，直接凭自己的飞书 `open_id == intended_assignee_open_id` 即可点击 **`[退回待认领池]`**，1 秒把单子释放给公共池让正确研发认领！

---

## 5. 状态机与原位更新机制（三端一致性与并发防覆盖）

### 5.1 生命周期状态流转图

```mermaid
stateDiagram-v2
    [*] --> S1_Pool: 群只@机器人不@人<br/>(写多维表 · 建 pool 胶囊)
    [*] --> S2_DirectedOpen: 群@机器人+@某人<br/>(写多维表负责人 · 建 open/待绑胶囊)

    S2_DirectedOpen --> S1_Pool: 被@人/提单人(免绑)/管理员 点[退回待认领池]<br/>或飞书表清空负责人
    S1_Pool --> S2_DirectedOpen: 飞书多维表补填负责人同步

    S1_Pool --> S3_ClaimedIdle: 项目成员点[仅认领] 或 桌面端「认领」
    S2_DirectedOpen --> S3_ClaimedIdle: 被@人点[仅接手] 或 桌面端「接收」

    S1_Pool --> S4_Analyzing: 项目成员点[认领并分析]
    S2_DirectedOpen --> S4_Analyzing: 被@人点[接手并分析]
    S3_ClaimedIdle --> S4_Analyzing: 认领人点[开始只读分析] 或 桌面端派活关联该胶囊

    S4_Analyzing --> S5_AwaitingConfirm: 桌面端回报 analysis_ready / needs_info
    S5_AwaitingConfirm --> S4_Analyzing: 提单人(免绑)/执行人 引用卡片补充信息重跑只读分析

    S5_AwaitingConfirm --> S6_Executing: 仅执行人本人 点[开始执行] 或 桌面端确认执行
    S6_Executing --> S7a_Done: 桌面端回报 completed 或 标记胶囊 done
    S6_Executing --> S7b_Failed: 桌面端回报 failed
    S7b_Failed --> S4_Analyzing: 执行人点[重试只读分析]

    S3_ClaimedIdle --> S1_Pool: 认领人/管理员 点[释放回池] 或 桌面端释放
    S4_Analyzing --> S1_Pool: 执行人/管理员 点[释放回池] (自动中止未完分析 dispatch)
    S5_AwaitingConfirm --> S1_Pool: 执行人/管理员 点[释放回池] (作废旧确认令牌)
    S7b_Failed --> S1_Pool: 执行人/管理员 点[释放回池]

    S1_Pool --> S7c_Cancelled: 提单人(免绑)/管理员 点[取消提单] 或 桌面端取消
    S2_DirectedOpen --> S7c_Cancelled: 提单人(免绑)/被@人/管理员 点[取消提单]
    S3_ClaimedIdle --> S7c_Cancelled: 提单人(免绑)/认领人/管理员 点[取消提单]
    S4_Analyzing --> S7c_Cancelled: 提单人(免绑)/执行人/管理员 点[停止/取消]
    S5_AwaitingConfirm --> S7c_Cancelled: 提单人(免绑)/执行人/管理员 点[停止/取消]
    S6_Executing --> S7c_Cancelled: 提单人(免绑)/执行人/管理员 点[停止/取消]
```

### 5.2 追加式数据库模型与 `card_revision` CAS 防乱序机制

遵循 `AGENTS.md`「数据库迁移只追加、时间戳统一 `i64` 毫秒」红线，在 Hub 侧增量补齐以下表与列：

```sql
-- 1. capsules 补列：固化免绑定提单人 open_id 与待绑意向指派人（替代 JSON LIKE 模糊检索）
-- ALTER TABLE capsules ADD COLUMN reporter_open_id TEXT;
-- ALTER TABLE capsules ADD COLUMN reporter_name TEXT;
-- ALTER TABLE capsules ADD COLUMN intended_assignee_open_id TEXT;

-- 2. capsule_events 补列：支持未绑定飞书提单人真实署名
-- ALTER TABLE capsule_events ADD COLUMN actor_name TEXT;
-- ALTER TABLE capsule_events ADD COLUMN actor_open_id TEXT;

-- 3. feishu_dispatches / feishu_dispatch_actions 补列：贯穿原提单人 open_id
-- ALTER TABLE feishu_dispatches ADD COLUMN reporter_open_id TEXT;
-- ALTER TABLE feishu_dispatch_actions ADD COLUMN reporter_open_id TEXT;

-- 4. 胶囊关联飞书主控卡片状态表（O(1) 引用反查 + card_revision 单调递增防乱序改卡）
CREATE TABLE IF NOT EXISTS feishu_capsule_cards (
  capsule_id                TEXT PRIMARY KEY REFERENCES capsules(id) ON DELETE CASCADE,
  project_id                TEXT NOT NULL,
  chat_id                   TEXT NOT NULL,
  chat_type                 TEXT NOT NULL,
  source_message_id         TEXT NOT NULL,
  card_message_id           TEXT NOT NULL,
  reporter_open_id          TEXT NOT NULL,
  reporter_name             TEXT NOT NULL,
  intended_assignee_open_id TEXT,
  intended_assignee_name    TEXT,
  card_stage                TEXT NOT NULL,
  card_revision             INTEGER NOT NULL DEFAULT 1,
  active_dispatch_id        TEXT,
  updated_at                INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_feishu_capsule_cards_mid ON feishu_capsule_cards(card_message_id);
CREATE INDEX IF NOT EXISTS idx_feishu_capsule_cards_src ON feishu_capsule_cards(source_message_id);

-- 5. 提单/指派/已认领卡片阶段按钮不透明令牌表
CREATE TABLE IF NOT EXISTS feishu_capsule_card_tokens (
  token               TEXT PRIMARY KEY,
  capsule_id          TEXT NOT NULL REFERENCES capsules(id) ON DELETE CASCADE,
  card_revision       INTEGER NOT NULL,
  action_kind         TEXT NOT NULL, -- claim_analyze | claim_only | accept_analyze | accept_only | start_analyze | return_pool | cancel_intake | retry_analyze
  consumed_at         INTEGER,
  consumed_by_open_id TEXT,
  created_at          INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_feishu_capsule_tokens_cap ON feishu_capsule_card_tokens(capsule_id, card_revision);

-- 6. 可选：群聊默认项目映射表（免每条都敲 #项目）
CREATE TABLE IF NOT EXISTS hub_feishu_chat_projects (
  chat_id    TEXT PRIMARY KEY,
  project_id TEXT NOT NULL REFERENCES hub_projects(id) ON DELETE CASCADE,
  bound_by   TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);
```

### 5.3 原位更新（In-Place Card Update）四条防坑保障

1. **回调同步刷卡 + 异步 API 兜底双保险**：
   - 用户在飞书点按钮时，Hub 事务内把 `card_revision = card_revision + 1`、作废旧 `revision` 令牌、签发新阶段令牌，并通过 `card_callback_response(..., Some((&new_card, &place)))` 在 WebSocket 应答帧直接原位改卡；
   - 若因桌面端操作（如桌面点「认领 / 释放 / 完成 / 删除」）或多维表轮询触发状态变化，则由后台异步调用 `api.update_card(&place, &card_message_id, &new_card)`（调用前校验库内当前 `card_revision == target_revision`，若已被更新版本超越则放弃旧改卡请求，彻底杜绝网络乱序把“分析完成”刷回“分析中”）。
2. **并发抢单体验优雅化（409 转原位刷新）**：
   - 研发 A 与研发 B 同时在群里点 `#H-12` 的 `[认领并分析]`：A 抢先提交 `IMMEDIATE` 事务升至 `rev 2`；B 晚到 20ms 发现 `token.card_revision (1) < current_revision (2)`，Hub 直接读取当前已更新的 `rev 2` 卡片结构连带 `toast("info", "慢了一步，已由 张三 认领")` 返回给 B，顺手把 B 客户端可能未刷新的卡面同步到最新态。
3. **超 20KB 长报告分片与按钮锚点迁移**：
   - 当只读分析或最终报告超过 `MAX_CARD_MARKDOWN_BYTES`（20KB）无法单卡 `PATCH` 原位塞下时：
     1. 先将原主控卡 `update_card` 为精简导航头（`分析报告较长，已分片回复在下方，请在最新分片卡底部操作`）并清空原卡按钮；
     2. 按代码块围栏安全分片发送回复卡，仅在**最后一片**挂载交互按钮；
     3. 将 `feishu_capsule_cards.card_message_id` 与 `feishu_dispatch_actions.card_message_id` 原子更新为最后一片的 `message_id`，保证后续引用回复与原位改卡继续命中正确卡片。
4. **桌面端新增「释放回待认领池」对称接口**：
   - 新增 `POST /api/capsules/{id}/release`（权限：当前 `to_user` 本人或项目维护者/团队管理员；仅限 `status IN ('open', 'accepted')`）：
     - 事务内将 `capsules` 置回 `status='pool', to_user=NULL, claimed_at=NULL`；
     - 若存在关联的未决 `feishu_dispatches`（`queued / running(analysis) / awaiting_confirm`），同步置为 `cancelled` 并向原执行人桌面端推 `decided_actions(cancel)` 中止本地只读回合；
     - 累加 `card_revision` 签发新一轮 `S1` 池卡片令牌，异步 `update_card` 把群卡片变回「待认领」并投递多维表清空负责人回写。

---

## 6. 飞书多维表双向回写方案

### 6.1 回写默认策略与异步 Outbox 队列

1. **修复“提单能写表、后续不回写”默认断点**：
   - 凡通过群聊提单成功写入飞书多维表生成的胶囊，`source_meta_json` 默认带 `"writeback_enabled": true`（除非管理员在 `hub_feishu_bindings` 将回写策略显式设为强制关闭）；新建多维表绑定的 `writeback_enabled` 前端与后端默认值统一调整为 `true`。
2. **异步幂等回写队列 `bitable_writeback_outbox`**：
   - 避免飞书限流（`99991400`）或瞬时网络抖动阻塞卡片 3 秒回调或丢失状态回写：
   ```sql
   CREATE TABLE IF NOT EXISTS bitable_writeback_outbox (
     id              TEXT PRIMARY KEY,
     capsule_id      TEXT NOT NULL,
     source_ref      TEXT NOT NULL, -- {app_token}:{table_id}:{record_id}
     app_token       TEXT NOT NULL,
     table_id        TEXT NOT NULL,
     record_id       TEXT NOT NULL,
     stage           TEXT NOT NULL, -- claim | release | supplement | done | cancel
     payload_json    TEXT NOT NULL, -- 意图参数（assignee_open_id / status_target / note / supplement_line）
     attempts        INTEGER NOT NULL DEFAULT 0,
     next_retry_at   INTEGER NOT NULL,
     lease_until     INTEGER NOT NULL DEFAULT 0,
     last_error      TEXT,
     created_at      INTEGER NOT NULL,
     updated_at      INTEGER NOT NULL
   );
   CREATE INDEX IF NOT EXISTS idx_writeback_outbox_due ON bitable_writeback_outbox(next_retry_at);
   CREATE INDEX IF NOT EXISTS idx_writeback_outbox_ref ON bitable_writeback_outbox(source_ref);
   ```
   - 同一 `capsule_id` 发生状态覆盖（例如先 `claim` 紧接着 `release`）时，新状态直接覆盖/合并队列中尚未发送的旧状态变迁（`supplement` 追加类除外），最多指数退避重试 4 次（`0s -> 5s -> 20s -> 60s`），结果写入 `capsules.source_meta_json.last_writeback` 供桌面端胶囊详情透明查看。

### 6.2 全生命周期多维表字段回写矩阵与单选列自适应

| 阶段 (`stage`) | 触发条件 | 多维表回写字段 | 单选列（`type=3`）同义词自适应匹配顺序 | 特殊防坑处理 |
| --- | --- | --- | --- | --- |
| **首次建单 (`create`)** | 群聊 `@机器人` 提单 / 定向提单 | `标题`（去前缀）、`描述`（含 `[DevPulse:tok]`）、`提出人`（人员列写 `reporter_open_id`）、`负责人`（无主为空 / 有主写被 `@` 人 `open_id`）、`状态` | `待处理` → `待认领 / 待修复 / 未开始 / Open / Todo` | 免绑提单人天然有 `open_id`，多维表人员列直接展示真人头像姓名 |
| **认领/接手 (`claim`)** | 卡片点认领/接手 或 桌面端认领/接收 | `负责人` = 认领人 `[{"id": open_id}]`（文本列写姓名）；`状态` = 处理中 | `处理中` → `进行中 / 修复中 / 开发中 / In Progress` | 认领人若从桌面操作且尚未绑飞书，先回写状态并在桌面 Toast 提示绑定飞书以同步负责人列 |
| **释放/退池 (`release`)** | 卡片点退回/释放 或 桌面端释放回池 | `负责人` = `[]`（人员列清空）/ `""`；`状态` = 待处理 | `待处理` → `待认领 / 待修复 / 未开始 / Open / Todo` | Outbox 未完成期间置 `source_ref` 保护窗口，防止 2 分钟轮询读到旧负责人又把池项改回 `open` |
| **引用补充 (`supplement`)** | 提单人/项目成员引用提单卡补充信息 | 先读原记录描述列，在 `[DevPulse:tok]` 定位符前插入 `\n\n[补充 MM-DD HH:MM · {姓名}] {内容}`（总长封顶 8KB） | — | 严守不破坏末尾 `[DevPulse:tok]` 幂等恢复标记 |
| **处理完结 (`done`)** | 桌面端标记完成 或 关联执行回合成功完结确认 | `状态` = 待验收；`处理说明/备注` = 脱敏解决摘要 | `待验收` → `待验证 / 已修复 / 待测试 / Resolved` | 不直接越俎代庖写“已关闭”，留给提单人/QA 在多维表验收改“已关闭”后自动触发终态收敛 |
| **取消/作废 (`cancel`)** | 卡片点取消/停止取消 或 桌面端取消未认领池项 | `状态` = 已取消；`处理说明/备注` = `已取消（操作人：{姓名}）` | `已取消` → `不予处理 / 作废 / 已关闭 / Cancelled` | **消灭僵尸单**：桌面端删除飞书源池项改为软取消（`status='cancelled'`）+ 回写多维表`已取消`；`apply_source_items` 对本地已 `cancelled` 且飞书未显式重开的单据绝不重复新建 |

> **单选列安全写入细则**：调用 `list_bitable_fields` 解析 `status_field` 时，若字段 `type == 3`（单选）且 `property.options` 非空，优先从已有选项名中大小写不敏感匹配上表同义词（防止受限表格无权自动新增单选选项报 400）；若均未命中再尝试写入首选标准词，仍被飞书拒绝单选值时自动剥离 `status_field` 仅回写负责人/备注并在 `last_writeback` 记录提醒。

---

## 7. 兼容性、分期路线与「分功能提交」验收清单

### 7.1 平滑升级与向后兼容承诺

1. **升级顺序**：团队部署遵循 **「先升级 `devpulse-hub`，后升级桌面端」**（个人版仅升级桌面端）。
2. **协议与存量数据零破坏**：
   - 新增表与可空列全部在 `Hub::open` 启动时幂等追加执行，不破坏已有 `capsules`、`feishu_dispatches`、`feishu_dispatch_actions` 结构；
   - 旧版桌面端连接新版 Hub 时，原有的 `GET /api/feishu/dispatches/pending`、`claim_dispatch`、`report_result`、`claim_capsule`、`delete_capsule`（内部对飞书源单自动走软取消+回写）全部原路径兼容；
   - 升级前群内已发出的存量分析确认卡，因 `feishu_dispatch_actions` 原表保留且 `handle_hub_confirm_action` 支持回退查 `d.sender_open_id` 与关联胶囊 `source_meta_json.reporter_open_id`，升级 Hub 后**历史卡片上的未绑定提单人点击 `[停止 / 取消]` 即可立即生效**。
3. **旧提单习惯零摩擦**：群成员继续发送 `@机器人 #项目 提单 xxx` / `报bug xxx` / `需求 xxx` 完全兼容，且标题自动去掉冗余前缀词。

### 7.2 分期实施与分功能原子提交计划（后续编码阶段严格按此拆分 Commit）

> 本回合仅提交本方案文档（`docs(feishu,hub): 新增飞书群聊提单分流、卡片按钮闭环与免绑定权限矩阵方案`）。后续进入编码阶段时，严禁单次大爆炸混提，严格按以下 **4 个独立功能 Commit（`F1` → `F4`）** 递进落地与回归：

| 功能提交批次 | 建议 Commit 标题 | 涉及文件边界 | 阶段交付能力 |
| --- | --- | --- | --- |
| **`F1` 分流与引用鉴权** | `feat(feishu,hub): 群聊只@机器人默认入池写表并收紧卡片引用回复身份校验` | `crates/devpulse-hub/src/{feishu.rs, feishu_bot.rs, feishu_sync.rs}`、`crates/devpulse-runner/src/feishu/bot.rs` | ① 新增迁移列与 `feishu_capsule_cards` 精确卡片映射表；<br>② 群聊只 `@机器人` 不 `@人` 默认走提单入池写多维表不启动（自动清洗可选提单前缀）；<br>③ 群聊 `@机器人 @人` 废除未绑定回落发送人本人逻辑；<br>④ 提单卡与分析卡引用回复补齐身份白名单校验（免绑提单人可补充，路人拦截，非执行人严禁升 `execute`）；个人版同步补引用校验。 |
| **`F2` 卡片按钮与免绑权限** | `feat(feishu,hub): 新增提单与定向卡片交互按钮并支持未绑定提单人停止取消` | `crates/devpulse-feishu/src/card.rs`、`crates/devpulse-hub/src/{feishu_bot.rs, main.rs}`、`crates/devpulse-runner/src/feishu/bot.rs` | ① `card.rs` 补齐 `S1` 待认领卡、`S2` 定向待接手卡、`S3` 已认领卡、`S4` 分析中卡按钮构造器；<br>② 落地 `feishu_capsule_card_tokens` 与 `card_revision` CAS 状态机，3 秒内本地事务秒回 Toast + 原位改卡；<br>③ 落地完整权限矩阵：按钮指定人员防误按、未绑定提单人凭 `open_id` 免绑取消/停止/退池、`capsule_events.actor_name` 真实署名；个人版补 `allow_others` 发起人可停。 |
| **`F3` 多维表回写与三端同步** | `feat(hub,desktop): 补齐多维表全周期异步回写Outbox与桌面端操作同步改卡` | `crates/devpulse-hub/src/{feishu_sync.rs, feishu_bot.rs, main.rs}`、`crates/devpulse-feishu/src/parser.rs`、`apps/desktop/src/pages/CapsulesPage.tsx` | ① 落地 `bitable_writeback_outbox`（认领/释放回池/引用补充/完结/取消 5 阶段回写 + 单选列同义词自适应 + 防乒乓保护窗口）；<br>② 修复飞书源池项删除后轮询“僵尸复活”（软取消 + 回写已取消）；<br>③ 新增 `POST /api/capsules/{id}/release`，桌面端认领/释放/完结/取消反向 `update_card` 原位同步群卡片；`CapsulesPage` 增加「释放回待认领池」按钮。 |
| **`F4` 文档与端到端回归** | `docs(feishu): 同步飞书群提单默认入池与卡片权限说明并补全链路回归测试` | `docs/feishu-docs.md`、`docs/overview.md`、`docs/CHANGELOG.md`、集成测试模块 | 更新用户配置与使用文档、`/help` 卡片文案与变更日志，跑通全量 `cargo test --workspace` 与桌面端测试构建门禁。 |

### 7.3 验收标准清单（Acceptance Criteria）

- [ ] **AC-1（群只 `@机器人` 默认入池不启动）**：已绑定研发 A 与未绑定产品 B 在群内分别发送 `@机器人 #pay 结算页白屏`（不带“提单”字样、不 `@` 其他人），两者均成功写入飞书多维表（状态=`待处理`，提出人=各自真实身份，负责人=空）并生成 `status='pool'` 待认领胶囊，**`feishu_dispatches` 行数增量为 0**，研发 A 本机 Agent 绝不自动启动。
- [ ] **AC-2（群 `@机器人 @人` 不回落本人 + 按钮锁人防误按）**：群内发送 `@机器人 @小博 #pay 导出报错` 时，写入多维表（负责人=小博）并生成 `S2` 定向待接手卡；同群其他已绑研发点 `[接手并分析]` 弹 `warning` Toast 且原卡不变；仅小博本人点击后才转为 `accepted` 并唤醒小博桌面端只读分析；若 `@` 的是未绑定同事，**绝不回落派给发送人自己**，且该未绑定同事本人可点 `[退回待认领池]`。
- [ ] **AC-3（未绑定提单人 `open_id` 免绑闭环）**：从未注册/绑定 DevPulse 的飞书用户 `ou_pm` 提单后：① 在 `S1/S2` 阶段可点 `[取消提单]`；② 研发认领进入 `S4` 只读分析或 `S5` 待确认阶段后，`ou_pm` 点击 `[停止 / 取消]` **不再报错“请先绑定有效的团队成员账号”**，成功停止桌面端任务、灰化卡片、回写多维表`已取消`，且胶囊事件历史显示 `产品小美（飞书）` 而非“已注销成员”；③ `ou_pm` 点击 `[开始执行]` 仍被严格拦截。
- [ ] **AC-4（引用回复身份门禁与防注入）**：无关群友引用回复 `S1` 提单卡或 `S5` 分析卡均被拦截且不创建 `dispatch`；原提单人 `ou_pm` 引用 `S1` 卡可追加补充说明并同步多维表；`ou_pm` 引用 `S5` 分析卡即使发送 `"开始执行 / /fix"` 也仅触发 `mode='analysis'` 只读复核，绝不触发 `mode='execute'` 写代码。
- [ ] **AC-5（三端原位更新与零僵尸单）**：① 飞书卡片回调均在 `< 500ms`（远低于 3s 上限）内本地事务返回并原位更新卡片；② 两人并发点 `[认领并分析]` 严格 1 人成功、另 1 人获友好提示并同步刷新卡面；③ 从桌面端认领、释放回池、标记完成或删除未认领飞书单据后，飞书群原卡片自动原位更新移除过期按钮，且执行后续多维表轮询**不会重新复活已取消/已删单据**。
- [ ] **AC-6（个人版无池零回归）**：个人版 `devpulse-runner` 单聊与群聊 `@个人机器人` 正常直派本机只读分析，`allow_others=true` 时发起同事可点停止、不可点开始执行，全工作区单测与前端构建零警告通过。
