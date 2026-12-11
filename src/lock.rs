//! One running app for each data folder. A lock file in the folder holds the
//! owner's process id and start time. A crashed app leaves a stale lock; it is
//! taken over when that process is gone or has a different start time.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

const NAME: &str = "sugento.lock";

/// Held while the app runs; removes the lock file when dropped.
pub struct Lock(PathBuf);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Takes the lock for `folder`. The error is a plain message for the user.
pub fn acquire(folder: &Path) -> Result<Lock, String> {
    acquire_with(folder, std::process::id(), &start_time)
}

fn acquire_with(
    folder: &Path,
    me: u32,
    probe: &dyn Fn(u32) -> Result<Option<String>, String>,
) -> Result<Lock, String> {
    let fail = |why: String| {
        format!(
            "Sugento did not start: {why}\nData folder: {}\nNothing was changed.",
            folder.display()
        )
    };
    std::fs::create_dir_all(folder)
        .map_err(|e| fail(format!("cannot create the folder ({e}).")))?;
    let path = folder.join(NAME);
    let mine = match probe(me) {
        Ok(Some(start)) => format!("{me}\n{start}\n"),
        Ok(None) => return Err(fail("cannot read its own start time.".into())),
        Err(e) => return Err(fail(format!("cannot read its own start time ({e})."))),
    };
    for _ in 0..2 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(mine.as_bytes())
                    .map_err(|e| fail(format!("cannot write the lock file ({e}).")))?;
                return Ok(Lock(path));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(fail(format!("cannot create the lock file ({e})."))),
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|e| fail(format!("cannot read the lock file ({e}).")))?;
        let mut lines = text.lines();
        let (pid, start) = match (lines.next().map(str::parse::<u32>), lines.next()) {
            (Some(Ok(pid)), Some(start)) => (pid, start),
            _ => return Err(fail("the lock file is not readable.".into())),
        };
        match probe(pid) {
            Ok(Some(now)) if now == start => {
                return Err(fail(format!(
                    "another Sugento (process {pid}) is already using this folder."
                )));
            }
            Ok(_) => {
                // The owner is gone: take over.
                std::fs::remove_file(&path)
                    .map_err(|e| fail(format!("cannot replace the old lock file ({e}).")))?;
            }
            Err(e) => return Err(fail(format!("cannot check the lock owner ({e})."))),
        }
    }
    Err(fail("the lock file keeps changing.".into()))
}

/// When the process started, as text. `Ok(None)`: no such process.
fn start_time(pid: u32) -> Result<Option<String>, String> {
    #[cfg(windows)]
    let output = {
        use std::os::windows::process::CommandExt;
        Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(format!(
                "$p = Get-Process -Id {pid} -ErrorAction SilentlyContinue; \
                 if ($p) {{ $p.StartTime.ToFileTimeUtc() }}"
            ))
            .creation_flags(0x0800_0000)
            .output()
    };
    #[cfg(not(windows))]
    let output = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .output();
    let output = output.map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !text.is_empty() {
        Ok(Some(text))
    } else if cfg!(windows) && !output.status.success() {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sugento-lock-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Process 1 started at "a"; process 2 is gone.
    fn fake(pid: u32) -> Result<Option<String>, String> {
        Ok((pid == 1 || pid == 9).then(|| "a".to_owned()))
    }

    #[test]
    fn second_instance_is_refused_and_names_the_folder() {
        let dir = temp("second");
        let first = acquire_with(&dir, 9, &fake).unwrap();
        std::fs::write(dir.join(NAME), "1\na\n").unwrap();
        let error = acquire_with(&dir, 9, &fake).err().unwrap();
        assert!(error.contains(&dir.display().to_string()));
        assert_eq!(std::fs::read_to_string(dir.join(NAME)).unwrap(), "1\na\n");
        std::mem::forget(first);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dead_or_reused_owner_is_taken_over() {
        let dir = temp("stale");
        std::fs::create_dir_all(&dir).unwrap();
        for old in ["2\na\n", "1\nother\n"] {
            std::fs::write(dir.join(NAME), old).unwrap();
            let lock = acquire_with(&dir, 9, &fake).unwrap();
            assert_eq!(std::fs::read_to_string(dir.join(NAME)).unwrap(), "9\na\n");
            drop(lock);
            assert!(!dir.join(NAME).exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_lock_or_failed_check_refuses() {
        let dir = temp("bad");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(NAME), "junk").unwrap();
        assert!(acquire_with(&dir, 9, &fake).is_err());
        std::fs::write(dir.join(NAME), "1\na\n").unwrap();
        let broken = |pid| {
            if pid == 9 {
                fake(9)
            } else {
                Err("no".to_owned())
            }
        };
        assert!(acquire_with(&dir, 9, &broken).is_err());
        assert_eq!(std::fs::read_to_string(dir.join(NAME)).unwrap(), "1\na\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn real_probe_sees_this_process() {
        let me = std::process::id();
        let a = start_time(me).unwrap();
        assert!(a.is_some());
        assert_eq!(a, start_time(me).unwrap());
    }
}
