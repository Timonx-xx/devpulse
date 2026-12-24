//! 本机工具环境探测（移植自 v1 `agent/doctor.go` 并参考 Hermesh 多 Agent CLI 扫描机制）。
//!
//! GUI 启动（Finder / 开始菜单）时进程拿不到用户登录 Shell 的 PATH（nvm、Homebrew、npm/pnpm/bun/cargo 全局目录、
//! 以及各 Agent 独立安装目录），因此合并：当前 PATH + 登录 Shell PATH（Unix）/ 注册表 User+Machine PATH（Windows）
//! + 常见工具链与 Agent 安装目录。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;

static TOOL_PATH: OnceLock<OsString> = OnceLock::new();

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

/// 合并后的工具 PATH（进程内缓存）。
pub fn tool_path() -> &'static OsString {
    TOOL_PATH.get_or_init(compute_tool_path)
}

/// 列出扫描目录（当前 PATH + 登录 Shell PATH + 常见工具与 Agent 安装目录）。
pub fn scan_dirs() -> Vec<PathBuf> {
    std::env::split_paths(tool_path()).collect()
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
            v.push(l.join("Programs").join("cursor").join("resources").join("app").join("bin"));
            v.push(l.join("pnpm"));
            v.push(l.join("Volta").join("bin"));
            v.push(l.join("mise").join("shims"));
            v.push(l.join("Microsoft").join("WinGet").join("Links"));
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
            v.push(PathBuf::from("/Applications/Claude.app/Contents/MacOS"));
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
    // -i 才会加载 .zshrc（nvm 通常在这里）；用标记包裹避免 rc 中的输出污染。
    let mut child = std::process::Command::new(&shell)
        .args(["-ilc", "printf '__DP_PATH__%s__DP_END__' \"$PATH\""])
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
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout);
    let start = s.find("__DP_PATH__")? + "__DP_PATH__".len();
    let end = s[start..].find("__DP_END__")? + start;
    Some(OsString::from(&s[start..end]))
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
    which::which_in(name, Some(tool_path()), std::env::current_dir().unwrap_or_default()).ok()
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

#[cfg(test)]
mod tests {
    use super::*;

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

        for _ in 0..50 {
            if pid_file.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let gpid = std::fs::read_to_string(&pid_file).unwrap().trim().to_string();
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
