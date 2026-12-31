// @vitest-environment happy-dom
import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { api, type UsageQuery, type UsageStats } from "../src/api";
import { SHARE_INITIAL_STATE, UsageShare, type UsageShareState } from "../src/overview/UsageShare";
// @ts-expect-error 截图工具的演示数据，纯 JS
import { usageStats } from "./visual/usage.mjs";

(globalThis as any).IS_REACT_ACT_ENVIRONMENT = true;
const PROJECTS = ["支付网关", "核心风控", "运营后台", "数据平台", "脚本工具", "前端组件库", "监控告警"];
const FULL: UsageStats = usageStats(Date.now(), { projects: PROJECTS, tasks: [["t1", "修复回调"]] });

let root: Root;
let host: HTMLElement;
let queries: UsageQuery[];
const commits = vi.fn();
const save = vi.fn();
const copy = vi.fn();
const back = vi.fn();

function Page({ initial = {} }: { initial?: Partial<UsageShareState> }) {
  const [state, setState] = useState<UsageShareState>({ ...SHARE_INITIAL_STATE, ...initial });
  return <UsageShare agents={[]} state={state} onChange={setState} onBack={back} />;
}
const mount = async (initial?: Partial<UsageShareState>) => { await act(async () => root.render(<Page initial={initial} />)); };
const button = (text: string) => [...document.querySelectorAll<HTMLElement>("button")].find((b) => b.textContent!.includes(text))!;
const click = async (el: HTMLElement) => { await act(async () => el.click()); };
const rows = () => [...host.querySelectorAll(".mm-row:not(.head)")];

beforeEach(() => {
  queries = [];
  vi.spyOn(api, "usageStats").mockImplementation(async (q) => { queries.push(q); return { ...FULL, buckets: q.edges.slice(1).map((_, i) => i + 1) }; });
  vi.spyOn(api, "usageCommitCount").mockImplementation(commits.mockResolvedValue({ count: 12, partial: false, failed: [] }));
  vi.spyOn(api, "saveUsageImage").mockImplementation(save.mockResolvedValue(true));
  vi.spyOn(api, "copyUsageImage").mockImplementation(copy.mockResolvedValue(undefined));
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.restoreAllMocks();
  commits.mockReset();
});

describe("用量分享页", () => {
  test("默认 30 天、按模型、项目名脱敏；切到按项目后只见首尾字", async () => {
    await mount();
    expect(queries.at(-1)!.edges).toHaveLength(31);
    expect(rows()).toHaveLength(6);
    expect(rows()[5].textContent).toContain("其他 2 组");
    await click(host.querySelector<HTMLElement>('[data-tab="project"]')!);
    expect(host.querySelector(".mm-card")!.textContent).not.toMatch(/支付网关|核心风控/);
    expect(host.querySelector(".mm-mask")!.getAttribute("aria-label")).toBe("支***关");
    await click(host.querySelector<HTMLElement>('[role="switch"]')!);
    expect(host.querySelector(".mm-card")!.textContent).toContain("支付网关");
  });

  test("查看全部按每页 6 项翻页，方向键切换标签后回到首页", async () => {
    await mount();
    await click(button("查看全部"));
    expect([rows().length, host.querySelector(".mm-paging span")!.textContent]).toEqual([6, "1 / 2"]);
    await click(host.querySelector<HTMLElement>('[aria-label="下一页"]')!);
    expect(rows()).toHaveLength(FULL.models.length - 6);
    expect(host.querySelector<HTMLButtonElement>('[aria-label="下一页"]')!.disabled).toBe(true);
    await act(async () => { host.querySelector(".mm-tabs")!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true })); });
    expect(host.querySelector('[data-tab="project"]')!.getAttribute("aria-selected")).toBe("true");
    expect(host.querySelector(".mm-paging span")!.textContent).toBe("Top 5 + 其他");
  });

  test("切换时间档重新查询；自定义日期无效时不能应用", async () => {
    await mount();
    await click(button("今天"));
    expect(queries.at(-1)!.edges).toHaveLength(25);
    const before = queries.length;
    await click(button("自定义"));
    expect(queries).toHaveLength(before);
    const from = host.querySelector<HTMLInputElement>('input[type="date"]')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(from, "2999-01-01");
      from.dispatchEvent(new Event("input", { bubbles: true }));
      from.dispatchEvent(new Event("change", { bubbles: true }));
    });
    expect(host.querySelector('[role="alert"]')).not.toBeNull();
    expect((button("应用") as HTMLButtonElement).disabled).toBe(true);
  });

  test("按 Agent 筛选时不扫描提交并显示横线，底栏写明范围", async () => {
    await mount({ filter: { ...SHARE_INITIAL_STATE.filter, engine: "codex" } });
    expect(queries.at(-1)!.filter.engine).toBe("codex");
    expect(commits).not.toHaveBeenCalled();
    expect([...host.querySelectorAll(".mm-metrics b")].map((b) => b.textContent)[2]).toBe("—");
    expect(host.querySelector(".mm-stub span")!.textContent).toBe("本机个人用量 · 仅 Codex");
  });

  test("按项目筛选时，脱敏状态下底栏不泄露项目全名", async () => {
    await mount({ filter: { ...SHARE_INITIAL_STATE.filter, project: "k0" } });
    expect(host.querySelector(".mm-stub span")!.textContent).toBe("本机个人用量 · 仅 支***关");
    expect(commits.mock.calls[0][3]).toBe("k0");
  });

  test("复制、保存只在本页提供，返回按钮始终可用", async () => {
    await mount();
    await click(button("返回用量"));
    expect(back).toHaveBeenCalledTimes(1);
    vi.mocked(api.usageStats).mockRejectedValueOnce("数据库被占用");
    await act(async () => root.unmount());
    root = createRoot(host);
    await mount();
    expect(button("返回用量")).toBeTruthy();
  });

  test("没有任何记录时给出入口；查询失败可重试", async () => {
    vi.mocked(api.usageStats).mockResolvedValueOnce({ ...FULL, first_at: null });
    await mount();
    expect(host.textContent).toContain("还没有用量记录");
    await act(async () => root.unmount());
    root = createRoot(host);
    vi.mocked(api.usageStats).mockRejectedValueOnce("数据库被占用");
    await mount();
    expect(host.textContent).toContain("数据库被占用");
    await click(button("重试"));
    expect(host.querySelector(".mm-card")).not.toBeNull();
  });

  test("提交数未读完前不能导出，避免图里缺数", async () => {
    let done!: (v: any) => void;
    commits.mockReset();
    vi.mocked(api.usageCommitCount).mockImplementation(() => new Promise((r) => { done = r; }));
    await mount();
    expect((button("保存图片") as HTMLButtonElement).disabled).toBe(true);
    await act(async () => done({ count: 1, partial: false, failed: [] }));
    expect((button("保存图片") as HTMLButtonElement).disabled).toBe(false);
  });
});
