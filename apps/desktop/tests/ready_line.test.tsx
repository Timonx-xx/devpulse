// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { api } from "../src/api";
import { ReadyLine } from "../src/components/ReadyLine";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

let el: HTMLDivElement;
let root: Root;
beforeEach(() => {
  el = document.createElement("div");
  document.body.append(el);
  root = createRoot(el);
});
afterEach(async () => {
  await act(async () => root.unmount());
  el.remove();
  vi.restoreAllMocks();
});
const base = { projectId: "p1", localPath: null as string | null, scratch: false, agentName: "Codex", ready: true as boolean | null, onBind: () => {} };

test("显示本地目录、当前分支与 Agent 状态，悬停看全路径，回到窗口时刷新分支", async () => {
  const spy = vi.spyOn(api, "gitCurrentBranch").mockResolvedValueOnce("main").mockResolvedValue("feat/login");
  await act(async () => root.render(<ReadyLine {...base} localPath={"D:\\work\\shop-web"} />));
  expect(spy).toHaveBeenCalledWith("project:p1");
  expect(el.querySelector(".nt-path")!.getAttribute("title")).toBe("D:\\work\\shop-web");
  expect(el.querySelector(".nt-path-t")!.textContent).toBe("\\shop-web");
  expect(el.textContent).toBe("D:\\work\\shop-webmainCodex 已就绪");
  await act(async () => { window.dispatchEvent(new Event("focus")); });
  expect(el.textContent).toContain("feat/login");
});

test("未绑定时显示紧凑单行提示与绑定/知识库入口；非 Git 目录不显示分支；检测中不下结论", async () => {
  const onBind = vi.fn();
  const onOpenDocs = vi.fn();
  const spy = vi.spyOn(api, "gitCurrentBranch").mockRejectedValue("不是 git 仓库");
  await act(async () => root.render(<ReadyLine {...base} ready={false} onBind={onBind} onOpenDocs={onOpenDocs} />));
  expect(el.querySelector('[data-testid="nt-unbound-inline"]')).not.toBeNull();
  expect(el.textContent).toContain("未绑定本地目录（仅分析与问答）");
  expect(el.textContent).toContain("Codex 未就绪");
  const buttons = [...el.querySelectorAll("button")];
  await act(async () => buttons[0]!.click());
  expect(onBind).toHaveBeenCalledTimes(1);
  await act(async () => buttons[1]!.click());
  expect(onOpenDocs).toHaveBeenCalledTimes(1);
  expect(spy).not.toHaveBeenCalled();
  await act(async () => root.render(<ReadyLine {...base} localPath="/work/notes" ready={null} />));
  expect(el.textContent).toBe("/work/notes");
  expect(el.querySelector(".nt-branch")).toBeNull();
});
