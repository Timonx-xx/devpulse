// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(async () => {}) }));

import { agentDisplayName } from "../src/agent";
import { AgentReadyGuardBanner, AgentSetupRequiredModal, buildFallbackReadinessReport } from "../src/components/AgentReadyGuard";
import { actions, getState } from "../src/store";

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

test("agentDisplayName 不再将空 Agent ID 默认显示为 Codex", () => {
  expect(agentDisplayName("")).toBe("未选择 Agent");
  expect(agentDisplayName(null)).toBe("未选择 Agent");
  expect(agentDisplayName(undefined)).toBe("未选择 Agent");
  expect(agentDisplayName("claude")).toBe("Claude Code");
});

test("AgentReadyGuardBanner 在未选择或所选未就绪时提供已就绪 Agent 一键切换与设置入口", async () => {
  const onSelect = vi.fn();
  const goSpy = vi.spyOn(actions, "go").mockImplementation(() => {});

  const report = {
    selected_agent: "codex",
    selected_ready: false,
    selected_name: "Codex",
    selected_enabled: true,
    selected_found: false,
    selected_state: "not_found" as const,
    selected_reason: "当前所选 Codex 尚未安装",
    selected_install_hint: "npm i -g @openai/codex",
    selected_login_hint: "codex login",
    ready_agents: [{ id: "claude", name: "Claude Code", vendor: "Anthropic", version: "1.0.0", account_summary: "Claude.ai" }],
    installed_unready: [],
    recommended_agent: "claude",
    summary: "当前所选 Codex 尚未安装，可改用本机已就绪的 Claude Code",
  };

  await act(async () => {
    root.render(<AgentReadyGuardBanner report={report} onSelectAgent={onSelect} />);
  });

  expect(container.textContent).toContain("当前所选 Codex 暂未就绪");
  const pickBtn = container.querySelector('[data-testid="guard-pick-agent-claude"]') as HTMLButtonElement | null;
  expect(pickBtn).not.toBeNull();
  await act(async () => pickBtn!.click());
  expect(onSelect).toHaveBeenCalledWith("claude");

  const settingsBtn = container.querySelector('[data-testid="guard-open-agent-settings"]') as HTMLButtonElement | null;
  expect(settingsBtn).not.toBeNull();
  await act(async () => settingsBtn!.click());
  expect(goSpy).toHaveBeenCalledWith(expect.objectContaining({ kind: "settings", pane: "engine" }));
  goSpy.mockRestore();
});

test("AgentSetupRequiredModal 在飞书/待认领池缺少就绪 Agent 时给出绑定入口与仅认领备选", async () => {
  const onClose = vi.fn();
  const onClaimOnly = vi.fn();
  const goSpy = vi.spyOn(actions, "go").mockImplementation(() => {});

  await act(async () => {
    root.render(
      <AgentSetupRequiredModal
        title="认领 #H-42「登录按钮无响应」并开工需先绑定 Agent"
        reason="本机暂未检测到已启用并登录的 Agent"
        installedUnready={["Gemini CLI"]}
        secondaryLabel="仅认领，暂不开工"
        onSecondary={onClaimOnly}
        onClose={onClose}
      />,
    );
  });

  expect(document.body.textContent).toContain("需先绑定并登录 Agent");
  expect(document.body.textContent).toContain("Gemini CLI");

  const secondary = document.body.querySelector('[data-testid="agent-setup-secondary"]') as HTMLButtonElement | null;
  expect(secondary).not.toBeNull();
  await act(async () => secondary!.click());
  expect(onClaimOnly).toHaveBeenCalledTimes(1);

  const openSettings = document.body.querySelector('[data-testid="agent-setup-open-settings"]') as HTMLButtonElement | null;
  expect(openSettings).not.toBeNull();
  await act(async () => openSettings!.click());
  expect(goSpy).toHaveBeenCalledWith(expect.objectContaining({ kind: "settings", pane: "engine" }));
  goSpy.mockRestore();
});

test("store 处理 agent_setup_required 事件会打开全局绑定引导且回退报告不默认 codex", () => {
  actions.dismissAgentSetupPrompt();
  actions.handle({
    type: "agent_setup_required",
    source: "feishu_team",
    title: "认领 #H-9 需先绑定 Agent",
    reason: "本机暂无已就绪 Agent",
    installed_unready: ["Claude Code"],
  });
  const st = getState();
  expect(st.agentSetupPrompt).not.toBeNull();
  expect(st.agentSetupPrompt?.title).toContain("#H-9");
  expect(st.agentSetupPrompt?.installed_unready).toEqual(["Claude Code"]);

  const fallback = buildFallbackReadinessReport(null);
  expect(fallback.selected_ready).toBe(false);
  expect(fallback.recommended_agent).toBeNull();
  actions.dismissAgentSetupPrompt();
});
