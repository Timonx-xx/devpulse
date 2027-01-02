import { marks } from "./components/agentAssets";

export interface RoomBot {
  id: string;
  name: string;
  key?: string;
}

export interface RoomMentionMatch {
  from: number;
  query: string;
}

export interface RoomMentionOption {
  id: string;
  name: string;
  isLead: boolean;
}

const BOT_BRAND_RULES: [RegExp, string][] = [
  [/\bgrok[\s._-]*bot\b/i, "grokbot"],
  [/open[\s._-]*claw|clawd[\s._-]*bot|molt[\s._-]*bot|小龙虾/i, "openclaw"],
  [/\bmuse\b/i, "muse"],
  [/hermes[\s._-]*agent|\bhermes\b|nous[\s._-]*research/i, "hermesagent"],
  [/claude[\s._-]*code|\bclaude\b/i, "claude"],
  [/\bcodex\b/i, "codex"],
  [/chat[\s._-]*gpt|\bopenai\b/i, "openai"],
  [/\bgrok\b/i, "grok"],
  [/code[\s._-]*buddy|work[\s._-]*buddy/i, "codebuddy"],
  [/\bantigravity\b/i, "antigravity"],
  [/\bgemini\b/i, "gemini"],
  [/deep[\s._-]*seek/i, "deepseek"],
  [/\bqwen\b|通义/i, "qwen"],
  [/\bkimi\b|moonshot/i, "kimi"],
  [/\bdoubao\b|豆包/i, "doubao"],
  [/\bminimax\b/i, "minimax"],
  [/\bzhipu\b|chat[\s._-]*glm|\bglm\b|智谱/i, "zhipu"],
];

/** 根据 Bot 显示名识别官方品牌图标（如 "OpenClaw"、"Muse"、"Grok Bot"、"Hermes Agent"、"Claude Code"）。 */
export function botBrandEngine(name: string): string | null {
  const trimmed = name.trim();
  if (!trimmed) return null;
  for (const [re, engine] of BOT_BRAND_RULES) {
    if (re.test(trimmed) && marks.has(engine)) return engine;
  }
  const tokens = trimmed
    .toLowerCase()
    .split(/[\s._\-/()（）:：]+/)
    .filter(Boolean);
  for (const tok of tokens) {
    if (marks.has(tok)) return tok;
  }
  return null;
}

/** 与全局 Avatar 一致的稳定色相（0..359），用于无品牌 SVG 的自定义 Bot 头像（如 Muse）。 */
export function botMonogramHue(name: string): number {
  let h = 0;
  for (const c of name) h = (h * 31 + (c.codePointAt(0) ?? 0)) % 360;
  return h;
}

/** 按「主 Bot 优先 + 其余成员原序」去重排列参与 Bot ID。 */
export function orderRoomMembers(members: string[], lead: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  if (lead && members.includes(lead)) {
    seen.add(lead);
    out.push(lead);
  }
  for (const id of members) {
    if (!id || seen.has(id)) continue;
    seen.add(id);
    out.push(id);
  }
  return out;
}

/** 检测光标前的 `@` 触发段（忽略邮箱如 `a@b.com` 及换行/标点打断）。 */
export function roomMentionAt(text: string, caret: number): RoomMentionMatch | null {
  if (caret <= 0 || caret > text.length) return null;
  const from = text.lastIndexOf("@", caret - 1);
  if (from < 0 || caret - from > 48) return null;
  if (from > 0 && /[A-Za-z0-9_.]/.test(text[from - 1])) return null;
  const query = text.slice(from + 1, caret);
  if (/[\n\r@，。；：,;]|\s\s/.test(query) || /^\s/.test(query)) return null;
  return { from, query };
}

/** 按查询词筛选群内参与 Bot，主 Bot 始终排在最前。 */
export function filterRoomMentionBots(
  members: string[],
  lead: string,
  bots: RoomBot[],
  query: string,
): RoomMentionOption[] {
  const ordered = orderRoomMembers(members, lead);
  const nameOf = (id: string) => bots.find((b) => b.id === id)?.name?.trim() || "已解绑的 Bot";
  const q = query.trim().toLowerCase();
  const options = ordered.map((id) => ({
    id,
    name: nameOf(id),
    isLead: id === lead,
  }));
  if (!q) return options;
  return options.filter(
    (opt) => opt.name.toLowerCase().includes(q) || opt.id.toLowerCase().startsWith(q),
  );
}

/** 将 `@query` 替换为 `@BotName ` 并返回更新后的文本与光标位置。 */
export function applyRoomMention(
  text: string,
  from: number,
  caret: number,
  botName: string,
): { next: string; caret: number } {
  const after = text.slice(caret);
  const inserted = `@${botName}${after.startsWith(" ") ? "" : " "}`;
  const next = text.slice(0, from) + inserted + after;
  return { next, caret: from + inserted.length };
}

/**
 * 解析消息正文中的第一个 `@BotName` 成员引用（按最长名优先匹配，大小写不敏感）。
 * 仅匹配本群 `members` 中存在的 Bot；未命中时返回 `null`。
 */
export function findMentionedRoomBot(
  text: string,
  members: string[],
  bots: RoomBot[],
): string | null {
  const candidates = orderRoomMembers(members, "")
    .map((id) => ({ id, name: bots.find((b) => b.id === id)?.name?.trim() || "" }))
    .filter((x) => x.name.length > 0)
    .sort((a, b) => b.name.length - a.name.length);
  if (!candidates.length) return null;

  for (let at = text.indexOf("@"); at >= 0; at = text.indexOf("@", at + 1)) {
    if (at > 0 && /[A-Za-z0-9_.]/.test(text[at - 1])) continue;
    const rest = text.slice(at + 1);
    const low = rest.toLowerCase();
    for (const c of candidates) {
      const targetName = c.name.toLowerCase();
      if (!low.startsWith(targetName)) continue;
      const tail = rest.slice(c.name.length);
      if (tail.length === 0 || /^[\s,，.。!！?？:：;；)）\]】]/.test(tail)) {
        return c.id;
      }
    }
  }
  return null;
}

/**
 * 确定本条群消息的目标回复 Bot：
 * 1. 正文中显式 `@某Bot` 优先；
 * 2. 其次为下拉显式指定的有效成员；
 * 3. 未指定时默认由主 Bot（`room.lead`）回复，兜底取首个成员。
 */
export function resolveRoomTarget(
  text: string,
  selectedTarget: string,
  room: { members: string[]; lead: string },
  bots: RoomBot[],
): string {
  const mentioned = findMentionedRoomBot(text, room.members, bots);
  if (mentioned) return mentioned;
  if (selectedTarget && room.members.includes(selectedTarget)) return selectedTarget;
  if (room.lead && room.members.includes(room.lead)) return room.lead;
  return room.members[0] ?? "";
}
