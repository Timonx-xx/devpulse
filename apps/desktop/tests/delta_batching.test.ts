// @vitest-environment happy-dom
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => null) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

import { actions, flushPendingDeltas, getState, liveOf, useStore } from "../src/store";
import { layout, useLayout } from "../src/layout";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

/** 挂载一个只调用 hook 的组件，返回最近一次结果与渲染次数。 */
function mountHook<T>(hook: () => T) {
  const box = { current: undefined as T, renders: 0 };
  const Probe = () => { box.current = hook(); box.renders++; return null; };
  act(() => createRoot(document.createElement("div")).render(createElement(Probe)));
  return box;
}

const delta = (task: string, text: string, item = "i1") =>
  ({ type: "delta", task_id: task, turn_id: "t", item_id: item, kind: "agent", delta: text }) as never;

afterEach(() => flushPendingDeltas());

describe("流式增量按帧合并", () => {
  it("同一帧内 4 个会话的 100 条增量只通知一次，且文字不丢、不乱序", async () => {
    const probe = mountHook(() => useStore((s) => s.live));
    const base = probe.renders;
    const expected: Record<string, string> = {};
    for (let i = 0; i < 100; i++) {
      const task = `batch-${i % 4}`;
      expected[task] = (expected[task] ?? "") + `${i},`;
      actions.handle(delta(task, `${i},`));
    }
    expect(probe.renders - base).toBe(0);
    await act(async () => { await new Promise((r) => setTimeout(r, 60)); });
    expect(probe.renders - base).toBe(1);
    for (const [task, text] of Object.entries(expected)) expect(liveOf(getState(), task).deltas.i1.text).toBe(text);
  });

  it("其他事件到达前先落下已收到的增量", () => {
    actions.handle(delta("order", "半句"));
    actions.handle({ type: "diff_updated", task_id: "order" } as never);
    expect(liveOf(getState(), "order").deltas.i1.text).toBe("半句");
  });
});

describe("右侧面板占用计数", () => {
  it("两个窗格都打开面板时，关掉一个不影响左栏让位", () => {
    const panel = mountHook(() => useLayout((l) => l.panel));
    let a = () => {}, b = () => {};
    act(() => { a = layout.acquirePanel(); b = layout.acquirePanel(); });
    act(() => a());
    expect(panel.current).toBe(true);
    act(() => { a(); b(); });
    expect(panel.current).toBe(false);
  });
});
