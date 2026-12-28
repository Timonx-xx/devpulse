// @vitest-environment happy-dom
import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(async () => {}) }));
vi.mock("../src/store", () => ({ toast: vi.fn(), toastError: vi.fn() }));
vi.mock("../src/api", () => ({ errText: String }));

import { openUrl } from "@tauri-apps/plugin-opener";
import { FeishuDocProbeField } from "../src/components/FeishuDocProbeField";

let container: HTMLDivElement;
let root: Root;
const URL1 = "https://acme.feishu.cn/base/app_1";
const probe = vi.fn();
const onState = vi.fn();
const text = () => container.textContent ?? "";
const button = (t: string) => [...container.querySelectorAll("button")].find((b) => b.textContent?.includes(t));
const tick = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));
const res = (over = {}) => ({ ok: true, status: "ok", doc_type: "base", title: "缺陷跟踪表", subtable_count: 3, can_write: true, error_code: null, detail: null, fix_url: null, ...over });
function Host(props: Partial<Parameters<typeof FeishuDocProbeField>[0]>) {
  const [v, setV] = useState("");
  return <FeishuDocProbeField botName="小助手" canOpenConsole probe={probe} onState={onState} {...props} value={v} onChange={setV} />;
}
const paste = async (v: string) => {
  const input = container.querySelector("input")!;
  await act(async () => { Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, v); input.dispatchEvent(new Event("input", { bubbles: true })); });
};
const last = () => onState.mock.calls.at(-1)![0];

beforeEach(() => {
  vi.useFakeTimers();
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
});
afterEach(async () => { await act(async () => root.unmount()); container.remove(); vi.clearAllMocks(); vi.useRealTimers(); });

test("粘贴链接停顿即自动核验，显示标题、子表数和读写权限", async () => {
  probe.mockResolvedValue(res());
  await act(async () => root.render(<Host />));
  expect(text()).toContain("添加文档应用");
  expect(button("复制机器人名")).toBeTruthy();
  await paste("随便写的");
  await tick(600);
  expect(probe).not.toHaveBeenCalled();
  await paste(URL1);
  await tick(500);
  expect(probe).toHaveBeenCalledTimes(1);
  expect(text()).toContain("已识别《缺陷跟踪表》（含 3 张子表 · 可读写）");
  expect(last()).toBe("ok");
});

test("没加机器人时给出直达文档的按钮，处理后重新检测即通过", async () => {
  probe.mockResolvedValueOnce(res({ ok: false, status: "missing_collaborator", title: null, error_code: "91403" })).mockResolvedValueOnce(res({ can_write: false }));
  await act(async () => root.render(<Host />));
  await paste(URL1);
  await tick(500);
  expect(last()).toBe("blocked");
  expect(text()).toContain("还没在这篇文档里看到「小助手」");
  expect(text()).not.toMatch(/协作者|91403/);
  await act(async () => button("打开这篇文档去添加")!.click());
  expect(openUrl).toHaveBeenCalledWith(URL1);
  await act(async () => button("我已处理，重新检测")!.click());
  await tick(0);
  expect(text()).toContain("只能查看");
  expect(last()).toBe("ok");
});

test("机器人缺读取权限：本机用户与管理员可去补权限，普通成员只看到找管理员", async () => {
  probe.mockResolvedValue(res({ ok: false, status: "missing_app_scope", fix_url: "https://open.feishu.cn/app/cli_1/auth" }));
  await act(async () => root.render(<Host scopesJson={{ a: 1 }} />));
  await paste(URL1);
  await tick(500);
  expect(button("保留原机器人，去补开权限")).toBeTruthy();
  expect(button("复制权限清单")).toBeTruthy();
  await act(async () => root.render(<Host key="m" canOpenConsole={false} scopesJson={{ a: 1 }} />));
  await paste(URL1);
  await tick(500);
  expect(text()).toContain("请团队管理员");
  expect(text()).not.toMatch(/飞书后台|开放平台/);
  expect(button("复制权限清单")).toBeUndefined();
});

test("旧版团队中心没有核验接口或网络失败时不阻断关联；换链接后旧结果作废", async () => {
  probe.mockRejectedValueOnce("404 Not Found");
  await act(async () => root.render(<Host />));
  await paste(URL1);
  await tick(500);
  expect(last()).toBe("unknown");
  expect(text()).toContain("可以直接关联");

  let slow!: (v: unknown) => void;
  probe.mockReturnValueOnce(new Promise((r) => { slow = r; })).mockResolvedValueOnce(res({ title: "新表" }));
  await paste(URL1 + "2");
  await tick(500);
  await paste(URL1 + "3");
  await tick(500);
  await act(async () => slow(res({ title: "旧表" })));
  expect(text()).toContain("新表");
  expect(text()).not.toContain("旧表");
});
