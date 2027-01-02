// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { openUrl } from "@tauri-apps/plugin-opener";
import type { AgentDiscovery, PilotEnvCheck } from "../src/api";
import {
  buildDiagnosticReport,
  buildGitHubIssueUrl,
  buildPilotFunnel,
  humanizePilotError,
  sanitizeDiagnosticText,
} from "../src/pilot";
import { PilotChecklist } from "../src/components/PilotChecklist";
import { FeedbackDialog } from "../src/components/FeedbackDialog";
import { About } from "../src/pages/SettingsPage";
import { resetPilotPageCaches } from "../src/agentReadiness";
import { NewTaskPage } from "../src/pages/NewTaskPage";

const { mockApi, mockState, mockGo, mockToast } = vi.hoisted(() => {
  const go = vi.fn();
  const toast = vi.fn();
  const state: any = {
    tasks: [],
    briefs: {},
    settings: {
      mode: "auto",
      default_agent: "codex",
      model: null,
      effort: null,
      extra_instructions: null,
      knowledge_off: false,
      kb_l0_max_tokens: 800,
      kb_l1_max_tokens: 400,
      auto_scaffold_kb: false,
      auto_archive_enabled: true,
      auto_archive_days: 7,
      stall_detection_enabled: true,
      readonly_wrap_up_calls: 25,
      readonly_stop_calls: 40,
      task_timeout_mins: 20,
    },
    agents: [
      {
        id: "codex",
        name: "Codex",
        vendor: "OpenAI",
        builtin: true,
        enabled: true,
        driver: "codex_app_server",
        command: null,
        args: [],
        default_model: null,
        default_effort: null,
        custom_models: [],
      },
    ],
    discoveredAgents: [
      {
        id: "codex",
        name: "Codex",
        vendor: "OpenAI",
        driver: "codex_app_server",
        driver_label: "原生 Codex App-Server",
        builtin: true,
        enabled: true,
        found: true,
        binary_path: "/Users/alice/.npm/bin/codex",
        command: null,
        args: [],
        version: "0.35.0",
        install_hint: "npm i -g @openai/codex",
        login_hint: "codex login",
        default_model: null,
        default_effort: null,
        custom_models: [],
      },
    ] as AgentDiscovery[],
    agentVersions: {},
    agentVersionsChecking: false,
    agentUpgrading: {},
    devices: {},
    deviceId: "dev-pilot",
    spaces: [{ id: "sp-local", kind: "local", name: "个人空间", hub_url: null, created_at: 1, updated_at: 1, rev: 1 }],
    hubSpaces: [],
    activeSpaceId: "sp-local",
    projects: [],
    view: { kind: "new" },
    details: {},
    live: {},
    unread: {},
    pendingApprovals: new Set(),
    toasts: [],
    engineMessage: null,
    feishuMentions: [],
    updateCheck: null,
    updateChecking: false,
    updateError: null,
    updateInstalling: false,
    updateInstallError: null,
    updateManualUrl: null,
    updateProgress: null,
    updateBannerHidden: false,
  };
  return {
    mockGo: go,
    mockToast: toast,
    mockState: state,
    mockApi: {
      appInfo: vi.fn(),
      pilotEnvCheck: vi.fn(),
      gitEnableLongpaths: vi.fn(),
      updateConfig: vi.fn(),
      updateSaveConfig: vi.fn(),
      codexProbe: vi.fn(),
      agentProbe: vi.fn(),
      agentModels: vi.fn(),
      agentsScan: vi.fn(),
      agentsList: vi.fn(),
      agentsEnableDetected: vi.fn(),
      gitCurrentBranch: vi.fn().mockResolvedValue("main"),
      createTask: vi.fn(),
      projectDocs: vi.fn(),
      kbPlan: vi.fn(),
      getSettings: vi.fn(),
    },
  };
});

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => {})) }));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: vi.fn(() => Promise.resolve(() => {})) }),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(() => Promise.resolve()) }));
vi.mock("../src/api", async (orig) => {
  const actual = await orig<typeof import("../src/api")>();
  return { ...actual, api: mockApi };
});
vi.mock("../src/store", () => ({
  useStore: (sel: (s: any) => any) => sel(mockState),
  getState: () => mockState,
  activeSpaceOf: (s: any) => s.spaces.find((x: any) => x.id === s.activeSpaceId) ?? s.spaces[0],
  activeTeamOf: (s: any) => {
    const sp = s.spaces.find((x: any) => x.id === s.activeSpaceId);
    return sp?.kind === "team" ? s.hubSpaces.find((h: any) => h.space_id === sp.id) ?? null : null;
  },
  localSpaceOf: (s: any) => s.spaces.find((x: any) => x.kind === "local"),
  scopedProjectsOf: (s: any) => s.projects,
  scopedTasksOf: (s: any) => s.tasks,
  actions: {
    go: mockGo,
    refresh: vi.fn().mockResolvedValue(undefined),
    refreshProjects: vi.fn().mockResolvedValue(undefined),
    scanAgents: vi.fn().mockImplementation(async () => mockState.discoveredAgents),
    saveSettings: vi.fn().mockResolvedValue(undefined),
    checkUpdate: vi.fn().mockResolvedValue(null),
    installUpdate: vi.fn().mockResolvedValue(undefined),
  },
  toast: mockToast,
  toastError: vi.fn(),
}));

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
const writeClipboard = vi.fn(() => Promise.resolve());

const sampleEnv: PilotEnvCheck = {
  app_version: "0.2.38",
  build_tag: "v0.2.38-v2-rust.abc1234",
  build_commit: "abc1234",
  os: "macos",
  arch: "aarch64",
  git: { found: true, ok: true, version: "2.47.1", raw_output: "git version 2.47.1", error: null },
  data_dir_on_c_drive: false,
  data_dir_source: "default",
};

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  localStorage.clear();
  resetPilotPageCaches();
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText: writeClipboard },
  });
  mockApi.appInfo.mockResolvedValue({
    version: "0.2.38",
    build_tag: "v0.2.38-v2-rust.abc1234",
    build_commit: "abc1234",
    device_id: "dev-pilot",
    data_dir: "/Users/alice/Library/Application Support/DevPulse",
    os: "macos",
    arch: "aarch64",
  });
  mockApi.pilotEnvCheck.mockResolvedValue(sampleEnv);
  mockApi.updateConfig.mockResolvedValue({
    repo: "Timonx-xx/miaomo",
    default_repo: "Timonx-xx/miaomo",
    include_prerelease: false,
    dismissed_tag: null,
    manual_download_url: "https://github.com/Timonx-xx/miaomo/releases/latest",
  });
  mockApi.codexProbe.mockResolvedValue({
    found: true,
    binary_path: "/Users/alice/.npm/bin/codex",
    native: true,
    version: "0.35.0",
    app_server_ok: true,
    account_type: "chatgpt",
    plan_type: "plus",
    logged_in: true,
    error: null,
    elapsed_ms: 120,
  });
  mockApi.agentModels.mockResolvedValue([]);
  mockApi.kbPlan.mockResolvedValue(null);
  mockApi.projectDocs.mockResolvedValue({
    has_docs_dir: true,
    has_ai_dir: true,
    has_kb_dirs: true,
    has_overview: true,
    has_changelog: true,
    has_agents_md: true,
    has_agent_rules: true,
    has_sop: true,
    kb_roots: [],
    files: [],
  });
  mockState.tasks = [];
  mockState.briefs = {};
  mockState.projects = [];
  mockState.hubSpaces = [];
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

test("人话报错引擎覆盖首装与派活每步高频失败场景并给出下一步建议", () => {
  const cases: Array<[string, Parameters<typeof humanizePilotError>[1], string, string]> = [
    ["未找到 git，请先安装 Git", "git", "git_missing", "Git"],
    ["xcode-select: note: No developer tools were found", "git", "git_clt_missing", "xcode-select --install"],
    ["git worktree add 失败：fatal: invalid reference: HEAD", "dispatch", "git_empty_repo", "直接改项目目录"],
    ["fatal: not a git repository", "project", "git_not_repo", "Git 仓库"],
    ["未在 PATH 或常见安装目录中找到 Codex", "agent", "agent_missing", "安装"],
    ["Claude 未登录，请在终端执行 claude login", "agent", "agent_not_logged_in", "登录"],
    ["codex app-server 探活超时", "agent", "agent_timeout", "超时"],
    ["HTTP 429 rate limit exceeded", "dispatch", "quota_or_rate_limit", "额度"],
    ["ECONNRESET proxy handshake failed", "dispatch", "network", "网络"],
    ["Permission denied (os error 13)", "project", "permission", "权限"],
    ["邀请码已过期", "team", "invite_invalid", "邀请码"],
    ["error sending request: connection refused", "team", "team_unreachable", "团队中心"],
  ];
  for (const [raw, stage, expectedCat, keyword] of cases) {
    const hint = humanizePilotError(raw, stage, {
      os: "macos",
      agentName: "Claude Code",
      installHint: "npm i -g @anthropic-ai/claude-code",
      loginHint: "claude login",
    });
    expect(hint.category).toBe(expectedCat);
    expect(`${hint.title} ${hint.summary} ${hint.steps.join(" ")}`).toContain(keyword);
    expect(hint.steps.length).toBeGreaterThan(0);
  }
});

test("并发上限限流与鉴权失效文案清晰区分，不误报未授权或登录过期", () => {
  const botLimitHint = humanizePilotError(
    "该 Bot 并发任务已达上限（当前 3/3 个进行中或待处理任务），已触发限流，请等待现有任务完成、停止或归档后再试",
    "dispatch",
    { os: "macos", agentName: "Muse", loginHint: "codex login" },
  );
  expect(botLimitHint.category).toBe("quota_or_rate_limit");
  expect(botLimitHint.title).toContain("并发任务已达上限");
  expect(botLimitHint.title).toContain("限流");
  expect(botLimitHint.command).toBeUndefined();

  const totalLimitHint = humanizePilotError(
    "本机 Bot 并发任务总数已达上限（当前 12/12 个进行中或待处理任务），已触发限流，请等待部分任务完成、停止或归档后再试",
    "dispatch",
    { os: "macos", agentName: "Muse" },
  );
  expect(totalLimitHint.category).toBe("quota_or_rate_limit");
  expect(totalLimitHint.title).toContain("限流");

  const rateWithAuthWord = humanizePilotError(
    "HTTP 429 rate_limit_exceeded on oauth token",
    "dispatch",
    { os: "macos", agentName: "Codex", loginHint: "codex login" },
  );
  expect(rateWithAuthWord.category).toBe("quota_or_rate_limit");
  expect(rateWithAuthWord.title).toContain("限流");

  const botAuthHint = humanizePilotError(
    "Bot 鉴权失效或授权已过期，请在「设置 → Bot」核对授权或重新配对",
    "dispatch",
    { os: "macos", agentName: "Muse", loginHint: "codex login" },
  );
  expect(botAuthHint.category).toBe("agent_not_logged_in");
  expect(botAuthHint.title).toContain("鉴权已失效");
  expect(botAuthHint.summary).toContain("并非并发限流");
  expect(botAuthHint.command).toBeUndefined();
});

test("首装到首次成功派活 4 步漏斗能准确识别阻断、就绪与首次派活完成", () => {
  // 1) Git 缺失 + 无已安装 Agent
  const blocked = buildPilotFunnel({
    env: {
      ...sampleEnv,
      os: "windows",
      arch: "x86_64",
      git: { found: false, ok: false, version: null, raw_output: null, error: "未检测到 Git" },
    },
    envChecking: false,
    envError: null,
    discoveredAgents: [{ ...mockState.discoveredAgents[0], found: false, enabled: false }],
    agentsScanning: false,
    selectedAgentId: "codex",
    codexProbe: null,
    agentProbe: null,
    agentProbing: false,
    projects: [],
    selectedProjectId: "",
    inTeam: false,
    scratch: false,
    tasks: [],
    briefs: {},
    lastFailure: null,
  });
  expect(blocked.hasBlocker).toBe(true);
  expect(blocked.firstBlocker?.id).toBe("git");
  expect(blocked.steps[1].status).toBe("error");
  expect(blocked.steps[2].status).toBe("pending");
  expect(blocked.completedCount).toBe(0);

  // 2) 前 3 步全部就绪，等待首条任务
  const ready = buildPilotFunnel({
    env: sampleEnv,
    envChecking: false,
    envError: null,
    discoveredAgents: mockState.discoveredAgents,
    agentsScanning: false,
    selectedAgentId: "codex",
    codexProbe: {
      found: true,
      binary_path: "/Users/alice/.npm/bin/codex",
      native: true,
      version: "0.35.0",
      app_server_ok: true,
      account_type: "chatgpt",
      plan_type: "plus",
      logged_in: true,
      error: null,
      elapsed_ms: 88,
    },
    agentProbe: null,
    agentProbing: false,
    projects: [],
    selectedProjectId: "",
    inTeam: false,
    scratch: true,
    tasks: [],
    briefs: {},
    lastFailure: null,
  });
  expect(ready.hasBlocker).toBe(false);
  expect(ready.allReadyToDispatch).toBe(true);
  expect(ready.firstTaskSucceeded).toBe(false);
  expect(ready.completedCount).toBe(3);

  // 3) 首次任务完成 -> 4/4
  const done = buildPilotFunnel({
    env: sampleEnv,
    envChecking: false,
    envError: null,
    discoveredAgents: mockState.discoveredAgents,
    agentsScanning: false,
    selectedAgentId: "codex",
    codexProbe: {
      found: true,
      binary_path: null,
      native: true,
      version: "0.35.0",
      app_server_ok: true,
      account_type: "chatgpt",
      plan_type: null,
      logged_in: true,
      error: null,
      elapsed_ms: 88,
    },
    agentProbe: null,
    agentProbing: false,
    projects: [],
    selectedProjectId: "",
    inTeam: false,
    scratch: true,
    tasks: [
      {
        id: "t1",
        space_id: "sp-local",
        project_id: null,
        title: "第一次派活",
        title_source: "auto",
        status: "done",
        scratch: true,
        pinned: false,
        archived_at: null,
        last_activity_at: 10,
        created_at: 1,
        updated_at: 10,
        rev: 1,
        origin_device: "dev-pilot",
      },
    ],
    briefs: {},
    lastFailure: null,
  });
  expect(done.firstTaskSucceeded).toBe(true);
  expect(done.completedCount).toBe(4);
});

test("脱敏诊断信息与 GitHub Issue 预填链接严格隐藏密钥、路径用户名与内网地址", () => {
  const dirty =
    "failed at /Users/secret_alice/code and C:\\Users\\bob\\repo with sk-proj-1234567890abcdef and https://admin:pass123@192.168.10.22:7878/api Bearer eyJhbGciOi.secret.sig";
  const cleaned = sanitizeDiagnosticText(dirty);
  expect(cleaned).not.toContain("secret_alice");
  expect(cleaned).not.toContain("bob");
  expect(cleaned).not.toContain("sk-proj-1234567890abcdef");
  expect(cleaned).not.toContain("pass123");
  expect(cleaned).not.toContain("192.168.10.22");
  expect(cleaned).not.toContain("eyJhbGciOi");

  const report = buildDiagnosticReport({
    appInfo: {
      version: "0.2.38",
      build_tag: "v0.2.38-v2-rust.abc1234",
      build_commit: "abc1234",
      device_id: "dev-pilot",
      data_dir: "/Users/secret_alice/Library/DevPulse",
      os: "macos",
      arch: "aarch64",
    },
    env: sampleEnv,
    discoveredAgents: mockState.discoveredAgents,
    selectedAgentId: "codex",
    hubSpaces: [{ space_id: "sp-team", team_id: "tm1", name: "机密业务团队", url: "http://10.8.8.8:7878", connected: true, user: null }],
    projectCount: 2,
    localProjectCount: 1,
    taskCount: 3,
    issueCategory: "onboarding",
    issueSummary: "在 /Users/secret_alice/work 启动报错",
    lastErrorRaw: dirty,
    lastErrorStage: "dispatch",
  });

  expect(report.markdown).toContain("v0.2.38-v2-rust.abc1234");
  expect(report.markdown).toContain("macOS (aarch64)");
  expect(report.markdown).toContain("Git 2.47.1");
  expect(report.markdown).not.toContain("secret_alice");
  expect(report.markdown).not.toContain("机密业务团队");
  expect(report.markdown).not.toContain("10.8.8.8");
  expect(report.markdown).not.toContain("sk-proj-");

  const { url } = buildGitHubIssueUrl(report, { title: "首装无法派活", category: "onboarding" });
  expect(url.startsWith("https://github.com/Timonx-xx/miaomo/issues/new?")).toBe(true);
  const parsed = new URL(url);
  expect(parsed.searchParams.get("title")).toBe("首装无法派活");
  expect(parsed.searchParams.get("labels")).toBe("bug");
  expect(parsed.searchParams.get("body")).toContain("v0.2.38-v2-rust.abc1234");
  expect(parsed.searchParams.get("body")).not.toContain("secret_alice");
});

test("PilotChecklist 在步骤阻断时展示人话排查与可点击操作按钮", async () => {
  const onAction = vi.fn();
  const funnel = buildPilotFunnel({
    env: sampleEnv,
    envChecking: false,
    envError: null,
    discoveredAgents: [{ ...mockState.discoveredAgents[0], found: true, enabled: false }],
    agentsScanning: false,
    selectedAgentId: "codex",
    codexProbe: null,
    agentProbe: null,
    agentProbing: false,
    projects: [],
    selectedProjectId: "",
    inTeam: false,
    scratch: false,
    tasks: [],
    briefs: {},
    lastFailure: null,
  });

  await act(async () => {
    root.render(<PilotChecklist funnel={funnel} onAction={onAction} />);
  });

  expect(container.textContent).toContain("首装就绪检查");
  expect(container.textContent).toContain("本机已找到 1 个 Agent，但尚未启用");

  const enableBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("一键启用"));
  expect(enableBtn).toBeTruthy();
  await act(async () => {
    enableBtn!.click();
  });
  expect(onAction).toHaveBeenCalledWith("enable_agents");
});

test("FeedbackDialog 支持一键复制脱敏诊断信息与打开预填版本环境的 GitHub Issue", async () => {
  const onClose = vi.fn();
  await act(async () => {
    root.render(
      <FeedbackDialog
        context={{ stage: "agent", category: "onboarding", errorRaw: "未找到 codex in /Users/alice/bin" }}
        onClose={onClose}
      />,
    );
  });

  expect(document.body.textContent).toContain("反馈与环境诊断");
  expect(document.body.textContent).toContain("v0.2.38-v2-rust.abc1234");
  expect(document.body.textContent).toContain("Git 2.47.1");

  const copyBtn = [...document.body.querySelectorAll("button")].find((b) => b.textContent?.includes("一键复制诊断信息"));
  expect(copyBtn).toBeTruthy();
  await act(async () => {
    copyBtn!.click();
  });
  expect(writeClipboard).toHaveBeenCalledTimes(1);
  const copiedText = (writeClipboard.mock.calls as unknown as [string][])[0][0];
  expect(copiedText).toContain("v0.2.38-v2-rust.abc1234");
  expect(copiedText).not.toContain("alice");

  const issueBtn = [...document.body.querySelectorAll("button")].find((b) => b.textContent?.includes("打开 GitHub Issue"));
  expect(issueBtn).toBeTruthy();
  await act(async () => {
    issueBtn!.click();
  });
  expect(openUrl).toHaveBeenCalledTimes(1);
  const issueUrl = String(vi.mocked(openUrl).mock.calls[0][0]);
  expect(issueUrl).toContain("https://github.com/Timonx-xx/miaomo/issues/new?");
  expect(decodeURIComponent(issueUrl)).toContain("macOS");
  expect(decodeURIComponent(issueUrl)).not.toContain("alice");
});

test("关于页提供一键复制诊断信息、打开预填 GitHub Issue 与重新检查首装环境", async () => {
  await act(async () => {
    root.render(<About onOpenStorage={vi.fn()} />);
  });

  expect(container.textContent).toContain("反馈与诊断");
  const copyBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("复制诊断信息"));
  const issueBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("打开 GitHub Issue"));
  const reopenBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("重新检查首装环境"));
  expect(copyBtn && issueBtn && reopenBtn).toBeTruthy();

  await act(async () => {
    copyBtn!.click();
  });
  expect(writeClipboard).toHaveBeenCalledTimes(1);

  await act(async () => {
    issueBtn!.click();
  });
  expect(openUrl).toHaveBeenCalledTimes(1);

  const onReopen = vi.fn();
  window.addEventListener("dp-onboarding-reopen", onReopen, { once: true });
  await act(async () => {
    reopenBtn!.click();
  });
  // 由 App 打开全屏引导，不再跳到新任务页
  expect(onReopen).toHaveBeenCalledTimes(1);
  expect(mockGo).not.toHaveBeenCalled();
});

test("NewTaskPage 首次派活因空 Git 仓库失败时展示持久人话提示并支持一键切换直接改项目目录", async () => {
  localStorage.setItem("dp.lastAgent", "codex");
  mockState.projects = [
    {
      id: "p1",
      space_id: "sp-local",
      name: "new-repo",
      remote_url: null,
      created_at: 1,
      updated_at: 1,
      rev: 1,
      local_path: "/Users/alice/new-repo",
    },
  ];
  mockApi.createTask.mockRejectedValueOnce("git worktree add 失败：fatal: invalid reference: HEAD");

  await act(async () => {
    root.render(<NewTaskPage initialProject="p1" initialPrompt="帮我初始化项目说明" />);
  });

  const sendBtn = container.querySelector<HTMLButtonElement>("button.send");
  expect(sendBtn).toBeTruthy();
  await act(async () => {
    sendBtn!.click();
  });

  expect(container.textContent).toContain("这个 Git 仓库还没有任何提交，无法创建隔离工作区");
  const switchBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("改用「直接改项目目录」"),
  );
  expect(switchBtn).toBeTruthy();
  await act(async () => {
    switchBtn!.click();
  });
  expect(mockToast).toHaveBeenCalledWith(
    "已切换为「直接改项目目录」",
    "现在可以重新发送任务",
    "info",
  );
});

test("Windows Git core.longpaths 未开启时首装漏斗与报错引擎提供一键开启引导，自动开启后直通就绪", () => {
  const errHint = humanizePilotError("error: unable to create file very/deep/path: Filename too long", "dispatch", {
    os: "windows",
  });
  expect(errHint.category).toBe("git_longpaths_disabled");
  expect(errHint.action).toBe("enable_git_longpaths");
  expect(errHint.command).toBe("git config --global core.longpaths true");

  const disabledFunnel = buildPilotFunnel({
    env: {
      ...sampleEnv,
      os: "windows",
      arch: "x86_64",
      git: {
        ...sampleEnv.git,
        longpaths_enabled: false,
        longpaths_state: "disabled",
      },
    },
    envChecking: false,
    envError: null,
    discoveredAgents: mockState.discoveredAgents,
    agentsScanning: false,
    selectedAgentId: "codex",
    codexProbe: {
      found: true,
      binary_path: "C:\\npm\\codex.cmd",
      native: true,
      version: "0.35.0",
      app_server_ok: true,
      account_type: "chatgpt",
      plan_type: "plus",
      logged_in: true,
      error: null,
      elapsed_ms: 80,
    },
    agentProbe: null,
    agentProbing: false,
    projects: [],
    selectedProjectId: "",
    inTeam: false,
    scratch: true,
    tasks: [],
    briefs: {},
    lastFailure: null,
  });
  const gitStepOff = disabledFunnel.steps.find((s) => s.id === "git")!;
  expect(gitStepOff.status).toBe("pending");
  expect(gitStepOff.primaryAction?.kind).toBe("enable_git_longpaths");
  expect(gitStepOff.hint?.command).toBe("git config --global core.longpaths true");

  const autoFunnel = buildPilotFunnel({
    env: {
      ...sampleEnv,
      os: "windows",
      arch: "x86_64",
      git: {
        ...sampleEnv.git,
        longpaths_enabled: true,
        longpaths_state: "auto_enabled",
      },
    },
    envChecking: false,
    envError: null,
    discoveredAgents: mockState.discoveredAgents,
    agentsScanning: false,
    selectedAgentId: "codex",
    codexProbe: {
      found: true,
      binary_path: "C:\\npm\\codex.cmd",
      native: true,
      version: "0.35.0",
      app_server_ok: true,
      account_type: "chatgpt",
      plan_type: "plus",
      logged_in: true,
      error: null,
      elapsed_ms: 80,
    },
    agentProbe: null,
    agentProbing: false,
    projects: [],
    selectedProjectId: "",
    inTeam: false,
    scratch: true,
    tasks: [],
    briefs: {},
    lastFailure: null,
  });
  const gitStepOn = autoFunnel.steps.find((s) => s.id === "git")!;
  expect(gitStepOn.status).toBe("done");
  expect(gitStepOn.detail).toContain("已自动开启长路径");
});
