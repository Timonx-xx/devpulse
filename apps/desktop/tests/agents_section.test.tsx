// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, test, vi } from "vitest";
import { api, type AgentDiscovery, type AgentNativeProfile, type EngineSettings } from "../src/api";
import { getState } from "../src/store";
import { AgentsSection } from "../src/pages/AgentsSection";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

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

test("单列表启用置顶，展开后显示路径、升级与只读扩展透视，停用不触发冗余全扫并重新排序", async () => {
  const agents = ["A", "B", "C"].map((id) => ({
    id, name: id, builtin: true, enabled: id === "C", found: id !== "A", vendor: "厂商", binary_path: "/bin/" + id,
  })) as AgentDiscovery[];
  const scanSpy = vi.spyOn(api, "agentsScan").mockImplementation(async () => agents.map((a) => ({ ...a })));
  vi.spyOn(api, "agentsList").mockResolvedValue([]);
  vi.spyOn(api, "agentsCheckVersions").mockResolvedValue([{ id: "C", has_update: true, can_upgrade: true, latest_version: "2.0" }] as Awaited<ReturnType<typeof api.agentsCheckVersions>>);
  vi.spyOn(api, "agentsToggle").mockImplementation(async (id, enabled) => {
    agents.find((a) => a.id === id)!.enabled = enabled;
    return agents;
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
    const names = () => [...el.querySelectorAll(".agent-identity b")].map((b) => b.textContent);
    expect(names()).toEqual(["C", "B", "A"]);
    expect(el.querySelectorAll(".agent-scan-acts button")).toHaveLength(2);
    expect(el.textContent).not.toMatch(/\/bin|升级/);
    await act(async () => el.querySelector<HTMLButtonElement>(".agent-summary")!.click());
    for (const label of ["/bin/C", "升级", "规则", "Skills", "MCP", "冲突"]) expect(el.textContent).toContain(label);
    await act(async () => el.querySelector<HTMLInputElement>(".switch")!.click());
    expect(api.agentsToggle).toHaveBeenCalledWith("C", false);
    // 关键门禁：切开关原地更新，不触发冗余 21 路全扫！
    expect(scanSpy).toHaveBeenCalledTimes(1);
    expect(names()).toEqual(["B", "C", "A"]);
    await act(async () => el.querySelector<HTMLButtonElement>(".agent-summary")!.click());
    expect(el.querySelectorAll(".agent-details")).toHaveLength(1);
    expect(el.textContent).not.toContain("/bin/C");
  } finally {
    await act(async () => root.unmount());
    el.remove();
    vi.restoreAllMocks();
  }
});

test("规则只读预览不提供正文编辑，Skills 与 MCP 启停落库覆盖不改原生配置且仅展示环境变量键名", async () => {
  const agents = [
    { id: "codex", name: "Codex", builtin: true, enabled: true, found: true, vendor: "OpenAI", binary_path: "/bin/codex" },
  ] as AgentDiscovery[];
  vi.spyOn(api, "agentsScan").mockResolvedValue(agents);
  vi.spyOn(api, "agentsList").mockResolvedValue([]);
  vi.spyOn(api, "agentsCheckVersions").mockResolvedValue([]);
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
    await act(async () => el.querySelector<HTMLButtonElement>(".agent-summary")!.click());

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

    // 切到 MCP 页签：仅显示环境变量键名（值未读取），零凭据值
    const mcpTab = [...el.querySelectorAll<HTMLButtonElement>("button[role='tab']")].find((b) => b.textContent?.includes("MCP"))!;
    await act(async () => mcpTab.click());
    expect(el.textContent).toContain("ext_api");
    expect(el.textContent).toContain("https://mcp.local/endpoint");
    expect(el.textContent).toContain("环境变量键：API_KEY（值未读取）");
    expect(el.textContent).toContain("未确认只读");
  } finally {
    await act(async () => root.unmount());
    el.remove();
    vi.restoreAllMocks();
  }
});

test("折叠时就显示冲突计数，点击徽标直达冲突分区，并能进入有冲突的项目", async () => {
  vi.spyOn(api, "agentsScan").mockResolvedValue([
    { id: "codex", name: "Codex", builtin: true, enabled: true, found: true, vendor: "OpenAI", binary_path: "/bin/codex" },
  ] as AgentDiscovery[]);
  vi.spyOn(api, "agentsCheckVersions").mockResolvedValue([]);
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
    expect(el.querySelector(".agent-details")).toBeNull();
    const badge = [...el.querySelectorAll<HTMLButtonElement>(".agent-badge")].find((b) => b.textContent === "冲突1")!;
    expect(badge.className).toContain("warn");
    await act(async () => badge.click());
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

test("Agent 配置面板支持原生与 ACP 双驱动协议切换", async () => {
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
    await act(async () => el.querySelector<HTMLButtonElement>(".agent-summary")!.click());
    const cfgBtn = [...el.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "配置")!;
    await act(async () => cfgBtn.click());
    expect(el.textContent).toContain("驱动协议（原生 / ACP）");
  } finally {
    await act(async () => root.unmount());
    el.remove();
    vi.restoreAllMocks();
  }
});
