// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, test, vi } from "vitest";
import type { Task } from "../src/api";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
const { data } = vi.hoisted(() => ({ data: { tasks: [] as unknown[], briefs: [] as unknown[], mentions: [] as unknown[], conflicts: [] as unknown[], syncOn: false, syncError: null as string | null } }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("../src/api", async (orig) => {
  const known: Record<string, () => unknown> = {
    listTasks: () => data.tasks, listProjects: () => [{ id: "p1", name: "甲项目", space_id: "me" }, { id: "p9", name: "别的空间", space_id: "team" }], listSpaces: () => [{ id: "me", kind: "local", name: "个人空间" }],
    pendingApprovals: () => [], hubSpaces: () => [], taskBriefs: () => data.briefs, agentsList: () => [], feishuMentionSources: () => data.mentions,
    appInfo: () => ({ device_id: "d", os: "macos" }), syncStatus: () => ({ enabled: data.syncOn, last_error: data.syncError, conflicts: data.conflicts, devices: {} }),
    updateCheck: () => ({ has_update: true }), checkUpdate: () => ({ has_update: true }),
  };
  return { ...(await orig<typeof import("../src/api")>()), api: new Proxy({}, { get: (_, k: string) => async () => known[k]?.() ?? null }) };
});

import { Sidebar } from "../src/components/Sidebar";
import { SettingsPage } from "../src/pages/SettingsPage";
import { setAllExpertFlags } from "../src/expertMode";
import { actions, getState } from "../src/store";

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
afterEach(async () => { await act(async () => root?.unmount()); el.remove(); localStorage.clear(); setAllExpertFlags(false); Object.assign(data, { tasks: [], briefs: [], mentions: [], conflicts: [], syncOn: false, syncError: null }); });
const light = (nav: string) => {
  const btn = [...el.querySelectorAll(".nav")].find((b) => b.querySelector(".nav-l")?.textContent === nav)!;
  const l = btn.querySelector(".nav-light");
  return l && [[...l.classList].find((c) => c.startsWith("nl-")), l.getAttribute("title")];
};

test("没有待处理事项时导航不亮灯", async () => {
  await mount(<Sidebar />);
  expect(el.querySelectorAll(".nav-light, .nav-todo")).toHaveLength(0);
});

test("飞书灯表示待处理的 @我 / 指派，概览灯按 需注意 > 运行 取一盏，均带说明", async () => {
  data.mentions = [
    { project_id: "p1", project_name: "甲项目", binding_id: "b1", title: "缺陷表", count: 2 },
    { project_id: "p1", project_name: "甲项目", binding_id: "b2", title: "需求表", count: 1 },
    { project_id: "p9", project_name: "别的空间", binding_id: "b3", title: "看不到", count: 5 },
  ];
  data.tasks = [task("a", "active")];
  await mount(<Sidebar />);
  const todo = el.querySelector<HTMLButtonElement>(".nav-todo")!;
  expect(todo.textContent).toBe("3");
  expect(todo.title).toContain("3 条飞书事项 @你 或指派给你，待处理\n甲项目 · 缺陷表：2 条\n甲项目 · 需求表：1 条");
  expect(todo.title).not.toContain("看不到");
  const nav = todo.previousElementSibling as HTMLButtonElement;
  expect(nav.title).toContain("3 条飞书事项");
  // 点灯进搜索面板的飞书待处理，点导航直达待处理列表
  const opened = vi.fn();
  window.addEventListener("dp-open-search", (e) => opened((e as CustomEvent).detail), { once: true });
  await act(async () => todo.click());
  expect(opened).toHaveBeenCalledWith("feishu");
  await act(async () => nav.click());
  expect(getState().view).toMatchObject({ kind: "feishu", projectId: "p1", mentions: true });
  // 处理完即熄灭
  data.mentions = [];
  await act(async () => actions.refreshFeishuMentions());
  expect(el.querySelector(".nav-todo")).toBeNull();
  expect(light("概览")).toEqual(["nl-running", "1 个任务运行中"]);
  data.tasks = [task("a", "active"), task("b", "attention")];
  data.briefs = [{ task_id: "b", turn_status: "waiting_input", exec_device: "d" }];
  await act(async () => actions.refresh());
  expect(light("概览")).toEqual(["nl-attention", "1 个任务等待你确认"]);
});

test("设置导航常驻多设备同步，仅为同步冲突亮灯，Agent 与关于的更新不亮灯", async () => {
  data.conflicts = [{}, {}];
  await mount(<SettingsPage />);
  expect(light("多设备同步")).toEqual(["nl-attention", "2 项同步冲突需要你选择保留哪一份"]);
  expect(el.querySelectorAll(".set-nav .dot")).toHaveLength(1);
});

test("侧栏底部只在多设备同步出错或有冲突时提示，点开直达设置", async () => {
  data.syncOn = true;
  await mount(<Sidebar />);
  expect(el.querySelector(".side-sync")).toBeNull();
  await act(async () => root?.unmount());
  data.syncError = "网络不通";
  await mount(<Sidebar />);
  const row = el.querySelector<HTMLElement>(".side-sync")!;
  expect(row.textContent).toContain("多设备同步失败");
  await act(async () => row.click());
  expect(getState().view).toMatchObject({ kind: "settings", pane: "sync" });
});

test("空间菜单只有当前空间带选中态，且与对勾一致", async () => {
  await mount(<Sidebar />);
  await act(async () => el.querySelector<HTMLElement>(".space-sw")!.click());
  const on = [...document.querySelectorAll(".menu [aria-checked=true]")];
  expect(on.map((b) => b.textContent)).toEqual(["个人空间"]);
  expect([...document.querySelectorAll(".menu .tick")].map((t) => t.closest("button"))).toEqual(on);
  expect(document.activeElement).toBe(on[0]);
});
