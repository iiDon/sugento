//! Last-chance crash line on macOS and Linux: one fixed line in crash.log for
//! a fatal signal. The handler only fills a static buffer and calls write(2),
//! then passes the signal on to the handler that was there before (Rust's
//! own stack overflow report for SIGSEGV and SIGBUS), or to the default.
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::os::fd::IntoRawFd;
use std::sync::Once;
use std::sync::atomic::{AtomicI32, AtomicPtr, Ordering};

use libc::c_int;

const SIGNALS: [c_int; 5] = [
    libc::SIGABRT,
    libc::SIGBUS,
    libc::SIGFPE,
    libc::SIGILL,
    libc::SIGSEGV,
];

static LOG: AtomicI32 = AtomicI32::new(-1);
static PREVIOUS: [AtomicPtr<libc::sigaction>; SIGNALS.len()] =
    [const { AtomicPtr::new(std::ptr::null_mut()) }; SIGNALS.len()];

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
            action.sa_sigaction = on_signal as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            libc::sigemptyset(&mut action.sa_mask);
            let mut old: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(sig, std::ptr::null(), &mut old) != 0
                || old.sa_sigaction == libc::SIG_IGN
            {
                continue;
            }
            // Another thread can take the signal as soon as sigaction runs.
            // Publish its immutable, process-lifetime disposition first.
            PREVIOUS[at].store(Box::into_raw(Box::new(old)), Ordering::Release);
            libc::sigaction(sig, &action, std::ptr::null_mut());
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

extern "C" fn on_signal(sig: c_int, info: *mut libc::siginfo_t, _: *mut c_void) {
    record(sig);
    let Some(at) = SIGNALS.iter().position(|&s| s == sig) else {
        return;
    };
    let previous = PREVIOUS[at].load(Ordering::Acquire);
    // Let the kernel dispatch the previous handler with its own mask,
    // flags and ABI.
    unsafe {
        if previous.is_null() || libc::sigaction(sig, previous, std::ptr::null_mut()) != 0 {
            libc::_exit(128 + sig);
        }
        // Only retry a memory fault for an installed handler such as
        // Rust's stack overflow handler, which needs the fault address.
        if matches!(sig, libc::SIGSEGV | libc::SIGBUS)
            && (*previous).sa_sigaction != libc::SIG_DFL
            && !info.is_null()
            && (1..0x10000).contains(&(*info).si_code)
        {
            return;
        }
        // A positive si_code does not imply that an instruction will
        // fault again. Darwin/arm64 reports ILL_ILLTRP even for raise(SIGILL).
        // Queue the signal for delivery as soon as this handler returns.
        if libc::raise(sig) != 0 {
            libc::_exit(128 + sig);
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
