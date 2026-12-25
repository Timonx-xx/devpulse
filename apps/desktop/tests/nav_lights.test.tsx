// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, test, vi } from "vitest";
import type { Task } from "../src/api";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
const { data } = vi.hoisted(() => ({ data: { tasks: [] as unknown[], briefs: [] as unknown[], mentions: 0, conflicts: [] as unknown[] } }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("../src/api", async (orig) => {
  const known: Record<string, () => unknown> = {
    listTasks: () => data.tasks, listProjects: () => [], listSpaces: () => [{ id: "me", kind: "local", name: "个人空间" }],
    pendingApprovals: () => [], hubSpaces: () => [], taskBriefs: () => data.briefs, agentsList: () => [], feishuMentionCount: () => data.mentions,
    appInfo: () => ({ device_id: "d", os: "macos" }), syncStatus: () => ({ conflicts: data.conflicts, devices: {} }),
    updateCheck: () => ({ has_update: true }), checkUpdate: () => ({ has_update: true }),
  };
  return { ...(await orig<typeof import("../src/api")>()), api: new Proxy({}, { get: (_, k: string) => async () => known[k]?.() ?? null }) };
});

import { Sidebar } from "../src/components/Sidebar";
import { SettingsPage } from "../src/pages/SettingsPage";
import { actions } from "../src/store";

const task = (id: string, status: Task["status"]) => ({
  id, status, project_id: null, space_id: "me", title: id, title_source: "user", scratch: false, pinned: false,
  archived_at: null, last_activity_at: 1, created_at: 1, updated_at: 1, rev: 1, origin_device: "d",
});
let root: ReturnType<typeof createRoot> | undefined;
let el: HTMLDivElement;
async function mount(node: React.ReactNode) {
  await actions.refresh();
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
  await act(async () => root!.render(node));
}
afterEach(async () => { await act(async () => root?.unmount()); el.remove(); Object.assign(data, { tasks: [], briefs: [], mentions: 0, conflicts: [] }); });
const light = (nav: string) => {
  const btn = [...el.querySelectorAll(".nav")].find((b) => b.querySelector(".nav-l")?.textContent === nav)!;
  const l = btn.querySelector(".nav-light");
  return l && [[...l.classList].find((c) => c.startsWith("nl-")), l.getAttribute("title")];
};

test("没有待处理事项时导航不亮灯", async () => {
  await mount(<Sidebar />);
  expect(el.querySelectorAll(".nav-light")).toHaveLength(0);
});

test("飞书灯表示待处理的 @我 / 指派，概览灯按 需注意 > 运行 取一盏，均带说明", async () => {
  data.mentions = 3;
  data.tasks = [task("a", "active")];
  await mount(<Sidebar />);
  expect(light("飞书文档")).toEqual(["nl-attention", "3 条飞书事项 @你 或指派给你，尚未处理"]);
  expect(light("概览")).toEqual(["nl-running", "1 个任务运行中"]);
  data.tasks = [task("a", "active"), task("b", "attention")];
  data.briefs = [{ task_id: "b", turn_status: "waiting_input", exec_device: "d" }];
  await act(async () => actions.refresh());
  expect(light("概览")).toEqual(["nl-attention", "1 个任务等待你确认"]);
});

test("设置导航只为同步冲突亮灯，Agent 与关于的更新不亮灯", async () => {
  data.conflicts = [{}, {}];
  await mount(<SettingsPage />);
  expect(light("多设备同步")).toEqual(["nl-attention", "2 项同步冲突需要你选择保留哪一份"]);
  expect(el.querySelectorAll(".set-nav .dot")).toHaveLength(1);
});

test("空间菜单只有当前空间带选中态，且与对勾一致", async () => {
  await mount(<Sidebar />);
  await act(async () => el.querySelector<HTMLElement>(".space-sw")!.click());
  const on = [...document.querySelectorAll(".menu [aria-checked=true]")];
  expect(on.map((b) => b.textContent)).toEqual(["个人空间"]);
  expect([...document.querySelectorAll(".menu .tick")].map((t) => t.closest("button"))).toEqual(on);
  expect(document.activeElement).toBe(on[0]);
});
