//! The files a worker's turn changed (#97): a short list with the lines each
//! one added and removed, kept on one chat entry, and the diff of a file,
//! read from git only when the user opens it. The diff text is never saved,
//! so the saved file stays small.
//!
//! As a turn starts, the worker's folder is looked at: its commit and what
//! was already changed and not committed. As it ends, everything that differs
//! from that commit (new files too) is listed, less the files that were
//! already changed the same way before the turn. When the turn left nothing
//! uncommitted, the diff is between its first and last commit, so it reads
//! the same later. Otherwise it is between the first commit and the folder as
//! it is when the diff is opened.
//!
//! Every git call goes through `safe_git` and runs on a blocking thread,
//! never on the one that draws the window. `GIT_OPTIONAL_LOCKS=0` keeps these
//! reads from taking the index lock the agent may need at the same moment.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::{Deserialize, Serialize};

/// At most this many files are listed on one turn; the rest are counted.
pub const MAX_FILES: usize = 100;
/// New files (not known to git yet) whose lines are counted. Past this they
/// are listed with no count.
const MAX_NEW: usize = 200;
/// A new file larger than this is not read to count its lines.
const MAX_NEW_BYTES: u64 = 8 * 1024 * 1024;
/// All the new files of one look together are read up to this much to count
/// their lines; past it they are listed with no count.
const MAX_NEW_TOTAL: u64 = 32 * 1024 * 1024;
/// Git reads this much of a file to tell whether it is binary.
const SNIFF: usize = 8000;
/// One git call gives up after this long (a huge folder), and the turn gets
/// no list. Git runs beside the turn, never in front of it.
const GIT_WAIT: std::time::Duration = std::time::Duration::from_secs(20);
/// How often a running git is looked at.
const GIT_POLL: std::time::Duration = std::time::Duration::from_millis(10);
/// More output than this is not read.
const GIT_MOST: usize = 64 * 1024 * 1024;
/// A diff is read up to this much: far more than `MOST` lines.
const DIFF_MOST: usize = 8 * 1024 * 1024;
/// A diff shows this many lines until the user asks for all of them.
pub const SHOWN: usize = 300;
/// Even "Show all" stops here: more is too long to read in the chat.
pub const MOST: usize = 3000;

/// The files one turn changed. Only names and counts: no diff text.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Changes {
    /// The commit the turn started on.
    pub from: String,
    /// The commit it ended on, when it left nothing uncommitted. None: the
    /// diff is read against the folder itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// The first `MAX_FILES` files, by path.
    pub files: Vec<File>,
    /// How many more files changed than are listed.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more: usize,
    /// Lines added and removed in all of the files, listed or not.
    #[serde(default)]
    pub added: u64,
    #[serde(default)]
    pub removed: u64,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// One changed file, by its path in the repo.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub path: String,
    #[serde(default)]
    pub added: u32,
    #[serde(default)]
    pub removed: u32,
    /// Git has no lines to count: an image, an archive.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub binary: bool,
}

impl File {
    fn count(&self) -> Count {
        (self.added, self.removed, self.binary)
    }
}

type Count = (u32, u32, bool);

/// The folder as a turn starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Start {
    /// Its commit.
    head: String,
    /// What was already changed and not committed, with its counts.
    dirty: BTreeMap<String, Count>,
}

/// Looks at the folder as a turn starts. None when it is no git folder with
/// a commit: that turn gets no list.
pub async fn start(folder: PathBuf) -> Option<Start> {
    crate::safe_git::built(move || start_now(&folder)).await
}

/// What the turn that started at `start` changed. None when it changed
/// nothing, or the folder is gone.
pub async fn finish(folder: PathBuf, start: Start) -> Option<Changes> {
    crate::safe_git::built(move || finish_now(&folder, &start)).await
}

fn start_now(folder: &Path) -> Option<Start> {
    let (top, head) = place(folder)?;
    let (tracked, new) = changed(&top, &head).ok()?;
    let dirty = tracked
        .iter()
        .chain(&new)
        .map(|file| (file.path.clone(), file.count()))
        .collect();
    Some(Start { head, dirty })
}

fn finish_now(folder: &Path, start: &Start) -> Option<Changes> {
    let (top, head) = place(folder)?;
    let (tracked, new) = changed(&top, &start.head).ok()?;
    let mut files: Vec<File> = tracked
        .into_iter()
        .chain(new)
        // Changed before the turn and not touched by it.
        .filter(|file| start.dirty.get(&file.path) != Some(&file.count()))
        .collect();
    if files.is_empty() {
        return None;
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    // Nothing left uncommitted: the turn's own commits name it for good.
    let clean = head != start.head
        && changed(&top, &head).is_ok_and(|(tracked, new)| tracked.is_empty() && new.is_empty());
    Some(listed(start.head.clone(), clean.then_some(head), files))
}

/// The list as it is kept: totals of all, names of the first `MAX_FILES`.
fn listed(from: String, to: Option<String>, mut files: Vec<File>) -> Changes {
    let added = files.iter().map(|f| u64::from(f.added)).sum();
    let removed = files.iter().map(|f| u64::from(f.removed)).sum();
    let more = files.len().saturating_sub(MAX_FILES);
    files.truncate(MAX_FILES);
    Changes {
        from,
        to,
        files,
        more,
        added,
        removed,
    }
}

/// The top of the folder's repo and its commit.
fn place(folder: &Path) -> Option<(PathBuf, String)> {
    if !folder.is_dir() {
        return None;
    }
    let out = git(folder, &["rev-parse", "--show-toplevel", "HEAD"]).ok()?;
    let out = String::from_utf8_lossy(&out);
    let mut lines = out.lines();
    let top = PathBuf::from(lines.next()?.trim());
    let head = lines.next()?.trim().to_owned();
    (!head.is_empty() && top.is_dir()).then_some((top, head))
}

/// What differs from commit `base` in the folder: the files git knows (with
/// its counts) and the new ones (counted here).
fn changed(top: &Path, base: &str) -> Result<(Vec<File>, Vec<File>), String> {
    let out = git(
        top,
        &[
            "diff",
            "--numstat",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            base,
            "--",
        ],
    )?;
    let tracked = parse_numstat(&out);
    let out = git(top, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let mut budget = MAX_NEW_TOTAL;
    let new = split_z(&out)
        .enumerate()
        .map(|(at, path)| {
            let (added, binary) = if at < MAX_NEW {
                count_new(&top.join(&path), &mut budget)
            } else {
                (0, false)
            };
            File {
                path,
                added,
                removed: 0,
                binary,
            }
        })
        .collect();
    Ok((tracked, new))
}

/// Reads `git diff --numstat -z --no-renames`: `added<TAB>removed<TAB>path`
/// and a NUL for each file; `-` and `-` for a binary one.
pub fn parse_numstat(out: &[u8]) -> Vec<File> {
    split_z(out)
        .filter_map(|record| {
            let mut parts = record.splitn(3, '\t');
            let (added, removed) = (parts.next()?, parts.next()?);
            let path = parts.next().filter(|path| !path.is_empty())?;
            Some(File {
                path: path.to_owned(),
                added: added.parse().unwrap_or(0),
                removed: removed.parse().unwrap_or(0),
                binary: added == "-" && removed == "-",
            })
        })
        .collect()
}

fn split_z(out: &[u8]) -> impl Iterator<Item = String> + '_ {
    out.split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
}

/// The lines of a new file, as git would count them, and whether it is
/// binary. A file too large to read counts no lines.
fn count_new(path: &Path, budget: &mut u64) -> (u32, bool) {
    let Ok(meta) = std::fs::metadata(path) else {
        return (0, false);
    };
    if !meta.is_file() || meta.len() > MAX_NEW_BYTES || meta.len() > *budget {
        return (0, false);
    }
    *budget -= meta.len();
    let Ok(bytes) = std::fs::read(path) else {
        return (0, false);
    };
    count_lines(&bytes)
}

fn count_lines(bytes: &[u8]) -> (u32, bool) {
    if is_binary(bytes) {
        return (0, true);
    }
    let breaks = bytes.iter().filter(|b| **b == b'\n').count();
    let open = !bytes.is_empty() && !bytes.ends_with(b"\n");
    (
        u32::try_from(breaks + usize::from(open)).unwrap_or(u32::MAX),
        false,
    )
}

/// Git's own test: a NUL in the first 8000 bytes.
fn is_binary(bytes: &[u8]) -> bool {
    bytes[..bytes.len().min(SNIFF)].contains(&0)
}

/// A git call in `folder` through `safe_git`, its output or what it said.
/// More output than `GIT_MOST`, or more time than `GIT_WAIT`, is a failure:
/// in a huge folder the list is left out rather than waited for.
fn git(folder: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    match git_capped(folder, args, GIT_MOST)? {
        (out, false) => Ok(out),
        (_, true) => Err("git gave too much to read".to_owned()),
    }
}

/// Like `git`, but output past `most` bytes is dropped (and git stopped)
/// instead of failing: the second value says it was.
fn git_capped(folder: &Path, args: &[&str], most: usize) -> Result<(Vec<u8>, bool), String> {
    use std::io::Read;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Instant;

    let mut child = crate::safe_git::command(folder)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    let (Some(mut stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill();
        return Err("git has no output".to_owned());
    };
    let cut = Arc::new(AtomicBool::new(false));
    let (out_tx, out_rx) = mpsc::channel();
    let flag = Arc::clone(&cut);
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let _ = (&mut stdout).take(most as u64 + 1).read_to_end(&mut kept);
        if kept.len() > most {
            kept.truncate(most);
            flag.store(true, Ordering::Relaxed);
        }
        let _ = out_tx.send(kept);
    });
    let (err_tx, err_rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let _ = (&mut stderr).take(4096).read_to_end(&mut kept);
        // Read on, so git never waits on a full pipe.
        let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        let _ = err_tx.send(kept);
    });
    let deadline = Instant::now() + GIT_WAIT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                return Err(error.to_string());
            }
        }
        if cut.load(Ordering::Relaxed) {
            break None;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("git took too long".to_owned());
        }
        std::thread::sleep(GIT_POLL);
    };
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    // A helper that git started may keep the pipes open: do not wait for it.
    let out = out_rx.recv_timeout(GIT_POLL * 100).unwrap_or_default();
    // Git that fails to write to a pipe we closed is no failure.
    if cut.load(Ordering::Relaxed) {
        return Ok((out, true));
    }
    match status {
        Some(status) if status.success() => Ok((out, false)),
        _ => {
            let said = err_rx.recv_timeout(GIT_POLL * 100).unwrap_or_default();
            Err(String::from_utf8_lossy(&said).trim().to_owned())
        }
    }
}

/// Which diff to read: a file of one turn, in the worker's folder.
#[derive(Clone, Debug)]
pub struct Wanted {
    pub folder: PathBuf,
    pub from: String,
    pub to: Option<String>,
    pub path: String,
    pub binary: bool,
}

impl Wanted {
    pub fn new(folder: PathBuf, changes: &Changes, file: &File) -> Self {
        Self {
            folder,
            from: changes.from.clone(),
            to: changes.to.clone(),
            path: file.path.clone(),
            binary: file.binary,
        }
    }
}

/// A file's diff, as it came from git.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Loaded {
    Diff(Diff),
    /// No lines to show.
    Binary,
    /// The worker's folder was removed.
    Gone,
    /// The folder no longer differs: the file was changed back.
    Same,
    Failed(String),
}

/// The lines of a diff, at most `MOST` of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Diff {
    pub lines: Vec<Line>,
    /// How many lines git gave, also the ones past `MOST`.
    pub total: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Added,
    Removed,
    Same,
    /// `@@ -12,5 +12,7 @@`: where a part of the file starts.
    Hunk,
    /// `\ No newline at end of file`.
    Note,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub mark: Mark,
    /// The line's number before and after; 0 where it has none.
    pub old: u32,
    pub new: u32,
    /// Without its `+`, `-` or space.
    pub text: String,
}

impl Diff {
    /// The lines to show, and how many are left out: the first `SHOWN` until
    /// the user asks for all, then all up to `MOST`.
    pub fn shown(&self, all: bool) -> (&[Line], usize) {
        let shown = if all {
            &self.lines[..]
        } else {
            &self.lines[..self.lines.len().min(SHOWN)]
        };
        (shown, self.total - shown.len())
    }
}

/// Reads a file's diff from git, on a blocking thread.
pub async fn load(wanted: Wanted) -> Loaded {
    load_with(move || load_now(&wanted)).await
}

/// `load` with its reading given: the window thread only waits for it.
async fn load_with(read: impl FnOnce() -> Loaded + Send + 'static) -> Loaded {
    crate::safe_git::built(read).await
}

fn load_now(wanted: &Wanted) -> Loaded {
    if !wanted.folder.is_dir() {
        return Loaded::Gone;
    }
    if wanted.binary {
        return Loaded::Binary;
    }
    let top = match git(&wanted.folder, &["rev-parse", "--show-toplevel"]) {
        Ok(out) => PathBuf::from(String::from_utf8_lossy(&out).trim()),
        Err(why) => return Loaded::Failed(why),
    };
    let mut args = vec![
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "-U3",
        wanted.from.as_str(),
    ];
    args.extend(wanted.to.as_deref());
    args.extend(["--", wanted.path.as_str()]);
    // Past `DIFF_MOST` bytes the rest is cut: only `MOST` lines are kept.
    let out = match git_capped(&top, &args, DIFF_MOST) {
        Ok((out, _)) => out,
        Err(why) => return Loaded::Failed(why),
    };
    match parse_diff(&String::from_utf8_lossy(&out)) {
        // A new file git does not know yet has no diff: all of it is new.
        // (A file git knows, with no diff, was changed back.)
        Loaded::Diff(diff)
            if diff.lines.is_empty() && wanted.to.is_none() && is_new(&top, &wanted.path) =>
        {
            let path = top.join(&wanted.path);
            // A file too large to read has no lines to show.
            let small = std::fs::metadata(&path).is_ok_and(|meta| meta.len() <= MAX_NEW_BYTES);
            match small.then(|| std::fs::read(&path)) {
                Some(Ok(bytes)) => whole(&bytes),
                _ => Loaded::Same,
            }
        }
        Loaded::Diff(diff) if diff.lines.is_empty() => Loaded::Same,
        loaded => loaded,
    }
}

/// Whether git does not know the file yet (and does not ignore it).
fn is_new(top: &Path, path: &str) -> bool {
    git(
        top,
        &[
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
            "--",
            path,
        ],
    )
    .is_ok_and(|out| !out.is_empty())
}

/// A new file as a diff: every line added.
fn whole(bytes: &[u8]) -> Loaded {
    if is_binary(bytes) {
        return Loaded::Binary;
    }
    let text = String::from_utf8_lossy(bytes);
    let count = text.lines().count();
    let mut diff = format!("@@ -0,0 +1,{count} @@\n");
    for line in text.lines() {
        diff.push('+');
        diff.push_str(line);
        diff.push('\n');
    }
    parse_diff(&diff)
}

/// Reads the unified diff of one file. Lines past `MOST` are counted, not
/// kept.
pub fn parse_diff(text: &str) -> Loaded {
    let mut diff = Diff::default();
    let (mut old, mut new) = (0, 0);
    let mut in_hunk = false;
    for raw in text.lines() {
        if raw.starts_with("@@") {
            (old, new) = hunk_start(raw);
            in_hunk = true;
        } else if !in_hunk || !raw.starts_with(['+', '-', ' ', '\\']) && !raw.is_empty() {
            // The file's header, before its first part.
            in_hunk = false;
            if raw.starts_with("Binary files ") || raw.starts_with("GIT binary patch") {
                return Loaded::Binary;
            }
            continue;
        }
        diff.total += 1;
        let (mark, at) = match raw.as_bytes().first() {
            None => (Mark::Same, (old, new)),
            Some(b'@') => (Mark::Hunk, (0, 0)),
            Some(b'+') => (Mark::Added, (0, new)),
            Some(b'-') => (Mark::Removed, (old, 0)),
            Some(b'\\') => (Mark::Note, (0, 0)),
            _ => (Mark::Same, (old, new)),
        };
        match mark {
            Mark::Added => new += 1,
            Mark::Removed => old += 1,
            Mark::Same => (old, new) = (old + 1, new + 1),
            Mark::Hunk | Mark::Note => {}
        }
        if diff.lines.len() < MOST {
            let text = match mark {
                Mark::Hunk => raw,
                _ => raw.get(1..).unwrap_or_default(),
            };
            diff.lines.push(Line {
                mark,
                old: at.0,
                new: at.1,
                text: text.to_owned(),
            });
        }
    }
    Loaded::Diff(diff)
}

/// The first line numbers of a part: `@@ -12,5 +14,7 @@` is 12 and 14.
fn hunk_start(line: &str) -> (u32, u32) {
    let mut words = line.split_whitespace().skip(1);
    let number = |word: Option<&str>, sign: char| {
        word.and_then(|w| w.strip_prefix(sign))
            .and_then(|w| w.split(',').next())
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    };
    let old = number(words.next(), '-');
    let new = number(words.next(), '+');
    (old, new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("sugento-changes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run(dir: &Path, args: &[&str]) -> String {
        let out = crate::safe_git::plain_for_tests(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["-c", "commit.gpgSign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// A repo with one commit: `a.txt` of three lines and `keep.txt`.
    fn repo(name: &str) -> PathBuf {
        let dir = scratch(name);
        run(&dir, &["init", "-q"]);
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(dir.join("keep.txt"), "kept\n").unwrap();
        commit_all(&dir, "start");
        dir
    }

    fn commit_all(dir: &Path, what: &str) {
        run(dir, &["add", "-A"]);
        run(dir, &["commit", "-q", "-m", what]);
    }

    fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn counts_are_read_from_numstat() {
        let out = b"3\t1\tsrc/main.rs\x000\t12\told.rs\x00-\t-\tlogo.png\x00\
                    7\t0\tname with\ttab.txt\x00";
        let files = parse_numstat(out);
        let got: Vec<_> = files
            .iter()
            .map(|f| (f.path.as_str(), f.added, f.removed, f.binary))
            .collect();
        assert_eq!(
            got,
            [
                ("src/main.rs", 3, 1, false),
                ("old.rs", 0, 12, false),
                ("logo.png", 0, 0, true),
                ("name with\ttab.txt", 7, 0, false),
            ]
        );
        // Nothing, or a broken record, is no file.
        assert!(parse_numstat(b"").is_empty());
        assert!(parse_numstat(b"3\t1\x00").is_empty());
    }

    #[test]
    fn new_files_count_their_lines_as_git_does() {
        assert_eq!(count_lines(b""), (0, false));
        assert_eq!(count_lines(b"a\nb\n"), (2, false));
        assert_eq!(count_lines(b"a\nb"), (2, false));
        assert_eq!(count_lines(b"\x89PNG\r\n\x1a\n\x00\x00"), (0, true));
    }

    #[test]
    fn a_turn_lists_what_it_changed_and_not_what_was_changed_before() {
        let dir = repo("turn");
        // Left from an earlier turn, and not touched by this one.
        std::fs::write(dir.join("keep.txt"), "kept\nmore\n").unwrap();
        let start = block_on(start(dir.clone())).expect("a start");
        std::fs::write(dir.join("a.txt"), "one\n2\nthree\nfour\n").unwrap();
        std::fs::write(dir.join("new.txt"), "x\ny\nz").unwrap();
        std::fs::write(dir.join("pic.bin"), [0u8, 1, 2, 0]).unwrap();
        let changes = block_on(finish(dir.clone(), start.clone())).expect("changes");
        let got: Vec<_> = changes
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.added, f.removed, f.binary))
            .collect();
        assert_eq!(
            got,
            [
                ("a.txt", 2, 1, false),
                ("new.txt", 3, 0, false),
                ("pic.bin", 0, 0, true),
            ]
        );
        assert_eq!((changes.added, changes.removed), (5, 1));
        // Left uncommitted: the diff is read from the folder.
        assert_eq!(changes.to, None);
        let file = &changes.files[0];
        let Loaded::Diff(diff) = block_on(load(Wanted::new(dir.clone(), &changes, file))) else {
            panic!("a diff");
        };
        let marks: Vec<_> = diff
            .lines
            .iter()
            .map(|l| (l.mark, l.old, l.new, l.text.as_str()))
            .collect();
        assert_eq!(
            marks[1..],
            [
                (Mark::Same, 1, 1, "one"),
                (Mark::Removed, 2, 0, "two"),
                (Mark::Added, 0, 2, "2"),
                (Mark::Same, 3, 3, "three"),
                (Mark::Added, 0, 4, "four"),
            ]
        );
        assert_eq!(marks[0].0, Mark::Hunk);
        // A new file git does not know is all added lines.
        let Loaded::Diff(diff) =
            block_on(load(Wanted::new(dir.clone(), &changes, &changes.files[1])))
        else {
            panic!("a diff of the new file");
        };
        assert_eq!(diff.total, 4);
        assert!(diff.lines[1..].iter().all(|l| l.mark == Mark::Added));
        // Binary files show no lines.
        let binary = Wanted::new(dir.clone(), &changes, &changes.files[2]);
        assert_eq!(block_on(load(binary)), Loaded::Binary);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_committed_turn_reads_the_same_later() {
        let dir = repo("committed");
        let start = block_on(start(dir.clone())).unwrap();
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        commit_all(&dir, "work");
        let changes = block_on(finish(dir.clone(), start)).unwrap();
        let head = run(&dir, &["rev-parse", "HEAD"]);
        assert_eq!(changes.to.as_deref(), Some(head.as_str()));
        // The folder moves on; the turn's diff does not.
        std::fs::write(dir.join("a.txt"), "else\n").unwrap();
        let wanted = Wanted::new(dir.clone(), &changes, &changes.files[0]);
        let Loaded::Diff(diff) = block_on(load(wanted)) else {
            panic!("a diff");
        };
        let removed: Vec<_> = diff
            .lines
            .iter()
            .filter(|l| l.mark == Mark::Removed)
            .map(|l| l.text.as_str())
            .collect();
        assert_eq!(removed, ["three"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_changed_back_is_not_shown_as_new() {
        let dir = repo("back");
        let start = block_on(start(dir.clone())).unwrap();
        std::fs::write(dir.join("a.txt"), "other\n").unwrap();
        let changes = block_on(finish(dir.clone(), start)).unwrap();
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        let wanted = Wanted::new(dir.clone(), &changes, &changes.files[0]);
        assert_eq!(block_on(load(wanted)), Loaded::Same);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn paths_with_spaces_and_unicode_are_listed_and_read() {
        let dir = repo("names");
        let start = block_on(start(dir.clone())).unwrap();
        std::fs::write(dir.join("my file é.txt"), "x\n").unwrap();
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        std::fs::write(dir.join(".gitignore"), "skipped.log\n").unwrap();
        std::fs::write(dir.join("skipped.log"), "no\n").unwrap();
        let changes = block_on(finish(dir.clone(), start)).unwrap();
        let names: Vec<_> = changes.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(names, [".gitignore", "a.txt", "my file é.txt"]);
        let wanted = Wanted::new(dir.clone(), &changes, &changes.files[2]);
        assert!(matches!(block_on(load(wanted)), Loaded::Diff(d) if d.total == 2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_output_past_the_cap_is_cut() {
        let dir = repo("cap");
        let (out, cut) = git_capped(&dir, &["log"], 10).unwrap();
        assert_eq!((out.len(), cut), (10, true));
        let (out, cut) = git_capped(&dir, &["rev-parse", "HEAD"], 1000).unwrap();
        assert_eq!((out.len(), cut), (41, false));
        assert!(git(&dir, &["no-such-command"]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_turn_that_changed_nothing_has_no_list() {
        let dir = repo("nothing");
        std::fs::write(dir.join("keep.txt"), "dirty before\n").unwrap();
        let start = block_on(start(dir.clone())).unwrap();
        assert_eq!(block_on(finish(dir.clone(), start)), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_folder_says_so() {
        let dir = scratch("gone");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(block_on(start(dir.clone())), None);
        let changes = listed("abc".into(), None, vec![file("a.rs", 1, 0)]);
        let wanted = Wanted::new(dir.clone(), &changes, &changes.files[0]);
        assert_eq!(block_on(load(wanted)), Loaded::Gone);
        assert_eq!(block_on(finish(dir, Start::default())), None);
    }

    fn file(path: &str, added: u32, removed: u32) -> File {
        File {
            path: path.to_owned(),
            added,
            removed,
            binary: false,
        }
    }

    #[test]
    fn binary_diffs_have_no_lines() {
        let text = "diff --git a/p.png b/p.png\nindex 1..2 100644\nBinary files a/p.png and b/p.png differ\n";
        assert_eq!(parse_diff(text), Loaded::Binary);
        assert_eq!(whole(b"GIF89a\x00\x01"), Loaded::Binary);
    }

    #[test]
    fn a_long_diff_shows_its_start_then_all_up_to_the_most() {
        let mut text = String::from("diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -0,0 +1,5000 @@\n");
        for n in 0..5000 {
            text.push_str(&format!("+line {n}\n"));
        }
        let Loaded::Diff(diff) = parse_diff(&text) else {
            panic!("a diff");
        };
        // The header lines are not part of it; the `@@` line is.
        assert_eq!(diff.total, 5001);
        assert_eq!(diff.lines.len(), MOST);
        let (shown, left) = diff.shown(false);
        assert_eq!((shown.len(), left), (SHOWN, 5001 - SHOWN));
        let (shown, left) = diff.shown(true);
        assert_eq!((shown.len(), left), (MOST, 5001 - MOST));
        assert_eq!(diff.lines[MOST - 1].new, (MOST - 1) as u32);
        // A short one is all there at once.
        let Loaded::Diff(short) = parse_diff("@@ -1 +1 @@\n-a\n+b\n\\ No newline at end of file\n")
        else {
            panic!("a diff");
        };
        assert_eq!(short.shown(false), (&short.lines[..], 0));
        assert_eq!(short.lines[3].mark, Mark::Note);
        assert_eq!((short.lines[1].old, short.lines[2].new), (1, 1));
    }

    /// The window thread only starts the read: polling the load returns at
    /// once while git works on another thread.
    #[test]
    fn a_diff_is_read_off_the_window_thread() {
        use iced::futures::FutureExt;
        block_on(async {
            let poller = std::thread::current().id();
            let (release, wait) = std::sync::mpsc::channel::<()>();
            let mut reading = Box::pin(load_with(move || {
                assert_ne!(std::thread::current().id(), poller);
                wait.recv().unwrap();
                Loaded::Same
            }));
            assert!(reading.as_mut().now_or_never().is_none());
            release.send(()).unwrap();
            assert_eq!(reading.await, Loaded::Same);
        });
    }

    #[test]
    fn many_files_keep_only_a_list_of_the_first() {
        let files: Vec<File> = (0..MAX_FILES + 5)
            .map(|n| file(&format!("f{n:03}.rs"), 2, 1))
            .collect();
        let changes = listed("a".into(), None, files);
        assert_eq!((changes.files.len(), changes.more), (MAX_FILES, 5));
        assert_eq!(
            (changes.added, changes.removed),
            (2 * (MAX_FILES as u64 + 5), MAX_FILES as u64 + 5)
        );
        // What is saved is names and counts, never diff text.
        let saved = serde_json::to_string(&changes).unwrap();
        assert!(saved.len() < 60 * (MAX_FILES + 1), "{}", saved.len());
        let back: Changes = serde_json::from_str(&saved).unwrap();
        assert_eq!(back, changes);
    }
}
