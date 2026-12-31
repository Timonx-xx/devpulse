// @vitest-environment happy-dom
import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { api, type ProjectView, type TurnActivity } from "../src/api";
import { Usage, USAGE_INITIAL_STATE, type UsageViewState } from "../src/overview/Usage";

(globalThis as any).IS_REACT_ACT_ENVIRONMENT = true;

const row = (o: Partial<TurnActivity>, total: number | null = 1000): TurnActivity => ({
  purpose: "turn", task_id: "t1", project_id: "p1", project_key: "repo-1", engine: "codex", exec_device: "dev1", task_status: "done", status: "completed",
  created_at: Date.now(), started_at: Date.now() - 60_000, ended_at: Date.now(),
  usage: total === null ? null : { turn_id: "", model: "gpt-5.4", effort: "high", input: total * 0.8, cached: total * 0.4, output: total * 0.2, reasoning: 0, total, calls: 1 } as TurnActivity["usage"],
  ...o,
});

let root: Root;
let host: HTMLElement;
const share = vi.fn();
const projects = [{ id: "p1", name: "支付网关" }] as ProjectView[];

function Page({ initial = {} }: { initial?: Partial<UsageViewState> }) {
  const [state, setState] = useState<UsageViewState>({ ...USAGE_INITIAL_STATE, ...initial });
  return <Usage projects={projects} agents={[]} devices={{}} localId="dev1" state={state} onChange={setState} onShare={share} />;
}
const mount = async (rows: TurnActivity[], initial?: Partial<UsageViewState>) => {
  vi.spyOn(api, "turnActivity").mockResolvedValue(rows);
  await act(async () => root.render(<Page initial={initial} />));
};
const button = (text: string) => [...host.querySelectorAll<HTMLElement>("button")].find((b) => b.textContent!.includes(text))!;

beforeEach(() => {
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.restoreAllMocks();
  share.mockReset();
});

describe("用量页", () => {
  test("保持原有布局，不出现数据卡与导出按钮", async () => {
    await mount([row({})]);
    expect(host.querySelector(".mm")).toBeNull();
    expect(host.querySelectorAll(".us-stack > *")).toHaveLength(4);
    expect(host.querySelector('[aria-label="分组"]')).not.toBeNull();
    expect(host.textContent).not.toMatch(/复制图片|保存图片|显示完整项目名/);
  });

  test("最近几天没用时，热力图的连续使用不归零", async () => {
    const at = (d: number) => { const t = new Date(); t.setHours(12, 0, 0, 0); t.setDate(t.getDate() - d); return t.getTime(); };
    await mount([3, 4, 5].map((d) => row({ task_id: `t${d}`, created_at: at(d) })));
    expect(host.textContent).toContain("连续使用 3 天");
  });

  test("辅助调用只计 Token，不算任务和回合", async () => {
    await mount([row({}), row({ purpose: "side_chat", task_id: "", status: "failed" }, 500)]);
    const text = host.querySelector(".us-stack")!.textContent!;
    expect(text).toContain("1个任务运行过");
    expect(text).toContain("1,500");
    expect(text).toContain("0 轮");
    expect(text).not.toContain("轮有记录");
  });

  test("有回合缺用量时照常提示，辅助调用不混入", async () => {
    await mount([row({}), row({ task_id: "t2" }, null), row({ purpose: "kb_qa", task_id: "" })]);
    expect(host.textContent).toContain("2 轮中有 1 轮有记录");
  });

  test("分享带上时间范围、Agent 与项目，项目换成分享页的分组键，默认脱敏", async () => {
    await mount([row({})], { range: "month", filter: { agent: "codex", deviceId: "", projectId: "p1" } });
    await act(async () => button("分享").click());
    expect(share).toHaveBeenCalledWith({ range: "30", custom: null, showNames: false, filter: { engine: "codex", project: "repo-1", space: null, purpose: null } });
  });

  test("没有筛选时分享全部；临时任务对应空分组", async () => {
    await mount([row({ project_id: null, project_key: null })]);
    await act(async () => button("分享").click());
    expect(share.mock.lastCall![0]).toMatchObject({ range: "7", filter: { engine: null, project: null } });
    await act(async () => root.unmount());
    root = createRoot(host);
    await mount([row({ project_id: null, project_key: null })], { filter: { agent: "", deviceId: "", projectId: "__scratch__" } });
    await act(async () => button("分享").click());
    expect(share.mock.lastCall![0].filter.project).toBe("");
  });
});
