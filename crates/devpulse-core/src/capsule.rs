//! 结构化协作胶囊（`#H-xx`）瘦身现场模型、脱敏/安全门禁与 v1→v2 兼容投影。
//!
//! 设计原则（`docs/plan-capsule-slim.md`）：
//! - **带定位与结论，不带可本地复现内容**：默认仅传短结论、代码指针（仓/分支/完整 SHA/≤20 关键文件）、
//!   环境证据与免仓业务/运维摘要；不再默认携带 `recent_commits` 历史串或内联 `diff.summary` 正文。
//! - **容器内版本化与无损迁移**：`version`（兼容别名 `schema_version`）缺省按 v1 读取；
//!   老记录只做读取投影不批量改库；新版保留 `summary`/`environment`/`revision` 别名由同一事实生成。
//! - **安全红线**：禁止带凭据 URL、绝对路径、越界路径、敏感文件正文及任意未知扩展透传；
//!   结果文本剔除偷渡的 diff/日志块；未推送 patch 仅存非授权元数据引用（`patch_attachment`）。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::remote::sanitize_remote;

pub const CAPSULE_CONTEXT_V1: u32 = 1;
pub const CAPSULE_CONTEXT_VERSION: u32 = 2;

pub const MAX_RECENT_COMMITS: usize = 10;
pub const MAX_DIFF_FILES: usize = 100;
pub const MAX_POINTER_FILES: usize = 20;
pub const MAX_DIFF_SUMMARY_CHARS: usize = 16_000;
pub const MAX_PLAN_STEPS: usize = 30;
pub const MAX_GOAL_CHARS: usize = 2_000;
pub const MAX_SUMMARY_CHARS: usize = 4_000;
pub const MAX_CONCLUSION_CHARS: usize = 300;
pub const MAX_FAILURE_CHARS: usize = 600;
pub const MAX_ACCEPTANCE_ITEMS: usize = 5;
pub const MAX_ACCEPTANCE_ITEM_CHARS: usize = 200;
pub const MAX_ENV_EVIDENCES: usize = 8;
pub const MAX_CODE_POINTERS: usize = 6;
pub const MAX_PLUGIN_REFS: usize = 8;
/// 常规单仓 v2 精简现场目标体积上限（2 KiB）。
pub const MAX_SLIM_CONTEXT_BYTES: usize = 2 * 1024;
/// 多仓或含必需验收要点与结构化交接字段时的硬上限（超过拒绝写入，避免静默丢失信息）。
pub const MAX_V2_HARD_CONTEXT_BYTES: usize = 16 * 1024;
/// 单个胶囊最多挂载的加密附件数上限（默认治理策略参考值）。
pub const MAX_CAPSULE_ATTACHMENTS: usize = 16;
/// 可选未推送 patch 附件大小上限（64 KiB）与有效期上限（24 小时）。
pub const MAX_PATCH_ATTACHMENT_BYTES: usize = 64 * 1024;
pub const MAX_PATCH_TTL_HOURS: i64 = 24;

fn default_legacy_version() -> u32 {
    CAPSULE_CONTEXT_V1
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleContext {
    /// 容器内结构版本：缺省或 `1` 为旧版 v1，`2` 为瘦身指针版 v2。
    #[serde(default = "default_legacy_version", alias = "schema_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<CapsuleProject>,
    /// v2：短结论、影响、下一步、验证状态与验收要点（≤300 字）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<CapsuleConclusion>,
    /// v2：按仓一条的精确代码指针（仓/分支/完整 SHA/≤20 关键文件）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub code_pointers: Vec<CapsuleCodePointer>,
    /// v2：按环境一条的真实部署与诊断观测证据（支持跨环境对照）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_evidences: Vec<CapsuleEnvEvidence>,
    /// v2：面向免仓运维/PM/QA 的业务摘要（与指针共享同一事实源）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ops_summary: Option<CapsuleOpsSummary>,
    /// v2 P3：可选未推送 patch 附件指针（仅元数据，不含正文或授权凭据）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch_attachment: Option<CapsulePatchRef>,
    /// v2 第二层：结构化交接四字段（目标/进展/卡点下一步/验收）与类别专项（缺陷复现/决策选项结论）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover: Option<CapsuleHandover>,
    /// v2 第三层：可选补充（已排除方案 / 风险提示）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extras: Option<CapsuleExtras>,
    /// v2 第三层：Hub 加密存储附件元数据引用（不含正文或凭据，按需下载到本地缓存）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<CapsuleAttachmentRef>,
    /// v2 插件轻量外部单据关联指针（`{ slug, ref_id, title, url }`，纳入单仓 ≤2 KiB 配额压缩与脱敏，严禁塞大段日志或本地路径）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugin_refs: Vec<CapsulePluginRef>,
    /// v2 P4：任务结果指针（短结论 + 验证状态 + run_id；原文仅所有者按需读取）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_ref: Option<CapsuleResultRef>,
    /// 兼容旧客户端别名：由同一事实生成的短结论摘要。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// 兼容旧客户端别名：主目标环境标识。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    /// 兼容旧客户端别名：主部署/目标提交版本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// 旧版兼容字段：Git 元信息（v2 默认不再写入 `recent_commits`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<CapsuleGit>,
    /// 旧版兼容字段：文件统计（v2 默认不再写入内联 `summary` Diff 正文）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<CapsuleDiff>,
    /// 旧版兼容字段：任务摘要（v2 默认不再复制长 `last_summary`/`last_prompt`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<CapsuleTask>,
    /// 历史未知扩展字段：仅用于兼容读取旧记录（读取时脱敏），v2 写入端统一剥离禁止透传。
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub legacy_extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleConclusion {
    /// 现象或决定（≤300 字）。
    #[serde(default)]
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_step: Option<String>,
    /// `unverified` | `passed` | `failed` | `skipped`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_note: Option<String>,
    /// 关键验收/复现要点（最多 5 条；缩减体积时禁止静默丢弃）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acceptance: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleFilePointer {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_range: Option<[u32; 2]>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleCodePointer {
    /// 项目内登记标识（脱敏远端或项目名，禁止带凭据 URL 与本机绝对路径）。
    pub repo_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// 目标完整提交 SHA。
    #[serde(default)]
    pub commit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<CapsuleFilePointer>,
    #[serde(default)]
    pub total_files: usize,
    #[serde(default)]
    pub files_truncated: bool,
    /// `Some(true)` 已推送至登记远端；`Some(false)` 仅本机；`None` 未核验。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pushed: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleEnvEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub environment: String,
    /// `pds` | `local` | `mock` | `unknown`
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub observed_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployed_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployed_commit: Option<String>,
    /// `verified` | `unverified` | `mock` | `unknown` | `mismatch`
    #[serde(default)]
    pub evidence_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleOpsSummary {
    #[serde(default)]
    pub service: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impact_scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployed_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployed_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployed_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symptom: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_advice: Option<String>,
    /// 处置/回退建议是否已经过实测验证；`false` 时前端明确标示「未验证建议」。
    #[serde(default)]
    pub advice_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification_steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact_hint: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsulePatchRef {
    pub attachment_id: String,
    pub base_commit: String,
    #[serde(default)]
    pub file_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    pub size_bytes: usize,
    pub sha256: String,
    pub expires_at: i64,
}

/// 第二层：结构化交接四字段（均可留空，留空在详情页显式标注「发起方未写」）与类别专项字段。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleHandover {
    /// 目标
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// 进展
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    /// 卡点与下一步
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker_next: Option<String>,
    /// 验收标准
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<String>,
    /// 类别专项（缺陷）：复现步骤
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repro_steps: Option<String>,
    /// 类别专项（决策）：备选方案与结论
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_options: Option<String>,
}

impl CapsuleHandover {
    pub fn is_empty(&self) -> bool {
        self.goal.is_none()
            && self.progress.is_none()
            && self.blocker_next.is_none()
            && self.acceptance.is_none()
            && self.repro_steps.is_none()
            && self.decision_options.is_none()
    }
}

/// 第三层：可选补充信息（已排除方案与风险提示）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleExtras {
    /// 已排除方案
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ruled_out: Option<String>,
    /// 风险提示
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risks: Option<String>,
}

impl CapsuleExtras {
    pub fn is_empty(&self) -> bool {
        self.ruled_out.is_none() && self.risks.is_none()
    }
}

/// 第三层：Hub 加密对象区附件引用元数据（实际密文存 Hub，支持内容哈希去重与领取缓存）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleAttachmentRef {
    pub id: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: usize,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default)]
    pub compressed: bool,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsulePluginRef {
    pub slug: String,
    pub ref_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleResultRef {
    pub run_id: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub verification_status: String,
    #[serde(default)]
    pub has_full_result: bool,
    #[serde(default = "default_true")]
    pub owner_only: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleProject {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleCommit {
    pub hash: String,
    pub short: String,
    pub author: String,
    pub committed_at: i64,
    pub subject: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleGit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    #[serde(default)]
    pub dirty: bool,
    #[serde(default)]
    pub staged: i64,
    #[serde(default)]
    pub unstaged: i64,
    #[serde(default)]
    pub untracked: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_commits: Vec<CapsuleCommit>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleFile {
    pub path: String,
    /// `A` / `M` / `D` / `R` / `?`
    pub status: String,
    pub additions: i64,
    pub deletions: i64,
    #[serde(default)]
    pub binary: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleDiff {
    pub total_files: usize,
    pub additions: i64,
    pub deletions: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<CapsuleFile>,
    #[serde(default)]
    pub omitted_files: usize,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub has_summary: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_sensitive: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsulePlanStep {
    pub step: String,
    pub status: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleTask {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_mode: Option<String>,
    #[serde(default)]
    pub turns: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plan: Vec<CapsulePlanStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
}

/// 识别可能包含密钥、凭据或环境私密配置的文件路径；采集与 patch 附件扫描一律跳过或拦截。
pub fn is_sensitive_path(path: &str) -> bool {
    let lower = path.replace('\\', "/").to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    if matches!(name, ".env.example" | ".env.sample" | ".env.template" | ".env.dist") {
        return false;
    }
    if name == ".env" || name.starts_with(".env.") || name.ends_with(".env") {
        return true;
    }
    if matches!(
        name,
        ".npmrc"
            | ".netrc"
            | ".pypirc"
            | "auth.json"
            | "credentials.json"
            | "secrets.json"
            | "secrets.yaml"
            | "secrets.yml"
            | "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "id_dsa"
    ) {
        return true;
    }
    if name.starts_with("id_rsa.") || name.starts_with("id_ed25519.") {
        return !name.ends_with(".pub");
    }
    if [".pem", ".key", ".p12", ".pfx", ".jks", ".keystore", ".kdbx", ".secret", ".secrets"]
        .iter()
        .any(|ext| name.ends_with(ext))
    {
        return true;
    }
    false
}

/// 识别锁文件、构建产物与压缩生成物（未推送 patch 附件默认排除）。
pub fn is_generated_or_artifact_path(path: &str) -> bool {
    let norm = path.replace('\\', "/").to_ascii_lowercase();
    let name = norm.rsplit('/').next().unwrap_or(&norm);
    if matches!(
        name,
        "cargo.lock"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "poetry.lock"
            | "go.sum"
            | "composer.lock"
            | "gemfile.lock"
    ) {
        return true;
    }
    if [".min.js", ".min.css", ".map", ".wasm", ".pyc", ".pyo", ".so", ".dylib", ".dll", ".exe"]
        .iter()
        .any(|ext| name.ends_with(ext))
    {
        return true;
    }
    norm.split('/').any(|seg| {
        matches!(
            seg,
            "node_modules" | "target" | "dist" | "build" | ".next" | ".nuxt" | "__pycache__" | ".cache"
        )
    })
}

/// 校验仓库内安全相对路径（禁止绝对路径、Windows 盘符、`..` 越界、控制字符与 NUL）。
pub fn sanitize_safe_rel_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().replace('\\', "/");
    let clean = trimmed.strip_prefix("./").unwrap_or(&trimmed).trim();
    if clean.is_empty()
        || clean.len() > 300
        || clean.starts_with('/')
        || clean.starts_with('~')
        || clean.contains('\0')
        || clean.chars().any(|c| c.is_control())
    {
        return None;
    }
    // 禁止 Windows 盘符路径（如 C:/foo）与 URL scheme
    if clean.as_bytes().get(1) == Some(&b':') || clean.contains("://") {
        return None;
    }
    if clean.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..") {
        return None;
    }
    Some(clean.to_string())
}

/// 校验 Git 提交 SHA（7..=64 位十六进制）。
pub fn is_valid_commit_sha(raw: &str) -> bool {
    let s = raw.trim();
    (7..=64).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// 校验 64 位小写/大写十六进制 SHA-256。
pub fn is_valid_sha256(raw: &str) -> bool {
    let s = raw.trim();
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// 清洗上传附件文件名（剔除路径分隔符、控制字符并限制长度）。
pub fn sanitize_attachment_filename(raw: &str) -> Option<String> {
    let base = raw.trim().replace('\\', "/");
    let leaf = base.rsplit('/').next().unwrap_or("").trim();
    if leaf.is_empty() || leaf == "." || leaf == ".." || leaf.contains('\0') {
        return None;
    }
    let clean: String = leaf
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        .take(120)
        .collect();
    let trimmed = clean.trim().to_string();
    if trimmed.is_empty() { None } else { Some(trimmed) }
}

/// 胶囊附件安全扫描与类型/魔数校验（服务端与客户端共用，fail-closed）：
/// 返回规范化后的 MIME 类型，或明确的拒绝原因。
pub fn scan_capsule_attachment(filename: &str, declared_mime: &str, bytes: &[u8]) -> Result<String, String> {
    let safe_name = sanitize_attachment_filename(filename).ok_or_else(|| "附件文件名无效".to_string())?;
    if bytes.is_empty() {
        return Err("附件内容为空，已拒绝上传".into());
    }
    if is_sensitive_path(&safe_name) {
        return Err(format!("敏感文件 `{safe_name}` 禁止作为胶囊附件上传"));
    }
    let lower_name = safe_name.to_ascii_lowercase();
    let ext = lower_name.rsplit('.').next().unwrap_or("");
    if matches!(
        ext,
        "exe" | "dll" | "so" | "dylib" | "msi" | "bat" | "cmd" | "ps1" | "sh" | "zsh" | "bash"
            | "app" | "dmg" | "pkg" | "deb" | "rpm" | "jar" | "class" | "pyc" | "wasm"
            | "html" | "htm" | "xhtml" | "svg" | "svgz" | "js" | "mjs" | "cjs" | "vbs" | "scr"
            | "docm" | "xlsm" | "pptm" | "dotm" | "xltm" | "potm"
    ) {
        return Err(format!("安全策略禁止上传 `.{ext}` 类型文件（防可执行代码、宏与脚本注入）"));
    }

    // 魔数拒绝：ELF / PE(MZ) / Mach-O / shebang 脚本 / HTML & SVG 文本伪装
    if bytes.starts_with(b"\x7fELF")
        || bytes.starts_with(b"MZ")
        || bytes.starts_with(&[0xfe, 0xed, 0xfa, 0xce])
        || bytes.starts_with(&[0xfe, 0xed, 0xfa, 0xcf])
        || bytes.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])
        || bytes.starts_with(&[0xce, 0xfa, 0xed, 0xfe])
        || bytes.starts_with(&[0xca, 0xfe, 0xba, 0xbe])
    {
        return Err("安全扫描检测到二进制可执行文件头，已拒绝上传".into());
    }
    if bytes.starts_with(b"#!") {
        return Err("安全扫描检测到可执行脚本（#!），已拒绝上传".into());
    }

    let mime_norm = declared_mime.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    let canonical_mime = match (ext, mime_norm.as_str()) {
        ("png", _) | (_, "image/png") => {
            if !bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
                return Err("PNG 魔数校验失败：文件内容与扩展名不一致".into());
            }
            "image/png"
        }
        ("jpg" | "jpeg", _) | (_, "image/jpeg") => {
            if bytes.len() < 3 || bytes[0] != 0xff || bytes[1] != 0xd8 || bytes[2] != 0xff {
                return Err("JPEG 魔数校验失败：文件内容与扩展名不一致".into());
            }
            "image/jpeg"
        }
        ("webp", _) | (_, "image/webp") => {
            if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
                return Err("WebP 魔数校验失败：文件内容与扩展名不一致".into());
            }
            "image/webp"
        }
        ("gif", _) | (_, "image/gif") => {
            if !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
                return Err("GIF 魔数校验失败：文件内容与扩展名不一致".into());
            }
            "image/gif"
        }
        ("pdf", _) | (_, "application/pdf") => {
            if !bytes.starts_with(b"%PDF-") {
                return Err("PDF 魔数校验失败：文件内容与扩展名不一致".into());
            }
            "application/pdf"
        }
        ("zip", _) | (_, "application/zip") => {
            if !(bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06")) {
                return Err("ZIP 魔数校验失败：文件内容与扩展名不一致".into());
            }
            "application/zip"
        }
        ("txt" | "log", _) | (_, "text/plain") => "text/plain",
        ("md" | "markdown", _) | (_, "text/markdown") => "text/markdown",
        ("json", _) | (_, "application/json") => "application/json",
        ("csv", _) | (_, "text/csv") => "text/csv",
        ("yaml" | "yml", _) | (_, "text/yaml" | "application/yaml" | "application/x-yaml") => "text/yaml",
        ("toml", _) | (_, "application/toml" | "text/toml") => "text/plain",
        _ => {
            return Err(format!(
                "不支持的附件类型（.{ext} / {mime_norm}）；仅支持 PNG/JPEG/WebP/GIF 图片、PDF、ZIP 与纯文本/日志/JSON/YAML/CSV/Markdown"
            ));
        }
    };

    // 文本类附件扫描：拒绝 NUL 字节、SVG/HTML 脚本注入与疑似明文密钥
    if matches!(
        canonical_mime,
        "text/plain" | "text/markdown" | "application/json" | "text/csv" | "text/yaml"
    ) {
        if bytes.contains(&0) {
            return Err("文本类附件包含二进制 NUL 字节，已拒绝上传".into());
        }
        let text = std::str::from_utf8(bytes).map_err(|_| "文本类附件不是有效的 UTF-8 编码".to_string())?;
        let head_low = text.chars().take(512).collect::<String>().to_ascii_lowercase();
        if head_low.contains("<script") || head_low.contains("<svg") || head_low.contains("<!doctype html") {
            return Err("安全扫描检测到 HTML/SVG/Script 标签，已拒绝上传".into());
        }
        if let Some(secret_kind) = detect_secret_in_text(text) {
            return Err(format!("安全扫描命中疑似敏感凭据（{secret_kind}），请脱敏后再上传"));
        }
    }

    Ok(canonical_mime.to_string())
}

/// 检测文本中是否包含疑似密钥、私钥、凭据或带密码 DSN（用于 patch 附件拒发与旧字段脱敏）。
pub fn detect_secret_in_text(text: &str) -> Option<&'static str> {
    if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----") {
        return Some("私钥 PEM 内容");
    }
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // 常见令牌前缀
        for (prefix, label) in [
            ("ghp_", "GitHub 令牌"),
            ("gho_", "GitHub OAuth 令牌"),
            ("github_pat_", "GitHub PAT"),
            ("sk-proj-", "OpenAI 密钥"),
            ("sk-ant-", "Anthropic 密钥"),
            ("AKIA", "AWS Access Key"),
            ("glsa_", "Grafana Service Account 令牌"),
            ("dph_", "DevPulse Hub 令牌"),
            ("xoxb-", "Slack Bot 令牌"),
            ("xoxp-", "Slack User 令牌"),
        ] {
            if let Some(pos) = trimmed.find(prefix) {
                let tail = &trimmed[pos + prefix.len()..];
                let tok_len = tail
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
                    .count();
                if tok_len >= 10 {
                    return Some(label);
                }
            }
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.contains("authorization: bearer ") {
            let after = lower.split("authorization: bearer ").nth(1).unwrap_or("").trim();
            if after.len() >= 12 && !after.starts_with("[redacted") && !after.starts_with("changeme") {
                return Some("Bearer 凭据");
            }
        }
        // 典型 KV 密钥赋值（排除明显占位词）
        for key in ["api_key", "apikey", "app_secret", "client_secret", "access_secret", "private_key", "password", "passwd", "secret_key"] {
            for sep in ['=', ':'] {
                let pat = format!("{key}{sep}");
                if let Some(idx) = lower.find(&pat) {
                    let val = trimmed[idx + pat.len()..]
                        .trim()
                        .trim_matches(|c| matches!(c, '"' | '\'' | ',' | ';'))
                        .trim();
                    let val_low = val.to_ascii_lowercase();
                    if val.len() >= 8
                        && !val.starts_with('$')
                        && !val.starts_with('<')
                        && !val.starts_with('{')
                        && !val_low.contains("example")
                        && !val_low.contains("placeholder")
                        && !val_low.contains("changeme")
                        && !val_low.contains("redacted")
                        && !val_low.contains("your_")
                        && !val_low.contains("dummy")
                        && !val_low.contains("test_only")
                    {
                        return Some("硬编码凭据/密钥赋值");
                    }
                }
            }
        }
        // 带凭据的 URL / DSN（如 postgres://user:pass@host）
        if let Some(scheme_pos) = trimmed.find("://") {
            let after = &trimmed[scheme_pos + 3..];
            let authority = after.split('/').next().unwrap_or("");
            if let Some(at_pos) = authority.find('@') {
                let userinfo = &authority[..at_pos];
                if let Some((_, pw)) = userinfo.split_once(':')
                    && pw.len() >= 4
                    && !pw.eq_ignore_ascii_case("changeme")
                    && !pw.eq_ignore_ascii_case("redacted")
                {
                    return Some("带明文密码的 URL/DSN");
                }
            }
        }
    }
    None
}

/// 从结果或结论文本中剔除偷渡的统一 Diff、日志块与提交历史串，仅保留可读结论摘要。
pub fn strip_smuggled_blocks(raw: &str) -> String {
    let mut out = Vec::new();
    let mut in_fenced_skip = false;
    let mut in_any_fence = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            if in_any_fence {
                in_any_fence = false;
                in_fenced_skip = false;
                continue;
            }
            in_any_fence = true;
            let lang = trimmed.trim_start_matches('`').trim().to_ascii_lowercase();
            if matches!(lang.as_str(), "diff" | "patch" | "log" | "logs" | "console" | "stacktrace") {
                in_fenced_skip = true;
                continue;
            }
            // 其他代码块也不在短结论里完整展开，防止大段代码/日志偷渡
            in_fenced_skip = true;
            continue;
        }
        if in_fenced_skip {
            continue;
        }
        if trimmed.starts_with("diff --git ")
            || trimmed.starts_with("@@ -")
            || trimmed.starts_with("+++ b/")
            || trimmed.starts_with("--- a/")
            || trimmed.starts_with("commit ") && trimmed.len() >= 47 && trimmed[7..47].chars().all(|c| c.is_ascii_hexdigit())
        {
            continue;
        }
        if !trimmed.is_empty() {
            out.push(trimmed);
        }
    }
    out.join(" ")
}

/// 从完整结果文本中提取安全短结论（≤300 字，不含偷渡 diff/日志/密钥）。
pub fn build_short_result_summary(raw: &str, max_chars: usize) -> String {
    let cleaned = strip_smuggled_blocks(raw);
    let redacted = if detect_secret_in_text(&cleaned).is_some() {
        "[已脱敏：原结果包含敏感凭据片段，请在任务页查看]".to_string()
    } else {
        cleaned
    };
    let (out, cut) = truncate_chars(redacted.trim(), max_chars.max(1));
    if cut { format!("{out}…") } else { out }
}

fn truncate_chars(s: &str, max: usize) -> (String, bool) {
    let mut it = s.chars();
    let out: String = it.by_ref().take(max).collect();
    let cut = it.next().is_some();
    (out, cut)
}

fn trim_opt(opt: &mut Option<String>, max: usize) {
    if let Some(s) = opt.as_mut() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            *opt = None;
        } else {
            let (out, cut) = truncate_chars(trimmed, max);
            *s = if cut { format!("{out}…") } else { out };
        }
    }
}

fn redact_value_for_legacy(v: &Value) -> Value {
    match v {
        Value::String(s) => {
            if detect_secret_in_text(s).is_some() {
                Value::String("[REDACTED]".into())
            } else {
                let (out, cut) = truncate_chars(s.trim(), 240);
                Value::String(if cut { format!("{out}…") } else { out })
            }
        }
        Value::Array(arr) => Value::Array(arr.iter().take(10).map(redact_value_for_legacy).collect()),
        Value::Object(map) => {
            let mut next = serde_json::Map::new();
            for (k, val) in map.iter().take(12) {
                let low = k.to_ascii_lowercase();
                if low.contains("secret") || low.contains("token") || low.contains("password") || low.contains("key") {
                    next.insert(k.clone(), Value::String("[REDACTED]".into()));
                } else {
                    next.insert(k.clone(), redact_value_for_legacy(val));
                }
            }
            Value::Object(next)
        }
        other => other.clone(),
    }
}

impl CapsuleContext {
    pub fn new_v2() -> Self {
        Self {
            version: CAPSULE_CONTEXT_VERSION,
            ..Default::default()
        }
    }

    /// 清洗远端凭据、越界路径、超长字段与兼容别名，确保落库与传输安全有界。
    pub fn sanitize(&mut self) {
        if self.version == 0 {
            self.version = CAPSULE_CONTEXT_V1;
        }
        if let Some(p) = self.project.as_mut() {
            let (name, _) = truncate_chars(p.name.trim(), 120);
            p.name = name;
            p.remote_url = p
                .remote_url
                .as_deref()
                .map(sanitize_remote)
                .filter(|s| !s.is_empty())
                .map(|s| truncate_chars(&s, 300).0);
        }
        if let Some(c) = self.conclusion.as_mut() {
            c.summary = build_short_result_summary(&c.summary, MAX_CONCLUSION_CHARS);
            trim_opt(&mut c.impact, 160);
            trim_opt(&mut c.next_step, 200);
            trim_opt(&mut c.verification_status, 24);
            trim_opt(&mut c.verification_note, 200);
            if c.acceptance.len() > MAX_ACCEPTANCE_ITEMS {
                c.acceptance.truncate(MAX_ACCEPTANCE_ITEMS);
            }
            c.acceptance = c
                .acceptance
                .iter()
                .map(|s| {
                    let (t, cut) = truncate_chars(s.trim(), MAX_ACCEPTANCE_ITEM_CHARS);
                    if cut { format!("{t}…") } else { t }
                })
                .filter(|s| !s.is_empty())
                .collect();
        }
        if self.code_pointers.len() > MAX_CODE_POINTERS {
            self.code_pointers.truncate(MAX_CODE_POINTERS);
        }
        for cp in &mut self.code_pointers {
            let clean_repo = {
                let r = cp.repo_id.trim();
                let sanitized = sanitize_remote(r);
                let chosen = if !sanitized.is_empty() { sanitized } else { r.to_string() };
                // 禁止本机绝对路径作为 repo_id
                if chosen.starts_with('/') || chosen.as_bytes().get(1) == Some(&b':') {
                    chosen
                        .replace('\\', "/")
                        .rsplit('/')
                        .find(|s| !s.is_empty())
                        .unwrap_or("repo")
                        .to_string()
                } else {
                    chosen
                }
            };
            cp.repo_id = truncate_chars(&clean_repo, 180).0;
            trim_opt(&mut cp.branch, 200);
            let commit_clean = cp.commit.trim();
            cp.commit = if is_valid_commit_sha(commit_clean) {
                commit_clean.to_string()
            } else {
                String::new()
            };
            cp.base_commit = cp
                .base_commit
                .as_deref()
                .map(str::trim)
                .filter(|s| is_valid_commit_sha(s))
                .map(str::to_string);
            let mut clean_files = Vec::new();
            for f in &cp.files {
                let Some(safe_path) = sanitize_safe_rel_path(&f.path) else {
                    continue;
                };
                if is_sensitive_path(&safe_path) {
                    continue;
                }
                clean_files.push(CapsuleFilePointer {
                    path: safe_path,
                    status: f.status.as_deref().map(|s| truncate_chars(s.trim(), 4).0).filter(|s| !s.is_empty()),
                    symbol: f.symbol.as_deref().map(|s| truncate_chars(s.trim(), 80).0).filter(|s| !s.is_empty()),
                    line_range: f.line_range.filter(|r| r[0] > 0 && r[1] >= r[0]),
                });
            }
            if clean_files.len() > MAX_POINTER_FILES {
                cp.files_truncated = true;
                if cp.total_files < clean_files.len() {
                    cp.total_files = clean_files.len();
                }
                clean_files.truncate(MAX_POINTER_FILES);
            }
            if cp.total_files < clean_files.len() {
                cp.total_files = clean_files.len();
            }
            cp.files = clean_files;
        }
        self.code_pointers
            .retain(|cp| !cp.repo_id.is_empty() || !cp.commit.is_empty() || cp.branch.is_some());

        if self.env_evidences.len() > MAX_ENV_EVIDENCES {
            self.env_evidences.truncate(MAX_ENV_EVIDENCES);
        }
        for ev in &mut self.env_evidences {
            trim_opt(&mut ev.project_id, 80);
            ev.environment = truncate_chars(ev.environment.trim(), 32).0.to_ascii_lowercase();
            let prov = ev.provider.trim().to_ascii_lowercase();
            ev.provider = match prov.as_str() {
                "pds" | "local" | "mock" | "unknown" => prov,
                _ => "unknown".into(),
            };
            trim_opt(&mut ev.deployed_version, 80);
            ev.deployed_commit = ev
                .deployed_commit
                .as_deref()
                .map(str::trim)
                .filter(|s| is_valid_commit_sha(s))
                .map(str::to_string);
            let st = ev.evidence_status.trim().to_ascii_lowercase();
            ev.evidence_status = match st.as_str() {
                "verified" | "unverified" | "mock" | "unknown" | "mismatch" => st,
                _ if ev.provider == "mock" => "mock".into(),
                _ if ev.deployed_version.is_some() || ev.deployed_commit.is_some() => "verified".into(),
                _ => "unknown".into(),
            };
            trim_opt(&mut ev.call_id, 64);
            trim_opt(&mut ev.note, 160);
        }
        self.env_evidences.retain(|ev| !ev.environment.is_empty());

        if let Some(ops) = self.ops_summary.as_mut() {
            ops.service = truncate_chars(ops.service.trim(), 120).0;
            trim_opt(&mut ops.impact_scope, 160);
            trim_opt(&mut ops.environment, 32);
            trim_opt(&mut ops.deployed_version, 80);
            ops.deployed_commit = ops
                .deployed_commit
                .as_deref()
                .map(str::trim)
                .filter(|s| is_valid_commit_sha(s))
                .map(str::to_string);
            trim_opt(&mut ops.symptom, 200);
            trim_opt(&mut ops.action_advice, 240);
            trim_opt(&mut ops.owner, 80);
            trim_opt(&mut ops.contact_hint, 120);
            if ops.verification_steps.len() > 5 {
                ops.verification_steps.truncate(5);
            }
            ops.verification_steps = ops
                .verification_steps
                .iter()
                .map(|s| truncate_chars(s.trim(), 160).0)
                .filter(|s| !s.is_empty())
                .collect();
        }

        if let Some(p) = self.patch_attachment.as_mut() {
            p.attachment_id = truncate_chars(p.attachment_id.trim(), 80).0;
            p.base_commit = truncate_chars(p.base_commit.trim(), 64).0;
            p.sha256 = truncate_chars(p.sha256.trim(), 64).0;
            p.files = p
                .files
                .iter()
                .filter_map(|f| sanitize_safe_rel_path(f))
                .filter(|f| !is_sensitive_path(f))
                .take(MAX_POINTER_FILES)
                .collect();
            if p.file_count < p.files.len() {
                p.file_count = p.files.len();
            }
            if p.attachment_id.is_empty() || p.size_bytes > MAX_PATCH_ATTACHMENT_BYTES {
                self.patch_attachment = None;
            }
        }

        if let Some(h) = self.handover.as_mut() {
            for field in [
                &mut h.goal,
                &mut h.progress,
                &mut h.blocker_next,
                &mut h.acceptance,
                &mut h.repro_steps,
                &mut h.decision_options,
            ] {
                trim_opt(field, 1200);
                if let Some(s) = field.as_mut()
                    && detect_secret_in_text(s).is_some()
                {
                    *s = "[已脱敏：检测到疑似敏感凭据，请勿在胶囊中填写密钥]".into();
                }
            }
            if h.is_empty() {
                self.handover = None;
            }
        }

        if let Some(ex) = self.extras.as_mut() {
            for field in [&mut ex.ruled_out, &mut ex.risks] {
                trim_opt(field, 1200);
                if let Some(s) = field.as_mut()
                    && detect_secret_in_text(s).is_some()
                {
                    *s = "[已脱敏：检测到疑似敏感凭据，请勿在胶囊中填写密钥]".into();
                }
            }
            if ex.is_empty() {
                self.extras = None;
            }
        }

        if !self.attachments.is_empty() {
            self.attachments.truncate(MAX_CAPSULE_ATTACHMENTS);
            let mut clean = Vec::with_capacity(self.attachments.len());
            for att in &self.attachments {
                let id = truncate_chars(att.id.trim(), 80).0;
                let Some(filename) = sanitize_attachment_filename(&att.filename) else {
                    continue;
                };
                let sha256 = att.sha256.trim().to_ascii_lowercase();
                if id.is_empty() || !is_valid_sha256(&sha256) || att.size_bytes == 0 {
                    continue;
                }
                let mime_type = truncate_chars(att.mime_type.trim(), 80).0;
                clean.push(CapsuleAttachmentRef {
                    id,
                    filename,
                    mime_type,
                    size_bytes: att.size_bytes,
                    sha256,
                    width: att.width.filter(|&w| w > 0),
                    height: att.height.filter(|&h| h > 0),
                    compressed: att.compressed,
                    created_at: att.created_at,
                    expires_at: att.expires_at,
                });
            }
            self.attachments = clean;
        }

        if !self.plugin_refs.is_empty() {
            let mut clean_refs = Vec::new();
            for pr in self.plugin_refs.iter().take(MAX_PLUGIN_REFS) {
                let slug = pr.slug.trim().to_ascii_lowercase();
                let ref_id = crate::sanitize::scan_and_redact_text(pr.ref_id.trim()).redacted;
                if !crate::plugin_pkg::is_valid_plugin_slug(&slug)
                    || ref_id.trim().is_empty()
                    || ref_id.contains('/')
                    || ref_id.contains('\\')
                {
                    continue;
                }
                let title = pr
                    .title
                    .as_deref()
                    .map(|t| build_short_result_summary(t, 100))
                    .filter(|s| !s.is_empty());
                let url = pr.url.as_deref().and_then(|u| {
                    let t = u.trim();
                    if !(t.starts_with("https://") || t.starts_with("http://")) || t.contains('@') {
                        return None;
                    }
                    let clean = crate::sanitize::scan_and_redact_text(t).redacted;
                    if clean.contains("[REDACTED") {
                        None
                    } else {
                        Some(truncate_chars(&clean, 240).0)
                    }
                });
                clean_refs.push(CapsulePluginRef {
                    slug,
                    ref_id: truncate_chars(ref_id.trim(), 64).0,
                    title,
                    url,
                });
            }
            self.plugin_refs = clean_refs;
        }

        if let Some(rr) = self.result_ref.as_mut() {
            rr.run_id = truncate_chars(rr.run_id.trim(), 80).0;
            rr.summary = build_short_result_summary(&rr.summary, MAX_CONCLUSION_CHARS);
            rr.verification_status = truncate_chars(rr.verification_status.trim(), 24).0;
            if rr.verification_status.is_empty() {
                rr.verification_status = "unverified".into();
            }
        }

        if let Some(g) = self.git.as_mut() {
            trim_opt(&mut g.branch, 200);
            trim_opt(&mut g.head_commit, 64);
            trim_opt(&mut g.base_commit, 64);
            if g.recent_commits.len() > MAX_RECENT_COMMITS {
                g.recent_commits.truncate(MAX_RECENT_COMMITS);
            }
            for c in &mut g.recent_commits {
                c.hash = truncate_chars(c.hash.trim(), 64).0;
                c.short = if c.short.trim().is_empty() {
                    c.hash.chars().take(8).collect()
                } else {
                    truncate_chars(c.short.trim(), 16).0
                };
                c.author = truncate_chars(c.author.trim(), 80).0;
                c.subject = truncate_chars(c.subject.trim(), 200).0;
            }
        }
        if let Some(d) = self.diff.as_mut() {
            let mut clean_files = Vec::new();
            let mut dropped = 0usize;
            for f in &d.files {
                if let Some(safe) = sanitize_safe_rel_path(&f.path) {
                    if clean_files.len() < MAX_DIFF_FILES {
                        clean_files.push(CapsuleFile {
                            path: safe,
                            status: truncate_chars(f.status.trim(), 4).0,
                            additions: f.additions,
                            deletions: f.deletions,
                            binary: f.binary,
                        });
                    } else {
                        dropped += 1;
                    }
                }
            }
            d.files = clean_files;
            d.omitted_files = d.omitted_files.saturating_add(dropped);
            if d.total_files < d.files.len() {
                d.total_files = d.files.len() + d.omitted_files;
            }
            if d.skipped_sensitive.len() > 50 {
                d.skipped_sensitive.truncate(50);
            }
            let (sum, cut) = truncate_chars(d.summary.trim_end(), MAX_DIFF_SUMMARY_CHARS);
            d.summary = sum;
            if cut {
                d.truncated = true;
            }
            d.has_summary = d.has_summary || !d.summary.is_empty();
        }
        if let Some(t) = self.task.as_mut() {
            t.title = truncate_chars(t.title.trim(), 200).0;
            trim_opt(&mut t.status, 32);
            trim_opt(&mut t.workspace_mode, 32);
            trim_opt(&mut t.goal, MAX_GOAL_CHARS);
            trim_opt(&mut t.last_prompt, MAX_GOAL_CHARS);
            trim_opt(&mut t.last_summary, MAX_SUMMARY_CHARS);
            trim_opt(&mut t.failure, MAX_FAILURE_CHARS);
            if t.plan.len() > MAX_PLAN_STEPS {
                t.plan.truncate(MAX_PLAN_STEPS);
            }
            for step in &mut t.plan {
                step.step = truncate_chars(step.step.trim(), 300).0;
                step.status = truncate_chars(step.status.trim(), 32).0;
            }
        }

        // 统一同步兼容旧客户端的顶层别名（由同一事实生成）
        self.sync_legacy_aliases();
    }

    /// 由当前事实同步 `summary`、`environment`、`revision` 别名（老客户端无感可读）。
    pub fn sync_legacy_aliases(&mut self) {
        if let Some(c) = &self.conclusion
            && !c.summary.trim().is_empty()
        {
            self.summary = Some(c.summary.clone());
        } else if let Some(rr) = &self.result_ref
            && !rr.summary.trim().is_empty()
        {
            self.summary = Some(rr.summary.clone());
        } else if let Some(s) = self.task.as_ref().and_then(|t| t.last_summary.as_deref()) {
            self.summary = Some(build_short_result_summary(s, MAX_CONCLUSION_CHARS));
        } else if let Some(s) = self.legacy_extra.get("note").and_then(Value::as_str) {
            self.summary = Some(build_short_result_summary(s, MAX_CONCLUSION_CHARS));
        } else if let Some(s) = self.legacy_extra.get("result_summary").and_then(Value::as_str) {
            self.summary = Some(build_short_result_summary(s, MAX_CONCLUSION_CHARS));
        }

        if let Some(ev) = self.env_evidences.first() {
            self.environment = Some(ev.environment.clone());
            if let Some(rev) = ev.deployed_commit.as_ref().or(ev.deployed_version.as_ref()) {
                self.revision = Some(rev.clone());
            }
        } else if let Some(ops_env) = self.ops_summary.as_ref().and_then(|o| o.environment.as_ref()) {
            self.environment = Some(ops_env.clone());
        } else {
            trim_opt(&mut self.environment, 32);
        }

        if self.revision.is_none() {
            if let Some(cp) = self.code_pointers.first()
                && !cp.commit.is_empty()
            {
                self.revision = Some(cp.commit.clone());
            } else if let Some(h) = self.git.as_ref().and_then(|g| g.head_commit.as_ref()) {
                self.revision = Some(h.clone());
            }
        }
        trim_opt(&mut self.revision, 80);
    }

    /// 从当前同一事实生成免仓运维/PM/QA 业务摘要（若已提供则补全缺项，未验证建议保持 `advice_verified=false`）。
    pub fn ensure_ops_summary(&mut self, fallback_owner: Option<&str>) {
        let primary_env = self.env_evidences.first();
        let service = self
            .ops_summary
            .as_ref()
            .map(|o| o.service.clone())
            .filter(|s| !s.is_empty())
            .or_else(|| self.project.as_ref().map(|p| p.name.clone()).filter(|s| !s.is_empty()))
            .or_else(|| self.code_pointers.first().map(|c| c.repo_id.clone()).filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "未命名服务".into());

        let symptom = self
            .ops_summary
            .as_ref()
            .and_then(|o| o.symptom.clone())
            .or_else(|| self.conclusion.as_ref().map(|c| c.summary.clone()).filter(|s| !s.is_empty()))
            .or_else(|| self.summary.clone());

        let impact_scope = self
            .ops_summary
            .as_ref()
            .and_then(|o| o.impact_scope.clone())
            .or_else(|| self.conclusion.as_ref().and_then(|c| c.impact.clone()));

        let action_advice = self
            .ops_summary
            .as_ref()
            .and_then(|o| o.action_advice.clone())
            .or_else(|| self.conclusion.as_ref().and_then(|c| c.next_step.clone()));

        let advice_verified = self
            .ops_summary
            .as_ref()
            .map(|o| o.advice_verified)
            .unwrap_or_else(|| {
                self.conclusion
                    .as_ref()
                    .and_then(|c| c.verification_status.as_deref())
                    == Some("passed")
            });

        let verification_steps = self
            .ops_summary
            .as_ref()
            .filter(|o| !o.verification_steps.is_empty())
            .map(|o| o.verification_steps.clone())
            .unwrap_or_else(|| {
                self.conclusion
                    .as_ref()
                    .map(|c| c.acceptance.clone())
                    .unwrap_or_default()
            });

        let existing = self.ops_summary.take().unwrap_or_default();
        self.ops_summary = Some(CapsuleOpsSummary {
            service,
            impact_scope,
            environment: existing
                .environment
                .or_else(|| primary_env.map(|e| e.environment.clone()))
                .or_else(|| self.environment.clone()),
            deployed_at: existing
                .deployed_at
                .or_else(|| primary_env.map(|e| e.observed_at).filter(|&ts| ts > 0)),
            deployed_version: existing
                .deployed_version
                .or_else(|| primary_env.and_then(|e| e.deployed_version.clone())),
            deployed_commit: existing
                .deployed_commit
                .or_else(|| primary_env.and_then(|e| e.deployed_commit.clone())),
            symptom,
            action_advice,
            advice_verified,
            owner: existing.owner.or_else(|| fallback_owner.map(str::to_string)),
            verification_steps,
            contact_hint: existing.contact_hint,
        });
    }

    /// 兼容读端投影：不修改数据库原值，将 v1 或 v2 现场统一投影为标准 v2 视图。
    ///
    /// - `include_legacy_extra`: 仅在授权查看旧版详情时为 `true`，且对未知扩展字段强制脱敏。
    pub fn project_for_read(&self, include_legacy_extra: bool) -> Self {
        let mut out = self.clone();
        // v1 → v2 读取投影（保留原 version 标识，前端可区分旧记录）
        if out.code_pointers.is_empty()
            && let Some(g) = &out.git
        {
            let repo_id = out
                .project
                .as_ref()
                .and_then(|p| p.remote_url.clone().filter(|s| !s.is_empty()).or_else(|| Some(p.name.clone())))
                .unwrap_or_default();
            let commit = g.head_commit.clone().unwrap_or_default();
            if !repo_id.is_empty() || !commit.is_empty() || g.branch.is_some() {
                let mut files = Vec::new();
                let mut total_files = 0usize;
                let mut truncated = false;
                if let Some(d) = &out.diff {
                    total_files = d.total_files.max(d.files.len() + d.omitted_files);
                    truncated = d.omitted_files > 0 || d.files.len() > MAX_POINTER_FILES;
                    for f in d.files.iter().take(MAX_POINTER_FILES) {
                        if let Some(safe) = sanitize_safe_rel_path(&f.path)
                            && !is_sensitive_path(&safe)
                        {
                            files.push(CapsuleFilePointer {
                                path: safe,
                                status: Some(f.status.clone()),
                                symbol: None,
                                line_range: None,
                            });
                        }
                    }
                }
                out.code_pointers.push(CapsuleCodePointer {
                    repo_id,
                    branch: g.branch.clone(),
                    commit,
                    base_commit: g.base_commit.clone(),
                    files,
                    total_files,
                    files_truncated: truncated,
                    pushed: (!g.dirty).then_some(true),
                });
            }
        }
        if out.conclusion.is_none() {
            let legacy_text = out
                .summary
                .clone()
                .or_else(|| out.result_ref.as_ref().map(|r| r.summary.clone()).filter(|s| !s.is_empty()))
                .or_else(|| out.task.as_ref().and_then(|t| t.last_summary.clone()))
                .or_else(|| out.legacy_extra.get("result_summary").and_then(Value::as_str).map(str::to_string))
                .or_else(|| out.legacy_extra.get("note").and_then(Value::as_str).map(str::to_string))
                .or_else(|| out.task.as_ref().and_then(|t| t.goal.clone()));
            if let Some(txt) = legacy_text {
                let short = build_short_result_summary(&txt, MAX_CONCLUSION_CHARS);
                if !short.is_empty() {
                    out.conclusion = Some(CapsuleConclusion {
                        summary: short,
                        verification_status: Some("unverified".into()),
                        ..Default::default()
                    });
                }
            }
        }
        if out.env_evidences.is_empty()
            && let Some(env_str) = out
                .environment
                .clone()
                .or_else(|| out.legacy_extra.get("environment").and_then(Value::as_str).map(str::to_string))
            && !env_str.trim().is_empty()
        {
            out.env_evidences.push(CapsuleEnvEvidence {
                project_id: None,
                environment: env_str.trim().to_ascii_lowercase(),
                provider: "unknown".into(),
                observed_at: 0,
                deployed_version: None,
                deployed_commit: out.revision.clone().filter(|r| is_valid_commit_sha(r)),
                evidence_status: "unverified".into(),
                call_id: out
                    .legacy_extra
                    .get("pds_call_id")
                    .and_then(Value::as_str)
                    .map(|s| truncate_chars(s.trim(), 64).0),
                note: Some("来自历史 v1 现场投影，部署证据待核验".into()),
            });
        }
        if out.ops_summary.is_none() && (out.project.is_some() || out.conclusion.is_some() || !out.env_evidences.is_empty()) {
            out.ensure_ops_summary(None);
        }
        if include_legacy_extra {
            out.legacy_extra = out
                .legacy_extra
                .iter()
                .map(|(k, v)| (k.clone(), redact_value_for_legacy(v)))
                .collect();
        } else {
            out.legacy_extra.clear();
        }
        out.sanitize();
        out
    }

    /// 写端瘦身与门禁校验（v2 写入规范）：
    /// - 拒绝任意未知扩展字段透传（返回删减提示）；
    /// - 移除默认内联 `diff.summary` 与 `recent_commits` 历史串（返回明确删减提示）；
    /// - 将任务长正文收敛为短结论 + `result_ref`；
    /// - 优先按 2 KiB 目标收缩文件列表（保持 `total_files` 与 `files_truncated`），
    ///   若必需验收字段仍超硬限，返回 `Err` 提示编辑，**禁止静默丢弃唯一验收信息**。
    pub fn normalize_for_v2_write(&mut self) -> Result<Vec<String>, String> {
        let mut notices = Vec::new();

        // 1. 保留旧写端 note / result_summary 到 conclusion，剥离其他任意扩展字段
        if !self.legacy_extra.is_empty() {
            let legacy_note = self
                .legacy_extra
                .get("note")
                .or_else(|| self.legacy_extra.get("result_summary"))
                .and_then(Value::as_str)
                .map(str::to_string);
            if self.conclusion.is_none()
                && let Some(txt) = legacy_note
                && !txt.trim().is_empty()
            {
                self.conclusion = Some(CapsuleConclusion {
                    summary: build_short_result_summary(&txt, MAX_CONCLUSION_CHARS),
                    verification_status: Some("unverified".into()),
                    ..Default::default()
                });
            }
            let extra_keys: Vec<String> = self.legacy_extra.keys().cloned().collect();
            self.legacy_extra.clear();
            notices.push(format!("已移除非标准扩展字段：{}", extra_keys.join("、")));
        }

        // 2. 先投影旧版 git/diff/task 到 v2 结构，再清理冗余大块
        if self.code_pointers.is_empty() && self.git.is_some() {
            let projected = self.project_for_read(false);
            self.code_pointers = projected.code_pointers;
        }
        if self.conclusion.is_none() {
            let projected = self.project_for_read(false);
            self.conclusion = projected.conclusion;
        }
        if let Some(g) = self.git.as_mut()
            && !g.recent_commits.is_empty()
        {
            let cnt = g.recent_commits.len();
            g.recent_commits.clear();
            notices.push(format!("已移除 {cnt} 条默认提交历史串（保留精确提交指针）"));
        }
        if let Some(d) = self.diff.as_mut() {
            if !d.summary.trim().is_empty() {
                d.summary.clear();
                d.has_summary = false;
                notices.push("已移除默认内联 Diff 正文（有仓成员可按指针本地查看，未推送改动请走显式 Patch 附件）".into());
            }
            if d.files.len() > MAX_POINTER_FILES {
                let extra = d.files.len() - MAX_POINTER_FILES;
                d.files.truncate(MAX_POINTER_FILES);
                d.omitted_files = d.omitted_files.saturating_add(extra);
                d.truncated = true;
            }
        }
        if let Some(t) = self.task.as_mut() {
            if let Some(ref full) = t.last_summary
                && !full.trim().is_empty()
            {
                let was_long = full.chars().count() > MAX_CONCLUSION_CHARS;
                let short = build_short_result_summary(full, MAX_CONCLUSION_CHARS);
                if self.result_ref.is_none() {
                    self.result_ref = Some(CapsuleResultRef {
                        run_id: String::new(),
                        summary: short.clone(),
                        verification_status: "unverified".into(),
                        has_full_result: was_long,
                        owner_only: true,
                    });
                }
                if self.conclusion.is_none() {
                    self.conclusion = Some(CapsuleConclusion {
                        summary: short,
                        verification_status: Some("unverified".into()),
                        ..Default::default()
                    });
                }
                // 去重：短结论统一存于 conclusion / result_ref / 顶层 summary 别名，不再在 task.last_summary 重复复制一份
                t.last_summary = None;
                if was_long {
                    notices.push("已将任务完整结果收敛为 300 字内短结论（原文留任务页按需查看）".into());
                }
            }
            if let Some(ref lp) = t.last_prompt
                && !lp.trim().is_empty()
            {
                t.last_prompt = None;
                notices.push("已省略重复的最近追问原话".into());
            }
            if let Some(ref g) = t.goal
                && g.chars().count() > MAX_CONCLUSION_CHARS
            {
                t.goal = Some(build_short_result_summary(g, MAX_CONCLUSION_CHARS));
                notices.push("已将原任务目标收敛为短摘要".into());
            }
        }
        // 若 conclusion 与 result_ref 均存在且 summary 重复，仅保留 conclusion.summary（result_ref 保留 run_id 与验证态）
        if let (Some(c), Some(rr)) = (&self.conclusion, &mut self.result_ref)
            && !c.summary.is_empty()
            && rr.summary == c.summary
        {
            rr.summary.clear();
        }

        self.version = CAPSULE_CONTEXT_VERSION;
        self.ensure_ops_summary(None);
        self.sanitize();

        // 3. 按 2 KiB 目标预算渐进收缩可重建字段（先缩文件列表与兼容冗余，不静默删验收要点）
        let serialized_len = |ctx: &CapsuleContext| serde_json::to_string(ctx).map(|s| s.len()).unwrap_or(usize::MAX);

        if serialized_len(self) > MAX_SLIM_CONTEXT_BYTES {
            // 先去掉与 code_pointers 重复的旧版 diff.files 副本
            if !self.code_pointers.is_empty()
                && let Some(d) = self.diff.as_mut()
                && !d.files.is_empty()
            {
                d.omitted_files = d.omitted_files.saturating_add(d.files.len());
                d.files.clear();
                d.truncated = true;
            }
        }

        for cap in [12usize, 8, 5, 3] {
            if serialized_len(self) <= MAX_SLIM_CONTEXT_BYTES {
                break;
            }
            let mut trimmed_any = false;
            for cp in &mut self.code_pointers {
                if cp.files.len() > cap {
                    cp.files.truncate(cap);
                    cp.files_truncated = true;
                    trimmed_any = true;
                }
            }
            if trimmed_any {
                notices.push(format!("现场体积超过 2 KiB 目标，已将单仓关键文件列表缩至 {cap} 个（保留总数与截断标记）"));
            }
        }

        if serialized_len(self) > MAX_SLIM_CONTEXT_BYTES {
            // 去除与 code_pointers / conclusion 重复的兼容副本（读端 project_for_read 自动投影补齐）
            if let Some(t) = self.task.as_mut()
                && !t.plan.is_empty()
            {
                t.plan.clear();
                notices.push("已省略任务计划明细以控制现场体积".into());
            }
            if let Some(rr) = self.result_ref.as_mut()
                && rr.summary.chars().count() > 120
            {
                let (s, _) = truncate_chars(&rr.summary, 120);
                rr.summary = format!("{s}…");
            }
            if !self.code_pointers.is_empty() {
                self.diff = None;
            }
            if serialized_len(self) > MAX_SLIM_CONTEXT_BYTES && self.plugin_refs.len() > 2 {
                self.plugin_refs.truncate(2);
                notices.push("已将外部插件单据指针收缩至前 2 条以符合 2 KiB 精简配额".into());
            }
            if serialized_len(self) > MAX_SLIM_CONTEXT_BYTES {
                for pr in &mut self.plugin_refs {
                    pr.title = None;
                }
            }
        }

        let final_len = serialized_len(self);
        if final_len > MAX_V2_HARD_CONTEXT_BYTES {
            return Err(format!(
                "结构化现场精简后仍为 {final_len} 字节（超过 {MAX_V2_HARD_CONTEXT_BYTES} 字节硬上限），请手动精简验收要点或说明后重试（未静默丢弃内容）"
            ));
        }

        Ok(notices)
    }

    /// 列表接口使用的极简轻量副本：绝不携带长 Diff、提交历史、文件明细或完整正文，仅保留定位标识与计数。
    pub fn for_list(&self) -> Self {
        let proj = self.project_for_read(false);
        let mut lite = CapsuleContext {
            version: proj.version,
            project: proj.project.clone(),
            summary: proj.summary.as_deref().map(|s| {
                let (t, cut) = truncate_chars(s, 140);
                if cut { format!("{t}…") } else { t }
            }),
            environment: proj.environment.clone(),
            revision: proj.revision.clone(),
            patch_attachment: proj.patch_attachment.as_ref().map(|p| CapsulePatchRef {
                attachment_id: p.attachment_id.clone(),
                base_commit: p.base_commit.clone(),
                file_count: p.file_count,
                files: Vec::new(),
                size_bytes: p.size_bytes,
                sha256: p.sha256.clone(),
                expires_at: p.expires_at,
            }),
            result_ref: proj.result_ref.as_ref().map(|r| CapsuleResultRef {
                run_id: r.run_id.clone(),
                summary: String::new(),
                verification_status: r.verification_status.clone(),
                has_full_result: r.has_full_result,
                owner_only: r.owner_only,
            }),
            attachments: proj
                .attachments
                .iter()
                .take(MAX_CAPSULE_ATTACHMENTS)
                .map(|a| CapsuleAttachmentRef {
                    id: a.id.clone(),
                    filename: a.filename.clone(),
                    mime_type: a.mime_type.clone(),
                    size_bytes: a.size_bytes,
                    sha256: a.sha256.clone(),
                    width: a.width,
                    height: a.height,
                    compressed: a.compressed,
                    created_at: a.created_at,
                    expires_at: a.expires_at,
                })
                .collect(),
            ..Default::default()
        };

        if let Some(cp) = proj.code_pointers.first() {
            lite.code_pointers.push(CapsuleCodePointer {
                repo_id: cp.repo_id.clone(),
                branch: cp.branch.clone(),
                commit: cp.commit.clone(),
                base_commit: cp.base_commit.clone(),
                files: Vec::new(),
                total_files: cp.total_files,
                files_truncated: cp.files_truncated,
                pushed: cp.pushed,
            });
        }
        if let Some(ev) = proj.env_evidences.first() {
            lite.env_evidences.push(CapsuleEnvEvidence {
                project_id: ev.project_id.clone(),
                environment: ev.environment.clone(),
                provider: ev.provider.clone(),
                observed_at: ev.observed_at,
                deployed_version: ev.deployed_version.clone(),
                deployed_commit: ev.deployed_commit.clone(),
                evidence_status: ev.evidence_status.clone(),
                call_id: None,
                note: None,
            });
        }
        // 保留少量旧版列表统计字段供现有卡片标签条展示（不含 summary 正文与长列表）
        if let Some(g) = &proj.git {
            lite.git = Some(CapsuleGit {
                branch: g.branch.clone(),
                head_commit: g.head_commit.clone(),
                base_commit: g.base_commit.clone(),
                dirty: g.dirty,
                staged: g.staged,
                unstaged: g.unstaged,
                untracked: g.untracked,
                recent_commits: Vec::new(),
            });
        }
        if let Some(d) = &proj.diff {
            lite.diff = Some(CapsuleDiff {
                total_files: d.total_files,
                additions: d.additions,
                deletions: d.deletions,
                files: Vec::new(),
                omitted_files: d.total_files,
                summary: String::new(),
                truncated: d.truncated,
                has_summary: d.has_summary || !d.summary.is_empty(),
                skipped_sensitive: Vec::new(),
            });
        }
        if let Some(t) = &proj.task {
            lite.task = Some(CapsuleTask {
                title: t.title.clone(),
                status: t.status.clone(),
                workspace_mode: t.workspace_mode.clone(),
                turns: t.turns,
                goal: None,
                last_prompt: None,
                last_summary: None,
                plan: Vec::new(),
                failure: None,
            });
        }
        lite
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sensitive_and_generated_path_detection() {
        for sensitive in [
            ".env",
            ".env.local",
            "backend/.env.production",
            "certs/server.pem",
            "keys/private.key",
            ".ssh/id_rsa",
            "config/credentials.json",
            "auth.json",
            ".npmrc",
        ] {
            assert!(is_sensitive_path(sensitive), "should detect {sensitive}");
        }
        for safe in [
            ".env.example",
            ".env.sample",
            ".env.template",
            "src/main.rs",
            ".ssh/id_rsa.pub",
            "docs/overview.md",
            "crates/devpulse-hub/src/main.rs",
        ] {
            assert!(!is_sensitive_path(safe), "should allow {safe}");
        }
        assert!(is_generated_or_artifact_path("pnpm-lock.yaml"));
        assert!(is_generated_or_artifact_path("apps/desktop/dist/app.min.js"));
        assert!(!is_generated_or_artifact_path("crates/devpulse-core/src/capsule.rs"));
    }

    #[test]
    fn safe_rel_path_and_secret_detection() {
        assert_eq!(sanitize_safe_rel_path("./src/lib.rs").as_deref(), Some("src/lib.rs"));
        assert!(sanitize_safe_rel_path("/etc/passwd").is_none());
        assert!(sanitize_safe_rel_path("../secret.rs").is_none());
        assert!(sanitize_safe_rel_path("C:\\Windows\\system.ini").is_none());
        assert!(sanitize_safe_rel_path("https://example.com/a").is_none());

        assert!(detect_secret_in_text("-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----").is_some());
        assert!(detect_secret_in_text("token = ghp_1234567890abcdef1234").is_some());
        assert!(detect_secret_in_text("postgres://admin:supersecret99@db.internal/app").is_some());
        assert!(detect_secret_in_text("let count = 42; // normal code").is_none());
    }

    #[test]
    fn v2_write_normalizes_legacy_payload_strips_diff_and_stays_under_2kb() {
        let mut ctx: CapsuleContext = serde_json::from_value(json!({
            "project": { "name": "orders-api", "remote_url": "https://user:pass@example.org/team/orders.git" },
            "git": {
                "branch": "fix/export",
                "head_commit": "84ac692abcdef1234567890abcdef12345678901",
                "base_commit": "79db221abcdef1234567890abcdef12345678901",
                "recent_commits": [
                    { "hash": "84ac692abcdef123", "short": "84ac692a", "author": "Alice", "committed_at": 1, "subject": "fix: export" }
                ]
            },
            "diff": {
                "total_files": 25,
                "additions": 100,
                "deletions": 20,
                "files": (0..25).map(|i| json!({"path": format!("src/mod_{i}/handler.rs"), "status": "M", "additions": 4, "deletions": 1})).collect::<Vec<_>>(),
                "summary": "diff --git a/a.rs b/a.rs\n+secret_smuggle\n"
            },
            "task": {
                "title": "导出超时修复",
                "last_summary": format!("2400 行同步导出超时，改为异步队列。\n```diff\n+smuggled diff line\n```\n{}", "补充说明".repeat(120))
            },
            "note": "legacy note",
            "arbitrary_ext": "should_be_stripped"
        }))
        .unwrap();

        assert_eq!(ctx.version, CAPSULE_CONTEXT_V1);
        let notices = ctx.normalize_for_v2_write().unwrap();
        assert_eq!(ctx.version, CAPSULE_CONTEXT_VERSION);
        assert!(ctx.legacy_extra.is_empty());
        assert!(ctx.git.as_ref().unwrap().recent_commits.is_empty());
        assert!(ctx.diff.as_ref().is_none_or(|d| d.summary.is_empty()));
        assert!(notices.iter().any(|n| n.contains("Diff")));
        assert!(notices.iter().any(|n| n.contains("提交历史")));
        assert!(notices.iter().any(|n| n.contains("扩展字段")));
        assert_eq!(ctx.project.as_ref().unwrap().remote_url.as_deref(), Some("https://example.org/team/orders.git"));
        assert!(!ctx.conclusion.as_ref().unwrap().summary.contains("smuggled diff line"));
        assert!(ctx.ops_summary.is_some());
        assert!(ctx.summary.is_some());
        assert_eq!(ctx.revision.as_deref(), Some("84ac692abcdef1234567890abcdef12345678901"));

        let encoded = serde_json::to_string(&ctx).unwrap();
        assert!(
            encoded.len() <= MAX_SLIM_CONTEXT_BYTES,
            "v2 单仓精简现场应 ≤ 2 KiB，实际 {} bytes: {encoded}",
            encoded.len()
        );
    }

    #[test]
    fn v1_legacy_record_projects_non_destructively_and_redacts_extra() {
        let legacy: CapsuleContext = serde_json::from_value(json!({
            "project": { "name": "billing" },
            "git": { "branch": "main", "head_commit": "abcdef1234567890" },
            "environment": "test",
            "note": "QA 复现：支付回调超时",
            "api_token": "ghp_1234567890abcdef1234"
        }))
        .unwrap();
        assert_eq!(legacy.version, CAPSULE_CONTEXT_V1);

        let proj_default = legacy.project_for_read(false);
        assert!(proj_default.legacy_extra.is_empty());
        assert_eq!(proj_default.environment.as_deref(), Some("test"));
        assert_eq!(proj_default.summary.as_deref(), Some("QA 复现：支付回调超时"));
        assert_eq!(proj_default.code_pointers.len(), 1);
        assert_eq!(proj_default.ops_summary.as_ref().unwrap().service, "billing");

        let proj_with_extra = legacy.project_for_read(true);
        assert_eq!(proj_with_extra.legacy_extra.get("api_token"), Some(&json!("[REDACTED]")));

        let lite = legacy.for_list();
        assert!(lite.legacy_extra.is_empty());
        assert!(lite.code_pointers[0].files.is_empty());
    }

    #[test]
    fn structured_handover_extras_and_attachment_security_scan() {
        let mut ctx = CapsuleContext::new_v2();
        ctx.handover = Some(CapsuleHandover {
            goal: Some("修复登录超时".into()),
            progress: Some("已定位重试逻辑".into()),
            blocker_next: Some("需要后端放开限流".into()),
            acceptance: None,
            repro_steps: Some("1. 弱网下点登录 2. 30秒白屏".into()),
            decision_options: None,
        });
        ctx.extras = Some(CapsuleExtras {
            ruled_out: Some("已排除 DNS 缓存问题".into()),
            risks: Some("注意别暴露 token=ghp_1234567890abcdef1234".into()),
        });
        ctx.attachments.push(CapsuleAttachmentRef {
            id: "att-1".into(),
            filename: "../evil/screen.png".into(),
            mime_type: "image/png".into(),
            size_bytes: 1024,
            sha256: "a".repeat(64),
            width: Some(1280),
            height: Some(720),
            compressed: true,
            created_at: 100,
            expires_at: Some(200),
        });
        ctx.normalize_for_v2_write().unwrap();
        assert_eq!(ctx.handover.as_ref().unwrap().goal.as_deref(), Some("修复登录超时"));
        assert!(ctx.handover.as_ref().unwrap().acceptance.is_none());
        assert!(ctx.extras.as_ref().unwrap().risks.as_deref().unwrap().contains("已脱敏"));
        assert_eq!(ctx.attachments.len(), 1);
        assert_eq!(ctx.attachments[0].filename, "screen.png");
        assert_eq!(ctx.for_list().attachments.len(), 1);

        // 安全扫描：合法 PNG 通过，伪造 PNG / ELF / SVG / 含密钥日志拒绝
        let png = b"\x89PNG\r\n\x1a\nfakebody";
        assert_eq!(scan_capsule_attachment("shot.png", "image/png", png).unwrap(), "image/png");
        assert!(scan_capsule_attachment("fake.png", "image/png", b"not a png").is_err());
        assert!(scan_capsule_attachment("bin.png", "image/png", b"\x7fELF\x02\x01").is_err());
        assert!(scan_capsule_attachment("xss.svg", "image/svg+xml", b"<svg onload=alert(1)>").is_err());
        assert!(scan_capsule_attachment("run.sh", "text/plain", b"#!/bin/sh\necho hi").is_err());
        assert!(scan_capsule_attachment("leak.log", "text/plain", b"key=sk-proj-1234567890abcdef1234").is_err());
        assert_eq!(scan_capsule_attachment("notes.md", "text/markdown", b"# ok\nno secrets").unwrap(), "text/markdown");
    }
}
