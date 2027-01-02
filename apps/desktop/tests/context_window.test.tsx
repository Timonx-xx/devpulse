// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { TaskDetail } from "../src/api";
import {
  computeContextOccupancy,
  formatContextTokens,
  formatContextWindow,
  knownModelContextWindow,
  modelContextWindow,
  resolveContextWindow,
  UNKNOWN_MODEL_CONTEXT_WINDOW,
} from "../src/contextWindow";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
import { SessionInfo } from "../src/components/SessionInfo";
import { getState } from "../src/store";

let el: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
  Object.assign(getState(), { deviceId: "d", devices: { d: "开发机" }, agents: [], live: {}, details: {} });
});

afterEach(async () => {
  await act(async () => root.unmount());
  el.remove();
});

test("按模型配置上下文窗口长度：Opus 1M，其他模型各自长度，未知兜底", () => {
  // Opus 家族统一 1M（除旧版 claude-3-opus）
  for (const m of ["opus", "claude-opus-4-6", "claude-opus-4-6-20260205", "claude-opus-4-7", "anthropic/claude-opus-4-6"]) {
    expect(modelContextWindow(m), m).toBe(1_000_000);
    expect(resolveContextWindow(m, null), m).toBe(1_000_000);
    expect(resolveContextWindow(m, 200_000), m).toBe(1_000_000);
  }
  expect(modelContextWindow("claude-3-opus-20240229")).toBe(200_000);

  // 其他主流模型各自上下文长度
  expect(modelContextWindow("sonnet")).toBe(200_000);
  expect(modelContextWindow("claude-sonnet-4-6")).toBe(200_000);
  expect(modelContextWindow("claude-sonnet-4-6[1m]")).toBe(1_000_000);
  expect(modelContextWindow("claude-haiku-4-5-20251001")).toBe(200_000);
  expect(modelContextWindow("gemini-2.5-pro")).toBe(1_000_000);
  expect(modelContextWindow("gemini-4-neon-high")).toBe(1_000_000);
  expect(modelContextWindow("gemini-helium-medium")).toBe(1_000_000);
  expect(modelContextWindow("gemini-1.5-pro")).toBe(2_000_000);
  expect(modelContextWindow("gpt-5.4")).toBe(258_400);
  expect(modelContextWindow("gpt-5.3-codex")).toBe(258_400);
  expect(modelContextWindow("gpt-4.1")).toBe(1_000_000);
  expect(modelContextWindow("gpt-4o")).toBe(128_000);
  expect(modelContextWindow("o3")).toBe(200_000);
  expect(modelContextWindow("o4-mini")).toBe(200_000);
  expect(modelContextWindow("grok-4.7")).toBe(256_000);
  expect(modelContextWindow("grok-code-fast-1")).toBe(256_000);
  expect(modelContextWindow("grok-4-fast")).toBe(2_000_000);
  expect(modelContextWindow("grok-3")).toBe(131_072);
  expect(modelContextWindow("deepseek-r1")).toBe(128_000);
  expect(modelContextWindow("qwen3-coder")).toBe(256_000);
  expect(modelContextWindow("qwen2.5-coder-32b")).toBe(128_000);
  expect(modelContextWindow("kimi-k2.5")).toBe(256_000);
  expect(modelContextWindow("moonshot-v1-32k")).toBe(32_000);
  expect(modelContextWindow("glm-4.7")).toBe(200_000);
  expect(modelContextWindow("glm-4.5")).toBe(128_000);
  expect(modelContextWindow("minimax-m2.5")).toBe(200_000);
  expect(modelContextWindow("minimax-m1")).toBe(1_000_000);
  expect(modelContextWindow("codestral-2501")).toBe(256_000);
  expect(modelContextWindow("llama-4-maverick")).toBe(1_000_000);
  expect(modelContextWindow("doubao-seed-code")).toBe(256_000);

  // 未知模型兜底 128k，且若引擎上报了真实窗口则信任上报值
  expect(knownModelContextWindow("my-unknown-local-llm")).toBeNull();
  expect(knownModelContextWindow("o1ive-custom")).toBeNull();
  expect(modelContextWindow("my-unknown-local-llm")).toBe(UNKNOWN_MODEL_CONTEXT_WINDOW);
  expect(modelContextWindow(null)).toBe(UNKNOWN_MODEL_CONTEXT_WINDOW);
  expect(resolveContextWindow("my-unknown-local-llm", 258_400)).toBe(258_400);
  expect(resolveContextWindow("claude-sonnet-4-6", 1_000_000)).toBe(1_000_000);
});

test("截图场景复现：Opus 175,436 tokens 在会话信息中显示 17%（175.4k / 1M），而非误报 87%", async () => {
  const occ = computeContextOccupancy({
    model: "claude-opus-4-6",
    last_context: 175_436,
    peak_context: 175_436,
    context_window: 200_000,
  });
  expect(occ).toEqual({ used: 175_436, window: 1_000_000, percent: 17 });
  expect(formatContextTokens(175_436)).toBe("175.4k");
  expect(formatContextWindow(1_000_000)).toBe("1M");

  const detail = {
    task: { id: "t-opus", title: "devpulse 全量核查", status: "done", project_id: "p1", last_activity_at: Date.now() },
    sessions: [{ id: "s1", exec_device: "d", engine: "claude", branch: "main", workspace_mode: "worktree", status: "idle" }],
    turns: [{ id: "u1", session_id: "s1", status: "completed", started_at: Date.now() - 60_000, ended_at: Date.now() }],
    items: [
      {
        id: "n1",
        turn_id: "u1",
        kind: "notice",
        payload: { type: "knowledge", manifest: { injected_count: 1, injected_tokens: 189, total_budget: 2000, items: [] } },
      },
    ],
    usage: [
      {
        turn_id: "u1",
        model: "claude-opus-4-6",
        effort: "high",
        input: 175_436,
        cached: 150_000,
        output: 2_400,
        reasoning: 0,
        total: 177_836,
        calls: 6,
        last_context: 175_436,
        peak_context: 175_436,
        context_window: 200_000, // 模拟旧上报 200k，仍应按 Opus 1M 纠偏
      },
    ],
  } as unknown as TaskDetail;

  await act(async () => {
    root.render(<SessionInfo detail={detail} project="devpulse" close={() => {}} />);
  });

  const ctxBlock = el.querySelector<HTMLElement>('[data-testid="session-context-usage"]');
  expect(ctxBlock).not.toBeNull();
  expect(ctxBlock!.textContent).toContain("17%");
  expect(ctxBlock!.textContent).toContain("175.4k / 1M");
  expect(ctxBlock!.textContent).not.toContain("87%");
  expect(ctxBlock!.querySelector(".ic-row")!.getAttribute("title")).toBe("当前上下文占用 17%（175,436 / 1,000,000 tokens）");
  expect(ctxBlock!.querySelector(".ic-bar-fill")!.className).not.toContain("is-warn");
});

test("达到 75% 阈值时（如 Sonnet 160k / 200k = 80%）上下文进度条与百分比高亮告警态", async () => {
  const detail = {
    task: { id: "t-sonnet", title: "常规开发", status: "done", project_id: "p1", last_activity_at: Date.now() },
    sessions: [{ id: "s1", exec_device: "d", engine: "claude", branch: "main", workspace_mode: "worktree", status: "idle" }],
    turns: [{ id: "u1", session_id: "s1", status: "completed", started_at: Date.now() - 60_000, ended_at: Date.now() }],
    items: [],
    usage: [
      {
        turn_id: "u1",
        model: "claude-sonnet-4-6",
        effort: "medium",
        input: 160_000,
        cached: 120_000,
        output: 1_000,
        reasoning: 0,
        total: 161_000,
        calls: 5,
        last_context: 160_000,
        peak_context: 160_000,
        context_window: null,
      },
    ],
  } as unknown as TaskDetail;

  await act(async () => {
    root.render(<SessionInfo detail={detail} project="devpulse" close={() => {}} />);
  });

  const ctxBlock = el.querySelector<HTMLElement>('[data-testid="session-context-usage"]');
  expect(ctxBlock).not.toBeNull();
  expect(ctxBlock!.textContent).toContain("80%");
  expect(ctxBlock!.textContent).toContain("160k / 200k");
  expect(ctxBlock!.querySelector(".ic-bar-fill")!.className).toContain("is-warn");
});
