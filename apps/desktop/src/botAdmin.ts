import type { State } from "./store";

/** Bot 归属的团队：优先当前所在团队，否则取第一个由我管理的团队；没有则为 null。 */
export function botTeamOf(s: State): string | null {
  const admin = (s.hubSpaces ?? []).filter((h) => h.user?.role === "admin");
  return (admin.find((h) => h.space_id === s.activeSpaceId) ?? admin[0])?.space_id ?? null;
}

/** 能否进入 Bot 设置：团队管理员可进；没有加入任何团队时，本机就由自己管理。 */
export function canManageBots(s: State): boolean {
  return botTeamOf(s) !== null || !(s.spaces ?? []).some((x) => x.kind === "team");
}
