//! Seeds a new worker folder with a plain copy of build folders (for a Rust
//! repo, `target`), so the first build there does not start from nothing.
//!
//! Measured: the first build in a new folder went from 212 s to 161 s, with
//! all registry crates reused. Edited files are never reused: cargo compares
//! file times and sizes, and a new folder has new times, so our own crate is
//! rebuilt (see the test that builds after an edit).
//!
//! Rules:
//! - Each folder is a repo-relative path that is git-ignored and inside the
//!   repo. No `..`, no absolute path, no link on the way.
//! - The source is, by default, the main checkout's folder only. With the
//!   repo's opt-in (and not in safe mode) it is the newest folder among the
//!   main checkout and the worker folders. It must be *finished*: no file in it changed in the last
//!   `QUIET` seconds (a running build keeps writing files), and no file changes
//!   while it is copied. A copy that sees a change is dropped.
//! - Plain copy. Links (symlinks, junctions) are never copied. No hard links,
//!   no shared target folder.
//! - Never into a folder that already holds something.
//! - Skipped with one log line when the disk would be left with less than
//!   `MARGIN` free, or when it takes longer than `TIMEOUT`.

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::model::Repo;

/// Free space that must remain after the copy.
pub const MARGIN: u64 = 4 << 30;
/// The longest a new worker waits for its copy.
pub const TIMEOUT: Duration = Duration::from_secs(45);
/// A source with a file newer than this is thought to be still written to.
pub const QUIET: Duration = Duration::from_secs(20);

/// What a new worker folder is seeded with: the folders, and whether other
/// worker folders may be a source (the main checkout always may).
#[derive(Default, Clone, Debug)]
pub struct Job {
    pub folders: Vec<String>,
    pub from_workers: bool,
}

impl Job {
    /// `full_access` is the project's mode: in safe mode (it is off) the
    /// workers cannot be trusted to have built only what the user would run,
    /// so their folders are never a source.
    pub fn for_repo(repo: &Repo, full_access: bool) -> Self {
        Job {
            folders: folders_for(repo),
            from_workers: allow_workers(repo.seed_from_workers, full_access),
        }
    }
}

/// Worker folders may be a source only when the repo asked for it and the
/// project is not in safe mode.
pub fn allow_workers(opted_in: bool, full_access: bool) -> bool {
    opted_in && full_access
}

/// The folders to copy for `repo`: its own list, plus `target` when the repo
/// has a `Cargo.toml`, unless the user switched seeding off for this repo.
pub fn folders_for(repo: &Repo) -> Vec<String> {
    if repo.seed_off {
        return Vec::new();
    }
    let mut list = repo.seed_folders.clone();
    if repo.path.join("Cargo.toml").is_file() && !list.iter().any(|f| f == "target") {
        list.push("target".to_owned());
    }
    list
}

/// Checks the text of a path from the settings. `Ok` is the cleaned relative
/// path. Git-ignored is checked by the caller (it needs git).
pub fn validate(repo: &Path, rel: &str) -> Result<PathBuf, String> {
    let bad = |why: &str| Err(format!("{rel:?}: {why}"));
    if rel.trim().is_empty() {
        return bad("empty");
    }
    let mut clean = PathBuf::new();
    for part in Path::new(rel).components() {
        match part {
            Component::Normal(name) => {
                if let Some(why) = odd_name(&name.to_string_lossy()) {
                    return bad(why);
                }
                clean.push(name)
            }
            Component::CurDir => {}
            Component::ParentDir => return bad("has `..`"),
            _ => return bad("not a path inside the repo"),
        }
    }
    if clean.as_os_str().is_empty() {
        return bad("empty");
    }
    if clean
        .components()
        .next()
        .is_some_and(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
    {
        return bad("is inside .git");
    }
    // No link on the way, and what exists must resolve inside the repo.
    if !no_link_below(repo, &repo.join(&clean)) {
        return bad("is, or is under, a link");
    }
    if let (Ok(root), Ok(full)) = (repo.canonicalize(), repo.join(&clean).canonicalize())
        && !full.starts_with(&root)
    {
        return bad("resolves outside the repo");
    }
    Ok(clean)
}

/// Names Windows reads in a surprising way: a stream (`name:stream`), a drive,
/// a trailing dot or space, characters it refuses, and device names such as
/// `CON`. Refused on every system, so one list of settings works everywhere.
fn odd_name(name: &str) -> Option<&'static str> {
    if name.contains(':') {
        return Some("has a `:` (a drive or a stream)");
    }
    if name.contains(['<', '>', '"', '|', '?', '*', '\\']) || name.chars().any(|c| c.is_control()) {
        return Some("has a character that is not allowed");
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Some("ends in a dot or a space");
    }
    let stem = name.split('.').next().unwrap_or("").trim_end();
    let upper = stem.to_ascii_uppercase();
    let device = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.len() == 4
            && upper.as_bytes()[3].is_ascii_digit()
            && upper.as_bytes()[3] != b'0');
    device.then_some("is a reserved device name")
}

fn is_link(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Junctions and other reparse points.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// What the machine looks like, so tests can change it.
pub struct Env {
    pub free_bytes: fn(&Path) -> Option<u64>,
    pub margin: u64,
    pub deadline: Instant,
    pub quiet: Duration,
}

impl Env {
    pub fn real() -> Self {
        Env {
            free_bytes,
            margin: MARGIN,
            deadline: Instant::now() + TIMEOUT,
            quiet: QUIET,
        }
    }
    fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }
}

/// How one folder went. `Skipped` holds the one line to log.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    Copied(String, u64),
    Skipped(String),
}

/// What a walk found in a source folder.
struct Scan {
    bytes: u64,
    newest: SystemTime,
}

enum Stop {
    Timeout,
    Busy,
}

/// Counts the files and finds the newest file time. Links are not followed.
fn scan(dir: &Path, env: &Env, into: &mut Scan) -> Result<(), Stop> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        if env.expired() {
            return Err(Stop::Timeout);
        }
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if is_link(&meta) {
            continue;
        }
        if meta.is_dir() {
            scan(&entry.path(), env, into)?;
        } else if let Ok(time) = meta.modified() {
            into.bytes += meta.len();
            into.newest = into.newest.max(time);
        }
    }
    Ok(())
}

/// The one place that decides which folders may seed a new one: the newest
/// finished copy of `rel` among `places`. A copy with a file that
/// changed less than `quiet` ago is thought to be in the middle of a build.
fn newest_finished(
    places: &[PathBuf],
    rel: &Path,
    env: &Env,
) -> Result<Option<(PathBuf, Scan)>, Stop> {
    let mut best: Option<(PathBuf, Scan)> = None;
    let now = SystemTime::now();
    for place in places {
        let dir = place.join(rel);
        if !no_link_below(place, &dir) {
            continue;
        }
        match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.is_dir() && !is_link(&meta) => {}
            _ => continue,
        }
        let mut found = Scan {
            bytes: 0,
            newest: SystemTime::UNIX_EPOCH,
        };
        scan(&dir, env, &mut found)?;
        if found.bytes == 0 {
            continue;
        }
        // A time in the future also counts as "still being written".
        let busy = match now.duration_since(found.newest) {
            Ok(age) => age < env.quiet,
            Err(_) => true,
        };
        if busy {
            continue;
        }
        if best.as_ref().is_none_or(|(_, b)| found.newest > b.newest) {
            best = Some((dir, found));
        }
    }
    Ok(best)
}

/// True when no part of `path` below `base` is a link (a missing part is
/// fine). Checked again right before each copy, so a link swapped in while the
/// copy runs is never followed.
fn no_link_below(base: &Path, path: &Path) -> bool {
    let Ok(rest) = path.strip_prefix(base) else {
        return false;
    };
    let mut walk = base.to_path_buf();
    for part in rest.components() {
        walk.push(part);
        match std::fs::symlink_metadata(&walk) {
            Ok(meta) if is_link(&meta) => return false,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    true
}

/// Copies one folder. Every file keeps its time (cargo compares them).
/// Links are left out. A file that changes while it is copied (its time or
/// size differs after the copy) stops the copy: it could be half written but
/// carry its old time, and cargo would call it Fresh.
fn copy_tree(
    root: &Path,
    from: &Path,
    to: &Path,
    env: &Env,
    started: SystemTime,
) -> Result<(), Stop> {
    std::fs::create_dir_all(to).map_err(|_| Stop::Busy)?;
    let entries = std::fs::read_dir(from).map_err(|_| Stop::Busy)?;
    for entry in entries.flatten() {
        if env.expired() {
            return Err(Stop::Timeout);
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if is_link(&meta) {
            continue;
        }
        let target = to.join(entry.file_name());
        if meta.is_dir() {
            copy_tree(root, &path, &target, env, started)?;
        } else if meta.is_file() {
            let time = meta.modified().map_err(|_| Stop::Busy)?;
            if time > started {
                return Err(Stop::Busy);
            }
            // A link swapped in since the listing is not followed.
            if !no_link_below(root, &path) {
                return Err(Stop::Busy);
            }
            std::fs::copy(&path, &target).map_err(|_| Stop::Busy)?;
            let after = std::fs::symlink_metadata(&path).map_err(|_| Stop::Busy)?;
            let same = !is_link(&after)
                && after.len() == meta.len()
                && after.modified().is_ok_and(|t| t == time)
                && std::fs::metadata(&target).is_ok_and(|m| m.len() == meta.len());
            if !same {
                return Err(Stop::Busy);
            }
            // Not every platform's copy keeps the time.
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(&target)
                .map_err(|_| Stop::Busy)?;
            file.set_modified(time).map_err(|_| Stop::Busy)?;
        }
    }
    Ok(())
}

/// Start of the name of a folder waiting to be deleted.
const TOMB: &str = ".seed-tomb-";

/// Moves a half-copied `dest` out of the way (a rename is instant) and deletes
/// it in the background. If the rename is refused the folder is deleted at
/// once, so a worker never sees a half-seeded folder.
fn tomb(worktree: &Path, dest: &Path) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let Some(parent) = worktree.parent() else {
        let _ = std::fs::remove_dir_all(dest);
        return;
    };
    let name = format!(
        "{TOMB}{}-{}",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    );
    let grave = parent.join(name);
    if std::fs::rename(dest, &grave).is_ok() {
        std::thread::spawn(move || {
            let _ = std::fs::remove_dir_all(grave);
        });
    } else {
        let _ = std::fs::remove_dir_all(dest);
    }
}

/// Deletes tombs an earlier run left behind (the app closed before the
/// background delete finished). Runs in the background.
fn sweep_tombs(worktree: &Path) {
    let Some(parent) = worktree.parent().map(Path::to_path_buf) else {
        return;
    };
    std::thread::spawn(move || {
        let Ok(entries) = std::fs::read_dir(parent) else {
            return;
        };
        for entry in entries.flatten() {
            let is_tomb = entry.file_name().to_string_lossy().starts_with(TOMB);
            if is_tomb && std::fs::symlink_metadata(entry.path()).is_ok_and(|m| !is_link(&m)) {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    });
}

/// True when the folder is missing, or an empty folder.
fn is_empty_or_missing(dir: &Path) -> bool {
    match std::fs::read_dir(dir) {
        Ok(mut entries) => entries.next().is_none(),
        Err(_) => !dir.exists(),
    }
}

/// Seeds `worktree` with `rel` from the newest finished copy among `places`
/// (the main checkout and the other worker folders). `rel` must already be
/// checked with `validate` and found git-ignored.
pub fn seed_one(places: &[PathBuf], worktree: &Path, rel: &Path, env: &Env) -> Outcome {
    let name = rel.display().to_string();
    let skip = |why: &str| Outcome::Skipped(format!("seed {name}: skipped, {why}"));
    // The destination must be real folders inside the worktree, and empty.
    let dest = worktree.join(rel);
    if !no_link_below(worktree, &dest) {
        return skip("the destination is, or is under, a link");
    }
    if !is_empty_or_missing(&dest) {
        return skip("the destination is not empty");
    }
    let sources: Vec<PathBuf> = places.iter().filter(|p| *p != worktree).cloned().collect();
    let started = SystemTime::now();
    let (source, found) = match newest_finished(&sources, rel, env) {
        Ok(Some(found)) => found,
        Ok(None) => return skip("no finished copy to take from (nothing is built to make one)"),
        Err(_) => return skip("it took too long to look"),
    };
    let need = found.bytes;
    match (env.free_bytes)(worktree) {
        Some(free) if free >= need.saturating_add(env.margin) => {}
        Some(_) => return skip("the disk would be left with too little free space"),
        None => return skip("the free disk space is not known"),
    }
    let result = copy_tree(&source, &source, &dest, env, started);
    match result {
        Ok(()) => Outcome::Copied(name, need),
        Err(stop) => {
            // Only what this call made: the folder was missing or empty.
            // Never seen half-copied under the real name, and never deleted
            // while the worker waits: renamed away, deleted in the background.
            tomb(worktree, &dest);
            match stop {
                Stop::Timeout => skip("it took too long"),
                Stop::Busy => skip("the source changed while it was copied"),
            }
        }
    }
}

/// The places to take a folder from: the main checkout, and, only when
/// `from_workers`, every folder in the shared worktrees folder.
pub fn places(repo: &Path, from_workers: bool) -> Vec<PathBuf> {
    let mut found = vec![repo.to_path_buf()];
    if !from_workers {
        return found;
    }
    if let Some(root) = repo.parent().map(|d| d.join(".sugento-worktrees"))
        && let Ok(entries) = std::fs::read_dir(root)
    {
        for entry in entries.flatten() {
            let tomb = entry.file_name().to_string_lossy().starts_with(TOMB);
            if !tomb
                && std::fs::symlink_metadata(entry.path()).is_ok_and(|m| m.is_dir() && !is_link(&m))
            {
                found.push(entry.path());
            }
        }
    }
    found
}

/// Free bytes on the disk that holds `path`.
pub fn free_bytes(path: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut free = 0u64;
        // SAFETY: `wide` ends in 0 and lives through the call; the out
        // pointers are valid or null.
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(free)
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let text = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: a zeroed statvfs is valid to pass; `text` ends in 0.
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: both pointers are valid for the call.
        let ok = unsafe { libc::statvfs(text.as_ptr(), &mut stat) };
        #[allow(clippy::unnecessary_cast)]
        (ok == 0).then(|| stat.f_bavail as u64 * stat.f_frsize as u64)
    }
}

/// The whole job for a new worker folder: checks each folder, copies, and
/// returns the lines to log. Runs in a blocking thread.
pub fn run(
    repo: &Path,
    worktree: &Path,
    ignored: &[(String, bool)],
    from_workers: bool,
) -> Vec<String> {
    let env = Env::real();
    sweep_tombs(worktree);
    let places = places(repo, from_workers);
    let mut lines = Vec::new();
    for (rel, is_ignored) in ignored {
        if !is_ignored {
            lines.push(format!("seed {rel}: skipped, it is not git-ignored"));
            continue;
        }
        let clean = match validate(repo, rel) {
            Ok(clean) => clean,
            Err(why) => {
                lines.push(format!("seed: skipped, {why}"));
                continue;
            }
        };
        match seed_one(&places, worktree, &clean, &env) {
            Outcome::Copied(name, bytes) => {
                lines.push(format!("seed {name}: copied {} MB", bytes >> 20));
            }
            Outcome::Skipped(line) => lines.push(line),
        }
    }
    lines
}

#[cfg(test)]
mod tests;
