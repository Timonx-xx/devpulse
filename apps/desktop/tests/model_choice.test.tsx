// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { api, type ModelInfo } from "../src/api";
import { invalidateModelsCache, useAgentModel } from "../src/components/ModelPicker";
import { choiceKey, fitEffort, resolveChoice, type ModelChoice } from "../src/modelChoice";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const M = (id: string, efforts: string[] = [], def: string | null = null, is_default = false): ModelInfo => ({
  id, name: id, description: "", efforts: efforts.map((e) => ({ id: e, description: "" })), default_effort: def, images: true, is_default,
});
const CODEX = [M("gpt-a", ["low", "high"], "low", true)];
const AGY = [M("gemini-n", [], null, true), M("gemini-c")];
const base = { cfg: null, settings: { model: "gpt-a", effort: "low" }, models: AGY, foreign: (m: string) => m.startsWith("gpt") };

test("Codex 的全局模型不会落到其他 Agent", () => {
  const r = resolveChoice({ ...base, agentId: "antigravity", last: null });
  expect(r.choice).toEqual({ model: null, effort: null });
  expect(r.rejected).toBeNull();
});

test("记住的别家模型被拒绝并回到该 Agent 默认，目录未加载时同样识别", () => {
  for (const models of [AGY, null]) {
    const r = resolveChoice({ ...base, models, agentId: "antigravity", last: { model: "gpt-a", effort: "low" } });
    expect(r).toEqual({ choice: { model: null, effort: null }, rejected: "gpt-a" });
  }
});

test("被写入别家模型的 Codex 全局设置会被剔除，手动 ID 保留", () => {
  const f = (m: string) => m.startsWith("gemini");
  const codex = { agentId: "codex", last: null, cfg: null, models: CODEX, foreign: f };
  expect(resolveChoice({ ...codex, settings: { model: "gemini-n", effort: "high" } })).toEqual({ choice: { model: null, effort: null }, rejected: "gemini-n" });
  expect(resolveChoice({ ...codex, settings: { model: "my-proxy", effort: null } }).choice).toMatchObject({ model: "my-proxy", custom: true });
});

test("强度按模型能力收敛", () => {
  expect(fitEffort(CODEX[0], "high")).toBe("high");
  expect(fitEffort(CODEX[0], "max")).toBe("low");
  expect(fitEffort(AGY[0], "high")).toBeNull();
});

let latest: ReturnType<typeof useAgentModel>;
const seen: [string, string | null][] = [];
function Probe({ agent }: { agent: string }) {
  latest = useAgentModel(agent);
  seen.push([agent, latest.choice.model]);
  return null;
}

beforeEach(() => {
  localStorage.clear();
  invalidateModelsCache();
  seen.length = 0;
  vi.spyOn(api, "agentModels").mockImplementation(async (id) => (id === "codex" ? CODEX : AGY));
});
afterEach(() => vi.restoreAllMocks());

test("切换 Agent 每一帧都不残留旧模型，切回恢复各自上次选择", async () => {
  const root = createRoot(document.createElement("div"));
  await act(async () => root.render(<Probe agent="codex" />));
  await act(async () => latest.setChoice({ model: "gpt-a", effort: "high" }));
  await act(async () => root.render(<Probe agent="antigravity" />));
  expect(latest.choice.model).toBeNull();
  await act(async () => latest.setChoice({ model: "gemini-c", effort: null }));
  await act(async () => root.render(<Probe agent="codex" />));
  expect(latest.choice).toMatchObject({ model: "gpt-a", effort: "high" });
  expect(seen.filter(([a, m]) => a === "antigravity" && m?.startsWith("gpt"))).toEqual([]);
  await act(async () => root.unmount());
});

test("发送前纠正非法配对并写回记忆", async () => {
  localStorage.setItem(choiceKey("codex"), JSON.stringify({ model: "gpt-a", effort: "low" }));
  await api.agentModels("codex").then((m) => localStorage.setItem("dp.agentModels.codex", JSON.stringify(m)));
  localStorage.setItem(choiceKey("antigravity"), JSON.stringify({ model: "gpt-a", effort: "low" }));
  const root = createRoot(document.createElement("div"));
  await act(async () => root.render(<Probe agent="antigravity" />));
  let sent: ModelChoice | undefined;
  await act(async () => { sent = await latest.prepare(); });
  expect(sent).toEqual({ model: null, effort: null });
  expect(JSON.parse(localStorage.getItem(choiceKey("antigravity"))!).model).toBeNull();
  await act(async () => root.unmount());
});
