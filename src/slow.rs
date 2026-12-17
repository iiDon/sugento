//! Slow-call guard: counts any `update` or `view` call that takes longer than
//! `LIMIT` and, in a debug build (or with `SUGENTO_SLOW_LOG` set), logs it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// One call longer than this is slow.
pub const LIMIT: Duration = Duration::from_millis(100);

static SLOW: AtomicU64 = AtomicU64::new(0);
static WORST_MS: AtomicU64 = AtomicU64::new(0);

fn enabled() -> bool {
    cfg!(debug_assertions) || std::env::var_os("SUGENTO_SLOW_LOG").is_some()
}

/// Runs `call`; counts it, and logs it to stderr, when it is slow.
pub fn timed<T>(what: &'static str, name: String, call: impl FnOnce() -> T) -> T {
    if let Some(beat) = WATCH.get() {
        *beat.lock().unwrap() = Beat::new(what, name.clone());
    }
    let start = Instant::now();
    let out = call();
    let took = start.elapsed();
    crate::perf::count(what, &name, took);
    if let Some(beat) = WATCH.get() {
        beat.lock().unwrap().finished();
    }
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

// The longest normal interval between Tick messages is 990 ms. Keep
// watching between calls too, e.g. while presenting a frame in the driver.
const HANG: Duration = Duration::from_secs(5);
static WATCH: OnceLock<Mutex<Beat>> = OnceLock::new();

struct Beat {
    at: Instant,
    what: &'static str,
    name: String,
    active: bool,
    reported: bool,
}

impl Beat {
    fn new(what: &'static str, name: String) -> Self {
        Self {
            at: Instant::now(),
            what,
            name,
            active: true,
            reported: false,
        }
    }

    fn finished(&mut self) {
        self.at = Instant::now();
        self.active = false;
        self.reported = false;
    }

    fn sample(&mut self, previous: Instant, now: Instant) -> Option<String> {
        // Windows Instant includes suspend time. Require five more seconds
        // of missing UI progress if the watchdog itself stopped running.
        if now.duration_since(previous) > Duration::from_secs(2) {
            self.at = now;
            return None;
        }
        self.check(now)
    }

    fn check(&mut self, now: Instant) -> Option<String> {
        if self.reported || now.duration_since(self.at) <= HANG {
            return None;
        }
        self.reported = true;
        let phase = if self.active { "" } else { "after " };
        Some(
            format!("window hang: {phase}{} {}", self.what, self.name)
                .trim_end()
                .into(),
        )
    }
}

pub fn watch() {
    let beat = WATCH.get_or_init(|| Mutex::new(Beat::new("startup", String::new())));
    let _ = std::thread::Builder::new()
        .name("window-watchdog".into())
        .spawn(move || {
            let mut previous = Instant::now();
            loop {
                std::thread::sleep(Duration::from_millis(250));
                let now = Instant::now();
                let reason = beat.lock().unwrap().sample(previous, now);
                previous = now;
                if let Some(reason) = reason {
                    crate::store::log_exit(&reason);
                }
            }
        });
}

/// Derived Debug writes the variant first. Stop before any field (which
/// could contain a prompt, file path, etc.) is formatted.
pub fn label(value: &dyn std::fmt::Debug) -> String {
    struct Variant(String);
    impl std::fmt::Write for Variant {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            self.0.extend(
                text.chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .take(64),
            );
            Err(std::fmt::Error)
        }
    }
    let mut variant = Variant(String::new());
    let _ = std::fmt::write(&mut variant, format_args!("{value:?}"));
    variant.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_payload_never_enters_trace() {
        assert_eq!(label(&Some("secret\nline")), "Some");
        assert_eq!(label(&crate::Message::Quit), "Quit");
    }

    #[test]
    fn a_resume_starts_a_fresh_timeout() {
        let mut beat = Beat::new("view", String::new());
        let wake = beat.at + Duration::from_secs(3600);
        assert!(beat.sample(beat.at, wake).is_none());
        assert!(
            beat.sample(wake + HANG - Duration::from_millis(250), wake + HANG)
                .is_none()
        );
        assert_eq!(
            beat.sample(wake + HANG, wake + HANG + Duration::from_millis(250))
                .unwrap(),
            "window hang: view"
        );
    }

    #[test]
    fn stalled_call_reports_once_and_rearms_after_progress() {
        let mut beat = Beat::new("update", "Tick".into());
        let now = beat.at;
        assert!(beat.check(now + HANG).is_none());
        assert_eq!(
            beat.check(now + HANG + Duration::from_millis(1)).unwrap(),
            "window hang: update Tick"
        );
        assert!(beat.check(now + HANG + HANG).is_none());
        beat.finished();
        assert_eq!(
            beat.check(beat.at + HANG + HANG).unwrap(),
            "window hang: after update Tick"
        );
    }
}
