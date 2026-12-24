import { renderToStaticMarkup } from "react-dom/server";
import { expect, test } from "vitest";
import { ENGINES } from "../src/agent";
import { AgentMark } from "../src/components/AgentMark";

test.each([...Object.keys(ENGINES), "openai"])("%s 使用本地品牌图标", (engine) => {
  const html = renderToStaticMarkup(<AgentMark engine={engine} />);
  expect(html).toContain("aria-hidden");
  expect(html).toMatch(/data:image\/svg|\.svg/);
  expect(html).not.toContain("<svg");
});

test("自定义引擎使用中性图标，无会话时不占位", () => {
  expect(renderToStaticMarkup(<AgentMark engine="custom" />)).toContain("<svg");
  expect(renderToStaticMarkup(<AgentMark />)).toBe("");
});
