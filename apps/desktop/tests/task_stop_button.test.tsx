// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { TaskPage } from "../src/pages/TaskPage";
import { api, type TaskDetail } from "../src/api";

let mockState: any = {};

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
    interrupt: vi.fn().mockResolvedValue(undefined),
    dispatch: vi.fn().mockResolvedValue(undefined),
    listModels: vi.fn().mockResolvedValue([]),
  },
  errText: (e: unknown) => String(e),
}));
vi.mock("../src/store", () => ({
  useStore: (sel: (s: any) => any) => sel(mockState),
  getState: () => mockState,
  activeTeamOf: () => null,
  liveOf: (s: any, id: string) => s.live?.[id] ?? { deltas: {}, running: {}, plan: null, progress: null, diffTick: 0 },
  actions: {
    loadDetail: vi.fn(),
    loadJobs: vi.fn(),
    go: vi.fn(),
  },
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

function baseDetail(overrides: Partial<TaskDetail> = {}): TaskDetail {
  return {
    task: {
      id: "task-1",
      title: "测试会话终止",
      status: "active",
      scratch: false,
      project_id: "p-1",
      space_id: "sp-1",
      origin_device: "dev-local",
      created_at: Date.now() - 5000,
      updated_at: Date.now(),
      archived_at: null,
      pinned_at: null,
    } as any,
    sessions: [
      {
        id: "sess-1",
        task_id: "task-1",
        engine: "codex",
        exec_device: "dev-local",
        workspace_mode: "worktree",
        status: "idle",
        cwd: "/tmp/wt-1",
        branch: "devpulse/1",
      } as any,
    ],
    turns: [],
    items: [],
    usage: [],
    ...overrides,
  };
}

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

test("准备工作区阶段仅输入舱保留一个常驻终止按钮，顶栏更多菜单亦提供终止入口", async () => {
  mockState = {
    details: { "task-1": baseDetail() },
    live: {
      "task-1": {
        deltas: {},
        running: {},
        plan: null,
        progress: {
          stage: "workspace",
          label: "正在准备工作区与分支…",
          startedAt: Date.now() - 3000,
          lastActivityAt: Date.now() - 1000,
          steps: [{ stage: "workspace", label: "正在准备工作区与分支…", at: Date.now() - 3000 }],
        },
        diffTick: 0,
      },
    },
    jobs: {},
    pendingApprovals: new Set(),
    projects: [{ id: "p-1", name: "demo" }],
    agents: [{ id: "codex", name: "Codex", enabled: true }],
    devices: { "dev-local": "本机" },
    discoveredAgents: [],
  };

  await act(async () => {
    root.render(<TaskPage taskId="task-1" />);
  });

  // 同屏仅输入舱保留一个「终止」按钮，不再在顶栏与状态行重复堆砌
  expect(container.querySelector('[data-testid="task-stop-btn-main"]')).toBeNull();
  expect(container.querySelector('[data-testid="task-stop-btn-live"]')).toBeNull();
  const composerBtn = container.querySelector('[data-testid="task-stop-btn-composer"]') as HTMLButtonElement | null;
  expect(composerBtn).not.toBeNull();

  // 更多操作菜单中亦保留终止入口
  const moreBtn = container.querySelector('button[aria-label="更多操作"]') as HTMLButtonElement | null;
  expect(moreBtn).not.toBeNull();
  await act(async () => {
    moreBtn!.click();
  });
  const stopMenuItem = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find((b) =>
    b.textContent?.includes("终止当前任务"),
  );
  expect(stopMenuItem).toBeDefined();
  await act(async () => {
    stopMenuItem!.click();
  });
  expect(api.interrupt).toHaveBeenCalledWith("task-1");
});

test("运行中阶段仅输入舱可见终止按钮，空输入时也可直接终止", async () => {
  const detail = baseDetail({
    sessions: [
      {
        id: "sess-1",
        task_id: "task-1",
        engine: "codex",
        exec_device: "dev-local",
        workspace_mode: "worktree",
        status: "running",
        cwd: "/tmp/wt-1",
        branch: "devpulse/1",
      } as any,
    ],
    turns: [
      {
        id: "turn-1",
        session_id: "sess-1",
        status: "running",
        prompt: "修复问题",
        started_at: Date.now() - 6000,
        ended_at: null,
      } as any,
    ],
  });
  mockState = {
    details: { "task-1": detail },
    live: { "task-1": { deltas: {}, running: {}, plan: null, progress: null, diffTick: 0 } },
    jobs: {},
    pendingApprovals: new Set(),
    projects: [{ id: "p-1", name: "demo" }],
    agents: [{ id: "codex", name: "Codex", enabled: true }],
    devices: { "dev-local": "本机" },
    discoveredAgents: [],
  };

  await act(async () => {
    root.render(<TaskPage taskId="task-1" />);
  });

  expect(container.querySelector('[data-testid="task-stop-btn-main"]')).toBeNull();
  expect(container.querySelector('[data-testid="task-stop-btn-live"]')).toBeNull();
  const composerBtn = container.querySelector('[data-testid="task-stop-btn-composer"]') as HTMLButtonElement | null;
  expect(composerBtn).not.toBeNull();

  await act(async () => {
    composerBtn!.click();
  });
  expect(api.interrupt).toHaveBeenCalledWith("task-1");
});
