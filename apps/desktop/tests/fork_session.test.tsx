// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { TaskPage } from "../src/pages/TaskPage";

const { mockApi, mockState, mockGo, mockToast } = vi.hoisted(() => {
  const go = vi.fn();
  const toast = vi.fn();
  const state: any = {
    tasks: [],
    briefs: {},
    settings: { mode: "auto", default_agent: "codex", model: null, effort: null },
    agents: [
      { id: "codex", name: "Codex", vendor: "OpenAI", driver: "codex_app_server", enabled: true, custom_models: [] },
      { id: "claude", name: "Claude Code", vendor: "Anthropic", driver: "claude_stream", enabled: true, custom_models: [] },
    ],
    discoveredAgents: [],
    agentVersions: {},
    agentVersionsChecking: false,
    agentUpgrading: {},
    devices: {},
    deviceId: "dev-1",
    spaces: [{ id: "sp-local", kind: "local", name: "个人空间", created_at: 1, updated_at: 1 }],
    hubSpaces: [],
    activeSpaceId: "sp-local",
    projects: [],
    view: { kind: "task", id: "t-src" },
    details: {
      "t-src": {
        task: {
          id: "t-src",
          space_id: "sp-local",
          project_id: null,
          title: "实现登录页",
          title_source: "user",
          status: "attention",
          scratch: true,
          pinned: false,
          archived_at: null,
          last_activity_at: 1_700_000_000_000,
          created_at: 1_700_000_000_000,
          updated_at: 1_700_000_000_000,
          rev: 1,
          origin_device: "dev-1",
        },
        sessions: [
          {
            id: "s-1",
            task_id: "t-src",
            engine: "codex",
            engine_thread_id: "th-1",
            exec_device: "dev-1",
            workspace_mode: "scratch_dir",
            cwd: "/tmp/scratch",
            branch: null,
            base_commit: null,
            status: "idle",
            created_at: 1_700_000_000_000,
            updated_at: 1_700_000_000_000,
            rev: 1,
          },
        ],
        turns: [
          {
            id: "turn-1",
            session_id: "s-1",
            ordinal: 1,
            intent: "start",
            status: "completed",
            prompt: "帮我补完登录表单校验",
            engine_turn_id: null,
            failure_kind: null,
            failure_message: null,
            started_at: 1_700_000_000_000,
            ended_at: 1_700_000_005_000,
            created_at: 1_700_000_000_000,
          },
        ],
        items: [
        ],
        usage: [],
      },
    },
    live: {},
    unread: {},
    pendingApprovals: new Set(),
    toasts: [],
    engineMessage: null,
    feishuMentions: [],
  };
  return {
    mockGo: go,
    mockToast: toast,
    mockState: state,
    mockApi: {
      appInfo: vi.fn().mockResolvedValue({ device_id: "dev-1", version: "0.2.0", data_dir: "/tmp", os: "windows" }),
      taskKbPrefsGet: vi.fn().mockResolvedValue({ pinned: [], excluded: [] }),
      agentModels: vi.fn().mockResolvedValue([]),
      taskFork: vi.fn().mockResolvedValue({ task: { id: "t-fork" } }),
      dispatch: vi.fn().mockResolvedValue({}),
      interrupt: vi.fn().mockResolvedValue(undefined),
    },
  };
});

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => {})) }));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: vi.fn(() => Promise.resolve(() => {})) }),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openPath: vi.fn(), openUrl: vi.fn() }));
vi.mock("../src/api", async (orig) => {
  const actual = await orig<typeof import("../src/api")>();
  return { ...actual, api: mockApi };
});
vi.mock("../src/store", () => ({
  useStore: (sel: (s: any) => any) => sel(mockState),
  getState: () => mockState,
  activeTeamOf: () => null,
  liveOf: () => ({ deltas: {}, running: {}, plan: null, diffTick: 0 }),
  actions: {
    go: mockGo,
    loadDetail: vi.fn(),
    saveSettings: vi.fn(),
  },
  toast: mockToast,
  toastError: vi.fn(),
}));

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.stubGlobal(
  "ResizeObserver",
  class {
    observe() {}
    disconnect() {}
  },
);

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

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

const detail = () => mockState.details["t-src"];
const open = async () => {
  await act(async () => root.render(<TaskPage taskId="t-src" />));
  await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="更多操作"]')!.click());
  return [...document.querySelectorAll("button")].find((b) => b.textContent?.includes("分叉会话")) as HTMLButtonElement | undefined;
};
const base = structuredClone(mockState.details["t-src"]);
beforeEach(() => { mockState.details["t-src"] = structuredClone(base); });

test("菜单分叉会话后打开新会话，并说明未提交改动不会带过来", async () => {
  const item = await open();
  expect(item!.disabled).toBe(false);
  await act(async () => item!.click());
  expect(mockApi.taskFork).toHaveBeenCalledWith("t-src");
  expect(mockGo).toHaveBeenCalledWith({ kind: "task", id: "t-fork" });
  expect(mockToast.mock.calls[0].join()).toContain("未提交的改动不会带过来");
});

test("运行中仍可分叉已结束的回合；一个都没结束时禁用", async () => {
  detail().sessions[0].status = "running";
  detail().turns.push({ ...detail().turns[0], id: "turn-2", ordinal: 2, status: "running", ended_at: null });
  const item = await open();
  expect(item!.disabled).toBe(false);
  await act(async () => item!.click());
  expect(mockToast.mock.calls[0].join()).toContain("进行中的回合未包含");

  detail().turns.shift();
  await act(async () => root.render(<div />));
  expect((await open())!.disabled).toBe(true);
});

test("在其他设备执行的任务不提供分叉", async () => {
  detail().sessions[0].exec_device = "dev-2";
  expect(await open()).toBeUndefined();
});

test("分叉会话发送消息时沿用来源会话的模型与强度", async () => {
  detail().fork = { source_task_id: "x", source_title: "原任务", source_engine: "codex", model: "gpt-x", effort: "high" };
  // 用量里记录的完整模型名可能不在目录里，不能被当成非法选择改掉
  mockApi.agentModels.mockResolvedValue([{ id: "gpt-other", name: "其他", description: "", efforts: [], default_effort: null, images: true, is_default: true }]);
  await act(async () => root.render(<TaskPage taskId="t-src" />));
  const box = container.querySelector<HTMLTextAreaElement>(".cmp textarea")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(box, "继续");
    box.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => container.querySelector<HTMLButtonElement>('.cmp [aria-label^="发送"]')!.click());
  expect(mockApi.dispatch.mock.calls[0][4]).toMatchObject({ model: "gpt-x", effort: "high" });
});
