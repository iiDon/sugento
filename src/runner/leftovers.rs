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
//! user, since the noted start time, at the head of its own group; it is an
//! orphan (its parent is init or a user's service manager, never a shell) and
//! works inside a worktrees folder of a known project; and neither the app
//! nor anything above the app is in its tree. On any doubt it is left alone.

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
    /// None when the system would not tell.
    cwd: Option<PathBuf>,
}

/// A tool's file. Dropping it removes the file.
pub struct Note(PathBuf);

impl Drop for Note {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Ends what an earlier run left behind, then keeps notes in `folder`. Call
/// before the first turn is started. `worktrees` are the folders agents work
/// in; a process elsewhere is never ended.
pub fn start(folder: PathBuf, worktrees: &[PathBuf]) {
    let roots: Vec<PathBuf> = worktrees
        .iter()
        .filter_map(|root| fs::canonicalize(root).ok())
        .collect();
    sweep(
        &folder,
        std::process::id(),
        &roots,
        platform::look,
        platform::end,
        |line| eprintln!("{line}"),
    );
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
    roots: &[PathBuf],
    look: impl Fn(u32) -> io::Result<Option<Seen>>,
    mut end: impl FnMut(u32),
    mut log: impl FnMut(String),
) {
    let Ok(files) = fs::read_dir(folder) else {
        return;
    };
    for file in files.flatten().map(|file| file.path()) {
        if file.extension().is_none_or(|kind| kind != "json") {
            continue;
        }
        let Some(entry) = read(&file) else {
            log(format!("Left {} alone: the file is odd.", file.display()));
            let _ = fs::remove_file(&file);
            continue;
        };
        match look(entry.app) {
            // Another copy of the app is running it.
            Ok(Some(app)) if app.started == entry.app_started => continue,
            // Not knowing is taken as alive: the file stays for the next start.
            Err(_) => {
                log(format!(
                    "Left process {} alone: the app that started it cannot be read.",
                    entry.pid
                ));
                continue;
            }
            Ok(_) => {}
        }
        match may_end(&entry, me, roots, &look) {
            // Looked at again right before: the pid may just have moved on.
            Ok(()) if matches!(look(entry.pid), Ok(Some(tool)) if tool.started == entry.started) => {
                end(entry.pid);
            }
            Ok(()) => log(format!("Left process {} alone: it changed.", entry.pid)),
            Err("gone") => {}
            Err(why) => log(format!("Left process {} alone: {why}.", entry.pid)),
        }
        let _ = fs::remove_file(&file);
    }
}

/// Whether the live process is a leftover that may be ended, with its tree.
/// The error says which doubt there was.
fn may_end(
    entry: &Entry,
    me: u32,
    roots: &[PathBuf],
    look: &impl Fn(u32) -> io::Result<Option<Seen>>,
) -> Result<(), &'static str> {
    let Ok(Some(app)) = look(me) else {
        return Err("this app cannot be read");
    };
    let tool = match look(entry.pid) {
        Ok(Some(tool)) => tool,
        Ok(None) => return Err("gone"),
        Err(_) => return Err("it cannot be read"),
    };
    let checks = [
        (
            entry.pid > 1 && entry.pid != me && entry.pid != app.group,
            "it is this app",
        ),
        // Not the process Sugento started: a pid that was used again.
        (
            tool.started == entry.started,
            "its start time is not the recorded one",
        ),
        (tool.user == app.user, "it is another user's"),
        // Every tool is started at the head of a group of its own.
        (
            tool.group == entry.pid,
            "it is not at the head of its group",
        ),
        (is_agent(&tool.args), "it is not an agent tool"),
        // Inside a worktree, not a terminal that happens to run the same tool.
        (
            tool.cwd.as_ref().is_some_and(|cwd| {
                roots
                    .iter()
                    .any(|root| cwd.starts_with(root) && cwd != root)
            }),
            "its folder is not a worktree or cannot be read",
        ),
        // The app that started it is gone, so init or a service manager has
        // it. A tool with a shell for a parent belongs to someone's terminal.
        (
            tool.parent == 1 || manager(tool.parent, app.user, look),
            "it has a live parent",
        ),
    ];
    if let Some((_, why)) = checks.iter().find(|(held, _)| !held) {
        return Err(why);
    }
    // The app may itself run under one of these tools.
    let mut above = app.parent;
    for _ in 0..64 {
        if above == entry.pid {
            return Err("this app runs under it");
        }
        if above <= 1 {
            return Ok(());
        }
        let Ok(Some(next)) = look(above) else {
            return Err("what runs this app cannot be read");
        };
        above = next.parent;
    }
    Err("this app is nested too deep to tell")
}

/// Whether `pid` is the user's own service manager, which adopts orphans.
fn manager(pid: u32, user: u32, look: &impl Fn(u32) -> io::Result<Option<Seen>>) -> bool {
    let Ok(Some(parent)) = look(pid) else {
        return false;
    };
    parent.user == user
        && parent
            .args
            .first()
            .and_then(|arg| Path::new(arg).file_name())
            .is_some_and(|name| name == "systemd" || name == "launchd")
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
        match read(pid) {
            // It may end between two of the reads.
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    // ESRCH: /proc says so for a process that is ending.
                    || error.raw_os_error() == Some(3) =>
            {
                Ok(None)
            }
            seen => seen.map(Some),
        }
    }

    fn read(pid: u32) -> io::Result<Seen> {
        let folder = format!("/proc/{pid}");
        let stat = fs::read_to_string(format!("{folder}/stat"))?;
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
        Ok(Seen {
            started: format!("{} {ticks}", boot.trim()),
            user: fs::metadata(&folder)?.uid(),
            cwd: fs::read_link(format!("{folder}/cwd")).ok(),
            parent: number(1).ok_or_else(unreadable)?,
            group: number(2).ok_or_else(unreadable)?,
            args: line
                .split(|byte| *byte == 0)
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .collect(),
        })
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
        // `-Fn` prints one `n<path>` line.
        let cwd = Command::new("lsof")
            .args(["-a", "-d", "cwd", "-Fn", "-p"])
            .arg(pid.to_string())
            .output()
            .ok()
            .and_then(|out| {
                let text = String::from_utf8_lossy(&out.stdout).into_owned();
                text.lines()
                    .find_map(|line| line.strip_prefix('n').map(Into::into))
            });
        // Then `Fri Dec 11 16:00:00 2026` and the command line.
        Ok(Some(Seen {
            cwd,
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
            cwd: Some(PathBuf::from("/w/.sugento-worktrees/repo-fix")),
        };
        (pid, seen)
    }

    fn roots() -> Vec<PathBuf> {
        vec![PathBuf::from("/w/.sugento-worktrees")]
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
        let (ended, kept, _) = restart_logged(test, now);
        (ended, kept)
    }

    /// The same, with the lines the cleanup wrote to the log.
    fn restart_logged(test: &str, now: Vec<(u32, Seen)>) -> (Vec<u32>, bool, Vec<String>) {
        let folder = temp_folder(test);
        let before = table(vec![process(OLD, "a", "sugento"), tool("claude -p")]);
        let note = write(&folder, OLD, TOOL, before).unwrap();
        let file = note.0.clone();
        // A crash: the file is never removed.
        std::mem::forget(note);
        let (mut ended, mut lines) = (Vec::new(), Vec::new());
        let look = table(now);
        sweep(
            &folder,
            ME,
            &roots(),
            look,
            |pid| ended.push(pid),
            |line| lines.push(line),
        );
        let kept = file.exists();
        fs::remove_dir_all(folder).unwrap();
        (ended, kept, lines)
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
        let left = |test, now| {
            let (ended, kept, log) = restart_logged(test, now);
            assert_eq!((ended, kept), (vec![], false), "{test}");
            // One plain line says why nothing was done.
            assert_eq!(log.len(), 1, "{test}: {log:?}");
            assert!(log[0].starts_with("Left process 20 alone: "), "{log:?}");
        };
        // Already gone: nothing to leave alone.
        assert_eq!(
            restart_logged("exited", vec![me()]),
            (vec![], false, vec![])
        );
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
        // Its parent is alive: a tool in somebody's terminal.
        let mut child = tool("claude");
        child.1.parent = SHELL;
        let shell = process(SHELL, "s", "bash");
        left("parent", vec![me(), shell.clone(), child]);
        // Its folder is elsewhere, or cannot be read.
        for cwd in [
            Some("/home/me/project"),
            Some("/w/.sugento-worktrees"),
            Some("/w/.sugento-worktrees-other/x"),
            None,
        ] {
            let mut away = tool("claude");
            away.1.cwd = cwd.map(PathBuf::from);
            left(cwd.unwrap_or("unreadable"), vec![me(), away]);
        }
        // A service manager of the same user is an orphan's parent too.
        let mut adopted = tool("claude");
        adopted.1.parent = SHELL;
        let manager = process(SHELL, "s", "/usr/lib/systemd/systemd --user");
        assert_eq!(
            restart("manager", vec![me(), manager.clone(), adopted.clone()]),
            (vec![TOOL], false)
        );
        let mut other = manager;
        other.1.user = 502;
        left("other-manager", vec![me(), other, adopted]);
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
        sweep(
            &folder,
            ME,
            &roots(),
            now(),
            |pid| panic!("ended {pid}"),
            drop,
        );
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
        sweep(
            &folder,
            ME,
            &roots(),
            now,
            |pid| panic!("ended {pid}"),
            drop,
        );
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn an_unreadable_noting_app_counts_as_alive() {
        let folder = temp_folder("app-unknown");
        let before = table(vec![process(OLD, "a", "sugento"), tool("claude")]);
        let note = write(&folder, OLD, TOOL, before).unwrap();
        let rows = table(vec![me(), tool("claude")]);
        // Only the old app's state cannot be read.
        let look = |pid| match pid {
            OLD => Err(io::ErrorKind::PermissionDenied.into()),
            _ => rows(pid),
        };
        let mut log = Vec::new();
        sweep(
            &folder,
            ME,
            &roots(),
            look,
            |pid| panic!("ended {pid}"),
            |line| log.push(line),
        );
        // Kept for the next start, with one line.
        assert!(note.0.exists());
        assert_eq!(log.len(), 1, "{log:?}");
        assert!(log[0].starts_with("Left process 20 alone: "), "{log:?}");
        drop(note);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn nothing_is_ended_when_the_system_cannot_tell() {
        let folder = temp_folder("unknown");
        let before = table(vec![process(OLD, "a", "sugento"), tool("claude")]);
        let note = write(&folder, OLD, TOOL, before).unwrap();
        // The old app is gone, but the tool's state cannot be read.
        let rows = table(vec![me()]);
        let blind = |pid| match pid {
            TOOL => Err(io::ErrorKind::PermissionDenied.into()),
            _ => rows(pid),
        };
        sweep(
            &folder,
            ME,
            &roots(),
            blind,
            |pid| panic!("ended {pid}"),
            drop,
        );
        assert!(!note.0.exists());
        fs::remove_dir_all(folder).unwrap();
    }

    /// Kills what it was given when dropped.
    #[cfg(unix)]
    #[derive(Default)]
    struct Reaper(std::cell::RefCell<Vec<u32>>);

    #[cfg(unix)]
    impl Reaper {
        fn add(&self, pid: u32) -> u32 {
            self.0.borrow_mut().push(pid);
            pid
        }
    }

    #[cfg(unix)]
    impl Drop for Reaper {
        fn drop(&mut self) {
            for pid in self.0.borrow().iter() {
                let _ = std::process::Command::new("kill")
                    .args(["-9", &pid.to_string()])
                    .status();
            }
        }
    }

    /// The real system calls, on processes this test starts itself.
    #[cfg(unix)]
    #[test]
    fn only_a_real_orphaned_agent_in_a_worktree_is_ended() {
        use std::os::unix::fs::symlink;
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};

        let folder = temp_folder("real");
        let me = std::process::id();
        // Ends every process the test starts, also when an assert fails.
        let reaper = Reaper::default();
        let inside = folder.join(".sugento-worktrees").join("repo-fix");
        let outside = folder.join("elsewhere");
        fs::create_dir_all(&inside).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let roots = vec![fs::canonicalize(folder.join(".sugento-worktrees")).unwrap()];
        let sleep = ["/bin/sleep", "/usr/bin/sleep"]
            .into_iter()
            .find(|path| Path::new(path).exists())
            .unwrap();
        let link = |name: &str| {
            let path = folder.join(name);
            let _ = symlink(sleep, &path);
            path
        };
        // Started by this test: it is the parent, alive.
        let child = |name: &str, cwd: &Path| {
            let child = Command::new(link(name))
                .arg("60")
                .current_dir(cwd)
                .process_group(0)
                .spawn()
                .unwrap();
            reaper.add(child.id());
            child
        };
        // The shell starts it in a group of its own and ends: an orphan.
        let orphan = |name: &str, cwd: &Path| -> u32 {
            let output = Command::new("bash")
                .args([
                    "-c",
                    r#"set -m; "$0" 60 >/dev/null 2>&1 </dev/null & echo $!"#,
                ])
                .arg(link(name))
                .current_dir(cwd)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            let pid = String::from_utf8_lossy(&output.stdout)
                .trim()
                .parse()
                .unwrap();
            reaper.add(pid)
        };
        let alive = |pid: u32| {
            // A zombie, waiting to be reaped, is no longer running.
            platform::look(pid)
                .unwrap()
                .is_some_and(|seen| seen.args.iter().any(|arg| !arg.is_empty()))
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
        let run = || sweep(&folder, me, &roots, platform::look, platform::end, drop);

        let (mut wrong_name, mut live_parent) = (child("sleep", &inside), child("claude", &inside));
        // Named claude, started by this test (a live parent), outside.
        let mut stranger = child("claude", &outside);
        let (wrong_time, elsewhere) = (orphan("claude", &inside), orphan("claude", &outside));
        let renamed = orphan("sleep", &inside);
        let all = [wrong_time, elsewhere, renamed];
        let held = [wrong_name.id(), live_parent.id()];
        forge(wrong_name.id(), None);
        forge(live_parent.id(), None);
        forge(stranger.id(), None);
        forge(wrong_time, Some("long ago"));
        forge(elsewhere, None);
        forge(renamed, None);
        forge(me, None);
        run();
        assert!(wrong_name.try_wait().unwrap().is_none());
        assert!(live_parent.try_wait().unwrap().is_none());
        assert!(stranger.try_wait().unwrap().is_none());
        assert!(all.iter().all(|pid| alive(*pid)));
        assert_eq!(
            fs::read_dir(&folder)
                .unwrap()
                .filter(|f| f
                    .as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|e| e == "json"))
                .count(),
            0
        );
        assert!(held.iter().all(|pid| alive(*pid)));

        // The one that is a leftover: named, an orphan, in a worktree.
        let target = orphan("claude", &inside);
        let parent = platform::look(target).unwrap().unwrap().parent;
        if parent != 1
            && !manager(
                parent,
                platform::look(me).unwrap().unwrap().user,
                &platform::look,
            )
        {
            eprintln!("skipped: the orphan went to process {parent}, which is no manager");
        } else {
            // Noted by this app, which still runs.
            let note = write(&folder, me, target, platform::look).unwrap();
            run();
            assert!(alive(target));
            drop(note);
            forge(target, None);
            run();
            let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while alive(target) && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            assert!(!alive(target));
        }

        fs::remove_dir_all(folder).unwrap();
    }
}
