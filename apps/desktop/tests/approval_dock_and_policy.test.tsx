// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { api, type TaskDetail, type TaskSecurityPolicy } from "../src/api";
import { resolveEffectiveTaskPolicy, resolvePendingApprovals } from "../src/approvalDock";
import { TaskPage } from "../src/pages/TaskPage";

let mockState: any = {};

vi.mock("@tauri-apps/plugin-opener", () => ({ openPath: vi.fn(), openUrl: vi.fn() }));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: vi.fn().mockResolvedValue(() => {}) }),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("../src/api", () => ({
  api: {
    appInfo: vi.fn().mockResolvedValue({ device_id: "dev-local" }),
    taskKbPrefsGet: vi.fn().mockResolvedValue({ pinned: [], excluded: [] }),
    taskHighlightsList: vi.fn().mockResolvedValue([]),
    taskWorkspaceReleased: vi.fn().mockResolvedValue(false),
    taskPlaces: vi.fn().mockResolvedValue({ project: "/tmp/miaomo", worktree: "/tmp/wt", session: null }),
    taskGlance: vi.fn().mockResolvedValue(null),
    relayView: vi.fn().mockResolvedValue(null),
    gitWorkspaceSplitCheck: vi.fn().mockResolvedValue({ should_split: false }),
    respondApproval: vi.fn().mockResolvedValue(undefined),
    taskSecurityPolicySet: vi.fn(async (_id: string, p: TaskSecurityPolicy | null) => p),
    dispatch: vi.fn().mockResolvedValue({ id: "turn-2" }),
    agentsReadinessCheck: vi.fn().mockResolvedValue({
      selected_agent: "codex",
      selected_ready: true,
      ready_agents: [],
      installed_unready: [],
      summary: "ok",
    }),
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
    setTaskSecurityPolicy: vi.fn((taskId: string, policy: TaskSecurityPolicy | null) => {
      if (mockState.details?.[taskId]) {
        mockState.details[taskId] = { ...mockState.details[taskId], security_policy: policy };
      }
    }),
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
  useAgentModel: () => ({ choice: { model: null, effort: null }, setChoice: vi.fn(), prepare: vi.fn().mockResolvedValue({ model: null, effort: null }) }),
}));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

class ResizeObserverStub {
  observe() {}
  unobserve() {}
  disconnect() {}
}
vi.stubGlobal("ResizeObserver", ResizeObserverStub);

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

function makeDetail(overrides: Partial<TaskDetail> = {}): TaskDetail {
  const now = Date.now();
  return {
    source: { kind: "desktop" },
    fork: null,
    workspace_fallback: null,
    security_policy: null,
    task: {
      id: "task-ap-1",
      space_id: "sp-local",
      project_id: "p1",
      title: "审批吸底与安全策略验证",
      title_source: "user",
      status: "attention",
      scratch: false,
      pinned: false,
      archived_at: null,
      last_activity_at: now,
      created_at: now - 60_000,
      updated_at: now,
      rev: 1,
      origin_device: "dev-local",
    },
    sessions: [
      {
        id: "sess-1",
        task_id: "task-ap-1",
        engine: "codex",
        engine_thread_id: "th-1",
        exec_device: "dev-local",
        workspace_mode: "worktree",
        cwd: "/tmp/wt",
        branch: "devpulse/test",
        base_commit: "abcdef0",
        status: "waiting_input",
        created_at: now - 60_000,
        updated_at: now,
        rev: 1,
      },
    ],
    turns: [
      {
        id: "turn-1",
        session_id: "sess-1",
        ordinal: 1,
        intent: "start",
        status: "waiting_input",
        prompt: "帮我检查并运行测试",
        engine_turn_id: "et-1",
        failure_kind: null,
        failure_message: null,
        started_at: now - 30_000,
        ended_at: null,
        created_at: now - 30_000,
      },
    ],
    items: [
      {
        id: "i-1",
        session_id: "sess-1",
        turn_id: "turn-1",
        seq: 1,
        kind: "user_message",
        payload: { content: [{ type: "text", text: "帮我检查并运行测试" }] },
        created_at: now - 30_000,
      },
      {
        id: "i-2",
        session_id: "sess-1",
        turn_id: "turn-1",
        seq: 2,
        kind: "approval_request",
        payload: {
          approvalId: "ap-old",
          method: "item/commandExecution/requestApproval",
          params: { command: "git status", reason: "查看工作区" },
        },
        created_at: now - 25_000,
      },
      {
        id: "i-3",
        session_id: "sess-1",
        turn_id: "turn-1",
        seq: 3,
        kind: "notice",
        payload: { type: "approvalResolved", approvalId: "ap-old", decision: "accept" },
        created_at: now - 24_000,
      },
      {
        id: "i-4",
        session_id: "sess-1",
        turn_id: "turn-1",
        seq: 4,
        kind: "approval_request",
        payload: {
          approvalId: "ap-mid",
          method: "item/commandExecution/requestApproval",
          params: { command: "cargo test --workspace", reason: "运行全量测试" },
        },
        created_at: now - 20_000,
      },
      {
        id: "i-5",
        session_id: "sess-1",
        turn_id: "turn-1",
        seq: 5,
        kind: "agent_message",
        payload: { text: "审批请求之后又产生了后续回复内容，用于验证审批卡不会埋在对话中间。" },
        created_at: now - 10_000,
      },
    ],
    usage: [],
    ...overrides,
  };
}

function seedState(detail: TaskDetail, pending: string[], mode: "supervised" | "auto" | "full_access" = "auto") {
  mockState = {
    deviceId: "dev-local",
    devices: { "dev-local": "本机 Mac" },
    projects: [{ id: "p1", name: "miaomo", local_path: "/tmp/miaomo" }],
    agents: [{ id: "codex", name: "Codex", enabled: true }],
    discoveredAgents: [],
    agentProbes: {},
    settings: { mode },
    details: { [detail.task.id]: detail },
    detailErrors: {},
    live: {},
    jobs: { [detail.task.id]: [] },
    pendingApprovals: new Set(pending),
  };
}

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  vi.clearAllMocks();
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
});

describe("审批卡置底吸底与单对话安全策略", () => {
  test("活跃审批不再卡在对话流中间，而是吸底渲染在 .cmp-dock 的 approval-dock 中，历史已审批仍保留在对话流", async () => {
    seedState(makeDetail(), ["ap-mid"]);

    await act(async () => {
      root.render(<TaskPage taskId="task-ap-1" />);
    });

    const thread = container.querySelector(".thread")!;
    const dock = container.querySelector(".cmp-dock [data-testid='approval-dock']")!;
    expect(dock).not.toBeNull();
    // 活跃审批只在底部吸底区，不在对话流中间重复出现
    expect(dock.textContent).toContain("cargo test --workspace");
    expect(dock.textContent).toContain("需人工确认");
    expect(thread.querySelector("[data-approval-id='ap-mid']")).toBeNull();
    // 历史已审批记录（ap-old）继续留在对话流作为留痕
    const resolvedCard = thread.querySelector("[data-approval-id='ap-old']");
    expect(resolvedCard).not.toBeNull();
    expect(resolvedCard?.textContent).toContain("已允许一次");

    const allowBtn = Array.from(dock.querySelectorAll("button")).find((b) => b.textContent === "允许一次")!;
    await act(async () => {
      allowBtn.click();
    });
    expect(api.respondApproval).toHaveBeenCalledWith("ap-mid", "accept");
  });

  test("审批卡提供「本会话全部允许」选项，点击后将本对话安全策略切为 full_access 并放行当前审批", async () => {
    seedState(makeDetail(), ["ap-mid"]);

    await act(async () => {
      root.render(<TaskPage taskId="task-ap-1" />);
    });

    const dock = container.querySelector("[data-testid='approval-dock']")!;
    const allowAllBtn = Array.from(dock.querySelectorAll("button")).find((b) => b.textContent === "本会话全部允许")!;
    expect(allowAllBtn).not.toBeNull();

    await act(async () => {
      allowAllBtn.click();
    });

    expect(api.taskSecurityPolicySet).toHaveBeenCalledWith("task-ap-1", "full_access");
    expect(api.respondApproval).toHaveBeenCalledWith("ap-mid", "acceptForSession");
    expect(mockState.details["task-ap-1"].security_policy).toBe("full_access");
    const trigger = container.querySelector<HTMLButtonElement>(".cmp-dock .policy-select")!;
    expect(trigger.getAttribute("data-value")).toBe("full_access");
  });

  test("多条并发待审批时，底部吸底区默认选中最新一条，并支持上一条/下一条切换", async () => {
    const base = makeDetail();
    const detail = makeDetail({
      items: [
        ...base.items,
        {
          id: "i-6",
          session_id: "sess-1",
          turn_id: "turn-1",
          seq: 6,
          kind: "approval_request",
          payload: {
            approvalId: "ap-latest",
            method: "item/commandExecution/requestApproval",
            params: { command: "pnpm build", reason: "最新构建验证" },
          },
          created_at: Date.now(),
        },
      ],
    });
    seedState(detail, ["ap-mid", "ap-latest"]);

    await act(async () => {
      root.render(<TaskPage taskId="task-ap-1" />);
    });

    const dock = container.querySelector("[data-testid='approval-dock']")!;
    expect(dock.textContent).toContain("最新待审批 · 2 / 2");
    expect(dock.textContent).toContain("pnpm build");

    const prevBtn = Array.from(dock.querySelectorAll("button")).find((b) => b.textContent === "上一条")!;
    await act(async () => {
      prevBtn.click();
    });
    expect(dock.textContent).toContain("较早待审批 · 1 / 2");
    expect(dock.textContent).toContain("cargo test --workspace");
  });

  test("对话下方提供安全策略选择器（只读 / 每次询问 / 工作区自动 / 全部允许），切换后持久化并随派发传递", async () => {
    const base = makeDetail();
    const detail = makeDetail({
      task: { ...base.task, status: "done" },
      sessions: [{ ...base.sessions[0], status: "idle" }],
      turns: [{ ...base.turns[0], status: "completed", ended_at: Date.now() }],
    });
    seedState(detail, [], "auto");

    await act(async () => {
      root.render(<TaskPage taskId="task-ap-1" />);
    });

    const trigger = container.querySelector<HTMLButtonElement>(".cmp-dock .policy-select")!;
    expect(trigger).not.toBeNull();
    expect(trigger.getAttribute("data-value")).toBe("auto");

    // 打开策略菜单，确认 4 档策略齐全
    await act(async () => {
      trigger.click();
    });
    const options = Array.from(document.querySelectorAll<HTMLButtonElement>('[role="listbox"] [role="option"]'));
    const labels = options.map((o) => o.textContent ?? "");
    expect(labels.some((t) => t.includes("只读"))).toBe(true);
    expect(labels.some((t) => t.includes("每次询问"))).toBe(true);
    expect(labels.some((t) => t.includes("工作区自动"))).toBe(true);
    expect(labels.some((t) => t.includes("全部允许"))).toBe(true);

    // 切换为「只读」
    const readOnlyOpt = options.find((o) => o.textContent?.includes("只读"))!;
    await act(async () => {
      readOnlyOpt.click();
    });
    expect(api.taskSecurityPolicySet).toHaveBeenCalledWith("task-ap-1", "read_only");
    expect(mockState.details["task-ap-1"].security_policy).toBe("read_only");

    // 发送消息：应以 read_only: true 与 security_policy: "read_only" 派发
    const ta = container.querySelector<HTMLTextAreaElement>(".cmp textarea")!;
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value")!.set!;
      setter.call(ta, "只读排查一下锁顺序");
      ta.dispatchEvent(new Event("input", { bubbles: true }));
    });
    const sendBtn = container.querySelector<HTMLButtonElement>(".cmp button.send")!;
    await act(async () => {
      sendBtn.click();
    });
    expect(api.dispatch).toHaveBeenCalled();
    const lastCall = (api.dispatch as any).mock.calls.at(-1)!;
    expect(lastCall[4]?.read_only).toBe(true);
    expect(lastCall[4]?.security_policy).toBe("read_only");
  });

  test("纯函数校验：resolvePendingApprovals 排除已解决项并按顺序置最新于末尾；resolveEffectiveTaskPolicy 优先级正确", () => {
    const detail = makeDetail();
    const view = resolvePendingApprovals(detail, new Set(["ap-old", "ap-mid"]));
    expect(view.items.map((x) => x.approvalId)).toEqual(["ap-mid"]);
    expect(view.ids.has("ap-old")).toBe(false);

    expect(resolveEffectiveTaskPolicy({ security_policy: "full_access" }, true, "supervised")).toBe("full_access");
    expect(resolveEffectiveTaskPolicy({ security_policy: null }, true, "auto")).toBe("read_only");
    expect(resolveEffectiveTaskPolicy({ security_policy: null }, false, "supervised")).toBe("supervised");
    expect(resolveEffectiveTaskPolicy(undefined, false, undefined)).toBe("auto");
    // 私人 Bot 发起的任务未显式覆盖时默认「全部允许」（危险操作仍由后端拦截），显式设置则以显式为准
    expect(
      resolveEffectiveTaskPolicy(
        { security_policy: null, source: { kind: "private_bot", name: "Muse" } },
        false,
        "auto",
      ),
    ).toBe("full_access");
    expect(
      resolveEffectiveTaskPolicy(
        { security_policy: null, source: { kind: "private_bot", name: "Muse" } },
        false,
        "full_access",
      ),
    ).toBe("full_access");
    expect(
      resolveEffectiveTaskPolicy(
        { security_policy: "supervised", source: { kind: "private_bot", name: "Muse" } },
        false,
        "full_access",
      ),
    ).toBe("supervised");
    expect(
      resolveEffectiveTaskPolicy(
        { security_policy: "full_access", source: { kind: "private_bot", name: "Muse" } },
        false,
        "auto",
      ),
    ).toBe("full_access");
  });

  test("私人 Bot 任务存在多条并发待审批时，点击「本会话全部允许」切换 full_access 并一次性放行全部待审批", async () => {
    const base = makeDetail({
      source: { kind: "private_bot", name: "Muse" },
      security_policy: "supervised",
    });
    const detail = makeDetail({
      source: { kind: "private_bot", name: "Muse" },
      security_policy: "supervised",
      items: [
        ...base.items,
        {
          id: "i-6",
          session_id: "sess-1",
          turn_id: "turn-1",
          seq: 6,
          kind: "approval_request",
          payload: {
            approvalId: "ap-latest",
            method: "session/request_permission",
            params: { command: "node capture.mjs", reason: "execute" },
          },
          created_at: Date.now(),
        },
      ],
    });
    seedState(detail, ["ap-mid", "ap-latest"], "full_access");

    await act(async () => {
      root.render(<TaskPage taskId="task-ap-1" />);
    });

    // 显式设为 supervised 时，底部策略显示 supervised
    const trigger = container.querySelector<HTMLButtonElement>(".cmp-dock .policy-select")!;
    expect(trigger.getAttribute("data-value")).toBe("supervised");

    const dock = container.querySelector("[data-testid='approval-dock']")!;
    const allowAllBtn = Array.from(dock.querySelectorAll("button")).find((b) => b.textContent === "本会话全部允许")!;
    await act(async () => {
      allowAllBtn.click();
    });

    expect(api.taskSecurityPolicySet).toHaveBeenCalledWith("task-ap-1", "full_access");
    expect(api.respondApproval).toHaveBeenCalledWith("ap-latest", "acceptForSession");
    expect(api.respondApproval).toHaveBeenCalledWith("ap-mid", "acceptForSession");
    expect(mockState.details["task-ap-1"].security_policy).toBe("full_access");
    expect(trigger.getAttribute("data-value")).toBe("full_access");
  });

  test("私人 Bot 任务未手动修改安全策略时追问不静默写入 full_access，保留后端默认危险拦截", async () => {
    const base = makeDetail({
      source: { kind: "private_bot", name: "Muse" },
      security_policy: null,
    });
    const detail = makeDetail({
      source: { kind: "private_bot", name: "Muse" },
      security_policy: null,
      task: { ...base.task, status: "done" },
      sessions: [{ ...base.sessions[0], status: "idle" }],
      turns: [{ ...base.turns[0], status: "completed", ended_at: Date.now() }],
    });
    seedState(detail, [], "auto");

    await act(async () => {
      root.render(<TaskPage taskId="task-ap-1" />);
    });

    const trigger = container.querySelector<HTMLButtonElement>(".cmp-dock .policy-select")!;
    expect(trigger.getAttribute("data-value")).toBe("full_access");

    const ta = container.querySelector<HTMLTextAreaElement>(".cmp textarea")!;
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value")!.set!;
      setter.call(ta, "继续执行下一步");
      ta.dispatchEvent(new Event("input", { bubbles: true }));
    });
    const sendBtn = container.querySelector<HTMLButtonElement>(".cmp button.send")!;
    await act(async () => {
      sendBtn.click();
    });
    expect(api.dispatch).toHaveBeenCalled();
    const lastCall = (api.dispatch as any).mock.calls.at(-1)!;
    expect(lastCall[4]?.security_policy).toBeNull();
  });

  test("切换安全策略失败时在审批卡内联展示错误提示而非静默无反应", async () => {
    (api.taskSecurityPolicySet as any).mockRejectedValueOnce(new Error("模拟策略保存失败"));
    seedState(makeDetail(), ["ap-mid"]);

    await act(async () => {
      root.render(<TaskPage taskId="task-ap-1" />);
    });

    const dock = container.querySelector("[data-testid='approval-dock']")!;
    const allowAllBtn = Array.from(dock.querySelectorAll("button")).find((b) => b.textContent === "本会话全部允许")!;
    await act(async () => {
      allowAllBtn.click();
    });

    const alertEl = dock.querySelector("[role='alert']");
    expect(alertEl).not.toBeNull();
    expect(alertEl?.textContent).toContain("模拟策略保存失败");
    expect(api.respondApproval).not.toHaveBeenCalled();
  });

  test("危险操作审批卡标明仅桌面确认，Bot 可代审卡标明可由 Bot 代审，且渲染未闭环提示卡", async () => {
    const base = makeDetail({
      source: { kind: "private_bot", name: "Muse" },
      security_policy: null,
    });
    const detail = makeDetail({
      source: { kind: "private_bot", name: "Muse" },
      security_policy: null,
      items: [
        ...base.items,
        {
          id: "i-bot-ok",
          session_id: "sess-1",
          turn_id: "turn-1",
          seq: 6,
          kind: "approval_request",
          payload: {
            approvalId: "ap-bot-ok",
            method: "item/commandExecution/requestApproval",
            botManaged: true,
            canBotApprove: true,
            approvalLocation: "desktop_or_bot",
            dangerous: false,
            params: { command: "cargo test --workspace", reason: "跑单测" },
          },
          created_at: Date.now(),
        },
        {
          id: "i-bot-ok-res",
          session_id: "sess-1",
          turn_id: "turn-1",
          seq: 7,
          kind: "notice",
          payload: { type: "approvalResolved", approvalId: "ap-bot-ok", decision: "accept", approvedBy: "bot" },
          created_at: Date.now(),
        },
        {
          id: "i-danger",
          session_id: "sess-1",
          turn_id: "turn-1",
          seq: 8,
          kind: "approval_request",
          payload: {
            approvalId: "ap-danger",
            method: "item/commandExecution/requestApproval",
            botManaged: true,
            canBotApprove: false,
            approvalLocation: "desktop_only",
            dangerous: true,
            dangerReason: "危险命令：递归删除文件（rm -r）",
            params: { command: "rm -rf /tmp/demo", reason: "清理" },
          },
          created_at: Date.now(),
        },
        {
          id: "i-unclosed",
          session_id: "sess-1",
          turn_id: "turn-1",
          seq: 9,
          kind: "notice",
          payload: {
            type: "unclosed_checklist",
            mode: "normal",
            reasons: ["执行清单仍有未完成项：补充单测"],
            text: "检测到任务未闭环（疑似提前收尾）：执行清单仍有未完成项：补充单测。",
          },
          created_at: Date.now(),
        },
      ],
    });
    seedState(detail, ["ap-danger"], "auto");

    await act(async () => {
      root.render(<TaskPage taskId="task-ap-1" />);
    });

    const dock = container.querySelector("[data-testid='approval-dock']")!;
    expect(dock.textContent).toContain("危险操作 · 仅桌面确认");
    expect(dock.textContent).toContain("危险命令：递归删除文件（rm -r）");
    expect(container.textContent).toContain("（Bot 代审）");
    expect(container.querySelector(".unclosed-notice")?.textContent).toContain("检测到任务未闭环");
  });

  test("前端 pendingApprovals 漏接事件为空时，仍可凭 detail.pending_approvals 快照渲染底部审批卡并展示 Claude 命令", async () => {
    const base = makeDetail({ items: [] });
    const detail = makeDetail({
      items: [base.items[0]].filter(Boolean),
      pending_approvals: [
        {
          approval_id: "ap-snap-claude",
          turn_id: "turn-1",
          method: "claude/can_use_tool",
          command: "Bash: pnpm test",
          reason: "Claude 工具审批（Bash）",
          dangerous: false,
          bot_managed: false,
          can_bot_approve: false,
          approval_location: "desktop_only",
          params: { command: "Bash: pnpm test" },
        },
      ],
    });
    // 故意置空全局 pendingApprovals，模拟刷新覆盖或漏接 dp-event
    seedState(detail, []);

    await act(async () => {
      root.render(<TaskPage taskId="task-ap-1" />);
    });

    const dock = container.querySelector("[data-testid='approval-dock']")!;
    expect(dock).not.toBeNull();
    expect(dock.textContent).toContain("等待审批：工具调用");
    expect(dock.textContent).toContain("Bash: pnpm test");
    const allowBtn = Array.from(dock.querySelectorAll("button")).find((b) => b.textContent === "允许一次")!;
    await act(async () => {
      allowBtn.click();
    });
    expect(api.respondApproval).toHaveBeenCalledWith("ap-snap-claude", "accept");
  });
});
