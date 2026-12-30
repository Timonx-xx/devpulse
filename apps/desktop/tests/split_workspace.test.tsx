// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { beforeEach, describe, expect, test, vi } from "vitest";

const m = vi.hoisted(() => ({ interrupt: vi.fn(), taskDetail: vi.fn(async () => ({ task: {}, sessions: [], turns: [], items: [], usage: [] })) }));
vi.mock("../src/api", async (orig) => ({
  ...(await orig<typeof import("../src/api")>()),
  api: new Proxy({ interrupt: m.interrupt, taskDetail: m.taskDetail } as Record<string, unknown>, {
    get: (t, k: string) => t[k] ?? (async () => (["listTasks"].includes(k) ? tasks : k === "listSpaces" ? spaces : [])),
  }),
}));

import { actions, getState } from "../src/store";
import { parseSplit, serializeSplit, slotBoxes, slotsOf, taskIdsOf, visibleTaskIds } from "../src/splitLayout";
import { dropTask, sideAt } from "../src/splitDrag";
import { SplitCanvas } from "../src/components/SplitCanvas";
import type { CanvasView } from "../src/splitLayout";
import { usePane } from "../src/pane";
import { useState } from "react";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const spaces = [{ id: "s1", kind: "local", name: "个人" }, { id: "s2", kind: "team", name: "团队" }];
const task = (id: string, space = "s1") => ({ id, space_id: space, title: `任务 ${id}`, status: "active", archived_at: null, last_activity_at: 1, created_at: 1 });
let tasks = ["a", "b", "c", "d", "e"].map((id) => task(id)).concat(task("x", "s2"));

const t = (id: string) => ({ kind: "task" as const, id });
const ids = () => taskIdsOf(getState().split);
const shape = () => getState().split?.columns.map((c) => c.rows.length);

beforeEach(async () => {
  tasks = ["a", "b", "c", "d", "e"].map((id) => task(id)).concat(task("x", "s2"));
  await actions.refresh();
  actions.selectSpace("s1");
  while (getState().split) actions.closeSlot(getState().split!.focusedId);
  actions.go(t("a"));
  m.interrupt.mockClear();
});

describe("分屏布局", () => {
  test("1 → 2 → 3 → 4 逐步拆分，第 5 格被拒绝且布局不变", () => {
    expect(getState().split).toBeNull();
    expect(actions.splitOpen(t("b"), "right")).toBe(true);
    expect(shape()).toEqual([1, 1]);
    actions.splitOpen(t("c"), "down");
    expect(shape()).toEqual([1, 2]);
    actions.splitOpen(t("d"), "left");
    expect(shape()).toEqual([2, 2]);
    const before = getState().split;
    expect(actions.splitOpen(t("e"), "right")).toBe(false);
    expect(getState().split).toBe(before);
    const boxes = slotBoxes(before!);
    expect(boxes.map((b) => b.index)).toEqual([1, 2, 3, 4]);
    expect(boxes.reduce((n, b) => n + b.width * b.height, 0)).toBeCloseTo(10000);
  });

  test("关闭窗格只关视图，不终止会话；剩一格时退回单页", () => {
    actions.splitOpen(t("b"), "right");
    actions.closeSlot(getState().split!.focusedId);
    expect(getState().split).toBeNull();
    expect(getState().view).toEqual(t("a"));
    expect(m.interrupt).not.toHaveBeenCalled();
  });

  test("同一任务不会出现两次：再次打开只移动焦点，拆分则换位置", () => {
    actions.splitOpen(t("b"), "right");
    actions.go(t("a"));
    expect(ids()).toEqual(["a", "b"]);
    expect(getState().view).toEqual(t("a"));
    actions.splitOpen(t("b"), "down");
    expect(shape()).toEqual([2]);
    expect(ids()).toEqual(["a", "b"]);
  });

  test("打开新任务只替换焦点格；去概览再回来布局仍在", () => {
    actions.splitOpen(t("b"), "right");
    actions.go(t("c"));
    expect(ids()).toEqual(["a", "c"]);
    actions.go({ kind: "overview" });
    expect(ids()).toEqual(["a", "c"]);
    expect(visibleTaskIds(getState().split, getState().view)).toEqual([]);
    actions.backToSplit();
    expect(getState().view).toEqual(t("c"));
  });

  test("放大一格后只有该格算可见，切换焦点时放大跟随", () => {
    actions.splitOpen(t("b"), "right");
    actions.toggleMaximize(getState().split!.focusedId);
    expect(visibleTaskIds(getState().split, getState().view)).toEqual(["b"]);
    actions.focusPane(1);
    expect(visibleTaskIds(getState().split, getState().view)).toEqual(["a"]);
    actions.toggleMaximize(getState().split!.focusedId);
    expect(visibleTaskIds(getState().split, getState().view)).toEqual(["a", "b"]);
  });

  test("任务被删除后所在窗格自动收起；停在概览时不会跳走", () => {
    actions.splitOpen(t("b"), "right");
    actions.splitOpen(t("c"), "down");
    actions.handle({ type: "task_removed", task_id: "c" } as never);
    expect(ids()).toEqual(["a", "b"]);
    actions.go({ kind: "overview" });
    actions.handle({ type: "task_removed", task_id: "b" } as never);
    expect(getState().split).toBeNull();
    expect(getState().view.kind).toBe("overview");
  });

  test("分屏中的任务完成不标未读，未显示的任务照常标记", () => {
    vi.spyOn(document, "hasFocus").mockReturnValue(true);
    actions.splitOpen(t("b"), "right");
    for (const id of ["a", "b", "c"]) actions.handle({ type: "notify", task_id: id, title: "完成", body: "", level: "success" } as never);
    expect(getState().unread).toEqual({ c: true });
  });

  test("各空间布局互不影响，切回后恢复", () => {
    actions.splitOpen(t("b"), "right");
    actions.selectSpace("s2");
    expect(getState().split).toBeNull();
    actions.selectSpace("s1");
    expect(ids()).toEqual(["a", "b"]);
  });

  test("保存的布局不含未发送的提示词；损坏的数据直接忽略", () => {
    actions.splitOpen({ kind: "new", projectId: "p", prompt: "机密草稿" }, "right");
    const raw = serializeSplit(getState().split!);
    expect(raw).not.toContain("机密草稿");
    expect(slotsOf(parseSplit(raw)).map((s) => s.content.kind)).toEqual(["task", "new"]);
    for (const bad of [null, "", "{", "{}", '{"columns":[{"rows":[{"id":"1","content":{"kind":"task","id":"a"}}]}]}']) expect(parseSplit(bad)).toBeNull();
  });
});

describe("拖放落点", () => {
  const r = { left: 100, top: 0, width: 1000, height: 600 };
  test("靠边拆分、中间替换", () => {
    expect([sideAt(120, 300, r), sideAt(1080, 300, r), sideAt(600, 20, r), sideAt(600, 590, r), sideAt(600, 300, r)]).toEqual(["left", "right", "up", "down", "center"]);
  });
  test("拖到某格中间时与已打开的位置互换", () => {
    actions.splitOpen(t("b"), "right");
    dropTask("b", { slotId: slotsOf(getState().split)[0].id, side: "center" });
    expect(ids()).toEqual(["b", "a"]);
  });
});

test("拆分与关闭时已有窗格不重新加载，输入内容保留", async () => {
  const Page = ({ view }: { view: CanvasView }) => {
    const [mounted] = useState(() => Math.random());
    return <output data-id={view.kind === "task" ? view.id : "new"} data-count={usePane().count}>{mounted}</output>;
  };
  const el = document.createElement("div");
  document.body.append(el);
  const root = createRoot(el);
  const View = () => { const [, set] = useState(0); (globalThis as { rerender?: () => void }).rerender = () => set((n) => n + 1); return <SplitCanvas view={getState().view as CanvasView} render={(v) => <Page key={v.kind === "task" ? v.id : "new"} view={v} />} />; };
  await act(() => root.render(<View />));
  const at = (id: string) => el.querySelector(`[data-id="${id}"]`)?.textContent;
  const first = at("a");
  expect(el.querySelectorAll(".split-root.solo")).toHaveLength(1);
  await act(() => { actions.splitOpen(t("b"), "right"); });
  expect(el.querySelectorAll(".split-cell")).toHaveLength(2);
  expect(at("a")).toBe(first);
  const second = at("b");
  await act(() => { actions.closeSlot(slotsOf(getState().split)[0].id); (globalThis as { rerender?: () => void }).rerender!(); });
  expect(at("b")).toBe(second);
  expect(at("a")).toBeUndefined();
  await act(() => root.unmount());
});
