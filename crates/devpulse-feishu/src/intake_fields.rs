//! 飞书群提单文本字段解析、多维表分组选项语义识别、选项匹配与可扩展字段映射配置。
//!
//! 设计原则：
//! - 统一抽象逻辑字段（`IntakeFieldKey`：分组/版本、优先级、负责人等，先实现分组/版本解析与状态类同步，其余字段映射与解析同理可扩展）；
//! - 绑定飞书源时自动识别分组字段及其选项语义：
//!   - **版本类**（如 `v1.0` / `v1.1` / `1.2`）：按提单文本中的版本标记保守解析并写入；
//!   - **状态类**（如 `待实现` / `开发中` / `已实现` / `已通过`）：提单按初始状态映射写入，认领/释放/完成/取消流转时同步更新；
//!   - **识别不确定**（无选项、混合选项、多候选列或业务分类如 `前端/后端`）：绝不乱猜，明示识别结果交由用户在配置页确认；
//! - 严格遵循「解析不确定不乱填」：多版本冲突、疑问/否定语境、URL/路径/协议/运行环境版本、多选项歧义一律留空并在卡片注明；
//! - 单选/多选字段支持按配置自动新建选项或回退留空并在飞书卡片注明。

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::parser::{BitableFieldMeta, BitableSchemaHint, BitableSelectOption};

/// 多维表单选/多选字段找不到对应选项时的处理策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MissingOptionPolicy {
    /// 选项不存在时回退留空，并在飞书卡片注明（默认安全策略）
    #[default]
    FallbackEmpty,
    /// 选项不存在时自动调用飞书接口在目标列创建该选项
    Create,
}

impl MissingOptionPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FallbackEmpty => "fallback_empty",
            Self::Create => "create",
        }
    }
}

/// 分组字段的配置语义模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum GroupSemantic {
    /// 自动识别（识别确定则按对应语义写入；识别不确定绝不乱猜）
    #[default]
    Auto,
    /// 版本/迭代类（按提单文本中的版本标记如 v1.1 匹配写入，未含版本时按默认分组）
    Version,
    /// 状态/阶段类（提单按初始状态映射写入，认领/释放/完成/取消流转时同步更新分组值）
    Status,
    /// 自定义分组类（仅按显式 `分组:` 标签或项目默认分组写入）
    Custom,
}

/// 绑定或探测表格字段时自动识别出的分组选项语义结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetectedGroupSemantic {
    /// 明确识别为版本类
    Version,
    /// 明确识别为状态类
    Status,
    /// 无法唯一确定语义（由用户手动选择，绝不乱猜）
    Uncertain,
}

/// 状态类分组字段在提单及生命周期流转时的阶段 → 选项名映射。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GroupStatusMapping {
    /// 提单创建 / 释放回待认领池（如：待实现、待处理、待认领）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial: Option<String>,
    /// 认领 / 接手处理中（如：进行中、实现中、开发中、处理中）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_progress: Option<String>,
    /// 完成 / 待验收（如：已实现、待验收、已修复、已完成）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<String>,
    /// 取消 / 作废（如：已取消、作废、不予处理）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled: Option<String>,
}

impl GroupStatusMapping {
    pub fn is_empty(&self) -> bool {
        self.initial.is_none()
            && self.in_progress.is_none()
            && self.done.is_none()
            && self.cancelled.is_none()
    }

    pub fn for_stage(&self, stage: &str) -> Option<&str> {
        match stage {
            "create" | "initial" | "release" => self.initial.as_deref(),
            "claim" | "in_progress" => self.in_progress.as_deref(),
            "done" => self.done.as_deref(),
            "cancel" | "cancelled" => self.cancelled.as_deref(),
            _ => None,
        }
    }

    pub fn fill_missing_from(&mut self, other: &Self) {
        if self.initial.is_none() {
            self.initial = other.initial.clone();
        }
        if self.in_progress.is_none() {
            self.in_progress = other.in_progress.clone();
        }
        if self.done.is_none() {
            self.done = other.done.clone();
        }
        if self.cancelled.is_none() {
            self.cancelled = other.cancelled.clone();
        }
    }
}

/// 绑定飞书源或读取表格字段时自动识别出的分组列与选项语义快照（供配置页明示且随时可改）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupFieldDetection {
    /// 识别到的目标分组/版本字段名（多候选冲突或无匹配时为 `None`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_name: Option<String>,
    /// 字段类型（1=文本, 3=单选, 4=多选等）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_type: Option<i64>,
    /// 目标列已有选项列表
    #[serde(default)]
    pub options: Vec<String>,
    /// 识别出的语义结论
    pub semantic: DetectedGroupSemantic,
    /// 可读的识别依据说明（明示给用户）
    pub reason: String,
    /// 状态类识别结果对应的建议阶段映射
    #[serde(default)]
    pub suggested_status_mapping: GroupStatusMapping,
    /// 版本/迭代类识别结果对应的建议默认分组（如列中自带的 `待排期` / `需求池` / `Backlog` 兜底桶）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_default_group: Option<String>,
    /// 表格内候选分组/版本列（识别不确定或多列并存时供用户点选）
    #[serde(default)]
    pub candidate_fields: Vec<String>,
}

/// 可扩展提单逻辑字段键（先落地 Version/分组，Priority / Assignee 解析与映射同理扩展）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntakeFieldKey {
    Version,
    Priority,
    Assignee,
}

impl IntakeFieldKey {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Version => "version",
            Self::Priority => "priority",
            Self::Assignee => "assignee",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Version => "分组/版本",
            Self::Priority => "优先级",
            Self::Assignee => "负责人",
        }
    }
}

/// 项目飞书源的逻辑字段 → 多维表列名映射（留空时按字段语义自动探测）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct IntakeFieldMapping {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
}

impl IntakeFieldMapping {
    pub fn get(&self, key: IntakeFieldKey) -> Option<&str> {
        match key {
            IntakeFieldKey::Version => self.version.as_deref(),
            IntakeFieldKey::Priority => self.priority.as_deref(),
            IntakeFieldKey::Assignee => self.assignee.as_deref(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.version.is_none() && self.priority.is_none() && self.assignee.is_none()
    }
}

/// 项目飞书源提单字段配置（持久化于 `hub_feishu_bindings.intake_config_json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct IntakeFieldConfig {
    /// 提单文本未含版本标记时使用的默认分组/版本（选填）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_group: Option<String>,
    /// 单选/多选字段选项不存在时的策略（默认 `fallback_empty`）
    #[serde(default)]
    pub on_missing_option: MissingOptionPolicy,
    /// 分组字段语义模式（`auto` | `version` | `status` | `custom`）
    #[serde(default)]
    pub group_semantic: GroupSemantic,
    /// 状态类分组字段的阶段映射（提单初始 / 处理中 / 已完成 / 已取消）
    #[serde(default)]
    pub status_mapping: GroupStatusMapping,
    /// 可扩展字段映射（分组/版本、优先级、负责人）
    #[serde(default)]
    pub field_mapping: IntakeFieldMapping,
    /// 绑定或探测表格字段得到的自动识别结果快照（用于配置页明示并允许用户修改）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_group: Option<GroupFieldDetection>,
}

impl IntakeFieldConfig {
    /// 清洗并校验配置项（裁剪空白、拒绝控制字符及超长值）。
    pub fn normalize_and_validate(&mut self) -> Result<(), String> {
        self.default_group = clean_field_text(self.default_group.as_deref(), "默认分组")?;
        self.field_mapping.version = clean_field_text(self.field_mapping.version.as_deref(), "分组/版本字段名")?;
        self.field_mapping.priority = clean_field_text(self.field_mapping.priority.as_deref(), "优先级字段名")?;
        self.field_mapping.assignee = clean_field_text(self.field_mapping.assignee.as_deref(), "负责人字段名")?;
        self.status_mapping.initial = clean_field_text(self.status_mapping.initial.as_deref(), "初始状态分组值")?;
        self.status_mapping.in_progress =
            clean_field_text(self.status_mapping.in_progress.as_deref(), "处理中状态分组值")?;
        self.status_mapping.done = clean_field_text(self.status_mapping.done.as_deref(), "完成状态分组值")?;
        self.status_mapping.cancelled = clean_field_text(self.status_mapping.cancelled.as_deref(), "取消状态分组值")?;
        Ok(())
    }

    pub fn is_default(&self) -> bool {
        self.default_group.is_none()
            && self.on_missing_option == MissingOptionPolicy::FallbackEmpty
            && self.group_semantic == GroupSemantic::Auto
            && self.status_mapping.is_empty()
            && self.field_mapping.is_empty()
            && self.detected_group.is_none()
    }

    /// 用绑定时自动识别出的分组元数据补全未由用户显式指定的配置（识别不确定时绝不乱设语义）。
    pub fn apply_detection(&mut self, detection: GroupFieldDetection) {
        if self.group_semantic == GroupSemantic::Auto {
            match detection.semantic {
                DetectedGroupSemantic::Version => {
                    self.group_semantic = GroupSemantic::Version;
                    if self.field_mapping.version.is_none() {
                        self.field_mapping.version = detection.field_name.clone();
                    }
                    if self.default_group.is_none() {
                        self.default_group = detection.suggested_default_group.clone();
                    }
                }
                DetectedGroupSemantic::Status => {
                    self.group_semantic = GroupSemantic::Status;
                    if self.field_mapping.version.is_none() {
                        self.field_mapping.version = detection.field_name.clone();
                    }
                    self.status_mapping.fill_missing_from(&detection.suggested_status_mapping);
                }
                DetectedGroupSemantic::Uncertain => {
                    // 识别不确定时不猜测语义，保留 Auto 并在配置页明示由用户选
                }
            }
        } else if self.group_semantic == GroupSemantic::Version {
            if self.default_group.is_none() {
                self.default_group = detection.suggested_default_group.clone();
            }
        } else if self.group_semantic == GroupSemantic::Status {
            self.status_mapping.fill_missing_from(&detection.suggested_status_mapping);
        }
        self.detected_group = Some(detection);
    }
}

fn clean_field_text(raw: Option<&str>, label: &str) -> Result<Option<String>, String> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if s.chars().count() > 64 {
        return Err(format!("{label}长度不能超过 64 个字符"));
    }
    if s.chars().any(|c| c.is_control()) {
        return Err(format!("{label}不能包含控制字符"));
    }
    Ok(Some(s.to_string()))
}

/// 从提单文本解析逻辑字段的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedFieldValue {
    /// 唯一确定解析值
    Certain {
        /// 推荐展示/写入文本（如 `v1.1` 或显式分组名）
        display: String,
        /// 规范化比较键（如 `1.1`）
        normalized: String,
        /// 是否来自显式键值对（如 `版本: v1.1` / `分组: xxx`）
        explicit: bool,
    },
    /// 解析存在冲突或不确定性，严禁乱填
    Uncertain {
        candidates: Vec<String>,
        reason: String,
    },
    /// 文本中未包含该字段标记
    Absent,
}

/// 单选/多选字段已有选项匹配结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OptionMatch {
    /// 唯一命中已有选项名
    Matched(String),
    /// 命中多个候选选项，不确定不乱选
    Ambiguous(Vec<String>),
    /// 表格中无对应选项
    NotFound,
}

/// 群提单写入目标分组/版本字段的决策计划。
#[derive(Debug, Clone, PartialEq)]
pub enum VersionFieldPlan {
    /// 可直接写入（文本列或命中已有选项的单选/多选列）
    WriteExisting {
        field_name: String,
        field_value: Value,
        display_value: String,
        /// 展示后缀（例如 `默认` / `初始状态` / None）
        source_tag: Option<String>,
    },
    /// 单选/多选列缺少该选项且配置允许自动新建
    CreateAndWrite {
        field: BitableFieldMeta,
        option_name: String,
        source_tag: Option<String>,
    },
    /// 回退留空并在飞书卡片注明原因
    FallbackEmpty {
        notice: String,
    },
    /// 无版本标记且未配默认分组，或未配置映射且表中无分组/版本列（静默跳过）
    Skip,
}

static FENCED_CODE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)```.*?```").unwrap());
static URL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https?://\S+").unwrap());
static EXPLICIT_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(版本号|迭代版本|目标版本|所属版本|所属分组|版本|分组|version|release|milestone|group)\s*[:：=]\s*([^\s,，。;；\n\r]+)",
    )
    .unwrap()
});
static NATURAL_V_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[vV](\d+\.\d+(?:\.\d+)?(?:-[A-Za-z0-9]+(?:\.[A-Za-z0-9]+)*)?)").unwrap()
});
static SUFFIX_VERSION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"([vV])?(\d+(?:\.\d+){1,2}(?:-[A-Za-z0-9]+(?:\.[A-Za-z0-9]+)*)?|[vV]\d+)\s*版本").unwrap()
});
static PURE_VERSION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[vV]?(\d+(?:\.\d+){1,2}(?:-[A-Za-z0-9]+(?:\.[A-Za-z0-9]+)*)?)$").unwrap()
});
static SINGLE_V_ONLY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[vV](\d+)$").unwrap());
static ITERATION_OPT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:sprint\s*\d+|s\d+|r20\d{2,6}|20\d{2}q[1-4]|迭代\s*\d+|第\s*\d+\s*期)$").unwrap()
});

const GROUP_COL_KEYWORDS: &[&str] = &[
    "分组", "所属分组", "版本", "所属版本", "迭代版本", "目标版本", "修复版本", "发现版本",
    "迭代", "所属迭代", "阶段", "当前阶段", "group", "version", "release", "milestone", "sprint", "iteration", "stage",
];

const STATUS_INITIAL_CANDIDATES: &[&str] = &[
    "待实现", "待开发", "待处理", "待认领", "待修复", "未开始", "待办", "待跟进", "待解决",
    "待确认", "未处理", "未解决", "未实现", "新建", "待排期", "待评审", "需求池",
    "todo", "to do", "open", "pending", "new", "backlog", "unstarted",
];

/// 版本/迭代列中常见的未排期/兜底分桶选项（与 `v1.0`/`v1.1` 共存时属于版本列的默认未排期桶，而非状态流转列）。
const VERSION_BACKLOG_CANDIDATES: &[&str] = &[
    "待排期", "未排期", "待规划", "未规划", "需求池", "backlog", "unscheduled", "triage",
];

const STATUS_IN_PROGRESS_CANDIDATES: &[&str] = &[
    "实现中", "开发中", "进行中", "处理中", "修复中", "跟进中", "研发中", "联调中", "排期中", "测试中",
    "in progress", "in_progress", "doing", "wip", "working", "developing", "fixing",
];

const STATUS_DONE_CANDIDATES: &[&str] = &[
    "已实现", "待验收", "待验证", "已修复", "待测试", "已完成", "已解决", "已提测",
    "已通过", "已验收", "已验证", "已上线", "已发布", "已关闭",
    "implemented", "done", "resolved", "fixed", "completed", "verified", "passed", "approved", "released", "closed",
];

const STATUS_CANCELLED_CANDIDATES: &[&str] = &[
    "已取消", "作废", "已作废", "不予处理", "暂不处理", "无需处理", "已拒绝", "已驳回", "重复", "搁置", "挂起",
    "cancelled", "canceled", "rejected", "wontfix", "won't fix", "duplicate",
];

const TECH_PREFIX_WORDS: &[&str] = &[
    "http", "https", "tls", "ssl", "node", "nodejs", "npm", "pnpm", "yarn", "bun", "python", "py",
    "rust", "rustc", "cargo", "go", "golang", "java", "jdk", "jre", "php", "ruby", "perl", "react",
    "vue", "angular", "next", "nextjs", "nuxt", "vite", "webpack", "babel", "ios", "ipados",
    "android", "macos", "windows", "win", "linux", "ubuntu", "debian", "centos", "alpine", "chrome",
    "chromium", "safari", "firefox", "edge", "mysql", "postgres", "postgresql", "mariadb", "redis",
    "mongo", "mongodb", "nginx", "apache", "docker", "k8s", "kubernetes", "openssl", "curl", "git",
    "sdk", "api", "openapi", "protocol", "oauth", "grpc", "protobuf", "sqlite", "tauri", "electron",
    "codex", "claude", "gpt", "gemini", "swift", "kotlin", "flutter", "dart", "typescript", "ts",
    "javascript", "js", "es", "css", "html", "tls/ssl", "http/1", "http/2",
];

const UNCERTAIN_PLACEHOLDERS: &[&str] = &[
    "待定", "未知", "不确定", "无", "暂无", "待确认", "待定版本", "tbd", "unknown", "none", "null", "n/a", "?", "？",
];

const UNCERTAIN_LEFT_MARKERS: &[&str] = &[
    "不确定是不是", "不确定是否", "不是在", "非", "不是", "除了", "可能是", "可能", "好像是", "好像",
    "大概是", "大概", "也许是", "也许", "疑似", "应该是", "not ", "maybe ",
];

/// 可扩展字段解析统一入口（首批支持 `IntakeFieldKey::Version`，`Priority`/`Assignee` 可按同一契约接入）。
pub fn extract_field_from_text(key: IntakeFieldKey, text: &str) -> ParsedFieldValue {
    match key {
        IntakeFieldKey::Version => parse_version_from_text(text),
        IntakeFieldKey::Priority | IntakeFieldKey::Assignee => ParsedFieldValue::Absent,
    }
}

/// 将疑似版本号字符串规范化为比较键（去前导 `v`/`V` 并小写，如 `V1.1` / `1.1版本` -> `Some("1.1")`）。
pub fn normalize_version_key(raw: &str) -> Option<String> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    s = s.trim_matches(|c| matches!(c, '[' | ']' | '【' | '】' | '(' | ')' | '（' | '）' | '"' | '\'' | '`'));
    if let Some(stripped) = s.strip_suffix("版本").or_else(|| s.strip_suffix('版')) {
        s = stripped.trim();
    }
    if let Some(caps) = PURE_VERSION_RE.captures(s) {
        return Some(caps[1].to_ascii_lowercase());
    }
    if let Some(caps) = SINGLE_V_ONLY_RE.captures(s) {
        return Some(caps[1].to_ascii_lowercase());
    }
    None
}

fn is_version_like_option(name: &str) -> bool {
    let s = name.trim();
    if s.is_empty() {
        return false;
    }
    normalize_version_key(s).is_some()
        || ITERATION_OPT_RE.is_match(s)
        || matches!(parse_version_from_text(s), ParsedFieldValue::Certain { .. })
}

fn is_version_backlog_option(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    VERSION_BACKLOG_CANDIDATES.iter().any(|kw| low == *kw)
}

fn is_status_like_option(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    STATUS_INITIAL_CANDIDATES
        .iter()
        .chain(STATUS_IN_PROGRESS_CANDIDATES.iter())
        .chain(STATUS_DONE_CANDIDATES.iter())
        .chain(STATUS_CANCELLED_CANDIDATES.iter())
        .any(|kw| low == *kw)
}

fn pick_best_status_option(options: &[BitableSelectOption], candidates: &[&str]) -> Option<String> {
    for cand in candidates {
        if let Some(hit) = options
            .iter()
            .find(|o| o.name.trim().eq_ignore_ascii_case(cand))
        {
            return Some(hit.name.clone());
        }
    }
    None
}

/// 从给定字段的选项列表中自动推导状态阶段映射（仅匹配真实存在的选项，绝不凭空编造）。
pub fn infer_status_mapping_from_options(options: &[BitableSelectOption]) -> GroupStatusMapping {
    GroupStatusMapping {
        initial: pick_best_status_option(options, STATUS_INITIAL_CANDIDATES),
        in_progress: pick_best_status_option(options, STATUS_IN_PROGRESS_CANDIDATES),
        done: pick_best_status_option(options, STATUS_DONE_CANDIDATES),
        cancelled: pick_best_status_option(options, STATUS_CANCELLED_CANDIDATES),
    }
}

/// 收集表格中所有疑似分组/版本候选列（排除标题、描述、负责人、提出人、优先级列）。
pub fn find_group_candidate_fields(hint: &BitableSchemaHint) -> Vec<&BitableFieldMeta> {
    let mut out = Vec::new();
    for f in &hint.fields {
        let name = f.field_name.as_str();
        if Some(name) == hint.title_field.as_deref()
            || Some(name) == hint.desc_field.as_deref()
            || Some(name) == hint.priority_field.as_deref()
            || Some(name) == hint.status_field.as_deref()
            || hint.assignee_field.as_ref().is_some_and(|(a, _)| a == name)
            || hint.reporter_field.as_ref().is_some_and(|(r, _)| r == name)
        {
            continue;
        }
        let low = name.to_lowercase();
        if GROUP_COL_KEYWORDS.iter().any(|k| low.contains(k)) {
            out.push(f);
        }
    }
    out
}

/// 自动识别表格的分组字段及其选项语义（版本类 / 状态类 / 不确定）。
/// - 显式传入 `configured_field` 时直接对该列进行选项语义识别；
/// - 未显式指定时，若表格恰有 1 个分组/版本候选列则对其识别；若同时存在多个候选列则判为 `Uncertain` 交由用户选择，绝不乱猜。
pub fn detect_group_field_and_semantic(
    hint: &BitableSchemaHint,
    configured_field: Option<&str>,
) -> GroupFieldDetection {
    let candidates = find_group_candidate_fields(hint);
    let candidate_names: Vec<String> = candidates.iter().map(|f| f.field_name.clone()).collect();

    let target_field = if let Some(cfg) = configured_field.map(str::trim).filter(|s| !s.is_empty()) {
        match hint.find_field(cfg) {
            Some(f) => f,
            None => {
                return GroupFieldDetection {
                    field_name: Some(cfg.to_string()),
                    field_type: None,
                    options: Vec::new(),
                    semantic: DetectedGroupSemantic::Uncertain,
                    reason: format!("未在多维表中找到配置的分组字段「{cfg}」，请核对列名或手动选择"),
                    suggested_status_mapping: GroupStatusMapping::default(),
                    suggested_default_group: None,
                    candidate_fields: candidate_names,
                };
            }
        }
    } else if candidates.len() == 1 {
        candidates[0]
    } else if candidates.len() > 1 {
        return GroupFieldDetection {
            field_name: None,
            field_type: None,
            options: Vec::new(),
            semantic: DetectedGroupSemantic::Uncertain,
            reason: format!(
                "多维表同时存在多个候选分组/版本列（{}），无法唯一确定，请手动指定",
                candidate_names.join("、")
            ),
            suggested_status_mapping: GroupStatusMapping::default(),
            suggested_default_group: None,
            candidate_fields: candidate_names,
        };
    } else {
        return GroupFieldDetection {
            field_name: None,
            field_type: None,
            options: Vec::new(),
            semantic: DetectedGroupSemantic::Uncertain,
            reason: "未在多维表中自动探测到分组/版本列，如需自动填充请手动指定字段名".into(),
            suggested_status_mapping: GroupStatusMapping::default(),
            suggested_default_group: None,
            candidate_fields: candidate_names,
        };
    };

    classify_field_semantic(target_field, candidate_names)
}

/// 针对已选定的单个多维表列，按其选项内容保守判定语义（版本类 / 状态类 / 不确定）。
pub fn classify_field_semantic(field: &BitableFieldMeta, candidate_fields: Vec<String>) -> GroupFieldDetection {
    let opt_names: Vec<String> = field.options.iter().map(|o| o.name.clone()).collect();
    let low_name = field.field_name.to_lowercase();

    // 文本列没有选项集合：仅当列名明确含「版本/version/release」时识别为版本类，其余不猜
    if field.field_type == 1 {
        if ["版本", "version", "release"].iter().any(|k| low_name.contains(k)) {
            return GroupFieldDetection {
                field_name: Some(field.field_name.clone()),
                field_type: Some(field.field_type),
                options: Vec::new(),
                semantic: DetectedGroupSemantic::Version,
                reason: format!("「{}」为文本列且列名明确指向版本，按提单文本版本标记填充", field.field_name),
                suggested_status_mapping: GroupStatusMapping::default(),
                suggested_default_group: None,
                candidate_fields,
            };
        }
        return GroupFieldDetection {
            field_name: Some(field.field_name.clone()),
            field_type: Some(field.field_type),
            options: Vec::new(),
            semantic: DetectedGroupSemantic::Uncertain,
            reason: format!("「{}」为文本列且无固定选项，无法自动区分版本类或状态类，请手动选择语义", field.field_name),
            suggested_status_mapping: GroupStatusMapping::default(),
            suggested_default_group: None,
            candidate_fields,
        };
    }

    if field.field_type != 3 && field.field_type != 4 {
        return GroupFieldDetection {
            field_name: Some(field.field_name.clone()),
            field_type: Some(field.field_type),
            options: opt_names,
            semantic: DetectedGroupSemantic::Uncertain,
            reason: format!("「{}」字段类型（type={}）不支持作为分组选项自动写入，请另选列", field.field_name, field.field_type),
            suggested_status_mapping: GroupStatusMapping::default(),
            suggested_default_group: None,
            candidate_fields,
        };
    }

    if field.options.is_empty() {
        return GroupFieldDetection {
            field_name: Some(field.field_name.clone()),
            field_type: Some(field.field_type),
            options: Vec::new(),
            semantic: DetectedGroupSemantic::Uncertain,
            reason: format!("「{}」列暂无预设选项，无法自动区分版本类或状态类，请手动选择", field.field_name),
            suggested_status_mapping: GroupStatusMapping::default(),
            suggested_default_group: None,
            candidate_fields,
        };
    }

    let total = field.options.len();
    let mut ver_hits = Vec::new();
    let mut backlog_hits = Vec::new();
    let mut workflow_status_hits = Vec::new();
    let mut status_hits = Vec::new();
    for o in &field.options {
        let is_backlog = is_version_backlog_option(&o.name);
        let is_st = is_status_like_option(&o.name);
        let is_ver = !is_st && is_version_like_option(&o.name);
        if is_st {
            status_hits.push(o.name.clone());
            if is_backlog {
                backlog_hits.push(o.name.clone());
            } else {
                workflow_status_hits.push(o.name.clone());
            }
        } else if is_ver {
            ver_hits.push(o.name.clone());
        }
    }

    // 1. 明确状态类：无版本类选项，且命中 >=2 个状态词（或单选项即状态词）并占全部选项 >=50%
    if ver_hits.is_empty() && ((status_hits.len() >= 2 && status_hits.len() * 2 >= total) || (total == 1 && status_hits.len() == 1)) {
        let suggested = infer_status_mapping_from_options(&field.options);
        let preview = status_hits.iter().take(4).cloned().collect::<Vec<_>>().join("、");
        return GroupFieldDetection {
            field_name: Some(field.field_name.clone()),
            field_type: Some(field.field_type),
            options: opt_names,
            semantic: DetectedGroupSemantic::Status,
            reason: format!(
                "已识别「{}」为状态类分组（选项含：{preview}），提单将按初始状态映射填充并在流转时同步更新",
                field.field_name
            ),
            suggested_status_mapping: suggested,
            suggested_default_group: None,
            candidate_fields,
        };
    }

    // 2. 明确版本/迭代类：无工作流状态类选项（允许搭配 `待排期`/`未排期`/`需求池`/`Backlog` 等未排期兜底桶），
    //    且版本选项 >=1，版本+兜底桶合计占全部选项 >=50%
    if workflow_status_hits.is_empty()
        && !ver_hits.is_empty()
        && (ver_hits.len() + backlog_hits.len()) * 2 >= total
    {
        let suggested_default = pick_best_status_option(&field.options, VERSION_BACKLOG_CANDIDATES);
        let preview = ver_hits.iter().take(4).cloned().collect::<Vec<_>>().join("、");
        let reason = match suggested_default.as_deref() {
            Some(def) => format!(
                "已识别「{}」为版本/迭代类分组（选项含：{preview}，未指明版本时默认填入「{def}」）",
                field.field_name
            ),
            None => format!(
                "已识别「{}」为版本类分组（选项含：{preview}），提单将按文本版本标记自动匹配填充",
                field.field_name
            ),
        };
        return GroupFieldDetection {
            field_name: Some(field.field_name.clone()),
            field_type: Some(field.field_type),
            options: opt_names,
            semantic: DetectedGroupSemantic::Version,
            reason,
            suggested_status_mapping: GroupStatusMapping::default(),
            suggested_default_group: suggested_default,
            candidate_fields,
        };
    }

    // 3. 混合或未知选项 -> 识别不确定，交由用户手动选择，绝不乱猜
    let reason = if !ver_hits.is_empty() && !workflow_status_hits.is_empty() {
        format!(
            "「{}」同时包含版本类（{}）与状态类（{}）选项，无法自动确定语义，请手动选择",
            field.field_name,
            ver_hits.iter().take(2).cloned().collect::<Vec<_>>().join("、"),
            workflow_status_hits.iter().take(2).cloned().collect::<Vec<_>>().join("、"),
        )
    } else {
        let preview = opt_names.iter().take(4).cloned().collect::<Vec<_>>().join("、");
        format!(
            "「{}」选项（{preview}）无法确定为版本类或状态类，请在配置页手动选择语义或默认分组",
            field.field_name
        )
    };

    GroupFieldDetection {
        field_name: Some(field.field_name.clone()),
        field_type: Some(field.field_type),
        options: opt_names,
        semantic: DetectedGroupSemantic::Uncertain,
        reason,
        suggested_status_mapping: infer_status_mapping_from_options(&field.options),
        suggested_default_group: None,
        candidate_fields,
    }
}

/// 从飞书提单文本中保守解析版本/分组标记；出现多版本冲突、疑问/否定语境或非业务版本时绝不乱填。
pub fn parse_version_from_text(text: &str) -> ParsedFieldValue {
    let cleaned = strip_noise_segments(text);
    if cleaned.trim().is_empty() {
        return ParsedFieldValue::Absent;
    }

    // 1. 优先识别显式键值标签（如 `版本: v1.1` / `分组：支付一期`）
    let mut explicit_vals: Vec<(String, String)> = Vec::new();
    let mut explicit_uncertain_reason: Option<String> = None;
    for caps in EXPLICIT_TAG_RE.captures_iter(&cleaned) {
        let full = caps.get(0).unwrap();
        let key_raw = caps.get(1).unwrap().as_str();
        // 英文键要求左侧非 ASCII 字母/数字/下划线，避免误命中 subversion: / subgroup:
        if key_raw.is_ascii()
            && let Some(prev) = cleaned[..full.start()].chars().next_back()
            && (prev.is_ascii_alphanumeric() || prev == '_' || prev == '-')
        {
            continue;
        }
        let val_raw = caps
            .get(2)
            .unwrap()
            .as_str()
            .trim_matches(|c| matches!(c, '[' | ']' | '【' | '】' | '(' | ')' | '（' | '）' | '"' | '\'' | '`'))
            .trim_end_matches(|c| matches!(c, ',' | '，' | '。' | ';' | '；' | '!' | '！'));
        if val_raw.is_empty() {
            continue;
        }
        let low = val_raw.to_ascii_lowercase();
        if UNCERTAIN_PLACEHOLDERS.iter().any(|p| low == *p)
            || val_raw.contains('?')
            || val_raw.contains('？')
        {
            explicit_uncertain_reason = Some(format!("显式标记「{key_raw}」为待定/疑问值（{val_raw}）"));
            continue;
        }
        if has_multi_value_separator(val_raw) {
            explicit_uncertain_reason = Some(format!("显式标记「{key_raw}」包含多个候选（{val_raw}）"));
            continue;
        }
        let is_group_key = matches!(key_raw.to_ascii_lowercase().as_str(), "分组" | "所属分组" | "group");
        let (display, normalized) = if let Some(ver) = normalize_version_key(val_raw) {
            let disp = if val_raw.starts_with(['v', 'V']) {
                val_raw.to_string()
            } else {
                format!("v{ver}")
            };
            (disp, ver)
        } else if is_group_key && val_raw.chars().count() <= 32 {
            (val_raw.to_string(), val_raw.to_ascii_lowercase())
        } else if val_raw.chars().count() <= 32 && val_raw.chars().any(|c| c.is_ascii_digit()) {
            (val_raw.to_string(), val_raw.to_ascii_lowercase())
        } else {
            explicit_uncertain_reason = Some(format!("显式标记「{key_raw}: {val_raw}」格式不明确"));
            continue;
        };

        if !explicit_vals.iter().any(|(_, norm)| norm == &normalized) {
            explicit_vals.push((display, normalized));
        }
    }

    if let Some(reason) = explicit_uncertain_reason {
        let candidates = explicit_vals.into_iter().map(|(d, _)| d).collect();
        return ParsedFieldValue::Uncertain { candidates, reason };
    }
    if explicit_vals.len() == 1 {
        let (display, normalized) = explicit_vals.into_iter().next().unwrap();
        return ParsedFieldValue::Certain {
            display,
            normalized,
            explicit: true,
        };
    }
    if explicit_vals.len() > 1 {
        let candidates: Vec<String> = explicit_vals.into_iter().map(|(d, _)| d).collect();
        return ParsedFieldValue::Uncertain {
            reason: format!("检测到多个不同的显式版本/分组标记（{}）", candidates.join("、")),
            candidates,
        };
    }

    // 2. 扫描自然文本中的独立版本标记
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut candidates: Vec<(String, String)> = Vec::new();
    let mut uncertain_hits: Vec<String> = Vec::new();

    for caps in NATURAL_V_RE.captures_iter(&cleaned) {
        let m = caps.get(0).unwrap();
        if !has_clean_version_boundaries(&cleaned, m.start(), m.end()) {
            continue;
        }
        if preceded_by_tech_word(&cleaned, m.start()) {
            continue;
        }
        let ver = caps[1].to_ascii_lowercase();
        let display = format!("v{ver}");
        spans.push((m.start(), m.end()));
        if has_uncertain_context(&cleaned, m.start(), m.end()) {
            if !uncertain_hits.contains(&display) {
                uncertain_hits.push(display);
            }
            continue;
        }
        if !candidates.iter().any(|(_, norm)| norm == &ver) {
            candidates.push((display, ver));
        }
    }

    for caps in SUFFIX_VERSION_RE.captures_iter(&cleaned) {
        let m = caps.get(0).unwrap();
        if spans.iter().any(|&(s, e)| m.start() < e && s < m.end()) {
            continue;
        }
        if !has_clean_left_boundary(&cleaned, m.start()) {
            continue;
        }
        if preceded_by_tech_word(&cleaned, m.start()) {
            continue;
        }
        let raw_num = caps[2].trim_start_matches(['v', 'V']).to_ascii_lowercase();
        let display = format!("v{raw_num}");
        if has_uncertain_context(&cleaned, m.start(), m.end()) {
            if !uncertain_hits.contains(&display) {
                uncertain_hits.push(display);
            }
            continue;
        }
        if !candidates.iter().any(|(_, norm)| norm == &raw_num) {
            candidates.push((display, raw_num));
        }
    }

    if !uncertain_hits.is_empty() {
        let mut all = uncertain_hits;
        for (d, _) in candidates {
            if !all.contains(&d) {
                all.push(d);
            }
        }
        return ParsedFieldValue::Uncertain {
            reason: format!("版本标记处于疑问或否定语境（{}）", all.join("、")),
            candidates: all,
        };
    }

    match candidates.len() {
        0 => ParsedFieldValue::Absent,
        1 => {
            let (display, normalized) = candidates.into_iter().next().unwrap();
            ParsedFieldValue::Certain {
                display,
                normalized,
                explicit: false,
            }
        }
        _ => {
            let list: Vec<String> = candidates.into_iter().map(|(d, _)| d).collect();
            ParsedFieldValue::Uncertain {
                reason: format!("文本中出现多个不同版本标记（{}）", list.join("、")),
                candidates: list,
            }
        }
    }
}

fn strip_noise_segments(text: &str) -> String {
    let without_code = FENCED_CODE_RE.replace_all(text, " ");
    URL_RE.replace_all(&without_code, " ").into_owned()
}

fn has_multi_value_separator(val: &str) -> bool {
    if val.contains('/') || val.contains('~') || val.contains('、') || val.contains("->") || val.contains('→') {
        return true;
    }
    if val.contains('或') || val.contains('和') || val.contains('到') || val.contains('至') {
        return true;
    }
    if let Some((left, right)) = val.split_once('-')
        && normalize_version_key(left).is_some()
        && normalize_version_key(right).is_some()
    {
        return true;
    }
    false
}

fn has_clean_left_boundary(text: &str, start: usize) -> bool {
    let Some(prev) = text[..start].chars().next_back() else {
        return true;
    };
    !(prev.is_ascii_alphanumeric() || matches!(prev, '/' | '.' | '_' | '-' | '\\' | ':'))
}

fn has_clean_version_boundaries(text: &str, start: usize, end: usize) -> bool {
    if !has_clean_left_boundary(text, start) {
        return false;
    }
    if let Some(next) = text[end..].chars().next()
        && (next.is_ascii_alphanumeric() || matches!(next, '/' | '.' | '_' | '\\'))
    {
        return false;
    }
    true
}

fn preceded_by_tech_word(text: &str, start: usize) -> bool {
    let left = text[..start].trim_end();
    if left.is_empty() {
        return false;
    }
    let gap = &text[left.len()..start];
    if gap.contains('\n') || gap.contains('\r') {
        return false;
    }
    let word: String = left
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '/'))
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    if word.is_empty() {
        return false;
    }
    let low = word.to_ascii_lowercase();
    TECH_PREFIX_WORDS.iter().any(|w| *w == low)
}

fn has_uncertain_context(text: &str, start: usize, end: usize) -> bool {
    let right = text[end..].trim_start();
    if right.starts_with('?') || right.starts_with('？') {
        return true;
    }
    let after_close = right.trim_start_matches(|c| matches!(c, ']' | '】' | ')' | '）'));
    if after_close.starts_with('?') || after_close.starts_with('？') {
        return true;
    }
    let left = text[..start]
        .trim_end()
        .trim_end_matches(|c| matches!(c, '[' | '【' | '(' | '（'))
        .trim_end();
    let left_low = left.to_ascii_lowercase();
    UNCERTAIN_LEFT_MARKERS
        .iter()
        .any(|m| left.ends_with(m) || left_low.ends_with(m))
}

/// 按严格唯一匹配规则将目标值匹配到多维表单选/多选字段既有选项（出现多个模糊候选时返回 `Ambiguous`，绝不乱选）。
pub fn match_select_option(options: &[BitableSelectOption], target: &str) -> OptionMatch {
    let t = target.trim();
    if t.is_empty() || options.is_empty() {
        return OptionMatch::NotFound;
    }

    if let Some(opt) = options.iter().find(|o| o.name.trim() == t) {
        return OptionMatch::Matched(opt.name.clone());
    }

    let ci_hits: Vec<String> = options
        .iter()
        .filter(|o| o.name.trim().eq_ignore_ascii_case(t))
        .map(|o| o.name.clone())
        .collect();
    if ci_hits.len() == 1 {
        return OptionMatch::Matched(ci_hits.into_iter().next().unwrap());
    }
    if ci_hits.len() > 1 {
        return OptionMatch::Ambiguous(ci_hits);
    }

    if let Some(target_ver) = normalize_version_key(t) {
        let norm_hits: Vec<String> = options
            .iter()
            .filter(|o| normalize_version_key(&o.name).as_deref() == Some(target_ver.as_str()))
            .map(|o| o.name.clone())
            .collect();
        if norm_hits.len() == 1 {
            return OptionMatch::Matched(norm_hits.into_iter().next().unwrap());
        }
        if norm_hits.len() > 1 {
            return OptionMatch::Ambiguous(norm_hits);
        }

        let mut embedded_hits = Vec::new();
        let mut seen = HashSet::new();
        for o in options {
            if let ParsedFieldValue::Certain { normalized, .. } = parse_version_from_text(&o.name)
                && normalized == target_ver
                && seen.insert(o.name.clone())
            {
                embedded_hits.push(o.name.clone());
            }
        }
        if embedded_hits.len() == 1 {
            return OptionMatch::Matched(embedded_hits.into_iter().next().unwrap());
        }
        if embedded_hits.len() > 1 {
            return OptionMatch::Ambiguous(embedded_hits);
        }
    }

    OptionMatch::NotFound
}

/// 按多维表字段类型构造写入载荷（支持 1=文本、3=单选、4=多选）。
pub fn build_bitable_field_value(field_type: i64, value: &str) -> Option<Value> {
    match field_type {
        1 | 3 => Some(json!(value)),
        4 => Some(json!([value])),
        _ => None,
    }
}

fn plan_value_for_field(
    field: &BitableFieldMeta,
    candidate_value: String,
    source_label: &str,
    source_tag: Option<String>,
    on_missing_option: MissingOptionPolicy,
) -> VersionFieldPlan {
    match field.field_type {
        1 => VersionFieldPlan::WriteExisting {
            field_name: field.field_name.clone(),
            field_value: json!(candidate_value),
            display_value: candidate_value,
            source_tag,
        },
        3 | 4 => match match_select_option(&field.options, &candidate_value) {
            OptionMatch::Matched(opt_name) => {
                let field_value = build_bitable_field_value(field.field_type, &opt_name).unwrap();
                VersionFieldPlan::WriteExisting {
                    field_name: field.field_name.clone(),
                    field_value,
                    display_value: opt_name,
                    source_tag,
                }
            }
            OptionMatch::Ambiguous(matches) => VersionFieldPlan::FallbackEmpty {
                notice: format!(
                    "{source_label}「{candidate_value}」在「{}」列匹配到多个选项（{}），已留空请人工确认",
                    field.field_name,
                    matches.join(" / ")
                ),
            },
            OptionMatch::NotFound => match on_missing_option {
                MissingOptionPolicy::Create if !field.field_id.is_empty() => VersionFieldPlan::CreateAndWrite {
                    field: field.clone(),
                    option_name: candidate_value,
                    source_tag,
                },
                MissingOptionPolicy::Create => VersionFieldPlan::FallbackEmpty {
                    notice: format!(
                        "{source_label}「{candidate_value}」在「{}」列无对应选项且缺少字段 ID，无法自动创建，已留空",
                        field.field_name
                    ),
                },
                MissingOptionPolicy::FallbackEmpty => VersionFieldPlan::FallbackEmpty {
                    notice: format!(
                        "{source_label}「{candidate_value}」在「{}」列中无对应选项，已留空",
                        field.field_name
                    ),
                },
            },
        },
        other => VersionFieldPlan::FallbackEmpty {
            notice: format!(
                "「{}」列字段类型（type={other}）不支持自动写入分组，已留空",
                field.field_name
            ),
        },
    }
}

/// 综合「提单文本解析 + 项目飞书源配置 + 分组语义识别 + 多维表实时字段定义」产出分组/版本列的写入决策。
///
/// - 版本类：按提单文本版本标记匹配写入（不确定不乱填），文本无版本标记时回退默认分组；
/// - 状态类：按提单初始状态映射写入（如 `待实现`），不把文本版本号错写入状态列；
/// - 自定义分组类：仅按显式 `分组:` 标签或默认分组写入；
/// - 自动识别不确定：绝不乱猜，留空并在卡片注明交由用户在配置页确认。
pub fn plan_version_field_write(
    hint: &BitableSchemaHint,
    config: &IntakeFieldConfig,
    text: &str,
) -> VersionFieldPlan {
    let detection = detect_group_field_and_semantic(hint, config.field_mapping.version.as_deref());

    // 解析目标列：显式字段映射优先；配置了不存在的列名时不静默写错列
    let explicit_col = config.field_mapping.version.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let resolved_field: Option<&BitableFieldMeta> = if let Some(col_name) = explicit_col {
        match hint.find_field(col_name) {
            Some(f) => Some(f),
            None => {
                return VersionFieldPlan::FallbackEmpty {
                    notice: format!("未找到配置的分组/版本字段「{col_name}」，分组已留空"),
                };
            }
        }
    } else if let Some(ref det_name) = detection.field_name {
        hint.find_field(det_name)
    } else {
        None
    };

    // 决定本次生效的分组语义
    let effective_semantic = match config.group_semantic {
        GroupSemantic::Version => Some(GroupSemantic::Version),
        GroupSemantic::Status => Some(GroupSemantic::Status),
        GroupSemantic::Custom => Some(GroupSemantic::Custom),
        GroupSemantic::Auto => match detection.semantic {
            DetectedGroupSemantic::Version => Some(GroupSemantic::Version),
            DetectedGroupSemantic::Status => Some(GroupSemantic::Status),
            DetectedGroupSemantic::Uncertain => None,
        },
    };

    match effective_semantic {
        Some(GroupSemantic::Status) => {
            let Some(field) = resolved_field else {
                return VersionFieldPlan::FallbackEmpty {
                    notice: "分组已配置为状态类，但多维表未找到目标分组字段，已留空".into(),
                };
            };
            let initial_val = config
                .status_mapping
                .initial
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| detection.suggested_status_mapping.initial.clone())
                .or_else(|| {
                    config
                        .default_group
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                });
            let Some(val) = initial_val else {
                return VersionFieldPlan::FallbackEmpty {
                    notice: format!(
                        "「{}」为状态类分组，但未配置或匹配到提单初始状态选项，已留空（可在项目飞书源配置中指定）",
                        field.field_name
                    ),
                };
            };
            plan_value_for_field(
                field,
                val,
                "初始状态",
                Some("初始状态".into()),
                config.on_missing_option,
            )
        }
        Some(GroupSemantic::Version) => {
            let parsed = extract_field_from_text(IntakeFieldKey::Version, text);
            let (candidate_value, from_default) = match parsed {
                ParsedFieldValue::Certain { display, .. } => (display, false),
                ParsedFieldValue::Uncertain { reason, .. } => {
                    return VersionFieldPlan::FallbackEmpty {
                        notice: format!("{reason}，分组/版本已留空"),
                    };
                }
                ParsedFieldValue::Absent => {
                    let fallback = config
                        .default_group
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| detection.suggested_default_group.clone());
                    match fallback {
                        Some(def) => (def, true),
                        None => return VersionFieldPlan::Skip,
                    }
                }
            };
            let Some(field) = resolved_field else {
                let src = if from_default { "默认分组" } else { "版本" };
                return VersionFieldPlan::FallbackEmpty {
                    notice: format!("识别到{src}「{candidate_value}」，但多维表未找到分组/版本字段，已留空"),
                };
            };
            let source_label = if from_default { "默认分组" } else { "版本" };
            let source_tag = from_default.then(|| "默认".to_string());
            plan_value_for_field(
                field,
                candidate_value,
                source_label,
                source_tag,
                config.on_missing_option,
            )
        }
        Some(GroupSemantic::Custom) => {
            let parsed = extract_field_from_text(IntakeFieldKey::Version, text);
            let (candidate_value, from_default) = match parsed {
                ParsedFieldValue::Certain { display, explicit: true, .. } => (display, false),
                ParsedFieldValue::Uncertain { reason, .. } => {
                    return VersionFieldPlan::FallbackEmpty {
                        notice: format!("{reason}，分组已留空"),
                    };
                }
                _ => match config.default_group.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(def) => (def.to_string(), true),
                    None => return VersionFieldPlan::Skip,
                },
            };
            let Some(field) = resolved_field else {
                return VersionFieldPlan::FallbackEmpty {
                    notice: format!("已配置分组「{candidate_value}」，但多维表未找到目标分组字段，已留空"),
                };
            };
            let source_label = if from_default { "默认分组" } else { "分组" };
            let source_tag = from_default.then(|| "默认".to_string());
            plan_value_for_field(
                field,
                candidate_value,
                source_label,
                source_tag,
                config.on_missing_option,
            )
        }
        None | Some(GroupSemantic::Auto) => {
            // Auto 模式下识别不确定：绝不乱猜！
            // 若用户显式设置了默认分组或文本中写了显式 `分组:`，且列已唯一确定，则仍可安全写入；否则留空并提示。
            if let Some(field) = resolved_field {
                let parsed = extract_field_from_text(IntakeFieldKey::Version, text);
                if let ParsedFieldValue::Certain { display, explicit: true, .. } = parsed {
                    return plan_value_for_field(
                        field,
                        display,
                        "分组",
                        None,
                        config.on_missing_option,
                    );
                }
                if let Some(def) = config.default_group.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    if let ParsedFieldValue::Uncertain { reason, .. } = parsed {
                        return VersionFieldPlan::FallbackEmpty {
                            notice: format!("{reason}，分组已留空"),
                        };
                    }
                    return plan_value_for_field(
                        field,
                        def.to_string(),
                        "默认分组",
                        Some("默认".into()),
                        config.on_missing_option,
                    );
                }
                // 存在分组列但语义不确定：明确告知不乱填
                return VersionFieldPlan::FallbackEmpty {
                    notice: format!(
                        "「{}」列选项语义不明确，未自动猜测填充（请在项目飞书源配置中手动指定语义或默认分组）",
                        field.field_name
                    ),
                };
            }
            // 表内有多候选列冲突且未指定列名
            if detection.candidate_fields.len() > 1 {
                return VersionFieldPlan::FallbackEmpty {
                    notice: format!(
                        "表格存在多个候选分组/版本列（{}），未自动猜测填充（请在项目飞书源配置中指定目标列）",
                        detection.candidate_fields.join("、")
                    ),
                };
            }
            VersionFieldPlan::Skip
        }
    }
}

/// 状态流转（`claim` / `release` / `done` / `cancel`）时解析应同步更新的状态类分组字段及值。
///
/// 仅当分组字段为状态类语义且该阶段能唯一匹配到有效目标选项（或文本列）时返回 `Some((field_name, field_value))`；
/// 版本类/自定义类/识别不确定/该阶段无对应选项时返回 `None`（绝不乱改用户分组）。
pub fn resolve_status_group_transition(
    hint: &BitableSchemaHint,
    config: &IntakeFieldConfig,
    stage: &str,
) -> Option<(String, Value)> {
    let detection = detect_group_field_and_semantic(hint, config.field_mapping.version.as_deref());
    let is_status_semantic = match config.group_semantic {
        GroupSemantic::Status => true,
        GroupSemantic::Auto => detection.semantic == DetectedGroupSemantic::Status,
        GroupSemantic::Version | GroupSemantic::Custom => false,
    };
    if !is_status_semantic {
        return None;
    }

    let field = if let Some(cfg) = config.field_mapping.version.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        hint.find_field(cfg)?
    } else {
        detection.field_name.as_deref().and_then(|n| hint.find_field(n))?
    };

    let target = config
        .status_mapping
        .for_stage(stage)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            detection
                .suggested_status_mapping
                .for_stage(stage)
                .map(str::to_string)
        })?;

    match field.field_type {
        1 => Some((field.field_name.clone(), json!(target))),
        3 | 4 => match match_select_option(&field.options, &target) {
            OptionMatch::Matched(opt_name) => {
                build_bitable_field_value(field.field_type, &opt_name).map(|v| (field.field_name.clone(), v))
            }
            OptionMatch::Ambiguous(_) | OptionMatch::NotFound => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_select_field(id: &str, name: &str, ftype: i64, opts: &[&str]) -> Value {
        json!({
            "field_id": id,
            "field_name": name,
            "type": ftype,
            "property": {
                "options": opts.iter().enumerate().map(|(i, o)| json!({"id": format!("opt_{i}"), "name": o, "color": i})).collect::<Vec<_>>()
            }
        })
    }

    #[test]
    fn parses_clear_version_tags_and_explicit_labels() {
        assert_eq!(
            parse_version_from_text("v1.1 登录页按钮错位"),
            ParsedFieldValue::Certain { display: "v1.1".into(), normalized: "1.1".into(), explicit: false }
        );
        assert_eq!(
            parse_version_from_text("【V1.2.3】支付回调偶发超时"),
            ParsedFieldValue::Certain { display: "v1.2.3".into(), normalized: "1.2.3".into(), explicit: false }
        );
        assert_eq!(
            parse_version_from_text("1.1版本 导出表格缺少表头"),
            ParsedFieldValue::Certain { display: "v1.1".into(), normalized: "1.1".into(), explicit: false }
        );
        assert_eq!(
            parse_version_from_text("版本：v2.0-beta.1 修复鉴权，旧版 v1.0 正常"),
            ParsedFieldValue::Certain { display: "v2.0-beta.1".into(), normalized: "2.0-beta.1".into(), explicit: true }
        );
        assert_eq!(
            parse_version_from_text("分组: 支付一期 结算异常"),
            ParsedFieldValue::Certain { display: "支付一期".into(), normalized: "支付一期".into(), explicit: true }
        );
        assert_eq!(
            parse_version_from_text("v1.1 结算页白屏，确认是 V1.1 改动导致"),
            ParsedFieldValue::Certain { display: "v1.1".into(), normalized: "1.1".into(), explicit: false }
        );
    }

    #[test]
    fn rejects_uncertain_ambiguous_and_non_business_version_strings() {
        assert!(matches!(
            parse_version_from_text("v1.0 升级到 v1.1 后登录报错"),
            ParsedFieldValue::Uncertain { .. }
        ));
        assert!(matches!(
            parse_version_from_text("v1.1? 请确认下登录问题"),
            ParsedFieldValue::Uncertain { .. }
        ));
        assert!(matches!(
            parse_version_from_text("可能是 v1.1 的问题"),
            ParsedFieldValue::Uncertain { .. }
        ));
        assert!(matches!(
            parse_version_from_text("不是 v1.1，待确认"),
            ParsedFieldValue::Uncertain { .. }
        ));
        assert!(matches!(
            parse_version_from_text("版本: 待定 按钮样式异常"),
            ParsedFieldValue::Uncertain { .. }
        ));
        assert!(matches!(
            parse_version_from_text("版本: v1.0/v1.1 都需要改"),
            ParsedFieldValue::Uncertain { .. }
        ));

        assert_eq!(
            parse_version_from_text("请求 https://api.acme.com/v1.1/pay 返回 502"),
            ParsedFieldValue::Absent
        );
        assert_eq!(
            parse_version_from_text("Node v18.1 下编译报错，HTTP/1.1 连接断开"),
            ParsedFieldValue::Absent
        );
        assert_eq!(
            parse_version_from_text("日志如下：\n```\ntokio v1.38.0 panicked\n```\n页面白屏"),
            ParsedFieldValue::Absent
        );
        assert_eq!(
            parse_version_from_text("订单金额 1.1 元支付失败"),
            ParsedFieldValue::Absent
        );
        assert_eq!(
            parse_version_from_text("TLSv1.2 握手失败"),
            ParsedFieldValue::Absent
        );
    }

    #[test]
    fn detects_status_version_and_uncertain_group_semantics_without_guessing() {
        // 1. 状态类分组（待实现 / 已实现 / 已通过）
        let status_hint = BitableSchemaHint::from_fields(&[
            json!({"field_id": "f1", "field_name": "标题", "type": 1}),
            mk_select_field("f2", "分组", 3, &["待实现", "已实现", "已通过"]),
        ]);
        let det_st = detect_group_field_and_semantic(&status_hint, None);
        assert_eq!(det_st.field_name.as_deref(), Some("分组"));
        assert_eq!(det_st.semantic, DetectedGroupSemantic::Status);
        assert_eq!(det_st.suggested_status_mapping.initial.as_deref(), Some("待实现"));
        assert_eq!(det_st.suggested_status_mapping.in_progress, None);
        assert_eq!(det_st.suggested_status_mapping.done.as_deref(), Some("已实现"));

        // 2. 版本类分组（v1.0 / 1.1 / v1.2）
        let ver_hint = BitableSchemaHint::from_fields(&[
            json!({"field_id": "f1", "field_name": "标题", "type": 1}),
            mk_select_field("f2", "分组", 3, &["v1.0", "1.1", "v1.2"]),
        ]);
        let det_ver = detect_group_field_and_semantic(&ver_hint, None);
        assert_eq!(det_ver.field_name.as_deref(), Some("分组"));
        assert_eq!(det_ver.semantic, DetectedGroupSemantic::Version);

        // 3. 混合或普通分类 -> Uncertain，绝不乱猜
        let custom_hint = BitableSchemaHint::from_fields(&[
            json!({"field_id": "f1", "field_name": "标题", "type": 1}),
            mk_select_field("f2", "分组", 3, &["前端", "后端", "移动端"]),
        ]);
        let det_custom = detect_group_field_and_semantic(&custom_hint, None);
        assert_eq!(det_custom.semantic, DetectedGroupSemantic::Uncertain);

        let mixed_hint = BitableSchemaHint::from_fields(&[
            json!({"field_id": "f1", "field_name": "标题", "type": 1}),
            mk_select_field("f2", "分组", 3, &["v1.0", "待实现"]),
        ]);
        assert_eq!(
            detect_group_field_and_semantic(&mixed_hint, None).semantic,
            DetectedGroupSemantic::Uncertain
        );

        // 4. 多候选列并存 -> Uncertain，列出 candidate_fields 由用户选
        let multi_col_hint = BitableSchemaHint::from_fields(&[
            json!({"field_id": "f1", "field_name": "标题", "type": 1}),
            mk_select_field("f2", "分组", 3, &["待实现", "已实现"]),
            mk_select_field("f3", "版本", 3, &["v1.0", "v1.1"]),
        ]);
        let det_multi = detect_group_field_and_semantic(&multi_col_hint, None);
        assert_eq!(det_multi.semantic, DetectedGroupSemantic::Uncertain);
        assert_eq!(det_multi.candidate_fields, vec!["分组", "版本"]);
    }

    #[test]
    fn status_group_writes_initial_on_intake_and_updates_on_lifecycle_transitions() {
        let hint = BitableSchemaHint::from_fields(&[
            json!({"field_id": "f1", "field_name": "标题", "type": 1}),
            mk_select_field("f2", "分组", 3, &["待实现", "进行中", "已实现", "已通过", "已取消"]),
        ]);
        let mut cfg = IntakeFieldConfig::default();
        cfg.apply_detection(detect_group_field_and_semantic(&hint, None));
        assert_eq!(cfg.group_semantic, GroupSemantic::Status);
        assert_eq!(cfg.status_mapping.initial.as_deref(), Some("待实现"));
        assert_eq!(cfg.status_mapping.in_progress.as_deref(), Some("进行中"));
        assert_eq!(cfg.status_mapping.done.as_deref(), Some("已实现"));
        assert_eq!(cfg.status_mapping.cancelled.as_deref(), Some("已取消"));

        // 提单即便文本写了 v1.1，状态类分组也应写初始状态「待实现」而不是把 v1.1 塞进状态列
        assert_eq!(
            plan_version_field_write(&hint, &cfg, "v1.1 登录页按钮错位"),
            VersionFieldPlan::WriteExisting {
                field_name: "分组".into(),
                field_value: json!("待实现"),
                display_value: "待实现".into(),
                source_tag: Some("初始状态".into()),
            }
        );

        // 生命周期流转同步更新分组值
        assert_eq!(
            resolve_status_group_transition(&hint, &cfg, "claim"),
            Some(("分组".into(), json!("进行中")))
        );
        assert_eq!(
            resolve_status_group_transition(&hint, &cfg, "release"),
            Some(("分组".into(), json!("待实现")))
        );
        assert_eq!(
            resolve_status_group_transition(&hint, &cfg, "done"),
            Some(("分组".into(), json!("已实现")))
        );
        assert_eq!(
            resolve_status_group_transition(&hint, &cfg, "cancel"),
            Some(("分组".into(), json!("已取消")))
        );

        // 若表仅有 ["待实现", "已实现", "已通过"]（无进行中选项），claim 不乱填，done 准确切到「已实现」
        let minimal_hint = BitableSchemaHint::from_fields(&[
            json!({"field_id": "f1", "field_name": "标题", "type": 1}),
            mk_select_field("f2", "分组", 3, &["待实现", "已实现", "已通过"]),
        ]);
        let mut min_cfg = IntakeFieldConfig::default();
        min_cfg.apply_detection(detect_group_field_and_semantic(&minimal_hint, None));
        assert_eq!(resolve_status_group_transition(&minimal_hint, &min_cfg, "claim"), None);
        assert_eq!(
            resolve_status_group_transition(&minimal_hint, &min_cfg, "done"),
            Some(("分组".into(), json!("已实现")))
        );
        assert_eq!(
            resolve_status_group_transition(&minimal_hint, &min_cfg, "release"),
            Some(("分组".into(), json!("待实现")))
        );
    }

    #[test]
    fn matches_select_options_precisely_and_flags_ambiguity() {
        let opts = vec![
            BitableSelectOption { id: Some("1".into()), name: "V1.0".into(), color: None },
            BitableSelectOption { id: Some("2".into()), name: "1.1".into(), color: None },
            BitableSelectOption { id: Some("3".into()), name: "v1.2 支付迭代".into(), color: None },
            BitableSelectOption { id: Some("4".into()), name: "v2.0 前端".into(), color: None },
            BitableSelectOption { id: Some("5".into()), name: "v2.0 后端".into(), color: None },
        ];
        assert_eq!(match_select_option(&opts, "v1.0"), OptionMatch::Matched("V1.0".into()));
        assert_eq!(match_select_option(&opts, "v1.1"), OptionMatch::Matched("1.1".into()));
        assert_eq!(match_select_option(&opts, "v1.2"), OptionMatch::Matched("v1.2 支付迭代".into()));
        assert_eq!(
            match_select_option(&opts, "v2.0"),
            OptionMatch::Ambiguous(vec!["v2.0 前端".into(), "v2.0 后端".into()])
        );
        assert_eq!(match_select_option(&opts, "v3.0"), OptionMatch::NotFound);
    }

    #[test]
    fn plans_version_write_with_default_group_mapping_and_missing_option_policy() {
        let fields = vec![
            json!({"field_id": "f1", "field_name": "标题", "type": 1}),
            mk_select_field("f2", "迭代分组", 3, &["v1.0", "1.1"]),
        ];
        let hint = BitableSchemaHint::from_fields(&fields);
        assert_eq!(hint.version_field.as_deref(), Some("迭代分组"));

        let cfg = IntakeFieldConfig::default();
        assert_eq!(
            plan_version_field_write(&hint, &cfg, "v1.1 结算页白屏"),
            VersionFieldPlan::WriteExisting {
                field_name: "迭代分组".into(),
                field_value: json!("1.1"),
                display_value: "1.1".into(),
                source_tag: None,
            }
        );

        match plan_version_field_write(&hint, &cfg, "v1.9 新需求") {
            VersionFieldPlan::FallbackEmpty { notice } => {
                assert!(notice.contains("v1.9") && notice.contains("迭代分组") && notice.contains("留空"), "{notice}");
            }
            other => panic!("expected FallbackEmpty, got {other:?}"),
        }

        let cfg_create = IntakeFieldConfig {
            on_missing_option: MissingOptionPolicy::Create,
            ..Default::default()
        };
        assert!(matches!(
            plan_version_field_write(&hint, &cfg_create, "v1.9 新需求"),
            VersionFieldPlan::CreateAndWrite { ref option_name, source_tag: None, .. } if option_name == "v1.9"
        ));

        let cfg_def = IntakeFieldConfig {
            default_group: Some("v1.0".into()),
            ..Default::default()
        };
        assert_eq!(
            plan_version_field_write(&hint, &cfg_def, "结算页白屏"),
            VersionFieldPlan::WriteExisting {
                field_name: "迭代分组".into(),
                field_value: json!("v1.0"),
                display_value: "v1.0".into(),
                source_tag: Some("默认".into()),
            }
        );
        assert!(matches!(
            plan_version_field_write(&hint, &cfg_def, "v1.0 升级到 v1.1 异常"),
            VersionFieldPlan::FallbackEmpty { .. }
        ));

        let cfg_bad_map = IntakeFieldConfig {
            field_mapping: IntakeFieldMapping {
                version: Some("不存在的列".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        match plan_version_field_write(&hint, &cfg_bad_map, "v1.0 问题") {
            VersionFieldPlan::FallbackEmpty { notice } => {
                assert!(notice.contains("不存在的列"), "{notice}");
            }
            other => panic!("expected FallbackEmpty, got {other:?}"),
        }
    }

    #[test]
    fn iteration_version_column_with_backlog_bucket_auto_detects_and_fills_default() {
        // 真实飞书「需求管理」模板：迭代版本含 v1.0 / v1.1 / 待排期，不再误判为语义不明确导致分组为空
        let hint = BitableSchemaHint::from_fields(&[
            json!({"field_id": "f1", "field_name": "需求名称", "type": 1}),
            mk_select_field("f2", "状态", 3, &["待讨论", "待处理", "开发中", "已完成"]),
            mk_select_field("f3", "迭代版本", 3, &["v1.0", "v1.1", "待排期"]),
        ]);
        let det = detect_group_field_and_semantic(&hint, None);
        assert_eq!(det.field_name.as_deref(), Some("迭代版本"));
        assert_eq!(det.semantic, DetectedGroupSemantic::Version);
        assert_eq!(det.suggested_default_group.as_deref(), Some("待排期"));

        // 即使存量绑定仍是默认 Auto + 无手动 default_group，无版本号提单也自动落入「待排期」而非留空
        let auto_cfg = IntakeFieldConfig::default();
        assert_eq!(
            plan_version_field_write(&hint, &auto_cfg, "WIN-FS27 飞书回写验收，仅回复 FS27-OK"),
            VersionFieldPlan::WriteExisting {
                field_name: "迭代版本".into(),
                field_value: json!("待排期"),
                display_value: "待排期".into(),
                source_tag: Some("默认".into()),
            }
        );

        // 文本明确带 v1.1 时精确写入 v1.1
        assert_eq!(
            plan_version_field_write(&hint, &auto_cfg, "v1.1 修复结算按钮"),
            VersionFieldPlan::WriteExisting {
                field_name: "迭代版本".into(),
                field_value: json!("v1.1"),
                display_value: "v1.1".into(),
                source_tag: None,
            }
        );

        // apply_detection 自动把建议默认分组写入配置
        let mut applied = IntakeFieldConfig::default();
        applied.apply_detection(det);
        assert_eq!(applied.group_semantic, GroupSemantic::Version);
        assert_eq!(applied.field_mapping.version.as_deref(), Some("迭代版本"));
        assert_eq!(applied.default_group.as_deref(), Some("待排期"));
    }
}
