import { changelogNotes } from "../../scripts/generate-latest-json.mjs";
import { turnActivity, USAGE_COMMITS, usageStats } from "./usage.mjs";
// 新手手册与 README 的配图场景：全部为虚构数据，只供截图工具使用，不进正式产物。
// 用法：pnpm test:visual --set manual --size 1440x900 --dpr 1.25 --out <目录>
const MIN = 60e3, H = 60 * MIN, D = 24 * H, MB = 1024 * 1024;
const TEAM = "sp-team", LOCAL = "sp-local", URL_ = "https://hub.example.com", DOC = "https://demo.feishu.cn/";

/** 不可扫描的示意二维码。 */
function fakeQr() {
  const n = 29, on = new Set();
  let seed = 7;
  for (let y = 0; y < n; y++) for (let x = 0; x < n; x++) if ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648 > 0.52) on.add(`${x},${y}`);
  for (const [ox, oy] of [[0, 0], [n - 7, 0], [0, n - 7]]) {
    for (let y = -1; y < 8; y++) for (let x = -1; x < 8; x++) {
      const ring = x >= 0 && y >= 0 && x < 7 && y < 7 && (x % 6 === 0 || y % 6 === 0 || (x > 1 && x < 5 && y > 1 && y < 5));
      ring ? on.add(`${ox + x},${oy + y}`) : on.delete(`${ox + x},${oy + y}`);
    }
  }
  const cells = [...on].map((k) => k.split(",")).filter(([x, y]) => x < n && y < n && x >= 0 && y >= 0).map(([x, y]) => `M${x} ${y}h1v1h-1z`).join("");
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="-2 -2 ${n + 4} ${n + 4}" shape-rendering="crispEdges"><path fill="#fff" d="M-2-2h${n + 4}v${n + 4}h-${n + 4}z"/><path fill="#111" d="${cells}"/></svg>`;
}

export function buildManual(now) {
  const ago = (ms) => now - ms;
  const stamp = { created_at: ago(20 * D), updated_at: ago(H), rev: 1 };
  const people = [["m1", "管理员老王", "admin"], ["m2", "研发爱丽丝", "member"], ["m3", "研发小博", "member"], ["m4", "产品小美", "member"], ["m5", "测试戴安娜", "member"]];
  const me = (i) => ({ id: people[i][0], username: ["admin", "alice", "bob", "xiaomei", "diana"][i], display_name: people[i][1], name: people[i][1], role: people[i][2], is_owner: i === 0 });
  const projDef = [["p1", "支付网关", "pay-gateway"], ["p2", "核心风控", "core-risk"], ["p3", "对账后台", "reconcile-web"]];
  const projects = projDef.map(([id, name, slug]) => ({
    id, space_id: TEAM, name, remote_url: `https://git.example.com/demo/${slug}.git`, hub_project_id: id, hub_slug: slug, ...stamp,
    local_path: id === "p3" ? null : `D:\\work\\${slug}`, default_workspace_mode: "worktree", worktree_preflight: null, group_id: null, merged_ids: [],
  }));
  const hubProjects = projDef.map(([id, name, slug], i) => ({
    id, slug, name, repo_key: slug, sanitized_remote: `git.example.com/demo/${slug}`, multi_assignee_enabled: true, visibility: i === 1 ? "private" : "team", drift_policy: i === 1 ? "block" : "warn_confirm",
    allow_unpushed_patch: false, archived_at: null, created_by: "m1", created_at: ago(40 * D), updated_at: ago(D), my_role: "maintainer", is_member: true, member_count: 5 - i, default_env_key: "prod", active_env_count: 2,
  }));

  // ---- 任务 ----
  const taskDef = [
    ["t1", "#H-12 支付回调签名窗口校验确认", "attention", 4 * MIN, "p1", "codex", "gpt-5.4", "waiting_input", "dp/pay-sign-window", 42, 11],
    ["t2", "订单导出超过 10 万行偶发空列排查", "active", MIN / 2, "p1", "claude", "claude-sonnet", "running", "dp/export-empty-col", 18, 3],
    ["t3", "补齐支付回调幂等键与超时退避单测", "done", 15 * MIN, "p1", "codex", "gpt-5.4", "completed", "fix/pay-idempotent", 128, 34],
    ["t4", "优化结算对账脚本并发分页查询", "done", 3 * H, "p1", "claude", "claude-sonnet", "completed", "perf/reconcile-page", 86, 22],
    ["t5", "风控规则引擎新增限流阈值配置项", "done", 25 * H, "p2", "codex", "gpt-5.4", "completed", "feat/risk-limit", 54, 9],
  ];
  const tasks = taskDef.map(([id, title, status, a, project_id]) => ({ id, space_id: TEAM, project_id, title, title_source: "user", status, scratch: false, pinned: false, archived_at: null, last_activity_at: ago(a), created_at: ago(a + 2 * H), updated_at: ago(a), rev: 1, origin_device: "dev1" }));
  const source = { kind: "feishu", name: "产品小美", group: "产研联调群", capsule_id: "c12", capsule_no: 12, space_id: TEAM };
  const briefs = taskDef.map(([task_id, , status, a, , engine, model, turn_status, branch, additions, deletions], i) => ({
    task_id, engine, model, exec_device: "dev1", branch, turns: 2, turn_status, started_at: ago(a + 6 * MIN), ended_at: status === "active" ? null : ago(a), failure_message: null, additions, deletions, source: i ? null : source, awaiting_confirmation: false,
  }));
  const turn = (id, status, prompt) => ({ id, session_id: "s1", ordinal: 1, intent: "chat", status, prompt, engine_turn_id: null, failure_kind: null, failure_message: null, started_at: ago(12 * MIN), ended_at: ago(6 * MIN), created_at: ago(12 * MIN) });
  const session = (task_id, engine, branch) => ({ id: "s1", task_id, engine, engine_thread_id: "th", exec_device: "dev1", workspace_mode: "worktree", cwd: "D:\\MiaomoWork\\wt\\pay", branch, base_commit: "1dc6d8f0a1b2", status: "idle", ...stamp });
  const item = (seq, kind, payload) => ({ id: `i${seq}`, session_id: "s1", turn_id: "u1", seq, kind, payload, created_at: ago(12 * MIN) + seq * 1e4 });
  const usage = [{ turn_id: "u1", model: "gpt-5.4", effort: "high", input: 18500, cached: 11200, output: 3400, reasoning: 900, total: 21900, calls: 4, last_context: 62000, peak_context: 71000, context_window: 200000 }];
  const say = (text) => ({ content: [{ type: "text", text }], text });
  const analysis = {
    source, fork: null, task: { ...tasks[0], title: "#H-12 支付回调超时缺少幂等重试" }, sessions: [session("t1", "codex", "dp/pay-sign-window")], turns: [turn("u1", "completed", "x")], usage,
    items: [
      item(1, "user_message", say("#H-12 支付回调超时缺少幂等重试\n\n压测环境触发支付回调超时重试时，偶发重复入账。请先只读分析根因并给出修复方案。")),
      item(2, "reasoning", { summary: ["先看 callback.rs 的去重逻辑"] }),
      item(3, "todo", { type: "planSnapshot", plan: ["定位重复入账根因", "核对重试与超时配置", "给出修复方案与影响范围"].map((step) => ({ step, status: "completed" })) }),
      item(4, "agent_message", { text: "### 只读定位结论\n\n1. **根因**：`src/callback.rs` 处理支付回调时未按 `order_no + event_id` 去重，外部超时重试触发重复记账。\n2. **修复方案**：新增联合幂等键校验并配置 `connect_timeout=5s / total_timeout=15s`，补充 3 组回归单测。\n3. **影响范围**：仅涉及 `src/callback.rs` 与 `tests/callback_idempotent.rs`，符合 `.ai/rules/timeout-retry.md` 规范。" }),
    ],
  };
  const quote = "命中重复通知直接返回 200 OK 且不重复入账";
  const edited = {
    source: null, fork: null, task: { ...tasks[2], title: "REQ-01 支付回调补齐幂等去重与 15s 超时退避" }, sessions: [session("t3", "codex", "feat/pay-idempotent")], turns: [turn("u1", "completed", "x")], usage,
    items: [
      item(1, "user_message", say("按 REQ-01 补齐支付回调幂等去重，重试总超时 15 秒，并补充回归单测。")),
      item(2, "agent_message", { text: `已完成 \`src/callback.rs\` 幂等去重改造并补充回归测试：\n\n1. 新增 \`(order_no, event_id)\` 联合唯一幂等键校验，${quote}。\n2. 将外部请求配置为 \`connect_timeout = 5s\`、\`total_timeout = 15s\`，并增加指数退避。\n3. 新增 \`tests/callback_idempotent.rs\` 3 组回归用例，本地测试全部通过。` }),
    ],
  };
  const files = [["src/callback.rs", "M", 56, 12], ["tests/callback_idempotent.rs", "A", 66, 0], ["src/config.rs", "M", 6, 7]].map(([path, status, additions, deletions]) => ({ path, status, additions, deletions, binary: false }));

  // ---- Agent ----
  const agentDef = [["codex", "Codex", "OpenAI", "codex_app_server", "0.118.0", true], ["claude", "Claude Code", "Anthropic", "claude_stream", "2.1.14", true], ["gemini", "Gemini CLI", "Google", "acp", "0.24.2", true], ["opencode", "OpenCode", "OpenCode", "acp", "0.9.6", false]];
  const agents = agentDef.map(([id, name, vendor, driver, , enabled]) => ({ id, name, vendor, builtin: true, enabled, driver, command: null, args: [], default_model: null, default_effort: null, custom_models: [] }));
  const scan = agents.map((a, i) => ({ ...a, driver_label: "原生驱动", explorer_tier: "native_explorer", found: true, binary_path: `C:\\tools\\${a.id}.exe`, version: agentDef[i][4], install_hint: "", login_hint: "" }));
  const versions = agents.map((a, i) => ({ id: a.id, name: a.name, found: true, binary_path: null, current_raw: agentDef[i][4], current_version: agentDef[i][4], latest_version: agentDef[i][4], has_update: false, status: "up_to_date", source_label: null, release_url: null, install_method: null, can_upgrade: false, upgrade_command: null, error: null, checked_at: ago(H) }));

  // ---- 胶囊 ----
  const cap = (id, no, title, o = {}) => ({
    id, no, from_user: "m4", from_name: "产品小美", to_user: null, to_name: null, title, body: "压测环境触发支付回调超时重试时，偶发重复入账。请按 order_no + event_id 做幂等去重，重试超时控制在 15 秒内，并补充回归单测。",
    project_id: "p1", project_name: "支付网关", project_remote: "git.example.com/demo/pay-gateway", task_title: null, status: "pool", dispatch_status: null, source_kind: "feishu_record", source_ref: null, source_url: `${DOC}base/AppPayDemo`,
    source_meta: { sender_name: "产品小美", chat_name: "产研联调群", binding_title: "支付网关缺陷跟踪表", table_name: "缺陷跟踪表", reporter_name: "产品小美", feishu_status: "待处理" }, claimed_at: null, can_cancel: true, category: "bug", created_at: ago(2 * MIN), updated_at: ago(2 * MIN), comments: 0, context: null, ...o,
  });
  const caps = [
    cap("c12", 12, "支付回调超时缺少幂等重试"),
    cap("c11", 11, "对账后台新增回调异常明细导出 CSV", { body: "支持按日期与状态筛选导出异常明细，提供单笔手动触发补偿重试按钮并记录操作日志。", project_id: "p3", project_name: "对账后台", source_kind: "feishu_mention", category: "requirement", created_at: ago(16 * MIN), updated_at: ago(16 * MIN) }),
    cap("c10", 10, "发版前核对网关超时配置", { body: "上线窗口前请确认连接超时 5 秒、总超时 15 秒已在预发环境生效。", from_user: "m3", from_name: "研发小博", source_kind: "manual", source_url: null, source_meta: null, category: "ops", created_at: ago(50 * MIN), updated_at: ago(50 * MIN) }),
  ];
  const claimed = { ...caps[0], to_user: "m2", to_name: "研发爱丽丝", status: "accepted", claimed_at: ago(9 * MIN), created_at: ago(40 * MIN), updated_at: ago(9 * MIN) };

  // ---- 团队 ----
  const contacts = people.map(([id], i) => ({ ...me(i), id, disabled: false, last_seen: i === 4 ? null : ago(i * 3 * MIN), online: i < 4, feishu_bound: true, feishu_name: people[i][1], feishu_open_id_tail: ["9a03", "4c18", "77be", "d1f0", "08e2"][i] }));
  const activity = [
    ["claim", "已认领", "研发爱丽丝认领了 #H-12 并启动只读分析", "支付回调超时缺少幂等重试", "研发爱丽丝", 9 * MIN, "p1", "manual"],
    ["intake", "飞书提单", "产品小美在群里提单 #H-12「支付回调超时缺少幂等重试」", "产研联调群", "产品小美", 40 * MIN, "p1", "feishu_mention"],
    ["pool", "待认领", "对账后台新增回调异常明细导出 CSV", "已进入待认领池", "产品小美", 70 * MIN, "p3", "feishu_record"],
    ["capsule", "接力", "研发小博发来胶囊 #H-10「发版前核对网关超时配置」", "运维 · 待接收", "研发小博", 3 * H, "p1", "manual"],
    ["kb", "知识沉淀", "同步了团队知识库「发版前回归核对 SOP」", "新增 1 篇", "研发爱丽丝", 5 * H, "p1", "repo_sync"],
  ].map(([kind, badge, title, summary, actor_name, a, project_id, source_kind], i) => ({ id: `a${i}`, kind, ref_id: `r${i}`, badge, title, summary, status: "", source_kind, actor_id: `x${i}`, actor_name, from_user: null, to_user: null, related_to_me: true, project_id, project_name: projDef.find((p) => p[0] === project_id)[1], source_url: null, at: ago(a) }));
  const logs = [
    ["研发爱丽丝", "capsule.release", { no: 9, role_label: "认领人" }], ["测试戴安娜", "capsule.release_denied", { no: 12, reason: "仅当前处理人或项目管理员可释放回待认领池" }],
    ["研发小博", "capsule.cancel_denied", { no: 12, reason: "仅认领人、提单人或管理员可取消/停止" }], ["测试戴安娜", "capsule.analyze_denied", { no: 11, reason: "仅当前认领人可启动只读分析" }],
    ["产品小美", "capsule.cancel", { no: 8, role_label: "提单人", reason: "重复提单" }], ["测试戴安娜", "capsule.claim_denied", { no: 11, reason: "未绑定团队飞书账号" }],
    ["研发爱丽丝", "store.publish", { name: "团队安全提交与代码规范" }], ["管理员老王", "project.member_add", { name: "研发小博", project_name: "核心风控", to: "developer" }],
    ["管理员老王", "project.member_add", { name: "研发爱丽丝", project_name: "支付网关", to: "maintainer" }], ["管理员老王", "project.member_add", { name: "研发小博", project_name: "支付网关", to: "developer" }],
    ["测试戴安娜", "member.join", { name: "测试戴安娜", role: "member" }], ["产品小美", "member.join", { name: "产品小美", role: "member" }], ["研发小博", "member.join", { name: "研发小博", role: "member" }],
  ].map(([actor_name, action, detail], i) => ({ seq: 99 - i, target_id: `x${i}`, at: ago((i * 17 + 3) * MIN), actor_name, action, target_kind: "", detail }));
  const invites = [
    ["DP-DEMO-8KZF", 5, 2, 47 * H, "active", ["p1", "p3"]], ["DP-DEMO-4M9Q", 1, 0, 11 * H, "active", ["p1"]], ["DP-DEMO-1X7Z", 3, 3, 20 * H, "used_up", ["p1"]],
  ].map(([code, max_uses, used, left, status, project_ids]) => ({ code, role: "member", max_uses, used, expires_at: now + left, created_at: ago(D), created_by: "m1", created_by_name: "管理员老王", revoked_at: null, project_ids, status }));
  const store = [
    ["st1", "rule", "团队安全提交与代码规范", "全员通用规则：禁止提交密钥与未脱敏配置，提交信息遵循 Conventional Commits。", "general", null, ["codex", "claude"], 3, true],
    ["st2", "mcp", "核心风控只读 MCP 模板", "仅私有项目成员可见，密钥由成员本机填写，Hub 不存明文。", "project", "核心风控", null, 1, false],
    ["st3", "skill", "发布前接口回归走查技能", "一键核对接口变更、幂等键与回滚开关，生成发布走查清单。", "general", null, ["codex"], 2, true],
  ].map(([id, kind, name, summary, scope, project_name, ag, latest_version, recommended], i) => ({ id, kind, scope, project_id: project_name && "p2", project_name, slug: id, name, summary, author_id: "m2", author_name: i === 2 ? "管理员老王" : "研发爱丽丝", author_active: true, forked_credit: null, latest_version, agents: ag, has_script: false, status: "listed", security: false, status_reason: null, recommended, created_at: ago(9 * D), updated_at: ago((i * 14 + 4) * H), can_edit: true, can_moderate: true }));
  const storage = {
    policy: { max_file_bytes: 10 * MB, max_capsule_bytes: 30 * MB, max_capsule_files: 6, max_team_bytes: 1024 * MB, retention_days: 30, warn_percent: 80, updated_at: ago(D) },
    usage: { used_bytes: 143 * MB, cipher_bytes: 146 * MB, logical_bytes: 218 * MB, dedup_saved_bytes: 75 * MB, object_count: 124, attachment_count: 186, orphan_objects: 3, usage_percent: 14, warning_triggered: false },
    top_capsules: [["c12", 12, "支付回调超时缺少幂等重试", "accepted", "支付网关", 4, 18.5, H], ["c9", 9, "压测环境死信队列积压排查", "done", "支付网关", 3, 14, 2 * D], ["c7", 7, "对账后台大表导出内存峰值分析", "done", "对账后台", 2, 9, 5 * D]].map(([capsule_id, no, title, status, project_name, attachment_count, mb, a]) => ({ capsule_id, no, title, status, project_name, attachment_count, total_bytes: mb * MB, updated_at: ago(a) })),
    snapshot_inline_limit_bytes: MB,
  };

  // ---- 飞书 ----
  const guide = { scopes_import_json: { scopes: { tenant: ["im:message"] } }, events: ["im.message.receive_v1"], callbacks: ["card.action.trigger"] };
  const status = (o = {}) => ({ state: "connected", reason: null, stage: null, brand: "feishu", bot_open_id: "ou_demo", bot_name: "派活助手", connected_at: ago(D), last_attempt_at: ago(D), last_error: null, last_error_code: null, next_retry_at: null, last_event_at: ago(5 * MIN), events_received: 42, reconnects: 0, ...o });
  const capsOn = { mode: "configured", app_id_configured: true, oauth_configured: false, callback_configured: true, signature_enforced: true, callback_path: "/api/feishu/events/callback", ws_enabled: true, brand: "feishu", app_id_tail: "c0de", app_display_name: "派活助手", oauth_redirect_confirmed: false, scope_confirmed: true };
  const cfgOn = { app_id: "cli_demo00c0de", has_app_secret: true, has_verification_token: true, has_encrypt_key: true, storage_backend: "encrypted", callback_path: "/api/feishu/events/callback", updated_at: ago(D), updated_by: "m1", updated_by_name: "管理员老王", ws_enabled: true, brand: "feishu", app_display_name: "派活助手", oauth_redirect_confirmed: false, scope_confirmed: true };
  const capsOff = { ...capsOn, mode: "unconfigured", app_id_configured: false, app_id_tail: null, scope_confirmed: false, ws_enabled: false };
  const cfgOff = { ...cfgOn, app_id: "", has_app_secret: false, has_verification_token: false, has_encrypt_key: false, scope_confirmed: false, ws_enabled: false, app_display_name: null };
  const chats = [{ chat_id: "oc1", name: "产研联调群" }, { chat_id: "oc2", name: "支付网关值班群" }];
  const onboard = (o = {}) => ({ visibility: "open", pending_review: false, scope_confirmed: true, chats, chats_ok: true, bot_name: "派活助手", console_url: "https://open.feishu.cn/app", ...o });
  const bind = (i) => ({ binding: { user_id: people[i][0], open_id: `ou_demo${contacts[i].feishu_open_id_tail}`, union_id: null, tenant_key: null, feishu_name: people[i][1], avatar_url: null, bound_at: ago(D), updated_at: ago(D) }, identity: { real_feishu_name: people[i][1], open_id_tail: contacts[i].feishu_open_id_tail, name_mismatch: false } });
  const diagOk = { checked_at: ago(MIN), brand: "feishu", app_id: "cli_demo00c0de", bot_name: "派活助手", bot_open_id: "ou_demo", overall_ok: true, checks: [["conn", "长连接", "实时在线"], ["scope", "权限", "权限齐全"], ["chat", "群聊", "已进 2 个群"]].map(([id, title, summary]) => ({ id, title, status: "ok", summary, fix_steps: [] })), chats, docs: [], console_version_url: "", console_auth_url: "", console_security_url: "" };
  const ping = (st) => ({ ping_id: "pg1", message_id: "om1", status: st, sent_at: ago(MIN), expires_at: now + 9 * MIN, confirmed_at: st === "confirmed" ? ago(MIN) : null, confirmed_by: null, last_verified_at: st === "confirmed" ? ago(MIN) : null });
  const reg = { session_id: "qr1", qr_url: "https://example.com/demo-qr", qr_svg: fakeQr(), expires_at: now + 292e3, interval_secs: 60, brand: "feishu" };
  const botCfg = (o = {}) => ({ enabled: true, app_id: "cli_demo0a11ce", has_app_secret: true, brand: "feishu", owner_open_id: "ou_alice4c18", owner_name: "研发爱丽丝", default_project_id: null, allow_others: false, storage_backend: "keyring", status: status({ bot_name: "Miaomo 个人派活助手" }), pairing: null, manual_guide: guide, ...o });
  const botNone = botCfg({ enabled: false, app_id: "", has_app_secret: false, owner_open_id: null, owner_name: null, status: status({ state: "disconnected", bot_name: null, connected_at: null }) });
  const link = (state) => ({ state, doc_app_tail: null, can_rollback: false, reuse_dismissed: false });
  const teamHub = (i, o = {}) => ({
    "GET /api/feishu/config": { config: cfgOn, capabilities: capsOn }, "GET /api/feishu/capabilities": { feishu: capsOn }, "GET /api/feishu/bot/status": { status: status(), manual_guide: guide, dispatches: [] },
    "GET /api/feishu/oauth/binding": bind(i), "POST /api/feishu/bot/onboarding": onboard(), "POST /api/feishu/bot/diagnostics": diagOk, "GET /api/feishu/bot/verify/status": ping("confirmed"), "POST /api/feishu/bot/verify/send": ping("sent"),
    "POST /api/feishu/binding/pair/start": { code: "246810", expires_at: now + 592e3, command_hint: "绑定 246810", bot_name: "派活助手", bot_connected: true, ws_enabled: true, brand: "feishu" },
    "POST /api/feishu/bot/register/begin": { registration: reg }, "POST /api/feishu/bot/register/poll": { status: "pending" }, ...o,
  });
  const role = (i) => {
    const u = { space_id: TEAM, team_id: "team-demo", name: "全链路演练团队", url: URL_, connected: true, user: me(i), require_commit_hook: false };
    return { hub_spaces: [u], hub_state: u };
  };
  const solo = { list_spaces: [{ id: LOCAL, kind: "local", name: "个人空间", hub_url: null, ...stamp }], hub_spaces: [], hub_state: { url: null, connected: false, user: null }, list_tasks: [], task_briefs: [], list_projects: [], pending_approvals: [], feishu_mention_sources: [] };

  const fsBind = (id, title, doc_type, kind, tables) => ({ id, project_id: "p1", doc_url: `${DOC}${doc_type === "docx" ? "docx" : "base"}/${id}`, doc_type, doc_token: id, table_id: null, view_id: null, kind, title, tables, sync_to_kb: true, kb_path: `docs/feishu/${id}.md`, poll_enabled: true, last_polled_at: ago(3 * MIN), last_synced_at: ago(3 * MIN), last_revision: "12", last_error: null, ...stamp });
  const fsBindings = [
    fsBind("docxPayPrd02", "支付回调幂等与对账补偿二期 PRD", "docx", "requirement", []),
    fsBind("AppPayDemo", "支付网关研发协作多维表", "bitable", "buglist", [{ table_id: "tbl1", name: "缺陷跟踪表", kind: "buglist", record_count: 12 }, { table_id: "tbl2", name: "需求池总表", kind: "requirement", record_count: 8 }]),
  ];
  const fsItem = (id, table, name, type, title, content, author, a, mentioned = true) => ({ id, binding_id: "AppPayDemo", project_id: "p1", table_id: table, table_name: name, source_kind: "record", external_id: id, item_type: type, title, content, author_name: author, author_open_id: null, mentioned_me: mentioned, source_closed: false, status: "open", source_url: `${DOC}base/AppPayDemo?table=${table}`, revision_hash: id, linked_task_id: null, raw_meta: null, source_updated_at: ago(a), first_seen_at: ago(a), updated_at: ago(a) });
  const fsItems = [
    fsItem("rec1", "tbl1", "缺陷跟踪表", "bug", "回调验签时间窗边界误判", "压测时 300 秒边界请求被判为过期，请核对时间窗比较条件并补充边界单测。", "测试戴安娜", 35 * MIN),
    fsItem("rec2", "tbl2", "需求池总表", "requirement", "对账后台新增回调异常明细导出与重试按钮", "支持按日期与状态筛选导出 CSV，触发单笔重试需二次确认并计入操作日志。", "产品小美", H),
    fsItem("rec3", "tbl2", "需求池总表", "requirement", "回调失败连续超过 5 次触发飞书告警", "5 分钟内同一商户连续失败 5 次时告警，15 分钟内不重复提醒。", "产品小美", 2 * H, false),
  ];
  const prd = `# 支付回调幂等与对账补偿二期 PRD\n\n## 2.1 回调幂等与超时\n压测环境触发支付回调超时重试时，偶发重复入账。\n要求：按 order_no + event_id 联合幂等去重；连接超时 5s、总超时 15s，并补充回归单测。\n\n## 2.2 对账后台异常补偿\n运营后台支持按日期与状态筛选导出 CSV，提供单笔手动触发补偿重试按钮，点击需二次确认并记录操作日志。\n\n## 2.3 异常连续失败告警\n5 分钟内同一商户回调失败 >= 5 次时，自动发送飞书群提醒，15 分钟内防重复提醒。\n`;
  const draft = (code, title, description, acceptance_criteria, source_quote, source_anchor, suggested_end, suggested_module, priority, directed) => ({ code, title, description, acceptance_criteria, source_quote, source_anchor, suggested_end, suggested_module, priority, dispatch_mode: directed ? "directed" : "pool", assignee_user_id: directed ? "m2" : null, assignee_name: directed ? "研发爱丽丝" : null, assignee_open_id: null });
  const drafts = [
    draft("REQ-01", "支付回调补齐 order_no + event_id 幂等去重与 15s 超时退避", "回调入口按联合幂等键去重，避免渠道超时重发导致重复入账；总超时上限 15s。", ["重复回调返回 200 且仅入账 1 次", "单次外部请求连接超时 5s、总超时 15s"], "支付回调回调必须具备幂等去重能力，超时控制在 15 秒内。", "2.1 回调幂等与超时", "后端服务", "src/callback.rs", "P0", true),
    draft("REQ-02", "对账后台新增回调异常明细导出与单笔重试按钮", "运营可在对账后台筛选回调异常订单，导出 CSV 并一键触发补偿重试。", ["支持按日期与状态筛选导出 CSV", "触发重试前二次确认并记录操作日志"], "运营后台支持按日期与状态筛选导出 CSV，提供单笔重试按钮。", "2.2 对账后台异常补偿", "管理端", "web/reconcile", "P1", false),
  ];
  drafts[0].source_quote = "支付回调必须具备幂等去重能力，超时控制在 15 秒内。";
  const reqItem = (i, no, st, who, o = {}) => ({ id: `ri${i}`, batch_id: "rb1", ...draft(`REQ-0${i}`, ...[["支付回调补齐 order_no + event_id 幂等去重与 15s 超时退避"], ["对账后台新增回调异常明细导出与单笔重试按钮"], ["回调失败连续超过 5 次自动触发飞书群提醒"]][i - 1], "", ["可验证"], "", null, i === 2 ? "管理端" : "后端服务", ["src/callback.rs", "web/reconcile", "src/alert.rs"][i - 1], `P${i - 1}`, i !== 2), bitable_record_id: `rec${i}`, bitable_url: `${DOC}base/AppPayDemo`, bitable_status: "written", bitable_error: null, capsule_id: `cr${i}`, capsule_no: no, capsule_status: st, current_assignee_id: who && "m2", current_assignee_name: who, claimed_at: null, capsule_updated_at: ago(H), last_writeback: { ok: true, stage: st, at: ago(H) }, created_at: ago(2 * H), updated_at: ago(H), ...o });
  const batches = [{ id: "rb1", project_id: "p1", title: "支付回调幂等与对账补偿二期 PRD · 需求拆解", source_kind: "feishu_doc", source_title: "支付回调幂等与对账补偿二期 PRD", source_url: `${DOC}docx/docxPayPrd02`, binding_id: "hb1", created_by: "m1", created_by_name: "管理员老王", confirmed_at: ago(2 * H), created_at: ago(2 * H), updated_at: ago(H), items: [reqItem(1, 15, "accepted", "研发爱丽丝"), reqItem(2, 16, "pool", null), reqItem(3, 17, "done", "研发小博")] }];

  // ---- 需求偏离 ----
  const criteria = [["AC-1", "回调入口按 order_no + event_id 去重，重复回调返回 200 且不重复入账"], ["AC-2", "重试连接超时 5s、总超时 15s，补充对应单测"], ["AC-3", "本次变更仅限支付回调模块，不修改风控策略配置"]].map(([id, text]) => ({ id, text, required: true }));
  const spec = { task_id: "t3", source: "manual", requirement_id: "REQ-01", requirement_title: "支付回调补齐幂等去重与 15s 超时退避", requirement_summary: "压测回调超时重试时避免重复入账，仅调整回调与超时配置模块。", baseline_doc_path: "docs/prd/pay-callback-v2.md", baseline_hash: "a3f9c28b5d41e07f", baseline_snapshot: null, feishu_item_id: null, acceptance_criteria: criteria, allowed_paths: ["src/callback.rs", "src/config.rs", "tests/**"], forbidden_paths: ["src/risk/**", "migrations/**"], created_at: ago(2 * H), updated_at: ago(H) };
  const report = {
    id: "dr1", task_id: "t3", project_id: "p1", trigger: "pre_commit", requirement_id: "REQ-01", requirement_title: spec.requirement_title, target_branch: "feat/pay-idempotent", base_commit: "1dc6d8f0", head_commit: "f93df5f2a1", changed_files: ["src/callback.rs", "tests/callback_idempotent.rs", "src/risk/threshold.rs"],
    deterministic_checks: [["requirement_id", "需求单号绑定", "pass", "已关联需求 REQ-01 并匹配提交上下文", []], ["path_scope", "改动路径范围", "drift", "检测到 1 个文件触碰禁止改动路径 src/risk/**", ["src/risk/threshold.rs（命中禁止路径 src/risk/**）"]], ["baseline_hash", "基线文档哈希", "pass", "docs/prd/pay-callback-v2.md 哈希一致（a3f9c28b）", []]].map(([rule, label, s, message, evidence]) => ({ rule, label, status: s, message, evidence })),
    ai_audit: { agent: "codex", model: "gpt-5.4", status: "completed", summary: "前两条验收标准已满足，但 Diff 中顺手修改了风控阈值文件 src/risk/threshold.rs，超出本次需求范围。", items: [["compliant", "src/callback.rs:42-68 已增加联合幂等键检查并在重复命中时提前返回 OK。", null], ["compliant", "src/callback.rs:19 已配置 connect_timeout=5s, timeout=15s；tests/callback_idempotent.rs 覆盖 3 组用例。", null], ["drifted", "Diff 修改了 src/risk/threshold.rs 第 14 行默认阈值（500 -> 800），未在原需求范围内。", "撤回风控目录改动，或先走需求变更流程更新基线文档并请负责人确认。"]].map(([verdict, evidence, suggestion], i) => ({ criterion_id: criteria[i].id, criterion_text: criteria[i].text, verdict, evidence, suggestion })), extra_scope_findings: ["src/risk/threshold.rs 属于风控子模块，建议拆出独立需求或先更新需求基线。"], error: null },
    overall_status: "drifted", enforcement_mode: "warn_confirm", user_action: "pending", user_note: null, kb_doc_path: null, created_at: ago(2 * MIN), updated_at: ago(2 * MIN),
  };

  // ---- 知识库 ----
  const kb = (path, title, category, tags, summary, a, o = {}) => ({ path, root: path.split("/").slice(0, -1).join("/"), source_kind: "docs", scope: "", title, category, policy: "normal", weight: 1, tags, covers: [], inferred: false, summary, updated_at: ago(a), verified: "2026-12-20", freshness: { state: "fresh", changed: [] }, api: null, ...o });
  const entries = [
    kb("apps/pay/.ai/rules/timeout-retry.md", "支付子项目超时与幂等重试铁律", "rule", ["pay", "timeout", "idempotency"], "支付网关请求超时与幂等约束", 2 * D, { source_kind: "ai", scope: "apps/pay", policy: "priority", covers: ["apps/pay/src/checkout.rs"], freshness: { state: "stale", changed: ["apps/pay/src/checkout.rs"] } }),
    kb("docs/sop/release-checklist.md", "发版前回归核对 SOP", "sop", ["release", "sop"], "发版前逐项核对清单", 3 * D),
    kb("docs/feishu/docxPayPrd02.md", "支付回调幂等与对账补偿二期 PRD", "contract", ["prd", "callback"], "二期需求基线", D),
    kb("docs/pitfalls/callback-replay.md", "支付回调重放导致重复入账复盘", "pitfall", ["callback", "outbox"], "故障经过与防护措施", 5 * D),
    kb("docs/architecture/pay-overview.md", "支付网关整体架构", "architecture", ["pay", "overview"], "模块边界与数据流", 8 * D),
    kb("docs/decisions/0007-idempotency-key.md", "幂等键选型：order_no + event_id", "decision", ["adr"], "为什么不用请求体哈希", 9 * D),
  ];
  const docs = { has_docs_dir: true, has_ai_dir: true, has_kb_dirs: true, has_overview: true, has_changelog: true, has_agents_md: true, has_agent_rules: true, has_sop: true, kb_roots: [{ path: "docs", kind: "docs", scope: "" }, { path: "apps/pay/.ai", kind: "ai", scope: "apps/pay" }], files: entries.map((e) => e.path) };
  const docText = "# 支付子项目超时与幂等重试铁律\n\n> 来源：子项目遗留 `.ai/`（`apps/pay/.ai/rules/timeout-retry.md`）派活自动注入必读\n\n## 核心铁律\n\n1. 所有支付网关请求必须设置连接超时 5s、总超时 15s。\n2. 重试必须携带全局唯一 `Idempotency-Key`，严禁无幂等键盲目重试。\n3. 关联代码 `apps/pay/src/checkout.rs` 已发生变更，本文档已自动标黄提醒保鲜核对。\n\n## 推荐写法\n\n```rust\nlet client = HttpClient::builder()\n    .connect_timeout(Duration::from_secs(5))\n    .timeout(Duration::from_secs(15))\n    .build()?;\n```\n";
  const env = (env_key, label, branch_name, is_default) => ({ project_id: "p1", env_key, label, branch_name, state: "active", is_default, mapping_version: 1, sync_seq: 3, sort_order: is_default ? 0 : 1, head_commit: "1dc6d8f0", head_commit_at: ago(D), doc_count: 6, last_synced_at: ago(2 * H), last_synced_by: "研发爱丽丝", updated_at: ago(2 * H) });
  const envs = { project_id: "p1", default_env_key: "prod", can_manage: true, active_envs: [env("prod", "生产环境", "main", true), env("staging", "预发环境", "feat/pay", false)], candidate_envs: [] };
  const health = {
    total: 14, api_entries: 6, categories: [["rule", 4, 0], ["sop", 3, 0], ["decision", 3, 1], ["architecture", 2, 0], ["pitfall", 2, 1]].map(([category, count, stale]) => ({ category, count, stale })), fresh: 11, stale: 2, unlinked: 1, unknown: 0,
    modules: [["src/callback", ["src/callback.rs"], 3, 1], ["src/retry", ["src/retry.rs"], 2, 0], ["web/reconcile", ["web/reconcile/"], 1, 0], ["src/settlement", ["src/settlement/"], 0, 0]].map(([name, paths, d, stale]) => ({ name, paths, docs: d, stale })),
    refs: [["支付网关研发红线与提交流程", "rule", 28, 4], ["支付回调幂等与对账补偿二期 PRD", "contract", 15, 3], ["发版前回归核对 SOP", "sop", 11, 2]].map(([title, category, uses, links], i) => ({ path: `docs/r${i}.md`, title, category, uses, links })),
    unreferenced: 2, long_docs: [{ path: "docs/legacy.md", title: "历史全量接口归档文档", tokens: 6420, limit: 4000, bytes: 25800, reason: "budget" }],
  };
  const hist = [
    ["f93df5f2a1", "feat(callback): 补齐 order_no + event_id 联合幂等键与 15s 超时", "研发爱丽丝", H, ["v1.2.0"], "tag", "feat", ["backend"], 3],
    ["c81e728b54", "feat(reconcile): 回调异常明细导出 CSV 与跨端状态联动", "研发爱丽丝", D, [], "milestone", "feat", ["backend", "admin"], 6],
    ["8f14e45fce", "refactor(retry): 抽取指数退避策略与死信队列隔离", "研发小博", 4 * D, ["v1.1.0"], "tag", "refactor", ["backend"], 11],
    ["45c48cce2e", "fix(alert): 连续失败告警增加 15 分钟商户级防抖窗口", "研发小博", 6 * D, [], "normal", "fix", ["backend"], 2],
  ].map(([hash, subject, author, a, tags, importance, commit_kind, ends, file_count]) => ({ hash, short: hash.slice(0, 7), parents: ["0"], author, authored_at: ago(a), committed_at: ago(a), subject, tags, importance, importance_reason: importance === "tag" ? "版本标签" : importance === "milestone" ? "跨端功能" : null, commit_kind, ends, cross_end: ends.length > 1, end_file_counts: Object.fromEntries(ends.map((e) => [e, 2])), unmatched_files: 0, file_count, sample_files: ["src/callback.rs"] }));
  const ends = [{ id: "backend", name: "后端服务", paths: ["src/"], role: "backend", auto: true }, { id: "admin", name: "管理端", paths: ["web/"], role: "web", auto: true }];

  // ---- 用量、额度、提交 ----
  const win = (minutes, used, left) => ({ group: null, minutes, used_percent: used, left_percent: 100 - used, resets_at: now + left });
  const quotas = [["codex", "Codex", "Plus", 28, 41], ["claude", "Claude Code", "Pro", 16, 33]].map(([agent, name, plan, a, b]) => ({ agent, name, plan, allowed: true, reached: null, status: "ok", error: null, windows: [win(300, a, 3.2 * H), win(10080, b, 4.1 * D)], credits_unlimited: false, credits: null, resets: 0, observed_at: ago(MIN) }));
  const commits = [
    ["f93df5f2a1", "feat(callback): 补齐 order_no + event_id 联合幂等键与 15s 超时", "p1", 68 * MIN, ["feat/pay-idempotent", "main"]], ["a3f9c28b5d", "test(callback): 新增重复通知与超时退避回归单测", "p1", 92 * MIN, ["feat/pay-idempotent"]],
    ["c81e728b54", "feat(export): 回调异常明细支持按状态筛选与分页导出 CSV", "p2", 26 * H, ["main", "devpulse/recon-export"]], ["e4da3b7fbb", "fix(alert): 连续失败告警增加 15 分钟商户级防抖窗口", "p2", 3 * D, ["main"]],
    ["1679091c5a", "docs(kb): 沉淀支付回调幂等排查 SOP 与故障复盘", "p1", 4 * D, ["main"]], ["8f14e45fce", "refactor(retry): 抽取指数退避策略与死信队列隔离", "p1", 5 * D, ["main"]],
  ].map(([hash, subject, project_id, a, branches]) => ({ project_id, project_name: projDef.find((p) => p[0] === project_id)[1], hash, short: hash.slice(0, 7), subject, author: "研发爱丽丝", committed_at: ago(a), is_merge: false, branches }));
  const branch = (name, o = {}) => ({ name, remote: false, current: false, upstream: null, ahead: 0, behind: 0, head: "f93df5f2a1", subject: "", committed_at: ago(H), merged: false, checked_out: false, ...o });
  const git = {
    path: "D:\\work\\pay-gateway", status: { branch: "fix/pay-idempotent", head: "f93df5f2a1", upstream: "origin/fix/pay-idempotent", ahead: 1, behind: 0, staged: 0, unstaged: 0, untracked: 0, conflicted: [], merging: false, files: [] },
    branches: [branch("fix/pay-idempotent", { current: true, checked_out: true, upstream: "origin/fix/pay-idempotent", ahead: 1 }), branch("main", { merged: true, upstream: "origin/main" }), branch("feat/reconcile-export"), branch("origin/main", { remote: true })],
    commits: [["f93df5f2a1", "a3f9c28b5d", "fix(pay): 补齐支付回调 order_no + event_id 幂等防重与 15s 超时", "研发爱丽丝", H, ["HEAD -> fix/pay-idempotent"]], ["a3f9c28b5d", "82d7554aa0", "test(pay): 新增重复回调通知回归单测", "研发爱丽丝", 90 * MIN, []], ["82d7554aa0", "", "chore(init): 初始化支付网关演示基线", "管理员老王", 26 * H, ["main", "origin/main"]]].map(([hash, p, subject, author, a, refs]) => ({ hash, short: hash.slice(0, 7), parents: p ? [p] : [], author, committed_at: ago(a), subject, refs })),
  };

  // ---- 设置 ----
  const settings = { mode: "auto", default_agent: null, model: null, effort: null, extra_instructions: null, knowledge_off: false, kb_l0_max_tokens: 4000, kb_l1_max_tokens: 12000, kb_budget_customized: false, auto_scaffold_kb: true, auto_archive_enabled: true, auto_archive_days: 7, worktree_quota_mb: 10240, worktree_max_count: 20, worktree_auto_clean_enabled: true, worktree_auto_clean_limit: 10, drift_enforcement: "warn_confirm", stall_detection_enabled: true, readonly_wrap_up_calls: 25, readonly_stop_calls: 40, task_timeout_mins: 45, tool_timeout_mins: 10, expert_mode: false };
  const appInfo = { version: "0.2.187", build_tag: "v0.2.187", build_commit: "2abc99c0", device_id: "dev1", machine_name: "demo-workstation", data_dir: "D:\\Miaomo\\data", os: "windows", arch: "x86_64" };
  const gitProbe = { found: true, ok: true, version: "2.48.0", raw_output: "git version 2.48.0", error: null, longpaths_enabled: true, longpaths_state: "enabled" };
  const codexCfg = { config_path: "", config_dir: "", exists: true, status: "ok", issue_keys: [], can_auto_repair: false, summary: "配置正常", issues: [] };
  const envCheck = { checked_at: ago(MIN), app_version: "0.2.187", os: "windows", arch: "x86_64", git: gitProbe, default_agent: "codex", default_model: "gpt-5.4", default_effort: "high", codex_config: codexCfg, data_dir: "D:\\Miaomo\\data", exec_dir: "D:\\MiaomoWork", data_dir_on_c_drive: false, directories: [["data", "数据目录", "D:\\Miaomo\\data"], ["exec", "执行区目录", "D:\\MiaomoWork"]].map(([id, label, path]) => ({ id, label, path, exists: true, readable: true, writable: true, is_git_repo: null, ok: true })), feishu_local: { bot_enabled: false, bot_configured: false, bot_state: "disconnected", doc_configured: false, doc_oauth_bound: false }, hub_spaces: [{ space_id: TEAM, name: "全链路演练团队", url: URL_, connected: true, stream_mode: "sse", error: null }] };
  const storageInfo = { data_dir: "D:\\Miaomo\\data", default_dir: "D:\\Miaomo\\data", configured_dir: null, from_env: false, on_c_drive: false, should_prompt_location: false, suggested_dir: null, usage: { total_bytes: 23 * MB, total_files: 58, db_bytes: 14 * MB, worktrees_bytes: 0, attachments_bytes: 6 * MB, other_bytes: 3 * MB }, data_only_bytes: 23 * MB, data_only_files: 58, exec_dir: "D:\\MiaomoWork", exec_configured: true, suggested_exec_dir: null, exec_roots: [{ dir: "D:\\MiaomoWork", current: true, available: true, bytes: 162 * MB, files: 584, worktrees_bytes: 148 * MB }] };
  const quota = { quota_mb: 10240, quota_bytes: 10240 * MB, used_bytes: 162 * MB, worktree_count: 3, max_count: 20, auto_clean_enabled: true, auto_clean_limit: 10, over_quota: false, over_count: false, reclaimable_bytes: 0, reclaimable_count: 0, entries: [], checked_at: ago(MIN) };
  const tool = (name) => ({ name, description: name, read_only: true, reason: "" });
  const conn = (id, name, o) => ({ id, name, server_name: name, enabled: true, transport: "mcp_http", url: "", command: "", args: [], auth_mode: "keyring", token_env_var: "", env_var_present: true, token_configured: true, credential_error: null, readonly_only: true, project_scope: "all", enabled_project_ids: [], discovered_tools: [tool("search_docs"), tool("read_doc")], last_checked_at: ago(10 * MIN), last_error: null, legacy_source: null, grafana: null, created_at: ago(9 * D), updated_at: ago(D), ...o });
  const connectors = { credential_backend: "windows", credential_backend_label: "Windows 凭据管理器", windows_env_settings_supported: true, connectors: [conn("k1", "内部接口文档中心（MCP）", { url: "https://mcp.example.com/api-docs", project_scope: "selected", enabled_project_ids: ["p1"] }), conn("k2", "本地 SQLite 只读排查工具", { transport: "mcp_stdio", command: "uvx", args: ["mcp-server-sqlite", "--read-only"], auth_mode: "env_var", token_env_var: "DEMO_MCP_TOKEN", discovered_tools: [tool("query")] })] };
  const sync = { enabled: false, target: "git@github.com:demo-user/miaomo-sync.git", device_name: "demo-workstation", share_task_titles: true, last_ok_at: ago(5 * MIN), last_error: null, last_compact_at: ago(2 * D), history_commits: 48, keep_recent_commits: 20, compact_trigger_commits: 200, devices: { dev1: { seq: 9, name: "demo-workstation", last_push_at: ago(5 * MIN) }, dev2: { seq: 4, name: "demo-laptop", last_push_at: ago(2 * H) } }, conflicts: [] };
  const release = { tag_name: "v0.2.187", version: "0.2.187", name: "Miaomo v0.2.187", body: changelogNotes("v0.2.187"), html_url: "https://github.com/Timonx-xx/miaomo/releases/tag/v0.2.187", published_at: null, prerelease: false, asset: { name: "Miaomo_0.2.187_x64-setup.exe", size: 18 * MB, download_url: "", target: "windows-x86_64", signed: true } };
  const update = { current_version: "0.2.186", current_tag: "v0.2.186", current_commit: "c5872f06", repo: "Timonx-xx/miaomo", include_prerelease: false, has_update: true, dismissed: false, checked_at: ago(MIN), manual_download_url: "https://github.com/Timonx-xx/miaomo/releases/latest", latest: release };
  const diagSnapshot = {
    format: 1, collected_at_ms: now, app: { version: "0.2.187", build_tag: "v0.2.187", build_commit: "2abc99c0", os: "windows", arch: "x86_64", schema_version: 30, protocol_version: 17, device_id: "dev1" }, active_context: null,
    agents: { default_agent: "codex", default_model: "gpt-5.4", default_effort: "high", runtime_mode: "auto", installed_count: 4, enabled_count: 3, items: agentDef.map(([id, name, , driver, version, enabled]) => ({ id, name, driver, found: true, enabled, version, default_model: null })) },
    config_check: { git_ok: true, git_version: "2.48.0", git_error: null, git_longpaths_enabled: true, git_longpaths_state: "enabled", codex_config_status: "ok", codex_config_exists: true, codex_config_issue_keys: [], codex_config_can_auto_repair: false, codex_config_summary: "配置正常", data_dir_source: "custom", data_dir_on_c_drive: false, exec_dir_separate: true, should_prompt_location: false, hub_migration_pending: false },
    hubs: [{ space_id: TEAM, team_name: "全链路演练团队", url_masked: "https://hub.***", connected: true, reachable: true, latency_ms: 18, version: "0.2.187", commit: "2abc99c0", schema: 17, protocol_ok: true, protocol_error: null, initialized: true, closed: false, migration_status: "active", features: ["store", "store_plugins", "replica_backup", "hub_pairing"], health_error: null, stream_mode: "sse", stream_connected: true, stream_last_seq: 42, stream_error: null }],
    feishu: { personal_bot: { configured: false, enabled: false, brand: "feishu", state: "disconnected", stage: null, last_attempt_at: null, connected_at: null, last_error: null, last_error_code: null, next_retry_at: null, reconnects: 0, events_received: 0 }, personal_docs: { configured: false, oauth_bound: false, poll_enabled: false, poll_interval_secs: 180, binding_count: 0 }, hub_bots: [] }, raw_errors: [], recent_transitions: [], log_tail: [],
  };

  // ---- 插件、Bot、Hub、小组件、审批与核验 ----
  const mkPlugin = (slug, name, version, summary, capabilities, source_kind, o = {}) => ({
    slug, name, version, plugin_api_version: "1", api_compatible: true, summary, author: "Miaomo 研发团队", author_pubkey: source_kind === "dev_link" ? null : "ed25519:7c2f90e1a4b38d12f0a19c",
    digest: "sha256:9f2a1c", source_kind, source_ref: source_kind === "dev_link" ? "D:\\work\\miaomo-plugin-demo" : `${slug}-${version}.mpkg`,
    enabled: true, running: true, disabled_reason: null, security_flagged: false, crash_count: 0, last_error: null, stderr_tail: null, capabilities,
    manifest: { slug, name, version, plugin_api_version: "1", summary, capabilities, permissions: { network: ["oapi.dingtalk.com"], fs: ["plugin_data"], secrets: [] } },
    granted_permissions: { network: ["oapi.dingtalk.com"], fs: ["plugin_data"], secrets: [] }, pending_permissions: null, pending_permission_diff: null,
    runtime_check: { runtime: "node", available: true, version: "22.14.0" }, secrets_status: [], project_scope: "all", enabled_project_ids: [], config: {},
    installed_at: ago(5 * D), updated_at: ago(D), ...o,
  });
  const pluginsList = {
    developer_mode: true,
    credential_backend_label: "Windows 凭据管理器",
    plugins: [
      mkPlugin("dingtalk-channel", "钉钉群提单渠道", "1.2.0", "接收钉钉群 @机器人 提单并回传脱敏进度卡片（不含远程唤醒）。", ["channel-provider"], "mpkg"),
      mkPlugin("jira-kb-overlay", "工单系统只读知识源", "0.8.1", "将当前项目关联工单以 @plugin/jira-kb-overlay/*.md 虚拟叠加注入，不污染 Git 工作区。", ["kb-source", "mcp-provider"], "hub_store", { project_scope: "selected", enabled_project_ids: ["p1"], granted_permissions: { network: ["jira.example.com"], fs: ["workspace_read"], secrets: ["JIRA_TOKEN"] }, secrets_status: [{ key: "JIRA_TOKEN", label: "工单只读令牌", required: true, configured: true }] }),
      mkPlugin("commit-guard-hook", "提交前红线检查钩子", "0.3.0-dev", "本地开发目录热重载：检测敏感字段与未声明依赖，仅收紧审批不放行。", ["task-hook"], "dev_link"),
    ],
  };
  const widgetState = { config: { enabled: true, size: "md", popover_style: "cloud", always_on_top: true, x: null, y: null }, popover_side: "left", window_width: 498, window_height: 192 };
  const botEntry = (id, name, o = {}) => ({
    id, url: "", enabled: 1, created_at: ago(10 * D), allowed_agents: ["codex", "claude"], history: [], binding_state: "connected", mode: "hub_v2", space: TEAM,
    bot_pub_key: id, fingerprint: "3F2A 91BC", seen: ago(2 * MIN), pending: 0, authorized: ago(5 * D),
    projects: [{ id: "p1", name: "支付网关", remote: true }, { id: "p2", name: "核心风控", remote: false }],
    profile: { name }, max_runtime_mode: "auto", grant_ttl_ms: 30 * D, grant_expires: now + 25 * D, grant_expired: false, ...o,
  });
  const botCmd = {
    "private_bot:list": [
      botEntry("b1", "Muse", { profile: { name: "Muse" } }),
      botEntry("b2", "值班助手", { mode: "direct", max_runtime_mode: "supervised", projects: [{ id: "p1", name: "支付网关", remote: false }], seen: ago(38 * MIN) }),
    ],
    "private_bot:account_bots": [],
    "private_bot:device_info": { device_slug: "demo-workstation" },
    "private_bot:wake_status": { wake_configured: true, wake_summary: { url: "https://bot.example.com/wake", has_auth_header: true }, wake_history: [{ at: ago(12 * MIN), ok: true, status: 200, event: "turn.completed" }], ticket_active: false },
    "remote_access:devices": [
      { id: "d1", name: "本机", os: "windows", self: true, online: true, last_seen_at: now, fingerprint: "7C10 55DE", allowed: false, changed: false },
      { id: "d2", name: "书房 Mac mini", os: "macos", self: false, online: true, last_seen_at: ago(MIN), fingerprint: "A9E4 02B7", allowed: true, last_used_at: ago(H), changed: false },
      { id: "d3", name: "出差笔记本", os: "macos", self: false, online: false, last_seen_at: ago(3 * D), fingerprint: "11F0 C3D8", allowed: false, changed: false },
    ],
    "remote_access:phones": [{ id: "ph1", name: "iPhone 17 Pro", created_at: ago(3 * D), last_used_at: ago(2 * H) }],
    "remote_access:mcp_list": { url: "https://hub.example.com/mcp", connectors: [{ bot: "b9", name: "Claude 网页版", bot_pub_key: "k", enabled: true, last_used_at: ago(4 * H), clients: "Claude" }] },
  };
  const roomCmd = {
    "private_bot:list": [botEntry("b1", "Claude", { peer: "a" }), botEntry("b2", "Gemini", { peer: "b" })],
    "private_bot:rooms": [{
      id: "r1", name: "支付网关评审", members: ["b1", "b2"], lead: "b1", rounds: 2, pending: [], proposal: "为重复回调补充并发测试",
      history: [
        { author: "", text: "回调偶尔重复到达，应该先检查哪里？", at: ago(4 * MIN) },
        { author: "b1", text: "先核对订单号和渠道流水号。同一笔支付的两次通知应命中同一个幂等键。", at: ago(3 * MIN) },
        { author: "b2", text: "建议补一条并发测试，同时发送两次相同的回调，确认只记账一次。", at: ago(2 * MIN), conclusion: true },
        { author: "", text: "/派活 为重复回调补充并发测试", at: ago(MIN) },
      ],
    }],
  };
  const pendingApproval = {
    approval_id: "appr-1", turn_id: "u1", method: "item/commandExecution/requestApproval",
    command: "cargo test -p pay-gateway --test callback_idempotent",
    reason: "运行支付回调幂等回归测试并验证超时退避逻辑",
    dangerous: false, bot_managed: false, can_bot_approve: true, approval_location: "desktop_or_bot",
    params: { command: "cargo test -p pay-gateway --test callback_idempotent", cwd: "D:\\MiaomoWork\\wt\\pay", reason: "运行支付回调幂等回归测试" },
  };
  const approvalTaskDetail = {
    source, fork: null,
    task: { ...tasks[0], status: "attention", title: "#H-12 支付回调签名窗口校验与幂等改造" },
    sessions: [{ ...session("t1", "codex", "dp/pay-sign-window"), status: "waiting_input" }],
    turns: [{ ...turn("u1", "waiting_input", "x"), ended_at: null }],
    usage,
    security_policy: { mode: "auto", source: "default" },
    live_progress: { phase: "waiting_approval", model: "gpt-5.4", effort: "high", label: "等待审批" },
    live_plan: {
      explanation: "按方案补齐联合幂等键并验证单测",
      plan: [
        { step: "定位 src/callback.rs 重复入账根因", status: "completed" },
        { step: "新增 (order_no, event_id) 联合幂等键校验", status: "completed" },
        { step: "运行 callback_idempotent 回归测试", status: "inProgress" },
        { step: "核对 Diff 并准备提交", status: "pending" },
      ],
    },
    pending_approvals: [pendingApproval],
    items: [
      item(1, "user_message", say("#H-12 支付回调签名窗口校验与幂等改造\n\n请按方案在独立副本里补齐 order_no + event_id 幂等校验并跑回归测试。")),
      item(2, "reasoning", { summary: ["已在 src/callback.rs 加入幂等键查重，准备运行单测验证"] }),
      item(3, "file_change", { changes: [{ path: "src/callback.rs", kind: { type: "update" }, diff: "@@ -40,4 +40,8 @@\n fn handle_callback(req: CallbackReq) {\n+    let key = make_idempotency_key(&req.order_no, &req.event_id);\n+    if store.check_and_mark(&key).await? { return Ok(StatusCode::OK); }\n" }] }),
      item(4, "approval_request", { approvalId: "appr-1", kind: "command", method: pendingApproval.method, command: pendingApproval.command, reason: pendingApproval.reason, params: pendingApproval.params }),
    ],
  };
  const acceptItem = (ordinal, text, o = {}) => ({
    id: `ai${ordinal}`, ordinal, quote: text, text, kind: "feature", platform: null, required: true, passed: false, reason: "", standing: "gap",
    evidence: { code: ["src/callback.rs:44"], tests: ["callback_idempotent"], note: "" }, decision: null, origin_item_id: null, ...o,
  });
  const acceptanceGapView = {
    task_id: "t3", state: "gap", note: "", drafting: false, stale: false, headline: "2 项未通过核验", missing: [],
    report: { tree: "a", commands: [{ command: "cargo test -p pay-gateway", exit_code: 0, note: null, duration_ms: 8200, output: "" }], cases: 42, mutated: [], skips: [], waiting: null, scripts: [], truncated: [], review: null, reviewer: "Claude Code", review_note: "", blocked: false, at: ago(MIN) },
    tally: { total: 4, ok: 2, waived: 0, deferred: 0, gaps: 2 },
    items: [
      acceptItem(1, "重复回调返回 200 且只入账一次", { passed: true, standing: "passed" }),
      acceptItem(2, "连接超时 5s、总超时 15s", { passed: true, standing: "passed" }),
      acceptItem(3, "仅改动支付回调与测试目录，不修改风控策略", { kind: "scope", reason: "Diff 触及 src/risk/threshold.rs" }),
      acceptItem(4, "补齐压测环境并发重试实测截图", { kind: "ui", reason: "需要你亲自确认" }),
    ],
  };
  const hubAuthSessions = {
    personal: false,
    devices: [
      { id: "dev-sess-1", device: "办公室台式机（Windows）", current: true, created_at: ago(14 * D), last_seen: ago(MIN) },
      { id: "dev-sess-2", device: "书房 Mac mini（macOS）", current: false, created_at: ago(7 * D), last_seen: ago(25 * MIN) },
      { id: "dev-sess-3", device: "出差笔记本（macOS）", current: false, created_at: ago(20 * D), last_seen: ago(3 * D) },
    ],
  };
  const replicaStatus = {
    admin: true, initialized: true, can_initialize: false, current: true, managed: true, reseal_needed: false,
    health: "healthy", password_set: true, created_at: ago(2 * H), bytes: 4_820_992, members: 5, copies: 3,
    holders: [{ name: "管理员老王", copies: 1, verified_at: ago(10 * MIN) }, { name: "研发爱丽丝", copies: 1, verified_at: ago(14 * MIN) }, { name: "研发小博", copies: 1, verified_at: ago(22 * MIN) }],
  };
  const personalHubSpace = { space_id: "sp-personal-hub", team_id: "personal-demo", name: "我的个人 Hub", url: "https://my-hub.example.com", connected: true, personal: true, user: me(0), require_commit_hook: false };

  const cmd = {
    list_spaces: [{ id: LOCAL, kind: "local", name: "个人空间", hub_url: null, ...stamp }, { id: TEAM, kind: "team", name: "全链路演练团队", hub_url: URL_, team_id: "team-demo", ...stamp }], ...role(0),
    list_projects: projects, list_tasks: tasks, task_briefs: briefs, pending_approvals: [], task_git_marks: { t3: { state: "pushed", branch: "fix/pay-idempotent" }, t4: { state: "merged", branch: "perf/reconcile-page" }, t5: { state: "unpushed", branch: "feat/risk-limit" } }, task_diff_totals: {},
    onboarding_done: true, agents_list: agents, agents_scan: scan, agents_check_versions: versions, agent_probe: null, acp_adaptive_status: null, get_settings: settings, feishu_mention_sources: [], app_info: appInfo, list_devices: [], sync_status: { ...sync, enabled: false },
    update_check: { ...update, has_update: false, latest: null }, update_config: { repo: "Timonx-xx/miaomo", default_repo: "Timonx-xx/miaomo", include_prerelease: false, auto_check: true, check_interval_hours: 6, dismissed_tag: null, manual_download_url: "" }, update_rollback_status: null,
    hub_stream_status: [{ space_id: TEAM, mode: "sse", connected: true, last_seq: 42, error: null }], capsule_queue: [], capsule_attachment_cache_read: null, hub_sync_projects: projects,
    "task_detail:t1": analysis, "task_detail:t3": edited, task_highlights_list: [],
    race_memberships: {}, sidechat_list: [], sidechat_detail: null, relay_view: null, acceptance_view: null, acceptance_open: [],
    diff_file: "@@ -40,6 +40,10 @@ pub async fn handle_callback(req: CallbackReq)\n     let order = load_order(&req).await?;\n+    let key = make_idempotency_key(&req.order_no, &req.event_id);\n+    if store.check_and_mark(&key).await? {\n+        return Ok(StatusCode::OK);\n+    }\n     let client = HttpClient::builder()\n-        .timeout(Duration::from_secs(60))\n+        .connect_timeout(Duration::from_secs(5))\n+        .timeout(Duration::from_secs(15))\n         .build()?;\n",
    drift_task_spec_get: null, "drift_task_spec_get:t3": spec, drift_reports_list: [], "drift_reports_list:t3": [report], drift_candidates: [], drift_policy_get: { mode: "warn_confirm", source: "default", locked_by_admin: false, reason: "" },
    diff_stat: files, "diff_stat:t1": [], task_report: { branch: "feat/pay-idempotent", files, commits: [], truncated: false }, "task_report:t1": { branch: "dp/pay-sign-window", files: [], commits: [], truncated: false },
    task_glance: { branch: "feat/pay-idempotent", files: 3, additions: 128, deletions: 19, commits: 1, last_commit: null, dirty_files: 0, commits_ahead: 1, target_ref: "main", git_state: "unpushed" }, "task_glance:t1": { branch: "dp/pay-sign-window", files: 0, additions: 0, deletions: 0, commits: 0, last_commit: null, dirty_files: 0, commits_ahead: 0, target_ref: "main", git_state: "clean" },
    git_workspace_split_check: { should_split: false, cross_module: false, over_file_threshold: false, file_count: 3, file_threshold: 20, module_count: 1, modules: [], reason: null }, git_current_branch: "main", kb_plan: null, agent_profile_inspect: null, task_workspace_released: false,
    git_overview: git, git_hook_list_all: projects.slice(0, 1).map((p) => ({ project_id: p.id, project_name: p.name, space_id: TEAM, space_name: "全链路演练团队", is_team: true, badges: ["本地", "团队"], local_path: p.local_path, status: { installed: true, enabled: true, hooks_path: null, prev_hooks_path: null, chained_user_hook: false, chained_targets: [], binary_path: null, enforced_by_team: false, can_disable: true, message: "已启用" } })),
    kb_snapshot: { docs, entries, cached: true, refreshing: false, freshness_ready: true, processed: 6, total: 6 }, kb_list: entries, project_docs: docs, read_doc: docText, kb_health: health, kb_apifox: 6, project_history_ends: { ends, custom: false, detected: ends, dirs: ["src", "web"], milestone_rules: [] }, project_history_branches: git.branches,
    project_history_page: { rev: "main", items: hist, next_cursor: null, has_more: false, scanned: 42, total_commits: 42, tags: ["v1.2.0", "v1.1.0"].map((name, i) => ({ name, hash: hist[i * 2].hash, short: hist[i * 2].short, committed_at: hist[i * 2].committed_at, subject: "" })), authors: [{ name: "研发爱丽丝", email: "", count: 28 }, { name: "研发小博", email: "", count: 14 }] },
    kb_qa_agents: agents.slice(0, 2).map((a) => ({ id: a.id, name: a.name, available: true, binary_path: null, detail: "", supports_model: true })), agent_models: [{ id: "gpt-5.4", name: "GPT-5.4", description: "", efforts: [{ id: "high", description: "" }], default_effort: "high", images: true, is_default: true }],
    req_project_ends: ends, req_import_feishu_doc: { source_kind: "feishu_doc", source_title: "支付回调幂等与对账补偿二期 PRD", source_ref: "docxPayPrd02", source_url: `${DOC}docx/docxPayPrd02`, content: prd, char_count: 664, truncated: false, warnings: [] }, req_decompose_start: { run_id: "rd1", mode: "deterministic", agent: null, model: null, detected_ends: ends, immediate: { summary: "已按章节拆出 2 条可独立验收的需求。", items: drafts, warnings: [] } },
    feishu_config: { app_id: "cli_demo", has_app_secret: true, api_base: "", oauth_port: 17870, redirect_uri: "", poll_enabled: true, poll_interval_secs: 180, storage_backend: "keyring", identity: { open_id: "ou_admin9a03", union_id: null, tenant_key: null, name: "管理员老王", avatar_url: null, bound_at: ago(D), token_expires_at: null, has_refresh_token: true }, shared_with_bot: true, user_authorized: true },
    feishu_list_bindings: fsBindings, feishu_list_items: fsItems, feishu_bot_config: botNone, feishu_app_link: link("none"), feishu_bot_qr_begin: reg, feishu_bot_qr_poll: { status: "pending" }, feishu_bot_diagnostics: diagOk, feishu_bot_verify_status: ping("confirmed"), feishu_bot_verify_send: ping("sent"), feishu_merge_preview: [],
    turn_activity: turnActivity(now, ["p1", "p2"]), usage_commit_count: USAGE_COMMITS, usage_stats: usageStats(now, { projects: projects.map((p) => p.name), tasks: tasks.slice(0, 5).map((t) => [t.id, t.title]) }), agent_quotas: quotas, local_git_commits: { projects: projects.slice(0, 2).map((p) => ({ project_id: p.id, project_name: p.name, current_branch: "main", identity: "研发爱丽丝", branches: ["main", "feat/pay-idempotent"], has_local_repo: true, truncated: false, error: null })), commits, fetched_at: ago(MIN) },
    env_self_check: envCheck, pilot_env_check: { app_version: "0.2.187", build_tag: "v0.2.187", build_commit: "2abc99c0", os: "windows", arch: "x86_64", git: gitProbe, data_dir_on_c_drive: false, data_dir_source: "custom" }, codex_config_diagnose: codexCfg, storage_info: storageInfo, worktree_quota_status: quota, connectors_list: connectors, plugins_list: pluginsList, widget_get_state: widgetState, ...botCmd, collect_diagnostics_snapshot: diagSnapshot,
    get_close_behavior: "ask", get_autostart: { enabled: true, start_minimized: true, supported: true, mechanism: "registry" }, get_notifications_enabled: true,
    codex_probe: { state: "ready", found: true, binary_path: null, native: true, version: "0.118.0", app_server_ok: true, account_type: "chatgpt", plan_type: "plus", logged_in: true, error: null, elapsed_ms: 320 },
    agents_readiness_check: { selected_agent: "codex", selected_ready: true, selected_name: "Codex", selected_enabled: true, selected_found: true, selected_state: "ready", selected_reason: null, selected_install_hint: null, selected_login_hint: null, ready_agents: agentDef.slice(0, 3).map(([id, name, vendor, , version]) => ({ id, name, vendor, version, account_summary: null })), installed_unready: [], recommended_agent: "codex", summary: "3 个 Agent 已就绪" },
  };
  const hub = {
    "GET /api/projects": { projects: hubProjects }, "GET /api/contacts": { users: contacts }, "GET /api/activity": { activity }, "GET /api/invites": { invites }, "GET /api/audit": { logs, has_more: false }, "GET /api/health": { version: "0.2.187", schema: 17, features: ["store", "audit", "capsule_subtasks", "store_plugins", "replica_backup", "hub_pairing"] }, "GET /api/team/owner/transfer": { transfer: null }, "GET /api/team": { name: "全链路演练团队" },
    "GET /api/auth/sessions": hubAuthSessions, "GET /api/replica/status": replicaStatus,
    "GET /api/admin/storage": storage, "GET /api/capsule-storage/policy": storage.policy, "GET /api/store/items": { items: store, next_offset: null }, "GET /api/store/moderation": { items: [] }, "GET /api/capsules?box=pool": { capsules: caps }, "GET /api/capsules?box=inbox": { capsules: [claimed] }, "GET /api/capsules?box=outbox": { capsules: [] }, "GET /api/capsules/c12": { capsule: claimed, comments: [], events: [] },
    "GET /api/projects/p1/envs": envs, "GET /api/projects/p1/members": { members: contacts.map((u, i) => ({ user_id: u.id, username: u.username, display_name: u.display_name, role: u.role, project_role: i < 2 ? "maintainer" : "developer", added_at: ago(9 * D), disabled: false })) },
    "GET /api/projects/p1/feishu-bindings": { bindings: [] }, "GET /api/projects/p1/requirements/batches": { batches }, "POST /api/feishu/probe-doc": { probe: { ok: true, status: "ok", doc_type: "bitable", title: "支付网关缺陷跟踪表", subtable_count: 2, can_write: true, error_code: null, detail: null, fix_url: null } }, ...teamHub(0),
  };

  // 多人协作单：一个需求拆成三个子任务
  const collabProgress = { total: 3, done: 1, active: 1, waiting: 1, unclaimed: 0, cancelled: 0 };
  const sub = (id, no, title, status, holder_name, o = {}) => ({ id, no, title, status, holder_name, updated_at: ago(H), ...o });
  const collab = {
    ...claimed, id: "c20", no: 20, title: "支付失败自动重试", body: "支付失败自动重试 @研发小博 前端 重试按钮 @研发爱丽丝 后端 幂等重试 @测试戴安娜 测试", status: "tracking", to_user: null, to_name: null, claimed_at: null, context: null, category: "requirement",
    is_parent: true, progress: collabProgress, collab_notice: [], can_cancel: true, can_claim: false, can_release: false, can_reopen: false,
    subtasks: [sub("c21", 21, "前端：重试按钮", "done", "研发小博"), sub("c22", 22, "后端：幂等重试", "accepted", "研发爱丽丝"), sub("c23", 23, "测试：支付失败自动重试", "pool", "测试戴安娜", { reserved: true })],
  };
  hub["GET /api/capsules?box=collab"] = { capsules: [collab] };
  hub["GET /api/capsules/c20"] = { capsule: collab, comments: [], events: [] };

  // ---- 分屏、赛马、边聊 ----
  const raceTitle = "支付回调补齐幂等键与超时退避";
  const racePrompt = "支付回调超时重试会重复入账，请定位根因、补齐幂等键，重试总超时控制在 15 秒内，并补充回归单测。";
  // [任务, Agent, 模型, 耗时, Token, 文件, 增, 删, 结论]
  const laneDef = [
    ["r1", "codex", "gpt-5.4", 6.4 * MIN, 162000, 3, 74, 18, "已按 `order_no + event_id` 增加联合幂等键，命中重复通知直接返回 200。\n\n1. `src/callback.rs` 入账前先查重\n2. `src/config.rs` 连接超时 5s、总超时 15s\n3. 新增 3 条重复回调用例，`cargo test` 全部通过"],
    ["r2", "claude", "claude-sonnet", 8.2 * MIN, 224000, 4, 112, 21, "根因是重试时没有去重。改为在数据库层加唯一约束，由写入结果判断是否重复。\n\n1. 新增 `migrations/0012_callback_key.sql`\n2. `src/callback.rs` 捕获唯一键冲突并返回 200\n3. 重试改为指数退避，上限 15s"],
  ];
  const raceTasks = laneDef.map(([id]) => ({ ...tasks[2], id, title: raceTitle, last_activity_at: ago(MIN), updated_at: ago(MIN) }));
  const raceBriefs = laneDef.map(([task_id, engine, model, ms, , , additions, deletions]) => ({ ...briefs[2], task_id, engine, model, branch: `dp/pay-callback-${task_id}`, started_at: ago(ms + MIN), ended_at: ago(MIN), additions, deletions }));
  const raceDetail = {
    group: { id: "race1", space_id: TEAM, project_id: "p1", title: raceTitle, prompt: racePrompt, base_ref: "main", base_commit: "1dc6d8f0a1b2", scratch: false, read_only_start: false, status: "running", winner_task_id: null, target_branch: null, undo_ref: null, losers_cleaned_at: null, ...stamp },
    entries: laneDef.map(([task_id, engine, model, elapsed_ms, total_tokens, changed_files, additions, deletions], i) => ({
      ordinal: i + 1, task_id, engine, model, effort: null, disposition: "pending", task_status: "done", turn_status: "completed", busy: false, branch: `dp/pay-callback-${task_id}`, cwd_exists: true, archived: false,
      elapsed_ms, running_since: null, total_tokens, changed_files, additions, deletions, dirty_count: changed_files, test_passed: 1, test_failed: 0, drift_status: null,
    })),
  };
  const raceDiff = {
    r1: "@@ -40,5 +40,9 @@ pub async fn handle_callback(req: CallbackReq)\n     let order = load_order(&req).await?;\n+    let key = make_key(&req.order_no, &req.event_id);\n+    if store.check_and_mark(&key).await? {\n+        return Ok(StatusCode::OK);\n+    }\n     book(&order).await?;\n     notify(&order).await?;\n     Ok(StatusCode::OK)\n }\n",
    r2: "@@ -40,5 +40,8 @@ pub async fn handle_callback(req: CallbackReq)\n     let order = load_order(&req).await?;\n-    book(&order).await?;\n+    match book_once(&order, &req.event_id).await {\n+        Err(e) if e.is_unique_violation() => return Ok(StatusCode::OK),\n+        other => other?,\n+    };\n     notify(&order).await?;\n     Ok(StatusCode::OK)\n }\n",
  };
  const raceCell = (ordinal, status, additions, deletions) => ({ ordinal, status, additions, deletions, binary: false });
  const raceCmd = {
    list_tasks: [...raceTasks, ...tasks], task_briefs: [...raceBriefs, ...briefs], race_detail: raceDetail,
    race_memberships: Object.fromEntries(laneDef.map(([id], i) => [id, { race_id: "race1", ordinal: i + 1, total: laneDef.length, disposition: "pending", status: "running", title: raceTitle }])),
    race_compare_files: [["src/callback.rs", [raceCell(1, "M", 22, 6), raceCell(2, "M", 38, 11)]], ["src/config.rs", [raceCell(1, "M", 6, 7)]], ["src/retry.rs", [raceCell(2, "M", 24, 10)]], ["migrations/0012_callback_key.sql", [raceCell(2, "A", 12, 0)]], ["tests/callback_idempotent.rs", [raceCell(1, "A", 46, 5), raceCell(2, "A", 38, 0)]]].map(([path, cells]) => ({ path, cells })),
    ...Object.fromEntries(laneDef.flatMap(([id, engine, model, ms, tok, n, additions, deletions, text]) => [
      [`task_glance:${id}`, { branch: `dp/pay-callback-${id}`, files: n, additions, deletions, commits: 0, last_commit: null, dirty_files: n, commits_ahead: 0, target_ref: "main", git_state: "dirty" }],
      [`race_file_diff:${id}`, raceDiff[id]],
      [`task_detail:${id}`, { source: null, fork: null, task: raceTasks.find((x) => x.id === id), sessions: [session(id, engine, `dp/pay-callback-${id}`)], turns: [{ ...turn("u1", "completed", "x"), started_at: ago(ms + MIN), ended_at: ago(MIN) }], usage: [{ ...usage[0], model, input: tok - 9000, output: 7800, reasoning: 1200, total: tok, calls: 11 }], items: [item(1, "user_message", say(racePrompt)), item(2, "agent_message", { text })] }],
    ])),
  };
  const sideChat = { id: "sc1", task_id: "t1", title: "重试时会不会重复通知商户", agent: "codex", model: null, effort: null, context: null, created_at: ago(5 * MIN), updated_at: ago(MIN), question_count: 1, streaming: false };
  const sideMsg = (id, ordinal, role, content, o = {}) => ({ id, chat_id: "sc1", ordinal, role, content, reasoning: null, status: "completed", error: null, citations: [], usage: null, created_at: ago(5 * MIN), updated_at: ago(MIN), ...o });
  const sideCmd = {
    sidechat_list: [sideChat],
    sidechat_detail: { chat: sideChat, messages: [
      sideMsg("q1", 1, "user", "只按 order_no 去重的话，重试时会不会重复通知商户？"),
      sideMsg("a1", 2, "assistant", "会。`src/callback.rs` 里先入账再通知，去重只挡住入账，通知仍会再发一次。\n\n- 入账与通知都应放在幂等判断之后\n- 命中重复时直接返回 200，不再调用 `notify()`", { citations: ["src/callback.rs", "src/notify.rs"], usage: { calls: 3, input: 5200, cached: 3000, output: 310, reasoning: 120, total: 5630 } }),
    ] },
  };

  // ---- 界面 ----
  const js = JSON.stringify;
  const click = (label, sel = "button, summary, [role=tab], [role=menuitem], label") => `[...document.querySelectorAll(${js(sel)})].filter(b => b.textContent.trim().includes(${js(label)}) && b.getBoundingClientRect().width).at(-1)?.click()`;
  const first = (label) => `[...document.querySelectorAll("button")].find(b => b.textContent.trim().includes(${js(label)}))?.click()`;
  const css = (sel) => `document.querySelector(${js(sel)})?.click()`;
  const type = (sel, value) => `{ const el = document.querySelectorAll(${js(sel)})[0]; if (el) { Object.getOwnPropertyDescriptor(el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype, "value").set.call(el, ${js(value)}); el.dispatchEvent(new Event("input", { bubbles: true })); } }`;
  const under = (label, value) => `{ const box = [...document.querySelectorAll(".dialog label, .dialog .field")].find(l => l.textContent.trim().startsWith(${js(label)}) && l.querySelector("input,textarea")); const el = box?.querySelector("input,textarea"); if (el) { Object.getOwnPropertyDescriptor(el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype, "value").set.call(el, ${js(value)}); el.dispatchEvent(new Event("input", { bubbles: true })); } }`;
  const scrollTo = (label) => `[...document.querySelectorAll(".content *")].filter(e => e.textContent.trim().startsWith(${js(label)}) && e.getBoundingClientRect().width).at(-1)?.scrollIntoView({ block: "center" })`;
  const search = `window.dispatchEvent(new KeyboardEvent("keydown", { key: "k", ctrlKey: true, bubbles: true }))`;
  const pane = (p) => ({ kind: "settings", pane: p });
  const team = { kind: "team" }, ov = { kind: "overview" }, docsV = { kind: "docs", projectId: "p1" }, fs = pane("feishu");
  const v = (id, view, steps = [], o = {}) => [id, view, steps, o];
  const personal = (cfg, st, o = {}) => ({ space: LOCAL, cmd: { ...solo, feishu_bot_config: cfg, feishu_app_link: link(st), feishu_list_bindings: [], ...o } });
  const flow = (key) => ({ [`dp.feishuFlow.${key}`]: "active" });
  const unbound = { binding: null, identity: null };

  const views = [
    v("00", ov), v("01", { kind: "new" }, [], { space: LOCAL, cmd: { ...solo, onboarding_done: false } }), v("02", { kind: "new" }, [click("开始设置"), click("Codex", ".ob-choice-card")], { space: LOCAL, cmd: { ...solo, onboarding_done: false } }),
    v("03", pane("engine")), v("03b", pane("engine"), [`document.querySelector('input.switch[aria-label*="OpenCode"]:not(:checked)')?.click()`], { cmd: { agents_toggle: agents.map((a) => ({ ...a, enabled: true })) } }),
    v("04-home", { kind: "new", projectId: "p1" }), v("04", { kind: "new", projectId: "p1" }, [click("高级")]),
    v("05", { kind: "task", id: "t1" }),
    v("05b", { kind: "task", id: "t1" }, [], { cmd: { pending_approvals: ["appr-1"], "task_detail:t1": approvalTaskDetail } }),
    v("05c", { kind: "task", id: "t3" }, [], { cmd: { task_briefs: briefs.map((b) => b.task_id === "t3" ? { ...b, acceptance: { state: "gap", headline: acceptanceGapView.headline, stale: false, total: 4, ok: 2 } } : b), acceptance_view: acceptanceGapView, acceptance_commands: { commands: ["cargo test -p pay-gateway"], confirmed: true } } }),
    v("06", { kind: "git", projectId: "p1" }), v("07", docsV), v("08", pane("prompt")),
    v("09", team), v("10", team, [click("通讯录")]), v("11", team, [click("共享中心"), click("审计日志"), css(".audit-filter button")]),
    v("12", { kind: "capsules" }, [click("提单或发送胶囊"), under("内容", "订单导出超过 10 万行时金额列偶发为空"), under("目标", "修复对账单大批量导出时金额列为空，保证 10 万行以上全量准确。"), under("进展", "已在测试环境复现：前 8 万行正常，超过后流式分页缓存被提前清空。"), under("卡点与下一步", "怀疑 src/export.rs 缓冲区复用未重置，建议先查 write_row() 第 142 行附近。"), under("验收标准", "1. 导出 12 万行测试账单金额列无空值\n2. 导出耗时 <= 15 秒且补充回归单测")]),
    v("13", { kind: "capsules" }, [click("待认领池"), click("缺陷")]), v("14", { kind: "capsules" }, [click("待认领池")]), v("15", { kind: "capsules", hubId: "c12", at: 1 }, [], { cmd: role(1), hub: { "GET /api/capsules?box=pool": { capsules: caps.slice(1) } } }),
    v("59", { kind: "capsules" }, [click("协作需求")]), v("60", { kind: "capsules", hubId: "c20", at: 1 }),
    v("16", fs, [], personal(botNone, "none")), v("17", fs, [click("开始个人绑定")], personal(botNone, "none")), v("18", fs, [click("开始个人绑定"), click("显示二维码")], personal(botNone, "none")),
    v("19", fs, [], { ...personal(botCfg(), "single", { feishu_bot_verify_status: ping("sent") }), ls: flow("personal") }), v("20", fs, [], personal(botCfg(), "single", { feishu_list_bindings: fsBindings.slice(0, 1) })),
    v("21", fs, [], { cmd: role(1), hub: teamHub(1, { "GET /api/feishu/oauth/binding": unbound }), ls: flow(TEAM) }), v("22", fs, [], { cmd: role(1), hub: teamHub(1, { "GET /api/feishu/bot/verify/status": ping("idle") }), ls: flow(TEAM) }), v("23", fs, [], { cmd: role(1), hub: teamHub(1) }),
    v("24", fs, [click("显示二维码")], { hub: teamHub(0, { "GET /api/feishu/config": { config: cfgOff, capabilities: capsOff }, "GET /api/feishu/capabilities": { feishu: capsOff }, "GET /api/feishu/oauth/binding": unbound, "GET /api/feishu/bot/status": { status: status({ state: "disconnected", bot_name: null }), manual_guide: guide } }) }),
    v("25", fs, [], { hub: teamHub(0, { "GET /api/feishu/config": { config: { ...cfgOn, scope_confirmed: false }, capabilities: { ...capsOn, scope_confirmed: false } }, "POST /api/feishu/bot/onboarding": onboard({ visibility: "creator_only", scope_confirmed: false, chats: [] }) }), ls: flow(TEAM) }),
    v("26", fs, [], { hub: teamHub(0, { "POST /api/feishu/bot/onboarding": onboard({ chats: [] }) }), ls: flow(TEAM) }), v("27", fs), v("28", fs, [click("展开高级与运维设置"), scrollTo("团队机器人")]),
    v("31", team, [css('.team-proj-acts button[aria-label="更多操作"]'), click("飞书源"), type('.dialog input[aria-label="飞书文档链接"]', `${DOC}base/AppPayDemo?table=tblBug01`), "new Promise(r => setTimeout(r, 900))", click("字段映射")]), v("32", { kind: "feishu", projectId: "p1" }, [], { cmd: { feishu_mention_sources: [{ project_id: "p1", project_name: "支付网关", binding_id: "AppPayDemo", title: "支付网关研发协作多维表", count: 2 }] } }),
    v("33", docsV, [click("需求拆解"), click("飞书文档", ".content .seg button"), type('input[placeholder^="粘贴飞书云文档"]', `${DOC}docx/docxPayPrd02`), click("拉取"), click("原文预览")]), v("34", docsV, [click("需求拆解"), click("飞书文档", ".content .seg button"), type('input[placeholder^="粘贴飞书云文档"]', `${DOC}docx/docxPayPrd02`), click("拉取"), click("按文档结构拆解"), click("开始拆解")]), v("35", docsV, [click("需求拆解"), click("已分发状态")]),
    v("36", { kind: "task", id: "t3" }, [css('[data-testid="drift-chip"]'), click("编辑需求")]), v("37", { kind: "task", id: "t3" }, [css('[data-testid="drift-chip"]'), click("查看报告")]), v("38", team, [click("共享中心")]), v("39", ov, [search]), v("40", ov, [css('.side [aria-label^="通知"]')]),
    v("41", pane("about"), [click("检查更新", "button.btn")], { cmd: { update_check: update } }), v("42", pane("about"), [click("填写反馈并预览")]),
    v("43", fs, [], { hub: teamHub(0, { "GET /api/feishu/bot/status": { status: status({ state: "unauthorized", reason: "app secret invalid", last_error: "app secret invalid", last_error_code: "10014" }), manual_guide: guide }, "POST /api/feishu/bot/onboarding": onboard({ chats: [], chats_ok: false }) }) }),
    v("44", ov, [click("用量")]), v("44b", ov, [click("用量"), click("分享", ".us-filters button"), click("30 天")]), v("45", ov, [click("提交", ".content button, .toolbar button, [role=tab]")]), v("46", ov, [click("额度")]),
    v("47", { kind: "task", id: "t3" }, [css('[title^="改动面板"]'), click("src/callback.rs")], { cmd: { task_highlights_list: [{ id: "h1", task_id: "t3", turn_id: "u1", item_id: "i2", turn_ordinal: 1, source_role: "agent", agent_id: "codex", quote, prefix: "幂等键校验，", suffix: "。", start_offset: 0, end_offset: 0, color: "amber", created_at: ago(MIN) }] } }),
    v("48", docsV, [click("项目历史")]), v("49", docsV, [click("健康度")]), v("50", team, [click("备份与存储"), scrollTo("胶囊附件存储治理")]), v("50b", team, [click("设备授权")]), v("51", team, [click("邀请码")]), v("52", team, [click("动态")]),
    v("53", pane("general"), [click("查看 4 项"), scrollTo("专家模式")], { cmd: { get_settings: { ...settings } } }), v("54", pane("env_check")), v("55", pane("storage")), v("56", fs, [click("开始个人绑定")], personal(botNone, "none")), v("57", pane("connectors")),
    v("58", pane("hub"), [], { cmd: { hub_spaces: [personalHubSpace, role(0).hub_spaces[0]] } }),
    // 分屏、边聊、赛马、Bot、插件、群聊、小组件设置
    v("61", { kind: "task", id: "t1" }, [`window.__actions.splitOpen({ kind: "task", id: "t3" }, "right")`]),
    v("62", { kind: "task", id: "t1" }, [css('button[aria-label^="边聊"]')], { cmd: sideCmd }),
    v("63", { kind: "task", id: "r1" }, [`window.__openRace("race1")`], { cmd: raceCmd }), v("64", { kind: "task", id: "r1" }, [`window.__openRace("race1")`, click("改动对比", ".race-bar button")], { cmd: raceCmd }),
    v("65", pane("bot")),
    v("65b", pane("bot"), [click("唤醒配置")]),
    v("65c", pane("bot"), [`document.querySelector('[data-testid="remote-access"]')?.scrollIntoView({ block: "start" })`]),
    v("66", pane("plugins")),
    v("67", { kind: "rooms" }, [], { space: LOCAL, cmd: { ...solo, ...roomCmd } }),
    v("69", pane("general")),
  ];
  return { cmd, hub, views };
}
