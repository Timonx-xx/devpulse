//! 把上游模型 ID 归类为「厂家 → 模型」。
//!
//! 台账只存原始 ID，归类在查询时进行，更新映射表后历史数据自动生效。
//! 识别不出厂家时如实返回 [`UNKNOWN_VENDOR`]，不用 Agent 厂家代替。

pub const UNKNOWN_VENDOR: &str = "未识别";

/// 模型 ID 里的厂家路径段，如 `openrouter/anthropic/claude-…`。
const NAMESPACES: &[(&str, &str)] = &[
    ("anthropic", "Anthropic"),
    ("openai", "OpenAI"),
    ("google", "Google"),
    ("x-ai", "xAI"),
    ("xai", "xAI"),
    ("deepseek", "DeepSeek"),
    ("deepseek-ai", "DeepSeek"),
    ("qwen", "Qwen"),
    ("z-ai", "Z.ai"),
    ("zai", "Z.ai"),
    ("zhipuai", "Z.ai"),
    ("moonshotai", "Moonshot"),
    ("moonshot", "Moonshot"),
    ("minimax", "MiniMax"),
    ("mistralai", "Mistral"),
    ("mistral", "Mistral"),
    ("meta-llama", "Meta"),
    ("meta", "Meta"),
];

/// 模型名前缀。
const PREFIXES: &[(&str, &str)] = &[
    ("claude", "Anthropic"),
    ("gpt", "OpenAI"),
    ("chatgpt", "OpenAI"),
    ("codex", "OpenAI"),
    ("o1", "OpenAI"),
    ("o3", "OpenAI"),
    ("o4", "OpenAI"),
    ("gemini", "Google"),
    ("gemma", "Google"),
    ("grok", "xAI"),
    ("deepseek", "DeepSeek"),
    ("qwen", "Qwen"),
    ("qwq", "Qwen"),
    ("glm", "Z.ai"),
    ("chatglm", "Z.ai"),
    ("kimi", "Moonshot"),
    ("moonshot", "Moonshot"),
    ("minimax", "MiniMax"),
    ("mistral", "Mistral"),
    ("codestral", "Mistral"),
    ("devstral", "Mistral"),
    ("magistral", "Mistral"),
    ("llama", "Meta"),
    ("doubao", "ByteDance"),
    ("hunyuan", "Tencent"),
];

/// 直接写别名的 Agent：`(引擎, 别名, 厂家)`。
const ALIASES: &[(&str, &str, &str)] = &[
    ("claude", "sonnet", "Anthropic"),
    ("claude", "opus", "Anthropic"),
    ("claude", "haiku", "Anthropic"),
    ("claude", "fable", "Anthropic"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelIdentity {
    pub vendor: &'static str,
    /// 归一后的模型 ID，同一模型的日期快照与上下文变体合并。
    pub key: String,
    /// 显示名称；厂家未识别时保留原文。
    pub name: String,
}

pub fn identify(raw: &str, engine: &str) -> ModelIdentity {
    let raw = raw.trim();
    if raw.is_empty() {
        return ModelIdentity { vendor: UNKNOWN_VENDOR, key: String::new(), name: "未知模型".into() };
    }
    let lower = raw.to_lowercase();
    let mut segments: Vec<&str> = lower.split('/').collect();
    let last = segments.pop().unwrap_or_default();
    let key = strip_snapshot(last);
    let vendor = segments
        .iter()
        .rev()
        .find_map(|s| NAMESPACES.iter().find(|(n, _)| n == s))
        .map(|(_, v)| *v)
        .or_else(|| PREFIXES.iter().find(|(p, _)| starts_with_word(&key, p)).map(|(_, v)| *v))
        .or_else(|| ALIASES.iter().find(|(e, a, _)| *e == engine && *a == key).map(|(_, _, v)| *v));
    match vendor {
        Some(vendor) => {
            let name = pretty(&key);
            ModelIdentity { vendor, key, name }
        }
        None => ModelIdentity { vendor: UNKNOWN_VENDOR, key: lower.clone(), name: raw.to_string() },
    }
}

/// 前缀之后须是分隔符或数字，避免把 `o1ive` 之类的自定义名称误认成 `o1`。
fn starts_with_word(key: &str, prefix: &str) -> bool {
    key.strip_prefix(prefix)
        .is_some_and(|rest| rest.chars().next().is_none_or(|c| !c.is_ascii_alphabetic()))
}

/// 去掉 `[1m]` 上下文变体、`:latest` 标签与末尾的日期快照（`-20250929`、`-2025-09-29`、`@20250929`）。
fn strip_snapshot(id: &str) -> String {
    let id = id.split(['[', ':']).next().unwrap_or(id).trim();
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    if let Some((head, tail)) = id.rsplit_once(['-', '@'])
        && digits(tail, 8)
        && tail.starts_with("20")
    {
        return head.to_string();
    }
    let parts: Vec<&str> = id.split('-').collect();
    if let [head @ .., y, m, d] = parts.as_slice()
        && !head.is_empty()
        && digits(y, 4)
        && y.starts_with("20")
        && digits(m, 2)
        && digits(d, 2)
    {
        return head.join("-");
    }
    id.to_string()
}

/// `claude-opus-4-6` → `Claude Opus 4.6`；`gpt-5.4-codex` → `GPT-5.4 Codex`。
fn pretty(key: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    let mut prev_number = false;
    for part in key.split(['-', '_']).filter(|p| !p.is_empty()) {
        let number = part.len() <= 2 && part.bytes().all(|b| b.is_ascii_digit());
        if number
            && prev_number
            && let Some(last) = words.last_mut()
        {
            last.push('.');
            last.push_str(part);
            continue;
        }
        prev_number = number;
        words.push(match part {
            "gpt" | "glm" => part.to_uppercase(),
            "chatgpt" => "ChatGPT".into(),
            "deepseek" => "DeepSeek".into(),
            "minimax" => "MiniMax".into(),
            _ if part.len() > 1 && part.starts_with('o') && part.as_bytes()[1].is_ascii_digit() => part.into(),
            _ => {
                let mut chars = part.chars();
                chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
            }
        });
    }
    let text = words.join(" ");
    for family in ["GPT ", "GLM "] {
        if let Some(rest) = text.strip_prefix(family)
            && rest.starts_with(|c: char| c.is_ascii_digit())
        {
            return format!("{}-{rest}", family.trim());
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendor_comes_from_the_model_not_the_agent() {
        let of = |raw: &str, engine: &str| {
            let m = identify(raw, engine);
            (m.vendor, m.key, m.name)
        };
        let want = |v, k: &str, n: &str| (v, k.to_string(), n.to_string());
        assert_eq!(of("anthropic/claude-opus-4-6", "opencode"), want("Anthropic", "claude-opus-4-6", "Claude Opus 4.6"));
        assert_eq!(of("openrouter/x-ai/grok-4", "opencode"), want("xAI", "grok-4", "Grok 4"));
        assert_eq!(of("gpt-5.4", "codex"), want("OpenAI", "gpt-5.4", "GPT-5.4"));
        assert_eq!(of("gpt-5.3-codex", "cursor"), want("OpenAI", "gpt-5.3-codex", "GPT-5.3 Codex"));
        assert_eq!(of("gemini-3-pro", "x"), want("Google", "gemini-3-pro", "Gemini 3 Pro"));
        assert_eq!(of("claude-3-5-sonnet-20241022", "claude"), want("Anthropic", "claude-3-5-sonnet", "Claude 3.5 Sonnet"));
        assert_eq!(of("sonnet", "claude"), want("Anthropic", "sonnet", "Sonnet"));
        assert_eq!(of("o3-mini", "codex"), want("OpenAI", "o3-mini", "o3 Mini"));
    }

    #[test]
    fn snapshots_merge_but_variants_do_not() {
        let key = |s: &str| identify(s, "").key;
        assert_eq!(key("claude-sonnet-4-5-20250929"), key("claude-sonnet-4-5[1m]"));
        assert_eq!(key("gpt-5-2025-08-07"), "gpt-5");
        assert_ne!(key("gpt-5-mini"), key("gpt-5"));
    }

    #[test]
    fn unknown_models_stay_verbatim() {
        for (raw, engine) in [("Team-Internal-v2", "codex"), ("sonnet", "opencode"), ("o1ive", "x")] {
            let m = identify(raw, engine);
            assert_eq!((m.vendor, m.name.as_str()), (UNKNOWN_VENDOR, raw));
        }
        assert_eq!(identify(" ", "codex").name, "未知模型");
    }
}
