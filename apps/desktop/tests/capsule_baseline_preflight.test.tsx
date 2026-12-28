// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { RestorePanel } from "../src/pages/CapsulesPage";
import { api, type CapsuleContext, type ProjectView } from "../src/api";

vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn().mockResolvedValue(undefined),
}));
vi.mock("../src/api", () => ({
  api: {
    capsulePrepareRestore: vi.fn(),
    createTask: vi.fn(),
    agentsReadinessCheck: vi.fn().mockResolvedValue({
      selected_agent: "codex",
      selected_ready: true,
      selected_name: "Codex",
      selected_enabled: true,
      selected_found: true,
      selected_state: "ready",
      selected_reason: null,
      selected_install_hint: null,
      selected_login_hint: null,
      ready_agents: [{ id: "codex", name: "Codex", vendor: "OpenAI" }],
      installed_unready: [],
      recommended_agent: "codex",
      summary: "Codex 已就绪",
    }),
    hub: vi.fn(),
    hubState: vi.fn(),
    capsuleQueue: vi.fn().mockResolvedValue([]),
  },
  errText: (e: unknown) => String(e),
  onHubEvent: vi.fn().mockResolvedValue(() => {}),
  sameRemoteUrl: () => false,
  timeAgo: () => "刚刚",
}));
vi.mock("../src/store", () => ({
  useStore: (sel: (s: any) => any) => sel({ projects: [], tasks: [], spaces: [], activeSpaceId: null, deviceId: "dev-b" }),
  scopedProjectsOf: () => [],
  scopedTasksOf: () => [],
  activeTeamOf: () => null,
  actions: {
    refresh: vi.fn().mockResolvedValue(undefined),
    go: vi.fn(),
  },
  toast: vi.fn(),
  toastError: vi.fn(),
}));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

const sampleProject: ProjectView = {
  id: "proj-1",
  name: "devpulse",
  remote_url: "https://example.org/org/devpulse.git",
  local_path: "/tmp/devpulse",
  space_id: "sp-local",
  hub_project_id: null,
  group_id: null,
  created_at: 1,
  updated_at: 1,
  rev: 1,
};

const sampleCtx: CapsuleContext = {
  version: 2,
  code_pointers: [
    {
      repo_id: "https://example.org/org/devpulse.git",
      branch: "feat/cross-dev",
      commit: "abcdef1234567890abcdef1234567890abcdef12",
      files: [],
      total_files: 1,
      files_truncated: false,
      pushed: false,
    },
  ],
};

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText: vi.fn().mockResolvedValue(undefined) },
  });
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

test("跨设备提交缺失时拦截静默启动并展示三选一，选择改用当前版本才启动并标注偏离", async () => {
  vi.mocked(api.capsulePrepareRestore).mockResolvedValueOnce({
    plan: {
      matched_ref: null,
      matched_commit: null,
      current_branch: "main",
      local_head: "1111111122222222333333334444444455555555",
      target_branch: "feat/cross-dev",
      target_commit: "abcdef1234567890abcdef1234567890abcdef12",
      target_pushed: false,
      remote_branch_ref: "origin/feat/cross-dev",
      remote_branch_commit: "9999999988888888777777776666666655555555",
      fetched: true,
      fetch_attempted: true,
      exact_commit: false,
      reachable: false,
      branch_drifted: true,
      repo_mismatch: false,
      baseline_status: "branch_drifted",
      requires_confirmation: true,
      deviated: false,
      note: "目标提交 abcdef12 不可达",
    },
    prompt: "strict prompt",
  });

  const onClose = vi.fn();
  await act(() =>
    root.render(
      <RestorePanel
        capsuleNo={21}
        source={{ kind: "capsule" }}
        tagPrefix="H"
        title="修复基准问题"
        body=""
        fromName="Alice"
        context={sampleCtx}
        targetProject={sampleProject}
        manualProjectId=""
        setManualProjectId={vi.fn()}
        onBindProject={vi.fn()}
        onClose={onClose}
      />,
    ),
  );

  const startBtn = Array.from(container.querySelectorAll("button")).find((b) =>
    b.textContent?.includes("恢复并启动任务"),
  )!;
  await act(async () => {
    startBtn.click();
  });

  // 绝不静默启动任务
  expect(api.createTask).not.toHaveBeenCalled();
  expect(api.capsulePrepareRestore).toHaveBeenCalledWith(
    expect.objectContaining({ fetch: true, baseline_choice: "strict" }),
  );

  const txt = container.textContent ?? "";
  expect(txt).toContain("发起方标注：仅本机未推送");
  expect(txt).toContain("拉取远端 origin/feat/cross-dev 继续");
  expect(txt).toContain("改用当前版本继续（标偏离）");
  expect(txt).toContain("取消并提示发起方推送/附 Patch");

  // 选择「改用当前版本继续（标偏离）」
  vi.mocked(api.capsulePrepareRestore).mockResolvedValueOnce({
    plan: {
      matched_ref: "1111111122222222333333334444444455555555",
      matched_commit: "1111111122222222333333334444444455555555",
      current_branch: "main",
      local_head: "1111111122222222333333334444444455555555",
      fetched: false,
      exact_commit: false,
      reachable: false,
      requires_confirmation: false,
      deviated: true,
      baseline_status: "deviated_local",
      note: "⚠ 基准偏离：已按用户确认改用本机当前版本 main（11111111）继续",
    },
    prompt: "⚠ 基准偏离提醒",
  });
  vi.mocked(api.createTask).mockResolvedValueOnce({ task: { id: "task-99" } } as any);

  const localBtn = Array.from(container.querySelectorAll("button")).find((b) =>
    b.textContent?.includes("改用当前版本继续（标偏离）"),
  )!;
  await act(async () => {
    localBtn.click();
  });

  expect(api.capsulePrepareRestore).toHaveBeenLastCalledWith(
    expect.objectContaining({ baseline_choice: "current_head" }),
  );
  expect(api.createTask).toHaveBeenCalledWith(
    expect.objectContaining({ base_ref: "1111111122222222333333334444444455555555" }),
    "⚠ 基准偏离提醒",
  );
  expect(onClose).toHaveBeenCalled();
});

test("取消并提示发起方推送/附 Patch 会复制催推文案并保持不建任务", async () => {
  vi.mocked(api.capsulePrepareRestore).mockResolvedValueOnce({
    plan: {
      matched_ref: null,
      matched_commit: null,
      current_branch: "main",
      local_head: "1111111122222222333333334444444455555555",
      target_branch: "feat/cross-dev",
      target_commit: "abcdef1234567890abcdef1234567890abcdef12",
      fetched: true,
      exact_commit: false,
      reachable: false,
      requires_confirmation: true,
      baseline_status: "commit_missing",
      note: "目标提交 abcdef12 不可达",
    },
    prompt: "",
  });

  await act(() =>
    root.render(
      <RestorePanel
        capsuleNo={22}
        source={{ kind: "capsule" }}
        tagPrefix="H"
        title="未推分支测试"
        body=""
        fromName="Bob"
        context={sampleCtx}
        targetProject={sampleProject}
        manualProjectId=""
        setManualProjectId={vi.fn()}
        onBindProject={vi.fn()}
        onClose={vi.fn()}
      />,
    ),
  );

  const startBtn = Array.from(container.querySelectorAll("button")).find((b) =>
    b.textContent?.includes("恢复并启动任务"),
  )!;
  await act(async () => {
    startBtn.click();
  });

  const cancelBtn = Array.from(container.querySelectorAll("button")).find((b) =>
    b.textContent?.includes("取消并提示发起方推送/附 Patch"),
  )!;
  await act(async () => {
    cancelBtn.click();
  });

  expect(api.createTask).not.toHaveBeenCalled();
  expect(navigator.clipboard.writeText).toHaveBeenCalledWith(
    expect.stringContaining("#H-22"),
  );
  expect(container.textContent).toContain("已取消恢复");
});
