// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { RestorePanel } from "../src/pages/CapsulesPage";
import { CodexConfigFixer } from "../src/components/CodexConfigFixer";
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
    codexConfigRepair: vi.fn(),
    codexConfigDiagnose: vi.fn(),
    agentConnectivityTest: vi.fn(),
    codexProbe: vi.fn(),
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

const flush = () =>
  act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });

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

test("humanizePilotError 将 codex config.toml 类型错误翻译为人话并绑定交互修复动作", () => {
  const hint = humanizePilotError(
    "thread/start failed: failed to load bootstrap configuration: ~/.codex/config.toml:238 invalid type: map, expected a boolean in `features`",
    "dispatch",
  );
  expect(hint.category).toBe("codex_config_corrupt");
  expect(hint.title).toContain("第 238 行");
  expect(hint.action).toBe("repair_codex_config");
  expect(hint.summary).toContain("config.toml");
  expect(hint.steps.join("\n")).toContain("设为 true");
  expect(hint.steps.join("\n")).toContain("设为 false");
  expect(hint.steps.join("\n")).not.toContain("手动核对");
});

test("恢复现场遇到 config.toml 报错时展示报错行上下文、哪个开关写成表、true/false 按钮并自动重跑 AI 连通测试", async () => {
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
  vi.mocked(api.codexConfigDiagnose)
    .mockResolvedValueOnce({
      config_path: "/Users/demo/.codex/config.toml",
      config_dir: "/Users/demo/.codex",
      exists: true,
      status: "wrong_bool",
      issue_keys: ["features.multi_agent"],
      can_auto_repair: false,
      can_choose_repair: true,
      summary: "检测到开关 `features.multi_agent`（第 238 行）被写成了表（map）",
      error_line: 238,
      error_key_path: "features.multi_agent",
      issues: [
        {
          key_path: "features.multi_agent",
          actual_type: "table",
          actual_type_label: "表（map）",
          line: 238,
          end_line: 239,
          column: 1,
          inferred_value: null,
          reason: "开关 `features.multi_agent`（第 238-239 行）被写成了表（map），无法自动推断开启或关闭，请直接选择设为 `true` 或 `false`。",
          context_lines: [
            { line_no: 237, text: "model = \"gpt-5\"", is_error_line: false },
            { line_no: 238, text: "[features.multi_agent]", is_error_line: true },
            { line_no: 239, text: "max_threads = 4", is_error_line: true },
          ],
        },
      ],
      context_lines: [
        { line_no: 237, text: "model = \"gpt-5\"", is_error_line: false },
        { line_no: 238, text: "[features.multi_agent]", is_error_line: true },
        { line_no: 239, text: "max_threads = 4", is_error_line: true },
      ],
    })
    .mockResolvedValueOnce({
      config_path: "/Users/demo/.codex/config.toml",
      config_dir: "/Users/demo/.codex",
      exists: true,
      status: "ok",
      issue_keys: [],
      can_auto_repair: false,
      can_choose_repair: false,
      summary: "用户级 Codex config.toml 已通过校验。",
      issues: [],
      context_lines: [],
    });
  vi.mocked(api.codexConfigRepair).mockResolvedValueOnce({
    config_path: "/Users/demo/.codex/config.toml",
    config_dir: "/Users/demo/.codex",
    backup_file: "config.toml.019abc.bak",
    fixed_keys: ["features.multi_agent"],
    verified: true,
    remaining_issues: 0,
    message: "已备份原配置为 config.toml.019abc.bak，已将 `features.multi_agent` = `false` 并通过配置校验。",
  });
  vi.mocked(api.agentConnectivityTest).mockResolvedValueOnce({
    ok: true,
    agent_id: "codex",
    agent_name: "Codex",
    model: "gpt-5",
    elapsed_ms: 920,
    timed_out: false,
    reply_preview: "OK",
    mode: "live_turn",
    summary: "AI 连通正常（响应 0.9s）",
    error: null,
    fix_hint: null,
    fix_action: null,
    checked_at: Date.now(),
  });

  await act(() =>
    root.render(
      <RestorePanel
        capsuleNo={30}
        source={{ kind: "capsule" }}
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
  await flush();

  const txt = container.textContent ?? "";
  expect(txt).toContain("失败步骤");
  expect(txt).toContain("创建隔离工作区并启动 Agent");
  expect(txt).toContain("Codex 配置文件类型错误");
  expect(txt).toContain("features.multi_agent");
  expect(txt).toContain("表（map）");
  expect(txt).toContain("[features.multi_agent]");
  expect(txt).toContain("max_threads = 4");
  expect(txt).toContain("设为 true（开启）");
  expect(txt).toContain("设为 false（关闭）");

  const openDirBtn = Array.from(container.querySelectorAll("button")).find((b) =>
    b.textContent?.includes("打开配置目录"),
  )!;
  await act(async () => {
    openDirBtn.click();
  });
  expect(openPath).toHaveBeenCalledWith("/Users/demo/.codex");

  const setFalseBtn = container.querySelector(
    '[data-testid="ccfg-set-false-features.multi_agent"]',
  ) as HTMLButtonElement;
  expect(setFalseBtn).not.toBeNull();
  await act(async () => {
    setFalseBtn.click();
  });
  await flush();

  expect(api.codexConfigRepair).toHaveBeenCalledWith([
    { key_path: "features.multi_agent", value: false },
  ]);
  expect(api.agentConnectivityTest).toHaveBeenCalledWith(
    expect.objectContaining({ agentId: "codex", timeoutMs: 5000 }),
  );
  const afterTxt = container.textContent ?? "";
  expect(afterTxt).toContain("config.toml.019abc.bak");
  expect(afterTxt).toContain("AI 连通正常（响应 0.9s）");
});

test("无法推断具体开关名时也直接展示报错行原文与上下文，不让用户自己找行", async () => {
  await act(async () => {
    root.render(
      <CodexConfigFixer
        initialDiagnosis={{
          config_path: "/Users/demo/.codex/config.toml",
          config_dir: "/Users/demo/.codex",
          exists: true,
          status: "parse_error",
          issue_keys: [],
          can_auto_repair: false,
          can_choose_repair: false,
          summary: "config.toml 存在 TOML 语法错误（第 12 行），下方已直接标出报错行与上下文。",
          error_line: 12,
          error_column: 8,
          raw_error: "TOML parse error at line 12, column 8",
          issues: [],
          context_lines: [
            { line_no: 11, text: "[features]", is_error_line: false },
            { line_no: 12, text: "broken = [1, 2", is_error_line: true },
            { line_no: 13, text: "shell_tool = true", is_error_line: false },
          ],
        }}
      />,
    );
  });
  await flush();

  const fallback = container.querySelector('[data-testid="ccfg-fallback-context"]');
  expect(fallback).not.toBeNull();
  expect(fallback!.textContent).toContain("第 12 行");
  expect(fallback!.textContent).toContain("broken = [1, 2");
  expect(fallback!.textContent).toContain("shell_tool = true");
  const errLine = container.querySelector('[data-error-line="1"]');
  expect(errLine?.textContent).toContain("broken = [1, 2");
});
