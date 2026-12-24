// @vitest-environment happy-dom
import { describe, expect, test } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import type { HubState, ProjectView, SyncStatus, Task, TaskBrief } from "../src/api";
import { cleanDeviceName, formatDeviceName, isBareDeviceId, resolveLocalDeviceName } from "../src/deviceName";
import { LinkMap } from "../src/overview/LinkMap";

const LOCAL_ID = "0195a1b2-c3d4-7e5f-8a9b-0c1d2e67a1e0";
const REMOTE_ID_1 = "0195a1b2-c3d4-7e5f-8a9b-0c1d2e99ff11";
const REMOTE_ID_2 = "0195a1b2-c3d4-7e5f-8a9b-0c1d2eaa2233";

function mkProject(id: string, name: string): ProjectView {
  return {
    id,
    space_id: "local",
    name,
    remote_url: null,
    created_at: 1000,
    updated_at: 1000,
    rev: 1,
    local_path: `/work/${name}`,
  };
}

function mkTask(id: string, projectId: string, status: Task["status"] = "active"): Task {
  return {
    id,
    space_id: "local",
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

    expect(isBareDeviceId("Timonx的Mac Mini")).toBe(false);
    expect(isBareDeviceId("书房主机")).toBe(false);
    expect(isBareDeviceId("MacBook-Pro")).toBe(false);
    expect(isBareDeviceId("facade")).toBe(false);
    expect(cleanDeviceName("其他设备")).toBeNull();
  });

  test("本机名跳过裸 ID 占位，优先取真实机器名并兜底本机", () => {
    expect(resolveLocalDeviceName(["设备 67a1e0", "Timonx的Mac Mini"], LOCAL_ID)).toBe("Timonx的Mac Mini");
    expect(resolveLocalDeviceName(["设备 67a1e0", LOCAL_ID, null], LOCAL_ID)).toBe("本机");
  });

  test("远端无名或裸 ID 时优先回退成员名，否则回退成员设备", () => {
    expect(formatDeviceName("书房主机", { id: REMOTE_ID_1, isLocal: false, memberName: "林工" })).toBe("书房主机");
    expect(formatDeviceName("设备 99ff11", { id: REMOTE_ID_1, isLocal: false, memberName: "林工" })).toBe("林工");
    expect(formatDeviceName("", { id: REMOTE_ID_1, isLocal: false })).toBe("成员设备");
    expect(formatDeviceName("设备 67a1e0", { id: LOCAL_ID, isLocal: true, memberName: "彭工" })).toBe("本机");
  });
});

describe("LinkMap 概览层级", () => {
  test("个人空间去掉右侧独立设备节点，机器名/在线状态/Agent 合并进中间本机工作台，右侧仅保留项目", () => {
    const projects = [mkProject("p1", "devpulse"), mkProject("p2", "orbitly")];
    const tasks = [mkTask("t1", "p1", "active")];
    const briefs = { t1: mkBrief("t1", LOCAL_ID, "codex") };
    const html = renderToStaticMarkup(
      <LinkMap
        tasks={tasks}
        briefs={briefs}
        projects={projects}
        me="我"
        devices={{ [LOCAL_ID]: "Timonx的Mac Mini", [REMOTE_ID_1]: "书房主机" }}
        localId={LOCAL_ID}
        hub={null}
        sync={null}
        engines={["codex", "claude", "antigravity"]}
        model="gpt-5.4 · 高"
        pick={null}
        onPick={() => {}}
        onAddProject={() => {}}
      />,
    );

    expect(html).toContain("发起方 · 本机工作台 · 项目");
    expect(html).toContain("route-hub local");
    expect(html).toContain("本机工作台");
    expect(html).toContain("Timonx的Mac Mini");
    expect(html).toContain("route-hub-status\">在线");
    expect(html).toContain("route-hub-agents");
    expect(html).toContain('data-engine="codex"');
    expect(html).toContain('data-engine="claude"');
    expect(html).toContain('data-engine="antigravity"');

    // 右侧不得出现独立设备节点，只留项目节点
    expect(html).not.toContain("route-node device");
    expect(html).not.toContain("书房主机");
    expect(html).toContain("route-node project");
    expect(html).toContain("devpulse");
    expect(html).toContain("orbitly");
    // 未超出上限时不显示截断页脚，且不提示“台设备”
    expect(html).not.toContain("台设备");
  });

  test("个人空间遇到旧裸 ID（设备 67a1e0）时在中间工作台回退为「本机」，不展示裸 ID", () => {
    const html = renderToStaticMarkup(
      <LinkMap
        tasks={[]}
        briefs={{}}
        projects={[mkProject("p1", "devpulse")]}
        me="我"
        devices={{ [LOCAL_ID]: "设备 67a1e0" }}
        localId={LOCAL_ID}
        hub={null}
        sync={{ device_name: "设备 67a1e0" } as SyncStatus}
        engines={["codex"]}
        model="默认模型"
        pick={null}
        onPick={() => {}}
        onAddProject={() => {}}
      />,
    );

    expect(html).not.toContain("67a1e0");
    expect(html).not.toContain("设备 67a1e0");
    expect(html).toContain("route-hub-machine-name\">本机");
    expect(html).not.toContain("route-node device");
  });

  test("团队空间显示成员设备节点与项目节点，优先显示机器名，裸 ID/无名时回退本机或成员名", () => {
    const hub: HubState = {
      space_id: "team-1",
      team_id: "t-1",
      name: "研发协作空间",
      url: "https://hub.example.com",
      connected: true,
      user: { display_name: "彭工" },
    };
    const projects = [mkProject("p1", "devpulse")];
    const tasks = [
      mkTask("t1", "p1", "active"),
      mkTask("t2", "p1", "active"),
      mkTask("t3", "p1", "done"),
    ];
    const briefs = {
      t1: mkBrief("t1", LOCAL_ID, "codex"),
      t2: mkBrief("t2", REMOTE_ID_1, "claude", { kind: "desktop", name: "林工" }),
      t3: mkBrief("t3", REMOTE_ID_2, "gemini"),
    };

    // 1) 有真实机器名时显示机器名，裸 ID 的成员设备显示成员名，完全无名显示成员设备
    const htmlNamed = renderToStaticMarkup(
      <LinkMap
        tasks={tasks}
        briefs={briefs}
        projects={projects}
        me="彭工"
        devices={{
          [LOCAL_ID]: "Timonx的Mac Mini",
          [REMOTE_ID_1]: "设备 99ff11",
          [REMOTE_ID_2]: REMOTE_ID_2,
        }}
        localId={LOCAL_ID}
        hub={hub}
        sync={null}
        engines={["codex"]}
        model="gpt-5.4"
        pick={null}
        onPick={() => {}}
        onAddProject={() => {}}
      />,
    );

    expect(htmlNamed).toContain("发起方 · 成员设备 · 项目");
    expect(htmlNamed).toContain("研发协作空间");
    expect(htmlNamed).toContain("route-node device");
    expect(htmlNamed).toContain("Timonx的Mac Mini");
    expect(htmlNamed).toContain("林工");
    expect(htmlNamed).toContain("成员设备");
    expect(htmlNamed).toContain("devpulse");
    expect(htmlNamed).not.toContain("99ff11");
    expect(htmlNamed).not.toContain("aa2233");
    expect(htmlNamed).not.toContain("route-hub-machine");

    // 2) 团队空间本机无名/裸 ID 时回退显示「本机」
    const htmlLocalFallback = renderToStaticMarkup(
      <LinkMap
        tasks={[tasks[0]]}
        briefs={{ t1: briefs.t1 }}
        projects={projects}
        me="彭工"
        devices={{ [LOCAL_ID]: "设备 67a1e0" }}
        localId={LOCAL_ID}
        hub={hub}
        sync={null}
        engines={["codex"]}
        model="gpt-5.4"
        pick={null}
        onPick={() => {}}
        onAddProject={() => {}}
      />,
    );
    expect(htmlLocalFallback).toContain("route-node device");
    expect(htmlLocalFallback).toContain("<b>本机</b>");
    expect(htmlLocalFallback).not.toContain("67a1e0");
  });
});
