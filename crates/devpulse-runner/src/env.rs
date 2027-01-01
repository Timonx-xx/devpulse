//! 本机工具环境探测（移植自 v1 `agent/doctor.go` 并参考 Hermesh 多 Agent CLI 扫描机制）。
//!
//! GUI 启动（Finder / 开始菜单）时进程拿不到用户登录 Shell 的 PATH（nvm、Homebrew、npm/pnpm/bun/cargo 全局目录、
//! 以及各 Agent 独立安装目录），因此合并：当前 PATH + 登录 Shell PATH（Unix）/ 注册表 User+Machine PATH（Windows）
//! + 常见工具链与 Agent 安装目录。

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, RwLock};

use serde::{Deserialize, Serialize};

static TOOL_PATH: LazyLock<RwLock<Option<OsString>>> = LazyLock::new(|| RwLock::new(None));
static SHELL_PROXY_VARS: LazyLock<RwLock<Option<HashMap<String, String>>>> = LazyLock::new(|| RwLock::new(None));

/// Windows 下禁止子进程弹出控制台窗口。
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 为 std 子进程统一设置“不弹窗”。
pub fn quiet_std(cmd: &mut std::process::Command) -> &mut std::process::Command {
    for name in PROTECTED_ENV.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        cmd.env_remove(name);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// 为 tokio 子进程统一设置“不弹窗”。
pub fn quiet_tokio(cmd: &mut tokio::process::Command) -> &mut tokio::process::Command {
    for name in PROTECTED_ENV.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        cmd.env_remove(name);
    }
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// 将 tokio 子进程放入独立进程组（Unix）便于中断时整棵进程树一起回收。
pub fn isolate_process_group(cmd: &mut tokio::process::Command) -> &mut tokio::process::Command {
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }
    cmd
}

/// 同步回收指定 PID 及其派生出的整棵子进程树（用于 `Drop` 守卫与取消兜底，绝不留下残留孙进程）。
pub fn kill_pid_tree_sync(pid: u32) {
    if pid == 0 {
        return;
    }
    #[cfg(unix)]
    {
        let pgid = format!("-{pid}");
        let pid_s = pid.to_string();
        // 先按父 PID 清理可能另建进程组的直接子进程（避免父进程先退出导致子进程孤儿化）
        let _ = std::process::Command::new("pkill")
            .args(["-9", "-P", &pid_s])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        // 使用 POSIX `-s <SIG> -- -<pgid>` 语法，兼容 macOS(BSD) 与 Linux(util-linux/procps)
        for args in [
            ["-s", "TERM", "--", pgid.as_str()],
            ["-s", "KILL", "--", pgid.as_str()],
            ["-s", "KILL", "--", pid_s.as_str()],
        ] {
            let _ = std::process::Command::new("kill")
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    #[cfg(windows)]
    {
        let mut killer = std::process::Command::new("taskkill");
        killer
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        quiet_std(&mut killer);
        let _ = killer.status();
    }
}

/// RAII 进程树回收守卫：即使异步任务被取消或提前 drop，也会同步终止整个进程组/进程树。
#[derive(Debug, Default)]
pub struct ProcessTreeGuard {
    pid: Option<u32>,
}

impl ProcessTreeGuard {
    pub fn new(pid: Option<u32>) -> Self {
        Self { pid }
    }

    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            kill_pid_tree_sync(pid);
        }
    }
}

/// 终止子进程及其派生出的整棵子进程树，避免中断或删除任务后残留孙进程。
pub async fn kill_process_tree(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        #[cfg(unix)]
        {
            let pgid = format!("-{pid}");
            let pid_s = pid.to_string();
            let _ = tokio::process::Command::new("pkill")
                .args(["-9", "-P", &pid_s])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
            for args in [
                ["-s", "KILL", "--", pgid.as_str()],
                ["-s", "KILL", "--", pid_s.as_str()],
            ] {
                let _ = tokio::process::Command::new("kill")
                    .args(args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .await;
            }
        }
        #[cfg(windows)]
        {
            let mut killer = tokio::process::Command::new("taskkill");
            killer
                .args(["/T", "/F", "/PID", &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            quiet_tokio(&mut killer);
            let _ = killer.status().await;
        }
    }
    let _ = child.kill().await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), child.wait()).await;
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// 合并后的工具 PATH（支持经 `refresh_tool_path()` 热刷新，安装新 CLI 后无需重启即可扫到）。
pub fn tool_path() -> OsString {
    if let Some(cached) = TOOL_PATH.read().unwrap_or_else(|e| e.into_inner()).clone() {
        return cached;
    }
    let computed = compute_tool_path();
    *TOOL_PATH.write().unwrap_or_else(|e| e.into_inner()) = Some(computed.clone());
    computed
}

/// 刷新进程内 PATH 与登录 Shell 代理快照（用于点击「重新检测」或终端安装完成后）。
pub fn refresh_tool_path() {
    *SHELL_PROXY_VARS.write().unwrap_or_else(|e| e.into_inner()) = None;
    let computed = compute_tool_path();
    *TOOL_PATH.write().unwrap_or_else(|e| e.into_inner()) = Some(computed);
}

fn compute_tool_path() -> OsString {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let push_all = |s: &OsString, dirs: &mut Vec<PathBuf>| {
        for d in std::env::split_paths(s) {
            if !d.as_os_str().is_empty() && !dirs.contains(&d) {
                dirs.push(d);
            }
        }
    };
    if let Some(p) = std::env::var_os("PATH") {
        push_all(&p, &mut dirs);
    }
    if let Some(p) = login_shell_path() {
        push_all(&p, &mut dirs);
    }
    for d in extra_dirs() {
        if d.is_dir() && !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    std::env::join_paths(dirs).unwrap_or_default()
}

fn extra_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    let home = home_dir();
    if cfg!(windows) {
        if let Some(a) = std::env::var_os("APPDATA") {
            let a = PathBuf::from(a);
            v.push(a.join("npm"));
            v.push(a.join("Python").join("Scripts"));
        }
        if let Some(l) = std::env::var_os("LOCALAPPDATA") {
            let l = PathBuf::from(l);
            v.push(l.join("Programs").join("Git").join("cmd"));
            v.push(l.join("Programs").join("nodejs"));
            v.push(l.join("Programs").join("Antigravity").join("bin"));
            v.push(l.join("Programs").join("Claude"));
            v.push(l.join("Programs").join("CodeBuddy").join("bin"));
            v.push(l.join("Programs").join("WorkBuddy").join("bin"));
            v.push(l.join("Programs").join("cursor").join("resources").join("app").join("bin"));
            v.push(l.join("pnpm"));
            v.push(l.join("Volta").join("bin"));
            v.push(l.join("mise").join("shims"));
            v.push(l.join("fnm_multishells"));
            v.push(l.join("Microsoft").join("WinGet").join("Links"));
        }
        if let Some(nvm_sym) = std::env::var_os("NVM_SYMLINK") {
            v.push(PathBuf::from(nvm_sym));
        }
        if let Some(h) = &home {
            for rel in [
                ".local\\bin",
                ".cargo\\bin",
                ".bun\\bin",
                ".deno\\bin",
                ".claude\\local",
                ".claude\\bin",
                ".codex\\bin",
                ".opencode\\bin",
                ".antigravity\\bin",
                ".grok\\bin",
                ".gemini\\bin",
                ".kiro\\bin",
                ".goose\\bin",
                ".codebuddy\\bin",
                ".qwen\\bin",
                ".kimi\\bin",
                ".amp\\bin",
                ".factory\\bin",
                ".augment\\bin",
                ".fnm\\current",
                "scoop\\shims",
                "go\\bin",
            ] {
                v.push(h.join(rel));
            }
        }
        v.push(PathBuf::from(r"C:\Program Files\Git\cmd"));
        v.push(PathBuf::from(r"C:\Program Files\nodejs"));
    } else {
        v.push(PathBuf::from("/opt/homebrew/bin"));
        v.push(PathBuf::from("/opt/homebrew/sbin"));
        v.push(PathBuf::from("/usr/local/bin"));
        v.push(PathBuf::from("/usr/bin"));
        if cfg!(target_os = "macos") {
            v.push(PathBuf::from("/Applications/Antigravity.app/Contents/Resources/app/bin"));
            v.push(PathBuf::from("/Applications/Cursor.app/Contents/Resources/app/resources/app/bin"));
            // 不加 Claude.app：里面是桌面应用主程序 `Claude`，不区分大小写的磁盘上会被当成 `claude` 命令
            v.push(PathBuf::from("/Applications/Visual Studio Code.app/Contents/Resources/app/bin"));
        }
        if let Some(h) = &home {
            for rel in [
                ".local/bin",
                ".cargo/bin",
                ".npm-global/bin",
                ".npm/bin",
                ".pnpm",
                "Library/pnpm",
                ".local/share/pnpm",
                ".volta/bin",
                ".asdf/shims",
                ".mise/shims",
                ".bun/bin",
                ".deno/bin",
                ".fnm/current/bin",
                "go/bin",
                // Agent 专属常见安装目录
                ".claude/local",
                ".claude/bin",
                ".codex/bin",
                ".opencode/bin",
                ".antigravity/bin",
                ".gemini/bin",
                ".grok/bin",
                ".cursor/bin",
                ".kiro/bin",
                ".amp/bin",
                ".goose/bin",
                ".kimi/bin",
                ".qwen/bin",
                ".droid/bin",
                ".factory/bin",
                ".augment/bin",
                ".codebuddy/bin",
                ".junie/bin",
                ".aider/bin",
            ] {
                v.push(h.join(rel));
            }
            // nvm 安装的各版本 node/bin（按目录名倒序优先最新版）
            let nvm_dir = h.join(".nvm/versions/node");
            if let Ok(rd) = std::fs::read_dir(&nvm_dir) {
                let mut vers: Vec<PathBuf> = rd.flatten().map(|e| e.path().join("bin")).filter(|p| p.is_dir()).collect();
                vers.sort();
                vers.reverse();
                v.extend(vers);
            }
        }
    }
    v
}

#[cfg(unix)]
fn login_shell_path() -> Option<OsString> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    // -i 才会加载 .zshrc（nvm 与常用 proxy export 通常在这里）；单次执行同时导出 PATH 与白名单代理/证书变量。
    let script = r#"printf '__DP_ENV_BEGIN__\nPATH=%s\n' "$PATH"
for k in HTTP_PROXY HTTPS_PROXY ALL_PROXY NO_PROXY http_proxy https_proxy all_proxy no_proxy SSL_CERT_FILE NODE_EXTRA_CA_CERTS REQUESTS_CA_BUNDLE; do
  eval "v=\${$k:-}"
  if [ -n "$v" ]; then
    printf '%s=%s\n' "$k" "$v"
  fi
done
printf '__DP_ENV_END__\n'"#;
    let mut child = std::process::Command::new(&shell)
        .args(["-ilc", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(30)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let start = s.find("__DP_ENV_BEGIN__")? + "__DP_ENV_BEGIN__".len();
    let body = s[start..].split("__DP_ENV_END__").next().unwrap_or(&s[start..]);
    let mut found_path: Option<OsString> = None;
    let mut proxy_map: HashMap<String, String> = HashMap::new();
    for line in body.lines() {
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if key == "PATH" && !val.is_empty() {
                found_path = Some(OsString::from(val));
            } else if !val.is_empty()
                && matches!(
                    key,
                    "HTTP_PROXY"
                        | "HTTPS_PROXY"
                        | "ALL_PROXY"
                        | "NO_PROXY"
                        | "http_proxy"
                        | "https_proxy"
                        | "all_proxy"
                        | "no_proxy"
                        | "SSL_CERT_FILE"
                        | "NODE_EXTRA_CA_CERTS"
                        | "REQUESTS_CA_BUNDLE"
                )
            {
                proxy_map.insert(key.to_string(), val.to_string());
            }
        }
    }
    *SHELL_PROXY_VARS.write().unwrap_or_else(|e| e.into_inner()) = Some(proxy_map);
    found_path
}

#[cfg(windows)]
fn login_shell_path() -> Option<OsString> {
    let mut cmd = std::process::Command::new("powershell");
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "[Environment]::GetEnvironmentVariable('Path','User') + ';' + [Environment]::GetEnvironmentVariable('Path','Machine')",
    ])
    .stdin(Stdio::null())
    .stderr(Stdio::null());
    let out = quiet_std(&mut cmd).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(OsString::from(String::from_utf8_lossy(&out.stdout).trim().to_string()))
}

/// 在合并 PATH 中查找可执行文件。
pub fn find_tool(name: &str) -> Option<PathBuf> {
    let tp = tool_path();
    which::which_in(name, Some(&tp), std::env::current_dir().unwrap_or_default()).ok()
}

/// 展开以 `~/` 开头的路径。
pub fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("~/").or_else(|| trimmed.strip_prefix("~\\"))
        && let Some(h) = home_dir()
    {
        return h.join(rest);
    }
    PathBuf::from(trimmed)
}

/// 按顺序查找可执行文件：显式覆盖路径/命令 → 候选命令名（合并 PATH + 常见目录）→ `$HOME` 下额外相对路径。
pub fn find_tool_with_extras(names: &[&str], extra_home_rel: &[&str], override_cmd: Option<&str>) -> Option<PathBuf> {
    if let Some(raw) = override_cmd.map(str::trim).filter(|s| !s.is_empty()) {
        let p = expand_tilde(raw);
        if p.is_file() {
            return Some(p);
        }
        if let Some(found) = find_tool(raw) {
            return Some(found);
        }
        return None;
    }
    for name in names {
        if let Some(found) = find_tool(name) {
            return Some(found);
        }
    }
    if let Some(h) = home_dir() {
        for rel in extra_home_rel {
            let p = h.join(rel);
            if is_executable_file(&p) {
                return Some(p);
            }
            #[cfg(windows)]
            for ext in ["exe", "cmd", "bat"] {
                let with_ext = p.with_extension(ext);
                if with_ext.is_file() {
                    return Some(with_ext);
                }
            }
        }
    }
    None
}

fn is_executable_file(p: &Path) -> bool {
    if !p.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).map(|m| m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// 代理环境探测摘要（所有 URL 均已脱敏，绝不含内联账号密码）。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ProxyEnvInspection {
    /// 代理来源：`process_env` | `windows_registry_env` | `windows_system_proxy` | `macos_system_proxy` | `none`
    pub source: String,
    pub http_proxy: Option<String>,
    pub https_proxy: Option<String>,
    pub all_proxy: Option<String>,
    pub no_proxy: Option<String>,
    /// 是否会主动注入到 ACP / CLI 子进程环境变量中
    pub inherited_into_child: bool,
    pub summary: String,
}

/// 脱敏代理 URL 中的内联账号密码（`scheme://user:pass@host:port` → `scheme://***@host:port`）。
pub fn sanitize_proxy_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(scheme_pos) = trimmed.find("://") {
        let after_scheme = &trimmed[scheme_pos + 3..];
        let authority_end = after_scheme.find('/').unwrap_or(after_scheme.len());
        let authority = &after_scheme[..authority_end];
        if let Some(at_pos) = authority.rfind('@') {
            return format!(
                "{}://***@{}",
                &trimmed[..scheme_pos],
                &after_scheme[at_pos + 1..]
            );
        }
    } else if let Some(at_pos) = trimmed.rfind('@') {
        return format!("***@{}", &trimmed[at_pos + 1..]);
    }
    trimmed.to_string()
}

/// 确保 `NO_PROXY` 包含本地回环地址（防止本地 language server / 回环 MCP 流量被代理劫持卡死）。
pub fn ensure_loopback_no_proxy(existing: Option<&str>) -> String {
    let mut items: Vec<String> = Vec::new();
    let mut push_unique = |raw: &str| {
        let s = raw.trim();
        if s.is_empty() || s.eq_ignore_ascii_case("<local>") {
            return;
        }
        if !items.iter().any(|x| x.eq_ignore_ascii_case(s)) {
            items.push(s.to_string());
        }
    };
    if let Some(ex) = existing {
        for part in ex.split([',', ';']) {
            push_unique(part);
        }
    }
    for loopback in ["127.0.0.1", "localhost", "::1"] {
        push_unique(loopback);
    }
    items.join(",")
}

fn ensure_proxy_scheme(raw: &str, default_scheme: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if s.contains("://") {
        Some(s.to_string())
    } else {
        Some(format!("{default_scheme}://{s}"))
    }
}

/// 解析 Windows 注册表 `Internet Settings\ProxyServer` 与 `ProxyOverride`。
///
/// 兼容常见三种格式：
/// - `127.0.0.1:7890`（统一 HTTP/HTTPS 代理，如 Clash/v2rayN 系统代理）
/// - `http=127.0.0.1:7890;https=127.0.0.1:7890;socks=127.0.0.1:7891`
/// - `http://127.0.0.1:7890`
pub fn parse_windows_proxy_server(
    server: &str,
    override_str: Option<&str>,
) -> (Option<String>, Option<String>, Option<String>, Option<String>) {
    let trimmed = server.trim();
    if trimmed.is_empty() {
        return (None, None, None, None);
    }
    let mut http_p: Option<String> = None;
    let mut https_p: Option<String> = None;
    let mut all_p: Option<String> = None;

    if trimmed.contains('=') {
        for part in trimmed.split(';') {
            let Some((k, v)) = part.split_once('=') else { continue };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if val.is_empty() {
                continue;
            }
            match key.as_str() {
                "http" => http_p = ensure_proxy_scheme(val, "http"),
                "https" => https_p = ensure_proxy_scheme(val, "http"),
                "socks" | "socks5" => all_p = ensure_proxy_scheme(val, "socks5"),
                "socks4" => all_p = ensure_proxy_scheme(val, "socks4"),
                _ => {}
            }
        }
        if https_p.is_none() && http_p.is_some() {
            https_p = http_p.clone();
        }
    } else {
        let url = ensure_proxy_scheme(trimmed, "http");
        if url.as_deref().is_some_and(|u| u.starts_with("socks")) {
            all_p = url;
        } else {
            http_p = url.clone();
            https_p = url;
        }
    }

    let no_proxy = if http_p.is_some() || https_p.is_some() || all_p.is_some() {
        Some(ensure_loopback_no_proxy(override_str))
    } else {
        None
    };
    (http_p, https_p, all_p, no_proxy)
}

/// 解析 `reg query` 输出中的键值对（大小写不敏感查找）。
pub fn parse_reg_query_values(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("HKEY_") {
            continue;
        }
        // 格式通常为：    ProxyServer    REG_SZ    127.0.0.1:7890
        let mut parts = trimmed.splitn(3, "    ");
        let name = parts.next().map(str::trim).unwrap_or("");
        let _reg_type = parts.next().map(str::trim).unwrap_or("");
        let value = parts.next().map(str::trim).unwrap_or("");
        if !name.is_empty() && !value.is_empty() {
            map.insert(name.to_ascii_lowercase(), value.to_string());
            continue;
        }
        // 兜底：部分语言环境/空白缩进可能不是固定 4 空格
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if tokens.len() >= 3 && tokens[1].starts_with("REG_") {
            let val_joined = tokens[2..].join(" ");
            map.insert(tokens[0].to_ascii_lowercase(), val_joined);
        }
    }
    map
}

/// 解析 macOS `scutil --proxy` 输出。
pub fn parse_macos_scutil_proxy(
    raw: &str,
) -> (Option<String>, Option<String>, Option<String>, Option<String>) {
    let mut kv: HashMap<String, String> = HashMap::new();
    let mut exceptions: Vec<String> = Vec::new();
    let mut in_exceptions = false;

    for line in raw.lines() {
        let t = line.trim();
        if t.starts_with("ExceptionsList") {
            in_exceptions = true;
            continue;
        }
        if in_exceptions {
            if t == "}" {
                in_exceptions = false;
                continue;
            }
            if let Some((_, v)) = t.split_once(':') {
                let v = v.trim();
                if !v.is_empty() {
                    exceptions.push(v.to_string());
                }
            }
            continue;
        }
        if let Some((k, v)) = t.split_once(':') {
            kv.insert(k.trim().to_string(), v.trim().to_string());
        }
    }

    let build_addr = |enable_k: &str, host_k: &str, port_k: &str, scheme: &str| -> Option<String> {
        if kv.get(enable_k).map(String::as_str) != Some("1") {
            return None;
        }
        let host = kv.get(host_k).map(String::as_str).unwrap_or("").trim();
        if host.is_empty() {
            return None;
        }
        let port = kv.get(port_k).map(String::as_str).unwrap_or("").trim();
        if !port.is_empty() && port != "0" {
            Some(format!("{scheme}://{host}:{port}"))
        } else {
            Some(format!("{scheme}://{host}"))
        }
    };

    let http_p = build_addr("HTTPEnable", "HTTPProxy", "HTTPPort", "http");
    let https_p = build_addr("HTTPSEnable", "HTTPSProxy", "HTTPSPort", "http");
    let all_p = build_addr("SOCKSEnable", "SOCKSProxy", "SOCKSPort", "socks5");
    let no_proxy = if http_p.is_some() || https_p.is_some() || all_p.is_some() {
        let joined = exceptions.join(",");
        Some(ensure_loopback_no_proxy(if joined.is_empty() { None } else { Some(joined.as_str()) }))
    } else {
        None
    };
    (http_p, https_p, all_p, no_proxy)
}

fn read_process_proxy_var(upper: &str, lower: &str) -> Option<String> {
    std::env::var(upper)
        .ok()
        .or_else(|| std::env::var(lower).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(windows)]
fn query_windows_registry(key: &str) -> HashMap<String, String> {
    let mut cmd = std::process::Command::new("reg");
    cmd.args(["query", key])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    quiet_std(&mut cmd);
    let Ok(mut child) = cmd.spawn() else {
        return HashMap::new();
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return HashMap::new();
            }
        }
    }
    let Ok(out) = child.wait_with_output() else {
        return HashMap::new();
    };
    if !out.status.success() {
        return HashMap::new();
    }
    parse_reg_query_values(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(target_os = "macos")]
fn query_macos_system_proxy() -> (Option<String>, Option<String>, Option<String>, Option<String>) {
    let mut cmd = std::process::Command::new("scutil");
    cmd.arg("--proxy")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let Ok(out) = cmd.output() else {
        return (None, None, None, None);
    };
    if !out.status.success() {
        return (None, None, None, None);
    }
    parse_macos_scutil_proxy(&String::from_utf8_lossy(&out.stdout))
}

/// 解析应注入到 ACP/CLI 子进程的代理环境变量与脱敏诊断摘要。
///
/// 解决 Windows（及 macOS GUI 启动）下 `agy` 等 Go/Node CLI 无法读取 WinINET 系统代理或
/// 注册表用户代理环境变量，以及缺少 `NO_PROXY` 回环放行导致 `session/new` 卡死的问题。
pub fn resolve_proxy_env_overrides() -> (Vec<(String, String)>, ProxyEnvInspection) {
    let mut source = "none".to_string();
    let mut http_p = read_process_proxy_var("HTTP_PROXY", "http_proxy");
    let mut https_p = read_process_proxy_var("HTTPS_PROXY", "https_proxy");
    let mut all_p = read_process_proxy_var("ALL_PROXY", "all_proxy");
    let mut no_p = read_process_proxy_var("NO_PROXY", "no_proxy");

    if http_p.is_some() || https_p.is_some() || all_p.is_some() {
        source = "process_env".to_string();
    } else {
        #[cfg(windows)]
        {
            // 1. 先检查 Windows 用户/系统环境变量注册表（用户新配变量或桌面启动未刷新）
            let user_env = query_windows_registry(r"HKCU\Environment");
            let sys_env = query_windows_registry(
                r"HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
            );
            let pick = |k: &str| {
                user_env
                    .get(k)
                    .or_else(|| sys_env.get(k))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            };
            let r_http = pick("http_proxy");
            let r_https = pick("https_proxy");
            let r_all = pick("all_proxy");
            let r_no = pick("no_proxy");
            if r_http.is_some() || r_https.is_some() || r_all.is_some() {
                http_p = r_http;
                https_p = r_https;
                all_p = r_all;
                no_p = r_no;
                source = "windows_registry_env".to_string();
            } else {
                // 2. 检查 Windows WinINET 系统代理（Clash / v2rayN / 企业代理常见配置）
                let inet = query_windows_registry(
                    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
                );
                let enabled = inet
                    .get("proxyenable")
                    .is_some_and(|v| v == "0x1" || v == "1");
                if enabled
                    && let Some(srv) = inet.get("proxyserver")
                {
                    let (w_http, w_https, w_all, w_no) = parse_windows_proxy_server(
                        srv,
                        inet.get("proxyoverride").map(String::as_str),
                    );
                    if w_http.is_some() || w_https.is_some() || w_all.is_some() {
                        http_p = w_http;
                        https_p = w_https;
                        all_p = w_all;
                        no_p = w_no;
                        source = "windows_system_proxy".to_string();
                    }
                }
            }
        }
        #[cfg(unix)]
        {
            // 先检查 Unix 登录 Shell（~/.zshrc / ~/.bash_profile）中导出的代理变量，再回退 macOS 系统代理
            let _ = tool_path();
            let shell_vars = SHELL_PROXY_VARS
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .unwrap_or_default();
            let pick_shell = |u: &str, l: &str| {
                shell_vars
                    .get(u)
                    .or_else(|| shell_vars.get(l))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            };
            let s_http = pick_shell("HTTP_PROXY", "http_proxy");
            let s_https = pick_shell("HTTPS_PROXY", "https_proxy");
            let s_all = pick_shell("ALL_PROXY", "all_proxy");
            let s_no = pick_shell("NO_PROXY", "no_proxy");
            if s_http.is_some() || s_https.is_some() || s_all.is_some() {
                http_p = s_http;
                https_p = s_https;
                all_p = s_all;
                if no_p.is_none() {
                    no_p = s_no;
                }
                source = "login_shell_env".to_string();
            } else {
                #[cfg(target_os = "macos")]
                {
                    let (m_http, m_https, m_all, m_no) = query_macos_system_proxy();
                    if m_http.is_some() || m_https.is_some() || m_all.is_some() {
                        http_p = m_http;
                        https_p = m_https;
                        all_p = m_all;
                        no_p = m_no;
                        source = "macos_system_proxy".to_string();
                    }
                }
            }
        }
    }

    let mut overrides: Vec<(String, String)> = Vec::new();
    let has_any = http_p.is_some() || https_p.is_some() || all_p.is_some();
    let merged_no_proxy = ensure_loopback_no_proxy(no_p.as_deref());
    if has_any {
        no_p = Some(merged_no_proxy.clone());
        if let Some(ref v) = http_p {
            overrides.push(("HTTP_PROXY".into(), v.clone()));
            overrides.push(("http_proxy".into(), v.clone()));
        }
        if let Some(ref v) = https_p {
            overrides.push(("HTTPS_PROXY".into(), v.clone()));
            overrides.push(("https_proxy".into(), v.clone()));
        }
        if let Some(ref v) = all_p {
            overrides.push(("ALL_PROXY".into(), v.clone()));
            overrides.push(("all_proxy".into(), v.clone()));
        }
    }
    // 始终放行本机回环地址，保护本机回环 MCP 不被系统/第三方代理劫持
    overrides.push(("NO_PROXY".into(), merged_no_proxy.clone()));
    overrides.push(("no_proxy".into(), merged_no_proxy));

    // 同步透传登录 Shell 中的证书变量（若当前进程未显式指定）
    #[cfg(unix)]
    if let Some(shell_vars) = SHELL_PROXY_VARS.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
        for cert_key in ["SSL_CERT_FILE", "NODE_EXTRA_CA_CERTS", "REQUESTS_CA_BUNDLE"] {
            if std::env::var_os(cert_key).is_none()
                && let Some(val) = shell_vars.get(cert_key)
                && !val.trim().is_empty()
            {
                overrides.push((cert_key.into(), val.trim().to_string()));
            }
        }
    }

    let safe_http = http_p.as_deref().map(sanitize_proxy_url).filter(|s| !s.is_empty());
    let safe_https = https_p.as_deref().map(sanitize_proxy_url).filter(|s| !s.is_empty());
    let safe_all = all_p.as_deref().map(sanitize_proxy_url).filter(|s| !s.is_empty());

    let summary = match source.as_str() {
        "process_env" => format!(
            "已从进程环境变量继承代理（{}，已放行本地回环 NO_PROXY）",
            safe_https
                .as_deref()
                .or(safe_http.as_deref())
                .or(safe_all.as_deref())
                .unwrap_or("已配置")
        ),
        "login_shell_env" => format!(
            "已从登录 Shell 环境变量自动继承代理（{}，已放行本地回环）",
            safe_https
                .as_deref()
                .or(safe_http.as_deref())
                .or(safe_all.as_deref())
                .unwrap_or("已配置")
        ),
        "windows_registry_env" => format!(
            "已从 Windows 注册表环境变量自动继承代理（{}）",
            safe_https
                .as_deref()
                .or(safe_http.as_deref())
                .or(safe_all.as_deref())
                .unwrap_or("已配置")
        ),
        "windows_system_proxy" => format!(
            "已从 Windows 系统代理自动注入到子进程（{}，已放行本地回环）",
            safe_https
                .as_deref()
                .or(safe_http.as_deref())
                .or(safe_all.as_deref())
                .unwrap_or("已配置")
        ),
        "macos_system_proxy" => format!(
            "已从 macOS 系统代理自动注入到子进程（{}，已放行本地回环）",
            safe_https
                .as_deref()
                .or(safe_http.as_deref())
                .or(safe_all.as_deref())
                .unwrap_or("已配置")
        ),
        _ => "未检测到 HTTP_PROXY / HTTPS_PROXY 或系统代理（若访问 Google/海外模型接口需代理，请开启系统代理或配置 HTTPS_PROXY 后重试）".into(),
    };

    let inspection = ProxyEnvInspection {
        source,
        http_proxy: safe_http,
        https_proxy: safe_https,
        all_proxy: safe_all,
        no_proxy: no_p,
        inherited_into_child: has_any,
        summary,
    };
    (overrides, inspection)
}

/// 构造追加 `core.longpaths=true` 后的 `GIT_CONFIG_*` 环境变量增量（兼容 Git >= 2.31）。
/// 保留已有 `GIT_CONFIG_COUNT` 条目；若已声明 `core.longpaths` 或计数非法则不做修改。
pub fn git_longpaths_env_overrides<'a, I>(existing: I) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut map: HashMap<String, String> = HashMap::new();
    for (k, v) in existing {
        if k.starts_with("GIT_CONFIG_") {
            map.insert(k.to_string(), v.to_string());
        }
    }
    let count: usize = match map.get("GIT_CONFIG_COUNT").map(|s| s.trim()) {
        None | Some("") => 0,
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) => n,
            Err(_) => return Vec::new(),
        },
    };
    for i in 0..count {
        let key_name = format!("GIT_CONFIG_KEY_{i}");
        if map
            .get(&key_name)
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("core.longpaths"))
        {
            return Vec::new();
        }
    }
    vec![
        ("GIT_CONFIG_COUNT".into(), (count + 1).to_string()),
        (format!("GIT_CONFIG_KEY_{count}"), "core.longpaths".into()),
        (format!("GIT_CONFIG_VALUE_{count}"), "true".into()),
    ]
}

/// Windows 下为 Agent 子进程注入 `GIT_CONFIG_*` 以确保其内部调用的 `git` 默认开启 `core.longpaths=true`。
pub fn apply_windows_git_longpaths_env_std(cmd: &mut std::process::Command) -> &mut std::process::Command {
    #[cfg(windows)]
    {
        let vars: Vec<(String, String)> = std::env::vars().collect();
        let overrides = git_longpaths_env_overrides(vars.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        for (k, v) in overrides {
            cmd.env(k, v);
        }
    }
    cmd
}

/// Windows 下为 tokio Agent 子进程注入 `GIT_CONFIG_*` 以确保其内部调用的 `git` 默认开启 `core.longpaths=true`。
pub fn apply_windows_git_longpaths_env_tokio(cmd: &mut tokio::process::Command) -> &mut tokio::process::Command {
    #[cfg(windows)]
    {
        let vars: Vec<(String, String)> = std::env::vars().collect();
        let overrides = git_longpaths_env_overrides(vars.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        for (k, v) in overrides {
            cmd.env(k, v);
        }
    }
    cmd
}

/// 为 std Agent 子进程统一注入代理环境变量与本机回环 `NO_PROXY` 豁免（Windows 同步注入 Git 长路径配置）。
pub fn apply_agent_proxy_env_std(cmd: &mut std::process::Command) -> &mut std::process::Command {
    let (overrides, _) = resolve_proxy_env_overrides();
    for (k, v) in overrides {
        cmd.env(k, v);
    }
    // 由喵陌启动的会话不触发 `miaomo-bot hook`，避免自己唤醒自己
    cmd.env("MIAOMO_RUN", "1");
    apply_windows_git_longpaths_env_std(cmd);
    cmd
}

/// 为 tokio Agent 子进程统一注入代理环境变量与本机回环 `NO_PROXY` 豁免（Windows 同步注入 Git 长路径配置）。
pub fn apply_agent_proxy_env_tokio(cmd: &mut tokio::process::Command) -> &mut tokio::process::Command {
    let (overrides, _) = resolve_proxy_env_overrides();
    for (k, v) in overrides {
        cmd.env(k, v);
    }
    // 由喵陌启动的会话不触发 `miaomo-bot hook`，避免自己唤醒自己
    cmd.env("MIAOMO_RUN", "1");
    apply_windows_git_longpaths_env_tokio(cmd);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_windows_and_macos_proxy_and_sanitizes_credentials() {
        assert_eq!(
            sanitize_proxy_url("http://alice:s3cr3t@127.0.0.1:7890"),
            "http://***@127.0.0.1:7890"
        );
        assert_eq!(
            sanitize_proxy_url("http://127.0.0.1:7890"),
            "http://127.0.0.1:7890"
        );

        let (h, hs, all, no) = parse_windows_proxy_server("127.0.0.1:7890", Some("localhost;10.*;<local>"));
        assert_eq!(h.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(hs.as_deref(), Some("http://127.0.0.1:7890"));
        assert!(all.is_none());
        let no_s = no.unwrap();
        assert!(no_s.contains("127.0.0.1") && no_s.contains("localhost") && no_s.contains("::1") && no_s.contains("10.*"));
        assert!(!no_s.contains("<local>"));

        let (h2, hs2, all2, _) = parse_windows_proxy_server(
            "http=127.0.0.1:7890;https=127.0.0.1:7891;socks=127.0.0.1:7892",
            None,
        );
        assert_eq!(h2.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(hs2.as_deref(), Some("http://127.0.0.1:7891"));
        assert_eq!(all2.as_deref(), Some("socks5://127.0.0.1:7892"));

        let reg_sample = "\nHKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings\n    ProxyEnable    REG_DWORD    0x1\n    ProxyServer    REG_SZ    127.0.0.1:7897\n    ProxyOverride    REG_SZ    localhost;127.*;<local>\n";
        let reg_map = parse_reg_query_values(reg_sample);
        assert_eq!(reg_map.get("proxyenable").map(String::as_str), Some("0x1"));
        assert_eq!(reg_map.get("proxyserver").map(String::as_str), Some("127.0.0.1:7897"));

        let scutil_sample = "<dictionary> {\n  ExceptionsList : <array> {\n    0 : *.local\n    1 : 169.254/16\n  }\n  HTTPEnable : 1\n  HTTPPort : 7890\n  HTTPProxy : 127.0.0.1\n  HTTPSEnable : 1\n  HTTPSPort : 7890\n  HTTPSProxy : 127.0.0.1\n  SOCKSEnable : 1\n  SOCKSPort : 7891\n  SOCKSProxy : 127.0.0.1\n}\n";
        let (mh, mhs, mall, mno) = parse_macos_scutil_proxy(scutil_sample);
        assert_eq!(mh.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(mhs.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(mall.as_deref(), Some("socks5://127.0.0.1:7891"));
        assert!(mno.unwrap().contains("*.local"));
    }

    #[test]
    fn git_longpaths_env_overrides_appends_safely_without_clobbering() {
        // 空环境：从 0 追加
        let empty: Vec<(&str, &str)> = vec![];
        assert_eq!(
            git_longpaths_env_overrides(empty),
            vec![
                ("GIT_CONFIG_COUNT".into(), "1".into()),
                ("GIT_CONFIG_KEY_0".into(), "core.longpaths".into()),
                ("GIT_CONFIG_VALUE_0".into(), "true".into()),
            ]
        );

        // 已有 2 项：保留并在索引 2 追加
        let existing = vec![
            ("GIT_CONFIG_COUNT", "2"),
            ("GIT_CONFIG_KEY_0", "user.name"),
            ("GIT_CONFIG_VALUE_0", "Alice"),
            ("GIT_CONFIG_KEY_1", "core.autocrlf"),
            ("GIT_CONFIG_VALUE_1", "false"),
        ];
        assert_eq!(
            git_longpaths_env_overrides(existing),
            vec![
                ("GIT_CONFIG_COUNT".into(), "3".into()),
                ("GIT_CONFIG_KEY_2".into(), "core.longpaths".into()),
                ("GIT_CONFIG_VALUE_2".into(), "true".into()),
            ]
        );

        // 已显式声明 core.longpaths：不重复追加
        let already = vec![
            ("GIT_CONFIG_COUNT", "1"),
            ("GIT_CONFIG_KEY_0", "CORE.LONGPATHS"),
            ("GIT_CONFIG_VALUE_0", "false"),
        ];
        assert!(git_longpaths_env_overrides(already).is_empty());

        // 非法 GIT_CONFIG_COUNT：跳过不破坏
        let invalid = vec![("GIT_CONFIG_COUNT", "not-a-number")];
        assert!(git_longpaths_env_overrides(invalid).is_empty());
    }

    #[test]
    fn expand_tilde_resolves_home_when_present() {
        let p = expand_tilde("~/bin/my-agent");
        if let Some(h) = home_dir() {
            assert_eq!(p, h.join("bin/my-agent"));
        }
        assert_eq!(expand_tilde("/usr/local/bin/tool"), PathBuf::from("/usr/local/bin/tool"));
    }

    #[test]
    fn find_tool_with_override_file() {
        let dir = std::env::temp_dir().join(format!("dp-env-test-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("fake-agent");
        std::fs::write(&fake, "#!/bin/sh\necho 1.0\n").unwrap();
        let found = find_tool_with_extras(&["nonexistent-xyz-agent"], &[], Some(&fake.to_string_lossy()));
        assert_eq!(found, Some(fake));
        let missing = find_tool_with_extras(&["nonexistent-xyz-agent"], &[], Some("/no/such/agent/bin"));
        assert!(missing.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn process_tree_guard_kills_grandchild_on_drop() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("dp-guard-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("gc.pid");
        let script = dir.join("spawn.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\nsleep 30 &\necho $! > {:?}\nwait\n", pid_file.to_string_lossy()),
        )
        .unwrap();
        let mut perm = std::fs::metadata(&script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&script, perm).unwrap();

        let mut cmd = tokio::process::Command::new(&script);
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        isolate_process_group(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let guard = ProcessTreeGuard::new(child.id());

        let mut gpid = String::new();
        for _ in 0..100 {
            if let Ok(raw) = std::fs::read_to_string(&pid_file) {
                let t = raw.trim();
                if !t.is_empty() {
                    gpid = t.to_string();
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(!gpid.is_empty());

        // 模拟调用方未显式 shutdown 直接 drop 守卫
        drop(guard);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), child.wait()).await;
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        let alive = std::process::Command::new("kill")
            .args(["-0", &gpid])
            .status()
            .is_ok_and(|s| s.success());
        assert!(!alive, "ProcessTreeGuard drop 后孙进程 {gpid} 必须已被终止");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// Keep previously configured names protected for the lifetime of the desktop process.
static PROTECTED_ENV: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new([crate::pds::secrets::DEFAULT_TOKEN_ENV_VAR.to_owned()].into()));

pub(crate) fn protect_token(name: String) {
    if crate::pds::secrets::is_valid_env_var_name(&name) {
        PROTECTED_ENV.lock().unwrap_or_else(|e| e.into_inner()).insert(name);
    }
}

#[test]
fn agent_environment_excludes_pds() {
    protect_token("TEST_PDS_CUSTOM".into());
    let mut cmd = tokio::process::Command::new("unused");
    quiet_tokio(&mut cmd);
    for key in ["TEST_PDS_CUSTOM", "DEVPULSE_PDS_MCP_TOKEN"] {
        assert!(cmd.as_std().get_envs().any(|(k, v)| k == key && v.is_none()));
    }
}
