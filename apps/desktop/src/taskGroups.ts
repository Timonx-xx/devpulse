import { useSyncExternalStore } from "react";
import type { ProjectView, Task, TaskBrief, TaskGitMark } from "./api";
import type { Live } from "./store";
import { groupProjects, projectBadges } from "./projects";

export type TaskGroupBy = "status" | "project" | "agent" | "date";

/** 无项目（临时会话、独立任务、项目已移除）的任务所在组。 */
export const NO_PROJECT = "none";

export interface ProjectTaskGroup {
  key: string;
  name: string;
  badges: string[];
  tasks: Task[];
  running: number;
  attention: number;
}

export const isRunning = (t: Task) => t.status === "active" && !t.archived_at;
/** 运行中按创建时间，防止心跳更新让条目来回跳动；其余按最近活跃。 */
export const recency = (t: Task) => (isRunning(t) ? t.created_at : t.last_activity_at);
const rank = (t: Task) => (t.archived_at ? 3 : isRunning(t) ? 0 : t.pinned ? 1 : 2);

/**
 * 按项目归组：同一性沿用 `groupProjects`，本地与团队登记归为一组。
 * `projects` 传全部空间的项目，`spaceId` 只用于取当前空间里的项目名，与概览显示一致。
 */
export function groupTasksByProject(tasks: Task[], projects: ProjectView[], spaceId?: string, newest = true): ProjectTaskGroup[] {
  const meta = new Map<string, Pick<ProjectTaskGroup, "key" | "name" | "badges">>();
  for (const g of groupProjects(projects)) {
    const own = g.members.filter((m) => m.space_id === spaceId);
    // 键取团队项目 ID，不随主项切换（如绑定目录后）变化，折叠状态得以保留
    const key = g.members.find((m) => m.group_id && g.members.some((o) => o.id === m.group_id))?.group_id ?? g.id;
    const item = { key, name: own.length === 1 ? own[0].name : g.name, badges: projectBadges(g) };
    for (const m of g.members) for (const id of [m.id, ...(m.merged_ids ?? [])]) meta.set(id, item);
  }

  return groupTasks(tasks, (t) => (t.project_id && meta.get(t.project_id)) ||
    { key: NO_PROJECT, name: "未关联项目", badges: [] }, true, newest);
}

type GroupLabel = Pick<ProjectTaskGroup, "key" | "name" | "badges">;

function groupTasks(tasks: Task[], label: (t: Task) => GroupLabel, project: boolean, newest: boolean) {
  const groups = new Map<string, ProjectTaskGroup>();
  for (const t of tasks) {
    const m = label(t);
    let g = groups.get(m.key);
    if (!g) groups.set(m.key, (g = { ...m, tasks: [], running: 0, attention: 0 }));
    g.tasks.push(t);
    if (isRunning(t)) g.running++;
    if (t.status === "attention" && !t.archived_at) g.attention++;
  }

  const direction = newest ? -1 : 1;
  const time = project ? recency : (t: Task) => t.last_activity_at;
  for (const g of groups.values()) g.tasks.sort((a, b) =>
    (project && rank(a) - rank(b)) || direction * (time(a) - time(b)));
  const edge = (g: ProjectTaskGroup) => (newest ? Math.max : Math.min)(...g.tasks.map(time));
  return [...groups.values()].sort((a, b) =>
    Number(a.key === NO_PROJECT) - Number(b.key === NO_PROJECT) ||
    (project && Number(b.running > 0) - Number(a.running > 0)) ||
    direction * (edge(a) - edge(b)));
}

export function groupByActivity(tasks: Task[], newest: boolean, agent?: (t: Task) => string) {
  const date = new Intl.DateTimeFormat("zh-CN", { year: "numeric", month: "long", day: "numeric" });
  return groupTasks(tasks, (t) => {
    const name = agent ? agent(t) : date.format(t.last_activity_at);
    return { key: (agent ? "agent:" : "date:") + name, name, badges: [] };
  }, false, newest);
}

export function needsConfirmation(t: Task, b?: TaskBrief) {
  return !t.archived_at && t.status === "attention" && b?.turn_status !== "failed" &&
    (b?.turn_status === "waiting_input" || b?.awaiting_confirmation === true);
}

export function taskSignal(t: Task, b?: TaskBrief, live?: Live | null) {
  if (t.archived_at || t.status === "done" || t.status === "stopped") return null;
  if (live?.progress?.stage === "stopping") return "终止中";
  if (b?.engine?.startsWith("bot:") && b.turn_status==="queued") return "待唤醒";
  if (b?.engine?.startsWith("bot:") && b.turn_status==="waiting_input") return "等待回答";
  if (b?.turn_status === "failed") return "执行失败";
  if (b?.turn_status === "waiting_input" || (b?.turn_status === "running" && needsConfirmation(t, b))) return "等待审批";
  return t.status === "attention" ? "待处理" : "运行中";
}

export type SidebarGitBadge = "pushed" | "merged";

/**
 * 复刻 Hermesh `sessionGitMark` 语义：
 * 仅当任务没有更高优先级的等待/失败/运行/未读信号时，为已推送或已合并的任务展示侧栏 Git 图标；
 * 未提交改动（dirty）与本地未推提交（unpushed）属于进行中的中间态，在悬停卡片详细展示，不在侧栏喧宾夺主。
 * 已归档任务保留交付标记（样式淡化展示）。
 */
export function sidebarGitMark(
  signal: string | null,
  unread: boolean,
  mark?: TaskGitMark | null,
): SidebarGitBadge | null {
  if (signal || unread) return null;
  if (mark?.state === "merged") return "merged";
  if (mark?.state === "pushed") return "pushed";
  return null;
}

export type CollapsedGroupMark = "waiting" | "failed" | "unread";

/**
 * 复刻 Hermesh `treeMark` 语义：折叠分组的最高优先级静态标记。
 * 优先级：等待确认 / 待处理（橙） > 执行失败（红） > 刚完成未读（蓝，且组内无运行中任务时）。
 */
export function collapsedGroupMark(
  tasks: Task[],
  briefs: Record<string, TaskBrief>,
  unread: Record<string, boolean>,
  liveMap?: Record<string, Live>,
): { kind: CollapsedGroupMark; count: number; label: string } | null {
  let waiting = 0;
  let failed = 0;
  let unreadCount = 0;
  let hasRunning = false;
  for (const t of tasks) {
    if (t.archived_at) continue;
    const sig = taskSignal(t, briefs[t.id], liveMap?.[t.id]);
    if (sig === "等待审批" || sig === "待处理" || sig === "终止中") waiting++;
    else if (sig === "执行失败") failed++;
    else if (sig === "运行中") hasRunning = true;
    else if (unread[t.id]) unreadCount++;
  }
  if (waiting > 0) return { kind: "waiting", count: waiting, label: `${waiting} 个待处理` };
  if (failed > 0) return { kind: "failed", count: failed, label: `${failed} 个执行失败` };
  if (!hasRunning && unreadCount > 0) return { kind: "unread", count: unreadCount, label: `${unreadCount} 个刚完成未查看` };
  return null;
}

/* ---------- 分组方式与折叠状态（本机记住） ---------- */
const BY_KEY = "dp.taskGroupBy";
const FOLD_KEY = "dp.taskGroupsCollapsed";

interface Prefs { newest: boolean; metadata: boolean; by: TaskGroupBy; collapsed: ReadonlySet<string> }

function load(): Prefs {
  let by: TaskGroupBy = "status";
  let newest = true, metadata = true;
  let collapsed: string[] = [];
  try {
    const saved = localStorage.getItem(BY_KEY);
    if (saved === "project" || saved === "agent" || saved === "date") by = saved;
    newest = localStorage.getItem("dp.taskNewest") !== "false";
    metadata = localStorage.getItem("dp.taskMetadata") !== "false";
    const raw: unknown = JSON.parse(localStorage.getItem(FOLD_KEY) ?? "[]");
    if (Array.isArray(raw)) collapsed = raw.filter((x) => typeof x === "string");
  } catch { /* 存储受限或内容损坏时用默认值 */ }
  return { by, newest, metadata, collapsed: new Set(collapsed) };
}
function save(key: string, value: string) {
  try { localStorage.setItem(key, value); } catch { /* 忽略 */ }
}

let prefs = load();
const subs = new Set<() => void>();
function set(p: Partial<Prefs>) {
  prefs = { ...prefs, ...p };
  subs.forEach((f) => f());
}

export function useTaskGroupPrefs(): Prefs {
  return useSyncExternalStore((cb) => (subs.add(cb), () => subs.delete(cb)), () => prefs);
}

export const taskGroupPrefs = {
  setNewest(newest: boolean) {
    save("dp.taskNewest", String(newest));
    set({ newest });
  },
  setMetadata(metadata: boolean) {
    save("dp.taskMetadata", String(metadata));
    set({ metadata });
  },
  setBy(by: TaskGroupBy) {
    save(BY_KEY, by);
    set({ by });
  },
  toggle(key: string) {
    const collapsed = new Set(prefs.collapsed);
    if (!collapsed.delete(key)) collapsed.add(key);
    save(FOLD_KEY, JSON.stringify([...collapsed]));
    set({ collapsed });
  },
};
