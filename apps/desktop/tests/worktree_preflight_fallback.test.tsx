// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { branchProtectionNotice, isProtectedBranch, notifyProjectBindResult, workspaceModeLabel } from "../src/workspaceMode";

const { mockApi, mockToast, mockActions } = vi.hoisted(() => ({
  mockApi: {
    appInfo: vi.fn().mockResolvedValue({ device_id: "dev-local" }),
    getSettings: vi.fn().mockResolvedValue({}),
    pilotEnvCheck: vi.fn().mockResolvedValue({ os: "macos", arch: "aarch64", git: { found: true, ok: true, version: "2.48.0" } }),
    codexProbe: vi.fn().mockResolvedValue({ state: "ready", found: true, app_server_ok: true, logged_in: true }),
    agentProbe: vi.fn().mockResolvedValue({ id: "codex", ok: true, found: true, state: "ready" }),
    gitCurrentBranch: vi.fn().mockResolvedValue("feat"),
    kbPlan: vi.fn().mockResolvedValue(null),
    listModels: vi.fn().mockResolvedValue([]),
    projectDocs: vi.fn().mockResolvedValue({ has_kb_dirs: true }),
    createTask: vi.fn().mockResolvedValue({ task: { id: "t-new" }, sessions: [], turns: [], items: [], usage: [] }),
    recheckProjectWorktree: vi.fn(),
    taskKbPrefsGet: vi.fn().mockResolvedValue({ pinned: [], excluded: [] }),
    taskWorkspaceReleased: vi.fn().mockResolvedValue(false),
    taskGlance: vi.fn().mockResolvedValue({ files: 0 }),
    taskReport: vi.fn().mockResolvedValue(null),
    taskHighlightsList: vi.fn().mockResolvedValue([]),
    gitWorkspaceSplitCheck: vi.fn().mockResolvedValue({ should_split: false }),
  },
  mockToast: vi.fn(),
  mockActions: {
    refresh: vi.fn().mockResolvedValue(undefined),
    refreshProjects: vi.fn().mockResolvedValue(undefined),
    scanAgents: vi.fn().mockResolvedValue([]),
    loadDetail: vi.fn(),
    loadJobs: vi.fn(),
    go: vi.fn(),
    enterNewTeamConnect: vi.fn(),
    refreshFeishuMentions: vi.fn().mockResolvedValue(undefined),
  },
}));

let mockState: any = {};

vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openPath: vi.fn(), openUrl: vi.fn() }));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: vi.fn().mockResolvedValue(() => {}) }),
}));
vi.mock("../src/api", () => ({
  api: mockApi,
  errText: (e: unknown) => String(e),
  timeAgo: () => "刚刚",
}));
vi.mock("../src/store", () => ({
  useStore: (sel: (s: any) => any) => sel(mockState),
  getState: () => mockState,
  activeSpaceOf: (s: any) => s.spaces?.[0] ?? null,
  activeTeamOf: () => null,
  scopedProjectsOf: (s: any) => s.projects ?? [],
  scopedTasksOf: (s: any) => s.tasks ?? [],
  liveOf: (s: any, id: string) => s.live?.[id],
  actions: mockActions,
  toast: mockToast,
  toastError: vi.fn(),
}));
vi.mock("../src/onboarding", () => ({
  completeOnboarding: vi.fn().mockResolvedValue(undefined),
  needsOnboarding: vi.fn().mockResolvedValue(false),
  getSampleTasksState: vi.fn().mockReturnValue({ dismissed: true }),
  loadSampleTasksState: vi.fn().mockResolvedValue({ dismissed: true }),
  markSampleTasksSeen: vi.fn().mockResolvedValue(undefined),
  shouldShowSampleTasks: () => false,
  dismissSampleTasks: vi.fn().mockResolvedValue(undefined),
  sampleTasksForMode: () => [],
  takePilotReopen: () => false,
}));
vi.mock("../src/components/DriftWidgets", () => ({
  DriftPreActionDialog: () => null,
  TaskRequirementBar: () => null,
  TaskRequirementModal: () => null,
  VERDICT_META: {},
}));
vi.mock("../src/components/ModelPicker", () => ({
  AgentPicker: () => null,
  ModelPicker: () => null,
  invalidateModelsCache: vi.fn(),
  useAgentModel: () => ({
    choice: { model: null, effort: null },
    setChoice: vi.fn(),
    prepare: vi.fn().mockResolvedValue({ model: null, effort: null }),
    models: [],
  }),
}));

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

import { NewTaskPage } from "../src/pages/NewTaskPage";
import { TaskPage } from "../src/pages/TaskPage";

let el: HTMLDivElement;
let root: Root;

beforeEach(() => {
  el = document.createElement("div");
  document.body.append(el);
  root = createRoot(el);
  localStorage.clear();
  vi.clearAllMocks();
});

afterEach(async () => {
  await act(async () => root.unmount());
  el.remove();
});

test("分支保护判定、文案与绑定目录降级通知准确无静默", () => {
  expect(isProtectedBranch("main")).toBe(true);
  expect(isProtectedBranch("release/2.0")).toBe(true);
  expect(isProtectedBranch("feat")).toBe(false);

  const mainGuard = branchProtectionNotice("main");
  expect(mainGuard.protectedBranch).toBe(true);
  expect(mainGuard.notice).toContain("受保护分支");
  expect(mainGuard.notice).toContain("main");

  const featGuard = branchProtectionNotice("feat");
  expect(featGuard.protectedBranch).toBe(false);
  expect(featGuard.notice).toContain("分支保护提醒");
  expect(featGuard.notice).toContain("feat");

  expect(workspaceModeLabel("in_place", true)).toBe("直接改原目录（已自动降级）");
  expect(workspaceModeLabel("worktree", false)).toBe("隔离工作区");

  notifyProjectBindResult(
    {
      id: "p1",
      space_id: "sp1",
      name: "demo-app",
      remote_url: null,
      created_at: 1,
      updated_at: 1,
      rev: 1,
      local_path: "/work/demo-app",
      default_workspace_mode: "in_place",
      worktree_preflight: {
        supported: false,
        recommended_mode: "in_place",
        reason: "检测到仓库锁文件残留（.git/index.lock）",
        current_branch: "feat",
        protected_branch: false,
        branch_protection_notice: featGuard.notice,
        checked_at: 100,
      },
    },
    { action: "bind" },
  );
  expect(mockToast).toHaveBeenCalledWith(
    "已绑定目录，默认直接改原目录",
    expect.stringContaining(".git/index.lock"),
    "warn",
  );
});

test("NewTaskPage 绑定预检不通过时默认选直接改原目录、展示降级与分支保护横幅并支持重新检测恢复", async () => {
  const degradedProject = {
    id: "p-lock",
    space_id: "sp-local",
    name: "demo-app",
    remote_url: null,
    created_at: 1,
    updated_at: 1,
    rev: 1,
    local_path: "/work/demo-app",
    default_workspace_mode: "in_place" as const,
    worktree_preflight: {
      supported: false,
      recommended_mode: "in_place" as const,
      reason: "检测到仓库锁文件残留（.git/index.lock），Git 暂时无法创建隔离工作区",
      raw_error: "lock files: .git/index.lock",
      suggestions: ["清理 .git/index.lock 并点击「重新检测」"],
      checks: [
        {
          id: "lock_files",
          label: "仓库锁文件",
          ok: false,
          detail: "检测到仓库锁文件残留（.git/index.lock）",
          raw_error: "lock files: .git/index.lock",
        },
      ],
      current_branch: "feat",
      protected_branch: false,
      branch_protection_notice: "分支保护提醒：当前直接在原项目目录的「feat」分支修改，提交前请核对改动。",
      checked_at: 1000,
    },
  };

  localStorage.setItem("dp.lastAgent", "codex");
  mockState = {
    spaces: [{ id: "sp-local", kind: "local", name: "个人空间" }],
    projects: [degradedProject],
    tasks: [],
    tasksLoaded: true,
    briefs: {},
    unread: new Set(),
    pendingApprovals: new Set(),
    agents: [{ id: "codex", name: "Codex", enabled: true }],
    discoveredAgents: [{ id: "codex", name: "Codex", enabled: true, found: true }],
    agentProbes: { codex: { id: "codex", name: "Codex", ok: true, found: true, state: "ready" } },
    settings: {},
    deviceId: "dev-local",
    devices: { "dev-local": "本机" },
    details: {},
    live: {},
    jobs: {},
  };

  await act(async () => {
    root.render(<NewTaskPage initialProject="p-lock" initialPrompt="排查页面报错" />);
  });

  const banner = el.querySelector('[data-testid="nt-worktree-fallback-banner"]');
  expect(banner).not.toBeNull();
  expect(banner!.textContent).toContain("直接改原项目目录（独立工作区不可用，已自动降级）");
  expect(banner!.textContent).toContain(".git/index.lock");
  expect(banner!.textContent).toContain("feat");
  expect(banner!.textContent).toContain("分支保护提醒");
  expect(el.textContent).toContain("直接改原目录（已自动降级）");

  // 直接发送任务时，按预检默认模式以 in_place: true 创建，不再因 worktree 失败卡死
  const sendBtn = el.querySelector<HTMLButtonElement>("button.send");
  expect(sendBtn).not.toBeNull();
  await act(async () => {
    sendBtn!.click();
  });
  expect(mockApi.createTask).toHaveBeenCalledWith(
    expect.objectContaining({ project_id: "p-lock", in_place: true }),
    "排查页面报错",
    [],
    null,
    null,
    expect.anything(),
  );

  // 点击「重新检测」且独立工作区已恢复可用
  mockApi.recheckProjectWorktree.mockResolvedValueOnce({
    ...degradedProject,
    default_workspace_mode: "worktree",
    worktree_preflight: {
      supported: true,
      recommended_mode: "worktree",
      current_branch: "feat",
      protected_branch: false,
      checked_at: 2000,
    },
  });
  const recheckBtn = el.querySelector<HTMLButtonElement>('[data-testid="nt-recheck-worktree"]');
  expect(recheckBtn).not.toBeNull();
  await act(async () => {
    recheckBtn!.click();
  });
  expect(mockApi.recheckProjectWorktree).toHaveBeenCalledWith("p-lock");
  expect(mockToast).toHaveBeenCalledWith(
    "独立工作区已恢复可用",
    expect.stringContaining("独立副本"),
    "success",
  );
});

test("TaskPage 明示自动降级模式徽章、持久分支保护横幅与步骤流降级 Notice", async () => {
  const now = Date.now();
  mockState = {
    spaces: [{ id: "sp-local", kind: "local", name: "个人空间" }],
    projects: [{ id: "p1", name: "demo-app", local_path: "/work/demo-app" }],
    agents: [{ id: "codex", name: "Codex", enabled: true }],
    discoveredAgents: [],
    deviceId: "dev-local",
    devices: { "dev-local": "本机" },
    pendingApprovals: new Set(),
    jobs: {},
    live: { "t1": { deltas: {}, running: {}, plan: null, progress: null, diffTick: 0 } },
    details: {
      t1: {
        task: {
          id: "t1",
          space_id: "sp-local",
          project_id: "p1",
          title: "排查功能异常",
          status: "done",
          scratch: false,
          pinned: false,
          archived_at: null,
          origin_device: "dev-local",
          created_at: now,
          updated_at: now,
          last_activity_at: now,
          rev: 1,
          title_source: "auto",
        },
        workspace_fallback: {
          source: "runtime_fallback",
          reason: "创建隔离工作区失败（检测到仓库锁文件冲突），已自动降级为直接修改原项目目录",
          raw_error: "fatal: Unable to create '/work/demo-app/.git/index.lock': File exists.",
          branch: "main",
          protected_branch: true,
          branch_protection_notice: "分支保护提醒：当前直接在受保护分支「main」的原项目目录修改，禁止直接 push。",
          occurred_at: now,
        },
        sessions: [
          {
            id: "s1",
            task_id: "t1",
            engine: "codex",
            engine_thread_id: null,
            exec_device: "dev-local",
            workspace_mode: "in_place",
            cwd: "/work/demo-app",
            branch: "main",
            base_commit: "abc123",
            status: "idle",
            created_at: now,
            updated_at: now,
            rev: 1,
          },
        ],
        turns: [
          {
            id: "turn1",
            session_id: "s1",
            ordinal: 1,
            intent: "start",
            status: "completed",
            prompt: "排查异常",
            engine_turn_id: null,
            failure_kind: null,
            failure_message: null,
            started_at: now,
            ended_at: now,
            created_at: now,
          },
        ],
        items: [
          {
            id: "i1",
            session_id: "s1",
            turn_id: "turn1",
            seq: 1,
            kind: "notice",
            payload: {
              type: "workspace_fallback",
              reason: "创建隔离工作区失败（检测到仓库锁文件冲突）",
              raw_error: "fatal: Unable to create '/work/demo-app/.git/index.lock': File exists.",
              branch: "main",
              protected_branch: true,
              branch_protection_notice: "分支保护提醒：当前直接在受保护分支「main」的原项目目录修改，禁止直接 push。",
            },
            created_at: now,
          },
        ],
        usage: [],
      },
    },
  };

  await act(async () => {
    root.render(<TaskPage taskId="t1" />);
  });

  const pill = el.querySelector('[data-testid="task-workspace-mode-pill"]');
  expect(pill).not.toBeNull();
  expect(pill!.textContent).toBe("直接改原目录 · 已降级");

  const topBanner = el.querySelector('[data-testid="task-workspace-fallback-banner"]');
  expect(topBanner).not.toBeNull();
  expect(topBanner!.textContent).toContain("当前模式：直接改原项目目录（已自动降级）");
  expect(topBanner!.textContent).toContain("受保护分支");
  expect(topBanner!.textContent).toContain("main");
  expect(topBanner!.textContent).toContain("分支保护提醒");

  const notice = el.querySelector('[data-testid="turn-workspace-fallback-notice"]');
  expect(notice).not.toBeNull();
  expect(notice!.textContent).toContain("已自动降级为「直接改原项目目录」");
});
