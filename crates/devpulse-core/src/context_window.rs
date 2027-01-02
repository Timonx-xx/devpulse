//! 按模型配置上下文窗口长度（tokens）与未知模型兜底。
//!
//! 规则：
//! 1. 显式上下文变体标记（如 `[1m]`、`[2m]`、`-1m`、`-32k` 等）最高优先；
//! 2. 剥离命名空间前缀（如 `anthropic/`、`openrouter/anthropic/`）后按模型家族查表：
//!    - Anthropic Claude：Opus（除旧版 `claude-3-opus` 外）统一 `1_000_000`（1M）；
//!      Sonnet / Haiku 默认 `200_000`（带 `[1m]` 时 1M）；
//!    - Google Gemini / Antigravity：`gemini-1.5-pro` 为 `2_000_000`，其余 Gemini 为 `1_000_000`；
//!    - OpenAI：GPT-4.1 系列 `1_000_000`；GPT-5 / GPT-6 / Codex `258_400`；o1 / o3 / o4 `200_000`；GPT-4o / GPT-4 `128_000`；
//!    - xAI Grok：`grok-4-fast` / `grok-4.1-fast` `2_000_000`；`grok-4` / `grok-code-fast` `256_000`；其余 Grok `131_072`；
//!    - DeepSeek：`128_000`；
//!    - Qwen：`qwen3-coder` `256_000`，其余 Qwen / QwQ `128_000`；
//!    - Moonshot Kimi：`kimi-k2` / `kimi-k2.5` `256_000`，其余 Kimi / Moonshot `128_000`；
//!    - Zhipu GLM：`glm-4.7` / `glm-5` `200_000`，其余 GLM `128_000`；
//!    - MiniMax：`minimax-m1` `1_000_000`，其余 MiniMax `200_000`；
//!    - Mistral：`codestral` / `devstral` `256_000`，其余 Mistral `128_000`；
//!    - Meta Llama：`llama-4` `1_000_000`，其余 Llama `128_000`；
//!    - ByteDance Doubao：`doubao-seed` / `doubao-1.5` `256_000`，其余 Doubao `128_000`；
//! 3. 未知模型兜底：[`UNKNOWN_MODEL_CONTEXT_WINDOW`]（`128_000`）。

/// 未知模型默认兜底上下文窗口长度（tokens）。
pub const UNKNOWN_MODEL_CONTEXT_WINDOW: usize = 128_000;

/// 按显式上下文标签匹配（如 `[1m]`、`-1m`、`_32k`、`[200k]`）。
fn explicit_window_tag(model_lower: &str) -> Option<usize> {
    const TAGS: &[(&str, usize)] = &[
        ("2m", 2_000_000),
        ("1m", 1_000_000),
        ("512k", 512_000),
        ("256k", 256_000),
        ("200k", 200_000),
        ("128k", 128_000),
        ("64k", 64_000),
        ("32k", 32_000),
        ("16k", 16_000),
        ("8k", 8_000),
    ];
    for &(tag, size) in TAGS {
        if has_delimited_token(model_lower, tag) {
            return Some(size);
        }
    }
    None
}

/// 判断 `needle` 是否在 `haystack` 中以非字母数字边界独立出现（如 `[1m]`、`-1m`、`_32k`）。
fn has_delimited_token(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let end = abs + needle.len();
        let left_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

/// 判断模型名是否以某词前缀开头（后接非字母字符或结尾），避免把 `o1ive` 误判为 `o1`。
fn starts_with_word(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix)
        .is_some_and(|rest| rest.chars().next().is_none_or(|c| !c.is_ascii_alphabetic()))
}

/// 判断模型名是否包含某完整词（左右均非字母，如 `claude-opus-4-6` 中的 `opus`）。
fn has_word(id: &str, word: &str) -> bool {
    let bytes = id.as_bytes();
    let mut start = 0;
    while let Some(pos) = id[start..].find(word) {
        let abs = start + pos;
        let end = abs + word.len();
        let left_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphabetic();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphabetic();
        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

/// 按模型配置表查询已知模型的上下文窗口长度；未命中任何已知模型时返回 `None`。
pub fn known_model_context_window(model: Option<&str>) -> Option<usize> {
    let raw = model?.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    let id = lower.rsplit('/').next().unwrap_or(&lower).trim();
    if id.is_empty() {
        return None;
    }

    // 1. 显式上下文变体后缀（如 `claude-sonnet-4-6[1m]`、`moonshot-v1-32k`）优先
    if let Some(tagged) = explicit_window_tag(id) {
        return Some(tagged);
    }

    // 2. Anthropic Claude（Opus 默认 1M；旧版 Claude 3 Opus 与 Sonnet/Haiku 默认 200k）
    if id.contains("claude-3-opus") || id.contains("claude-3.0-opus") {
        return Some(200_000);
    }
    if has_word(id, "opus") {
        return Some(1_000_000);
    }
    if has_word(id, "sonnet") || has_word(id, "haiku") || starts_with_word(id, "claude") {
        return Some(200_000);
    }

    // 3. Google Gemini / Antigravity
    if id.contains("gemini-1.5-pro") {
        return Some(2_000_000);
    }
    if starts_with_word(id, "gemini") {
        return Some(1_000_000);
    }

    // 4. OpenAI GPT / Codex / o-series
    if id.contains("gpt-4.1") || id.contains("gpt-4-1") {
        return Some(1_000_000);
    }
    if id.contains("gpt-5") || id.contains("gpt-6") || has_word(id, "codex") {
        return Some(258_400);
    }
    if starts_with_word(id, "o1") || starts_with_word(id, "o3") || starts_with_word(id, "o4") {
        return Some(200_000);
    }
    if id.contains("gpt-4o") || id.contains("gpt-4") || id.contains("chatgpt-4o") {
        return Some(128_000);
    }

    // 5. xAI Grok
    if id.contains("grok-4-fast") || id.contains("grok-4.1-fast") {
        return Some(2_000_000);
    }
    if id.contains("grok-4") || id.contains("grok-code-fast") {
        return Some(256_000);
    }
    if starts_with_word(id, "grok") {
        return Some(131_072);
    }

    // 6. DeepSeek
    if starts_with_word(id, "deepseek") {
        return Some(128_000);
    }

    // 7. Qwen
    if id.contains("qwen3-coder") || id.contains("qwen-3-coder") {
        return Some(256_000);
    }
    if starts_with_word(id, "qwen") || starts_with_word(id, "qwq") {
        return Some(128_000);
    }

    // 8. Moonshot Kimi
    if id.contains("kimi-k2") {
        return Some(256_000);
    }
    if starts_with_word(id, "kimi") || starts_with_word(id, "moonshot") {
        return Some(128_000);
    }

    // 9. Zhipu GLM (Z.ai)
    if id.contains("glm-4.7") || id.contains("glm-5") {
        return Some(200_000);
    }
    if starts_with_word(id, "glm") || starts_with_word(id, "chatglm") {
        return Some(128_000);
    }

    // 10. MiniMax
    if id.contains("minimax-m1") {
        return Some(1_000_000);
    }
    if starts_with_word(id, "minimax") {
        return Some(200_000);
    }

    // 11. Mistral / Codestral / Devstral
    if starts_with_word(id, "codestral") || starts_with_word(id, "devstral") {
        return Some(256_000);
    }
    if starts_with_word(id, "mistral") || starts_with_word(id, "magistral") {
        return Some(128_000);
    }

    // 12. Meta Llama
    if id.contains("llama-4") || id.contains("llama4") {
        return Some(1_000_000);
    }
    if starts_with_word(id, "llama") {
        return Some(128_000);
    }

    // 13. ByteDance Doubao
    if id.contains("doubao-seed") || id.contains("doubao-1.5") {
        return Some(256_000);
    }
    if starts_with_word(id, "doubao") {
        return Some(128_000);
    }

    None
}

/// 按模型名称获取上下文窗口上限（未知模型返回 [`UNKNOWN_MODEL_CONTEXT_WINDOW`] 兜底）。
pub fn model_context_window(model: Option<&str>) -> usize {
    known_model_context_window(model).unwrap_or(UNKNOWN_MODEL_CONTEXT_WINDOW)
}

/// 综合引擎上报值与模型配置表，解析最终生效的上下文窗口长度：
/// - 已知模型与上报值同时存在时取较大值，防止 CLI 默认值（如 Opus 错报 200k 或辅助 Haiku 串入 200k）压低真实窗口，
///   同时兼容引擎显式上报更大窗口（如 Sonnet 开启 1M beta 或 Codex 上报 272k/1M）；
/// - 未知模型但引擎上报了有效正整数时，信任引擎上报值；
/// - 其余情况回落到模型配置表或未知模型兜底值 [`UNKNOWN_MODEL_CONTEXT_WINDOW`]。
pub fn resolve_context_window(model: Option<&str>, reported: Option<i64>) -> i64 {
    let reported = reported.filter(|&w| w > 0);
    let known = known_model_context_window(model).map(|w| w as i64);
    match (reported, known) {
        (Some(r), Some(k)) => r.max(k),
        (Some(r), None) => r,
        (None, Some(k)) => k,
        (None, None) => UNKNOWN_MODEL_CONTEXT_WINDOW as i64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opus_defaults_to_1m_and_overrides_stale_200k() {
        for m in [
            "opus",
            "claude-opus-4-6",
            "claude-opus-4-6-20260205",
            "claude-opus-4-7",
            "claude-opus-4-5-20251101",
            "claude-opus-5-5",
            "anthropic/claude-opus-4-6",
            "openrouter/anthropic/claude-opus-4-6",
        ] {
            assert_eq!(model_context_window(Some(m)), 1_000_000, "model={m}");
            assert_eq!(resolve_context_window(Some(m), None), 1_000_000, "model={m}");
            assert_eq!(resolve_context_window(Some(m), Some(200_000)), 1_000_000, "model={m}");
        }
        // 175,436 / 1,000,000 = 17.54% -> 整数截断 17%，不再误报 87%
        let pct = (175_436_i64 * 100) / resolve_context_window(Some("claude-opus-4-6"), Some(200_000));
        assert_eq!(pct, 17);
        // 旧版 Claude 3 Opus 仍为 200k
        assert_eq!(model_context_window(Some("claude-3-opus-20240229")), 200_000);
    }

    #[test]
    fn other_models_resolve_to_their_own_windows() {
        assert_eq!(model_context_window(Some("sonnet")), 200_000);
        assert_eq!(model_context_window(Some("claude-sonnet-4-6")), 200_000);
        assert_eq!(model_context_window(Some("claude-sonnet-4-6[1m]")), 1_000_000);
        assert_eq!(model_context_window(Some("claude-haiku-4-5-20251001")), 200_000);
        assert_eq!(model_context_window(Some("gemini-2.5-pro")), 1_000_000);
        assert_eq!(model_context_window(Some("gemini-4-neon-high")), 1_000_000);
        assert_eq!(model_context_window(Some("gemini-helium-medium")), 1_000_000);
        assert_eq!(model_context_window(Some("gemini-1.5-pro")), 2_000_000);
        assert_eq!(model_context_window(Some("gpt-5.4")), 258_400);
        assert_eq!(model_context_window(Some("gpt-5.3-codex")), 258_400);
        assert_eq!(model_context_window(Some("gpt-4.1")), 1_000_000);
        assert_eq!(model_context_window(Some("gpt-4o")), 128_000);
        assert_eq!(model_context_window(Some("o3")), 200_000);
        assert_eq!(model_context_window(Some("o4-mini")), 200_000);
        assert_eq!(model_context_window(Some("grok-4.7")), 256_000);
        assert_eq!(model_context_window(Some("grok-code-fast-1")), 256_000);
        assert_eq!(model_context_window(Some("grok-4-fast")), 2_000_000);
        assert_eq!(model_context_window(Some("grok-3")), 131_072);
        assert_eq!(model_context_window(Some("deepseek-r1")), 128_000);
        assert_eq!(model_context_window(Some("qwen3-coder")), 256_000);
        assert_eq!(model_context_window(Some("qwen2.5-coder-32b")), 128_000);
        assert_eq!(model_context_window(Some("kimi-k2.5")), 256_000);
        assert_eq!(model_context_window(Some("moonshot-v1-32k")), 32_000);
        assert_eq!(model_context_window(Some("glm-4.7")), 200_000);
        assert_eq!(model_context_window(Some("glm-4.5")), 128_000);
        assert_eq!(model_context_window(Some("minimax-m2.5")), 200_000);
        assert_eq!(model_context_window(Some("minimax-m1")), 1_000_000);
        assert_eq!(model_context_window(Some("codestral-2501")), 256_000);
        assert_eq!(model_context_window(Some("llama-4-maverick")), 1_000_000);
        assert_eq!(model_context_window(Some("doubao-seed-code")), 256_000);
    }

    #[test]
    fn unknown_model_falls_back_and_respects_reported_window() {
        assert_eq!(known_model_context_window(Some("unknown-custom-model")), None);
        assert_eq!(known_model_context_window(Some("o1ive-custom")), None);
        assert_eq!(known_model_context_window(None), None);
        assert_eq!(model_context_window(Some("unknown-custom-model")), UNKNOWN_MODEL_CONTEXT_WINDOW);
        assert_eq!(model_context_window(None), UNKNOWN_MODEL_CONTEXT_WINDOW);
        // 未知模型但引擎上报了真实窗口时信任上报值
        assert_eq!(resolve_context_window(Some("unknown-custom-model"), Some(258_400)), 258_400);
        // Sonnet 开启 1M beta 并由引擎上报 1M 时保留 1M
        assert_eq!(resolve_context_window(Some("claude-sonnet-4-6"), Some(1_000_000)), 1_000_000);
        // 非法 <= 0 上报值回落到模型配置 / 兜底
        assert_eq!(resolve_context_window(Some("claude-opus-4-6"), Some(0)), 1_000_000);
        assert_eq!(resolve_context_window(Some("unknown-custom-model"), Some(-1)), UNKNOWN_MODEL_CONTEXT_WINDOW as i64);
    }
}
