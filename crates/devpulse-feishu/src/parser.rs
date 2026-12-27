//! 飞书接口载荷共享解析器（个人桌面版 `devpulse-runner` 与团队中心 `devpulse-hub` 共用）。
//!
//! 职责：
//! - 多维表子表分类推断、人名解析、富文本与评论 `@open_id` 提取；
//! - 负责人/跟进人列识别（`is_assignee_col_name`）、关闭态判定（`is_closed_feishu_status`）；
//! - 面向 Hub 团队协同的飞书源头条目解析（`parse_hub_bitable_records`、`parse_hub_comments`）
//!   及多维表写回字段探测（`BitableSchemaHint`）。

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use devpulse_core::feishu::*;
use devpulse_core::ids::now_ms;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

static RAW_OPEN_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"ou_[A-Za-z0-9]{6,}").unwrap());

pub fn hash_hex(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0u8]);
    }
    hex::encode(&h.finalize()[..16])
}

/// 根据子表名称推断业务分类（buglist / 需求 / 默认沿用绑定分类）。
pub fn infer_subtable_kind(table_name: &str, fallback: FeishuDocKind) -> FeishuDocKind {
    let low = table_name.to_lowercase();
    if low.contains("bug") || low.contains("缺陷") || low.contains("问题") || low.contains("故障") {
        FeishuDocKind::Buglist
    } else if low.contains("需求") || low.contains("prd") || low.contains("feat") || low.contains("功能") || low.contains("排期") {
        FeishuDocKind::Requirement
    } else {
        fallback
    }
}

/// 判断飞书多维表条目的状态值是否属于“已完结/已关闭”（同步时自动收敛下架待认领池）。
pub fn is_closed_feishu_status(raw: &str) -> bool {
    let low = raw.trim().to_lowercase();
    if low.is_empty()
        || ["unresolved", "undone", "incomplete", "not ", "未全部", "部分"].iter().any(|k| low.contains(k))
    {
        return false;
    }
    [
        "已解决", "已关闭", "已完成", "已修复", "已上线", "已发布", "已验证", "已验收",
        "已取消", "已拒绝", "不予处理", "暂不处理", "无需处理", "重复", "作废",
        "done", "closed", "resolved", "fixed", "completed", "cancelled", "canceled", "rejected", "wontfix", "duplicate",
    ]
    .iter()
    .any(|k| low.contains(k))
}

/// 判断飞书多维表状态是否属于“已在推进/待验收”的非待认领态（如修复中、开发中、待验收、测试中）。
///
/// 这类记录在飞书表里**没有明确负责人且本地尚未建过胶囊**时，不应自动灌入「待认领池」，
/// 避免历史无负责人的进行中/待验收单污染待认领池（见 Opus C7：`#H-39` / `#H-40`）。
/// 若记录已有明确负责人或本地已存在对应胶囊，仍按正常定向/追踪逻辑同步。
pub fn is_non_pool_active_feishu_status(raw: &str) -> bool {
    let low = raw.trim().to_lowercase();
    if low.is_empty() || is_closed_feishu_status(&low) {
        return false;
    }
    [
        "修复中", "开发中", "进行中", "处理中", "实现中", "跟进中", "研发中", "联调中", "测试中", "验证中", "验收中",
        "待验收", "待验证", "待测试", "已提测", "待发布", "待上线", "审核中", "评审中",
        "in progress", "in_progress", "fixing", "developing", "testing", "verifying", "qa", "review",
    ]
    .iter()
    .any(|k| low.contains(k))
}

/// 判断名称是否为无效占位昵称（绝不写入飞书原表负责人或覆盖已有真实成员姓名）。
pub fn is_placeholder_feishu_name(raw: &str) -> bool {
    let s = raw.trim();
    s.is_empty()
        || matches!(
            s,
            "飞书个人用户" | "飞书用户" | "飞书用户（未绑定）" | "飞书成员" | "飞书提单人" | "匿名用户" | "未知用户"
        )
}

/// 格式化 `open_id` 为可读人名；已知人名直接返回，未知则缩略显示避免长串原始 ID 干扰阅读。
pub fn display_person_name(open_id: &str, names: &HashMap<String, String>) -> String {
    if let Some(n) = names
        .get(open_id)
        .map(|s| s.trim())
        .filter(|s| !is_placeholder_feishu_name(s))
    {
        return n.to_string();
    }
    let short: String = open_id.chars().take(10).collect();
    format!("飞书用户({short}…)")
}

/// 将文本中残留的 `@ou_xxx` 或 `ou_xxx` 替换为已解析人名。
pub fn replace_open_ids_in_text(text: &str, names: &HashMap<String, String>) -> String {
    if !text.contains("ou_") {
        return text.to_string();
    }
    RAW_OPEN_ID_RE
        .replace_all(text, |caps: &regex::Captures| {
            let oid = &caps[0];
            display_person_name(oid, names)
        })
        .into_owned()
}

/// 收集评论载荷中出现的全部 `open_id`（用于批量查人名）。
pub fn collect_comment_open_ids(items: &[Value], out: &mut HashSet<String>) {
    for c in items {
        if let Some(uid) = c.get("user_id").and_then(Value::as_str).filter(|s| s.starts_with("ou_")) {
            out.insert(uid.to_string());
        }
        if let Some(replies) = c.pointer("/reply_list/replies").and_then(Value::as_array) {
            for r in replies {
                if let Some(uid) = r.get("user_id").and_then(Value::as_str).filter(|s| s.starts_with("ou_")) {
                    out.insert(uid.to_string());
                }
                if let Some(elems) = r.pointer("/content/elements").and_then(Value::as_array) {
                    for el in elems {
                        if let Some(uid) = el
                            .pointer("/person/user_id")
                            .or_else(|| el.pointer("/person/open_id"))
                            .or_else(|| el.pointer("/person/id"))
                            .or_else(|| el.pointer("/mention_user/user_id"))
                            .or_else(|| el.pointer("/mention/user_id"))
                            .and_then(Value::as_str)
                            .filter(|s| s.starts_with("ou_"))
                        {
                            out.insert(uid.to_string());
                        }
                    }
                }
            }
        }
    }
}

/// 收集云文档 blocks 中出现的全部 `open_id`。
pub fn collect_docx_open_ids(blocks: &[Value], out: &mut HashSet<String>) {
    for b in blocks {
        if let Some(obj) = b.as_object() {
            for v in obj.values() {
                if let Some(elems) = v.get("elements").and_then(Value::as_array) {
                    for el in elems {
                        if let Some(uid) = el.pointer("/mention_user/user_id").and_then(Value::as_str).filter(|s| s.starts_with("ou_")) {
                            out.insert(uid.to_string());
                        }
                    }
                }
            }
        }
    }
}

/// 从任意多维表记录集合中预先收割 `(open_id -> 人名)` 并收集无名字的 `open_id`。
pub fn harvest_bitable_users(records: &[Value], names: &mut HashMap<String, String>, unresolved: &mut HashSet<String>) {
    fn visit(v: &Value, names: &mut HashMap<String, String>, unresolved: &mut HashSet<String>) {
        match v {
            Value::Array(arr) => arr.iter().for_each(|el| visit(el, names, unresolved)),
            Value::Object(obj) => {
                let oid = obj
                    .get("id")
                    .or_else(|| obj.get("open_id"))
                    .or_else(|| obj.get("user_id"))
                    .or_else(|| {
                        let is_user_mention = obj.get("type").and_then(Value::as_str) == Some("mention")
                            && obj.get("mentionType").and_then(Value::as_str).is_none_or(|t| t.eq_ignore_ascii_case("user"));
                        if is_user_mention { obj.get("token") } else { None }
                    })
                    .and_then(Value::as_str)
                    .filter(|s| s.starts_with("ou_"));
                if let Some(id) = oid {
                    let name = obj
                        .get("name")
                        .or_else(|| obj.get("en_name"))
                        .or_else(|| obj.get("text").filter(|_| obj.get("type").and_then(Value::as_str) == Some("mention")))
                        .and_then(Value::as_str)
                        .map(|s| s.trim().trim_start_matches('@').trim())
                        .filter(|s| !s.is_empty() && !s.starts_with("ou_") && !is_placeholder_feishu_name(s));
                    if let Some(n) = name {
                        names.entry(id.to_string()).or_insert_with(|| n.to_string());
                    } else if !names.get(id).is_some_and(|v| !is_placeholder_feishu_name(v)) {
                        unresolved.insert(id.to_string());
                    }
                }
                for child in obj.values() {
                    if child.is_object() || child.is_array() {
                        visit(child, names, unresolved);
                    }
                }
            }
            _ => {}
        }
    }
    for r in records {
        visit(r, names, unresolved);
    }
}

/// 仅从多维表原始记录中收割飞书侧真实返回的 `(open_id -> 实名)` 映射（不被 Hub `display_name` 预填覆盖），
/// 用于自愈成员绑定表的真实飞书昵称与识别「Hub 姓名 ≠ 飞书实显名 / 疑似串绑」场景。
pub fn harvest_bitable_raw_feishu_names(records: &[Value]) -> HashMap<String, String> {
    let mut raw_names = HashMap::new();
    let mut ignored_unresolved = HashSet::new();
    harvest_bitable_users(records, &mut raw_names, &mut ignored_unresolved);
    raw_names
}

/// 解析飞书 `drive/v1/files/{token}/comments` 返回的评论与回复列表，自动解析 `@人名`。
pub fn parse_comments(
    binding: &FeishuBinding,
    my_open_id: Option<&str>,
    my_name: Option<&str>,
    user_names: &HashMap<String, String>,
    items: &[Value],
) -> Vec<UpsertFeishuItem> {
    let mut out = Vec::new();
    for c in items {
        let comment_id = c.get("comment_id").and_then(Value::as_str).unwrap_or("").trim();
        if comment_id.is_empty() {
            continue;
        }
        let solved = c.get("is_solved").and_then(Value::as_bool).unwrap_or(false);
        let quote = c.get("quote").and_then(Value::as_str).unwrap_or("").trim();
        let author_open_id = c.get("user_id").and_then(Value::as_str).map(str::to_string);
        let updated_sec = c
            .get("update_time")
            .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
            .or_else(|| {
                c.get("create_time")
                    .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
            })
            .unwrap_or(0);
        let updated_ms = if updated_sec > 0 && updated_sec < 10_000_000_000 {
            updated_sec * 1000
        } else if updated_sec > 0 {
            updated_sec
        } else {
            now_ms()
        };

        let mut mentioned_me = false;
        let mut replies_text = Vec::new();
        let mut last_author_open = author_open_id.clone();
        if let Some(replies) = c.pointer("/reply_list/replies").and_then(Value::as_array) {
            let order = order_comment_reply_indices(replies);
            for idx in order {
                let r = &replies[idx];
                if let Some(uid) = r.get("user_id").and_then(Value::as_str) {
                    last_author_open = Some(uid.to_string());
                }
                let mut segs = Vec::new();
                if let Some(elems) = r.pointer("/content/elements").and_then(Value::as_array) {
                    for el in elems {
                        let kind = el.get("type").and_then(Value::as_str).unwrap_or("");
                        match kind {
                            "text_run" => {
                                if let Some(t) = el.pointer("/text_run/text").and_then(Value::as_str) {
                                    if let Some(name) = my_name.filter(|n| !n.is_empty())
                                        && t.contains(&format!("@{name}"))
                                    {
                                        mentioned_me = true;
                                    }
                                    segs.push(replace_open_ids_in_text(t, user_names));
                                }
                            }
                            "person" | "mention" | "mention_user" => {
                                let uid = el
                                    .pointer("/person/user_id")
                                    .or_else(|| el.pointer("/person/open_id"))
                                    .or_else(|| el.pointer("/person/id"))
                                    .or_else(|| el.pointer("/mention_user/user_id"))
                                    .or_else(|| el.pointer("/mention/user_id"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                if let Some(me) = my_open_id
                                    && uid == me
                                {
                                    mentioned_me = true;
                                }
                                if !uid.is_empty() {
                                    segs.push(format!("@{}", display_person_name(uid, user_names)));
                                }
                            }
                            "docs_link" => {
                                if let Some(u) = el.pointer("/docs_link/url").and_then(Value::as_str) {
                                    segs.push(u.to_string());
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let line = segs.join("").trim().to_string();
                if !line.is_empty() {
                    replies_text.push(line);
                }
            }
        }
        let replies_text = dedup_devpulse_comment_replies(&replies_text);

        let joined = replies_text.join("\n");
        if joined.is_empty() && quote.is_empty() {
            continue;
        }
        let quote_clean = replace_open_ids_in_text(quote, user_names);
        let content = if quote_clean.is_empty() {
            joined.clone()
        } else if joined.is_empty() {
            format!("> {quote_clean}")
        } else {
            format!("> {quote_clean}\n\n{joined}")
        };
        let title_src = select_comment_title_source(&replies_text, &quote_clean);
        let title: String = title_src.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(72).collect();

        let source_kind = if mentioned_me {
            FeishuItemSource::Mention
        } else {
            FeishuItemSource::Comment
        };
        let item_type = if mentioned_me {
            FeishuItemType::Mention
        } else {
            FeishuItemType::Comment
        };
        let source_url = build_item_source_url(
            &binding.doc_url,
            binding.doc_type,
            binding.table_id.as_deref(),
            source_kind,
            comment_id,
        );
        let author_name = last_author_open.as_deref().map(|uid| display_person_name(uid, user_names));
        let rev = hash_hex(&[comment_id, &content, if solved { "1" } else { "0" }, if mentioned_me { "m1" } else { "m0" }]);

        let mut meta = Map::new();
        meta.insert("solved".into(), json!(solved));
        meta.insert("reply_count".into(), json!(replies_text.len()));
        if !quote_clean.is_empty() {
            meta.insert("quote".into(), json!(quote_clean));
        }
        if let Some(ref a) = author_name {
            meta.insert("reporter".into(), json!(a));
        }
        if mentioned_me {
            meta.insert("mention_reason".into(), json!("评论 @我"));
        }

        out.push(UpsertFeishuItem {
            binding_id: binding.id.clone(),
            project_id: binding.project_id.clone(),
            table_id: None,
            table_name: Some(COMMENTS_GROUP.into()),
            source_kind,
            external_id: comment_id.to_string(),
            item_type,
            source_closed: solved,
            title: if title.is_empty() { "飞书文档评论".into() } else { title },
            content,
            author_name,
            author_open_id: last_author_open,
            mentioned_me,
            source_url,
            revision_hash: rev,
            raw_meta: Some(Value::Object(meta)),
            source_updated_at: updated_ms,
        });
    }
    out
}

pub struct CellExtract {
    pub text: String,
    pub person_open_ids: Vec<String>,
    pub mention_open_ids: Vec<String>,
}

/// 将飞书多维表任意字段值扁平化为可读字符串，区分普通人员字段与富文本 `@提及`。
pub fn extract_bitable_cell(v: &Value, user_names: &HashMap<String, String>) -> CellExtract {
    extract_bitable_cell_inner(v, user_names, false)
}

/// 同 `extract_bitable_cell`，但优先采信 `user_names` 中已绑定的权威成员姓名（Hub 团队同步使用），
/// 防止飞书原始昵称（如个人号/不同昵称）覆盖已绑定 Hub 成员的 `display_name`。
pub fn extract_bitable_cell_prefer_known(v: &Value, user_names: &HashMap<String, String>) -> CellExtract {
    extract_bitable_cell_inner(v, user_names, true)
}

fn extract_bitable_cell_inner(
    v: &Value,
    user_names: &HashMap<String, String>,
    prefer_known_names: bool,
) -> CellExtract {
    fn known_name<'a>(open_id: &str, user_names: &'a HashMap<String, String>) -> Option<&'a str> {
        if !open_id.starts_with("ou_") {
            return None;
        }
        user_names
            .get(open_id)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with("ou_") && !is_placeholder_feishu_name(s))
    }

    fn walk(
        v: &Value,
        user_names: &HashMap<String, String>,
        prefer_known_names: bool,
        person_ids: &mut Vec<String>,
        mention_ids: &mut Vec<String>,
    ) -> String {
        match v {
            Value::Null => String::new(),
            Value::String(s) => replace_open_ids_in_text(s.trim(), user_names),
            Value::Number(n) => n.to_string(),
            Value::Bool(b) => if *b { "是" } else { "否" }.into(),
            Value::Array(arr) => {
                let is_rich = arr.iter().any(|el| {
                    el.get("type")
                        .and_then(Value::as_str)
                        .is_some_and(|t| matches!(t, "text" | "mention" | "url"))
                });
                let mut parts = Vec::new();
                for el in arr {
                    let s = walk(el, user_names, prefer_known_names, person_ids, mention_ids);
                    if !s.is_empty() {
                        parts.push(s);
                    }
                }
                if is_rich {
                    parts.join("").trim().to_string()
                } else {
                    parts.join("、")
                }
            }
            Value::Object(obj) => {
                let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
                if kind == "mention" {
                    let is_user = obj
                        .get("mentionType")
                        .and_then(Value::as_str)
                        .is_none_or(|t| t.eq_ignore_ascii_case("user"));
                    let token = obj
                        .get("token")
                        .or_else(|| obj.get("id"))
                        .or_else(|| obj.get("open_id"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if is_user && token.starts_with("ou_") {
                        mention_ids.push(token.to_string());
                    }
                    let label = (prefer_known_names && is_user)
                        .then(|| known_name(token, user_names).map(str::to_string))
                        .flatten()
                        .or_else(|| {
                            obj.get("name")
                                .or_else(|| obj.get("text"))
                                .and_then(Value::as_str)
                                .map(|s| s.trim().trim_start_matches('@').trim().to_string())
                                .filter(|s| !s.is_empty() && !s.starts_with("ou_") && !is_placeholder_feishu_name(s))
                        })
                        .unwrap_or_else(|| {
                            if token.starts_with("ou_") {
                                display_person_name(token, user_names)
                            } else {
                                token.to_string()
                            }
                        });
                    if !label.is_empty() {
                        return format!("@{label}");
                    }
                    return String::new();
                }

                let oid = obj
                    .get("id")
                    .or_else(|| obj.get("open_id"))
                    .or_else(|| obj.get("user_id"))
                    .and_then(Value::as_str)
                    .filter(|s| s.starts_with("ou_"));
                if let Some(id) = oid {
                    person_ids.push(id.to_string());
                    let label = prefer_known_names
                        .then(|| known_name(id, user_names).map(str::to_string))
                        .flatten()
                        .or_else(|| {
                            obj.get("name")
                                .or_else(|| obj.get("en_name"))
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty() && !s.starts_with("ou_") && !is_placeholder_feishu_name(s))
                                .map(str::to_string)
                        })
                        .unwrap_or_else(|| display_person_name(id, user_names));
                    return label;
                }

                if let Some(text) = obj.get("text").and_then(Value::as_str) {
                    return replace_open_ids_in_text(text, user_names);
                }
                if let Some(link) = obj.get("link").and_then(Value::as_str) {
                    return link.trim().to_string();
                }
                if let Some(name) = obj.get("name").and_then(Value::as_str) {
                    return replace_open_ids_in_text(name.trim(), user_names);
                }
                if let Some(val) = obj.get("value") {
                    return walk(val, user_names, prefer_known_names, person_ids, mention_ids);
                }
                if let Some(users) = obj.get("users") {
                    return walk(users, user_names, prefer_known_names, person_ids, mention_ids);
                }
                String::new()
            }
        }
    }

    let mut person_open_ids = Vec::new();
    let mut mention_open_ids = Vec::new();
    let text = walk(v, user_names, prefer_known_names, &mut person_open_ids, &mut mention_open_ids);
    CellExtract {
        text,
        person_open_ids,
        mention_open_ids,
    }
}

pub fn match_col<'a>(cols: &[&'a str], keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(c) = cols.iter().find(|c| c.to_lowercase() == *k) {
            return Some(*c);
        }
    }
    for k in keys {
        if let Some(c) = cols.iter().find(|c| c.to_lowercase().contains(*k)) {
            return Some(*c);
        }
    }
    None
}

pub fn is_assignee_col_name(col: &str) -> bool {
    if is_creator_col_name(col) {
        return false;
    }
    let low = col.to_lowercase();
    [
        "跟进", "负责", "经办", "处理人", "指派", "解决人", "开发", "研发", "owner", "assignee", "follower",
    ]
    .iter()
    .any(|k| low.contains(k))
}

pub fn is_creator_col_name(col: &str) -> bool {
    let low = col.to_lowercase();
    [
        "创建人", "修改人", "提出人", "报告人", "反馈人", "提交人", "提报人", "发现人",
        "测试人", "测试人员", "测试负责", "验收人", "验证人", "qa", "creator", "reporter", "author", "tester",
    ]
    .iter()
    .any(|k| low.contains(k))
}

/// 识别非研发主责角色列（如「产品负责人 / 设计负责人 / 运营负责人」），仅在存在更明确主负责人/开发负责人列时降级避让。
pub fn is_secondary_role_assignee_col(col: &str) -> bool {
    let low = col.to_lowercase();
    [
        "产品负责", "产品经理", "设计负责", "运营负责", "项目经理", "需求负责",
    ]
    .iter()
    .any(|k| low.contains(k))
}

const ASSIGNEE_COL_KEYS: &[&str] = &[
    "负责人", "开发负责人", "研发负责人", "跟进人", "处理人", "经办人", "指派人", "指派", "开发", "研发", "解决人",
    "assignee", "owner",
];

fn pick_assignee_col<'a>(candidates: &[&'a str]) -> Option<&'a str> {
    let primary: Vec<&'a str> = candidates
        .iter()
        .copied()
        .filter(|c| !is_secondary_role_assignee_col(c))
        .collect();
    match_col(&primary, ASSIGNEE_COL_KEYS).or_else(|| match_col(candidates, ASSIGNEE_COL_KEYS))
}

/// 解析多维表格单个子表的记录为条目与 Markdown（桌面端个人版复用）。
#[allow(clippy::too_many_arguments)]
pub fn parse_bitable_records(
    binding: &FeishuBinding,
    table_id: Option<&str>,
    table_name: Option<&str>,
    table_kind: FeishuDocKind,
    my_open_id: Option<&str>,
    my_name: Option<&str>,
    user_names: &HashMap<String, String>,
    field_names: &[String],
    records: &[Value],
) -> (Vec<UpsertFeishuItem>, String) {
    let mut cols: Vec<String> = field_names.to_vec();
    if cols.is_empty() {
        for r in records {
            if let Some(obj) = r.get("fields").and_then(Value::as_object) {
                for k in obj.keys() {
                    if !cols.contains(k) {
                        cols.push(k.clone());
                    }
                }
            }
        }
    }
    let col_refs: Vec<&str> = cols.iter().map(String::as_str).collect();
    let title_col = match_col(
        &col_refs,
        &["标题", "问题", "缺陷", "bug", "需求", "名称", "摘要", "任务", "事项", "title", "summary", "name"],
    )
    .or_else(|| col_refs.first().copied());
    let desc_col = match_col(
        &col_refs,
        &["描述", "详情", "复现", "说明", "内容", "备注", "进展", "description", "detail", "note"],
    );
    let status_col = match_col(&col_refs, &["状态", "进度", "处理状态", "解决状态", "status", "state"]);
    let prio_col = match_col(&col_refs, &["优先级", "严重程度", "等级", "p级", "priority", "severity"]);
    let assignee_candidates: Vec<&str> = col_refs
        .iter()
        .copied()
        .filter(|c| !is_creator_col_name(c))
        .collect();
    let assignee_col = match_col(
        &assignee_candidates,
        &["跟进人", "负责人", "处理人", "经办人", "指派", "开发", "研发", "解决人", "assignee", "owner"],
    );
    let reporter_col = match_col(&col_refs, &["提出人", "报告人", "反馈人", "创建人", "测试", "提交人", "reporter", "creator"]);
    let module_col = match_col(&col_refs, &["模块", "端", "分类", "页面", "版本", "module", "category", "component"]);
    let type_col = match_col(&col_refs, &["类型", "性质", "类别", "type", "kind"]);

    let mut items = Vec::new();
    let mut md = String::new();
    let show_cols: Vec<&str> = col_refs.iter().copied().take(6).collect();
    if !show_cols.is_empty() {
        md.push_str(&format!("| {} |\n", show_cols.join(" | ")));
        md.push_str(&format!("| {} |\n", show_cols.iter().map(|_| "---").collect::<Vec<_>>().join(" | ")));
    }

    let tid_opt = table_id.or(binding.table_id.as_deref()).filter(|s| !s.is_empty());
    let tname_opt = table_name.filter(|s| !s.trim().is_empty());

    for rec in records {
        let record_id = rec.get("record_id").and_then(Value::as_str).unwrap_or("").trim();
        let Some(fields) = rec.get("fields").and_then(Value::as_object) else {
            continue;
        };
        if record_id.is_empty() || fields.is_empty() {
            continue;
        }

        let mut flat: HashMap<&str, CellExtract> = HashMap::new();
        let mut any_rich_mention_me = false;
        let mut any_assignee_me = false;
        let mut any_other_person_me = false;
        let mut has_explicit_assignee_col = false;
        let mut assignee_open_ids = Vec::new();

        for (k, v) in fields {
            let cell = extract_bitable_cell(v, user_names);
            if let Some(me) = my_open_id {
                if cell.mention_open_ids.iter().any(|x| x == me) {
                    any_rich_mention_me = true;
                }
                if is_assignee_col_name(k) || Some(k.as_str()) == assignee_col {
                    has_explicit_assignee_col = true;
                    if cell.person_open_ids.iter().any(|x| x == me) {
                        any_assignee_me = true;
                    }
                    assignee_open_ids.extend(cell.person_open_ids.iter().cloned());
                } else if !is_creator_col_name(k) && cell.person_open_ids.iter().any(|x| x == me) {
                    any_other_person_me = true;
                }
            } else if is_assignee_col_name(k) || Some(k.as_str()) == assignee_col {
                assignee_open_ids.extend(cell.person_open_ids.iter().cloned());
            }
            if let Some(name) = my_name.filter(|n| !n.is_empty())
                && cell.text.contains(&format!("@{name}"))
            {
                any_rich_mention_me = true;
            }
            flat.insert(k.as_str(), cell);
        }

        if !show_cols.is_empty() {
            let cells: Vec<String> = show_cols
                .iter()
                .map(|c| {
                    flat.get(*c)
                        .map(|ce| ce.text.replace('|', "\\|").replace('\n', " "))
                        .unwrap_or_default()
                })
                .collect();
            md.push_str(&format!("| {} |\n", cells.join(" | ")));
        }

        let get_text = |col: Option<&str>| -> String {
            col.and_then(|c| flat.get(c)).map(|ce| ce.text.trim().to_string()).unwrap_or_default()
        };

        let title = {
            let t = get_text(title_col);
            if !t.is_empty() {
                t
            } else {
                col_refs
                    .iter()
                    .find_map(|c| flat.get(*c).map(|ce| ce.text.trim()).filter(|s| !s.is_empty()))
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("记录 {record_id}"))
            }
        };

        let desc = get_text(desc_col);
        let status_v = get_text(status_col);
        let prio_v = get_text(prio_col);
        let mut assignee_v = get_text(assignee_col);
        if assignee_v.is_empty() && assignee_col.is_none() {
            for (k, ce) in &flat {
                if is_assignee_col_name(k) && !ce.text.trim().is_empty() {
                    assignee_v = ce.text.trim().to_string();
                    break;
                }
            }
        }
        let mut reporter_v = get_text(reporter_col);
        let mut reporter_open_id = reporter_col
            .and_then(|c| flat.get(c))
            .and_then(|ce| ce.person_open_ids.first().cloned());
        if (reporter_v.is_empty() || reporter_open_id.is_none())
            && let Some(cb) = rec.get("created_by")
        {
            let ce = extract_bitable_cell(cb, user_names);
            if reporter_v.is_empty() && !ce.text.is_empty() {
                reporter_v = ce.text;
            }
            if reporter_open_id.is_none() {
                reporter_open_id = ce.person_open_ids.into_iter().next();
            }
        }
        let module_v = get_text(module_col);
        let type_v = get_text(type_col);

        let mentioned_me = any_rich_mention_me
            || any_assignee_me
            || (!has_explicit_assignee_col && any_other_person_me);
        let mention_reason = if any_rich_mention_me && any_assignee_me {
            Some("跟进人 + 字段 @我")
        } else if any_rich_mention_me {
            Some("字段 @我")
        } else if any_assignee_me || (!has_explicit_assignee_col && any_other_person_me) {
            Some("跟进人/指派给我")
        } else {
            None
        };

        let item_type = {
            let low = format!("{type_v} {title}").to_lowercase();
            if low.contains("bug") || low.contains("缺陷") || low.contains("报错") || low.contains("异常") {
                FeishuItemType::Bug
            } else if low.contains("需求") || low.contains("feat") || low.contains("优化") {
                FeishuItemType::Requirement
            } else {
                match table_kind {
                    FeishuDocKind::Buglist => FeishuItemType::Bug,
                    FeishuDocKind::Requirement | FeishuDocKind::Doc => FeishuItemType::Requirement,
                }
            }
        };

        let mut body_lines = Vec::new();
        if !desc.is_empty() {
            body_lines.push(desc.clone());
        }
        for c in &col_refs {
            if Some(*c) == title_col || Some(*c) == desc_col {
                continue;
            }
            if let Some(ce) = flat.get(*c)
                && !ce.text.trim().is_empty()
            {
                body_lines.push(format!("- {c}：{}", ce.text.trim()));
            }
        }
        let content = body_lines.join("\n");

        let mut meta = Map::new();
        if let Some(tid) = tid_opt {
            meta.insert("table_id".into(), json!(tid));
        }
        if let Some(tn) = tname_opt {
            meta.insert("table_name".into(), json!(tn));
        }
        if !prio_v.is_empty() {
            meta.insert("priority".into(), json!(prio_v));
        }
        if !status_v.is_empty() {
            meta.insert("status".into(), json!(status_v));
        }
        if !assignee_v.is_empty() {
            meta.insert("assignee".into(), json!(assignee_v));
        }
        if !reporter_v.is_empty() {
            meta.insert("reporter".into(), json!(reporter_v));
        }
        if !module_v.is_empty() {
            meta.insert("module".into(), json!(module_v));
        }
        if let Some(reason) = mention_reason {
            meta.insert("mention_reason".into(), json!(reason));
        }

        let updated_ms = rec
            .get("last_modified_time")
            .and_then(Value::as_i64)
            .or_else(|| rec.get("created_time").and_then(Value::as_i64))
            .unwrap_or_else(now_ms);

        let ext_id = match tid_opt {
            Some(tid) => format!("{tid}:{record_id}"),
            None => record_id.to_string(),
        };
        let source_url = build_item_source_url(
            &binding.doc_url,
            FeishuDocType::Bitable,
            tid_opt,
            FeishuItemSource::Record,
            &ext_id,
        );
        let rev = hash_hex(&[
            &ext_id,
            tname_opt.unwrap_or(""),
            &title,
            &content,
            &status_v,
            &prio_v,
            &assignee_v,
            if mentioned_me { "m1" } else { "m0" },
        ]);

        items.push(UpsertFeishuItem {
            binding_id: binding.id.clone(),
            project_id: binding.project_id.clone(),
            table_id: tid_opt.map(str::to_string),
            table_name: tname_opt.map(str::to_string),
            source_kind: FeishuItemSource::Record,
            external_id: ext_id,
            item_type,
            title,
            content,
            author_name: (!assignee_v.is_empty()).then_some(assignee_v).or_else(|| (!reporter_v.is_empty()).then_some(reporter_v)),
            author_open_id: assignee_open_ids.first().cloned(),
            mentioned_me,
            source_closed: is_closed_feishu_status(&status_v),
            source_url,
            revision_hash: rev,
            raw_meta: (!meta.is_empty()).then_some(Value::Object(meta)),
            source_updated_at: updated_ms,
        });
    }

    (items, md)
}

fn extract_block_elements(
    block: &Value,
    key: &str,
    my_open_id: Option<&str>,
    my_name: Option<&str>,
    user_names: &HashMap<String, String>,
) -> (String, bool) {
    let mut text = String::new();
    let mut mentioned_me = false;
    if let Some(elems) = block.pointer(&format!("/{key}/elements")).and_then(Value::as_array) {
        for el in elems {
            if let Some(c) = el.pointer("/text_run/content").and_then(Value::as_str) {
                if let Some(name) = my_name.filter(|n| !n.is_empty())
                    && c.contains(&format!("@{name}"))
                {
                    mentioned_me = true;
                }
                text.push_str(&replace_open_ids_in_text(c, user_names));
            } else if let Some(uid) = el.pointer("/mention_user/user_id").and_then(Value::as_str) {
                if my_open_id.is_some_and(|me| me == uid) {
                    mentioned_me = true;
                }
                text.push_str(&format!("@{}", display_person_name(uid, user_names)));
            } else if let Some(u) = el.pointer("/mention_doc/url").and_then(Value::as_str) {
                text.push_str(u);
            } else if let Some(eq) = el.pointer("/equation/content").and_then(Value::as_str) {
                text.push_str(eq);
            }
        }
    }
    (text.trim().to_string(), mentioned_me)
}

/// 解析飞书云文档 blocks 为 Markdown 与可转任务条目。
pub fn parse_docx_blocks(
    binding: &FeishuBinding,
    my_open_id: Option<&str>,
    my_name: Option<&str>,
    user_names: &HashMap<String, String>,
    blocks: &[Value],
) -> (Vec<UpsertFeishuItem>, String) {
    let mut md_lines = Vec::new();
    let mut items = Vec::new();
    let now = now_ms();

    for b in blocks {
        let bt = b.get("block_type").and_then(Value::as_i64).unwrap_or(0);
        let bid = b.get("block_id").and_then(Value::as_str).unwrap_or("");
        let (field_key, prefix, is_todo, is_list) = match bt {
            2 => ("text", "", false, false),
            3 => ("heading1", "# ", false, false),
            4 => ("heading2", "## ", false, false),
            5 => ("heading3", "### ", false, false),
            6 => ("heading4", "#### ", false, false),
            7 => ("heading5", "##### ", false, false),
            8 => ("heading6", "###### ", false, false),
            12 => ("bullet", "- ", false, true),
            13 => ("ordered", "1. ", false, true),
            14 => ("code", "```\n", false, false),
            15 => ("quote", "> ", false, false),
            17 => ("todo", "- [ ] ", true, true),
            22 => {
                md_lines.push("---".into());
                continue;
            }
            _ => continue,
        };
        let (text, mentioned_me) = extract_block_elements(b, field_key, my_open_id, my_name, user_names);
        if text.is_empty() {
            continue;
        }
        let todo_done = is_todo && b.pointer("/todo/style/done").and_then(Value::as_bool).unwrap_or(false);
        if bt == 14 {
            md_lines.push(format!("```\n{text}\n```"));
        } else if is_todo {
            md_lines.push(format!("- [{}] {text}", if todo_done { "x" } else { " " }));
        } else {
            md_lines.push(format!("{prefix}{text}"));
        }

        let looks_actionable = mentioned_me
            || (is_todo && !todo_done)
            || (is_list && matches!(binding.kind, FeishuDocKind::Buglist | FeishuDocKind::Requirement) && text.chars().count() >= 4)
            || text.to_lowercase().contains("[bug]")
            || text.contains("【Bug】")
            || text.contains("【需求】");

        if looks_actionable && !bid.is_empty() {
            let source_kind = if mentioned_me {
                FeishuItemSource::Mention
            } else {
                FeishuItemSource::Section
            };
            let item_type = if mentioned_me {
                FeishuItemType::Mention
            } else if binding.kind == FeishuDocKind::Buglist || text.to_lowercase().contains("bug") {
                FeishuItemType::Bug
            } else {
                FeishuItemType::Requirement
            };
            let title: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(72).collect();
            let source_url = build_item_source_url(
                &binding.doc_url,
                binding.doc_type,
                binding.table_id.as_deref(),
                source_kind,
                bid,
            );
            let rev = hash_hex(&[bid, &text, if todo_done { "1" } else { "0" }, if mentioned_me { "m1" } else { "m0" }]);
            let mut meta = Map::new();
            meta.insert("block_type".into(), json!(bt));
            meta.insert("done".into(), json!(todo_done));
            if mentioned_me {
                meta.insert("mention_reason".into(), json!("正文 @我"));
            }
            items.push(UpsertFeishuItem {
                binding_id: binding.id.clone(),
                project_id: binding.project_id.clone(),
                table_id: None,
                table_name: Some(BODY_GROUP.into()),
                source_kind,
                external_id: bid.to_string(),
                item_type,
                title,
                content: text,
                author_name: None,
                author_open_id: None,
                mentioned_me,
                source_closed: todo_done,
                source_url,
                revision_hash: rev,
                raw_meta: Some(Value::Object(meta)),
                source_updated_at: now,
            });
        }
    }

    (items, md_lines.join("\n\n"))
}

/// 解析飞书电子表格二维单元格数据为条目与 Markdown 表格。
pub fn parse_sheet_values(
    binding: &FeishuBinding,
    sheet_id: Option<&str>,
    sheet_title: Option<&str>,
    my_name: Option<&str>,
    user_names: &HashMap<String, String>,
    values: &[Vec<Value>],
) -> (Vec<UpsertFeishuItem>, String) {
    let Some((header_raw, rows)) = values.split_first() else {
        return (Vec::new(), String::new());
    };
    let headers: Vec<String> = header_raw
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let s = match v {
                Value::String(s) => s.trim().to_string(),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            };
            if s.is_empty() { format!("列{}", i + 1) } else { s }
        })
        .collect();
    let mut records = Vec::new();
    for (idx, row) in rows.iter().enumerate() {
        let mut fields = Map::new();
        let mut any = false;
        for (c, cell) in row.iter().enumerate() {
            if let Some(col) = headers.get(c) {
                let s = match cell {
                    Value::Null => String::new(),
                    Value::String(s) => s.trim().to_string(),
                    Value::Number(n) => n.to_string(),
                    Value::Bool(b) => if *b { "是" } else { "否" }.into(),
                    other => other.to_string(),
                };
                if !s.is_empty() {
                    any = true;
                    fields.insert(col.clone(), Value::String(s));
                }
            }
        }
        if any {
            records.push(json!({
                "record_id": format!("row_{}", idx + 2),
                "fields": fields,
            }));
        }
    }
    let kind = sheet_title.map(|t| infer_subtable_kind(t, binding.kind)).unwrap_or(binding.kind);
    parse_bitable_records(binding, sheet_id, sheet_title, kind, None, my_name, user_names, &headers, &records)
}

// ---------------------------------------------------------------- M3: Hub 团队源头同步与写回辅助

/// 多维表单选/多选字段的单个选项定义。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BitableSelectOption {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<i64>,
}

/// 多维表子表单个字段的结构元数据（支持任意映射列的类型判断与选项创建）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BitableFieldMeta {
    #[serde(default)]
    pub field_id: String,
    pub field_name: String,
    pub field_type: i64,
    #[serde(default)]
    pub options: Vec<BitableSelectOption>,
    #[serde(skip_serializing, default)]
    pub raw_property: Option<Value>,
}

/// 多维表列结构提示（用于 Hub 建源记录、需求拆解写入与认领/完成状态回写）。
#[derive(Debug, Clone, Default)]
pub struct BitableSchemaHint {
    pub title_field: Option<String>,
    pub desc_field: Option<String>,
    pub status_field: Option<String>,
    /// 状态列类型（3=单选, 1=文本等）
    pub status_field_type: i64,
    /// 单选状态列既有选项名列表（用于同义词自适应匹配，防受限表 400）
    pub status_options: Vec<String>,
    /// `(列名, 飞书字段类型: 11=人员, 1=文本等)`
    pub assignee_field: Option<(String, i64)>,
    pub reporter_field: Option<(String, i64)>,
    pub priority_field: Option<String>,
    pub note_field: Option<String>,
    pub code_field: Option<String>,
    pub acceptance_field: Option<String>,
    pub source_field: Option<String>,
    pub module_field: Option<String>,
    /// 自动探测到的分组/版本列（单选/多选/文本）
    pub version_field: Option<String>,
    /// 子表全量字段元数据（用于显式字段映射与单选/多选选项匹配和新建）
    pub fields: Vec<BitableFieldMeta>,
}

impl BitableSchemaHint {
    pub fn from_fields(fields: &[Value]) -> Self {
        let mut names = Vec::new();
        let mut types: HashMap<String, i64> = HashMap::new();
        let mut options_by_col: HashMap<String, Vec<String>> = HashMap::new();
        let mut metas = Vec::new();
        for f in fields {
            if let Some(name) = f.get("field_name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                let field_id = f.get("field_id").and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
                let ft = f.get("type").and_then(Value::as_i64).unwrap_or(1);
                let raw_property = f.get("property").filter(|p| !p.is_null()).cloned();
                let mut select_opts = Vec::new();
                if let Some(opts) = f.pointer("/property/options").and_then(Value::as_array) {
                    let mut opt_names = Vec::new();
                    for o in opts {
                        if let Some(opt_name) = o.get("name").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                            opt_names.push(opt_name.to_string());
                            select_opts.push(BitableSelectOption {
                                id: o.get("id").and_then(Value::as_str).map(str::to_string),
                                name: opt_name.to_string(),
                                color: o.get("color").and_then(Value::as_i64),
                            });
                        }
                    }
                    if !opt_names.is_empty() {
                        options_by_col.insert(name.to_string(), opt_names);
                    }
                }
                names.push(name.to_string());
                types.insert(name.to_string(), ft);
                metas.push(BitableFieldMeta {
                    field_id,
                    field_name: name.to_string(),
                    field_type: ft,
                    options: select_opts,
                    raw_property,
                });
            }
        }
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let title_field = match_col(
            &refs,
            &["标题", "问题", "缺陷", "bug", "需求", "名称", "摘要", "任务", "事项", "title", "summary", "name"],
        )
        .or_else(|| refs.first().copied())
        .map(str::to_string);
        let desc_field = match_col(
            &refs,
            &["描述", "详情", "复现", "说明", "内容", "description", "detail"],
        )
        .filter(|c| Some(*c) != title_field.as_deref())
        .map(str::to_string);
        let status_field = match_col(&refs, &["状态", "进度", "处理状态", "解决状态", "status", "state"]).map(str::to_string);
        let status_field_type = status_field
            .as_deref()
            .and_then(|c| types.get(c).copied())
            .unwrap_or(1);
        let status_options = status_field
            .as_deref()
            .and_then(|c| options_by_col.get(c).cloned())
            .unwrap_or_default();
        let assignee_candidates: Vec<&str> = refs
            .iter()
            .copied()
            .filter(|c| !is_creator_col_name(c))
            .collect();
        // 优先命中人员列（type=11），防止「研发模块/开发类型」等文本/单选列抢占真实人员负责人列；
        // 同为人员列时优先主负责人/开发负责人，避让「产品负责人/设计负责人」等辅助角色列；
        // 若无人员列匹配，再退回全候选列匹配（兼容文本/单选型负责人列）。
        let person_assignee_candidates: Vec<&str> = assignee_candidates
            .iter()
            .copied()
            .filter(|c| types.get(*c).copied() == Some(11))
            .collect();
        let assignee_field = pick_assignee_col(&person_assignee_candidates)
            .or_else(|| pick_assignee_col(&assignee_candidates))
            .map(|c| (c.to_string(), *types.get(c).unwrap_or(&1)));
        let reporter_field = match_col(
            &refs,
            &["提出人", "报告人", "反馈人", "提交人", "reporter", "author"],
        )
        .map(|c| (c.to_string(), *types.get(c).unwrap_or(&1)));
        let priority_field = match_col(&refs, &["优先级", "严重程度", "等级", "p级", "priority", "severity"]).map(str::to_string);
        let note_field = match_col(&refs, &["处理说明", "解决说明", "修复说明", "备注", "进展", "结论", "resolution", "note"])
            .filter(|c| Some(*c) != desc_field.as_deref() && Some(*c) != title_field.as_deref())
            .map(str::to_string);
        let code_field = match_col(&refs, &["编号", "需求编号", "条目编号", "单号", "req_id", "code"])
            .filter(|c| Some(*c) != title_field.as_deref())
            .map(str::to_string);
        let acceptance_field = match_col(&refs, &["验收标准", "验收条件", "验收", "acceptance", "criteria"])
            .filter(|c| Some(*c) != title_field.as_deref() && Some(*c) != desc_field.as_deref())
            .map(str::to_string);
        let source_field = match_col(&refs, &["原文溯源", "需求来源", "原文", "来源", "source", "reference"])
            .filter(|c| Some(*c) != title_field.as_deref() && Some(*c) != desc_field.as_deref())
            .map(str::to_string);
        let module_field = match_col(&refs, &["端与模块", "建议端与模块", "建议模块", "归属模块", "模块", "业务端", "module", "component", "end"])
            .filter(|c| Some(*c) != title_field.as_deref() && Some(*c) != desc_field.as_deref())
            .map(str::to_string);
        let version_candidates: Vec<&str> = refs
            .iter()
            .copied()
            .filter(|c| {
                Some(*c) != title_field.as_deref()
                    && Some(*c) != desc_field.as_deref()
                    && Some(*c) != status_field.as_deref()
                    && Some(*c) != priority_field.as_deref()
                    && assignee_field.as_ref().is_none_or(|(a, _)| a != c)
                    && reporter_field.as_ref().is_none_or(|(r, _)| r != c)
            })
            .collect();
        let version_field = match_col(
            &version_candidates,
            &[
                "版本", "所属版本", "迭代版本", "目标版本", "修复版本", "发现版本",
                "分组", "所属分组", "迭代", "所属迭代", "version", "release", "milestone", "group", "sprint", "iteration",
            ],
        )
        .map(str::to_string);

        Self {
            title_field,
            desc_field,
            status_field,
            status_field_type,
            status_options,
            assignee_field,
            reporter_field,
            priority_field,
            note_field,
            code_field,
            acceptance_field,
            source_field,
            module_field,
            version_field,
            fields: metas,
        }
    }

    /// 按列名查找子表字段元数据（精确匹配优先，其次忽略首尾空白与大小写）。
    pub fn find_field(&self, name: &str) -> Option<&BitableFieldMeta> {
        let target = name.trim();
        if target.is_empty() {
            return None;
        }
        self.fields
            .iter()
            .find(|f| f.field_name == target)
            .or_else(|| self.fields.iter().find(|f| f.field_name.trim().eq_ignore_ascii_case(target)))
    }

    /// 解析负责人目标列（支持显式字段映射覆盖自动探测）。
    pub fn resolve_assignee_field(&self, configured_name: Option<&str>) -> Option<(String, i64)> {
        if let Some(cfg) = configured_name.map(str::trim).filter(|s| !s.is_empty()) {
            return self.find_field(cfg).map(|f| (f.field_name.clone(), f.field_type));
        }
        self.assignee_field.clone()
    }

    /// 按生命周期阶段自适应匹配多维表单选列（`type=3`）既有同义词选项，防止受限表自动新增选项报 400。
    pub fn resolve_status_value(&self, stage: &str) -> String {
        let candidates: &[&str] = match stage {
            "create" | "release" => &["待处理", "待认领", "待修复", "未开始", "待讨论", "Open", "Todo"],
            "claim" => &["处理中", "进行中", "修复中", "开发中", "In Progress"],
            "done" => &["待验收", "待验证", "已修复", "待测试", "已完成", "Resolved", "Done"],
            "cancel" => &[
                "已取消", "不予处理", "作废", "已作废", "已关闭", "已拒绝", "暂缓", "搁置",
                "Cancelled", "Canceled", "Closed", "Rejected",
            ],
            other => return other.to_string(),
        };
        if self.status_field_type == 3 && !self.status_options.is_empty() {
            for cand in candidates {
                if let Some(matched) = self
                    .status_options
                    .iter()
                    .find(|opt| opt.trim().eq_ignore_ascii_case(cand))
                {
                    return matched.clone();
                }
            }
        }
        candidates[0].to_string()
    }

    /// 检查单选状态列中是否已有可匹配目标阶段的预设选项（文本列恒返回 true）。
    pub fn has_matching_status_option(&self, stage: &str) -> bool {
        if self.status_field_type != 3 || self.status_options.is_empty() {
            return true;
        }
        let val = self.resolve_status_value(stage);
        self.status_options
            .iter()
            .any(|opt| opt.trim().eq_ignore_ascii_case(&val))
    }
}

/// 在多维表描述列末尾的 `[DevPulse:<token>]` 幂等标记之前插入补充说明，严守不破坏恢复标记并封顶字节上限。
pub fn insert_supplement_preserving_marker(
    existing_desc: &str,
    supplement_line: &str,
    max_bytes: usize,
) -> String {
    let limit = max_bytes.max(256);
    let sup = supplement_line.trim();
    if sup.is_empty() {
        return existing_desc.to_string();
    }
    let (body_part, marker_part) = if let Some(idx) = existing_desc.rfind("[DevPulse:") {
        (existing_desc[..idx].trim_end(), existing_desc[idx..].trim())
    } else {
        (existing_desc.trim_end(), "")
    };
    let mut merged = if body_part.is_empty() {
        sup.to_string()
    } else {
        format!("{body_part}\n\n{sup}")
    };
    let marker_suffix = if marker_part.is_empty() {
        String::new()
    } else {
        format!("\n\n{marker_part}")
    };
    let body_budget = limit.saturating_sub(marker_suffix.len());
    if merged.len() > body_budget {
        let mut cut = body_budget;
        while cut > 0 && !merged.is_char_boundary(cut) {
            cut -= 1;
        }
        merged.truncate(cut);
        merged = merged.trim_end().to_string();
    }
    if marker_suffix.is_empty() {
        merged
    } else if merged.is_empty() {
        marker_part.to_string()
    } else {
        format!("{merged}{marker_suffix}")
    }
}

/// 按多维表实有列结构构造需求拆解单条目的写入字段（无专用列时自动将编号/验收/溯源/端与模块收敛入描述列，绝不丢信息）。
#[allow(clippy::too_many_arguments)]
pub fn build_requirement_bitable_fields(
    hint: &BitableSchemaHint,
    item: &devpulse_core::requirements::RequirementDraftItem,
    batch_title: &str,
    source_title: &str,
    source_url: Option<&str>,
    status_label: &str,
    reporter_open_id: Option<&str>,
    reporter_name: Option<&str>,
    assignee_open_id: Option<&str>,
    assignee_name: Option<&str>,
) -> Value {
    let mut fields = Map::new();
    let code = item.code.trim();
    let raw_title = item.title.trim();
    let title_col = hint.title_field.clone().unwrap_or_else(|| "标题".into());
    if let Some(ref code_col) = hint.code_field {
        fields.insert(code_col.clone(), json!(code));
        fields.insert(title_col, json!(raw_title));
    } else if !code.is_empty() && !raw_title.starts_with(code) && !raw_title.starts_with(&format!("[{code}]")) {
        fields.insert(title_col, json!(format!("[{code}] {raw_title}")));
    } else {
        fields.insert(title_col, json!(raw_title));
    }

    let structured_body =
        devpulse_core::requirements::format_requirement_body(item, batch_title, source_title, source_url);
    if let Some(ref desc_col) = hint.desc_field {
        fields.insert(desc_col.clone(), json!(structured_body));
    }
    if let Some(ref ac_col) = hint.acceptance_field {
        let joined = item
            .acceptance_criteria
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .enumerate()
            .map(|(i, s)| format!("{}. {s}", i + 1))
            .collect::<Vec<_>>()
            .join("\n");
        if !joined.is_empty() {
            fields.insert(ac_col.clone(), json!(joined));
        }
    }
    if let Some(ref src_col) = hint.source_field {
        let mut src_parts = Vec::new();
        if let Some(a) = item.source_anchor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            src_parts.push(a.to_string());
        }
        if !item.source_quote.trim().is_empty() {
            src_parts.push(item.source_quote.trim().to_string());
        }
        if let Some(u) = source_url.map(str::trim).filter(|s| !s.is_empty()) {
            src_parts.push(u.to_string());
        }
        if !src_parts.is_empty() {
            fields.insert(src_col.clone(), json!(src_parts.join("\n")));
        }
    }
    if let Some(ref mod_col) = hint.module_field {
        let end = item.suggested_end.trim();
        let module = item.suggested_module.trim();
        let val = match (end.is_empty(), module.is_empty()) {
            (false, false) => format!("{end} / {module}"),
            (false, true) => end.to_string(),
            (true, false) => module.to_string(),
            (true, true) => String::new(),
        };
        if !val.is_empty() {
            fields.insert(mod_col.clone(), json!(val));
        }
    }
    if let Some(ref prio_col) = hint.priority_field {
        fields.insert(
            prio_col.clone(),
            json!(devpulse_core::requirements::normalize_priority(&item.priority)),
        );
    }
    if let Some(ref status_col) = hint.status_field {
        fields.insert(status_col.clone(), json!(status_label));
    }
    if let Some((ref rep_col, ftype)) = hint.reporter_field {
        if ftype == 11 {
            if let Some(oid) = reporter_open_id.filter(|s| !s.is_empty()) {
                fields.insert(rep_col.clone(), json!([{ "id": oid }]));
            }
        } else if let Some(name) = reporter_name.filter(|s| !s.is_empty()) {
            fields.insert(rep_col.clone(), json!(name));
        }
    }
    if let Some((ref ass_col, ftype)) = hint.assignee_field {
        if ftype == 11 {
            if let Some(oid) = assignee_open_id.filter(|s| !s.is_empty()) {
                fields.insert(ass_col.clone(), json!([{ "id": oid }]));
            }
        } else if let Some(name) = assignee_name.filter(|s| !s.is_empty()) {
            fields.insert(ass_col.clone(), json!(name));
        }
    }
    Value::Object(fields)
}

/// 面向 Hub 团队协同解析出的单条飞书源头事项（多维表记录或云文档评论）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubFeishuSourceItem {
    /// `feishu_record` | `feishu_mention`
    pub source_kind: String,
    /// 幂等唯一键：`{doc_token}:{table_id}:{record_or_comment_id}`
    pub source_ref: String,
    pub source_url: String,
    pub title: String,
    pub body: String,
    pub table_id: Option<String>,
    pub table_name: Option<String>,
    pub record_id: Option<String>,
    /// 明确负责人 / 评论 `@` 命中的 `open_id` 列表（按出现顺序）
    pub assignee_open_ids: Vec<String>,
    /// 飞书源头展示的负责人名称（已绑定成员按 Hub `display_name` 规范化，未绑定保留飞书名）
    pub assignee_name: Option<String>,
    /// 飞书多维表单元格里飞书原生渲染的原始负责人姓名（不经 Hub `display_name` 覆盖，用于检测「Hub 名 ≠ 飞书实显名 / 疑似串绑」）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_assignee_name: Option<String>,
    pub reporter_name: Option<String>,
    /// 提报人/评论作者的飞书 `open_id`（用于 Hub 映射已绑定团队成员，避免误标「未绑定」）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reporter_open_id: Option<String>,
    pub priority: Option<String>,
    pub feishu_status: Option<String>,
    pub is_closed: bool,
    /// 云文档/多维表评论接口对应的合法 `file_type`（`doc` / `docx` / `sheet` / `bitable` / `file` / `slides`），多维表记录留空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_type: Option<String>,
}

/// 将飞书多维表子表记录解析为 Hub 源头事项列表（支持有负责人→定向胶囊、无负责人→待认领池、已关闭→收敛）。
#[allow(clippy::too_many_arguments)]
pub fn parse_hub_bitable_records(
    doc_url: &str,
    doc_token: &str,
    table_id: &str,
    table_name: Option<&str>,
    field_names: &[String],
    records: &[Value],
    user_names: &HashMap<String, String>,
) -> Vec<HubFeishuSourceItem> {
    parse_hub_bitable_records_with_assignee_col(
        doc_url,
        doc_token,
        table_id,
        table_name,
        field_names,
        records,
        user_names,
        None,
    )
}

/// 同 `parse_hub_bitable_records`，支持显式传入项目飞书源配置的负责人列名（与写入/回写列严格同源）。
#[allow(clippy::too_many_arguments)]
pub fn parse_hub_bitable_records_with_assignee_col(
    doc_url: &str,
    doc_token: &str,
    table_id: &str,
    table_name: Option<&str>,
    field_names: &[String],
    records: &[Value],
    user_names: &HashMap<String, String>,
    configured_assignee_col: Option<&str>,
) -> Vec<HubFeishuSourceItem> {
    let mut cols: Vec<String> = field_names.to_vec();
    if cols.is_empty() {
        for r in records {
            if let Some(obj) = r.get("fields").and_then(Value::as_object) {
                for k in obj.keys() {
                    if !cols.contains(k) {
                        cols.push(k.clone());
                    }
                }
            }
        }
    }
    let col_refs: Vec<&str> = cols.iter().map(String::as_str).collect();
    let title_col = match_col(
        &col_refs,
        &["标题", "问题", "缺陷", "bug", "需求", "名称", "摘要", "任务", "事项", "title", "summary", "name"],
    )
    .or_else(|| col_refs.first().copied());
    let desc_col = match_col(
        &col_refs,
        &["描述", "详情", "复现", "说明", "内容", "备注", "进展", "description", "detail", "note"],
    );
    let status_col = match_col(&col_refs, &["状态", "进度", "处理状态", "解决状态", "status", "state"]);
    let prio_col = match_col(&col_refs, &["优先级", "严重程度", "等级", "p级", "priority", "severity"]);
    let assignee_candidates: Vec<&str> = col_refs
        .iter()
        .copied()
        .filter(|c| !is_creator_col_name(c))
        .collect();
    let assignee_col = configured_assignee_col
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|cfg| {
            col_refs
                .iter()
                .copied()
                .find(|c| *c == cfg)
                .or_else(|| col_refs.iter().copied().find(|c| c.trim().eq_ignore_ascii_case(cfg)))
        })
        .or_else(|| pick_assignee_col(&assignee_candidates));
    let reporter_col = match_col(
        &col_refs,
        &["提出人", "报告人", "反馈人", "创建人", "提报人", "发现人", "测试人", "测试", "提交人", "reporter", "creator"],
    );

    let mut out = Vec::new();
    for rec in records {
        let record_id = rec.get("record_id").and_then(Value::as_str).unwrap_or("").trim();
        let Some(fields) = rec.get("fields").and_then(Value::as_object) else {
            continue;
        };
        if record_id.is_empty() || fields.is_empty() {
            continue;
        }

        let mut flat: HashMap<&str, CellExtract> = HashMap::new();
        let mut assignee_open_ids = Vec::new();
        let mut mention_open_ids = Vec::new();
        let mut raw_assignee_name: Option<String> = None;
        let empty_names = HashMap::new();
        for (k, v) in fields {
            let cell = extract_bitable_cell_prefer_known(v, user_names);
            // 当表内已明确识别出主负责人列（如「负责人」/「开发负责人」）时，仅采信该列，
            // 避免主负责人为空时误把「测试人」「测试负责人」等其他人员列抓成负责人而跳过待认领池。
            let is_primary_assignee = match assignee_col {
                Some(col) => k.as_str() == col,
                None => is_assignee_col_name(k),
            };
            if is_primary_assignee {
                for oid in &cell.person_open_ids {
                    if !assignee_open_ids.contains(oid) {
                        assignee_open_ids.push(oid.clone());
                    }
                }
                if raw_assignee_name.is_none() {
                    let raw_text = extract_bitable_cell(v, &empty_names).text;
                    let trimmed = raw_text.trim();
                    if !trimmed.is_empty()
                        && !trimmed.starts_with("ou_")
                        && !is_placeholder_feishu_name(trimmed)
                    {
                        raw_assignee_name = Some(trimmed.to_string());
                    }
                }
            }
            if !is_creator_col_name(k) {
                for oid in &cell.mention_open_ids {
                    if !mention_open_ids.contains(oid) {
                        mention_open_ids.push(oid.clone());
                    }
                }
            }
            flat.insert(k.as_str(), cell);
        }

        let get_text = |col: Option<&str>| -> String {
            col.and_then(|c| flat.get(c)).map(|ce| ce.text.trim().to_string()).unwrap_or_default()
        };

        let title = {
            let t = get_text(title_col);
            if !t.is_empty() {
                t
            } else {
                col_refs
                    .iter()
                    .find_map(|c| flat.get(*c).map(|ce| ce.text.trim()).filter(|s| !s.is_empty()))
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("记录 {record_id}"))
            }
        };
        let desc = get_text(desc_col);
        let status_v = get_text(status_col);
        let prio_v = get_text(prio_col);
        let mut assignee_v = get_text(assignee_col);
        if assignee_v.is_empty() && assignee_col.is_none() {
            for (k, ce) in &flat {
                if is_assignee_col_name(k) && !ce.text.trim().is_empty() {
                    assignee_v = ce.text.trim().to_string();
                    break;
                }
            }
        }
        let has_explicit_assignee_text = !assignee_v.is_empty() && !is_placeholder_feishu_name(&assignee_v);
        // 仅在主负责人列既无人员 open_id 也无显式文本负责人时，才把正文富文本 @提及作为候选指派人；
        // 防止文本型「负责人」列已写明认领人（如「成员乙」）时被正文 `@其他成员` 劫持覆盖。
        if assignee_open_ids.is_empty() && !has_explicit_assignee_text {
            assignee_open_ids = mention_open_ids;
        }
        let mut reporter_v = get_text(reporter_col);
        let mut reporter_open_id = reporter_col
            .and_then(|c| flat.get(c))
            .and_then(|ce| ce.person_open_ids.first().cloned());
        if (reporter_v.is_empty() || reporter_open_id.is_none())
            && let Some(cb) = rec.get("created_by")
        {
            let ce = extract_bitable_cell_prefer_known(cb, user_names);
            if reporter_v.is_empty() && !ce.text.is_empty() {
                reporter_v = ce.text;
            }
            if reporter_open_id.is_none() {
                reporter_open_id = ce.person_open_ids.into_iter().next();
            }
        }

        let mut body_lines = Vec::new();
        if !desc.is_empty() {
            body_lines.push(desc);
        }
        for c in &col_refs {
            if Some(*c) == title_col || Some(*c) == desc_col {
                continue;
            }
            if let Some(ce) = flat.get(*c)
                && !ce.text.trim().is_empty()
            {
                body_lines.push(format!("- {c}：{}", ce.text.trim()));
            }
        }

        let ext_id = format!("{table_id}:{record_id}");
        let source_url = build_item_source_url(
            doc_url,
            FeishuDocType::Bitable,
            Some(table_id),
            FeishuItemSource::Record,
            &ext_id,
        );

        out.push(HubFeishuSourceItem {
            source_kind: "feishu_record".into(),
            source_ref: format!("{doc_token}:{table_id}:{record_id}"),
            source_url,
            title,
            body: body_lines.join("\n"),
            table_id: Some(table_id.to_string()),
            table_name: table_name.map(str::to_string),
            record_id: Some(record_id.to_string()),
            assignee_open_ids,
            assignee_name: (!assignee_v.is_empty()).then_some(assignee_v),
            raw_assignee_name,
            reporter_name: (!reporter_v.is_empty()).then_some(reporter_v),
            reporter_open_id,
            priority: (!prio_v.is_empty()).then_some(prio_v),
            feishu_status: (!status_v.is_empty()).then_some(status_v.clone()),
            is_closed: is_closed_feishu_status(&status_v),
            file_type: None,
        });
    }
    out
}

/// DevPulse 回写到飞书云文档/多维表评论中的系统回复类型（绝不匹配人类普通回复）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DevPulseReplyKind {
    /// `[DevPulse] {who} 已认领处理`
    Claim,
    /// `[DevPulse] 已释放回待认领池`
    Release,
    /// `[DevPulse] 已完成（待验收）` 或 `[DevPulse] 已完成（待验收）：{note}`
    Done { has_note: bool },
    /// `[DevPulse] 已取消（操作人：{who}）`
    Cancel,
    /// `[DevPulse · {who}] {body}`
    Supplement,
}

/// 归一化评论回复文本用于幂等与去重比对（折叠连续空白与换行差异）。
pub fn normalize_comment_reply_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// 识别飞书评论回复是否为 DevPulse 自动回写的系统回复；人类回复一律返回 `None`。
pub fn classify_devpulse_comment_reply(text: &str) -> Option<DevPulseReplyKind> {
    let norm = normalize_comment_reply_text(text);
    if let Some(rest) = norm.strip_prefix("[DevPulse] ") {
        let rest = rest.trim();
        if rest.ends_with("已认领处理") || rest == "已认领" {
            return Some(DevPulseReplyKind::Claim);
        }
        if rest == "已释放回待认领池" {
            return Some(DevPulseReplyKind::Release);
        }
        if rest == "已完成（待验收）" {
            return Some(DevPulseReplyKind::Done { has_note: false });
        }
        if rest.starts_with("已完成（待验收）：") || rest.starts_with("已完成（待验收）:") {
            let note_part = rest
                .strip_prefix("已完成（待验收）：")
                .or_else(|| rest.strip_prefix("已完成（待验收）:"))
                .unwrap_or("")
                .trim();
            return Some(DevPulseReplyKind::Done {
                has_note: !note_part.is_empty(),
            });
        }
        if rest.starts_with("已取消") {
            return Some(DevPulseReplyKind::Cancel);
        }
        return None;
    }
    if norm.starts_with("[DevPulse · ") || norm.starts_with("[DevPulse·") {
        return Some(DevPulseReplyKind::Supplement);
    }
    None
}

/// 判断评论回复是否为 DevPulse 自动回写文本。
pub fn is_devpulse_comment_reply(text: &str) -> bool {
    classify_devpulse_comment_reply(text).is_some()
}

/// 从单条飞书 Drive 评论回复 JSON 提取纯文本内容（与 `parse_hub_comments` 同源）。
pub fn extract_comment_reply_text(reply: &Value, user_names: &HashMap<String, String>) -> String {
    let mut segs = Vec::new();
    if let Some(elems) = reply.pointer("/content/elements").and_then(Value::as_array) {
        for el in elems {
            match el.get("type").and_then(Value::as_str).unwrap_or("") {
                "text_run" => {
                    if let Some(t) = el.pointer("/text_run/text").and_then(Value::as_str) {
                        segs.push(replace_open_ids_in_text(t, user_names));
                    }
                }
                "person" | "mention" | "mention_user" => {
                    let uid = el
                        .pointer("/person/user_id")
                        .or_else(|| el.pointer("/person/open_id"))
                        .or_else(|| el.pointer("/person/id"))
                        .or_else(|| el.pointer("/mention_user/user_id"))
                        .or_else(|| el.pointer("/mention/user_id"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if !uid.is_empty() {
                        segs.push(format!("@{}", display_person_name(uid, user_names)));
                    }
                }
                "docs_link" => {
                    if let Some(u) = el.pointer("/docs_link/url").and_then(Value::as_str) {
                        segs.push(u.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    segs.join("").trim().to_string()
}

fn reply_create_time(reply: &Value) -> Option<i64> {
    reply
        .get("create_time")
        .and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok())))
        .filter(|&t| t > 0)
}

/// 当评论回复全部携带有效 `create_time` 时按时间稳定升序排列，避免乱序返回导致标题或去重误判；否则保持原序。
pub fn order_comment_reply_indices(replies: &[Value]) -> Vec<usize> {
    let mut indices: Vec<usize> = (0..replies.len()).collect();
    if replies.len() > 1 && replies.iter().all(|r| reply_create_time(r).is_some()) {
        indices.sort_by_key(|&i| reply_create_time(&replies[i]).unwrap_or(0));
    }
    indices
}

/// 扫描按时间排列的评论回复文本列表，找出冗余的 DevPulse 重复回复下标（按升序去重返回）。
///
/// 规则：
/// - 绝不触碰任何人类评论（`classify_devpulse_comment_reply == None`）；
/// - 同一生命周期内（无中间 `Release`/`Done`/`Cancel` 切段）完全相同的 `Claim` / `Cancel` 仅保留首条，清理后续重复（如 94-CMT 双认领）；
/// - 同一生命周期内重复 `Done`：完全相同仅保留首条（如 93-CMT 双完成说明）；若一条无说明、一条带说明，保留带说明条目并清理无说明条目；
/// - 连续重复 `Release` 仅保留首条；正常的 `Claim -> Release -> Claim` 两次认领均完整保留；
/// - 内容完全相同的 `[DevPulse · ...]` 补充说明仅保留首条。
pub fn find_duplicate_devpulse_reply_indices(texts: &[String]) -> Vec<usize> {
    let mut dups = Vec::new();
    let mut current_claim: Option<(usize, String)> = None;
    let mut current_release: Option<usize> = None;
    let mut current_done: Option<(usize, String, bool)> = None;
    let mut current_cancel: Option<(usize, String)> = None;
    let mut seen_supplements: HashSet<String> = HashSet::new();

    for (idx, raw) in texts.iter().enumerate() {
        let Some(kind) = classify_devpulse_comment_reply(raw) else {
            continue;
        };
        let norm = normalize_comment_reply_text(raw);
        match kind {
            DevPulseReplyKind::Claim => {
                if let Some((_, ref kept_norm)) = current_claim {
                    if *kept_norm == norm {
                        dups.push(idx);
                    } else {
                        current_claim = Some((idx, norm));
                        current_release = None;
                        current_done = None;
                        current_cancel = None;
                    }
                } else {
                    current_claim = Some((idx, norm));
                    current_release = None;
                    current_done = None;
                    current_cancel = None;
                }
            }
            DevPulseReplyKind::Release => {
                if current_release.is_some() {
                    dups.push(idx);
                } else {
                    current_release = Some(idx);
                    current_claim = None;
                    current_done = None;
                    current_cancel = None;
                }
            }
            DevPulseReplyKind::Done { has_note } => {
                if let Some((kept_idx, ref kept_norm, kept_has_note)) = current_done {
                    if *kept_norm == norm {
                        dups.push(idx);
                    } else if kept_has_note && !has_note {
                        dups.push(idx);
                    } else if !kept_has_note && has_note {
                        dups.push(kept_idx);
                        current_done = Some((idx, norm, true));
                    } else {
                        current_done = Some((idx, norm, has_note));
                    }
                } else {
                    current_done = Some((idx, norm, has_note));
                    current_claim = None;
                    current_release = None;
                    current_cancel = None;
                }
            }
            DevPulseReplyKind::Cancel => {
                if let Some((_, ref kept_norm)) = current_cancel {
                    if *kept_norm == norm {
                        dups.push(idx);
                    } else {
                        current_cancel = Some((idx, norm));
                        current_claim = None;
                        current_release = None;
                        current_done = None;
                    }
                } else {
                    current_cancel = Some((idx, norm));
                    current_claim = None;
                    current_release = None;
                    current_done = None;
                }
            }
            DevPulseReplyKind::Supplement => {
                if !seen_supplements.insert(norm) {
                    dups.push(idx);
                }
            }
        }
    }

    dups.sort_unstable();
    dups.dedup();
    dups
}

/// 去除评论回复列表中的冗余 DevPulse 系统重复回复，保留人类回复与合法生命周期记录。
pub fn dedup_devpulse_comment_replies(texts: &[String]) -> Vec<String> {
    let dups: HashSet<usize> = find_duplicate_devpulse_reply_indices(texts).into_iter().collect();
    texts
        .iter()
        .enumerate()
        .filter_map(|(i, t)| (!dups.contains(&i)).then(|| t.clone()))
        .collect()
}

/// 检查评论线程现有回复是否已包含本次待回写的 DevPulse 状态/补充回复（写入前幂等防重）。
///
/// 返回 `(already_present, superseded_bare_done_idx)`：
/// - `already_present == true`：无需再次 `POST .../replies`；
/// - `superseded_bare_done_idx == Some(i)`：即将写入带说明的 `done` 回复，写入成功后可顺带清理旧的无说明 `done` 回复 `i`。
pub fn inspect_comment_writeback_idempotency(
    texts: &[String],
    stage: &str,
    target_text: &str,
) -> (bool, Option<usize>) {
    let target_norm = normalize_comment_reply_text(target_text);
    let mut current_claim: Option<String> = None;
    let mut current_release = false;
    let mut current_done: Option<(usize, String, bool)> = None;
    let mut current_cancel: Option<String> = None;
    let mut seen_supplements: HashSet<String> = HashSet::new();

    for (idx, raw) in texts.iter().enumerate() {
        let Some(kind) = classify_devpulse_comment_reply(raw) else {
            continue;
        };
        let norm = normalize_comment_reply_text(raw);
        match kind {
            DevPulseReplyKind::Claim => {
                current_claim = Some(norm);
                current_release = false;
                current_done = None;
                current_cancel = None;
            }
            DevPulseReplyKind::Release => {
                current_release = true;
                current_claim = None;
                current_done = None;
                current_cancel = None;
            }
            DevPulseReplyKind::Done { has_note } => {
                match &current_done {
                    Some((_, _, true)) if !has_note => {}
                    _ => current_done = Some((idx, norm, has_note)),
                }
                current_claim = None;
                current_release = false;
                current_cancel = None;
            }
            DevPulseReplyKind::Cancel => {
                current_cancel = Some(norm);
                current_claim = None;
                current_release = false;
                current_done = None;
            }
            DevPulseReplyKind::Supplement => {
                seen_supplements.insert(norm);
            }
        }
    }

    match stage {
        "claim" => (current_claim.as_deref() == Some(target_norm.as_str()), None),
        "release" => (current_release, None),
        "done" => {
            let target_has_note = matches!(
                classify_devpulse_comment_reply(&target_norm),
                Some(DevPulseReplyKind::Done { has_note: true })
            );
            match current_done {
                Some((_, ref existing_norm, existing_has_note)) => {
                    if *existing_norm == target_norm || (existing_has_note && !target_has_note) {
                        (true, None)
                    } else if !existing_has_note && target_has_note {
                        (false, Some(current_done.unwrap().0))
                    } else {
                        (false, None)
                    }
                }
                None => (false, None),
            }
        }
        "cancel" => (current_cancel.as_deref() == Some(target_norm.as_str()), None),
        "supplement" => (seen_supplements.contains(&target_norm), None),
        _ => (false, None),
    }
}

fn select_comment_title_source<'a>(replies_text: &'a [String], quote_clean: &'a str) -> &'a str {
    replies_text
        .iter()
        .find(|line| !is_devpulse_comment_reply(line))
        .map(String::as_str)
        .or_else(|| (!quote_clean.is_empty()).then_some(quote_clean))
        .or_else(|| replies_text.first().map(String::as_str))
        .unwrap_or("")
}

/// 将飞书云文档/多维表评论解析为 Hub 源头事项（含 `@open_id` 精准指派，已解决自动收敛）。
pub fn parse_hub_comments(
    doc_url: &str,
    doc_type: FeishuDocType,
    doc_token: &str,
    items: &[Value],
    user_names: &HashMap<String, String>,
) -> Vec<HubFeishuSourceItem> {
    let mut out = Vec::new();
    for c in items {
        let comment_id = c.get("comment_id").and_then(Value::as_str).unwrap_or("").trim();
        if comment_id.is_empty() {
            continue;
        }
        let solved = c.get("is_solved").and_then(Value::as_bool).unwrap_or(false);
        let quote = c.get("quote").and_then(Value::as_str).unwrap_or("").trim();
        let author_open_id = c.get("user_id").and_then(Value::as_str);

        let mut mentioned_open_ids = Vec::new();
        let mut replies_text = Vec::new();
        if let Some(replies) = c.pointer("/reply_list/replies").and_then(Value::as_array) {
            let order = order_comment_reply_indices(replies);
            for idx in order {
                let r = &replies[idx];
                let mut segs = Vec::new();
                if let Some(elems) = r.pointer("/content/elements").and_then(Value::as_array) {
                    for el in elems {
                        match el.get("type").and_then(Value::as_str).unwrap_or("") {
                            "text_run" => {
                                if let Some(t) = el.pointer("/text_run/text").and_then(Value::as_str) {
                                    segs.push(replace_open_ids_in_text(t, user_names));
                                }
                            }
                            "person" | "mention" | "mention_user" => {
                                let uid = el
                                    .pointer("/person/user_id")
                                    .or_else(|| el.pointer("/person/open_id"))
                                    .or_else(|| el.pointer("/person/id"))
                                    .or_else(|| el.pointer("/mention_user/user_id"))
                                    .or_else(|| el.pointer("/mention/user_id"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                if uid.starts_with("ou_") && !mentioned_open_ids.iter().any(|x| x == uid) {
                                    mentioned_open_ids.push(uid.to_string());
                                }
                                if !uid.is_empty() {
                                    segs.push(format!("@{}", display_person_name(uid, user_names)));
                                }
                            }
                            "docs_link" => {
                                if let Some(u) = el.pointer("/docs_link/url").and_then(Value::as_str) {
                                    segs.push(u.to_string());
                                }
                            }
                            _ => {}
                        }
                    }
                }
                let line = segs.join("").trim().to_string();
                if !line.is_empty() {
                    replies_text.push(line);
                }
            }
        }
        // 只同步带 `@` 提及的评论（避免普通讨论污染待认领池）
        if mentioned_open_ids.is_empty() {
            continue;
        }
        let replies_text = dedup_devpulse_comment_replies(&replies_text);
        let joined = replies_text.join("\n");
        let quote_clean = replace_open_ids_in_text(quote, user_names);
        let body = if quote_clean.is_empty() {
            joined.clone()
        } else if joined.is_empty() {
            format!("> {quote_clean}")
        } else {
            format!("> {quote_clean}\n\n{joined}")
        };
        let title_src = select_comment_title_source(&replies_text, &quote_clean);
        let title: String = title_src.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(72).collect();
        let source_url = build_item_source_url(doc_url, doc_type, None, FeishuItemSource::Mention, comment_id);
        let assignee_name = mentioned_open_ids
            .first()
            .map(|oid| display_person_name(oid, user_names));
        let reporter_name = author_open_id.map(|oid| display_person_name(oid, user_names));

        let resolved_file_type = crate::api::normalize_drive_comment_file_type(
            match doc_type {
                FeishuDocType::Sheet => "sheet",
                FeishuDocType::Bitable => "bitable",
                _ => "docx",
            },
            doc_token,
            Some(doc_url),
        )
        .map(str::to_string);

        out.push(HubFeishuSourceItem {
            source_kind: "feishu_mention".into(),
            source_ref: format!("{doc_token}:comment:{comment_id}"),
            source_url,
            title: if title.is_empty() { "飞书文档评论 @提及".into() } else { title },
            body,
            table_id: None,
            table_name: Some(COMMENTS_GROUP.into()),
            record_id: None,
            assignee_open_ids: mentioned_open_ids,
            assignee_name,
            raw_assignee_name: None,
            reporter_name,
            reporter_open_id: author_open_id.filter(|s| s.starts_with("ou_")).map(str::to_string),
            priority: None,
            feishu_status: Some(if solved { "已解决" } else { "待处理" }.into()),
            is_closed: solved,
            file_type: resolved_file_type,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_bitable_parser_detects_assignee_pool_and_closed_status() {
        let mut names = HashMap::new();
        names.insert("ou_alice".into(), "爱丽丝".into());
        let fields = vec!["标题".into(), "描述".into(), "负责人".into(), "状态".into(), "优先级".into()];
        let records = vec![
            json!({
                "record_id": "rec_1",
                "fields": {
                    "标题": "支付回调超时",
                    "描述": "重试 3 次后失败",
                    "负责人": [{"id": "ou_alice", "name": "爱丽丝"}],
                    "状态": "待修复",
                    "优先级": "P0"
                }
            }),
            json!({
                "record_id": "rec_2",
                "fields": {
                    "标题": "登录页验证码偶发空白",
                    "描述": "无负责人应入待认领池",
                    "状态": "待处理",
                    "优先级": "P1"
                }
            }),
            json!({
                "record_id": "rec_3",
                "fields": {
                    "标题": "旧缺陷已上线",
                    "状态": "已解决"
                }
            }),
        ];
        let items = parse_hub_bitable_records(
            "https://acme.feishu.cn/base/App1",
            "App1",
            "tbl_1",
            Some("缺陷单"),
            &fields,
            &records,
            &names,
        );
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].source_ref, "App1:tbl_1:rec_1");
        assert_eq!(items[0].assignee_open_ids, vec!["ou_alice"]);
        assert!(!items[0].is_closed);
        assert!(items[1].assignee_open_ids.is_empty());
        assert!(!items[1].is_closed);
        assert!(items[2].is_closed);
    }

    #[test]
    fn requirement_bitable_fields_detect_standard_columns_and_fallback() {
        let fields = vec![
            json!({"field_name": "编号", "type": 1}),
            json!({"field_name": "标题", "type": 1}),
            json!({"field_name": "描述", "type": 1}),
            json!({"field_name": "验收标准", "type": 1}),
            json!({"field_name": "原文溯源", "type": 1}),
            json!({"field_name": "建议端与模块", "type": 1}),
            json!({"field_name": "状态", "type": 3}),
            json!({"field_name": "优先级", "type": 3}),
            json!({"field_name": "负责人", "type": 11}),
        ];
        let hint = BitableSchemaHint::from_fields(&fields);
        assert_eq!(hint.code_field.as_deref(), Some("编号"));
        assert_eq!(hint.acceptance_field.as_deref(), Some("验收标准"));
        assert_eq!(hint.source_field.as_deref(), Some("原文溯源"));
        assert_eq!(hint.module_field.as_deref(), Some("建议端与模块"));

        let item = devpulse_core::requirements::RequirementDraftItem {
            code: "REQ-01".into(),
            title: "支持本地文档导入".into(),
            description: "导入 md/docx".into(),
            acceptance_criteria: vec!["可解析标题".into(), "保留原文摘录".into()],
            source_quote: "原文：支持导入本地文件".into(),
            source_anchor: Some("§1.1".into()),
            suggested_end: "桌面端".into(),
            suggested_module: "requirements".into(),
            priority: "P0".into(),
            dispatch_mode: devpulse_core::requirements::RequirementDispatchMode::Directed,
            assignee_user_id: Some("u1".into()),
            assignee_name: Some("张三".into()),
            assignee_open_id: Some("ou_zhang".into()),
        };
        let payload = build_requirement_bitable_fields(
            &hint,
            &item,
            "需求批次A",
            "prd.md",
            Some("https://acme.feishu.cn/docx/Doc1"),
            "待处理",
            Some("ou_pm"),
            Some("产品经理"),
            Some("ou_zhang"),
            Some("张三"),
        );
        assert_eq!(payload["编号"], "REQ-01");
        assert_eq!(payload["标题"], "支持本地文档导入");
        assert_eq!(payload["建议端与模块"], "桌面端 / requirements");
        assert_eq!(payload["状态"], "待处理");
        assert_eq!(payload["优先级"], "P0");
        assert_eq!(payload["负责人"], json!([{"id": "ou_zhang"}]));
        assert!(payload["验收标准"].as_str().unwrap().contains("1. 可解析标题"));
        assert!(payload["原文溯源"].as_str().unwrap().contains("§1.1"));

        // 精简多维表（无编号/验收/溯源专列）时，编号自动拼入标题，其余信息完整写入描述列
        let minimal_hint = BitableSchemaHint::from_fields(&[
            json!({"field_name": "标题", "type": 1}),
            json!({"field_name": "描述", "type": 1}),
            json!({"field_name": "状态", "type": 3}),
        ]);
        let min_payload = build_requirement_bitable_fields(
            &minimal_hint,
            &item,
            "需求批次A",
            "prd.md",
            None,
            "待处理",
            None,
            None,
            None,
            None,
        );
        assert_eq!(min_payload["标题"], "[REQ-01] 支持本地文档导入");
        assert!(min_payload["描述"].as_str().unwrap().contains("### 验收标准"));
        assert!(min_payload["描述"].as_str().unwrap().contains("### 原文溯源"));
    }

    #[test]
    fn f3_bitable_status_synonym_resolution_and_marker_preserving_supplement() {
        let hint = BitableSchemaHint::from_fields(&[
            json!({"field_name": "标题", "type": 1}),
            json!({"field_name": "描述", "type": 1}),
            json!({
                "field_name": "状态",
                "type": 3,
                "property": {
                    "options": [
                        {"name": "待认领"},
                        {"name": "进行中"},
                        {"name": "已修复"},
                        {"name": "作废"}
                    ]
                }
            }),
        ]);
        assert_eq!(hint.status_field_type, 3);
        assert_eq!(hint.resolve_status_value("create"), "待认领");
        assert_eq!(hint.resolve_status_value("release"), "待认领");
        assert_eq!(hint.resolve_status_value("claim"), "进行中");
        assert_eq!(hint.resolve_status_value("done"), "已修复");
        assert_eq!(hint.resolve_status_value("cancel"), "作废");

        // 文本列（type=1）走标准默认文案
        let text_hint = BitableSchemaHint::from_fields(&[
            json!({"field_name": "标题", "type": 1}),
            json!({"field_name": "状态", "type": 1}),
        ]);
        assert_eq!(text_hint.resolve_status_value("create"), "待处理");
        assert_eq!(text_hint.resolve_status_value("claim"), "处理中");
        assert_eq!(text_hint.resolve_status_value("done"), "待验收");
        assert_eq!(text_hint.resolve_status_value("cancel"), "已取消");

        // 描述列追加补充说明：必须插在 [DevPulse:<tok>] 之前，并严守字节上限与 UTF-8 边界
        let existing = "初始报错截图\n\n[DevPulse:op_keep_123]";
        let appended = insert_supplement_preserving_marker(existing, "[补充 2026-12-25 产品小美] iOS 17 必现", 8192);
        assert!(appended.contains("初始报错截图"));
        assert!(appended.contains("[补充 2026-12-25 产品小美] iOS 17 必现"));
        assert!(appended.ends_with("[DevPulse:op_keep_123]"));

        // 超长文本按 max_bytes 截断正文，但末尾幂等标记绝不被截断
        let long_body = "中".repeat(400) + "\n\n[DevPulse:op_keep_123]";
        let capped = insert_supplement_preserving_marker(&long_body, "[补充] 追加内容", 300);
        assert!(capped.len() <= 300);
        assert!(capped.ends_with("[DevPulse:op_keep_123]"));
    }

    #[test]
    fn parses_comment_mentions_across_person_open_id_and_mention_user_shapes() {
        let mut names = HashMap::new();
        names.insert("ou_me".into(), "成员甲".into());
        let items = vec![json!({
            "comment_id": "cmt_101",
            "user_id": "ou_pm",
            "is_solved": false,
            "quote": "登录页验证码",
            "reply_list": {
                "replies": [{
                    "user_id": "ou_pm",
                    "content": {
                        "elements": [
                            {"type": "mention_user", "mention_user": {"user_id": "ou_me"}},
                            {"type": "text_run", "text_run": {"text": " 请排查验证码为空"}}
                        ]
                    }
                }]
            }
        })];
        let hub_items = parse_hub_comments(
            "https://acme.feishu.cn/docx/Doc1",
            FeishuDocType::Docx,
            "Doc1",
            &items,
            &names,
        );
        assert_eq!(hub_items.len(), 1);
        assert_eq!(hub_items[0].source_ref, "Doc1:comment:cmt_101");
        assert_eq!(hub_items[0].assignee_open_ids, vec!["ou_me"]);
        assert!(hub_items[0].body.contains("@成员甲"));
        assert_eq!(hub_items[0].file_type.as_deref(), Some("docx"));
    }

    #[test]
    fn bug_subtable_tester_column_does_not_hijack_empty_assignee_from_pool() {
        let mut names = HashMap::new();
        names.insert("ou_qa".into(), "测试小王".into());
        names.insert("ou_dev".into(), "研发小李".into());
        let fields = vec![
            "标题".into(),
            "描述".into(),
            "状态".into(),
            "提出人".into(),
            "测试人".into(),
            "测试负责人".into(),
            "负责人".into(),
        ];
        let records = vec![
            json!({
                "record_id": "rec_bug_pool",
                "fields": {
                    "标题": "订单详情页金额显示 NaN",
                    "描述": "未指派开发，应进待认领池",
                    "状态": "待修复",
                    "提出人": [{"id": "ou_qa", "name": "测试小王"}],
                    "测试人": [{"id": "ou_qa", "name": "测试小王"}],
                    "测试负责人": [{"id": "ou_qa", "name": "测试小王"}]
                }
            }),
            json!({
                "record_id": "rec_bug_assigned",
                "fields": {
                    "标题": "退款按钮点击无响应",
                    "状态": "待修复",
                    "测试人": [{"id": "ou_qa", "name": "测试小王"}],
                    "负责人": [{"id": "ou_dev", "name": "研发小李"}]
                }
            }),
        ];
        let items = parse_hub_bitable_records(
            "https://acme.feishu.cn/base/AppBug?table=tbl_bug",
            "AppBug",
            "tbl_bug",
            Some("Bug列表"),
            &fields,
            &records,
            &names,
        );
        assert_eq!(items.len(), 2);
        // 第一条：主负责人为空，虽然填了测试人/测试负责人，绝不能误判为指派给测试，必须进入待认领池
        assert!(items[0].assignee_open_ids.is_empty(), "{:?}", items[0].assignee_open_ids);
        assert!(items[0].assignee_name.is_none(), "{:?}", items[0].assignee_name);
        assert!(!items[0].is_closed);
        // 第二条：显式填写了负责人，准确指派给研发小李
        assert_eq!(items[1].assignee_open_ids, vec!["ou_dev"]);
        assert_eq!(items[1].assignee_name.as_deref(), Some("研发小李"));
    }

    #[test]
    fn hub_bitable_comment_parser_extracts_mentions_and_sets_bitable_file_type() {
        let comments = vec![json!({
            "comment_id": "cmt_h21",
            "user_id": "ou_pm",
            "is_solved": false,
            "quote": "需求行：登录态续期",
            "reply_list": {
                "replies": [{
                    "user_id": "ou_pm",
                    "content": {
                        "elements": [
                            {"type": "person", "person": {"open_id": "ou_alice"}},
                            {"type": "text_run", "text_run": {"text": " 请优先排查多维表里这条评论"}}
                        ]
                    }
                }]
            }
        })];
        let mut collected = HashSet::new();
        collect_comment_open_ids(&comments, &mut collected);
        assert!(collected.contains("ou_pm"));
        assert!(collected.contains("ou_alice"));

        let mut names = HashMap::new();
        names.insert("ou_pm".into(), "产品小张".into());
        names.insert("ou_alice".into(), "爱丽丝".into());

        let items = parse_hub_comments(
            "https://acme.feishu.cn/base/AppH21?table=tbl_req",
            FeishuDocType::Bitable,
            "AppH21",
            &comments,
            &names,
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].source_kind, "feishu_mention");
        assert_eq!(items[0].source_ref, "AppH21:comment:cmt_h21");
        assert_eq!(items[0].file_type.as_deref(), Some("bitable"));
        assert_eq!(items[0].assignee_open_ids, vec!["ou_alice"]);
        assert_eq!(items[0].assignee_name.as_deref(), Some("爱丽丝"));
        assert!(items[0].body.contains("@爱丽丝"));
    }

    #[test]
    fn placeholder_feishu_personal_user_falls_back_to_bound_member_name() {
        let mut names = HashMap::new();
        names.insert("ou_personal_576f".into(), "成员甲".into());
        let mut unresolved = HashSet::new();
        let records = vec![json!({
            "record_id": "rec_p1",
            "fields": {
                "标题": "个人号回读测试",
                "状态": "进行中",
                "负责人": [{"id": "ou_personal_576f", "name": "飞书个人用户"}]
            }
        })];
        harvest_bitable_users(&records, &mut names, &mut unresolved);
        assert_eq!(names.get("ou_personal_576f").map(String::as_str), Some("成员甲"));
        let cell = extract_bitable_cell(&records[0]["fields"]["负责人"], &names);
        assert_eq!(cell.text, "成员甲");
        assert_eq!(cell.person_open_ids, vec!["ou_personal_576f"]);
    }

    #[test]
    fn hub_bitable_parser_prefers_bound_member_display_name_over_feishu_raw_name() {
        let mut names = HashMap::new();
        names.insert("ou_xigua".into(), "成员乙".into());
        let mut unresolved = HashSet::new();
        let fields = vec!["标题".into(), "描述".into(), "状态".into(), "负责人".into()];
        let records = vec![json!({
            "record_id": "rec_c8_alias",
            "fields": {
                "标题": "C8 认领人同步后负责人映射回归",
                "描述": [
                    {"type": "mention", "mentionType": "user", "token": "ou_xigua", "name": "成员甲"},
                    {"type": "text", "text": " 已认领处理"}
                ],
                "状态": "进行中",
                "负责人": [{"id": "ou_xigua", "name": "成员甲"}]
            }
        })];
        harvest_bitable_users(&records, &mut names, &mut unresolved);
        assert_eq!(names.get("ou_xigua").map(String::as_str), Some("成员乙"));
        let items = parse_hub_bitable_records(
            "https://acme.feishu.cn/base/AppC8?table=tbl_c8",
            "AppC8",
            "tbl_c8",
            Some("Bug列表"),
            &fields,
            &records,
            &names,
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].assignee_open_ids, vec!["ou_xigua"]);
        assert_eq!(items[0].assignee_name.as_deref(), Some("成员乙"));
        assert!(items[0].body.contains("- 负责人：成员乙"), "{}", items[0].body);
        assert!(items[0].body.contains("@成员乙"), "{}", items[0].body);
        assert!(!items[0].body.contains("成员甲"), "飞书原始昵称不得覆盖已绑定成员 display_name: {}", items[0].body);
    }

    #[test]
    fn bitable_schema_hint_and_text_assignee_prevent_tester_and_mention_hijack() {
        // 1. BitableSchemaHint 与解析器同样排除「测试负责人」，写回与回读锁定同一主负责人列
        let hint = BitableSchemaHint::from_fields(&[
            json!({"field_name": "标题", "type": 1}),
            json!({"field_name": "测试负责人", "type": 11}),
            json!({"field_name": "开发负责人", "type": 11}),
        ]);
        assert_eq!(
            hint.assignee_field,
            Some(("开发负责人".into(), 11)),
            "写回探测绝不能误命中「测试负责人」"
        );

        // 2. 文本型「负责人」列已写「成员乙」时，正文富文本 @成员甲 不得劫持为指派人
        let mut names = HashMap::new();
        names.insert("ou_pengpeng".into(), "成员甲".into());
        let fields = vec!["标题".into(), "描述".into(), "状态".into(), "负责人".into()];
        let records = vec![json!({
            "record_id": "rec_text_ass",
            "fields": {
                "标题": "文本负责人列不被正文@劫持",
                "描述": [
                    {"type": "mention", "mentionType": "user", "token": "ou_pengpeng", "name": "成员甲"},
                    {"type": "text", "text": " 帮忙复核一下"}
                ],
                "状态": "进行中",
                "负责人": "成员乙"
            }
        })];
        let items = parse_hub_bitable_records(
            "https://acme.feishu.cn/base/AppTxt?table=tbl_txt",
            "AppTxt",
            "tbl_txt",
            Some("Bug列表"),
            &fields,
            &records,
            &names,
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].assignee_name.as_deref(), Some("成员乙"));
        assert!(
            items[0].assignee_open_ids.is_empty(),
            "显式文本负责人存在时不得落回正文 @成员甲: {:?}",
            items[0].assignee_open_ids
        );

        // 3. 显式配置负责人列名时，回读严格采信配置列
        let custom_fields = vec!["标题".into(), "负责人".into(), "研发负责人".into()];
        let custom_records = vec![json!({
            "record_id": "rec_custom_col",
            "fields": {
                "标题": "自定义负责人列对齐",
                "负责人": [{"id": "ou_pengpeng", "name": "成员甲"}],
                "研发负责人": [{"id": "ou_xigua", "name": "成员乙"}]
            }
        })];
        names.insert("ou_xigua".into(), "成员乙".into());
        let custom_items = parse_hub_bitable_records_with_assignee_col(
            "https://acme.feishu.cn/base/AppCfg?table=tbl_cfg",
            "AppCfg",
            "tbl_cfg",
            Some("Bug列表"),
            &custom_fields,
            &custom_records,
            &names,
            Some("研发负责人"),
        );
        assert_eq!(custom_items[0].assignee_open_ids, vec!["ou_xigua"]);
        assert_eq!(custom_items[0].assignee_name.as_deref(), Some("成员乙"));

        // 4. 存在非人员列（如「研发模块」单选列）与人员列（如「Owner」type=11）并存时，优先命中 type=11 人员列
        let mixed_hint = BitableSchemaHint::from_fields(&[
            json!({"field_name": "标题", "type": 1}),
            json!({"field_name": "研发模块", "type": 3}),
            json!({"field_name": "Owner", "type": 11}),
        ]);
        assert_eq!(
            mixed_hint.assignee_field,
            Some(("Owner".into(), 11)),
            "存在匹配关键词的人员列(type=11)时不得被非人员单选列抢占"
        );
    }

    #[test]
    fn dedup_devpulse_comment_replies_handles_94_claim_93_done_reclaim_and_title_protection() {
        // 1. 94-CMT 场景：两条相同认领回复 + 一条完成回复 -> 清理第 2 条重复认领
        let replies_94 = vec![
            "@成员甲 WIN-AB27-94-CMT 原生评论".to_string(),
            "[DevPulse] 成员乙 已认领处理".to_string(),
            "[DevPulse] 成员乙 已认领处理".to_string(),
            "[DevPulse] 已完成（待验收）：WIN-AB27-94-OK".to_string(),
        ];
        assert_eq!(find_duplicate_devpulse_reply_indices(&replies_94), vec![2]);
        assert_eq!(
            dedup_devpulse_comment_replies(&replies_94),
            vec![
                "@成员甲 WIN-AB27-94-CMT 原生评论",
                "[DevPulse] 成员乙 已认领处理",
                "[DevPulse] 已完成（待验收）：WIN-AB27-94-OK",
            ]
        );

        // 2. 93-CMT 场景：两条相同完成说明 -> 清理第 2 条重复完成说明
        let replies_93 = vec![
            "@成员乙 WIN-AB27-93-CMT 原生评论转任务复测".to_string(),
            "[DevPulse] 成员乙 已认领处理".to_string(),
            "[DevPulse] 已完成（待验收）：WIN-AB27-97-OK".to_string(),
            "[DevPulse] 已完成（待验收）：WIN-AB27-97-OK".to_string(),
        ];
        assert_eq!(find_duplicate_devpulse_reply_indices(&replies_93), vec![3]);

        // 3. 合法生命周期：认领 -> 释放 -> 再次认领，两条认领必须全部保留；连续释放去重
        let valid_reclaim = vec![
            "@成员乙 需求说明".to_string(),
            "[DevPulse] 成员乙 已认领处理".to_string(),
            "[DevPulse] 已释放回待认领池".to_string(),
            "[DevPulse] 已释放回待认领池".to_string(),
            "[DevPulse] 成员乙 已认领处理".to_string(),
        ];
        assert_eq!(find_duplicate_devpulse_reply_indices(&valid_reclaim), vec![3]);

        // 4. 同轮次无说明完成 + 带说明完成 -> 保留带说明版本，清理无说明版本
        let done_upgrade = vec![
            "@成员乙 需求说明".to_string(),
            "[DevPulse] 已完成（待验收）".to_string(),
            "[DevPulse] 已完成（待验收）：最终结论".to_string(),
        ];
        assert_eq!(find_duplicate_devpulse_reply_indices(&done_upgrade), vec![1]);

        // 5. 人类重复回复绝不误删
        let human_dups = vec![
            "@成员乙 帮看下".to_string(),
            "收到".to_string(),
            "收到".to_string(),
        ];
        assert!(find_duplicate_devpulse_reply_indices(&human_dups).is_empty());

        // 6. 写入前幂等检查
        assert_eq!(
            inspect_comment_writeback_idempotency(
                &vec!["@成员乙 标题".into(), "[DevPulse] 成员乙 已认领处理".into()],
                "claim",
                "[DevPulse] 成员乙 已认领处理",
            ),
            (true, None)
        );
        assert_eq!(
            inspect_comment_writeback_idempotency(
                &vec![
                    "@成员乙 标题".into(),
                    "[DevPulse] 成员乙 已认领处理".into(),
                    "[DevPulse] 已释放回待认领池".into(),
                ],
                "claim",
                "[DevPulse] 成员乙 已认领处理",
            ),
            (false, None)
        );
        assert_eq!(
            inspect_comment_writeback_idempotency(
                &vec![
                    "@成员乙 标题".into(),
                    "[DevPulse] 已完成（待验收）：WIN-AB27-97-OK".into(),
                ],
                "done",
                "[DevPulse] 已完成（待验收）",
            ),
            (true, None)
        );
        assert_eq!(
            inspect_comment_writeback_idempotency(
                &vec!["@成员乙 标题".into(), "[DevPulse] 已完成（待验收）".into()],
                "done",
                "[DevPulse] 已完成（待验收）：补齐说明",
            ),
            (false, Some(1))
        );

        // 7. parse_hub_comments：即使 [DevPulse] 回复排在首条或乱序，标题也不得被系统回复污染，正文严格去重
        let mut names = HashMap::new();
        names.insert("ou_xigua".into(), "成员乙".into());
        let comments = vec![json!({
            "comment_id": "cmt_93_out_of_order",
            "user_id": "ou_xigua",
            "is_solved": true,
            "reply_list": {
                "replies": [
                    {
                        "reply_id": "r_claim",
                        "create_time": 1700000020,
                        "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 成员乙 已认领处理"}}]}
                    },
                    {
                        "reply_id": "r_done_1",
                        "create_time": 1700000030,
                        "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 已完成（待验收）：WIN-AB27-97-OK"}}]}
                    },
                    {
                        "reply_id": "r_done_2",
                        "create_time": 1700000031,
                        "content": {"elements": [{"type": "text_run", "text_run": {"text": "[DevPulse] 已完成（待验收）：WIN-AB27-97-OK"}}]}
                    },
                    {
                        "reply_id": "r_human",
                        "create_time": 1700000010,
                        "content": {"elements": [
                            {"type": "person", "person": {"user_id": "ou_xigua"}},
                            {"type": "text_run", "text_run": {"text": " WIN-AB27-93-CMT 原生评论转任务复测"}}
                        ]}
                    }
                ]
            }
        })];
        let parsed = parse_hub_comments(
            "https://acme.feishu.cn/base/App93",
            FeishuDocType::Bitable,
            "App93",
            &comments,
            &names,
        );
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].title, "@成员乙 WIN-AB27-93-CMT 原生评论转任务复测");
        assert_eq!(parsed[0].body.matches("[DevPulse] 已完成（待验收）：WIN-AB27-97-OK").count(), 1);
        assert_eq!(parsed[0].body.matches("[DevPulse] 成员乙 已认领处理").count(), 1);
    }

    #[test]
    fn raw_assignee_name_and_primary_dev_assignee_col_are_preserved() {
        // 1. 即使 user_names 将 ou_demo_b 映射为 Hub 名「成员乙」，raw_assignee_name 必须如实保留飞书原生渲染名「成员甲」
        let fields_def = vec![
            json!({"field_id": "f1", "field_name": "标题", "type": 1}),
            json!({"field_id": "f2", "field_name": "产品负责人", "type": 11}),
            json!({"field_id": "f3", "field_name": "开发负责人", "type": 11}),
            json!({"field_id": "f4", "field_name": "状态", "type": 3}),
        ];
        let hint = BitableSchemaHint::from_fields(&fields_def);
        assert_eq!(
            hint.resolve_assignee_field(None),
            Some(("开发负责人".into(), 11)),
            "同时存在产品负责人与开发负责人人员列时，必须优先命中开发负责人列"
        );

        let only_pm_fields = vec![
            json!({"field_id": "f1", "field_name": "标题", "type": 1}),
            json!({"field_id": "f2", "field_name": "产品负责人", "type": 11}),
        ];
        assert_eq!(
            BitableSchemaHint::from_fields(&only_pm_fields).resolve_assignee_field(None),
            Some(("产品负责人".into(), 11)),
            "表内仅有产品负责人列时应兼容回退命中"
        );

        let records = vec![json!({
            "record_id": "rec_xigua_peng",
            "fields": {
                "标题": "负责人实显核对",
                "产品负责人": [{"id": "ou_pm_001", "name": "产品小美"}],
                "开发负责人": [{"id": "ou_demo_b", "name": "成员甲"}],
                "状态": "开发中"
            }
        })];
        let raw_harvested = harvest_bitable_raw_feishu_names(&records);
        assert_eq!(raw_harvested.get("ou_demo_b").map(String::as_str), Some("成员甲"));
        assert_eq!(raw_harvested.get("ou_pm_001").map(String::as_str), Some("产品小美"));

        let mut hub_names = HashMap::new();
        hub_names.insert("ou_demo_b".into(), "成员乙".into());
        let field_names = vec!["标题".into(), "产品负责人".into(), "开发负责人".into(), "状态".into()];
        let items = parse_hub_bitable_records_with_assignee_col(
            "https://my.feishu.cn/base/App1",
            "App1",
            "tbl1",
            Some("需求管理"),
            &field_names,
            &records,
            &hub_names,
            Some("开发负责人"),
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].assignee_open_ids, vec!["ou_demo_b"]);
        assert_eq!(items[0].assignee_name.as_deref(), Some("成员乙"));
        assert_eq!(
            items[0].raw_assignee_name.as_deref(),
            Some("成员甲"),
            "raw_assignee_name 必须保留飞书多维表原生渲染的真实人名「成员甲」"
        );
    }
}
