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
