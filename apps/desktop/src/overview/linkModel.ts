import type { HubSpaceState, RelayBrief, ProjectView, Space, Task, TaskBrief, TaskSource } from "../api";
import { needsConfirmation } from "../taskGroups";
import { sourceCaption, sourceOf } from "../taskSource";
import { formatDeviceName } from "../deviceName";
import { isStopped } from "../relayTrack";

type Briefs = Record<string, TaskBrief>;

/** 链路图筛选：整个空间（id 为 null）、空间下的项目，或该空间里没有关联项目的任务。 */
export type Pick = { spaceId: string; id: string | null } | null;

/** 临时会话与未关联项目的任务没有项目 ID，用固定键归组。 */
export const SCRATCH = "scratch";
export const NO_PROJECT = "none";

export type LinkState = "" | "running" | "waiting";
export interface LinkCounts { running: number; waiting: number; label: string }

export interface OriginNode { key: string; source: TaskSource | null; name: string; caption: string; counts: LinkCounts }
/** 执行设备。只有本机能确定在线；其他设备只知道最近一次同步时间。 */
export interface DeviceNode { id: string; name: string; local: boolean; syncedAt: number | null; spaces: number; counts: LinkCounts }
export interface ProjectNode { id: string; name: string; project: boolean; lastAt: number | null; engines: string[]; counts: LinkCounts; picked: boolean; /** 最该关注的一条接力；blocked 为其中有操作待审批 */ relay: { brief: RelayBrief; blocked: boolean } | null }
export interface SpaceNode {
  id: string; name: string; team: boolean; current: boolean; offline: boolean; failed: number; counts: LinkCounts; picked: boolean;
  /** 空间在整体顺序里的位置，用来取固定的文件夹颜色。 */
  tone: number; total: number; projects: Column<ProjectNode>;
}
/** 两个节点间的连线，两端为节点键。off 为中心离线，或对端设备没有正在进行的任务、在线状态未知；lit 为 false 表示被筛选熄灭。 */
export interface Wire { from: string; to: string; state: LinkState; off: boolean; lit: boolean; /** 有接力在跑，或这条线上只剩停下的接力 */ relay: LinkState }
/** 收起的节点只汇总数量，待确认与运行中不能被藏起来。 */
export interface Column<T> { shown: T[]; hidden: number; hiddenCounts: LinkCounts; expandable: boolean }
export interface LinkGraph {
  counts: LinkCounts; origins: Column<OriginNode>; devices: Column<DeviceNode>; spaces: Column<SpaceNode>;
  /** 发起方 → 设备 → 空间 → 项目桶 */
  wires: Wire[];
  totals: { devices: number; spaces: number; projects: number };
}

/** 节点键：连线两端与 DOM 上的 data-node 用同一套。收起的节点统一接到该列的「还有 N 个」。 */
export const nodeKey = (kind: "o" | "d" | "s" | "p", id: string) => `${kind}:${id}`;
export const MORE = "+";

export const COLUMN_SLOTS = 4;
export const PROJECT_SLOTS = 2;

export function linkCounts(tasks: Task[], briefs: Briefs): LinkCounts {
  const running = tasks.filter((t) => !t.archived_at && t.status === "active").length;
  const waiting = tasks.filter((t) => needsConfirmation(t, briefs[t.id])).length;
  return { running, waiting, label: [running && `${running} 运行中`, waiting && `${waiting} 待确认`].filter(Boolean).join(" · ") || "空闲" };
}

/** 正在运行或等待确认，需要跨空间提示的任务。 */
export const isLive = (t: Task, b?: TaskBrief) => !t.archived_at && (t.status === "active" || needsConfirmation(t, b));

/** 仍在进行的接力。 */
const openRelay = (b?: TaskBrief) => (b?.relay && b.relay.status !== "done" ? b.relay : null);
/** 项目行只画一条：等人处理的优先，其次最近活跃的。 */
function relayOf(tasks: Task[], briefs: Briefs) {
  const list = tasks.filter((t) => isLive(t, briefs[t.id]) && openRelay(briefs[t.id]))
    .sort((a, b) => Number(needsConfirmation(b, briefs[b.id])) - Number(needsConfirmation(a, briefs[a.id])) || b.created_at - a.created_at);
  return list.length ? { brief: openRelay(briefs[list[0].id])!, blocked: needsConfirmation(list[0], briefs[list[0].id]) } : null;
}
function relayState(tasks: Task[], briefs: Briefs): LinkState {
  if (!tasks.length) return "";
  if (tasks.some((t) => t.status === "active" && openRelay(briefs[t.id])?.status === "running")) return "running";
  return tasks.every((t) => { const r = openRelay(briefs[t.id]); return !!r && isStopped(r); }) ? "waiting" : "";
}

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

const summed = (rest: { counts: LinkCounts }[]): LinkCounts => {
  const running = rest.reduce((n, x) => n + x.counts.running, 0), waiting = rest.reduce((n, x) => n + x.counts.waiting, 0);
  return { running, waiting, label: [running && `${running} 运行中`, waiting && `${waiting} 待确认`].filter(Boolean).join(" · ") };
};

/** 每列最多 `COLUMN_SLOTS` 个位置；放不下时最后一个位置留给「还有 N 个」。 */
function fit<T extends { counts: LinkCounts }>(ranked: T[], expanded: boolean, order: (a: T, b: T) => number): Column<T> {
  const over = ranked.length > COLUMN_SLOTS;
  const shown = over && !expanded ? ranked.slice(0, COLUMN_SLOTS - 1) : ranked;
  const rest = ranked.slice(shown.length);
  return { shown: [...shown].sort(order), hidden: rest.length, expandable: over, hiddenCounts: summed(rest) };
}

/** 任务是否命中筛选。 */
export const matchesPick = (t: Task, pick: Pick, index: ProjectIndex) =>
  !pick || (t.space_id === pick.spaceId && (pick.id === null || bucketOf(t, index) === pick.id));

export function buildLinkGraph({ tasks: all, briefs, projects, spaces, hubSpaces, activeSpaceId, devices, syncDevices = {}, localId, pick, scope = null, expanded }: {
  tasks: Task[]; briefs: Briefs; projects: ProjectView[]; spaces: Space[]; hubSpaces: HubSpaceState[]; activeSpaceId: string | null;
  devices: Record<string, string>; localId: string | null; pick: Pick;
  /** 只看某台设备：图上只留它和它正在服务的空间、项目。 */
  scope?: string | null;
  /** 展开的列（origins / devices / spaces），或展开项目的空间 ID。 */
  expanded: Record<string, boolean | undefined>;
  /** 多设备同步里的设备，未启用时为空。 */
  syncDevices?: Record<string, { name: string; last_push_at: number }>;
}): LinkGraph {
  const list = orderedSpaces(spaces, hubSpaces);
  const spaceOf = new Map(list.map((s) => [s.id, s]));
  const here = localId ?? "local";
  const deviceOf = (t: Task) => briefs[t.id]?.exec_device || here;
  const tasks = all.filter((t) => !t.archived_at && spaceOf.has(t.space_id) && (!scope || deviceOf(t) === scope));
  const known = indexProjects(projects);
  const live = tasks.filter((t) => isLive(t, briefs[t.id]));
  const hit = (t: Task) => matchesPick(t, pick, known);
  const home = activeSpaceId && spaceOf.has(activeSpaceId) ? activeSpaceId : list[0]?.id ?? "";

  // 发起方：当前空间的全部任务，加上其他空间正在进行的任务；本人跨空间合并为一个节点。
  const origins = new Map<string, { source: TaskSource | null; name: string; caption: string; tasks: Task[] }>();
  origins.set("me", { source: null, name: "我", caption: "发起方", tasks: [] });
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
  const [self, ...others]: OriginNode[] = [...origins].map(([key, o]) => ({ key, source: o.source, name: o.name, caption: o.caption, counts: linkCounts(o.tasks, briefs) }));
  const rankedOrigins = [self, ...others.sort((a, b) => urgency(b.counts) - urgency(a.counts))];

  // 执行设备：本机始终在；其他设备来自多设备同步，或正有任务在上面执行。
  const deviceIds = [...new Set([here, ...Object.keys(syncDevices), ...live.map(deviceOf)])].filter((id) => !scope || id === scope);
  const deviceNodes: DeviceNode[] = deviceIds.map((id) => {
    const on = live.filter((t) => deviceOf(t) === id);
    const local = id === here;
    return {
      id, local, name: formatDeviceName(devices[id] ?? syncDevices[id]?.name, { id, isLocal: local }),
      syncedAt: local ? null : syncDevices[id]?.last_push_at || null, spaces: new Set(on.map((t) => t.space_id)).size, counts: linkCounts(on, briefs),
    };
  });
  const rankedDevices = [...deviceNodes].sort((a, b) => Number(b.local) - Number(a.local) || urgency(b.counts) - urgency(a.counts) || (b.syncedAt ?? 0) - (a.syncedAt ?? 0));

  // 空间与项目桶：每个空间列出自己的项目，有任务的在前；只看某台设备时只留它正在服务的空间与项目。
  const busy = new Set(live.map((t) => t.space_id));
  const spaceNodes: SpaceNode[] = list.map((s, tone) => {
    const own = tasks.filter((t) => t.space_id === s.id);
    const buckets = new Map<string, Task[]>();
    if (!scope) for (const p of projects) if (p.space_id === s.id) buckets.set(p.id, []);
    for (const t of own) if (isLive(t, briefs[t.id])) buckets.set(bucketOf(t, known), []);
    for (const t of own) buckets.get(bucketOf(t, known))?.push(t);
    const nodes: ProjectNode[] = [...buckets].map(([id, ts]) => ({
      id, name: bucketName(id, known), project: known.has(id),
      lastAt: ts.length ? Math.max(...ts.map((t) => t.last_activity_at)) : null,
      engines: [...new Set(ts.filter((t) => isLive(t, briefs[t.id])).map((t) => briefs[t.id]?.engine).filter((e): e is string => !!e))],
      counts: linkCounts(ts, briefs), picked: pick?.spaceId === s.id && pick.id === id, relay: relayOf(ts, briefs),
    })).sort((a, b) => urgency(b.counts) - urgency(a.counts) || (b.lastAt ?? 0) - (a.lastAt ?? 0));
    const shown = expanded[s.id] ? nodes : nodes.slice(0, PROJECT_SLOTS);
    const rest = nodes.slice(shown.length);
    return {
      id: s.id, name: s.name, team: s.team, current: s.id === activeSpaceId, offline: s.offline, tone, total: nodes.length,
      failed: own.filter((t) => t.status === "attention" && !needsConfirmation(t, briefs[t.id])).length,
      counts: linkCounts(own, briefs), picked: pick?.spaceId === s.id && pick.id === null,
      projects: { shown, hidden: rest.length, expandable: nodes.length > PROJECT_SLOTS, hiddenCounts: summed(rest) },
    };
  }).filter((s) => !scope || busy.has(s.id) || (!busy.size && s.id === home));
  const rankedSpaces = [...spaceNodes].sort((a, b) => Number(b.current) - Number(a.current) || urgency(b.counts) - urgency(a.counts));

  // 设备按其服务空间的平均位置排，减少连线交叉；没有任务的设备放在最后。
  const center = (d: DeviceNode) => {
    const at = [...new Set(live.filter((t) => deviceOf(t) === d.id).map((t) => t.space_id))].map((id) => list.findIndex((s) => s.id === id));
    return at.length ? at.reduce((a, b) => a + b, 0) / at.length : Infinity;
  };
  const centers = new Map(deviceNodes.map((d) => [d.id, center(d)]));
  const byCenter = (a: DeviceNode, b: DeviceNode) => {
    const x = centers.get(a.id)!, y = centers.get(b.id)!;
    return x === y ? rankedDevices.indexOf(a) - rankedDevices.indexOf(b) : x - y;
  };
  const cols = {
    origins: fit(rankedOrigins, !!expanded.origins, (a, b) => rankedOrigins.indexOf(a) - rankedOrigins.indexOf(b)),
    devices: fit(rankedDevices, !!expanded.devices, byCenter),
    spaces: fit(rankedSpaces, !!expanded.spaces, (a, b) => a.tone - b.tone),
  };

  // 连线：按任务的真实去向画；没有任务时只画默认去向（我 → 设备，本机 → 空间）。
  const at = {
    o: (id: string) => nodeKey("o", cols.origins.shown.some((o) => o.key === id) ? id : MORE),
    d: (id: string) => nodeKey("d", cols.devices.shown.some((d) => d.id === id) ? id : MORE),
    s: (id: string) => nodeKey("s", cols.spaces.shown.some((s) => s.id === id) ? id : MORE),
  };
  const by = new Map<string, Wire & { tasks: Task[] }>();
  const join = (from: string, to: string, off: boolean, t?: Task) => {
    const k = JSON.stringify([from, to]);
    const w = by.get(k) ?? { from, to, state: "" as LinkState, off, lit: true, relay: "" as LinkState, tasks: [] };
    if (!off) w.off = false;
    if (t) w.tasks.push(t);
    by.set(k, w);
  };
  const away = (id: string) => id !== here && !live.some((t) => deviceOf(t) === id);
  const cut = (id: string) => !!spaceOf.get(id)?.offline;
  for (const d of deviceNodes) join(at.o("me"), at.d(d.id), away(d.id));
  for (const [key, o] of origins) {
    const on = o.tasks.filter((t) => isLive(t, briefs[t.id]));
    for (const t of on) join(at.o(key), at.d(deviceOf(t)), false, t);
    if (!on.length && key !== "me") join(at.o(key), at.d(o.tasks[0] ? deviceOf(o.tasks[0]) : here), false);
  }
  for (const t of live) join(at.d(deviceOf(t)), at.s(t.space_id), cut(t.space_id), t);
  const base = deviceNodes.find((d) => d.local) ?? deviceNodes[0];
  for (const s of spaceNodes) if (!busy.has(s.id) && base) join(at.d(base.id), at.s(s.id), cut(s.id));
  for (const s of cols.spaces.shown) {
    join(at.s(s.id), nodeKey("p", s.id), s.offline);
    for (const t of live) if (t.space_id === s.id) join(at.s(s.id), nodeKey("p", s.id), s.offline, t);
  }
  // 筛选只熄灭连线，不改变节点、顺序和位置。
  const wires = [...by.values()].map(({ tasks: ts, ...w }): Wire => {
    const on = ts.filter(hit);
    return { ...w, state: stateOf(linkCounts(on, briefs)), relay: relayState(on, briefs), lit: !pick || on.length > 0 || w.from === nodeKey("s", pick.spaceId) };
  });

  return {
    ...cols, wires, counts: linkCounts(tasks.filter(hit), briefs),
    totals: { devices: deviceNodes.length, spaces: spaceNodes.length, projects: spaceNodes.reduce((n, s) => n + s.total, 0) },
  };
}
