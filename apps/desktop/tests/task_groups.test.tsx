// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { ProjectView, Space, Task } from "../src/api";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const { data } = vi.hoisted(() => ({ data: { briefs: [] as unknown[], tasks: [] as unknown[], projects: [] as unknown[], spaces: [] as unknown[] } }));
vi.mock("../src/api", async (orig) => {
  const known: Record<string, () => unknown> = {
    taskGlance: () => { throw new Error("unavailable"); }, listTasks: () => data.tasks, listProjects: () => data.projects, listSpaces: () => data.spaces,
    pendingApprovals: () => [], hubSpaces: () => [], taskBriefs: () => data.briefs, taskDetail: () => ({ turns: [{ id: "t" }], items: [{ turn_id: "t", kind: "agent_message", payload: { text: "正在验证构建" } }] }), agentsList: () => [], feishuMentionCount: () => 0,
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
      await click([...document.querySelectorAll("[role^=menuitem]")].find((b) => b.textContent === label));
    },
    async filter(text: string) {
      if (!container.querySelector(".side-filter")) await click(container.querySelector(".side-filter-btn"));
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
  data.briefs = [];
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

test("Agent 与本地日期分组，顺序和元数据偏好在重启后保留", async () => {
  const day = new Date(2026, 11, 24, 10).getTime();
  const tasks = [task("早", null, day), task("晚", null, day + 100), task("昨日", null, day - 86400000)];
  data.briefs = tasks.slice(0, 2).map((t) => ({ task_id: t.id, engine: "claude" }));
  let ui = await open(tasks);
  await ui.pick("按 Agent 分组");
  expect(names()).toEqual(["Claude Code", "暂无会话"]);
  expect(rows("Claude Code")).toEqual(["晚", "早"]);
  await ui.pick("最早在前");
  expect(rows("Claude Code")).toEqual(["早", "晚"]);
  await ui.pick("按日期分组");
  expect(names()).toEqual(["2026年12月23日", "2026年12月24日"]);
  await ui.click(container.querySelector(".side-by"));
  await ui.click(document.querySelector('[role="menuitemcheckbox"]'));
  expect(container.querySelector(".row-s, .row-ind time")).toBeNull();
  await ui.close();
  ui = await open(tasks);
  expect(rows("2026年12月24日")).toEqual(["早", "晚"]);
  expect(container.querySelector(".row-s")).toBeNull();
  await ui.pick("最新在前");
  expect(rows("2026年12月24日")).toEqual(["晚", "早"]);
});

test("运行、审批、失败、未读各有唯一指示灯，悬浮摘要隔离其他设备", async () => {
  const tasks = [task("运行", "solo", 4, { status: "active" }), task("审批", "solo", 3, { status: "attention" }),
    task("失败", "solo", 2, { status: "attention" }), task("完成", "solo", 1)];
  data.briefs = tasks.map((t, i) => ({ task_id: t.id, engine: "codex", source: { kind: "feishu" }, exec_device: i === 3 ? "remote" : "d",
    turn_status: ["running", "waiting_input", "failed", "completed"][i] }));
  const ui = await open(tasks);
  await ui.run(() => tasks.forEach((t) => ui.store.actions.handle({ type: "item_appended", task_id: t.id,
    item: { id: t.id, session_id: "s", turn_id: "t", seq: 1, kind: "agent_message", payload: {}, created_at: 1 } })));
  const row = (title: string) => [...container.querySelectorAll(".row")].find((el) => el.querySelector(".row-t")?.textContent === title)!;
  expect(tasks.map((t) => row(t.id).querySelector(".task-light")?.getAttribute("aria-label")))
    .toEqual(["运行中", "等待审批", "执行失败", "未读"]);
  const hover = (title: string) => ui.run(() => row(title).dispatchEvent(new KeyboardEvent("keyup", { key: "Tab", bubbles: true })));
  await hover("运行");
  const card = () => document.querySelector('[role="tooltip"]')?.textContent;
  expect(card()).toContain("devpulse · 这台 Mac");
  expect(card()).toContain("正在验证构建");
  expect(card()).not.toContain("读取失败");
  expect(document.querySelector(".thc-n")).toBeNull();
  for (const mark of [".source-mark[data-source=feishu]", ".agent-mark", ".project-dot"]) {
    expect(document.querySelector(".thc " + mark)).toBeTruthy();
  }
  // 任务行只留来源标记与「项目 · 设备」，Agent 与项目色点收进悬浮卡
  expect(row("运行").querySelector(".source-mark[data-source=feishu]")).toBeTruthy();
  expect(row("运行").querySelector(".agent-mark, .project-dot")).toBeNull();
  await hover("完成");
  expect(card()).toContain("仅在执行设备上可见");
  expect(card()).not.toContain("正在验证构建");
});

test("状态组独立折叠，重开保持，筛选临时展开", async () => {
  localStorage.setItem("dp.taskGroupBy", "status");
  const tasks = [task("跑", "solo", 1, {status:"active"}), task("停", "solo", 2, {status:"stopped"}), task("完", "solo", 3), task("档", "solo", 4, {archived_at:4})];
  const group = (label:string) => container.querySelector<HTMLButtonElement>(`.sec-h[aria-label="${label}"]`)!;
  const archived = () => [...container.querySelectorAll(".side-more")].find(el => el.textContent?.includes("显示已归档"));
  let ui = await open(tasks);
  await ui.click(archived());
  for (const name of ["已停止","已完成","已归档"]) await ui.click(group(name));
  await ui.close();
  ui = await open(tasks);
  await ui.click(archived());
  expect(group("进行中").getAttribute("aria-expanded")).toBe("true");
  for (const name of ["已停止","已完成","已归档"]) expect(group(name).getAttribute("aria-expanded")).toBe("false");
  await ui.filter("停");
  expect(group("已停止").getAttribute("aria-expanded")).toBe("true");
  await ui.filter("");
  expect(group("已停止").getAttribute("aria-expanded")).toBe("false");
});

test("待处理只接受实际确认信号，终态优先于旧审批", async () => {
  const { needsConfirmation } = await import("../src/taskGroups");
  const b = { awaiting_confirmation:true, turn_status:"waiting_input" } as import("../src/api").TaskBrief;
  const t = task("t", "solo", 1, {status:"attention"});
  expect(needsConfirmation(t, b)).toBe(true);
  expect(needsConfirmation(t, {...b, turn_status:"completed"})).toBe(true);
  expect(needsConfirmation(t, {...b, turn_status:"failed"})).toBe(false);
  expect(needsConfirmation(t, {...b, turn_status:"interrupted", awaiting_confirmation:false})).toBe(false);
  for (const status of ["stopped","done","active"] as const) expect(needsConfirmation({...t,status}, b)).toBe(false);
  expect(needsConfirmation({...t, archived_at:1}, b)).toBe(false);
});

test("飞书群聊任务列表显示飞书icon+任务名，悬浮卡显示飞书icon+群聊名+提单人+任务名", async () => {
  localStorage.setItem("dp.taskMetadata", "0");
  const tasks = [task("订单提交偶发 502", "solo", 1, { status: "active" })];
  data.briefs = [{
    task_id: tasks[0].id,
    engine: "codex",
    exec_device: "d",
    turn_status: "running",
    source: { kind: "feishu", group: "支付研发群", name: "产品小美（飞书未绑定）" },
  }];
  const ui = await open(tasks);
  const rowEl = [...container.querySelectorAll(".row")].find((el) => el.querySelector(".row-t")?.textContent === "订单提交偶发 502")!;
  expect(rowEl).toBeTruthy();
  // 即使隐藏元数据行，标题行仍显示官方飞书 Logo + 清洗后的纯任务名，且整行仅渲染一次飞书图标（与 v0.2.72 去重）
  expect(rowEl.querySelector(".row-t .source-mark[data-source=feishu] .feishu-logo")).toBeTruthy();
  expect(rowEl.querySelectorAll(".source-mark[data-source=feishu]").length).toBe(1);
  expect(rowEl.querySelector(".row-t")?.textContent).toBe("订单提交偶发 502");

  // 触发悬浮卡：必须同时展示官方飞书 Logo、群聊名称、提单人、任务名，且不在 thc-place 重复渲染
  await ui.run(() => rowEl.dispatchEvent(new KeyboardEvent("keyup", { key: "Tab", bubbles: true })));
  const cardEl = document.querySelector<HTMLElement>('[role="tooltip"]')!;
  expect(cardEl).toBeTruthy();
  expect(cardEl.querySelector(".thc-feishu .source-mark[data-source=feishu] .feishu-logo")).toBeTruthy();
  expect(cardEl.querySelectorAll(".source-mark[data-source=feishu]").length).toBe(1);
  expect(cardEl.querySelector(".thc-feishu-group")?.textContent).toBe("支付研发群");
  expect(cardEl.querySelector(".thc-feishu-reporter")?.textContent).toBe("产品小美（飞书未绑定）");
  expect(cardEl.querySelector(".thc-t")?.textContent).toBe("订单提交偶发 502");

  // capsuleSource 正确透传未绑定飞书提单人与群名
  const { capsuleSource } = await import("../src/taskSource");
  const src = capsuleSource({
    id: "c1", no: 1, from_user: "feishu-sync", from_name: "产品小美", to_user: null, to_name: null,
    title: "订单提交偶发 502", body: "", project_remote: null, task_title: null, status: "pool",
    source_kind: "feishu_mention",
    source_meta: { sender_name: "产品小美", chat_name: "支付研发群", reporter_unbound: true },
    created_at: 1, updated_at: 1, comments: 0,
  });
  expect(src).toEqual({ kind: "feishu", name: "产品小美（飞书未绑定）", group: "支付研发群" });
});
