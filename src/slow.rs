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
                    eprintln!("IDLE: no update or view for {} ms; the last was {label}", end.elapsed().as_millis());
                }
                let now = RUNNING.lock().ok().and_then(|n| n.clone());
                if let Some((what, since)) = now
                    && since.elapsed() > Duration::from_secs(1)
                    && told != Some(since)
                {
                    told = Some(since);
                    eprintln!("STUCK: {what} has run {} ms and not returned", since.elapsed().as_millis());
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
    (SLOW.load(Ordering::Relaxed), WORST_MS.load(Ordering::Relaxed))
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
