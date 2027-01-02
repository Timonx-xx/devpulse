// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { formatTokenBrief, KbContextBill } from "../src/components/KbContextBill";
import { setAllExpertFlags, setExpertFlag } from "../src/expertMode";
import { api, type KnowledgeManifest, type TurnUsage } from "../src/api";

vi.mock("../src/api", () => ({
  api: { kbList: vi.fn(() => Promise.resolve([])) },
}));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const FORBIDDEN_JARGON = /Tier-[AB]|\bL[012]\b|\bMCP\b|devpulse_kb|跳过低相关|省\s*\d+%/i;

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  localStorage.clear();
  setAllExpertFlags(false);
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

test("formatTokenBrief 格式化千级 token 为简洁 k 单位", () => {
  expect(formatTokenBrief(0)).toBe("0");
  expect(formatTokenBrief(480)).toBe("480");
  expect(formatTokenBrief(1000)).toBe("1k");
  expect(formatTokenBrief(1120)).toBe("1.1k");
  expect(formatTokenBrief(4500)).toBe("4.5k");
});

test("普通模式默认仅展示人话参考资料，不暴露 token 细目；切至专家模式后才显示完整账单与档位微调", async () => {
  const onChangeProfile = vi.fn();
  const onChangePrefs = vi.fn();
  const manifest: KnowledgeManifest = {
    total_kb_entries: 721,
    l0_count: 1,
    l0_tokens: 680,
    l0_degraded_count: 0,
    l1_count: 2,
    l1_tokens: 440,
    guardrail_count: 1,
    injected_count: 3,
    injected_tokens: 1120,
    full_corpus_tokens: 180000,
    saved_percent: 99,
    l0_budget: 800,
    l1_budget: 400,
    total_budget: 1200,
    skipped_low_relevance: 718,
    items: [
      {
        path: ".ai/AGENT_RULES.md",
        title: "开发规范",
        category: "rule",
        policy: "always",
        layer: "L0",
        mode: "full",
        guardrail: false,
        manual: false,
        stale: false,
        estimated_tokens: 680,
        full_tokens: 680,
        summary: "核心开发红线",
      },
      {
        path: "docs/rejected/old-cache.md",
        title: "旧缓存方案踩坑",
        category: "rejected",
        policy: "on_demand",
        layer: "L1",
        mode: "partial_pointer",
        guardrail: true,
        manual: false,
        stale: false,
        estimated_tokens: 240,
        full_tokens: 1200,
        summary: "已否决方案",
      },
      {
        path: "docs/arch.md",
        title: "架构说明",
        category: "arch",
        policy: "on_demand",
        layer: "L1",
        mode: "index",
        guardrail: false,
        manual: false,
        stale: false,
        estimated_tokens: 200,
        full_tokens: 900,
        summary: "整体架构",
      },
    ],
    agent_tier: "native_explorer",
    task_profile: "standard_edit",
    profile_overridden: false,
    system_prompt_tokens: 340,
    mcp_mounted: ["devpulse_kb"],
    mcp_schema_tokens: 260,
    native_dedup_paths: ["AGENTS.md"],
    native_dedup_saved_tokens: 300,
  };

  await act(async () => {
    root.render(
      <KbContextBill
        projectId="proj-1"
        manifest={manifest}
        editable
        compact
        onChangeProfile={onChangeProfile}
        onChangePrefs={onChangePrefs}
      />,
    );
  });

  // 默认普通模式折叠态：人话文案，不展示任何 token 数字或术语
  const collapsedPlain = container.textContent ?? "";
  expect(collapsedPlain).toContain("已参考 3 篇项目资料");
  expect(collapsedPlain).not.toMatch(/token/i);
  expect(collapsedPlain).not.toMatch(FORBIDDEN_JARGON);
  expect(container.querySelector('button.select[title="选择任务类型"]')).toBeNull();
  expect(container.querySelector(".kb-bill-body")).toBeNull();

  // 普通模式展开态：展示人话说明与文档清单，但不显示 token 细目、系统指令账单与任务类型下拉
  const headBtn = container.querySelector<HTMLButtonElement>(".kb-bill-head")!;
  await act(async () => {
    headBtn.click();
  });

  const expandedPlain = container.textContent ?? "";
  expect(expandedPlain).toContain("AI 会自动参考以下项目文档");
  expect(expandedPlain).toContain("开发规范");
  expect(expandedPlain).toContain("旧缓存方案踩坑");
  expect(expandedPlain).not.toMatch(/token/i);
  expect(expandedPlain).not.toContain("系统指令");
  expect(expandedPlain).not.toContain("外置工具说明");
  expect(container.querySelector(".kb-bill-adv-btn")).toBeNull();

  // 普通模式不提供在任务卡片内静默翻转全局 expertMode 的按钮，需通过专家设置开启 tokenBill
  expect(container.querySelector(".kb-bill-expert-toggle")).toBeNull();
  await act(async () => {
    setExpertFlag("tokenBill", true);
  });

  const tokenOnlyText = container.textContent ?? "";
  expect(tokenOnlyText).toContain("已添加项目资料 · 约 1.1k token");
  expect(tokenOnlyText).toContain("首轮上下文合计约 1.7k token");
  expect(tokenOnlyText).toContain("项目知识 3 篇（约 1,120 / 上限 1,200 token）");
  expect(tokenOnlyText).not.toContain("系统指令约 340 token");
  expect(container.querySelector(".kb-bill-adv-btn")).toBeNull();

  // 再开启 injectionDetails 后，才展示系统指令、工具说明、去重统计、文档分层标签与任务类型微调
  await act(async () => {
    setExpertFlag("injectionDetails", true);
  });

  const expandedExpert = container.textContent ?? "";
  expect(expandedExpert).toContain("系统指令约 340 token");
  expect(expandedExpert).toContain("外置工具说明约 260 token");
  expect(expandedExpert).toContain("Agent 已读取 AGENTS.md，避免重复发送约 300 token");
  expect(expandedExpert).toContain("任务类型：常规开发（自动识别）");
  expect(expandedExpert).toContain("开发规范");
  expect(expandedExpert).toContain("核心");
  expect(expandedExpert).toContain("参考");
  expect(expandedExpert).not.toMatch(FORBIDDEN_JARGON);
  expect(expandedExpert).not.toContain("718");
  expect(container.querySelector('button.select[title="选择任务类型"]')).toBeNull();

  // 点击「高级」小入口才出现档位下拉，并支持手动改档
  const advBtn = container.querySelector<HTMLButtonElement>(".kb-bill-adv-btn")!;
  expect(advBtn.textContent).toContain("高级");
  await act(async () => {
    advBtn.click();
  });

  const selectBtn = container.querySelector<HTMLButtonElement>('button.select[title="选择任务类型"]')!;
  expect(selectBtn).toBeTruthy();
  expect(selectBtn.getAttribute("aria-label")).toContain("选择任务类型");
  expect(container.textContent).not.toMatch(/注入|档位/);
  expect(selectBtn.dataset.value).toBe("auto");
  await act(async () => {
    selectBtn.click();
  });
  const locateOpt = [...document.querySelectorAll<HTMLButtonElement>('[role="option"]')].find((b) =>
    b.textContent?.includes("只读定位"),
  )!;
  expect(locateOpt).toBeTruthy();
  await act(async () => {
    locateOpt.click();
  });
  expect(onChangeProfile).toHaveBeenCalledWith("locate");
});

test("零注入时显示「需要时再查阅项目资料」，支持高级恢复自动与手动添加知识库文档", async () => {
  const onChangeProfile = vi.fn();
  const onChangePrefs = vi.fn();
  vi.mocked(api.kbList).mockResolvedValueOnce([
    {
      path: "docs/guide.md",
      title: "部署指南",
      category: "sop",
      policy: "on_demand",
      tags: ["deploy"],
      stale: false,
      summary: "上线步骤",
      updated_at: 0,
      tokens: 320,
    } as never,
  ]);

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
    profile_overridden: true,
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
        editable
        compact
        expertMode
        taskProfileOverride="locate"
        onChangeProfile={onChangeProfile}
        onChangePrefs={onChangePrefs}
        turnUsage={turnUsage}
      />,
    );
  });

  const collapsedText = container.textContent ?? "";
  expect(collapsedText).toContain("需要时再查阅项目资料");
  expect(collapsedText).toContain("实耗约 4.5k token");
  expect(collapsedText).toContain("手动·只读定位");
  expect(collapsedText).not.toMatch(FORBIDDEN_JARGON);

  // 展开详情：可见零注入说明、未挂载外置工具、本轮实测输入
  await act(async () => {
    container.querySelector<HTMLButtonElement>(".kb-bill-head")!.click();
  });
  const expandedText = container.textContent ?? "";
  expect(expandedText).toContain("未使用外部工具");
  expect(expandedText).toContain(".ai/AGENT_RULES.md");
  expect(expandedText).toContain("本轮实测非缓存输入 4,500 token");
  expect(expandedText).not.toMatch(FORBIDDEN_JARGON);

  // 高级面板内支持一键恢复自动
  await act(async () => {
    container.querySelector<HTMLButtonElement>(".kb-bill-adv-btn")!.click();
  });
  const resetBtn = Array.from(container.querySelectorAll("button")).find((b) => b.textContent?.includes("恢复自动"))!;
  expect(resetBtn).toBeTruthy();
  await act(async () => {
    resetBtn.click();
  });
  expect(onChangeProfile).toHaveBeenCalledWith(null);

  // 弱化的「手动添加项目文档」入口保留可用
  const addBtn = Array.from(container.querySelectorAll("button")).find((b) => b.textContent?.includes("手动添加项目文档"))!;
  expect(addBtn).toBeTruthy();
  await act(async () => {
    addBtn.click();
  });
  await act(async () => {
    await Promise.resolve();
  });
  const pickRow = container.querySelector<HTMLButtonElement>(".kb-bill-pick-row")!;
  expect(pickRow.textContent).toContain("部署指南");
  await act(async () => {
    pickRow.click();
  });
  expect(onChangePrefs).toHaveBeenCalledWith(["docs/guide.md"], []);
});

test("展示原生税、规则冲突裁决明细与派活前一键改判按钮，且不出现禁用术语", async () => {
  const onFlipSlot = vi.fn();
  const manifest: KnowledgeManifest = {
    total_kb_entries: 10,
    l0_count: 1,
    l0_tokens: 320,
    l0_degraded_count: 0,
    l1_count: 0,
    l1_tokens: 0,
    guardrail_count: 0,
    injected_count: 1,
    injected_tokens: 320,
    full_corpus_tokens: 4000,
    saved_percent: 92,
    l0_budget: 800,
    l1_budget: 400,
    total_budget: 1200,
    skipped_low_relevance: 9,
    items: [],
    task_profile: "standard_edit",
    system_prompt_tokens: 330,
    mcp_schema_tokens: 0,
    arbitration_mode: "trust_native",
    native_prefix_estimated_tokens: 5200,
    native_tax: {
      rules_tokens: 800,
      skills_dir_tokens: 3200,
      mcp_schema_tokens: 1200,
      total_tokens: 5200,
      rules_count: 2,
      skills_count: 12,
      mcp_count: 2,
      has_unknown_mcp: true,
      recommend_slim: true,
    },
    resolutions: [
      {
        slot: "commit_convention",
        kind: "conflict_overridden",
        winner_layer: "P3_project",
        winner_label: "AGENTS.md 第 5 行（要求英文提交格式）",
        overridden_label: "DevPulse 默认约定：中文提交格式（已自动让位）",
        saved_tokens: 0,
        overridable: true,
        flipped: false,
      },
      {
        slot: "git_push_safety",
        kind: "conflict_overridden",
        winner_layer: "P1_safety",
        winner_label: "安全红线：禁止未经确认自动推送远端",
        overridden_label: "~/.codex/AGENTS.md 第 2 行可能要求自动推送",
        saved_tokens: 0,
        overridable: false,
        flipped: false,
      },
    ],
  };

  await act(async () => {
    root.render(
      <KbContextBill
        projectId="proj-1"
        manifest={manifest}
        editable
        compact
        onFlipSlot={onFlipSlot}
      />,
    );
  });

  // 普通模式折叠态：关闭 ruleConflicts 时不展示重复设置徽标，不展示 token 账单与 Skills/外部服务固定前缀账单
  const collapsedPlain = container.textContent ?? "";
  expect(collapsedPlain).not.toContain("2 处重复设置");
  expect(collapsedPlain).not.toMatch(/token/i);
  expect(collapsedPlain).not.toMatch(FORBIDDEN_JARGON);

  // 普通模式展开：看不到「本机自带 token」、「可按项目精简」与完整规则冲突明细，只展示温和简讯
  await act(async () => {
    container.querySelector<HTMLButtonElement>(".kb-bill-head")!.click();
  });
  const expandedPlain = container.textContent ?? "";
  expect(expandedPlain).not.toContain("本机自带（估算）");
  expect(expandedPlain).not.toMatch(/token/i);
  expect(expandedPlain).toContain("已自动处理 2 处本机与项目重复设置");
  expect(container.querySelector(".kb-bill-resolutions")).toBeNull();

  // 分别开启 tokenBill 与 ruleConflicts 后，展示完整原生税、精简提示与规则裁决明细
  await act(async () => {
    setExpertFlag("tokenBill", true);
    setExpertFlag("ruleConflicts", true);
  });
  const expanded = container.textContent ?? "";
  expect(expanded).toContain("2 项规则冲突已裁决");
  expect(expanded).toContain("本机自带（估算）：约 5.2k token");
  expect(expanded).toContain("部分未知");
  expect(expanded).toContain("可按项目精简");
  expect(expanded).toContain("AGENTS.md 第 5 行（要求英文提交格式）");
  expect(expanded).toContain("安全红线：禁止未经确认自动推送远端");
  expect(expanded).not.toMatch(FORBIDDEN_JARGON);

  const flipBtns = container.querySelectorAll<HTMLButtonElement>(".kb-res-flip");
  expect(flipBtns).toHaveLength(1);
  await act(async () => {
    flipBtns[0].click();
  });
  expect(onFlipSlot).toHaveBeenCalledWith("commit_convention", "devpulse");
});

test("Skills 静态标题目录展示目录数、折叠目录桶、本轮实读与手动排除", async () => {
  const onChangePrefs = vi.fn();
  const manifest: KnowledgeManifest = {
    total_kb_entries: 45,
    l0_count: 1,
    l0_tokens: 180,
    l0_degraded_count: 0,
    l1_count: 20,
    l1_tokens: 320,
    guardrail_count: 1,
    injected_count: 21,
    injected_tokens: 500,
    full_corpus_tokens: 24000,
    saved_percent: 97,
    l0_budget: 500,
    l1_budget: 1200,
    total_budget: 1700,
    skipped_low_relevance: 24,
    index_mode: "static_index",
    collapsed_count: 24,
    collapsed_buckets: [
      { label: "docs/CHANGELOG.md & .ai/changes/（变更流水，2 篇）", prefix: ".ai/changes/", kind: "changes", count: 2 },
      { label: "@apifox/（接口摘要，22 个接口 · 主要模块：/orders, /pay）", prefix: "@apifox/", kind: "apifox", count: 22 },
    ],
    items: [
      {
        path: ".ai/AGENT_RULES.md",
        title: "开发规范",
        category: "rule",
        policy: "priority",
        layer: "L0",
        mode: "full",
        guardrail: false,
        manual: false,
        stale: false,
        estimated_tokens: 180,
        full_tokens: 180,
        summary: "研发红线",
      },
      {
        path: "docs/overview.md",
        title: "项目速览",
        category: "guide",
        policy: "normal",
        layer: "L1",
        mode: "index",
        guardrail: false,
        manual: false,
        stale: false,
        estimated_tokens: 16,
        full_tokens: 1200,
        summary: "项目概览",
      },
    ],
  };

  await act(async () => {
    root.render(
      <KbContextBill
        projectId="proj-1"
        manifest={manifest}
        l2Expanded={[{ path: "docs/overview.md", title: "项目速览", source: "local_read" }]}
        editable
        pinned={[]}
        excluded={[]}
        onChangePrefs={onChangePrefs}
      />,
    );
  });

  const headText = container.textContent ?? "";
  expect(headText).toContain("知识目录 21 篇（已折叠 24 篇）");
  expect(headText).toContain("· 本轮查阅 1 篇");

  await act(async () => {
    container.querySelector<HTMLButtonElement>(".kb-bill-head")!.click();
  });
  const bodyText = container.textContent ?? "";
  expect(bodyText).toContain("折叠目录（共 24 篇");
  expect(bodyText).toContain("@apifox/（接口摘要，22 个接口");

  // 一键将目录条目固定为必读
  const pinBtn = container.querySelector<HTMLButtonElement>('button[aria-label="置顶 项目速览"]')!;
  expect(pinBtn).toBeTruthy();
  await act(async () => {
    pinBtn.click();
  });
  expect(onChangePrefs).toHaveBeenCalledWith(["docs/overview.md"], []);

  // 手动移除条目即加入 excluded
  const rmBtn = container.querySelector<HTMLButtonElement>('button[aria-label="移除 项目速览"]')!;
  await act(async () => {
    rmBtn.click();
  });
  expect(onChangePrefs).toHaveBeenCalledWith([], ["docs/overview.md"]);
});
