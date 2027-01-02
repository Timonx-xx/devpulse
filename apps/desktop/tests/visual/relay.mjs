/** 接力与 Agent 默认模型场景：巡检与手册共用，全部为虚构数据。 */
const js = JSON.stringify;
const type = (sel, value) => `{ const el = document.querySelector(${js(sel)}); if (el) { el.focus(); Object.getOwnPropertyDescriptor(Object.getPrototypeOf(el), "value").set.call(el, ${js(value)}); el.setSelectionRange(${value.length}, ${value.length}); el.dispatchEvent(new Event("input", { bubbles: true })); } }`;
const click = (label) => `[...document.querySelectorAll("button")].filter((b) => b.textContent.trim().includes(${js(label)}) && b.getBoundingClientRect().width).at(-1)?.click()`;
const toCard = `document.querySelector('[data-testid="relay-card"]')?.scrollIntoView({ block: "start" })`;

const effort = (...ids) => ids.map((id) => ({ id, description: "" }));
const model = (id, name, o = {}) => ({ id, name, description: "", efforts: effort("low", "medium", "high"), default_effort: "medium", images: true, is_default: false, ...o });
const agent = (id, name, vendor, driver, o = {}) => ({ id, name, vendor, driver, builtin: true, enabled: true, command: null, args: [], default_model: null, default_effort: null, custom_models: [], ...o });
const agents = [agent("codex", "Codex", "OpenAI", "codex_app_server"), agent("claude", "Claude Code", "Anthropic", "claude_stream"), agent("antigravity", "Antigravity", "Google", "acp"), agent("grok", "Grok", "xAI", "grok_stream")];
const models = {
  "agent_models:codex": [model("gpt-6-codex", "GPT-6 Codex", { is_default: true })],
  "agent_models:claude": [model("opus", "Opus 5.6", { is_default: true, description: "复杂改动与长任务" }), model("sonnet", "Sonnet 5.6", { description: "日常开发" })],
  "agent_models:antigravity": [model("gemini-4-carbon-high", "Gemini 4 Carbon (High)", { is_default: true, efforts: [], default_effort: null }), model("gemini-4-carbon-low", "Gemini 4 Carbon (Low)", { efforts: [], default_effort: null })],
  "agent_models:grok": [model("grok-4.7", "Grok 4.7", { is_default: true, efforts: [], default_effort: null })],
};
const scan = agents.map((a) => ({ ...a, driver_label: "原生驱动", explorer_tier: "native", found: true, binary_path: null, version: "1.0.0", install_hint: "", login_hint: "" }));
const base = { agents_list: agents, agents_scan: scan, ...models, relay_verify_defaults: ["cargo test -p pay"], race_memberships: {} };

const criteria = [["AC-1", "重复回调返回 200，且只入账一次"], ["AC-2", "连接超时 5 秒、总超时 15 秒"]].map(([id, text]) => ({ id, text }));
const packet = (o) => ({ summary: "", steps: [], must_read: [], optional_read: [], inferences: [], ruled_out: [], risks: [], questions: [], acceptance: [], proposed_criteria: [], proposed_verify: [], verdict: null, blocked: null, ...o });
const checks = (o = {}) => ({ changed: [], violations: [], between: [], head_moved: null, refs: [], missing_criteria: [], snapshot_error: null, ...o });
const seen = (path, source, o = {}) => ({ path, source, exists: true, read: "recorded", changed: false, ...o });
const legs = [
  { role: "plan", engine: "antigravity", model: "gemini-4-carbon-high", packet: packet({
    summary: "入账前没有按 order_no + event_id 查重，超时重试会再次入账。先加联合幂等键，再收紧超时。",
    steps: ["在 src/callback.rs 入账前查重，命中则直接返回 200", "在 src/config.rs 把连接超时设为 5 秒、总超时设为 15 秒", "补充重复回调与超时两条单测"],
    must_read: [{ path: "src/callback.rs", lines: "36-71", why: "入账入口" }, { path: "src/config.rs", lines: null, why: "超时配置" }],
    ruled_out: [{ what: "用请求体哈希去重", why: "渠道重发时时间戳不同" }], risks: ["历史订单没有 event_id，需要兼容空值"], questions: ["命中重复时是否需要记录告警？"],
    proposed_criteria: ["历史订单缺少 event_id 时不报错"],
  }), checks: checks({ refs: [seen("src/callback.rs", "must_read"), seen("src/config.rs", "must_read")] }) },
  { role: "execute", engine: "claude", model: "opus", packet: packet({
    summary: "已按方案加上联合幂等键并收紧超时，新增两条单测。", acceptance: [{ id: "AC-1", status: "met", evidence: "src/callback.rs:44" }, { id: "AC-2", status: "met", evidence: "src/config.rs:12" }],
  }), checks: checks({ changed: [["src/callback.rs", "M", 22, 6], ["src/config.rs", "M", 6, 7], ["src/risk/threshold.rs", "M", 1, 1]].map(([path, status, additions, deletions]) => ({ path, status, additions, deletions })),
    violations: [{ path: "src/risk/threshold.rs", reason: "命中禁止路径 src/risk/" }], refs: [seen("src/callback.rs", "evidence", { changed: true }), seen("src/config.rs", "evidence", { changed: true })] }) },
  { role: "review", engine: "grok", model: null, packet: packet({
    summary: "两条验收标准均已满足，改动范围与方案一致。", verdict: "pass", acceptance: [{ id: "AC-1", status: "met", evidence: "tests/callback.rs:18" }, { id: "AC-2", status: "met", evidence: "src/config.rs:12" }],
  }), checks: checks({ refs: [seen("tests/callback.rs", "evidence", { changed: true }), seen("src/config.rs", "evidence", { changed: true })] }) },
];
function relayView(current, o = {}) {
  const verified = current === 3 ? { tree: "a", results: [{ command: "cargo test -p pay", exit_code: 0, note: null, duration_ms: 8200, output: "" }], mutated: [], at: 1 } : null;
  return {
    busy: false, verifying: false, verify_fresh: !!verified, drifted: [], in_place: false,
    chain: {
      id: "rl1", task_id: "t3", status: "awaiting", current, auto: true, verify: verified, rollbacks: [], created_at: 1, updated_at: 1,
      spec: { goal: "支付回调超时后会重复入账，补齐幂等键", background: null, criteria, allowed_paths: ["src/", "tests/"], forbidden_paths: ["src/risk/"], verify_commands: ["cargo test -p pay"] },
      legs: legs.map((l, i) => ({
        ordinal: i + 1, status: i + 1 < current ? "confirmed" : i + 1 === current ? "awaiting" : "pending", turn_id: i + 1 <= current ? "u1" : null, effort: null, instruction: "", attempt: 1, output: i + 1 <= current ? "已完成" : "",
        before: i + 1 <= current ? { tree: "a" } : null, after: i + 1 <= current ? { tree: "b" } : null, packet_error: null, note: "", accepted_violations: false, failure_kind: null, failure: null, started_at: 1, ended_at: 2,
        ...l, ...(i + 1 > current ? { packet: null, checks: null } : {}), ...(i + 1 === current ? o : {}),
      })),
    },
  };
}
/** 半自动：每棒停下等放行。 */
const manual = (v) => ({ ...v, chain: { ...v.chain, auto: false } });
const quota = { status: "interrupted", packet: null, failure_kind: "quota_exhausted", failure: "本周期额度已用完，约 3 小时后恢复。" };

const disabled = (list) => list.map((a) => (a.id === "claude" ? { ...a, enabled: false } : a));
const off = { agents_list: disabled(agents), agents_scan: disabled(scan) };

// ---- 概览链路图、运行卡与桌面小组件里的接力
const chain = (current, status, engines, o = {}) => ({
  status, current, held: false, failure: null,
  legs: engines.map((e, i) => ({ engine: e, role: i === 0 ? "plan" : i % 2 ? "execute" : "review", status: i + 1 < current || status === "done" ? "confirmed" : i + 1 > current ? "pending" : status === "running" ? "running" : o.failure ? "interrupted" : "awaiting" })), ...o,
});
const three = ["claude", "codex", "antigravity"];
const RELAYS = {
  run: chain(2, "running", three),
  first: chain(1, "running", three),
  wait: chain(1, "awaiting", ["claude", "deepseek"]),
  quota: chain(2, "awaiting", three, { failure: "quota_exhausted" }),
  long: chain(5, "running", ["claude", "codex", "grok", "codex", "claude", "grok", "codex", "claude", "grok"]),
  done: chain(3, "done", three),
};
function relayOverview(now, picks) {
  const M = 6e4, titles = { run: "重做概览链路图与小组件接力动效", first: "补齐支付回调幂等键", wait: "修复多人拆单卡片回调幂等校验", quota: "结算对账脚本并发分页", long: "风控规则引擎灰度阈值热更新" };
  const list = picks.map((k, i) => ({ k, id: `r${i}`, project: `p${(i % 3) + 1}`, relay: RELAYS[k], live: RELAYS[k]?.status === "running" }));
  list.push({ k: "", id: "r9", project: "p3", relay: null, live: true });
  return {
    pending_approvals: [], task_git_marks: {},
    list_tasks: list.map((t, i) => ({ id: t.id, space_id: "sp-team", project_id: t.project, title: titles[t.k] ?? "补充备份快照完整性回归测试", title_source: "user", status: t.live ? "active" : "attention", scratch: false, pinned: false, archived_at: null, last_activity_at: now - i * M, created_at: now - i * M - 9e6, updated_at: now - i * M, rev: 1, origin_device: "dev1" })),
    task_briefs: list.map((t) => ({ task_id: t.id, engine: t.relay?.legs[t.relay.current - 1].engine ?? "codex", model: null, exec_device: "dev1", branch: "feat/relay", turns: 2, turn_status: t.live ? "running" : "completed", started_at: now - 138e3, ended_at: t.live ? null : now - 2e4, failure_message: null, source: null, awaiting_confirmation: !t.live, relay: t.relay })),
  };
}
const widgetTask = (id, status, relay, o = {}) => ({ id, space_id: "s", title: "重做链路图动效", engine: relay?.legs[relay.current - 1].engine ?? "codex", status, step: "编写 SVG 动画", started_at: 1, ended_at: null, progress_done: 3, progress_total: 5, additions: null, deletions: null, files_changed: null, exit_code: null, is_bot: false, updated_at: 1, relay, ...o });
function widgetScene(name, tasks, hover, size = "md", style = "cloud", side = "left") {
  const dims = { sm: [454, 164], md: [498, 192], lg: [556, 228] }[size];
  const state = { config: { enabled: true, size, popover_style: style, always_on_top: true, x: null, y: null }, popover_side: side, window_width: dims[0], window_height: dims[1] };
  return [name, null, hover ? `document.querySelector('[data-testid="widget-ball-${hover}"]').dispatchEvent(new MouseEvent("mouseover", { bubbles: true }))` : null, { widget: dims, cmd: { widget_ready: { state, snapshot: { theme: "system", tasks, updated_at: 1 } } } }];
}
/** 推进动画对象核对抛物线：起点在上一棒、中途到弧顶、落点在当前棒。后台标签页的时间轴会冻结，不能靠等待。 */
const TOSS = `(() => {
  for (const s of document.querySelectorAll("style")) if (s.textContent.includes("animation:none!important}") && !s.dataset.vite) s.remove();
  const x = document.querySelector(".relay-x.g0"), y = x?.firstElementChild;
  if (matchMedia("(prefers-reduced-motion: reduce)").matches) { if (x) throw new Error("减弱动态效果时仍在抛球"); return; }
  const at = (el, ms) => { const a = el.getAnimations()[0]; a.pause(); a.currentTime = ms; const m = new DOMMatrix(getComputedStyle(el).transform); return [Math.round(m.e), Math.round(m.f)]; };
  const got = JSON.stringify([at(x, 200), at(y, 200), at(x, 1280), at(y, 1280), at(x, 2240), at(y, 2240)]);
  if (got !== "[[0,0],[0,0],[93,-100],[0,-195],[185,-200],[0,0]]") throw new Error("抛球轨迹不对 " + got);
  at(x, 1280); at(y, 1280);
})()`;
export function relayMotionScenes(now) {
  const w = widgetTask, toss = widgetScene("widget-relay-run", [w("a", "running", RELAYS.run)]);
  toss[2] = TOSS;
  return [
    ["relay-overview", { kind: "overview" }, null, { cmd: relayOverview(now, ["run", "wait"]) }],
    ["relay-overview-more", { kind: "overview" }, null, { cmd: relayOverview(now, ["long", "quota", "first"]) }],
    toss,
    widgetScene("widget-nap", []),
    ["widget-awake", null, `document.querySelector('[data-testid="widget-cat-body"]').dispatchEvent(new MouseEvent("mouseover", { bubbles: true }))`, widgetScene("widget-awake", [])[3]],
    widgetScene("widget-tail-tag", [w("a", "attention", null, { engine: "claude" })], "a", "md", "hangtag", "right"),
    widgetScene("widget-tail-cloud", [w("a", "unread", null, { ended_at: now, files_changed: 3, additions: 142, deletions: 28 })], "a"),
    widgetScene("widget-tail-failed", [w("a", "failed", null, { engine: "cursor" })], "a", "sm", "hangtag"),
    widgetScene("widget-tail-running", [w("a", "running", null, { engine: "gemini", started_at: now - 134000 })], "a", "lg"),
    widgetScene("widget-tail-mixed", ["codex", "claude", "gemini", "kiro", "cursor", "amp"].map((engine, i) =>
      w(String(i), ["running", "running", "running", "attention", "failed", "running"][i], null, { engine, started_at: now - 134000 })), "0"),
    widgetScene("widget-relay-hover", [w("a", "running", RELAYS.run, { started_at: now - 138e3 })], "a#2"),
    widgetScene("widget-relay-first", [w("a", "running", RELAYS.first)]),
    widgetScene("widget-relay-wait", [w("a", "attention", { ...RELAYS.wait, legs: chain(2, "awaiting", three).legs, current: 2 })]),
    widgetScene("widget-relay-quota", [w("a", "failed", RELAYS.quota, { step: "额度耗尽，改动已保留，可换 Agent 续做" })], "a#2"),
    widgetScene("widget-relay-long", [w("a", "running", RELAYS.long), w("b", "running", null), w("c", "failed", null)]),
    widgetScene("widget-relay-done", [w("a", "unread", RELAYS.done)]),
    widgetScene("widget-relay-sm", [w("a", "running", RELAYS.run)], null, "sm"),
  ];
}

export const WRITTEN = "@Gemini规划→@Claude执行→@Grok检查 支付回调超时后会重复入账，补齐幂等键";
export function relayScenes() {
  const fresh = { kind: "new", projectId: "p1" }, t3 = { kind: "task", id: "t3" };
  const at = (view) => ({ cmd: { ...base, relay_view: view } });
  return [
    ["relay-mention", fresh, type(".nt-prompt", "@"), { cmd: base }],
    ["relay-mention-fuzzy", fresh, type(".nt-prompt", "@gem"), { cmd: base }],
    ["relay-found", fresh, type(".nt-prompt", WRITTEN), { cmd: base }],
    ["relay-plan", fresh, [type(".nt-prompt", WRITTEN), `document.querySelector(".btn.send")?.click()`], { cmd: base }],
    ["relay-confirm", t3, toCard, at(manual(relayView(1)))],
    ["relay-violation", t3, toCard, at(relayView(2, { hold: "本棒有越界改动" }))],
    ["relay-quota", t3, toCard, at(relayView(2, quota))],
    ["relay-review", t3, toCard, at(manual(relayView(3)))],
    ["agent-defaults", { kind: "settings", pane: "engine" }, `document.querySelector('input.switch[aria-label*="Claude"]:not(:checked)')?.click()`, { cmd: { ...base, ...off, agents_toggle: agents } }],
  ];
}
