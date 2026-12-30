// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
const { known, args } = vi.hoisted(() => ({ known: {} as Record<string, (...a: any[]) => unknown>, args: {} as Record<string, unknown[][]> }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("../src/api", async (orig) => ({
  ...(await orig<typeof import("../src/api")>()),
  api: new Proxy({}, { get: (_, k: string) => async (...a: unknown[]) => { (args[k] ??= []).push(a); return known[k]?.(...a) ?? null; } }),
}));

import { SearchPanel } from "../src/components/SearchPanel";
import { NO_FILTERS, searchGroups, type SearchHit } from "../src/search";
import { actions, getState } from "../src/store";

const now = Date.now();
const task = (id: string, o: object = {}) => ({ id, status: "done", project_id: "p1", space_id: "t", title: id, title_source: "user", scratch: false, pinned: false, archived_at: null, last_activity_at: now, created_at: 1, updated_at: 1, rev: 1, ...o });
const brief = (task_id: string, o: object = {}) => ({ task_id, engine: "codex", model: null, exec_device: "here", branch: null, turns: 2, turn_status: "completed", started_at: null, ended_at: null, failure_message: null, ...o });
const feishu = (id: string, o: object = {}) => ({ id, binding_id: "b1", project_id: "p1", table_name: "缺陷", source_kind: "record", item_type: "bug", title: id, content: "", author_name: null, mentioned_me: true, status: "open", source_closed: false, raw_meta: null, source_updated_at: now, updated_at: now, ...o });

let el: HTMLDivElement;
let root: Root;
const close = vi.fn();
const panel = () => document.querySelector<HTMLElement>(".sp")!;
const titles = () => [...panel().querySelectorAll(".sp-row .sp-t b")].map((x) => x.textContent);
const groups = () => [...panel().querySelectorAll(".sp-h")].map((x) => [...x.children].map((c) => c.textContent).join(" "));
const selected = () => panel().querySelector("[aria-selected=true] .sp-t b")?.textContent;
const wait = (ms = 0) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const mount = async (source?: "feishu") => { await act(async () => root.render(<SearchPanel source={source} onClose={close} />)); await wait(200); };
const key = (k: string) => act(async () => { document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: k, bubbles: true, cancelable: true })); });
const type = async (v: string) => {
  const input = panel().querySelector("input")!;
  await act(async () => { Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, v); input.dispatchEvent(new Event("input", { bubbles: true })); });
  await wait(300);
};
const click = (text: string) => act(async () => { [...panel().querySelectorAll<HTMLElement>("button, label")].find((b) => b.textContent!.includes(text))!.click(); });

beforeEach(async () => {
  vi.useFakeTimers({ now });
  localStorage.clear();
  close.mockClear();
  for (const o of [known, args]) for (const k of Object.keys(o)) delete o[k];
  Object.assign(known, {
    appInfo: () => ({ device_id: "here", os: "macos" }),
    listTasks: () => [
      task("登录修复", { status: "active", last_activity_at: now - 9e6 }), task("导出报表", { last_activity_at: now - 1e6 }),
      task("等待确认的任务", { status: "attention", last_activity_at: now - 9e7 }), task("旧任务", { archived_at: 5 }),
    ],
    taskBriefs: () => [brief("登录修复", { turn_status: "running", engine: "claude" }), brief("导出报表", { branch: "feat/export" }), brief("等待确认的任务", { turn_status: "waiting_input" }), brief("旧任务")],
    listProjects: () => [{ id: "p1", name: "甲项目", space_id: "t", hub_project_id: "h1", local_path: "/tmp/a" }],
    listSpaces: () => [{ id: "t", kind: "team", name: "示例团队" }], pendingApprovals: () => [], agentsList: () => [],
    hubSpaces: () => [{ space_id: "t", connected: true, name: "示例团队", url: "", user: { id: "me" } }],
    feishuMentionSources: () => [{ project_id: "p1", project_name: "甲项目", binding_id: "b1", title: "缺陷表", count: 1 }],
    feishuListItems: () => [feishu("登录白屏"), feishu("已完结", { source_closed: true }), feishu("别人的", { mentioned_me: false }), feishu("忽略的", { status: "dismissed" })],
    taskGitMarks: () => ({ "导出报表": { state: "merged", branch: "feat/export", target_ref: "main", dirty_files: 0, commits_ahead: 0 } }),
    taskGlance: () => ({ branch: "feat/export", files: 2, additions: 12, deletions: 3, commits: 1, last_commit: null }),
    kbSearch: () => [{ path: "docs/guide.md", line: 3, snippet: "登录说明", title: "登录指南", category: "guide" }, { path: ".ai/rules.md", line: 1, snippet: "登录规范", title: "登录规范", category: "rule" }],
    hub: (_m: string, path: string) => path.includes("box=pool") ? { capsules: [{ id: "c1", no: 1, title: "缺陷：登录失败", body: "", from_user: "u2", from_name: "小林", to_user: null, to_name: null, project_id: "h1", status: "pool", category: "bug", created_at: 1, updated_at: 1 }] }
      : path.includes("box=inbox") ? { capsules: [{ id: "c2", no: 2, title: "接力：登录改造", body: "", from_user: "u2", from_name: "小林", to_user: "me", to_name: "我", project_id: "h1", status: "accepted", category: "relay", created_at: 1, updated_at: now }] }
      : path.includes("/api/store/items") ? { items: [{ id: "s1", kind: "rule", name: "登录约定", summary: "", author_id: "me", author_name: "我", project_id: null, project_name: null, latest_version: 1, status: "listed", updated_at: now }], has_more: false } : { capsules: [] },
  });
  await actions.refresh();
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});
afterEach(async () => { await act(async () => root.unmount()); el.remove(); vi.useRealTimers(); });

test("任务按 与我相关 > 运行中 > 最近活跃 排序，默认不含已归档，并标出运行与合并状态", async () => {
  await mount();
  expect(titles().slice(0, 3)).toEqual(["等待确认的任务", "登录修复", "导出报表"]);
  expect(groups()[0]).toBe("任务 3");
  const row = (t: string) => [...panel().querySelectorAll(".sp-row")].find((r) => r.textContent!.includes(t))!;
  expect(row("登录修复").querySelector(".sp-run")).not.toBeNull();
  expect(row("登录修复").querySelector(".sp-dot.run")).not.toBeNull();
  expect(row("导出报表").querySelector("[aria-label=分支已合并]")).not.toBeNull();
  expect(row("登录修复").querySelector("[aria-label=分支已合并]")).toBeNull();
  await act(async () => { panel().querySelector<HTMLElement>(".sp-more-f")!.click(); });
  await click("包含已归档");
  expect(titles()).toContain("旧任务");
});

test("一次搜索覆盖全部来源：分支与 Agent 可搜，胶囊先列与我相关的再列待认领，规范排在知识库最前", async () => {
  await mount();
  await type("登录");
  expect(groups()).toEqual(["任务 1", "协作胶囊 2", "飞书待处理 1", "知识库 2", "共享中心 1"]);
  expect(titles()).toEqual(["登录修复", "接力：登录改造", "缺陷：登录失败", "登录白屏", "登录规范", "登录指南", "登录约定"]);
  expect(panel().querySelector("[role=status]")!.textContent).toBe("7 项结果");
  await type("feat/export");
  expect(titles()).toContain("导出报表");
  await type("claude");
  expect(titles()[0]).toBe("登录修复");
  await type("登录");
  await act(async () => { panel().querySelector<HTMLElement>(".sp-more-f")!.click(); });
  await click("只看与我相关");
  expect(titles()).toEqual(["接力：登录改造", "登录白屏", "登录约定"]);
});

test("键盘上下循环选择、回车打开、Esc 关闭；输入法组词中的回车不打开", async () => {
  await mount();
  expect(selected()).toBe("等待确认的任务");
  await key("ArrowDown");
  expect(selected()).toBe("登录修复");
  await key("ArrowUp"); await key("ArrowUp");
  expect(selected()).toBe(titles().at(-1));
  await key("ArrowDown"); await key("ArrowDown"); await key("ArrowDown");
  expect(selected()).toBe("导出报表");
  await act(async () => { document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, isComposing: true })); });
  expect(close).not.toHaveBeenCalled();
  await key("Enter");
  expect(close).toHaveBeenCalledTimes(1);
  expect(getState().view).toEqual({ kind: "task", id: "导出报表" });
  await key("Escape");
  expect(close).toHaveBeenCalledTimes(2);
});

test("零提交或有未提交改动的分支不标已合并，即使 Git 认为它已包含在主干", async () => {
  known.projectHistoryBranches = () => [{ name: "feat/export", merged: true, remote: false }];
  for (const marks of [{}, { "导出报表": { state: "dirty", branch: "feat/export", target_ref: "main", dirty_files: 2, commits_ahead: 0 } }]) {
    known.taskGitMarks = () => marks;
    await act(async () => { await actions.refresh(); });
    await mount();
    await key("ArrowDown"); await key("ArrowDown");
    await wait(200);
    expect(panel().querySelector(".sp-p")!.textContent).toContain("导出报表");
    expect(panel().querySelector("[aria-label=分支已合并]")).toBeNull();
    expect(panel().textContent).not.toContain("分支已合并");
    await act(async () => root.unmount());
    root = createRoot(el);
  }
});

test("预览显示合并分支、增删行、项目、环境、轮次，并可打开或分叉", async () => {
  await mount();
  await key("ArrowDown"); await key("ArrowDown");
  await wait(200);
  const text = panel().querySelector(".sp-p")!.textContent!;
  for (const s of ["导出报表", "分支已合并", "+12", "−3", "feat/export", "甲项目", "2 轮", "打开任务"]) expect(text).toContain(s);
  known.taskFork = () => { throw new Error("示例失败"); };
  await click("分叉会话");
  expect(args.taskFork).toEqual([["导出报表"]]);
  expect(close).not.toHaveBeenCalled();
});

test("从黄灯打开时预填飞书待处理，只列未完结的 @我；回车直达该条", async () => {
  await mount("feishu");
  expect(titles()).toEqual(["登录白屏"]);
  await key("Enter");
  expect(getState().view).toMatchObject({ kind: "feishu", projectId: "p1", itemId: "登录白屏", mentions: true });
});

test("某个来源读取失败不影响其他来源，并在底部说明", async () => {
  known.hub = () => { throw new Error("连不上"); };
  await mount();
  expect(titles()).toContain("登录修复");
  expect(panel().querySelector(".sp-warn")!.textContent).toBe("协作胶囊、共享中心暂时读不到");
});

test("组内顺序：与我相关 > 待认领 > 运行中 > 最近活跃", () => {
  const hit = (key: string, o: Partial<SearchHit>) => ({ key, title: "", text: "", projectId: null, project: "", at: 0, status: null, mine: false, first: false, archived: false, ref: { source: "capsule" }, ...o }) as SearchHit;
  const hits = [hit("recent", { at: now }), hit("running", { status: "running" }), hit("pool", { first: true }), hit("mine", { mine: true }), hit("mine-pool", { mine: true, first: true })];
  expect(searchGroups(hits, "", NO_FILTERS, now)[0].hits.map((h) => h.key)).toEqual(["mine-pool", "mine", "pool", "running", "recent"]);
});

test("筛选项不适用的来源不显示", () => {
  const hit = (source: string, o: Partial<SearchHit>) => ({ key: source, title: "", text: "", projectId: "p", project: "", at: now, status: null, mine: false, first: false, archived: false, ref: { source }, ...o }) as SearchHit;
  const hits = [hit("task", { engine: "codex", device: "d", status: "done", at: now - 3 * 864e5 }), hit("capsule", { category: "bug", status: "todo" }), hit("doc", { at: null }), hit("store", { projectId: null })];
  const keys = (f: object) => searchGroups(hits, "", { ...NO_FILTERS, ...f }, now).map((g) => g.key);
  expect(keys({})).toEqual(["task", "capsule", "doc", "store"]);
  expect(keys({ agent: "codex" })).toEqual(["task"]);
  expect(keys({ device: "x" })).toEqual([]);
  expect(keys({ category: "bug" })).toEqual(["capsule"]);
  expect(keys({ period: "1" })).toEqual(["capsule", "store"]);
  expect(keys({ status: "todo" })).toEqual(["capsule"]);
  expect(keys({ project: "p" })).toEqual(["task", "capsule", "doc"]);
});

test("搜「飞书绑定」给出直达设置的命令，回车即可打开；其他词不出现", async () => {
  await mount();
  await type("导出");
  expect(panel().querySelector(".sp-cmd")).toBeNull();
  await type("飞书绑定");
  expect(panel().querySelector(".sp-cmd")!.textContent).toContain("飞书绑定与诊断");
  await key("Enter");
  expect(close).toHaveBeenCalled();
  expect(getState().view).toMatchObject({ kind: "settings", pane: "feishu" });
});

test("在任务页搜「导出」给出导出当前会话的命令，执行后读取该任务；其他页面不出现", async () => {
  await act(async () => { actions.go({ kind: "overview" }); });
  await mount();
  await type("导出");
  expect(panel().textContent).not.toContain("导出当前会话");
  await act(async () => root.unmount());
  root = createRoot(el);
  await act(async () => { actions.go({ kind: "task", id: "导出报表" }); });
  await mount();
  await type("导出");
  known.taskDetail = () => { throw new Error("示例失败"); };
  await act(async () => { panel().querySelector<HTMLElement>(".sp-cmd")!.click(); });
  expect(close).toHaveBeenCalled();
  expect(args.taskDetail?.at(-1)).toEqual(["导出报表"]);
});
