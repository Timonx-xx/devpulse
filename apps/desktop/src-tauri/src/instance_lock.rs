//! 桌面端单实例与数据目录独占锁保护：
//!
//! 1. 进程级：`tauri-plugin-single-instance`（在 `lib.rs` 中作为首个插件注册），双击或重复启动时
//!    自动唤醒已有主窗口并立即退出新进程，避免双开。
//! 2. 数据目录级：`DataDirLock` 通过操作系统原生独占文件锁（Unix `flock` / Windows `LockFileEx`）
//!    守卫 `<data_dir>/.devpulse.instance.lock`，即使不同安装包/开发版指向同一数据目录，也能在
//!    `Store::open(devpulse.db)` 之前拦截并发访问，防止 `converge_after_restart` 误杀在途任务或
//!    并发写库冲突；进程异常崩溃时由操作系统内核自动回收锁，绝不遗留死锁。

use std::fmt;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;

pub const INSTANCE_LOCK_FILENAME: &str = ".miaomo.instance.lock";
pub const LEGACY_INSTANCE_LOCK_FILENAME: &str = ".devpulse.instance.lock";

/// 启动时遇到已有锁时的短暂等待窗口（兼容应用内静默更新重启的交接间隙）。
pub const STARTUP_LOCK_RETRY_TIMEOUT: Duration = Duration::from_secs(8);
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, Serialize)]
struct LockMetadata {
    pid: u32,
    version: &'static str,
    started_at_ms: i64,
}

#[derive(Debug)]
pub enum InstanceLockError {
    AlreadyRunning {
        data_dir: PathBuf,
        holder_pid: Option<u32>,
    },
    Io {
        lock_path: PathBuf,
        source: std::io::Error,
    },
}

impl InstanceLockError {
    pub fn user_message(&self) -> String {
        match self {
            Self::AlreadyRunning { holder_pid, data_dir, .. } => match holder_pid {
                Some(pid) => format!(
                    "检测到另一个 Miaomo / DevPulse 实例正在使用当前数据目录（PID {pid}），已阻止双开以保护本地数据库。\n\n请切换到已打开的 Miaomo 窗口（如已最小化，请在系统托盘或程序坞中唤醒）。\n数据目录：{}",
                    data_dir.display()
                ),
                None => format!(
                    "检测到另一个 Miaomo / DevPulse 实例正在使用当前数据目录，已阻止双开以保护本地数据库。\n\n请切换到已打开的 Miaomo 窗口（如已最小化，请在系统托盘或程序坞中唤醒）。\n数据目录：{}",
                    data_dir.display()
                ),
            },
            Self::Io { lock_path, source } => format!(
                "数据目录无法写入（{}）：{source}\n\n请检查所在磁盘是否已连接、是否有写入权限，然后重新打开 Miaomo。",
                lock_path.display()
            ),
        }
    }
}

impl fmt::Display for InstanceLockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.user_message())
    }
}

impl std::error::Error for InstanceLockError {}

/// 持有数据目录级操作系统独占文件锁；Drop 时自动释放锁。
/// 若目录内存在旧版 `devpulse.db` 或 `.devpulse.instance.lock`，同步加锁旧锁文件防止新旧版本双开并发访问同一库。
pub struct DataDirLock {
    file: File,
    legacy_file: Option<File>,
    #[cfg(test)]
    path: PathBuf,
}

fn lock_one_file(data_dir: &Path, filename: &str) -> Result<File, InstanceLockError> {
    let lock_path = data_dir.join(filename);
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|source| InstanceLockError::Io {
            lock_path: lock_path.clone(),
            source,
        })?;
    match file.try_lock() {
        Ok(()) => {
            let meta = LockMetadata {
                pid: std::process::id(),
                version: env!("DEVPULSE_VERSION"),
                started_at_ms: devpulse_core::ids::now_ms(),
            };
            if let Ok(payload) = serde_json::to_vec(&meta) {
                let _ = file.set_len(0);
                let _ = file.seek(SeekFrom::Start(0));
                let _ = file.write_all(&payload);
                let _ = file.flush();
            }
            Ok(file)
        }
        Err(TryLockError::WouldBlock) => {
            let holder_pid = read_holder_pid(&lock_path);
            Err(InstanceLockError::AlreadyRunning {
                data_dir: data_dir.to_path_buf(),
                holder_pid,
            })
        }
        Err(TryLockError::Error(source)) => {
            eprintln!("[instance-lock] 数据目录不支持文件锁，已跳过占用检查：{source}");
            Ok(file)
        }
    }
}

impl DataDirLock {
    /// 非阻塞尝试获取 `<data_dir>/.miaomo.instance.lock`（以及旧版 `.devpulse.instance.lock`）独占锁。
    pub fn try_acquire(data_dir: &Path) -> Result<Self, InstanceLockError> {
        std::fs::create_dir_all(data_dir).map_err(|source| InstanceLockError::Io {
            lock_path: data_dir.join(INSTANCE_LOCK_FILENAME),
            source,
        })?;
        let file = lock_one_file(data_dir, INSTANCE_LOCK_FILENAME)?;
        let need_legacy = data_dir.join(LEGACY_INSTANCE_LOCK_FILENAME).exists()
            || data_dir.join(devpulse_runner::storage::LEGACY_DB_FILE).exists();
        let legacy_file = if need_legacy {
            match lock_one_file(data_dir, LEGACY_INSTANCE_LOCK_FILENAME) {
                Ok(f) => Some(f),
                Err(e) => {
                    let _ = file.unlock();
                    return Err(e);
                }
            }
        } else {
            None
        };
        Ok(Self {
            file,
            legacy_file,
            #[cfg(test)]
            path: data_dir.join(INSTANCE_LOCK_FILENAME),
        })
    }

    /// 在指定等待窗口内重试获取独占锁，避免静默更新重启交接瞬间误判双开。
    pub fn acquire_with_retry(data_dir: &Path, timeout: Duration) -> Result<Self, InstanceLockError> {
        let deadline = Instant::now() + timeout;
        loop {
            match Self::try_acquire(data_dir) {
                Ok(lock) => return Ok(lock),
                Err(err @ InstanceLockError::AlreadyRunning { .. }) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(err);
                    }
                    let sleep_for = (deadline - now).min(LOCK_RETRY_INTERVAL);
                    std::thread::sleep(sleep_for);
                }
                Err(err) => return Err(err),
            }
        }
    }

    #[cfg(test)]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DataDirLock {
    fn drop(&mut self) {
        if let Some(ref f) = self.legacy_file {
            let _ = f.unlock();
        }
        let _ = self.file.unlock();
    }
}

fn read_holder_pid(lock_path: &Path) -> Option<u32> {
    // Windows 强制字节范围锁场景下读取被锁文件会返回共享/锁定冲突，此处降级返回 None 即可。
    let raw = std::fs::read_to_string(lock_path).ok()?;
    let val: serde_json::Value = serde_json::from_str(raw.trim()).ok()?;
    val.get("pid").and_then(|v| v.as_u64()).and_then(|p| u32::try_from(p).ok())
}

/// 当未显式通过 `DEVPULSE_DATA_DIR` 指定独立隔离目录时，启用进程级单实例插件（双开自动唤醒主窗口）。
/// 若指定了独立 `DEVPULSE_DATA_DIR`（如自动化演练/隔离沙箱），允许与日常实例并行，同时仍由
/// `DataDirLock` 严格保障同一数据目录绝不双开并发访问 `devpulse.db`。
pub fn should_enable_process_single_instance(data_dir_env: Option<&str>) -> bool {
    data_dir_env.map(str::trim).is_none_or(str::is_empty)
}

/// 收到第二个实例转发的启动参数时，仅在非 `--minimized` 静默自启场景下将主窗口置顶唤醒。
pub fn should_focus_on_second_instance(args: &[String]) -> bool {
    !crate::autostart::has_minimized_arg(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            let p = std::env::temp_dir().join(format!("{prefix}-{}", devpulse_core::ids::new_id()));
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn exclusive_lock_blocks_concurrent_open_and_releases_on_drop() {
        let dir = TempDir::new("dp-inst-lock");
        let first = DataDirLock::try_acquire(&dir.0).expect("first lock should succeed");
        assert!(first.path().exists());

        // 同目录第二次获取必须被拦截，阻止并发打开 devpulse.db
        let err = match DataDirLock::try_acquire(&dir.0) {
            Ok(_) => panic!("second lock on same data dir must fail"),
            Err(e) => e,
        };
        match &err {
            InstanceLockError::AlreadyRunning { data_dir, holder_pid, .. } => {
                assert_eq!(data_dir, &dir.0);
                #[cfg(unix)]
                assert_eq!(*holder_pid, Some(std::process::id()));
                let _ = holder_pid;
            }
            other => panic!("unexpected error variant: {other:?}"),
        }
        assert!(err.user_message().contains("阻止双开以保护本地数据库"));

        // 释放后可立即重新获取
        drop(first);
        let reacquired = DataDirLock::try_acquire(&dir.0).expect("reacquire after drop should succeed");
        drop(reacquired);
    }

    #[test]
    fn acquire_with_retry_succeeds_across_restart_handoff() {
        let dir = TempDir::new("dp-inst-handoff");
        let first = DataDirLock::try_acquire(&dir.0).expect("first lock");
        let released = Arc::new(AtomicBool::new(false));
        let released_bg = released.clone();

        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(180));
            drop(first);
            released_bg.store(true, Ordering::SeqCst);
        });

        let second = DataDirLock::acquire_with_retry(&dir.0, Duration::from_secs(2))
            .expect("retry acquire should succeed after primary releases");
        assert!(released.load(Ordering::SeqCst));
        handle.join().unwrap();
        drop(second);
    }

    #[test]
    fn distinct_data_dirs_can_lock_independently() {
        let dir_a = TempDir::new("dp-inst-a");
        let dir_b = TempDir::new("dp-inst-b");
        let lock_a = DataDirLock::try_acquire(&dir_a.0).expect("lock dir a");
        let lock_b = DataDirLock::try_acquire(&dir_b.0).expect("lock dir b");
        assert_ne!(lock_a.path(), lock_b.path());
    }

    #[test]
    fn policy_helpers_handle_env_and_minimized_args() {
        assert!(should_enable_process_single_instance(None));
        assert!(should_enable_process_single_instance(Some("")));
        assert!(should_enable_process_single_instance(Some("   ")));
        assert!(!should_enable_process_single_instance(Some("/tmp/devpulse-sandbox")));

        assert!(should_focus_on_second_instance(&["DevPulse".into()]));
        assert!(!should_focus_on_second_instance(&["DevPulse".into(), "--minimized".into()]));
    }
}
