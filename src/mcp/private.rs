//! A new file that only its owner can read.
//!
//! - Windows: its list of rights has one line, for the owner, and inherits
//!   nothing from the folder.
//! - macOS and Linux: mode 600.

use std::fs::File;
use std::io;
use std::path::Path;

/// Prepare only an app-owned subfolder. Never follow a link or junction
/// when setting rights. Windows files made by WER inherit these rights too.
pub fn folder(path: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)?;
    if !std::fs::symlink_metadata(path)?.is_dir() || !crate::safe_git::owned_by_me(path) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use std::ptr::null_mut;
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
        use windows_sys::Win32::Security::{
            DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SetFileSecurityW,
        };
        let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut descriptor = null_mut();
        // SAFETY: both strings are terminated. The descriptor stays alive
        // for SetFileSecurityW and is freed on both success and error.
        unsafe {
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                windows_sys::core::w!("D:P(A;OICI;FA;;;OW)"),
                1,
                &mut descriptor,
                null_mut(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            let ok = SetFileSecurityW(
                name.as_ptr(),
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                descriptor,
            );
            let error = io::Error::last_os_error();
            LocalFree(descriptor);
            if ok == 0 {
                return Err(error);
            }
        }
        Ok(())
    }
}

/// A long-lived token can be restored from a backup with broader rights.
/// Reuse only the exact owner-only permissions we create.
pub fn owner_only(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.is_file() || !crate::safe_git::owned_by_me(path) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.nlink() == 1 && meta.mode() & 0o777 == 0o600
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use std::ptr::null_mut;
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
        use windows_sys::Win32::Security::{
            ACCESS_ALLOWED_ACE, DACL_SECURITY_INFORMATION, GetAce, GetSecurityDescriptorControl,
            IsWellKnownSid, SE_DACL_PROTECTED, WinCreatorOwnerRightsSid,
        };
        use windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS;

        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let (mut acl, mut descriptor, mut ace) = (null_mut(), null_mut(), null_mut());
        let (mut control, mut revision) = (0, 0);
        // SAFETY: the OS owns the layout of the returned descriptor. ACL
        // and ACE pointers are used only on success and before LocalFree.
        unsafe {
            if GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut acl,
                null_mut(),
                &mut descriptor,
            ) != 0
            {
                return false;
            }
            let private = !acl.is_null()
                && GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) != 0
                && control & SE_DACL_PROTECTED != 0
                && (*acl).AceCount == 1
                && GetAce(acl, 0, &mut ace) != 0
                && !ace.is_null()
                && *ace.cast::<u8>() == 0 // ACCESS_ALLOWED_ACE_TYPE
                && {
                    let allow = ace.cast::<ACCESS_ALLOWED_ACE>();
                    (*allow).Header.AceFlags == 0 && (*allow).Mask == FILE_ALL_ACCESS
                        && IsWellKnownSid((&raw mut (*allow).SidStart).cast(), WinCreatorOwnerRightsSid) != 0
                };
            LocalFree(descriptor);
            private
        }
    }
}

/// Creates the file; it must not exist yet.
#[cfg(unix)]
pub fn create(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// Creates the file; it must not exist yet.
#[cfg(windows)]
pub fn create(path: &Path) -> io::Result<File> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;

    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        descriptor: *mut c_void,
        inherit: i32,
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text: *const u16,
            revision: u32,
            descriptor: *mut *mut c_void,
            size: *mut u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            security: *const SecurityAttributes,
            disposition: u32,
            flags: u32,
            template: *mut c_void,
        ) -> *mut c_void;
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }

    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CREATE_NEW: u32 = 1;
    const NORMAL: u32 = 0x80;

    let wide = |text: &std::ffi::OsStr| -> Vec<u16> { text.encode_wide().chain([0]).collect() };
    // Protected (nothing inherited); full access for the owner only.
    let rights = wide("D:P(A;;FA;;;OW)".as_ref());
    let name = wide(path.as_os_str());
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: `rights` ends in zero; the result is freed below.
    let made = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            rights.as_ptr(),
            1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    if made == 0 {
        return Err(io::Error::last_os_error());
    }
    let security = SecurityAttributes {
        length: size_of::<SecurityAttributes>() as u32,
        descriptor,
        inherit: 0,
    };
    // SAFETY: `name` ends in zero and `security` lives through the call.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            0,
            &security,
            CREATE_NEW,
            NORMAL,
            std::ptr::null_mut(),
        )
    };
    let error = io::Error::last_os_error();
    // SAFETY: made by the conversion above and not used after this.
    unsafe { LocalFree(descriptor) };
    if handle as isize == -1 {
        return Err(error);
    }
    // SAFETY: a fresh handle that nothing else owns.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// Is a process with this id running? When in doubt, yes.
#[cfg(unix)]
pub fn running(pid: u32) -> bool {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    let Some(pid) = i32::try_from(pid).ok().filter(|&pid| pid > 0) else {
        return false;
    };
    // SAFETY: signal 0 sends nothing; it only asks whether the process is there.
    let there = unsafe { kill(pid, 0) } == 0;
    // Not allowed to signal it: it runs, as someone else.
    there || io::Error::last_os_error().kind() == io::ErrorKind::PermissionDenied
}

/// Is a process with this id running? When in doubt, yes.
#[cfg(windows)]
pub fn running(pid: u32) -> bool {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn GetExitCodeProcess(process: *mut c_void, code: *mut u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    const QUERY_LIMITED: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    const ACCESS_DENIED: i32 = 5;

    // SAFETY: takes numbers only; the handle is closed below.
    let process = unsafe { OpenProcess(QUERY_LIMITED, 0, pid) };
    if process.is_null() {
        return io::Error::last_os_error().raw_os_error() == Some(ACCESS_DENIED);
    }
    let mut code = 0;
    // SAFETY: an open handle and a number of ours to write to.
    let asked = unsafe { GetExitCodeProcess(process, &mut code) };
    // SAFETY: opened above and not used after this.
    unsafe { CloseHandle(process) };
    asked == 0 || code == STILL_ACTIVE
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// Mode 600 on Unix; on Windows one line of rights, the owner's.
    pub(crate) fn assert_owner_only(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        #[cfg(windows)]
        {
            let output = std::process::Command::new("icacls")
                .arg(path)
                .output()
                .unwrap();
            let rights = String::from_utf8_lossy(&output.stdout);
            // One line of rights, full, and not inherited.
            assert_eq!(rights.matches(":(").count(), 1, "{rights}");
            assert!(rights.contains(":(F)"), "{rights}");
        }
    }

    #[test]
    fn the_file_is_the_owners_alone() {
        let folder = std::env::temp_dir().join(format!("sugento-private-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("secret");
        let _ = std::fs::remove_file(&path);
        create(&path).unwrap().write_all(b"x").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"x");
        assert!(create(&path).is_err(), "an old file is never reused");
        assert_owner_only(&path);
        let _ = std::fs::remove_dir_all(folder);
    }
}
