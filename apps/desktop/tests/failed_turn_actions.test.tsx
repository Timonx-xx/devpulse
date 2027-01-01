// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

const mocks = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

import { FailedTurnActions } from "../src/components/FailedTurnActions";
import { buildNotificationItems } from "../src/notifications";
import { LiveStatusCard } from "../src/pages/TaskPage";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
let host: HTMLDivElement;
let root: Root;
beforeEach(() => {
  mocks.invoke.mockReset().mockImplementation(async (cmd: string) =>
    cmd === "task_archive" ? { task: { id: "t", title: "任务" }, note: null } : cmd.includes("model") ? [{ id: "m2", name: "模型二" }] : {});
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.useRealTimers();
});
const btn = (t: string) => [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes(t))!;
const notice = (payload: object) => ({ id: "i", kind: "notice", payload }) as never;

test("失败后可重试、换模型重试、归档；重试保留附件与只读约束", async () => {
  const items = [notice({ type: "phase", read_only: true }), notice({ type: "attachments", files: [{ path: "/a.png" }] })];
  await act(async () => root.render(
    <FailedTurnActions taskId="t" turn={{ id: "u", prompt: "查问题" } as never} items={items} agentId="codex" usage={{ model: "m1", effort: "high" } as never} primary />));
  await act(async () => [...host.querySelectorAll("button")][0].click());
  const sent = () => mocks.invoke.mock.calls.filter((c) => c[0] === "dispatch").map((c) => c[1].input);
  expect(sent()[0]).toMatchObject({ text: "查问题", attachments: ["/a.png"], read_only: true, model: "m1", effort: "high" });

  await act(async () => btn("换模型重试").click());
  await vi.waitFor(() => expect(btn("模型二")).toBeTruthy());
  await act(async () => btn("模型二").click());
  expect(sent()[1]).toMatchObject({ read_only: true, model: "m2", effort: null });

  await act(async () => btn("归档").click());
  expect(mocks.invoke).toHaveBeenCalledWith("task_archive", { id: "t" });
});

test("等待审批的时间不算卡住，命令执行中放宽提示", async () => {
  vi.useFakeTimers();
  const at = Date.now();
  const live = (running = {}) => ({ deltas: {}, running, plan: null, diffTick: 0, progress: { stage: "tool", label: "执行", startedAt: at, lastActivityAt: at, steps: [] } }) as never;
  const card = (waiting: boolean, l = live()) => <LiveStatusCard taskId="t" agentName="Codex" startedAt={at} live={l} waitingInput={waiting} retryPrompt="x" onRetry={() => {}} />;
  await act(async () => root.render(card(true)));
  await act(async () => vi.advanceTimersByTime(600_000));
  await act(async () => root.render(card(false)));
  expect(host.textContent).not.toContain("无新输出");
  await act(async () => vi.advanceTimersByTime(40_000));
  expect(host.textContent).toContain("无新输出");
  await act(async () => root.render(card(false, live({ c: { id: "c" } }))));
  expect(host.textContent).not.toContain("无新输出");
});

test("归档任务不再留下任何提醒", () => {
  const task = { id: "t", title: "任务", status: "attention", archived_at: 1, last_activity_at: 1 } as never;
  const liveRecords = [{ id: "r", kind: "task", taskId: "t", title: "任务失败", at: 2 }] as never;
  expect(buildNotificationItems({ tasks: [task], briefs: {}, liveRecords })).toEqual([]);
});
