import { useSyncExternalStore } from "react";
import { api, type AgentConfig, type AgentDiscovery, type AgentProbe, type AgentUpgradeResult, type AgentVersionInfo, type DiffLineTotals, type EngineEvent, type HubSpaceState, type ProjectView, type RaceMembership, type RollbackNotice, type Space, type Task, type EngineSettings, type TaskBrief, type TaskDetail, type TaskGitMark, type TaskJob, type UpdateCheckResult, type UpdateConfig, type UpdateProgress, errText, type FeishuMentionSource } from "./api";
import type { LiveNotificationRecord } from "./notifications";
import { cleanDeviceName, resolveLocalDeviceName } from "./deviceName";
import { recordClientDiagnosticEvent } from "./diagnostics";
import { markTaskViewed } from "./newTaskLayout";
import { LOCAL_SNAPSHOTS_ENABLED } from "./localSnapshots";
import { syncCompletedTurnToCapsule, syncRelayResultToCapsule } from "./capsuleAutoSync";
import {
  clampRatio, closeSlot, dropTasks, focusedSlot, focusSlot, isCanvasView, MAX_PANES, newSlotId, openInFocused, parseSplit, replaceSlot,
  moveEdge, orderedSlots, serializeSplit, splitKey, splitWith, taskIdsOf, viewOfSlot, visibleTaskIds,
  type SlotContent, type SplitDirection, type SplitSlot, type SplitWorkspace,
} from "./splitLayout";

export type View =
  | {
      kind: "new";
      projectId?: string;
      scratch?: boolean;
      prompt?: string;
      readOnly?: boolean;
      baseRef?: string;
      fromCapsule?: { source?: import("./api").TaskSource; id?: string; spaceId?: string; no: number; title: string; note?: string };
      fromFeishu?: { author?: string | null; itemId: string; externalId?: string | null; tableId?: string | null; sourceKind?: string | null; title: string; sourceUrl: string; bindingTitle: string; tableName?: string | null; itemType: string };
    }
  | { kind: "task"; id: string }
  | { kind: "rooms" }
  | { kind: "overview" }
  | { kind: "git"; projectId?: string }
  | { kind: "docs"; projectId?: string; path?: string }
  | { kind: "capsules"; hubId?: string; localId?: string; at?: number }
  | { kind: "feishu"; projectId?: string; /** 打开时定位到待处理的 @我；itemId 指定单条 */ mentions?: boolean; itemId?: string; at?: number }
  | { kind: "team"; connect?: boolean; storeItem?: string; /** 直接打开动态页签 */ tab?: "activity"; at?: number }
  | {
      kind: "settings";
      pane?: string;
      agentId?: string;
      projectId?: string;
      spaceId?: string;
      agentTab?: "rules" | "skills" | "mcp" | "conflicts";
      at?: number;
    };

export interface LiveProgress {
  stage: string;
  label: string;
  model?: string | null;
  effort?: string | null;
  startedAt: number;
  lastActivityAt: number;
  /** 进入终止中态时冻结计时的时间戳（毫秒），计时器据此立刻停止读秒 */
  frozenAt?: number | null;
  steps: { stage: string; label: string; at: number }[];
}

export interface Live {
  /** item_id → 流式文本 */
  deltas: Record<string, { kind: string; text: string; turnId: string }>;
  /** 进行中条目 */
  running: Record<string, any>;
  plan: any | null;
  progress: LiveProgress | null;
  diffTick: number;
}

export type UpdateDialogPhase = "checking" | "available" | "latest" | "error";

export interface Toast {
  id: number;
  title: string;
  body?: string;
  level: string;
  taskId?: string;
  engine?: string | null;
  additions?: number | null;
  deletions?: number | null;
}

export interface State {
  tasks: Task[];
  tasksLoaded: boolean;
  briefs: Record<string, TaskBrief>;
  gitMarks: Record<string, TaskGitMark>;
  /** 任务 ID → 所属赛马 */
  races: Record<string, RaceMembership>;
  /** 赛马有变化时递增，赛马栏据此刷新 */
  raceTick: Record<string, number>;
  /** 接力有变化时递增，接力卡片据此刷新 */
  relayTick: Record<string, number>;
  acceptanceTick: Record<string, number>;
  diffTotals: Record<string, DiffLineTotals>;
  settings: EngineSettings | null;
  agents: AgentConfig[];
  discoveredAgents: AgentDiscovery[];
  agentProbes: Record<string, AgentProbe>;
  agentVersions: Record<string, AgentVersionInfo>;
  agentVersionsChecking: boolean;
  agentUpgrading: Record<string, boolean>;
  /** 设备 ID → 显示名（本机与已同步设备） */
  devices: Record<string, string>;
  deviceId: string | null;
  spaces: Space[];
  hubSpaces: HubSpaceState[];
  activeSpaceId: string | null;
  /** 主窗口分屏；只有一个窗格时为 null，此时窗格内容就是 view */
  split: SplitWorkspace | null;
  /** 未分屏时唯一窗格的标识：进出分屏时沿用，避免页面重新加载、输入内容丢失 */
  soloSlotId: string;
  projects: ProjectView[];
  view: View;
  details: Record<string, TaskDetail>;
  /** 任务详情加载失败时的错误信息，避免任务页/分屏永久停在加载中 */
  detailErrors: Record<string, string>;
  live: Record<string, Live>;
  /** 任务的作业记录，打开任务时加载，之后由事件更新 */
  jobs: Record<string, TaskJob[]>;
  unread: Record<string, boolean>;
  notificationRecords: LiveNotificationRecord[];
  notifReadWatermarkAt: number;
  notifReadIds: string[];
  pendingApprovals: Set<string>;
  toasts: Toast[];
  agentSetupPrompt: {
    source: string;
    title: string;
    reason: string;
    capsule_no?: number | null;
    dispatch_id?: string | null;
    installed_unready?: string[];
  } | null;
  engineMessage: string | null;
  /** 待处理的飞书 @我 / 指派给我，按文档汇总（全部空间） */
  feishuMentions: FeishuMentionSource[];
  /** 本机是否绑定过个人飞书（机器人或文档应用） */
  feishuLinked: boolean;
  updateConfig: UpdateConfig | null;
  updateCheck: UpdateCheckResult | null;
  updateChecking: boolean;
  updateError: string | null;
  updateInstalling: boolean;
  /** 点了更新但还有任务在运行：这些任务的标题，等用户决定 */
  updateBusyTasks: string[] | null;
  updateInstallError: string | null;
  updateManualUrl: string | null;
  updateProgress: UpdateProgress | null;
  updateRollback: RollbackNotice | null;
  /** 更新弹窗；manual 为用户主动检查，否则是后台发现新版 */
  updateDialog: { manual: boolean; phase: UpdateDialogPhase } | null;
}

function safeStorageGet(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

function safeStorageSet(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    /* 忽略受限存储异常 */
  }
}

let state: State = {
  tasks: [],
  tasksLoaded: false,
  briefs: {},
  gitMarks: {},
  races: {},
  raceTick: {},
  relayTick: {},
  acceptanceTick: {},
  diffTotals: {},
  settings: null,
  agents: [],
  discoveredAgents: [],
  agentProbes: {},
  agentVersions: {},
  agentVersionsChecking: false,
  agentUpgrading: {},
  devices: {},
  deviceId: null,
  spaces: [],
  hubSpaces: [],
  activeSpaceId: safeStorageGet("dp.activeSpaceId"),
  projects: [],
  view: { kind: "new" },
  split: null,
  soloSlotId: newSlotId(),
  details: {},
  detailErrors: {},
  live: {},
  jobs: {},
  unread: {},
  notificationRecords: [],
  notifReadWatermarkAt: Number(safeStorageGet("dp.notifReadAt") ?? "0") || 0,
  notifReadIds: [],
  pendingApprovals: new Set(),
  toasts: [],
  agentSetupPrompt: null,
  engineMessage: null,
  feishuMentions: [],
  feishuLinked: false,
  updateConfig: null,
  updateCheck: null,
  updateChecking: false,
  updateError: null,
  updateInstalling: false,
  updateBusyTasks: null,
  updateInstallError: null,
  updateManualUrl: null,
  updateProgress: null,
  updateRollback: null,
  updateDialog: null,
};
const subs = new Set<() => void>();

function set(patch: Partial<State> | ((s: State) => Partial<State>)) {
  const p = typeof patch === "function" ? patch(state) : patch;
  state = { ...state, ...p };
  subs.forEach((f) => f());
}

export function useStore<T>(sel: (s: State) => T): T {
  return useSyncExternalStore(
    (cb) => {
      subs.add(cb);
      return () => subs.delete(cb);
    },
    () => sel(state),
  );
}

export function subscribeStore(cb: () => void): () => void {
  subs.add(cb);
  return () => {
    subs.delete(cb);
  };
}

export const getState = () => state;

export function localSpaceOf(s: State): Space | undefined {
  return s.spaces.find((sp) => sp.kind === "local");
}

export function activeSpaceOf(s: State): Space | undefined {
  if (s.activeSpaceId) {
    const hit = s.spaces.find((sp) => sp.id === s.activeSpaceId);
    if (hit) return hit;
  }
  return localSpaceOf(s) ?? s.spaces[0];
}

/** 飞书入口是否常驻：团队空间始终显示，个人空间绑定过飞书才显示。 */
export function feishuEntryVisible(s: State): boolean {
  return activeSpaceOf(s)?.kind !== "local" || s.feishuLinked;
}

export function activeTeamOf(s: State): HubSpaceState | null {
  const sp = activeSpaceOf(s);
  if (!sp || sp.kind !== "team") return null;
  return s.hubSpaces.find((h) => h.space_id === sp.id) ?? null;
}

let scopedProjectsCache: { projects: ProjectView[]; spaceId: string | undefined; value: ProjectView[] } | null = null;

export function scopedProjectsOf(s: State): ProjectView[] {
  const sp = activeSpaceOf(s);
  const spaceId = sp?.id;
  if (scopedProjectsCache && scopedProjectsCache.projects === s.projects && scopedProjectsCache.spaceId === spaceId) {
    return scopedProjectsCache.value;
  }
  const value = sp ? s.projects.filter((p) => p.space_id === sp.id) : s.projects;
  scopedProjectsCache = { projects: s.projects, spaceId, value };
  return value;
}

let scopedTasksCache: { tasks: Task[]; spaceId: string | undefined; value: Task[] } | null = null;

export function scopedTasksOf(s: State): Task[] {
  const sp = activeSpaceOf(s);
  const spaceId = sp?.id;
  if (scopedTasksCache && scopedTasksCache.tasks === s.tasks && scopedTasksCache.spaceId === spaceId) {
    return scopedTasksCache.value;
  }
  const value = sp ? s.tasks.filter((t) => t.space_id === sp.id) : s.tasks;
  scopedTasksCache = { tasks: s.tasks, spaceId, value };
  return value;
}

function resolveActiveSpaceId(spaces: Space[], current: string | null): string | null {
  if (current && spaces.some((sp) => sp.id === current)) return current;
  return spaces.find((sp) => sp.kind === "local")?.id ?? spaces[0]?.id ?? null;
}

/** 合并作业并按启动时间倒序。查询结果可能晚于事件到达，已结束的不会退回运行中。 */
export function mergeJobs(cur: TaskJob[], next: TaskJob[]): TaskJob[] {
  const byId = new Map(cur.map((j) => [j.id, j]));
  for (const j of next) {
    const old = byId.get(j.id);
    if (!old || old.status === "running" || j.status !== "running") byId.set(j.id, j);
  }
  return [...byId.values()].sort((a, b) => b.started_at - a.started_at || (a.id < b.id ? 1 : -1));
}

function emptyLive(): Live {
  return { deltas: {}, running: {}, plan: null, progress: null, diffTick: 0 };
}

function upsertTask(list: Task[], t: Task): Task[] {
  const i = list.findIndex((x) => x.id === t.id);
  if (i < 0) return [t, ...list];
  const next = list.slice();
  next[i] = t;
  return next;
}

let toastSeq = 1;
export function toast(
  title: string,
  body?: string,
  level = "info",
  taskId?: string,
  meta?: { engine?: string | null; additions?: number | null; deletions?: number | null },
) {
  const id = toastSeq++;
  set((s) => ({
    toasts: [
      ...s.toasts,
      {
        id,
        title,
        body,
        level,
        taskId,
        engine: meta?.engine ?? null,
        additions: meta?.additions ?? null,
        deletions: meta?.deletions ?? null,
      },
    ].slice(-4),
  }));
  setTimeout(() => dismissToast(id), level === "error" ? 9000 : 5000);
}

export function dismissToast(id: number) {
  set((s) => ({ toasts: s.toasts.filter((t) => t.id !== id) }));
}

export function toastError(e: unknown, title = "操作失败") {
  const msg = errText(e);
  recordClientDiagnosticEvent("error", "ui", `${title}: ${msg}`);
  toast(title, msg, "error");
}

/** 链路图的一次性流光：ask 请求确认、done 回合结束、sync 设备同步。 */
export type Pulse = { kind: "ask" | "done" | "sync" };
const pulseSubs = new Set<(p: Pulse) => void>();
export const onPulse = (f: (p: Pulse) => void) => { pulseSubs.add(f); return () => { pulseSubs.delete(f); }; };
export const pulse = (p: Pulse) => pulseSubs.forEach((f) => f(p));

const quotaSubs = new Set<() => void>();
export const onQuota = (f: () => void) => { quotaSubs.add(f); return () => { quotaSubs.delete(f); }; };

let pendingMutationSeq = 0;
const pendingMutations: Array<{ seq: number; op: "add" | "del"; id: string }> = [];
function recordPendingMutation(op: "add" | "del", id: string) {
  if (!id) return;
  pendingMutationSeq += 1;
  pendingMutations.push({ seq: pendingMutationSeq, op, id });
  if (pendingMutations.length > 128) pendingMutations.splice(0, pendingMutations.length - 128);
}
function replayPendingSince(base: Set<string>, startSeq: number): Set<string> {
  const next = new Set(base);
  for (const m of pendingMutations) {
    if (m.seq > startSeq) {
      if (m.op === "add") next.add(m.id);
      else next.delete(m.id);
    }
  }
  return next;
}

export const actions = {
  async refresh() {
    const startSeq = pendingMutationSeq;
    const [tasks, projects, pending, spaces, hubSpaces] = await Promise.all([
      api.listTasks(),
      api.listProjects(),
      api.pendingApprovals(),
      api.listSpaces().catch(() => state.spaces),
      api.hubSpaces().catch(() => state.hubSpaces),
    ]);
    const activeSpaceId = resolveActiveSpaceId(spaces, state.activeSpaceId);
    if (activeSpaceId) safeStorageSet("dp.activeSpaceId", activeSpaceId);
    const activeSpace = spaces.find((sp) => sp.id === activeSpaceId);
    let nextView = state.view;
    if (
      activeSpace?.kind !== "team" &&
      ((nextView.kind === "team" && !nextView.connect) || (!LOCAL_SNAPSHOTS_ENABLED && nextView.kind === "capsules"))
    ) {
      nextView = { kind: "overview" };
    }
    const mergedPending = replayPendingSince(new Set(pending), startSeq);
    set({ tasks, tasksLoaded: true, projects, spaces, hubSpaces, activeSpaceId, view: nextView, pendingApprovals: mergedPending });
    restoreSplit(activeSpaceId);
    await Promise.all([
      loadBriefs(),
      loadGitMarks(),
      actions.refreshRaces(),
      loadDevices(),
      api.getSettings().then((settings) => set({ settings })).catch(() => {}),
      api.agentsList().then((agents) => set({ agents })).catch(() => {}),
      actions.refreshFeishuMentions(),
      actions.refreshFeishuLinked(),
    ]);
  },
  refreshGitMarks() {
    refreshGitMarks();
  },
  async refreshRaces() {
    if (typeof api.raceMemberships !== "function") return;
    const races = await Promise.resolve(api.raceMemberships()).catch(() => null);
    if (races && typeof races === "object") set({ races });
  },
  async refreshSpaces() {
    const [spaces, hubSpaces, projects] = await Promise.all([
      api.listSpaces(),
      api.hubSpaces(),
      api.listProjects(),
    ]);
    const activeSpaceId = resolveActiveSpaceId(spaces, state.activeSpaceId);
    if (activeSpaceId) safeStorageSet("dp.activeSpaceId", activeSpaceId);
    const activeSpace = spaces.find((sp) => sp.id === activeSpaceId);
    let nextView = state.view;
    if (
      activeSpace?.kind !== "team" &&
      ((nextView.kind === "team" && !nextView.connect) || (!LOCAL_SNAPSHOTS_ENABLED && nextView.kind === "capsules"))
    ) {
      nextView = { kind: "overview" };
    }
    set({ spaces, hubSpaces, projects, activeSpaceId, view: nextView });
    restoreSplit(activeSpaceId);
    return { spaces, hubSpaces, activeSpaceId };
  },
  selectSpace(spaceId: string, nextViewOverride?: View) {
    const target = state.spaces.find((sp) => sp.id === spaceId);
    if (!target) return;
    safeStorageSet("dp.activeSpaceId", spaceId);
    let view = nextViewOverride ?? state.view;
    if (target.kind === "local") {
      if ((view.kind === "team" && !view.connect) || (!LOCAL_SNAPSHOTS_ENABLED && view.kind === "capsules")) {
        view = { kind: "overview" };
      }
    } else if (view.kind === "team" && view.connect) {
      view = { kind: "team" };
    }
    if (view.kind === "task") {
      const taskId = view.id;
      const task = state.tasks.find((t) => t.id === taskId);
      if (task && task.space_id !== spaceId) {
        view = { kind: "overview" };
      }
    }
    set({ activeSpaceId: spaceId, view });
    restoreSplit(spaceId);
    // 指定了要打开的页面时在焦点格打开；否则「新任务」页让位给该空间上次的分屏
    if (nextViewOverride && isCanvasView(nextViewOverride)) actions.go(view);
    if (target.kind === "team") {
      const hs = state.hubSpaces.find((h) => h.space_id === spaceId);
      if (hs?.connected) {
        api.hubSyncProjects(spaceId).then(() => actions.refreshProjects()).catch(() => {});
      }
    }
  },
  enterNewTeamConnect() {
    set({ view: { kind: "team", connect: true } });
  },
  async refreshAgents() {
    try {
      const agents = await api.agentsList();
      set({ agents });
      return agents;
    } catch {
      return state.agents;
    }
  },
  async scanAgents(forceRefresh = false) {
    const discoveredAgents = await api.agentsScan(forceRefresh);
    const agents = await api.agentsList().catch(() => state.agents);
    set({ discoveredAgents, agents });
    return discoveredAgents;
  },
  setAgentProbe(id: string, probe: AgentProbe) {
    set((s) => ({
      agentProbes: { ...s.agentProbes, [id]: probe },
    }));
  },
  patchDiscoveredAgentEnabled(id: string, enabled: boolean, nextAgents?: AgentConfig[]) {
    set((s) => ({
      discoveredAgents: s.discoveredAgents.map((a) => (a.id === id ? { ...a, enabled } : a)),
      agents: nextAgents ?? s.agents.map((a) => (a.id === id ? { ...a, enabled } : a)),
    }));
  },
  patchDiscoveredAgentConfig(cfg: AgentConfig, nextAgents?: AgentConfig[]) {
    const driverLabel = (d: AgentConfig["driver"]) =>
      d === "codex_app_server"
        ? "原生 Codex App-Server"
        : d === "claude_stream"
          ? "原生 Claude Stream"
          : d === "grok_stream"
            ? "原生 Grok Stream"
            : "ACP 统一驱动";
    set((s) => ({
      discoveredAgents: s.discoveredAgents.map((a) =>
        a.id === cfg.id
          ? {
              ...a,
              name: cfg.name,
              driver: cfg.driver,
              driver_label: driverLabel(cfg.driver),
              command: cfg.command,
              args: cfg.args,
              default_model: cfg.default_model,
              default_effort: cfg.default_effort,
              explorer_tier: cfg.explorer_tier ?? a.explorer_tier,
              custom_models: cfg.custom_models,
            }
          : a,
      ),
      agents: nextAgents ?? s.agents,
    }));
  },
  removeDiscoveredAgent(id: string, nextAgents?: AgentConfig[]) {
    set((s) => ({
      discoveredAgents: s.discoveredAgents.filter((a) => a.id !== id),
      agents: nextAgents ?? s.agents.filter((a) => a.id !== id),
    }));
  },
  async checkAgentVersions(silent = false, agentId?: string): Promise<AgentVersionInfo[]> {
    if (!agentId && state.agentVersionsChecking) {
      return Object.values(state.agentVersions);
    }
    if (!agentId) set({ agentVersionsChecking: true });
    try {
      const list = await api.agentsCheckVersions(agentId);
      set((s) => {
        const next = { ...s.agentVersions };
        for (const item of list) next[item.id] = item;
        return {
          agentVersions: next,
          agentVersionsChecking: agentId ? s.agentVersionsChecking : false,
        };
      });
      if (!silent) {
        if (agentId) {
          const item = list[0];
          if (item?.has_update && item.latest_version) {
            toast(`${item.name} 发现新版本`, `当前 v${item.current_version ?? "?"} → 最新 v${item.latest_version}`, "info");
          } else if (item?.status === "up_to_date") {
            toast(`${item.name} 已是最新`, item.current_version ? `当前 v${item.current_version}` : undefined, "success");
          } else if (item) {
            toast(`${item.name} 版本检查完成`, item.error ?? "暂无可用版本源", "info");
          }
        } else {
          const updatable = list.filter((x) => x.has_update).length;
          const checked = list.filter((x) => x.found).length;
          if (updatable > 0) {
            toast("发现可升级的 Agent", `已检查 ${checked} 个已安装 Agent，其中 ${updatable} 个有新版本`, "info");
          } else {
            toast("Agent 版本检查完成", `已检查 ${checked} 个已安装 Agent，暂未发现可升级版本`, "success");
          }
        }
      }
      return list;
    } catch (e) {
      if (!agentId) set({ agentVersionsChecking: false });
      if (!silent) toastError(e, "检查 Agent 版本失败");
      return [];
    }
  },
  async upgradeAgent(agentId: string): Promise<AgentUpgradeResult> {
    set((s) => ({ agentUpgrading: { ...s.agentUpgrading, [agentId]: true } }));
    try {
      const res = await api.agentUpgrade(agentId);
      await actions.scanAgents().catch(() => {});
      await actions.checkAgentVersions(true, agentId).catch(() => {});
      if (res.ok) {
        if (res.upgraded) {
          toast(
            `${res.name} 升级成功`,
            `${res.before_version ? `v${res.before_version}` : "旧版"} → ${res.after_version ? `v${res.after_version}` : "新版"}`,
            "success",
          );
        } else {
          toast(
            `${res.name} 升级完成`,
            res.after_version ? `当前版本 v${res.after_version}` : "命令执行完成",
            "success",
          );
        }
      } else {
        toast(`${res.name} 升级失败`, res.error ?? "请查看升级日志", "error");
      }
      return res;
    } finally {
      set((s) => {
        const next = { ...s.agentUpgrading };
        delete next[agentId];
        return { agentUpgrading: next };
      });
    }
  },
  async refreshFeishuMentions() {
    try { const list = await api.feishuMentionSources(); set({ feishuMentions: Array.isArray(list) ? list : [] }); } catch { /* 静默 */ }
  },
  async refreshFeishuLinked() {
    // 读取失败时按已绑定处理，宁可多一个入口也不藏掉用户在用的功能
    set({ feishuLinked: await api.feishuAppLink().then((l) => l?.state !== "none", () => true) });
  },
  setUpdateProgress(updateProgress: UpdateProgress | null) {
    set({ updateProgress });
  },
  setUpdateRollback(updateRollback: RollbackNotice | null) {
    set({ updateRollback });
  },
  async loadUpdateRollback() {
    try {
      const notice = await api.updateRollbackStatus?.();
      if (notice) set({ updateRollback: notice });
    } catch {
      /* 静默 */
    }
  },
  async ackUpdateRollback() {
    set({ updateRollback: null });
    await api.updateRollbackAck?.().catch(() => {});
  },
  async loadUpdateConfig(): Promise<UpdateConfig | null> {
    try {
      const cfg = await api.updateConfig();
      set({ updateConfig: cfg });
      return cfg;
    } catch {
      return state.updateConfig;
    }
  },
  async saveUpdateConfig(req: { include_prerelease?: boolean; auto_check?: boolean }): Promise<UpdateConfig> {
    const updated = await api.updateSaveConfig(req);
    set({ updateConfig: updated });
    window.dispatchEvent(new CustomEvent<UpdateConfig>("dp-update-config-changed", { detail: updated }));
    return updated;
  },
  /**
   * 检查更新。手动检查（silent=false）立即弹窗并在同一弹窗里给出结果；
   * 后台检查只在首次发现某个新版本且未被忽略时弹窗，无新版或失败都不打扰。
   */
  async checkUpdate(silent = false): Promise<UpdateCheckResult | null> {
    if (state.updateInstalling) {
      if (!silent) set({ updateDialog: { manual: true, phase: "available" } });
      return state.updateCheck;
    }
    if (!silent) set({ updateDialog: { manual: true, phase: "checking" }, updateError: null });
    // 后台检查正在进行时不重复请求，由它把结果写进已打开的弹窗
    if (state.updateChecking) return state.updateCheck;
    const prevTag = state.updateCheck?.latest?.tag_name ?? null;
    set({ updateChecking: true });
    const asked = () => state.updateDialog?.phase === "checking";
    try {
      const res = await api.updateCheck();
      const found = Boolean(res.has_update && res.latest);
      const newlyFound = found && !res.dismissed && res.latest!.tag_name !== prevTag;
      set({
        updateCheck: res,
        updateChecking: false,
        updateError: null,
        updateInstallError: null,
        updateProgress: null,
        updateManualUrl: res.latest?.html_url ?? res.manual_download_url,
        ...(asked()
          ? { updateDialog: { manual: true, phase: found ? ("available" as const) : ("latest" as const) } }
          : newlyFound
            ? { updateDialog: { manual: false, phase: "available" as const } }
            : {}),
      });
      return res;
    } catch (e) {
      const msg = errText(e);
      const fallbackUrl =
        state.updateManualUrl ??
        state.updateConfig?.manual_download_url ??
        (await api.updateConfig().then((c) => c.manual_download_url).catch(() => null)) ??
        "https://github.com/Timonx-xx/miaomo/releases/latest";
      if (!silent) recordClientDiagnosticEvent("error", "ui", `检查更新失败: ${msg}`);
      set({
        updateChecking: false,
        updateManualUrl: fallbackUrl,
        ...(asked() ? { updateError: msg, updateDialog: { manual: true, phase: "error" as const } } : {}),
      });
      return null;
    }
  },
  /** 收起弹窗；正在安装时转为顶部进度条继续。 */
  closeUpdateDialog() {
    set({ updateDialog: null });
  },
  /** 不带参数时，若有任务在运行会先询问；wait 等任务结束后安装，force 直接安装。 */
  async installUpdate(whenBusy?: "wait" | "force") {
    if (state.updateInstalling) return;
    if (!whenBusy) {
      const running = await api.updateRunningTasks().catch(() => []);
      if (running.length) {
        set({ updateBusyTasks: running });
        return;
      }
    }
    set({
      updateBusyTasks: null,
      updateInstalling: true,
      updateInstallError: null,
      // 等任务结束可能要很久，收起弹窗改用顶部进度条，不挡住工作
      updateDialog: whenBusy === "wait" ? null : { manual: true, phase: "available" },
      updateProgress: { stage: "checking", downloaded: 0, total: null, percent: null, message: "正在读取更新清单（latest.json）…" },
    });
    try {
      const res = await api.updateDownloadInstall(whenBusy === "force");
      if (!state.updateDialog) toast("更新已安装", res.message, "success");
      set({
        updateInstalling: false,
        updateInstallError: null,
        updateManualUrl: res.manual_download_url,
        updateProgress: {
          stage: "relaunching",
          downloaded: state.updateProgress?.total ?? 0,
          total: state.updateProgress?.total ?? null,
          percent: 100,
          message: res.message,
        },
      });
    } catch (e) {
      const msg = errText(e);
      if (msg === "已取消更新") {
        set({ updateInstalling: false, updateProgress: null });
        return;
      }
      const fallbackUrl =
        state.updateCheck?.latest?.html_url ??
        state.updateCheck?.manual_download_url ??
        state.updateManualUrl ??
        (await api.updateConfig().then((c) => c.manual_download_url).catch(() => null)) ??
        "https://github.com/Timonx-xx/miaomo/releases/latest";
      if (state.updateDialog) recordClientDiagnosticEvent("error", "ui", `应用内更新失败: ${msg}`);
      else toastError(e, "应用内更新失败");
      set({
        updateInstalling: false,
        updateInstallError: msg,
        updateManualUrl: fallbackUrl,
        updateProgress: {
          stage: "error",
          downloaded: state.updateProgress?.downloaded ?? 0,
          total: state.updateProgress?.total ?? null,
          percent: null,
          message: msg,
        },
      });
    }
  },
  closeUpdateBusy() {
    set({ updateBusyTasks: null });
  },
  /** 等待任务结束期间改为立即安装或取消。 */
  async resolveUpdateBusy(choice: "force" | "cancel") {
    await api.updateBusyResolve(choice).catch(toastError);
  },
  async dismissUpdate(persist = false) {
    const tag = state.updateCheck?.latest?.tag_name;
    set((s) => ({
      updateDialog: null,
      updateInstallError: null,
      updateCheck: persist && s.updateCheck ? { ...s.updateCheck, dismissed: true } : s.updateCheck,
    }));
    if (persist && tag) {
      await api.updateDismiss(tag).catch(() => {});
    }
  },
  /** 多设备同步完成：刷新列表并丢弃可能过期的详情缓存。 */
  async onSynced() {
    await actions.refresh();
    const { view, tasks, split } = state;
    const open = new Set([...taskIdsOf(split), ...(view.kind === "task" ? [view.id] : [])]);
    set((s) => ({ details: Object.fromEntries(Object.entries(s.details).filter(([id]) => open.has(id))) }));
    await Promise.all([...open].filter((id) => tasks.some((t) => t.id === id)).map((id) => actions.loadDetail(id)));
  },
  async saveSettings(settings: EngineSettings) {
    const prev = state.settings;
    set({ settings });
    try { await api.saveSettings(settings); } catch (e) { set({ settings: prev }); throw e; }
  },
  dismissAgentSetupPrompt() {
    set({ agentSetupPrompt: null });
  },
  showAgentSetupPrompt(prompt: NonNullable<State["agentSetupPrompt"]>) {
    set({ agentSetupPrompt: prompt });
  },
  async refreshProjects() {
    const projects = await api.listProjects();
    // 有项目被归并或移除时，任务归属也可能已改变
    const gone = state.projects.some((p) => !projects.some((n) => n.id === p.id));
    const tasks = gone ? await api.listTasks() : null;
    set(tasks ? { projects, tasks } : { projects });
  },
  /** 缓存单任务代码增删行数（悬停卡/通知流复用来减少重复 git 查询）。 */
  cacheDiffTotal(taskId: string, totals: DiffLineTotals) {
    set((s) => {
      const prev = s.diffTotals[taskId];
      if (prev && prev.additions === totals.additions && prev.deletions === totals.deletions) return {};
      return { diffTotals: { ...s.diffTotals, [taskId]: totals } };
    });
  },
  /** 按需批量补齐指定任务的 +/- 行数（供通知中心打开时补齐历史任务统计）。 */
  async fetchDiffTotals(taskIds: string[]) {
    if (!taskIds.length || typeof api.taskDiffTotals !== "function") return;
    try {
      const map = await api.taskDiffTotals(taskIds);
      if (map && typeof map === "object" && Object.keys(map).length > 0) {
        set((s) => ({ diffTotals: { ...s.diffTotals, ...map } }));
      }
    } catch {
      /* 只读增强统计，失败不影响通知展示 */
    }
  },
  /** 记录非任务或协作通知，进入通知中心时间分组列表。 */
  recordNotification(rec: Omit<LiveNotificationRecord, "id" | "at"> & { id?: string; at?: number }) {
    const at = rec.at ?? Date.now();
    const id = rec.id ?? `live:${rec.kind}:${at}:${Math.random().toString(36).slice(2, 7)}`;
    const next: LiveNotificationRecord = { ...rec, id, at };
    set((s) => ({
      notificationRecords: [next, ...s.notificationRecords.filter((x) => x.id !== id)].slice(0, 80),
    }));
  },
  markNotificationRead(item: { id: string; taskId?: string; at: number }) {
    set((s) => {
      const unread = { ...s.unread };
      if (item.taskId) delete unread[item.taskId];
      const key = item.taskId ? `${item.id}:${item.at}` : item.id;
      const notifReadIds = s.notifReadIds.includes(key)
        ? s.notifReadIds
        : [...s.notifReadIds, key].slice(-200);
      return { unread, notifReadIds };
    });
  },
  markAllNotificationsRead(taskIds?: string[]) {
    const now = Date.now();
    safeStorageSet("dp.notifReadAt", String(now));
    set((s) => {
      const unread = { ...s.unread };
      if (taskIds && taskIds.length > 0) {
        for (const id of taskIds) delete unread[id];
      } else {
        for (const k of Object.keys(unread)) delete unread[k];
      }
      return { unread, notifReadWatermarkAt: now };
    });
  },
  go(view: View) {
    if (!LOCAL_SNAPSHOTS_ENABLED && view.kind === "capsules") {
      if (activeSpaceOf(state)?.kind !== "team") return;
      if (view.localId) view = { ...view, localId: undefined };
    }
    if (view.kind === "task") markTaskViewed(view.id);
    set((s) => {
      const unread = { ...s.unread };
      if (view.kind === "task") delete unread[view.id];
      // 分屏时在焦点格打开；已在其他格的任务只移动焦点
      const split = s.split && isCanvasView(view) ? openInFocused(s.split, view) : s.split;
      return { view, unread, split };
    });
    saveSplit();
    if (view.kind === "task") actions.loadDetail(view.id);
  },
  /** 从某格（默认焦点格）向一侧拆出新窗格。返回是否成功。 */
  splitOpen(content: SlotContent, dir: SplitDirection = "right", anchorId?: string): boolean {
    const s = state;
    // 停在概览等页面时没有可拆的窗格：有分屏就回到分屏里拆，没有就直接打开
    if (!s.split && !isCanvasView(s.view)) {
      actions.go(viewOfSlot(content));
      return true;
    }
    const solo: SplitSlot = { id: s.soloSlotId, content: isCanvasView(s.view) ? s.view : { kind: "new" } };
    const next = splitWith({ ws: s.split, solo, anchorId, dir, content });
    if (next === "full") {
      toast(`最多同时并排 ${MAX_PANES} 个会话窗格`, "先关闭一格，或把任务拖到某格中间替换它", "warn");
      return false;
    }
    if (next) applySplit(next);
    return true;
  },
  /** 按给定布局整体替换分屏，用于打开一场赛马。 */
  openSplit(ws: SplitWorkspace) {
    applySplit(ws);
  },
  focusSlot(id: string) {
    if (!state.split || (state.split.focusedId === id && isCanvasView(state.view))) return;
    applySplit(focusSlot(state.split, id));
  },
  /** 按序号或相对位置切换窗格。 */
  focusPane(to: number | "next" | "prev") {
    const all = orderedSlots(state.split);
    if (!state.split || !all.length) return;
    const cur = all.findIndex((s) => s.id === state.split!.focusedId);
    const i = typeof to === "number" ? to - 1 : (cur + (to === "next" ? 1 : -1) + all.length) % all.length;
    if (all[i]) applySplit(focusSlot(state.split, all[i].id));
  },
  replaceSlot(id: string, content: SlotContent) {
    if (state.split) applySplit(replaceSlot(state.split, id, content));
    else actions.go(viewOfSlot(content));
  },
  /** 关闭窗格只关视图，任务照常运行。 */
  closeSlot(id: string) {
    if (!state.split) return;
    const { ws, solo } = closeSlot(state.split, id);
    if (ws) applySplit(ws);
    else leaveSplit(solo, true);
  },
  toggleMaximize(id: string) {
    const ws = state.split;
    if (!ws) return;
    applySplit({ ...focusSlot(ws, id), maximizedId: ws.maximizedId === id ? null : id });
  },
  /** `edge` 为第几条竖分隔线，`at` 为空时均分。 */
  resizeColumns(edge: number, at: number | null) {
    set((s) => (s.split ? { split: moveEdge(s.split, edge, at) } : {}));
    saveSplit();
  },
  resizeSplit(patch: { column: number; rowRatio: number }) {
    set((s) => (s.split ? {
      split: {
        ...s.split,
        columns: s.split.columns.map((c, i) => (i === patch.column ? { ...c, rowRatio: clampRatio(patch.rowRatio) } : c)),
      },
    } : {}));
    saveSplit();
  },
  /** 从概览等页面回到分屏现场。 */
  backToSplit() {
    if (state.split) applySplit(state.split);
  },
  async refreshPendingApprovals() {
    if (typeof api.pendingApprovals !== "function") return;
    const startSeq = pendingMutationSeq;
    try {
      const pending = await api.pendingApprovals();
      if (!Array.isArray(pending)) return;
      const merged = replayPendingSince(new Set(pending), startSeq);
      set((s) => {
        if (s.pendingApprovals.size === merged.size && [...merged].every((id) => s.pendingApprovals.has(id))) {
          return {};
        }
        return { pendingApprovals: merged };
      });
    } catch {
      /* 兜底同步失败时保留现有审批集 */
    }
  },
  async loadDetail(id: string) {
    set((s) => {
      if (!(id in s.detailErrors)) return {};
      const nextErr = { ...s.detailErrors };
      delete nextErr[id];
      return { detailErrors: nextErr };
    });
    const startSeq = pendingMutationSeq;
    try {
      const d = await api.taskDetail(id);
      set((s) => {
        const nextErr = { ...s.detailErrors };
        delete nextErr[id];
        let nextLive = s.live;
        if (d.live_progress) {
          const snap = d.live_progress;
          const cur = s.live[id] ?? emptyLive();
          const prev = cur.progress;
          const merged: LiveProgress = prev
            ? {
                ...prev,
                model: prev.model || snap.model || null,
                effort: prev.effort || snap.effort || null,
                startedAt: Math.min(prev.startedAt, snap.started_at || prev.startedAt),
                frozenAt: prev.frozenAt ?? snap.frozen_at ?? null,
              }
            : {
                stage: snap.stage,
                label: snap.label,
                model: snap.model ?? null,
                effort: snap.effort ?? null,
                startedAt: snap.started_at,
                lastActivityAt: snap.last_activity_at,
                frozenAt: snap.frozen_at ?? null,
                steps: [{ stage: snap.stage, label: snap.label, at: snap.started_at }],
              };
          nextLive = { ...s.live, [id]: { ...cur, progress: merged } };
        }
        if (d.live_plan != null) {
          const cur = nextLive[id] ?? emptyLive();
          if (!cur.plan) {
            nextLive = { ...nextLive, [id]: { ...cur, plan: d.live_plan } };
          }
        }
        let nextPending = s.pendingApprovals;
        if (Array.isArray(d.pending_approvals)) {
          const reconciled = new Set(s.pendingApprovals);
          const liveIds = new Set(
            d.pending_approvals
              .map((a) => a?.approval_id)
              .filter((x): x is string => typeof x === "string" && x.length > 0),
          );
          for (const it of d.items ?? []) {
            if (
              it.kind === "approval_request" &&
              typeof it.payload?.approvalId === "string" &&
              !liveIds.has(it.payload.approvalId)
            ) {
              reconciled.delete(it.payload.approvalId);
            }
          }
          for (const aid of liveIds) reconciled.add(aid);
          nextPending = replayPendingSince(reconciled, startSeq);
        }
        return { details: { ...s.details, [id]: d }, detailErrors: nextErr, live: nextLive, pendingApprovals: nextPending };
      });
    } catch (e) {
      const message = errText(e);
      set((s) => ({ detailErrors: { ...s.detailErrors, [id]: message } }));
      toastError(e, "加载任务失败");
    }
  },
  async loadJobs(id: string) {
    try {
      const list = await api.taskJobs(id);
      set((s) => ({ jobs: { ...s.jobs, [id]: mergeJobs(s.jobs[id] ?? [], list) } }));
    } catch (e) {
      toastError(e, "加载后台任务失败");
    }
  },
  /** 本地立即同步单任务安全策略覆盖（持久化由调用方经 `api.taskSecurityPolicySet` 完成）。 */
  setTaskSecurityPolicy(taskId: string, policy: import("./api").TaskSecurityPolicy | null) {
    patchDetail(taskId, (d) => ({ ...d, security_policy: policy }));
  },
  /** 点击终止/取消时立即进入「终止中」态并冻结计时，避免子进程回收期间继续读秒。 */
  markStopping(taskId: string, frozenAt = Date.now()) {
    patchLive(taskId, (l) => {
      const prev = l.progress;
      if (prev?.stage === "stopping" && prev.frozenAt != null) return l;
      const effectiveFrozen = prev?.frozenAt ?? frozenAt;
      const label = "正在终止并回收子进程…";
      const prevSteps = prev?.steps ?? [];
      const lastStep = prevSteps[prevSteps.length - 1];
      const steps =
        lastStep && lastStep.stage === "stopping"
          ? [...prevSteps.slice(0, -1), { stage: "stopping", label, at: effectiveFrozen }]
          : [...prevSteps, { stage: "stopping", label, at: effectiveFrozen }].slice(-8);
      return {
        ...l,
        progress: {
          stage: "stopping",
          label,
          model: prev?.model ?? null,
          effort: prev?.effort ?? null,
          startedAt: prev?.startedAt ?? effectiveFrozen,
          lastActivityAt: effectiveFrozen,
          frozenAt: effectiveFrozen,
          steps,
        },
      };
    });
  },
  /** 仅在终止 IPC 调用本身失败时回滚乐观「终止中」态。 */
  clearStopping(taskId: string) {
    patchLive(taskId, (l) => (l.progress?.stage === "stopping" ? { ...l, progress: null } : l));
  },
  handle(e: EngineEvent) {
    if (e.type === "delta") return queueDelta(e);
    flushPendingDeltas();   // 其余事件可能清空或替换实时输出，先落下已收到的增量以保持顺序
    if (e.type === "quota_changed") return quotaSubs.forEach((f) => f());
    if (e.type === "item_appended" && e.item.kind === "approval_request" && !(e.item.payload?.botManaged && e.item.payload?.canBotApprove)) pulse({ kind: "ask" });
    else if (e.type === "turn_updated" && e.turn.ended_at && !state.briefs[e.task_id]?.acceptance) pulse({ kind: "done" });
    switch (e.type) {
      case "task_updated":
        refreshBriefs();
        if (e.task.status === "done" || e.task.status === "stopped" || !!e.task.archived_at) {
          refreshGitMarks();
          patchLive(e.task.id, (l) =>
            l.progress || Object.keys(l.deltas).length > 0 || Object.keys(l.running).length > 0 || l.plan
              ? { ...l, deltas: {}, running: {}, plan: null, progress: null }
              : l,
          );
        } else if (e.task.status === "attention") {
          patchLive(e.task.id, (l) => (l.progress?.stage === "stopping" ? { ...l, progress: null } : l));
          scheduleRefreshPendingApprovals();
        }
        set((s) => {
          const d = s.details[e.task.id];
          if (e.task.archived_at && s.unread[e.task.id]) {
            const unread = { ...s.unread };
            delete unread[e.task.id];
            s = { ...s, unread };
          }
          return { unread: s.unread, toasts: e.task.archived_at ? s.toasts.filter((t) => t.taskId !== e.task.id) : s.toasts, tasks: upsertTask(s.tasks, e.task), details: d ? { ...s.details, [e.task.id]: { ...d, task: e.task } } : s.details };
        });
        break;
      case "task_removed":
        set((s) => {
          const details = { ...s.details };
          delete details[e.task_id];
          const jobs = { ...s.jobs };
          delete jobs[e.task_id];
          const view = s.view.kind === "task" && s.view.id === e.task_id ? ({ kind: "new" } as View) : s.view;
          return { tasks: s.tasks.filter((t) => t.id !== e.task_id), details, jobs, view };
        });
        dropSplitTasks((id) => id === e.task_id);
        break;
      case "session_updated":
        patchDetail(e.task_id, (d) => {
          const i = d.sessions.findIndex((x) => x.id === e.session.id);
          const sessions = d.sessions.slice();
          if (i < 0) sessions.push(e.session);
          else sessions[i] = e.session;
          return { ...d, sessions };
        });
        if (e.session.status === "waiting_input") {
          refreshBriefs();
          scheduleRefreshPendingApprovals();
        }
        break;
      case "turn_updated":
        patchDetail(e.task_id, (d) => {
          const i = d.turns.findIndex((x) => x.id === e.turn.id);
          const turns = d.turns.slice();
          if (i < 0) turns.push(e.turn);
          else turns[i] = e.turn;
          return { ...d, turns };
        });
        refreshBriefs();
        if (e.turn.ended_at) {
          refreshGitMarks();
          patchLive(e.task_id, (l) => ({ ...l, deltas: {}, running: {}, plan: null, progress: null, diffTick: l.diffTick + 1 }));
          if (e.turn.status === "completed") {
            const curDetail = state.details[e.task_id];
            void syncCompletedTurnToCapsule(e.task_id, e.turn, curDetail ?? null, {
              onToast: (title, body, level) => toast(title, body, level, e.task_id),
            });
          }
        }
        break;
      case "task_progress":
        patchLive(e.task_id, (l) => {
          const prev = l.progress;
          // 已进入「终止中」态后，丢弃迟到的非终止进度，防止标签与计时被回写覆盖
          if (prev?.stage === "stopping" && e.stage !== "stopping") {
            return l;
          }
          const now = Date.now();
          const at = e.started_at || now;
          const isStoppingStage = e.stage === "stopping";
          const frozenAt = isStoppingStage ? (prev?.frozenAt ?? e.frozen_at ?? now) : null;
          const prevSteps = prev?.steps ?? [];
          const lastStep = prevSteps[prevSteps.length - 1];
          const steps =
            lastStep && lastStep.stage === e.stage
              ? [...prevSteps.slice(0, -1), { stage: e.stage, label: e.label, at: frozenAt ?? at }]
              : [...prevSteps, { stage: e.stage, label: e.label, at: frozenAt ?? at }].slice(-8);
          return {
            ...l,
            progress: {
              stage: e.stage,
              label: e.label,
              model: e.model ?? prev?.model ?? null,
              effort: e.effort ?? prev?.effort ?? null,
              startedAt: prev?.startedAt ?? at,
              lastActivityAt: frozenAt ?? now,
              frozenAt,
              steps,
            },
          };
        });
        break;
      case "usage_updated":
        patchDetail(e.task_id, (d) => ({ ...d, usage: [...d.usage.filter((u) => u.turn_id !== e.usage.turn_id), e.usage] }));
        // 模型随首个用量事件才确定，左栏据此显示处理 agent
        if (e.usage.model && state.briefs[e.task_id]?.model !== e.usage.model) refreshBriefs();
        break;
      case "item_appended":
        patchDetail(e.task_id, (d) => (d.items.some((x) => x.id === e.item.id) ? d : { ...d, items: [...d.items, e.item] }));
        patchLive(e.task_id, (l) => {
          const eid = e.item.payload?.id;
          const now = Date.now();
          const progress =
            // 「长时间无输出」提醒本身不是新进展，不能重置卡住计时
            l.progress && l.progress.stage !== "stopping" && e.item.payload?.reason !== "silent_warn"
              ? { ...l.progress, lastActivityAt: now }
              : l.progress;
          if (!eid) return progress === l.progress ? l : { ...l, progress };
          const deltas = { ...l.deltas };
          const running = { ...l.running };
          delete deltas[eid];
          delete running[eid];
          return { ...l, deltas, running, progress };
        });
        if (e.item.kind === "approval_request" && typeof e.item.payload?.approvalId === "string") {
          const aid = e.item.payload.approvalId;
          recordPendingMutation("add", aid);
          set((s) => ({ pendingApprovals: new Set([...s.pendingApprovals, aid]) }));
        }
        if (e.item.kind === "notice" && e.item.payload?.type === "approvalResolved" && typeof e.item.payload?.approvalId === "string") {
          const aid = e.item.payload.approvalId;
          recordPendingMutation("del", aid);
          set((s) => {
            const p = new Set(s.pendingApprovals);
            p.delete(aid);
            return { pendingApprovals: p };
          });
        }
        markUnread(e.task_id);
        break;
      case "relay_updated":
        set((s) => ({ relayTick: { ...s.relayTick, [e.task_id]: (s.relayTick[e.task_id] ?? 0) + 1 } }));
        refreshBriefs();
        if (e.done) void syncRelayResultToCapsule(e.task_id, (title, body, level) => toast(title, body, level, e.task_id));
        break;
      case "acceptance_updated":
        set((s) => ({ acceptanceTick: { ...s.acceptanceTick, [e.task_id]: (s.acceptanceTick[e.task_id] ?? 0) + 1 } }));
        refreshBriefs();
        break;
      case "race_updated":
        set((s) => ({ raceTick: { ...s.raceTick, [e.race_id]: (s.raceTick[e.race_id] ?? 0) + 1 } }));
        void actions.refreshRaces();
        break;
      case "job_updated":
        set((s) => ({ jobs: { ...s.jobs, [e.task_id]: mergeJobs(s.jobs[e.task_id] ?? [], [e.job]) } }));
        break;
      case "item_live":
        patchLive(e.task_id, (l) => {
          if (l.progress?.stage === "stopping") {
            return { ...l, running: { ...l.running, [e.item.id]: e.item } };
          }
          const now = Date.now();
          const label =
            e.item?.type === "commandExecution"
              ? "正在执行命令…"
              : e.item?.type === "fileChange"
                ? "正在修改文件…"
                : "正在调用工具…";
          const progress = l.progress
            ? { ...l.progress, stage: "tool", label, lastActivityAt: now }
            : { stage: "tool", label, startedAt: now, lastActivityAt: now, steps: [{ stage: "tool", label, at: now }] };
          return { ...l, running: { ...l.running, [e.item.id]: e.item }, progress };
        });
        break;
      case "plan_updated":
        patchLive(e.task_id, (l) => ({
          ...l,
          plan: e.plan,
          progress: l.progress && l.progress.stage !== "stopping" ? { ...l.progress, lastActivityAt: Date.now() } : l.progress,
        }));
        break;
      case "diff_updated":
        patchLive(e.task_id, (l) => ({ ...l, diffTick: l.diffTick + 1 }));
        refreshGitMarks();
        break;
      case "notify": {
        const brief = state.briefs[e.task_id];
        const cached = state.diffTotals[e.task_id];
        const engine = e.engine ?? brief?.engine ?? null;
        const additions = e.additions ?? cached?.additions ?? brief?.additions ?? null;
        const deletions = e.deletions ?? cached?.deletions ?? brief?.deletions ?? null;
        if (e.additions != null || e.deletions != null) {
          actions.cacheDiffTotal(e.task_id, {
            additions: e.additions ?? 0,
            deletions: e.deletions ?? 0,
          });
        }
        if (e.level === "success" || e.level === "error" || e.level === "warn") {
          markUnread(e.task_id);
        }
        toast(e.title, e.body, e.level, e.task_id, { engine, additions, deletions });
        break;
      }
      case "agent_setup_required":
        set({
          agentSetupPrompt: {
            source: e.source,
            title: e.title,
            reason: e.reason,
            capsule_no: e.capsule_no ?? null,
            dispatch_id: e.dispatch_id ?? null,
            installed_unready: e.installed_unready ?? [],
          },
        });
        actions.recordNotification({
          kind: "system",
          statusLabel: "需绑定 Agent",
          tone: "attention",
          title: `需先绑定 Agent · ${e.title}`,
          detail: e.reason,
          targetView: { kind: "settings", pane: "engine", at: Date.now() },
        });
        break;
      case "engine_status":
        set({ engineMessage: e.running ? null : e.message });
        break;
    }
  },
};

async function loadBriefs() {
  try {
    const list = await api.taskBriefs();
    set({ briefs: Object.fromEntries(list.map((b) => [b.task_id, b])) });
  } catch {
    /* 摘要只影响次要信息，失败时保留旧值 */
  }
}

async function loadGitMarks() {
  try {
    if (typeof api.taskGitMarks !== "function") return;
    const marks = await api.taskGitMarks();
    if (marks && typeof marks === "object") set({ gitMarks: marks });
  } catch {
    /* Git 交付标记为只读增强信息，失败时保留旧值 */
  }
}

async function loadDevices() {
  try {
    const [info, sync] = await Promise.all([api.appInfo(), api.syncStatus().catch(() => null)]);
    const osFallback = info.os === "macos" ? "这台 Mac" : info.os === "windows" ? "这台电脑" : "本机";
    const self = resolveLocalDeviceName([sync?.device_name, info.machine_name], info.device_id, osFallback);
    const devices: Record<string, string> = { [info.device_id]: self };
    for (const [id, d] of Object.entries(sync?.devices ?? {})) {
      if (id === info.device_id) continue;
      const remoteName = cleanDeviceName(d.name, id);
      if (remoteName) devices[id] = remoteName;
    }
    set({ devices, deviceId: info.device_id });
  } catch {
    /* 同上 */
  }
}

/** 应用分屏布局并把当前页面对齐到焦点格。 */
function applySplit(ws: SplitWorkspace) {
  const view = viewOfSlot(focusedSlot(ws).content);
  const visibleIds = visibleTaskIds(ws, view);
  set((s) => {
    const unread = { ...s.unread };
    for (const id of visibleIds) delete unread[id];
    return { split: ws, view, unread };
  });
  if (view.kind === "task") markTaskViewed(view.id);
  saveSplit();
  for (const id of visibleIds) {
    const task = state.tasks.find((t) => t.id === id);
    if (!state.details[id] || task?.status === "attention" || state.briefs[id]?.awaiting_confirmation) {
      void actions.loadDetail(id);
    }
  }
}

/** 退回单格；`show` 为真时停留在剩下的窗格，否则保持当前页面。 */
function leaveSplit(solo: SplitSlot | null, show: boolean) {
  const view: View = solo ? viewOfSlot(solo.content) : { kind: "new" };
  set((s) => ({ split: null, soloSlotId: solo?.id ?? s.soloSlotId, view: show ? view : s.view }));
  saveSplit();
}

function dropSplitTasks(gone: (taskId: string) => boolean) {
  if (!state.split || !taskIdsOf(state.split).some(gone)) return;
  const onCanvas = isCanvasView(state.view);
  const { ws, solo } = dropTasks(state.split, gone);
  if (!ws) leaveSplit(solo, onCanvas);
  else if (onCanvas) applySplit(ws);
  else {
    set({ split: ws });
    saveSplit();
  }
}

let splitSpace: string | null = null;
/** 各空间的分屏分别保存；切换空间或启动后首次加载时恢复。 */
function restoreSplit(spaceId: string | null) {
  if (spaceId && spaceId !== splitSpace) {
    splitSpace = spaceId;
    const split = parseSplit(safeStorageGet(splitKey(spaceId)));
    set({ split });
    if (split && isCanvasView(state.view)) applySplit(split);
  }
  // 已删除，或已不属于当前空间的任务不再占用窗格
  const known = new Set(state.tasks.filter((t) => t.space_id === spaceId).map((t) => t.id));
  dropSplitTasks((id) => !known.has(id));
}

function saveSplit() {
  if (!splitSpace) return;
  if (state.split) safeStorageSet(splitKey(splitSpace), serializeSplit(state.split));
  else {
    try { localStorage.removeItem(splitKey(splitSpace)); } catch { /* 忽略受限存储异常 */ }
  }
}

let briefTimer: ReturnType<typeof setTimeout> | undefined;
/** 事件密集时合并刷新。 */
function refreshBriefs() {
  clearTimeout(briefTimer);
  briefTimer = setTimeout(loadBriefs, 150);
}

let pendingRefreshTimer: ReturnType<typeof setTimeout> | undefined;
function scheduleRefreshPendingApprovals() {
  clearTimeout(pendingRefreshTimer);
  pendingRefreshTimer = setTimeout(() => {
    void actions.refreshPendingApprovals();
  }, 150);
}

let gitMarksTimer: ReturnType<typeof setTimeout> | undefined;
function refreshGitMarks() {
  clearTimeout(gitMarksTimer);
  gitMarksTimer = setTimeout(loadGitMarks, 350);
}

function patchDetail(id: string, f: (d: TaskDetail) => TaskDetail) {
  set((s) => (s.details[id] ? { details: { ...s.details, [id]: f(s.details[id]) } } : {}));
}

function patchLive(id: string, f: (l: Live) => Live) {
  set((s) => ({ live: { ...s.live, [id]: f(s.live[id] ?? emptyLive()) } }));
}

type DeltaEvent = Extract<EngineEvent, { type: "delta" }>;
/** 页面不可见时 rAF 会暂停，用定时器兜底，避免后台长输出一直堆积。 */
const DELTA_FALLBACK_MS = 120;
let pendingDeltas: DeltaEvent[] = [];
let deltaFrame = 0;
let deltaTimer: ReturnType<typeof setTimeout> | undefined;

/** 流式增量按帧合并：多个会话同时输出时，每帧只通知一次订阅者。 */
function queueDelta(e: DeltaEvent) {
  pendingDeltas.push(e);
  if (pendingDeltas.length > 1) return;
  deltaFrame = requestAnimationFrame(flushPendingDeltas);
  deltaTimer = setTimeout(flushPendingDeltas, DELTA_FALLBACK_MS);
}

/** 立即应用已收到但尚未渲染的流式增量。 */
export function flushPendingDeltas() {
  if (!pendingDeltas.length) return;
  const batch = pendingDeltas;
  pendingDeltas = [];
  cancelAnimationFrame(deltaFrame);
  clearTimeout(deltaTimer);
  set((s) => {
    const live = { ...s.live };
    for (const e of batch) live[e.task_id] = applyDelta(live[e.task_id] ?? emptyLive(), e);
    return { live };
  });
}

function applyDelta(l: Live, e: DeltaEvent): Live {
  const cur = l.deltas[e.item_id];
  const deltas = { ...l.deltas, [e.item_id]: { kind: e.kind, turnId: e.turn_id, text: (cur?.text ?? "") + e.delta } };
  if (l.progress?.stage === "stopping") return { ...l, deltas };
  const now = Date.now();
  const label = e.kind === "reasoning" ? "正在思考推理…" : "正在输出回复…";
  const progress = l.progress
    ? { ...l.progress, stage: "streaming", label, lastActivityAt: now }
    : { stage: "streaming", label, startedAt: now, lastActivityAt: now, steps: [{ stage: "streaming", label, at: now }] };
  return { ...l, deltas, progress };
}

function markUnread(taskId: string) {
  if (visibleTaskIds(state.split, state.view).includes(taskId) && document.hasFocus()) return;
  if (state.unread[taskId]) return;
  set((s) => ({ unread: { ...s.unread, [taskId]: true } }));
}

export function liveOf(s: State, id: string): Live {
  return s.live[id] ?? EMPTY_LIVE;
}
const EMPTY_LIVE = emptyLive();
