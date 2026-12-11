//! Agent processes left behind by an app that crashed. While an agent's tool
//! runs, a small file says which process it is; the next start ends the ones
//! still running, before anything resumes their sessions.
//!
//! macOS and Linux only: on Windows the job object ends them with the app
//! (see `tree`), so nothing is written there.
//!
//! The file is not proof: agents run as the same user and can write one. So
//! the live process is checked itself, and ended only when all of this holds:
//! the app that noted it is gone; it runs one of the agent tools, as the same
//! user, since the noted start time, at the head of its own group; and neither
//! the app nor anything above the app is in its tree. On any doubt it is left
//! alone.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

/// Where the files are. Unset (demo mode, tests): nothing is written.
static FOLDER: OnceLock<PathBuf> = OnceLock::new();

/// The only programs ever ended: the ones the runner starts.
const TOOLS: [&str; 3] = ["claude", "codex", "gemini"];
/// A file of ours is far smaller.
const MAX_FILE: u64 = 4096;

/// One file, named after the tool's pid.
#[derive(Serialize, Deserialize)]
struct Entry {
    app: u32,
    app_started: String,
    pid: u32,
    started: String,
}

/// A process as the system shows it now.
#[derive(Clone)]
struct Seen {
    /// Differs between two processes that had the same pid.
    started: String,
    user: u32,
    parent: u32,
    group: u32,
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
    sweep(&folder, std::process::id(), platform::look, platform::end);
    let _ = FOLDER.set(folder);
}

/// Notes the tool just started. A crash between the start and this write is
/// the one case that leaves a process nobody ends.
pub fn note(pid: Option<u32>) -> Option<Note> {
    write(FOLDER.get()?, std::process::id(), pid?, platform::look)
}

fn write(
    folder: &Path,
    app: u32,
    pid: u32,
    look: impl Fn(u32) -> io::Result<Option<Seen>>,
) -> Option<Note> {
    let started = |pid| Some(look(pid).ok()??.started);
    let entry = Entry {
        app,
        app_started: started(app)?,
        pid,
        started: started(pid)?,
    };
    fs::create_dir_all(folder).ok()?;
    let file = folder.join(format!("{pid}.json"));
    // Written aside first, so a crash never leaves half a file.
    let temporary = file.with_extension("tmp");
    fs::write(&temporary, serde_json::to_vec(&entry).ok()?).ok()?;
    fs::rename(&temporary, &file).ok()?;
    Some(Note(file))
}

/// Nothing for a file that is too big, broken or not a plain file.
fn read(file: &Path) -> Option<Entry> {
    // A pipe in its place would hold up the start.
    if !fs::symlink_metadata(file).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(file)
        .ok()?
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_FILE {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn sweep(
    folder: &Path,
    me: u32,
    look: impl Fn(u32) -> io::Result<Option<Seen>>,
    mut end: impl FnMut(u32),
) {
    let Ok(files) = fs::read_dir(folder) else {
        return;
    };
    for file in files.flatten().map(|file| file.path()) {
        if file.extension().is_none_or(|kind| kind != "json") {
            continue;
        }
        if let Some(entry) = read(&file) {
            // Another copy of the app is running it.
            if matches!(look(entry.app), Ok(Some(app)) if app.started == entry.app_started) {
                continue;
            }
            if may_end(&entry, me, &look)
                // Looked at again right before: the pid may just have moved on.
                && matches!(look(entry.pid), Ok(Some(tool)) if tool.started == entry.started)
            {
                end(entry.pid);
            }
        }
        let _ = fs::remove_file(&file);
    }
}

/// Whether the live process is a leftover that may be ended, with its tree.
fn may_end(entry: &Entry, me: u32, look: &impl Fn(u32) -> io::Result<Option<Seen>>) -> bool {
    let (Ok(Some(app)), Ok(Some(tool))) = (look(me), look(entry.pid)) else {
        return false;
    };
    let ours = entry.pid > 1
        && entry.pid != me
        && entry.pid != app.group
        && tool.started == entry.started
        && tool.user == app.user
        // Every tool is started at the head of a group of its own.
        && tool.group == entry.pid
        && is_agent(&tool.args);
    if !ours {
        return false;
    }
    // The app may itself run under one of these tools.
    let mut above = app.parent;
    for _ in 0..64 {
        if above == entry.pid {
            return false;
        }
        if above <= 1 {
            return true;
        }
        let Ok(Some(next)) = look(above) else {
            return false;
        };
        above = next.parent;
    }
    false
}

/// Whether the command line is one of the agent tools: the program itself, or
/// the script `node` was given.
fn is_agent(args: &[String]) -> bool {
    // `claude.js` is claude; `claude.md` is not.
    let name = |arg: &String| {
        let file = Path::new(arg).file_name()?.to_str()?;
        let script = [".js", ".mjs", ".cjs"]
            .iter()
            .find_map(|end| file.strip_suffix(end));
        Some(script.unwrap_or(file).to_owned())
    };
    let tool = |arg: &String| name(arg).is_some_and(|name| TOOLS.contains(&name.as_str()));
    let Some(program) = args.first() else {
        return false;
    };
    tool(program)
        || name(program).is_some_and(|name| name == "node" || name == "nodejs")
            && args
                .iter()
                .skip(1)
                .find(|arg| !arg.starts_with('-'))
                .is_some_and(tool)
}

#[cfg(target_os = "linux")]
mod platform {
    use std::fs;
    use std::io;
    use std::os::unix::fs::MetadataExt;

    use super::Seen;
    pub(super) use crate::runner::tree::end;

    pub fn look(pid: u32) -> io::Result<Option<Seen>> {
        let folder = format!("/proc/{pid}");
        let stat = match fs::read_to_string(format!("{folder}/stat")) {
            Ok(stat) => stat,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let unreadable = || io::Error::other("unreadable stat");
        // The name, in brackets, may hold spaces; the fields come after it.
        let fields: Vec<&str> = stat
            .rsplit_once(')')
            .ok_or_else(unreadable)?
            .1
            .split_whitespace()
            .collect();
        let number = |at: usize| fields.get(at).and_then(|field| field.parse::<u32>().ok());
        let ticks = fields.get(19).ok_or_else(unreadable)?;
        // Ticks count from boot, so the boot is part of the time.
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
        let line = fs::read(format!("{folder}/cmdline"))?;
        Ok(Some(Seen {
            started: format!("{} {ticks}", boot.trim()),
            user: fs::metadata(&folder)?.uid(),
            parent: number(1).ok_or_else(unreadable)?,
            group: number(2).ok_or_else(unreadable)?,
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
            .args(["-ww", "-o", "uid=,ppid=,pgid=,lstart=,command=", "-p"])
            .arg(pid.to_string())
            // The same words whatever the user's language and time zone.
            .env("LC_ALL", "C")
            .env("TZ", "UTC0")
            .output()?;
        let text = String::from_utf8_lossy(&output.stdout);
        let words: Vec<&str> = text.split_whitespace().collect();
        if words.is_empty() {
            return Ok(None);
        }
        let number = |at: usize| words.get(at).and_then(|word| word.parse::<u32>().ok());
        let (Some(user), Some(parent), Some(group), true) =
            (number(0), number(1), number(2), words.len() > 8)
        else {
            return Err(io::Error::other("unreadable ps line"));
        };
        // Then `Fri Dec 11 16:00:00 2026` and the command line.
        Ok(Some(Seen {
            started: words[3..8].join(" "),
            user,
            parent,
            group,
            args: words[8..].iter().map(|word| (*word).to_owned()).collect(),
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

    /// The app that crashed, the app starting now, the tool and its shell.
    const OLD: u32 = 10;
    const ME: u32 = 11;
    const TOOL: u32 = 20;
    const SHELL: u32 = 30;

    /// A new, empty folder for one test.
    fn temp_folder(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("sugento-leftovers-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// A made-up process: its own group, started by init.
    fn process(pid: u32, started: &str, line: &str) -> (u32, Seen) {
        let seen = Seen {
            started: started.to_owned(),
            user: 501,
            parent: 1,
            group: pid,
            args: line.split(' ').map(str::to_owned).collect(),
        };
        (pid, seen)
    }

    fn table(rows: Vec<(u32, Seen)>) -> impl Fn(u32) -> io::Result<Option<Seen>> {
        let rows: HashMap<u32, Seen> = rows.into_iter().collect();
        move |pid| Ok(rows.get(&pid).cloned())
    }

    fn me() -> (u32, Seen) {
        process(ME, "m", "sugento")
    }

    fn tool(line: &str) -> (u32, Seen) {
        process(TOOL, "t", line)
    }

    /// Notes a tool while both run, then starts again with `now` running.
    /// Returns what was ended and whether the file is still there.
    fn restart(test: &str, now: Vec<(u32, Seen)>) -> (Vec<u32>, bool) {
        let folder = temp_folder(test);
        let before = table(vec![process(OLD, "a", "sugento"), tool("claude -p")]);
        let note = write(&folder, OLD, TOOL, before).unwrap();
        let file = note.0.clone();
        // A crash: the file is never removed.
        std::mem::forget(note);
        let mut ended = Vec::new();
        sweep(&folder, ME, table(now), |pid| ended.push(pid));
        let kept = file.exists();
        fs::remove_dir_all(folder).unwrap();
        (ended, kept)
    }

    #[test]
    fn a_leftover_is_ended_once_the_app_is_gone() {
        for (test, line) in [
            ("gone", "claude -p"),
            ("codex", "/usr/bin/codex exec"),
            ("script", "node --no-warnings /usr/local/bin/gemini.js -p"),
        ] {
            let ended = restart(test, vec![me(), tool(line)]);
            assert_eq!(ended, (vec![TOOL], false), "{line}");
        }
        // The old app's pid went to another process: still gone.
        let now = vec![me(), process(OLD, "x", "vim"), tool("claude")];
        assert_eq!(restart("app-reused", now), (vec![TOOL], false));
    }

    #[test]
    fn a_running_app_keeps_its_agents() {
        let now = vec![me(), process(OLD, "a", "sugento"), tool("claude")];
        assert_eq!(restart("alive", now), (vec![], true));
    }

    #[test]
    fn on_any_doubt_the_process_is_left_alone() {
        let left = |test, now| assert_eq!(restart(test, now), (vec![], false), "{test}");
        left("exited", vec![me()]);
        left("later", vec![me(), process(TOOL, "u", "claude")]);
        for (test, line) in [
            ("sleep", "sleep 60"),
            ("read", "vim claude"),
            ("note", "node claude.md"),
        ] {
            left(test, vec![me(), tool(line)]);
        }
        let mut other = tool("claude");
        other.1.user = 502;
        left("user", vec![me(), other]);
        let mut member = tool("claude");
        member.1.group = SHELL;
        left("not-a-leader", vec![me(), member]);
        // The app was started from inside this tool.
        let mut app = me();
        app.1.parent = SHELL;
        let mut shell = process(SHELL, "s", "bash");
        shell.1.parent = TOOL;
        left("above", vec![app.clone(), shell, tool("claude")]);
        left("unknown-above", vec![app, tool("claude")]);
        // Or shares its group.
        let mut piped = me();
        piped.1.group = TOOL;
        left("group", vec![piped, tool("claude")]);
        left("no-self", vec![tool("claude")]);
    }

    #[test]
    fn the_app_itself_is_never_ended() {
        let folder = temp_folder("self");
        let now = || table(vec![process(ME, "m", "claude")]);
        let note = write(&folder, ME, ME, now()).unwrap();
        // Forged: noted by an app that is gone.
        let text = fs::read_to_string(&note.0).unwrap();
        let forged = text.replace("\"app\":11", "\"app\":99");
        assert_ne!(forged, text);
        fs::write(&note.0, forged).unwrap();
        sweep(&folder, ME, now(), |pid| panic!("ended {pid}"));
        assert!(!note.0.exists());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn broken_and_oversized_files_are_deleted() {
        let folder = temp_folder("broken");
        let huge = format!(
            r#"{{"app":99,"app_started":"a","pid":20,"started":"t"}}{}"#,
            " ".repeat(5000)
        );
        fs::write(folder.join("1.json"), "not json").unwrap();
        fs::write(folder.join("2.json"), huge).unwrap();
        let now = table(vec![me(), tool("claude")]);
        sweep(&folder, ME, now, |pid| panic!("ended {pid}"));
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn nothing_is_ended_when_the_system_cannot_tell() {
        let folder = temp_folder("unknown");
        let before = table(vec![process(OLD, "a", "sugento"), tool("claude")]);
        let note = write(&folder, OLD, TOOL, before).unwrap();
        let blind = |_| Err(io::ErrorKind::PermissionDenied.into());
        sweep(&folder, ME, blind, |pid| panic!("ended {pid}"));
        assert!(!note.0.exists());
        fs::remove_dir_all(folder).unwrap();
    }

    /// The real system calls, on processes this test starts itself.
    #[cfg(unix)]
    #[test]
    fn only_a_real_agent_leftover_is_ended() {
        use std::os::unix::process::{CommandExt, ExitStatusExt};

        let folder = temp_folder("real");
        let me = std::process::id();
        let spawn = |name: &str| {
            std::process::Command::new("sleep")
                .arg0(name)
                .arg("60")
                .process_group(0)
                .spawn()
                .unwrap()
        };
        // A forged file: its app is "gone", its start time may be wrong.
        let forge = |pid: u32, started: Option<&str>| {
            let entry = Entry {
                app: me,
                app_started: "long ago".to_owned(),
                pid,
                started: started.map_or_else(
                    || platform::look(pid).unwrap().unwrap().started,
                    str::to_owned,
                ),
            };
            let file = folder.join(format!("{pid}.json"));
            fs::write(&file, serde_json::to_vec(&entry).unwrap()).unwrap();
        };
        let run = || sweep(&folder, me, platform::look, platform::end);

        let (mut wrong_name, mut wrong_time) = (spawn("sleep"), spawn("claude"));
        forge(wrong_name.id(), None);
        forge(wrong_time.id(), Some("long ago"));
        forge(me, None);
        run();
        assert!(wrong_name.try_wait().unwrap().is_none());
        assert!(wrong_time.try_wait().unwrap().is_none());
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);

        // Noted by this app, which still runs.
        let mut tool = spawn("claude");
        let note = write(&folder, me, tool.id(), platform::look).unwrap();
        run();
        assert!(tool.try_wait().unwrap().is_none());
        drop(note);

        forge(tool.id(), None);
        run();
        assert_eq!(tool.wait().unwrap().signal(), Some(9));

        for mut child in [wrong_name, wrong_time] {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        fs::remove_dir_all(folder).unwrap();
    }
}
