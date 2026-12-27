// @vitest-environment happy-dom
import { expect, test, vi } from "vitest";
import { codeHtml, copySnippet, outputPreview } from "../src/components/CodeBlock";
test("高亮保留复制原文，不能注入标签；截断二进制与长输出", async () => {
  const source = 'const x = "<img onerror=bad>";';
  const el = document.createElement("div");
  el.innerHTML = codeHtml(source,"ts");
  expect(el.querySelector(".hljs-keyword")).toBeTruthy();
  expect(el.querySelector("img")).toBeNull();
  const write = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
  await copySnippet(el.querySelector("button")!);
  expect(write).toHaveBeenCalledWith(source);
  expect(outputPreview("abc\0x")).toContain("二进制");
  expect(outputPreview("x\n".repeat(300))).toContain("已截断");
  expect(outputPreview("x".repeat(20000))).toContain("已截断");
});

import { act } from "react";
import { createRoot } from "react-dom/client";
import { AttachStrip } from "../src/components/Attach";
import { api } from "../src/api";
import { Markdown } from "../src/components/Markdown";

test("图片点击放大，视频按需读取，超限附件不触发读取", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const el = document.createElement("div");
  const root = createRoot(el);
  const preview = vi.spyOn(api,"attachPreview").mockImplementation(async path => path.endsWith(".mp4") ? "data:video/mp4;base64,AAAA" : "data:image/png;base64,AAAA");
  try {
    await act(async () => root.render(<AttachStrip list={[
      { name:"a.png",path:"a.png",kind:"image",size:100 },
      { name:"b.mp4",path:"b.mp4",kind:"file",size:100 },
      { name:"c.mp4",path:"c.mp4",kind:"file",size:30*1048576 },
    ]}/>));
    expect(preview).toHaveBeenCalledTimes(1);
    expect(el.textContent).toContain("超过 20 MB");
    for (const [index,tag] of ["img","video"].entries()) {
      await act(async () => el.querySelectorAll<HTMLButtonElement>(".preview-trigger")[index].click());
      expect(document.querySelector('[role="dialog"] ' + tag)).toBeTruthy();
      await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="关闭"]')!.click());
    }
    expect(preview).toHaveBeenCalledTimes(2);
    await act(async () => root.render(<Markdown inThread text={'~~~cmd\necho hello\n~~~\n<script>bad()</script>'} />));
    expect(el.querySelector("script")).toBeNull();
    expect(el.querySelector(".copy-code")).toBeTruthy();
  } finally {
    await act(async () => root.unmount());
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});
