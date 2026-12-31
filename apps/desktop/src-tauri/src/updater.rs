//! App 内更新：基于 `tauri-plugin-updater` 检查 GitHub Release `latest.json`，
//! 校验自生成 Ed25519（minisign）更新签名，一键下载、静默安装并自动重启（数据目录不动）。
//! 检查或安装失败时提供可读中文报错，并保留 GitHub Release 手动下载回退链接。

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use devpulse_core::Store;
use devpulse_core::ids::now_ms;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{Emitter, State};
use tauri_plugin_updater::{Error as UpdaterError, RemoteRelease, Update, UpdaterExt};
use tokio::sync::{Mutex, watch};
use url::Url;

use crate::AppState;

pub const DEFAULT_UPDATE_REPO: &str = "Timonx-xx/miaomo";
/// 兼容旧版仓库名重定向的备用端点，确保仓库更名前后旧版与新版均可平滑更新。
pub const LEGACY_UPDATE_REPO: &str = "Timonx-xx/devpulse";
pub const DEFAULT_AUTO_CHECK_INTERVAL_HOURS: u32 = 6;
const META_REPO_LEGACY: &str = "update_repo";
const META_PRERELEASE_LEGACY: &str = "update_include_prerelease";
const META_PRERELEASE: &str = "update_include_prerelease_v2";
const META_AUTO_CHECK: &str = "update_auto_check";
const META_DISMISSED_TAG: &str = "update_dismissed_tag";
const UPDATE_TX_FILE: &str = "update-transaction.json";
const UPDATE_BACKUP_DIR: &str = "update-backups";
const UPDATE_PREV_SUBDIR: &str = "previous";
const DEFAULT_MAX_BOOT_ATTEMPTS: u32 = 2;
const API_BASE: &str = "https://api.github.com";
const GITHUB_BASE: &str = "https://github.com";

type CmdResult<T> = Result<T, String>;

struct PendingUpdate {
    repo: String,
    include_prerelease: bool,
    tag_name: String,
    release_name: String,
    html_url: String,
    prerelease: bool,
    update: Update,
}

/// 更新器运行时状态（防止并发重复下载安装，并缓存最近一次检查命中的签名更新包）。
pub struct UpdaterState {
    http: reqwest::Client,
    install_lock: Arc<Mutex<()>>,
    pending: Arc<Mutex<Option<PendingUpdate>>>,
    /// 有任务运行时用户的决定
    busy: watch::Sender<BusyChoice>,
}

/// 安装前仍有任务在运行时怎么办。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BusyChoice {
    Wait,
    Force,
    Cancel,
}

pub const UPDATE_CANCELLED: &str = "已取消更新";

/// 等到没有任务运行、用户选择立即更新或取消。返回是否继续安装。
async fn wait_until_idle(
    mut choice: watch::Receiver<BusyChoice>,
    running: impl Fn() -> usize,
    waiting: impl Fn(usize),
    poll: Duration,
) -> bool {
    let mut shown = 0;
    loop {
        match *choice.borrow_and_update() {
            BusyChoice::Cancel => return false,
            BusyChoice::Force => return true,
            BusyChoice::Wait => {}
        }
        let n = running();
        if n == 0 {
            return true;
        }
        if n != shown {
            shown = n;
            waiting(n);
        }
        tokio::select! {
            _ = choice.changed() => {}
            _ = tokio::time::sleep(poll) => {}
        }
    }
}

impl UpdaterState {
    pub fn new() -> Self {
        let http = build_http_client(false, None).expect("updater http client");
        Self {
            http,
            install_lock: Arc::new(Mutex::new(())),
            pending: Arc::new(Mutex::new(None)),
            busy: watch::Sender::new(BusyChoice::Wait),
        }
    }
}

fn select_proxy_url_from_overrides(overrides: &[(String, String)]) -> Option<Url> {
    for key in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        if let Some((_, raw)) = overrides.iter().find(|(k, _)| k == key) {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(parsed) = Url::parse(trimmed)
                && matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h" | "socks4")
                && parsed.host_str().is_some()
            {
                return Some(parsed);
            }
        }
    }
    None
}

fn resolve_updater_proxy_url() -> Option<Url> {
    let (overrides, _) = devpulse_runner::env::resolve_proxy_env_overrides();
    select_proxy_url_from_overrides(&overrides)
}

fn build_http_client(allow_loopback: bool, proxy: Option<&Url>) -> Result<reqwest::Client, reqwest::Error> {
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("重定向次数过多");
        }
        if !is_allowed_url(attempt.url(), allow_loopback) {
            return attempt.error("拒绝跳转到非受信下载域名");
        }
        attempt.follow()
    });
    let mut builder = reqwest::Client::builder()
        .user_agent(format!("Miaomo/{}", env!("DEVPULSE_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .redirect(policy);
    if let Some(proxy_url) = proxy
        && let Ok(p) = reqwest::Proxy::all(proxy_url.as_str())
    {
        builder = builder.proxy(p);
    }
    builder.build()
}

pub fn build_commit() -> Option<&'static str> {
    option_env!("DEVPULSE_BUILD_SHA").filter(|s| !s.is_empty())
}

pub fn build_tag() -> Option<&'static str> {
    option_env!("DEVPULSE_BUILD_TAG").filter(|s| !s.is_empty())
}

fn default_auto_check_enabled() -> bool {
    true
}

fn default_auto_check_interval_hours() -> u32 {
    DEFAULT_AUTO_CHECK_INTERVAL_HOURS
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateConfig {
    pub repo: String,
    pub default_repo: String,
    pub include_prerelease: bool,
    #[serde(default = "default_auto_check_enabled")]
    pub auto_check: bool,
    #[serde(default = "default_auto_check_interval_hours")]
    pub check_interval_hours: u32,
    pub dismissed_tag: Option<String>,
    pub manual_download_url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveUpdateConfig {
    #[serde(default)]
    pub include_prerelease: Option<bool>,
    #[serde(default)]
    pub auto_check: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateAsset {
    pub name: String,
    pub size: Option<u64>,
    pub download_url: String,
    pub target: String,
    pub signed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub version: String,
    pub name: String,
    pub body: String,
    pub html_url: String,
    pub published_at: Option<String>,
    pub prerelease: bool,
    pub asset: Option<UpdateAsset>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub current_tag: Option<String>,
    pub current_commit: Option<String>,
    pub repo: String,
    pub include_prerelease: bool,
    pub has_update: bool,
    pub dismissed: bool,
    pub checked_at: i64,
    pub manual_download_url: String,
    pub latest: Option<ReleaseInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateProgress {
    pub stage: String,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub percent: Option<f64>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallUpdateResult {
    pub tag_name: String,
    pub version: String,
    pub verified: bool,
    pub action: String,
    pub message: String,
    pub should_exit: bool,
    pub manual_download_url: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UpdateTxStatus {
    Installing,
    PendingVerify,
    Verified,
    RolledBack,
    RollbackFailed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateTransaction {
    pub status: UpdateTxStatus,
    pub from_version: String,
    pub from_tag: Option<String>,
    pub target_version: String,
    pub target_tag: String,
    pub app_path: String,
    pub backup_path: Option<String>,
    pub backup_is_dir: bool,
    /// 更新前程序的内容摘要，恢复前据此校验备份。
    #[serde(default)]
    pub backup_sha256: Option<String>,
    pub manual_download_url: String,
    /// 已不使用，仅为旧版程序仍能读取该文件而保留。
    pub boot_attempts: u32,
    pub max_boot_attempts: u32,
    pub started_at: i64,
    pub updated_at: i64,
    pub rolled_back_at: Option<i64>,
    pub reason: Option<String>,
    pub acknowledged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RollbackNotice {
    pub from_version: String,
    pub from_tag: Option<String>,
    pub target_version: String,
    pub target_tag: String,
    pub restored: bool,
    pub reason: String,
    pub rolled_back_at: i64,
    pub manual_download_url: String,
}

fn tx_path(config_dir: &Path) -> PathBuf {
    config_dir.join(UPDATE_TX_FILE)
}

fn load_transaction(config_dir: &Path) -> Option<UpdateTransaction> {
    let raw = std::fs::read_to_string(tx_path(config_dir)).ok()?;
    serde_json::from_str::<UpdateTransaction>(&raw).ok()
}

fn save_transaction(config_dir: &Path, tx: &UpdateTransaction) -> Result<(), String> {
    std::fs::create_dir_all(config_dir).map_err(|e| format!("创建更新事务目录失败：{e}"))?;
    let p = tx_path(config_dir);
    let tmp = config_dir.join(format!("{UPDATE_TX_FILE}.tmp.{}", devpulse_core::ids::new_id()));
    let body = serde_json::to_string_pretty(tx).map_err(|e| format!("序列化更新事务失败：{e}"))?;
    std::fs::write(&tmp, body).map_err(|e| format!("写入更新事务失败：{e}"))?;
    if p.exists() {
        let _ = std::fs::remove_file(&p);
    }
    std::fs::rename(&tmp, &p).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("保存更新事务失败：{e}")
    })
}

fn cleanup_backup_dir(config_dir: &Path) {
    let prev = config_dir.join(UPDATE_BACKUP_DIR).join(UPDATE_PREV_SUBDIR);
    if prev.exists() {
        let _ = std::fs::remove_dir_all(&prev);
    }
}

/// 识别当前运行应用需要备份/回滚的目标路径：
/// - macOS `.app` 包：定位到 `<Name>.app` 目录；
/// - Windows / Linux 或裸二进制：定位到当前可执行文件。
pub fn resolve_app_target(exe_path: &Path) -> (PathBuf, bool) {
    #[cfg(target_os = "macos")]
    {
        for anc in exe_path.ancestors() {
            if anc
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("app"))
                && anc.is_dir()
            {
                return (anc.to_path_buf(), true);
            }
        }
    }
    (exe_path.to_path_buf(), exe_path.is_dir())
}

/// macOS：应用不在可写的固定位置时无法原地替换，返回给用户的处理办法。
/// - 直接在 DMG 里运行：所在卷只读；
/// - 从「下载」等目录直接打开带隔离标记的应用：系统会在随机只读路径运行它（App Translocation）。
fn blocked_install_location(exe_path: &Path) -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let translocated = exe_path.components().any(|c| c.as_os_str() == "AppTranslocation");
    let (target, _) = resolve_app_target(exe_path);
    let on_readonly_volume = exe_path.starts_with("/Volumes")
        && target.parent().is_some_and(|dir| {
            let probe = dir.join(format!(".devpulse-write-{}", devpulse_core::ids::new_id()));
            match std::fs::File::create(&probe) {
                Ok(_) => {
                    let _ = std::fs::remove_file(&probe);
                    false
                }
                Err(e) => e.kind() == std::io::ErrorKind::ReadOnlyFilesystem,
            }
        });
    (translocated || on_readonly_volume).then(|| {
        "Miaomo 还没有安装到「应用程序」文件夹，无法自动更新。请退出后把 Miaomo 拖入「应用程序」，再从那里打开并重试；也可点击「手动下载」。".to_string()
    })
}

fn copy_entry_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(src)
        .map_err(|e| format!("读取路径元信息失败 {}：{e}", src.display()))?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        let target = std::fs::read_link(src)
            .map_err(|e| format!("读取符号链接失败 {}：{e}", src.display()))?;
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建目录失败 {}：{e}", parent.display()))?;
        }
        if dst.symlink_metadata().is_ok() {
            let _ = std::fs::remove_file(dst);
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, dst)
                .map_err(|e| format!("复制符号链接失败 {}：{e}", dst.display()))?;
        }
        #[cfg(windows)]
        {
            let res = if std::fs::metadata(src).map(|m| m.is_dir()).unwrap_or(false) {
                std::os::windows::fs::symlink_dir(&target, dst)
            } else {
                std::os::windows::fs::symlink_file(&target, dst)
            };
            res.map_err(|e| format!("复制符号链接失败 {}：{e}", dst.display()))?;
        }
        return Ok(());
    }
    if ft.is_dir() {
        std::fs::create_dir_all(dst)
            .map_err(|e| format!("创建备份目录失败 {}：{e}", dst.display()))?;
        let rd = std::fs::read_dir(src)
            .map_err(|e| format!("遍历目录失败 {}：{e}", src.display()))?;
        for entry in rd {
            let entry = entry.map_err(|e| format!("读取目录项失败 {}：{e}", src.display()))?;
            copy_entry_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录失败 {}：{e}", parent.display()))?;
    }
    std::fs::copy(src, dst)
        .map_err(|e| format!("复制文件失败 {} -> {}：{e}", src.display(), dst.display()))?;
    #[cfg(unix)]
    {
        let _ = std::fs::set_permissions(dst, meta.permissions());
    }
    Ok(())
}

/// 在更新安装前为当前运行版本创建备份快照（仅备份程序本体，绝不触碰本地数据目录）。
pub fn create_pre_update_backup(
    config_dir: &Path,
    app_path: &Path,
    is_dir: bool,
) -> Result<PathBuf, String> {
    if !app_path.exists() {
        return Err(format!("待备份的当前版本路径不存在：{}", app_path.display()));
    }
    let backup_root = config_dir.join(UPDATE_BACKUP_DIR);
    let staging = backup_root.join(format!("staging-{}", devpulse_core::ids::new_id()));
    let prev_dir = backup_root.join(UPDATE_PREV_SUBDIR);
    let name = app_path
        .file_name()
        .ok_or_else(|| "无法解析当前程序文件名".to_string())?;
    let staged_target = staging.join(name);

    let copy_res = if is_dir {
        copy_entry_recursive(app_path, &staged_target)
    } else {
        copy_entry_recursive(app_path, &staged_target)
    };
    if let Err(e) = copy_res {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }

    if prev_dir.exists() {
        let _ = std::fs::remove_dir_all(&prev_dir);
    }
    std::fs::rename(&staging, &prev_dir).map_err(|e| {
        let _ = std::fs::remove_dir_all(&staging);
        format!("提交上一版本备份失败：{e}")
    })?;
    Ok(prev_dir.join(name))
}

/// 从备份路径原子恢复上一版本应用本体（保留故障备份并在恢复成功后清理临时残片）。
pub fn restore_from_backup(backup_path: &Path, app_path: &Path, is_dir: bool) -> Result<(), String> {
    if !backup_path.exists() {
        return Err(format!("未找到上一版本备份：{}", backup_path.display()));
    }
    let parent = app_path
        .parent()
        .ok_or_else(|| format!("无效的应用目标路径：{}", app_path.display()))?;
    std::fs::create_dir_all(parent).map_err(|e| format!("创建目标目录失败：{e}"))?;

    let broken_path = parent.join(format!(
        "{}.broken.{}",
        app_path.file_name().and_then(|n| n.to_str()).unwrap_or("devpulse"),
        devpulse_core::ids::new_id()
    ));
    let moved_broken = if app_path.exists() {
        match std::fs::rename(app_path, &broken_path) {
            Ok(()) => true,
            Err(e) => {
                // 若目标不可重命名则尝试先删除（非目录）
                if !is_dir && std::fs::remove_file(app_path).is_ok() {
                    false
                } else {
                    return Err(format!("移出损坏的新版本失败：{e}"));
                }
            }
        }
    } else {
        false
    };

    if let Err(e) = copy_entry_recursive(backup_path, app_path) {
        if moved_broken {
            let _ = std::fs::rename(&broken_path, app_path);
        }
        return Err(format!("恢复上一版本失败：{e}"));
    }

    if moved_broken {
        if broken_path.is_dir() {
            let _ = std::fs::remove_dir_all(&broken_path);
        } else {
            let _ = std::fs::remove_file(&broken_path);
        }
    }
    Ok(())
}

fn notice_from_tx(tx: &UpdateTransaction) -> RollbackNotice {
    RollbackNotice {
        from_version: tx.from_version.clone(),
        from_tag: tx.from_tag.clone(),
        target_version: tx.target_version.clone(),
        target_tag: tx.target_tag.clone(),
        restored: tx.status == UpdateTxStatus::RolledBack,
        reason: tx.reason.clone().unwrap_or_else(|| "更新失败，已自动回滚至上一版本".into()),
        rolled_back_at: tx.rolled_back_at.unwrap_or(tx.updated_at),
        manual_download_url: tx.manual_download_url.clone(),
    }
}

pub fn begin_update_transaction(
    config_dir: &Path,
    app_path: &Path,
    is_dir: bool,
    from_version: &str,
    from_tag: Option<&str>,
    target_version: &str,
    target_tag: &str,
    manual_download_url: &str,
) -> Result<UpdateTransaction, String> {
    let backup = create_pre_update_backup(config_dir, app_path, is_dir).ok();
    // 备份须与原程序一致才记录摘要，复制不完整时不会被用于恢复
    let digest = backup
        .as_deref()
        .and_then(|b| content_sha256(b).ok())
        .filter(|d| content_sha256(app_path).is_ok_and(|cur| cur == *d));
    let now = now_ms();
    let tx = UpdateTransaction {
        status: UpdateTxStatus::Installing,
        from_version: from_version.to_string(),
        from_tag: from_tag.map(str::to_string),
        target_version: target_version.to_string(),
        target_tag: target_tag.to_string(),
        app_path: devpulse_runner::storage::strip_verbatim_prefix(&app_path.to_string_lossy()),
        backup_path: backup.map(|p| devpulse_runner::storage::strip_verbatim_prefix(&p.to_string_lossy())),
        backup_is_dir: is_dir,
        backup_sha256: digest,
        manual_download_url: manual_download_url.to_string(),
        boot_attempts: 0,
        max_boot_attempts: DEFAULT_MAX_BOOT_ATTEMPTS,
        started_at: now,
        updated_at: now,
        rolled_back_at: None,
        reason: None,
        acknowledged: false,
    };
    save_transaction(config_dir, &tx)?;
    Ok(tx)
}

pub fn mark_install_pending_verify(
    config_dir: &Path,
    tx: &mut UpdateTransaction,
) -> Result<(), String> {
    tx.status = UpdateTxStatus::PendingVerify;
    tx.boot_attempts = 0;
    tx.updated_at = now_ms();
    save_transaction(config_dir, tx)
}

/// 程序文件或 `.app` 目录的内容摘要（目录按相对路径排序后逐项计入）。
fn content_sha256(path: &Path) -> Result<String, String> {
    fn feed(h: &mut Sha256, path: &Path, rel: &Path) -> std::io::Result<()> {
        let meta = std::fs::symlink_metadata(path)?;
        h.update(rel.to_string_lossy().as_bytes());
        if meta.file_type().is_symlink() {
            h.update(b"\0link\0");
            h.update(std::fs::read_link(path)?.to_string_lossy().as_bytes());
        } else if meta.is_dir() {
            h.update(b"\0dir\0");
            let mut names = std::fs::read_dir(path)?.map(|e| e.map(|e| e.file_name())).collect::<Result<Vec<_>, _>>()?;
            names.sort();
            for n in names {
                feed(h, &path.join(&n), &rel.join(&n))?;
            }
        } else {
            h.update(b"\0file\0");
            h.update(meta.len().to_le_bytes());
            std::io::copy(&mut std::fs::File::open(path)?, h)?;
        }
        Ok(())
    }
    let mut h = Sha256::new();
    feed(&mut h, path, Path::new("")).map_err(|e| format!("校验程序文件失败 {}：{e}", path.display()))?;
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// 确认待恢复的版本与更新前记录的摘要一致后才写回。
fn restore_verified(backup: &Path, app_path: &Path, is_dir: bool, digest: Option<&str>) -> Result<(), String> {
    match digest {
        Some(d) if content_sha256(backup)? == d => restore_from_backup(backup, app_path, is_dir),
        Some(_) => Err("上一版本备份已损坏，未写回".into()),
        None => Err("上一版本备份缺少校验信息，未写回".into()),
    }
}

/// 安装阶段失败时自动尝试回滚至上一版本并持久化回滚结果，返回面向用户的回滚提示。
pub fn rollback_after_install_failure(
    config_dir: &Path,
    tx: &mut UpdateTransaction,
    tauri_err_backup: Option<&Path>,
    raw_reason: &str,
) -> RollbackNotice {
    let app_path = PathBuf::from(&tx.app_path);
    let mut restored = false;
    let mut restore_err: Option<String> = None;

    let digest = tx.backup_sha256.as_deref();
    if digest.is_some_and(|d| content_sha256(&app_path).is_ok_and(|cur| cur == d)) {
        // 磁盘上仍是完好的旧版，不必改写
        restored = true;
    } else if let Some(ref bp) = tx.backup_path {
        match restore_verified(Path::new(bp), &app_path, tx.backup_is_dir, digest) {
            Ok(()) => restored = true,
            Err(e) => restore_err = Some(e),
        }
    }
    if !restored && let Some(tb) = tauri_err_backup {
        match restore_verified(tb, &app_path, tb.is_dir(), digest) {
            Ok(()) => {
                restored = true;
                restore_err = None;
            }
            Err(e) => restore_err = Some(e),
        }
    }

    let now = now_ms();
    let prev_label = tx.from_tag.as_deref().unwrap_or(&tx.from_version);
    tx.updated_at = now;
    tx.rolled_back_at = Some(now);
    tx.acknowledged = false;
    if restored {
        tx.status = UpdateTxStatus::RolledBack;
        tx.reason = Some(format!(
            "更新到 {} 失败（{}），已自动回滚到上一版本 {}（本地数据与配置完好）。",
            tx.target_tag, raw_reason, prev_label
        ));
    } else {
        tx.status = UpdateTxStatus::RollbackFailed;
        let detail = restore_err.unwrap_or_else(|| "未找到可用备份".into());
        tx.reason = Some(format!(
            "更新到 {} 失败（{}），且自动回滚受阻（{}）；请点击「手动下载安装包」覆盖安装（数据目录未受影响）。",
            tx.target_tag, raw_reason, detail
        ));
    }
    let _ = save_transaction(config_dir, tx);
    notice_from_tx(tx)
}

/// 同一版本：两边都带后缀时须完全一致（同号不同提交不算同一版），任一边没有后缀时只比 `x.y.z`。
fn version_eq(a: &str, b: &str) -> bool {
    let strip = |v: &str| v.trim().trim_start_matches(['v', 'V']).to_ascii_lowercase();
    let (na, nb) = (strip(a), strip(b));
    if na == nb {
        return true;
    }
    match (parse_semver(&na), parse_semver(&nb)) {
        (Some(x), Some(y)) if x.prerelease.is_empty() || y.prerelease.is_empty() => {
            (x.major, x.minor, x.patch) == (y.major, y.minor, y.patch)
        }
        _ => false,
    }
}

/// 当前运行的程序相对更新事务处于哪一版。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunningAt {
    Target,
    Previous,
    /// 两者都不是：用户已自行安装其他版本，旧事务作废。
    Other,
}

fn running_at(tx: &UpdateTransaction, version: &str, tag: Option<&str>) -> RunningAt {
    let is = |v: &str, t: Option<&str>| {
        version_eq(version, v) || tag.zip(t).is_some_and(|(a, b)| version_eq(a, b))
    };
    if is(&tx.target_version, Some(&tx.target_tag)) {
        RunningAt::Target
    } else if is(&tx.from_version, tx.from_tag.as_deref()) {
        RunningAt::Previous
    } else {
        RunningAt::Other
    }
}

/// 启动校验，以当前实际运行的版本为准，任何情况下都不改动磁盘上的程序：
/// - 已是目标版本：更新成功，清掉待确认标记、回滚提示与备份。Windows 安装器会直接结束旧进程，
///   事务常停在 `Installing`，不能据此认定安装中断；
/// - 仍是更新前版本：安装没有生效，返回提示；
/// - 两者都不是：用户已自行安装其他版本，旧事务作废。
fn startup_verify_single(
    config_dir: &Path,
    running_version: &str,
    running_tag: Option<&str>,
) -> Option<RollbackNotice> {
    let mut tx = load_transaction(config_dir)?;
    if tx.status == UpdateTxStatus::Verified {
        return None;
    }
    let now = now_ms();
    if running_at(&tx, running_version, running_tag) != RunningAt::Previous {
        tx.status = UpdateTxStatus::Verified;
        tx.acknowledged = true;
        tx.updated_at = now;
        if save_transaction(config_dir, &tx).is_ok() {
            cleanup_backup_dir(config_dir);
        }
        return None;
    }
    if matches!(tx.status, UpdateTxStatus::Installing | UpdateTxStatus::PendingVerify) {
        tx.reason = Some(format!(
            "更新到 {} 未能完成安装，仍在使用 {}（本地数据与配置完好）。",
            tx.target_tag,
            tx.from_tag.as_deref().unwrap_or(&tx.from_version)
        ));
        tx.status = UpdateTxStatus::RolledBack;
        tx.updated_at = now;
        tx.rolled_back_at = Some(now);
        tx.acknowledged = false;
        let _ = save_transaction(config_dir, &tx);
        cleanup_backup_dir(config_dir);
    }
    (!tx.acknowledged).then(|| notice_from_tx(&tx))
}

pub fn startup_verify(
    config_dir: &Path,
    running_version: &str,
    running_tag: Option<&str>,
) -> Option<RollbackNotice> {
    let notice = startup_verify_single(config_dir, running_version, running_tag);
    // 兼容从旧版 DevPulse（dev.devpulse.workbench）跨标识符更新到 Miaomo（dev.miaomo.workbench）：
    // 自动将旧配置目录中的更新事务标为 Verified 并清理上一版本备份目录。
    if let Some(legacy_dir) = devpulse_runner::storage::legacy_sibling_dir(config_dir)
        && legacy_dir != config_dir
        && tx_path(&legacy_dir).exists()
    {
        let legacy_notice = startup_verify_single(&legacy_dir, running_version, running_tag);
        return notice.or(legacy_notice);
    }
    notice
}

/// 未确认的回滚提示；只有当前确实运行在更新前版本时才返回。
pub fn load_pending_rollback_notice(
    config_dir: &Path,
    running_version: &str,
    running_tag: Option<&str>,
) -> Option<RollbackNotice> {
    let tx = load_transaction(config_dir)?;
    if matches!(tx.status, UpdateTxStatus::RolledBack | UpdateTxStatus::RollbackFailed)
        && !tx.acknowledged
        && running_at(&tx, running_version, running_tag) == RunningAt::Previous
    {
        Some(notice_from_tx(&tx))
    } else {
        None
    }
}

pub fn acknowledge_rollback_notice(config_dir: &Path) -> Result<(), String> {
    let Some(mut tx) = load_transaction(config_dir) else {
        return Ok(());
    };
    tx.acknowledged = true;
    tx.updated_at = now_ms();
    save_transaction(config_dir, &tx)?;
    cleanup_backup_dir(config_dir);
    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct GhAsset {
    name: String,
    #[serde(default)]
    size: u64,
    browser_download_url: String,
}

#[derive(Debug, Clone)]
struct ReleaseHint {
    tag_name: String,
    name: String,
    body: String,
    html_url: String,
    published_at: Option<String>,
    prerelease: bool,
    asset_sizes: Vec<(String, u64)>,
}

#[derive(Debug, Clone)]
struct ResolvedSources {
    endpoints: Vec<Url>,
    /// 附带 `latest.json` 的目标 Release 元信息（若通过预发布探测命中）。
    manifest_hint: Option<ReleaseHint>,
    /// 最新可见但尚未附带 `latest.json` 的 Release（用于手动下载回退提示）。
    fallback_release: Option<ReleaseHint>,
    manual_download_url: String,
}

pub fn releases_page_url(repo: &str, include_prerelease: bool, tag: Option<&str>) -> String {
    if let Some(t) = tag.map(str::trim).filter(|t| !t.is_empty()) {
        format!("{GITHUB_BASE}/{repo}/releases/tag/{t}")
    } else if include_prerelease {
        format!("{GITHUB_BASE}/{repo}/releases")
    } else {
        format!("{GITHUB_BASE}/{repo}/releases/latest")
    }
}

pub fn stable_latest_json_url(github_base: &str, repo: &str) -> Result<Url, String> {
    let raw = format!(
        "{}/{}/releases/latest/download/latest.json",
        github_base.trim_end_matches('/'),
        repo
    );
    Url::parse(&raw).map_err(|e| format!("更新清单地址无效：{e}"))
}

/// 清理旧版残留配置：
/// - 更新源固定为 `Timonx-xx/miaomo`，移除旧版自定义 `update_repo`；
/// - 旧版默认开启的 `update_include_prerelease` 不再沿用，重置为默认关闭，
///   仅在新版由用户手动开启并写入 `update_include_prerelease_v2` 后才生效。
pub fn migrate_legacy_config(store: &mut Store) {
    let had_custom_repo = store
        .meta_get(META_REPO_LEGACY)
        .ok()
        .flatten()
        .is_some_and(|v| !v.trim().is_empty() && !v.trim().eq_ignore_ascii_case(DEFAULT_UPDATE_REPO));
    if store.meta_get(META_REPO_LEGACY).ok().flatten().is_some() {
        let _ = store.meta_set(META_REPO_LEGACY, None);
    }
    if store.meta_get(META_PRERELEASE_LEGACY).ok().flatten().is_some() {
        let _ = store.meta_set(META_PRERELEASE_LEGACY, None);
    }
    if had_custom_repo {
        let _ = store.meta_set(META_DISMISSED_TAG, None);
    }
}

pub fn load_config(store: &Store) -> UpdateConfig {
    let repo = DEFAULT_UPDATE_REPO.to_string();
    let include_prerelease = store
        .meta_get(META_PRERELEASE)
        .ok()
        .flatten()
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let auto_check = store
        .meta_get(META_AUTO_CHECK)
        .ok()
        .flatten()
        .map(|v| !(v == "0" || v.eq_ignore_ascii_case("false")))
        .unwrap_or(true);
    let dismissed_tag = store
        .meta_get(META_DISMISSED_TAG)
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty());
    let manual_download_url = releases_page_url(&repo, include_prerelease, None);
    UpdateConfig {
        repo: repo.clone(),
        default_repo: repo,
        include_prerelease,
        auto_check,
        check_interval_hours: DEFAULT_AUTO_CHECK_INTERVAL_HOURS,
        dismissed_tag,
        manual_download_url,
    }
}

pub fn save_config(store: &mut Store, req: &SaveUpdateConfig) -> CmdResult<UpdateConfig> {
    migrate_legacy_config(store);
    if let Some(inc) = req.include_prerelease {
        store
            .meta_set(META_PRERELEASE, Some(if inc { "1" } else { "0" }))
            .map_err(|e| e.to_string())?;
        // 切换正式版 / 预发布通道后清掉旧的忽略标记，避免漏报目标通道的新版本
        store.meta_set(META_DISMISSED_TAG, None).map_err(|e| e.to_string())?;
    }
    if let Some(auto) = req.auto_check {
        store
            .meta_set(META_AUTO_CHECK, Some(if auto { "1" } else { "0" }))
            .map_err(|e| e.to_string())?;
    }
    Ok(load_config(store))
}

fn is_allowed_url(url: &Url, allow_loopback: bool) -> bool {
    let scheme = url.scheme();
    let Some(host) = url.host_str().map(|h| h.to_ascii_lowercase()) else {
        return false;
    };
    if allow_loopback
        && (scheme == "http" || scheme == "https")
        && (host == "127.0.0.1" || host == "localhost")
    {
        return true;
    }
    if scheme != "https" {
        return false;
    }
    host == "github.com"
        || host == "api.github.com"
        || host.ends_with(".github.com")
        || host.ends_with(".githubusercontent.com")
}

// ---------------------------------------------------------------- 版本解析与比较

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreIdent {
    Num(u64),
    Alpha(String),
}

impl Ord for PreIdent {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (PreIdent::Num(a), PreIdent::Num(b)) => a.cmp(b),
            (PreIdent::Num(_), PreIdent::Alpha(_)) => Ordering::Less,
            (PreIdent::Alpha(_), PreIdent::Num(_)) => Ordering::Greater,
            (PreIdent::Alpha(a), PreIdent::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreIdent {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    prerelease: Vec<PreIdent>,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.prerelease.is_empty(), other.prerelease.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self.prerelease.cmp(&other.prerelease),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// 解析 `v?major.minor.patch(-prerelease)?(+build)?`。忽略 `legacy-archive` 等非三段式标签。
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let s = raw
        .trim()
        .strip_prefix('v')
        .or_else(|| raw.trim().strip_prefix('V'))
        .unwrap_or(raw.trim());
    let without_build = s.split('+').next()?;
    let (core, pre_str) = match without_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (without_build, None),
    };
    let mut nums = core.split('.');
    let major = nums.next()?.parse::<u64>().ok()?;
    let minor = nums.next()?.parse::<u64>().ok()?;
    let patch = nums.next()?.parse::<u64>().ok()?;
    if nums.next().is_some() {
        return None;
    }
    let prerelease = match pre_str {
        None => Vec::new(),
        Some(p) if p.is_empty() => return None,
        Some(p) => p
            .split('.')
            .map(|seg| {
                if !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()) {
                    seg.parse::<u64>()
                        .map(PreIdent::Num)
                        .unwrap_or_else(|_| PreIdent::Alpha(seg.to_string()))
                } else {
                    PreIdent::Alpha(seg.to_ascii_lowercase())
                }
            })
            .collect(),
    };
    Some(SemVer {
        major,
        minor,
        patch,
        prerelease,
    })
}

fn tag_matches_commit(tag: &str, commit: &str) -> bool {
    let c = commit.trim().to_ascii_lowercase();
    if c.len() < 7 || !c.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    tag.to_ascii_lowercase()
        .split(['.', '-', '_', '+'])
        .any(|tok| {
            let hex = tok.strip_prefix('g').unwrap_or(tok);
            hex.len() >= 7
                && hex.bytes().all(|b| b.is_ascii_hexdigit())
                && (hex.starts_with(&c) || c.starts_with(hex))
        })
}

/// 判断远端版本/标签是否比当前运行版本更新。
pub fn is_newer_release(
    current_version: &str,
    current_tag: Option<&str>,
    current_commit: Option<&str>,
    release_tag: &str,
) -> bool {
    if let Some(ct) = current_tag
        && ct.trim().eq_ignore_ascii_case(release_tag.trim())
    {
        return false;
    }
    if let Some(commit) = current_commit
        && tag_matches_commit(release_tag, commit)
    {
        return false;
    }
    let Some(rel_ver) = parse_semver(release_tag) else {
        return false;
    };
    let cur_from_pkg = parse_semver(current_version);
    let cur_from_tag = current_tag.and_then(parse_semver);
    let current = match (cur_from_pkg, cur_from_tag) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    };
    match current {
        Some(cur) => rel_ver > cur,
        None => true,
    }
}

fn pick_latest_release<'a>(releases: &'a [GhRelease], include_prerelease: bool) -> Option<&'a GhRelease> {
    let candidates: Vec<&GhRelease> = releases
        .iter()
        .filter(|r| !r.draft && (include_prerelease || !r.prerelease))
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let mut semver_list: Vec<(SemVer, &GhRelease)> = candidates
        .iter()
        .filter_map(|r| parse_semver(&r.tag_name).map(|v| (v, *r)))
        .collect();
    if !semver_list.is_empty() {
        semver_list.sort_by(|(va, ra), (vb, rb)| {
            vb.cmp(va).then_with(|| rb.published_at.cmp(&ra.published_at))
        });
        return Some(semver_list[0].1);
    }
    Some(candidates[0])
}

fn pick_latest_manifest_release<'a>(
    releases: &'a [GhRelease],
    include_prerelease: bool,
) -> Option<(&'a GhRelease, &'a GhAsset)> {
    let mut with_manifest: Vec<(SemVer, &GhRelease, &GhAsset)> = releases
        .iter()
        .filter(|r| !r.draft && (include_prerelease || !r.prerelease))
        .filter_map(|r| {
            let ver = parse_semver(&r.tag_name)?;
            let manifest = r
                .assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("latest.json"))?;
            Some((ver, r, manifest))
        })
        .collect();
    with_manifest.sort_by(|(va, ra, _), (vb, rb, _)| {
        vb.cmp(va).then_with(|| rb.published_at.cmp(&ra.published_at))
    });
    with_manifest.into_iter().next().map(|(_, r, a)| (r, a))
}

fn hint_from_release(r: &GhRelease) -> ReleaseHint {
    ReleaseHint {
        tag_name: r.tag_name.clone(),
        name: r
            .name
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| r.tag_name.clone()),
        body: r.body.clone().unwrap_or_default(),
        html_url: r.html_url.clone(),
        published_at: r.published_at.clone(),
        prerelease: r.prerelease,
        asset_sizes: r.assets.iter().map(|a| (a.name.clone(), a.size)).collect(),
    }
}

/// 从 GitHub Release 下载链接推导对应的 tag 与发布页链接（用于手动下载回退）。
pub fn derive_release_meta_from_url(download_url: &Url, repo: &str, version: &str) -> (String, String) {
    let default_tag = if version.starts_with('v') || version.starts_with('V') {
        version.to_string()
    } else {
        format!("v{version}")
    };
    if let Some(segments) = download_url.path_segments() {
        let segs: Vec<&str> = segments.collect();
        // 典型路径：/{owner}/{repo}/releases/download/{tag}/{filename}
        if segs.len() >= 6 && segs[2] == "releases" && segs[3] == "download" && !segs[4].is_empty() {
            let tag = segs[4].to_string();
            let owner = segs[0];
            let r = segs[1];
            let html = format!("{GITHUB_BASE}/{owner}/{r}/releases/tag/{tag}");
            return (tag, html);
        }
    }
    let html = format!("{GITHUB_BASE}/{repo}/releases/tag/{default_tag}");
    (default_tag, html)
}

fn filename_from_url(url: &Url) -> String {
    url.path_segments()
        .and_then(|mut s| s.next_back())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "Miaomo 更新包".to_string())
}

// ---------------------------------------------------------------- latest.json 端点解析与报错翻译

async fn fetch_releases_opt(http: &reqwest::Client, api_base: &str, repo: &str) -> Option<Vec<GhRelease>> {
    let url = format!("{}/repos/{}/releases?per_page=20", api_base.trim_end_matches('/'), repo);
    let resp = http
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<Vec<GhRelease>>().await.ok()
}

async fn fetch_latest_stable_release_opt(
    http: &reqwest::Client,
    api_base: &str,
    repo: &str,
) -> Option<GhRelease> {
    let url = format!("{}/repos/{}/releases/latest", api_base.trim_end_matches('/'), repo);
    let resp = http
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    resp.json::<GhRelease>()
        .await
        .ok()
        .filter(|r| !r.draft && !r.prerelease)
}

async fn resolve_manifest_sources(
    http: &reqwest::Client,
    api_base: &str,
    github_base: &str,
    cfg: &UpdateConfig,
    allow_loopback: bool,
) -> CmdResult<ResolvedSources> {
    let stable_url = stable_latest_json_url(github_base, &cfg.repo)?;
    let mut endpoints = Vec::new();
    let mut manifest_hint = None;
    let mut fallback_release = None;
    let mut manual_download_url = releases_page_url(&cfg.repo, cfg.include_prerelease, None);

    if cfg.include_prerelease {
        if let Some(releases) = fetch_releases_opt(http, api_base, &cfg.repo).await {
            if let Some(latest_any) = pick_latest_release(&releases, true) {
                manual_download_url = latest_any.html_url.clone();
                let has_manifest = latest_any
                    .assets
                    .iter()
                    .any(|a| a.name.eq_ignore_ascii_case("latest.json"));
                if !has_manifest {
                    fallback_release = Some(hint_from_release(latest_any));
                }
            }
            if let Some((rel, asset)) = pick_latest_manifest_release(&releases, true)
                && let Ok(parsed) = Url::parse(&asset.browser_download_url)
                && is_allowed_url(&parsed, allow_loopback)
            {
                endpoints.push(parsed);
                manifest_hint = Some(hint_from_release(rel));
                manual_download_url = rel.html_url.clone();
            }
        }
    } else {
        // 默认正式版通道：优先查询 `/releases/latest` 获取正式版元信息（不受上层预发布数量影响，
        // 即使正式版未提供 latest.json 或缺少当前平台更新包，也能准确发现新版并回退手动下载）；
        // 即使 GitHub API 限流（403），下方仍始终保留 `releases/latest/download/latest.json` 直连端点。
        let stable_rel = fetch_latest_stable_release_opt(http, api_base, &cfg.repo).await;
        if let Some(rel) = stable_rel.as_ref().filter(|r| parse_semver(&r.tag_name).is_some()) {
            manual_download_url = rel.html_url.clone();
            if let Some(asset) = rel
                .assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case("latest.json"))
                && let Ok(parsed) = Url::parse(&asset.browser_download_url)
                && is_allowed_url(&parsed, allow_loopback)
            {
                endpoints.push(parsed);
                manifest_hint = Some(hint_from_release(rel));
            } else {
                fallback_release = Some(hint_from_release(rel));
            }
        } else if stable_rel.is_some()
            && let Some(releases) = fetch_releases_opt(http, api_base, &cfg.repo).await
        {
            // 若 `/releases/latest` 指向非三段式标签（如历史封存标签），回退从正式版列表按 SemVer 选取
            if let Some(latest_stable) = pick_latest_release(&releases, false) {
                manual_download_url = latest_stable.html_url.clone();
                let has_manifest = latest_stable
                    .assets
                    .iter()
                    .any(|a| a.name.eq_ignore_ascii_case("latest.json"));
                if !has_manifest {
                    fallback_release = Some(hint_from_release(latest_stable));
                }
            }
            if let Some((rel, asset)) = pick_latest_manifest_release(&releases, false)
                && let Ok(parsed) = Url::parse(&asset.browser_download_url)
                && is_allowed_url(&parsed, allow_loopback)
            {
                endpoints.push(parsed);
                manifest_hint = Some(hint_from_release(rel));
                manual_download_url = rel.html_url.clone();
            }
        }
    }

    if !endpoints.iter().any(|u| u == &stable_url) {
        endpoints.push(stable_url);
    }
    if cfg.repo.eq_ignore_ascii_case(DEFAULT_UPDATE_REPO)
        && let Ok(alt_url) = stable_latest_json_url(github_base, LEGACY_UPDATE_REPO)
        && !endpoints.iter().any(|u| u == &alt_url)
    {
        endpoints.push(alt_url);
    }

    Ok(ResolvedSources {
        endpoints,
        manifest_hint,
        fallback_release,
        manual_download_url,
    })
}

/// 当已发现更高版本但无法走应用内自动更新时，向用户说明具体原因（避免统一笼统提示「当前设备不支持」）。
pub fn format_unavailable_reason(
    err: Option<&UpdaterError>,
    tag_name: &str,
    os: &str,
    arch: &str,
) -> String {
    match err {
        Some(UpdaterError::TargetNotFound(_) | UpdaterError::TargetsNotFound(_)) => match (os, arch) {
            ("macos", "aarch64") => format!(
                "版本 {tag_name} 的更新清单（latest.json）暂未包含 macOS（Apple Silicon）自动更新包（可能仍在构建中或本次发布缺少 macOS 产物），请稍后重试检查，或点击「手动下载安装包」前往 GitHub Releases 获取。"
            ),
            ("macos", "x86_64") => format!(
                "版本 {tag_name} 的更新清单（latest.json）暂未包含 macOS（Intel）自动更新包（可能仍在构建中或该历史版本缺少 Intel 产物），请稍后重试检查，或点击「手动下载安装包」前往 GitHub Releases 获取。"
            ),
            ("windows", "x86_64") => format!(
                "版本 {tag_name} 的更新清单（latest.json）暂未包含 Windows（x64）自动更新包（可能仍在构建中），请稍后重试检查，或点击「手动下载安装包」前往 GitHub Releases 获取。"
            ),
            _ => format!(
                "版本 {tag_name} 暂未提供当前系统（{os}/{arch}）的自动更新包，请点击「手动下载安装包」前往 GitHub Releases 查看。"
            ),
        },
        _ => format!(
            "版本 {tag_name} 尚未附带自动更新清单（latest.json），请点击「手动下载安装包」前往 GitHub Releases 获取。"
        ),
    }
}

/// 将 `tauri-plugin-updater` 错误转换为面向用户的清晰中文提示（均提示可回退手动下载）。
pub fn format_updater_error(err: &UpdaterError, os: &str, arch: &str) -> String {
    match err {
        UpdaterError::ReleaseNotFound => {
            "未找到可用的自动更新清单（latest.json），该版本可能尚未发布应用内更新包；请点击下方「手动下载」前往 GitHub Release 安装。".into()
        }
        UpdaterError::TargetNotFound(_) | UpdaterError::TargetsNotFound(_) => match (os, arch) {
            ("macos", "aarch64") => {
                "最新版本的更新清单（latest.json）中暂未包含 macOS（Apple Silicon）自动更新包（可能仍在构建中或本次发布缺少 macOS 产物），请稍后重试，或点击下方「手动下载」前往 GitHub Release 查看。".into()
            }
            ("macos", "x86_64") => {
                "最新版本的更新清单（latest.json）中暂未包含 macOS（Intel）自动更新包（可能仍在构建中或本次发布缺少 macOS 产物），请稍后重试，或点击下方「手动下载」前往 GitHub Release 查看。".into()
            }
            _ => format!(
                "最新版本的更新清单中暂未包含当前系统（{os}/{arch}）的自动更新包，请点击下方「手动下载」前往 GitHub Release 获取对应安装包。"
            ),
        },
        UpdaterError::Minisign(_)
        | UpdaterError::Base64(_)
        | UpdaterError::SignatureUtf8(_)
        | UpdaterError::SignedVersionMismatch { .. }
        | UpdaterError::MissingSignedVersion => {
            "更新包数字签名校验未通过，已中止安装以保护本机安全。请稍后重试，或点击「手动下载」前往 GitHub Release 安装。".into()
        }
        UpdaterError::Reqwest(req_err) => {
            if req_err.is_timeout() {
                "连接 GitHub 更新服务器超时，请检查网络或代理设置后重试，也可直接点击「手动下载」。".into()
            } else if req_err.is_connect() {
                "无法连接到 GitHub 更新服务器，请检查网络或代理设置后重试，也可直接点击「手动下载」。".into()
            } else if let Some(status) = req_err.status() {
                format!("更新服务器返回状态码 {status}，请稍后重试，或点击「手动下载」前往 GitHub Release 安装。")
            } else {
                format!("下载或检查更新时发生网络异常（{req_err}），请重试或点击「手动下载」。")
            }
        }
        UpdaterError::Network(msg) => {
            format!("下载更新包失败（{msg}），请检查网络后重试，或点击「手动下载」前往 GitHub Release 安装。")
        }
        UpdaterError::Io(io_err) => {
            if io_err.kind() == std::io::ErrorKind::PermissionDenied {
                "安装目录缺少写入权限，无法静默替换程序；请检查目录权限或点击「手动下载」完成安装。".into()
            } else {
                format!("读写更新文件失败（{io_err}），请重试或点击「手动下载」完成安装。")
            }
        }
        UpdaterError::TempDirNotOnSameMountPoint | UpdaterError::TempDirNotFound => {
            "无法在应用所在磁盘创建临时更新目录，请改用下方「手动下载」链接完成升级。".into()
        }
        UpdaterError::InvalidUpdaterFormat | UpdaterError::BinaryNotFoundInArchive => {
            "下载的更新包格式不完整或损坏，已中止安装；请重试或点击「手动下载」。".into()
        }
        UpdaterError::Serialization(_) => {
            "解析更新清单（latest.json）格式失败，请稍后重试，或点击「手动下载」前往 GitHub Release 安装。".into()
        }
        UpdaterError::InsecureTransportProtocol => {
            "更新源地址必须使用 HTTPS 协议，请检查更新源配置。".into()
        }
        UpdaterError::AuthenticationFailed => {
            "系统权限授权已取消或失败，未能完成自动安装；请重试或改用「手动下载」。".into()
        }
        UpdaterError::PreviousAppNotRestored(backup) => {
            format!(
                "安装更新失败且自动还原异常，旧版本备份位于 {}；请点击「手动下载」重新安装（数据目录未受影响）。",
                backup.display()
            )
        }
        other => {
            format!("应用内更新失败（{other}），请稍后重试或点击「手动下载」前往 GitHub Release 安装。")
        }
    }
}

fn resolve_prerelease_flag(matched_hint: Option<&ReleaseHint>) -> bool {
    // 优先采用 GitHub Release 权威 `prerelease` 标记；
    // 无元信息命中时必然来自 `/releases/latest/download/latest.json`（GitHub 保证为正式版），
    // 不能因版本号含 `-v2-rust.<sha>` 而误判为预发布。
    matched_hint.map(|h| h.prerelease).unwrap_or(false)
}

/// 更新内容优先取 GitHub Release 正文（发布后仍可能补充），取不到时用 `latest.json` 的 `notes`；
/// 打包脚本写入的「Miaomo <版本>」或旧版「DevPulse <版本>」只是占位，不算更新内容。
fn pick_release_notes(manifest_notes: Option<&str>, release_body: Option<&str>) -> String {
    let is_placeholder = |s: &str| {
        s.strip_prefix("Miaomo ")
            .or_else(|| s.strip_prefix("DevPulse "))
            .is_some_and(|v| parse_semver(v.trim()).is_some())
    };
    [release_body, manifest_notes]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty() && !is_placeholder(s))
        .unwrap_or_default()
        .to_string()
}

fn build_release_info(update: &Update, repo: &str, hint: Option<&ReleaseHint>) -> (ReleaseInfo, String, String, String, bool) {
    let (derived_tag, derived_html) = derive_release_meta_from_url(&update.download_url, repo, &update.version);
    let hint_matches = hint.is_some_and(|h| {
        parse_semver(&h.tag_name)
            .zip(parse_semver(&update.version))
            .is_some_and(|(a, b)| a == b)
    });
    let matched_hint = hint.filter(|_| hint_matches);

    let tag_name = matched_hint
        .map(|h| h.tag_name.clone())
        .unwrap_or(derived_tag);
    let html_url = matched_hint
        .map(|h| h.html_url.clone())
        .unwrap_or(derived_html);
    let name = matched_hint
        .map(|h| h.name.clone())
        .unwrap_or_else(|| format!("Miaomo {tag_name}"));
    let body = pick_release_notes(update.body.as_deref(), matched_hint.map(|h| h.body.as_str()));
    let published_at = update
        .date
        .map(|d| d.to_string())
        .or_else(|| matched_hint.and_then(|h| h.published_at.clone()));
    let prerelease = resolve_prerelease_flag(matched_hint);
    let file_name = filename_from_url(&update.download_url);
    let size = matched_hint.and_then(|h| {
        h.asset_sizes
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(&file_name))
            .map(|(_, sz)| *sz)
    });

    let info = ReleaseInfo {
        tag_name: tag_name.clone(),
        version: update.version.clone(),
        name: name.clone(),
        body,
        html_url: html_url.clone(),
        published_at,
        prerelease,
        asset: Some(UpdateAsset {
            name: file_name,
            size,
            download_url: update.download_url.to_string(),
            target: update.target.clone(),
            signed: true,
        }),
        unavailable_reason: None,
    };
    (info, tag_name, name, html_url, prerelease)
}

async fn check_with_plugin(
    app: &tauri::AppHandle,
    updater_state: &UpdaterState,
    cfg: &UpdateConfig,
) -> CmdResult<(UpdateCheckResult, Option<PendingUpdate>)> {
    // 动态解析进程环境变量与 Windows/macOS 系统代理，确保代理环境下自动检查与下载更新均可直达 GitHub
    let proxy_url = tokio::task::spawn_blocking(resolve_updater_proxy_url)
        .await
        .ok()
        .flatten();
    let http_client = match proxy_url.as_ref() {
        Some(p) => build_http_client(false, Some(p)).unwrap_or_else(|_| updater_state.http.clone()),
        None => updater_state.http.clone(),
    };
    let sources = resolve_manifest_sources(&http_client, API_BASE, GITHUB_BASE, cfg, false).await?;

    let current_ver = env!("DEVPULSE_VERSION");
    let current_tag = build_tag();
    let current_commit = build_commit();

    let mut builder = app
        .updater_builder()
        .endpoints(sources.endpoints.clone())
        .map_err(|e| format_updater_error(&e, std::env::consts::OS, std::env::consts::ARCH))?
        .timeout(Duration::from_secs(20))
        .version_comparator(move |_pkg_ver: semver::Version, remote: RemoteRelease| {
            is_newer_release(
                current_ver,
                current_tag,
                current_commit,
                &remote.version.to_string(),
            )
        });
    if let Some(proxy) = proxy_url {
        builder = builder.proxy(proxy);
    }

    let plugin_updater = builder
        .build()
        .map_err(|e| format_updater_error(&e, std::env::consts::OS, std::env::consts::ARCH))?;

    match plugin_updater.check().await {
        Ok(Some(update)) => {
            let (release_info, tag_name, release_name, html_url, prerelease) =
                build_release_info(&update, &cfg.repo, sources.manifest_hint.as_ref());
            let dismissed = cfg
                .dismissed_tag
                .as_deref()
                .is_some_and(|d| d.eq_ignore_ascii_case(&tag_name));
            let res = UpdateCheckResult {
                current_version: current_ver.to_string(),
                current_tag: current_tag.map(str::to_string),
                current_commit: current_commit.map(str::to_string),
                repo: cfg.repo.clone(),
                include_prerelease: cfg.include_prerelease,
                has_update: true,
                dismissed,
                checked_at: now_ms(),
                manual_download_url: html_url.clone(),
                latest: Some(release_info),
            };
            let pending = PendingUpdate {
                repo: cfg.repo.clone(),
                include_prerelease: cfg.include_prerelease,
                tag_name,
                release_name,
                html_url,
                prerelease,
                update,
            };
            Ok((res, Some(pending)))
        }
        Ok(None) => {
            // 若远端 latest.json 已是当前版，但 GitHub 上有更新的旧格式 Release（尚未附带 latest.json），提示手动下载
            if let Some(fb) = sources.fallback_release
                && is_newer_release(current_ver, current_tag, current_commit, &fb.tag_name)
            {
                let version = fb.tag_name.trim_start_matches(['v', 'V']).to_string();
                let dismissed = cfg
                    .dismissed_tag
                    .as_deref()
                    .is_some_and(|d| d.eq_ignore_ascii_case(&fb.tag_name));
                let unavailable_reason = format_unavailable_reason(
                    None,
                    &fb.tag_name,
                    std::env::consts::OS,
                    std::env::consts::ARCH,
                );
                let res = UpdateCheckResult {
                    current_version: current_ver.to_string(),
                    current_tag: current_tag.map(str::to_string),
                    current_commit: current_commit.map(str::to_string),
                    repo: cfg.repo.clone(),
                    include_prerelease: cfg.include_prerelease,
                    has_update: true,
                    dismissed,
                    checked_at: now_ms(),
                    manual_download_url: fb.html_url.clone(),
                    latest: Some(ReleaseInfo {
                        tag_name: fb.tag_name,
                        version,
                        name: fb.name,
                        body: fb.body,
                        html_url: fb.html_url,
                        published_at: fb.published_at,
                        prerelease: fb.prerelease,
                        asset: None,
                        unavailable_reason: Some(unavailable_reason),
                    }),
                };
                return Ok((res, None));
            }
            Ok((
                UpdateCheckResult {
                    current_version: current_ver.to_string(),
                    current_tag: current_tag.map(str::to_string),
                    current_commit: current_commit.map(str::to_string),
                    repo: cfg.repo.clone(),
                    include_prerelease: cfg.include_prerelease,
                    has_update: false,
                    dismissed: false,
                    checked_at: now_ms(),
                    manual_download_url: sources.manual_download_url,
                    latest: None,
                },
                None,
            ))
        }
        Err(err) => {
            // 当远端最新 Release 尚未发布 latest.json 或未包含本平台条目时，若探测到该 Release 则提供手动下载入口
            if matches!(
                err,
                UpdaterError::ReleaseNotFound
                    | UpdaterError::TargetNotFound(_)
                    | UpdaterError::TargetsNotFound(_)
            ) && let Some(fb) = sources.fallback_release.or(sources.manifest_hint)
            {
                let has_newer = is_newer_release(current_ver, current_tag, current_commit, &fb.tag_name);
                if has_newer {
                    let version = fb.tag_name.trim_start_matches(['v', 'V']).to_string();
                    let dismissed = cfg
                        .dismissed_tag
                        .as_deref()
                        .is_some_and(|d| d.eq_ignore_ascii_case(&fb.tag_name));
                    let unavailable_reason = format_unavailable_reason(
                        Some(&err),
                        &fb.tag_name,
                        std::env::consts::OS,
                        std::env::consts::ARCH,
                    );
                    let res = UpdateCheckResult {
                        current_version: current_ver.to_string(),
                        current_tag: current_tag.map(str::to_string),
                        current_commit: current_commit.map(str::to_string),
                        repo: cfg.repo.clone(),
                        include_prerelease: cfg.include_prerelease,
                        has_update: true,
                        dismissed,
                        checked_at: now_ms(),
                        manual_download_url: fb.html_url.clone(),
                        latest: Some(ReleaseInfo {
                            tag_name: fb.tag_name,
                            version,
                            name: fb.name,
                            body: fb.body,
                            html_url: fb.html_url,
                            published_at: fb.published_at,
                            prerelease: fb.prerelease,
                            asset: None,
                            unavailable_reason: Some(unavailable_reason),
                        }),
                    };
                    return Ok((res, None));
                }
                return Ok((
                    UpdateCheckResult {
                        current_version: current_ver.to_string(),
                        current_tag: current_tag.map(str::to_string),
                        current_commit: current_commit.map(str::to_string),
                        repo: cfg.repo.clone(),
                        include_prerelease: cfg.include_prerelease,
                        has_update: false,
                        dismissed: false,
                        checked_at: now_ms(),
                        manual_download_url: fb.html_url,
                        latest: None,
                    },
                    None,
                ));
            }
            Err(format_updater_error(&err, std::env::consts::OS, std::env::consts::ARCH))
        }
    }
}

// ---------------------------------------------------------------- Tauri 命令层

#[tauri::command]
pub fn update_config(st: State<'_, AppState>) -> UpdateConfig {
    let mut s = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
    migrate_legacy_config(&mut s);
    load_config(&s)
}

#[tauri::command]
pub fn update_save_config(st: State<'_, AppState>, req: SaveUpdateConfig) -> CmdResult<UpdateConfig> {
    let mut s = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
    save_config(&mut s, &req)
}

#[tauri::command]
pub fn update_dismiss(st: State<'_, AppState>, tag: Option<String>) -> CmdResult<()> {
    let mut s = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
    let clean = tag.as_deref().map(str::trim).filter(|t| !t.is_empty());
    s.meta_set(META_DISMISSED_TAG, clean).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn update_rollback_status(st: State<'_, AppState>) -> Option<RollbackNotice> {
    load_pending_rollback_notice(&st.config_dir, env!("DEVPULSE_VERSION"), build_tag())
}

#[tauri::command]
pub fn update_rollback_ack(st: State<'_, AppState>) -> CmdResult<()> {
    acknowledge_rollback_notice(&st.config_dir)
}

#[tauri::command]
pub async fn update_check(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    updater: State<'_, UpdaterState>,
) -> CmdResult<UpdateCheckResult> {
    let cfg = {
        let mut s = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
        migrate_legacy_config(&mut s);
        load_config(&s)
    };
    let (res, pending) = check_with_plugin(&app, &updater, &cfg).await?;
    *updater.pending.lock().await = pending;
    Ok(res)
}

/// 更新会中断的任务标题。
#[tauri::command]
pub fn update_running_tasks(st: State<'_, AppState>) -> Vec<String> {
    st.engine.live_task_titles()
}

/// 等待任务结束期间改为立即更新或取消。
#[tauri::command]
pub fn update_busy_resolve(updater: State<'_, UpdaterState>, choice: BusyChoice) {
    updater.busy.send_replace(choice);
}

#[tauri::command]
pub async fn update_download_install(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    updater: State<'_, UpdaterState>,
    force: bool,
) -> CmdResult<InstallUpdateResult> {
    let _guard = updater
        .install_lock
        .try_lock()
        .map_err(|_| "更新正在进行中，请稍候".to_string())?;
    if let Some(msg) = std::env::current_exe().ok().and_then(|exe| blocked_install_location(&exe)) {
        return Err(msg);
    }
    updater.busy.send_replace(if force { BusyChoice::Force } else { BusyChoice::Wait });

    let cfg = {
        let mut s = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
        migrate_legacy_config(&mut s);
        load_config(&s)
    };

    let emit_progress = |p: UpdateProgress| {
        let _ = app.emit("dp-update-progress", p);
    };

    emit_progress(UpdateProgress {
        stage: "checking".into(),
        downloaded: 0,
        total: None,
        percent: None,
        message: "正在读取更新清单（latest.json）…".into(),
    });

    // 若缓存的 pending 更新与当前配置一致则复用，否则实时向 latest.json 检查一次
    let cached = {
        let mut slot = updater.pending.lock().await;
        slot.take()
            .filter(|p| p.repo == cfg.repo && p.include_prerelease == cfg.include_prerelease)
    };
    let pending = match cached {
        Some(p) => p,
        None => {
            let (check_res, maybe_pending) = check_with_plugin(&app, &updater, &cfg).await?;
            match maybe_pending {
                Some(p) => p,
                None => {
                    let msg = if check_res.has_update {
                        format!(
                            "版本 {} 暂未提供当前系统（{}/{}）的应用内签名更新包，请点击「手动下载」前往 GitHub Release 安装。",
                            check_res
                                .latest
                                .as_ref()
                                .map(|r| r.tag_name.as_str())
                                .unwrap_or("最新"),
                            std::env::consts::OS,
                            std::env::consts::ARCH
                        )
                    } else {
                        "当前已是最新版本，无需更新。".into()
                    };
                    emit_progress(UpdateProgress {
                        stage: "error".into(),
                        downloaded: 0,
                        total: None,
                        percent: None,
                        message: msg.clone(),
                    });
                    return Err(msg);
                }
            }
        }
    };

    let tag_name = pending.tag_name.clone();
    let version = pending.update.version.clone();
    let manual_download_url = pending.html_url.clone();
    let file_name = filename_from_url(&pending.update.download_url);
    let _ = (&pending.release_name, pending.prerelease);

    emit_progress(UpdateProgress {
        stage: "downloading".into(),
        downloaded: 0,
        total: None,
        percent: Some(0.0),
        message: format!("正在下载 {file_name}…"),
    });

    let mut downloaded: u64 = 0;
    let mut last_total: Option<u64> = None;
    let mut last_emit = Instant::now();
    let app_for_chunk = app.clone();
    let app_for_finish = app.clone();
    let name_for_chunk = file_name.clone();

    let bytes = match pending
        .update
        .download(
            move |chunk_len, content_length| {
                downloaded += chunk_len as u64;
                if content_length.is_some() {
                    last_total = content_length;
                }
                if last_emit.elapsed() >= Duration::from_millis(100) {
                    last_emit = Instant::now();
                    let percent = last_total
                        .filter(|&t| t > 0)
                        .map(|t| ((downloaded as f64 / t as f64) * 100.0).min(100.0));
                    let _ = app_for_chunk.emit(
                        "dp-update-progress",
                        UpdateProgress {
                            stage: "downloading".into(),
                            downloaded,
                            total: last_total,
                            percent,
                            message: format!("正在下载 {name_for_chunk}…"),
                        },
                    );
                }
            },
            move || {
                let _ = app_for_finish.emit(
                    "dp-update-progress",
                    UpdateProgress {
                        stage: "verifying".into(),
                        downloaded,
                        total: last_total.or(Some(downloaded)),
                        percent: Some(100.0),
                        message: "正在校验更新包数字签名…".into(),
                    },
                );
            },
        )
        .await
    {
        Ok(b) => b,
        Err(e) => {
            let msg = format_updater_error(&e, std::env::consts::OS, std::env::consts::ARCH);
            emit_progress(UpdateProgress {
                stage: "error".into(),
                downloaded,
                total: last_total,
                percent: None,
                message: msg.clone(),
            });
            return Err(msg);
        }
    };

    let total_bytes = bytes.len() as u64;
    let config_dir = st.config_dir.clone();

    // 下载期间可能又有任务开始，所以在真正停服务前再确认一次
    let proceed = wait_until_idle(
        updater.busy.subscribe(),
        || st.engine.live_task_titles().len(),
        |n| {
            emit_progress(UpdateProgress {
                stage: "waiting".into(),
                downloaded: total_bytes,
                total: None,
                percent: None,
                message: format!("更新包已就绪，等待 {n} 个任务结束后自动安装…"),
            })
        },
        Duration::from_secs(2),
    )
    .await;
    if !proceed {
        *updater.pending.lock().await = Some(pending);
        return Err(UPDATE_CANCELLED.into());
    }

    emit_progress(UpdateProgress {
        stage: "backing_up".into(),
        downloaded: total_bytes,
        total: Some(total_bytes),
        percent: Some(100.0),
        message: "签名校验通过，正在备份当前版本以便更新失败自动回滚…".into(),
    });

    // 更新前在配置目录创建上一版本备份与事务记录（本地数据目录完全不动）
    let mut tx_opt = match std::env::current_exe() {
        Ok(exe) => {
            let (app_target, is_dir) = resolve_app_target(&exe);
            let cfg_clone = config_dir.clone();
            let target_ver_c = version.clone();
            let target_tag_c = tag_name.clone();
            let manual_c = manual_download_url.clone();
            tauri::async_runtime::spawn_blocking(move || {
                begin_update_transaction(
                    &cfg_clone,
                    &app_target,
                    is_dir,
                    env!("DEVPULSE_VERSION"),
                    build_tag(),
                    &target_ver_c,
                    &target_tag_c,
                    &manual_c,
                )
            })
            .await
            .ok()
            .and_then(|r| r.ok())
        }
        Err(_) => None,
    };

    emit_progress(UpdateProgress {
        stage: "installing".into(),
        downloaded: total_bytes,
        total: Some(total_bytes),
        percent: Some(100.0),
        message: "正在静默安装更新（本地数据目录保持不变）…".into(),
    });

    // 静默安装与重启前优雅停止子进程并放行关闭拦截；数据目录完全保留不动
    crate::prepare_for_update_install(&app).await;

    let update_handle = pending.update.clone();
    let install_res = tauri::async_runtime::spawn_blocking(move || update_handle.install(bytes))
        .await
        .map_err(|e| {
            crate::resume_after_failed_update(&app);
            format!("安装任务异常中断（{e}），请点击「手动下载」完成升级。")
        })?;

    if let Err(e) = install_res {
        crate::resume_after_failed_update(&app);
        let raw_msg = format_updater_error(&e, std::env::consts::OS, std::env::consts::ARCH);
        let tauri_backup = match &e {
            UpdaterError::PreviousAppNotRestored(p) => Some(p.clone()),
            _ => None,
        };
        let final_msg = if let Some(mut tx) = tx_opt.take() {
            let cfg_clone = config_dir.clone();
            let raw_clone = raw_msg.clone();
            let notice = tauri::async_runtime::spawn_blocking(move || {
                rollback_after_install_failure(&cfg_clone, &mut tx, tauri_backup.as_deref(), &raw_clone)
            })
            .await
            .unwrap_or_else(|_| RollbackNotice {
                from_version: env!("DEVPULSE_VERSION").to_string(),
                from_tag: build_tag().map(str::to_string),
                target_version: version.clone(),
                target_tag: tag_name.clone(),
                restored: false,
                reason: raw_msg.clone(),
                rolled_back_at: now_ms(),
                manual_download_url: manual_download_url.clone(),
            });
            let _ = app.emit("dp-update-rollback", &notice);
            emit_progress(UpdateProgress {
                stage: if notice.restored { "rolled_back".into() } else { "error".into() },
                downloaded: total_bytes,
                total: Some(total_bytes),
                percent: None,
                message: notice.reason.clone(),
            });
            notice.reason
        } else {
            emit_progress(UpdateProgress {
                stage: "error".into(),
                downloaded: total_bytes,
                total: Some(total_bytes),
                percent: None,
                message: raw_msg.clone(),
            });
            raw_msg
        };
        return Err(final_msg);
    }

    if let Some(mut tx) = tx_opt.take() {
        let _ = mark_install_pending_verify(&config_dir, &mut tx);
    }

    let message = "更新已静默安装，正在自动重启 Miaomo…".to_string();
    emit_progress(UpdateProgress {
        stage: "relaunching".into(),
        downloaded: total_bytes,
        total: Some(total_bytes),
        percent: Some(100.0),
        message: message.clone(),
    });

    // Windows NSIS 模式下 install() 已触发静默安装并退出重启；macOS / Linux 在安装完成后自动重启
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(350)).await;
        crate::release_instance_locks_for_restart(&handle);
        handle.restart();
    });

    Ok(InstallUpdateResult {
        tag_name,
        version,
        verified: true,
        action: "relaunching".into(),
        message,
        should_exit: true,
        manual_download_url,
    })
}

// ---------------------------------------------------------------- 单元测试

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn release_notes_prefer_release_body_and_skip_placeholder() {
        assert_eq!(pick_release_notes(Some("DevPulse v0.2.134"), Some("- 引导改为全屏")), "- 引导改为全屏");
        assert_eq!(pick_release_notes(Some("Miaomo v0.2.144"), Some("- 品牌更名为 Miaomo")), "- 品牌更名为 Miaomo");
        assert_eq!(pick_release_notes(Some("Miaomo v0.2.144"), None), "");
        assert_eq!(pick_release_notes(Some("- 清单里的说明"), None), "- 清单里的说明");
        assert_eq!(pick_release_notes(Some("- 清单里的说明"), Some("  ")), "- 清单里的说明");
        assert_eq!(pick_release_notes(Some("DevPulse v0.2.76-v2-rust.g03623308"), None), "");
        assert_eq!(pick_release_notes(None, None), "");
    }

    #[test]
    fn config_locks_repo_and_defaults_prerelease_off_with_legacy_reset() {
        let mut store = Store::open_in_memory().unwrap();

        // 1. 全新安装：固定仓库 Timonx-xx/miaomo，默认关闭预发布，手动下载指向 releases/latest
        let fresh = load_config(&store);
        assert_eq!(fresh.repo, DEFAULT_UPDATE_REPO);
        assert_eq!(fresh.default_repo, DEFAULT_UPDATE_REPO);
        assert!(!fresh.include_prerelease);
        assert_eq!(
            fresh.manual_download_url,
            "https://github.com/Timonx-xx/miaomo/releases/latest"
        );

        // 2. 老配置曾开启预发布并改过自定义仓库：读取即强制回正且迁移清理旧键
        store.meta_set(META_REPO_LEGACY, Some("evil/fork")).unwrap();
        store.meta_set(META_PRERELEASE_LEGACY, Some("1")).unwrap();
        store.meta_set(META_DISMISSED_TAG, Some("v0.2.28-v2-rust.d1d1827")).unwrap();

        let before_migrate = load_config(&store);
        assert_eq!(before_migrate.repo, DEFAULT_UPDATE_REPO);
        assert!(!before_migrate.include_prerelease);

        migrate_legacy_config(&mut store);
        assert_eq!(store.meta_get(META_REPO_LEGACY).unwrap(), None);
        assert_eq!(store.meta_get(META_PRERELEASE_LEGACY).unwrap(), None);
        assert_eq!(store.meta_get(META_DISMISSED_TAG).unwrap(), None);

        let after_migrate = load_config(&store);
        assert_eq!(after_migrate.repo, DEFAULT_UPDATE_REPO);
        assert!(!after_migrate.include_prerelease);

        // 3. 即使反序列化旧格式载荷带了 repo 字段，保存时也会忽略 repo 且仅生效用户手动开启的预发布
        let req_on: SaveUpdateConfig =
            serde_json::from_str(r#"{"repo":"other/fork","include_prerelease":true}"#).unwrap();
        let saved_on = save_config(&mut store, &req_on).unwrap();
        assert_eq!(saved_on.repo, DEFAULT_UPDATE_REPO);
        assert!(saved_on.include_prerelease);
        assert_eq!(
            saved_on.manual_download_url,
            "https://github.com/Timonx-xx/miaomo/releases"
        );

        // 重启后再次执行迁移与读取：用户手动开启的状态必须保留
        migrate_legacy_config(&mut store);
        let after_restart = load_config(&store);
        assert_eq!(after_restart.repo, DEFAULT_UPDATE_REPO);
        assert!(after_restart.include_prerelease);

        // 4. 用户手动关闭后持久化为关闭
        let saved_off = save_config(
            &mut store,
            &SaveUpdateConfig {
                include_prerelease: Some(false),
                auto_check: None,
            },
        )
        .unwrap();
        assert!(!saved_off.include_prerelease);
        assert!(!load_config(&store).include_prerelease);
    }

    #[test]
    fn auto_check_defaults_enabled_and_persists_independently() {
        let mut store = Store::open_in_memory().unwrap();
        let initial = load_config(&store);
        assert!(initial.auto_check);
        assert_eq!(initial.check_interval_hours, DEFAULT_AUTO_CHECK_INTERVAL_HOURS);

        // 关闭自动检查并写入忽略标记后，验证关闭状态持久化且不清除忽略标记
        store.meta_set(META_DISMISSED_TAG, Some("v0.2.85")).unwrap();
        let off = save_config(
            &mut store,
            &SaveUpdateConfig {
                include_prerelease: None,
                auto_check: Some(false),
            },
        )
        .unwrap();
        assert!(!off.auto_check);
        assert_eq!(off.check_interval_hours, 6);
        assert_eq!(off.dismissed_tag.as_deref(), Some("v0.2.85"));
        assert!(!load_config(&store).auto_check);

        // 仅修改预发布通道时，不得覆盖用户已关闭的 auto_check
        let pre = save_config(
            &mut store,
            &SaveUpdateConfig {
                include_prerelease: Some(true),
                auto_check: None,
            },
        )
        .unwrap();
        assert!(pre.include_prerelease);
        assert!(!pre.auto_check);

        // 重新开启自动检查并持久化
        let on = save_config(
            &mut store,
            &SaveUpdateConfig {
                include_prerelease: None,
                auto_check: Some(true),
            },
        )
        .unwrap();
        assert!(on.auto_check);
        assert!(load_config(&store).auto_check);
    }

    #[test]
    fn formal_release_flag_is_not_mislabeled_when_tag_has_hyphen() {
        // 无 hint（例如 GitHub API 限流直连 releases/latest/download/latest.json）时必须为正式版
        assert!(!resolve_prerelease_flag(None));
        let formal_hint = ReleaseHint {
            tag_name: "v0.2.36-v2-rust.726173c0".into(),
            name: "DevPulse v0.2.36".into(),
            body: String::new(),
            html_url: "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.36-v2-rust.726173c0".into(),
            published_at: None,
            prerelease: false,
            asset_sizes: Vec::new(),
        };
        assert!(!resolve_prerelease_flag(Some(&formal_hint)));
        let pre_hint = ReleaseHint {
            prerelease: true,
            ..formal_hint
        };
        assert!(resolve_prerelease_flag(Some(&pre_hint)));
    }

    #[test]
    fn injected_version_tracks_release_tag_or_package() {
        let expected = build_tag()
            .map(|tag| tag.trim_start_matches(['v', 'V']))
            .filter(|ver| semver::Version::parse(ver).is_ok())
            .unwrap_or(env!("CARGO_PKG_VERSION"));
        assert_eq!(env!("DEVPULSE_VERSION"), expected);
    }

    #[test]
    fn compares_semver_and_commit_tags() {
        assert!(is_newer_release("0.2.0", None, None, "v0.2.10-v2-rust.c85fcb3"));
        assert!(!is_newer_release("0.2.0", None, Some("c85fcb3"), "v0.2.10-v2-rust.c85fcb3"));
        assert!(!is_newer_release(
            "0.2.0",
            Some("v0.2.10-v2-rust.c85fcb3"),
            None,
            "v0.2.10-v2-rust.c85fcb3"
        ));
        assert!(is_newer_release(
            "0.2.0",
            Some("v0.2.9-v2-rust.206efea"),
            Some("206efea"),
            "v0.2.10-v2-rust.c85fcb3"
        ));
        assert!(is_newer_release(
            "0.2.0",
            Some("v0.2.10-v2-rust.c85fcb3"),
            None,
            "v0.2.10"
        ));
        assert!(!is_newer_release("0.2.10", None, None, "v0.2.10-v2-rust.c85fcb3"));
        assert!(is_newer_release("0.2.10", None, None, "v0.3.0"));
        // 正式版带 -v2-rust.<sha> 后缀递增（实际 GitHub Release 格式）可正常检测到新版
        assert!(is_newer_release(
            "0.2.35-v2-rust.3dd0566f",
            Some("v0.2.35-v2-rust.3dd0566f"),
            Some("3dd0566"),
            "0.2.36-v2-rust.726173c0"
        ));
        assert!(is_newer_release("0.2.0", None, Some("3dd0566"), "0.2.36-v2-rust.726173c0"));
        assert!(!is_newer_release(
            "0.2.36-v2-rust.726173c0",
            Some("v0.2.36-v2-rust.726173c0"),
            Some("726173c"),
            "0.2.36-v2-rust.726173c0"
        ));
        // 正式版纯 SemVer 与带 g 前缀短提交号均可从旧版 -v2-rust.<sha> 平滑升级并匹配提交
        assert!(is_newer_release(
            "0.2.74-v2-rust.64d2a1b1",
            Some("v0.2.74-v2-rust.64d2a1b1"),
            Some("64d2a1b"),
            "0.2.76"
        ));
        assert!(is_newer_release(
            "0.2.74-v2-rust.64d2a1b1",
            Some("v0.2.74-v2-rust.64d2a1b1"),
            Some("64d2a1b"),
            "v0.2.76-v2-rust.g03623308"
        ));
        assert!(!is_newer_release(
            "0.2.0",
            None,
            Some("0362330"),
            "v0.2.76-v2-rust.g03623308"
        ));
        // 非三段式 tag（如 legacy-archive）不应触发误报
        assert!(!is_newer_release("0.2.0", None, None, "legacy-archive"));
    }

    #[test]
    fn derives_tag_and_manual_url_from_github_download_url() {
        let u = Url::parse(
            "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.28-v2-rust.d1d1827/DevPulse_0.2.28-v2-rust.d1d1827_x64-setup.exe",
        )
        .unwrap();
        let (tag, html) = derive_release_meta_from_url(&u, DEFAULT_UPDATE_REPO, "0.2.28-v2-rust.d1d1827");
        assert_eq!(tag, "v0.2.28-v2-rust.d1d1827");
        assert_eq!(
            html,
            "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.28-v2-rust.d1d1827"
        );
        assert_eq!(
            filename_from_url(&u),
            "DevPulse_0.2.28-v2-rust.d1d1827_x64-setup.exe"
        );
    }

    #[test]
    fn parses_tauri_static_latest_json_manifest() {
        let raw = serde_json::json!({
            "version": "0.2.29-v2-rust.abc1234",
            "notes": "支持应用内静默更新与自动重启",
            "pub_date": "2026-12-24T08:00:00Z",
            "platforms": {
                "windows-x86_64": {
                    "signature": "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZQo=",
                    "url": "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.29-v2-rust.abc1234/DevPulse_0.2.29-v2-rust.abc1234_x64-setup.exe"
                },
                "darwin-aarch64": {
                    "signature": "dW50cnVzdGVkIGNvbW1lbnQ6IG1hYwo=",
                    "url": "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.29-v2-rust.abc1234/DevPulse_0.2.29-v2-rust.abc1234_aarch64.app.tar.gz"
                },
                "darwin-x86_64": {
                    "signature": "dW50cnVzdGVkIGNvbW1lbnQ6IG1hYy14NjQK",
                    "url": "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.29-v2-rust.abc1234/DevPulse_0.2.29-v2-rust.abc1234_x64.app.tar.gz"
                }
            }
        });
        let manifest: RemoteRelease = serde_json::from_value(raw).unwrap();
        assert_eq!(manifest.version.to_string(), "0.2.29-v2-rust.abc1234");
        assert_eq!(
            manifest.download_url("windows-x86_64").unwrap().as_str(),
            "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.29-v2-rust.abc1234/DevPulse_0.2.29-v2-rust.abc1234_x64-setup.exe"
        );
        assert_eq!(
            manifest.signature("darwin-aarch64").unwrap(),
            "dW50cnVzdGVkIGNvbW1lbnQ6IG1hYwo="
        );
        assert_eq!(
            manifest.download_url("darwin-x86_64").unwrap().as_str(),
            "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.29-v2-rust.abc1234/DevPulse_0.2.29-v2-rust.abc1234_x64.app.tar.gz"
        );
        assert_eq!(
            manifest.signature("darwin-x86_64").unwrap(),
            "dW50cnVzdGVkIGNvbW1lbnQ6IG1hYy14NjQK"
        );
        assert!(manifest.download_url("linux-x86_64").is_err());

        // 纯 SemVer 与 g 前缀短 SHA 可被 Tauri updater 严格 SemVer 解析；前导零纯数字段应被拒绝
        let clean_raw = serde_json::json!({
            "version": "0.2.76",
            "notes": "DevPulse v0.2.76",
            "pub_date": "2026-12-26T12:00:00Z",
            "platforms": {
                "windows-x86_64": {
                    "signature": "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZQo=",
                    "url": "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.76/DevPulse_0.2.76_x64-setup.exe"
                }
            }
        });
        let clean_manifest: RemoteRelease = serde_json::from_value(clean_raw).unwrap();
        assert_eq!(clean_manifest.version.to_string(), "0.2.76");

        let g_prefixed_raw = serde_json::json!({
            "version": "0.2.76-v2-rust.g03623308",
            "notes": "DevPulse v0.2.76-v2-rust.g03623308",
            "pub_date": "2026-12-26T12:00:00Z",
            "platforms": {
                "windows-x86_64": {
                    "signature": "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZQo=",
                    "url": "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.76-v2-rust.g03623308/DevPulse_0.2.76-v2-rust.g03623308_x64-setup.exe"
                }
            }
        });
        let g_manifest: RemoteRelease = serde_json::from_value(g_prefixed_raw).unwrap();
        assert_eq!(g_manifest.version.to_string(), "0.2.76-v2-rust.g03623308");

        let invalid_leading_zero_raw = serde_json::json!({
            "version": "0.2.75-v2-rust.03623308",
            "notes": "invalid semver",
            "pub_date": "2026-12-26T12:00:00Z",
            "platforms": {
                "windows-x86_64": {
                    "signature": "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZQo=",
                    "url": "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.75-v2-rust.03623308/DevPulse.exe"
                }
            }
        });
        assert!(serde_json::from_value::<RemoteRelease>(invalid_leading_zero_raw).is_err());
    }

    #[test]
    fn translates_updater_errors_to_readable_chinese() {
        let not_found = format_updater_error(&UpdaterError::ReleaseNotFound, "windows", "x86_64");
        assert!(not_found.contains("latest.json") && not_found.contains("手动下载"));

        let missing_target = format_updater_error(
            &UpdaterError::TargetsNotFound(vec!["windows-x86_64-nsis".into(), "windows-x86_64".into()]),
            "windows",
            "x86_64",
        );
        assert!(missing_target.contains("windows/x86_64") && missing_target.contains("手动下载"));

        let bad_sig = format_updater_error(
            &UpdaterError::SignedVersionMismatch {
                signed: "0.2.1".into(),
                announced: "0.2.2".into(),
            },
            "macos",
            "aarch64",
        );
        assert!(bad_sig.contains("数字签名") && bad_sig.contains("手动下载"));

        let perm = format_updater_error(
            &UpdaterError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "denied",
            )),
            "macos",
            "aarch64",
        );
        assert!(perm.contains("写入权限") && perm.contains("手动下载"));

        let net = format_updater_error(&UpdaterError::Network("502 Bad Gateway".into()), "windows", "x86_64");
        assert!(net.contains("502") && net.contains("手动下载"));
    }

    #[tokio::test]
    async fn resolves_stable_and_prerelease_latest_json_and_handles_missing_manifest_or_api_limit() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let pre_manifest_url = format!("http://{addr}/releases/download/v0.2.37-v2-rust.1234567/latest.json");
        let stable_manifest_url = format!("http://{addr}/releases/download/v0.2.36-v2-rust.726173c0/latest.json");

        let releases_with_manifest = serde_json::json!([
            {
                "tag_name": "v0.2.37-v2-rust.1234567",
                "name": "DevPulse 0.2.37 预发布",
                "body": "支持 Tauri updater 静默更新",
                "html_url": "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.37-v2-rust.1234567",
                "draft": false,
                "prerelease": true,
                "published_at": "2026-12-24T09:00:00Z",
                "assets": [
                    {
                        "name": "latest.json",
                        "size": 512,
                        "browser_download_url": pre_manifest_url
                    }
                ]
            },
            {
                "tag_name": "v0.2.36-v2-rust.726173c0",
                "name": "DevPulse v0.2.36 正式版",
                "body": "正式版发布",
                "html_url": "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.36-v2-rust.726173c0",
                "draft": false,
                "prerelease": false,
                "published_at": "2026-12-24T08:00:00Z",
                "assets": [
                    {
                        "name": "latest.json",
                        "size": 512,
                        "browser_download_url": stable_manifest_url
                    }
                ]
            }
        ])
        .to_string();

        let releases_without_manifest = serde_json::json!([
            {
                "tag_name": "v0.2.28-v2-rust.abcdef0",
                "name": "DevPulse 0.2.28",
                "body": "旧版手工包",
                "html_url": "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.28-v2-rust.abcdef0",
                "draft": false,
                "prerelease": true,
                "published_at": "2026-12-23T08:00:00Z",
                "assets": [
                    {
                        "name": "DevPulse_0.2.28_x64-setup.exe",
                        "size": 4200000,
                        "browser_download_url": "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.28-v2-rust.abcdef0/DevPulse_0.2.28_x64-setup.exe"
                    }
                ]
            }
        ])
        .to_string();

        let latest_stable_with_manifest = serde_json::json!({
            "tag_name": "v0.2.36-v2-rust.726173c0",
            "name": "DevPulse v0.2.36 正式版",
            "body": "正式版发布",
            "html_url": "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.36-v2-rust.726173c0",
            "draft": false,
            "prerelease": false,
            "published_at": "2026-12-24T08:00:00Z",
            "assets": [
                {
                    "name": "latest.json",
                    "size": 512,
                    "browser_download_url": stable_manifest_url
                }
            ]
        })
        .to_string();

        let latest_stable_without_manifest = serde_json::json!({
            "tag_name": "v0.2.30-v2-rust.399b3c5",
            "name": "DevPulse v0.2.30 正式版",
            "body": "手工上传正式版",
            "html_url": "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.30-v2-rust.399b3c5",
            "draft": false,
            "prerelease": false,
            "published_at": "2026-12-24T06:00:00Z",
            "assets": [
                {
                    "name": "DevPulse_0.2.0_x64-setup.exe",
                    "size": 4200000,
                    "browser_download_url": "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.30-v2-rust.399b3c5/DevPulse_0.2.0_x64-setup.exe"
                }
            ]
        })
        .to_string();

        let latest_non_semver = serde_json::json!({
            "tag_name": "legacy-archive",
            "name": "非语义化标签",
            "body": "",
            "html_url": "https://github.com/Timonx-xx/devpulse/releases/tag/legacy-archive",
            "draft": false,
            "prerelease": false,
            "published_at": "2026-12-20T00:00:00Z",
            "assets": []
        })
        .to_string();

        let server = tokio::spawn(async move {
            for _ in 0..8 {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let (status, body) = if req.contains("/repos/Timonx-xx/miaomo/releases/latest") {
                    ("200 OK", latest_stable_with_manifest.as_str())
                } else if req.contains("/repos/stable/nomanifest/releases/latest") {
                    ("200 OK", latest_stable_without_manifest.as_str())
                } else if req.contains("/repos/stable/nonsemver/releases/latest") {
                    ("200 OK", latest_non_semver.as_str())
                } else if req.contains("/repos/stable/nonsemver/releases?") {
                    ("200 OK", releases_with_manifest.as_str())
                } else if req.contains("/repos/with/manifest/releases?") {
                    ("200 OK", releases_with_manifest.as_str())
                } else if req.contains("/repos/without/manifest/releases?") {
                    ("200 OK", releases_without_manifest.as_str())
                } else {
                    ("403 Forbidden", "{}")
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let http = build_http_client(true, None).unwrap();

        // 1. 默认正式版通道（include_prerelease = false）：命中正式版 Release 的 latest.json 与元信息（prerelease = false）
        let cfg_stable = UpdateConfig {
            repo: DEFAULT_UPDATE_REPO.into(),
            default_repo: DEFAULT_UPDATE_REPO.into(),
            include_prerelease: false,
            auto_check: true,
            check_interval_hours: DEFAULT_AUTO_CHECK_INTERVAL_HOURS,
            dismissed_tag: None,
            manual_download_url: releases_page_url(DEFAULT_UPDATE_REPO, false, None),
        };
        let res_stable = resolve_manifest_sources(&http, &format!("http://{addr}"), GITHUB_BASE, &cfg_stable, true)
            .await
            .unwrap();
        assert_eq!(res_stable.endpoints.len(), 3);
        assert_eq!(res_stable.endpoints[0].as_str(), stable_manifest_url);
        assert_eq!(
            res_stable.endpoints[1].as_str(),
            "https://github.com/Timonx-xx/miaomo/releases/latest/download/latest.json"
        );
        assert_eq!(
            res_stable.endpoints[2].as_str(),
            "https://github.com/Timonx-xx/devpulse/releases/latest/download/latest.json"
        );
        let hint = res_stable.manifest_hint.expect("stable manifest hint");
        assert_eq!(hint.tag_name, "v0.2.36-v2-rust.726173c0");
        assert!(!hint.prerelease);
        assert!(res_stable.fallback_release.is_none());

        // 2. 正式版暂未附带 latest.json：记录 fallback_release（prerelease = false）以回退手动下载
        let cfg_stable_no_manifest = UpdateConfig {
            repo: "stable/nomanifest".into(),
            default_repo: DEFAULT_UPDATE_REPO.into(),
            include_prerelease: false,
            auto_check: true,
            check_interval_hours: DEFAULT_AUTO_CHECK_INTERVAL_HOURS,
            dismissed_tag: None,
            manual_download_url: releases_page_url("stable/nomanifest", false, None),
        };
        let res_no_manifest =
            resolve_manifest_sources(&http, &format!("http://{addr}"), GITHUB_BASE, &cfg_stable_no_manifest, true)
                .await
                .unwrap();
        assert_eq!(res_no_manifest.endpoints.len(), 1);
        let fb = res_no_manifest.fallback_release.expect("stable fallback");
        assert_eq!(fb.tag_name, "v0.2.30-v2-rust.399b3c5");
        assert!(!fb.prerelease);

        // 3. 正式版通道下 `/releases/latest` 指向非 SemVer 标签时，从正式版列表中按 SemVer 挑选且不选预发布
        let cfg_non_semver = UpdateConfig {
            repo: "stable/nonsemver".into(),
            default_repo: DEFAULT_UPDATE_REPO.into(),
            include_prerelease: false,
            auto_check: true,
            check_interval_hours: DEFAULT_AUTO_CHECK_INTERVAL_HOURS,
            dismissed_tag: None,
            manual_download_url: releases_page_url("stable/nonsemver", false, None),
        };
        let res_non_semver =
            resolve_manifest_sources(&http, &format!("http://{addr}"), GITHUB_BASE, &cfg_non_semver, true)
                .await
                .unwrap();
        assert_eq!(res_non_semver.endpoints[0].as_str(), stable_manifest_url);
        let hint_ns = res_non_semver.manifest_hint.expect("fallback formal hint");
        assert_eq!(hint_ns.tag_name, "v0.2.36-v2-rust.726173c0");
        assert!(!hint_ns.prerelease);

        // 4. 正式版通道下 GitHub API 限流（403）：优雅回退直连 releases/latest/download/latest.json
        let cfg_stable_403 = UpdateConfig {
            repo: "rate/limited".into(),
            default_repo: DEFAULT_UPDATE_REPO.into(),
            include_prerelease: false,
            auto_check: true,
            check_interval_hours: DEFAULT_AUTO_CHECK_INTERVAL_HOURS,
            dismissed_tag: None,
            manual_download_url: releases_page_url("rate/limited", false, None),
        };
        let res_stable_403 =
            resolve_manifest_sources(&http, &format!("http://{addr}"), GITHUB_BASE, &cfg_stable_403, true)
                .await
                .unwrap();
        assert_eq!(res_stable_403.endpoints.len(), 1);
        assert_eq!(
            res_stable_403.endpoints[0].as_str(),
            "https://github.com/rate/limited/releases/latest/download/latest.json"
        );

        // 5. 手动开启预发布且附带 latest.json：优先指向该 prerelease 的 latest.json，并保留 stable 回退
        let cfg_pre = UpdateConfig {
            repo: "with/manifest".into(),
            default_repo: DEFAULT_UPDATE_REPO.into(),
            include_prerelease: true,
            auto_check: true,
            check_interval_hours: DEFAULT_AUTO_CHECK_INTERVAL_HOURS,
            dismissed_tag: None,
            manual_download_url: releases_page_url("with/manifest", true, None),
        };
        let res_pre = resolve_manifest_sources(&http, &format!("http://{addr}"), GITHUB_BASE, &cfg_pre, true)
            .await
            .unwrap();
        assert_eq!(res_pre.endpoints.len(), 2);
        assert_eq!(res_pre.endpoints[0].as_str(), pre_manifest_url);
        assert_eq!(
            res_pre.endpoints[1].as_str(),
            "https://github.com/with/manifest/releases/latest/download/latest.json"
        );
        let pre_hint = res_pre.manifest_hint.expect("prerelease manifest hint");
        assert_eq!(pre_hint.tag_name, "v0.2.37-v2-rust.1234567");
        assert!(pre_hint.prerelease);
        assert!(res_pre.fallback_release.is_none());

        // 6. 手动开启预发布但暂未附带 latest.json：记录 fallback_release 以便前端给出手动下载入口
        let cfg_pre_no_manifest = UpdateConfig {
            repo: "without/manifest".into(),
            default_repo: DEFAULT_UPDATE_REPO.into(),
            include_prerelease: true,
            auto_check: true,
            check_interval_hours: DEFAULT_AUTO_CHECK_INTERVAL_HOURS,
            dismissed_tag: None,
            manual_download_url: releases_page_url("without/manifest", true, None),
        };
        let res_pre_no_manifest =
            resolve_manifest_sources(&http, &format!("http://{addr}"), GITHUB_BASE, &cfg_pre_no_manifest, true)
                .await
                .unwrap();
        assert_eq!(res_pre_no_manifest.endpoints.len(), 1);
        assert_eq!(
            res_pre_no_manifest.fallback_release.unwrap().tag_name,
            "v0.2.28-v2-rust.abcdef0"
        );

        // 7. 预发布模式下 GitHub API 限流（403）：优雅回退到标准 releases/latest/download/latest.json
        let cfg_pre_403 = UpdateConfig {
            repo: "rate/limited".into(),
            default_repo: DEFAULT_UPDATE_REPO.into(),
            include_prerelease: true,
            auto_check: true,
            check_interval_hours: DEFAULT_AUTO_CHECK_INTERVAL_HOURS,
            dismissed_tag: None,
            manual_download_url: releases_page_url("rate/limited", true, None),
        };
        let res_pre_403 = resolve_manifest_sources(&http, &format!("http://{addr}"), GITHUB_BASE, &cfg_pre_403, true)
            .await
            .unwrap();
        assert_eq!(res_pre_403.endpoints.len(), 1);
        assert_eq!(
            res_pre_403.endpoints[0].as_str(),
            "https://github.com/rate/limited/releases/latest/download/latest.json"
        );

        server.abort();
    }

    #[test]
    fn tauri_conf_enables_signed_quiet_updater_and_valid_pubkey() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("parse tauri.conf.json");
        assert_eq!(conf["bundle"]["createUpdaterArtifacts"], serde_json::json!(true));
        assert_eq!(
            conf["plugins"]["updater"]["windows"]["installMode"],
            serde_json::json!("quiet")
        );
        let endpoints = conf["plugins"]["updater"]["endpoints"]
            .as_array()
            .expect("updater endpoints array");
        assert!(
            endpoints
                .iter()
                .any(|e| e.as_str().is_some_and(|s| s.ends_with("/releases/latest/download/latest.json")))
        );

        let pubkey_b64 = conf["plugins"]["updater"]["pubkey"]
            .as_str()
            .expect("updater pubkey");
        assert!(!pubkey_b64.trim().is_empty());
        // 校验 pubkey 为标准 Base64 编码的 minisign 公钥文本（不能意外填成私钥）
        let decoded = decode_base64_ascii(pubkey_b64).expect("pubkey should be valid base64");
        assert!(
            decoded.starts_with("untrusted comment: minisign public key:"),
            "unexpected pubkey header: {decoded}"
        );
        assert!(
            !decoded.to_ascii_lowercase().contains("encrypted secret key"),
            "pubkey must never contain secret key material"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_update_is_blocked_outside_a_writable_install_location() {
        let translocated = Path::new(
            "/private/var/folders/ab/T/AppTranslocation/0A1B/d/DevPulse.app/Contents/MacOS/devpulse-desktop",
        );
        assert!(blocked_install_location(translocated).is_some_and(|m| m.contains("应用程序")));
        assert_eq!(
            blocked_install_location(Path::new("/Applications/DevPulse.app/Contents/MacOS/devpulse-desktop")),
            None
        );
        // 装在可写外置卷上的应用不受影响（不存在的卷不会被误判为只读）
        assert_eq!(
            blocked_install_location(Path::new("/Volumes/NoSuchDisk/DevPulse.app/Contents/MacOS/devpulse-desktop")),
            None
        );
    }

    #[test]
    fn macos_material_window_never_leaks_into_shared_config() {
        let base: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let mac: serde_json::Value = serde_json::from_str(include_str!("../tauri.macos.conf.json")).unwrap();
        let base_win = base["app"]["windows"][0].as_object().unwrap();
        let mac_win = mac["app"]["windows"][0].as_object().unwrap();
        // 透明与材质只能出现在 macOS 覆盖配置，否则 Windows 窗口会变透明
        for key in ["transparent", "windowEffects", "backgroundThrottling"] {
            assert!(!base_win.contains_key(key), "tauri.conf.json 不应包含 {key}");
            assert!(mac_win.contains_key(key), "tauri.macos.conf.json 缺少 {key}");
        }
        // 覆盖配置按数组整体替换，其余窗口参数必须与共享配置一致
        for (key, value) in base_win {
            assert_eq!(mac_win.get(key), Some(value), "tauri.macos.conf.json 的 {key} 与共享配置不一致");
        }
        // 未签名整包会被 Gatekeeper 判为「已损坏」且无法放行，至少保持 ad-hoc 签名
        assert_eq!(base["bundle"]["macOS"]["signingIdentity"], serde_json::json!("-"));
    }

    #[test]
    fn tauri_conf_enforces_main_window_minimum_size() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("parse tauri.conf.json");
        let windows = conf["app"]["windows"]
            .as_array()
            .expect("app.windows array");
        let main = windows
            .iter()
            .find(|w| w["label"] == "main")
            .expect("main window config");
        let min_w = main["minWidth"].as_u64().expect("main.minWidth");
        let min_h = main["minHeight"].as_u64().expect("main.minHeight");
        let init_w = main["width"].as_u64().expect("main.width");
        let init_h = main["height"].as_u64().expect("main.height");
        assert!(min_w >= 1024, "main.minWidth should be >= 1024, got {min_w}");
        assert!(min_h >= 680, "main.minHeight should be >= 680, got {min_h}");
        assert!(init_w >= min_w, "main.width ({init_w}) must be >= minWidth ({min_w})");
        assert!(init_h >= min_h, "main.height ({init_h}) must be >= minHeight ({min_h})");
    }

    fn decode_base64_ascii(input: &str) -> Option<String> {
        const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        if !clean.len().is_multiple_of(4) {
            return None;
        }
        let mut out = Vec::with_capacity(clean.len() / 4 * 3);
        for chunk in clean.chunks_exact(4) {
            let mut vals = [0u8; 4];
            let mut pad = 0usize;
            for (i, &b) in chunk.iter().enumerate() {
                if b == b'=' {
                    pad += 1;
                    vals[i] = 0;
                } else {
                    vals[i] = TABLE.iter().position(|&c| c == b)? as u8;
                }
            }
            let n = ((vals[0] as u32) << 18)
                | ((vals[1] as u32) << 12)
                | ((vals[2] as u32) << 6)
                | (vals[3] as u32);
            out.push(((n >> 16) & 0xff) as u8);
            if pad < 2 {
                out.push(((n >> 8) & 0xff) as u8);
            }
            if pad < 1 {
                out.push((n & 0xff) as u8);
            }
        }
        String::from_utf8(out).ok()
    }

    #[tokio::test]
    async fn install_waits_for_running_tasks_and_honours_choice() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let poll = Duration::from_millis(5);
        // 任务结束后自动继续
        let left = AtomicUsize::new(3);
        let tx = watch::Sender::new(BusyChoice::Wait);
        assert!(wait_until_idle(tx.subscribe(), || left.fetch_sub(1, SeqCst) - 1, |_| {}, poll).await);
        // 等待中改主意
        for (choice, go) in [(BusyChoice::Force, true), (BusyChoice::Cancel, false)] {
            let tx = watch::Sender::new(BusyChoice::Wait);
            let shown = AtomicUsize::new(0);
            let got = wait_until_idle(
                tx.subscribe(),
                || 1,
                |n| {
                    shown.fetch_add(n, SeqCst);
                    tx.send_replace(choice);
                },
                poll,
            )
            .await;
            assert_eq!((got, shown.load(SeqCst)), (go, 1));
        }
    }

    #[test]
    fn install_failure_automatically_rolls_back_previous_binary_and_records_notice() {
        let base = std::env::temp_dir().join(format!("dp-upd-rb-{}", devpulse_core::ids::new_id()));
        let cfg_dir = base.join("config");
        let app_dir = base.join("app");
        std::fs::create_dir_all(&app_dir).unwrap();
        let bin = app_dir.join("DevPulse.bin");
        std::fs::write(&bin, b"PREVIOUS_V0_2_46_BINARY").unwrap();

        let mut tx = begin_update_transaction(
            &cfg_dir,
            &bin,
            false,
            "0.2.46",
            Some("v0.2.46"),
            "0.2.47",
            "v0.2.47",
            "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.47",
        )
        .unwrap();
        assert_eq!(tx.status, UpdateTxStatus::Installing);
        assert!(tx.backup_path.as_deref().is_some_and(|p| Path::new(p).is_file()));

        // 模拟更新器写入损坏的新版后失败
        std::fs::write(&bin, b"CORRUPTED_HALF_WRITTEN_NEW_BIN").unwrap();
        let notice = rollback_after_install_failure(&cfg_dir, &mut tx, None, "解压校验失败");
        assert!(notice.restored);
        assert_eq!(notice.from_version, "0.2.46");
        assert_eq!(notice.target_tag, "v0.2.47");
        assert!(notice.reason.contains("已自动回滚到上一版本 v0.2.46"));
        assert_eq!(std::fs::read(&bin).unwrap(), b"PREVIOUS_V0_2_46_BINARY");

        // 未确认前可通过 load_pending_rollback_notice 读取，确认后清掉并删除备份
        assert_eq!(load_pending_rollback_notice(&cfg_dir, "0.2.46", Some("v0.2.46")), Some(notice));
        acknowledge_rollback_notice(&cfg_dir).unwrap();
        assert_eq!(load_pending_rollback_notice(&cfg_dir, "0.2.46", Some("v0.2.46")), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Windows 安装器会直接结束旧进程，事务停在 `Installing`；新版启动不得误判为失败并写回旧程序。
    #[test]
    fn successful_update_never_shows_rollback_banner() {
        const FROM: &str = "0.2.50-v2-rust.aaaaaaa1";
        const TO: &str = "0.2.53-v2-rust.bbbbbbb2";
        let base = std::env::temp_dir().join(format!("dp-upd-ok-{}", devpulse_core::ids::new_id()));
        let begin = |name: &str| {
            let cfg = base.join(name);
            let bin = base.join(format!("{name}.exe"));
            std::fs::create_dir_all(&base).unwrap();
            std::fs::write(&bin, b"OLD").unwrap();
            let tx = begin_update_transaction(
                &cfg, &bin, false, FROM, Some(&format!("v{FROM}")), TO, &format!("v{TO}"), "https://example.com",
            )
            .unwrap();
            std::fs::write(&bin, b"NEW").unwrap();
            (cfg, bin, tx)
        };
        let status = |cfg: &Path| load_transaction(cfg).unwrap().status;
        let to_tag = format!("v{TO}");
        let from_tag = format!("v{FROM}");

        // 停在 Installing，但当前已是目标版本：反复启动都不提示、不写回旧程序
        let (cfg, bin, tx) = begin("installing");
        assert_eq!(tx.status, UpdateTxStatus::Installing);
        for _ in 0..5 {
            assert_eq!(startup_verify(&cfg, TO, Some(&to_tag)), None);
        }
        assert_eq!(std::fs::read(&bin).unwrap(), b"NEW");
        assert_eq!(status(&cfg), UpdateTxStatus::Verified);
        assert_eq!(load_pending_rollback_notice(&cfg, TO, Some(&to_tag)), None);
        assert!(!cfg.join(UPDATE_BACKUP_DIR).join(UPDATE_PREV_SUBDIR).exists());

        // 旧版留下的误判记录：运行回滚版本时才提示，运行目标版本时自动清除
        let (cfg, _, mut tx) = begin("stale");
        rollback_after_install_failure(&cfg, &mut tx, None, "上次更新在安装阶段异常中断");
        assert_eq!(load_pending_rollback_notice(&cfg, TO, Some(&to_tag)), None);
        assert!(load_pending_rollback_notice(&cfg, FROM, Some(&from_tag)).is_some());
        assert!(startup_verify(&cfg, FROM, Some(&from_tag)).is_some());
        assert_eq!(startup_verify(&cfg, TO, Some(&to_tag)), None);
        assert_eq!(status(&cfg), UpdateTxStatus::Verified);
        assert_eq!(load_pending_rollback_notice(&cfg, FROM, Some(&from_tag)), None);

        // 停在 Installing 且仍是旧版本：提示安装未生效，启动时不改动程序文件，确认后不再提示
        let (cfg, bin, _) = begin("not-installed");
        let n = startup_verify(&cfg, FROM, Some(&from_tag)).unwrap();
        assert!(n.reason.contains("未能完成安装"));
        assert_eq!(std::fs::read(&bin).unwrap(), b"NEW");
        acknowledge_rollback_notice(&cfg).unwrap();
        assert_eq!(startup_verify(&cfg, FROM, Some(&from_tag)), None);

        // 备份损坏：不写回，如实报告恢复受阻
        let (cfg, bin, mut tx) = begin("bad-backup");
        std::fs::write(tx.backup_path.as_deref().unwrap(), b"TRUNC").unwrap();
        let n = rollback_after_install_failure(&cfg, &mut tx, None, "写入失败");
        assert!(!n.restored && n.reason.contains("备份已损坏"));
        assert_eq!(std::fs::read(&bin).unwrap(), b"NEW");

        // 目录形式（.app）同样先校验再恢复
        let app = base.join("Demo.app");
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        std::fs::write(app.join("Contents/bin"), b"OLD").unwrap();
        let cfg = base.join("dir");
        let mut tx = begin_update_transaction(&cfg, &app, true, FROM, None, TO, &to_tag, "https://example.com").unwrap();
        std::fs::write(app.join("Contents/bin"), b"HALF").unwrap();
        assert!(rollback_after_install_failure(&cfg, &mut tx, None, "写入失败").restored);
        assert_eq!(std::fs::read(app.join("Contents/bin")).unwrap(), b"OLD");

        // 用户自行装了别的版本：旧事务作废
        let (cfg, _, _) = begin("other");
        assert_eq!(startup_verify(&cfg, "0.2.60", None), None);
        assert_eq!(status(&cfg), UpdateTxStatus::Verified);

        assert!(version_eq("v0.2.53", TO) && !version_eq("0.2.53-v2-rust.ccccccc3", TO) && !version_eq(FROM, TO));

        // 跨标识符升级：旧版 DevPulse 写入 dev.devpulse.workbench 事务后，新版 Miaomo 在 dev.miaomo.workbench 启动应自动验证并清理旧备份
        let root = base.join("cross-id");
        let legacy_cfg = root.join(devpulse_runner::storage::LEGACY_APP_ID);
        let new_cfg = root.join(devpulse_runner::storage::CURRENT_APP_ID);
        std::fs::create_dir_all(&new_cfg).unwrap();
        let legacy_bin = root.join("DevPulse.exe");
        std::fs::write(&legacy_bin, b"OLD_DP").unwrap();
        begin_update_transaction(
            &legacy_cfg,
            &legacy_bin,
            false,
            "0.2.143",
            Some("v0.2.143"),
            "0.2.144",
            "v0.2.144",
            "https://example.com",
        )
        .unwrap();
        assert!(legacy_cfg.join(UPDATE_BACKUP_DIR).join(UPDATE_PREV_SUBDIR).exists());
        assert_eq!(startup_verify(&new_cfg, "0.2.144", Some("v0.2.144")), None);
        assert_eq!(status(&legacy_cfg), UpdateTxStatus::Verified);
        assert!(!legacy_cfg.join(UPDATE_BACKUP_DIR).join(UPDATE_PREV_SUBDIR).exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn selects_proxy_url_from_system_overrides() {
        let overrides = vec![
            ("HTTP_PROXY".into(), "http://127.0.0.1:7890".into()),
            ("HTTPS_PROXY".into(), "http://127.0.0.1:7897".into()),
        ];
        assert_eq!(
            select_proxy_url_from_overrides(&overrides).map(|u| u.to_string()),
            Some("http://127.0.0.1:7897/".into())
        );

        let socks = vec![("ALL_PROXY".into(), "socks5://127.0.0.1:1080".into())];
        assert_eq!(
            select_proxy_url_from_overrides(&socks).map(|u| u.to_string()),
            Some("socks5://127.0.0.1:1080".into())
        );

        let invalid = vec![("HTTPS_PROXY".into(), "not-a-url".into())];
        assert_eq!(select_proxy_url_from_overrides(&invalid), None);
    }

    #[test]
    fn unavailable_reason_distinguishes_missing_darwin_entry_intel_mac_and_missing_manifest() {
        let missing_target = UpdaterError::TargetsNotFound(vec![
            "darwin-aarch64-app".into(),
            "darwin-aarch64".into(),
        ]);
        let arm_mac = format_unavailable_reason(Some(&missing_target), "v0.2.147", "macos", "aarch64");
        assert!(arm_mac.contains("v0.2.147"));
        assert!(arm_mac.contains("Apple Silicon"));
        assert!(arm_mac.contains("latest.json"));

        let intel_mac = format_unavailable_reason(Some(&missing_target), "v0.2.147", "macos", "x86_64");
        assert!(intel_mac.contains("v0.2.147"));
        assert!(intel_mac.contains("macOS（Intel）"));
        assert!(intel_mac.contains("latest.json"));
        assert!(!intel_mac.contains("从源码运行"));

        let intel_err = format_updater_error(&missing_target, "macos", "x86_64");
        assert!(intel_err.contains("macOS（Intel）"));
        assert!(intel_err.contains("latest.json"));
        assert!(!intel_err.contains("从源码运行"));

        let win = format_unavailable_reason(Some(&missing_target), "v0.2.147", "windows", "x86_64");
        assert!(win.contains("Windows"));

        let linux = format_unavailable_reason(Some(&missing_target), "v0.2.147", "linux", "x86_64");
        assert!(linux.contains("linux/x86_64"));

        let no_manifest = format_unavailable_reason(Some(&UpdaterError::ReleaseNotFound), "v0.2.147", "macos", "aarch64");
        assert!(no_manifest.contains("尚未附带自动更新清单"));

        let fallback_no_err = format_unavailable_reason(None, "v0.2.147", "macos", "aarch64");
        assert!(fallback_no_err.contains("尚未附带自动更新清单"));
    }
}
