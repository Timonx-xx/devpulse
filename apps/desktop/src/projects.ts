import type { ProjectHookStatus, ProjectView } from "./api";
import type { Option } from "./components/Select";

/** 选择器里的一个项目：可能同时含个人空间与团队空间的登记。 */
export interface ProjectGroup extends ProjectView {
  members: ProjectView[];
}

const hasDir = (p: ProjectView) => !!p.local_path;

export function normLocalPath(raw?: string | null): string | null {
  if (!raw) return null;
  const s = raw.trim().replace(/\\/g, "/").replace(/\/+$/, "");
  if (!s) return null;
  return /^[a-zA-Z]:/.test(s) ? s.toLowerCase() : s;
}

/**
 * 把跨空间的同一项目合并为一项；同一性由后端 `group_id` 判定，保留全部成员以免丢失任一侧绑定。
 * 以团队项目为主项；仅个人侧有本机目录时改用个人侧，确保选中后可用。
 */
export function groupProjects(projects: ProjectView[]): ProjectGroup[] {
  const ids = new Set(projects.map((p) => p.id));
  const groups = new Map<string, ProjectView[]>();
  for (const p of projects) {
    const key = p.group_id && ids.has(p.group_id) ? p.group_id : p.id;
    groups.set(key, [...(groups.get(key) ?? []), p]);
  }
  return [...groups].map(([key, members]) => {
    const team = members.find((p) => p.id === key)!;
    const main = hasDir(team) ? team : members.find(hasDir) ?? team;
    return { ...main, name: team.name, hub_project_id: team.hub_project_id, members };
  });
}

export function projectBadges(p: ProjectView): string[] {
  return [...(hasDir(p) ? ["本地"] : []), ...(p.hub_project_id ? ["团队"] : [])];
}

/**
 * 设置页 pre-commit 钩子列表的统一去重逻辑：
 * 与 `groupProjects` 共用项目归组标识，并兜底按规范化本机目录合并同仓个人/团队两条记录，
 * 保留团队名称、统一「本地 / 团队」徽标与团队强制策略。
 */
export function groupProjectHooks(items: ProjectHookStatus[], projects: ProjectView[]): ProjectHookStatus[] {
  const projGroups = groupProjects(projects);
  const groupByMember = new Map<string, ProjectGroup>();
  for (const g of projGroups) {
    groupByMember.set(g.id, g);
    for (const m of g.members) groupByMember.set(m.id, g);
  }

  const buckets: ProjectHookStatus[][] = [];
  const pathToBucket = new Map<string, number>();
  const groupToBucket = new Map<string, number>();

  for (const item of items) {
    const norm = normLocalPath(item.local_path);
    const pg = groupByMember.get(item.project_id);
    const gKey = pg?.id;
    let idx = norm ? pathToBucket.get(norm) : undefined;
    if (idx === undefined && gKey) idx = groupToBucket.get(gKey);
    if (idx === undefined) {
      idx = buckets.length;
      buckets.push([]);
    }
    if (norm) pathToBucket.set(norm, idx);
    if (gKey) groupToBucket.set(gKey, idx);
    buckets[idx].push(item);
  }

  return buckets.map((members) => {
    const pg = members.map((m) => groupByMember.get(m.project_id)).find(Boolean);
    const teamItem = members.find((m) => m.is_team);
    const main = teamItem ?? members[0];
    const isTeam = Boolean(teamItem || pg?.hub_project_id || members.some((m) => m.badges?.includes("团队")));
    const enforced = members.some((m) => m.status.enforced_by_team);
    const badges = pg
      ? projectBadges({ ...pg, local_path: pg.local_path || main.local_path, hub_project_id: isTeam ? pg.hub_project_id || "team" : null })
      : isTeam
        ? ["本地", "团队"]
        : ["本地"];
    const memberIds = [
      ...new Set([
        ...members.flatMap((m) => (m.member_project_ids?.length ? m.member_project_ids : [m.project_id])),
        ...(pg ? pg.members.map((m) => m.id) : []),
      ]),
    ];
    return {
      ...main,
      project_name: pg?.name ?? main.project_name,
      is_team: isTeam,
      badges,
      member_project_ids: memberIds,
      status: {
        ...main.status,
        enforced_by_team: enforced,
        can_disable: enforced ? false : main.status.can_disable,
      },
    };
  });
}

/** 所有项目选择器共用的选项格式；重名时附上目录以便区分。 */
export function projectOptions(projects: ProjectView[]): Option[] {
  return projects.map((p) => ({
    value: p.id,
    label: p.name,
    badges: projectBadges(p),
    hint: !hasDir(p)
      ? "免仓库（云端共享）"
      : projects.some((o) => o.id !== p.id && (o.name === p.name || (!!p.remote_url && o.remote_url === p.remote_url)))
        ? p.local_path!
        : undefined,
  }));
}

/** 当前选中项失效时的替代项：优先跟随归并后的项目，否则取第一个。 */
export function validProjectId(projects: ProjectView[], id: string): string {
  if (!projects.length || projects.some((p) => p.id === id)) return id;
  return (projects.find((p) => p.merged_ids?.includes(id)) ?? projects[0]).id;
}

export type GroupSelection = "all" | "some" | "none";

export function groupSelection(g: ProjectGroup, ids: string[]): GroupSelection {
  const n = g.members.filter((m) => ids.includes(m.id)).length;
  return n === 0 ? "none" : n === g.members.length ? "all" : "some";
}

/** 勾选状态对项目两侧一起生效；仅部分选中时先补全。 */
export function toggleGroup(g: ProjectGroup, ids: string[]): string[] {
  const mine = g.members.map((m) => m.id);
  const rest = ids.filter((id) => !mine.includes(id));
  return groupSelection(g, ids) === "all" ? rest : [...rest, ...mine];
}
