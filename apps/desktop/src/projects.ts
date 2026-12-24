import type { ProjectView } from "./api";
import type { Option } from "./components/Select";

/** 选择器里的一个项目：可能同时含个人空间与团队空间的登记。 */
export interface ProjectGroup extends ProjectView {
  members: ProjectView[];
}

const hasDir = (p: ProjectView) => !!p.local_path;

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
