//! Saves and loads the app's data as one JSON file in the user's config folder.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::card_tools;
use crate::model::{self, State};

/// Where the data lives. `SUGENTO_HOME` moves it, which keeps test runs
/// away from the real data. A debug or test build without it uses
/// `Sugento-dev`, never the real `Sugento` folder.
pub fn folder() -> Option<PathBuf> {
    // A test-only start switch (debug builds, not unit tests, which have their
    // own per-test folders): its folder must be passed in explicitly, and is
    // guarded on every use. Without one, the real folder is never reached.
    #[cfg(all(debug_assertions, not(test)))]
    if TEST_ONLY_SWITCH.load(std::sync::atomic::Ordering::SeqCst) {
        let own = EXPLICIT
            .get()
            .expect("a test-only switch reached the data folder without passing its own");
        assert_not_real_folder(own);
        return Some(own.clone());
    }
    #[cfg(test)]
    if let Some(own) = TEST_FOLDER.with(|own| own.borrow().as_ref().map(|own| own.0.clone())) {
        assert_not_real_folder(&own);
        return Some(own);
    }
    #[cfg(test)]
    {
        // Under test the default resolver never returns a real folder: a test
        // must have its own folder (`test_app`) or set `SUGENTO_HOME`.
        let home = std::env::var_os("SUGENTO_HOME")
            .expect("a test reached the default data folder: give it its own folder");
        let home = PathBuf::from(home);
        assert_not_real_folder(&home);
        Some(home)
    }
    #[cfg(not(test))]
    folder_in(std::env::var_os("SUGENTO_HOME"), dirs::config_dir())
}

#[cfg(debug_assertions)]
static EXPLICIT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
#[cfg(debug_assertions)]
static TEST_ONLY_SWITCH: AtomicBool = AtomicBool::new(false);

/// Called at start-up, before anything else, when the command line has a
/// test-only switch: from now on `folder()` panics unless the switch passed
/// its own folder to `use_explicit_test_folder`.
#[cfg(debug_assertions)]
pub(crate) fn enter_test_only_switch() {
    TEST_ONLY_SWITCH.store(true, Ordering::SeqCst);
}

/// For test-only start switches (`--check-worktree`, `--mail-once`): the data
/// folder is given here, never read from the environment or the config folder.
/// Panics when it is a real data folder (or a parent or child of one), and
/// again on every `folder()` call after.
#[cfg(debug_assertions)]
pub(crate) fn use_explicit_test_folder(home: &Path) {
    assert_not_real_folder(home);
    assert!(
        EXPLICIT.set(home.to_path_buf()).is_ok(),
        "the test data folder was already set"
    );
}

/// Turns a path into a comparable one. Walks it part by part and follows
/// links as it goes, so `link\..` means the parent of the link's target, as the
/// OS sees it. Parts that do not exist yet are kept as they are.
fn resolve(path: &Path) -> PathBuf {
    let mut at = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => {
                at.pop();
            }
            std::path::Component::CurDir => {}
            other => at.push(other),
        }
        if let Ok(real) = std::fs::canonicalize(&at) {
            at = real;
        }
    }
    at
}

/// Says why `folder` must not be written by a test: it is the real `Sugento`
/// or `Sugento-dev` folder under `config`, or a parent or a child of one
/// (links are followed first).
pub(crate) fn real_folder_problem(folder: &Path, config: &Path) -> Option<String> {
    let norm = |path: &Path| resolve(path).to_string_lossy().to_lowercase();
    let folder_text = norm(folder);
    let folder_path = Path::new(&folder_text);
    for name in ["Sugento", "Sugento-dev"] {
        let real = norm(&config.join(name));
        let real_path = Path::new(&real);
        if real_path.starts_with(folder_path) || folder_path.starts_with(real_path) {
            return Some(format!(
                "{} is the real {name} data folder, a parent or a child of it",
                folder.display()
            ));
        }
    }
    None
}

/// The one guard for every test and test-only path that writes app state:
/// panics when `folder` is the real data folder (or a parent of it).
pub(crate) fn assert_not_real_folder(folder: &Path) {
    assert_not_real_with(folder, dirs::config_dir().as_deref());
}

/// Like `assert_not_real_folder`, with the config folder given. Without one the
/// real folder is unknown, so nothing can be told apart: refuse.
pub(crate) fn assert_not_real_with(folder: &Path, config: Option<&Path>) {
    let Some(config) = config else {
        panic!("refusing: the real data folder is unknown");
    };
    assert_not_real_in(folder, config);
}

/// Like `assert_not_real_folder`, with the config folder given (for tests).
pub(crate) fn assert_not_real_in(folder: &Path, config: &Path) {
    if let Some(problem) = real_folder_problem(folder, config) {
        panic!("refusing to use a real data folder: {problem}");
    }
}

#[cfg(test)]
thread_local! {
    /// A test's own data folder, so tests never share one `state.json`.
    pub(crate) static TEST_FOLDER: std::cell::RefCell<Option<TestFolder>> =
        const { std::cell::RefCell::new(None) };
}

/// Removes the folder when the test's thread ends.
#[cfg(test)]
pub(crate) struct TestFolder(pub(crate) PathBuf);

#[cfg(test)]
impl Drop for TestFolder {
    fn drop(&mut self) {
        // A save still on its way would make the folder again.
        WRITER.flush(Some(&self.0.join("state.json")), LOAD_WAIT);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn folder_in(home: Option<std::ffi::OsString>, config: Option<PathBuf>) -> Option<PathBuf> {
    match home {
        Some(home) => Some(PathBuf::from(home)),
        None => Some(config?.join(folder_name())),
    }
}

pub(crate) fn folder_name() -> &'static str {
    if cfg!(debug_assertions) || cfg!(test) {
        "Sugento-dev"
    } else {
        "Sugento"
    }
}

static EXIT_LOG_ENABLED: AtomicBool = AtomicBool::new(false);

pub fn start_exit_log(_owner: &crate::lock::Lock) {
    EXIT_LOG_ENABLED.store(true, Ordering::Relaxed);
    log_exit(concat!("start v", env!("CARGO_PKG_VERSION")));
}

/// Adds one line to `exit.log` in the data folder: time (seconds since 1970),
/// pid and why the app ended. Only the last 50 lines are kept. Never fails
/// loudly: a log must not stop an exit.
pub fn log_exit(reason: &str) {
    if !EXIT_LOG_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    // The watchdog and window thread can both update the rolling log.
    static WRITER: Mutex<()> = Mutex::new(());
    let _guard = WRITER.lock().unwrap_or_else(PoisonError::into_inner);
    log_line("exit.log", reason);
}

/// Adds one line (a few hundred characters at most) to the named log in the
/// data folder, like `log_exit`. Never fails loudly.
pub fn log_line(name: &str, reason: &str) {
    let Some(path) = folder().map(|f| f.join(name)) else {
        return;
    };
    let line = timed_line(std::process::id(), reason);
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let mut lines: Vec<&str> = old.lines().collect();
    lines.push(&line);
    let from = lines.len().saturating_sub(50);
    let _ = std::fs::write(&path, lines[from..].join("\n") + "\n");
}

fn timed_line(pid: u32, reason: &str) -> String {
    let reason: String = reason.chars().take(300).collect();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let reason = reason.replace(['\r', '\n'], " ");
    format!("{now} pid={pid} {reason}")
}

/// The watcher no longer owns the folder lock. Append once, never rewrite
/// a snapshot that could erase the next app's start. That app rotates the log.
#[cfg(windows)]
pub fn append_line(path: &Path, pid: u32, reason: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(format!("{}\n", timed_line(pid, reason)).as_bytes());
    }
}

fn file() -> Option<PathBuf> {
    Some(folder()?.join("state.json"))
}

/// Set when the saved file could not be read and could not be copied aside.
/// Saving then does nothing for the rest of this run, so the file stays.
static BLOCKED: AtomicBool = AtomicBool::new(false);

/// One backup for each start of the app.
static BACKED_UP: AtomicBool = AtomicBool::new(false);

/// The one writer of `state.json` (#525).
static WRITER: Writer = Writer::new(Duration::from_secs(1));

/// How long Quit waits for the last save. A busy disk once took 22 s for one
/// write; longer than this and the user would think the app hangs.
pub(crate) const QUIT_WAIT: Duration = Duration::from_secs(15);

/// How long a load waits for a save of the same file that is still going.
const LOAD_WAIT: Duration = Duration::from_secs(30);

pub fn load() -> State {
    file()
        .map(|path| {
            // A save still on its way is read back, not an older file.
            WRITER.flush(Some(&path), LOAD_WAIT);
            load_from(&path, &BLOCKED, keep_bad_copy)
        })
        .unwrap_or_default()
}

/// Makes the JSON text here and hands it to the writer thread: the UI thread
/// never waits for the disk (#525). False when nothing will be saved, or
/// when the last write failed (the writer keeps trying).
pub fn save(state: &State) -> bool {
    if BLOCKED.load(Ordering::SeqCst) {
        return false;
    }
    let Some(path) = file() else {
        return false;
    };
    static STARTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let started = *STARTED
        .get_or_init(|| WRITER.start(|path, text| save_text(path, text, &BLOCKED, &BACKED_UP)));
    if !started {
        // No thread could be made: write here, as before.
        return save_to(&path, state, &BLOCKED, &BACKED_UP);
    }
    // The text costs the same as a deep copy of the data (see `perf_tests`),
    // and a replaced text is cheap to free, so it is made here.
    let text = match serde_json::to_vec(state) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("Could not save {}: {error}", path.display());
            return false;
        }
    };
    WRITER.put(path, text);
    !WRITER.failing()
}

/// The old way: writes on the calling thread (for `perf_tests`).
#[cfg(test)]
pub(crate) fn save_here(state: &State) -> bool {
    file().is_some_and(|path| save_to(&path, state, &BLOCKED, &AtomicBool::new(true)))
}

/// True while the newest data could not be written; the writer tries again.
pub fn save_failing() -> bool {
    WRITER.failing()
}

/// On Quit: waits until the last save is on the disk, at most `QUIT_WAIT`.
/// Says whether everything was written.
pub fn finish() -> bool {
    finish_within(QUIT_WAIT)
}

/// Like `finish`, for ends that give little time: Windows signing out or
/// shutting down (it can end the app as soon as the message is answered),
/// and a panic. The last save is made before the change is shown, so the
/// text waiting here is whole data, never half a change.
pub fn finish_within(wait: Duration) -> bool {
    // The writer thread itself (a panic inside a write) would wait for its
    // own write.
    if std::thread::current().name() == Some("state-writer") {
        return false;
    }
    let done = WRITER.flush(None, wait);
    if !done {
        eprintln!("The last save did not reach the disk in {wait:?}.");
        log_exit("quit: the last save did not finish");
    }
    done
}

/// Writes saves on its own thread. Only the newest data for a file waits:
/// an older one is dropped when a newer one comes, so saves never go out of
/// order and a slow disk never builds a queue. A failed write is tried
/// again, after a wait that doubles each time (up to 32 times `retry`),
/// unless something waits in `flush`.
struct Writer {
    queue: Mutex<Queue>,
    /// Told when data comes, a write ends or a flush starts.
    changed: std::sync::Condvar,
    /// The last write failed. Read without the lock, on every tick.
    failing: AtomicBool,
    retry: Duration,
}

struct Queue {
    /// The newest data not yet written, for each file.
    pending: std::collections::BTreeMap<PathBuf, Vec<u8>>,
    /// The file being written now.
    writing: Option<PathBuf>,
    /// Failed writes in a row, and when the last one failed.
    failures: u32,
    failed_at: Option<Instant>,
    /// Calls waiting in `flush`: while there are any, a failed write is
    /// tried again after `retry`, not the longer wait.
    flushing: u32,
}

impl Writer {
    const fn new(retry: Duration) -> Self {
        Self {
            queue: Mutex::new(Queue {
                pending: std::collections::BTreeMap::new(),
                writing: None,
                failures: 0,
                failed_at: None,
                flushing: 0,
            }),
            changed: std::sync::Condvar::new(),
            failing: AtomicBool::new(false),
            retry,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts the thread. False when it could not be made.
    fn start(&'static self, write: impl Fn(&Path, &[u8]) -> bool + Send + 'static) -> bool {
        std::thread::Builder::new()
            .name("state-writer".into())
            .spawn(move || self.run(write))
            .is_ok()
    }

    fn put(&self, path: PathBuf, text: Vec<u8>) {
        // An older text that was never written is dropped.
        self.lock().pending.insert(path, text);
        self.changed.notify_all();
    }

    fn failing(&self) -> bool {
        self.failing.load(Ordering::SeqCst)
    }

    fn run(&self, write: impl Fn(&Path, &[u8]) -> bool) {
        let mut queue = self.lock();
        loop {
            if let Some(at) = queue.failed_at {
                let doubled = self
                    .retry
                    .saturating_mul(1u32 << (queue.failures.clamp(1, 6) - 1));
                loop {
                    let wait = if queue.flushing > 0 {
                        self.retry
                    } else {
                        doubled
                    };
                    let left = wait.saturating_sub(at.elapsed());
                    if left.is_zero() {
                        break;
                    }
                    queue = self
                        .changed
                        .wait_timeout(queue, left)
                        .unwrap_or_else(PoisonError::into_inner)
                        .0;
                }
            }
            let Some((path, text)) = queue.pending.pop_first() else {
                queue = self
                    .changed
                    .wait_while(queue, |queue| queue.pending.is_empty())
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            queue.writing = Some(path.clone());
            drop(queue);
            // A panic in a write must not end the thread: later saves would
            // then wait for ever.
            let written =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| write(&path, &text)))
                    .unwrap_or(false);
            queue = self.lock();
            queue.writing = None;
            if written {
                queue.failures = 0;
                queue.failed_at = None;
            } else {
                queue.failures = queue.failures.saturating_add(1);
                queue.failed_at = Some(Instant::now());
                // Kept for the next try, unless newer data came meanwhile.
                queue.pending.entry(path).or_insert(text);
            }
            self.failing.store(!written, Ordering::SeqCst);
            self.changed.notify_all();
        }
    }

    /// Waits until the data for `path` (all files when `None`) is written,
    /// at most `timeout`. Says whether it was.
    fn flush(&self, path: Option<&Path>, timeout: Duration) -> bool {
        let busy = |queue: &Queue| match path {
            Some(path) => {
                queue.pending.contains_key(path) || queue.writing.as_deref() == Some(path)
            }
            None => !queue.pending.is_empty() || queue.writing.is_some(),
        };
        let mut queue = self.lock();
        if !busy(&queue) {
            return true;
        }
        queue.flushing += 1;
        self.changed.notify_all();
        let (mut queue, _) = self
            .changed
            .wait_timeout_while(queue, timeout, |queue| busy(queue))
            .unwrap_or_else(PoisonError::into_inner);
        queue.flushing -= 1;
        !busy(&queue)
    }
}

/// Reads the data. A file that is there but cannot be read is copied aside
/// with `keep`, because the next save writes over it. If that copy fails,
/// `blocked` is set.
fn load_from(path: &Path, blocked: &AtomicBool, keep: impl Fn(&Path) -> bool) -> State {
    let state = match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).ok(),
        // No file yet: this is the first start.
        Err(error) if error.kind() == ErrorKind::NotFound => return State::default(),
        Err(_) => None,
    };
    let state = state.map(|mut state: State| {
        state.projects.iter_mut().for_each(card_tools::upgrade);
        // A hand-edited or old value never shows outside the stepper's range.
        for project in &mut state.projects {
            // Earlier versions saved the lines without a sequence number.
            project.decided = project.decided.max(project.decisions.len() as u64);
            project.quiet_minutes = project
                .quiet_minutes
                .clamp(crate::resume::MIN_QUIET, crate::resume::MAX_QUIET);
        }
        state.apply_live_default();
        state
    });
    state.unwrap_or_else(|| {
        if !keep(path) {
            eprintln!(
                "Could not read or copy {}. Nothing will be saved in this run.",
                path.display()
            );
            blocked.store(true, Ordering::SeqCst);
        }
        State::default()
    })
}

/// Copies the file to `state.json.bad-<unix seconds>`. An older copy is never
/// written over: a second one in the same second gets `-1`, `-2` and so on.
/// Says whether the copy was made.
fn keep_bad_copy(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let name = format!("json.bad-{}", model::now());
    for number in 0..100 {
        let copy = match number {
            0 => path.with_extension(&name),
            _ => path.with_extension(format!("{name}-{number}")),
        };
        match std::fs::File::create_new(copy) {
            Ok(mut file) => return file.write_all(&bytes).is_ok(),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(_) => return false,
        }
    }
    false
}

fn save_to(path: &Path, state: &State, blocked: &AtomicBool, backed_up: &AtomicBool) -> bool {
    match serde_json::to_vec(state) {
        Ok(text) => save_text(path, &text, blocked, backed_up),
        Err(error) => {
            eprintln!("Could not save {}: {error}", path.display());
            false
        }
    }
}

/// Backs up the old file once per start, then writes `text` (#525: on the
/// writer thread).
fn save_text(path: &Path, text: &[u8], blocked: &AtomicBool, backed_up: &AtomicBool) -> bool {
    if blocked.load(Ordering::SeqCst) {
        return false;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // A failed backup is tried again at the next save.
    if !backed_up.load(Ordering::SeqCst) {
        match back_up(path) {
            Ok(()) => backed_up.store(true, Ordering::SeqCst),
            Err(error) => eprintln!("Could not back up {}: {error}", path.display()),
        }
    }
    let written = write(path, text);
    if let Err(error) = &written {
        eprintln!("Could not save {}: {error}", path.display());
    }
    written.is_ok()
}

fn write(path: &Path, text: &[u8]) -> std::io::Result<()> {
    // One write at a time: two would share the second file.
    static WRITING: Mutex<()> = Mutex::new(());
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    // Write to a second file first, so a crash never leaves half a file.
    let temporary = path.with_extension("json.tmp");
    write_synced(&temporary, text)?;
    rename(&temporary, path)?;
    sync_folder(path);
    Ok(())
}

/// Writes a file and waits until the disk has it, so the rename after it
/// can never point at a file whose bytes are not stored yet.
fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// On Unix a rename is only kept after a crash once the folder is synced.
/// Windows has no such step. A failure here is not a failed save.
fn sync_folder(path: &Path) {
    #[cfg(unix)]
    if let Some(parent) = path.parent()
        && let Ok(folder) = std::fs::File::open(parent)
    {
        let _ = folder.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Copies the file to `state.json.bak`. A file that does not load as a `State`
/// is skipped, so it cannot replace a good backup. That, and having no file,
/// count as done: there is nothing to back up.
fn back_up(path: &Path) -> std::io::Result<()> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if serde_json::from_slice::<State>(&bytes).is_err() {
        return Ok(());
    }
    // A copy that fails halfway must not damage the older backup.
    let temporary = path.with_extension("json.bak.tmp");
    write_synced(&temporary, &bytes)?;
    rename(&temporary, &path.with_extension("json.bak"))
}

/// Renames a file. On Windows, antivirus or a reader can hold the target for
/// a moment and the rename then fails with "Access is denied", so it is tried
/// a few more times.
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    retry_denied(
        || std::fs::rename(from, to),
        10,
        std::time::Duration::from_millis(30),
    )
}

fn retry_denied(
    mut operation: impl FnMut() -> std::io::Result<()>,
    tries: u32,
    wait: std::time::Duration,
) -> std::io::Result<()> {
    let mut left = if cfg!(windows) { tries } else { 0 };
    loop {
        match operation() {
            Err(error) if left > 0 && error.kind() == ErrorKind::PermissionDenied => {
                left -= 1;
                std::thread::sleep(wait);
            }
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, Role, Who};

    #[test]
    fn debug_build_without_a_home_uses_the_dev_folder_never_the_real_one() {
        let config = Some(PathBuf::from("cfg"));
        assert_eq!(
            folder_in(None, config.clone()),
            Some(PathBuf::from("cfg").join("Sugento-dev"))
        );
        // An explicit folder is used as given.
        assert_eq!(
            folder_in(Some("mine".into()), config),
            Some(PathBuf::from("mine"))
        );
        assert_eq!(folder_in(None, None), None);
    }

    #[test]
    fn guard_refuses_real_folders_and_their_parents() {
        let config = std::env::temp_dir().join(format!("sugento-guard-{}", std::process::id()));
        for name in ["Sugento", "Sugento-dev"] {
            assert!(real_folder_problem(&config.join(name), &config).is_some());
        }
        // A parent of a real folder, and a dotted way to the same folder.
        assert!(real_folder_problem(&config, &config).is_some());
        assert!(
            real_folder_problem(&config.join("x").join("..").join("Sugento"), &config).is_some()
        );
        // Own temp folders and siblings are fine.
        assert!(real_folder_problem(&config.join("Sugento-test"), &config).is_none());
        assert!(
            real_folder_problem(&std::env::temp_dir().join("sugento-other"), &config).is_none()
        );
    }

    #[test]
    #[should_panic(expected = "refusing: the real data folder is unknown")]
    fn guard_panics_when_the_config_folder_is_unknown() {
        assert_not_real_with(&std::env::temp_dir().join("sugento-anything"), None);
    }

    /// A stand-in config folder; the real ones are never touched.
    fn stand_in(name: &str) -> PathBuf {
        let config = temp_folder(&format!("guard-{name}"));
        std::fs::create_dir_all(config.join("Sugento-dev")).unwrap();
        config
    }

    #[test]
    #[should_panic(expected = "refusing to use a real data folder")]
    fn guard_panics_on_the_real_folder() {
        let config = stand_in("real");
        assert_not_real_in(&config.join("Sugento-dev"), &config);
    }

    #[test]
    #[should_panic(expected = "refusing to use a real data folder")]
    fn guard_panics_on_a_parent() {
        let config = stand_in("parent");
        assert_not_real_in(&config, &config);
    }

    #[test]
    #[should_panic(expected = "refusing to use a real data folder")]
    fn guard_panics_on_a_child() {
        let config = stand_in("child");
        assert_not_real_in(&config.join("Sugento-dev").join("sub"), &config);
    }

    #[test]
    #[should_panic(expected = "refusing to use a real data folder")]
    fn guard_panics_on_a_link_into_the_real_folder() {
        let config = stand_in("link");
        let link = temp_folder("guard-link-from").join("link");
        let target = config.join("Sugento-dev");
        #[cfg(windows)]
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .is_ok_and(|out| out.status.success());
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&target, &link).is_ok();
        assert!(made, "could not make the link");
        assert_not_real_in(&link.join("sub"), &config);
    }

    #[test]
    #[should_panic(expected = "refusing to use a real data folder")]
    fn guard_panics_on_dotdot_after_a_link() {
        let config = stand_in("dotdot");
        let deep = config.join("Sugento-dev").join("a").join("b");
        std::fs::create_dir_all(&deep).unwrap();
        let link = temp_folder("guard-dotdot-from").join("link");
        #[cfg(windows)]
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&deep)
            .output()
            .is_ok_and(|out| out.status.success());
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&deep, &link).is_ok();
        assert!(made, "could not make the link");
        // link\.. is Sugento-dev\a, inside the real folder.
        assert_not_real_in(&link.join(".."), &config);
    }

    /// Fails if a test resolves the real Sugento or Sugento-dev folder.
    #[test]
    fn no_test_resolves_a_real_data_folder() {
        let config = dirs::config_dir().expect("a config folder");
        // Both the plain resolver and a test's own folder must be away from it.
        let _ = crate::tests::test_app();
        let resolved = folder().expect("a test data folder");
        assert_eq!(real_folder_problem(&resolved, &config), None);
        assert!(
            real_folder_problem(&folder_in(None, Some(config.clone())).unwrap(), &config).is_some()
        );
    }

    /// A new, empty folder for one test.
    fn temp_folder(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("sugento-store-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn bad_copies(folder: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.to_string_lossy().contains("state.json.bad-"))
            .collect()
    }

    fn load(path: &Path) -> State {
        load_from(path, &AtomicBool::new(false), keep_bad_copy)
    }

    #[test]
    fn a_save_from_before_the_project_goal_still_loads() {
        let path = temp_folder("old-brief").join("state.json");
        let demo = crate::demo::state();
        let chief = demo.projects[0]
            .agents
            .iter()
            .position(|a| a.role == Role::Chief)
            .unwrap();
        let mut saved = serde_json::to_value(demo).unwrap();
        let project = &mut saved["projects"][0];
        let object = project.as_object_mut().unwrap();
        object.remove("goal");
        object.remove("brief_edits");
        project["decisions"] = serde_json::json!(["Use Postgres"]);
        project["decided"] = serde_json::json!(1);
        for agent in project["agents"].as_array_mut().unwrap() {
            let agent = agent.as_object_mut().unwrap();
            agent.remove("goal_told");
            agent.remove("edits_told");
            agent.remove("goal_edited");
            agent.remove("removed_decisions");
        }
        // One card chat saved before the goal, and an older one that kept
        // the whole brief as text.
        project["agents"][chief]["chats"] = serde_json::json!({
            "7": {"session": "older", "brief": "the whole old brief"},
            "8": {"session": "newer", "told": {"card": "a card", "board": "a board", "decided": 1}},
        });
        std::fs::write(&path, saved.to_string()).unwrap();
        let state = load(&path);
        let project = &state.projects[0];
        assert_eq!(project.goal, "");
        assert_eq!(project.brief_edits, 0);
        assert_eq!(project.decisions, ["Use Postgres"]);
        let chief = project.chief().unwrap();
        assert_eq!(chief.goal_told, "");
        assert_eq!(chief.edits_told, 0);
        assert_eq!(chief.chats[&7].told, crate::thread_brief::Told::default());
        let newer = &chief.chats[&8].told;
        assert_eq!(
            (newer.decided, newer.edits, newer.goal.as_str()),
            (1, 0, "")
        );
        // No goal line in the brief while there is no goal.
        assert!(!crate::thread_brief::project_brief(project).contains("Project goal:"));
    }

    #[test]
    fn saved_decisions_before_the_counter_are_new_to_general() {
        let path = temp_folder("old-decisions").join("state.json");
        let mut saved = serde_json::to_value(crate::demo::state()).unwrap();
        let project = &mut saved["projects"][0];
        project.as_object_mut().unwrap().remove("decided");
        project["decisions"] = serde_json::json!(["already on file"]);
        std::fs::write(&path, saved.to_string()).unwrap();
        let state = load(&path);
        let project = &state.projects[0];
        assert_eq!(project.decided, 1);
        let text = crate::thread_brief::for_general(project, Some(0)).unwrap();
        assert!(text.contains("already on file"));
    }

    #[test]
    fn a_saved_quiet_minutes_value_is_held_to_the_range_on_load() {
        let folder = temp_folder("quiet");
        let path = folder.join("state.json");
        let mut state = crate::demo::state();
        state.projects[0].quiet_minutes = 5000;
        save_once(&path, &state);
        assert_eq!(
            load(&path).projects[0].quiet_minutes,
            crate::resume::MAX_QUIET
        );
        state.projects[0].quiet_minutes = 0;
        save_once(&path, &state);
        assert_eq!(
            load(&path).projects[0].quiet_minutes,
            crate::resume::MIN_QUIET
        );
    }

    /// One save, as the first one after a start.
    fn save_once(path: &Path, state: &State) {
        save_to(
            path,
            state,
            &AtomicBool::new(false),
            &AtomicBool::new(false),
        );
    }

    #[test]
    fn live_sessions_flip_on_once_for_a_v0_11_10_file_and_an_explicit_off_sticks() {
        let folder = temp_folder("liveflip");
        let path = folder.join("state.json");
        std::fs::write(&path, include_str!("testdata/state-0.11.10.json")).unwrap();
        // The file really has the field, and it is false.
        assert!(include_str!("testdata/state-0.11.10.json").contains("\"live_session\": false"));
        let mut state = load(&path);
        assert!(state.projects.iter().all(|p| p.live_session));
        assert!(state.live_default_applied && state.live_flip_said);
        // The user turns it off; it is saved with the marker.
        state.projects[0].live_session = false;
        save_once(&path, &state);
        let again = load(&path);
        assert!(!again.projects[0].live_session, "an explicit off sticks");
        assert!(!again.live_flip_said, "said once");
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn a_file_from_before_the_live_field_is_flipped_with_the_notice_once() {
        let folder = temp_folder("liveold");
        let path = folder.join("state.json");
        std::fs::write(&path, include_str!("testdata/state-0.11.1.json")).unwrap();
        assert!(!include_str!("testdata/state-0.11.1.json").contains("live_session"));
        let state = load(&path);
        assert!(state.projects.iter().all(|p| p.live_session));
        assert!(state.live_default_applied && state.live_flip_said);
        save_once(&path, &state);
        assert!(!load(&path).live_flip_said, "said once");
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn a_fresh_install_has_live_on_and_says_nothing() {
        let folder = temp_folder("livefresh");
        let state = load(&folder.join("state.json"));
        assert!(state.live_default_applied && !state.live_flip_said);
        let _ = std::fs::remove_dir_all(folder);
    }

    #[test]
    fn a_missing_file_is_a_first_start() {
        let folder = temp_folder("missing");
        let blocked = AtomicBool::new(false);
        let state = load_from(&folder.join("state.json"), &blocked, keep_bad_copy);
        assert!(state.projects.is_empty());
        assert!(!blocked.load(Ordering::SeqCst));
        assert!(bad_copies(&folder).is_empty());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_broken_file_is_kept() {
        let folder = temp_folder("broken");
        let path = folder.join("state.json");
        std::fs::write(&path, "{ half a file").unwrap();

        let state = load(&path);
        assert!(state.projects.is_empty());
        save_once(&path, &state);
        // A second broken file must not write over the first copy.
        std::fs::write(&path, "another broken file").unwrap();
        load(&path);

        let mut kept: Vec<String> = bad_copies(&folder)
            .iter()
            .map(|copy| std::fs::read_to_string(copy).unwrap())
            .collect();
        kept.sort();
        assert_eq!(kept, ["another broken file", "{ half a file"]);
        // Broken data is not a backup.
        assert!(!folder.join("state.json.bak").exists());
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn the_backup_is_written_once_per_start() {
        let folder = temp_folder("backup");
        let path = folder.join("state.json");
        let old = r#"{"projects":[],"current":null,"scale":2.0}"#;
        std::fs::write(&path, old).unwrap();

        let (blocked, backed_up) = (AtomicBool::new(false), AtomicBool::new(false));
        let mut state = load(&path);
        state.scale = 3.0;
        save_to(&path, &state, &blocked, &backed_up);
        state.scale = 4.0;
        save_to(&path, &state, &blocked, &backed_up);

        let backup = std::fs::read_to_string(folder.join("state.json.bak")).unwrap();
        assert_eq!(backup, old);
        assert_eq!(load(&path).scale, 4.0);
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// #473: the app keeps no window size, so a size in the file (from a
    /// hand edit or another build) is ignored. The window opens at the
    /// start size, and the zoom cannot push it past the GPU limit.
    #[test]
    fn a_saved_window_height_of_40000_cannot_reach_the_window() {
        use crate::window_size;
        let folder = temp_folder("huge-window");
        let path = folder.join("state.json");
        let saved = r#"{"projects":[],"current":null,"scale":1e40,
            "window":{"width":2317,"height":40912},"height":40000}"#;
        std::fs::write(&path, saved).unwrap();

        let state = load(&path);
        assert!(bad_copies(&folder).is_empty(), "the file still loads");
        // The same limits as `App::scale`.
        let zoom = state.scale.clamp(0.6, 1.6);
        let opened = window_size::clamp(window_size::START, zoom * 2.0, None);
        assert_eq!(opened, window_size::START);
        let tall = window_size::clamp(iced::Size::new(2317.0, 40000.0), zoom * 2.0, None);
        assert!(tall.height * zoom * 2.0 <= window_size::MAX_SIDE);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn nothing_is_saved_when_the_bad_copy_fails() {
        let folder = temp_folder("no-copy");
        let path = folder.join("state.json");
        std::fs::write(&path, "{ half a file").unwrap();

        let (blocked, backed_up) = (AtomicBool::new(false), AtomicBool::new(false));
        let state = load_from(&path, &blocked, |_| false);
        save_to(&path, &state, &blocked, &backed_up);

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ half a file");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_read_error_is_not_a_first_start() {
        let folder = temp_folder("unreadable");
        let path = folder.join("state.json");
        // A folder in the file's place cannot be read on any system.
        std::fs::create_dir(&path).unwrap();

        let blocked = AtomicBool::new(false);
        load_from(&path, &blocked, keep_bad_copy);
        assert!(blocked.load(Ordering::SeqCst));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_file_that_is_not_a_state_keeps_the_old_backup() {
        let folder = temp_folder("not-state");
        let path = folder.join("state.json");
        let good = r#"{"projects":[],"current":null}"#;
        std::fs::write(folder.join("state.json.bak"), good).unwrap();
        std::fs::write(&path, r#"{"valid":"json"}"#).unwrap();

        let (blocked, backed_up) = (AtomicBool::new(false), AtomicBool::new(false));
        let state = load(&path);
        save_to(&path, &state, &blocked, &backed_up);
        save_to(&path, &state, &blocked, &backed_up);

        let backup = std::fs::read_to_string(folder.join("state.json.bak")).unwrap();
        assert_eq!(backup, good);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_denied_rename_is_tried_again() {
        let wait = std::time::Duration::from_millis(1);
        let mut fails = 2;
        let result = retry_denied(
            || {
                if fails > 0 {
                    fails -= 1;
                    return Err(ErrorKind::PermissionDenied.into());
                }
                Ok(())
            },
            5,
            wait,
        );
        assert!(result.is_ok());
        // Other errors, and a denial that never ends, are given back.
        let other = retry_denied(|| Err(ErrorKind::NotFound.into()), 5, wait);
        assert_eq!(other.unwrap_err().kind(), ErrorKind::NotFound);
        let denied = retry_denied(|| Err(ErrorKind::PermissionDenied.into()), 2, wait);
        assert!(denied.is_err());
    }

    #[test]
    fn a_failed_backup_is_tried_again() {
        let folder = temp_folder("retry");
        let path = folder.join("state.json");
        std::fs::write(&path, r#"{"projects":[],"current":null}"#).unwrap();
        // A folder in the way makes the copy fail.
        let in_the_way = folder.join("state.json.bak.tmp");
        std::fs::create_dir(&in_the_way).unwrap();

        let (blocked, backed_up) = (AtomicBool::new(false), AtomicBool::new(false));
        save_to(&path, &State::default(), &blocked, &backed_up);
        assert!(!backed_up.load(Ordering::SeqCst));

        std::fs::remove_dir(in_the_way).unwrap();
        save_to(&path, &State::default(), &blocked, &backed_up);
        assert!(backed_up.load(Ordering::SeqCst));
        assert!(folder.join("state.json.bak").exists());
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// A writer of its own, so a test never waits for another test's saves.
    fn own_writer(
        retry: Duration,
        write: impl Fn(&Path, &[u8]) -> bool + Send + 'static,
    ) -> &'static Writer {
        let writer: &'static Writer = Box::leak(Box::new(Writer::new(retry)));
        assert!(writer.start(write));
        writer
    }

    /// Data told apart by its zoom value.
    fn marked_state(mark: f32) -> State {
        State {
            scale: mark,
            ..State::default()
        }
    }

    /// The text of `marked_state`.
    fn marked(mark: f32) -> Vec<u8> {
        serde_json::to_vec(&marked_state(mark)).unwrap()
    }

    fn mark_of(text: &[u8]) -> f32 {
        serde_json::from_slice::<State>(text).unwrap().scale
    }

    const LONG: Duration = Duration::from_secs(10);

    #[test]
    fn saves_that_queue_up_while_one_is_written_are_written_once_newest_only() {
        let (gate, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let written = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = written.clone();
        let writer = own_writer(Duration::from_millis(10), move |_, text| {
            let mark = mark_of(text);
            seen.lock().unwrap().push(mark);
            // The first write is slow until the test lets it end.
            if mark == 1.0 {
                wait.lock().unwrap().recv().unwrap();
            }
            true
        });
        let path = PathBuf::from("coalesce").join("state.json");
        writer.put(path.clone(), marked(1.0));
        // Wait until the first write has started.
        let started = Instant::now();
        while written.lock().unwrap().is_empty() {
            assert!(started.elapsed() < LONG, "the writer never started");
            std::thread::sleep(Duration::from_millis(1));
        }
        for mark in 2..=5 {
            writer.put(path.clone(), marked(mark as f32));
        }
        gate.send(()).unwrap();
        assert!(writer.flush(None, LONG));
        assert_eq!(*written.lock().unwrap(), [1.0, 5.0]);
    }

    #[test]
    fn a_reader_never_sees_half_a_file() {
        let folder = temp_folder("atomic");
        let path = folder.join("state.json");
        let mut big = crate::demo::state();
        let copy = big.projects[0].clone();
        big.projects.extend(std::iter::repeat_n(copy, 20));
        save_once(&path, &big);
        let done = std::sync::Arc::new(AtomicBool::new(false));
        let reader = {
            let (path, done) = (path.clone(), done.clone());
            std::thread::spawn(move || {
                let mut reads = 0;
                while !done.load(Ordering::SeqCst) {
                    // A read can be refused while the file is replaced
                    // (Windows); a read that works must be whole.
                    if let Ok(bytes) = std::fs::read(&path) {
                        serde_json::from_slice::<State>(&bytes).expect("a whole file");
                        reads += 1;
                    }
                }
                reads
            })
        };
        let writer = own_writer(Duration::from_millis(10), |path, text| {
            write(path, text).is_ok()
        });
        for mark in 0..30 {
            big.scale = mark as f32;
            writer.put(path.clone(), serde_json::to_vec(&big).unwrap());
            assert!(writer.flush(Some(&path), LONG));
        }
        done.store(true, Ordering::SeqCst);
        assert!(reader.join().unwrap() > 0, "the reader read the file");
        assert_eq!(load(&path).scale, 29.0);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn quit_waits_for_the_last_save_and_gives_up_after_the_wait() {
        let folder = temp_folder("quit");
        let path = folder.join("state.json");
        let writer = own_writer(Duration::from_millis(10), |path, text| {
            // A busy disk.
            std::thread::sleep(Duration::from_millis(if mark_of(text) == 9.0 {
                2000
            } else {
                200
            }));
            write(path, text).is_ok()
        });
        writer.put(path.clone(), marked(2.0));
        assert!(writer.flush(None, LONG), "the last save is waited for");
        assert_eq!(load(&path).scale, 2.0);
        // A write longer than the wait: the quit is not held for ever.
        writer.put(path.clone(), marked(9.0));
        let started = Instant::now();
        assert!(!writer.flush(None, Duration::from_millis(100)));
        assert!(started.elapsed() < Duration::from_millis(1500));
        assert!(writer.flush(None, LONG));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_failed_write_is_reported_and_tried_again() {
        let fixed = std::sync::Arc::new(AtomicBool::new(false));
        let tries = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let (ok, count) = (fixed.clone(), tries.clone());
        let writer = own_writer(Duration::from_millis(20), move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            ok.load(Ordering::SeqCst)
        });
        let path = PathBuf::from("fails").join("state.json");
        writer.put(path.clone(), marked(1.0));
        let started = Instant::now();
        while tries.load(Ordering::SeqCst) < 3 {
            assert!(started.elapsed() < LONG, "the write is not tried again");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(writer.failing());
        assert!(!writer.flush(None, Duration::from_millis(50)));
        // A newer save while it fails replaces the one that waits.
        writer.put(path.clone(), marked(2.0));
        fixed.store(true, Ordering::SeqCst);
        assert!(writer.flush(None, LONG));
        assert!(!writer.failing());
        assert!(writer.lock().pending.is_empty());
    }

    /// Review of #525: an older text must never be written after a newer one,
    /// also when its write fails and is tried again.
    #[test]
    fn a_failed_old_write_never_comes_back_over_newer_data() {
        let (gate, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let tried = std::sync::Arc::new(Mutex::new(Vec::new()));
        let log = tried.clone();
        let writer = own_writer(Duration::from_millis(10), move |_, text| {
            let mark = mark_of(text);
            log.lock().unwrap().push(mark);
            if mark == 1.0 {
                // Fails, but only after the newer data came in.
                wait.lock().unwrap().recv().unwrap();
                return false;
            }
            true
        });
        let path = PathBuf::from("order").join("state.json");
        writer.put(path.clone(), marked(1.0));
        let started = Instant::now();
        while tried.lock().unwrap().is_empty() {
            assert!(started.elapsed() < LONG, "the writer never started");
            std::thread::sleep(Duration::from_millis(1));
        }
        writer.put(path.clone(), marked(2.0));
        gate.send(()).unwrap();
        assert!(writer.flush(None, LONG));
        assert_eq!(*tried.lock().unwrap(), [1.0, 2.0]);
        assert!(!writer.failing());
    }

    /// Review of #525: while the disk fails, newer saves replace the waiting
    /// one; what is tried never goes back to an older text, and only the
    /// newest is written once the disk works.
    #[test]
    fn retries_never_go_back_to_older_data() {
        let works = std::sync::Arc::new(AtomicBool::new(false));
        let tried = std::sync::Arc::new(Mutex::new(Vec::new()));
        let (disk, log) = (works.clone(), tried.clone());
        let writer = own_writer(Duration::from_millis(5), move |_, text| {
            let ok = disk.load(Ordering::SeqCst);
            log.lock().unwrap().push((mark_of(text), ok));
            ok
        });
        let path = PathBuf::from("backoff").join("state.json");
        writer.put(path.clone(), marked(1.0));
        let started = Instant::now();
        while !writer.failing() {
            assert!(started.elapsed() < LONG, "the write never failed");
            std::thread::sleep(Duration::from_millis(1));
        }
        for mark in 2..=6 {
            writer.put(path.clone(), marked(mark as f32));
            std::thread::sleep(Duration::from_millis(3));
        }
        works.store(true, Ordering::SeqCst);
        assert!(writer.flush(None, LONG));
        let tried = tried.lock().unwrap();
        assert!(
            tried.windows(2).all(|pair| pair[0].0 <= pair[1].0),
            "an older text was tried after a newer one: {tried:?}"
        );
        let written: Vec<f32> = tried.iter().filter(|t| t.1).map(|t| t.0).collect();
        assert_eq!(written, [6.0]);
    }

    /// Review of #525: a crash while the new file is being made leaves the old
    /// `state.json` and `.bak` whole; the next save then replaces the leftovers.
    #[test]
    fn a_crash_while_writing_leaves_the_old_data_whole() {
        let folder = temp_folder("crash-mid-write");
        let path = folder.join("state.json");
        save_once(&path, &marked_state(1.0));
        // A second save makes the backup of the first: state.json is 2.0 now.
        let backed = AtomicBool::new(false);
        assert!(save_text(
            &path,
            &marked(2.0),
            &AtomicBool::new(false),
            &backed
        ));
        // The app died half way through the next save: half a text in the
        // temporary file, half a copy in the backup's temporary file.
        let half = marked(3.0);
        std::fs::write(path.with_extension("json.tmp"), &half[..half.len() / 2]).unwrap();
        std::fs::write(path.with_extension("json.bak.tmp"), &half[..half.len() / 3]).unwrap();
        assert_eq!(load(&path).scale, 2.0);
        let backup: State =
            serde_json::from_slice(&std::fs::read(path.with_extension("json.bak")).unwrap())
                .unwrap();
        assert_eq!(backup.scale, 1.0);
        // The next start writes over the leftovers.
        assert!(save_text(
            &path,
            &marked(4.0),
            &AtomicBool::new(false),
            &AtomicBool::new(false)
        ));
        assert_eq!(load(&path).scale, 4.0);
        assert!(!path.with_extension("json.tmp").exists());
        let backup: State =
            serde_json::from_slice(&std::fs::read(path.with_extension("json.bak")).unwrap())
                .unwrap();
        assert_eq!(backup.scale, 2.0);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_panicking_write_does_not_stop_the_writer() {
        let writer = own_writer(Duration::from_millis(10), |_, text| {
            assert!(mark_of(text) != 1.0, "a write that panics");
            true
        });
        writer.put(PathBuf::from("panics").join("state.json"), marked(1.0));
        let started = Instant::now();
        while !writer.failing() {
            assert!(started.elapsed() < LONG);
            std::thread::sleep(Duration::from_millis(5));
        }
        writer.put(PathBuf::from("panics").join("state.json"), marked(2.0));
        assert!(writer.flush(None, LONG));
        assert!(!writer.failing());
    }

    #[test]
    fn old_data_saved_in_the_background_loads_again() {
        let folder = temp_folder("old-through-writer");
        let path = folder.join("state.json");
        std::fs::write(&path, include_str!("testdata/state-0.10.13.json")).unwrap();
        let old = load(&path);
        assert_eq!(old.projects[0].name, "shop");
        let writer = own_writer(Duration::from_millis(10), |path, text| {
            save_text(path, text, &AtomicBool::new(false), &AtomicBool::new(false))
        });
        writer.put(path.clone(), serde_json::to_vec(&old).unwrap());
        assert!(writer.flush(Some(&path), LONG));
        let again = load(&path);
        assert_eq!(
            serde_json::to_value(&again).unwrap(),
            serde_json::to_value(&old).unwrap()
        );
        // The file from before the save is the backup.
        let backup: State =
            serde_json::from_str(&std::fs::read_to_string(folder.join("state.json.bak")).unwrap())
                .unwrap();
        assert_eq!(backup.projects[0].name, "shop");
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// The app's own path: `save` returns at once, `load` and `finish` read
    /// back what it handed over.
    #[test]
    fn save_hands_over_and_load_reads_it_back() {
        let _app = crate::tests::test_app();
        let path = file().unwrap();
        assert!(save(&marked_state(1.5)));
        assert!(finish());
        let raw: State = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw.scale, 1.5);
        assert!(save(&marked_state(1.25)));
        assert_eq!(super::load().scale, 1.25);
    }

    #[test]
    fn cards_saved_by_version_0_11_keep_their_column() {
        let mut state: State = serde_json::from_str(include_str!("testdata/state-0.11.1.json"))
            .expect("old data must load; give new fields a serde default");
        let project = &mut state.projects[0];
        project.ensure_columns();

        let places: Vec<(&str, &str)> = project
            .cards
            .iter()
            .map(|card| {
                let column = project
                    .column_of(card.kind)
                    .expect("a column for each card");
                (card.title.as_str(), column.name.as_str())
            })
            .collect();
        assert_eq!(
            places,
            [
                ("Building card", "Building"),
                ("Checking card", "QA"),
                ("Your call card", "Your call"),
                ("Ready card", "Ready to ship"),
                ("Merged card", "Shipped"),
            ]
        );
        // The user's order, names and hidden columns are kept.
        let columns: Vec<(&str, bool, u64)> = project
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.shown, c.id))
            .collect();
        assert_eq!(
            columns,
            [
                ("Your call", true, 1),
                ("Building", true, 2),
                ("QA", true, 3),
                ("Ready to ship", false, 4),
                ("Shipped", false, 5),
            ]
        );
        assert!(project.columns.iter().all(|c| !c.meaning.is_empty()));
    }

    #[test]
    fn a_card_cancelled_before_the_upgrade_can_still_be_taken_up_again() {
        let path = std::env::temp_dir().join(format!("sugento-ended-{}.json", std::process::id()));
        std::fs::write(&path, include_str!("testdata/state-cancelled-card.json")).unwrap();
        let mut state = load_from(&path, &AtomicBool::new(false), |_| true);
        std::fs::remove_file(&path).unwrap();
        let project = &mut state.projects[0];
        assert!(project.queue[0].cancelled);
        card_tools::reopen(project, 2, 4, None, "needed after all").unwrap();
        assert!(!project.queue[0].cancelled);
        assert_eq!(project.queue[0].card, Some(4));
    }

    #[test]
    fn data_saved_by_version_0_10_13_still_loads() {
        // Never add newer fields to this file: it stands for a real user's data.
        let state: State = serde_json::from_str(include_str!("testdata/state-0.10.13.json"))
            .expect("old data must load; give new fields a serde default");
        assert_eq!(state.current, Some(0));
        let project = &state.projects[0];
        assert_eq!(project.name, "shop");
        assert!(project.queue.is_empty());
        assert_eq!(project.repos[0].name, "web");
        assert_eq!(project.agents.len(), 3);
        assert_eq!(project.agents[0].role, Role::Chief);
        assert_eq!(project.agents[1].role, Role::Lead { repo: 0 });
        assert_eq!(project.agents[2].role, Role::Worker { repo: 0, card: 4 });
        assert_eq!(
            project.agents[2].transcript[0].who,
            Who::From("lead:web".to_owned())
        );
        assert_eq!(project.cards[0].title, "Add the login page");
        assert_eq!(project.cards[0].kind, Kind::InReview);
        assert_eq!(project.cards[0].pr.as_ref().map(|pr| pr.number), Some(7));
    }
}
