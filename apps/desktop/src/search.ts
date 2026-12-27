import type { AgentConfig, CapsuleItem, FeishuItem, KbHit, ProjectView, StoreItem, Task, TaskBrief } from "./api";
import { agentDisplayName } from "./agent";
import { capsuleCategoryOf, categoryLabel } from "./capsuleCategory";
import { taskSignal } from "./taskGroups";

export const OPEN_SEARCH = "dp-open-search";
export const openSearch = (source?: SearchSource) => { window.dispatchEvent(new CustomEvent(OPEN_SEARCH, { detail: source })); };

export type SearchSource = "task" | "capsule" | "feishu" | "doc" | "store";
export const SOURCES: { key: SearchSource; label: string }[] = [
  { key: "task", label: "任务" },
  { key: "capsule", label: "协作胶囊" },
  { key: "feishu", label: "飞书待处理" },
  { key: "doc", label: "知识库" },
  { key: "store", label: "共享中心" },
];
export type SearchStatus = "todo" | "running" | "stopped" | "done";
export const STATUSES: { value: SearchStatus | ""; label: string }[] = [
  { value: "", label: "全部状态" }, { value: "todo", label: "待处理" }, { value: "running", label: "进行中" }, { value: "stopped", label: "已停止" }, { value: "done", label: "已完成" },
];
export const PERIODS = [{ value: "", label: "不限时间" }, { value: "1", label: "24 小时内" }, { value: "7", label: "7 天内" }, { value: "30", label: "30 天内" }];

/** 本机快照的最小字段（完整定义在胶囊页）。 */
export interface LocalSnapshot { id: string; no: number; title: string; category?: string | null; body: string; updated_at: number }

export type SearchRef =
  | { source: "task"; task: Task }
  | { source: "capsule"; hub?: CapsuleItem; local?: LocalSnapshot }
  | { source: "feishu"; item: FeishuItem }
  | { source: "doc"; projectId: string; hit: KbHit }
  | { source: "store"; item: StoreItem };

export interface SearchHit {
  key: string;
  title: string;
  /** 参与匹配的全部文字，已转小写 */
  text: string;
  projectId: string | null;
  project: string;
  /** 毫秒；知识库条目没有时间 */
  at: number | null;
  status: SearchStatus | null;
  /** 与我相关：等我处理的任务、发给我或我发出的胶囊、@我 / 指派给我的飞书事项、我上架的条目 */
  mine: boolean;
  /** 来源内的优先项：待认领胶囊、规范与 SOP */
  first: boolean;
  archived: boolean;
  engine?: string;
  device?: string;
  category?: string | null;
  ref: SearchRef;
}

export interface SearchFilters {
  source: SearchSource | "";
  project: string;
  agent: string;
  device: string;
  status: SearchStatus | "";
  period: string;
  category: string;
  mine: boolean;
  archived: boolean;
}
export const NO_FILTERS: SearchFilters = { source: "", project: "", agent: "", device: "", status: "", period: "", category: "", mine: false, archived: false };

const low = (...parts: (string | null | undefined)[]) => parts.filter(Boolean).join(" ").toLowerCase();

export function taskHit(t: Task, b: TaskBrief | undefined, ctx: { project: (id: string | null) => ProjectView | undefined; agents: AgentConfig[]; unread: boolean }): SearchHit {
  const p = ctx.project(t.project_id);
  const project = t.scratch ? "临时会话" : p?.name ?? "独立任务";
  const agent = b ? agentDisplayName(b.engine, ctx.agents) : "";
  const signal = taskSignal(t, b);
  return {
    key: "task:" + t.id, title: t.title, text: low(t.title, project, b?.branch, agent, b?.engine),
    projectId: p?.id ?? null, project, at: t.last_activity_at,
    status: signal === "运行中" ? "running" : signal ? "todo" : t.status === "stopped" ? "stopped" : "done",
    mine: !t.archived_at && (ctx.unread || (!!signal && signal !== "运行中")),
    first: false, archived: !!t.archived_at, engine: b?.engine, device: b?.exec_device, ref: { source: "task", task: t },
  };
}

const CAPSULE_STATUS: Record<string, SearchStatus> = { pool: "todo", open: "todo", accepted: "running", done: "done", declined: "stopped", cancelled: "stopped", stopped: "stopped" };

export function capsuleHit(c: CapsuleItem, me: string | null, projects: ProjectView[]): SearchHit {
  const p = c.project_id ? projects.find((x) => x.hub_project_id === c.project_id) : undefined;
  const category = capsuleCategoryOf(c);
  return {
    key: "capsule:" + c.id, title: c.title, text: low(`#h-${c.no}`, c.title, categoryLabel(category), c.project_name, c.from_name, c.to_name, c.body),
    projectId: p?.id ?? null, project: p?.name ?? c.project_name ?? "未关联项目", at: c.updated_at,
    status: CAPSULE_STATUS[c.status] ?? "todo", mine: !!me && (c.to_user === me || c.from_user === me),
    first: c.status === "pool", archived: false, category, ref: { source: "capsule", hub: c },
  };
}

export function snapshotHit(c: LocalSnapshot): SearchHit {
  const category = capsuleCategoryOf(c);
  return {
    key: "local:" + c.id, title: c.title, text: low(`#l-${c.no}`, c.title, categoryLabel(category), c.body), projectId: null, project: "本机快照",
    at: c.updated_at, status: null, mine: true, first: false, archived: false, category, ref: { source: "capsule", local: c },
  };
}

export function feishuHit(i: FeishuItem, project: string, doc: string): SearchHit {
  return {
    key: "feishu:" + i.id, title: i.title, text: low(i.title, i.content, project, doc, i.table_name, i.author_name), projectId: i.project_id, project,
    at: i.source_updated_at || i.updated_at, status: "todo", mine: true, first: false, archived: false, ref: { source: "feishu", item: i },
  };
}

export function docHit(h: KbHit, p: ProjectView): SearchHit {
  const title = h.title || h.path;
  return {
    key: `doc:${p.id}:${h.path}`, title, text: "", projectId: p.id, project: p.name, at: null, status: null, mine: false,
    first: h.category === "rule" || h.category === "sop", archived: false, ref: { source: "doc", projectId: p.id, hit: h },
  };
}

export function storeHit(i: StoreItem, me: string | null, projects: ProjectView[]): SearchHit {
  const p = i.project_id ? projects.find((x) => x.hub_project_id === i.project_id) : undefined;
  return {
    key: "store:" + i.id, title: i.name, text: low(i.name, i.summary, i.author_name, i.project_name), projectId: p?.id ?? null, project: i.project_name ?? "通用",
    at: i.updated_at, status: null, mine: !!me && i.author_id === me, first: false, archived: false, ref: { source: "store", item: i },
  };
}

/**
 * 筛选、排序并按来源分组。来源不具备某个筛选项的信息时（如知识库没有时间），启用该筛选即不显示。
 * 组内顺序：与我相关 > 优先项 > 运行中 > 最近活跃；知识库在此之外保持检索得分的先后。
 */
export function searchGroups(hits: SearchHit[], query: string, f: SearchFilters, now = Date.now()) {
  const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  const since = f.period ? now - Number(f.period) * 86_400_000 : 0;
  const kept = hits.filter((h) =>
    (!f.source || h.ref.source === f.source)
    // 知识库由后端全文检索命中，不再按标题二次过滤
    && (h.ref.source === "doc" || terms.every((t) => h.text.includes(t)))
    && (!f.project || h.projectId === f.project)
    && (!f.agent || h.engine === f.agent)
    && (!f.device || h.device === f.device)
    && (!f.status || h.status === f.status)
    && (!since || (h.at !== null && h.at >= since))
    && (!f.category || h.category === f.category)
    && (!f.mine || h.mine)
    && (f.archived || !h.archived));
  const order = (a: SearchHit, b: SearchHit) =>
    Number(b.mine) - Number(a.mine) || Number(b.first) - Number(a.first)
    || Number(b.status === "running") - Number(a.status === "running") || (b.at ?? 0) - (a.at ?? 0);
  return SOURCES.map((s) => ({ ...s, hits: kept.filter((h) => h.ref.source === s.key).sort(order) })).filter((g) => g.hits.length);
}
