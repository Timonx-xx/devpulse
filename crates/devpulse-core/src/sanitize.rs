//! 出站与入库专用多行脱敏扫描管道（H5）。
//!
//! 统一覆盖客户端出站前与 Hub 入库前双重纵深防御，**必须在长度截断前对完整原文执行**：
//! 1. 跨行状态机识别闭合及未闭合 PEM 私钥块，整块替换为 `[REDACTED:PEM_KEY]`；
//! 2. URI / DSN 连接串凭据（`scheme://user:pass@` 或 `scheme://:pass@`，不设 16 位长度门槛）；
//! 3. 有引号/无引号 KV 敏感凭据赋值（含短密码，仅放行明确占位词与非凭据说明）；
//! 4. 主流令牌与密钥（GitHub、AWS/阿里云、OpenAI/Anthropic、Slack、三段式 JWT、Bearer 令牌）；
//! 5. 敏感文件路径判定与清单过滤。

use std::sync::LazyLock;

use regex::Regex;
use sha2::{Digest, Sha256};

use crate::capsule::is_sensitive_path;

/// 计算字节切片的小写十六进制 SHA-256 摘要（供客户端/服务端镜像内容比对共用）。
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// 文本扫描与掩码结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanResult {
    /// 已脱敏掩码的文本（无命中时等于原文）。
    pub redacted: String,
    /// 命中的规则类型标签（按首次命中顺序去重）。
    pub findings: Vec<&'static str>,
}

impl ScanResult {
    pub fn has_findings(&self) -> bool {
        !self.findings.is_empty()
    }
}

/// 若路径指向潜在密钥/凭据文件则返回阻断原因。
pub fn sensitive_reason(path: &str) -> Option<&'static str> {
    if is_sensitive_path(path) {
        Some("敏感凭据文件路径")
    } else {
        None
    }
}

/// 过滤路径列表，剔除命中敏感路径规则的条目。
pub fn filter_sensitive_paths<I, S>(paths: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    paths
        .into_iter()
        .filter_map(|p| {
            let s = p.as_ref().trim();
            if s.is_empty() || sensitive_reason(s).is_some() {
                None
            } else {
                Some(s.to_string())
            }
        })
        .collect()
}

static PEM_BEGIN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----").unwrap());
static PEM_END_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"-----END [A-Z0-9 ]*PRIVATE KEY-----").unwrap());

// 匹配 scheme://user:pass@ 或 scheme://:pass@，不设密码长度下限
static DSN_URI_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?P<scheme>[a-zA-Z][a-zA-Z0-9+.-]*://)(?P<user>[^/\s:@]*):(?P<pass>[^@\s/]+)@").unwrap()
});

// 匹配主流令牌与密钥
static TOKEN_PATTERNS: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    vec![
        (
            "GitHub 访问令牌",
            Regex::new(r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b").unwrap(),
        ),
        (
            "GitHub Fine-Grained Token",
            Regex::new(r"\bgithub_pat_[A-Za-z0-9_]{20,}\b").unwrap(),
        ),
        ("AWS Access Key", Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap()),
        ("阿里云 Access Key", Regex::new(r"\bLTAI[A-Za-z0-9]{12,}\b").unwrap()),
        (
            "OpenAI / Anthropic API Key",
            Regex::new(r"\bsk-(?:proj-|ant-)?[A-Za-z0-9_-]{20,}\b").unwrap(),
        ),
        ("Slack Token", Regex::new(r"\bxox[baprs]-[A-Za-z0-9-]{16,}\b").unwrap()),
        (
            "JWT 令牌",
            Regex::new(r"\beyJ[A-Za-z0-9_-]{4,}\.eyJ[A-Za-z0-9_-]{4,}\.[A-Za-z0-9_-]{4,}\b").unwrap(),
        ),
        (
            "Bearer 令牌",
            Regex::new(r"(?i)\bBearer\s+[A-Za-z0-9._-]{16,}\b").unwrap(),
        ),
    ]
});

// 匹配有引号与无引号 KV 凭据（含短密码，如 host=127.0.0.1 password=abc 或 pwd=1234）
static KV_SECRET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(?P<key>app_secret|client_secret|api_key|api_secret|access_token|private_key|db_password|password|passwd|pwd|secret|token|access_key)\s*(?P<sep>[:=])\s*(?:"(?P<dq>[^"\r\n]+)"|'(?P<sq>[^'\r\n]+)'|(?P<uq>[^\s,;'"`\r\n)]+))"#,
    )
    .unwrap()
});

fn is_placeholder_value(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    let low = trimmed.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "changeme"
            | "example"
            | "placeholder"
            | "redacted"
            | "[redacted]"
            | "<secret>"
            | "<token>"
            | "<password>"
            | "<passwd>"
            | "<pwd>"
            | "<key>"
            | "null"
            | "none"
            | "nil"
            | "true"
            | "false"
            | "empty"
            | "unset"
            | "required"
            | "optional"
            | "string"
            | "text"
            | "number"
            | "integer"
            | "boolean"
            | "bool"
            | "object"
            | "array"
            | "default"
            | "env"
            | "secret"
            | "token"
            | "password"
            | "passwd"
            | "pwd"
            | "api_key"
            | "access_key"
    ) {
        return true;
    }
    if low.contains("changeme")
        || low.contains("example")
        || low.contains("placeholder")
        || low.contains("your_")
        || low.contains("xxxxxxxx")
        || low.contains("<token>")
        || low.contains("<secret>")
        || low.contains("<password>")
        || low.starts_with("[redacted")
    {
        return true;
    }
    // 纯星号或纯占位符模板（如 ${DB_PASSWORD} / $PASSWORD / {{secret}}）
    if trimmed.chars().all(|c| c == '*' || c == 'x' || c == 'X' || c == '.') {
        return true;
    }
    if (trimmed.starts_with("${") && trimmed.ends_with('}'))
        || (trimmed.starts_with("{{") && trimmed.ends_with("}}"))
        || (trimmed.starts_with('<') && trimmed.ends_with('>'))
        || (trimmed.starts_with('$') && trimmed[1..].chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    {
        return true;
    }
    false
}

/// 区分文档说明文本与真实凭据值（仅用于弱键名 `password/token/secret` 在冒号语法中的降噪）。
fn is_doc_prose_value(key_lower: &str, sep: &str, val: &str, quoted: bool) -> bool {
    if is_placeholder_value(val) {
        return true;
    }
    // 含非 ASCII 字符（如中文描述 `password: 密码` / `token: 令牌说明`）视为文档说明而非密钥
    if !val.is_ascii() {
        return true;
    }
    // YAML/Markdown 中 `token: count`、`secret: see-docs` 仅对高歧义短键名且用冒号的无引号纯英文单词适度过滤
    if !quoted && sep == ":" && matches!(key_lower, "token" | "secret" | "password") {
        // 含数字或特殊字符（如 `p@ss1`、`abc123`、`s3cr3t`）几乎必为真实密码/令牌
        let has_digit = val.chars().any(|c| c.is_ascii_digit());
        let has_special = val.chars().any(|c| matches!(c, '!' | '@' | '#' | '$' | '%' | '^' | '&' | '*' | '+' | '=' | '/' | '_'));
        if !has_digit && !has_special && val.len() < 12 {
            // 纯短英文词在冒号后（如 `password: hash` / `token: bearer` / `secret: vault`）大概率为字段类型或说明
            return true;
        }
    }
    false
}

fn push_finding(findings: &mut Vec<&'static str>, label: &'static str) {
    if !findings.contains(&label) {
        findings.push(label);
    }
}

/// 跨行扫描闭合与未闭合 PEM 私钥块，整块替换为 `[REDACTED:PEM_KEY]`。
fn redact_pem_blocks(input: &str, findings: &mut Vec<&'static str>) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_pem = false;
    let lines: Vec<&str> = input.split_inclusive('\n').collect();
    if lines.is_empty() {
        return String::new();
    }

    for line in lines {
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if !in_pem {
            if let Some(m) = PEM_BEGIN_RE.find(trimmed) {
                push_finding(findings, "私钥 PEM 块");
                // 保留 BEGIN 标记前的同一行前缀（如有）
                out.push_str(&trimmed[..m.start()]);
                out.push_str("[REDACTED:PEM_KEY]");
                // 若同一行内就闭合，直接恢复非 PEM 状态
                if PEM_END_RE.is_match(&trimmed[m.end()..]) {
                    if let Some(end_m) = PEM_END_RE.find(&trimmed[m.end()..]) {
                        out.push_str(&trimmed[m.end() + end_m.end()..]);
                    }
                    if line.ends_with('\n') {
                        out.push('\n');
                    }
                } else {
                    if line.ends_with('\n') {
                        out.push('\n');
                    }
                    in_pem = true;
                }
            } else {
                out.push_str(line);
            }
        } else {
            if PEM_END_RE.is_match(trimmed) {
                in_pem = false;
                continue;
            }
            // 未闭合 PEM 遇到空行时结束吞并，保留空行
            if trimmed.trim().is_empty() {
                in_pem = false;
                out.push_str(line);
            }
            // 否则继续吞并私钥正文行（直至 END、空行或 EOF）
        }
    }
    out
}

/// 全文扫描并脱敏敏感凭据（必须在任何长度截断之前调用）。
pub fn scan_and_redact_text(full_text: &str) -> ScanResult {
    let mut findings = Vec::new();

    // 1. 跨行 PEM 私钥状态机
    let mut text = redact_pem_blocks(full_text, &mut findings);

    // 2. URI / DSN 连接串凭据（不设密码长度门槛）
    let mut dsn_hit = false;
    text = DSN_URI_RE
        .replace_all(&text, |caps: &regex::Captures<'_>| {
            let scheme = &caps["scheme"];
            let user = &caps["user"];
            let pass = &caps["pass"];
            if is_placeholder_value(pass) {
                return caps[0].to_string();
            }
            dsn_hit = true;
            if user.is_empty() {
                format!("{scheme}:[REDACTED]@")
            } else {
                format!("{scheme}{user}:[REDACTED]@")
            }
        })
        .into_owned();
    if dsn_hit {
        push_finding(&mut findings, "连接串凭据");
    }

    // 3. 主流令牌与密钥（GitHub / AWS / Aliyun / OpenAI / Slack / JWT / Bearer）
    for (label, re) in TOKEN_PATTERNS.iter() {
        let mut hit = false;
        text = re
            .replace_all(&text, |caps: &regex::Captures<'_>| {
                let raw = &caps[0];
                let low = raw.to_ascii_lowercase();
                if low.contains("changeme")
                    || low.contains("placeholder")
                    || low.contains("your_")
                    || low.contains("xxxxxxxx")
                    || low.contains("<token>")
                    || low.contains("<secret>")
                {
                    return raw.to_string();
                }
                hit = true;
                if *label == "Bearer 令牌" {
                    "Bearer [REDACTED]".to_string()
                } else {
                    "[REDACTED]".to_string()
                }
            })
            .into_owned();
        if hit {
            push_finding(&mut findings, *label);
        }
    }

    // 4. 有引号/无引号 KV 凭据（覆盖短密码如 password=abc / pwd=1234）
    let mut kv_hit = false;
    text = KV_SECRET_RE
        .replace_all(&text, |caps: &regex::Captures<'_>| {
            let key = &caps["key"];
            let sep = &caps["sep"];
            let (val, quote_char) = if let Some(m) = caps.name("dq") {
                (m.as_str(), Some('"'))
            } else if let Some(m) = caps.name("sq") {
                (m.as_str(), Some('\''))
            } else if let Some(m) = caps.name("uq") {
                (m.as_str(), None)
            } else {
                return caps[0].to_string();
            };
            let key_low = key.to_ascii_lowercase();
            if is_doc_prose_value(&key_low, sep, val, quote_char.is_some()) {
                return caps[0].to_string();
            }
            kv_hit = true;
            match quote_char {
                Some(q) => format!("{key}{sep}{q}[REDACTED]{q}"),
                None => format!("{key}{sep}[REDACTED]"),
            }
        })
        .into_owned();
    if kv_hit {
        push_finding(&mut findings, "硬编码敏感凭据赋值");
    }

    ScanResult { redacted: text, findings }
}

/// 知识文档入库/同步门禁：路径或正文命中任一敏感规则即返回阻断原因。
pub fn detect_secret_reason(path: &str, content: &str) -> Option<&'static str> {
    if let Some(r) = sensitive_reason(path) {
        return Some(r);
    }
    let res = scan_and_redact_text(content);
    res.findings.first().copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_closed_and_unclosed_pem_blocks() {
        let closed = "before\n-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA123456\nline2secret\n-----END RSA PRIVATE KEY-----\nafter\n";
        let r1 = scan_and_redact_text(closed);
        assert!(r1.findings.contains(&"私钥 PEM 块"));
        assert!(r1.redacted.contains("[REDACTED:PEM_KEY]"));
        assert!(!r1.redacted.contains("MIIEowIBAAKCAQEA123456"));
        assert!(r1.redacted.contains("before\n"));
        assert!(r1.redacted.contains("after\n"));

        // 未闭合 PEM（直到文末）
        let unclosed_eof = "header\n-----BEGIN PRIVATE KEY-----\nSECRET_LINE_1\nSECRET_LINE_2";
        let r2 = scan_and_redact_text(unclosed_eof);
        assert!(r2.findings.contains(&"私钥 PEM 块"));
        assert!(!r2.redacted.contains("SECRET_LINE_1"));
        assert!(!r2.redacted.contains("SECRET_LINE_2"));
        assert!(r2.redacted.contains("[REDACTED:PEM_KEY]"));

        // 未闭合 PEM（遇到空行后恢复后续安全文本）
        let unclosed_blank = "-----BEGIN EC PRIVATE KEY-----\nSECRET_BODY\n\nnormal paragraph";
        let r3 = scan_and_redact_text(unclosed_blank);
        assert!(r3.findings.contains(&"私钥 PEM 块"));
        assert!(!r3.redacted.contains("SECRET_BODY"));
        assert!(r3.redacted.contains("normal paragraph"));
    }

    #[test]
    fn redacts_short_password_dsn_and_kv_but_allows_placeholders() {
        let pg = "connect postgres://admin:p123@10.0.0.8:5432/prod";
        let r1 = scan_and_redact_text(pg);
        assert!(r1.findings.contains(&"连接串凭据"));
        assert_eq!(r1.redacted, "connect postgres://admin:[REDACTED]@10.0.0.8:5432/prod");

        let redis = "redis://:r9x@127.0.0.1:6379/0";
        let r2 = scan_and_redact_text(redis);
        assert!(r2.findings.contains(&"连接串凭据"));
        assert_eq!(r2.redacted, "redis://:[REDACTED]@127.0.0.1:6379/0");

        let kv = "host=127.0.0.1 password=abc dbname=app pwd=9988";
        let r3 = scan_and_redact_text(kv);
        assert!(r3.findings.contains(&"硬编码敏感凭据赋值"));
        assert!(!r3.redacted.contains("abc"));
        assert!(!r3.redacted.contains("9988"));
        assert!(r3.redacted.contains("host=127.0.0.1"));
        assert!(r3.redacted.contains("dbname=app"));

        // 明确占位词放行
        let safe = "DATABASE_URL=postgres://user:changeme@localhost/demo\napi_key=example\npassword=<secret>";
        let r4 = scan_and_redact_text(safe);
        assert!(!r4.has_findings(), "unexpected findings: {:?}", r4.findings);
    }

    #[test]
    fn redacts_jwt_and_mainstream_tokens_and_filters_sensitive_paths() {
        let jwt = "auth=eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U";
        let r1 = scan_and_redact_text(jwt);
        assert!(r1.findings.contains(&"JWT 令牌"));
        assert!(!r1.redacted.contains("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9"));

        let tokens = "ghp_1234567890abcdef1234567890abcdef AKIAIOSFODNN7EXAMPLE LTAI5tAbCdEf123456 sk-proj-1234567890abcdefghijklmnop Bearer abcdef1234567890abcdef";
        let r2 = scan_and_redact_text(tokens);
        assert!(r2.findings.contains(&"GitHub 访问令牌"));
        assert!(r2.findings.contains(&"AWS Access Key"));
        assert!(r2.findings.contains(&"阿里云 Access Key"));
        assert!(r2.findings.contains(&"OpenAI / Anthropic API Key"));
        assert!(r2.findings.contains(&"Bearer 令牌"));
        assert!(!r2.redacted.contains("ghp_"));
        assert!(!r2.redacted.contains("AKIAIOSFODNN7EXAMPLE"));

        let filtered = filter_sensitive_paths([
            "src/main.rs",
            ".env",
            "backend/.env.production",
            "certs/server.pem",
            ".env.example",
            "docs/overview.md",
        ]);
        assert_eq!(filtered, vec!["src/main.rs", ".env.example", "docs/overview.md"]);
    }

    #[test]
    fn detect_secret_reason_handles_path_and_content() {
        assert_eq!(detect_secret_reason(".env.production", "SAFE=1"), Some("敏感凭据文件路径"));
        assert!(detect_secret_reason("docs/a.md", "postgres://u:pw@host/db").is_some());
        assert_eq!(detect_secret_reason("docs/a.md", "# 正常文档\n密码字段说明：password: 见环境变量\n"), None);
    }
}
