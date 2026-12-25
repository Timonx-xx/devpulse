// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { paneVar, Splitter, usePaneWidth } from "../src/components/Splitter";

(globalThis as any).IS_REACT_ACT_ENVIRONMENT = true;
const SIZE = { min: 200, max: 600, def: 300 };
let root: Root, host: HTMLDivElement;

function Pane(p: { edge?: "left" | "right"; scale?: number; limit?: () => number; current?: () => number }) {
  const [w, setW] = usePaneWidth("dp.testPane", SIZE);
  return <div id="box" style={paneVar("--w", w, SIZE)}><Splitter label="调整" cssVar="--w" size={SIZE} width={w} onCommit={setW} {...p} /></div>;
}
const mount = (p = {}) => act(async () => root.render(<Pane {...p} />));
const box = () => host.querySelector<HTMLElement>("#box")!;
const bar = () => host.querySelector<HTMLElement>('[role="separator"]')!;
const live = () => box().style.getPropertyValue("--w");
const fire = (type: string, x = 0) => act(async () => { bar().dispatchEvent(new PointerEvent(type, { bubbles: true, button: 0, clientX: x, pointerId: 1 })); });
const drag = async (from: number, to: number) => { await fire("pointerdown", from); await fire("pointermove", to); await fire("lostpointercapture", to); };

beforeEach(() => {
  const kv = new Map<string, string>();
  vi.stubGlobal("localStorage", { getItem: (k: string) => kv.get(k) ?? null, setItem: (k: string, v: string) => kv.set(k, v) });
  HTMLElement.prototype.setPointerCapture = vi.fn();
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});
afterEach(async () => { await act(async () => root.unmount()); host.remove(); vi.unstubAllGlobals(); });

it("拖动调整宽度并写入本机，重新打开后保留", async () => {
  await mount();
  expect(live()).toBe("");
  await drag(100, 180);
  expect(live()).toBe("380px");
  expect(localStorage.getItem("dp.testPane")).toBe("380");
  await act(async () => root.unmount());
  root = createRoot(host);
  await mount();
  expect(live()).toBe("380px");
});

it("宽度不越过最小值、最大值与容器上限", async () => {
  await mount();
  await drag(100, 2000);
  expect(live()).toBe("600px");
  await drag(100, -2000);
  expect(live()).toBe("200px");
  await mount({ limit: () => 420 });
  await drag(100, 2000);
  expect(live()).toBe("420px");
});

it("双击恢复默认宽度", async () => {
  await mount();
  await drag(100, 180);
  await act(async () => { bar().dispatchEvent(new MouseEvent("dblclick", { bubbles: true })); });
  expect(live()).toBe("");
  expect(localStorage.getItem("dp.testPane")).toBe("300");
});

it("右侧面板向左拖变宽，居中内容按两倍位移变化", async () => {
  await mount({ edge: "right" });
  await drag(500, 450);
  expect(live()).toBe("350px");
  await mount({ scale: 2 });
  await drag(500, 520);
  expect(live()).toBe("390px");
});

it("从实际显示宽度起拖，拖回原位不留下临时宽度", async () => {
  await mount({ current: () => 250 });
  await fire("pointerdown", 100);
  await fire("pointermove", 110);
  expect(live()).toBe("260px");
  await fire("pointermove", 150);
  await fire("lostpointercapture", 150);
  expect(live()).toBe("");
  expect(localStorage.getItem("dp.testPane")).toBeNull();
});
