//! 需求流程①：本机需求文档导入（本地文件 / 飞书文档）与本机 Agent 只读拆解。
//!
//! 核心红线：
//! - 需求文档导入与拆解 100% 在本机执行，需求原文全文与本地代码绝不上传 Hub；
//! - 本机 Agent 严格运行在只读模式（`KbQaService::start_custom`），仅可读仓辅助判断「建议端与模块」，严禁修改文件或执行副作用命令；
//! - 拆解结果仅生成内存草稿供「人工确认闸」编辑/删改/合并，未确认绝不落库、不写多维表、不分发胶囊。

use std::path::Path;
use std::process::Command;

use devpulse_core::requirements::{
    RequirementDispatchMode, RequirementDraftItem, RequirementSourceKind, normalize_priority,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::history;
use crate::knowledge;

/// 单份导入文档最大文件体积（5 MB）。
pub const MAX_LOCAL_DOC_BYTES: u64 = 5 * 1024 * 1024;
/// 截断进入只读拆解上下文的最大字符数（防止超长文档撑爆上下文窗口）。
pub const MAX_IMPORTED_CHARS: usize = 120_000;
/// 注入提示词的文档正文上限。
const PROMPT_DOC_MAX_CHARS: usize = 48_000;

pub const DECOMPOSE_SYSTEM_PROMPT: &str = "\
你是 DevPulse 需求拆解助手，严格只读且优先单轮直出 JSON。\n\
要求：\n\
1. 禁止写文件或副作用命令；直接依据端映射、目录与架构索引单轮输出完整 JSON，避免多轮读仓重读 PRD。\n\
2. 禁止臆造；每条保留原文溯源、可测试验收标准及 `suggested_end` / `suggested_module`（跨端用 ` / ` 分隔）。\n\
3. 仅输出单个 ```json 代码块：\n\
```json\n\
{\"summary\":\"核心目标\",\"items\":[{\"code\":\"REQ-01\",\"title\":\"标题\",\"description\":\"规则与边界\",\"acceptance_criteria\":[\"条件\"],\"source_quote\":\"原文\",\"source_anchor\":\"章节\",\"suggested_end\":\"端\",\"suggested_module\":\"模块\",\"priority\":\"P0|P1|P2|P3\"}]}\n\
```";

/// 导入到本机内存的需求文档（未确认前不落库、绝不上传 Hub）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportedRequirementDoc {
    pub source_kind: RequirementSourceKind,
    pub source_title: String,
    pub source_ref: String,
    pub source_url: Option<String>,
    pub content: String,
    pub char_count: usize,
    pub truncated: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// 本机只读拆解解析后的结果（仅用于人工确认闸展示，未落库）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecompositionResult {
    pub summary: String,
    pub items: Vec<RequirementDraftItem>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// 从本机文件导入需求文档（支持 `.md/.markdown/.txt/.docx/.html/.htm/.json/.yaml/.yml/.csv`）。
pub fn import_local_file(path: &Path) -> Result<ImportedRequirementDoc, String> {
    if !path.is_file() {
        return Err(format!("文件不存在或不是普通文件：{}", path.display()));
    }
    let meta = std::fs::metadata(path).map_err(|e| format!("读取文件信息失败：{e}"))?;
    if meta.len() == 0 {
        return Err("所选需求文档为空文件".into());
    }
    if meta.len() > MAX_LOCAL_DOC_BYTES {
        return Err(format!(
            "文件体积过大（{} MB），单次导入上限 5 MB，请拆分为较小文档或导出为 Markdown 后重试",
            meta.len() / (1024 * 1024)
        ));
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("requirement.md")
        .to_string();
    let stem = path
        .file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or(&file_name)
        .to_string();

    let mut warnings = Vec::new();
    let raw_text = match ext.as_str() {
        "md" | "markdown" | "txt" | "json" | "yaml" | "yml" | "csv" | "rst" | "org" | "" => {
            let bytes = std::fs::read(path).map_err(|e| format!("读取文件失败：{e}"))?;
            if bytes.iter().take(4096).any(|&b| b == 0) {
                return Err("检测到二进制文件内容，请导出为 Markdown / TXT / Word (.docx) 后再导入".into());
            }
            String::from_utf8_lossy(&bytes)
                .trim_start_matches('\u{feff}')
                .to_string()
        }
        "html" | "htm" => {
            let bytes = std::fs::read(path).map_err(|e| format!("读取 HTML 文件失败：{e}"))?;
            strip_html_to_text(&String::from_utf8_lossy(&bytes))
        }
        "docx" => extract_docx_text(path)?,
        "pdf" => {
            return Err("暂不支持直接解析二进制 PDF，请将 PDF 复制/另存为 Markdown、TXT 或 Word (.docx) 后导入".into());
        }
        other => {
            return Err(format!(
                "暂不支持 `.{other}` 格式，请使用 `.md` / `.txt` / `.docx` / `.html` / `.json` / `.yaml` / `.csv`"
            ));
        }
    };

    let cleaned = normalize_newlines(&raw_text);
    if cleaned.trim().is_empty() {
        return Err("未能从所选文件中提取出有效文本内容".into());
    }

    let (content, char_count, truncated) = bound_text(&cleaned, MAX_IMPORTED_CHARS);
    if truncated {
        warnings.push(format!("文档较长，已截断保留前 {MAX_IMPORTED_CHARS} 字用于本机拆解"));
    }

    // 若首行是一级标题则优先取作文档标题
    let inferred_title = content
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .and_then(|l| l.strip_prefix("# "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(stem);

    Ok(ImportedRequirementDoc {
        source_kind: RequirementSourceKind::LocalFile,
        source_title: inferred_title,
        source_ref: file_name,
        source_url: None,
        content,
        char_count,
        truncated,
        warnings,
    })
}

/// 将任意已获取的纯文本/Markdown 组装为 `ImportedRequirementDoc`（用于飞书文档导入或手工粘贴）。
pub fn build_imported_doc(
    source_kind: RequirementSourceKind,
    source_title: impl Into<String>,
    source_ref: impl Into<String>,
    source_url: Option<String>,
    raw_text: &str,
    mut warnings: Vec<String>,
) -> Result<ImportedRequirementDoc, String> {
    let cleaned = normalize_newlines(raw_text);
    if cleaned.trim().is_empty() {
        return Err("需求文档正文为空，无法拆解".into());
    }
    let (content, char_count, truncated) = bound_text(&cleaned, MAX_IMPORTED_CHARS);
    if truncated {
        warnings.push(format!("文档较长，已截断保留前 {MAX_IMPORTED_CHARS} 字用于本机拆解"));
    }
    Ok(ImportedRequirementDoc {
        source_kind,
        source_title: source_title.into(),
        source_ref: source_ref.into(),
        source_url,
        content,
        char_count,
        truncated,
        warnings,
    })
}

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn bound_text(s: &str, max_chars: usize) -> (String, usize, bool) {
    let total = s.chars().count();
    if total <= max_chars {
        (s.to_string(), total, false)
    } else {
        (s.chars().take(max_chars).collect(), total, true)
    }
}

/// 从 `.docx` 压缩包中提取 `word/document.xml` 并转为可读纯文本（零额外 crate 依赖，跨 macOS/Linux/Windows）。
fn extract_docx_text(path: &Path) -> Result<String, String> {
    let xml = read_docx_xml(path)?;
    Ok(extract_word_xml_text(&xml))
}

fn read_docx_xml(path: &Path) -> Result<String, String> {
    // 1. 优先 bsdtar（macOS / Windows 10+ / 多数 Linux 自带）
    if let Ok(out) = Command::new("tar")
        .arg("-xOf")
        .arg(path)
        .arg("word/document.xml")
        .output()
        && out.status.success()
        && !out.stdout.is_empty()
    {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    // 2. 回退 unzip -p（部分最小化 Linux 发行版）
    if let Ok(out) = Command::new("unzip")
        .arg("-p")
        .arg(path)
        .arg("word/document.xml")
        .output()
        && out.status.success()
        && !out.stdout.is_empty()
    {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err("解析 .docx 失败：未能提取 word/document.xml，请确认文件未损坏或另存为 Markdown 后导入".into())
}

/// 将 Word OOXML (`word/document.xml`) 转换为带段落与换行的纯文本。
pub fn extract_word_xml_text(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len() / 4);
    let mut chars = xml.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '<' {
            let mut tag = String::new();
            for tc in chars.by_ref() {
                if tc == '>' {
                    break;
                }
                tag.push(tc);
            }
            let t = tag.trim();
            if t.starts_with("/w:p") || t.starts_with("/w:tr") || t.starts_with("w:br") {
                out.push('\n');
            } else if t.starts_with("w:tab") || t.starts_with("/w:tc") {
                out.push('\t');
            }
        } else {
            out.push(c);
        }
    }
    let decoded = unescape_xml_entities(&out);
    decoded
        .lines()
        .map(|l| l.trim_end())
        .collect::<Vec<_>>()
        .join("\n")
}

/// 去除 HTML 标签与脚本样式块，保留段落结构。
pub fn strip_html_to_text(html: &str) -> String {
    let re_script = Regex::new(r"(?is)<(script|style|noscript)[^>]*>.*?</(script|style|noscript)>").unwrap();
    let without_scripts = re_script.replace_all(html, "\n");
    let re_block = Regex::new(r"(?i)</?(p|div|br|li|tr|h[1-6]|section|article|blockquote)[^>]*>").unwrap();
    let with_breaks = re_block.replace_all(&without_scripts, "\n");
    let re_tags = Regex::new(r"(?s)<[^>]+>").unwrap();
    let plain = re_tags.replace_all(&with_breaks, "");
    let decoded = unescape_xml_entities(&plain);
    let mut lines = Vec::new();
    let mut prev_empty = false;
    for l in decoded.lines() {
        let t = l.trim();
        if t.is_empty() {
            if !prev_empty {
                lines.push(String::new());
            }
            prev_empty = true;
        } else {
            lines.push(t.to_string());
            prev_empty = false;
        }
    }
    lines.join("\n").trim().to_string()
}

fn unescape_xml_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// 组装发送给本机只读 Agent 的拆解提示词（结合本机已探测端、目录与知识库目录，不上传 Hub）。
pub fn build_decompose_prompt(
    project_name: &str,
    local_root: Option<&Path>,
    overlays: &[knowledge::KbOverlay],
    ends: &[history::HistoryEnd],
    doc: &ImportedRequirementDoc,
    extra_instructions: Option<&str>,
) -> String {
    let mut out = String::new();
    out.push_str(&format!("当前项目：{project_name}\n"));
    out.push_str(&format!("需求文档标题：{}\n", doc.source_title));
    out.push_str(&format!(
        "文档来源：{}\n",
        match doc.source_kind {
            RequirementSourceKind::LocalFile => format!("本机文件（{}）", doc.source_ref),
            RequirementSourceKind::FeishuDoc => doc
                .source_url
                .as_deref()
                .map(|u| format!("飞书文档（{u}）"))
                .unwrap_or_else(|| format!("飞书文档（{}）", doc.source_ref)),
        }
    ));

    if !ends.is_empty() {
        out.push_str("\n## 项目已识别端与路径\n");
        let mut used = 0usize;
        for end in ends.iter().take(16) {
            let line = format!("- {}（{}：{}）\n", end.name, end.id, end.paths.join(", "));
            let tok = knowledge::estimate_tokens(&line);
            if used + tok > 200 && used > 0 {
                break;
            }
            used += tok;
            out.push_str(&line);
        }
    } else if local_root.is_none() {
        out.push_str("\n（免仓库模式：请结合需求与共享架构索引建议端与模块，如前端/后端/桌面端/小程序。）\n");
    }

    if let Some(root) = local_root.filter(|p| p.is_dir()) {
        let dirs = history::list_repo_dirs(root);
        if !dirs.is_empty() {
            let mut preview = Vec::new();
            let mut used = 0usize;
            for d in dirs.iter().take(28) {
                let tok = knowledge::estimate_tokens(d) + 2;
                if used + tok > 150 && !preview.is_empty() {
                    break;
                }
                used += tok;
                preview.push(d.as_str());
            }
            out.push_str(&format!("\n## 仓库主要目录\n{}\n", preview.join("、")));
        }
    }

    // INJ-04：按 PRD 词元筛选 Top-10 架构/契约索引（≤ 250 tok）与精简 overview 模块表（≤ 300 tok），剔除流水/快照
    let (overview_anchor, kb_index) = knowledge::select_decompose_context(local_root, overlays, &doc.content, 10, 300, 250);
    if let Some(ov) = overview_anchor {
        out.push_str("\n## 项目模块概览\n");
        out.push_str(&ov);
        out.push('\n');
    }
    if !kb_index.is_empty() {
        out.push_str("\n## 相关架构与契约索引（Top-10）\n");
        for (path, title, cat) in kb_index {
            out.push_str(&format!("- `{path}`：{title}（{cat}）\n"));
        }
    }

    if let Some(extra) = extra_instructions.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(&format!("\n## 拆解补充要求\n{extra}\n"));
    }

    let (doc_body, _, cut) = bound_text(&doc.content, PROMPT_DOC_MAX_CHARS);
    out.push_str("\n## 待拆解的需求文档原文\n");
    if cut {
        out.push_str("（注：原文超出单轮上下文限制，已截断至前 48000 字）\n");
    }
    out.push_str("```markdown\n");
    out.push_str(&doc_body);
    out.push_str("\n```\n\n");
    out.push_str("请基于上述端映射与索引单轮直接输出完整 ```json 代码块，无需额外读仓或附加解释。");
    out
}

/// 从本机 Agent 流式输出中稳健解析标准需求条目。
pub fn parse_agent_decomposition(
    raw: &str,
    source_title: &str,
    source_url: Option<&str>,
) -> Result<DecompositionResult, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Agent 未输出有效拆解内容".into());
    }

    let candidates = extract_json_candidates(trimmed);
    let mut parsed: Option<Value> = None;
    for cand in candidates {
        if let Ok(v) = serde_json::from_str::<Value>(&cand) {
            parsed = Some(v);
            break;
        }
    }
    let val = parsed.ok_or_else(|| {
        "未能从 Agent 输出中解析出标准 JSON（请确认输出包含 ```json 代码块，或改用「快速结构拆解」）".to_string()
    })?;

    let (summary, arr) = match val {
        Value::Object(ref map) => {
            let summary = map
                .get("summary")
                .or_else(|| map.get("概述"))
                .or_else(|| map.get("摘要"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let list = map
                .get("items")
                .or_else(|| map.get("requirements"))
                .or_else(|| map.get("entries"))
                .or_else(|| map.get("条目"))
                .and_then(Value::as_array)
                .cloned()
                .ok_or_else(|| "拆解 JSON 缺少 `items` 数组".to_string())?;
            (summary, list)
        }
        Value::Array(arr) => (String::new(), arr),
        _ => return Err("拆解 JSON 根节点需为对象或数组".into()),
    };

    let mut items = Vec::new();
    let mut warnings = Vec::new();
    let mut used_codes = std::collections::HashSet::new();

    for (idx, row) in arr.iter().enumerate() {
        let Some(obj) = row.as_object() else {
            continue;
        };
        let get_str = |keys: &[&str]| -> String {
            for k in keys {
                if let Some(v) = obj.get(*k) {
                    if let Some(s) = v.as_str() {
                        let t = s.trim();
                        if !t.is_empty() {
                            return t.to_string();
                        }
                    } else if let Some(arr) = v.as_array() {
                        let joined = arr
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(" / ");
                        if !joined.is_empty() {
                            return joined;
                        }
                    }
                }
            }
            String::new()
        };

        let title = get_str(&["title", "标题", "name", "需求标题"]);
        if title.is_empty() {
            warnings.push(format!("已跳过第 {} 条无标题条目", idx + 1));
            continue;
        }
        let mut code = get_str(&["code", "编号", "req_id", "id"]);
        if code.is_empty() || used_codes.contains(&code) {
            let mut n = items.len() + 1;
            loop {
                let c = format!("REQ-{n:02}");
                if !used_codes.contains(&c) {
                    code = c;
                    break;
                }
                n += 1;
            }
        }
        used_codes.insert(code.clone());

        let description = get_str(&["description", "desc", "说明", "描述", "详情", "需求说明"]);
        let acceptance_criteria = extract_string_list(
            obj.get("acceptance_criteria")
                .or_else(|| obj.get("acceptance"))
                .or_else(|| obj.get("criteria"))
                .or_else(|| obj.get("验收标准"))
                .or_else(|| obj.get("验收条件")),
        );
        let source_quote = get_str(&["source_quote", "source", "quote", "原文溯源", "原文摘录", "原文"]);
        let source_anchor = {
            let a = get_str(&["source_anchor", "anchor", "section", "章节", "原文定位"]);
            if !a.is_empty() {
                Some(a)
            } else if let Some(u) = source_url.filter(|s| !s.is_empty()) {
                Some(format!("{source_title} ({u})"))
            } else if !source_title.trim().is_empty() {
                Some(source_title.trim().to_string())
            } else {
                None
            }
        };
        let suggested_end = get_str(&["suggested_end", "end", "ends", "建议端", "归属端"]);
        let suggested_module = get_str(&["suggested_module", "module", "modules", "建议模块", "模块"]);
        let priority = normalize_priority(&get_str(&["priority", "优先级"]));

        items.push(RequirementDraftItem {
            code,
            title,
            description,
            acceptance_criteria,
            source_quote,
            source_anchor,
            suggested_end,
            suggested_module,
            priority,
            dispatch_mode: RequirementDispatchMode::Pool,
            assignee_user_id: None,
            assignee_name: None,
            assignee_open_id: None,
        });
    }

    if items.is_empty() {
        return Err("未解析出任何有效的需求条目".into());
    }

    Ok(DecompositionResult {
        summary: if summary.is_empty() {
            format!("已从「{source_title}」拆解出 {} 条标准需求", items.len())
        } else {
            summary
        },
        items,
        warnings,
    })
}

fn extract_string_list(val: Option<&Value>) -> Vec<String> {
    let Some(v) = val else {
        return Vec::new();
    };
    match v {
        Value::Array(arr) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().trim_start_matches(['-', '*', '•', ' ']).trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        Value::String(s) => s
            .lines()
            .map(|l| l.trim().trim_start_matches(['-', '*', '•', ' ']).trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn extract_json_candidates(raw: &str) -> Vec<String> {
    let mut cands = Vec::new();
    // 1. 优先提取最后一个 ```json ... ``` 或 ``` ... ``` 代码块
    let fence_re = Regex::new(r"(?s)```(?:json|JSON)?\s*\n(.*?)\n```").unwrap();
    let mut fenced: Vec<String> = fence_re
        .captures_iter(raw)
        .filter_map(|c| c.get(1).map(|m| m.as_str().trim().to_string()))
        .collect();
    fenced.reverse();
    cands.extend(fenced);

    // 2. 直接整体尝试
    cands.push(raw.trim().to_string());

    // 3. 提取最外层 `{ ... }` 或 `[ ... ]`
    if let (Some(s), Some(e)) = (raw.find('{'), raw.rfind('}'))
        && e > s
    {
        cands.push(raw[s..=e].to_string());
    }
    if let (Some(s), Some(e)) = (raw.find('['), raw.rfind(']'))
        && e > s
    {
        cands.push(raw[s..=e].to_string());
    }
    cands
}

/// 免 Agent 确定性快速结构拆解：按 Markdown 标题 / 编号段落切分并自动提取验收标准、原文溯源与端/模块建议。
pub fn decompose_deterministic(
    doc: &ImportedRequirementDoc,
    ends: &[history::HistoryEnd],
) -> DecompositionResult {
    let heading_re = Regex::new(r"^(#{2,4})\s+(.+?)\s*$").unwrap();
    let numbered_re = Regex::new(r"^(?:(\d+(?:\.\d+)*)[.、)\s]+|([一二三四五六七八九十]+)[、.]\s*)(.+)$").unwrap();

    struct Section {
        heading: String,
        lines: Vec<String>,
    }

    let mut sections: Vec<Section> = Vec::new();
    let mut cur: Option<Section> = None;

    for raw_line in doc.content.lines() {
        let trimmed = raw_line.trim();
        if let Some(caps) = heading_re.captures(trimmed) {
            if let Some(prev) = cur.take() {
                sections.push(prev);
            }
            let h = caps[2].trim().trim_end_matches('#').trim().to_string();
            cur = Some(Section { heading: h, lines: Vec::new() });
            continue;
        }
        if cur.is_none()
            && let Some(caps) = numbered_re.captures(trimmed)
        {
            let h = caps[3].trim().to_string();
            if h.chars().count() >= 3 && h.chars().count() <= 80 {
                cur = Some(Section { heading: h, lines: Vec::new() });
                continue;
            }
        }
        if let Some(ref mut sec) = cur {
            sec.lines.push(raw_line.to_string());
        } else if !trimmed.is_empty() && !trimmed.starts_with("# ") {
            cur = Some(Section {
                heading: doc.source_title.clone(),
                lines: vec![raw_line.to_string()],
            });
        }
    }
    if let Some(prev) = cur {
        sections.push(prev);
    }

    // 过滤纯目录或空章节；若无二级标题则按空行分段
    sections.retain(|s| !s.heading.trim().is_empty() && s.lines.iter().any(|l| !l.trim().is_empty()));
    if sections.is_empty() {
        for (idx, para) in doc
            .content
            .split("\n\n")
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .enumerate()
        {
            let first: String = para.lines().next().unwrap_or("").trim().trim_start_matches("# ").chars().take(48).collect();
            sections.push(Section {
                heading: if first.is_empty() { format!("需求项 {}", idx + 1) } else { first },
                lines: para.lines().map(str::to_string).collect(),
            });
        }
    }

    let mut items = Vec::new();
    for (idx, sec) in sections.into_iter().take(40).enumerate() {
        let body = sec.lines.join("\n").trim().to_string();
        let mut acceptance = Vec::new();
        let mut desc_lines = Vec::new();
        for l in sec.lines.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            let clean = l.trim_start_matches(['-', '*', '•', ' ']).trim();
            let is_ac = l.starts_with("- [")
                || clean.starts_with("验收")
                || clean.contains("验收标准")
                || clean.contains("需支持")
                || clean.contains("应支持")
                || clean.contains("必须")
                || clean.contains("预期")
                || clean.contains("返回")
                || clean.contains("提示");
            if is_ac && acceptance.len() < 6 {
                let item = clean
                    .trim_start_matches("[ ]")
                    .trim_start_matches("[x]")
                    .trim_start_matches("验收标准：")
                    .trim_start_matches("验收标准:")
                    .trim_start_matches("验收：")
                    .trim_start_matches("验收:")
                    .trim();
                if !item.is_empty() && !acceptance.iter().any(|x| x == item) {
                    acceptance.push(item.to_string());
                }
            } else {
                desc_lines.push(clean.to_string());
            }
        }
        if acceptance.is_empty() {
            acceptance.push(format!("完成「{}」的核心功能并通过对应验证测试", sec.heading));
        }

        let combined_for_match = format!("{} {}", sec.heading, body);
        let (suggested_end, suggested_module) = infer_end_and_module(&combined_for_match, ends);
        let priority = infer_priority(&combined_for_match);
        let quote: String = body.chars().take(280).collect();

        items.push(RequirementDraftItem {
            code: format!("REQ-{:02}", idx + 1),
            title: sec.heading.chars().take(64).collect(),
            description: desc_lines.into_iter().take(8).collect::<Vec<_>>().join("\n"),
            acceptance_criteria: acceptance,
            source_quote: quote,
            source_anchor: Some(match doc.source_url.as_deref() {
                Some(u) if !u.is_empty() => format!("{} · {} ({u})", doc.source_title, sec.heading),
                _ => format!("{} · {}", doc.source_title, sec.heading),
            }),
            suggested_end,
            suggested_module,
            priority,
            dispatch_mode: RequirementDispatchMode::Pool,
            assignee_user_id: None,
            assignee_name: None,
            assignee_open_id: None,
        });
    }

    DecompositionResult {
        summary: format!(
            "已按文档结构从「{}」快速拆解出 {} 条待确认需求（可在确认闸内编辑、删改或合并）",
            doc.source_title,
            items.len()
        ),
        items,
        warnings: doc.warnings.clone(),
    }
}

fn infer_priority(text: &str) -> String {
    let low = text.to_ascii_lowercase();
    if low.contains("p0") || text.contains("紧急") || text.contains("阻塞") || text.contains("核心必做") {
        "P0".into()
    } else if low.contains("p2") || text.contains("优化") || text.contains("二期") {
        "P2".into()
    } else if low.contains("p3") || text.contains("可选") || text.contains("远期") {
        "P3".into()
    } else {
        "P1".into()
    }
}

fn infer_end_and_module(text: &str, ends: &[history::HistoryEnd]) -> (String, String) {
    let low = text.to_ascii_lowercase();
    let mut matched_ends = Vec::new();
    let mut matched_mods = Vec::new();

    for end in ends {
        let name_low = end.name.to_ascii_lowercase();
        let id_low = end.id.to_ascii_lowercase();
        let path_hit = end.paths.iter().any(|p| {
            let leaf = p.rsplit('/').next().unwrap_or(p).to_ascii_lowercase();
            leaf.len() >= 3 && low.contains(&leaf)
        });
        if (!name_low.is_empty() && low.contains(&name_low))
            || (id_low.len() >= 3 && low.contains(&id_low))
            || path_hit
        {
            if !matched_ends.contains(&end.name) {
                matched_ends.push(end.name.clone());
            }
            if let Some(first_path) = end.paths.first()
                && !matched_mods.contains(first_path)
            {
                matched_mods.push(first_path.clone());
            }
        }
    }

    if matched_ends.is_empty() {
        for (kws, label) in [
            (&["接口", "api", "数据库", "后端", "服务", "hub", "回调", "webhook", "同步"][..], "后端"),
            (&["页面", "按钮", "弹窗", "ui", "前端", "界面", "列表", "桌面", "交互"][..], "桌面端 / 前端"),
            (&["小程序", "app", "移动端", "ios", "android"][..], "移动端"),
        ] {
            if kws.iter().any(|k| low.contains(k)) && !matched_ends.iter().any(|e| e == label) {
                matched_ends.push(label.to_string());
            }
        }
    }

    if matched_mods.is_empty() {
        for (kws, m) in [
            (&["飞书", "多维表", "bitable", "feishu"][..], "feishu"),
            (&["胶囊", "认领", "capsule", "待认领"][..], "capsules"),
            (&["知识库", "文档", "kb", "wiki"][..], "knowledge-base"),
            (&["登录", "权限", "鉴权", "auth", "token"][..], "auth"),
            (&["订单", "支付", "order", "pay"][..], "order"),
        ] {
            if kws.iter().any(|k| low.contains(k)) {
                matched_mods.push(m.to_string());
                break;
            }
        }
    }

    (
        if matched_ends.is_empty() {
            "待定端".into()
        } else {
            matched_ends.join(" / ")
        },
        if matched_mods.is_empty() {
            "待定模块".into()
        } else {
            matched_mods.join(" / ")
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_local_markdown_and_html_files() {
        let dir = tempfile::tempdir().unwrap();
        let md_path = dir.path().join("prd.md");
        std::fs::write(
            &md_path,
            "# 订单退款二期\n\n## 1. 退款申请\n用户可提交部分退款。\n- 验收标准：金额不得大于实付金额\n",
        )
        .unwrap();
        let doc = import_local_file(&md_path).unwrap();
        assert_eq!(doc.source_kind, RequirementSourceKind::LocalFile);
        assert_eq!(doc.source_title, "订单退款二期");
        assert_eq!(doc.source_ref, "prd.md");
        assert!(doc.content.contains("部分退款"));

        let html_path = dir.path().join("spec.html");
        std::fs::write(
            &html_path,
            "<html><head><style>body{color:red}</style></head><body><h1>需求说明</h1><p>支持导出 CSV &amp; Excel</p></body></html>",
        )
        .unwrap();
        let hdoc = import_local_file(&html_path).unwrap();
        assert!(hdoc.content.contains("支持导出 CSV & Excel"));
        assert!(!hdoc.content.contains("color:red"));
    }

    #[test]
    fn extracts_word_xml_text_cleanly() {
        let xml = r#"<w:document><w:body><w:p><w:r><w:t>一、登录改版</w:t></w:r></w:p><w:p><w:r><w:t>支持短信 &amp; 扫码</w:t></w:r></w:p></w:body></w:document>"#;
        let text = extract_word_xml_text(xml);
        assert!(text.contains("一、登录改版\n支持短信 & 扫码"), "text={text}");
    }

    #[test]
    fn parses_agent_json_with_code_fence_and_aliases() {
        let raw = r#"
好的，下面是拆解结果：
```json
{
  "summary": "拆解出 2 条核心需求",
  "items": [
    {
      "code": "REQ-01",
      "title": "飞书文档导入与只读拆解",
      "description": "支持导入飞书云文档并在本机只读拆解",
      "acceptance_criteria": ["支持粘贴飞书链接", "不上传原文到 Hub"],
      "source_quote": "需求文档支持本地文件与飞书文档导入",
      "source_anchor": "§1 导入",
      "suggested_end": "桌面端",
      "suggested_module": "requirements",
      "priority": "P0"
    },
    {
      "标题": "确认后写飞书多维表并入待认领池",
      "验收标准": "确认后生成胶囊\n认领后回写处理中",
      "原文溯源": "确认后写飞书多维表并映射为定向胶囊或待认领池",
      "建议端": "后端",
      "建议模块": "feishu_sync",
      "优先级": "重要"
    }
  ]
}
```
"#;
        let res = parse_agent_decomposition(raw, "需求流程①", None).unwrap();
        assert_eq!(res.items.len(), 2);
        assert_eq!(res.items[0].code, "REQ-01");
        assert_eq!(res.items[0].priority, "P0");
        assert_eq!(res.items[0].acceptance_criteria.len(), 2);
        assert_eq!(res.items[1].code, "REQ-02");
        assert_eq!(res.items[1].priority, "P1");
        assert_eq!(res.items[1].acceptance_criteria, vec!["确认后生成胶囊", "认领后回写处理中"]);
        assert_eq!(res.items[1].suggested_module, "feishu_sync");
    }

    #[test]
    fn deterministic_decomposition_extracts_sections_criteria_and_ends() {
        let doc = build_imported_doc(
            RequirementSourceKind::LocalFile,
            "协作平台改版",
            "prd.md",
            None,
            "# 协作平台改版\n\n## 飞书多维表状态回写\n认领和完成胶囊后需要同步回写飞书。\n- 验收标准：认领后状态变为处理中\n- 必须支持手动重试回写\n\n## 桌面端确认闸界面\n提供编辑、删改与合并条目按钮。\n- 预期：未确认前不落库不分发\n",
            Vec::new(),
        )
        .unwrap();
        let ends = vec![
            history::HistoryEnd {
                id: "hub".into(),
                name: "Hub 后端".into(),
                paths: vec!["crates/devpulse-hub".into()],
                role: "backend".into(),
                auto: true,
            },
            history::HistoryEnd {
                id: "desktop".into(),
                name: "桌面端".into(),
                paths: vec!["apps/desktop".into()],
                role: "desktop".into(),
                auto: true,
            },
        ];
        let res = decompose_deterministic(&doc, &ends);
        assert_eq!(res.items.len(), 2);
        assert_eq!(res.items[0].code, "REQ-01");
        assert!(res.items[0].acceptance_criteria.iter().any(|c| c.contains("处理中")));
        assert_eq!(res.items[0].suggested_module, "feishu");
        assert_eq!(res.items[1].code, "REQ-02");
        assert_eq!(res.items[1].suggested_end.contains("桌面端"), true);
        assert!(res.items[1].source_quote.contains("合并条目"));
    }

    #[test]
    fn decompose_prompt_ranks_top10_arch_contract_and_caps_auxiliary_budget() {
        let dir = std::env::temp_dir().join(format!("dp-req-prompt-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(dir.join("docs/architecture")).unwrap();
        std::fs::create_dir_all(dir.join("docs/contracts")).unwrap();
        std::fs::create_dir_all(dir.join("docs/changes")).unwrap();
        std::fs::write(dir.join("docs/overview.md"), "# 概览\n\n## 模块\n- 飞书同步模块\n- 结算中心模块\n").unwrap();
        std::fs::write(
            dir.join("docs/architecture/feishu-sync.md"),
            "---\ncategory: architecture\ntags: [飞书, 多维表]\n---\n# 飞书多维表同步架构\n\n核心状态回写。\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("docs/contracts/feishu-webhook.md"),
            "---\ncategory: contract\ntags: [飞书, 回调]\n---\n# 飞书回调契约\n\n签名校验。\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("docs/changes/2026-12-worklog.md"),
            "---\ncategory: guide\n---\n# 历史流水\n\n飞书多维表流水记录。\n",
        )
        .unwrap();
        for i in 1..=15 {
            std::fs::write(
                dir.join(format!("docs/architecture/other-{i:02}.md")),
                format!("---\ncategory: architecture\n---\n# 其他架构 {i:02}\n\n常规说明。\n"),
            )
            .unwrap();
        }

        let doc = build_imported_doc(
            RequirementSourceKind::LocalFile,
            "飞书多维表状态回写需求",
            "prd.md",
            None,
            "# 飞书多维表状态回写\n\n支持飞书回调与多维表同步。",
            Vec::new(),
        )
        .unwrap();
        let prompt = build_decompose_prompt("DevPulse", Some(&dir), &[], &[], &doc, None);
        assert!(prompt.contains("feishu-sync.md"));
        assert!(prompt.contains("feishu-webhook.md"));
        assert!(!prompt.contains("2026-12-worklog.md"), "流水文档不得进入需求拆解索引");
        assert!(prompt.contains("单轮直接输出"));
        assert!(knowledge::estimate_tokens(DECOMPOSE_SYSTEM_PROMPT) <= 280);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
