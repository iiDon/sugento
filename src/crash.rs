//! Last-chance Windows logging. No first-chance handler: libraries can
//! recover from exceptions, including stack overflow, before they reach us.
use std::fs::OpenOptions;
use std::os::windows::io::IntoRawHandle;
use std::ptr::null_mut;
use std::sync::Once;
use std::sync::atomic::{AtomicPtr, Ordering};
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::System::Diagnostics::Debug::{
    EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, SetUnhandledExceptionFilter,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetCurrentThreadId, SetThreadStackGuarantee,
};

static LOG: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(null_mut());
const TEMPLATE: &[u8] = concat!(
    "code=0x00000000 address=0x0000000000000000 base=0x0000000000000000 tid=0x00000000 pid=0x00000000 version=",
    env!("CARGO_PKG_VERSION"),
    "\n"
)
.as_bytes();
static mut LINE: [u8; TEMPLATE.len()] = [0; TEMPLATE.len()];

unsafe extern "C" {
    // The PE linker defines this symbol at the loaded executable's base.
    static __ImageBase: u8;
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

pub fn install() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(install_once);
}

fn install_once() {
    let Some(folder) = crate::store::folder() else {
        return;
    };
    let Ok(file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(folder.join("crash.log"))
    else {
        return;
    };
    // SAFETY: called once before publishing the buffer. Rust also reserves
    // emergency stack space on threads created by std::thread.
    unsafe {
        let mut line = [0; TEMPLATE.len()];
        line.copy_from_slice(TEMPLATE);
        hex(&mut line[50..66], &raw const __ImageBase as usize);
        hex(&mut line[88..96], GetCurrentProcessId() as usize);
        LINE = line;
        LOG.store(file.into_raw_handle(), Ordering::Release);
        let mut reserve = 32 * 1024;
        SetThreadStackGuarantee(&mut reserve);
        SetUnhandledExceptionFilter(Some(unhandled));
        signal(22, aborted); // UCRT SIGABRT
    }
}

fn hex(field: &mut [u8], mut value: usize) {
    for digit in field.iter_mut().rev() {
        *digit = b"0123456789abcdef"[value & 15];
        value >>= 4;
    }
}

extern "C" fn aborted(_: i32) {
    // STATUS_FATAL_APP_EXIT. SIGABRT supplies no exception address.
    record(0x40000015, 0);
}

unsafe extern "system" fn unhandled(p: *const EXCEPTION_POINTERS) -> i32 {
    let fault = unsafe { &*(*p).ExceptionRecord };
    record(fault.ExceptionCode as u32, fault.ExceptionAddress as usize);
    EXCEPTION_CONTINUE_SEARCH
}

fn record(code: u32, address: usize) {
    // Exactly one thread takes the process-lifetime handle and buffer.
    let file = LOG.swap(null_mut(), Ordering::Acquire);
    if file.is_null() {
        return;
    }
    unsafe {
        let line = &mut *(&raw mut LINE);
        hex(&mut line[7..15], code as usize);
        hex(&mut line[26..42], address);
        hex(&mut line[73..81], GetCurrentThreadId() as usize);
        let mut written = 0;
        WriteFile(
            file,
            line.as_ptr(),
            line.len() as u32,
            &mut written,
            null_mut(),
        );
    }
}

#[test]
fn fixed_fields_fit_the_crash_line() {
    let mut line = TEMPLATE.to_vec();
    hex(&mut line[7..15], 0xc0000005);
    hex(&mut line[26..42], 0xabc);
    hex(&mut line[50..66], 0x100);
    hex(&mut line[73..81], 42);
    hex(&mut line[88..96], 10);
    assert_eq!(line, concat!("code=0xc0000005 address=0x0000000000000abc base=0x0000000000000100 tid=0x0000002a pid=0x0000000a version=", env!("CARGO_PKG_VERSION"), "\n").as_bytes());
}
