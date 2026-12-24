//! 需求流程②：任务需求关联、验收标准、偏离检测报告与策略领域模型。
//!
//! - [`TaskRequirementSpec`]：任务关联的需求条目、验收标准列表、允许/禁止改动路径与基线文档哈希；
//! - [`DriftReport`]：单次提交前/合并前/手动偏离检测的完整结构化报告（确定性检查 + AI 只读 Diff 审计）；
//! - [`DriftEnforcement`]：偏离处理策略（默认 `warn_confirm` 提示确认不静默放行；管理员可设为 `block` 强制阻断）。

use serde::{Deserialize, Serialize};

/// 偏离策略：默认提示确认（不静默放行也不硬阻断）；管理员可设为强制阻断。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DriftEnforcement {
    #[default]
    WarnConfirm,
    Block,
}

impl DriftEnforcement {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::WarnConfirm => "warn_confirm",
            Self::Block => "block",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "block" | "enforce" | "mandatory" | "strict" => Self::Block,
            _ => Self::WarnConfirm,
        }
    }
}

/// 单条验收标准。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AcceptanceCriterion {
    pub id: String,
    pub text: String,
    #[serde(default = "default_true")]
    pub required: bool,
}

fn default_true() -> bool {
    true
}

/// 任务关联的需求条目与验收标准（来源：`breakdown` 需求拆解 / `manual` 手动填写 / `feishu` 飞书需求）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskRequirementSpec {
    pub task_id: String,
    /// `breakdown` | `manual` | `feishu`
    pub source: String,
    /// 需求单号（如 `REQ-102`、`CR-04`）
    pub requirement_id: String,
    pub requirement_title: String,
    #[serde(default)]
    pub requirement_summary: String,
    /// 关联的基线文档相对路径（如 `docs/requirements/req-102.md` 或 `docs/feishu/xxx.md`）
    #[serde(default)]
    pub baseline_doc_path: Option<String>,
    /// 关联时锁定的基线内容 SHA-256 哈希（或飞书 revision_hash）
    #[serde(default)]
    pub baseline_hash: Option<String>,
    /// 关联时的基线摘要快照（便于基线漂移时对比）
    #[serde(default)]
    pub baseline_snapshot: Option<String>,
    /// 关联的飞书条目 ID（若来自飞书需求文档）
    #[serde(default)]
    pub feishu_item_id: Option<String>,
    /// 验收标准列表
    #[serde(default)]
    pub acceptance_criteria: Vec<AcceptanceCriterion>,
    /// 允许改动的路径前缀或 glob（为空表示不限制范围）
    #[serde(default)]
    pub allowed_paths: Vec<String>,
    /// 禁止触碰的路径前缀或 glob
    #[serde(default)]
    pub forbidden_paths: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 新建或更新任务需求关联的输入载荷。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpsertTaskRequirement {
    pub task_id: String,
    #[serde(default = "default_manual_source")]
    pub source: String,
    #[serde(default)]
    pub requirement_id: String,
    #[serde(default)]
    pub requirement_title: String,
    #[serde(default)]
    pub requirement_summary: String,
    #[serde(default)]
    pub baseline_doc_path: Option<String>,
    #[serde(default)]
    pub baseline_hash: Option<String>,
    #[serde(default)]
    pub baseline_snapshot: Option<String>,
    #[serde(default)]
    pub feishu_item_id: Option<String>,
    #[serde(default)]
    pub acceptance_criteria: Vec<AcceptanceCriterion>,
    #[serde(default)]
    pub allowed_paths: Vec<String>,
    #[serde(default)]
    pub forbidden_paths: Vec<String>,
}

fn default_manual_source() -> String {
    "manual".to_string()
}

/// 单个确定性检查结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeterministicCheck {
    /// `requirement_id` | `path_scope` | `baseline_hash`
    pub rule: String,
    pub label: String,
    /// `pass` | `drift` | `warn` | `skipped`
    pub status: String,
    pub message: String,
    #[serde(default)]
    pub evidence: Vec<String>,
}

/// 单条验收标准的 AI 审计判定结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CriterionVerdict {
    pub criterion_id: String,
    pub criterion_text: String,
    /// `compliant`（符合）| `drifted`（偏离）| `inconclusive`（无法判断）
    pub verdict: String,
    pub evidence: String,
    #[serde(default)]
    pub suggestion: Option<String>,
}

/// AI 只读审计 diff 对照验收标准的结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AiAuditResult {
    pub agent: String,
    #[serde(default)]
    pub model: Option<String>,
    /// `completed` | `skipped` | `failed`
    pub status: String,
    pub summary: String,
    #[serde(default)]
    pub items: Vec<CriterionVerdict>,
    #[serde(default)]
    pub extra_scope_findings: Vec<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// 一次完整的偏离检测报告。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DriftReport {
    pub id: String,
    pub task_id: String,
    #[serde(default)]
    pub project_id: Option<String>,
    /// `pre_commit` | `pre_merge` | `manual`
    pub trigger: String,
    #[serde(default)]
    pub requirement_id: Option<String>,
    #[serde(default)]
    pub requirement_title: Option<String>,
    #[serde(default)]
    pub target_branch: Option<String>,
    #[serde(default)]
    pub base_commit: Option<String>,
    #[serde(default)]
    pub head_commit: Option<String>,
    #[serde(default)]
    pub changed_files: Vec<String>,
    #[serde(default)]
    pub deterministic_checks: Vec<DeterministicCheck>,
    #[serde(default)]
    pub ai_audit: Option<AiAuditResult>,
    /// 综合结论：`compliant`（符合）| `drifted`（偏离）| `inconclusive`（无法判断）
    pub overall_status: String,
    /// 生效策略：`warn_confirm` | `block`
    pub enforcement_mode: String,
    /// 用户动作：`pending` | `proceeded_with_ack` | `change_flow_started` | `blocked`
    pub user_action: String,
    #[serde(default)]
    pub user_note: Option<String>,
    /// 已同步写入的知识库演进记录路径（如 `docs/guides/evolution-drift.md`）
    #[serde(default)]
    pub kb_doc_path: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 可供任务关联的需求候选项（来自项目知识库需求拆解文档或飞书需求表）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RequirementCandidate {
    /// `breakdown` | `feishu`
    pub source: String,
    pub requirement_id: String,
    pub title: String,
    pub summary: String,
    #[serde(default)]
    pub doc_path: Option<String>,
    #[serde(default)]
    pub baseline_hash: Option<String>,
    #[serde(default)]
    pub feishu_item_id: Option<String>,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub acceptance_criteria: Vec<AcceptanceCriterion>,
    #[serde(default)]
    pub allowed_paths: Vec<String>,
}

/// 项目当前生效的偏离检测策略及来源说明。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EffectiveDriftPolicy {
    /// `warn_confirm` | `block`
    pub mode: String,
    /// `hub_admin` | `local_setting` | `default`
    pub source: String,
    pub locked_by_admin: bool,
    pub reason: String,
}

/// 归一化需求来源字段。
pub fn normalize_source(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "breakdown" | "decompose" | "kb" | "doc" => "breakdown".to_string(),
        "feishu" => "feishu".to_string(),
        _ => "manual".to_string(),
    }
}

/// 归一化判定状态（兼容中文输出）。
pub fn normalize_verdict(raw: &str) -> &'static str {
    let low = raw.trim().to_ascii_lowercase();
    if low == "compliant"
        || low == "pass"
        || low == "passed"
        || low == "matched"
        || low == "match"
        || low == "ok"
        || raw.contains("符合")
        || raw.contains("通过")
        || raw.contains("一致")
    {
        "compliant"
    } else if low == "drifted"
        || low == "drift"
        || low == "fail"
        || low == "failed"
        || low == "violated"
        || low == "mismatch"
        || raw.contains("偏离")
        || raw.contains("不符合")
        || raw.contains("未满足")
        || raw.contains("违背")
    {
        "drifted"
    } else {
        "inconclusive"
    }
}

/// 清洗并标准化验收标准列表（自动补全 `AC-1` 编号并过滤空行）。
pub fn normalize_criteria(raw: Vec<AcceptanceCriterion>) -> Vec<AcceptanceCriterion> {
    let mut out = Vec::new();
    for item in raw {
        let text = item.text.trim().to_string();
        if text.is_empty() {
            continue;
        }
        let id = item.id.trim().to_string();
        let id = if id.is_empty() {
            format!("AC-{}", out.len() + 1)
        } else {
            id
        };
        out.push(AcceptanceCriterion {
            id,
            text,
            required: item.required,
        });
    }
    out
}

/// 清洗路径规则列表（统一斜杠、去重、防 `..` 穿越）。
pub fn normalize_path_rules(raw: Vec<String>) -> Vec<String> {
    let mut out = Vec::new();
    for item in raw {
        let s = item
            .trim()
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_start_matches('/')
            .to_string();
        if s.is_empty() || s.split('/').any(|seg| seg == "..") {
            continue;
        }
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}
