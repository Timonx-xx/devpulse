//! 本机 codex 定位与只读探活。
//!
//! 定位顺序：`DEVPULSE_CODEX_BIN` → 合并 PATH 中的 `codex` → 常见安装目录。若命中的是 npm 垫片
//! （`codex.js` / `codex.cmd` / `codex.ps1`），穿透到平台包内的原生二进制
//! `@openai/codex-<platform>/vendor/<triple>/bin/codex(.exe)`，从而不依赖 node 与 cmd 垫片。
//!
//! 探活只做：`codex --version` + app-server `initialize` + `account/read {refreshToken:false}`；
//! 只回传账号类型与套餐，不回传邮箱 / 用户 ID，不读取任何凭据文件。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::appserver::AppServer;
use crate::env::{apply_agent_proxy_env_std, find_tool, home_dir, quiet_std, tool_path};

#[derive(Debug, Clone, Serialize)]
pub struct CodexBinary {
    pub path: PathBuf,
    /// 是否已穿透 npm 垫片直达原生二进制。
    pub native: bool,
    /// 额外 PATH 前缀（平台包自带的 rg 等）。
    #[serde(skip)]
    pub extra_path: Vec<PathBuf>,
    #[serde(skip)]
    pub env: Vec<(String, String)>,
}

impl CodexBinary {
    pub fn path_env(&self) -> std::ffi::OsString {
        let tp = tool_path();
        let mut dirs = self.extra_path.clone();
        dirs.extend(std::env::split_paths(&tp));
        std::env::join_paths(dirs).unwrap_or(tp)
    }
}

fn target_triple() -> Option<(&'static str, &'static str)> {
    // (triple, npm 平台包名后缀)
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some(("aarch64-apple-darwin", "darwin-arm64")),
        ("macos", "x86_64") => Some(("x86_64-apple-darwin", "darwin-x64")),
        ("windows", "x86_64") => Some(("x86_64-pc-windows-msvc", "win32-x64")),
        ("windows", "aarch64") => Some(("aarch64-pc-windows-msvc", "win32-arm64")),
        ("linux", "x86_64") => Some(("x86_64-unknown-linux-musl", "linux-x64")),
        ("linux", "aarch64") => Some(("aarch64-unknown-linux-musl", "linux-arm64")),
        _ => None,
    }
}

/// 由 npm 包根目录 `.../@openai/codex` 推出原生二进制。
fn native_from_package_root(root: &Path) -> Option<CodexBinary> {
    let (triple, suffix) = target_triple()?;
    let exe = if cfg!(windows) { "codex.exe" } else { "codex" };
    let candidates = [
        root.join("node_modules").join("@openai").join(format!("codex-{suffix}")).join("vendor"),
        root.parent()?.join(format!("codex-{suffix}")).join("vendor"),
        root.join("vendor"),
    ];
    for vendor in candidates {
        let bin = vendor.join(triple).join("bin").join(exe);
        if bin.is_file() {
            let mut extra = Vec::new();
            let p = vendor.join(triple).join("codex-path");
            if p.is_dir() {
                extra.push(p);
            }
            return Some(CodexBinary {
                path: bin,
                native: true,
                extra_path: extra,
                env: vec![
                    ("CODEX_MANAGED_BY_NPM".into(), "1".into()),
                    ("CODEX_MANAGED_PACKAGE_ROOT".into(), root.to_string_lossy().into_owned()),
                ],
            });
        }
    }
    None
}

/// 从命中的 `codex` 入口推断 npm 包根目录。
fn package_root_of(entry: &Path) -> Option<PathBuf> {
    let real = std::fs::canonicalize(entry).unwrap_or_else(|_| entry.to_path_buf());
    // Unix：.../lib/node_modules/@openai/codex/bin/codex.js
    if real.extension().is_some_and(|e| e == "js") {
        return real.parent()?.parent().map(Path::to_path_buf);
    }
    // Windows npm 垫片：%APPDATA%\npm\codex.cmd → %APPDATA%\npm\node_modules\@openai\codex
    let dir = real.parent()?;
    let root = dir.join("node_modules").join("@openai").join("codex");
    root.is_dir().then_some(root)
}

pub fn locate() -> Option<CodexBinary> {
    if let Some(p) = std::env::var_os("DEVPULSE_CODEX_BIN").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(CodexBinary { path: p, native: true, extra_path: vec![], env: vec![] });
    }
    let mut entries: Vec<PathBuf> = Vec::new();
    if let Some(p) = find_tool("codex") {
        entries.push(p);
    }
    if let Some(h) = home_dir() {
        for c in [".local/bin/codex", ".codex/bin/codex"] {
            entries.push(h.join(c));
        }
    }
    let mut fallback_shim: Option<CodexBinary> = None;
    for entry in entries.into_iter().filter(|p| p.exists()) {
        if let Some(root) = package_root_of(&entry)
            && let Some(native) = native_from_package_root(&root)
        {
            return Some(native);
        }
        let is_shim = entry
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("ps1") || e == "js");
        if !is_shim {
            return Some(CodexBinary { path: entry, native: true, extra_path: vec![], env: vec![] });
        }
        // Windows pnpm/volta/scoop 垫片结构与标准 npm 不同时保留 .cmd/.bat 兜底，避免误报未安装
        if fallback_shim.is_none()
            && entry
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
        {
            fallback_shim = Some(CodexBinary { path: entry, native: false, extra_path: vec![], env: vec![] });
        }
    }
    fallback_shim
}

/// 探测结论。「没探测成」与「确实未登录」必须分开：前者应自动重试，不能让用户去登录。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProbeState {
    Ready,
    /// CLI 明确回答没有登录
    NotLoggedIn,
    NotFound,
    /// 超时、进程未就绪或应答异常，登录状态未知
    #[default]
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct CodexProbe {
    pub state: ProbeState,
    pub found: bool,
    pub binary_path: Option<String>,
    pub native: bool,
    pub version: Option<String>,
    pub app_server_ok: bool,
    pub platform_os: Option<String>,
    /// `chatgpt` / `apiKey` / `amazonBedrock` / `gcp` / `none`
    pub account_type: Option<String>,
    pub plan_type: Option<String>,
    pub logged_in: bool,
    pub requires_openai_auth: Option<bool>,
    pub error: Option<String>,
    pub elapsed_ms: u64,
}

/// 只读探活。
pub async fn probe() -> CodexProbe {
    let started = Instant::now();
    let mut out = CodexProbe::default();
    let Some(bin) = tokio::task::spawn_blocking(locate).await.ok().flatten() else {
        out.error = Some("未找到 codex，请先安装：npm i -g @openai/codex，并在终端执行 codex login".into());
        out.state = ProbeState::NotFound;
        out.elapsed_ms = started.elapsed().as_millis() as u64;
        return out;
    };
    out.found = true;
    out.native = bin.native;
    out.binary_path = Some(crate::storage::display_path(&bin.path));
    {
        let b = bin.clone();
        // 首次启动时系统可能在校验程序，限时避免整个探测卡住
        out.version = tokio::time::timeout(Duration::from_secs(10), tokio::task::spawn_blocking(move || {
            let mut cmd = std::process::Command::new(&b.path);
            cmd.arg("--version").env("PATH", b.path_env());
            apply_agent_proxy_env_std(&mut cmd);
            let o = quiet_std(&mut cmd).output().ok()?;
            Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
        }))
        .await
        .ok()
        .and_then(Result::ok)
        .flatten();
    }
    match tokio::time::timeout(Duration::from_secs(40), probe_app_server(&bin)).await {
        Ok(Ok((init, account))) => {
            out.app_server_ok = true;
            out.platform_os = init.get("platformOs").and_then(Value::as_str).map(str::to_string);
            out.requires_openai_auth = account.get("requiresOpenaiAuth").and_then(Value::as_bool);
            out.state = account_state(&account);
            out.logged_in = out.state == ProbeState::Ready;
            match account.get("account").filter(|a| !a.is_null()) {
                Some(a) => {
                    out.account_type = a.get("type").and_then(Value::as_str).map(str::to_string);
                    out.plan_type = a.get("planType").and_then(Value::as_str).map(str::to_string);
                }
                None => out.account_type = Some("none".into()),
            }
        }
        Ok(Err(e)) => out.error = Some(e.to_string()),
        Err(_) => out.error = Some("codex app-server 探活超时".into()),
    }
    out.elapsed_ms = started.elapsed().as_millis() as u64;
    out
}

/// `account/read` 成功应答后的登录判定；自定义 provider 不需要 OpenAI 登录时视为可用。
fn account_state(account: &Value) -> ProbeState {
    let requires = account.get("requiresOpenaiAuth").and_then(Value::as_bool);
    if account.get("account").is_some_and(|a| !a.is_null()) || requires == Some(false) {
        ProbeState::Ready
    } else if account.get("account").is_some() || requires.is_some() {
        ProbeState::NotLoggedIn
    } else {
        ProbeState::Unavailable
    }
}

async fn probe_app_server(bin: &CodexBinary) -> Result<(Value, Value), crate::appserver::RpcError> {
    let (server, init, _rx) = AppServer::spawn(bin, None).await?;
    let account = server.request_timeout("account/read", json!({"refreshToken": false}), Duration::from_secs(20)).await;
    server.shutdown().await;
    Ok((init, account?))
}

#[test]
fn account_state_separates_logged_out_from_unknown() {
    assert_eq!(account_state(&json!({"account": {"type": "chatgpt"}, "requiresOpenaiAuth": true})), ProbeState::Ready);
    assert_eq!(account_state(&json!({"account": null, "requiresOpenaiAuth": false})), ProbeState::Ready);
    assert_eq!(account_state(&json!({"account": null, "requiresOpenaiAuth": true})), ProbeState::NotLoggedIn);
    assert_eq!(account_state(&json!({})), ProbeState::Unavailable);
    // 超时与进程错误走默认值，不得落成未登录
    assert_eq!(CodexProbe::default().state, ProbeState::Unavailable);
}
