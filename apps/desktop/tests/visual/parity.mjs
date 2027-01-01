import { buildManual } from "./manual.mjs";
// 设计稿对照场景：数据与 UI 改稿一致，逐屏同尺寸并排核对用。全部为虚构数据，不进正式产物。
// 用法：pnpm test:visual --set parity --size 1240x800 --os mac --out <目录>
const MIN = 60e3, H = 60 * MIN, D = 24 * H;
const LOCAL = "sp-local", PAY = "sp-pay", PLAT = "sp-plat", TEAM = "sp-team";

export function buildParity(now) {
  const base = buildManual(now);
  const ago = (ms) => now - ms;
  const stamp = { created_at: ago(20 * D), updated_at: ago(H), rev: 1 };
  const devices = { mini: "dev1", mbp: "dev2", station: "dev3" };
  const project = (id, name, space_id = LOCAL) => ({
    id, space_id, name, remote_url: `https://git.example.com/demo/${id}.git`, ...stamp, local_path: `/Users/dev/code/${id}`,
    default_workspace_mode: "worktree", worktree_preflight: null, group_id: null, merged_ids: [],
  });
  const projects = [project("p1", "支付网关"), project("p3", "对账后台"), project("p2", "DevPulse")];
  // [id, 标题, 项目, Agent, 模型, 强度, 状态, 距今, 用时秒, Token, 分支, 交付, 增, 删, 文件, 基线, 设备, 模式, 需求, 正文]
  const def = [
    ["t1", "支付回调超时缺少幂等重试", "p1", "codex", "gpt-5.3-codex", "high", "done", 9 * MIN, 720, 31000, "dp/pay-idemp-retry", "dirty", 21, 3, 2, "74a672e4", "mini", "worktree",
      "压测环境触发支付回调超时重试时，偶发重复入账。请按 order_no + event_id 做幂等去重，重试超时控制在 15 秒内，并补充边界校验。",
      "已完成支付回调幂等去重与超时预算收敛：\n\n1. `src/idempotency.ts`：为 `makeKey` 增加空参数校验；`isDuplicate` 升级为带 `ttlMs` 的过期判断，并新增 `markProcessed`。\n2. `src/webhook.ts`：定义 `RETRY_TIMEOUT_MS = 15_000`；在入口前置 `isDuplicate(key)`，重复事件直接返回 `{ ok: true, deduped: true }`。\n\n#### 后续建议\n\n- 多实例部署时替换内存 `Map` 为 Redis `SET NX EX 86400` 或数据库唯一索引。"],
    ["t3", "优化概览页多设备任务链路连线", "p2", "codex", "gpt-5.3-codex", "high", "active", MIN / 4, 138, 14000, "feat/task-map", "clean", 42, 9, 1, "b2c2f622", "mbp", "worktree",
      "将概览页链路图统一为单设备多空间与多设备融合拓扑，支持悬停高亮连线与设备聚焦。", "正在调整 SVG 贝塞尔连线重心排序算法，减少跨空间连线交叉..."],
    ["t2", "对账后台新增回调异常明细导出 CSV", "p3", "claude", "claude-sonnet-4-6", "medium", "attention", 5 * MIN, 252, 17000, "main", "clean", 0, 0, 0, "cc915038", "mini", "in_place",
      "在 src/export.ts 中补充 CSV 公式前缀转义（防 =/+/-/@ 注入），并增加单次导出 50,000 行上限校验。", "已完成规范检查，准备在受保护分支 `main` 上运行导出脚本验证，请审批以下命令："],
    ["t4", "发版前核对网关超时与重试阈值", "p1", "grok", "grok-4", "medium", "attention", 19 * MIN, 220, 9000, "main", "dirty", 6, 2, 1, "dbc10b27", "mini", "in_place",
      "核对预发环境连接超时 5s、总超时 15s 是否已写入 config/gateway.toml。", "检测到 `connect_timeout_ms` 仍为 8000，已改为 5000，请求执行配置校验命令："],
    ["r1", "支付回调幂等键实现", "p1", "codex", "gpt-5.3-codex", "high", "done", 37 * MIN, 720, 23000, "dp/race-codex-idemp", "dirty", 21, 3, 2, "74a672e4", "mini", "worktree", "", "函数式 `makeKey` + `isDuplicate` + `markProcessed`，显式 TTL 过期清理与空值校验，改动最清晰易测。"],
    ["r2", "支付回调幂等键实现", "p1", "claude", "claude-sonnet-4-6", "medium", "done", 38 * MIN, 680, 21000, "dp/race-claude-idemp", "dirty", 10, 8, 1, "74a672e4", "mini", "worktree", "", "面向对象 `IdempotencyGuard` 类封装 TTL Map，`tryAcquire` 原子检查写入，便于后续替换为 Redis。"],
    ["r3", "支付回调幂等键实现", "p1", "grok", "grok-4", "medium", "done", 39 * MIN, 525, 16000, "dp/race-grok-idemp", "dirty", 3, 9, 1, "74a672e4", "mini", "worktree", "", "极简 Set 窗口去重与定时清理，改动行数最少，空参数边界需额外校验。"],
    ["r4", "支付回调幂等键实现", "p1", "gemini", "gemini-2.5-pro", "high", "done", 40 * MIN, 570, 18000, "dp/race-gemini-idemp", "dirty", 18, 5, 2, "74a672e4", "mini", "worktree", "", "采用 LRU + TTL 双约束缓存 `BoundedIdemCache`，防止异常流量突发导致内存无限增长。"],
    ["t5", "补充渠道回调签名校验单元测试", "p1", "codex", "gpt-5.3-codex", "high", "done", 26 * H, 435, 15000, "dp/webhook-sign-test", "merged", 0, 0, 0, "029b6515", "mini", "worktree", "补充 HMAC-SHA256 签名异常与时间戳漂移边界单测。", "已补充 6 组签名边界测试并合入 `main` 分支。"],
    ["t6", "整理错误码映射表并同步知识库", "p1", "claude", "claude-sonnet-4-6", "low", "stopped", 3 * D, 112, 6000, "dp/err-codes", "unpushed", 14, 0, 0, "7a32b4f5", "mini", "worktree", "汇总各渠道错误码并更新 docs/error-codes.md。", "已生成渠道错误码初稿并本地提交，等待补充银联分段说明。"],
    ["t7", "同步清算批次对账脚本", "p3", "grok", "grok-4", "medium", "failed", 3 * D + H, 48, 4000, "dp/settle-sync", "pushed", 0, 0, 0, "90fe1215", "mini", "worktree", "校验跨日清算批次脚本的时区偏移。", "执行测试数据库迁移时连接超时。"],
    ["t8", "旧版接口日志字段脱敏清理", "p1", "codex", "gpt-5.2-codex", "low", "done", 6 * D, 310, 9000, "dp/mask-logs", "pushed", 0, 0, 0, "b2c2f622", "mini", "worktree", "脱敏支付请求日志中的银行卡与手机号字段。", "已完成字段脱敏规则并推送远端。"],
  ];
  const racePrompt = "为支付回调设计最简洁可靠的 order_no + event_id 幂等去重实现。";
  const approvals = { t2: "pnpm --filter reconciliation test src/export.spec.ts --run", t4: "cargo run --bin check-config -- --env staging" };
  const source = { t2: { kind: "feishu", name: "张敏", group: "支付研发群" }, t4: { kind: "feishu", name: "李航" } };
  const failMsg = "退出码 1：本地测试库 localhost:5432 拒绝连接（ECONNREFUSED）";
  const turnStatus = (s) => ({ done: "completed", active: "running", attention: "waiting_input", stopped: "interrupted", failed: "failed" })[s];
  const task = ([id, title, project_id, , , , status, a], space_id = LOCAL) => ({
    id, space_id, project_id, title, title_source: "user", status: status === "failed" ? "attention" : status, scratch: false, pinned: id === "t1", archived_at: id === "t8" ? ago(5 * D) : null,
    last_activity_at: ago(a), created_at: ago(a + 2 * H), updated_at: ago(a), rev: 1, origin_device: "dev1",
  });
  const running = (s) => s === "active" || s === "attention";
  const brief = ([task_id, , , engine, model, , status, a, secs, , branch, , additions, deletions, , , dev]) => ({
    task_id, engine, model, exec_device: devices[dev], branch, turns: 1, turn_status: turnStatus(status), started_at: ago(running(status) ? secs * 1e3 : a + secs * 1e3), ended_at: running(status) ? null : ago(a),
    failure_message: status === "failed" ? failMsg : null, additions, deletions, source: source[task_id] ?? { kind: "desktop", name: "我" }, awaiting_confirmation: status === "attention",
  });
  const item = (seq, kind, payload) => ({ id: `i${seq}`, session_id: "s1", turn_id: "u1", seq, kind, payload, created_at: ago(12 * MIN) + seq * 1e4 });
  const plans = {
    t1: [["校验 order_no + event_id 空值边界", 2], ["升级 idempotency.ts 与 webhook.ts 超时预算", 2], ["执行单元测试验证重复事件去重", 2]],
    t2: [["检查 CSV 公式前缀转义规则", 2], ["等待确认执行导出单测", 1], ["补充 50,000 行上限边界", 0]],
    t3: [["计算设备关联空间重心顺序", 2], ["绘制双向高亮贝塞尔流光连线", 1], ["验证 1240 宽度自适应折叠", 0]],
    t4: [["核对预发超时阈值", 2], ["等待执行配置校验命令", 1]],
  };
  const detail = (d, ask = approvals[d[0]]) => {
    const [id, , , engine, model, effort, status, , , tokens, branch, , , , , baseCommit, dev, mode, prompt, reply] = d;
    const b = brief(d), text = prompt || racePrompt;
    return {
      source: source[id] ?? { kind: "desktop", name: "我" }, fork: null, task: task(d),
      workspace_fallback: id === "t4" ? { reason: "仓库存在未清理的 .git/index.lock，已自动降级为直接改原目录。", branch: "main", protected_branch: true, branch_protection_notice: "当前直接在受保护分支 main 上修改，禁止擅自切换、合并或删除分支，提交前请逐项核对改动。", can_restore: true } : null,
      sessions: [{ id: "s1", task_id: id, engine, engine_thread_id: "th", exec_device: devices[dev], workspace_mode: mode, cwd: `/Users/dev/.devpulse/wt/${id}`, branch, base_commit: baseCommit, status: running(status) ? b.turn_status : "idle", ...stamp }],
      turns: [{ id: "u1", session_id: "s1", ordinal: 1, intent: "chat", status: b.turn_status, prompt: text, engine_turn_id: null, failure_kind: status === "failed" ? "process" : null, failure_message: b.failure_message, started_at: b.started_at, ended_at: b.ended_at, created_at: b.started_at }],
      usage: [{ turn_id: "u1", model, effort, input: tokens - 2400, cached: Math.round(tokens * 0.6), output: 2400, reasoning: 600, total: tokens, calls: 4, last_context: 62000, peak_context: 71000, context_window: 200000 }],
      items: [
        item(1, "user_message", { content: [{ type: "text", text }], text }),
        ...(id[0] === "r" ? [] : [
          item(2, "reasoning", { summary: ["先看回调入口的去重逻辑"] }),
          item(3, "command", { command: "pnpm test webhook.spec.ts", exitCode: 0, durationMs: 1800, aggregatedOutput: "✓ dedupes duplicate order_no + event_id (14ms)" }),
        ]),
        ...(id === "t1" ? [item(4, "file_change", { changes: ["src/idempotency.ts", "src/webhook.ts"].map((path) => ({ path, kind: { type: "update" }, diff: "@@ -1,2 +1,3 @@\n a\n-b\n+c\n+d\n" })) })] : []),
        ...(plans[id] ? [item(5, "todo", { type: "planSnapshot", plan: plans[id].map(([step, s]) => ({ step, status: ["pending", "inProgress", "completed"][s] })) })] : []),
        item(6, "agent_message", { text: reply }),
        ...(ask ? [item(7, "approval_request", { approvalId: `ap-${id}`, kind: "command", method: "item/commandExecution/requestApproval", params: { command: ask, cwd: "/Users/dev/code/demo", reason: "" }, command: ask, reason: "" })] : []),
      ],
    };
  };
  const glance = ([, , , , , , , , , , branch, delivery, additions, deletions, files, baseCommit]) => ({
    branch, files, additions, deletions, commits: delivery === "unpushed" ? 1 : 0, dirty_files: delivery === "dirty" ? files : 0, commits_ahead: delivery === "unpushed" ? 1 : 0, target_ref: "main", git_state: delivery,
    last_commit: { hash: `${baseCommit}00`, short: baseCommit, subject: "docs(changes): 记录回调超时预算调整", author: "dev", at: ago(H) },
  });
  const files = [["src/idempotency.ts", 14, 1], ["src/webhook.ts", 7, 2]].map(([path, additions, deletions]) => ({ path, status: "M", additions, deletions, binary: false }));
  const agents = [["codex", "Codex", "OpenAI", "codex_app_server"], ["claude", "Claude Code", "Anthropic", "claude_stream"], ["grok", "Grok", "xAI", "acp"], ["gemini", "Gemini CLI", "Google", "acp"]]
    .map(([id, name, vendor, driver]) => ({ id, name, vendor, builtin: true, enabled: true, driver, command: null, args: [], default_model: null, default_effort: null, custom_models: [] }));
  const models = [["gpt-5.3-codex", "gpt-5.3-codex"], ["gpt-5.2-codex", "gpt-5.2-codex"]].map(([id, name], i) => ({ id, name, description: "", efforts: ["high", "medium", "low"].map((e) => ({ id: e, description: "" })), default_effort: "high", images: true, is_default: !i }));

  // ---- 赛马 ----
  const lanes = (n, o = {}) => {
    const defs = def.filter((d) => d[0][0] === "r").slice(0, n);
    const tests = [[3, 0], [3, 0], [2, 1], [3, 0]];
    const status = o.winner ? "merged" : o.running ? "running" : "ready_to_pick";
    const title = "支付回调幂等键实现对比";
    const live = (i) => !!o.running && i >= 0 && i < 2;
    const ask = (i) => (o.running && i === 1 ? "pnpm test src/idempotency.spec.ts" : undefined);
    const now = defs.map((d, i) => (live(i) ? Object.assign([...d], { 6: i ? "attention" : "running" }) : d));
    return {
      list_tasks: tasks.filter((t) => t.id[0] !== "r" || defs.some((d) => d[0] === t.id)).map((t) => (live(defs.findIndex((d) => d[0] === t.id)) ? { ...t, status: ask(defs.findIndex((d) => d[0] === t.id)) ? "attention" : "active" } : t)),
      ...(o.running ? { ...Object.fromEntries(now.map((d, i) => [`task_detail:${d[0]}`, detail(d, ask(i))])), task_briefs: def.map((d) => brief(now.find((x) => x[0] === d[0]) ?? d)), pending_approvals: ["ap-t2", "ap-t4", "ap-r2"] } : {}),
      race_memberships: Object.fromEntries(defs.map((d, i) => [d[0], { race_id: "race1", ordinal: i + 1, total: n, disposition: o.winner ? (i ? "discarded" : "winner") : "pending", status, title }])),
      race_detail: {
        group: { id: "race1", space_id: LOCAL, project_id: "p1", title, prompt: racePrompt, base_ref: "main", base_commit: "74a672e4aa", scratch: false, read_only_start: false, status, winner_task_id: o.winner ? "r1" : null, target_branch: o.winner ? "main" : null, undo_ref: null, losers_cleaned_at: null, ...stamp },
        entries: defs.map(([task_id, , , engine, model, effort, , , secs, total_tokens, branch, , additions, deletions, changed_files], i) => ({
          ordinal: i + 1, task_id, engine, model, effort, disposition: o.winner ? (i ? "discarded" : "winner") : "pending", task_status: ask(i) ? "attention" : live(i) ? "active" : "done", turn_status: ask(i) ? "waiting_input" : live(i) ? "running" : "completed", busy: live(i), branch, cwd_exists: true, archived: false,
          elapsed_ms: secs * 1e3, running_since: null, total_tokens, changed_files, additions, deletions, dirty_count: changed_files, test_passed: tests[i][0], test_failed: tests[i][1], drift_status: null,
        })),
      },
      race_compare_files: ["src/idempotency.ts", "src/webhook.ts"].map((path, f) => ({ path, cells: defs.map((_, i) => ({ ordinal: i + 1, status: "M", additions: f ? 7 : 14, deletions: f ? 2 : 1, binary: false })) })),
      race_file_diff: "@@ -1,4 +1,10 @@\n const seen = new Map<string, number>();\n-export const makeKey = (o: string, e: string) => `${o}:${e}`;\n+export function makeKey(orderNo: string, eventId: string) {\n+  if (!orderNo || !eventId) throw new Error(\"empty key\");\n+  return `${orderNo}:${eventId}`;\n+}\n export function isDuplicate(key: string) {\n   return seen.has(key);\n }\n",
    };
  };
  const tasks = def.map((d) => task(d));

  // ---- 链路图：三台设备、三个空间、七个运行中的任务 ----
  const chain = [
    ["c1", "优化概览页任务链路", "DevPulse", LOCAL, "mini", "codex", "feat/task-map", "调整连线布局", 3, 5, 754],
    ["c2", "增加离线全文搜索", "笔记助手", LOCAL, "mbp", "claude", "feat/search", "构建本地索引", 2, 5, 499],
    ["c3", "修复回调超时重复扣款", "支付网关", PAY, "mini", "codex", "dp/pay-idemp-retry", "验证请求幂等性", 4, 5, 582],
    ["c4", "支持导出对账异常明细", "对账后台", PAY, "mini", "claude", "feat/export-csv", "编写导出接口", 2, 6, 252],
    ["c5", "校验跨日清算批次", "清算服务", PAY, "mini", "grok", "test/settlement", "生成边界用例", 1, 5, 171],
    ["c6", "增加分批发布进度展示", "发布中心", PLAT, "station", "codex", "feat/rollout", "接入部署事件", 3, 6, 375],
    ["c7", "统一表格空状态", "组件库", PLAT, "mini", "gemini", "feat/empty", "检查深色主题", 2, 5, 188],
  ];
  const chainProjects = chain.map(([id, , name, space]) => project(`q-${id}`, name, space));
  const chainTasks = chain.map(([id, title, , space_id], i) => ({ ...task(["", title, `q-${id}`, , , , "active", i * MIN], space_id), id }));
  const chainBriefs = chain.map(([task_id, , , , dev, engine, branch, , , , secs]) => ({ task_id, engine, model: null, exec_device: devices[dev], branch, turns: 1, turn_status: "running", started_at: ago(secs * 1e3), ended_at: null, failure_message: null, source: { kind: "desktop", name: "我" } }));
  const team = (id, name) => ({ id, kind: "team", name, hub_url: "https://hub.example.com", team_id: id, ...stamp });
  const hubOf = (space_id, name) => ({ space_id, team_id: space_id, name, url: "https://hub.example.com", connected: true, user: { id: "m1", username: "me", display_name: "我", name: "我", role: "admin", is_owner: true } });
  const localSpace = { id: LOCAL, kind: "local", name: "个人空间", hub_url: null, ...stamp };
  const syncOn = { ...base.cmd.sync_status, enabled: true, device_name: "Mac mini", last_error: null, conflicts: [], devices: { dev1: { seq: 9, name: "Mac mini", last_push_at: ago(MIN) }, dev2: { seq: 4, name: "MacBook Pro", last_push_at: ago(20e3) }, dev3: { seq: 4, name: "Dev Station", last_push_at: ago(70e3) } } };
  const keep = (id) => id !== "t3";
  const overview = {
    list_spaces: [localSpace, team(PAY, "支付团队"), team(PLAT, "平台团队")], hub_spaces: [hubOf(PAY, "支付团队"), hubOf(PLAT, "平台团队")], sync_status: syncOn,
    list_projects: [...projects.slice(0, 2), ...chainProjects], list_tasks: [...tasks.filter((t) => keep(t.id)), ...chainTasks], task_briefs: [...def.map(brief).filter((b) => keep(b.task_id)), ...chainBriefs],
    ...Object.fromEntries(chain.map(([id, , , , , , branch]) => [`task_glance:${id}`, { branch, files: 0, additions: 0, deletions: 0, commits: 0, last_commit: null, target_ref: "main", git_state: "clean" }])),
  };
  const setLive = `window.__live(${JSON.stringify(Object.fromEntries(chain.map(([id, , , , , , , step, done, total]) => [id, { plan: { plan: Array.from({ length: total }, (_, i) => ({ step: i === done ? step : `步骤 ${i + 1}`, status: i < done ? "completed" : i === done ? "inProgress" : "pending" })) } }])))})`;

  const sideChat = { id: "sc1", task_id: "t1", title: "Redis TTL 与数据库唯一索引取舍", agent: "codex", model: "gpt-5.3-codex", effort: null, context: null, created_at: ago(5 * MIN), updated_at: ago(MIN), question_count: 1, streaming: false };
  const sideMsg = (id, ordinal, role, content, o = {}) => ({ id, chat_id: "sc1", ordinal, role, content, reasoning: null, status: "completed", error: null, citations: [], usage: null, created_at: ago(5 * MIN), updated_at: ago(MIN), ...o });
  const git = base.cmd.git_overview;
  const commitDef = [
    ["74a672e4", "029b6515", "docs(changes): 记录回调超时预算调整", H, ["main", "HEAD -> dp/pay-idemp-retry"]], ["029b6515", "dbc10b27", "chore(ai): 补充 Agent 开发与安全规范", 3 * H, []], ["dbc10b27", "7a32b4f5", "docs(sop): 新增发版前回归核对清单", 5 * H, ["origin/main"]],
    ["7a32b4f5", "b2c2f622", "docs(overview): 补充支付网关架构说明", 26 * H, []], ["b2c2f622", "4e91a0c3", "feat(idempotency): 新增幂等键基础工具", 32 * H, []], ["4e91a0c3", "", "test(sign): 补充渠道签名时间戳校验", 50 * H, ["dp/webhook-sign-test"]],
  ];
  const cmd = {
    ...base.cmd, list_spaces: [localSpace], hub_spaces: [], hub_state: { url: null, connected: false, user: null }, list_projects: projects, list_tasks: tasks.filter((t) => t.id !== "r4"), task_briefs: def.map(brief),
    pending_approvals: ["ap-t2", "ap-t4"], agents_list: agents, agents_scan: agents.map((a, i) => ({ ...a, driver_label: "原生驱动", explorer_tier: "native_explorer", found: true, binary_path: `/usr/local/bin/${a.id}`, version: `1.${i}.0`, install_hint: "", login_hint: "" })),
    app_info: { ...base.cmd.app_info, machine_name: "Mac mini", os: "macos", arch: "aarch64", data_dir: "/Users/dev/.devpulse" }, agent_models: models, sync_status: syncOn, feishu_list_bindings: [], feishu_mention_sources: [],
    task_git_marks: { t1: { state: "dirty" }, t5: { state: "merged", target_ref: "main" }, t7: { state: "pushed" } }, task_diff_totals: Object.fromEntries(def.map((d) => [d[0], { additions: d[12], deletions: d[13] }])),
    task_jobs: [], "task_jobs:t1": [], diff_stat: files, "diff_stat:t1": files, "diff_stat:t2": [], task_report: { branch: "dp/pay-idemp-retry", files, commits: [], truncated: false }, drift_task_spec_get: null, drift_reports_list: [], "drift_task_spec_get:t3": null, "drift_reports_list:t3": [],
    diff_file: "@@ -1,8 +1,16 @@\n const seen = new Map<string, number>();\n \n-export const makeKey = (o: string, e: string) => `${o}:${e}`;\n+export function makeKey(orderNo: string, eventId: string): string {\n+  if (!orderNo || !eventId) {\n+    throw new Error(\"orderNo and eventId are required\");\n+  }\n+  return `${orderNo}:${eventId}`;\n+}\n \n-export function isDuplicate(key: string) {\n+export function isDuplicate(key: string, ttlMs = 86_400_000) {\n   return seen.has(key);\n }\n",
    task_highlights_list: [], "task_highlights_list:t1": [{ id: "h1", task_id: "t1", turn_id: "u1", item_id: "i6", turn_ordinal: 1, source_role: "agent", agent_id: "codex", quote: "后续建议", prefix: "", suffix: "", start_offset: 0, end_offset: 4, color: "amber", created_at: ago(MIN) }],
    git_commit_diff: "diff --git a/src/idempotency.ts b/src/idempotency.ts\n--- a/src/idempotency.ts\n+++ b/src/idempotency.ts\n@@ -1,3 +1,5 @@\n const seen = new Map<string, number>();\n+const DEFAULT_TTL_MS = 86_400_000;\n+if (!orderNo || !eventId) throw new Error(\"empty\");\n return orderNo + \":\" + eventId;\ndiff --git a/src/webhook.ts b/src/webhook.ts\n--- a/src/webhook.ts\n+++ b/src/webhook.ts\n@@ -8,1 +8,2 @@\n verify(sign);\n+dedupe(key);\n",
    git_overview: { ...git, path: "/Users/dev/code/p1", status: { ...git.status, branch: "dp/pay-idemp-retry", head: "74a672e4", upstream: "origin/dp/pay-idemp-retry", ahead: 2, unstaged: 2, files: [[" M", "src/idempotency.ts"], [" M", "src/webhook.ts"]] }, branches: ["dp/pay-idemp-retry", "main", "dp/webhook-sign-test"].map((name, i) => ({ ...git.branches[1], name, current: !i, checked_out: !i, merged: false, upstream: i === 1 ? "origin/main" : null })).concat({ ...git.branches[3] }),
      commits: commitDef.map(([hash, p, subject, a, refs]) => ({ hash, short: hash, parents: p ? [p] : [], author: "dev", committed_at: ago(a), subject, refs })) },
    ...Object.fromEntries(def.flatMap((d) => [[`task_detail:${d[0]}`, detail(d)], [`task_glance:${d[0]}`, glance(d)]])),
    ...lanes(3),
  };
  const click = (label, sel = "button, [role=tab], [role=menuitem], label") => `[...document.querySelectorAll(${JSON.stringify(sel)})].filter(b => b.textContent.trim().includes(${JSON.stringify(label)}) && b.getBoundingClientRect().width).at(-1)?.click()`;
  const css = (sel) => `document.querySelector(${JSON.stringify(sel)})?.click()`;
  const t = (id) => ({ kind: "task", id }), pane = (p) => ({ kind: "settings", pane: p }), ov = { kind: "overview" };
  const split = (id, dir) => `window.__actions.splitOpen({ kind: "task", id: "${id}" }, "${dir}")`;
  const race = `window.__openRace("race1")`;
  const v = (name, view, steps = [], o = {}) => [name, view, steps, { space: LOCAL, ...o }];
  const teamCmd = { list_spaces: base.cmd.list_spaces, hub_spaces: base.cmd.hub_spaces, hub_state: base.cmd.hub_state, list_projects: base.cmd.list_projects, list_tasks: base.cmd.list_tasks, task_briefs: base.cmd.task_briefs };
  const keyK = `window.dispatchEvent(new KeyboardEvent("keydown", { key: "k", metaKey: true, bubbles: true }))`;
  const expert = { "dp.expertFlags": JSON.stringify({ multiDeviceSync: true }) };
  const codexLs = { "dp.lastAgent": "codex" };
  const cap = (no, category, title, body, proj, commit, files, att, pushed, a) => ({ id: `lc${no}`, no, title, category, body, project_remote: null, task_title: null, created_at: ago(a), updated_at: ago(a), context: { project: { name: proj }, code_pointers: [{ repo_id: "r", branch: "dp/pay-idemp-retry", commit, total_files: files, pushed }], attachments: Array.from({ length: att }, (_, i) => ({ id: `a${i}`, filename: `附件${i + 1}.png`, size_bytes: 1024, mime_type: "image/png", sha256: "0" })) } });
  const capLs = { "dp.localCapsules.v1": JSON.stringify([
    cap(3, "relay", "支付回调幂等键压测收尾", "已合入本地 TTL Map 校验与 15s 超时预算，下一步补充 Redis NX 开关与预发压测回归。", "支付网关", "74a672e4", 2, 1, false, 12 * MIN),
    cap(2, "decision", "Redis SET NX 与数据库唯一索引双层防重", "来自边聊归档：确认入口挡流用 Redis，最终账务一致性依赖 DB 唯一约束。", "支付网关", "029b6515", 0, 0, true, 26 * H),
    cap(1, "bug", "CSV 导出公式前缀转义遗漏复现记录", "以 = 或 @ 开头的商户备注在 Excel 打开时被解析为公式，已附最小复现样本。", "对账后台", "cc915038", 1, 2, false, 50 * H),
  ]) };
  const views = [
    v("task-info", t("t1")), v("task-approval", t("t2")), v("task-running", t("t3"), [`window.__live({ t3: { plan: ${JSON.stringify({ plan: plans.t3.map(([step, s]) => ({ step, status: ["pending", "inProgress", "completed"][s] })) })} } })`]), v("task-fallback", t("t4")), v("task-failed", t("t7"), [`[...document.querySelectorAll("button")].find((b) => b.textContent.trim() === "详情")?.click()`, `[...document.querySelectorAll("button")].find((b) => b.textContent.includes("换模型重试"))?.click()`], { cmd: { relay_view: null } }), v("task-merged", t("t5")),
    v("task-changes", t("t1"), css('.ctool [title^="改动面板"]')),
    v("task-sidechat", t("t1"), css('button[aria-label^="边聊"]'), { cmd: { sidechat_list: [sideChat], sidechat_detail: { chat: sideChat, messages: [sideMsg("q1", 1, "user", "Redis SET NX 设 24 小时过期，和直接在 DB 上加 UNIQUE 索引相比，怎么选？"), sideMsg("a1", 2, "assistant", "**建议双层组合**：\n\n- 入口用 Redis `SET NX EX 86400` 挡住绝大多数重试风暴\n- 账务表保留 `UNIQUE(order_no, event_id)` 兜底", { citations: ["src/idempotency.ts"], usage: { calls: 3, input: 5200, cached: 3000, output: 310, reasoning: 120, total: 5630 } })] } } }),
    v("race-2", t("r1"), race, { cmd: lanes(2) }), v("race-3", t("r1"), race), v("race-4", t("r1"), race, { cmd: lanes(4) }), v("race-running", t("r1"), race, { cmd: lanes(3, { running: true }) }), v("race-winner", t("r1"), race, { cmd: lanes(3, { winner: true }) }),
    v("race-compare", t("r1"), [race, click("改动对比", ".race-bar button")]),
    v("split-2", t("t1"), split("t2", "right")), v("split-4", t("t1"), [split("t2", "right"), split("t3", "down"), split("t4", "left")]), v("split-picker", t("t1"), `window.__actions.splitOpen({ kind: "picker" }, "right")`),
    v("overview-multi", ov, setLive, { cmd: overview }), v("overview-single", ov, [setLive, css(".map-node.device[data-local]")], { cmd: overview }),
    v("overview-usage", ov, click("用量", "[role=tab]")), v("overview-commits", ov, click("提交", "[role=tab]")), v("overview-limits", ov, click("额度", "[role=tab]")),
    v("new", { kind: "new", projectId: "p3" }, [], { ls: codexLs }), v("new-race", { kind: "new", projectId: "p3" }, [css(".race-add"), `[...document.querySelectorAll(".menu [role=menuitem]")].at(1)?.click()`], { ls: codexLs }), v("new-adv", { kind: "new", projectId: "p3" }, click("高级"), { ls: codexLs }),
    ...["general", "engine", "prompt", "storage", "sync", "about", "feishu", "projects", "connectors"].map((p) => v(`settings-${p}`, pane(p), [], { ls: expert })), v("settings-env", pane("env_check")),
    v("team", { kind: "team" }, [], { space: TEAM, cmd: teamCmd }), v("team-join", { kind: "team", connect: true }), v("capsules", { kind: "capsules" }, [], { ls: capLs }), v("capsules-team", { kind: "capsules" }, [], { space: TEAM, cmd: teamCmd }),
    v("capsule-detail", { kind: "capsules" }, css(".capsule-card"), { ls: capLs }), v("capsule-team-detail", { kind: "capsules" }, css(".capsule-card"), { space: TEAM, cmd: teamCmd }), v("kb", { kind: "docs", projectId: "p1" }, css(".kb-row")), v("kb-qa", { kind: "docs", projectId: "p1" }, [css(".kb-row"), click("问知识库", ".ctool button")]), v("git", { kind: "git", projectId: "p1" }), v("space-menu", ov, css(".space-sw")), v("search", ov, keyK), v("notif", ov, css('.side [aria-label^="通知"]')),
  ];
  return { cmd, hub: base.hub, views };
}
