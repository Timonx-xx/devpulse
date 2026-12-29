import type { TeamActivityItem } from "./api";

export type ActivityScope = "mine" | "all";
export type ActivityKindFilter = "all" | "capsule" | "claim" | "intake" | "pool" | "kb";

export const ACTIVITY_KIND_FILTERS: { key: ActivityKindFilter; label: string }[] = [
  { key: "all", label: "全部" },
  { key: "capsule", label: "胶囊交接" },
  { key: "claim", label: "任务认领" },
  { key: "intake", label: "飞书提单" },
  { key: "pool", label: "待认领池" },
  { key: "kb", label: "知识沉淀" },
];

export const DEFAULT_BATCH_SYNC_WINDOW_MS = 10 * 60 * 1000;

export interface ActivityUserHint {
  id?: string | null;
  display_name?: string | null;
}

export interface ActivitySingleEntry {
  type: "single";
  id: string;
  item: TeamActivityItem;
}

export interface ActivityBatchEntry {
  type: "batch";
  id: string;
  kind: string;
  sourceKind: string;
  sourceLabel: string;
  actorName: string;
  projectId: string | null;
  projectName: string | null;
  at: number;
  oldestAt: number;
  items: TeamActivityItem[];
  title: string;
  summary: string;
  badge: string;
}

export type ActivityFeedEntry = ActivitySingleEntry | ActivityBatchEntry;

export interface ActivityFeedView {
  entries: ActivityFeedEntry[];
  visibleEntries: ActivityFeedEntry[];
  hiddenCount: number;
  totalEntries: number;
  totalRawItems: number;
  kindCounts: Record<ActivityKindFilter, number>;
}

/** 副行文案：摘要里已经写明操作者时不再重复人名。 */
export function activityByline(actor: string, summary: string): string {
  const who = actor.trim();
  if (!who) return summary;
  return summary.includes(who) ? summary : [who, summary].filter(Boolean).join(" · ");
}

/** 归一化协作动态条目来源，兼容未升级旧版 Hub（无 source_kind 字段）。 */
export function activitySourceKind(item: TeamActivityItem): string {
  const raw = item.source_kind?.trim();
  if (raw) return raw;
  if (item.kind === "kb") {
    const st = item.status?.trim();
    if (st) return st;
  }
  if (item.actor_id === "feishu-sync" || item.actor_name === "飞书源同步") return "feishu";
  if (item.source_url && /feishu\.cn|larksuite\.com|larkoffice\.com/i.test(item.source_url)) {
    return item.kind === "kb" ? "feishu" : "feishu_record";
  }
  if (item.kind === "intake") return "feishu_record";
  return "manual";
}

/** 判断动态是否与当前成员相关；优先信任服务端计算的 related_to_me，旧版 Hub 按本地字段降级判断。 */
export function isActivityRelatedToMe(item: TeamActivityItem, me?: ActivityUserHint | null): boolean {
  if (typeof item.related_to_me === "boolean") return item.related_to_me;
  if (!me) return false;
  const uid = me.id?.trim();
  if (uid && (item.actor_id === uid || item.from_user === uid || item.to_user === uid)) {
    return true;
  }
  const name = me.display_name?.trim();
  if (!name) return false;
  if (item.actor_name === name) return true;
  if (
    item.summary.startsWith(`${name} `) ||
    item.summary.includes(`指派给 ${name}`) ||
    item.summary.includes(`${name} 已认领`) ||
    item.summary.includes(`${name} 已接收`) ||
    item.summary.includes(`${name} 已完成`) ||
    item.summary.includes(`${name} 已退回`)
  ) {
    return true;
  }
  return false;
}

/** 判断条目是否属于同源批量同步类动态（飞书同步、仓库知识同步、Apifox 同步等）。 */
export function isBatchableSyncActivity(item: TeamActivityItem): boolean {
  const src = activitySourceKind(item);
  if (src.startsWith("feishu") || src === "repo_sync" || src === "apifox") return true;
  if (item.actor_id === "feishu-sync" || item.actor_name === "飞书源同步") return true;
  if (item.kind === "intake") return true;
  return false;
}

function syncSourceLabel(kind: string, src: string): string {
  if (src === "feishu_record") return "飞书多维表";
  if (src === "feishu_mention") return "飞书评论";
  if (src.startsWith("feishu")) return kind === "kb" ? "飞书文档" : "飞书提单";
  if (src === "repo_sync") return "仓库知识";
  if (src === "apifox") return "Apifox 接口";
  return "同源同步";
}

function syncUnitLabel(kind: string): string {
  if (kind === "kb") return "篇词条";
  if (kind === "intake" || kind === "pool") return "条提单";
  return "条动态";
}

function normalizeBatchSource(kind: string, src: string): string {
  if (src === "feishu_record" || src === "feishu_mention") return src;
  if (src.startsWith("feishu")) return kind === "kb" ? "feishu" : "feishu_sync";
  return src;
}

/**
 * 将同源批量同步产生的多条协作动态折叠为可展开的单条聚合记录。
 * 归并键：(kind, normalizedSource, project_id, actor_name)，时间窗口默认 10 分钟内连续批次合并；
 * 单条不折叠，保留原样展示。
 */
export function collapseBatchSyncActivities(
  items: TeamActivityItem[],
  windowMs = DEFAULT_BATCH_SYNC_WINDOW_MS,
): ActivityFeedEntry[] {
  const sorted = [...items].sort((a, b) => b.at - a.at);
  type Bucket = {
    type: "bucket";
    key: string;
    kind: string;
    sourceKind: string;
    actorName: string;
    projectId: string | null;
    projectName: string | null;
    items: TeamActivityItem[];
    lastAt: number;
  };
  const slots: (ActivitySingleEntry | Bucket)[] = [];
  const activeByKey = new Map<string, Bucket>();

  for (const item of sorted) {
    if (!isBatchableSyncActivity(item)) {
      slots.push({ type: "single", id: item.id, item });
      continue;
    }
    const src = activitySourceKind(item);
    const normSrc = normalizeBatchSource(item.kind, src);
    const key = `${item.kind}|${normSrc}|${item.project_id ?? ""}|${item.actor_name}`;
    const existing = activeByKey.get(key);
    if (existing && Math.abs(existing.lastAt - item.at) <= windowMs) {
      existing.items.push(item);
      existing.lastAt = item.at;
    } else {
      const bucket: Bucket = {
        type: "bucket",
        key,
        kind: item.kind,
        sourceKind: src,
        actorName: item.actor_name,
        projectId: item.project_id,
        projectName: item.project_name,
        items: [item],
        lastAt: item.at,
      };
      activeByKey.set(key, bucket);
      slots.push(bucket);
    }
  }

  return slots.map((slot) => {
    if (slot.type === "single") return slot;
    if (slot.items.length === 1) {
      const only = slot.items[0];
      return { type: "single", id: only.id, item: only };
    }
    const newest = slot.items[0];
    const oldest = slot.items[slot.items.length - 1];
    const srcLbl = syncSourceLabel(slot.kind, slot.sourceKind);
    const unit = syncUnitLabel(slot.kind);
    const previewTitles = slot.items
      .slice(0, 2)
      .map((x) => x.title.trim())
      .filter(Boolean)
      .join("、");
    const moreHint = slot.items.length > 2 ? ` 等 ${slot.items.length} ${unit}` : "";
    return {
      type: "batch",
      id: `batch:${slot.key}:${newest.at}:${oldest.at}`,
      kind: slot.kind,
      sourceKind: slot.sourceKind,
      sourceLabel: srcLbl,
      actorName: slot.actorName,
      projectId: slot.projectId,
      projectName: slot.projectName,
      at: newest.at,
      oldestAt: oldest.at,
      items: slot.items,
      title: `${srcLbl}批量同步 · ${slot.items.length} ${unit}`,
      summary: previewTitles ? `包含：${previewTitles}${moreHint}` : `${slot.items.length} ${unit}已同步`,
      badge: `合并 ${slot.items.length} 条`,
    };
  });
}

export function buildActivityFeed(
  items: TeamActivityItem[],
  opts: {
    scope: ActivityScope;
    kind: ActivityKindFilter;
    me?: ActivityUserHint | null;
    defaultLimit: number;
    expanded: boolean;
    windowMs?: number;
  },
): ActivityFeedView {
  const scoped = opts.scope === "mine" ? items.filter((it) => isActivityRelatedToMe(it, opts.me)) : items;
  const kindCounts: Record<ActivityKindFilter, number> = {
    all: scoped.length,
    capsule: 0,
    claim: 0,
    intake: 0,
    pool: 0,
    kb: 0,
  };
  for (const it of scoped) {
    if (it.kind === "capsule" || it.kind === "claim" || it.kind === "intake" || it.kind === "pool" || it.kind === "kb") {
      kindCounts[it.kind] += 1;
    }
  }

  const typed = opts.kind === "all" ? scoped : scoped.filter((it) => it.kind === opts.kind);
  const entries = collapseBatchSyncActivities(typed, opts.windowMs);
  const visibleEntries = opts.expanded ? entries : entries.slice(0, Math.max(1, opts.defaultLimit));
  const hiddenCount = Math.max(0, entries.length - visibleEntries.length);

  return {
    entries,
    visibleEntries,
    hiddenCount,
    totalEntries: entries.length,
    totalRawItems: typed.length,
    kindCounts,
  };
}
