//! 提前收尾 / 未闭环检测（覆盖核验模式硬拦截与普通模式未闭环提示）。
//!
//! 纯确定性检查（不调用外部模型、零额外耗时）：
//! 1. 回合 `Todo` / `planSnapshot` 存在未完成步骤（`pending` / `inProgress`）；
//! 2. Agent 最终回复正文（排除代码块与引用行）残留未勾选 `- [ ]` 清单项；
//! 3. Agent 最终回复明确自承提前收尾/留待后续/尚未完成（排除否定句与用户主动分期场景）；
//! 4. 用户原话明确要求 Git 提交/推送/合并，但工作区事实未满足（复用 `acceptance::facts::check_git`）；
//! 5. 任务关联需求的最新偏离报告仍有偏离或待确认验收标准。

use std::path::Path;
use std::sync::LazyLock;

use devpulse_core::drift::DriftReport;
use devpulse_core::model::{ItemKind, TurnItem};
use regex::Regex;
use serde_json::Value;

use crate::acceptance::{checklist, facts};

fn re(s: &str) -> Regex {
    Regex::new(s).expect("内置正则")
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WrapupReport {
    /// 未闭环原因列表（非空即判定为未闭环 / 疑似提前收尾）
    pub reasons: Vec<String>,
    /// 未完成的 Todo/计划步骤文本
    pub unfinished_plan_steps: Vec<String>,
}

impl WrapupReport {
    pub fn is_unclosed(&self) -> bool {
        !self.reasons.is_empty()
    }
}

/// 仅提取指定回合最新 `planSnapshot` 中的未完成步骤（核验模式与普通模式共用）。
pub(crate) fn unfinished_plan_steps(turn_items: &[TurnItem]) -> Vec<String> {
    let Some(plan_item) = turn_items
        .iter()
        .rev()
        .find(|i| i.kind == ItemKind::Todo && i.payload.get("plan").and_then(Value::as_array).is_some())
    else {
        return Vec::new();
    };
    let Some(steps) = plan_item.payload.get("plan").and_then(Value::as_array) else {
        return Vec::new();
    };
    if steps.is_empty() {
        return Vec::new();
    }
    let mut unfinished = Vec::new();
    for st in steps {
        let status = st
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("pending")
            .trim()
            .to_ascii_lowercase();
        let done = matches!(status.as_str(), "completed" | "done");
        if !done {
            let label = st
                .get("step")
                .or_else(|| st.get("content"))
                .or_else(|| st.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("未命名步骤");
            unfinished.push(label.chars().take(80).collect());
        }
    }
    unfinished
}

/// 普通模式回合结束检测：结合 Todo 清单、最终回复、Git 事实与关联需求验收报告判断是否提前收尾。
pub(crate) fn inspect_normal_turn(
    turn_items: &[TurnItem],
    prompt_text: &str,
    workspace: Option<(&Path, &str, Option<&str>)>,
    drift_report: Option<&DriftReport>,
) -> WrapupReport {
    let mut report = WrapupReport::default();

    // 1. 回合内计划清单仍有未完成项
    let unfinished = unfinished_plan_steps(turn_items);
    if !unfinished.is_empty() {
        let preview = unfinished
            .iter()
            .take(3)
            .cloned()
            .collect::<Vec<_>>()
            .join("、");
        let suffix = if unfinished.len() > 3 {
            format!(" 等共 {} 项", unfinished.len())
        } else {
            String::new()
        };
        report
            .reasons
            .push(format!("执行清单仍有未完成项：{preview}{suffix}"));
        report.unfinished_plan_steps = unfinished;
    }

    // 2. Agent 最终回复中的未勾选清单与明确提前收尾/留待后续表述
    let last_reply = turn_items
        .iter()
        .rev()
        .find(|i| i.kind == ItemKind::AgentMessage)
        .and_then(|i| i.payload.get("text").and_then(Value::as_str))
        .unwrap_or("");
    if !last_reply.trim().is_empty() {
        let unchecked = extract_unchecked_boxes(last_reply);
        if !unchecked.is_empty() {
            let preview = unchecked
                .iter()
                .take(2)
                .cloned()
                .collect::<Vec<_>>()
                .join("、");
            report.reasons.push(format!(
                "回复清单仍有 {} 项未勾选：{preview}",
                unchecked.len()
            ));
        } else if !prompt_requests_partial_only(prompt_text)
            && let Some(snippet) = detect_premature_phrase(last_reply)
        {
            report
                .reasons
                .push(format!("回复提示存在未闭环内容：{snippet}"));
        }
    }

    // 3. 用户明确要求 Git 提交/推送/合并，但仓库事实尚未完成
    if let Some((root, base_commit, target)) = workspace
        && !prompt_text.trim().is_empty()
        && checklist::has_git_deliverable(prompt_text)
    {
        let ask = facts::git_ask(prompt_text);
        if ask.commit || ask.push || ask.merge.is_some() {
            let (why, _note) = facts::check_git(root, base_commit, &ask, target);
            if let Some(reason) = why {
                report.reasons.push(format!("Git 交付未闭环：{reason}"));
            }
        }
    }

    // 4. 已关联需求的最新偏离检测仍有偏离或未确认验收标准
    if let Some(drift) = drift_report
        && let Some(audit) = drift.ai_audit.as_ref()
    {
        let unclosed_criteria = audit
            .items
            .iter()
            .filter(|c| matches!(c.verdict.as_str(), "drifted" | "inconclusive"))
            .count();
        if unclosed_criteria > 0 {
            report.reasons.push(format!(
                "关联需求验收标准仍有 {unclosed_criteria} 项未通过或未确认"
            ));
        }
    }

    report
}

fn prompt_requests_partial_only(prompt: &str) -> bool {
    static USER_PARTIAL: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?:本轮|本次|先|只|仅)(?:先)?(?:完成|做|实现|改|修|处理)\s*(?:第\s*[一1]|前\s*\d+|部分|这一步)|(?:其余|剩下|其他).{0,8}(?:先不做|暂不做|留待下一轮|下一轮再)")
    });
    checklist::is_phasing_text(prompt) || USER_PARTIAL.is_match(prompt)
}

fn strip_code_fences_and_quotes(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut in_fence = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || trimmed.starts_with('>') {
            continue;
        }
        out.push(line);
    }
    out
}

fn extract_unchecked_boxes(reply: &str) -> Vec<String> {
    static UNCHECKED: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*[-*•]\s+\[\s\]\s+(.+)$"));
    let mut out = Vec::new();
    for line in strip_code_fences_and_quotes(reply) {
        if let Some(c) = UNCHECKED.captures(line) {
            let item = c[1].trim();
            if !item.is_empty() {
                out.push(item.chars().take(60).collect());
            }
        }
    }
    out
}

fn detect_premature_phrase(reply: &str) -> Option<String> {
    static DEFERRAL: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?:其余|其余项|剩余|剩下|其他部分|第\s*\d+\s*[项条步个]).{0,16}(?:留待|留到|放到|推迟|延后|下一轮|后续再(?:做|处理|补|完成)|暂未(?:完成|实现|处理)|尚未(?:完成|实现|处理)|未完成|待补)")
    });
    static LIMIT_WRAPUP: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?:由于|受限于|鉴于).{0,20}(?:篇幅|时间|上下文|轮次|token|额度|长度).{0,20}(?:先完成|暂未|未能|未完成|后续|留待)")
    });
    static COUNT_REMAINING: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?:还有|仍有|尚有|剩余)\s*[1-9]\d*\s*[项条步个].{0,12}(?:未完成|待完成|未处理|待处理|未闭环|未通过)")
    });
    static EXPLICIT_UNFINISHED: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?:^|[，,。；;：:\s])(?:尚未|暂未|还没|未能)(?:完成|实现|修复|验证|运行测试|通过测试|提交|合并)")
    });
    static NEGATION_GUARD: LazyLock<Regex> = LazyLock::new(|| {
        re(r"(?:无|没有|暂无|不存在|已消除|均已解决|0\s*[项条个]).{0,6}(?:未完成|尚未|暂未|遗漏|未闭环)|(?:不再|并非|避免|防止|禁止).{0,8}(?:未完成|尚未|暂未|提前收尾|未闭环)")
    });

    for line in strip_code_fences_and_quotes(reply) {
        let trimmed = line.trim();
        if trimmed.is_empty() || NEGATION_GUARD.is_match(trimmed) {
            continue;
        }
        if DEFERRAL.is_match(trimmed)
            || LIMIT_WRAPUP.is_match(trimmed)
            || COUNT_REMAINING.is_match(trimmed)
            || EXPLICIT_UNFINISHED.is_match(trimmed)
        {
            return Some(trimmed.chars().take(80).collect());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mk_item(kind: ItemKind, payload: Value) -> TurnItem {
        TurnItem {
            id: "i1".into(),
            session_id: "s1".into(),
            turn_id: "t1".into(),
            seq: 1,
            kind,
            payload,
            created_at: 0,
        }
    }

    #[test]
    fn clean_completed_turn_has_no_unclosed_findings() {
        let items = vec![
            mk_item(
                ItemKind::Todo,
                json!({
                    "type": "planSnapshot",
                    "plan": [
                        {"step": "实现功能", "status": "completed"},
                        {"step": "运行单测", "status": "completed"}
                    ]
                }),
            ),
            mk_item(
                ItemKind::AgentMessage,
                json!({"text": "已完成全部修改，测试全部通过，暂无未完成项。"}),
            ),
        ];
        let rep = inspect_normal_turn(&items, "实现功能并跑测试", None, None);
        assert!(!rep.is_unclosed(), "unexpected findings: {rep:?}");
    }

    #[test]
    fn unfinished_plan_steps_are_flagged() {
        let items = vec![
            mk_item(
                ItemKind::Todo,
                json!({
                    "type": "planSnapshot",
                    "plan": [
                        {"step": "修改后端接口", "status": "completed"},
                        {"step": "补齐前端界面", "status": "inProgress"},
                        {"step": "运行回归测试", "status": "pending"}
                    ]
                }),
            ),
            mk_item(ItemKind::AgentMessage, json!({"text": "先改完了后端。"})),
        ];
        let rep = inspect_normal_turn(&items, "完成前后端改造并跑测试", None, None);
        assert!(rep.is_unclosed());
        assert_eq!(rep.unfinished_plan_steps.len(), 2);
        assert!(rep.reasons[0].contains("执行清单仍有未完成项"));
    }

    #[test]
    fn unchecked_markdown_boxes_and_deferral_phrases_are_flagged_but_code_fences_ignored() {
        let items = vec![mk_item(
            ItemKind::AgentMessage,
            json!({"text": "进度如下：\n- [x] 完成步骤 1\n- [ ] 完成步骤 2\n"}),
        )];
        let rep = inspect_normal_turn(&items, "完成步骤 1 和步骤 2", None, None);
        assert!(rep.is_unclosed());
        assert!(rep.reasons[0].contains("未勾选"));

        let deferred = vec![mk_item(
            ItemKind::AgentMessage,
            json!({"text": "本轮完成了前两项，其余项留待下一轮继续处理。"}),
        )];
        let rep2 = inspect_normal_turn(&deferred, "1. 做 A\n2. 做 B\n3. 做 C", None, None);
        assert!(rep2.is_unclosed());

        // 代码块内的示例不误报
        let fenced = vec![mk_item(
            ItemKind::AgentMessage,
            json!({"text": "已修复解析器，示例如下：\n```md\n- [ ] 示例待办\n尚未完成\n```\n测试全绿。"}),
        )];
        let rep3 = inspect_normal_turn(&fenced, "修复解析器", None, None);
        assert!(!rep3.is_unclosed(), "code fence should be ignored: {rep3:?}");
    }

    #[test]
    fn git_merge_requirement_detects_unclosed_git_state() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["-c", "user.name=T", "-c", "user.email=t@e", "commit", "-qm", "init", "--allow-empty"],
            vec!["checkout", "-qb", "feat/demo"],
        ] {
            crate::git::run(repo, &args).unwrap();
        }
        let base = crate::git::head_commit(repo).unwrap();
        std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
        let items = vec![mk_item(ItemKind::AgentMessage, json!({"text": "代码已写好。"}))];
        let rep = inspect_normal_turn(&items, "修改文件并提交合入 main", Some((repo, &base, Some("main"))), None);
        assert!(rep.is_unclosed());
        assert!(rep.reasons.iter().any(|r| r.contains("Git 交付未闭环")), "{rep:?}");
    }
}
