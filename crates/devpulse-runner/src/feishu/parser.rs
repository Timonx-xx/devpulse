//! 飞书接口载荷解析、人名解析、Markdown 转换与项目知识库 (`docs/feishu/`) 同步。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::LazyLock;

use devpulse_core::feishu::*;
use devpulse_core::ids::now_ms;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

static RAW_OPEN_ID_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"ou_[A-Za-z0-9]{6,}").unwrap());

fn hash_hex(parts: &[&str]) -> String {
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
                            "person" => {
                                let uid = el.pointer("/person/user_id").and_then(Value::as_str).unwrap_or("");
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
            table_name: Some("文档评论".into()),
            source_kind,
            external_id: comment_id.to_string(),
            item_type,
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

struct CellExtract {
    text: String,
    person_open_ids: Vec<String>,
    mention_open_ids: Vec<String>,
}

/// 将飞书多维表任意字段值扁平化为可读字符串，区分普通人员字段与富文本 `@提及`。
fn extract_bitable_cell(v: &Value, user_names: &HashMap<String, String>) -> CellExtract {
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
                // 富文本段落数组（包含 type: text / mention / url）需要直接拼接，不能加顿号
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

                // 人员对象（type=11 人员列 / created_by / modified_by）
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

fn match_col<'a>(cols: &[&'a str], keys: &[&str]) -> Option<&'a str> {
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

fn is_assignee_col_name(col: &str) -> bool {
    let low = col.to_lowercase();
    [
        "跟进", "负责", "经办", "处理人", "指派", "解决人", "开发", "研发", "测试人", "owner", "assignee", "follower",
    ]
    .iter()
    .any(|k| low.contains(k))
}

fn is_creator_col_name(col: &str) -> bool {
    let low = col.to_lowercase();
    ["创建人", "修改人", "提出人", "报告人", "反馈人", "提交人", "creator", "reporter", "author"]
        .iter()
        .any(|k| low.contains(k))
}

/// 解析多维表格单个子表的记录为条目与 Markdown。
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
                // 回退取第一个非空文本列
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
            // 兼容列名含「跟进」「负责」但未命中主 assignee_col 的列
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

        // 拼接完整上下文内容（保留全部非空字段，用于卡片展开与一键转任务完整上下文）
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

/// 解析飞书云文档 blocks 为 Markdown 与可转任务条目（待办项、`@我` 段落、Bug/需求清单项）。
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
                table_name: Some("文档正文".into()),
                source_kind,
                external_id: bid.to_string(),
                item_type,
                title,
                content: text,
                author_name: None,
                author_open_id: None,
                mentioned_me,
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

/// 将飞书文档正文安全同步到项目知识库 `docs/feishu/<slug>.md`（带标准 front matter，供全文检索与派活自动附带）。
pub fn sync_to_knowledge_base(
    project_root: &Path,
    binding: &FeishuBinding,
    doc_title: &str,
    markdown_body: &str,
    synced_at_ms: i64,
) -> Result<(String, bool), String> {
    let docs_dir = project_root.join("docs").join("feishu");
    std::fs::create_dir_all(&docs_dir).map_err(|e| format!("创建 docs/feishu 目录失败：{e}"))?;

    let token_short: String = binding
        .doc_token
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect::<String>()
        .to_lowercase();
    let slug: String = doc_title
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .chars()
        .take(36)
        .collect();
    let filename = if slug.is_empty() {
        format!("{}-{}.md", binding.kind.as_str(), token_short)
    } else {
        format!("{}-{}-{}.md", binding.kind.as_str(), slug, token_short)
    };
    let rel = format!("feishu/{filename}");
    let target = docs_dir.join(&filename);
    let canon_dir = docs_dir.canonicalize().map_err(|e| format!("校验知识库目录失败：{e}"))?;
    if target.exists() {
        let canon_file = target.canonicalize().map_err(|e| format!("校验知识库文件失败：{e}"))?;
        if !canon_file.starts_with(&canon_dir) {
            return Err("非法知识库目标路径".into());
        }
    }

    let (category, kind_tag) = match binding.kind {
        FeishuDocKind::Buglist => ("pitfall", "Buglist"),
        FeishuDocKind::Requirement => ("contract", "需求"),
        FeishuDocKind::Doc => ("guide", "飞书文档"),
    };
    let safe_title = doc_title.replace(['\r', '\n'], " ").trim().to_string();
    let body_section = format!(
        "# {safe_title}\n\n> 来源：飞书文档（[打开原文]({})）· 类型：{kind_tag}\n\n{}\n",
        binding.doc_url,
        if markdown_body.trim().is_empty() {
            "（文档暂无正文内容）"
        } else {
            markdown_body.trim()
        }
    );
    let content_hash = hash_hex(&[&body_section]);
    let full = format!(
        "---\ncategory: {category}\ntags: [\"飞书\", \"{kind_tag}\"]\nsource: feishu\nfeishu_doc_url: \"{}\"\nfeishu_doc_token: \"{}\"\nfeishu_content_hash: \"{content_hash}\"\nfeishu_synced_at: {synced_at_ms}\n---\n\n{body_section}",
        binding.doc_url.replace('"', ""),
        binding.doc_token,
    );

    if let Ok(existing) = std::fs::read_to_string(&target)
        && existing.contains(&format!("feishu_content_hash: \"{content_hash}\""))
    {
        return Ok((rel, false));
    }

    std::fs::write(&target, full).map_err(|e| format!("写入知识库失败：{e}"))?;
    Ok((rel, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge;

    fn sample_binding(kind: FeishuDocKind, doc_type: FeishuDocType) -> FeishuBinding {
        FeishuBinding {
            id: "b1".into(),
            project_id: "p1".into(),
            doc_url: "https://acme.feishu.cn/base/AppTok99?table=tbl1".into(),
            doc_type,
            doc_token: "AppTok99".into(),
            table_id: Some("tbl1".into()),
            view_id: None,
            kind,
            title: "项目协同多维表".into(),
            tables: vec![],
            sync_to_kb: true,
            kb_path: None,
            poll_enabled: true,
            last_polled_at: None,
            last_synced_at: None,
            last_revision: None,
            last_error: None,
            created_at: 1,
            updated_at: 1,
        }
    }

    #[test]
    fn resolves_names_in_comments_bitable_rich_mentions_and_docx() {
        let b = sample_binding(FeishuDocKind::Buglist, FeishuDocType::Bitable);
        let mut names = HashMap::new();
        names.insert("ou_me".into(), "Timon".into());
        names.insert("ou_qa".into(), "小美".into());

        // 1. 评论中 @ou_me 解析为 @Timon，评论作者解析为 小美
        let comments = vec![json!({
            "comment_id": "cmt_1",
            "user_id": "ou_qa",
            "quote": "登录按钮点击无响应",
            "update_time": 1730000000,
            "is_solved": false,
            "reply_list": {
                "replies": [{
                    "user_id": "ou_qa",
                    "content": {
                        "elements": [
                            {"type": "person", "person": {"user_id": "ou_me"}},
                            {"type": "text_run", "text_run": {"text": " 请今天排查一下这个问题"}}
                        ]
                    }
                }]
            }
        })];
        let parsed_c = parse_comments(&b, Some("ou_me"), Some("Timon"), &names, &comments);
        assert_eq!(parsed_c.len(), 1);
        assert!(parsed_c[0].mentioned_me);
        assert_eq!(parsed_c[0].author_name.as_deref(), Some("小美"));
        assert!(parsed_c[0].title.contains("@Timon"));
        assert!(!parsed_c[0].content.contains("ou_me"));

        // 2. 多维表子表记录：富文本 @提及 (token=ou_me) + 跟进人 字段均识别且精确打标
        let fields = vec!["标题".into(), "描述".into(), "优先级".into(), "状态".into(), "跟进人".into()];
        let records = vec![
            json!({
                "record_id": "rec_a1",
                "last_modified_time": 1730000005000i64,
                "fields": {
                    "标题": "OAuth 回调端口被占用未提示",
                    "描述": [
                        {"type": "text", "text": "端口 17879 冲突 "},
                        {"type": "mention", "mentionType": "User", "token": "ou_me", "name": "Timon"}
                    ],
                    "优先级": "P1",
                    "状态": "待修复",
                    "跟进人": [{"id": "ou_me", "name": "Timon"}]
                }
            }),
            json!({
                "record_id": "rec_a2",
                "last_modified_time": 1730000006000i64,
                "fields": {
                    "标题": "他人负责的普通条目",
                    "描述": "仅小美跟进",
                    "优先级": "P2",
                    "状态": "进行中",
                    "跟进人": [{"id": "ou_qa", "name": "小美"}]
                }
            }),
        ];
        let (items, md) = parse_bitable_records(
            &b,
            Some("tbl2"),
            Some("buglist 二期"),
            FeishuDocKind::Buglist,
            Some("ou_me"),
            Some("Timon"),
            &names,
            &fields,
            &records,
        );
        assert_eq!(items.len(), 2);
        assert!(items[0].mentioned_me);
        assert_eq!(items[0].table_id.as_deref(), Some("tbl2"));
        assert_eq!(items[0].table_name.as_deref(), Some("buglist 二期"));
        assert_eq!(items[0].source_url, "https://acme.feishu.cn/base/AppTok99?table=tbl2&record=rec_a1");
        assert!(items[0].content.contains("@Timon"));
        assert!(!items[0].content.contains("ou_me"));
        assert!(!items[1].mentioned_me);

        // 3. 同步到项目知识库并验证可被 knowledge::search 检索
        let repo = std::env::temp_dir().join(format!("dp-feishu-kb-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&repo).unwrap();
        let (rel, written1) = sync_to_knowledge_base(&repo, &b, "项目协同多维表", &md, 1000).unwrap();
        assert!(written1);
        let (_, written2) = sync_to_knowledge_base(&repo, &b, "项目协同多维表", &md, 2000).unwrap();
        assert!(!written2);
        let hits = knowledge::search(&repo, "17879 冲突");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, format!("docs/{rel}"));

        // 4. 云文档 blocks 中 @ou_me 解析为人名
        let doc_b = sample_binding(FeishuDocKind::Requirement, FeishuDocType::Docx);
        let blocks = vec![
            json!({"block_id": "blk1", "block_type": 3, "heading1": {"elements": [{"text_run": {"content": "支付需求 V2"}}]}}),
            json!({"block_id": "blk2", "block_type": 17, "todo": {"style": {"done": false}, "elements": [{"mention_user": {"user_id": "ou_me"}}, {"text_run": {"content": " 补齐退款对账接口"}}]}}),
        ];
        let (doc_items, doc_md) = parse_docx_blocks(&doc_b, Some("ou_me"), Some("Timon"), &names, &blocks);
        assert_eq!(doc_items.len(), 1);
        assert!(doc_items[0].mentioned_me);
        assert!(doc_items[0].title.contains("@Timon"));
        assert!(!doc_items[0].content.contains("ou_me"));
        assert!(doc_md.contains("- [ ] @Timon 补齐退款对账接口"));

        let _ = std::fs::remove_dir_all(&repo);
    }
}
