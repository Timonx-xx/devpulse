// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { ProjectView, Space, Task } from "../src/api";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const { data } = vi.hoisted(() => ({ data: { tasks: [] as unknown[], projects: [] as unknown[], spaces: [] as unknown[] } }));
vi.mock("../src/api", async (orig) => {
  const known: Record<string, () => unknown> = {
    listTasks: () => data.tasks, listProjects: () => data.projects, listSpaces: () => data.spaces,
    pendingApprovals: () => [], hubSpaces: () => [], taskBriefs: () => [], agentsList: () => [], feishuMentionCount: () => 0,
    appInfo: () => ({ device_id: "d", os: "macos" }),
  };
  return {
    ...(await orig<typeof import("../src/api")>()),
    api: new Proxy({}, { get: (_, k: string) => async () => known[k]?.() ?? null }),
  };
});

const space = (id: string, kind: string) => ({ id, kind, name: id }) as unknown as Space;
const proj = (id: string, name: string, space_id: string, x: Partial<ProjectView> = {}): ProjectView => ({
  id, name, space_id, remote_url: null, created_at: 1, updated_at: 1, rev: 1, local_path: null, ...x,
});
const task = (id: string, project_id: string | null, last: number, x: Partial<Task> = {}): Task => ({
  id, project_id, space_id: "me", title: id, title_source: "user", status: "done", scratch: false, pinned: false,
  archived_at: null, last_activity_at: last, created_at: last, updated_at: last, rev: 1, origin_device: "d", ...x,
});

const projects = [
  proj("mine", "mlbb_lingguang", "me", { local_path: "/code/mlbb", group_id: "team" }),
  proj("team", "沐瞳灵光", "hub", { hub_project_id: "h" }),
  proj("solo", "devpulse", "me", { local_path: "/code/devpulse", merged_ids: ["old"] }),
];

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot> | undefined;
/** 每次重新加载模块，等同于重启应用：只有 localStorage 会保留。 */
async function open(tasks: Task[]) {
  Object.assign(data, { tasks, projects, spaces: [space("me", "local"), space("hub", "team")] });
  vi.resetModules();
  const { act: a } = await import("react");
  const { createRoot: create } = await import("react-dom/client");
  const store = await import("../src/store");
  const { Sidebar } = await import("../src/components/Sidebar");
  await store.actions.refresh();
  root = create(container);
  await a(async () => root!.render(<Sidebar />));
  const click = (el: Element | null | undefined) => a(async () => (el as HTMLElement).click());
  return {
    store, click,
    run: (f: () => void) => a(async () => f()),
    close: () => a(async () => root?.unmount()),
    async pick(label: string) {
      await click(container.querySelector(".side-by"));
      await click([...document.querySelectorAll("[role=menuitem]")].find((b) => b.textContent === label));
    },
    async filter(text: string) {
      if (!container.querySelector(".side-filter")) await click(container.querySelector(".side-search"));
      const input = container.querySelector<HTMLInputElement>(".side-filter input")!;
      await a(async () => {
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, text);
        input.dispatchEvent(new Event("input", { bubbles: true }));
      });
    },
  };
}
const heads = () => [...container.querySelectorAll<HTMLButtonElement>(".sec-proj > .sec-h")];
const head = (name: string) => heads().find((h) => h.querySelector(".sec-name")?.textContent === name)!;
const names = () => heads().map((h) => h.querySelector(".sec-name")!.textContent);
const rows = (name: string) => [...head(name).parentElement!.querySelectorAll(".row-t")].map((r) => r.textContent);

beforeEach(() => {
  localStorage.clear();
  container = document.createElement("div");
  document.body.append(container);
});
afterEach(async () => {
  await act(async () => root?.unmount());
  container.remove();
});

test("归组：本地与团队合并、旧项目 ID 跟随、无项目垫底；组内运行中优先再按最近活跃", async () => {
  const { groupTasksByProject } = await import("../src/taskGroups");
  const tasks = [
    task("a", "mine", 10), task("b", "team", 30), task("run", "mine", 99, { status: "active", created_at: 5 }),
    task("pin", "mine", 1, { pinned: true }), task("ask", "old", 50, { status: "attention" }),
    task("free", null, 1000), task("lost", "deleted", 2000),
  ];
  const got = groupTasksByProject(tasks, projects, "me");
  expect(got.map((g) => [g.key, g.name, g.running, g.attention, g.tasks.map((t) => t.id)])).toEqual([
    ["team", "mlbb_lingguang", 1, 0, ["run", "pin", "b", "a"]],
    ["solo", "devpulse", 0, 1, ["ask"]],
    ["none", "未关联项目", 0, 0, ["lost", "free"]],
  ]);
  expect(got[0].badges).toEqual(["本地", "团队"]);
  // 团队空间显示团队项目名，键不变
  expect(groupTasksByProject(tasks, projects, "hub")[0]).toMatchObject({ key: "team", name: "沐瞳灵光" });
  // 运行中的心跳更新不改变次序
  const pair = (x: number, y: number) => [task("x", "solo", x, { status: "active", created_at: 1 }), task("y", "solo", y, { status: "active", created_at: 2 })];
  const ids = (l: Task[]) => groupTasksByProject(l, projects, "me")[0].tasks.map((t) => t.id);
  expect(ids(pair(10, 20))).toEqual(ids(pair(20, 10)));
});

test("默认按状态；切到按项目后与折叠状态一起在重启后保留，可切回", async () => {
  const tasks = [task("a", "mine", 10), task("run", "mine", 9, { status: "active" }), task("s", "solo", 5), task("free", null, 1)];
  let ui = await open(tasks);
  expect(heads()).toHaveLength(0);
  expect(container.textContent).toContain("进行中");

  await ui.pick("按项目分组");
  expect(names()).toEqual(["mlbb_lingguang", "devpulse", "未关联项目"]);
  expect(head("mlbb_lingguang").textContent).toBe("mlbb_lingguang本地团队12");
  expect(head("mlbb_lingguang").querySelector(".sec-run")?.getAttribute("aria-label")).toBe("1 个运行中");
  expect(head("devpulse").querySelector(".sec-run")).toBeNull();
  await ui.click(head("devpulse"));
  expect(head("devpulse").getAttribute("aria-expanded")).toBe("false");
  expect(rows("devpulse")).toEqual([]);

  await ui.close();
  ui = await open(tasks);
  expect(names()).toHaveLength(3);
  expect(rows("devpulse")).toEqual([]);
  expect(rows("mlbb_lingguang")).toEqual(["run", "a"]);
  await ui.click(head("devpulse"));
  expect(rows("devpulse")).toEqual(["s"]);
  await ui.pick("按状态分组");
  expect(heads()).toHaveLength(0);
});

test("筛选只留命中的组并临时展开折叠组，清空后恢复折叠", async () => {
  localStorage.setItem("dp.taskGroupBy", "project");
  localStorage.setItem("dp.taskGroupsCollapsed", '["solo"]');
  const ui = await open([task("修复登录", "solo", 5), task("其他", "mine", 6), task("登录归档", "mine", 7, { archived_at: 1 })]);
  await ui.filter("登录");
  expect(names()).toEqual(["devpulse"]);
  expect(rows("devpulse")).toEqual(["修复登录"]);
  await ui.filter("不存在");
  expect(container.querySelector(".side-scroll")?.textContent).toContain("没有匹配的任务");
  await ui.filter("");
  expect(rows("devpulse")).toEqual([]);
  // 归档任务仅在选择显示后并入所属项目
  expect(rows("mlbb_lingguang")).toEqual(["其他"]);
  await ui.click([...container.querySelectorAll(".side-more")].find((b) => b.textContent?.startsWith("显示已归档")));
  expect(rows("mlbb_lingguang")).toEqual(["其他", "登录归档"]);
});

test("团队空间同样按项目分组，只含该空间任务；已完成超出上限时可展开", async () => {
  localStorage.setItem("dp.taskGroupBy", "project");
  const ui = await open([
    task("个人任务", "mine", 99),
    ...Array.from({ length: 10 }, (_, i) => task(`t${i}`, "team", i, { space_id: "hub" })),
    task("待确认", "team", -1, { space_id: "hub", status: "attention" }),
  ]);
  await ui.run(() => ui.store.actions.selectSpace("hub"));
  expect(names()).toEqual(["沐瞳灵光"]);
  expect(head("沐瞳灵光").querySelectorAll(".opt-badge")).toHaveLength(2);
  expect(rows("沐瞳灵光")).toHaveLength(9);
  expect(rows("沐瞳灵光")).toContain("待确认");
  await ui.click([...container.querySelectorAll(".sec-proj .side-more")][0]);
  expect(rows("沐瞳灵光")).toHaveLength(11);
});
