import { expect, test } from "vitest";
import { botTeamOf, canManageBots } from "../src/botAdmin";

const state = (roles: Record<string, string>, activeSpaceId = "me") => ({
  activeSpaceId,
  spaces: [{ id: "me", kind: "local" }, ...Object.keys(roles).map((id) => ({ id, kind: "team" }))],
  hubSpaces: Object.entries(roles).map(([space_id, role]) => ({ space_id, user: role ? { role } : null })),
}) as never;

test("仅团队管理员可进 Bot 设置；没有团队时本机自管", () => {
  expect(canManageBots(state({}))).toBe(true);
  expect(canManageBots(state({ a: "member" }))).toBe(false);
  expect(canManageBots(state({ a: "" }))).toBe(false);
  expect(canManageBots(state({ a: "member", b: "admin" }))).toBe(true);
});

test("默认绑定自己管理的团队，优先当前团队，不会落到只是成员的团队", () => {
  expect(botTeamOf(state({}))).toBeNull();
  expect(botTeamOf(state({ a: "member", b: "admin" }, "a"))).toBe("b");
  expect(botTeamOf(state({ a: "admin", b: "admin" }, "b"))).toBe("b");
});
