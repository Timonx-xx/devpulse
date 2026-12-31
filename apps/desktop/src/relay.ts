import type { AgentConfig, HandoffPacket, ModelInfo, NewRelayLeg, RelayLeg, RelayPlan, RelayRole } from "./api";
import { ENGINES } from "./agent";
import { fitEffort, type ModelChoice } from "./modelChoice";

export const MAX_LEGS = 12;
export const ROLE_LABEL: Record<RelayRole, string> = { plan: "规划", execute: "执行", review: "检查" };
export const FOLLOW: ModelChoice = { model: null, effort: null };

// ---------------------------------------------------------------- @ 候选与模糊匹配

/** 可以 @ 的对象：`model` 为空表示用该 Agent 自己的默认模型。 */
export interface MentionTarget { key: string; engine: string; label: string; hint: string; choice: ModelChoice; names: string[]; model: ModelInfo | null }

/** 品牌叫法。同一品牌可能由多个 Agent 提供，靠前的优先。 */
const BRANDS: { label: string; names: string[]; engines: string[]; model: RegExp }[] = [
  { label: "ChatGPT", names: ["chatgpt", "gpt", "openai", "codex"], engines: ["codex", "chatgpt"], model: /gpt|codex|\bo\d/i },
  { label: "Claude", names: ["claude", "anthropic", "克劳德"], engines: ["claude"], model: /claude|opus|sonnet|haiku|fable/i },
  { label: "Gemini", names: ["gemini", "google", "谷歌"], engines: ["gemini", "antigravity"], model: /gemini/i },
  { label: "Grok", names: ["grok", "xai"], engines: ["grok"], model: /grok/i },
  { label: "DeepSeek", names: ["deepseek", "深度求索"], engines: ["deepseek"], model: /deepseek/i },
  { label: "Qwen", names: ["qwen", "tongyi", "通义", "千问"], engines: ["qwen"], model: /qwen/i },
  { label: "Kimi", names: ["kimi", "moonshot", "月之暗面"], engines: ["kimi"], model: /kimi|moonshot/i },
];

export const usableAgents = (agents: AgentConfig[]) => agents.filter((a) => a.enabled && !a.id.startsWith("bot:"));
const norm = (s: string) => s.toLowerCase().replace(/[\s._\-/()（）[\]]+/g, "");

const defaultOf = (a: AgentConfig, models: ModelInfo[]) =>
  (a.default_model ? models.find((m) => m.id === a.default_model)?.name ?? a.default_model : models.find((m) => m.is_default)?.name) ?? null;

export function mentionTargets(agents: AgentConfig[], modelsOf: Record<string, ModelInfo[] | undefined>): MentionTarget[] {
  const out: MentionTarget[] = [];
  const usable = usableAgents(agents);
  for (const a of usable) {
    const models = modelsOf[a.id] ?? [];
    const def = defaultOf(a, models);
    const own = BRANDS.filter((b) => b.engines.includes(a.id));
    const follows = (b: (typeof BRANDS)[number]) => !def || b.model.test(def) || b.model.test(a.default_model ?? "") || b.engines[0] === a.id;
    const names = [a.id, a.name, ENGINES[a.id] ?? "", ...own.filter(follows).flatMap((b) => [b.label, ...b.names])].filter(Boolean);
    out.push({ key: a.id, engine: a.id, label: a.name, hint: def ? `默认 ${def}` : "Agent 默认模型", choice: FOLLOW, names, model: null });
    const custom = (a.custom_models ?? []).filter((id) => !models.some((m) => m.id === id));
    const all = [...models, ...custom.map((id): ModelInfo => ({ id, name: id, description: "", efforts: [], default_effort: null, images: true, is_default: false }))];
    for (const m of all) {
      const choice: ModelChoice = { model: m.id, effort: fitEffort(m, a.default_effort ?? m.default_effort), ...(custom.includes(m.id) ? { custom: true } : {}) };
      out.push({ key: `${a.id}:${m.id}`, engine: a.id, label: m.name, hint: a.name, choice, names: [m.name, m.id, `${a.id}:${m.id}`], model: m });
    }
  }
  return out;
}

const within = (q: string, s: string) => { let i = 0; for (const c of s) if (c === q[i]) i++; return i === q.length; };

/** 匹配度，0 为不匹配。品牌与 Agent 名优先于模型名，本家模型优先于转售渠道。 */
export function mentionScore(query: string, t: MentionTarget): number {
  const q = norm(query);
  if (!q) return t.model ? 1 : 2;
  let best = 0;
  for (const raw of t.names) {
    const n = norm(raw);
    if (!n) continue;
    // 纯字母的查询若落在某个词的开头，比落在词中间更像用户想要的
    const word = raw.toLowerCase().split(/[\s._\-/:()]+/).some((w) => w.startsWith(q));
    const s = n === q ? 90 : n.startsWith(q) ? 70 : word ? 60 : n.includes(q) ? 45 : q.length >= 3 && within(q, n) ? 15 : 0;
    best = Math.max(best, s);
  }
  if (!best) return 0;
  if (!t.model) return best + 12;
  const home = BRANDS.find((b) => b.model.test(t.model!.id));
  const tier = /high|高/i.test(`${t.model.id} ${t.model.name}`) ? 2 : /\blow\b|低/i.test(`${t.model.id} ${t.model.name}`) ? -1 : 0;
  return best + (home?.engines.includes(t.engine) ? 6 : 0) + tier + (t.model.is_default ? 1 : 0);
}

export function searchMentions(query: string, targets: MentionTarget[], limit = 12): MentionTarget[] {
  return targets
    .map((t, i) => ({ t, i, s: mentionScore(query, t) }))
    .filter((x) => x.s > 0)
    .sort((a, b) => b.s - a.s || a.i - b.i)
    .slice(0, limit)
    .map((x) => x.t);
}

/** 写进输入框的文字：重名时带上 Agent，保证读回来还是同一个。 */
export const mentionText = (t: MentionTarget, targets: MentionTarget[]) =>
  `@${searchMentions(t.label, targets, 1)[0]?.key === t.key ? t.label : t.key}`;

/** 光标前正在输入的 @ 片段；邮箱、包名里的 @ 不算。 */
export function mentionAt(text: string, caret: number): { from: number; query: string } | null {
  const from = text.lastIndexOf("@", caret - 1);
  if (from < 0 || caret - from > 40 || (from > 0 && /[A-Za-z0-9_.]/.test(text[from - 1]))) return null;
  const query = text.slice(from + 1, caret);
  return /[\n@→，。；：,;]|\s\s|->|=>/.test(query) || /^\s/.test(query) ? null : { from, query };
}

// ---------------------------------------------------------------- 解析「@a规划→@b执行→@c检查」

export interface ParsedLeg { mention: string; role: RelayRole; instruction: string; target: MentionTarget | null }
export interface ParsedRelay { legs: ParsedLeg[]; goal: string }

const ROLE_WORDS: [RelayRole, RegExp][] = [
  ["plan", /^(?:规划|方案|计划|设计|分析|(?:plan|design)(?:ner|ning)?\b)/i],
  ["execute", /^(?:执行|实现|实施|开发|编码|写代码|修复|(?:execut(?:e|or|ion)|implement|build|code)\b)/i],
  ["review", /^(?:检查|审查|评审|复核|验收|审核|(?:review(?:er)?|check|verify)\b)/i],
];
const ARROW = "(?:→|➜|➔|⇒|⟶|[-=]+>|>+)";

function takeMention(rest: string, targets: MentionTarget[]): { mention: string; target: MentionTarget | null } | null {
  const low = rest.toLowerCase();
  let hit: { mention: string; target: MentionTarget } | null = null;
  // 从列表选中的名称可能带空格，先按全名匹配最长的
  for (const t of targets) for (const n of t.names) {
    if (n.length <= (hit?.mention.length ?? 0) || !low.startsWith(n.toLowerCase())) continue;
    if (/[A-Za-z0-9]$/.test(n) && /^[A-Za-z0-9_.]|^-(?!>)/.test(rest.slice(n.length))) continue;
    hit = { mention: rest.slice(0, n.length), target: t };
  }
  if (hit) return { mention: hit.mention, target: searchMentions(hit.mention, targets, 1)[0] ?? hit.target };
  const word = /^[A-Za-z0-9](?:[\w.:/]|-(?![->]))*/.exec(rest)?.[0];
  return word ? { mention: word, target: searchMentions(word, targets, 1)[0] ?? null } : null;
}

export function parseRelay(text: string, targets: MentionTarget[]): ParsedRelay | null {
  for (let at = text.indexOf("@"); at >= 0; at = text.indexOf("@", at + 1)) {
    if (at > 0 && /[A-Za-z0-9_.]/.test(text[at - 1])) continue;
    const legs: (Omit<ParsedLeg, "role"> & { role: RelayRole | null })[] = [];
    let pos = at, loose = false;
    for (;;) {
      const got = takeMention(text.slice(pos + 1), targets);
      if (!got) break;
      let end = pos + 1 + got.mention.length;
      const gap = /^[ \t]*[（(]?[ \t]*/.exec(text.slice(end))![0].length;
      const open = /[（(]/.test(text.slice(end, end + gap));
      const role = ROLE_WORDS.find(([, re]) => re.test(text.slice(end + gap)));
      if (role) {
        end += gap + role[1].exec(text.slice(end + gap))![0].length;
        if (open) end += /^[ \t]*[)）]/.exec(text.slice(end))?.[0].length ?? 0;
      }
      const rest = text.slice(end);
      const strong = new RegExp(`^([^\\n@]{0,200}?)\\s*${ARROW}\\s*(?=@)`).exec(rest);
      const weak = strong ? null : /^[ \t、,，]*(?=@)/.exec(rest);
      legs.push({ ...got, role: role?.[0] ?? null, instruction: (strong?.[1] ?? "").trim().replace(/^[:：,，(（]\s*|[)）]$/g, "").trim() });
      const next = strong ?? weak;
      if (!next) { pos = end; break; }
      loose ||= !strong;
      pos = end + next[0].length;
    }
    // 没有箭头、只是连着 @ 时，要全部认得出来才当作接力，避免把 @ 同事误判
    if (legs.length < 2 || legs.length > MAX_LEGS || (loose && legs.some((l) => !l.target))) continue;
    const last = legs.length - 1;
    const auto = (i: number): RelayRole => (i === 0 ? "plan" : i === last && last > 1 ? "review" : "execute");
    const head = text.slice(0, at).replace(/(?:请|让|由|用|按)\s*$/, "").trimEnd();
    const tail = text.slice(pos).replace(/^[\s,，:：;；。]+/, "");
    return { legs: legs.map((l, i) => ({ ...l, role: l.role ?? auto(i) })), goal: [head, tail].filter(Boolean).join("\n").trim() };
  }
  return null;
}

// ---------------------------------------------------------------- 编排草稿

export interface LegDraft { key: string; role: RelayRole; engine: string; choice: ModelChoice; instruction: string; /** 没认出来的原文，提示用户选择 */ unknown?: string }
/** 列表类字段一行一条。 */
export interface RelayDraft { auto: boolean; legs: LegDraft[]; criteria: string; allowed: string; forbidden: string; verify: string }

let seq = 0;
export const newLeg = (role: RelayRole, engine: string, choice: ModelChoice = FOLLOW): LegDraft => ({ key: `leg-${++seq}`, role, engine, choice, instruction: "" });
export const linesOf = (s: string) => s.split("\n").map((x) => x.trim()).filter(Boolean);

export function draftOf(parsed: ParsedRelay | null, agents: AgentConfig[], first: { engine: string; choice: ModelChoice }, criteria: string[] = []): RelayDraft {
  const ids = usableAgents(agents).map((a) => a.id);
  const main = ids.includes(first.engine) ? first.engine : ids[0] ?? "";
  // 检查棒默认换一家，避免自己检查自己
  const other = ids.find((id) => id !== main) ?? main;
  const legs = parsed
    ? parsed.legs.map((l) => ({ ...newLeg(l.role, l.target?.engine ?? "", l.target?.choice), instruction: l.instruction, ...(l.target ? {} : { unknown: l.mention }) }))
    : [newLeg("plan", main, first.choice), newLeg("execute", main, first.choice), newLeg("review", other)];
  return { auto: true, legs, criteria: criteria.join("\n"), allowed: "", forbidden: "", verify: "" };
}

export const legInput = (l: LegDraft): NewRelayLeg => ({ role: l.role, engine: l.engine, model: l.choice.model, effort: l.choice.effort, instruction: l.instruction.trim() });
export const planOf = (d: RelayDraft): RelayPlan => ({
  auto: d.auto,
  legs: d.legs.map(legInput),
  criteria: linesOf(d.criteria), allowed_paths: linesOf(d.allowed), forbidden_paths: linesOf(d.forbidden), verify_commands: linesOf(d.verify),
});

export function draftProblem(d: RelayDraft): string | null {
  if (d.legs.length < 2) return "接力至少要 2 棒";
  const i = d.legs.findIndex((l) => !l.engine);
  return i < 0 ? null : d.legs[i].unknown ? `没有找到「${d.legs[i].unknown}」，请为第 ${i + 1} 棒选择 Agent` : `请为第 ${i + 1} 棒选择 Agent`;
}

// ---------------------------------------------------------------- 展示

const FENCE = "```relay-handoff";
/** 交接块由接力卡片展示，正文、导出与回写里都不出现；流式输出到一半时也不闪现原始 JSON。 */
export function stripHandoff(text: string): string {
  const at = text.lastIndexOf(FENCE);
  if (at < 0) return text;
  const body = text.indexOf("\n", at);
  const close = body < 0 ? null : /\n[ \t]*```[ \t]*(?:\n|$)/.exec(text.slice(body));
  const tail = close ? text.slice(body + close.index + close[0].length) : "";
  return `${text.slice(0, at).trimEnd()}${tail.trim() ? `\n\n${tail.trim()}` : ""}`;
}

export const relayOpen = (status: string | undefined) => status === "running" || status === "awaiting";
export const READ_LABEL: Record<string, string> = { recorded: "有读取记录", none: "无读取记录", unknown: "是否读过无法判定" };
export const AC_LABEL: Record<string, string> = { met: "满足", not_met: "不满足", unknown: "未确认" };

export const legStatus = (l: RelayLeg): { text: string; tone: "run" | "wait" | "ok" | "bad" | "idle" } =>
  l.status === "running" ? { text: "运行中", tone: "run" }
    : l.status === "awaiting" ? { text: l.hold ? "待处理" : "待确认", tone: "wait" }
      : l.status === "confirmed" ? { text: l.auto_passed ? "已完成" : "已确认", tone: "ok" }
        : l.status === "interrupted" ? { text: l.failure_kind === "quota_exhausted" ? "额度耗尽" : "已中断", tone: "bad" }
          : { text: "未开始", tone: "idle" };

export const emptyPacket: HandoffPacket = {
  summary: "", steps: [], must_read: [], optional_read: [], inferences: [], ruled_out: [], risks: [], questions: [],
  acceptance: [], proposed_criteria: [], proposed_verify: [], verdict: null, blocked: null,
};
