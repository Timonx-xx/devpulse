import { expect, test } from "vitest";
import { buildBotPrompt, grantText, pairCommand, parseWakePaste, ttlOf } from "../src/botConnect";

const CMD = "miaomo-bot pair 'ticket'";

test("接入命令先安装或升级再配对；Claude / Codex 附带消息钩子，其他品牌改用拉取", () => {
  expect(pairCommand(CMD, "claude")).toMatch(/^miaomo-bot update .*\|\| curl.*install-bot\.sh.*miaomo-bot pair 'ticket' --name 'Claude Code'$/);
  expect(pairCommand(CMD, "custom", true)).toMatch(/install-bot\.ps1.*miaomo-bot pair 'ticket'$/);
  expect(pairCommand(`${CMD} --name 'X'`, "grok")).not.toContain("Grok");
  expect(buildBotPrompt(CMD, "codex")).toContain("miaomo-bot hook codex --install");
  expect(buildBotPrompt(CMD, "muse")).not.toContain("miaomo-bot hook");
});

test("从 curl 命令或说明文字里拆出唤醒地址与鉴权", () => {
  expect(parseWakePaste(`curl -X POST 'https://bot.example.com/wake' -H 'Authorization: bearer abcdef123456'`))
    .toEqual({ url: "https://bot.example.com/wake", auth: "Bearer abcdef123456" });
  expect(parseWakePaste("地址 https://bot.example.com/wake，密钥 Bearer abcdef123456"))
    .toEqual({ url: "https://bot.example.com/wake", auth: "Bearer abcdef123456" });
  expect(parseWakePaste("https://bot.example.com/wake")).toBeNull();
});

test("授权有效期文案", () => {
  const day = 86_400_000;
  expect(grantText({}, 0)).toBe("长期有效");
  expect(grantText({ grant_expires: 3 * day }, 0)).toBe("授权还剩 3 天");
  expect(grantText({ grant_expires: day / 2 }, 0)).toBe("授权还剩约 12 小时");
  expect(grantText({ grant_expires: 5 }, 6)).toBe("授权已到期");
  expect(ttlOf(30 * day)).toBe("30");
  expect(ttlOf(null)).toBe("0");
});
