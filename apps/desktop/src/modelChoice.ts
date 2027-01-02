import type { AgentConfig, ModelInfo, EngineSettings } from "./api";

/** 某个 Agent 的模型与强度。`model` 为空表示跟随该 Agent 默认；`custom` 表示用户手动输入的 ID。 */
export interface ModelChoice {
  model: string | null;
  effort: string | null;
  custom?: boolean;
}

export const choiceKey = (agentId: string) => `dp.agentChoice.${agentId}`;

export function loadChoice(key: string): ModelChoice | null {
  try {
    const p = JSON.parse(localStorage.getItem(key) ?? "null");
    if (!p || typeof p !== "object") return null;
    return { model: p.model || null, effort: p.effort || null, ...(p.custom ? { custom: true } : {}) };
  } catch {
    return null;
  }
}

export function saveChoice(key: string, v: ModelChoice | null) {
  try {
    if (v) localStorage.setItem(key, JSON.stringify(v));
    else localStorage.removeItem(key);
  } catch {
    /* 存储受限时只影响下次记忆 */
  }
}

/** 强度只保留该模型支持的；不支持时退回模型默认强度，模型没有强度选项则为空。 */
export function fitEffort(model: ModelInfo | undefined, effort: string | null): string | null {
  if (!model || !effort) return effort;
  const has = (e: string | null) => !!e && model.efforts.some((x) => x.id === e);
  return has(effort) ? effort : has(model.default_effort) ? model.default_effort : null;
}

/**
 * 求某个 Agent 当前应使用的模型：本次选择 / 上次选择 → Agent 默认 → Codex 全局设置 → 跟随默认。
 * 不属于该 Agent 的候选会被跳过；`rejected` 是被跳过的用户选择，供发送前提示。
 */
export function resolveChoice(input: {
  agentId: string;
  last: ModelChoice | null;
  cfg?: Pick<AgentConfig, "default_model" | "default_effort" | "custom_models"> | null;
  settings?: Pick<EngineSettings, "model" | "effort"> | null;
  models: ModelInfo[] | null;
  /** 该模型 ID 是否出现在其他 Agent 的模型目录里 */
  foreign: (model: string) => boolean;
}): { choice: ModelChoice; rejected: string | null } {
  const { agentId, last, cfg, models, foreign } = input;
  // 全局 settings.model 只属于 Codex
  const global = agentId === "codex" ? input.settings : null;
  const legal = (c: ModelChoice) => {
    if (!c.model || c.custom) return true;
    if (models?.some((m) => m.id === c.model)) return true;
    if (cfg?.default_model === c.model || cfg?.custom_models?.includes(c.model)) return true;
    return !models?.length && !foreign(c.model);
  };
  const fit = (c: ModelChoice): ModelChoice => {
    const m = models?.find((x) => (c.model ? x.id === c.model : x.is_default));
    return { ...c, effort: fitEffort(m, c.effort) };
  };

  let rejected: string | null = null;
  if (last) {
    if (legal(last)) return { choice: fit(last), rejected };
    rejected = last.model;
  }
  if (cfg?.default_model) return { choice: fit({ model: cfg.default_model, effort: cfg.default_effort ?? null }), rejected };
  if (global?.model) {
    // 旧版手动输入的 ID 没有 custom 标记：只要不是别家的模型就保留
    const known = !!models?.some((m) => m.id === global.model);
    if (known || !foreign(global.model)) {
      return { choice: fit({ model: global.model, effort: global.effort ?? null, ...(known ? {} : { custom: true }) }), rejected };
    }
    return { choice: { model: null, effort: null }, rejected: rejected ?? global.model };
  }
  return { choice: fit({ model: null, effort: cfg?.default_effort ?? global?.effort ?? null }), rejected };
}

const EFFORT_LABELS: Record<string, string> = {
  none: "不推理",
  minimal: "极低",
  low: "低",
  medium: "中",
  high: "高",
  xhigh: "很高",
  max: "最高",
  ultra: "极限",
  persistent: "持续",
};

export const effortLabel = (e: string | null | undefined) => {
  const s = e?.trim();
  if (!s) return "";
  return EFFORT_LABELS[s.toLowerCase()] ?? s;
};

const INFERRED_EFFORT_MAP: Record<string, string> = {
  minimal: "minimal",
  low: "low",
  medium: "medium",
  high: "high",
  xhigh: "xhigh",
  "x-high": "xhigh",
  extra_high: "xhigh",
  "extra-high": "xhigh",
};

/** 从自带强度后缀的模型名（如 `gemini-4-neon-high`、`Gemini Neon (High)`）提取规范推理强度；不误判 `qwen-max` / `o3-mini`。 */
export function inferEffortFromModel(model: string | null | undefined): string | null {
  const s = model?.trim();
  if (!s) return null;
  const lower = s.toLowerCase();
  const paren = lower.match(/\(([^()]+)\)\s*$/);
  if (paren) {
    const hit = INFERRED_EFFORT_MAP[paren[1].trim()];
    if (hit) return hit;
  }
  const sep = lower.match(/[-_/: ](x-high|extra[_-]high|minimal|low|medium|high|xhigh)$/);
  if (sep) {
    const hit = INFERRED_EFFORT_MAP[sep[1].trim()];
    if (hit) return hit;
  }
  return null;
}
