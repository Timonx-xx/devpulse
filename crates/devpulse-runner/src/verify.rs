//! 验证命令由 Runner 直接执行，结果绑定当时的工作区树哈希。
//!
//! 不采信 Agent 会话里的测试结果：`cargo test | tail` 会返回 `tail` 的退出码，有的驱动根本拿不到退出码，
//! 测试通过后又改了代码时旧结果也会被当真。

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use devpulse_core::ids::now_ms;
use devpulse_core::store::relay::{VerifyResult, VerifyRun};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::watch;

use crate::env::{ProcessTreeGuard, isolate_process_group, quiet_tokio, tool_path};
use crate::{git, snapshot};

const MAX_COMMANDS: usize = 8;
/// 单条命令的最长时间。
const TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// 只保留输出末尾这么多字节，错误通常在最后。
pub const TAIL_BYTES: usize = 16 * 1024;
/// 核验一次只跑一组，且不与接力的验证同时跑：核验取写锁，接力取读锁。
pub static GATE: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

/// 去空行、去重并限制条数。
pub fn clean_commands(raw: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for c in raw.iter().map(|c| c.trim()).filter(|c| !c.is_empty()) {
        if !out.iter().any(|o| o == c) {
            out.push(c.to_string());
        }
    }
    if out.len() > MAX_COMMANDS {
        return Err(format!("验证命令最多 {MAX_COMMANDS} 条"));
    }
    Ok(out)
}

fn shell(command: &str) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let mut c = tokio::process::Command::new("cmd");
        c.args(["/D", "/S", "/C"]).raw_arg(format!("\"{command}\""));
        c
    }
    #[cfg(not(windows))]
    {
        // 管道里任何一段失败都算失败
        let mut c = if Path::new("/bin/bash").exists() {
            let mut c = tokio::process::Command::new("/bin/bash");
            c.args(["-o", "pipefail"]);
            c
        } else {
            tokio::process::Command::new("/bin/sh")
        };
        c.args(["-c", command]);
        c
    }
}

/// 读到结束，只留末尾。
async fn tail(mut r: impl AsyncRead + Unpin, keep: std::sync::Arc<std::sync::Mutex<Vec<u8>>>, max: usize) {
    let mut buf = [0u8; 8192];
    while let Ok(n) = r.read(&mut buf).await {
        if n == 0 {
            break;
        }
        let mut k = keep.lock().unwrap_or_else(|e| e.into_inner());
        k.extend_from_slice(&buf[..n]);
        if k.len() > max * 2 {
            let cut = k.len() - max;
            k.drain(..cut);
        }
    }
}

async fn run_one(cwd: &Path, command: &str, limit: Duration, cancel: &mut watch::Receiver<bool>, max: usize) -> VerifyResult {
    let started = Instant::now();
    let mut res = VerifyResult { command: command.to_string(), ..Default::default() };
    let mut cmd = shell(command);
    cmd.current_dir(cwd).env("PATH", tool_path()).env("CI", "1").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match isolate_process_group(quiet_tokio(&mut cmd)).spawn() {
        Ok(c) => c,
        Err(e) => {
            res.note = Some(format!("无法启动：{e}"));
            return res;
        }
    };
    let mut guard = ProcessTreeGuard::new(child.id());
    let kept = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let readers = [
        child.stdout.take().map(|s| tokio::spawn(tail(s, kept.clone(), max))),
        child.stderr.take().map(|s| tokio::spawn(tail(s, kept.clone(), max))),
    ];
    let status = tokio::select! {
        s = child.wait() => Some(s),
        _ = tokio::time::sleep(limit) => {
            res.note = Some(format!("超过 {} 分钟，已停止", limit.as_secs().div_ceil(60)));
            None
        }
        _ = async { while !*cancel.borrow() { if cancel.changed().await.is_err() { std::future::pending::<()>().await; } } } => {
            res.note = Some("已手动停止".into());
            None
        }
    };
    match status {
        Some(Ok(s)) => {
            res.exit_code = s.code().map(i64::from);
            if res.exit_code.is_none() {
                res.note = Some("进程被信号终止".into());
            }
            guard.disarm();
        }
        Some(Err(e)) => res.note = Some(format!("等待进程失败：{e}")),
        // 守卫析构时回收整棵进程树
        None => drop(guard),
    }
    // 命令留下的后台进程可能一直占着管道，不无限等
    for r in readers.into_iter().flatten() {
        let abort = r.abort_handle();
        if tokio::time::timeout(Duration::from_secs(2), r).await.is_err() {
            abort.abort();
        }
    }
    let bytes = std::mem::take(&mut *kept.lock().unwrap_or_else(|e| e.into_inner()));
    let from = bytes.len().saturating_sub(max);
    res.output = String::from_utf8_lossy(&bytes[from..]).into_owned();
    res.duration_ms = started.elapsed().as_millis() as i64;
    res
}

/// 依次运行全部命令，前一条失败也继续，让用户一次看全。
pub async fn run(cwd: &Path, commands: &[String], mut cancel: watch::Receiver<bool>, max: usize) -> Result<VerifyRun, String> {
    let tree_of = |cwd: &Path| {
        let cwd = cwd.to_path_buf();
        async move { tokio::task::spawn_blocking(move || snapshot::worktree_tree(&cwd)).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string()) }
    };
    let tree = tree_of(cwd).await?;
    let mut results = Vec::new();
    for c in commands {
        if *cancel.borrow() {
            break;
        }
        results.push(run_one(cwd, c, TIMEOUT, &mut cancel, max).await);
    }
    let after = tree_of(cwd).await?;
    let mutated = if after == tree {
        vec![]
    } else {
        git::run(cwd, &["diff", "--name-only", "--no-renames", &tree, &after]).unwrap_or_default().lines().map(str::to_string).collect()
    };
    Ok(VerifyRun { tree, results, mutated, at: now_ms() })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn repo() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        git::run(d.path(), &["init", "-q"]).unwrap();
        std::fs::write(d.path().join("a"), "1").unwrap();
        d
    }

    #[tokio::test]
    async fn real_exit_codes_bind_to_tree_and_report_mutation() {
        let d = repo();
        let (_tx, rx) = watch::channel(false);
        let cmds = ["false | tail -1".to_string(), "echo out; echo err >&2".into(), "exit 7".into()];
        let r = run(d.path(), &cmds, rx.clone(), TAIL_BYTES).await.unwrap();
        assert_eq!(r.results.iter().map(|r| r.exit_code).collect::<Vec<_>>(), [Some(1), Some(0), Some(7)], "管道不得掩盖失败");
        assert!(r.results[1].output.contains("out") && r.results[1].output.contains("err"));
        assert!(r.mutated.is_empty());
        assert_eq!(r.tree, snapshot::worktree_tree(d.path()).unwrap());
        std::fs::write(d.path().join("a"), "2").unwrap();
        assert_ne!(r.tree, snapshot::worktree_tree(d.path()).unwrap(), "改了代码，旧结果就不再对应");

        let r = run(d.path(), &["echo x > made".into()], rx, TAIL_BYTES).await.unwrap();
        assert_eq!(r.mutated, ["made"]);
    }

    #[tokio::test]
    async fn timeout_and_cancel_leave_no_exit_code() {
        let d = repo();
        let (tx, mut rx) = watch::channel(false);
        let r = run_one(d.path(), "sleep 30", Duration::from_millis(200), &mut rx, TAIL_BYTES).await;
        assert!(r.exit_code.is_none() && r.note.unwrap().contains("超过"));
        let t0 = Instant::now();
        let (r, _) = tokio::join!(run_one(d.path(), "sleep 30 & wait", TIMEOUT, &mut rx, TAIL_BYTES), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            tx.send(true).unwrap();
        });
        assert!(r.exit_code.is_none() && r.note.unwrap().contains("手动停止"));
        assert!(t0.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn commands_are_trimmed_deduped_and_capped() {
        let v = clean_commands(&[" a ".into(), "".into(), "a".into(), "b".into()]).unwrap();
        assert_eq!(v, ["a", "b"]);
        assert!(clean_commands(&(0..9).map(|i| i.to_string()).collect::<Vec<_>>()).is_err());
    }
}

/// Windows 走 `cmd`，退出码、超时回收与路径都要单独验证；由 CI 的 Windows 任务运行。
#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[tokio::test]
    async fn cmd_exit_codes_quotes_and_mutation() {
        let d = tempfile::tempdir().unwrap();
        git::run(d.path(), &["init", "-q"]).unwrap();
        std::fs::create_dir(d.path().join("sub dir")).unwrap();
        std::fs::write(d.path().join("a"), "1").unwrap();
        let (_tx, rx) = watch::channel(false);
        let cmds = ["exit 7".to_string(), "cd \"sub dir\" && exit 3".into(), "echo out && echo err 1>&2".into(), "no-such-command-xyz".into()];
        let r = run(d.path(), &cmds, rx.clone(), TAIL_BYTES).await.unwrap();
        assert_eq!(r.results[..3].iter().map(|r| r.exit_code).collect::<Vec<_>>(), [Some(7), Some(3), Some(0)]);
        assert!(r.results[2].output.contains("out") && r.results[2].output.contains("err"));
        assert!(!r.results[3].passed());
        assert!(r.mutated.is_empty());
        assert_eq!(run(d.path(), &["echo x>made".into()], rx, TAIL_BYTES).await.unwrap().mutated, ["made"]);
    }

    #[tokio::test]
    async fn timeout_kills_the_whole_tree() {
        let d = tempfile::tempdir().unwrap();
        let (_tx, mut rx) = watch::channel(false);
        let t0 = Instant::now();
        let r = run_one(d.path(), "ping -n 30 127.0.0.1 >nul", Duration::from_millis(500), &mut rx, TAIL_BYTES).await;
        assert!(r.exit_code.is_none() && r.note.unwrap().contains("超过"));
        assert!(t0.elapsed() < Duration::from_secs(15));
    }
}
