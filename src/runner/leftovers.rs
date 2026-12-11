//! Agent processes left behind by an app that crashed. While an agent's tool
//! runs, a small file says which process it is; the next start ends the ones
//! still running, before anything resumes their sessions.
//!
//! macOS and Linux only: on Windows the job object ends them with the app
//! (see `tree`), so nothing is written there.
//!
//! A process is ended only when all of this holds: the app that started it is
//! gone, its pid and start time match the file, and it still runs that tool.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// Where the files are. Unset (demo mode, tests): nothing is written.
static FOLDER: OnceLock<PathBuf> = OnceLock::new();

/// One file, named after the tool's pid.
#[derive(Serialize, Deserialize)]
struct Entry {
    app: u32,
    app_started: String,
    pid: u32,
    started: String,
    /// The program that was started, such as `claude`.
    name: String,
}

/// A process as the system shows it now.
struct Seen {
    /// Differs between two processes that had the same pid.
    started: String,
    args: Vec<String>,
}

/// A tool's file. Dropping it removes the file.
pub struct Note(PathBuf);

impl Drop for Note {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Ends what an earlier run left behind, then keeps notes in `folder`. Call
/// before the first turn is started.
pub fn start(folder: PathBuf) {
    sweep(&folder, platform::look, platform::end);
    let _ = FOLDER.set(folder);
}

/// Notes the tool just started. A crash between the start and this write is
/// the one case that leaves a process nobody ends.
pub fn note(pid: Option<u32>, name: &str) -> Option<Note> {
    let app = std::process::id();
    write(FOLDER.get()?, app, pid?, name, platform::look)
}

fn write(
    folder: &Path,
    app: u32,
    pid: u32,
    name: &str,
    look: impl Fn(u32) -> io::Result<Option<Seen>>,
) -> Option<Note> {
    let started = |pid| Some(look(pid).ok()??.started);
    let entry = Entry {
        app,
        app_started: started(app)?,
        pid,
        started: started(pid)?,
        name: name.to_owned(),
    };
    fs::create_dir_all(folder).ok()?;
    let file = folder.join(format!("{pid}.json"));
    // Written aside first, so a crash never leaves half a file.
    let temporary = file.with_extension("tmp");
    fs::write(&temporary, serde_json::to_vec(&entry).ok()?).ok()?;
    fs::rename(&temporary, &file).ok()?;
    Some(Note(file))
}

fn sweep(folder: &Path, look: impl Fn(u32) -> io::Result<Option<Seen>>, mut end: impl FnMut(u32)) {
    let Ok(files) = fs::read_dir(folder) else {
        return;
    };
    for file in files.flatten().map(|file| file.path()) {
        if file.extension().is_none_or(|kind| kind != "json") {
            continue;
        }
        let Some(entry) = fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Entry>(&bytes).ok())
        else {
            continue;
        };
        // When the system cannot tell, nothing is touched.
        match look(entry.app) {
            // Another copy of the app is running it.
            Ok(Some(app)) if app.started == entry.app_started => continue,
            Ok(_) => {}
            Err(_) => continue,
        }
        match look(entry.pid) {
            // A pid can be used again, so the number alone proves nothing.
            Ok(Some(tool))
                if entry.pid > 1
                    && tool.started == entry.started
                    && runs(&tool.args, &entry.name) =>
            {
                end(entry.pid);
            }
            Ok(_) => {}
            Err(_) => continue,
        }
        let _ = fs::remove_file(&file);
    }
}

/// Whether the command line is that of `name`: the program itself, or the
/// script an interpreter such as `node` was given.
fn runs(args: &[String], name: &str) -> bool {
    let is_name = |arg: &String| {
        // `claude.js` is claude; `claude.md` is not.
        let file = Path::new(arg).file_name().and_then(|file| file.to_str());
        file.is_some_and(|file| {
            let script = [".js", ".mjs", ".cjs"]
                .iter()
                .find_map(|end| file.strip_suffix(end));
            script.unwrap_or(file) == name
        })
    };
    args.first().is_some_and(is_name)
        || args
            .iter()
            .skip(1)
            .find(|arg| !arg.starts_with('-'))
            .is_some_and(is_name)
}

#[cfg(target_os = "linux")]
mod platform {
    use std::fs;
    use std::io;

    use super::Seen;
    pub(super) use crate::runner::tree::end;

    pub fn look(pid: u32) -> io::Result<Option<Seen>> {
        let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        // The name, in brackets, may hold spaces; the fields come after it.
        let ticks = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(19))
            .ok_or_else(|| io::Error::other("unreadable stat"))?;
        // Ticks count from boot, so the boot is part of the time.
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
        let line = fs::read(format!("/proc/{pid}/cmdline"))?;
        Ok(Some(Seen {
            started: format!("{} {ticks}", boot.trim()),
            args: line
                .split(|byte| *byte == 0)
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .collect(),
        }))
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
mod platform {
    use std::io;
    use std::process::Command;

    use super::Seen;
    pub(super) use crate::runner::tree::end;

    pub fn look(pid: u32) -> io::Result<Option<Seen>> {
        let output = Command::new("ps")
            .args(["-ww", "-o", "lstart=,command=", "-p", &pid.to_string()])
            // The same words whatever the user's language and time zone.
            .env("LC_ALL", "C")
            .env("TZ", "UTC0")
            .output()?;
        let text = String::from_utf8_lossy(&output.stdout);
        let words: Vec<&str> = text.split_whitespace().collect();
        // `Fri Dec 11 16:00:00 2026`, then the command line.
        Ok((words.len() > 5).then(|| Seen {
            started: words[..5].join(" "),
            args: words[5..].iter().map(|word| (*word).to_owned()).collect(),
        }))
    }
}

#[cfg(not(unix))]
mod platform {
    use std::io;

    use super::Seen;

    pub fn look(_pid: u32) -> io::Result<Option<Seen>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub fn end(_pid: u32) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const APP: u32 = 10;
    const TOOL: u32 = 20;

    /// A new, empty folder for one test.
    fn temp_folder(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("sugento-leftovers-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// A made-up process list: `(pid, start time, command line)`.
    fn table(rows: &[(u32, &str, &str)]) -> impl Fn(u32) -> io::Result<Option<Seen>> {
        let rows: HashMap<u32, (String, String)> = rows
            .iter()
            .map(|(pid, started, line)| (*pid, ((*started).to_owned(), (*line).to_owned())))
            .collect();
        move |pid| {
            Ok(rows.get(&pid).map(|(started, line)| Seen {
                started: started.clone(),
                args: line.split(' ').map(str::to_owned).collect(),
            }))
        }
    }

    /// Notes a tool while both run, then starts again with `now` running.
    /// Returns what was ended and whether the file is still there.
    fn restart(test: &str, now: &[(u32, &str, &str)]) -> (Vec<u32>, bool) {
        let folder = temp_folder(test);
        let before = table(&[(APP, "a", "sugento"), (TOOL, "t", "claude -p")]);
        let note = write(&folder, APP, TOOL, "claude", before).unwrap();
        let file = note.0.clone();
        // A crash: the file is never removed.
        std::mem::forget(note);
        let mut ended = Vec::new();
        sweep(&folder, table(now), |pid| ended.push(pid));
        let kept = file.exists();
        fs::remove_dir_all(folder).unwrap();
        (ended, kept)
    }

    #[test]
    fn a_leftover_is_ended_once_the_app_is_gone() {
        assert_eq!(
            restart("gone", &[(TOOL, "t", "claude -p")]),
            (vec![TOOL], false)
        );
        // The app's pid went to another process: still gone.
        assert_eq!(
            restart("app-reused", &[(APP, "x", "vim"), (TOOL, "t", "claude")]),
            (vec![TOOL], false)
        );
        let script = "node --no-warnings /usr/local/bin/claude.js -p";
        assert_eq!(
            restart("script", &[(TOOL, "t", script)]),
            (vec![TOOL], false)
        );
    }

    #[test]
    fn a_running_app_keeps_its_agents() {
        let now = [(APP, "a", "sugento"), (TOOL, "t", "claude")];
        assert_eq!(restart("alive", &now), (vec![], true));
    }

    #[test]
    fn a_reused_pid_is_left_alone() {
        // Another start time, then another program.
        assert_eq!(restart("later", &[(TOOL, "u", "claude")]), (vec![], false));
        assert_eq!(
            restart("other", &[(TOOL, "t", "vim claude.md")]),
            (vec![], false)
        );
        assert_eq!(restart("exited", &[]), (vec![], false));
    }

    #[test]
    fn nothing_is_touched_when_the_system_cannot_tell() {
        let folder = temp_folder("unknown");
        let before = table(&[(APP, "a", "sugento"), (TOOL, "t", "claude")]);
        let note = write(&folder, APP, TOOL, "claude", before).unwrap();
        sweep(
            &folder,
            |_| Err(io::ErrorKind::PermissionDenied.into()),
            |pid| panic!("ended {pid}"),
        );
        assert!(note.0.exists());
        drop(note);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
        fs::remove_dir_all(folder).unwrap();
    }

    /// The real system calls, on a process this test starts itself.
    #[cfg(unix)]
    #[test]
    fn a_real_leftover_is_ended() {
        use std::os::unix::process::{CommandExt, ExitStatusExt};

        let folder = temp_folder("real");
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap();
        let me = std::process::id();
        let note = write(&folder, me, child.id(), "sleep", platform::look).unwrap();

        // This process is the app that noted it, and it still runs.
        sweep(&folder, platform::look, platform::end);
        assert!(child.try_wait().unwrap().is_none());

        // As if that app were gone: its start time no longer matches.
        let mut entry: Entry = serde_json::from_slice(&fs::read(&note.0).unwrap()).unwrap();
        entry.app_started = "long ago".to_owned();
        fs::write(&note.0, serde_json::to_vec(&entry).unwrap()).unwrap();
        sweep(&folder, platform::look, platform::end);

        assert_eq!(child.wait().unwrap().signal(), Some(9));
        assert!(!note.0.exists());
        fs::remove_dir_all(folder).unwrap();
    }
}
