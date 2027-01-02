//! 任务标题规范化与自动提取（去除开头的模型 / Agent 前缀）。
//!
//! 供 Bot 派活、桌面自动命名与飞书派活共用：
//! - 显式传入独立 `title` 字段时，只做单行清洗与长度收敛，不剥离内容；
//! - 未传入 `title` 而从任务正文自动提取时，剥离行首模型 / Agent 标记前缀
//!   （如 `[gpt-5.4]`、`【Claude Opus 4.6】`、`codex:`、`@claude-opus-4-6`、`模型：gpt-5.4`、`用 codex ...`），
//!   同时避免误伤普通主题句（如 `Codex 额度页显示异常`、`[Bug] ...`、`用 Rust 重写`）。

use crate::usage_model::{self, UNKNOWN_VENDOR};

const MODEL_ANCHORS: &[&str] = &[
    "codex",
    "claude",
    "anthropic",
    "openai",
    "chatgpt",
    "gpt",
    "gemini",
    "gemma",
    "grok",
    "xai",
    "deepseek",
    "qwen",
    "qwq",
    "kimi",
    "moonshot",
    "glm",
    "chatglm",
    "minimax",
    "mistral",
    "codestral",
    "devstral",
    "magistral",
    "llama",
    "doubao",
    "hunyuan",
    "sonnet",
    "opus",
    "haiku",
    "fable",
    "neon",
    "carbon",
    "helium",
    "hydrogen",
    "argon",
    "orchestrator",
    "antigravity",
    "opencode",
    "cursor",
    "copilot",
    "goose",
    "cline",
    "kilo",
    "amp",
    "kiro",
    "droid",
    "auggie",
    "codebuddy",
    "workbuddy",
    "junie",
    "aider",
    "openrouter",
    "克劳德",
    "千问",
    "通义",
    "通义千问",
    "深度求索",
    "豆包",
    "混元",
    "智谱",
    "月之暗面",
];

const EFFORT_WORDS: &[&str] = &[
    "low",
    "medium",
    "med",
    "high",
    "xhigh",
    "minimal",
    "none",
    "auto",
    "default",
    "thinking",
    "reasoning",
    "低",
    "中",
    "高",
    "极高",
    "超高",
    "默认",
    "自动",
    "推理",
    "思考",
    "推理强度",
    "思考强度",
];

const MODEL_MODIFIERS: &[&str] = &[
    "code",
    "cli",
    "agent",
    "model",
    "models",
    "github",
    "factory",
    "augment",
    "google",
    "meta",
    "pro",
    "flash",
    "lite",
    "ultra",
    "nano",
    "mini",
    "max",
    "plus",
    "air",
    "turbo",
    "spark",
    "fast",
    "coder",
    "chat",
    "reasoner",
    "instruct",
    "preview",
    "exp",
    "experimental",
    "latest",
    "beta",
    "alpha",
    "模型",
    "引擎",
    "版",
    "模式",
];

const META_KEYS: &[&str] = &[
    "模型",
    "model",
    "agent",
    "引擎",
    "推理强度",
    "思考强度",
    "effort",
    "reasoning",
    "thinking",
];

const CHINESE_DISPATCH_VERBS: &[&str] = &[
    "请使用",
    "麻烦使用",
    "请用",
    "麻烦用",
    "使用",
    "用",
    "请让",
    "麻烦让",
    "让",
];

const NON_DISPATCH_NOUNS: &[&str] = &[
    "协议", "格式", "额度", "配置", "api", "sdk", "接口", "账号", "密钥", "凭据", "日志", "缓存",
];

fn is_version_or_ctx_token(tok: &str) -> bool {
    let bytes = tok.as_bytes();
    if bytes.is_empty() || bytes.len() > 12 {
        return false;
    }
    if bytes[0].is_ascii_digit() {
        // 4, 4.6, 5.4, 20250929, 1m, 200k
        if tok.ends_with('k') || tok.ends_with('m') {
            let num = &tok[..tok.len() - 1];
            return !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit());
        }
        return tok.bytes().all(|b| b.is_ascii_digit() || b == b'.') && !tok.ends_with('.');
    }
    if bytes.len() >= 2 && matches!(bytes[0], b'v' | b'r' | b'k' | b'm' | b'o') && bytes[1].is_ascii_digit() {
        let rest = &tok[1..];
        return rest.bytes().all(|b| b.is_ascii_digit() || b == b'.') && !rest.ends_with('.');
    }
    false
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum TokenClass {
    Anchor,
    Effort,
    Modifier,
    Other,
}

fn classify_simple_token(tok: &str) -> TokenClass {
    if tok.is_empty() {
        return TokenClass::Other;
    }
    if MODEL_ANCHORS.contains(&tok) {
        return TokenClass::Anchor;
    }
    if usage_model::identify(tok, "claude").vendor != UNKNOWN_VENDOR {
        return TokenClass::Anchor;
    }
    if EFFORT_WORDS.contains(&tok) {
        return TokenClass::Effort;
    }
    if MODEL_MODIFIERS.contains(&tok) || is_version_or_ctx_token(tok) {
        return TokenClass::Modifier;
    }
    TokenClass::Other
}

fn classify_token(raw: &str) -> TokenClass {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return TokenClass::Other;
    }
    let direct = classify_simple_token(&lower);
    if direct != TokenClass::Other {
        return direct;
    }
    // 兼容未进 usage_model 的连字符复合名（如 cursor-agent、opus-4.6、neon-high）
    if lower.contains('-') || lower.contains('_') {
        let mut saw_anchor = false;
        let mut count = 0usize;
        for part in lower.split(['-', '_']).filter(|p| !p.is_empty()) {
            count += 1;
            match classify_simple_token(part) {
                TokenClass::Anchor => saw_anchor = true,
                TokenClass::Effort | TokenClass::Modifier => {}
                TokenClass::Other => return TokenClass::Other,
            }
        }
        if count > 0 && saw_anchor {
            return TokenClass::Anchor;
        }
    }
    TokenClass::Other
}

fn split_meta_kv(s: &str) -> Option<(&str, &str)> {
    for (idx, ch) in s.char_indices() {
        if ch == ':' || ch == '：' {
            let key = s[..idx].trim();
            let rest = &s[idx + ch.len_utf8()..];
            if ch == ':' && rest.starts_with("//") {
                return None;
            }
            if META_KEYS.iter().any(|k| key.eq_ignore_ascii_case(k)) {
                return Some((key, rest));
            }
            return None;
        }
        if idx > 24 {
            return None;
        }
    }
    None
}

fn split_spec_tokens(raw: &str) -> impl Iterator<Item = &str> {
    raw.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '/' | '·' | '•' | '|' | ',' | '，' | '+' | '(' | ')' | '（' | '）' | '[' | ']' | '【' | '】' | ':' | '：'
            )
    })
    .filter(|t| !t.is_empty())
}

/// 判断一段标签是否纯粹是模型 / Agent（含可选版本与思考强度）说明。
pub fn looks_like_model_spec(raw: &str) -> bool {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '-' | '_' | ':' | '：' | '|' | '/' | '·' | '•' | ',' | '，' | '+'))
        .trim();
    if trimmed.is_empty() || trimmed.chars().count() > 64 {
        return false;
    }
    if let Some((_, val)) = split_meta_kv(trimmed) {
        let val = val.trim();
        return !val.is_empty() && (looks_like_model_spec(val) || is_pure_effort_spec(val));
    }
    let mut has_anchor = false;
    let mut count = 0usize;
    for tok in split_spec_tokens(trimmed) {
        count += 1;
        match classify_token(tok) {
            TokenClass::Anchor => has_anchor = true,
            TokenClass::Effort | TokenClass::Modifier => {}
            TokenClass::Other => return false,
        }
    }
    count > 0 && has_anchor
}

fn is_pure_effort_spec(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 24 {
        return false;
    }
    if let Some((key, val)) = split_meta_kv(trimmed) {
        let k = key.to_ascii_lowercase();
        if matches!(k.as_str(), "effort" | "reasoning" | "thinking" | "推理强度" | "思考强度") {
            return !val.trim().is_empty() && is_pure_effort_spec(val);
        }
    }
    let mut count = 0usize;
    for tok in split_spec_tokens(trimmed) {
        count += 1;
        if classify_token(tok) != TokenClass::Effort {
            return false;
        }
    }
    count > 0
}

fn trim_after_tag_sep(s: &str) -> &str {
    let mut cur = s.trim_start();
    if let Some(first) = cur.chars().next()
        && matches!(first, ':' | '：' | '-' | '—' | '–' | '·' | '•' | '|' | ',' | '，')
    {
        let next = &cur[first.len_utf8()..];
        // 避免剥离负数或 CLI 参数（如 `-p`）
        if first != '-' || next.is_empty() || next.starts_with(char::is_whitespace) || next.starts_with('-') {
            cur = next.trim_start();
        }
    }
    cur
}

fn matching_bracket_end(s: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(idx);
            }
        }
        if idx > 96 {
            return None;
        }
    }
    None
}

fn strip_bracketed_prefix(s: &str, already_stripped_model: bool) -> Option<&str> {
    let (open, close) = match s.chars().next()? {
        '[' => ('[', ']'),
        '【' => ('【', '】'),
        '(' => ('(', ')'),
        '（' => ('（', '）'),
        _ => return None,
    };
    let end = matching_bracket_end(s, open, close)?;
    let inner = &s[open.len_utf8()..end];
    if looks_like_model_spec(inner) || (already_stripped_model && is_pure_effort_spec(inner)) {
        let rest = &s[end + close.len_utf8()..];
        return Some(trim_after_tag_sep(rest));
    }
    None
}

/// 从行首贪婪匹配最长的模型规格片段（用于 `@<model> ...`、`用 <model> ...`、`模型：<model> ...`）。
/// 返回匹配结束的字节偏移（落在字符边界上）。
fn match_leading_model_spec(s: &str, allow_effort_only: bool) -> Option<usize> {
    let mut best_end: Option<usize> = None;
    let mut pos = 0usize;
    let bytes = s.as_bytes();
    while pos < s.len() && pos <= 72 {
        // 跳过片段间分隔空格或 `/` / `·` / `+`
        let slice = &s[pos..];
        let mut step = pos;
        if pos > 0 {
            let trimmed = slice.trim_start();
            let ws = slice.len() - trimmed.len();
            step += ws;
            if let Some(ch) = trimmed.chars().next()
                && matches!(ch, '/' | '·' | '•' | '+')
            {
                step += ch.len_utf8();
                let after_sep = &s[step..];
                step += after_sep.len() - after_sep.trim_start().len();
            } else if ws == 0 && !matches!(trimmed.chars().next(), Some('(' | '（')) {
                break;
            }
        }
        if step >= s.len() {
            break;
        }
        let rem = &s[step..];
        let next_end = if let Some(first) = rem.chars().next()
            && matches!(first, '(' | '（')
        {
            let close = if first == '(' { ')' } else { '）' };
            match matching_bracket_end(rem, first, close) {
                Some(end) => step + end + close.len_utf8(),
                None => break,
            }
        } else {
            // 读取一个词（停在空白、中文标点、冒号、括号、管道、长破折号）
            let mut rel = 0usize;
            for (i, ch) in rem.char_indices() {
                if ch.is_whitespace()
                    || matches!(
                        ch,
                        ':' | '：' | ',' | '，' | ';' | '；' | '|' | '—' | '–' | '·' | '•' | '(' | ')' | '（' | '）' | '[' | ']' | '【' | '】'
                    )
                {
                    break;
                }
                // ASCII 词遇到非 ASCII 字符立即停（如 `codex修复` -> `codex`）
                if rel > 0 && bytes[step].is_ascii() && !ch.is_ascii() {
                    break;
                }
                rel = i + ch.len_utf8();
            }
            if rel == 0 {
                break;
            }
            step + rel
        };

        let candidate = s[..next_end].trim();
        let valid = looks_like_model_spec(candidate) || (allow_effort_only && is_pure_effort_spec(candidate));
        if valid {
            best_end = Some(next_end);
            pos = next_end;
        } else if best_end.is_none() {
            // 允许单步前缀铺垫（如 `Claude` 后面紧跟 `Opus 4.6`，但其实 `Claude` 本身已是 anchor；
            // 仅当词本身是合法 modifier 才继续试探下一个词）
            let tok = rem[..next_end - step].trim();
            if classify_token(tok) != TokenClass::Other {
                pos = next_end;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    best_end
}

fn strip_metadata_key_prefix(s: &str) -> Option<&str> {
    let (key, after_colon) = split_meta_kv(s)?;
    let allow_effort = matches!(
        key.to_ascii_lowercase().as_str(),
        "effort" | "reasoning" | "thinking" | "推理强度" | "思考强度"
    );
    let after = after_colon.trim_start();
    if after.is_empty() {
        return Some("");
    }
    if looks_like_model_spec(after) || (allow_effort && is_pure_effort_spec(after)) {
        return Some("");
    }
    // 同一行后跟正文：`模型：gpt-5.4，修复登录白屏` / `模型：gpt-5.4 - 修复登录白屏` / `模型：gpt-5.4 修复登录白屏`
    if let Some(end) = match_leading_model_spec(after, allow_effort) {
        let rest = &after[end..];
        let cleaned = trim_after_tag_sep(rest);
        if rest.is_empty() || rest.len() != cleaned.len() || rest.starts_with(char::is_whitespace) {
            return Some(cleaned);
        }
    }
    None
}

fn strip_at_mention_prefix(s: &str) -> Option<&str> {
    let after = s.strip_prefix('@')?;
    if after.is_empty() || after.starts_with(char::is_whitespace) {
        return None;
    }
    let end = match_leading_model_spec(after, false)?;
    let rest = &after[end..];
    if rest.is_empty() {
        return Some("");
    }
    let first = rest.chars().next()?;
    if first.is_whitespace() || matches!(first, ':' | '：' | ',' | '，' | '-' | '—' | '–' | '·' | '•' | '|') {
        return Some(trim_after_tag_sep(rest));
    }
    None
}

fn strip_delimited_model_prefix(s: &str) -> Option<&str> {
    for (idx, ch) in s.char_indices() {
        if idx > 68 {
            break;
        }
        let after_len = match ch {
            ':' => {
                let rest = &s[idx + 1..];
                if rest.starts_with("//") {
                    return None;
                }
                1
            }
            '：' | '|' | '—' | '–' | '·' | '•' => ch.len_utf8(),
            '-' => {
                // ASCII `-` 仅在左右至少有一侧空白且不破坏连字符模型名（如 `gpt-5.4-codex`）时作分隔符
                let left_ws = idx > 0 && s[..idx].ends_with(char::is_whitespace);
                let right_ws = s[idx + 1..].starts_with(char::is_whitespace);
                if !(left_ws && right_ws) {
                    continue;
                }
                1
            }
            _ => continue,
        };
        let head = s[..idx].trim();
        if head.is_empty() {
            continue;
        }
        if looks_like_model_spec(head) {
            let rest = s[idx + after_len..].trim_start();
            return Some(rest);
        }
    }
    None
}

fn strip_chinese_dispatch_prefix(s: &str) -> Option<&str> {
    for verb in CHINESE_DISPATCH_VERBS {
        let Some(after_verb) = s.strip_prefix(verb) else {
            continue;
        };
        let after_verb = after_verb.trim_start();
        let Some(end) = match_leading_model_spec(after_verb, false) else {
            continue;
        };
        let mut rest = after_verb[end..].trim_start();
        // 可选紧随「模型」「引擎」「来」「去」
        for filler in ["模型", "引擎"] {
            if let Some(next) = rest.strip_prefix(filler) {
                rest = next.trim_start();
                break;
            }
        }
        rest = trim_after_tag_sep(rest);
        if rest.is_empty() {
            return None;
        }
        let lower = rest.to_ascii_lowercase();
        if NON_DISPATCH_NOUNS.iter().any(|n| lower.starts_with(n)) {
            return None;
        }
        return Some(rest);
    }
    None
}

/// 剥离单行开头的模型 / Agent 标记前缀（支持串联前缀如 `[Codex] [gpt-5.4] ...`）。
pub fn strip_model_prefix(line: &str) -> &str {
    let mut cur = line.trim();
    let mut stripped_any = false;
    for _ in 0..6 {
        if cur.is_empty() {
            break;
        }
        let next = strip_bracketed_prefix(cur, stripped_any)
            .or_else(|| strip_metadata_key_prefix(cur))
            .or_else(|| strip_at_mention_prefix(cur))
            .or_else(|| strip_delimited_model_prefix(cur))
            .or_else(|| strip_chinese_dispatch_prefix(cur));
        match next {
            Some(n) if n.len() < cur.len() => {
                cur = n.trim_start();
                stripped_any = true;
            }
            _ => break,
        }
    }
    cur
}

/// 从任务正文提取单行标题候选：自动跳过仅含模型/Agent 标记的首行并剥离行首模型前缀。
pub fn extract_title_line(prompt: &str) -> String {
    let mut first_non_empty: Option<&str> = None;
    for raw in prompt.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if first_non_empty.is_none() {
            first_non_empty = Some(trimmed);
        }
        let stripped = strip_model_prefix(trimmed).trim();
        if !stripped.is_empty() {
            return stripped.to_string();
        }
    }
    first_non_empty.unwrap_or("新任务").to_string()
}

/// 规范化调用方显式传入的独立标题字段（折叠换行与多余空白并限制长度，不做模型前缀剥离）。
pub fn normalize_explicit_title(raw: &str, max_chars: usize) -> Option<String> {
    let collapsed: String = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return None;
    }
    let limit = max_chars.max(8);
    let mut chars = trimmed.chars();
    let head: String = chars.by_ref().take(limit).collect();
    Some(if chars.next().is_some() { format!("{head}…") } else { head })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_bracketed_colon_mention_and_chinese_model_prefixes() {
        let cases = [
            ("[codex] 修复登录页白屏", "修复登录页白屏"),
            ("[Codex] 修复登录页白屏", "修复登录页白屏"),
            ("[Claude Opus 4.6] 修复登录页白屏", "修复登录页白屏"),
            ("[claude-opus-4-6] 修复登录页白屏", "修复登录页白屏"),
            ("[gpt-5.4] 修复登录页白屏", "修复登录页白屏"),
            ("[GPT-5.4 Codex] 修复登录页白屏", "修复登录页白屏"),
            ("[Gemini Neon (High)] 修复登录页白屏", "修复登录页白屏"),
            ("[Codex / gpt-5.4 / high] 修复登录页白屏", "修复登录页白屏"),
            ("[openai/gpt-5.4-codex] 修复登录页白屏", "修复登录页白屏"),
            ("[anthropic/claude-sonnet-4-6] 修复登录页白屏", "修复登录页白屏"),
            ("[模型：gpt-5.4] 修复登录页白屏", "修复登录页白屏"),
            ("【Codex】修复登录页白屏", "修复登录页白屏"),
            ("【Claude Sonnet 4.6】修复登录页白屏", "修复登录页白屏"),
            ("(gpt-5.4) 修复登录页白屏", "修复登录页白屏"),
            ("（Gemini 2.5 Pro）修复登录页白屏", "修复登录页白屏"),
            ("[Codex] [gpt-5.4] [high] 修复登录页白屏", "修复登录页白屏"),
            ("[gpt-5.4] [Bug] 修复登录页白屏", "[Bug] 修复登录页白屏"),
            ("codex: 修复登录页白屏", "修复登录页白屏"),
            ("Codex：修复登录页白屏", "修复登录页白屏"),
            ("gpt-5.4: 修复登录页白屏", "修复登录页白屏"),
            ("claude-opus-4-6：修复登录页白屏", "修复登录页白屏"),
            ("Claude Opus 4.6 - 修复登录页白屏", "修复登录页白屏"),
            ("Gemini Neon (High) · 修复登录页白屏", "修复登录页白屏"),
            ("openai/gpt-5.4 | 修复登录页白屏", "修复登录页白屏"),
            ("codex:gpt-5.4: 修复登录页白屏", "修复登录页白屏"),
            ("@codex 修复登录页白屏", "修复登录页白屏"),
            ("@claude-opus-4-6 修复登录页白屏", "修复登录页白屏"),
            ("@Claude Opus 4.6: 修复登录页白屏", "修复登录页白屏"),
            ("@Gemini Neon (High) 修复登录页白屏", "修复登录页白屏"),
            ("用 codex 修复登录页白屏", "修复登录页白屏"),
            ("用 gpt-5.4 检查单测", "检查单测"),
            ("请用 Claude Opus 4.6 实现导出功能", "实现导出功能"),
            ("使用 gemini-2.5-pro 模型分析超时原因", "分析超时原因"),
            ("用 codex（gpt-5.4），重构派活标题", "重构派活标题"),
            ("模型：gpt-5.4，修复登录页白屏", "修复登录页白屏"),
            ("Model: claude-opus-4-6 - 修复登录页白屏", "修复登录页白屏"),
        ];
        for (input, expected) in cases {
            assert_eq!(strip_model_prefix(input), expected, "input={input}");
        }
    }

    #[test]
    fn skips_model_only_header_lines_when_extracting_title() {
        assert_eq!(
            extract_title_line("模型：gpt-5.4\n推理强度：high\n修复登录页白屏\n更多细节"),
            "修复登录页白屏"
        );
        assert_eq!(
            extract_title_line("[Claude Opus 4.6]\n补齐 Bot 标题字段\n细节"),
            "补齐 Bot 标题字段"
        );
        assert_eq!(
            extract_title_line("Agent: codex\nModel: gpt-5.4-codex\n@codex 修复导出超时"),
            "修复导出超时"
        );
        // 整段仅含模型前缀时不退化为空字符串
        assert_eq!(extract_title_line("[gpt-5.4]"), "[gpt-5.4]");
        assert_eq!(extract_title_line("   \n  "), "新任务");
    }

    #[test]
    fn preserves_non_model_brackets_and_ordinary_subjects() {
        let kept = [
            "[Bug] 修复登录页白屏",
            "[REQ-01] 支持本地文档导入",
            "[devpulse] 补齐回归测试",
            "[v0.2.185] 更新发布脚本",
            "[高优] 修复支付回调",
            "[high] 优先修复登录白屏",
            "[Codex 登录失败] 排查超时",
            "Codex 额度页显示异常",
            "Claude Code 启动超时",
            "Gemini 模型切换失败",
            "Codex 登录失败: 排查超时",
            "修复 Codex 审批卡住的问题",
            "用 Rust 重写解析器",
            "用 SQLite 保存任务",
            "用 codex 额度接口获取余量",
            "@alice 帮我看下这个报错",
            "@miaomo/plugin-sdk 升级依赖",
            "https://example.com/issue/1 修复白屏",
        ];
        for input in kept {
            assert_eq!(strip_model_prefix(input), input, "should keep: {input}");
        }
    }

    #[test]
    fn normalizes_explicit_title_without_stripping_content() {
        assert_eq!(
            normalize_explicit_title("  Codex 额度页\n显示异常  ", 80).as_deref(),
            Some("Codex 额度页 显示异常")
        );
        assert_eq!(
            normalize_explicit_title("[gpt-5.4] 显式标题保留", 80).as_deref(),
            Some("[gpt-5.4] 显式标题保留")
        );
        assert_eq!(normalize_explicit_title("   \n\t ", 80), None);
        assert_eq!(
            normalize_explicit_title(&"长".repeat(90), 80).as_deref(),
            Some(format!("{}…", "长".repeat(80)).as_str())
        );
    }
}
