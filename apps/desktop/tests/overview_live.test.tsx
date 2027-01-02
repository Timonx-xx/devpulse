// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

const respond = vi.hoisted(() => vi.fn(async () => {}));
vi.mock("../src/api", async (orig) => {
  const real = await orig<typeof import("../src/api")>();
  return {
    ...real,
    api: new Proxy({
      respondApproval: respond,
      hub: async () => ({ activity: [] }),
      taskDetail: async () => ({ items: [{ kind: "approval_request", payload: { approvalId: "ap", params: { command: "cargo test" } } }] }),
    } as any, { get: (t, k) => t[k] ?? (async () => null) }),
    onHubEvent: async () => () => {},
  };
});

import { OverviewPage } from "../src/pages/OverviewPage";
import { Sidebar } from "../src/components/Sidebar";
import { actions, getState } from "../src/store";

(globalThis as any).IS_REACT_ACT_ENVIRONMENT = true;

const task = (id: string, space_id: string, project_id: string | null, status: string, title = id) =>
  ({ id, space_id, project_id, title, status, scratch: false, pinned: false, archived_at: null, created_at: 1, updated_at: 1, last_activity_at: 1, rev: 1 }) as any;
const brief = (task_id: string, turn_status: string) => ({ task_id, engine: "codex", exec_device: "dev", turn_status, turns: 1 }) as any;
const project = (id: string, space_id: string, name: string) => ({ id, space_id, name, created_at: 1, updated_at: 1, rev: 1 }) as any;
const teams = [["a", "我的团队"], ["b", "外包协作组"]];

let el: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
function seed(p: Record<string, unknown> = {}) {
  Object.assign(getState(), {
    tasksLoaded: true, activeSpaceId: "a", deviceId: "dev", devices: { dev: "开发机" }, live: {}, unread: {}, agents: [], view: { kind: "overview" },
    spaces: [{ id: "local", kind: "local", name: "个人空间" }, ...teams.map(([id, name]) => ({ id, kind: "team", name }))],
    hubSpaces: teams.map(([space_id, name]) => ({ space_id, team_id: space_id, name, url: "", connected: true, user: { display_name: "林工" } })),
    projects: [project("p0", "local", "个人站"), project("p1", "a", "devpulse"), project("p2", "a", "空项目"), project("p3", "b", "商城")],
    tasks: [task("个人任务", "local", "p0", "active"), task("团队任务", "a", "p1", "active"), task("外包任务", "b", "p3", "attention"), task("外包旧任务", "b", "p3", "done"),
      ...Array.from({ length: 7 }, (_, i) => task(`完成${i}`, "a", "p1", "done"))],
    briefs: { 个人任务: brief("个人任务", "running"), 团队任务: brief("团队任务", "running"), 外包任务: brief("外包任务", "waiting_input") },
    pendingApprovals: new Set(["ap"]), ...p,
  } as any);
  actions.go({ kind: "overview" }); // 通知订阅者
}
beforeEach(async () => {
  seed();
  respond.mockClear();
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});
afterEach(async () => { await act(async () => root.unmount()); el.remove(); });

const mount = () => act(async () => root.render(<OverviewPage />));
const section = (name: string) => el.querySelector(`section[aria-label="${name}"]`)!;
const group = (name: string) => el.querySelector(`:is(.ov-group, .run-board)[aria-label="${name}"]`);
const titles = (n: Element | null) => [...(n?.querySelectorAll(".lrow b, .run-card b") ?? [])].map((b) => b.textContent);
const btn = (label: string, within: Element = el) => [...within.querySelectorAll("button")].find((b) => b.textContent?.trim() === label || b.querySelector("b")?.textContent === label)!;
const click = (n: Element) => act(async () => (n as HTMLElement).click());

test("待处理与进行中汇总全部空间并标明归属，历史只看当前空间", async () => {
  await mount();
  expect(titles(section("待处理"))).toEqual(["外包任务"]);
  expect(section("待处理").querySelector(".dp-tag")!.textContent).toBe("外包协作组");
  expect(titles(group("运行中"))).toEqual(["团队任务", "个人任务"]);
  expect([...group("运行中")!.querySelectorAll(".rc-w")].map((t) => t.textContent)).toEqual(["我的团队 · 开发机", "个人空间 · 开发机"]);
  expect(titles(group("最近完成"))).toHaveLength(5);
  expect(group("最近完成")!.querySelector("h3")!.textContent).toContain("最近完成 · 7");
  await click(btn("显示全部", group("最近完成")!));
  expect(titles(group("最近完成"))).toHaveLength(7);
  expect(el.textContent).not.toContain("外包旧任务");
  expect(group("已停止")).toBeNull();
});

test("运行卡：项目与设备、用时、进展；底部细线只反映真实计划", async () => {
  const live = { deltas: {}, running: { i: { type: "commandExecution", command: "cargo test -p pay" } }, plan: { plan: [{ status: "completed" }, { status: "inProgress", step: "补单测" }, { status: "pending" }] }, progress: null, diffTick: 0 };
  seed({ live: { 团队任务: live, 个人任务: { ...live, plan: null } } });
  await mount();
  const [a, b] = [...group("运行中")!.querySelectorAll(".run-card")];
  expect(a.querySelector(".agent-mark")).not.toBeNull();
  expect(a.querySelector(".rc-h")!.textContent).toBe("devpulse");
  expect(a.querySelector(".rc-s")!.textContent).toBe("补单测1/3 步");
  expect(a.querySelectorAll(".rc-bar i")).toHaveLength(3);
  expect(a.querySelector("[role=progressbar]")!.getAttribute("aria-valuenow")).toBe("1");
  expect(b.querySelector(".rc-s")!.textContent).toBe("运行 cargo test -p pay");
  expect(b.querySelector("[role=progressbar]")).toBeNull();
  expect(b.querySelector(".rc-bar .done, .rc-bar .now")).toBeNull();
});

test("其他空间的审批直接答复，不切换空间；打开任务时才切换", async () => {
  await mount();
  await click(btn("允许一次", section("待处理")));
  expect(respond).toHaveBeenCalledWith("ap", "accept");
  expect(getState().activeSpaceId).toBe("a");
  await click(section("待处理").querySelector(".lrow-hit")!);
  expect(getState()).toMatchObject({ activeSpaceId: "b", view: { kind: "task", id: "外包任务" } });
});

test("全局 pendingApprovals 为空但任务详情带有 pending_approvals 快照时，待处理行仍直接露出审批入口", async () => {
  seed({
    pendingApprovals: new Set(),
    details: {
      外包任务: {
        task: task("外包任务", "b", "p3", "attention"),
        sessions: [],
        turns: [],
        items: [],
        usage: [],
        pending_approvals: [
          {
            approval_id: "ap-snap-ov",
            turn_id: "t1",
            method: "item/commandExecution/requestApproval",
            command: "git status",
            params: { command: "git status" },
          },
        ],
      },
    },
  });
  await mount();
  expect(section("待处理").textContent).toContain("git status");
  await click(btn("允许一次", section("待处理")));
  expect(respond).toHaveBeenCalledWith("ap-snap-ov", "accept");
});

test("筛选只作用于任务列表，待处理始终可见；空项目给出说明", async () => {
  await mount();
  await click(btn("devpulse", section("任务链路")));
  expect(titles(group("运行中"))).toEqual(["团队任务"]);
  expect(titles(section("待处理"))).toEqual(["外包任务"]);
  await click(btn("空项目", section("任务链路")));
  expect(group("运行中")!.textContent).toContain("「空项目」还没有任务");
  await click(el.querySelector(".run-filter")!);
  expect(titles(group("运行中"))).toHaveLength(2);
});

test("点其他空间的项目：切换空间并筛选；再从别处切换空间则清除筛选", async () => {
  await mount();
  await click(btn("商城", section("任务链路")));
  expect(getState().activeSpaceId).toBe("b");
  expect(btn("商城", section("任务链路")).getAttribute("aria-pressed")).toBe("true");
  expect(titles(group("最近完成"))).toEqual(["外包旧任务"]);
  expect(titles(group("运行中"))).toEqual([]);
  await click(btn("我的团队", section("任务链路")));
  await click(btn("外包协作组", section("任务链路")));
  expect(btn("商城", section("任务链路")).getAttribute("aria-pressed")).toBe("false");
});

test("点设备只看这台的任务；卡片每页三个，可翻页并切换紧凑列表", async () => {
  localStorage.removeItem("dp.runList");
  const many = Array.from({ length: 5 }, (_, i) => task(`跑${i}`, "a", "p1", "active"));
  seed({ devices: { dev: "开发机", far: "书房主机" }, tasks: many, briefs: Object.fromEntries(many.map((t, i) => [t.id, { ...brief(t.id, "running"), exec_device: i === 4 ? "far" : "dev" }])) });
  await mount();
  expect(titles(group("运行中"))).toEqual(["跑0", "跑1", "跑2"]);
  await click(group("运行中")!.querySelector('[aria-label="下一页"]')!);
  expect(titles(group("运行中"))).toEqual(["跑3", "跑4"]);
  await click(btn("紧凑列表", group("运行中")!));
  expect(titles(group("运行中"))).toHaveLength(5);
  await click(btn("书房主机", section("任务链路")));
  expect(titles(group("运行中"))).toEqual(["跑4"]);
  await click(btn("查看全部设备", section("任务链路")));
  expect(titles(group("运行中"))).toHaveLength(5);
  localStorage.removeItem("dp.runList");
});

test("空状态：加载中不提前说没有任务；没有项目与没有任务分别引导", async () => {
  seed({ tasks: [], tasksLoaded: false });
  await mount();
  expect(group("运行中")!.textContent).not.toContain("还没有任务");
  await act(async () => seed({ tasks: [] }));
  expect(group("运行中")!.textContent).toContain("还没有任务。选一个项目，把要做的事交给 Agent。");
  await act(async () => seed({ tasks: [], projects: [] }));
  expect(group("运行中")!.textContent).toContain("添加一个本地仓库后，就能在这里派活。");
  expect(section("待处理")).toBeNull();
});

test("侧栏切换器提示其他空间的任务：待确认优先，菜单写明各空间数量", async () => {
  await act(async () => root.render(<Sidebar />));
  const sw = el.querySelector(".space-sw")!;
  expect(sw.querySelector(":scope > .dot-w")!.getAttribute("aria-label")).toBe("其他空间：1 个任务等待你确认，1 个任务运行中");
  await click(sw);
  expect([...document.querySelectorAll(".space-menu-item")].map((n) => n.textContent)).toEqual(["个人空间1 运行中", "我的团队1 运行中", "外包协作组1 待确认"]);
  await act(async () => seed({ activeSpaceId: "b" }));
  expect(sw.querySelector(":scope > .dot-u")!.getAttribute("aria-label")).toBe("其他空间：2 个任务运行中");
  await act(async () => seed({ tasks: [] }));
  expect(sw.querySelector(":scope > .dot")).toBeNull();
});
