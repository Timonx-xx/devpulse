//! 只允许当前用户读写的凭据文件：Unix 用 `0600`，Windows 用受保护的 DACL（仅当前用户与 SYSTEM，不继承父目录）。

use std::{
    fs,
    io::{self, Write},
    path::Path,
};

/// 原子写入：权限在写入内容之前就已收紧，任何时刻都不会以宽权限暴露内容。
pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", crate::ids::new_id()));
    let done = (|| {
        let mut opts = fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut f = opts.open(&tmp)?;
        #[cfg(windows)]
        restrict(&tmp)?;
        f.write_all(bytes)?;
        let _ = f.sync_all();
        drop(f);
        fs::rename(&tmp, path)
    })();
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}

/// 收紧已有文件的权限；也用于修复旧版本留下的宽权限文件。
pub fn restrict(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
    }
    #[cfg(windows)]
    {
        win::restrict(path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(windows)]
mod win {
    use std::{io, os::windows::fs::OpenOptionsExt, os::windows::io::AsRawHandle, path::Path, ptr};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, HANDLE, LocalFree},
        Security::{
            ACL,
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
                SE_FILE_OBJECT, SetSecurityInfo,
            },
            DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation,
            PROTECTED_DACL_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    const READ_CONTROL: u32 = 0x0002_0000;
    const WRITE_DAC: u32 = 0x0004_0000;

    fn check(ok: i32) -> io::Result<()> {
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    unsafe fn take_wide(p: *mut u16) -> String {
        unsafe {
            let len = (0..).take_while(|i| *p.add(*i) != 0).count();
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
            LocalFree(p.cast());
            s
        }
    }

    /// 取进程令牌里的用户，不能用文件所有者：提权运行时所有者可能是 Administrators 组。
    pub fn user_sid() -> io::Result<String> {
        unsafe {
            let mut token: HANDLE = ptr::null_mut();
            check(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token))?;
            let mut len = 0u32;
            GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut len);
            // u64 保证 TOKEN_USER 的对齐
            let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
            let got = check(GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len));
            CloseHandle(token);
            got?;
            let mut s: *mut u16 = ptr::null_mut();
            check(ConvertSidToStringSidW((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut s))?;
            Ok(take_wide(s))
        }
    }

    pub fn restrict(path: &Path) -> io::Result<()> {
        let sddl: Vec<u16> = format!("D:P(A;;FA;;;{})(A;;FA;;;SY)", user_sid()?).encode_utf16().chain([0]).collect();
        let file = std::fs::OpenOptions::new().access_mode(READ_CONTROL | WRITE_DAC).open(path)?;
        let code = unsafe {
            let mut sd = ptr::null_mut();
            check(ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, ptr::null_mut()))?;
            let (mut present, mut defaulted, mut dacl) = (0, 0, ptr::null_mut::<ACL>());
            let got = check(GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted));
            let code = if got.is_ok() {
                SetSecurityInfo(
                    file.as_raw_handle() as HANDLE,
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    dacl,
                    ptr::null(),
                )
            } else {
                0
            };
            LocalFree(sd);
            got?;
            code
        };
        match code {
            // FAT / exFAT 没有权限控制，无从收紧
            0 | ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED => Ok(()),
            e => Err(io::Error::from_raw_os_error(e as i32)),
        }
    }

    #[cfg(test)]
    pub fn sddl(path: &Path) -> String {
        use windows_sys::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo};
        unsafe {
            let file = std::fs::OpenOptions::new().access_mode(READ_CONTROL).open(path).unwrap();
            let (mut sd, mut s) = (ptr::null_mut(), ptr::null_mut());
            let nul = ptr::null_mut();
            assert_eq!(GetSecurityInfo(file.as_raw_handle() as HANDLE, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, nul, nul.cast(), ptr::null_mut(), ptr::null_mut(), &mut sd), 0);
            check(ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut s, ptr::null_mut())).unwrap();
            LocalFree(sd);
            take_wide(s)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_private(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        #[cfg(windows)]
        {
            let s = win::sddl(path);
            assert!(s.starts_with("D:P"), "未关闭继承：{s}");
            assert_eq!(s.matches("(A;").count(), 2, "{s}");
            assert!(s.contains(";;;SY)"), "{s}");
        }
    }

    #[test]
    fn write_is_private_and_replaces_existing() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.key");
        fs::write(&p, b"old").unwrap();
        write(&p, b"new").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"new");
        assert_private(&p);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn restrict_tightens_legacy_file_and_keeps_it_usable() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("legacy.key");
        fs::write(&p, b"k").unwrap();
        restrict(&p).unwrap();
        assert_private(&p);
        assert_eq!(fs::read(&p).unwrap(), b"k");
        write(&p, b"k2").unwrap();
        fs::remove_file(&p).unwrap();
    }
}
