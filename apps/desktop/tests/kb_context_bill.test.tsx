// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { KbContextBill } from "../src/components/KbContextBill";
import type { KnowledgeManifest, TurnUsage } from "../src/api";

vi.mock("../src/api", () => ({
  api: { kbList: vi.fn(() => Promise.resolve([])) },
}));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

test("上下文账单展示档位胶囊、全口径开销、原生去重与实测非缓存输入，并支持一键改档", async () => {
  const onChangeProfile = vi.fn();
  const manifest: KnowledgeManifest = {
    total_kb_entries: 120,
    l0_count: 0,
    l0_tokens: 0,
    l0_degraded_count: 0,
    l1_count: 0,
    l1_tokens: 0,
    guardrail_count: 0,
    injected_count: 0,
    injected_tokens: 0,
    full_corpus_tokens: 45000,
    saved_percent: 99,
    l0_budget: 0,
    l1_budget: 120,
    total_budget: 150,
    skipped_low_relevance: 120,
    items: [],
    agent_tier: "native_explorer",
    task_profile: "locate",
    profile_overridden: false,
    system_prompt_tokens: 340,
    mcp_mounted: [],
    mcp_schema_tokens: 0,
    native_dedup_paths: [".ai/AGENT_RULES.md"],
    native_dedup_saved_tokens: 480,
  };
  const turnUsage: TurnUsage = {
    turn_id: "t1",
    model: "gpt-6.3-astra",
    effort: "low",
    input: 25000,
    cached: 20500,
    output: 600,
    reasoning: 200,
    total: 25600,
    calls: 2,
  };

  await act(async () => {
    root.render(
      <KbContextBill
        projectId="proj-1"
        manifest={manifest}
        onChangeProfile={onChangeProfile}
        turnUsage={turnUsage}
      />,
    );
  });

  // 即便 0 篇注入（极简定位档），依然展示完整全口径账单
  expect(container.textContent).toContain("知识 L0+L1 约 0 tok");
  expect(container.textContent).toContain("指令/MCP 约 340 tok");
  expect(container.textContent).toContain("原生去重省 480 tok");
  expect(container.textContent).toContain("实测非缓存 4,500 tok");

  // 切换改档胶囊触发回调
  const select = container.querySelector("select")!;
  expect(select).toBeTruthy();
  expect(select.value).toBe("auto");
  await act(async () => {
    select.value = "standard_edit";
    select.dispatchEvent(new Event("change", { bubbles: true }));
  });
  expect(onChangeProfile).toHaveBeenCalledWith("standard_edit");

  // 展开明细可见 MCP 未挂载与原生去重路径
  const headBtn = container.querySelector<HTMLButtonElement>(".kb-bill-head")!;
  await act(async () => {
    headBtn.click();
  });
  expect(container.textContent).toContain("本地纯仓未挂载（0 tok）");
  expect(container.textContent).toContain(".ai/AGENT_RULES.md");
});
