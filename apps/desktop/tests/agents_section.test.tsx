// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { beforeEach, expect, test, vi } from "vitest";
import { api, type AgentDiscovery, type AgentNativeProfile, type AgentProbe, type EngineSettings } from "../src/api";
import { setAllExpertFlags, setExpertFlag } from "../src/expertMode";
import { getState } from "../src/store";
import { AgentsSection } from "../src/pages/AgentsSection";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

beforeEach(() => {
  localStorage.clear();
  setAllExpertFlags(false);
  Object.assign(getState(), {
    discoveredAgents: [],
    agentProbes: {},
    agentVersions: {},
    agentVersionsChecking: false,
    agentUpgrading: {},
    projects: [],
  });
});

function mockProfile(agentId: string): AgentNativeProfile {
  return {
    agent_id: agentId,
    project_id: null,
    watch_fingerprint: "fp-1",
    capability: {
      tier: "hard_isolation",
      badge: "硬隔离 · 省前缀 Token",
      can_toggle_skills: true,
      can_toggle_mcp: true,
      note: "会话级临时覆盖",
    },
    rules: [
      {
        path: "~/.codex/AGENTS.md",
        raw_path: "/Users/dev/.codex/AGENTS.md",
        layer: "user_global",
        trigger: "always_on",
        bytes: 1200,
        estimated_tokens: 300,
        modified_ms: 1700000000000,
        truncation_warning: null,
        actually_loaded: true,
        content_hash: "abc123",
      },
    ],
    skills: [
      {
        name: "smart-commit",
        description: "智能提交助手",
        path: ".agents/skills/smart-commit/SKILL.md",
        raw_path: "/repo/.agents/skills/smart-commit/SKILL.md",
        source: "project_dir",
        shadowed_by: null,
        dir_tokens: 45,
        body_tokens: 420,
        native_enabled: true,
        effective_enabled: true,
        overridden: false,
      },
    ],
    mcps: [
      {
        name: "ext_api",
        source: "user_global",
        source_path: "~/.codex/config.toml",
        transport: "http",
        sanitized_target: "https://mcp.local/endpoint",
        target_key: "http:https://mcp.local/endpoint",
        env_keys: ["API_KEY"],
        header_keys: ["Authorization"],
        tools_count: null,
        tools_unknown: true,
        confirmed_readonly: false,
        estimated_schema_tokens: 600,
        native_enabled: true,
        effective_enabled: true,
        overridden: false,
      },
    ],
    total_rules_tokens: 300,
    total_skills_dir_tokens: 45,
    total_mcp_schema_tokens: 600,
    has_unknown_mcp_tools: true,
    scanned_at_ms: 1700000000000,
  };
}

function mockProbe(id: string, name: string, ok: boolean, state: "ready" | "not_logged_in"): AgentProbe {
  return {
    id,
    name,
    driver: "codex_app_server",
    found: true,
    state,
    ok,
    binary_path: `/opt/homebrew/bin/${id}`,
    version: "1.2.3",
    account_summary: ok ? "ChatGPT Plus" : null,
    protocol_info: "codex app-server JSON-RPC",
    capabilities: [],
    error: ok ? null : `${name} 未登录`,
    elapsed_ms: 85,
    diagnostics: {
      proxy_check: {
        source: "macos_system_proxy",
        https_proxy: "http://127.0.0.1:7890",
        http_proxy: "http://127.0.0.1:7890",
        no_proxy: "127.0.0.1,localhost,::1",
        inherited_into_child: true,
        summary: "macOS 系统代理",
      },
      suggestions: [],
    },
  };
}

test("列表按已安装已登录优先排序，未安装默认折叠并显示计数，开关原地更新不触发冗余全扫", async () => {
  const agents = [
    { id: "missing-1", name: "MissingOne", builtin: true, enabled: false, found: false, vendor: "厂商", binary_path: null, args: [], custom_models: [] },
    { id: "missing-2", name: "MissingTwo", builtin: true, enabled: false, found: false, vendor: "厂商", binary_path: null, args: [], custom_models: [] },
    { id: "claude", name: "Claude Code", builtin: true, enabled: true, found: true, vendor: "Anthropic", binary_path: "/bin/claude", version: "1.0.0", args: [], custom_models: [] },
    { id: "codex", name: "Codex", builtin: true, enabled: false, found: true, vendor: "OpenAI", binary_path: "/bin/codex", version: "0.35.0", args: [], custom_models: [] },
  ] as unknown as AgentDiscovery[];

  const scanSpy = vi.spyOn(api, "agentsScan").mockImplementation(async () => agents.map((a) => ({ ...a })));
  vi.spyOn(api, "agentsList").mockResolvedValue([]);
  vi.spyOn(api, "agentsCheckVersions").mockResolvedValue([
    { id: "codex", name: "Codex", found: true, current_version: "0.35.0", latest_version: "0.36.0", has_update: true, can_upgrade: true, status: "update_available", install_method: "Homebrew", source_label: "npm @openai/codex" },
  ] as Awaited<ReturnType<typeof api.agentsCheckVersions>>);
  vi.spyOn(api, "agentProbe").mockImplementation(async (id) =>
    id === "codex"
      ? mockProbe("codex", "Codex", true, "ready")
      : mockProbe("claude", "Claude Code", false, "not_logged_in"),
  );
  vi.spyOn(api, "agentsToggle").mockImplementation(async (id, enabled) => {
    agents.find((a) => a.id === id)!.enabled = enabled;
    return agents as never;
  });
  vi.spyOn(api, "agentProfileInspect").mockImplementation(async (id) => mockProfile(id));
  vi.spyOn(api, "agentExtensionOverridesGet").mockResolvedValue({ global: {}, projects: {} });

  const el = document.createElement("div");
  document.body.append(el);
  const root = createRoot(el);
  try {
    await act(async () => root.render(<AgentsSection s={{} as EngineSettings} save={vi.fn()} />));
    expect(scanSpy).toHaveBeenCalledTimes(1);
    expect(scanSpy).toHaveBeenCalledWith(false);

    // 已安装列表中：已登录的 Codex 排在未登录但已启用的 Claude Code 前面
    const visibleNames = () => [...el.querySelectorAll(".agent-row-name")].map((n) => n.textContent);
    expect(visibleNames()).toEqual(["Codex", "Claude Code"]);

    // 列表简洁无展开长详情
    expect(el.querySelector('[data-testid="agent-detail-page"]')).toBeNull();
    expect(el.textContent).toContain("已登录");
    expect(el.textContent).toContain("未登录");
    expect(el.textContent).not.toContain("/bin/codex");

    // 未安装默认折叠并展示计数 2
    const uninstalledGroup = el.querySelector('[data-testid="agent-uninstalled-group"]')!;
    expect(uninstalledGroup.textContent).toContain("未安装");
    expect(uninstalledGroup.textContent).toContain("2");
    expect(el.querySelector('[data-testid="agent-uninstalled-list"]')).toBeNull();

    // 展开未安装列表后可见 MissingOne / MissingTwo
    const toggleUninstalled = uninstalledGroup.querySelector<HTMLButtonElement>(".agent-uninstalled-toggle")!;
    await act(async () => toggleUninstalled.click());
    expect(el.querySelector('[data-testid="agent-uninstalled-list"]')).not.toBeNull();
    expect(visibleNames()).toEqual(["Codex", "Claude Code", "MissingOne", "MissingTwo"]);

    // 切换列表内开关原地更新，不触发冗余 21 路全扫
    const codexSwitch = el.querySelector<HTMLInputElement>('input[aria-label="启用 Codex"]')!;
    await act(async () => codexSwitch.click());
    expect(api.agentsToggle).toHaveBeenCalledWith("codex", true);
    expect(scanSpy).toHaveBeenCalledTimes(1);
  } finally {
    await act(async () => root.unmount());
    el.remove();
    vi.restoreAllMocks();
  }
});

test("点击 Agent 进入二级详情页，完整展示版本、登录态、默认模型、推理强度、代理、安装来源与重新检测", async () => {
  const agents = [
    {
      id: "codex",
      name: "Codex",
      vendor: "OpenAI",
      driver: "codex_app_server",
      driver_label: "原生 Codex App-Server",
      builtin: true,
      enabled: true,
      found: true,
      binary_path: "/opt/homebrew/bin/codex",
      command: null,
      args: [],
      version: "0.35.0",
      install_hint: "npm i -g @openai/codex",
      login_hint: "codex login",
      default_model: "gpt-5.4",
      default_effort: "medium",
      custom_models: [],
    },
  ] as AgentDiscovery[];

  vi.spyOn(api, "agentsScan").mockResolvedValue(agents);
  vi.spyOn(api, "agentsList").mockResolvedValue([]);
  vi.spyOn(api, "agentsCheckVersions").mockResolvedValue([
    {
      id: "codex",
      name: "Codex",
      found: true,
      binary_path: "/opt/homebrew/bin/codex",
      current_raw: "0.35.0",
      current_version: "0.35.0",
      latest_version: "0.36.0",
      has_update: true,
      status: "update_available",
      source_label: "npm @openai/codex",
      release_url: null,
      install_method: "Homebrew",
      can_upgrade: true,
      upgrade_command: "brew upgrade codex",
      error: null,
      checked_at: 1,
    },
  ]);
  const probeSpy = vi.spyOn(api, "agentProbe").mockResolvedValue(mockProbe("codex", "Codex", true, "ready"));
  vi.spyOn(api, "agentModels").mockResolvedValue([
    {
      id: "gpt-5.4",
      name: "GPT-5.4",
      description: "主力编码模型",
      efforts: [
        { id: "low", description: "低" },
        { id: "medium", description: "中" },
        { id: "high", description: "高" },
      ],
      default_effort: "medium",
      images: true,
      is_default: true,
    },
  ]);
  const saveSpy = vi.spyOn(api, "agentsSave").mockImplementation(async (cfg) => [cfg]);
  vi.spyOn(api, "agentProfileInspect").mockResolvedValue(mockProfile("codex"));
  vi.spyOn(api, "agentExtensionOverridesGet").mockResolvedValue({ global: {}, projects: {} });

  const el = document.createElement("div");
  document.body.append(el);
  const root = createRoot(el);
  try {
    await act(async () => root.render(<AgentsSection s={{} as EngineSettings} save={vi.fn()} />));

    // 点击进入二级详情页
    const rowBtn = el.querySelector<HTMLButtonElement>('button[aria-label="查看 Codex 详情"]')!;
    await act(async () => rowBtn.click());

    const detail = el.querySelector('[data-testid="agent-detail-page"]')!;
    expect(detail).not.toBeNull();

    // 7 项核心信息齐备：版本 / 登录态 / 默认模型 / 推理强度 / 代理 / 安装来源 / 重新检测
    for (const label of [
      "v0.35.0",
      "发现新版本 v0.36.0",
      "升级",
      "登录态",
      "已登录",
      "ChatGPT Plus",
      "代理",
      "macOS 系统代理",
      "HTTPS http://127.0.0.1:7890",
      "安装来源",
      "Homebrew",
      "npm @openai/codex",
      "/opt/homebrew/bin/codex",
      "默认模型",
      "GPT-5.4",
      "推理强度",
      "重新检测",
    ]) {
      expect(detail.textContent).toContain(label);
    }

    // 切换推理强度立即保存
    const highEffort = [...detail.querySelectorAll<HTMLButtonElement>(".preset-chip")].find(
      (b) => b.textContent === "高",
    )!;
    await act(async () => highEffort.click());
    expect(saveSpy).toHaveBeenCalledWith(expect.objectContaining({ id: "codex", default_effort: "high" }));

    // 点击重新检测触发探活
    const beforeCalls = probeSpy.mock.calls.length;
    const recheckBtn = [...detail.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
      b.textContent?.includes("重新检测"),
    )!;
    await act(async () => recheckBtn.click());
    expect(probeSpy.mock.calls.length).toBeGreaterThan(beforeCalls);

    // 返回 Agent 列表
    const backBtn = [...detail.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
      b.textContent?.includes("返回 Agent 列表"),
    )!;
    await act(async () => backBtn.click());
    expect(el.querySelector('[data-testid="agent-detail-page"]')).toBeNull();
    expect(el.querySelector(".agent-row")).not.toBeNull();
  } finally {
    await act(async () => root.unmount());
    el.remove();
    vi.restoreAllMocks();
  }
});

test("二级详情页保留规则只读预览、Skills 与 MCP 启停落库覆盖且仅展示环境变量键名", async () => {
  const agents = [
    { id: "codex", name: "Codex", builtin: true, enabled: true, found: true, vendor: "OpenAI", binary_path: "/bin/codex", args: [], custom_models: [] },
  ] as unknown as AgentDiscovery[];
  vi.spyOn(api, "agentsScan").mockResolvedValue(agents);
  vi.spyOn(api, "agentsList").mockResolvedValue([]);
  vi.spyOn(api, "agentsCheckVersions").mockResolvedValue([]);
  vi.spyOn(api, "agentModels").mockResolvedValue([]);
  vi.spyOn(api, "agentProfileInspect").mockResolvedValue(mockProfile("codex"));
  vi.spyOn(api, "agentExtensionOverridesGet").mockResolvedValue({ global: {}, projects: {} });
  const saveOvSpy = vi.spyOn(api, "agentExtensionOverridesSave").mockResolvedValue({
    global: { codex: { disabled_skills: ["smart-commit"], disabled_mcps: [], readonly_marked_mcps: [], slot_overrides: {} } },
    projects: {},
  });
  vi.spyOn(api, "agentRulePreview").mockResolvedValue("# 规则\n令牌 Bearer ***\n");

  const el = document.createElement("div");
  document.body.append(el);
  const root = createRoot(el);
  try {
    await act(async () => root.render(<AgentsSection s={{} as EngineSettings} save={vi.fn()} />));
    await act(async () => el.querySelector<HTMLButtonElement>(".agent-row-btn")!.click());

    // 规则、Skills 与 MCP 默认折叠，点击展开后查看；环境变量键与只读标定接入专家模式门控
    expect(el.textContent).not.toContain("~/.codex/AGENTS.md");
    await act(async () => el.querySelector<HTMLButtonElement>('[data-testid="agent-resources-toggle"]')!.click());

    // 规则页签：只读预览、外部打开，无 textarea 正文编辑框
    expect(el.textContent).toContain("~/.codex/AGENTS.md");
    expect(el.querySelector(".agent-inspector textarea")).toBeNull();
    const previewBtn = [...el.querySelectorAll("button")].find((b) => b.textContent === "只读预览")!;
    await act(async () => previewBtn.click());
    expect(el.textContent).toContain("令牌 Bearer ***");

    // 切到 Skills 页签并停用 smart-commit
    const skillsTab = [...el.querySelectorAll<HTMLButtonElement>("button[role='tab']")].find((b) => b.textContent?.includes("Skills"))!;
    await act(async () => skillsTab.click());
    expect(el.textContent).toContain("smart-commit");
    expect(el.textContent).toContain("项目目录");
    const skSwitch = el.querySelector<HTMLInputElement>("input[aria-label='启停 Skill smart-commit']")!;
    await act(async () => skSwitch.click());
    expect(saveOvSpy).toHaveBeenCalledWith(
      "codex",
      null,
      expect.objectContaining({ disabled_skills: ["smart-commit"] }),
    );

    // 切到 MCP 页签：普通模式不暴露环境变量键名与标为只读按钮；开启专家模式后展示环境变量键名（零凭据值）
    const mcpTab = [...el.querySelectorAll<HTMLButtonElement>("button[role='tab']")].find((b) => b.textContent?.includes("MCP"))!;
    await act(async () => mcpTab.click());
    expect(el.textContent).toContain("ext_api");
    expect(el.textContent).toContain("https://mcp.local/endpoint");
    expect(el.textContent).not.toContain("环境变量键：API_KEY");
    await act(async () => setExpertFlag("ruleConflicts", true));
    expect(el.textContent).toContain("环境变量键：API_KEY（值未读取）");
    expect(el.textContent).toContain("未确认只读");
  } finally {
    await act(async () => root.unmount());
    el.remove();
    vi.restoreAllMocks();
  }
});

test("列表行展示冲突计数徽标，点击直达详情页冲突分区并可切换至有冲突的项目", async () => {
  vi.spyOn(api, "agentsScan").mockResolvedValue([
    { id: "codex", name: "Codex", builtin: true, enabled: true, found: true, vendor: "OpenAI", binary_path: "/bin/codex", args: [], custom_models: [] },
  ] as unknown as AgentDiscovery[]);
  vi.spyOn(api, "agentsCheckVersions").mockResolvedValue([]);
  vi.spyOn(api, "agentModels").mockResolvedValue([]);
  vi.spyOn(api, "agentExtensionOverridesGet").mockResolvedValue({ global: {}, projects: {} });
  vi.spyOn(api, "agentProfileInspect").mockImplementation(async (id, projectId) => ({
    ...mockProfile(id),
    conflicts: [{
      area: "mcp", kind: "mcp_shadowed", title: projectId ? "项目内冲突" : "同名 MCP：tickets",
      winner: "tickets（https://b.example/mcp）", loser: "tickets（https://a.example/mcp）", advice: "可在原配置文件中改名。",
    }],
  }));
  Object.assign(getState(), { projects: [{ id: "p1", name: "示例项目", local_path: "/demo/app" }] as never });

  const el = document.createElement("div");
  document.body.append(el);
  const root = createRoot(el);
  try {
    await act(async () => root.render(<AgentsSection s={{} as EngineSettings} save={vi.fn()} />));
    expect(el.querySelector('[data-testid="agent-detail-page"]')).toBeNull();
    // 默认关闭 ruleConflicts 时列表行不展示冲突徽标
    expect([...el.querySelectorAll<HTMLElement>(".agent-row-tag.warn")].find((b) => b.textContent === "冲突 1")).toBeUndefined();
    // 开启 ruleConflicts 专家开关后展示冲突徽标并可直达冲突分区
    await act(async () => setExpertFlag("ruleConflicts", true));
    const badge = [...el.querySelectorAll<HTMLElement>(".agent-row-tag.warn")].find((b) => b.textContent === "冲突 1")!;
    await act(async () => badge.click());
    expect(el.querySelector('[data-testid="agent-detail-page"]')).not.toBeNull();
    expect(el.querySelector("[role='tab'][aria-selected='true']")!.textContent).toBe("冲突1");
    expect(el.textContent).toContain("同名 MCP：tickets");
    expect(el.textContent).toContain("https://b.example/mcp");
    const proj = [...el.querySelectorAll<HTMLButtonElement>(".agent-inspector-note .agent-badge")][0];
    expect(proj.textContent).toBe("示例项目1");
    await act(async () => proj.click());
    expect(el.textContent).toContain("项目内冲突");
    const jump = [...el.querySelectorAll("button")].find((b) => b.textContent === "查看 MCP")!;
    await act(async () => jump.click());
    expect(el.textContent).toContain("ext_api");
  } finally {
    await act(async () => root.unmount());
    el.remove();
    vi.restoreAllMocks();
  }
});

test("二级详情页高级配置支持原生与 ACP 双驱动协议切换", async () => {
  const agent: AgentDiscovery = {
    id: "antigravity",
    name: "Antigravity",
    vendor: "Google",
    driver: "acp",
    driver_label: "ACP 统一驱动",
    builtin: true,
    enabled: true,
    found: true,
    binary_path: "/opt/homebrew/bin/agy",
    command: null,
    args: ["acp"],
    version: "1.6.4",
    install_hint: "安装 agy",
    login_hint: "agy login",
    default_model: null,
    default_effort: null,
    custom_models: [],
  };
  vi.spyOn(api, "agentsScan").mockResolvedValue([agent]);
  vi.spyOn(api, "agentsList").mockResolvedValue([]);
  vi.spyOn(api, "agentsCheckVersions").mockResolvedValue([]);
  vi.spyOn(api, "agentProfileInspect").mockResolvedValue(mockProfile("antigravity"));
  vi.spyOn(api, "agentExtensionOverridesGet").mockResolvedValue({ global: {}, projects: {} });
  vi.spyOn(api, "agentModels").mockResolvedValue([]);

  const el = document.createElement("div");
  document.body.append(el);
  const root = createRoot(el);
  try {
    await act(async () => root.render(<AgentsSection s={{} as EngineSettings} save={vi.fn()} />));
    await act(async () => el.querySelector<HTMLButtonElement>(".agent-row-btn")!.click());
    const cfgBtn = el.querySelector<HTMLButtonElement>('[data-testid="agent-advanced-toggle"]')!;
    await act(async () => cfgBtn.click());
    expect(el.textContent).toContain("驱动协议（原生 / ACP）");
    expect(el.textContent).not.toContain("项目资料读取方式");
  } finally {
    await act(async () => root.unmount());
    el.remove();
    vi.restoreAllMocks();
  }
});
