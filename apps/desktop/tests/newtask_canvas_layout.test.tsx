// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: () => Promise.resolve(() => {}) }),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));

import { computeNewTaskCanvasLayout, NEW_TASK_CANVAS } from "../src/newTaskLayout";
import { NewTaskPage, resetPilotPageCaches } from "../src/pages/NewTaskPage";
import { api, type ProjectView, type Space, type Task } from "../src/api";
import { actions } from "../src/store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const SIDE_W = 288;
const BAR_H = 44;

function makeSpace(): Space {
  return {
    id: "sp-local",
    kind: "local",
    name: "个人工作台",
    hub_url: null,
    created_at: 1,
    updated_at: 1,
    rev: 1,
  };
}

function makeProject(id: string, name: string): ProjectView {
  return {
    id,
    name,
    remote_url: `https://example.com/${name}.git`,
    local_path: `/tmp/${name}`,
    space_id: "sp-local",
    hub_project_id: null,
    created_at: 1,
    updated_at: 1,
    rev: 1,
  };
}

function makeTask(id: string, title: string, updatedAt: number, archivedAt: number | null = null): Task {
  return {
    id,
    space_id: "sp-local",
    project_id: "p-1",
    title,
    title_source: "auto",
    status: "done",
    scratch: false,
    pinned: false,
    archived_at: archivedAt,
    last_activity_at: updatedAt,
    created_at: updatedAt - 1000,
    updated_at: updatedAt,
    rev: 1,
    origin_device: "dev-1",
  };
}

describe("newTaskLayout proportional design-canvas scaling", () => {
  it("keeps identical canvas proportion across 1080p, 1440p, and 4K", () => {
    const r1080 = computeNewTaskCanvasLayout(1920 - SIDE_W, 1080 - BAR_H);
    const r1440 = computeNewTaskCanvasLayout(2560 - SIDE_W, 1440 - BAR_H);
    const r4k = computeNewTaskCanvasLayout(3840 - SIDE_W, 2160 - BAR_H);

    expect(r1080.stageWidth).toBe(NEW_TASK_CANVAS.stageWidth);
    expect(r1440.stageWidth).toBe(NEW_TASK_CANVAS.stageWidth);
    expect(r4k.stageWidth).toBe(NEW_TASK_CANVAS.stageWidth);

    expect(r1080.scale).toBeCloseTo(1.275, 2);
    expect(r1440.scale).toBeCloseTo(1.7235, 2);
    expect(r4k.scale).toBeCloseTo(2.6123, 2);

    const wRatio1080 = r1080.scaledWidth / (1920 - SIDE_W);
    const wRatio1440 = r1440.scaledWidth / (2560 - SIDE_W);
    const wRatio4k = r4k.scaledWidth / (3840 - SIDE_W);
    expect(Math.abs(wRatio1080 - wRatio1440)).toBeLessThan(0.03);
    expect(Math.abs(wRatio1440 - wRatio4k)).toBeLessThan(0.03);
    expect(r1080.narrow).toBe(false);
    expect(r1440.narrow).toBe(false);
    expect(r4k.narrow).toBe(false);
  });

  it("fits cleanly inside Tauri minimum window size (1024x680) without clipping or narrow collapse", () => {
    const paneW = 1024 - SIDE_W;
    const paneH = 680 - BAR_H;
    const minLayout = computeNewTaskCanvasLayout(paneW, paneH);

    expect(minLayout.clampedMin).toBe(true);
    expect(minLayout.scale).toBe(NEW_TASK_CANVAS.minScale);
    expect(minLayout.stageWidth).toBe(NEW_TASK_CANVAS.stageWidth);
    expect(minLayout.scaledWidth).toBeLessThanOrEqual(paneW - NEW_TASK_CANVAS.edgePadX * 2);
    expect(minLayout.narrow).toBe(false);
  });

  it("handles half-screen narrow (960x1080) and ultra-narrow viewports without horizontal overflow", () => {
    const halfPaneW = 960 - SIDE_W;
    const half = computeNewTaskCanvasLayout(halfPaneW, 1080 - BAR_H);
    expect(half.scale).toBe(NEW_TASK_CANVAS.minScale);
    expect(half.scaledWidth).toBeLessThanOrEqual(halfPaneW - NEW_TASK_CANVAS.edgePadX * 2);

    const tiny = computeNewTaskCanvasLayout(480, 520);
    expect(tiny.scale).toBe(NEW_TASK_CANVAS.minScale);
    expect(tiny.narrow).toBe(true);
    expect(tiny.scaledWidth).toBeLessThanOrEqual(480 - NEW_TASK_CANVAS.edgePadX * 2 + 1);
  });
});

describe("NewTaskPage recent tasks & empty state", () => {
  let host: HTMLDivElement;

  beforeEach(() => {
    host = document.createElement("div");
    document.body.appendChild(host);
    resetPilotPageCaches();
    localStorage.clear();
    localStorage.setItem("dp.onboarded", "1");
    vi.spyOn(api, "pilotEnvCheck").mockResolvedValue({
      os: "macos",
      arch: "arm64",
      git: { ok: true, version: "2.49.0" },
      data_dir: "/tmp/dp",
    } as never);
    vi.spyOn(api, "codexProbe").mockResolvedValue({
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
      elapsed_ms: 10,
    });
    vi.spyOn(api, "agentsScan").mockResolvedValue([]);
    vi.spyOn(api, "projectDocs").mockResolvedValue({ has_kb_dirs: true, entries: [] } as never);
    vi.spyOn(api, "kbPlan").mockResolvedValue(null as never);
    vi.spyOn(api, "agentModels").mockResolvedValue([]);
    vi.spyOn(api, "gitOverview").mockResolvedValue({ status: { branch: "main" } } as never);
  });

  afterEach(() => {
    host.remove();
    vi.restoreAllMocks();
  });

  async function mountWithTasks(tasks: Task[]) {
    vi.spyOn(api, "listSpaces").mockResolvedValue([makeSpace()]);
    vi.spyOn(api, "hubSpaces").mockResolvedValue([]);
    vi.spyOn(api, "listProjects").mockResolvedValue([makeProject("p-1", "devpulse")]);
    vi.spyOn(api, "listTasks").mockResolvedValue(tasks);
    vi.spyOn(api, "pendingApprovals").mockResolvedValue([]);
    vi.spyOn(api, "taskBriefs").mockResolvedValue([]);
    vi.spyOn(api, "syncStatus").mockResolvedValue({ enabled: false, devices: {} } as never);
    vi.spyOn(api, "getSettings").mockResolvedValue({ default_agent: "codex" } as never);
    vi.spyOn(api, "agentsList").mockResolvedValue([]);
    vi.spyOn(api, "feishuListBindings").mockResolvedValue([]);
    vi.spyOn(api, "feishuListItems").mockResolvedValue([]);

    await actions.refresh();
    const root = createRoot(host);
    await act(async () => {
      root.render(<NewTaskPage />);
    });
    return root;
  }

  it("renders no fake recent tasks when space has no active/history tasks", async () => {
    const root = await mountWithTasks([]);
    const shelf = host.querySelector('[data-testid="nt-shelf"]');
    expect(shelf).not.toBeNull();
    expect(shelf!.classList.contains("empty-recent")).toBe(true);
    expect(host.querySelector('[data-testid="nt-recent-tasks"]')).toBeNull();
    await act(async () => {
      root.unmount();
    });
  });

  it("renders up to 4 non-archived recent tasks sorted by updated_at desc", async () => {
    const now = Date.now();
    const root = await mountWithTasks([
      makeTask("t-old", "最旧任务", now - 600_000),
      makeTask("t-arch", "已归档任务", now - 10_000, now - 5_000),
      makeTask("t-1", "最新任务一", now - 20_000),
      makeTask("t-2", "任务二", now - 40_000),
      makeTask("t-3", "任务三", now - 60_000),
      makeTask("t-4", "任务四", now - 80_000),
    ]);
    const recent = host.querySelector('[data-testid="nt-recent-tasks"]');
    expect(recent).not.toBeNull();
    expect(recent!.textContent).toContain("最新任务一");
    expect(recent!.textContent).toContain("任务四");
    expect(recent!.textContent).not.toContain("已归档任务");
    expect(recent!.textContent).not.toContain("最旧任务");
    expect(host.querySelectorAll(".nt-recent-item").length).toBe(4);
    await act(async () => {
      root.unmount();
    });
  });
});
