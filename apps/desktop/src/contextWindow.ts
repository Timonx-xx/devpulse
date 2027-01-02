import type { TurnUsage } from "./api";

/** 未知模型默认兜底上下文窗口长度（tokens），与 `devpulse_core::context_window` 保持一致。 */
export const UNKNOWN_MODEL_CONTEXT_WINDOW = 128_000;

/** L3 结构化压缩提醒阈值（%），与 `devpulse_runner::knowledge::DEFAULT_L3_COMPACT_THRESHOLD_PCT` 保持一致。 */
export const DEFAULT_L3_COMPACT_THRESHOLD_PCT = 75;

const EXPLICIT_TAGS: readonly [string, number][] = [
  ["2m", 2_000_000],
  ["1m", 1_000_000],
  ["512k", 512_000],
  ["256k", 256_000],
  ["200k", 200_000],
  ["128k", 128_000],
  ["64k", 64_000],
  ["32k", 32_000],
  ["16k", 16_000],
  ["8k", 8_000],
];

function isAsciiAlpha(ch: string | undefined): boolean {
  return !!ch && ((ch >= "a" && ch <= "z") || (ch >= "A" && ch <= "Z"));
}

function isAsciiAlphaNum(ch: string | undefined): boolean {
  return !!ch && (isAsciiAlpha(ch) || (ch >= "0" && ch <= "9"));
}

function hasDelimitedToken(haystack: string, needle: string): boolean {
  let start = 0;
  while (start < haystack.length) {
    const pos = haystack.indexOf(needle, start);
    if (pos < 0) return false;
    const end = pos + needle.length;
    const leftOk = pos === 0 || !isAsciiAlphaNum(haystack[pos - 1]);
    const rightOk = end === haystack.length || !isAsciiAlphaNum(haystack[end]);
    if (leftOk && rightOk) return true;
    start = pos + 1;
  }
  return false;
}

function startsWithWord(id: string, prefix: string): boolean {
  if (!id.startsWith(prefix)) return false;
  return !isAsciiAlpha(id[prefix.length]);
}

function hasWord(id: string, word: string): boolean {
  let start = 0;
  while (start < id.length) {
    const pos = id.indexOf(word, start);
    if (pos < 0) return false;
    const end = pos + word.length;
    const leftOk = pos === 0 || !isAsciiAlpha(id[pos - 1]);
    const rightOk = end === id.length || !isAsciiAlpha(id[end]);
    if (leftOk && rightOk) return true;
    start = pos + 1;
  }
  return false;
}

/** 按模型配置表查询已知模型的上下文窗口长度；未命中时返回 `null`。 */
export function knownModelContextWindow(model?: string | null): number | null {
  const raw = model?.trim();
  if (!raw) return null;
  const lower = raw.toLowerCase();
  const slashIdx = lower.lastIndexOf("/");
  const id = (slashIdx >= 0 ? lower.slice(slashIdx + 1) : lower).trim();
  if (!id) return null;

  // 1. 显式上下文变体后缀优先
  for (const [tag, size] of EXPLICIT_TAGS) {
    if (hasDelimitedToken(id, tag)) return size;
  }

  // 2. Anthropic Claude（Opus 默认 1M；旧版 Claude 3 Opus 与 Sonnet/Haiku 默认 200k）
  if (id.includes("claude-3-opus") || id.includes("claude-3.0-opus")) return 200_000;
  if (hasWord(id, "opus")) return 1_000_000;
  if (hasWord(id, "sonnet") || hasWord(id, "haiku") || startsWithWord(id, "claude")) return 200_000;

  // 3. Google Gemini / Antigravity
  if (id.includes("gemini-1.5-pro")) return 2_000_000;
  if (startsWithWord(id, "gemini")) return 1_000_000;

  // 4. OpenAI GPT / Codex / o-series
  if (id.includes("gpt-4.1") || id.includes("gpt-4-1")) return 1_000_000;
  if (id.includes("gpt-5") || id.includes("gpt-6") || hasWord(id, "codex")) return 258_400;
  if (startsWithWord(id, "o1") || startsWithWord(id, "o3") || startsWithWord(id, "o4")) return 200_000;
  if (id.includes("gpt-4o") || id.includes("gpt-4") || id.includes("chatgpt-4o")) return 128_000;

  // 5. xAI Grok
  if (id.includes("grok-4-fast") || id.includes("grok-4.1-fast")) return 2_000_000;
  if (id.includes("grok-4") || id.includes("grok-code-fast")) return 256_000;
  if (startsWithWord(id, "grok")) return 131_072;

  // 6. DeepSeek
  if (startsWithWord(id, "deepseek")) return 128_000;

  // 7. Qwen
  if (id.includes("qwen3-coder") || id.includes("qwen-3-coder")) return 256_000;
  if (startsWithWord(id, "qwen") || startsWithWord(id, "qwq")) return 128_000;

  // 8. Moonshot Kimi
  if (id.includes("kimi-k2")) return 256_000;
  if (startsWithWord(id, "kimi") || startsWithWord(id, "moonshot")) return 128_000;

  // 9. Zhipu GLM
  if (id.includes("glm-4.7") || id.includes("glm-5")) return 200_000;
  if (startsWithWord(id, "glm") || startsWithWord(id, "chatglm")) return 128_000;

  // 10. MiniMax
  if (id.includes("minimax-m1")) return 1_000_000;
  if (startsWithWord(id, "minimax")) return 200_000;

  // 11. Mistral / Codestral / Devstral
  if (startsWithWord(id, "codestral") || startsWithWord(id, "devstral")) return 256_000;
  if (startsWithWord(id, "mistral") || startsWithWord(id, "magistral")) return 128_000;

  // 12. Meta Llama
  if (id.includes("llama-4") || id.includes("llama4")) return 1_000_000;
  if (startsWithWord(id, "llama")) return 128_000;

  // 13. ByteDance Doubao
  if (id.includes("doubao-seed") || id.includes("doubao-1.5")) return 256_000;
  if (startsWithWord(id, "doubao")) return 128_000;

  return null;
}

/** 按模型名称获取上下文窗口上限（未知模型返回 128k 兜底）。 */
export function modelContextWindow(model?: string | null): number {
  return knownModelContextWindow(model) ?? UNKNOWN_MODEL_CONTEXT_WINDOW;
}

/** 综合引擎上报值与模型配置表解析有效上下文窗口长度。 */
export function resolveContextWindow(model?: string | null, reported?: number | null): number {
  const validReported = typeof reported === "number" && Number.isFinite(reported) && reported > 0 ? Math.round(reported) : null;
  const known = knownModelContextWindow(model);
  if (validReported !== null && known !== null) return Math.max(validReported, known);
  if (validReported !== null) return validReported;
  if (known !== null) return known;
  return UNKNOWN_MODEL_CONTEXT_WINDOW;
}

/** 将窗口 token 数格式化为紧凑标签：1_000_000 -> `1M`，258_400 -> `258.4k`，200_000 -> `200k`。 */
export function formatContextWindow(tokens: number): string {
  const safe = Math.max(0, Math.round(tokens));
  if (safe >= 1_000_000) {
    return `${(safe / 1_000_000).toFixed(1).replace(/\.0$/, "")}M`;
  }
  if (safe >= 1_000) {
    return `${(safe / 1_000).toFixed(1).replace(/\.0$/, "")}k`;
  }
  return String(safe);
}

/** 将当前上下文占用 token 数格式化为紧凑标签：175_436 -> `175.4k`。 */
export function formatContextTokens(tokens: number): string {
  const safe = Math.max(0, Math.round(tokens));
  if (safe >= 1_000_000) {
    return `${(safe / 1_000_000).toFixed(2).replace(/\.?0+$/, "")}M`;
  }
  if (safe >= 10_000) {
    return `${(safe / 1_000).toFixed(1).replace(/\.0$/, "")}k`;
  }
  return safe.toLocaleString();
}

export interface ContextOccupancy {
  used: number;
  window: number;
  percent: number;
}

/** 计算单次调用当前上下文占用及百分比（与后端 `check_l3_threshold` 同口径，整数截断）。 */
export function computeContextOccupancy(
  usage?: Pick<TurnUsage, "last_context" | "peak_context" | "context_window" | "model"> | null,
  modelFallback?: string | null,
): ContextOccupancy | null {
  if (!usage) return null;
  const used =
    usage.last_context && usage.last_context > 0
      ? usage.last_context
      : usage.peak_context && usage.peak_context > 0
        ? usage.peak_context
        : 0;
  if (used <= 0) return null;
  const window = resolveContextWindow(usage.model || modelFallback || null, usage.context_window);
  if (window <= 0) return null;
  const percent = Math.min(100, Math.max(0, Math.floor((used * 100) / window)));
  return { used, window, percent };
}
