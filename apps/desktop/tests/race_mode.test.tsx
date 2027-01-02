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

import { resetPilotPageCaches } from "../src/agentReadiness";
import { resetCapsuleAutoSyncForTest, syncCompletedTurnToCapsule } from "../src/capsuleAutoSync";
import { ModalHost } from "../src/components/Modals";
import { RaceArena } from "../src/components/RaceArenaBar";
import { Sidebar } from "../src/components/Sidebar";
import { NewTaskPage } from "../src/pages/NewTaskPage";
import { liveRace, openRace, raceWorkspace } from "../src/race";
import { closeSlot, moveEdge, orderedSlots, parseSplit, serializeSplit, slotBoxes, type SplitWorkspace } from "../src/splitLayout";
import { slotsOf, taskIdsOf } from "../src/splitLayout";
import { actions, getState } from "../src/store";

const task = (id: string) => ({ id, title: "修复并发", space_id: "me", project_id: "p", scratch: false, status: "done", pinned: false, archived_at: null, created_at: 1, updated_at: 1, last_activity_at: 1, rev: 1 });
const entry = (n: number, o: object = {}) => ({
  ordinal: n, task_id: `t${n}`, engine: n === 1 ? "codex" : "claude", model: null, effort: null, disposition: "pending", task_status: "done", turn_status: "completed", busy: false,
  branch: `devpulse/${n}`, cwd_exists: true, archived: false, elapsed_ms: 41000, running_since: null, total_tokens: 16000, changed_files: 2, additions: 74, deletions: 18, dirty_count: 0,
  test_passed: 1, test_failed: 0, drift_status: null, ...o,
});
const group = { id: "r1", space_id: "me", project_id: "p", title: "修复并发", prompt: "修复并发", base_ref: "main", base_commit: "a1b2c3d4e5f6", scratch: false, read_only_start: false, status: "ready_to_pick", winner_task_id: null, target_branch: null, undo_ref: null, losers_cleaned_at: null, created_at: 1, updated_at: 1 };
const lanes = (n: number, o: Record<string, object> = {}) => Object.fromEntries([1, 2, 3, 4].slice(0, n).map((i) => [`t${i}`, { race_id: "r1", ordinal: i, total: n, disposition: "pending", status: "ready_to_pick", title: "修复并发", ...o[`t${i}`] }]));
const named = (k: string) => calls.filter((c) => c[0] === k);

let el: HTMLDivElement;
let root: Root;
const flush = (ms = 0) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const $ = <T extends HTMLElement>(s: string) => document.querySelector<T>(s);
const btn = (t: string, scope = "") => [...document.querySelectorAll<HTMLButtonElement>(`${scope} button`)].find((b) => b.textContent?.includes(t));
const click = async (b: HTMLElement | null | undefined, init: MouseEventInit = {}) => { await act(async () => { b!.dispatchEvent(new MouseEvent("click", { bubbles: true, ...init })); }); await flush(); };

beforeEach(async () => {
  vi.useFakeTimers();
  localStorage.clear();
  localStorage.setItem("dp.lastAgent", "codex");
  resetCapsuleAutoSyncForTest();
  calls.length = 0;
  for (const k of Object.keys(known)) delete known[k];
  const model = (id: string, name: string, is_default = false) => ({ id, name, description: "", is_default, efforts: [], default_effort: null, images: true });
  Object.assign(known, {
    listTasks: () => [], listProjects: () => [{ id: "p", name: "示例项目", space_id: "me", local_path: "/tmp/x", created_at: 1, updated_at: 1 }],
    listSpaces: () => [{ id: "me", kind: "local", name: "个人空间" }], hubSpaces: () => [], pendingApprovals: () => [], taskBriefs: () => [], raceMemberships: () => ({}),
    agentsList: () => [{ id: "codex", name: "Codex", enabled: true }, { id: "claude", name: "Claude Code", enabled: true }],
    agentsScan: () => ["codex", "claude"].map((id) => ({ id, name: id, enabled: true, found: true, install_hint: "", login_hint: "" })),
    agentsReadinessCheck: (id: string) => ({ selected_id: id, selected_ready: true, ready_agents: [], agents: [] }),
    agentModels: (id: string) => [model(`${id}-a`, `${id} A`, true), model(`${id}-b`, `${id} B`)],
    pilotEnvCheck: () => ({ os: "macos", git: { ok: true, version: "2" } }), onboardingDone: () => true,
    codexProbe: () => ({ found: true, version: "1", app_server_ok: true, logged_in: true, state: "ready", elapsed_ms: 1 }),
    raceDetail: () => ({ group, entries: [entry(1), entry(2)] }),
  });
  resetPilotPageCaches();
  actions.go({ kind: "new" });
  await actions.refresh();
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});
afterEach(async () => {
  await act(async () => root.unmount());
  for (const s of slotsOf(getState().split)) actions.closeSlot(s.id);
  document.body.innerHTML = "";
  vi.useRealTimers();
});
const mount = async (node: React.ReactNode) => { await act(async () => root.render(<>{node}<ModalHost /></>)); await flush(300); };
const arena = async (n = 2) => {
  known.listTasks = () => [1, 2, 3, 4].slice(0, n).map((i) => task(`t${i}`));
  known.raceMemberships = () => lanes(n);
  await actions.refresh();
  await act(async () => actions.openSplit(raceWorkspace("r1", ["t1", "t2"])));
  await mount(<RaceArena />);
};

test("按住 Shift 点模型加入对比，强制独立副本，同一份需求发给每一路，发车后并排打开", async () => {
  known.raceMemberships = () => lanes(3);
  known.raceCreate = () => ({ group, entries: [entry(1), entry(2), entry(3)] });
  known.raceDetail = known.raceCreate;
  await mount(<NewTaskPage initialPrompt="修复并发" fromFeishu={{ itemId: "f1", title: "并发 401", sourceUrl: "", bindingTitle: "需求", itemType: "requirement" }} />);
  expect($("[data-testid=race-roster]")).toBeNull();
  await click($("[aria-label^=工作区模式]"));
  await click(btn("直接改当前目录", ".menu") ?? [...document.querySelectorAll<HTMLElement>("[role=option]")].find((o) => o.textContent?.includes("直接改当前目录")));
  expect(el.textContent).toContain("当前工作方式：直接改原项目目录");

  await click($(".nt-card .select.model"));
  await click(btn("codex B", ".menu"), { shiftKey: true });
  await click(btn("跟随 Codex 默认", ".menu"), { shiftKey: true });
  expect(document.querySelectorAll(".race-lane")).toHaveLength(3);
  expect(el.textContent).not.toContain("当前工作方式：直接改原项目目录");

  await click($(".btn.send"));
  await flush(50);
  const req = named("raceCreate")[0][1];
  expect(req.contestants).toEqual([
    { engine: "codex", model: null, effort: null }, { engine: "codex", model: "codex-b", effort: null }, { engine: "codex", model: null, effort: null },
  ]);
  expect(req.first).toMatchObject({ text: "修复并发", read_only: true });
  expect(named("createTask")).toHaveLength(0);
  expect(named("driftTaskSpecSave").map((c) => c[1].task_id)).toEqual(["t1", "t2", "t3"]);
  expect(getState().split?.raceId).toBe("r1");
  expect(taskIdsOf(getState().split)).toContain("t1");
});

test("移除到只剩一路即恢复普通任务；第一路被移除时由第二路顶上", async () => {
  known.createTask = () => ({ task: task("t9"), sessions: [], turns: [], items: [], usage: [] });
  await mount(<NewTaskPage initialPrompt="修复并发" />);
  await click($("[aria-label^=添加对比模型]"));
  await click(btn("Claude Code", ".menu"));
  await click($("[aria-label='移除第 1 路']"));
  expect($("[data-testid=race-roster]")).toBeNull();
  await click($(".btn.send"));
  await flush(50);
  expect(named("raceCreate")).toHaveLength(0);
  expect(named("createTask")[0][1].engine).toBe("claude");
});

test("某一路未登录时不开赛，并指出是哪一路", async () => {
  known.agentsReadinessCheck = (id: string) => ({ selected_id: id, selected_ready: id !== "claude", ready_agents: [], agents: [] });
  await mount(<NewTaskPage initialPrompt="修复并发" />);
  await click($("[aria-label^=添加对比模型]"));
  await click(btn("Claude Code", ".menu"));
  await click($(".btn.send"));
  expect(named("raceCreate")).toHaveLength(0);
  expect(getState().toasts.some((t) => t.title.includes("#2 Claude Code 尚未就绪"))).toBe(true);
});

test("选定方案：合并后带撤销点记录胜者，确认后清理落选", async () => {
  known.taskDetail = (id: string) => ({ task: task(id), sessions: [{ id: "s", branch: "devpulse/2", engine: "claude" }], turns: [], items: [], usage: [] });
  known.gitOverview = () => ({ status: { branch: "main" } });
  known.gitPreMergeCheck = () => [];
  known.gitOp = () => ({ ok: true, message: "已合并", undo_ref: "refs/devpulse/undo/1-main", conflicts: [] });
  known.racePickWinner = () => ({ group: { ...group, status: "merged" }, entries: [entry(1, { disposition: "discarded" }), entry(2, { disposition: "winner" })] });
  known.raceCleanupLosers = () => ({ cleaned: 1, snapshots: 1, kept: [] });
  await arena();
  expect($("[data-testid=race-bar]")!.textContent).toMatch(/基线 main@a1b2c3d4[\s\S]*#1[\s\S]*\+74[\s\S]*通过/);
  await click(btn("选定方案", ".race-bar"));
  await click(btn("#2 Claude Code", ".menu"));
  await flush(50);
  expect($(".dialog")!.textContent).toContain("main");
  await click($(".dialog-f .primary"));
  await flush(50);
  expect(named("gitOp")[0][2]).toEqual({ op: "merge", branch: "devpulse/2" });
  expect(named("racePickWinner")[0].slice(1)).toEqual(["r1", "t2", "main", "refs/devpulse/undo/1-main"]);
  expect(named("raceCleanupLosers")).toHaveLength(0);
  expect($(".dialog")!.textContent).toContain("归档其余 1 个方案");
  await click($(".dialog-f .primary"));
  expect(named("raceCleanupLosers")[0][1]).toBe("r1");
});

test("运行中的方案不能选；合并后可撤销", async () => {
  known.raceDetail = () => ({ group, entries: [entry(1, { busy: true, running_since: 1, turn_status: "running" }), entry(2, { changed_files: 0 })] });
  known.racePickWinner = () => ({ group: { ...group, status: "picked" }, entries: [] });
  await arena();
  await click(btn("选定方案", ".race-bar"));
  expect(btn("#1 Codex", ".menu")!.disabled).toBe(true);
  // 没有改动的方案只记录选择，不触发合并
  known.taskDetail = (id: string) => ({ task: task(id), sessions: [], turns: [], items: [], usage: [] });
  await click(btn("#2 Claude Code", ".menu"));
  await flush(50);
  await click($(".dialog-f .primary"));
  expect(named("racePickWinner")[0].slice(1)).toEqual(["r1", "t2", null, null]);
  expect(named("gitOp")).toHaveLength(0);

  known.raceDetail = () => ({ group: { ...group, status: "merged", target_branch: "main" }, entries: [entry(1, { disposition: "discarded", archived: true }), entry(2, { disposition: "winner" })] });
  known.raceUndoMerge = () => ({ detail: { group, entries: [] }, message: "已撤销", warnings: [] });
  await flush(8000);
  await click(btn("撤销合并", ".race-bar"));
  await click($(".dialog-f .danger, .dialog-f .primary"));
  expect(named("raceUndoMerge")).toHaveLength(1);
});

test("改动对比列出文件并集，并排展示两路，可把单个文件带入另一路", async () => {
  known.raceCompareFiles = () => [
    { path: "src/lock.rs", cells: [{ ordinal: 1, status: "M", additions: 3, deletions: 1, binary: false }, { ordinal: 2, status: "M", additions: 5, deletions: 0, binary: false }] },
    { path: "tests/lock.rs", cells: [{ ordinal: 2, status: "A", additions: 9, deletions: 0, binary: false }] },
  ];
  known.raceFileDiff = (_r: string, t: string) => `@@ -1 +1 @@\n+from ${t}`;
  await arena();
  await click(btn("改动对比", ".race-bar"));
  await flush();
  expect([...document.querySelectorAll(".race-side")].map((s) => s.textContent)).toEqual([expect.stringContaining("from t1"), expect.stringContaining("from t2")]);
  await click(btn("tests/lock.rs", ".race-files"));
  await flush();
  const [a, b] = document.querySelectorAll(".race-side");
  expect(a.textContent).toContain("没有改动此文件");
  await click(b.querySelector<HTMLElement>("footer .btn"));
  await click($(".dialog-f .primary"));
  expect(named("raceTakeFile")[0].slice(1)).toEqual(["r1", "t2", "t1", "tests/lock.rs"]);
});

test("补充说明发给每一路，没收到的如实提示", async () => {
  known.dispatch = (id: string) => { if (id === "t2") throw new Error("当前回合仍在运行"); return {}; };
  await arena();
  await click($("[aria-label=更多赛马操作]"));
  await click(btn("向全部方案补充说明", ".menu"));
  await act(async () => {
    const t = $<HTMLTextAreaElement>(".dialog textarea")!;
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(t, "补上单测");
    t.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await click($(".dialog-f .primary"));
  expect(named("dispatch").map((c) => c.slice(1, 3))).toEqual([["t1", "补上单测"], ["t2", "补上单测"]]);
  expect(getState().toasts.some((t) => t.title === "1 路未收到" && t.body?.includes("#2"))).toBe(true);
});

test("未选定的方案完成时不回写团队胶囊，选定后才写", async () => {
  const turn = { id: "u1", session_id: "s", status: "completed", ended_at: 2 } as never;
  const detail = { source: { kind: "capsule", capsule_id: "c", space_id: "team", capsule_no: 7 }, task: task("t1"), sessions: [], turns: [turn], items: [], usage: [] } as never;
  known.raceMemberships = () => lanes(2);
  expect(await syncCompletedTurnToCapsule("t1", turn, detail)).toBeNull();
  expect(named("hub")).toHaveLength(0);
  known.raceMemberships = () => lanes(2, { t1: { disposition: "winner", status: "merged" } });
  expect(await syncCompletedTurnToCapsule("t1", turn, detail)).toMatchObject({ status: "synced" });
  expect(named("hub")).toHaveLength(1);
});

test("侧栏把同场任务收在一起，点组头并排打开；放弃后恢复为普通任务", async () => {
  known.listTasks = () => ["t1", "t2", "x"].map(task);
  known.raceMemberships = () => lanes(2);
  await actions.refresh();
  await mount(<Sidebar />);
  expect(document.querySelectorAll(".race-group")).toHaveLength(1);
  expect(document.querySelectorAll(".race-group .row")).toHaveLength(2);
  await click($(".race-group-t"));
  expect(taskIdsOf(getState().split).sort()).toEqual(["t1", "t2"]);
  await click($(".race-group-fold"));
  expect(document.querySelectorAll(".race-group .row")).toHaveLength(0);
  expect(liveRace({ ...lanes(1).t1, status: "abandoned" } as never)).toBeUndefined();
});

test("不论窗口宽窄各路都同屏：三路并排三列，四路两行两列，指定的那一路获得焦点", async () => {
  Object.defineProperty(window, "innerWidth", { value: 1240, configurable: true });
  const open = async (n: number, prefer?: string) => {
    known.raceDetail = () => ({ group, entries: Array.from({ length: n }, (_, i) => entry(i + 1)) });
    await act(async () => { await openRace("r1", prefer); });
    return getState().split!;
  };
  expect((await open(2)).columns.map((c) => c.rows.length)).toEqual([1, 1]);
  const three = await open(3, "t3");
  expect(three.columns.map((c) => c.rows.length)).toEqual([1, 1, 1]);
  expect(getState().view).toMatchObject({ kind: "task", id: "t3" });
  const four = await open(4);
  expect(four.columns.map((c) => c.rows.length)).toEqual([2, 2]);
  // 序号与参赛序号一致：上排 1 2，下排 3 4
  expect(orderedSlots(four).map((s) => s.content.kind === "task" && s.content.id)).toEqual(["t1", "t2", "t3", "t4"]);
  expect(slotBoxes(four).map((b) => [b.index, b.left, b.top])).toEqual([[1, 0, 0], [3, 0, 50], [2, 50, 0], [4, 50, 50]]);
});

test("三列可各自拖宽、恢复均分并随布局保存；关掉一格后回到两列均分", () => {
  const ws = raceWorkspace("r1", ["t1", "t2", "t3"]);
  const wide = (w: SplitWorkspace) => slotBoxes(w).map((b) => Math.round(b.width));
  expect(wide(ws)).toEqual([33, 33, 33]);
  const moved = moveEdge(ws, 1, 0.45);
  expect(wide(moved)).toEqual([45, 22, 33]);
  expect(wide(moveEdge(moved, 2, 0.1))).toEqual([45, 20, 35]);
  expect(wide(parseSplit(serializeSplit(moved))!)).toEqual([45, 22, 33]);
  expect(wide(moveEdge(moved, 1, null))).toEqual([33, 33, 33]);
  expect(wide(closeSlot(moved, moved.columns[0].rows[0].id).ws!)).toEqual([50, 50]);
});

test("核验开关默认关；打开后随派活传入，赛马、接力与飞书提单不显示", async () => {
  known.createTask = () => ({ task: task("t1") });
  const sw = () => btn("核验", ".nt-bar");
  await mount(<NewTaskPage initialPrompt="修复并发" />);
  expect(sw()!.getAttribute("aria-pressed")).toBe("false");
  expect(sw()!.classList.contains("nt-verify-btn")).toBe(true);
  expect(sw()!.classList.contains("on")).toBe(false);
  expect(sw()!.getAttribute("title")).toContain("核验");
  expect(btn("接力", ".nt-bar")!.getAttribute("title")).toContain("接力");
  expect(btn("同题赛马", ".nt-bar")!.getAttribute("title")).toContain("同题赛马");
  expect(el.textContent).not.toContain("没有证据不算完成");
  await click(sw());
  expect(sw()!.getAttribute("aria-pressed")).toBe("true");
  expect(sw()!.classList.contains("on")).toBe(true);
  expect(sw()!.getAttribute("title")).toContain("核验已开启");
  expect(el.textContent).toContain("逐条核对需求，没有证据不算完成。");
  await click(btn("接力", ".nt-bar"));
  expect(sw()).toBeUndefined();
  expect(btn("取消接力", ".nt-bar")!.classList.contains("on")).toBe(true);
  await click(btn("取消接力", ".nt-bar"));
  await click($(".btn.send"));
  await flush(50);
  expect(named("createTask")[0].at(-1)).toMatchObject({ acceptance: { criteria: [], carry: [] } });
});

test("没开核验时不带任何核验参数；飞书提单没有开关", async () => {
  known.createTask = () => ({ task: task("t1") });
  await mount(<NewTaskPage initialPrompt="修复并发" />);
  await click($(".btn.send"));
  await flush(50);
  expect(named("createTask")[0].at(-1)).toMatchObject({ acceptance: null });
  await mount(<NewTaskPage key="2" initialPrompt="x" fromFeishu={{ itemId: "f1", title: "并发 401", sourceUrl: "", bindingTitle: "需求", itemType: "requirement" }} />);
  expect(btn("核验", ".nt-bar")).toBeUndefined();
});

test("项目有未完成项时出现一行提示，带入后自动打开核验并随派活传入", async () => {
  known.createTask = () => ({ task: task("t1") });
  known.acceptanceOpen = () => [{ id: "o1", text: "Windows 实测", task_title: "导出" }, { id: "o2", text: "补测试", task_title: "导出" }];
  await mount(<NewTaskPage initialPrompt="修复并发" />);
  expect($("[data-testid=open-items]")!.textContent).toContain("本项目有 2 项未完成");
  await click(btn("带入新任务", "[data-testid=open-items]"));
  expect(document.querySelector(".dialog")!.textContent).toContain("带入未完成项");
  await click(document.querySelectorAll<HTMLElement>(".acpt-open input")[1]);
  await click(btn("带入 1 条"));
  expect($("[data-testid=open-items]")!.textContent).toContain("已带入 1 项未完成");
  await click($(".btn.send"));
  await flush(50);
  expect(named("createTask")[0].at(-1)).toMatchObject({ acceptance: { criteria: [], carry: ["o1"] } });
});
