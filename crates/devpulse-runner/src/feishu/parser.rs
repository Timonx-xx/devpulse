//! 飞书接口载荷解析、Markdown 转换与项目知识库 (`docs/feishu/`) 同步。

use std::collections::HashMap;
use std::path::Path;

use devpulse_core::feishu::*;
use devpulse_core::ids::now_ms;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

fn hash_hex(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0u8]);
    }
    hex::encode(&h.finalize()[..16])
}

/// 解析飞书 `drive/v1/files/{token}/comments` 返回的评论与回复列表。
pub fn parse_comments(
    binding: &FeishuBinding,
    my_open_id: Option<&str>,
    my_name: Option<&str>,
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
                                    segs.push(t.to_string());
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
                                    segs.push(format!("@{uid}"));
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
        let content = if quote.is_empty() {
            joined.clone()
        } else if joined.is_empty() {
            format!("> {quote}")
        } else {
            format!("> {quote}\n\n{joined}")
        };
        let title_src = replies_text.first().map(String::as_str).unwrap_or(quote);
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
        let rev = hash_hex(&[comment_id, &content, if solved { "1" } else { "0" }]);
        out.push(UpsertFeishuItem {
            binding_id: binding.id.clone(),
            project_id: binding.project_id.clone(),
            source_kind,
            external_id: comment_id.to_string(),
            item_type,
            title: if title.is_empty() { "飞书文档评论".into() } else { title },
            content,
            author_name: None,
            author_open_id: last_author_open,
            mentioned_me,
            source_url,
            revision_hash: rev,
            raw_meta: Some(json!({
                "solved": solved,
                "reply_count": replies_text.len(),
                "quote": quote,
            })),
            source_updated_at: updated_ms,
        });
    }
    out
}

/// 将飞书多维表任意字段值扁平化为可读字符串，并同时提取其中出现的人员 `open_id` 与姓名。
fn flatten_bitable_value(v: &Value, open_ids: &mut Vec<String>, names: &mut Vec<String>) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => if *b { "是" } else { "否" }.into(),
        Value::Array(arr) => {
            let mut parts = Vec::new();
            for el in arr {
                if let Some(obj) = el.as_object() {
                    if let Some(id) = obj.get("id").and_then(Value::as_str)
                        && id.starts_with("ou_")
                    {
                        open_ids.push(id.to_string());
                    }
                    if let Some(name) = obj.get("name").and_then(Value::as_str) {
                        names.push(name.to_string());
                        parts.push(name.to_string());
                        continue;
                    }
                    if let Some(text) = obj.get("text").and_then(Value::as_str) {
                        parts.push(text.to_string());
                        continue;
                    }
                }
                let s = flatten_bitable_value(el, open_ids, names);
                if !s.is_empty() {
                    parts.push(s);
                }
            }
            parts.join("、")
        }
        Value::Object(obj) => {
            if let Some(text) = obj.get("text").and_then(Value::as_str) {
                return text.trim().to_string();
            }
            if let Some(link) = obj.get("link").and_then(Value::as_str) {
                return link.trim().to_string();
            }
            if let Some(name) = obj.get("name").and_then(Value::as_str) {
                if let Some(id) = obj.get("id").and_then(Value::as_str)
                    && id.starts_with("ou_")
                {
                    open_ids.push(id.to_string());
                }
                names.push(name.to_string());
                return name.trim().to_string();
            }
            if let Some(val) = obj.get("value") {
                return flatten_bitable_value(val, open_ids, names);
            }
            String::new()
        }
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

/// 解析多维表格记录为条目与知识库 Markdown。
pub fn parse_bitable_records(
    binding: &FeishuBinding,
    table_id: Option<&str>,
    my_open_id: Option<&str>,
    my_name: Option<&str>,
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
        &["标题", "问题", "缺陷", "bug", "需求", "名称", "摘要", "任务", "title", "summary", "name"],
    )
    .or_else(|| col_refs.first().copied());
    let desc_col = match_col(
        &col_refs,
        &["描述", "详情", "复现", "说明", "内容", "备注", "description", "detail", "note"],
    );
    let status_col = match_col(&col_refs, &["状态", "进度", "处理状态", "status", "state"]);
    let prio_col = match_col(&col_refs, &["优先级", "严重程度", "等级", "priority", "severity"]);
    let assignee_col = match_col(&col_refs, &["负责人", "经办人", "处理人", "指派", "开发", "assignee", "owner"]);
    let module_col = match_col(&col_refs, &["模块", "分类", "端", "module", "category", "component"]);
    let type_col = match_col(&col_refs, &["类型", "性质", "type", "kind"]);

    let mut items = Vec::new();
    let mut md = String::new();
    let show_cols: Vec<&str> = col_refs.iter().copied().take(6).collect();
    if !show_cols.is_empty() {
        md.push_str(&format!("| {} |\n", show_cols.join(" | ")));
        md.push_str(&format!("| {} |\n", show_cols.iter().map(|_| "---").collect::<Vec<_>>().join(" | ")));
    }

    for rec in records {
        let record_id = rec.get("record_id").and_then(Value::as_str).unwrap_or("").trim();
        let Some(fields) = rec.get("fields").and_then(Value::as_object) else {
            continue;
        };
        if record_id.is_empty() || fields.is_empty() {
            continue;
        }
        let mut flat: HashMap<&str, String> = HashMap::new();
        let mut all_open_ids = Vec::new();
        let mut all_names = Vec::new();
        for (k, v) in fields {
            let mut oids = Vec::new();
            let mut nms = Vec::new();
            let text = flatten_bitable_value(v, &mut oids, &mut nms);
            all_open_ids.extend(oids);
            all_names.extend(nms);
            flat.insert(k.as_str(), text);
        }

        if !show_cols.is_empty() {
            let cells: Vec<String> = show_cols
                .iter()
                .map(|c| {
                    flat.get(*c)
                        .map(|s| s.replace('|', "\\|").replace('\n', " "))
                        .unwrap_or_default()
                })
                .collect();
            md.push_str(&format!("| {} |\n", cells.join(" | ")));
        }

        let title = title_col
            .and_then(|c| flat.get(c))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("记录 {record_id}"));

        let desc = desc_col.and_then(|c| flat.get(c)).cloned().unwrap_or_default();
        let status_v = status_col.and_then(|c| flat.get(c)).cloned().unwrap_or_default();
        let prio_v = prio_col.and_then(|c| flat.get(c)).cloned().unwrap_or_default();
        let assignee_v = assignee_col.and_then(|c| flat.get(c)).cloned().unwrap_or_default();
        let module_v = module_col.and_then(|c| flat.get(c)).cloned().unwrap_or_default();
        let type_v = type_col.and_then(|c| flat.get(c)).cloned().unwrap_or_default();

        let mentioned_me = my_open_id.is_some_and(|me| all_open_ids.iter().any(|x| x == me))
            || my_name
                .filter(|n| !n.is_empty())
                .is_some_and(|n| all_names.iter().any(|x| x == n) || assignee_v.contains(n));

        let item_type = {
            let low = format!("{type_v} {title}").to_lowercase();
            if low.contains("bug") || low.contains("缺陷") || low.contains("报错") || low.contains("异常") {
                FeishuItemType::Bug
            } else if low.contains("需求") || low.contains("feat") || low.contains("优化") {
                FeishuItemType::Requirement
            } else {
                match binding.kind {
                    FeishuDocKind::Buglist => FeishuItemType::Bug,
                    FeishuDocKind::Requirement | FeishuDocKind::Doc => FeishuItemType::Requirement,
                }
            }
        };

        // 拼接完整上下文内容（保留其他非空字段）
        let mut body_lines = Vec::new();
        if !desc.is_empty() {
            body_lines.push(desc.clone());
        }
        for c in &col_refs {
            if Some(*c) == title_col || Some(*c) == desc_col {
                continue;
            }
            if let Some(val) = flat.get(*c).filter(|s| !s.trim().is_empty()) {
                body_lines.push(format!("- {c}：{val}"));
            }
        }
        let content = body_lines.join("\n");

        let mut meta = Map::new();
        if !prio_v.is_empty() {
            meta.insert("priority".into(), json!(prio_v));
        }
        if !status_v.is_empty() {
            meta.insert("status".into(), json!(status_v));
        }
        if !assignee_v.is_empty() {
            meta.insert("assignee".into(), json!(assignee_v));
        }
        if !module_v.is_empty() {
            meta.insert("module".into(), json!(module_v));
        }
        let updated_ms = rec
            .get("last_modified_time")
            .and_then(Value::as_i64)
            .or_else(|| rec.get("created_time").and_then(Value::as_i64))
            .unwrap_or_else(now_ms);

        let source_url = build_item_source_url(
            &binding.doc_url,
            FeishuDocType::Bitable,
            table_id.or(binding.table_id.as_deref()),
            FeishuItemSource::Record,
            record_id,
        );
        let rev = hash_hex(&[record_id, &title, &content, &status_v, &prio_v, &assignee_v]);

        items.push(UpsertFeishuItem {
            binding_id: binding.id.clone(),
            project_id: binding.project_id.clone(),
            source_kind: FeishuItemSource::Record,
            external_id: record_id.to_string(),
            item_type,
            title,
            content,
            author_name: (!assignee_v.is_empty()).then_some(assignee_v),
            author_open_id: all_open_ids.first().cloned(),
            mentioned_me,
            source_url,
            revision_hash: rev,
            raw_meta: (!meta.is_empty()).then_some(Value::Object(meta)),
            source_updated_at: updated_ms,
        });
    }

    (items, md)
}

fn extract_block_elements(block: &Value, key: &str, my_open_id: Option<&str>, my_name: Option<&str>) -> (String, bool) {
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
                text.push_str(c);
            } else if let Some(uid) = el.pointer("/mention_user/user_id").and_then(Value::as_str) {
                if my_open_id.is_some_and(|me| me == uid) {
                    mentioned_me = true;
                }
                text.push_str(&format!("@{uid}"));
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
        let (text, mentioned_me) = extract_block_elements(b, field_key, my_open_id, my_name);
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

        // 触发条目提取条件：@了我、未完成 Todo、或 Buglist/需求文档中的列表项/显式标签行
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
            let rev = hash_hex(&[bid, &text, if todo_done { "1" } else { "0" }]);
            items.push(UpsertFeishuItem {
                binding_id: binding.id.clone(),
                project_id: binding.project_id.clone(),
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
                raw_meta: Some(json!({"block_type": bt, "done": todo_done})),
                source_updated_at: now,
            });
        }
    }

    (items, md_lines.join("\n\n"))
}

/// 解析飞书电子表格二维单元格数据为条目与 Markdown 表格。
pub fn parse_sheet_values(
    binding: &FeishuBinding,
    my_name: Option<&str>,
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
    parse_bitable_records(binding, binding.table_id.as_deref(), None, my_name, &headers, &records)
}

/// 将飞书文档正文安全同步到项目知识库 `docs/feishu/<slug>.md`（带标准 front matter，供全文检索与派活自动附带）。
/// 若内容无实质变化则不重写文件，避免无谓污染 git 工作区。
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
    // 安全防线：确认落盘目标仍在 docs/feishu 内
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
            title: "登录 Buglist".into(),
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
    fn parses_comments_mentions_bitable_docx_and_syncs_to_kb() {
        let b = sample_binding(FeishuDocKind::Buglist, FeishuDocType::Bitable);

        // 1. 评论与 @提及
        let comments = vec![json!({
            "comment_id": "cmt_1",
            "user_id": "ou_author",
            "quote": "登录按钮点击无响应",
            "update_time": 1730000000,
            "is_solved": false,
            "reply_list": {
                "replies": [{
                    "user_id": "ou_author",
                    "content": {
                        "elements": [
                            {"type": "person", "person": {"user_id": "ou_me"}},
                            {"type": "text_run", "text_run": {"text": " 请今天排查一下这个问题"}}
                        ]
                    }
                }]
            }
        })];
        let parsed_c = parse_comments(&b, Some("ou_me"), Some("Timon"), &comments);
        assert_eq!(parsed_c.len(), 1);
        assert!(parsed_c[0].mentioned_me);
        assert_eq!(parsed_c[0].source_kind, FeishuItemSource::Mention);
        assert!(parsed_c[0].source_url.contains("comment_id=cmt_1"));

        // 2. 多维表 Buglist 解析与 Markdown 生成
        let fields = vec!["标题".into(), "描述".into(), "优先级".into(), "状态".into(), "负责人".into()];
        let records = vec![json!({
            "record_id": "rec_a1",
            "last_modified_time": 1730000005000i64,
            "fields": {
                "标题": "OAuth 回调端口被占用未提示",
                "描述": "端口 17879 被占用时弹窗无错误详情",
                "优先级": "P1",
                "状态": "待修复",
                "负责人": [{"id": "ou_me", "name": "Timon"}]
            }
        })];
        let (items, md) = parse_bitable_records(&b, Some("tbl1"), Some("ou_me"), Some("Timon"), &fields, &records);
        assert_eq!(items.len(), 1);
        assert!(items[0].mentioned_me);
        assert_eq!(items[0].item_type, FeishuItemType::Bug);
        assert!(items[0].source_url.contains("record=rec_a1"));
        assert!(md.contains("OAuth 回调端口被占用未提示"));

        // 3. 同步到项目知识库并验证可被 knowledge::search 检索
        let repo = std::env::temp_dir().join(format!("dp-feishu-kb-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&repo).unwrap();
        let (rel, written1) = sync_to_knowledge_base(&repo, &b, "登录 Buglist", &md, 1000).unwrap();
        assert!(written1);
        assert!(rel.starts_with("feishu/buglist-"));
        // 相同内容幂等不重写
        let (_, written2) = sync_to_knowledge_base(&repo, &b, "登录 Buglist", &md, 2000).unwrap();
        assert!(!written2);
        let hits = knowledge::search(&repo, "17879 端口");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, rel);

        // 4. 云文档 blocks 解析
        let doc_b = sample_binding(FeishuDocKind::Requirement, FeishuDocType::Docx);
        let blocks = vec![
            json!({"block_id": "blk1", "block_type": 3, "heading1": {"elements": [{"text_run": {"content": "支付需求 V2"}}]}}),
            json!({"block_id": "blk2", "block_type": 17, "todo": {"style": {"done": false}, "elements": [{"mention_user": {"user_id": "ou_me"}}, {"text_run": {"content": " 补齐退款对账接口"}}]}}),
        ];
        let (doc_items, doc_md) = parse_docx_blocks(&doc_b, Some("ou_me"), Some("Timon"), &blocks);
        assert_eq!(doc_items.len(), 1);
        assert!(doc_items[0].mentioned_me);
        assert!(doc_md.contains("# 支付需求 V2"));
        assert!(doc_md.contains("- [ ] @ou_me 补齐退款对账接口"));

        let _ = std::fs::remove_dir_all(&repo);
    }
}
