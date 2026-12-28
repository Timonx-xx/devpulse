// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

vi.mock("@tauri-apps/plugin-opener", () => ({
  openPath: vi.fn(async () => {}),
  openUrl: vi.fn(async () => {}),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
}));

vi.mock("../src/store", () => ({
  actions: {
    go: vi.fn(),
    scanAgents: vi.fn(async () => []),
    selectSpace: vi.fn(),
    enterNewTeamConnect: vi.fn(),
  },
  activeTeamOf: () => null,
  toast: vi.fn(),
  toastError: vi.fn(),
  useStore: (sel: (s: any) => any) =>
    sel({
      agents: [{ id: "codex", name: "Codex", enabled: true }],
      discoveredAgents: [{ id: "codex", name: "Codex", found: true, version: "0.118.0", install_hint: "npm i -g @openai/codex", login_hint: "codex login" }],
    }),
}));

vi.mock("../src/api", () => ({
  api: {
    envSelfCheck: vi.fn(),
    gitEnableLongpaths: vi.fn(),
    codexProbe: vi.fn(),
    agentProbe: vi.fn(),
    agentConnectivityTest: vi.fn(),
    codexConfigDiagnose: vi.fn(),
    codexConfigRepair: vi.fn(),
    agentSetupCommand: vi.fn(async () => "codex login"),
    agentSetupRun: vi.fn(async () => {}),
    hub: vi.fn(),
  },
  errText: String,
}));

import { api } from "../src/api";
import { EnvCheckPage } from "../src/pages/EnvCheckPage";

let container: HTMLDivElement;
let root: Root;

const flush = () =>
  act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

test("环境自检中心一页展示五大配置状态并支持 5 秒 AI 连通实测成功回执", async () => {
  vi.mocked(api.envSelfCheck).mockResolvedValue({
    checked_at: Date.now(),
    app_version: "0.2.78",
    os: "macos",
    arch: "aarch64",
    git: { ok: true, found: true, version: "2.49.0", raw_output: "git version 2.49.0", error: null },
    default_agent: "codex",
    default_model: "gpt-5.4",
    default_effort: "medium",
    codex_config: { config_path: "/home/.codex/config.toml", config_dir: "/home/.codex", exists: true, status: "ok", issue_keys: [], can_auto_repair: false, summary: "正常" },
    data_dir: "/data/devpulse",
    exec_dir: "/data/devpulse",
    data_dir_on_c_drive: false,
    directories: [
      { id: "data_dir", label: "数据目录", path: "/data/devpulse", exists: true, readable: true, writable: true, ok: true, warning: null, fix_hint: null },
    ],
    feishu_local: {
      bot_enabled: true,
      bot_configured: true,
      bot_state: "connected",
      bot_name: "个人派活助手",
      bot_owner_name: "张三",
      bot_reason: null,
      doc_configured: true,
      doc_oauth_bound: true,
    },
    hub_spaces: [],
  });
  vi.mocked(api.codexProbe).mockResolvedValue({
    state: "ready",
    found: true,
    binary_path: "/usr/local/bin/codex",
    native: true,
    version: "0.118.0",
    app_server_ok: true,
    account_type: "chatgpt",
    plan_type: "pro",
    logged_in: true,
    error: null,
    elapsed_ms: 120,
  });
  vi.mocked(api.agentConnectivityTest).mockResolvedValue({
    ok: true,
    agent_id: "codex",
    agent_name: "Codex",
    model: "gpt-5.4",
    elapsed_ms: 1340,
    timed_out: false,
    reply_preview: "OK",
    mode: "live_turn",
    summary: "AI 连通正常（响应 1.3s）",
    error: null,
    fix_hint: null,
    fix_action: null,
    checked_at: Date.now(),
  });

  await act(async () => {
    root.render(<EnvCheckPage onNavigatePane={vi.fn()} />);
  });
  await flush();

  expect(container.textContent).toContain("5 / 5 项正常");
  expect(container.textContent).toContain("Codex 已登录就绪");
  expect(container.textContent).toContain("gpt-5.4");
  expect(container.textContent).toContain("单人本机模式（无需 Hub）");
  expect(container.textContent).toContain("个人飞书机器人已连接（个人派活助手）");
  expect(container.textContent).toContain("可读写");

  // 触发 5 秒 AI 连通实测
  const pingBtn = container.querySelector('[data-testid="ec-ping-btn"]') as HTMLButtonElement;
  await act(async () => pingBtn.click());
  await flush();

  expect(api.agentConnectivityTest).toHaveBeenCalledWith(expect.objectContaining({ agentId: "codex", timeoutMs: 5000 }));
  const receipt = container.querySelector('[data-testid="ec-ping-receipt"]');
  expect(receipt).not.toBeNull();
  expect(receipt!.textContent).toContain("AI 连通正常（响应 1.3s）");
  expect(receipt!.textContent).toContain("OK");

  // 超时后提供「延长至 60 秒复测」按钮并以 timeoutMs=60000 重测（Carbon #6 / Opus C3）
  const previous = await vi.mocked(api.agentConnectivityTest).mock.results[0].value;
  vi.mocked(api.agentConnectivityTest).mockResolvedValueOnce({
    ...previous,
    ok: false,
    timed_out: true,
    summary: "超过 5 秒未收到回复",
    reply_preview: null,
  });
  await act(async () => pingBtn.click());
  await flush();
  const retry = Array.from(container.querySelectorAll("button")).find((b) => b.textContent === "延长至 60 秒复测");
  expect(retry).toBeDefined();
  await act(async () => retry!.click());
  await flush();
  expect(api.agentConnectivityTest).toHaveBeenLastCalledWith(expect.objectContaining({ timeoutMs: 60000 }));
  expect(container.textContent).toContain("已通过 60 秒实测");

  // 若回退为 rpc_handshake（未发模型请求），必须如实标示，不得伪装为模型实测通过
  vi.mocked(api.agentConnectivityTest).mockResolvedValueOnce({
    ...previous,
    ok: true,
    mode: "rpc_handshake",
    summary: "仅本地协议握手通过（0.4s · 未发模型请求）",
    reply_preview: "ACP Handshake",
    elapsed_ms: 400,
  });
  await act(async () => pingBtn.click());
  await flush();
  expect(container.textContent).toContain("未发云端模型请求");
  expect(container.textContent).not.toContain("已通过 5 秒实测");
});

test("环境自检中心在每项配置失败时清晰给出修复指引与一键修复按钮", async () => {
  vi.mocked(api.envSelfCheck).mockResolvedValue({
    checked_at: Date.now(),
    app_version: "0.2.78",
    os: "macos",
    arch: "aarch64",
    git: { ok: false, found: false, version: null, raw_output: null, error: "git not found" },
    default_agent: "codex",
    default_model: null,
    default_effort: null,
    codex_config: {
      config_path: "/home/.codex/config.toml",
      config_dir: "/home/.codex",
      exists: true,
      status: "wrong_bool",
      issue_keys: ["features.multi_agent"],
      can_auto_repair: false,
      can_choose_repair: true,
      summary: "检测到开关 `features.multi_agent`（第 18 行）被写成了表（map）",
      error_line: 18,
      error_key_path: "features.multi_agent",
      issues: [
        {
          key_path: "features.multi_agent",
          actual_type: "table",
          actual_type_label: "表（map）",
          line: 18,
          end_line: 18,
          column: 1,
          inferred_value: null,
          reason: "开关 `features.multi_agent`（第 18 行）被写成了空表（`{}`），无法自动推断开启或关闭，请直接选择设为 `true` 或 `false`。",
          context_lines: [
            { line_no: 17, text: "[features]", is_error_line: false },
            { line_no: 18, text: "multi_agent = {}", is_error_line: true },
          ],
        },
      ],
      context_lines: [
        { line_no: 17, text: "[features]", is_error_line: false },
        { line_no: 18, text: "multi_agent = {}", is_error_line: true },
      ],
    },
    data_dir: "/readonly/devpulse",
    exec_dir: "/readonly/devpulse",
    data_dir_on_c_drive: false,
    directories: [
      {
        id: "data_dir",
        label: "数据目录",
        path: "/readonly/devpulse",
        exists: true,
        readable: true,
        writable: false,
        ok: false,
        warning: "目录只读，无法写入数据或临时文件",
        fix_hint: "请授予当前用户写权限，或在「设置 → 数据目录」更换到可写目录。",
      },
    ],
    feishu_local: {
      bot_enabled: true,
      bot_configured: true,
      bot_state: "not_ready",
      bot_name: "助手",
      bot_owner_name: null,
      bot_reason: "应用未发布",
      doc_configured: false,
      doc_oauth_bound: false,
    },
    hub_spaces: [
      {
        space_id: "sp_1",
        name: "研发部",
        url: "https://hub.example.com",
        connected: false,
        stream_mode: "disconnected",
        error: "登录令牌已过期",
      },
    ],
  });
  vi.mocked(api.codexProbe).mockResolvedValue({
    state: "not_logged_in",
    found: true,
    binary_path: "/usr/local/bin/codex",
    native: true,
    version: "0.118.0",
    app_server_ok: false,
    account_type: null,
    plan_type: null,
    logged_in: false,
    error: "not logged in",
    elapsed_ms: 80,
  });

  await act(async () => {
    root.render(<EnvCheckPage onNavigatePane={vi.fn()} />);
  });
  await flush();

  expect(container.textContent).toContain("5 项待修复");
  expect(container.textContent).toContain("Codex 尚未登录");
  expect(container.textContent).toContain("features.multi_agent");
  expect(container.textContent).toContain("multi_agent = {}");
  expect(container.textContent).toContain("设为 true（开启）");
  expect(container.textContent).toContain("设为 false（关闭）");
  expect(container.textContent).toContain("1 / 1 个团队中心连接异常");
  expect(container.textContent).toContain("去重连/更换地址");
  expect(container.textContent).toContain("个人飞书机器人没有接通");
  expect(container.textContent).toContain("本机未检测到可用 Git");
  expect(container.textContent).toContain("目录只读");
});

test("环境自检中心点选「设为 true」后自动备份修复并自动重跑 5 秒 AI 连通实测", async () => {
  const baseReport = {
    checked_at: Date.now(),
    app_version: "0.2.85",
    os: "macos",
    arch: "aarch64",
    git: { ok: true, found: true, version: "2.49.0", raw_output: "git version 2.49.0", error: null },
    default_agent: "codex",
    default_model: "gpt-5.4",
    default_effort: "medium",
    data_dir: "/data/devpulse",
    exec_dir: "/data/devpulse",
    data_dir_on_c_drive: false,
    directories: [
      { id: "data_dir", label: "数据目录", path: "/data/devpulse", exists: true, readable: true, writable: true, ok: true, warning: null, fix_hint: null },
    ],
    feishu_local: {
      bot_enabled: false,
      bot_configured: false,
      bot_state: "disconnected",
      bot_name: null,
      bot_owner_name: null,
      bot_reason: null,
      doc_configured: false,
      doc_oauth_bound: false,
    },
    hub_spaces: [],
  };

  vi.mocked(api.envSelfCheck)
    .mockResolvedValueOnce({
      ...baseReport,
      codex_config: {
        config_path: "/home/.codex/config.toml",
        config_dir: "/home/.codex",
        exists: true,
        status: "wrong_bool",
        issue_keys: ["features.multi_agent"],
        can_auto_repair: false,
        can_choose_repair: true,
        summary: "检测到开关 `features.multi_agent`（第 5 行）被写成了表（map）",
        error_line: 5,
        error_key_path: "features.multi_agent",
        issues: [
          {
            key_path: "features.multi_agent",
            actual_type: "table",
            actual_type_label: "表（map）",
            line: 5,
            end_line: 6,
            column: 1,
            inferred_value: null,
            reason: "开关 `features.multi_agent`（第 5-6 行）被写成了表（map），请直接选择设为 `true` 或 `false`。",
            context_lines: [
              { line_no: 4, text: "model = \"gpt-5.4\"", is_error_line: false },
              { line_no: 5, text: "[features.multi_agent]", is_error_line: true },
              { line_no: 6, text: "max_threads = 4", is_error_line: true },
            ],
          },
        ],
        context_lines: [
          { line_no: 4, text: "model = \"gpt-5.4\"", is_error_line: false },
          { line_no: 5, text: "[features.multi_agent]", is_error_line: true },
          { line_no: 6, text: "max_threads = 4", is_error_line: true },
        ],
      },
    })
    .mockResolvedValueOnce({
      ...baseReport,
      codex_config: {
        config_path: "/home/.codex/config.toml",
        config_dir: "/home/.codex",
        exists: true,
        status: "ok",
        issue_keys: [],
        can_auto_repair: false,
        can_choose_repair: false,
        summary: "用户级 Codex config.toml 已通过校验。",
        issues: [],
        context_lines: [],
      },
    });
  vi.mocked(api.codexConfigDiagnose).mockResolvedValueOnce({
    config_path: "/home/.codex/config.toml",
    config_dir: "/home/.codex",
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
    config_path: "/home/.codex/config.toml",
    config_dir: "/home/.codex",
    backup_file: "config.toml.019def.bak",
    fixed_keys: ["features.multi_agent"],
    verified: true,
    remaining_issues: 0,
    message: "已备份原配置为 config.toml.019def.bak，已将 `features.multi_agent` = `true` 并通过配置校验。",
  });
  vi.mocked(api.codexProbe).mockResolvedValue({
    state: "ready",
    found: true,
    binary_path: "/usr/local/bin/codex",
    native: true,
    version: "0.177.4",
    app_server_ok: true,
    account_type: "chatgpt",
    plan_type: "pro",
    logged_in: true,
    error: null,
    elapsed_ms: 110,
  });
  vi.mocked(api.agentConnectivityTest).mockResolvedValueOnce({
    ok: true,
    agent_id: "codex",
    agent_name: "Codex",
    model: "gpt-5.4",
    elapsed_ms: 880,
    timed_out: false,
    reply_preview: "OK",
    mode: "live_turn",
    summary: "AI 连通正常（响应 0.9s）",
    error: null,
    fix_hint: null,
    fix_action: null,
    checked_at: Date.now(),
  });

  await act(async () => {
    root.render(<EnvCheckPage onNavigatePane={vi.fn()} />);
  });
  await flush();

  expect(container.textContent).toContain("[features.multi_agent]");
  expect(container.textContent).toContain("max_threads = 4");
  const setTrueBtn = container.querySelector(
    '[data-testid="ccfg-set-true-features.multi_agent"]',
  ) as HTMLButtonElement;
  expect(setTrueBtn).not.toBeNull();

  await act(async () => setTrueBtn.click());
  await flush();

  expect(api.codexConfigRepair).toHaveBeenCalledWith([
    { key_path: "features.multi_agent", value: true },
  ]);
  expect(api.agentConnectivityTest).toHaveBeenCalledWith(
    expect.objectContaining({ agentId: "codex", timeoutMs: 5000 }),
  );
  expect(container.textContent).toContain("config.toml.019def.bak");
  expect(container.textContent).toContain("AI 连通正常（响应 0.9s）");
});

test("Windows 环境自检检测到 core.longpaths 未开启时展示提醒并支持一键开启", async () => {
  const baseReport = {
    checked_at: Date.now(),
    app_version: "0.2.98",
    os: "windows",
    arch: "x86_64",
    git: {
      ok: true,
      found: true,
      version: "2.47.1",
      raw_output: "git version 2.47.1.windows.1",
      error: null,
      longpaths_enabled: false,
      longpaths_state: "disabled",
    },
    default_agent: "codex",
    default_model: "gpt-5.4",
    default_effort: "medium",
    codex_config: {
      config_path: "C:\\Users\\demo\\.codex\\config.toml",
      config_dir: "C:\\Users\\demo\\.codex",
      exists: true,
      status: "ok",
      issue_keys: [],
      can_auto_repair: false,
      summary: "正常",
    },
    data_dir: "D:\\DevPulseData",
    exec_dir: "D:\\DevPulseWork",
    data_dir_on_c_drive: false,
    directories: [
      { id: "data_dir", label: "数据目录", path: "D:\\DevPulseData", exists: true, readable: true, writable: true, ok: true, warning: null, fix_hint: null },
    ],
    feishu_local: {
      bot_enabled: false,
      bot_configured: false,
      bot_state: "disconnected",
      bot_name: null,
      bot_owner_name: null,
      bot_reason: null,
      doc_configured: false,
      doc_oauth_bound: false,
    },
    hub_spaces: [],
  };
  vi.mocked(api.envSelfCheck)
    .mockResolvedValueOnce(baseReport)
    .mockResolvedValueOnce({
      ...baseReport,
      git: { ...baseReport.git, longpaths_enabled: true, longpaths_state: "enabled" },
    });
  vi.mocked(api.codexProbe).mockResolvedValue({
    state: "ready",
    found: true,
    binary_path: "C:\\npm\\codex.cmd",
    native: true,
    version: "0.118.0",
    app_server_ok: true,
    account_type: "chatgpt",
    plan_type: "pro",
    logged_in: true,
    error: null,
    elapsed_ms: 100,
  });
  vi.mocked(api.gitEnableLongpaths).mockResolvedValueOnce({
    ...baseReport.git,
    longpaths_enabled: true,
    longpaths_state: "enabled",
  });

  await act(async () => {
    root.render(<EnvCheckPage onNavigatePane={vi.fn()} />);
  });
  await flush();

  expect(container.textContent).toContain("未开启 Windows 长路径（core.longpaths）");
  expect(container.querySelector(".ec-hero-title .dot")?.className).toContain("dot-w");
  expect(container.textContent).toContain("1 项需注意");
  const btn = container.querySelector('[data-testid="ec-enable-longpaths-btn"]') as HTMLButtonElement;
  expect(btn).not.toBeNull();
  await act(async () => btn.click());
  await flush();

  expect(api.gitEnableLongpaths).toHaveBeenCalledTimes(1);
  expect(container.textContent).toContain("已开启 core.longpaths");
  expect(container.querySelector('[data-testid="ec-longpaths-box"]')).toBeNull();
  expect(container.querySelector(".ec-hero-title .dot")?.className).toContain("dot-ok");
});
