import { renderToStaticMarkup } from "react-dom/server";
import { expect, test } from "vitest";
import { ENGINES } from "../src/agent";
import { AgentMark } from "../src/components/AgentMark";

test.each([...Object.keys(ENGINES), "openai", "openclaw", "muse", "grokbot", "hermesagent", "doubao", "minimax", "zhipu"])("%s 使用本地品牌图标", (engine) => {
  const html = renderToStaticMarkup(<AgentMark engine={engine} />);
  expect(html).toContain("aria-hidden");
  expect(html).toMatch(/data:image\/svg|\.svg/);
  expect(html).not.toContain("<svg");
});

test("外部 Bot 按名称解析官方品牌图标，未识别名称回退 Bot 图标", () => {
  const openclaw = renderToStaticMarkup(<AgentMark engine="bot:019c" name="OpenClaw" />);
  expect(openclaw).toContain('data-engine="openclaw"');
  expect(openclaw).toMatch(/data:image\/svg|\.svg/);

  const muse = renderToStaticMarkup(<AgentMark engine="bot:019d" name="Muse" />);
  expect(muse).toContain('data-engine="muse"');
  expect(muse).toMatch(/data:image\/svg|\.svg/);

  const grokbot = renderToStaticMarkup(<AgentMark engine="bot:019e" name="Grok Bot" />);
  expect(grokbot).toContain('data-engine="grokbot"');
  expect(grokbot).toMatch(/data:image\/svg|\.svg/);

  const unknownBot = renderToStaticMarkup(<AgentMark engine="bot:019f" name="内部助手" />);
  expect(unknownBot).toContain("<svg");
});

test("自定义引擎使用中性图标，无会话时不占位", () => {
  expect(renderToStaticMarkup(<AgentMark engine="custom" />)).toContain("<svg");
  expect(renderToStaticMarkup(<AgentMark />)).toBe("");
});
