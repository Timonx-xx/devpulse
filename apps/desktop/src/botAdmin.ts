import type { State } from "./store";
import type { ProjectView } from "./api";

export function botTeamOf(s: State): string | null {
  const hubs = s.hubSpaces ?? [];
  const active = hubs.find((h) => h.space_id === s.activeSpaceId);
  if (active || s.spaces?.some((x) => x.id === s.activeSpaceId && x.kind === "team"))
    return active?.user ? active.space_id : null;
  const signedIn = hubs.filter((h) => h.user);
  return signedIn.length === 1 ? signedIn[0].space_id : null;
}

export function defaultBotProjects(projects: ProjectView[], space: string, visible: { id: string }[]) {
  const ids = new Set(visible.map((p) => p.id));
  return projects.filter((p) => p.space_id === space && ids.has(p.hub_project_id || p.id)).map((p) => p.id);
}
