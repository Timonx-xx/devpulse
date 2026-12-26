// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { openPath, openUrl } from "@tauri-apps/plugin-opener";
import type { DiagnosticSnapshot, PilotEnvCheck } from "../src/api";
import {
  buildFullDiagnosticReport,
  cacheBootAppMeta,
  clearClientDiagnosticEventsForTest,
  hasSensitiveDiagnosticContent,
  recordClientDiagnosticEvent,
  sanitizeDiagnosticText,
} from "../src/diagnostics";
import { FeedbackDialog } from "../src/components/FeedbackDialog";
import { ErrorBoundary } from "../src/components/ErrorBoundary";
import { About } from "../src/pages/SettingsPage";

const { mockApi, mockState, mockToast, mockToastError } = vi.hoisted(() => {
  const state: any = {
    tasks: [
      {
        id: "task-019abcdef",
        space_id: "sp-team-1",
        project_id: "p1",
        title: "修复飞书回调超时",
        title_source: "auto",
        status: "attention",
        scratch: false,
        pinned: false,
        archived_at: null,
        last_activity_at: 1700000005000,
        created_at: 1700000000000,
        updated_at: 1700000005000,
        rev: 2,
        origin_device: "dev-mac",
      },
    ],
    briefs: {},
    settings: null,
    agents: [],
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
        binary_path: "/Users/secretuser/.npm/bin/codex",
        command: null,
        args: [],
        version: "0.38.0",
        install_hint: "npm i -g @openai/codex",
        login_hint: "codex login",
        default_model: "gpt-5.4",
        default_effort: "high",
        custom_models: [],
      },
    ],
    spaces: [
      { id: "sp-local", kind: "local", name: "个人空间", hub_url: null, created_at: 1, updated_at: 1, rev: 1 },
      { id: "sp-team-1", kind: "team", name: "研发中心", hub_url: "https://hub.corp.internal:7878", created_at: 1, updated_at: 1, rev: 1 },
    ],
    hubSpaces: [
      {
        space_id: "sp-team-1",
        team_id: "tm-1",
        name: "研发中心",
        url: "https://hub.corp.internal:7878",
        connected: true,
        user: null,
      },
    ],
    activeSpaceId: "sp-team-1",
    projects: [{ id: "p1", space_id: "sp-team-1", name: "devpulse", local_path: "/Users/secretuser/devpulse" }],
    view: { kind: "task", id: "task-019abcdef" },
    details: {},
    live: {},
    unread: {},
    pendingApprovals: new Set(),
    toasts: [],
    engineMessage: null,
    feishuMentions: [],
  };

  return {
    mockState: state,
    mockToast: vi.fn(),
    mockToastError: vi.fn(),
    mockApi: {
      appInfo: vi.fn(),
      updateConfig: vi.fn(),
      pilotEnvCheck: vi.fn(),
      collectDiagnosticsSnapshot: vi.fn(),
      diagnosticsRecordClientEvent: vi.fn().mockResolvedValue(undefined),
      exportDiagnosticsBundle: vi.fn(),
      exportDiagnostics: vi.fn(),
    },
  };
});

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(),
}));
vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn(() => Promise.resolve()),
  openPath: vi.fn(() => Promise.resolve()),
}));
vi.mock("../src/api", async (orig) => {
  const actual = await orig<typeof import("../src/api")>();
  return { ...actual, api: mockApi };
});
vi.mock("../src/store", () => ({
  useStore: (sel: (s: any) => any) => sel(mockState),
  getState: () => mockState,
  activeSpaceOf: (s: any) => s.spaces.find((x: any) => x.id === s.activeSpaceId) ?? s.spaces[0],
  actions: {
    go: vi.fn(),
    checkUpdate: vi.fn(() => Promise.resolve(null)),
    installUpdate: vi.fn(() => Promise.resolve()),
  },
  toast: mockToast,
  toastError: mockToastError,
}));

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const sampleEnv: PilotEnvCheck = {
  app_version: "0.2.77",
  build_tag: "v0.2.77",
  build_commit: "a8f93ed",
  os: "windows",
  arch: "x86_64",
  git: { found: true, ok: true, version: "2.47.1", raw_output: "git version 2.47.1", error: null },
  data_dir_on_c_drive: false,
  data_dir_source: "custom",
};

const sampleSnapshot: DiagnosticSnapshot = {
  format: 2,
  collected_at_ms: 1700000100000,
  app: {
    version: "0.2.77",
    build_tag: "v0.2.77",
    build_commit: "a8f93ed",
    os: "windows",
    arch: "x86_64",
    schema_version: 16,
    protocol_version: 2,
    device_id: "dev-win-01",
  },
  active_context: {
    task_id: "task-019abcdef",
    task_status: "attention",
    task_scratch: false,
    space_id: "sp-team-1",
    space_kind: "team",
    session_id: "sess-019fedcba",
    session_status: "idle",
    engine: "codex",
    engine_thread_id: "thr_998877",
    workspace_mode: "worktree",
    turn_id: "turn-019112233",
    turn_ordinal: 2,
    turn_status: "failed",
    failure_kind: "boot_failed",
    failure_message: "thread/start 超时（45s）",
    model: "gpt-5.4",
    effort: "high",
    recent_turns: [
      {
        turn_id: "turn-019112233",
        ordinal: 2,
        intent: "start",
        status: "failed",
        model: "gpt-5.4",
        effort: "high",
        failure_kind: "boot_failed",
        failure_message: "thread/start 超时（45s）",
        started_at: 1700000050000,
        ended_at: 1700000095000,
      },
    ],
  },
  agents: {
    default_agent: "codex",
    default_model: "gpt-5.4",
    default_effort: "high",
    runtime_mode: "auto",
    installed_count: 1,
    enabled_count: 1,
    items: [
      {
        id: "codex",
        name: "Codex",
        driver: "原生 Codex App-Server",
        found: true,
        enabled: true,
        version: "0.38.0",
        default_model: "gpt-5.4",
      },
    ],
  },
  config_check: {
    git_ok: true,
    git_version: "2.47.1",
    git_error: null,
    codex_config_status: "wrong_bool",
    codex_config_exists: true,
    codex_config_issue_keys: ["mcp_servers.demo.enabled"],
    codex_config_can_auto_repair: true,
    codex_config_summary: "检测到布尔类型配置异常",
    data_dir_source: "custom",
    data_dir_on_c_drive: false,
    exec_dir_separate: true,
    should_prompt_location: false,
    hub_migration_pending: false,
  },
  hubs: [
    {
      space_id: "sp-team-1",
      team_name: "研发中心",
      url_masked: "https://<hub-host>",
      connected: true,
      reachable: true,
      latency_ms: 24,
      version: "0.2.77",
      commit: "a8f93ed1234",
      schema: 9,
      protocol_ok: true,
      protocol_error: null,
      initialized: true,
      closed: false,
      migration_status: "active",
      features: ["store", "feishu_intake_mapping"],
      health_error: null,
      stream_mode: "sse",
      stream_connected: true,
      stream_last_seq: 188,
      stream_error: null,
    },
  ],
  feishu: {
    personal_bot: {
      configured: false,
      enabled: false,
      brand: "feishu",
      state: "disabled",
      stage: null,
      last_attempt_at: null,
      connected_at: null,
      last_error: null,
      last_error_code: null,
      next_retry_at: null,
      reconnects: 0,
      events_received: 0,
    },
    personal_docs: {
      configured: true,
      oauth_bound: true,
      poll_enabled: true,
      poll_interval_secs: 300,
      binding_count: 2,
    },
    hub_bots: [
      {
        space_id: "sp-team-1",
        team_name: "研发中心",
        configured: true,
        enabled: true,
        brand: "feishu",
        state: "connected",
        stage: null,
        last_attempt_at: 1700000010000,
        connected_at: 1700000012000,
        last_error: null,
        last_error_code: null,
        next_retry_at: null,
        reconnects: 1,
        events_received: 15,
        probe_error: null,
      },
    ],
  },
  raw_errors: [
    {
      source: "turn:turn-019112233",
      message: "thread/start 超时（45s）",
      ts_ms: 1700000095000,
    },
  ],
  recent_transitions: [
    {
      ts_ms: 1700000050000,
      entity: "turn",
      entity_id: "turn-019112233",
      from_status: "queued",
      to_status: "running",
      detail: "task=task-019abcd #2 intent=start",
    },
    {
      ts_ms: 1700000095000,
      entity: "turn",
      entity_id: "turn-019112233",
      from_status: "running",
      to_status: "failed",
      detail: "kind=boot_failed",
    },
  ],
  log_tail: [
    {
      ts_ms: 1700000095000,
      level: "error",
      source: "engine",
      message: "turn turn-0191122 failed: thread/start timeout",
    },
  ],
};

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
const writeClipboard = vi.fn(() => Promise.resolve());

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  localStorage.clear();
  clearClientDiagnosticEventsForTest();
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText: writeClipboard },
  });
  mockApi.appInfo.mockResolvedValue({
    version: "0.2.77",
    build_tag: "v0.2.77",
    build_commit: "a8f93ed",
    device_id: "dev-win-01",
    data_dir: "D:\\DevPulseData",
    os: "windows",
    arch: "x86_64",
  });
  mockApi.updateConfig.mockResolvedValue({
    repo: "Timonx-xx/devpulse",
    default_repo: "Timonx-xx/devpulse",
    include_prerelease: false,
    auto_check: true,
    check_interval_hours: 6,
    dismissed_tag: null,
    manual_download_url: "https://github.com/Timonx-xx/devpulse/releases/latest",
  });
  mockApi.pilotEnvCheck.mockResolvedValue(sampleEnv);
  mockApi.collectDiagnosticsSnapshot.mockResolvedValue(sampleSnapshot);
  mockApi.exportDiagnosticsBundle.mockResolvedValue({
    path: "D:\\Downloads\\devpulse-diagnostics-1700000100000.json",
    dir: "D:\\Downloads",
    bytes: 4096,
    format: "json",
  });
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

test("前端脱敏引擎严格清除密钥、令牌、JWT、飞书凭据、路径用户名与内网地址", () => {
  const dirty = [
    "Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.sig1234567890",
    "sk-ant-secret1234567890 dph_token987654321 cli_a1b2c3d4e5f60708 t-g1234567890abcdef",
    "app_secret=myTopSecretVal https://admin:pass@10.20.30.40:7878/ws?ticket=tk9999",
    "http://hub.corp.internal:7878/api http://my-hub:7878/api [fe80::1]:7878 172.20.1.9 100.64.2.3",
    "/Users/alice/code /home/bob/work C:\\Users\\charlie\\repo \\\\filesrv01\\share",
    "-----BEGIN PRIVATE KEY-----\nSECRET_LINE\n-----END PRIVATE KEY-----",
  ].join("\n");

  const clean = sanitizeDiagnosticText(dirty);
  for (const leaked of [
    "eyJhbGci",
    "sk-ant-secret",
    "dph_token",
    "cli_a1b2c3d4",
    "t-g1234567890",
    "myTopSecretVal",
    "admin:pass",
    "10.20.30.40",
    "tk9999",
    "hub.corp.internal",
    "my-hub",
    "fe80::1",
    "172.20.1.9",
    "100.64.2.3",
    "alice",
    "bob",
    "charlie",
    "filesrv01",
    "SECRET_LINE",
  ]) {
    expect(clean).not.toContain(leaked);
  }
  expect(clean).toContain("~/code");
  expect(clean).toContain("~/work");
  expect(clean).toContain("%USERPROFILE%\\repo");
  expect(clean).toContain("<private-ip>");
  expect(clean).toContain("<private-host>");
  expect(clean).toContain("<private-ipv6>");
  expect(hasSensitiveDiagnosticContent("在 /Users/alice/app 报错")).toBe(true);
  expect(hasSensitiveDiagnosticContent("在 ~/app 报错")).toBe(false);
});

test("buildFullDiagnosticReport 输出包含全部 10 项关键调试信息的结构化 Markdown", () => {
  recordClientDiagnosticEvent("error", "ui", "提交失败 http://192.168.1.88:7878");
  const report = buildFullDiagnosticReport({
    snapshot: sampleSnapshot,
    appInfo: null,
    env: sampleEnv,
    discoveredAgents: mockState.discoveredAgents,
    hubSpaces: mockState.hubSpaces,
    projectCount: 3,
    localProjectCount: 2,
    taskCount: 8,
    feedback: {
      category: "dispatch",
      title: "飞书认领后启动超时",
      phenomenon: "点认领后 45 秒报错",
      expected: "正常开始流式输出",
      reproSteps: "1. 飞书点认领\n2. 桌面端观察任务页",
    },
  });

  const md = report.markdown;
  expect(md).toContain("v0.2.77");
  expect(md).toContain("a8f93ed");
  expect(md).toContain("Windows (x86_64)");
  expect(md).toContain("codex");
  expect(md).toContain("gpt-5.4");
  expect(md).toContain("task-019abcdef");
  expect(md).toContain("sess-019fedcba");
  expect(md).toContain("thread/start 超时（45s）");
  expect(md).toContain("mcp_servers.demo.enabled");
  expect(md).toContain("Schema v9");
  expect(md).toContain("SSE流=sse(connected) seq=188");
  expect(md).toContain("团队 Hub 飞书机器人（研发中心）");
  expect(md).toContain("已连接");
  expect(md).toContain("queued → running");
  expect(md).toContain("running → failed");
  expect(md).toContain("turn turn-0191122 failed: thread/start timeout");
  expect(md).toContain("提交失败 http://<private-ip>");
  expect(md).not.toContain("192.168.1.88");
  expect(md).toContain("点认领后 45 秒报错");
  expect(md).toContain("正常开始流式输出");
  expect(md).toContain("1. 飞书点认领");
});

test("FeedbackDialog 支持三段反馈填写、预览实时编辑、敏感内容自动打码复制及导出诊断包", async () => {
  const onClose = vi.fn();
  await act(async () => {
    root.render(
      <FeedbackDialog
        context={{ taskId: "task-019abcdef", stage: "dispatch", category: "dispatch" }}
        onClose={onClose}
      />,
    );
  });

  expect(mockApi.collectDiagnosticsSnapshot).toHaveBeenCalled();
  expect(document.body.textContent).toContain("Hub v0.2.77");
  expect(document.body.textContent).toContain("飞书已连接");
  expect(document.body.textContent).toContain("Codex 配置异常");

  // 填写现象/期望/复现步骤
  const textareas = [...document.body.querySelectorAll("textarea")];
  const editor = document.body.querySelector<HTMLTextAreaElement>('textarea[aria-label="诊断信息预览与编辑"]');
  expect(editor).toBeTruthy();
  expect(editor!.value).toContain("task-019abcdef");
  expect(editor!.value).toContain("sess-019fedcba");

  // 手动编辑预览并故意掺入敏感路径与 Bearer Token
  const nativeSetter = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, "value")!.set!;
  await act(async () => {
    nativeSetter.call(editor, `${editor!.value}\n补充：/Users/john/secret Bearer mySecretToken998877`);
    editor!.dispatchEvent(new Event("input", { bubbles: true }));
    editor!.dispatchEvent(new Event("change", { bubbles: true }));
  });
  expect(document.body.textContent).toContain("已手动编辑");
  expect(document.body.textContent).toContain("含疑似敏感信息");

  // 一键复制自动二次脱敏
  const copyBtn = [...document.body.querySelectorAll("button")].find((b) => b.textContent?.includes("一键复制诊断信息"));
  expect(copyBtn).toBeTruthy();
  await act(async () => {
    copyBtn!.click();
  });
  expect(writeClipboard).toHaveBeenCalledTimes(1);
  const copied = (writeClipboard.mock.calls as unknown as [string][])[0][0];
  expect(copied).toContain("补充：~/secret Bearer [REDACTED]");
  expect(copied).not.toContain("john");
  expect(copied).not.toContain("mySecretToken998877");

  // 导出诊断包文件并可点击打开目录
  const exportBtn = [...document.body.querySelectorAll("button")].find((b) => b.textContent?.includes("导出诊断包文件"));
  expect(exportBtn).toBeTruthy();
  await act(async () => {
    exportBtn!.click();
  });
  expect(mockApi.exportDiagnosticsBundle).toHaveBeenCalledTimes(1);
  expect(document.body.textContent).toContain("devpulse-diagnostics-1700000100000.json");

  const openDirBtn = [...document.body.querySelectorAll("button")].find((b) => b.textContent?.includes("打开所在目录"));
  expect(openDirBtn).toBeTruthy();
  await act(async () => {
    openDirBtn!.click();
  });
  expect(openPath).toHaveBeenCalledWith("D:\\Downloads");

  // 验证编辑态可恢复自动生成
  const resetBtn = [...document.body.querySelectorAll("button")].find((b) => b.textContent?.includes("恢复自动生成"));
  expect(resetBtn).toBeTruthy();
  await act(async () => {
    resetBtn!.click();
  });
  expect(document.body.textContent).not.toContain("已手动编辑");
  expect(textareas.length).toBeGreaterThanOrEqual(4);
});

test("ErrorBoundary 崩溃兜底页使用脱敏 Markdown 复制并通过 Tauri openUrl 打开反馈页", async () => {
  cacheBootAppMeta({
    version: "0.2.77",
    build_tag: "v0.2.77",
    build_commit: "a8f93ed",
    device_id: "dev-1",
    data_dir: "/Users/alice/dp",
    os: "macos",
    arch: "aarch64",
  });

  const consoleSpy = vi.spyOn(console, "error").mockImplementation(() => {});
  function Boom(): never {
    throw new Error("boom at /Users/alice/app Bearer secretCrashTok12345 on 10.1.2.3:7878");
  }

  await act(async () => {
    root.render(
      <ErrorBoundary>
        <Boom />
      </ErrorBoundary>,
    );
  });
  consoleSpy.mockRestore();

  expect(container.textContent).toContain("启动兜底保护");
  expect(container.textContent).not.toContain("alice");
  expect(container.textContent).not.toContain("secretCrashTok12345");
  expect(container.textContent).not.toContain("10.1.2.3");

  const copyBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("复制脱敏诊断信息"));
  expect(copyBtn).toBeTruthy();
  await act(async () => {
    copyBtn!.click();
  });
  expect(writeClipboard).toHaveBeenCalledTimes(1);
  const copied = (writeClipboard.mock.calls as unknown as [string][])[0][0];
  expect(copied).toContain("v0.2.77");
  expect(copied).toContain("a8f93ed");
  expect(copied).toContain("macOS (aarch64)");
  expect(copied).not.toContain("alice");
  expect(copied).not.toContain("secretCrashTok12345");
  expect(copied).not.toContain("10.1.2.3");

  const issueBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("提交 GitHub 反馈"));
  expect(issueBtn).toBeTruthy();
  await act(async () => {
    issueBtn!.click();
  });
  expect(openUrl).toHaveBeenCalledTimes(1);
  const issueUrl = String(vi.mocked(openUrl).mock.calls[0][0]);
  expect(issueUrl).toContain("https://github.com/Timonx-xx/devpulse/issues/new?");
  expect(decodeURIComponent(issueUrl)).not.toContain("alice");
});

test("关于页反馈与诊断区采用分行响应式布局并合并重复的诊断包导出入口", async () => {
  await act(async () => {
    root.render(<About onOpenStorage={vi.fn()} />);
  });

  // 1. 反馈与诊断操作行使用 stack 分行布局，按钮包裹在可换行的 .about-diag-actions 容器中
  const diagRow = [...container.querySelectorAll(".fr")].find((el) =>
    el.textContent?.includes("遇到问题或建议"),
  );
  expect(diagRow).toBeTruthy();
  expect(diagRow!.classList.contains("stack")).toBe(true);
  const actionWrap = diagRow!.querySelector(".about-diag-actions");
  expect(actionWrap).toBeTruthy();
  expect(actionWrap!.querySelectorAll("button")).toHaveLength(4);

  // 2. 整个关于页仅保留一处诊断包导出入口，本机信息卡片不再出现重复的「诊断包」行
  const exportButtons = [...container.querySelectorAll("button")].filter((b) =>
    b.textContent?.includes("诊断包"),
  );
  expect(exportButtons).toHaveLength(1);
  expect(exportButtons[0].textContent).toContain("导出脱敏诊断包");

  const localInfoGroup = [...container.querySelectorAll("section.fg")].find((sec) =>
    sec.querySelector("h3")?.textContent?.trim() === "本机信息",
  );
  expect(localInfoGroup).toBeTruthy();
  expect(localInfoGroup!.textContent).not.toContain("导出脱敏诊断包");
  expect(localInfoGroup!.textContent).not.toContain("导出诊断包");
  expect(localInfoGroup!.textContent).toContain("数据目录");
  expect(localInfoGroup!.textContent).toContain("设备 ID");

  // 3. 点击合并后的唯一导出入口正常触发诊断包导出
  await act(async () => {
    exportButtons[0].click();
    await Promise.resolve();
  });
  expect(mockApi.exportDiagnosticsBundle).toHaveBeenCalledTimes(1);
});

test("WebView2 剪贴板 API 拒绝写入时自动回退原生 copyToClipboard 命令并成功复制", async () => {
  const nativeCopy = vi.fn(() => Promise.resolve());
  (mockApi as Record<string, unknown>).copyToClipboard = nativeCopy;
  writeClipboard.mockRejectedValueOnce(new Error("NotAllowedError: Document is not focused."));

  const { copyTextToClipboard } = await import("../src/diagnostics");
  const ok = await copyTextToClipboard("# DevPulse 诊断摘要");
  expect(ok).toBe(true);
  expect(nativeCopy).toHaveBeenCalledWith("# DevPulse 诊断摘要");
  delete (mockApi as Record<string, unknown>).copyToClipboard;
});
