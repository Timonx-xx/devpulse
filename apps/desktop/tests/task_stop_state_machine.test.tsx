// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { LiveStatusCard, TaskPage } from "../src/pages/TaskPage";
import { SessionInfo } from "../src/components/SessionInfo";
import { actions, getState, liveOf } from "../src/store";
import { resolveTaskExecutionView } from "../src/taskState";
import { taskSignal } from "../src/taskGroups";
import { capsuleDisplayStatus, STATUS_LABEL } from "../src/pages/CapsulesPage";
import type { Task, TaskDetail } from "../src/api";

vi.mock("@tauri-apps/plugin-opener", () => ({ openPath: vi.fn(), openUrl: vi.fn() }));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: vi.fn().mockResolvedValue(() => {}) }),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("../src/api", async () => {
  const actual = await vi.importActual<typeof import("../src/api")>("../src/api");
  return {
    ...actual,
    api: {
      ...actual.api,
      appInfo: vi.fn().mockResolvedValue({ device_id: "dev-local", os: "macos", machine_name: "本机" }),
      taskKbPrefsGet: vi.fn().mockResolvedValue({ pinned: [], excluded: [] }),
      taskWorkspaceReleased: vi.fn().mockResolvedValue(false),
      taskGlance: vi.fn().mockResolvedValue({ files: 0 }),
      taskBriefs: vi.fn().mockResolvedValue([]),
      taskHighlightsList: vi.fn().mockResolvedValue([]),
      gitWorkspaceSplitCheck: vi.fn().mockResolvedValue({ should_split: false }),
      interrupt: vi.fn().mockResolvedValue(undefined),
      listModels: vi.fn().mockResolvedValue([]),
    },
  };
});
vi.mock("../src/components/DriftWidgets", () => ({
  DriftPreActionDialog: () => null,
  TaskRequirementBar: () => null,
  VERDICT_META: {},
}));
vi.mock("../src/components/ModelPicker", () => ({ effortLabel: (e?: string | null) => e ?? "",
  AgentPicker: () => null,
  ModelPicker: () => null,
  useAgentModel: () => ({ choice: { model: null, effort: null }, setChoice: vi.fn(), prepare: vi.fn().mockResolvedValue({}) }),
}));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

function makeTask(overrides: Partial<Task> = {}): Task {
  const now = Date.now();
  return {
    id: "t-sm-1",
    space_id: "sp-1",
    project_id: "p-1",
    title: "测试终止状态机",
    title_source: "user",
    status: "active",
    scratch: false,
    pinned: false,
    archived_at: null,
    last_activity_at: now,
    created_at: now - 33_837_000,
    updated_at: now,
    rev: 1,
    origin_device: "dev-local",
    ...overrides,
  };
}

function makeDetail(overrides: Partial<TaskDetail> = {}): TaskDetail {
  const task = makeTask(overrides.task);
  return {
    task,
    sessions: [
      {
        id: "s-1",
        task_id: task.id,
        engine: "codex",
        engine_thread_id: "th-1",
        exec_device: "dev-local",
        workspace_mode: "worktree",
        cwd: "/tmp/wt",
        branch: "devpulse/1",
        base_commit: null,
        status: "idle",
        created_at: task.created_at,
        updated_at: task.updated_at,
        rev: 1,
      },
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
  vi.useRealTimers();
  await act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

test("0 回合已停止任务绝不渲染 LiveStatusCard 或 9:23:57 / 33837 秒读秒，顶部与右侧一致显示已停止", async () => {
  const detail = makeDetail({
    task: makeTask({ id: "t-stopped-zero", status: "stopped", created_at: Date.now() - 33_837_000 }),
    turns: [],
  });
  // 注入详情至真实 store
  actions.handle({ type: "task_updated", task: detail.task });
  (getState().details as Record<string, TaskDetail>)[detail.task.id] = detail;

  await act(async () => {
    root.render(<TaskPage taskId={detail.task.id} />);
  });

  const txt = container.textContent ?? "";
  expect(txt).not.toContain("正在工作");
  expect(txt).not.toContain("已用时");
  expect(txt).not.toContain("当前步骤长时间无响应");
  expect(container.querySelector('[data-testid="task-stop-btn-main"]')).toBeNull();
  expect(container.querySelector('[data-testid="task-stop-btn-live"]')).toBeNull();
  expect(container.querySelector('[data-testid="zero-turn-terminal-banner"]')?.textContent).toContain("已停止");
});

test("点击终止后立即冻结计时并进入终止中，且迟到流式事件不可覆盖，直到终态结算一致置为已停止", async () => {
  vi.useFakeTimers();
  const baseTime = 1_700_000_000_000;
  vi.setSystemTime(baseTime + 5_000);

  const taskId = "t-freeze-1";
  const task = makeTask({ id: taskId, status: "active", created_at: baseTime });
  const detail = makeDetail({
    task,
    sessions: [
      {
        id: "s-freeze",
        task_id: taskId,
        engine: "codex",
        engine_thread_id: "th-f",
        exec_device: "dev-local",
        workspace_mode: "worktree",
        cwd: "/tmp/wt",
        branch: "devpulse/f",
        base_commit: null,
        status: "running",
        created_at: baseTime,
        updated_at: baseTime,
        rev: 1,
      },
    ],
    turns: [
      {
        id: "turn-freeze",
        session_id: "s-freeze",
        ordinal: 1,
        intent: "start",
        status: "running",
        prompt: "排查卡死",
        engine_turn_id: "et-1",
        failure_kind: null,
        failure_message: null,
        started_at: baseTime,
        ended_at: null,
        created_at: baseTime,
      },
    ],
  });

  actions.handle({ type: "task_updated", task });
  actions.handle({
    type: "task_progress",
    task_id: taskId,
    stage: "streaming",
    label: "正在输出回复…",
    started_at: baseTime,
  });

  // 1) 发出终止指令：在 T0+5s 立即进入 stopping 并冻结计时
  actions.markStopping(taskId, baseTime + 5_000);
  // 模拟子进程退出前发来迟到的 delta / item_live / streaming 进度，必须被忽略
  actions.handle({ type: "delta", task_id: taskId, turn_id: "turn-freeze", item_id: "i1", kind: "agent", delta: "迟到碎片" });
  actions.handle({
    type: "task_progress",
    task_id: taskId,
    stage: "streaming",
    label: "迟到状态",
    started_at: baseTime + 6_000,
  });

  const liveStopping = liveOf(getState(), taskId);
  expect(liveStopping.progress?.stage).toBe("stopping");
  expect(liveStopping.progress?.frozenAt).toBe(baseTime + 5_000);
  expect(taskSignal(task, undefined, liveStopping)).toBe("终止中");

  // 渲染 LiveStatusCard 与右侧 SessionInfo，推进 120 秒后计时必须仍冻结在 00:05
  await act(async () => {
    root.render(
      <div>
        <LiveStatusCard
          taskId={taskId}
          agentName="Codex"
          startedAt={baseTime}
          live={liveStopping}
          planStep="正在执行某步骤"
          onCancel={() => {}}
        />
        <SessionInfo detail={detail} project="DevPulse" close={() => {}} />
      </div>,
    );
  });

  await act(async () => {
    vi.advanceTimersByTime(120_000);
  });

  const txt = container.textContent ?? "";
  expect(txt).toContain("正在终止并回收子进程…");
  expect(txt).not.toContain("正在执行某步骤");
  expect(txt).not.toContain("当前步骤长时间无响应");
  expect(container.querySelector('[data-testid="live-elapsed-time"]')?.textContent).toBe("已用时 0:05");
  expect(container.querySelector('[data-state="终止中"]')?.textContent).toBe("终止中");
  expect(container.querySelector('[data-testid="info-elapsed"]')?.textContent).toBe(" · 0:05");

  // 2) 子进程回收完成（终态事件到达）：live 清空，顶部/右侧/列表状态同源收敛为「已停止」
  const stoppedTask = { ...task, status: "stopped" as const };
  await act(async () => {
    actions.handle({
      type: "turn_updated",
      task_id: taskId,
      turn: { ...detail.turns[0], status: "interrupted", ended_at: baseTime + 5_000 },
    });
    actions.handle({ type: "task_updated", task: stoppedTask });
  });

  const liveAfter = liveOf(getState(), taskId);
  expect(liveAfter.progress).toBeNull();
  const viewAfter = resolveTaskExecutionView(
    stoppedTask,
    { ...detail.sessions[0], status: "idle" },
    { ...detail.turns[0], status: "interrupted" },
    liveAfter,
  );
  expect(viewAfter.statusLabel).toBe("已停止");
  expect(viewAfter.isActiveOrStopping).toBe(false);
  expect(viewAfter.shouldTick).toBe(false);
  expect(taskSignal(stoppedTask, undefined, liveAfter)).toBeNull();
});

test("分裂脏数据防护与胶囊终止中态映射一致", () => {
  // 即便历史数据曾出现 task=stopped 而 turn/session 仍为 running，同源状态机也不得继续显示进行中或读秒
  const view = resolveTaskExecutionView(
    makeTask({ status: "stopped" }),
    { status: "running" },
    { status: "running" },
    { deltas: {}, running: {}, plan: null, progress: { stage: "streaming", label: "正在工作…", startedAt: 0, lastActivityAt: 0, steps: [] }, diffTick: 0 },
  );
  expect(view.statusLabel).toBe("已停止");
  expect(view.isRunning).toBe(false);
  expect(view.isActiveOrStopping).toBe(false);
  expect(view.shouldTick).toBe(false);

  // 胶囊在关联派活进入 stopping 时，与任务页/侧栏/飞书卡片同源展示「终止中」
  expect(capsuleDisplayStatus({ status: "accepted", dispatch_status: "stopping" })).toBe("stopping");
  expect(STATUS_LABEL[capsuleDisplayStatus({ status: "accepted", dispatch_status: "stopping" })]).toBe("终止中");
  expect(capsuleDisplayStatus({ status: "cancelled", dispatch_status: "stopping" })).toBe("cancelled");
  expect(STATUS_LABEL[capsuleDisplayStatus({ status: "cancelled", dispatch_status: null })]).toBe("已取消");
});
