//! Slow-call guard: counts any `update` or `view` call that takes longer than
//! `LIMIT` and, in a debug build (or with `SUGENTO_SLOW_LOG` set), logs it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// One call longer than this is slow.
pub const LIMIT: Duration = Duration::from_millis(100);

static SLOW: AtomicU64 = AtomicU64::new(0);
static WORST_MS: AtomicU64 = AtomicU64::new(0);

fn enabled() -> bool {
    cfg!(debug_assertions) || std::env::var_os("SUGENTO_SLOW_LOG").is_some()
}

/// Runs `call`; counts it, and logs it to stderr, when it is slow.
pub fn timed<T>(what: &str, name: String, call: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let out = call();
    let took = start.elapsed();
    if took > LIMIT {
        SLOW.fetch_add(1, Ordering::Relaxed);
        WORST_MS.fetch_max(took.as_millis() as u64, Ordering::Relaxed);
        if enabled() {
            eprintln!("slow {what}: {name} took {} ms", took.as_millis());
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
    if !enabled() {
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
