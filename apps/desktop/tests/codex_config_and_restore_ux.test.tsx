// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { RestorePanel } from "../src/pages/CapsulesPage";
import { humanizePilotError } from "../src/pilot";
import { api, type ProjectView } from "../src/api";
import { openPath } from "@tauri-apps/plugin-opener";

vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn().mockResolvedValue(undefined),
  openPath: vi.fn().mockResolvedValue(undefined),
}));
vi.mock("../src/api", () => ({
  api: {
    capsulePrepareRestore: vi.fn(),
    createTask: vi.fn(),
    codexConfigRepair: vi.fn(),
    codexConfigDiagnose: vi.fn(),
    hub: vi.fn(),
    hubState: vi.fn(),
    capsuleQueue: vi.fn().mockResolvedValue([]),
  },
  errText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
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
  default_branch: "main",
  space_id: null,
  hub_project_id: null,
  group_id: null,
  created_at: 1,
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

test("humanizePilotError 将 codex config.toml 类型错误翻译为人话并绑定一键修复动作", () => {
  const hint = humanizePilotError(
    "thread/start failed: failed to load bootstrap configuration: ~/.codex/config.toml:238 invalid type: map, expected a boolean in `features`",
    "dispatch",
  );
  expect(hint.category).toBe("codex_config_corrupt");
  expect(hint.title).toContain("第 238 行");
  expect(hint.action).toBe("repair_codex_config");
  expect(hint.summary).toContain("config.toml");
});

test("恢复现场遇到 config.toml 报错时展示失败步骤、人话原因、一键修复与打开配置目录", async () => {
  vi.mocked(api.capsulePrepareRestore).mockResolvedValueOnce({
    plan: {
      matched_ref: "abcdef1234567890",
      matched_commit: "abcdef1234567890",
      current_branch: "main",
      fetched: true,
      exact_commit: true,
      reachable: true,
      requires_confirmation: false,
      note: "已精确定位",
    },
    prompt: "resume prompt",
  });
  vi.mocked(api.createTask).mockRejectedValueOnce(
    new Error("thread/start error: config.toml:238 invalid type: map, expected a boolean"),
  );
  vi.mocked(api.codexConfigDiagnose).mockResolvedValueOnce({
    config_path: "/Users/demo/.codex/config.toml",
    config_dir: "/Users/demo/.codex",
    exists: true,
    status: "wrong_bool",
    issue_keys: ["features.multi_agent"],
    can_auto_repair: true,
    summary: "检测到 1 处布尔开关类型错误",
  });
  vi.mocked(api.codexConfigRepair).mockResolvedValueOnce({
    config_path: "/Users/demo/.codex/config.toml",
    config_dir: "/Users/demo/.codex",
    backup_file: "config.toml.019abc.bak",
    fixed_keys: ["features.multi_agent"],
    message: "已备份原配置为 config.toml.019abc.bak，并修正 1 处布尔类型项（features.multi_agent）。",
  });

  await act(() =>
    root.render(
      <RestorePanel
        capsuleNo={30}
        source={{ kind: "capsule", id: "cap-30", no: 30 }}
        tagPrefix="H"
        title="恢复排障"
        body=""
        fromName="Alice"
        context={null}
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

  const txt = container.textContent ?? "";
  expect(txt).toContain("失败步骤");
  expect(txt).toContain("创建隔离工作区并启动 Agent");
  expect(txt).toContain("Codex 配置文件类型错误");
  expect(txt).toContain("一键备份并修复 config.toml");
  expect(txt).toContain("打开配置目录");

  const openDirBtn = Array.from(container.querySelectorAll("button")).find((b) =>
    b.textContent?.includes("打开配置目录"),
  )!;
  await act(async () => {
    openDirBtn.click();
  });
  expect(openPath).toHaveBeenCalledWith("/Users/demo/.codex");

  const repairBtn = Array.from(container.querySelectorAll("button")).find((b) =>
    b.textContent?.includes("一键备份并修复 config.toml"),
  )!;
  await act(async () => {
    repairBtn.click();
  });
  expect(api.codexConfigRepair).toHaveBeenCalledTimes(1);
});
