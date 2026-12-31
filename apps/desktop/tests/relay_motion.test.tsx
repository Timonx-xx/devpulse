// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { RelayBrief, Task, TaskBrief } from "../src/api";
import { buildLinkGraph } from "../src/overview/linkModel";
import { RelayStrip, RelayToss } from "../src/overview/RelayTrack";
import { phaseLabel, relayTrack, stoppedHint } from "../src/relayTrack";
import { WidgetApp } from "../src/widget/WidgetApp";
import { buildWidgetSnapshotFromStore, type WidgetStoreSlice } from "../src/widget/widgetBridge";
import { buildWidgetScene, widgetSnapshotDigest, type WidgetTaskItem } from "../src/widget/widgetModel";

(globalThis as any).IS_REACT_ACT_ENVIRONMENT = true;
let host: HTMLElement, root: Root;
/** happy-dom 默认按「减弱动态效果」匹配，这里明确指定。 */
const motion = (reduce: boolean) => vi.spyOn(window, "matchMedia").mockImplementation((q) => ({ matches: reduce && q.includes("reduced-motion"), addEventListener() {}, removeEventListener() {} }) as never);
beforeEach(() => { motion(false); vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible"); host = document.body.appendChild(document.createElement("div")); root = createRoot(host); });
afterEach(async () => { vi.restoreAllMocks(); await act(async () => root.unmount()); host.remove(); });
const show = (el: React.ReactNode) => act(async () => root.render(el));

const relay = (current: number, status: RelayBrief["status"], total = 3, o: Partial<RelayBrief> = {}): RelayBrief => ({
  status, current, held: false, failure: null,
  legs: Array.from({ length: total }, (_, i) => ({
    engine: ["claude", "codex", "grok"][i % 3], role: i === 0 ? "plan" as const : i % 2 ? "execute" as const : "review" as const,
    status: status === "done" || i + 1 < current ? "confirmed" as const : i + 1 > current ? "pending" as const : status === "running" ? "running" as const : o.failure ? "interrupted" as const : "awaiting" as const,
  })), ...o,
});
const states = (r: RelayBrief, blocked = false) => relayTrack(r, blocked).nodes.map((n) => n.state);

describe("接力画法", () => {
  test("球从上一棒抛给当前棒；等人处理时停在两棒之间；中断与完成没有球", () => {
    expect(states(relay(2, "running"))).toEqual(["ok", "now", "idle"]);
    expect(relayTrack(relay(2, "running")).ball).toEqual({ from: 0, to: 1 });
    expect(relayTrack(relay(1, "running")).ball).toEqual({ from: null, to: 0 });
    expect(states(relay(2, "awaiting"))).toEqual(["ok", "ok", "next"]);
    expect(relayTrack(relay(2, "awaiting")).ball).toEqual({ from: 1, to: 2 });
    expect(states(relay(3, "awaiting"))).toEqual(["ok", "ok", "wait"]);
    expect(states(relay(2, "awaiting", 3, { failure: "quota_exhausted" }))).toEqual(["ok", "bad", "idle"]);
    expect(relayTrack(relay(2, "awaiting", 3, { failure: "quota_exhausted" })).ball).toBeNull();
    expect(states(relay(2, "running"), true)).toEqual(["ok", "wait", "idle"]);
    expect(states(relay(3, "done"))).toEqual(["ok", "ok", "ok"]);
  });

  test("最多画 3 棒，两端收成 +N，总数对得上", () => {
    for (let total = 2; total <= 12; total++) for (let at = 1; at <= total; at++) {
      const t = relayTrack(relay(at, "running", total));
      expect(t.nodes.length).toBe(Math.min(3, total));
      expect(t.before + t.nodes.length + t.after).toBe(total);
      expect(t.nodes.some((n) => n.ordinal === at && n.state === "now")).toBe(true);
    }
    const mid = relayTrack(relay(5, "running", 9));
    expect([mid.before, mid.nodes.map((n) => n.ordinal), mid.after]).toEqual([3, [4, 5, 6], 3]);
  });

  test("文案区分待确认、待处理与额度耗尽", () => {
    expect(phaseLabel(relay(2, "running"))).toBe("执行中");
    expect(phaseLabel(relay(1, "awaiting"))).toBe("待确认");
    expect(phaseLabel(relay(1, "awaiting", 3, { held: true }))).toBe("待处理");
    expect(phaseLabel(relay(2, "awaiting", 3, { failure: "quota_exhausted" }))).toBe("额度耗尽");
    expect(stoppedHint(relay(2, "awaiting", 3, { failure: "user_stopped" }))).toContain("换 Agent");
  });
});

describe("概览", () => {
  test("项目行逐格爪印与运行卡抛线只在运行时出现，停下后换成静止样式", async () => {
    await show(<><RelayStrip relay={relay(2, "running")} /><RelayToss relay={relay(2, "running")} /></>);
    expect(host.querySelectorAll(".rl-paws.step path")).toHaveLength(3);
    expect(host.querySelector(".rl-strip")!.getAttribute("aria-label")).toBe("接力第 2 棒，共 3 棒，Codex 执行中");
    expect(host.querySelectorAll(".rl-x")).toHaveLength(3);
    expect(host.querySelector(".rl-toss")!.textContent).toContain("待检查");

    await show(<><RelayStrip relay={relay(1, "awaiting", 2)} blocked /><RelayToss relay={relay(1, "awaiting", 2)} blocked /></>);
    expect(host.querySelectorAll(".rl-paws.step, .rl-x, .rl-ripple")).toHaveLength(0);
    expect(host.querySelector(".rl-hold")).not.toBeNull();
    expect(host.textContent).toContain("待接棒");

    await show(<RelayToss relay={relay(2, "awaiting", 3, { failure: "quota_exhausted" })} />);
    expect(host.querySelector(".rl-loose")).not.toBeNull();
    expect(host.querySelectorAll(".rl-x, .rl-hold, .rl-ripple")).toHaveLength(0);
  });

  test("只有停下的接力时连线转为静止，还有别的任务在跑就照常", () => {
    const task = (id: string, status: Task["status"]): Task => ({ id, space_id: "local", project_id: "p", title: id, title_source: "user", status, pinned: false, scratch: false, archived_at: null, created_at: 1, updated_at: 1, last_activity_at: 1, rev: 1, origin_device: "d" });
    const brief = (id: string, r: RelayBrief | null, waiting = false): TaskBrief => ({ task_id: id, engine: "codex", model: null, exec_device: "d", branch: null, turns: 1, turn_status: "running", started_at: 1, ended_at: null, failure_message: null, awaiting_confirmation: waiting, relay: r });
    const graph = (tasks: Task[], briefs: TaskBrief[]) => buildLinkGraph({
      tasks, briefs: Object.fromEntries(briefs.map((b) => [b.task_id, b])), projects: [{ id: "p", space_id: "local", name: "P", remote_url: null, created_at: 1, updated_at: 1, rev: 1, local_path: "/p" }],
      spaces: [{ id: "local", kind: "local", name: "个人", hub_url: null, created_at: 1, updated_at: 1, rev: 1 } as never], hubSpaces: [], activeSpaceId: "local", devices: {}, localId: "d", pick: null, expanded: {},
    });
    const stopped = graph([task("a", "attention")], [brief("a", relay(1, "awaiting"), true)]);
    expect(new Set(stopped.wires.map((w) => w.relay))).toEqual(new Set(["waiting"]));
    expect(stopped.spaces.shown[0].projects.shown[0].relay?.blocked).toBe(true);
    const mixed = graph([task("a", "attention"), task("b", "active")], [brief("a", relay(1, "awaiting"), true), brief("b", null)]);
    expect(new Set(mixed.wires.map((w) => w.relay))).toEqual(new Set([""]));
    const running = graph([task("a", "active")], [brief("a", relay(2, "running"))]);
    expect(running.wires.every((w) => w.relay === "running")).toBe(true);
    expect(graph([task("a", "done")], [brief("a", relay(3, "done"))]).spaces.shown[0].projects.shown[0].relay).toBeNull();
  });
});

const item = (id: string, status: WidgetTaskItem["status"], r: RelayBrief | null = null, o: Partial<WidgetTaskItem> = {}): WidgetTaskItem => ({
  id, space_id: "s", title: "重做链路图动效", engine: "codex", status, step: "编写 SVG", started_at: 1, ended_at: null, progress_done: null, progress_total: null,
  additions: null, deletions: null, files_changed: null, exit_code: null, is_bot: false, updated_at: 1, relay: r, ...o,
});

describe("小组件", () => {
  test("接力占用抛接区，其他任务不丢；停下与完成不再有动画", () => {
    const s = buildWidgetScene([item("a", "running", relay(2, "running")), item("b", "running"), item("c", "attention"), item("d", "failed"), item("e", "unread")]);
    expect([s.mode, s.animate, s.relay?.id, s.attentionBall?.id, s.failedBall?.id]).toEqual(["relay", true, "a", "c", "d"]);
    expect(s.overflowTasks.map((t) => t.id)).toEqual(["b", "e"]);
    expect(buildWidgetScene([item("a", "attention", relay(1, "awaiting"))])).toMatchObject({ mode: "relay", animate: false });
    expect(buildWidgetScene([item("a", "attention", relay(2, "running"))])).toMatchObject({ mode: "relay", animate: false });
    expect(buildWidgetScene([item("a", "attention", relay(1, "awaiting")), item("b", "running")])).toMatchObject({ mode: "juggle", relay: null });
    // 两条接力同时跑：最近活跃的变了也不来回切换
    const two = (x: number, y: number) => buildWidgetScene([item("a", "running", relay(2, "running"), { updated_at: x }), item("b", "running", relay(1, "running"), { updated_at: y })]).relay?.id;
    expect([two(1, 2), two(2, 1)]).toEqual(["a", "a"]);
  });

  test("抛球、悬停定格与逐棒说明，点任意一棒打开任务", async () => {
    const open = vi.fn();
    const at = (r: RelayBrief, status: WidgetTaskItem["status"] = "running", hover: string | null = null) =>
      show(<WidgetApp previewSnapshot={{ theme: "light", tasks: [item("a", status, r)], updated_at: 1 }} previewHoverKey={hover} onPreviewOpenTask={open} />);
    const q = (s: string) => host.querySelector(s);
    await at(relay(2, "running"));
    expect(host.querySelectorAll(".relay-x")).toHaveLength(3);
    expect(q('[data-testid="widget-popover-cloud"]')).toBeNull();
    await at(relay(2, "running"), "running", "a");
    expect(q(".wgt-stage")!.className).toContain("is-paused");
    expect(q('[data-testid="widget-popover-cloud"]')!.textContent).toMatch(/接力 2\/3 · 重做链路图动效.*Codex 执行中 · 编写 SVG.*2\/3/);
    await at(relay(2, "running"), "running", "a#1");
    expect(q('[data-testid="widget-popover-cloud"]')!.textContent).toContain("第 1 棒 Claude Code · 规划已完成");
    await at(relay(2, "running"), "running", "a#3");
    expect(q('[data-testid="widget-popover-cloud"]')!.textContent).toContain("第 3 棒 Grok · 待检查");
    await act(async () => { q('[data-testid="widget-ball-a#3"]')!.dispatchEvent(new MouseEvent("click", { bubbles: true })); });
    expect(open).toHaveBeenCalledWith("a", null);

    await at(relay(1, "awaiting"), "attention");
    expect(host.querySelectorAll(".relay-x, .relay-ripple, .relay-catch")).toHaveLength(0);
    expect(q(".relay-yarn.is-held")).not.toBeNull();
    await at(relay(2, "awaiting", 3, { failure: "quota_exhausted" }), "failed", "a");
    expect(q('[data-testid="widget-popover-cloud"]')!.textContent).toMatch(/额度耗尽.*去处理/);
    await at(relay(3, "done"), "unread");
    expect(q(".badge-dot-unread")).not.toBeNull();
    expect(host.querySelectorAll(".relay-yarn")).toHaveLength(0);
  });

  test("系统要求减弱动态效果时不抛球，改用箭头", async () => {
    motion(true);
    await show(<WidgetApp previewSnapshot={{ theme: "light", tasks: [item("a", "running", relay(2, "running"))], updated_at: 1 }} />);
    expect(host.querySelectorAll(".relay-x")).toHaveLength(0);
    expect(host.querySelector('[data-testid="widget-relay-arrow"]')).not.toBeNull();
  });

  test("两棒交接的间隙仍算运行中，额度耗尽算中断；棒次变化才跨窗同步", () => {
    const slice = (status: Task["status"], turn: TaskBrief["turn_status"], r: RelayBrief, waiting = false): WidgetStoreSlice => ({
      tasks: [{ id: "a", space_id: "s", project_id: "p", title: "x", title_source: "user", status, pinned: false, scratch: false, archived_at: null, created_at: 1, updated_at: 1, last_activity_at: 1, rev: 1, origin_device: "d" }],
      briefs: { a: { task_id: "a", engine: "codex", model: null, exec_device: "d", branch: null, turns: 1, turn_status: turn, started_at: 1, ended_at: 2, failure_message: null, awaiting_confirmation: waiting, relay: r } },
      details: {}, live: {}, diffTotals: {}, unread: {}, pendingApprovals: new Set(),
    });
    const snap = (...a: Parameters<typeof slice>) => buildWidgetSnapshotFromStore(slice(...a), "light", 1);
    expect(snap("active", "completed", relay(2, "running")).tasks[0].status).toBe("running");
    const quota = snap("attention", "failed", relay(2, "awaiting", 3, { failure: "quota_exhausted" }), true).tasks[0];
    expect([quota.status, quota.step]).toEqual(["failed", "额度耗尽，改动已保留，可换 Agent 续做"]);
    expect(snap("attention", "completed", relay(1, "awaiting"), true).tasks[0]).toMatchObject({ status: "attention", step: "交接内容已生成，点击核对" });
    const dig = (n: number) => widgetSnapshotDigest(snap("active", "running", relay(n, "running")));
    expect(dig(1)).not.toBe(dig(2));
    expect(dig(2)).toBe(dig(2));
  });
});
