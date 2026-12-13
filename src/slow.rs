//! Slow-call guard: counts and logs any `update` or `view` call that takes
//! longer than `LIMIT`, so a freeze of the window thread shows up in the log.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// One call longer than this is slow.
pub const LIMIT: Duration = Duration::from_millis(100);

/// Is the slow-call log on? Always in a debug build.
fn enabled() -> bool {
    cfg!(debug_assertions) || std::env::var_os("SUGENTO_SLOW_LOG").is_some()
}

/// The call that runs now: what, its label, and when it began.
static RUNNING: std::sync::Mutex<Option<(String, Instant)>> = std::sync::Mutex::new(None);

/// Notes the call that starts. A watchdog thread (debug builds, or with
/// `SUGENTO_SLOW_LOG`) prints a call that has not returned after a second,
/// because a call that never returns is never logged by `timed` itself.
fn watch(what: &str, name: &str, start: Instant) {
    if !enabled() {
        return;
    }
    static DOG: std::sync::Once = std::sync::Once::new();
    DOG.call_once(|| {
        std::thread::spawn(|| {
            let mut told = None;
            let mut told_idle: Option<Instant> = None;
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let idle = LAST_END.lock().ok().and_then(|l| l.clone());
                if let Some((end, label)) = idle
                    && RUNNING.lock().is_ok_and(|n| n.is_none())
                    && end.elapsed() > Duration::from_secs(2)
                    && told_idle != Some(end)
                {
                    told_idle = Some(end);
                    eprintln!(
                        "IDLE: no update or view for {} ms; the last was {label}\n{}",
                        end.elapsed().as_millis(),
                        stack::dump()
                    );
                }
                let now = RUNNING.lock().ok().and_then(|n| n.clone());
                if let Some((what, since)) = now
                    && since.elapsed() > Duration::from_secs(1)
                    && told != Some(since)
                {
                    told = Some(since);
                    eprintln!(
                        "STUCK: {what} has run {} ms and not returned\n{}",
                        since.elapsed().as_millis(),
                        stack::dump()
                    );
                }
            }
        });
    });
    if let Ok(mut now) = RUNNING.lock() {
        *now = Some((format!("{what} {name}"), start));
    }
}

static LAST_END: std::sync::Mutex<Option<(Instant, String)>> = std::sync::Mutex::new(None);

static SLOW: AtomicU64 = AtomicU64::new(0);
static WORST_MS: AtomicU64 = AtomicU64::new(0);

/// Runs `call`; counts and logs it (stderr, debug builds) when it is slow.
pub fn timed<T>(what: &str, name: String, call: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    if enabled() {
        stack::note_main();
        if let Ok(mut last) = LAST_END.lock() {
            if let Some((end, before)) = last.as_ref()
                && start.duration_since(*end) > Duration::from_millis(500)
            {
                eprintln!(
                    "GAP: {} ms of the window thread outside update/view, after {before}, before {what} {name}",
                    start.duration_since(*end).as_millis()
                );
            }
            *last = None;
        }
    }
    watch(what, &name, start);
    let out = call();
    let took = start.elapsed();
    if let Ok(mut now) = RUNNING.lock() {
        *now = None;
    }
    if enabled()
        && let Ok(mut last) = LAST_END.lock()
    {
        *last = Some((Instant::now(), format!("{what} {name}")));
    }
    if took > LIMIT {
        SLOW.fetch_add(1, Ordering::Relaxed);
        WORST_MS.fetch_max(took.as_millis() as u64, Ordering::Relaxed);
        if cfg!(debug_assertions) || std::env::var_os("SUGENTO_SLOW_LOG").is_some() {
            eprintln!("slow {what}: {} took {} ms", name, took.as_millis());
        }
    }
    out
}

/// How many calls were slow so far, and the worst one in ms.
#[allow(dead_code)]
pub fn stats() -> (u64, u64) {
    (
        SLOW.load(Ordering::Relaxed),
        WORST_MS.load(Ordering::Relaxed),
    )
}

/// The start of a value's Debug text (60 characters at most), cheap even for
/// a huge message because formatting stops at the limit. Empty when the log is off.
pub fn label(value: &dyn std::fmt::Debug) -> String {
    if !(cfg!(debug_assertions) || std::env::var_os("SUGENTO_SLOW_LOG").is_some()) {
        return String::new();
    }
    struct Cut(String);
    impl std::fmt::Write for Cut {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            for c in text.chars() {
                if self.0.chars().count() >= 60 {
                    return Err(std::fmt::Error);
                }
                self.0.push(c);
            }
            Ok(())
        }
    }
    let mut cut = Cut(String::new());
    let _ = std::fmt::write(&mut cut, format_args!("{value:?}"));
    cut.0
}

/// Debug builds on Windows: the window thread's stack, printed by the
/// watchdog when that thread has been away from update/view for seconds.
#[cfg(all(windows, debug_assertions))]
mod stack {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Diagnostics::Debug::*;
    use windows_sys::Win32::System::Threading::*;

    pub static MAIN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    pub fn note_main() {
        use std::sync::atomic::Ordering::Relaxed;
        if MAIN.load(Relaxed) == 0 {
            // SAFETY: plain query of the calling thread's id.
            MAIN.store(unsafe { GetCurrentThreadId() }, Relaxed);
        }
    }

    pub fn dump() -> String {
        use std::sync::atomic::Ordering::Relaxed;
        let id = MAIN.load(Relaxed);
        if id == 0 {
            return String::new();
        }
        let mut out = String::new();
        // SAFETY: the thread is suspended while its context is read, then
        // resumed; every buffer is local and sized as the API wants.
        unsafe {
            let process: HANDLE = GetCurrentProcess();
            let dir = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.display().to_string()))
                .unwrap_or_default();
            let path: Vec<u8> = dir.bytes().chain(std::iter::once(0)).collect();
            SymSetOptions(0x2 | 0x40); // undecorated names, load any pdb
            SymInitialize(process, path.as_ptr(), 1);
            SymRefreshModuleList(process);
            let thread = OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                id,
            );
            if thread.is_null() {
                return "no thread handle".into();
            }
            SuspendThread(thread);
            let mut context: CONTEXT = std::mem::zeroed();
            context.ContextFlags = CONTEXT_ALL_AMD64;
            let got = GetThreadContext(thread, &mut context);
            let err = windows_sys::Win32::Foundation::GetLastError();
            out.push_str(&format!(
                "  ctx ok={got} err={err} rip={:#x}\n",
                context.Rip
            ));
            if got != 0 {
                let mut frame: STACKFRAME64 = std::mem::zeroed();
                frame.AddrPC.Offset = context.Rip;
                frame.AddrPC.Mode = AddrModeFlat;
                frame.AddrFrame.Offset = context.Rbp;
                frame.AddrFrame.Mode = AddrModeFlat;
                frame.AddrStack.Offset = context.Rsp;
                frame.AddrStack.Mode = AddrModeFlat;
                let mut pcs = [0u64; 40];
                let mut n = 0;
                while n < 40 {
                    let ok = StackWalk64(
                        0x8664,
                        process,
                        thread,
                        &mut frame,
                        (&mut context as *mut CONTEXT).cast(),
                        None,
                        Some(SymFunctionTableAccess64),
                        Some(SymGetModuleBase64),
                        None,
                    );
                    if ok == 0 || frame.AddrPC.Offset == 0 {
                        break;
                    }
                    pcs[n] = frame.AddrPC.Offset;
                    n += 1;
                }
                ResumeThread(thread);
                CloseHandle(thread);
                for &pc in &pcs[..n] {
                    #[repr(C)]
                    struct Buf {
                        info: SYMBOL_INFO,
                        name: [u8; 256],
                    }
                    let mut buf: Buf = std::mem::zeroed();
                    buf.info.SizeOfStruct = std::mem::size_of::<SYMBOL_INFO>() as u32;
                    buf.info.MaxNameLen = 255;
                    let mut shift = 0u64;
                    if SymFromAddr(process, pc, &mut shift, &mut buf.info) != 0 {
                        let name = std::slice::from_raw_parts(
                            buf.info.Name.as_ptr().cast::<u8>(),
                            buf.info.NameLen as usize,
                        );
                        out.push_str(&format!("  {}\n", String::from_utf8_lossy(name)));
                    } else {
                        out.push_str(&format!("  {pc:#x}\n"));
                    }
                }
            } else {
                ResumeThread(thread);
                CloseHandle(thread);
            }
        }
        out
    }
}

#[cfg(not(all(windows, debug_assertions)))]
mod stack {
    pub fn note_main() {}
    pub fn dump() -> String {
        String::new()
    }
}
