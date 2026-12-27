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
    view: { kind: "task", id: "t-quota" },
    details: {
      "t-quota": {
        task: {
          id: "t-quota",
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
            task_id: "t-quota",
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
            status: "failed",
            prompt: "帮我补完登录表单校验",
            engine_turn_id: null,
            failure_kind: "quota_exhausted",
            failure_message: "Codex 额度已耗尽（触发用量或频率上限），建议切换为 Claude Code 继续",
            started_at: 1_700_000_000_000,
            ended_at: 1_700_000_005_000,
            created_at: 1_700_000_000_000,
          },
        ],
        items: [
          {
            id: "it-q",
            session_id: "s-1",
            turn_id: "turn-1",
            seq: 1,
            kind: "notice",
            payload: {
              type: "quota_exhausted",
              agent: "codex",
              agentName: "Codex",
              headline: "Codex 额度已耗尽（触发用量或频率上限）",
              detail: "Codex 当前无法继续执行，建议切换其他已启用的 Agent 继续。",
              resetHint: "Resets at 23:00",
              rawError: "HTTP 429 usage_limit_reached",
              suggestedAgents: [{ id: "claude", name: "Claude Code" }],
            },
            created_at: 1_700_000_005_000,
          },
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

test("额度耗尽提示卡展示明确中文提示与一键切换备选 Agent 按钮，点击后切换输入框并回填失败回合提示词", async () => {
  await act(async () => {
    root.render(<TaskPage taskId="t-quota" />);
  });

  const card = container.querySelector(".quota-exhausted-card");
  expect(card).toBeTruthy();
  expect(card?.textContent).toContain("Codex 额度已耗尽");
  expect(card?.textContent).toContain("Resets at 23:00");

  const switchBtn = [...card!.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("切换为 Claude Code 继续"),
  ) as HTMLButtonElement;
  expect(switchBtn).toBeTruthy();

  await act(async () => {
    switchBtn.click();
  });

  expect(mockToast).toHaveBeenCalledWith("已切换 Agent", expect.stringContaining("Claude Code"), "info");
  const textarea = container.querySelector<HTMLTextAreaElement>(".cmp textarea")!;
  expect(textarea.value).toBe("帮我补完登录表单校验");
  expect(textarea.placeholder).toContain("Claude Code");
});
