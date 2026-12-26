// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { AgentProbe, AgentProbeStageEvent, EngineSettings } from "../src/api";
import { HumanErrorCard } from "../src/components/PilotChecklist";
import { setAllExpertFlags, setExpertFlag } from "../src/expertMode";
import { AgentsSection } from "../src/pages/AgentsSection";
import { humanizePilotError } from "../src/pilot";

const { mockApi, mockToast, mockGo, listeners, mockStoreState } = vi.hoisted(() => {
  const listeners = new Map<string, Set<(ev: { payload: any }) => void>>();
  return {
    listeners,
    mockToast: vi.fn(),
    mockGo: vi.fn(),
    mockApi: {
      agentProbe: vi.fn(),
      acpAdaptiveStatus: vi.fn(),
      acpResetAdaptiveDefaults: vi.fn(),
      openAgentProbeLogDir: vi.fn(),
      readAgentProbeLog: vi.fn(),
      agentSetupCommand: vi.fn().mockResolvedValue(null),
      agentProfileInspect: vi.fn().mockResolvedValue(null),
      agentModels: vi.fn().mockResolvedValue([]),
      agentsScan: vi.fn().mockResolvedValue([]),
      agentsCheckVersions: vi.fn().mockResolvedValue([]),
    },
    mockStoreState: {
      discoveredAgents: [
        {
          id: "antigravity",
          name: "Antigravity",
          vendor: "Google",
          driver: "acp",
          driver_label: "ACP 统一驱动",
          builtin: true,
          enabled: true,
          found: true,
          binary_path: "C:\\Users\\alice\\.local\\bin\\agy.exe",
          command: null,
          args: ["acp"],
          version: "1.6.4",
          install_hint: "安装 Antigravity CLI（agy）并加入 PATH",
          login_hint: "agy login",
          default_model: null,
          default_effort: null,
          custom_models: [],
        },
      ],
      agentVersions: { antigravity: { id: "antigravity", status: "up_to_date", current_version: "1.6.4" } },
      agentVersionsChecking: false,
      agentUpgrading: {},
      projects: [],
    } as any,
  };
});

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (event: string, cb: (ev: { payload: any }) => void) => {
    let set = listeners.get(event);
    if (!set) {
      set = new Set();
      listeners.set(event, set);
    }
    set.add(cb);
    return () => {
      set?.delete(cb);
    };
  }),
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
  useStore: (sel: (s: any) => any) => sel(mockStoreState),
  getState: () => mockStoreState,
  actions: {
    go: mockGo,
    scanAgents: vi.fn(async () => mockStoreState.discoveredAgents),
    checkAgentVersions: vi.fn(async () => {}),
    upgradeAgent: vi.fn(),
    patchDiscoveredAgentEnabled: vi.fn(),
    patchDiscoveredAgentConfig: vi.fn(),
    removeDiscoveredAgent: vi.fn(),
  },
  toast: mockToast,
  toastError: vi.fn(),
}));

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

function emitEvent(name: string, payload: AgentProbeStageEvent) {
  for (const cb of listeners.get(name) ?? []) {
    cb({ payload });
  }
}

let container: HTMLDivElement;
let root: Root;
const writeClipboard = vi.fn(() => Promise.resolve());

beforeEach(() => {
  localStorage.clear();
  setAllExpertFlags(false);
  listeners.clear();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText: writeClipboard },
  });
  mockApi.agentProbe.mockReset();
  mockApi.acpAdaptiveStatus.mockReset().mockResolvedValue({
    default_init_secs: 30,
    default_session_new_secs: 45,
    max_init_secs: 180,
    max_session_new_secs: 360,
    cold_idle_expiry_mins: 30,
    agents: [
      {
        agent_id: "antigravity",
        is_cold: false,
        success_count: 3,
        consecutive_timeouts: 0,
        last_init_ms: 1800,
        avg_init_ms: 1650,
        last_session_new_ms: 18200,
        avg_session_new_ms: 16400,
        current_init_budget_secs: 30,
        current_session_new_budget_secs: 56,
        adaptive_relaxed: true,
        cold_start_relaxed: false,
        last_success_ms: 1700000000000,
      },
    ],
  });
  mockApi.acpResetAdaptiveDefaults.mockReset().mockResolvedValue({
    default_init_secs: 30,
    default_session_new_secs: 45,
    max_init_secs: 180,
    max_session_new_secs: 360,
    cold_idle_expiry_mins: 30,
    agents: [],
  });
  mockApi.openAgentProbeLogDir.mockReset().mockResolvedValue("C:\\DevPulse\\logs");
  mockApi.readAgentProbeLog.mockReset().mockResolvedValue({
    log_path: "C:\\DevPulse\\logs\\agent-probe.log",
    logs_dir: "C:\\DevPulse\\logs",
    content: "=== agent=antigravity failed_stage=session_new ===",
  });
  mockToast.mockReset();
  mockGo.mockReset();
  writeClipboard.mockClear();
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
});

test("ACP session/new 超时后点击重新检测立即进入进行中、实时分阶段展示并在失败时给出可执行诊断", async () => {
  let resolveProbe!: (v: AgentProbe) => void;
  mockApi.agentProbe.mockImplementationOnce(
    () =>
      new Promise<AgentProbe>((resolve) => {
        resolveProbe = resolve;
      }),
  );

  const hint = humanizePilotError("等待 ACP session/new 响应超时", "dispatch", {
    os: "windows",
    agentName: "Antigravity",
    installHint: "安装 agy",
    loginHint: "agy login",
  });
  expect(hint.category).toBe("agent_timeout");
  expect(hint.action).toBe("recheck");

  await act(async () => {
    root.render(
      <HumanErrorCard
        agentId="antigravity"
        agentName="Antigravity"
        hint={hint}
        stage="dispatch"
        compact
      />,
    );
  });

  const recheckBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("重新检测"),
  ) as HTMLButtonElement;
  expect(recheckBtn).toBeTruthy();

  await act(async () => {
    recheckBtn.click();
  });

  // 点击立即进入进行中状态且展示三个阶段
  expect(recheckBtn.disabled).toBe(true);
  expect(container.textContent).toContain("正在检测 Antigravity");
  expect(container.textContent).toContain("进程启动");
  expect(container.textContent).toContain("ACP 握手");
  expect(container.textContent).toContain("session/new");
  expect(mockApi.agentProbe).toHaveBeenCalledTimes(1);

  const calledProbeId = mockApi.agentProbe.mock.calls[0][1]?.probeId as string;

  // 推送实时阶段推进事件：进程启动完成 → ACP 握手完成 → session/new 进行中
  await act(async () => {
    emitEvent("dp-agent-probe-stage", {
      probe_id: calledProbeId,
      agent_id: "antigravity",
      current_stage_id: "session_new",
      current_stage_label: "session/new",
      status: "running",
      elapsed_ms: 420,
      cold_start_relaxed: true,
      stages: [
        { id: "spawn", label: "进程启动", status: "ok", elapsed_ms: 15, detail: "进程已启动（已继承代理环境）" },
        { id: "handshake", label: "ACP 握手", status: "ok", elapsed_ms: 68, detail: "ACP v1" },
        { id: "session_new", label: "session/new", status: "running", detail: "等待 session/new 响应（超时 90s · 冷启动放宽）…" },
      ],
    });
  });

  expect(container.textContent).toContain("冷启动放宽");
  expect(container.textContent).toContain("ACP v1");

  // 结束为失败结果（包含可执行诊断）
  await act(async () => {
    resolveProbe({
      id: "antigravity",
      name: "Antigravity",
      driver: "acp",
      found: true,
      ok: false,
      state: "unavailable",
      binary_path: "C:\\Users\\alice\\.local\\bin\\agy.exe",
      version: "1.6.4",
      account_summary: null,
      protocol_info: "ACP v1",
      capabilities: ["会话续接"],
      error: "等待 ACP session/new 响应超时",
      elapsed_ms: 90120,
      failed_stage: "session_new",
      cold_start_relaxed: true,
      stages: [
        { id: "spawn", label: "进程启动", status: "ok", elapsed_ms: 15, detail: "进程已启动" },
        { id: "handshake", label: "ACP 握手", status: "ok", elapsed_ms: 68, detail: "ACP v1" },
        { id: "session_new", label: "session/new", status: "failed", elapsed_ms: 90030, detail: "等待 ACP session/new 响应超时" },
      ],
      diagnostics: {
        root_cause_kind: "proxy_or_network",
        root_cause_summary: "Antigravity 在「会话初始化（session/new）」阶段响应超时，且未检测到可用代理环境变量。",
        terminal_command: "agy login --status; agy acp",
        login_check: { status: "logged_in", summary: "已登录（Google OAuth）", command: "agy login" },
        proxy_check: {
          source: "none",
          inherited_into_child: false,
          summary: "未检测到 HTTP_PROXY / HTTPS_PROXY 或系统代理",
        },
        stderr_excerpt: "dial tcp daily-cloudcode-pa.googleapis.com:443: i/o timeout",
        log_file_path: "C:\\DevPulse\\logs\\agent-probe.log",
        suggestions: ["开启系统代理或配置 HTTPS_PROXY 后重试"],
      },
    });
  });

  expect(container.textContent).toContain("Antigravity 检测失败（卡在 session/new）");
  expect(container.textContent).toContain("90.1s");
  expect(container.textContent).toContain("agy login --status; agy acp");
  expect(container.textContent).toContain("已登录（Google OAuth）");
  expect(container.textContent).toContain("未检测到 HTTP_PROXY / HTTPS_PROXY 或系统代理");

  // 一键复制终端直跑命令
  const copyBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("一键复制"),
  );
  expect(copyBtn).toBeTruthy();
  await act(async () => {
    copyBtn!.click();
  });
  expect(writeClipboard).toHaveBeenCalledWith("agy login --status; agy acp");

  // 查看诊断日志 & 打开日志目录
  const viewLogBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("查看诊断日志"),
  );
  await act(async () => {
    viewLogBtn!.click();
  });
  expect(mockApi.readAgentProbeLog).toHaveBeenCalledTimes(1);
  expect(container.textContent).toContain("dial tcp daily-cloudcode-pa.googleapis.com:443: i/o timeout");

  const openDirBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("打开日志目录"),
  );
  await act(async () => {
    openDirBtn!.click();
  });
  expect(mockApi.openAgentProbeLogDir).toHaveBeenCalledTimes(1);

  // 点击「放宽超时重试」传入 relaxTimeout: true
  mockApi.agentProbe.mockResolvedValueOnce({
    id: "antigravity",
    name: "Antigravity",
    driver: "acp",
    found: true,
    ok: true,
    state: "ready",
    binary_path: "agy.exe",
    version: "1.6.4",
    account_summary: "Antigravity ACP Server · 已登录",
    protocol_info: "ACP v1",
    capabilities: ["会话续接"],
    error: null,
    elapsed_ms: 2540,
    cold_start_relaxed: true,
    stages: [
      { id: "spawn", label: "进程启动", status: "ok", elapsed_ms: 12 },
      { id: "handshake", label: "ACP 握手", status: "ok", elapsed_ms: 60 },
      { id: "session_new", label: "session/new", status: "ok", elapsed_ms: 2468, detail: "会话建立成功 · 发现 8 个模型" },
    ],
  });

  const relaxBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("放宽超时重试"),
  );
  expect(relaxBtn).toBeTruthy();
  await act(async () => {
    relaxBtn!.click();
  });

  expect(mockApi.agentProbe).toHaveBeenLastCalledWith(
    "antigravity",
    expect.objectContaining({ relaxTimeout: true }),
  );
  expect(container.textContent).toContain("Antigravity 检测通过");
  expect(container.textContent).toContain("2.5s");
});

test("检测通过时支持一键触发重试本回合，设置页收敛为人话说明与恢复默认并将专业信息隐藏进专家模式", async () => {
  const onRetryDispatch = vi.fn();
  mockApi.agentProbe.mockResolvedValueOnce({
    id: "antigravity",
    name: "Antigravity",
    driver: "acp",
    found: true,
    ok: true,
    state: "ready",
    binary_path: "agy",
    version: "1.6.4",
    account_summary: "已登录",
    protocol_info: "ACP v1",
    capabilities: [],
    error: null,
    elapsed_ms: 1320,
    stages: [
      { id: "spawn", label: "进程启动", status: "ok", elapsed_ms: 10 },
      { id: "handshake", label: "ACP 握手", status: "ok", elapsed_ms: 40 },
      { id: "session_new", label: "session/new", status: "ok", elapsed_ms: 1270 },
    ],
  });

  const hint = humanizePilotError("等待 ACP session/new 响应超时", "dispatch", {
    agentName: "Antigravity",
  });
  await act(async () => {
    root.render(
      <HumanErrorCard
        agentId="antigravity"
        agentName="Antigravity"
        hint={hint}
        stage="dispatch"
        onRetryDispatch={onRetryDispatch}
      />,
    );
  });

  const recheckBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("重新检测"),
  );
  await act(async () => {
    recheckBtn!.click();
  });

  const retryTurnBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("重试本回合"),
  );
  expect(retryTurnBtn).toBeTruthy();
  await act(async () => {
    retryTurnBtn!.click();
  });
  expect(onRetryDispatch).toHaveBeenCalledTimes(1);

  // 验证普通设置：只留人话说明 + 恢复默认 + 专家模式开关，默认隐藏专业信息且不提供调秒数控件
  const save = vi.fn();
  const baseSettings: EngineSettings = {
    mode: "auto",
    default_agent: "antigravity",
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
    acp_init_timeout_secs: 30,
    acp_session_new_timeout_secs: 45,
    acp_cold_start_relax: true,
    expert_mode: false,
  };

  await act(async () => {
    root.render(<AgentsSection s={baseSettings} save={save} />);
  });

  // 默认专家项 acpTimeout 关闭：只留一句人话说明 + 恢复默认，隐藏所有专业参数且无调秒输入框
  expect(container.textContent).toContain("启动与连接");
  expect(container.textContent).toContain("首次启动或电脑较忙时会自动多等一会儿");
  expect(container.textContent).toContain("恢复默认");
  expect(container.textContent).not.toContain("ACP 握手超时（initialize）");
  expect(container.textContent).not.toContain("会话创建超时（session/new）");
  expect(container.textContent).not.toContain("自适应启动档案（只读）");
  expect(container.querySelector('input[type="number"]')).toBeNull();

  // 点击「恢复默认」调用后端重置并归位遗留设置字段
  const resetBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("恢复默认"),
  );
  expect(resetBtn).toBeTruthy();
  await act(async () => {
    resetBtn!.click();
  });
  expect(mockApi.acpResetAdaptiveDefaults).toHaveBeenCalledTimes(1);
  expect(save).toHaveBeenCalledWith(
    expect.objectContaining({
      acp_init_timeout_secs: 30,
      acp_session_new_timeout_secs: 45,
      acp_cold_start_relax: true,
    }),
  );

  // 通过全站专家模式开关开启 acpTimeout：展示只读自适应启动档案与诊断日志，但绝不提供调秒输入框
  await act(async () => {
    setExpertFlag("acpTimeout", true);
  });
  expect(mockApi.acpAdaptiveStatus).toHaveBeenCalledTimes(1);
  expect(container.textContent).toContain("自适应启动档案（只读）");
  expect(container.textContent).toContain("按历史耗时放宽");
  expect(container.textContent).toContain("打开日志目录");
  expect(container.querySelector('input[type="number"]')).toBeNull();

  // 点击「收起专家视图」重新隐藏专业档案
  const collapseBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("收起专家视图"),
  );
  expect(collapseBtn).toBeTruthy();
  await act(async () => {
    collapseBtn!.click();
  });
  expect(container.textContent).not.toContain("自适应启动档案（只读）");
});
