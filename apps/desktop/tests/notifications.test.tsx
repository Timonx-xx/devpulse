// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, test, vi } from "vitest";
import type { DiffLineTotals, Task, TaskBrief } from "../src/api";
import {
  buildNotificationItems,
  defaultExpandedTimeGroups,
  formatNotificationTime,
  groupNotificationsByTime,
} from "../src/notifications";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const { data, diffMock } = vi.hoisted(() => ({
  data: {
    tasks: [] as Task[],
    briefs: [] as TaskBrief[],
    diffTotals: {} as Record<string, DiffLineTotals>,
  },
  diffMock: vi.fn(),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
  emit: vi.fn(),
}));

vi.mock("../src/api", async (orig) => {
  const actual = await orig<typeof import("../src/api")>();
  const known: Record<string, (...args: any[]) => unknown> = {
    listTasks: () => data.tasks,
    listProjects: () => [{ id: "p1", name: "devpulse", space_id: "me" }],
    listSpaces: () => [{ id: "me", kind: "local", name: "个人空间", hub_url: null, created_at: 1, updated_at: 1, rev: 1 }],
    pendingApprovals: () => [],
    hubSpaces: () => [],
    taskBriefs: () => data.briefs,
    taskGitMarks: () => ({}),
    taskDiffTotals: (ids?: string[]) => {
      diffMock(ids);
      return data.diffTotals;
    },
    agentsList: () => [],
    feishuMentionSources: () => [],
    appInfo: () => ({ device_id: "dev-1", os: "macos" }),
    syncStatus: () => ({ conflicts: [], devices: {} }),
    getSettings: () => null,
    taskDetail: (id: string) => ({
      task: data.tasks.find((t) => t.id === id),
      sessions: [],
      turns: [],
      items: [],
      usage: [],
    }),
  };
  return {
    ...actual,
    api: new Proxy(
      {},
      {
        get: (_, k: string) => async (...args: any[]) => known[k]?.(...args) ?? null,
      },
    ),
  };
});

import { NotificationBell, NotificationPanel } from "../src/components/NotificationCenter";
import { actions, getState } from "../src/store";

const NOW = new Date(2026, 11, 27, 18, 40, 0).getTime(); // 2026-12-27 18:40
const TODAY_RECENT = new Date(2026, 11, 27, 18, 35, 0).getTime();
const TODAY_EARLIER = new Date(2026, 11, 27, 10, 15, 0).getTime();
const YESTERDAY = new Date(2026, 11, 26, 15, 20, 0).getTime();
const THREE_DAYS_AGO = new Date(2026, 11, 24, 9, 0, 0).getTime();
const OLDER = new Date(2026, 11, 10, 11, 0, 0).getTime();

const mkTask = (id: string, title: string, status: Task["status"], at: number, extra: Partial<Task> = {}): Task => ({
  id,
  space_id: "me",
  project_id: "p1",
  title,
  title_source: "user",
  status,
  scratch: false,
  pinned: false,
  archived_at: null,
  last_activity_at: at,
  created_at: at - 60_000,
  updated_at: at,
  rev: 1,
  origin_device: "dev-1",
  ...extra,
});

const mkBrief = (
  task_id: string,
  engine: string,
  ended_at: number,
  extra: Partial<TaskBrief> = {},
): TaskBrief => ({
  task_id,
  engine,
  model: null,
  exec_device: "dev-1",
  branch: "devpulse/feat",
  turns: 1,
  turn_status: "completed",
  started_at: ended_at - 30_000,
  ended_at,
  failure_message: null,
  ...extra,
});

let root: ReturnType<typeof createRoot> | undefined;
let el: HTMLDivElement | undefined;

afterEach(async () => {
  await act(async () => root?.unmount());
  el?.remove();
  root = undefined;
  el = undefined;
  localStorage.clear();
  data.tasks = [];
  data.briefs = [];
  data.diffTotals = {};
  diffMock.mockReset();
  actions.markAllNotificationsRead();
});

describe("通知数据聚合与时间分组纯函数", () => {
  test("按今天 / 昨天 / 近 7 天 / 更早分组，默认展开首组与含未读分组", () => {
    const tasks = [
      mkTask("t1", "devpulse：补齐通知中心", "done", TODAY_RECENT),
      mkTask("t2", "devpulse：修复审批状态", "attention", YESTERDAY),
      mkTask("t3", "devpulse：优化分页性能", "done", THREE_DAYS_AGO),
      mkTask("t4", "devpulse：早期架构迁移", "stopped", OLDER),
      mkTask("t-run", "进行中任务不进通知", "active", NOW),
      mkTask("t-arch", "已归档任务不进通知", "done", TODAY_RECENT, { archived_at: TODAY_RECENT }),
    ];
    const briefs: Record<string, TaskBrief> = {
      t1: mkBrief("t1", "codex", TODAY_RECENT, { additions: 128, deletions: 45 }),
      t2: mkBrief("t2", "claude", YESTERDAY, { turn_status: "waiting_input" }),
      t3: mkBrief("t3", "antigravity", THREE_DAYS_AGO, { additions: 12, deletions: 0 }),
      t4: mkBrief("t4", "gemini", OLDER, { turn_status: "interrupted" }),
    };

    const items = buildNotificationItems({
      tasks,
      briefs,
      unreadTasks: { t1: true, t3: true },
    });

    expect(items.map((i) => i.taskId)).toEqual(["t1", "t2", "t3", "t4"]);
    expect(items[0]).toMatchObject({
      engine: "codex",
      statusLabel: "已完成",
      tone: "done",
      additions: 128,
      deletions: 45,
      unread: true,
    });
    expect(items[1]).toMatchObject({ statusLabel: "等待审批", tone: "attention", unread: false });
    expect(items[3]).toMatchObject({ statusLabel: "已停止", tone: "stopped" });

    const groups = groupNotificationsByTime(items, NOW);
    expect(groups.map((g) => [g.key, g.label, g.items.length, g.unreadCount])).toEqual([
      ["today", "今天", 1, 1],
      ["yesterday", "昨天", 1, 0],
      ["week", "近 7 天", 1, 1],
      ["earlier", "更早", 1, 0],
    ]);

    const open = defaultExpandedTimeGroups(groups);
    expect(open.has("today")).toBe(true);
    expect(open.has("yesterday")).toBe(false);
    expect(open.has("week")).toBe(true); // 含未读默认展开
    expect(open.has("earlier")).toBe(false);
  });

  test("时间戳格式化覆盖刚刚、分钟前、今日时分、昨天、天前与日期", () => {
    expect(formatNotificationTime(NOW - 10_000, NOW)).toBe("刚刚");
    expect(formatNotificationTime(TODAY_RECENT, NOW)).toBe("5 分钟前");
    expect(formatNotificationTime(TODAY_EARLIER, NOW)).toBe("10:15");
    expect(formatNotificationTime(YESTERDAY, NOW)).toBe("昨天 15:20");
    expect(formatNotificationTime(THREE_DAYS_AGO, NOW)).toBe("3 天前");
    expect(formatNotificationTime(OLDER, NOW)).toBe("12月10日");
  });
});

describe("NotificationPanel / NotificationBell Hermesh 复刻交互", () => {
  test("展示 Agent 头像、已完成、+/-行数、任务名，并支持时间分组展开/折叠与点击跳转", async () => {
    data.tasks = [
      mkTask("t-today", "devpulse：通知中心复刻 Hermesh", "done", TODAY_RECENT),
      mkTask("t-yest", "devpulse：修复历史 Diff 统计", "done", YESTERDAY),
      mkTask("t-zero", "devpulse：纯问答无代码改动", "done", TODAY_EARLIER),
    ];
    data.briefs = [
      mkBrief("t-today", "codex", TODAY_RECENT, { additions: 128, deletions: 45 }),
      mkBrief("t-yest", "claude", YESTERDAY, { additions: 24, deletions: 8 }),
      mkBrief("t-zero", "gemini", TODAY_EARLIER, { additions: 0, deletions: 0 }),
    ];

    await actions.refresh();
    // 模拟 t-today 为未读通知
    actions.handle({
      type: "notify",
      task_id: "t-today",
      title: "已完成",
      body: "devpulse：通知中心复刻 Hermesh",
      level: "success",
      engine: "codex",
      additions: 128,
      deletions: 45,
    });

    el = document.body.appendChild(document.createElement("div"));
    root = createRoot(el);
    const onClose = vi.fn();
    await act(async () => root!.render(<NotificationPanel onClose={onClose} nowOverride={NOW} />));

    // 今天分组默认展开，昨天分组（无未读）默认折叠
    const groupHeaders = [...el.querySelectorAll<HTMLButtonElement>(".notif-group-h")];
    expect(groupHeaders.map((h) => h.textContent)).toEqual(["今天2", "昨天1"]);
    expect(groupHeaders[0].getAttribute("aria-expanded")).toBe("true");
    expect(groupHeaders[1].getAttribute("aria-expanded")).toBe("false");

    // 验证今天分组首条：Agent 头像 + 已完成 + +128 -45 + 任务名
    const rows = [...el.querySelectorAll<HTMLButtonElement>(".notif-row")];
    expect(rows).toHaveLength(2);
    expect(rows[0].querySelector(".agent-mark")?.getAttribute("data-engine")).toBe("codex");
    expect(rows[0].querySelector(".notif-status")?.textContent).toBe("已完成");
    expect(rows[0].querySelector(".notif-diff .add")?.textContent).toBe("+128");
    expect(rows[0].querySelector(".notif-diff .del")?.textContent).toBe("-45");
    expect(rows[0].querySelector(".notif-task-title")?.textContent).toBe("devpulse：通知中心复刻 Hermesh");
    expect(rows[0].classList.contains("unread")).toBe(true);

    // 0/0 改动任务不展示 +/- 噪声
    expect(rows[1].querySelector(".agent-mark")?.getAttribute("data-engine")).toBe("gemini");
    expect(rows[1].querySelector(".notif-diff")).toBeNull();

    // 点击「昨天」时间分组头展开，展示昨天任务及 Agent 头像与行数
    await act(async () => groupHeaders[1].click());
    expect(groupHeaders[1].getAttribute("aria-expanded")).toBe("true");
    const expandedRows = [...el.querySelectorAll<HTMLButtonElement>(".notif-row")];
    expect(expandedRows).toHaveLength(3);
    expect(expandedRows[2].querySelector(".agent-mark")?.getAttribute("data-engine")).toBe("claude");
    expect(expandedRows[2].querySelector(".notif-diff .add")?.textContent).toBe("+24");
    expect(expandedRows[2].querySelector(".notif-diff .del")?.textContent).toBe("-8");
    expect(expandedRows[2].querySelector(".notif-task-title")?.textContent).toBe("devpulse：修复历史 Diff 统计");

    // 再次点击折叠昨天分组
    await act(async () => groupHeaders[1].click());
    expect(groupHeaders[1].getAttribute("aria-expanded")).toBe("false");
    expect(el.querySelectorAll(".notif-row")).toHaveLength(2);

    // 点击第一条通知：标记已读、跳转任务页并关闭面板
    await act(async () => rows[0].click());
    expect(getState().view).toEqual({ kind: "task", id: "t-today" });
    expect(getState().unread["t-today"]).toBeUndefined();
    expect(onClose).toHaveBeenCalledOnce();
  });

  test("打开通知中心时按需回填缺失的 +/- 行数，且铃铛未读红/蓝点与全部已读联动", async () => {
    data.tasks = [mkTask("t-hist", "devpulse：历史任务补齐行数", "done", TODAY_RECENT)];
    data.briefs = [mkBrief("t-hist", "antigravity", TODAY_RECENT)]; // 无缓存 additions/deletions
    data.diffTotals = { "t-hist": { additions: 66, deletions: 11 } };

    await actions.refresh();
    actions.handle({
      type: "notify",
      task_id: "t-hist",
      title: "已完成",
      body: "devpulse：历史任务补齐行数",
      level: "success",
      engine: "antigravity",
    });

    el = document.body.appendChild(document.createElement("div"));
    root = createRoot(el);
    await act(async () => root!.render(<NotificationBell />));

    const bell = el.querySelector<HTMLButtonElement>(".notif-bell")!;
    expect(bell.querySelector(".notif-bell-dot")).not.toBeNull();

    // 点击铃铛打开浮层并触发 taskDiffTotals 回填
    await act(async () => bell.click());
    expect(diffMock).toHaveBeenCalledWith(["t-hist"]);

    const pop = document.querySelector(".notif-pop")!;
    expect(pop.querySelector(".notif-diff .add")?.textContent).toBe("+66");
    expect(pop.querySelector(".notif-diff .del")?.textContent).toBe("-11");

    // 点击「全部已读」熄灭铃铛未读点
    const markAll = [...pop.querySelectorAll<HTMLButtonElement>(".notif-act")].find((b) => b.textContent === "全部已读")!;
    await act(async () => markAll.click());
    expect(bell.querySelector(".notif-bell-dot")).toBeNull();

    // Esc 关闭弹层
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    });
    expect(document.querySelector(".notif-pop")).toBeNull();
  });

  test("EngineEvent notify 会将 Agent 头像与 +/- 行数透传进 Toast 并缓存 diffTotals", async () => {
    await actions.refresh();
    actions.handle({
      type: "notify",
      task_id: "t-toast",
      title: "已完成",
      body: "devpulse：通知复刻 Hermesh",
      level: "success",
      engine: "claude",
      additions: 88,
      deletions: 19,
    });

    const latest = getState().toasts.at(-1);
    expect(latest).toMatchObject({
      taskId: "t-toast",
      title: "已完成",
      body: "devpulse：通知复刻 Hermesh",
      engine: "claude",
      additions: 88,
      deletions: 19,
    });
    expect(getState().diffTotals["t-toast"]).toEqual({ additions: 88, deletions: 19 });
  });
});
