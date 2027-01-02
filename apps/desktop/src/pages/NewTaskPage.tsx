import { AgentSetup } from "../components/AgentSetup";
import { AgentProbePanel } from "../components/AgentProbeView";
import { AgentReadyGuardBanner, checkLocalAgentReadiness } from "../components/AgentReadyGuard";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { scanReposFlow } from "../components/RepoScanDialog";
import { api, errText, type AgentOverrideScope, type AgentProbe, type AgentReadinessReport, type IgnoredConflictEntry, type KnowledgeManifest, type RuleResolutionEntry, type TaskProfile, type TaskSecurityPolicy } from "../api";
import { SecurityPolicyPicker } from "../components/SecurityPolicyPicker";
import { actions, activeSpaceOf, activeTeamOf, getState, scopedProjectsOf, toast, toastError, useStore } from "../store";
import { formatDeviceName } from "../deviceName";
import { HomeCenterpiece, HomeTopStatus } from "../components/HomeCenterpiece";
import { Icon } from "../components/Icon";
import { isMacUi } from "../macos";
import { RawReason } from "../components/RawReason";
import { openFeedbackDialog } from "../components/FeedbackDialog";
import { HumanErrorCard } from "../components/PilotChecklist";
import { TaskRequirementModal, type DraftRequirementValue } from "../components/DriftWidgets";
import { KbContextBill } from "../components/KbContextBill";
import { useExpertFlags } from "../expertMode";
import { confirmDialog } from "../components/Modals";
import { Select } from "../components/Select";
import { AttachStrip, useAttachments } from "../components/Attach";
import { AgentPicker, fetchModelsCached, ModelPicker, useAgentModel } from "../components/ModelPicker";
import { useMention } from "../components/MentionInput";
import { RelayPlanEditor } from "../components/RelayPlanEditor";
import { draftOf, draftProblem, parseRelay, planOf, ROLE_LABEL, type RelayDraft } from "../relay";
import { OpenItemsRow, useOpenItems } from "../components/OpenItems";
import { RaceAddButton, RaceRosterStrip } from "../components/RaceRosterStrip";
import { agentDisplayName } from "../agent";
import { choiceKey, loadChoice } from "../modelChoice";
import { MAX_LANES, newLane, openRace, rememberRaceFeishu, type RaceLane } from "../race";
import { Toolbar } from "../components/Toolbar";
import { usePane } from "../pane";
import { buildPilotFunnel, humanizePilotError, type PilotActionKind } from "../pilot";
import { projectOptions, validProjectId } from "../projects";
import { agentState, codexState } from "../agentProbe";
import {
  dismissSampleTasks,
  getSampleTasksState,
  sampleTasksForMode,
  shouldShowSampleTasks,
  takeSampleRun,
  type SampleTasksState,
  type SampleTaskTemplate,
} from "../onboarding";
import { useAgentReadiness, useSelectedAgent } from "../agentReadiness";
import { computeNewTaskCanvasLayout, type NewTaskCanvasLayout } from "../newTaskLayout";
import { branchProtectionNotice, notifyProjectBindResult, preflightRawLines } from "../workspaceMode";
import "../newTaskHome.css";

function useProjectBranch(projectId: string | null, localPath: string | null, scratch: boolean): string | null {
  const [branch, setBranch] = useState<string | null>(null);
  useEffect(() => {
    setBranch(null);
    if (scratch || !projectId || !localPath || typeof api.gitCurrentBranch !== "function") return;
    let live = true;
    const load = () =>
      void Promise.resolve(api.gitCurrentBranch(`project:${projectId}`)).then(
        (b) => { if (live) setBranch(b || null); },
        () => { if (live) setBranch(null); },
      );
    load();
    window.addEventListener("focus", load);
    return () => {
      live = false;
      window.removeEventListener("focus", load);
    };
  }, [projectId, localPath, scratch]);
  return branch;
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
  initialReadOnly,
  initialBaseRef,
  fromCapsule,
  fromFeishu,
}: {
  initialProject?: string;
  initialScratch?: boolean;
  initialPrompt?: string;
  initialReadOnly?: boolean;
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
  const discovered = useStore((s) => s.discoveredAgents);
  const settings = useStore((s) => s.settings);
  const allTasks = useStore((s) => s.tasks);
  const tasksLoaded = useStore((s) => s.tasksLoaded);
  const briefs = useStore((s) => s.briefs);

  const [sampleTasksState, setSampleTasksState] = useState<SampleTasksState>(getSampleTasksState);

  useEffect(() => {
    if (tasksLoaded && allTasks.length > 0 && sampleTasksState !== "dismissed") {
      setSampleTasksState(dismissSampleTasks());
    }
  }, [tasksLoaded, allTasks.length, sampleTasksState]);

  const { agentId, selectAgent } = useSelectedAgent();
  const externalBot=agentId.startsWith("bot:");
  const { choice: modelChoice, setChoice: onChangeModel, prepare: prepareModel, models } = useAgentModel(agentId);
  const [readinessGuard, setReadinessGuard] = useState<AgentReadinessReport | null>(null);
  const [checkingReadiness, setCheckingReadiness] = useState(false);

  const [projectId, setProjectId] = useState<string>(initialProject ?? localStorage.getItem("dp.lastProject") ?? "");
  const [scratch, setScratch] = useState(!!initialScratch);
  const [inPlaceChoice, setInPlace] = useState(false);
  // 同题赛马：第一路就是当前选择，这里只存额外加入的各路；为空时与普通任务完全一致
  const [extraLanes, setExtraLanes] = useState<RaceLane[]>([]);
  const racing = extraLanes.length > 0;
  const [verify, setVerify] = useState(false);
  const [carry, setCarry] = useState<string[]>([]);
  // 接力：多个 Agent 在同一工作区依次规划、执行、检查；与赛马互斥
  const [relay, setRelay] = useState<RelayDraft | null>(null);
  const [relayIgnored, setRelayIgnored] = useState(false);
  const promptRef = useRef<HTMLTextAreaElement>(null);
  const inPlace = inPlaceChoice && !racing;
  const machine = useStore((s) => formatDeviceName(s.deviceId ? s.devices[s.deviceId] : null, { id: s.deviceId, isLocal: true }));
  const [readOnly, setReadOnly] = useState(!!fromFeishu || !!initialReadOnly);
  const [securityPolicy, setSecurityPolicy] = useState<TaskSecurityPolicy | null>(null);
  const globalMode = settings?.mode ?? "auto";
  const effectivePolicy: TaskSecurityPolicy = readOnly ? "read_only" : (securityPolicy ?? globalMode);
  const handlePolicyChange = (next: TaskSecurityPolicy) => {
    if (next === "read_only") {
      setReadOnly(true);
      setSecurityPolicy("read_only");
    } else {
      setReadOnly(false);
      setSecurityPolicy(next);
    }
  };
  const [baseRef, setBaseRef] = useState<string | null>(initialBaseRef ?? null);
  const [prompt, setPrompt] = useState(initialPrompt ?? "");
  const mention = useMention(promptRef, prompt, setPrompt);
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
  const {
    probe, otherProbe, agentProbing, probeState, agentHint, agentReady,
    manualProbe, manualRechecking, agentsScanning,
    envCheck, envChecking, envError,
    lastFailure, setLastFailure,
    activeDisc, activeCfg, activeName, agentFound,
    applyProbeOutcome, recheck: recheckPilot, runAction,
  } = useAgentReadiness(agentId);
  const att = useAttachments();
  const autoScaffolded = useRef(new Set<string>());
  const scrollRef = useRef<HTMLDivElement>(null);
  const pane = usePane();
  const [canvasLayout, setCanvasLayout] = useState<NewTaskCanvasLayout>(() => computeNewTaskCanvasLayout(0));

  useLayoutEffect(() => {
    const scrollEl = scrollRef.current;
    if (!scrollEl) return;
    const measure = () => {
      const w = scrollEl.clientWidth;
      if (w <= 0) return;
      const next = computeNewTaskCanvasLayout(w);
      setCanvasLayout((prev) => (prev.stageWidth === next.stageWidth ? prev : next));
    };
    measure();
    const ro = typeof ResizeObserver !== "undefined" ? new ResizeObserver(measure) : null;
    ro?.observe(scrollEl);
    window.addEventListener("resize", measure);
    return () => {
      ro?.disconnect();
      window.removeEventListener("resize", measure);
    };
  }, []);

  // 来自飞书/胶囊跳转入新建任务页时，若尚未选定或本机无就绪 Agent，主动前置提示引导绑定/选择，不静默报错
  useEffect(() => {
    if (agentId.startsWith("bot:") || (!fromFeishu && !fromCapsule)) return;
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
  const currentBranch = useProjectBranch(selectedProject?.id ?? null, selectedProject?.local_path ?? null, scratch);
  const selectedPreflight = selectedProject?.worktree_preflight ?? null;
  const worktreeDegraded = hasLocalRepo && (
    selectedProject?.default_workspace_mode === "in_place" ||
    (!!selectedPreflight && !selectedPreflight.supported)
  );
  const lanes: RaceLane[] = racing ? [{ key: "main", engine: agentId, choice: modelChoice }, ...extraLanes] : [];
  const raceBlocked = racing && !scratch && worktreeDegraded ? "这个项目暂时不能建立独立工作区，无法赛马" : null;
  // 赛马、接力各有自己的结算；飞书提单与胶囊暂不接入核验
  const canVerify = !racing && !relay && !externalBot && !scratch && hasLocalRepo && !fromFeishu && !fromCapsule;
  const verifying = verify && canVerify;
  const [openItems, reloadOpenItems] = useOpenItems(projectId || null, canVerify);
  const carried = openItems.filter((i) => carry.includes(i.id)).map((i) => i.id);
  const relayBlocked = !relay ? null : scratch || !hasLocalRepo ? "接力要在绑定了本机 Git 仓库的项目里进行" : draftProblem(relay);
  const relayFound = useMemo(() => (relay || relayIgnored || !prompt.includes("@") ? null : parseRelay(prompt, mention.targets)), [prompt, mention.targets, relay, relayIgnored]);
  const openRelay = () => {
    setExtraLanes([]);
    setRelay(draftOf(relayFound, getState().agents ?? [], { engine: agentId, choice: modelChoice }, (reqDraft?.acceptance_criteria ?? []).map((c) => c.text)));
    if (relayFound) setPrompt(relayFound.goal);
  };
  const addLane = (lane: RaceLane) => {
    if (!agentId || relay) return;
    if (extraLanes.length + 2 > MAX_LANES) {
      toast(`最多 ${MAX_LANES} 路同题对比`, "先移除一路再添加", "warn");
      return;
    }
    setExtraLanes((l) => [...l, lane]);
  };
  const removeLane = (i: number) => {
    if (i > 0) return setExtraLanes((l) => l.filter((_, k) => k !== i - 1));
    // 移除第一路时由第二路顶上，成为当前选择
    const [next, ...rest] = extraLanes;
    promote.current = next;
    onSelectAgent(next.engine);
    setExtraLanes(rest);
  };
  const promote = useRef<RaceLane | null>(null);
  useEffect(() => {
    const p = promote.current;
    if (!p || p.engine !== agentId) return;
    promote.current = null;
    onChangeModel(p.choice);
  }, [agentId, extraLanes]);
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
      "仅保存在 Miaomo 差量启停中，未删除文件也未改写原生配置",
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

  const onSelectAgent = (nextId: string) => {
    selectAgent(nextId);
    setReadinessGuard(null);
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

  /** 逐棒核对能否运行，有问题时提示并返回 true。 */
  const relayProblem = async (d: RelayDraft) => {
    for (const id of new Set(d.legs.map((l) => l.engine))) {
      const rep = await checkLocalAgentReadiness(id).catch(() => null);
      if (rep?.selected_ready) continue;
      toast(`${agentDisplayName(id, getState().agents)} 尚未就绪`, "请先完成安装和登录，或给这一棒换一个 Agent", "warn");
      return true;
    }
    return false;
  };

  /** 逐路核对能否开赛，有问题时提示并返回 true。第一路由下方的就绪检查负责。 */
  const laneProblem = async () => {
    const hasImage = att.list.some((a) => a.kind === "image");
    for (const [i, l] of extraLanes.entries()) {
      const who = `#${i + 2} ${agentDisplayName(l.engine, getState().agents)}`;
      if (l.engine !== agentId) {
        const rep = await checkLocalAgentReadiness(l.engine).catch(() => null);
        if (!rep?.selected_ready) {
          toast(`${who} 尚未就绪`, "请先完成安装和登录，或从对比中移除", "warn");
          return true;
        }
      }
      if (hasImage) {
        const list = await fetchModelsCached(l.engine).catch(() => []);
        const m = list.find((x) => (l.choice.model ? x.id === l.choice.model : x.is_default));
        if (m && !m.images) {
          toast(`${who} 的模型不支持图片`, "请换一个模型，或移除图片", "warn");
          return true;
        }
      }
    }
    return false;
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
    if (!nextPrompt.trim() || busy || noImage || (racing && raceBlocked) || relayBlocked) return;
    if (relayFound) {
      // 写了接力却没点开：先展开给用户核对，不当成单个任务派出去
      openRelay();
      toast("已识别为接力", "请核对各棒后再开始", "info");
      return;
    }
    if (externalBot && nextScratch) { toast("Bot 需要授权项目","请先选择项目","warn"); return; }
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
    if (!relay && !agentId.startsWith("bot:") && (!agentId || !activeCfg?.enabled || !agentFound || !currentProbeKnownReady)) {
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
    if ((racing && (await laneProblem())) || (relay && (await relayProblem(relay)))) {
      setBusy(false);
      return;
    }
    try {
      localStorage.setItem("dp.lastProject", nextProjectId);
      localStorage.setItem("dp.lastAgent", agentId);
      const mc = relay ? modelChoice : await prepareModel();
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
            const cbs = await api.hub<{ matched?: boolean; claimed?: boolean; capsule?: { id: string; no: number }; collab?: { no: number } }>(
              "POST",
              "/api/capsules/claim-by-source",
              body,
              activeTeam.space_id,
            );
            if (cbs?.collab) {
              toast(`该需求由多人协作（#H-${cbs.collab.no}）`, "没有分给你的子任务，本次任务不会更新需求进度", "info");
            }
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
      const taskTitle = fromCapsule
        ? `#H-${fromCapsule.no} ${fromCapsule.title}`
        : linkedCapsule
          ? `#H-${linkedCapsule.no} ${fromFeishu!.title}`
          : fromFeishu
            ? fromFeishu.title
            : null;
      const race = racing
        ? await api.raceCreate({
            input: {
              source: taskSource,
              title: taskTitle,
              project_id: nextScratch ? null : nextProjectId,
              space_id: activeSpace?.id ?? null,
              scratch: nextScratch,
              base_ref: !nextScratch && nextHasLocalRepo ? baseRef : null,
            },
            first: {
              text: nextPrompt,
              attachments: att.list.map((a) => a.path),
              read_only: nextReadOnly,
              pinned_kb: pinnedKb,
              excluded_kb: excludedKb,
              task_profile: taskProfileOverride,
              slot_overrides: Object.keys(slotOverrides).length ? slotOverrides : null,
            },
            contestants: [{ engine: agentId, model: mc.model, effort: mc.effort }, ...extraLanes.map((l) => ({ engine: l.engine, model: l.choice.model, effort: l.choice.effort }))],
          })
        : null;
      const d = race ? null : relay ? await api.relayCreate(
        {
          source: taskSource,
          title: taskTitle,
          project_id: nextProjectId,
          space_id: activeSpace?.id ?? null,
          in_place: inPlace,
          base_ref: !inPlace ? baseRef : null,
        },
        {
          text: nextPrompt,
          attachments: att.list.map((a) => a.path),
          read_only: true,
          pinned_kb: pinnedKb,
          excluded_kb: excludedKb,
          task_profile: taskProfileOverride,
          slot_overrides: Object.keys(slotOverrides).length ? slotOverrides : null,
        },
        planOf(relay),
      ) : await api.createTask(
        {
          source: taskSource,
          title: taskTitle,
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
          security_policy: nextReadOnly ? "read_only" : securityPolicy,
          acceptance: verifying && !nextScratch ? { criteria: reqDraft?.acceptance_criteria ?? [], carry: carried } : null,
        },
      );
      const ids = race ? race.entries.map((x) => x.task_id) : [d!.task.id];
      if (fromFeishu) {
        // 赛马先挂到第一路，选定胜者后改挂到胜出任务
        await api.feishuSetItemStatus(fromFeishu.itemId, "converted", ids[0]).catch(() => {});
        if (race) rememberRaceFeishu(race.group.id, fromFeishu.itemId);
        actions.refreshFeishuMentions().catch(() => {});
      }
      const spec = nextScratch
        ? null
        : reqDraft
          ? { ...reqDraft }
          : fromFeishu?.itemType === "requirement"
            ? { source: "feishu" as const, requirement_title: fromFeishu.title, feishu_item_id: fromFeishu.itemId }
            : null;
      // 各路用同一份需求与验收标准
      if (spec) await Promise.all(ids.map((task_id) => api.driftTaskSpecSave({ task_id, ...spec }).catch(() => {})));
      setSampleTasksState(dismissSampleTasks());
      await actions.refresh();
      if (race) return void (await openRace(race.group.id));
      // 分屏时原位换成新任务；启动期间焦点可能已移到别的格
      if (pane.slotId) actions.replaceSlot(pane.slotId, { kind: "task", id: ids[0] });
      else actions.go({ kind: "task", id: ids[0] });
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

  const handlePilotAction = async (kind: PilotActionKind) => {
    if (await runAction(kind)) return;
    switch (kind) {
      case "open_agents":
        actions.go({ kind: "settings", pane: "engine" });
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

  // 全屏引导里点了「立即运行示例」：进入主界面后直接派活，失败时在本页给出排查办法
  useEffect(() => {
    if (takeSampleRun()) void start();
  }, []);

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
    totalTaskCount: allTasks.length,
    sampleState: sampleTasksState,
  });

  const sampleTemplates = useMemo(
    () => sampleTasksForMode(!scratch && hasLocalRepo, inTeam),
    [scratch, hasLocalRepo, inTeam],
  );

  const expertFlags = useExpertFlags();
  const kbConflictCount = useMemo(
    () => (kbPlan?.resolutions ?? []).filter((r) => r.kind !== "dedup_skipped").length,
    [kbPlan],
  );
  const visibleConflictCount = expertFlags.ruleConflicts ? kbConflictCount : 0;
  const hasCustomOptions =
    scratch || readOnly || (!scratch && hasLocalRepo && inPlace) || (!scratch && !!reqDraft) ||
    pinnedKb.length > 0 || excludedKb.length > 0 || !!taskProfileOverride;

  const gitBad = !!envCheck && !envCheck.git.ok;

  const pickProjectOrAction = async (v: string) => {
    if (v === "__scratch__") {
      setScratch(true);
      return;
    }
    const id = v === "+"
      ? await addProjectFlow((raw) => setLastFailure({ stage: "project", raw }))
      : v === "scan"
        ? await scanReposFlow()
        : v;
    if (id) {
      setLastFailure(null);
      setScratch(false);
      setProjectId(id);
    }
  };

  const deckProjectOptions = [
    ...projectOptions(projects),
    ...(!externalBot ? [{ value: "__scratch__", label: "临时会话", hint: "不绑定代码仓库，适合提问、试跑或草稿" }] : []),
    ...(!inTeam ? [{ value: "+", label: "添加项目…" }, { value: "scan", label: "扫描本机仓库…" }] : []),
  ];

  const contextSummaryText = scratch
    ? "临时会话"
    : kbPlan && (kbPlan.injected_count > 0 || (kbPlan.collapsed_count ?? 0) > 0)
      ? kbPlan.index_mode === "static_index"
        ? `知识目录 ${kbPlan.injected_count}${(kbPlan.collapsed_count ?? 0) > 0 ? `+` : ""} 篇`
        : `参考资料 ${kbPlan.injected_count} 篇`
      : visibleConflictCount > 0
        ? `${visibleConflictCount} 处重复设置`
        : null;

  return (
    <div className="page newtask nt-home">
      <Toolbar title="新任务">
        <HomeTopStatus
          machine={machine}
          agentId={agentId}
          agentName={agentId ? activeName : "未选择 Agent"}
          ready={externalBot?null:agentReady}
          note={externalBot?"离线可排队":!agentId ? "请先选择或绑定 Agent" : agentProbing ? "检测中" : probeState === "unavailable" ? "状态未确认" : undefined}
        />
      </Toolbar>
      <div className="nt-home-body" ref={scrollRef}>
        <HomeCenterpiece
          externalBot={externalBot}
          scratch={scratch}
          inTeam={inTeam}
          hasProjects={projects.length > 0}
          projectId={selectedProject?.id ?? null}
          localPath={selectedProject?.local_path ?? null}
          machine={machine}
          inPlace={inPlace}
          worktreeDegraded={worktreeDegraded}
          onAddProject={() => void pickProjectOrAction("+")}
          onScanRepos={() => void pickProjectOrAction("scan")}
          onOpenTeam={() => actions.go({ kind: "team" })}
          onStartScratch={() => setScratch(true)}
          onBind={() => void bindOptionalCheckout()}
          onOpenDocs={selectedProject && !hasLocalRepo ? () => actions.go({ kind: "docs", projectId: selectedProject.id }) : undefined}
        />

        <div className="nt-home-dock">
          <div
            className={"nt-home-dock-inner nt-stage" + (canvasLayout.narrow ? " narrow-stage" : "")}
            style={{ width: `${canvasLayout.stageWidth}px` }}
          >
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
            {gitBad && (
              <div className="banner warn">
                <Icon name="alert" />
                <span className="banner-t">{humanizePilotError(envCheck.git.error ?? "未检测到 Git", "git", { os: envCheck.os }).title}</span>
                <button className="btn small" disabled={manualRechecking} onClick={() => void recheckPilot(false)}>
                  {manualRechecking ? <><span className="spin" />检测中…</> : "重新检测"}
                </button>
              </div>
            )}
            {agentHint && !otherMissing && !manualProbe.state.running && !manualProbe.state.result && (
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
            {otherMissing && (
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
            {agentId.startsWith("bot:") && <p className="nt-note">外部执行 · 不占本机工作区 · 离线可排队，唤醒后自动执行</p>}
            {!agentId.startsWith("bot:") && !scratch && hasLocalRepo && worktreeDegraded && (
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
            {!externalBot && !scratch && hasLocalRepo && !worktreeDegraded && inPlace && (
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

            <div className={"nt-card glass" + (att.over ? " over" : "")} data-testid="nt-composer">
              {/* 一体式顶栏槽：左 项目+分支 / 工作区模式；右 Agent / 模型（或赛马状态） */}
              <div className={"nt-ctx-deck" + (racing ? " racing" : "")} role="group" aria-label="项目与执行引擎选择">
                <div className="nt-ctx-seg">
                  {deckProjectOptions.length > 0 ? (
                    <Select
                      label="项目"
                      icon={scratch ? "spark" : "folder"}
                      value={scratch ? "__scratch__" : projectId}
                      placeholder={inTeam ? "选择团队项目" : "选择项目"}
                      onChange={(v) => void pickProjectOrAction(v)}
                      options={deckProjectOptions}
                    />
                  ) : (
                    <button
                      type="button"
                      className="nt-ctx-btn"
                      onClick={() => (inTeam ? actions.go({ kind: "team" }) : void pickProjectOrAction("+"))}
                    >
                      <Icon name={inTeam ? "team" : "folder"} size={13} />
                      <span>{inTeam ? "前往团队项目" : "添加项目…"}</span>
                    </button>
                  )}
                  {!externalBot && !scratch && hasLocalRepo && currentBranch && (
                    <span className="nt-ctx-branch" title={`当前分支：${currentBranch}`}>
                      {currentBranch}
                    </span>
                  )}
                  {!externalBot && !scratch && hasLocalRepo && !racing && (
                    <>
                      <span className="nt-ctx-sep" aria-hidden="true" />
                      <Select
                        label="工作区模式"
                        icon={inPlace ? "branch" : "shield"}
                        className={inPlace ? "nt-ctx-warn" : "nt-ctx-muted"}
                        value={inPlace ? "in_place" : "worktree"}
                        onChange={(v) => setInPlace(v === "in_place")}
                        options={[
                          { value: "worktree", label: "隔离工作区", hint: "自动建分支，在独立副本修改" },
                          { value: "in_place", label: "直接改当前目录", hint: "改动直接写入原仓库并启用分支保护" },
                        ]}
                      />
                    </>
                  )}
                </div>

                {!relay && <div className="nt-ctx-seg">
                  <AgentPicker
                    projectId={scratch?null:projectId}
                    value={agentId}
                    onChange={onSelectAgent}
                    onAdd={(id) => addLane(newLane(id, id === agentId ? modelChoice : loadChoice(choiceKey(id)) ?? { model: null, effort: null }))}
                  />
                  <ModelPicker
                    agentId={agentId}
                    value={modelChoice}
                    onChange={onChangeModel}
                    onAdd={(c) => addLane(newLane(agentId, c))}
                  />
                  {racing && (
                    <button
                      type="button"
                      className="nt-ctx-btn race-ctl"
                      title="点击恢复单路模式"
                      onClick={() => setExtraLanes([])}
                    >
                      <Icon name="flag" size={12} />
                      <span>同题赛马 · {lanes.length} 路并行</span>
                    </button>
                  )}
                </div>}
              </div>

              {racing && (
                <div className="nt-inline-band">
                  <RaceRosterStrip
                    lanes={lanes}
                    blocked={raceBlocked}
                    isolated={!scratch && hasLocalRepo}
                    onEngine={(i, id) => {
                      if (i === 0) return onSelectAgent(id);
                      const choice = loadChoice(choiceKey(id)) ?? { model: null, effort: null };
                      setExtraLanes((l) => l.map((x, k) => (k === i - 1 ? { ...x, engine: id, choice } : x)));
                    }}
                    onModel={(i, c) => (i === 0 ? onChangeModel(c) : setExtraLanes((l) => l.map((x, k) => (k === i - 1 ? { ...x, choice: c } : x))))}
                    onRemove={removeLane}
                    onClear={() => setExtraLanes([])}
                  />
                </div>
              )}

              {relay && (
                <div className="nt-inline-band">
                  <RelayPlanEditor draft={relay} onChange={setRelay} projectId={scratch ? null : projectId || null} blocked={relayBlocked} onClear={() => setRelay(null)} />
                </div>
              )}
              {relayFound && (
                <div className="relay-found" data-testid="relay-found" role="status">
                  <Icon name="swap" size={13} />
                  <span>识别到接力：{relayFound.legs.map((l) => `${ROLE_LABEL[l.role]} ${l.target ? l.target.label : `${l.mention}（未找到）`}`).join(" → ")}</span>
                  <button type="button" className="link" onClick={openRelay}>核对编排</button>
                  <button type="button" className="link" onClick={() => setRelayIgnored(true)}>不是接力</button>
                </div>
              )}

              {advancedOpen && (
                <div className="nt-inline-band" data-testid="nt-advanced-panel">
                  <div className="nt-inline-hd">
                    <Icon name="sliders" size={12} />
                    <b>高级执行选项</b>
                    <span className="nt-inline-note">仅对本次新任务生效，随时可在输入框内移除</span>
                    <button type="button" className="link" onClick={() => setAdvancedOpen(false)}>收起</button>
                  </div>
                  {!scratch && (
                    <div className="nt-adv-grid">
                      <div className="nt-row">
                        <span>关联需求与验收标准</span>
                        <button type="button" className="btn small" title="关联需求和验收标准，提交或合并前检查改动" onClick={() => setReqModalOpen(true)}>
                          {reqDraft ? `需求 ${reqDraft.requirement_id || "已关联"}` : "关联需求…"}
                        </button>
                      </div>
                    </div>
                  )}
                  {kbPlan && !scratch && (
                    <div className="nt-kb-wrap nt-home-kb-sep">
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

              <AttachStrip list={att.list} onRemove={att.remove} />
              {((!scratch && hasLocalRepo && inPlace) || readOnly || scratch || (!scratch && reqDraft)) && (
                <div className="nt-active-flags" data-testid="nt-active-flags">
                  {!externalBot && !scratch && hasLocalRepo && inPlace && (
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
                  {readOnly && !relay && (
                    <span className="nt-flag-chip">
                      <Icon name="shield" size={12} />
                      <span>只读</span>
                      <button type="button" className="nt-flag-x" aria-label="取消只读模式" onClick={() => {
                        setReadOnly(false);
                        if (securityPolicy === "read_only") setSecurityPolicy(null);
                      }}>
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

              <textarea
                ref={promptRef}
                className="nt-prompt"
                autoFocus
                {...mention.bind}
                placeholder={`描述要开发、调试或规划的任务，可直接粘贴截图或日志 · ${isMacUi() ? "⌘↩" : "⌘/Ctrl + Enter"} 开始`}
                value={prompt}
                onPaste={att.onPaste}
                onChange={(e) => { setPrompt(e.target.value); mention.changed(e.target); }}
                onKeyDown={(e) => {
                  if (mention.onKeyDown(e)) return;
                  if (e.key === "Enter" && (e.metaKey || e.ctrlKey) && !e.shiftKey) start();
                }}
              />
              {mention.list}
              {noImage && <p className="att-warn"><Icon name="alert" size={13} />{chosen!.name} 不支持图片，请切换模型或移除图片</p>}

              {verifying && <p className="nt-verify">逐条核对需求，没有证据不算完成。</p>}
              {canVerify && <OpenItemsRow items={openItems} carry={verifying ? carried : []} onCarry={(ids) => { setCarry(ids); if (ids.length) setVerify(true); }} onChanged={reloadOpenItems} />}
              <div className={"nt-bar" + (racing ? " racing" : "")}>
                <div className="bar-start">
                  <button className="btn icon ghost attach" title="添加图片或文件" aria-label="添加图片或文件" onClick={att.choose}>
                    <Icon name="plus" size={16} />
                  </button>
                  <span className="nt-bar-sep" aria-hidden="true" />
                  {!externalBot && !relay && (
                    <SecurityPolicyPicker
                      value={effectivePolicy}
                      globalMode={globalMode}
                      onChange={handlePolicyChange}
                    />
                  )}
                  {!racing && !externalBot && (
                    <button
                      type="button"
                      className={"btn small ghost race-add nt-relay-btn" + (relay ? " on" : "")}
                      title={relay ? "接力已开启（点击取消接力）" : "接力：多个 Agent 依次规划、执行、检查；也可在输入框里写 @Gemini规划→@Claude执行→@Grok检查"}
                      aria-label={relay ? "取消接力" : "接力"}
                      aria-pressed={!!relay}
                      onClick={() => (relay ? setRelay(null) : openRelay())}
                    >
                      <Icon name="swap" size={13} /><span>{relay ? "取消接力" : "接力"}</span>
                    </button>
                  )}
                  {canVerify && (
                    <button
                      type="button"
                      className={"btn small ghost race-add nt-verify-btn" + (verify ? " on" : "")}
                      title={verify ? "核验已开启：逐条核对需求，没有证据不算完成（点击关闭）" : "核验交付：逐条核对需求，没有证据不算完成"}
                      aria-label={verify ? "核验（已开启）" : "核验"}
                      aria-pressed={verify}
                      onClick={() => setVerify((v) => !v)}
                    >
                      <Icon name={verify ? "checkCircle" : "shield"} size={13} /><span>核验</span>
                    </button>
                  )}
                  {!relay && <RaceAddButton engine={agentId} choice={modelChoice} count={extraLanes.length + 1} onAdd={addLane} />}
                  <button
                    type="button"
                    className={"nt-adv-trigger" + (advancedOpen ? " on" : "")}
                    data-testid="nt-advanced-toggle"
                    aria-expanded={advancedOpen}
                    title={visibleConflictCount > 0 ? `有 ${visibleConflictCount} 处重复设置可整理，点击展开高级选项` : "展开需求关联与项目参考资料设置"}
                    onClick={() => setAdvancedOpen((v) => !v)}
                  >
                    <Icon name="sliders" size={13} />
                    <span>高级</span>
                    {visibleConflictCount > 0 ? (
                      <i className="nt-adv-dot warn" aria-hidden="true" />
                    ) : hasCustomOptions ? (
                      <i className="nt-adv-dot" aria-hidden="true" />
                    ) : null}
                  </button>
                </div>

                <div className="bar-end">
                  {prompt.length >= COUNT_FROM && <span className="cnt">{prompt.length.toLocaleString()} 字</span>}
                  {contextSummaryText && (
                    <button
                      type="button"
                      className="nt-ctx-summary"
                      onClick={() => setAdvancedOpen((v) => !v)}
                    >
                      {contextSummaryText}
                    </button>
                  )}
                  <button
                    className={"btn primary send" + (racing || relay ? " nt-send-pill" : "")}
                    title={racing ? `发起 ${lanes.length} 路赛马` : relay ? "开始接力" : "开始"}
                    aria-label={busy ? "启动中" : racing ? `发起 ${lanes.length} 路赛马` : relay ? "开始接力" : "开始"}
                    disabled={busy || !prompt.trim() || noImage || !!raceBlocked || !!relayBlocked}
                    onClick={() => start()}
                  >
                    {busy ? (
                      <span className="spin" />
                    ) : racing ? (
                      <><span>发起 {lanes.length} 路赛马</span><Icon name="arrowUp" size={13} /></>
                    ) : relay ? (
                      <><span>开始接力</span><Icon name="arrowUp" size={13} /></>
                    ) : (
                      <Icon name="arrowUp" size={15} />
                    )}
                  </button>
                </div>
              </div>
            </div>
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
