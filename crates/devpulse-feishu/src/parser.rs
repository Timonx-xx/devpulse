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

/// 格式化 `open_id` 为可读人名；已知人名直接返回，未知则缩略显示避免长串原始 ID 干扰阅读。
pub fn display_person_name(open_id: &str, names: &HashMap<String, String>) -> String {
    if let Some(n) = names.get(open_id).map(|s| s.trim()).filter(|s| !s.is_empty()) {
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
                        if let Some(uid) = el.pointer("/person/user_id").and_then(Value::as_str).filter(|s| s.starts_with("ou_")) {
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
                        .filter(|s| !s.is_empty() && !s.starts_with("ou_"));
                    if let Some(n) = name {
                        names.entry(id.to_string()).or_insert_with(|| n.to_string());
                    } else if !names.contains_key(id) {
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
            for r in replies {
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
        let title_src = replies_text.first().map(String::as_str).unwrap_or(quote_clean.as_str());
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
    fn walk(
        v: &Value,
        user_names: &HashMap<String, String>,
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
                    let s = walk(el, user_names, person_ids, mention_ids);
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
                    let label = obj
                        .get("name")
                        .or_else(|| obj.get("text"))
                        .and_then(Value::as_str)
                        .map(|s| s.trim().trim_start_matches('@').trim().to_string())
                        .filter(|s| !s.is_empty() && !s.starts_with("ou_"))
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
                    let label = obj
                        .get("name")
                        .or_else(|| obj.get("en_name"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !s.starts_with("ou_"))
                        .map(str::to_string)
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
                    return walk(val, user_names, person_ids, mention_ids);
                }
                if let Some(users) = obj.get("users") {
                    return walk(users, user_names, person_ids, mention_ids);
                }
                String::new()
            }
        }
    }

    let mut person_open_ids = Vec::new();
    let mut mention_open_ids = Vec::new();
    let text = walk(v, user_names, &mut person_open_ids, &mut mention_open_ids);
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
    let low = col.to_lowercase();
    [
        "跟进", "负责", "经办", "处理人", "指派", "解决人", "开发", "研发", "测试人", "owner", "assignee", "follower",
    ]
    .iter()
    .any(|k| low.contains(k))
}

pub fn is_creator_col_name(col: &str) -> bool {
    let low = col.to_lowercase();
    ["创建人", "修改人", "提出人", "报告人", "反馈人", "提交人", "creator", "reporter", "author"]
        .iter()
        .any(|k| low.contains(k))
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
    let assignee_col = match_col(
        &col_refs,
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
        if assignee_v.is_empty() {
            for (k, ce) in &flat {
                if is_assignee_col_name(k) && !ce.text.trim().is_empty() {
                    assignee_v = ce.text.trim().to_string();
                    break;
                }
            }
        }
        let mut reporter_v = get_text(reporter_col);
        if reporter_v.is_empty()
            && let Some(cb) = rec.get("created_by")
        {
            let ce = extract_bitable_cell(cb, user_names);
            if !ce.text.is_empty() {
                reporter_v = ce.text;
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
        let assignee_field = match_col(
            &refs,
            &["负责人", "跟进人", "处理人", "经办人", "指派", "开发", "研发", "解决人", "assignee", "owner"],
        )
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

    /// 解析分组/版本目标列：若显式配置了列名则严格按该列名查找（不存在返回 `Err`，不静默写错列），否则使用自动探测结果。
    pub fn resolve_version_field(&self, configured_name: Option<&str>) -> Result<Option<&BitableFieldMeta>, String> {
        if let Some(cfg) = configured_name.map(str::trim).filter(|s| !s.is_empty()) {
            return self
                .find_field(cfg)
                .map(Some)
                .ok_or_else(|| format!("未找到配置的分组/版本字段「{cfg}」"));
        }
        Ok(self.version_field.as_deref().and_then(|n| self.find_field(n)))
    }

    /// 解析负责人目标列（支持显式字段映射覆盖自动探测）。
    pub fn resolve_assignee_field(&self, configured_name: Option<&str>) -> Option<(String, i64)> {
        if let Some(cfg) = configured_name.map(str::trim).filter(|s| !s.is_empty()) {
            return self.find_field(cfg).map(|f| (f.field_name.clone(), f.field_type));
        }
        self.assignee_field.clone()
    }

    /// 解析优先级目标列（支持显式字段映射覆盖自动探测）。
    pub fn resolve_priority_field(&self, configured_name: Option<&str>) -> Option<&BitableFieldMeta> {
        if let Some(cfg) = configured_name.map(str::trim).filter(|s| !s.is_empty()) {
            return self.find_field(cfg);
        }
        self.priority_field.as_deref().and_then(|n| self.find_field(n))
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
    /// 飞书源头展示的负责人名称（即使未绑定 DevPulse 也保留，防误领）
    pub assignee_name: Option<String>,
    pub reporter_name: Option<String>,
    pub priority: Option<String>,
    pub feishu_status: Option<String>,
    pub is_closed: bool,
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
    let assignee_col = match_col(
        &col_refs,
        &["负责人", "跟进人", "处理人", "经办人", "指派", "开发", "研发", "解决人", "assignee", "owner"],
    );
    let reporter_col = match_col(&col_refs, &["提出人", "报告人", "反馈人", "创建人", "测试", "提交人", "reporter", "creator"]);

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
        for (k, v) in fields {
            let cell = extract_bitable_cell(v, user_names);
            if Some(k.as_str()) == assignee_col || is_assignee_col_name(k) {
                for oid in &cell.person_open_ids {
                    if !assignee_open_ids.contains(oid) {
                        assignee_open_ids.push(oid.clone());
                    }
                }
            }
            for oid in &cell.mention_open_ids {
                if !mention_open_ids.contains(oid) {
                    mention_open_ids.push(oid.clone());
                }
            }
            flat.insert(k.as_str(), cell);
        }
        // 仅在没有显式负责人 open_id 时，把正文富文本 @提及作为候选指派人
        if assignee_open_ids.is_empty() {
            assignee_open_ids = mention_open_ids;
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
        if assignee_v.is_empty() {
            for (k, ce) in &flat {
                if is_assignee_col_name(k) && !ce.text.trim().is_empty() {
                    assignee_v = ce.text.trim().to_string();
                    break;
                }
            }
        }
        let mut reporter_v = get_text(reporter_col);
        if reporter_v.is_empty()
            && let Some(cb) = rec.get("created_by")
        {
            let ce = extract_bitable_cell(cb, user_names);
            if !ce.text.is_empty() {
                reporter_v = ce.text;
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
            reporter_name: (!reporter_v.is_empty()).then_some(reporter_v),
            priority: (!prio_v.is_empty()).then_some(prio_v),
            feishu_status: (!status_v.is_empty()).then_some(status_v.clone()),
            is_closed: is_closed_feishu_status(&status_v),
        });
    }
    out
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
            for r in replies {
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
        let joined = replies_text.join("\n");
        let quote_clean = replace_open_ids_in_text(quote, user_names);
        let body = if quote_clean.is_empty() {
            joined.clone()
        } else if joined.is_empty() {
            format!("> {quote_clean}")
        } else {
            format!("> {quote_clean}\n\n{joined}")
        };
        let title_src = replies_text.first().map(String::as_str).unwrap_or(quote_clean.as_str());
        let title: String = title_src.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(72).collect();
        let source_url = build_item_source_url(doc_url, doc_type, None, FeishuItemSource::Mention, comment_id);
        let assignee_name = mentioned_open_ids
            .first()
            .map(|oid| display_person_name(oid, user_names));
        let reporter_name = author_open_id.map(|oid| display_person_name(oid, user_names));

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
            reporter_name,
            priority: None,
            feishu_status: Some(if solved { "已解决" } else { "待处理" }.into()),
            is_closed: solved,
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
        names.insert("ou_me".into(), "彭彭".into());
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
        assert!(hub_items[0].body.contains("@彭彭"));
    }
}
