import { acceptanceStatus } from "./acceptance";
import type { DiffLineTotals, ProjectView, Task, TaskBrief } from "./api";
import type { View } from "./store";

export type NotificationTone = "done" | "attention" | "failed" | "info" | "stopped";
export type NotificationSourceKind = "task" | "feishu" | "team" | "system";
export type TimeGroupKey = "today" | "yesterday" | "week" | "earlier";

export interface LiveNotificationRecord {
  id: string;
  kind: NotificationSourceKind;
  spaceId?: string | null;
  taskId?: string;
  engine?: string | null;
  statusLabel: string;
  tone: NotificationTone;
  title: string;
  detail?: string;
  additions?: number | null;
  deletions?: number | null;
  at: number;
  targetView?: View;
}

export interface NotificationItem {
  id: string;
  kind: NotificationSourceKind;
  taskId?: string;
  engine?: string | null;
  statusLabel: string;
  tone: NotificationTone;
  additions: number | null;
  deletions: number | null;
  title: string;
  detail?: string;
  projectName?: string;
  at: number;
  unread: boolean;
  targetView?: View;
}

export interface NotificationTimeGroup {
  key: TimeGroupKey;
  label: string;
  items: NotificationItem[];
  unreadCount: number;
}

const TIME_GROUP_META: { key: TimeGroupKey; label: string }[] = [
  { key: "today", label: "今天" },
  { key: "yesterday", label: "昨天" },
  { key: "week", label: "近 7 天" },
  { key: "earlier", label: "更早" },
];

export function hasVisibleDiff(additions?: number | null, deletions?: number | null): boolean {
  return (additions ?? 0) > 0 || (deletions ?? 0) > 0;
}

export function resolveTaskNotificationStatus(
  task: Task,
  brief?: TaskBrief,
): { label: string; tone: NotificationTone; detail?: string } {
  const checked = acceptanceStatus(brief?.acceptance, task.status);
  if (task.status === "done") {
    return { label: checked?.label ?? "已完成", tone: checked?.tone === "warn" ? "attention" : "done" };
  }
  if (task.status === "stopped") {
    return { label: "已停止", tone: "stopped" };
  }
  if (brief?.turn_status === "failed") {
    return {
      label: "执行失败",
      tone: "failed",
      detail: brief.failure_message?.trim() || undefined,
    };
  }
  if (brief?.turn_status === "waiting_input") {
    return { label: "等待审批", tone: "attention" };
  }
  if (brief?.turn_status === "completed" && brief?.awaiting_confirmation) {
    return { label: "分析完成", tone: "info" };
  }
  if (brief?.turn_status === "interrupted" && brief?.awaiting_confirmation) {
    return { label: "已暂停", tone: "attention" };
  }
  return { label: checked?.label ?? "待处理", tone: "attention" };
}

export function buildNotificationItems(input: {
  tasks: Task[];
  briefs: Record<string, TaskBrief>;
  diffTotals?: Record<string, DiffLineTotals>;
  projects?: ProjectView[];
  unreadTasks?: Record<string, boolean>;
  liveRecords?: LiveNotificationRecord[];
  readWatermarkAt?: number;
  readIds?: ReadonlySet<string>;
  activeSpaceId?: string | null;
}): NotificationItem[] {
  const {
    tasks,
    briefs,
    diffTotals = {},
    projects = [],
    unreadTasks = {},
    liveRecords = [],
    readWatermarkAt = 0,
    readIds = new Set<string>(),
    activeSpaceId = null,
  } = input;

  const projectMap = new Map<string, string>();
  for (const p of projects) {
    projectMap.set(p.id, p.name);
    for (const mid of p.merged_ids ?? []) projectMap.set(mid, p.name);
  }

  const out: NotificationItem[] = [];
  const coveredTaskIds = new Set<string>();

  for (const task of tasks) {
    if (task.archived_at) {
      // 归档后连同此前弹出过的提醒一起收起
      coveredTaskIds.add(task.id);
      continue;
    }
    if (task.status === "active") continue;
    const brief = briefs[task.id];
    const at = brief?.ended_at || task.last_activity_at || task.updated_at || task.created_at;
    const status = resolveTaskNotificationStatus(task, brief);
    const liveDiff = diffTotals[task.id];
    const additions = liveDiff?.additions ?? brief?.additions ?? null;
    const deletions = liveDiff?.deletions ?? brief?.deletions ?? null;
    const id = `task:${task.id}`;
    const readKey = `${id}:${at}`;
    const unread = Boolean(unreadTasks[task.id]) && !readIds.has(readKey);
    const projectName = task.scratch
      ? "临时会话"
      : task.project_id
        ? projectMap.get(task.project_id)
        : undefined;

    coveredTaskIds.add(task.id);
    out.push({
      id,
      kind: "task",
      taskId: task.id,
      engine: brief?.engine ?? null,
      statusLabel: status.label,
      tone: status.tone,
      additions,
      deletions,
      title: task.title,
      detail: status.detail,
      projectName,
      at,
      unread,
      targetView: { kind: "task", id: task.id },
    });
  }

  for (const rec of liveRecords) {
    if (rec.taskId && coveredTaskIds.has(rec.taskId)) continue;
    if (activeSpaceId && rec.spaceId && rec.spaceId !== activeSpaceId) continue;
    const unread = rec.at > readWatermarkAt && !readIds.has(rec.id);
    out.push({
      id: rec.id,
      kind: rec.kind,
      taskId: rec.taskId,
      engine: rec.engine ?? null,
      statusLabel: rec.statusLabel,
      tone: rec.tone,
      additions: rec.additions ?? null,
      deletions: rec.deletions ?? null,
      title: rec.title,
      detail: rec.detail,
      at: rec.at,
      unread,
      targetView: rec.targetView,
    });
  }

  out.sort((a, b) => b.at - a.at || (a.id < b.id ? 1 : -1));
  return out;
}

export function timeGroupKeyOf(at: number, now = Date.now()): TimeGroupKey {
  const cur = new Date(now);
  const todayStart = new Date(cur.getFullYear(), cur.getMonth(), cur.getDate()).getTime();
  if (at >= todayStart) return "today";
  const yesterdayStart = new Date(cur.getFullYear(), cur.getMonth(), cur.getDate() - 1).getTime();
  if (at >= yesterdayStart) return "yesterday";
  const weekStart = new Date(cur.getFullYear(), cur.getMonth(), cur.getDate() - 6).getTime();
  if (at >= weekStart) return "week";
  return "earlier";
}

export function groupNotificationsByTime(
  items: NotificationItem[],
  now = Date.now(),
): NotificationTimeGroup[] {
  const buckets = new Map<TimeGroupKey, NotificationItem[]>();
  for (const item of items) {
    const key = timeGroupKeyOf(item.at, now);
    const list = buckets.get(key);
    if (list) list.push(item);
    else buckets.set(key, [item]);
  }
  const groups: NotificationTimeGroup[] = [];
  for (const meta of TIME_GROUP_META) {
    const list = buckets.get(meta.key);
    if (!list || list.length === 0) continue;
    groups.push({
      key: meta.key,
      label: meta.label,
      items: list,
      unreadCount: list.reduce((n, it) => n + (it.unread ? 1 : 0), 0),
    });
  }
  return groups;
}

/** 默认展开首组（通常为「今天」）以及所有含未读通知的分组，其余旧分组默认折叠按需展开。 */
export function defaultExpandedTimeGroups(groups: NotificationTimeGroup[]): Set<TimeGroupKey> {
  const open = new Set<TimeGroupKey>();
  groups.forEach((g, idx) => {
    if (idx === 0 || g.unreadCount > 0) open.add(g.key);
  });
  return open;
}

/** 通知行右侧时间戳：1 小时内相对时间，今日内显示 HH:mm，昨日显示「昨天 HH:mm」，更早显示日期。 */
export function formatNotificationTime(at: number, now = Date.now()): string {
  const diff = now - at;
  if (diff < 60_000) return "刚刚";
  if (diff < 3_600_000) return `${Math.max(1, Math.floor(diff / 60_000))} 分钟前`;
  const cur = new Date(now);
  const d = new Date(at);
  const hhmm = `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  const todayStart = new Date(cur.getFullYear(), cur.getMonth(), cur.getDate()).getTime();
  if (at >= todayStart) return hhmm;
  const yesterdayStart = new Date(cur.getFullYear(), cur.getMonth(), cur.getDate() - 1).getTime();
  if (at >= yesterdayStart) return `昨天 ${hhmm}`;
  const days = Math.floor((todayStart - new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime()) / 86_400_000);
  if (days < 7) return `${days} 天前`;
  const yearPrefix = d.getFullYear() === cur.getFullYear() ? "" : `${d.getFullYear()}年`;
  return `${yearPrefix}${d.getMonth() + 1}月${d.getDate()}日`;
}
