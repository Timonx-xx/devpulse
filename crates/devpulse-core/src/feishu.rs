//! 飞书文档绑定与条目领域模型（个人版先行、团队版预留）。
//!
//! - 凭据边界：本模块绝不承载、序列化或返回任何明文 `app_secret`、`access_token`、`refresh_token`；
//!   对外配置视图仅暴露 `has_app_secret` 与 `token_expires_at` 等非敏感状态。
//! - 支持的飞书链接类型：云文档 (`docx`/`docs`)、多维表格 (`base` -> `bitable`)、
//!   电子表格 (`sheets` -> `sheet`)、知识库节点 (`wiki`)。

use serde::{Deserialize, Serialize};
use serde_json::Value;

macro_rules! feishu_enum {
    ($(#[$m:meta])* $name:ident { $($variant:ident => $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($variant),+ }

        impl $name {
            pub fn as_str(&self) -> &'static str {
                match self { $(Self::$variant => $s),+ }
            }
            pub fn parse(s: &str) -> Option<Self> {
                match s { $($s => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

feishu_enum!(
    /// 飞书文档底层资源类型。
    FeishuDocType {
        Docx => "docx",
        Bitable => "bitable",
        Sheet => "sheet",
        Wiki => "wiki",
    }
);

feishu_enum!(
    /// 项目中该绑定文档的业务分类。
    FeishuDocKind {
        Buglist => "buglist",
        Requirement => "requirement",
        Doc => "doc",
    }
);

feishu_enum!(
    /// 轮询感知条目的来源类型。
    FeishuItemSource {
        Comment => "comment",
        Mention => "mention",
        Record => "record",
        Section => "section",
    }
);

feishu_enum!(
    /// 面向研发展示的条目标签类型。
    FeishuItemType {
        Bug => "bug",
        Requirement => "requirement",
        Comment => "comment",
        Mention => "mention",
    }
);

feishu_enum!(
    /// 条目流转状态。
    FeishuItemStatus {
        Open => "open",
        Converted => "converted",
        Dismissed => "dismissed",
    }
);

/// 已绑定的飞书个人身份（不含任何 Token 明文）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FeishuIdentity {
    pub open_id: String,
    pub union_id: Option<String>,
    pub tenant_key: Option<String>,
    pub name: String,
    pub avatar_url: Option<String>,
    pub bound_at: i64,
    pub token_expires_at: Option<i64>,
    pub has_refresh_token: bool,
}

/// 面向 UI 的脱敏配置视图。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FeishuConfigView {
    pub app_id: String,
    pub has_app_secret: bool,
    pub api_base: String,
    pub oauth_port: u16,
    pub redirect_uri: String,
    pub poll_enabled: bool,
    pub poll_interval_secs: u64,
    pub storage_backend: String,
    pub identity: Option<FeishuIdentity>,
    /// 读取文档与聊天机器人是同一个应用。
    #[serde(default)]
    pub shared_with_bot: bool,
    /// 身份来自浏览器授权（而非扫码 / 口令绑定机器人时认出的主人）。
    #[serde(default)]
    pub user_authorized: bool,
}

/// 多维表子表元数据（绑定一个 Base 时枚举其全部子表）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FeishuSubTable {
    pub table_id: String,
    pub name: String,
    pub kind: FeishuDocKind,
    #[serde(default)]
    pub record_count: usize,
}

/// 项目级飞书文档绑定记录。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FeishuBinding {
    pub id: String,
    pub project_id: String,
    pub doc_url: String,
    pub doc_type: FeishuDocType,
    pub doc_token: String,
    pub table_id: Option<String>,
    pub view_id: Option<String>,
    pub kind: FeishuDocKind,
    pub title: String,
    #[serde(default)]
    pub tables: Vec<FeishuSubTable>,
    pub sync_to_kb: bool,
    pub kb_path: Option<String>,
    pub poll_enabled: bool,
    pub last_polled_at: Option<i64>,
    pub last_synced_at: Option<i64>,
    pub last_revision: Option<String>,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 新建绑定入参。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewFeishuBinding {
    pub project_id: String,
    pub doc_url: String,
    pub kind: FeishuDocKind,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default = "default_true")]
    pub sync_to_kb: bool,
    #[serde(default = "default_true")]
    pub poll_enabled: bool,
}

fn default_true() -> bool {
    true
}

/// 轮询感知到的飞书文档条目（评论 / `@提及` / Buglist 或需求记录 / 待办章节）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FeishuItem {
    pub id: String,
    pub binding_id: String,
    pub project_id: String,
    pub table_id: Option<String>,
    pub table_name: Option<String>,
    pub source_kind: FeishuItemSource,
    pub external_id: String,
    pub item_type: FeishuItemType,
    pub title: String,
    pub content: String,
    pub author_name: Option<String>,
    pub author_open_id: Option<String>,
    pub mentioned_me: bool,
    pub status: FeishuItemStatus,
    /// 飞书源头已完成 / 已解决 / 已删除；不计入待处理，源头重新打开后自动恢复。
    #[serde(default)]
    pub source_closed: bool,
    pub source_url: String,
    pub revision_hash: String,
    pub linked_task_id: Option<String>,
    pub raw_meta: Option<Value>,
    pub source_updated_at: i64,
    pub first_seen_at: i64,
    pub updated_at: i64,
}

/// 轮询写入条目的入参。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertFeishuItem {
    pub binding_id: String,
    pub project_id: String,
    #[serde(default)]
    pub table_id: Option<String>,
    #[serde(default)]
    pub table_name: Option<String>,
    pub source_kind: FeishuItemSource,
    pub external_id: String,
    pub item_type: FeishuItemType,
    pub title: String,
    pub content: String,
    pub author_name: Option<String>,
    pub author_open_id: Option<String>,
    pub mentioned_me: bool,
    /// 飞书源头已完成 / 已解决。
    #[serde(default)]
    pub source_closed: bool,
    pub source_url: String,
    pub revision_hash: String,
    pub raw_meta: Option<Value>,
    pub source_updated_at: i64,
}

/// 待处理的 @我 / 指派给我条目来源，按绑定文档汇总，供导航提示与跳转使用。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FeishuMentionSource {
    pub project_id: String,
    pub project_name: String,
    pub binding_id: String,
    pub title: String,
    pub count: i64,
}

/// 一次同步中已完整拉取的范围：只有完整拉取过的范围才能据此判定条目已从飞书删除。
#[derive(Debug, Clone, Default)]
pub struct FeishuFetchedScope {
    pub comments: bool,
    pub body: bool,
    /// 子表清单已完整列出：不在 `table_ids` 里的子表视为已从飞书删除
    pub all_tables: bool,
    pub table_ids: Vec<String>,
}

/// 文档评论与正文条目的分组名（写入 `table_name`）。
pub const COMMENTS_GROUP: &str = "文档评论";
pub const BODY_GROUP: &str = "文档正文";

/// 单条 upsert 结果（用于判定是否发送新增或变更通知）。
#[derive(Debug, Clone, PartialEq)]
pub struct UpsertItemOutcome {
    pub item: FeishuItem,
    pub is_new: bool,
    pub content_changed: bool,
}

/// 解析后的飞书文档坐标。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedFeishuUrl {
    pub normalized_url: String,
    pub doc_type: FeishuDocType,
    pub doc_token: String,
    pub table_id: Option<String>,
    pub view_id: Option<String>,
}

/// 团队版：Hub 飞书能力声明。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HubFeishuCapabilities {
    pub mode: String,
    pub app_id_configured: bool,
    pub oauth_configured: bool,
    pub callback_configured: bool,
    pub signature_enforced: bool,
    pub callback_path: String,
    #[serde(default)]
    pub ws_enabled: bool,
    #[serde(default)]
    pub brand: String,
    /// 已绑定 App ID 的脱敏尾号（非管理员只读卡片展示）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id_tail: Option<String>,
    /// 管理员设置的 DevPulse 内显示名称（不修改飞书侧应用名）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_display_name: Option<String>,
    /// 管理员是否已确认在飞书开放平台配置 OAuth 重定向 URL（`http://127.0.0.1:17879/feishu/oauth/callback`）。
    #[serde(default)]
    pub oauth_redirect_confirmed: bool,
    /// 管理员是否已确认在飞书开放平台开放可用范围并发布版本。
    #[serde(default)]
    pub scope_confirmed: bool,
}

/// 团队版：Hub 飞书配置脱敏视图（管理员可见，绝不回显任何密钥明文）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HubFeishuConfigView {
    pub app_id: String,
    pub has_app_secret: bool,
    pub has_verification_token: bool,
    pub has_encrypt_key: bool,
    pub storage_backend: String,
    pub callback_path: String,
    pub updated_at: Option<i64>,
    pub updated_by: Option<String>,
    pub updated_by_name: Option<String>,
    #[serde(default)]
    pub ws_enabled: bool,
    #[serde(default)]
    pub brand: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_display_name: Option<String>,
    #[serde(default)]
    pub oauth_redirect_confirmed: bool,
    #[serde(default)]
    pub scope_confirmed: bool,
}

/// 团队版：Hub 成员飞书身份绑定信息。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HubFeishuMemberBinding {
    pub user_id: String,
    pub open_id: String,
    pub union_id: Option<String>,
    pub tenant_key: Option<String>,
    pub feishu_name: String,
    pub avatar_url: Option<String>,
    pub bound_at: i64,
    pub updated_at: i64,
}

/// 解析飞书 / Lark 文档链接。
///
/// 支持：
/// - `https://<tenant>.feishu.cn/docx/<token>`（及旧版 `/docs/<token>`）
/// - `https://<tenant>.feishu.cn/base/<app_token>?table=<tbl>&view=<vew>`
/// - `https://<tenant>.feishu.cn/sheets/<sheet_token>?sheet=<sheet_id>`
/// - `https://<tenant>.feishu.cn/wiki/<node_token>`
/// 以及 `larksuite.com` / `larkoffice.com` 域名。
pub fn parse_feishu_url(raw: &str) -> Result<ParsedFeishuUrl, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请填写飞书文档链接".into());
    }
    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let (scheme, rest) = without_frag
        .split_once("://")
        .ok_or_else(|| "飞书文档链接需以 https:// 开头".to_string())?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return Err("飞书文档链接仅支持 http/https 协议".into());
    }
    let (base_part, query_part) = rest.split_once('?').unwrap_or((rest, ""));
    let (host_port, path) = base_part
        .split_once('/')
        .ok_or_else(|| "飞书文档链接缺少文档路径".to_string())?;
    let host = host_port
        .rsplit('@')
        .next()
        .unwrap_or(host_port)
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    let is_feishu_host = host == "feishu.cn"
        || host.ends_with(".feishu.cn")
        || host == "larksuite.com"
        || host.ends_with(".larksuite.com")
        || host == "larkoffice.com"
        || host.ends_with(".larkoffice.com");
    if !is_feishu_host {
        return Err("仅支持 feishu.cn / larkoffice.com / larksuite.com 飞书文档链接".into());
    }

    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    // 兼容 `/drive/folder/...` 之外可能带租户前缀的路径：定位类型段与紧随其后的 token
    let mut found: Option<(FeishuDocType, &str)> = None;
    for win in segments.windows(2) {
        let doc_type = match win[0].to_ascii_lowercase().as_str() {
            "docx" | "docs" => Some(FeishuDocType::Docx),
            "base" => Some(FeishuDocType::Bitable),
            "sheets" => Some(FeishuDocType::Sheet),
            "wiki" => Some(FeishuDocType::Wiki),
            _ => None,
        };
        if let Some(dt) = doc_type {
            found = Some((dt, win[1]));
            break;
        }
    }

    let (doc_type, token) = found.ok_or_else(|| {
        "未识别的飞书链接类型，支持云文档(/docx/)、多维表(/base/)、表格(/sheets/)、知识库(/wiki/)".to_string()
    })?;
    if token.len() < 4 || !token.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) {
        return Err("飞书文档 Token 格式非法".into());
    }

    let mut table_id: Option<String> = None;
    let mut view_id: Option<String> = None;
    for pair in query_part.split('&').filter(|s| !s.is_empty()) {
        if let Some((k, v)) = pair.split_once('=') {
            let v = v.trim();
            if v.is_empty() || !v.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) {
                continue;
            }
            match k {
                "table" if doc_type == FeishuDocType::Bitable || doc_type == FeishuDocType::Wiki => {
                    table_id = Some(v.to_string());
                }
                "sheet" if doc_type == FeishuDocType::Sheet => {
                    table_id = Some(v.to_string());
                }
                "view" => {
                    view_id = Some(v.to_string());
                }
                _ => {}
            }
        }
    }

    let kind_seg = match doc_type {
        FeishuDocType::Docx => "docx",
        FeishuDocType::Bitable => "base",
        FeishuDocType::Sheet => "sheets",
        FeishuDocType::Wiki => "wiki",
    };
    let mut normalized = format!("https://{host}/{kind_seg}/{token}");
    let mut qp: Vec<String> = Vec::new();
    if let Some(ref tid) = table_id {
        let key = if doc_type == FeishuDocType::Sheet { "sheet" } else { "table" };
        qp.push(format!("{key}={tid}"));
    }
    if let Some(ref vid) = view_id {
        qp.push(format!("view={vid}"));
    }
    if !qp.is_empty() {
        normalized.push('?');
        normalized.push_str(&qp.join("&"));
    }

    Ok(ParsedFeishuUrl {
        normalized_url: normalized,
        doc_type,
        doc_token: token.to_string(),
        table_id,
        view_id,
    })
}

/// 拼装条目直达飞书原文链接（附带精确子表、记录或评论锚点参数）。
pub fn build_item_source_url(
    doc_url: &str,
    doc_type: FeishuDocType,
    table_id: Option<&str>,
    source_kind: FeishuItemSource,
    external_id: &str,
) -> String {
    let base = doc_url.trim().split('#').next().unwrap_or(doc_url.trim());
    let (path_only, _) = base.split_once('?').unwrap_or((base, ""));
    let sep = if base.contains('?') { '&' } else { '?' };
    match source_kind {
        FeishuItemSource::Comment | FeishuItemSource::Mention => {
            if external_id.is_empty() {
                base.to_string()
            } else {
                format!("{base}{sep}comment_id={external_id}")
            }
        }
        FeishuItemSource::Record if doc_type == FeishuDocType::Bitable => {
            // external_id 可能带 `tblXXX:recYYY` 前缀，还原真实 record_id
            let rec_id = external_id.rsplit_once(':').map(|(_, r)| r).unwrap_or(external_id);
            if let Some(tid) = table_id.filter(|t| !t.is_empty()) {
                format!("{path_only}?table={tid}&record={rec_id}")
            } else {
                format!("{path_only}?record={rec_id}")
            }
        }
        FeishuItemSource::Section if !external_id.is_empty() => format!("{base}#{external_id}"),
        _ => base.to_string(),
    }
}

/// 生成一键转 DevPulse 任务的默认标题。
pub fn build_task_title(item: &FeishuItem) -> String {
    let prefix = match item.item_type {
        FeishuItemType::Bug => "[Bug]",
        FeishuItemType::Requirement => "[需求]",
        FeishuItemType::Mention => "[飞书@提及]",
        FeishuItemType::Comment => "[飞书评论]",
    };
    let clean: String = item
        .title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(64)
        .collect();
    if clean.is_empty() {
        format!("{prefix} 飞书文档条目")
    } else {
        format!("{prefix} {clean}")
    }
}

/// 生成一键转 DevPulse 任务的结构化提示词（完整携带所属子表、状态、跟进人、原文链接与上下文）。
pub fn build_task_prompt(project_name: &str, binding: &FeishuBinding, item: &FeishuItem) -> String {
    let type_label = match item.item_type {
        FeishuItemType::Bug => "Bug / 缺陷",
        FeishuItemType::Requirement => "需求",
        FeishuItemType::Mention => "文档 @提及",
        FeishuItemType::Comment => "文档评论",
    };
    let mut lines = vec![
        format!("请处理来自飞书文档的{type_label}条目（项目：{project_name}）："),
        String::new(),
        format!("### {}", item.title.trim()),
        String::new(),
        format!("- 来源文档：{}（{}）", binding.title, binding.kind.as_str()),
    ];
    if let Some(tname) = item.table_name.as_deref().filter(|s| !s.trim().is_empty()) {
        lines.push(format!("- 所属子表：{tname}"));
    }
    lines.push(format!("- 原文链接：{}", item.source_url));

    let meta = item.raw_meta.as_ref().and_then(Value::as_object);
    let meta_str = |k: &str| meta.and_then(|m| m.get(k)).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());

    let assignee = meta_str("assignee").or_else(|| {
        if item.source_kind == FeishuItemSource::Record {
            item.author_name.as_deref().map(str::trim).filter(|s| !s.is_empty())
        } else {
            None
        }
    });
    let reporter = meta_str("reporter").or_else(|| {
        if item.source_kind != FeishuItemSource::Record {
            item.author_name.as_deref().map(str::trim).filter(|s| !s.is_empty())
        } else {
            None
        }
    });
    if let Some(a) = assignee {
        lines.push(format!("- 跟进人/负责人：{a}"));
    }
    if let Some(r) = reporter {
        lines.push(format!("- 提出/评论人：{r}"));
    }
    if item.mentioned_me {
        let reason = meta_str("mention_reason").unwrap_or("飞书中直接 @ 了你 / 指派给你");
        lines.push(format!("- 关联标记：{reason}"));
    }
    let mut extras = Vec::new();
    for (k, label) in [
        ("status", "飞书状态"),
        ("priority", "优先级"),
        ("module", "模块"),
    ] {
        if let Some(v) = meta_str(k) {
            extras.push(format!("{label}：{v}"));
        }
    }
    if !extras.is_empty() {
        lines.push(format!("- 属性：{}", extras.join(" · ")));
    }
    if let Some(kb_path) = binding.kb_path.as_deref().filter(|s| !s.trim().is_empty()) {
        lines.push(format!("- 同步知识库：`docs/{kb_path}`"));
    }
    let body = item.content.trim();
    if !body.is_empty() {
        lines.push(String::new());
        lines.push("#### 原文内容与字段明细".into());
        lines.push(body.chars().take(4000).collect());
    }
    lines.push(String::new());
    lines.push("请先核对相关代码与上下文，定位根因或设计实现方案，完成修改并补充必要测试；完成后简明总结改动与验证结果。".into());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_all_feishu_url_kinds() {
        let docx = parse_feishu_url("https://acme.feishu.cn/docx/AbCdEf123456?from=from_copylink#part").unwrap();
        assert_eq!(docx.doc_type, FeishuDocType::Docx);
        assert_eq!(docx.doc_token, "AbCdEf123456");
        assert_eq!(docx.normalized_url, "https://acme.feishu.cn/docx/AbCdEf123456");

        let base = parse_feishu_url("https://my.feishu.cn/base/AppToken99?table=tbl123&view=vew456").unwrap();
        assert_eq!(base.doc_type, FeishuDocType::Bitable);
        assert_eq!(base.doc_token, "AppToken99");
        assert_eq!(base.table_id.as_deref(), Some("tbl123"));
        assert_eq!(base.view_id.as_deref(), Some("vew456"));
        assert_eq!(base.normalized_url, "https://my.feishu.cn/base/AppToken99?table=tbl123&view=vew456");

        let sheet = parse_feishu_url("https://team.larkoffice.com/sheets/ShtTok12?sheet=abc123").unwrap();
        assert_eq!(sheet.doc_type, FeishuDocType::Sheet);
        assert_eq!(sheet.table_id.as_deref(), Some("abc123"));

        let wiki = parse_feishu_url("https://acme.larksuite.com/wiki/WikNode88").unwrap();
        assert_eq!(wiki.doc_type, FeishuDocType::Wiki);
        assert_eq!(wiki.doc_token, "WikNode88");

        assert!(parse_feishu_url("https://github.com/owner/repo").is_err());
        assert!(parse_feishu_url("javascript:alert(1)").is_err());
        assert!(parse_feishu_url("https://acme.feishu.cn/drive/folder/fld123").is_err());
    }

    #[test]
    fn builds_source_url_and_task_prompt_with_context() {
        let url = build_item_source_url(
            "https://acme.feishu.cn/base/App1?table=tblOld",
            FeishuDocType::Bitable,
            Some("tbl2"),
            FeishuItemSource::Record,
            "tbl2:rec99",
        );
        assert_eq!(url, "https://acme.feishu.cn/base/App1?table=tbl2&record=rec99");

        let binding = FeishuBinding {
            id: "b1".into(),
            project_id: "p1".into(),
            doc_url: "https://acme.feishu.cn/base/App1?table=tbl1".into(),
            doc_type: FeishuDocType::Bitable,
            doc_token: "App1".into(),
            table_id: Some("tbl1".into()),
            view_id: None,
            kind: FeishuDocKind::Buglist,
            title: "登录模块 Buglist".into(),
            tables: vec![FeishuSubTable {
                table_id: "tbl2".into(),
                name: "buglist 二期".into(),
                kind: FeishuDocKind::Buglist,
                record_count: 1,
            }],
            sync_to_kb: true,
            kb_path: Some("feishu/buglist-app1.md".into()),
            poll_enabled: true,
            last_polled_at: None,
            last_synced_at: None,
            last_revision: None,
            last_error: None,
            created_at: 1,
            updated_at: 1,
        };
        let item = FeishuItem {
            id: "i1".into(),
            binding_id: "b1".into(),
            project_id: "p1".into(),
            table_id: Some("tbl2".into()),
            table_name: Some("buglist 二期".into()),
            source_kind: FeishuItemSource::Record,
            external_id: "tbl2:rec99".into(),
            item_type: FeishuItemType::Bug,
            title: "Safari 登录后白屏".into(),
            content: "无痕模式下点击登录后控制台报 Storage quota error".into(),
            author_name: Some("张三".into()),
            author_open_id: Some("ou_1".into()),
            mentioned_me: true,
            status: FeishuItemStatus::Open,
            source_closed: false,
            source_url: url.clone(),
            revision_hash: "h1".into(),
            linked_task_id: None,
            raw_meta: Some(json!({"priority": "P0", "status": "待修复", "assignee": "张三", "reporter": "李四"})),
            source_updated_at: 100,
            first_seen_at: 100,
            updated_at: 100,
        };
        assert_eq!(build_task_title(&item), "[Bug] Safari 登录后白屏");
        let prompt = build_task_prompt("devpulse", &binding, &item);
        assert!(prompt.contains(&url));
        assert!(prompt.contains("所属子表：buglist 二期"));
        assert!(prompt.contains("跟进人/负责人：张三"));
        assert!(prompt.contains("优先级：P0"));
        assert!(prompt.contains("docs/feishu/buglist-app1.md"));
        assert!(prompt.contains("Storage quota error"));
    }

    #[test]
    fn cleans_legacy_feishu_titles_and_extracts_prompt_source() {
        let src = parse_legacy_feishu_prompt_source("[团队飞书群「支付研发群」· 来自 产品小美]\n<p>https://acme.feishu.cn/docx/abc</p>\n登录超时");
        assert_eq!(src, Some((Some("产品小美".into()), Some("支付研发群".into()))));
        assert_eq!(
            clean_legacy_feishu_task_title(
                "[团队飞书] <p>https://acme.feishu.cn/docx/abc</p>",
                Some("[团队飞书群「支付研发群」· 来自 产品小美]\n<p>https://acme.feishu.cn/docx/abc</p>\n订单页点击无响应"),
                48
            ),
            "订单页点击无响应"
        );
        assert_eq!(
            clean_legacy_feishu_task_title("[团队飞书] <p>https://acme.feishu.cn/base/B1</p>", None, 48),
            "飞书多维表链接"
        );
        assert_eq!(
            clean_legacy_feishu_task_title("[飞书] #H-12 <p>https://x.com/1</p> 修复白屏", None, 48),
            "#H-12 修复白屏"
        );
    }
}

/// 判断任务标题是否包含需清洗的飞书旧前缀或原始 HTML 标签（用于历史任务标题清洗回填）。
pub fn title_needs_feishu_cleanup(title: &str) -> bool {
    let t = title.trim();
    if t.starts_with("[团队飞书]")
        || t.starts_with("[飞书]")
        || t.starts_with("[飞书提单]")
        || t.starts_with("[飞书评论]")
        || t.starts_with("[飞书@提及]")
        || t.starts_with("【飞书提单】")
        || t.starts_with("[团队飞书群")
        || t.starts_with("[飞书群")
    {
        return true;
    }
    let low = t.to_ascii_lowercase();
    ["<p>", "<p ", "</p>", "<br", "<div", "<a ", "</a>", "<span", "&nbsp;", "&amp;"]
        .iter()
        .any(|pat| low.contains(pat))
        || t.starts_with("http://")
        || t.starts_with("https://")
}

/// 从旧版飞书派活首轮 prompt 头部解析 `(提单人, 群聊名)`，用于给无 `task_source` 的历史任务补写来源元数据。
pub fn parse_legacy_feishu_prompt_source(prompt: &str) -> Option<(Option<String>, Option<String>)> {
    let first = prompt.lines().next()?.trim();
    let inner = first.strip_prefix('[')?.strip_suffix(']')?;
    if !inner.contains("飞书") {
        return None;
    }
    let group = if let Some(start) = inner.find('「')
        && let Some(end) = inner[start + '「'.len_utf8()..].find('」')
    {
        let g = inner[start + '「'.len_utf8()..start + '「'.len_utf8() + end].trim();
        (!g.is_empty() && g != "飞书群").then(|| g.to_string())
    } else {
        None
    };
    let name = inner
        .split("来自 ")
        .nth(1)
        .map(str::trim)
        .filter(|s| !s.is_empty() && !matches!(*s, "飞书成员" | "飞书提单人" | "飞书用户"))
        .map(str::to_string);
    Some((name, group))
}

fn strip_html_tags_basic(raw: &str) -> String {
    use regex::Regex;
    use std::sync::LazyLock;
    static ANCHOR_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<a\b[^>]*\bhref\s*=\s*["']([^"']+)["'][^>]*>(.*?)</a>"#).unwrap()
    });
    static BREAK_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)<\s*(?:br\s*/?|/\s*(?:p|div|li|tr|h[1-6]|blockquote))\s*>"#).unwrap()
    });
    static TAG_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?is)</?[a-z][a-z0-9:-]*(?:\s[^<>]*)?/?>"#).unwrap());

    let with_links = ANCHOR_RE.replace_all(raw, |caps: &regex::Captures| {
        let href = caps[1].trim();
        let inner = TAG_RE.replace_all(&caps[2], "");
        let inner = inner.trim();
        if inner.is_empty() || inner == href {
            href.to_string()
        } else {
            format!("{inner} ({href})")
        }
    });
    let with_breaks = BREAK_RE.replace_all(&with_links, "\n");
    let stripped = TAG_RE.replace_all(&with_breaks, "");
    stripped
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

fn strip_legacy_prefix(raw: &str) -> &str {
    let mut s = raw.trim();
    loop {
        if let Some(r) = s
            .strip_prefix("[团队飞书]")
            .or_else(|| s.strip_prefix("[飞书]"))
            .or_else(|| s.strip_prefix("[飞书提单]"))
            .or_else(|| s.strip_prefix("[飞书评论]"))
            .or_else(|| s.strip_prefix("[飞书@提及]"))
            .or_else(|| s.strip_prefix("【飞书提单】"))
        {
            s = r.trim_start();
            continue;
        }
        if (s.starts_with("[团队飞书群") || s.starts_with("[团队飞书单聊") || s.starts_with("[飞书群") || s.starts_with("[飞书单聊"))
            && let Some(end) = s.find(']')
        {
            s = s[end + 1..].trim_start();
            continue;
        }
        break;
    }
    s
}

/// 清洗历史飞书任务标题（去 `[团队飞书]`/`[飞书]`、去 HTML 标签与实体、跳过裸 URL 首行；若原标题仅含裸 URL 则尝试从首轮正文提取）。
pub fn clean_legacy_feishu_task_title(raw_title: &str, first_prompt: Option<&str>, max_chars: usize) -> String {
    use regex::Regex;
    use std::sync::LazyLock;
    static PAREN_URL_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\s*[\(（]https?://[^\s\)）]+[\)）]"#).unwrap());
    static BARE_URL_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"https?://[^\s<>'"`\)）]+"#).unwrap());

    let extract_from = |src: &str| -> (Option<String>, Option<String>, Option<String>) {
        let plain = strip_html_tags_basic(src);
        let mut cap_prefix: Option<String> = None;
        let mut first_url: Option<String> = None;
        let mut chosen: Option<String> = None;
        for raw_line in plain.lines() {
            let mut line = strip_legacy_prefix(raw_line).trim().to_string();
            if line.is_empty() {
                continue;
            }
            if cap_prefix.is_none() && line.starts_with("#H-") {
                let after = &line[3..];
                let dlen = after.bytes().take_while(|b| b.is_ascii_digit()).count();
                if dlen > 0 {
                    let end = 3 + dlen;
                    let rest = line[end..].trim_start();
                    if rest.is_empty() || line[end..].starts_with(char::is_whitespace) {
                        cap_prefix = Some(line[..end].to_string());
                        line = rest.to_string();
                    }
                }
            }
            if first_url.is_none()
                && let Some(m) = BARE_URL_RE.find(&line)
            {
                first_url = Some(m.as_str().to_string());
            }
            let no_paren = PAREN_URL_RE.replace_all(&line, " ");
            let no_url = BARE_URL_RE.replace_all(&no_paren, " ");
            let cand: String = no_url
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .trim_matches(|c: char| matches!(c, '-' | ':' | '：' | '|' | '/' | '·'))
                .trim()
                .to_string();
            if !cand.is_empty() {
                chosen = Some(cand);
                break;
            }
        }
        (cap_prefix, chosen, first_url)
    };

    let (mut cap_prefix, mut chosen, mut first_url) = extract_from(raw_title);
    if chosen.is_none()
        && let Some(prompt) = first_prompt
    {
        let (p_cap, p_chosen, p_url) = extract_from(prompt);
        if cap_prefix.is_none() {
            cap_prefix = p_cap;
        }
        if first_url.is_none() {
            first_url = p_url;
        }
        chosen = p_chosen;
    }

    let body = chosen.unwrap_or_else(|| match first_url.as_deref() {
        Some(u) => {
            let low = u.to_ascii_lowercase();
            if low.contains("feishu.cn/base/") || low.contains("larksuite.com/base/") {
                "飞书多维表链接".into()
            } else if low.contains("feishu.cn/docx/") || low.contains("feishu.cn/docs/") {
                "飞书云文档链接".into()
            } else if low.contains("feishu.cn/wiki/") {
                "飞书知识库链接".into()
            } else if low.contains("feishu.cn/sheets/") {
                "飞书电子表格链接".into()
            } else if low.contains("feishu.cn") || low.contains("larksuite.com") {
                "飞书链接".into()
            } else {
                "外部链接".into()
            }
        }
        None => "飞书任务".into(),
    });

    let full = match cap_prefix {
        Some(ref p) if !body.starts_with(p) => format!("{p} {body}"),
        _ => body,
    };
    let limit = max_chars.max(8);
    let mut chars = full.chars();
    let head: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}
