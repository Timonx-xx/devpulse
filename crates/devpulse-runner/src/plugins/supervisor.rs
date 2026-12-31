//! 进程外插件通用进程监管器（`ProcessSupervisor`）。
//!
//! 提炼自 `agents/acp.rs` 的跨平台 `stdio` 换行 JSON-RPC 2.0 管理能力：
//! - 启动前强制 `env_clear()` 净空宿主环境变量，仅按白名单注入工具链 `PATH`、系统代理、
//!   回环 `NO_PROXY=127.0.0.1,localhost,::1` 及该插件显式声明的凭据槽位；
//! - 默认工作目录锁定为 `<data_dir>/plugin-data/<slug>/`（除非已获授当前任务 `workspace_*` 权限）；
//! - 纳入 `ProcessTreeGuard` 防止孤儿进程树残留；
//! - 采集有界且经 `scan_and_redact_text` 脱敏的 `stderr` 环形诊断缓冲；
//! - 首条消息执行 `miaomo/initialize` 握手协商 `plugin_api_version` 与 `capabilities`。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use devpulse_core::plugin_pkg::{
    HOST_PLUGIN_API_MAJOR, HOST_PLUGIN_API_VERSION, PluginManifest, PluginProcessPerm,
    parse_api_version,
};
use devpulse_core::sanitize::scan_and_redact_text;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::env::{
    ProcessTreeGuard, apply_windows_git_longpaths_env_tokio, find_tool, isolate_process_group,
    kill_process_tree, quiet_tokio, resolve_proxy_env_overrides, tool_path,
};

pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_STDERR_LINES: usize = 60;
const MAX_STDERR_BYTES: usize = 12 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeCheck {
    pub runtime: String,
    pub available: bool,
    pub resolved_binary: Option<String>,
    pub hint: Option<String>,
}

/// 检测宿主是否具备插件声明的外部运行时（缺失时在安装预览直接给出明确中文指引）。
pub fn check_process_runtime(proc: &PluginProcessPerm) -> RuntimeCheck {
    let candidates: Vec<&str> = match proc.runtime.as_str() {
        "node" => vec!["node"],
        "python3" => vec!["python3", "python"],
        "python" => vec!["python", "python3"],
        "sh" => vec!["sh"],
        "pwsh" => vec!["pwsh", "powershell"],
        "npx" => vec!["npx"],
        "uvx" => vec!["uvx"],
        "external" => {
            if proc.entrypoint.trim().is_empty() {
                vec![]
            } else {
                vec![proc.entrypoint.trim()]
            }
        }
        other => vec![other],
    };

    for bin_name in &candidates {
        if let Some(found) = find_tool(bin_name) {
            return RuntimeCheck {
                runtime: proc.runtime.clone(),
                available: true,
                resolved_binary: Some(found.to_string_lossy().into_owned()),
                hint: None,
            };
        }
    }

    let hint = match proc.runtime.as_str() {
        "node" | "npx" => format!(
            "本机未检测到 {} 运行时，请先安装 Node.js（https://nodejs.org 或 brew install node）",
            proc.runtime
        ),
        "python3" | "python" => "本机未检测到 Python 3 运行时，请先安装 Python 3".into(),
        "uvx" => "本机未检测到 uvx，请先安装 uv（https://docs.astral.sh/uv/）".into(),
        "pwsh" => "本机未检测到 PowerShell 运行时".into(),
        _ => format!(
            "本机未检测到外部命令「{}」，请确认已安装并加入 PATH",
            if proc.entrypoint.is_empty() {
                &proc.runtime
            } else {
                &proc.entrypoint
            }
        ),
    };

    RuntimeCheck {
        runtime: proc.runtime.clone(),
        available: false,
        resolved_binary: None,
        hint: Some(hint),
    }
}

/// 解析插件子进程的实际可执行文件与启动参数。
pub fn resolve_spawn_command(
    install_dir: &Path,
    proc: &PluginProcessPerm,
) -> Result<(PathBuf, Vec<String>), String> {
    let check = check_process_runtime(proc);
    let Some(bin_str) = check.resolved_binary else {
        return Err(check.hint.unwrap_or_else(|| "缺少插件运行时".into()));
    };
    let bin = PathBuf::from(bin_str);
    let mut args = Vec::new();
    match proc.runtime.as_str() {
        "node" | "python3" | "python" | "sh" => {
            let entry = install_dir.join(&proc.entrypoint);
            let canon_root = install_dir
                .canonicalize()
                .map_err(|e| format!("无法定位插件安装目录：{e}"))?;
            let canon_entry = entry
                .canonicalize()
                .map_err(|_| format!("找不到插件入口文件：{}", proc.entrypoint))?;
            if !canon_entry.starts_with(&canon_root) {
                return Err("插件入口文件越出插件目录边界，已拦截启动".into());
            }
            args.push(canon_entry.to_string_lossy().into_owned());
            args.extend(proc.args.iter().cloned());
        }
        "pwsh" => {
            let entry = install_dir.join(&proc.entrypoint);
            let canon_root = install_dir
                .canonicalize()
                .map_err(|e| format!("无法定位插件安装目录：{e}"))?;
            let canon_entry = entry
                .canonicalize()
                .map_err(|_| format!("找不到插件入口文件：{}", proc.entrypoint))?;
            if !canon_entry.starts_with(&canon_root) {
                return Err("插件入口文件越出插件目录边界，已拦截启动".into());
            }
            args.extend([
                "-NoProfile".into(),
                "-ExecutionPolicy".into(),
                "Bypass".into(),
                "-File".into(),
                canon_entry.to_string_lossy().into_owned(),
            ]);
            args.extend(proc.args.iter().cloned());
        }
        "npx" | "uvx" => {
            if !proc.entrypoint.trim().is_empty() {
                args.push(proc.entrypoint.trim().to_string());
            }
            args.extend(proc.args.iter().cloned());
        }
        "external" => {
            args.extend(proc.args.iter().cloned());
        }
        _ => return Err(format!("不支持的插件运行时：{}", proc.runtime)),
    }
    Ok((bin, args))
}

#[derive(Debug, Clone)]
pub enum PluginInbound {
    Notification {
        slug: String,
        method: String,
        params: Value,
    },
    Request {
        slug: String,
        id: Value,
        method: String,
        params: Value,
    },
    Exited {
        slug: String,
        stderr_tail: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    #[error("{0}")]
    Spawn(String),
    #[error("插件子进程已退出（{0}）")]
    Closed(String),
    #[error("插件 RPC {method} 超时（>{timeout_ms}ms）")]
    Timeout { method: String, timeout_ms: u64 },
    #[error("插件 RPC {method} 返回错误（{code}）：{message}")]
    Remote {
        method: String,
        code: i64,
        message: String,
    },
    #[error("插件协议版本不兼容：{0}")]
    IncompatibleApi(String),
}

type PendingMap = Arc<StdMutex<HashMap<i64, oneshot::Sender<Result<Value, (i64, String)>>>>>;

#[derive(Default)]
struct RedactedStderrRing {
    lines: VecDeque<String>,
    bytes: usize,
}

impl RedactedStderrRing {
    fn push(&mut self, raw_line: &str) {
        let trimmed = raw_line.trim_end_matches(['\r', '\n']).trim();
        if trimmed.is_empty() {
            return;
        }
        let redacted = scan_and_redact_text(trimmed).redacted;
        let capped: String = if redacted.len() > 480 {
            let mut s: String = redacted.chars().take(220).collect();
            s.push('…');
            s
        } else {
            redacted
        };
        let len = capped.len() + 1;
        while self.lines.len() >= MAX_STDERR_LINES || self.bytes + len > MAX_STDERR_BYTES {
            if let Some(old) = self.lines.pop_front() {
                self.bytes = self.bytes.saturating_sub(old.len() + 1);
            } else {
                break;
            }
        }
        self.bytes += len;
        self.lines.push_back(capped);
    }

    fn snapshot(&self) -> String {
        self.lines.iter().cloned().collect::<Vec<_>>().join("\n")
    }
}

struct PendingCleanup {
    pending: PendingMap,
    id: i64,
}

impl Drop for PendingCleanup {
    fn drop(&mut self) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

pub struct ProcessSupervisor {
    pub slug: String,
    stdin: Mutex<ChildStdin>,
    next_id: AtomicI64,
    pending: PendingMap,
    child: Mutex<Child>,
    process_guard: StdMutex<ProcessTreeGuard>,
    stderr_ring: Arc<StdMutex<RedactedStderrRing>>,
    pub negotiated_api_version: String,
    pub negotiated_capabilities: Vec<String>,
}

pub struct SpawnPluginSpec<'a> {
    pub manifest: &'a PluginManifest,
    pub install_dir: &'a Path,
    pub plugin_data_dir: &'a Path,
    pub task_workspace: Option<&'a Path>,
    pub granted_fs: &'a [String],
    pub injected_secrets: &'a BTreeMap<String, String>,
    pub config: &'a Value,
    pub skip_miaomo_handshake: bool,
}

/// 为受管插件构造净空且最小授权的 `tokio::process::Command`。
pub fn build_isolated_plugin_command(
    spec: &SpawnPluginSpec<'_>,
) -> Result<(Command, PathBuf), String> {
    let proc = spec
        .manifest
        .permissions
        .process
        .as_ref()
        .ok_or("插件未声明 [permissions.process]，禁止启动本地子进程")?;
    let (bin, args) = resolve_spawn_command(spec.install_dir, proc)?;

    std::fs::create_dir_all(spec.plugin_data_dir)
        .map_err(|e| format!("创建插件私有数据目录失败：{e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(
            spec.plugin_data_dir,
            std::fs::Permissions::from_mode(0o700),
        );
    }
    let tmp_dir = spec.plugin_data_dir.join("tmp");
    let _ = std::fs::create_dir_all(&tmp_dir);

    let can_use_workspace = spec
        .granted_fs
        .iter()
        .any(|p| p == "workspace_read" || p == "workspace_write");
    let cwd = match (spec.task_workspace, can_use_workspace) {
        (Some(ws), true) if ws.is_dir() => ws.to_path_buf(),
        _ => spec.plugin_data_dir.to_path_buf(),
    };

    let mut cmd = Command::new(&bin);
    // 核心安全边界：先 env_clear() 剥离宿主环境，杜绝泄露宿主 API Key / Token / SSH_AUTH_SOCK
    cmd.env_clear();
    isolate_process_group(quiet_tokio(&mut cmd));
    apply_windows_git_longpaths_env_tokio(&mut cmd);

    cmd.args(&args)
        .current_dir(&cwd)
        .env("PATH", tool_path())
        .env("TMPDIR", &tmp_dir)
        .env("TEMP", &tmp_dir)
        .env("TMP", &tmp_dir)
        .env("MIAOMO_PLUGIN_SLUG", &spec.manifest.slug)
        .env("MIAOMO_PLUGIN_DATA_DIR", spec.plugin_data_dir)
        .env("MIAOMO_PLUGIN_API_VERSION", HOST_PLUGIN_API_VERSION)
        .env("DEVPULSE_PLUGIN_SLUG", &spec.manifest.slug)
        .env("DEVPULSE_PLUGIN_DATA_DIR", spec.plugin_data_dir)
        .env("DEVPULSE_PLUGIN_API_VERSION", HOST_PLUGIN_API_VERSION);

    #[cfg(windows)]
    {
        for sys_var in ["SystemRoot", "SYSTEMROOT", "COMSPEC", "PATHEXT", "WINDIR"] {
            if let Ok(v) = std::env::var(sys_var) {
                cmd.env(sys_var, v);
            }
        }
    }
    #[cfg(unix)]
    {
        if let Ok(lang) = std::env::var("LANG") {
            cmd.env("LANG", lang);
        } else {
            cmd.env("LANG", "en_US.UTF-8");
        }
    }

    // 继承系统代理并强制保底本地回环直连
    for (k, v) in resolve_proxy_env_overrides().0 {
        cmd.env(k, v);
    }
    cmd.env("NO_PROXY", "127.0.0.1,localhost,::1")
        .env("no_proxy", "127.0.0.1,localhost,::1");

    // 仅注入该插件自身在 [permissions.secrets] 声明且已授权的凭据槽位
    let declared_keys: std::collections::HashSet<&str> = spec
        .manifest
        .permissions
        .secrets
        .iter()
        .map(|s| s.key.as_str())
        .collect();
    for (k, v) in spec.injected_secrets {
        if declared_keys.contains(k.as_str()) && !v.is_empty() {
            cmd.env(k, v);
        }
    }

    Ok((cmd, cwd))
}

impl ProcessSupervisor {
    pub async fn spawn(
        spec: SpawnPluginSpec<'_>,
        inbound_tx: Option<mpsc::UnboundedSender<PluginInbound>>,
        handshake_timeout: Duration,
    ) -> Result<Arc<Self>, SupervisorError> {
        if !spec.manifest.is_api_compatible() {
            return Err(SupervisorError::IncompatibleApi(format!(
                "插件要求 plugin_api_version={}，当前宿主支持 {}.x",
                spec.manifest.plugin_api_version, HOST_PLUGIN_API_MAJOR
            )));
        }

        let (mut cmd, _) =
            build_isolated_plugin_command(&spec).map_err(SupervisorError::Spawn)?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| SupervisorError::Spawn(format!("启动插件子进程失败：{e}")))?;
        let guard = ProcessTreeGuard::new(child.id());
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| SupervisorError::Spawn("无法打开插件 stdin 管道".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| SupervisorError::Spawn("无法打开插件 stdout 管道".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| SupervisorError::Spawn("无法打开插件 stderr 管道".into()))?;

        let stderr_ring = Arc::new(StdMutex::new(RedactedStderrRing::default()));
        {
            let ring_c = stderr_ring.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    ring_c.lock().unwrap_or_else(|e| e.into_inner()).push(&line);
                }
            });
        }

        let pending: PendingMap = Arc::new(StdMutex::new(HashMap::new()));
        let slug = spec.manifest.slug.clone();
        {
            let pending_c = pending.clone();
            let ring_c = stderr_ring.clone();
            let slug_c = slug.clone();
            let tx_c = inbound_tx.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stdout).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                        ring_c
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(&format!("[stdout 非 JSON] {trimmed}"));
                        continue;
                    };
                    let has_method = msg.get("method").and_then(Value::as_str).is_some();
                    let has_id = msg.get("id").is_some() && !msg["id"].is_null();
                    match (has_method, has_id) {
                        (false, true) => {
                            if let Some(id) = msg["id"].as_i64()
                                && let Some(waiter) = pending_c
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .remove(&id)
                            {
                                if let Some(err) = msg.get("error") {
                                    let code = err
                                        .get("code")
                                        .and_then(Value::as_i64)
                                        .unwrap_or(-32000);
                                    let m = err
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("插件错误");
                                    let clean_m = scan_and_redact_text(m).redacted;
                                    let _ = waiter.send(Err((code, clean_m)));
                                } else {
                                    let _ = waiter.send(Ok(msg
                                        .get("result")
                                        .cloned()
                                        .unwrap_or(Value::Null)));
                                }
                            }
                        }
                        (true, true) => {
                            if let Some(ref tx) = tx_c {
                                let _ = tx.send(PluginInbound::Request {
                                    slug: slug_c.clone(),
                                    id: msg["id"].clone(),
                                    method: msg["method"].as_str().unwrap_or("").to_string(),
                                    params: msg.get("params").cloned().unwrap_or(Value::Null),
                                });
                            }
                        }
                        (true, false) => {
                            if let Some(ref tx) = tx_c {
                                let _ = tx.send(PluginInbound::Notification {
                                    slug: slug_c.clone(),
                                    method: msg["method"].as_str().unwrap_or("").to_string(),
                                    params: msg.get("params").cloned().unwrap_or(Value::Null),
                                });
                            }
                        }
                        (false, false) => {}
                    }
                }
                // stdout EOF：唤醒全部挂起请求
                let waiters: Vec<_> = pending_c
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .drain()
                    .map(|(_, w)| w)
                    .collect();
                for w in waiters {
                    let _ = w.send(Err((-32099, "插件子进程已关闭标准输出".into())));
                }
                if let Some(ref tx) = tx_c {
                    let tail = ring_c.lock().unwrap_or_else(|e| e.into_inner()).snapshot();
                    let _ = tx.send(PluginInbound::Exited {
                        slug: slug_c,
                        stderr_tail: tail,
                    });
                }
            });
        }

        let sup = Arc::new(Self {
            slug: slug.clone(),
            stdin: Mutex::new(stdin),
            next_id: AtomicI64::new(1),
            pending,
            child: Mutex::new(child),
            process_guard: StdMutex::new(guard),
            stderr_ring,
            negotiated_api_version: HOST_PLUGIN_API_VERSION.to_string(),
            negotiated_capabilities: Vec::new(),
        });

        if !spec.skip_miaomo_handshake {
            let init_params = json!({
                "api_version": HOST_PLUGIN_API_VERSION,
                "host": "miaomo",
                "plugin_slug": spec.manifest.slug,
                "plugin_data_dir": spec.plugin_data_dir.to_string_lossy(),
                "config": spec.config,
            });
            match sup
                .call("miaomo/initialize", init_params, handshake_timeout)
                .await
            {
                Ok(res) => {
                    if let Some(peer_ver) = res
                        .get("api_version")
                        .or_else(|| res.get("protocol_version"))
                        .and_then(Value::as_str)
                    {
                        match parse_api_version(peer_ver) {
                            Some((maj, _)) if maj == HOST_PLUGIN_API_MAJOR => {}
                            _ => {
                                sup.shutdown().await;
                                return Err(SupervisorError::IncompatibleApi(format!(
                                    "插件握手返回不兼容协议版本：{peer_ver}"
                                )));
                            }
                        }
                    }
                }
                Err(e) => {
                    sup.shutdown().await;
                    return Err(e);
                }
            }
        }

        Ok(sup)
    }

    pub async fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, SupervisorError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let _cleanup = PendingCleanup {
            pending: self.pending.clone(),
            id,
        };

        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        self.write_line(&frame).await?;

        let timeout_ms = timeout.as_millis().max(1) as u64;
        match tokio::time::timeout(timeout, rx).await {
            Err(_) => Err(SupervisorError::Timeout {
                method: method.to_string(),
                timeout_ms,
            }),
            Ok(Err(_)) => Err(SupervisorError::Closed(self.stderr_tail())),
            Ok(Ok(Err((code, message)))) => Err(SupervisorError::Remote {
                method: method.to_string(),
                code,
                message,
            }),
            Ok(Ok(Ok(val))) => Ok(val),
        }
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), SupervisorError> {
        let frame = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.write_line(&frame).await
    }

    pub async fn respond(&self, id: Value, result: Value) -> Result<(), SupervisorError> {
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        });
        self.write_line(&frame).await
    }

    pub async fn respond_error(
        &self,
        id: Value,
        code: i64,
        message: &str,
    ) -> Result<(), SupervisorError> {
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": scan_and_redact_text(message).redacted,
            },
        });
        self.write_line(&frame).await
    }

    async fn write_line(&self, value: &Value) -> Result<(), SupervisorError> {
        let mut line = serde_json::to_vec(value)
            .map_err(|e| SupervisorError::Closed(format!("序列化失败：{e}")))?;
        line.push(b'\n');
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(&line)
            .await
            .map_err(|_| SupervisorError::Closed(self.stderr_tail()))?;
        stdin
            .flush()
            .await
            .map_err(|_| SupervisorError::Closed(self.stderr_tail()))?;
        Ok(())
    }

    pub fn stderr_tail(&self) -> String {
        self.stderr_ring
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot()
    }

    pub async fn is_alive(&self) -> bool {
        let mut child = self.child.lock().await;
        matches!(child.try_wait(), Ok(None))
    }

    pub async fn shutdown(&self) {
        let mut child = self.child.lock().await;
        kill_process_tree(&mut child).await;
        self.process_guard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .disarm();
    }
}
