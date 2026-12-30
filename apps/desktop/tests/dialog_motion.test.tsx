// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, test, vi } from "vitest";
import { installSegMotion } from "../src/segMotion";
import { Dialog } from "../src/components/Dialog";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

const openThenClose = async (motion: boolean) => {
  vi.stubGlobal("matchMedia", (q: string) => ({ matches: q.includes("no-preference") === motion }));
  window.matchMedia = globalThis.matchMedia;
  vi.useFakeTimers();
  const root = createRoot(document.body.appendChild(document.createElement("div")));
  await act(async () => root.render(<Dialog title="标题" onClose={() => {}}><p id="x">内容</p></Dialog>));
  await act(async () => root.render(null));
};

test("关闭后只留不可操作的副本淡出，结束即移除", async () => {
  await openThenClose(true);
  const ghost = document.querySelector<HTMLElement>(".scrim.leaving")!;
  expect(ghost.getAttribute("aria-hidden")).toBe("true");
  expect(ghost.querySelector("[role=dialog], [id]")).toBeNull();
  vi.advanceTimersByTime(200);
  expect(document.querySelector(".scrim")).toBeNull();
});

test("系统减弱动态效果时直接消失", async () => {
  await openThenClose(false);
  expect(document.querySelector(".scrim")).toBeNull();
});

test.each([[false, 1], [true, 0]])("分段切换：减弱动效=%s 时滑动 %i 次，点当前项不动", async (still, times) => {
  vi.stubGlobal("matchMedia", (q: string) => ({ matches: q.includes("reduce") === still }));
  window.matchMedia = globalThis.matchMedia;
  const seg = document.body.appendChild(document.createElement("div"));
  seg.innerHTML = '<button class="on">甲</button><button>乙</button>';
  seg.className = "seg";
  const [a, b] = [...seg.children] as HTMLElement[];
  const animate = vi.fn();
  a.animate = b.animate = animate as never;
  const stop = installSegMotion();
  a.className = "on x";
  await new Promise((r) => setTimeout(r, 0));
  expect(animate).not.toHaveBeenCalled();
  a.className = ""; b.className = "on";
  await new Promise((r) => setTimeout(r, 0));
  expect(animate).toHaveBeenCalledTimes(times);
  stop(); seg.remove();
});
