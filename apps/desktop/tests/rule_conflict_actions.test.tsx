// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

import {
  api,
  type AgentDiscovery,
  type AgentExtensionOverrides,
  type AgentNativeProfile,
  type EngineSettings,
  type KnowledgeManifest,
  type RuleResolutionEntry,
} from "../src/api";
import { KbContextBill } from "../src/components/KbContextBill";
import { setAllExpertFlags, setExpertFlag } from "../src/expertMode";
import { AgentsSection } from "../src/pages/AgentsSection";
import { actions, getState } from "../src/store";

const FORBIDDEN_JARGON = /Tier-[AB]|\bL[012]\b|\bMCP\b|devpulse_kb|跳过低相关|省\s*\d+%/i;

let el: HTMLDivElement;
let root: Root;

beforeEach(() => {
  localStorage.clear();
  setAllExpertFlags(false);
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});

afterEach(async () => {
  await act(async () => root.unmount());
  el.remove();
  vi.restoreAllMocks();
});

const skillConflict: RuleResolutionEntry = {
  slot: "skill_sop_overlap",
  kind: "conflict_overridden",
  winner_layer: "P4_user_global",
  winner_label: "生效 Skill `deploy`（~/.claude/skills/deploy/SKILL.md）",
  winner_source_path: "~/.claude/skills/deploy/SKILL.md",
  winner_raw_path: "/Users/dev/.claude/skills/deploy/SKILL.md",
  overridden_label: "同名被遮蔽 Skill `deploy`（.claude/skills/deploy/SKILL.md）",
  overridden_source_path: ".claude/skills/deploy/SKILL.md",
  overridden_raw_path: "/repo/.claude/skills/deploy/SKILL.md",
  saved_tokens: 0,
  overridable: false,
  flipped: false,
  conflict_key: "skill_sop_overlap|deploy|/users/dev/.claude/skills/deploy/skill.md|/repo/.claude/skills/deploy/skill.md",
  disable_target_kind: "skill_path",
  disable_target_value: "/repo/.claude/skills/deploy/SKILL.md",
};

const baseManifest = (overrides: Partial<KnowledgeManifest> = {}): KnowledgeManifest => ({
  total_kb_entries: 12,
  l0_count: 1,
  l0_tokens: 300,
  l0_degraded_count: 0,
  l1_count: 0,
  l1_tokens: 0,
  guardrail_count: 0,
  injected_count: 1,
  injected_tokens: 300,
  full_corpus_tokens: 4000,
  saved_percent: 92,
  l0_budget: 800,
  l1_budget: 400,
  total_budget: 1200,
  skipped_low_relevance: 11,
  items: [],
  task_profile: "standard_edit",
  system_prompt_tokens: 300,
  mcp_schema_tokens: 0,
  resolutions: [skillConflict],
  ignored_conflicts: [],
  ...overrides,
});

const findBtn = (text: string) =>
  [...el.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes(text));

test("新任务页冲突卡片提供四个可执行动作，且处理后提示消失、忽略可撤销，不泄露禁用术语", async () => {
  const onDisableShadowed = vi.fn();
  const onRevealConflictPaths = vi.fn();
  const onIgnoreConflict = vi.fn();
  const onUndoIgnoreConflict = vi.fn();
  const onOpenProjectSlim = vi.fn();

  await act(async () => {
    root.render(
      <KbContextBill
        projectId="proj-alpha"
        agentId="claude"
        manifest={baseManifest()}
        editable
        compact
        onDisableShadowed={onDisableShadowed}
        onRevealConflictPaths={onRevealConflictPaths}
        onIgnoreConflict={onIgnoreConflict}
        onUndoIgnoreConflict={onUndoIgnoreConflict}
        onOpenProjectSlim={onOpenProjectSlim}
      />,
    );
  });

  expect(el.textContent).not.toContain("1 处重复设置");
  expect(el.textContent).not.toMatch(FORBIDDEN_JARGON);

  await act(async () => el.querySelector<HTMLButtonElement>(".kb-bill-head")!.click());
  expect(el.textContent).not.toMatch(FORBIDDEN_JARGON);
  // 规则冲突明细默认关闭，仅显示温和提示，不静默翻转全局专家模式；开启 ruleConflicts 后展开 4 个动作
  expect(el.querySelector('[data-testid="kb-conflict-brief"]')).not.toBeNull();
  await act(async () => setExpertFlag("ruleConflicts", true));
  expect(el.textContent).toContain("1 项规则冲突已裁决");

  // 1. 保留生效版并停用被遮蔽版
  await act(async () => findBtn("保留生效版并停用被遮蔽版")!.click());
  expect(onDisableShadowed).toHaveBeenCalledWith(skillConflict);

  // 2. 打开两处文件位置对比
  await act(async () => findBtn("打开两处文件位置对比")!.click());
  expect(onRevealConflictPaths).toHaveBeenCalledWith([
    "/Users/dev/.claude/skills/deploy/SKILL.md",
    "/repo/.claude/skills/deploy/SKILL.md",
  ]);

  // 3. 忽略此冲突
  await act(async () => findBtn("忽略此冲突")!.click());
  expect(onIgnoreConflict).toHaveBeenCalledWith(skillConflict);

  // 4. 按项目精简入口直达
  await act(async () => findBtn("按项目精简")!.click());
  expect(onOpenProjectSlim).toHaveBeenCalledWith("skills");

  // 5. 忽略后冲突提示胶囊消失，并可在展开明细中一键撤销忽略
  await act(async () => {
    root.render(
      <KbContextBill
        projectId="proj-alpha"
        agentId="claude"
        manifest={baseManifest({
          resolutions: [],
          ignored_conflicts: [
            {
              key: skillConflict.conflict_key!,
              label: "生效 Skill `deploy` ← 同名被遮蔽 Skill `deploy`",
              winner_path: skillConflict.winner_raw_path,
              loser_path: skillConflict.overridden_raw_path,
            },
          ],
        })}
        editable
        compact
        onUndoIgnoreConflict={onUndoIgnoreConflict}
      />,
    );
  });

  expect(el.textContent).not.toContain("处重复设置");
  expect(el.textContent).not.toContain("项规则冲突已裁决");
  expect(el.textContent).toContain("已忽略的冲突（1 项）");
  await act(async () => findBtn("撤销忽略")!.click());
  expect(onUndoIgnoreConflict).toHaveBeenCalledWith(skillConflict.conflict_key);
});

test("按项目精简直达设置页时自动展开目标 Agent、定位项目覆盖视角，并支持差量停用与撤销忽略", async () => {
  const agents = [
    { id: "claude", name: "Claude Code", builtin: true, enabled: true, found: true, vendor: "Anthropic", binary_path: "/bin/claude" },
  ] as AgentDiscovery[];
  let storedOv: AgentExtensionOverrides = { global: {}, projects: {} };

  const makeProfile = (): AgentNativeProfile => {
    const scope = storedOv.projects["proj-alpha"]?.claude;
    const disabledPaths = new Set(scope?.disabled_skill_paths ?? []);
    const ignoredKeys = new Set((scope?.ignored_conflicts ?? []).map((i) => i.key));
    const isShadowDisabled = disabledPaths.has("/repo/.claude/skills/deploy/SKILL.md");
    const conflictKey = skillConflict.conflict_key!;
    return {
      agent_id: "claude",
      project_id: "proj-alpha",
      watch_fingerprint: "fp-2",
      capability: {
        tier: "hard_isolation",
        badge: "硬隔离",
        can_toggle_skills: true,
        can_toggle_mcp: true,
        note: "差量启停",
      },
      rules: [],
      skills: [
        {
          name: "deploy",
          description: "发布",
          path: "~/.claude/skills/deploy/SKILL.md",
          raw_path: "/Users/dev/.claude/skills/deploy/SKILL.md",
          source: "user_global",
          shadowed_by: null,
          dir_tokens: 30,
          body_tokens: 100,
          native_enabled: true,
          effective_enabled: true,
          overridden: false,
        },
        {
          name: "deploy",
          description: "发布",
          path: ".claude/skills/deploy/SKILL.md",
          raw_path: "/repo/.claude/skills/deploy/SKILL.md",
          source: "shadowed",
          shadowed_by: "user_global:~/.claude/skills/deploy/SKILL.md",
          dir_tokens: 30,
          body_tokens: 100,
          native_enabled: true,
          effective_enabled: false,
          overridden: isShadowDisabled,
        },
      ],
      mcps: [],
      total_rules_tokens: 0,
      total_skills_dir_tokens: 30,
      total_mcp_schema_tokens: 0,
      has_unknown_mcp_tools: false,
      scanned_at_ms: 1700000000000,
      conflicts:
        isShadowDisabled || ignoredKeys.has(conflictKey)
          ? []
          : [
              {
                area: "skills",
                kind: "skill_shadowed",
                title: "同名 Skill：deploy",
                winner: "~/.claude/skills/deploy/SKILL.md",
                winner_path: "/Users/dev/.claude/skills/deploy/SKILL.md",
                loser: ".claude/skills/deploy/SKILL.md",
                loser_path: "/repo/.claude/skills/deploy/SKILL.md",
                advice: "可直接保留生效版并停用被遮蔽版",
                conflict_key: conflictKey,
                disable_target_kind: "skill_path",
                disable_target_value: "/repo/.claude/skills/deploy/SKILL.md",
              },
            ],
    };
  };

  vi.spyOn(api, "agentsScan").mockResolvedValue(agents);
  vi.spyOn(api, "agentsList").mockResolvedValue([]);
  vi.spyOn(api, "agentsCheckVersions").mockResolvedValue([]);
  vi.spyOn(api, "agentProfileInspect").mockImplementation(async () => makeProfile());
  vi.spyOn(api, "agentExtensionOverridesGet").mockImplementation(async () => structuredClone(storedOv));
  const saveSpy = vi.spyOn(api, "agentExtensionOverridesSave").mockImplementation(async (aid, pid, scope) => {
    if (pid) {
      storedOv.projects[pid] = { ...(storedOv.projects[pid] ?? {}), [aid]: scope };
    } else {
      storedOv.global[aid] = scope;
    }
    return structuredClone(storedOv);
  });
  const revealSpy = vi.spyOn(api, "revealAgentConflictPaths").mockResolvedValue(2);
  vi.spyOn(api, "listProjects").mockResolvedValue([
    { id: "proj-alpha", name: "核心仓", local_path: "/repo", space_id: "me" } as never,
  ]);
  await actions.refreshProjects();

  await act(async () => {
    root.render(
      <AgentsSection
        s={{} as EngineSettings}
        save={vi.fn()}
        initialAgentId="claude"
        initialProjectId="proj-alpha"
        initialTab="conflicts"
        focusAt={1}
      />,
    );
  });

  // 自动展开目标 Agent 且切到项目覆盖视角 + 冲突页签
  const scopeSel = el.querySelector<HTMLButtonElement>('button.select[title="选择配置视角"]')!;
  expect(scopeSel.dataset.value).toBe("proj-alpha");
  expect(el.textContent).toContain("同名 Skill：deploy");

  // 打开两处文件位置对比
  await act(async () => findBtn("打开两处文件位置对比")!.click());
  expect(revealSpy).toHaveBeenCalledWith(
    "claude",
    ["/Users/dev/.claude/skills/deploy/SKILL.md", "/repo/.claude/skills/deploy/SKILL.md"],
    "proj-alpha",
  );

  // 忽略后冲突消失，撤销忽略后恢复
  await act(async () => findBtn("忽略此冲突")!.click());
  expect(el.textContent).toContain("该项目没有发现冲突");
  expect(el.textContent).toContain("已忽略的冲突");

  await act(async () => findBtn("撤销忽略")!.click());
  expect(el.textContent).toContain("同名 Skill：deploy");

  // 保留生效版并停用被遮蔽版（仅写入 disabled_skill_paths，不动 disabled_skills）
  await act(async () => findBtn("保留生效版并停用被遮蔽版")!.click());
  expect(saveSpy).toHaveBeenLastCalledWith(
    "claude",
    "proj-alpha",
    expect.objectContaining({
      disabled_skills: [],
      disabled_skill_paths: ["/repo/.claude/skills/deploy/SKILL.md"],
    }),
  );
  expect(el.textContent).toContain("该项目没有发现冲突");
  expect(getState().view).toBeDefined();
});
