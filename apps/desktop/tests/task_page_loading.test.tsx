// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { PaneContext, type Pane } from "../src/pane";
import { TaskPage } from "../src/pages/TaskPage";

let mockState: any = {};
const storeActions = vi.hoisted(() => ({
  loadDetail: vi.fn(),
  loadJobs: vi.fn(),
  go: vi.fn(),
  replaceSlot: vi.fn(),
  closeSlot: vi.fn(),
}));

vi.mock("@tauri-apps/plugin-opener", () => ({ openPath: vi.fn() }));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: vi.fn().mockResolvedValue(() => {}) }),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("../src/api", () => ({
  api: {
    appInfo: vi.fn().mockResolvedValue({ device_id: "dev-local" }),
    taskKbPrefsGet: vi.fn().mockResolvedValue({ pinned: [], excluded: [] }),
    taskWorkspaceReleased: vi.fn().mockResolvedValue(false),
    taskGlance: vi.fn().mockResolvedValue({ files: 0 }),
    gitWorkspaceSplitCheck: vi.fn().mockResolvedValue({ should_split: false }),
    listModels: vi.fn().mockResolvedValue([]),
    sidechatList: vi.fn().mockResolvedValue([]),
  },
  onSideChatEvent: vi.fn().mockResolvedValue(() => {}),
  timeAgo: () => "刚刚",
  errText: (e: unknown) => String(e),
}));
vi.mock("../src/store", () => ({
  useStore: (sel: (s: any) => any) => sel(mockState),
  getState: () => mockState,
  activeTeamOf: () => null,
  activeSpaceOf: () => undefined,
  scopedTasksOf: (s: any) => s.tasks ?? [],
  scopedProjectsOf: (s: any) => s.projects ?? [],
  liveOf: (s: any, id: string) => s.live[id],
  actions: storeActions,
  toast: vi.fn(),
  toastError: vi.fn(),
}));
vi.mock("../src/components/DriftWidgets", () => ({
  DriftPreActionDialog: () => null,
  TaskRequirementBar: () => null,
  VERDICT_META: {},
}));
vi.mock("../src/components/ModelPicker", () => ({
  AgentPicker: () => null,
  ModelPicker: () => null,
  useAgentModel: () => ({ choice: { model: null, effort: null }, setChoice: vi.fn(), prepare: vi.fn().mockResolvedValue({}) }),
}));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

const now = Date.now();
const session = { id: "sess-1", task_id: "task-1", engine: "codex", exec_device: "dev-local", workspace_mode: "worktree", status: "running", cwd: "/tmp/wt-1", branch: "devpulse/1" };
const detail = {
  task: { id: "task-1", title: "异步加载的任务", status: "active", scratch: false, project_id: "p-1", space_id: "sp-1", origin_device: "dev-local", created_at: now, updated_at: now, archived_at: null, pinned_at: null },
  sessions: [session],
  turns: [{ id: "turn-1", session_id: "sess-1", status: "running", prompt: "修复问题", started_at: now, ended_at: null }],
  items: [],
  usage: [],
};
const stateWith = (d: unknown, detailErrors: Record<string, string> = {}) => ({
  details: d ? { "task-1": d } : {},
  detailErrors,
  tasks: [{ id: "task-1", title: "异步加载的任务" }],
  live: { "task-1": { deltas: {}, running: {}, plan: { plan: [{ step: "定位根因", status: "inProgress" }] }, progress: null, diffTick: 0 } },
  jobs: {},
  pendingApprovals: new Set(),
  projects: [{ id: "p-1", name: "demo" }],
  agents: [{ id: "codex", name: "Codex", enabled: true }],
  devices: { "dev-local": "本机" },
  discoveredAgents: [],
});
const renderWith = async (d: unknown, detailErrors: Record<string, string> = {}, pane?: Pane) => {
  mockState = stateWith(d, detailErrors);
  const el = pane ? (
    <PaneContext.Provider value={pane}>
      <TaskPage taskId="task-1" />
    </PaneContext.Provider>
  ) : (
    <TaskPage taskId="task-1" />
  );
  await act(async () => root.render(el));
};

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

test("任务详情异步到达、会话暂缺与详情被清空时 hooks 数量保持一致（React #310 回归）", async () => {
  await renderWith(null);
  expect(container.textContent).not.toContain("异步加载的任务");

  await renderWith(detail);
  expect(container.textContent).toContain("异步加载的任务");
  expect(container.textContent).toContain("定位根因");

  await renderWith({ ...detail, sessions: [] });
  expect(container.textContent).not.toContain("异步加载的任务");

  await renderWith(detail);
  expect(container.textContent).toContain("异步加载的任务");

  await renderWith(null);
  expect(container.textContent).not.toContain("异步加载的任务");
});

test("分屏加载任务失败时展示错误兜底与重试/切换/关闭按钮（B4 回归）", async () => {
  const splitPane: Pane = { slotId: "slot-2", count: 2, focused: true, primary: false, maximized: false };
  await renderWith(null, { "task-1": "sqlite: unknown enum direct" }, splitPane);

  const errBox = container.querySelector("[data-testid=task-load-error]");
  expect(errBox).not.toBeNull();
  expect(errBox?.textContent).toContain("加载任务失败");
  expect(errBox?.textContent).toContain("sqlite: unknown enum direct");
  expect(container.textContent).not.toContain("加载中");
  expect(storeActions.loadDetail).not.toHaveBeenCalled();

  const retryBtn = [...container.querySelectorAll("button")].find((b) => b.textContent === "重试加载")!;
  await act(async () => retryBtn.click());
  expect(storeActions.loadDetail).toHaveBeenCalledWith("task-1");

  const pickBtn = [...container.querySelectorAll("button")].find((b) => b.textContent === "选择其他会话")!;
  await act(async () => pickBtn.click());
  expect(storeActions.replaceSlot).toHaveBeenCalledWith("slot-2", { kind: "picker" });

  const closeBtn = [...container.querySelectorAll("button")].find((b) => b.textContent === "关闭窗格")!;
  await act(async () => closeBtn.click());
  expect(storeActions.closeSlot).toHaveBeenCalledWith("slot-2");
});

test("单屏打开边聊后进入分屏时自动收起边聊避免遮挡主任务区（B3 回归）", async () => {
  const soloPane: Pane = { slotId: null, count: 1, focused: true, primary: true, maximized: false };
  const splitPane: Pane = { slotId: "slot-1", count: 2, focused: true, primary: true, maximized: false };

  await renderWith(detail, {}, soloPane);
  const sideChatBtn = container.querySelector<HTMLButtonElement>('button[aria-label="边聊"]')!;
  await act(async () => sideChatBtn.click());
  expect(container.querySelector("[data-testid=sidechat-panel]")).not.toBeNull();

  await renderWith(detail, {}, splitPane);
  expect(container.querySelector("[data-testid=sidechat-panel]")).toBeNull();
});
