// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { Overflow, ViewTabs } from "../src/components/Toolbar";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
let el: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
beforeEach(() => { el = document.body.appendChild(document.createElement("div")); root = createRoot(el); });
afterEach(async () => { await act(async () => root.unmount()); el.remove(); });
const resize = (w: number) => act(async () => { Object.assign(window, { innerWidth: w }); window.dispatchEvent(new Event("resize")); });

test("视图切换在窄窗折叠为下拉，变宽后恢复分段", async () => {
  await resize(1400);
  const onChange = vi.fn();
  await act(async () => root.render(<ViewTabs label="视图" value="a" foldBelow={700} onChange={onChange}
    items={[{ key: "a", label: "文档", count: 2 }, { key: "b", label: "历史" }, { key: "c", label: "停用项", disabled: true }]} />));
  expect([...el.querySelectorAll(".seg button")].map((b) => b.textContent)).toEqual(["文档2", "历史", "停用项"]);
  await resize(640);
  expect(el.querySelector(".seg")).toBeNull();
  await act(async () => el.querySelector<HTMLElement>(".select")!.click());
  const opts = [...document.querySelectorAll<HTMLElement>("[role=option]")];
  expect(opts.map((o) => o.textContent)).toEqual(["文档（2）", "历史"]);
  await act(async () => opts[1].click());
  expect(onChange).toHaveBeenCalledWith("b");
  await resize(1400);
  expect(el.querySelector(".seg")).not.toBeNull();
});

test("溢出菜单只列可用项，没有可用项时不显示按钮", async () => {
  const run = vi.fn();
  await act(async () => root.render(<Overflow items={[false, { icon: "plus", label: "新建条目…", onClick: run }]} />));
  await act(async () => el.querySelector<HTMLElement>("[aria-label=更多操作]")!.click());
  const items = [...document.querySelectorAll<HTMLElement>("[role=menuitem]")];
  expect(items.map((i) => i.textContent)).toEqual(["新建条目…"]);
  await act(async () => items[0].click());
  expect(run).toHaveBeenCalledOnce();
  await act(async () => root.render(<Overflow items={[false, null]} />));
  expect(el.querySelector("button")).toBeNull();
});
