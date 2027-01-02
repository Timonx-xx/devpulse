import { Loading } from "../components/Status";
import { AgentMark } from "../components/AgentMark";
import { CommandBody, outputPreview } from "../components/CodeBlock";
import { SessionSummary } from "../components/SessionSummary";
import { exportTaskFlow } from "../components/ExportDialog";
import { SessionInfo } from "../components/SessionInfo";
import { JobsPanel, shortCmd } from "../components/JobsPanel";
import { paneVar, Splitter, usePaneWidth } from "../components/Splitter";
import { useEffect, useLayoutEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { openPath } from "@tauri-apps/plugin-opener";
import { agentDisplayName } from "../agent";
import { api, type CommitSplitAdvice, type FileStat, type KnowledgeManifest, type RelayView, type TaskDetail, type TaskFork, type TaskGlance, type TaskHighlight, type TaskKbPrefs, type TaskPlaces, type TaskProfile, type TaskSecurityPolicy, type Turn, type TurnItem, type TurnUsage, errText } from "../api";
import { resolveEffectiveTaskPolicy, resolvePendingApprovals, securityPolicyLabel, type PendingApprovalItem } from "../approvalDock";
import { SecurityPolicyPicker } from "../components/SecurityPolicyPicker";
import { actions, activeTeamOf, getState, liveOf, toast, toastError, useStore } from "../store";
import { DEFAULT_L3_COMPACT_THRESHOLD_PCT, resolveContextWindow } from "../contextWindow";
import { getCapsuleAutoSync, subscribeCapsuleAutoSync, syncCompletedTurnToCapsule } from "../capsuleAutoSync";
import { turnDoneText } from "../acceptance";
import { resolveTaskExecutionView } from "../taskState";
import { Markdown } from "../components/Markdown";
import { AcceptanceCard, useAcceptance } from "../components/AcceptanceCard";
import { TaskChecklist } from "../components/TaskChecklist";
import { normalizePlanPayload, resolveDockedChecklist, summarizeChecklist, type DockedChecklistState } from "../taskChecklist";
import { ComposerQuoteStrip, HighlightsPanel, SelectionToolbar } from "../components/ThreadAnnotations";
import { applyHighlightsToElement, extractSelectionInThread, formatQuoteSource, formatQuotedDispatch, parseSideCommand, type QuoteReply, type SelectionCapture } from "../threadSelection";
import { HumanErrorCard } from "../components/PilotChecklist";
import { FailedTurnActions } from "../components/FailedTurnActions";
import { retryTurn, stopTurn } from "../retryTurn";
import { openFeedbackDialog } from "../components/FeedbackDialog";
import { humanizePilotError } from "../pilot";
import { DiffView } from "../components/DiffView";
import { CommitDialog, PushConfirmDialog } from "../components/CommitDialog";
import { confirmDialog, promptDialog } from "../components/Modals";
import { useMergeGate } from "../components/MergeGate";
import { resolveDisplayMergeTarget } from "../mergeTarget";
import { MULTI_DEVICE_SYNC_ENABLED } from "../multiDeviceSync";
import { startCapsuleFromTask } from "./CapsulesPage";
import { LOCAL_SNAPSHOTS_ENABLED } from "../localSnapshots";
import { layout } from "../layout";
import { usePane } from "../pane";
import { MAX_PANES, slotsOf } from "../splitLayout";
import { detectIsMac } from "../shortcuts";
import { OpenLocationButtons, OpenLocationItems, OpenTerminalItem, useTaskPlaces } from "../components/OpenLocation";
import { SideChatPanel, type SideSeed } from "../components/SideChatPanel";
import { SplitButton } from "../components/SplitCanvas";
import { liveRace, openRace } from "../race";
import { parseRelay, relayOpen as isRelayOpen, stripHandoff } from "../relay";
import { useMention } from "../components/MentionInput";
import { RelayCard, RelayChip, RelayStartDialog, useRelay } from "../components/RelayCard";
import { AttachStrip, useAttachments } from "../components/Attach";
import { DriftPreActionDialog, TaskRequirementBar, VERDICT_META } from "../components/DriftWidgets";
import { KbContextBill, type L2ExpandedItem } from "../components/KbContextBill";
import { useExpertFlags } from "../expertMode";
import { BotFeedback, useBotTimes } from "../components/PrivateBots";
import { AgentPicker, ModelPicker, useAgentModel } from "../components/ModelPicker";
import { effortLabel, inferEffortFromModel } from "../modelChoice";
import { AgentReadyGuardBanner, checkLocalAgentReadiness } from "../components/AgentReadyGuard";
import { clock, fmtTok, useNow } from "../time";
import { Icon } from "../components/Icon";
import { RawReason } from "../components/RawReason";
import { Menu, MenuItem } from "../components/Menu";
import { Toolbar } from "../components/Toolbar";
import { branchProtectionNotice } from "../workspaceMode";

const TOOLISH = new Set(["command", "tool_call", "file_change", "reasoning"]);

const CONV = { min: 560, max: 1280, def: 728 };
const INFO = { min: 260, max: 560, def: 300 };
const CHANGES = { min: 340, max: 1100, def: 420 };
const SIDECHAT = { min: 320, max: 720, def: 348 };
/** 与 styles.css 中会话列边距、--info / --chg 的百分比上限一致，保证会话始终可见。 */
const convLimit = (el: HTMLElement) => el.clientWidth - 96;
const infoLimit = (el: HTMLElement) => el.clientWidth * 0.45;
const chgLimit = (el: HTMLElement) => el.clientWidth * 0.64;
/** 右侧面板所在栏的实际宽度。 */
const sidePanelWidth = (el: HTMLElement) => {
  const body = el.querySelector<HTMLElement>(":scope > .task-body");
  return body ? el.clientWidth - body.offsetWidth : undefined;
};

export function TaskPage({ taskId }: { taskId: string }) {
  const detail = useStore((s) => s.details[taskId]);
  const detailError = useStore((s) => s.detailErrors?.[taskId]);
  const taskMeta = useStore((s) => s.tasks?.find((t) => t.id === taskId));
  const brief = useStore((s) => s.briefs?.[taskId]);
  const live = useStore((s) => liveOf(s, taskId));
  const jobs = useStore((s) => s.jobs?.[taskId]);
  const runningJobs = jobs?.filter((j) => j.status === "running").length ?? 0;
  const pending = useStore((s) => s.pendingApprovals);
  const projects = useStore((s) => s.projects);
  const agents = useStore((s) => s.agents);
  const devices = useStore((s) => s.devices);
  const activeTeam = useStore(activeTeamOf);
  const pane = usePane();
  const split = pane.count > 1;
  /** 在自己那场赛马的分屏里：标题改用「#序号 Agent」，题目由上方赛马栏统一展示 */
  const arenaLane = useStore((s) => { const lane = liveRace(s.races?.[taskId]); return lane && s.split?.raceId === lane.race_id ? lane : null; });
  const [panel, setPanel] = useState<"info" | "jobs" | "highlights" | "changes" | "sidechat" | null>(() => window.innerWidth >= 1180 && pane.count === 1 ? "info" : null);
  const scroller = useRef<HTMLDivElement>(null);
  const threadRef = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const [highlights, setHighlights] = useState<TaskHighlight[]>([]);
  const [activeHighlightId, setActiveHighlightId] = useState<string | null>(null);
  const [selection, setSelection] = useState<SelectionCapture | null>(null);
  const [quotes, setQuotes] = useState<QuoteReply[]>([]);
  const [focusComposerSeq, setFocusComposerSeq] = useState(0);
  const [expandedBubbles, setExpandedBubbles] = useState<Record<string, boolean>>({});

  const [deviceId, setDeviceId] = useState<string | null>(null);
  const [workspaceReleased, setWorkspaceReleased] = useState(false);
  const [restoring, setRestoring] = useState(false);
  const [confirmingExec, setConfirmingExec] = useState(false);
  const [compacting, setCompacting] = useState(false);
  const [stopReqBusy, setStopReqBusy] = useState(false);
  const [kbPrefs, setKbPrefs] = useState<TaskKbPrefs>({ pinned: [], excluded: [] });
  const [kbPreviewOverride, setKbPreviewOverride] = useState<KnowledgeManifest | null>(null);
  const [splitAdvice, setSplitAdvice] = useState<CommitSplitAdvice | null>(null);
  const [commitMode, setCommitMode] = useState<"single" | "batch" | null>(null);
  const [splitCheckNonce, setSplitCheckNonce] = useState(0);
  const [switchReq, setSwitchReq] = useState<{ agentId: string; prompt?: string; seq: number } | null>(null);
  const [capsuleSync, setCapsuleSync] = useState(() => getCapsuleAutoSync(taskId));
  const [retryingCapSync, setRetryingCapSync] = useState(false);
  useEffect(() => {
    setCapsuleSync(getCapsuleAutoSync(taskId));
    return subscribeCapsuleAutoSync(() => setCapsuleSync(getCapsuleAutoSync(taskId)));
  }, [taskId]);
  useEffect(() => { api.appInfo().then((i) => setDeviceId(i.device_id)).catch(() => {}); }, []);

  useEffect(() => {
    setKbPreviewOverride(null);
    setSelection(null);
    setQuotes([]);
    setSideSeed({ seq: 0 });
    setActiveHighlightId(null);
    setExpandedBubbles({});
    let alive = true;
    api.taskKbPrefsGet(taskId).then((p) => { if (alive) setKbPrefs(p); }).catch(() => {});
    if (api.taskHighlightsList) {
      api.taskHighlightsList(taskId).then((list) => { if (alive) setHighlights(list ?? []); }).catch(() => { if (alive) setHighlights([]); });
    } else {
      setHighlights([]);
    }
    return () => { alive = false; };
  }, [taskId]);

  useEffect(() => {
    if (!detail && !detailError) actions.loadDetail(taskId);
  }, [taskId, detail, detailError]);
  useEffect(() => { actions.loadJobs?.(taskId); }, [taskId]);

  useEffect(() => {
    if (!detail?.task.archived_at) {
      setWorkspaceReleased(false);
      return;
    }
    let alive = true;
    api.taskWorkspaceReleased(taskId).then((r) => { if (alive) setWorkspaceReleased(r); }).catch(() => {});
    return () => { alive = false; };
  }, [taskId, detail?.task.archived_at]);

  const [convW, setConvW] = usePaneWidth("dp.convWidth", CONV);
  const [infoW, setInfoW] = usePaneWidth("dp.infoWidth", INFO);
  const [chgW, setChgW] = usePaneWidth("dp.changesWidth", CHANGES);
  const [sideW, setSideW] = usePaneWidth("dp.sidechatWidth", SIDECHAT);

  const [sideSeed, setSideSeed] = useState<SideSeed>({ seq: 0 });
  const openSideChat = (seed?: Omit<SideSeed, "seq">) => {
    // 没有带入内容时不带旧的，避免重复提问
    setSideSeed((p) => (seed ? { ...seed, seq: p.seq + 1 } : { seq: 0 }));
    setPanel("sidechat");
  };

  // 改动面板打开时左栏按需让位
  useEffect(() => {
    if (panel && !split) return layout.acquirePanel();
  }, [!!panel, split]);
  // 进入分屏或新增分屏窗格时，自动收起已打开的侧栏面板（含边聊、信息、改动等），避免遮挡变窄后的主任务区
  const prevPaneCount = useRef(pane.count);
  useEffect(() => {
    if (split && pane.count > prevPaneCount.current) {
      setPanel(null);
    }
    prevPaneCount.current = pane.count;
  }, [split, pane.count]);
  // 切换到本格时把光标放进输入框
  const wasFocused = useRef(pane.focused);
  const root = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (split && pane.focused && !wasFocused.current && !root.current?.contains(document.activeElement)) setFocusComposerSeq((n) => n + 1);
    wasFocused.current = pane.focused;
  }, [split, pane.focused]);

  const session = detail?.sessions[detail.sessions.length - 1];
  const lastTurnForState = detail?.turns[detail.turns.length - 1];
  const acceptance = useStore((s) => s.briefs?.[taskId]?.acceptance);
  const [checked, setChecked] = useAcceptance(taskId, !!acceptance);
  const execView = detail
    ? resolveTaskExecutionView(detail.task, session, lastTurnForState, live, null, acceptance)
    : { isStopping: false, frozenAt: null, isRunning: false, isPreparing: false, isActiveOrStopping: false, shouldTick: false, statusLabel: "进行中" };
  const running = execView.isRunning;
  const preparing = execView.isPreparing;
  const stopping = execView.isStopping || stopReqBusy;
  const activeOrPreparing = execView.isActiveOrStopping;
  const project = projects.find((p) => p.id === detail?.task.project_id);

  // 判断最新回合是否处于只读分析阶段（飞书提单默认只读分析，或手动勾选先只读分析）
  const lastTurnReadOnly = useMemo(() => {
    if (!detail || detail.turns.length === 0) return false;
    const lastTurn = detail.turns[detail.turns.length - 1];
    return detail.items.some(
      (i) => i.turn_id === lastTurn.id && i.kind === "notice" && i.payload?.type === "phase" && i.payload?.read_only === true,
    );
  }, [detail]);

  const foreignNow = deviceId !== null && !!session && session.exec_device !== deviceId;
  const [relay, setRelay] = useRelay(taskId, !!detail && !foreignNow, `${live.diffTick}|${session?.status}`);
  // 接力的只读棒由接力卡片确认，不走「开始执行」
  const inAnalysisPhase = lastTurnReadOnly && !(relay && isRelayOpen(relay.chain.status));
  // 仅飞书提单需要确认后再执行；其他只读任务完成即结束
  const awaitingExec = inAnalysisPhase && detail?.source?.kind === "feishu" && !detail.task.archived_at;
  const places = useTaskPlaces(taskId, foreignNow, `${session?.id}|${session?.workspace_mode}|${session?.cwd}|${detail?.task.archived_at}|${workspaceReleased}`);
  // 其他设备上的任务，本机有项目目录时也能查代码
  const canSideChat = !!detail && (!foreignNow || !!project?.local_path);
  useEffect(() => {
    if (!canSideChat || !pane.focused) return;
    const onKey = (e: KeyboardEvent) => {
      const mod = detectIsMac() ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
      if (!mod || !e.shiftKey || e.altKey || e.code !== "Semicolon" || e.isComposing) return;
      e.preventDefault();
      if (panel === "sidechat") setPanel(null);
      else openSideChat();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [canSideChat, pane.focused, panel]);
  const canGitWorkspace = !!session && (session.workspace_mode === "worktree" || session.workspace_mode === "in_place");

  const [gitNonce, setGitNonce] = useState(0);
  const glance = useTaskGlance(taskId, canGitWorkspace && !foreignNow, `${live.diffTick}-${session?.status}-${gitNonce}`);
  const changed = glance?.files ?? 0;
  /** 提交、推送、合并之后重读工作区状态。 */
  const workspaceChanged = () => { setSplitCheckNonce((n) => n + 1); setGitNonce((n) => n + 1); actions.refreshGitMarks?.(); };
  // 记住在本页看着跑完的回合，改动条只为它淡入一次
  const watchedTurn = useRef<string | null>(null);
  if (running && lastTurnForState) watchedTurn.current = lastTurnForState.id;

  // 任务完成时检查工作区未提交改动是否跨多模块或文件数超阈值（只提示不阻断）
  useEffect(() => {
    if (!detail || !session || running || inAnalysisPhase || foreignNow || !canGitWorkspace || detail.task.status !== "done") {
      setSplitAdvice(null);
      return;
    }
    let alive = true;
    api
      .gitWorkspaceSplitCheck(`task:${taskId}`)
      .then((adv) => {
        if (alive) setSplitAdvice(adv.should_split ? adv : null);
      })
      .catch(() => {
        if (alive) setSplitAdvice(null);
      });
    return () => {
      alive = false;
    };
  }, [taskId, detail?.task.status, running, inAnalysisPhase, foreignNow, canGitWorkspace, live.diffTick, splitCheckNonce]);

  // 汇总最新回合只读阶段临时挂起的规则与外部写工具数（联动展示在只读分析横幅）
  const suspendedSummary = useMemo(() => {
    if (!detail || !awaitingExec) return null;
    const lastT = detail.turns[detail.turns.length - 1];
    if (!lastT) return null;
    const kbItem = [...detail.items]
      .reverse()
      .find((i) => i.turn_id === lastT.id && i.kind === "notice" && i.payload?.type === "knowledge");
    const manifest: KnowledgeManifest | null = kbPreviewOverride ?? kbItem?.payload?.manifest ?? null;
    const list = (manifest?.resolutions ?? []).filter((r) => r.kind === "readonly_suspended");
    if (list.length === 0) return null;
    const rules = list.filter((r) => r.slot === "phase_write_lock").length;
    const tools = list.filter((r) => r.slot === "mcp_collision").length;
    const parts: string[] = [];
    if (rules > 0) parts.push(`${rules} 条自动改码规则`);
    if (tools > 0) parts.push(`${tools} 个未确认只读外部工具`);
    return parts.length > 0 ? `已临时挂起 ${parts.join("与")}，点击「开始执行」后自动恢复。` : null;
  }, [detail, awaitingExec, kbPreviewOverride]);

  useLayoutEffect(() => {
    const root = threadRef.current;
    if (!root) return;
    const grouped = new Map<string, TaskHighlight[]>();
    for (const hl of highlights) {
      const key = `${hl.turn_id}::${hl.item_id}`;
      const list = grouped.get(key) ?? [];
      list.push(hl);
      grouped.set(key, list);
    }
    root.querySelectorAll<HTMLElement>("[data-hl-msg]").forEach((el) => {
      const tid = el.getAttribute("data-turn-id") ?? "";
      const iid = el.getAttribute("data-item-id") ?? "";
      applyHighlightsToElement(el, grouped.get(`${tid}::${iid}`) ?? []);
    });
  }, [highlights, detail?.items, detail?.turns, expandedBubbles]);

  const clearBrowserSelection = () => {
    try { window.getSelection()?.removeAllRanges(); } catch { /* 忽略 */ }
  };

  const handleThreadSelect = () => {
    if (foreignNow) return;
    const cap = extractSelectionInThread(window.getSelection(), threadRef.current);
    setSelection(cap);
  };

  const pushQuote = (q: Omit<QuoteReply, "id">) => {
    setQuotes((prev) => {
      if (prev.some((x) => x.turnId === q.turnId && x.itemId === q.itemId && x.quote === q.quote)) {
        return prev;
      }
      return [...prev, { ...q, id: `${q.turnId}:${q.itemId}:${Date.now()}:${Math.random().toString(36).slice(2, 6)}` }];
    });
    setFocusComposerSeq((n) => n + 1);
  };

  const handleReplyFromSelection = (sel: SelectionCapture) => {
    pushQuote({
      quote: sel.quote,
      turnId: sel.anchor.turnId,
      itemId: sel.anchor.itemId,
      turnOrdinal: sel.anchor.turnOrdinal,
      sourceRole: sel.anchor.sourceRole,
      agentId: sel.anchor.agentId,
      agentName: sel.anchor.agentName,
    });
    setSelection(null);
    clearBrowserSelection();
  };

  const handleSideChatFromSelection = (sel: SelectionCapture) => {
    const a = sel.anchor;
    openSideChat({ context: { turn_id: a.turnId, item_id: a.itemId, turn_ordinal: a.turnOrdinal, source_label: formatQuoteSource(a.sourceRole, a.agentName, a.turnOrdinal), quote: sel.quote } });
    setSelection(null);
    clearBrowserSelection();
  };

  const handleAddHighlight = async (sel: SelectionCapture) => {
    setSelection(null);
    clearBrowserSelection();
    if (!api.taskHighlightsAdd) return;
    try {
      const saved = await api.taskHighlightsAdd({
        task_id: taskId,
        turn_id: sel.anchor.turnId,
        item_id: sel.anchor.itemId,
        turn_ordinal: sel.anchor.turnOrdinal,
        source_role: sel.anchor.sourceRole,
        agent_id: sel.anchor.agentId || null,
        quote: sel.quote,
        prefix: sel.prefix,
        suffix: sel.suffix,
        start_offset: sel.startOffset,
        end_offset: sel.endOffset,
        color: "amber",
      });
      setHighlights((prev) => (prev.some((x) => x.id === saved.id) ? prev : [...prev, saved]));
      setActiveHighlightId(saved.id);
      toast("已标记选中内容", "可在右上角「标记」面板查看、定位或取消", "success");
    } catch (e) {
      toastError(e, "保存标记失败");
    }
  };

  const handleRemoveHighlight = async (hl: TaskHighlight) => {
    if (!api.taskHighlightsRemove) return;
    try {
      await api.taskHighlightsRemove(taskId, hl.id);
      setHighlights((prev) => prev.filter((x) => x.id !== hl.id));
      if (activeHighlightId === hl.id) setActiveHighlightId(null);
    } catch (e) {
      toastError(e, "取消标记失败");
    }
  };

  const jumpToMessage = (turnId: string, itemId: string, highlightId?: string) => {
    const key = `${turnId}::${itemId}`;
    setExpandedBubbles((prev) => (prev[key] ? prev : { ...prev, [key]: true }));
    if (highlightId) setActiveHighlightId(highlightId);
    const locate = () => {
      const root = threadRef.current;
      if (!root) return;
      const target =
        (highlightId ? root.querySelector<HTMLElement>(`mark.dp-hl[data-hl-id="${CSS.escape(highlightId)}"]`) : null) ??
        root.querySelector<HTMLElement>(`[data-hl-msg][data-turn-id="${CSS.escape(turnId)}"][data-item-id="${CSS.escape(itemId)}"]`);
      if (!target) return;
      target.scrollIntoView({ behavior: "smooth", block: "center" });
      if (target.tagName === "MARK") {
        target.classList.remove("dp-hl-flash");
        void target.offsetWidth;
        target.classList.add("dp-hl-flash");
        window.setTimeout(() => target.classList.remove("dp-hl-flash"), 1600);
      }
    };
    window.requestAnimationFrame(() => window.requestAnimationFrame(locate));
  };

  const relayEnd = useRef<HTMLDivElement>(null);
  const taskTerminal = !!detail && (!!detail.task.archived_at || detail.task.status === "stopped" || detail.task.status === "done");
  const isLastTurnLive =
    !taskTerminal &&
    !!lastTurnForState &&
    (lastTurnForState.status === "running" || lastTurnForState.status === "waiting_input" || lastTurnForState.status === "queued");
  const [driftSlot, setDriftSlot] = useState<HTMLElement | null>(null);
  const dockedChecklist = useMemo(
    () => (foreignNow ? null : resolveDockedChecklist(detail, live, isLastTurnLive)),
    [foreignNow, detail, live, isLastTurnLive],
  );
  const pendingApprovalsView = useMemo(
    () => (foreignNow ? { items: [], ids: new Set<string>() } : resolvePendingApprovals(detail, pending)),
    [foreignNow, detail, pending],
  );
  const latestPendingApprovalId = pendingApprovalsView.items.at(-1)?.approvalId ?? null;
  // 若任务已切入待处理/等待审批但当前未解析出审批卡（例如分屏缓存陈旧或偶发漏接事件），自动补拉详情与待审批列表
  const syncedWaitingStampRef = useRef<string | null>(null);
  const waitingHintStamp =
    !foreignNow &&
    !detailError &&
    !!detail &&
    (taskMeta?.status === "attention" ||
      detail.task.status === "attention" ||
      session?.status === "waiting_input" ||
      brief?.awaiting_confirmation === true ||
      brief?.turn_status === "waiting_input")
      ? `${taskId}:${taskMeta?.updated_at ?? detail.task.updated_at}:${taskMeta?.last_activity_at ?? detail.task.last_activity_at}:${session?.status ?? ""}:${brief?.awaiting_confirmation ? 1 : 0}:${brief?.turn_status ?? ""}`
      : null;
  useEffect(() => {
    if (!waitingHintStamp) {
      syncedWaitingStampRef.current = null;
      return;
    }
    if (pendingApprovalsView.items.length > 0) return;
    if (syncedWaitingStampRef.current === waitingHintStamp) return;
    syncedWaitingStampRef.current = waitingHintStamp;
    void actions.loadDetail?.(taskId);
    void actions.refreshPendingApprovals?.();
  }, [waitingHintStamp, pendingApprovalsView.items.length, taskId]);

  useEffect(() => {
    const el = scroller.current;
    if (el && stick.current) el.scrollTop = el.scrollHeight;
    if (!el || typeof ResizeObserver === "undefined" || !el.firstElementChild) return;
    const observer = new ResizeObserver(() => { if (stick.current) el.scrollTop = el.scrollHeight; });
    observer.observe(el.firstElementChild);
    observer.observe(el);   // 横幅晚于正文出现时滚动区变矮，也要重新贴底
    return () => observer.disconnect();
  }, [detail?.items.length, live, detail?.turns.length, latestPendingApprovalId]);

  // 所有 hooks 必须在此行之前调用：详情异步到达前后 hooks 数量须一致，否则 React 抛 310 号错误导致整页崩溃。
  if (!detail && detailError) {
    return (
      <div className="page">
        <Toolbar title={taskMeta?.title ?? "加载任务失败"} />
        <div className="center">
          <div className="task-load-error" data-testid="task-load-error" role="alert">
            <Icon name="alert" size={24} className="empty-i" />
            <b>加载任务失败</b>
            <p className="muted small">{detailError}</p>
            <div className="task-load-error-acts">
              <button type="button" className="btn primary small" onClick={() => void actions.loadDetail(taskId)}>
                重试加载
              </button>
              {split && pane.slotId ? (
                <>
                  <button
                    type="button"
                    className="btn small"
                    onClick={() => actions.replaceSlot?.(pane.slotId!, { kind: "picker" })}
                  >
                    选择其他会话
                  </button>
                  <button
                    type="button"
                    className="btn small"
                    onClick={() => actions.closeSlot?.(pane.slotId!)}
                  >
                    关闭窗格
                  </button>
                </>
              ) : (
                <button type="button" className="btn small" onClick={() => actions.go({ kind: "new" })}>
                  返回工作台
                </button>
              )}
            </div>
          </div>
        </div>
      </div>
    );
  }
  if (!detail || !session) return <div className="page"><Toolbar /><div className="center"><Loading /></div></div>;
  const task = detail.task;
  const lastTurn = detail.turns[detail.turns.length - 1];

  const handleUpdateKbPrefs = async (
    nextPinned: string[],
    nextExcluded: string[],
    nextProfile?: TaskProfile | null,
  ) => {
    const profileToSave = nextProfile === undefined ? (kbPrefs.task_profile ?? null) : nextProfile;
    try {
      const saved = await api.taskKbPrefsSet(task.id, nextPinned, nextExcluded, profileToSave ?? "auto");
      setKbPrefs(saved);
      if (task.project_id) {
        const nextManifest = await api.kbPlan(task.project_id, lastTurn?.prompt ?? task.title, {
          pinned: saved.pinned,
          excluded: saved.excluded,
          taskId: task.id,
          agent: session.engine,
          readOnly: inAnalysisPhase,
          taskProfile: saved.task_profile ?? "auto",
        });
        setKbPreviewOverride(nextManifest);
      }
      toast("已更新本任务上下文配置", "变更已保存，下一轮对话生效", "success");
    } catch (e) {
      toastError(e, "更新知识注入偏好失败");
    }
  };

  const handleConfirmExecute = async () => {
    if (confirmingExec || running) return;
    setConfirmingExec(true);
    try {
      await api.taskConfirmExecute(task.id);
      if (detail.security_policy === "read_only") {
        actions.setTaskSecurityPolicy?.(task.id, null);
      }
      toast("已开始执行", "已解除只读限制，Agent 将按确认方案修改代码", "success");
    } catch (e) {
      toastError(e, "启动执行失败");
    } finally {
      setConfirmingExec(false);
    }
  };

  const handleCompact = async () => {
    if (compacting || running) return;
    setCompacting(true);
    try {
      await api.compactTask(task.id);
      toast("已触发 L3 结构化压缩", "已生成 5 段式摘要并自动重注 L0/L1 规范", "success");
    } catch (e) {
      toastError(e, "压缩上下文失败");
    } finally {
      setCompacting(false);
    }
  };

  const rename = async () => {
    const t = await promptDialog("重命名任务", task.title);
    if (t) api.updateTask(task.id, { op: "rename", title: t }).catch(toastError);
  };

  const foreign = deviceId !== null && session.exec_device !== deviceId;
  const handleForceStop = async () => {
    if (stopping) return;
    setStopReqBusy(true);
    actions.markStopping?.(task.id);
    try {
      await api.interrupt(task.id);
      toast("已发送终止指令", "计时已冻结，正在回收子进程，已产生改动与日志均会保留", "info");
    } catch (e) {
      actions.clearStopping?.(task.id);
      toastError(e, "终止任务失败");
    } finally {
      setStopReqBusy(false);
    }
  };
  const restoreArchived = async () => {
    if (restoring) return;
    setRestoring(true);
    try {
      const res = await api.taskUnarchive(task.id);
      setWorkspaceReleased(false);
      toast("已恢复会话", res.note ?? task.title, "success");
    } catch (e) {
      toastError(e, "恢复会话失败");
    } finally {
      setRestoring(false);
    }
  };
  return (
    <div ref={root} onKeyDown={(e) => { if (split && panel && e.key === "Escape" && !e.defaultPrevented) setPanel(null); }} className={"taskpage" + (panel === "info" || panel === "jobs" || panel === "highlights" ? " with-info" : panel ? " with-panel" : "")} style={{ ...paneVar("--info-w", infoW, INFO), ...(panel === "sidechat" ? { "--chg-w": `${sideW}px` } as CSSProperties : paneVar("--chg-w", chgW, CHANGES)) }}>
      <Toolbar>
        <AgentMark engine={session.engine} name={agentDisplayName(session.engine, agents)} />
        <div className="ctool-title" onDoubleClick={rename} title={arenaLane ? `${task.title}（双击重命名）` : "双击重命名"}>
          {task.scratch && <span className="tag">临时</span>}
          {arenaLane ? `#${arenaLane.ordinal} ${agentDisplayName(session.engine, agents)}` : task.title}
        </div>
        <div className="crumb" title={[agentDisplayName(session.engine, agents), session.branch].filter(Boolean).join(" · ")}>
          {foreign && <Icon name="device" size={14} />}
          <span>{foreign && `${devices[session.exec_device] ?? "其他设备"} · `}{task.scratch ? "临时会话" : project?.name ?? "独立任务"}</span>
        </div>
        <RaceChip taskId={task.id} />
        <RelayChip view={relay} onClick={() => relayEnd.current?.scrollIntoView({ behavior: "smooth", block: "start" })} />
        <div className="spacer" data-tauri-drag-region />
        {!foreign && session.workspace_mode === "empty_dir" && session.cwd && (
          <button className="btn icon ghost" title="打开本机空工作区目录（查看附件与草稿）" aria-label="空工作区" onClick={() => openPath(session.cwd!).catch(toastError)}>
            <Icon name="folder" />
          </button>
        )}
        <OpenLocationButtons taskId={task.id} places={places} />
        <button className={"btn icon ghost tb-fold" + (panel === "info" ? " on" : "")} aria-pressed={panel === "info"} onClick={() => setPanel(panel === "info" ? null : "info")} title="会话信息" aria-label="会话信息">
          <Icon name="info" />
        </button>
        <button className={"btn icon ghost badged" + (runningJobs ? "" : " tb-fold") + (panel === "jobs" ? " on" : "")} aria-pressed={panel === "jobs"} onClick={() => setPanel(panel === "jobs" ? "info" : "jobs")}
          title={panel === "jobs" ? "切换到环境信息" : runningJobs ? `有 ${runningJobs} 条后台任务正在执行` : "后台任务"} aria-label={runningJobs ? `后台任务，${runningJobs} 条正在执行` : "后台任务"}>
          <Icon name="layers" />{runningJobs > 0 && <em className="badge">{runningJobs > 99 ? "99+" : runningJobs}</em>}
        </button>
        {!foreign && (highlights.length > 0 || panel === "highlights") && (
          <button
            type="button"
            className={"btn icon ghost badged tb-fold" + (panel === "highlights" ? " on" : "")}
            data-testid="highlights-toggle-btn"
            aria-pressed={panel === "highlights"}
            onClick={() => setPanel(panel === "highlights" ? null : "highlights")}
            title={highlights.length > 0 ? `会话标记，共 ${highlights.length} 条` : "会话标记"}
            aria-label={highlights.length > 0 ? `标记，${highlights.length} 条` : "标记"}
          >
            <Icon name="bookmark" />
            {highlights.length > 0 && <em className="badge">{highlights.length > 99 ? "99+" : highlights.length}</em>}
          </button>
        )}
        {canSideChat && (
          <button className={"btn icon ghost" + (panel === "sidechat" ? " on" : "")} aria-pressed={panel === "sidechat"} onClick={() => (panel === "sidechat" ? setPanel(null) : openSideChat())}
            title="边聊：不打断主任务，只读提问" aria-label="边聊">
            <Icon name="chat" />
          </button>
        )}
        <SplitButton />
        <span className="drift-slot" ref={setDriftSlot} />
        <MoreMenu
          detail={detail}
          foreign={foreign}
          running={running}
          activeOrPreparing={activeOrPreparing}
          stopping={stopping}
          onForceStop={handleForceStop}
          onCompact={handleCompact}
          places={places}
          onPanel={split ? setPanel : undefined}
        />
        {!foreign && session.workspace_mode !== "empty_dir" && (
          <button className={"btn icon ghost badged" + (panel === "changes" ? " on" : "")} aria-pressed={panel === "changes"} onClick={() => setPanel(panel === "changes" ? null : "changes")}
            title={changed ? `改动面板，${changed} 个文件` : "改动面板"} aria-label={changed ? `改动，${changed} 个文件` : "改动"}>
            <Icon name="diff" />{changed > 0 && <em className="badge">{changed > 99 ? "99+" : changed}</em>}
          </button>
        )}
      </Toolbar>
      <div className="task-body" style={paneVar("--conv-w", convW, CONV)}>
        {!task.scratch && (
          <TaskRequirementBar
            slot={driftSlot}
            taskId={task.id}
            projectId={task.project_id}
            disabled={foreign}
          />
        )}
        {!foreign && !task.scratch && session.workspace_mode === "in_place" && <WorkspaceGuard branch={session.branch} fallback={detail.workspace_fallback} />}
        {capsuleSync && (
          <div
            className={"banner " + (capsuleSync.status === "synced" ? "info" : "warn")}
            data-testid="capsule-auto-sync-banner"
          >
            <Icon name={capsuleSync.status === "synced" ? "checkCircle" : "alert"} />
            <span className="banner-t">
              {capsuleSync.status === "synced"
                ? capsuleSync.mode === "done"
                  ? `已自动将本回合结果回写并标记 ${capsuleSync.capsuleNo ? `#H-${capsuleSync.capsuleNo}` : "关联胶囊"} 完成`
                  : `已自动将只读分析结论同步至 ${capsuleSync.capsuleNo ? `#H-${capsuleSync.capsuleNo}` : "关联胶囊"}`
                : `自动回写 ${capsuleSync.capsuleNo ? `#H-${capsuleSync.capsuleNo}` : "关联胶囊"} 暂未成功：${capsuleSync.error ?? "请重试"}`}
            </span>
            {capsuleSync.status === "failed" && lastTurnForState && (
              <button
                type="button"
                className="btn small primary"
                disabled={retryingCapSync}
                onClick={async () => {
                  setRetryingCapSync(true);
                  try {
                    await syncCompletedTurnToCapsule(task.id, lastTurnForState, detail, {
                      force: true,
                      onToast: (title, body, level) => toast(title, body, level, task.id),
                    });
                  } finally {
                    setRetryingCapSync(false);
                  }
                }}
              >
                {retryingCapSync ? "重试中…" : "重试回写"}
              </button>
            )}
            <button
              type="button"
              className="btn small"
              onClick={() => actions.go({ kind: "capsules", hubId: capsuleSync.capsuleId, at: Date.now() })}
            >
              查看胶囊
            </button>
          </div>
        )}
        {task.archived_at && (
          <div className="banner archive-banner">
            <Icon name="archive" />
            <span className="banner-t">
              {workspaceReleased ? (
                <>
                  该会话已归档，隔离工作区已释放（分支 {session.branch ? <code>{session.branch}</code> : "已保留"} 完整保留）。恢复会话或直接发送消息将自动重建工作区。
                </>
              ) : (
                "该会话已归档。点击恢复可移回活动列表，或直接发送消息继续对话。"
              )}
            </span>
            <button className="btn small primary" disabled={restoring} onClick={restoreArchived}>
              {restoring ? "恢复中…" : workspaceReleased ? "恢复会话并重建工作区" : "恢复会话"}
            </button>
          </div>
        )}
        {awaitingExec && !running && !foreign && task.status !== "done" && task.status !== "stopped" && (
          <div className="banner info phase-banner">
            <Icon name="shield" />
            <span className="banner-t">
              <b>只读分析阶段（尚未修改代码）</b>：如需补充页面、按钮或验收口径请在下方直接回复；确认方案无误后点击「开始执行」进入改代码阶段。
              {suspendedSummary && <> <span className="muted">{suspendedSummary}</span></>}
            </span>
            <button className="btn small primary" disabled={confirmingExec} onClick={handleConfirmExecute}>
              {confirmingExec ? "启动中…" : "开始执行"}
            </button>
            <button
              className="btn small"
              disabled={stopping}
              onClick={handleForceStop}
            >
              {stopping ? "终止中…" : "停止任务"}
            </button>
          </div>
        )}
        {splitAdvice?.should_split && !running && !foreign && (
          <div className="banner warn small split-commit-banner" role="status">
            <Icon name="branch" size={14} />
            <span className="banner-t">
              <b>建议拆分提交</b>：{splitAdvice.reason}
            </span>
            <button
              className="btn small"
              onClick={() => setCommitMode("batch")}
            >
              按模块拆分提交…
            </button>
            <button
              className="btn small"
              onClick={() => setPanel("changes")}
            >
              查看改动
            </button>
          </div>
        )}
        <div
          className="cscroll"
          ref={scroller}
          onScroll={(e) => {
            const el = e.currentTarget;
            stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
            if (selection) setSelection(null);
          }}
        >
          <div
            className="thread"
            ref={threadRef}
            onMouseUp={handleThreadSelect}
            onKeyUp={handleThreadSelect}
            onClick={(e) => {
              const mark = (e.target as HTMLElement).closest<HTMLElement>("mark.dp-hl[data-hl-id]");
              if (mark) {
                const hid = mark.getAttribute("data-hl-id");
                if (hid) {
                  setActiveHighlightId(hid);
                  setPanel("highlights");
                }
              }
            }}
          >
            {foreign && (
              <div className="empty">
                <Icon name="device" size={26} className="empty-i" />
                该任务在其他设备上执行，这里只同步状态（{detail.turns.length} 个回合，{running ? "运行中" : "未在运行"}）；对话与改动请到执行设备查看。
              </div>
            )}
            {!foreign && detail.turns.map((t, idx) => (
              <TurnView
                key={t.id}
                agentId={session.engine}
                agentName={agentDisplayName(session.engine, agents)}
                turn={t}
                turnOrdinal={t.ordinal || idx + 1}
                expandedBubbles={expandedBubbles}
                items={detail.items.filter((i) => i.turn_id === t.id)}
                pending={pending}
                taskId={task.id}
                projectId={task.project_id}
                isLastTurn={idx === detail.turns.length - 1}
                canRetry={idx === detail.turns.length - 1 && !running && !foreign && !task.archived_at && !(relay && isRelayOpen(relay.chain.status))}
                running={running}
                taskTerminal={taskTerminal}
                stopping={stopping}
                dockedPersistedItemId={dockedChecklist?.persistedItemId ?? null}
                dockedApprovalIds={pendingApprovalsView.ids}
                onCancel={handleForceStop}
                kbPrefs={kbPrefs}
                kbPreviewOverride={idx === detail.turns.length - 1 ? kbPreviewOverride : null}
                onChangeKbPrefs={task.project_id ? handleUpdateKbPrefs : undefined}
                onCompact={handleCompact}
                onOpenSplitCommit={canGitWorkspace && !foreign ? () => setCommitMode("batch") : undefined}
                compacting={compacting}
                onSwitchAgent={(nextAgentId, retryPrompt) => {
                  setSwitchReq((prev) => ({ agentId: nextAgentId, prompt: retryPrompt, seq: (prev?.seq ?? 0) + 1 }));
                  toast("已切换 Agent", `已切换为 ${agentDisplayName(nextAgentId, agents)}，点击发送即可在同一工作区继续`, "info");
                }}
                live={live}
                usage={detail.usage.find((u) => u.turn_id === t.id)}
                fallbackModel={
                  detail.usage.findLast((u) => !!u.model)?.model ??
                  (detail.fork?.source_engine === session.engine ? detail.fork.model : null) ??
                  agents.find((a) => a.id === session.engine)?.default_model ??
                  null
                }
                fallbackEffort={
                  detail.usage.findLast((u) => !!u.effort)?.effort ??
                  (detail.fork?.source_engine === session.engine ? detail.fork.effort : null) ??
                  agents.find((a) => a.id === session.engine)?.default_effort ??
                  null
                }
              />
            ))}
            {deviceId === session.exec_device && !running && lastTurn && ["completed", "failed", "interrupted"].includes(lastTurn.status) &&
              <SessionSummary key={task.id + lastTurn.id} detail={detail} glance={glance} fresh={watchedTurn.current === lastTurn.id}
                onShowChanges={() => setPanel("changes")} onCommit={() => setCommitMode("single")} onMerged={workspaceChanged} />}
            {!foreign && relay && (
              <div ref={relayEnd}>
                <RelayCard taskId={task.id} view={relay} onView={setRelay} onShowChanges={() => setPanel("changes")} />
              </div>
            )}
            {!foreign && detail.turns.length === 0 && activeOrPreparing && (
              <LiveStatusCard
                taskId={task.id}
                agentName={agentDisplayName(session.engine, agents)}
                startedAt={live.progress?.startedAt ?? task.created_at}
                live={live}
                fallbackModel={
                  (detail.fork?.source_engine === session.engine ? detail.fork.model : null) ??
                  agents.find((a) => a.id === session.engine)?.default_model ??
                  null
                }
                fallbackEffort={
                  (detail.fork?.source_engine === session.engine ? detail.fork.effort : null) ??
                  agents.find((a) => a.id === session.engine)?.default_effort ??
                  null
                }
                stopping={stopping}
                onCancel={handleForceStop}
              />
            )}
            {!foreign && detail.turns.length === 0 && !activeOrPreparing && (
              <div className="turn-foot stopped" data-testid="zero-turn-terminal-banner">
                <Icon name={task.status === "done" ? "check" : "stop"} size={12} />
                {task.archived_at
                  ? "该会话已归档"
                  : task.status === "stopped"
                    ? "已停止（未进入执行回合）"
                    : task.status === "done"
                      ? "已完成"
                      : "任务待处理（尚未产生执行回合）"}
              </div>
            )}
          </div>
        </div>
        {!foreign && session.engine.startsWith("bot:") && <BotFeedback key={lastTurn?.id} detail={detail} handoff={activeTeam?.connected || LOCAL_SNAPSHOTS_ENABLED ? () => startCapsuleFromTask(detail, projects.find(p => p.id === task.project_id)?.remote_url ?? null) : undefined} />}
        {!foreign && (
          <Composer
            taskId={task.id}
            docked={checked && <AcceptanceCard taskId={task.id} view={checked} busy={running || preparing} onView={setChecked} />}
            sessionEngine={session.engine}
            fork={detail.fork}
            running={running}
            preparing={preparing}
            stopping={stopping}
            onStop={handleForceStop}
            inAnalysisPhase={inAnalysisPhase}
            projectId={task.project_id}
            relayLeg={relay && isRelayOpen(relay.chain.status) ? relay.chain.current : null}
            canRelay={!task.scratch && !arenaLane && canGitWorkspace && !session.engine.startsWith("bot:")}
            onRelay={setRelay}
            switchReq={switchReq}
            quotes={quotes}
            focusSeq={focusComposerSeq}
            onRemoveQuote={(id) => setQuotes((prev) => prev.filter((x) => x.id !== id))}
            onClearQuotes={() => setQuotes([])}
            onJumpQuote={(q) => (q.sourceRole === "sidechat" ? openSideChat({ chatId: q.turnId }) : jumpToMessage(q.turnId, q.itemId))}
            onSideChat={openSideChat}
            dockedChecklist={dockedChecklist}
            pendingApprovals={pendingApprovalsView.items}
            securityPolicy={detail.security_policy ?? null}
            taskSource={detail.source ?? null}
            waitingApproval={pendingApprovalsView.items.length > 0}
          />
        )}
        {!foreign && selection && (
          <SelectionToolbar
            selection={selection}
            onReply={handleReplyFromSelection}
            onHighlight={handleAddHighlight}
            onSideChat={handleSideChatFromSelection}
            onClose={() => setSelection(null)}
          />
        )}
        {(["left", "right"] as const).map((side) => (
          <Splitter key={side} className={`conv-split ${side}`} label={side === "left" ? "调整会话宽度（左侧）" : "调整会话宽度"} cssVar="--conv-w" scale={2}
            edge={side === "left" ? "right" : "left"} size={CONV} width={convW} onCommit={setConvW} limit={convLimit} />
        ))}
      </div>
      {split && panel && <div className="pane-scrim" onMouseDown={() => setPanel(null)} />}
      {(panel === "info" || panel === "jobs" || panel === "highlights") && <Splitter className="info-split" label="调整右侧面板宽度" cssVar="--info-w" edge="right" size={INFO} width={infoW} onCommit={setInfoW} limit={infoLimit} current={sidePanelWidth} />}
      {panel === "changes" && !foreign && <Splitter className="chg-split" label="调整改动面板宽度" cssVar="--chg-w" edge="right" size={CHANGES} width={chgW} onCommit={setChgW} limit={chgLimit} current={sidePanelWidth} />}
      {panel === "sidechat" && canSideChat && <Splitter className="chg-split" label="调整边聊宽度" cssVar="--chg-w" edge="right" size={SIDECHAT} width={sideW} onCommit={setSideW} limit={chgLimit} current={sidePanelWidth} />}
      {panel === "sidechat" && canSideChat && (
        <SideChatPanel
          key={task.id}
          taskId={task.id}
          engine={session.engine}
          branch={foreign || session.workspace_mode !== "worktree" ? null : session.branch}
          seed={sideSeed}
          canBringBack={!foreign}
          onBringBack={(q) => pushQuote({ quote: q.quote, turnId: q.chatId, itemId: q.messageId, turnOrdinal: 0, sourceRole: "sidechat", agentId: q.agentId, agentName: q.agentName })}
          onSpinOff={({ prompt, base }) => {
            const view = { kind: "new" as const, projectId: task.project_id ?? undefined, scratch: task.scratch || undefined, prompt, baseRef: base ?? undefined };
            // 分屏还有空位时开在旁边，否则直接打开新任务页
            if (split && pane.count < MAX_PANES) actions.splitOpen(view, "right");
            else actions.go(view);
          }}
          onClose={() => setPanel(null)}
        />
      )}
      {panel === "info" && <SessionInfo detail={detail} glance={glance} remoteUrl={project?.remote_url} project={task.scratch ? "临时会话" : project?.name ?? "独立任务"} close={() => setPanel(null)}
        act={{
          changes: foreign ? undefined : () => setPanel("changes"),
          git: foreign || !task.project_id ? undefined : () => actions.go({ kind: "git", projectId: task.project_id! }),
          sync: MULTI_DEVICE_SYNC_ENABLED ? () => actions.go({ kind: "settings", pane: "sync" }) : undefined,
          openProject: places.project ? () => { api.taskOpenFolder(task.id, "project").catch((e) => toastError(e, "打开目录失败")); } : undefined,
          bill: foreign ? undefined : () => threadRef.current?.querySelector(".turn:last-of-type .turn-kb-wrap")?.scrollIntoView({ block: "center", behavior: "smooth" }),
          focusApproval: foreign ? undefined : () => {
            const el = root.current?.querySelector<HTMLElement>('[data-testid="approval-dock"]');
            el?.scrollIntoView({ block: "nearest", behavior: "smooth" });
            el?.querySelector<HTMLButtonElement>(".approval-a button")?.focus();
          },
          refreshed: workspaceChanged,
        }} />}
      {panel === "jobs" && <JobsPanel taskId={task.id} jobs={jobs} foreign={foreign} onClose={() => setPanel(null)} />}
      {panel === "highlights" && !foreign && (
        <HighlightsPanel
          highlights={highlights}
          activeId={activeHighlightId}
          onJump={(hl) => jumpToMessage(hl.turn_id, hl.item_id, hl.id)}
          onReply={(hl) =>
            pushQuote({
              quote: hl.quote,
              turnId: hl.turn_id,
              itemId: hl.item_id,
              turnOrdinal: hl.turn_ordinal,
              sourceRole: hl.source_role,
              agentId: hl.agent_id ?? session.engine,
              agentName: agentDisplayName(hl.agent_id ?? session.engine, agents),
            })
          }
          onRemove={handleRemoveHighlight}
          onClose={() => setPanel(null)}
        />
      )}
      {panel === "changes" && !foreign && (
        <ChangesPanel
          detail={detail}
          glance={glance}
          tick={live.diffTick}
          onSideChat={(file, diff) => openSideChat({ context: { file_path: file, source_label: "改动", quote: diff.slice(0, 4000) } })}
          onClose={() => setPanel(null)}
          onWorkspaceChanged={workspaceChanged}
        />
      )}
      {commitMode && !foreign && (
        <CommitDialog
          target={`task:${task.id}`}
          taskTitle={task.title}
          initialMode={commitMode}
          onClose={() => setCommitMode(null)}
          onCommitted={workspaceChanged}
          onPushed={workspaceChanged}
        />
      )}
    </div>
  );
}

/** 直接改原目录时的一行提醒：分支与是否受保护始终可见，完整说明点开看。 */
function WorkspaceGuard({ branch, fallback }: { branch: string | null; fallback?: TaskDetail["workspace_fallback"] }) {
  const [open, setOpen] = useState(false);
  const guard = branchProtectionNotice(branch);
  const at = fallback?.branch || branch;
  return (
    <div className={"guard-bar" + (fallback ? " warn" : "")} data-testid={fallback ? "task-workspace-fallback-banner" : "task-inplace-guard-banner"} role="status">
      <div className="guard-h">
        <span className="guard-t"><strong>{fallback ? "工作区已降级：直接改原目录" : "直接改原目录"}</strong>{at && <> · <code>{at}</code></>}{(fallback ? fallback.protected_branch : guard.protectedBranch) && " · 受保护"}</span>
        <button type="button" className="btn small ghost" aria-expanded={open} onClick={() => setOpen(!open)}>{open ? "收起" : "说明"}</button>
      </div>
      {open && <div className="guard-b">
        {fallback && <p>{fallback.reason}</p>}
        <p>{fallback ? fallback.branch_protection_notice : guard.notice}</p>
        {fallback?.raw_error && <RawReason lines={[fallback.raw_error]} />}
      </div>}
    </div>
  );
}

/** 所属赛马与序号；已在赛马分屏里时不重复显示。 */
function RaceChip({ taskId }: { taskId: string }) {
  const lane = liveRace(useStore((s) => s.races?.[taskId]));
  const inArena = useStore((s) => !!lane && s.split?.raceId === lane.race_id);
  if (!lane || inArena) return null;
  return (
    <button type="button" className="btn small ghost race-chip" title={`${lane.title}：并排查看全部方案`} onClick={() => void openRace(lane.race_id, taskId)}>
      <Icon name="flag" size={13} />赛马 #{lane.ordinal}/{lane.total}<span className="race-chip-t">查看对比</span>
    </button>
  );
}

/** 工作区概况，顶栏角标、改动条与右侧栏共用一次查询；窗口恢复聚焦时自动复核，避免外部合并发版后状态滞后。 */
function useTaskGlance(id: string, on: boolean, stamp: string): TaskGlance | null | undefined {
  const [got, setGot] = useState<{ id: string; value: TaskGlance | null }>();
  const [focusTick, setFocusTick] = useState(0);
  useEffect(() => {
    if (!on) return;
    let last = 0;
    const bump = () => {
      if (document.visibilityState === "hidden") return;
      const now = Date.now();
      if (now - last < 1500) return;
      last = now;
      setFocusTick((n) => n + 1);
    };
    window.addEventListener("focus", bump);
    document.addEventListener("visibilitychange", bump);
    return () => {
      window.removeEventListener("focus", bump);
      document.removeEventListener("visibilitychange", bump);
    };
  }, [on]);
  useEffect(() => {
    if (!on || !api.taskGlance) return;
    let alive = true;
    Promise.resolve(api.taskGlance(id)).then((value) => {
      if (!alive) return;
      setGot({ id, value: value ?? null });
      if (value) actions.cacheDiffTotal?.(id, { additions: value.additions, deletions: value.deletions });
    }, () => { if (alive) setGot({ id, value: null }); });
    return () => { alive = false; };
  }, [id, on, stamp, focusTick]);
  return !on ? null : got?.id === id ? got.value : undefined;
}

/** 用户消息：过长时折叠并渐隐，点「展开」看全文。 */
function Bubble({
  text,
  forceOpen = false,
  anchorAttrs,
}: {
  text: string;
  forceOpen?: boolean;
  anchorAttrs?: Record<string, string | number>;
}) {
  const long = text.length > 420 || text.split("\n").length > 9;
  const [open, setOpen] = useState(false);
  const expanded = open || forceOpen;
  return (
    <div className="bubble">
      <div className={"bubble-c" + (long && !expanded ? " cut" : "")} {...anchorAttrs}>{text}</div>
      {long && <button type="button" className="bubble-x" aria-expanded={expanded} onClick={() => setOpen(!expanded)}>{expanded ? "收起" : "展开"}<Icon name="chevronDown" size={12} /></button>}
    </div>
  );
}

const STALL_THRESHOLD_MS = 25_000;
const TOOL_STALL_THRESHOLD_MS = 180_000;

const STAGE_LABEL: Record<string, string> = {
  workspace: "准备工作区",
  agent_boot: "启动 Agent",
  context: "装载上下文",
  turn_start: "发送请求",
  streaming: "生成输出",
  tool: "执行工具",
  stopping: "正在终止",
};

/** 「15 分钟」「40 秒」，后接「无新输出」。 */
const fmtIdle = (ms: number) => (ms >= 60_000 ? `${Math.floor(ms / 60_000)} 分钟` : `${Math.floor(ms / 1000)} 秒`);

export function LiveStatusCard({
  external = false,
  taskId,
  agentName,
  startedAt,
  live,
  usage,
  fallbackModel,
  fallbackEffort,
  planStep,
  retryPrompt,
  onCancel,
  onRetry,
  stopping = false,
  waitingInput = false,
  stallThresholdMs = STALL_THRESHOLD_MS,
}: {
  taskId: string;
  agentName: string;
  startedAt: number | null;
  live: ReturnType<typeof liveOf>;
  usage?: TurnUsage;
  fallbackModel?: string | null;
  fallbackEffort?: string | null;
  planStep?: string;
  retryPrompt?: string;
  onCancel?: () => void | Promise<void>;
  onRetry?: () => void | Promise<void>;
  stopping?: boolean;
  waitingInput?: boolean;
  stallThresholdMs?: number;
  external?: boolean;
}) {
  const progress = live.progress;
  const timing = useBotTimes(external)[taskId];
  const disconnected = !!timing?.lease && timing.lease < Date.now();
  const isStopping = !!timing?.frozen || stopping || progress?.stage === "stopping";
  const localFrozenRef = useRef<number | null>(null);
  if (isStopping && localFrozenRef.current == null) {
    localFrozenRef.current = progress?.frozenAt ?? Date.now();
  } else if (!isStopping) {
    localFrozenRef.current = null;
  }
  const now = useNow(!isStopping);
  const [acting, setActing] = useState<"retry" | "cancel" | null>(null);
  const effectiveNow = timing?.frozen ?? (disconnected && timing?.lease ? timing.lease-180000 : isStopping ? (progress?.frozenAt ?? localFrozenRef.current ?? now) : now);
  const effectiveStarted = startedAt ?? progress?.startedAt ?? effectiveNow;
  const elapsedMs = Math.max(0, effectiveNow - effectiveStarted);
  // 刚打开页面时没有实时进度，以打开时刻起算，避免一打开就提示卡住；审批结束后同样重新起算
  const resumedAt = useRef(Date.now());
  const sawWaiting = useRef(false);
  if (waitingInput) sawWaiting.current = true;
  if (waitingInput) resumedAt.current = now;
  const lastActivity = Math.max(progress?.lastActivityAt ?? resumedAt.current, effectiveStarted, waitingInput || sawWaiting.current ? resumedAt.current : 0);
  const idleMs = Math.max(0, effectiveNow - lastActivity);
  // 等待人工审批（waiting_input）期间暂停无进展超时提醒，避免 ACP/工具审批等待期误弹「当前步骤长时间无响应」
  // 命令执行中可以长时间没有输出，放宽到 3 分钟再提示
  const toolRunning = Object.keys(live.running).length > 0;
  const stalled = !isStopping && !waitingInput && idleMs >= (toolRunning ? Math.max(stallThresholdMs, TOOL_STALL_THRESHOLD_MS) : stallThresholdMs);

  const activeModel = progress?.model || usage?.model || fallbackModel || null;
  const activeEffort =
    progress?.effort ||
    usage?.effort ||
    fallbackEffort ||
    inferEffortFromModel(activeModel) ||
    null;
  const activeEffortText = effortLabel(activeEffort);
  const planNorm = useMemo(() => (live.plan ? normalizePlanPayload(live.plan) : null), [live.plan]);
  const planSummary = useMemo(() => (planNorm ? summarizeChecklist(planNorm, true) : null), [planNorm]);
  const barPercent = planSummary ? planSummary.percent : 0;
  const barIndeterminate = !planSummary || barPercent === 0;
  const activeStage = progress?.stage ?? "streaming";
  const activeLabel = external && isStopping ? "正在终止…" : disconnected ? "连接中断，等待心跳" : external && waitingInput ? "等待回答" : isStopping
    ? (progress?.stage === "stopping" && progress?.label ? progress.label : "正在终止并回收子进程…")
    : waitingInput
      ? "等待你的审批确认…"
      : (planStep || progress?.label || (activeStage === "workspace" ? "正在准备工作区…" : "正在工作…"));
  const steps = progress?.steps ?? [];

  const handleCancel = async () => {
    if (!onCancel || acting) return;
    setActing("cancel");
    try {
      await onCancel();
    } finally {
      setActing(null);
    }
  };

  const handleRetry = async () => {
    if (!onRetry || acting) return;
    setActing("retry");
    try {
      await onRetry();
    } finally {
      setActing(null);
    }
  };

  // 审批卡就在上方，不再重复一行「等待你的审批确认」
  if (waitingInput && !isStopping) return null;

  return (
    <div className={"live-status-card" + (stalled ? " stalled" : "")} data-task-id={taskId} role="status">
      <div className="working" style={{ justifyContent: "space-between", flexWrap: "wrap", gap: 8 }}>
        <div className="row-flex" style={{ gap: 6, flexWrap: "wrap" }}>
          {isStopping ? <Icon name="stop" size={13} /> : <span className="run-dots"><i /><i /><i /></span>}
          <span className={isStopping ? "" : "shimmer"}>{activeLabel}</span>
          <span className="pill">{agentName}</span>
          {activeModel && <span className="pill" data-testid="live-model">{activeModel}</span>}
          {activeEffortText && (
            <span className="pill" data-testid="live-effort" title={`推理强度：${activeEffortText}`}>
              强度 {activeEffortText}
            </span>
          )}
          <time className="muted small" data-testid="live-elapsed-time">已用时 {clock(elapsedMs)}</time>
        </div>
      </div>
      {!isStopping && !stalled && (
        <div
          className="live-bar"
          data-testid="live-progress-bar"
          role="progressbar"
          aria-label="当前执行进度"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={barIndeterminate ? undefined : barPercent}
        >
          <div
            className={"live-bar-fill" + (barIndeterminate ? " is-indeterminate" : " is-flowing")}
            style={barIndeterminate ? undefined : { width: `${barPercent}%` }}
          />
        </div>
      )}
      {steps.length > 0 && (
        <div className="row-flex small muted" style={{ flexWrap: "wrap", gap: 6, marginTop: 6 }}>
          {steps.map((s, idx) => {
            const isCurrent = idx === steps.length - 1;
            return (
              <span key={`${s.stage}-${idx}`} className={"pill" + (isCurrent ? " team-st-ok" : "")}>
                {isCurrent ? "● " : "✓ "}
                {STAGE_LABEL[s.stage] ?? s.stage}
              </span>
            );
          })}
        </div>
      )}
      {stalled && (
        <div className="banner warn small" role="alert" style={{ marginTop: 8 }}>
          <Icon name="clock" size={14} />
          <span className="banner-t">
            <b>已 {fmtIdle(idleMs)}无新输出</b><span className="muted"> · 停留在「{activeLabel}」</span>
          </span>
          {onRetry && retryPrompt && (
            <button type="button" className="btn small" disabled={acting !== null} onClick={handleRetry}>
              {acting === "retry" ? "重试中…" : "重试"}
            </button>
          )}
          {onCancel && (
            <button type="button" className="btn small ghost" disabled={acting !== null} onClick={handleCancel}>
              {acting === "cancel" ? "终止中…" : "取消"}
            </button>
          )}
          <button
            type="button"
            className="btn small ghost"
            onClick={() =>
              openFeedbackDialog({
                taskId,
                stage: "dispatch",
                category: "dispatch",
                title: `任务长时间无响应（${activeLabel}）`,
                phenomenon: `停留在「${activeLabel}」，已等待 ${Math.floor(idleMs / 1000)} 秒未收到新输出`,
                expected: "Agent 持续流式输出或及时返回结果/报错",
                model: activeModel,
                effort: activeEffort,
              })
            }
          >
            <Icon name="info" size={12} />反馈与诊断
          </button>
        </div>
      )}
    </div>
  );
}

function MoreMenu({
  detail,
  foreign,
  running,
  activeOrPreparing,
  stopping,
  onForceStop,
  onCompact,
  places,
  onPanel,
}: {
  detail: TaskDetail;
  foreign: boolean;
  running: boolean;
  activeOrPreparing: boolean;
  stopping: boolean;
  onForceStop: () => void;
  onCompact: () => void;
  places: TaskPlaces;
  /** 分屏时窄格顶栏放不下次要按钮，从菜单打开对应面板 */
  onPanel?: (panel: "info" | "jobs" | "highlights") => void;
}) {
  const [open, setOpen] = useState(false);
  const btn = useRef<HTMLButtonElement>(null);
  const task = detail.task;
  const session = detail.sessions[detail.sessions.length - 1];
  const projects = useStore((s) => s.projects);
  const activeTeam = useStore(activeTeamOf);
  const expertFlags = useExpertFlags();
  const canFork = detail.turns.some((t) => ["completed", "failed", "interrupted"].includes(t.status));
  const act = (f: () => Promise<unknown> | void) => async () => {
    setOpen(false);
    try {
      await f();
    } catch (e) {
      toastError(e);
    }
  };
  return (
    <>
      <button ref={btn} className="btn icon ghost" aria-label="更多操作" title="更多操作" aria-haspopup="menu" onClick={() => setOpen(true)}>
        <Icon name="more" />
      </button>
      {open && (
        <Menu anchor={{ el: btn.current!, align: "right" }} onClose={() => setOpen(false)}>
            {!foreign && activeOrPreparing && (
              <>
                <MenuItem icon="stop" danger disabled={stopping} onClick={act(() => onForceStop())}>
                  {stopping ? "终止中…" : "终止当前任务"}
                </MenuItem>
                <hr />
              </>
            )}
            {onPanel && (
              <>
                <MenuItem icon="info" onClick={() => { setOpen(false); onPanel("info"); }}>会话信息</MenuItem>
                <MenuItem icon="layers" onClick={() => { setOpen(false); onPanel("jobs"); }}>后台任务</MenuItem>
                {!foreign && <MenuItem icon="bookmark" onClick={() => { setOpen(false); onPanel("highlights"); }}>会话标记</MenuItem>}
                <OpenLocationItems taskId={task.id} places={places} onDone={() => setOpen(false)} />
                <OpenTerminalItem taskId={task.id} places={places} onDone={() => setOpen(false)} />
                <hr />
              </>
            )}
            {session.cwd && !(onPanel && (places.project || places.worktree)) && <MenuItem icon="folder" onClick={act(() => openPath(session.cwd!))}>打开工作目录</MenuItem>}
            {session.cwd && <MenuItem icon="copy" onClick={act(() => navigator.clipboard.writeText(session.cwd!))}>复制工作目录路径</MenuItem>}
            {session.branch && <MenuItem icon="branch" onClick={act(() => navigator.clipboard.writeText(session.branch!))}>复制分支名</MenuItem>}
            <MenuItem icon="spark"
              disabled={running}
              onClick={act(() => onCompact())}
            >
              {expertFlags.injectionDetails ? "结构化压缩上下文（重注 L0/L1）" : "压缩对话上下文"}
            </MenuItem>
            <MenuItem icon="spark"
              onClick={act(async () => {
                const text = await promptDialog("新上下文", "", { body: <p className="muted">保留工作区与改动，开启全新对话上下文。输入首条消息：</p>, multiline: true });
                if (text) await api.dispatch(task.id, text, "fresh_context");
              })}
            >
              新上下文继续…
            </MenuItem>
            {!foreign && (
              <MenuItem icon="branch"
                disabled={!canFork}
                onClick={act(async () => {
                  const d = await api.taskFork(task.id);
                  await actions.loadDetail(d.task.id);
                  actions.go({ kind: "task", id: d.task.id });
                  toast("已分叉会话", (running ? "已复制结束的回合，进行中的回合未包含。" : "") + "原会话未提交的改动不会带过来。", "success");
                })}
              >
                分叉会话
              </MenuItem>
            )}
            <MenuItem icon="file" onClick={act(() => exportTaskFlow(task.id))}>导出为 Markdown…</MenuItem>
            {!task.scratch && (activeTeam?.connected || LOCAL_SNAPSHOTS_ENABLED) && (
              <MenuItem icon="relay" onClick={act(() => startCapsuleFromTask(detail, projects.find((p) => p.id === task.project_id)?.remote_url ?? null))}>
                {activeTeam?.connected ? "发起接力胶囊…" : "创建本机快照…"}
              </MenuItem>
            )}
            {task.scratch && (
              <MenuItem icon="checkCircle"
                disabled={session?.status === "running" || session?.status === "waiting_input"}
                onClick={act(async () => {
                  await api.updateTask(task.id, { op: "promote", project_id: null });
                  toast("已转为正式任务", "文件已移至正式目录，下次派活将使用新上下文", "success");
                })}
              >
                转为正式任务
              </MenuItem>
            )}
            {!task.archived_at ? (
              <MenuItem
                icon="archive"
                onClick={act(async () => {
                  const res = await api.taskArchive(task.id);
                  toast("已归档", res.note ?? task.title, "info");
                })}
              >
                归档
              </MenuItem>
            ) : (
              <MenuItem
                icon="archive"
                onClick={act(async () => {
                  const res = await api.taskUnarchive(task.id);
                  toast("已恢复会话", res.note ?? task.title, "success");
                })}
              >
                恢复会话
              </MenuItem>
            )}
            <hr />
            <MenuItem
              icon="info"
              onClick={() => {
                setOpen(false);
                const lastTurn = detail.turns[detail.turns.length - 1];
                const lastUsage = detail.usage.find((u) => u.turn_id === lastTurn?.id) ?? detail.usage[detail.usage.length - 1];
                openFeedbackDialog({
                  taskId: task.id,
                  sessionId: session?.id,
                  turnId: lastTurn?.id,
                  agentId: session?.engine,
                  model: lastUsage?.model ?? null,
                  effort: lastUsage?.effort ?? null,
                  stage: "dispatch",
                  category: lastTurn?.status === "failed" ? "dispatch" : "bug",
                  errorRaw: lastTurn?.failure_message ?? undefined,
                });
              }}
            >
              反馈与诊断…
            </MenuItem>
        </Menu>
      )}
    </>
  );
}

function textOfUser(p: any): string {
  return (p?.content ?? []).filter((c: any) => c.type === "text").map((c: any) => c.text).join("\n");
}

type Block = { kind: "single"; item: TurnItem } | { kind: "group"; items: TurnItem[] };

function groupItems(items: TurnItem[]): Block[] {
  const out: Block[] = [];
  // 附件与“附带的知识”先于用户消息落库，显示时放到消息之后
  const isKb = (i: TurnItem) => i.kind === "notice" && (i.payload?.type === "knowledge" || i.payload?.type === "attachments");
  const at = items.findIndex((i) => i.kind === "user_message");
  if (at > 0 && items.slice(0, at).some(isKb)) items = [...items.slice(0, at).filter((i) => !isKb(i)), items[at], ...items.slice(0, at).filter(isKb), ...items.slice(at + 1)];
  for (const it of items) {
    if (TOOLISH.has(it.kind)) {
      const last = out[out.length - 1];
      if (last && last.kind === "group") last.items.push(it);
      else out.push({ kind: "group", items: [it] });
    } else out.push({ kind: "single", item: it });
  }
  return out;
}

function groupSummary(items: TurnItem[]): string {
  const c = { cmd: 0, file: 0, tool: 0, think: 0 };
  const files = new Set<string>();
  for (const i of items) {
    if (i.kind === "command") c.cmd++;
    else if (i.kind === "file_change") {
      c.file++;
      (i.payload.changes ?? []).forEach((ch: any) => files.add(ch.path));
    } else if (i.kind === "reasoning") c.think++;
    else c.tool++;
  }
  const parts = [];
  if (c.think) parts.push(`思考了 ${c.think} 次`);
  if (c.cmd) parts.push(`运行了 ${c.cmd} 条命令`);
  if (files.size) parts.push(`修改了 ${files.size} 个文件`);
  if (c.tool) parts.push(`调用了 ${c.tool} 个工具`);
  return parts.join("、");
}

export function extractErrorItemText(p: any): string {
  if (!p) return "";
  const text = p?.error?.message ?? p?.message ?? p?.text;
  if (typeof text === "string" && text.trim()) return text.trim();
  return JSON.stringify(p).slice(0, 400);
}

const normErr = (s: string) => s.replace(/\s+/g, " ").trim().toLowerCase();

/** 失败回合已经由底部失败卡展示完整报错时，去掉步骤流里内容重复的 error 条目。 */
export function filterDuplicateErrorItems(items: TurnItem[], turn: Turn, showFailureCard: boolean): TurnItem[] {
  const failNorm = showFailureCard && turn.failure_message ? normErr(turn.failure_message) : "";
  const seen = new Set<string>();
  return items.filter((item) => {
    if (item.kind !== "error") return true;
    const raw = extractErrorItemText(item.payload);
    const key = normErr(raw);
    if (!key) return !showFailureCard;
    if (
      failNorm &&
      (key === failNorm ||
        (key.length >= 8 && failNorm.includes(key)) ||
        (failNorm.length >= 8 && key.includes(failNorm)) ||
        item.payload?.type === "bot_failed")
    ) {
      return false;
    }
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
}

export function dispatchFailure(message: string, agentId: string, agentName?: string) {
  const st = getState();
  const agent = st.discoveredAgents.find((a) => a.id === agentId);
  const resolvedName = agentName || agentDisplayName(agentId, st.agents) || agent?.name || agentId;
  const hostOs = typeof document !== "undefined" ? document.documentElement.dataset.os : undefined;
  return humanizePilotError(message, "dispatch", {
    os: hostOs,
    agentName: resolvedName,
    installHint: agent?.install_hint,
    loginHint: agent?.login_hint,
  });
}

function TurnView({
  agentId,
  agentName,
  turn,
  turnOrdinal,
  expandedBubbles,
  items,
  pending,
  taskId,
  projectId,
  isLastTurn,
  canRetry = false,
  running,
  taskTerminal = false,
  stopping = false,
  dockedPersistedItemId = null,
  dockedApprovalIds,
  onCancel,
  kbPrefs,
  kbPreviewOverride,
  onChangeKbPrefs,
  onCompact,
  onOpenSplitCommit,
  compacting,
  onSwitchAgent,
  live,
  usage,
  fallbackModel,
  fallbackEffort,
}: {
  usage?: TurnUsage;
  fallbackModel?: string | null;
  fallbackEffort?: string | null;
  agentId: string;
  agentName: string;
  turn: Turn;
  turnOrdinal: number;
  expandedBubbles: Record<string, boolean>;
  items: TurnItem[];
  pending: Set<string>;
  taskId: string;
  projectId: string | null;
  isLastTurn: boolean;
  /** 失败后可直接重试或归档：本机最新一轮，且不由接力接管 */
  canRetry?: boolean;
  running: boolean;
  taskTerminal?: boolean;
  stopping?: boolean;
  dockedPersistedItemId?: string | null;
  dockedApprovalIds?: Set<string>;
  onCancel?: () => void | Promise<void>;
  kbPrefs: TaskKbPrefs;
  kbPreviewOverride: KnowledgeManifest | null;
  onChangeKbPrefs?: (pinned: string[], excluded: string[], nextProfile?: TaskProfile | null) => void;
  onCompact: () => void;
  onOpenSplitCommit?: () => void;
  compacting: boolean;
  onSwitchAgent?: (agentId: string, retryPrompt?: string) => void;
  live: ReturnType<typeof liveOf>;
}) {
  const acceptance = useStore((x) => x.briefs?.[taskId]?.acceptance);
  const hasUser = items.some((i) => i.kind === "user_message");
  const showFailureCard = turn.status === "failed" && Boolean(turn.failure_message || canRetry);
  const visibleItems = useMemo(
    () => filterDuplicateErrorItems(items, turn, showFailureCard),
    [items, turn, showFailureCard],
  );
  const blocks = useMemo(() => groupItems(visibleItems), [visibleItems]);
  const { resolved, resolvedBy } = useMemo(() => {
    const m: Record<string, string> = {};
    const by: Record<string, string> = {};
    for (const i of items) {
      if (i.kind === "notice" && i.payload?.type === "approvalResolved") {
        m[i.payload.approvalId] = i.payload.decision;
        if (typeof i.payload.approvedBy === "string") by[i.payload.approvalId] = i.payload.approvedBy;
      }
    }
    return { resolved: m, resolvedBy: by };
  }, [items]);
  const hasKbNotice = useMemo(() => items.some((i) => i.kind === "notice" && i.payload?.type === "knowledge"), [items]);
  const l2Expanded = useMemo<L2ExpandedItem[]>(() => {
    const out: L2ExpandedItem[] = [];
    for (const i of items) {
      if (i.kind === "notice" && i.payload?.type === "knowledge_expanded" && i.payload?.path) {
        out.push({ path: i.payload.path, title: i.payload.title, tokens: i.payload.tokens, source: i.payload.source });
      }
    }
    return out;
  }, [items]);
  const isLive = !taskTerminal && (turn.status === "running" || turn.status === "waiting_input" || turn.status === "queued");
  const liveActiveStep = useMemo(() => {
    const normalized = normalizePlanPayload(live.plan);
    if (!normalized) return undefined;
    const step = summarizeChecklist(normalized, true).activeStep;
    return step ? (step.activeForm ?? step.title) : undefined;
  }, [live.plan]);
  const deltas = Object.entries(live.deltas).filter(([, d]) => d.turnId === turn.id);
  const runningItems = Object.values(live.running);
  const failHint = dispatchFailure(turn.failure_message || "Agent 没有返回失败原因", agentId, agentName);
  const dur = turn.ended_at && turn.started_at ? Math.round((turn.ended_at - turn.started_at) / 1000) : null;

  return (
    <div className="turn">
      {!hasUser && (
        <div className="msg user">
          <Bubble
            text={turn.prompt}
            forceOpen={!!expandedBubbles[`${turn.id}::prompt`]}
            anchorAttrs={{
              "data-hl-msg": "1",
              "data-turn-id": turn.id,
              "data-item-id": "prompt",
              "data-turn-ordinal": turnOrdinal,
              "data-source-role": "user",
              "data-agent-id": agentId,
              "data-agent-name": agentName,
            }}
          />
        </div>
      )}
      {blocks.map((b, i) =>
        b.kind === "group" ? (
          <ToolGroup key={i} items={b.items} />
        ) : (
          <ItemView
            key={b.item.id}
            item={b.item}
            turnId={turn.id}
            turnOrdinal={turnOrdinal}
            agentId={agentId}
            agentName={agentName}
            forceOpenBubble={!!expandedBubbles[`${turn.id}::${b.item.id}`]}
            taskId={taskId}
            pending={pending}
            resolved={resolved}
            resolvedBy={resolvedBy}
            projectId={projectId}
            isLastTurn={isLastTurn}
            running={running}
            dockedPersistedItemId={dockedPersistedItemId}
            dockedApprovalIds={dockedApprovalIds}
            hasKbNotice={hasKbNotice}
            l2Expanded={l2Expanded}
            kbPrefs={kbPrefs}
            kbPreviewOverride={kbPreviewOverride}
            onChangeKbPrefs={onChangeKbPrefs}
            onCompact={onCompact}
            onOpenSplitCommit={onOpenSplitCommit}
            compacting={compacting}
            onSwitchAgent={onSwitchAgent ? (aid) => onSwitchAgent(aid, turn.prompt) : undefined}
            usage={usage}
          />
        ),
      )}
      {isLive && runningItems.length > 0 && (
        <div className="tool-live">
          {runningItems.map((it: any) => (
            <div key={it.id} className="live-row">
              <span className="spin" />{it.type === "commandExecution" ? <code>{shortCmd(it.command)}</code> : it.type === "fileChange" ? "正在修改文件…" : `${it.type}…`}
            </div>
          ))}
        </div>
      )}
      {isLive &&
        deltas.map(([id, d]) =>
          d.kind === "agent" ? (
            <div key={id} className="msg agent"><Markdown inThread text={stripHandoff(d.text)} /></div>
          ) : d.kind === "reasoning" ? (
            <div key={id} className="think muted">{d.text}</div>
          ) : null,
        )}
      {isLive && turn.status === "queued" && <div className="turn-foot">待唤醒 · 已入队</div>}
      {isLive && turn.status !== "queued" && (
        <LiveStatusCard
          external={agentId.startsWith("bot:")}
          taskId={taskId}
          agentName={agentName}
          startedAt={turn.started_at}
          live={live}
          usage={usage}
          fallbackModel={fallbackModel}
          fallbackEffort={fallbackEffort}
          planStep={liveActiveStep}
          retryPrompt={turn.prompt}
          stopping={stopping}
          waitingInput={
            turn.status === "waiting_input" ||
            (isLastTurn && (dockedApprovalIds?.size ?? 0) > 0) ||
            items.some(
              (i) =>
                i.kind === "approval_request" &&
                typeof i.payload?.approvalId === "string" &&
                !resolved[i.payload.approvalId] &&
                pending.has(i.payload.approvalId),
            )
          }
          onCancel={onCancel ?? (() => api.interrupt(taskId).catch(toastError))}
          onRetry={async () => {
            const to = { model: live.progress?.model ?? usage?.model ?? null, effort: live.progress?.effort ?? usage?.effort ?? null };
            try {
              await stopTurn(taskId, turn.id);
              await retryTurn(taskId, turn, items, to);
              toast("已重新发送本回合", undefined, "info");
            } catch (e) {
              toastError(e, "重试失败");
            }
          }}
        />
      )}
      {showFailureCard && (
        <div className="pilot-inline-err">
          <HumanErrorCard
            agentId={agentId}
            agentName={agentName}
            hint={failHint}
            stage="dispatch"
            compact
            actions={canRetry && <FailedTurnActions taskId={taskId} turn={turn} items={items} agentId={agentId} usage={usage} primary={!failHint.action || failHint.action === "recheck"} />}
            details={
              <div className="small muted">
                {[
                  agentName,
                  usage?.model,
                  turn.started_at && `开始于 ${new Date(turn.started_at).toLocaleString()}`,
                  dur !== null && `运行 ${clock(dur * 1000)}`,
                  turn.failure_kind && `错误类型 ${turn.failure_kind}`,
                  `回合 ${turn.id}`,
                ].filter(Boolean).join(" · ")}
              </div>
            }
            feedbackContext={{
              taskId,
              sessionId: turn.session_id,
              turnId: turn.id,
              agentId,
              model: usage?.model ?? null,
              effort: usage?.effort ?? null,
            }}
            onAction={(kind) => {
              if (kind === "open_agents") actions.go({ kind: "settings", pane: "engine", agentId });
              else if (kind === "open_team") actions.go({ kind: "team" });
            }}
            onRetryDispatch={!canRetry ? undefined : async () => {
              try {
                await retryTurn(taskId, turn, items, { model: usage?.model ?? null, effort: usage?.effort ?? null });
                toast("已重新发送本回合", undefined, "info");
              } catch (e) {
                toastError(e, "重试失败");
              }
            }}
          />
        </div>
      )}
      <div className={"turn-foot " + turn.status}>
        {turn.status === "completed" && <><Icon name="check" size={13} />{turnDoneText(acceptance)}{dur !== null && ` · ${clock(dur * 1000)}`}</>}
        {turn.status === "failed" && <><Icon name="x" size={12} />本回合失败</>}
        {turn.status === "interrupted" && <><Icon name="stop" size={12} />已停止{turn.failure_message ? `：${turn.failure_message}` : ""}</>}
        {usage && turn.ended_at && (
          <span
            title={[
              `累计输入 ${usage.input.toLocaleString()}（缓存 ${usage.cached.toLocaleString()}），输出 ${usage.output.toLocaleString()}（推理 ${usage.reasoning.toLocaleString()}）`,
              usage.calls ? `调用 ${usage.calls} 次` : "",
              usage.peak_context
                ? (() => {
                    const win = resolveContextWindow(usage.model, usage.context_window);
                    const pct = Math.min(100, Math.max(0, Math.floor((usage.peak_context * 100) / win)));
                    return `峰值上下文 ${pct}%（${usage.peak_context.toLocaleString()} / ${win.toLocaleString()}）`;
                  })()
                : "",
              usage.model ? `${usage.model}${usage.effort ? ` · ${usage.effort}` : ""}` : "",
            ].filter(Boolean).join(" · ")}
          >
            {["completed", "failed", "interrupted"].includes(turn.status) && "· "}{fmtTok(usage.total)} Token
          </span>
        )}
      </div>
      <span className="hidden">{taskId}</span>
    </div>
  );
}


function ToolGroup({ items }: { items: TurnItem[] }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="tgroup">
      <button className="tgroup-h" aria-expanded={open} onClick={() => setOpen(!open)}>
        {groupSummary(items)}<Icon name="chevron" size={11} className="chev" />
      </button>
      {open && <div className="tgroup-b">{items.map((i) => <ToolItem key={i.id} item={i} />)}</div>}
    </div>
  );
}

function ToolItem({ item }: { item: TurnItem }) {
  const [open, setOpen] = useState(false);
  const p = item.payload;
  if (item.kind === "reasoning") return <div className="think muted">{(p.summary ?? []).join("\n")}</div>;
  if (item.kind === "command") {
    const failed = p.exitCode !== undefined && p.exitCode !== null && p.exitCode !== 0;
    return (
      <div className="titem">
        <button className="titem-h" aria-expanded={open} onClick={() => setOpen(!open)}>
          <Icon name={failed ? "x" : "terminal"} size={14} className={failed ? "bad" : ""} /><code>{shortCmd(p.command)}</code>
          {p.durationMs != null && <span className="titem-m">{Math.round(p.durationMs / 100) / 10}s</span>}
        </button>
        {open && <CommandBody command={p.command ?? ""} output={p.aggregatedOutput} />}
      </div>
    );
  }
  if (item.kind === "file_change") {
    return (
      <div className="titem">
        {(p.changes ?? []).map((c: any) => (
          <details key={c.path}>
            <summary>
              <Icon name="pencil" size={14} />{c.kind?.type === "add" ? "新增" : c.kind?.type === "delete" ? "删除" : "修改"}<code>{c.path}</code>
            </summary>
            <DiffView diff={c.diff ?? ""} />
          </details>
        ))}
      </div>
    );
  }
  const label = p.type === "mcpToolCall" ? `${p.server}.${p.tool}` : p.type === "webSearch" ? `搜索：${p.query ?? ""}` : p.type;
  return (
    <div className="titem">
      <button className="titem-h" aria-expanded={open} onClick={() => setOpen(!open)}>
        <Icon name={p.type === "webSearch" ? "search" : "tool"} size={14} /><span>{label}</span>
      </button>
      {open && <pre className="out">{outputPreview(JSON.stringify(p, null, 2))}</pre>}
    </div>
  );
}

function ItemView({
  item,
  turnId,
  turnOrdinal,
  agentId,
  agentName,
  forceOpenBubble,
  taskId,
  pending,
  resolved,
  resolvedBy,
  projectId,
  isLastTurn,
  running,
  dockedPersistedItemId,
  dockedApprovalIds,
  hasKbNotice,
  l2Expanded,
  kbPrefs,
  kbPreviewOverride,
  onChangeKbPrefs,
  onCompact,
  onOpenSplitCommit,
  compacting,
  onSwitchAgent,
  usage,
}: {
  item: TurnItem;
  turnId: string;
  turnOrdinal: number;
  agentId: string;
  agentName: string;
  forceOpenBubble: boolean;
  taskId: string;
  pending: Set<string>;
  resolved: Record<string, string>;
  resolvedBy?: Record<string, string>;
  projectId: string | null;
  isLastTurn: boolean;
  running: boolean;
  dockedPersistedItemId: string | null;
  dockedApprovalIds?: Set<string>;
  hasKbNotice: boolean;
  l2Expanded: L2ExpandedItem[];
  kbPrefs: TaskKbPrefs;
  kbPreviewOverride: KnowledgeManifest | null;
  onChangeKbPrefs?: (pinned: string[], excluded: string[], nextProfile?: TaskProfile | null) => void;
  onCompact: () => void;
  onOpenSplitCommit?: () => void;
  compacting: boolean;
  onSwitchAgent?: (agentId: string) => void;
  usage?: TurnUsage;
}) {
  const p = item.payload;
  const userAnchor = {
    "data-hl-msg": "1",
    "data-turn-id": turnId,
    "data-item-id": item.id,
    "data-turn-ordinal": turnOrdinal,
    "data-source-role": "user",
    "data-agent-id": agentId,
    "data-agent-name": agentName,
  };
  const expertFlags = useExpertFlags();
  const agentAnchor = {
    "data-hl-msg": "1",
    "data-turn-id": turnId,
    "data-item-id": item.id,
    "data-turn-ordinal": turnOrdinal,
    "data-source-role": "agent",
    "data-agent-id": agentId,
    "data-agent-name": agentName,
  };
  switch (item.kind) {
    case "user_message":
      return (
        <div className="msg user">
          <Bubble text={textOfUser(p)} forceOpen={forceOpenBubble} anchorAttrs={userAnchor} />
        </div>
      );
    case "agent_message":
      return (
        <div className="msg agent" {...agentAnchor}>
          <Markdown inThread text={stripHandoff(p.text ?? "")} />
        </div>
      );
    case "todo":
      if (p.type === "planSnapshot") {
        if (dockedPersistedItemId === item.id) return null;
        return (
          <TaskChecklist
            data={p}
            variant="inline"
            scopeKey={`${turnId}:${item.id}`}
            defaultExpanded={isLastTurn}
          />
        );
      }
      return <div className="msg agent" {...agentAnchor}><Markdown inThread text={p.text ?? ""} /></div>;
    case "approval_request":
      if (dockedApprovalIds?.has(p.approvalId)) return null;
      return <ApprovalCard taskId={taskId} payload={p} active={pending.has(p.approvalId)} decision={resolved[p.approvalId]} approvedBy={resolvedBy?.[p.approvalId]} />;
    case "error":
      return <div className="err-card"><Icon name="alert" /><span>{extractErrorItemText(p)}</span></div>;
    case "notice":
      if (p.type === "approvalResolved") return null;
      if (p.type === "unclosed_checklist") {
        return (
          <div className="notice unclosed-notice" role="status">
            <Icon name="alert" size={13} />
            <span>{p.text ?? "检测到任务未闭环（疑似提前收尾），请核对剩余项。"}</span>
          </div>
        );
      }
      if (p.type === "attachments") return <div className="att-msg"><AttachStrip list={p.files ?? []} /></div>;
      if (p.type === "phase") {
        return (
          <div className="notice phase-notice">
            <Icon name="shield" size={13} />
            <span>{p.text ?? "只读分析阶段（禁止修改文件）"}</span>
          </div>
        );
      }
      if (p.type === "knowledge") {
        const manifest = (isLastTurn && kbPreviewOverride) ? kbPreviewOverride : (p.manifest ?? null);
        return (
          <div className="turn-kb-wrap">
            <KbContextBill
              projectId={projectId}
              manifest={manifest}
              legacyEntries={p.entries ?? []}
              l2Expanded={l2Expanded}
              pinned={kbPrefs.pinned}
              excluded={kbPrefs.excluded}
              editable={isLastTurn && !!onChangeKbPrefs}
              onChangePrefs={onChangeKbPrefs ? (pin, ex) => onChangeKbPrefs(pin, ex) : undefined}
              taskProfileOverride={isLastTurn ? (kbPrefs.task_profile ?? null) : null}
              onChangeProfile={isLastTurn && onChangeKbPrefs ? (prof) => onChangeKbPrefs(kbPrefs.pinned, kbPrefs.excluded, prof) : undefined}
              turnUsage={usage ?? null}
              hintText={isLastTurn && kbPreviewOverride ? "已更新偏好（下一轮生效）" : undefined}
            />
          </div>
        );
      }
      if (p.type === "kb_tool_call") {
        if (hasKbNotice) return null;
        const showTech = expertFlags.tokenBill || expertFlags.injectionDetails;
        return (
          <div className="notice">
            <Icon name="search" size={13} />
            <span>
              {showTech
                ? `L2 知识检索（${p.tool}）：${p.query_or_path}${expertFlags.tokenBill && p.tokens ? `（约 ${p.tokens} tok）` : ""}`
                : `查阅项目资料：${p.query_or_path}`}
            </span>
          </div>
        );
      }
      if (p.type === "knowledge_expanded") {
        if (hasKbNotice) return null;
        const showTech = expertFlags.tokenBill || expertFlags.injectionDetails;
        return (
          <div className="notice">
            <Icon name="book" size={13} />
            <span>
              {showTech
                ? `L2 按需展开：${p.title || p.path}${expertFlags.tokenBill && p.tokens ? `（约 ${p.tokens} tok）` : ""}`
                : `展开项目资料：${p.title || p.path}`}
            </span>
          </div>
        );
      }
      if (p.type === "grafana_log_queried") {
        return (
          <div className="notice">
            <Icon name="search" size={13} />
            <span>
              {expertFlags.injectionDetails ? "L2 " : ""}日志检索（{p.datasource || "Loki"}）：{p.query} · 近 {p.window_minutes} 分钟，返回 {p.returned_lines} 条
              {p.truncated ? "（已限额截断）" : ""}
            </span>
          </div>
        );
      }
      if (p.type === "context_threshold") {
        const ctxTokens = typeof p.context_tokens === "number" ? p.context_tokens : 0;
        const winTokens = typeof p.window_tokens === "number" ? p.window_tokens : null;
        let displayText = p.text;
        if (ctxTokens > 0) {
          const effectiveWin = resolveContextWindow(usage?.model ?? null, winTokens);
          const effectivePct = Math.min(100, Math.max(0, Math.floor((ctxTokens * 100) / effectiveWin)));
          if (effectivePct < DEFAULT_L3_COMPACT_THRESHOLD_PCT) {
            return null;
          }
          if (winTokens !== effectiveWin) {
            displayText = `当前上下文占用已达 ${effectivePct}%（${ctxTokens}/${effectiveWin} tokens），建议点击「结构化压缩」开启新上下文并重注 L0/L1 核心规范`;
          }
        }
        return (
          <div className="banner warn small">
            <Icon name="alert" size={14} />
            <span className="banner-t">{displayText}</span>
            {isLastTurn && (
              <button className="btn small primary" disabled={running || compacting} onClick={onCompact}>
                {compacting ? "压缩中…" : expertFlags.injectionDetails ? "结构化压缩（重注 L0/L1）" : "压缩对话上下文"}
              </button>
            )}
          </div>
        );
      }
      if (p.type === "commit_split_hint") {
        return (
          <div className="banner warn small" role="status">
            <Icon name="branch" size={14} />
            <span className="banner-t">{p.text}</span>
            {onOpenSplitCommit && (
              <button className="btn small primary" onClick={onOpenSplitCommit}>
                按模块拆分提交…
              </button>
            )}
          </div>
        );
      }
      if (p.type === "quota_exhausted") {
        const suggested: { id: string; name: string }[] = Array.isArray(p.suggestedAgents) ? p.suggestedAgents : [];
        return (
          <div className="banner warn quota-exhausted-card" role="alert" style={{ flexDirection: "column", alignItems: "stretch", gap: 8 }}>
            <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
              <Icon name="alert" size={15} />
              <strong>{p.headline || `${p.agentName || p.agent || "当前 Agent"} 额度已耗尽`}</strong>
              {p.resetHint && <span className="pill">{p.resetHint}</span>}
            </div>
            <div className="small">
              {p.detail || "当前 Agent 触发用量或频率上限，建议切换其他 Agent 在同一工作区继续，已修改的代码与对话历史保持不变。"}
            </div>
            <div style={{ display: "flex", flexWrap: "wrap", gap: 6, alignItems: "center" }}>
              {suggested.map((ag) => (
                <button
                  key={ag.id}
                  type="button"
                  className="btn small primary"
                  disabled={running || !onSwitchAgent}
                  onClick={() => onSwitchAgent?.(ag.id)}
                >
                  切换为 {ag.name} 继续
                </button>
              ))}
              <button
                type="button"
                className={"btn small" + (suggested.length === 0 ? " primary" : "")}
                onClick={() => actions.go({ kind: "settings", pane: "engine" })}
              >
                {suggested.length === 0 ? "去启用其他 Agent" : "管理 Agent"}
              </button>
              <button
                type="button"
                className="btn small"
                onClick={() => actions.go({ kind: "overview" })}
              >
                查看额度
              </button>
            </div>
            {p.rawError && (
              <details className="small muted">
                <summary style={{ cursor: "pointer" }}>查看原始报错</summary>
                <pre className="out" style={{ marginTop: 4 }}>{p.rawError}</pre>
              </details>
            )}
          </div>
        );
      }
      if (p.type === "guardrail_paused") {
        return (
          <div className="banner warn small">
            <Icon name="alert" size={14} />
            <span className="banner-t">{p.text}</span>
          </div>
        );
      }
      if (p.type === "guardrail_timeout") {
        return (
          <div className="banner warn small">
            <Icon name="clock" size={14} />
            <span className="banner-t">{p.text}</span>
          </div>
        );
      }
      if (p.type === "workspace_fallback") {
        return (
          <div className="banner warn small ws-fallback-notice" data-testid="turn-workspace-fallback-notice" role="status">
            <Icon name="shield" size={14} />
            <div className="ws-fallback-body">
              <div className="ws-fallback-head">
                <strong>已自动降级为「直接改原项目目录」</strong>
                {p.branch && <code className="ws-branch-tag">{p.branch}</code>}
                {p.protected_branch && <span className="pill warn">受保护分支</span>}
              </div>
              {p.reason && <div className="ws-fallback-reason">{p.reason}</div>}
              {p.branch_protection_notice && <div className="ws-fallback-guard">{p.branch_protection_notice}</div>}
              {p.raw_error && <RawReason lines={[String(p.raw_error)]} />}
            </div>
          </div>
        );
      }
      if (p.type === "guardrail_notice") {
        return (
          <div className="notice">
            <Icon name="shield" size={13} />
            <span>{p.text}</span>
          </div>
        );
      }
      if (p.type === "feishu_cancelled") {
        return (
          <div className="notice">
            <Icon name="stop" size={13} />
            <span>{p.text ?? p.message ?? "已在飞书卡片中停止/取消任务"}</span>
          </div>
        );
      }
      if (p.type === "compaction") {
        return (
          <div className="notice">
            <Icon name="spark" size={13} />
            <span>{p.text}</span>
          </div>
        );
      }
      if (p.type === "drift_report") {
        const vm = VERDICT_META[p.overallStatus] ?? VERDICT_META.inconclusive;
        const trig = p.trigger === "pre_commit" ? "提交前" : p.trigger === "pre_merge" ? "合并前" : "手动审计";
        return (
          <div className={`drift-timeline-card ${vm.cls}`}>
            <Icon name="shield" size={14} />
            <span className={`pill ${vm.cls}`}>偏离检测：{vm.label}</span>
            <span className="pill">{trig}</span>
            {p.requirementId && <code>{p.requirementId}</code>}
            <span className="drift-tl-text">
              {p.summary || (p.detDrifts > 0 ? `确定性检查发现 ${p.detDrifts} 项偏离` : `验收标准：符合 ${p.aiCompliant ?? 0} / 偏离 ${p.aiDrifted ?? 0} / 无法判断 ${p.aiInconclusive ?? 0}`)}
            </span>
            <div className="spacer" />
            <button
              type="button"
              className="link small"
              onClick={() =>
                window.dispatchEvent(
                  new CustomEvent("dp-drift-open-report", { detail: { taskId, reportId: p.reportId } }),
                )
              }
            >
              查看报告
            </button>
            {projectId && p.kbDocPath && (
              <button
                type="button"
                className="link small"
                onClick={() => actions.go({ kind: "docs", projectId, path: p.kbDocPath })}
              >
                演进记录
              </button>
            )}
          </div>
        );
      }
      return <div className="notice">{p.text ?? p.type}</div>;
    default:
      return null;
  }
}

const DECISION_LABEL: Record<string, string> = { accept: "已允许一次", acceptForSession: "已允许（本会话）", decline: "已拒绝", cancel: "已取消" };

function ApprovalCard({
  taskId,
  payload,
  active,
  decision,
  approvedBy,
  docked = false,
  otherApprovalIds = [],
  onAllowAllSession,
}: {
  taskId?: string;
  payload: any;
  active: boolean;
  decision?: string;
  approvedBy?: string;
  docked?: boolean;
  otherApprovalIds?: string[];
  onAllowAllSession?: () => Promise<boolean | { ok: boolean; error?: string }>;
}) {
  const [busy, setBusy] = useState(false);
  const [errMsg, setErrMsg] = useState<string | null>(null);
  const params = payload.params ?? {};
  const isPermissions = payload.method === "item/permissions/requestApproval";
  const isAcp = payload.method === "session/request_permission";
  const isClaude = payload.method === "claude/can_use_tool";
  const isCmd = payload.method?.includes("commandExecution") || isAcp || isClaude || Boolean(params.command);
  const isDangerous = Boolean(payload.dangerous);
  const isBotManaged = Boolean(payload.botManaged);
  const canBotApprove = isBotManaged && payload.canBotApprove === true;
  const dangerReason: string | null = typeof payload.dangerReason === "string" && payload.dangerReason.trim() ? payload.dangerReason : null;
  useEffect(() => {
    setErrMsg(null);
  }, [payload.approvalId]);
  const respond = async (d: string) => {
    setBusy(true);
    setErrMsg(null);
    try {
      await api.respondApproval(payload.approvalId, d);
    } catch (e) {
      setErrMsg(errText(e));
      toastError(e);
    } finally {
      setBusy(false);
    }
  };
  const allowAllInSession = async () => {
    setBusy(true);
    setErrMsg(null);
    try {
      if (onAllowAllSession) {
        const res = await onAllowAllSession();
        const ok = typeof res === "boolean" ? res : res.ok;
        if (!ok) {
          setErrMsg((typeof res === "object" && res.error) || "切换本会话全部允许失败");
          return;
        }
      } else if (taskId && typeof api.taskSecurityPolicySet === "function") {
        const saved = await api.taskSecurityPolicySet(taskId, "full_access");
        actions.setTaskSecurityPolicy?.(taskId, saved);
      }
      await api.respondApproval(payload.approvalId, "acceptForSession");
      // 同一任务存在多条并发待审批时一并放行，避免切完「全部允许」后又立刻弹出其余旧卡片
      for (const extraId of otherApprovalIds) {
        if (!extraId || extraId === payload.approvalId) continue;
        await api.respondApproval(extraId, "acceptForSession").catch(() => {});
      }
      toast("本会话已切换为「全部允许」", "后续操作将自动放行，可随时在底部切换安全策略", "info");
    } catch (e) {
      setErrMsg(errText(e));
      toastError(e, "切换本会话全部允许失败");
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className={"approval" + (active ? " active" : "") + (docked ? " docked" : "")} data-approval-id={payload.approvalId}>
      <div className="approval-h">
        {!active && <Icon name="shield" />}
        <span>{isAcp ? (active ? "等待审批：ACP 权限请求" : "ACP 权限请求") : isClaude ? (active ? "等待审批：工具调用" : "工具调用请求") : isCmd ? (active ? "等待审批命令" : "请求执行命令") : payload.method?.includes("fileChange") ? (active ? "等待审批：修改文件" : "请求修改文件") : active ? "等待审批：额外权限" : "请求额外权限"}</span>
        {active && (
          isDangerous
            ? <span className="tag danger">危险操作 · 仅桌面确认</span>
            : canBotApprove
              ? <span className="tag">可由 Bot 代审</span>
              : <span className="tag warn">需人工确认</span>
        )}
      </div>
      {isCmd && <pre className="out">{params.command}</pre>}
      {isPermissions && <pre className="out">{JSON.stringify(params.permissions ?? {}, null, 2)}</pre>}
      {dangerReason && <div className="muted small">风险提示：{dangerReason}</div>}
      {params.reason && <div className="muted small">原因：{params.reason}</div>}
      {params.grantRoot && <div className="muted small">申请写入目录：{params.grantRoot}</div>}
      {active ? (
        <>
          <div className="approval-a">
            <button type="button" className="btn primary small" disabled={busy} onClick={() => void respond("accept")}>{isPermissions ? "本回合允许" : "允许一次"}</button>
            <button type="button" className="btn small" disabled={busy} onClick={() => void respond("acceptForSession")}>本会话允许</button>
            <button
              type="button"
              className="btn small"
              disabled={busy}
              title="允许本次并将当前对话安全策略切换为「全部允许」（后续操作不再逐次询问）"
              onClick={() => void allowAllInSession()}
            >
              本会话全部允许
            </button>
            <button type="button" className="btn small ghost danger" disabled={busy} onClick={() => void respond("decline")}>拒绝</button>
          </div>
          {errMsg && <div className="approval-err" role="alert">{errMsg}</div>}
        </>
      ) : (
        <div className="muted small">
          {isPermissions && decision === "accept" ? "本回合已允许" : decision ? DECISION_LABEL[decision] ?? decision : "已失效"}
          {approvedBy === "bot" ? "（Bot 代审）" : ""}
        </div>
      )}
    </div>
  );
}

/** 吸底待审批区：最新待审批永远置底/吸底可见，避免埋在对话中间；多条并发审批可翻页切换。 */
function ApprovalDock({
  taskId,
  items,
  onAllowAllSession,
}: {
  taskId: string;
  items: PendingApprovalItem[];
  onAllowAllSession?: () => Promise<boolean | { ok: boolean; error?: string }>;
}) {
  const latestId = items.at(-1)?.approvalId ?? null;
  const [selectedId, setSelectedId] = useState<string | null>(latestId);
  const prevLatestRef = useRef<string | null>(latestId);

  useEffect(() => {
    if (latestId !== prevLatestRef.current) {
      prevLatestRef.current = latestId;
      setSelectedId(latestId);
    } else if (selectedId && !items.some((x) => x.approvalId === selectedId)) {
      setSelectedId(latestId);
    }
  }, [items, latestId, selectedId]);

  if (items.length === 0) return null;
  const idx = Math.max(
    0,
    selectedId ? items.findIndex((x) => x.approvalId === selectedId) : items.length - 1,
  );
  const current = items[idx] ?? items[items.length - 1];
  const isLatest = idx === items.length - 1;
  const otherApprovalIds = items.map((x) => x.approvalId).filter((id) => id !== current.approvalId);

  return (
    <section className="approval-dock" data-testid="approval-dock" aria-label="待审批操作">
      {items.length > 1 && (
        <div className="approval-dock-bar">
          <span className="approval-dock-count">
            {isLatest ? "最新待审批" : "较早待审批"} · {idx + 1} / {items.length}
          </span>
          <div className="approval-dock-nav">
            <button
              type="button"
              className="btn small ghost"
              disabled={idx <= 0}
              onClick={() => setSelectedId(items[idx - 1].approvalId)}
            >
              上一条
            </button>
            <button
              type="button"
              className="btn small ghost"
              disabled={idx >= items.length - 1}
              onClick={() => setSelectedId(items[idx + 1].approvalId)}
            >
              下一条
            </button>
          </div>
        </div>
      )}
      <ApprovalCard
        key={current.approvalId}
        taskId={taskId}
        payload={current.payload}
        active
        docked
        otherApprovalIds={otherApprovalIds}
        onAllowAllSession={onAllowAllSession}
      />
    </section>
  );
}

function Composer({
  taskId,
  sessionEngine,
  fork,
  running,
  preparing = false,
  stopping = false,
  onStop,
  inAnalysisPhase,
  switchReq,
  quotes = [],
  focusSeq = 0,
  onRemoveQuote,
  onClearQuotes,
  onJumpQuote,
  onSideChat,
  dockedChecklist,
  pendingApprovals = [],
  securityPolicy = null,
  taskSource = null,
  waitingApproval = false,
  projectId = null,
  relayLeg = null,
  canRelay = false,
  onRelay,
  docked,
}: {
  taskId: string;
  /** 停靠在输入框上方的卡片 */
  docked?: React.ReactNode;
  projectId?: string | null;
  /** 接力进行中时停在第几棒 */
  relayLeg?: number | null;
  canRelay?: boolean;
  onRelay?: (v: RelayView) => void;
  sessionEngine: string;
  fork?: TaskFork | null;
  running: boolean;
  preparing?: boolean;
  stopping?: boolean;
  onStop?: () => void | Promise<void>;
  inAnalysisPhase: boolean;
  switchReq?: { agentId: string; prompt?: string; seq: number } | null;
  quotes?: QuoteReply[];
  focusSeq?: number;
  onRemoveQuote?: (id: string) => void;
  onClearQuotes?: () => void;
  onJumpQuote?: (q: QuoteReply) => void;
  onSideChat?: (seed: Omit<SideSeed, "seq">) => void;
  dockedChecklist?: DockedChecklistState | null;
  pendingApprovals?: PendingApprovalItem[];
  securityPolicy?: TaskSecurityPolicy | null;
  taskSource?: TaskDetail["source"] | null;
  waitingApproval?: boolean;
}) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const agents = useStore((s) => s.agents);
  const globalMode = useStore((s) => s.settings?.mode);
  const live = useStore((s) => liveOf(s, taskId));
  const detailUsage = useStore((s) => s.details?.[taskId]?.usage);
  const [agentId, setAgentId] = useState<string>(sessionEngine);
  const [localPolicy, setLocalPolicy] = useState<TaskSecurityPolicy | null>(securityPolicy);
  const [savingPolicy, setSavingPolicy] = useState(false);
  const [composerGuard, setComposerGuard] = useState<import("../api").AgentReadinessReport | null>(null);
  // 分叉会话沿用来源会话的模型，改动只记在本任务；换 Agent 后用该 Agent 自己的选择
  const inherited = fork?.model && fork.source_engine === agentId ? { model: fork.model, effort: fork.effort, custom: true } : undefined;
  const { choice: modelChoice, setChoice: onChangeModel, prepare: prepareModel } = useAgentModel(agentId, inherited && `dp.forkChoice.${taskId}`, inherited);
  const att = useAttachments();
  const dock = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const mention = useMention(inputRef, text, setText);
  const [relaying, setRelaying] = useState(false);
  const pane = usePane();
  // 三格以上同屏时，没聚焦且没写东西的格子把输入框收成一行；聚焦后展开并接管光标
  const folded = pane.count >= 3 && !pane.focused && !pane.maximized && !text && !quotes.length && !att.list.length && !composerGuard;
  const wake = useRef(false);
  useEffect(() => {
    if (!folded && wake.current) { wake.current = false; inputRef.current?.focus({ preventScroll: true }); }
  }, [folded]);

  useEffect(() => {
    setLocalPolicy(securityPolicy);
  }, [taskId, securityPolicy]);

  const effectivePolicy = resolveEffectiveTaskPolicy(
    { security_policy: localPolicy, source: taskSource ?? undefined },
    inAnalysisPhase,
    globalMode,
  );

  const onChangePolicy = async (next: TaskSecurityPolicy, silent = false): Promise<{ ok: boolean; error?: string }> => {
    const prev = localPolicy;
    setLocalPolicy(next);
    actions.setTaskSecurityPolicy?.(taskId, next);
    if (typeof api.taskSecurityPolicySet !== "function") return { ok: true };
    setSavingPolicy(true);
    try {
      const saved = await api.taskSecurityPolicySet(taskId, next);
      setLocalPolicy(saved);
      actions.setTaskSecurityPolicy?.(taskId, saved);
      if (running && !silent) {
        toast(`已切换安全策略：${securityPolicyLabel(next)}`, "将在下个回合生效", "info");
      }
      return { ok: true };
    } catch (e) {
      setLocalPolicy(prev);
      actions.setTaskSecurityPolicy?.(taskId, prev);
      toastError(e, "切换安全策略失败");
      return { ok: false, error: errText(e) };
    } finally {
      setSavingPolicy(false);
    }
  };

  useEffect(() => {
    setAgentId(sessionEngine);
  }, [taskId, sessionEngine]);

  useEffect(() => {
    if (!switchReq) return;
    setAgentId(switchReq.agentId);
    if (switchReq.prompt && !text.trim()) {
      setText(switchReq.prompt);
    }
    inputRef.current?.focus();
  }, [switchReq?.seq]);

  useEffect(() => {
    if (focusSeq > 0) inputRef.current?.focus();
  }, [focusSeq]);

  // 输入框悬浮在对话之上：把实时高度写给滚动区做底部留白
  useLayoutEffect(() => {
    const el = dock.current!;
    const body = el.parentElement!;
    const ro = new ResizeObserver(() => {
      const sc = body.querySelector<HTMLElement>(".cscroll");
      const atEnd = sc && sc.scrollHeight - sc.scrollTop - sc.clientHeight < 80;
      body.style.setProperty("--dock-h", `${el.offsetHeight}px`);
      if (sc && atEnd) sc.scrollTop = sc.scrollHeight;
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const onSelectAgent = (nextId: string) => {
    setAgentId(nextId);
    setComposerGuard(null);
  };

  const switched = agentId !== sessionEngine;
  const send = async (intent?: string) => {
    const t = text.trim();
    if (!t || busy) return;
    const side = onSideChat ? parseSideCommand(t) : null;
    if (side !== null) {
      // 转去边聊：不派发、不插入正在运行的回合
      const q = quotes[0];
      onSideChat!({
        question: side || undefined,
        context: q && { turn_id: q.turnId, item_id: q.itemId, turn_ordinal: q.turnOrdinal, source_label: formatQuoteSource(q.sourceRole, q.agentName, q.turnOrdinal), quote: quotes.map((x) => x.quote).join("\n\n") },
      });
      setText("");
      onClearQuotes?.();
      return;
    }
    if (!running && canRelay && relayLeg === null && parseRelay(t, mention.targets)) { setRelaying(true); return; }
    const st = getState();
    const shouldCheckReadiness =
      !running &&
      (!agentId ||
        typeof api.agentsReadinessCheck === "function" ||
        (st.discoveredAgents?.length ?? 0) > 0 ||
        Boolean(st.agentProbes?.[agentId]));
    if (shouldCheckReadiness && !agentId.startsWith("bot:")) {
      const rep = await checkLocalAgentReadiness(agentId || null);
      if (!rep.selected_ready) {
        setComposerGuard(rep);
        return;
      }
      setComposerGuard(null);
    }
    const willReadOnly = !running && effectivePolicy === "read_only";
    if (!willReadOnly && !(await confirmSharedDirectory(taskId))) return;
    const payloadText = formatQuotedDispatch(quotes, t);
    setBusy(true);
    try {
      // 运行中的消息直接插入当前回合，不涉及换模型
      const mc = running ? modelChoice : await prepareModel();
      await api.dispatch(
        taskId,
        payloadText,
        intent,
        att.list.map((a) => a.path),
        {
          agent: switched ? agentId : null,
          model: mc.model,
          effort: mc.effort,
          read_only: willReadOnly,
          security_policy: !running && !sessionEngine.startsWith("bot:") ? (willReadOnly ? "read_only" : localPolicy) : null,
        },
      );
      setText("");
      att.clear();
      onClearQuotes?.();
    } catch (e) {
      toastError(e, "发送失败");
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="cmp-dock" ref={dock}>
      {mention.list}
      {relaying && (
        <RelayStartDialog taskId={taskId} projectId={projectId} engine={agentId} choice={modelChoice} text={text.trim()} attachments={att.list.map((a) => a.path)}
          onClose={() => setRelaying(false)} onStarted={(v) => { setText(""); att.clear(); onRelay?.(v); }} />
      )}
      {pendingApprovals.length > 0 && (
        <ApprovalDock
          taskId={taskId}
          items={pendingApprovals}
          onAllowAllSession={() => onChangePolicy("full_access", true)}
        />
      )}
      {composerGuard && (
        <AgentReadyGuardBanner
          report={composerGuard}
          compact
          onSelectAgent={(id) => onSelectAgent(id)}
          onDismiss={() => setComposerGuard(null)}
        />
      )}
      {!folded && docked}
      {dockedChecklist && !folded && (
        <TaskChecklist
          data={dockedChecklist.data}
          variant="dock"
          isLive={dockedChecklist.isLive}
          scopeKey={dockedChecklist.scopeKey}
          waiting={waitingApproval}
        />
      )}
      {folded && (
        <button type="button" className="cmp cmp-fold" onPointerDownCapture={() => { wake.current = true; }} onFocus={() => { wake.current = true; }}>
          <span>点击展开追问 {agentDisplayName(sessionEngine, agents)}…</span><AgentMark engine={sessionEngine} name={agentDisplayName(sessionEngine, agents)} />
        </button>
      )}
      <div className={"cmp glass" + (att.over ? " over" : "")} hidden={folded}>
        <ComposerQuoteStrip quotes={quotes} onRemove={(id) => onRemoveQuote?.(id)} onJump={onJumpQuote} />
        <AttachStrip list={att.list} onRemove={att.remove} />
        <textarea
          ref={inputRef}
          onPaste={att.onPaste}
          value={text}
          placeholder={!running && relayLeg !== null ? `补充第 ${relayLeg} 棒：发送后它会重新给出交接内容` : running ? "继续说，会直接插入当前回合；/btw 开头则在边聊提问" : switched ? `将切换为 ${agentDisplayName(agentId, agents)} 在同一工作区继续，Enter 发送` : pane.count > 1 ? `继续追问 ${agentDisplayName(agentId, agents)}…` : "继续追问或补充需求（Enter 发送）"}
          {...mention.bind}
          onChange={(e) => { setText(e.target.value); mention.changed(e.target); }}
          onKeyDown={(e) => {
            if (mention.onKeyDown(e)) return;
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              send();
            }
          }}
          rows={Math.min(8, Math.max(2, text.split("\n").length))}
        />
        <div className="cmp-bar">
          <div className="bar-start">
            <button className="btn icon ghost attach" title="添加图片或文件" aria-label="添加图片或文件" onClick={att.choose}><Icon name="plus" size={18} /></button>
            {(running || preparing) && (() => {
              const sessionAgentCfg = agents.find((a) => a.id === sessionEngine);
              const lastModel = detailUsage?.findLast((u) => !!u.model)?.model ?? null;
              const lastEffort = detailUsage?.findLast((u) => !!u.effort)?.effort ?? null;
              const liveModel =
                live.progress?.model ||
                lastModel ||
                (agentId === sessionEngine ? modelChoice.model : null) ||
                (fork?.source_engine === sessionEngine ? fork.model : null) ||
                sessionAgentCfg?.default_model ||
                null;
              const liveEffort =
                live.progress?.effort ||
                lastEffort ||
                (agentId === sessionEngine ? modelChoice.effort : null) ||
                (fork?.source_engine === sessionEngine ? fork.effort : null) ||
                sessionAgentCfg?.default_effort ||
                inferEffortFromModel(liveModel) ||
                null;
              const liveEffortText = effortLabel(liveEffort);
              return (
                <span className="as-text" data-testid="composer-live-status">
                  <AgentMark engine={sessionEngine} name={agentDisplayName(sessionEngine, agents)} />
                  <span>{agentDisplayName(sessionEngine, agents)}</span>
                  {(liveModel || liveEffortText) && (
                    <small
                      data-testid="composer-live-model"
                      title={`模型：${liveModel ?? "默认"} · 推理强度：${liveEffortText || "未上报"}`}
                    >
                      {liveModel ? `· ${liveModel}` : ""}
                      {liveEffortText ? ` · 强度 ${liveEffortText}` : ""}
                    </small>
                  )}
                </span>
              );
            })()}
            {!running && !preparing && relayLeg === null && <AgentPicker value={agentId} onChange={onSelectAgent} />}
            {!running && !preparing && relayLeg === null && <ModelPicker agentId={agentId} value={modelChoice} onChange={onChangeModel} />}
            {!sessionEngine.startsWith("bot:") && relayLeg === null && (
              <SecurityPolicyPicker
                value={effectivePolicy}
                globalMode={globalMode}
                disabled={savingPolicy}
                onChange={(v) => void onChangePolicy(v)}
              />
            )}
{!running && !preparing && canRelay && relayLeg === null && (
              <button type="button" className="btn small ghost race-add nt-relay-btn" title="接力：多个 Agent 依次规划、执行、检查；也可直接输入 @Gemini规划→@Claude执行→@Grok检查" aria-label="接力" onClick={() => setRelaying(true)}>
                <Icon name="swap" size={13} /><span>接力</span>
              </button>
            )}
            {switched && !running && <span className="hint">将在同一工作区切换 Agent 继续</span>}
          </div>
          <div className="bar-end">
            {text.length >= 200 && <span className="cnt">{text.length.toLocaleString()} 字</span>}
            {/* 停止与发送共用一个圆钮位，输入追问时才换成发送；菜单里始终可以终止 */}
            {(running || preparing) && (!text.trim() || preparing || stopping) && (
              <button
                type="button"
                className="btn send stop"
                data-testid="task-stop-btn-composer"
                disabled={stopping}
                title="终止当前会话并回收子进程（保留改动与日志）"
                aria-label="终止"
                onClick={() => (onStop ? onStop() : api.interrupt(taskId).catch(toastError))}
              >
                <Icon name="stop" size={12} />
              </button>
            )}
            {(!(running || preparing) || (!!text.trim() && !preparing && !stopping)) && <button className="btn primary send" title={running ? "纠偏" : "发送"} aria-label={running ? "纠偏" : "发送"} disabled={!text.trim() || busy || preparing} onClick={() => send()}>
              <Icon name="arrowUp" />
            </button>}
          </div>
        </div>
      </div>
    </div>
  );
}

/** 分屏中另一格正直接改同一个项目目录时，发送前先确认，避免两个 Agent 互相覆盖。 */
async function confirmSharedDirectory(taskId: string): Promise<boolean> {
  const { split, details } = getState();
  const cwdOf = (id: string) => {
    const s = details?.[id]?.sessions.at(-1);
    return s?.workspace_mode === "in_place" ? s : null;
  };
  const mine = cwdOf(taskId);
  if (!mine?.cwd) return true;
  const other = slotsOf(split).find((s) => {
    if (s.content.kind !== "task" || s.content.id === taskId) return false;
    const o = cwdOf(s.content.id);
    return o?.cwd === mine.cwd && o.status === "running";
  });
  if (!other || other.content.kind !== "task") return true;
  return confirmDialog(
    "两个任务会同时改同一个目录",
    `「${details[other.content.id].task.title}」正在直接修改这个项目目录，同时写入可能互相覆盖。建议等它完成，或改用独立工作区。`,
    { okText: "仍然发送", danger: true },
  );
}

function ChangesPanel({
  detail,
  glance,
  tick,
  onSideChat,
  onClose,
  onWorkspaceChanged,
}: {
  detail: TaskDetail;
  glance?: TaskGlance | null;
  tick: number;
  onSideChat?: (file: string, diff: string) => void;
  onClose: () => void;
  onWorkspaceChanged?: () => void;
}) {
  const [files, setFiles] = useState<FileStat[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [sel, setSel] = useState<string | null>(null);
  const [diff, setDiff] = useState<string>("");
  const [commitOpen, setCommitOpen] = useState(false);
  const [pushOpen, setPushOpen] = useState(false);
  const [more, setMore] = useState(false);
  const moreBtn = useRef<HTMLButtonElement>(null);
  const [preCommitOpen, setPreCommitOpen] = useState(false);
  const task = detail.task;
  const session = detail.sessions[detail.sessions.length - 1];
  const target = `task:${task.id}`;

  const load = () =>
    api
      .diffStat(task.id)
      .then((f) => {
        setFiles(f);
        setSel((cur) => (cur && f.some((x) => x.path === cur) ? cur : f[0]?.path ?? null));
        setError(null);
      })
      .catch((e) => setError(errText(e)));
  useEffect(() => {
    load();
  }, [tick, task.id]);
  useEffect(() => {
    if (sel) api.diffFile(task.id, sel).then(setDiff).catch((e) => setDiff(errText(e)));
  }, [sel, tick]);

  const openCommitGate = () => {
    setPreCommitOpen(true);
  };

  const mergeTarget = resolveDisplayMergeTarget(glance, glance?.project_branch, session.branch);
  const merge = useMergeGate(detail, onWorkspaceChanged, mergeTarget);

  const canGitCommit = session.workspace_mode === "worktree" || session.workspace_mode === "in_place";
  const total = files?.reduce((a, f) => [a[0] + f.additions, a[1] + f.deletions], [0, 0]) ?? [0, 0];
  return (
    <div className="sidepanel">
      <div className="sp-h">
        <b>代码改动</b>
        {files && <span className="muted small">{files.length} 个文件 <span className="add">+{total[0]}</span> <span className="del">-{total[1]}</span></span>}
        <div className="spacer" />
        <button className="btn icon ghost" title="刷新" aria-label="刷新" onClick={load}><Icon name="refresh" /></button>
        <button className="btn icon ghost" title="关闭" aria-label="关闭改动面板" onClick={onClose}><Icon name="x" /></button>
      </div>
      {error && <div className="muted pad">{error}</div>}
      <div className="sp-files">
        {files?.map((f) => (
          <button key={f.path} className={"sp-file" + (sel === f.path ? " sel" : "")} onClick={() => setSel(f.path)}>
            <span className={"st st-" + (f.status === "?" ? "A" : f.status)}>{f.status === "?" ? "A" : f.status}</span>
            <span className="sp-path">{f.path}</span>
            <span className="add">+{f.additions}</span>
            <span className="del">-{f.deletions}</span>
          </button>
        ))}
        {files && files.length === 0 && <div className="muted pad">暂无改动</div>}
      </div>
      {sel && (
        <div className="sp-diff" aria-label={sel}><DiffView diff={diff} /></div>
      )}
      {(canGitCommit || (sel && onSideChat)) && (
        <div className="sp-foot">
          {sel && onSideChat && <button className="btn small" title="带上这个文件的改动，在边聊提问" onClick={() => onSideChat(sel, diff)}><Icon name="chat" size={13} />就此文件边聊</button>}
          <span className="spacer" />
          {canGitCommit && <>
            <button className="btn small" onClick={() => setCommitOpen(true)}>提交…</button>
            <button className="btn small" onClick={() => setPushOpen(true)} title="独立推送到远端（推送前确认远端与分支，禁止 force push）">推送…</button>
            <button ref={moreBtn} className="btn icon small" title="更多交付操作" aria-label="更多交付操作" aria-haspopup="menu" aria-expanded={more} onClick={() => setMore(true)}><Icon name="chevronDown" size={13} /></button>
          </>}
        </div>
      )}
      {more && (
        <Menu anchor={{ el: moreBtn.current!, align: "right" }} onClose={() => setMore(false)}>
          <MenuItem icon="shield" disabled={!files?.length} onClick={() => { setMore(false); openCommitGate(); }}>偏离检后提交…</MenuItem>
          {session.workspace_mode === "worktree" && (
            <MenuItem icon="merge" onClick={() => { setMore(false); void merge.open(mergeTarget); }}>
              {mergeTarget ? `合并到 ${mergeTarget}…` : "合并到目标分支…"}
            </MenuItem>
          )}
        </Menu>
      )}
      {commitOpen && (
        <CommitDialog
          target={target}
          taskTitle={task.title}
          onClose={() => setCommitOpen(false)}
          onCommitted={() => {
            load();
            onWorkspaceChanged?.();
          }}
          onPushed={() => {
            load();
            onWorkspaceChanged?.();
          }}
        />
      )}
      {pushOpen && (
        <PushConfirmDialog
          target={target}
          onClose={() => setPushOpen(false)}
          onPushed={() => load()}
        />
      )}
      {preCommitOpen && (
        <DriftPreActionDialog
          mode="pre_commit"
          taskId={task.id}
          projectId={task.project_id}
          branch={session.branch}
          onProceed={async (msg) => {
            const r = await api.gitOp(`task:${task.id}`, { op: "commit", message: msg ?? "" });
            toast("已提交", r.message, "success");
            load();
            onWorkspaceChanged?.();
          }}
          onClose={() => setPreCommitOpen(false)}
        />
      )}
      {merge.dialog}
    </div>
  );
}
