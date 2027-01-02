/** 核验交付：验收清单的四种结果、新建任务的开关与未完成项。 */
const item = (ordinal, text, o = {}) => ({
  id: `i${ordinal}`, ordinal, quote: text, text, kind: "feature", platform: null, required: true, passed: false, reason: "", standing: "gap",
  evidence: { code: ["src/export/csv.ts:42"], tests: ["导出含表头"], note: "" }, decision: null, origin_item_id: null, ...o,
});
const passed = { passed: true, standing: "passed" };
const report = { tree: "a", commands: [{ command: "pnpm test", exit_code: 0, note: null, duration_ms: 8200, output: "" }], cases: 128, mutated: [], skips: [], waiting: null, scripts: [], truncated: [], review: null, reviewer: "Claude Code", review_note: "", blocked: false, at: 1 };
const view = (state, headline, items, o = {}) => ({
  task_id: "t3", state, note: "", drafting: false, stale: false, headline, missing: [], report,
  tally: { total: items.length, ok: items.filter((i) => i.standing === "passed").length, waived: 0, deferred: 0, gaps: items.filter((i) => i.standing === "gap").length }, items, ...o,
});
const gap = view("gap", "3 项未通过核验", [
  item(1, "订单导出支持 CSV 格式", passed),
  item(2, "导出文件名带上日期", { reason: "已实现，未测" }),
  item(3, "设置页加一个默认格式选项", { kind: "ui", reason: "需要你实测" }),
  item(4, "Windows 端导出后能直接打开", { platform: "windows", reason: "没有 Windows 端的测试" }),
]);
const ok = view("passed", "核验通过", [item(1, "订单导出支持 CSV 格式", passed), item(2, "导出文件名带上日期", passed)]);
const open = [
  { item: item(1, "Windows 端导出后能直接打开", { reason: "没有 Windows 端的测试" }), task_id: "t2", task_title: "订单导出支持 CSV", deferred_at: 1 },
  { item: item(2, "设置页加一个默认格式选项", { reason: "需要你实测" }), task_id: "t2", task_title: "订单导出支持 CSV", deferred_at: 1 },
];
const label = (t) => `[...document.querySelectorAll("button,label")].filter((b) => b.textContent.trim().startsWith(${JSON.stringify(t)})).at(-1)?.click()`;

export function acceptanceScenes() {
  const t3 = { kind: "task", id: "t3" };
  const brief = (v) => ({ task_id: "t3", engine: "codex", model: null, exec_device: "dev1", branch: "fix/pay-idempotent", turns: 1, turn_status: "completed", started_at: 1, ended_at: 2, failure_message: null, source: null, acceptance: { state: v.state, headline: v.headline, stale: v.stale, total: v.tally.total, ok: v.tally.ok } });
  const at = (v) => ({ cmd: { relay_view: null, task_briefs: [brief(v)], acceptance_view: v, acceptance_commands: { commands: ["pnpm test"], confirmed: true } } });
  return [
    ["acceptance-gap", t3, null, at(gap)],
    ["acceptance-passed", t3, null, at(ok)],
    ["acceptance-stale", t3, null, at({ ...ok, stale: true, headline: "需重新核验" })],
    ["acceptance-accepted", t3, null, at({ ...gap, state: "accepted", headline: "已收下 · 未完成保留 3 项" })],
    ["acceptance-new", { kind: "new", projectId: "p1" }, label("核验"), { cmd: { acceptance_open: open } }],
  ];
}
