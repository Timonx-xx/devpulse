import { AgentSetup } from "../components/AgentSetup";
import { AgentProbePanel, useStagedAgentProbe } from "../components/AgentProbeView";
import { AgentReadyGuardBanner, checkLocalAgentReadiness } from "../components/AgentReadyGuard";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { agentDisplayName } from "../agent";
import { api, errText, timeAgo, type AgentOverrideScope, type AgentProbe, type AgentReadinessReport, type CodexProbe, type IgnoredConflictEntry, type KnowledgeManifest, type PilotEnvCheck, type RuleResolutionEntry, type TaskGlance, type TaskProfile } from "../api";
import { actions, activeSpaceOf, activeTeamOf, getState, scopedProjectsOf, scopedTasksOf, toast, toastError, useStore } from "../store";
import { ReadyLine } from "../components/ReadyLine";
import { Icon } from "../components/Icon";
import { RawReason } from "../components/RawReason";
import { openFeedbackDialog } from "../components/FeedbackDialog";
import { HumanErrorCard } from "../components/PilotChecklist";
import { OnboardingWizard } from "../components/OnboardingWizard";
import { TaskRequirementModal, type DraftRequirementValue } from "../components/DriftWidgets";
import { KbContextBill } from "../components/KbContextBill";
import { confirmDialog } from "../components/Modals";
import { Select } from "../components/Select";
import { AttachStrip, useAttachments } from "../components/Attach";
import { AgentMark } from "../components/AgentMark";
import { AgentPicker, invalidateModelsCache, ModelPicker, useAgentModel } from "../components/ModelPicker";
import { Toolbar } from "../components/Toolbar";
import { buildPilotFunnel, humanizePilotError, probeHint, type PilotActionKind, type PilotStage } from "../pilot";
import { projectOptions, validProjectId } from "../projects";
import { RECHECK_MS, agentState, codexState, probeWithRetry } from "../agentProbe";
import {
  completeOnboarding,
  dismissSampleTasks,
  enableNewUserSampleTasks,
  getSampleTasksState,
  needsOnboarding,
  sampleTasksForMode,
  shouldShowSampleTasks,
  takePilotReopen,
  type SampleTasksState,
  type SampleTaskTemplate,
} from "../onboarding";
import { computeNewTaskCanvasLayout, selectContinuableTasks, type NewTaskCanvasLayout } from "../newTaskLayout";
import { branchProtectionNotice, notifyProjectBindResult, preflightRawLines } from "../workspaceMode";

// 探测结果只缓存「已就绪」；未就绪的结论随时可能过期，每次进入都重新探测
let probeCache: CodexProbe | null = null;
let envCheckCache: PilotEnvCheck | null = null;
const agentProbeCache: Record<string, AgentProbe> = {};

export function resetPilotPageCaches() {
  probeCache = null;
  envCheckCache = null;
  for (const k of Object.keys(agentProbeCache)) delete agentProbeCache[k];
}

export async function addProjectFlow(
  onError?: (raw: string) => void,
  opts?: { skipScaffoldPrompt?: boolean },
): Promise<string | null> {
  const dir = await open({ directory: true, multiple: false, title: "选择 Git 仓库" });
  if (!dir || Array.isArray(dir)) return null;
  try {
    const st = getState();
    const activeSpace = activeSpaceOf(st);
    const settings = st.settings ?? await api.getSettings().catch(() => null);
    const p = await api.addProject(dir, activeSpace?.id ?? null);
    await actions.refreshProjects();
    if (settings?.auto_scaffold_kb) {
      notifyProjectBindResult(p, { action: "add", suffix: "已检查项目模板" });
      return p.id;
    }
    notifyProjectBindResult(p, { action: "add" });
    if (opts?.skipScaffoldPrompt) return p.id;
    const ds = await api.projectDocs(p.id).catch(() => null);
    if (ds && !ds.has_kb_dirs) {
      const ok = await confirmDialog(
        `为 ${p.name} 创建项目模板？`,
        <p>将在 <code>.ai/</code> 和 <code>docs/</code> 添加规范和文档模板，已有文件不会被覆盖。</p>,
        { okText: "创建模板" },
      );
      if (ok) {
        const created = await api.scaffoldDocs(p.id);
        if (created.length) toast("已创建项目模板", created.join("、"), "success");
      }
    }
    return p.id;
  } catch (e) {
    const raw = errText(e);
    onError?.(raw);
    const hint = humanizePilotError(raw, "project");
    toast("添加项目失败", hint.summary, "error");
    return null;
  }
}

export function NewTaskPage({
  initialProject,
  initialScratch,
  initialPrompt,
  initialBaseRef,
  fromCapsule,
  fromFeishu,
}: {
  initialProject?: string;
  initialScratch?: boolean;
  initialPrompt?: string;
  initialBaseRef?: string;
  fromCapsule?: { source?: import("../api").TaskSource; id?: string; spaceId?: string; no: number; title: string; note?: string };
  fromFeishu?: { author?: string | null; itemId: string; externalId?: string | null; tableId?: string | null; sourceKind?: string | null; title: string; sourceUrl: string; bindingTitle: string; tableName?: string | null; itemType: string };
}) {
  const spaceProjects = useStore(scopedProjectsOf);
  const activeSpace = useStore(activeSpaceOf);
  const activeTeam = useStore(activeTeamOf);
  const inTeam = activeSpace?.kind === "team";
  // 团队空间拆开「中心团队项目」与「本地检出」：免仓库成员可直接选用全部已授权中心项目；个人空间仍只列本地项目
  const projects = useMemo(
    () => (inTeam ? spaceProjects : spaceProjects.filter((p) => !!p.local_path)),
    [spaceProjects, inTeam],
  );
  const agents = useStore((s) => s.agents);
  const discovered = useStore((s) => s.discoveredAgents);
  const settings = useStore((s) => s.settings);
  const allTasks = useStore((s) => s.tasks);
  const tasksLoaded = useStore((s) => s.tasksLoaded);
  const spaceTasks = useStore(scopedTasksOf);
  const briefs = useStore((s) => s.briefs);
  const unread = useStore((s) => s.unread);
  const pendingApprovals = useStore((s) => s.pendingApprovals);

  const [sampleTasksState, setSampleTasksState] = useState<SampleTasksState>(getSampleTasksState);

  useEffect(() => {
    if (tasksLoaded && allTasks.length > 0 && sampleTasksState !== "dismissed") {
      setSampleTasksState(dismissSampleTasks());
    }
  }, [tasksLoaded, allTasks.length, sampleTasksState]);

  const glanceCandidateIds = useMemo(
    () =>
      [...spaceTasks]
        .filter((t) => !t.archived_at && t.status !== "active" && !t.scratch && !!t.project_id)
        .sort((a, b) => (b.last_activity_at ?? b.updated_at ?? 0) - (a.last_activity_at ?? a.updated_at ?? 0))
        .slice(0, 6)
        .map((t) => t.id),
    [spaceTasks],
  );
  const glanceCandidateKey = glanceCandidateIds.join(",");
  const [glances, setGlances] = useState<Record<string, TaskGlance | null>>({});

  useEffect(() => {
    if (!glanceCandidateIds.length || typeof api.taskGlance !== "function") {
      setGlances({});
      return;
    }
    let alive = true;
    Promise.all(
      glanceCandidateIds.map((id) =>
        Promise.resolve(api.taskGlance(id))
          .then((g) => [id, g] as const)
          .catch(() => [id, null] as const),
      ),
    ).then((entries) => {
      if (!alive) return;
      const next: Record<string, TaskGlance | null> = {};
      for (const [id, g] of entries) next[id] = g;
      setGlances(next);
    });
    return () => {
      alive = false;
    };
  }, [glanceCandidateKey]);

  const continuableTasks = useMemo(
    () =>
      selectContinuableTasks({
        tasks: spaceTasks,
        briefs,
        unread,
        pendingApprovals,
        glances,
      }),
    [spaceTasks, briefs, unread, pendingApprovals, glances],
  );

  const enabledAgents = useMemo(() => agents.filter((a) => a.enabled), [agents]);
  const defaultAgentId = useMemo(() => {
    // 去掉默认 codex：仅在用户上次明确选用过且该 Agent 当前仍已启用（若已扫描则已安装）时沿用，否则留空由用户明确选择
    const saved = localStorage.getItem("dp.lastAgent")?.trim();
    if (saved && enabledAgents.some((a) => a.id === saved)) {
      const disc = discovered.find((d) => d.id === saved);
      if (!disc || disc.found) return saved;
    }
    return "";
  }, [enabledAgents, discovered]);

  const [agentId, setAgentId] = useState<string>(defaultAgentId);
  const { choice: modelChoice, setChoice: onChangeModel, prepare: prepareModel, models } = useAgentModel(agentId);
  const [readinessGuard, setReadinessGuard] = useState<AgentReadinessReport | null>(null);
  const [checkingReadiness, setCheckingReadiness] = useState(false);

  const [projectId, setProjectId] = useState<string>(initialProject ?? localStorage.getItem("dp.lastProject") ?? "");
  const [scratch, setScratch] = useState(!!initialScratch);
  const [inPlace, setInPlace] = useState(false);
  const [readOnly, setReadOnly] = useState(!!fromFeishu);
  const [baseRef, setBaseRef] = useState<string | null>(initialBaseRef ?? null);
  const [prompt, setPrompt] = useState(initialPrompt ?? "");
  const [kbPlan, setKbPlan] = useState<KnowledgeManifest | null>(null);
  const [kbPlanRev, setKbPlanRev] = useState(0);
  const [pinnedKb, setPinnedKb] = useState<string[]>([]);
  const [excludedKb, setExcludedKb] = useState<string[]>([]);
  const [taskProfileOverride, setTaskProfileOverride] = useState<TaskProfile | null>(null);
  const [slotOverrides, setSlotOverrides] = useState<Record<string, string>>({});
  const lastKbRevRef = useRef(0);
  const [reqDraft, setReqDraft] = useState<DraftRequirementValue | null>(null);
  const [reqModalOpen, setReqModalOpen] = useState(false);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [probe, setProbe] = useState<CodexProbe | null>(probeCache);
  const [otherProbe, setOtherProbe] = useState<AgentProbe | null>(() => agentProbeCache[defaultAgentId] ?? null);
  const [agentProbing, setAgentProbing] = useState(false);
  const manualProbe = useStagedAgentProbe(agentId);
  const [manualRechecking, setManualRechecking] = useState(false);
  const [agentsScanning, setAgentsScanning] = useState(false);
  const [envCheck, setEnvCheck] = useState<PilotEnvCheck | null>(envCheckCache);
  const [envChecking, setEnvChecking] = useState(false);
  const [envError, setEnvError] = useState<string | null>(null);
  const [lastFailure, setLastFailure] = useState<{ stage: PilotStage; raw: string } | null>(null);
  /** null 表示首装标记还没读到，此时不弹引导 */
  const [onboarding, setOnboarding] = useState<boolean | null>(null);
  const [pilotForcedOpen, setPilotForcedOpen] = useState(takePilotReopen);
  const att = useAttachments();
  const autoScaffolded = useRef(new Set<string>());
  const scrollRef = useRef<HTMLDivElement>(null);
  const stageRef = useRef<HTMLDivElement>(null);
  const [canvasLayout, setCanvasLayout] = useState<NewTaskCanvasLayout>(() => computeNewTaskCanvasLayout(0, 0));
  const [stageHeight, setStageHeight] = useState<number>(0);

  useLayoutEffect(() => {
    const scrollEl = scrollRef.current;
    const stageEl = stageRef.current;
    if (!scrollEl || !stageEl) return;

    const measureViewport = () => {
      const w = scrollEl.clientWidth;
      const h = scrollEl.clientHeight;
      if (w > 0 && h > 0) {
        const next = computeNewTaskCanvasLayout(w, h);
        setCanvasLayout((prev) =>
          prev.scale === next.scale && prev.stageWidth === next.stageWidth && prev.narrow === next.narrow ? prev : next,
        );
      }
    };

    const measureStage = () => {
      const h = stageEl.offsetHeight;
      if (h > 0) setStageHeight((prev) => (prev === h ? prev : h));
    };

    measureViewport();
    measureStage();

    if (typeof ResizeObserver !== "undefined") {
      const roScroll = new ResizeObserver(measureViewport);
      const roStage = new ResizeObserver(measureStage);
      roScroll.observe(scrollEl);
      roStage.observe(stageEl);
      window.addEventListener("resize", measureViewport);
      return () => {
        roScroll.disconnect();
        roStage.disconnect();
        window.removeEventListener("resize", measureViewport);
      };
    }

    window.addEventListener("resize", measureViewport);
    return () => window.removeEventListener("resize", measureViewport);
  }, []);

  useEffect(() => {
    const onReopen = () => { takePilotReopen(); setPilotForcedOpen(true); };
    void needsOnboarding().then((v) => setOnboarding((cur) => cur ?? v));
    window.addEventListener("dp-pilot-reopen", onReopen);
    return () => window.removeEventListener("dp-pilot-reopen", onReopen);
  }, []);

  const runEnvCheck = async (force = false) => {
    if (!force && envCheckCache) {
      setEnvCheck(envCheckCache);
      return;
    }
    if (!api.pilotEnvCheck) return;
    setEnvChecking(true);
    setEnvError(null);
    try {
      const res = await api.pilotEnvCheck();
      envCheckCache = res;
      setEnvCheck(res);
    } catch (e) {
      setEnvError(errText(e));
    } finally {
      setEnvChecking(false);
    }
  };

  useEffect(() => {
    void runEnvCheck(false);
  }, []);

  useEffect(() => {
    if (discovered.length === 0) {
      setAgentsScanning(true);
      actions.scanAgents().catch(() => {}).finally(() => setAgentsScanning(false));
    }
  }, [discovered.length]);

  useEffect(() => {
    if (agentId && enabledAgents.length > 0 && !enabledAgents.some((a) => a.id === agentId)) {
      setAgentId(defaultAgentId);
    } else if (!agentId && defaultAgentId) {
      setAgentId(defaultAgentId);
    }
  }, [enabledAgents, agentId, defaultAgentId]);

  const agentFound = Boolean(agentId) && Boolean(discovered.find((d) => d.id === agentId)?.found);
  const probeRun = useRef(0);
  /** quiet：后台复检，期间保留当前结论不闪动 */
  const runProbe = async (quiet = false) => {
    if (!agentId) {
      setAgentProbing(false);
      return;
    }
    const run = ++probeRun.current;
    const alive = () => probeRun.current === run;
    if (!quiet) setAgentProbing(true);
    if (agentId === "codex") {
      const p = quiet ? await api.codexProbe().catch(() => null) : await probeWithRetry(() => api.codexProbe(), codexState, alive);
      if (!alive()) return;
      probeCache = p && codexState(p) === "ready" ? p : null;
      if (p) {
        setProbe(p);
        actions.setAgentProbe?.("codex", {
          id: "codex",
          name: "Codex",
          driver: "codex_app_server",
          found: p.found,
          ok: codexState(p) === "ready",
          state: codexState(p),
          binary_path: p.binary_path,
          version: p.version,
          account_summary: p.account_type,
          protocol_info: p.app_server_ok ? "codex app-server JSON-RPC" : null,
          capabilities: [],
          error: p.error,
          elapsed_ms: p.elapsed_ms,
        });
      }
    } else {
      const p = quiet ? await api.agentProbe(agentId).catch(() => null) : await probeWithRetry(() => api.agentProbe(agentId), agentState, alive);
      if (!alive()) return;
      if (p && agentState(p) === "ready") agentProbeCache[agentId] = p; else delete agentProbeCache[agentId];
      if (p) {
        setOtherProbe(p);
        actions.setAgentProbe?.(agentId, p);
      }
    }
    setAgentProbing(false);
  };

  useEffect(() => {
    if (!agentId) {
      setProbe(null);
      setOtherProbe(null);
      setAgentProbing(false);
      return;
    }
    const cached = agentId === "codex" ? probeCache : agentProbeCache[agentId];
    if (agentId === "codex") setProbe(probeCache); else setOtherProbe(cached as AgentProbe ?? null);
    if (!cached && agentFound) void runProbe();
    else setAgentProbing(false);
    return () => { probeRun.current++; };
  }, [agentId, agentFound]);

  // 来自飞书/胶囊跳转入新建任务页时，若尚未选定或本机无就绪 Agent，主动前置提示引导绑定/选择，不静默报错
  useEffect(() => {
    if (!fromFeishu && !fromCapsule) return;
    let alive = true;
    void checkLocalAgentReadiness(agentId || null).then((rep) => {
      if (!alive) return;
      if (!rep.selected_ready) setReadinessGuard(rep);
    });
    return () => {
      alive = false;
    };
  }, [fromFeishu?.itemId, fromCapsule?.id]);

  useEffect(() => {
    setProjectId((cur) => validProjectId(projects, cur));
  }, [projects, projectId]);

  const selectedProject = useMemo(() => projects.find((p) => p.id === projectId) ?? null, [projects, projectId]);
  const hasLocalRepo = !!selectedProject?.local_path;
  const selectedPreflight = selectedProject?.worktree_preflight ?? null;
  const worktreeDegraded = hasLocalRepo && (
    selectedProject?.default_workspace_mode === "in_place" ||
    (!!selectedPreflight && !selectedPreflight.supported)
  );
  const [recheckingWorktree, setRecheckingWorktree] = useState(false);
  const lastBoundDefaultRef = useRef<string>("");

  // 切换项目、绑定目录或重检预检后，自动同步默认工作方式（不覆盖同一状态下的手动切换）
  useEffect(() => {
    if (!selectedProject) return;
    const key = `${selectedProject.id}|${selectedProject.local_path ?? ""}|${selectedProject.default_workspace_mode ?? ""}|${selectedProject.worktree_preflight?.checked_at ?? ""}`;
    if (lastBoundDefaultRef.current === key) return;
    lastBoundDefaultRef.current = key;
    setInPlace(selectedProject.default_workspace_mode === "in_place");
  }, [selectedProject]);

  const bindOptionalCheckout = async () => {
    if (!selectedProject) return;
    const dir = await open({ directory: true, multiple: false, title: `为「${selectedProject.name}」选择本地目录` });
    if (!dir || Array.isArray(dir)) return;
    try {
      const bound = await api.bindProjectPath(selectedProject.id, dir);
      await actions.refreshProjects();
      notifyProjectBindResult(bound, { action: "bind" });
    } catch (e) {
      toastError(e, "绑定目录失败");
    }
  };

  const recheckSelectedWorktree = async () => {
    if (!selectedProject || !hasLocalRepo || recheckingWorktree) return;
    setRecheckingWorktree(true);
    try {
      const updated = await api.recheckProjectWorktree(selectedProject.id);
      await actions.refreshProjects();
      const pf = updated.worktree_preflight;
      if (pf && !pf.supported) {
        setInPlace(true);
        toast("独立工作区仍不可用", pf.reason ?? "继续默认使用「直接改原项目目录」", "warn");
      } else {
        setInPlace(false);
        toast("独立工作区已恢复可用", `${updated.name} 已切回「独立副本（推荐）」`, "success");
      }
    } catch (e) {
      toastError(e, "重新检测独立工作区失败");
    } finally {
      setRecheckingWorktree(false);
    }
  };

  useEffect(() => {
    if (!projectId || scratch || !hasLocalRepo || !settings?.auto_scaffold_kb || autoScaffolded.current.has(projectId)) return;
    let off = false;
    api.projectDocs(projectId).then(async (d) => {
      if (off || d.has_kb_dirs || autoScaffolded.current.has(projectId)) return;
      autoScaffolded.current.add(projectId);
      try {
        const created = await api.scaffoldDocs(projectId);
        if (created.length) toast("已自动创建项目模板", created.join("、"), "success");
      } catch {
        /* 忽略自动创建失败，可在项目知识库页手动初始化 */
      }
    }).catch(() => {});
    return () => { off = true; };
  }, [projectId, scratch, hasLocalRepo, settings?.auto_scaffold_kb]);

  // 切换项目时重置手动增删清单、改档与槽位改判偏好
  useEffect(() => {
    setPinnedKb([]);
    setExcludedKb([]);
    setTaskProfileOverride(null);
    setSlotOverrides({});
  }, [projectId]);

  // 预览 L0-L3 分级上下文账单（Agent 三级 × 任务五档 + 手动增删 + 改档胶囊 + 冲突显性化）
  useEffect(() => {
    if (scratch || !projectId || settings?.knowledge_off) {
      setKbPlan(null);
      return;
    }
    let off = false;
    const immediate = lastKbRevRef.current !== kbPlanRev;
    lastKbRevRef.current = kbPlanRev;
    const t = setTimeout(
      () =>
        api
          .kbPlan(projectId, prompt, {
            pinned: pinnedKb,
            excluded: excludedKb,
            agent: agentId,
            readOnly,
            taskProfile: taskProfileOverride ?? "auto",
            hasRequirementLink: !!reqDraft,
            isCapsuleRelay: !!fromCapsule,
            slotOverrides,
          })
          .then((m) => !off && setKbPlan(m))
          .catch(() => !off && setKbPlan(null)),
      immediate ? 0 : 260,
    );
    return () => {
      off = true;
      clearTimeout(t);
    };
  }, [prompt, projectId, scratch, settings?.knowledge_off, pinnedKb, excludedKb, agentId, readOnly, taskProfileOverride, reqDraft, fromCapsule, slotOverrides, kbPlanRev]);

  const mutateAgentOverrideScope = async (
    updater: (cur: AgentOverrideScope) => AgentOverrideScope,
    okTitle: string,
    okBody: string,
  ) => {
    try {
      const ov = await api.agentExtensionOverridesGet();
      const targetProject = projectId || null;
      const empty: AgentOverrideScope = {
        disabled_skills: [],
        disabled_skill_paths: [],
        disabled_rule_paths: [],
        disabled_mcps: [],
        disabled_mcp_paths: [],
        readonly_marked_mcps: [],
        arbitration_mode: null,
        slot_overrides: {},
        ignored_conflicts: [],
      };
      const base: AgentOverrideScope = targetProject
        ? (ov.projects?.[targetProject]?.[agentId] ?? empty)
        : (ov.global?.[agentId] ?? empty);
      const next = updater({
        ...empty,
        ...base,
        disabled_skills: [...(base.disabled_skills ?? [])],
        disabled_skill_paths: [...(base.disabled_skill_paths ?? [])],
        disabled_rule_paths: [...(base.disabled_rule_paths ?? [])],
        disabled_mcps: [...(base.disabled_mcps ?? [])],
        disabled_mcp_paths: [...(base.disabled_mcp_paths ?? [])],
        readonly_marked_mcps: [...(base.readonly_marked_mcps ?? [])],
        slot_overrides: { ...(base.slot_overrides ?? {}) },
        ignored_conflicts: [...(base.ignored_conflicts ?? [])],
      });
      await api.agentExtensionOverridesSave(agentId, targetProject, next);
      setKbPlanRev((v) => v + 1);
      toast(okTitle, okBody, "success");
    } catch (e) {
      toastError(e, "更新规则冲突设置失败");
    }
  };

  const handleDisableShadowed = async (entry: RuleResolutionEntry) => {
    if (!entry.disable_target_kind || !entry.disable_target_value) return;
    const val = entry.disable_target_value;
    const norm = (s: string) => s.trim().replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
    await mutateAgentOverrideScope(
      (cur) => {
        if (entry.disable_target_kind === "skill_path") {
          if (!cur.disabled_skill_paths!.some((p) => norm(p) === norm(val))) cur.disabled_skill_paths!.push(val);
        } else if (entry.disable_target_kind === "rule_path") {
          if (!cur.disabled_rule_paths!.some((p) => norm(p) === norm(val))) cur.disabled_rule_paths!.push(val);
        } else if (entry.disable_target_kind === "mcp_path") {
          if (!cur.disabled_mcp_paths!.some((p) => norm(p) === norm(val))) cur.disabled_mcp_paths!.push(val);
        } else if (entry.disable_target_kind === "mcp_name") {
          if (!cur.disabled_mcps.includes(val)) cur.disabled_mcps.push(val);
        }
        return cur;
      },
      "已保留生效版并停用被遮蔽版",
      "仅保存在 DevPulse 差量启停中，未删除文件也未改写原生配置",
    );
  };

  const handleRevealConflictPaths = async (paths: string[]) => {
    try {
      const n = await api.revealAgentConflictPaths(agentId, paths, projectId || null);
      toast(n >= 2 ? `已打开 ${n} 处文件位置对比` : "已打开文件位置", undefined, "success");
    } catch (e) {
      toastError(e, "打开文件位置失败");
    }
  };

  const handleIgnoreConflict = async (entry: RuleResolutionEntry) => {
    const key =
      entry.conflict_key?.trim() ||
      `${entry.slot}|${entry.winner_raw_path ?? entry.winner_source_path ?? ""}|${entry.overridden_raw_path ?? entry.overridden_source_path ?? ""}`;
    const ignored: IgnoredConflictEntry = {
      key,
      label: `${entry.winner_label} ← ${entry.overridden_label}`,
      winner_path: entry.winner_raw_path ?? entry.winner_source_path ?? null,
      loser_path: entry.overridden_raw_path ?? entry.overridden_source_path ?? null,
    };
    await mutateAgentOverrideScope(
      (cur) => ({
        ...cur,
        ignored_conflicts: [...(cur.ignored_conflicts ?? []).filter((i) => i.key !== key), ignored],
      }),
      "已忽略此冲突",
      "同名同路径冲突将不再提示，可在展开明细或设置中随时撤销",
    );
  };

  const handleUndoIgnoreConflict = async (conflictKey: string) => {
    try {
      const ov = await api.agentExtensionOverridesGet();
      const targetProject = projectId || null;
      const cleanScope = (scope?: AgentOverrideScope): AgentOverrideScope | null => {
        if (!scope?.ignored_conflicts?.some((i) => i.key === conflictKey)) return null;
        return {
          ...scope,
          ignored_conflicts: scope.ignored_conflicts.filter((i) => i.key !== conflictKey),
        };
      };
      if (targetProject) {
        const nextProj = cleanScope(ov.projects?.[targetProject]?.[agentId]);
        if (nextProj) await api.agentExtensionOverridesSave(agentId, targetProject, nextProj);
      }
      const nextGlobal = cleanScope(ov.global?.[agentId]);
      if (nextGlobal) await api.agentExtensionOverridesSave(agentId, null, nextGlobal);
      setKbPlanRev((v) => v + 1);
      toast("已撤销忽略该冲突", "若冲突仍存在将重新提示", "success");
    } catch (e) {
      toastError(e, "撤销忽略失败");
    }
  };

  const handleOpenProjectSlim = (tab: "rules" | "skills" | "mcp" | "conflicts" = "conflicts") => {
    actions.go({
      kind: "settings",
      pane: "engine",
      agentId,
      projectId: projectId || undefined,
      agentTab: tab,
      at: Date.now(),
    });
  };

  const chosen = models?.find((m) => (modelChoice.model ? m.id === modelChoice.model : m.is_default));
  const noImage = !!chosen && !chosen.images && att.list.some((a) => a.kind === "image");

  const activeDisc = agentId ? discovered.find((d) => d.id === agentId) : undefined;
  const activeCfg = agentId ? agents.find((a) => a.id === agentId) : undefined;
  const activeName = activeCfg?.name ?? agentDisplayName(agentId, agents);

  const onSelectAgent = (nextId: string) => {
    setAgentId(nextId);
    setReadinessGuard(null);
    if (nextId) localStorage.setItem("dp.lastAgent", nextId);
  };

  const recheckReadinessGuard = async () => {
    setCheckingReadiness(true);
    try {
      const rep = await checkLocalAgentReadiness(agentId || null, { refresh: true });
      setReadinessGuard(rep.selected_ready ? null : rep);
    } finally {
      setCheckingReadiness(false);
    }
  };

  const start = async (override?: {
    prompt?: string;
    scratch?: boolean;
    projectId?: string;
    readOnly?: boolean;
  }) => {
    const nextPrompt = override?.prompt ?? prompt;
    const nextScratch = override?.scratch ?? scratch;
    const nextProjectId = override?.projectId ?? projectId;
    const nextReadOnly = override?.readOnly ?? readOnly;
    const nextProject = projects.find((p) => p.id === nextProjectId) ?? null;
    const nextHasLocalRepo = !!nextProject?.local_path;
    if (!nextPrompt.trim() || busy || noImage) return;
    if (!nextScratch && !nextProjectId) {
      toast("请先选择项目", "或切换为临时会话", "warn");
      return;
    }

    // 派活前复用现有发现与登录检测校验 Agent 就绪态：未选择/未启用/未安装/未登录时先提示引导，不直接创建失败任务
    const currentProbeKnownReady =
      Boolean(agentId) &&
      (agentId === "codex"
        ? probe != null && codexState(probe) === "ready"
        : otherProbe?.id === agentId && agentState(otherProbe) === "ready");
    if (!agentId || !activeCfg?.enabled || !agentFound || !currentProbeKnownReady) {
      setCheckingReadiness(true);
      try {
        const localProbe: AgentProbe | null =
          agentId === "codex" && probe
            ? {
                id: "codex",
                name: "Codex",
                driver: "codex_app_server",
                found: probe.found,
                ok: codexState(probe) === "ready",
                state: codexState(probe),
                binary_path: probe.binary_path,
                version: probe.version,
                account_summary: probe.account_type,
                protocol_info: probe.app_server_ok ? "codex app-server JSON-RPC" : null,
                capabilities: [],
                error: probe.error,
                elapsed_ms: probe.elapsed_ms,
              }
            : otherProbe?.id === agentId
              ? otherProbe
              : null;
        const rep = await checkLocalAgentReadiness(agentId || null, { localProbe });
        if (!rep.selected_ready) {
          setReadinessGuard(rep);
          return;
        }
        setReadinessGuard(null);
      } finally {
        setCheckingReadiness(false);
      }
    }

    setBusy(true);
    setLastFailure(null);
    setReadinessGuard(null);
    try {
      localStorage.setItem("dp.lastProject", nextProjectId);
      localStorage.setItem("dp.lastAgent", agentId);
      const mc = await prepareModel();
      // Opus C6 / A3：从个人飞书文档转任务时，若目标项目关联了团队 Hub，自动按源记录/评论 ID 联动认领团队胶囊并回写飞书原表
      let linkedCapsule: { id: string; no: number; spaceId: string } | null = null;
      if (fromFeishu && !nextScratch && nextProject?.hub_project_id && activeTeam?.connected) {
        const ext = fromFeishu.externalId?.trim() ?? "";
        const isComment = fromFeishu.sourceKind === "comment" || fromFeishu.sourceKind === "mention" || fromFeishu.itemType === "comment" || fromFeishu.itemType === "mention";
        const [tblPart, recPart] = !isComment && ext.includes(":") ? ext.split(":", 2) : [fromFeishu.tableId ?? "", ext];
        const body = isComment
          ? { project_id: nextProject.hub_project_id, comment_id: ext }
          : { project_id: nextProject.hub_project_id, table_id: tblPart || fromFeishu.tableId || undefined, record_id: recPart || ext };
        if (ext) {
          try {
            const cbs = await api.hub<{ matched?: boolean; claimed?: boolean; capsule?: { id: string; no: number } }>(
              "POST",
              "/api/capsules/claim-by-source",
              body,
              activeTeam.space_id,
            );
            if (cbs?.matched && cbs.capsule?.id) {
              linkedCapsule = { id: cbs.capsule.id, no: cbs.capsule.no, spaceId: activeTeam.space_id };
              if (cbs.claimed) {
                toast(`已同步认领团队胶囊 #H-${cbs.capsule.no}`, "并已触发飞书原表负责人与状态回写", "success");
              }
            }
          } catch (e) {
            const msg = errText(e);
            if (msg.includes("409") || msg.includes("已由其他成员认领")) {
              toast("该飞书事项已被其他成员认领", msg, "warn");
              setBusy(false);
              return;
            }
          }
        }
      }
      const taskSource: import("../api").TaskSource = fromCapsule?.source
        ? {
            ...fromCapsule.source,
            capsule_id: fromCapsule.source.capsule_id ?? fromCapsule.id ?? null,
            capsule_no: fromCapsule.source.capsule_no ?? fromCapsule.no ?? null,
            space_id: fromCapsule.source.space_id ?? fromCapsule.spaceId ?? null,
          }
        : fromFeishu
          ? {
              kind: "feishu",
              name: fromFeishu.author,
              ...(linkedCapsule
                ? { capsule_id: linkedCapsule.id, capsule_no: linkedCapsule.no, space_id: linkedCapsule.spaceId }
                : {}),
            }
          : { kind: "desktop" };
      const d = await api.createTask(
        {
          source: taskSource,
          title: fromCapsule
            ? `#H-${fromCapsule.no} ${fromCapsule.title}`
            : linkedCapsule
              ? `#H-${linkedCapsule.no} ${fromFeishu!.title}`
              : fromFeishu
                ? fromFeishu.title
                : null,
          project_id: nextScratch ? null : nextProjectId,
          space_id: activeSpace?.id ?? null,
          scratch: nextScratch,
          in_place: nextHasLocalRepo ? inPlace : false,
          base_ref: !nextScratch && nextHasLocalRepo && !inPlace ? baseRef : null,
          engine: agentId,
        },
        nextPrompt,
        att.list.map((a) => a.path),
        mc.model,
        mc.effort,
        {
          read_only: nextReadOnly,
          pinned_kb: pinnedKb,
          excluded_kb: excludedKb,
          task_profile: taskProfileOverride,
          slot_overrides: slotOverrides,
        },
      );
      if (fromFeishu) {
        await api.feishuSetItemStatus(fromFeishu.itemId, "converted", d.task.id).catch(() => {});
        actions.refreshFeishuMentions().catch(() => {});
      }
      if (!nextScratch && reqDraft) {
        await api.driftTaskSpecSave({ task_id: d.task.id, ...reqDraft }).catch(() => {});
      } else if (!nextScratch && fromFeishu?.itemType === "requirement") {
        await api
          .driftTaskSpecSave({
            task_id: d.task.id,
            source: "feishu",
            requirement_title: fromFeishu.title,
            feishu_item_id: fromFeishu.itemId,
          })
          .catch(() => {});
      }
      setSampleTasksState(dismissSampleTasks());
      await actions.refresh();
      actions.go({ kind: "task", id: d.task.id });
    } catch (e) {
      const raw = errText(e);
      setLastFailure({ stage: "dispatch", raw });
      const hint = humanizePilotError(raw, "dispatch", {
        os: envCheck?.os,
        agentName: activeName,
        installHint: activeDisc?.install_hint,
        loginHint: activeDisc?.login_hint,
      });
      toast("启动任务失败", hint.title, "error");
      actions.refresh().catch(() => {});
    } finally {
      setBusy(false);
    }
  };

  const probeState = !agentId || agentProbing ? null : agentId === "codex" ? probe && codexState(probe) : otherProbe?.id === agentId ? agentState(otherProbe) : null;
  const agentHint = agentId && probeState && probeState !== "ready"
    ? probeHint(probeState, (agentId === "codex" ? probe?.error : otherProbe?.error) ?? null, {
        os: envCheck?.os, agentName: activeName,
        installHint: activeDisc?.install_hint ?? "", loginHint: activeDisc?.login_hint ?? "",
      })
    : null;
  // 未就绪时自动复检：登录或安装完成后回到窗口即恢复，不必手动点
  useEffect(() => {
    if (!agentId || !probeState || probeState === "ready") return;
    const again = () => { void runProbe(true); };
    window.addEventListener("focus", again);
    const timer = setInterval(again, RECHECK_MS);
    return () => { window.removeEventListener("focus", again); clearInterval(timer); };
  }, [probeState, agentId]);
  const otherMissing = Boolean(agentId) && Boolean(activeDisc) && !activeDisc!.found;

  const funnel = useMemo(
    () =>
      buildPilotFunnel({
        env: envCheck,
        envChecking,
        envError,
        discoveredAgents: discovered,
        agentsScanning,
        selectedAgentId: agentId,
        codexProbe: probe,
        agentProbe: otherProbe,
        agentProbing,
        projects,
        selectedProjectId: projectId,
        inTeam,
        scratch,
        tasks: allTasks,
        briefs,
        lastFailure,
      }),
    [envCheck, envChecking, envError, discovered, agentsScanning, agentId, probe, otherProbe, agentProbing, projects, projectId, inTeam, scratch, allTasks, briefs, lastFailure],
  );

  // 只在真首装或用户手动要求时显示；之后的检测异常用下方提示条说明，不再弹首装引导
  const showPilotChecklist = pilotForcedOpen || (onboarding === true && !funnel.firstTaskSucceeded);
  useEffect(() => {
    if (onboarding && funnel.firstTaskSucceeded) completeOnboarding().then(() => setOnboarding(false), () => {});
  }, [onboarding, funnel.firstTaskSucceeded]);

  const lastFailureHint = useMemo(
    () =>
      lastFailure
        ? humanizePilotError(lastFailure.raw, lastFailure.stage, {
            os: envCheck?.os,
            agentName: activeName,
            installHint: activeDisc?.install_hint,
            loginHint: activeDisc?.login_hint,
          })
        : null,
    [lastFailure, envCheck?.os, activeName, activeDisc?.install_hint, activeDisc?.login_hint],
  );

  const applyProbeOutcome = (res: AgentProbe) => {
    if (res.id === "codex") {
      const mapped: CodexProbe = {
        state: res.state ?? (res.ok ? "ready" : res.found ? "unavailable" : "not_found"),
        found: res.found,
        binary_path: res.binary_path,
        native: true,
        version: res.version,
        app_server_ok: res.ok,
        account_type: res.account_summary,
        plan_type: null,
        logged_in: res.ok,
        error: res.error,
        elapsed_ms: res.elapsed_ms,
      };
      probeCache = mapped.state === "ready" ? mapped : null;
      setProbe(mapped);
    } else {
      if (agentState(res) === "ready") agentProbeCache[res.id] = res;
      else delete agentProbeCache[res.id];
      setOtherProbe(res);
    }
  };

  const recheckPilot = async (relaxTimeout = false) => {
    if (manualRechecking || manualProbe.state.running) return;
    envCheckCache = null;
    probeCache = null;
    delete agentProbeCache[agentId];
    invalidateModelsCache(agentId);
    setManualRechecking(true);
    setAgentsScanning(true);
    try {
      const [, , res] = await Promise.all([
        runEnvCheck(true),
        actions.scanAgents(true).catch(() => []),
        manualProbe.runProbe({ relaxTimeout, notifyToast: true }),
      ]);
      if (res) {
        applyProbeOutcome(res);
        if (res.ok) setLastFailure(null);
      }
    } finally {
      setAgentsScanning(false);
      setManualRechecking(false);
    }
  };

  const handlePilotAction = async (kind: PilotActionKind) => {
    switch (kind) {
      case "recheck":
      case "repair_codex_config":
        await recheckPilot();
        break;
      case "enable_git_longpaths":
        try {
          const git = await api.gitEnableLongpaths();
          envCheckCache = envCheck ? { ...envCheck, git } : null;
          await runEnvCheck(true);
          if (git.longpaths_enabled) {
            setLastFailure(null);
            toast("已开启 Windows Git 长路径支持", "git config --global core.longpaths true 已生效", "success");
          } else {
            toast("长路径配置尚未生效", "请检查全局 .gitconfig 权限后在终端执行 git config --global core.longpaths true", "warn");
          }
        } catch (e) {
          toastError(e, "开启 Git 长路径失败");
        }
        break;
      case "open_agents":
        actions.go({ kind: "settings", pane: "engine" });
        break;
      case "enable_agents":
        try {
          await api.agentsEnableDetected();
          await actions.scanAgents();
          toast("已启用本机发现的 Agent", "现在可以直接派活了", "success");
        } catch (e) {
          toastError(e, "启用 Agent 失败");
        }
        break;
      case "add_project": {
        const id = await addProjectFlow((raw) => setLastFailure({ stage: "project", raw }));
        if (id) {
          setLastFailure(null);
          setProjectId(id);
        }
        break;
      }
      case "use_scratch":
        setScratch(true);
        setLastFailure(null);
        break;
      case "use_in_place":
        setInPlace(true);
        setLastFailure(null);
        toast("已切换为「直接改项目目录」", "现在可以重新发送任务", "info");
        break;
      case "open_team":
        actions.go({ kind: "team" });
        break;
      case "open_feedback":
        openFeedbackDialog({
          stage: lastFailure?.stage ?? (funnel.firstBlocker?.id === "git" ? "git" : funnel.firstBlocker?.id === "agent" ? "agent" : "dispatch"),
          category: funnel.firstTaskSucceeded ? "dispatch" : "onboarding",
          agentId,
          model: modelChoice.model ?? null,
          effort: modelChoice.effort ?? null,
          phenomenon: lastFailureHint?.summary ?? funnel.firstBlocker?.hint?.summary,
          hintSummary: lastFailureHint?.summary ?? funnel.firstBlocker?.hint?.summary,
          errorRaw: lastFailure?.raw ?? funnel.firstBlocker?.hint?.raw,
        });
        break;
    }
  };

  const dismissPilot = (allowNewUserSamples = false) => {
    const isFreshNewUser = onboarding === true && !pilotForcedOpen && allTasks.length === 0;
    if (allowNewUserSamples && isFreshNewUser) {
      setSampleTasksState(enableNewUserSampleTasks());
    }
    setPilotForcedOpen(false);
    setOnboarding(false);
    completeOnboarding().catch(() => {});
  };

  const handleDismissSampleTasks = () => {
    setSampleTasksState(dismissSampleTasks());
  };

  const applySampleTask = (sample: SampleTaskTemplate, runNow: boolean) => {
    const useScratch = sample.scratchOnly || (!projectId && !hasLocalRepo) || scratch;
    setScratch(useScratch);
    setReadOnly(sample.readOnly);
    setPrompt(sample.prompt);
    if (runNow) {
      setSampleTasksState(dismissSampleTasks());
    }
    if (showPilotChecklist) {
      dismissPilot(!runNow);
    }
    if (runNow) {
      void start({
        prompt: sample.prompt,
        scratch: useScratch,
        projectId: useScratch ? "" : projectId,
        readOnly: sample.readOnly,
      });
    } else {
      toast("已填入示例任务", "默认开启「先只读分析」，你可以直接发送或按需修改", "info");
    }
  };

  const showSampleTasks = shouldShowSampleTasks({
    tasksLoaded,
    onboarding,
    showPilotChecklist,
    totalTaskCount: allTasks.length,
    sampleState: sampleTasksState,
  });

  const sampleTemplates = useMemo(
    () => sampleTasksForMode(!scratch && hasLocalRepo, inTeam),
    [scratch, hasLocalRepo, inTeam],
  );

  const kbConflictCount = useMemo(
    () => (kbPlan?.resolutions ?? []).filter((r) => r.kind !== "dedup_skipped").length,
    [kbPlan],
  );
  const hasCustomOptions =
    scratch || readOnly || (!scratch && hasLocalRepo && inPlace) || (!scratch && !!reqDraft) ||
    pinnedKb.length > 0 || excludedKb.length > 0 || !!taskProfileOverride;

  const agentReady = !agentId
    ? false
    : probeState === "ready"
      ? true
      : agentProbing || probeState === "unavailable"
        ? null
        : probeState
          ? false
          : activeDisc && !activeDisc.found
            ? false
            : null;
  const gitBad = !!envCheck && !envCheck.git.ok;

  return (
    <div className="page newtask">
      <Toolbar title="新任务" />
      <div className="nt-scroll" ref={scrollRef} data-nt-scale={canvasLayout.scale.toFixed(3)}>
      <div
        className="nt-sizer"
        style={{
          width: `${canvasLayout.scaledWidth}px`,
          height: stageHeight > 0 ? `${Math.ceil(stageHeight * canvasLayout.scale)}px` : undefined,
        }}
      >
      <div
        ref={stageRef}
        className={"nt-stage" + (canvasLayout.narrow ? " narrow-stage" : "") + (showPilotChecklist ? " onboarding-mode" : "")}
        style={{
          width: `${canvasLayout.stageWidth}px`,
          transform: canvasLayout.scale !== 1 ? `scale(${canvasLayout.scale})` : undefined,
        }}
      >
      {showPilotChecklist ? (
        <div className="nt-onboarding-stage">
          <OnboardingWizard
            agents={agents}
            discovered={discovered}
            selectedAgentId={agentId}
            onSelectAgent={onSelectAgent}
            agentReady={agentReady}
            agentProbing={agentProbing}
            agentHint={agentHint}
            funnel={funnel}
            projects={projects}
            selectedProjectId={projectId}
            scratch={scratch}
            inTeam={inTeam}
            busy={busy || envChecking || agentsScanning || agentProbing || manualRechecking || manualProbe.state.running}
            onSelectProject={(id) => {
              setScratch(false);
              setProjectId(id);
              setLastFailure(null);
            }}
            onSelectScratch={() => {
              setScratch(true);
              setLastFailure(null);
            }}
            onAddProject={() => addProjectFlow((raw) => setLastFailure({ stage: "project", raw }), { skipScaffoldPrompt: true })}
            onAction={handlePilotAction}
            onOpenEnvCheck={() => actions.go({ kind: "settings", pane: "env_check" })}
            onOpenTeamConnect={() => actions.enterNewTeamConnect()}
            onApplySample={applySampleTask}
            onSkip={() => dismissPilot(true)}
          />
          {lastFailure && lastFailureHint && (
            <HumanErrorCard
              agentId={agentId}
              agentName={activeName}
              hint={lastFailureHint}
              stage={lastFailure.stage}
              onAction={handlePilotAction}
              onProbeResult={(res) => {
                applyProbeOutcome(res);
                if (res.ok) setLastFailure(null);
              }}
              onDismiss={() => setLastFailure(null)}
            />
          )}
        </div>
      ) : (
      <>
      <div className="nt-hero" data-tauri-drag-region>
        <AgentCluster current={agentId} />
        <h1 className="hero">
          {scratch ? "想聊什么？" : projects.length === 0 ? (inTeam ? "暂无可用的团队项目" : "先添加一个项目") : <>
            要在<Select
              label="项目"
              value={projectId}
              onChange={async (v) => { const id = v === "+" ? await addProjectFlow((raw) => setLastFailure({ stage: "project", raw })) : v; if (id) { setLastFailure(null); setProjectId(id); } }}
              options={[
                ...projectOptions(projects),
                ...(!inTeam ? [{ value: "+", label: "添加项目…" }] : []),
              ]}
            />里做什么？
          </>}
        </h1>
        {!scratch && projects.length === 0 && (
          inTeam ? (
            <div className="row-flex">
              <button className="btn primary" onClick={() => actions.go({ kind: "team" })}><Icon name="team" size={14} />前往团队项目</button>
              <button className="btn" onClick={() => setScratch(true)}>开始临时会话</button>
            </div>
          ) : (
            <button className="btn primary" onClick={async () => { const id = await addProjectFlow((raw) => setLastFailure({ stage: "project", raw })); if (id) { setLastFailure(null); setProjectId(id); } }}><Icon name="folder" size={14} />添加项目…</button>
          )
        )}
        {!scratch && projects.length === 0 && inTeam && (
          <p className="nt-note">请联系管理员授予项目访问权限，或先开始临时会话。</p>
        )}
        <ReadyLine
          projectId={selectedProject?.id ?? null}
          localPath={selectedProject?.local_path ?? null}
          scratch={scratch}
          agentName={agentId ? activeName : "未选择 Agent"}
          ready={agentReady}
          note={!agentId ? "请先选择或绑定 Agent" : agentProbing ? "检测中" : probeState === "unavailable" ? "状态未确认" : undefined}
          onBind={bindOptionalCheckout}
          onOpenDocs={selectedProject && !hasLocalRepo ? () => actions.go({ kind: "docs", projectId: selectedProject.id }) : undefined}
        />
      </div>
      <div className="nt-dock">
        {readinessGuard && (
          <AgentReadyGuardBanner
            report={readinessGuard}
            rechecking={checkingReadiness}
            onSelectAgent={(id) => onSelectAgent(id)}
            onRecheck={() => void recheckReadinessGuard()}
            onDismiss={() => setReadinessGuard(null)}
          />
        )}
        {lastFailure && lastFailureHint && (
          <HumanErrorCard
            agentId={agentId}
            agentName={activeName}
            hint={lastFailureHint}
            stage={lastFailure.stage}
            onAction={handlePilotAction}
            onProbeResult={(res) => {
              applyProbeOutcome(res);
              if (res.ok) setLastFailure(null);
            }}
            onDismiss={() => setLastFailure(null)}
          />
        )}
        {(manualProbe.state.running || manualProbe.state.result || manualProbe.state.error) && !lastFailure && (
          <AgentProbePanel
            agentId={agentId}
            agentName={activeName}
            running={manualProbe.state.running}
            elapsedMs={manualProbe.state.elapsedMs}
            stages={manualProbe.state.stages}
            coldStartRelaxed={manualProbe.state.coldStartRelaxed}
            result={manualProbe.state.result}
            error={manualProbe.state.error}
            compact
            onRetry={() => void recheckPilot(false)}
            onRetryRelaxed={() => void recheckPilot(true)}
            onOpenSettings={() => actions.go({ kind: "settings", pane: "engine", agentId })}
          />
        )}
        {!showPilotChecklist && gitBad && (
          <div className="banner warn">
            <Icon name="alert" />
            <span className="banner-t">{humanizePilotError(envCheck.git.error ?? "未检测到 Git", "git", { os: envCheck.os }).title}</span>
            <button className="btn small" disabled={manualRechecking} onClick={() => void recheckPilot(false)}>
              {manualRechecking ? <><span className="spin" />检测中…</> : "重新检测"}
            </button>
          </div>
        )}
        {!showPilotChecklist && agentHint && !otherMissing && !manualProbe.state.running && !manualProbe.state.result && (
          agentHint.category === "codex_config_corrupt" ? (
            <HumanErrorCard
              agentId={agentId}
              agentName={activeName}
              hint={agentHint}
              stage="agent"
              onAction={handlePilotAction}
              onProbeResult={applyProbeOutcome}
            />
          ) : (
            <div className={"banner " + (probeState === "unavailable" ? "info" : "warn")}>
              <Icon name="alert" />
              <span className="banner-t" title={agentHint.raw}>{agentHint.title}{!agentHint.command && `。${agentHint.summary}`}</span>
              {agentHint.command && <AgentSetup agentId={agentId} action={agentHint.category === "agent_missing" ? "install" : "login"} hint={agentHint.command} onRefresh={() => void recheckPilot(false)} />}
              <button className="btn small" disabled={manualRechecking} onClick={() => void recheckPilot(false)}>
                {manualRechecking ? <><span className="spin" />检测中…</> : "重新检测"}
              </button>
              <button className="btn small" onClick={() => actions.go({ kind: "settings", pane: "engine", agentId })}>管理 Agent</button>
            </div>
          )
        )}
        {!showPilotChecklist && otherMissing && (
          <div className="banner warn">
            <Icon name="alert" />
            <span className="banner-t">未找到 {activeName}，也可在设置中指定路径或切换 Agent。</span>
            <AgentSetup agentId={agentId} action="install" hint={activeDisc!.install_hint} onRefresh={recheckPilot} />
            <button className="btn small" onClick={() => actions.go({ kind: "settings", pane: "engine" })}>去设置</button>
          </div>
        )}
        {fromCapsule && (
          <div className="inline-advice">
            <Icon name="relay" />
            <span className="banner-t">
              来自胶囊 <b>#H-{fromCapsule.no}</b> {fromCapsule.title}
              {baseRef && !inPlace && <> · 起始版本：<code>{baseRef.length > 12 && /^[0-9a-f]+$/i.test(baseRef) ? baseRef.slice(0, 8) : baseRef}</code></>}
              {fromCapsule.note && <span className="muted"> — {fromCapsule.note}</span>}
            </span>
            {baseRef && !inPlace && <button className="btn small" onClick={() => setBaseRef(null)}>改用当前版本</button>}
          </div>
        )}
        {fromFeishu && (
          <div className="inline-advice">
            <Icon name="link" />
            <span className="banner-t">
              来自飞书文档 <b>{fromFeishu.bindingTitle}</b>
              {fromFeishu.tableName && <> · 子表 <b>{fromFeishu.tableName}</b></>}
              {" · "}{fromFeishu.title}（已附原文和字段，创建后自动关联任务状态）
            </span>
            <button className="btn small" onClick={() => openUrl(fromFeishu.sourceUrl).catch(toastError)}>打开飞书原文</button>
          </div>
        )}
        {scratch && <p className="nt-note">随便聊聊不会改动项目代码，关闭后自动清理；需要保留时可随时转为正式任务。</p>}
        {!scratch && hasLocalRepo && worktreeDegraded && (
          <div className="banner warn ws-mode-banner" data-testid="nt-worktree-fallback-banner" role="status">
            <Icon name="shield" size={15} />
            <div className="ws-fallback-body">
              <div className="ws-fallback-head">
                <strong>当前工作方式：直接改原项目目录（独立工作区不可用，已自动降级）</strong>
                {selectedPreflight?.current_branch && (
                  <code className="ws-branch-tag">{selectedPreflight.current_branch}</code>
                )}
                {selectedPreflight?.protected_branch && <span className="pill warn">受保护分支</span>}
              </div>
              <div className="ws-fallback-reason">
                {selectedPreflight?.reason ?? "当前目录暂不支持建立独立工作区，任务将直接在原项目目录运行。"}
              </div>
              <div className="ws-fallback-guard">
                {selectedPreflight?.branch_protection_notice ?? branchProtectionNotice(selectedPreflight?.current_branch).notice}
              </div>
              <RawReason lines={preflightRawLines(selectedPreflight)} />
            </div>
            <button
              type="button"
              className="btn small"
              data-testid="nt-recheck-worktree"
              disabled={recheckingWorktree}
              onClick={() => void recheckSelectedWorktree()}
            >
              {recheckingWorktree ? <><span className="spin" />检测中…</> : "重新检测"}
            </button>
          </div>
        )}
        {!scratch && hasLocalRepo && !worktreeDegraded && inPlace && (
          <div className="banner info small ws-mode-banner" data-testid="nt-inplace-branch-banner" role="status">
            <Icon name="shield" size={14} />
            <div className="ws-fallback-body">
              <div className="ws-fallback-head">
                <strong>当前工作方式：直接改原项目目录</strong>
                {selectedPreflight?.current_branch && (
                  <code className="ws-branch-tag">{selectedPreflight.current_branch}</code>
                )}
              </div>
              <div className="ws-fallback-guard">
                {selectedPreflight?.branch_protection_notice ?? branchProtectionNotice(selectedPreflight?.current_branch).notice}
              </div>
            </div>
          </div>
        )}
        <div className={"nt-card glass" + (att.over ? " over" : "")}>
          <AttachStrip list={att.list} onRemove={att.remove} />
          <textarea
            className="nt-prompt"
            autoFocus
            placeholder="描述要开发、调试或规划的任务，⌘/Ctrl + Enter 开始"
            value={prompt}
            onPaste={att.onPaste}
            onChange={(e) => setPrompt(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) start();
            }}
          />
          {((!scratch && hasLocalRepo && inPlace) || readOnly || scratch || (!scratch && reqDraft)) && (
            <div className="nt-active-flags" data-testid="nt-active-flags">
              {!scratch && hasLocalRepo && inPlace && (
                <span className={"nt-flag-chip" + (worktreeDegraded ? " warn" : "")}>
                  <Icon name="branch" size={12} />
                  <span>{worktreeDegraded ? "直接改原目录（已自动降级）" : "直接改当前目录"}</span>
                  {worktreeDegraded ? (
                    <button
                      type="button"
                      className="nt-flag-x"
                      aria-label="重新检测独立副本"
                      title="重新检测独立工作区"
                      onClick={() => void recheckSelectedWorktree()}
                    >
                      <Icon name="refresh" size={10} />
                    </button>
                  ) : (
                    <button type="button" className="nt-flag-x" aria-label="恢复独立副本" onClick={() => setInPlace(false)}>
                      <Icon name="x" size={10} />
                    </button>
                  )}
                </span>
              )}
              {readOnly && (
                <span className="nt-flag-chip">
                  <Icon name="shield" size={12} />
                  <span>先看方案，再动手改</span>
                  <button type="button" className="nt-flag-x" aria-label="取消只看方案" onClick={() => setReadOnly(false)}>
                    <Icon name="x" size={10} />
                  </button>
                </span>
              )}
              {scratch && (
                <span className="nt-flag-chip">
                  <Icon name="spark" size={12} />
                  <span>随便聊聊</span>
                  <button type="button" className="nt-flag-x" aria-label="切回项目任务" onClick={() => setScratch(false)}>
                    <Icon name="x" size={10} />
                  </button>
                </span>
              )}
              {!scratch && reqDraft && (
                <span className="nt-flag-chip accent">
                  <Icon name="shield" size={12} />
                  <button type="button" className="nt-flag-edit" onClick={() => setReqModalOpen(true)}>
                    需求 {reqDraft.requirement_id || reqDraft.requirement_title || "已关联"}
                    {reqDraft.acceptance_criteria.length > 0 ? ` · 验收 ${reqDraft.acceptance_criteria.length} 条` : ""}
                  </button>
                  <button type="button" className="nt-flag-x" aria-label="移除关联需求" onClick={() => setReqDraft(null)}>
                    <Icon name="x" size={10} />
                  </button>
                </span>
              )}
            </div>
          )}
          {noImage && <p className="att-warn"><Icon name="alert" size={13} />{chosen!.name} 不支持图片，请切换模型或移除图片</p>}
          <div className="nt-bar">
            <div className="bar-start">
              <button className="btn icon ghost attach" title="添加图片或文件" aria-label="添加图片或文件" onClick={att.choose}><Icon name="plus" size={18} /></button>
              <AgentPicker value={agentId} onChange={onSelectAgent} />
              <ModelPicker agentId={agentId} value={modelChoice} onChange={onChangeModel} />
            </div>
            <div className="bar-end">
              {prompt.length >= COUNT_FROM && <span className="cnt">{prompt.length.toLocaleString()} 字</span>}
              <button
                type="button"
                className={"nt-adv-trigger" + (advancedOpen ? " on" : "")}
                data-testid="nt-advanced-toggle"
                aria-expanded={advancedOpen}
                title={kbConflictCount > 0 ? `有 ${kbConflictCount} 处重复设置可整理，点击展开高级选项` : "展开执行方式与项目参考资料设置"}
                onClick={() => setAdvancedOpen((v) => !v)}
              >
                <Icon name="sliders" size={13} />
                <span>高级</span>
                {kbConflictCount > 0 ? (
                  <i className="nt-adv-dot warn" aria-hidden="true" />
                ) : hasCustomOptions ? (
                  <i className="nt-adv-dot" aria-hidden="true" />
                ) : null}
                <Icon name="chevron" size={11} className={"nt-adv-chev" + (advancedOpen ? " rot" : "")} />
              </button>
              <button className="btn primary send" title="开始" aria-label={busy ? "启动中" : "开始"} disabled={busy || !prompt.trim() || noImage} onClick={() => start()}>{busy ? <span className="spin" /> : <Icon name="arrowUp" />}</button>
            </div>
          </div>
        </div>
        {advancedOpen && (
          <div className="nt-adv-panel" data-testid="nt-advanced-panel">
            <div className="nt-ws">
              {!scratch && hasLocalRepo && (
                <Select
                  label="工作方式" icon="branch" value={inPlace ? "in_place" : "worktree"} onChange={(v) => setInPlace(v === "in_place")}
                  options={[
                    { value: "worktree", label: "独立副本（推荐）", hint: "在单独目录和分支修改，不影响当前代码" },
                    { value: "in_place", label: "直接改当前目录", hint: "改动直接写入当前文件夹" },
                  ]}
                />
              )}
              <label className="chip" title="AI 先排查原因并给出计划，你确认后再修改文件">
                <input type="checkbox" className="switch" checked={readOnly} onChange={(e) => setReadOnly(e.target.checked)} /> 先看方案，再动手改
              </label>
              <label className="chip" title="不绑定代码仓库，适合提问、试跑或草稿">
                <input type="checkbox" className="switch" checked={scratch} onChange={(e) => setScratch(e.target.checked)} /> 随便聊聊（不改项目）
              </label>
              {!scratch && (
                <button
                  type="button"
                  className={"btn small" + (reqDraft ? " on" : "")}
                  title="关联需求和验收标准，提交或合并前检查改动"
                  onClick={() => setReqModalOpen(true)}
                >
                  <Icon name="shield" size={13} />{reqDraft ? `需求 ${reqDraft.requirement_id || "已关联"}` : "关联需求"}
                </button>
              )}
            </div>
            {kbPlan && !scratch && (
              <div className="nt-kb-wrap">
                <KbContextBill
                  projectId={projectId}
                  agentId={agentId}
                  manifest={kbPlan}
                  pinned={pinnedKb}
                  excluded={excludedKb}
                  editable
                  compact
                  taskProfileOverride={taskProfileOverride}
                  onChangeProfile={setTaskProfileOverride}
                  onFlipSlot={(slot, nextSide) =>
                    setSlotOverrides((prev) => ({ ...prev, [slot]: nextSide }))
                  }
                  onDisableShadowed={handleDisableShadowed}
                  onRevealConflictPaths={handleRevealConflictPaths}
                  onIgnoreConflict={handleIgnoreConflict}
                  onUndoIgnoreConflict={handleUndoIgnoreConflict}
                  onOpenProjectSlim={handleOpenProjectSlim}
                  onChangePrefs={(nextPinned, nextExcluded) => {
                    setPinnedKb(nextPinned);
                    setExcludedKb(nextExcluded);
                  }}
                />
              </div>
            )}
          </div>
        )}
      </div>
      {(showSampleTasks || continuableTasks.length > 0) && (
        <div className={"nt-shelf" + (continuableTasks.length === 0 ? " empty-recent" : "")} data-testid="nt-shelf">
          {showSampleTasks && (
            <div className="nt-samples" data-testid="nt-sample-tasks" aria-label="安全示例任务">
              <div className="nt-samples-h">
                <div className="nt-samples-hl">
                  <span className="nt-samples-heading">试试示例任务</span>
                  <span className="nt-samples-sub">只看不改 · 点一下即可试跑</span>
                </div>
                <button
                  type="button"
                  className="nt-samples-dismiss"
                  data-testid="nt-samples-dismiss"
                  onClick={handleDismissSampleTasks}
                >
                  不再显示
                </button>
              </div>
              <div className="nt-sample-grid">
                {sampleTemplates.map((s) => (
                  <button
                    key={s.id}
                    type="button"
                    className="nt-sample-card"
                    onClick={() => applySampleTask(s, false)}
                  >
                    <div className="nt-sample-title">{s.title}</div>
                    <p className="nt-sample-desc">{s.desc}</p>
                    <div className="nt-sample-foot">
                      <span className="nt-sample-badge">{s.badge}</span>
                    </div>
                  </button>
                ))}
              </div>
            </div>
          )}
          {continuableTasks.length > 0 && (
            <div className="nt-recent" data-testid="nt-recent-tasks">
              <div className="nt-recent-h">
                <span>可继续的任务</span>
                <span>仅展示待确认、未提交改动或刚完成项</span>
              </div>
              <div className="nt-recent-list">
                {continuableTasks.map(({ task: t, kind, badge, nextStep }) => {
                  const proj = projects.find((p) => p.id === t.project_id) ?? spaceProjects.find((p) => p.id === t.project_id);
                  const dotCls = kind === "confirm" ? "attention" : kind === "uncommitted" ? "uncommitted" : "just-done";
                  return (
                    <button
                      key={t.id}
                      type="button"
                      className="nt-recent-item"
                      data-continuable-kind={kind}
                      onClick={() => actions.go({ kind: "task", id: t.id })}
                    >
                      <div className="nt-recent-top">
                        <span className={"nt-recent-dot " + dotCls} aria-hidden="true" />
                        <span className="nt-recent-t" title={t.title}>{t.title}</span>
                        <span className={"nt-recent-badge " + kind}>{badge}</span>
                      </div>
                      <div className="nt-recent-meta">
                        <span className="nt-recent-next">{nextStep}</span>
                        <span className="nt-recent-proj">{t.scratch ? "临时会话" : (proj?.name ?? "独立任务")}</span>
                        <time>{timeAgo(t.last_activity_at ?? t.updated_at)}</time>
                      </div>
                    </button>
                  );
                })}
              </div>
            </div>
          )}
        </div>
      )}
      </>
      )}
      </div>
      </div>
      </div>
      {reqModalOpen && (
        <TaskRequirementModal
          projectId={scratch ? null : projectId || null}
          initial={reqDraft}
          canDelete={!!reqDraft}
          onSave={(val) => setReqDraft(val)}
          onDelete={() => setReqDraft(null)}
          onClose={() => setReqModalOpen(false)}
        />
      )}
    </div>
  );
}

/** 字数较多时才显示计数，避免干扰短任务。 */
const COUNT_FROM = 200;

/** 已启用 Agent 的图标叠放，当前选中的在最前；点按进入 Agent 管理。 */
function AgentCluster({ current }: { current: string }) {
  const agents = useStore((s) => s.agents);
  const ids = [...new Set([current, ...agents.filter((a) => a.enabled).map((a) => a.id)])].filter(Boolean);
  if (!ids.length) return null;
  return (
    <>
      <button type="button" className="nt-agents" title="管理 Agent" aria-label={`管理 Agent，已启用 ${ids.length} 个`} onClick={() => actions.go({ kind: "settings", pane: "engine" })}>
        {ids.slice(0, 3).map((id, i) => <span key={id} className={"a" + i}><AgentMark engine={id} /></span>)}
        {ids.length > 3 && <span className="nt-more">+{ids.length - 3}</span>}
      </button>
      <span className="nt-cap">Agent</span>
    </>
  );
}
