//! One running app for each data folder. A lock file in the folder holds the
//! owner's process id and start time. The lock never stops a lone app from
//! starting: only an owner that is clearly alive (same pid and same start
//! time) refuses a second app. Anything else is a stale lock and is taken over.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const NAME: &str = "sugento.lock";

/// Set by the old app when an update starts the new one: the old app's pid.
/// The new app waits for it to exit instead of being refused.
pub const HANDOVER: &str = "SUGENTO_HANDOVER";

/// Held while the app runs; removes the lock file when dropped, if it is
/// still ours.
pub struct Lock {
    path: PathBuf,
    mine: String,
}

impl Drop for Lock {
    fn drop(&mut self) {
        if std::fs::read_to_string(&self.path).is_ok_and(|text| text == self.mine) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// What `acquire` gives when the app may start.
pub enum Taken {
    Held(Lock),
    /// The lock could not be kept; the app starts anyway. Holds the notice
    /// text for the user.
    Without(String),
}

impl Taken {
    /// The lock, if there is one.
    pub fn lock(self) -> Option<Lock> {
        match self {
            Taken::Held(lock) => Some(lock),
            Taken::Without(_) => None,
        }
    }
}

fn without(folder: &Path, reason: &str) -> Taken {
    Taken::Without(format!(
        "Could not make the lock file in {}: {reason}. Do not open a second Sugento on this folder.",
        folder.display()
    ))
}

/// The text for the start notice when the lock could not be made, set by
/// `main` and read once by the app when it boots.
pub static NOTICE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Takes the lock for `folder`. `Err` is a plain message for the user and is
/// given only when another Sugento is clearly using the folder. `Without`:
/// the lock could not be kept, and the app starts anyway.
pub fn acquire(folder: &Path) -> Result<Taken, String> {
    let handover = std::env::var(HANDOVER).ok().and_then(|v| v.parse().ok());
    acquire_asking(
        folder,
        std::process::id(),
        handover,
        &start_time,
        HANDOVER_WAIT,
        &ask_to_keep_waiting,
    )
}

/// How long the new copy waits for the old copy after an update. The old copy
/// may wait `QUIT_WAIT` for its last save, so this is longer, with a margin
/// for the rest of its exit (#534).
pub const HANDOVER_WAIT: Duration =
    Duration::from_secs(crate::store::QUIT_WAIT.as_secs() + HANDOVER_MARGIN_SECS);
const HANDOVER_MARGIN_SECS: u64 = 15;

/// After the wait, with the old copy still there: asks whether to wait again.
/// Nothing is killed; the old copy may be in the middle of a write.
fn ask_to_keep_waiting() -> bool {
    // Tests set this so nothing waits for a click.
    if std::env::var_os("SUGENTO_NO_DIALOG").is_some() {
        return false;
    }
    // No screen (a CI box over SSH): a dialog could not be answered.
    #[cfg(all(unix, not(target_os = "macos")))]
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return false;
    }
    let keep = crate::words::UPDATE_KEEP_WAITING;
    let answer = rfd::MessageDialog::new()
        .set_title("Sugento")
        .set_description(crate::words::UPDATE_STUCK)
        .set_buttons(rfd::MessageButtons::OkCancelCustom(
            keep.to_owned(),
            crate::words::UPDATE_CLOSE.to_owned(),
        ))
        .show();
    answer == rfd::MessageDialogResult::Custom(keep.to_owned())
}

fn refusal(folder: &Path, pid: u32) -> String {
    format!(
        "Sugento is already running (process {pid}) with this data folder:\n{}\n\n\
         Close the other Sugento window and start again. If no other Sugento window is open, \
         delete the file {} and start again.",
        folder.display(),
        folder.join(NAME).display()
    )
}

fn acquire_with(
    folder: &Path,
    me: u32,
    handover: Option<u32>,
    probe: &dyn Fn(u32) -> Option<String>,
    wait: Duration,
) -> Result<Taken, String> {
    acquire_asking(folder, me, handover, probe, wait, &|| false)
}

/// `acquire_with`, and `ask` says whether to wait another `wait` when the old
/// copy of an update is still there after the first one.
fn acquire_asking(
    folder: &Path,
    me: u32,
    handover: Option<u32>,
    probe: &dyn Fn(u32) -> Option<String>,
    wait: Duration,
    ask: &dyn Fn() -> bool,
) -> Result<Taken, String> {
    if let Err(e) = std::fs::create_dir_all(folder) {
        eprintln!("Lock: cannot create the folder ({e}); starting without a lock.");
        return Ok(without(folder, &format!("cannot create the folder ({e})")));
    }
    let path = folder.join(NAME);
    // Without our own start time the lock holds the pid only, and counts as
    // stale for the next app.
    let mine = match probe(me) {
        Some(start) => format!("{me}\n{start}\n"),
        None => format!("{me}\n"),
    };
    let held = || Lock {
        path: path.clone(),
        mine: mine.clone(),
    };
    let temp = folder.join(format!("{NAME}.{me}"));
    let guard_path = folder.join(format!("{NAME}.takeover"));
    for _ in 0..6 {
        match retry_once(|| create(&path, &temp, &mine)) {
            Ok(()) => return Ok(Taken::Held(held())),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                eprintln!("Lock: cannot create the lock file ({e}); starting without a lock.");
                return Ok(without(folder, &e.to_string()));
            }
        }
        // Only a readable "pid, start time" with that process alive counts.
        let Ok(seen) = std::fs::read_to_string(&path) else {
            // Gone (the owner just left) or not readable right now: nothing
            // is removed; try to create it again.
            continue;
        };
        let seen = Some(seen);
        let owner = seen.as_deref().and_then(|text| {
            let mut lines = text.lines();
            let pid: u32 = lines.next()?.trim().parse().ok()?;
            let start = lines.next()?.trim().to_owned();
            (!start.is_empty()).then_some((pid, start))
        });
        if let Some((pid, start)) = &owner {
            let alive = |pid| probe(pid).is_some_and(|now| now == *start);
            if *pid != me && alive(*pid) {
                if handover != Some(*pid) {
                    return Err(refusal(folder, *pid));
                }
                // The app that started us is closing: wait for it.
                eprintln!("{}", crate::words::UPDATE_FINISHING);
                let mut until = Instant::now() + wait;
                while alive(*pid) {
                    if Instant::now() >= until {
                        // Still saving, maybe. Never ended by force.
                        if !ask() {
                            return Err(crate::words::UPDATE_STILL_SAVING.to_owned());
                        }
                        until = Instant::now() + wait;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        // Stale. Only one starter at a time may remove it, so nobody removes
        // a fresh lock that another starter just made. The lock itself is
        // then made by `create`, which only one starter can win.
        let Some(_guard) = Guard::take(&guard_path) else {
            eprintln!("Lock: another start is replacing the lock; trying again.");
            continue;
        };
        if std::fs::read_to_string(&path).ok() != seen {
            continue;
        }
        eprintln!("Lock: the old lock file is stale; taking it over.");
        if let Err(e) = std::fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("Lock: cannot remove it ({e}); starting without a lock.");
            return Ok(without(folder, &format!("cannot remove the old one ({e})")));
        }
    }
    eprintln!("Lock: the lock file keeps changing; starting without a lock.");
    Ok(without(folder, "the file keeps changing"))
}

/// Runs `step`; on an error other than `AlreadyExists` it waits a moment and
/// runs it once more. A brief sharing violation (antivirus on Windows) should
/// not switch the lock off for the whole run.
fn retry_once(mut step: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    match step() {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
            std::thread::sleep(Duration::from_millis(100));
            step()
        }
        other => other,
    }
}

/// Makes the lock file with its text already in it, or fails with
/// `AlreadyExists`. The text goes to a temp file first, so nobody ever reads
/// a half-written lock.
fn create(path: &Path, temp: &Path, text: &str) -> std::io::Result<()> {
    std::fs::write(temp, text)?;
    let made = std::fs::hard_link(temp, path);
    let _ = std::fs::remove_file(temp);
    // No fallback for a folder without hard links: a file made empty and then
    // written could be read half-done and taken for stale. The caller starts
    // the app without a lock instead.
    made
}

/// The right to remove a stale lock, held through a file made with
/// `create_new`. A starter that finds it waits a little; one that waits for
/// 3 seconds assumes a crashed starter left it and removes it.
struct Guard(PathBuf);

impl Guard {
    fn take(path: &Path) -> Option<Guard> {
        for round in 0..31 {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(_) => return Some(Guard(path.to_owned())),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if round == 30 {
                        let _ = std::fs::remove_file(path);
                    } else {
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
                Err(_) => return None,
            }
        }
        None
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// When the process started, as text. `None`: no such process, or it cannot be
/// read.
fn start_time(pid: u32) -> Option<String> {
    imp::start_time(pid)
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;

    type Handle = *mut c_void;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn GetProcessTimes(
            process: Handle,
            created: *mut FileTime,
            exited: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn GetExitCodeProcess(process: Handle, code: *mut u32) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    pub fn start_time(pid: u32) -> Option<String> {
        const QUERY_LIMITED: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        // SAFETY: plain Win32 calls on a handle opened and closed here.
        unsafe {
            let handle = OpenProcess(QUERY_LIMITED, 0, pid);
            if handle.is_null() {
                return None;
            }
            let mut code = 0u32;
            let mut times = [FileTime::default(); 4];
            let ok = GetExitCodeProcess(handle, &mut code) != 0
                && code == STILL_ACTIVE
                && GetProcessTimes(
                    handle,
                    &mut times[0],
                    &mut times[1],
                    &mut times[2],
                    &mut times[3],
                ) != 0;
            CloseHandle(handle);
            ok.then(|| ((u64::from(times[0].high) << 32) | u64::from(times[0].low)).to_string())
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn start_time(pid: u32) -> Option<String> {
        if cfg!(target_os = "linux") {
            // Field 22 of /proc/<pid>/stat; the name in field 2 may hold spaces.
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let after = stat.get(stat.rfind(')')? + 1..)?;
            return after.split_whitespace().nth(19).map(str::to_owned);
        }
        let output = std::process::Command::new("ps")
            .args(["-o", "lstart=", "-p", &pid.to_string()])
            .env("LC_ALL", "C")
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        (!text.is_empty()).then_some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sugento-lock-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Processes 1 and 9 are alive and started at "a"; others are gone.
    fn fake(pid: u32) -> Option<String> {
        (pid == 1 || pid == 9).then(|| "a".to_owned())
    }

    const SHORT: Duration = Duration::from_millis(300);

    fn read(dir: &Path) -> String {
        std::fs::read_to_string(dir.join(NAME)).unwrap()
    }

    #[test]
    fn live_owner_refuses_and_says_what_to_do() {
        let dir = temp("live");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(NAME), "1\na\n").unwrap();
        let error = acquire_with(&dir, 9, None, &fake, SHORT).err().unwrap();
        assert!(error.contains(&dir.display().to_string()));
        assert!(error.contains("Close the other Sugento window"));
        assert!(error.contains("delete the file"));
        assert_eq!(read(&dir), "1\na\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dead_reused_or_unreadable_locks_are_taken_over() {
        let dir = temp("stale");
        std::fs::create_dir_all(&dir).unwrap();
        for old in ["2\na\n", "1\nother\n", "", "1", "junk\nx\n", "9"] {
            std::fs::write(dir.join(NAME), old).unwrap();
            let lock = acquire_with(&dir, 9, None, &fake, SHORT)
                .unwrap()
                .lock()
                .unwrap();
            assert_eq!(read(&dir), "9\na\n", "old lock {old:?}");
            drop(lock);
            assert!(!dir.join(NAME).exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_own_start_time_writes_the_pid_only() {
        let dir = temp("pidonly");
        let lock = acquire_with(&dir, 5, None, &fake, SHORT)
            .unwrap()
            .lock()
            .unwrap();
        assert_eq!(read(&dir), "5\n");
        drop(lock);
        // A pid-only lock is stale for the next app.
        std::fs::write(dir.join(NAME), "1\n").unwrap();
        assert!(
            acquire_with(&dir, 9, None, &fake, SHORT)
                .unwrap()
                .lock()
                .is_some()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_waits_for_the_old_app_then_takes_over() {
        let dir = temp("handover");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(NAME), "1\na\n").unwrap();
        // The old app (pid 1) is alive for the first checks, then exits.
        let calls = Cell::new(0);
        let probe = |pid: u32| {
            if pid == 1 {
                calls.set(calls.get() + 1);
                (calls.get() <= 3).then(|| "a".to_owned())
            } else {
                fake(pid)
            }
        };
        let lock = acquire_with(&dir, 9, Some(1), &probe, Duration::from_secs(5))
            .unwrap()
            .lock();
        assert!(lock.is_some());
        assert_eq!(read(&dir), "9\na\n");
        drop(lock);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_refuses_when_the_old_app_never_exits() {
        let dir = temp("handover-stuck");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(NAME), "1\na\n").unwrap();
        assert!(acquire_with(&dir, 9, Some(1), &fake, SHORT).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The old app (pid 1) is alive until `gone` after `began`, like a copy
    /// stuck on a slow disk write; other pids follow `fake`.
    fn slow_old_app(began: Instant, gone: Duration) -> impl Fn(u32) -> Option<String> {
        move |pid| {
            if pid == 1 {
                (began.elapsed() < gone).then(|| "a".to_owned())
            } else {
                fake(pid)
            }
        }
    }

    #[test]
    fn the_new_app_waits_longer_than_the_old_app_does_for_its_save() {
        assert!(HANDOVER_WAIT >= crate::store::QUIT_WAIT + Duration::from_secs(10));
    }

    #[test]
    fn opening_the_app_twice_refuses_at_once_without_the_update_wait() {
        let dir = temp("twice");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(NAME), "1\na\n").unwrap();
        let asked = Cell::new(0);
        let ask = || {
            asked.set(asked.get() + 1);
            true
        };
        // No handover, or a handover from some other process: no update.
        for handover in [None, Some(7)] {
            let began = Instant::now();
            let error = acquire_asking(&dir, 9, handover, &fake, HANDOVER_WAIT, &ask)
                .err()
                .unwrap();
            assert!(began.elapsed() < Duration::from_secs(5));
            assert!(error.contains("already running"));
        }
        assert_eq!(asked.get(), 0);
        assert_eq!(read(&dir), "1\na\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_slow_old_app_that_exits_within_the_wait_is_not_asked_about() {
        let dir = temp("slow-in-time");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(NAME), "1\na\n").unwrap();
        let probe = slow_old_app(Instant::now(), Duration::from_millis(600));
        let asked = Cell::new(0);
        let ask = || {
            asked.set(asked.get() + 1);
            false
        };
        let lock = acquire_asking(&dir, 9, Some(1), &probe, Duration::from_secs(5), &ask)
            .unwrap()
            .lock();
        assert!(lock.is_some());
        assert_eq!(asked.get(), 0);
        assert_eq!(read(&dir), "9\na\n");
        drop(lock);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stuck_old_app_gets_a_question_and_the_answer_to_wait_works() {
        let dir = temp("slow-asked");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(NAME), "1\na\n").unwrap();
        // Gone after about two waits of 300 ms.
        let probe = slow_old_app(Instant::now(), Duration::from_millis(500));
        let asked = Cell::new(0);
        let ask = || {
            asked.set(asked.get() + 1);
            true
        };
        let lock = acquire_asking(&dir, 9, Some(1), &probe, SHORT, &ask)
            .unwrap()
            .lock();
        assert!(lock.is_some());
        assert_eq!(asked.get(), 1);
        drop(lock);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn closing_leaves_the_old_app_and_its_lock_alone_and_says_why() {
        let dir = temp("slow-close");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(NAME), "1\na\n").unwrap();
        let probe = slow_old_app(Instant::now(), Duration::from_secs(3600));
        let asked = Cell::new(0);
        let ask = || {
            asked.set(asked.get() + 1);
            false
        };
        let error = acquire_asking(&dir, 9, Some(1), &probe, SHORT, &ask)
            .err()
            .unwrap();
        assert_eq!(asked.get(), 1);
        assert_eq!(error, crate::words::UPDATE_STILL_SAVING);
        assert!(!error.contains("already running"));
        // The old app's lock is untouched: nothing was taken over.
        assert_eq!(read(&dir), "1\na\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drop_leaves_a_lock_that_is_no_longer_ours() {
        let dir = temp("notours");
        let lock = acquire_with(&dir, 9, None, &fake, SHORT)
            .unwrap()
            .lock()
            .unwrap();
        std::fs::write(dir.join(NAME), "1\na\n").unwrap();
        drop(lock);
        assert_eq!(read(&dir), "1\na\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn starters_at_the_same_moment_over_a_stale_lock_give_one_owner() {
        for round in 0..20 {
            let dir = temp(&format!("race{round}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(NAME), "2\na\n").unwrap();
            // Processes from 100 up are alive; 2 is gone.
            let probe = |pid: u32| (pid >= 100).then(|| "a".to_owned());
            let barrier = std::sync::Barrier::new(8);
            let results: Vec<_> = std::thread::scope(|scope| {
                let handles: Vec<_> = (0..8u32)
                    .map(|n| {
                        let (dir, barrier) = (&dir, &barrier);
                        scope.spawn(move || {
                            barrier.wait();
                            acquire_with(dir, 100 + n, None, &probe, SHORT)
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            let owners = results
                .iter()
                .filter(|r| matches!(r, Ok(Taken::Held(_))))
                .count();
            let refused = results.iter().filter(|r| r.is_err()).count();
            assert_eq!(owners, 1, "round {round}");
            assert_eq!(refused, 7, "round {round}");
            drop(results);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    fn reason(taken: Result<Taken, String>) -> String {
        match taken {
            Ok(Taken::Without(text)) => text,
            _ => panic!("expected a start without a lock"),
        }
    }

    #[test]
    fn folder_that_cannot_be_made_gives_a_reason() {
        let dir = temp("nofolder");
        std::fs::create_dir_all(&dir).unwrap();
        let blocker = dir.join("file");
        std::fs::write(&blocker, "x").unwrap();
        let inside = blocker.join("sub");
        let text = reason(acquire_with(&inside, 9, None, &fake, SHORT));
        assert!(
            text.starts_with("Could not make the lock file in "),
            "{text}"
        );
        assert!(text.contains(&inside.display().to_string()), "{text}");
        assert!(text.contains("cannot create the folder"), "{text}");
        assert!(text.ends_with("Do not open a second Sugento on this folder."));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_error_other_than_already_exists_gives_a_reason() {
        let dir = temp("createfail");
        std::fs::create_dir_all(&dir).unwrap();
        // A folder where the temp file should go makes the write fail.
        std::fs::create_dir_all(dir.join(format!("{NAME}.9"))).unwrap();
        let text = reason(acquire_with(&dir, 9, None, &fake, SHORT));
        assert!(text.contains(&dir.display().to_string()), "{text}");
        assert!(
            text.starts_with("Could not make the lock file in "),
            "{text}"
        );
        assert!(
            text.ends_with("Do not open a second Sugento on this folder."),
            "{text}"
        );
        assert!(!dir.join(NAME).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_file_that_keeps_changing_gives_a_reason() {
        let dir = temp("changing");
        std::fs::create_dir_all(&dir).unwrap();
        // The lock exists but is never readable (a folder), so every round
        // sees it and nothing is removed.
        std::fs::create_dir_all(dir.join(NAME)).unwrap();
        let text = reason(acquire_with(&dir, 9, None, &fake, SHORT));
        assert!(
            text.starts_with("Could not make the lock file in "),
            "{text}"
        );
        assert!(text.contains(": the file keeps changing."), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Windows only: a file held open without delete sharing cannot be
    /// removed, which is the one way to make a readable stale lock stay.
    #[cfg(windows)]
    #[test]
    fn stale_lock_that_cannot_be_removed_gives_a_reason() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp("noremove");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(NAME), "2\na\n").unwrap();
        // Share mode 1: others may read it, but not delete it.
        let _held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(dir.join(NAME))
            .unwrap();
        let text = reason(acquire_with(&dir, 9, None, &fake, SHORT));
        assert!(
            text.starts_with("Could not make the lock file in "),
            "{text}"
        );
        assert!(text.contains(": cannot remove the old one ("), "{text}");
        assert!(
            text.ends_with("Do not open a second Sugento on this folder."),
            "{text}"
        );
        drop(_held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_brief_create_error_is_tried_once_more() {
        let calls = Cell::new(0);
        let result = retry_once(|| {
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                Ok(())
            }
        });
        assert!(result.is_ok());
        assert_eq!(calls.get(), 2);
        // "Already exists" is an answer, not a failure: no retry.
        calls.set(0);
        let result = retry_once(|| {
            calls.set(calls.get() + 1);
            Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists))
        });
        assert!(result.is_err());
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn real_probe_sees_this_process() {
        let me = std::process::id();
        let a = start_time(me);
        assert!(a.is_some());
        assert_eq!(a, start_time(me));
    }
}
