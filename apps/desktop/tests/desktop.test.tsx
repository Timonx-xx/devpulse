// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { ClaimButtons } from "../src/components/ClaimButtons";
import { KbHealthPanel } from "../src/components/KbHealthPanel";
import { confirmOnce } from "../src/requirementSubmission";
import { api } from "../src/api";

vi.mock("../src/api", () => ({ api: { kbHealth: vi.fn() }, errText: String, onKbProgress: vi.fn(() => Promise.resolve(() => {})) }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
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
  localStorage.clear();
  vi.clearAllMocks();
});

test("重试复用同一键，存储中不含正文，确认成功后允许新批次", async () => {
  const calls: string[] = [];
  const body = { title: "内部需求文本" };
  const send = async ({ idempotency_key }: { idempotency_key: string }) => {
    calls.push(idempotency_key);
    if (calls.length === 1) throw Error("timeout");
    return "ok";
  };
  await expect(confirmOnce(["space", "project"], body, send)).rejects.toThrow("timeout");
  const slot = localStorage.key(0)!;
  expect(slot).not.toContain(body.title);
  expect(localStorage.getItem(slot)).toBe(calls[0]);
  await confirmOnce(["space", "other"], body, send);
  await confirmOnce(["space", "project"], body, send);
  expect(localStorage.length).toBe(0);
  await confirmOnce(["space", "project"], body, send);
  expect(calls[0]).toBe(calls[2]);
  expect(new Set(calls).size).toBe(3);
});

test("认领与认领并开工分别传递正确参数，请求期间防止连点", async () => {
  const onClaim = vi.fn();
  for (const [claiming, deleting] of [[false,false],[true,false],[false,true]]) {
    await act(() => root.render(<ClaimButtons {...{ claiming, deleting, onClaim }} />));
    const [claim, start] = container.querySelectorAll("button");
    expect(claim.textContent).toBe(claiming ? "认领中…" : "认领");
    expect(start.textContent).toContain("认领并让 Agent 开工");
    claim.click();
    start.click();
  }
  expect(onClaim.mock.calls).toEqual([[false], [true]]);
});

test("知识库健康度展示比例、展开排行、导航和失败后重载", async () => {
  const open = vi.fn(), category = vi.fn();
  const render = (version: number) => act(async () => {
    root.render(<KbHealthPanel projectId="p" version={version} onOpenDoc={open} onShowCategory={category} />);
  });
  const data: Awaited<ReturnType<typeof api.kbHealth>> = {
    total: 12, api_entries: 0, unreferenced: 1, fresh: 3, stale: 1, unlinked: 8, unknown: 0, long_docs: [], modules: null,
    categories: [{category: "guide", count: 12, stale: 1}],
    refs: Array.from({length: 11}, (_, i) => ({path: i+".md",title: "Doc"+i,category:"guide",uses: 1,links: 2})),
  };
  vi.mocked(api.kbHealth).mockRejectedValueOnce(Error("离线")).mockResolvedValue(data);
  await render(1);
  expect(container.textContent).toContain("统计失败");
  expect(container.textContent).toContain("离线");
  await render(2);
  expect(container.textContent).toContain("25%");
  expect(container.textContent).toContain("未绑定本机代码目录");
  expect(container.querySelectorAll(".kbh-ref")).toHaveLength(10);
  const buttons = [...container.querySelectorAll("button")];
  await act(() => buttons.find(b => b.textContent.includes("显示全部"))!.click());
  expect(container.querySelectorAll(".kbh-ref")).toHaveLength(11);
  container.querySelector<HTMLButtonElement>('[title="10.md"]')!.click();
  buttons.find(b => b.textContent.includes("查看全部"))!.click();
  expect(open).toHaveBeenCalledWith("10.md");
  expect(category).toHaveBeenCalledWith("all",true);
});
