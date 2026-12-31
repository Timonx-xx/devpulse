//! 各驱动用量报文的统一解析：只取数字，不保存上游原文；缺失与零分开记录。

use std::collections::HashMap;

use serde_json::Value;

use devpulse_core::store::usage::UsageEvidence;

use crate::agents::stream_cli::{StreamCliEvent, process_json_event};
use crate::kb_qa::QaUsage;

/// 归一后的用量：`input` 含缓存读写，`output` 含推理。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    pub input: i64,
    /// 上游未上报时为空，不等于 0。
    pub cache_read: Option<i64>,
    pub cache_write: Option<i64>,
    pub output: i64,
    pub reasoning: i64,
    pub total: i64,
}

fn pick(u: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter().find_map(|k| u.get(*k).and_then(Value::as_i64)).map(|n| n.max(0))
}

impl Tokens {
    /// 解析 Claude / Grok 的 `usage` 与 ACP `session/prompt` 的 `usage`，字段名取并集。
    pub fn parse(u: &Value) -> Option<Self> {
        let raw = pick(u, &["input_tokens", "inputTokens"]).unwrap_or(0);
        let read = pick(u, &["cache_read_input_tokens", "cachedReadTokens", "cachedInputTokens", "cacheReadTokens"]);
        let write = pick(
            u,
            &["cache_creation_input_tokens", "cacheCreationInputTokens", "cachedWriteTokens", "cacheWriteTokens"],
        );
        let output = pick(u, &["output_tokens", "outputTokens"]).unwrap_or(0);
        let reasoning =
            pick(u, &["thoughtTokens", "reasoning_tokens", "reasoningTokens", "reasoningOutputTokens"]).unwrap_or(0);
        let total = pick(u, &["total_tokens", "totalTokens"]);
        Self::normalize(raw, read, write, output, reasoning, total)
    }

    /// 各家对「输入是否已含缓存」「输出是否已含推理」口径不一，用上游合计判断；没有合计时按分项互不重叠处理。
    pub fn normalize(
        raw_input: i64,
        cache_read: Option<i64>,
        cache_write: Option<i64>,
        raw_output: i64,
        reasoning: i64,
        total: Option<i64>,
    ) -> Option<Self> {
        let cache = cache_read.unwrap_or(0) + cache_write.unwrap_or(0);
        let (mut input, mut output) = (raw_input + cache, raw_output);
        if let Some(total) = total {
            let inclusive = cache > 0
                && raw_input >= cache
                && (total == raw_input + raw_output || total == raw_input + raw_output + reasoning);
            if inclusive {
                input = raw_input;
            }
            if reasoning > 0 && total == input + raw_output + reasoning {
                output += reasoning;
            }
        }
        // 只给了合计的上游无法拆分，合计仍供任务页显示，台账按「无记录」处理
        let total = if input + output > 0 { input + output } else { total.unwrap_or(0) };
        (total > 0).then_some(Self { input, cache_read, cache_write, output, reasoning, total })
    }

    /// 同一条消息分多帧上报时，用新值替换旧值。
    pub fn replace(&mut self, old: Option<Self>, new: Self) {
        let old = old.unwrap_or_default();
        let opt = |sum: Option<i64>, old: Option<i64>, new: Option<i64>| match (sum, new) {
            (None, None) => None,
            _ => Some(sum.unwrap_or(0) - old.unwrap_or(0) + new.unwrap_or(0)),
        };
        self.input += new.input - old.input;
        self.cache_read = opt(self.cache_read, old.cache_read, new.cache_read);
        self.cache_write = opt(self.cache_write, old.cache_write, new.cache_write);
        self.output += new.output - old.output;
        self.reasoning += new.reasoning - old.reasoning;
        self.total += new.total - old.total;
    }

    pub fn evidence(&self, calls_exact: bool, effort_reported: bool) -> UsageEvidence {
        UsageEvidence { cache_read: self.cache_read.is_some(), calls_exact, effort_reported }
    }
}

/// 累计一次命令行只读调用（问答、审计等）的用量。
#[derive(Debug, Default)]
pub struct CliUsage {
    tokens: Tokens,
    messages: HashMap<String, Tokens>,
    calls: i64,
    estimated: bool,
    model: Option<String>,
}

impl CliUsage {
    pub fn feed(&mut self, agent: &str, line: &str) {
        let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { return };
        match agent {
            "claude" => self.feed_claude(&v),
            "opencode" => {
                // `tokens.input` 不含缓存，`tokens.output` 不含推理；每步一次模型调用
                if v.get("type").and_then(Value::as_str) == Some("step_finish")
                    && let Some(t) = v.pointer("/part/tokens")
                {
                    let n = |p: &str| t.pointer(p).and_then(Value::as_i64).map(|n| n.max(0));
                    let reasoning = n("/reasoning").unwrap_or(0);
                    self.calls += 1;
                    if let Some(t) = Tokens::normalize(
                        n("/input").unwrap_or(0),
                        n("/cache/read"),
                        n("/cache/write"),
                        n("/output").unwrap_or(0) + reasoning,
                        reasoning,
                        None,
                    ) {
                        self.tokens.replace(None, t);
                    }
                }
            }
            "gemini" => match v.get("type").and_then(Value::as_str) {
                Some("init") => self.model = v.get("model").and_then(Value::as_str).map(str::to_string),
                Some("result") => {
                    if let Some(s) = v.get("stats") {
                        // `input_tokens` 已含缓存；合计里多出的部分是推理，按输出计
                        let n = |k: &str| s.get(k).and_then(Value::as_i64).map(|n| n.max(0));
                        let input = n("input_tokens").unwrap_or(0);
                        let output = n("output_tokens").unwrap_or(0);
                        let reasoning = (n("total_tokens").unwrap_or(0) - input - output).max(0);
                        let cached = n("cached").map(|c| c.min(input));
                        self.tokens = Tokens::normalize(
                            input - cached.unwrap_or(0),
                            cached,
                            None,
                            output + reasoning,
                            reasoning,
                            None,
                        )
                        .unwrap_or_default();
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn feed_claude(&mut self, v: &Value) {
        let mut events = Vec::new();
        process_json_event(v, "", &mut None, &mut None, &mut None, &mut |e| events.push(e));
        events.iter().for_each(|e| self.observe(e));
    }

    /// 累计流式驱动（Claude / Grok）的一个事件：有汇总时以汇总为准，同一消息只计一次。
    pub fn observe(&mut self, e: &StreamCliEvent) {
        match e {
            StreamCliEvent::Model(m) => self.model = Some(m.clone()),
            StreamCliEvent::Usage { tokens, is_cumulative: true, .. } => {
                if self.calls == 0 {
                    self.calls = 1;
                    self.estimated = true;
                }
                self.tokens = *tokens;
            }
            StreamCliEvent::Usage { tokens, message_id, .. } => {
                self.estimated |= message_id.is_none();
                let seen = message_id.clone().and_then(|id| self.messages.insert(id, *tokens));
                self.calls += i64::from(seen.is_none());
                self.tokens.replace(seen, *tokens);
            }
            _ => {}
        }
    }

    pub fn finish(self) -> Option<QaUsage> {
        let t = self.tokens;
        (t.total > 0).then(|| QaUsage {
            calls: self.calls,
            input: t.input,
            cached: t.cache_read.unwrap_or(0),
            output: t.output,
            reasoning: t.reasoning,
            total: t.total,
            cache_write: t.cache_write,
            model: self.model,
            effort: None,
            evidence: t.evidence(!self.estimated, false),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn t(input: i64, read: Option<i64>, write: Option<i64>, output: i64, reasoning: i64) -> Option<Tokens> {
        Some(Tokens { input, cache_read: read, cache_write: write, output, reasoning, total: input + output })
    }

    #[test]
    fn cache_write_stays_separate_and_missing_is_not_zero() {
        let claude = json!({"input_tokens": 100, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 30, "output_tokens": 50});
        assert_eq!(Tokens::parse(&claude), t(130, Some(0), Some(30), 50, 0));
        assert_eq!(Tokens::parse(&json!({"inputTokens": 100, "outputTokens": 5})), t(100, None, None, 5, 0));
        assert_eq!(Tokens::parse(&json!({})), None);
        let only_total = Tokens::parse(&json!({"totalTokens": 9})).unwrap();
        assert_eq!((only_total.input, only_total.output, only_total.total), (0, 0, 9));
    }

    #[test]
    fn upstream_total_settles_whether_parts_overlap() {
        // 分项互不重叠：输入不含缓存，推理在输出之外
        let split = json!({"inputTokens": 100, "cachedReadTokens": 40, "cachedWriteTokens": 10, "outputTokens": 20, "thoughtTokens": 5, "totalTokens": 175});
        assert_eq!(Tokens::parse(&split), t(150, Some(40), Some(10), 25, 5));
        // 输入已含缓存，推理已含在输出
        let nested = json!({"inputTokens": 100, "cachedReadTokens": 40, "outputTokens": 20, "thoughtTokens": 5, "totalTokens": 120});
        assert_eq!(Tokens::parse(&nested), t(100, Some(40), None, 20, 5));
    }

    #[test]
    fn repeated_frames_of_one_message_count_once() {
        let mut sum = Tokens::default();
        let a = t(100, Some(80), None, 1, 0).unwrap();
        let b = t(100, Some(80), Some(5), 30, 0).unwrap();
        sum.replace(None, a);
        sum.replace(Some(a), b);
        assert_eq!(Some(sum), t(100, Some(80), Some(5), 30, 0));
    }

    fn cli(agent: &str, lines: &[Value]) -> Option<QaUsage> {
        let mut u = CliUsage::default();
        lines.iter().for_each(|l| u.feed(agent, &l.to_string()));
        u.feed(agent, "不是 JSON 的输出");
        u.finish()
    }

    #[test]
    fn readonly_cli_calls_report_usage() {
        let frame = |id: &str, out: i64, model: &str, parent: Value| {
            json!({"type": "assistant", "parent_tool_use_id": parent,
                   "message": {"id": id, "model": model, "content": [], "usage": {"input_tokens": 10, "cache_read_input_tokens": 90, "output_tokens": out}}})
        };
        let frames = [
            frame("m1", 1, "claude-opus-4-6", Value::Null),
            frame("m1", 5, "claude-opus-4-6", Value::Null),
            frame("m2", 7, "claude-haiku-4-5", json!("tool-1")),
        ];
        // 中途停止没有汇总：同一消息只计一次，子智能体不改主模型
        let u = cli("claude", &frames).unwrap();
        assert_eq!((u.calls, u.input, u.cached, u.output), (2, 200, 180, 12));
        assert_eq!(u.model.as_deref(), Some("claude-opus-4-6"));
        assert!(u.evidence.calls_exact && u.evidence.cache_read);
        // 有汇总时以汇总为准
        let done = json!({"type": "result", "result": "ok", "usage": {"input_tokens": 20, "cache_read_input_tokens": 180, "cache_creation_input_tokens": 8, "output_tokens": 40}});
        let u = cli("claude", &[&frames[..], &[done]].concat()).unwrap();
        assert_eq!((u.calls, u.input, u.cache_write, u.output), (2, 208, Some(8), 40));

        let step = json!({"type": "step_finish", "part": {"tokens": {"input": 10, "output": 5, "reasoning": 3, "cache": {"read": 90, "write": 0}}}});
        let u = cli("opencode", &[step.clone(), step]).unwrap();
        assert_eq!((u.calls, u.input, u.cached, u.output, u.reasoning), (2, 200, 180, 16, 6));

        let g = [
            json!({"type": "init", "model": "gemini-3-pro"}),
            json!({"type": "result", "stats": {"total_tokens": 130, "input_tokens": 100, "output_tokens": 20, "cached": 40}}),
        ];
        let u = cli("gemini", &g).unwrap();
        assert_eq!((u.input, u.cached, u.output, u.reasoning, u.calls), (100, 40, 30, 10, 0));
        assert_eq!(u.model.as_deref(), Some("gemini-3-pro"));
        assert_eq!(cli("gemini", &[json!({"type": "init", "model": "x"})]), None, "没有上报用量就不计");
    }
}
