// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { ProjectView, Space, Task } from "../src/api";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.setConfig({ testTimeout: 15000 });

const { data } = vi.hoisted(() => ({
  data: {
    briefs: [] as unknown[],
    gitMarks: {} as Record<string, unknown>,
    glances: {} as Record<string, unknown>,
    diff: {} as Record<string, unknown>,
    tasks: [] as unknown[],
    projects: [] as unknown[],
    spaces: [] as unknown[],
  },
}));
vi.mock("../src/api", async (orig) => {
  const known: Record<string, (...a: any[]) => unknown> = {
    taskGlance: (id: string) => {
      if (id in data.glances) return data.glances[id];
      throw new Error("unavailable");
    },
    taskDiffTotals: () => data.diff,
    taskGitMarks: () => data.gitMarks,
    listTasks: () => data.tasks, listProjects: () => data.projects, listSpaces: () => data.spaces,
    pendingApprovals: () => [], hubSpaces: () => [], taskBriefs: () => data.briefs, taskDetail: () => ({ turns: [{ id: "t" }], items: [{ turn_id: "t", kind: "agent_message", payload: { text: "正在验证构建" } }] }), agentsList: () => [], feishuMentionCount: () => 0,
    appInfo: () => ({ device_id: "d", os: "macos" }),
  };
  return {
    ...(await orig<typeof import("../src/api")>()),
    api: new Proxy({}, { get: (_, k: string) => async (...a: unknown[]) => known[k]?.(...a) ?? null }),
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
  proj("mine", "demo-project", "me", { local_path: "/code/demo-project", group_id: "team" }),
  proj("team", "示例项目", "hub", { hub_project_id: "h" }),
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
  data.gitMarks = {};
  data.glances = {};
  data.diff = {};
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
    ["team", "demo-project", 1, 0, ["run", "pin", "b", "a"]],
    ["solo", "devpulse", 0, 1, ["ask"]],
    ["none", "未关联项目", 0, 0, ["lost", "free"]],
  ]);
  expect(got[0].badges).toEqual(["本地", "团队"]);
  // 团队空间显示团队项目名，键不变
  expect(groupTasksByProject(tasks, projects, "hub")[0]).toMatchObject({ key: "team", name: "示例项目" });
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
  expect(names()).toEqual(["demo-project", "devpulse", "未关联项目"]);
  expect(head("demo-project").textContent).toBe("demo-project2本地团队1");
  expect(head("demo-project").querySelector(".sec-run")?.getAttribute("aria-label")).toBe("1 个运行中");
  expect(head("devpulse").querySelector(".sec-run")).toBeNull();
  await ui.click(head("devpulse"));
  expect(head("devpulse").getAttribute("aria-expanded")).toBe("false");
  expect(rows("devpulse")).toEqual([]);

  await ui.close();
  ui = await open(tasks);
  expect(names()).toHaveLength(3);
  expect(rows("devpulse")).toEqual([]);
  expect(rows("demo-project")).toEqual(["run", "a"]);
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
  expect(rows("demo-project")).toEqual(["其他"]);
  await ui.click([...container.querySelectorAll(".side-more")].find((b) => b.textContent?.startsWith("显示已归档")));
  expect(rows("demo-project")).toEqual(["其他", "登录归档"]);
});

test("团队空间同样按项目分组，只含该空间任务；已完成超出上限时可展开", async () => {
  localStorage.setItem("dp.taskGroupBy", "project");
  const ui = await open([
    task("个人任务", "mine", 99),
    ...Array.from({ length: 10 }, (_, i) => task(`t${i}`, "team", i, { space_id: "hub" })),
    task("待确认", "team", -1, { space_id: "hub", status: "attention" }),
  ]);
  await ui.run(() => ui.store.actions.selectSpace("hub"));
  expect(names()).toEqual(["示例项目"]);
  expect(head("示例项目").querySelectorAll(".opt-badge")).toHaveLength(2);
  expect(rows("示例项目")).toHaveLength(9);
  expect(rows("示例项目")).toContain("待确认");
  await ui.click([...container.querySelectorAll(".sec-proj .side-more")][0]);
  expect(rows("示例项目")).toHaveLength(11);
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
  // 任务行：Agent 图标 + 来源标记 +「项目 · 设备」；只有要人处理的状态写字，失败由红灯表示
  expect(tasks.map((t) => row(t.id).querySelector(".row-st")?.textContent)).toEqual([undefined, "待处理", undefined, undefined]);
  expect(row("运行").querySelector(".source-mark[data-source=feishu]")).toBeTruthy();
  expect(row("运行").querySelector(".row-agent .agent-mark")?.getAttribute("data-engine")).toBe("codex");
  expect(row("运行").querySelector(".project-dot")).toBeNull();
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
  for (const name of ["已结束","已归档"]) await ui.click(group(name));
  await ui.close();
  ui = await open(tasks);
  await ui.click(archived());
  expect(group("进行中").getAttribute("aria-expanded")).toBe("true");
  for (const name of ["已结束","已归档"]) expect(group(name).getAttribute("aria-expanded")).toBe("false");
  await ui.filter("停");
  expect(group("已结束").getAttribute("aria-expanded")).toBe("true");
  await ui.filter("");
  expect(group("已结束").getAttribute("aria-expanded")).toBe("false");
});

test("按状态只分进行中与已结束：等人处理的排最前，收起后标题仍提示；增删行数只给未读的已完成任务", async () => {
  const tasks = [task("跑", "solo", 9, { status: "active" }), task("批", "solo", 1, { status: "attention" }), task("停", "solo", 8, { status: "stopped" }), task("新", "solo", 7), task("旧", "solo", 6)];
  data.briefs = tasks.map((t) => ({ task_id: t.id, engine: "codex", exec_device: "d", turn_status: { active: "running", attention: "waiting_input", stopped: "interrupted", done: "completed" }[t.status] }));
  data.diff = { 新: { additions: 86, deletions: 0 }, 旧: { additions: 5, deletions: 5 } };
  const ui = await open(tasks);
  const secs = () => [...container.querySelectorAll(".sec")].map((s) => [s.querySelector(".sec-h")!.getAttribute("aria-label"), [...s.querySelectorAll(".row-t")].map((r) => r.textContent)]);
  expect(secs()).toEqual([["进行中", ["批", "跑"]], ["已结束", ["停", "新", "旧"]]]);
  await ui.run(() => ui.store.actions.handle({ type: "item_appended", task_id: "新", item: { id: "i", session_id: "s", turn_id: "t", seq: 1, kind: "agent_message", payload: {}, created_at: 1 } }));
  await ui.run(() => new Promise<void>((ok) => setTimeout(ok, 20)));
  expect([...container.querySelectorAll(".row-diff")].map((n) => n.textContent)).toEqual(["+86 −0"]);
  await ui.click(container.querySelector('.sec-h[aria-label="进行中"]'));
  expect(container.querySelector('.sec-h[aria-label="进行中"] .dot-w')?.getAttribute("aria-label")).toBe("1 个待处理");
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

test("任务列表来源统一置于副行本机后面，去除标题「来自 Muse」前缀，悬浮卡完整展示来源", async () => {
  const tasks = [
    task("修复登录超时", "solo", 4, { status: "active" }),
    task("订单提交偶发 502", "solo", 3, { status: "active" }),
    task("承接支付回调方案", "solo", 2),
    task("手动整理脚本", "solo", 1),
  ];
  data.briefs = [
    { task_id: tasks[0].id, engine: "codex", exec_device: "d", turn_status: "running", source: { kind: "private_bot", name: "Muse" } },
    { task_id: tasks[1].id, engine: "codex", exec_device: "d", turn_status: "running", source: { kind: "feishu", group: "支付研发群", name: "产品小美（飞书未绑定）" } },
    { task_id: tasks[2].id, engine: "codex", exec_device: "d", turn_status: "completed", source: { kind: "capsule", name: "爱丽丝" } },
    { task_id: tasks[3].id, engine: "codex", exec_device: "d", turn_status: "completed", source: { kind: "desktop" } },
  ];
  const ui = await open(tasks);
  const rowOf = (title: string) => [...container.querySelectorAll(".row")].find((el) => el.querySelector(".row-t")?.textContent === title)!;

  // 1. Muse 派发任务：标题不含「[来自 Muse]」前缀，也不在标题行插图标；来源放在副行「本机」后面
  const museRow = rowOf("修复登录超时");
  expect(museRow).toBeTruthy();
  expect(museRow.querySelector(".row-t")?.textContent).toBe("修复登录超时");
  expect(museRow.querySelector(".row-t")?.textContent).not.toContain("来自");
  expect(museRow.querySelector(".row-t .source-mark")).toBeNull();
  const museSub = museRow.querySelector(".row-s")!;
  expect(museSub.textContent).toBe("devpulse · 本机·Muse");
  const museKids = [...museSub.children];
  expect(museKids[0].className).toBe("row-place");
  expect(museKids[0].textContent).toBe("devpulse · 本机");
  expect(museKids[2].className).toBe("row-origin");
  expect(museKids[2].querySelector(".source-mark[data-source=private_bot] .agent-mark[data-engine=muse]")).toBeTruthy();

  // 2. 飞书任务：标题行保持纯粹（不再前置飞书图标），官方飞书 Logo 与短标签统一放到副行「本机」后面
  const feishuRow = rowOf("订单提交偶发 502");
  expect(feishuRow).toBeTruthy();
  expect(feishuRow.querySelector(".row-t .source-mark")).toBeNull();
  expect(feishuRow.querySelector(".row-t")?.textContent).toBe("订单提交偶发 502");
  expect(feishuRow.querySelector(".row-s .row-place")?.textContent).toBe("devpulse · 本机");
  expect(feishuRow.querySelector(".row-s .row-origin .source-mark[data-source=feishu] .feishu-logo")).toBeTruthy();
  expect(feishuRow.querySelector(".row-s .row-origin-name")?.textContent).toBe("飞书");
  expect(feishuRow.querySelectorAll(".source-mark[data-source=feishu]").length).toBe(1);

  // 3. 协作胶囊与桌面手动任务：胶囊在「本机」后展示，桌面手动任务不显示多余来源
  const capRow = rowOf("承接支付回调方案");
  expect(capRow.querySelector(".row-s .row-place")?.textContent).toBe("devpulse · 本机");
  expect(capRow.querySelector(".row-s .row-origin-name")?.textContent).toBe("胶囊");
  const deskRow = rowOf("手动整理脚本");
  expect(deskRow.querySelector(".row-s")?.textContent).toBe("devpulse · 本机");
  expect(deskRow.querySelector(".row-origin")).toBeNull();

  // 4. 触发悬浮卡：飞书任务仍完整展示官方飞书 Logo、群聊名称、提单人、任务名，且不在 thc-place 重复渲染
  await ui.run(() => feishuRow.dispatchEvent(new KeyboardEvent("keyup", { key: "Tab", bubbles: true })));
  const cardEl = document.querySelector<HTMLElement>('[role="tooltip"]')!;
  expect(cardEl).toBeTruthy();
  expect(cardEl.querySelector(".thc-feishu .source-mark[data-source=feishu] .feishu-logo")).toBeTruthy();
  expect(cardEl.querySelectorAll(".source-mark[data-source=feishu]").length).toBe(1);
  expect(cardEl.querySelector(".thc-feishu-group")?.textContent).toBe("支付研发群");
  expect(cardEl.querySelector(".thc-feishu-reporter")?.textContent).toBe("产品小美（飞书未绑定）");
  expect(cardEl.querySelector(".thc-t")?.textContent).toBe("订单提交偶发 502");

  // 5. 切到按项目分组时，副行精简为「本机」且来源仍在「本机」后面
  await ui.pick("按项目分组");
  const museProjRow = rowOf("修复登录超时");
  expect(museProjRow.querySelector(".row-s .row-place")?.textContent).toBe("本机");
  expect(museProjRow.querySelector(".row-s .row-origin-name")?.textContent).toBe("Muse");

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

test("任务列表图标复刻 Hermesh 语义：状态优先级、已推送/已合并图标、归档保留、跨设备云标、折叠组标记与悬浮卡交付四态", async () => {
  localStorage.setItem("dp.taskGroupBy", "project");
  const tasks = [
    task("已合并任务", "solo", 6),
    task("已推送任务", "solo", 5),
    task("本地待推任务", "solo", 4),
    task("未提交任务", "solo", 3),
    task("归档已合并", "solo", 2, { archived_at: 2 }),
    task("远程任务", "mine", 1),
    task("失败任务", "mine", 7, { status: "attention" }),
  ];
  data.briefs = [
    { task_id: "已合并任务", engine: "codex", exec_device: "d", branch: "devpulse/m1", turn_status: "completed" },
    { task_id: "已推送任务", engine: "codex", exec_device: "d", branch: "devpulse/p1", turn_status: "completed" },
    { task_id: "本地待推任务", engine: "codex", exec_device: "d", branch: "devpulse/u1", turn_status: "completed" },
    { task_id: "未提交任务", engine: "codex", exec_device: "d", branch: "devpulse/d1", turn_status: "completed" },
    { task_id: "归档已合并", engine: "codex", exec_device: "d", branch: "devpulse/am1", turn_status: "completed" },
    { task_id: "远程任务", engine: "codex", exec_device: "remote-pc", branch: "devpulse/r1", turn_status: "completed" },
    { task_id: "失败任务", engine: "codex", exec_device: "d", branch: "devpulse/f1", turn_status: "failed" },
  ];
  data.gitMarks = {
    已合并任务: { state: "merged", branch: "devpulse/m1", target_ref: "main", dirty_files: 0, commits_ahead: 0 },
    已推送任务: { state: "pushed", branch: "devpulse/p1", target_ref: "main", dirty_files: 0, commits_ahead: 0 },
    本地待推任务: { state: "unpushed", branch: "devpulse/u1", target_ref: "main", dirty_files: 0, commits_ahead: 2 },
    未提交任务: { state: "dirty", branch: "devpulse/d1", target_ref: "main", dirty_files: 3, commits_ahead: 0 },
    归档已合并: { state: "merged", branch: "devpulse/am1", target_ref: "main", dirty_files: 0, commits_ahead: 0 },
    失败任务: { state: "pushed", branch: "devpulse/f1", target_ref: "main", dirty_files: 0, commits_ahead: 0 },
  };
  data.glances = {
    已合并任务: { branch: "devpulse/m1", files: 2, additions: 10, deletions: 4, commits: 1, last_commit: { hash: "abcdef12", short: "abcdef1", parents: [], author: "dev", committed_at: 1, refs: [], subject: "feat: merged" }, dirty_files: 0, commits_ahead: 0, target_ref: "main", git_state: "merged" },
    已推送任务: { branch: "devpulse/p1", files: 1, additions: 5, deletions: 0, commits: 1, last_commit: { hash: "12345678", short: "1234567", parents: [], author: "dev", committed_at: 1, refs: [], subject: "feat: pushed" }, dirty_files: 0, commits_ahead: 0, target_ref: "main", git_state: "pushed" },
    本地待推任务: { branch: "devpulse/u1", files: 1, additions: 8, deletions: 1, commits: 2, last_commit: { hash: "23456789", short: "2345678", parents: [], author: "dev", committed_at: 1, refs: [], subject: "feat: local" }, dirty_files: 0, commits_ahead: 2, target_ref: "main", git_state: "unpushed" },
    未提交任务: { branch: "devpulse/d1", files: 3, additions: 12, deletions: 2, commits: 0, last_commit: null, dirty_files: 3, commits_ahead: 0, target_ref: "main", git_state: "dirty" },
  };

  const ui = await open(tasks);
  await ui.click([...container.querySelectorAll(".side-more")].find((b) => b.textContent?.startsWith("显示已归档")));
  const row = (title: string) => [...container.querySelectorAll(".row")].find((el) => el.querySelector(".row-t")?.textContent === title)!;

  // 1. 侧栏 Git 交付标记：仅已合并（紫）与已推送（绿）展示，未提交/本地待推不在侧栏喧宾夺主
  expect(row("已合并任务").querySelector(".gmark.merged")?.getAttribute("aria-label")).toBe("已合并");
  expect(row("已合并任务").querySelector(".gmark.merged")?.getAttribute("title")).toBe("已合并至 main");
  expect(row("已推送任务").querySelector(".gmark.pushed")?.getAttribute("aria-label")).toBe("已推送");
  expect(row("本地待推任务").querySelector(".gmark")).toBeNull();
  expect(row("未提交任务").querySelector(".gmark")).toBeNull();

  // 2. 归档任务保留 Git 交付标并带 .arch 类（淡化展示）
  expect(row("归档已合并").classList.contains("arch")).toBe(true);
  expect(row("归档已合并").querySelector(".gmark.merged")).toBeTruthy();

  // 3. 更高优先级状态灯压制 Git 交付标（执行失败红点压制已推送绿标）
  expect(row("失败任务").querySelector(".task-light")?.getAttribute("aria-label")).toBe("执行失败");
  expect(row("失败任务").querySelector(".gmark")).toBeNull();

  // 4. 跨设备执行任务在次行时间前展示云标
  expect(row("远程任务").querySelector(".row-remote")?.getAttribute("aria-label")).toBe("在其他设备执行");
  expect(row("已合并任务").querySelector(".row-remote")).toBeNull();

  // 5. 折叠项目组展示 Hermesh TreeMark（失败红点 .dot-r）
  await ui.click(head("demo-project"));
  expect(head("demo-project").querySelector(".dot.dot-r")?.getAttribute("aria-label")).toBe("1 个执行失败");

  // 6. 悬停卡片展示 Hermesh 四态 GitDeliveryBox
  const hover = (title: string) => ui.run(() => row(title).dispatchEvent(new KeyboardEvent("keyup", { key: "Tab", bubbles: true })));
  await hover("未提交任务");
  expect(document.querySelector(".thc-box.dirty .thc-st")?.textContent).toContain("3 个文件未提交");
  await hover("本地待推任务");
  expect(document.querySelector(".thc-box.unpushed .thc-st")?.textContent).toContain("2 个本地提交待推送");
  await hover("已推送任务");
  expect(document.querySelector(".thc-box.pushed .thc-st")?.textContent).toContain("已提交并推送");
  await hover("已合并任务");
  expect(document.querySelector(".thc-box.merged .thc-st")?.textContent).toContain("已合并至 main");
  expect(document.querySelector(".thc-target")?.textContent).toBe("main");
  expect(document.querySelector(".thc-note")?.textContent).toBe("可以归档这个任务");
});

test("悬浮卡：运行中同时显示进展与代码交付，可移入卡片复制分支", async () => {
  const t = task("跑着", "solo", 1, { status: "active" });
  data.briefs = [{ task_id: t.id, engine: "codex", exec_device: "d", turn_status: "running", started_at: Date.now() - 5000 }];
  data.glances = { 跑着: { branch: "devpulse/u1", files: 1, additions: 8, deletions: 0, commits: 2, last_commit: { hash: "23456789", short: "2345678", parents: [], author: "dev", committed_at: 1, refs: [], subject: "feat: local" }, dirty_files: 0, commits_ahead: 2, target_ref: "main", git_state: "unpushed" } };
  const ui = await open([t]);
  const row = container.querySelector(".row")!;
  await ui.run(() => row.dispatchEvent(new KeyboardEvent("keyup", { key: "Tab", bubbles: true })));
  const card = () => document.querySelector<HTMLElement>(".thc");
  expect(card()!.querySelector(".thc-box.run")?.textContent).toContain("当前进展");
  const git = card()!.querySelector(".thc-box.unpushed")!;
  expect(git.textContent).toContain("2 个本地提交待推送");
  expect(git.querySelector(".br-c")?.textContent).toBe("devpulse/u1");
  expect(git.querySelector(".thc-target")?.textContent).toBe("main");
  expect(git.textContent).toContain("2345678feat: local");
  expect(card()!.querySelectorAll(".thc-n")).toHaveLength(1);

  const wait = (ms: number) => ui.run(() => new Promise<void>((ok) => setTimeout(ok, ms)));
  await ui.run(() => { row.dispatchEvent(new FocusEvent("focusout", { bubbles: true })); });
  await ui.run(() => { card()!.dispatchEvent(new PointerEvent("pointerover", { bubbles: true })); });
  await wait(260);
  expect(card()).toBeTruthy();
  await ui.click(git.querySelector('[aria-label="复制分支名"]'));
  await wait(20);
  expect(git.querySelector('[aria-label="已复制"]')).toBeTruthy();
  await ui.run(() => { card()!.dispatchEvent(new PointerEvent("pointerout", { bubbles: true, relatedTarget: document.body })); });
  await wait(260);
  expect(card()).toBeNull();
});
