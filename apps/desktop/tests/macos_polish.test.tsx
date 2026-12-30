// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { Task } from "../src/api";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
const { data } = vi.hoisted(() => ({ data: { tasks: [] as unknown[], briefs: [] as unknown[] } }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openPath: vi.fn(), openUrl: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("../src/api", async (orig) => {
  const known: Record<string, () => unknown> = {
    listTasks: () => data.tasks, taskBriefs: () => data.briefs, listProjects: () => [{ id: "p1", name: "甲项目", space_id: "me" }],
    listSpaces: () => [{ id: "me", kind: "local", name: "个人空间" }], pendingApprovals: () => [], hubSpaces: () => [], agentsList: () => [],
    feishuMentionSources: () => [], appInfo: () => ({ device_id: "d", os: "macos" }), syncStatus: () => ({ conflicts: [], devices: {} }),
    driftTaskSpecGet: () => ({ task_id: "t", source: "manual", requirement_id: "R-1", requirement_title: "支付幂等", acceptance_criteria: [], allowed_paths: [], baseline_hash: null }),
    driftReportsList: () => [{ id: "r1", overall_status: "drifted" }], driftPolicyGet: () => null,
    taskReport: () => ({ branch: "fix/pay", files: [{ path: "a", additions: 5, deletions: 2 }], commits: [], truncated: false }),
  };
  return { ...(await orig<typeof import("../src/api")>()), onDriftAuditEvent: async () => () => {}, api: new Proxy({}, { get: (_, k: string) => async () => known[k]?.() ?? null }) };
});

import type { TaskDetail } from "../src/api";
import { Sidebar } from "../src/components/Sidebar";
import { SessionSummary } from "../src/components/SessionSummary";
import { TaskChecklist } from "../src/components/TaskChecklist";
import { TaskRequirementBar } from "../src/components/DriftWidgets";
import { SettingsPage } from "../src/pages/SettingsPage";
import { LiveStatusCard } from "../src/pages/TaskPage";
import { actions, getState } from "../src/store";

let root: ReturnType<typeof createRoot>;
let el: HTMLDivElement;
beforeEach(() => { el = document.body.appendChild(document.createElement("div")); root = createRoot(el); });
afterEach(async () => {
  await act(async () => root.unmount());
  el.remove();
  delete document.documentElement.dataset.os;
  localStorage.clear();
  Object.assign(data, { tasks: [], briefs: [] });
});
const mount = async (os: "mac" | "windows", node: React.ReactNode) => {
  document.documentElement.dataset.os = os;
  await actions.refresh();
  await act(async () => root.render(node));
};
const q = (s: string) => el.querySelector(s) as HTMLElement | null;
const click = (n: Element | null | undefined) => act(async () => (n as HTMLElement).click());

const task = { id: "t", status: "done", project_id: "p1", space_id: "me", title: "任务", title_source: "user", scratch: false, pinned: false, archived_at: null, last_activity_at: 1, created_at: 1, updated_at: 1, rev: 1, origin_device: "d" } as unknown as Task;
const plan = { plan: [{ step: "一", status: "completed" }, { step: "二", status: "inProgress" }] };

describe("macOS 侧栏", () => {
  const names = () => [...el.querySelectorAll(".nav-l")].map((n) => n.textContent);
  const all = ["新任务", "概览", "代码与分支", "项目知识库", "飞书文档", "本机快照"];

  test("每个入口都有图标和文字，归在可收起的「工作区」下；收起后仍保留当前页，Windows 没有分组", async () => {
    actions.go({ kind: "new" });
    await mount("mac", <Sidebar />);
    expect(names()).toEqual(all);
    expect([...el.querySelectorAll(".side-top .nav")].every((b) => b.querySelector(".icon"))).toBe(true);
    const head = q(".side-group > .sec-h")!;
    expect(head.textContent).toBe("工作区");
    await click([...el.querySelectorAll(".side-group .nav")][1]);
    expect(getState().view.kind).toBe("docs");
    await click(head);
    expect(head.getAttribute("aria-expanded")).toBe("false");
    expect(names()).toEqual(["新任务", "概览", "项目知识库"]);
    await click(head);
    expect(names()).toEqual(all);
    await act(async () => root.unmount());
    root = createRoot(el);
    await mount("windows", <Sidebar />);
    expect(q(".side-group")).toBeNull();
    expect(names()).toEqual(all);
  });

  test("没有任务时只留一句引导，有任务时不显示空的「进行中」；Windows 不变", async () => {
    await mount("mac", <Sidebar />);
    expect(q(".side-empty")!.textContent).toContain("⌘N");
    for (const s of [".side-scroll .sec", ".side-more", ".side-filter-btn", ".side-by"]) expect(q(s), s).toBeNull();
    data.tasks = [task];
    await act(async () => { await actions.refresh(); });
    expect(q(".side-empty")).toBeNull();
    expect([...el.querySelectorAll(".side-scroll .sec-h")].map((n) => n.getAttribute("aria-label"))).toEqual(["已完成"]);
    expect(q(".side-by")).not.toBeNull();
    data.tasks = [{ ...task, archived_at: 1 }];
    await act(async () => { await actions.refresh(); });
    expect(q(".side-empty")).not.toBeNull();
    await click(q(".side-more"));
    expect(q(".row.arch")).not.toBeNull();
    await act(async () => root.unmount());
    root = createRoot(el);
    data.tasks = [];
    await mount("windows", <Sidebar />);
    expect(q(".side-empty")).toBeNull();
    expect(q(".sec-empty")!.textContent).toBe("暂无运行中的任务");
    expect(q(".side-more")).not.toBeNull();
  });

  test("本机执行的任务不重复设备名，其他设备执行时才写", async () => {
    data.tasks = [task, { ...task, id: "t2" }];
    data.briefs = [{ task_id: "t", exec_device: "d" }, { task_id: "t2", exec_device: "other" }];
    await mount("mac", <Sidebar />);
    expect([...el.querySelectorAll(".row-s")].map((n) => n.textContent).sort()).toEqual(["甲项目", "甲项目 · 其他设备"]);
  });

  test("设置分类接管侧栏，返回后回到原页面；Windows 导航留在页内", async () => {
    actions.go({ kind: "git" });
    const App = () => <><Sidebar /><SettingsPage /></>;
    await mount("mac", <App />);
    await act(async () => actions.go({ kind: "settings" }));
    expect(q(".side .set-nav")).not.toBeNull();
    expect(q(".page .set-nav")).toBeNull();
    expect(q(".side-scroll")).not.toBeNull();
    await click(q(".side-back"));
    expect(getState().view.kind).toBe("git");
    expect(q(".page .set-nav")).not.toBeNull();
    await act(async () => root.unmount());
    root = createRoot(el);
    await mount("windows", <App />);
    await act(async () => actions.go({ kind: "settings" }));
    expect(q(".side .set-nav")).toBeNull();
    expect(q(".page .set-nav")).not.toBeNull();
  });
});

describe("macOS 任务详情", () => {
  test("进度停靠默认一行，等待审批时写明且不再显示进行中；Windows 默认展开", async () => {
    await mount("mac", <TaskChecklist data={plan} variant="dock" isLive waiting />);
    expect(q(".tcheck")!.className).toContain("is-collapsed");
    expect(q(".tcheck")!.className).toContain("is-waiting");
    expect(q(".tcheck-preview")!.textContent).toContain("等待审批");
    await click(q(".tcheck-head"));
    expect(q(".tcheck-state-tag")!.textContent).toBe("等待审批");
    await act(async () => root.unmount());
    root = createRoot(el);
    await mount("windows", <TaskChecklist data={plan} variant="dock" isLive waiting />);
    expect(q(".tcheck")!.className).toContain("is-open");
    expect(q(".tcheck-state-tag")!.textContent).toBe("进行中");
  });

  test("等待审批时不重复状态行；久无输出按分钟提示，重试、取消与诊断都在", async () => {
    const live = { deltas: {}, running: {}, plan: null, diffTick: 0 } as never;
    const card = (waiting: boolean) => <LiveStatusCard taskId="t" agentName="Codex" startedAt={Date.now() - 905_000} live={live} waitingInput={waiting} retryPrompt="x" onRetry={() => {}} onCancel={() => {}} />;
    await mount("mac", card(true));
    expect(el.textContent).toBe("");
    await act(async () => root.render(card(false)));
    expect(q("[role=alert]")!.textContent).toContain("已 15 分钟无新输出");
    expect([...el.querySelectorAll("button")].map((b) => b.textContent)).toEqual(["重试", "取消", "反馈与诊断"]);
  });

  test("需求与偏离收成顶栏入口，菜单里保留全部操作", async () => {
    const slot = document.body.appendChild(document.createElement("span"));
    await mount("mac", <TaskRequirementBar taskId="t" projectId="p1" slot={slot} />);
    expect(q(".drift-bar")).toBeNull();
    const chip = slot.querySelector("button")!;
    expect(chip.textContent).toBe("需求偏离");
    expect(chip.className).toContain("bad");
    await click(chip);
    const menu = document.querySelector(".menu")!.textContent!;
    for (const s of ["支付幂等", "R-1", "查看报告（1）", "编辑需求…", "运行偏离检测"]) expect(menu).toContain(s);
    await act(async () => root.unmount());
    root = createRoot(el);
    slot.remove();
  });

  test("会话汇总默认一行，点开看用量，可再收起；Windows 直接展开", async () => {
    const detail = { task, usage: [], items: [], turns: [], sessions: [{ base_commit: "x", branch: "fix/pay" }] } as unknown as TaskDetail;
    await mount("mac", <SessionSummary detail={detail} tick={0} />);
    expect(q(".summary-pill")!.textContent).toBe("fix/pay1 个文件+5−2");
    await click(q(".summary-pill"));
    expect(q(".report-metrics")).not.toBeNull();
    await click(q('[aria-label="收起会话汇总"]'));
    expect(q(".summary-pill")).not.toBeNull();
    await act(async () => root.unmount());
    root = createRoot(el);
    await mount("windows", <SessionSummary detail={detail} tick={0} />);
    expect(q(".report-metrics")).not.toBeNull();
  });
});
