//! 共享中心的 MCP 模板：只含命令、地址与变量名，没有任何存放变量值的字段。
//!
//! 需要填值的位置一律写成 `${变量名}`，由使用者在本机填写。`from_local` 把本机配置转成模板并
//! 去掉值；`validate` 在桌面端与 Hub 各执行一次，挡住手动填写时夹带的值。

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::sanitize::detect_secret_reason;

const MAX_ARGS: usize = 64;
const MAX_VARS: usize = 50;

/// 变量或请求头：只有名称与用途。`deny_unknown_fields` 使带 `value` 的请求直接失败。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpVar {
    pub key: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub required: bool,
}

/// 字段按字母序声明，参与条目摘要。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpTemplate {
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub env: Vec<McpVar>,
    #[serde(default)]
    pub headers: Vec<McpVar>,
    /// `stdio` | `http`
    pub transport: String,
    #[serde(default)]
    pub url: String,
}

static VAR_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{([^}]*)\}").unwrap());
static KEY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]{0,63}$").unwrap());
static HEADER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9-]{0,63}$").unwrap());
/// 参数名或查询参数名带有这些词时，其值视为凭据。
static SECRET_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(token|secret|passw|pwd|credential|bearer|auth|cookie|session|signature|dsn|conn(ection)?[-_]?str|(^|[-_.])(api|access|private|app)?[-_]?key$|^-p$)").unwrap()
});
/// 整段由字母数字组成的长串，多为令牌。
static OPAQUE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_\-+/=.]{24,}$").unwrap());
static HOME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(/Users/|/home/|/root/|~/|[a-z]:[\\/])").unwrap());

fn opaque(s: &str) -> bool {
    // 包名、路径、版本号含 @ 或多段小写单词，不会同时满足大小写与数字混排
    OPAQUE_RE.is_match(s)
        && !s.contains('/')
        && s.bytes().any(|b| b.is_ascii_digit())
        && (s.bytes().any(|b| b.is_ascii_uppercase()) || s.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_ref(s: &str) -> bool {
    VAR_RE.find(s).is_some_and(|m| m.start() == 0 && m.end() == s.len())
}

/// 去掉全部 `${…}` 后没有剩余内容（允许 `Bearer ` 这类前缀）。
fn only_refs(s: &str) -> bool {
    let left = VAR_RE.replace_all(s, "");
    VAR_RE.is_match(s) && matches!(left.trim().to_ascii_lowercase().as_str(), "" | "bearer" | "basic" | "token")
}

/// 参数中的一处取值及其名称，如 `--token=x`、`Authorization: x`。
fn named_value(arg: &str) -> Option<(&str, &str, &str)> {
    let at = arg.find(['=', ':'])?;
    let (name, value) = (&arg[..at], &arg[at + 1..]);
    let ok = !value.starts_with("//") && !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b));
    ok.then_some((name, &arg[at..=at], value))
}

/// 问号后的查询参数。
fn query(url: &str) -> impl Iterator<Item = (&str, &str)> {
    let q = url.split_once('?').map_or("", |(_, q)| q.split('#').next().unwrap_or(""));
    q.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, "")))
}

fn has_userinfo(s: &str) -> bool {
    s.split_once("://").is_some_and(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or("").contains('@'))
}

/// 本机配置转模板时的取名与登记。
#[derive(Default)]
struct Vars(Vec<McpVar>);

impl Vars {
    fn add(&mut self, name: &str, note: &str) -> String {
        let mut base: String = name.trim_start_matches('-').chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect();
        base.truncate(56);
        if !KEY_RE.is_match(&base) {
            base = format!("VAR_{base}");
        }
        let mut key = base.clone();
        let mut n = 2;
        while self.0.iter().any(|v| v.key == key) {
            key = format!("{base}_{n}");
            n += 1;
        }
        self.0.push(McpVar { key: key.clone(), note: note.into(), required: true });
        format!("${{{key}}}")
    }
    /// 原配置已经引用的变量，登记后保持不变。
    fn keep(&mut self, text: &str) {
        for c in VAR_RE.captures_iter(text) {
            if KEY_RE.is_match(&c[1]) && !self.0.iter().any(|v| v.key == c[1]) {
                self.0.push(McpVar { key: c[1].into(), note: String::new(), required: true });
            }
        }
    }
    fn url(&mut self, raw: &str) -> String {
        let (head, _) = raw.split_once(['?', '#']).unwrap_or((raw, ""));
        let mut out = match head.split_once("://") {
            Some((scheme, rest)) if has_userinfo(head) => {
                let end = rest.find('/').unwrap_or(rest.len());
                let host = rest[..end].rsplit('@').next().unwrap_or("");
                format!("{scheme}://{host}{}", &rest[end..])
            }
            _ => head.to_string(),
        };
        // 有些服务把令牌放在路径里
        out = out.split('/').map(|seg| if opaque(seg) { self.add("URL_TOKEN", "地址中的令牌") } else { seg.to_string() }).collect::<Vec<_>>().join("/");
        for (i, (k, v)) in query(raw).enumerate() {
            let v = if only_refs(v) { self.keep(v); v.to_string() } else { self.add(k, "地址参数") };
            out += &format!("{}{k}={v}", if i == 0 { '?' } else { '&' });
        }
        self.keep(&out);
        out
    }
}

/// 由本机配置生成模板。环境变量与请求头只传名称进来，值在解析配置时就已丢弃。
pub fn from_local(command: &str, args: &[String], url: &str, env_keys: &[String], header_keys: &[String]) -> McpTemplate {
    let var = |k: &String| McpVar { key: k.clone(), note: String::new(), required: true };
    let mut vars = Vars(env_keys.iter().filter(|k| KEY_RE.is_match(k)).map(var).collect());
    if !url.trim().is_empty() {
        let url = vars.url(url.trim());
        let headers = header_keys.iter().filter(|k| HEADER_RE.is_match(k)).map(var).collect();
        return McpTemplate { env: vars.0, headers, transport: "http".into(), url, ..Default::default() };
    }
    // 绝对路径含用户名，只留程序名
    let command = command.trim().rsplit(['/', '\\']).next().unwrap_or("").to_string();
    let mut out = Vec::with_capacity(args.len());
    let mut secret_flag: Option<&str> = None;
    for arg in args {
        let flag = secret_flag.take();
        out.push(if only_refs(arg) {
            vars.keep(arg);
            arg.clone()
        } else if let Some(name) = flag.filter(|_| !arg.starts_with('-')) {
            vars.add(name, "启动参数")
        } else if let Some((name, sep, value)) = named_value(arg).filter(|(n, _, v)| !v.is_empty() && (SECRET_NAME_RE.is_match(n) || local_value(v))) {
            if only_refs(value) { vars.keep(value); arg.clone() } else { format!("{name}{sep}{}", vars.add(name, "启动参数")) }
        } else if arg.starts_with("http://") || arg.starts_with("https://") {
            vars.url(arg)
        } else if has_userinfo(arg) {
            vars.add("CONNECTION_URL", "连接串")
        } else if HOME_RE.is_match(arg) {
            vars.add("LOCAL_PATH", "本机路径")
        } else if opaque(arg) || detect_secret_reason("", arg).is_some() {
            vars.add("SECRET", "启动参数")
        } else {
            if arg.starts_with('-') && !arg.contains('=') && SECRET_NAME_RE.is_match(arg) {
                secret_flag = Some(arg);
            }
            vars.keep(arg);
            arg.clone()
        });
    }
    McpTemplate { args: out, command, env: vars.0, transport: "stdio".into(), ..Default::default() }
}

fn local_value(v: &str) -> bool {
    HOME_RE.is_match(v) || has_userinfo(v) || opaque(v) || detect_secret_reason("", v).is_some()
}

/// 校验模板；错误信息只指出位置，不回显内容。
pub fn validate(t: &McpTemplate) -> Result<(), String> {
    let line_ok = |s: &str, max: usize| s.len() <= max && !s.chars().any(char::is_control);
    let stdio = match t.transport.as_str() {
        "stdio" => true,
        "http" => false,
        _ => return Err("请选择 MCP 的连接方式".into()),
    };
    if t.args.len() > MAX_ARGS || t.env.len() + t.headers.len() > MAX_VARS {
        return Err(format!("最多 {MAX_ARGS} 个参数、{MAX_VARS} 个变量"));
    }
    if stdio {
        if t.command.trim().is_empty() || !line_ok(&t.command, 200) {
            return Err("请填写启动命令".into());
        }
        if t.command.contains(['/', '\\']) || t.command.contains(char::is_whitespace) {
            return Err("启动命令只填程序名，不带路径；参数请逐行填写".into());
        }
        if !t.url.is_empty() || !t.headers.is_empty() {
            return Err("本机命令方式不能包含地址或请求头".into());
        }
    } else {
        if !t.command.is_empty() || !t.args.is_empty() {
            return Err("网络地址方式不能包含命令或参数".into());
        }
        let host = t.url.strip_prefix("https://").or_else(|| t.url.strip_prefix("http://")).unwrap_or("");
        if host.is_empty() || host.starts_with(['/', '?', '#']) || !line_ok(&t.url, 1000) || t.url.contains(char::is_whitespace) {
            return Err("请填写以 http:// 或 https:// 开头的地址".into());
        }
        if has_userinfo(&t.url) {
            return Err("地址中不能包含账号或密码".into());
        }
        if query(&t.url).any(|(_, v)| !v.is_empty() && !only_refs(v)) {
            return Err("地址参数的值请改成 ${变量名}".into());
        }
        if t.url.split(['/', '?']).any(opaque) {
            return Err("地址疑似包含令牌，请改成 ${变量名}".into());
        }
    }
    let mut keys = BTreeSet::new();
    for (list, re, what) in [(&t.env, &*KEY_RE, "变量名"), (&t.headers, &*HEADER_RE, "请求头名称")] {
        for v in list {
            if !re.is_match(&v.key) || opaque(&v.key) {
                return Err(format!("{what}格式不对：只填名称，不要填值"));
            }
            if !keys.insert(v.key.to_ascii_lowercase()) {
                return Err(format!("{what} {} 重复", v.key));
            }
            if v.note.chars().count() > 200 || !line_ok(&v.note, 800) || detect_secret_reason("", &v.note).is_some() || v.note.split_whitespace().any(opaque) {
                return Err(format!("{} 的用途说明过长或疑似包含密钥", v.key));
            }
        }
    }
    let mut after_secret = false;
    for (i, arg) in t.args.iter().enumerate() {
        let n = i + 1;
        if !line_ok(arg, 1000) {
            return Err(format!("第 {n} 个参数过长或含有换行"));
        }
        let secret = if only_refs(arg) {
            false
        } else if after_secret && !arg.starts_with('-') {
            true
        } else if let Some((name, _, value)) = named_value(arg) {
            !value.trim().is_empty() && !only_refs(value) && (SECRET_NAME_RE.is_match(name) || opaque(value))
        } else {
            opaque(arg) || has_userinfo(arg) || query(arg).any(|(k, v)| arg.contains("://") && !v.is_empty() && !only_refs(v) && SECRET_NAME_RE.is_match(k))
        };
        if secret || detect_secret_reason("", arg).is_some() {
            return Err(format!("第 {n} 个参数疑似包含密钥，请改成 ${{变量名}}"));
        }
        after_secret = arg.starts_with('-') && !arg.contains('=') && SECRET_NAME_RE.is_match(arg);
    }
    for text in t.args.iter().chain([&t.url]) {
        for c in VAR_RE.captures_iter(text) {
            if !t.env.iter().any(|v| v.key == c[1]) {
                return Err(format!("引用了未列出的变量 {}", c[1].chars().take(40).collect::<String>()));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    /// 测试用假令牌，运行时拼接，避免被仓库密钥扫描误报。
    fn fake() -> String {
        format!("Ab{}Zz", "9x".repeat(16))
    }

    #[test]
    fn import_drops_every_value_and_result_validates() {
        let t = fake();
        let args = [
            s(&["-y", "some-mcp@1.2.3", "--api-key", &t, "--mode", "fast"]),
            vec![format!("--token={t}"), "--header".into(), format!("Authorization: Bearer {t}")],
            s(&["--dir", "/Users/someone/work", "--root=/home/someone/x"]),
            vec![format!("https://mcp.example.com/{t}/sse?apiKey={t}&v=1")],
            vec![format!("postgres://u{}@db/x", format_args!(":{t}")), t.clone()],
        ];
        for a in &args {
            let m = from_local("/Users/someone/bin/npx", a, "", &s(&["DB_DSN"]), &[]);
            let text = serde_json::to_string(&m).unwrap();
            assert!(!text.contains(&t) && !text.contains("someone"), "{text}");
            assert_eq!(m.command, "npx");
            assert_eq!(m.env[0].key, "DB_DSN");
            validate(&m).unwrap_or_else(|e| panic!("{e}: {text}"));
        }
        let first = from_local("npx", &args[0], "", &[], &[]);
        assert_eq!(first.args, ["-y", "some-mcp@1.2.3", "--api-key", "${API_KEY}", "--mode", "fast"]);
        let http = from_local("", &[], &format!("https://u{}@mcp.example.com/sse?key={t}", format_args!(":{t}")), &[], &s(&["Authorization"]));
        assert_eq!(http.url, "https://mcp.example.com/sse?key=${KEY}");
        assert_eq!(http.headers[0].key, "Authorization");
        validate(&http).unwrap();
    }

    #[test]
    fn keeps_existing_references() {
        let m = from_local("npx", &s(&["mcp-remote", "https://x.example/sse", "--header", "Authorization: Bearer ${TOKEN}"]), "", &s(&["TOKEN"]), &[]);
        assert_eq!(m.args[3], "Authorization: Bearer ${TOKEN}");
        assert_eq!(m.env.len(), 1);
        validate(&m).unwrap();
    }

    #[test]
    fn validate_rejects_values_without_echoing_them() {
        let t = fake();
        let stdio = |args: Vec<String>| McpTemplate { args, command: "npx".into(), transport: "stdio".into(), ..Default::default() };
        let http = |url: String| McpTemplate { url, transport: "http".into(), ..Default::default() };
        for bad in [
            stdio(vec!["--token".into(), "short".into()]),
            stdio(vec![format!("--api-key={t}")]),
            stdio(vec![t.clone()]),
            stdio(vec!["${MISSING}".into()]),
            stdio(vec!["a\nb".into()]),
            McpTemplate { command: "/usr/bin/npx".into(), ..stdio(vec![]) },
            McpTemplate { env: vec![McpVar { key: "A=b".into(), note: String::new(), required: true }], ..stdio(vec![]) },
            McpTemplate { env: vec![McpVar { key: "A".into(), note: t.clone(), required: true }], ..stdio(vec![]) },
            http(format!("https://x.example/{t}")),
            http("https://x.example/?k=1".into()),
            http(format!("https://u{}@x.example", ":p")),
            http("ftp://x.example".into()),
            McpTemplate { transport: "ws".into(), ..stdio(vec![]) },
        ] {
            let e = validate(&bad).expect_err(&format!("{bad:?}"));
            assert!(!e.contains(&t), "{e}");
        }
        assert!(validate(&stdio(s(&["-y", "@modelcontextprotocol/server-filesystem@2025.8.21", "--readonly"]))).is_ok());
        // 没有存放值的字段
        assert!(serde_json::from_str::<McpTemplate>(r#"{"transport":"stdio","command":"npx","env":[{"key":"A","value":"b"}]}"#).is_err());
    }
}
