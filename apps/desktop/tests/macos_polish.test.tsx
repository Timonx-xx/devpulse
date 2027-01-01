// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { Task } from "../src/api";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
const { data } = vi.hoisted(() => ({ data: { tasks: [] as unknown[], briefs: [] as unknown[], feishu: "none" } }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openPath: vi.fn(), openUrl: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("../src/api", async (orig) => {
  const known: Record<string, () => unknown> = {
    listTasks: () => data.tasks, taskBriefs: () => data.briefs, listProjects: () => [{ id: "p1", name: "甲项目", space_id: "me" }],
    listSpaces: () => [{ id: "me", kind: "local", name: "个人空间" }], pendingApprovals: () => [], hubSpaces: () => [], agentsList: () => [],
    feishuAppLink: () => ({ state: data.feishu }), feishuMentionSources: () => [], appInfo: () => ({ device_id: "d", os: "macos" }), syncStatus: () => ({ conflicts: [], devices: {} }),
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
  Object.assign(data, { tasks: [], briefs: [], feishu: "none" });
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

describe.each(["mac", "windows"] as const)("侧栏布局（%s）", (os) => {
  const names = () => [...el.querySelectorAll(".nav-l")].map((n) => n.textContent);
  const all = ["新任务", "概览", "群聊", "代码与分支", "项目知识库", "飞书文档"];

  test("每个入口都有图标和文字，归在可收起的「工作区」下；收起后仍保留当前页", async () => {
    data.feishu = "bot_only";
    actions.go({ kind: "new" });
    await mount(os, <Sidebar />);
    expect(names()).toEqual(all);
    expect([...el.querySelectorAll(".side-top .nav")].every((b) => b.querySelector(".icon"))).toBe(true);
    const head = q(".side-group > .sec-h")!;
    expect(head.textContent).toBe("工作区");
    await click([...el.querySelectorAll(".side-group .nav")][1]);
    expect(getState().view.kind).toBe("docs");
    await click(head);
    expect(head.getAttribute("aria-expanded")).toBe("false");
    expect(names()).toEqual(["新任务", "概览", "群聊", "项目知识库"]);
    await click(head);
    expect(names()).toEqual(all);
  });

  test("个人空间没绑定飞书时不显示飞书文档，绑定后出现；不展示本机快照入口", async () => {
    actions.go({ kind: "new" });
    await mount(os, <Sidebar />);
    expect(names()).toEqual(all.filter((n) => n !== "飞书文档"));
    data.feishu = "bot_only";
    await act(async () => { await actions.refreshFeishuLinked(); });
    expect(names()).toEqual(all);
    expect(el.textContent).not.toContain("本机快照");
    expect([...el.querySelectorAll(".nav")].find((b) => b.textContent === "更多")).toBeUndefined();
    actions.go({ kind: "capsules" });
    expect(getState().view.kind).toBe("new");
  });

  test("没有任务时只留一句引导，有任务时不显示空的「进行中」", async () => {
    await mount(os, <Sidebar />);
    expect(q(".side-empty")!.textContent).toContain(os === "mac" ? "⌘N" : "Ctrl+N");
    for (const s of [".side-scroll .sec", ".side-more", ".side-filter-btn", ".side-by"]) expect(q(s), s).toBeNull();
    data.tasks = [task];
    await act(async () => { await actions.refresh(); });
    expect(q(".side-empty")).toBeNull();
    expect([...el.querySelectorAll(".side-scroll .sec-h")].map((n) => n.getAttribute("aria-label"))).toEqual(["已结束"]);
    expect(q(".side-by")).not.toBeNull();
    data.tasks = [{ ...task, archived_at: 1 }];
    await act(async () => { await actions.refresh(); });
    expect(q(".side-empty")).not.toBeNull();
    await click(q(".side-more"));
    expect(q(".row.arch")).not.toBeNull();
  });

  test("次行写明项目与执行设备", async () => {
    data.tasks = [task, { ...task, id: "t2" }];
    data.briefs = [{ task_id: "t", exec_device: "d" }, { task_id: "t2", exec_device: "other" }];
    await mount(os, <Sidebar />);
    expect([...el.querySelectorAll(".row-s")].map((n) => n.textContent).sort()).toEqual(["甲项目 · 其他设备", "甲项目 · 本机"]);
  });

  test("设置分类接管侧栏，返回后回到原页面", async () => {
    actions.go({ kind: "git" });
    const App = () => <><Sidebar /><SettingsPage /></>;
    await mount(os, <App />);
    await act(async () => actions.go({ kind: "settings" }));
    expect(q(".side .set-nav")).not.toBeNull();
    expect(q(".page .set-nav")).toBeNull();
    expect(q(".side-scroll")).not.toBeNull();
    await click(q(".side-back"));
    expect(getState().view.kind).toBe("git");
    expect(q(".page .set-nav")).not.toBeNull();
  });
});

describe.each(["mac", "windows"] as const)("任务详情布局（%s）", (os) => {
  test("进度停靠默认一行，等待审批时写明且不再显示进行中", async () => {
    await mount(os, <TaskChecklist data={plan} variant="dock" isLive waiting />);
    expect(q(".tcheck")!.className).toContain("is-collapsed");
    expect(q(".tcheck")!.className).toContain("is-waiting");
    expect(q(".tcheck-preview")!.textContent).toContain("等待审批");
    await click(q(".tcheck-head"));
    expect(q(".tcheck-state-tag")!.textContent).toBe("等待审批");
  });

  test("等待审批时不重复状态行；久无输出按分钟提示，重试、取消与诊断都在", async () => {
    const quiet = Date.now() - 905_000;
    const live = { deltas: {}, running: {}, plan: null, diffTick: 0, progress: { stage: "streaming", label: "", startedAt: quiet, lastActivityAt: quiet, steps: [] } } as never;
    const card = (waiting: boolean) => <LiveStatusCard taskId="t" agentName="Codex" startedAt={Date.now() - 905_000} live={live} waitingInput={waiting} retryPrompt="x" onRetry={() => {}} onCancel={() => {}} />;
    await mount(os, card(true));
    expect(el.textContent).toBe("");
    // 等待审批的时间不算卡住：审批一结束不应立刻提示
    await act(async () => root.render(card(false)));
    expect(q("[role=alert]")).toBeNull();
    await act(async () => root.render(<div />));
    await act(async () => root.render(card(false)));
    expect(q("[role=alert]")!.textContent).toContain("已 15 分钟无新输出");
    expect([...el.querySelectorAll("button")].map((b) => b.textContent)).toEqual(["重试", "取消", "反馈与诊断"]);
  });

  test("需求与偏离收成顶栏入口，菜单里保留全部操作", async () => {
    const slot = document.body.appendChild(document.createElement("span"));
    await mount(os, <TaskRequirementBar taskId="t" projectId="p1" slot={slot} />);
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

  test("用量与提交明细默认收起，点开看，可再收起", async () => {
    const detail = { task, usage: [], items: [], turns: [{ status: "completed" }], sessions: [{ base_commit: "x", branch: "fix/pay", workspace_mode: "worktree" }] } as unknown as TaskDetail;
    await mount(os, <SessionSummary detail={detail} glance={null} />);
    expect(q(".report-metrics")).toBeNull();
    await click(q('[aria-label="展开用量与提交明细"]'));
    expect(q(".report-metrics")).not.toBeNull();
    expect(el.textContent).toContain("fix/pay");
    await click(q('[aria-label="收起用量与提交明细"]'));
    expect(q(".report-metrics")).toBeNull();
  });
});
