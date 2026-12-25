// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { TaskJob } from "../src/api";

const mockApi = vi.hoisted(() => ({ taskJobOutput: vi.fn(), taskJobStop: vi.fn().mockResolvedValue(undefined), taskJobs: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => {})) }));
vi.mock("../src/api", async (orig) => ({ ...(await orig<typeof import("../src/api")>()), api: mockApi }));

import { JobsPanel, jobSummary, plainOutput } from "../src/components/JobsPanel";
import { actions, getState, mergeJobs } from "../src/store";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const job = (p: Partial<TaskJob>): TaskJob => ({
  id: "j", task_id: "t", session_id: "s", turn_id: "u", kind: "command", title: "", command: "/bin/zsh -lc 'pnpm test'",
  background: false, status: "completed", exit_code: 0, started_at: 1000, ended_at: 63_000, ...p,
});
const jobs = [
  job({ id: "r", title: "启动开发服务", status: "running", exit_code: null, ended_at: null, background: true, started_at: Date.now() }),
  job({ id: "f", status: "failed", exit_code: 3 }),
  job({ id: "c", kind: "subagent", title: "查资料", command: "请阅读" }),
];

let box: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
beforeEach(() => { box = document.createElement("div"); document.body.append(box); root = createRoot(box); });
afterEach(async () => { await act(() => root.unmount()); box.remove(); vi.useRealTimers(); vi.clearAllMocks(); });

const render = (list: TaskJob[] | undefined, foreign = false) => act(async () => root.render(<JobsPanel taskId="t" jobs={list} foreign={foreign} onClose={() => {}} />));
const btn = (text: string) => [...box.querySelectorAll("button")].find((b) => b.textContent?.includes(text) || b.getAttribute("aria-label")?.includes(text))!;
const click = (text: string) => act(async () => btn(text).click());

test("汇总、分组折叠与每行的结果、用时", async () => {
  await render(jobs);
  expect(box.querySelector(".job-sum")!.textContent).toBe("1 个执行中 · 1 个失败 · 1 个已完成");
  expect(btn("pnpm test").textContent).toContain("退出码 3");
  expect(btn("pnpm test").textContent).toContain("1:02");
  expect(btn("启动开发服务").textContent).toContain("后台");
  const done = box.querySelectorAll<HTMLButtonElement>(".job-sec")[1];
  await act(async () => done.click());
  expect(done.getAttribute("aria-expanded")).toBe("false");
  expect(box.querySelectorAll(".job-row")).toHaveLength(1);
  expect(jobSummary([jobs[2]])).toBe("全部完成");
});

test("详情实时刷新输出，结束后停止轮询", async () => {
  vi.useFakeTimers();
  mockApi.taskJobOutput.mockResolvedValue({ job: jobs[0], text: "\u001b[32mready\u001b[0m\n", truncated: false });
  await render(jobs);
  await click("启动开发服务");
  expect(box.querySelector(".job-out")!.textContent).toBe("ready\n");
  mockApi.taskJobOutput.mockResolvedValue({ job: jobs[0], text: "ready\nhit\n", truncated: true });
  await act(async () => { await vi.advanceTimersByTimeAsync(1000); });
  expect(box.querySelector(".job-out")!.textContent).toBe("ready\nhit\n");
  expect(box.textContent).toContain("仅显示末尾");
  await render([{ ...jobs[0], status: "failed", exit_code: 9, ended_at: Date.now() }]);
  expect(box.textContent).toContain("失败（退出码 9）");
  const calls = mockApi.taskJobOutput.mock.calls.length;
  await act(async () => { await vi.advanceTimersByTimeAsync(5000); });
  expect(mockApi.taskJobOutput.mock.calls.length).toBe(calls);
  await click("全部后台任务");
  expect(box.querySelector(".job-list")).toBeTruthy();
});

test("全部停止需要二次确认，单个停止只停自己", async () => {
  mockApi.taskJobOutput.mockResolvedValue({ job: jobs[0], text: "", truncated: false });
  await render(jobs);
  await click("全部停止");
  expect(mockApi.taskJobStop).not.toHaveBeenCalled();
  await click("确认停止 (1)");
  expect(mockApi.taskJobStop).toHaveBeenLastCalledWith("t", undefined);
  await click("启动开发服务");
  expect(box.querySelector(".job-out")!.textContent).toBe("暂无输出");
  await act(async () => [...box.querySelectorAll("button")].find((b) => b.textContent === "停止")!.click());
  expect(mockApi.taskJobStop).toHaveBeenLastCalledWith("t", "r");
});

test("无数据与其他设备有明确空状态", async () => {
  await render([]);
  expect(box.textContent).toContain("还没有后台任务");
  await render([], true);
  expect(box.textContent).toContain("只保存在执行设备上");
});

test("事件先于查询到达时不会退回运行中", async () => {
  const running = job({ id: "x", status: "running", exit_code: null, ended_at: null });
  expect(mergeJobs([job({ id: "x" })], [running])[0].status).toBe("completed");
  actions.handle({ type: "job_updated", task_id: "t", job: job({ id: "x" }) });
  mockApi.taskJobs.mockResolvedValue([running, job({ id: "y", started_at: 2000 })]);
  await actions.loadJobs("t");
  expect(getState().jobs.t.map((j) => [j.id, j.status])).toEqual([["y", "completed"], ["x", "completed"]]);
});

test("输出去除控制符并保留最后一次进度", () => {
  expect(plainOutput("10%\r50%\r100%\r\n\u001b[1mok\u001b[0m\r\n")).toBe("100%\nok\n");
});
