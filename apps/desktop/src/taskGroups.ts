import { useSyncExternalStore } from "react";
import type { ProjectView, Task } from "./api";
import { groupProjects, projectBadges } from "./projects";

export type TaskGroupBy = "status" | "project";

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
const recency = (t: Task) => (isRunning(t) ? t.created_at : t.last_activity_at);
const rank = (t: Task) => (t.archived_at ? 3 : isRunning(t) ? 0 : t.pinned ? 1 : 2);

/**
 * 按项目归组：同一性沿用 `groupProjects`，本地与团队登记归为一组。
 * `projects` 传全部空间的项目，`spaceId` 只用于取当前空间里的项目名，与概览显示一致。
 */
export function groupTasksByProject(tasks: Task[], projects: ProjectView[], spaceId?: string): ProjectTaskGroup[] {
  const meta = new Map<string, Pick<ProjectTaskGroup, "key" | "name" | "badges">>();
  for (const g of groupProjects(projects)) {
    const own = g.members.filter((m) => m.space_id === spaceId);
    // 键取团队项目 ID，不随主项切换（如绑定目录后）变化，折叠状态得以保留
    const key = g.members.find((m) => m.group_id && g.members.some((o) => o.id === m.group_id))?.group_id ?? g.id;
    const item = { key, name: own.length === 1 ? own[0].name : g.name, badges: projectBadges(g) };
    for (const m of g.members) for (const id of [m.id, ...(m.merged_ids ?? [])]) meta.set(id, item);
  }

  const groups = new Map<string, ProjectTaskGroup>();
  for (const t of tasks) {
    const m = (t.project_id && meta.get(t.project_id)) || { key: NO_PROJECT, name: "未关联项目", badges: [] };
    let g = groups.get(m.key);
    if (!g) groups.set(m.key, (g = { ...m, tasks: [], running: 0, attention: 0 }));
    g.tasks.push(t);
    if (isRunning(t)) g.running++;
    if (t.status === "attention" && !t.archived_at) g.attention++;
  }

  const latest = (g: ProjectTaskGroup) => Math.max(...g.tasks.map(recency));
  for (const g of groups.values()) g.tasks.sort((a, b) => rank(a) - rank(b) || recency(b) - recency(a));
  return [...groups.values()].sort(
    (a, b) =>
      Number(a.key === NO_PROJECT) - Number(b.key === NO_PROJECT) ||
      Number(b.running > 0) - Number(a.running > 0) ||
      latest(b) - latest(a),
  );
}

/* ---------- 分组方式与折叠状态（本机记住） ---------- */
const BY_KEY = "dp.taskGroupBy";
const FOLD_KEY = "dp.taskGroupsCollapsed";

interface Prefs { by: TaskGroupBy; collapsed: ReadonlySet<string> }

function load(): Prefs {
  let by: TaskGroupBy = "status";
  let collapsed: string[] = [];
  try {
    if (localStorage.getItem(BY_KEY) === "project") by = "project";
    const raw: unknown = JSON.parse(localStorage.getItem(FOLD_KEY) ?? "[]");
    if (Array.isArray(raw)) collapsed = raw.filter((x) => typeof x === "string");
  } catch { /* 存储受限或内容损坏时用默认值 */ }
  return { by, collapsed: new Set(collapsed) };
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
