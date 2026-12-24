// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { ProjectView } from "../src/api";
import { CopyLine } from "../src/components/CopyLine";
import { ProjectScopeList } from "../src/components/ProjectScopeList";
import { Select } from "../src/components/Select";
import { groupProjects, projectOptions, toggleGroup, validProjectId } from "../src/projects";

vi.mock("../src/store", () => ({ toast: vi.fn() }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const make = (id: string, name: string, x: Partial<ProjectView> = {}): ProjectView => ({
  id, name, space_id: "s", remote_url: null, created_at: 1, updated_at: 1, rev: 1, local_path: null, ...x,
});
const team = make("team", "沐瞳灵光", { hub_project_id: "h" });
const mine = make("mine", "mlbb_lingguang", { local_path: "E:/code/mlbb_lingguang", group_id: "team" });

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
});

test("本地与团队两条登记合并为一项，保留两侧成员且选中后可用本机目录", () => {
  const [g, ...rest] = groupProjects([mine, team]);
  expect(rest).toHaveLength(0);
  expect(g.name).toBe("沐瞳灵光");
  expect(g.id).toBe("mine");
  expect(g.members.map((m) => m.id).sort()).toEqual(["mine", "team"]);
  expect(projectOptions([g])[0].badges).toEqual(["本地", "团队"]);
  expect(groupProjects([{ ...team, local_path: "/a" }, mine])[0].id).toBe("team");
  // 团队项目不在列表内时不合并
  expect(groupProjects([mine])[0].id).toBe("mine");
});

test("选中项被归并后跟随到新项目，而不是跳到第一个", () => {
  const list = [make("a", "A"), make("team", "T", { merged_ids: ["old"] })];
  expect(validProjectId(list, "old")).toBe("team");
  expect(validProjectId(list, "a")).toBe("a");
  expect(validProjectId(list, "none")).toBe("a");
  expect(validProjectId([], "keep")).toBe("keep");
});

test("勾选对项目两侧同时生效，仅一侧已选时显示为部分", async () => {
  const groups = groupProjects([mine, team]);
  expect(toggleGroup(groups[0], ["x", "mine"]).sort()).toEqual(["mine", "team", "x"]);
  const onChange = vi.fn();
  const render = (ids: string[]) =>
    act(() => root.render(<ProjectScopeList groups={groups} ids={ids} onChange={onChange} labels={{ on: "已选", off: "未选" }} />));
  await render(["mine"]);
  expect(container.querySelectorAll("input")).toHaveLength(1);
  expect(container.querySelector("input")!.indeterminate).toBe(true);
  expect(container.textContent).toContain("部分已选");
  await render(["mine", "team"]);
  await act(() => container.querySelector("input")!.click());
  expect(onChange).toHaveBeenLastCalledWith([]);
});

test("选择器显示徽标，路径完整显示并可复制", async () => {
  const path = "E:/very/long/path/to/mlbb_lingguang";
  const writeText = vi.fn().mockResolvedValue(undefined);
  vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
  await act(() => root.render(<>
    <Select label="项目" value="mine" onChange={() => {}} options={projectOptions(groupProjects([mine, team]))} />
    <CopyLine icon="folder" label="本地代码目录" value={path} />
  </>));
  expect([...container.querySelectorAll(".select .opt-badge")].map((b) => b.textContent)).toEqual(["本地", "团队"]);
  const line = container.querySelector<HTMLButtonElement>(".copyline")!;
  expect(line.textContent).toBe(path);
  expect(line.title).toContain(path);
  await act(async () => line.click());
  expect(writeText).toHaveBeenCalledWith(path);
});
