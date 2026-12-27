//! 需求拆解分发（需求流程①）领域模型与纯函数辅助。
//!
//! 约束：
//! - 未经人工确认的草稿条目绝不落库、不写飞书多维表、不分发胶囊；
//! - 确认后标准条目包含：编号（code）、标题（title）、验收标准（acceptance_criteria）、
//!   原文溯源（source_quote / source_anchor）、建议端与模块（suggested_end / suggested_module）；
//! - 仅已确认的结构化条目进入多维表或 Hub 胶囊，原文全文与本地源码绝不上传 Hub。

use serde::{Deserialize, Serialize};

macro_rules! req_enum {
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
                match s.trim().to_ascii_lowercase().as_str() { $($s => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

req_enum!(
    /// 需求文档导入来源类型。
    RequirementSourceKind {
        LocalFile => "local_file",
        FeishuDoc => "feishu_doc",
    }
);

req_enum!(
    /// 确认后的分发去向：进入项目待认领池，或定向发送给指定成员胶囊。
    RequirementDispatchMode {
        Pool => "pool",
        Directed => "directed",
    }
);

impl Default for RequirementDispatchMode {
    fn default() -> Self {
        Self::Pool
    }
}

/// 人工确认闸中的标准需求草稿条目（未确认前仅驻留前端/调用方内存，绝不落库）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RequirementDraftItem {
    pub code: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    #[serde(default)]
    pub source_quote: String,
    #[serde(default)]
    pub source_anchor: Option<String>,
    #[serde(default)]
    pub suggested_end: String,
    #[serde(default)]
    pub suggested_module: String,
    #[serde(default = "default_priority")]
    pub priority: String,
    #[serde(default)]
    pub dispatch_mode: RequirementDispatchMode,
    #[serde(default)]
    pub assignee_user_id: Option<String>,
    #[serde(default)]
    pub assignee_name: Option<String>,
    #[serde(default)]
    pub assignee_open_id: Option<String>,
}

fn default_priority() -> String {
    "P1".to_string()
}

/// 已人工确认并落库的单条需求记录。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RequirementRecord {
    pub id: String,
    pub batch_id: String,
    pub project_id: String,
    pub code: String,
    pub title: String,
    pub description: String,
    pub acceptance_criteria: Vec<String>,
    pub source_quote: String,
    pub source_anchor: Option<String>,
    pub suggested_end: String,
    pub suggested_module: String,
    pub priority: String,
    pub dispatch_mode: RequirementDispatchMode,
    pub assignee_user_id: Option<String>,
    pub assignee_name: Option<String>,
    pub bitable_binding_id: Option<String>,
    pub bitable_record_id: Option<String>,
    pub bitable_url: Option<String>,
    pub bitable_status: String,
    pub bitable_error: Option<String>,
    pub capsule_id: Option<String>,
    pub capsule_no: Option<i64>,
    pub linked_task_id: Option<String>,
    pub status: String,
    pub writeback_status: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 已人工确认并落库的需求拆解批次。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RequirementBatch {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub source_kind: RequirementSourceKind,
    pub source_title: String,
    pub source_ref: Option<String>,
    pub source_url: Option<String>,
    pub agent: Option<String>,
    pub target_binding_id: Option<String>,
    pub confirmed_at: i64,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub items: Vec<RequirementRecord>,
}

/// 本地落库用的单条确认写入载荷（已附带可选的多维表写入结果）。
#[derive(Debug, Clone)]
pub struct ConfirmedRequirementItemInsert {
    pub item: RequirementDraftItem,
    pub bitable_binding_id: Option<String>,
    pub bitable_record_id: Option<String>,
    pub bitable_url: Option<String>,
    pub bitable_status: String,
    pub bitable_error: Option<String>,
    pub capsule_id: Option<String>,
    pub capsule_no: Option<i64>,
    pub status: String,
}

/// 本地落库用的批次确认写入载荷。
#[derive(Debug, Clone)]
pub struct ConfirmedRequirementBatchInsert {
    pub project_id: String,
    pub title: String,
    pub source_kind: RequirementSourceKind,
    pub source_title: String,
    pub source_ref: Option<String>,
    pub source_url: Option<String>,
    pub agent: Option<String>,
    pub target_binding_id: Option<String>,
    pub items: Vec<ConfirmedRequirementItemInsert>,
}

/// 标准化优先级（仅保留 P0/P1/P2/P3，其余默认 P1）。
pub fn normalize_priority(raw: &str) -> String {
    match raw.trim().to_ascii_uppercase().as_str() {
        "P0" | "紧急" | "高" | "HIGH" | "CRITICAL" => "P0".into(),
        "P1" | "重要" | "中" | "MEDIUM" => "P1".into(),
        "P2" | "普通" | "低" | "LOW" => "P2".into(),
        "P3" | "极低" => "P3".into(),
        _ => "P1".into(),
    }
}

fn priority_rank(p: &str) -> u8 {
    match normalize_priority(p).as_str() {
        "P0" => 0,
        "P1" => 1,
        "P2" => 2,
        _ => 3,
    }
}

fn join_unique_parts(parts: impl IntoIterator<Item = String>, sep: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for raw in parts {
        for seg in raw.split(['/', '、', ',', '，']) {
            let s = seg.trim();
            if !s.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(s)) {
                out.push(s.to_string());
            }
        }
    }
    out.join(sep)
}

/// 在人工确认闸中合并多条选中条目：
/// - 保留最早一条的编号与位置；
/// - 标题拼接、说明合并、验收标准去重并集、原文溯源以分隔线完整保留、建议端/模块去重并集、优先级取最高。
pub fn merge_draft_items(
    items: &[RequirementDraftItem],
    selected_indices: &[usize],
) -> Result<Vec<RequirementDraftItem>, String> {
    let mut idxs: Vec<usize> = selected_indices.to_vec();
    idxs.sort_unstable();
    idxs.dedup();
    if idxs.len() < 2 {
        return Err("请至少选择 2 条需求再执行合并".into());
    }
    if idxs.iter().any(|&i| i >= items.len()) {
        return Err("选中的条目索引越界".into());
    }

    let first_idx = idxs[0];
    let first = &items[first_idx];

    let mut titles = Vec::new();
    let mut descs = Vec::new();
    let mut criteria = Vec::new();
    let mut quotes = Vec::new();
    let mut anchors = Vec::new();
    let mut ends = Vec::new();
    let mut modules = Vec::new();
    let mut best_priority = normalize_priority(&first.priority);
    let mut dispatch_mode = RequirementDispatchMode::Pool;
    let mut assignee_user_id = None;
    let mut assignee_name = None;
    let mut assignee_open_id = None;

    for &i in &idxs {
        let it = &items[i];
        let t = it.title.trim();
        if !t.is_empty() && !titles.iter().any(|x: &String| x == t) {
            titles.push(t.to_string());
        }
        let d = it.description.trim();
        if !d.is_empty() && !descs.iter().any(|x: &String| x == d) {
            descs.push(d.to_string());
        }
        for c in &it.acceptance_criteria {
            let ct = c.trim();
            if !ct.is_empty() && !criteria.iter().any(|x: &String| x == ct) {
                criteria.push(ct.to_string());
            }
        }
        let q = it.source_quote.trim();
        if !q.is_empty() && !quotes.iter().any(|x: &String| x == q) {
            quotes.push(q.to_string());
        }
        if let Some(a) = it.source_anchor.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && !anchors.iter().any(|x: &String| x == a)
        {
            anchors.push(a.to_string());
        }
        if !it.suggested_end.trim().is_empty() {
            ends.push(it.suggested_end.clone());
        }
        if !it.suggested_module.trim().is_empty() {
            modules.push(it.suggested_module.clone());
        }
        let p = normalize_priority(&it.priority);
        if priority_rank(&p) < priority_rank(&best_priority) {
            best_priority = p;
        }
        if dispatch_mode == RequirementDispatchMode::Pool
            && it.dispatch_mode == RequirementDispatchMode::Directed
            && it.assignee_user_id.as_deref().is_some_and(|s| !s.trim().is_empty())
        {
            dispatch_mode = RequirementDispatchMode::Directed;
            assignee_user_id = it.assignee_user_id.clone();
            assignee_name = it.assignee_name.clone();
            assignee_open_id = it.assignee_open_id.clone();
        }
    }

    let merged = RequirementDraftItem {
        code: first.code.trim().to_string(),
        title: titles.join(" + "),
        description: descs.join("\n\n"),
        acceptance_criteria: criteria,
        source_quote: quotes.join("\n---\n"),
        source_anchor: (!anchors.is_empty()).then(|| anchors.join(" · ")),
        suggested_end: join_unique_parts(ends, " / "),
        suggested_module: join_unique_parts(modules, " / "),
        priority: best_priority,
        dispatch_mode,
        assignee_user_id,
        assignee_name,
        assignee_open_id,
    };

    let mut out = Vec::with_capacity(items.len() - idxs.len() + 1);
    for (idx, it) in items.iter().enumerate() {
        if idx == first_idx {
            out.push(merged.clone());
        } else if !idxs.contains(&idx) {
            out.push(it.clone());
        }
    }
    Ok(out)
}

/// 按统一前缀重排条目编号（如 `REQ-01`、`REQ-02`）。
pub fn renumber_draft_items(items: &mut [RequirementDraftItem], prefix: &str) {
    let p = prefix.trim();
    let p = if p.is_empty() { "REQ" } else { p };
    for (idx, item) in items.iter_mut().enumerate() {
        item.code = format!("{p}-{:02}", idx + 1);
    }
}

/// 组装面向协作胶囊正文与多维表描述字段的结构化 Markdown（仅含确认后的结构化条目，不含整篇原文）。
pub fn format_requirement_body(
    item: &RequirementDraftItem,
    batch_title: &str,
    source_title: &str,
    source_url: Option<&str>,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("- 需求编号：{}", item.code.trim()));
    if !batch_title.trim().is_empty() {
        lines.push(format!("- 拆解批次：{}", batch_title.trim()));
    }
    if !source_title.trim().is_empty() {
        lines.push(format!("- 来源文档：{}", source_title.trim()));
    }
    if let Some(u) = source_url.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("- 原文链接：{u}"));
    }
    let mut routing = Vec::new();
    if !item.suggested_end.trim().is_empty() {
        routing.push(format!("建议端：{}", item.suggested_end.trim()));
    }
    if !item.suggested_module.trim().is_empty() {
        routing.push(format!("建议模块：{}", item.suggested_module.trim()));
    }
    let prio = normalize_priority(&item.priority);
    routing.push(format!("优先级：{prio}"));
    lines.push(format!("- 归属建议：{}", routing.join(" · ")));

    if !item.description.trim().is_empty() {
        lines.push(String::new());
        lines.push("### 需求说明".into());
        lines.push(item.description.trim().to_string());
    }

    let criteria: Vec<&str> = item
        .acceptance_criteria
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if !criteria.is_empty() {
        lines.push(String::new());
        lines.push("### 验收标准".into());
        for c in criteria {
            lines.push(format!("- [ ] {c}"));
        }
    }

    if !item.source_quote.trim().is_empty() || item.source_anchor.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        lines.push(String::new());
        lines.push("### 原文溯源".into());
        if let Some(a) = item.source_anchor.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            lines.push(format!("- 定位：{a}"));
        }
        if !item.source_quote.trim().is_empty() {
            for qline in item.source_quote.trim().lines() {
                lines.push(format!("> {qline}"));
            }
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(code: &str, title: &str, prio: &str, end: &str, module: &str) -> RequirementDraftItem {
        RequirementDraftItem {
            code: code.into(),
            title: title.into(),
            description: format!("{title}详情"),
            acceptance_criteria: vec![format!("{title}验收A"), "公共验收".into()],
            source_quote: format!("原文摘录-{code}"),
            source_anchor: Some(format!("§{code}")),
            suggested_end: end.into(),
            suggested_module: module.into(),
            priority: prio.into(),
            dispatch_mode: RequirementDispatchMode::Pool,
            assignee_user_id: None,
            assignee_name: None,
            assignee_open_id: None,
        }
    }

    #[test]
    fn merge_draft_items_unions_criteria_quotes_ends_and_keeps_highest_priority() {
        let mut items = vec![
            sample("REQ-01", "登录验证码", "P2", "后端", "auth"),
            sample("REQ-02", "登录风控限流", "P0", "后端 / 桌面端", "auth / rate-limit"),
            sample("REQ-03", "个人资料编辑", "P1", "桌面端", "profile"),
        ];
        items[1].dispatch_mode = RequirementDispatchMode::Directed;
        items[1].assignee_user_id = Some("u_alice".into());
        items[1].assignee_name = Some("爱丽丝".into());

        let merged = merge_draft_items(&items, &[1, 0]).unwrap();
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].code, "REQ-01");
        assert_eq!(merged[0].title, "登录验证码 + 登录风控限流");
        assert_eq!(merged[0].priority, "P0");
        assert_eq!(merged[0].suggested_end, "后端 / 桌面端");
        assert_eq!(merged[0].suggested_module, "auth / rate-limit");
        assert_eq!(
            merged[0].acceptance_criteria,
            vec!["登录验证码验收A", "公共验收", "登录风控限流验收A"]
        );
        assert!(merged[0].source_quote.contains("原文摘录-REQ-01"));
        assert!(merged[0].source_quote.contains("原文摘录-REQ-02"));
        assert_eq!(merged[0].dispatch_mode, RequirementDispatchMode::Directed);
        assert_eq!(merged[0].assignee_user_id.as_deref(), Some("u_alice"));
        assert_eq!(merged[1].code, "REQ-03");
    }

    #[test]
    fn merge_rejects_fewer_than_two_or_out_of_bounds() {
        let items = vec![sample("REQ-01", "A", "P1", "后端", "m1")];
        assert!(merge_draft_items(&items, &[0]).is_err());
        assert!(merge_draft_items(&items, &[0, 0]).is_err());
        assert!(merge_draft_items(&items, &[0, 5]).is_err());
    }

    #[test]
    fn renumber_and_format_body_include_all_standard_fields() {
        let mut items = vec![
            sample("X1", "A", "P1", "桌面端", "FeishuPage"),
            sample("X9", "B", "P0", "Hub", "feishu_sync"),
        ];
        renumber_draft_items(&mut items, "REQ");
        assert_eq!(items[0].code, "REQ-01");
        assert_eq!(items[1].code, "REQ-02");

        let body = format_requirement_body(
            &items[0],
            "一期需求拆解",
            "产品PRD.md",
            Some("https://acme.feishu.cn/docx/Doc123"),
        );
        assert!(body.contains("需求编号：REQ-01"));
        assert!(body.contains("建议端：桌面端"));
        assert!(body.contains("建议模块：FeishuPage"));
        assert!(body.contains("- [ ] A验收A"));
        assert!(body.contains("> 原文摘录-X1"));
        assert!(body.contains("https://acme.feishu.cn/docx/Doc123"));
    }
}
