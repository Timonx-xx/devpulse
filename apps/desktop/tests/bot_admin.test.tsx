import { expect, test } from "vitest";
import { botTeamOf, defaultBotProjects } from "../src/botAdmin";

const state = (roles: Record<string, string>, activeSpaceId = "me") =>
  ({
    activeSpaceId,
    spaces: [{ id: "me", kind: "local" }, ...Object.keys(roles).map((id) => ({ id, kind: "team" }))],
    hubSpaces: Object.entries(roles).map(([space_id, role]) => ({ space_id, user: role ? { role } : null })),
  }) as never;

test("团队成员可绑定自己的 Bot，当前团队退出时不切换身份", () => {
  expect(botTeamOf(state({}))).toBeNull();
  expect(botTeamOf(state({ a: "member", b: "admin" }, "a"))).toBe("a");
  expect(botTeamOf(state({ a: "", b: "admin" }, "a"))).toBeNull();
  expect(botTeamOf(state({ a: "member" }))).toBe("a");
  expect(botTeamOf(state({ a: "member", b: "admin" }))).toBeNull();
});

test("默认只选当前团队有权访问且已在本机登记的项目", () => {
  expect(
    defaultBotProjects(
      [
        { id: "local", space_id: "a", hub_project_id: "allowed" },
        { id: "private", space_id: "a" },
        { id: "other", space_id: "b", hub_project_id: "allowed" },
      ] as never,
      "a",
      [{ id: "allowed" }],
    ),
  ).toEqual(["local"]);
});
