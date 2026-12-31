// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
const { known, calls } = vi.hoisted(() => ({ known: {} as Record<string, (...a: any[]) => unknown>, calls: [] as [string, ...any[]][] }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/webview", () => ({ getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock("../src/api", async (orig) => ({
  ...(await orig<typeof import("../src/api")>()),
  api: new Proxy({}, { get: (_, k: string) => async (...a: unknown[]) => { calls.push([k, ...a]); return known[k]?.(...a) ?? null; } }),
}));

import type { AgentConfig, ModelInfo, RelayLeg, RelayView, Turn } from "../src/api";
import { syncCompletedTurnToCapsule, syncRelayResultToCapsule } from "../src/capsuleAutoSync";
import { resetPilotPageCaches } from "../src/agentReadiness";
import { askAgentDefaults } from "../src/components/AgentDefaults";
import { ModalHost } from "../src/components/Modals";
import { RelayCard } from "../src/components/RelayCard";
import { NewTaskPage } from "../src/pages/NewTaskPage";
import { emptyPacket, mentionAt, mentionTargets, mentionText, parseRelay, searchMentions, stripHandoff } from "../src/relay";
import { actions } from "../src/store";

const agent = (id: string, name: string, o: Partial<AgentConfig> = {}): AgentConfig => ({ id, name, vendor: "", builtin: true, enabled: true, driver: "acp", command: null, args: [], default_model: null, default_effort: null, custom_models: [], ...o }) as AgentConfig;
const model = (id: string, name: string, o: Partial<ModelInfo> = {}): ModelInfo => ({ id, name, description: "", is_default: false, efforts: [], default_effort: null, images: true, ...o });
const AGENTS = [agent("codex", "Codex"), agent("claude", "Claude Code"), agent("antigravity", "Antigravity"), agent("grok", "Grok"), agent("bot:x", "同事 Bot")];
const MODELS: Record<string, ModelInfo[]> = {
  codex: [model("gpt-6-codex", "GPT-6 Codex", { is_default: true })],
  claude: [model("opus", "Opus 5.6", { is_default: true }), model("sonnet", "Sonnet 5.6")],
  antigravity: [model("gemini-4-carbon-low", "Gemini 4 Carbon (Low)"), model("gemini-4-carbon-high", "Gemini 4 Carbon (High)"), model("claude-opus-5-5", "Claude Opus 5.5")],
  grok: [model("grok-4.7", "Grok 4.7", { is_default: true })],
};
const T = mentionTargets(AGENTS, MODELS);
const pick = (q: string) => searchMentions(q, T, 1)[0]?.key;

test("@ 支持品牌名与模型名，忽略大小写并模糊匹配", () => {
  expect(["ChatGPT", "chatgpt", "CLAUDE", "@".slice(1) + "claude code", "Gemini", "gemini", "Grok"].map(pick)).toEqual(["codex", "codex", "claude", "claude", "antigravity", "antigravity", "grok"]);
  expect(["carbon", "CARBON", "Opus", "sonet", "gpt6", "grok4.7"].map(pick)).toEqual(["antigravity:gemini-4-carbon-high", "antigravity:gemini-4-carbon-high", "claude:opus", "claude:sonnet", "codex:gpt-6-codex", "grok:grok-4.7"]);
  expect(pick("carbon low")).toBe("antigravity:gemini-4-carbon-low");
  expect(pick("张三")).toBeUndefined();
  expect(searchMentions("", T, 40).some((t) => t.engine.startsWith("bot:"))).toBe(false);
  // 每个候选写进输入框再读回来都还是它自己
  for (const t of T) expect(parseRelay(`${mentionText(t, T)}规划→@grok检查 x`, T)?.legs[0].target?.key).toBe(t.key);
});

test("光标前的 @ 片段；邮箱与包名不触发", () => {
  expect(mentionAt("让 @clau", 7)).toEqual({ from: 2, query: "clau" });
  expect(mentionAt("@", 1)).toEqual({ from: 0, query: "" });
  expect(mentionAt("a@b.com", 5)).toBeNull();
  expect(mentionAt("@a规划→x", 6)).toBeNull();
});

test("解析接力写法：职责、补充要求、目标与误判防护", () => {
  const p = parseRelay("@carbon规划→@opus执行→@grok检查 修复登录超时", T)!;
  expect(p.legs.map((l) => [l.role, l.target?.key])).toEqual([["plan", "antigravity:gemini-4-carbon-high"], ["execute", "claude:opus"], ["review", "grok"]]);
  expect(p.goal).toBe("修复登录超时");
  const q = parseRelay("修复登录超时。\n@Gemini 规划 重点看并发 -> @Claude Code -> @ChatGPT（检查）", T)!;
  expect(q.legs.map((l) => [l.role, l.target?.key, l.instruction])).toEqual([["plan", "antigravity", "重点看并发"], ["execute", "claude", ""], ["review", "codex", ""]]);
  expect(q.goal).toBe("修复登录超时。");
  expect(parseRelay("@claude执行 @grok检查 x", T)?.legs.length).toBe(2);
  expect(parseRelay("@nobody规划→@claude执行", T)?.legs[0]).toMatchObject({ mention: "nobody", target: null });
  for (const no of ["@张三 @李四 看下", "问问 @claude 这个", "a@b.com→c@d.com", "装 @types/node 和 @types/react"]) expect(parseRelay(no, T), no).toBeNull();
});

test("交接块不出现在正文里，流式半截也不闪现", () => {
  expect(stripHandoff("正文\n\n```relay-handoff\n{\"a\":1}\n```\n尾巴")).toBe("正文\n\n尾巴");
  expect(stripHandoff("正文\n\n```relay-handoff\n{\"a\"")).toBe("正文");
  expect(stripHandoff("普通 ```js\n1\n```")).toBe("普通 ```js\n1\n```");
});

let el: HTMLDivElement, root: Root;
const flush = (ms = 0) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const $ = <E extends HTMLElement>(s: string) => document.querySelector<E>(s);
const btn = (t: string) => [...document.querySelectorAll<HTMLButtonElement>("button")].filter((b) => b.textContent?.includes(t)).at(-1);
const click = async (b: HTMLElement | null | undefined) => { await act(async () => b!.click()); await flush(20); };
const type = async (e: HTMLTextAreaElement | HTMLInputElement, v: string) => {
  await act(async () => {
    e.focus();
    Object.getOwnPropertyDescriptor(Object.getPrototypeOf(e), "value")!.set!.call(e, v);
    e.setSelectionRange(v.length, v.length);
    e.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await flush(20);
};
const named = (k: string) => calls.filter((c) => c[0] === k);

beforeEach(async () => {
  vi.useFakeTimers();
  localStorage.clear();
  localStorage.setItem("dp.lastAgent", "codex");
  calls.length = 0;
  for (const k of Object.keys(known)) delete known[k];
  Object.assign(known, {
    listTasks: () => [], listProjects: () => [{ id: "p", name: "示例项目", space_id: "me", local_path: "/tmp/x", created_at: 1, updated_at: 1 }],
    listSpaces: () => [{ id: "me", kind: "local", name: "个人空间" }], hubSpaces: () => [], pendingApprovals: () => [], taskBriefs: () => [], raceMemberships: () => ({}),
    agentsList: () => AGENTS, agentsScan: () => AGENTS.map((a) => ({ id: a.id, name: a.name, enabled: true, found: true, install_hint: "", login_hint: "" })),
    agentsReadinessCheck: (id: string) => ({ selected_id: id, selected_ready: true, ready_agents: [], agents: [] }),
    agentModels: (id: string) => MODELS[id] ?? [], pilotEnvCheck: () => ({ os: "macos", git: { ok: true, version: "2" } }), onboardingDone: () => true,
    codexProbe: () => ({ found: true, version: "1", app_server_ok: true, logged_in: true, state: "ready", elapsed_ms: 1 }),
    relayVerifyDefaults: () => ["make test"],
  });
  resetPilotPageCaches();
  actions.go({ kind: "new" });
  await actions.refresh();
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});
afterEach(async () => { await act(async () => root.unmount()); document.body.innerHTML = ""; vi.useRealTimers(); });
const mount = async (n: React.ReactNode) => { await act(async () => root.render(<>{n}<ModalHost /></>)); await flush(300); };

test("输入 @ 弹出候选，键盘选中填入；写好的接力先核对再开始", async () => {
  known.relayCreate = () => ({ task: { id: "t1" } });
  await mount(<NewTaskPage />);
  const box = $<HTMLTextAreaElement>(".nt-prompt")!;
  await type(box, "@");
  expect($(".mention-list")!.textContent).toContain("Claude Code");
  await type(box, "@CLAU");
  await act(async () => { box.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); });
  await flush(30);
  expect(box.value).toBe("@Claude Code");
  expect($(".mention-list")).toBeNull();

  await type(box, "@carbon规划→@opus执行→@grok检查 修复登录超时");
  expect($("[data-testid=relay-found]")!.textContent).toContain("规划 Gemini 4 Carbon (High) → 执行 Opus 5.6 → 检查 Grok");
  await click($(".btn.send"));
  expect(named("createTask").length + named("relayCreate").length, "先展开核对，不直接派发").toBe(0);
  expect(document.querySelectorAll(".relay-leg-row")).toHaveLength(3);
  expect(box.value).toBe("修复登录超时");
  await click($(".btn.send"));
  const [, input, first, plan] = named("relayCreate")[0];
  expect([input.project_id, first.text]).toEqual(["p", "修复登录超时"]);
  expect(plan.legs.map((l: any) => [l.role, l.engine, l.model])).toEqual([["plan", "antigravity", "gemini-4-carbon-high"], ["execute", "claude", "opus"], ["review", "grok", null]]);
  expect(plan.auto, "默认全自动").toBe(true);
  expect(plan.verify_commands, "沿用项目上次的验证命令").toEqual(["make test"]);
});

const leg = (o: Partial<RelayLeg>): RelayLeg => ({
  ordinal: 1, role: "plan", engine: "claude", model: null, effort: null, status: "pending", turn_id: null, instruction: "", attempt: 1, before: { tree: "a" }, after: { tree: "a" }, output: "", packet: null, packet_error: null,
  checks: { changed: [], violations: [], between: [], head_moved: null, refs: [], missing_criteria: [], snapshot_error: null }, note: "", accepted_violations: false, failure_kind: null, failure: null, started_at: 1, ended_at: 2, ...o,
});
const view = (current: number, legs: RelayLeg[], o: Partial<RelayView> = {}): RelayView => ({
  busy: false, verifying: false, verify_fresh: false, drifted: [], in_place: false, ...o,
  chain: { id: "r", task_id: "t", status: "awaiting", current, auto: false, spec: { goal: "g", background: null, criteria: [{ id: "AC-1", text: "返回 0" }], allowed_paths: [], forbidden_paths: [], verify_commands: ["make test"] }, verify: null, rollbacks: [], legs, created_at: 1, updated_at: 1 },
});
const chain3 = (at: number, o: Partial<RelayLeg>) => [leg({ ordinal: 1, status: at > 1 ? "confirmed" : "pending" }), leg({ ordinal: 2, role: "execute", status: at > 2 ? "confirmed" : "pending" }), leg({ ordinal: 3, role: "review", engine: "grok" })].map((l) => (l.ordinal === at ? { ...l, ...o } : l));
const card = (v: RelayView) => mount(<RelayCard taskId="t" view={v} onView={() => {}} onShowChanges={() => {}} />);

test("确认卡：越界未接受不能交棒，可还原；修改后的结论随确认提交", async () => {
  const bad = { changed: [{ path: "x", status: "M", additions: 1, deletions: 0 }], violations: [{ path: "hub/a", reason: "命中禁止路径 hub/" }], between: [], head_moved: null, refs: [], missing_criteria: [], snapshot_error: null };
  await card(view(2, chain3(2, { status: "awaiting", packet: { ...emptyPacket, summary: "改好了" }, checks: bad })));
  const go = () => btn("确认，交给第 3 棒")!;
  expect(go().disabled).toBe(true);
  await click(btn("还原这些文件"));
  expect(named("relayRollback")[0]).toEqual(["relayRollback", "t", 2, true]);
  await click($<HTMLInputElement>(".relay-warn input"));
  await type($<HTMLTextAreaElement>(".relay-field textarea")!, "改好了，另见说明");
  await click(go());
  expect(named("relayConfirm")[0][2]).toMatchObject({ ordinal: 2, accept_violations: true, packet: { summary: "改好了，另见说明" } });
});

test("额度耗尽默认接着做；检查不通过可一键返工；没有产出不能空手交棒", async () => {
  await card(view(2, chain3(2, { status: "interrupted", failure_kind: "quota_exhausted", failure: "额度用完" })));
  expect(el.textContent).toContain("额度耗尽，现场已保留");
  await click(btn("接着做"));
  expect(named("relayRun")[0].slice(1, 3)).toEqual(["t", "continue"]);

  await card(view(3, chain3(3, { status: "awaiting", packet: { ...emptyPacket, summary: "缺测试", verdict: "rework", steps: ["补测试"] } })));
  await click(btn("返工并复查"));
  expect(named("relayConfirm")[0][2].append.map((l: any) => [l.role, l.engine])).toEqual([["execute", "claude"], ["review", "grok"]]);

  await card(view(1, chain3(1, { status: "awaiting", packet_error: "没有按约定给出交接块" })));
  expect(el.textContent).toContain("本棒没有任何产出");
  expect(btn("确认，交给第 2 棒")!.disabled).toBe(true);
});

test("验证结果过期时如实标出", async () => {
  const v = view(3, chain3(3, { status: "awaiting", packet: { ...emptyPacket, summary: "通过", verdict: "pass" } }));
  v.chain.verify = { tree: "a", results: [{ command: "make test", exit_code: 0, note: null, duration_ms: 1, output: "" }], mutated: [], at: 1 };
  await card(v);
  expect(el.textContent).toContain("结果已过期");
  await card({ ...v, verify_fresh: true });
  expect(el.textContent).toContain("全部通过，结果对应当前内容");
});

test("接入 Agent 时选默认模型与思考强度，也可以跟随 Agent 设置", async () => {
  const efforts = [{ id: "low", description: "" }, { id: "high", description: "" }];
  known.agentModels = () => [model("m1", "模型一", { is_default: true, efforts, default_effort: "low" })];
  known.agentsSave = () => AGENTS;
  await mount(null);
  const cfg = agent("fresh", "新 Agent");
  let done = askAgentDefaults(cfg);
  await flush(50);
  expect($(".dialog")!.textContent).toContain("跟随 Agent 设置（当前 模型一）");
  await click(btn("高"));
  await click(btn("保存"));
  await done;
  expect(named("agentsSave")[0][1]).toMatchObject({ id: "fresh", default_model: null, default_effort: "high" });
  done = askAgentDefaults(cfg);
  await flush(50);
  await click(btn("暂不设置"));
  await done;
  expect(named("agentsSave")).toHaveLength(1);
});

test("可切半自动；全自动停下时写明原因，运行中能随时切换", async () => {
  await mount(<NewTaskPage />);
  const box = $<HTMLTextAreaElement>(".nt-prompt")!;
  await type(box, "@opus执行→@grok检查 修复登录超时");
  await click($(".btn.send"));
  expect($(".relay-mode .on")!.textContent).toBe("全自动");
  await click(btn("半自动"));
  known.relayCreate = () => ({ task: { id: "t1" } });
  await click($(".btn.send"));
  expect(named("relayCreate")[0][3].auto).toBe(false);

  const v = view(3, chain3(3, { status: "awaiting", hold: "验证命令没有通过", packet: { ...emptyPacket, summary: "通过", verdict: "pass" } }));
  v.chain.auto = true;
  known.relaySetAuto = () => ({ ...v, chain: { ...v.chain, auto: false } });
  await card(v);
  expect(el.textContent).toContain("全自动已停下：验证命令没有通过");
  await click($(".relay-card .relay-mode button:last-child"));
  expect(named("relaySetAuto")[0]).toEqual(["relaySetAuto", "t", false]);
});

test("接力里的回合不单独回写胶囊，整条完成后按正式结果回写一次", async () => {
  const turn = { id: "u3", status: "completed", ended_at: 2 } as Turn;
  const v = view(3, chain3(3, { turn_id: "u3", status: "confirmed" }));
  v.chain.status = "done";
  const phase = { id: "i1", turn_id: "u3", kind: "notice", payload: { type: "phase", read_only: true } };
  known.relayView = () => v;
  known.taskDetail = () => ({ sessions: [], turns: [turn], source: { capsule_id: "c1", space_id: "s1" }, items: [phase, { id: "i2", turn_id: "u3", kind: "agent_message", payload: { text: "两条都满足" } }] });
  expect(await syncCompletedTurnToCapsule("t", turn)).toBeNull();
  expect(named("hub")).toHaveLength(0);
  await syncRelayResultToCapsule("t");
  expect(named("hub")).toEqual([["hub", "POST", "/api/capsules/c1/status", { status: "done", note: "两条都满足" }, "s1"]]);
  await syncRelayResultToCapsule("t");
  expect(named("hub"), "不重复回写").toHaveLength(1);
});
