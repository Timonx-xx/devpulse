//! 飞书接口载荷解析（复用于 `devpulse-feishu::parser`）与本机项目知识库 (`docs/feishu/`) 快照同步。

use std::path::Path;

use devpulse_core::feishu::*;

pub use devpulse_feishu::parser::*;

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
    use std::collections::HashMap;
    use serde_json::json;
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

        let repo = std::env::temp_dir().join(format!("dp-feishu-kb-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&repo).unwrap();
        let (rel, written1) = sync_to_knowledge_base(&repo, &b, "项目协同多维表", &md, 1000).unwrap();
        assert!(written1);
        let (_, written2) = sync_to_knowledge_base(&repo, &b, "项目协同多维表", &md, 2000).unwrap();
        assert!(!written2);
        let hits = knowledge::search(&repo, "17879 冲突");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, format!("docs/{rel}"));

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
