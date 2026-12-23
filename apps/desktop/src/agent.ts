import type { TaskBrief } from "./api";

/** 执行引擎 → 显示名。目前只有 codex 会真正执行，其余为后续引擎预留；未登记的引擎原样显示。 */
const ENGINES: Record<string, string> = {
  codex: "Codex", chatgpt: "ChatGPT", claude: "Claude", gemini: "Google", antigravity: "Google", opencode: "OpenCode", grok: "Grok", deepseek: "DeepSeek",
};
/** codex 可配置第三方模型服务，此时真正在处理的是模型那一方。OpenAI 自家模型不列，按引擎名显示。 */
const VENDORS: [RegExp, string][] = [
  [/claude/i, "Claude"], [/gemini|gemma/i, "Google"], [/deepseek/i, "DeepSeek"], [/grok/i, "Grok"], [/qwen/i, "Qwen"], [/kimi|moonshot/i, "Kimi"], [/glm/i, "GLM"],
];

export interface Agent { name: string; /** 名称取自模型方时，实际执行它的引擎 */ via: string | null }

export function agentOf(b: TaskBrief | undefined): Agent | null {
  if (!b) return null;
  const engine = ENGINES[b.engine] ?? b.engine;
  const vendor = b.model ? VENDORS.find(([re]) => re.test(b.model!))?.[1] : undefined;
  return vendor && vendor !== engine ? { name: vendor, via: engine } : { name: engine, via: null };
}
