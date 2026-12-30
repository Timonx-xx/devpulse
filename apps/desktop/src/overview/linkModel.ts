import type { HubSpaceState, ProjectView, Space, Task, TaskBrief, TaskSource } from "../api";
import { needsConfirmation } from "../taskGroups";
import { sourceCaption, sourceOf } from "../taskSource";
import { formatDeviceName } from "../deviceName";

type Briefs = Record<string, TaskBrief>;

/** 链路图筛选：某个空间下的项目，或该空间里没有关联项目的任务。 */
export type Pick = { spaceId: string; id: string } | null;

/** 临时会话与未关联项目的任务没有项目 ID，用固定键归组。 */
export const SCRATCH = "scratch";
export const NO_PROJECT = "none";

export type LinkState = "" | "running" | "waiting";
export interface LinkCounts { running: number; waiting: number; label: string }

export interface OriginNode { key: string; source: TaskSource | null; name: string; caption: string; counts: LinkCounts; edge: LinkState }
export interface SpaceNode { id: string; name: string; team: boolean; current: boolean; offline: boolean; failed: number; counts: LinkCounts; edge: LinkState }
export interface ProjectNode {
  key: string; spaceId: string; id: string; name: string; project: boolean; spaceName: string | null;
  lastAt: number | null; engines: string[]; counts: LinkCounts; edge: LinkState; picked: boolean;
}
/** 执行设备。只有本机能确定在线；其他设备只知道最近一次同步时间。 */
export interface DeviceNode { id: string; name: string; local: boolean; syncedAt: number | null; counts: LinkCounts; edge: LinkState }
/** 两列节点间的连线。off 为中心离线，或对端设备没有正在进行的任务、在线状态未知。 */
export interface Link { from: string; to: string; state: LinkState; off: boolean }
/** 收起的节点只汇总数量，待确认与运行中不能被藏起来。 */
export interface Column<T> { shown: T[]; hidden: number; hiddenCounts: LinkCounts; expandable: boolean }
export interface LinkGraph {
  counts: LinkCounts; liveSpaces: number; multi: boolean;
  origins: Column<OriginNode>; spaces: Column<SpaceNode>; devices: Column<DeviceNode>; projects: Column<ProjectNode>;
  /** 发起方 → 中心 → 设备 → 项目 */
  links: { origin: Link[]; center: Link[]; project: Link[] };
}

export const COLUMN_SLOTS = 4;

export function linkCounts(tasks: Task[], briefs: Briefs): LinkCounts {
  const running = tasks.filter((t) => !t.archived_at && t.status === "active").length;
  const waiting = tasks.filter((t) => needsConfirmation(t, briefs[t.id])).length;
  return { running, waiting, label: [running && `${running} 运行中`, waiting && `${waiting} 待确认`].filter(Boolean).join(" · ") || "空闲" };
}

/** 正在运行或等待确认，需要跨空间提示的任务。 */
export const isLive = (t: Task, b?: TaskBrief) => !t.archived_at && (t.status === "active" || needsConfirmation(t, b));

const stateOf = (c: LinkCounts): LinkState => (c.waiting ? "waiting" : c.running ? "running" : "");
const urgency = (c: LinkCounts) => (c.waiting ? 2 : c.running ? 1 : 0);

export type ProjectIndex = ReadonlyMap<string, ProjectView>;

/** 项目 ID（含已合并进来的旧 ID）到现行项目。 */
export function indexProjects(projects: ProjectView[]): ProjectIndex {
  const index = new Map<string, ProjectView>();
  for (const p of projects) for (const id of p.merged_ids ?? []) index.set(id, p);
  for (const p of projects) index.set(p.id, p);
  return index;
}

/** 任务归到哪个项目节点。 */
export function bucketOf(t: Task, index: ProjectIndex): string {
  if (t.scratch) return SCRATCH;
  return (t.project_id && index.get(t.project_id)?.id) || NO_PROJECT;
}

export const bucketName = (id: string, index: ProjectIndex) => index.get(id)?.name ?? (id === SCRATCH ? "临时会话" : "独立任务");

/** 可见空间：个人空间在前，团队沿用侧栏切换器的顺序。 */
export function orderedSpaces(spaces: Space[], hubSpaces: HubSpaceState[]) {
  const local = spaces.find((s) => s.kind === "local");
  return [
    ...(local ? [{ id: local.id, name: "个人空间", team: false, offline: false, me: null as string | null }] : []),
    ...hubSpaces.map((h) => ({ id: h.space_id, name: h.name, team: true, offline: !h.connected, me: (h.user?.display_name as string | undefined) ?? null })),
  ];
}

/** 每列最多 `COLUMN_SLOTS` 个位置；放不下时最后一个位置留给「还有 N 个」。 */
function fit<T extends { counts: LinkCounts }>(ranked: T[], expanded: boolean, order: (a: T, b: T) => number): Column<T> {
  const over = ranked.length > COLUMN_SLOTS;
  const shown = over && !expanded ? ranked.slice(0, COLUMN_SLOTS - 1) : ranked;
  const rest = ranked.slice(shown.length);
  const running = rest.reduce((n, x) => n + x.counts.running, 0);
  const waiting = rest.reduce((n, x) => n + x.counts.waiting, 0);
  return {
    shown: [...shown].sort(order), hidden: rest.length, expandable: over,
    hiddenCounts: { running, waiting, label: [running && `${running} 运行中`, waiting && `${waiting} 待确认`].filter(Boolean).join(" · ") },
  };
}

export function buildLinkGraph({ tasks: all, briefs, projects, spaces, hubSpaces, activeSpaceId, devices, syncDevices = {}, localId, pick, expanded }: {
  tasks: Task[]; briefs: Briefs; projects: ProjectView[]; spaces: Space[]; hubSpaces: HubSpaceState[]; activeSpaceId: string | null;
  devices: Record<string, string>; localId: string | null; pick: Pick; expanded: { origins?: boolean; spaces?: boolean; devices?: boolean; projects?: boolean };
  /** 多设备同步里的设备，未启用时为空。 */
  syncDevices?: Record<string, { name: string; last_push_at: number }>;
}): LinkGraph {
  const list = orderedSpaces(spaces, hubSpaces);
  const rank = new Map(list.map((s, i) => [s.id, i]));
  const spaceOf = new Map(list.map((s) => [s.id, s]));
  const tasks = all.filter((t) => !t.archived_at && rank.has(t.space_id));
  const known = indexProjects(projects);
  const live = tasks.filter((t) => isLive(t, briefs[t.id]));
  const multi = list.length > 1;
  const picked = (t: Task) => !pick || (t.space_id === pick.spaceId && bucketOf(t, known) === pick.id);
  // 筛选只改变连线与数量，不改变节点、顺序和位置。
  const edgeOf = (ts: Task[]) => stateOf(linkCounts(ts.filter(picked), briefs));

  // 发起方：当前空间的全部任务，加上其他空间正在进行的任务；本人跨空间合并为一个节点。
  const origins = new Map<string, { source: TaskSource | null; name: string; caption: string; tasks: Task[] }>();
  origins.set("me", { source: null, name: "我", caption: "桌面端", tasks: [] });
  for (const t of tasks) {
    const b = briefs[t.id];
    if (t.space_id !== activeSpaceId && !isLive(t, b)) continue;
    const source = sourceOf(t, b?.source);
    const space = spaceOf.get(t.space_id)!;
    const device = b?.exec_device;
    const person = source?.name?.trim();
    const mine = !source || (source.kind === "desktop" && (!space.team || !device || device === localId || (!!space.me && person === space.me)));
    // 没有来源记录的历史任务无法判断发起人，不计入任何发起方；进行中的归到本人，避免图上缺一段。
    if (!source && !isLive(t, b)) continue;
    const named = person && person !== "我" ? person : "";
    const key = mine ? "me" : JSON.stringify([source!.kind, source!.group, named || (source!.kind === "desktop" ? device : "")]);
    if (!origins.has(key)) origins.set(key, {
      source: source!, tasks: [],
      name: named || (source!.kind === "feishu" ? "飞书成员" : source!.kind === "desktop" ? formatDeviceName(devices[device!], { id: device, fallback: "团队成员" }) : person || "未记录发起人"),
      caption: source!.kind === "desktop" ? "在自己电脑上发起" : sourceCaption(source!),
    });
    origins.get(key)!.tasks.push(t);
  }
  const originNodes: OriginNode[] = [...origins].map(([key, o]) => ({
    key, source: o.source, name: o.name, caption: o.caption, counts: linkCounts(o.tasks, briefs), edge: edgeOf(o.tasks),
  }));
  const [self, ...others] = originNodes;
  const rankedOrigins = [self, ...others.sort((a, b) => urgency(b.counts) - urgency(a.counts))];

  // 执行设备：本机始终在；其他设备来自多设备同步，或正有任务在上面执行。
  const here = localId ?? "local";
  const deviceOf = (t: Task) => briefs[t.id]?.exec_device || here;
  const deviceIds = new Set([here, ...Object.keys(syncDevices), ...live.map(deviceOf)]);
  const deviceNodes: DeviceNode[] = [...deviceIds].map((id) => {
    const on = live.filter((t) => deviceOf(t) === id);
    const local = id === here;
    return {
      id, local, name: formatDeviceName(devices[id] ?? syncDevices[id]?.name, { id, isLocal: local }),
      syncedAt: local ? null : syncDevices[id]?.last_push_at || null, counts: linkCounts(on, briefs), edge: edgeOf(on),
    };
  });
  const rankedDevices = [deviceNodes[0], ...deviceNodes.slice(1).sort((a, b) => urgency(b.counts) - urgency(a.counts) || (b.syncedAt ?? 0) - (a.syncedAt ?? 0))];

  // 空间
  const spaceNodes: SpaceNode[] = list.map((s) => {
    const own = tasks.filter((t) => t.space_id === s.id);
    return {
      id: s.id, name: s.name, team: s.team, current: s.id === activeSpaceId, offline: s.offline,
      failed: own.filter((t) => t.status === "attention" && !needsConfirmation(t, briefs[t.id])).length,
      counts: linkCounts(own, briefs), edge: edgeOf(own),
    };
  });
  const rankedSpaces = [...spaceNodes].sort((a, b) => Number(b.current) - Number(a.current) || urgency(b.counts) - urgency(a.counts));

  // 项目：其他空间只在有进行中任务时出现；当前空间补上最近使用的项目。
  const buckets = new Map<string, { spaceId: string; id: string; tasks: Task[] }>();
  const bucket = (spaceId: string, id: string) => {
    const key = `${spaceId}/${id}`;
    if (!buckets.has(key)) buckets.set(key, { spaceId, id, tasks: [] });
    return buckets.get(key)!;
  };
  for (const p of projects) if (p.space_id === activeSpaceId) bucket(p.space_id, p.id);
  for (const t of live) bucket(t.space_id, bucketOf(t, known));
  for (const t of tasks) buckets.get(`${t.space_id}/${bucketOf(t, known)}`)?.tasks.push(t);
  const projectNodes: ProjectNode[] = [...buckets].map(([key, b]) => {
    const active = b.tasks.filter((t) => isLive(t, briefs[t.id]));
    return {
      key, spaceId: b.spaceId, id: b.id, project: known.has(b.id), spaceName: null,
      name: bucketName(b.id, known),
      lastAt: b.tasks.length ? Math.max(...b.tasks.map((t) => t.last_activity_at)) : null,
      engines: [...new Set(active.map((t) => briefs[t.id]?.engine).filter((e): e is string => !!e))].slice(0, 3),
      counts: linkCounts(b.tasks, briefs), edge: edgeOf(b.tasks), picked: pick?.spaceId === b.spaceId && pick.id === b.id,
    };
  });
  const byUrgency = (a: ProjectNode, b: ProjectNode) => urgency(b.counts) - urgency(a.counts) || (b.lastAt ?? 0) - (a.lastAt ?? 0);
  const ranked = [...projectNodes].sort(byUrgency);
  // 每个有进行中任务的空间先占一个位置，避免被某一个繁忙空间挤掉。
  const lead = new Set<ProjectNode>();
  const led = new Set<string>();
  for (const p of ranked) if (urgency(p.counts) && !led.has(p.spaceId)) { led.add(p.spaceId); lead.add(p); }
  const rankedProjects = [...lead, ...ranked.filter((p) => !lead.has(p))];
  const projectsCol = fit(rankedProjects, !!expanded.projects, (a, b) => rank.get(a.spaceId)! - rank.get(b.spaceId)! || byUrgency(a, b));
  const seen = new Map<string, number>();
  for (const p of projectsCol.shown) seen.set(p.name, (seen.get(p.name) ?? 0) + 1);
  for (const p of projectsCol.shown) if (multi && seen.get(p.name)! > 1) p.spaceName = spaceOf.get(p.spaceId)!.name;

  // 连线：没有进行中任务时只画默认去向（当前空间、本机），有任务时按任务的真实去向补齐。
  const home = activeSpaceId && rank.has(activeSpaceId) ? activeSpaceId : list[0]?.id ?? "";
  const connect = (ts: Task[], from: (t: Task) => string, to: (t: Task) => string, base: [string, string][], off: (from: string, to: string) => boolean): Link[] => {
    const by = new Map<string, { from: string; to: string; tasks: Task[] }>();
    const at = (a: string, b: string) => { const k = JSON.stringify([a, b]); if (!by.has(k)) by.set(k, { from: a, to: b, tasks: [] }); return by.get(k)!; };
    for (const [a, b] of base) at(a, b);
    for (const t of ts) at(from(t), to(t)).tasks.push(t);
    return [...by.values()].map((l) => ({ from: l.from, to: l.to, state: edgeOf(l.tasks), off: off(l.from, l.to) }));
  };
  const cut = (id: string) => !!spaceOf.get(id)?.offline;
  const away = new Set(deviceNodes.filter((d) => !d.local && !d.counts.running && !d.counts.waiting).map((d) => d.id));
  const personal = list.find((s) => !s.team)?.id ?? home;
  const links = {
    origin: [...origins].flatMap(([key, o]) => {
      const on = o.tasks.filter((t) => isLive(t, briefs[t.id]));
      return connect(on, () => key, (t) => t.space_id, on.length ? [] : [[key, home]], (_, to) => cut(to));
    }),
    center: connect(live, (t) => t.space_id, deviceOf, [
      ...list.map((s): [string, string] => [s.id, here]), ...[...away].map((d): [string, string] => [personal, d]),
    ], (from, to) => cut(from) || away.has(to)),
    project: projectNodes.flatMap((p) => {
      const on = buckets.get(p.key)!.tasks.filter((t) => isLive(t, briefs[t.id]));
      return connect(on, deviceOf, () => p.key, on.length ? [] : [[here, p.key]], () => false);
    }),
  };

  return {
    links, devices: fit(rankedDevices, !!expanded.devices, (a, b) => rankedDevices.indexOf(a) - rankedDevices.indexOf(b)),
    counts: linkCounts(tasks.filter(picked), briefs), multi, liveSpaces: new Set(live.map((t) => t.space_id)).size,
    origins: fit(rankedOrigins, !!expanded.origins, (a, b) => rankedOrigins.indexOf(a) - rankedOrigins.indexOf(b)),
    spaces: fit(rankedSpaces, !!expanded.spaces, (a, b) => rank.get(a.id)! - rank.get(b.id)!),
    projects: projectsCol,
  };
}
