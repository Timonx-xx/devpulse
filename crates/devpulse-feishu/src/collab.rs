//! 群消息「@机器人 @多人」的确定性拆分：总目标 + 每人分工。不调用模型，同样的输入结果固定。

use serde::{Deserialize, Serialize};

/// 单条需求最多拆给几个人，超过时拦截提示而不截断。
pub const MAX_COLLAB_MEMBERS: usize = 8;

/// 按原文顺序排列的消息片段（机器人自身的 @ 已移除）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageSegment {
    Text(String),
    Mention { open_id: String, name: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollabPart {
    pub open_id: String,
    pub name: String,
    pub role: Option<String>,
    /// 该成员的分工；为空表示消息里没有单独写明。
    pub work: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollabSplit {
    pub goal: String,
    pub parts: Vec<CollabPart>,
}

impl CollabSplit {
    /// 参与人集合标识（与 @ 的先后无关）。
    pub fn members_key(&self) -> String {
        let mut ids: Vec<&str> = self.parts.iter().map(|p| p.open_id.as_str()).collect();
        ids.sort_unstable();
        ids.join(",")
    }
}

const ROLES: &[&str] = &[
    "android", "ios", "客户端", "服务端", "前端", "后端", "测试", "设计", "产品", "运维", "数据", "算法",
];
const CC_WORDS: &[&str] = &["抄送", "知会", "cc"];

fn is_sep(c: char) -> bool {
    c.is_whitespace() || matches!(c, '，' | ',' | '；' | ';' | '、' | '：' | ':' | '。' | '|' | '/')
}

fn tidy(s: &str) -> &str {
    s.trim_matches(is_sep)
}

/// 片段以角色词开头（其后须为结尾或分隔符）时返回角色与剩余文字。
fn leading_role(s: &str) -> Option<(&str, &str)> {
    let t = s.trim_start_matches(is_sep);
    ROLES.iter().find_map(|r| {
        let head = t.get(..r.len())?;
        let rest = &t[r.len()..];
        (head.eq_ignore_ascii_case(r) && rest.chars().next().is_none_or(is_sep)).then(|| (head, tidy(rest)))
    })
}

/// 片段以独立的关键词结尾（其前须为开头或分隔符）时返回前文与该词。
fn trailing_word<'a>(s: &'a str, words: &[&str]) -> Option<(&'a str, &'a str)> {
    let t = s.trim_end_matches(is_sep);
    words.iter().find_map(|w| {
        let at = t.len().checked_sub(w.len())?;
        let tail = t.get(at..)?;
        let head = &t[..at];
        (tail.eq_ignore_ascii_case(w) && head.chars().next_back().is_none_or(is_sep)).then_some((head, tail))
    })
}

/// 连续 @ 之间只有连接词，视为没有文字。
fn is_joiner(s: &str) -> bool {
    matches!(tidy(s), "" | "和" | "与" | "及" | "跟")
}

fn canonical_role(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "ios" => "iOS".into(),
        "android" => "Android".into(),
        _ => raw.to_string(),
    }
}

/// 拆分消息。`strip_prefix` 去掉总目标开头的 `#项目`、提单前缀等。
pub fn split_collab(segments: &[MessageSegment], strip_prefix: impl Fn(&str) -> String) -> CollabSplit {
    let first_mention = segments.iter().position(|s| matches!(s, MessageSegment::Mention { .. }));
    let head_len = first_mention.unwrap_or(segments.len());
    let head: String = segments[..head_len]
        .iter()
        .map(|s| match s {
            MessageSegment::Text(t) => t.as_str(),
            MessageSegment::Mention { .. } => "",
        })
        .collect();
    let mut cc = false;
    let mut pending_role: Option<String> = None;
    let mut goal_raw = head.as_str();
    if let Some((before, _)) = trailing_word(goal_raw, CC_WORDS) {
        cc = true;
        goal_raw = before;
    }
    // 「前端 @张三 … 后端 @李四 …」：首个 @ 前是独立角色词，说明整条消息把角色写在人名前面
    let role_first = match trailing_word(goal_raw, ROLES) {
        Some((before, role)) if !cc => {
            pending_role = Some(canonical_role(role));
            goal_raw = before;
            true
        }
        _ => false,
    };
    let mut goal = tidy(&strip_prefix(goal_raw.trim())).to_string();

    let mut parts: Vec<CollabPart> = Vec::new();
    let mut group: Vec<usize> = Vec::new(); // 共用下一段文字的成员
    let mut group_open = true;
    let mut loose: Vec<String> = Vec::new();
    let body = &segments[head_len..];
    for (i, seg) in body.iter().enumerate() {
        match seg {
            MessageSegment::Mention { open_id, name } => {
                if !group_open {
                    group.clear();
                    group_open = true;
                }
                if cc || open_id.is_empty() {
                    continue;
                }
                let idx = match parts.iter().position(|p| &p.open_id == open_id) {
                    Some(idx) => idx,
                    None => {
                        parts.push(CollabPart { open_id: open_id.clone(), name: name.clone(), role: None, work: String::new() });
                        parts.len() - 1
                    }
                };
                if let Some(role) = pending_role.take() {
                    parts[idx].role.get_or_insert(role);
                }
                if !group.contains(&idx) {
                    group.push(idx);
                }
            }
            MessageSegment::Text(raw) => {
                let has_next = i + 1 < body.len();
                if has_next && is_joiner(raw) {
                    continue;
                }
                let mut text = raw.as_str();
                let was_cc = cc;
                cc = false;
                if has_next {
                    if let Some((before, _)) = trailing_word(text, CC_WORDS) {
                        cc = true;
                        text = before;
                    } else if role_first && let Some((before, role)) = trailing_word(text, ROLES) {
                        pending_role = Some(canonical_role(role));
                        text = before;
                    }
                }
                group_open = false;
                if was_cc || group.is_empty() {
                    if !tidy(text).is_empty() {
                        loose.push(tidy(text).to_string());
                    }
                    continue;
                }
                let (role, work) = match leading_role(text) {
                    Some((role, rest)) => (Some(canonical_role(role)), rest),
                    None => (None, tidy(text)),
                };
                for &idx in &group {
                    let p = &mut parts[idx];
                    if p.role.is_none() {
                        p.role = role.clone();
                    }
                    if !work.is_empty() {
                        if !p.work.is_empty() {
                            p.work.push('；');
                        }
                        p.work.push_str(work);
                    }
                }
            }
        }
    }

    if goal.is_empty() {
        let mut works: Vec<&str> = Vec::new();
        for p in &parts {
            if !p.work.is_empty() && !works.contains(&p.work.as_str()) {
                works.push(&p.work);
            }
        }
        // 只有一段说明，且写在最后一人之后：它是大家共同的目标，不是某个人的分工
        let shared = works.len() == 1 && parts.last().is_some_and(|p| !p.work.is_empty());
        goal = if works.is_empty() { loose.join("；") } else { works.join("；") };
        goal = tidy(&strip_prefix(&goal)).to_string();
        if shared {
            parts.iter_mut().for_each(|p| p.work.clear());
        }
    }
    CollabSplit { goal, parts }
}

/// 子任务标题。不写人名，因为子任务可能换人。
pub fn subtask_title(part: &CollabPart, seq: usize, parent_title: &str) -> String {
    let work = crate::clean_feishu_title(&part.work, 72);
    let raw = match (part.role.as_deref(), part.work.is_empty()) {
        (Some(role), false) => format!("{role}：{work}"),
        (None, false) => work,
        (Some(role), true) => format!("{role}：{parent_title}"),
        (None, true) => format!("{parent_title}（子任务 {seq}）"),
    };
    raw
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> MessageSegment {
        MessageSegment::Text(s.into())
    }
    fn at(n: &str) -> MessageSegment {
        MessageSegment::Mention { open_id: format!("ou_{n}"), name: n.into() }
    }
    fn run(segs: &[MessageSegment]) -> (String, Vec<(String, String)>) {
        let strip = |s: &str| s.trim().strip_prefix("#pay").unwrap_or(s).trim().to_string();
        let split = split_collab(segs, strip);
        let titles = split
            .parts
            .iter()
            .enumerate()
            .map(|(i, p)| (p.name.clone(), subtask_title(p, i + 1, &split.goal)))
            .collect();
        (split.goal, titles)
    }
    fn want(goal: &str, rows: &[(&str, &str)]) -> (String, Vec<(String, String)>) {
        (goal.into(), rows.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect())
    }

    #[test]
    fn splits_goal_role_and_work() {
        assert_eq!(
            run(&[t(" #pay 优惠券支持叠加 "), at("张三"), t(" 前端：结算页展示 "), at("李四"), t(" 后端：计算接口")]),
            want("优惠券支持叠加", &[("张三", "前端：结算页展示"), ("李四", "后端：计算接口")])
        );
        assert_eq!(
            run(&[t("#pay 优惠券支持叠加 "), at("张三"), t(" "), at("李四")]),
            want("优惠券支持叠加", &[("张三", "优惠券支持叠加（子任务 1）"), ("李四", "优惠券支持叠加（子任务 2）")])
        );
        assert_eq!(
            run(&[at("张三"), t(" 前端 "), at("李四"), t(" 后端 优惠券支持叠加")]),
            want("优惠券支持叠加", &[("张三", "前端：优惠券支持叠加"), ("李四", "后端：优惠券支持叠加")])
        );
    }

    #[test]
    fn supports_role_before_name_shared_text_and_repeats() {
        assert_eq!(
            run(&[t("优惠券叠加 前端 "), at("张三"), t(" 结算页 后端 "), at("李四"), t(" 接口")]),
            want("优惠券叠加", &[("张三", "前端：结算页"), ("李四", "后端：接口")])
        );
        assert_eq!(
            run(&[t("登录改版 "), at("张三"), t("、"), at("李四"), t(" 联调接口 "), at("王五"), t(" 回归")]),
            want("登录改版", &[("张三", "联调接口"), ("李四", "联调接口"), ("王五", "回归")])
        );
        assert_eq!(
            run(&[t("登录改版 "), at("张三"), t(" 页面 "), at("李四"), t(" 接口 "), at("张三"), t(" 埋点")]),
            want("登录改版", &[("张三", "页面；埋点"), ("李四", "接口")])
        );
        // 「前端负责…」不是独立角色词，原样保留
        assert_eq!(
            run(&[t("改版 "), at("张三"), t(" 前端负责首页 "), at("李四"), t(" iOS：适配")]),
            want("改版", &[("张三", "前端负责首页"), ("李四", "iOS：适配")])
        );
    }

    #[test]
    fn cc_members_get_no_subtask() {
        assert_eq!(
            run(&[t("优惠券支持叠加 "), at("张三"), t(" 前端 抄送 "), at("王五"), t(" "), at("赵六"), t(" 谢谢")]),
            want("优惠券支持叠加", &[("张三", "前端：优惠券支持叠加")])
        );
        assert_eq!(
            run(&[t("上线确认 cc "), at("王五"), t(" 辛苦 "), at("张三"), t(" 发布")]),
            want("上线确认", &[("张三", "发布")])
        );
    }

    #[test]
    fn all_works_become_goal_when_no_goal_is_written() {
        assert_eq!(
            run(&[at("张三"), t(" 结算页展示 "), at("李四"), t(" 计算接口")]),
            want("结算页展示；计算接口", &[("张三", "结算页展示"), ("李四", "计算接口")])
        );
    }
}
