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
const base = { projectId: "p1", localPath: null as string | null, machine: "开发机", scratch: false, agentName: "Codex", ready: true as boolean | null, onBind: () => {} };

test("写明本机、分支与隔离工作区，路径只在悬停提示；回到窗口时刷新分支", async () => {
  const spy = vi.spyOn(api, "gitCurrentBranch").mockResolvedValueOnce("main").mockResolvedValue("feat/login");
  await act(async () => root.render(<ReadyLine {...base} localPath={"D:\\work\\shop-web"} />));
  expect(spy).toHaveBeenCalledWith("project:p1");
  expect(el.textContent).toBe("开发机main隔离工作区（自动建分支）");
  expect(el.querySelector(".nt-seg")!.getAttribute("title")).toBe("D:\\work\\shop-web");
  expect(el.querySelector(".nt-direct")).toBeNull();
  await act(async () => { window.dispatchEvent(new Event("focus")); });
  expect(el.textContent).toContain("feat/login");
  // 没有隔离时换成醒目文字
  await act(async () => root.render(<ReadyLine {...base} localPath={"D:\\work\\shop-web"} inPlace />));
  expect(el.querySelector(".nt-direct")!.textContent).toBe("直接改当前目录");
  expect(el.textContent).not.toContain("隔离工作区");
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
  expect(el.textContent).toBe("开发机");
  expect(el.querySelector(".nt-branch")).toBeNull();
});
