const assets = import.meta.glob<string>("../assets/agents/*.svg", {
  eager: true, query: "?inline", import: "default",
});

// 只按执行引擎或已知 Bot 品牌识别官方图标，第三方模型不改变图标。
export const marks = new Map(Object.entries({
  codex: "codex-color", openai: "openai", chatgpt: "openai",
  claude: "claude-color", antigravity: "antigravity-color", gemini: "gemini-color",
  grok: "grok", grokbot: "grokbot",
  openclaw: "openclaw-color", muse: "muse-color",
  hermes: "hermesagent", hermesagent: "hermesagent",
  opencode: "opencode", cursor: "cursor", copilot: "githubcopilot",
  goose: "goose", cline: "cline", kilo: "kilocode", amp: "amp-color",
  kiro: "kiro", qwen: "qwen-color", kimi: "kimi", deepseek: "deepseek-color",
  doubao: "doubao-color", minimax: "minimax-color", zhipu: "zhipu-color", glm: "zhipu-color",
  droid: "factory-droid", auggie: "auggie", codebuddy: "codebuddy-color",
  junie: "junie", aider: "aider",
}));

export function agentAsset(engine: string) {
  const mark = marks.get(engine);
  return mark ? assets[`../assets/agents/${mark}.svg`] : undefined;
}
