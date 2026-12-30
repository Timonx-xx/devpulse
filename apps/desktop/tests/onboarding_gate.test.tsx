// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
const { known, calls, trays } = vi.hoisted(() => ({
  known: {} as Record<string, (...a: any[]) => unknown>,
  calls: [] as [string, any[]][],
  trays: [] as ((ev: { payload: string }) => void)[],
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, cb: (ev: { payload: string }) => void) => { if (name === "dp-tray-action") trays.push(cb); return () => {}; }),
  emit: vi.fn(),
}));
vi.mock("@tauri-apps/api/webview", () => ({ getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(async () => {}), openPath: vi.fn(async () => {}) }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn(async () => null) }));
vi.mock("../src/api", async (orig) => ({
  ...(await orig<typeof import("../src/api")>()),
  api: new Proxy({}, { get: (_, k: string) => async (...a: any[]) => { calls.push([k, a]); return known[k]?.(...a) ?? null; } }),
}));

import App from "../src/App";
import { resetPilotPageCaches } from "../src/agentReadiness";
import { getSampleTasksState, needsOnboarding, reopenOnboardingWizard } from "../src/onboarding";
import { actions, getState } from "../src/store";

const project = { id: "p", name: "示例项目", space_id: "me", local_path: "/tmp/x", created_at: 1, updated_at: 1 };
const called = (k: string) => calls.filter(([n]) => n === k);
let el: HTMLDivElement;
let root: Root;
const flush = () => act(async () => { await new Promise((r) => setTimeout(r, 20)); });
const boot = async () => { await act(async () => root.render(<App />)); await flush(); };
const click = async (label: string) => {
  const b = [...document.querySelectorAll("button")].find((x) => x.textContent?.trim().includes(label));
  if (!b) throw new Error(`没有按钮：${label}`);
  await act(async () => b.click());
  await flush();
};
const gate = () => el.querySelector('[data-testid="onboarding-gate"]');
const main = () => el.querySelector(".side") || el.querySelector(".content");

beforeEach(async () => {
  localStorage.clear();
  localStorage.setItem("dp.lastAgent", "codex");
  calls.length = 0;
  trays.length = 0;
  for (const k of Object.keys(known)) delete known[k];
  Object.assign(known, {
    listTasks: () => [], listProjects: () => [project], listSpaces: () => [{ id: "me", kind: "local", name: "个人空间" }], hubSpaces: () => [], pendingApprovals: () => [], taskBriefs: () => [],
    agentsList: () => [{ id: "codex", name: "Codex", enabled: true }],
    agentsScan: () => [{ id: "codex", name: "Codex", enabled: true, found: true, install_hint: "npm i", login_hint: "codex login" }],
    pilotEnvCheck: () => ({ os: "macos", git: { ok: true, version: "2" } }), onboardingDone: () => false,
    codexProbe: () => ({ found: true, state: "ready", app_server_ok: true, logged_in: true, version: "1", elapsed_ms: 1 }),
    agentModels: () => [], syncStatus: () => ({ enabled: false, devices: {} }), feishuListBindings: () => [], feishuListItems: () => [],
    updateConfig: () => ({ auto_check: false }),
  });
  resetPilotPageCaches();
  await actions.refresh();
  actions.go({ kind: "new" });
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});
afterEach(async () => { await act(async () => root.unmount()); el.remove(); });

test("首次安装：全屏引导独占窗口，快捷键与菜单不能切走；跳过后进入主界面并记住完成", async () => {
  await boot();
  expect(gate()).not.toBeNull();
  expect(main()).toBeNull();

  for (const key of ["1", ",", "k", "b"]) {
    await act(async () => { window.dispatchEvent(new KeyboardEvent("keydown", { key, ctrlKey: true, metaKey: false })); });
    await act(async () => { window.dispatchEvent(new KeyboardEvent("keydown", { key, metaKey: true })); });
  }
  await act(async () => trays.forEach((f) => f({ payload: "settings" })));
  expect(gate()).not.toBeNull();
  expect(getState().view.kind).toBe("new");

  await click("跳过引导");
  expect(gate()).toBeNull();
  expect(main()).not.toBeNull();
  expect(called("onboardingComplete")).toHaveLength(1);
  expect(getSampleTasksState()).toBe("eligible");
});

test("首装标记未读到前不闪出主界面；老用户直接进入主界面", async () => {
  let done!: (v: boolean) => void;
  known.onboardingDone = () => new Promise((r) => (done = r));
  await boot();
  expect(gate()).toBeNull();
  expect(main()).toBeNull();
  await act(async () => done(true));
  await flush();
  expect(gate()).toBeNull();
  expect(main()).not.toBeNull();
});

test("环境自检在引导内打开，返回后停在原步骤", async () => {
  await boot();
  await click("开始设置");
  await click("环境自检中心");
  expect(gate()?.textContent).toContain("返回引导");
  expect(gate()?.textContent).not.toContain("重新打开首次向导");
  await click("返回引导");
  expect(el.querySelector('[data-testid="onboarding-step-1"]')).not.toBeNull();
  expect(main()).toBeNull();
});

test("一次走完并立即运行示例：进入主界面后只派活一次", async () => {
  known.createTask = () => { throw new Error("模拟启动失败"); };
  await boot();
  await click("开始设置");
  await click("下一步：选项目");
  await click("示例项目");
  await click("下一步：示例任务");
  await click("立即运行示例");
  await flush();
  expect(gate()).toBeNull();
  const created = called("createTask");
  expect(created).toHaveLength(1);
  expect(created[0][1][0]).toMatchObject({ project_id: "p", scratch: false, engine: "codex" });
  expect(created[0][1][5]).toMatchObject({ read_only: true });

  // 失败后再打开并关闭引导，不会重复派活
  await act(async () => reopenOnboardingWizard());
  await flush();
  await click("关闭引导");
  expect(called("createTask")).toHaveLength(1);
});

describe("新装、没有任何已启用的 Agent", () => {
  const disc = (id: string, name: string, found: boolean, note?: string) => ({ id, name, found, enabled: false, version: found ? "1" : null, install_hint: `install ${id}`, login_hint: `${id} login`, note });
  let enabled: string[];
  beforeEach(() => {
    localStorage.clear();
    enabled = [];
    const scan = [disc("claude", "Claude Code", false, "本机装的是 Claude 桌面应用"), disc("codex", "Codex", true), disc("gemini", "Gemini CLI", true)];
    Object.assign(known, {
      agentsList: () => enabled.map((id) => ({ id, name: scan.find((s) => s.id === id)!.name, enabled: true })),
      agentsScan: () => scan.map((s) => ({ ...s, enabled: enabled.includes(s.id) })),
      agentsToggle: (id: string) => { enabled.push(id); return known.agentsList(); },
      createTask: () => { throw new Error("模拟启动失败"); },
    });
    actions.patchDiscoveredAgentEnabled("codex", false, []);
  });
  const next = () => [...document.querySelectorAll("button")].find((b) => b.textContent?.includes("下一步：选项目"))!;

  test("第 1 步列出本机 Agent，选中即启用，三步内跑起示例", async () => {
    await actions.scanAgents();
    await boot();
    await click("开始设置");
    const cards = [...el.querySelectorAll('[data-testid="onboarding-step-1"] [role=radio] b')].map((b) => b.textContent);
    expect(cards).toEqual(["Codex", "Gemini CLI", "Claude Code"]);
    expect(next().disabled).toBe(true);
    await click("Codex");
    expect(called("agentsToggle")).toEqual([["agentsToggle", ["codex", true]]]);
    expect(next().disabled).toBe(false);
    await click("下一步：选项目");
    await click("示例项目");
    await click("下一步：示例任务");
    await click("立即运行示例");
    expect(called("createTask")).toHaveLength(1);
    expect(called("createTask")[0][1][0]).toMatchObject({ project_id: "p", engine: "codex" });
  });

  test("选未安装的 Agent 只给安装指引，不启用；装好后重新检测即自动选中", async () => {
    await actions.scanAgents();
    await boot();
    await click("开始设置");
    await click("Claude Code");
    expect(el.textContent).toContain("install claude");
    expect(el.textContent).toContain("本机装的是 Claude 桌面应用");
    expect(called("agentsToggle")).toHaveLength(0);
    expect(next().disabled).toBe(true);
    const scan = known.agentsScan;
    known.agentsScan = () => (scan() as any[]).map((s) => (s.id === "claude" ? { ...s, found: true, note: null } : s));
    await act(async () => { await actions.scanAgents(true); });
    await flush();
    expect(called("agentsToggle")).toEqual([["agentsToggle", ["claude", true]]]);
    expect(next().disabled).toBe(false);
  });

  test("一个 Agent 都没装：可以往下看，但示例不能运行，并能回到第 1 步", async () => {
    const scan = known.agentsScan;
    known.agentsScan = () => (scan() as any[]).map((s) => ({ ...s, found: false }));
    await actions.scanAgents();
    await boot();
    await click("开始设置");
    expect(el.textContent).toContain("本机还没有可用的 Agent");
    await click("下一步：选项目");
    await click("下一步：示例任务");
    expect([...el.querySelectorAll("button")].find((b) => b.textContent?.includes("立即运行示例"))!.disabled).toBe(true);
    await click("回第 1 步处理");
    expect(el.querySelector('[data-testid="onboarding-step-1"]')).not.toBeNull();
  });
});

test("从设置重新打开：全屏显示，关闭后回到设置，老用户不会重新出现示例任务", async () => {
  known.onboardingDone = () => true;
  actions.go({ kind: "settings" });
  await boot();
  expect(gate()).toBeNull();
  await click("重新打开首次向导");
  expect(gate()).not.toBeNull();
  expect(main()).toBeNull();
  await click("关闭引导");
  expect(gate()).toBeNull();
  expect(getState().view.kind).toBe("settings");
  expect(getSampleTasksState()).toBeNull();
});

test("加入团队视为结束引导，直接打开连接页", async () => {
  await boot();
  await click("加入团队");
  expect(gate()).toBeNull();
  expect(getState().view).toMatchObject({ kind: "team", connect: true });
  expect(called("onboardingComplete")).toHaveLength(1);
});

test("旧版已收起过引导的补记完成；标记读不到时不弹", async () => {
  localStorage.setItem("dp.dismissPilotChecklist", "1");
  expect(await needsOnboarding()).toBe(false);
  expect(called("onboardingComplete")).toHaveLength(1);
  localStorage.removeItem("dp.dismissPilotChecklist");
  known.onboardingDone = () => { throw new Error("db"); };
  expect(await needsOnboarding()).toBe(false);
});
