//! A new file that only its owner can read.
//!
//! - Windows: its list of rights has one line, for the owner, and inherits
//!   nothing from the folder.
//! - macOS and Linux: mode 600.

use std::fs::File;
use std::io;
use std::path::Path;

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn the_file_is_the_owners_alone() {
        let folder = std::env::temp_dir().join(format!("sugento-private-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("secret");
        let _ = std::fs::remove_file(&path);
        create(&path).unwrap().write_all(b"x").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"x");
        assert!(create(&path).is_err(), "an old file is never reused");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        #[cfg(windows)]
        {
            let output = std::process::Command::new("icacls")
                .arg(&path)
                .output()
                .unwrap();
            let rights = String::from_utf8_lossy(&output.stdout);
            // One line of rights, full, and not inherited.
            assert_eq!(rights.matches(":(").count(), 1, "{rights}");
            assert!(rights.contains(":(F)"), "{rights}");
        }
        let _ = std::fs::remove_dir_all(folder);
    }
}
