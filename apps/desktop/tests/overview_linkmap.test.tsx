// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { act, type ComponentProps } from "react";
import { createRoot } from "react-dom/client";
import type { HubSpaceState, ProjectView, Space, Task, TaskBrief } from "../src/api";
import { cleanDeviceName, formatDeviceName, isBareDeviceId, resolveLocalDeviceName } from "../src/deviceName";
import { canvasHeight, LinkMap, midlines } from "../src/overview/LinkMap";

(globalThis as any).IS_REACT_ACT_ENVIRONMENT = true;

const LOCAL_ID = "0195a1b2-c3d4-7e5f-8a9b-0c1d2e67a1e0";
const REMOTE_ID_1 = "0195a1b2-c3d4-7e5f-8a9b-0c1d2e99ff11";

function mkProject(id: string, name: string, space = "local"): ProjectView {
  return {
    id,
    space_id: space,
    name,
    remote_url: null,
    created_at: 1000,
    updated_at: 1000,
    rev: 1,
    local_path: `/work/${name}`,
  };
}

function mkTask(id: string, projectId: string | null, status: Task["status"] = "active", space = "local"): Task {
  return {
    id,
    space_id: space,
    project_id: projectId,
    title: `任务 ${id}`,
    title_source: "user",
    status,
    pinned: false,
    scratch: false,
    archived_at: null,
    created_at: 1000,
    updated_at: 2000,
    last_activity_at: 2000,
    rev: 1,
    origin_device: LOCAL_ID,
  };
}

function mkBrief(taskId: string, execDevice: string, engine = "codex", source?: TaskBrief["source"]): TaskBrief {
  return {
    task_id: taskId,
    engine,
    model: "gpt-5.4",
    exec_device: execDevice,
    branch: "main",
    turns: 1,
    turn_status: "running",
    started_at: 1000,
    ended_at: null,
    failure_message: null,
    source: source ?? null,
  };
}

describe("deviceName 机器名清洗与裸 ID 过滤", () => {
  test("识别空串、设备+十六进制、纯十六进制与 UUID 为裸 ID，保留真实机器名", () => {
    expect(isBareDeviceId("")).toBe(true);
    expect(isBareDeviceId("设备 67a1e0")).toBe(true);
    expect(isBareDeviceId("设备67a1e0")).toBe(true);
    expect(isBareDeviceId("device-67a1e0")).toBe(true);
    expect(isBareDeviceId("67a1e0")).toBe(true);
    expect(isBareDeviceId(LOCAL_ID)).toBe(true);
    expect(isBareDeviceId("67a1e0", LOCAL_ID)).toBe(true);

    expect(isBareDeviceId("开发机 A")).toBe(false);
    expect(isBareDeviceId("书房主机")).toBe(false);
    expect(isBareDeviceId("MacBook-Pro")).toBe(false);
    expect(isBareDeviceId("facade")).toBe(false);
    expect(cleanDeviceName("其他设备")).toBeNull();
  });

  test("本机名跳过裸 ID 占位，优先取真实机器名并兜底本机", () => {
    expect(resolveLocalDeviceName(["设备 67a1e0", "开发机 A"], LOCAL_ID)).toBe("开发机 A");
    expect(resolveLocalDeviceName(["设备 67a1e0", LOCAL_ID, null], LOCAL_ID)).toBe("本机");
  });

  test("远端无名或裸 ID 时优先回退成员名，否则回退成员设备", () => {
    expect(formatDeviceName("书房主机", { id: REMOTE_ID_1, isLocal: false, memberName: "林工" })).toBe("书房主机");
    expect(formatDeviceName("设备 99ff11", { id: REMOTE_ID_1, isLocal: false, memberName: "林工" })).toBe("林工");
    expect(formatDeviceName("", { id: REMOTE_ID_1, isLocal: false })).toBe("成员设备");
    expect(formatDeviceName("设备 67a1e0", { id: LOCAL_ID, isLocal: true, memberName: "彭工" })).toBe("本机");
  });
});

const LOCAL = { id: "local", kind: "local", name: "个人空间" } as Space;
const team = (id: string, name: string, connected = true): HubSpaceState =>
  ({ space_id: id, team_id: id, name, url: "https://hub.example.com", connected, user: { display_name: "彭工" } }) as HubSpaceState;
const waitingBrief = (id: string): TaskBrief => ({ ...mkBrief(id, LOCAL_ID), turn_status: "waiting_input" });

let el: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
beforeEach(() => { el = document.body.appendChild(document.createElement("div")); root = createRoot(el); });
afterEach(async () => { await act(async () => root.unmount()); el.remove(); });

type Props = ComponentProps<typeof LinkMap>;
async function show(p: Partial<Props>) {
  const props: Props = {
    tasks: [], briefs: {}, projects: [], spaces: [LOCAL], hubSpaces: [], activeSpaceId: "local", devices: { [LOCAL_ID]: "开发机 A" }, localId: LOCAL_ID,
    engines: ["codex"], pick: null, onPick: vi.fn(), onOpenSpace: vi.fn(), onAddProject: vi.fn(), ...p,
  };
  await act(async () => root.render(<LinkMap {...props} />));
  return props;
}
const nodes = (kind: string) => [...el.querySelectorAll<HTMLElement>(`.route-node.${kind}`)];
const names = (kind: string) => nodes(kind).map((n) => n.querySelector("b")!.textContent);
const captions = (kind: string) => nodes(kind).map((n) => n.querySelector("small")!.textContent);
const node = (kind: string, name: string) => nodes(kind).find((n) => n.querySelector("b")!.textContent === name)!;
const click = (n: Element) => act(async () => (n as HTMLElement).click());

describe("链路图排版", () => {
  test("任意行数下各列垂直居中，节点不重叠、不出界", () => {
    for (const a of [1, 2, 3, 4, 5]) for (const b of [1, 2, 3, 4, 5]) for (const c of [0, 1, 4, 5]) {
      const h = canvasHeight(a, b, c);
      expect(h).toBeGreaterThanOrEqual(104);
      for (const n of [a, b, c]) {
        const ys = midlines(n, h);
        if (!n) continue;
        expect(ys[0] - 22).toBeGreaterThanOrEqual(0);
        expect(ys[0] - 22).toBeCloseTo(h - (ys[n - 1] + 22));
        ys.slice(1).forEach((y, i) => expect(y - ys[i]).toBe(52));
      }
    }
  });
});

describe("只有个人空间", () => {
  test("四列：发起方、个人空间、本机、项目；没启用同步时不出现其他设备与同步入口", async () => {
    await show({
      tasks: [mkTask("t1", "p1")], briefs: { t1: mkBrief("t1", LOCAL_ID, "codex") },
      projects: [mkProject("p1", "devpulse"), mkProject("p2", "orbitly")],
      devices: { [LOCAL_ID]: "开发机 A", [REMOTE_ID_1]: "书房主机" }, engines: ["codex", "claude", "antigravity", "gemini", "grok", "kimi", "qwen"],
    });
    expect(el.querySelector(".route-hub b")!.textContent).toBe("个人空间");
    expect(names("device")).toEqual(["开发机 A"]);
    expect(captions("device")).toEqual(["本机 · 1 运行中"]);
    expect(node("device", "开发机 A").querySelector(".dot-ok")!.getAttribute("aria-label")).toBe("在线");
    expect(nodes("space")).toHaveLength(0);
    expect(names("project")).toEqual(["devpulse", "orbitly"]);
    expect(captions("project")).toEqual(["1 运行中", "暂无任务"]);
    expect(el.querySelector(".route-sum")!.textContent).toBe("1 运行中");
    const agents = node("device", "开发机 A").querySelector(".route-agents")!;
    expect(agents.querySelectorAll(".agent-mark")).toHaveLength(3);
    expect(agents.textContent).toBe("+4");
    expect(agents.getAttribute("aria-label")).toContain("Kimi");
    expect(el.textContent).not.toMatch(/书房主机|成员设备|同步设置|在线|默认模型/);
    expect(el.querySelectorAll(".route-edges path.running")).toHaveLength(3);
  });

  test("本机名为裸 ID 时回退为「本机」", async () => {
    await show({ devices: { [LOCAL_ID]: "设备 67a1e0" }, projects: [mkProject("p1", "devpulse")] });
    expect(el.innerHTML).not.toContain("67a1e0");
    expect(names("device")).toEqual(["本机"]);
    expect(captions("device")).toEqual(["空闲"]);
  });

  test("启用同步后列出其他设备：只写最近同步时间，不冒充在线，连线为灰虚线", async () => {
    await show({
      projects: [mkProject("p1", "devpulse")], syncDevices: { [LOCAL_ID]: { name: "开发机 A", last_push_at: Date.now() }, [REMOTE_ID_1]: { name: "书房主机", last_push_at: Date.now() - 3 * 36e5 } },
    });
    expect(names("device")).toEqual(["开发机 A", "书房主机"]);
    expect(captions("device")[1]).toBe("3 小时前同步");
    expect(node("device", "书房主机").querySelector(".dot-off")!.getAttribute("aria-label")).toBe("在线状态未知");
    expect(el.querySelectorAll(".route-edges path.off")).toHaveLength(1);
  });

  test("默认展开；收起后仍留摘要，并在重新打开后保持", async () => {
    localStorage.clear();
    const p = { projects: [mkProject("p1", "devpulse")], tasks: [mkTask("t1", "p1")], briefs: { t1: mkBrief("t1", LOCAL_ID) } };
    await show(p);
    expect(el.querySelector(".route-map")).not.toBeNull();
    await click(el.querySelector(".route-fold")!);
    expect(el.querySelector(".route-map")).toBeNull();
    expect(el.querySelector(".route-sum")!.textContent).toBe("1 运行中");
    await act(async () => root.render(null));
    await show(p);
    expect(el.querySelector(".route-map")).toBeNull();
    await click(el.querySelector(".route-fold")!);
    expect(el.querySelector(".route-map")).not.toBeNull();
  });

  test("没有项目时右侧为添加项目", async () => {
    const p = await show({});
    await click(node("project", "添加项目"));
    expect(p.onAddProject).toHaveBeenCalled();
  });

  test("左侧写明发起人与来源：飞书显示群名和提单人，不出现内部说法", async () => {
    await show({
      tasks: ["a", "b", "c", "d"].map((id) => mkTask(id, "p1")), projects: [mkProject("p1", "商城前端")],
      briefs: {
        a: mkBrief("a", LOCAL_ID, "codex", { kind: "feishu", name: "小满", group: "前端反馈群" }),
        b: mkBrief("b", LOCAL_ID, "codex", { kind: "feishu" }),
        c: mkBrief("c", LOCAL_ID, "codex", { kind: "capsule", name: "阿青" }),
        d: mkBrief("d", LOCAL_ID, "codex", { kind: "desktop", name: "我" }),
      },
    });
    expect(names("origin")).toEqual(["我", "小满", "飞书成员", "阿青"]);
    expect(captions("origin")).toEqual(["桌面端", "飞书群「前端反馈群」", "飞书提单", "来自协作胶囊"]);
    expect(el.textContent).not.toMatch(/桌面手动|胶囊认领/);
  });

  test("超过四个项目时收起其余并写明其中的状态，可展开和收起", async () => {
    const projects = Array.from({ length: 7 }, (_, i) => mkProject(`p${i}`, `项目${i}`));
    const tasks = projects.slice(0, 5).map((p, i) => mkTask(`t${i}`, p.id));
    const briefs = Object.fromEntries(tasks.map((t, i) => [t.id, mkBrief(t.id, LOCAL_ID)]));
    await show({ projects, tasks, briefs });
    expect(nodes("project")).toHaveLength(3);
    const more = el.querySelector(".route-more")!;
    expect(more.textContent).toBe("还有 4 个项目 · 2 运行中");
    await click(more);
    expect(nodes("project")).toHaveLength(7);
    expect(more.textContent).toBe("收起");
  });

  test("筛选不改变节点、顺序和位置，只熄灭无关连线", async () => {
    const base = {
      projects: [mkProject("p1", "A"), mkProject("p2", "B")], tasks: [mkTask("t1", "p1"), mkTask("t2", "p2")],
      briefs: { t1: mkBrief("t1", LOCAL_ID), t2: waitingBrief("t2") },
    };
    base.tasks[1].status = "attention";
    const p = await show(base);
    const before = [names("origin"), names("project")];
    const d = () => [...el.querySelectorAll(".route-edges path")].map((x) => x.getAttribute("d")).sort();
    const paths = d();
    await click(node("project", "A"));
    expect(p.onPick).toHaveBeenCalledWith({ spaceId: "local", id: "p1" });
    await show({ ...base, pick: { spaceId: "local", id: "p1" } });
    expect([names("origin"), names("project")]).toEqual(before);
    expect(d()).toEqual(paths);
    expect(node("project", "A").getAttribute("aria-pressed")).toBe("true");
    expect(el.querySelectorAll(".route-edges path.waiting")).toHaveLength(0);
    expect(el.querySelector(".route-sum")!.textContent).toBe("1 运行中");
  });

  test("已合并项目的旧 ID 仍归到现行项目", async () => {
    await show({ projects: [{ ...mkProject("p1", "A"), merged_ids: ["old"] }], tasks: [mkTask("t1", "old")], briefs: { t1: mkBrief("t1", LOCAL_ID) } });
    expect(names("project")).toEqual(["A"]);
    expect(captions("project")).toEqual(["1 运行中"]);
  });
});

describe("个人与多个团队同时有任务", () => {
  const spaces = [LOCAL, { id: "a", kind: "team", name: "我的团队" } as Space, { id: "b", kind: "team", name: "外包协作组" } as Space];
  const base = {
    spaces, hubSpaces: [team("a", "我的团队"), team("b", "外包协作组", false)], activeSpaceId: "a",
    projects: [mkProject("p0", "个人站"), mkProject("p1", "devpulse", "a"), mkProject("p2", "空闲项目", "a"), mkProject("p3", "商城", "b"), mkProject("p4", "外包空闲", "b")],
    tasks: [mkTask("t0", "p0"), mkTask("t1", "p1", "active", "a"), mkTask("t3", "p3", "attention", "b"), mkTask("t4", "p4", "attention", "b")],
    briefs: { t0: mkBrief("t0", LOCAL_ID), t1: mkBrief("t1", LOCAL_ID), t3: waitingBrief("t3"), t4: { ...mkBrief("t4", LOCAL_ID), turn_status: "failed" } } as Record<string, TaskBrief>,
  };

  test("空间列按固定顺序展示状态，其他空间只露出正在进行的项目", async () => {
    await show(base);
    expect(names("space")).toEqual(["个人空间", "我的团队", "外包协作组"]);
    expect(captions("space")).toEqual(["1 运行中", "1 运行中", "中心离线 · 1 待确认 · 1 异常"]);
    expect(node("space", "我的团队").getAttribute("aria-current")).toBe("true");
    expect(names("project")).toEqual(["个人站", "devpulse", "空闲项目", "商城"]);
    expect(el.querySelector(".route-sum")!.textContent).toBe("3 个空间 · 2 运行中 · 1 待确认");
    expect(names("origin")).toEqual(["我"]);
    // 中心离线的空间连线变灰，有任务的仍按任务状态着色
    expect(node("space", "外包协作组").classList.contains("off")).toBe(true);
  });

  test("点其他空间切换空间，点其他空间的项目带上所属空间", async () => {
    const p = await show(base);
    await click(node("space", "外包协作组"));
    expect(p.onOpenSpace).toHaveBeenCalledWith("b");
    await click(node("project", "商城"));
    expect(p.onPick).toHaveBeenCalledWith({ spaceId: "b", id: "p3" });
  });

  test("项目位置紧张时，每个有进行中任务的空间仍有代表", async () => {
    const busy = Array.from({ length: 5 }, (_, i) => mkTask(`x${i}`, `a${i}`, "attention", "a"));
    await show({
      ...base, projects: [...base.projects, ...busy.map((t, i) => mkProject(`a${i}`, `团队项目${i}`, "a"))],
      tasks: [...base.tasks, ...busy], briefs: { ...base.briefs, ...Object.fromEntries(busy.map((t) => [t.id, waitingBrief(t.id)])) },
    });
    expect(names("project")).toContain("个人站");
    expect(names("project")).toContain("商城");
    expect(el.querySelector(".route-more")!.textContent).toMatch(/还有 \d 个项目 · 1 运行中 · 4 待确认/);
  });

  test("跨空间重名项目分开显示并标明空间，无项目任务归到临时节点", async () => {
    await show({ ...base, projects: [mkProject("p0", "同名"), mkProject("p1", "同名", "a")], tasks: [base.tasks[0], base.tasks[1], mkTask("t9", null, "active", "b")], briefs: { ...base.briefs, t9: mkBrief("t9", LOCAL_ID) } });
    expect(names("project")).toEqual(["同名", "同名", "独立任务"]);
    expect(captions("project")).toEqual(["个人空间 · 1 运行中", "我的团队 · 1 运行中", "1 运行中"]);
  });

  test("五个以上空间时收起空闲空间，保留当前空间与有任务的空间", async () => {
    const extra = ["c", "d", "e"].map((id) => team(id, `团队${id}`));
    await show({ ...base, hubSpaces: [...base.hubSpaces, ...extra], activeSpaceId: "e", tasks: [base.tasks[2], base.tasks[0]] });
    expect(names("space")).toEqual(["个人空间", "外包协作组", "团队e"]);
    expect(el.querySelector(".route-more")!.textContent).toBe("还有 3 个空间");
  });

  test("同事在自己电脑上发起的任务单独成源；裸 ID 回退为成员名", async () => {
    await show({
      ...base, devices: { [LOCAL_ID]: "开发机 A", [REMOTE_ID_1]: "设备 99ff11" },
      tasks: [mkTask("t1", "p1", "active", "a"), mkTask("t2", "p1", "active", "a")],
      briefs: { t1: mkBrief("t1", LOCAL_ID), t2: mkBrief("t2", REMOTE_ID_1, "claude", { kind: "desktop", name: "林工" }) },
    });
    expect(names("origin")).toEqual(["我", "林工"]);
    expect(captions("origin")).toEqual(["桌面端", "在自己电脑上发起"]);
    expect(names("device")).toEqual(["开发机 A", "成员设备"]);
    expect(el.innerHTML).not.toContain("99ff11");
  });
});
