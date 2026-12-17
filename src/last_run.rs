//! How the previous run ended, read from `exit.log` at start-up. When it did
//! not close normally, the app says so once, with where the details are.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Set before the window opens; `App::boot` shows it.
pub static NOTICE: OnceLock<String> = OnceLock::new();

/// The folder next to `exit.log` that holds crash dumps.
pub const DUMPS: &str = "crash-dumps";

/// How many dumps are kept; older ones are deleted.
#[cfg_attr(not(windows), allow(dead_code))]
pub const KEEP_DUMPS: usize = 5;

/// Start of the line the Windows crash watcher writes once the app is gone.
pub const ENDED: &str = "process ended: exit code 0x";

/// A run that started and never logged a normal end.
#[derive(Debug, PartialEq, Eq)]
pub struct Unclean {
    pub pid: u32,
    /// When it started (seconds since 1970).
    pub since: u64,
    /// Plain words for the user.
    pub why: String,
}

/// Reads the log and keeps the notice. Call before this run logs its start.
pub fn remember(folder: &Path) {
    let log = folder.join("exit.log");
    let Ok(text) = std::fs::read_to_string(&log) else {
        return;
    };
    let Some(last) = unclean(&text) else {
        return;
    };
    let dump = dump_of(&folder.join(DUMPS), &last);
    let _ = NOTICE.set(notice(&last, &log, dump.as_deref()));
}

/// The last run in the log, when it has a start and no normal end.
pub fn unclean(log: &str) -> Option<Unclean> {
    let lines: Vec<(u64, u32, &str)> = log.lines().filter_map(parse).collect();
    let start = lines
        .iter()
        .rposition(|(_, _, r)| r.starts_with("start v"))?;
    let (since, pid, _) = lines[start];
    let (mut code, mut panic, mut hang, mut failed) = (None, false, false, None);
    for &(_, owner, reason) in &lines[start + 1..] {
        if owner != pid {
            continue;
        }
        // A worker panic or a hang the app came back from still ends here.
        if matches!(reason, "clean quit" | "Windows session ended")
            || reason.starts_with("event loop ended")
        {
            return None;
        }
        if let Some(rest) = reason.strip_prefix(ENDED) {
            code = rest
                .get(..8)
                .and_then(|hex| u32::from_str_radix(hex, 16).ok());
        } else if reason.starts_with("panic") {
            panic = true;
        } else if reason.starts_with("window hang") {
            hang = true;
        } else if let Some(rest) = reason.strip_prefix("event loop failed: ") {
            failed = Some(rest);
        }
    }
    let why = match (code, failed) {
        // Ended by itself with no error, e.g. on Windows sign-out.
        (Some(0), _) => return None,
        (Some(code), _) => format!("{}, exit code 0x{code:08X}", exit_label(code)),
        (None, Some(what)) => format!("the window could not start: {what}"),
        (None, None) if panic => exit_label(101).to_owned(),
        (None, None) if hang => "the window stopped responding".to_owned(),
        (None, None) => "no reason was recorded".to_owned(),
    };
    Some(Unclean { pid, since, why })
}

/// `"<seconds> pid=<pid> <reason>"`, as written by `store::append_line`.
fn parse(line: &str) -> Option<(u64, u32, &str)> {
    let (time, rest) = line.split_once(' ')?;
    let (pid, reason) = rest.strip_prefix("pid=")?.split_once(' ')?;
    Some((time.parse().ok()?, pid.parse().ok()?, reason))
}

/// Plain words for a process exit code.
pub fn exit_label(code: u32) -> &'static str {
    match code {
        0 => "normal exit",
        // Also used by programs returning a generic failure.
        1 => "error or forced close",
        3 => "aborted",
        101 => "an internal error (panic)",
        0xC000_0005 => "memory access error",
        0xC000_001D => "illegal instruction",
        0xC000_00FD => "stack overflow",
        0xC000_0374 => "heap corruption",
        // Also how Rust's abort and out-of-memory end on Windows.
        0xC000_0409 => "fatal error check (fast fail)",
        0xC000_013A => "closed with Ctrl+C or its console window",
        0x4001_0004 => "ended by a debugger or the system",
        _ => "unexpected exit",
    }
}

/// The watcher's log line for an exit code.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn ended_line(code: u32) -> String {
    format!("{ENDED}{code:08x} {}", exit_label(code))
}

/// The dump the crash left, if one was written (Windows names it
/// `<exe>.<pid>.dmp`). A pid can come back, so it must be newer than the run.
fn dump_of(dumps: &Path, run: &Unclean) -> Option<PathBuf> {
    let suffix = format!(".{}.dmp", run.pid);
    let since = std::time::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(run.since))?;
    std::fs::read_dir(dumps).ok()?.flatten().find_map(|entry| {
        let name = entry.file_name();
        let newer = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| at >= since);
        (name.to_string_lossy().ends_with(&suffix)
            && newer
            && entry.metadata().is_ok_and(|m| m.is_file() && m.len() > 0))
        .then(|| entry.path())
    })
}

/// One short line, no stack: what happened and where to look.
pub fn notice(run: &Unclean, log: &Path, dump: Option<&Path>) -> String {
    let mut text = format!(
        "Sugento did not close normally last time ({}). Details: {}",
        run.why,
        log.display()
    );
    if let Some(dump) = dump {
        text.push_str(&format!(" Crash dump: {}", dump.display()));
    }
    text
}

/// Names of the files to delete so only the newest `keep` remain.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn beyond_newest<T: Ord + Copy>(mut files: Vec<(T, PathBuf)>, keep: usize) -> Vec<PathBuf> {
    // Parallel watchers must pick the same survivors even on a timestamp tie.
    files.sort_by(|a, b| b.cmp(a));
    files.into_iter().skip(keep).map(|(_, path)| path).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_normal_end_needs_no_notice() {
        let log = "10 pid=7 start v1\n12 pid=7 clean quit\n12 pid=7 event loop ended: window close request\n";
        assert_eq!(unclean(log), None);
        // The watcher's own line after a normal end changes nothing.
        let log = format!("{log}13 pid=7 {}\n", ended_line(0));
        assert_eq!(unclean(&log), None);
    }

    #[test]
    fn updates_and_confirmed_session_ends_need_no_notice() {
        for reason in [
            "event loop ended: update installed",
            "Windows session ended",
        ] {
            let log = format!(
                "1 pid=9 start v1\n2 pid=9 {reason}\n3 pid=9 {}\n",
                ended_line(1)
            );
            assert_eq!(unclean(&log), None);
        }
    }

    #[test]
    fn a_start_with_no_end_is_reported() {
        let log = "10 pid=7 start v1\n12 pid=7 clean quit\n20 pid=9 start v1\n";
        let run = unclean(log).unwrap();
        assert_eq!((run.pid, run.since), (9, 20));
        assert_eq!(run.why, "no reason was recorded");
    }

    #[test]
    fn the_watcher_code_names_the_crash() {
        let log = format!("20 pid=9 start v1\n25 pid=9 {}\n", ended_line(0xC000_0409));
        assert_eq!(
            unclean(&log).unwrap().why,
            "fatal error check (fast fail), exit code 0xC0000409"
        );
        let log = format!("20 pid=9 start v1\n25 pid=9 {}\n", ended_line(0xC000_00FD));
        assert_eq!(
            unclean(&log).unwrap().why,
            "stack overflow, exit code 0xC00000FD"
        );
    }

    #[test]
    fn a_panic_or_hang_counts_only_without_a_later_end() {
        let log = "20 pid=9 start v1\n21 pid=9 panic: chat.rs:4\n30 pid=9 event loop ended: window close request\n";
        assert_eq!(unclean(log), None);
        let log = "20 pid=9 start v1\n21 pid=9 panic: chat.rs:4\n";
        assert_eq!(unclean(log).unwrap().why, "an internal error (panic)");
        let log = "20 pid=9 start v1\n21 pid=9 window hang: update Tick\n";
        assert_eq!(unclean(log).unwrap().why, "the window stopped responding");
    }

    #[test]
    fn lines_of_other_runs_and_old_logs_are_ignored() {
        // Before starts were logged, a missing end means nothing.
        assert_eq!(
            unclean("10 pid=7 clean quit\n11 pid=8 event loop ended\n"),
            None
        );
        // A late watcher from the previous run cannot change this one's outcome.
        let log = format!(
            "10 pid=4 start v1\n20 pid=9 start v1\n21 pid=4 {}\n22 pid=9 clean quit\n",
            ended_line(1)
        );
        assert_eq!(unclean(&log), None);
        // Another copy's line (other pid) does not end this run.
        let log = "20 pid=9 start v1\n21 pid=4 event loop ended\n";
        assert_eq!(unclean(log).unwrap().pid, 9);
        assert_eq!(unclean("garbage\n\n20 pid=9 start v1\n").unwrap().pid, 9);
    }

    #[test]
    fn the_notice_is_one_line_with_paths_and_no_stack() {
        let run = Unclean {
            pid: 9,
            since: 0,
            why: "stack overflow, exit code 0xC00000FD".into(),
        };
        let log = Path::new("data").join("exit.log");
        let dump = Path::new("data").join(DUMPS).join("sugento.exe.9.dmp");
        let text = notice(&run, &log, Some(&dump));
        assert!(!text.contains('\n'));
        assert!(text.starts_with("Sugento did not close normally last time (stack overflow"));
        assert!(text.contains(&log.display().to_string()));
        assert!(text.ends_with(&format!("Crash dump: {}", dump.display())));
    }

    #[test]
    fn exit_codes_have_plain_names() {
        assert_eq!(exit_label(0xC000_0005), "memory access error");
        assert_eq!(exit_label(1), "error or forced close");
        assert_eq!(exit_label(0xDEAD), "unexpected exit");
        assert_eq!(
            ended_line(0xC000_0005),
            "process ended: exit code 0xc0000005 memory access error"
        );
    }

    #[test]
    fn only_the_newest_dumps_are_kept() {
        let files = (1..=7u64)
            .map(|at| (at, PathBuf::from(format!("{at}.dmp"))))
            .collect();
        let gone = beyond_newest(files, KEEP_DUMPS);
        assert_eq!(gone, [PathBuf::from("2.dmp"), PathBuf::from("1.dmp")]);
        assert!(beyond_newest(vec![(1u64, PathBuf::from("a"))], KEEP_DUMPS).is_empty());
        let tied = [(1, PathBuf::from("a")), (1, PathBuf::from("b"))];
        assert_eq!(
            beyond_newest(tied.to_vec(), 1),
            beyond_newest(tied.into_iter().rev().collect(), 1)
        );
    }

    #[test]
    fn a_dump_older_than_the_run_is_not_its_dump() {
        let dir = std::env::temp_dir().join(format!("sugento-last-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("sugento.exe.9.dmp"), b"x").unwrap();
        std::fs::write(dir.join("sugento.exe.19.dmp"), b"x").unwrap();
        let run = |since| Unclean {
            pid: 9,
            since,
            why: String::new(),
        };
        assert_eq!(dump_of(&dir, &run(0)), Some(dir.join("sugento.exe.9.dmp")));
        let later = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        assert_eq!(dump_of(&dir, &run(later)), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
