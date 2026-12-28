import type { AgentConfig, TaskBrief } from "./api";

/** 21 个内置执行引擎 ID → 显示名；自定义或未登记的引擎按配置名或原样显示。 */
export const ENGINES: Record<string, string> = {
  codex: "Codex",
  chatgpt: "ChatGPT",
  claude: "Claude Code",
  antigravity: "Antigravity",
  gemini: "Gemini CLI",
  grok: "Grok",
  opencode: "OpenCode",
  cursor: "Cursor Agent",
  copilot: "GitHub Copilot",
  goose: "Goose",
  cline: "Cline",
  kilo: "Kilo Code",
  amp: "Amp",
  kiro: "Kiro CLI",
  qwen: "Qwen Code",
  kimi: "Kimi CLI",
  deepseek: "DeepSeek",
  droid: "Factory Droid",
  auggie: "Augment Code",
  codebuddy: "CodeBuddy",
  junie: "Junie",
  aider: "Aider",
};

/** 某引擎可配置第三方模型服务时，识别模型归属方。 */
const VENDORS: [RegExp, string][] = [
  [/claude/i, "Claude"],
  [/gemini|gemma/i, "Google"],
  [/deepseek/i, "DeepSeek"],
  [/grok/i, "Grok"],
  [/qwen/i, "Qwen"],
  [/kimi|moonshot/i, "Kimi"],
  [/glm/i, "GLM"],
];

export interface Agent {
  name: string;
  /** 名称取自模型方时，实际执行它的引擎 */
  via: string | null;
}

export function agentDisplayName(id: string | null | undefined, configs?: AgentConfig[]): string {
  if (!id) return "未选择 Agent";
  const custom = configs?.find((a) => a.id === id)?.name;
  return custom || ENGINES[id] || id;
}

export function agentOf(b: TaskBrief | undefined, configs?: AgentConfig[]): Agent | null {
  if (!b || !b.engine) return null;
  const engine = agentDisplayName(b.engine, configs);
  const vendor = b.model ? VENDORS.find(([re]) => re.test(b.model!))?.[1] : undefined;
  const sameFamily =
    vendor &&
    (vendor === engine ||
      (vendor === "Claude" && b.engine === "claude") ||
      (vendor === "Google" && (b.engine === "antigravity" || b.engine === "gemini")) ||
      (vendor === "Grok" && b.engine === "grok") ||
      (vendor === "DeepSeek" && b.engine === "deepseek") ||
      (vendor === "Qwen" && b.engine === "qwen") ||
      (vendor === "Kimi" && b.engine === "kimi"));
  return vendor && !sameFamily ? { name: vendor, via: engine } : { name: engine, via: null };
}
