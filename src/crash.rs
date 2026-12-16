//! Windows fatal diagnostics. Reserve the log handle and dump thread up front:
//! an exhausted stack or heap cannot reliably open files or start a thread.
use std::alloc::{GlobalAlloc, Layout, System};
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::os::windows::io::AsRawHandle;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering::SeqCst};
use windows_sys::Win32::Foundation::{EXCEPTION_STACK_OVERFLOW, WAIT_OBJECT_0};
use windows_sys::Win32::System::{Diagnostics::Debug::*, Threading::*};

static LOG: OnceLock<(File, u64)> = OnceLock::new();

// Fast-fail (including Rust process::abort) and external termination skip
// every in-process handler. Reserve the final line while holding the app
// lock. Normal shutdown removes it, a caught fault overwrites it in place.
fn arm(mut file: File) -> std::io::Result<(File, u64)> {
    let offset = file.seek(SeekFrom::End(0))?;
    writeln!(
        file,
        "{} pid={} exit unconfirmed (fast-fail or termination possible)",
        seconds(),
        std::process::id()
    )?;
    file.seek(SeekFrom::Start(offset))?;
    Ok((file, offset))
}

fn seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn finish() {
    if let Some((log, offset)) = LOG.get()
        && !BUSY.swap(true, SeqCst)
    {
        let _ = log.set_len(*offset);
    }
}

static BUSY: AtomicBool = AtomicBool::new(false);
static READY: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(null_mut());
static DONE: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(null_mut());
static THREAD: AtomicU32 = AtomicU32::new(0);
static FAULT: AtomicPtr<EXCEPTION_POINTERS> = AtomicPtr::new(null_mut());

pub fn install() {
    let Some(folder) = crate::store::folder() else {
        return;
    };
    let _ = std::fs::create_dir_all(&folder);
    if let Ok(log) = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(folder.join("crash.log"))
        .and_then(arm)
    {
        let _ = LOG.set(log);
    }
    // Process-lifetime events. Publish READY only after the receiver exists.
    unsafe {
        let ready = CreateEventW(null(), 1, 0, null());
        let done = CreateEventW(null(), 1, 0, null());
        DONE.store(done, SeqCst);
        let handle = ready as usize;
        if !ready.is_null()
            && !done.is_null()
            && std::thread::Builder::new()
                .name("crash-dump".into())
                .spawn(move || write_dump(handle, folder))
                .is_ok()
        {
            READY.store(ready, SeqCst);
        }
        // Rust handles stack overflow before the unhandled filter runs.
        AddVectoredExceptionHandler(1, Some(overflow));
        SetUnhandledExceptionFilter(Some(unhandled));
        signal(22, aborted); // UCRT SIGABRT
    }
}

fn write_dump(handle: usize, folder: std::path::PathBuf) {
    // The faulting thread waits for DONE, keeping the exception record and
    // context alive throughout the dump. No other thread writes FAULT.
    unsafe {
        if WaitForSingleObject(handle as _, INFINITE) == WAIT_OBJECT_0 {
            let fault = FAULT.load(SeqCst);
            let info = MINIDUMP_EXCEPTION_INFORMATION {
                ThreadId: THREAD.load(SeqCst),
                ExceptionPointers: fault,
                ClientPointers: 0,
            };
            // Keep only the last small dump. Even normal dumps can
            // contain private stack bytes and must stay local.
            if let Ok(file) = File::create(folder.join("last-crash.dmp")) {
                MiniDumpWriteDump(
                    GetCurrentProcess(),
                    GetCurrentProcessId(),
                    file.as_raw_handle(),
                    MiniDumpNormal,
                    if fault.is_null() { null() } else { &info },
                    null(),
                    null(),
                );
            }
            SetEvent(DONE.load(SeqCst));
        }
    }
}

unsafe extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}

extern "C" fn aborted(_: i32) {
    record("abort", null_mut());
}

unsafe extern "system" fn overflow(p: *mut EXCEPTION_POINTERS) -> i32 {
    if unsafe { (*(*p).ExceptionRecord).ExceptionCode } == EXCEPTION_STACK_OVERFLOW {
        record("stack overflow", p);
    }
    EXCEPTION_CONTINUE_SEARCH
}

unsafe extern "system" fn unhandled(p: *const EXCEPTION_POINTERS) -> i32 {
    record("unhandled exception", p.cast_mut());
    EXCEPTION_CONTINUE_SEARCH
}

fn record(reason: &str, fault: *mut EXCEPTION_POINTERS) {
    let Some((mut log, offset)) = LOG.get().map(|(f, n)| (f, *n)) else {
        return;
    };
    if BUSY.swap(true, SeqCst) {
        return;
    }
    // No heap allocation or application locks on the failing thread.
    unsafe {
        let code = if fault.is_null() {
            0
        } else {
            (*(*fault).ExceptionRecord).ExceptionCode as u32
        };
        let mut line = [0u8; 128];
        let mut out = &mut line[..];
        let now = seconds();
        let _ = writeln!(
            out,
            "{now} pid={} {reason} code={code:#010x}",
            GetCurrentProcessId()
        );
        let len = 128 - out.len();
        if log.write_all(&line[..len]).is_ok() {
            let _ = log.set_len(offset + len as u64);
        }
        let ready = READY.load(SeqCst);
        if ready.is_null() {
            return;
        }
        THREAD.store(GetCurrentThreadId(), SeqCst);
        FAULT.store(fault, SeqCst);
        SetEvent(ready);
        // Exception pointers are borrowed until this callback returns. A
        // damaged loader can deadlock DbgHelp, so bound the wait.
        if WaitForSingleObject(DONE.load(SeqCst), 10000) != WAIT_OBJECT_0 && !fault.is_null() {
            TerminateProcess(GetCurrentProcess(), code);
        }
    }
}

// Stable Rust has no stable allocation-error hook. Observe System returning
// null without changing the caller's allocation or recovery semantics.
struct TracedSystem;
#[global_allocator]
static ALLOC: TracedSystem = TracedSystem;

fn checked(p: *mut u8) -> *mut u8 {
    if p.is_null() {
        record("out of memory", null_mut());
    }
    p
}

// SAFETY: all requests, including alignment and size, pass through unchanged.
unsafe impl GlobalAlloc for TracedSystem {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        checked(unsafe { System.alloc(l) })
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        checked(unsafe { System.alloc_zeroed(l) })
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        checked(unsafe { System.realloc(p, l, n) })
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
}

#[test]
fn clean_shutdown_preserves_an_earlier_unconfirmed_exit() {
    let path = std::env::temp_dir().join(format!("sugento-crash-{}.log", std::process::id()));
    let file = File::create_new(&path).unwrap();
    let (file, _) = arm(file).unwrap();
    let previous = std::fs::read_to_string(&path).unwrap();
    assert!(previous.contains("exit unconfirmed"));
    let (file, offset) = arm(file).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 2);
    file.set_len(offset).unwrap();
    drop(file);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), previous);
    std::fs::remove_file(path).unwrap();
}
