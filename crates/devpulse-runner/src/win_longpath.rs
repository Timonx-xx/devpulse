//! Windows 长路径目录别名与安全文件操作辅助。
//!
//! 根因：在 Windows 上即使已启用 Git `core.longpaths = true`，当 **worktree 根目录本身** 长度接近或超过
//! `MAX_PATH (260)`（且系统未开启全局注册表 `LongPathsEnabled = 1`）时：
//! 1. `git worktree add` 内部会以目标 worktree 目录作为 `lpCurrentDirectory` 拉起 `git reset --hard`，
//!    触发 Win32 `CreateProcessW` / `SetCurrentDirectoryW` 的 `ERROR_FILENAME_EXCED_RANGE (206)`；
//! 2. 后续所有以该 worktree 为 `current_dir` 的 `git` / Agent 子进程同样会在 `CreateProcessW` 阶段失败。
//!
//! 解法（零管理员权限、兼容关闭 8.3 短名的数据盘）：
//! 1. 优先尝试 `GetShortPathNameW` 获取 8.3 短路径（零文件系统副作用）；
//! 2. 若目标卷关闭 8.3 或短名仍超过安全阈值，在 `%TEMP%\dpj\<short_id>` 创建临时 NTFS 目录联接点
//!    （`IO_REPARSE_TAG_MOUNT_POINT`，通过 `DeviceIoControl(FSCTL_SET_REPARSE_POINT)` 指向 `\??\<real_dir>`），
//!    让子进程以 < 220 字符的短路径作为 `current_dir` / `worktree add` 目标运行，操作结束由 RAII `Drop`
//!    仅摘除联接点本身（绝不触碰目标目录内容），并由调用方将 Git `gitdir` 反向指针回写为真实路径。

use std::path::{Path, PathBuf};

use devpulse_core::store::prepare_long_fs_path;

/// Windows 上触发短路径别名的长度阈值（为 `/.git`、子目录名及 Win32 `248`/`260` 限制预留充足余量）。
pub const WIN_SHORT_PATH_THRESHOLD: usize = 220;

/// 判断给定目录路径在 Windows 下是否需要短路径别名。
pub fn needs_windows_short_alias(path: &Path) -> bool {
    let clean = crate::storage::strip_verbatim_prefix(&path.to_string_lossy());
    clean.len() >= WIN_SHORT_PATH_THRESHOLD
}

/// 将绝对 Windows 路径规范化为 NTFS Mount Point 的 `SubstituteName`（`\??\C:\...` 或 `\??\UNC\server\share\...`）。
pub fn format_nt_mount_target(clean_abs_path: &str) -> String {
    let stripped = crate::storage::strip_verbatim_prefix(clean_abs_path);
    let norm = stripped.replace('/', r"\");
    let trimmed = trim_trailing_win_slash(&norm);
    if let Some(unc) = trimmed.strip_prefix(r"\\") {
        format!(r"\??\UNC\{unc}")
    } else {
        format!(r"\??\{trimmed}")
    }
}

fn trim_trailing_win_slash(norm: &str) -> String {
    let bytes = norm.as_bytes();
    // 保留盘符根目录如 `C:\`
    if bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
        return norm.to_string();
    }
    norm.trim_end_matches('\\').to_string()
}

/// 按 MS-FSCC §2.1.2.5 构造 `IO_REPARSE_TAG_MOUNT_POINT` (`0xA0000003`) 二进制 `REPARSE_DATA_BUFFER`。
pub fn build_mount_point_reparse_buffer(clean_abs_path: &str) -> Option<Vec<u8>> {
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    const MAX_REPARSE_DATA_LEN: usize = 16 * 1024;

    let sub = format_nt_mount_target(clean_abs_path);
    let print = trim_trailing_win_slash(&crate::storage::strip_verbatim_prefix(clean_abs_path).replace('/', r"\"));

    let sub_u16: Vec<u16> = sub.encode_utf16().collect();
    let print_u16: Vec<u16> = print.encode_utf16().collect();
    let sub_bytes = sub_u16.len().checked_mul(2)?;
    let print_bytes = print_u16.len().checked_mul(2)?;

    let reparse_data_len = 8usize
        .checked_add(sub_bytes)?
        .checked_add(2)?
        .checked_add(print_bytes)?
        .checked_add(2)?;
    if reparse_data_len > MAX_REPARSE_DATA_LEN || reparse_data_len > u16::MAX as usize {
        return None;
    }

    let sub_offset: u16 = 0;
    let sub_len = u16::try_from(sub_bytes).ok()?;
    let print_offset = sub_len.checked_add(2)?;
    let print_len = u16::try_from(print_bytes).ok()?;
    let data_len_u16 = u16::try_from(reparse_data_len).ok()?;

    let mut buf = Vec::with_capacity(8 + reparse_data_len);
    buf.extend_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
    buf.extend_from_slice(&data_len_u16.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // Reserved
    buf.extend_from_slice(&sub_offset.to_le_bytes());
    buf.extend_from_slice(&sub_len.to_le_bytes());
    buf.extend_from_slice(&print_offset.to_le_bytes());
    buf.extend_from_slice(&print_len.to_le_bytes());
    for u in sub_u16 {
        buf.extend_from_slice(&u.to_le_bytes());
    }
    buf.extend_from_slice(&0u16.to_le_bytes());
    for u in print_u16 {
        buf.extend_from_slice(&u.to_le_bytes());
    }
    buf.extend_from_slice(&0u16.to_le_bytes());
    Some(buf)
}

/// 将 Git 返回的包含临时别名目录前缀的路径还原为真实目录路径（兼容正反斜杠与 Windows 大小写）。
pub fn rewrite_alias_prefix(output_path: &str, alias_dir: &Path, real_dir: &Path) -> String {
    let out_norm = crate::storage::strip_verbatim_prefix(output_path).replace('\\', "/");
    let alias_norm = crate::storage::strip_verbatim_prefix(&alias_dir.to_string_lossy())
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    let real_norm = crate::storage::strip_verbatim_prefix(&real_dir.to_string_lossy())
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    if alias_norm.is_empty() || real_norm.is_empty() {
        return output_path.to_string();
    }
    let out_low = out_norm.to_ascii_lowercase();
    let alias_low = alias_norm.to_ascii_lowercase();
    if out_low == alias_low {
        return real_norm;
    }
    if out_low.starts_with(&alias_low) && out_norm.as_bytes().get(alias_norm.len()) == Some(&b'/') {
        return format!("{real_norm}{}", &out_norm[alias_norm.len()..]);
    }
    output_path.to_string()
}

/// 短路径目录句柄：若是临时 NTFS 联接点，离开作用域时自动仅摘除联接点本身，绝不删除目标目录文件。
pub struct ShortDirGuard {
    effective: PathBuf,
    real_target: Option<PathBuf>,
    #[cfg_attr(not(windows), allow(dead_code))]
    cleanup_junction: bool,
}

impl ShortDirGuard {
    pub fn direct(path: PathBuf) -> Self {
        Self {
            effective: path,
            real_target: None,
            cleanup_junction: false,
        }
    }

    pub fn path(&self) -> &Path {
        &self.effective
    }

    /// 若本次使用了与原路径不同的短路径别名，返回 `(alias_path, real_target_path)`。
    pub fn alias_mapping(&self) -> Option<(&Path, &Path)> {
        self.real_target.as_deref().map(|real| (self.effective.as_path(), real))
    }
}

impl Drop for ShortDirGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.cleanup_junction {
            let _ = remove_windows_junction(&self.effective);
        }
    }
}

/// 将可能是超长路径的已存在目录解析为 Windows 进程可安全使用的短路径（非 Windows 零开销直返）。
pub fn resolve_short_dir(dir: &Path) -> ShortDirGuard {
    resolve_short_dir_inner(dir, false)
}

/// 强制为已存在目录（如超长 worktree 根的父目录，父目录自身可能略短于阈值但拼上叶目录名后超限）解析短路径别名。
pub fn resolve_short_dir_forced(dir: &Path) -> ShortDirGuard {
    resolve_short_dir_inner(dir, true)
}

fn resolve_short_dir_inner(dir: &Path, force: bool) -> ShortDirGuard {
    #[cfg(not(windows))]
    {
        let _ = force;
        ShortDirGuard::direct(dir.to_path_buf())
    }
    #[cfg(windows)]
    {
        resolve_short_dir_windows(dir, force)
    }
}

/// 为长生命周期子进程（如 Agent CLI）尽力获取 8.3 短路径 `cwd`（不创建临时联接点）。
pub fn short_path_for_process_cwd(dir: &Path) -> PathBuf {
    let clean = crate::storage::clean_path(dir);
    #[cfg(windows)]
    {
        if needs_windows_short_alias(&clean)
            && let Some(short) = get_short_path_name(&clean)
            && short.to_string_lossy().len() < WIN_SHORT_PATH_THRESHOLD
            && short.is_dir()
        {
            return short;
        }
    }
    clean
}

/// 跨平台删除可能包含 Windows 长路径或只读 `.git/objects` 文件的目录树。
pub fn remove_dir_all_long(dir: &Path) -> std::io::Result<()> {
    let prepared = prepare_long_fs_path(dir);
    if !prepared.exists() {
        return Ok(());
    }
    clear_readonly_recursive(&prepared);
    std::fs::remove_dir_all(&prepared)
}

fn clear_readonly_recursive(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    if meta.permissions().readonly() {
        let mut perms = meta.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        let _ = std::fs::set_permissions(path, perms);
    }
    if meta.is_dir()
        && let Ok(rd) = std::fs::read_dir(path)
    {
        for entry in rd.flatten() {
            clear_readonly_recursive(&entry.path());
        }
    }
}

#[cfg(windows)]
fn resolve_short_dir_windows(dir: &Path, force: bool) -> ShortDirGuard {
    let clean = crate::storage::clean_path(dir);
    let abs = if clean.is_absolute() {
        clean
    } else {
        std::env::current_dir().map(|d| d.join(&clean)).unwrap_or(clean)
    };
    let clean_norm = PathBuf::from(abs.to_string_lossy().replace('/', r"\"));
    if !force && !needs_windows_short_alias(&clean_norm) {
        return ShortDirGuard::direct(clean_norm);
    }
    // 1. 优先尝试 Win32 8.3 短路径（无副作用）
    if let Some(short) = get_short_path_name(&clean_norm) {
        let shorter_enough = if force {
            short.to_string_lossy().len() < clean_norm.to_string_lossy().len()
                && short.to_string_lossy().len() < WIN_SHORT_PATH_THRESHOLD.saturating_sub(40)
        } else {
            short.to_string_lossy().len() < WIN_SHORT_PATH_THRESHOLD
        };
        if shorter_enough && short.is_dir() {
            return ShortDirGuard {
                effective: short,
                real_target: Some(clean_norm),
                cleanup_junction: false,
            };
        }
    }
    // 2. 目标卷未启用 8.3 或短名仍过长：在短临时目录创建临时 NTFS Junction（免管理员权限）
    if let Ok(junction) = create_temp_junction(&clean_norm) {
        return ShortDirGuard {
            effective: junction,
            real_target: Some(clean_norm),
            cleanup_junction: true,
        };
    }
    ShortDirGuard::direct(clean_norm)
}

#[cfg(windows)]
fn get_short_path_name(path: &Path) -> Option<PathBuf> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetShortPathNameW(lpszLongPath: *const u16, lpszShortPath: *mut u16, cchBuffer: u32) -> u32;
    }
    let prepared = prepare_long_fs_path(path);
    let wide: Vec<u16> = prepared.to_string_lossy().encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide` 是以 NUL 结尾的有效 UTF-16 字符串，首次传 null 查询所需缓冲区长度。
    let needed = unsafe { GetShortPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if needed == 0 {
        return None;
    }
    let mut buf = vec![0u16; needed as usize];
    // SAFETY: `buf` 长度为 `needed`，足以容纳返回值与末尾 NUL。
    let written = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), needed) };
    if written == 0 || written >= needed {
        return None;
    }
    let raw = String::from_utf16_lossy(&buf[..written as usize]);
    let cleaned = crate::storage::strip_verbatim_prefix(&raw);
    if cleaned.is_empty() {
        None
    } else {
        Some(PathBuf::from(cleaned))
    }
}

#[cfg(windows)]
fn create_temp_junction(target_abs: &Path) -> std::io::Result<PathBuf> {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: u32,
            lpSecurityAttributes: *mut c_void,
            dwCreationDisposition: u32,
            dwFlagsAndAttributes: u32,
            hTemplateFile: *mut c_void,
        ) -> isize;
        fn DeviceIoControl(
            hDevice: isize,
            dwIoControlCode: u32,
            lpInBuffer: *const c_void,
            nInBufferSize: u32,
            lpOutBuffer: *mut c_void,
            nOutBufferSize: u32,
            lpBytesReturned: *mut u32,
            lpOverlapped: *mut c_void,
        ) -> i32;
        fn CloseHandle(hObject: isize) -> i32;
    }

    const INVALID_HANDLE_VALUE: isize = -1;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_ALL: u32 = 0x0000_0007;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;

    let temp_base = {
        let raw = std::env::temp_dir();
        get_short_path_name(&raw).unwrap_or_else(|| crate::storage::clean_path(&raw))
    };
    let root = temp_base.join("dpj");
    std::fs::create_dir_all(&root)?;
    let short_id: String = devpulse_core::ids::new_id()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .rev()
        .take(10)
        .collect();
    let link_dir = root.join(short_id);
    std::fs::create_dir(&link_dir)?;

    let target_str = target_abs.to_string_lossy();
    let Some(reparse_buf) = build_mount_point_reparse_buffer(&target_str) else {
        let _ = std::fs::remove_dir(&link_dir);
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "无法构造 NTFS 目录联接点缓冲区",
        ));
    };

    let wide_link: Vec<u16> = link_dir.to_string_lossy().encode_utf16().chain(Some(0)).collect();
    // SAFETY: `wide_link` 为 NUL 结尾 UTF-16；打开刚创建的空目录句柄用于设置重解析点。
    let handle = unsafe {
        CreateFileW(
            wide_link.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_ALL,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        let err = std::io::Error::last_os_error();
        let _ = std::fs::remove_dir(&link_dir);
        return Err(err);
    }

    let mut bytes_returned: u32 = 0;
    // SAFETY: `reparse_buf` 按 MS-FSCC §2.1.2.5 构造且长度已校验；`handle` 为有效目录句柄。
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_SET_REPARSE_POINT,
            reparse_buf.as_ptr().cast::<c_void>(),
            reparse_buf.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut bytes_returned,
            std::ptr::null_mut(),
        )
    };
    let io_err = if ok == 0 { Some(std::io::Error::last_os_error()) } else { None };
    // SAFETY: 释放上面打开的目录句柄。
    unsafe {
        CloseHandle(handle);
    }
    if let Some(err) = io_err {
        let _ = std::fs::remove_dir(&link_dir);
        return Err(err);
    }
    Ok(link_dir)
}

#[cfg(windows)]
fn remove_windows_junction(link_dir: &Path) -> std::io::Result<()> {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            lpFileName: *const u16,
            dwDesiredAccess: u32,
            dwShareMode: u32,
            lpSecurityAttributes: *mut c_void,
            dwCreationDisposition: u32,
            dwFlagsAndAttributes: u32,
            hTemplateFile: *mut c_void,
        ) -> isize;
        fn DeviceIoControl(
            hDevice: isize,
            dwIoControlCode: u32,
            lpInBuffer: *const c_void,
            nInBufferSize: u32,
            lpOutBuffer: *mut c_void,
            nOutBufferSize: u32,
            lpBytesReturned: *mut u32,
            lpOverlapped: *mut c_void,
        ) -> i32;
        fn CloseHandle(hObject: isize) -> i32;
    }

    const INVALID_HANDLE_VALUE: isize = -1;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_SHARE_ALL: u32 = 0x0000_0007;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FSCTL_DELETE_REPARSE_POINT: u32 = 0x0009_00AC;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;

    let wide_link: Vec<u16> = link_dir.to_string_lossy().encode_utf16().chain(Some(0)).collect();
    // SAFETY: 打开联接点自身句柄以显式摘除重解析点。
    let handle = unsafe {
        CreateFileW(
            wide_link.as_ptr(),
            GENERIC_WRITE,
            FILE_SHARE_ALL,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle != INVALID_HANDLE_VALUE {
        let mut hdr = [0u8; 8];
        hdr[0..4].copy_from_slice(&IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
        let mut returned: u32 = 0;
        // SAFETY: `hdr` 为 8 字节 `REPARSE_DATA_BUFFER` 删除头。
        unsafe {
            let _ = DeviceIoControl(
                handle,
                FSCTL_DELETE_REPARSE_POINT,
                hdr.as_ptr().cast::<c_void>(),
                hdr.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            );
            CloseHandle(handle);
        }
    }
    // 仅调用 `remove_dir`（Win32 `RemoveDirectoryW`），绝不递归删除目录内容。
    std::fs::remove_dir(link_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mount_point_reparse_buffer_matches_ms_fscc_layout() {
        let target = r"C:\Users\Administrator\very\deep\worktrees\proj-1234";
        assert_eq!(
            format_nt_mount_target(target),
            r"\??\C:\Users\Administrator\very\deep\worktrees\proj-1234"
        );
        assert_eq!(
            format_nt_mount_target(r"\\?\D:\深层目录\工作区\"),
            r"\??\D:\深层目录\工作区"
        );
        assert_eq!(
            format_nt_mount_target(r"\\server\share\dir\"),
            r"\??\UNC\server\share\dir"
        );

        let buf = build_mount_point_reparse_buffer(target).expect("reparse buffer");
        let tag = u32::from_le_bytes(buf[0..4].try_into().unwrap());
        let data_len = u16::from_le_bytes(buf[4..6].try_into().unwrap()) as usize;
        let sub_off = u16::from_le_bytes(buf[8..10].try_into().unwrap()) as usize;
        let sub_len = u16::from_le_bytes(buf[10..12].try_into().unwrap()) as usize;
        let print_off = u16::from_le_bytes(buf[12..14].try_into().unwrap()) as usize;
        let print_len = u16::from_le_bytes(buf[14..16].try_into().unwrap()) as usize;

        assert_eq!(tag, 0xA000_0003);
        assert_eq!(buf.len(), 8 + data_len);
        assert_eq!(sub_off, 0);
        assert_eq!(print_off, sub_len + 2);
        assert_eq!(data_len, 8 + sub_len + 2 + print_len + 2);

        let sub_slice = &buf[16 + sub_off..16 + sub_off + sub_len];
        let sub_u16: Vec<u16> = sub_slice
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(
            String::from_utf16(&sub_u16).unwrap(),
            r"\??\C:\Users\Administrator\very\deep\worktrees\proj-1234"
        );
        // NUL terminator after substitute name
        assert_eq!(&buf[16 + sub_len..16 + sub_len + 2], &[0, 0]);

        let print_slice = &buf[16 + print_off..16 + print_off + print_len];
        let print_u16: Vec<u16> = print_slice
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(String::from_utf16(&print_u16).unwrap(), target);
        assert_eq!(&buf[buf.len() - 2..], &[0, 0]);
    }

    #[test]
    fn rewrite_alias_prefix_restores_real_path_across_separators_and_case() {
        let alias = Path::new(r"C:\Temp\dpj\abc123");
        let real = Path::new(r"D:\very\long\path\worktrees\wt-1");
        assert_eq!(
            rewrite_alias_prefix("c:/temp/dpj/abc123/sub/file.rs", alias, real),
            "D:/very/long/path/worktrees/wt-1/sub/file.rs"
        );
        assert_eq!(
            rewrite_alias_prefix(r"C:\Temp\dpj\abc123", alias, real),
            "D:/very/long/path/worktrees/wt-1"
        );
        // 避免前缀误匹配相邻目录名（abc1234）
        assert_eq!(
            rewrite_alias_prefix("C:/Temp/dpj/abc1234/x", alias, real),
            "C:/Temp/dpj/abc1234/x"
        );
    }
}
