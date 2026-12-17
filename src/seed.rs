//! Seeds a new worker folder with a plain copy of build folders (for a Rust
//! repo, `target`), so the first build there does not start from nothing.
//!
//! Measured: the first build in a new folder went from 212 s to 161 s, with
//! all registry crates reused. Edited files are never reused: cargo compares
//! file times and sizes, and a new folder has new times, so our own crate is
//! rebuilt (see the test that builds after an edit).
//!
//! Why our own crate is rebuilt, and stays so: its sources have new file
//! times in a new folder. Putting the old times back on unchanged files would
//! make it Fresh, but it is not safe: the reused test binaries keep the paths
//! of the folder they were built in (`env!("CARGO_MANIFEST_DIR")`,
//! `CARGO_BIN_EXE_*`; cargo does not check them when the folder moves), so a
//! worker's tests would read the main checkout's files and run its program.
//! Rustc's `incremental` cache is not copied either (`unused_cache`): rustc
//! throws it away in a new folder.
//!
//! Only `target` is offered by default. Other kinds (`node_modules`,
//! `.venv`) hold links or absolute paths back to the folder they were made in,
//! which a plain copy leaves out or keeps pointing at the main checkout; a
//! user may still add them to the list.
//!
//! Rules:
//! - Each folder is a repo-relative path that is git-ignored and inside the
//!   repo. No `..`, no absolute path, no link on the way.
//! - The source is, by default, the main checkout's folder only. With the
//!   repo's opt-in (and not in safe mode) it is the newest folder among the
//!   main checkout and the worker folders. It must be *finished*: no file in it changed in the last
//!   `QUIET` seconds (a running build keeps writing files), and no file changes
//!   while it is copied. A copy that sees a change is dropped.
//! - Plain copy. Links (symlinks, junctions) are never copied. No shared
//!   target folder. Cargo's `incremental` folders are left out.
//! - One exception to the copy: in a cargo `target`, compiled libraries
//!   (`.rlib`, `.rmeta`) are hard links to the source's files (`shareable`),
//!   so they take no new disk space. That is safe because nothing writes into
//!   them after they are made: rustc writes each one to a temporary file in
//!   the same folder and renames it over the old one (sccache does the same),
//!   so a rebuild in either folder gets a new file and the other folder keeps
//!   its own. Everything else is copied: cargo rewrites its fingerprints,
//!   `.d` files and build script output in place, and the Windows linker
//!   rewrites `.exe`/`.pdb` in place. Linked, those writes reach the other
//!   folder: measured in #344, a source folder's `cargo test` said `Fresh`
//!   and ran the worker's code. When a link cannot be made (another drive,
//!   too many links), the file is copied.
//! - Never into a folder that already holds something.
//! - Skipped with one log line when the disk would be left with less than
//!   `MARGIN` free, or when it takes longer than `LIMIT`.
//! - The worker never waits for it. The copy runs in a background thread at
//!   low priority, into a temporary folder next to the worker folders (so it
//!   is never untracked work in the worker's repo and never blocks removing
//!   the worker folder). It is renamed into place only if the destination is
//!   still missing at that moment; if the worker made it first, the copy is
//!   dropped. A stopped or removed worker ends the copy.

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::model::Repo;

/// Free space that must remain after the copy.
pub const MARGIN: u64 = 4 << 30;
/// The longest the background copy may run.
pub const LIMIT: Duration = Duration::from_secs(300);
/// A source with a file newer than this is thought to be still written to.
pub const QUIET: Duration = Duration::from_secs(20);

/// What a new worker folder is seeded with: the folders, and whether other
/// worker folders may be a source (the main checkout always may).
#[derive(Default, Clone, Debug)]
pub struct Job {
    pub folders: Vec<String>,
    pub from_workers: bool,
    /// The repo allowed the app's own build of main (see `managed_seed.rs`).
    pub managed: bool,
}

impl Job {
    /// `full_access` is the project's mode: in safe mode (it is off) the
    /// workers cannot be trusted to have built only what the user would run,
    /// so their folders are never a source.
    pub fn for_repo(repo: &Repo, full_access: bool) -> Self {
        Job {
            folders: folders_for(repo),
            from_workers: allow_workers(repo.seed_from_workers, full_access),
            managed: repo.managed_seed,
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
    folders_from(&repo.path, repo.seed_off, &repo.seed_folders)
}

/// Same, from the parts of a repo (touches the disk: not on the window thread).
pub fn folders_from(path: &Path, seed_off: bool, seed_folders: &[String]) -> Vec<String> {
    if seed_off {
        return Vec::new();
    }
    let mut list = seed_folders.to_vec();
    if path.join("Cargo.toml").is_file() && !list.iter().any(|f| f == "target") {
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
    /// Set when the worker is stopped or removed.
    pub cancel: Arc<AtomicBool>,
    /// Bytes that running copies still plan to write. Copies that share this
    /// share one free-space budget.
    pub budget: Arc<Mutex<u64>>,
    /// Compiled libraries of a cargo target are hard links, not copies
    /// (`shareable`). Off only to measure the plain copy.
    pub hard_links: bool,
}

/// The budget every real copy of the app shares.
static BUDGET: std::sync::OnceLock<Arc<Mutex<u64>>> = std::sync::OnceLock::new();

impl Env {
    pub fn real() -> Self {
        Env {
            free_bytes,
            margin: MARGIN,
            deadline: Instant::now() + LIMIT,
            quiet: QUIET,
            cancel: Arc::new(AtomicBool::new(false)),
            budget: BUDGET.get_or_init(Default::default).clone(),
            hard_links: true,
        }
    }
    fn stop(&self) -> Option<Stop> {
        if self.cancel.load(Ordering::Relaxed) {
            Some(Stop::Cancelled)
        } else if Instant::now() >= self.deadline {
            Some(Stop::Timeout)
        } else {
            None
        }
    }
}

/// How one folder went. `Skipped` holds the one line to log.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// The folder's name, its bytes, and how many of them are hard links.
    Copied(String, u64, u64),
    Skipped(String),
    /// The copy was made, but the worker made the folder first.
    Dropped(String),
}

/// What a walk found in a source folder.
struct Scan {
    bytes: u64,
    newest: SystemTime,
}

enum Stop {
    Timeout,
    Cancelled,
    Busy,
}

/// True for a cargo `incremental` folder (`<profile>/incremental` or
/// `<target triple>/<profile>/incremental`) inside `root`, a cargo target
/// folder (it has cargo's `CACHEDIR.TAG`). It is not copied: rustc keys that
/// cache on the folder it builds in, and in a new folder it says "completely
/// ignoring cache because of differing commandline arguments" and starts
/// over. In this repo it is a third to a half of `target`.
fn unused_cache(root: &Path, dir: &Path) -> bool {
    let matches = |name: &std::ffi::OsStr, expected: &str| {
        name == expected || (cfg!(windows) && name.eq_ignore_ascii_case(expected))
    };
    let Ok(relative) = dir.strip_prefix(root) else {
        return false;
    };
    let mut parts = relative.iter().rev();
    if !parts.next().is_some_and(|n| matches(n, "incremental")) {
        return false;
    }
    let Some(profile) = parts.next() else {
        return false;
    };
    // A third component may be a target triple, but debug/build/incremental
    // and similar paths are build output, not a cross-compiled profile.
    if parts.next().is_some()
        && (parts.next().is_some()
            || ["build", "deps", ".fingerprint", "examples"]
                .iter()
                .any(|name| matches(profile, name)))
    {
        return false;
    }
    cargo_target(root)
}

/// True when `root` is a cargo target folder: it has cargo's `CACHEDIR.TAG`.
fn cargo_target(root: &Path) -> bool {
    let path = root.join("CACHEDIR.TAG");
    if !std::fs::symlink_metadata(&path)
        .is_ok_and(|m| m.is_file() && !is_link(&m) && m.len() < 4096)
    {
        return false;
    }
    std::fs::read_to_string(path).is_ok_and(|tag| {
        let mut lines = tag.lines();
        lines.next() == Some("Signature: 8a477f597d28d172789f06886806bc55")
            && lines.next() == Some("# This file is a cache directory tag created by cargo.")
    })
}

/// True for a file of a cargo target that may be a hard link to the source's
/// file: a compiled library (`.rlib`) or its metadata (`.rmeta`). Rustc never
/// writes into these, it replaces them (temporary file, then rename; see the
/// module doc). Only true when `link` is: the source is a cargo target.
fn shareable(name: &std::ffi::OsStr, link: bool) -> bool {
    let name = name.to_string_lossy();
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    let is =
        |expected: &str| ext == expected || (cfg!(windows) && ext.eq_ignore_ascii_case(expected));
    link && (is("rlib") || is("rmeta"))
}

/// Counts the bytes that will be copied and finds the newest file time.
/// Links are not followed. A folder that is not copied (`unused_cache`) still
/// counts for the time: a running build writes there too.
fn scan(root: &Path, dir: &Path, env: &Env, into: &mut Scan, copied: bool) -> Result<(), Stop> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        if let Some(stop) = env.stop() {
            return Err(stop);
        }
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if is_link(&meta) {
            continue;
        }
        if meta.is_dir() {
            let path = entry.path();
            let copied = copied && !unused_cache(root, &path);
            scan(root, &path, env, into, copied)?;
        } else if let Ok(time) = meta.modified() {
            if copied {
                into.bytes += meta.len();
            }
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
        scan(&dir, &dir, env, &mut found, true)?;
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
/// carry its old time, and cargo would call it Fresh. With `link`, the
/// `shareable` files are hard links instead. Returns the linked bytes.
fn copy_tree(
    root: &Path,
    from: &Path,
    to: &Path,
    env: &Env,
    started: SystemTime,
    held: Option<&Reserved>,
    link: bool,
) -> Result<u64, Stop> {
    let mut linked = 0;
    std::fs::create_dir_all(to).map_err(|_| Stop::Busy)?;
    let entries = std::fs::read_dir(from).map_err(|_| Stop::Busy)?;
    for entry in entries.flatten() {
        if let Some(stop) = env.stop() {
            return Err(stop);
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
            if unused_cache(root, &path) {
                continue;
            }
            linked += copy_tree(root, &path, &target, env, started, held, link)?;
        } else if meta.is_file() {
            let time = meta.modified().map_err(|_| Stop::Busy)?;
            if time > started {
                return Err(Stop::Busy);
            }
            // A link swapped in since the listing is not followed.
            if !no_link_below(root, &path) {
                return Err(Stop::Busy);
            }
            // A link shares the file, time and all; anything else is copied.
            let shared =
                shareable(&entry.file_name(), link) && std::fs::hard_link(&path, &target).is_ok();
            if !shared {
                std::fs::copy(&path, &target).map_err(|_| Stop::Busy)?;
            }
            let after = std::fs::symlink_metadata(&path).map_err(|_| Stop::Busy)?;
            let same = !is_link(&after)
                && after.len() == meta.len()
                && after.modified().is_ok_and(|t| t == time)
                && std::fs::metadata(&target).is_ok_and(|m| m.len() == meta.len());
            if !same {
                return Err(Stop::Busy);
            }
            if shared {
                linked += meta.len();
                if let Some(held) = held {
                    held.release(meta.len());
                }
                continue;
            }
            // Not every platform's copy keeps the time. A virus scanner may
            // hold the new file for a moment: try a few times.
            let mut stamped = false;
            for _ in 0..10 {
                let done = std::fs::OpenOptions::new()
                    .write(true)
                    .open(&target)
                    .and_then(|file| file.set_modified(time));
                if done.is_ok() {
                    stamped = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            if !stamped {
                return Err(Stop::Busy);
            }
            if let Some(held) = held {
                held.release(meta.len());
            }
        }
    }
    Ok(linked)
}

/// Start of the name of the temporary folder a copy is made in.
const TMP: &str = ".seed-tmp-";

fn is_tmp(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().starts_with(TMP)
}

/// The folder all worker folders of this repo live in, checked with the same
/// rule as the removal of an empty new worktree (`remove_if_empty` in
/// `github.rs`): the canonical parent of `worktree` must be the canonical
/// `<repo's parent>/.sugento-worktrees`. A saved card can hold any path, so
/// nothing is made or deleted next to a folder that fails this. Also refused:
/// an empty or dot name, the worktrees folder itself, and a folder inside a
/// worker folder.
pub fn worktrees_folder(repo: &Path, worktree: &Path) -> Result<PathBuf, String> {
    let name = worktree
        .file_name()
        .map(|n| n.to_string_lossy().into_owned());
    match name.as_deref() {
        None | Some("") | Some(".") | Some("..") => {
            return Err("the worker folder has no usable name".to_owned());
        }
        _ => {}
    }
    let root = repo
        .parent()
        .map(|dir| dir.join(".sugento-worktrees"))
        .and_then(|dir| dir.canonicalize().ok())
        .ok_or("the worktrees folder is not there")?;
    let parent = worktree
        .parent()
        .and_then(|dir| dir.canonicalize().ok())
        .ok_or("the worker folder has no parent folder")?;
    if parent != root {
        return Err("the worker folder is not in the worktrees folder".to_owned());
    }
    if worktree.canonicalize().is_ok_and(|w| w == root) {
        return Err("the worker folder is the worktrees folder".to_owned());
    }
    // A worker folder is a folder git made: it has a `.git` entry. The
    // worktrees folder itself must not be one.
    if std::fs::symlink_metadata(root.join(".git")).is_ok() {
        return Err("the worktrees folder is itself a worker folder".to_owned());
    }
    Ok(root)
}

/// Deletes one temporary folder of the seed, after checking that it is one:
/// directly inside `folder`, named like one, not a link, not a worker folder.
fn remove_tmp(folder: &Path, tmp: &Path) -> bool {
    let named = tmp.file_name().is_some_and(is_tmp);
    let inside = tmp.parent().is_some_and(|p| p == folder);
    let plain = std::fs::symlink_metadata(tmp).is_ok_and(|m| m.is_dir() && !is_link(&m));
    let worker = std::fs::symlink_metadata(tmp.join(".git")).is_ok();
    if !(named && inside && plain && !worker) {
        return false;
    }
    // The real path, resolved: it must still be directly inside the folder.
    let (Ok(real), Ok(root)) = (tmp.canonicalize(), folder.canonicalize()) else {
        return false;
    };
    if real.parent() != Some(root.as_path()) {
        return false;
    }
    // Said before the delete, so a wrong path is seen in the log.
    eprintln!("sugento: seed: deleting {}", real.display());
    std::fs::remove_dir_all(real).is_ok()
}

/// Deletes temporary folders that another run of the app left behind (it was
/// closed before its copy ended). Ours, from this run, are never touched.
/// `folder` comes from `worktrees_folder`.
fn sweep_old_tmps(folder: &Path) {
    let ours = format!("{TMP}{}-", std::process::id());
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if is_tmp(&name) && !name.to_string_lossy().starts_with(&ours) {
            remove_tmp(folder, &entry.path());
        }
    }
}

/// Seeds `worktree` with `rel` from the newest finished copy among `places`
/// (see `places`). `rel` must already be checked with `validate` and found
/// git-ignored. Meant to run in the background: the copy is made in a
/// temporary folder and moved into place at the end.
pub fn seed_one(
    places: &[PathBuf],
    folder: &Path,
    worktree: &Path,
    rel: &Path,
    env: &Env,
) -> Outcome {
    use std::sync::atomic::AtomicU32;
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let name = rel.display().to_string();
    let skip = |why: &str| Outcome::Skipped(format!("seed {name}: skipped, {why}"));
    let dest = worktree.join(rel);
    if !no_link_below(worktree, &dest) {
        return skip("the destination is, or is under, a link");
    }
    if std::fs::symlink_metadata(&dest).is_ok() {
        return skip("the destination already exists");
    }
    let sources: Vec<PathBuf> = places
        .iter()
        .filter(|p| !same_folder(p, worktree))
        .cloned()
        .collect();
    let started = SystemTime::now();
    let (source, found) = match newest_finished(&sources, rel, env) {
        Ok(Some(found)) => found,
        Ok(None) => return skip("no finished copy to take from (nothing is built to make one)"),
        Err(Stop::Cancelled) => return skip("the worker was stopped"),
        Err(_) => return skip("it took too long to look"),
    };
    let need = found.bytes;
    // Copies running together share one budget: what the others are still
    // copying is not free any more, even though the disk does not show it yet.
    let reserved = match reserve(&env.budget, need, || (env.free_bytes)(worktree), env.margin) {
        Ok(reserved) => reserved,
        Err(why) => return skip(why),
    };
    let tmp = folder.join(format!(
        "{TMP}{}-{}",
        std::process::id(),
        COUNT.fetch_add(1, Ordering::Relaxed)
    ));
    let link = env.hard_links && cargo_target(&source);
    let result = copy_tree(&source, &source, &tmp, env, started, Some(&reserved), link);
    let linked = match result {
        Ok(linked) => linked,
        Err(stop) => {
            remove_tmp(folder, &tmp);
            return match stop {
                Stop::Timeout => skip("it took longer than the time limit"),
                Stop::Cancelled => skip("the worker was stopped"),
                Stop::Busy => skip("the source changed while it was copied"),
            };
        }
    };
    // Into place only if the folder is still missing, the worker folder is
    // still there and no link was put on the way.
    let free_to_place = env.stop().is_none()
        && worktree.is_dir()
        && no_link_below(worktree, &dest)
        && std::fs::symlink_metadata(&dest).is_err();
    let placed = free_to_place
        && dest
            .parent()
            .is_some_and(|up| std::fs::create_dir_all(up).is_ok())
        && std::fs::rename(&tmp, &dest).is_ok();
    if placed {
        return Outcome::Copied(name, need, linked);
    }
    remove_tmp(folder, &tmp);
    if env.stop().is_some() {
        return skip("the worker was stopped, or it took too long");
    }
    Outcome::Dropped(format!(
        "seed {name}: dropped, the worker made the folder first"
    ))
}

/// True when both paths name the same existing folder.
fn same_folder(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// The canonical git common dir of the repo or worktree at `folder`, asked of
/// git through `safe_git`. Every worktree of one repo shares it.
fn common_dir(folder: &Path) -> Option<PathBuf> {
    let out = crate::safe_git::command(folder)
        .args(["rev-parse", "--git-common-dir"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if text.is_empty() {
        return None;
    }
    // Relative to the folder it was asked in.
    folder.join(text).canonicalize().ok()
}

/// True when the worker folder `candidate` points back to this repo: its own
/// `.git` is a file (not a folder, not a link) whose `gitdir:` line resolves,
/// canonically, to a folder directly inside `<common dir>/worktrees`. The
/// repo's own list of worktrees is not proof: a stale or hand-made entry there
/// can name any folder.
fn points_back(candidate: &Path, common: &Path) -> bool {
    let pointer = candidate.join(".git");
    if !std::fs::symlink_metadata(&pointer).is_ok_and(|m| m.is_file() && !is_link(&m)) {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(&pointer) else {
        return false;
    };
    let Some(line) = text.lines().find_map(|l| l.strip_prefix("gitdir:")) else {
        return false;
    };
    let Ok(target) = candidate.join(line.trim()).canonicalize() else {
        return false;
    };
    let Ok(home) = common.join("worktrees").canonicalize() else {
        return false;
    };
    target.parent() == Some(home.as_path())
}

/// A saved worker path can be reused by another repo in the same parent.
/// Check both sides of the worktree registration before removing output.
pub(crate) fn owns_worker(repo: &Path, worker: &Path) -> bool {
    let Some(common) = common_dir(repo) else {
        return false;
    };
    points_back(worker, &common)
        && common_dir(worker).as_ref() == Some(&common)
        && listed_worktrees(repo)
            .iter()
            .any(|listed| same_folder(listed, worker))
}

/// The worker folders git lists for `repo` (`git worktree list`, through
/// `safe_git`), so only this repo's own folders are ever a source.
pub(crate) fn listed_worktrees(repo: &Path) -> Vec<PathBuf> {
    let Ok(out) = crate::safe_git::command(repo)
        .args(["worktree", "list", "--porcelain"])
        .stdin(std::process::Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .map(PathBuf::from)
        .collect()
}

/// The places to take a folder from: the main checkout, and, only when
/// `from_workers`, the worker folders of THIS repo. A worker folder counts
/// only when it is proven to belong to the repo: its canonical git common dir
/// equals the repo's. Where it sits on disk proves nothing (several repos
/// share the worktrees folder), and another repo's build folder is never a
/// source.
pub fn places(repo: &Path, from_workers: bool) -> Vec<PathBuf> {
    let mut found = vec![repo.to_path_buf()];
    if !from_workers {
        return found;
    }
    let Some(mine) = common_dir(repo) else {
        return found;
    };
    for listed in listed_worktrees(repo) {
        let same_repo =
            common_dir(&listed).is_some_and(|dir| dir == mine) && points_back(&listed, &mine);
        let plain = std::fs::symlink_metadata(&listed).is_ok_and(|m| m.is_dir() && !is_link(&m));
        let tmp = listed.file_name().is_some_and(is_tmp);
        let app_seed = crate::managed_seed::in_seed_area(&listed);
        if same_repo && plain && !tmp && !app_seed && !same_folder(&listed, repo) {
            found.push(listed);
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

/// Holds a share of the free-space budget until dropped.
struct Reserved(Arc<Mutex<u64>>, std::sync::atomic::AtomicU64);

impl Reserved {
    /// Gives back `bytes` that are now written: the disk's own free-space
    /// number already shows them, so they must not be counted twice.
    fn release(&self, bytes: u64) {
        let give = bytes.min(self.1.load(Ordering::Relaxed));
        self.1.fetch_sub(give, Ordering::Relaxed);
        let mut total = self.0.lock().unwrap_or_else(|e| e.into_inner());
        *total = total.saturating_sub(give);
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        self.release(u64::MAX);
    }
}

/// Takes `need` bytes from the shared budget: `free` minus what the other
/// copies hold must stay at least `need` plus `margin`. The check and the
/// reservation happen under one lock, so two copies cannot both pass.
fn reserve(
    budget: &Arc<Mutex<u64>>,
    need: u64,
    free: impl FnOnce() -> Option<u64>,
    margin: u64,
) -> Result<Reserved, &'static str> {
    let mut total = budget.lock().unwrap_or_else(|e| e.into_inner());
    let Some(free) = free() else {
        return Err("the free disk space is not known");
    };
    let left = free.saturating_sub(*total);
    if left < need.saturating_add(margin) {
        return Err("the disk would be left with too little free space");
    }
    *total = total.saturating_add(need);
    Ok(Reserved(budget.clone(), need.into()))
}

/// The whole job for a new worker folder: checks each folder, copies, and
/// returns the lines to log. Runs in the background thread of `start`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn run(
    repo: &Path,
    worktree: &Path,
    ignored: &[(String, bool)],
    from_workers: bool,
    env: &Env,
) -> Vec<String> {
    run_with(repo, worktree, ignored, from_workers, None, env)
}

/// `run`, and with `managed` (the app's seeds folder) the repo's finished app
/// seed is one more source. No finished seed: one log line, the other
/// sources still apply. A worker folder inside the seed area is never seeded.
pub fn run_with(
    repo: &Path,
    worktree: &Path,
    ignored: &[(String, bool)],
    from_workers: bool,
    managed: Option<&Path>,
    env: &Env,
) -> Vec<String> {
    let folder = match worktrees_folder(repo, worktree) {
        Ok(folder) => folder,
        Err(why) => return vec![format!("seed: skipped, {why}")],
    };
    sweep_old_tmps(&folder);
    let mut places = places(repo, from_workers);
    let mut lines = Vec::new();
    // Held until the copies are over: the app seed is not swapped meanwhile.
    let mut _reading = None;
    if let Some(root) = managed {
        _reading = crate::managed_seed::read_guard(repo);
        if _reading.is_none() {
            lines.push("seed: the app seed is being replaced, skipped it".to_owned());
        }
        let seed = crate::managed_seed::seed_folder(root, repo);
        if crate::managed_seed::fold(worktree).starts_with(crate::managed_seed::fold(&seed))
            || crate::managed_seed::fold(&seed).starts_with(crate::managed_seed::fold(worktree))
        {
            return vec!["seed: skipped, the worker folder is the app seed's folder".to_owned()];
        }
        // With the app seed on, the main checkout is never a source (it holds
        // the user's own edits and builds); the finished app seed is, and other
        // worker folders only when the user opted in to them.
        places.retain(|p| !same_folder(p, repo));
        let found = _reading.as_ref().and_then(|_| {
            crate::managed_seed::finished_source(repo, root, &[worktree.to_path_buf()])
        });
        match found {
            Some((current, _)) => places.push(current),
            None if _reading.is_none() => {}
            None => lines.push("seed: the app seed is not finished, skipped it".to_owned()),
        }
        if places.is_empty() {
            return lines;
        }
    }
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
        match seed_one(&places, &folder, worktree, &clean, env) {
            Outcome::Copied(name, bytes, linked) => {
                lines.push(format!(
                    "seed {name}: done, {} MB, of which {} MB hard-linked (no new disk space)",
                    bytes >> 20,
                    linked >> 20
                ));
            }
            Outcome::Skipped(line) | Outcome::Dropped(line) => lines.push(line),
        }
    }
    lines
}

/// A seed in progress for one worker folder.
pub struct Active {
    cancel: Arc<AtomicBool>,
    finished: AtomicBool,
}

static ACTIVE: Mutex<Vec<(PathBuf, Arc<Active>)>> = Mutex::new(Vec::new());

fn active_list() -> std::sync::MutexGuard<'static, Vec<(PathBuf, Arc<Active>)>> {
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Does a seed copy into `worktree` run now?
pub fn running(worktree: &Path) -> bool {
    active_list()
        .iter()
        .any(|(path, a)| path == worktree && !a.finished.load(Ordering::Relaxed))
}

/// Notes that `worktree` is about to be seeded, so a later `cancel_and_wait`
/// finds it. Call before returning to the worker.
pub fn register(worktree: &Path) -> Arc<Active> {
    let active = Arc::new(Active {
        cancel: Arc::new(AtomicBool::new(false)),
        finished: AtomicBool::new(false),
    });
    active_list().push((worktree.to_path_buf(), active.clone()));
    active
}

impl Active {
    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// Ends the seed of `worktree`, if one runs, and waits (at most 10 s) for it
/// to stop. Used when a worker is stopped or its folder is removed. False when
/// a copy has not stopped by then: it may still write into the folder.
pub async fn cancel_and_wait(worktree: &Path) -> bool {
    let found: Vec<Arc<Active>> = active_list()
        .iter()
        .filter(|(path, _)| path == worktree)
        .map(|(_, active)| active.clone())
        .collect();
    for active in &found {
        active.cancel.store(true, Ordering::Relaxed);
    }
    for _ in 0..200 {
        if found.iter().all(|a| a.finished.load(Ordering::Relaxed)) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    found.iter().all(|a| a.finished.load(Ordering::Relaxed))
}

/// Runs the seed in the background and returns at once. `env.cancel` is
/// replaced by the one of `active`. One log line per folder when it is over.
#[cfg_attr(not(test), allow(dead_code))]
pub fn start(
    repo: PathBuf,
    worktree: PathBuf,
    checked: Vec<(String, bool)>,
    from_workers: bool,
    env: Env,
    active: Arc<Active>,
) {
    start_with(repo, worktree, checked, from_workers, None, env, active);
}

/// `start`, with the app's seeds folder when the repo allowed the app seed.
pub fn start_with(
    repo: PathBuf,
    worktree: PathBuf,
    checked: Vec<(String, bool)>,
    from_workers: bool,
    managed: Option<PathBuf>,
    mut env: Env,
    active: Arc<Active>,
) {
    env.cancel = active.cancel.clone();
    let spawned = std::thread::Builder::new().name("seed".to_owned()).spawn({
        let active = active.clone();
        let worktree = worktree.clone();
        move || {
            lower_priority();
            for line in run_with(
                &repo,
                &worktree,
                &checked,
                from_workers,
                managed.as_deref(),
                &env,
            ) {
                eprintln!("sugento: {line}");
            }
            active.finished.store(true, Ordering::Relaxed);
            active_list().retain(|(_, a)| !Arc::ptr_eq(a, &active));
        }
    });
    if spawned.is_err() {
        active.finished.store(true, Ordering::Relaxed);
        active_list().retain(|(_, a)| !Arc::ptr_eq(a, &active));
    }
}

/// The copy should not slow the worker down: lowest disk and CPU priority
/// for this thread where the system has such a thing.
fn lower_priority() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
        };
        // SAFETY: only changes the priority of the calling thread.
        unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN as _);
        }
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: only changes the nice value of the calling thread.
        unsafe {
            let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
            libc::setpriority(libc::PRIO_PROCESS as _, tid, 10);
        }
    }
    #[cfg(target_os = "macos")]
    {
        // PRIO_DARWIN_THREAD (3) with PRIO_DARWIN_BG (0x1000): this thread only.
        // SAFETY: only changes the priority of the calling thread.
        unsafe {
            libc::setpriority(3, 0, 0x1000);
        }
    }
}

#[cfg(test)]
mod tests;
