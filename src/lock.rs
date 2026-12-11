//! One running app for each data folder. A lock file in the folder holds the
//! owner's process id and start time. The lock never stops a lone app from
//! starting: only an owner that is clearly alive (same pid and same start
//! time) refuses a second app. Anything else is a stale lock and is taken over.

use std::io::Write;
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

/// Takes the lock for `folder`. `Err` is a plain message for the user and is
/// given only when another Sugento is clearly using the folder. `Ok(None)`:
/// the lock could not be kept, and the app starts anyway.
pub fn acquire(folder: &Path) -> Result<Option<Lock>, String> {
    let handover = std::env::var(HANDOVER).ok().and_then(|v| v.parse().ok());
    acquire_with(
        folder,
        std::process::id(),
        handover,
        &start_time,
        Duration::from_secs(10),
    )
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
) -> Result<Option<Lock>, String> {
    if let Err(e) = std::fs::create_dir_all(folder) {
        eprintln!("Lock: cannot create the folder ({e}); starting without a lock.");
        return Ok(None);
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
    for _ in 0..3 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                if let Err(e) = file.write_all(mine.as_bytes()) {
                    eprintln!("Lock: cannot write the lock file ({e}); starting without a lock.");
                    return Ok(None);
                }
                return Ok(Some(held()));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                eprintln!("Lock: cannot create the lock file ({e}); starting without a lock.");
                return Ok(None);
            }
        }
        // Only a readable "pid, start time" with that process alive counts.
        let owner = std::fs::read_to_string(&path).ok().and_then(|text| {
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
                let until = Instant::now() + wait;
                while alive(*pid) {
                    if Instant::now() >= until {
                        return Err(refusal(folder, *pid));
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        eprintln!("Lock: the old lock file is stale; taking it over.");
        // Two starters at once: write to our own name, rename over the lock,
        // then read it back to see whether it is ours.
        let temp = folder.join(format!("{NAME}.{me}"));
        let written = std::fs::write(&temp, &mine).and_then(|()| std::fs::rename(&temp, &path));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&temp);
            eprintln!("Lock: cannot take over ({e}); starting without a lock.");
            return Ok(None);
        }
        if std::fs::read_to_string(&path).is_ok_and(|text| text == mine) {
            return Ok(Some(held()));
        }
    }
    eprintln!("Lock: the lock file keeps changing; starting without a lock.");
    Ok(None)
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
    fn dev_and_test_builds_use_the_dev_folder() {
        let name = crate::store::folder_name();
        assert_eq!(name, "Sugento-dev");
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
            let lock = acquire_with(&dir, 9, None, &fake, SHORT).unwrap().unwrap();
            assert_eq!(read(&dir), "9\na\n", "old lock {old:?}");
            drop(lock);
            assert!(!dir.join(NAME).exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_own_start_time_writes_the_pid_only() {
        let dir = temp("pidonly");
        let lock = acquire_with(&dir, 5, None, &fake, SHORT).unwrap().unwrap();
        assert_eq!(read(&dir), "5\n");
        drop(lock);
        // A pid-only lock is stale for the next app.
        std::fs::write(dir.join(NAME), "1\n").unwrap();
        assert!(acquire_with(&dir, 9, None, &fake, SHORT).unwrap().is_some());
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
        let lock = acquire_with(&dir, 9, Some(1), &probe, Duration::from_secs(5)).unwrap();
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

    #[test]
    fn drop_leaves_a_lock_that_is_no_longer_ours() {
        let dir = temp("notours");
        let lock = acquire_with(&dir, 9, None, &fake, SHORT).unwrap().unwrap();
        std::fs::write(dir.join(NAME), "1\na\n").unwrap();
        drop(lock);
        assert_eq!(read(&dir), "1\na\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_probe_sees_this_process() {
        let me = std::process::id();
        let a = start_time(me);
        assert!(a.is_some());
        assert_eq!(a, start_time(me));
    }
}
