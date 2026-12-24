// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, test, vi } from "vitest";
import { api, type AgentDiscovery, type EngineSettings } from "../src/api";
import { AgentsSection } from "../src/pages/AgentsSection";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

test("单列表启用置顶，展开后才显示路径、升级与预留入口，停用后重新排序", async () => {
  const agents = ["A", "B", "C"].map((id) => ({
    id, name: id, builtin: true, enabled: id === "C", found: id !== "A", vendor: "厂商", binary_path: "/bin/" + id,
  })) as AgentDiscovery[];
  vi.spyOn(api, "agentsScan").mockImplementation(async () => agents.map((a) => ({ ...a })));
  vi.spyOn(api, "agentsList").mockResolvedValue([]);
  vi.spyOn(api, "agentsCheckVersions").mockResolvedValue([{ id: "C", has_update: true, can_upgrade: true, latest_version: "2.0" }] as Awaited<ReturnType<typeof api.agentsCheckVersions>>);
  vi.spyOn(api, "agentsToggle").mockImplementation(async (id, enabled) => {
    agents.find((a) => a.id === id)!.enabled = enabled;
    return agents;
  });
  const el = document.createElement("div");
  document.body.append(el);
  const root = createRoot(el);
  try {
    await act(async () => root.render(<AgentsSection s={{} as EngineSettings} save={vi.fn()} />));
    const names = () => [...el.querySelectorAll(".agent-identity b")].map((b) => b.textContent);
    expect(names()).toEqual(["C", "B", "A"]);
    expect(el.querySelectorAll(".agent-scan-acts button")).toHaveLength(2);
    expect(el.textContent).not.toMatch(/\/bin|升级|MCP/);
    await act(async () => el.querySelector<HTMLButtonElement>(".agent-summary")!.click());
    for (const label of ["/bin/C", "升级", "全局规则", "Skills", "MCP"]) expect(el.textContent).toContain(label);
    await act(async () => el.querySelector<HTMLInputElement>(".switch")!.click());
    expect(api.agentsToggle).toHaveBeenCalledWith("C", false);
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
