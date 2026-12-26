//! Codex `config.toml` 类型诊断、报错行上下文定位、schema 校验、原子备份回滚与交互式修复。
//!
//! 约束：
//! - 仅在用户显式点击修复（或点选「设为 true」/「设为 false」）时写入 `~/.codex/config.toml`；
//! - 仅向本地桌面 UI 返回脱敏后的报错行与前后少量上下文、具体开关路径与原因，敏感凭据值自动打码；
//! - 写入前必须通过 TOML 语法与类型校验（存在本机 Codex 时同步用隔离 `CODEX_HOME` 执行 `codex features list` 校验）；
//! - 写入前先落盘 `.bak` 备份，写入后立即回读与复验，任一环节失败自动回滚原配置。

use std::{
    collections::HashSet,
    fs,
    io::Write,
    ops::Range,
    path::{Path, PathBuf},
    process::Stdio,
    sync::LazyLock,
    time::Duration,
};

use regex::Regex;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use toml_edit::{Document, DocumentMut, Item, Table, TableLike, value};

const IO: &str = "无法读写 Codex 配置，请检查目录权限和可用空间。";
const CHOOSE_HINT: &str = "存在无法自动推断 true/false 的开关项，请在下方直接选择「设为 true」或「设为 false」完成自动备份与修复。";

const TOP_LEVEL_BOOL_KEYS: &[&str] = &[
    "check_for_update_on_startup",
    "hide_agent_reasoning",
    "show_raw_agent_reasoning",
    "disable_paste_burst",
    "suppress_unstable_features_warning",
];

const SINGLE_SECTION_BOOL_KEYS: &[(&str, &[&str])] = &[
    ("analytics", &["enabled"]),
    ("feedback", &["enabled"]),
];

static RE_CONFIG_LINE_COL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)config\.toml[:：]\s*(\d+)(?::(\d+))?").unwrap());
static RE_LINE_COL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bline\s+(\d+)(?:(?:,\s*|\s+)column\s+(\d+))?").unwrap());
static RE_IN_KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"in\s+`([^`]+)`").unwrap());
static RE_SECRET_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(sk-(?:proj-|ant-)?[A-Za-z0-9_-]{10,}|gh[pousr]_[A-Za-z0-9_]{12,}|github_pat_[A-Za-z0-9_]{10,}|glpat-[A-Za-z0-9_-]{10,}|AKIA[0-9A-Z]{16})\b",
    )
    .unwrap()
});
static RE_BEARER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]{6,}").unwrap());
static RE_SECRET_KV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b([A-Za-z0-9_-]*(?:api[_-]?key|secret|token|password|passwd|pwd|private[_-]?key)[A-Za-z0-9_-]*)\s*=\s*("[^"]*"|'[^']*'|[^\s,#}]+)"#,
    )
    .unwrap()
});
static RE_HOME_UNIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"/(?:Users|home)/[^/\s'"`<>]+"#).unwrap());
static RE_HOME_WIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[A-Za-z]:[\\/]Users[\\/][^\\/\s'"`<>]+"#).unwrap());

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodexConfigContextLine {
    pub line_no: usize,
    pub text: String,
    pub is_error_line: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodexConfigIssue {
    pub key_path: String,
    /// `table` | `string` | `integer` | `float` | `array` | `other`
    pub actual_type: String,
    pub actual_type_label: String,
    pub line: Option<usize>,
    pub end_line: Option<usize>,
    pub column: Option<usize>,
    pub inferred_value: Option<bool>,
    pub reason: String,
    #[serde(default)]
    pub context_lines: Vec<CodexConfigContextLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodexConfigBoolChoice {
    pub key_path: String,
    pub value: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodexConfigDiagnosis {
    pub config_path: String,
    pub config_dir: String,
    pub exists: bool,
    /// `ok` | `missing` | `wrong_bool` | `parse_error` | `other_error` | `timeout`
    pub status: String,
    pub issue_keys: Vec<String>,
    pub can_auto_repair: bool,
    #[serde(default)]
    pub can_choose_repair: bool,
    pub summary: String,
    #[serde(default)]
    pub issues: Vec<CodexConfigIssue>,
    #[serde(default)]
    pub error_line: Option<usize>,
    #[serde(default)]
    pub error_column: Option<usize>,
    #[serde(default)]
    pub error_key_path: Option<String>,
    #[serde(default)]
    pub raw_error: Option<String>,
    #[serde(default)]
    pub context_lines: Vec<CodexConfigContextLine>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CodexConfigRepairResult {
    pub config_path: String,
    pub config_dir: String,
    pub backup_file: String,
    pub fixed_keys: Vec<String>,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub remaining_issues: usize,
    pub message: String,
}

pub fn directory() -> Result<PathBuf, String> {
    std::env::var_os("CODEX_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::env::home_dir().map(|p| p.join(".codex")))
        .filter(|p| p.is_absolute())
        .ok_or_else(|| "无法定位 Codex 配置目录".into())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Check {
    Valid,
    WrongBool,
    Other,
}

#[derive(Debug, Clone)]
struct CliCheckResult {
    kind: Check,
    stderr: String,
}

#[derive(Debug, Clone, Default)]
struct ErrorClues {
    line: Option<usize>,
    column: Option<usize>,
    key_path: Option<String>,
    is_bool_error: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PathStep {
    Key(String),
    Index(usize),
}

// Validate with the installed version. In particular, newer Codex versions accept
// structured objects for some features. Do not flatten these based on key names.
async fn check_with_codex_cli(text: &str) -> Result<Option<CliCheckResult>, String> {
    let Some(bin) = crate::codex::locate() else {
        return Ok(None);
    };
    let dir = tempfile::tempdir().map_err(|_| IO)?;
    let mut file = tempfile::Builder::new()
        .tempfile_in(dir.path())
        .map_err(|_| IO)?;
    file.write_all(text.as_bytes()).map_err(|_| IO)?;
    file.persist(dir.path().join("config.toml"))
        .map_err(|_| IO)?;
    let mut cmd = tokio::process::Command::new(&bin.path);
    crate::env::quiet_tokio(&mut cmd)
        .args(["features", "list"])
        .env("PATH", bin.path_env())
        .env("CODEX_HOME", dir.path())
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(8), cmd.output())
        .await
        .map_err(|_| "Codex 校验超时，未写入。".to_string())?
        .map_err(|_| "无法运行 Codex 校验，未写入。".to_string())?;
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let kind = if out.status.success() {
        Check::Valid
    } else if stderr.contains("expected a boolean") || stderr.contains("expected boolean") {
        Check::WrongBool
    } else {
        Check::Other
    };
    Ok(Some(CliCheckResult { kind, stderr }))
}

fn sanitize_error_text(raw: &str) -> String {
    let s = RE_HOME_UNIX.replace_all(raw, "~");
    let s = RE_HOME_WIN.replace_all(&s, "%USERPROFILE%");
    let s = RE_BEARER.replace_all(&s, "$1 [REDACTED]");
    let s = RE_SECRET_TOKEN.replace_all(&s, "[REDACTED_TOKEN]");
    s.trim().to_string()
}

fn redact_context_line(line: &str) -> String {
    let s = RE_BEARER.replace_all(line, "$1 [REDACTED]");
    let s = RE_SECRET_TOKEN.replace_all(&s, "[REDACTED_TOKEN]");
    let s = RE_SECRET_KV.replace_all(&s, "$1 = \"[REDACTED]\"");
    s.into_owned()
}

fn parse_error_clues(text: &str) -> ErrorClues {
    let mut clues = ErrorClues::default();
    if let Some(cap) = RE_CONFIG_LINE_COL.captures(text) {
        clues.line = cap.get(1).and_then(|m| m.as_str().parse::<usize>().ok());
        clues.column = cap.get(2).and_then(|m| m.as_str().parse::<usize>().ok());
    } else if let Some(cap) = RE_LINE_COL.captures(text) {
        clues.line = cap.get(1).and_then(|m| m.as_str().parse::<usize>().ok());
        clues.column = cap.get(2).and_then(|m| m.as_str().parse::<usize>().ok());
    }
    if let Some(cap) = RE_IN_KEY.captures(text) {
        let kp = cap.get(1).map(|m| m.as_str().trim().to_string()).unwrap_or_default();
        if !kp.is_empty() {
            clues.key_path = Some(kp);
        }
    }
    let low = text.to_ascii_lowercase();
    clues.is_bool_error = low.contains("expected a boolean")
        || low.contains("expected boolean")
        || (low.contains("invalid type") && low.contains("boolean"));
    clues
}

fn merge_clues(primary: Option<&str>, secondary: Option<&str>) -> ErrorClues {
    let a = primary.map(parse_error_clues).unwrap_or_default();
    let b = secondary.map(parse_error_clues).unwrap_or_default();
    let key_path = match (a.key_path, b.key_path) {
        (Some(ak), Some(bk)) if ak == "features" && bk.starts_with("features.") => Some(bk),
        (Some(ak), _) => Some(ak),
        (None, bk) => bk,
    };
    ErrorClues {
        line: a.line.or(b.line),
        column: a.column.or(b.column),
        key_path,
        is_bool_error: a.is_bool_error || b.is_bool_error,
    }
}

fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, b) in text.bytes().enumerate() {
        if b == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

fn byte_to_line_col(starts: &[usize], text: &str, offset: usize) -> (usize, usize) {
    let clamped = offset.min(text.len());
    let line_idx = match starts.binary_search(&clamped) {
        Ok(i) => i,
        Err(i) => i.saturating_sub(1),
    };
    let line_start = starts[line_idx];
    let col = text[line_start..clamped].chars().count() + 1;
    (line_idx + 1, col)
}

fn span_to_line_range(starts: &[usize], text: &str, span: Range<usize>) -> (usize, usize, usize) {
    let bytes = text.as_bytes();
    let mut start = span.start.min(bytes.len());
    while start < span.end.min(bytes.len()) && matches!(bytes[start], b'\n' | b'\r') {
        start += 1;
    }
    let mut end = span.end.min(bytes.len());
    while end > start && matches!(bytes[end - 1], b'\n' | b'\r' | b' ' | b'\t') {
        end -= 1;
    }
    let (start_line, start_col) = byte_to_line_col(starts, text, start);
    let end_offset = end.saturating_sub(1).max(start);
    let (end_line, _) = byte_to_line_col(starts, text, end_offset);
    (start_line, end_line.max(start_line), start_col)
}

pub fn extract_context_lines(
    original: &str,
    start_line: usize,
    end_line: usize,
    radius: usize,
) -> Vec<CodexConfigContextLine> {
    let lines: Vec<&str> = original.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }
    let total = lines.len();
    let s = start_line.clamp(1, total);
    let e = end_line.clamp(s, total);
    let from = s.saturating_sub(radius).max(1);
    let to = (e + radius).min(total);

    let mut out = Vec::new();
    if e - s > 9 {
        let head_end = (s + 5).min(e);
        let tail_start = e.saturating_sub(1).max(head_end + 1);
        for ln in from..=head_end {
            out.push(CodexConfigContextLine {
                line_no: ln,
                text: redact_context_line(lines[ln - 1]),
                is_error_line: ln >= s && ln <= e,
            });
        }
        if tail_start > head_end + 1 {
            out.push(CodexConfigContextLine {
                line_no: head_end + 1,
                text: format!("...（已省略中间 {} 行）...", tail_start - head_end - 1),
                is_error_line: false,
            });
        }
        for ln in tail_start..=to {
            out.push(CodexConfigContextLine {
                line_no: ln,
                text: redact_context_line(lines[ln - 1]),
                is_error_line: ln >= s && ln <= e,
            });
        }
    } else {
        for ln in from..=to {
            out.push(CodexConfigContextLine {
                line_no: ln,
                text: redact_context_line(lines[ln - 1]),
                is_error_line: ln >= s && ln <= e,
            });
        }
    }
    out
}

fn format_segment(seg: &str) -> String {
    if !seg.is_empty()
        && seg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        seg.to_string()
    } else {
        let escaped = seg.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    }
}

fn format_key_path(steps: &[PathStep]) -> String {
    let mut out = String::new();
    for step in steps {
        match step {
            PathStep::Key(k) => {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(&format_segment(k));
            }
            PathStep::Index(i) => {
                out.push_str(&format!("[{i}]"));
            }
        }
    }
    out
}

fn parse_key_path(raw: &str) -> Result<Vec<PathStep>, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("开关路径不能为空。".into());
    }
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut steps = Vec::new();
    while i < bytes.len() {
        match bytes[i] {
            b'.' => {
                i += 1;
            }
            b'[' => {
                i += 1;
                let start = i;
                while i < bytes.len() && bytes[i] != b']' {
                    i += 1;
                }
                if i >= bytes.len() {
                    return Err(format!("无效的开关路径：{raw}"));
                }
                let idx = s[start..i]
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| format!("无效的数组索引路径：{raw}"))?;
                steps.push(PathStep::Index(idx));
                i += 1;
            }
            b'"' | b'\'' => {
                let quote = bytes[i];
                i += 1;
                let mut key = String::new();
                let mut closed = false;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && quote == b'"' && i + 1 < bytes.len() {
                        i += 1;
                        key.push(bytes[i] as char);
                        i += 1;
                    } else if bytes[i] == quote {
                        i += 1;
                        closed = true;
                        break;
                    } else {
                        let ch = s[i..].chars().next().unwrap();
                        key.push(ch);
                        i += ch.len_utf8();
                    }
                }
                if !closed || key.is_empty() {
                    return Err(format!("无效的引号开关路径：{raw}"));
                }
                steps.push(PathStep::Key(key));
            }
            _ => {
                let start = i;
                while i < bytes.len() && !matches!(bytes[i], b'.' | b'[') {
                    i += 1;
                }
                let seg = s[start..i].trim();
                if seg.is_empty() {
                    return Err(format!("无效的开关路径：{raw}"));
                }
                steps.push(PathStep::Key(seg.to_string()));
            }
        }
    }
    if steps.is_empty() {
        return Err(format!("无效的开关路径：{raw}"));
    }
    Ok(steps)
}

fn combine_spans(a: Option<Range<usize>>, b: Option<Range<usize>>) -> Option<Range<usize>> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.start.min(y.start)..x.end.max(y.end)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn item_full_span(key_span: Option<Range<usize>>, item: &Item) -> Option<Range<usize>> {
    let mut sp = combine_spans(key_span, item.span());
    if let Some(tbl) = item.as_table() {
        for (ck, citem) in tbl.iter() {
            let ck_span = tbl.key(ck).and_then(|k| k.span());
            sp = combine_spans(sp, item_full_span(ck_span, citem));
        }
    }
    sp
}

fn lookup_item_and_span<'a>(
    doc: &'a Document<String>,
    steps: &[PathStep],
) -> Option<(&'a Item, Option<Range<usize>>)> {
    let mut cur_table: Option<&Table> = Some(doc.as_table());
    let mut cur_item: Option<&Item> = None;
    let mut last_span: Option<Range<usize>> = None;

    for (idx, step) in steps.iter().enumerate() {
        let is_last = idx + 1 == steps.len();
        match step {
            PathStep::Key(k) => {
                if let Some(tbl) = cur_table {
                    let (key, item) = tbl.get_key_value(k)?;
                    let sp = item_full_span(key.span(), item);
                    if is_last {
                        return Some((item, sp));
                    }
                    last_span = sp;
                    cur_table = item.as_table();
                    cur_item = Some(item);
                } else if let Some(item) = cur_item {
                    if let Some(inline) = item.as_inline_table() {
                        let (key, val) = inline.get_key_value(k)?;
                        let sp = item_full_span(key.span(), val);
                        if is_last {
                            return Some((val, sp));
                        }
                        last_span = sp;
                        cur_table = val.as_table();
                        cur_item = Some(val);
                        continue;
                    }
                    let sub = item.get(k)?;
                    let sp = item_full_span(None, sub).or(last_span.clone());
                    if is_last {
                        return Some((sub, sp));
                    }
                    last_span = sp;
                    cur_table = sub.as_table();
                    cur_item = Some(sub);
                } else {
                    return None;
                }
            }
            PathStep::Index(arr_idx) => {
                let item = cur_item?;
                let arr = item.as_array_of_tables()?;
                let tbl = arr.get(*arr_idx)?;
                last_span = tbl.span().or(last_span);
                cur_table = Some(tbl);
                cur_item = None;
            }
        }
    }
    None
}

struct ResolvedValue<'a>(&'a Item, Option<Range<usize>>);

impl<'a> ResolvedValue<'a> {
    fn is_bool(&self) -> bool {
        self.0.is_bool()
    }

    fn span(&self) -> Option<Range<usize>> {
        self.1.clone()
    }

    fn actual_type(&self) -> (&'static str, &'static str) {
        if self.0.is_table_like() {
            ("table", "表（map）")
        } else if self.0.is_str() {
            ("string", "字符串")
        } else if self.0.is_integer() {
            ("integer", "整数")
        } else if self.0.is_float() {
            ("float", "小数")
        } else if self.0.is_array() || self.0.is_array_of_tables() {
            ("array", "数组")
        } else {
            ("other", "非布尔值")
        }
    }

    fn is_empty_table(&self) -> bool {
        self.0.as_table_like().is_some_and(|t| t.is_empty())
    }

    fn inferred_bool(&self) -> Option<bool> {
        boolean_from_misshaped_item(self.0)
    }
}

fn resolve_value<'a>(doc: &'a Document<String>, steps: &[PathStep]) -> Option<ResolvedValue<'a>> {
    lookup_item_and_span(doc, steps).map(|(item, sp)| ResolvedValue(item, sp))
}

fn boolean_from_misshaped_item(item: &Item) -> Option<bool> {
    if let Some(t) = item.as_table_like() {
        if t.len() != 1 {
            return None;
        }
        let v = t.get("enabled").or_else(|| t.get("value"))?;
        return v.as_bool().or_else(|| v.as_str()?.parse().ok());
    }
    item.as_str()?.parse().ok()
}

fn set_bool_at_path(doc: &mut DocumentMut, steps: &[PathStep], target: bool) -> Result<(), String> {
    if steps.is_empty() {
        return Err("开关路径不能为空。".into());
    }
    if steps.len() == 1 {
        let PathStep::Key(k) = &steps[0] else {
            return Err("顶层路径必须是键名。".into());
        };
        if doc.get(k).is_none() {
            return Err(format!("配置中未找到开关项 `{k}`，可能已被修改，请重新检查。"));
        }
        doc[k] = value(target);
        return Ok(());
    }

    let (parent_steps, last_step) = steps.split_at(steps.len() - 1);
    let PathStep::Key(leaf_key) = &last_step[0] else {
        return Err("目标开关必须是键名。".into());
    };

    // 遍历到父表（支持普通 Table、ArrayOfTables 元素与 InlineTable）
    let mut cur_item: &mut Item = doc.as_item_mut();
    for (step_idx, step) in parent_steps.iter().enumerate() {
        match step {
            PathStep::Key(k) => match cur_item {
                Item::Table(t) => {
                    cur_item = t.get_mut(k).ok_or_else(|| {
                        format!("配置中未找到开关路径 `{}`。", format_key_path(steps))
                    })?;
                }
                Item::Value(toml_edit::Value::InlineTable(inline)) => {
                    let mut cur_inline = inline
                        .get_mut(k)
                        .and_then(|v| v.as_inline_table_mut())
                        .ok_or_else(|| {
                            format!("配置中未找到开关路径 `{}`。", format_key_path(steps))
                        })?;
                    for rem in &parent_steps[step_idx + 1..] {
                        let PathStep::Key(rk) = rem else {
                            return Err(format!("不支持的开关路径 `{}`。", format_key_path(steps)));
                        };
                        cur_inline = cur_inline
                            .get_mut(rk)
                            .and_then(|v| v.as_inline_table_mut())
                            .ok_or_else(|| {
                                format!("配置中未找到开关路径 `{}`。", format_key_path(steps))
                            })?;
                    }
                    let slot = cur_inline.get_mut(leaf_key).ok_or_else(|| {
                        format!("配置中未找到开关路径 `{}`。", format_key_path(steps))
                    })?;
                    *slot = toml_edit::Value::from(target);
                    return Ok(());
                }
                _ => {
                    return Err(format!("配置路径 `{}` 不是表结构。", format_key_path(steps)));
                }
            },
            PathStep::Index(idx) => {
                let arr = cur_item
                    .as_array_of_tables_mut()
                    .ok_or_else(|| format!("配置路径 `{}` 不是表数组。", format_key_path(steps)))?;
                let tbl = arr
                    .get_mut(*idx)
                    .ok_or_else(|| format!("配置路径 `{}` 索引越界。", format_key_path(steps)))?;
                if tbl.get(leaf_key).is_none() {
                    return Err(format!("配置中未找到开关路径 `{}`。", format_key_path(steps)));
                }
                tbl.set_implicit(false);
                tbl.insert(leaf_key, value(target));
                return Ok(());
            }
        }
    }

    match cur_item {
        Item::Table(tbl) => {
            if tbl.get(leaf_key).is_none() {
                return Err(format!("配置中未找到开关路径 `{}`。", format_key_path(steps)));
            }
            // 关键：当原配置只有 `[features.multi_agent]` 而无显式 `[features]` 头时，
            // `features` 是 implicit table；把子表替换为布尔标量前必须将其设为显式表，
            // 否则序列化后会丢失 `[features]` 表头！
            tbl.set_implicit(false);
            tbl.insert(leaf_key, value(target));
            Ok(())
        }
        Item::Value(toml_edit::Value::InlineTable(inline)) => {
            let slot = inline
                .get_mut(leaf_key)
                .ok_or_else(|| format!("配置中未找到开关路径 `{}`。", format_key_path(steps)))?;
            *slot = toml_edit::Value::from(target);
            Ok(())
        }
        _ => Err(format!("配置路径 `{}` 不是可编辑的表结构。", format_key_path(steps))),
    }
}

fn find_path_at_line(original: &str, doc: &Document<String>, target_line: usize) -> Option<Vec<PathStep>> {
    let starts = line_starts(original);
    let mut best: Option<(usize, usize, Vec<PathStep>)> = None; // (span_lines, depth, path)

    fn visit_table(
        starts: &[usize],
        original: &str,
        tbl: &Table,
        prefix: &mut Vec<PathStep>,
        target_line: usize,
        best: &mut Option<(usize, usize, Vec<PathStep>)>,
    ) {
        for (k, item) in tbl.iter() {
            prefix.push(PathStep::Key(k.to_string()));
            let key_span = tbl.key(k).and_then(|kk| kk.span());
            let sp = item_full_span(key_span, item);
            if let Some(range) = sp {
                let (sl, el, _) = span_to_line_range(starts, original, range);
                if target_line >= sl && target_line <= el {
                    let span_lines = el - sl;
                    let depth = prefix.len();
                    let take = match best {
                        None => true,
                        Some((b_lines, b_depth, _)) => {
                            span_lines < *b_lines || (span_lines == *b_lines && depth > *b_depth)
                        }
                    };
                    if take {
                        *best = Some((span_lines, depth, prefix.clone()));
                    }
                }
            }
            if let Some(sub) = item.as_table() {
                visit_table(starts, original, sub, prefix, target_line, best);
            } else if let Some(inline) = item.as_inline_table() {
                // 仅在容器表（如 `features = { ... }`）内继续下钻，
                // 普通 `flag = { a = 1, b = 2 }` 报错行就是 `flag` 本身被写成了表，不要下钻到 `.a`
                let is_container = prefix.len() == 1
                    && matches!(
                        k,
                        "features" | "mcp_servers" | "plugins" | "apps" | "analytics" | "feedback"
                    );
                if is_container {
                    for (ik, iv) in inline.iter() {
                        prefix.push(PathStep::Key(ik.to_string()));
                        let isp = combine_spans(inline.key(ik).and_then(|kk| kk.span()), iv.span());
                        if let Some(range) = isp {
                            let (sl, el, _) = span_to_line_range(starts, original, range);
                            if target_line >= sl && target_line <= el {
                                let span_lines = el - sl;
                                let depth = prefix.len();
                                let take = match best {
                                    None => true,
                                    Some((b_lines, b_depth, _)) => {
                                        span_lines < *b_lines || (span_lines == *b_lines && depth > *b_depth)
                                    }
                                };
                                if take {
                                    *best = Some((span_lines, depth, prefix.clone()));
                                }
                            }
                        }
                        prefix.pop();
                    }
                }
            } else if let Some(arr) = item.as_array_of_tables() {
                for (idx, sub) in arr.iter().enumerate() {
                    prefix.push(PathStep::Index(idx));
                    visit_table(starts, original, sub, prefix, target_line, best);
                    prefix.pop();
                }
            }
            prefix.pop();
        }
    }

    let mut prefix = Vec::new();
    visit_table(&starts, original, doc.as_table(), &mut prefix, target_line, &mut best);
    let mut path = best.map(|(_, _, p)| p)?;
    // 若命中了 `[features.xxx]` 内部某子键（如 `features.multi_agent.max_threads`），
    // 真正的布尔开关槽位是 `features.multi_agent`（第 2 层）
    if path.len() > 2 && matches!(&path[0], PathStep::Key(k) if k == "features") {
        path.truncate(2);
    }
    // 若命中了 `mcp_servers.<name>.enabled.<inner>` 等已知布尔键内部子键，收敛到 `.enabled` / `.required`
    if path.len() > 3
        && matches!(&path[0], PathStep::Key(k) if matches!(k.as_str(), "mcp_servers" | "plugins" | "apps"))
        && matches!(&path[2], PathStep::Key(k) if matches!(k.as_str(), "enabled" | "required"))
    {
        path.truncate(3);
    }
    if path.len() > 2
        && matches!(&path[0], PathStep::Key(k) if matches!(k.as_str(), "analytics" | "feedback"))
        && matches!(&path[1], PathStep::Key(k) if k == "enabled")
    {
        path.truncate(2);
    }
    if path.len() > 1
        && matches!(&path[0], PathStep::Key(k) if TOP_LEVEL_BOOL_KEYS.contains(&k.as_str()))
    {
        path.truncate(1);
    }
    Some(path)
}

fn build_issue(original: &str, starts: &[usize], doc: &Document<String>, steps: &[PathStep]) -> Option<CodexConfigIssue> {
    let resolved = resolve_value(doc, steps)?;
    if resolved.is_bool() {
        return None;
    }
    let key_path = format_key_path(steps);
    let (actual_type, actual_type_label) = resolved.actual_type();
    let inferred_value = resolved.inferred_bool();
    let (line, end_line, column, context_lines) = if let Some(sp) = resolved.span() {
        let (sl, el, col) = span_to_line_range(starts, original, sp);
        (
            Some(sl),
            Some(el),
            Some(col),
            extract_context_lines(original, sl, el, 3),
        )
    } else {
        (None, None, None, Vec::new())
    };
    let line_hint = match (line, end_line) {
        (Some(s), Some(e)) if e > s => format!("（第 {s}-{e} 行）"),
        (Some(s), _) => format!("（第 {s} 行）"),
        _ => String::new(),
    };
    let reason = if let Some(b) = inferred_value {
        format!(
            "开关 `{key_path}`{line_hint}被写成了{actual_type_label}，推测原本意图为 `{b}`；可直接点下方「设为 {b}」自动备份并修复，或改选「设为 {}」。",
            !b
        )
    } else if actual_type == "table" && resolved.is_empty_table() {
        format!(
            "开关 `{key_path}`{line_hint}被写成了空表（`{{}}`），Codex 要求这里必须是布尔值 `true` 或 `false`，无法自动推断开启或关闭，请直接选择设为 `true` 或 `false`。"
        )
    } else if actual_type == "table" {
        format!(
            "开关 `{key_path}`{line_hint}被写成了表（map），Codex 要求这里必须是布尔值 `true` 或 `false`，无法自动推断开启或关闭，请直接选择设为 `true` 或 `false`。"
        )
    } else {
        format!(
            "开关 `{key_path}`{line_hint}当前是{actual_type_label}，Codex 要求这里必须是布尔值 `true` 或 `false`，请直接选择设为 `true` 或 `false`。"
        )
    };
    Some(CodexConfigIssue {
        key_path,
        actual_type: actual_type.to_string(),
        actual_type_label: actual_type_label.to_string(),
        line,
        end_line,
        column,
        inferred_value,
        reason,
        context_lines,
    })
}

fn collect_known_non_bool_paths(tbl_root: &Table) -> Vec<Vec<PathStep>> {
    let mut out = Vec::new();
    for key in TOP_LEVEL_BOOL_KEYS {
        if let Some(v) = tbl_root.get(key)
            && !v.is_bool()
        {
            out.push(vec![PathStep::Key((*key).to_string())]);
        }
    }
    for (section, keys) in SINGLE_SECTION_BOOL_KEYS {
        if let Some(tbl) = tbl_root.get(section).and_then(Item::as_table_like) {
            for k in *keys {
                if let Some(v) = tbl.get(k)
                    && !v.is_bool()
                {
                    out.push(vec![
                        PathStep::Key((*section).to_string()),
                        PathStep::Key((*k).to_string()),
                    ]);
                }
            }
        }
    }
    for section in ["mcp_servers", "plugins", "apps"] {
        if let Some(entries) = tbl_root.get(section).and_then(Item::as_table_like) {
            let keys: &[&str] = if section == "mcp_servers" {
                &["enabled", "required"]
            } else {
                &["enabled"]
            };
            for (name, entry) in entries.iter() {
                if let Some(t) = entry.as_table_like() {
                    for k in keys {
                        if let Some(v) = t.get(k)
                            && !v.is_bool()
                        {
                            out.push(vec![
                                PathStep::Key(section.to_string()),
                                PathStep::Key(name.to_string()),
                                PathStep::Key((*k).to_string()),
                            ]);
                        }
                    }
                }
            }
        }
    }
    if let Some(skills) = tbl_root
        .get("skills")
        .and_then(|s| s.get("config"))
        .and_then(Item::as_array_of_tables)
    {
        for (idx, skill) in skills.iter().enumerate() {
            if let Some(v) = skill.get("enabled")
                && !v.is_bool()
            {
                out.push(vec![
                    PathStep::Key("skills".to_string()),
                    PathStep::Key("config".to_string()),
                    PathStep::Index(idx),
                    PathStep::Key("enabled".to_string()),
                ]);
            }
        }
    }
    out
}

fn collect_feature_non_bool_keys(tbl_root: &Table) -> Vec<(String, Item)> {
    let mut out = Vec::new();
    if let Some(features) = tbl_root.get("features").and_then(Item::as_table_like) {
        for (k, v) in features.iter() {
            if !v.is_bool() {
                out.push((k.to_string(), v.clone()));
            }
        }
    }
    out
}

fn fix_switches(t: &mut dyn TableLike, prefix: &str, keys: &[&str], fixed: &mut Vec<String>) {
    for key in keys {
        if let Some(v) = t.get_mut(key)
            && let Some(b) = boolean_from_misshaped_item(v)
        {
            *v = value(b);
            let full = if prefix.is_empty() {
                (*key).to_string()
            } else {
                format!("{prefix}.{key}")
            };
            fixed.push(full);
        }
    }
}

fn collect_static_issues(doc: &Document<String>) -> Vec<String> {
    let mut issues = Vec::new();
    for steps in collect_known_non_bool_paths(doc.as_table()) {
        if let Some(rv) = resolve_value(doc, &steps)
            && rv.inferred_bool().is_some()
        {
            issues.push(format_key_path(&steps));
        }
    }
    for (k, v) in collect_feature_non_bool_keys(doc.as_table()) {
        if boolean_from_misshaped_item(&v).is_some() {
            issues.push(format!("features.{k}"));
        }
    }
    issues
}

fn fix_known(doc: &mut DocumentMut) -> Vec<String> {
    let mut fixed = Vec::new();
    fix_switches(doc.as_table_mut(), "", TOP_LEVEL_BOOL_KEYS, &mut fixed);
    for (section, keys) in SINGLE_SECTION_BOOL_KEYS {
        if let Some(tbl) = doc.get_mut(section).and_then(Item::as_table_mut) {
            let before = fixed.len();
            fix_switches(tbl, section, keys, &mut fixed);
            if fixed.len() > before {
                tbl.set_implicit(false);
            }
        }
    }
    for section in ["mcp_servers", "plugins", "apps"] {
        if let Some(entries) = doc.get_mut(section).and_then(Item::as_table_like_mut) {
            let keys: &[&str] = if section == "mcp_servers" {
                &["enabled", "required"]
            } else {
                &["enabled"]
            };
            let names: Vec<String> = entries.iter().map(|(k, _)| k.to_string()).collect();
            for name in names {
                if let Some(t) = entries.get_mut(&name).and_then(Item::as_table_mut) {
                    let before = fixed.len();
                    fix_switches(t, &format!("{section}.{name}"), keys, &mut fixed);
                    if fixed.len() > before {
                        t.set_implicit(false);
                    }
                } else if let Some(t) = entries.get_mut(&name).and_then(Item::as_table_like_mut) {
                    fix_switches(t, &format!("{section}.{name}"), keys, &mut fixed);
                }
            }
        }
    }
    if let Some(skills) = doc
        .get_mut("skills")
        .and_then(|s| s.get_mut("config"))
        .and_then(Item::as_array_of_tables_mut)
    {
        for (idx, skill) in skills.iter_mut().enumerate() {
            fix_switches(skill, &format!("skills.config[{idx}]"), &["enabled"], &mut fixed);
        }
    }
    fixed
}

/// 纯 Rust 离线修复（用于单元测试或未安装 Codex CLI 时按安全单键表规则修正）。
pub fn repair_document_offline(original: &str) -> Result<(String, Vec<String>), String> {
    let mut doc = original
        .parse::<DocumentMut>()
        .map_err(|_| "config.toml 存在 TOML 语法错误，请查看报错行上下文后修复。".to_string())?;
    let mut fixed = fix_known(&mut doc);
    if let Some(features) = doc.get("features").and_then(Item::as_table_like) {
        let candidates: Vec<_> = features
            .iter()
            .filter_map(|(k, v)| Some((k.to_owned(), boolean_from_misshaped_item(v)?)))
            .collect();
        if !candidates.is_empty()
            && let Some(tbl) = doc.get_mut("features").and_then(Item::as_table_mut)
        {
            tbl.set_implicit(false);
        }
        for (k, b) in candidates {
            doc["features"][&k] = value(b);
            fixed.push(format!("features.{k}"));
        }
    }
    let next = doc.to_string();
    let reparsed = Document::parse(next.clone()).map_err(|_| CHOOSE_HINT.to_string())?;
    if !collect_static_issues(&reparsed).is_empty() {
        return Err(CHOOSE_HINT.into());
    }
    Ok((next, fixed))
}

/// 按用户显式选择的 `key_path -> bool` 离线改写 TOML 文档（保留注释与表头结构）。
pub fn apply_choices_to_document(
    original: &str,
    choices: &[CodexConfigBoolChoice],
) -> Result<(String, Vec<String>), String> {
    if choices.is_empty() {
        return Err("请先选择要设为 true 还是 false 的开关项。".into());
    }
    let mut doc = original
        .parse::<DocumentMut>()
        .map_err(|_| "config.toml 存在 TOML 语法错误，无法直接改写开关值。".to_string())?;
    let mut fixed = Vec::new();
    for choice in choices {
        let steps = parse_key_path(&choice.key_path)?;
        set_bool_at_path(&mut doc, &steps, choice.value)?;
        fixed.push(format_key_path(&steps));
    }
    let next = doc.to_string();
    next.parse::<DocumentMut>()
        .map_err(|_| "生成的新配置未通过 TOML 语法校验，已中止写入。".to_string())?;
    Ok((next, fixed))
}

/// 纯 Rust 离线诊断（结合可选报错提示定位报错行上下文、开关路径与可推断状态）。
pub fn diagnose_document_offline(
    original: &str,
    config_path: &str,
    config_dir: &str,
    error_hint: Option<&str>,
) -> CodexConfigDiagnosis {
    let starts = line_starts(original);
    let clues = merge_clues(error_hint, None);
    let doc = match Document::parse(original.to_string()) {
        Ok(d) => d,
        Err(toml_err) => {
            let (err_line, err_col) = toml_err
                .span()
                .map(|sp| {
                    let (sl, _, col) = span_to_line_range(&starts, original, sp);
                    (Some(sl), Some(col))
                })
                .unwrap_or((clues.line, clues.column));
            let context_lines = err_line
                .map(|l| extract_context_lines(original, l, l, 3))
                .unwrap_or_else(|| fallback_context_lines(original, clues.key_path.as_deref()));
            let line_msg = err_line
                .map(|l| format!("（第 {l} 行）"))
                .unwrap_or_default();
            return CodexConfigDiagnosis {
                config_path: config_path.into(),
                config_dir: config_dir.into(),
                exists: true,
                status: "parse_error".into(),
                issue_keys: Vec::new(),
                can_auto_repair: false,
                can_choose_repair: false,
                summary: format!("config.toml 存在 TOML 语法错误{line_msg}，下方已直接标出报错行与上下文。"),
                issues: Vec::new(),
                error_line: err_line,
                error_column: err_col,
                error_key_path: clues.key_path,
                raw_error: Some(sanitize_error_text(&toml_err.to_string())),
                context_lines,
            };
        }
    };

    let mut seen = HashSet::<String>::new();
    let mut issues = Vec::new();
    let mut push_steps = |steps: &[PathStep]| {
        let kp = format_key_path(steps);
        if seen.contains(&kp) {
            return;
        }
        if let Some(issue) = build_issue(original, &starts, &doc, steps) {
            seen.insert(kp);
            issues.push(issue);
        }
    };

    // 1. 优先处理报错提示中的精确路径（如 `in \`analytics.enabled\``）
    if let Some(ref kp) = clues.key_path
        && kp != "features"
        && let Ok(steps) = parse_key_path(kp)
    {
        push_steps(&steps);
    }

    // 2. 处理报错提示中的精确行号（如 `config.toml:238:7`）
    if let Some(line) = clues.line
        && let Some(steps) = find_path_at_line(original, &doc, line)
    {
        push_steps(&steps);
    }

    // 3. 已知布尔键位置（涵盖空表、多键表、字符串、数字等所有非布尔值）
    for steps in collect_known_non_bool_paths(doc.as_table()) {
        push_steps(&steps);
    }

    // 4. `[features]` 下的非布尔项（离线态：能推断的、空表、非表字面量、或报错指向 features 时全部列出）
    let hint_mentions_features = clues.key_path.as_deref() == Some("features")
        || clues.is_bool_error
        || error_hint
            .map(|h| h.to_ascii_lowercase().contains("features"))
            .unwrap_or(false);
    for (k, v) in collect_feature_non_bool_keys(doc.as_table()) {
        let is_empty_tbl = v.as_table_like().is_some_and(|t| t.is_empty());
        let include = boolean_from_misshaped_item(&v).is_some()
            || is_empty_tbl
            || !v.is_table_like()
            || hint_mentions_features;
        if include {
            push_steps(&[PathStep::Key("features".into()), PathStep::Key(k)]);
        }
    }

    finalize_diagnosis(
        original,
        config_path,
        config_dir,
        None,
        &clues,
        error_hint.map(sanitize_error_text),
        issues,
    )
}

fn fallback_context_lines(original: &str, key_path: Option<&str>) -> Vec<CodexConfigContextLine> {
    let lines: Vec<&str> = original.lines().collect();
    if lines.is_empty() {
        return Vec::new();
    }
    if let Some(kp) = key_path {
        let needle_section = format!("[{kp}]");
        let last_seg = kp.rsplit('.').next().unwrap_or(kp);
        for (idx, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with(&needle_section)
                || trimmed.starts_with(&format!("[{kp}."))
                || trimmed.starts_with(&format!("{last_seg} "))
                || trimmed.starts_with(&format!("{last_seg}="))
            {
                return extract_context_lines(original, idx + 1, idx + 1, 3);
            }
        }
    }
    for (idx, line) in lines.iter().enumerate() {
        if line.trim().starts_with("[features") {
            return extract_context_lines(original, idx + 1, (idx + 5).min(lines.len()), 2);
        }
    }
    let end = lines.len().min(10);
    (1..=end)
        .map(|ln| CodexConfigContextLine {
            line_no: ln,
            text: redact_context_line(lines[ln - 1]),
            is_error_line: false,
        })
        .collect()
}

fn finalize_diagnosis(
    original: &str,
    config_path: &str,
    config_dir: &str,
    cli_kind: Option<&Check>,
    clues: &ErrorClues,
    raw_error: Option<String>,
    mut issues: Vec<CodexConfigIssue>,
) -> CodexConfigDiagnosis {
    // 若报错提示给了行号，将命中的问题排最前，其余按行号升序
    issues.sort_by_key(|it| {
        let hit_line = match (clues.line, it.line, it.end_line) {
            (Some(target), Some(s), Some(e)) if target >= s && target <= e => 0usize,
            (Some(target), Some(s), None) if target == s => 0usize,
            _ => 1usize,
        };
        (hit_line, it.line.unwrap_or(usize::MAX), it.key_path.clone())
    });

    let issue_keys: Vec<String> = issues.iter().map(|i| i.key_path.clone()).collect();
    let can_auto_repair = !issues.is_empty() && issues.iter().all(|i| i.inferred_value.is_some());
    let can_choose_repair = !issues.is_empty();

    let first = issues.first();
    let error_line = first.and_then(|i| i.line).or(clues.line);
    let error_column = first.and_then(|i| i.column).or(clues.column);
    let error_key_path = first
        .map(|i| i.key_path.clone())
        .or_else(|| clues.key_path.clone());
    let context_lines = if let Some(f) = first
        && !f.context_lines.is_empty()
    {
        f.context_lines.clone()
    } else if let Some(l) = error_line {
        extract_context_lines(original, l, l, 3)
    } else {
        Vec::new()
    };

    let (status, summary) = match cli_kind {
        Some(Check::Valid) => (
            "ok".to_string(),
            "用户级 Codex config.toml 已通过校验。".to_string(),
        ),
        Some(Check::WrongBool) => {
            let sum = if let Some(f) = first {
                let line_tag = f.line.map(|l| format!("（第 {l} 行）")).unwrap_or_default();
                if issues.len() == 1 {
                    format!(
                        "检测到开关 `{}`{line_tag}被写成了{}，请直接选择「设为 true」或「设为 false」自动备份并修复。",
                        f.key_path, f.actual_type_label
                    )
                } else {
                    format!(
                        "检测到 {} 处布尔开关类型错误（{}），请在下方逐项选择「设为 true」或「设为 false」自动备份并修复。",
                        issues.len(),
                        issue_keys.join("、")
                    )
                }
            } else {
                let loc = match (&error_key_path, error_line) {
                    (Some(k), Some(l)) => format!("（位置：`{k}`，第 {l} 行）"),
                    (Some(k), None) => format!("（位置：`{k}`）"),
                    (None, Some(l)) => format!("（第 {l} 行附近）"),
                    (None, None) => String::new(),
                };
                format!("检测到布尔开关类型错误{loc}，未能直接解析出具体开关名，已在下方展示报错行原文与上下文。")
            };
            ("wrong_bool".to_string(), sum)
        }
        Some(Check::Other) => {
            let loc = match (&error_key_path, error_line) {
                (Some(k), Some(l)) => format!("（`{k}`，第 {l} 行）"),
                (Some(k), None) => format!("（`{k}`）"),
                (None, Some(l)) => format!("（第 {l} 行）"),
                (None, None) => String::new(),
            };
            (
                "other_error".to_string(),
                format!("Codex 加载 config.toml 失败{loc}，下方已直接展示相关配置上下文。"),
            )
        }
        None => {
            if issues.is_empty() && !clues.is_bool_error {
                (
                    "ok".to_string(),
                    "未发现常见布尔类型错误（本机未检测到 codex CLI）。".to_string(),
                )
            } else if let Some(f) = first {
                let line_tag = f.line.map(|l| format!("（第 {l} 行）")).unwrap_or_default();
                let sum = if issues.len() == 1 {
                    format!(
                        "检测到开关 `{}`{line_tag}被写成了{}，请直接选择「设为 true」或「设为 false」自动备份并修复。",
                        f.key_path, f.actual_type_label
                    )
                } else {
                    format!(
                        "检测到 {} 处布尔开关类型错误（{}），请在下方逐项选择「设为 true」或「设为 false」自动备份并修复。",
                        issues.len(),
                        issue_keys.join("、")
                    )
                };
                ("wrong_bool".to_string(), sum)
            } else {
                let loc = error_line
                    .map(|l| format!("（第 {l} 行）"))
                    .unwrap_or_default();
                (
                    "wrong_bool".to_string(),
                    format!("检测到布尔开关类型错误{loc}，已在下方直接展示报错行原文与上下文。"),
                )
            }
        }
    };

    let final_context = if status != "ok" && context_lines.is_empty() {
        fallback_context_lines(original, error_key_path.as_deref())
    } else {
        context_lines
    };

    CodexConfigDiagnosis {
        config_path: config_path.into(),
        config_dir: config_dir.into(),
        exists: true,
        status,
        issue_keys,
        can_auto_repair,
        can_choose_repair,
        summary,
        issues,
        error_line,
        error_column,
        error_key_path,
        raw_error: raw_error.filter(|s| !s.is_empty()),
        context_lines: final_context,
    }
}

fn stage(dir: &Path, bytes: &[u8]) -> Result<NamedTempFile, String> {
    let mut f = NamedTempFile::new_in(dir).map_err(|_| IO)?;
    f.write_all(bytes)
        .and_then(|_| f.as_file().sync_all())
        .map_err(|_| IO)?;
    Ok(f)
}

/// 原子备份、写入、写后校验与失败自动回滚（统一写入保护入口）。
pub fn commit_with_backup_and_verify(
    path: &Path,
    old: &str,
    new: &str,
    verify: impl FnOnce(&Path) -> bool,
) -> Result<String, String> {
    if new.parse::<DocumentMut>().is_err() {
        return Err("新配置未通过 TOML 语法校验，已拒绝写入。".into());
    }
    let dir = path.parent().ok_or(IO)?;
    let next = stage(dir, new.as_bytes())?;
    let backup = dir.join(format!("config.toml.{}.bak", devpulse_core::ids::new_id()));
    stage(dir, old.as_bytes())?
        .persist_noclobber(&backup)
        .map_err(|_| IO)?;
    if !fs::symlink_metadata(path).is_ok_and(|s| s.is_file())
        || fs::read(path).ok().as_deref() != Some(old.as_bytes())
    {
        return Err("配置已被其他程序修改，已取消写入，请重新检查。".into());
    }
    next.persist(path).map_err(|_| IO)?;
    if !verify(path) {
        if fs::read(path).ok().as_deref() == Some(new.as_bytes())
            && let Ok(file) = stage(dir, old.as_bytes())
            && file.persist(path).is_ok()
        {
            return Err("写入后校验未通过，已自动回滚为原配置。".into());
        }
        return Err(format!(
            "写入校验失败且原文件已变更，未强行覆盖，请检查备份 {}",
            backup.display()
        ));
    }
    Ok(backup.file_name().unwrap().to_string_lossy().into_owned())
}

/// 只读诊断本机 Codex `config.toml`（返回具体开关路径、脱敏报错行上下文与修复选项）。
pub async fn diagnose() -> Result<CodexConfigDiagnosis, String> {
    diagnose_with_hint(None).await
}

/// 带可选报错原文的诊断入口：结合 Codex CLI 校验与前端已捕获的行号/报错信息精确定位问题开关。
pub async fn diagnose_with_hint(error_hint: Option<&str>) -> Result<CodexConfigDiagnosis, String> {
    let dir = directory()?;
    let path = dir.join("config.toml");
    let config_dir = dir.to_string_lossy().into_owned();
    let config_path = path.to_string_lossy().into_owned();
    if !path.exists() {
        return Ok(CodexConfigDiagnosis {
            config_path,
            config_dir,
            exists: false,
            status: "missing".into(),
            issue_keys: Vec::new(),
            can_auto_repair: false,
            can_choose_repair: false,
            summary: "未找到用户级 config.toml（Codex 将使用默认设置）。".into(),
            issues: Vec::new(),
            error_line: None,
            error_column: None,
            error_key_path: None,
            raw_error: None,
            context_lines: Vec::new(),
        });
    }
    let meta = fs::symlink_metadata(&path).map_err(|_| IO)?;
    if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
        return Ok(CodexConfigDiagnosis {
            config_path,
            config_dir,
            exists: true,
            status: "other_error".into(),
            issue_keys: Vec::new(),
            can_auto_repair: false,
            can_choose_repair: false,
            summary: "config.toml 不是常规小文件，无法自动检查，请手动查看。".into(),
            issues: Vec::new(),
            error_line: None,
            error_column: None,
            error_key_path: None,
            raw_error: None,
            context_lines: Vec::new(),
        });
    }
    let original = fs::read_to_string(&path).map_err(|_| IO)?;
    let starts = line_starts(&original);
    let doc = match Document::parse(original.clone()) {
        Ok(d) => d,
        Err(_) => return Ok(diagnose_document_offline(&original, &config_path, &config_dir, error_hint)),
    };

    let cli_res = check_with_codex_cli(&original).await?;
    let Some(cli) = cli_res else {
        return Ok(diagnose_document_offline(
            &original,
            &config_path,
            &config_dir,
            error_hint,
        ));
    };

    let clues = merge_clues(Some(&cli.stderr), error_hint);
    let raw_error = if !cli.stderr.is_empty() {
        Some(sanitize_error_text(&cli.stderr))
    } else {
        error_hint.map(sanitize_error_text)
    };

    if cli.kind == Check::Valid {
        return Ok(finalize_diagnosis(
            &original,
            &config_path,
            &config_dir,
            Some(&Check::Valid),
            &clues,
            None,
            Vec::new(),
        ));
    }

    let mut seen = HashSet::<String>::new();
    let mut issues = Vec::new();
    let mut push_steps = |steps: &[PathStep]| {
        let kp = format_key_path(steps);
        if seen.contains(&kp) {
            return;
        }
        if let Some(issue) = build_issue(&original, &starts, &doc, steps) {
            seen.insert(kp);
            issues.push(issue);
        }
    };

    if cli.kind == Check::WrongBool {
        // 1. CLI 或 error_hint 明确指出的具体路径（非宽泛的 `features`）
        if let Some(ref kp) = clues.key_path
            && kp != "features"
            && let Ok(steps) = parse_key_path(kp)
        {
            push_steps(&steps);
        }

        // 2. CLI 或 error_hint 指出的精确行号
        if let Some(line) = clues.line
            && let Some(steps) = find_path_at_line(&original, &doc, line)
        {
            push_steps(&steps);
        }

        // 3. 已知布尔开关槽位中的非布尔值
        for steps in collect_known_non_bool_paths(doc.as_table()) {
            push_steps(&steps);
        }

        // 4. 对 `[features]` 下每个非布尔项逐一用真实 Codex CLI 验证，
        // 精准找出哪些开关把布尔写成了表/错误类型（同时放行新版 Codex 合法的结构化特性）
        let feature_candidates = collect_feature_non_bool_keys(doc.as_table());
        for (k, v) in feature_candidates.into_iter().take(12) {
            let mut probe = DocumentMut::new();
            probe["features"][&k] = v;
            if let Ok(Some(probe_res)) = check_with_codex_cli(&probe.to_string()).await
                && probe_res.kind == Check::WrongBool
            {
                push_steps(&[PathStep::Key("features".into()), PathStep::Key(k)]);
            }
        }
    }

    Ok(finalize_diagnosis(
        &original,
        &config_path,
        &config_dir,
        Some(&cli.kind),
        &clues,
        raw_error,
        issues,
    ))
}

/// 一键安全修复本机 Codex `config.toml`（支持自动推断或按用户点选的 true/false 显式修复，先备份后复验，失败自动回滚）。
pub async fn repair() -> Result<CodexConfigRepairResult, String> {
    repair_with_choices(None).await
}

pub async fn repair_with_choices(
    choices: Option<Vec<CodexConfigBoolChoice>>,
) -> Result<CodexConfigRepairResult, String> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = LOCK.try_lock().map_err(|_| "正在修复中，请勿重复操作。")?;
    let dir = directory()?;
    let path = dir.join("config.toml");
    let config_dir = dir.to_string_lossy().into_owned();
    let config_path = path.to_string_lossy().into_owned();
    let meta = fs::symlink_metadata(&path).map_err(|_| IO)?;
    if !meta.is_file() || meta.len() > 2 * 1024 * 1024 {
        return Err("config.toml 不是常规小文件，无法自动修改。".into());
    }
    let original = fs::read_to_string(&path).map_err(|_| IO)?;
    let mut doc = original
        .parse::<DocumentMut>()
        .map_err(|_| "config.toml 存在 TOML 语法错误，请按下方标出的报错行上下文修正语法后再试。".to_string())?;
    let cli_check = check_with_codex_cli(&original).await?;

    let explicit_choices = choices.filter(|c| !c.is_empty());
    if explicit_choices.is_none() {
        match cli_check.as_ref().map(|c| &c.kind) {
            Some(Check::Valid) => {
                return Err(
                    "用户配置已通过校验，请检查项目内 .codex/config.toml 或重启 Codex 后重试。".into(),
                );
            }
            Some(Check::Other) => {
                return Err("Codex 报错不是典型布尔开关类型错误，请查看下方配置上下文定位原因。".into());
            }
            Some(Check::WrongBool) | None => {}
        }
    }

    let (next, fixed, choice_desc) = if let Some(ref list) = explicit_choices {
        let (next_text, fixed_keys) = apply_choices_to_document(&original, list)?;
        let desc = list
            .iter()
            .map(|c| format!("`{}` = `{}`", c.key_path, c.value))
            .collect::<Vec<_>>()
            .join("、");
        (next_text, fixed_keys, Some(desc))
    } else {
        let mut fixed = fix_known(&mut doc);
        if let Some(features) = doc.get("features").and_then(Item::as_table_like) {
            let candidates: Vec<_> = features
                .iter()
                .filter_map(|(k, v)| Some((k.to_owned(), v.clone(), boolean_from_misshaped_item(v)?)))
                .collect();
            let mut to_flatten = Vec::new();
            for (k, v, b) in candidates {
                let should_flatten = if cli_check.is_some() {
                    let mut probe = DocumentMut::new();
                    probe["features"][&k] = v;
                    check_with_codex_cli(&probe.to_string())
                        .await?
                        .is_some_and(|r| r.kind == Check::WrongBool)
                } else {
                    true
                };
                if should_flatten {
                    to_flatten.push((k, b));
                }
            }
            if !to_flatten.is_empty()
                && let Some(tbl) = doc.get_mut("features").and_then(Item::as_table_mut)
            {
                tbl.set_implicit(false);
            }
            for (k, b) in to_flatten {
                doc["features"][&k] = value(b);
                fixed.push(format!("features.{k}"));
            }
        }
        let next_text = doc.to_string();
        if fixed.is_empty() || next_text.parse::<DocumentMut>().is_err() {
            return Err(CHOOSE_HINT.into());
        }
        (next_text, fixed, None)
    };

    // 写入前校验：若本机有 Codex CLI，优先确认是否完全通过；
    // 若用户显式修复其中 1 项且文件里还有其他布尔错误项，允许保存本次修正并返回剩余项数量。
    let (verified, remaining_issues) = if cli_check.is_some() {
        let after = check_with_codex_cli(&next).await?;
        match after.as_ref().map(|r| &r.kind) {
            Some(Check::Valid) => (true, 0),
            Some(Check::WrongBool) if explicit_choices.is_some() => {
                let after_clues = after
                    .as_ref()
                    .map(|r| parse_error_clues(&r.stderr))
                    .unwrap_or_default();
                let still_same_exact_key = after_clues
                    .key_path
                    .as_deref()
                    .is_some_and(|kp| kp != "features" && fixed.iter().any(|f| f == kp));
                if still_same_exact_key {
                    return Err("修改该开关为布尔值后 Codex 仍拒绝该字段，已中止写入并保留原配置。".into());
                }
                // 若修改的是 `features.<k>`，单独探测修改后的项必须合法
                if let Some(ref list) = explicit_choices {
                    for c in list {
                        if let Some(sub) = c.key_path.strip_prefix("features.")
                            && !sub.contains('.')
                        {
                            let mut probe = DocumentMut::new();
                            probe["features"][sub] = value(c.value);
                            if let Some(pr) = check_with_codex_cli(&probe.to_string()).await?
                                && pr.kind != Check::Valid
                            {
                                return Err(format!(
                                    "Codex 校验未接受 `{} = {}`，已中止写入并保留原配置。",
                                    c.key_path, c.value
                                ));
                            }
                        }
                    }
                }
                let diag_after = diagnose_document_offline(&next, &config_path, &config_dir, None);
                (false, diag_after.issues.len().max(1))
            }
            Some(Check::WrongBool) => {
                return Err(CHOOSE_HINT.into());
            }
            Some(Check::Other) => {
                return Err("修复后 Codex 仍无法加载配置，已中止写入且未修改原文件。".into());
            }
            None => (false, 0),
        }
    } else {
        let diag_after = diagnose_document_offline(&next, &config_path, &config_dir, None);
        let rem = diag_after.issues.len();
        (rem == 0, rem)
    };

    let backup_file = commit_with_backup_and_verify(&path, &original, &next, |p| {
        fs::read_to_string(p).is_ok_and(|v| v == next && v.parse::<DocumentMut>().is_ok())
    })?;

    let message = match (choice_desc, verified, remaining_issues) {
        (Some(desc), true, _) => {
            format!("已备份原配置为 {backup_file}，已将 {desc} 并通过配置校验。")
        }
        (Some(desc), false, rem) => {
            format!("已备份原配置为 {backup_file}，已将 {desc}；检测到仍有 {rem} 处开关待处理。")
        }
        (None, true, _) => format!(
            "已备份原配置为 {backup_file}，并修正 {} 处布尔类型项（{}），已通过校验。",
            fixed.len(),
            fixed.join("、")
        ),
        (None, false, rem) => format!(
            "已备份原配置为 {backup_file}，已修正 {} 处布尔类型项（{}）；仍有 {rem} 处待确认。",
            fixed.len(),
            fixed.join("、")
        ),
    };

    Ok(CodexConfigRepairResult {
        config_path,
        config_dir,
        backup_file,
        fixed_keys: fixed,
        verified,
        remaining_issues,
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs_features_and_mcp_enabled_tables_while_preserving_structured_features() {
        let broken = r#"
# keep my comment
check_for_update_on_startup = "false"

[features]
shell_tool = { enabled = true }

[features.multi_agent]
enabled = true

[features.structured_obj]
enabled = true
mode = "strict"

[mcp_servers.docs]
command = "npx"
enabled = { enabled = false }
required = "true"
"#;
        let (fixed_text, fixed_keys) = repair_document_offline(broken).unwrap();
        assert!(fixed_text.contains("# keep my comment"));
        assert!(fixed_keys.contains(&"check_for_update_on_startup".to_string()));
        assert!(fixed_keys.contains(&"features.shell_tool".to_string()));
        assert!(fixed_keys.contains(&"features.multi_agent".to_string()));
        assert!(fixed_keys.contains(&"mcp_servers.docs.enabled".to_string()));
        assert!(fixed_keys.contains(&"mcp_servers.docs.required".to_string()));
        assert!(
            !fixed_keys.contains(&"features.structured_obj".to_string()),
            "多键结构化特性不得拍扁"
        );

        let parsed = fixed_text.parse::<DocumentMut>().unwrap();
        assert_eq!(parsed["check_for_update_on_startup"].as_bool(), Some(false));
        assert_eq!(parsed["features"]["shell_tool"].as_bool(), Some(true));
        assert_eq!(parsed["features"]["multi_agent"].as_bool(), Some(true));
        assert!(parsed["features"]["structured_obj"].is_table_like());
        assert_eq!(parsed["mcp_servers"]["docs"]["enabled"].as_bool(), Some(false));
        assert_eq!(parsed["mcp_servers"]["docs"]["required"].as_bool(), Some(true));
    }

    #[test]
    fn diagnoses_empty_and_multi_key_tables_with_line_context_and_applies_user_choice() {
        let broken = r#"# user header
model = "gpt-5"

[features.multi_agent]
max_threads = 4
mode = "strict"
"#;
        let diag = diagnose_document_offline(
            broken,
            "/tmp/config.toml",
            "/tmp",
            Some("failed to load bootstrap configuration: invalid type: map, expected a boolean in `features`"),
        );
        assert_eq!(diag.status, "wrong_bool");
        assert!(!diag.can_auto_repair, "无法安全推断时不应声称可盲目自动修复");
        assert!(diag.can_choose_repair, "应允许用户直接点选 true/false 修复");
        assert_eq!(diag.issues.len(), 1);
        let issue = &diag.issues[0];
        assert_eq!(issue.key_path, "features.multi_agent");
        assert_eq!(issue.actual_type, "table");
        assert_eq!(issue.inferred_value, None);
        assert_eq!(issue.line, Some(4));
        assert_eq!(issue.end_line, Some(6));
        assert!(issue.context_lines.iter().any(|l| l.line_no == 4 && l.is_error_line && l.text.contains("[features.multi_agent]")));
        assert!(issue.context_lines.iter().any(|l| l.line_no == 2 && !l.is_error_line && l.text.contains("model = \"gpt-5\"")));

        // 关键测试：原文件没有显式 `[features]` 表头，选择 false 后必须输出 `[features]` 表头而不是写到顶层！
        let (repaired_false, fixed) = apply_choices_to_document(
            broken,
            &[CodexConfigBoolChoice {
                key_path: "features.multi_agent".into(),
                value: false,
            }],
        )
        .unwrap();
        assert_eq!(fixed, vec!["features.multi_agent"]);
        assert!(repaired_false.contains("# user header"));
        assert!(repaired_false.contains("[features]"), "必须保留显式 [features] 表头：\n{repaired_false}");
        let parsed = repaired_false.parse::<DocumentMut>().unwrap();
        assert_eq!(parsed["model"].as_str(), Some("gpt-5"));
        assert_eq!(parsed["features"]["multi_agent"].as_bool(), Some(false));
        assert!(parsed.get("multi_agent").is_none(), "不得错误写到顶层");

        let (repaired_true, _) = apply_choices_to_document(
            broken,
            &[CodexConfigBoolChoice {
                key_path: "features.multi_agent".into(),
                value: true,
            }],
        )
        .unwrap();
        let parsed_true = repaired_true.parse::<DocumentMut>().unwrap();
        assert_eq!(parsed_true["features"]["multi_agent"].as_bool(), Some(true));
    }

    #[test]
    fn diagnoses_arbitrary_nested_key_from_error_hint_and_redacts_neighbor_secrets() {
        let broken = r#"api_key = "sk-proj-1234567890abcdef123456"
auth_header = "Bearer super-secret-jwt-token"

[analytics]
enabled = {}
"#;
        let diag = diagnose_document_offline(
            broken,
            "/tmp/config.toml",
            "/tmp",
            Some("invalid type: map, expected a boolean in `analytics.enabled`"),
        );
        assert_eq!(diag.status, "wrong_bool");
        assert!(diag.can_choose_repair);
        assert_eq!(diag.issues.len(), 1);
        assert_eq!(diag.issues[0].key_path, "analytics.enabled");
        assert_eq!(diag.issues[0].line, Some(5));
        assert_eq!(diag.issues[0].inferred_value, None);
        let ctx_joined = diag.issues[0]
            .context_lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(ctx_joined.contains("enabled = {}"), "必须保留报错行原文");
        assert!(!ctx_joined.contains("sk-proj-1234567890abcdef123456"), "邻近密钥必须脱敏");
        assert!(!ctx_joined.contains("super-secret-jwt-token"), "邻近 Bearer token 必须脱敏");

        let (fixed_text, fixed) = apply_choices_to_document(
            broken,
            &[CodexConfigBoolChoice {
                key_path: "analytics.enabled".into(),
                value: true,
            }],
        )
        .unwrap();
        assert_eq!(fixed, vec!["analytics.enabled"]);
        let parsed = fixed_text.parse::<DocumentMut>().unwrap();
        assert_eq!(parsed["analytics"]["enabled"].as_bool(), Some(true));
    }

    #[test]
    fn diagnoses_by_line_number_when_key_path_is_absent_and_shows_parse_error_context() {
        let broken = r#"model = "gpt-5"

[custom_section]
some_flag = { a = 1, b = 2 }
"#;
        let diag = diagnose_document_offline(
            broken,
            "/tmp/config.toml",
            "/tmp",
            Some("~/.codex/config.toml:4:13: invalid type: map, expected a boolean"),
        );
        assert_eq!(diag.status, "wrong_bool");
        assert_eq!(diag.issues.len(), 1);
        assert_eq!(diag.issues[0].key_path, "custom_section.some_flag");
        assert_eq!(diag.issues[0].line, Some(4));

        // 语法错误时也必须直接给出报错行原文与上下文，不让用户自己找行
        let syntax_broken = "model = \"gpt-5\"\n[features]\nfoo = [1, 2\nbar = true\n";
        let syntax_diag = diagnose_document_offline(syntax_broken, "/tmp/config.toml", "/tmp", None);
        assert_eq!(syntax_diag.status, "parse_error");
        assert!(syntax_diag.error_line.is_some());
        assert!(!syntax_diag.context_lines.is_empty());
        assert!(syntax_diag.context_lines.iter().any(|l| l.is_error_line));
    }

    #[test]
    fn commit_creates_backup_and_rolls_back_when_post_write_verification_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let original = "[features]\nmulti_agent = { enabled = true }\n";
        let repaired = "[features]\nmulti_agent = true\n";
        fs::write(&path, original).unwrap();

        // 校验失败时必须自动回滚原配置，且保留备份
        let err = commit_with_backup_and_verify(&path, original, repaired, |_| false).unwrap_err();
        assert!(err.contains("回滚"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), original);

        // 校验通过时落盘新配置并返回备份文件名
        let bak = commit_with_backup_and_verify(&path, original, repaired, |p| {
            fs::read_to_string(p).is_ok_and(|s| s == repaired)
        })
        .unwrap();
        assert!(bak.starts_with("config.toml.") && bak.ends_with(".bak"));
        assert_eq!(fs::read_to_string(&path).unwrap(), repaired);
        assert_eq!(fs::read_to_string(dir.path().join(&bak)).unwrap(), original);
    }

    #[test]
    fn fixes_multiple_uninferrable_switches_step_by_step_and_provides_fallback_context_when_unlocatable() {
        let broken = r#"model = "gpt-5"

[features.multi_agent]
max_threads = 4

[analytics]
enabled = {}
"#;
        let d1 = diagnose_document_offline(
            broken,
            "/tmp/config.toml",
            "/tmp",
            Some("invalid type: map, expected a boolean in `features`"),
        );
        assert_eq!(d1.issues.len(), 2);
        assert!(d1.issues.iter().any(|i| i.key_path == "features.multi_agent"));
        assert!(d1.issues.iter().any(|i| i.key_path == "analytics.enabled"));

        let (step1, fixed1) = apply_choices_to_document(
            broken,
            &[CodexConfigBoolChoice {
                key_path: "features.multi_agent".into(),
                value: true,
            }],
        )
        .unwrap();
        assert_eq!(fixed1, vec!["features.multi_agent"]);

        let d2 = diagnose_document_offline(&step1, "/tmp/config.toml", "/tmp", None);
        assert_eq!(d2.issues.len(), 1);
        assert_eq!(d2.issues[0].key_path, "analytics.enabled");

        let (step2, fixed2) = apply_choices_to_document(
            &step1,
            &[CodexConfigBoolChoice {
                key_path: "analytics.enabled".into(),
                value: false,
            }],
        )
        .unwrap();
        assert_eq!(fixed2, vec!["analytics.enabled"]);

        let d3 = diagnose_document_offline(&step2, "/tmp/config.toml", "/tmp", None);
        assert_eq!(d3.status, "ok");
        assert!(d3.issues.is_empty());

        // 即使无法定位具体开关且无行号，也必须返回配置上下文，绝不让用户自己翻行
        let opaque = "[features]\nshell_tool = true\n";
        let d_opaque = diagnose_document_offline(
            opaque,
            "/tmp/config.toml",
            "/tmp",
            Some("invalid type: map, expected a boolean"),
        );
        assert_eq!(d_opaque.status, "wrong_bool");
        assert!(!d_opaque.context_lines.is_empty());
        assert!(d_opaque.context_lines.iter().any(|l| l.text.contains("[features]")));
    }
}
