//! Last-chance crash line on macOS and Linux: one fixed line in crash.log for
//! a fatal signal. The handler only fills a static buffer and calls write(2),
//! then passes the signal on to the handler that was there before (Rust's
//! own stack overflow report for SIGSEGV and SIGBUS), or to the default.
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::os::fd::IntoRawFd;
use std::sync::Once;
use std::sync::atomic::{AtomicI32, Ordering};

use libc::c_int;

const SIGNALS: [c_int; 5] = [
    libc::SIGABRT,
    libc::SIGBUS,
    libc::SIGFPE,
    libc::SIGILL,
    libc::SIGSEGV,
];

static LOG: AtomicI32 = AtomicI32::new(-1);
static mut PREVIOUS: [Option<libc::sigaction>; SIGNALS.len()] = [None; SIGNALS.len()];

const TEMPLATE: &[u8] = concat!(
    "signal=00 pid=0x00000000 version=",
    env!("CARGO_PKG_VERSION"),
    "\n"
)
.as_bytes();
static mut LINE: [u8; TEMPLATE.len()] = [0; TEMPLATE.len()];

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
    let mut line = [0; TEMPLATE.len()];
    line.copy_from_slice(TEMPLATE);
    hex(&mut line[16..24], std::process::id() as usize);
    // SAFETY: called once, before any handler can read the statics.
    unsafe {
        LINE = line;
        LOG.store(file.into_raw_fd(), Ordering::Release);
        for (at, &sig) in SIGNALS.iter().enumerate() {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as usize;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            libc::sigemptyset(&mut action.sa_mask);
            let mut old: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(sig, &action, &mut old) == 0 {
                (*(&raw mut PREVIOUS))[at] = Some(old);
            }
        }
    }
}

fn hex(field: &mut [u8], mut value: usize) {
    for digit in field.iter_mut().rev() {
        *digit = b"0123456789abcdef"[value & 15];
        value >>= 4;
    }
}

fn fill(line: &mut [u8], sig: c_int) {
    let sig = sig.clamp(0, 99) as u8;
    line[7] = b'0' + sig / 10;
    line[8] = b'0' + sig % 10;
}

extern "C" fn on_signal(sig: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
    record(sig);
    let Some(at) = SIGNALS.iter().position(|&s| s == sig) else {
        return;
    };
    // SAFETY: written once in `install_once`, before this handler was set.
    let previous = unsafe { (*(&raw const PREVIOUS))[at] };
    unsafe {
        match previous {
            Some(old) if old.sa_sigaction == libc::SIG_IGN => {}
            Some(old) if old.sa_sigaction != libc::SIG_DFL => {
                if old.sa_flags & libc::SA_SIGINFO != 0 {
                    let call: extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) =
                        std::mem::transmute(old.sa_sigaction);
                    call(sig, info, context);
                } else {
                    let call: extern "C" fn(c_int) = std::mem::transmute(old.sa_sigaction);
                    call(sig);
                }
            }
            // Back to the default: a fault happens again on return and ends
            // the app, and abort() raises again by itself.
            _ => {
                let mut default: libc::sigaction = std::mem::zeroed();
                default.sa_sigaction = libc::SIG_DFL;
                libc::sigaction(sig, &default, std::ptr::null_mut());
            }
        }
    }
}

fn record(sig: c_int) {
    // Exactly one thread takes the file and buffer.
    let fd = LOG.swap(-1, Ordering::Acquire);
    if fd < 0 {
        return;
    }
    unsafe {
        let line = &mut *(&raw mut LINE);
        fill(line, sig);
        libc::write(fd, line.as_ptr().cast(), line.len());
    }
}

#[test]
fn fixed_fields_fit_the_signal_line() {
    let mut line = TEMPLATE.to_vec();
    fill(&mut line, libc::SIGSEGV);
    hex(&mut line[16..24], 0x2a);
    let expected = format!(
        "signal={:02} pid=0x0000002a version={}\n",
        libc::SIGSEGV,
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(line, expected.as_bytes());
}
