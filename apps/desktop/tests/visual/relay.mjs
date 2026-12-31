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
const base = { agents_list: agents, agents_scan: scan, ...models, relay_verify_defaults: ["cargo test -p pay"] };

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
