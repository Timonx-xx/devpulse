//! 本机数据目录配置与安全迁移：
//! - 支持自定义数据保存目录（配置文件保存在应用固定配置目录 `storage.json`，环境变量 `DEVPULSE_DATA_DIR` 优先）；
//! - Windows 默认数据目录若位于 C 盘时主动提示迁移到非 C 盘（如 `D:\DevPulseData`）；
//! - 迁移时通过 SQLite `VACUUM INTO` 生成一致副本，拷贝附件 / 工作区 / 加密保险箱（Unix 保持 0600 权限），
//!   执行完整性校验、库内路径改写与 `git worktree repair`，确认无误后再切换；可选在切换后仅清理旧目录的 DevPulse 产物。

use std::path::{Path, PathBuf};

use devpulse_core::Store;
use serde::{Deserialize, Serialize};

use crate::git;

const CONFIG_FILE: &str = "storage.json";

/// 已知的 DevPulse 数据目录子项（迁移与可选清理均只针对此白名单，绝不误删目录内其他无关文件）。
const KNOWN_DIRS: &[&str] = &["attachments", "scratch", "tasks", "worktrees", "sync"];
const KNOWN_VAULT_FILES: &[&str] = &[".feishu-vault.enc", ".feishu-vault.key", ".pds-vault.enc", ".pds-vault.key"];
const KNOWN_DB_FILES: &[&str] = &["devpulse.db", "devpulse.db-wal", "devpulse.db-shm"];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StorageConfig {
    #[serde(default)]
    pub data_dir: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedDataDir {
    pub active_dir: PathBuf,
    pub default_dir: PathBuf,
    pub configured_dir: Option<PathBuf>,
    pub from_env: bool,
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
}

#[derive(Debug, Clone, Serialize)]
pub struct MigrationReport {
    pub old_dir: String,
    pub new_dir: String,
    pub migrated: bool,
    pub cleaned_old: bool,
    pub copied_files: usize,
    pub copied_bytes: u64,
    pub rewritten_sessions: usize,
    pub repaired_worktrees: usize,
    pub warnings: Vec<String>,
}

/// 去除 Windows 扩展路径前缀（`\\?\D:\...` -> `D:\...`，`\\?\UNC\server\share` -> `\\server\share`），
/// 避免 `std::fs::canonicalize` 在 Windows 上产生的前缀泄露到配置、数据库与 UI 展示。
pub fn strip_verbatim_prefix(raw: &str) -> String {
    let s = raw.trim();
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case(r"UNC\") {
            return format!(r"\\{}", &rest[4..]);
        }
        let b = rest.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return rest.to_string();
        }
    } else if let Some(rest) = s.strip_prefix("//?/") {
        if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case("UNC/") {
            return format!("//{}", &rest[4..]);
        }
        let b = rest.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return rest.to_string();
        }
    }
    s.to_string()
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

/// Windows 下探测一个可用的非 C 盘推荐目录（如 `D:\DevPulseData`）。
pub fn suggested_non_c_dir() -> Option<String> {
    #[cfg(windows)]
    {
        for letter in 'D'..='Z' {
            let root = PathBuf::from(format!("{letter}:\\"));
            if root.is_dir() {
                return Some(format!("{letter}:\\DevPulseData"));
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        None
    }
}

pub fn config_path(config_dir: &Path) -> PathBuf {
    config_dir.join(CONFIG_FILE)
}

pub fn load_config(config_dir: &Path) -> StorageConfig {
    let p = config_path(config_dir);
    std::fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str::<StorageConfig>(&s).ok())
        .unwrap_or_default()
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

/// 解析启动时生效的数据目录：环境变量 `DEVPULSE_DATA_DIR` > `storage.json` > 应用默认目录。
pub fn resolve_data_dir(config_dir: &Path, default_dir: &Path) -> ResolvedDataDir {
    let cfg = load_config(config_dir);
    let default_clean = clean_path(default_dir);
    let configured_dir = cfg
        .data_dir
        .as_deref()
        .map(strip_verbatim_prefix)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    if let Some(env_val) = std::env::var_os("DEVPULSE_DATA_DIR").filter(|v| !v.is_empty()) {
        return ResolvedDataDir {
            active_dir: clean_path(&PathBuf::from(env_val)),
            default_dir: default_clean,
            configured_dir,
            from_env: true,
        };
    }
    let active_dir = configured_dir.clone().unwrap_or_else(|| default_clean.clone());
    ResolvedDataDir {
        active_dir,
        default_dir: default_clean,
        configured_dir,
        from_env: false,
    }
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

fn dir_size(dir: &Path) -> (usize, u64) {
    let mut files = 0usize;
    let mut bytes = 0u64;
    let Ok(rd) = std::fs::read_dir(dir) else { return (0, 0) };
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
        usage: inspect_usage(active_dir),
    }
}

fn ensure_writable(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("无法创建目标目录 {}：{e}", dir.display()))?;
    let probe = dir.join(format!(".devpulse-probe-{}", devpulse_core::ids::new_id()));
    std::fs::write(&probe, b"ok").map_err(|e| format!("目标目录不可写 {}：{e}", dir.display()))?;
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

fn copy_file_checked(src: &Path, dst: &Path, private_0600: bool) -> Result<u64, String> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建目录失败 {}：{e}", parent.display()))?;
    }
    let bytes = std::fs::copy(src, dst).map_err(|e| format!("复制文件失败 {} -> {}：{e}", src.display(), dst.display()))?;
    if private_0600 {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dst, std::fs::Permissions::from_mode(0o600));
        }
    }
    Ok(bytes)
}

fn copy_tree(src: &Path, dst: &Path, skip_inbox: bool) -> Result<(usize, u64), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("创建目录失败 {}：{e}", dst.display()))?;
    let mut files = 0usize;
    let mut bytes = 0u64;
    let rd = std::fs::read_dir(src).map_err(|e| format!("读取目录失败 {}：{e}", src.display()))?;
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        if skip_inbox && name == "inbox" {
            continue;
        }
        let s = entry.path();
        let d = dst.join(&name);
        if ft.is_dir() {
            let (f, b) = copy_tree(&s, &d, false)?;
            files += f;
            bytes += b;
        } else if ft.is_file() {
            bytes += copy_file_checked(&s, &d, false)?;
            files += 1;
        }
    }
    Ok((files, bytes))
}

/// 尝试修复迁移后的 git worktree 双向链接；失败不中断迁移，仅记警告。
fn repair_migrated_worktrees(worktrees_dir: &Path) -> (usize, Vec<String>) {
    let mut repaired = 0usize;
    let mut warnings = Vec::new();
    let Ok(rd) = std::fs::read_dir(worktrees_dir) else { return (0, warnings) };
    for entry in rd.flatten() {
        let wt = entry.path();
        if !wt.is_dir() {
            continue;
        }
        let dot_git = wt.join(".git");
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
    if from_env {
        return Err("当前通过环境变量 DEVPULSE_DATA_DIR 指定数据目录，请先取消该环境变量后再在设置页修改".into());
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

    let mut copied_files = 0usize;
    let mut copied_bytes = 0u64;
    let mut rewritten_sessions = 0usize;
    let mut repaired_worktrees = 0usize;
    let mut warnings = Vec::new();
    let dst_db = new_canon.join("devpulse.db");

    if migrate_existing {
        if dst_db.exists() {
            return Err("目标目录已存在 devpulse.db，请更换空目录，或取消勾选「迁移现有数据」以直接切换到该目录".into());
        }
        // 1. 通过 SQLite VACUUM INTO 生成完整一致的新库文件
        store
            .backup_to(&dst_db)
            .map_err(|e| format!("备份本地数据库到新目录失败：{e}"))?;
        if let Ok(m) = std::fs::metadata(&dst_db) {
            copied_files += 1;
            copied_bytes += m.len();
        }

        // 2. 复制加密凭据保险箱（Unix 强制 0600 权限）
        for f in KNOWN_VAULT_FILES {
            let src = old_canon.join(f);
            if src.is_file() {
                copied_bytes += copy_file_checked(&src, &new_canon.join(f), true)?;
                copied_files += 1;
            }
        }

        // 3. 复制已知子目录（attachments 跳过瞬时 inbox）
        for d in KNOWN_DIRS {
            let src = old_canon.join(d);
            if src.is_dir() {
                let (f, b) = copy_tree(&src, &new_canon.join(d), *d == "attachments")?;
                copied_files += f;
                copied_bytes += b;
            }
        }
    }

    // 4. 打开并校验目标库
    let mut new_store = Store::open(&dst_db).map_err(|e| format!("打开目标目录数据库失败：{e}"))?;
    new_store
        .verify_integrity()
        .map_err(|e| format!("目标目录数据库校验失败：{e}"))?;

    if migrate_existing {
        rewritten_sessions = new_store
            .rewrite_data_dir_paths(&old_canon, &new_canon)
            .map_err(|e| format!("更新迁移后的工作区路径失败：{e}"))?;
        // 同时兼容非 canonicalize 或带 Windows \\?\ 前缀保存的旧路径
        for alt in [old_dir, old_raw_canon.as_path()] {
            if alt != old_canon {
                rewritten_sessions += new_store
                    .rewrite_data_dir_paths(alt, &new_canon)
                    .map_err(|e| format!("更新迁移后的工作区路径失败：{e}"))?;
            }
        }
        let wt_dir = new_canon.join("worktrees");
        if wt_dir.is_dir() {
            let (rep, w) = repair_migrated_worktrees(&wt_dir);
            repaired_worktrees = rep;
            warnings.extend(w);
        }
    }

    // 5. 持久化启动引导配置（切回默认目录时清空配置项；路径已去除 Windows \\?\ 前缀）
    let def_canon = clean_path(&default_dir.canonicalize().unwrap_or_else(|_| default_dir.to_path_buf()));
    let next_cfg = if new_canon == def_canon {
        StorageConfig { data_dir: None }
    } else {
        StorageConfig {
            data_dir: Some(new_canon.to_string_lossy().into_owned()),
        }
    };
    save_config(config_dir, &next_cfg)?;

    Ok((
        new_store,
        MigrationReport {
            old_dir: old_canon.to_string_lossy().into_owned(),
            new_dir: new_canon.to_string_lossy().into_owned(),
            migrated: migrate_existing,
            cleaned_old: false,
            copied_files,
            copied_bytes,
            rewritten_sessions,
            repaired_worktrees,
            warnings,
        },
    ))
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
    warnings
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_core::model::{ItemKind, NewTask};
    use serde_json::json;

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
        save_config(&cfg_dir, &StorageConfig { data_dir: Some(r"\\?\D:\DevPulseData".into()) }).unwrap();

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

        let new_canon = new_dir.canonicalize().unwrap();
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
}
