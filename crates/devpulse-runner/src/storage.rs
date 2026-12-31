//! 本机数据目录配置与安全迁移：
//! - 支持自定义数据保存目录（配置文件保存在应用固定配置目录 `storage.json`，环境变量 `MIAOMO_DATA_DIR` / `DEVPULSE_DATA_DIR` 优先）；
//! - 从旧版 DevPulse（`dev.devpulse.workbench`）升级到 Miaomo（`dev.miaomo.workbench`）时，自动承接旧配置与数据目录（零拷贝、不破坏 worktree），并兼容读取 `miaomo.db` 与 `devpulse.db`；
//! - Windows 默认数据目录若位于 C 盘时主动提示迁移到非 C 盘（如 `D:\MiaomoData`）；
//! - 迁移时通过 SQLite `VACUUM INTO` 生成一致副本，拷贝附件 / 工作区 / 加密保险箱（Unix 保持 0600 权限），
//!   执行完整性校验、库内路径改写与 `git worktree repair`，确认无误后再切换；可选在切换后仅清理旧目录的 Miaomo / DevPulse 产物。

use std::path::{Path, PathBuf};

use devpulse_core::Store;
use serde::{Deserialize, Serialize};

use crate::git;

const CONFIG_FILE: &str = "storage.json";
pub const CURRENT_APP_ID: &str = "dev.miaomo.workbench";
pub const LEGACY_APP_ID: &str = "dev.devpulse.workbench";
pub const PRIMARY_DB_FILE: &str = "miaomo.db";
pub const LEGACY_DB_FILE: &str = "devpulse.db";

/// 已知的 Miaomo / DevPulse 数据目录子项（迁移与可选清理均只针对此白名单，绝不误删目录内其他无关文件）。
const KNOWN_DIRS: &[&str] = &["attachments", "scratch", "tasks", "workspaces", "worktrees", "sync", "hub-kb", "project-kb", "team-replicas", "plugin-data", "plugins"];
/// 执行区子目录：任务真正干活的地方，可与数据目录分开放置。
const EXEC_DIRS: &[&str] = &["worktrees", "workspaces", "scratch", "tasks"];
/// 执行区归属标记：记录由哪个本地库管理，避免多个库共用目录时把对方的工作区当成遗留目录清理。
const EXEC_MARKER: &str = ".miaomo-exec.json";
const LEGACY_EXEC_MARKER: &str = ".devpulse-exec.json";
const KNOWN_VAULT_FILES: &[&str] = &[".feishu-vault.enc", ".feishu-vault.key"];
const KNOWN_DB_FILES: &[&str] = &[
    "miaomo.db",
    "miaomo.db-wal",
    "miaomo.db-shm",
    "devpulse.db",
    "devpulse.db-wal",
    "devpulse.db-shm",
];

/// 解析数据目录下的数据库文件路径：
/// - 优先已存在的 `miaomo.db`；
/// - 其次兼容旧版已存在的 `devpulse.db`（原地升级零迁移风险）；
/// - 全新目录默认创建 `miaomo.db`。
pub fn resolve_db_path(data_dir: &Path) -> PathBuf {
    let primary = data_dir.join(PRIMARY_DB_FILE);
    if primary.is_file() {
        return primary;
    }
    let legacy = data_dir.join(LEGACY_DB_FILE);
    if legacy.is_file() {
        return legacy;
    }
    primary
}

/// 判断目录内是否已有任意有效主库（`miaomo.db` 或旧版 `devpulse.db`）。
pub fn has_any_db(data_dir: &Path) -> bool {
    data_dir.join(PRIMARY_DB_FILE).is_file() || data_dir.join(LEGACY_DB_FILE).is_file()
}

/// 双读数据目录环境变量：`MIAOMO_DATA_DIR` 优先，兼容旧版 `DEVPULSE_DATA_DIR`。
pub fn data_dir_from_env() -> Option<PathBuf> {
    std::env::var_os("MIAOMO_DATA_DIR")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("DEVPULSE_DATA_DIR").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

/// 当路径末尾为 `dev.miaomo.workbench` 时，推导旧版 `dev.devpulse.workbench` 同级目录。
pub fn legacy_sibling_dir(new_dir: &Path) -> Option<PathBuf> {
    let name = new_dir.file_name()?.to_str()?;
    if name.eq_ignore_ascii_case(CURRENT_APP_ID) {
        Some(new_dir.with_file_name(LEGACY_APP_ID))
    } else {
        None
    }
}

/// 判断路径是否位于旧版 `dev.devpulse.workbench` 目录内。
pub fn is_legacy_app_dir(dir: &Path) -> bool {
    dir.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case(LEGACY_APP_ID))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StorageConfig {
    #[serde(default)]
    pub data_dir: Option<String>,
    /// 执行区目录；为空时与数据目录相同。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec_dir: Option<String>,
    /// 用过的执行区目录：更换位置后存量任务仍留在原处。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exec_history: Vec<String>,
}

/// 生效的执行区配置：`current` 为空表示跟随数据目录。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecDirs {
    pub current: Option<PathBuf>,
    pub history: Vec<PathBuf>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ExecRootUsage {
    pub dir: String,
    /// 新任务是否放在这里。
    pub current: bool,
    /// 目录当前能否访问（移动硬盘未连接时为 false）。
    pub available: bool,
    pub bytes: u64,
    pub files: usize,
    pub worktrees_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct ResolvedDataDir {
    pub active_dir: PathBuf,
    pub default_dir: PathBuf,
    pub configured_dir: Option<PathBuf>,
    pub from_env: bool,
    /// 首次从旧版 DevPulse（`dev.devpulse.workbench`）升级并自动承接旧配置/旧目录时为 true。
    pub migrated_from_legacy: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct DataDirUsage {
    pub total_bytes: u64,
    pub total_files: usize,
    pub db_bytes: u64,
    pub worktrees_bytes: u64,
    pub attachments_bytes: u64,
    pub other_bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct StorageInfo {
    pub data_dir: String,
    pub default_dir: String,
    pub configured_dir: Option<String>,
    pub from_env: bool,
    pub on_c_drive: bool,
    /// 当前数据目录位于 Windows C 盘且未通过环境变量强制指定时，提示用户迁移到非 C 盘。
    pub should_prompt_location: bool,
    pub suggested_dir: Option<String>,
    pub usage: DataDirUsage,
    /// 数据目录中除执行区外的占用。
    pub data_only_bytes: u64,
    pub data_only_files: usize,
    pub exec_dir: String,
    /// 是否单独指定了执行区目录（否则跟随数据目录）。
    pub exec_configured: bool,
    pub suggested_exec_dir: Option<String>,
    /// 当前执行区排第一，其后为仍有存量文件的旧位置。
    pub exec_roots: Vec<ExecRootUsage>,
    /// 当前是否仍在沿用旧版 DevPulse 默认目录（可在设置页随时迁移至 Miaomo 目录或非 C 盘）。
    pub legacy_data_dir: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrationReport {
    pub old_dir: String,
    pub new_dir: String,
    pub migrated: bool,
    pub cleaned_old: bool,
    /// 本次迁移是否存在降级/未完全校验的符号链接等，若为 false 则禁止自动清理旧目录。
    pub can_cleanup_old: bool,
    pub copied_files: usize,
    pub copied_bytes: u64,
    pub rewritten_sessions: usize,
    pub repaired_worktrees: usize,
    pub warnings: Vec<String>,
}

/// 通过前置校验后的迁移计划（允许调用方仅在 `VACUUM INTO` 瞬间持有 `Store` 锁，文件树拷贝期间释放锁）。
#[derive(Debug, Clone)]
pub struct MigrationPlan {
    pub config_dir: PathBuf,
    pub default_dir: PathBuf,
    pub old_dir: PathBuf,
    pub old_raw_canon: PathBuf,
    pub old_canon: PathBuf,
    pub new_canon: PathBuf,
    pub dst_db: PathBuf,
    pub migrate_existing: bool,
}

/// 去除 Windows 扩展路径前缀（`\\?\D:\...` -> `D:\...`，`\\?\UNC\server\share` -> `\\server\share`），
/// 避免 `std::fs::canonicalize` 在 Windows 上产生的前缀泄露到配置、数据库与 UI 展示。
pub fn strip_verbatim_prefix(raw: &str) -> String {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        if rest.get(..4).is_some_and(|p| p.eq_ignore_ascii_case(r"UNC\")) {
            return format!(r"\\{}", &rest[4..]);
        }
        let b = rest.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return rest.to_string();
        }
    } else if let Some(rest) = s.strip_prefix("//?/") {
        if rest.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("UNC/")) {
            return format!("//{}", &rest[4..]);
        }
        let b = rest.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return rest.to_string();
        }
    }
    s.to_string()
}

/// 供界面展示的路径文本。
pub fn display_path(path: &Path) -> String {
    strip_verbatim_prefix(&path.to_string_lossy())
}

pub fn clean_path(path: &Path) -> PathBuf {
    PathBuf::from(strip_verbatim_prefix(&path.to_string_lossy()))
}

/// 判断给定路径是否位于 Windows C 盘（兼容 `C:\...`、`c:/...`、`\\?\C:\...`）。
pub fn is_windows_c_drive_path(raw: &str) -> bool {
    let rest = strip_verbatim_prefix(raw);
    let bytes = rest.as_bytes();
    if bytes.len() >= 2 && bytes[0].eq_ignore_ascii_case(&b'c') && bytes[1] == b':' {
        return bytes.len() == 2 || matches!(bytes[2], b'\\' | b'/');
    }
    false
}

/// Windows 下首个可用的非系统盘根目录（如 `D:\`）；只认本机固定磁盘，不选 U 盘、光驱和网络盘。
fn non_system_drive() -> Option<String> {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetDriveTypeW(root: *const u16) -> u32;
        }
        const DRIVE_FIXED: u32 = 3;
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()).to_ascii_uppercase();
        ('C'..='Z')
            .filter(|l| !system.starts_with(*l))
            .map(|l| format!("{l}:\\"))
            .find(|root| {
                let wide: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
                // SAFETY: `wide` 是以 NUL 结尾的有效 UTF-16 缓冲区，调用期间保持存活。
                unsafe { GetDriveTypeW(wide.as_ptr()) == DRIVE_FIXED && Path::new(root).is_dir() }
            })
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// 推荐的数据目录（如 `D:\MiaomoData`）。
pub fn suggested_non_c_dir() -> Option<String> {
    non_system_drive().map(|root| format!("{root}MiaomoData"))
}

/// 推荐的执行区目录（如 `D:\MiaomoWork`）。
pub fn suggested_exec_dir() -> Option<String> {
    non_system_drive().map(|root| format!("{root}MiaomoWork"))
}

pub fn config_path(config_dir: &Path) -> PathBuf {
    config_dir.join(CONFIG_FILE)
}

pub fn load_config(config_dir: &Path) -> StorageConfig {
    read_config(config_dir).unwrap_or_default()
}

/// 读取配置；文件不存在视为默认配置，读不出或格式损坏则报错，不当作没配置过。
pub fn read_config(config_dir: &Path) -> Result<StorageConfig, String> {
    let raw = match std::fs::read_to_string(config_path(config_dir)) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(StorageConfig::default()),
        Err(e) => return Err(e.to_string()),
    };
    serde_json::from_str(raw.trim_start_matches('\u{feff}')).map_err(|e| format!("内容格式错误：{e}"))
}

/// 打开数据库前的检查：配置损坏或自定义数据目录不可用时返回给用户看的说明，
/// 避免静默改用空目录，让人误以为数据丢失。
pub fn startup_problem(config_dir: &Path, resolved: &ResolvedDataDir) -> Option<String> {
    if resolved.from_env {
        return None;
    }
    let cfg_file = display_path(&config_path(config_dir));
    if let Err(e) = read_config(config_dir) {
        return Some(format!(
            "数据目录配置文件已损坏，为避免误用空数据，Miaomo 没有继续启动。\n\n配置文件：{cfg_file}\n原因：{e}\n\n你的数据没有被改动。请修正该文件；如果从未更改过数据目录，可删除它后重新打开。"
        ));
    }
    let dir = resolved.configured_dir.as_deref()?;
    if has_any_db(dir) {
        return None;
    }
    Some(format!(
        "在设置的数据目录中找不到数据库，为避免生成空数据，Miaomo 没有继续启动。\n\n数据目录：{}\n\n如果它在移动硬盘或网络盘上，请先连接再打开。如需改回默认目录，可删除配置文件：{cfg_file}",
        display_path(dir)
    ))
}

pub fn save_config(config_dir: &Path, cfg: &StorageConfig) -> Result<(), String> {
    std::fs::create_dir_all(config_dir).map_err(|e| format!("创建配置目录失败：{e}"))?;
    let p = config_path(config_dir);
    let tmp = config_dir.join(format!("{CONFIG_FILE}.tmp.{}", devpulse_core::ids::new_id()));
    let body = serde_json::to_string_pretty(cfg).map_err(|e| format!("序列化配置失败：{e}"))?;
    std::fs::write(&tmp, body).map_err(|e| format!("写入配置失败：{e}"))?;
    if p.exists() {
        let _ = std::fs::remove_file(&p);
    }
    std::fs::rename(&tmp, &p).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("保存数据目录配置失败：{e}")
    })
}

/// 解析启动时生效的数据目录：环境变量 `MIAOMO_DATA_DIR` / `DEVPULSE_DATA_DIR` > `storage.json` >
/// 旧版 DevPulse 配置/数据目录自动承接 > 应用默认目录。
pub fn resolve_data_dir(config_dir: &Path, default_dir: &Path) -> ResolvedDataDir {
    let legacy_cfg = legacy_sibling_dir(config_dir);
    let legacy_def = legacy_sibling_dir(default_dir);
    resolve_data_dir_with_legacy(
        config_dir,
        default_dir,
        legacy_cfg.as_deref(),
        legacy_def.as_deref(),
    )
}

/// 可显式传入旧版 DevPulse 配置与默认目录的数据目录解析（便于单测完整验证升级承接路径）。
pub fn resolve_data_dir_with_legacy(
    config_dir: &Path,
    default_dir: &Path,
    legacy_config_dir: Option<&Path>,
    legacy_default_dir: Option<&Path>,
) -> ResolvedDataDir {
    let default_clean = clean_path(default_dir);
    if let Some(env_val) = data_dir_from_env() {
        let cfg = load_config(config_dir);
        let configured_dir = cfg
            .data_dir
            .as_deref()
            .map(strip_verbatim_prefix)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        return ResolvedDataDir {
            active_dir: clean_path(&env_val),
            default_dir: default_clean,
            configured_dir,
            from_env: true,
            migrated_from_legacy: false,
        };
    }

    let mut migrated_from_legacy = false;
    // 首次从 DevPulse 升级到 Miaomo：新目录尚未初始化且无新 storage.json 时，无损承接旧配置与旧数据目录
    if !config_path(config_dir).exists() && !has_any_db(&default_clean) {
        let legacy_cfg_file = legacy_config_dir.map(config_path);
        let legacy_default_clean = legacy_default_dir.map(clean_path);
        let has_legacy_cfg = legacy_cfg_file.as_ref().is_some_and(|p| p.is_file());
        let has_legacy_db = legacy_default_clean.as_deref().is_some_and(has_any_db);
        if has_legacy_cfg {
            if let Some(lcfg_dir) = legacy_config_dir
                && let Ok(mut inherited) = read_config(lcfg_dir)
            {
                if inherited.data_dir.as_deref().map(str::trim).unwrap_or("").is_empty()
                    && has_legacy_db
                    && let Some(ref ldef) = legacy_default_clean
                {
                    inherited.data_dir = Some(ldef.to_string_lossy().into_owned());
                }
                if inherited.data_dir.is_some()
                    || inherited.exec_dir.is_some()
                    || !inherited.exec_history.is_empty()
                {
                    let _ = save_config(config_dir, &inherited);
                    migrated_from_legacy = true;
                }
            }
        } else if has_legacy_db
            && let Some(ref ldef) = legacy_default_clean
        {
            let inherited = StorageConfig {
                data_dir: Some(ldef.to_string_lossy().into_owned()),
                ..StorageConfig::default()
            };
            let _ = save_config(config_dir, &inherited);
            migrated_from_legacy = true;
        }
    }

    let cfg = load_config(config_dir);
    let configured_dir = cfg
        .data_dir
        .as_deref()
        .map(strip_verbatim_prefix)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let active_dir = configured_dir.clone().unwrap_or_else(|| default_clean.clone());
    ResolvedDataDir {
        active_dir,
        default_dir: default_clean,
        configured_dir,
        from_env: false,
        migrated_from_legacy,
    }
}

/// 读取执行区配置；数据目录由环境变量指定时不沿用，保证隔离实例互不影响。
pub fn resolve_exec_dirs(config_dir: &Path, from_env: bool) -> ExecDirs {
    if from_env {
        return ExecDirs::default();
    }
    let cfg = load_config(config_dir);
    let clean = |s: &String| Some(strip_verbatim_prefix(s)).filter(|s| !s.is_empty()).map(PathBuf::from);
    ExecDirs {
        current: cfg.exec_dir.as_ref().and_then(clean),
        history: cfg.exec_history.iter().filter_map(clean).collect(),
    }
}

fn read_exec_owner_file(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    Some(v.get("owner")?.as_str()?.to_string())
}

/// 该执行区是否由指定本地库管理；标记缺失或任一新/旧标记属于别的库时返回 false。
pub fn exec_dir_owned_by(dir: &Path, device_id: &str) -> bool {
    let cur = read_exec_owner_file(&dir.join(EXEC_MARKER));
    let leg = read_exec_owner_file(&dir.join(LEGACY_EXEC_MARKER));
    match (cur.as_deref(), leg.as_deref()) {
        (Some(a), Some(b)) => a == device_id && b == device_id,
        (Some(a), None) | (None, Some(a)) => a == device_id,
        (None, None) => false,
    }
}

fn exec_dir_owner(dir: &Path) -> Option<String> {
    read_exec_owner_file(&dir.join(EXEC_MARKER))
        .or_else(|| read_exec_owner_file(&dir.join(LEGACY_EXEC_MARKER)))
}

fn paths_overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn canon_or_self(p: &Path) -> PathBuf {
    clean_path(&p.canonicalize().unwrap_or_else(|_| p.to_path_buf()))
}

/// 更换执行区目录：只影响新任务，不搬动任何存量文件。`target` 为空表示恢复跟随数据目录。
pub fn set_exec_dir(
    config_dir: &Path,
    data_dir: &Path,
    from_env: bool,
    device_id: &str,
    target: Option<&Path>,
) -> Result<ExecDirs, String> {
    if from_env {
        return Err("当前通过环境变量 MIAOMO_DATA_DIR / DEVPULSE_DATA_DIR 指定数据目录，请先取消该环境变量后再修改执行区目录".into());
    }
    let data_canon = canon_or_self(data_dir);
    let next = match target {
        None => None,
        Some(t) => {
            if !t.is_absolute() {
                return Err("执行区目录必须是绝对路径".into());
            }
            if canon_or_self(t) == data_canon {
                None
            } else {
                // 先按最近的已存在上级检查，避免校验不通过时留下空目录
                let existing = t.ancestors().find(|p| p.exists()).map(canon_or_self).unwrap_or_default();
                if existing.ancestors().any(|p| p.join(".git").exists()) {
                    return Err("执行区目录不能放在代码仓库里，请选择仓库以外的目录".into());
                }
                let rest = t.strip_prefix(t.ancestors().find(|p| p.exists()).unwrap_or(t)).unwrap_or(Path::new(""));
                if paths_overlap(&existing.join(rest), &data_canon) {
                    return Err("执行区目录不能与数据目录互相包含，请选择单独的目录".into());
                }
                ensure_writable(t)?;
                let dir = canon_or_self(t);
                match exec_dir_owner(&dir) {
                    Some(owner) if owner != device_id => {
                        return Err("该目录正被另一份 Miaomo 数据使用，请换一个目录".into());
                    }
                    Some(_) => {}
                    None => std::fs::write(dir.join(EXEC_MARKER), serde_json::json!({ "owner": device_id }).to_string())
                        .map_err(|e| format!("写入执行区标记失败：{e}"))?,
                }
                Some(dir)
            }
        }
    };
    let mut cfg = load_config(config_dir);
    let next_str = next.as_ref().map(|p| p.to_string_lossy().into_owned());
    if let Some(prev) = cfg.exec_dir.take()
        && !cfg.exec_history.contains(&prev)
    {
        cfg.exec_history.push(prev);
    }
    cfg.exec_history.retain(|p| Some(p) != next_str.as_ref());
    cfg.exec_dir = next_str;
    save_config(config_dir, &cfg)?;
    Ok(resolve_exec_dirs(config_dir, false))
}

/// 是否全新安装：没有配置文件，默认目录里也没有数据库。须在打开数据库之前判断。
pub fn is_fresh_install(config_dir: &Path, data_dir: &Path, from_env: bool) -> bool {
    !from_env && !config_path(config_dir).exists() && !has_any_db(data_dir)
}

fn exec_usage(dir: &Path) -> ExecRootUsage {
    let mut u = ExecRootUsage { dir: display_path(dir), available: dir.is_dir(), ..Default::default() };
    for d in EXEC_DIRS {
        let (files, bytes) = dir_size(&dir.join(d));
        u.files += files;
        u.bytes += bytes;
        if *d == "worktrees" {
            u.worktrees_bytes = bytes;
        }
    }
    u
}

pub fn inspect_usage(data_dir: &Path) -> DataDirUsage {
    let mut u = DataDirUsage::default();
    for f in KNOWN_DB_FILES {
        let p = data_dir.join(f);
        if let Ok(m) = std::fs::metadata(&p)
            && m.is_file()
        {
            u.db_bytes += m.len();
            u.total_bytes += m.len();
            u.total_files += 1;
        }
    }
    for f in KNOWN_VAULT_FILES {
        let p = data_dir.join(f);
        if let Ok(m) = std::fs::metadata(&p)
            && m.is_file()
        {
            u.other_bytes += m.len();
            u.total_bytes += m.len();
            u.total_files += 1;
        }
    }
    for d in KNOWN_DIRS {
        let p = data_dir.join(d);
        if p.is_dir() {
            let (files, bytes) = dir_size(&p);
            u.total_files += files;
            u.total_bytes += bytes;
            match *d {
                "worktrees" => u.worktrees_bytes += bytes,
                "attachments" => u.attachments_bytes += bytes,
                _ => u.other_bytes += bytes,
            }
        }
    }
    u
}

pub(crate) fn dir_size(dir: &Path) -> (usize, u64) {
    let mut files = 0usize;
    let mut bytes = 0u64;
    let Ok(rd) = std::fs::read_dir(devpulse_core::store::prepare_long_fs_path(dir)) else { return (0, 0) };
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            let (f, b) = dir_size(&e.path());
            files += f;
            bytes += b;
        } else if ft.is_file()
            && let Ok(m) = e.metadata()
        {
            files += 1;
            bytes += m.len();
        }
    }
    (files, bytes)
}

pub fn storage_info(config_dir: &Path, default_dir: &Path, active_dir: &Path, from_env: bool) -> StorageInfo {
    let cfg = load_config(config_dir);
    let exec = resolve_exec_dirs(config_dir, from_env);
    let usage = inspect_usage(active_dir);
    let in_data = exec_usage(active_dir);
    let (data_only_bytes, data_only_files) =
        (usage.total_bytes.saturating_sub(in_data.bytes), usage.total_files.saturating_sub(in_data.files));
    let exec_dir = exec.current.clone().unwrap_or_else(|| clean_path(active_dir));
    let mut exec_roots = vec![ExecRootUsage {
        current: true,
        ..if exec.current.is_some() { exec_usage(&exec_dir) } else { in_data.clone() }
    }];
    if exec.current.is_some() && in_data.bytes > 0 {
        exec_roots.push(in_data);
    }
    exec_roots.extend(exec.history.iter().map(|p| exec_usage(p)).filter(|r| r.bytes > 0 || !r.available));
    let data_dir_str = strip_verbatim_prefix(&active_dir.to_string_lossy());
    let on_c_drive = is_windows_c_drive_path(&data_dir_str);
    StorageInfo {
        data_dir: data_dir_str,
        default_dir: strip_verbatim_prefix(&default_dir.to_string_lossy()),
        configured_dir: cfg.data_dir.map(|s| strip_verbatim_prefix(&s)).filter(|s| !s.is_empty()),
        from_env,
        on_c_drive,
        should_prompt_location: !from_env && on_c_drive,
        suggested_dir: if on_c_drive { suggested_non_c_dir() } else { None },
        usage,
        data_only_bytes,
        data_only_files,
        suggested_exec_dir: if is_windows_c_drive_path(&exec_dir.to_string_lossy()) { suggested_exec_dir() } else { None },
        exec_dir: display_path(&exec_dir),
        exec_configured: exec.current.is_some(),
        exec_roots,
        legacy_data_dir: is_legacy_app_dir(active_dir),
    }
}

fn ensure_writable(dir: &Path) -> Result<(), String> {
    let prepared = devpulse_core::store::prepare_long_fs_path(dir);
    std::fs::create_dir_all(&prepared).map_err(|e| format!("无法创建目标目录 {}：{e}", dir.display()))?;
    let probe = prepared.join(format!(".miaomo-probe-{}", devpulse_core::ids::new_id()));
    std::fs::write(&probe, b"ok").map_err(|e| format!("目标目录不可写 {}：{e}", dir.display()))?;
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

fn copy_file_checked(src: &Path, dst: &Path, private_0600: bool) -> Result<u64, String> {
    let src_p = devpulse_core::store::prepare_long_fs_path(src);
    let dst_p = devpulse_core::store::prepare_long_fs_path(dst);
    if let Some(parent) = dst_p.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败 {}：{e}", parent.display()))?;
    }
    let bytes = std::fs::copy(&src_p, &dst_p).map_err(|e| format!("复制文件失败 {} -> {}：{e}", src.display(), dst.display()))?;
    if private_0600 {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dst_p, std::fs::Permissions::from_mode(0o600));
        }
    }
    Ok(bytes)
}

#[derive(Default)]
struct CopyStats {
    files: usize,
    symlinks: usize,
    bytes: u64,
    degraded_symlinks: usize,
    warnings: Vec<String>,
}

/// 复制整个目录（保留符号链接）。
pub(crate) fn copy_dir(src: &Path, dst: &Path) -> Result<(), String> {
    copy_tree(src, dst, false).map(|_| ())
}

fn copy_tree(src: &Path, dst: &Path, skip_inbox: bool) -> Result<CopyStats, String> {
    let src_p = devpulse_core::store::prepare_long_fs_path(src);
    let dst_p = devpulse_core::store::prepare_long_fs_path(dst);
    std::fs::create_dir_all(&dst_p).map_err(|e| format!("创建目录失败 {}：{e}", dst.display()))?;
    let mut stats = CopyStats::default();
    let rd = std::fs::read_dir(&src_p).map_err(|e| format!("读取目录失败 {}：{e}", src.display()))?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("遍历目录失败 {}：{e}", src.display()))?;
        let name = entry.file_name();
        if skip_inbox && name == "inbox" {
            continue;
        }
        let s = entry.path();
        let d = dst.join(&name);
        let ft = entry
            .file_type()
            .map_err(|e| format!("读取文件类型失败 {}：{e}", s.display()))?;
        if ft.is_symlink() {
            let target = std::fs::read_link(&s).map_err(|e| format!("读取符号链接失败 {}：{e}", s.display()))?;
            #[cfg(unix)]
            {
                if d.symlink_metadata().is_ok() {
                    let _ = std::fs::remove_file(&d);
                }
                std::os::unix::fs::symlink(&target, &d)
                    .map_err(|e| format!("创建符号链接失败 {} -> {}：{e}", d.display(), target.display()))?;
                stats.symlinks += 1;
            }
            #[cfg(windows)]
            {
                let link_res = if std::fs::metadata(&s).map(|m| m.is_dir()).unwrap_or(false) {
                    std::os::windows::fs::symlink_dir(&target, &d)
                } else {
                    std::os::windows::fs::symlink_file(&target, &d)
                };
                match link_res {
                    Ok(()) => {
                        stats.symlinks += 1;
                    }
                    Err(e) => {
                        // Windows 无符号链接权限时降级处理：文件则尝试复制目标，同时标记不可清理旧目录。
                        if std::fs::metadata(&s).map(|m| m.is_file()).unwrap_or(false) {
                            stats.bytes += copy_file_checked(&s, &d, false)?;
                            stats.files += 1;
                        }
                        stats.degraded_symlinks += 1;
                        stats.warnings.push(format!(
                            "符号链接 {} 无法原样重建（{e}），已保留旧目录不自动清理",
                            s.display()
                        ));
                    }
                }
            }
            #[cfg(not(any(unix, windows)))]
            {
                stats.degraded_symlinks += 1;
                stats.warnings.push(format!("平台不支持重建符号链接 {}，已保留旧目录", s.display()));
            }
        } else if ft.is_dir() {
            let sub = copy_tree(&s, &d, false)?;
            stats.files += sub.files;
            stats.symlinks += sub.symlinks;
            stats.bytes += sub.bytes;
            stats.degraded_symlinks += sub.degraded_symlinks;
            stats.warnings.extend(sub.warnings);
        } else if ft.is_file() {
            stats.bytes += copy_file_checked(&s, &d, false)?;
            stats.files += 1;
        } else {
            return Err(format!("迁移遇到不支持的特殊文件类型：{}", s.display()));
        }
    }
    Ok(stats)
}

/// 严格统计目录内普通文件与符号链接总数（禁止吞错），用于迁移后清单核验。
fn count_tree_strict(dir: &Path, skip_inbox: bool) -> Result<(usize, usize), String> {
    let mut files = 0usize;
    let mut symlinks = 0usize;
    let rd = std::fs::read_dir(devpulse_core::store::prepare_long_fs_path(dir))
        .map_err(|e| format!("校验读取目录失败 {}：{e}", dir.display()))?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("校验遍历目录失败 {}：{e}", dir.display()))?;
        if skip_inbox && entry.file_name() == "inbox" {
            continue;
        }
        let s = entry.path();
        let ft = entry
            .file_type()
            .map_err(|e| format!("校验读取文件类型失败 {}：{e}", s.display()))?;
        if ft.is_symlink() {
            symlinks += 1;
        } else if ft.is_dir() {
            let (f, l) = count_tree_strict(&s, false)?;
            files += f;
            symlinks += l;
        } else if ft.is_file() {
            files += 1;
        } else {
            return Err(format!("校验遇到不支持的特殊文件类型：{}", s.display()));
        }
    }
    Ok((files, symlinks))
}

/// 清理中途失败时本次新建的半成品数据库（及 wal/shm），保障用户可原地重试。
fn rollback_dst_db(dst_db: &Path) {
    let _ = std::fs::remove_file(dst_db);
    if let (Some(parent), Some(stem)) = (dst_db.parent(), dst_db.file_name().and_then(|n| n.to_str())) {
        let _ = std::fs::remove_file(parent.join(format!("{stem}-wal")));
        let _ = std::fs::remove_file(parent.join(format!("{stem}-shm")));
    }
}

/// 尝试修复迁移后的 git worktree 双向链接；失败不中断迁移，仅记警告。
fn repair_migrated_worktrees(worktrees_dir: &Path) -> (usize, Vec<String>) {
    let mut repaired = 0usize;
    let mut warnings = Vec::new();
    let Ok(rd) = std::fs::read_dir(devpulse_core::store::prepare_long_fs_path(worktrees_dir)) else { return (0, warnings) };
    for entry in rd.flatten() {
        let wt = clean_path(&entry.path());
        if !devpulse_core::store::prepare_long_fs_path(&wt).is_dir() {
            continue;
        }
        let dot_git = devpulse_core::store::prepare_long_fs_path(&wt.join(".git"));
        let Ok(text) = std::fs::read_to_string(&dot_git) else { continue };
        let Some(gitdir_raw) = text.lines().find_map(|l| l.trim().strip_prefix("gitdir:")) else { continue };
        let gitdir = PathBuf::from(gitdir_raw.trim());
        // <main_repo>/.git/worktrees/<name> -> <main_repo>
        let main_git = gitdir.parent().and_then(|p| p.parent());
        let main_repo = main_git.and_then(|p| p.parent());
        let Some(repo) = main_repo.filter(|r| r.is_dir()) else {
            warnings.push(format!("工作区 {} 对应的主仓库不存在，已跳过 git worktree repair", wt.display()));
            continue;
        };
        let wt_str = wt.to_string_lossy().into_owned();
        match git::run(repo, &["worktree", "repair", &wt_str]) {
            Ok(_) => repaired += 1,
            Err(e) => warnings.push(format!("修复工作区 {} 关联失败：{e}", wt.display())),
        }
    }
    (repaired, warnings)
}

/// 阶段 1：前置校验目标目录与迁移参数（无需持 `Store` 锁）。
pub fn plan_migration(
    config_dir: &Path,
    default_dir: &Path,
    old_dir: &Path,
    target_dir: &Path,
    from_env: bool,
    migrate_existing: bool,
) -> Result<MigrationPlan, String> {
    if from_env {
        return Err("当前通过环境变量 MIAOMO_DATA_DIR / DEVPULSE_DATA_DIR 指定数据目录，请先取消该环境变量后再在设置页修改".into());
    }
    let target_raw = target_dir.to_string_lossy();
    if target_raw.trim().is_empty() {
        return Err("请选择有效的数据目录".into());
    }
    if !target_dir.is_absolute() {
        return Err("数据目录必须是绝对路径".into());
    }
    ensure_writable(target_dir)?;

    let old_raw_canon = old_dir.canonicalize().unwrap_or_else(|_| old_dir.to_path_buf());
    let new_raw_canon = target_dir.canonicalize().unwrap_or_else(|_| target_dir.to_path_buf());
    let old_canon = clean_path(&old_raw_canon);
    let new_canon = clean_path(&new_raw_canon);
    if old_canon == new_canon {
        return Err("新目录与当前数据目录相同，无需迁移".into());
    }
    if new_canon.starts_with(&old_canon) || old_canon.starts_with(&new_canon) {
        return Err("新数据目录不能与当前数据目录互相包含".into());
    }

    let exec = resolve_exec_dirs(config_dir, from_env);
    if exec.current.iter().chain(&exec.history).any(|p| paths_overlap(&new_canon, &canon_or_self(p))) {
        return Err("新数据目录不能与执行区目录（含用过的旧位置）相同或互相包含".into());
    }

    let dst_db = if migrate_existing {
        new_canon.join(PRIMARY_DB_FILE)
    } else {
        resolve_db_path(&new_canon)
    };
    if migrate_existing && has_any_db(&new_canon) {
        return Err("目标目录已存在 miaomo.db 或 devpulse.db，请更换空目录，或取消勾选「迁移现有数据」以直接切换到该目录".into());
    }

    Ok(MigrationPlan {
        config_dir: config_dir.to_path_buf(),
        default_dir: default_dir.to_path_buf(),
        old_dir: old_dir.to_path_buf(),
        old_raw_canon,
        old_canon,
        new_canon,
        dst_db,
        migrate_existing,
    })
}

/// 复制阶段的统计，供切换阶段汇总。
pub struct MigrationCopy {
    started: std::time::SystemTime,
    stats: CopyStats,
}

/// 阶段 2：不持 `Store` 锁复制全部目录，耗时较长，期间应用照常读写旧目录。
pub fn copy_for_migration(plan: &MigrationPlan) -> Result<MigrationCopy, String> {
    let mut copy = MigrationCopy { started: std::time::SystemTime::now(), stats: CopyStats::default() };
    if !plan.migrate_existing {
        return Ok(copy);
    }
    for d in KNOWN_DIRS {
        let src = plan.old_canon.join(d);
        if !src.is_dir() {
            continue;
        }
        let dst = plan.new_canon.join(d);
        let st = copy_tree(&src, &dst, *d == "attachments")?;
        // 迁移期间没有任务运行，执行目录不会变，可以现在就核对
        if EXEC_DIRS.contains(d) && st.degraded_symlinks == 0 {
            verify_same_tree(d, &src, &dst, false)?;
        }
        copy.stats.files += st.files;
        copy.stats.symlinks += st.symlinks;
        copy.stats.bytes += st.bytes;
        copy.stats.degraded_symlinks += st.degraded_symlinks;
        copy.stats.warnings.extend(st.warnings);
    }
    Ok(copy)
}

fn verify_same_tree(name: &str, src: &Path, dst: &Path, skip_inbox: bool) -> Result<(), String> {
    let (expected, actual) = (count_tree_strict(src, skip_inbox)?, count_tree_strict(dst, false)?);
    if actual != expected {
        return Err(format!(
            "迁移目录 {name} 文件校验不一致（源 {} 文件/{} 软链，目标 {} 文件/{} 软链），已中止迁移",
            expected.0, expected.1, actual.0, actual.1
        ));
    }
    Ok(())
}

/// 把 `since` 之后源目录的增删改补到目标目录。
fn refresh_tree(src: &Path, dst: &Path, since: std::time::SystemTime, skip_inbox: bool) -> Result<(), String> {
    let fail = |p: &Path, e: std::io::Error| format!("同步最新改动失败 {}：{e}", p.display());
    std::fs::create_dir_all(dst).map_err(|e| fail(dst, e))?;
    let mut names = std::collections::HashSet::new();
    for entry in std::fs::read_dir(src).map_err(|e| fail(src, e))? {
        let entry = entry.map_err(|e| fail(src, e))?;
        let name = entry.file_name();
        if skip_inbox && name == "inbox" {
            continue;
        }
        let (s, d) = (entry.path(), dst.join(&name));
        names.insert(name);
        let meta = std::fs::symlink_metadata(&s).map_err(|e| fail(&s, e))?;
        if meta.is_dir() {
            if d.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
                std::fs::remove_file(&d).map_err(|e| fail(&d, e))?;
            }
            refresh_tree(&s, &d, since, false)?;
        } else if meta.is_file() {
            let same = std::fs::symlink_metadata(&d).is_ok_and(|m| m.is_file() && m.len() == meta.len())
                && meta.modified().is_ok_and(|t| t < since);
            if !same {
                if d.is_dir() {
                    std::fs::remove_dir_all(&d).map_err(|e| fail(&d, e))?;
                }
                copy_file_checked(&s, &d, false)?;
            }
        }
    }
    for entry in std::fs::read_dir(dst).map_err(|e| fail(dst, e))?.flatten() {
        if !names.contains(&entry.file_name()) {
            let p = entry.path();
            let r = if entry.file_type().is_ok_and(|t| t.is_dir()) { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
            r.map_err(|e| fail(&p, e))?;
        }
    }
    Ok(())
}

/// 阶段 3：调用方全程持有旧 `Store` 锁并在返回后立即替换，期间不会有写入落到旧库。
/// 备份数据库、补齐复制期间的改动、核验并改写新库与启动配置；
/// 任一步失败都会清除本次新建的 `dst_db`，旧目录保持可用。
pub fn finish_migration(store: &Store, plan: &MigrationPlan, copy: MigrationCopy) -> Result<(Store, MigrationReport), String> {
    let run = || -> Result<(Store, MigrationReport), String> {
        let CopyStats { files, symlinks, mut bytes, degraded_symlinks, mut warnings } = copy.stats;
        let mut copied_files = files + symlinks;
        let mut rewritten_sessions = 0usize;
        let mut repaired_worktrees = 0usize;

        if plan.migrate_existing {
            store.backup_to(&plan.dst_db).map_err(|e| format!("备份本地数据库到新目录失败：{e}"))?;
            bytes += std::fs::metadata(&plan.dst_db).map(|m| m.len()).unwrap_or(0);
            copied_files += 1;

            // 加密凭据保险箱（Unix 强制 0600 权限）
            for f in KNOWN_VAULT_FILES {
                let src = plan.old_canon.join(f);
                if src.is_file() {
                    bytes += copy_file_checked(&src, &plan.new_canon.join(f), true)?;
                    copied_files += 1;
                }
            }

            // 文件时间精度最粗为 2 秒，多留一点余量
            let since = copy.started - std::time::Duration::from_secs(3);
            for d in KNOWN_DIRS.iter().filter(|d| !EXEC_DIRS.contains(d)) {
                let (src, dst) = (plan.old_canon.join(d), plan.new_canon.join(d));
                if src.is_dir() {
                    let skip_inbox = *d == "attachments";
                    refresh_tree(&src, &dst, since, skip_inbox)?;
                    if degraded_symlinks == 0 {
                        verify_same_tree(d, &src, &dst, skip_inbox)?;
                    }
                }
            }
        }

        // 4. 打开并校验目标库
        let mut new_store = Store::open(&plan.dst_db).map_err(|e| format!("打开目标目录数据库失败：{e}"))?;
        new_store
            .verify_integrity()
            .map_err(|e| format!("目标目录数据库校验失败：{e}"))?;

        if plan.migrate_existing {
            rewritten_sessions = new_store
                .rewrite_data_dir_paths(&plan.old_canon, &plan.new_canon)
                .map_err(|e| format!("更新迁移后的工作区路径失败：{e}"))?;
            // 同时兼容非 canonicalize 或带 Windows \\?\ 前缀保存的旧路径
            for alt in [plan.old_dir.as_path(), plan.old_raw_canon.as_path()] {
                if alt != plan.old_canon {
                    rewritten_sessions += new_store
                        .rewrite_data_dir_paths(alt, &plan.new_canon)
                        .map_err(|e| format!("更新迁移后的工作区路径失败：{e}"))?;
                }
            }
            let wt_dir = plan.new_canon.join("worktrees");
            if wt_dir.is_dir() {
                let (rep, w) = repair_migrated_worktrees(&wt_dir);
                repaired_worktrees = rep;
                warnings.extend(w);
            }
        }

        // 5. 持久化启动引导配置（切回默认目录时清空配置项；路径已去除 Windows \\?\ 前缀）
        let def_canon = clean_path(&plan.default_dir.canonicalize().unwrap_or_else(|_| plan.default_dir.clone()));
        let next_cfg = StorageConfig {
            data_dir: (plan.new_canon != def_canon).then(|| plan.new_canon.to_string_lossy().into_owned()),
            ..load_config(&plan.config_dir)
        };
        save_config(&plan.config_dir, &next_cfg)?;

        Ok((
            new_store,
            MigrationReport {
                old_dir: plan.old_canon.to_string_lossy().into_owned(),
                new_dir: plan.new_canon.to_string_lossy().into_owned(),
                migrated: plan.migrate_existing,
                cleaned_old: false,
                can_cleanup_old: degraded_symlinks == 0,
                copied_files,
                copied_bytes: bytes,
                rewritten_sessions,
                repaired_worktrees,
                warnings,
            },
        ))
    };

    match run() {
        Ok(res) => Ok(res),
        Err(e) => {
            if plan.migrate_existing {
                rollback_dst_db(&plan.dst_db);
            }
            Err(e)
        }
    }
}

/// 准备迁移或切换数据目录：
/// - 在不破坏旧目录的前提下，生成并校验新目录的 `Store` 与文件副本；
/// - 持久化 `storage.json`；
/// - 返回已打开并校验通过的新 `Store` 与迁移报告（调用方随后再热切换内存句柄并按需调用 `cleanup_old_artifacts`）。
pub fn prepare_migration(
    store: &Store,
    config_dir: &Path,
    default_dir: &Path,
    old_dir: &Path,
    target_dir: &Path,
    from_env: bool,
    migrate_existing: bool,
) -> Result<(Store, MigrationReport), String> {
    let plan = plan_migration(config_dir, default_dir, old_dir, target_dir, from_env, migrate_existing)?;
    let copy = copy_for_migration(&plan)?;
    finish_migration(store, &plan, copy)
}

/// 仅清理旧目录中由 DevPulse 管理的已知文件与目录（必须在旧 SQLite 连接已关闭/切换后调用）。
pub fn cleanup_old_artifacts(old_dir: &Path) -> Vec<String> {
    let mut warnings = Vec::new();
    for f in KNOWN_DB_FILES.iter().chain(KNOWN_VAULT_FILES.iter()) {
        let p = old_dir.join(f);
        if p.exists()
            && let Err(e) = std::fs::remove_file(&p)
        {
            warnings.push(format!("未能删除旧文件 {}：{e}", p.display()));
        }
    }
    for d in KNOWN_DIRS {
        let p = old_dir.join(d);
        if p.is_dir()
            && let Err(e) = std::fs::remove_dir_all(&p)
        {
            warnings.push(format!("未能删除旧目录 {}：{e}", p.display()));
        }
    }
    // 运行日志不随迁移复制，清理时一并删除；目录里若有其他文件则保留目录
    let logs = old_dir.join("logs");
    for f in ["diagnostics.log", "diagnostics.log.1"] {
        let _ = std::fs::remove_file(logs.join(f));
    }
    let _ = std::fs::remove_dir(&logs);
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_core::model::{ItemKind, NewTask};
    use serde_json::json;

    #[test]
    fn writes_during_copy_reach_the_new_directory() {
        let root = std::env::temp_dir().join(format!("dp-mig-live-{}", devpulse_core::ids::new_id()));
        let (cfg, old, new) = (root.join("cfg"), root.join("old"), root.join("new"));
        for d in ["attachments/t", "hub-kb", "worktrees/w", "team-replicas/x"] {
            std::fs::create_dir_all(old.join(d)).unwrap();
        }
        std::fs::create_dir_all(&cfg).unwrap();
        for f in ["attachments/t/keep", "attachments/t/gone", "hub-kb/doc", "worktrees/w/a", "team-replicas/x/replica.db"] {
            std::fs::write(old.join(f), "v1").unwrap();
        }
        std::fs::write(old.join(".feishu-vault.enc"), "v1").unwrap();
        let mut store = Store::open(old.join("devpulse.db")).unwrap();
        let plan = plan_migration(&cfg, &old, &old, &new, false, true).unwrap();
        let copy = copy_for_migration(&plan).unwrap();

        // 复制期间后台继续写入
        store.meta_set("late", Some("1")).unwrap();
        std::fs::write(old.join("attachments/t/late"), "新增").unwrap();
        std::fs::write(old.join("hub-kb/doc"), "v2").unwrap();
        std::fs::write(old.join(".feishu-vault.enc"), "v2").unwrap();
        std::fs::remove_file(old.join("attachments/t/gone")).unwrap();

        let (moved, report) = finish_migration(&store, &plan, copy).unwrap();
        assert!(report.can_cleanup_old);
        assert_eq!(moved.meta_get("late").unwrap().as_deref(), Some("1"));
        let read = |f: &str| std::fs::read_to_string(new.join(f)).unwrap();
        assert_eq!((read("hub-kb/doc"), read(".feishu-vault.enc"), read("attachments/t/late")), ("v2".into(), "v2".into(), "新增".into()));
        assert_eq!(read("team-replicas/x/replica.db"), "v1");
        assert!(!new.join("attachments/t/gone").exists());
        drop((store, moved));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn startup_reports_broken_config_and_missing_custom_dir() {
        let root = std::env::temp_dir().join(format!("dp-startup-{}", devpulse_core::ids::new_id()));
        let (cfg, def, custom) = (root.join("cfg"), root.join("def"), root.join("custom"));
        std::fs::create_dir_all(&cfg).unwrap();
        let problem = || startup_problem(&cfg, &resolve_data_dir(&cfg, &def));
        assert!(problem().is_none(), "从未配置过时正常启动");

        std::fs::write(config_path(&cfg), "{\"data_dir\": ").unwrap();
        assert!(problem().unwrap().contains("配置文件已损坏"));

        let body = json!({"data_dir": custom.to_string_lossy()}).to_string();
        std::fs::write(config_path(&cfg), format!("\u{feff}{body}")).unwrap();
        assert!(problem().unwrap().contains("找不到数据库"), "外置盘未连接");
        drop(Store::open(custom.join("devpulse.db")).unwrap());
        assert!(problem().is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn strips_windows_extended_path_prefixes() {
        assert_eq!(strip_verbatim_prefix(r"\\?\D:\DevPulseData"), r"D:\DevPulseData");
        assert_eq!(strip_verbatim_prefix(r"\\?\c:\Users\alice\AppData"), r"c:\Users\alice\AppData");
        assert_eq!(strip_verbatim_prefix("//?/D:/DevPulseData"), "D:/DevPulseData");
        assert_eq!(strip_verbatim_prefix(r"\\?\UNC\fileserver\share\DevPulse"), r"\\fileserver\share\DevPulse");
        assert_eq!(strip_verbatim_prefix(r"\\?\unc\srv\dir"), r"\\srv\dir");
        assert_eq!(strip_verbatim_prefix("//?/UNC/srv/dir"), "//srv/dir");
        assert_eq!(strip_verbatim_prefix(r"D:\DevPulseData"), r"D:\DevPulseData");
        assert_eq!(strip_verbatim_prefix("/Users/alice/devpulse"), "/Users/alice/devpulse");
        // 非盘符 / 非 UNC 的设备路径保持原样
        assert_eq!(strip_verbatim_prefix(r"\\?\Volume{1234}\"), r"\\?\Volume{1234}\");
    }

    #[test]
    fn resolve_and_storage_info_strip_legacy_verbatim_prefix() {
        let base = std::env::temp_dir().join(format!("dp-verb-{}", devpulse_core::ids::new_id()));
        let cfg_dir = base.join("config");
        save_config(&cfg_dir, &StorageConfig { data_dir: Some(r"\\?\D:\DevPulseData".into()), ..Default::default() }).unwrap();

        let resolved = resolve_data_dir(&cfg_dir, Path::new(r"\\?\C:\Users\a\AppData\Roaming\dp"));
        assert_eq!(resolved.active_dir, PathBuf::from(r"D:\DevPulseData"));
        assert_eq!(resolved.default_dir, PathBuf::from(r"C:\Users\a\AppData\Roaming\dp"));
        assert_eq!(resolved.configured_dir, Some(PathBuf::from(r"D:\DevPulseData")));

        let info = storage_info(&cfg_dir, Path::new(r"\\?\C:\Users\a\AppData\Roaming\dp"), Path::new(r"\\?\D:\DevPulseData"), false);
        assert_eq!(info.data_dir, r"D:\DevPulseData");
        assert_eq!(info.default_dir, r"C:\Users\a\AppData\Roaming\dp");
        assert_eq!(info.configured_dir.as_deref(), Some(r"D:\DevPulseData"));
        assert!(!info.on_c_drive);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn detects_windows_c_drive_variants() {
        assert!(is_windows_c_drive_path(r"C:\Users\alice\AppData\Roaming\dev.devpulse.workbench"));
        assert!(is_windows_c_drive_path("c:/DevPulse"));
        assert!(is_windows_c_drive_path(r"\\?\C:\Users\alice\data"));
        assert!(is_windows_c_drive_path("C:"));
        assert!(!is_windows_c_drive_path(r"D:\DevPulseData"));
        assert!(!is_windows_c_drive_path("/Users/alice/Library/Application Support/devpulse"));
        assert!(!is_windows_c_drive_path("C_drive/data"));
    }

    #[test]
    fn migrates_db_files_vault_rewrites_paths_and_cleans_safely() {
        let base = std::env::temp_dir().join(format!("dp-mig-{}", devpulse_core::ids::new_id()));
        let cfg_dir = base.join("config");
        let old_dir = base.join("old-data");
        let new_dir = base.join("new-data");
        std::fs::create_dir_all(&old_dir).unwrap();
        let old_canon = old_dir.canonicalize().unwrap();

        let mut store = Store::open(old_canon.join("devpulse.db")).unwrap();
        let detail = store.create_task(&NewTask { scratch: true, title: Some("迁移测试".into()), ..Default::default() }).unwrap();
        let scratch_cwd = old_canon.join("scratch").join(&detail.task.id);
        std::fs::create_dir_all(&scratch_cwd).unwrap();
        std::fs::write(scratch_cwd.join("hello.txt"), "world").unwrap();
        store.set_session_workspace(&detail.sessions[0].id, &scratch_cwd.to_string_lossy(), None, None).unwrap();

        let att_path = old_canon.join("attachments").join(&detail.task.id).join("a.png");
        std::fs::create_dir_all(att_path.parent().unwrap()).unwrap();
        std::fs::write(&att_path, b"png").unwrap();
        let turn = store.start_turn(&detail.sessions[0].id, devpulse_core::model::TurnIntent::Start, "hi").unwrap();
        store
            .append_item(
                &turn.id,
                ItemKind::Notice,
                None,
                &json!({"type": "attachments", "files": [{"name": "a.png", "path": att_path.to_string_lossy(), "kind": "image", "size": 3}]}),
            )
            .unwrap();

        // 模拟飞书保险箱与一个无关用户文件（清理时不得误删无关文件）
        std::fs::write(old_canon.join(".feishu-vault.enc"), "cipher").unwrap();
        std::fs::write(old_canon.join("keep-unrelated.txt"), "stay").unwrap();

        // 嵌套目录必须拒绝
        assert!(prepare_migration(&store, &cfg_dir, &old_canon, &old_canon, &old_canon.join("sub"), false, true).is_err());

        // 正式迁移
        let (new_store, report) = prepare_migration(&store, &cfg_dir, &old_canon, &old_canon, &new_dir, false, true).unwrap();
        assert!(report.migrated);
        assert!(report.copied_files >= 4);
        assert_eq!(report.rewritten_sessions, 1);

        let new_canon = clean_path(&new_dir.canonicalize().unwrap());
        assert_eq!(std::fs::read_to_string(new_canon.join("scratch").join(&detail.task.id).join("hello.txt")).unwrap(), "world");
        assert_eq!(std::fs::read(new_canon.join("attachments").join(&detail.task.id).join("a.png")).unwrap(), b"png");
        assert_eq!(std::fs::read_to_string(new_canon.join(".feishu-vault.enc")).unwrap(), "cipher");

        let migrated_detail = new_store.task_detail(&detail.task.id).unwrap();
        let expected_cwd = new_canon.join("scratch").join(&detail.task.id);
        assert_eq!(migrated_detail.sessions[0].cwd.as_deref().map(Path::new), Some(expected_cwd.as_path()));
        let att_item = migrated_detail.items.iter().find(|i| i.payload["type"] == "attachments").unwrap();
        let migrated_att = att_item.payload["files"][0]["path"].as_str().unwrap();
        assert_eq!(Path::new(migrated_att), new_canon.join("attachments").join(&detail.task.id).join("a.png"));

        // 配置已持久化
        let loaded = load_config(&cfg_dir);
        assert_eq!(loaded.data_dir.as_deref().map(Path::new), Some(new_canon.as_path()));

        // 关闭旧库后再清理旧目录：只清 DevPulse 产物，保留无关文件
        drop(store);
        let warns = cleanup_old_artifacts(&old_canon);
        assert!(warns.is_empty(), "{warns:?}");
        assert!(!old_canon.join("devpulse.db").exists());
        assert!(!old_canon.join("scratch").exists());
        assert!(old_canon.join("keep-unrelated.txt").is_file());

        drop(new_store);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn exec_dir_applies_to_new_tasks_and_keeps_old_files_in_place() {
        let base = std::env::temp_dir().join(format!("dp-exec-{}", devpulse_core::ids::new_id()));
        let (cfg, data) = (base.join("config"), base.join("data"));
        std::fs::create_dir_all(data.join("worktrees/old")).unwrap();
        std::fs::write(data.join("worktrees/old/a.txt"), "12345").unwrap();
        std::fs::write(data.join("devpulse.db"), "db").unwrap();
        assert!(!is_fresh_install(&cfg, &data, false));
        assert!(is_fresh_install(&cfg, &base.join("none"), false) && !is_fresh_install(&cfg, &base.join("none"), true));

        // 未单独指定时跟随数据目录
        let info = storage_info(&cfg, &data, &data, false);
        assert!(!info.exec_configured);
        assert_eq!((info.exec_roots.len(), info.exec_roots[0].bytes, info.data_only_bytes), (1, 5, 2));

        let first = base.join("work-1");
        let dirs = set_exec_dir(&cfg, &data, false, "dev-a", Some(&first)).unwrap();
        let first = canon_or_self(&first);
        assert_eq!(dirs.current.as_deref(), Some(first.as_path()));
        assert!(exec_dir_owned_by(&first, "dev-a") && !exec_dir_owned_by(&first, "dev-b"));
        assert!(data.join("worktrees/old/a.txt").is_file(), "存量文件不搬动");
        let info = storage_info(&cfg, &data, &data, false);
        assert!(info.exec_configured && info.exec_roots[0].current && info.exec_roots[0].bytes == 0);
        assert_eq!((info.exec_roots[1].current, info.exec_roots[1].bytes), (false, 5));

        // 再次更换：旧位置进入历史；换回来则从历史移除
        let second = set_exec_dir(&cfg, &data, false, "dev-a", Some(&base.join("work-2"))).unwrap();
        assert_eq!(second.history, vec![first.clone()]);
        let back = set_exec_dir(&cfg, &data, false, "dev-a", Some(&first)).unwrap();
        assert!(!back.history.contains(&first) && back.history.len() == 1);

        // 不合适的位置直接拒绝，且不留下空目录
        std::fs::create_dir_all(base.join("repo/.git")).unwrap();
        for bad in [data.join("inner"), base.clone(), base.join("repo/sub"), PathBuf::from("relative")] {
            assert!(set_exec_dir(&cfg, &data, false, "dev-a", Some(&bad)).is_err(), "{}", bad.display());
        }
        assert!(!data.join("inner").exists() && !base.join("repo/sub").exists());
        assert!(set_exec_dir(&cfg, &data, false, "dev-b", Some(&first)).is_err(), "已被另一份数据使用");
        assert!(set_exec_dir(&cfg, &data, true, "dev-a", None).is_err());
        assert_eq!(resolve_exec_dirs(&cfg, true), ExecDirs::default());

        // 数据目录迁移不能落进执行区，也不会丢掉执行区配置
        assert!(plan_migration(&cfg, &data, &data, &first, false, true).is_err());
        let reset = set_exec_dir(&cfg, &data, false, "dev-a", Some(&data)).unwrap();
        assert!(reset.current.is_none() && reset.history.contains(&first));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn migration_preserves_symlinks_and_rolls_back_db_on_failure() {
        use std::os::unix::fs::PermissionsExt;

        let base = std::env::temp_dir().join(format!("dp-mig-sym-{}", devpulse_core::ids::new_id()));
        let cfg_dir = base.join("config");
        let old_dir = base.join("old");
        let new_dir = base.join("new");
        std::fs::create_dir_all(&old_dir).unwrap();
        let old_canon = old_dir.canonicalize().unwrap();

        let store = Store::open(old_canon.join("devpulse.db")).unwrap();
        let scratch = old_canon.join("scratch").join("t1");
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("real.txt"), "hello").unwrap();
        std::os::unix::fs::symlink("real.txt", scratch.join("link.txt")).unwrap();

        // 1. 制造一个不可读子目录触发拷贝报错，验证不吞错且自动清理半成品 devpulse.db，允许原地重试
        let blocked = scratch.join("blocked");
        std::fs::create_dir_all(&blocked).unwrap();
        std::fs::write(blocked.join("x"), "1").unwrap();
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o000)).unwrap();

        let err = prepare_migration(&store, &cfg_dir, &old_canon, &old_canon, &new_dir, false, true);
        assert!(err.is_err(), "不可读子目录必须中断迁移");
        assert!(!new_dir.join("miaomo.db").exists() && !new_dir.join("devpulse.db").exists(), "失败后必须回滚半成品数据库");

        // 恢复权限后原地重试成功，且符号链接原样保留
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (new_store, report) = prepare_migration(&store, &cfg_dir, &old_canon, &old_canon, &new_dir, false, true).unwrap();
        assert!(report.can_cleanup_old);
        let migrated_link = new_dir.join("scratch").join("t1").join("link.txt");
        assert!(migrated_link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_link(&migrated_link).unwrap(), PathBuf::from("real.txt"));

        drop(new_store);
        drop(store);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn strip_verbatim_prefix_handles_unicode_chinese_paths_without_panic() {
        assert_eq!(strip_verbatim_prefix(r"\\?\E:\项目"), r"E:\项目");
        assert_eq!(strip_verbatim_prefix("//?/E:/项目"), "E:/项目");
        assert_eq!(strip_verbatim_prefix(r"\\?\UNC\srv\共享\目录"), r"\\srv\共享\目录");
        assert_eq!(strip_verbatim_prefix(r"\\?\C:\a"), r"C:\a");
    }

    #[test]
    fn resolve_db_path_prefers_miaomo_and_falls_back_to_legacy_devpulse() {
        let base = std::env::temp_dir().join(format!("mm-db-dual-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&base).unwrap();
        // 空目录默认 miaomo.db
        assert_eq!(resolve_db_path(&base), base.join(PRIMARY_DB_FILE));
        assert!(!has_any_db(&base));

        // 仅存量 devpulse.db 时继续读取 devpulse.db
        std::fs::write(base.join(LEGACY_DB_FILE), b"legacy").unwrap();
        assert_eq!(resolve_db_path(&base), base.join(LEGACY_DB_FILE));
        assert!(has_any_db(&base));

        // 同时存在时优先 miaomo.db
        std::fs::write(base.join(PRIMARY_DB_FILE), b"new").unwrap();
        assert_eq!(resolve_db_path(&base), base.join(PRIMARY_DB_FILE));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn legacy_devpulse_default_dir_and_custom_config_are_auto_adopted_on_upgrade() {
        let base = std::env::temp_dir().join(format!("mm-legacy-adopt-{}", devpulse_core::ids::new_id()));
        let legacy_dir = base.join(LEGACY_APP_ID);
        let new_dir = base.join(CURRENT_APP_ID);
        std::fs::create_dir_all(&legacy_dir).unwrap();
        std::fs::write(legacy_dir.join(LEGACY_DB_FILE), b"db").unwrap();
        std::fs::write(legacy_dir.join(LEGACY_EXEC_MARKER), r#"{"owner":"dev-legacy"}"#).unwrap();

        // 1. 旧默认目录有 devpulse.db 且无 storage.json -> 自动承接旧目录，零拷贝不丢失
        assert_eq!(legacy_sibling_dir(&new_dir), Some(legacy_dir.clone()));
        assert!(exec_dir_owned_by(&legacy_dir, "dev-legacy"));
        let res = resolve_data_dir_with_legacy(&new_dir, &new_dir, Some(&legacy_dir), Some(&legacy_dir));
        assert!(res.migrated_from_legacy);
        assert_eq!(res.active_dir, clean_path(&legacy_dir));
        assert!(config_path(&new_dir).is_file());
        assert!(startup_problem(&new_dir, &res).is_none());
        let info = storage_info(&new_dir, &new_dir, &res.active_dir, false);
        assert!(info.legacy_data_dir);

        // 2. 旧配置指定了自定义目录（如 D:\DevPulseData）与执行区 -> 直接继承，绝不重复搬迁
        let base2 = std::env::temp_dir().join(format!("mm-legacy-custom-{}", devpulse_core::ids::new_id()));
        let lcfg = base2.join(LEGACY_APP_ID);
        let ncfg = base2.join(CURRENT_APP_ID);
        let custom_data = base2.join("CustomDevPulseData");
        let custom_exec = base2.join("CustomDevPulseWork");
        std::fs::create_dir_all(&custom_data).unwrap();
        std::fs::write(custom_data.join(LEGACY_DB_FILE), b"db").unwrap();
        save_config(
            &lcfg,
            &StorageConfig {
                data_dir: Some(custom_data.to_string_lossy().into_owned()),
                exec_dir: Some(custom_exec.to_string_lossy().into_owned()),
                exec_history: vec![],
            },
        )
        .unwrap();

        let res2 = resolve_data_dir_with_legacy(&ncfg, &ncfg, Some(&lcfg), Some(&lcfg));
        assert!(res2.migrated_from_legacy);
        assert_eq!(res2.active_dir, clean_path(&custom_data));
        let exec2 = resolve_exec_dirs(&ncfg, false);
        assert_eq!(exec2.current, Some(clean_path(&custom_exec)));

        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&base2);
    }
}
